use crate::ast::BinOp;
use crate::token::Span;

use super::errors::{StaticTypeError, TypeErrorKind};
use super::types::InferredType;
use super::TypeChecker;

impl TypeChecker {
    /// 二項演算子の型検査を行い、`Any` 型・`Union` 型への演算や順序比較の不整合をエラーとして記録する。
    pub(super) fn check_binop(
        &mut self,
        op: &BinOp,
        lt: &InferredType,
        rt: &InferredType,
        span: Span,
    ) {
        // CPython のオブジェクトとの演算に Arrow の list / dict / set をキャストせずに使わない（`arr + [1, 2]`・D-12・2-11）。`===` は
        // Python へ渡さない（同一性・5-1）。⚠ `py_list + list` などは下の規則（同じ種類どうしだけ）が別に止める
        if !matches!(op, BinOp::RefEq | BinOp::And | BinOp::Or) {
            for (python, other) in [(lt, rt), (rt, lt)] {
                // `pyobj in xs` は Arrow の側で比べる（xs を Python へ渡さない・`apply_binop`）
                let arrow_container = matches!(op, BinOp::In | BinOp::NotIn) && std::ptr::eq(other, rt);
                if self.is_python_value(python) && !arrow_container && Self::arrow_collection_as_python(other).is_some() {
                    self.check_no_arrow_collection_to_python(other, format!("operand of `{}` with `{python}`", op.as_str()));
                    return;
                }
            }
        }
        if *lt == InferredType::Any || *rt == InferredType::Any {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::OperationOnAny {
                    op: op.as_str().to_string(),
                },
                span: Some(span),
            });
            return;
        }
        let union_side = if matches!(lt, InferredType::Union(_)) {
            Some(lt)
        } else if matches!(rt, InferredType::Union(_)) {
            Some(rt)
        } else {
            None
        };
        if let Some(union_ty) = union_side {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::OperationOnUnion {
                    union_type: union_ty.to_string(),
                    op: op.as_str().to_string(),
                },
                span: Some(span),
            });
            return;
        }
        match op {
            BinOp::Lt => self.check_ordered_cmp(lt, rt, "<", span),
            BinOp::Gt => self.check_ordered_cmp(lt, rt, ">", span),
            BinOp::LtEq => self.check_ordered_cmp(lt, rt, "<=", span),
            BinOp::GtEq => self.check_ordered_cmp(lt, rt, ">=", span),
            // ── 算術・ビット演算の可否（Kind 3・タスク 4.4）──────────────────
            //
            // ⚠⚠ **以前は順序比較だけ検査していた。** `1 + "s"` のような最も頻出の型エラーが
            //    静的に出ず、実行時の `unsupported operand types` まで判らなかった。
            // ⚠ 判定は `infer_binop_result` が `Unresolved` を返すかで行う（D-9: 同じ関数が
            //    可否と結果型の両方を答える）。**2 つの表を持つとずれる**ので 1 本に寄せた。
            BinOp::Add
            | BinOp::Sub
            | BinOp::Mul
            | BinOp::Div
            | BinOp::FloorDiv
            | BinOp::Mod
            | BinOp::Pow
            | BinOp::BitAnd
            | BinOp::BitOr
            | BinOp::BitXor
            | BinOp::LShift
            | BinOp::RShift => self.check_arith(op, lt, rt, span),
            // ── `==` / `!=` / `in` は**検査しない**（仕様・タスク 4.4 で撤回）──────
            //
            // ⚠⚠ **一度厳密化を入れたが撤回した。** `<` が厳密なのに `==` が無検査という
            //    非対称は**意図された設計**で、`examples/basics/equality_numeric_promotion.ar`
            //    （B2-b）が仕様として固定している:
            //      - 等値は「値の同一性（型厳密）」と「式としての比較（昇格してから比べる）」の
            //        **二層**に分かれている
            //      - 昇格ラティスは `uint → int → float` の一方向で **`bool` は対象外**
            //      - `1 == "a"` / `1 == None` / `[1] == [1.0]` はいずれも **`False`**（エラーではない）
            //    順序比較（`<`）は異型に**意味のある答えが無い**のでエラー、等値は
            //    **常に意味のある答え（偽）がある**ので通す — という区別だった。
            //    ⇒ 検体 `O4` / `O5` / `O8` は「塞ぐべき穴」ではなく**仕様**。検体側に明記した。
            //
            // ⚠⚠ **タスク 7.6 でこの撤回を覆した。** 実測し直すと、その「仕様」を主張して
            //    いるのは**例題 1 ファイル**だけで、移行は全比較地点 237 のうち 10 箇所
            //    （4.2%）だった。⇒ コスト見積もりが過大だった。下の `check_equality` が
            //    決定 D-15（変種 C）を実装する。
            // `x in c` で `c` のクラスが `__contains__` を持てば、`x` をその仮引数と照らす（open_bugs.md の #45）
            BinOp::In | BinOp::NotIn if self.check_dunder_operand(op, lt, rt, span.clone()) => {}
            BinOp::Eq | BinOp::NotEq | BinOp::In | BinOp::NotIn => {
                self.check_equality(op, lt, rt, span)
            }
            _ => {}
        }
    }

    /// 異型の等値比較を弾く（決定 D-15・タスク 7.6・検体 `O4` / `O5` / `O8`）。
    ///
    /// ## 規則（変種 C）
    ///
    /// 上から順に見て、どれにも当たらなければエラー:
    ///
    /// 1. **不透明**なら素通し（`Unresolved` / `Intersection` / `Protocol` …）
    ///    ⚠ `Any` と `Union` は**ここへ届かない**。`check_binop` の冒頭が
    ///    `OperationOnAny` / `OperationOnUnion` で先に弾く（7.6 より前からの規則）。
    ///    表に残してあるのは、その前段が変わったときに**ここが穴にならない**ため。
    /// 2. **同型**なら通す
    /// 3. **数値族**（`int` / `float` / `complex`）は相互に許す
    /// 4. どちらかのクラスが **`__eq__` の宣言で相手を受ける**なら通す
    /// 5. **同じインスタンスが両方の型になりうる**なら通す（[`Self::instances_may_coincide`]）:
    ///    片方がもう片方の部分型（クラスと実装する trait・例外の階層・Python のクラスの階層）か、別の trait どうし
    /// 6. 同じ種類の容器で、要素どうしが 2・5 か不透明なら通す（[`Self::containers_may_equal`]）
    ///
    /// テンプレートの本体の型変数（`T`）を含む比較は見ない（具体化した本体で検査する）。
    /// protocol の名前は先に `Protocol` へ寄せる（規則 1 に当たる）。⚠ 仮引数の注釈は `NamedInstance` のまま届くので、
    /// 寄せないと `fn f(x: HasArea)` の `x == b` だけがエラーになる（`let h: HasArea` は通る）。
    ///
    /// ## ⚠⚠ `<` と違って「弾く理由」が別
    ///
    /// 順序比較（`<`）は「異型に**意味のある答えが無い**」から弾く。
    /// 等値は `False` という答えがあるが、**その `False` は常に真**＝書いた人の意図と
    /// 食い違う。タスク 5.4（死ぬ `case` アーム）と同じ「到達不能」系統。
    ///
    /// ## ⚠ 数値族を許すのは必須
    ///
    /// 実行時は `uint → int → float` の昇格ラティスで比べる。ここを厳密にすると
    /// `if n == 0`（`n: float`）のような自然な式が落ちる（実測で 6 箇所増えた）。
    /// ⚠ **`bool` はラティスの対象外**なので `x == True`（`x: int`）は弾かれる。
    ///
    /// ## `None` の扱い（利用者の決定）
    ///
    /// 「`None` になりうる型」だけが `== None` を書ける。`Option[int]` /
    /// `Union[int, None]` は規則 1（`Union` は不透明）で通り、`int` / `str` は弾かれる。
    fn check_equality(
        &mut self,
        op: &BinOp,
        lt: &InferredType,
        rt: &InferredType,
        span: Span,
    ) {
        use InferredType as T;
        // テンプレートの型変数は突き合わせない（`types_compatible` と同じ）。`T` が何になるかは具体化ごとに決まり、
        // 具体化した本体は別に検査される。⚠ 以前は `T` という名のクラスとして比べ、`x: T` の `x == 1` がエラーだった。
        if self.mentions_type_param(lt) || self.mentions_type_param(rt) {
            return;
        }
        // クラスの名前は修飾名へ引き直してから比べる（代入の検査の `types_compatible` と同じ・フェーズ10 10-8）。
        // ⚠ 以前は書いた綴りのまま比べたので、`list[m.Plain]`（別名）と、スタブの `-> Plain` から来た `m8.Plain` の
        //   `y in xs` / `y == q` が「決して真にならない」になった（known_bugs.md の #8 の ④）。
        let (lt, rt) = (
            &self.resolve_protocols(&self.canon_type(lt)),
            &self.resolve_protocols(&self.canon_type(rt)),
        );
        // `in` は右辺が容器。左辺と**要素型**を比べる。
        let (a, b) = if matches!(op, BinOp::In | BinOp::NotIn) {
            let elem = match rt {
                T::ListOf(e)
                | T::SetOf(e)
                | T::FrozenSetOf(e)
                | T::FixedListOf(e)
                | T::ListLikeOf(e)
                | T::PyList(e)
                | T::PySet(e) => (**e).clone(),
                T::DictOf(k, _) | T::PyDict(k, _) => (**k).clone(),
                T::Str => T::Str,
                // `x in b"..."` は int（1 バイト）でも bytes（部分列）でもよい（タスク 3-1）。
                T::Bytes => {
                    if !matches!(lt, T::Int | T::Bytes) && !Self::opaque_for_equality(lt) {
                        self.report_error(StaticTypeError {
                            kind: TypeErrorKind::CrossTypeEquality {
                                op: op.as_str().to_string(),
                                left: lt.clone(),
                                right: T::Bytes,
                            },
                            span: Some(span),
                        });
                    }
                    return;
                }
                // 要素型の判らない容器・tuple は判定しない。
                _ => return,
            };
            (lt.clone(), elem)
        } else {
            (lt.clone(), rt.clone())
        };
        if Self::opaque_for_equality(&a) || Self::opaque_for_equality(&b) {
            return;
        }
        if a == b {
            return;
        }
        let numeric = |t: &T| matches!(t, T::Int | T::UInt | T::Float | T::Complex);
        if numeric(&a) && numeric(&b) {
            return;
        }
        // 要素型の無いコンテナ（`x mustbe set` の結果・Python のスタブの素の `set`）は、同じ種類の要素型つきのものと
        // 比べられる（ffi_value_exchange_plan.md 7-1）。⚠ 以前は `s == {1}`（`s` は `set`）が「決して真にならない」になった
        if Self::bare_container_matches(&a, &b) || Self::bare_container_matches(&b, &a) {
            return;
        }
        // `frozenset == set` は要素で比べる（CPython と同じ・実行時は `values_eq_expr`・タスク 3-1）。
        // 要素型が同じ（か片方が素の容器）なら通す。
        let set_elem = |t: &T| match t {
            T::Set | T::FrozenSet => Some(None),
            T::SetOf(e) | T::FrozenSetOf(e) => Some(Some((**e).clone())),
            _ => None,
        };
        if let (Some(x), Some(y)) = (set_elem(&a), set_elem(&b)) {
            if x.is_none() || y.is_none() || x == y {
                return;
            }
        }
        if self.eq_overload_accepts(&a, &b) || self.eq_overload_accepts(&b, &a) {
            return;
        }
        if self.instances_may_coincide(&a, &b) || self.containers_may_equal(&a, &b) {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::CrossTypeEquality {
                op: op.as_str().to_string(),
                left: a,
                right: b,
            },
            span: Some(span),
        });
    }

    /// 1 つのインスタンスが `a` の値でも `b` の値でもありうるか（型の同じ値は別の規則が見る）。
    ///
    /// trait 型の値は実行時にはそれを実装するクラスのインスタンスなので、`Shape` と `Sq` の比較は真になりうる
    /// （trait_equality_plan.md）。⚠ 以前は部分型の関係を見ず、`a == b`（`a: Shape`・`b: Sq`）が「決して真にならない」になった。
    ///
    /// - 片方がもう片方の部分型: クラスと実装する trait（型引数も見る）・例外の階層・Python のクラスの階層
    /// - どちらも trait で別の名前: 両方を実装するクラスがありうる（読み込んでいないモジュールが宣言してもよいので、
    ///   今あるクラスを数えて決めない）。`Exception` / `BaseException` は `Error` を実装したクラスを含むので trait と同じ扱い
    ///
    /// ⚠ クラスは trait しか継承できないので、互いに部分型でない 2 つのクラス（同じ trait を実装していても）と、trait と
    ///   それを実装しないクラスは重ならない。
    /// ⚠ クラスの型どうしだけを見る。`types_compatible` をそのまま使うと `int` と `float` の拡大のような、等値と関係の無い
    ///   規則を足したときに D-15 が弾く比較まで通ってしまう。
    fn instances_may_coincide(&self, a: &InferredType, b: &InferredType) -> bool {
        use InferredType as T;
        // テンプレートの具体化は、展開器が置いた普通のクラスとして見る（その基底の表を引く）。
        let nominal = |t: &T| match t {
            T::NamedInstance(_) => Some(t.clone()),
            T::GenericInstance { .. } => Some(match self.registry.instance_class(&t.to_string()) {
                Some(cls) => T::NamedInstance(cls.clone()),
                None => t.clone(),
            }),
            // クラスのインスタンスでない型は、ほかの規則が見る
            _ => None,
        };
        let (Some(a), Some(b)) = (nominal(a), nominal(b)) else {
            return false;
        };
        // trait なら名前。型引数は名前が同じときに部分型の判定が見る（`Box[int]` と `Box[str]` は重ならない）。
        let trait_name = |t: &T| match t {
            T::NamedInstance(name) | T::GenericInstance { name, .. }
                if self.registry.is_known_trait(name) || matches!(name.as_str(), "Exception" | "BaseException") =>
            {
                Some(name.clone())
            }
            _ => None,
        };
        if let (Some(x), Some(y)) = (trait_name(&a), trait_name(&b)) {
            if x != y {
                return true;
            }
        }
        self.type_matches_exact(&a, &b) || self.type_matches_exact(&b, &a)
    }

    /// 同じ種類の容器どうしで、要素どうしが等しくなりうるか（等値は要素で比べる）。⚠ 以前は型が完全に同じでなければ
    /// 「決して真にならない」にしたので、`mut c: list[Any] = [1]` の `c == [1]` がエラーだった（`Any` の要素は何とでも
    /// 等しくなりうる・known_bugs.md の #15）。
    /// ⚠ 要素の `__eq__` は見ない。容器の中の比較は同じクラスで中身が等しいかだけを見る（`values_eq`）ので、要素は
    ///   [`Self::instances_may_coincide`] で足りる（`list[Shape] == list[Sq]`・trait_equality_plan.md）。
    /// ⚠ 要素の数の型の違いは等しくならない（`[2] == [2.0]` は実行時に偽・容器の等値は要素の型まで見る）ので、数の族は混ぜない。
    fn containers_may_equal(&self, a: &InferredType, b: &InferredType) -> bool {
        use InferredType as T;
        let elements = |x: &T, y: &T| {
            Self::opaque_for_equality(x)
                || Self::opaque_for_equality(y)
                || x == y
                || self.instances_may_coincide(x, y)
                || self.containers_may_equal(x, y)
        };
        fn listish(t: &InferredType) -> Option<&InferredType> {
            match t {
                InferredType::ListOf(e) | InferredType::ListLikeOf(e) | InferredType::FixedListOf(e) => Some(e),
                _ => None,
            }
        }
        fn setish(t: &InferredType) -> Option<&InferredType> {
            match t {
                InferredType::SetOf(e) | InferredType::FrozenSetOf(e) => Some(e),
                _ => None,
            }
        }
        if let (Some(x), Some(y)) = (listish(a), listish(b)) {
            return elements(x, y);
        }
        if let (Some(x), Some(y)) = (setish(a), setish(b)) {
            return elements(x, y);
        }
        match (a, b) {
            (T::DictOf(ka, va), T::DictOf(kb, vb)) => elements(ka, kb) && elements(va, vb),
            (T::Tuple(xs), T::Tuple(ys)) => xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| elements(x, y)),
            _ => false,
        }
    }

    /// 等値比較で「判定材料が無い」とみなす型。
    ///
    /// ⚠ `Union` を含めてあるが、実際には `check_binop` の冒頭が `Union` 被演算子を
    /// `OperationOnUnion` で先に弾くのでここへは届かない（多重防御）。
    /// ⇒ 利用者の決定「`Option` 以外の `None` を弾く」は、
    /// **`Option` 側がもともと `is None` を使う**ことで成立している。
    /// ⚠ クラス（`NamedInstance` / `GenericInstance`）は**含めない**。変種 C は
    /// `__eq__` の宣言を見て判定する。
    /// `bare` が要素型の無いコンテナで、`other` が同じ種類のコンテナなら真（7-1）。要素型が無いので、要素が合うかは
    /// 実行してみないと分からない（等値は成り立ちうる）。
    fn bare_container_matches(bare: &InferredType, other: &InferredType) -> bool {
        use InferredType as T;
        let listish = |t: &T| {
            matches!(t, T::List | T::ListOf(_) | T::ListLike | T::ListLikeOf(_) | T::FixedList | T::FixedListOf(_))
        };
        match bare {
            T::List | T::ListLike | T::FixedList => listish(other),
            T::Set => matches!(other, T::Set | T::SetOf(_)),
            T::Dict => matches!(other, T::Dict | T::DictOf(..)),
            T::TupleAny => matches!(other, T::TupleAny | T::Tuple(_)),
            // 要素型を持つ・コンテナでない型は対象外（ほかの規則で判定する）
            _ => false,
        }
    }

    fn opaque_for_equality(ty: &InferredType) -> bool {
        use InferredType as T;
        matches!(
            ty,
            T::Unresolved
                | T::Any
                | T::Never
                | T::SelfType
                | T::Protocol(..)
                | T::Union(_)
                | T::Intersection(_)
                | T::Result(_, _)
                | T::Namespace(..)
                | T::PyNamespace(..)
                | T::TypeVal
                | T::TypeValOf(_)
        )
    }

    /// `owner` のクラスが `__eq__` を持ち、`other` を受け付けるか（変種 C）。
    ///
    /// ⚠ 継承チェーンを辿って探す（基底クラス・trait 由来の `__eq__` も有効）。
    /// ⚠ `fn __eq__(self, other: Any)` と書けば何とでも比較できる
    /// （利用者が「何と比べてもよい」と宣言したことになる）。
    fn eq_overload_accepts(&self, owner: &InferredType, other: &InferredType) -> bool {
        let Some((cls, subst)) = self.class_and_subst(owner) else {
            return false;
        };
        // trait 型の値は、trait が宣言した `__eq__` を見る（実装するクラスは必ず持つ）。クラスの表には trait 自身のメソッドが
        // 無い（⚠ 以前はクラスの表だけを見たので、`trait Num` が `__eq__(self, o: int)` を宣言していても `z: Num` の
        // `z == 1` が「決して真にならない」になった・trait_equality_plan.md）。
        let class_sigs = self.collect_class_method_sigs(cls.as_str());
        let trait_sigs = self.registry.trait_methods(cls.as_str());
        let Some(sigs) = class_sigs.get("__eq__").or_else(|| trait_sigs.and_then(|m| m.get("__eq__"))) else {
            return false;
        };
        sigs.iter().any(|sig| {
            // params[0] は self。比較対象は params[1]。
            match sig.params.get(1).and_then(|(_, t)| t.as_ref()) {
                None => true,
                Some(expected) => {
                    let expected = Self::subst_type_params(expected, &subst);
                    matches!(expected, InferredType::Any | InferredType::Unresolved)
                        || self.types_compatible(
                            other,
                            &expected,
                            super::type_utils::Site::Other,
                        )
                }
            }
        })
    }

    /// 算術・ビット演算の被演算子が演算可能かを検査する（Kind 3・タスク 4.4）。
    ///
    /// ⚠ **クラスは素通し。** `__add__` 等のダンダーメソッドで演算を定義できるので、
    /// `NamedInstance` / `GenericInstance` が片方にあれば可否を決められない
    /// （`ordered_comparable` が `NamedInstance` を常に許しているのと同じ方針）。
    /// ⚠ `Unresolved` / `Never` も判定材料が無いので素通し（取りこぼす方へ倒す）。
    fn check_arith(&mut self, op: &BinOp, lt: &InferredType, rt: &InferredType, span: Span) {
        use InferredType as T;
        // クラスの演算子メソッドの右辺（10-13）。可否は下の表では決めない（クラスは素通し）。
        if self.check_dunder_operand(op, lt, rt, span.clone()) {
            return;
        }
        let opaque = |t: &T| {
            matches!(
                t,
                T::Unresolved
                    | T::Never
                    | T::NamedInstance(_)
                    | T::GenericInstance { .. }
                    | T::SelfType
                    | T::Protocol(..)
                    | T::Intersection(_)
                    | T::Namespace(..)
                    | T::PyNamespace(..)
            )
        };
        if opaque(lt) || opaque(rt) {
            return;
        }
        if !matches!(Self::infer_binop_result(op, lt, rt), T::Unresolved) {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::IncompatibleBinOp {
                op: op.as_str().to_string(),
                left: lt.clone(),
                right: rt.clone(),
            },
            span: Some(span),
        });
    }

    /// 順序比較演算子 (`<`, `>`, `<=`, `>=`) の型整合性を検査し、不整合があればエラーを記録する。
    fn check_ordered_cmp(
        &mut self,
        lt: &InferredType,
        rt: &InferredType,
        op: &'static str,
        span: Span,
    ) {
        let bin_op = match op {
            "<" => BinOp::Lt,
            ">" => BinOp::Gt,
            "<=" => BinOp::LtEq,
            _ => BinOp::GtEq,
        };
        // クラスの `__lt__` などの右辺（10-13）。
        if self.check_dunder_operand(&bin_op, lt, rt, span.clone()) {
            return;
        }
        if !Self::ordered_comparable(lt, rt) {
            self.report_error(StaticTypeError::incompatible_cmp(
                lt.clone(),
                rt.clone(),
                op,
                span,
            ));
        }
    }

    /// 左辺がクラスで演算子メソッド（`__add__` など）を持つとき、**右辺がその仮引数に合うか**を
    /// 検査する（フェーズ10 10-13）。戻り値: 左辺が演算子メソッドを持つクラスだったか
    /// （`true` なら呼び出し側は組み込みの表での検査をしない）。
    ///
    /// ⚠ 以前はクラスが片側にあると素通しだった（`check_arith` の doc）ので、
    ///   `Money(100) + 5`（`fn __add__(self, let other: Money)`）が静的に通り、
    ///   `__add__` の中の `other.cents` で実行時の `AttributeError` になっていた（実測）。
    /// ⚠ 実行時は**左辺の**演算子メソッドを先に呼ぶ（`apply_binop_dyn`・仮引数の型が合わなければそこでエラー）ので、
    ///   左辺のメソッドの仮引数で検査する。右辺の反対側のメソッド（`__radd__` など）は、左辺に無いか左辺が
    ///   `NotImplemented` を返したときに実行時に試す（python_builtins_plan.md のタスク 6-12）。左辺に無い形はここでは
    ///   検査しない（クラスは素通し・`check_arith`）。
    /// ⚠ 多重定義は**どれか 1 つ**が受ければ通す。型の無い仮引数・仮引数の数が合わない形は
    ///   判定材料が無いので通す（誤検出をしない側）。
    /// ⚠ `==` / `!=`（`__eq__` / `__ne__`）は見ない。等値は異型でも「偽」を返すのが仕様。
    fn check_dunder_operand(
        &mut self,
        op: &BinOp,
        lt: &InferredType,
        rt: &InferredType,
        span: Span,
    ) -> bool {
        use InferredType as T;
        // `x in c` は右辺 `c` の `__contains__(x)`（レシーバと引数が入れ替わる・open_bugs.md の #45）
        let (written_l, written_r) = (lt, rt);
        let (lt, rt) = if matches!(op, BinOp::In | BinOp::NotIn) { (rt, lt) } else { (lt, rt) };
        let method = match op {
            BinOp::In | BinOp::NotIn => "__contains__",
            BinOp::Add => "__add__",
            BinOp::Sub => "__sub__",
            BinOp::Mul => "__mul__",
            BinOp::Div => "__truediv__",
            BinOp::FloorDiv => "__floordiv__",
            BinOp::Mod => "__mod__",
            BinOp::Pow => "__pow__",
            BinOp::BitAnd => "__and__",
            BinOp::BitOr => "__or__",
            BinOp::BitXor => "__xor__",
            BinOp::LShift => "__lshift__",
            BinOp::RShift => "__rshift__",
            BinOp::Lt => "__lt__",
            BinOp::Gt => "__gt__",
            BinOp::LtEq => "__le__",
            BinOp::GtEq => "__ge__",
            _ => return false,
        };
        let Some((class_name, subst)) = self.class_and_subst(lt) else {
            return false;
        };
        let Some(sigs) = self
            .registry
            .class_methods(class_name.as_str())
            .and_then(|m| m.get(method))
            .cloned()
        else {
            return false;
        };
        if matches!(rt, T::Unresolved | T::Never | T::Any) {
            return true;
        }
        let accepted = sigs.iter().any(|sig| {
            // 第 1 仮引数が `self`、第 2 仮引数が右辺。
            match sig.params.get(1) {
                Some((_, Some(pty))) => {
                    let pty = Self::subst_type_params(pty, &subst);
                    let site = if sig.param_mutable.get(1).copied().unwrap_or(false) {
                        super::type_utils::Site::MutParam
                    } else {
                        super::type_utils::Site::LetParam
                    };
                    self.types_compatible(rt, &pty, site)
                }
                _ => true,
            }
        });
        if !accepted {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::IncompatibleBinOp {
                    op: op.as_str().to_string(),
                    left: written_l.clone(),
                    right: written_r.clone(),
                },
                span: Some(span),
            });
        }
        true
    }

    /// 2 つの型が順序比較可能な組み合わせかどうかを判定する。
    /// `NamedInstance` は `__lt__` 等のダンダーメソッドを持つ可能性があるため常に許可する。
    fn ordered_comparable(lt: &InferredType, rt: &InferredType) -> bool {
        use InferredType::*;
        if matches!(lt, NamedInstance(_)) || matches!(rt, NamedInstance(_)) {
            return true;
        }
        match (lt, rt) {
            // list 同士・tuple 同士は要素ごと（python_builtins_plan.md のタスク 1-3・実行時は `seq_ordered_cmp`）。
            // ⚠ tuple は**短い方の長さまでのすべての位置**が比べられることを求める。実行時は最初に違う位置しか
            //   比べない（`(1, "a") < (2, 3)` は CPython でも真）が、どの位置で決まるかは値次第なので、
            //   比べられない位置がある組は静的に弾く（Arrow の `<` の厳しさに合わせる）。
            // ⚠ `[]`（要素型 `Never`）はどの list とも比べられる。素の `list` / `tuple`（Python 由来）は要素が分からないので通す。
            (ListOf(a), ListOf(b)) | (PyList(a), PyList(b)) => {
                matches!(**a, Never) || matches!(**b, Never) || Self::ordered_comparable(a, b)
            }
            (PySet(_), PySet(_)) => true,
            (List, List | ListOf(_)) | (ListOf(_), List) => true,
            (Tuple(a), Tuple(b)) => a.iter().zip(b).all(|(x, y)| Self::ordered_comparable(x, y)),
            (TupleAny, TupleAny | Tuple(_)) | (Tuple(_), TupleAny) => true,
            // set / frozenset どうしは包含関係（実行時は `apply_binop` の集合の比較・タスク 3-1）。
            (Set | SetOf(_) | FrozenSet | FrozenSetOf(_), Set | SetOf(_) | FrozenSet | FrozenSetOf(_)) => true,
            // 要素の `Union`（`[1, 2.5]` は `list[Union[int, float]]`）は、どの構成型も相手と比べられれば通す。
            // ⚠ 最上位の `Union` はここへ届かない（`check_binop` の冒頭が `OperationOnUnion` で弾く）。
            (Union(ts), _) => ts.iter().all(|t| Self::ordered_comparable(t, rt)),
            (_, Union(ts)) => ts.iter().all(|t| Self::ordered_comparable(lt, t)),
            _ => matches!(
                (lt, rt),
                (Unresolved, _)
                    | (_, Unresolved)
                    | (Int, Int)
                    | (Float, Float)
                    | (Int, Float)
                    | (Float, Int)
                    | (Str, Str)
                    | (Bytes, Bytes)
            ),
        }
    }

    /// 2 つの型の join（同じならその型・違えば `Union`）。連結演算と `and` / `or`（D-10）の
    /// 結果型に使う。
    ///
    /// ⚠⚠ **片方が `Unresolved` なら結果も `Unresolved`。** `join_elem_types`
    /// （コレクションリテラル用）はそう書いてあったのに、ここだけ `Union[bool, unknown]`
    /// のような**「半分だけ判っている」型**を作っていた。タスク 5.5 で条件を `bool` 厳密に
    /// したときに、`examples/apps/spider_render.ar`（import が解決しない単体解析）で
    /// `the condition of 'if' must be 'bool', got 'Union[bool, unknown]'` という
    /// **偽陽性**として表に出た。
    /// ⇒ 判らない側が混ざったら**全体が判らない**。2 つの join を同じ規則に揃える。
    fn join2(a: &InferredType, b: &InferredType) -> InferredType {
        if matches!(a, InferredType::Unresolved) || matches!(b, InferredType::Unresolved) {
            return InferredType::Unresolved;
        }
        if a == b {
            a.clone()
        } else {
            InferredType::Union(vec![a.clone(), b.clone()])
        }
    }

    /// 複合代入 `x <op>= v` の**二段検査**（決定 D-8・タスク 5.1）。
    ///
    /// ⚠⚠ **右辺 `v` を左辺型と直接照合してはいけない。** 格納されるのは `v` ではなく
    /// `x <op> v` の**結果**で、照合すると**両方向にずれる**（実測した反例）:
    ///
    /// | コード | 右辺を直接照合すると | 正しい判定 |
    /// |---|---|---|
    /// | `mut t: str = "a"; t *= 3` | ⛔ 誤って弾く（右辺は `int`） | ✅ 通す（`str * int` → `str`） |
    /// | `class Vec: fn __add__(..) -> str`, `v += Vec(2)` | ✅ 通してしまう（右辺は `Vec`） | ⛔ 弾く（結果が `str`） |
    ///
    /// ⇒ **検査 1**（Kind 3: `x <op> v` が可能か）→ 結果型 `R` → **検査 2**（`R` → `typeof(x)`）。
    ///
    /// `target` はエラー文言に出す左辺の綴り（`x` / `c.n`）。
    pub(super) fn check_compound_assign(
        &mut self,
        target: &str,
        op: &BinOp,
        lt: &InferredType,
        rt: &InferredType,
        value: Option<&crate::ast::Expr>,
        span: Option<Span>,
    ) {
        // 右辺の `uint` は `int` にしてから使う（open_bugs.md #1）。⚠ 左辺の変数（`u += 1`）は呼ぶ側（`Stmt::CompoundAssign`）が
        // 文にフラグを付けて `int` にして渡す。属性・添字の左辺（`c.u += 1`）は `uint` のまま届き、下の検査 1 がエラーにする
        let rt = &match value {
            Some(v) => self.uint_operand(op, v, rt.clone()),
            None => rt.clone(),
        };
        // ── 検査 1: 演算そのものの可否（Kind 3）─────────────────────────────
        //
        // ⚠⚠ 以前は複合代入から `check_binop` を**一度も呼んでいなかった**。`x + "s"` は
        //    タスク 4.4 で静的エラーになったのに、`x += "s"` は実行時まで判らなかった
        //    （検体 `B6` / `F2` が `RUNTIME` だった理由）。
        self.check_binop(op, lt, rt, span.clone().unwrap_or_else(Span::unknown));
        // ── 検査 2: 結果型が左辺へ代入できるか（Kind 1）──────────────────────
        let result = Self::int_pow_result(op, lt, rt, value, self.binop_result_type(op, lt, rt));
        // 判定材料が無い型は取りこぼす方へ倒す（`check_arith` と同じ方針）。
        if matches!(
            result,
            InferredType::Unresolved | InferredType::Never | InferredType::Any
        ) || matches!(
            lt,
            InferredType::Unresolved | InferredType::Never | InferredType::Any
        ) {
            return;
        }
        // ⚠ テンプレートクラスの型変数は具体型と突き合わせられない（`mentions_type_param`）。
        if self.mentions_type_param(lt) || self.mentions_type_param(&result) {
            return;
        }
        // ⚠ 代入先は記憶域なので `Site::Other`（`__cast__` は挿入されない・タスク 4.3）。
        if self.types_compatible(&result, lt, super::type_utils::Site::Other) {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::CompoundAssignResultMismatch {
                target: target.to_string(),
                op: op.as_str().to_string(),
                result,
                expected: lt.clone(),
            },
            span,
        });
    }

    /// `int ** int` の結果の型（known_bugs.md #44・利用者の決定 2026-11-26）: 指数が負でない整数のリテラルなら `int`、ほかは `int | float`
    /// （CPython と同じく、負の指数は `float` を返す: `2 ** -1` は `0.5`）。`int` の変数へ入れるには明示のダウンキャストが要る。
    /// ⚠ 以前は常に `int` で、`let x: int = 2 ** -1` が型検査を通り、VM では `0.5`（`float`）が入り、コンパイル済みは `0` に切り捨てた。
    pub(super) fn int_pow_result(
        op: &BinOp,
        lt: &InferredType,
        rt: &InferredType,
        exponent: Option<&crate::ast::Expr>,
        result: InferredType,
    ) -> InferredType {
        let int = |t: &InferredType| matches!(t, InferredType::Int);
        let nonneg_literal = matches!(exponent, Some(crate::ast::Expr::Int(n)) if *n >= 0);
        if matches!(op, BinOp::Pow) && int(lt) && int(rt) && int(&result) && !nonneg_literal {
            return InferredType::Union(vec![InferredType::Int, InferredType::Float]);
        }
        result
    }

    /// 二項演算の結果型を、**クラスの演算子メソッドも見て**求める（D-9）。
    ///
    /// ⚠ [`Self::infer_binop_result`] は組み込みの表だけを見るので、クラスが左辺だと
    /// `Unresolved`（＝判定不能）を返す。複合代入の検査 2 はそこで止まってしまうため、
    /// **宣言された戻り値型**を引く経路をここに足した（決定 D-9 の「クラスは `__add__` 等の
    /// 宣言戻り値型を使う」）。
    ///
    /// ⚠⚠ **ダンダー名は実行時の対応表と一致させること**（`interpreter/ops/operators.rs`）。
    /// `Div` は `__truediv__`、`FloorDiv` は `__floordiv__`、ビット演算は
    /// `__and__` / `__or__` / `__xor__` / `__lshift__` / `__rshift__`。
    /// 演算子名から素直に綴った名前（`Div` なら「div」、`BitAnd` なら「bitand」）は
    /// **どれも実在しない**ので、推測で書かずに実行時の表を読むこと。
    /// ずれると静的に見ている演算と実行時に走る演算が食い違う。
    fn binop_result_type(
        &self,
        op: &BinOp,
        lt: &InferredType,
        rt: &InferredType,
    ) -> InferredType {
        let (class_name, subst) = match self.class_and_subst(lt) {
            Some(pair) => pair,
            None => return Self::infer_binop_result(op, lt, rt),
        };
        let method = match op {
            BinOp::Add => "__add__",
            BinOp::Sub => "__sub__",
            BinOp::Mul => "__mul__",
            BinOp::Div => "__truediv__",
            BinOp::FloorDiv => "__floordiv__",
            BinOp::Mod => "__mod__",
            BinOp::Pow => "__pow__",
            BinOp::BitAnd => "__and__",
            BinOp::BitOr => "__or__",
            BinOp::BitXor => "__xor__",
            BinOp::LShift => "__lshift__",
            BinOp::RShift => "__rshift__",
            _ => return InferredType::Unresolved,
        };
        let sigs = match self.registry.class_methods(class_name.as_str()) {
            Some(m) => match m.get(method) {
                Some(sigs) => sigs,
                // ⚠ 演算子メソッドを持たないクラスは**実行時に落ちる**が、ここでは
                //   判定材料が無い扱いにする。可否は検査 1（`check_arith`）の担当で、
                //   そちらもクラスは素通しにしている（`__add__` の有無だけでは
                //   trait 由来の実装や動的な生成を見落とすため）。
                None => return InferredType::Unresolved,
            },
            None => return InferredType::Unresolved,
        };
        // ⚠ オーバーロードがあると実引数で選ぶ必要がある（タスク 5.7）。それまでは
        //   **1 本しか無いときだけ**戻り値型を使う（誤った分岐の戻り値で弾かないため）。
        if sigs.len() != 1 {
            return InferredType::Unresolved;
        }
        match &sigs[0].return_type {
            Some(t) => Self::subst_type_params(t, &subst),
            None => InferredType::Unresolved,
        }
    }

    /// `py_list` / `py_dict` / `py_set`（中身は CPython のオブジェクト・pandas_import_plan.md の D-12・2-7）の演算の結果の型。どちらの辺も
    /// それらでなければ `None`。演算は Python の意味で、**同じ種類どうし**だけ（`py_list + list` は `Unresolved`＝エラー。Arrow の
    /// list は `=>` で写す）。
    /// - `py_list`: `+`（連結）・`*` int・比較（要素ごと）
    /// - `py_set`: `|` `^`（要素は join）・`&` `-`（左の要素）・比較（包含関係）
    /// - `py_dict`: `|`（併合）・`==` / `!=`
    /// - `in` / `not in` / `===` / `and` / `or` は一般の規則（`None` を返す）
    fn py_collection_binop(op: &BinOp, lt: &InferredType, rt: &InferredType) -> Option<InferredType> {
        use InferredType::*;
        let is_py = |t: &InferredType| matches!(t, PyList(_) | PyDict(..) | PySet(_));
        if !is_py(lt) && !is_py(rt) {
            return Option::None;
        }
        if matches!(op, BinOp::In | BinOp::NotIn | BinOp::RefEq | BinOp::And | BinOp::Or) {
            return Option::None;
        }
        let compare = matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq);
        let r = match (op, lt, rt) {
            (BinOp::Add, PyList(a), PyList(b)) => PyList(Box::new(Self::join2(a, b))),
            (BinOp::Mul, PyList(a), Int) | (BinOp::Mul, Int, PyList(a)) => PyList(a.clone()),
            (_, PyList(_), PyList(_)) | (_, PySet(_), PySet(_)) if compare => Bool,
            (BinOp::Eq | BinOp::NotEq, PyDict(..), PyDict(..)) => Bool,
            (BinOp::BitOr | BinOp::BitXor, PySet(a), PySet(b)) => PySet(Box::new(Self::join2(a, b))),
            (BinOp::BitAnd | BinOp::Sub, PySet(a), PySet(_)) => PySet(a.clone()),
            (BinOp::BitOr, PyDict(ak, av), PyDict(bk, bv)) => {
                PyDict(Box::new(Self::join2(ak, bk)), Box::new(Self::join2(av, bv)))
            }
            _ => Unresolved,
        };
        Some(r)
    }

    /// 二項演算子と両辺の型から演算結果の型を推論して返す。
    ///
    /// ⚠⚠ **「結果型」と「可否」を同時に決める**（決定 D-9）。`Unresolved` は
    /// 「この組み合わせは演算できない」を意味し、`check_arith` がそれをエラーにする。
    pub(super) fn infer_binop_result(
        op: &BinOp,
        lt: &InferredType,
        rt: &InferredType,
    ) -> InferredType {
        use InferredType::*;
        if *lt == Any || *rt == Any {
            return Unresolved;
        }
        if matches!(lt, Union(_)) || matches!(rt, Union(_)) {
            return Unresolved;
        }
        // ── set 同士の演算（`|` `&` `^` `-`）───────────────────────────────────
        //
        // ⚠⚠ **素の `Set` だけ見てはいけない。** タスク 2.7 以降 set リテラルは
        //    `SetOf(T)` に推論されるので、`*lt == Set` だけだと `set[int] | set[int]` が
        //    この分岐を外れてビット演算の表へ落ち、**偽エラー**になる
        //    （`collections/collection.ar` が実際に落ちた）。
        // ⚠ 要素型も返す（D-9）。`|` `^` は両方の要素が現れるので join、
        //    `&` `-` は結果が左辺の部分集合なので左辺の要素型。
        // ⚠ 戻り値を明示する。`Some(None)` だけでは内側の型が決まらない。
        //    外側 `Some` = set である／内側 `Some` = 要素型が判っている。
        // ⚠⚠ **`use InferredType::*` が効いているので `None` は `InferredType::None` に
        //    解決される。** `Option` の `None` は `Option::None` と明示すること
        //    （ここで 1 度コンパイルエラーにして気づいた）。
        // ⚠ frozenset も同じ（タスク 3-1）。結果は**左の種類**（`frozenset | set` は frozenset・実行時と同じ）。
        //   大小比較は包含関係（`a <= b`）で bool。
        let set_elem = |t: &InferredType| -> Option<Option<InferredType>> {
            match t {
                Set | FrozenSet => Some(Option::None),
                SetOf(e) | FrozenSetOf(e) => Some(Some((**e).clone())),
                _ => Option::None,
            }
        };
        if let Some(r) = Self::py_collection_binop(op, lt, rt) {
            return r;
        }
        if let (Some(a), Some(b)) = (set_elem(lt), set_elem(rt)) {
            let frozen = matches!(lt, FrozenSet | FrozenSetOf(_));
            let of = |e: InferredType| if frozen { FrozenSetOf(Box::new(e)) } else { SetOf(Box::new(e)) };
            let bare = if frozen { FrozenSet } else { Set };
            return match op {
                BinOp::BitOr | BinOp::BitXor => match (a, b) {
                    (Some(x), Some(y)) => of(Self::join2(&x, &y)),
                    _ => bare,
                },
                BinOp::BitAnd | BinOp::Sub => match a {
                    Some(x) => of(x),
                    Option::None => bare,
                },
                BinOp::Eq | BinOp::NotEq | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq => Bool,
                _ => Unresolved,
            };
        }
        match op {
            BinOp::Eq
            | BinOp::RefEq
            | BinOp::NotEq
            | BinOp::Lt
            | BinOp::Gt
            | BinOp::LtEq
            | BinOp::GtEq
            | BinOp::In
            | BinOp::NotIn => Bool,
            // ── `and` / `or` は**被演算子型の join**（決定 D-10・タスク 2.5）──────
            //
            // ⚠⚠ **以前は無条件 `Bool` と宣言していた。** しかし実行時は
            //    **被演算子をそのまま返す**（Python 流 `a and b` は a か b を返す）ので、
            //    静的には `Bool` と言いながら実行時には非 bool が入る **嘘**になっていた:
            //      let a: int = 1
            //      let b: int = 2
            //      let r: bool = a and b    # 静的に通る
            //      print(r)                 # 2   ← bool 変数に int が入る
            //    `__cast__` に続く 2 件目の「型検査が嘘をつく」箇所だった。
            //
            // ⚠ **実行時の意味論は変えない**（案 (a)）。結果型を正直にするだけ。
            //    `x = a or default` の定番が書けなくなる案 (b) は採らなかった。
            // ⚠⚠ これは **D-12（`if`/`while` の条件を `bool` 厳密に）の前提**。
            //    結果型が `Bool` のままだと、条件を厳密にしても `if a and b:`（非 bool）が
            //    静的に通ってしまう。
            // ⚠ `Any` / `Union` の被演算子はこの関数の冒頭で `Unresolved` に落ちている
            //    （`check_binop` が `OperationOnAny` / `OperationOnUnion` を報告済み）ので、
            //    ここで `Union` が入れ子になることはない。
            // ⚠⚠ **join は `join2` に寄せる**（タスク 5.5）。ここには同じ規則の
            //    **3 つ目の写し**が書いてあり、`Unresolved` を潰さないまま
            //    `Union[bool, unknown]` を作っていた。タスク 5.5 で条件を `bool` 厳密に
            //    したときに `examples/apps/spider_render.ar`（import が解決しない単体解析）で
            //    **偽陽性**として表に出た。
            // ⚠ `Unresolved` を返しても `check_arith` の対象外（`check_binop` の
            //   `And`/`Or` は `_ => {}` に落ちる）なので、可否の誤判定にはならない。
            BinOp::And | BinOp::Or => Self::join2(lt, rt),
            // ── 算術・ビット演算（タスク 4.4 で**実測に合わせて正確にした**）────────
            //
            // ⚠⚠ **ここは「結果型」と同時に「可否」も決める**（決定 D-9）。`Unresolved` を
            //    返した組み合わせが `check_arith` でエラーになるので、**取りこぼしは
            //    偽陽性に直結する**。以前は
            //      - `Add` が list / tuple の連結を知らなかった（`[1] + [2]` が Unresolved）
            //      - `Mul` が `str * int` / `list * int` を知らなかった
            //      - `Mod` が `str % 任意`（書式化）を知らなかった
            //      - `Div` が**無条件 `Float`**（`"a" / 2` を見逃す）
            //      - ビット演算が**無条件 `Int`**（`1.5 & 2` / `"a" & 1` を見逃す）
            //    ⇒ 実行時の挙動を 1 つずつ実測して表を作り直した（下のコメントが根拠）。
            // ⚠ `set` 同士は関数冒頭の専用分岐で先に処理される（`|` `&` `^` `-` `==`）。
            BinOp::Add => match (lt, rt) {
                (Int, Int) => Int,
                (Float, Float) | (Int, Float) | (Float, Int) => Float,
                (Complex, Complex)
                | (Complex, Float) | (Float, Complex)
                | (Complex, Int)   | (Int, Complex) => Complex,
                (Str, Str) => Str,
                // bytes の連結（タスク 3-1）。`b"a" + "b"` は TypeError（CPython と同じ）。
                (Bytes, Bytes) => Bytes,
                // 実測: `[1] + [2]` → `[1, 2]` ／ `(1,) + (2,)` → `(1, 2)`
                // ⚠ 要素型は合成する（連結なのでどちらの要素も現れる）。
                (ListOf(a), ListOf(b)) => ListOf(Box::new(Self::join2(a, b))),
                (List, ListOf(_)) | (ListOf(_), List) | (List, List) => List,
                (Tuple(a), Tuple(b)) => {
                    let mut v = a.clone();
                    v.extend(b.iter().cloned());
                    Tuple(v)
                }
                // ⚠ 実測: `{1} + {2}` は **TypeError**（set の連結は無い）。
                _ => Unresolved,
            },
            BinOp::Sub => match (lt, rt) {
                (Int, Int) => Int,
                (Float, Float) | (Int, Float) | (Float, Int) => Float,
                (Complex, Complex)
                | (Complex, Float) | (Float, Complex)
                | (Complex, Int)   | (Int, Complex) => Complex,
                // 実測: `"ab" - "a"` / `[1] - [2]` は TypeError
                _ => Unresolved,
            },
            BinOp::Mul => match (lt, rt) {
                (Int, Int) => Int,
                (Float, Float) | (Int, Float) | (Float, Int) => Float,
                (Complex, Complex)
                | (Complex, Float) | (Float, Complex)
                | (Complex, Int)   | (Int, Complex) => Complex,
                // 実測: `"ab" * 2` / `2 * "ab"` → "abab" という文字列（`"a" * 1.5` は TypeError）
                (Str, Int) | (Int, Str) => Str,
                (Bytes, Int) | (Int, Bytes) => Bytes,
                // 実測: `[1] * 2` → `[1, 1]` ／ `(1,) * 2` → `(1, 1)`
                (ListOf(a), Int) => ListOf(a.clone()),
                (Int, ListOf(a)) => ListOf(a.clone()),
                (List, Int) | (Int, List) => List,
                (Tuple(a), Int) | (Int, Tuple(a)) => Tuple(a.clone()),
                _ => Unresolved,
            },
            // 実測: `1.5 ** 2` → 2.25 ／ `"ab" ** 2` は TypeError
            BinOp::Pow => match (lt, rt) {
                (Int, Int) => Int,
                (Float, Float) | (Int, Float) | (Float, Int) => Float,
                _ => Unresolved,
            },
            // 実測: `1 / 2` → 0.5 ／ **`"a" / 2` は TypeError**（以前は無条件 Float だった）
            BinOp::Div => match (lt, rt) {
                (Complex, Complex)
                | (Complex, Float) | (Float, Complex)
                | (Complex, Int)   | (Int, Complex) => Complex,
                (Int, Int) | (Float, Float) | (Int, Float) | (Float, Int) => Float,
                _ => Unresolved,
            },
            // 実測: `1 // 2` → 0 ／ `1.5 // 2` → 1.0（float が混ざれば float・python_builtins_plan.md のタスク 1-2。
            //       以前は TypeError だった）
            BinOp::FloorDiv => match (lt, rt) {
                (Int, Int) => Int,
                (Float, Float) | (Int, Float) | (Float, Int) => Float,
                _ => Unresolved,
            },
            // 実測: `1 % 2` → 1 ／ `1.5 % 2` → 1.5（float・タスク 1-2）／ **`"a" % 2` → `a`・`"a" % 2.5` → `a`**（書式化）
            //       `2 % "a"` は TypeError
            BinOp::Mod => match (lt, rt) {
                (Int, Int) => Int,
                (Float, Float) | (Int, Float) | (Float, Int) => Float,
                (Str, _) => Str,
                _ => Unresolved,
            },
            // 実測: `1 & 2` → 0 ／ **`1.5 & 2` / `"a" & 1` は TypeError**
            //       （以前は無条件 `Int` だった）。set 同士は冒頭の専用分岐。
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::LShift | BinOp::RShift => {
                match (lt, rt) {
                    (Int, Int) => Int,
                    _ => Unresolved,
                }
            }
        }
    }
}
