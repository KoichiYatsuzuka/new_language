// type_check/refine/flow/scopes.rs — 関数・クラス・モジュールの本体を歩く。

use std::collections::HashMap;
use std::rc::Rc;

use super::{Env, FUEL, Flow, Frame, has_decorators};
use super::super::decl::Place;
use super::super::linear::Cond;
use super::super::reach::Unsettled;
use super::super::sigs::{ClassInfo, FnInfo, Values};
use super::super::state::{Open, Owner, State, VarDecl};
use super::super::ty::{Shape, Touch, Ty};
use crate::ast::{FieldKind, Param, Stmt};
use crate::token::Span;
use crate::type_check::types::InferredType;

impl<'a> Flow<'a> {
    /// 入れ子の本体（関数・タスク）から見た外側の状態: `mut` は、本体が走る時には別の値になっているかもしれない。
    /// `interleaved`: 本体の途中で外側の文も走る（ジェネレータ・タスク）。
    pub(super) fn enter_scope(&mut self, st: &State, interleaved: bool) -> State {
        let mut out = st.clone();
        for i in 0..out.slots.len() {
            let mut d = (*out.slots[i].decl).clone();
            if !d.mutable && d.open == Open::Never {
                continue;
            }
            let rebound = |s: &Unsettled| s.rebound.contains(&*d.name);
            // `self` は付け替えられない（値テンプレートはそのまま）
            let bound = !d.mutable || &*d.name == "self";
            let again = !bound && (interleaved || d.via.is_some() || self.unsettled.last().is_none_or(rebound));
            d.open = if again { Open::Rebound } else { Open::Contents.max(d.open) };
            d.owner = if d.owner == Owner::Here { Owner::Outer } else { d.owner };
            d.always |= self.reach.outer_implicit();
            out.slots[i].decl = Rc::new(d);
            let v = if bound { self.havoc(out.slots[i].val, Touch::ALL) } else { self.unknown() };
            self.apply_declared(&out, i, v);
            out.slots[i].val = v;
        }
        out
    }

    /// 別のフレームの本体を、値を返さない関数として歩く。
    pub(super) fn nested_body(&mut self, mut st: State, body: &[Stmt]) {
        if self.quiet > 0 {
            return;
        }
        let names = self.reach.unsettled(&self.module, body);
        self.declare_outside(&mut st, body, true);
        self.run_frame(&mut st, body, None, names);
    }

    /// ジェネレータの本体。`this` はメソッドの `self` のクラスの修飾名。
    pub(super) fn check_gen(&mut self, outer: &State, params: &[Param], body: &[Stmt], this: Option<&str>) {
        let mut st = self.enter_scope(outer, true);
        self.check_defaults(&st, params);
        for p in params {
            let v = self.unknown();
            self.terms.label(v, || p.name.clone());
            if let Some(c) = this.filter(|_| p.name == "self") {
                self.instance_of(v, c);
            } else if let Some(a) = p.type_ann.as_ref().filter(|_| !p.variadic) {
                let module = Rc::clone(&self.module);
                self.typed_by_ann(v, a, &module);
            }
            let ty = self.info(v).ty.clone();
            st.declare(VarDecl { ty, ..VarDecl::new(&p.name, p.mutable) }, v);
        }
        self.nested_body(st, body);
    }

    /// 仮引数の既定値。呼び出しのたびに、関数の外側の名前で計算する（`st` は仮引数を宣言する前の状態）。
    fn check_defaults(&mut self, st: &State, params: &[Param]) {
        let body: Vec<Stmt> = super::super::reach::defaults(params).map(|(_, e)| Stmt::Expr(e.clone(), Span::unknown())).collect();
        if body.is_empty() || self.quiet > 0 {
            return;
        }
        self.nested_body(st.clone(), &body);
        // `mut` の仮引数は既定値を写さない
        let mut st = st.clone();
        self.declare_outside(&mut st, &body, true);
        for (p, e) in super::super::reach::defaults(params).filter(|(p, _)| p.mutable) {
            if let Some(b) = self.breakable_place(&mut st, e) {
                self.report(e.anchor_span(), b.problem(format!("binding it to the `mut` parameter `{}` as the default", p.name)));
            }
        }
    }

    /// 関数の本体を歩く（ループの深さ・行き先・試し歩きの残りを切り替える）。
    fn run_frame(&mut self, st: &mut State, body: &[Stmt], ret: Option<Rc<Shape>>, names: Unsettled) {
        let depth = std::mem::replace(&mut self.depth, 0);
        let fuel = std::mem::replace(&mut self.fuel, FUEL);
        let pos = self.stmt_pos.clone();
        let frames = std::mem::replace(&mut self.frames, vec![Frame::Fn { ret }]);
        self.unsettled.push(names);
        self.exec_body(st, body);
        self.unsettled.pop();
        (self.depth, self.fuel, self.stmt_pos, self.frames) = (depth, fuel, pos, frames);
    }

