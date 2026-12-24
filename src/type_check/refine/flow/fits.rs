// type_check/refine/flow/fits.rs — 値が型と条件に合うかを照らす。

use std::collections::HashMap;
use std::rc::Rc;

use super::{Env, Flow, ProblemKind};
use super::super::asked::is_asked;
use super::super::coded::Equality;
use super::super::linear::{Cond, Poly};
use super::super::lower::needs_types;
use super::super::sigs::{ClassInfo, FnInfo, ValueTy};
use super::super::state::{Slot, State};
use super::super::terms::{Terms, ValueId};
use super::super::ty::{Shape, Ty};
use super::super::value::Kind;
use crate::ast::{BinOp, Expr, SeqEntry, UnaryOp};
use crate::token::Span;
use crate::type_check::types::InferredType;

impl<'a> Flow<'a> {
    /// 宣言の式の、整数の値。整数でないか、計算できなければ `None`。
    pub(in crate::type_check::refine) fn decl_poly(&mut self, e: &Expr, env: &Env) -> Option<Poly> {
        match e {
            Expr::Int(k) => Some(Poly::constant(i128::from(*k))),
            e if needs_types(e) => {
                let v = self.decl_value(e, env)?;
                self.info(v).int.clone()
            }
            Expr::UnaryOp { op: UnaryOp::Neg, operand } => self.decl_poly(operand, env)?.neg(),
            Expr::BinOp { op, left, right, .. } => {
                let a = self.decl_poly(left, env)?;
                let b = self.decl_poly(right, env)?;
                self.terms.arith(op, &a, &b)
            }
            Expr::Call { func, args, .. } => {
                let Expr::Ident { name, .. } = func.as_ref() else { return None };
                match (name.as_str(), args.as_slice()) {
                    ("len", [x]) => {
                        let v = self.decl_value(x.expr(), env)?;
                        // 自分の `__len__`
                        if self.info(v).class.is_some() {
                            return None;
                        }
                        self.need_len(v);
                        self.info(v).len.clone()
                    }
                    ("min" | "max", [a, b]) => {
                        let a = self.decl_poly(a.expr(), env)?;
                        let b = self.decl_poly(b.expr(), env)?;
                        Some(if name == "min" { self.terms.min(a, b) } else { self.terms.max(a, b) })
                    }
                    _ => None,
                }
            }
            e => {
                let v = self.decl_value(e, env)?;
                self.info(v).int.clone()
            }
        }
    }

    /// 宣言の式の値。計算できなければ `None`。
    pub(in crate::type_check::refine) fn decl_value(&mut self, e: &Expr, env: &Env) -> Option<ValueId> {
        if let Some(v) = self.constant(e) {
            return Some(v);
        }
        match e {
            e if needs_types(e) => self.decl_settled(e, env),
            Expr::Ident { name, .. } => {
                let known = env.values.get(name).or_else(|| env.names.get(name.as_str())).copied();
                known.or_else(|| self.named_value(&env.module, name))
            }
            Expr::Attr { object, attr, .. } => {
                // `m.K`・`C.K`・`Color.Red`
                if let Some(path) = super::super::eval::dotted(object) {
                    let root = path.split('.').next().unwrap_or_default();
                    if !env.names.contains_key(root) && !env.values.contains_key(root) {
                        if let Some(v) = self.named_value(&env.module, &format!("{path}.{attr}")) {
                            return Some(v);
                        }
                    }
                }
                let v = self.decl_value(object, env)?;
                self.field_of(v, attr)
            }
            Expr::TemplateInstantiate { base, type_args } => {
                let c = self.class_in(&super::super::eval::template_spelling(base, type_args), &env.module)?;
                Some(self.class_code(&c))
            }
            Expr::Subscript { object, index, .. } => {
                let v = self.decl_value(object, env)?;
                self.need_len(v);
                let i = self.decl_poly(index, env).filter(|p| p.as_const().is_some())?;
                let i = self.index_from_front(v, i);
                let len = self.info(v).len.as_ref().and_then(Poly::as_const);
                let inside = i.as_const().is_some_and(|k| k >= 0 && len.is_none_or(|n| k < n));
                let kind = self.info(v).kind;
                (inside && matches!(kind, Kind::List | Kind::Tuple)).then(|| self.elem_of(v, &i))
            }
            Expr::Tuple(xs) => self.decl_items(xs, Kind::Tuple, env),
            Expr::List(xs, _) => self.decl_items(xs, Kind::List, env),
            Expr::UnaryOp { op: UnaryOp::Neg, operand } => {
                let v = self.decl_value(operand, env)?;
                self.negated(v)
            }
            Expr::UnaryOp { op: UnaryOp::Not, .. } => self.decl_bool(e, env),
            Expr::BinOp { op, left, right, .. } => {
                if is_condition(op) {
                    return self.decl_bool(e, env);
                }
                let a = self.decl_value(left, env)?;
                let b = self.decl_value(right, env)?;
                self.decl_binary(op, a, b)
            }
            Expr::Call { .. } => {
                let p = self.decl_poly(e, env)?;
                Some(self.int_value(Some(p)))
            }
            _ => None,
        }
    }

