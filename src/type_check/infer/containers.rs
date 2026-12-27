// type_check/infer/containers.rs — 容器の要素の型・添字・反復の検査。

use super::*;
use crate::ast::{DictEntry, ElemKindCell, SeqEntry};

/// 添字（`x[i]`・`x[i] = v`・`del x[i]`）が呼ぶメソッド。
const SUBSCRIPT_METHODS: [&str; 3] = ["__getitem__", "__setitem__", "__delitem__"];

impl TypeChecker {
    /// `->Type` 注釈があれば解決した型を、なければ `Unresolved` を返す。
    /// `block`/`if`/`for`/`while`/`match` 式の結果型計算で共通に使う。
    /// コレクションリテラルの要素型を**合成**する（タスク 2.7・原因②）。
    ///
    /// - 全要素が同型 → その型
    /// - 混在 → `Union`（重複は畳む）
    /// - 1 つでも `Unresolved` → `Unresolved`（要素型が決められない）
    ///
    /// ⚠⚠ **「捨てる」ことは中立ではない。** 以前は混在を素の `List` に落としていたが、
    /// 素の `List` は `ListOf(任意)` と適合するので「**何でも通す**」になっていた。
    /// 合成すれば `[1, "s"]` は `list[Union[int, str]]` になり、`list[int]` とは適合しない。
    ///
    /// ⚠ `Unresolved` を返す場合は `ListOf(Unresolved)` になる。素の `List` と違い
    /// **構造は保つ**ので、タスク 4.1 で素の容器の双方向特例を撤去しても壊れない。
    pub(in crate::type_check) fn join_elem_types(&self, types: Vec<InferredType>) -> InferredType {
        if types.iter().any(|t| matches!(t, InferredType::Unresolved)) {
            return InferredType::Unresolved;
        }
        // モジュールの本体では、同じクラスが素の名前（関数の戻り値の注釈 `V`）と修飾名（`um.V`）の 2 通りで来る。違う型に見えるときは
        // 修飾名にそろえてから比べる（known_bugs.md #61。以前は `[V(1.0), make()]` が `list[Union[V, um.V]]` になった）
        let types: Vec<InferredType> = match types.split_first() {
            Some((first, rest)) if rest.iter().any(|t| t != first) => types.iter().map(|t| self.canon_type(t)).collect(),
            _ => types,
        };
        let mut uniq: Vec<InferredType> = Vec::new();
        for t in types {
            if !uniq.contains(&t) {
                uniq.push(t);
            }
        }
        match uniq.len() {
            0 => InferredType::Unresolved,
            1 => uniq.remove(0),
            _ => InferredType::Union(uniq),
        }
    }

    /// `*ty`（呼び出しの引数・リストと set のリテラル）で並ぶ値の型。展開できない型なら `None`、要素の型が分からなければ `Any`。
    /// ⚠ ジェネレータと protocol の値（`Iterable[T]`）も反復できる。以前は両方とも「反復できない」エラーだった（open_bugs.md の #199）。
    pub(in crate::type_check) fn spread_elem_type(&self, ty: &InferredType) -> Option<InferredType> {
        use InferredType as IT;
        match ty {
            // 要素型を持たない容器。反復はできるので `Any`。
            IT::List | IT::FixedList | IT::ListLike | IT::Set | IT::FrozenSet | IT::TupleAny => Some(IT::Any),
            IT::Any | IT::Unresolved => Some(IT::Any),
            IT::ListOf(_) | IT::FixedListOf(_) | IT::ListLikeOf(_) | IT::SetOf(_) | IT::FrozenSetOf(_) | IT::IteratorOf(_)
            | IT::Tuple(_) | IT::Str | IT::Bytes => Some(self.iter_element_type(ty)),
            _ => match self.resolve_protocols(ty) {
                IT::Protocol(p, args) => {
                    let (_, m) = self.protocol_members(&p, &args)?;
                    if !m.contains_key("__iter__") && !m.contains_key("__getitem__") {
                        return None;
                    }
                    Some(match self.iter_element_type(ty) {
                        IT::Unresolved => IT::Any,
                        t => t,
                    })
                }
                // クラスは `__iter__` を持てば反復できる（無いと分かっていればエラー・#184）
                IT::NamedInstance(_) if !self.instance_lacks(ty, &["__iter__"]) => Some(IT::Any),
                _ => None,
            },
        }
    }

