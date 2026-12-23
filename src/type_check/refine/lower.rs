// type_check/refine/lower.rs — 依存型の構文を消した構文木を作る（dependent_types_plan.md の D-4・D-7・D-11）。
//
// 型検査・VM・ネイティブコンパイルは、ここで消した後の構文木だけを見る。依存型の検査（`flow`）は元の構文木を見る。node-id と
// 最上位の文の数は変えないので、型検査の注釈は両方で引ける。
//
// 値テンプレート `N` は、実行時には次のどれかになる:
//   - 引数から計算できるもの: 本体の先頭の `let N: int = len(a)`（本体が `N` を読むときだけ）
//   - 計算できないもの: 最上位の関数と自動の `__init__` は、末尾の隠れた引数 `N: int = 0`（`zeros<|3|>()` → `zeros(N = 3)`）
//   - クラスの値テンプレート: `let N: int` のフィールド
//
// タグ `tag Sorted by is_sorted` は、述語を呼ぶ静的メソッドを持つクラスになる（条件を実行時に確かめる入口と、`assume` を確かめる
// モードだけが呼ぶ）。型の中のタグと `assume` は消える。
//
// ⚠ `match` に `_` を書かない: 構文木に種類を足したら、型の文字列・式を持つかをここで決める。

use std::collections::HashSet;
use std::rc::Rc;

use super::build::{hidden_param, At};
use super::flow::{Problem, ProblemKind};
use super::sigs::{qualify, ClassInfo, FieldInfo, FnInfo, Tables, ValueTy};
use crate::ast::{Accessibility, BinOp, CallArg, CodePiece, DepExpr, DictEntry, Expr, FieldKind, MatchArm, MatchPattern, Param, SeqEntry, Stmt};
use crate::dep_syntax::{shown, CHECKED, CHECKED_SET, TAG_ASSUMED, TAG_HOLDS};
use crate::token::Span;

/// 依存型を消した結果。
pub(crate) struct Lowered {
    pub(crate) core: Vec<Stmt>,
    /// 消す前の構文木の、関数・クラスのシグネチャ
    pub(super) tables: Tables,
    /// `<| |>` を書けない場所など、消すときに見つけたもの
    pub(super) problems: Vec<Problem>,
}

/// 依存型の構文を消した写し。消すものが無ければ `None`。
///
/// 依存型の構文を 1 度も読んでいなければ、写しも作らない（使わないプログラムの時間を変えない・目標 3）。
pub(crate) fn lowered(stmts: &[Stmt]) -> Option<Lowered> {
    if !crate::dep_syntax::seen() {
        return None;
    }
    let mut core = stmts.to_vec();
    let tables = Tables::collect(stmts);
    let mut l = Lower { tables: &tables, module: Rc::from(""), class: None, method: None, depth: 0, at: None, changed: false, problems: Vec::new() };
    l.stmts(&mut core);
    let (changed, problems) = (l.changed, l.problems);
    changed.then_some(Lowered { core, tables, problems })
}

struct Lower<'t> {
    tables: &'t Tables,
    module: Rc<str>,
    /// 今のクラス
    class: Option<Rc<ClassInfo>>,
    /// 今のメソッドが `self` を持つか（クラスの値テンプレート `L` は `self.L` と読む）
    method: Option<bool>,
    /// 関数の入れ子の深さ
    depth: u32,
    /// 今の文の位置
    at: Option<Span>,
    changed: bool,
    problems: Vec<Problem>,
}

