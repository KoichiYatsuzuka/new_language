// type_check/refine/decl.rs — 宣言に書いた条件・値の引数が、検査できる形か（dependent_types_plan.md の 3-3・3-4）。
//
// 検査できない形（自作の述語の呼び出し・`float` の比較 …）を黙って「不明」にすると、呼び出しのたびに直しようのないエラーが出る。
// 宣言の所で 1 度だけ、何が書けないかを言う。
//
// 条件が消える使い方（関数の値・`@装飾子`・trait の上書き・オーバーロード）も、ここで静的エラーにする: 関数の値の型は条件を
// 持たないので、値を通して呼ぶと照らす所が無い。

use std::rc::Rc;

use super::flow::{Env, Flow, ProblemKind};
use super::sigs::{ClassInfo, FnInfo, ParamInfo};
use super::ty::Ty;
use super::value::Kind;
use crate::ast::{BinOp, Expr, FieldKind, Stmt, UnaryOp};
use crate::dep_syntax::shown;
use crate::token::Span;

/// 条件・値の引数の式の、書けない部分。
struct Bad {
    what: String,
    why: String,
    at: Option<Span>,
}

fn bad(e: &Expr, why: impl Into<String>) -> Bad {
    Bad { what: shown(e), why: why.into(), at: e.anchor_span().cloned() }
}

/// 式を書いた所。
pub(super) struct Place<'x> {
    pub(super) env: &'x Env,
    pub(super) params: &'x [ParamInfo],
    /// 型の `<| |>` の中（前提条件 `{..}` なら偽）。型は後の文でも成り立たなければならないので、書き換えられる値は使えない。
    pub(super) in_type: bool,
}

const NOT_INT: &str = "it is not an `int` whose value is fixed here (an `int` parameter, a value parameter or an `int` constant)";

/// 値の引数・前提条件を持てる特殊メソッド。ほかの特殊メソッドは、書いた呼び出しが無い所（`sorted` の中の `__lt__` …）から呼ばれる。
const REFINABLE_DUNDERS: &[&str] = &[
    "__init__", "__call__", "__getitem__", "__setitem__", "__add__", "__sub__", "__mul__", "__truediv__", "__floordiv__", "__mod__",
    "__pow__", "__and__", "__or__", "__xor__", "__lshift__", "__rshift__",
];