    fn decl_items(&mut self, xs: &[SeqEntry], kind: Kind, env: &Env) -> Option<ValueId> {
        let vals = xs.iter().map(|x| if x.is_spread() { None } else { self.decl_value(x.expr(), env) }).collect::<Option<Vec<_>>>()?;
        let v = self.sized_value(kind, Some(Poly::constant(vals.len() as i128)));
        self.info_mut(v).items = Some(Rc::new(vals));
        self.info_mut(v).ty = self.type_of_value(v);
        Some(v)
    }

    fn decl_bool(&mut self, e: &Expr, env: &Env) -> Option<ValueId> {
        let c = self.decl_cond(e, env);
        (!c.has_opaque()).then(|| self.bool_value(c))
    }

    /// 宣言の式の演算 `a op b`。メソッドを呼ぶもの・型の合わないもの・例外になるものは `None`。
    fn decl_binary(&mut self, op: &BinOp, a: ValueId, b: ValueId) -> Option<ValueId> {
        if let (Some(p), Some(q), false) = (&self.info(a).int, &self.info(b).int, *op == BinOp::Div) {
            let r = self.terms.arith(op, &p.clone(), &q.clone())?;
            return Some(self.int_value(Some(r)));
        }
        let t = operated(op, &*self.type_of_value(a)?, &*self.type_of_value(b)?)?;
        let zero = |f: &Self, v: ValueId| {
            let i = f.info(v);
            i.int.as_ref().or(i.code.as_ref()).is_some_and(|p| p.as_const() == Some(0) || Terms::float_of(p) == Some(0.0))
        };
        if matches!(op, BinOp::Div | BinOp::FloorDiv | BinOp::Mod) && zero(self, b) {
            return None;
        }
        self.quiet += 1;
        let v = self.binary(&mut State::default(), op, a, b, None);
        self.quiet -= 1;
        if self.info(v).ty.is_none() {
            self.info_mut(v).ty = Some(Rc::new(t));
        }
        Some(v)
    }

    pub(in crate::type_check::refine) fn decl_cond(&mut self, e: &Expr, env: &Env) -> Cond {
        match e {
            e if is_asked(e) => self.decl_asked(e, env),
            Expr::Bool(true) => Cond::True,
            Expr::Bool(false) => Cond::False,
            Expr::UnaryOp { op: UnaryOp::Not, operand } => self.decl_cond(operand, env).negate(),
            Expr::BinOp { op: BinOp::And, left, right, .. } => {
                Cond::And(vec![self.decl_cond(left, env), self.decl_cond(right, env)])
            }
            Expr::BinOp { op: BinOp::Or, left, right, .. } => {
                Cond::Or(vec![self.decl_cond(left, env), self.decl_cond(right, env)])
            }
            e => match self.decl_leaf(e, env) {
                Cond::Opaque => self.decl_asked(e, env),
                c => c,
            },
        }
    }

