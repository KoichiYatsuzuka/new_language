// type_check/refine/coded.rs — 値と番号（`codes.rs`）の行き来・値の型・大域の値。
//
// 番号を求めるのは、値テンプレートに使う値と、比べた値だけ（整数だけのプログラムでは、番号は整数の式そのもの）。
//
// ⚠ 値の番号は、1 度決めたら変えない。同じ値が枝ごとに違う型に絞り込まれるので（`if v is int:` / `else:`）、番号の決め方に使ってよいのは
//   作った時・宣言で分かっている型（`Info::ty`）だけで、絞り込んだ型は使わない。

use std::rc::Rc;

use super::asked::{bare_name, test_term};
use super::codes::{shown_lit, Group, Lit};
use super::flow::{Env, Flow};
use super::linear::{Cond, Poly};
use super::sigs::{ClassInfo, ValueTy};
use super::state::State;
use super::terms::{Term, Terms, ValueId};
use super::ty::Ty;
use super::value::{Info, Kind};
use crate::ast::{BinOp, DictEntry, Expr, UnaryOp};
use crate::type_check::types::InferredType;

/// 型の 2 つの値の `==` から、中身について何が言えるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Equality {
    /// 何も言えない（自分の `__eq__` を持つクラスは、中身の一部だけを比べるかもしれない）
    Opaque,
    /// 真なら中身が同じ。偽でも違うとは言えず（中に `NaN` があるかもしれない）、もう 1 度比べても同じ答えとは限らない（同じもの
    /// どうしなら中を見ずに真にする・関数は写すと別のものになる）
    Implies,
    /// 真なら中身が同じ。偽でも違うとは言えない（`NaN` は自分とも等しくない）が、答えはいつも同じ
    Repeats,
    /// 中身が同じことと、ちょうど同じ
    Exact,
}

impl<'a> Flow<'a> {
    // ── 値の番号 ────────────────────────────────────────────────────────────────

    /// 中身が同じ、元の値。
    pub(super) fn content_of(&self, v: ValueId) -> ValueId {
        self.info(v).content.unwrap_or(v)
    }

    /// 値 `v` の番号。
    pub(super) fn code_of(&mut self, v: ValueId) -> Poly {
        let i = self.info(v);
        if let Some(p) = i.code.as_ref().or(i.int.as_ref()) {
            return p.clone();
        }
        let root = self.content_of(v);
        let p = if root == v { self.first_code(v) } else { self.code_of(root) };
        self.info_mut(v).code = Some(p.clone());
        p
    }

    fn first_code(&mut self, v: ValueId) -> Poly {
        let i = self.info(v);
        if i.is_none {
            return Terms::none();
        }
        if let (Some(c), true) = (i.cond.clone(), i.surely(&InferredType::Bool)) {
            if let Some(p) = self.terms.bool_code(&c) {
                return p;
            }
            let c = self.flag(Term::Bool(v));
            return self.terms.bool_code(&c).expect("a flag has a code");
        }
        let group = match i.kind {
            Kind::List => Some(Group::List),
            Kind::Tuple => Some(Group::Tuple),
            _ => None,
        };
        if let (Some(g), Some(items)) = (group, i.items.clone()) {
            let ps = items.iter().map(|e| self.code_of(*e)).collect();
            return self.terms.items(g, ps);
        }
        // 演算の結果は、同じ値から計算すれば同じ
        if let Some((op, a, b)) = i.app.clone() {
            let (kind, t) = (i.kind, i.ty.clone());
            let float = matches!(t.as_deref(), Some(InferredType::Float | InferredType::Complex));
            if float || kind != Kind::Unknown {
                let (p, q) = (self.code_of(a), self.code_of(b));
                if let (Kind::Text, BinOp::Mul, Some(r)) = (kind, &op, self.terms.repeated(&p, &q)) {
                    return r;
                }
                return match kind {
                    Kind::Text if op == BinOp::Add => self.terms.concat(&p, &q),
                    _ if matches!(t.as_deref(), Some(InferredType::Float)) => self.terms.applied_float(&op, &p, &q),
                    _ => self.terms.applied(&op, &p, &q),
                };
            }
        }
        let p = self.terms.poly(Term::Int(v));
        // `v is None` を確かめたら、番号も分かる
        if self.info(v).ty.as_deref().is_none_or(may_be_none) {
            let is_none = Term::Is(v, "None".to_string());
            let flag = self.terms.poly(is_none.clone());
            let (one, none) = (Poly::constant(1), Terms::none());
            let both = Cond::And(vec![Cond::eq(&flag, &one), Cond::eq(&p, &none)]);
            let neither = Cond::And(vec![Cond::ne(&flag, &one), Cond::ne(&p, &none)]);
            self.terms.link(is_none, Cond::Or(vec![both, neither]));
        }
        p
    }

