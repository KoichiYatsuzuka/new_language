// type_check/refine/loops.rs — ループの間も成り立つ条件を見つける（dependent_types_plan.md の 2-3）。
//
// ループの本体は何度も走るので、本体が書き換える変数は「何回目かの頭の値」として新しい記号にする。その記号について言えそうな条件
// （`i >= i0`・`i == i0 + 2 * k`・`i <= n` …。`k` は回った数）を候補として並べ、
//   1. ループに入る時に成り立ち、
//   2. 頭で成り立つなら、本体を 1 回走らせた後も成り立つ
// ものだけを残す（残った全部を仮定して 2 を確かめ、落ちなくなるまで繰り返す）。本体の中の条件は、残ったものを仮定して照らす。

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use super::flow::{Flow, Frame, Names};
use super::linear::{Atom, Cond, Poly};
use super::sigs::ClassInfo;
use super::state::{Open, State, VarDecl};
use super::terms::{Term, ValueId};
use super::ty::Shape;
use super::value::{Info, Kind, Seq};
use crate::ast::{Expr, FieldKind, Stmt};

/// 頭の値のうち、条件を探す量の数の上限。
const MAX_MEASURES: usize = 16;
/// 量どうしの関係を探す、量の数の上限。
const MAX_PAIRED: usize = 6;
/// 候補を絞る繰り返しの上限。超えたら、条件なしで進む。
const MAX_ROUNDS: usize = 8;

/// 値の中の量。
#[derive(Debug, Clone)]
enum Part {
    Int,
    Len,
    /// クラスの値テンプレート
    Arg(String),
    /// タグ（付いているなら 1）
    Tag(String),
    Field(String, Box<Part>),
}

/// ループの頭で新しい記号にした量。
struct Measure {
    slot: usize,
    part: Part,
    /// `part` を持つクラス。クラスの決まっていない値は、これのものとして見た時の量（[`Flow::view_as`]）
    class: Option<Rc<ClassInfo>>,
    /// 頭での記号
    head: Atom,
    /// 入る時の値
    entry: Poly,
}

/// ループの間も成り立つ条件の候補。
struct Candidate {
    cond: Cond,
    /// `量 == 式` の形なら、その量の記号と式
    exact: Option<(Atom, Poly)>,
}

/// 1 回走らせた結果。
#[derive(Default)]
struct Round {
    /// 次の回へ進む状態（本体の終わりと `continue`）
    next: Vec<State>,
    breaks: Vec<State>,
    yields: Vec<ValueId>,
}

type Step<'s, 'a> = &'s mut dyn FnMut(&mut Flow<'a>, &mut State, &Poly);

impl<'a> Flow<'a> {
    pub(super) fn exec_while(&mut self, st: &mut State, cond: &Expr, body: &[Stmt], collect: bool) -> Vec<ValueId> {
        let names = self.reach.writes(&self.module, body, Some(cond));
        let truth = |f: &mut Flow<'a>, st: &mut State| f.truth(st, cond);
        self.run_loop(
            st,
            names,
            collect,
            &mut |f, st, _| {
                let c = truth(f, st);
                st.assume(c);
                f.exec_body(st, body);
            },
            None,
            Some(&mut |f, st| truth(f, st)),
        )
    }

