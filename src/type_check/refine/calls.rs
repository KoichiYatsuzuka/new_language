// type_check/refine/calls.rs — 呼び出し: 値の引数を決め、仮引数の型と前提条件を照らし、結果の型を付ける（dependent_types_plan.md の
// D-4〜D-10）。
//
// 呼び先は 5 種類: 組み込みの関数・組み込みの値のメソッド・表にある関数（最上位・入れ子）・クラス（コンストラクタ）・メソッド。
// どれでもない（関数の値・外部言語）なら、引数の中身が書き換えられたかもしれないとみなす。

use std::collections::HashMap;
use std::rc::Rc;

use super::effects::{is_builtin, root_name, MUTATING_BUILTINS};
use super::eval::{dotted, text};
use super::flow::{is_sized_list, Env, Flow, ProblemKind};
use super::linear::{Cond, Poly};
use super::sigs::{ClassInfo, FnInfo};
use super::state::State;
use super::terms::{Term, ValueId};
use super::ty::{Shape, Ty};
use super::value::{Info, Kind, Seq};
use crate::ast::{BinOp, CallArg, Expr};
use crate::token::Span;

/// 評価した引数。
pub(super) struct Arg<'e> {
    /// 名前つき引数の名前
    name: Option<&'e str>,
    expr: &'e Expr,
    val: ValueId,
    /// `*xs` / `**d` / `... = ..`: どの仮引数に入るか分からない
    loose: bool,
}

/// 呼び先。
enum Callee {
    /// 候補（オーバーロード）と、束縛したレシーバ
    Fns(Vec<Rc<FnInfo>>, Option<ValueId>),
    Class(Rc<ClassInfo>),
    Builtin(String),
    /// 組み込みの値のメソッド
    Method(ValueId, String),
    Unknown,
}

impl<'a> Flow<'a> {
    pub(super) fn call(&mut self, st: &mut State, e: &Expr) -> ValueId {
        let Expr::Call { func, args, .. } = e else { return self.unknown() };
        let mut callee = self.callee(st, func);
        let args = self.eval_args(st, args);
        let at = e.anchor_span();
        let recv = match func.as_ref() {
            Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => Some(object.as_ref()),
            _ => None,
        };
        // 引数の式がレシーバを書き換えていたら（`xs.append(xs.pop())`）、書き換えた後のものが呼ばれる
        if let (Callee::Method(v, _) | Callee::Fns(_, Some(v)), Some(o)) = (&mut callee, recv) {
            *v = self.settled(st, o, *v);
        }
        match callee {
            Callee::Builtin(name) => self.builtin(st, &name, &args),
            Callee::Method(v, name) => self.value_method(st, recv, v, &name, &args, at),
            Callee::Class(c) => self.construct(st, &c, &[], &args, at),
            Callee::Fns(fs, this) => self.call_known(st, &fs, this, recv, &[], &args, at),
            Callee::Unknown => {
                self.clobber_args(st, &args);
                if let Some(o) = recv {
                    if let Some(v) = self.peek(st, o) {
                        self.clobber(st, o, v, false);
                    }
                }
                self.unknown()
            }
        }
    }