    /// もう分かっている番号（新しく求めない）。
    pub(super) fn known_code(&self, v: ValueId) -> Option<Poly> {
        let i = self.info(v);
        let known = i.code.clone().or_else(|| i.int.clone());
        known.or_else(|| i.is_none.then(Terms::none)).or_else(|| i.content.and_then(|r| self.info(r).code.clone()))
    }

    /// 整数の値の記号。もう番号があるなら、それ。
    pub(super) fn int_symbol(&mut self, v: ValueId, unsigned: bool) -> Poly {
        let root = self.content_of(v);
        let i = self.info(root);
        if let Some(p) = self.info(v).code.as_ref().or(i.code.as_ref()).or(i.int.as_ref()) {
            return p.clone();
        }
        let sure = i.surely(if unsigned { &InferredType::UInt } else { &InferredType::Int });
        let p = self.terms.poly(if unsigned && sure { Term::Count(root) } else { Term::Int(root) });
        if root != v || !sure {
            self.info_mut(root).code = Some(p.clone());
        }
        p
    }

    /// 番号 `p` の値。`t` はその型。
    pub(super) fn value_of_code(&mut self, p: &Poly, t: Option<&Rc<InferredType>>) -> ValueId {
        // 値そのものの記号なら、その値
        if let Some(Term::Int(v) | Term::Count(v)) = p.as_atom().map(|a| self.terms.term(a).clone()) {
            if self.code_of(v) == *p {
                return v;
            }
        }
        if let Some(v) = self.coded.get(p) {
            return *v;
        }
        // 決まっている値なら、`Union` のどれかも分かる
        let known = self.terms.type_of(p).filter(|_| t.is_none_or(|t| is_wide(t)));
        let t = known.map(Rc::new).or_else(|| t.cloned());
        let v = match t.as_deref() {
            Some(InferredType::Int | InferredType::UInt) if self.terms.lit_of(p).is_none() => return self.int_value(Some(p.clone())),
            Some(InferredType::Bool) => {
                let c = self.terms.truth(p);
                self.bool_value(c)
            }
            Some(InferredType::None) => self.new_value(Info { is_none: true, ..Info::default() }),
            _ => {
                let v = self.unknown();
                match self.terms.lit_of(p) {
                    Some(Lit::Str(s)) => self.info_mut(v).len = Some(Poly::constant(s.chars().count() as i128)),
                    Some(Lit::Bytes(b)) => self.info_mut(v).len = Some(Poly::constant(b.len() as i128)),
                    Some(Lit::Items(Group::Set, ks)) => self.info_mut(v).len = Some(Poly::constant(ks.len() as i128)),
                    Some(Lit::Items(Group::Dict, ks)) => self.info_mut(v).len = Some(Poly::constant(ks.len() as i128 / 2)),
                    _ => {}
                }
                if let Some((_, ps)) = self.terms.items_of(p) {
                    let items = ps.iter().enumerate().map(|(i, q)| {
                        let t = t.as_deref().and_then(|t| elem_type(t, Some(i))).map(Rc::new);
                        self.value_of_code(q, t.as_ref())
                    });
                    let items: Vec<ValueId> = items.collect();
                    let i = self.info_mut(v);
                    (i.len, i.items) = (Some(Poly::constant(items.len() as i128)), Some(Rc::new(items)));
                }
                v
            }
        };
        let depth = p.atoms().map(|a| self.atom_depth(a)).max().unwrap_or(0);
        let i = self.info_mut(v);
        (i.code, i.ty, i.depth) = (Some(p.clone()), t.clone(), depth);
        if let Some(t) = &t {
            self.typed(v, t);
        }
        let shown = self.terms.show(p);
        self.terms.label(v, || shown);
        self.coded.insert(p.clone(), v);
        v
    }

