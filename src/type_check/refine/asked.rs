// type_check/refine/asked.rs — 前提条件に書いた、関数の呼び出し・`in`・`is`（dependent_types_plan.md の 9-3）。
//
// `{is_even(n)}` は、呼ぶ前に `if is_even(n):` で確かめた答えが、呼ばれた側でも同じであることに頼る。同じ引数ならいつも同じ答えになる
// 呼び出しに 1 つの記号（[`Term::Call`]）を付ければ、確かめた条件と求める条件は同じ式になり、判定器は記号の中身を知らなくてよい。
//
//   - 記号を付けるのは、条件のどこかに名前を書いた関数の呼び出しだけ（`Reach::asked`）。ほかのプログラムの検査は変わらない。
//   - 付けてよいか: 結果が引数だけで決まり（`reach/pure.rs`）、引数の値が、番号（`codes.rs`）が同じなら区別できないこと。
//   - 条件の式は、仮引数だけが見える所で走らせる（[`Flow::decl_run`]）。宣言の所で 2 度走らせて、同じ答えになる式だけを許す
//     （[`Flow::settles`]）ので、決まらない呼び出しを黙って通すことは無い。
//
// ⚠ `new_type` の値は、元の型の所へは値の部分だけが入る（`Meter(1.0)` は `float` の仮引数の中では `1.0`）のに、値の番号は同じ。型を
//   見分けるもの（`is`・`str(x)`・組み込みの関数）では、`new_type` の値の答えを元の型の値の答えと混ぜない。

use std::rc::Rc;

use super::calls::Arg;
use super::codes::Lit;
use super::coded::Equality;
use super::flow::{Env, Flow};
use super::linear::{Cond, Poly};
use super::lower::needs_types;
use super::reach::is_plain_builtin;
use super::sigs::{ClassInfo, FnInfo};
use super::state::{State, VarDecl};
use super::terms::{Answer, Term, Terms, ValueId};
use super::ty::Shape;
use super::value::{Kind, Seq};
use crate::ast::{BinOp, Expr, UnaryOp};
use crate::token::Span;
use crate::type_check::types::InferredType as T;
use crate::type_check::TypeChecker;

/// 条件の中の呼び出しから、その関数の条件へ、さらに……とたどる深さの上限（`fn f(..) {f(..) == 1}`）。
const MAX_NEST: u32 = 4;

/// 条件が分からない容器のリテラルと比べるとき、並べて書く数の上限。
const MAX_KEYS: usize = 16;

/// `new_type` の値についての型テストの答えに付ける印。
const VIEWED: &str = " (new type)";

pub(super) const NOT_SETTLED: &str =
    "its answer is not decided by the parameters alone; write the test as a function `fn ok(..) -> bool` that uses only its parameters, and call it here";

/// 走らせて答えを求める条件（`and` / `or` / `not` でつないだものの 1 つ 1 つ）か。
pub(super) fn is_asked(e: &Expr) -> bool {
    let joins = matches!(
        e,
        Expr::Bool(_) | Expr::UnaryOp { op: UnaryOp::Not, .. } | Expr::BinOp { op: BinOp::And | BinOp::Or, .. }
    );
    !joins && needs_types(e)
}

impl<'a> Flow<'a> {
    // ── 条件の式を走らせる ──────────────────────────────────────────────────────

    /// 条件の式 `e` を、仮引数の値が `env` のときに走らせた値。
    pub(super) fn decl_run(&mut self, e: &Expr, env: &Env) -> ValueId {
        if self.asking >= MAX_NEST {
            return self.unknown();
        }
        let mut st = self.decl_state(env);
        self.quiet += 1;
        let v = self.eval_in(&mut st, e, env);
        self.quiet -= 1;
        v
    }

    /// 条件から見える名前だけがある状態。値テンプレートは、同じ名前の仮引数より先に見る。
    fn decl_state(&self, env: &Env) -> State {
        let mut st = State::default();
        let names = env.names.iter().map(|(n, v)| (&**n, *v));
        for (n, v) in names.chain(env.values.iter().map(|(n, v)| (n.as_str(), *v))) {
            st.declare(VarDecl { ty: self.info(v).ty.clone(), ..VarDecl::new(n, false) }, v);
        }
        st
    }