    fn decl_asked(&mut self, e: &Expr, env: &Env) -> Cond {
        let v = self.decl_run(e, env);
        self.info(v).cond.clone().unwrap_or(Cond::Opaque)
    }

    fn decl_leaf(&mut self, e: &Expr, env: &Env) -> Cond {
        match e {
            Expr::BinOp { op, left, right, .. } if is_condition(op) => {
                if let (Some(a), Some(b)) = (self.decl_poly(left, env), self.decl_poly(right, env)) {
                    return super::super::terms::compare(op, &a, &b);
                }
                let (Some(a), Some(b)) = (self.decl_value(left, env), self.decl_value(right, env)) else { return Cond::Opaque };
                self.compared(op, a, b, None, None).unwrap_or(Cond::Opaque)
            }
            Expr::BinOp { .. } => Cond::Opaque,
            e => match self.decl_value(e, env) {
                Some(v) => self.info(v).cond.clone().unwrap_or(Cond::Opaque),
                None => Cond::Opaque,
            },
        }
    }

    /// 型注釈の形を計算する。
    pub(in crate::type_check::refine) fn shape_of(&mut self, t: &Ty, env: &Env) -> Shape {
        match t {
            Ty::Plain(_) => Shape::Any,
            Ty::Union(ts) => Shape::Union(ts.iter().map(|t| self.shape_of(t, env)).collect()),
            Ty::Tagged(t, tags) => self.shape_of(t, env).with_tags(tags),
            Ty::Intersection(ts) => ts.first().map_or(Shape::Any, |t| self.shape_of(t, env)),
            Ty::Named { name, args, values } => {
                let mut value = |e: &Expr| match name == "list" {
                    true => self.decl_poly(e, env),
                    false => self.decl_value(e, env).map(|v| self.code_of(v)),
                };
                let values: Option<Vec<Option<Poly>>> = values.as_ref().map(|vs| vs.iter().map(&mut value).collect());
                // テンプレートの型引数（`Mat[float]`）は、クラスの名前のうち
                let class = if name == "list" { None } else { self.info_in(&t.head(), &env.module) };
                let (name, args) = match class {
                    Some(c) => (c.name.to_string(), Vec::new()),
                    None => (name.clone(), args.iter().map(|t| self.shape_of(t, env)).collect()),
                };
                Shape::Named { name, args, values, tags: Vec::new() }
            }
        }
    }

    pub(in crate::type_check::refine) fn class_in(&self, name: &str, module: &str) -> Option<Rc<ClassInfo>> {
        self.tables.class_in(module, name).cloned().or_else(|| self.class_named(name))
    }

    /// [`Self::class_in`] の、trait・protocol も引くもの。
    pub(in crate::type_check::refine) fn info_in(&self, name: &str, module: &str) -> Option<Rc<ClassInfo>> {
        self.tables.class_in(module, name).cloned().or_else(|| self.tables.iface_in(module, name)).or_else(|| self.info_named(name))
    }

    /// クラスの宣言の中の型（フィールドの型）を、インスタンス `v` の値テンプレートで計算する。
    pub(in crate::type_check::refine) fn shape_in_instance(&mut self, t: &Ty, v: ValueId) -> Shape {
        let info = self.info(v);
        let module = info.class.as_ref().map(|c| Rc::clone(&c.module)).unwrap_or_default();
        if !t.has_values() {
            return self.shape_of(t, &Env { module, ..Env::default() });
        }
        let env = Env { names: HashMap::from([(Rc::from("self"), v)]), values: self.template_values(v), module };
        self.shape_of(t, &env)
    }

    /// インスタンス `v` の値テンプレートの値。
    pub(in crate::type_check::refine) fn template_values(&mut self, v: ValueId) -> HashMap<String, ValueId> {
        let names: Vec<String> = self.info(v).args.keys().cloned().collect();
        names.into_iter().filter_map(|n| self.field_of(v, &n).map(|f| (n, f))).collect()
    }

