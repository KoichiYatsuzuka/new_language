// type_check/refine/flow/stmts.rs — 文を 1 つずつ歩く。

use std::rc::Rc;

use super::{Env, Flow, Frame, ProblemKind, is_sized_list};
use super::super::decl::Place;
use super::super::linear::{Cond, Poly};
use super::super::sigs::Parts;
use super::super::state::{Open, Owner, Slot, State, VarDecl};
use super::super::terms::ValueId;
use super::super::ty::Shape;
use super::super::value::Info;
use crate::ast::{BinOp, ExceptHandler, Expr, Stmt, TupleTarget};
use crate::decl_names::DeclOrigin;
use crate::token::Span;
use crate::type_check::types::InferredType;

impl<'a> Flow<'a> {
    pub(in crate::type_check::refine) fn exec_body(&mut self, st: &mut State, body: &[Stmt]) {
        for s in body {
            if st.dead {
                return;
            }
            self.exec(st, s);
        }
    }

    /// ブロックの本体（中で宣言した名前は、出たら消える）。
    fn exec_block(&mut self, st: &mut State, body: &[Stmt]) {
        let depth = st.slots.len();
        self.exec_body(st, body);
        st.leave(depth);
    }

    fn exec(&mut self, st: &mut State, s: &Stmt) {
        self.aside(|f| f.exec_one(st, s));
    }