    /// 宣言したモジュールの中で、式 `e` を評価する。
    fn eval_in(&mut self, st: &mut State, e: &Expr, env: &Env) -> ValueId {
        let other = *env.module != *self.module;
        let toplevel = other.then(|| std::mem::take(&mut self.toplevel));
        let module = std::mem::replace(&mut self.module, Rc::clone(&env.module));
        let values = std::mem::replace(&mut self.values, env.values.clone());
        let class = self.self_class.take();
        let prev = self.reg.scopes.enter(&env.module);
        self.asking += 1;
        let v = self.eval(st, e);
        self.asking -= 1;
        self.reg.scopes.leave(prev);
        (self.module, self.values, self.self_class) = (module, values, class);
        if let Some(t) = toplevel {
            self.toplevel = t;
        }
        v
    }

    /// 走らせた値のうち、いつも同じになるもの。
    pub(super) fn decl_settled(&mut self, e: &Expr, env: &Env) -> Option<ValueId> {
        let (a, b) = (self.decl_run(e, env), self.decl_run(e, env));
        (self.code_of(a) == self.code_of(b)).then_some(a)
    }

    /// 条件の式 `e` の答えが、仮引数だけから決まるか。決まらなければ、その理由（分かれば）。
    pub(super) fn settles(&mut self, e: &Expr, env: &Env) -> Result<(), Option<String>> {
        self.unkeyed = None;
        let (a, b) = (self.decl_run(e, env), self.decl_run(e, env));
        let why = self.unkeyed.take();
        // 型引数の値は、具体化した所で見る
        if env.names.values().chain(env.values.values()).any(|v| self.type_of_value(*v).is_some_and(|t| self.is_type_param(&t))) {
            return Ok(());
        }
        match (&self.info(a).cond, &self.info(b).cond) {
            (Some(p), Some(q)) if p == q && !p.has_opaque() => Ok(()),
            (Some(_), Some(_)) => Err(why),
            _ => Err(why.or_else(|| Some("it is not a condition (compare values, or use a `bool` value)".to_string()))),
        }
    }

    /// 条件の中で呼ぶ関数の、前提条件と値テンプレートを照らす（`{len(xs) > 0 and head(xs) == 1}` の `head`）。前の条件は成り立っている。
    pub(super) fn check_calls_in(&mut self, conds: &[Expr], env: &Env) {
        if self.quiet > 0 {
            return;
        }
        let mut st = self.decl_state(env);
        for c in conds {
            let v = self.eval_in(&mut st, c, env);
            let known = self.info(v).cond.clone().unwrap_or(Cond::Opaque);
            st.assume(known);
        }
    }

    /// 条件の中の式の答えが、引数だけでは決まらない（最初の理由を残す）。
    pub(super) fn undecided(&mut self, why: impl FnOnce() -> String) {
        if self.asking > 0 {
            self.unkeyed.get_or_insert_with(why);
        }
    }

    // ── 呼び出しの記号 ──────────────────────────────────────────────────────────

    /// 関数 `f` の呼び出しの記号。条件に名前を書いていないか、引数だけでは結果が決まらなければ `None`。
    pub(super) fn call_key(&mut self, f: &Rc<FnInfo>, this: Option<ValueId>, recv: Option<&Expr>, env: &Env) -> Option<Poly> {
        let name = f.name.split('[').next().unwrap_or_default();
        if !self.reach.asked.names.contains(name) {
            return None;
        }
        let viewed = this.filter(|_| !f.is_static).is_some_and(|v| self.is_viewed(v, recv.and_then(|e| self.type_at(e))));
        let ps = match viewed {
            true => Err("it is a method of a `new_type` value".to_string()),
            false => self.call_codes(f, env, 0),
        };
        match ps {
            Ok(ps) => {
                let answer = match f.ret_ann.as_deref().and_then(|a| self.type_in(a, &f.module)).as_deref() {
                    Some(T::Bool) => Answer::Bit,
                    Some(T::UInt) => Answer::Count,
                    _ => Answer::Other,
                };
                Some(self.terms.called(&self.key_of(f, name), ps, answer))
            }
            Err(why) => {
                self.undecided(|| format!("the result of `{}` is not decided by its arguments alone: {why}", f.shown));
                None
            }
        }
    }