    /// メソッド `f` の宣言から見える、レシーバ `v` の値テンプレートの値。trait の宣言からは、実装するクラスのものは見えない。
    pub(in crate::type_check::refine) fn seen_templates(&mut self, f: &FnInfo, v: ValueId) -> HashMap<String, ValueId> {
        let of = f.class.as_deref().filter(|_| f.open).and_then(|c| self.tables.ifaces.get(c));
        let mut out = self.template_values(v);
        out.retain(|n, _| of.is_none_or(|t| t.values.contains(n)));
        out
    }

    /// 今の状態で見える名前の表（関数の中に書いた `<| |>` 用）。型注釈（`let ys: list[int]<|n|>`）は後の文でも成り立たなければ
    /// ならないので、書き換えられない変数だけ。`now`: 今の値だけを使うもの（`Mat<|r, c|>(..)`）なら `mut` の変数も使える。
    pub(in crate::type_check::refine) fn local_env(&self, st: &State, now: bool) -> Env {
        let visible = |s: &&Slot| !s.decl.module && (!s.decl.mutable || (now && !s.decl.always));
        Env {
            names: st.slots.iter().filter(visible).map(|s| (Rc::clone(&s.decl.name), s.val)).collect(),
            values: self.values.clone(),
            module: Rc::clone(&self.module),
        }
    }

    /// 値 `v` が形 `want` に合うことを照らす。`what` は「何の」か（`argument `b` of `dot``）。
    pub(in crate::type_check::refine) fn check_fits(&mut self, st: &State, v: ValueId, want: &Shape, at: Option<&Span>, what: &str) {
        if self.quiet > 0 || !want.refined() {
            return;
        }
        match want {
            Shape::Any => {}
            Shape::Union(ts) => {
                // 値がなりうるもの全部と照らす（`Option[list[int]<|N|>]` にリストを渡す）。どれでもないもの（`None` など）は、
                // 型検査が見ている
                for t in ts.iter().filter(|t| t.refined()) {
                    if self.may_be(v, t) {
                        self.check_fits(st, v, t, at, what);
                    }
                }
            }
            Shape::Named { name, args, values, tags } => {
                if let Some(vs) = values {
                    if name == "list" {
                        self.container_as(v, Some("list"), None);
                        self.need_len(v);
                        let have = self.info(v).len.clone();
                        self.check_value(st, have.as_ref(), vs.first().and_then(|p| p.as_ref()), None, at, what, "length");
                    } else {
                        self.instance_of(v, name);
                        let own = self.info(v).class.clone();
                        for (n, p, t) in self.templates_of(name, own.as_deref()).into_iter().zip(vs).map(|((n, t), p)| (n, p, t)) {
                            let have = self.info(v).args.get(&n).cloned();
                            self.check_value(st, have.as_ref(), p.as_ref(), t.as_deref(), at, what, &format!("`{n}`"));
                        }
                    }
                }
                if args.iter().any(Shape::refined) && !self.is_empty(v) {
                    // 要素: リテラルなら 1 つずつ、そうでなければ分かっている形と比べる
                    match self.info(v).items.clone() {
                        Some(items) if args.len() == 1 => {
                            for e in items.iter() {
                                self.check_fits(st, *e, &args[0], at, &format!("an element of {what}"));
                            }
                        }
                        Some(items) if args.len() == items.len() => {
                            for (e, t) in items.iter().zip(args) {
                                self.check_fits(st, *e, t, at, &format!("an element of {what}"));
                            }
                        }
                        // タプルの要素は、`if len(p[0]) == 2:` で確かめたことも使う
                        _ if name == "tuple" => {
                            for (i, t) in args.iter().enumerate().filter(|(_, t)| t.refined()) {
                                let e = self.elem_of(v, &Poly::constant(i as i128));
                                self.check_fits(st, e, t, at, &format!("an element of {what}"));
                            }
                        }
                        _ => {
                            let have = self.info(v).shape.as_deref().cloned().unwrap_or(Shape::Any);
                            for (i, t) in args.iter().enumerate().filter(|(_, t)| t.refined()) {
                                let elem = i == usize::from(name == "dict");
                                let h = if elem { self.common_elem(st, v) } else { have.arg(i).cloned() }.unwrap_or(Shape::Any);
                                self.check_shape(st, &h, t, at, &format!("an element of {what}"));
                            }
                        }
                    }
                }
                // `Union` の値は、`want` に入りうるもの（`Union[Intersection[int, Even], str]` の `int`）だけを見る
                let fits = |f: &Self, t: &str| match f.info(v).shape.as_deref() {
                    Some(Shape::Union(hs)) => {
                        let mut hs = hs.iter().filter(|h| f.may_fit(h, want)).peekable();
                        hs.peek().is_some() && hs.all(|h| super::super::value::tagged(h, t))
                    }
                    _ => false,
                };
                let rest: Vec<&String> = tags.iter().filter(|t| !fits(self, t)).collect();
                for t in rest {
                    let c = self.tag_cond(v, t);
                    self.demand_tag(st, &c, t, at, what);
                }
            }
        }
    }

