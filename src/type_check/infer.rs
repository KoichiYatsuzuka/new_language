use crate::ast::{Expr, FieldKind, UnaryOp};
use crate::builtin_names::is_builtin_new_type;
use crate::token::Span;

use super::errors::{AnnotationError, CallError, OperationError, StaticTypeError, StaticTypeWarning, TypeErrorKind, TypeWarningKind};
use super::types::InferredType;
use super::TypeChecker;

mod fn_types;
mod containers;
mod attr;
mod names;
mod unary;
mod conversions;
mod binary;
mod block_exprs;
mod calls;
mod subscript;

/// クラス側に置いたディスクリプタの型（[`TypeChecker::class_descriptor`]・タスク 1-12）。
pub(crate) struct ClassDescriptor {
    /// 読んだ値の型（`__get__` の戻り値）。
    pub(crate) read: InferredType,
    /// データディスクリプタ（`__set__` か `__delete__` を持つ）か。インスタンス経由の代入が `__set__` へ行く。
    pub(crate) is_data: bool,
    /// 代入する値の型（`__set__` の `value`）。`__set__` が無ければ `None`。
    pub(crate) write: Option<InferredType>,
    /// メンバーの宣言型（ディスクリプタのクラス）。クラス経由の代入（`C.x = d`）はこれを置き換える。
    pub(crate) declared: InferredType,
}

impl TypeChecker {
    /// 利用者の `new_type`（型 `got`）の連鎖を上って、`expected` に入る祖先までの段数（object_memory_plan.md D-17・2-9）。
    /// `new_type` は値の部分の配列が基の型と同じサブクラスなので、基の型（か、連鎖の途中の祖先）を期待する所へ入れてよい。
    /// 段数 `0` は根の組み込みの型（`float` / `int` / `str` / `list[int]` …・実行時は包みの `value`）、`n` > 0 は `n` 段上の
    /// クラス（連鎖の途中の `new_type` か、根のクラス）。入らなければ `None`。
    /// ⚠ 組み込みの `new_type`（`Path` / `Index` / `Size` / `pointer`）は対象外（組み込み関数は包まずに返すことがある）。
    /// ⚠ 根が具体化したテンプレート（`new_type B: Box[int]`）は対象外（実行時は包みなのに、型検査は `value` を持たない
    ///   クラスとして扱っていて、どちらの表現か決まらない）。
    ///
    /// 例: `new_type Km: Meter`・`new_type Meter: float` なら、`Km` → `float` は `Some(0)`、`Km` → `Meter` は `Some(1)`。
    fn new_type_steps_to(&self, got: &InferredType, expected: &InferredType) -> Option<u8> {
        let InferredType::NamedInstance(name) = got else { return None };
        if is_builtin_new_type(name) {
            return None;
        }
        let mut seen = std::collections::HashSet::new();
        let mut cur = name.clone();
        let mut steps: u8 = 0;
        while let Some(parent) = self.registry.new_type_original(&cur).map(str::to_string) {
            if !seen.insert(parent.clone()) {
                return None;
            }
            steps = steps.checked_add(1)?;
            let parent_ty = self.canon_type(&InferredType::from_ann(&parent)?);
            if matches!(parent_ty, InferredType::GenericInstance { .. } | InferredType::Unresolved | InferredType::Any) {
                return None;
            }
            // 親がクラス（連鎖の途中の `new_type` か、根のクラス）なら、そのクラスのインスタンスとして入れる
            let is_class = matches!(parent_ty, InferredType::NamedInstance(_));
            if self.types_compatible(&parent_ty, expected, super::type_utils::Site::Other) {
                return Some(if is_class { steps } else { 0 });
            }
            cur = parent;
        }
        None
    }

    /// 型 `t` が、型 `base` から（途中に別の `new_type` をはさんでも）作った利用者の `new_type` か。`x is base` が必ず真になる型
    /// （open_bugs.md の #91・実行時は `ClassValue::is_new_type_of` / `is_new_type_of_builtin`）。
    ///
    /// 例: `new_type Km: Meter`・`new_type Meter: float` の `Km` は、`Meter` と `float` のどちらにも真。
    pub(super) fn is_new_type_under(&self, t: &InferredType, base: &InferredType) -> bool {
        let InferredType::NamedInstance(name) = t else { return false };
        if is_builtin_new_type(name) {
            return false;
        }
        let base = self.canon_type(base);
        let class = |n: &str| self.registry.is_known_class(n) || self.registry.new_type_original(n).is_some();
        let base_class = matches!(&base, InferredType::NamedInstance(n) if class(n)) || matches!(base, InferredType::GenericInstance { .. });
        let mut seen = std::collections::HashSet::new();
        let mut cur = name.clone();
        let mut through_builtin = false;
        while let Some(parent) = self.registry.new_type_original(&cur).map(str::to_string) {
            if !seen.insert(parent.clone()) {
                return false;
            }
            let Some(parent_ty) = InferredType::from_ann(&parent).map(|p| self.canon_type(&p)) else { return false };
            let parent_class = matches!(&parent_ty, InferredType::NamedInstance(n) if class(n)) || matches!(parent_ty, InferredType::GenericInstance { .. });
            if parent_ty == base {
                return true;
            }
            if !parent_class && !base_class {
                return !through_builtin && crate::builtin_names::builtin_type_covers(&base.to_string(), &parent);
            }
            through_builtin |= is_builtin_new_type(&parent);
            cur = parent;
        }
        false
    }