    /// 記号の名前。メソッドは、受け手の値からクラスが決まるので、名前だけにする。
    fn key_of(&self, f: &Rc<FnInfo>, name: &str) -> String {
        let nth = |fs: Option<&Vec<Rc<FnInfo>>>| match fs {
            Some(fs) if fs.len() > 1 => fs.iter().position(|g| Rc::ptr_eq(f, g)).map_or(String::new(), |k| format!("#{k}")),
            _ => String::new(),
        };
        match &f.class {
            Some(c) => {
                let of = self.tables.classes.get(c.as_str()).or_else(|| self.tables.ifaces.get(c.as_str()));
                let k = nth(of.and_then(|c| c.methods.get(&f.name)));
                if f.is_static { format!("{c}.{name}{k}") } else { format!(".{name}{k}") }
            }
            None => {
                let q = self.tables.declared_name(&f.module, &f.name);
                let k = nth(self.tables.fns.get(&q));
                format!("{q}{k}")
            }
        }
    }

    /// 呼び出しの引数（`skip` 番目から）と値テンプレートの番号。番号が同じでも結果が違いうるなら、その理由。
    fn call_codes(&mut self, f: &Rc<FnInfo>, env: &Env, skip: usize) -> Result<Vec<Poly>, String> {
        if f.is_class_method {
            return Err("it is a class method".to_string());
        }
        for p in &f.params[skip..] {
            if p.variadic {
                return Err("it takes any number of arguments".to_string());
            }
            // 自動の `__init__` の `mut` の仮引数は、フィールドに入れるだけ
            if p.mutable && !f.generated {
                return Err(format!("it may change its argument `{}`", p.name));
            }
        }
        let own = |p: &&super::sigs::ParamInfo| !(&*p.name == "self" && f.class.is_some() && !f.is_static);
        let anns = f.params[skip..].iter().filter(own).map(|p| p.ann.as_deref()).chain((skip == 0).then_some(f.ret_ann.as_deref()));
        for a in anns {
            let Some(t) = a.and_then(|a| self.type_in(a, &f.module)) else { return Err("its type is not known".to_string()) };
            if let Some(why) = self.reach.unclear(&t) {
                return Err(why);
            }
        }
        if let Some(why) = self.reach.unsteady(f) {
            return Err(why);
        }
        let mut out = Vec::with_capacity(f.params.len());
        for p in &f.params[skip..] {
            let Some(v) = env.names.get(&p.name).copied() else { return Err("the arguments are spread with `*` / `**`".to_string()) };
            out.push(self.clear_code(v)?);
        }
        for n in f.values.iter() {
            let Some(v) = env.values.get(n).copied() else { return Err(format!("`{n}` is not known")) };
            out.push(self.clear_code(v)?);
        }
        Ok(out)
    }

    /// 値の番号。番号が同じでも違いの見える値（要素の順の違う `set` など）なら、その理由。
    fn clear_code(&mut self, v: ValueId) -> Result<Poly, String> {
        let p = self.code_of(v);
        match self.terms.blurred(&p) {
            true => Err(format!("{} may be written in another way that compares equal (the order of a set or a dict, or `-0.0`)", self.terms.show(&p))),
            false => Ok(p),
        }
    }

    /// 記号 `p` の値。`r` は、記号を使わずに求めた同じ値（長さなどが分かっている）。
    pub(super) fn answered(&mut self, st: &mut State, p: &Poly, t: Option<&T>, r: ValueId) -> ValueId {
        let t = t.filter(|t| !matches!(t, T::Unresolved)).map(|t| Rc::new(t.clone()));
        let w = self.value_of_code(p, t.as_ref());
        let known = self.info(r).clone();
        if let Some(n) = known.len {
            self.need_len(w);
            // ⚠ `st` で分かっていることを使って求めた長さなので、値には書き込まない
            if let Some(m) = self.info(w).len.clone().filter(|m| *m != n) {
                st.assume(Cond::eq(&m, &n));
            }
        }
        let i = self.info_mut(w);
        if i.kind == Kind::Unknown {
            i.kind = known.kind;
        }
        i.seq = i.seq.take().or(known.seq);
        i.items = i.items.take().or(known.items);
        if known.shape.as_deref().is_some_and(Shape::refined) {
            let i = self.info_mut(r);
            (i.code, i.content) = (Some(p.clone()), Some(w));
            return r;
        }
        w
    }

