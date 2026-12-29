// type_check/refine/calls.rs — 呼び出し: 値テンプレートを決め、仮引数の型と前提条件を照らし、結果の型を付ける（dependent_types_plan.md の
// D-4〜D-10）。
//
// 呼び先は 5 種類: 組み込みの関数・組み込みの値のメソッド・表にある関数（最上位・入れ子）・クラス（コンストラクタ）・メソッド。
// どれでもない（関数の値・外部言語）なら、引数の中身が書き換えられたかもしれないとみなす。

mod builtins;
mod implements;
mod solve;
mod writes;

use std::rc::Rc;

use super::breaks::Breaks;
use super::effects::{is_builtin, root_name};
use super::decl::Place;
use super::eval::{dotted, template_spelling};
use crate::dep_syntax::shown as text;
use super::flow::{is_sized_list, Env, Flow, ProblemKind};
use super::linear::{Cond, Poly};
use super::sigs::{ClassInfo, FnInfo, Hidden, Values};
use super::state::State;
use super::terms::{Term, ValueId};
use super::ty::{Shape, Touch, Ty};
use super::value::{Info, Kind};
use crate::ast::{BinOp, CallArg, DepExpr, Expr};
use crate::expr_walk::{self, SubPart};
use crate::token::Span;
use crate::type_check::errors::{CallError, TypeErrorKind};
use crate::type_check::types::InferredType;

/// 評価した引数。
pub(super) struct Arg<'e> {
    /// 名前つき引数の名前
    pub(super) name: Option<&'e str>,
    pub(super) expr: &'e Expr,
    pub(super) val: ValueId,
    /// `*xs` / `**d` / `... = ..`: どの仮引数に入るか分からない
    pub(super) loose: bool,
}

