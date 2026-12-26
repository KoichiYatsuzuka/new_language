// self_reads.rs — クラスの関数の本体が `Self` を読むか（open_bugs.md の #80 / #163）。
//
// `static fn` には、どのクラスから呼ばれたかを示す仮引数が無い。`let s = C.st` のように値として読むと、`Self` を読む関数だけはクラスを束縛した値に
// する（`ClassSlots::self_static_names`）。同じ判定を、実行時（`exec/definitions.rs`）・コンパイル（`llvm_codegen/self_class.rs`）・単独で動くプログラムの写し
// （`program_image/runtime_tree.rs`）が使う。
//
// `Self` の読みは、値（`Self(1)`・`Self.K`）と、実行時に確かめる型の中（`x => Self`・`x mustbe list[Self]`・`block ->Self:`）。

use crate::ast::{Expr, Stmt};
use crate::expr_walk::{self, SubPart};
use crate::stmt_walk::{self, StmtPart};

/// 型の綴り `t` が `Self` を含むか（`Self`・`list[Self]`）。
pub(crate) fn names_self(t: &str) -> bool {
    t.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|w| w == "Self")
}

/// 本体が `Self` を読むか。`nested_only` なら、中の関数の本体の読みだけを見る（`async` の本体は、外の関数の `self` を読める）。
pub(crate) fn reads_self(body: &[Stmt], nested_only: bool) -> bool {
    let mut found = false;
    for s in body {
        stmt_walk::each_subpart(s, &mut |part| {
            found |= match part {
                StmtPart::Expr(e) | StmtPart::MatchPattern(e) => expr_reads(e, nested_only),
                StmtPart::Control(b) | StmtPart::AsyncBody(b) => reads_self(b, nested_only),
                StmtPart::FnBody { body: b, .. } | StmtPart::GenBody(b) => reads_self(b, false),
                StmtPart::TypeBody(_)
                | StmtPart::ProtocolBody(_)
                | StmtPart::ModuleBody(_)
                | StmtPart::ForTarget(_)
                | StmtPart::ExceptAlias(_)
                | StmtPart::TargetName(_) => false,
            }
        });
        if found {
            return true;
        }
    }
    false
}

fn expr_reads(e: &Expr, nested_only: bool) -> bool {
    let mut found = !nested_only
        && match e {
            Expr::Ident { name, .. } => name == "Self",
            Expr::Cast { type_name: t, .. } | Expr::MustBe { guard_type: t, .. } | Expr::IsType { type_name: t, .. } => names_self(t),
            Expr::Block { return_type: Some(t), .. }
            | Expr::IfExpr { return_type: Some(t), .. }
            | Expr::WhileExpr { return_type: Some(t), .. }
            | Expr::ForExpr { return_type: Some(t), .. }
            | Expr::MatchExpr { return_type: Some(t), .. } => names_self(t),
            _ => false,
        };
    expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => found |= expr_reads(x, nested_only),
        SubPart::Body(b) => found |= reads_self(b, nested_only),
        SubPart::ForTarget(_) => {}
    });
    found
}
