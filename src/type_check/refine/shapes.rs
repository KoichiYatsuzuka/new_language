// type_check/refine/shapes.rs — 容器の要素の形（長さ・値テンプレート・タグ）。要素を足す・替える・集める・ループを回った後の形。
//
// 要素の全部に言える形だけを持つ（`[[1, 2], [3, 4]]` は「どの要素も長さ 2」）。空の容器には、どの形も言える。

use std::rc::Rc;

use super::flow::{Flow, ProblemKind};
use super::linear::{Cond, Poly};
use super::state::State;
use super::terms::ValueId;
use super::ty::{is_container, Shape, Touch, Ty};
use super::value::{Info, Kind};
use crate::ast::Expr;
use crate::type_check::errors::{AnnotationError, TypeErrorKind};
use crate::type_check::types::InferredType;

/// 要素の形を、ループの間も成り立つものに弱める繰り返しの上限。超えたら、何も言わない。
const MAX_WEAKENED: usize = 4;

impl Flow<'_> {
    /// `x is list[list[float]<|2|>]`: 実行時に確かめるのは容器の種類と値テンプレートだけなので、ほかに書いた型（`float`）は、`x` の
    /// 静的な型で分かっていなければならない。
    pub(super) fn check_testable(&mut self, x: &Expr, t: &str) {
        let ty = self.tables.ty(&self.module, t);
        if !ty.has_values() || ty.first_tag().is_some() || self.is_known(&ty, self.type_at(x)) {
            return;
        }
        let kind = AnnotationError::GuardTypeNotTestable { type_name: t.to_string(), outer: Some(ty.testable().without_tags()) };
        self.report(x.anchor_span(), ProblemKind::Core(Box::new(TypeErrorKind::Annotation(kind))));
    }

    /// 型テストに書いた型 `t` のうち実行時に確かめない所が、静的な型 `have` で分かっているか。
    fn is_known(&mut self, t: &Ty, have: Option<&InferredType>) -> bool {
        let Ty::Named { name, args, .. } = t else { return false };
        if !is_container(name) || args.is_empty() {
            return true;
        }
        if let Some(InferredType::Union(ts)) = have {
            let mut same = ts.iter().filter(|h| head_of(h).is_some_and(|(n, _)| n == name)).peekable();
            return match same.peek() {
                Some(_) => same.all(|h| self.is_known(t, Some(h))),
                None => self.is_known(t, None),
            };
        }
        let have = have.and_then(head_of).filter(|(n, es)| n == name && es.len() == args.len());
        args.iter().enumerate().all(|(i, a)| {
            let have = have.as_ref().and_then(|(_, es)| es.get(i).copied());
            let written = self.type_in(&a.head(), &self.module.clone());
            match written.as_deref() {
                Some(InferredType::Any) => true,
                Some(w) if have == Some(w) => true,
                _ => a.refined() && self.is_known(a, have),
            }
        })
    }

    /// 要素の形が `elem` の、`name`（`list` / `dict` / `set`）の形。
    pub(super) fn container_of(&self, name: &str, elem: Option<Shape>) -> Shape {
        let args = match elem.filter(Shape::refined) {
            Some(e) if name == "dict" => vec![Shape::Any, e],
            Some(e) => vec![e],
            None => Vec::new(),
        };
        Shape::Named { name: name.to_string(), args, values: None, tags: Vec::new() }
    }

    /// 空だと分かっている容器か。
    pub(super) fn is_empty(&self, v: ValueId) -> bool {
        let i = self.info(v);
        matches!(i.kind, Kind::List | Kind::Bag) && i.len.as_ref().and_then(Poly::as_const) == Some(0)
    }

    /// 要素（`dict` なら値）に共通の形。
    pub(super) fn common_elem(&self, st: &State, v: ValueId) -> Option<Shape> {
        let declared = self.dict_value_shape(v).or_else(|| self.elem_shape(v)).map(|s| (*s).clone());
        match (declared, self.tested_elem(st, v)) {
            (Some(a), Some(b)) => Some(a.meet(&b)),
            (a, b) => a.or(b),
        }
        .or_else(|| self.joined(st, self.info(v).items.as_deref()?))
    }

    /// 型テストで確かめて、`st` で成り立つと分かっている、要素（`dict` なら値）の形。
    fn tested_elem(&self, st: &State, v: ValueId) -> Option<Shape> {
        let shapes = self.terms.elems_of(self.root_of(v)).filter(|(p, _)| self.holds(st, &Cond::eq(p, &Poly::constant(1))));
        shapes.map(|(_, s)| s.clone()).reduce(|a, b| a.meet(&b))
    }

    /// 回したときに出てくるもの（`dict` なら鍵）に共通の形。
    pub(super) fn item_shape(&self, st: &State, v: ValueId) -> Option<Shape> {
        match self.info(v).kind {
            Kind::Bag => self.elem_shape(v).map(|s| (*s).clone()).or_else(|| self.joined(st, self.info(v).items.as_deref()?)),
            _ => self.common_elem(st, v),
        }
    }

    /// `v` の `i` 番目の要素を読んだ値。要素が 1 つはあると分かったので、宣言・型テストから言えることを事実に足す。
    pub(super) fn read_elem(&mut self, st: &mut State, v: ValueId, i: &Poly) -> ValueId {
        let e = self.elem_of(v, i);
        if let Some(s) = self.tested_elem(st, v) {
            let c = self.shape_cond(e, &s);
            st.assume(c);
        }
        self.assume_lengths(st, e);
        e
    }

    /// `v` の、どれか分からない要素（`dict` なら値）。
    pub(super) fn some_elem(&mut self, st: &mut State, v: ValueId) -> ValueId {
        let shape = self.common_elem(st, v).map(Rc::new);
        let e = self.new_value(Info { shape, ..Info::default() });
        self.assume_lengths(st, e);
        e
    }

    /// 在ると分かっている値 `v` の、宣言した長さは 0 以上。
    pub(super) fn assume_lengths(&mut self, st: &mut State, v: ValueId) {
        if matches!(self.info(v).shape.as_deref(), Some(Shape::Named { name, values: Some(_), .. }) if name == "list") {
            self.need_len(v);
            if let Some(n) = self.info(v).len.clone() {
                st.assume(Cond::Ge(n));
            }
        }
        if let Some(c) = self.info(v).class.clone() {
            let sizes: Vec<Poly> = c.sizes().filter_map(|n| self.info(v).args.get(n).cloned()).collect();
            sizes.into_iter().for_each(|p| st.assume(Cond::Ge(p)));
        }
    }

    /// 値 `v` が形 `s` のものである、という条件。型テスト（`is`）で確かめられる形だけ。
    pub(super) fn shape_cond(&mut self, v: ValueId, s: &Shape) -> Cond {
        let Shape::Named { name, args, values, tags } = s else {
            return if s.refined() { Cond::Opaque } else { Cond::True };
        };
        let mut all: Vec<Cond> = tags.iter().map(|t| self.tag_cond(v, t)).collect();
        if let Some(vs) = values {
            let names = if name == "list" {
                self.container_as(v, Some("list"), None);
                self.need_len(v);
                Vec::new()
            } else {
                self.instance_of(v, name);
                let own = self.info(v).class.clone();
                self.templates_of(name, own.as_deref())
            };
            for (i, p) in vs.iter().enumerate() {
                let of = names.get(i);
                let have = if name == "list" { self.info(v).len.clone() } else { of.and_then(|(n, _)| self.info(v).args.get(n)).cloned() };
                all.push(match (have, p) {
                    // 実行時のテストは `NaN` を自分とも等しくないとするので、偽でも違う値だとは言えない
                    (Some(h), Some(p)) => match of {
                        Some((_, t)) => self.answer(&h, p, t.as_deref()),
                        None => self.terms.same(&h, p, None),
                    },
                    _ => Cond::Opaque,
                });
            }
        }
        let inner: Vec<(usize, &Shape)> = args.iter().enumerate().filter(|(_, a)| a.refined()).collect();
        for (i, a) in inner {
            all.push(match name.as_str() {
                "tuple" => {
                    let e = self.elem_of(v, &Poly::constant(i as i128));
                    self.shape_cond(e, a)
                }
                "list" | "dict" => {
                    let root = self.root_of(v);
                    let p = self.terms.elems(root, a);
                    Cond::eq(&p, &Poly::constant(1))
                }
                _ => Cond::Opaque,
            });
        }
        Cond::And(all)
    }

    /// 値 `items` の全部に言える形。空の容器の要素には、ほかの値の要素の形も言える。
    pub(super) fn joined(&self, st: &State, items: &[ValueId]) -> Option<Shape> {
        let (empty, filled): (Vec<ValueId>, Vec<ValueId>) = items.iter().partition(|e| self.is_empty(**e));
        let filled = filled.iter().map(|e| self.describe(st, *e)).reduce(|a, b| a.join(&b));
        let like = filled.clone();
        let empty = empty.iter().map(|e| match (self.describe(st, *e), &like) {
            (Shape::Named { name, values, tags, .. }, Some(Shape::Named { name: n, args, .. })) if name == *n => {
                Shape::Named { name, args: args.clone(), values, tags }
            }
            (s, _) => s,
        });
        filled.into_iter().chain(empty).reduce(|a, b| a.join(&b))
    }

    /// 容器 `v` に、要素を足した後の要素の形。`more` は足した要素に共通の形（分からなければ `None`）。
    pub(super) fn grown_elem(&self, st: &State, v: ValueId, more: Option<Shape>) -> Option<Shape> {
        match self.is_empty(v) {
            true => more,
            false => Some(self.common_elem(st, v)?.join(&more?)),
        }
    }

    /// 要素の型の形が `from` の全部で同じなら、`v` の要素の形にする。
    pub(super) fn keep_elem_shape(&mut self, st: &State, v: ValueId, from: &[ValueId]) {
        let shapes = from.iter().filter(|f| !self.is_empty(**f)).map(|f| self.item_shape(st, *f));
        let elem = shapes.reduce(|a, b| Some(a?.join(&b?))).flatten();
        if elem.as_ref().is_some_and(Shape::refined) {
            self.info_mut(v).shape = Some(Rc::new(self.container_of("list", elem)));
        }
    }

    /// 2 つの枝の値の、どちらにも言える形。
    pub(super) fn merged_shape(&self, a: ValueId, b: ValueId) -> Option<Rc<Shape>> {
        let whole = |v: ValueId| self.info(v).shape.clone();
        let grown = |v: ValueId| {
            whole(v).filter(|s| matches!(&**s, Shape::Named { name, .. } if matches!(name.as_str(), "list" | "set" | "dict")))
        };
        // 空のほうには、もう片方の要素の形も言える（長さは `Info::len` が持つ）
        let one = match (self.is_empty(a), self.is_empty(b)) {
            (true, false) => grown(b),
            (false, true) => grown(a),
            _ => None,
        };
        if let Some(Shape::Named { name, args, .. }) = one.as_deref() {
            return Some(Rc::new(Shape::Named { name: name.clone(), args: args.clone(), values: None, tags: Vec::new() }));
        }
        let (s, t) = (whole(a)?, whole(b)?);
        Some(if s == t { s } else { Rc::new(s.join(&t)) }).filter(|s| **s != Shape::Any)
    }

    /// 容器 `v` の `at` 番目（分からなければ `None`）の要素が `inner` に替わった後の形。`items` は、替わった後の要素。
    pub(super) fn shape_with(&self, st: &State, v: ValueId, at: Option<usize>, inner: ValueId, items: Option<&Vec<ValueId>>) -> Option<Rc<Shape>> {
        let old = self.info(v).shape.as_deref();
        let name = match (old, self.info(v).kind) {
            (Some(Shape::Named { name, .. }), _) => name.as_str(),
            (None | Some(Shape::Any), Kind::List) => "list",
            (None | Some(Shape::Any), _) => return None,
            (Some(s), _) => return Some(Rc::new(s.after(Touch::SAME_LEN))),
        };
        if name == "tuple" {
            let Some(Shape::Named { args, .. }) = old else { return None };
            let new = self.describe(st, inner);
            let one = |(i, a): (usize, &Shape)| match at {
                Some(k) if k == i => new.clone(),
                Some(_) => a.clone(),
                None => a.join(&new),
            };
            let args = args.iter().enumerate().map(one).collect();
            return Some(Rc::new(Shape::Named { name: name.to_string(), args, values: None, tags: Vec::new() }));
        }
        let elem = match items {
            Some(items) => self.joined(st, items),
            None => self.common_elem(st, v).map(|e| e.join(&self.describe(st, inner))),
        };
        Some(Rc::new(self.container_of(name, elem)))
    }

    // ── ループ ──────────────────────────────────────────────────────────────────

    /// 式 `p` と同じ値の、ループ `depth` を回っても変わらない式。変わる記号は、事実の等式（`if len(row) == m:`）で消す。
    fn steady(&self, st: &State, p: &Poly, depth: u32) -> Option<Poly> {
        let fixed = |q: &Poly| !q.atoms().any(|a| self.varies(a, depth));
        let mut p = p.clone();
        for _ in 0..4 {
            let Some(a) = p.atoms().find(|a| self.varies(*a, depth)) else { return Some(p) };
            let solved = || st.facts.iter().filter_map(|c| if let Cond::Eq(q) = c { q.solve(a) } else { None });
            p = p.subst(a, &solved().find(fixed).or_else(|| solved().next())?)?;
        }
        fixed(&p).then_some(p)
    }

    /// 形 `s` のうち、ループ `depth` のどの回の値にも言えること。
    pub(super) fn steady_shape(&self, st: &State, s: &Shape, depth: u32) -> Shape {
        match s {
            Shape::Any => Shape::Any,
            Shape::Union(ts) => Shape::Union(ts.iter().map(|t| self.steady_shape(st, t, depth)).collect()),
            Shape::Named { name, args, values, tags } => {
                let values: Option<Vec<Option<Poly>>> =
                    values.as_ref().map(|vs| vs.iter().map(|p| self.steady(st, p.as_ref()?, depth)).collect());
                Shape::Named {
                    name: name.clone(),
                    args: args.iter().map(|t| self.steady_shape(st, t, depth)).collect(),
                    values: values.filter(|vs| vs.iter().any(Option::is_some)),
                    tags: tags.clone(),
                }
            }
        }
    }

    /// 要素が、長さや値テンプレートを持ちうる容器なら、その型の名前。
    fn nested_container(&self, st: &State, slot: usize) -> Option<&'static str> {
        use InferredType as T;
        let s = &st.slots[slot];
        let ty = s.decl.ty.as_deref().or(self.info(s.val).ty.as_deref());
        let (name, elem) = match (ty, self.info(s.val).kind) {
            (Some(T::ListOf(e)), _) => ("list", Some(&**e)),
            (Some(T::DictOf(_, e)), _) => ("dict", Some(&**e)),
            (Some(T::SetOf(e)), _) => ("set", Some(&**e)),
            (_, Kind::List) => ("list", None),
            _ => return None,
        };
        let plain = matches!(elem, Some(T::Int | T::UInt | T::Float | T::Complex | T::Str | T::Bytes | T::Bool | T::None));
        (!plain).then_some(name)
    }

    /// 書き換わる変数 `touched` の要素の形のうち、ループの間も成り立つものを、頭の値に付ける。`round` は、与えた頭から 1 回走らせた
    /// 後の状態。付けたものがあれば `true`。
    pub(super) fn keep_elems(
        &mut self,
        entry: &State,
        head: &mut State,
        touched: &[usize],
        round: &mut dyn FnMut(&mut Self, &State) -> Vec<State>,
    ) -> bool {
        let slots: Vec<(usize, &str)> = touched.iter().filter_map(|i| Some((*i, self.nested_container(entry, *i)?))).collect();
        if slots.is_empty() {
            return false;
        }
        let depth = self.depth;
        // 1 回走った後の要素の形。空のままなら `None`
        let after = |f: &Self, s: &State, i: usize| {
            let v = s.slots[i].val;
            (!f.is_empty(v)).then(|| f.common_elem(s, v).map_or(Shape::Any, |e| f.steady_shape(s, &e, depth)))
        };
        let empty = |f: &Self| slots.iter().any(|(i, _)| f.is_empty(entry.slots[*i].val));
        // 入る時に空なら、1 回目に足した要素から推測する
        let first = if empty(self) { round(self, entry) } else { Vec::new() };
        let mut found: Vec<(usize, &str, Shape)> = Vec::new();
        for (i, name) in slots {
            let v = entry.slots[i].val;
            let more = first.iter().filter(|_| self.is_empty(v));
            let shapes = std::iter::once(entry).chain(more).filter_map(|s| after(self, s, i));
            found.extend(shapes.reduce(|a, b| a.join(&b)).filter(Shape::refined).map(|s| (i, name, s)));
        }
        let base: Vec<ValueId> = head.slots.iter().map(|s| s.val).collect();
        for _ in 0..MAX_WEAKENED {
            for (i, name, s) in &found {
                let elem = self.container_of(name, Some(s.clone()));
                let info = Info { elems: Vec::new(), ..self.info(base[*i]).clone() };
                let v = self.new_value(info);
                self.declare_shape(v, &elem);
                self.terms.label(v, || entry.slots[*i].decl.name.to_string());
                head.slots[*i].val = v;
            }
            if found.is_empty() {
                return false;
            }
            let nexts = round(self, head);
            let mut same = true;
            for (i, _, s) in &mut found {
                let weak = nexts.iter().filter_map(|n| after(self, n, *i)).fold(s.clone(), |a, b| a.join(&b));
                if weak != *s {
                    same = false;
                    head.slots[*i].val = base[*i];
                    *s = weak;
                }
            }
            if same {
                return true;
            }
            found.retain(|(_, _, s)| s.refined());
        }
        for (i, ..) in &found {
            head.slots[*i].val = base[*i];
        }
        false
    }
}

/// 容器の型の名前と、要素の型。
fn head_of(t: &InferredType) -> Option<(&'static str, Vec<&InferredType>)> {
    match t {
        InferredType::ListOf(e) => Some(("list", vec![&**e])),
        InferredType::DictOf(k, e) => Some(("dict", vec![&**k, &**e])),
        InferredType::Tuple(ts) => Some(("tuple", ts.iter().collect())),
        _ => None,
    }
}