    /// 組み込みの関数 `name`・組み込みの値 `recv` のメソッド `name` の結果 `r` に記号を付ける。`before`: 呼ぶ前の値の数。
    pub(super) fn keyed_builtin(&mut self, st: &mut State, e: &Expr, name: &str, recv: Option<(&Expr, ValueId)>, args: &[Arg], r: ValueId, before: usize) -> ValueId {
        if !self.reach.asked.names.contains(name) || self.is_decided(r, before) {
            return r;
        }
        match self.builtin_codes(name, recv, args) {
            Ok((key, ps)) => {
                let t = self.type_at(e);
                let count = self.info(r).int.as_ref().and_then(Poly::as_atom).is_some_and(|a| matches!(self.terms.term(a), Term::Count(_)));
                let answer = match t {
                    Some(T::Bool) => Answer::Bit,
                    Some(T::UInt) => Answer::Count,
                    _ if count => Answer::Count,
                    _ => Answer::Other,
                };
                let p = self.terms.called(&key, ps, answer);
                self.answered(st, &p, t, r)
            }
            Err(why) => {
                self.undecided(|| format!("the result of `{name}` is not decided by its arguments alone: {why}"));
                r
            }
        }
    }

    /// 値 `v` が、呼ぶ前からあった値（番号 `before` より前）だけで決まっているか。
    fn is_decided(&self, v: ValueId, before: usize) -> bool {
        let old = |a: super::linear::Atom| self.terms.newest(a).is_none_or(|v| (v as usize) < before);
        let i = self.info(v);
        if (self.content_of(v) as usize) < before || i.is_none {
            return true;
        }
        if let Some(p) = i.code.as_ref().or(i.int.as_ref()) {
            return p.atoms().all(old);
        }
        if let Some(c) = &i.cond {
            let mut atoms = std::collections::BTreeSet::new();
            c.collect_atoms(&mut atoms);
            return atoms.into_iter().all(old);
        }
        i.items.as_ref().is_some_and(|items| items.iter().all(|e| self.is_decided(*e, before)))
    }

    /// 組み込みの呼び出しの記号の名前と、引数の番号。
    fn builtin_codes(&mut self, name: &str, recv: Option<(&Expr, ValueId)>, args: &[Arg]) -> Result<(String, Vec<Poly>), String> {
        if recv.is_some() && TypeChecker::MUTATING_COLLECTION_METHODS.contains(&name) {
            return Err("it changes the value it is called on".to_string());
        }
        if recv.is_none() && (!is_plain_builtin(name) || name == "type") {
            return Err("it may give another result for the same arguments".to_string());
        }
        if args.iter().any(|a| a.loose) {
            return Err("the arguments are spread with `*` / `**`".to_string());
        }
        let mut named: Vec<&Arg> = args.iter().filter(|a| a.name.is_some()).collect();
        named.sort_by_key(|a| a.name);
        let mut key = if recv.is_some() { format!(".{name}") } else { format!(":{name}") };
        named.iter().filter_map(|a| a.name).for_each(|n| key.extend([",", n]));
        let given = args.iter().filter(|a| a.name.is_none()).chain(named).map(|a| (a.expr, a.val));
        let mut out = Vec::new();
        for (i, (e, v)) in recv.into_iter().chain(given).enumerate() {
            let Some(t) = self.reach.type_of(e) else { return Err(format!("the type of `{}` is not known", crate::dep_syntax::shown(e))) };
            // `isinstance(x, C)` の `C`
            let class = i > 0 && matches!(name, "isinstance" | "issubclass");
            let why = match class {
                true => names_uint(&t).then(|| "whether a value is a `uint` is not kept when it is passed as an `int`".to_string()),
                false => self.reach.unclear(&t).or_else(|| self.reach.unsteady_in(name, &t)),
            };
            if let Some(why) = why {
                return Err(why);
            }
            if self.is_viewed(v, Some(&t)) {
                return Err("it is given a `new_type` value, which becomes a value of the base type when it is passed".to_string());
            }
            out.push(self.clear_code(v)?);
        }
        Ok((key, out))
    }