    pub(super) fn exec_for(
        &mut self,
        st: &mut State,
        targets: &[String],
        mut_targets: bool,
        iter: &Expr,
        body: &[Stmt],
        collect: bool,
    ) -> Vec<ValueId> {
        let it = self.eval(st, iter);
        // ループ変数は、これらの要素そのもの
        let mut roots = Names::new();
        self.reach.roots(&self.module, iter, &mut roots);
        let mut names = self.reach.writes(&self.module, body, None);
        if targets.iter().any(|t| names.contains(t)) {
            names.extend(roots.iter().cloned());
        }
        // 回すものを本体が書き換えるなら、何回回るかも、何番目が何かも分からない
        let hit = self.touched(st, &names);
        let steady = !roots.iter().filter_map(|r| st.find(r)).any(|i| hit.contains(&i) || st.slots[i].decl.always);
        // 要素は、回しているものと一緒に変わる
        let open = roots.iter().filter_map(|r| st.find(r)).any(|i| st.slots[i].decl.open > Open::Never);
        let always = roots.iter().filter_map(|r| st.find(r)).any(|i| st.slots[i].decl.always);
        let count = self.info(it).len.clone().filter(|_| steady);
        let known = count.is_some();
        let alias = (!mut_targets && !roots.is_empty()).then(|| Rc::new(roots.iter().map(|r| Rc::from(r.as_str())).collect()));
        // 要素そのものなので、書き換えは元の宣言と照らす
        let (mut shape, mut loose) = (None, false);
        if !mut_targets && targets.len() == 1 && super::effects::root_name(iter).is_some() {
            shape = self.container_shape(st, iter).and_then(|s| s.elem().cloned()).filter(Shape::breakable).map(Rc::new);
            loose = shape.is_none() && self.loose_place(st, iter);
        } else if !mut_targets {
            loose = self.breaks_inside(st, &roots);
        }
        let n = count.clone();
        self.run_loop(
            st,
            names,
            collect,
            &mut |f, st, k| {
                // 回すのが Python のものなら、その `__next__` が走る
                if f.reach.maybe_python(iter) {
                    f.outer_call(st);
                }
                if let Some(n) = &n {
                    st.assume(Cond::lt(k, n));
                }
                let vals = f.round_values(st, it, k, known, targets.len());
                for (name, v) in targets.iter().zip(vals) {
                    let v = if mut_targets { f.copy_of(v) } else { v };
                    f.terms.label(v, || name.clone());
                    let decl = match mut_targets {
                        true => f.var(name, true),
                        false => {
                            let open = if open { Open::Contents } else { Open::Never };
                            VarDecl { alias_of: alias.clone(), open, always, loose, shape: shape.clone(), ..VarDecl::new(name, false) }
                        }
                    };
                    st.declare(decl, v);
                }
                f.exec_body(st, body);
            },
            count.as_ref(),
            None,
        )
    }

    /// `k` 回目（0 から）に、ループ変数へ入る値。
    fn round_values(&mut self, st: &mut State, it: ValueId, k: &Poly, known: bool, n: usize) -> Vec<ValueId> {
        let whole = self.round_value(st, it, k, known);
        if n == 1 {
            return vec![whole];
        }
        (0..n).map(|j| self.elem_of(whole, &Poly::constant(j as i128))).collect()
    }

    fn round_value(&mut self, st: &mut State, it: ValueId, k: &Poly, known: bool) -> ValueId {
        match self.info(it).seq.clone() {
            Some(Seq::Range { start, stop, step }) => {
                let i = k.mul(&Poly::constant(step)).and_then(|d| start.add(&d));
                if let (Some(i), true) = (&i, known) {
                    st.assume(if step > 0 { Cond::lt(i, &stop) } else { Cond::lt(&stop, i) });
                }
                self.int_value(i)
            }
            Some(Seq::Enumerate { inner, start }) => {
                let i = start.add(k);
                let i = self.int_value(i);
                let e = self.round_value(st, inner, k, known);
                self.tuple_of(vec![i, e])
            }
            Some(Seq::Zip(parts)) => {
                let vals = parts.iter().map(|p| self.round_value(st, *p, k, known)).collect();
                self.tuple_of(vals)
            }
            Some(Seq::Keys(d)) => self.round_value(st, d, k, known),
            from @ (Some(Seq::Items(_)) | None) => {
                let e = match self.info(it).kind {
                    Kind::List | Kind::Tuple if known => self.read_elem(st, it, k),
                    Kind::Text => return self.sized_value(Kind::Text, Some(Poly::constant(1))),
                    _ => {
                        let shape = self.item_shape(st, it).map(Rc::new);
                        let e = self.new_value(Info { shape, ..Info::default() });
                        self.assume_lengths(st, e);
                        e
                    }
                };
                match from {
                    Some(Seq::Items(d)) if known => {
                        let key = self.elem_of(e, &Poly::default());
                        self.note_member(st, key, d, None);
                    }
                    None if known => self.note_member(st, e, it, None),
                    _ => {}
                }
                e
            }
        }
    }