    /// 型ガード `x is T`（`T` は `guard`）が真のときの `x` の型。`var_ty` は今の `x` の型。
    ///
    /// ふつうは `T`。`x` が `T` から作った `new_type` だと分かっていれば、その型のまま（`Union` ならそういう項だけ・open_bugs.md の #91）。
    /// 例: `new_type Pos: Vec2` の `p: Pos` を `if p is Vec2:` で絞り込んでも `Pos`。`Union[int, Pos]` なら `Pos`。
    pub(super) fn guard_true_type(&self, var_ty: &InferredType, guard: InferredType) -> InferredType {
        if self.registry.user_new_types().is_empty() {
            return guard;
        }
        match var_ty {
            InferredType::Union(ts) if !ts.contains(&guard) => {
                let mut under: Vec<InferredType> = ts.iter().filter(|t| self.is_new_type_under(t, &guard)).cloned().collect();
                let known = ts.iter().all(|t| !matches!(t, InferredType::Unresolved | InferredType::Any));
                match under.len() {
                    0 => guard,
                    _ if !known => guard,
                    1 => under.remove(0),
                    _ => InferredType::Union(under),
                }
            }
            t if self.is_new_type_under(t, &guard) => t.clone(),
            _ => guard,
        }
    }

    /// 変数 `var` を型 `ty` に絞り込んだとき、値が `ty` から作った `new_type` かもしれないか（[`super::types::VarInfo::may_be_new_type`]）。
    pub(super) fn may_hide_new_type(&self, var: &super::types::VarInfo, ty: &InferredType) -> bool {
        use InferredType as T;
        if matches!(ty, T::Union(_) | T::Unresolved | T::Any) || self.new_types_under(ty).is_empty() {
            return false;
        }
        let open = |t: &T| match t {
            T::Unresolved | T::Any | T::Protocol(..) | T::Intersection(_) => true,
            T::NamedInstance(n) => n == "object" || self.registry.is_known_trait(n) || self.registry.is_protocol(n),
            t => self.is_new_type_under(t, ty),
        };
        match &var.ty {
            t if t == ty => var.may_be_new_type,
            T::Union(ts) => ts.iter().any(open),
            t => open(t),
        }
    }

    /// 型 `base` から作った利用者の `new_type`（名前の順）。
    pub(super) fn new_types_under(&self, base: &InferredType) -> Vec<String> {
        let names = self.registry.user_new_types();
        names.into_iter().filter(|n| self.is_new_type_under(&InferredType::NamedInstance(n.to_string()), base)).map(str::to_string).collect()
    }

    /// 型は `T` と分かるが、値は `T` から作った `new_type` かもしれない式か: そういう変数（[`super::types::VarInfo::may_be_new_type`]）の読みと、
    /// 型の分からない値の `v mustbe T`（クラスの値はそのまま返る）。リテラルは、そういう要素があるか。
    pub(super) fn hides_new_type(&mut self, expr: &Expr) -> bool {
        use crate::ast::{DictEntry, SeqEntry};
        match expr {
            Expr::List(items, _) | Expr::Set(items) | Expr::Tuple(items) => {
                items.iter().any(|it| matches!(it, SeqEntry::Item(e) if self.hides_new_type(e)))
            }
            Expr::Dict(entries, _) => {
                entries.iter().any(|en| matches!(en, DictEntry::Pair(k, v) if self.hides_new_type(k) || self.hides_new_type(v)))
            }
            Expr::Ident { name, .. } => self.lookup(name).is_some_and(|v| v.may_be_new_type),
            // `Self` は、値をメソッドのクラスちょうどにして返す
            Expr::MustBe { expr: inner, guard_type, .. } if guard_type != "Self" && !self.registry.user_new_types().is_empty() => {
                let t = self.infer_quietly(inner);
                self.hides_new_type(inner) || matches!(t, InferredType::Unresolved | InferredType::Any | InferredType::Union(_) | InferredType::Protocol(..) | InferredType::Intersection(_))
                    || matches!(&t, InferredType::NamedInstance(n) if self.registry.is_known_trait(n) || self.registry.is_protocol(n))
            }
            _ => false,
        }
    }

