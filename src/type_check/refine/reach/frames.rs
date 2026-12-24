// type_check/refine/reach/frames.rs — 構文木の歩き方（1 つのフレームの文と式）。

use std::collections::HashMap;

use super::{Frame, FrameKind, inert_ann};
use super::super::flow::Names;
use crate::ast::{Expr, Param, Stmt};
use crate::decl_names::each_declared_name;
use crate::expr_walk::{self, SubPart};
use crate::stmt_walk::{self, StmtPart};

/// 1 つのフレームの文と式を全部渡す（入れ子の本体には降りない）。
///
/// 定義の文では、定義した所で計算する式（`@装飾子` と、クラス・trait の本体の初期値）だけを渡す。
pub(super) struct InFrame<'f> {
    pub(super) stmt: &'f mut dyn FnMut(&Stmt),
    pub(super) expr: &'f mut dyn FnMut(&Expr),
}

impl InFrame<'_> {
    pub(super) fn body(&mut self, body: &[Stmt]) {
        body.iter().for_each(|s| self.one(s));
    }

    fn one(&mut self, s: &Stmt) {
        (self.stmt)(s);
        decorators(s).iter().for_each(|d| self.value(d));
        stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.value(e),
            StmtPart::Control(b) => self.body(b),
            StmtPart::TypeBody(b) => field_inits(b).for_each(|e| self.value(e)),
            // 別のフレーム（[`frames`]）・別のモジュール・宣言だけの本体
            StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::AsyncBody(_) => {}
            StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
        });
    }

    pub(super) fn value(&mut self, e: &Expr) {
        (self.expr)(e);
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => self.value(e),
            SubPart::Body(b) => self.body(b),
            SubPart::ForTarget(_) => {}
        });
    }
}

/// 定義に付けた `@装飾子` の式。
pub(in crate::type_check::refine) fn decorators(s: &Stmt) -> &[Expr] {
    match s {
        Stmt::FnDef { decorators, .. } | Stmt::ClassDef { decorators, .. } => decorators,
        _ => &[],
    }
}

/// クラス・trait の本体の `const` / `static mut` の初期値。
pub(in crate::type_check::refine) fn field_inits(body: &[Stmt]) -> impl Iterator<Item = &Expr> {
    body.iter().filter_map(|m| match m {
        Stmt::Field { default, .. } => default.as_ref(),
        _ => None,
    })
}

