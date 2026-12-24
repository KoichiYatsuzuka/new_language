// type_check/refine/calls/solve.rs — 値テンプレートを引数から決める。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::{Arg, Wanted, bind, explicit_hint};
use super::super::flow::{Env, Flow, ProblemKind};
use super::super::linear::{Cond, Poly};
use super::super::sigs::{ClassInfo, FnInfo, Hidden, Values};
use super::super::state::State;
use super::super::terms::{Term, ValueId};
use super::super::ty::{Shape, Ty};
use super::super::value::Info;
use crate::ast::{BinOp, Expr};
use crate::dep_syntax::shown as text;
use crate::token::Span;
use crate::type_check::types::InferredType;

/// 引数から分かった、値テンプレートの手がかり。
#[derive(Default)]
struct Found {
    /// 仮引数の型に書いた式と、実引数で分かっている値の組
    pairs: Vec<(Expr, ValueId)>,
    /// 空の容器の要素の型に出てくる名前
    unused: HashSet<String>,
}

impl<'a> Flow<'a> {
    /// 値テンプレート `w.names` を、明示した値 `explicit` と、仮引数の型 `given`・前提条件の等式から決めて `env` に入れる。
    /// 決まらないか、宣言した型の値でなければ、報告して `false`。
    pub(super) fn solve(&mut self, st: &State, w: &Wanted, explicit: &[ValueId], given: &[(Rc<Ty>, ValueId)], env: &mut Env, at: Option<&Span>) -> bool {
        self.decide(st, w, explicit, given, env, at) && self.check_value_types(st, w, env, at)
    }

    /// 決まった値が、宣言した型のものか。
    fn check_value_types(&mut self, st: &State, w: &Wanted, env: &Env, at: Option<&Span>) -> bool {
        if self.quiet > 0 {
            return true;
        }
        for (n, t) in w.names.with_tys().filter(|(_, t)| !t.generic) {
            let (Some(v), Some(want)) = (env.values.get(n).copied(), self.type_in(&t.core, &env.module)) else { continue };
            if let Some(have) = self.misfit(Some(st), v, &want) {
                let p = self.code_of(v);
                let got = format!("here it is {} (`{have}`)", self.terms.show(&p));
                let what = format!("the value parameter `{n}` of `{}` must be `{want}`", w.func);
                // `Union` の値は、合う型かもしれない
                let maybe = matches!(self.type_of_value(v).as_deref(), Some(InferredType::Union(_)));
                self.report(at, if maybe { ProblemKind::Unproven { what, got } } else { ProblemKind::Fails { what, got } });
                return false;
            }
            // 値テンプレートの型に書いた `<| |>` とタグ
            if t.ty.refined() {
                let shape = self.shape_of(&t.ty, env);
                self.check_fits(st, v, &shape, at, &format!("the value parameter `{n}` of `{}`", w.func));
            }
        }
        true
    }

