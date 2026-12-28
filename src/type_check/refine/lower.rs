// type_check/refine/lower.rs — 依存型の構文を消した構文木を作る（dependent_types_plan.md の D-4・D-7・D-11）。
//
// 型検査・VM・ネイティブコンパイルは、ここで消した後の構文木だけを見る。依存型の検査（`flow`）は元の構文木を見る。node-id と
// 最上位の文の数は変えないので、型検査の注釈は両方で引ける。
//
// 値テンプレート `N` は、実行時には次のどれかになる:
//   - 引数から計算できるもの: 本体の先頭の `let N: int = len(a)`（本体が `N` を読むときだけ）
//   - 計算できないもの: 最上位の関数と自動の `__init__` は、末尾の隠れた引数 `N: int = 0`（`zeros<|3|>()` → `zeros(N = 3)`）
//   - 最初の要素から計算するもの（`len(a[0])`）: 上と同じ引数を 2 つ（値と、書いたか）足し、書かなければ計算する
//   - クラスの値テンプレート: `let N: int` のフィールド
//
// タグ `tag Sorted by is_sorted` は、述語を呼ぶ静的メソッドを持つクラスになる（条件を実行時に確かめる入口と、`assume` を確かめる
// モードだけが呼ぶ）。型の中のタグと `assume` は消える。
//
// ⚠ `match` に `_` を書かない: 構文木に種類を足したら、型の文字列・式を持つかをここで決める。

mod runtime;

use std::collections::HashSet;
use std::rc::Rc;