    fn exec_one(&mut self, st: &mut State, s: &Stmt) {
        if self.quiet > 0 {
            self.fuel = self.fuel.saturating_sub(1);
        }
        if let Some(p) = s.position() {
            self.stmt_pos = Some(p.clone());
        }
        for d in super::super::reach::decorators(s) {
            self.eval(st, d);
            if self.reach.outer_call(&self.module, d, &[]) {
                self.outer_call(st);
            }
        }
        match s {
            Stmt::Expr(e, _) => {
                self.eval(st, e);
            }
            Stmt::Let(name, ann, e, _) | Stmt::Const(name, ann, e, _) => {
                let v = self.eval(st, e);
                self.bind(st, name, ann.as_deref(), v, false, e);
                if let Some(q) = self.top_decls.get(&std::ptr::from_ref(s)).cloned() {
                    self.define_global(st, q);
                }
            }
            Stmt::Mut(name, ann, e, _) => {
                let v = self.eval(st, e);
                self.bind(st, name, ann.as_deref(), v, true, e);
            }
            Stmt::LetTuple { targets, value, .. } => {
                let v = self.eval(st, value);
                for (i, t) in targets.iter().enumerate() {
                    let (name, mutable) = match t {
                        TupleTarget::Let(n) | TupleTarget::Bare(n) => (n, false),
                        TupleTarget::Mut(n) => (n, true),
                        TupleTarget::Wildcard => continue,
                    };
                    let e = self.elem_of(v, &Poly::constant(i as i128));
                    let e = if mutable { self.copy_of(e) } else { e };
                    self.terms.label(e, || name.clone());
                    let ty = self.info(e).ty.clone();
                    st.declare(VarDecl { ty, ..self.var(name, mutable) }, e);
                }
            }
            Stmt::Static(name, _, e, _) => {
                self.eval(st, e);
                let v = self.unknown();
                st.declare(VarDecl { open: Open::Rebound, always: true, owner: Owner::Outer, ..VarDecl::new(name, true) }, v);
            }
            Stmt::Assign { name, value, .. } => {
                let v = self.eval(st, value);
                self.assign_var(st, name, v, value.anchor_span(), None);
            }
            Stmt::CompoundAssign { name, op, value, .. } => {
                let cur = self.read_var(st, name);
                let v = self.eval(st, value);
                let r = self.binary(st, op, cur, v, None);
                let sized = st.find(name).is_some_and(|i| st.slots[i].decl.shape.as_deref().is_some_and(is_sized_list));
                match sized {
                    true => self.report(value.anchor_span(), ProblemKind::Resize { place: name.clone(), op: format!("{}=", op.as_str()) }),
                    false => self.assign_var(st, name, r, value.anchor_span(), Some(op)),
                }
            }
            Stmt::AttrAssign { target, value, .. } => {
                let v = self.eval(st, value);
                self.check_size_init(st, target, v, value.anchor_span().or(target.anchor_span()));
                self.write_place(st, target, v, value.anchor_span().or(target.anchor_span()));
            }
            Stmt::AttrCompoundAssign { target, op, value, .. } => {
                let cur = self.eval(st, target);
                let v = self.eval(st, value);
                let r = self.binary(st, op, cur, v, None);
                let sized = self.place_shape(st, target).as_ref().is_some_and(is_sized_list);
                match sized {
                    true => self.report(
                        target.anchor_span(),
                        ProblemKind::Resize { place: crate::dep_syntax::shown(target), op: format!("{}=", op.as_str()) },
                    ),
                    false => self.write_place(st, target, r, target.anchor_span()),
                }
            }
            Stmt::If { branches, else_body, .. } => self.exec_if(st, branches, else_body.as_deref()),
            Stmt::Match { subject, arms, .. } => self.exec_match(st, subject, arms),
            Stmt::While { cond, body, .. } => {
                self.exec_while(st, cond, body, false);
            }
            Stmt::For { targets, mut_targets, iter, body, .. } => {
                self.exec_for(st, targets, *mut_targets, iter, body, false);
            }
            Stmt::Block(body) => self.exec_block(st, body),
            Stmt::Return(e, _) => {
                let v = match e {
                    Some(e) => self.eval(st, e),
                    None => self.new_value(Info { is_none: true, ..Info::default() }),
                };
                let ret = self.frames.iter().rev().find_map(|f| match f {
                    Frame::Fn { ret } => Some(ret.clone()),
                    _ => None,
                });
                if let Some(Some(shape)) = ret {
                    let at = e.as_ref().and_then(Expr::anchor_span);
                    self.check_fits(st, v, &shape, at, "the return value");
                }
                st.dead = true;
            }
            Stmt::Raise { exc, .. } => {
                if let Some(e) = exc {
                    self.eval(st, e);
                }
                st.dead = true;
            }
            Stmt::Break(_) => self.jump(st, true),
            Stmt::Continue(_) => self.jump(st, false),
            Stmt::BlockReturn(e, _) => {
                let v = self.eval(st, e);
                let at = self.frames.iter().rposition(|f| matches!(f, Frame::Value { .. } | Frame::Fn { .. }));
                if let Some(Frame::Value { depth, outs }) = at.map(|i| &mut self.frames[i]) {
                    let mut out = st.clone();
                    out.leave(*depth);
                    outs.push((out, v));
                }
                st.dead = true;
            }
            Stmt::LoopYield(e, _) => {
                let v = self.eval(st, e);
                self.count_yield(st, v);
            }
            Stmt::Yield(e, _) => {
                self.eval(st, e);
                // 続きが走るまでの間に、使う側の文が走る
                self.outer_call(st);
            }
            Stmt::Freeze(name, _) => {
                if let Some(i) = st.find(name) {
                    let v = self.read_var(st, name);
                    let mut decl = (*st.slots[i].decl).clone();
                    (decl.mutable, decl.open, decl.always, decl.owner) = (false, Open::Never, false, Owner::Here);
                    st.slots[i] = Slot { decl: Rc::new(decl), val: v };
                }
            }
            Stmt::FnDef { name, .. } => self.define_fn(st, s, name),
            Stmt::Try { body, handlers, finally_body, .. } => self.exec_try(st, body, handlers, finally_body.as_deref()),
            // 別のスレッドで走る本体。`mut` は共有され、`let` は写される
            Stmt::AsyncAssign { stmts, .. } => {
                let inner = self.enter_scope(st, true);
                self.nested_body(inner, stmts);
                let names = self.reach.task_writes(&self.module, stmts);
                self.scramble(st, &names);
            }
            Stmt::GenDef { body, params, .. } => self.check_gen(st, params, body, None),
            Stmt::ClassDef { name, body, .. } => {
                super::super::reach::field_inits(body).for_each(|e| {
                    self.eval(st, e);
                });
                self.check_class(st, s, name, body);
            }
            Stmt::TraitDef { name, body, .. } | Stmt::ProtocolDef { name, body, .. } => {
                super::super::reach::field_inits(body).for_each(|e| {
                    self.eval(st, e);
                });
                self.check_iface(st, name, body);
            }
            Stmt::Import { module, body, bind, .. } => {
                self.check_module(&module.join("."), body);
                if let Some(b) = bind {
                    self.declare_module(st, &b.name);
                }
            }
            Stmt::FromImport { module, body, names, .. } => {
                self.check_module(&module.join("."), body);
                for (orig, alias) in names {
                    self.declare_imported(st, alias.as_ref().unwrap_or(orig));
                }
            }
            // 式だけを持つ文
            Stmt::EventSubscribe { source, handler, .. } | Stmt::EventUnsubscribe { source, handler, .. } => {
                self.eval(st, source);
                self.eval(st, handler);
            }
            Stmt::DebugLet(_, e) => {
                self.eval(st, e);
            }
            // 関数・ブロックの中の enum のメンバーは、最上位の同じ名前のものとは別の値
            Stmt::EnumDef { name, .. } if !self.top_decls.contains_key(&std::ptr::from_ref(s)) => self.declare_unknown(st, name),
            Stmt::EnumDef { .. } | Stmt::NewTypeDef { .. } => {}
            // クラスの本体のフィールドは `check_class` が見る
            Stmt::Field { .. } | Stmt::Pass | Stmt::BreakPoint { .. } => {}
            // 展開の後には残らない
            Stmt::MetaFnDef { .. } | Stmt::Quote(_) | Stmt::MetaDecorated { .. } => {}
            Stmt::TagDef { name, span, .. } => {
                let bad = self.tables.tag_in(&self.module, name).and_then(|(_, t)| self.tables.tag_test(t).err());
                if let Some(why) = bad {
                    self.report(Some(span), ProblemKind::BadTag { tag: name.clone(), why });
                }
            }
        }
        if self.reach.stmt_runs_python(s) {
            self.outer_call(st);
        }
    }