    /// 添字 `obj[i]` の**添字の型**を検査する（タスク 5.2b・検体 `L6` / `L7`）。
    ///
    /// ## 実測した実行時の規則
    ///
    /// | 容器 | 添字に許される型 | 外れたとき |
    /// |---|---|---|
    /// | `list` / `fixed_list` / `list_like` / `str` / `tuple` | `int` ・ `Index` ・ スライス | `TypeError` |
    /// | `dict[K, V]` | **`K` と同じ型** | `KeyError`（型エラーではない） |
    /// | `set` | **無し**（添字アクセス不可） | `TypeError` |
    ///
    /// ⚠⚠ **`bool` と `float` は添字にできない**（`xs[True]` も `xs[1.5]` も `TypeError`）。
    /// 真偽値が整数として通る言語の癖で書くと落ちるので、静的に弾く価値がある。
    ///
    /// ⚠⚠ **`dict` のキーに数値昇格は効かない。** `dict[float, int]` に `int` のキーで
    /// 引くと `KeyError` になる（実測）。等値比較は `uint → int → float` で昇格するのに
    /// **辞書引きはハッシュなので昇格しない**という食い違いがあるため、`==` と同じ規則で
    /// 判定してはいけない。
    /// 列リテラル（`list` / `set`）の要素型を集める。`*other` は**展開元の要素型**を持ち込む。
    ///
    /// ⚠⚠ **`Unresolved` を返さない**（`dict_spread_elem_types` と同じ判断）。
    /// `Unresolved` は下流で「万能受容体」になり、要素型の食い違いを素通しさせてしまう。
    /// 判らないときは `Any` に倒す —— こちらは明示ダウンキャストを要求する側なので
    /// 検査が消えない。
    ///
    /// ⚠ 展開元が反復できない型なら**その場で静的エラー**（実行時と同じ意味）。
    pub(super) fn seq_entry_elem_types(&mut self, entries: &[crate::ast::SeqEntry]) -> Vec<InferredType> {
        use InferredType as IT;
        let mut out = Vec::with_capacity(entries.len());
        for e in entries {
            match e {
                crate::ast::SeqEntry::Item(x) => out.push(self.infer(x)),
                crate::ast::SeqEntry::Spread(x) => {
                    let ty = self.infer(x);
                    out.push(match self.spread_elem_type(&ty) {
                        Some(t) => t,
                        // 展開する式を指す（diagnostic_position_plan.md の 3-4。リストの表示は錨を持たない）。
                        None => {
                            self.report_error_at(x, StaticTypeError {
                                kind: TypeErrorKind::Call(CallError::SpreadArgNotIterable {
                                    got: ty.to_string(),
                                    kw: false,
                                }),
                                span: None,
                            });
                            IT::Any
                        }
                    });
                }
            }
        }
        out
    }