impl Lower<'_> {
    fn here(&self) -> At {
        At(self.at.clone().unwrap_or_else(Span::unknown))
    }

    fn report(&mut self, at: Option<Span>, kind: ProblemKind) {
        self.problems.push(Problem { kind, span: at.or_else(|| self.at.clone()) });
    }

    /// 型の文字列から `<| |>` とタグを除く。
    fn ty(&mut self, t: &mut String) {
        if let std::borrow::Cow::Owned(s) = self.tables.core_ann(&self.module, t) {
            *t = s;
            self.changed = true;
        }
    }

    /// `<| |>` とタグを照らす所が無い場所の型: 書いてあればエラーにする（黙って消すと、書いた条件が確かめられたように見える）。
    fn ty_without_values(&mut self, t: &mut String, place: &str) {
        let written = t.clone();
        self.ty(t);
        if *t == written {
            return;
        }
        let kind = match self.tables.ty(&self.module, &written).first_tag() {
            Some(g) => ProblemKind::BadTag { tag: g.written.clone(), why: format!("it is not checked in {place}") },
            None => ProblemKind::BadPlace { ty: written, why: format!("they are not checked in {place}") },
        };
        self.report(None, kind);
    }

    fn opt_ty_without_values(&mut self, t: &mut Option<String>, place: &str) {
        if let Some(t) = t {
            self.ty_without_values(t, place);
        }
    }

    fn opt_ty(&mut self, t: &mut Option<String>) {
        if let Some(t) = t {
            self.ty(t);
        }
    }

    /// `place`: `<| |>` を書けない関数の仮引数なら、その呼び名。
    fn params(&mut self, params: &mut [Param], place: Option<&str>) {
        for Param { name: _, mutable: _, type_ann, default, variadic: _ } in params {
            match place {
                Some(p) => self.opt_ty_without_values(type_ann, p),
                None => self.opt_ty(type_ann),
            }
            if let Some(e) = default {
                self.expr(e);
            }
        }
    }

    fn stmts(&mut self, stmts: &mut [Stmt]) {
        stmts.iter_mut().for_each(|s| self.stmt(s));
    }

    fn arms(&mut self, arms: &mut [MatchArm]) {
        for arm in arms {
            match &mut arm.pattern {
                MatchPattern::Case(e) => self.expr(e),
                // タグは `flow` が型テストとしてエラーにする
                MatchPattern::IsType(t) if self.tables.ty(&self.module, t).first_tag().is_some() => self.ty(t),
                MatchPattern::IsType(t) => self.ty_without_values(t, "a `match` arm (use `if x is ..`)"),
            }
            self.stmts(&mut arm.body);
        }
    }

    fn stmt(&mut self, s: &mut Stmt) {
        if let Some(p) = s.position() {
            self.at = Some(p.clone());
        }
        match s {
            Stmt::FnDef { .. } => {
                self.fn_def(s, None);
            }
            Stmt::ClassDef { .. } => self.class_def(s),
            Stmt::Let(_, ann, e, _) | Stmt::Const(_, ann, e, _) | Stmt::Mut(_, ann, e, _) => {
                self.opt_ty(ann);
                self.expr(e);
            }
            Stmt::Expr(e, _)
            | Stmt::LetTuple { targets: _, value: e, span: _ }
            | Stmt::Assign { value: e, .. }
            | Stmt::CompoundAssign { value: e, .. }
            | Stmt::Return(Some(e), _)
            | Stmt::Raise { exc: Some(e), span: _ }
            | Stmt::BlockReturn(e, _)
            | Stmt::LoopYield(e, _)
            | Stmt::Yield(e, _)
            | Stmt::Static(_, e, _)
            | Stmt::Quote(e)
            | Stmt::DebugLet(_, e) => self.expr(e),
            Stmt::AttrAssign { target, value, span: _ } | Stmt::AttrCompoundAssign { target, op: _, value, span: _ } => {
                self.expr(target);
                self.expr(value);
            }
            Stmt::EventSubscribe { source, handler, .. } | Stmt::EventUnsubscribe { source, handler, span: _ } => {
                self.expr(source);
                self.expr(handler);
            }
            Stmt::If { branches, else_body, span: _ } => {
                for (c, body) in branches {
                    self.expr(c);
                    self.stmts(body);
                }
                self.stmts(else_body.as_deref_mut().unwrap_or_default());
            }
            Stmt::While { cond, body, span: _ } => {
                self.expr(cond);
                self.stmts(body);
            }
            Stmt::For { targets: _, mut_targets: _, iter, body, span: _ } => {
                self.expr(iter);
                self.stmts(body);
            }
            Stmt::Match { subject, arms, span: _ } => {
                self.expr(subject);
                self.arms(arms);
            }
            Stmt::Try { body, handlers, finally_body, span: _ } => {
                self.stmts(body);
                handlers.iter_mut().for_each(|h| self.stmts(&mut h.body));
                self.stmts(finally_body.as_deref_mut().unwrap_or_default());
            }
            Stmt::Block(body) => self.stmts(body),
            Stmt::AsyncAssign { stmts, return_type, .. } => {
                self.opt_ty_without_values(return_type, "the result type of `async`");
                self.stmts(stmts);
            }
            Stmt::GenDef { params, yield_type, body, .. } => {
                self.params(params, Some("the parameters of `gen`"));
                self.opt_ty_without_values(yield_type, "the yield type of `gen`");
                self.stmts(body);
            }
            Stmt::Field { type_ann, default, kind, .. } => {
                match kind {
                    FieldKind::Const | FieldKind::StaticMut => self.ty_without_values(type_ann, "a member shared by the whole class (`const` / `static mut`)"),
                    FieldKind::Let | FieldKind::Mut => self.ty(type_ann),
                }
                if let Some(e) = default {
                    self.expr(e);
                }
            }
            Stmt::TraitDef { body, .. } => self.interface(body, "a trait"),
            Stmt::ProtocolDef { body, .. } => self.interface(body, "a protocol"),
            Stmt::EnumDef { variants, .. } => variants.iter_mut().filter_map(|(_, e)| e.as_mut()).for_each(|e| self.expr(e)),
            Stmt::NewTypeDef { name: _, original } => self.ty_without_values(original, "`new_type`"),
            Stmt::TagDef { name, span, .. } => {
                *s = self.tag_class(name, span);
                self.changed = true;
            }
            Stmt::Import { module, body, .. } | Stmt::FromImport { module, body, .. } => {
                let outer = std::mem::replace(&mut self.module, Rc::from(module.join(".")));
                let at = self.at.take();
                self.stmts(body);
                (self.module, self.at) = (outer, at);
            }
            Stmt::MetaDecorated { decorators, spans: _, target } => {
                decorators.iter_mut().for_each(|d| self.expr(d));
                self.stmt(target);
            }
            Stmt::MetaFnDef { params, return_type, body, .. } => {
                self.params(params, Some("a meta function"));
                self.opt_ty_without_values(return_type, "a meta function");
                self.stmts(body);
            }
            Stmt::Return(None, _)
            | Stmt::Raise { exc: None, span: _ }
            | Stmt::Break(_)
            | Stmt::Continue(_)
            | Stmt::Pass
            | Stmt::Freeze(..)
            | Stmt::BreakPoint { span: _ } => {}
        }
    }

    /// trait / protocol の本体: 型を通した呼び出しでは照らせないので、`<| |>` も `{..}` も書けない。
    fn interface(&mut self, body: &mut [Stmt], what: &str) {
        for s in body {
            if let Some(p) = s.position() {
                self.at = Some(p.clone());
            }
            match s {
                Stmt::FnDef { name, params, return_type, dep, .. } => {
                    if dep.take().is_some() {
                        self.changed = true;
                        let (func, why) = (name.clone(), format!("cannot be declared in {what} (a call through {what} would not check them)"));
                        self.report(None, ProblemKind::Lost { func, why });
                    }
                    self.params(params, Some(what));
                    self.opt_ty_without_values(return_type, what);
                }
                Stmt::Field { type_ann, .. } => self.ty_without_values(type_ann, what),
                _ => {}
            }
            self.stmt(s);
        }
    }

    // ── タグ ────────────────────────────────────────────────────────────────────

    /// タグの宣言を消した後のクラス。名前は取り込める（`from m import Sorted`）。
    fn tag_class(&self, name: &str, span: &Span) -> Stmt {
        let at = At(span.clone());
        let info = self.tables.tags.get(&qualify(&self.module, name));
        let test = info.and_then(|t| Some((t, self.tables.tag_test(t).ok()?)));
        let mut body = vec![Stmt::Pass];
        if let Some((t, f)) = test {
            let value = || CallArg::Positional(at.ident("value"));
            let holds = || at.call(at.ident(&t.by), vec![value()]);
            let mut add = |name: &str, params: Vec<Param>, ret: String, stmts: Vec<Stmt>| {
                let mut m = method_def(name.to_string(), params, stmts);
                if let Stmt::FnDef { is_static, return_type, .. } = &mut m {
                    (*is_static, *return_type) = (true, Some(ret));
                }
                body.push(m);
            };
            let of = f.params[0].ann.clone().unwrap_or_default();
            let p = |name: &str, ann: &str| Param { name: name.to_string(), mutable: false, type_ann: Some(ann.to_string()), default: None, variadic: false };
            add(TAG_HOLDS, vec![p("value", &of)], "bool".to_string(), vec![Stmt::Return(Some(holds()), at.0.clone())]);
            if crate::dep_syntax::checks_assumes() {
                let message = at.bin(BinOp::Add, Expr::Str(format!("`assume {}` does not hold: `{}` returned False at ", t.name, t.by).into()), at.ident("where"));
                let raise = at.call(at.ident("AssertionError"), vec![CallArg::Positional(message)]);
                let test = Stmt::If {
                    branches: vec![(at.not(holds()), vec![Stmt::Raise { exc: Some(raise), span: at.0.clone() }])],
                    else_body: None,
                    span: at.0.clone(),
                };
                let ret = Stmt::Return(Some(at.ident("value")), at.0.clone());
                add(TAG_ASSUMED, vec![Param { mutable: true, ..p("value", &of) }, p("where", "str")], of, vec![test, ret]);
            }
        }
        Stmt::ClassDef {
            name: name.to_string(),
            template_params: Vec::new(),
            bases: Vec::new(),
            base_args: Vec::new(),
            body,
            decorators: Vec::new(),
            dep: None,
            src: None,
        }
    }

    /// `x assume Sorted`: 値そのもの。確かめるモードなら、述語を呼ぶ `Sorted.__checked__assumed(x, "a.ar:3")`。
    fn assumed(&self, value: Expr, tag: &str, span: &Span) -> Expr {
        let usable = || self.tables.tag_in(&self.module, tag).is_some_and(|(_, t)| self.tables.tag_test(t).is_ok());
        if !crate::dep_syntax::checks_assumes() || !usable() {
            return value;
        }
        let at = At(span.clone());
        let place = format!("{}:{}", span.file, span.line);
        at.call(at.attr(at.path(tag), TAG_ASSUMED), vec![CallArg::Positional(value), CallArg::Positional(Expr::Str(place.into()))])
    }

    /// タグを実行時に確かめる文。
    fn require_tag(&self, path: &Expr, tag: &super::ty::TagRef, message: String, at: &At) -> Stmt {
        let holds = at.call(at.attr(at.path(&tag.written), TAG_HOLDS), vec![CallArg::Positional(at.copy(path))]);
        at.require(holds, message)
    }

    // ── 値テンプレート ──────────────────────────────────────────────────────────

    /// 関数の定義。`method`: クラスのメソッドなら、そのクラス。戻り値は、呼ぶ側が示すもののあるメソッドの確認用の入口。
    fn fn_def(&mut self, s: &mut Stmt, method: Option<&Rc<ClassInfo>>) -> Option<Stmt> {
        // 条件を持つものと同じ名前のオーバーロードも、確認用の入口にそろえる
        let named = |c: &Rc<ClassInfo>| matches!(&*s, Stmt::FnDef { name, .. } if name != "__init__" && c.methods.get(name).is_some_and(|fs| fs.iter().any(|f| f.demanding())));
        let enters = method.is_some_and(named);
        let info = (enters || self.has_dep(s)).then(|| {
            // 表の中のシグネチャと同じものを作る（オーバーロードの何番目かを数えずに済む）
            Rc::new(self.tables.fn_info(s, &self.module, method.map(|c| &*c.name)))
        });
        let Stmt::FnDef { params, return_type, body, decorators, dep, is_static, is_class_method, .. } = &mut *s else { return None };
        let written = dep.take();
        self.changed |= written.is_some();
        self.params(params, None);
        self.opt_ty(return_type);
        decorators.iter_mut().for_each(|d| self.expr(d));
        let outer = self.method;
        if method.is_some() {
            self.method = Some(!*is_static && !*is_class_method);
        }
        self.depth += 1;
        self.stmts(body);
        self.depth -= 1;
        if let Some(f) = info.as_ref().filter(|f| !f.values.is_empty()) {
            let at = At(written.and_then(|d| d.values.first().map(|v| v.span.clone())).unwrap_or_else(Span::unknown));
            self.bind_values(f, method.is_some(), params, body, &at);
        }
        let entry = info.zip(method.filter(|_| enters)).map(|(f, c)| self.checked_entry(s, c, &f));
        self.method = outer;
        entry
    }

    /// 本体が読む値テンプレートを、先頭の `let N: int = ..`（計算できないものは隠れた引数）で決める。
    fn bind_values(&mut self, f: &FnInfo, method: bool, params: &mut Vec<Param>, body: &mut Vec<Stmt>, at: &At) {
        let mut used = HashSet::new();
        names_in(body, &mut used);
        let defs = self.tables.definitions(f, &f.values, at);
        let mut lets = Vec::new();
        // 後の定義が前の定義を使うので、後ろから見る
        for (n, e) in defs.iter().rev() {
            if used.contains(n) {
                expr_names(e, &mut used);
                lets.push(at.let_value(n, f.value_type(n), self.class_values(e, at)));
            }
        }
        lets.reverse();
        body.splice(0..0, lets);
        for n in f.values.iter().filter(|n| !defs.iter().any(|(m, _)| m == *n)) {
            if self.depth == 0 && !method && !f.params.iter().any(|p| p.variadic) {
                params.push(hidden_param(n, f.value_type(n)));
            } else if used.contains(n) {
                let kind = ProblemKind::Undetermined {
                    value: n.clone(),
                    func: f.shown.clone(),
                    hint: "only a top-level function without `...` can receive it at the call; take it as an ordinary parameter instead".to_string(),
                };
                self.report(Some(at.0.clone()), kind);
            }
        }
    }

    /// メソッド `m`（`s` は消した後の定義）の条件を実行時に確かめてから `self.m(..)` を呼ぶ入口。確かめられなければ、いつも例外。
    fn checked_entry(&self, s: &Stmt, c: &ClassInfo, f: &FnInfo) -> Stmt {
        let at = self.here();
        let mut entry = s.clone();
        let Stmt::FnDef { name, params, return_type, body, decorators, is_static, template_params, .. } = &mut entry else { return entry };
        *name = format!("{CHECKED}{}", f.name);
        decorators.clear();
        let checks = self.tables.runtime_checks(f, &at);
        let defs = self.tables.definitions(f, &f.values, &at);
        let variadic = params.iter().any(|p| p.variadic);
        if !checks.all || variadic || *is_static || !template_params.is_empty() || defs.len() < f.values.len() {
            let why = format!("'{}.{}' has value arguments, tags or a precondition that cannot be checked at run time; call it from Arrow code", c.name, f.name);
            *body = vec![at.raise("TypeError", why)];
            return entry;
        }
        *body = defs.iter().map(|(n, e)| at.let_value(n, f.value_type(n), self.class_values(e, &at))).collect();
        for s in &checks.values {
            let message = format!("`{}` requires `{} == {}`", f.shown, shown(&s.have), shown(&s.want));
            body.push(at.require(s.test(&at, self.class_values(&s.want, &at)), message));
        }
        body.extend(checks.tags.iter().map(|(path, t)| self.require_tag(path, t, format!("`{}` requires `{}` to be `{}`", f.shown, shown(path), t.written), &at)));
        body.extend(f.conds.iter().map(|e| at.require(self.class_values(e, &at), format!("`{}` requires `{}`", f.shown, shown(e)))));
        let args = params.iter().skip(1).map(|p| CallArg::Positional(at.ident(&p.name))).collect();
        // `class_method` の受け手は `self` という名前とは限らない
        let this = params.first().map_or("self", |p| &*p.name);
        let call = at.call(at.attr(at.ident(this), &f.name), args);
        body.push(match return_type.as_deref() {
            None | Some("None") => Stmt::Expr(call, at.0.clone()),
            Some(_) => Stmt::Return(Some(call), at.0.clone()),
        });
        entry
    }

    /// 型に `<| |>` かタグを持つ `mut` フィールドへ、確かめてから書く入口。
    fn checked_setter(&self, name: &str, field: &FieldInfo, c: &ClassInfo) -> Stmt {
        let at = self.here();
        let value = "value";
        let checks = self.tables.value_checks(&field.ty, at.ident(value), &c.module, &at);
        // 実行時のクラスの名前と同じく、モジュールの名前は付けない
        let shown_field = format!("{}.{name}", c.name.rsplit('.').next().unwrap_or(&c.name));
        let mut body = Vec::new();
        if checks.all {
            // 文面では、値の代わりにフィールドの名前を出す
            let named = |e: &Expr| {
                let mut e = e.clone();
                replace_names(&mut e, &|n| (n == value).then(|| at.ident(&shown_field)));
                shown(&e)
            };
            for s in &checks.values {
                let message = format!("`{} == {}` is required", named(&s.have), shown(&s.want));
                body.push(at.require(s.test(&at, self.class_values(&s.want, &at)), message));
            }
            body.extend(checks.tags.iter().map(|(path, t)| self.require_tag(path, t, format!("`{}` must be `{}`", named(path), t.written), &at)));
            body.push(at.store(name, at.ident(value)));
        } else {
            let why = format!("the value arguments and tags of the type of '{shown_field}' cannot be checked at run time; set it from Arrow code");
            body.push(at.raise("TypeError", why));
        }
        let ann = self.tables.core_ann(&c.module, &field.ann).into_owned();
        let param = |name: &str, mutable: bool, type_ann: Option<String>| Param { name: name.to_string(), mutable, type_ann, default: None, variadic: false };
        method_def(format!("{CHECKED_SET}{name}"), vec![param("self", true, None), param(value, false, Some(ann))], body)
    }

    fn has_dep(&self, s: &Stmt) -> bool {
        let Stmt::FnDef { params, return_type, dep, .. } = s else { return false };
        let refined = |t: &Option<String>| t.as_ref().is_some_and(|t| self.tables.refined_ty(&self.module, t).is_some());
        dep.is_some() || refined(return_type) || params.iter().any(|p| refined(&p.type_ann))
    }

    /// クラスの値テンプレートの名前（`L`）を `self.L` にした写し。
    fn class_values(&self, e: &Expr, at: &At) -> Expr {
        let mut e = at.copy(e);
        if let (Some(c), Some(true)) = (&self.class, self.method) {
            replace_names(&mut e, &|n| c.values.iter().any(|v| v == n).then(|| at.attr(at.ident("self"), n)));
        }
        e
    }

    /// 呼び先の `<|3, n|>` を外し、隠れた引数に渡すもの（`N = 3`）を返す。
    ///
    /// 自動の `__init__` は、ほかの引数 `args` が全部位置で渡っていれば、隠れた引数も位置で渡す（仮引数の末尾に並ぶので、同じ引数に
    /// なる。名前で渡すと、引数をフィールドへ直接入れる生成の近道から外れる）。
    fn value_args(&mut self, func: &mut Box<Expr>, args: &[CallArg]) -> Vec<CallArg> {
        self.changed = true;
        let Expr::Dep(d) = std::mem::replace(&mut **func, Expr::None) else { return Vec::new() };
        let DepExpr::ValueArgs { base, values } = *d else { return Vec::new() };
        let at = base.anchor_span().map_or_else(|| self.here(), |s| At(s.clone()));
        let spelled = match &base {
            Expr::TemplateInstantiate { base, type_args } => Some(super::eval::template_spelling(base, type_args)),
            b => super::eval::dotted(b),
        };
        **func = base;
        let Some(name) = spelled else { return Vec::new() };
        let class = if name == "Self" { self.class.clone() } else { self.tables.class_in(&self.module, &name).cloned() };
        let mut positional = false;
        let (names, hidden) = match class {
            Some(c) => {
                let ctor = self.tables.constructor(&c, &at);
                let written = c.methods.get("__init__").and_then(|fs| fs.iter().find(|f| f.generated)).map_or(0, |f| f.params.len().saturating_sub(1));
                positional = !ctor.written && args.len() == written && args.iter().all(|a| matches!(a, CallArg::Positional(_)));
                (c.values.to_vec(), ctor.hidden)
            }
            None => match self.tables.fns_in(&self.module, &name).and_then(|fs| fs.first()) {
                Some(f) => (f.values.to_vec(), self.tables.hidden_values(f)),
                None => return Vec::new(),
            },
        };
        let pass = names.iter().zip(&values).filter(|(n, _)| hidden.contains(n));
        pass.map(|(n, e)| (n, self.class_values(e, &at)))
            .map(|(n, value)| if positional { CallArg::Positional(value) } else { CallArg::Keyword { name: n.clone(), value } })
            .collect()
    }

    /// クラスの定義: 値テンプレートをフィールドにし、自動の `__init__` で初期化する。
    fn class_def(&mut self, s: &mut Stmt) {
        let Stmt::ClassDef { name, base_args, decorators, body, dep, .. } = s else { return };
        let written = dep.take();
        self.changed |= written.is_some();
        base_args.iter_mut().flatten().for_each(|t| self.ty_without_values(t, "a base class"));
        decorators.iter_mut().for_each(|d| self.expr(d));
        let info = self.tables.classes.get(&qualify(&self.module, name)).cloned();
        let outer = std::mem::replace(&mut self.class, info.clone());
        let mut entries = Vec::new();
        for m in body.iter_mut() {
            if let Some(p) = m.position() {
                self.at = Some(p.clone());
            }
            match (m, &info) {
                (m @ Stmt::FnDef { .. }, Some(c)) => entries.extend(self.fn_def(m, Some(c))),
                (m, Some(c)) => {
                    if let Stmt::Field { name, kind: FieldKind::Mut, .. } = m {
                        if let Some(f) = c.fields.get(name).filter(|f| f.ty.refined()) {
                            self.method = Some(true);
                            entries.push(self.checked_setter(name, f, c));
                            self.method = None;
                        }
                    }
                    self.stmt(m);
                }
                (m, None) => self.stmt(m),
            }
        }
        body.extend(entries);
        self.class = outer;
        let Some(c) = info.filter(|c| !c.values.is_empty()) else { return };
        let at = At(written.and_then(|d| d.values.first().map(|v| v.span.clone())).unwrap_or_else(Span::unknown));
        let ctor = self.tables.constructor(&c, &at);
        let generated = |m: &Stmt| matches!(m, Stmt::FnDef { name, src: None, .. } if name == "__init__");
        if ctor.written {
            // 値テンプレートを決められない自動の `__init__` は落とす（`Tables::drop_unusable_inits`）
            body.retain(|m| !generated(m));
        }
        let field = |(n, t): (&String, &ValueTy)| Stmt::Field {
            name: n.clone(),
            kind: FieldKind::Let,
            type_ann: t.core.clone(),
            default: None,
            access: Accessibility::Public,
            src: None,
        };
        body.extend(c.values.with_tys().map(field));
        if ctor.written {
            return;
        }
        // 合成した文は位置を持たない（`synthesized_init` の目印。生成は、引数をフィールドへ直接入れる）
        let bare = At(Span::unknown());
        let stores = c.values.iter().map(|n| match ctor.defs.iter().find(|(m, _)| m == n) {
            // 直接入れる計算は、整数の式だけ（`ast::InitExpr`）。ほかの型は、ふつうの代入として走らせる
            Some((_, e)) if !c.values.is_int(n) => at.store(n, at.copy(e)),
            Some((_, e)) => bare.store(n, at.copy(e)),
            None => bare.store(n, at.ident(n)),
        });
        // 定義が前の値テンプレートを使うなら（`<|N|>`・`<|N * M|>`）、`self.N` で読む
        let defined = |n: &str| ctor.defs.iter().any(|(m, _)| m == n).then(|| at.attr(at.ident("self"), n));
        let mut order: Vec<Stmt> = Vec::new();
        let mut stores: Vec<(String, Stmt)> = c.values.iter().cloned().zip(stores).collect();
        for (n, _) in &ctor.defs {
            if let Some(i) = stores.iter().position(|(m, _)| m == n) {
                order.push(stores.remove(i).1);
            }
        }
        order.splice(0..0, stores.into_iter().map(|(_, s)| s));
        for s in &mut order {
            if let Stmt::AttrAssign { value, .. } = s {
                replace_names(value, &defined);
            }
        }
        let params: Vec<Param> = c.values.with_tys().filter(|(n, _)| ctor.hidden.contains(n)).map(|(n, t)| hidden_param(n, &t.core)).collect();
        let init = body.iter_mut().find(|m| generated(m)).and_then(|m| match m {
            Stmt::FnDef { params, body, .. } => Some((params, body)),
            _ => None,
        });
        match init {
            Some((ps, b)) => {
                ps.extend(params);
                b.extend(order);
            }
            None => {
                let this = Param { name: "self".to_string(), mutable: true, type_ann: None, default: None, variadic: false };
                body.push(method_def("__init__".to_string(), std::iter::once(this).chain(params).collect(), order));
            }
        }
    }

    /// `x is C<|3|>` → `x is C and (x mustbe C).N == 3`、`x is list<|3|>` → `x is list and len(x mustbe list) == 3`、
    /// `is not` はその否定。絞り込みは、足した `and` の左側から型検査が読む（`TypeChecker::detect_type_guard`）。
    fn sized_test(&mut self, e: &mut Expr) {
        let Expr::IsType { expr, negated, type_name, span, .. } = e else { return };
        let at = At(span.clone());
        let written = type_name.clone();
        self.expr(expr);
        self.ty(type_name);
        // 値の部分が 2 度読むので、読むだけの式に限る
        fn plain(e: &Expr) -> bool {
            match e {
                Expr::Ident { .. } => true,
                Expr::Attr { object, .. } => plain(object),
                _ => false,
            }
        }
        let ty = super::ty::parse(&written);
        let tests = match &ty {
            super::ty::Ty::Named { args, .. } if !args.iter().any(super::ty::Ty::has_values) => {
                self.tables.value_checks(&ty, at.must_be(at.copy(expr), type_name), &self.module, &at).values
            }
            _ => Vec::new(),
        };
        if tests.is_empty() || !plain(expr) {
            let why = match tests.is_empty() {
                true => "a type test can check only the value arguments of `list` and of a class",
                false => "the tested value is read more than once; put it in a variable first",
            };
            self.report(Some(at.0.clone()), ProblemKind::BadPlace { ty: written, why: why.to_string() });
            return;
        }
        let tests: Vec<Expr> = tests.iter().map(|s| s.test(&at, self.class_values(&s.want, &at))).collect();
        let negated = std::mem::take(negated);
        let guard = std::mem::replace(e, Expr::None);
        let all = tests.into_iter().fold(guard, |a, b| at.bin(BinOp::And, a, b));
        *e = if negated { at.not(all) } else { all };
    }

    fn items(&mut self, items: &mut [SeqEntry]) {
        for i in items {
            match i {
                SeqEntry::Item(e) | SeqEntry::Spread(e) => self.expr(e),
            }
        }
    }

    fn expr(&mut self, e: &mut Expr) {
        match e {
            Expr::Dep(d) => {
                *e = match std::mem::replace(&mut **d, DepExpr::ValueArgs { base: Expr::None, values: Vec::new() }) {
                    // 呼び出しの呼び先にだけ書ける（`Expr::Call` が先に見る）
                    DepExpr::ValueArgs { base, .. } => base,
                    DepExpr::Assume { value, tag, span } => self.assumed(value, &tag, &span),
                };
                self.changed = true;
                self.expr(e);
            }
            Expr::Call { func, args, .. } if matches!(func.as_ref(), Expr::Dep(d) if matches!(**d, DepExpr::ValueArgs { .. })) => {
                let extra = self.value_args(func, args);
                args.extend(extra);
                self.expr(e);
            }
            Expr::Int(_)
            | Expr::Float(_)
            | Expr::ImaginaryLit(_)
            | Expr::Str(_)
            | Expr::Bool(_)
            | Expr::None
            | Expr::Undefined
            | Expr::Ident { .. }
            | Expr::DebugVar(_)
            | Expr::LocalVar(_) => {}
            Expr::List(items, _) | Expr::Tuple(items) | Expr::Set(items) => self.items(items),
            Expr::Dict(entries, _) => {
                for d in entries {
                    match d {
                        DictEntry::Pair(k, v) => {
                            self.expr(k);
                            self.expr(v);
                        }
                        DictEntry::Spread(e) => self.expr(e),
                    }
                }
            }
            Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => self.expr(object),
            Expr::BinOp { left, right, .. } => {
                self.expr(left);
                self.expr(right);
            }
            Expr::UnaryOp { op: _, operand } => self.expr(operand),
            Expr::MetaInfo(e) => self.expr(e),
            Expr::Call { func, args, .. } => {
                self.expr(func);
                for a in args {
                    match a {
                        CallArg::Positional(e)
                        | CallArg::Keyword { name: _, value: e }
                        | CallArg::Spread(e)
                        | CallArg::KwSpread(e) => self.expr(e),
                        CallArg::Variadic(es) => es.iter_mut().for_each(|e| self.expr(e)),
                    }
                }
            }
            Expr::TemplateInstantiate { base, type_args } => {
                self.expr(base);
                type_args.iter_mut().for_each(|t| self.ty_without_values(t, "a template argument"));
            }
            Expr::Subscript { object, index, node_id: _ } => {
                self.expr(object);
                self.expr(index);
            }
            Expr::Slice { begin, end, step } => [begin, end, step].into_iter().flatten().for_each(|e| self.expr(e)),
            Expr::Block { stmts, return_type } => {
                self.opt_ty_without_values(return_type, BLOCK_RESULT);
                self.stmts(stmts);
            }
            Expr::IfExpr { branches, else_body, return_type } => {
                self.opt_ty_without_values(return_type, BLOCK_RESULT);
                for (c, body) in branches {
                    self.expr(c);
                    self.stmts(body);
                }
                self.stmts(else_body.as_deref_mut().unwrap_or_default());
            }
            Expr::ForExpr { iter, body, return_type, .. } => {
                self.opt_ty_without_values(return_type, BLOCK_RESULT);
                self.expr(iter);
                self.stmts(body);
            }
            Expr::WhileExpr { cond, body, return_type } => {
                self.opt_ty_without_values(return_type, BLOCK_RESULT);
                self.expr(cond);
                self.stmts(body);
            }
            Expr::MatchExpr { subject, arms, return_type } => {
                self.opt_ty_without_values(return_type, BLOCK_RESULT);
                self.expr(subject);
                self.arms(arms);
            }
            Expr::Cast { object: e, type_name: t, .. } => {
                self.expr(e);
                self.ty_without_values(t, "a cast `=>` (check the length with `if`)");
            }
            Expr::MustBe { expr: e, guard_type: t, .. } => {
                self.expr(e);
                self.ty_without_values(t, "`mustbe` (check the length with `if`)");
            }
            // タグの型テストは `flow` がエラーにする
            Expr::IsType { type_name, .. } if self.tables.refined_ty(&self.module, type_name).is_some_and(|t| t.first_tag().is_none()) => {
                self.sized_test(e)
            }
            Expr::IsType { expr: e, type_name, .. } => {
                self.expr(e);
                self.ty(type_name);
            }
            Expr::CodeBlock(lines) => {
                for p in lines.iter_mut().flat_map(|l| &mut l.pieces) {
                    match p {
                        CodePiece::Token(_) => {}
                        CodePiece::Splice(e) => self.expr(e),
                    }
                }
            }
        }
    }
}

