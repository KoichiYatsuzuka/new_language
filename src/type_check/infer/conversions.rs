// type_check/infer/conversions.rs — `mustbe` とキャスト（`=>`）の検査。

use super::*;

impl TypeChecker {
    /// `mustbe` が**成功しうるか**を検査する（タスク 7.3・検体 `T2`）。
    ///
    /// ## 実測した実行時の規則
    ///
    /// | 元 | 先 | 結果 |
    /// |---|---|---|
    /// | `Any` / `Union` | 具体型 | ✅（これが `mustbe` の本来の用途） |
    /// | trait | 実装クラス | ✅（ダウンキャスト） |
    /// | `int` | `int` | ✅ |
    /// | `int` | `str` | ⛔ |
    /// | `int` / `uint` | `float` | ✅ `float` に変える（open_bugs.md #138・2026-12-23 の利用者の決定） |
    /// | `uint` | `int` | ✅ `int` に変える（同） |
    /// | `float` | `int` | ⛔ |
    ///
    /// ⚠ 数だけは広い型へ変えて通す（実行時は `Interpreter::mustbe_num`）。以前は `1 mustbe float` を必ず失敗する表明として弾き、
    /// `uint` の値は `int` として通しながら `uint` のまま残していた。
    ///
    /// ⚠ 判定は**実行時の種別**（`value_matches_type_ann` が見る外側の種別）で行う。
    /// `list[int] mustbe list[str]` は外側が同じなので**素通し**（要素型は既存の警告が扱う）。
    fn check_mustbe_possible(
        &mut self,
        src_ty: &InferredType,
        target_ty: &InferredType,
        span: &Span,
    ) {
        // テンプレートのクラスの具体化は、型引数ごとに別のクラス（継承できるのは trait だけなので、`Box[int]` の値が `Box[str]` になることは
        // 無い・open_bugs.md の #106）
        if let (InferredType::GenericInstance { name: a, args: from }, InferredType::GenericInstance { name: b, args: to }) = (src_ty, target_ty) {
            let known = from.iter().chain(to).all(|t| !matches!(t, InferredType::Unresolved));
            if a == b && known && !self.registry.is_protocol(a) && !self.type_matches(src_ty, target_ty) && !self.type_matches(target_ty, src_ty) {
                self.report_mustbe_never(src_ty, target_ty, span);
            }
            return;
        }
        let (Some(a), Some(b)) = (
            Self::runtime_kind_name(src_ty),
            Self::runtime_kind_name(target_ty),
        ) else {
            return;
        };
        // `Ptr` どうしは要素型も実行時に見る（3-3）。要素型の分かっている `Ptr[A]` は `Ptr[B]` にならない
        // （`Ptr[void]` / 素の `Ptr` からは成功しうる・どの `Ptr` も `Ptr[void]` にはなる）
        let ptr_mismatch = match (src_ty, target_ty) {
            (InferredType::Ptr(from), InferredType::Ptr(to)) => !to.accepts(from) && !from.accepts(to),
            _ => false,
        };
        let widens = (a, b) == ("int", "float");
        if (a == b || widens) && !ptr_mismatch {
            return;
        }
        self.report_mustbe_never(src_ty, target_ty, span);
    }

