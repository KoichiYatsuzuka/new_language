// llvm_codegen/for_mut.rs — `for mut x in ..` を、隠した変数で回る `for` と本体の先頭の `mut x = ..` に書き直す（full_compile_plan.md 5-5・D-12）。
//
//   for mut a, _ in ps:          for $a, _ in ps:
//       <本体>             →         mut a = $a
//                                    <本体>
//
// `for mut` の変数は反復ごとの新しい `mut` の変数で、要素を `mut` の宣言と同じく写して束縛する（D-11・known_bugs.md #59）。書き直した形は
// その意味そのものなので、以降のコード生成は `for mut` を知らなくてよい。書き直すのは生成コードへ渡す写しだけで、VM が走らせる構文木は変えない。
//
// 隠した変数の名前は `$` で始める（利用者の名前には使えない字）。`mut` でないループ変数は Python のオブジェクトを受けないが、隠した変数は受ける
// （[`is_hidden`]・`mut a = $a` は Python のオブジェクトをそのまま共有する）。

use crate::ast::{CallArg, CodePiece, DictEntry, Expr, MatchArm, MatchPattern, Param, SeqEntry, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::token::Span;

/// `name` が [`lower`] の作った隠したループ変数か。
pub(super) fn is_hidden(name: &str) -> bool {
    name.starts_with('$')
}

/// `stmts`（モジュールの最上位の文）のどこかに `for mut` があれば、全部を書き直した写し。無ければ `None`。
pub(super) fn lower(stmts: &[Stmt]) -> Option<Vec<Stmt>> {
    if !stmts_have(stmts) {
        return None;
    }
    let mut out = stmts.to_vec();
    in_stmts(&mut out);
    Some(out)
}

fn stmts_have(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| {
        if matches!(s, Stmt::For { mut_targets: true, .. }) {
            return true;
        }
        let mut found = false;
        crate::stmt_walk::each_subpart(s, &mut |part| {
            found = found
                || match part {
                    StmtPart::Expr(e) | StmtPart::MatchPattern(e) => expr_has(e),
                    StmtPart::Control(b) | StmtPart::GenBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) | StmtPart::AsyncBody(b) => {
                        stmts_have(b)
                    }
                    StmtPart::FnBody { params, body } => params.iter().any(|p| p.default.as_ref().is_some_and(expr_has)) || stmts_have(body),
                    // 別のモジュールの本体は、そのモジュールの `.arc` で書き直す
                    StmtPart::ModuleBody(_) => false,
                    StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => false,
                };
        });
        found
    })
}

fn expr_has(e: &Expr) -> bool {
    if matches!(e, Expr::ForExpr { mut_targets: true, .. }) {
        return true;
    }
    let mut found = false;
    crate::expr_walk::each_subpart(e, &mut |part| {
        found = found
            || match part {
                SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => expr_has(x),
                SubPart::Body(b) => stmts_have(b),
                SubPart::ForTarget(_) => false,
            };
    });
    found
}

/// `for` の変数を隠した名前に替え、`mut x = $x` を本体の先頭に足す。
fn hide_targets(targets: &mut [String], mut_targets: &mut bool, body: &mut Vec<Stmt>, span: &Span) {
    if !std::mem::take(mut_targets) {
        return;
    }
    let mut binds = Vec::new();
    for t in targets.iter_mut().filter(|t| *t != "_") {
        let hidden = format!("${t}");
        let value = Expr::Ident {
            name: hidden.clone(),
            node_id: 0,
            konst: Default::default(),
            res: crate::ast::Resolution::Unresolved,
            span: span.clone(),
        };
        binds.push(Stmt::Mut(std::mem::replace(t, hidden), None, value, span.clone()));
    }
    body.splice(0..0, binds);
}

fn in_stmts(stmts: &mut [Stmt]) {
    stmts.iter_mut().for_each(in_stmt);
}

fn in_params(params: &mut [Param]) {
    params.iter_mut().filter_map(|p| p.default.as_mut()).for_each(in_expr);
}

fn in_arms(arms: &mut [MatchArm]) {
    for a in arms {
        if let MatchPattern::Case(e) = &mut a.pattern {
            in_expr(e);
        }
        in_stmts(&mut a.body);
    }
}

fn in_branches(branches: &mut [(Expr, Vec<Stmt>)], else_body: &mut Option<Vec<Stmt>>) {
    for (c, b) in branches {
        in_expr(c);
        in_stmts(b);
    }
    if let Some(b) = else_body {
        in_stmts(b);
    }
}

