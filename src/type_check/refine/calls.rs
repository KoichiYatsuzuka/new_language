// type_check/refine/calls.rs — 呼び出し: 値の引数を決め、仮引数の型と前提条件を照らし、結果の型を付ける（dependent_types_plan.md の
// D-4〜D-10）。
//
// 呼び先は 5 種類: 組み込みの関数・組み込みの値のメソッド・表にある関数（最上位・入れ子）・クラス（コンストラクタ）・メソッド。
// どれでもない（関数の値・外部言語）なら、引数の中身が書き換えられたかもしれないとみなす。

use std::collections::HashMap;
use std::rc::Rc;

use super::effects::{is_builtin, root_name, Breaks, Broken, MUTATING_BUILTINS};
use super::decl::Place;
use super::eval::{dotted, template_spelling};
use crate::dep_syntax::{shown as text, DepExpr};
use super::flow::{is_sized_list, Env, Flow, ProblemKind};
use super::linear::{Cond, Poly};
use super::sigs::{ClassInfo, FnInfo};
use super::state::{Open, State};
use super::terms::{Term, ValueId};
use super::ty::{Shape, Touch, Ty};
use super::value::{Info, Kind, Seq};
use crate::ast::{BinOp, CallArg, Expr};
use crate::token::Span;
use crate::type_check::errors::{CallError, TypeErrorKind};
use crate::type_check::types::InferredType;

