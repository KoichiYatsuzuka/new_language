// walk_mut.rs — 「この式・文の**直下**には何がぶら下がっているか」を、書き換えられる参照で列挙する（open_bugs.md の #70・2026-12-23）。
//
// `expr_walk` / `stmt_walk`（読むだけの走査の唯一の定義）の、AST を書き換える処理のためのもの。使う側は 2 つ:
// - リゾルバ（`interpreter::resolver`）: 名前の読みに解決の結果を書く
// - ネイティブ codegen（`llvm_codegen::class_fns`）: `static` / `class_method` の呼び出しを最上位の関数の呼び出しに書き換える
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
    /// 型の名前（注釈・`is` / `mustbe` / `=>` の型・`except` の型・テンプレートの型引数）。
    Type(&'a mut String),
}

type P<'a> = PartMut<'a>;

fn opt_type(t: &mut Option<String>, f: &mut impl FnMut(PartMut<'_>)) {
    if let Some(t) = t {
        f(P::Type(t));
    }
}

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
            MatchPattern::IsType(t) => f(P::Type(t)),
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
        Expr::Block { stmts, return_type } => {
            opt_type(return_type, f);
            f(P::Body(stmts));
        }
        Expr::IfExpr { branches, else_body, return_type } => {
            opt_type(return_type, f);
            branches_parts(branches, f);
            opt_body(else_body, f);
        }
        Expr::MatchExpr { subject, arms, return_type } => {
            opt_type(return_type, f);
            f(P::Expr(subject));
            arms_parts(arms, f);
        }
        Expr::ForExpr { iter: head, body, return_type, .. } | Expr::WhileExpr { cond: head, body, return_type } => {
            opt_type(return_type, f);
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
                    CallArg::Positional(x) | CallArg::Keyword { value: x, .. } | CallArg::Spread(x) | CallArg::KwSpread(x) => f(P::Expr(x)),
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
        Expr::TemplateInstantiate { base, type_args } => {
            f(P::Expr(base));
            type_args.iter_mut().for_each(|t| f(P::Type(t)));
        }
        Expr::IsType { expr: e, type_name: t, .. }
        | Expr::MustBe { expr: e, guard_type: t, .. }
        | Expr::Cast { object: e, type_name: t, .. } => {
            f(P::Expr(e));
            f(P::Type(t));
        }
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

/// 関数の本体の文 `stmt` の直下の部分を列挙する。⚠ `match` は exhaustive（`_` を書かない）。
///
/// 入れ子の `fn` / `gen` は別のフレームなので、本体を渡さない（名前の見え方が変わる）。使う側が先に見て、仮引数と一緒に扱う。
#[cfg_attr(not(feature = "native"), allow(dead_code))]
pub(crate) fn each_stmt_part_mut(stmt: &mut Stmt, f: &mut impl FnMut(PartMut<'_>)) {
    match stmt {
        Stmt::Let(_, ann, e, _) | Stmt::Const(_, ann, e, _) | Stmt::Mut(_, ann, e, _) | Stmt::Static(_, ann, e, _) => {
            opt_type(ann, f);
            f(P::Expr(e));
        }
        Stmt::Expr(e, _)
        | Stmt::BlockReturn(e, _)
        | Stmt::LoopYield(e, _)
        | Stmt::Yield(e, _)
        | Stmt::DebugLet(_, e)
        | Stmt::Quote(e)
        | Stmt::LetTuple { value: e, .. }
        | Stmt::Assign { value: e, .. }
        | Stmt::CompoundAssign { value: e, .. } => f(P::Expr(e)),
        Stmt::Return(e, _) | Stmt::Raise { exc: e, .. } => {
            if let Some(e) = e {
                f(P::Expr(e));
            }
        }
        Stmt::AttrAssign { target: a, value: b, .. }
        | Stmt::AttrCompoundAssign { target: a, value: b, .. }
        | Stmt::EventSubscribe { source: a, handler: b, .. }
        | Stmt::EventUnsubscribe { source: a, handler: b, .. } => {
            f(P::Expr(a));
            f(P::Expr(b));
        }
        Stmt::If { branches, else_body, .. } => {
            branches_parts(branches, f);
            opt_body(else_body, f);
        }
        Stmt::While { cond: head, body, .. } | Stmt::For { iter: head, body, .. } => {
            f(P::Expr(head));
            f(P::Body(body));
        }
        Stmt::Match { subject, arms, .. } => {
            f(P::Expr(subject));
            arms_parts(arms, f);
        }
        Stmt::Block(body) => f(P::Body(body)),
        Stmt::Try { body, handlers, finally_body, .. } => {
            f(P::Body(body));
            for h in handlers {
                opt_type(&mut h.exc_type, f);
                f(P::Body(&mut h.body));
            }
            opt_body(finally_body, f);
        }
        Stmt::AsyncAssign { return_type, stmts, .. } => {
            opt_type(return_type, f);
            f(P::Body(stmts));
        }
        Stmt::EnumDef { variants, .. } => variants.iter_mut().filter_map(|(_, e)| e.as_mut()).for_each(|e| f(P::Expr(e))),

        // ── 別のフレーム（この関数の doc）──
        Stmt::FnDef { .. } | Stmt::GenDef { .. } | Stmt::MetaFnDef { .. } => {}
        // ── 関数の本体には書けない定義（`class` などと `import` は最上位だけ・`!装飾子` は展開で消える）──
        Stmt::ClassDef { .. }
        | Stmt::TraitDef { .. }
        | Stmt::ProtocolDef { .. }
        | Stmt::Field { .. }
        | Stmt::NewTypeDef { .. }
        | Stmt::TagDef { .. }
        | Stmt::MetaDecorated { .. }
        | Stmt::Import { .. }
        | Stmt::FromImport { .. } => {}
        // ── 直下に何も持たない文 ──
        Stmt::Break(_) | Stmt::Continue(_) | Stmt::Pass | Stmt::BreakPoint { .. } | Stmt::Freeze(..) => {}
    }
}