impl<'e> Arg<'e> {
    /// 位置で渡した引数。
    pub(super) fn plain(expr: &'e Expr, val: ValueId) -> Self {
        Arg { name: None, expr, val, loose: false }
    }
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
        // `dot<|3|>(..)`: 値テンプレートの明示
        let (func, given) = match func.as_ref() {
            Expr::Dep(d) => match &**d {
                DepExpr::ValueArgs { base, values } => (base, &values[..]),
                DepExpr::Assume { .. } => (&**func, &[][..]),
            },
            f => (f, &[][..]),
        };
        let explicit = self.explicit_values(st, given);
        let mut callee = match self.callee(st, func) {
            // 走るのは、装飾子の返したもの
            Callee::Fns(fs, _) if fs.iter().any(|f| f.decorated) => Callee::Unknown,
            Callee::Class(c) if c.decorated => Callee::Unknown,
            c => c,
        };
        let names_classes = matches!(&callee, Callee::Builtin(n) if n == "isinstance" || n == "issubclass");
        let given_args = args;
        let args = self.eval_args(st, args, names_classes);
        let at = e.anchor_span();
        self.check_explicit(&callee, given, at);
        let recv = match func {
            Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => Some(object.as_ref()),
            _ => None,
        };
        // 引数の式がレシーバを書き換えていたら（`xs.append(xs.pop())`）、書き換えた後のものが呼ばれる
        if let (Callee::Method(v, _) | Callee::Fns(_, Some(v)), Some(o)) = (&mut callee, recv) {
            *v = self.settled(st, o, *v);
        }
        let before = self.vals.len();
        let result = match callee {
            Callee::Builtin(name) => {
                let r = self.builtin(st, &name, &args);
                self.keyed_builtin(st, e, &name, None, &args, r, before)
            }
            Callee::Method(v, name) => {
                let r = self.value_method(st, recv, v, &name, &args, at);
                self.keyed_builtin(st, e, &name, recv.map(|o| (o, v)), &args, r, before)
            }
            Callee::Class(c) => self.construct(st, &c, &explicit, &args, at),
            Callee::Fns(fs, this) => self.call_known(st, &fs, this, recv, &explicit, &args, at),
            Callee::Unknown => {
                let makes = self.type_at(e).is_some_and(|t| matches!(t, InferredType::IteratorOf(_)));
                self.undecided(|| match makes {
                    true => format!("`{}` makes a generator, which gives its values only once", text(func)),
                    false => format!("which function `{}` runs is not known", text(func)),
                });
                self.check_class_value_call(func, at);
                let mut written: Vec<*const Expr> = Vec::new();
                self.reach.written_args(&self.module, func, given_args, &mut |e| written.push(std::ptr::from_ref(e)));
                let is_written = |e: &Expr| written.contains(&std::ptr::from_ref(e));
                for a in args.iter().filter(|a| is_written(a.expr)) {
                    if let Some(b) = self.breakable_place(st, a.expr) {
                        self.report(a.expr.anchor_span().or(at), b.problem("passing it to a function value".to_string()));
                    }
                    self.clobber(st, a.expr, a.val, Touch::ALL, None);
                }
                if let Some(o) = recv.filter(|o| is_written(o)) {
                    if let (Some(b), Expr::Attr { attr, .. }) = (self.breakable_place(st, o), func) {
                        self.report(at, b.problem(format!("calling `{attr}`, whose effect is not known")));
                    }
                    let v = self.peek(st, o).unwrap_or_else(|| self.unknown());
                    self.clobber(st, o, v, Touch::ALL, None);
                }
                self.unknown()
            }
        };
        if self.reach.outer_call(&self.module, func, given_args) {
            self.outer_call(st);
        }
        result
    }

    /// 明示した値テンプレート `<|3, n + 1|>` の値。計算できないものは報告して、決まらないままの記号にする。
    fn explicit_values(&mut self, st: &State, given: &[Expr]) -> Vec<ValueId> {
        if given.is_empty() {
            return Vec::new();
        }
        let env = self.local_env(st, true);
        let place = Place { env: &env, params: &[], in_type: false, st: Some(st) };
        given
            .iter()
            .map(|e| {
                self.check_value_decl(e, &place);
                self.decl_value(e, &env).unwrap_or_else(|| self.unknown())
            })
            .collect()
    }

    /// 明示した値テンプレートの個数。
    fn check_explicit(&mut self, callee: &Callee, given: &[Expr], at: Option<&Span>) {
        if given.is_empty() {
            return;
        }
        let (name, want) = match callee {
            Callee::Fns(fs, _) => (fs[0].shown.clone(), fs[0].values.len()),
            Callee::Class(c) => (c.name.to_string(), c.values.len()),
            Callee::Builtin(n) | Callee::Method(_, n) => (n.clone(), 0),
            Callee::Unknown => ("this call".to_string(), 0),
        };
        if want != given.len() {
            let why = match want {
                0 => "it declares no value template".to_string(),
                n => format!("it takes {n} value template(s), got {}", given.len()),
            };
            self.report(at, ProblemKind::BadPlace { ty: name, why });
        }
    }

    /// 呼ぶクラスが値で決まる呼び出し（`type(m)(..)`・`fn g(let c: type)` の `c(..)`）。値テンプレート・前提条件を持つクラスかもしれないなら、
    /// 照らせない。
    fn check_class_value_call(&mut self, func: &Expr, at: Option<&Span>) {
        use crate::type_check::types::InferredType as T;
        let class = match self.type_at(func) {
            Some(T::TypeValOf(t)) => match t.as_ref() {
                T::NamedInstance(n) => self.class_named(n).map_or_else(|| self.refined_implementer(n), |c| c.construction_refined().then(|| c.name.to_string())),
                _ => None,
            },
            // `getattr` が返すものは、読む所（`check_getattr`）と実行時に照らす
            Some(T::Any) if matches!(func, Expr::Call { func, .. } if matches!(&**func, Expr::Ident { name, .. } if name == "getattr")) => None,
            Some(T::TypeVal | T::Any) => self.refined_implementer("object"),
            _ => None,
        };
        if let Some(c) = class {
            let what = format!("a call to a class value, which may be `{c}` (it has value templates or a precondition)");
            self.report(at, ProblemKind::Unproven { what, got: "the class is only known at run time".to_string() });
        }
    }

    /// trait `t`（`object` なら何でも）を実装する、値テンプレート・前提条件を持つクラス。
    fn refined_implementer(&self, t: &str) -> Option<String> {
        let t = self.reg.resolve(t);
        let implements = |c: &ClassInfo| {
            *t == *"object" || self.reg.class_bases(&c.name).is_some_and(|bs| bs.iter().any(|b| *self.reg.resolve(b.split('[').next().unwrap_or(b)) == *t))
        };
        let mut hits: Vec<&str> =
            self.tables.classes.values().filter(|c| c.construction_refined() && implements(c)).map(|c| &*c.name).collect();
        hits.sort_unstable();
        hits.first().map(|n| n.to_string())
    }

    /// `names_classes`: クラスの名前を比べるだけの関数（`isinstance`）の引数。
    fn eval_args<'e>(&mut self, st: &mut State, args: &'e [CallArg], names_classes: bool) -> Vec<Arg<'e>> {
        let mut out = Vec::with_capacity(args.len());
        for a in args {
            let (name, loose, exprs) = match a {
                CallArg::Positional(e) => (None, false, std::slice::from_ref(e)),
                CallArg::Keyword { name, value } => (Some(name.as_str()), false, std::slice::from_ref(value)),
                CallArg::Spread(e) | CallArg::KwSpread(e) | CallArg::VariadicSpread(e) => (None, true, std::slice::from_ref(e)),
                CallArg::Variadic(es) => (None, true, &es[..]),
            };
            for expr in exprs {
                let val = if names_classes { self.eval_class_operand(st, expr) } else { self.eval(st, expr) };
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
        let stable = root_name(e).and_then(|n| st.find(n)).is_some_and(|i| !st.slots[i].decl.always);
        match stable.then(|| self.peek(st, e)).flatten() {
            Some(now) if now != v => self.havoc(v, Touch::ALL),
            _ => v,
        }
    }

    /// クラスの値の式（`cls`・`type(x)`・`let c: type[A]` の `c`）が表すクラス。クラスはほかのクラスを継げないので、1 つに決まる。
    /// `type[T]`（`T` は trait）なら trait（どの実装のものも、その宣言の代わりになる）。
    pub(super) fn class_value(&self, e: &Expr) -> Option<Rc<ClassInfo>> {
        match self.type_at(e)? {
            InferredType::TypeValOf(t) => match t.as_ref() {
                InferredType::SelfType => self.self_class.clone(),
                t => self.info_of(t),
            },
            _ => None,
        }
    }

    /// クラス `c` を通した呼び出し `C.make(..)`（静的メソッド・クラスメソッド）。
    fn class_member(&mut self, c: &ClassInfo, name: &str) -> Callee {
        let Some(fs) = c.methods.get(name).cloned() else { return Callee::Unknown };
        // クラスメソッドの最初の仮引数はクラス
        let class = fs.iter().any(|f| f.is_class_method).then(|| self.unknown());
        Callee::Fns(fs, class)
    }

    fn callee(&mut self, st: &mut State, func: &Expr) -> Callee {
        match func {
            Expr::Ident { name, .. } => {
                // `cls(..)`
                if matches!(self.type_at(func), Some(InferredType::TypeValOf(t)) if **t == InferredType::SelfType) {
                    return self.self_class.clone().map_or(Callee::Unknown, Callee::Class);
                }
                if let Some(i) = st.find(name) {
                    if let Some(f) = &st.slots[i].decl.func {
                        return Callee::Fns(vec![Rc::clone(f)], None);
                    }
                    let v = self.eval(st, func);
                    return self.callable_value(v, func.anchor_span());
                }
                if name == "Self" {
                    return self.self_class.clone().map_or(Callee::Unknown, Callee::Class);
                }
                let q = self.reg.resolve(name);
                if let Some(fs) = self.tables.fns.get(&*q) {
                    return Callee::Fns(fs.clone(), None);
                }
                match self.class_in(name, &self.module) {
                    Some(c) => Callee::Class(c),
                    None if is_builtin(name) => Callee::Builtin(name.clone()),
                    None => Callee::Unknown,
                }
            }
            Expr::Attr { object, attr, .. } => {
                // `m.f(..)`・`m.C(..)`
                if let Some(q) = self.module_member(object, attr) {
                    if let Some(fs) = self.tables.fns.get(&q) {
                        return Callee::Fns(fs.clone(), None);
                    }
                    return self.tables.classes.get(&q).map_or(Callee::Unknown, |c| Callee::Class(Rc::clone(c)));
                }
                if let Some(path) = dotted(object) {
                    // `C.make(..)`・`T.make(..)`（静的メソッド・クラスメソッド）
                    if st.find(path.split('.').next().unwrap_or_default()).is_none() {
                        if let Some(c) = self.info_in(&path, &self.module) {
                            return self.class_member(&c, attr);
                        }
                    }
                }
                let v = self.eval(st, object);
                let info = self.info(v);
                if let Some(c) = &info.class {
                    return match c.methods.get(attr) {
                        Some(fs) => Callee::Fns(fs.clone(), Some(v)),
                        // フィールドの値を呼ぶ
                        None => self.field_of(v, attr).map_or(Callee::Unknown, |f| self.callable_value(f, func.anchor_span())),
                    };
                }
                if info.kind != Kind::Unknown || info.int.is_some() {
                    return Callee::Method(v, attr.clone());
                }
                if let Some(c) = self.class_value(object) {
                    return self.class_member(&c, attr);
                }
                self.check_any_class(object, attr, func.anchor_span());
                self.check_untyped(v, attr, func.anchor_span());
                Callee::Unknown
            }
            // `x::T.m(..)`: 走るのは、T の本体の写し（`T::m`）か、T の仮想メソッドの実装
            Expr::TraitAccess { object, trait_name, attr, .. } => {
                let v = self.eval(st, object);
                let of = self.tables.iface_in(&self.module, trait_name).and_then(|t| t.methods.get(attr).cloned());
                let own = self.info(v).class.as_ref().filter(|c| c.iface.is_none());
                let own = own.and_then(|c| c.methods.get(&crate::trait_home::member_key(trait_name, attr)).or_else(|| of.as_ref().and(c.methods.get(attr))).cloned());
                own.or(of).map_or(Callee::Unknown, |fs| Callee::Fns(fs, Some(v)))
            }
            // `Box[int](..)`・`last[int](..)`: 具体化したクラスと関数
            Expr::TemplateInstantiate { base, type_args } => {
                let written = template_spelling(base, type_args);
                match self.tables.fns_in(&self.module, &written) {
                    Some(fs) => Callee::Fns(fs.clone(), None),
                    // テンプレートの定義の中の `Box[T]` は、テンプレートそのもの
                    None => self.class_in(&written, &self.module).map_or(Callee::Unknown, Callee::Class),
                }
            }
            f => {
                let v = self.eval(st, f);
                self.callable_value(v, func.anchor_span())
            }
        }
    }

    /// 値を呼ぶ（`__call__` を持つインスタンス）。
    fn callable_value(&mut self, v: ValueId, at: Option<&Span>) -> Callee {
        match self.info(v).class.as_ref().and_then(|c| c.methods.get("__call__")) {
            Some(fs) => Callee::Fns(fs.clone(), Some(v)),
            None => {
                self.check_untyped(v, "__call__", at);
                Callee::Unknown
            }
        }
    }

    /// 型の分からない値のメンバー `name` を使っている。呼ぶ側が示すもののある `name` を持つクラスがあれば、そのクラスの値かもしれない
    /// ので照らせない。黙って通さず、型を書かせる。
    pub(super) fn check_untyped(&mut self, v: ValueId, name: &str, at: Option<&Span>) {
        let i = self.info(v);
        if i.untyped && i.class.is_none() && i.int.is_none() && i.kind == Kind::Unknown {
            self.check_member(name, at);
        }
    }

    /// どのクラスか分からない値 `e: type` のメンバー `name` を使っている（[`Self::check_untyped`] と同じ）。
    pub(super) fn check_any_class(&mut self, e: &Expr, name: &str, at: Option<&Span>) {
        if matches!(self.type_at(e), Some(InferredType::TypeVal)) {
            self.check_member(name, at);
        }
    }

    fn check_member(&mut self, name: &str, at: Option<&Span>) {
        if self.quiet > 0 {
            return;
        }
        let demands = |c: &ClassInfo| c.methods.get(name).is_some_and(|fs| fs.iter().any(|f| f.demanding()));
        let mut hits: Vec<&str> = self.tables.classes.values().filter(|c| demands(c)).map(|c| &*c.name).collect();
        hits.sort_unstable();
        if let Some(c) = hits.first() {
            let what = format!("the use of `{name}`, which may be `{c}.{name}` (it has value templates or a precondition)");
            let got = "the type of the value is not known; annotate it".to_string();
            self.report(at, ProblemKind::Unproven { what, got });
        }
    }

    fn clobber_args(&mut self, st: &mut State, args: &[Arg]) {
        for a in args {
            self.clobber(st, a.expr, a.val, Touch::ALL, None);
        }
    }

    // ── 表にある関数 ────────────────────────────────────────────────────────────

    /// `args` を受けられないと分かっている候補を外す（数・`str`・`bool`・容器の種類が違うもの）。
    fn narrow_by_kind<'f>(&self, fit: Vec<&'f Rc<FnInfo>>, bound: usize, args: &[Arg]) -> Vec<&'f Rc<FnInfo>> {
        if fit.len() < 2 {
            return fit;
        }
        let takes = |f: &FnInfo| {
            let to = bind(f, bound, args);
            f.params.iter().zip(&to).all(|(p, a)| {
                let (Some(ann), Some(i)) = (&p.ann, a) else { return true };
                match (InferredType::from_ann(&self.tables.core_ann(&f.module, ann)).as_ref().and_then(sort), self.sort_of(&args[*i])) {
                    (Some(want), Some(have)) => want == have,
                    _ => true,
                }
            })
        };
        fit.into_iter().filter(|f| takes(f)).collect()
    }

    fn sort_of(&self, a: &Arg) -> Option<&'static str> {
        let i = self.info(a.val);
        match (self.type_at(a.expr).and_then(sort), i.kind) {
            (Some(s), _) => Some(s),
            (_, Kind::List) => Some("list"),
            (_, Kind::Tuple) => Some("tuple"),
            _ if matches!(a.expr, Expr::Str(_)) => Some("str"),
            _ if i.cond.is_some() => Some("bool"),
            _ if i.int.is_some() => Some("number"),
            _ => None,
        }
    }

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
        explicit: &[ValueId],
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
        self.undecided(|| format!("several overloads of `{}` take this number of arguments", fit[0].shown));
        if let Some(f) = fit.iter().find(|f| f.pinned()) {
            let what = format!("a call to `{}`, which has value templates or a precondition", f.shown);
            self.report(at, ProblemKind::Unproven { what, got: "several overloads take this number of arguments".to_string() });
        }
        for (i, a) in args.iter().enumerate() {
            if a.loose || a.name.is_some() || fit.iter().any(|f| f.params.get(i + usize::from(this.is_some() && !f.is_static)).is_none_or(|p| p.mutable)) {
                self.clobber(st, a.expr, a.val, Touch::ALL, None);
            }
        }
        if let (Some(v), Some(o)) = (this, recv) {
            if fit.iter().any(|f| f.params.first().is_some_and(|p| p.mutable)) {
                self.clobber(st, o, v, Touch::ALL, None);
            }
        }
        self.unknown()
    }

    /// 関数 `f` を呼ぶ。結果の値と、決まった値テンプレート。`this` は束縛したレシーバ。
    #[allow(clippy::too_many_arguments)]
    fn apply(
        &mut self,
        st: &mut State,
        f: &Rc<FnInfo>,
        this: Option<ValueId>,
        recv: Option<&Expr>,
        explicit: &[ValueId],
        args: &[Arg],
        at: Option<&Span>,
    ) -> (ValueId, Env) {
        let skip = usize::from(this.is_some() && !f.is_static);
        let to = bind(f, skip, args);
        let mut env = self.param_env(f, skip, &to, args);
        if let Some(v) = this {
            env.names.extend(f.params.first().map(|p| (Rc::clone(&p.name), v)));
            env.values.extend(self.seen_templates(f, v));
        }
        self.check_hidden_args(f, skip, &to, args, at);
        let before = self.problems.len();
        if f.refined() {
            let given = f.params.iter().zip(&to).filter_map(|(p, a)| Some((Rc::clone(p.ty.as_ref()?), args[(*a)?].val)));
            let given: Vec<(Rc<Ty>, ValueId)> = given.collect();
            let hidden = self.tables.hidden_values(f);
            let wanted = Wanted { names: &f.values, hidden: &hidden, receives: f.receives(), conds: &f.conds, sets: &[], func: &f.shown };
            if !self.solve(st, &wanted, explicit, &given, &mut env, at) {
                self.effects(st, f, skip, &to, args, recv, this, None);
                return (self.unknown(), env);
            }
            // 1 つの呼び出しで報告するのは、最初の 1 つだけ
            for (k, (p, a)) in f.params.iter().zip(&to).enumerate() {
                let Some(t) = p.ty.as_deref().filter(|t| t.refined()) else { continue };
                if self.problems.len() > before {
                    break;
                }
                let want = self.shape_of(t, &env);
                match (a, &p.default) {
                    (Some(i), _) => {
                        let a = &args[*i];
                        self.passing = t.first_tag().and_then(|_| self.wrong_type(f, k, k - skip, a.expr));
                        let (at, what) = (a.expr.anchor_span().or(at), format!("argument `{}` of `{}`", p.name, f.shown));
                        self.check_fits(st, a.val, &want, at, &what);
                        self.passing = None;
                        if self.problems.len() == before {
                            self.check_inner_lengths(st, &want, at, &what);
                        }
                    }
                    // 省いた引数の既定値も、書いた引数と同じに照らす
                    (None, Some(d)) if k >= skip && !p.variadic => {
                        self.quiet += 1;
                        let v = self.eval(&mut State::default(), d);
                        self.quiet -= 1;
                        let what = format!("the default of argument `{}` of `{}`", p.name, f.shown);
                        self.check_fits(st, v, &want, at, &what);
                        self.check_inner_lengths(st, &want, at, &what);
                    }
                    _ => {}
                }
            }
            // `*xs` で渡したものは、どの仮引数に入るか分からないので照らせない
            let open = |i: usize| i >= skip && to[i].is_none();
            let refined = |i: usize| f.params[i].ty.as_deref().is_some_and(Ty::refined);
            if args.iter().any(|a| a.loose) && (0..f.params.len()).any(|i| open(i) && (refined(i) || !f.conds.is_empty())) {
                let what = format!("a call to `{}`, which has value templates, tags or a precondition", f.shown);
                self.report(at, ProblemKind::Unproven { what, got: "the arguments are spread with `*` / `**`".to_string() });
            }
            for c in &f.conds {
                if self.problems.len() > before {
                    break;
                }
                self.demand_decl(st, c, &env, at, &f.shown);
            }
        }
        let key = self.call_key(f, this, recv, &env);
        // 述語 `is_sorted(xs)` が真なら、`xs` はタグの性質を持つ。偽の側では何も言わない（述語は呼ぶたびに違う答えを返しうる）
        let tested: Vec<Cond> = match to.first() {
            Some(Some(i)) => {
                let tables = self.tables;
                let v = args[*i].val;
                // 番号が同じでも違う値がありうるなら（`0.0` と `-0.0`）、同じ番号の値にタグが付いてしまう
                let clear = !self.known_code(v).is_some_and(|p| self.terms.blurred(&p));
                tables.tested_by(f).into_iter().filter(|_| clear).map(|t| self.tag_cond(v, t)).collect()
            }
            _ => Vec::new(),
        };
        self.effects(st, f, skip, &to, args, recv, this, Some(&env));
        let ret = f.ret.clone().filter(|t| t.refined()).map(|t| self.shape_of(&t, &env));
        let v = self.returned(st, ret, self.problems.len() == before);
        let v = match key {
            // 答えが引数だけで決まる述語なら、偽の側でも、タグの性質を持たないと言える
            Some(_) if !tested.is_empty() => {
                self.info_mut(v).cond = Some(Cond::And(tested));
                v
            }
            Some(p) => {
                let t = f.ret_ann.as_deref().and_then(|a| self.type_in(a, &f.module));
                self.answered(st, &p, t.as_deref(), v)
            }
            None if tested.is_empty() => v,
            None => {
                let mut all = vec![self.flag(Term::Bool(v))];
                all.extend(tested);
                self.info_mut(v).cond = Some(Cond::And(all));
                v
            }
        };
        (v, env)
    }

    /// 仮引数の名前から、渡した値（省いたものは既定値）を引く表。
    fn param_env(&mut self, f: &FnInfo, skip: usize, to: &[Option<usize>], args: &[Arg]) -> Env {
        let mut env = Env { module: Rc::clone(&f.module), ..Env::default() };
        let outside = env.clone();
        for (i, p) in f.params.iter().enumerate() {
            let v = match (to[i], &p.default) {
                (Some(i), _) => args[i].val,
                (None, Some(d)) if i >= skip && !p.variadic => self.decl_value(d, &outside).unwrap_or_else(|| {
                    let v = self.unknown();
                    if let Some(a) = &p.ann {
                        self.typed_by_ann(v, a, &f.module);
                    }
                    v
                }),
                _ => continue,
            };
            env.names.insert(Rc::clone(&p.name), v);
        }
        env
    }

    /// タグの付いていない引数を渡した、というエラー（型検査の「引数の型が合わない」と同じ種類）。型の分からない式なら `None`。
    fn wrong_type(&self, f: &FnInfo, param: usize, index: usize, e: &Expr) -> Option<TypeErrorKind> {
        let ann = f.params[param].ann.as_deref().unwrap_or_default();
        let expected = InferredType::from_ann(&super::ty::strip_values(ann)).unwrap_or(InferredType::Unresolved);
        let got = self.reach.type_of(e)?;
        Some(TypeErrorKind::Call(CallError::CallArgTypeMismatch { func_name: f.shown.clone(), param_index: index, expected, got }))
    }

    /// 値テンプレートを渡す隠れた引数（`super::lower`）に入ってしまう引数。型検査には、受け取れる引数に見える。
    fn check_hidden_args(&mut self, f: &FnInfo, skip: usize, to: &[Option<usize>], args: &[Arg], at: Option<&Span>) {
        if self.quiet > 0 || f.params.iter().any(|p| p.variadic) {
            return;
        }
        // 展開 `*xs` の後の位置引数は、どの仮引数に入るか分からないだけ
        let spread = args.iter().position(|a| a.loose).unwrap_or(args.len());
        for (i, a) in args.iter().enumerate().filter(|(i, a)| !a.loose && !to.contains(&Some(*i))) {
            let kind = match a.name {
                None if i > spread => continue,
                Some(n) if f.params.iter().any(|p| &*p.name == n) => continue,
                Some(n) => TypeErrorKind::Call(CallError::UnknownKeywordArg { func_name: f.shown.clone(), arg_name: n.to_string() }),
                None => TypeErrorKind::Call(CallError::CallArgCountMismatch {
                    func_name: f.shown.clone(),
                    expected_min: f.params.iter().skip(skip).filter(|p| p.default.is_none()).count(),
                    expected_max: f.params.len() - skip,
                    got: args.len(),
                    keyword_variadic: false,
                }),
            };
            self.report(args[i].expr.anchor_span().or(at), ProblemKind::Core(Box::new(kind)));
        }
    }

    /// 宣言の型 `shape` の、新しい値。`ok`: 呼び出しに誤りが無かった。⚠ 前提条件に反した呼び出しの結果の長さ（`n >= 0` に反した
    /// `sized(-1)`）を 0 以上とすると、事実が矛盾して、後ろの誤りが全部隠れる。
    fn returned(&mut self, st: &mut State, shape: Option<Shape>, ok: bool) -> ValueId {
        let v = self.new_value(Info { shape: shape.clone().map(Rc::new), ..Info::default() });
        if ok && shape.as_ref().is_some_and(|s| matches!(s, Shape::Named { .. }) && is_sized_list(s)) {
            self.need_len(v);
            if let Some(n) = self.info(v).len.clone() {
                st.assume(Cond::Ge(n));
            }
        }
        v
    }

    /// 前提条件 1 つを照らす。
    pub(super) fn demand_decl(&mut self, st: &State, c: &Expr, env: &Env, at: Option<&Span>, shown: &str) {
        if self.quiet > 0 {
            return;
        }
        let cond = self.decl_cond(c, env);
        self.demand(st, &cond, at, |f, fails| {
            let mut used = Vec::new();
            f.used_values(c, env, &mut used);
            if used.is_empty() && !fails {
                f.used_types(c, env, &mut used);
            }
            let got = match used.is_empty() {
                true if fails => "it is false here".to_string(),
                true => "nothing is known about it".to_string(),
                false => format!("here {}", used.join(", ")),
            };
            (format!("`{shown}` requires `{}`", text(c)), got)
        });
    }

    /// 条件の式に出てくる名前と、ここでの値。
    fn used_values(&mut self, e: &Expr, env: &Env, out: &mut Vec<String>) {
        let value = match e {
            Expr::Ident { name, .. } => env.values.get(name).or_else(|| env.names.get(name.as_str())).copied(),
            Expr::Attr { .. } | Expr::Subscript { .. } => self.decl_value(e, env),
            _ => None,
        };
        let mut add = |name: String, p: Option<&Poly>| {
            if let Some(p) = p {
                let s = format!("`{name}` is {}", self.terms.show(p));
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        };
        match e {
            Expr::Ident { .. } | Expr::Attr { .. } | Expr::Subscript { .. } => add(text(e), value.and_then(|v| self.known_code(v)).as_ref()),
            Expr::Call { func, args, .. } => match args.as_slice() {
                [CallArg::Positional(Expr::Ident { name, .. })] if matches!(func.as_ref(), Expr::Ident { name, .. } if name == "len") => {
                    let len = env.names.get(name.as_str()).and_then(|v| self.info(*v).len.as_ref());
                    add(text(e), len);
                }
                xs => {
                    if let Expr::Attr { object, .. } = func.as_ref() {
                        self.used_values(object, env, out);
                    }
                    xs.iter().for_each(|a| self.used_values(a.expr(), env, out));
                }
            },
            Expr::IsType { expr, .. } => self.used_values(expr, env, out),
            Expr::BinOp { left, right, .. } => {
                self.used_values(left, env, out);
                self.used_values(right, env, out);
            }
            Expr::UnaryOp { operand, .. } => self.used_values(operand, env, out),
            _ => {}
        }
    }

    /// 条件の式に出てくる名前と、ここでの型。
    fn used_types(&self, e: &Expr, env: &Env, out: &mut Vec<String>) {
        if let Expr::Ident { name, .. } = e {
            let v = env.values.get(name).or_else(|| env.names.get(name.as_str()));
            if let Some(t) = v.and_then(|v| self.type_of_value(*v)) {
                let s = format!("the type of `{name}` is `{t}`");
                if !out.contains(&s) {
                    out.push(s);
                }
            }
        }
        expr_walk::each_subpart(e, &mut |p| {
            if let SubPart::Plain(e) | SubPart::Control(e) = p {
                self.used_types(e, env, out);
            }
        });
    }

    // ── 値テンプレートを決める ──────────────────────────────────────────────────

    // ── クラス ──────────────────────────────────────────────────────────────────

    /// 演算子を定義したクラスの値の演算（`a + b` は `a.__add__(b)`）。
    pub(super) fn operator_method(&mut self, st: &mut State, op: &BinOp, a: ValueId, b: ValueId, at: Option<&Span>) -> Option<ValueId> {
        let name = operator_name(op)?;
        let Some(c) = self.info(a).class.clone() else {
            self.check_untyped(a, name, at);
            return None;
        };
        let fs = c.methods.get(name)?.clone();
        let none = Expr::None;
        Some(self.special_call(st, &fs, a, &[Arg::plain(&none, b)], at))
    }

    /// 演算子の式が呼ぶメソッド。項は値なので、書き換えの行き先（変数）は無い。
    pub(super) fn special_call(&mut self, st: &mut State, fs: &[Rc<FnInfo>], this: ValueId, args: &[Arg], at: Option<&Span>) -> ValueId {
        let v = self.call_known(st, fs, Some(this), None, &[], args, at);
        // 型検査は、クラスの演算子の結果の型を決めない（open_bugs.md #8）。宣言から分かる
        if let [f] = fs {
            self.typed_result(f, v);
        }
        v
    }

    /// `f` の結果 `v` に、宣言した型を付ける。
    fn typed_result(&mut self, f: &FnInfo, v: ValueId) {
        match f.ret_ann.as_deref() {
            Some(ann) if &*self.tables.core_ann(&f.module, ann) == "Self" => {
                if let Some(c) = &f.class {
                    self.instance_of(v, c);
                }
            }
            Some(ann) => self.typed_by_ann(v, ann, &f.module),
            None => {}
        }
    }

    // ── 組み込み ────────────────────────────────────────────────────────────────

}