/// 足すメソッド（`-> None`）。
fn method_def(name: String, params: Vec<Param>, body: Vec<Stmt>) -> Stmt {
    Stmt::FnDef {
        name,
        template_params: Vec::new(),
        params,
        return_type: Some("None".to_string()),
        body,
        is_abstract: false,
        is_static: false,
        is_class_method: false,
        decorators: Vec::new(),
        access: Accessibility::Public,
        src: None,
        dep: None,
    }
}

/// `->T` の付いたブロックの式の結果。
const BLOCK_RESULT: &str = "the result type of an expression block (annotate the variable instead)";

/// 本体が読む・束縛する名前（入れ子の関数の中も）。
fn names_in(body: &[Stmt], out: &mut HashSet<String>) {
    use crate::stmt_walk::{each_subpart, StmtPart as P};
    for s in body {
        crate::decl_names::each_declared_name(s, &mut |n, _, _| {
            out.insert(n.to_string());
        });
        each_subpart(s, &mut |p| match p {
            P::Expr(e) | P::MatchPattern(e) => expr_names(e, out),
            P::Control(b) | P::FnBody { body: b, .. } | P::GenBody(b) | P::TypeBody(b) | P::AsyncBody(b) => names_in(b, out),
            P::ForTarget(n) | P::ExceptAlias(n) | P::TargetName(n) => {
                out.insert(n.to_string());
            }
            P::ProtocolBody(_) | P::ModuleBody(_) => {}
        });
    }
}