    /// 仮引数の型 `want` の、要素の中のリストの長さは 0 以上（要素が無ければ、値の側からは分からない）。
    pub(in crate::type_check::refine) fn check_inner_lengths(&mut self, st: &State, want: &Shape, at: Option<&Span>, what: &str) {
        let mut inner = Vec::new();
        want.inner_lengths(&mut inner);
        for n in inner {
            self.demand(st, &Cond::Ge(n.clone()), at, |f, _| {
                (format!("the length of the lists in {what} must be at least 0"), format!("it is {}", f.terms.show(&n)))
            });
        }
    }

    /// タグ `tag` を照らす。関数の引数なら、型の合わない引数と同じエラーにする。
    fn demand_tag(&mut self, st: &State, c: &Cond, tag: &str, at: Option<&Span>, what: &str) {
        if self.holds(st, c) {
            return;
        }
        if let Some(k) = self.passing.clone() {
            return self.report(at, ProblemKind::Core(Box::new(k)));
        }
        let (name, by) = self.tables.tags.get(tag).map_or((tag, ".."), |t| (&t.name, &t.by));
        let what = format!("{what} must be `{name}`");
        let got = format!("nothing here shows it (test it with `if {by}(x):`, or write `assume {name}`)");
        self.report(at, ProblemKind::Unproven { what, got });
    }

    /// 形 `have` の値が `want` に合うか（値そのものが無いとき: 要素の型・`Option` の中身）。
    fn check_shape(&mut self, st: &State, have: &Shape, want: &Shape, at: Option<&Span>, what: &str) {
        let (name, args, values, tags) = match (have, want) {
            (_, Shape::Any) => return,
            // なりうるもの全部と照らす
            (Shape::Union(hs), _) => {
                let hs: Vec<&Shape> = hs.iter().filter(|h| self.may_fit(h, want)).collect();
                for h in hs {
                    self.check_shape(st, h, want, at, what);
                }
                return;
            }
            (_, Shape::Union(ts)) => {
                let ts: Vec<&Shape> = ts.iter().filter(|t| t.refined() && self.may_fit(have, t)).collect();
                for t in ts {
                    self.check_shape(st, have, t, at, what);
                }
                return;
            }
            (_, Shape::Named { name, args, values, tags }) => (name, args, values, tags),
        };
        let (h_args, h_values, h_tags) = match have {
            Shape::Named { name: h, args, values, tags } if h == name => (args.clone(), values.clone(), &tags[..]),
            // trait の所に、それを実装するクラスの値を入れる
            Shape::Named { tags, .. } if values.is_some() => (Vec::new(), self.values_as(have, name), &tags[..]),
            // 違う名前でも、タグは値そのものの性質
            Shape::Named { tags, .. } => (Vec::new(), None, &tags[..]),
            _ => (Vec::new(), None, &[][..]),
        };
        for t in tags.iter().filter(|t| !h_tags.contains(t)) {
            self.demand_tag(st, &Cond::Opaque, t, at, what);
        }
        if let Some(vs) = values {
            let names = match name == "list" {
                true => vec![("length".to_string(), None)],
                false => {
                    let own = if let Shape::Named { name, .. } = have { self.class_named(name) } else { None };
                    self.templates_of(name, own.as_deref()).into_iter().map(|(n, t)| (format!("`{n}`"), t)).collect()
                }
            };
            for (i, ((n, t), p)) in names.iter().zip(vs).enumerate() {
                let h = h_values.as_ref().and_then(|h| h.get(i).cloned().flatten());
                self.check_value(st, h.as_ref(), p.as_ref(), t.as_deref(), at, what, n);
            }
        }
        for (i, t) in args.iter().enumerate().filter(|(_, t)| t.refined()) {
            let h = h_args.get(i).cloned().unwrap_or(Shape::Any);
            self.check_shape(st, &h, t, at, &format!("an element of {what}"));
        }
    }

