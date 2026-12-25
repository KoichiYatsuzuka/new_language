// type_check/refine/reach/targets.rs — 呼び先と、引数の使われ方。

use std::rc::Rc;

use super::{Event, Key, Reach, Target, Use, arg_exprs, builtin_value, callee_expr, decorators, field_inits, frames, inert, into_mut, mutating, pars, receiver, written_inits};
use super::super::effects::{MUTATING_BUILTINS, YIELDS, is_builtin};
use super::super::eval::{dotted, template_spelling};
use super::super::sigs::ClassInfo;
use crate::ast::{CallArg, DictEntry, Expr, SeqEntry, Stmt, UnaryOp};
use crate::expr_walk::{self, SubPart};
use crate::stmt_walk::{self, StmtPart};
use crate::type_check::names;
use crate::type_check::types::InferredType as T;

impl<'a> Reach<'a> {
    /// 式の型。リテラルには型検査の印が無いので、書き方から決める。
    pub(in crate::type_check::refine) fn type_of<'e>(&self, e: &'e Expr) -> Option<T> {
        let entries = |xs: &'e [SeqEntry]| -> Option<Vec<&'e Expr>> { xs.iter().map(|i| if let SeqEntry::Item(e) = i { Some(e) } else { None }).collect() };
        match e {
            Expr::Int(_) => Some(T::Int),
            Expr::Float(_) => Some(T::Float),
            Expr::Str(_) => Some(T::Str),
            Expr::Bool(_) => Some(T::Bool),
            Expr::None => Some(T::None),
            Expr::List(items, _) => self.type_of_all(entries(items)?).map(|t| T::ListOf(Box::new(t))),
            Expr::Set(items) => self.type_of_all(entries(items)?).map(|t| T::SetOf(Box::new(t))),
            Expr::Tuple(items) => entries(items)?.into_iter().map(|e| self.type_of(e)).collect::<Option<_>>().map(T::Tuple),
            Expr::Dict(items, _) => {
                let pair = |i: &'e DictEntry| if let DictEntry::Pair(k, v) = i { Some((k, v)) } else { None };
                let (keys, values): (Vec<_>, Vec<_>) = items.iter().map(pair).collect::<Option<Vec<_>>>()?.into_iter().unzip();
                Some(T::DictOf(Box::new(self.type_of_all(keys)?), Box::new(self.type_of_all(values)?)))
            }
            Expr::UnaryOp { operand, op: UnaryOp::Neg } => self.type_of(operand),
            e => self.type_at(e).cloned(),
        }
    }

    /// 式 `es` が全部同じ型なら、その型。
    fn type_of_all(&self, es: Vec<&Expr>) -> Option<T> {
        let mut types = es.into_iter().map(|e| self.type_of(e));
        let first = types.next()??;
        types.all(|t| t.as_ref() == Some(&first)).then_some(first)
    }

    pub(super) fn type_at(&self, e: &Expr) -> Option<&'a T> {
        self.ann.resolved_type(e.node_id().filter(|id| *id != 0)?).map(super::super::value::recorded).filter(|t| !matches!(t, T::Unresolved))
    }

    pub(super) fn target(&self, module: &str, func: &Expr) -> Target {
        match callee_expr(func) {
            f @ Expr::Ident { name, .. } => {
                let q = self.tables.resolve_in(module, name);
                if self.decorated.contains(&q) || self.decorated.contains(&self.tables.declared_name(module, name)) {
                    return Target::Value;
                }
                // 同じ名前の変数や入れ子の関数があると、どれを呼ぶのか決まらない
                let here = (module.to_string(), name.clone());
                let listed = self.tables.fns.contains_key(&q) || self.tables.classes.contains_key(&q);
                if self.fn_vars.contains(&here) || (listed && self.nested.contains(&here)) {
                    return self.value(f);
                }
                if let Some(fs) = self.tables.fns.get(&q) {
                    return Target::Fns(fs.clone(), false);
                }
                if let Some(c) = self.tables.classes.get(&q) {
                    return Target::Class(Rc::clone(c));
                }
                if self.builtin_class(&q) {
                    return Target::Builtin(name.clone());
                }
                match name {
                    n if self.effects.contains_key(&Key::Nested(n.clone())) => Target::Nested(n.clone()),
                    _ if self.tables.is_foreign(&q) => Target::Value,
                    n if is_builtin(n) => Target::Builtin(n.clone()),
                    _ => self.value(f),
                }
            }
            f @ (Expr::Attr { object, attr, .. } | Expr::TraitAccess { object, attr, .. }) => {
                if let Some(path) = dotted(object) {
                    let q = self.tables.resolve_in(module, &format!("{path}.{attr}"));
                    if self.decorated.contains(&q) {
                        return Target::Value;
                    }
                    if let Some(fs) = self.tables.fns.get(&q) {
                        return Target::Fns(fs.clone(), false);
                    }
                    if let Some(c) = self.tables.classes.get(&q) {
                        return Target::Class(Rc::clone(c));
                    }
                    if self.builtin_class(&q) {
                        return Target::Builtin(attr.clone());
                    }
                    if let Some(fs) = self.tables.class_in(module, &path).and_then(|c| c.methods.get(attr)) {
                        return Target::Fns(fs.clone(), false);
                    }
                    if matches!(self.type_at(object), Some(T::Namespace(..))) {
                        // モジュールの変数が持つ関数の値か、外部言語の関数
                        return if self.tables.is_foreign(&q) { Target::Value } else { self.value(f) };
                    }
                }
                let ty = self.type_at(object);
                if let Some(c) = ty.and_then(|t| self.class_of(t)) {
                    return c.methods.get(attr).map_or_else(|| self.value(f), |fs| Target::Fns(fs.clone(), true));
                }
                if ty.is_some_and(builtin_value) {
                    return Target::Method(attr.clone());
                }
                // 登録した関数を呼ぶ
                if matches!(ty, Some(T::NamedInstance(n)) if matches!(n.as_str(), "Signal" | "EventLoop" | "AsyncManager")) {
                    return Target::Value;
                }
                // 外部言語のオブジェクトかもしれない（trait は Arrow のクラスだけが実装する）。スタブの仮引数の `mut` は当てにならない
                if self.tables.foreign && !matches!(ty, Some(T::NamedInstance(n)) if self.reg.is_known_trait(n)) {
                    return Target::Value;
                }
                // trait・protocol・型の分からない受け手: 同じ名前のメソッドのどれか
                let fs: Vec<_> = self.tables.classes.values().filter_map(|c| c.methods.get(attr)).flatten().cloned().collect();
                match fs.is_empty() {
                    false => Target::Fns(fs, true),
                    true if super::super::effects::is_builtin_method(attr) => Target::Method(attr.clone()),
                    true => self.value(f),
                }
            }
            f @ Expr::TemplateInstantiate { base, type_args } => {
                let written = template_spelling(base, type_args);
                match (self.tables.fns_in(module, &written), self.tables.class_in(module, &written)) {
                    (Some(fs), _) => Target::Fns(fs.clone(), false),
                    (None, Some(c)) => Target::Class(Rc::clone(c)),
                    (None, None) => self.value(f),
                }
            }
            f => self.value(f),
        }
    }

    /// 作るときに利用者のコードが走らない型の名前か: 組み込みの例外・`dict`・`Ok` / `Err`・`enum`・組み込みの値の `new_type`。
    pub(super) fn builtin_class(&self, q: &str) -> bool {
        let mut root = q;
        while let Some(o) = self.reg.new_type_original(root).filter(|o| *o != root) {
            root = o;
        }
        let value = || T::from_ann(root).as_ref().is_some_and(builtin_value);
        names::is_builtin_exception(q) || matches!(q, "dict" | "Ok" | "Err") || self.reg.enum_members(q).is_some() || (root != q && value())
    }

    pub(super) fn class_of(&self, t: &T) -> Option<&'a Rc<ClassInfo>> {
        match t {
            T::NamedInstance(n) => self.tables.classes.get(&*crate::module_path::shown_type(n)),
            t @ T::GenericInstance { .. } => self.tables.classes.get(&*crate::module_path::shown_type(&t.to_string())),
            _ => None,
        }
    }

    /// 関数の値。`__call__` を持つインスタンスも。
    fn value(&self, func: &Expr) -> Target {
        let call = self.type_at(func).and_then(|t| self.class_of(t)).and_then(|c| c.methods.get("__call__"));
        call.map_or(Target::Value, |fs| Target::Fns(fs.clone(), true))
    }

    pub(super) fn uses(&self, t: &Target, func: &Expr, args: &[CallArg], f: &mut dyn FnMut(&Expr, Use)) {
        let recv = receiver(func);
        let mut f = |e: &Expr, u: Use| {
            if !self.type_at(e).is_some_and(inert) {
                f(e, u);
            }
        };
        match t {
            Target::Fns(fs, bound) => {
                for g in fs {
                    let key = Key::Fn(Rc::as_ptr(g));
                    let skip = usize::from(*bound && !g.is_static);
                    if skip == 1 && g.params.first().is_some_and(|p| p.mutable) {
                        f(recv, Use::Param(key.clone(), Some(0)));
                    }
                    into_mut(args, &pars(g), skip, &mut |e, i| f(e, Use::Param(key.clone(), i)));
                }
                // 型の分からない受け手は、組み込みの値かもしれない
                if let (true, Expr::Attr { attr, .. }, None) = (bound, callee_expr(func), self.type_at(recv)) {
                    if mutating(attr) {
                        f(recv, Use::Write);
                    }
                }
            }
            Target::Class(c) => {
                for g in written_inits(c) {
                    let key = Key::Fn(Rc::as_ptr(g));
                    into_mut(args, &pars(g), 1, &mut |e, i| f(e, Use::Param(key.clone(), i)));
                }
            }
            Target::Nested(n) => {
                let key = Key::Nested(n.clone());
                into_mut(args, &self.effects[&key].params, 0, &mut |e, i| f(e, Use::Param(key.clone(), i)));
            }
            Target::Builtin(n) if MUTATING_BUILTINS.contains(&n.as_str()) => {
                args.iter().flat_map(arg_exprs).for_each(|e| f(e, Use::Write));
            }
            Target::Builtin(_) => {}
            Target::Method(m) => {
                if mutating(m) {
                    f(recv, Use::Write);
                }
            }
            Target::Value => {
                if !matches!(callee_expr(func), Expr::Ident { .. }) {
                    f(recv, Use::Keep);
                }
                args.iter().flat_map(arg_exprs).for_each(|e| f(e, Use::Keep));
            }
        }
    }

    /// 1 つのフレームで起きることを、書いた順に渡す（入れ子の本体は含まない）。
    pub(super) fn events(&self, module: &str, body: &[Stmt], f: &mut dyn FnMut(Event)) {
        for s in body {
            match s {
                Stmt::Assign { name, .. } | Stmt::CompoundAssign { name, .. } | Stmt::Freeze(name, _) => f(Event::Assign(name)),
                Stmt::AttrAssign { target, .. } | Stmt::AttrCompoundAssign { target, .. } => f(Event::Store(target)),
                Stmt::LoopYield(..) => f(Event::Assign(YIELDS)),
                Stmt::Yield(e, _) => {
                    if !self.type_at(e).is_some_and(inert) {
                        f(Event::Use(e, Use::Keep));
                    }
                    f(Event::Pause);
                }
                Stmt::AsyncAssign { stmts, .. } => self.task_writes(module, stmts).iter().for_each(|n| f(Event::Assign(n))),
                _ => {}
            }
            for d in decorators(s) {
                self.events_of(module, d, f);
                f(Event::Call(self.target(module, d), d, &[]));
            }
            if self.stmt_runs_python(s) {
                f(Event::Python);
            }
            stmt_walk::each_subpart(s, &mut |p| match p {
                StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.events_of(module, e, f),
                StmtPart::Control(b) => self.events(module, b, f),
                StmtPart::TypeBody(b) => field_inits(b).for_each(|e| self.events_of(module, e, f)),
                StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::AsyncBody(_) => {}
                StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
                StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
            });
            if let Stmt::For { targets, iter, .. } = s {
                f(Event::LoopEnd(targets, iter));
            }
        }
    }

    pub(super) fn events_of(&self, module: &str, e: &Expr, f: &mut dyn FnMut(Event)) {
        if self.runs_python(e) {
            f(Event::Python);
        }
        match e {
            Expr::Call { func, args, .. } => {
                let t = self.target(module, func);
                self.uses(&t, func, args, &mut |e, u| f(Event::Use(e, u)));
                f(Event::Call(t, func, args));
                // 呼ぶだけの `x.m` は、値として読むのではない
                self.events_of(module, receiver(func), f);
                args.iter().flat_map(arg_exprs).for_each(|e| self.events_of(module, e, f));
                return;
            }
            Expr::Attr { object, attr, .. } if self.binds(object, attr) => f(Event::Use(object, Use::Keep)),
            _ => {}
        }
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => self.events_of(module, e, f),
            SubPart::Body(b) => self.events(module, b, f),
            SubPart::ForTarget(_) => {}
        });
        if let Expr::ForExpr { targets, iter, .. } = e {
            f(Event::LoopEnd(targets, iter));
        }
    }

    /// 入れ子の本体で起きることも含めたもの。
    pub(super) fn events_deep(&self, module: &str, body: &[Stmt], f: &mut dyn FnMut(Event)) {
        self.events(module, body, f);
        frames(body, &mut |inner| self.events_deep(module, inner.body, f));
    }

    /// `x.m` が、`x` を書き換えるメソッドを束縛した値か（呼ぶたびに `x` が変わる）。
    fn binds(&self, object: &Expr, attr: &str) -> bool {
        let writes = |c: &Rc<ClassInfo>| {
            c.methods.get(attr).is_some_and(|fs| fs.iter().any(|f| !f.is_static && f.params.first().is_some_and(|p| p.mutable)))
        };
        match self.type_at(object) {
            Some(t) if self.class_of(t).is_some() => self.class_of(t).is_some_and(writes),
            Some(t) if builtin_value(t) => mutating(attr),
            Some(t) if inert(t) => false,
            _ => mutating(attr) || self.tables.classes.values().any(writes),
        }
    }
}