    /// 関数・メソッドの本体を照らす。`this` はメソッドの `self` のクラスの修飾名。
    pub(super) fn check_fn(&mut self, outer: &State, def: &Stmt, info: &Rc<FnInfo>, this: Option<&str>) {
        let Stmt::FnDef { body, params: written, .. } = def else { return };
        if self.quiet > 0 {
            return;
        }
        let mut st = self.enter_scope(outer, false);
        self.check_defaults(&st, written);
        let names = self.reach.unsettled(&info.module, body);
        let mut env = Env { module: Rc::clone(&info.module), ..Env::default() };
        self.declare_templates(&info.values, &mut env);
        for n in info.values.iter() {
            let v = env.values[n];
            let ty = self.info(v).ty.clone();
            st.declare(VarDecl { ty, ..VarDecl::new(n, false) }, v);
        }
        let mut params = Vec::with_capacity(info.params.len());
        for p in &info.params {
            let v = self.unknown();
            self.terms.label(v, || p.name.to_string());
            if &*p.name == "self" && !info.is_static {
                if let Some(c) = this {
                    self.instance_of(v, c);
                    env.values.extend(self.template_values(v));
                }
            }
            env.names.insert(Rc::clone(&p.name), v);
            params.push(v);
        }
        // 値の式はほかの仮引数を見る（`list[float]<|n|>`）ので、整数の仮引数を先に決める
        for pass in 0..2 {
            for (p, v) in info.params.iter().zip(&params) {
                let sized = p.ty.as_deref().is_some_and(Ty::has_values);
                if (pass == 0) == sized || p.variadic {
                    continue;
                }
                if let Some(t) = &p.ty {
                    let shape = self.shape_of(t, &env);
                    if shape.refined() {
                        self.info_mut(*v).shape = Some(Rc::new(shape));
                    }
                }
                if let Some(a) = &p.ann {
                    self.typed_by_ann(*v, a, &info.module);
                }
            }
        }
        if info.refined() {
            self.check_fn_decl(info, &env, def.position());
        }
        for c in &info.conds {
            let c = self.decl_cond(c, &env);
            st.assume(c);
        }
        // 書いた `__init__` の `self.N = 式`: 呼ぶ側は、`N` がこの式の値になることを照らしている（`construct`）
        for (n, e) in &info.sets {
            if let (Some(v), Some(want)) = (env.values.get(n).copied(), self.decl_value(e, &env)) {
                let (p, q, t) = (self.code_of(v), self.code_of(want), self.info(v).ty.clone());
                let same = self.terms.same(&p, &q, t.as_deref());
                st.assume(same);
            }
        }
        for (p, v) in info.params.iter().zip(&params) {
            // 長さは 0 以上（`<|N|>` の `N` は長さの記号そのものではないので、ここで足す）
            if let Some(len) = self.info(*v).len.clone() {
                st.assume(Cond::Ge(len));
            }
            if let Some(s) = self.info(*v).shape.clone().filter(|_| p.ty.as_deref().is_some_and(Ty::has_values)) {
                // 要素の中のリストの長さは、要素が無くても 0 以上であることを、呼ぶ側が示している（`check_inner_lengths`）
                let mut inner = Vec::new();
                s.inner_lengths(&mut inner);
                inner.into_iter().for_each(|n| st.assume(Cond::Ge(n)));
            }
            // インスタンスの、リストの長さになっている値テンプレートも。`__init__` の `self` はまだ組み立てている途中（`check_size_init`）
            if let Some(c) = self.info(*v).class.clone().filter(|_| !(info.name == "__init__" && &*p.name == "self")) {
                for n in c.sizes() {
                    if let Some(p) = self.info(*v).args.get(n).cloned() {
                        st.assume(Cond::Ge(p));
                    }
                }
            }
            let mut shape = p.ty.as_deref().filter(|t| t.refined()).and(self.info(*v).shape.clone());
            let name = if p.variadic { "local::args" } else { &*p.name };
            if &*p.name == "self" && self.info(*v).class.as_ref().is_some_and(|c| !c.values.is_empty()) {
                // `self` は付け替えられないので、値テンプレートは変わらない
                shape = shape.or_else(|| Some(Rc::new(self.describe(&st, *v))));
            }
            let mut decl = VarDecl { shape, ty: self.info(*v).ty.clone(), ..VarDecl::new(name, p.mutable) };
            if p.mutable {
                decl.open = names.open(name).max(Open::Contents);
                // 自動の `__init__` は引数を写すだけで、途中に利用者のコードは走らない
                decl.always = info.stores.is_none() && (names.always.contains(name) || self.reach.outer_implicit());
                decl.owner = Owner::Shared;
                decl.parts = match this {
                    Some(c) if name == "self" => self.tables.parts(&info.module, &InferredType::NamedInstance(c.to_string())),
                    _ => p.ann.as_deref().filter(|_| !p.variadic).and_then(|a| self.parts_of(Some(a), None)),
                };
            }
            st.declare(decl, *v);
        }
        self.declare_outside(&mut st, body, true);
        let ret = info.ret.as_deref().map(|t| self.shape_of(t, &env)).filter(Shape::refined).map(Rc::new);
        let outer_values = self.values.clone();
        self.values.extend(env.values);
        self.run_frame(&mut st, body, ret, names);
        self.values = outer_values;
    }

