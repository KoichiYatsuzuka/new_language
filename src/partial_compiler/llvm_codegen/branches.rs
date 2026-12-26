// llvm_codegen/branches.rs — 文と式の `while` / `match` が共有する生成。

use super::*;
use crate::ast::{MatchArm, Stmt};

impl GenCtx<'_> {
    /// `while cond: body` の生成。`exit_blk` は `break` の行き先で、抜けた後はそこから続ける。`ctx` は式の `while` の結果の受け皿。
    pub(super) fn gen_while_loop(&mut self, cond: &Expr, body: &[Stmt], [cond_blk, body_blk, exit_blk]: [&str; 3], ctx: Option<BlockCtx>) {
        let pre_pos = self.loop_pre_pos();
        self.br(cond_blk);
        self.start_block(cond_blk);
        let cond_pushes = self.push_sites;
        let cc = self.gen_branch_cond(cond);
        // 条件が積まなければ、保存点を遅らせて取る（3-14 の ⅶ）
        let lazy = self.push_sites == cond_pushes;
        self.br_cond(&cc, body_blk, exit_blk);
        self.start_block(body_blk);
        let in_block = ctx.is_some();
        self.block_stack.extend(ctx);
        self.loop_lazy = lazy;
        self.gen_loop_body(body, cond_blk, exit_blk, pre_pos, &mut |_| {}, |_| {});
        if in_block {
            self.block_stack.pop();
        }
        self.start_block(exit_blk);
    }

    /// `match subject:` の生成。どのアームの後も `merge` へ行き、そこから続ける。`ctx` は式の `match` の結果の受け皿。
    pub(super) fn gen_match(&mut self, subject: &Expr, arms: &[MatchArm], merge: &str, ctx: Option<BlockCtx>) {
        let temps = self.begin_py_temps(&[subject]);
        let subj = self.begin_match(subject, arms);
        let in_block = ctx.is_some();
        self.block_stack.extend(ctx);
        for (i, arm) in arms.iter().enumerate() {
            let is_last = i == arms.len() - 1;
            let body_blk = self.fresh_blk();
            let next_blk = if is_last && temps.is_none() { merge.to_string() } else { self.fresh_blk() };
            self.emit_match_arm(&subj, &arm.pattern, &body_blk, &next_blk);
            self.start_block(&body_blk);
            self.rewind_py_temps(&temps);
            self.gen_stmts(&arm.body);
            self.br(merge);
            if next_blk != merge {
                self.start_block(&next_blk);
            }
        }
        // どのアームにも合わなかった経路
        if temps.is_some() {
            self.rewind_py_temps(&temps);
            self.br(merge);
        }
        if in_block {
            self.block_stack.pop();
        }
        self.start_block(merge);
    }
}
