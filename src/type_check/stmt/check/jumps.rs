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

    /// `return` の場所と、値が戻り値の型に入るかを検査する。
    pub(super) fn check_return(&mut self, stmt: &Stmt, expr: Option<&Expr>) {
        self.check_jump_place(stmt);
        if let Some(e) = expr {
            let mut got = self.infer(e);
            // 戻り値がリストのリテラル・内包なら、作る配列の種類を戻り値の型で決める（`return []`・2-4 の ②）
            if let Some(ret) = self.state.current_fn_return().cloned() {
                crate::type_check::infer::note_list_kind(e, &ret);
                if self.negative_into_uint(e, &ret) {
                    got = ret.clone();
                }
                // `new_type` の値（`Meter`）は値の部分を入れる（D-17・2-9）
                self.note_maybe_base(e, &got, &ret, false);
                if !self.types_compatible(&got, &ret, crate::type_check::type_utils::Site::Other) {
                    if self.accept_as_base(e, &got, &ret) {
                        got = ret.clone();
                    }
                }
            }
            // 不一致は戻り値の式を指す（3-3）。
            self.with_anchor_at(e, |c| c.check_return_type(&got));
        }
        // ⚠ 値なしの `return`（早期脱出）は**照合しない**。「戻り値を返し忘れている」
        //    という別の検査であり、既存コードの早期 return を巻き込む。
    }

    /// `block_return` の場所と、値が囲みの式の型に入るかを検査する。
    pub(super) fn check_block_return(&mut self, stmt: &Stmt, expr: &Expr, span: &Span) {
        if self.state.block_return_forbidden() {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::BlockReturnInLoopExpr,
                span: Some(span.clone()),
            });
        } else {
            self.check_jump_place(stmt);
        }
        // ⚠⚠ 値は囲みブロック式の `->T` 注釈と照合する（タスク 5.2・検体 X1/X2/X4）。
        //    以前は**実行時まで**判らなかった（`block ->int: block_return "s"` が
        //    通っていた）。
        let got = self.infer(expr);
        let expected = self.state.block_expr_expected().cloned();
        // 不一致は値の式を指す（3-3）。錨が無ければ文の位置（＝`block_return`）。
        self.with_anchor_at(expr, |c| c.check_block_expr_value(expr, &got, expected, "block_return", None));
    }

    /// `loop_yield` の場所と、値が囲みの式の要素の型に入るかを検査する。
    pub(super) fn check_loop_yield(&mut self, stmt: &Stmt, expr: &Expr) {
        self.check_jump_place(stmt);
        // ⚠ 値は囲み式の `->list[T]` の**要素型**と照合する（タスク 5.2・検体 X3）。
        //
        // ⚠⚠ **いちばん内側の注釈が `list[T]` のときだけ**照合する。
        //    `block_return_typecheck.ar`（#35）が仕様として固定している:
        //    `for ... ->list[int]:` の中の `if ... ->int:` に書いた `loop_yield` は
        //    **検査されない**（内側の注釈が `list[T]` ではないから）。
        //    ここを「外側のループ式まで遡る」実装にすると偽エラーになる（実測）。
        let got = self.infer(expr);
        self.state.note_loop_yield(&got);
        let expected = match self.state.block_expr_expected() {
            Some(InferredType::ListOf(elem)) => Some((**elem).clone()),
            _ => None,
        };
        self.with_anchor_at(expr, |c| c.check_block_expr_value(expr, &got, expected, "loop_yield", None));
    }

    /// `yield` の場所と、値が `gen` の宣言した型に入るかを検査する。
    pub(super) fn check_yield(&mut self, expr: &Expr) {
        // ⚠⚠ `yield` は **`gen` 本体の直下だけ**（bug_fix.md B13）。
        //    コルーチン化の前提（yield は自分のフレームにしか現れない）を守るため。
        if !self.state.in_gen_body() {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::YieldOutsideGenerator,
                span: None,
            });
        }
        // ⚠ 値は `gen` の宣言 yield 型と照合する（タスク 5.2・検体 C8）。
        //    照合先は `check_gen_def` が `current_fn_return` へ入れた要素型。
        let got = self.infer(expr);
        let expected = self.state.current_fn_return().cloned();
        self.with_anchor_at(expr, |c| c.check_block_expr_value(expr, &got, expected, "yield", None));
    }
}