/// 演算子を定義するメソッドの名前。
pub(super) fn operator_name(op: &BinOp) -> Option<&'static str> {
    Some(match op {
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
    })
}

/// 決める値テンプレート。
struct Wanted<'w> {
    names: &'w Values,
    /// 本体が読むのに、引数からいつも計算できるとは限らないもの
    hidden: &'w [Hidden],
    /// 書いた値が、呼び先に渡るか
    receives: bool,
    /// 前提条件
    conds: &'w [Expr],
    /// 書いた `__init__` の `self.N = 式`（[`FnInfo::sets`]）
    sets: &'w [(String, Expr)],
    /// 関数・クラスの呼び名
    func: &'w str,
}

/// 長さを書いたリストの型か。
pub(super) fn sized_list(t: &Ty) -> bool {
    match t {
        Ty::Named { name, values: Some(_), .. } => name == "list",
        Ty::Tagged(t, _) => sized_list(t),
        _ => false,
    }
}

fn explicit_hint(func: &str) -> String {
    format!("write it explicitly: `{func}<|..|>(..)`")
}

/// 宣言した形 `declared` の場所を、形 `other` しか守らない書き換え（`mut` の仮引数に渡した先など）に任せると、何が崩れうるか。
///
/// クラスの値テンプレートは変わらないので、場所そのもの（`top`）なら崩れない。要素なら、値テンプレートの違うインスタンスに替えられる。
fn loses(declared: &Shape, other: Option<&Shape>, top: bool) -> Option<Breaks> {
    match declared {
        Shape::Any => None,
        Shape::Union(ds) => ds.iter().find_map(|d| {
            let t = match other {
                Some(Shape::Union(ts)) => ts.iter().find(|t| t.same_head(d)),
                t => t,
            };
            loses(d, t, top)
        }),
        Shape::Named { name, args, values, tags } => {
            let (o_args, o_values, o_tags) = match other {
                Some(Shape::Named { args, values, tags, .. }) => (&args[..], values.is_some(), &tags[..]),
                _ => (&[][..], false, &[][..]),
            };
            // 場所そのもののタグは、書き換えられない値にだけ付く（`decl.rs`）
            if values.is_some() && !o_values && name == "list" && top {
                return Some(Breaks::Length);
            }
            let replaced = !top && ((values.is_some() && !o_values) || tags.iter().any(|t| !o_tags.contains(t)));
            // タプルの要素は付け替えられない
            let inner = top && name == "tuple";
            let lost = |(i, a): (usize, &Shape)| loses(a, o_args.get(i), inner);
            if replaced { Some(Breaks::Elements) } else { args.iter().enumerate().find_map(lost) }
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

/// 引数だけでオーバーロードを見分けるための、型の大まかな種類。分からないもの（クラス・`Union`・`Any` など）は `None`。
fn sort(t: &InferredType) -> Option<&'static str> {
    use InferredType as T;
    match t {
        T::Int | T::UInt | T::Float => Some("number"),
        T::Str => Some("str"),
        T::Bool => Some("bool"),
        T::List | T::ListOf(_) => Some("list"),
        T::Tuple(_) | T::TupleAny => Some("tuple"),
        T::Dict | T::DictOf(..) => Some("dict"),
        T::Set | T::SetOf(_) => Some("set"),
        _ => None,
    }
}