    /// 型 `expected` を期待する所（共有しない所: 束縛・`let` 仮引数・戻り値・フィールド・容器の要素）に置く式 `expr`（型 `got`）が、
    /// `expected` に入る祖先を持つ利用者の `new_type` なら、値の部分を入れるフラグ（`AstAnnotations::set_as_base`）を付けて真
    /// （object_memory_plan.md D-17・2-9）。リスト・set・タプル・辞書のリテラルは要素ごとに見る（要素はそのまま入るか、
    /// フラグを付けて入るか）。ほかは偽（呼ぶ側は今までどおりエラーにする）。
    /// ⚠ 照合（`check_expected` など）が通らなかったときだけ呼ぶ（リテラルの要素を推論し直すので）。
    /// ⚠ `mut` 仮引数（呼び出し元と値を共有する）では呼ばない: 値の部分を入れると呼び出し元の `new_type` と別の値になる。
    /// ⚠ フラグを付けられない式（node-id を持たない式）は偽。
    ///
    /// 例: `let f: float = m`（`m: Meter`）は `m` にフラグを付けて通す。`let xs: list[float] = [m, 2.0]` は要素の `m` に付ける。
    ///
    /// `uint` の式を `int` を期待する所へ置くときも、ここで `int` へのキャストのフラグ（`AstAnnotations::set_uint_to_int`）を付けて
    /// 真にする（open_bugs.md #1・[`Self::uint_into_int`]）。
    pub(super) fn accept_as_base(&mut self, expr: &Expr, got: &InferredType, expected: &InferredType) -> bool {
        use crate::ast::{DictEntry, SeqEntry};
        let expected = self.resolve_protocols(expected);
        if self.uint_into_int(expr, got, &expected) {
            return true;
        }
        // 要素 1 つ: そのまま入るか、フラグを付けて入るか
        let elem_ok = |c: &mut Self, e: &Expr, want: &InferredType| {
            let t = c.infer_quietly(e);
            c.types_compatible(&t, want, super::type_utils::Site::Other) || c.accept_as_base(e, &t, want)
        };
        match (expr, &expected) {
            (Expr::List(items, _), InferredType::ListOf(elem))
            | (Expr::Set(items), InferredType::SetOf(elem)) => {
                !items.is_empty()
                    && items.iter().all(|it| match it {
                        SeqEntry::Item(e) => elem_ok(self, e, elem),
                        SeqEntry::Spread(_) => false,
                    })
            }
            (Expr::Tuple(items), InferredType::Tuple(elems)) => {
                items.len() == elems.len()
                    && items.iter().zip(elems.iter()).all(|(it, want)| match it {
                        SeqEntry::Item(e) => elem_ok(self, e, want),
                        SeqEntry::Spread(_) => false,
                    })
            }
            // 内包（`[e for x in xs]`）: 要素の式は 1 つだけで、その型は内包の要素の型（`got`）。⚠ 要素の式はリテラルでも分けて
            // 見ない（ループの変数は今のスコープに無く、推論し直すと型が分からず通ってしまう）
            (Expr::ForExpr { comprehension: true, body, .. }, InferredType::ListOf(want)) => {
                let InferredType::ListOf(t) = got else { return false };
                let Some(elt) = comprehension_element(body) else { return false };
                if self.types_compatible(t, want, super::type_utils::Site::Other) {
                    return true;
                }
                if self.uint_into_int(elt, t, want) {
                    return true;
                }
                let Some(steps) = self.new_type_steps_to(t, want) else { return false };
                let Some(id) = elt.node_id().filter(|&id| id != 0) else { return false };
                self.annotations.set_as_base(id, steps);
                true
            }
            (Expr::Dict(entries, _), InferredType::DictOf(k, v)) => {
                !entries.is_empty()
                    && entries.iter().all(|en| match en {
                        DictEntry::Pair(ke, ve) => elem_ok(self, ke, k) && elem_ok(self, ve, v),
                        DictEntry::Spread(_) => false,
                    })
            }
            _ => {
                let Some(steps) = self.new_type_steps_to(got, &expected) else { return false };
                let Some(id) = expr.node_id().filter(|&id| id != 0) else { return false };
                self.annotations.set_as_base(id, steps);
                true
            }
        }
    }

    /// 型 `expected` を期待する所に置く式 `expr` の型 `got` が静的に分からなければ、実行時に `new_type` の値だったら親の型の値に替える
    /// フラグ（`AstAnnotations::set_maybe_base`）を付ける（open_bugs.md #44・2026-12-26 の利用者の決定）。リテラルは要素ごとに見る。
    /// 型が分かる式は照合と [`Self::accept_as_base`] が決めるので、何もしない。`mutable`（`mut` 仮引数）は、親の型の値に替えると
    /// 呼び出し元と別の値になるので、実行時のエラーにする。
    ///
    /// 例: `let e = dict({1: Meter(2.5)})`（`e[1]` の型は静的に分からない）の `let f: float = e[1]` は `e[1]` に付け、`f` は `2.5`。
    pub(super) fn note_maybe_base(&mut self, expr: &Expr, got: &InferredType, expected: &InferredType, mutable: bool) {
        if matches!(expected, InferredType::Unresolved | InferredType::Any) || self.registry.user_new_types().is_empty() || self.mentions_type_param(expected) {
            return;
        }
        let expected = self.resolve_protocols(expected);
        self.note_maybe_base_in(expr, got, &expected, mutable);
    }

