// type_check/refine/calls/implements.rs — メソッドが、trait・protocol の宣言の代わりになるか（dependent_types_plan.md 9-4）。
//
// 宣言 `T.m` が許す呼び出し（前提条件と、仮引数の型の `<| |>` を満たす、分からない値）を 1 つ作り、それで実装 `C.m` を呼んで照らす。
// 通れば、`T.m` で照らしたどの呼び出しでも `C.m` の条件が成り立ち、結果は `T.m` の約束したものになる。

use std::rc::Rc;

use super::{Arg, loses};
use super::super::build::At;
use super::super::flow::{Flow, ProblemKind};
use super::super::sigs::{ClassInfo, FnInfo, Iface};
use super::super::state::{Open, Owner, State, VarDecl};
use super::super::terms::ValueId;
use super::super::ty::{Shape, Ty};
use crate::ast::Expr;
use crate::token::Span;
use crate::type_check::annotations::Conforming;
use crate::type_check::types::InferredType;

/// 既定値の違う仮引数がこれより多いと、省き方の組み合わせが多すぎるので照らさない。
const MAX_DEFAULTS: usize = 4;

impl Flow<'_> {
    /// 型検査が、型だけを見て protocol を満たすとした組のうち、メソッドの条件まで照らすと満たさないものと、その理由。
    pub(in crate::type_check::refine) fn broken_promises(&mut self) -> Vec<(String, String)> {
        let tc = self.tc;
        let promises = tc.promises.borrow();
        let mut out = Vec::new();
        for p in &promises.made {
            let Some(want) = self.info_of(&InferredType::Protocol(p.name.clone(), p.args.clone())) else { continue };
            // クラス・trait・ほかの protocol。組み込みの値と外部言語のオブジェクトのメソッドは、条件を持たない（`None`）
            let have = self.info_of(&p.ty);
            out.extend(self.breaks(have.as_ref(), &want).map(|why| (p.key.clone(), why)));
        }
        out
    }

    /// 実行時の `x is P` が引く表（[`Conforming`]）。
    pub(in crate::type_check::refine) fn conforming(&mut self) -> Conforming {
        let (tc, tables) = (self.tc, self.tables);
        let mut out = Conforming::default();
        let asks = |c: &ClassInfo, n: &String| c.methods.get(n).is_some_and(|fs| fs.iter().any(|f| f.demanding()));
        for (q, p) in tables.ifaces.iter().filter(|(_, p)| p.iface == Some(Iface::Protocol)) {
            let promises = p.methods.values().flatten().any(|m| m.ret.as_deref().is_some_and(Ty::refined));
            if promises {
                out.promising.insert(q.clone());
            }
            for (name, c) in &tables.classes {
                let has = |n: &String| c.fields.get(n).is_some() || c.methods.contains_key(n);
                let named = p.methods.keys().chain(p.fields.keys()).all(has);
                if tables.is_template(name) || !named || !(promises || p.methods.keys().any(|n| asks(c, n))) {
                    continue;
                }
                if tc.satisfies_protocol(&InferredType::NamedInstance(name.clone()), q, &[]) && self.breaks(Some(c), p).is_none() {
                    out.kept.entry(name.clone()).or_default().insert(q.clone());
                }
            }
        }
        out
    }

    /// `have` の値のメソッドが、protocol `want` の宣言の代わりにならない理由。なるなら `None`。
    fn breaks(&mut self, have: Option<&Rc<ClassInfo>>, want: &Rc<ClassInfo>) -> Option<String> {
        let mut names: Vec<&String> = want.methods.keys().collect();
        names.sort_unstable();
        for (n, m) in names.into_iter().flat_map(|n| want.methods[n].iter().map(move |m| (n, m))) {
            let own = have.and_then(|c| c.methods.get(n));
            if !m.refined() && !own.is_some_and(|fs| fs.iter().any(|f| f.refined())) {
                continue;
            }
            let Some((c, fs)) = have.zip(own) else {
                if m.ret.as_deref().is_some_and(Ty::refined) {
                    return Some(format!("nothing shows that the result of its `{n}` is what `{}` promises", m.shown));
                }
                continue;
            };
            let Some(k) = self.implementation(fs, m) else {
                return Some(format!("which of its overloads of `{n}` takes the calls of `{}` is not known", m.shown));
            };
            let (quiet, asking) = (std::mem::take(&mut self.quiet), std::mem::take(&mut self.asking));
            let problem = self.check_substitute(&State::default(), c, m, &fs[k]);
            (self.quiet, self.asking) = (quiet, asking);
            if let Some(p) = problem {
                return Some(super::super::kind_of(p).detail());
            }
        }
        None
    }

    /// 宣言 `m` を実装する、`fs` の中の番号。オーバーロードなら、仮引数の型が同じ 1 つ。決まらなければ `None`。
    pub(in crate::type_check::refine) fn implementation(&self, fs: &[Rc<FnInfo>], m: &FnInfo) -> Option<usize> {
        if fs.len() == 1 {
            return Some(0);
        }
        let types = |f: &FnInfo| -> Vec<Option<String>> {
            let core = |p: &super::super::sigs::ParamInfo| p.ann.as_deref().map(|a| self.tables.core_ann(&f.module, a).into_owned());
            f.params.iter().filter(|p| &*p.name != "self").map(core).collect()
        };
        let want = types(m);
        let mut hits = (0..fs.len()).filter(|i| types(&fs[*i]) == want);
        hits.next().filter(|_| hits.next().is_none())
    }

    /// クラス（か trait・protocol）`c` のメソッド `f` が、宣言 `m` の代わりになるか。ならないなら、その理由。`st` は、宣言の所の状態。
    pub(in crate::type_check::refine) fn check_substitute(&mut self, st: &State, c: &Rc<ClassInfo>, m: &FnInfo, f: &Rc<FnInfo>) -> Option<ProblemKind> {
        let what = format!("`{}` must take every call that `{}` allows and give what it promises", f.shown, m.shown);
        if f.is_static != m.is_static || f.is_class_method != m.is_class_method {
            return Some(ProblemKind::Unproven { what, got: "only one of them takes `self`".to_string() });
        }
        let differs = self.other_defaults(m, f);
        if differs.len() > MAX_DEFAULTS {
            return Some(ProblemKind::Unproven { what, got: format!("more than {MAX_DEFAULTS} parameters have another default value") });
        }
        let st = self.enter_scope(st, false);
        // 既定値の違う引数は、省いた呼び出しも見る
        for set in 0..1_usize << differs.len() {
            let omitted: Vec<usize> = differs.iter().enumerate().filter(|(i, _)| set >> i & 1 == 1).map(|(_, k)| *k).collect();
            let Some(p) = self.try_call(&st, c, m, f, &omitted, false) else { continue };
            // 引数から決まらない値テンプレートは、本体が読まない（読むなら宣言の所でエラー）ので、宣言のものと同じ値だと思ってよい
            let same = !f.values.is_empty() && f.values.len() == m.values.len();
            if same && self.try_call(&st, c, m, f, &omitted, true).is_none() {
                continue;
            }
            return Some(explained(p, what, f, m));
        }
        None
    }

    /// 宣言 `m` と実装 `f` の両方に既定値があって、同じ値だとは分からない仮引数。
    fn other_defaults(&mut self, m: &FnInfo, f: &FnInfo) -> Vec<usize> {
        let mut out = Vec::new();
        // protocol を通す呼び出しは、引数を省けない
        if m.class.as_deref().and_then(|c| self.tables.ifaces.get(c)).is_some_and(|c| c.iface == Some(Iface::Protocol)) {
            return out;
        }
        for (i, (p, q)) in m.params.iter().zip(&f.params).enumerate() {
            let Some(d) = &p.default else { continue };
            let mut code = |e: &Expr, module: &Rc<str>| {
                let env = super::super::flow::Env { module: Rc::clone(module), ..Default::default() };
                self.decl_value(e, &env).map(|v| self.code_of(v))
            };
            let have = code(d, &m.module);
            let same = have.is_some() && q.default.as_ref().is_some_and(|e| code(e, &f.module) == have);
            if !same {
                out.push(i);
            }
        }
        out
    }

    /// `m` の許す呼び出し（`omitted` の引数は省く）で `f` を呼び、見つかった最初の問題を返す。`named`: 値テンプレートを、同じ順に並ぶ
    /// `m` のものだと決めて呼ぶ。
    fn try_call(&mut self, st: &State, c: &Rc<ClassInfo>, m: &FnInfo, f: &Rc<FnInfo>, omitted: &[usize], named: bool) -> Option<ProblemKind> {
        let before = self.problems.len();
        let outer = self.self_class.replace(Rc::clone(c));
        let mut st = st.clone();
        self.quiet += 1;
        let (env, vals) = self.param_values(m, Some(&c.name));
        self.quiet -= 1;
        self.assume_declared(&mut st, m, &env, &vals);
        for (i, p) in m.params.iter().enumerate() {
            let v = vals[i];
            // 省いた引数は、`m` で照らす時には `m` の既定値だと思われている
            if omitted.contains(&i) {
                let of = super::super::flow::Env { module: Rc::clone(&m.module), ..Default::default() };
                if let Some(d) = p.default.as_ref().and_then(|d| self.decl_value(d, &of)) {
                    let (a, b, t) = (self.code_of(v), self.code_of(d), self.info(v).ty.clone());
                    let same = self.terms.same(&a, &b, t.as_deref());
                    st.assume(same);
                }
            }
            let shape = p.ty.as_deref().filter(|t| t.refined()).and(self.info(v).shape.clone());
            let mut decl = VarDecl { shape, ty: self.info(v).ty.clone(), ..VarDecl::new(&p.name, true) };
            (decl.open, decl.owner) = (Open::Contents, Owner::Shared);
            st.declare(decl, v);
        }
        let problem = self.unkept(m, f).or_else(|| {
            let at = At(Span::unknown());
            let exprs: Vec<Expr> = m.params.iter().map(|p| at.ident(&p.name)).collect();
            let bound = usize::from(!m.is_static && !m.params.is_empty());
            let mut args = Vec::new();
            for (i, p) in m.params.iter().enumerate().skip(bound).filter(|(i, _)| !omitted.contains(i)) {
                // 省いた引数の後は、名前で渡す
                let name = f.params.get(i).filter(|_| omitted.iter().any(|k| *k < i)).map(|q| &*q.name);
                args.push(Arg { name, expr: &exprs[i], val: vals[i], loose: p.variadic });
            }
            let explicit: Vec<ValueId> = if named { m.values.iter().map(|n| env.values[n]).collect() } else { Vec::new() };
            let this = (bound == 1).then(|| vals[0]);
            let (v, _) = self.apply(&mut st, f, this, exprs.first().filter(|_| bound == 1), &explicit, &args, None);
            if let Some(t) = m.ret.clone().filter(|t| t.refined() && self.problems.len() == before) {
                self.typed_result(f, v);
                let want = self.shape_of(&t, &env);
                self.check_fits(&st, v, &want, None, "the result");
            }
            None
        });
        let found = self.problems.split_off(before.min(self.problems.len()));
        self.self_class = outer;
        problem.or_else(|| found.into_iter().next().map(|p| p.kind))
    }

    /// 実装 `f` が、呼ばれている間も成り立つと思っている `mut` の仮引数の条件のうち、宣言 `m` に書いていないもの（`m` の呼び出しでは、
    /// ほかから書き換えられないことを照らさない）。
    fn unkept(&mut self, m: &FnInfo, f: &FnInfo) -> Option<ProblemKind> {
        for (k, (p, q)) in m.params.iter().zip(&f.params).enumerate() {
            if !q.mutable || !q.ty.as_deref().is_some_and(Ty::refined) {
                continue;
            }
            let (Some(needs), declared) = (self.param_shape(f, k).filter(Shape::breakable), self.param_shape(m, k)) else { continue };
            if loses(&needs, declared.as_ref(), true).is_some() {
                let what = format!("argument `{}` of `{}` must keep the length and the value templates of its type during the call", p.name, f.shown);
                return Some(ProblemKind::Unproven { what, got: format!("`{}` does not declare them", m.shown) });
            }
        }
        None
    }
}

/// 実装の呼び出しで見つけた問題 `p` を、宣言の所の問題として言い直す。
fn explained(p: ProblemKind, what: String, f: &FnInfo, m: &FnInfo) -> ProblemKind {
    use ProblemKind as P;
    match p {
        P::Fails { what: need, got } | P::Unproven { what: need, got } => {
            let got = got.strip_suffix(" (check it with `if` first)").unwrap_or(&got);
            P::Unproven { what, got: format!("{need}, but {got}") }
        }
        P::Undetermined { value, hint, .. } => P::Unproven { what, got: format!("the value template `{value}` of `{}` is not determined; {hint}", f.shown) },
        P::Core(k) => P::Unproven { what, got: k.detail() },
        P::Resize { place, op } => P::Resize { place, op: format!("{op}, which implements `{}`,", m.shown) },
        // 宣言の書き方の誤り（もう、そのままの文面で分かる）
        p @ (P::BadExpr { .. } | P::BadPlace { .. } | P::Lost { .. } | P::BadTag { .. }) => p,
    }
}
