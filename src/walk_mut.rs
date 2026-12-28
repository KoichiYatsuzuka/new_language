// walk_mut.rs — 「この式の**直下**には何がぶら下がっているか」を、書き換えられる参照で列挙する（open_bugs.md の #70・2026-12-23）。
//
// `expr_walk`（読むだけの走査の唯一の定義）の、AST を書き換える処理のためのもの。使うのはリゾルバ（`interpreter::resolver`・名前の読みに
// 解決の結果を書く）。型の名前は渡さない（書き換える側が無い）。
//
// 仕掛けは `expr_walk` と同じ 2 段: 列挙の `match` は exhaustive（variant を足すとここが止まる）、[`PartMut`] は使う側が exhaustive に
// match する。⚠ `_ => {}` を書き足さないこと。

use crate::ast::{CallArg, CodePiece, DepExpr, DictEntry, Expr, MatchArm, MatchPattern, SeqEntry, Stmt};

/// 直下にぶら下がっているものの種類。
pub(crate) enum PartMut<'a> {
    /// 部分式。
    Expr(&'a mut Expr),
    /// 同じフレームの文の本体。
    Body(&'a mut Vec<Stmt>),
}

type P<'a> = PartMut<'a>;

fn opt_body(b: &mut Option<Vec<Stmt>>, f: &mut impl FnMut(PartMut<'_>)) {
    if let Some(b) = b {
        f(P::Body(b));
    }
}

fn branches_parts(branches: &mut [(Expr, Vec<Stmt>)], f: &mut impl FnMut(PartMut<'_>)) {
    for (cond, body) in branches {
        f(P::Expr(cond));
        f(P::Body(body));
    }
}

fn arms_parts(arms: &mut [MatchArm], f: &mut impl FnMut(PartMut<'_>)) {
    for arm in arms {
        match &mut arm.pattern {
            MatchPattern::Case(e) => f(P::Expr(e)),
            MatchPattern::IsType(_) => {}
        }
        f(P::Body(&mut arm.body));
    }
}

/// `expr` の直下の部分を列挙する。⚠ `match` は exhaustive（`_` を書かない）。
pub(crate) fn each_expr_part_mut(expr: &mut Expr, f: &mut impl FnMut(PartMut<'_>)) {
    match expr {
        Expr::CodeBlock(lines) => {
            for piece in lines.iter_mut().flat_map(|l| &mut l.pieces) {
                match piece {
                    CodePiece::Token(_) => {}
                    CodePiece::Splice(e) => f(P::Expr(e)),
                }
            }
        }
        Expr::MetaInfo(e) | Expr::UnaryOp { operand: e, .. } | Expr::Attr { object: e, .. } | Expr::TraitAccess { object: e, .. } => {
            f(P::Expr(e))
        }
        Expr::Block { stmts, return_type: _ } => {
            f(P::Body(stmts));
        }
        Expr::IfExpr { branches, else_body, return_type: _ } => {
            branches_parts(branches, f);
            opt_body(else_body, f);
        }
        Expr::MatchExpr { subject, arms, return_type: _ } => {
            f(P::Expr(subject));
            arms_parts(arms, f);
        }
        Expr::ForExpr { iter: head, body, .. } | Expr::WhileExpr { cond: head, body, return_type: _ } => {
            f(P::Expr(head));
            f(P::Body(body));
        }
        Expr::BinOp { left: a, right: b, .. } | Expr::Subscript { object: a, index: b, .. } => {
            f(P::Expr(a));
            f(P::Expr(b));
        }
        Expr::Call { func, args, .. } => {
            f(P::Expr(func));
            for arg in args {
                match arg {
                    CallArg::Positional(x) | CallArg::Keyword { value: x, .. } | CallArg::Spread(x) | CallArg::KwSpread(x) | CallArg::VariadicSpread(x) => f(P::Expr(x)),
                    CallArg::Variadic(xs) => xs.iter_mut().for_each(|x| f(P::Expr(x))),
                }
            }
        }
        Expr::Slice { begin, end, step } => [begin, end, step].into_iter().flatten().for_each(|x| f(P::Expr(x))),
        Expr::List(items, _) | Expr::Tuple(items) | Expr::Set(items) => {
            for x in items {
                let (SeqEntry::Item(e) | SeqEntry::Spread(e)) = x;
                f(P::Expr(e));
            }
        }
        Expr::Dict(entries, _) => {
            for e in entries {
                match e {
                    DictEntry::Pair(k, v) => {
                        f(P::Expr(k));
                        f(P::Expr(v));
                    }
                    DictEntry::Spread(src) => f(P::Expr(src)),
                }
            }
        }
        Expr::TemplateInstantiate { base, type_args: _ } => f(P::Expr(base)),
        Expr::IsType { expr: e, .. } | Expr::MustBe { expr: e, .. } | Expr::Cast { object: e, .. } => f(P::Expr(e)),
        // 依存型の式（型検査の前に消える・`type_check::refine::lower`）
        Expr::Dep(d) => match &mut **d {
            DepExpr::ValueArgs { base, values } => {
                f(P::Expr(base));
                values.iter_mut().for_each(|v| f(P::Expr(v)));
            }
            DepExpr::Assume { value, .. } => f(P::Expr(value)),
        },

        // ── 直下に何も持たないもの（リテラルと名前）──
        Expr::Int(_) | Expr::Float(_) | Expr::ImaginaryLit(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None | Expr::Undefined => {}
        Expr::Ident { .. } | Expr::DebugVar(_) | Expr::LocalVar(_) => {}
    }
}