    fn note_maybe_base_in(&mut self, expr: &Expr, got: &InferredType, expected: &InferredType, mutable: bool) {
        use crate::ast::{DictEntry, SeqEntry};
        use InferredType as T;
        // 要素のどれかの型が分からないリテラルだけ、要素を推論し直す
        let hides = self.hides_new_type(expr);
        if !has_unknown_part(got) && !hides {
            return;
        }
        let mut elem = |e: &Expr, want: &T| {
            let t = self.infer_quietly(e);
            self.note_maybe_base_in(e, &t, want, mutable);
        };
        match (expr, expected) {
            (Expr::List(items, _), T::ListOf(want)) | (Expr::Set(items), T::SetOf(want)) => {
                items.iter().for_each(|it| if let SeqEntry::Item(e) = it { elem(e, want) });
            }
            (Expr::Tuple(items), T::Tuple(wants)) if items.len() == wants.len() => {
                items.iter().zip(wants).for_each(|(it, want)| if let SeqEntry::Item(e) = it { elem(e, want) });
            }
            (Expr::Dict(entries, _), T::DictOf(k, v)) => {
                for en in entries {
                    if let DictEntry::Pair(ke, ve) = en {
                        elem(ke, k);
                        elem(ve, v);
                    }
                }
            }
            (Expr::ForExpr { comprehension: true, body, .. }, T::ListOf(want)) => {
                if let (T::ListOf(t), Some(elt)) = (got, comprehension_element(body)) {
                    // ⚠ 要素の式はループの変数が今のスコープに無いので、推論し直さない（[`Self::accept_as_base`]）
                    self.mark_maybe_base(elt, t, want, mutable);
                }
            }
            _ => self.mark_maybe_base(expr, if hides { &T::Unresolved } else { got }, expected, mutable),
        }
    }

    /// [`Self::note_maybe_base`] の、式 1 つの分。
    fn mark_maybe_base(&mut self, expr: &Expr, got: &InferredType, expected: &InferredType, mutable: bool) {
        let unknown = |t: &InferredType| *t == InferredType::Unresolved;
        if !(unknown(got) || matches!(got, InferredType::Union(ms) if ms.iter().any(unknown))) {
            return;
        }
        let Some(id) = expr.node_id().filter(|&id| id != 0) else { return };
        let site = super::type_utils::Site::Other;
        let names = self.registry.user_new_types();
        let steps: Vec<(&str, Option<u8>)> = names
            .into_iter()
            .filter_map(|n| {
                let t = InferredType::NamedInstance(n.to_string());
                // そのまま入る `new_type`（`Union[float, Meter]` の `Meter`）は替えない
                let steps = self.new_type_steps_to(&t, expected).filter(|_| !self.types_compatible(&t, expected, site))?;
                Some((n, (!mutable).then_some(steps)))
            })
            .collect();
        if !steps.is_empty() {
            let text = super::annotations::base_steps_text(&steps);
            self.annotations.set_maybe_base(id, text);
        }
    }

    /// `uint` の式 `expr`（型 `got`）を、`int` なら入る所（型 `expected`: `int` / `Option[int]` / `int` を含む `Union` …）へ置くなら、
    /// `int` へのキャストのフラグを付けて真（open_bugs.md #1・2026-12-13 の利用者の決定）。`uint` のまま入る所（`uint` / `Any`）は
    /// 呼ぶ側の照合が先に通すので、ここへは来ない。フラグを付けられない式（node-id を持たない式）は偽（呼ぶ側がエラーにする）。
    ///
    /// 例: `let n: int = p.value`（`p = id(xs)`）は `p.value` にフラグを付けて通す。`let s: str = p.value` は偽。
    pub(super) fn uint_into_int(&mut self, expr: &Expr, got: &InferredType, expected: &InferredType) -> bool {
        if *got != InferredType::UInt || !self.types_compatible(&InferredType::Int, expected, super::type_utils::Site::Other) {
            return false;
        }
        let Some(id) = expr.node_id().filter(|&id| id != 0) else { return false };
        self.annotations.set_uint_to_int(id);
        true
    }

    /// `None` かもしれない値（`Option[list[T]]` など `None` を含む `Union`）を絞り込まずに `op`（`len()`・`for` の反復・添字）に
    /// 使うなら静的なエラー `OperationOnUnion`（open_bugs.md #57）。エラーにしたら真。
    ///
    /// 属性・演算子は前から `OperationOnUnion` だったが、`len()` / `for` / 添字は素通りで、実行時に `None` の `TypeError` に
    /// なった（`len(local::args)` は何も渡さないと `None`）。`if xs is not None:` などで絞り込んでから使う。
    /// ⚠ `None` を含まない `Union`（`Union[list[int], str]`）は見ない（どちらも反復・`len()` できる）。
    pub(in crate::type_check) fn check_not_optional(&mut self, expr: &Expr, ty: &InferredType, op: &str) -> bool {
        let InferredType::Union(ms) = ty else { return false };
        if !ms.contains(&InferredType::None) {
            return false;
        }
        self.report_error_at(expr, StaticTypeError {
            kind: TypeErrorKind::Operation(OperationError::OperationOnUnion { union_type: ty.to_string(), op: op.to_string() }),
            span: None,
        });
        true
    }