    /// 関数の定義。
    fn define_fn(&mut self, st: &mut State, s: &Stmt, name: &str) {
        // 最上位の関数は表にある（変数にしない。オーバーロードと、後ろで定義した関数の呼び出しも表で引く）
        if let Some(info) = self.top_fns.get(&std::ptr::from_ref(s)).cloned() {
            let same = self.tables.fns.get(&super::super::sigs::qualify(&self.module, &info.name)).map_or(1, Vec::len);
            self.check_fn_uses(&info, same, has_decorators(s), s.position());
            return self.check_fn(st, s, &info, None);
        }
        let mut info = self.tables.fn_info(s, &self.module.clone(), None);
        info.nested = true;
        let info = Rc::new(info);
        let same = st.find(name).is_some_and(|i| st.slots[i].decl.func.is_some());
        self.check_fn_uses(&info, 1 + usize::from(same), has_decorators(s), s.position());
        let v = self.unknown();
        st.declare(VarDecl { func: Some(Rc::clone(&info)), ..VarDecl::new(name, false) }, v);
        self.check_fn(st, s, &info, None);
    }

    /// `try`: 本体・`except`・`finally`。
    fn exec_try(&mut self, st: &mut State, body: &[Stmt], handlers: &[ExceptHandler], finally_body: Option<&[Stmt]>) {
        // 本体の途中のどこからでも `except` へ来るので、本体が触る変数は何も分からないとみなす
        let mut at_raise = st.clone();
        let names = self.reach.writes(&self.module, body, None);
        let touched = self.touched(st, &names);
        self.forget(&mut at_raise, &touched);
        self.exec_block(st, body);
        let depth = at_raise.slots.len();
        let mut outs = vec![std::mem::take(st)];
        for h in handlers {
            let mut s = at_raise.clone();
            if let Some(name) = &h.name {
                let v = self.unknown();
                s.declare(VarDecl::new(name, h.name_mut), v);
            }
            self.exec_body(&mut s, &h.body);
            s.leave(depth);
            outs.push(s);
        }
        let mut out = self.join_all(outs);
        if let Some(f) = finally_body {
            if out.dead {
                // `return` / `raise` で出るときも `finally` は走る
                self.exec_block(&mut at_raise, f);
            } else {
                self.exec_block(&mut out, f);
            }
        }
        *st = out;
    }

