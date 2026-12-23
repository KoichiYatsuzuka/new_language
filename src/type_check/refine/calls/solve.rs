// type_check/refine/calls/solve.rs — 値テンプレートを引数から決める。

use std::collections::HashMap;
use std::rc::Rc;

use super::{Arg, Wanted, bind, explicit_hint};
use super::super::flow::{Env, Flow, ProblemKind};
use super::super::linear::Poly;
use super::super::sigs::{ClassInfo, FnInfo};
use super::super::state::State;
use super::super::terms::{Term, ValueId};
use super::super::ty::Ty;
use super::super::value::Info;
use crate::ast::{BinOp, Expr};
use crate::token::Span;

impl<'a> Flow<'a> {
    /// 値テンプレート `w.names` を、明示した値 `explicit` と、仮引数の型 `given`・前提条件の等式から決めて `env` に入れる。
    /// 決まらなければ報告して `false`。
    pub(super) fn solve(&mut self, w: &Wanted, explicit: &[Poly], given: &[(Rc<Ty>, ValueId)], env: &mut Env, at: Option<&Span>) -> bool {
        let names = w.names;
        for (n, p) in names.iter().zip(explicit) {
            env.values.insert(n.clone(), p.clone());
        }
        // 隠れた引数で受け取るものは、呼ぶ側が書いた値しか渡らない
        if let Some(value) = w.hidden.iter().find(|n| !env.values.contains_key(*n)).cloned() {
            self.report(at, ProblemKind::Undetermined { value, func: w.func.to_string(), hint: explicit_hint(w.func) });
            return false;
        }
        let missing = |env: &Env| names.iter().find(|n| !env.values.contains_key(*n)).cloned();
        if missing(env).is_none() {
            return true;
        }
        let mut pairs: Vec<(Expr, Poly)> = Vec::new();
        for (t, v) in given {
            self.pairs(t, *v, &env.module, &mut pairs);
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
            // `{n == N}`: 前提条件が値テンプレートを決める
            for c in w.conds {
                let Expr::BinOp { op: BinOp::Eq, left, right, .. } = c else { continue };
                for (e, other) in [(left, right), (right, left)] {
                    let open = names.iter().any(|n| !env.values.contains_key(n) && super::super::build::mentions(other, n));
                    let Some(have) = (!open).then(|| self.decl_poly(other, env)).flatten() else { continue };
                    if let Some((n, p)) = self.solve_linear(names, e, &have, env) {
                        env.values.insert(n, p);
                        again = true;
                    }
                }
            }
        }
        match missing(env) {
            Some(value) => {
                self.report(at, ProblemKind::Undetermined { value, func: w.func.to_string(), hint: explicit_hint(w.func) });
                false
            }
            None => true,
        }
    }

    /// `e == have` を、まだ決まっていない名前 1 つ（係数が ±1）について解く。
    fn solve_linear(&mut self, names: &[String], e: &Expr, have: &Poly, env: &Env) -> Option<(String, Poly)> {
        let mut trial = env.clone();
        let mut open: HashMap<super::super::linear::Atom, String> = HashMap::new();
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

    /// 仮引数の型に書いた値テンプレートと、実引数で分かっている値の組。
    fn pairs(&mut self, t: &Ty, v: ValueId, module: &str, out: &mut Vec<(Expr, Poly)>) {
        match t {
            Ty::Plain(_) => {}
            Ty::Intersection(ts) => ts.iter().for_each(|t| self.pairs(t, v, module, out)),
            Ty::Tagged(t, _) => self.pairs(t, v, module, out),
            Ty::Union(ts) => {
                if !self.info(v).is_none {
                    let named: Vec<&Ty> = ts.iter().filter(|t| t.has_values()).collect();
                    if let [t] = named[..] {
                        self.pairs(t, v, module, out);
                    }
                }
            }
            Ty::Named { name, args, values } => {
                if let Some(vs) = values {
                    if name == "list" {
                        self.need_len(v);
                        out.extend(vs.first().cloned().zip(self.info(v).len.clone()));
                    } else if let Some(c) = self.class_in(&t.head(), module) {
                        self.instance_of(v, &c.name);
                        for (n, e) in c.values.iter().zip(vs) {
                            out.extend(self.info(v).args.get(n).cloned().map(|p| (e.clone(), p)));
                        }
                    }
                }
                let [arg] = &args[..] else { return };
                if arg.has_values() {
                    if let Some(first) = self.info(v).items.as_ref().and_then(|i| i.first().copied()) {
                        self.pairs(arg, first, module, out);
                    } else if let Some(shape) = self.elem_shape(v) {
                        let e = self.new_value(Info { shape: Some(shape), ..Info::default() });
                        self.pairs(arg, e, module, out);
                    }
                }
            }
        }
    }

    /// `C(..)`。
    pub(super) fn construct(&mut self, st: &mut State, c: &Rc<ClassInfo>, explicit: &[Poly], args: &[Arg], at: Option<&Span>) -> ValueId {
        let new = self.new_value(Info { class: Some(Rc::clone(c)), ..Info::default() });
        let inits = c.methods.get("__init__").cloned().unwrap_or_default();
        let fit: Vec<&Rc<FnInfo>> = inits.iter().filter(|f| Self::accepts(f, true, args)).collect();
        let mut fit = self.narrow_by_kind(fit, 1, args);
        if fit.is_empty() {
            fit = inits.iter().collect();
        }
        let [f] = fit[..] else {
            if inits.is_empty() {
                // フィールドの無いクラス: 値テンプレートは書いてあるものだけ
                let mut env = Env::default();
                let wanted = Wanted { names: &c.values, hidden: &c.values, conds: &[], func: &c.name };
                if self.solve(&wanted, explicit, &[], &mut env, at) {
                    self.info_mut(new).args = env.values.into_iter().collect();
                }
            } else if !c.values.is_empty() || fit.iter().any(|f| f.demanding()) {
                let got = "several `__init__` take this number of arguments".to_string();
                self.report(at, ProblemKind::Unproven { what: format!("a call to `{}`", c.name), got });
            }
            self.clobber_args(st, args);
            self.instance_of(new, &c.name);
            return new;
        };
        let to = bind(f, 1, args);
        let mut env = Env { module: Rc::clone(&c.module), ..Env::default() };
        if !c.values.is_empty() {
            let given: Vec<(Rc<Ty>, ValueId)> =
                f.params.iter().zip(&to).filter_map(|(p, a)| Some((Rc::clone(p.ty.as_ref()?), args[(*a)?].val))).collect();
            // 前提条件は仮引数の名前も使う
            env.names = f.params.iter().zip(&to).filter_map(|(p, a)| Some((Rc::clone(&p.name), args[(*a)?].val))).collect();
            let hidden = self.tables.constructor(c, &super::super::build::At(Span::unknown())).hidden;
            let wanted = Wanted { names: &c.values, hidden: &hidden, conds: &f.conds, func: &c.name };
            if !self.solve(&wanted, explicit, &given, &mut env, at) {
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
        self.instance_of(new, &c.name);
        new
    }
}