    /// `uint`（`expected`）の所へ負の整数の定数 `expr`（`-1` / `-(2)`）を入れるなら静的なエラー `NegativeUInt`（open_bugs.md #62）。
    /// エラーにしたら真。⚠ 定数でない式は見ない（`uint()` は実行時に `OverflowError`）。
    ///
    /// 例: `let u: uint = -2` / `uint(-1)` / `uint` の仮引数へ `-3`。リテラルの中も見る（`let xs: list[uint] = [-3]`・
    /// `{"a": -4}`・`(-5, 1)`・`Option[uint]` へ `-6`）。
    pub(in crate::type_check) fn negative_into_uint(&mut self, expr: &Expr, expected: &InferredType) -> bool {
        use crate::ast::{DictEntry, SeqEntry};
        use InferredType as T;
        let mut found = false;
        match (expected, expr) {
            (T::UInt, _) => {
                if let Some(value) = negative_int_literal(expr) {
                    self.report_error_at(expr, StaticTypeError { kind: TypeErrorKind::Operation(OperationError::NegativeUInt { value }), span: None });
                    found = true;
                }
            }
            // `Option[uint]`: 入りうる数が `uint` だけのときに限る（`Union[int, uint]` なら負の数は `int` で入る）
            (T::Union(ms), _) if ms.contains(&T::UInt) && ms.iter().all(|m| matches!(m, T::UInt | T::None)) => {
                found = self.negative_into_uint(expr, &T::UInt);
            }
            (T::ListOf(e) | T::FixedListOf(e) | T::ListLikeOf(e) | T::SetOf(e), Expr::List(items, _) | Expr::Set(items)) => {
                for item in items {
                    if let SeqEntry::Item(x) = item {
                        found |= self.negative_into_uint(x, e);
                    }
                }
            }
            (T::DictOf(k, v), Expr::Dict(entries, _)) => {
                for entry in entries {
                    if let DictEntry::Pair(key, value) = entry {
                        found |= self.negative_into_uint(key, k);
                        found |= self.negative_into_uint(value, v);
                    }
                }
            }
            (T::Tuple(ts), Expr::Tuple(items)) if items.len() == ts.len() => {
                for (item, t) in items.iter().zip(ts) {
                    if let SeqEntry::Item(x) = item {
                        found |= self.negative_into_uint(x, t);
                    }
                }
            }
            _ => {}
        }
        found
    }

    /// 演算子 `op` の被演算子 `operand`（型 `ty`）が `uint` なら、`int` へのキャストのフラグを付けて `int` として扱う（open_bugs.md #1）。
    /// `uint` どうしの算術も `int` の算術になる（`int` と同じく桁あふれは `OverflowError`）。⚠ `==` / `!=` / `===` / `and` / `or` は
    /// フラグを付けない（等値は実行時の昇格ラティスが数として比べる・論理演算は真偽だけを見る）。フラグを付けられない式は `uint` のまま
    /// （演算子の検査がエラーにする）。
    ///
    /// 例: `p.value > 0` の `p.value` にフラグを付け、`int > int` として検査する。
    pub(super) fn uint_operand(&mut self, op: &crate::ast::BinOp, operand: &Expr, ty: InferredType) -> InferredType {
        use crate::ast::BinOp as B;
        if ty != InferredType::UInt || matches!(op, B::Eq | B::NotEq | B::RefEq | B::And | B::Or) {
            return ty;
        }
        match operand.node_id().filter(|&id| id != 0) {
            Some(id) => {
                self.annotations.set_uint_to_int(id);
                InferredType::Int
            }
            None => ty,
        }
    }

    /// 容器（型 `obj_ty`）の添字 `index`（型 `idx_ty`）が `uint` で、容器が `int` の添字を取るなら（レイアウト・文字列・バイト列・タプルと、
    /// キーが `int` の辞書）、`int` へのキャストのフラグを付けて `int` として扱う（open_bugs.md #1）。キーが `uint` の辞書・クラス
    /// （`__getitem__`）・型の分からない容器は `uint` のまま。
    ///
    /// 例: `xs[p.value % 4]` は `%` の結果がもう `int`。`d[uint(7)]`（`d: dict[int, str]`）は `uint(7)` にフラグを付ける。
    pub(super) fn uint_index(&mut self, obj_ty: &InferredType, index: &Expr, idx_ty: InferredType) -> InferredType {
        use InferredType as T;
        if idx_ty != T::UInt {
            return idx_ty;
        }
        let takes_int = match obj_ty {
            T::List | T::ListOf(_) | T::FixedList | T::FixedListOf(_) | T::ListLike | T::ListLikeOf(_) | T::PyList(_) | T::Str
            | T::Bytes | T::Tuple(_) | T::TupleAny => true,
            T::DictOf(key, _) | T::PyDict(key, _) => {
                **key != T::UInt && self.types_compatible(&T::Int, key, super::type_utils::Site::Other)
            }
            _ => false,
        };
        match index.node_id().filter(|&id| id != 0) {
            Some(id) if takes_int => {
                self.annotations.set_uint_to_int(id);
                T::Int
            }
            _ => idx_ty,
        }
    }