    fn eval_args<'e>(&mut self, st: &mut State, args: &'e [CallArg]) -> Vec<Arg<'e>> {
        let mut out = Vec::with_capacity(args.len());
        for a in args {
            let (name, loose, exprs) = match a {
                CallArg::Positional(e) => (None, false, std::slice::from_ref(e)),
                CallArg::Keyword { name, value } => (Some(name.as_str()), false, std::slice::from_ref(value)),
                CallArg::Spread(e) | CallArg::KwSpread(e) => (None, true, std::slice::from_ref(e)),
                CallArg::Variadic(es) => (None, true, &es[..]),
            };
            for expr in exprs {
                let val = self.eval(st, expr);
                out.push(Arg { name, expr, val, loose });
            }
        }
        for a in &mut out {
            a.val = self.settled(st, a.expr, a.val);
        }
        out
    }

    /// 評価した後に、ほかの引数の式が中身を書き換えたなら、どちらの時の中身か分からない値にする。
    fn settled(&mut self, st: &mut State, e: &Expr, v: ValueId) -> ValueId {
        let stable = root_name(e).and_then(|n| st.find(n)).is_some_and(|i| !st.slots[i].decl.unstable);
        match stable.then(|| self.peek(st, e)).flatten() {
            Some(now) if now != v => self.havoc(v, false),
            _ => v,
        }
    }

    fn callee(&mut self, st: &mut State, func: &Expr) -> Callee {
        match func {
            Expr::Ident { name, .. } => {
                if let Some(i) = st.find(name) {
                    return match &st.slots[i].decl.func {
                        Some(f) => Callee::Fns(vec![Rc::clone(f)], None),
                        None => Callee::Unknown,
                    };
                }
                let q = self.reg.resolve(name);
                if let Some(fs) = self.tables.fns.get(&*q) {
                    return Callee::Fns(fs.clone(), None);
                }
                match self.class_named(name) {
                    Some(c) => Callee::Class(c),
                    None if is_builtin(name) => Callee::Builtin(name.clone()),
                    None => Callee::Unknown,
                }
            }
            Expr::Attr { object, attr, .. } => {
                if let Some(path) = dotted(object) {
                    // `m.f(..)`・`m.C(..)`
                    if let Some(q) = self.reg.scopes.module_member(&path, attr) {
                        if let Some(fs) = self.tables.fns.get(&q) {
                            return Callee::Fns(fs.clone(), None);
                        }
                        return self.tables.classes.get(&q).map_or(Callee::Unknown, |c| Callee::Class(Rc::clone(c)));
                    }
                    // `C.make(..)`（静的メソッド）
                    if st.find(path.split('.').next().unwrap_or_default()).is_none() {
                        if let Some(c) = self.class_named(&path) {
                            return c.methods.get(attr).map_or(Callee::Unknown, |fs| Callee::Fns(fs.clone(), None));
                        }
                    }
                }
                let v = self.eval(st, object);
                let info = self.info(v);
                if let Some(c) = &info.class {
                    return match c.methods.get(attr) {
                        Some(fs) => Callee::Fns(fs.clone(), Some(v)),
                        None => Callee::Unknown,
                    };
                }
                if info.kind != Kind::Unknown || info.int.is_some() {
                    return Callee::Method(v, attr.clone());
                }
                Callee::Unknown
            }
            Expr::TraitAccess { object, .. } => {
                self.eval(st, object);
                Callee::Unknown
            }
            // `Box[int](..)`: 具体化したクラス
            Expr::TemplateInstantiate { base, type_args } => {
                let name = format!("{}[{}]", dotted(base).unwrap_or_default(), type_args.join(", "));
                self.class_named(&name).map_or(Callee::Unknown, Callee::Class)
            }
            f => {
                self.eval(st, f);
                Callee::Unknown
            }
        }
    }

    fn clobber_args(&mut self, st: &mut State, args: &[Arg]) {
        for a in args {
            self.clobber(st, a.expr, a.val, false);
        }
    }

    // ── 表にある関数 ────────────────────────────────────────────────────────────

    /// 実引数 `args` を受けられる候補か（個数と名前だけで見る）。
    fn accepts(f: &FnInfo, bound: bool, args: &[Arg]) -> bool {
        let params = f.params.get(usize::from(bound)..).unwrap_or_default();
        if params.iter().any(|p| p.variadic) || args.iter().any(|a| a.loose) {
            return true;
        }
        let named = |n: &str| args.iter().any(|a| a.name == Some(n));
        let positional = args.iter().filter(|a| a.name.is_none()).count();
        args.len() <= params.len()
            && args.iter().filter_map(|a| a.name).all(|n| params.iter().any(|p| &*p.name == n))
            && params.iter().skip(positional).all(|p| p.default.is_some() || named(&p.name))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn call_known(
        &mut self,
        st: &mut State,
        fs: &[Rc<FnInfo>],
        this: Option<ValueId>,
        recv: Option<&Expr>,
        explicit: &[Poly],
        args: &[Arg],
        at: Option<&Span>,
    ) -> ValueId {
        let mut fit: Vec<&Rc<FnInfo>> = fs.iter().filter(|f| Self::accepts(f, this.is_some() && !f.is_static, args)).collect();
        if fit.is_empty() {
            fit = fs.iter().collect();
        }
        if let [f] = fit[..] {
            return self.apply(st, f, this, recv, explicit, args, at).0;
        }
        // オーバーロードのどれが呼ばれるか決まらない
        if let Some(f) = fit.iter().find(|f| f.refined()) {
            let what = format!("a call to `{}`, which has value arguments or a precondition", f.shown);
            self.report(at, ProblemKind::Unproven { what, got: "several overloads take this number of arguments".to_string() });
        }
        for (i, a) in args.iter().enumerate() {
            if a.loose || a.name.is_some() || fit.iter().any(|f| f.params.get(i + usize::from(this.is_some() && !f.is_static)).is_none_or(|p| p.mutable)) {
                self.clobber(st, a.expr, a.val, false);
            }
        }
        if let (Some(v), Some(o)) = (this, recv) {
            if fit.iter().any(|f| f.params.first().is_some_and(|p| p.mutable)) {
                self.clobber(st, o, v, false);
            }
        }
        self.unknown()
    }

    /// 関数 `f` を呼ぶ。結果の値と、決まった値の引数。`this` は束縛したレシーバ。
    #[allow(clippy::too_many_arguments)]
    fn apply(
        &mut self,
        st: &mut State,
        f: &Rc<FnInfo>,
        this: Option<ValueId>,
        recv: Option<&Expr>,
        explicit: &[Poly],
        args: &[Arg],
        at: Option<&Span>,
    ) -> (ValueId, Env) {
        let mut env = Env { module: Rc::clone(&f.module), ..Env::default() };
        let skip = usize::from(this.is_some() && !f.is_static);
        if let Some(v) = this {
            env.names.extend(f.params.first().map(|p| (Rc::clone(&p.name), v)));
            env.values.extend(self.info(v).args.clone());
        }
        let to = bind(f, skip, args);
        for (p, a) in f.params.iter().zip(&to) {
            if let Some(i) = a {
                env.names.insert(Rc::clone(&p.name), args[*i].val);
            }
        }
        for (i, p) in f.params.iter().enumerate().skip(skip) {
            if let (None, Some(d), false) = (to[i], &p.default, p.variadic) {
                let int = self.decl_poly(d, &Env { module: Rc::clone(&f.module), ..Env::default() });
                let v = match d {
                    Expr::None => self.new_value(Info { is_none: true, ..Info::default() }),
                    _ => self.new_value(Info { int, ..Info::default() }),
                };
                env.names.insert(Rc::clone(&p.name), v);
            }
        }
        if f.refined() {
            let given = f.params.iter().zip(&to).filter_map(|(p, a)| Some((Rc::clone(p.ty.as_ref()?), args[(*a)?].val)));
            let given: Vec<(Rc<Ty>, ValueId)> = given.collect();
            if !self.solve(&f.values, explicit, &given, &mut env, &f.shown, at) {
                self.effects(st, f, skip, &to, args, recv, this);
                return (self.unknown(), env);
            }
            for (p, a) in f.params.iter().zip(&to) {
                let (Some(t), Some(i)) = (p.ty.as_deref().filter(|t| t.has_values()), a) else { continue };
                let want = self.shape_of(t, &env);
                let a = &args[*i];
                self.check_fits(st, a.val, &want, a.expr.anchor_span().or(at), &format!("argument `{}` of `{}`", p.name, f.shown));
            }
            // `*xs` で渡したものは、どの仮引数に入るか分からないので照らせない
            let open = |i: usize| i >= skip && to[i].is_none();
            let sized = |i: usize| f.params[i].ty.as_deref().is_some_and(Ty::has_values);
            if args.iter().any(|a| a.loose) && (0..f.params.len()).any(|i| open(i) && (sized(i) || !f.conds.is_empty())) {
                let what = format!("a call to `{}`, which has value arguments or a precondition", f.shown);
                self.report(at, ProblemKind::Unproven { what, got: "the arguments are spread with `*` / `**`".to_string() });
            }
            for c in &f.conds {
                self.demand_decl(st, c, &env, at, &f.shown);
            }
        }
        self.effects(st, f, skip, &to, args, recv, this);
        let ret = f.ret.clone().filter(|t| t.has_values()).map(|t| self.shape_of(&t, &env));
        let v = self.returned(st, ret);
        (v, env)
    }

    /// 宣言の型 `shape` の、新しい値。
    fn returned(&mut self, st: &mut State, shape: Option<Shape>) -> ValueId {
        let v = self.new_value(Info { shape: shape.clone().map(Rc::new), ..Info::default() });
        if shape.as_ref().is_some_and(|s| matches!(s, Shape::Named { .. }) && is_sized_list(s)) {
            self.need_len(v);
            if let Some(n) = self.info(v).len.clone() {
                st.assume(Cond::Ge(n));
            }
        }
        v
    }

    /// 前提条件 1 つを照らす。
    pub(super) fn demand_decl(&mut self, st: &State, c: &Expr, env: &Env, at: Option<&Span>, shown: &str) {
        let cond = self.decl_cond(c, env);
        self.demand(st, &cond, at, |f| {
            let mut used = Vec::new();
            f.used_values(c, env, &mut used);
            let got = if used.is_empty() { "nothing is known about it".to_string() } else { format!("here {}", used.join(", ")) };
            (format!("`{shown}` requires `{}`", text(c)), got)
        });
    }

    /// 条件の式に出てくる名前と、ここでの値。
    fn used_values(&self, e: &Expr, env: &Env, out: &mut Vec<String>) {
        let mut add = |name: String, p: Option<&Poly>| {
            if let Some(p) = p {
                let s = format!("`{name}` is {}", self.terms.show(p));
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        };
        match e {
            Expr::Ident { name, .. } => {
                let int = env.names.get(name.as_str()).and_then(|v| self.info(*v).int.as_ref());
                add(name.clone(), env.values.get(name).or(int));
            }
            Expr::Call { args, .. } => match args.as_slice() {
                [CallArg::Positional(Expr::Ident { name, .. })] => {
                    let len = env.names.get(name.as_str()).and_then(|v| self.info(*v).len.as_ref());
                    add(text(e), len);
                }
                xs => xs.iter().for_each(|a| self.used_values(a.expr(), env, out)),
            },
            Expr::BinOp { left, right, .. } => {
                self.used_values(left, env, out);
                self.used_values(right, env, out);
            }
            Expr::UnaryOp { operand, .. } => self.used_values(operand, env, out),
            _ => {}
        }
    }

    /// `mut` の仮引数: 呼び先が書き換えた後も、渡した変数の宣言が成り立たなければならない（D-9）。
    /// 長さを書いていない仮引数に、長さを書いた変数を渡すと、呼び先が長さを変えうる。
    fn check_mut_place(&mut self, st: &mut State, a: &Arg, ty: Option<&Ty>, what: &str) {
        if self.quiet > 0 {
            return;
        }
        if self.place_shape(st, a.expr).is_some_and(|declared| loses_values(&declared, ty, true)) {
            self.report(a.expr.anchor_span(), ProblemKind::Resize { place: text(a.expr), op: format!("passing it to {what}") });
        }
    }

    /// 呼び先が書き換えうるもの。
    #[allow(clippy::too_many_arguments)]
    fn effects(&mut self, st: &mut State, f: &FnInfo, skip: usize, to: &[Option<usize>], args: &[Arg], recv: Option<&Expr>, this: Option<ValueId>) {
        for (p, a) in f.params.iter().zip(to) {
            if let (true, Some(i)) = (p.mutable, a) {
                let a = &args[*i];
                let sized = p.ty.as_deref().is_some_and(|t| matches!(t, Ty::Named { name, values: Some(_), .. } if name == "list"));
                self.check_mut_place(st, a, p.ty.as_deref(), &format!("argument `{}` of `{}`", p.name, f.shown));
                self.clobber(st, a.expr, a.val, sized);
            }
        }
        // 仮引数に割り当てられなかった引数（`*xs` など）
        for (i, a) in args.iter().enumerate() {
            if !to.contains(&Some(i)) {
                self.clobber(st, a.expr, a.val, false);
            }
        }
        if let (1, Some(o), Some(v), true) = (skip, recv, this, f.params.first().is_some_and(|p| p.mutable)) {
            self.clobber(st, o, v, false);
        }
    }

    // ── 値の引数を決める ────────────────────────────────────────────────────────

    /// 値の引数 `names` を、明示した値 `explicit` と、仮引数の型 `given` から決めて `env` に入れる。決まらなければ報告して `false`。
    fn solve(
        &mut self,
        names: &[String],
        explicit: &[Poly],
        given: &[(Rc<Ty>, ValueId)],
        env: &mut Env,
        shown: &str,
        at: Option<&Span>,
    ) -> bool {
        for (n, p) in names.iter().zip(explicit) {
            env.values.insert(n.clone(), p.clone());
        }
        let missing = |env: &Env| names.iter().find(|n| !env.values.contains_key(*n)).cloned();
        if missing(env).is_none() {
            return true;
        }
        let mut pairs: Vec<(Expr, Poly)> = Vec::new();
        for (t, v) in given {
            self.pairs(t, *v, &mut pairs);
        }
        // `<|N|>` のような名前だけのものが先。`<|N + 1|>` は、残りが 1 つになってから解く
        for (e, have) in &pairs {
            if let Expr::Ident { name, .. } = e {
                if names.contains(name) {
                    env.values.entry(name.clone()).or_insert_with(|| have.clone());
                }
            }
        }
        let mut again = true;
        while again && missing(env).is_some() {
            again = false;
            for (e, have) in &pairs {
                if let Some((n, p)) = self.solve_linear(names, e, have, env) {
                    env.values.insert(n, p);
                    again = true;
                }
            }
        }
        match missing(env) {
            Some(value) => {
                self.report(at, ProblemKind::Undetermined { value, func: shown.to_string() });
                false
            }
            None => true,
        }
    }

    /// `e == have` を、まだ決まっていない名前 1 つ（係数が ±1）について解く。
    fn solve_linear(&mut self, names: &[String], e: &Expr, have: &Poly, env: &Env) -> Option<(String, Poly)> {
        let mut trial = env.clone();
        let mut open: HashMap<super::linear::Atom, String> = HashMap::new();
        for n in names.iter().filter(|n| !env.values.contains_key(*n)) {
            let v = self.unknown();
            let a = self.terms.atom(Term::Int(v));
            trial.values.insert(n.clone(), Poly::atom(a));
            open.insert(a, n.clone());
        }
        let p = self.decl_poly(e, &trial)?;
        let mut used: Vec<_> = p.atoms().filter(|a| open.contains_key(a)).collect();
        used.dedup();
        let [a] = used[..] else { return None };
        // p == k * a + rest
        let rest = p.subst(a, &Poly::default())?;
        let k = p.subst(a, &Poly::constant(1))?.sub(&rest)?.as_const()?;
        if k.abs() != 1 || p != Poly::atom(a).mul(&Poly::constant(k))?.add(&rest)? {
            return None;
        }
        let x = have.sub(&rest)?.mul(&Poly::constant(k))?;
        Some((open[&a].clone(), x))
    }

    /// 仮引数の型の値の引数と、実引数で分かっている値の組。
    fn pairs(&mut self, t: &Ty, v: ValueId, out: &mut Vec<(Expr, Poly)>) {
        match t {
            Ty::Plain(_) => {}
            Ty::Intersection(ts) => ts.iter().for_each(|t| self.pairs(t, v, out)),
            Ty::Union(ts) => {
                if !self.info(v).is_none {
                    let named: Vec<&Ty> = ts.iter().filter(|t| t.has_values()).collect();
                    if let [t] = named[..] {
                        self.pairs(t, v, out);
                    }
                }
            }
            Ty::Named { name, args, values } => {
                if let Some(vs) = values {
                    if name == "list" {
                        self.need_len(v);
                        out.extend(vs.first().cloned().zip(self.info(v).len.clone()));
                    } else {
                        let names = self.class_named(name).map(|c| c.values.clone()).unwrap_or_default();
                        self.instance_of(v, name);
                        for (n, e) in names.iter().zip(vs) {
                            out.extend(self.info(v).args.get(n).cloned().map(|p| (e.clone(), p)));
                        }
                    }
                }
                let [arg] = &args[..] else { return };
                if arg.has_values() {
                    if let Some(first) = self.info(v).items.as_ref().and_then(|i| i.first().copied()) {
                        self.pairs(arg, first, out);
                    } else if let Some(shape) = self.elem_shape(v) {
                        let e = self.new_value(Info { shape: Some(shape), ..Info::default() });
                        self.pairs(arg, e, out);
                    }
                }
            }
        }
    }

    // ── クラス ──────────────────────────────────────────────────────────────────

    /// `C(..)`。
    fn construct(&mut self, st: &mut State, c: &Rc<ClassInfo>, explicit: &[Poly], args: &[Arg], at: Option<&Span>) -> ValueId {
        let new = self.new_value(Info { class: Some(Rc::clone(c)), ..Info::default() });
        let inits = c.methods.get("__init__").cloned().unwrap_or_default();
        let mut fit: Vec<&Rc<FnInfo>> = inits.iter().filter(|f| Self::accepts(f, true, args)).collect();
        if fit.is_empty() {
            fit = inits.iter().collect();
        }
        let [f] = fit[..] else {
            if inits.is_empty() {
                // フィールドの無いクラス: 値の引数は書いてあるものだけ
                let mut env = Env::default();
                if self.solve(&c.values, explicit, &[], &mut env, &c.name, at) {
                    self.info_mut(new).args = env.values.into_iter().collect();
                }
            } else if !c.values.is_empty() || fit.iter().any(|f| f.refined()) {
                let got = "several `__init__` take this number of arguments".to_string();
                self.report(at, ProblemKind::Unproven { what: format!("a call to `{}`", c.name), got });
            }
            self.clobber_args(st, args);
            self.instance_of(new, &c.name.to_string());
            return new;
        };
        let to = bind(f, 1, args);
        let mut env = Env { module: Rc::clone(&c.module), ..Env::default() };
        if !c.values.is_empty() {
            let given: Vec<(Rc<Ty>, ValueId)> =
                f.params.iter().zip(&to).filter_map(|(p, a)| Some((Rc::clone(p.ty.as_ref()?), args[(*a)?].val))).collect();
            if !self.solve(&c.values, explicit, &given, &mut env, &c.name, at) {
                self.clobber_args(st, args);
                return new;
            }
            self.info_mut(new).args = env.values.iter().map(|(n, p)| (n.clone(), p.clone())).collect();
        }
        self.apply(st, f, Some(new), None, &[], args, at);
        if let Some(stores) = &f.stores {
            for (field, param) in stores {
                let val = f.params.iter().position(|p| *p.name == **param).and_then(|i| to[i]).map(|i| args[i].val);
                if let Some(v) = val {
                    let v = self.copy_of(v);
                    self.info_mut(new).fields.insert(field.clone(), v);
                }
            }
        }
        self.instance_of(new, &c.name.to_string());
        new
    }

    /// 演算子を定義したクラスの値の演算（`a + b` は `a.__add__(b)`）。
    pub(super) fn operator_method(&mut self, st: &mut State, op: &BinOp, a: ValueId, b: ValueId, at: Option<&Span>) -> Option<ValueId> {
        let c = self.info(a).class.clone()?;
        let name = match op {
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
            BinOp::Eq => "__eq__",
            BinOp::NotEq => "__ne__",
            _ => return None,
        };
        let fs = c.methods.get(name)?.clone();
        // 演算子の項は値なので、書き換えの行き先（変数）は無い
        let none = Expr::None;
        let args = [Arg { name: None, expr: &none, val: b, loose: false }];
        Some(self.call_known(st, &fs, Some(a), None, &[], &args, at))
    }

    // ── 組み込み ────────────────────────────────────────────────────────────────

    fn builtin(&mut self, st: &mut State, name: &str, args: &[Arg]) -> ValueId {
        if MUTATING_BUILTINS.contains(&name) {
            self.clobber_args(st, args);
            return self.unknown();
        }
        let plain = args.iter().all(|a| a.name.is_none() && !a.loose);
        let pos: Vec<ValueId> = args.iter().filter(|a| a.name.is_none() && !a.loose).map(|a| a.val).collect();
        let ints: Option<Vec<Poly>> = pos.iter().map(|v| self.info(*v).int.clone()).collect();
        match (name, &pos[..]) {
            ("len", [x]) if plain => {
                if let (Kind::Unknown, None) = (self.info(*x).kind, &self.info(*x).len) {
                    // 自作の `__len__` など: 負にはならない（CPython と同じく実行時に例外）
                    let v = self.unknown();
                    self.info_mut(v).int = Some(self.terms.poly(Term::Count(v)));
                    return v;
                }
                let n = self.info(*x).len.clone();
                self.int_value(n)
            }
            ("range", _) if plain => self.range(st, ints),
            ("min" | "max", [_, _, ..]) if plain && ints.is_some() => {
                let mut ps = ints.unwrap_or_default().into_iter();
                let first = ps.next().unwrap_or_default();
                let p = ps.fold(first, |a, b| self.pick(st, a, b, name == "min"));
                self.int_value(Some(p))
            }
            ("abs", [_]) if plain && ints.is_some() => {
                let p = ints.unwrap_or_default().remove(0);
                let n = p.neg();
                let r = n.map(|n| self.pick(st, p, n, false));
                self.int_value(r)
            }
            ("int", [_]) if plain && ints.is_some() => self.int_value(ints.unwrap_or_default().pop()),
            ("sorted" | "list" | "tuple" | "reversed", [x]) => {
                let kind = if name == "tuple" { Kind::Tuple } else { Kind::List };
                let len = self.info(*x).len.clone();
                if len.is_none() && self.info(*x).kind == Kind::Unknown {
                    // 回して初めて数が分かる
                    return if name == "reversed" { self.unknown() } else { self.sized_value(kind, None) };
                }
                let v = self.sized_value(kind, len);
                self.keep_elem_shape(v, &[*x]);
                if name == "list" || name == "tuple" {
                    let items = self.info(*x).items.clone();
                    self.info_mut(v).items = items;
                }
                v
            }
            ("list" | "str" | "tuple", []) if plain => {
                let kind = match name {
                    "str" => Kind::Text,
                    "tuple" => Kind::Tuple,
                    _ => Kind::List,
                };
                self.sized_value(kind, Some(Poly::default()))
            }
            ("set" | "frozenset" | "dict", []) if plain => self.sized_value(Kind::Bag, Some(Poly::default())),
            ("set" | "frozenset", [x]) if plain => {
                // 同じ要素は 1 つになる
                let n = self.info(*x).len.clone();
                let v = self.sized_value(Kind::Bag, None);
                if let (Some(l), Some(n)) = (self.info(v).len.clone(), n) {
                    st.assume(Cond::le(&l, &n));
                }
                v
            }
            ("enumerate", [x, rest @ ..]) => {
                let start = match (rest, args.iter().find(|a| a.name == Some("start"))) {
                    ([], None) => Some(Poly::default()),
                    ([s], None) => self.info(*s).int.clone(),
                    (_, Some(a)) => self.info(a.val).int.clone(),
                    _ => None,
                };
                let len = self.info(*x).len.clone();
                let seq = start.map(|start| Seq::Enumerate { inner: *x, start });
                self.new_value(Info { len, seq, ..Info::default() })
            }
            ("zip", [first, rest @ ..]) if plain => {
                // 短いほうに合わせる
                let mut len = self.info(*first).len.clone();
                for v in rest {
                    len = match (len, self.info(*v).len.clone()) {
                        (Some(a), Some(b)) => Some(self.pick(st, a, b, true)),
                        _ => None,
                    };
                }
                self.new_value(Info { len, seq: Some(Seq::Zip(pos.clone())), ..Info::default() })
            }
            ("divmod", [_, _]) if plain && ints.is_some() => {
                let ps = ints.unwrap_or_default();
                let (q, r) = (self.terms.floor_div(ps[0].clone(), ps[1].clone()), self.terms.floor_mod(ps[0].clone(), ps[1].clone()));
                let items = vec![self.int_value(q), self.int_value(r)];
                let v = self.sized_value(Kind::Tuple, Some(Poly::constant(2)));
                self.info_mut(v).items = Some(Rc::new(items));
                v
            }
            ("ord", [_]) => {
                let v = self.unknown();
                self.info_mut(v).int = Some(self.terms.poly(Term::Count(v)));
                v
            }
            _ => self.unknown(),
        }
    }

    /// `min(a, b)` / `max(a, b)`。どちらが小さいか示せるなら、簡単にする。
    fn pick(&mut self, st: &State, a: Poly, b: Poly, min: bool) -> Poly {
        let (small, large) = if self.holds(st, &Cond::le(&a, &b)) {
            (a, b)
        } else if self.holds(st, &Cond::le(&b, &a)) {
            (b, a)
        } else if min {
            return self.terms.min(a, b);
        } else {
            return self.terms.max(a, b);
        };
        if min { small } else { large }
    }

    fn range(&mut self, st: &mut State, ints: Option<Vec<Poly>>) -> ValueId {
        let (start, stop, step) = match ints.as_deref() {
            Some([stop]) => (Poly::default(), stop.clone(), 1),
            Some([start, stop]) => (start.clone(), stop.clone(), 1),
            Some([start, stop, step]) => match step.as_const().filter(|k| *k != 0) {
                Some(k) => (start.clone(), stop.clone(), k),
                None => return self.sized_value(Kind::List, None),
            },
            _ => return self.sized_value(Kind::List, None),
        };
        let len = self.range_len(st, &start, &stop, step);
        let v = self.sized_value(Kind::List, len);
        self.info_mut(v).seq = Some(Seq::Range { start, stop, step });
        v
    }

    /// `range(start, stop, step)` が回る数。
    fn range_len(&mut self, st: &State, start: &Poly, stop: &Poly, step: i128) -> Option<Poly> {
        let span = if step > 0 { stop.sub(start)? } else { start.sub(stop)? };
        let span = self.at_least_zero(st, span);
        let k = step.checked_abs()?;
        self.terms.floor_div(span.add_const(k - 1)?, Poly::constant(k))
    }

    /// 組み込みの値（`list` / `dict` / `str` …）のメソッド。
    fn value_method(&mut self, st: &mut State, recv: Option<&Expr>, v: ValueId, name: &str, args: &[Arg], at: Option<&Span>) -> ValueId {
        let info = self.info(v).clone();
        let len = info.len.clone().unwrap_or_default();
        let changed = match (info.kind, name) {
            (Kind::List, "append") => len.add_const(1),
            (Kind::List, "pop") => {
                // 空なら実行時に例外になる
                st.assume(Cond::lt(&Poly::default(), &len));
                len.add_const(-1)
            }
            (Kind::Bag, "clear") => Some(Poly::default()),
            (_, "sort") => Some(len.clone()),
            _ if crate::type_check::TypeChecker::MUTATING_COLLECTION_METHODS.contains(&name) => None,
            _ => {
                return match (info.kind, name) {
                    (Kind::Bag, "copy") => self.copy_of(v),
                    (Kind::Bag, "keys" | "values" | "items") => self.new_value(Info { len: info.len, ..Info::default() }),
                    (_, "__len__") => self.int_value(info.len),
                    _ => self.unknown(),
                };
            }
        };
        let result = match (info.kind, name) {
            (Kind::List, "pop") => {
                let shape = self.elem_shape(v);
                len.add_const(-1).filter(|_| args.is_empty()).map(|last| self.elem_of(v, &last)).unwrap_or_else(|| {
                    self.new_value(Info { shape, ..Info::default() })
                })
            }
            _ => self.unknown(),
        };
        let Some(o) = recv else { return result };
        if name != "sort" {
            if self.place_shape(st, o).as_ref().is_some_and(is_sized_list) {
                self.report(at, ProblemKind::Resize { place: text(o), op: format!("{name}()") });
                return result;
            }
        }
        // 足す要素が、宣言した要素の型に合うか（`list[C<|3|>]` への `append`）
        if let ("append", Some(want)) = (name, self.place_shape(st, o).and_then(|s| s.arg(0).cloned())) {
            for a in args {
                self.check_fits(st, a.val, &want, a.expr.anchor_span().or(at), &format!("an element of `{}`", text(o)));
            }
        }
        let new = self.havoc(v, false);
        if new != v {
            let len = changed.unwrap_or_else(|| self.terms.poly(Term::Len(new)));
            let mut items = info.items.map(|i| (*i).clone()).filter(|_| matches!(name, "append" | "pop") && args.len() == usize::from(name == "append"));
            if let Some(items) = &mut items {
                match args.first() {
                    Some(a) => items.push(a.val),
                    None => {
                        items.pop();
                    }
                }
            }
            let i = self.info_mut(new);
            i.len = Some(len);
            i.items = items.map(Rc::new);
        }
        self.set_at(st, o, new, name == "sort");
        result
    }

    /// 代入先を評価し、宣言した型と照らして書き込む（`obj.x = v`・`xs[i] = v`）。
    pub(super) fn write_place(&mut self, st: &mut State, target: &Expr, v: ValueId, at: Option<&Span>) {
        let shape = self.place_shape(st, target);
        match target {
            Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => {
                self.eval(st, object);
            }
            Expr::Subscript { object, index, .. } => {
                let o = self.eval(st, object);
                self.eval(st, index);
                let kind = self.info(o).kind;
                if matches!(index.as_ref(), Expr::Slice { .. }) || matches!(kind, Kind::Bag | Kind::Unknown) {
                    // スライスへの代入は長さを変えうる。`dict` は鍵が増えうる
                    if kind != Kind::Unknown && self.place_shape(st, object).as_ref().is_some_and(is_sized_list) {
                        self.report(at, ProblemKind::Resize { place: text(object), op: "slice assignment".to_string() });
                    }
                    if let (Some(want), Kind::Bag) = (&shape, kind) {
                        self.check_fits(st, v, want, at, &format!("`{}`", text(target)));
                    }
                    let new = self.havoc(o, false);
                    self.set_at(st, object, new, false);
                    return;
                }
            }
            _ => {}
        }
        if let Some(want) = &shape {
            self.check_fits(st, v, want, at, &format!("`{}`", text(target)));
        }
        let new = self.copy_of(v);
        if let Some(s) = shape {
            self.info_mut(new).shape = Some(Rc::new(s));
        }
        self.terms.label(new, || text(target));
        self.set_at(st, target, new, true);
    }
}

/// 宣言した形 `declared` の変数を、型 `ty` の `mut` の仮引数に渡すと、宣言した値の引数を呼び先が崩せるか。
///
/// クラスの値の引数は変わらないので、変数そのものなら崩れない。要素なら、別の値の引数のインスタンスに替えられる。
fn loses_values(declared: &Shape, ty: Option<&Ty>, top: bool) -> bool {
    match declared {
        Shape::Any => false,
        Shape::Union(ds) => ds.iter().any(|d| {
            let t = match ty {
                Some(Ty::Union(ts)) => ts.iter().find(|t| matches!((t, d), (Ty::Named { name: a, .. }, Shape::Named { name: b, .. }) if a == b)),
                t => t,
            };
            loses_values(d, t, top)
        }),
        Shape::Named { name, args, values, .. } => {
            let (t_args, t_values) = match ty {
                Some(Ty::Named { args, values, .. }) => (&args[..], values.is_some()),
                _ => (&[][..], false),
            };
            (values.is_some() && !t_values && (name == "list" || !top))
                || args.iter().enumerate().any(|(i, a)| loses_values(a, t_args.get(i), false))
        }
    }
}

/// 実引数を仮引数に割り当てる（`skip` 個の仮引数は束縛済み）。割り当てられないもの（`*xs` の後など）は `None`。
fn bind(f: &FnInfo, skip: usize, args: &[Arg]) -> Vec<Option<usize>> {
    let mut to = vec![None; f.params.len()];
    let mut next = skip;
    let mut lost = false;
    for (i, a) in args.iter().enumerate() {
        if a.loose {
            // 展開した後の位置は分からない
            lost = true;
            continue;
        }
        let slot = match a.name {
            Some(n) => f.params.iter().position(|p| &*p.name == n),
            None if lost => None,
            None => {
                let k = next;
                next += 1;
                (k < f.params.len() && !f.params[k].variadic).then_some(k)
            }
        };
        if let Some(s) = slot {
            to[s] = Some(i);
        }
    }
    to
}