impl Flow<'_> {
    // ── 式 ────────────────────────────────────────────────────────────────────

    /// 前提条件の式 `e` を確かめる。書けない部分があれば報告する。
    pub(super) fn check_cond_decl(&mut self, e: &Expr, p: &Place) {
        if self.quiet > 0 {
            return;
        }
        if let Err(b) = self.cond_decl(e, p) {
            self.report(b.at.as_ref().or(e.anchor_span()), ProblemKind::BadExpr { what: b.what, why: b.why });
        }
    }

    fn cond_decl(&mut self, e: &Expr, p: &Place) -> Result<(), Bad> {
        match e {
            Expr::Bool(_) => Ok(()),
            Expr::UnaryOp { op: UnaryOp::Not, operand } => self.cond_decl(operand, p),
            Expr::BinOp { op: BinOp::And | BinOp::Or, left, right, .. } => {
                self.cond_decl(left, p)?;
                self.cond_decl(right, p)
            }
            Expr::BinOp { op: BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq | BinOp::Eq | BinOp::NotEq, left, right, .. } => {
                self.int_decl(left, p)?;
                self.int_decl(right, p)
            }
            Expr::Ident { .. } | Expr::Attr { .. } => {
                let v = self.decl_value(e, p.env);
                match v.is_some_and(|v| self.info(v).cond.is_some()) {
                    true => Ok(()),
                    false => Err(bad(e, "it is not a condition (compare `int` values, or use a `bool` parameter)")),
                }
            }
            Expr::Call { .. } => Err(bad(
                e,
                "a precondition cannot call a function; express the property as a type instead: `tag Sorted by is_sorted`",
            )),
            Expr::IsType { .. } => Err(bad(e, "write the type in the parameter's annotation instead")),
            e => Err(bad(e, "it is not a condition (use comparisons of `int` values, `and`, `or`, `not`)")),
        }
    }

    /// 値の引数の式 `e` を確かめる。
    pub(super) fn check_value_decl(&mut self, e: &Expr, p: &Place) {
        if self.quiet > 0 {
            return;
        }
        if let Err(b) = self.int_decl(e, p) {
            self.report(b.at.as_ref().or(e.anchor_span()), ProblemKind::BadExpr { what: b.what, why: b.why });
        }
    }

    fn int_decl(&mut self, e: &Expr, p: &Place) -> Result<(), Bad> {
        self.int_parts(e, p)?;
        // 形は書けるが計算できないもの（指数が定数でない `**`・大きすぎる定数）
        match self.decl_poly(e, p.env) {
            Some(_) => Ok(()),
            None => Err(bad(e, "the checker cannot compute it (the exponent of `**` and a shift count must be constants, and divisors must not be 0)")),
        }
    }

    fn int_parts(&mut self, e: &Expr, p: &Place) -> Result<(), Bad> {
        match e {
            Expr::Int(_) => Ok(()),
            Expr::Float(_) => Err(bad(e, "a `float` cannot be compared exactly; only `int` values can be used")),
            Expr::UnaryOp { op: UnaryOp::Neg, operand } => self.int_parts(operand, p),
            Expr::BinOp {
                op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::FloorDiv | BinOp::Mod | BinOp::Pow | BinOp::LShift | BinOp::RShift,
                left,
                right,
                ..
            } => {
                self.int_parts(left, p)?;
                self.int_parts(right, p)
            }
            Expr::BinOp { op: BinOp::Div, .. } => Err(bad(e, "`/` gives a `float`; use `//`")),
            Expr::Ident { name, .. } => {
                if p.env.values.contains_key(name) {
                    return Ok(());
                }
                self.fixed_root(e, p)?;
                let int = match p.env.names.get(name.as_str()) {
                    Some(v) => self.info(*v).int.is_some(),
                    None => self.const_named(&p.env.module, name).is_some(),
                };
                if int { Ok(()) } else { Err(bad(e, NOT_INT)) }
            }
            Expr::Attr { .. } => {
                self.fixed_root(e, p)?;
                if self.decl_poly(e, p.env).is_some() { Ok(()) } else { Err(bad(e, NOT_INT)) }
            }
            Expr::Call { func, args, .. } => {
                let name = match func.as_ref() {
                    Expr::Ident { name, .. } if !self.shadowed(name, p) => name.as_str(),
                    _ => "",
                };
                match (name, args.as_slice()) {
                    ("len", [crate::ast::CallArg::Positional(x)]) => self.len_decl(x, p),
                    ("min" | "max", [crate::ast::CallArg::Positional(a), crate::ast::CallArg::Positional(b)]) => {
                        self.int_parts(a, p)?;
                        self.int_parts(b, p)
                    }
                    _ => Err(bad(e, "only `len(x)`, `min(a, b)` and `max(a, b)` can be called here")),
                }
            }
            e => Err(bad(e, "only `int` values, `len(x)`, `min` / `max` and `+ - * // % ** << >>` can be used here")),
        }
    }

    /// 組み込みの関数の名前を、利用者が別のものに使っているか。
    fn shadowed(&self, name: &str, p: &Place) -> bool {
        p.env.names.contains_key(name) || self.tables.fns.contains_key(&*self.reg.resolve(name))
    }

    fn len_decl(&mut self, x: &Expr, p: &Place) -> Result<(), Bad> {
        self.fixed_root(x, p)?;
        match self.decl_value(x, p.env) {
            Some(v) if self.info(v).kind != Kind::Unknown => Ok(()),
            Some(v) if self.info(v).class.is_some() => {
                Err(bad(x, "`len` of a class instance runs its `__len__`, which the checker does not know; use an `int` field"))
            }
            _ => Err(bad(x, "`len` can only be used on a list / str / tuple / dict / set parameter or field here")),
        }
    }

    /// 型の中で使う名前は、書き換えられないものだけ。
    fn fixed_root(&self, e: &Expr, p: &Place) -> Result<(), Bad> {
        if !p.in_type {
            return Ok(());
        }
        let Some(root) = super::effects::root_name(e) else { return Ok(()) };
        if !p.params.iter().any(|q| q.mutable && &*q.name == root) || self.fixed_field(e, p) {
            return Ok(());
        }
        Err(bad(e, format!("`{root}` is a `mut` parameter, so the value may change while the type stays")))
    }

    /// `mut` の値の、変わらないフィールド（値の引数・`let` / `const`）か。
    fn fixed_field(&self, e: &Expr, p: &Place) -> bool {
        let Expr::Attr { object, attr, .. } = e else { return false };
        let Expr::Ident { name, .. } = object.as_ref() else { return false };
        let class = p.env.names.get(name.as_str()).and_then(|v| self.info(*v).class.as_ref());
        class.is_some_and(|c| {
            c.values.contains(attr) || c.fields.get(attr).is_some_and(|f| matches!(f.kind, FieldKind::Let | FieldKind::Const))
        })
    }

    // ── 型の中の `<| |>` ────────────────────────────────────────────────────────

    /// 型注釈の `<| |>` が、書ける場所にあって個数が合い、中の式が書けるものか。
    pub(super) fn check_ann(&mut self, t: &Ty, at: Option<&Span>, p: &Place) {
        if self.quiet > 0 || !t.has_values() {
            return;
        }
        if let Err((ty, why)) = self.ann_place(t, true, &p.env.module) {
            self.report(at, ProblemKind::BadPlace { ty, why });
            return;
        }
        let mut values = Vec::new();
        t.each_value(&mut |e| values.push(e));
        for e in values {
            if let Err(b) = self.int_decl(e, p) {
                self.report(at, ProblemKind::BadExpr { what: b.what, why: b.why });
                return;
            }
        }
    }

    /// `top`: 値そのものの型（`Option` / `Union` / `Intersection` の中身も）。偽なら容器の要素の型。
    fn ann_place(&self, t: &Ty, top: bool, module: &str) -> Result<(), (String, String)> {
        let no = |ty: &str, why: String| Err((ty.to_string(), why));
        match t {
            Ty::Plain(s) if s.contains("<|") => no(s, "a function type cannot carry value arguments".to_string()),
            Ty::Plain(_) => Ok(()),
            Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().try_for_each(|t| self.ann_place(t, top, module)),
            Ty::Named { name, args, values } => {
                if let Some(vs) = values {
                    let class = self.class_in(&t.head(), module);
                    let want = match &class {
                        _ if name == "list" => 1,
                        Some(c) => c.values.len(),
                        None => 0,
                    };
                    if want == 0 {
                        return no(name, "it takes no value arguments (only `list` and a class declared with `<|N: int|>` do)".to_string());
                    }
                    if vs.len() != want {
                        return no(name, format!("it takes {want} value argument(s), got {}", vs.len()));
                    }
                    if name == "list" && !top {
                        return no(name, "the length of a list inside a list or a dict cannot be written".to_string());
                    }
                }
                if !args.iter().any(Ty::has_values) {
                    return Ok(());
                }
                match name.as_str() {
                    "tuple" => args.iter().try_for_each(|t| self.ann_place(t, true, module)),
                    "list" => args.iter().try_for_each(|t| self.ann_place(t, false, module)),
                    "dict" if !args[0].has_values() => args.iter().try_for_each(|t| self.ann_place(t, false, module)),
                    _ => no(name, "value arguments cannot be written inside its type arguments (only inside `list`, `tuple` and the values of `dict`)".to_string()),
                }
            }
        }
    }

    // ── 関数・クラスの宣言 ──────────────────────────────────────────────────────

    /// 関数・メソッドの宣言（型の `<| |>` と前提条件）。`env` は仮引数の値の表。
    pub(super) fn check_fn_decl(&mut self, info: &FnInfo, env: &Env, at: Option<&Span>) {
        let anns = info.params.iter().filter_map(|p| p.ty.clone()).chain(info.ret.clone());
        for t in anns.collect::<Vec<Rc<Ty>>>() {
            self.check_ann(&t, at, &Place { env, params: &info.params, in_type: true });
        }
        for p in info.params.iter().filter(|p| p.variadic && p.ty.as_deref().is_some_and(Ty::has_values)) {
            let ty = p.ann.clone().unwrap_or_default();
            self.report(at, ProblemKind::BadPlace { ty, why: "a variadic parameter cannot have value arguments in its type".to_string() });
        }
        for c in &info.conds {
            self.check_cond_decl(c, &Place { env, params: &info.params, in_type: false });
        }
    }

    /// 条件が消える宣言: オーバーロードと `@装飾子`。
    pub(super) fn check_fn_uses(&mut self, info: &FnInfo, overloads: usize, decorated: bool, at: Option<&Span>) {
        if !info.refined() {
            return;
        }
        // 値の引数を持つクラスには、自動の `__init__` も並ぶ（呼び出しのほうで、どれが呼ばれるか決まらなければ静的エラー）
        if overloads > 1 && info.name != "__init__" {
            self.lost(&info.shown, "cannot be overloaded (which overload runs is decided without looking at them)", at);
        }
        if decorated {
            self.lost(&info.shown, "cannot be decorated with `@` (the decorator receives it as a plain function)", at);
        }
    }

    /// クラスのメソッド `info` が、条件を見ない呼び出し（特殊メソッドの暗黙の呼び出し・trait の型を通した呼び出し）で走りうるか。
    pub(super) fn check_method_uses(&mut self, c: &ClassInfo, info: &FnInfo, at: Option<&Span>) {
        if !info.demanding() {
            return;
        }
        if info.name.starts_with("__") && info.name.ends_with("__") && !REFINABLE_DUNDERS.contains(&info.name.as_str()) {
            self.lost(&info.shown, "cannot be a special method that the language calls implicitly", at);
        }
        if let Some(t) = self.trait_declaring(&c.name, &info.name, 0) {
            self.lost(&info.shown, &format!("cannot implement `{t}.{}` (a call through `{t}` would not check them)", info.name), at);
        }
    }

    /// 利用者が書いた `__init__`（本体 `body`）は、クラスの値の引数を 1 度ずつ、本体の一番外側で代入する。
    pub(super) fn check_value_inits(&mut self, c: &ClassInfo, info: &FnInfo, body: &[Stmt], at: Option<&Span>) {
        if info.name != "__init__" || info.generated {
            return;
        }
        for n in &c.values {
            let stores = |s: &Stmt| {
                matches!(s, Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, .. }
                    if attr == n && matches!(object.as_ref(), Expr::Ident { name, .. } if name == "self"))
            };
            if body.iter().filter(|s| stores(s)).count() != 1 || nested_store(body, &stores, 0) {
                let hint = format!("assign it exactly once at the top level of `__init__`: `self.{n} = ..`");
                self.report(at, ProblemKind::Undetermined { value: n.clone(), func: info.shown.clone(), hint });
                return;
            }
        }
    }

    /// `class` の基底の trait のうち、メソッド `method` を宣言しているもの。
    fn trait_declaring(&self, class: &str, method: &str, depth: u32) -> Option<String> {
        if depth > 32 {
            return None;
        }
        for b in self.reg.class_bases(class)? {
            let head = b.split('[').next().unwrap_or(b);
            if self.reg.trait_methods(head).is_some_and(|m| m.contains_key(method)) {
                return Some(head.to_string());
            }
            if let Some(t) = self.trait_declaring(head, method, depth + 1) {
                return Some(t);
            }
        }
        None
    }

    /// 条件を持つ関数・クラスの、条件が消える使い方。
    pub(super) fn lost(&mut self, func: &str, why: &str, at: Option<&Span>) {
        self.report(at, ProblemKind::Lost { func: func.to_string(), why: why.to_string() });
    }

    /// 関数・クラスを**値として**読む（呼ばずに渡す・束縛する）。値の型は条件を持たない。
    pub(super) fn check_value_use(&mut self, fns: &[Rc<FnInfo>], class: Option<&Rc<ClassInfo>>, at: Option<&Span>) {
        if self.quiet > 0 {
            return;
        }
        let f = fns.iter().find(|f| f.refined()).map(|f| f.shown.clone());
        let c = class.filter(|c| c.construction_refined()).map(|c| c.name.to_string());
        if let Some(name) = f.or(c) {
            self.lost(&name, "cannot be used as a value (a call through the value would not check them); call it directly", at);
        }
    }
}

/// 本体の入れ子（`if`・ループなど）の中に `stores` の文があるか。
fn nested_store(body: &[Stmt], stores: &dyn Fn(&Stmt) -> bool, depth: u32) -> bool {
    let mut hit = false;
    for s in body {
        hit |= depth > 0 && stores(s);
        crate::stmt_walk::each_subpart(s, &mut |p| {
            if let crate::stmt_walk::StmtPart::Control(b) = p {
                hit |= nested_store(b, stores, depth + 1);
            }
        });
    }
    hit
}
