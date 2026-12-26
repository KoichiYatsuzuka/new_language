// type_check/refine/flow/ifaces.rs — クラスと trait・protocol の宣言を歩く（dependent_types_plan.md 9-4）。
//
// trait の型の値のメソッドの呼び出しは、trait の宣言だけを見て照らす（走るクラスは分からない）。だから宣言の所で、実装するクラスの
// メソッドが trait の宣言の代わりになること（許す呼び出しを全部受け、約束した結果を返す）を照らしておく（`calls/implements.rs`）。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::{Env, Flow, ProblemKind, has_decorators};
use super::super::decl::Place;
use super::super::lower::expr_names;
use super::super::sigs::{ClassInfo, FnInfo, field_name, qualify};
use super::super::state::State;
use super::super::ty::Ty;
use crate::ast::{Expr, FieldKind, Stmt};
use crate::parser::member_names;
use crate::template_subst::display_name;
use crate::trait_home::bare_name;
use crate::token::Span;

impl Flow<'_> {
    /// クラスの宣言。
    pub(super) fn check_class(&mut self, st: &State, def: &Stmt, name: &str, body: &[Stmt]) {
        if self.quiet > 0 {
            return;
        }
        let Some(ci) = self.tables.classes.get(&self.tables.declared_name(&self.module, name)).cloned() else { return };
        if ci.decorated && ci.refined() {
            self.lost(name, "cannot be decorated with `@` (the decorator receives it as a plain class)", def.position());
        }
        let mut env = Env { module: Rc::clone(&ci.module), ..Env::default() };
        self.declare_templates(&ci.values, &mut env);
        // 基底の値が決まらないと、メンバーの宣言の意味も決まらない
        if !self.check_bases(&ci, def, body, &mut env) {
            return;
        }
        self.check_fields(&ci, body, &env);
        self.check_implements(st, &ci, def, body);
        self.check_members(st, &ci, body);
    }

    /// trait・protocol の宣言。
    pub(super) fn check_iface(&mut self, st: &State, name: &str, body: &[Stmt]) {
        if self.quiet > 0 {
            return;
        }
        let Some(ci) = self.tables.ifaces.get(&qualify(&self.module, name)).cloned() else { return };
        let mut env = Env { module: Rc::clone(&ci.module), ..Env::default() };
        self.declare_templates(&ci.values, &mut env);
        self.check_fields(&ci, body, &env);
        self.check_members(st, &ci, body);
    }

    /// メソッドを 1 つずつ照らす。
    ///
    /// trait の既定のメソッドの本体は、trait で 1 度だけ見る（クラスに入れた写しは見ない）。型引数を取る trait なら、型引数の決まった
    /// 写し `T::m` のほうを見る。
    fn check_members(&mut self, st: &State, ci: &Rc<ClassInfo>, body: &[Stmt]) {
        let open = ci.iface.is_some() && self.tables.is_template(&ci.name);
        let outer = self.self_class.replace(Rc::clone(ci));
        let mut nth: HashMap<&str, usize> = HashMap::new();
        for (i, m) in body.iter().enumerate() {
            if let Stmt::GenDef { params, body, .. } = m {
                if !open {
                    self.check_gen(st, params, body, Some(&ci.name));
                }
            }
            let Stmt::FnDef { name, body: inner, .. } = m else { continue };
            let k = nth.entry(name.as_str()).or_default();
            let info = ci.methods.get(name).and_then(|ms| ms.get(*k)).cloned();
            *k += 1;
            let seen = copied_from(body, i).is_some_and(|t| !name.contains("::") || !ci.bases.iter().any(|b| bare_name(b) == t && self.tables.is_template(b)));
            let Some(info) = info.filter(|_| !seen) else { continue };
            self.stmt_pos = m.position().cloned().or(self.stmt_pos.take());
            let same = ci.methods.get(name).map_or(1, Vec::len);
            self.check_fn_uses(&info, same, has_decorators(m), m.position());
            self.check_method_uses(&info, m.position());
            if ci.iface.is_none() {
                self.check_value_inits(ci, &info, inner, m.position());
            }
            self.check_fn_body(st, m, &info, Some(&ci.name), if open { &[] } else { inner });
        }
        self.self_class = outer;
    }

    /// フィールドの型の `<| |>`: 値テンプレート（`env`）と定数だけを使える。
    fn check_fields(&mut self, ci: &Rc<ClassInfo>, body: &[Stmt], env: &Env) {
        for m in body {
            let Stmt::Field { name, .. } = m else { continue };
            if let Some(f) = ci.fields.get(name) {
                self.check_ann(&f.ty, m.position(), &Place { env, params: &[], in_type: true, st: None }, matches!(f.kind, FieldKind::Mut));
            }
        }
    }

    // ── 基底の trait ────────────────────────────────────────────────────────────

    /// 基底に書いた値 `class V3(Vector<|3|>)`。決めた値を `env` に足す。誤りがあれば偽。
    fn check_bases(&mut self, ci: &Rc<ClassInfo>, def: &Stmt, body: &[Stmt], env: &mut Env) -> bool {
        let Stmt::ClassDef { bases, base_args, dep, .. } = def else { return true };
        let before = self.problems.len();
        for (i, base) in bases.iter().enumerate() {
            let given = dep.as_deref().and_then(|d| d.bases.get(i)).filter(|vs| !vs.is_empty());
            let want = self.tables.iface_in(&ci.module, base).map_or(0, |t| t.values.len());
            if given.is_none() && want > 0 {
                let why = format!("it takes {want} value template(s), got 0");
                self.report(def.position(), ProblemKind::BadPlace { ty: base.clone(), why });
                continue;
            }
            let args = base_args.get(i).into_iter().flatten().map(|a| (*self.tables.ty(&ci.module, a)).clone()).collect();
            let ty = Ty::Named { name: base.clone(), args, values: given.cloned() };
            self.check_ann(&ty, def.position(), &Place { env, params: &[], in_type: true, st: None }, false);
        }
        if self.problems.len() > before {
            return false;
        }
        if let Some((ty, why)) = self.name_clash(ci, body) {
            self.report(def.position(), ProblemKind::BadPlace { ty, why });
            return false;
        }
        for d in ci.derived.iter().filter(|d| !ci.values.contains(&d.name)) {
            let v = self.decl_value(&d.expr, env).unwrap_or_else(|| self.template_value(&d.name, &d.ty, env));
            env.values.insert(d.name.clone(), v);
        }
        true
    }

    /// 値テンプレートの名前が、クラスとその trait の中で 2 つのものを指すなら、書けない型と理由。
    ///
    /// クラスは trait のフィールドと既定のメソッドを持つので、`self.N` と、写した宣言の条件の `N` が、どちらを指すか決まらなくなる。
    fn name_clash(&self, ci: &ClassInfo, body: &[Stmt]) -> Option<(String, String)> {
        let traits: Vec<Rc<ClassInfo>> = ci.bases.iter().filter_map(|b| self.tables.iface(b)).collect();
        let shown = |c: &ClassInfo| display_name(c.name.strip_prefix(&*c.module).map_or(&*c.name, |n| n.trim_start_matches('.'))).to_string();
        let class = shown(ci);
        let own = body.iter().enumerate().filter(|(i, _)| copied_from(body, *i).is_none());
        let members: HashSet<&str> = own.flat_map(|(_, s)| member_names(s)).map(|(_, n)| n).collect();
        for (i, t) in traits.iter().enumerate() {
            for n in t.values.iter() {
                if members.contains(n.as_str()) {
                    return Some((shown(t), format!("its `{n}` has the same name as a member of `{class}`; rename one of them")));
                }
                let given = |d: &super::super::sigs::Derived| *d.of == *t.name && d.name == *n && matches!(&d.expr, Expr::Ident { name, .. } if name == n);
                if ci.values.contains(n) && !ci.derived.iter().any(given) {
                    return Some((shown(t), format!("its `{n}` is another value than the `{n}` of `{class}`; rename one of them")));
                }
                if let Some(u) = traits[..i].iter().find(|u| u.values.contains(n)) {
                    return Some((shown(t), format!("`{}` has a value template `{n}` too; rename one of them", shown(u))));
                }
            }
            let used = names_used(t, ci);
            let others = traits.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, u)| &**u);
            for c in std::iter::once(ci).chain(others) {
                if let Some(n) = c.values.iter().find(|n| used.contains(*n) && !t.values.contains(n)) {
                    return Some((shown(c), format!("`{n}` is also a name that `{}` uses; rename one of them", shown(t))));
                }
            }
        }
        None
    }

    /// 基底の trait のメソッドを、クラスのメソッドが代わりに受けられるか。
    fn check_implements(&mut self, st: &State, ci: &Rc<ClassInfo>, def: &Stmt, body: &[Stmt]) {
        let Stmt::ClassDef { bases, base_args, .. } = def else { return };
        // メソッドを書いた所。trait の既定のメソッドの写しは `None`（同じ宣言なので照らさない。ほかの trait のメソッドの実装には
        // ならない: `parser/classes/finalize.rs` がエラーにする）
        let mut places: HashMap<&str, Vec<Option<Option<&Span>>>> = HashMap::new();
        for (i, m) in body.iter().enumerate() {
            if let Stmt::FnDef { name, .. } = m {
                places.entry(name).or_default().push(copied_from(body, i).is_none().then(|| m.position()));
            }
        }
        for (base, args) in bases.iter().zip(base_args) {
            let written = if args.is_empty() { base.clone() } else { format!("{base}[{}]", args.join(", ")) };
            let Some(t) = self.tables.iface_in(&ci.module, &written) else { continue };
            let mut names: Vec<&String> = t.methods.keys().filter(|n| *n != "__init__" && ci.methods.contains_key(*n)).collect();
            names.sort_unstable();
            for n in names {
                let own = &ci.methods[n];
                for m in &t.methods[n] {
                    if !m.refined() && !own.iter().any(|f| f.refined()) {
                        continue;
                    }
                    let (at, problem) = match self.implementation(own, m) {
                        Some(k) => {
                            let Some(at) = places.get(n.as_str()).and_then(|ps| ps.get(k)).copied().flatten() else { continue };
                            (at, self.check_substitute(st, ci, m, &own[k]))
                        }
                        None => {
                            let what = format!("a method of `{}` must take every call that `{}` allows", display_name(&ci.name), m.shown);
                            (def.position(), Some(ProblemKind::Unproven { what, got: "which overload takes them is not known".to_string() }))
                        }
                    };
                    if let Some(kind) = problem {
                        self.report(at, kind);
                    }
                }
            }
        }
    }
}