    /// 条件に書いたクラスのインスタンス `new`: 同じ引数から作ったものは、中身も同じ。
    pub(super) fn key_instance(&mut self, c: &ClassInfo, f: &Rc<FnInfo>, env: &Env, new: ValueId) {
        let bare = c.name.rsplit('.').next().and_then(|n| n.split('[').next()).unwrap_or_default();
        if !self.reach.asked.names.contains(bare) || self.info(new).code.is_some() {
            return;
        }
        let ps = match self.call_codes(f, env, 1) {
            Ok(ps) => ps,
            Err(why) => return self.undecided(|| format!("the new `{}` is not decided by its arguments alone: {why}", c.name)),
        };
        let args = self.info(new).args.values().cloned();
        let ps = ps.into_iter().chain(args).collect();
        let p = self.terms.called(&c.name, ps, Answer::Other);
        self.info_mut(new).code = Some(p.clone());
        self.coded.entry(p).or_insert(new);
    }

    // ── `is` ────────────────────────────────────────────────────────────────────

    /// `new_type` の値（かもしれないもの）として見ているか。
    fn is_viewed(&self, v: ValueId, seen: Option<&T>) -> bool {
        seen.is_some_and(|t| self.reach.names_new_type(t)) || self.type_of_value(v).is_some_and(|t| self.reach.names_new_type(&t))
    }

    /// 型テスト `v is t` の答え。`seen`: 型検査が、ここで `v` に付けた型。
    pub(super) fn type_test(&mut self, v: ValueId, t: &str, seen: Option<&T>) -> Cond {
        let module = Rc::clone(&self.module);
        let want = self.type_in(t, &module);
        let name = want.as_deref().map_or(t.to_string(), bare_name);
        let own = self.type_of_value(v);
        let viewed = self.is_viewed(v, seen);
        if let (true, Some(want)) = (self.asking > 0, &want) {
            if viewed || names_uint(want) || self.reach.names_new_type(want) {
                self.undecided(|| format!("whether a value is a `{t}` is not kept when it is passed (a `new_type` value becomes a value of its base type, and a `uint` an `int`)"));
                let v = self.opaque_bool();
                return self.info(v).cond.clone().unwrap_or(Cond::Opaque);
            }
            match own.as_deref().and_then(|own| self.static_is(own, want)) {
                Some(true) => return Cond::True,
                Some(false) => return Cond::False,
                None => {}
            }
        }
        // 型は中身の性質なので、写しとも共有する
        let root = self.content_of(v);
        if let (true, false, Some(T::Union(ts))) = (self.reach.asked.tests, viewed, own.as_deref()) {
            self.one_of(root, ts);
        }
        let test = test_term(root, name, viewed);
        if let (false, Some(want)) = (viewed, &want) {
            self.tie_values(v, want, &test);
        }
        self.flag(test)
    }

    /// trait の値として見ている `v` が、型テスト `test` のとおりクラス `want` のものなら、trait の値テンプレートはそのクラスが
    /// 基底に書いた値（`class V3(Vector<|3|>)` の `N` は `3`）。それを `test` の記号に付ける。
    fn tie_values(&mut self, v: ValueId, want: &T, test: &Term) {
        let Some(c) = self.info_of(want).filter(|c| !c.derived.is_empty()) else { return };
        let i = self.info(v);
        if !i.wide {
            return;
        }
        // 前の枝で、ほかのクラスのものとして見たままかもしれない
        let seen: Vec<Rc<ClassInfo>> = i.class.iter().chain(i.views.iter().map(|w| &w.class)).filter(|s| s.iface.is_some()).cloned().collect();
        let own = self.args_as(v, &c);
        let holds = self.terms.poly(test.clone());
        for t in seen {
            let wide = self.args_as(v, &t);
            for d in c.derived.iter().filter(|d| *d.of == *t.name) {
                if let Some((a, b)) = wide.get(&d.name).zip(own.get(&d.name)) {
                    self.terms.link(test.clone(), Cond::Or(vec![Cond::eq(&holds, &Poly::constant(0)), Cond::eq(a, b)]));
                }
            }
        }
    }