    fn report_mustbe_never(&mut self, from: &InferredType, to: &InferredType, span: &Span) {
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Operation(OperationError::MustBeCanNeverSucceed { from: from.clone(), to: to.clone() }),
            span: Some(span.clone()),
        });
    }

    /// 実行時に区別される**種別名**。判定できない型は `None`（＝素通し）。
    ///
    /// ⚠ クラス・trait・protocol・`Any` / `Union` などは `None`。ダウンキャストが
    /// 成立しうるので種別で弾いてはいけない。
    fn runtime_kind_name(ty: &InferredType) -> Option<&'static str> {
        use InferredType as T;
        Some(match ty {
            T::Int => "int",
            T::Float => "float",
            T::Complex => "complex",
            T::Str => "str",
            T::Bytes => "bytes",
            T::Bool => "bool",
            T::None => "None",
            T::Undefined => "Undefined",
            T::Ptr(_) => "Ptr",
            T::List | T::ListOf(_) => "list",
            T::FixedList | T::FixedListOf(_) => "fixed_list",
            T::Dict | T::DictOf(_, _) => "dict",
            T::Set | T::SetOf(_) => "set",
            T::FrozenSet | T::FrozenSetOf(_) => "frozenset",
            T::Tuple(_) => "tuple",
            _ => return None,
        })
    }

    /// `=>` キャストが**成功しうるか**を検査する（タスク 7.3・検体 `T1`）。
    ///
    /// ## 実測した実行時の規則
    ///
    /// | 元 | 先 | 結果 |
    /// |---|---|---|
    /// | クラスのインスタンス | `__cast__[T]` を持つ `T` | ✅ |
    /// | クラスのインスタンス | `__cast__[T]` を**持たない** `T` | ⛔ `'C' is not castable to 'int'` |
    /// | 何でも | **`new_type`** | ✅ |
    /// | `list` | **`fixed_list[T]`** | ✅（平坦化変換） |
    /// | Python のクラスのインスタンス（numpy の配列など） | **`list[T]`** | ✅（実行時に要素を照合する・pandas_import_plan.md の 4-3） |
    /// | それ以外（`1 => float` ・ `"5" => int` ・ `xs => list[int]`） | — | ⛔ `requires an instance or new_type target` |
    ///
    /// ⚠⚠ **プリミティブ同士の `=>` は書けない**（`1 => float` は実行時エラー）。
    /// 変換は `float(1)` のような組み込み関数を使う（決定 D-5 / タスク 2.4）。
    ///
    /// ⚠ 判定材料が無い型（`Unresolved` / `Any` / `Union` …）は素通し。
    /// ⚠ `__cast__` は**継承チェーンを辿って**探す（基底クラス・trait 由来も有効）。
    pub(super) fn check_cast_possible(
        &mut self,
        src_ty: &InferredType,
        target_name: &str,
        target_ty: &InferredType,
        span: &Span,
    ) {
        use InferredType as T;
        if Self::opaque_for_unary(src_ty) && !matches!(src_ty, T::NamedInstance(_) | T::GenericInstance { .. })
        {
            return;
        }
        // `new_type` 先は何からでも作れる。
        if self.registry.new_type_original(target_name).is_some() {
            return;
        }
        // Arrow の list / dict / set と `py_list` / `py_dict` / `py_set` の間（D-12・2-7）
        if let Some(verdict) = self.py_collection_cast(src_ty, target_ty) {
            if let Some(elem) = target_ty.arrow_collection_in_python() {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Annotation(AnnotationError::ArrowCollectionInPython { elem, what: "cast".to_string() }),
                    span: Some(span.clone()),
                });
                return;
            }
            if let Err(reason) = verdict {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Operation(OperationError::CastCanNeverSucceed { from: src_ty.clone(), to: target_name.to_string(), reason }),
                    span: Some(span.clone()),
                });
            }
            return;
        }
        // 解決できない先（trait / protocol / 未知の名前）は判定しない。
        if matches!(target_ty, T::Unresolved | T::Any | T::Protocol(..)) {
            return;
        }
        if self.registry.is_known_trait(target_name) || self.registry.is_protocol(target_name) {
            return;
        }
        // ⚠⚠ **`new_type` からの取り出しは許される**（`Count => int` など）。
        //    `scan_examples` が `other_typing.ar` / `polymorphism.ar` で教えてくれた。
        //    `new_type` のラッパは `__cast__` を持たないが、実行時は基底型へ戻せる。
        if let T::NamedInstance(name) = src_ty {
            if self.registry.new_type_original(name.as_str()).is_some() {
                return;
            }
        }
        // Python のクラスのインスタンス → `list[T]`（`a => list[float]`・numpy の配列など）。写せるかは実行時に決まる（4-3）
        if let (T::NamedInstance(name), T::ListOf(_)) = (src_ty, target_ty) {
            if self.registry.is_cpython_class(name) {
                return;
            }
        }
        // クラスのインスタンス → `__cast__[T]` の有無で決まる。
        if let Some((cls, _)) = self.class_and_subst(src_ty) {
            // ⚠ テンプレートクラスなどで置換表が作れない場合も名前で引ければ十分。
            let key = format!("__cast__[{target_name}]");
            if self.cast_among(&self.collect_class_method_sigs(cls.as_str()), target_ty).is_some() {
                return;
            }
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Operation(OperationError::CastCanNeverSucceed {
                    from: src_ty.clone(),
                    to: target_name.to_string(),
                    reason: format!("no `{key}` method defined"),
                }),
                span: Some(span.clone()),
            });
            return;
        }
        // ⚠⚠ `list` ⇄ `fixed_list` は**双方向**に許される（平坦化変換とその復元）。
        //    `scan_examples` が `fixed_list.ar` / `runtime_checks_in_function.ar` で
        //    `fl => list[Vec2]` を落として教えてくれた（片方向しか書いていなかった）。
        let list_like_kind = |t: &T| {
            matches!(
                t,
                T::List | T::ListOf(_) | T::FixedList | T::FixedListOf(_)
                    | T::ListLike | T::ListLikeOf(_)
            )
        };
        if list_like_kind(src_ty) && list_like_kind(target_ty) {
            return;
        }
        // ここまで来たら「インスタンスでもなく、先が new_type でも fixed_list でもない」。
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Operation(OperationError::CastCanNeverSucceed {
                from: src_ty.clone(),
                to: target_name.to_string(),
                reason: "`=>` requires an instance source or a new_type target".to_string(),
            }),
            span: Some(span.clone()),
        });
    }

    /// `=>` の片側が `py_list` / `py_dict` / `py_set` のとき、写せるか（pandas_import_plan.md の D-12・2-7）。どちらでもなければ `None`。
    ///
    /// 写せるのは同じ種類どうし: Arrow の list / dict / set → `py_*`、`py_*` → Arrow の list / dict / set、`py_*` → `py_*`（写さずに
    /// 要素を照合する）。要素はキャスト先の型の深さまで写す（`[[1]] => py_list[py_list[int]]`・[`Self::py_element_convertible`]）。
    fn py_collection_cast(&self, src: &InferredType, dst: &InferredType) -> Option<Result<(), String>> {
        use InferredType as T;
        let is_py = |t: &T| matches!(t, T::PyList(_) | T::PyDict(..) | T::PySet(_));
        (is_py(src) || is_py(dst)).then(|| self.py_collection_convertible(src, dst))
    }

    fn py_collection_convertible(&self, src: &InferredType, dst: &InferredType) -> Result<(), String> {
        use InferredType as T;
        match (src, dst) {
            (T::ListOf(s) | T::FixedListOf(s) | T::ListLikeOf(s) | T::PyList(s), T::PyList(d))
            | (T::PyList(s), T::ListOf(d))
            | (T::SetOf(s) | T::PySet(s), T::PySet(d))
            | (T::PySet(s), T::SetOf(d)) => self.py_element_convertible(s, d),
            (T::DictOf(sk, sv) | T::PyDict(sk, sv), T::PyDict(dk, dv)) | (T::PyDict(sk, sv), T::DictOf(dk, dv)) => {
                self.py_element_convertible(sk, dk)?;
                self.py_element_convertible(sv, dv)
            }
            _ => Err("`=>` converts a py_list / py_dict / py_set from or to the same kind of collection".to_string()),
        }
    }

    /// 要素 `s` を、キャスト先の要素 `d` にできるか。コレクションどうしならさらに写す（[`Self::py_collection_convertible`]）、
    /// タプルは要素ごと、ほかは今の型のまま受かること。判定材料の無い要素（`Any`・空のリテラル `[]` の要素）は実行時に照合する。
    fn py_element_convertible(&self, s: &InferredType, d: &InferredType) -> Result<(), String> {
        use InferredType as T;
        if matches!(s, T::Any | T::Unresolved | T::Never) || self.type_matches_exact(s, d) {
            return Ok(());
        }
        let collection = |t: &T| {
            matches!(
                t,
                T::ListOf(_) | T::FixedListOf(_) | T::ListLikeOf(_) | T::SetOf(_) | T::DictOf(..) | T::PyList(_)
                    | T::PyDict(..) | T::PySet(_)
            )
        };
        match (s, d) {
            // Union: 元の種類のどれが来ても、先の種類のどれかになれること（実行時の `to_python_as` / `from_python_as` と同じ規則）。
            // ⚠ 以前は Union を見ず、`ArrowCollectionToPython` の文面が勧めるキャストがエラーになった（open_bugs.md の #77・2026-12-23）
            (T::Union(ss), d) => ss.iter().try_for_each(|s| self.py_element_convertible(s, d)),
            (s, T::Union(ds)) if ds.iter().any(|d| self.py_element_convertible(s, d).is_ok()) => Ok(()),
            _ if collection(s) && collection(d) => self.py_collection_convertible(s, d),
            (T::Tuple(ss), T::Tuple(ds)) if ss.len() == ds.len() => {
                ss.iter().zip(ds).try_for_each(|(s, d)| self.py_element_convertible(s, d))
            }
            _ => Err(format!("an element of type `{s}` cannot become `{d}`")),
        }
    }

    /// `expr mustbe Type` の型を推論する。解決した型を返し、コレクション要素型や
    /// 関数シグネチャは実行時に検査されないため警告する。
    pub(super) fn infer_mustbe(
        &mut self,
        expr: &Expr,
        guard_type: &str,
        span: &Span,
        node_id: u32,
    ) -> InferredType {
        // ⚠ タスク 7.3 で**対象式の型を使う**ようにした（以前は `walk` で捨てていた）。
        //    「成功しうる値が 1 つも無い」表明を弾くのに元の型が要る。
        let src_ty = self.infer(expr);
        let resolved = InferredType::from_ann(guard_type).map_or(InferredType::Unresolved, |t| self.resolve_self_type(t));
        self.check_mustbe_possible(&src_ty, &resolved, span);
        // 元のクラスを求めた `new_type` の値（`p mustbe Vec2`・`p: Pos`）は、そのまま返る（open_bugs.md の #91）
        let of_class = matches!(resolved, InferredType::NamedInstance(_) | InferredType::GenericInstance { .. });
        let resolved = if of_class { self.guard_true_type(&src_ty, resolved) } else { resolved };
        // ── AST 型解決層（#16・段階(a)）──
        // `mustbe` は実行時に対象型で動的検査する（不一致で raise）。よって:
        //   解決型テーブル = 確定後の型（guard_type）／ 検査指示 = CheckBefore(その型)。
        let tid = self.annotations.intern(resolved.clone());
        self.annotations.set_resolved(node_id, resolved.clone());
        self.annotations
            .set_directive(node_id, crate::type_check::annotations::Directive::CheckBefore(tid));
        if let Some(kind) = self.mustbe_unchecked(&resolved, guard_type) {
            self.report_warning(StaticTypeWarning { kind, span: Some(span.clone()) });
        }
        resolved
    }

    /// `mustbe guard_type` が実行時に確かめない部分（コレクションの要素・protocol の型引数・関数のシグネチャ）があれば、その警告。
    /// `Union` / `Option` / `Intersection` / `Result` は、どれか 1 つのメンバーにあれば出す。
    fn mustbe_unchecked(&self, resolved: &InferredType, guard_type: &str) -> Option<TypeWarningKind> {
        use InferredType as T;
        let guard_type = guard_type.to_string();
        let elem = |outer: &str| Some(TypeWarningKind::MustBeElemTypeUnchecked { guard_type: guard_type.clone(), outer_type: outer.to_string() });
        match resolved {
            T::ListOf(_) => elem("list"),
            T::FixedListOf(_) => elem("fixed_list"),
            T::ListLikeOf(_) => elem("list_like"),
            T::SetOf(_) => elem("set"),
            T::FrozenSetOf(_) => elem("frozenset"),
            T::DictOf(_, _) => elem("dict"),
            T::Tuple(_) => elem("tuple"),
            T::IteratorOf(_) => elem("generator"),
            T::Protocol(name, args) if !args.is_empty() => elem(name),
            T::GenericInstance { name, .. } if self.registry.is_protocol(name) => elem(name),
            T::Function { params, return_type, .. } => {
                let has_signature = params.as_ref().is_some_and(|p| !p.is_empty()) || **return_type != T::Any;
                has_signature.then_some(TypeWarningKind::MustBeFunctionSignatureUnchecked { guard_type })
            }
            T::Union(members) | T::Intersection(members) => members.iter().find_map(|m| self.mustbe_unchecked(m, &guard_type)),
            T::Result(ok, err) => self.mustbe_unchecked(ok, &guard_type).or_else(|| self.mustbe_unchecked(err, &guard_type)),
            // 残りは、実行時に確かめられる型（基本型・クラス・テンプレートの具体化・`Ptr[T]`）か、読むたびに確かめる型（`py_list[T]`）
            _ => None,
        }
    }

    /// キャスト `object => type_name` の型。
    pub(super) fn infer_cast(&mut self, object: &Expr, type_name: &str, span: &Span, node_id: u32) -> InferredType {
        // ⚠ タスク 7.3 で**対象式も推論する**ようにした（以前は「挙動不変」のため
        //    推論していなかった）。成功しうる組み合わせが 1 つも無いキャストを
        //    弾くのに元の型が要る。
        let src_ty = self.infer(object);
        let resolved =
            InferredType::from_ann(type_name).map_or(InferredType::Unresolved, |t| self.resolve_self_type(t));
        // `=> Self` は、いまのクラスの名前を書いたのと同じ
        let class = self.state.current_class().filter(|_| type_name == "Self").map(str::to_string);
        self.check_cast_possible(&src_ty, class.as_deref().unwrap_or(type_name), &resolved, span);
        // ── AST 型解決層（#16）── cast は動的ディスパッチ（__cast__/変換）を伴うので
        // 解決型＝ターゲット型、検査指示＝CheckBefore(ターゲット型)。
        let tid = self.annotations.intern(resolved.clone());
        self.annotations.set_resolved(node_id, resolved.clone());
        self.annotations
            .set_directive(node_id, crate::type_check::annotations::Directive::CheckBefore(tid));
        resolved
    }
}