/// 評価した引数。
pub(super) struct Arg<'e> {
    /// 名前つき引数の名前
    name: Option<&'e str>,
    expr: &'e Expr,
    val: ValueId,
    /// `*xs` / `**d` / `... = ..`: どの仮引数に入るか分からない
    loose: bool,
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
        // `dot<|3|>(..)`: 値の引数の明示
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
        let result = match callee {
            Callee::Builtin(name) => self.builtin(st, &name, &args),
            Callee::Method(v, name) => self.value_method(st, recv, v, &name, &args, at),
            Callee::Class(c) => self.construct(st, &c, &explicit, &args, at),
            Callee::Fns(fs, this) => self.call_known(st, &fs, this, recv, &explicit, &args, at),
            Callee::Unknown => {
                self.check_class_value_call(func, at);
                let mut written: Vec<*const Expr> = Vec::new();
                self.reach.written_args(&self.module, func, given_args, &mut |e| written.push(std::ptr::from_ref(e)));
                let is_written = |e: &Expr| written.contains(&std::ptr::from_ref(e));
                for a in args.iter().filter(|a| is_written(a.expr)) {
                    if let Some(b) = self.breakable_place(st, a.expr) {
                        self.report(a.expr.anchor_span().or(at), b.problem("passing it to a function value".to_string()));
                    }
                    self.clobber(st, a.expr, a.val, Touch::All);
                }
                if let Some(o) = recv.filter(|o| is_written(o)) {
                    if let (Some(b), Expr::Attr { attr, .. }) = (self.breakable_place(st, o), func) {
                        self.report(at, b.problem(format!("calling `{attr}`, whose effect is not known")));
                    }
                    let v = self.peek(st, o).unwrap_or_else(|| self.unknown());
                    self.clobber(st, o, v, Touch::All);
                }
                self.unknown()
            }
        };
        if self.reach.outer_call(&self.module, func, given_args) {
            self.outer_call(st);
        }
        result
    }

    /// 明示した値の引数 `<|3, n + 1|>` の値。計算できないものは報告して、決まらないままの記号にする。
    fn explicit_values(&mut self, st: &State, given: &[Expr]) -> Vec<Poly> {
        if given.is_empty() {
            return Vec::new();
        }
        let env = self.local_env(st, true);
        let place = Place { env: &env, params: &[], in_type: false };
        given
            .iter()
            .map(|e| {
                self.check_value_decl(e, &place);
                self.decl_poly(e, &env).unwrap_or_else(|| {
                    let v = self.unknown();
                    self.terms.poly(Term::Int(v))
                })
            })
            .collect()
    }

    /// 明示した値の引数の個数。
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
                0 => "it declares no value parameter".to_string(),
                n => format!("it takes {n} value argument(s), got {}", given.len()),
            };
            self.report(at, ProblemKind::BadPlace { ty: name, why });
        }
    }

    /// 呼ぶクラスが値で決まる呼び出し（`type(m)(..)`・`fn g(let c: type)` の `c(..)`）。値の引数・前提条件を持つクラスかもしれないなら、
    /// 照らせない。
    fn check_class_value_call(&mut self, func: &Expr, at: Option<&Span>) {
        use crate::type_check::types::InferredType as T;
        let class = match self.type_at(func) {
            Some(T::TypeValOf(t)) => match t.as_ref() {
                T::NamedInstance(n) => self.class_named(n).map_or_else(|| self.refined_implementer(n), |c| c.construction_refined().then(|| c.name.to_string())),
                _ => None,
            },
            Some(T::TypeVal | T::Any) => self.refined_implementer("object"),
            _ => None,
        };
        if let Some(c) = class {
            let what = format!("a call to a class value, which may be `{c}` (it has value arguments or a precondition)");
            self.report(at, ProblemKind::Unproven { what, got: "the class is only known at run time".to_string() });
        }
    }

    /// trait `t`（`object` なら何でも）を実装する、値の引数・前提条件を持つクラス。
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
                CallArg::Spread(e) | CallArg::KwSpread(e) => (None, true, std::slice::from_ref(e)),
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
            Some(now) if now != v => self.havoc(v, Touch::All),
            _ => v,
        }
    }

    /// クラスの値の式（`cls`・`type(x)`・`let c: type[A]` の `c`）が表すクラス。クラスはほかのクラスを継げないので、1 つに決まる。
    pub(super) fn class_value(&self, e: &Expr) -> Option<Rc<ClassInfo>> {
        match self.type_at(e)? {
            InferredType::TypeValOf(t) => match t.as_ref() {
                InferredType::SelfType => self.self_class.clone(),
                t => self.class_named(&t.to_string()),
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
                    // `C.make(..)`（静的メソッド・クラスメソッド）
                    if st.find(path.split('.').next().unwrap_or_default()).is_none() {
                        if let Some(c) = self.class_named(&path) {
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
            Expr::TraitAccess { object, .. } => {
                self.eval(st, object);
                Callee::Unknown
            }
            // `Box[int](..)`・`last[int](..)`: 具体化したクラスと関数
            Expr::TemplateInstantiate { base, type_args } => {
                let written = template_spelling(base, type_args);
                match self.tables.fns_in(&self.module, &written) {
                    Some(fs) => Callee::Fns(fs.clone(), None),
                    None => self.class_named(&written).map_or(Callee::Unknown, Callee::Class),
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
            let what = format!("the use of `{name}`, which may be `{c}.{name}` (it has value arguments or a precondition)");
            let got = "the type of the value is not known; annotate it".to_string();
            self.report(at, ProblemKind::Unproven { what, got });
        }
    }

    fn clobber_args(&mut self, st: &mut State, args: &[Arg]) {
        for a in args {
            self.clobber(st, a.expr, a.val, Touch::All);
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
        if let Some(f) = fit.iter().find(|f| f.pinned()) {
            let what = format!("a call to `{}`, which has value arguments or a precondition", f.shown);
            self.report(at, ProblemKind::Unproven { what, got: "several overloads take this number of arguments".to_string() });
        }
        for (i, a) in args.iter().enumerate() {
            if a.loose || a.name.is_some() || fit.iter().any(|f| f.params.get(i + usize::from(this.is_some() && !f.is_static)).is_none_or(|p| p.mutable)) {
                self.clobber(st, a.expr, a.val, Touch::All);
            }
        }
        if let (Some(v), Some(o)) = (this, recv) {
            if fit.iter().any(|f| f.params.first().is_some_and(|p| p.mutable)) {
                self.clobber(st, o, v, Touch::All);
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
        self.check_hidden_args(f, skip, &to, args, at);
        if f.refined() {
            let given = f.params.iter().zip(&to).filter_map(|(p, a)| Some((Rc::clone(p.ty.as_ref()?), args[(*a)?].val)));
            let given: Vec<(Rc<Ty>, ValueId)> = given.collect();
            let hidden = self.tables.hidden_values(f);
            let wanted = Wanted { names: &f.values, hidden: &hidden, conds: &f.conds, func: &f.shown };
            if !self.solve(&wanted, explicit, &given, &mut env, at) {
                self.effects(st, f, skip, &to, args, recv, this);
                return (self.unknown(), env);
            }
            // 1 つの呼び出しで報告するのは、最初の 1 つだけ
            let before = self.problems.len();
            for (k, (p, a)) in f.params.iter().zip(&to).enumerate() {
                let Some(t) = p.ty.as_deref().filter(|t| t.refined()) else { continue };
                if self.problems.len() > before {
                    break;
                }
                let want = self.shape_of(t, &env);
                match (a, &p.default) {
                    (Some(i), _) => {
                        let a = &args[*i];
                        self.passing = t.first_tag().map(|_| self.wrong_type(f, k, k - skip, a.expr));
                        self.check_fits(st, a.val, &want, a.expr.anchor_span().or(at), &format!("argument `{}` of `{}`", p.name, f.shown));
                        self.passing = None;
                    }
                    // 省いた引数の既定値も、書いた引数と同じに照らす
                    (None, Some(d)) if k >= skip && !p.variadic => {
                        self.quiet += 1;
                        let v = self.eval(&mut State::default(), d);
                        self.quiet -= 1;
                        self.check_fits(st, v, &want, at, &format!("the default of argument `{}` of `{}`", p.name, f.shown));
                    }
                    _ => {}
                }
            }
            // `*xs` で渡したものは、どの仮引数に入るか分からないので照らせない
            let open = |i: usize| i >= skip && to[i].is_none();
            let refined = |i: usize| f.params[i].ty.as_deref().is_some_and(Ty::refined);
            if args.iter().any(|a| a.loose) && (0..f.params.len()).any(|i| open(i) && (refined(i) || !f.conds.is_empty())) {
                let what = format!("a call to `{}`, which has value arguments, tags or a precondition", f.shown);
                self.report(at, ProblemKind::Unproven { what, got: "the arguments are spread with `*` / `**`".to_string() });
            }
            for c in &f.conds {
                if self.problems.len() > before {
                    break;
                }
                self.demand_decl(st, c, &env, at, &f.shown);
            }
        }
        // 述語 `is_sorted(xs)` が真なら、`xs` はタグの性質を持つ。偽の側では何も言わない（述語は呼ぶたびに違う答えを返しうる）
        let tested = match to.first() {
            Some(Some(i)) => {
                let tables = self.tables;
                tables.tested_by(f).into_iter().map(|t| self.tag_cond(args[*i].val, t)).collect()
            }
            _ => Vec::new(),
        };
        self.effects(st, f, skip, &to, args, recv, this);
        let ret = f.ret.clone().filter(|t| t.refined()).map(|t| self.shape_of(&t, &env));
        let v = self.returned(st, ret);
        if !tested.is_empty() {
            let mut all = vec![self.flag(Term::Bool(v))];
            all.extend(tested);
            self.info_mut(v).cond = Some(Cond::And(all));
        }
        (v, env)
    }

    /// タグの付いていない引数を渡した、というエラー（型検査の「引数の型が合わない」と同じ種類）。
    fn wrong_type(&self, f: &FnInfo, param: usize, index: usize, e: &Expr) -> TypeErrorKind {
        let ann = f.params[param].ann.as_deref().unwrap_or_default();
        let expected = InferredType::from_ann(&super::ty::strip_values(ann)).unwrap_or(InferredType::Unresolved);
        let got = self.reach.type_of(e).unwrap_or(InferredType::Unresolved);
        TypeErrorKind::Call(CallError::CallArgTypeMismatch { func_name: f.shown.clone(), param_index: index, expected, got })
    }

    /// 値の引数の隠れた引数（`super::lower`）に入ってしまう引数。型検査には、受け取れる引数に見える。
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
    fn check_mut_place(&mut self, st: &mut State, a: &Arg, ty: Option<&Shape>, what: &str) {
        if self.quiet > 0 {
            return;
        }
        let broken = match self.place_shape(st, a.expr) {
            Some(declared) => loses(&declared, ty, true).map(|breaks| Broken { place: text(a.expr), breaks }),
            None if root_name(a.expr).is_some() => {
                let instance = matches!(self.type_at(a.expr), Some(InferredType::NamedInstance(_) | InferredType::GenericInstance { .. }));
                self.breakable_place(st, a.expr).filter(|_| !instance)
            }
            None if ty.is_some_and(Shape::breakable) => None,
            None => self.breakable_root(st, a.expr),
        };
        if let Some(b) = broken {
            self.report(a.expr.anchor_span(), b.problem(format!("passing it to {what}")));
        }
    }

    /// 仮引数の宣言した型の形。値の引数の値は、ここでは分からない（書いてあるかどうかだけを見る）。
    fn param_shape(&mut self, f: &FnInfo, i: usize) -> Option<Shape> {
        let t = f.params[i].ty.clone().filter(|t| t.refined())?;
        Some(self.shape_of(&t, &Env { module: Rc::clone(&f.module), ..Env::default() }))
    }

    /// 呼び先が書き換えうるもの。
    #[allow(clippy::too_many_arguments)]
    fn effects(&mut self, st: &mut State, f: &FnInfo, skip: usize, to: &[Option<usize>], args: &[Arg], recv: Option<&Expr>, this: Option<ValueId>) {
        if self.quiet == 0 {
            self.check_steady(st, f, to, args, recv.filter(|_| skip == 1));
        }
        for (k, (p, a)) in f.params.iter().zip(to).enumerate() {
            if let (true, Some(i)) = (p.mutable, a) {
                let a = &args[*i];
                let how = if p.ty.as_deref().is_some_and(sized_list) { Touch::SameLen } else { Touch::All };
                let shape = self.param_shape(f, k);
                self.check_mut_place(st, a, shape.as_ref(), &format!("argument `{}` of `{}`", p.name, f.shown));
                self.clobber(st, a.expr, a.val, how);
            }
        }
        // 仮引数に割り当てられなかった引数（`*xs` など）
        for (i, a) in args.iter().enumerate() {
            if !to.contains(&Some(i)) {
                self.clobber(st, a.expr, a.val, Touch::All);
            }
        }
        if let (1, Some(o), Some(v), true) = (skip, recv, this, f.params.first().is_some_and(|p| p.mutable)) {
            self.clobber(st, o, v, Touch::All);
        }
    }

    /// 崩れうる条件を書いた `mut` の仮引数（`mut xs: list[int]<|N|>`・`mut cs: list[C<|3|>]`）に、同じ条件を宣言していない変数を
    /// 渡すなら、呼んでいる間にほかの所から書き換えられてはいけない（呼び先は、宣言した条件を信じて本体を照らしている）。
    fn check_steady(&mut self, st: &mut State, f: &FnInfo, to: &[Option<usize>], args: &[Arg], recv: Option<&Expr>) {
        for (k, (p, a)) in f.params.iter().zip(to).enumerate() {
            let (true, Some(i)) = (p.mutable, a) else { continue };
            let Some(needs) = self.param_shape(f, k).filter(Shape::breakable) else { continue };
            let a = &args[*i];
            let declared = self.place_shape(st, a.expr);
            if loses(&needs, declared.as_ref(), true).is_none() {
                continue;
            }
            let mine = self.roots_of(st, a.expr);
            let outside = mine.iter().any(|i| st.slots[*i].decl.open > Open::Never);
            let mut got = (outside && self.reach.outer_fn(f)).then(|| format!("`{}` may also be changed by other code that `{}` runs", text(a.expr), f.shown));
            for (j, (q, b)) in f.params.iter().zip(to).enumerate() {
                let (true, Some(b)) = (j != k && q.mutable, b) else { continue };
                // 同じ条件を書いた仮引数は、書き換えのたびに照らしている
                let kept = self.param_shape(f, j);
                if loses(&needs, kept.as_ref(), true).is_none() {
                    continue;
                }
                if self.roots_of(st, args[*b].expr).iter().any(|i| mine.contains(i)) {
                    got = Some(format!("`{}` is also passed to argument `{}`", text(a.expr), q.name));
                }
            }
            if let (Some(o), true) = (recv, f.params.first().is_some_and(|p| p.mutable)) {
                if self.roots_of(st, o).iter().any(|i| mine.contains(i)) {
                    got = Some(format!("`{}` belongs to `{}`, which the method may change", text(a.expr), text(o)));
                }
            }
            if let Some(got) = got {
                let keep = if is_sized_list(&needs) { "its length" } else { "the value arguments and tags of its elements" };
                let what = format!("argument `{}` of `{}` must keep {keep} during the call", p.name, f.shown);
                self.report(a.expr.anchor_span(), ProblemKind::Unproven { what, got });
                return;
            }
        }
    }

    /// 式の値を指しうる変数の番号（`for v in xs` の `v` なら `xs` も）。
    fn roots_of(&mut self, st: &State, e: &Expr) -> Vec<usize> {
        let mut names = super::flow::Names::new();
        self.reach.roots(&self.module, e, &mut names);
        let mut out: Vec<usize> = names.iter().filter_map(|n| st.find(n)).collect();
        let mut i = 0;
        while let Some(&k) = out.get(i) {
            let up = st.slots[k].decl.alias_of.iter().flat_map(|r| r.iter()).filter_map(|n| st.find(n)).filter(|j| !out.contains(j));
            out.extend(up.collect::<Vec<_>>());
            i += 1;
        }
        out
    }

    // ── 値の引数を決める ────────────────────────────────────────────────────────

    /// 値の引数 `w.names` を、明示した値 `explicit` と、仮引数の型 `given`・前提条件の等式から決めて `env` に入れる。
    /// 決まらなければ報告して `false`。
    fn solve(&mut self, w: &Wanted, explicit: &[Poly], given: &[(Rc<Ty>, ValueId)], env: &mut Env, at: Option<&Span>) -> bool {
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
            // `{n == N}`: 前提条件が値の引数を決める
            for c in w.conds {
                let Expr::BinOp { op: BinOp::Eq, left, right, .. } = c else { continue };
                for (e, other) in [(left, right), (right, left)] {
                    let open = names.iter().any(|n| !env.values.contains_key(n) && super::build::mentions(other, n));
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

    // ── クラス ──────────────────────────────────────────────────────────────────

    /// `C(..)`。
    fn construct(&mut self, st: &mut State, c: &Rc<ClassInfo>, explicit: &[Poly], args: &[Arg], at: Option<&Span>) -> ValueId {
        let new = self.new_value(Info { class: Some(Rc::clone(c)), ..Info::default() });
        let inits = c.methods.get("__init__").cloned().unwrap_or_default();
        let fit: Vec<&Rc<FnInfo>> = inits.iter().filter(|f| Self::accepts(f, true, args)).collect();
        let mut fit = self.narrow_by_kind(fit, 1, args);
        if fit.is_empty() {
            fit = inits.iter().collect();
        }
        let [f] = fit[..] else {
            if inits.is_empty() {
                // フィールドの無いクラス: 値の引数は書いてあるものだけ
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
            let hidden = self.tables.constructor(c, &super::build::At(Span::unknown())).hidden;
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

    /// 演算子を定義したクラスの値の演算（`a + b` は `a.__add__(b)`）。
    pub(super) fn operator_method(&mut self, st: &mut State, op: &BinOp, a: ValueId, b: ValueId, at: Option<&Span>) -> Option<ValueId> {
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
        v
    }

    // ── 組み込み ────────────────────────────────────────────────────────────────

    /// `getattr(m, "f")`: モジュールの関数・クラスを値として読む。名前が分からなければ、条件を持つものが 1 つでもあれば照らせない。
    fn check_getattr(&mut self, args: &[Arg]) {
        let Some(path) = args.first().and_then(|a| dotted(a.expr)) else { return };
        let name = match args.get(1).map(|a| a.expr) {
            Some(Expr::Str(s)) => Some(s.to_string()),
            _ => None,
        };
        let member = |q: &str| {
            let (_, n) = q.rsplit_once('.')?;
            let wanted = name.as_ref().is_none_or(|w| w == n);
            (wanted && self.reg.scopes.module_member(&path, n).as_deref() == Some(q)).then(|| q.to_string())
        };
        let mut hits: Vec<String> = self.tables.fns.keys().chain(self.tables.classes.keys()).filter_map(|q| member(q)).collect();
        hits.sort_unstable();
        for q in hits {
            let fns = self.tables.fns.get(&q).cloned().unwrap_or_default();
            let class = self.tables.classes.get(&q).cloned();
            let before = self.problems.len();
            self.check_value_use(&fns, class.as_ref(), args[0].expr.anchor_span());
            if self.problems.len() > before {
                return;
            }
        }
    }

    fn builtin(&mut self, st: &mut State, name: &str, args: &[Arg]) -> ValueId {
        if MUTATING_BUILTINS.contains(&name) {
            self.clobber_args(st, args);
            return self.unknown();
        }
        if name == "getattr" {
            self.check_getattr(args);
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
                self.keep_elem_shape(st, v, &[*x]);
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
                    (Kind::List | Kind::Bag, "copy") => self.copy_of(v),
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
            // 要素の条件は、場所が分かれば足す要素と照らす（`check_added`）。一時値を通した書き換えは照らせない
            let through = root_name(o).is_none();
            let adds = info.kind != Kind::Unknown && !matches!(name, "pop" | "remove" | "clear" | "reverse" | "popitem" | "discard");
            let broken = self.breakable_place(st, o).filter(|b| match b.breaks {
                Breaks::Length | Breaks::Both => info.kind == Kind::List,
                Breaks::Elements => through && adds,
            });
            if let Some(b) = broken {
                self.report(at, b.problem(format!("{name}()")));
                return result;
            }
        }
        self.check_added(st, o, info.kind, name, args, at);
        let new = self.havoc(v, Touch::All);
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
        self.set_at(st, o, new, if name == "sort" { Touch::SameLen } else { Touch::All });
        result
    }

    /// 足す要素が、宣言した要素の型に合うか（`mut cs: list[C<|3|>]` への `append`）。
    fn check_added(&mut self, st: &mut State, o: &Expr, kind: Kind, name: &str, args: &[Arg], at: Option<&Span>) {
        let Some(want) = self.container_shape(st, o).and_then(|s| s.elem().filter(|t| t.refined()).cloned()) else { return };
        let what = format!("an element of `{}`", text(o));
        // 足す要素を引数で 1 つ受けるもの・足さないもの。ほかは、まとめて足す（`update` …）
        let one = match (kind, name) {
            (Kind::List, "append") => 0,
            (Kind::Bag, "setdefault") => 1,
            (_, "pop" | "sort" | "remove" | "clear" | "reverse" | "popitem" | "discard") => return,
            _ => usize::MAX,
        };
        match args.get(one).filter(|a| !a.loose && a.name.is_none()) {
            Some(a) => self.check_fits(st, a.val, &want, a.expr.anchor_span().or(at), &what),
            None => self.report(at, ProblemKind::Unproven { what: format!("{what} must have the declared value arguments and tags"), got: format!("`{name}` adds them all at once") }),
        }
    }

    /// 代入先を評価し、宣言した型と照らして書き込む（`obj.x = v`・`xs[i] = v`）。
    pub(super) fn write_place(&mut self, st: &mut State, target: &Expr, v: ValueId, at: Option<&Span>) {
        let shape = self.place_shape(st, target);
        match target {
            Expr::Attr { object, attr, .. } | Expr::TraitAccess { object, attr, .. } => {
                let o = self.eval(st, object);
                // 書いた `__init__` の `self.N = ..`
                if let Some(n) = self.info(o).args.get(attr).cloned() {
                    let have = self.info(v).int.clone();
                    self.check_value(st, have.as_ref(), Some(&n), at, &format!("`{}`", text(target)), "the value");
                    return;
                }
            }
            Expr::Subscript { object, index, .. } => {
                let o = self.eval(st, object);
                let i = self.eval(st, index);
                if let Some(fs) = self.info(o).class.as_ref().and_then(|c| c.methods.get("__setitem__")).cloned() {
                    let none = Expr::None;
                    self.call_known(st, &fs, Some(o), Some(object), &[], &[Arg::plain(index, i), Arg::plain(&none, v)], at);
                    return;
                }
                let kind = self.info(o).kind;
                // 一時値を通した書き込みは、どの宣言と照らすか分からない
                if root_name(object).is_none() || self.loose_place(st, object) {
                    if let Some(b) = self.breakable_place(st, object).filter(|b| b.breaks != Breaks::Length || matches!(index.as_ref(), Expr::Slice { .. })) {
                        self.report(at, b.problem(format!("an assignment to `{}`", text(target))));
                        return;
                    }
                }
                if matches!(index.as_ref(), Expr::Slice { .. }) || matches!(kind, Kind::Bag | Kind::Unknown) {
                    // スライスへの代入は長さを変えうる。`dict` は鍵が増えうる
                    if kind != Kind::Unknown && self.place_shape(st, object).as_ref().is_some_and(is_sized_list) {
                        self.report(at, ProblemKind::Resize { place: text(object), op: "slice assignment".to_string() });
                    }
                    if !matches!(index.as_ref(), Expr::Slice { .. }) {
                        if let Some(want) = &shape {
                            self.check_fits(st, v, want, at, &format!("`{}`", text(target)));
                        }
                    } else if let Some(Shape::Named { args, .. }) = self.container_shape(st, object).filter(Shape::refined) {
                        // 入れる要素の 1 つ 1 つが、宣言した要素の型に合うか
                        let whole = Shape::Named { name: "list".to_string(), args, values: None, tags: Vec::new() };
                        self.check_fits(st, v, &whole, at, &format!("`{}`", text(target)));
                    }
                    let new = self.havoc(o, Touch::All);
                    self.set_at(st, object, new, Touch::All);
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
            self.declare_shape(new, &s);
        }
        self.terms.label(new, || text(target));
        self.set_at(st, target, new, Touch::SameLen);
    }
}

/// 決める値の引数。
struct Wanted<'w> {
    names: &'w [String],
    /// 引数から実行時に計算できないもの（呼ぶ側が明示する）
    hidden: &'w [String],
    /// 前提条件
    conds: &'w [Expr],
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
/// クラスの値の引数は変わらないので、場所そのもの（`top`）なら崩れない。要素なら、別の値の引数のインスタンスに替えられる。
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