    /// 値 `v` の型は、両立しない型 `ts` のどれかちょうど 1 つ。
    fn one_of(&mut self, v: ValueId, ts: &[T]) {
        let apart = |i: usize, t: &T| ts[i + 1..].iter().all(|u| self.static_is(t, u) == Some(false) && self.static_is(u, t) == Some(false));
        if !ts.iter().enumerate().all(|(i, t)| apart(i, t)) {
            return;
        }
        let tests: Vec<Term> = ts.iter().map(|t| test_term(v, bare_name(t), false)).collect();
        let mut sum = Poly::default();
        for t in &tests {
            let bit = self.terms.poly(t.clone());
            let Some(s) = sum.add(&bit) else { return };
            sum = s;
        }
        let one = Cond::eq(&sum, &Poly::constant(1));
        tests.into_iter().for_each(|t| self.terms.link(t, one.clone()));
    }

    /// 型 `own` の値が `want` のものか。`own` だけでは決まらなければ `None`。
    fn static_is(&self, own: &T, want: &T) -> Option<bool> {
        let vague = |t: &T| names_uint(t) || self.reach.names_new_type(t);
        if vague(own) || vague(want) {
            return None;
        }
        let class = |n: &str| self.class_named(n).is_some() || self.reg.enum_members(n).is_some();
        match (own, want) {
            (_, T::NamedInstance(n)) if n == "object" => Some(true),
            (_, T::Union(ts)) => {
                let all: Vec<Option<bool>> = ts.iter().map(|t| self.static_is(own, t)).collect();
                if all.contains(&Some(true)) { Some(true) } else { all.iter().all(|a| *a == Some(false)).then_some(false) }
            }
            (T::Union(ts), _) => {
                let mut all = ts.iter().map(|t| self.static_is(t, want));
                let first = all.next()??;
                all.all(|a| a == Some(first)).then_some(first)
            }
            (T::NamedInstance(a), T::NamedInstance(b)) => {
                let (a, b) = (self.reg.resolve(a), self.reg.resolve(b));
                match () {
                    _ if a == b => Some(true),
                    // trait・例外の値は、それを実装する（それから派生する）どのクラスのものでもありうる
                    _ if !class(&a) => None,
                    _ if class(&b) => Some(false),
                    _ if self.reg.is_known_trait(&b) => Some(self.tc.class_implements_trait(&a, &b)),
                    _ => None,
                }
            }
            (T::NamedInstance(a), T::None) => (class(a) || self.reg.is_known_trait(a)).then_some(false),
            (T::NamedInstance(a), w) => (class(a) && builtin_head(w).is_some()).then_some(false),
            (o, T::NamedInstance(b)) => (class(b) && builtin_head(o).is_some()).then_some(false),
            (o, w) => Some(builtin_head(o)? == builtin_head(w)?),
        }
    }

    // ── `in` ────────────────────────────────────────────────────────────────────

    /// `x in c`。`a` は `x` の値、`tx` / `tc` はここでの型。
    pub(super) fn membership(&mut self, st: &mut State, a: ValueId, c: ValueId, tx: Option<&T>, tc: Option<&T>, at: Option<&Span>) -> Cond {
        if self.reach.asked.contains {
            if let Some(fs) = self.info(c).class.as_ref().and_then(|c| c.methods.get("__contains__")).cloned() {
                let none = Expr::None;
                let v = self.special_call(st, &fs, c, &[Arg::plain(&none, a)], at);
                return self.info(v).cond.clone().unwrap_or(Cond::Opaque);
            }
        }
        self.contains(a, c, tx, tc)
    }