    /// リテラル（リテラルだけの `set` / `dict`・`b"..."` も）の値。
    pub(super) fn constant(&mut self, e: &Expr) -> Option<ValueId> {
        let p = match e {
            Expr::Int(k) => return Some(self.int_value(Some(Poly::constant(i128::from(*k))))),
            Expr::Bool(b) => return Some(self.bool_value(if *b { Cond::True } else { Cond::False })),
            Expr::None => return Some(self.new_value(Info { is_none: true, ..Info::default() })),
            Expr::Str(_) | Expr::Float(_) | Expr::ImaginaryLit(_) | Expr::Set(_) | Expr::Dict(..) | Expr::Call { .. } => self.constant_code(e)?,
            _ => return None,
        };
        Some(self.value_of_code(&p, None))
    }

    /// リテラルの番号。
    pub(super) fn constant_code(&mut self, e: &Expr) -> Option<Poly> {
        Some(match e {
            Expr::Int(k) => Poly::constant(i128::from(*k)),
            Expr::Bool(b) => self.terms.bool_code(if *b { &Cond::True } else { &Cond::False })?,
            Expr::None => Terms::none(),
            Expr::Str(s) => self.terms.text(s),
            Expr::Float(x) => self.terms.float(*x),
            Expr::ImaginaryLit(x) => {
                let l = Lit::Imaginary(x.to_bits());
                self.terms.lit(l.clone(), || shown_lit(&l))
            }
            Expr::UnaryOp { op: UnaryOp::Neg, operand } => {
                let p = self.constant_code(operand)?;
                match (Terms::float_of(&p), self.terms.type_of(&p)) {
                    (Some(x), _) => self.terms.float(-x),
                    (_, Some(InferredType::Int)) => p.neg()?,
                    _ => return None,
                }
            }
            Expr::Tuple(xs) | Expr::List(xs, _) => {
                let ps = xs.iter().map(|x| if x.is_spread() { None } else { self.constant_code(x.expr()) }).collect::<Option<Vec<_>>>()?;
                self.terms.items(if matches!(e, Expr::Tuple(_)) { Group::Tuple } else { Group::List }, ps)
            }
            Expr::Set(xs) => {
                let mut ps = xs.iter().map(|x| if x.is_spread() { None } else { self.constant_code(x.expr()) }).collect::<Option<Vec<_>>>()?;
                ps.sort_by_key(Poly::as_const);
                ps.dedup();
                self.same_type(ps.iter())?;
                self.terms.items(Group::Set, ps)
            }
            Expr::Dict(xs, _) => {
                let mut all = std::collections::BTreeMap::new();
                for d in xs {
                    let DictEntry::Pair(k, v) = d else { return None };
                    let (k, v) = (self.constant_code(k)?, self.constant_code(v)?);
                    all.insert(k.as_const()?, v);
                }
                let keys: Vec<Poly> = all.keys().copied().map(Poly::constant).collect();
                self.same_type(keys.iter())?;
                self.terms.items(Group::Dict, all.into_iter().flat_map(|(k, v)| [Poly::constant(k), v]).collect())
            }
            Expr::Call { .. } => {
                let l = Lit::Bytes(crate::dep_syntax::bytes_literal(e)?);
                self.terms.lit(l.clone(), || shown_lit(&l))
            }
            _ => return None,
        })
    }