    /// 最上位の `let` / `const` を束縛した: ほかの関数の型から見える大域の値（[`Flow::global_value`]）にする。
    fn define_global(&mut self, st: &mut State, q: String) {
        let Some(v) = st.slots.last().map(|s| s.val) else { return };
        let Some(g) = self.globals.get(&q).copied() else {
            self.globals.insert(q, v);
            return;
        };
        // 前のほうの関数がもう読んでいた
        let (p, r, t) = (self.code_of(g), self.code_of(v), self.info(g).ty.clone());
        let same = self.terms.same(&p, &r, t.as_deref());
        st.assume(same);
    }

    /// 型に `<| |>` を書いた、モジュールの最上位の変数 `q`（修飾名）の宣言の形。
    pub(in crate::type_check::refine) fn global_shape(&mut self, q: &str) -> Option<Shape> {
        let (module, ty) = self.tables.globals.get(q).cloned()?;
        Some(self.shape_of(&ty, &Env { module, ..Env::default() }))
    }

    /// `from m import name` が束縛する変数。表に載っている関数・クラスは、表から引く（変数にすると見えなくなる）。
    fn declare_imported(&mut self, st: &mut State, name: &str) {
        let known = self.reg.resolve(name);
        let named = self.tables.fns.contains_key(&*known) || self.tables.classes.contains_key(&*known) || self.tables.enums.contains_key(&*known);
        if named || st.find(name).is_some() {
            return;
        }
        let q = self.tables.resolve_in(&self.module, name);
        if self.reg.scopes.is_module(&q) {
            return self.declare_module(st, name);
        }
        // `let` / `const` の中身は、取り込んだ先からも書き換えられない
        if self.tables.consts.contains_key(&q) || self.tables.fixed.contains_key(&q) {
            if let Some(v) = self.global_value(&q) {
                let (ty, shape) = (self.info(v).ty.clone(), self.info(v).shape.clone().filter(|s| s.refined()));
                st.declare(VarDecl { ty, shape, ..VarDecl::new(name, false) }, v);
                return;
            }
        }
        let shape = self.global_shape(&q).map(Rc::new);
        // 中身は、取り込んだ先の関数が書き換えうる
        let open = Open::Contents;
        let always = self.reach.outer_implicit();
        let v = self.new_value(Info { shape: shape.clone(), ..Info::default() });
        self.terms.label(v, || name.to_string());
        st.declare(VarDecl { open, always, owner: Owner::Shared, shape, ..VarDecl::new(name, false) }, v);
    }