    /// 引数（式 `at`・型 `got`）を仮引数（型 `expected`）へ渡す所の [`Self::accept_as_base`]。`mutable`（`mut` 仮引数・呼び出し元と
    /// 値を共有する）なら偽: 値の部分を渡すと、呼ばれた側の書き換えが呼び出し元の `new_type` に届かない（2-9）。
    ///
    /// 例: `fn g(let x: float)` への `g(m)`（`m: Meter`）は真、`fn h(mut x: float)` への `h(m)` は偽。
    pub(super) fn accept_as_base_arg(&mut self, at: Option<&Expr>, got: &InferredType, expected: &InferredType, mutable: bool) -> bool {
        !mutable && at.is_some_and(|e| self.accept_as_base(e, got, expected))
    }

    /// 型 `got` の値を、変えて型 `expected` の `let` 仮引数へ渡せるか（報告もフラグもしない・オーバーロードの 2 段目の選択）:
    /// `new_type` の値の部分・`__cast__[expected]`・`uint` を `int` に。
    pub(super) fn converts_for_param(&self, got: &InferredType, expected: &InferredType) -> bool {
        let site = super::type_utils::Site::Other;
        self.new_type_steps_to(got, expected).is_some()
            || self.user_cast_method(got, expected).is_some()
            || (*got == InferredType::UInt && self.types_compatible(&InferredType::Int, expected, site))
    }

    /// 部分木を歩いて診断を出すだけ。**この地点に型義務は無い**（タスク 3.1）。
    ///
    /// ⚠⚠ `infer` は「型を返す」と「部分木を歩いて診断を出す」を兼ねていたため、
    /// `self.infer(e);` と結果を捨てる書き方が**正当な場合と義務忘れの場合で区別が
    /// 付かなかった**。0-1〜A-4 で塞いだ 16 件の穴はすべてこの形だった。
    /// ⇒ `infer` に `#[must_use]` を付け、捨てる意図を**この 2 つのラッパで明示**する。
    #[inline]
    pub(super) fn walk(&mut self, expr: &Expr) {
        let _ = self.infer(expr);
    }

    /// 式の型を推論して [`InferredType`] を返す。副作用として型エラーを収集する場合がある。
    ///
    /// ⚠⚠ **`#[must_use]`**（タスク 3.1）。結果を捨てたいときは [`Self::walk`] を
    /// 使うこと。直接 `self.infer(e);` と書くと警告になる ＝ 「義務を忘れた」のか
    /// 「歩くだけ」なのかを宣言させる仕掛け。
    ///
    /// ⚠ タスク 3.1 では「義務があるが未実装」を表す 2 つ目のラッパも置いていたが、
    /// **フェーズ 5 でフラグを付けた地点をすべて実装し終えた**ので撤去した
    /// （残っていると「義務が無い」と区別できない死んだ足場になる）。
    /// 外側の網は `scripts/type_obligations.ps1`（114 件の検体）が引き続き担う。
    ///
    /// ⚠ 推論のあいだは、式の**錨**（`Expr::anchor_span`）を位置を持たないエラーの位置として控える
    ///   （`expr_anchor`・diagnostic_position_plan.md の 2-1）。錨を持たない式は外側の錨をそのまま使う。
    #[must_use]
    pub(super) fn infer(&mut self, expr: &Expr) -> InferredType {
        let Some(anchor) = expr.anchor_span() else { return self.infer_inner(expr) };
        let outer = self.expr_anchor.replace(anchor.clone());
        let ty = self.infer_inner(expr);
        self.expr_anchor = outer;
        ty
    }