    /// 集合の要素（辞書の鍵）の型がどれも同じか。違う型の鍵が等しいかは、ここでは決めない。
    fn same_type<'p>(&self, mut ps: impl Iterator<Item = &'p Poly>) -> Option<()> {
        let first = ps.next().and_then(|p| self.terms.type_of(p));
        ps.all(|p| self.terms.type_of(p) == first).then_some(())
    }

    /// `-v`。符号を変えられない値なら `None`。
    pub(super) fn negated(&mut self, v: ValueId) -> Option<ValueId> {
        if let Some(p) = self.info(v).int.clone() {
            let p = p.neg()?;
            return Some(self.int_value(Some(p)));
        }
        let t = self.type_of_value(v).filter(|t| matches!(**t, InferredType::Float | InferredType::Complex))?;
        let p = self.code_of(v);
        let p = match Terms::float_of(&p) {
            Some(x) => self.terms.float(-x),
            None => self.terms.poly(Term::App("-", vec![p])),
        };
        Some(self.value_of_code(&p, Some(&t)))
    }

    // ── 型 ──────────────────────────────────────────────────────────────────────

    /// 式 `e` の値 `v` の型を覚える。`t` は型検査がこの式に付けた型。
    ///
    /// 名前に付いた型は絞り込んだ後のものかもしれないので使わず、分からないことにする。
    pub(super) fn note_type(&mut self, v: ValueId, e: &Expr, t: Option<&'a InferredType>) {
        if self.info(v).typed() {
            return;
        }
        let narrowed = matches!(super::effects::root_name(e), Some(_)) && !matches!(e, Expr::Attr { .. } | Expr::Subscript { .. });
        let t = match t.filter(|_| !narrowed) {
            Some(t) => Rc::clone(self.seen_types.entry(std::ptr::from_ref(t)).or_insert_with(|| Rc::new(t.clone()))),
            None => Rc::new(InferredType::Unresolved),
        };
        self.info_mut(v).ty = Some(t);
    }

    /// 値の型（作った時・宣言で分かったもの）。分からなければ `None`。
    pub(super) fn type_of_value(&self, v: ValueId) -> Option<Rc<InferredType>> {
        let i = self.info(v);
        if let Some(t) = i.code.as_ref().and_then(|p| self.terms.type_of(p)) {
            return Some(Rc::new(t));
        }
        let made = match i {
            _ if i.ty.is_some() => return i.ty.clone(),
            _ if i.is_none => InferredType::None,
            _ if i.int.is_some() => InferredType::Int,
            _ if i.cond.is_some() => InferredType::Bool,
            Info { kind: Kind::Tuple, items: Some(items), .. } => {
                let ts = items.iter().map(|e| self.type_of_value(*e).map_or(InferredType::Unresolved, |t| (*t).clone()));
                InferredType::Tuple(ts.collect())
            }
            Info { kind: Kind::List, items: Some(items), .. } => {
                let mut ts = items.iter().map(|e| self.type_of_value(*e).map_or(InferredType::Unresolved, |t| (*t).clone()));
                let first = ts.next().unwrap_or(InferredType::Never);
                InferredType::ListOf(Box::new(if ts.all(|t| t == first) { first } else { InferredType::Unresolved }))
            }
            _ => return None,
        };
        Some(Rc::new(made))
    }

    /// モジュール `module` に書いた型注釈 `ann` の型（クラスの名前は修飾名）。
    pub(super) fn type_in(&mut self, ann: &str, module: &str) -> Option<Rc<InferredType>> {
        if let Some(t) = self.types.get(module).and_then(|m| m.get(ann)) {
            return t.clone();
        }
        let core = self.tables.core_ann(module, ann).into_owned();
        let prev = self.reg.scopes.enter(module);
        let t = InferredType::from_ann(&core).map(|t| Rc::new(self.tc.resolve_protocols(&t)));
        self.reg.scopes.leave(prev);
        self.types.entry(module.to_string()).or_default().insert(ann.to_string(), t.clone());
        t
    }

    /// クラス `c` の値テンプレート `t` の型。
    pub(super) fn template_type(&mut self, c: &ClassInfo, t: &ValueTy) -> Option<Rc<InferredType>> {
        self.type_in(&t.core, &c.module)
    }

    /// 型 `t` の値の中身が、作った後に変わりうるか。
    pub(super) fn is_frozen(&self, t: &InferredType) -> bool {
        use InferredType as T;
        match t {
            T::Int | T::UInt | T::Float | T::Complex | T::Str | T::Bytes | T::Bool | T::None | T::TypeVal | T::TypeValOf(_) | T::Function { .. } => true,
            T::Tuple(ts) | T::Union(ts) => ts.iter().all(|t| self.is_frozen(t)),
            T::FrozenSetOf(t) => self.is_frozen(t),
            T::NamedInstance(n) => self.reg.enum_members(n).is_some(),
            _ => false,
        }
    }

    // ── 等しさ ──────────────────────────────────────────────────────────────────

    pub(super) fn equality(&mut self, t: &InferredType, depth: u32) -> Equality {
        use Equality::{Exact, Implies, Opaque, Repeats};
        use InferredType as T;
        let inside = |e: Equality| if e == Repeats { Implies } else { e };
        let all = |f: &mut Self, ts: &mut dyn Iterator<Item = &T>| inside(ts.map(|t| f.equality(t, depth + 1)).min().unwrap_or(Exact));
        match t {
            _ if depth > 8 => Opaque,
            T::Int | T::UInt | T::Str | T::Bytes | T::Bool | T::None | T::Never => Exact,
            T::Float | T::Complex | T::TypeVal | T::TypeValOf(_) => Repeats,
            T::Function { .. } => Implies,
            T::ListOf(e) | T::SetOf(e) | T::FrozenSetOf(e) => all(self, &mut std::iter::once(&**e)),
            T::DictOf(k, e) => all(self, &mut [&**k, &**e].into_iter()),
            T::Tuple(ts) => all(self, &mut ts.iter()),
            T::NamedInstance(n) if self.reg.enum_members(n).is_some() => Exact,
            T::NamedInstance(_) | T::GenericInstance { .. } => {
                let Some(c) = self.class_named(&t.to_string()) else { return Opaque };
                if c.methods.contains_key("__eq__") || self.trait_declaring(&c.name, "__eq__", 0).is_some() {
                    return Opaque;
                }
                let fields = c.fields.values().filter(|f| matches!(f.kind, crate::ast::FieldKind::Let | crate::ast::FieldKind::Mut));
                fields
                    .map(|f| match self.type_in(&f.ann, &c.module) {
                        Some(t) => self.equality(&t, depth + 1),
                        None => Opaque,
                    })
                    .min()
                    .map_or(Exact, inside)
            }
            _ => Opaque,
        }
    }

    /// 比較 `a op b` の条件。`ta` / `tb` はここでの型（絞り込んだ後の型でよい）。何も言えない比較は `None`。
    pub(super) fn compared(&mut self, op: &BinOp, a: ValueId, b: ValueId, ta: Option<&InferredType>, tb: Option<&InferredType>) -> Option<Cond> {
        let c = self.compared_codes(op, a, b, ta, tb);
        // 中身が等しければ、長さも等しい
        let kind = self.info(a).kind;
        if matches!(op, BinOp::Eq | BinOp::NotEq) && kind != Kind::Unknown && kind == self.info(b).kind {
            self.need_len(a);
            self.need_len(b);
            if let (Some(m), Some(n)) = (&self.info(a).len, &self.info(b).len) {
                // 空の値は 1 つだけなので、空との比較は、長さが 0 かどうかと同じ
                let empty = (m.as_const() == Some(0) || n.as_const() == Some(0)) && self.same_kind_of_type(a, b);
                let len = Cond::eq(m, n);
                if empty {
                    if let Some(eq @ Cond::Eq(_)) = c.map(|c| if *op == BinOp::Eq { c } else { c.negate() }) {
                        self.terms.imply(&eq, &len);
                        self.terms.imply(&len, &eq);
                    }
                    return Some(if *op == BinOp::Eq { len } else { len.negate() });
                }
                let c = c?;
                let eq = if *op == BinOp::Eq { c.clone() } else { c.negate() };
                if let Cond::Eq(_) = eq {
                    self.terms.imply(&eq, &len);
                } else {
                    let eq = Cond::And(vec![eq, len]);
                    return Some(if *op == BinOp::Eq { eq } else { eq.negate() });
                }
                return Some(c);
            }
        }
        c
    }

    /// 2 つの値が、同じ種類の容器（`list` どうし・`str` どうし …。要素の型は違ってもよい）だと分かっているか。
    fn same_kind_of_type(&self, a: ValueId, b: ValueId) -> bool {
        let kind = |v: ValueId| self.type_of_value(v).filter(|t| !matches!(**t, InferredType::Unresolved)).map(|t| std::mem::discriminant(&*t));
        kind(a).is_some() && kind(a) == kind(b)
    }

    fn compared_codes(&mut self, op: &BinOp, a: ValueId, b: ValueId, ta: Option<&InferredType>, tb: Option<&InferredType>) -> Option<Cond> {
        use InferredType as T;
        if let (Some(p), Some(q)) = (&self.info(a).int, &self.info(b).int) {
            return Some(super::terms::compare(op, p, q));
        }
        let (own_a, own_b) = (self.type_of_value(a), self.type_of_value(b));
        let known = |t: Option<&InferredType>, own: &Option<Rc<InferredType>>| -> Option<InferredType> {
            t.filter(|t| !matches!(t, T::Unresolved)).or(own.as_deref()).cloned()
        };
        let (x, y) = (known(ta, &own_a)?, known(tb, &own_b)?);
        let eq = matches!(op, BinOp::Eq | BinOp::NotEq);
        let number = |t: &T| matches!(t, T::Int | T::UInt | T::Float);
        match (&x, &y) {
            (T::Float, y) | (y, T::Float) if number(y) => {
                let (p, q) = (self.code_of(a), self.code_of(b));
                // 整数の記号との比較は、丸めがあるので言えない
                let symbol = |v: ValueId, p: &Poly| self.info(v).int.is_some() && p.as_const().is_none();
                (!symbol(a, &p) && !symbol(b, &q)).then(|| self.terms.compare_floats(op, &p, &q))
            }
            (T::Str, T::Str) | (T::Bytes, T::Bytes) => {
                let (p, q) = (self.code_of(a), self.code_of(b));
                Some(self.terms.compare_text(op, &p, &q))
            }
            _ if !eq => None,
            (T::Bool, T::Bool) => {
                let (p, q) = (self.info(a).cond.clone()?, self.info(b).cond.clone()?);
                let same = Cond::Or(vec![Cond::And(vec![p.clone(), q.clone()]), Cond::And(vec![p.negate(), q.negate()])]);
                Some(if *op == BinOp::Eq { same } else { same.negate() })
            }
            // 型の値どうし: `==` はクラスの同一性
            _ => {
                let (ex, ey) = (self.equality(&x, 0), self.equality(&y, 0));
                if ex.min(ey) == Equality::Opaque {
                    return None;
                }
                let (p, q) = (self.code_of(a), self.code_of(b));
                let same = self.answer(&p, &q, Some(if ex == Equality::Exact { &y } else { &x }));
                Some(if *op == BinOp::Eq { same } else { same.negate() })
            }
        }
    }

    /// 型 `t` の、番号が `p` と `q` の値の中身を比べた答え。真なら同じ値で、`NaN` を含みえない型なら偽は違う値。
    pub(super) fn answer(&mut self, p: &Poly, q: &Poly, t: Option<&InferredType>) -> Cond {
        let same = self.terms.same(p, q, t);
        let how = t.map_or(Equality::Opaque, |t| self.equality(t, 0));
        // 決まっている値どうしなら、`NaN` があるかも分かる
        if same == Cond::False || how == Equality::Exact || (p == q && self.terms.equals_itself(p)) {
            return same;
        }
        if how == Equality::Repeats {
            return Cond::And(vec![self.terms.equal_flag(p, q), same]);
        }
        let v = self.opaque_bool();
        Cond::And(vec![self.info(v).cond.clone().unwrap_or(Cond::Opaque), same])
    }

    /// 値 `v` が型 `want` の所に入らないなら、その理由（`v` の型の書き方）。入ると言えるか、型が分からなければ `None`。
    ///
    /// `Union` の値は、合わない成員でないと `st` で分かっていれば入る（`if n is int:` の中の `n`）。
    pub(super) fn misfit(&mut self, st: Option<&State>, v: ValueId, want: &InferredType) -> Option<String> {
        use InferredType as T;
        let have = self.type_of_value(v)?;
        let tc = self.tc;
        let ok = |t: &T| tc.types_compatible(t, want, crate::type_check::type_utils::Site::Other);
        if ok(&have) {
            return None;
        }
        let shown = have.to_string();
        let (T::Union(ts), Some(st)) = (&*have, st) else { return Some(shown) };
        let root = self.content_of(v);
        let viewed = self.reach.names_new_type(&have);
        for t in ts.iter().filter(|t| !ok(t)) {
            let is = self.flag(test_term(root, bare_name(t), viewed));
            let wanted = self.flag(test_term(root, bare_name(want), viewed));
            if !self.holds(st, &is.negate()) && !self.holds(st, &wanted) {
                return Some(shown);
            }
        }
        None
    }

    // ── 大域の値 ────────────────────────────────────────────────────────────────

    /// モジュール `module` に書いた、変数でない名前 `written`（定数・enum のメンバー・関数・クラス・型）の値。変わりうるものと
    /// 知らない名前は `None`。
    pub(super) fn named_value(&mut self, module: &str, written: &str) -> Option<ValueId> {
        let q = self.tables.resolve_in(module, written);
        if let Some(v) = self.global_value(&q) {
            return Some(v);
        }
        let prev = self.reg.scopes.enter(module);
        let r = self.reg.resolve(written).into_owned();
        self.reg.scopes.leave(prev);
        if r != q {
            if let Some(v) = self.global_value(&r) {
                return Some(v);
            }
        }
        // 組み込みの型と関数（同じ名前の大域・取り込んだ名前があれば、そちら）
        if q != super::sigs::qualify(module, written) || (*module == *self.module && self.is_toplevel_var(written)) {
            return None;
        }
        let builtin = InferredType::from_ann(written).filter(|t| !matches!(t, InferredType::NamedInstance(_)));
        if builtin.is_none() && !super::effects::is_builtin(written) {
            return None;
        }
        let p = self.terms.lit(Lit::Named(written.to_string()), || written.to_string());
        let t = builtin.map(|t| Rc::new(InferredType::TypeValOf(Box::new(t))));
        Some(self.value_of_code(&p, t.as_ref()))
    }

    /// enum `path`（書いたままの名前）のメンバー。
    pub(super) fn enum_member(&mut self, path: &str, member: &str) -> Option<ValueId> {
        let of = self.reg.resolve(path).into_owned();
        self.reg.enum_members(&of)?.contains_key(member).then(|| self.global_value(&format!("{of}.{member}"))).flatten()
    }

    /// 修飾名 `q` の、変わらない大域の値。
    pub(super) fn global_value(&mut self, q: &str) -> Option<ValueId> {
        if let Some(v) = self.globals.get(q) {
            return Some(*v);
        }
        // 大域の値は、ループの中で初めて見ても、回るたびに変わりはしない
        let depth = std::mem::replace(&mut self.depth, 0);
        let v = self.new_global(q);
        self.depth = depth;
        let v = v?;
        self.terms.label(v, || q.to_string());
        self.globals.insert(q.to_string(), v);
        Some(v)
    }

    fn new_global(&mut self, q: &str) -> Option<ValueId> {
        let tables = self.tables;
        if let Some(k) = tables.consts.get(q) {
            return Some(self.int_value(Some(Poly::constant(*k))));
        }
        if let Some(f) = tables.fixed.get(q) {
            let class = f.ann.as_deref().and_then(|a| self.class_in(a, &f.module));
            if class.is_some_and(|c| c.methods.contains_key("__get__")) {
                return None;
            }
            let t = match &f.ann {
                Some(a) => self.type_in(a, &f.module),
                None => self.reach.type_of(&f.init).map(Rc::new),
            };
            // 自分を使う初期値（実行すれば例外）でも、止まるように先に置く
            let v = self.unknown();
            self.info_mut(v).ty = t.clone();
            self.terms.label(v, || q.to_string());
            self.globals.insert(q.to_string(), v);
            let env = Env { module: Rc::clone(&f.module), ..Env::default() };
            let v = self.decl_value(&f.init, &env).unwrap_or(v);
            if let Some(t) = t {
                self.typed(v, &t);
            }
            if let Some(s) = self.global_shape(q) {
                self.declare_shape(v, &s);
            }
            return Some(v);
        }
        if let Some((of, member)) = q.rsplit_once('.') {
            if self.reg.enum_members(of).is_some_and(|m| m.contains_key(member)) {
                let full = self.reg.resolve(of).into_owned();
                if full != of {
                    return self.global_value(&format!("{full}.{member}"));
                }
                let t = Rc::new(InferredType::NamedInstance(full));
                let k = tables.enums.get(of).and_then(|m| m.get(member)).copied();
                let Some(k) = k else {
                    // 値が分からないメンバー: 名前ごとに 1 つの記号
                    return Some(self.new_value(Info { ty: Some(t), ..Info::default() }));
                };
                let p = self.terms.lit(Lit::Enum(of.to_string(), k), || q.to_string());
                return Some(self.value_of_code(&p, Some(&t)));
            }
        }
        let class = tables.classes.contains_key(q);
        if !class && !tables.fns.contains_key(q) {
            return None;
        }
        let p = self.terms.lit(Lit::Named(q.to_string()), || q.to_string());
        let t = match class {
            true => Some(InferredType::TypeValOf(Box::new(InferredType::NamedInstance(q.to_string())))),
            false => self.tc.fn_value_type(q),
        };
        Some(self.value_of_code(&p, t.map(Rc::new).as_ref()))
    }

    /// 式 `e` のテンプレートの具体化（`Box[int]`）を、クラスの値として読んだもの。
    pub(super) fn class_code(&mut self, c: &ClassInfo) -> ValueId {
        let name = c.name.to_string();
        let p = self.terms.lit(Lit::Named(name.clone()), || name.clone());
        self.value_of_code(&p, Some(&Rc::new(InferredType::TypeValOf(Box::new(InferredType::NamedInstance(name))))))
    }

    pub(super) fn class_or_unknown(&mut self, c: Option<Rc<ClassInfo>>) -> ValueId {
        match c {
            Some(c) => self.class_code(&c),
            None => self.unknown(),
        }
    }

    // ── 値テンプレート ────────────────────────────────────────────────────────────

    /// 宣言した値テンプレート `name` の、分からない値。
    pub(super) fn template_value(&mut self, name: &str, t: &ValueTy, env: &Env) -> ValueId {
        let v = self.unknown();
        self.terms.label(v, || name.to_string());
        if t.ty.refined() {
            let shape = self.shape_of(&t.ty, env);
            self.info_mut(v).shape = Some(Rc::new(shape));
        }
        self.typed_by_ann(v, &t.core, &env.module);
        v
    }

    /// 型 `t` の中の値テンプレートの式と、それが入るクラスの値テンプレート（リストの長さなら `None`）。
    pub(super) fn written_in(&self, t: &Ty, module: &str, out: &mut Vec<(Expr, Option<(Rc<ClassInfo>, usize)>)>) {
        match t {
            Ty::Plain(_) => {}
            Ty::Tagged(t, _) => self.written_in(t, module, out),
            Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().for_each(|t| self.written_in(t, module, out)),
            Ty::Named { args, values, .. } => {
                let class = self.class_in(&t.head(), module);
                for (i, e) in values.iter().flatten().enumerate() {
                    out.push((e.clone(), class.clone().filter(|c| i < c.values.len()).map(|c| (c, i))));
                }
                args.iter().for_each(|t| self.written_in(t, module, out));
            }
        }
    }
}

