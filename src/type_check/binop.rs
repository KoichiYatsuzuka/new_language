use std::collections::HashMap;

use crate::ast::BinOp;
use crate::token::Span;

use super::errors::{OperationError, StaticTypeError, TypeErrorKind};
use super::types::{FnSig, InferredType};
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
                if self.is_python_value(python) && !arrow_container && crate::type_check::builtin_method_types::arrow_collection_as_python(other).is_some() {
                    self.check_no_arrow_collection_to_python(other, format!("operand of `{}` with `{python}`", op.as_str()));
                    return;
                }
            }
        }
        if *lt == InferredType::Any || *rt == InferredType::Any {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Operation(OperationError::OperationOnAny {
                    op: op.as_str().to_string(),
                }),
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
                kind: TypeErrorKind::Operation(OperationError::OperationOnUnion {
                    union_type: union_ty.to_string(),
                    op: op.as_str().to_string(),
                }),
                span: Some(span),
            });
            return;
        }
        if let Some((new_type, base)) = self.new_type_operand(op, lt, rt) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Operation(OperationError::NewTypeOperand { new_type, op: op.as_str().to_string(), base }),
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

    /// `lt op rt` のどちらかが利用者の `new_type` の値で、演算子のメソッドがどちらにも無ければ、その型と元の型（open_bugs.md #181）。
    /// `==` / `!=` は同じ `new_type` どうしなら値の部分を比べる（違う型は `check_equality`）ので見ない。
    fn new_type_operand(&self, op: &BinOp, lt: &InferredType, rt: &InferredType) -> Option<(InferredType, String)> {
        let base_of = |t: &InferredType| self.user_new_type_base(t).map(|b| (t.clone(), b));
        let lacks = |t: &InferredType, m: &str| self.operators_known(t) && !self.is_python_value(t) && self.operator_method_result(t, m, None).is_none();
        match op {
            BinOp::Eq | BinOp::NotEq => None,
            BinOp::In | BinOp::NotIn => {
                base_of(rt).filter(|_| ["__contains__", "__iter__", "__getitem__"].iter().all(|m| lacks(rt, m)))
            }
            // `"%s" % 値` は書式化（演算子のメソッドを引かない）
            BinOp::Mod if *lt == InferredType::Str => None,
            _ => {
                let (forward, reflected) = op.dunder_pair()?;
                base_of(lt).or_else(|| base_of(rt)).filter(|_| lacks(lt, forward) && lacks(rt, reflected))
            }
        }
    }

    /// 利用者の `new_type`（`Meter`）の値の型なら、元の型の書き方（`float`）。演算子を持たない `new_type` を元にしたものは、いちばん元の型。
    pub(super) fn user_new_type_base(&self, ty: &InferredType) -> Option<String> {
        let InferredType::NamedInstance(name) = ty else { return None };
        let mut base = self.registry.new_type_original(name).filter(|_| !crate::builtin_names::is_builtin_new_type(name))?;
        while let Some(next) = self.registry.new_type_original(base) {
            base = next;
        }
        Some(base.to_string())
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
            // `x in a`（`a` のクラスが `__contains__` も反復のメソッドも持たない）は、実行時に必ず `TypeError`（open_bugs.md #184）
            if self.instance_lacks(rt, &["__contains__", "__iter__"]) {
                let kind = TypeErrorKind::Operation(OperationError::NotIterable { ty: rt.clone() });
                return self.report_error(StaticTypeError { kind, span: Some(span) });
            }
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
                    if !matches!(lt, T::Int | T::Bytes) && !crate::type_check::binop_types::opaque_for_equality(lt) {
                        self.report_error(StaticTypeError {
                            kind: TypeErrorKind::Operation(OperationError::CrossTypeEquality {
                                op: op.as_str().to_string(),
                                left: lt.clone(),
                                right: T::Bytes,
                            }),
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
        if crate::type_check::binop_types::opaque_for_equality(&a) || crate::type_check::binop_types::opaque_for_equality(&b) {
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
        if crate::type_check::binop_types::bare_container_matches(&a, &b) || crate::type_check::binop_types::bare_container_matches(&b, &a) {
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
            kind: TypeErrorKind::Operation(OperationError::CrossTypeEquality {
                op: op.as_str().to_string(),
                left: a,
                right: b,
            }),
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
                if self.registry.is_known_trait(name) || matches!(&*crate::module_path::shown_type(name), "Exception" | "BaseException") =>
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
            crate::type_check::binop_types::opaque_for_equality(x)
                || crate::type_check::binop_types::opaque_for_equality(y)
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
                    let expected = crate::type_check::type_subst::subst_type_params(expected, &subst);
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

    /// `lt op rt` の片方がクラスのインスタンスで、演算子のメソッドを左（`__add__`）も右（`__radd__`）も持たないと言えるか（実行時に必ず
    /// `TypeError`・open_bugs.md #184）。`"%s" % 値` は書式化なので偽。
    fn no_operator_method(&self, op: &BinOp, lt: &InferredType, rt: &InferredType) -> bool {
        let class = |t: &InferredType| matches!(t, InferredType::NamedInstance(_) | InferredType::GenericInstance { .. });
        let Some((forward, reflected)) = op.dunder_pair() else { return false };
        if !(class(lt) || class(rt)) || matches!(op, BinOp::Mod) && *lt == InferredType::Str {
            return false;
        }
        let lacks = |t: &InferredType, m: &str| match class(t) {
            true => self.instance_lacks(t, &[m]),
            false => self.operators_known(t) && !self.is_python_value(t),
        };
        // 同じクラスどうしの算術は、右のメソッドを試さない（実行時の `binop_by_dunders` と同じ・大小の比較は試す）
        let ordered = matches!(op, BinOp::Lt | BinOp::Gt | BinOp::LtEq | BinOp::GtEq);
        let same = lt == rt && !ordered && !matches!(lt, InferredType::NamedInstance(n) if self.registry.is_known_trait(n));
        lacks(lt, forward) && (same || lacks(rt, reflected))
    }

    /// 算術・ビット演算の被演算子が演算可能かを検査する（Kind 3・タスク 4.4）。
    ///
    /// ⚠ クラスは `__add__` 等のメソッドで演算を定義できるので、どちらの側もメソッドを持たないと言えるときだけエラーにする
    /// （[`Self::no_operator_method`]・open_bugs.md #184。以前は片方がクラスなら素通しだった）。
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
            if !self.no_operator_method(op, lt, rt) {
                return;
            }
        } else if !matches!(crate::type_check::binop_types::infer_binop_result(op, lt, rt), T::Unresolved) {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Operation(OperationError::IncompatibleBinOp {
                op: op.as_str().to_string(),
                left: lt.clone(),
                right: rt.clone(),
            }),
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
        if !crate::type_check::binop_types::ordered_comparable(lt, rt) || self.no_operator_method(&bin_op, lt, rt) {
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
            BinOp::Eq | BinOp::NotEq => return false,
            _ => match op.dunder_pair() {
                Some((forward, _)) => forward,
                None => return false,
            },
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
        let accepted = sigs.iter().any(|sig| self.operand_fits(sig, &subst, rt));
        if !accepted {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Operation(OperationError::IncompatibleBinOp {
                    op: op.as_str().to_string(),
                    left: written_l.clone(),
                    right: written_r.clone(),
                }),
                span: Some(span),
            });
        }
        true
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
        let (_, rt) = &self.dunder_operands(op, (None, lt.clone()), (value, rt.clone()));
        // ── 検査 1: 演算そのものの可否（Kind 3）─────────────────────────────
        //
        // ⚠⚠ 以前は複合代入から `check_binop` を**一度も呼んでいなかった**。`x + "s"` は
        //    タスク 4.4 で静的エラーになったのに、`x += "s"` は実行時まで判らなかった
        //    （検体 `B6` / `F2` が `RUNTIME` だった理由）。
        self.check_binop(op, lt, rt, span.clone().unwrap_or_else(Span::unknown));
        // ── 検査 2: 結果型が左辺へ代入できるか（Kind 1）──────────────────────
        let result = crate::type_check::binop_types::int_pow_result(op, lt, rt, value, self.binop_result_type(op, lt, rt));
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
            kind: TypeErrorKind::Operation(OperationError::CompoundAssignResultMismatch {
                target: target.to_string(),
                op: op.as_str().to_string(),
                result,
                expected: lt.clone(),
            }),
            span,
        });
    }

    /// 演算子のメソッドへ渡る側の被演算子を、仮引数の型へ変える（`new_type` の値の部分・`__cast__`・関数の `let` 仮引数と同じ規則）。
    /// 変える式にフラグを付け、変えた後の型にして返す（式が無い・変えずに受ける・変えられないなら型はそのまま）。左の `__add__` が
    /// 右を、`in` は右の `__contains__` が左を、左がメソッドを持たなければ右の `__radd__` が左を受ける。
    /// ⚠ 以前は変えなかったので、`new_type P2: V2` の `b * b`（`__mul__(let self, let o: V2)`）が静的なエラーか、オーバーロードなら実行時に
    ///   別の定義が走った（open_bugs.md の #63・2026-12-23）。
    /// ⚠ `==` / `!=` は見ない（`check_dunder_operand` と同じ。実行時のオーバーロードの選択が変える）。
    pub(super) fn dunder_operands(
        &mut self,
        op: &BinOp,
        left: (Option<&crate::ast::Expr>, InferredType),
        right: (Option<&crate::ast::Expr>, InferredType),
    ) -> (InferredType, InferredType) {
        self.check_let_operand(op, (left.0, &left.1), (right.0, &right.1));
        if matches!(op, BinOp::In | BinOp::NotIn) {
            let l = self.dunder_operand("__contains__", &right.1, left);
            return (l, right.1);
        }
        let Some((forward, reflected)) = op.dunder_pair().filter(|_| !matches!(op, BinOp::Eq | BinOp::NotEq)) else {
            return (left.1, right.1);
        };
        let has_forward = self.class_and_subst(&left.1).is_some_and(|(c, _)| self.operator_method_sigs(&c, forward).is_some());
        if has_forward {
            let r = self.dunder_operand(forward, &left.1, right);
            return (left.1, r);
        }
        let l = self.dunder_operand(reflected, &right.1, left);
        (l, right.1)
    }

    /// [`Self::dunder_operands`] の 1 つ分: `recv` の演算子のメソッド `method` へ渡す被演算子（式と型）の、変えた後の型。
    fn dunder_operand(
        &mut self,
        method: &str,
        recv: &InferredType,
        (expr, ty): (Option<&crate::ast::Expr>, InferredType),
    ) -> InferredType {
        // 変えて渡せるのはクラスのインスタンスだけ
        let (Some(expr), InferredType::NamedInstance(_)) = (expr, &ty) else { return ty };
        let Some((class, subst)) = self.class_and_subst(recv) else { return ty };
        let Some(sigs) = self.operator_method_sigs(&class, method) else { return ty };
        let params: Vec<(InferredType, bool)> = sigs
            .iter()
            .filter_map(|s| s.params.get(1).map(|(_, t)| (t, s.param_mutable.get(1).copied().unwrap_or(false))))
            // 型の無い仮引数は何でも受ける
            .map(|(t, m)| (t.as_ref().map_or(InferredType::Any, |t| crate::type_check::type_subst::subst_type_params(t, &subst)), m))
            .collect();
        let direct = |t: &InferredType| *t == InferredType::Any || self.types_compatible(&ty, t, super::type_utils::Site::Other);
        if params.iter().any(|(t, _)| direct(t)) {
            return ty;
        }
        let Some((param, _)) = params.iter().find(|(t, mutable)| !mutable && self.converts_for_param(&ty, t)) else { return ty };
        if self.accept_as_base(expr, &ty, param) {
            return param.clone();
        }
        self.mark_arg_cast(Some(expr), &ty, param, false);
        match expr.node_id().is_some_and(|id| self.annotations.arg_cast(id).is_some()) {
            true => param.clone(),
            false => ty,
        }
    }

    /// 演算子のメソッドの宣言 `sig` が、相手の型 `arg` を受けるか（第 1 仮引数は `self`・型の無い仮引数は受ける）。
    pub(super) fn operand_fits(&self, sig: &FnSig, subst: &HashMap<String, InferredType>, arg: &InferredType) -> bool {
        use super::type_utils::Site;
        let Some((_, Some(param))) = sig.params.get(1) else {
            return true;
        };
        let param = crate::type_check::type_subst::subst_type_params(param, subst);
        let site = if sig.param_mutable.get(1).copied().unwrap_or(false) { Site::MutParam } else { Site::LetParam };
        self.types_compatible(arg, &param, site)
    }

    /// クラス（か trait）`class` の演算子のメソッド `method` の宣言。自分の宣言が無ければ、実装する trait の宣言を引く。
    pub(super) fn operator_method_sigs(&self, class: &str, method: &str) -> Option<Vec<FnSig>> {
        let own = self.registry.class_methods(class).and_then(|m| m.get(method));
        let own = own.or_else(|| self.registry.trait_methods(class).and_then(|m| m.get(method)));
        own.cloned().or_else(|| {
            let bases = self.registry.class_bases(class).unwrap_or(&[]).to_vec();
            bases.iter().find_map(|b| self.operator_method_sigs(b, method))
        })
    }

    /// `recv` のクラスが演算子のメソッド `method` を持てば、宣言した戻り値の型。`arg` は相手の型（単項演算子なら `None`）で、
    /// オーバーロードはそれを受けるものだけを見る。
    ///
    /// - `None`: クラスでないか、メソッドを持たない
    /// - `Some(Unresolved)`: 持つが、結果の型が 1 つに決まらない。戻り値が `Any` の宣言（`NotImplemented` を返して相手に譲る書き方）も同じ
    pub(super) fn operator_method_result(
        &self,
        recv: &InferredType,
        method: &str,
        arg: Option<&InferredType>,
    ) -> Option<InferredType> {
        use InferredType as T;
        // 宣言の中の `Self` はレシーバの型（メソッドの呼び出しと同じ・表に入っている）
        let (class, subst) = self.class_and_subst(recv)?;
        let sigs = self.operator_method_sigs(&class, method)?;
        // 型引数を書かないテンプレートのクラス（クラスの本体の `self`）は型変数が何か分からないので、`Box[T]` を返すメソッドの結果は決めない
        let unknown_params = match recv {
            T::NamedInstance(c) => self.registry.template_params(c).unwrap_or(&[]).to_vec(),
            _ => Vec::new(),
        };
        let mentions_params = |t: &T| crate::type_check::type_subst::mentions_any_name(t, &unknown_params);
        let mut results = sigs
            .iter()
            .filter(|sig| arg.is_none_or(|a| self.operand_fits(sig, &subst, a)))
            .map(|sig| sig.return_type.as_ref().filter(|t| !mentions_params(t)))
            .map(|ret| ret.map(|t| crate::type_check::type_subst::subst_type_params(t, &subst)));
        let first = results.next().flatten().unwrap_or(T::Unresolved);
        let decided = first != T::Any && results.all(|r| r.as_ref() == Some(&first));
        Some(if decided { first } else { T::Unresolved })
    }

    /// 二項演算の結果型を、**クラスの演算子メソッドも見て**求める（D-9）。
    ///
    /// 組み込みの型どうしは [`crate::type_check::binop_types::infer_binop_result`] の表。どちらかの側がクラスで演算子のメソッドを持てば、
    /// その**宣言した戻り値の型**。実行時は左のメソッドを先に呼び、`NotImplemented` が返るか左に無ければ右の反対側のメソッド
    /// （`__radd__` など）を呼ぶ（`binop_by_dunders`）ので、両方があって型が違うなら 1 つに決めない（`Unresolved`）。
    /// ⚠ 以前は複合代入（`v += w`）だけがここを使い、`v + w` は組み込みの表だけを見て `Unresolved` になった（`(v + w).nope` が実行時まで
    ///   分からない・open_bugs.md の #8・2026-12-23）。
    pub(super) fn binop_result_type(&self, op: &BinOp, lt: &InferredType, rt: &InferredType) -> InferredType {
        use InferredType as T;
        let builtin = crate::type_check::binop_types::infer_binop_result(op, lt, rt);
        // `"%s" % 値` は、右がクラスでも書式化（実行時も演算子のメソッドを引かない）
        let formats = matches!(op, BinOp::Mod) && *lt == T::Str;
        let Some((forward, reflected)) = op.dunder_pair().filter(|_| !formats) else {
            return builtin;
        };
        let by_method = match self.operator_method_result(lt, forward, Some(rt)) {
            Some(left) if lt == rt => Some(left), // 同じクラスどうしは反対側を試さない
            Some(left) => match self.operator_method_result(rt, reflected, Some(lt)) {
                Some(right) if right != left => None,
                _ => Some(left),
            },
            // 左がメソッドを持たないと言えるのは、組み込みの型か、宣言が全部見えているクラスのときだけ
            None if self.operators_known(lt) => self.operator_method_result(rt, reflected, Some(lt)),
            None => None,
        };
        by_method.filter(|t| *t != T::Unresolved).unwrap_or(builtin)
    }

    /// `ty` の値が持つ演算子のメソッドが、型だけで全部分かるか。trait・protocol・`Any` などの値は、宣言に無いメソッドを持ちうる。
    fn operators_known(&self, ty: &InferredType) -> bool {
        match ty {
            InferredType::NamedInstance(c) | InferredType::GenericInstance { name: c, .. } => {
                self.registry.is_known_class(c) && !self.registry.is_known_trait(c) && !self.registry.members_unresolved(c)
            }
            _ => !crate::type_check::binop_types::opaque_for_equality(ty),
        }
    }
}