    /// [`Self::infer`] の本体（錨の張り替えを除いたもの）。
    fn infer_inner(&mut self, expr: &Expr) -> InferredType {
        match expr {
            // --- リテラル ---
            // `code:` が作るのは `Code`（設計書 §1.2）。
            // ⚠ メタ関数の外へは持ち出せない。束縛点で弾く（`check_var_decl`）。
            Expr::CodeBlock(lines) => {
                super::meta_bodies::check_code_block(self, lines);
                InferredType::Code
            }
            // 依存型の式は型検査の前に消えている（`refine::lower`）
            Expr::Dep(_) => unreachable!("{}", crate::dep_syntax::not_lowered()),
            Expr::MetaInfo(target) => super::meta_bodies::info_type(self, target),
            Expr::Int(_) => InferredType::Int,
            Expr::Float(_) => InferredType::Float,
            Expr::ImaginaryLit(_) => InferredType::Complex,
            Expr::Str(_) => InferredType::Str,
            Expr::Bool(_) => InferredType::Bool,
            Expr::None => InferredType::None,
            Expr::Undefined => InferredType::Undefined,
            Expr::List(elems, elem_kind) => self.infer_list(elems, elem_kind),
            Expr::Set(elems) => {
                if elems.is_empty() {
                    InferredType::SetOf(Box::new(InferredType::Never))
                } else {
                    let types = self.seq_entry_elem_types(elems);
                    InferredType::SetOf(Box::new(self.join_elem_types(types)))
                }
            }
            Expr::Tuple(exprs) => {
                // ⚠ タプルは**位置ごとの型**を持つが、`*other` を含むと長さが実行時に
                //   決まるので位置が対応づけられない。⇒ 展開があれば `TupleAny` に倒す
                //   （要素型を捨てるのではなく「位置が判らない」ことを表す）。
                if exprs.iter().any(|e| e.is_spread()) {
                    InferredType::TupleAny
                } else {
                    let types: Vec<InferredType> =
                        exprs.iter().map(|e| self.infer(e.expr())).collect();
                    InferredType::Tuple(types)
                }
            }

            // --- 属性アクセス ---
            Expr::Attr { object, attr, span, attr_span, node_id, .. } => {
                // 属性のエラーは**属性名**を指す（`.` ではない・diagnostic_position_plan.md の 3-5）。合成した属性参照（位置 0）は `.`。
                let at = if attr_span.line != 0 { attr_span } else { span };
                self.infer_attr(object, attr, at, *node_id)
            }
            Expr::TraitAccess { object, trait_name, attr } => self.infer_trait_access(object, trait_name, attr),

            // --- 関数呼び出し ---
            Expr::Call { func, args, node_id, .. } => self.infer_call_expr(func, args, *node_id),

            // --- 識別子 ---
            Expr::Ident { name, node_id, konst, .. } => self.infer_ident(name, *node_id, konst),

            // --- local::name 変数 ---
            Expr::LocalVar(name) => self.infer_local_var(name),

            // --- 単項演算子 ---
            Expr::UnaryOp { op, operand } => self.infer_unaryop(op, operand),

            // --- 二項演算子 ---
            Expr::BinOp { op, left, right, span, node_id } => self.infer_binop(op, left, right, span, *node_id),

            // --- テンプレート実体化 ---
            Expr::TemplateInstantiate { base, type_args } => self.infer_template_value(base, type_args),

            // --- 辞書・サブスクリプト ---
            Expr::Dict(entries, elem_kind) => self.infer_dict(entries, elem_kind),
            Expr::Subscript { object, index, node_id } => self.infer_subscript(object, index, *node_id),
            Expr::Slice { begin, end, step } => self.infer_slice([begin.as_deref(), end.as_deref(), step.as_deref()]),

            // --- 型ガード式 ---
            // ⚠ 対象式に型義務は無い（`is` は検査そのもの）。型名の存在検査は
            //    妥当性検査の担当（タスク 3.4・検体 X6）。
            Expr::IsType { expr, type_name, node_id, .. } => {
                self.walk(expr);
                // 型テストは値の部分ではなく、変数の値そのものを見る（`x is float` の中の `x is Meter`・open_bugs.md の #91）
                if let Expr::Ident { node_id, .. } = &**expr {
                    self.annotations.clear_maybe_base(*node_id);
                }
                // 型名の妥当性（存在するか・`is` で判定できる型か）。⚠ 以前は `match` のアームでしか
                // 見ておらず、`if x is NoSuch:` が黙って通っていた（フェーズ10 10-10）。
                self.check_guard_type_exists(type_name);
                // `is` は Bool を返す（検査自体なので指示は不要・narrowing は直後 if 分岐で反映）。
                self.annotations.set_resolved(*node_id, InferredType::Bool);
                InferredType::Bool
            }

            // --- mustbe 動的型アサーション ---
            Expr::MustBe { expr, guard_type, span, node_id } => {
                self.infer_mustbe(expr, guard_type, span, *node_id)
            }
            Expr::Block { stmts, return_type } => self.infer_block_expr(stmts, return_type),
            Expr::IfExpr { branches, else_body, return_type } => self.infer_if_expr(branches, else_body, return_type),
            Expr::ForExpr { targets, mut_targets, iter, body, return_type, comprehension, elem_kind } => {
                let head = self.check_for_head(targets, *mut_targets, iter);
                self.infer_for_expr(head, body, return_type, *comprehension, elem_kind)
            }
            Expr::WhileExpr { cond, body, return_type } => self.infer_while_expr(cond, body, return_type),
            Expr::MatchExpr { subject, arms, return_type } => self.infer_match_expr(subject, arms, return_type),
            Expr::Cast { object, type_name, span, node_id } => self.infer_cast(object, type_name, span, *node_id),
            Expr::DebugVar(_) => InferredType::Unresolved,
        }
    }
}

