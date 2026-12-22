// vm/compiler/block_expr.rs — ブロック式（`block:` / `if` / `match` / `for` / `while`）。
//
// ⚠ `block_return` は `result_slot` へ、`loop_yield` は `yield_slot` のリストへ。
// `if`/`match` 式は yield に対して**透過**（`yield_slot=None`）＝外側の for/while/block へ届く。

use crate::ast::{Expr, ListElemKind, MatchArm, Stmt};
use crate::vm::op::Op;

use super::decls::block_body_bails;
use super::diag::bail;
use super::flow::BlockCtx;
use super::Compiler;

/// 本体のどれかがブロック式を跨いで抜ける（`return`）なら載せない。
fn refuse_escape<'a>(site: &'static str, bodies: impl IntoIterator<Item = &'a [Stmt]>) -> Option<()> {
    if bodies.into_iter().any(block_body_bails) {
        bail(site, None);
        return None;
    }
    Some(())
}

impl Compiler {
    /// `block: <stmts>` 式。block_return 値、なければ loop_yield 蓄積リスト、どちらもなければ None。
    ///
    /// `entry_depth` は**この式が始まるオペランド深さ**（#34）。本体の文はこの深さで走るので、
    /// 本体内の `break`/`continue` はこの数だけ `Pop` してから外側ループへ跳ぶ。
    ///
    /// `owns_yields` は「このブロックが `loop_yield` の蓄積先を持つか」（#35）。
    /// **`block:` 式は持ち（true）、`block:` 文は持たない（false）**。ツリーウォークの
    /// `exec_block_stmt`（#33 で削除）は `BLOCK_YIELDS` を push しなかったので、文の中の `loop_yield` は
    /// **外側の for/while 式へ届く**（届く先が無ければ実行時エラー）。ここを true にすると
    /// 蓄積が文に吸い込まれて捨てられる（`for … ->list[int]: block: loop_yield i` が `None` になった）。
    pub(super) fn compile_block_expr(
        &mut self,
        stmts: &[Stmt],
        entry_depth: Option<u16>,
        ann: Option<u32>,
        owns_yields: bool,
    ) -> Option<()> {
        refuse_escape("block-expr-escape", [stmts])?;
        self.with_stmt_base(entry_depth, |c| c.compile_block_expr_inner(stmts, ann, owns_yields))
    }

    /// [`Self::compile_block_expr`] の中身（`block:` 文は `return` を断らずにここから入る）。
    pub(super) fn compile_block_expr_inner(&mut self, stmts: &[Stmt], ann: Option<u32>, owns_yields: bool) -> Option<()> {
        let yield_slot = if owns_yields { Some(self.open_yield_slot(ListElemKind::Val)?) } else { None };
        let result_slot = self.out.alloc_temp()?;
        self.flow.push_block(result_slot, yield_slot, ann);
        self.compile_block_body(stmts)?;
        let ctx = self.flow.block_ctxs.pop()?;
        // 正常フォールスルー: 値 = 蓄積リスト or None（蓄積先を持たなければ常に None）。
        match yield_slot {
            Some(s) => {
                self.out.emit(Op::TakeLocal(s));
                self.out.emit(Op::ListOrNone);
            }
            None => {
                self.out.emit(Op::Nil);
            }
        }
        self.close_value_exits(ctx);
        self.out.free_temp(); // result_slot
        if yield_slot.is_some() {
            self.out.free_temp(); // yield_slot
        }
        Some(())
    }

    /// `loop_yield` の蓄積リストの slot を取り、空のリストを入れる。`elem_kind` は型検査が決めた配列の種類
    /// （`[x * 2.0 for x in xs]` は `f64` の配列・2-4 の ②）。
    fn open_yield_slot(&mut self, elem_kind: ListElemKind) -> Option<u16> {
        let slot = self.out.alloc_temp()?;
        self.out.emit(match elem_kind {
            ListElemKind::Val => Op::BuildEmptyList,
            k => Op::BuildEmptyListOf(k as u8),
        });
        self.out.emit(Op::StoreLocal(slot));
        Some(slot)
    }

    /// 正常に抜けた値が積まれている位置に、`block_return` の出口（値 = `result_slot`）を合流させる。
    fn close_value_exits(&mut self, ctx: BlockCtx) {
        let after_normal = self.out.emit(Op::Jump(0)); // → 式の終わり
        self.out.patch_jumps_here(ctx.end_jumps);
        self.out.emit(Op::TakeLocal(ctx.result_slot));
        self.out.patch_jumps_here(vec![after_normal]);
    }

    /// `if cond -> T: ... [elif][else]` 式。マッチした分岐の block_return 値、なければ None。
    /// yield に対しては透過（yield_slot=None）。
    pub(super) fn compile_if_expr(
        &mut self,
        branches: &[(Expr, Vec<Stmt>)],
        else_body: &Option<Vec<Stmt>>,
        entry_depth: Option<u16>,
        ann: Option<u32>,
    ) -> Option<()> {
        refuse_escape("if-expr-escape", branches.iter().map(|(_, b)| &b[..]).chain(else_body.as_deref()))?;
        self.with_stmt_base(entry_depth, |c| c.compile_value_branches(ann, |c| c.compile_branches(branches, else_body)))
    }