    fn contains(&mut self, a: ValueId, c: ValueId, tx: Option<&T>, tc: Option<&T>) -> Cond {
        let (x, y) = (self.info(a).clone(), self.info(c).clone());
        // `x in d.keys()`
        if let Some(Seq::Keys(d)) = y.seq {
            return self.contains(a, d, tx, None);
        }
        if let (Some(i), Some(Seq::Range { start, stop, step })) = (&x.int, &y.seq) {
            let (lo, hi) = if *step > 0 { (Cond::le(start, i), Cond::lt(i, stop)) } else { (Cond::le(i, start), Cond::lt(stop, i)) };
            let mut all = vec![lo, hi];
            if step.abs() != 1 {
                let by = i.sub(start).zip(step.checked_abs());
                let rest = by.and_then(|(d, k)| self.terms.floor_mod(d, Poly::constant(k)));
                all.push(match rest {
                    Some(r) => Cond::eq(&r, &Poly::default()),
                    None => self.opaque_cond(),
                });
            }
            return Cond::And(all);
        }
        if let Some(items) = y.items.clone().filter(|items| (1..=8).contains(&items.len())) {
            if let Some(each) = self.equals_any(a, &items) {
                return Cond::Or(each);
            }
        }
        if let Some(keys) = self.known_keys(a, c) {
            if let Some(each) = self.equals_any(a, &keys) {
                return Cond::Or(each);
            }
        }
        if let Some(b) = self.in_text(a, c) {
            return b;
        }
        let hit = match self.reach.asked.contains {
            true => match self.member_flag(a, c, tx, tc) {
                Ok(hit) => hit,
                Err(why) => {
                    self.undecided(|| why);
                    self.opaque_cond()
                }
            },
            false => self.opaque_cond(),
        };
        // 空の容器には何も入っていない（空の文字列は、どの文字列にも入っている）
        match &y.len {
            Some(n) if y.kind != Kind::Text => Cond::And(vec![hit, Cond::lt(&Poly::default(), n)]),
            _ => hit,
        }
    }

    fn opaque_cond(&mut self) -> Cond {
        let v = self.opaque_bool();
        self.info(v).cond.clone().unwrap_or(Cond::Opaque)
    }

    /// 値 `a` が、`items` のそれぞれと等しいという条件。要素との比べ方は `==` と同じ。ただし、違う型の要素とは等しくない（`1` と `1.0`）。
    fn equals_any(&mut self, a: ValueId, items: &[ValueId]) -> Option<Vec<Cond>> {
        let own = self.type_of_value(a).filter(|t| !matches!(**t, T::Unresolved))?;
        items.iter().map(|e| if self.type_of_value(*e).as_ref() == Some(&own) { self.compared(&BinOp::Eq, a, *e, None, None) } else { None }).collect()
    }

    /// 中身の決まっている `list` / `set` の要素か `dict` の鍵（条件に `in` を書いたプログラムだけ）。
    fn known_keys(&mut self, a: ValueId, c: ValueId) -> Option<Vec<ValueId>> {
        if !self.reach.asked.contains {
            return None;
        }
        let p = self.known_code(c)?;
        let Some(Lit::Items(g, ks)) = self.terms.lit_of(&p) else { return None };
        let step = if *g == super::codes::Group::Dict { 2 } else { 1 };
        let keys: Vec<i128> = ks.iter().step_by(step).copied().collect();
        let decided = self.known_code(a).is_some_and(|p| p.as_const().is_some());
        if keys.is_empty() || (keys.len() > MAX_KEYS && !decided) {
            return None;
        }
        Some(keys.into_iter().map(|k| self.value_of_code(&Poly::constant(k), None)).collect())
    }

    /// 決まっている文字列（bytes）どうしの `in`。
    fn in_text(&self, a: ValueId, c: ValueId) -> Option<Cond> {
        let (p, q) = (self.known_code(a)?, self.known_code(c)?);
        let hit = match (self.terms.lit_of(&p)?, self.terms.lit_of(&q)?) {
            (Lit::Str(x), Lit::Str(y)) => y.contains(x.as_str()),
            (Lit::Bytes(x), Lit::Bytes(y)) => x.is_empty() || y.windows(x.len()).any(|w| w == x),
            _ => return None,
        };
        Some(if hit { Cond::True } else { Cond::False })
    }

    /// `x in c` の答えの記号。番号が同じでも答えが違いうるなら、その理由。
    fn member_flag(&mut self, a: ValueId, c: ValueId, tx: Option<&T>, tc: Option<&T>) -> Result<Cond, String> {
        let known = |f: &Self, v: ValueId, t: Option<&T>| {
            t.filter(|t| !matches!(t, T::Unresolved)).cloned().or_else(|| f.type_of_value(v).map(|t| (*t).clone()))
        };
        let (Some(x), Some(y)) = (known(self, a, tx), known(self, c, tc)) else {
            return Err("the types of the two sides of `in` are not known".to_string());
        };
        let Some(e) = member_type(&y) else { return Err(format!("the checker does not know what `in` tells about a value of type `{y}`")) };
        for t in [&x, &e] {
            if self.reach.names_new_type(t) || self.equality(t, 0) < Equality::Repeats {
                return Err(format!("the checker does not know what `==` tells about two `{t}` values, and `in` compares them"));
            }
        }
        let (p, q) = (self.code_of(a), self.code_of(c));
        Ok(self.flag(Term::In(p, q)))
    }