    fn decide(&mut self, st: &State, w: &Wanted, explicit: &[ValueId], given: &[(Rc<Ty>, ValueId)], env: &mut Env, at: Option<&Span>) -> bool {
        let names = w.names;
        env.values.extend(names.iter().cloned().zip(explicit.iter().copied()));
        for h in w.hidden {
            let written = w.receives && env.values.contains_key(&h.name);
            // 呼ばれた側が最初の要素から計算するなら、空でないことが要る
            let empty = h.needs.iter().find(|x| !self.is_filled(st, x, env));
            let hint = match empty {
                _ if written => continue,
                None if !h.needs.is_empty() => continue,
                None => explicit_hint(w.func),
                Some(x) => {
                    let how = format!("`{}` is read from the first element of `{}`, which may be empty here; check `len({}) > 0` first", h.name, text(x), text(x));
                    if w.receives { format!("{how}, or {}", explicit_hint(w.func)) } else { how }
                }
            };
            self.report(at, ProblemKind::Undetermined { value: h.name.clone(), func: w.func.to_string(), hint });
            return false;
        }
        let missing = |env: &Env| names.iter().find(|n| !env.values.contains_key(*n)).cloned();
        if missing(env).is_none() {
            return true;
        }
        let mut found = Found::default();
        for (t, v) in given {
            self.pairs(st, t, *v, &env.module, &mut found);
        }
        let Found { pairs, unused } = found;
        // `<|N|>` のような名前だけのものが先。`<|N + 1|>` は、残りが 1 つになってから解く
        for (e, have) in &pairs {
            if let Expr::Ident { name, .. } = e {
                if names.contains(name) {
                    env.values.entry(name.clone()).or_insert(*have);
                }
            }
        }
        let mut again = true;
        while again && missing(env).is_some() {
            again = false;
            for (e, have) in &pairs {
                let Some(have) = self.info(*have).int.clone() else { continue };
                if let Some((n, v)) = self.solve_linear(names, e, &have, env) {
                    env.values.insert(n, v);
                    again = true;
                }
            }
            // `{n == N}`: 前提条件が値テンプレートを決める
            for c in w.conds {
                let Expr::BinOp { op: BinOp::Eq, left, right, .. } = c else { continue };
                for (e, other) in [(left, right), (right, left)] {
                    if names.iter().any(|n| !env.values.contains_key(n) && super::super::build::mentions(other, n)) {
                        continue;
                    }
                    let found = match &**e {
                        Expr::Ident { name, .. } if names.contains(name) => {
                            let open = !env.values.contains_key(name);
                            open.then(|| self.decl_value(other, env)).flatten().map(|v| (name.clone(), v))
                        }
                        e => self.decl_poly(other, env).and_then(|have| self.solve_linear(names, e, &have, env)),
                    };
                    if let Some((n, v)) = found {
                        env.values.insert(n, v);
                        again = true;
                    }
                }
            }
        }
        for (n, e) in w.sets {
            if !env.values.contains_key(n) {
                env.values.extend(self.decl_value(e, env).map(|v| (n.clone(), v)));
            }
        }
        // 空の容器の要素の型にだけ出てくるもの: どの値でも引数の型に合い、本体は読まない（読むなら上で空でないことを求めている）
        for n in names.iter().filter(|n| unused.contains(*n) && names.is_int(n)) {
            if !env.values.contains_key(n) {
                let v = self.unknown();
                self.terms.label(v, || n.clone());
                self.info_mut(v).int = Some(self.terms.poly(Term::Count(v)));
                env.values.insert(n.clone(), v);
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

    /// 仮引数の式 `x` のリストが、空でないと示せるか。
    fn is_filled(&mut self, st: &State, x: &Expr, env: &Env) -> bool {
        let Some(v) = self.decl_value(x, env) else { return false };
        self.need_len(v);
        self.info(v).len.clone().is_some_and(|n| self.holds(st, &Cond::lt(&Poly::default(), &n)))
    }

    /// `e == have` を、まだ決まっていない整数の名前 1 つ（係数が ±1）について解く。
    fn solve_linear(&mut self, names: &Values, e: &Expr, have: &Poly, env: &Env) -> Option<(String, ValueId)> {
        let mut trial = env.clone();
        let mut open: HashMap<super::super::linear::Atom, String> = HashMap::new();
        for n in names.iter().filter(|n| !env.values.contains_key(*n) && super::super::build::mentions(e, n)) {
            if !names.is_int(n) {
                return None;
            }
            let v = self.int_value(None);
            open.extend(self.info(v).int.as_ref().and_then(Poly::as_atom).map(|a| (a, n.clone())));
            trial.values.insert(n.clone(), v);
        }
        if open.is_empty() {
            return None;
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
        Some((open[&a].clone(), self.int_value(Some(x))))
    }

    /// 仮引数の型に書いた値テンプレートと、実引数で分かっている値の組。
    fn pairs(&mut self, st: &State, t: &Ty, v: ValueId, module: &str, out: &mut Found) {
        match t {
            Ty::Plain(_) => {}
            Ty::Intersection(ts) => ts.iter().for_each(|t| self.pairs(st, t, v, module, out)),
            Ty::Tagged(t, _) => self.pairs(st, t, v, module, out),
            Ty::Union(ts) => {
                if !self.info(v).is_none {
                    let named: Vec<&Ty> = ts.iter().filter(|t| t.has_values()).collect();
                    if let [t] = named[..] {
                        self.pairs(st, t, v, module, out);
                    }
                }
            }
            Ty::Named { name, args, values } => {
                if let Some(vs) = values {
                    if name == "list" {
                        self.container_as(v, Some("list"), None);
                        self.need_len(v);
                        let len = self.info(v).len.clone();
                        let len = self.int_value(len);
                        out.pairs.extend(vs.first().map(|e| (e.clone(), len)));
                    } else if let Some(c) = self.info_in(&t.head(), module) {
                        self.instance_as(v, &c);
                        for (n, e) in c.values.iter().zip(vs) {
                            if let Some(f) = self.field_of(v, n) {
                                self.split_pair(e, f, &mut out.pairs);
                            }
                        }
                    }
                }
                if name == "tuple" {
                    for (i, t) in args.iter().enumerate().filter(|(_, t)| t.has_values()) {
                        let e = self.elem_of(v, &Poly::constant(i as i128));
                        self.pairs(st, t, e, module, out);
                    }
                    return;
                }
                let Some(arg) = args.last().filter(|t| t.has_values()) else { return };
                if let Some(first) = self.info(v).items.as_ref().and_then(|i| i.first().copied()) {
                    self.pairs(st, arg, first, module, out);
                } else if let Some(shape) = self.common_elem(st, v).filter(Shape::refined) {
                    self.shape_pairs(arg, &shape, module, &mut out.pairs);
                } else if self.info(v).len.clone().is_some_and(|n| self.holds(st, &Cond::le(&n, &Poly::default()))) {
                    arg.each_value(&mut |e| super::super::lower::expr_names(e, &mut out.unused));
                }
            }
        }
    }

    /// [`Self::pairs`] の、値が無くて形だけが分かっているもの（要素の型）。分からない値テンプレートは組にしない。
    fn shape_pairs(&mut self, t: &Ty, have: &Shape, module: &str, out: &mut Vec<(Expr, ValueId)>) {
        match (t, have) {
            (Ty::Tagged(t, _), _) => self.shape_pairs(t, have, module, out),
            (Ty::Union(ts), _) => {
                let named: Vec<&Ty> = ts.iter().filter(|t| t.has_values()).collect();
                if let [t] = named[..] {
                    self.shape_pairs(t, have, module, out);
                }
            }
            (_, Shape::Union(hs)) => {
                let head = self.info_in(&t.head(), module).map(|c| c.name.to_string());
                let same = |h: &&Shape| matches!((h, t), (Shape::Named { name, .. }, Ty::Named { name: n, .. }) if name == head.as_ref().unwrap_or(n));
                if let Some(h) = hs.iter().find(same).cloned() {
                    self.shape_pairs(t, &h, module, out);
                }
            }
            (Ty::Named { name, args, values }, Shape::Named { name: h_name, args: h_args, values: h_values, .. }) => {
                let class = if name == "list" { None } else { self.info_in(&t.head(), module) };
                // trait の所に、それを実装するクラスの値を入れる
                let as_trait = class.as_ref().filter(|c| *c.name != **h_name).and_then(|c| self.values_as(have, &c.name));
                let h_values = as_trait.as_ref().or(h_values.as_ref());
                for (i, (e, p)) in values.iter().flatten().zip(h_values.into_iter().flatten()).enumerate() {
                    let Some(p) = p else { continue };
                    let v = match &class {
                        None => self.int_value(Some(p.clone())),
                        Some(c) => {
                            let ty = c.values.ty(&c.values[i]).and_then(|t| self.template_type(c, t));
                            self.value_of_code(p, ty.as_ref())
                        }
                    };
                    self.split_pair(e, v, out);
                }
                for (t, h) in args.iter().zip(h_args).filter(|(t, _)| t.has_values()) {
                    self.shape_pairs(t, h, module, out);
                }
            }
            _ => {}
        }
    }

    /// `e` が値 `v` に等しい、という組。タプルの式 `(r, c)` は要素ごとに分ける（`Tables::add_same` と同じ）。
    fn split_pair(&mut self, e: &Expr, v: ValueId, out: &mut Vec<(Expr, ValueId)>) {
        if let (Expr::Tuple(es), Some(t)) = (e, self.type_of_value(v)) {
            if matches!(&*t, InferredType::Tuple(ts) if ts.len() == es.len()) && !es.iter().any(|e| e.is_spread()) {
                for (i, e) in es.iter().enumerate() {
                    let v = self.elem_of(v, &Poly::constant(i as i128));
                    self.split_pair(e.expr(), v, out);
                }
                return;
            }
        }
        out.push((e.clone(), v));
    }

    /// 新しいインスタンス `new` の値テンプレートを決める。
    fn set_templates(&mut self, new: ValueId, values: &HashMap<String, ValueId>) {
        for (n, v) in values {
            let p = self.code_of(*v);
            let i = self.info_mut(new);
            i.args.insert(n.clone(), p);
            i.fields.insert(n.clone(), *v);
        }
    }

    /// `C(..)`。
    pub(super) fn construct(&mut self, st: &mut State, c: &Rc<ClassInfo>, explicit: &[ValueId], args: &[Arg], at: Option<&Span>) -> ValueId {
        let new = self.new_value(Info { class: Some(Rc::clone(c)), ..Info::default() });
        if c.values.is_empty() {
            self.derive_args(new);
        }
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
                env.module = Rc::clone(&c.module);
                let hidden: Vec<Hidden> = c.values.iter().map(|n| Hidden { name: n.clone(), needs: Vec::new() }).collect();
                let wanted = Wanted { names: &c.values, hidden: &hidden, receives: true, conds: &[], sets: &[], func: &c.name };
                if self.solve(st, &wanted, explicit, &[], &mut env, at) {
                    self.set_templates(new, &env.values);
                    self.derive_args(new);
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
        let mut sets = Vec::new();
        if !c.values.is_empty() {
            let given: Vec<(Rc<Ty>, ValueId)> =
                f.params.iter().zip(&to).filter_map(|(p, a)| Some((Rc::clone(p.ty.as_ref()?), args[(*a)?].val))).collect();
            // 前提条件は仮引数の名前も使う
            env.names = self.param_env(f, 1, &to, args).names;
            let hidden = self.tables.constructor(c, &super::super::build::At(Span::unknown())).hidden;
            let wanted = Wanted { names: &c.values, hidden: &hidden, receives: true, conds: &f.conds, sets: &f.sets, func: &c.name };
            if !self.solve(st, &wanted, explicit, &given, &mut env, at) {
                self.clobber_args(st, args);
                return new;
            }
            self.set_templates(new, &env.values);
            self.derive_args(new);
            for (n, e) in &f.sets {
                let Some(want) = self.decl_value(e, &env) else { continue };
                sets.push((n, self.info(new).args.get(n).cloned(), self.code_of(want)));
            }
        }
        let before = self.problems.len();
        let (_, called) = self.apply(st, f, Some(new), None, &[], args, at);
        // 本体は、`self.N = 式` の式の値を `N` だと思って照らしてある（前提条件 `{n == N}` が合わないなら、もう言ってある）
        if self.problems.len() == before {
            for (n, p, q) in sets {
                let t = c.values.ty(n).and_then(|t| self.template_type(c, t));
                self.check_value(st, p.as_ref(), Some(&q), t.as_deref(), at, &format!("the new `{}`", crate::template_subst::display_name(&c.name)), &format!("`{n}`"));
            }
        }
        if let Some(stores) = &f.stores {
            for (field, param) in stores {
                let val = f.params.iter().position(|p| *p.name == **param).and_then(|i| to[i]).map(|i| args[i].val);
                if let Some(v) = val {
                    let v = self.copy_of(v);
                    let key = self.field_key(new, field);
                    self.info_mut(new).put_field(key, v);
                }
            }
        }
        self.instance_of(new, &c.name);
        self.key_instance(c, f, &called, new);
        new
    }
}
