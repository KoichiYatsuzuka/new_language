// type_check/refine/eval.rs — 式を評価して、分かることを値に付ける（長さ・整数の式・真偽の条件）。
//
// 分からない式は「何も分からない値」にし、型検査が付けた型（`AstAnnotations`）から種類だけを足す。どの式も、中の呼び出しの条件を
// 照らすために部分式を全部評価する。

use std::rc::Rc;

use super::calls::Arg;
use super::effects::YIELDS;
use super::decl::Place;
use super::flow::{Flow, Frame};
use super::linear::{Cond, Poly};
use super::state::{Open, State, VarDecl};
use super::terms::{compare, Term, ValueId};
use super::flow::ProblemKind;
use super::ty::{Shape, Touch};
use super::value::{Info, Kind, Seq};
use crate::ast::{BinOp, DepExpr, DictEntry, Expr, SeqEntry, UnaryOp};
use crate::dep_syntax::shown as text;
use crate::type_check::types::InferredType;

/// リテラルの要素を 1 つずつ覚える数の上限。
const MAX_ITEMS: usize = 256;

impl<'a> Flow<'a> {
    /// 型検査がこの式に付けた型。
    pub(super) fn type_at(&self, e: &Expr) -> Option<&'a InferredType> {
        self.ann.resolved_type(e.node_id().filter(|id| *id != 0)?).map(super::value::recorded)
    }

    pub(super) fn eval(&mut self, st: &mut State, e: &Expr) -> ValueId {
        if st.dead {
            return self.unknown();
        }
        let v = self.eval_inner(st, e);
        match self.type_at(e) {
            Some(InferredType::Unresolved) | None => self.info_mut(v).untyped = true,
            Some(t) => {
                self.info_mut(v).untyped = false;
                self.typed(v, t);
            }
        }
        if self.reach.runs_python(e) {
            self.outer_call(st);
        }
        // 名前の無い値は、式の書き方で呼ぶ（エラーの文面用）
        if matches!(e, Expr::Call { .. } | Expr::Subscript { .. } | Expr::Attr { .. }) {
            self.terms.label(v, || text(e));
        }
        v
    }

    fn eval_inner(&mut self, st: &mut State, e: &Expr) -> ValueId {
        match e {
            Expr::Int(k) => self.int_value(Some(Poly::constant(i128::from(*k)))),
            Expr::Str(s) => self.sized_value(Kind::Text, Some(Poly::constant(s.chars().count() as i128))),
            Expr::Bool(b) => self.bool_value(if *b { Cond::True } else { Cond::False }),
            Expr::None => self.new_value(Info { is_none: true, ..Info::default() }),
            Expr::Ident { name, node_id, .. } => {
                self.name_as_value(st, e, name);
                let v = self.read_var(st, name);
                match self.ann.result_read(*node_id).or(e.result_inner()) {
                    // `if r.is_OK():` の中の `r` は、中の値を読む
                    Some(ok) => self.inner_of(v, if ok { "<ok>" } else { "<err>" }),
                    None => v,
                }
            }
            Expr::LocalVar(name) if name == "args" => self.read_var(st, "local::args"),
            Expr::List(items, _) => self.literal(st, items, Kind::List),
            Expr::Tuple(items) => self.literal(st, items, Kind::Tuple),
            Expr::Set(items) => {
                items.iter().for_each(|i| {
                    self.eval(st, i.expr());
                });
                self.sized_value(Kind::Bag, None)
            }
            Expr::Dict(entries, _) => {
                let mut shapes: Vec<Option<Shape>> = Vec::new();
                for d in entries {
                    match d {
                        DictEntry::Pair(k, v) => {
                            self.eval(st, k);
                            let v = self.eval(st, v);
                            shapes.push(Some(self.describe(st, v)));
                        }
                        DictEntry::Spread(e) => {
                            let v = self.eval(st, e);
                            shapes.push(self.dict_value_shape(v).map(|s| (*s).clone()));
                        }
                    }
                }
                // 同じ鍵は 1 つになるので、空のときだけ長さが分かる
                let v = self.sized_value(Kind::Bag, entries.is_empty().then(Poly::default));
                let common = shapes.into_iter().reduce(|a, b| Some(a?.join(&b?))).flatten();
                if let Some(c) = common.filter(Shape::refined) {
                    let shape = Shape::Named { name: "dict".to_string(), args: vec![Shape::Any, c], values: None, tags: Vec::new() };
                    self.info_mut(v).shape = Some(Rc::new(shape));
                }
                v
            }
            Expr::Attr { object, attr, .. } => self.attr(st, object, attr, e.anchor_span()),
            Expr::TraitAccess { object, attr, .. } => {
                let o = self.eval(st, object);
                self.field_of(o, attr).unwrap_or_else(|| self.unknown())
            }
            Expr::BinOp { op: BinOp::And, left, right, .. } => self.short_circuit(st, left, right, true),
            Expr::BinOp { op: BinOp::Or, left, right, .. } => self.short_circuit(st, left, right, false),
            Expr::BinOp { op, left, right, span, .. } => {
                let same = matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::RefEq);
                let a = if same { self.eval_class_operand(st, left) } else { self.eval(st, left) };
                let b = if same { self.eval_class_operand(st, right) } else { self.eval(st, right) };
                self.binary(st, op, a, b, Some(span))
            }
            Expr::UnaryOp { op, operand } => {
                let v = self.eval(st, operand);
                let name = match op {
                    UnaryOp::Neg => Some("__neg__"),
                    UnaryOp::BitNot => Some("__invert__"),
                    UnaryOp::Not => None,
                };
                if let Some(fs) = name.and_then(|n| self.info(v).class.as_ref()?.methods.get(n)).cloned() {
                    return self.special_call(st, &fs, v, &[], operand.anchor_span());
                }
                match op {
                    UnaryOp::Not => {
                        let c = self.info(v).cond.clone().unwrap_or(Cond::Opaque).negate();
                        self.bool_value(c)
                    }
                    UnaryOp::Neg => match self.info(v).int.as_ref().map(Poly::neg) {
                        Some(p) => self.int_value(p),
                        // `-1.5` には型検査の印が無い
                        None => self.new_value(Info { other: self.info(v).other, ..Info::default() }),
                    },
                    // ~x == -x - 1
                    UnaryOp::BitNot => match self.info(v).int.as_ref().map(|p| p.neg()?.add_const(-1)) {
                        Some(p) => self.int_value(p),
                        None => self.unknown(),
                    },
                }
            }
            Expr::Call { .. } => self.call(st, e),
            Expr::TemplateInstantiate { base, type_args } => {
                self.eval(st, base);
                let written = template_spelling(base, type_args);
                let class = self.class_named(&written);
                let fs = self.tables.fns_in(&self.module, &written).cloned().unwrap_or_default();
                self.check_value_use(&fs, class.as_ref(), e.anchor_span());
                self.unknown()
            }
            Expr::Subscript { object, index, .. } => self.subscript(st, object, index),
            Expr::Slice { begin, end, step } => {
                for e in [begin, end, step].into_iter().flatten() {
                    self.eval(st, e);
                }
                self.unknown()
            }
            Expr::Block { stmts, .. } => self.value_of(st, |f, st| f.exec_body(st, stmts)),
            Expr::IfExpr { branches, else_body, .. } => self.value_of(st, |f, st| f.exec_if(st, branches, else_body.as_deref())),
            Expr::MatchExpr { subject, arms, .. } => self.value_of(st, |f, st| f.exec_match(st, subject, arms)),
            Expr::ForExpr { targets, mut_targets, iter, body, .. } => {
                self.collect_loop(st, |f, st| f.exec_for(st, targets, *mut_targets, iter, body, true))
            }
            Expr::WhileExpr { cond, body, .. } => self.collect_loop(st, |f, st| f.exec_while(st, cond, body, true)),
            Expr::Cast { object, type_name, .. } => {
                let v = self.eval(st, object);
                self.cast(v, type_name)
            }
            Expr::IsType { expr, negated, type_name, .. } => {
                let v = self.eval(st, expr);
                let c = self.is_type(st, v, type_name);
                self.bool_value(if *negated { c.negate() } else { c })
            }
            // 同じ値を、絞り込んだ型で読む（型は注釈から付く）
            Expr::MustBe { expr, .. } => self.eval(st, expr),
            // 呼び先の値テンプレートは `call` が読む
            Expr::Dep(d) => match &**d {
                DepExpr::ValueArgs { base, .. } => self.eval(st, base),
                DepExpr::Assume { value, tag, span } => self.assume(st, value, tag, span),
            },
            Expr::Float(_) | Expr::ImaginaryLit(_) => {
                let v = self.unknown();
                self.typed(v, if matches!(e, Expr::Float(_)) { &InferredType::Float } else { &InferredType::Complex });
                v
            }
            Expr::Undefined
            | Expr::CodeBlock(_)
            | Expr::MetaInfo(_)
            | Expr::DebugVar(_)
            | Expr::LocalVar(_) => self.unknown(),
        }
    }

    pub(super) fn read_var(&mut self, st: &State, name: &str) -> ValueId {
        let Some(i) = st.find(name) else {
            let k = self.const_named(&self.module, name);
            let v = self.new_value(Info { int: k, ..Info::default() });
            self.terms.label(v, || name.to_string());
            return v;
        };
        self.read_slot(st, i)
    }

    fn read_slot(&mut self, st: &State, i: usize) -> ValueId {
        let s = &st.slots[i];
        if !s.decl.always {
            return s.val;
        }
        // いつ書き換わるか分からないので、読むたびに新しい値。宣言した長さだけは、書き換えのたびに照らしているので使える。
        // 中身だけが変わりうるなら、クラスの値テンプレート・`let` のフィールドもそのまま
        let (old, open) = (s.val, s.decl.open);
        let v = if open == Open::Rebound { self.unknown() } else { self.havoc(old, Touch::All) };
        if v != old {
            self.apply_declared(st, i, v);
        }
        v
    }

    /// `value assume tag`: 値がタグの性質を持つことにする（確かめない・D-12）。
    fn assume(&mut self, st: &mut State, value: &Expr, tag: &str, at: &crate::token::Span) -> ValueId {
        let v = self.eval(st, value);
        let module = std::rc::Rc::clone(&self.module);
        let tables = self.tables;
        let Some((name, info)) = tables.tag_in(&module, tag) else {
            let why = "only a tag declared with `tag .. by ..` can be assumed (check a length or a precondition with `if`)".to_string();
            self.report(Some(at), ProblemKind::BadTag { tag: tag.to_string(), why });
            return v;
        };
        // 述語が使えないものなら、宣言の所でエラーにしている
        let Ok(f) = tables.tag_test(info) else { return v };
        let of = self.shape_of_param(f);
        if !self.may_be(v, &of) {
            let why = format!("`{}` tests a value of another type", info.by);
            self.report(Some(at), ProblemKind::BadTag { tag: tag.to_string(), why });
            return v;
        }
        let holds = self.tag_cond(v, &name);
        st.assume(holds);
        // 値を集めるループなど、事実の届かない所へ出る値のために、形にも付ける
        let shape = match self.describe(st, v) {
            Shape::Any => Self::add_tag(of, &name),
            s => Self::add_tag(s, &name),
        };
        let out = self.new_value(Info { content: Some(self.root_of(v)), shape: Some(Rc::new(shape)), ..self.info(v).clone() });
        if let Some(l) = self.terms.label_of(v).map(str::to_string) {
            self.terms.label(out, || l);
        }
        out
    }

    /// タグの述語が受け取る値の形。
    pub(super) fn shape_of_param(&mut self, f: &super::sigs::FnInfo) -> Shape {
        let env = super::flow::Env { module: Rc::clone(&f.module), ..Default::default() };
        f.params[0].ty.as_deref().map_or(Shape::Any, |t| self.shape_of(t, &env))
    }

    /// 値に結びついた、名前の無い中身（`Result` の中の値）。
    fn inner_of(&mut self, v: ValueId, key: &str) -> ValueId {
        if let Some(f) = self.info(v).fields.get(key) {
            return *f;
        }
        let f = self.unknown();
        self.info_mut(v).fields.insert(key.to_string(), f);
        f
    }

    fn literal(&mut self, st: &mut State, items: &[SeqEntry], kind: Kind) -> ValueId {
        let mut vals = Vec::with_capacity(items.len());
        let mut len = Some(Poly::default());
        let mut whole = items.len() <= MAX_ITEMS;
        for i in items {
            let v = self.eval(st, i.expr());
            let n = if i.is_spread() {
                whole = false;
                self.info(v).len.clone()
            } else {
                Some(Poly::constant(1))
            };
            vals.push(v);
            len = len.and_then(|l| l.add(&n?));
        }
        let v = self.sized_value(kind, len);
        if whole {
            self.info_mut(v).items = Some(Rc::new(vals));
            if kind == Kind::List {
                self.keep_elem_shape(st, v, &[v]);
            }
        }
        v
    }

    fn attr(&mut self, st: &mut State, object: &Expr, attr: &str, at: Option<&crate::token::Span>) -> ValueId {
        if let Some(i) = self.module_slot(st, object, attr) {
            return self.read_slot(st, i);
        }
        // `m.K`（モジュールの定数）・`C.K`（クラスの定数）
        if let Some(path) = dotted(object) {
            self.check_tag_value(&format!("{path}.{attr}"), at);
            let var = st.find(path.split('.').next().unwrap_or_default());
            let module = self.reg.scopes.module_member(&path, attr);
            let class = var.is_none().then(|| self.class_named(&path)).flatten();
            let methods = class.as_ref().and_then(|c| c.methods.get(attr)).cloned().unwrap_or_default();
            let class = class.map(|c| format!("{}.{attr}", c.name));
            if let Some(q) = module.or(class) {
                let fns = self.tables.fns.get(&q).cloned().unwrap_or(methods);
                let c = self.tables.classes.get(&q).cloned();
                self.check_value_use(&fns, c.as_ref(), at);
                let k = self.tables.consts.get(&q).copied();
                let shape = self.global_shape(&q).map(Rc::new);
                return self.new_value(Info { int: k.map(Poly::constant), shape, ..Info::default() });
            }
        }
        let o = self.eval(st, object);
        if let Some(fs) = self.info(o).class.as_ref().and_then(|c| c.methods.get(attr)).cloned() {
            self.check_value_use(&fs, None, at);
        }
        if let Some(fs) = self.class_value(object).and_then(|c| c.methods.get(attr).cloned()) {
            self.check_value_use(&fs, None, at);
        }
        self.check_any_class(object, attr, at);
        self.check_untyped(o, attr, at);
        self.field_of(o, attr).unwrap_or_else(|| self.unknown())
    }

    /// 関数・クラスの名前を、値として読んでいる。
    fn name_as_value(&mut self, st: &State, e: &Expr, name: &str) {
        if let Some(i) = st.find(name) {
            if let Some(f) = st.slots[i].decl.func.clone() {
                self.check_value_use(&[f], None, e.anchor_span());
            }
            return;
        }
        let fns = self.tables.fns.get(&*self.reg.resolve(name)).cloned().unwrap_or_default();
        self.check_tag_value(name, e.anchor_span());
        let class = if name == "Self" { self.self_class.clone() } else { self.class_named(name) };
        self.check_value_use(&fns, class.as_ref(), e.anchor_span());
    }

    /// タグの名前を、値として読んでいる（`Sorted(xs)`・`isinstance(xs, Sorted)`）。
    fn check_tag_value(&mut self, name: &str, at: Option<&crate::token::Span>) {
        if let Some((_, t)) = self.tables.tag_in(&self.module, name) {
            let why = format!("a tag is not a value; test it with `if {}(x):`", t.by);
            self.report(at, ProblemKind::BadTag { tag: name.to_string(), why });
        }
    }

    /// クラスの名前を比べるだけの所（`isinstance(x, C)`・`type(x) == C`）の式。値として渡してはいない。
    pub(super) fn eval_class_operand(&mut self, st: &mut State, e: &Expr) -> ValueId {
        match e {
            Expr::Ident { name, .. } if st.find(name).is_none() && self.class_named(name).is_some() => self.unknown(),
            Expr::Attr { object, attr, .. } if dotted(object).and_then(|p| self.reg.scopes.module_member(&p, attr)).is_some_and(|q| self.tables.classes.contains_key(&q)) => {
                self.unknown()
            }
            Expr::Tuple(items) => {
                items.iter().for_each(|i| {
                    self.eval_class_operand(st, i.expr());
                });
                self.unknown()
            }
            e => self.eval(st, e),
        }
    }

    /// `a and b` / `a or b`。`b` を見るのは、`a` が真（`or` なら偽）のときだけ。
    fn short_circuit(&mut self, st: &mut State, left: &Expr, right: &Expr, and: bool) -> ValueId {
        let l = self.eval(st, left);
        let a = self.info(l).cond.clone().unwrap_or(Cond::Opaque);
        let mut go = st.clone();
        go.assume(if and { a.clone() } else { a.negate() });
        let r = self.eval(&mut go, right);
        let b = self.info(r).cond.clone().unwrap_or(Cond::Opaque);
        // 右側が変数を書き換えていなければ、状態は左側を見た後のまま
        if !go.dead && go.slots.iter().zip(&st.slots).any(|(x, y)| x.val != y.val) {
            let mut skip = std::mem::take(st);
            skip.assume(if and { a.negate() } else { a.clone() });
            *st = self.join(go, skip);
        }
        self.bool_value(if and { Cond::And(vec![a, b]) } else { Cond::Or(vec![a, b]) })
    }

    pub(super) fn binary(&mut self, st: &mut State, op: &BinOp, a: ValueId, b: ValueId, at: Option<&crate::token::Span>) -> ValueId {
        if let Some(v) = self.operator_method(st, op, a, b, at) {
            return v;
        }
        let (x, y) = (self.info(a).clone(), self.info(b).clone());
        match op {
            BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq | BinOp::Eq | BinOp::NotEq => {
                if let (Some(p), Some(q)) = (&x.int, &y.int) {
                    return self.bool_value(compare(op, p, q));
                }
                let v = self.opaque_bool();
                if !matches!(op, BinOp::Eq | BinOp::NotEq) {
                    return v;
                }
                let same = self.info(v).cond.clone().unwrap_or(Cond::Opaque);
                let eq = match (&x.cond, &y.cond) {
                    (Some(p), Some(q)) => Cond::Or(vec![
                        Cond::And(vec![p.clone(), q.clone()]),
                        Cond::And(vec![p.negate(), q.negate()]),
                    ]),
                    // 等しい容器は、長さも等しい
                    _ => match (&x.len, &y.len) {
                        (Some(m), Some(n)) if x.kind == y.kind => Cond::And(vec![same, Cond::eq(m, n)]),
                        _ => same,
                    },
                };
                self.bool_value(if *op == BinOp::Eq { eq } else { eq.negate() })
            }
            BinOp::In | BinOp::NotIn => {
                let c = self.contains(&x, &y);
                self.bool_value(if *op == BinOp::In { c } else { c.negate() })
            }
            BinOp::And | BinOp::Or | BinOp::RefEq => self.opaque_bool(),
            BinOp::Add if x.len.is_some() && x.kind == y.kind && x.kind != Kind::Bag => {
                let len = x.len.as_ref().zip(y.len.as_ref()).and_then(|(m, n)| m.add(n));
                let v = self.sized_value(x.kind, len);
                self.info_mut(v).items = match (x.items, y.items) {
                    (Some(p), Some(q)) if p.len() + q.len() <= MAX_ITEMS => Some(Rc::new([&p[..], &q[..]].concat())),
                    _ => None,
                };
                self.keep_elem_shape(st, v, &[a, b]);
                v
            }
            BinOp::Mul if x.kind != Kind::Unknown || y.kind != Kind::Unknown => {
                let (seq, n) = if x.kind != Kind::Unknown { (a, y.int) } else { (b, x.int) };
                let times = n.map(|n| self.at_least_zero(st, n));
                let len = self.info(seq).len.clone().zip(times).and_then(|(l, n)| l.mul(&n));
                let v = self.sized_value(self.info(seq).kind, len);
                self.keep_elem_shape(st, v, &[seq]);
                v
            }
            _ => match (&x.int, &y.int) {
                (Some(p), Some(q)) if *op != BinOp::Div => {
                    let r = self.terms.arith(op, p, q);
                    // 負の指数の `**` は整数にならない
                    if r.is_none() && *op == BinOp::Pow { self.unknown() } else { self.int_value(r) }
                }
                _ => self.unknown(),
            },
        }
    }

    /// `x in y`。
    fn contains(&mut self, x: &Info, y: &Info) -> Cond {
        if let (Some(i), Some(Seq::Range { start, stop, step })) = (&x.int, &y.seq) {
            let (lo, hi) = if *step > 0 {
                (Cond::le(start, i), Cond::lt(i, stop))
            } else {
                (Cond::le(i, start), Cond::lt(stop, i))
            };
            let mut all = vec![lo, hi];
            if step.abs() != 1 {
                let v = self.opaque_bool();
                all.push(self.info(v).cond.clone().unwrap_or(Cond::Opaque));
            }
            return Cond::And(all);
        }
        if let (Some(i), Some(items)) = (&x.int, &y.items) {
            let each: Option<Vec<Cond>> = items.iter().map(|e| self.info(*e).int.as_ref().map(|p| Cond::eq(i, p))).collect();
            if let Some(each) = each.filter(|e| (1..=8).contains(&e.len())) {
                return Cond::Or(each);
            }
        }
        let v = self.opaque_bool();
        let hit = self.info(v).cond.clone().unwrap_or(Cond::Opaque);
        // 空の容器には何も入っていない（空の文字列は、どの文字列にも入っている）
        match &y.len {
            Some(n) if y.kind != Kind::Text => Cond::And(vec![hit, Cond::lt(&Poly::default(), n)]),
            _ => hit,
        }
    }

    /// `max(n, 0)`。`n >= 0`（か `n <= 0`）と示せるなら、簡単にする。
    pub(super) fn at_least_zero(&mut self, st: &State, n: Poly) -> Poly {
        let zero = Poly::default();
        if self.holds(st, &Cond::Ge(n.clone())) {
            n
        } else if self.holds(st, &Cond::le(&n, &zero)) {
            zero
        } else {
            self.terms.max(n, zero)
        }
    }

    /// 要素の型の形が `from` の全部で同じなら、`v` の要素の形にする。
    pub(super) fn keep_elem_shape(&mut self, st: &State, v: ValueId, from: &[ValueId]) {
        let mut shapes = from.iter().map(|f| self.common_elem(st, *f));
        let Some(Some(first)) = shapes.next() else { return };
        let first = shapes.try_fold(first, |a, b| Some(a.join(&b?)));
        if let Some(first) = first.filter(Shape::refined) {
            self.info_mut(v).shape =
                Some(Rc::new(Shape::Named { name: "list".to_string(), args: vec![first], values: None, tags: Vec::new() }));
        }
    }

    /// 要素に共通の形。
    fn common_elem(&self, st: &State, v: ValueId) -> Option<Shape> {
        if let Some(s) = self.elem_shape(v) {
            return Some((*s).clone());
        }
        let items = self.info(v).items.clone()?;
        let mut shapes = items.iter().map(|e| self.describe(st, *e));
        let first = shapes.next()?;
        Some(shapes.fold(first, |a, b| a.join(&b)))
    }

    fn subscript(&mut self, st: &mut State, object: &Expr, index: &Expr) -> ValueId {
        let o = self.eval(st, object);
        if let Some(fs) = self.info(o).class.as_ref().and_then(|c| c.methods.get("__getitem__")).cloned() {
            let i = self.eval(st, index);
            return self.call_known(st, &fs, Some(o), Some(object), &[], &[Arg::plain(index, i)], object.anchor_span());
        }
        self.check_untyped(o, "__getitem__", object.anchor_span());
        if let Expr::Slice { begin, end, step } = index {
            return self.slice(st, o, begin.as_deref(), end.as_deref(), step.as_deref());
        }
        let i = self.eval(st, index);
        let (kind, len) = (self.info(o).kind, self.info(o).len.clone());
        if kind == Kind::Bag {
            let shape = self.dict_value_shape(o);
            return self.new_value(Info { shape, ..Info::default() });
        }
        let Some(p) = self.info(i).int.clone() else { return self.unknown() };
        match (kind, len) {
            (Kind::List | Kind::Tuple | Kind::Text, Some(n)) => {
                // 範囲の外なら実行時に例外になるので、ここを過ぎれば範囲の中
                if let Some(low) = n.neg() {
                    st.assume(Cond::le(&low, &p));
                }
                st.assume(Cond::lt(&p, &n));
                if kind == Kind::Text {
                    let bytes = matches!(self.type_at(object), Some(InferredType::Bytes));
                    return if bytes { self.unknown() } else { self.sized_value(Kind::Text, Some(Poly::constant(1))) };
                }
                let p = self.index_from_front(o, p);
                self.elem_of(o, &p)
            }
            _ => self.unknown(),
        }
    }

    /// `o[begin:end:step]`。
    fn slice(&mut self, st: &mut State, o: ValueId, begin: Option<&Expr>, end: Option<&Expr>, step: Option<&Expr>) -> ValueId {
        let mut bound = |f: &mut Self, e: Option<&Expr>| -> Option<Option<Poly>> {
            match e {
                None => Some(None),
                Some(e) => {
                    let v = f.eval(st, e);
                    // `last` / `begin` のような添字の値は数えない
                    f.info(v).int.clone().map(Some)
                }
            }
        };
        let (b, e, s) = (bound(self, begin), bound(self, end), bound(self, step));
        let kind = self.info(o).kind;
        let Some(n) = self.info(o).len.clone().filter(|_| kind != Kind::Bag && kind != Kind::Unknown) else { return self.unknown() };
        let len = match (b, e, s) {
            (Some(b), Some(e), Some(s)) => self.slice_len(st, &n, b, e, s),
            _ => None,
        };
        let v = self.sized_value(kind, len.clone());
        if len.is_none() {
            // 長さは元を超えない
            if let Some(l) = self.info(v).len.clone() {
                st.assume(Cond::le(&l, &n));
            }
        }
        self.keep_elem_shape(st, v, &[o]);
        v
    }

    fn slice_len(&mut self, st: &State, n: &Poly, b: Option<Poly>, e: Option<Poly>, s: Option<Poly>) -> Option<Poly> {
        let step = s.map_or(Some(1), |s| s.as_const())?;
        if step == -1 && b.is_none() && e.is_none() {
            return Some(n.clone());
        }
        if step < 1 {
            return None;
        }
        let zero = Poly::default();
        let b = b.map_or_else(|| Some(zero.clone()), |b| self.clamp(st, b, n))?;
        let e = e.map_or_else(|| Some(n.clone()), |e| self.clamp(st, e, n))?;
        let d = e.sub(&b)?;
        let d = self.at_least_zero(st, d);
        // 切り上げの割り算
        self.terms.floor_div(d.add_const(step - 1)?, Poly::constant(step))
    }

    /// スライスの端: 負なら後ろから数え、`0..=n` に収める。どちらか示せなければ `None`。
    fn clamp(&mut self, st: &State, p: Poly, n: &Poly) -> Option<Poly> {
        let zero = Poly::default();
        if self.holds(st, &Cond::Ge(p.clone())) {
            return Some(if self.holds(st, &Cond::le(&p, n)) { p } else { self.terms.min(p, n.clone()) });
        }
        if self.holds(st, &Cond::lt(&p, &zero)) {
            let q = p.add(n)?;
            return Some(self.at_least_zero(st, q));
        }
        None
    }

    // ── 値を返すブロック ────────────────────────────────────────────────────────

    /// `block_return` で値を返す本体を走らせる。
    pub(super) fn value_of(&mut self, st: &mut State, run: impl FnOnce(&mut Self, &mut State)) -> ValueId {
        let depth = st.slots.len();
        self.frames.push(Frame::Value { depth, outs: Vec::new() });
        run(self, st);
        let mut outs = match self.frames.pop() {
            Some(Frame::Value { outs, .. }) => outs,
            _ => Vec::new(),
        };
        st.leave(depth);
        if !st.dead {
            let none = self.new_value(Info { is_none: true, ..Info::default() });
            outs.push((std::mem::take(st), none));
        }
        self.join_values(st, outs)
    }

    /// 値を持って出てきた枝をまとめる。
    fn join_values(&mut self, st: &mut State, outs: Vec<(State, ValueId)>) -> ValueId {
        let states: Vec<State> = outs
            .into_iter()
            .map(|(mut s, v)| {
                s.declare(VarDecl::new("<value>", false), v);
                s
            })
            .collect();
        *st = self.join_all(states);
        match st.slots.pop() {
            Some(s) if !st.dead => s.val,
            _ => self.unknown(),
        }
    }

    /// 値を集めるループの式（内包表記も）。結果は、集めた数だけの長さの `list`。
    fn collect_loop(&mut self, st: &mut State, run: impl FnOnce(&mut Self, &mut State) -> Vec<ValueId>) -> ValueId {
        let depth = st.slots.len();
        let zero = self.int_value(Some(Poly::default()));
        st.declare(VarDecl::new(YIELDS, true), zero);
        self.frames.push(Frame::Value { depth, outs: Vec::new() });
        let yields = run(self, st);
        let mut outs = match self.frames.pop() {
            Some(Frame::Value { outs, .. }) => outs,
            _ => Vec::new(),
        };
        if !st.dead {
            let count = st.find(YIELDS).and_then(|i| self.info(st.slots[i].val).int.clone());
            let v = self.sized_value(Kind::List, count);
            // 要素のどれにも言えて、ループの外でも意味を持つ形なら残す
            let shapes = yields.iter().map(|y| self.info(*y).shape.as_deref().cloned().unwrap_or(Shape::Any));
            if let Some(elem) = shapes.reduce(|a, b| a.join(&b)).filter(|s| s.refined() && !self.shape_varies(s)) {
                self.info_mut(v).shape =
                    Some(Rc::new(Shape::Named { name: "list".to_string(), args: vec![elem], values: None, tags: Vec::new() }));
            }
            st.leave(depth);
            outs.push((std::mem::take(st), v));
        }
        self.join_values(st, outs)
    }

    /// 形の中の値テンプレートが、今より深いループの中で作られた値を使っているか。
    fn shape_varies(&self, s: &Shape) -> bool {
        match s {
            Shape::Any => false,
            Shape::Union(ts) => ts.iter().any(|t| self.shape_varies(t)),
            Shape::Named { args, values, .. } => {
                args.iter().any(|t| self.shape_varies(t))
                    || values.iter().flatten().flatten().any(|p| p.atoms().any(|a| self.varies(a, self.depth + 1)))
            }
        }
    }

    pub(super) fn count_yield(&mut self, st: &mut State, v: ValueId) {
        // 枝の中の事実（`if is_sorted(x): loop_yield x`）は、ここでしか使えない
        let shape = Some(self.describe(st, v)).filter(|s| *s != Shape::Any).map(Rc::new);
        let v = self.new_value(Info { shape, content: Some(self.root_of(v)), ..self.info(v).clone() });
        if let Some(Frame::Loop { yields: Some(ys), .. }) =
            self.frames.iter_mut().rev().find(|f| matches!(f, Frame::Loop { yields: Some(_), .. }))
        {
            ys.push(v);
        }
        if let Some(i) = st.find(YIELDS) {
            let n = self.info(st.slots[i].val).int.as_ref().and_then(|p| p.add_const(1));
            st.slots[i].val = self.int_value(n);
        }
    }

    // ── 型 ────────────────────────────────────────────────────────────────────

    /// `v is T`。
    pub(super) fn is_type(&mut self, st: &State, v: ValueId, t: &str) -> Cond {
        // ⚠ 「`None` ではない」とは言わない。値が持つもの（長さ・クラス）は、別の枝で絞り込んだ型から付いたものかもしれない
        if t == "None" && self.info(v).is_none {
            return Cond::True;
        }
        let c = self.flag(Term::Is(v, t.to_string()));
        let ty = self.tables.ty(&self.module, t);
        // 要素の型の無い `list` / `dict` は、使う所の型検査の印に残らない
        if let Some(bare) = InferredType::from_ann(t).filter(|t| super::value::kind_of(t) != Kind::Unknown) {
            self.typed(v, &bare);
        }
        if let Some(tag) = ty.first_tag() {
            let by = self.tables.tags.get(&tag.name).map_or("..", |t| &t.by);
            let why = format!("a type test cannot check a tag; test it with `if {by}(x):`");
            self.report(None, ProblemKind::BadTag { tag: tag.written.clone(), why });
            return c;
        }
        if !ty.has_values() {
            return c;
        }
        // `x is C<|3|>` は、`C` で、値テンプレートも一致すること
        let env = self.local_env(st, true);
        self.check_ann(&ty, None, &Place { env: &env, params: &[], in_type: false }, false);
        match self.shape_of(&ty, &env) {
            Shape::Named { name, values: Some(vs), .. } => {
                let mut all = vec![c];
                if name == "list" {
                    self.need_len(v);
                } else {
                    self.instance_of(v, &name);
                }
                let names = self.class_named(&name).map(|c| c.values.clone()).unwrap_or_default();
                for (i, p) in vs.iter().enumerate() {
                    let have = if name == "list" { self.info(v).len.as_ref() } else { names.get(i).and_then(|n| self.info(v).args.get(n)) };
                    all.push(match (have, p) {
                        (Some(h), Some(p)) => Cond::eq(h, p),
                        _ => Cond::Opaque,
                    });
                }
                Cond::And(all)
            }
            _ => c,
        }
    }

    /// `v => T`。
    fn cast(&mut self, v: ValueId, t: &str) -> ValueId {
        let i = self.info(v);
        let (int, len, kind) = (i.int.clone(), i.len.clone(), i.kind);
        match t {
            "int" if int.is_some() => self.int_value(int),
            _ if kind == Kind::List && t.starts_with("list[") => self.sized_value(Kind::List, len),
            _ => self.unknown(),
        }
    }
}

/// `Box[int]` の綴り（型検査が具体化したクラスの名前）。
pub(super) fn template_spelling(base: &Expr, type_args: &[String]) -> String {
    format!("{}[{}]", dotted(base).unwrap_or_default(), type_args.join(", "))
}

/// `a.b.c`（名前だけの道）の書き方。
pub(super) fn dotted(e: &Expr) -> Option<String> {
    match e {
        Expr::Ident { name, .. } => Some(name.clone()),
        Expr::Attr { object, attr, .. } => Some(format!("{}.{attr}", dotted(object)?)),
        _ => None,
    }
}