/// クラスの本体の `i` 番目の文が、trait の既定のメソッドの写し（`T::m` と、上書きしていなければその直後の `m`・
/// `parser/classes/finalize.rs`）なら、その trait の書いた名前。
fn copied_from(body: &[Stmt], i: usize) -> Option<&str> {
    let copy = |k: usize| match body.get(k) {
        Some(Stmt::FnDef { name, .. }) => name.split_once("::"),
        _ => None,
    };
    let Stmt::FnDef { name, .. } = &body[i] else { return None };
    let after = || i.checked_sub(1).and_then(copy).filter(|(_, m)| m == name);
    copy(i).or_else(after).map(|(t, _)| t)
}

/// クラス `c` が trait `t` から継ぐ宣言（フィールドと既定のメソッド）に出てくる名前。
fn names_used(t: &ClassInfo, c: &ClassInfo) -> HashSet<String> {
    let mut out: HashSet<String> = HashSet::new();
    let ty = |t: &Ty, out: &mut HashSet<String>| t.each_value(&mut |e| expr_names(e, out));
    for (key, f) in t.fields.keys().zip(t.fields.values()) {
        out.insert(field_name(key).to_string());
        ty(&f.ty, &mut out);
    }
    let copied = |f: &&Rc<FnInfo>| c.methods.keys().any(|n| n.split_once("::").is_some_and(|(_, m)| m == f.name));
    for f in t.methods.values().flatten().filter(copied) {
        out.insert(f.name.clone());
        f.conds.iter().for_each(|e| expr_names(e, &mut out));
        out.extend(f.values.iter().cloned());
        f.values.with_tys().for_each(|(_, v)| ty(&v.ty, &mut out));
        out.extend(f.params.iter().map(|p| p.name.to_string()));
        f.params.iter().filter_map(|p| p.ty.as_deref()).chain(f.ret.as_deref()).for_each(|t| ty(t, &mut out));
    }
    out
}