    /// クラスか trait `name` の値テンプレートと、その型。`own`: 見ている値のクラス（trait の型引数は、そこで決まっている）。
    pub(in crate::type_check::refine) fn templates_of(&mut self, name: &str, own: Option<&ClassInfo>) -> Vec<(String, Option<Rc<InferredType>>)> {
        let Some(c) = self.info_named(name) else { return Vec::new() };
        let own = own.filter(|o| o.is_a(&c.name)).unwrap_or(&c);
        let open = |t: &&ValueTy| !t.generic || own.iface.is_none();
        c.values.iter().map(|n| (n.clone(), own.value_ty(n).filter(open).and_then(|t| self.template_type(own, t)))).collect()
    }

    /// 形 `have` のクラスが実装する trait `name` の、値テンプレートの値。
    pub(in crate::type_check::refine) fn values_as(&mut self, have: &Shape, name: &str) -> Option<Vec<Option<Poly>>> {
        let Shape::Named { name: h, values, .. } = have else { return None };
        let c = self.class_named(h).filter(|c| c.is_a(name))?;
        let of = self.info_named(name)?;
        let mut env = Env { module: Rc::clone(&c.module), ..Env::default() };
        for (n, p) in c.values.iter().zip(values.iter().flatten()) {
            let Some(p) = p else { continue };
            let t = c.values.ty(n).and_then(|t| self.template_type(&c, t));
            env.values.insert(n.clone(), self.value_of_code(p, t.as_ref()));
        }
        let mut value = |n: &String| {
            let d = c.derived.iter().find(|d| d.name == *n)?;
            self.decl_value(&d.expr, &env).map(|v| self.code_of(v))
        };
        Some(of.values.iter().map(&mut value).collect())
    }