/// 仮引数の既定値のうち、計算するもの（呼び出しのたびに、関数の外側の名前で計算する）。
pub(in crate::type_check::refine) fn defaults(params: &[Param]) -> impl Iterator<Item = (&Param, &Expr)> {
    let literal = |e: &Expr| matches!(e, Expr::Int(_) | Expr::Float(_) | Expr::ImaginaryLit(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None);
    params.iter().filter_map(|p| Some((p, p.default.as_ref()?))).filter(move |(_, e)| !literal(e))
}

/// 既定値の計算を、仮引数の見えない本体として渡す。
fn default_frame(kind: FrameKind, params: &[Param], f: &mut dyn FnMut(&Frame)) {
    let at = crate::token::Span::unknown;
    let body: Vec<Stmt> = defaults(params)
        .map(|(p, e)| match p.mutable {
            // 写さずに束縛するので、本体が書き換え、持ち続けうる
            true => Stmt::Yield(e.clone(), at()),
            false => Stmt::Expr(e.clone(), at()),
        })
        .collect();
    if !body.is_empty() {
        f(&Frame { kind, params: &[], body: &body, alias: false });
    }
}

/// `body` の直下のフレーム（クラスのメソッドも）。既定値の計算は、同じ関数のもう 1 つのフレームにする。
pub(super) fn frames(body: &[Stmt], f: &mut dyn FnMut(&Frame)) {
    let mut on = |s: &Stmt| match s {
        Stmt::FnDef { name, params, body, return_type, .. } => {
            default_frame(FrameKind::Fn(name), params, f);
            f(&Frame { kind: FrameKind::Fn(name), params, body, alias: !inert_ann(return_type.as_deref()) });
        }
        Stmt::GenDef { params, body, yield_type, .. } => {
            default_frame(FrameKind::Gen, params, f);
            f(&Frame { kind: FrameKind::Gen, params, body, alias: !inert_ann(yield_type.as_deref()) });
        }
        Stmt::AsyncAssign { stmts, .. } => f(&Frame { kind: FrameKind::Task, params: &[], body: stmts, alias: false }),
        Stmt::ClassDef { body, .. } => frames(body, f),
        _ => {}
    };
    InFrame { stmt: &mut on, expr: &mut |_| {} }.body(body);
}

/// フレームが束縛する名前。
fn declared(frame: &Frame) -> Names {
    let mut out: Names = frame.params.iter().map(|p| p.name.clone()).collect();
    out.insert("local::args".to_string());
    let mut more = Names::new();
    InFrame {
        stmt: &mut |s| {
            each_declared_name(s, &mut |n, _, _| {
                out.insert(n.to_string());
            });
            match s {
                Stmt::For { targets, .. } => out.extend(targets.iter().cloned()),
                Stmt::Try { handlers, .. } => out.extend(handlers.iter().filter_map(|h| h.name.clone())),
                _ => {}
            }
        },
        expr: &mut |e| {
            if let Expr::ForExpr { targets, .. } = e {
                more.extend(targets.iter().cloned());
            }
        },
    }
    .body(frame.body);
    out.extend(more);
    out
}

/// 最上位で宣言した名前（モジュールごと・`from m import x` の名前も）。
#[derive(Default)]
pub(super) struct Globals(HashMap<String, Names>);

impl Globals {
    pub(super) fn add(&mut self, module: &str, body: &[Stmt]) {
        let names = self.0.entry(module.to_string()).or_default();
        for s in body {
            each_declared_name(s, &mut |n, _, _| {
                names.insert(n.to_string());
            });
        }
    }

    /// フレームが束縛する名前。同じ名前の大域も使うなら、その名前は含まない（どちらを指すかは区別しない）。
    pub(super) fn own(&self, module: &str, frame: &Frame) -> Names {
        let mut out = declared(frame);
        if let Some(globals) = self.0.get(module) {
            out.retain(|n| !globals.contains(n) || !leaks(frame, n));
        }
        out
    }
}

/// フレームが、自分の束縛の見えない所でも `name` を使うか（ブロックの中だけで宣言した名前を、ブロックの外でも使う）。そこでの `name` は、
/// 後ろで宣言する大域。大域を先に宣言してあれば、同じ名前の宣言は型検査がエラーにする。
fn leaks(frame: &Frame, name: &str) -> bool {
    !frame.params.iter().any(|p| p.name == name) && leaks_in(frame.body, name)
}

fn leaks_in(body: &[Stmt], name: &str) -> bool {
    for s in body {
        let (mut hit, mut bound) = (false, false);
        stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => hit |= leaks_out(e, name),
            // `for` の変数と `except .. as e` は、すぐ後の本体で見える
            StmtPart::Control(b) => hit |= !std::mem::take(&mut bound) && leaks_in(b, name),
            StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) => bound |= n == name,
            StmtPart::TargetName(n) => hit |= n == name,
            StmtPart::FnBody { params, body } => hit |= !params.iter().any(|p| p.name == name) && leaks_in(body, name),
            StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) => hit |= leaks_in(b, name),
            StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
        });
        if hit {
            return true;
        }
        let mut declares = false;
        each_declared_name(s, &mut |n, _, _| declares |= n == name);
        if declares {
            return false;
        }
    }
    false
}

fn leaks_out(e: &Expr, name: &str) -> bool {
    let mut hit = matches!(e, Expr::Ident { name: n, .. } if n == name);
    let mut bound = false;
    expr_walk::each_subpart(e, &mut |p| match p {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => hit |= leaks_out(e, name),
        SubPart::Body(b) => hit |= !bound && leaks_in(b, name),
        SubPart::ForTarget(n) => bound |= n == name,
    });
    hit
}

/// `body` の中の式を、入れ子の本体の中も含めて全部渡す。
pub(in crate::type_check::refine) fn each_expr(body: &[Stmt], f: &mut dyn FnMut(&Expr)) {
    InFrame { stmt: &mut |_| {}, expr: f }.body(body);
    frames(body, &mut |inner| each_expr(inner.body, f));
}

/// `body` の文を、入れ子の本体と式の中の文も含めて全部渡す（取り込んだモジュールの本体は含まない）。
pub(super) fn each_stmt(body: &[Stmt], f: &mut dyn FnMut(&Stmt)) {
    fn in_expr(e: &Expr, f: &mut dyn FnMut(&Stmt)) {
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => in_expr(e, f),
            SubPart::Body(b) => each_stmt(b, f),
            SubPart::ForTarget(_) => {}
        });
    }
    for s in body {
        f(s);
        stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => in_expr(e, f),
            StmtPart::Control(b) | StmtPart::GenBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) | StmtPart::AsyncBody(b) => each_stmt(b, f),
            StmtPart::FnBody { body, .. } => each_stmt(body, f),
            StmtPart::ModuleBody(_) | StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
        });
    }
}