    /// 値 `x` が容器 `c` の要素（`dict` の鍵）だと分かった。`t`: 容器の、ここでの型。
    pub(super) fn note_member(&mut self, st: &mut State, x: ValueId, c: ValueId, t: Option<&T>) {
        if !self.reach.asked.contains {
            return;
        }
        let own = t.filter(|t| !matches!(t, T::Unresolved)).cloned().or_else(|| self.type_of_value(c).map(|t| (*t).clone()));
        let Some(e) = own.as_ref().and_then(member_type) else { return };
        if !self.info(x).typed() {
            self.info_mut(x).ty = Some(Rc::new(e.clone()));
        }
        // `NaN` は、入っていても `in` では見つからない
        if self.equality(&e, 0) == Equality::Exact {
            let hit = self.contains(x, c, Some(&e), own.as_ref());
            st.assume(hit);
        }
    }

    /// 容器 `old` に要素を足して `new` になった。入っていたものは、足した後も入っている。
    pub(super) fn note_grown(&mut self, st: &mut State, old: ValueId, new: ValueId) {
        if !self.reach.asked.contains || old == new {
            return;
        }
        let Some(p) = self.known_code(old) else { return };
        let q = self.code_of(new);
        for (x, was) in self.terms.members_of(&p) {
            let is = self.flag(Term::In(x, q.clone()));
            st.assume(Cond::Or(vec![Cond::ne(&was, &Poly::constant(1)), is]));
        }
    }
}

/// 型テストの記号。
pub(super) fn test_term(v: ValueId, name: String, viewed: bool) -> Term {
    Term::Is(v, if viewed { name + VIEWED } else { name })
}

/// 型テストで見る型の名前（容器の要素の型は見ない）。
pub(super) fn bare_name(t: &T) -> String {
    match t {
        T::ListOf(_) => T::List.to_string(),
        T::SetOf(_) => T::Set.to_string(),
        T::FrozenSetOf(_) => T::FrozenSet.to_string(),
        T::DictOf(..) => T::Dict.to_string(),
        T::Tuple(_) => T::TupleAny.to_string(),
        t => t.to_string(),
    }
}

/// 型の中のどこかに `uint` があるか。
fn names_uint(t: &T) -> bool {
    let mut hit = false;
    t.for_each_type(&mut |t| hit |= matches!(t, T::UInt));
    hit
}

/// 組み込みの値の型の、実行時の種類。ほかの種類の値も入りうる型と、追わない型は `None`。
fn builtin_head(t: &T) -> Option<&'static str> {
    Some(match t {
        T::Int => "int",
        T::Float => "float",
        T::Complex => "complex",
        T::Str => "str",
        T::Bytes => "bytes",
        T::Bool => "bool",
        T::None => "None",
        T::List | T::ListOf(_) => "list",
        T::Set | T::SetOf(_) => "set",
        T::FrozenSet | T::FrozenSetOf(_) => "frozenset",
        T::Dict | T::DictOf(..) => "dict",
        T::Tuple(_) | T::TupleAny => "tuple",
        _ => return None,
    })
}

/// 容器の型 `t` に `in` で尋ねるものの型。
fn member_type(t: &T) -> Option<T> {
    match t {
        T::ListOf(e) | T::FixedListOf(e) | T::SetOf(e) | T::FrozenSetOf(e) | T::DictOf(e, _) => Some((**e).clone()),
        T::Tuple(ts) => ts.first().filter(|t| ts.iter().all(|u| u == *t)).cloned(),
        T::Str | T::Bytes => Some(t.clone()),
        _ => None,
    }
}

impl Terms {
    /// 容器の番号が `c` の、`x in c` の答えの記号と `x` の番号。
    fn members_of(&self, c: &Poly) -> Vec<(Poly, Poly)> {
        self.all().filter_map(|(a, t)| if let Term::In(x, d) = t { (d == c).then(|| (x.clone(), Poly::atom(a))) } else { None }).collect()
    }
}
