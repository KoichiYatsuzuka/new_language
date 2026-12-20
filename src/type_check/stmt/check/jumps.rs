// stmt/check/jumps.rs — `block_return` / `loop_yield` / `return` / `break` / `continue` を置ける場所か（open_bugs.md #34）。

use super::*;
use crate::type_check::state::JumpFrame;

impl TypeChecker {
    /// 跳ぶ文 `stmt` の行き先が、関数の本体の仕切りまでにあるか。無ければ静的なエラー `MisplacedJump`。
    ///
    /// - `block_return`: `if` / `match` / `block` の式か `block:` 文の中（`for` / `while` 式の直下は `BlockReturnInLoopExpr`）
    /// - `loop_yield`: `for` / `while` 式の中（入れ子の `for` 文・`if` 式を通ってよい）
    /// - `break` / `continue`: `for` / `while` の文か式の中（入れ子のブロック式を通ってよい）
    /// - `return`: 関数の中で、制御構文の式（`if` / `match` / `block` / `for` / `while` 式）の中でない（`block:` 文の中は書ける）
    ///
    /// ⚠ 以前は実行時の `VmForceError` / `SyntaxError` か、黙って捨てる・無視する（ループの式の無いブロック式の `loop_yield`・
    ///   最上位の `return`）だった。入れ子の関数・非同期のタスクの本体は仕切りで、外の構文へは跳べない。
    pub(super) fn check_jump_place(&mut self, stmt: &Stmt) {
        let misplaced = match stmt {
            Stmt::BlockReturn(..) => {
                let (found, _) = self.state.jump_target(|f| matches!(f, JumpFrame::BlockExpr | JumpFrame::BlockStmt));
                (!found).then_some((
                    "block_return",
                    "it must be inside an `if` / `match` / `block` expression or a `block:` statement",
                ))
            }
            Stmt::LoopYield(..) => {
                let (found, _) = self.state.jump_target(|f| f == JumpFrame::LoopExpr);
                (!found).then_some(("loop_yield", "it must be inside a `for` / `while` expression"))
            }
            Stmt::Break(_) | Stmt::Continue(_) => {
                let (found, _) = self.state.jump_target(|f| matches!(f, JumpFrame::Loop | JumpFrame::LoopExpr));
                let keyword = if matches!(stmt, Stmt::Break(_)) { "break" } else { "continue" };
                (!found).then_some((keyword, "it must be inside a `for` / `while` loop of the same function"))
            }
            Stmt::Return(..) => {
                let (in_expr, in_fn) = self.state.jump_target(|f| matches!(f, JumpFrame::BlockExpr | JumpFrame::LoopExpr));
                if !in_fn {
                    Some(("return", "it must be inside a function"))
                } else if in_expr {
                    Some((
                        "return",
                        "it cannot leave an `if` / `match` / `block` / `for` / `while` expression; pass the value out with \
                         `block_return` (or use a `block:` statement)",
                    ))
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((keyword, place)) = misplaced {
            self.report_error(StaticTypeError { kind: TypeErrorKind::MisplacedJump { keyword, place }, span: None });
        }
    }
}
