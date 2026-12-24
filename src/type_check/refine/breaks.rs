// type_check/refine/breaks.rs — 宣言した条件（リストの長さ・要素の値テンプレートとタグ）が、場所の書き換えで崩れるか（dependent_types_plan.md の D-6）。

use super::effects::{root_name, Step};
use super::flow::{Flow, Names};
use super::sigs::{Parts, Tables};
use super::state::{Slot, State};
use super::ty::{Shape, Ty};
use crate::ast::{Expr, FieldKind};
use crate::type_check::types::InferredType;

/// 書き換えで崩れうる条件の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Breaks {
    /// 宣言したリストの長さ
    Length,
    /// 要素の値テンプレート・タグ
    Elements,
    /// 両方（`list[C<|3|>]<|N|>`）
    Both,
}

impl Breaks {
    pub(super) fn of_ty(t: &Ty) -> Option<Breaks> {
        fn inside(t: &Ty) -> bool {
            match t {
                Ty::Named { args, .. } => args.iter().any(Ty::refined),
                Ty::Tagged(t, _) => inside(t),
                Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().any(inside),
                Ty::Plain(_) => false,
            }
        }
        let inside = inside(t);
        t.breakable().then(|| Breaks::new(super::calls::sized_list(t), inside))
    }

    pub(super) fn of(s: &Shape) -> Option<Breaks> {
        let any = |s: &Shape| matches!(s, Shape::Named { args, .. } if args.iter().any(Shape::refined));
        let inside = any(s) || matches!(s, Shape::Union(ts) if ts.iter().any(any));
        s.breakable().then(|| Breaks::new(super::flow::is_sized_list(s), inside))
    }

    /// どちらかで崩れるもの。
    fn join(self, other: Breaks) -> Breaks {
        if self == other { self } else { Breaks::Both }
    }

    fn new(length: bool, elements: bool) -> Breaks {
        match (length, elements) {
            (true, true) => Breaks::Both,
            (true, false) => Breaks::Length,
            (false, _) => Breaks::Elements,
        }
    }
}

/// 書き換えで崩れうる条件を宣言した場所。
pub(super) struct Broken {
    pub(super) place: String,
    pub(super) breaks: Breaks,
}

impl Broken {
    /// 操作 `op` で崩れうる、というエラー。
    pub(super) fn problem(self, op: String) -> super::flow::ProblemKind {
        use super::flow::ProblemKind as P;
        match self.breaks {
            Breaks::Length => P::Resize { place: self.place, op },
            Breaks::Elements | Breaks::Both => {
                let what = format!("`{}` must keep the declared value arguments and tags of its elements", self.place);
                P::Unproven { what, got: format!("{op} may put other elements in it") }
            }
        }
    }
}

impl Tables {
    /// `parts` から届くインスタンス（`None` は何でも）の `mut` のフィールドに宣言した、書き換えで崩れうる条件。
    pub(super) fn breaks_in(&self, parts: Option<&Parts>) -> Option<Breaks> {
        let reached = |n: &String| parts.is_none_or(|p| p.contains(n));
        let fields = self.classes.iter().filter(|(n, _)| reached(n)).flat_map(|(_, c)| c.fields.values());
        fields.filter(|f| matches!(f.kind, FieldKind::Mut)).filter_map(|f| Breaks::of_ty(&f.ty)).reduce(Breaks::join)
    }
}

impl Flow<'_> {
    /// 一時値 `e` を通した書き換えで崩れうる条件（[`super::ty::Ty::breakable`]）を宣言した変数。
    pub(super) fn breakable_root(&mut self, st: &State, e: &Expr) -> Option<Broken> {
        // インスタンスを通した書き換えは、クラスの宣言と照らしている
        if root_name(e).is_some() || self.type_at(e).is_some_and(|t| matches!(t, InferredType::NamedInstance(_) | InferredType::GenericInstance { .. })) {
            return None;
        }
        let mut names = Names::new();
        self.reach.roots(&self.module, e, &mut names);
        let mut names: Vec<String> = names.into_iter().collect();
        names.sort_unstable();
        let hit = names.into_iter().find_map(|n| Some((self.slot_breaks(&st.slots[st.find(&n)?])?, n)));
        hit.or_else(|| self.reach.breakable_result(&self.module, e)).map(|(breaks, place)| Broken { place, breaks })
    }

    /// 変数 `names` のどれかの、要素の型の中に、書き換えると崩れる条件があるか。
    pub(super) fn breaks_inside(&self, st: &State, names: &Names) -> bool {
        fn inside(s: &Shape) -> bool {
            match s {
                Shape::Any => false,
                Shape::Named { args, .. } => args.iter().any(Shape::breakable),
                Shape::Union(ts) => ts.iter().any(inside),
            }
        }
        let slots = names.iter().filter_map(|n| st.find(n)).map(|i| &st.slots[i]);
        slots.into_iter().any(|s| s.decl.loose || s.decl.shape.as_deref().is_some_and(inside) || self.inner_breaks(s).is_some())
    }

    /// `e` が、どの宣言のものか分からない要素（[`VarDecl::loose`]）か、その要素か。
    pub(super) fn loose_place(&mut self, st: &mut State, e: &Expr) -> bool {
        self.place(st, e).is_some_and(|(i, steps)| st.slots[i].decl.loose && steps.iter().all(|s| matches!(s, Step::Index(_))))
    }

    /// 場所 `e` を通した書き換えで崩れうる条件を宣言した場所（変数・フィールドか、一時値の元の変数）。
    pub(super) fn breakable_place(&mut self, st: &mut State, e: &Expr) -> Option<Broken> {
        if root_name(e).is_none() {
            return self.breakable_root(st, e);
        }
        if self.loose_place(st, e) {
            return Some(Broken { place: crate::dep_syntax::shown(e), breaks: Breaks::Both });
        }
        let breaks = Breaks::of(&self.place_shape(st, e)?)?;
        Some(Broken { place: crate::dep_syntax::shown(e), breaks })
    }

    /// 変数 `s` の中身を書き換えると崩れうる条件。変数に宣言したものか、そこから届くインスタンスのフィールドのもの。
    fn slot_breaks(&self, s: &Slot) -> Option<Breaks> {
        s.decl.shape.as_deref().and_then(Breaks::of).or_else(|| self.inner_breaks(s))
    }

    /// 変数 `s` から届くインスタンスの、`mut` のフィールドに宣言した条件。
    fn inner_breaks(&self, s: &Slot) -> Option<Breaks> {
        if s.decl.mutable {
            return self.tables.breaks_in(s.decl.parts.as_deref());
        }
        let class = self.info(s.val).class.as_ref()?;
        let t = InferredType::NamedInstance(class.name.to_string());
        self.tables.breaks_in(self.tables.parts(&class.module, &t).as_deref())
    }
}