fn in_stmt(stmt: &mut Stmt) {
    match stmt {
        Stmt::Expr(e, ..)
        | Stmt::Let(_, _, e, _)
        | Stmt::Const(_, _, e, _)
        | Stmt::Mut(_, _, e, _)
        | Stmt::Static(_, e, _)
        | Stmt::BlockReturn(e, _)
        | Stmt::LoopYield(e, _)
        | Stmt::Yield(e, _)
        | Stmt::DebugLet(_, e)
        | Stmt::Quote(e) => in_expr(e),
        Stmt::LetTuple { value, .. } | Stmt::Assign { value, .. } | Stmt::CompoundAssign { value, .. } => in_expr(value),
        Stmt::Return(e, _) | Stmt::Raise { exc: e, .. } | Stmt::Field { default: e, .. } => {
            if let Some(e) = e {
                in_expr(e);
            }
        }
        Stmt::AttrAssign { target, value, .. } | Stmt::AttrCompoundAssign { target, value, .. } => {
            in_expr(target);
            in_expr(value);
        }
        Stmt::EventSubscribe { source, handler, .. } | Stmt::EventUnsubscribe { source, handler, .. } => {
            in_expr(source);
            in_expr(handler);
        }
        Stmt::If { branches, else_body, .. } => in_branches(branches, else_body),
        Stmt::While { cond, body, .. } => {
            in_expr(cond);
            in_stmts(body);
        }
        Stmt::For { targets, mut_targets, iter, body, span } => {
            in_expr(iter);
            in_stmts(body);
            hide_targets(targets, mut_targets, body, span);
        }
        Stmt::Match { subject, arms, .. } => {
            in_expr(subject);
            in_arms(arms);
        }
        Stmt::Block(body) => in_stmts(body),
        Stmt::Try { body, handlers, finally_body, .. } => {
            in_stmts(body);
            handlers.iter_mut().for_each(|h| in_stmts(&mut h.body));
            if let Some(b) = finally_body {
                in_stmts(b);
            }
        }
        Stmt::FnDef { params, body, decorators, .. } => {
            in_params(params);
            decorators.iter_mut().for_each(in_expr);
            in_stmts(body);
        }
        Stmt::GenDef { params, body, .. } | Stmt::MetaFnDef { params, body, .. } => {
            in_params(params);
            in_stmts(body);
        }
        Stmt::ClassDef { body, decorators, .. } => {
            decorators.iter_mut().for_each(in_expr);
            in_stmts(body);
        }
        Stmt::TraitDef { body, .. } | Stmt::ProtocolDef { body, .. } => in_stmts(body),
        Stmt::MetaDecorated { target, .. } => in_stmt(target),
        Stmt::AsyncAssign { stmts, .. } => in_stmts(stmts),
        Stmt::EnumDef { variants, .. } => variants.iter_mut().filter_map(|(_, e)| e.as_mut()).for_each(in_expr),
        // 別のモジュールの本体（そのモジュールの `.arc` で書き直す）と、式も本体も持たない文
        Stmt::Import { .. }
        | Stmt::FromImport { .. }
        | Stmt::NewTypeDef { .. }
        | Stmt::Freeze(..)
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::Pass
        | Stmt::BreakPoint { .. } => {}
        // 型検査の入口がクラスにする
        Stmt::TagDef { .. } => unreachable!("{}", crate::dep_syntax::not_lowered()),
    }
}

fn in_expr(expr: &mut Expr) {
    match expr {
        Expr::ForExpr { targets, mut_targets, iter, body, .. } => {
            in_expr(iter);
            in_stmts(body);
            let span = iter.anchor_span().cloned().unwrap_or_else(Span::unknown);
            hide_targets(targets, mut_targets, body, &span);
        }
        Expr::WhileExpr { cond, body, .. } => {
            in_expr(cond);
            in_stmts(body);
        }
        Expr::Block { stmts, .. } => in_stmts(stmts),
        Expr::IfExpr { branches, else_body, .. } => in_branches(branches, else_body),
        Expr::MatchExpr { subject, arms, .. } => {
            in_expr(subject);
            in_arms(arms);
        }
        Expr::BinOp { left, right, .. } => {
            in_expr(left);
            in_expr(right);
        }
        Expr::Subscript { object, index, .. } => {
            in_expr(object);
            in_expr(index);
        }
        Expr::Call { func, args, .. } => {
            in_expr(func);
            for a in args {
                match a {
                    CallArg::Positional(x) | CallArg::Keyword { value: x, .. } | CallArg::Spread(x) | CallArg::KwSpread(x) => in_expr(x),
                    CallArg::Variadic(xs) => xs.iter_mut().for_each(in_expr),
                }
            }
        }
        Expr::UnaryOp { operand: x, .. }
        | Expr::Attr { object: x, .. }
        | Expr::TraitAccess { object: x, .. }
        | Expr::TemplateInstantiate { base: x, .. }
        | Expr::IsType { expr: x, .. }
        | Expr::MustBe { expr: x, .. }
        | Expr::Cast { object: x, .. }
        | Expr::MetaInfo(x) => in_expr(x),
        Expr::Slice { begin, end, step } => [begin, end, step].into_iter().flatten().for_each(|x| in_expr(x)),
        Expr::List(items, _) | Expr::Tuple(items) | Expr::Set(items) => {
            for x in items {
                let (SeqEntry::Item(e) | SeqEntry::Spread(e)) = x;
                in_expr(e);
            }
        }
        Expr::Dict(entries, _) => {
            for e in entries {
                match e {
                    DictEntry::Pair(k, v) => {
                        in_expr(k);
                        in_expr(v);
                    }
                    DictEntry::Spread(x) => in_expr(x),
                }
            }
        }
        Expr::CodeBlock(lines) => {
            for p in lines.iter_mut().flat_map(|l| l.pieces.iter_mut()) {
                match p {
                    CodePiece::Token(_) => {}
                    CodePiece::Splice(e) => in_expr(e),
                }
            }
        }
        // 式も本体も持たない式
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
        // 型検査の入口が消す
        Expr::Dep(_) => unreachable!("{}", crate::dep_syntax::not_lowered()),
    }
}