impl Info {
    /// 型が、作り方か宣言から分かっているか。
    pub(super) fn typed(&self) -> bool {
        self.ty.is_some() || self.int.is_some() || self.cond.is_some() || self.is_none || self.items.is_some()
    }

    /// 型 `t` の値だと、作った時か宣言で分かっているか。型を覚えていない値の整数・真偽は、作った時のもの。
    pub(super) fn surely(&self, t: &InferredType) -> bool {
        self.ty.as_deref().is_none_or(|own| own == t)
    }
}

/// 型 `t` の値が `None` でありうるか。
fn may_be_none(t: &InferredType) -> bool {
    match t {
        InferredType::Union(ts) => ts.iter().any(may_be_none),
        InferredType::NamedInstance(n) => n == "object",
        t => matches!(t, InferredType::None | InferredType::Any | InferredType::Unresolved | InferredType::Protocol(..)),
    }
}

/// 値の種類が決まらない型か。
fn is_wide(t: &InferredType) -> bool {
    may_be_none(t) || matches!(t, InferredType::Union(_) | InferredType::Intersection(_))
}

/// 型 `t` の値の `i` 番目の要素の型（リストなら、どの要素も同じ）。
pub(super) fn elem_type(t: &InferredType, i: Option<usize>) -> Option<InferredType> {
    use InferredType as T;
    match t {
        T::ListOf(e) | T::FixedListOf(e) | T::SetOf(e) | T::FrozenSetOf(e) => Some((**e).clone()),
        T::Tuple(ts) => ts.get(i?).cloned(),
        T::Str => Some(T::Str),
        T::Bytes => Some(T::Int),
        _ => None,
    }
}