    fn tuple_of(&mut self, vals: Vec<ValueId>) -> ValueId {
        let v = self.sized_value(Kind::Tuple, Some(Poly::constant(vals.len() as i128)));
        self.info_mut(v).items = Some(Rc::new(vals));
        v
    }

    // ── 共通の骨組み ────────────────────────────────────────────────────────────

    /// ループを 1 つ歩く。`step` は 1 回分の本体、`count` は（`break` しなければ）回る数、`truth` は `while` の条件。
    /// 戻り値は `loop_yield` した値。
    fn run_loop(
        &mut self,
        st: &mut State,
        names: Names,
        collect: bool,
        step: Step<'_, 'a>,
        count: Option<&Poly>,
        mut truth: Option<&mut dyn FnMut(&mut Flow<'a>, &mut State) -> Cond>,
    ) -> Vec<ValueId> {
        let entry = std::mem::take(st);
        let mut touched = self.touched(&entry, &names);
        self.depth += 1;
        let k = {
            let v = self.unknown();
            self.terms.label(v, || "the number of finished rounds".to_string());
            self.terms.poly(Term::Count(v))
        };
        // 書き換わる変数を頭の記号にして、試しに 1 回走らせる。ほかの変数も書き換わっていたら、それも足してやり直す
        let (mut head, mut first) = loop {
            let mut head = entry.clone();
            self.forget(&mut head, &touched);
            let round = self.try_round(&head, collect, &k, step);
            let more: Vec<usize> = (0..head.slots.len())
                .filter(|i| !touched.contains(i))
                .filter(|&i| round.next.iter().any(|s| s.slots[i].val != head.slots[i].val))
                .collect();
            if more.is_empty() {
                break (head, round);
            }
            touched.extend(more);
        };
        if self.fuel > 0 {
            if self.keep_elems(&entry, &mut head, &touched, &mut |f, s| f.try_round(s, collect, &k, step).next) {
                first = self.try_round(&head, collect, &k, step);
            }
            let cond = truth.as_mut().map(|t| {
                self.quiet += 1;
                let c = t(self, &mut head.clone());
                self.quiet -= 1;
                c
            });
            let measures = self.measures(&entry, &head, &touched);
            let inv = self.invariants(&entry, &head, &measures, &first, &k, cond.as_ref(), collect, step);
            for c in inv {
                if let Some((atom, total)) = &c.exact {
                    // `i == i0 + 2 * k` が分かったので、頭の値をその式で持つ（後で比べるのに、事実をたどらずに済む）
                    for m in measures.iter().filter(|m| m.head == *atom) {
                        self.seen_as(head.slots[m.slot].val, m.class.as_ref(), |f, v| f.store(v, &m.part, total));
                    }
                }
                head.assume(c.cond);
            }
        }
        // 見つけた条件を仮定して、本体を照らす
        let last = self.round(&head, collect, &k, step);
        let mut out = head;
        if let Some(t) = truth {
            self.quiet += 1;
            let c = t(self, &mut out);
            self.quiet -= 1;
            out.assume(c.negate());
        }
        self.depth -= 1;
        if let Some(n) = count {
            out.assume(Cond::eq(&k, n));
            let last = k.as_atom().map(|a| (a, n.clone())).into_iter().collect();
            for &i in &touched {
                out.slots[i].val = self.with_count(out.slots[i].val, &last);
            }
        }
        let mut outs = vec![out];
        outs.extend(last.breaks);
        *st = self.join_all(outs);
        last.yields
    }

    /// 値の整数と長さの式の、回った数を置き換えた値。
    fn with_count(&mut self, v: ValueId, last: &BTreeMap<Atom, Poly>) -> ValueId {
        let i = self.info(v);
        let int = i.int.as_ref().and_then(|p| p.subst_all(last));
        let len = i.len.as_ref().and_then(|p| p.subst_all(last));
        let code = i.code.as_ref().and_then(|p| p.subst_all(last));
        if (int.is_none() || int == i.int) && (len.is_none() || len == i.len) && (code.is_none() || code == i.code) {
            return v;
        }
        let mut info = i.clone();
        (info.int, info.len, info.code) = (int.or(info.int), len.or(info.len), code.or(info.code));
        let label = self.terms.label_of(v).map(str::to_string);
        let new = self.new_value(info);
        if let Some(l) = label {
            self.terms.label(new, || l);
        }
        new
    }

    /// 条件を照らさずに 1 回走らせる。
    fn try_round(&mut self, head: &State, collect: bool, k: &Poly, step: Step<'_, 'a>) -> Round {
        self.quiet += 1;
        let r = self.round(head, collect, k, step);
        self.quiet -= 1;
        r
    }

    fn round(&mut self, head: &State, collect: bool, k: &Poly, step: Step<'_, 'a>) -> Round {
        let depth = head.slots.len();
        self.frames.push(Frame::Loop { depth, breaks: Vec::new(), continues: Vec::new(), yields: collect.then(Vec::new) });
        let mut st = head.clone();
        step(self, &mut st, k);
        st.leave(depth);
        let Some(Frame::Loop { breaks, mut continues, yields, .. }) = self.frames.pop() else { return Round::default() };
        if !st.dead {
            continues.push(st);
        }
        Round { next: continues, breaks, yields: yields.unwrap_or_default() }
    }

    // ── 成り立ち続ける条件 ──────────────────────────────────────────────────────

    #[allow(clippy::too_many_arguments)]
    fn invariants(
        &mut self,
        entry: &State,
        head: &State,
        measures: &[Measure],
        first: &Round,
        k: &Poly,
        cond: Option<&Cond>,
        collect: bool,
        step: Step<'_, 'a>,
    ) -> Vec<Candidate> {
        let at_entry: BTreeMap<Atom, Poly> = measures
            .iter()
            .map(|m| (m.head, m.entry.clone()))
            .chain(k.as_atom().map(|a| (a, Poly::default())))
            .collect();
        let mut inv = self.candidates(measures, first, k, cond);
        // 頭の値から計算した記号（`xs[i]`・`i // 2`）は、`i` を次の回の値に置き換えても、次の回の値にならない
        let fixed = |a: Atom| at_entry.contains_key(&a) || !self.varies(a, self.depth);
        inv.retain(|c| {
            let mut atoms = BTreeSet::new();
            c.cond.collect_atoms(&mut atoms);
            atoms.into_iter().all(fixed)
        });
        inv.retain(|c| self.holds(entry, &c.cond.map_polys(&|p| p.subst_all(&at_entry))));
        for _ in 0..MAX_ROUNDS {
            if inv.is_empty() || self.fuel == 0 {
                return Vec::new();
            }
            let mut s = head.clone();
            inv.iter().for_each(|c| s.assume(c.cond.clone()));
            let r = self.try_round(&s, collect, k, step);
            let before = inv.len();
            for out in &r.next {
                let after = self.after(measures, out, k);
                inv.retain(|c| {
                    let next = c.cond.map_polys(&|p| p.subst_all(&after));
                    // 本体が触らない量だけの条件は、そのまま成り立つ
                    next == c.cond || self.holds(out, &next)
                });
            }
            if inv.len() == before {
                return inv;
            }
        }
        Vec::new()
    }

    /// 頭の記号を、1 回走った後の値に置き換える表。量を失ったものは、何とも結びつかない新しい記号にする。
    fn after(&mut self, measures: &[Measure], out: &State, k: &Poly) -> BTreeMap<Atom, Poly> {
        let mut map: BTreeMap<Atom, Poly> = BTreeMap::new();
        for m in measures {
            let p = self.seen_as(out.slots[m.slot].val, m.class.as_ref(), |f, v| f.fetch(v, &m.part)).flatten().unwrap_or_else(|| {
                let v = self.unknown();
                self.terms.poly(Term::Int(v))
            });
            map.insert(m.head, p);
        }
        map.extend(k.as_atom().zip(k.add_const(1)));
        map
    }

    /// 値 `v` を `class` のものとして見て、`read` する。ほかのクラスのものと決まっている値なら `None`。
    fn seen_as<R>(&mut self, v: ValueId, class: Option<&Rc<ClassInfo>>, read: impl FnOnce(&mut Self, ValueId) -> R) -> Option<R> {
        self.aside(|f| {
            if let Some(c) = class {
                if f.info(v).wide {
                    f.view_as(v, Some(c));
                    f.fill_args(v);
                }
                if !f.info(v).class.as_ref().is_some_and(|d| d.is_a(&c.name)) {
                    return None;
                }
            }
            Some(read(f, v))
        })
    }

    fn fetch(&mut self, v: ValueId, part: &Part) -> Option<Poly> {
        match part {
            Part::Int => self.info(v).int.clone(),
            Part::Len => self.info(v).len.clone(),
            Part::Arg(n) => self.info(v).args.get(n).cloned(),
            Part::Tag(t) => self.tag_poly(v, t),
            Part::Field(n, p) => {
                let f = self.field_of(v, n)?;
                self.fetch(f, p)
            }
        }
    }

    /// 量 `part` の式を `p` にする（ループの頭で作った値だけに使う）。
    fn store(&mut self, v: ValueId, part: &Part, p: &Poly) {
        match part {
            Part::Int => {
                let i = self.info_mut(v);
                (i.int, i.code) = (Some(p.clone()), i.code.as_ref().map(|_| p.clone()));
            }
            Part::Len => self.info_mut(v).len = Some(p.clone()),
            Part::Arg(n) => {
                self.put_arg(v, n, p.clone());
                self.derive_args(v);
            }
            // 等式の形の条件は作らない（`candidates`）
            Part::Tag(_) => {}
            Part::Field(n, inner) => {
                if let Some(f) = self.field_of(v, n) {
                    self.store(f, inner, p);
                }
            }
        }
    }

    fn measures(&mut self, entry: &State, head: &State, touched: &[usize]) -> Vec<Measure> {
        let mut out = Vec::new();
        let mut numbers = 0;
        for &slot in touched {
            let v = head.slots[slot].val;
            let mut parts = vec![(None, Part::Int), (None, Part::Len)];
            // 本体の中で絞り込んだクラスのものとして見た時の量も
            let i = self.info(v);
            let classes: Vec<Rc<ClassInfo>> = i.class.iter().chain(i.views.iter().map(|w| &w.class)).cloned().collect();
            for c in &classes {
                let of = |p: Part| (Some(Rc::clone(c)), p);
                parts.extend(c.values.iter().map(|n| of(Part::Arg(n.clone()))));
                let mut names: Vec<&String> = c.fields.keys().collect();
                names.sort();
                for (n, f) in names.into_iter().filter_map(|n| c.fields.find(n)) {
                    if !matches!(f.kind, FieldKind::Let | FieldKind::Mut) {
                        continue;
                    }
                    if matches!(f.ann.as_str(), "int" | "uint") {
                        parts.push(of(Part::Field(n.clone(), Box::new(Part::Int))));
                    } else if f.ann.starts_with("list[") {
                        parts.push(of(Part::Field(n.clone(), Box::new(Part::Len))));
                    }
                }
            }
            // 入る時にタグを確かめてある変数
            for t in self.tables.tags.keys() {
                if let Some(entry) = self.tag_poly(entry.slots[slot].val, t) {
                    let me = self.terms.poly(Term::Tag(self.root_of(v), t.clone()));
                    out.extend(me.as_atom().map(|head| Measure { slot, part: Part::Tag(t.clone()), class: None, head, entry }));
                }
            }
            for (class, part) in parts {
                if numbers >= MAX_MEASURES {
                    break;
                }
                let mut fetch = |v: ValueId| self.seen_as(v, class.as_ref(), |f, v| f.fetch(v, &part)).flatten();
                let Some(at) = fetch(v).and_then(|p| p.as_atom()) else { continue };
                if let Some(entry) = fetch(entry.slots[slot].val) {
                    out.push(Measure { slot, part, class, head: at, entry });
                    numbers += 1;
                }
            }
        }
        out
    }

    fn candidates(&mut self, measures: &[Measure], first: &Round, k: &Poly, cond: Option<&Cond>) -> Vec<Candidate> {
        let afters: Vec<BTreeMap<Atom, Poly>> = first.next.iter().map(|s| self.after(measures, s, k)).collect();
        let mut exact = Vec::new();
        let mut out = Vec::new();
        // 1 回ごとの増え方が決まらない量
        let mut loose: Vec<&Measure> = Vec::new();
        let (tags, measures): (Vec<&Measure>, Vec<&Measure>) = measures.iter().partition(|m| matches!(m.part, Part::Tag(_)));
        out.extend(tags.iter().map(|m| Cond::eq(&Poly::atom(m.head), &Poly::constant(1))));
        for m in measures.iter().copied() {
            let x = Poly::atom(m.head);
            let steps: Option<Vec<Poly>> = afters.iter().map(|a| a[&m.head].sub(&x)).collect();
            let steps = steps.unwrap_or_default();
            let same = steps.first().filter(|d| steps.iter().all(|e| e == *d) && !d.atoms().any(|a| self.varies(a, self.depth)));
            if let Some(total) = same.and_then(|d| m.entry.add(&d.mul(k)?)) {
                exact.push(Candidate { cond: Cond::eq(&x, &total), exact: Some((m.head, total)) });
                continue;
            }
            loose.push(m);
            out.push(Cond::Ge(x.clone()));
            out.push(Cond::le(&m.entry, &x));
            out.push(Cond::le(&x, &m.entry));
            // 1 回に増える・減る数の範囲（枝ごとに違うときは 1 ずつとみて試す）
            let consts: Option<Vec<i128>> = steps.iter().map(Poly::as_const).collect();
            let (lo, hi) = match consts.as_deref() {
                Some(cs) if !cs.is_empty() => (cs.iter().copied().min().unwrap_or(-1), cs.iter().copied().max().unwrap_or(1)),
                _ => (-1, 1),
            };
            let bound = |d: i128| k.mul(&Poly::constant(d)).and_then(|t| m.entry.add(&t));
            out.extend(bound(lo).map(|b| Cond::le(&b, &x)));
            out.extend(bound(hi).map(|b| Cond::le(&x, &b)));
        }
        // `while i < n` の条件を、1 回進んだ分だけ緩めたもの（`i <= n`）
        for p in cond.into_iter().flat_map(conjuncts) {
            let change = afters.iter().map(|a| p.subst_all(a)?.sub(p)?.as_const()).collect::<Option<Vec<i128>>>();
            let slack = change.and_then(|c| c.into_iter().min()).map_or(1, |d| (-d).max(0));
            out.extend(p.add_const(slack).map(Cond::Ge));
            if slack != 0 {
                out.push(Cond::Ge(p.clone()));
            }
        }
        if loose.len() <= MAX_PAIRED && measures.len() <= 2 * MAX_PAIRED {
            for (i, a) in loose.iter().enumerate() {
                let x = Poly::atom(a.head);
                for b in measures.iter().filter(|b| b.head != a.head) {
                    let y = Poly::atom(b.head);
                    out.push(Cond::le(&x, &y));
                    out.push(Cond::le(&y, &x));
                    if loose.iter().skip(i + 1).any(|c| c.head == b.head) {
                        for sign in [1, -1] {
                            if let (Some(p), Some(q)) = (x.add_scaled(&y, sign), a.entry.add_scaled(&b.entry, sign)) {
                                out.push(Cond::eq(&p, &q));
                            }
                        }
                    }
                }
            }
        }
        exact.extend(out.into_iter().filter(|c| !matches!(c, Cond::Opaque)).map(|cond| Candidate { cond, exact: None }));
        exact
    }
}

/// `and` でつながった `p >= 0` の `p`。
fn conjuncts(c: &Cond) -> Vec<&Poly> {
    match c {
        Cond::Ge(p) => vec![p],
        Cond::And(cs) => cs.iter().flat_map(conjuncts).collect(),
        _ => Vec::new(),
    }
}