fn expr_names(e: &Expr, out: &mut HashSet<String>) {
    use crate::expr_walk::{each_subpart, SubPart as P};
    if let Expr::Ident { name, .. } = e {
        out.insert(name.clone());
    }
    each_subpart(e, &mut |p| match p {
        P::Plain(e) | P::Control(e) | P::MatchPattern(e) => expr_names(e, out),
        P::Body(b) => names_in(b, out),
        P::ForTarget(n) => {
            out.insert(n.to_string());
        }
    });
}

/// 値テンプレートの式の中の名前を置き換える（`f` が `None` を返したものはそのまま）。
pub(super) fn replace_names(e: &mut Expr, f: &dyn Fn(&str) -> Option<Expr>) {
    match e {
        Expr::Ident { name, .. } => {
            if let Some(new) = f(name) {
                *e = new;
            }
        }
        Expr::Attr { object, .. } => replace_names(object, f),
        Expr::BinOp { left, right, .. } => {
            replace_names(left, f);
            replace_names(right, f);
        }
        Expr::UnaryOp { operand, .. } => replace_names(operand, f),
        Expr::Tuple(xs) | Expr::List(xs, _) | Expr::Set(xs) => {
            for x in xs {
                match x {
                    SeqEntry::Item(e) | SeqEntry::Spread(e) => replace_names(e, f),
                }
            }
        }
        Expr::Dict(ds, _) => {
            for d in ds {
                match d {
                    DictEntry::Pair(k, v) => {
                        replace_names(k, f);
                        replace_names(v, f);
                    }
                    DictEntry::Spread(e) => replace_names(e, f),
                }
            }
        }
        Expr::MustBe { expr, .. } => replace_names(expr, f),
        Expr::Subscript { object, index, .. } => {
            replace_names(object, f);
            replace_names(index, f);
        }
        // 呼ぶのは組み込みの `len` / `min` / `max` だけ
        Expr::Call { args, .. } => {
            for a in args {
                if let CallArg::Positional(e) = a {
                    replace_names(e, f);
                }
            }
        }
        // 値テンプレートの式は上の形だけ（ほかの形は `decl.rs` が静的エラーにする）
        _ => {}
    }
}