    /// 本体 `body` が読む、まだ宣言されていない外側の変数: 取り込んだモジュールの変数（`m.x`）と、`later` なら関数の定義より後ろで
    /// 宣言した大域。読むたびに別の値にしないために、本体の頭で宣言しておく。
    pub(super) fn declare_outside(&mut self, st: &mut State, body: &[Stmt], later: bool) {
        let mut names: Vec<String> = Vec::new();
        let mut vars: Vec<(String, String)> = Vec::new();
        super::super::reach::each_expr(body, &mut |e| match e {
            Expr::Ident { name, .. } if later && self.toplevel.contains_key(name) && !names.contains(name) => names.push(name.clone()),
            Expr::Attr { object, attr, .. } => {
                let Some(path) = super::super::eval::dotted(object) else { return };
                let Some(q) = self.module_member(object, attr) else { return };
                let t = self.tables;
                let fixed = t.fns.contains_key(&q) || t.classes.contains_key(&q) || t.consts.contains_key(&q) || t.fixed.contains_key(&q) || t.enums.contains_key(&q);
                if !fixed {
                    let root = path.split('.').next().unwrap_or_default().to_string();
                    if !vars.contains(&(q.clone(), root.clone())) {
                        vars.push((q, root));
                    }
                }
            }
            _ => {}
        });
        for name in names {
            let q = super::super::sigs::qualify(&self.module, &name);
            if st.find(&name).is_some() || self.tables.consts.contains_key(&q) || self.tables.fixed.contains_key(&q) {
                continue;
            }
            let (origin, ann, init) = self.toplevel[&name].clone();
            let mutable = match origin {
                DeclOrigin::Mut | DeclOrigin::TupleMut => true,
                DeclOrigin::Let | DeclOrigin::TupleLet => false,
                DeclOrigin::FromImport => {
                    self.declare_imported(st, &name);
                    continue;
                }
                _ => continue,
            };
            let shape = self.global_shape(&q).map(Rc::new);
            let v = self.new_value(Info { shape: shape.clone(), ..Info::default() });
            self.terms.label(v, || name.clone());
            let parts = self.parts_of(ann.as_deref(), init.as_ref());
            let module = Rc::clone(&self.module);
            match (ann, init) {
                (Some(a), _) => self.typed_by_ann(v, &a, &module),
                (None, Some(t)) => {
                    self.info_mut(v).ty = Some(Rc::new(t.clone()));
                    self.typed(v, &t);
                }
                (None, None) => {}
            }
            let mut decl = VarDecl { shape, parts, ty: self.info(v).ty.clone(), ..VarDecl::new(&name, mutable) };
            if mutable {
                (decl.open, decl.owner, decl.always) = (Open::Rebound, Owner::Outer, self.reach.outer_implicit());
            }
            st.declare(decl, v);
        }
        for (q, root) in vars {
            if let Some(i) = st.find(&q) {
                let mut decl = (*st.slots[i].decl).clone();
                let mut via = decl.via.as_deref().cloned().unwrap_or_default();
                if !via.contains(&root) {
                    via.push(root);
                    decl.via = Some(Rc::new(via));
                    st.slots[i].decl = Rc::new(decl);
                }
                continue;
            }
            let shape = self.global_shape(&q).map(Rc::new);
            let v = self.new_value(Info { shape: shape.clone(), ..Info::default() });
            self.terms.label(v, || q.clone());
            let (open, always, owner, via) = (Open::Rebound, self.reach.outer_implicit(), Owner::Shared, Some(Rc::new(vec![root])));
            st.declare(VarDecl { open, always, owner, via, shape, ..VarDecl::new(&q, true) }, v);
        }
    }

    fn declare_module(&mut self, st: &mut State, name: &str) {
        if st.find(name).is_none() {
            let v = self.unknown();
            st.declare(VarDecl { module: true, ..VarDecl::new(name, false) }, v);
        }
    }

    fn declare_unknown(&mut self, st: &mut State, name: &str) {
        if st.find(name).is_none() {
            let v = self.unknown();
            st.declare(VarDecl::new(name, false), v);
        }
    }

    /// 注釈 `ann`（無ければ初期値の型）の値から届くものの種類。
    pub(super) fn parts_of(&self, ann: Option<&str>, init: Option<&InferredType>) -> Option<Rc<Parts>> {
        match ann {
            Some(a) => self.tables.parts(&self.module, &InferredType::from_ann(&self.tables.core_ann(&self.module, a))?),
            None => self.tables.parts(&self.module, init?),
        }
    }

    /// `let` / `mut` / `const` の束縛。
    fn bind(&mut self, st: &mut State, name: &str, ann: Option<&str>, v: ValueId, mutable: bool, e: &Expr) {
        let mut decl = self.var(name, mutable);
        if mutable {
            decl.parts = self.parts_of(ann, self.reach.type_of(e).as_ref());
        }
        let module = Rc::clone(&self.module);
        if let Some(a) = ann {
            if let Some(ty) = self.tables.refined_ty(&module, a) {
                let env = self.local_env(st, false);
                self.check_ann(&ty, None, &Place { env: &env, params: &[], in_type: true, st: Some(st) }, mutable);
                let shape = self.shape_of(&ty, &env);
                self.check_fits(st, v, &shape, e.anchor_span(), &format!("`{name}`"));
                decl.shape = Some(Rc::new(shape));
            }
        }
        let v = if mutable { self.copy_of(v) } else { v };
        if let Some(a) = ann {
            if let Some(s) = decl.shape.clone() {
                self.declare_shape(v, &s);
            }
            self.typed_by_ann(v, a, &module);
        }
        decl.ty = match ann {
            Some(a) => self.type_in(a, &module),
            None => self.reach.type_of(e).map(Rc::new).or_else(|| self.type_of_value(v)),
        };
        self.terms.label(v, || name.to_string());
        st.declare(decl, v);
    }