/// 静的な型が `list[float]` / `list[int]` なら、その `list` の配列の種類（object_memory_plan.md D-16・2-4 の ②）。`dict[K, float]` /
/// `dict[K, int]` は値の配列の種類（2-4 の ③）。要素の型が名前の型（クラス・trait など）ならポインタの配列（3-1 の ⅲ）。ほかは `Val`。
///
/// ⚠ 名前の型にはインスタンスでない値の型（enum・Python のクラスなど）も含む。配列の種類は値の意味を変えない（インスタンスでない値を
///   入れると `Value` の配列に広がる・`ListData`）ので、ここで分けない（分けるには型の表が要る）。
///
/// 例: `list_elem_kind(&InferredType::ListOf(Box::new(InferredType::Float))) == ListElemKind::F64`
pub(crate) fn list_elem_kind(ty: &InferredType) -> crate::ast::ListElemKind {
    use crate::ast::ListElemKind;
    match ty {
        InferredType::ListOf(e) | InferredType::DictOf(_, e) => match **e {
            InferredType::Float => ListElemKind::F64,
            InferredType::Int => ListElemKind::I64,
            InferredType::NamedInstance(_) => ListElemKind::Obj,
            _ => ListElemKind::Val,
        },
        _ => ListElemKind::Val,
    }
}

/// 内包（[`crate::ast::build_list_comprehension`] の `for` 式）の本体から、要素の式（`loop_yield` の値・1 つだけ）を探す。
/// 本体は `if` / `for` の入れ子と、いちばん内側の `loop_yield` だけでできている。見つからなければ `None`。
///
/// 例: `[v * 2 for v in xs if v > 0]` の本体からは `v * 2`。
fn comprehension_element(body: &[crate::ast::Stmt]) -> Option<&Expr> {
    use crate::ast::Stmt;
    match body {
        [Stmt::LoopYield(e, _)] => Some(e),
        [Stmt::If { branches, else_body: None, .. }] if branches.len() == 1 => comprehension_element(&branches[0].1),
        [Stmt::For { body, .. }] => comprehension_element(body),
        _ => None,
    }
}

/// `expr` がリストのリテラルか内包なら、それを受ける所の静的な型 `expected`（宣言・代入・戻り値・引数の型）から、作る配列の種類を
/// 書く（入れ子のリテラルにも・2-4 の ②）。空の `[]` は自分の型（`list[Never]`）では決まらないので、ここで決まる。
/// ⚠ 受ける型が `list` でなければ何もしない。⚠ 配列の種類は値の意味を変えない（`ListData`）ので、外れても遅いだけ。
///
/// 例: `let xs: list[float] = []` の `[]` は `f64` の配列で作る。
pub(crate) fn note_list_kind(expr: &Expr, expected: &InferredType) {
    let kind = list_elem_kind(expected);
    // `dict` のリテラルは値の配列（2-4 の ③・値の入れ子のリテラルにも）
    if let (InferredType::DictOf(_, vt), Expr::Dict(entries, cell)) = (expected, expr) {
        cell.set(kind);
        for e in entries {
            if let crate::ast::DictEntry::Pair(_, v) = e {
                note_list_kind(v, vt);
            }
        }
        return;
    }
    let InferredType::ListOf(elem) = expected else { return };
    match expr {
        Expr::List(items, cell) => {
            cell.set(kind);
            for it in items {
                if let crate::ast::SeqEntry::Item(e) = it {
                    note_list_kind(e, elem);
                }
            }
        }
        Expr::ForExpr { elem_kind, .. } => elem_kind.set(kind),
        _ => {}
    }
}
/// `expr` が負の整数の定数（`-1`・`-(2)`・字句の負の数）ならその値（open_bugs.md #62）。
fn negative_int_literal(expr: &Expr) -> Option<i64> {
    match expr {
        Expr::Int(n) if *n < 0 => Some(*n),
        Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand } => match operand.as_ref() {
            Expr::Int(n) if *n > 0 => Some(n.wrapping_neg()),
            _ => None,
        },
        _ => None,
    }
}

/// 型 `t`（リテラルなら要素の型も）に、静的に分からない部分（`Unresolved`）があるか。
fn has_unknown_part(t: &InferredType) -> bool {
    use InferredType as T;
    match t {
        T::Unresolved => true,
        T::ListOf(e) | T::SetOf(e) => has_unknown_part(e),
        T::DictOf(k, v) => has_unknown_part(k) || has_unknown_part(v),
        T::Tuple(ts) | T::Union(ts) => ts.iter().any(has_unknown_part),
        // 容器のリテラルにならない型
        _ => false,
    }
}