    /// 値テンプレートの宣言 `values` を、分からない値として `env` に足す（後の型は、前の値を使ってよい）。
    fn declare_templates(&mut self, values: &Values, env: &mut Env) {
        for (n, t) in values.with_tys() {
            self.check_template_type(n, t, &env.module);
            self.check_ann(&t.ty, Some(&t.span), &Place { env, params: &[], in_type: true, st: None }, false);
            let v = self.template_value(n, t, env);
            env.values.insert(n.clone(), v);
        }
    }

    pub(super) fn check_class(&mut self, st: &State, def: &Stmt, name: &str, body: &[Stmt]) {
        if self.quiet > 0 {
            return;
        }
        let qualified = super::super::sigs::qualify(&self.module, name);
        let Some(ci) = self.tables.classes.get(&qualified).cloned() else { return };
        if ci.decorated && ci.refined() {
            self.lost(name, "cannot be decorated with `@` (the decorator receives it as a plain class)", def.position());
        }
        self.check_fields(&ci, body);
        let outer = self.self_class.replace(Rc::clone(&ci));
        let mut nth: HashMap<&str, usize> = HashMap::new();
        for m in body {
            if let Stmt::GenDef { params, body, .. } = m {
                self.check_gen(st, params, body, Some(&qualified));
            }
            let Stmt::FnDef { name, .. } = m else { continue };
            let k = nth.entry(name.as_str()).or_default();
            let info = ci.methods.get(name).and_then(|ms| ms.get(*k)).cloned();
            *k += 1;
            if let Some(info) = info {
                self.stmt_pos = m.position().cloned().or(self.stmt_pos.take());
                let same = ci.methods.get(name).map_or(1, Vec::len);
                self.check_fn_uses(&info, same, has_decorators(m), m.position());
                self.check_method_uses(&ci, &info, m.position());
                if let Stmt::FnDef { body, .. } = m {
                    self.check_value_inits(&ci, &info, body, m.position());
                }
                self.check_fn(st, m, &info, Some(&qualified));
            }
        }
        self.self_class = outer;
    }

    /// フィールドの型の `<| |>`: クラスの値テンプレートと定数だけを使える。
    fn check_fields(&mut self, ci: &Rc<ClassInfo>, body: &[Stmt]) {
        let mut env = Env { module: Rc::clone(&ci.module), ..Env::default() };
        self.declare_templates(&ci.values, &mut env);
        for m in body {
            let Stmt::Field { name, .. } = m else { continue };
            if let Some(f) = ci.fields.get(name) {
                self.check_ann(&f.ty, m.position(), &Place { env: &env, params: &[], in_type: true, st: None }, matches!(f.kind, FieldKind::Mut));
            }
        }
    }

    /// 取り込んだモジュールの本体（1 回だけ）。モジュールの大域は、取り込む側から見えない。
    pub(super) fn check_module(&mut self, key: &str, body: &[Stmt]) {
        if key.is_empty() || body.is_empty() || !self.modules_done.insert(key.to_string()) {
            return;
        }
        let prev = self.reg.scopes.enter(key);
        let module = std::mem::replace(&mut self.module, Rc::from(key));
        self.run_module(body);
        self.module = module;
        self.reg.scopes.leave(prev);
    }

    /// モジュール（かメインのプログラム）の最上位を歩く。
    pub(in crate::type_check::refine) fn run_module(&mut self, body: &[Stmt]) {
        let mut nth: HashMap<&str, usize> = HashMap::new();
        for s in body {
            if let Stmt::FnDef { name, .. } = s {
                let k = nth.entry(name.as_str()).or_default();
                let info = self.tables.fns.get(&super::super::sigs::qualify(&self.module, name)).and_then(|fs| fs.get(*k));
                self.top_fns.extend(info.map(|i| (std::ptr::from_ref(s), Rc::clone(i))));
                *k += 1;
            }
        }
        let mut toplevel = HashMap::new();
        for s in body {
            if let Stmt::Let(name, ..) | Stmt::Const(name, ..) | Stmt::EnumDef { name, .. } = s {
                self.top_decls.insert(std::ptr::from_ref(s), super::super::sigs::qualify(&self.module, name));
            }
            let init = match s {
                Stmt::Let(_, _, e, _) | Stmt::Mut(_, _, e, _) => self.reach.type_of(e),
                _ => None,
            };
            crate::decl_names::each_declared_name(s, &mut |n, origin, ann| {
                toplevel.insert(n.to_string(), (origin, ann.cloned(), init.clone()));
            });
        }
        let outer = std::mem::replace(&mut self.toplevel, Rc::new(toplevel));
        let mut st = State::default();
        let names = self.reach.unsettled(&self.module, body);
        self.declare_outside(&mut st, body, false);
        self.run_frame(&mut st, body, None, names);
        self.toplevel = outer;
    }
}