    /// 辞書リテラル内の `**src` が持ち込む（キー型, 値型）を返す。
    ///
    /// ⚠⚠ **`Unresolved` を返さない**。`Unresolved` は下流で「万能受容体」として
    /// 振る舞い、`{**b, 3.0: 2}` のようなキー型の食い違いを**素通し**させてしまう。
    /// 判らないときは `Any` に倒す —— `Any` は「明示ダウンキャストを要求する」側なので、
    /// 検査を消さずに済む（`extract_py_type_stubs` の doc と同じ判断）。
    ///
    /// ⚠ 展開元が辞書でなければ**その場で静的エラー**（実行時 `TypeError` と同じ形）。
    pub(super) fn dict_spread_elem_types(
        &mut self,
        src: &Expr,
    ) -> (InferredType, InferredType) {
        let ty = self.infer(src);
        match &ty {
            InferredType::DictOf(k, v) => ((**k).clone(), (**v).clone()),
            // 要素型を持たない素の `dict`。要素は判らないが**辞書ではある**ので
            // `Any` として通す（`Unresolved` にすると検査が消える）。
            InferredType::Dict => (InferredType::Any, InferredType::Any),
            // ⚠ 型が判らない（`Any` / `Unresolved`）ときは検査できないが、
            //   **エラーにもしない**（`import` 越しの値など、注釈が供給されない経路がある）。
            InferredType::Any | InferredType::Unresolved => {
                (InferredType::Any, InferredType::Any)
            }
            // 展開する式を指す（3-4）。
            other => {
                self.report_error_at(src, StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::DictSpreadNotADict {
                        got: other.to_string(),
                    }),
                    span: None,
                });
                (InferredType::Any, InferredType::Any)
            }
        }
    }

    pub(super) fn check_subscript_index(&mut self, obj_ty: &InferredType, idx_ty: &InferredType) {
        use InferredType as T;
        // 添字を取れない型は、添字の型によらずエラー（open_bugs.md #193・#184）
        let never = match obj_ty {
            T::Set | T::SetOf(_) | T::FrozenSet | T::FrozenSetOf(_) | T::PySet(_) => true,
            T::Int | T::UInt | T::Float | T::Complex | T::Bool | T::None | T::Undefined | T::Function { .. } | T::IteratorOf(_) => true,
            T::NamedInstance(_) | T::GenericInstance { .. } => self.instance_lacks(obj_ty, &SUBSCRIPT_METHODS),
            _ => false,
        };
        if never {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Operation(OperationError::NotSubscriptable { container: obj_ty.clone() }),
                span: None,
            });
            return;
        }
        // 添字が不透明なら判定材料が無い（取りこぼす方へ倒す）。
        // ⚠ `NamedInstance` はここで落ちる。`Index` クラスとスライス（`NamedInstance("slice")`）
        //   も通したいので、クラスは一律で素通しにするのが都合もよい。
        if Self::opaque_for_subscript(idx_ty) {
            return;
        }
        match obj_ty {
            T::List | T::ListOf(_) | T::FixedList | T::FixedListOf(_) | T::ListLike
            | T::ListLikeOf(_) | T::PyList(_) | T::Str | T::Bytes | T::Tuple(_) => {
                self.check_int_position(idx_ty, &format!("index of `{obj_ty}`"));
            }
            T::DictOf(key, _) | T::PyDict(key, _) => {
                // ⚠ キー型が不透明な辞書（`dict[Any, V]`）は判定しない。
                if Self::opaque_for_subscript(key) {
                    return;
                }
                // ⚠ 記憶域の型なので `Site::Other`（`__cast__` は挿入されない）。
                if self.types_compatible(idx_ty, key, crate::type_check::type_utils::Site::Other) {
                    return;
                }
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Operation(OperationError::SubscriptTypeMismatch {
                        context: format!("key of `{obj_ty}`"),
                        expected: (**key).clone(),
                        got: idx_ty.clone(),
                    }),
                    span: None,
                });
            }
            // 素の `dict`（キー型不明）・クラス（`__getitem__` の仮引数は `class_subscript` が見る）・
            // `Any` / `Unresolved` などは判定しない。
            _ => {}
        }
    }

    /// 「ここは `int` でなければならない」位置（添字・スライス境界）を検査する。
    pub(super) fn check_int_position(&mut self, ty: &InferredType, context: &str) {
        if Self::opaque_for_subscript(ty) || matches!(ty, InferredType::Int) {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Operation(OperationError::SubscriptTypeMismatch {
                context: context.to_string(),
                expected: InferredType::Int,
                got: ty.clone(),
            }),
            span: None,
        });
    }

    /// スライス値の型か（`xs[0:2]` の添字 / `slice(...)` の戻り値）。
    pub(super) fn is_slice_type(ty: &InferredType) -> bool {
        matches!(ty, InferredType::NamedInstance(n) if n == "slice")
    }

    /// 添字まわりの検査で「判定材料が無い」とみなす型。
    ///
    /// ⚠ `NamedInstance` を含めるのが要点。組み込みの `Index` クラス・スライス値
    /// （`NamedInstance("slice")`）・利用者が `__getitem__` を定義したクラスが
    /// ここを通る。⚠ `uint` の添字は呼ぶ前に `uint_index` が `int` にしている（open_bugs.md #1）。
    fn opaque_for_subscript(ty: &InferredType) -> bool {
        use InferredType as T;
        matches!(
            ty,
            T::Unresolved
                | T::Any
                | T::Never
                | T::NamedInstance(_)
                | T::GenericInstance { .. }
                | T::SelfType
                | T::Protocol(..)
                | T::Union(_)
                | T::Intersection(_)
                | T::Namespace(..)
                | T::PyNamespace(..)
        )
    }

    /// 添字の相手がスライスの境界を自分で決める CPython のオブジェクトか（`Any` も・pandas_import_plan.md 2-3）。
    /// pandas の `df.loc["a":"c"]` のように、境界は int とは限らない（CPython と同じ）。
    pub(super) fn takes_foreign_slices(&self, obj_ty: &InferredType) -> bool {
        match obj_ty {
            InferredType::Any => true,
            InferredType::NamedInstance(n) | InferredType::GenericInstance { name: n, .. } => {
                self.registry.is_cpython_class(n)
            }
            _ => false,
        }
    }

    /// CPython のオブジェクトの添字（[`Self::takes_foreign_slices`]）: スライスの境界は型を問わない（式は推論して中を検査する）。
    /// `a[1:, 0]` のようにタプルの項がスライスでも同じ。
    pub(super) fn infer_foreign_index(&mut self, index: &Expr) -> InferredType {
        use crate::ast::SeqEntry;
        match index {
            Expr::Slice { begin, end, step } => {
                for e in [begin, end, step].into_iter().flatten() {
                    self.walk(e);
                }
                InferredType::NamedInstance("slice".to_string())
            }
            // 項がどれも式で（`*xs` が無い）、スライスを含むタプル（構文解析が作るのはこの形だけ）
            Expr::Tuple(items)
                if items.iter().all(|i| matches!(i, SeqEntry::Item(_)))
                    && items.iter().any(|i| matches!(i, SeqEntry::Item(Expr::Slice { .. }))) =>
            {
                let parts: Vec<&Expr> =
                    items.iter().filter_map(|i| if let SeqEntry::Item(e) = i { Some(e) } else { None }).collect();
                InferredType::Tuple(parts.into_iter().map(|e| self.infer_foreign_index(e)).collect())
            }
            _ => self.infer(index),
        }
    }

    /// 利用者のクラスのインスタンスの添字（`g[i]`）: `g.__getitem__(i)` の呼び出しとして、添字を仮引数で照らし（どの
    /// オーバーロードにも合わなければエラー）、戻り値の型を返す（open_bugs.md の #65）。`__getitem__` を持たない型・クラス
    /// でない型は `None`（呼ぶ側が今までの規則で決める）。
    /// ⚠ 以前は `Unresolved` に倒していたので、`let s: str = g[1]`（`-> int`）も添字の型違いも黙って通った。
    /// ⚠ テンプレートの具体化（`Box[int]`）は単相化した具体クラスで引く（メソッド呼び出しと同じ）。
    /// ⚠ Python のクラスは見ない（添字は CPython が決める・スライスの境界も型を問わない・`takes_foreign_slices`）。
    pub(super) fn class_subscript(
        &mut self,
        obj_ty: &InferredType,
        idx_ty: &InferredType,
        index: &Expr,
    ) -> Option<InferredType> {
        let cls = match obj_ty {
            InferredType::NamedInstance(c) => c.clone(),
            InferredType::GenericInstance { .. } => self.registry.instance_class(&obj_ty.to_string()).cloned()?,
            _ => return None,
        };
        if self.registry.is_cpython_class(&cls)
            || !self.registry.class_methods(&cls).is_some_and(|m| m.contains_key("__getitem__"))
        {
            return None;
        }
        let args = [crate::ast::CallArg::Positional(index.clone())];
        Some(
            self.check_instance_method_call(&cls, "__getitem__", None, &[(None, idx_ty.clone())], &args)
                .unwrap_or(InferredType::Unresolved),
        )
    }

    /// protocol の型の値の添字（`xs[0]`・`xs: Sequence[int]`）。`__getitem__` の要求で引数を検査して戻り値の型を返す。
    /// 要求に無ければ添字を取れない（`Sized` の値など）。
    pub(super) fn protocol_subscript(
        &mut self,
        proto: &str,
        args: &[InferredType],
        obj_ty: &InferredType,
        idx_ty: &InferredType,
    ) -> InferredType {
        match self.protocol_members(proto, args).and_then(|(_, m)| m.get("__getitem__").cloned()) {
            Some(sigs) => self
                .check_method_sigs(&obj_ty.to_string(), "__getitem__", &sigs, true, &[(None, idx_ty.clone())], &[])
                .unwrap_or(InferredType::Unresolved),
            None => {
                // 添字のメソッドを 1 つも持たない型は、`check_subscript_index` がもうエラーにした
                if !self.instance_lacks(obj_ty, &SUBSCRIPT_METHODS) {
                    self.report_error(StaticTypeError {
                        kind: TypeErrorKind::Operation(OperationError::NotSubscriptable { container: obj_ty.clone() }),
                        span: None,
                    });
                }
                InferredType::Unresolved
            }
        }
    }

    /// `for` の反復対象が反復可能かを検査する（タスク 7.1・検体 `K3`）。
    ///
    /// ## 実行時の規則
    ///
    /// | 反復できる | 反復できない |
    /// |---|---|
    /// | `list` / `fixed_list` / `list_like` / `set` / `frozenset` / `tuple` / `str` / `bytes` | `int` ・ `float` ・ `complex` ・ `bool` ・ `None` |
    /// | `dict`（キーが出る・Python と同じ） | `__iter__` を持たないクラス（実行時 `AttributeError`） |
    /// | `range(..)` ・ ジェネレータ ・ CPython のオブジェクト | |
    /// | `__iter__` を持つクラス | |
    ///
    /// ⚠ 静的に弾くのは「確実に反復できない」と分かっている型（右の列の組み込みの型と、`__iter__` も `__getitem__` も
    ///   要求しない protocol・持たないクラス〔open_bugs.md #184〕）だけ。
    /// ⚠ 以前は `dict` も弾いていた（当時の実行時は `for k in d:` が `TypeError: object is not iterable` だった）。
    ///   今の実行時はキーを返すので、`dict` は反復できる側にある（2026-12-06 にこのコメントを実装に合わせた）。
    pub(in crate::type_check) fn check_iterable(&mut self, iter_ty: &InferredType, span: Option<Span>) {
        use InferredType as T;
        // 判定できるのは「確実に反復できない」と分かっている型だけ。
        let not_iterable = matches!(
            iter_ty,
            // ⚠ **`dict` は反復できる**（キーが出る・Python と同じ）。以前はここで
            //   弾いていたので `for k in d:` が `'dict[..]' is not iterable` だった。
            T::Int | T::Float | T::Complex | T::Bool | T::None | T::Undefined
        ) || match self.resolve_protocols(iter_ty) {
            // protocol の型の値は `__iter__`（無ければ CPython と同じく `__getitem__`）を要求するか（6-7）
            T::Protocol(p, args) => self
                .protocol_members(&p, &args)
                .is_some_and(|(_, m)| !m.contains_key("__iter__") && !m.contains_key("__getitem__")),
            _ => self.instance_lacks(iter_ty, &["__iter__"]),
        };
        if !not_iterable {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Operation(OperationError::NotIterable { ty: iter_ty.clone() }),
            span,
        });
    }

    /// リストのリテラルの型。
    ///
    /// ⚠⚠ 要素型は**合成する**（タスク 2.7・原因②の修正）。以前は
    ///    「全要素が同型でなければ素の `List` に落とす」実装だったが、素の `List` は
    ///    `is_list_like` 規則で `ListOf(任意)` と適合するため、
    ///    **捨てることが「何でも通す」になっていた**:
    ///      let xs: list[int]   = [1, "s"]   # 通っていた
    ///      let xs: list[str]   = [1, "s"]   # 通っていた
    ///      let xs: list[float] = [1, "s"]   # 通っていた
    ///    ⇒ 混在は `Union` へ合成する（`join_elem_types`）。
    pub(super) fn infer_list(&mut self, elems: &[SeqEntry], elem_kind: &ElemKindCell) -> InferredType {
        if elems.is_empty() {
            // ⚠⚠ 空リテラルの要素型は **`Never`（⊥）**（D-11・タスク 4.1）。
            //    `Never` はあらゆる型へアップキャストできるので
            //    `mut xs: list[int] = []` が通る。
            //    ⚠ `Any`（上端）にしてはいけない — `list[Any]` は `list[int]` の
            //    スーパータイプなので、D-3（アップキャストのみ）のもとでは
            //    `list[Any]` → `list[int]` がダウンキャストになって落ちる。
            InferredType::ListOf(Box::new(InferredType::Never))
        } else {
            let types = self.seq_entry_elem_types(elems);
            let t = InferredType::ListOf(Box::new(self.join_elem_types(types)));
            // 作る配列の種類（2-4 の ②）。⚠ 受ける所の型で決めた種類（`note_list_kind`）は上書きしない
            if elem_kind.get() == crate::ast::ListElemKind::Val {
                elem_kind.set(list_elem_kind(&t));
            }
            t
        }
    }

    /// 辞書のリテラルの型。
    pub(super) fn infer_dict(&mut self, entries: &[DictEntry], elem_kind: &ElemKindCell) -> InferredType {
        if entries.is_empty() {
            InferredType::DictOf(
                Box::new(InferredType::Never),
                Box::new(InferredType::Never),
            )
        } else {
            // ⚠ キー・値それぞれを合成する（タスク 2.7）。以前はどちらかが
            //    揃わないだけで素の `Dict` に落ち、`dict[任意, 任意]` と適合していた。
            // ★ `**other`（`DictEntry::Spread`）は**展開元の要素型を持ち込む**。
            //    合成に混ぜることで `{**b, 3.0: 2}` のようなキー型の食い違いが
            //    そのまま代入時の検査で捕まる。
            let mut key_types: Vec<InferredType> = Vec::new();
            let mut val_types: Vec<InferredType> = Vec::new();
            for e in entries {
                match e {
                    DictEntry::Pair(k, v) => {
                        key_types.push(self.infer(k));
                        val_types.push(self.infer(v));
                    }
                    DictEntry::Spread(src) => {
                        let (kt, vt) = self.dict_spread_elem_types(src);
                        key_types.push(kt);
                        val_types.push(vt);
                    }
                }
            }
            let t = InferredType::DictOf(
                Box::new(self.join_elem_types(key_types)),
                Box::new(self.join_elem_types(val_types)),
            );
            // 作る値の配列の種類（2-4 の ③）。⚠ 受ける所の型で決めた種類（`note_list_kind`）は上書きしない
            if elem_kind.get() == crate::ast::ListElemKind::Val {
                elem_kind.set(list_elem_kind(&t));
            }
            t
        }
    }
}