    /// 値テンプレート 1 つ: `have == want` を照らす。`ty` はその型（リストの長さなら `None`）。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::type_check::refine) fn check_value(
        &mut self,
        st: &State,
        have: Option<&Poly>,
        want: Option<&Poly>,
        ty: Option<&InferredType>,
        at: Option<&Span>,
        what: &str,
        of: &str,
    ) {
        // 書けない式・型の合わない値は、書いた所でもうエラーにしてある
        let bad = match (want, ty) {
            (None, _) => true,
            (Some(w), Some(t)) => {
                let own = self.terms.type_of(w);
                own.is_some_and(|own| !self.tc.types_compatible(&own, t, crate::type_check::type_utils::Site::Other))
            }
            _ => false,
        };
        if self.quiet > 0 || (bad && !self.problems.is_empty()) {
            return;
        }
        let c = match (have, want) {
            (Some(h), Some(w)) => self.terms.same(h, w, ty),
            _ => Cond::Opaque,
        };
        // `==` で確かめても、同じ値だとは分からない型
        let untestable = ty.filter(|t| self.equality(t, 0) == Equality::Opaque).map(ToString::to_string);
        let show = |f: &Self, p: Option<&Poly>| p.map_or("unknown".to_string(), |p| f.terms.show(p));
        match untestable {
            Some(t) if !self.holds(st, &c) && !self.holds(st, &c.negate()) => {
                let got = format!("its {of} is {} (`==` cannot show that two `{t}` values are the same; pass the same variable)", show(self, have));
                self.report(at, ProblemKind::Unproven { what: format!("{what} must have {of} {}", show(self, want)), got });
            }
            _ => self.demand(st, &c, at, |f, _| {
                let (want, have) = (show(f, want), show(f, have));
                // 書き方が同じでも、別に作った値（`Point(0, 0)` を 2 回）は同じとは限らない
                let another = if want == have { "another " } else { "" };
                (format!("{what} must have {of} {want}"), format!("its {of} is {another}{have}"))
            }),
        }
    }

    /// `__init__` の `self.N = 式`: `N` がリストの長さなら 0 以上。ほかのメソッドは 0 以上だと思って照らしてあり、フィールドを
    /// 代入する前でも呼べるので、ここで照らす。
    pub(super) fn check_size_init(&mut self, st: &State, target: &Expr, v: ValueId, at: Option<&Span>) {
        let Expr::Attr { object, attr, .. } = target else { return };
        if self.quiet > 0 || !matches!(object.as_ref(), Expr::Ident { name, .. } if name == "self") {
            return;
        }
        let class = st.find("self").and_then(|i| self.info(st.slots[i].val).class.clone());
        if !class.is_some_and(|c| c.sizes().any(|n| n == attr)) {
            return;
        }
        let have = self.info(v).int.clone();
        let c = have.clone().map_or(Cond::Opaque, Cond::Ge);
        self.demand(st, &c, at, |f, _| {
            let got = have.map_or("unknown".to_string(), |p| f.terms.show(&p));
            (format!("`self.{attr}` is the length of a list in a field and must be at least 0"), format!("it is {got}"))
        });
    }
}

/// 真偽になる演算（宣言の式で使えるもの）か。
fn is_condition(op: &BinOp) -> bool {
    matches!(op, BinOp::And | BinOp::Or | BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq | BinOp::Eq | BinOp::NotEq)
}

/// 組み込みの値どうしの演算の結果の型。宣言の式で使えないものは `None`。
fn operated(op: &BinOp, a: &InferredType, b: &InferredType) -> Option<InferredType> {
    use InferredType as T;
    let int = |t: &T| matches!(t, T::Int | T::UInt);
    let number = |t: &T| int(t) || matches!(t, T::Float | T::Complex);
    match (op, a, b) {
        (BinOp::Add, T::Str, T::Str) => Some(T::Str),
        (BinOp::Add, T::Bytes, T::Bytes) => Some(T::Bytes),
        (BinOp::Add, T::ListOf(p), T::ListOf(q)) => match (&**p, &**q) {
            (T::Never, _) => Some(b.clone()),
            (_, T::Never) => Some(a.clone()),
            (p, q) => (p == q).then(|| a.clone()),
        },
        (BinOp::Add, T::Tuple(ps), T::Tuple(qs)) => Some(T::Tuple([&ps[..], &qs[..]].concat())),
        (BinOp::Mul, T::Str | T::Bytes | T::ListOf(_), n) if int(n) => Some(a.clone()),
        (BinOp::Mul, n, T::Str | T::Bytes | T::ListOf(_)) if int(n) => Some(b.clone()),
        (BinOp::Div, p, q) if int(p) && int(q) => Some(T::Float),
        (BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div, p, q) if number(p) && number(q) => match (p, q) {
            (T::Complex, _) | (_, T::Complex) => Some(T::Complex),
            (T::Float, _) | (_, T::Float) => Some(T::Float),
            _ => None,
        },
        (BinOp::FloorDiv | BinOp::Mod, T::Float, T::Float | T::Int) | (BinOp::FloorDiv | BinOp::Mod, T::Int, T::Float) => Some(T::Float),
        _ => None,
    }
}