    /// `name = v`（複合代入の結果も）。
    fn assign_var(&mut self, st: &mut State, name: &str, v: ValueId, at: Option<&Span>, _op: Option<&BinOp>) {
        let Some(i) = st.find(name) else { return };
        if let Some(shape) = st.slots[i].decl.shape.clone() {
            self.check_fits(st, v, &shape, at, &format!("`{name}`"));
        }
        let v = self.copy_of(v);
        self.apply_declared(st, i, v);
        st.slots[i].val = v;
    }

    pub(in crate::type_check::refine) fn exec_if(&mut self, st: &mut State, branches: &[(Expr, Vec<Stmt>)], else_body: Option<&[Stmt]>) {
        let depth = st.slots.len();
        let mut cur = std::mem::take(st);
        let mut outs = Vec::with_capacity(branches.len() + 1);
        for (cond, body) in branches {
            let c = self.truth(&mut cur, cond);
            let mut then = cur.clone();
            then.assume(c.clone());
            self.exec_body(&mut then, body);
            then.leave(depth);
            outs.push(then);
            cur.assume(c.negate());
        }
        if let Some(body) = else_body {
            self.exec_body(&mut cur, body);
            cur.leave(depth);
        }
        outs.push(cur);
        *st = self.join_all(outs);
    }

    /// 条件の式を評価して、その真偽。
    pub(in crate::type_check::refine) fn truth(&mut self, st: &mut State, cond: &Expr) -> Cond {
        self.aside(|f| {
            let v = f.eval(st, cond);
            f.info(v).cond.clone().unwrap_or(Cond::Opaque)
        })
    }

    pub(in crate::type_check::refine) fn exec_match(&mut self, st: &mut State, subject: &Expr, arms: &[crate::ast::MatchArm]) {
        use crate::ast::MatchPattern;
        let depth = st.slots.len();
        let subj = self.eval(st, subject);
        // `case` の比較は、Python のものなら `__eq__` を呼ぶ
        let python = self.reach.maybe_python(subject);
        let mut cur = std::mem::take(st);
        let mut outs = Vec::with_capacity(arms.len() + 1);
        for arm in arms {
            let c = match &arm.pattern {
                // `case _:` は残り全部
                MatchPattern::Case(Expr::Ident { name, .. }) if name == "_" => Cond::True,
                MatchPattern::Case(p) => {
                    let v = self.eval(&mut cur, p);
                    if python {
                        self.outer_call(&mut cur);
                    }
                    let (ta, tb) = (self.type_at(subject), self.type_at(p));
                    let same = if python { None } else { self.compared(&BinOp::Eq, subj, v, ta, tb) };
                    same.unwrap_or(Cond::Opaque)
                }
                MatchPattern::IsType(t) => self.is_type(&cur, subj, t, self.type_at(subject)),
            };
            let mut then = cur.clone();
            then.assume(c.clone());
            self.exec_body(&mut then, &arm.body);
            then.leave(depth);
            outs.push(then);
            if matches!(c, Cond::True) {
                cur.dead = true;
                break;
            }
            cur.assume(c.negate());
        }
        outs.push(cur);
        *st = self.join_all(outs);
    }

    /// `break` / `continue`。
    fn jump(&mut self, st: &mut State, is_break: bool) {
        let at = self.frames.iter().rposition(|f| matches!(f, Frame::Loop { .. } | Frame::Fn { .. }));
        if let Some(Frame::Loop { depth, breaks, continues, .. }) = at.map(|i| &mut self.frames[i]) {
            let mut out = st.clone();
            out.leave(*depth);
            if is_break { breaks.push(out) } else { continues.push(out) }
        }
        st.dead = true;
    }
}

/// 枝だけで成り立つ条件（多すぎれば、新しい値についての等式だけを残す）。
pub(super) fn branch_facts(mut only: Vec<Cond>, eqs: Vec<Cond>) -> Cond {
    if only.len() > 12 {
        only.clear();
    }
    only.extend(eqs);
    Cond::And(only)
}

/// 関数の定義に `@装飾子` が付いているか。
pub(super) fn has_decorators(def: &Stmt) -> bool {
    matches!(def, Stmt::FnDef { decorators, .. } if !decorators.is_empty())
}