    /// `match subj -> T: arms` 式。マッチしたアームの block_return 値、なければ None。
    pub(super) fn compile_match_expr(
        &mut self,
        subject: &Expr,
        arms: &[MatchArm],
        entry_depth: Option<u16>,
        ann: Option<u32>,
    ) -> Option<()> {
        refuse_escape("matchexpr-escape", arms.iter().map(|arm| &arm.body[..]))?;
        self.with_stmt_base(entry_depth, |c| {
            let subj_temp = c.compile_match_subject(subject)?;
            c.compile_value_branches(ann, |c| c.compile_match_arms(subj_temp, arms))?;
            c.out.free_temp(); // subj_temp
            Some(())
        })
    }

    /// `if` 式・`match` 式の分岐 `branches`（終わりへ跳ぶ命令の位置を返す）をコンパイルし、`block_return` の値（無ければ `None`）を積む。
    fn compile_value_branches(
        &mut self,
        ann: Option<u32>,
        branches: impl FnOnce(&mut Self) -> Option<Vec<usize>>,
    ) -> Option<()> {
        let result_slot = self.out.alloc_temp()?;
        self.out.emit(Op::Nil);
        self.out.emit(Op::StoreLocal(result_slot)); // 既定 None
        self.flow.push_block(result_slot, None, ann);
        let branch_ends = branches(self)?;
        let ctx = self.flow.block_ctxs.pop()?;
        self.out.patch_jumps_here(branch_ends);
        self.out.patch_jumps_here(ctx.end_jumps);
        self.out.emit(Op::TakeLocal(result_slot)); // block_return 値 or None
        self.out.free_temp();
        Some(())
    }

    /// `for target in iter -> T: body` 式。block_return 値、なければ loop_yield 蓄積リスト（空なら None）。
    pub(super) fn compile_for_expr(
        &mut self,
        targets: &[String],
        mut_targets: bool,
        iter: &Expr,
        body: &[Stmt],
        ann: Option<u32>,
        elem_kind: ListElemKind,
    ) -> Option<()> {
        refuse_escape("loopexpr-escape", [body])?;
        // ⚠⚠ ループ変数は**ブロック内の束縛**（規則 2・B4）。`compile_for`（文側）と同じ規則。
        let vars = self.open_for_targets(targets, mut_targets, body)?;
        let yield_slot = self.open_yield_slot(elem_kind)?;
        let result_slot = self.out.alloc_temp()?;
        let head = self.emit_for_head(iter, targets.len())?;
        let ctx = self.compile_for_rounds(&head, &vars, None, |c| {
            c.flow.push_block(result_slot, Some(yield_slot), ann);
            c.compile_scope(targets, body)?;
            c.flow.block_ctxs.pop()
        })?;
        self.emit_loop_value(yield_slot, body, ctx);
        self.free_for_head(&head);
        self.out.free_temp(); // result_slot
        self.out.free_temp(); // yield_slot
        self.close_for_targets(vars);
        Some(())
    }

    /// `while cond -> T: body` 式。block_return 値、なければ loop_yield 蓄積リスト（空なら None）。
    pub(super) fn compile_while_expr(&mut self, cond: &Expr, body: &[Stmt], ann: Option<u32>) -> Option<()> {
        refuse_escape("loopexpr-escape", [body])?;
        let yield_slot = self.open_yield_slot(ListElemKind::Val)?;
        let result_slot = self.out.alloc_temp()?;
        let ctx = self.compile_while_rounds(cond, None, |c| {
            c.flow.push_block(result_slot, Some(yield_slot), ann);
            c.compile_block_body(body)?;
            c.flow.block_ctxs.pop()
        })?;
        self.emit_loop_value(yield_slot, body, ctx);
        self.out.free_temp(); // result_slot
        self.out.free_temp(); // yield_slot
        Some(())
    }

    /// ループの式の値を積む。反復の終わり・`break` → 蓄積リスト or None、`block_return` → その値。
    fn emit_loop_value(&mut self, yield_slot: u16, body: &[Stmt], ctx: BlockCtx) {
        self.out.emit(Op::TakeLocal(yield_slot));
        // `loop_yield` を持つ式の値は積んだリスト（要素が無ければ `[]`・内包表記も）。持たない式は値なし（`None`・型検査が `->T` の
        // `T` に `None` が入ることを確かめる）（open_bugs.md #32・生成コードと同じ判定）
        if !crate::stmt_walk::body_has_loop_yield(body) {
            self.out.emit(Op::ListOrNone);
        }
        self.close_value_exits(ctx);
    }
}