use super::build::{given_names, given_params, hidden_param, At};
use super::flow::{Problem, ProblemKind};
use super::sigs::{field_name, qualify, Checks, ClassInfo, Def, Derived, Each, FieldInfo, FnInfo, Hidden, Tables, ValueTy};
use super::ty::{is_container, parse, Ty};
use crate::ast::{
    Accessibility, BinOp, CallArg, CodePiece, DepExpr, DepSig, DictEntry, Expr, FieldKind, MatchArm, MatchPattern, Param, SeqEntry, Stmt, ValueParam,
};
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
    let mut l = Lower { tables: &tables, module: Rc::from(""), class: None, method: None, depth: 0, locals: Vec::new(), at: None, changed: false, problems: Vec::new() };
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
    /// 今の関数の中で定義した関数の名前
    locals: Vec<String>,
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
            | Stmt::Static(_, _, e, ..)
            | Stmt::Quote(e, _)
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
            Stmt::TraitDef { .. } | Stmt::ProtocolDef { .. } => self.iface_def(s),
            Stmt::EnumDef { variants, .. } => variants.iter_mut().filter_map(|(_, e)| e.as_mut()).for_each(|e| self.expr(e)),
            Stmt::NewTypeDef { original, .. } => self.ty_without_values(original, "`new_type`"),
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
            Stmt::MetaDecorated { decorators, spans: _, target, section: _ } => {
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

    /// trait / protocol の定義。trait の値テンプレートは `let` のフィールドにする（クラスが継いで、`__init__` で初期化する）。
    fn iface_def(&mut self, s: &mut Stmt) {
        let (name, body, written, fields) = match s {
            Stmt::TraitDef { name, body, dep, .. } => (name, body, dep.take(), None),
            Stmt::ProtocolDef { name, body, .. } => (name, body, None, Some("a field of a protocol")),
            _ => return,
        };
        self.changed |= written.is_some();
        let info = self.tables.ifaces.get(&qualify(&self.module, name)).cloned();
        let outer = std::mem::replace(&mut self.class, info.clone());
        for m in body.iter_mut() {
            if let Some(p) = m.position() {
                self.at = Some(p.clone());
            }
            if let (Stmt::Field { type_ann, .. }, Some(place)) = (&mut *m, fields) {
                self.ty_without_values(type_ann, place);
            }
            match m {
                Stmt::FnDef { .. } => {
                    self.fn_def(m, info.as_ref());
                }
                m => self.stmt(m),
            }
        }
        self.class = outer;
        body.extend(info.iter().flat_map(|c| c.values.with_tys()).map(value_field));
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

    // ── 値テンプレート ──────────────────────────────────────────────────────────

    /// 関数の定義。`method`: クラスのメソッドなら、そのクラス。戻り値は、呼ぶ側が示すもののあるメソッドの確認用の入口。
    fn fn_def(&mut self, s: &mut Stmt, method: Option<&Rc<ClassInfo>>) -> Option<Stmt> {
        // 条件を持つものと同じ名前のオーバーロードも、確認用の入口にそろえる
        let named = |c: &Rc<ClassInfo>| match &*s {
            // `Trait::m`（trait の本体の写し）は、名前の文字列では引けない
            Stmt::FnDef { name, .. } if name != "__init__" && !name.contains("::") && c.iface.is_none() => {
                c.methods.get(name).is_some_and(|fs| fs.iter().any(|f| f.demanding()))
            }
            _ => false,
        };
        let enters = method.is_some_and(named);
        let info = (enters || self.has_dep(s)).then(|| {
            // 表の中のシグネチャと同じものを作る（オーバーロードの何番目かを数えずに済む）
            let mut f = self.tables.fn_info(s, &self.module, method.map(|c| (&*c.name, &*c.written)));
            f.nested = self.depth > 0;
            Rc::new(f)
        });
        let Stmt::FnDef { name, params, return_type, body, decorators, dep, is_static, is_class_method, .. } = &mut *s else { return None };
        let written = dep.take();
        self.changed |= written.is_some();
        self.params(params, None);
        self.opt_ty(return_type);
        decorators.iter_mut().for_each(|d| self.expr(d));
        let outer = self.method;
        if method.is_some() {
            self.method = Some(!*is_static && !*is_class_method);
        }
        if self.depth > 0 {
            self.locals.push(name.clone());
        }
        if let Some((c, f)) = written.as_ref().and_then(|d| d.cond.as_ref()).zip(info.as_ref()) {
            let at = c.anchor_span().map_or_else(|| self.here(), |s| At(s.clone()));
            *dep = Some(self.typed_condition(f, c, &at));
        }
        let known = self.locals.len();
        self.depth += 1;
        self.stmts(body);
        self.depth -= 1;
        self.locals.truncate(known);
        if let Some(f) = info.as_ref().filter(|f| !f.values.is_empty()) {
            let at = At(written.and_then(|d| d.values.first().map(|v| v.span.clone())).unwrap_or_else(Span::unknown));
            self.bind_values(f, params, body, &at);
        }
        let entry = info.zip(method.filter(|_| enters)).map(|(f, c)| self.checked_entry(s, c, &f));
        self.method = outer;
        entry
    }

    /// 本体が読む値テンプレートを、先頭の `let N: int = ..`（計算できないものは隠れた引数）で決める。
    fn bind_values(&mut self, f: &FnInfo, params: &mut Vec<Param>, body: &mut Vec<Stmt>, at: &At) {
        let mut used = HashSet::new();
        names_in(body, &mut used);
        let defs = self.tables.definitions(f, &f.values, at);
        let hidden = self.tables.hidden_values(f);
        for h in &hidden {
            let ty = f.value_type(&h.name);
            match h.needs.is_empty() {
                true if f.receives() => params.push(hidden_param(&h.name, ty)),
                false if f.receives() => params.extend(given_params(&h.name, ty)),
                true if used.contains(&h.name) => {
                    let kind = ProblemKind::Undetermined {
                        value: h.name.clone(),
                        func: f.shown.clone(),
                        hint: "only a top-level function without `...` can receive it at the call; take it as an ordinary parameter instead".to_string(),
                    };
                    self.report(Some(at.0.clone()), kind);
                }
                _ => {}
            }
        }
        let mut lets = Vec::new();
        // 後の定義が前の定義を使うので、後ろから見る
        for d in defs.iter().rev() {
            if !used.contains(&d.name) {
                continue;
            }
            debug_assert!(d.needs.is_empty() || hidden.iter().any(|h| h.name == d.name), "`{}` of `{}` is read but not planned", d.name, f.shown);
            expr_names(&d.expr, &mut used);
            let ty = f.value_type(&d.name);
            let mut e = self.class_values(&d.expr, at);
            if f.receives() && !d.needs.is_empty() {
                let (value, flag) = given_names(&d.name);
                e = at.either(at.ident(&flag), ty, at.ident(&value), e);
            }
            lets.push(at.let_value(&d.name, ty, e));
        }
        lets.reverse();
        body.splice(0..0, lets);
    }

    fn has_dep(&self, s: &Stmt) -> bool {
        let Stmt::FnDef { params, return_type, dep, .. } = s else { return false };
        let refined = |t: &Option<String>| t.as_ref().is_some_and(|t| self.tables.refined_ty(&self.module, t).is_some());
        dep.is_some() || refined(return_type) || params.iter().any(|p| refined(&p.type_ann))
    }

    /// クラスの値テンプレートの名前（`L`）を `self.L` にした写し。
    fn class_values(&self, e: &Expr, at: &At) -> Expr {
        let mut e = at.copy(e);
        self.read_class_values(&mut e, at);
        e
    }

    /// 前提条件の、実行時に確かめる式（消した後の形）。
    fn runtime_condition(&mut self, e: &Expr, at: &At) -> Expr {
        let mut e = self.class_values(e, at);
        self.expr(&mut e);
        e
    }

    /// 型検査に見せる前提条件。式の番号は変えない: 依存型の検査が、型検査の付けた型を同じ番号で引く。
    fn typed_condition(&mut self, f: &FnInfo, cond: &Expr, at: &At) -> Box<DepSig> {
        let mut cond = cond.clone();
        self.read_class_values(&mut cond, at);
        self.expr(&mut cond);
        let values = f.values.with_tys().map(|(n, t)| ValueParam { name: n.clone(), ty: t.core.clone(), span: at.0.clone() });
        Box::new(DepSig { values: values.collect(), cond: Some(cond), bases: Vec::new() })
    }

    fn read_class_values(&self, e: &mut Expr, at: &At) {
        if let (Some(c), Some(true)) = (&self.class, self.method) {
            replace_names(e, &|n| c.value_ty(n).is_some().then(|| at.attr(at.ident("self"), n)));
        }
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
            None if self.locals.contains(&name) => return Vec::new(),
            None => match self.tables.fns_in(&self.module, &name).and_then(|fs| fs.first()) {
                Some(f) if f.receives() => (f.values.to_vec(), self.tables.hidden_values(f)),
                _ => return Vec::new(),
            },
        };
        let mut pass: Vec<(String, Expr)> = Vec::new();
        for (n, e) in names.iter().zip(&values) {
            let value = self.class_values(e, &at);
            match hidden.iter().find(|h| h.name == *n) {
                None => {}
                Some(h) if h.needs.is_empty() => pass.push((n.clone(), value)),
                Some(_) => {
                    let (name, flag) = given_names(n);
                    pass.extend([(name, value), (flag, Expr::Bool(true))]);
                }
            }
        }
        // 省く引数があるなら、名前で渡す
        positional &= pass.len() == hidden.iter().map(|h| if h.needs.is_empty() { 1 } else { 2 }).sum::<usize>();
        pass.into_iter().map(|(name, value)| if positional { CallArg::Positional(value) } else { CallArg::Keyword { name, value } }).collect()
    }

    /// クラスの定義: 値テンプレートをフィールドにし、自動の `__init__` で初期化する。
    fn class_def(&mut self, s: &mut Stmt) {
        let Stmt::ClassDef { name, base_args, decorators, body, dep, .. } = s else { return };
        let written = dep.take();
        self.changed |= written.is_some();
        base_args.iter_mut().flatten().for_each(|t| self.ty_without_values(t, "a base class"));
        decorators.iter_mut().for_each(|d| self.expr(d));
        let info = self.tables.classes.get(&self.tables.declared_name(&self.module, name)).cloned();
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
        let Some(c) = info else { return };
        let at = At(written.and_then(|d| d.values.first().map(|v| v.span.clone())).unwrap_or_else(Span::unknown));
        if !c.values.is_empty() {
            self.value_inits(&c, body, &at);
        }
        self.derived_inits(&c, body);
    }

    /// クラスの値テンプレートをフィールドにし、自動の `__init__` で初期化する。
    fn value_inits(&mut self, c: &ClassInfo, body: &mut Vec<Stmt>, at: &At) {
        let ctor = self.tables.constructor(c, at);
        let generated = |m: &Stmt| matches!(m, Stmt::FnDef { name, src: None, .. } if name == "__init__");
        if ctor.written {
            // 値テンプレートを決められない自動の `__init__` は落とす（`Tables::drop_unusable_inits`）
            body.retain(|m| !generated(m));
        }
        // trait の値テンプレートと同じ名前のものは、trait から継いだフィールドを使う（値も同じ）
        body.extend(c.values.with_tys().filter(|(n, _)| !c.derived.iter().any(|d| d.name == **n)).map(value_field));
        if ctor.written {
            return;
        }
        // 合成した文は位置を持たない（`synthesized_init` の目印。生成は、引数をフィールドへ直接入れる）
        let bare = At(Span::unknown());
        let stores = c.values.iter().map(|n| match ctor.defs.iter().find(|d| d.name == *n) {
            Some(d) if !d.needs.is_empty() => {
                let (value, flag) = given_names(n);
                let ty = c.values.ty(n).map_or("int", |t| &t.core);
                at.store(n, at.either(at.ident(&flag), ty, at.ident(&value), at.copy(&d.expr)))
            }
            // 直接入れる計算は、整数の式だけ（`ast::InitExpr`）。ほかの型は、ふつうの代入として走らせる
            Some(d) if !c.values.is_int(n) => at.store(n, at.copy(&d.expr)),
            Some(d) => bare.store(n, at.copy(&d.expr)),
            None => bare.store(n, at.ident(n)),
        });
        // 定義が前の値テンプレートを使うなら（`<|N|>`・`<|N * M|>`）、`self.N` で読む
        let defined = |n: &str| ctor.defs.iter().any(|d| d.name == n).then(|| at.attr(at.ident("self"), n));
        let mut order: Vec<Stmt> = Vec::new();
        let mut stores: Vec<(String, Stmt)> = c.values.iter().cloned().zip(stores).collect();
        for d in &ctor.defs {
            if let Some(i) = stores.iter().position(|(m, _)| *m == d.name) {
                order.push(stores.remove(i).1);
            }
        }
        order.splice(0..0, stores.into_iter().map(|(_, s)| s));
        for s in &mut order {
            if let Stmt::AttrAssign { value, .. } = s {
                replace_names(value, &defined);
            }
        }
        let mut params: Vec<Param> = Vec::new();
        for h in &ctor.hidden {
            let ty = c.values.ty(&h.name).map_or("int", |t| &t.core);
            match h.needs.is_empty() {
                true => params.push(hidden_param(&h.name, ty)),
                false => params.extend(given_params(&h.name, ty)),
            }
        }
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

    /// クラスが基底に書いて決めた、trait の値テンプレートを、`__init__` で初期化する（`class V3(Vector<|3|>)` の `self.N = 3`）。
    fn derived_inits(&mut self, c: &ClassInfo, body: &mut Vec<Stmt>) {
        let own = |n: &str| c.values.iter().any(|v| v == n);
        let derived: Vec<&Derived> = c.derived.iter().filter(|d| !own(&d.name)).collect();
        if derived.is_empty() {
            return;
        }
        let is_init = |m: &Stmt| matches!(m, Stmt::FnDef { name, .. } if name == "__init__");
        if !body.iter().any(is_init) {
            let this = Param { name: "self".to_string(), mutable: true, type_ann: None, default: None, variadic: false };
            body.push(method_def("__init__".to_string(), vec![this], Vec::new()));
        }
        for m in body.iter_mut().filter(|m| is_init(m)) {
            let Stmt::FnDef { params, body, src, .. } = m else { continue };
            let mut local: Vec<String> = params.iter().map(|p| p.name.clone()).collect();
            for s in body.iter() {
                crate::decl_names::each_declared_name(s, &mut |n, _, _| local.push(n.to_string()));
            }
            // 先頭に足した文の数
            let mut first = 0;
            for d in &derived {
                let mut used = HashSet::new();
                expr_names(&d.expr, &mut used);
                if let Some(n) = local.iter().find(|n| used.contains(*n) && !own(n)) {
                    let why = format!("`{n}` is also a name in `__init__`, which hides the one written after the base class; rename it");
                    self.report(d.expr.anchor_span().cloned(), ProblemKind::BadExpr { what: shown(&d.expr), why });
                    continue;
                }
                let at = At(d.expr.anchor_span().cloned().or_else(|| self.at.clone()).unwrap_or_else(Span::unknown));
                let mut e = at.copy(&d.expr);
                replace_names(&mut e, &|n| own(n).then(|| at.attr(at.ident("self"), n)));
                // 自動の `__init__` に足す整数の計算は、位置を持たない（`value_inits` と同じ）
                let place = if src.is_none() && d.ty.is_int() { At(Span::unknown()) } else { at };
                let mut store = place.store(&d.name, e);
                // 同じ名前のものがほかの trait にもある（クラスの宣言の所でエラーになる）
                if c.derived.iter().any(|o| o.name == d.name && o.of != d.of) || c.fields.keys().any(|k| *field_name(k) == *d.name) {
                    if let Stmt::AttrAssign { target, .. } = &mut store {
                        let bare = crate::trait_home::bare_name(&d.of).to_string();
                        // 別のモジュールの trait は、基底に書いてある綴りにする
                        let trait_name = if qualify(&c.module, &bare) == *d.of { bare } else { format!("{}{}", crate::module_path::ABSOLUTE_PREFIX, d.of) };
                        *target = Expr::TraitAccess { object: Box::new(place.ident("self")), trait_name, attr: d.name.clone() };
                    }
                }
                // 使う値テンプレートを代入した後
                let sets = |s: &Stmt| matches!(s, Stmt::AttrAssign { target: Expr::Attr { attr, .. }, .. } if used.contains(attr) && own(attr));
                match (body.iter().rposition(sets), src.is_none()) {
                    (_, true) => body.push(store),
                    (Some(i), false) => body.insert(i + 1, store),
                    (None, false) => {
                        body.insert(first, store);
                        first += 1;
                    }
                }
            }
        }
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
                        | CallArg::KwSpread(e) | CallArg::VariadicSpread(e) => self.expr(e),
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

/// 関数の呼び出し（`len` / `min` / `max` のほか）・`in`・型テストを使う式か。値は、型検査の付けた型で走らせて求める（`asked.rs`）。
pub(super) fn needs_types(e: &Expr) -> bool {
    let mut hit = match e {
        Expr::IsType { .. } | Expr::BinOp { op: BinOp::In | BinOp::NotIn, .. } => true,
        Expr::Call { func, .. } => !matches!(func.as_ref(), Expr::Ident { name, .. } if matches!(name.as_str(), "len" | "min" | "max")),
        _ => false,
    };
    crate::expr_walk::each_subpart(e, &mut |p| {
        if let crate::expr_walk::SubPart::Plain(e) | crate::expr_walk::SubPart::Control(e) = p {
            hit |= needs_types(e);
        }
    });
    hit
}

/// 値テンプレートを持つフィールド。
fn value_field((n, t): (&String, &ValueTy)) -> Stmt {
    Stmt::Field { name: n.clone(), kind: FieldKind::Let, type_ann: t.core.clone(), default: None, access: Accessibility::Public, src: None }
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

/// 本体が読む・束縛する名前（入れ子の関数の中も）。消す前の構文木なら、入れ子の関数が値テンプレートを決めるのに使う型・前提条件の中も。
pub(super) fn names_in(body: &[Stmt], out: &mut HashSet<String>) {
    use crate::stmt_walk::{each_subpart, StmtPart as P};
    for s in body {
        crate::decl_names::each_declared_name(s, &mut |n, _, _| {
            out.insert(n.to_string());
        });
        if let Stmt::FnDef { dep: Some(d), params, .. } = s {
            d.cond.iter().for_each(|e| expr_names(e, out));
            params.iter().filter_map(|p| p.type_ann.as_deref()).for_each(|t| type_names(t, out));
        }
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

/// 型の `<| |>` の中の名前。
fn type_names(t: &str, out: &mut HashSet<String>) {
    if t.contains("<|") {
        super::ty::parse(t).each_value(&mut |e| expr_names(e, out));
    }
}

pub(super) fn expr_names(e: &Expr, out: &mut HashSet<String>) {
    use crate::expr_walk::{each_subpart, SubPart as P};
    match e {
        Expr::Ident { name, .. } => {
            out.insert(name.clone());
        }
        Expr::IsType { type_name, .. } => type_names(type_name, out),
        _ => {}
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
        Expr::MustBe { expr, .. } | Expr::IsType { expr, .. } => replace_names(expr, f),
        Expr::Subscript { object, index, .. } => {
            replace_names(object, f);
            replace_names(index, f);
        }
        Expr::Call { func, args, .. } => {
            // 関数の名前は置き換えない（値テンプレートは呼べない）
            if let Expr::Attr { object, .. } = func.as_mut() {
                replace_names(object, f);
            }
            for a in args {
                match a {
                    CallArg::Positional(e) | CallArg::Keyword { name: _, value: e } | CallArg::Spread(e) | CallArg::KwSpread(e) | CallArg::VariadicSpread(e) => replace_names(e, f),
                    CallArg::Variadic(es) => es.iter_mut().for_each(|e| replace_names(e, f)),
                }
            }
        }
        // 値テンプレート・前提条件の式は上の形だけ（ほかの形は `decl.rs` が静的エラーにする）
        _ => {}
    }
}
