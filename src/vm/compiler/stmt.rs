// vm/compiler/stmt.rs — 文の**振り分け表**（`compile_stmt`）と、文を抜ける文（`return` / `break` / `block_return` …）。
//
// ⚠ 文の入口はオペランドスタックが平衡（#34）。この文の**最初の**式にだけ深さを伝える。
// ⚠ **必ず失敗する文は bail せず `Op::Fail` で同じ文言を出す**（#34）。bail すると
// `VmForceError` になり、本来のエラー文言が消える。

use crate::ast::{BinOp, Expr, Stmt};
use crate::vm::op::{elem_type_of_list_ann, Op, TypeTag};

use super::decl_stmt::NestedFn;
use super::diag::bail;
use super::Compiler;

impl Compiler {
    pub(super) fn compile_stmt(&mut self, stmt: &Stmt) -> Option<()> {
        if !self.mode.is_debug_repl() {
            self.out.mark_stmt_start(stmt);
        }
        self.names.reclaim_for_targets(stmt);
        // 文の入口はオペランドスタックが平衡（#34）。この文の**最初の**式にだけ深さを伝える。
        // `compile_expr` が `take()` するので 2 つ目以降の式は `None`（＝保守的に bail）になる。
        self.flow.pending = self.flow.stmt_base;
        match stmt {
            Stmt::Expr(e, ..) => {
                self.compile_expr(e)?;
                self.out.emit(Op::Pop);
            }
            // `quote <Code>` は**関数を抜ける**（設計書 §1.3）。⇒ `return` と同じ形に落とす。
            // ⚠ 置く値が `Code` かどうかは型検査（1-5）と展開器が見る。VM は値を返すだけ。
            Stmt::Return(Some(e), _) | Stmt::Quote(e) => {
                self.compile_expr(e)?;
                // #37: 開いている `finally` を**全部**走らせてから返す（内側から）。
                // ⚠ 戻り値が 1 つ積まれた上で finally が走る（#40）。
                self.emit_unwind_tries(0, 1)?;
                self.out.emit(Op::Return);
            }
            Stmt::Return(None, _) => {
                self.emit_unwind_tries(0, 0)?;
                self.out.emit(Op::ReturnNil);
            }
            Stmt::Assign { name, value, .. } => self.compile_name_assign(name, value)?,
            Stmt::CompoundAssign { name, op, value, node_id, .. } => self.compile_name_compound_assign(name, op, value, *node_id)?,
            Stmt::If { branches, else_body, span: _ } => {
                let end_jumps = self.compile_branches(branches, else_body)?;
                self.out.patch_jumps_here(end_jumps);
            }
            Stmt::While { cond, body, span: _ } => {
                let entry_base = self.flow.stmt_base;
                self.compile_while_rounds(cond, entry_base, |c| c.compile_block_body(body))?;
            }
            Stmt::Match { subject, arms, .. } => self.compile_match(subject, arms)?,
            Stmt::For { targets, mut_targets, iter, body, span: _ } => self.compile_for(targets, *mut_targets, iter, body)?,
            Stmt::Break(_) => self.compile_break()?,
            Stmt::Continue(_) => self.compile_continue()?,
            // ── ローカル宣言（exec_let / exec の const・mut と同一セマンティクス） ──
            Stmt::Const(name, ty, e, _) => self.compile_const_or_mut(name, ty, e, false)?,
            Stmt::Mut(name, ty, e, _) => self.compile_const_or_mut(name, ty, e, true)?,
            Stmt::Let(name, ty, e, _) => self.compile_let(name, ty, e)?,
            Stmt::Static(name, expr, span) => self.compile_static(name, expr, span)?,
            Stmt::LetTuple { targets, value, .. } => self.compile_let_tuple(stmt, targets, value)?,
            Stmt::Freeze(name, span) => self.compile_freeze(name, span),
            Stmt::EnumDef { src: _, name, variants, .. } => self.compile_enum_def(name, variants)?,
            // 入れ子 `gen`（B13 段階 E）。⚠ `GenDef` にデコレータは無い。
            Stmt::GenDef { name, template_params, params, yield_type, body, .. } => {
                let group = self.names.fn_group(stmt);
                self.compile_nested_fn_def(NestedFn {
                    name,
                    template_params,
                    params,
                    body,
                    decorators: &[],
                    return_type: yield_type,
                    is_generator: true,
                    group,
                })?;
            }
            Stmt::FnDef { name, template_params, params, body, decorators, return_type, .. } => {
                let group = self.names.fn_group(stmt);
                self.compile_nested_fn_def(NestedFn {
                    name,
                    template_params,
                    params,
                    body,
                    decorators,
                    return_type,
                    is_generator: false,
                    group,
                })?;
            }
            Stmt::AttrAssign { target, value, span: _ } => self.compile_attr_assign(target, value)?,
            // 複合代入（属性・添字）。⚠ #62 で**アームを 1 つに統合**した
            // （以前は添字用のパターンガード付きアームが別にあり、同じ文種別を 2 箇所で受けていた）。
            Stmt::AttrCompoundAssign { target, op, value, span: _ } => self.compile_attr_compound_assign(target, op, value)?,
            Stmt::Raise { exc: Some(e), span } => {
                self.compile_expr(e)?;
                let si = self.out.add_span(span);
                self.out.emit(Op::Raise(si));
            }
            Stmt::Raise { exc: None, .. } => {
                self.out.emit(Op::Reraise); // bare raise（再送出）
            }
            Stmt::Try { body, handlers, finally_body, span: _ } => self.compile_try(body, handlers, finally_body)?,
            Stmt::BlockReturn(e, _) => self.compile_block_return(e)?,
            Stmt::LoopYield(e, _) => self.compile_loop_yield(e)?,
            // ジェネレータ本体の `yield expr`（タスク #8）。値を評価して yield 収集バッファへ産出する。
            // eager 収集なので制御は継続（ツリーウォークの `Stmt::Yield` と同一）。
            Stmt::Yield(e, _) => {
                self.compile_expr(e)?;
                self.out.emit(Op::Yield);
            }
            // `target <- async->T: body`（タスク #9）。AsyncManager にタスクを投入する。
            Stmt::AsyncAssign { target, stmts, .. } => self.compile_async_assign(target, stmts)?,
            Stmt::Block(body) => self.compile_block_stmt(body)?,
            // `pass` は何も出さない（#27）。ツリーウォークも `ExecResult::Normal` を返すだけ。
            // 文境界の予約（`mark_stmt_start`）は入口で済んでいるので、
            // 命令を 1 つも出さなくてもデバッガの停止位置はずれない。
            Stmt::Pass => {}
            // `break_point`（#27）: デバッガ REPL へ入る。ツリーウォークと同じ `exec_breakpoint`。
            Stmt::BreakPoint { span } => {
                let si = self.out.add_span(span);
                self.out.emit(Op::BreakPoint(si));
            }
            // `src on/once handler` / `src off handler`（#27-c）。
            // 評価順（source → handler）はツリーウォークと同じ。
            Stmt::EventSubscribe { source, handler, is_once, is_async, .. } => {
                self.compile_expr(source)?;
                self.compile_expr(handler)?;
                self.out.emit(Op::EventSubscribe(*is_once, *is_async));
            }
            Stmt::EventUnsubscribe { source, handler, .. } => {
                self.compile_expr(source)?;
                self.compile_expr(handler)?;
                self.out.emit(Op::EventUnsubscribe);
            }
            // それ以外（定義・import 等）は非対応。
            _ => {
                bail("stmt", Some(stmt));
                return None;
            }
        }
        // この文が束縛した名前は、ここから今のブロックの終わりまで見える（R-1・`names.rs` の doc）。
        // ⚠ 初期化子をコンパイルした**後**に入れる（`let y = y + 1` の右辺の `y` は見えない）。
        self.names.make_declared_visible(stmt);
        Some(())
    }

    /// `x = e`。見えていない名前への代入（R-1）は、ツリーウォークと同じく右辺を評価してから落とす。
    fn compile_name_assign(&mut self, name: &str, value: &Expr) -> Option<()> {
        if self.names.is_unbound_local(name) {
            self.compile_expr(value)?;
            self.out.emit_unbound_local(name);
            return Some(());
        }
        self.compile_assign(name, value)
    }

    /// `x <op>= e`。見えていない名前への複合代入（R-1）は、現在値を読む時点で落ちる。
    fn compile_name_compound_assign(&mut self, name: &str, op: &BinOp, value: &Expr, node_id: u32) -> Option<()> {
        if self.names.is_unbound_local(name) {
            self.out.emit_unbound_local(name);
            return Some(());
        }
        self.compile_compound_assign(name, op, value, node_id)
    }

    /// 最内ループの break_jumps に登録し、末尾へジャンプ（バックパッチ）。
    /// ⚠ ブロック式の途中から跳ぶときは、その式が積んだオペランドを先に捨てる（#34）。
    fn compile_break(&mut self) -> Option<()> {
        if self.flow.loops.is_empty() {
            // 囲むループが無い＝実行時に必ず失敗する。**bail せず**ツリーウォークと
            // 同じメッセージで落とす（bail すると `--vm=on` が `VmForceError` になり、
            // 正しいエラー報告が off/on で食い違う・#34）。
            self.out.emit_fail("SyntaxError: 'break' outside for/while loop");
            return Some(());
        }
        self.emit_unwind_to_loop()?;
        let j = self.out.emit(Op::Jump(0));
        self.flow.loops.last_mut()?.break_jumps.push(j);
        Some(())
    }

    fn compile_continue(&mut self) -> Option<()> {
        let Some(target) = self.flow.loops.last().map(|l| l.continue_target) else {
            self.out.emit_fail("SyntaxError: 'continue' outside for/while loop");
            return Some(());
        };
        self.emit_unwind_to_loop()?;
        self.out.emit(Op::Jump(target));
        Some(())
    }

    /// `block_return e`: 最内ブロック式の result_slot へ格納して出口へ跳ぶ。
    fn compile_block_return(&mut self, e: &Expr) -> Option<()> {
        let ctx = self.flow.block_ctxs.last()?;
        let (result_slot, ann, block_try_len) = (ctx.result_slot, ctx.return_type, ctx.try_len);
        // #40: `finally` の複製の中から跳ぶときは、複製が載っている分を捨てる。
        //   深さは、間のループの入口の分も足して比べる（known_bugs.md #64。以前は足さず、間にループがあると捨て残した）
        let block_pops = match (self.flow.in_finally, self.flow.depth_from_loop(ctx.loops), ctx.entry_depth) {
            (0, ..) => 0,
            (_, Some(now), Some(base)) => now.saturating_sub(base),
            _ => {
                bail("block-return-unknown-depth", None);
                return None;
            }
        };
        self.compile_expr(e)?;
        // #35: `->T` があれば実行時検査（ツリーウォークの `check_block_return_type`）。
        // #43: 判定種別をアノテーション文字列から先に決める。`Any` は常に真なので
        // **op 自体を出さない**（検査を省くのではなく、検査が自明に成立する場合だけ）。
        if let Some(idx) = ann {
            let tag = TypeTag::of(&self.out.chunk.names[idx as usize]);
            if tag != TypeTag::Any {
                self.out.emit(Op::CheckBlockReturn(idx, tag));
            }
        }
        self.out.emit(Op::StoreLocal(result_slot));
        // #37: ブロック式入口までの try を巻き戻す（finally を走らせる）。
        // ⚠ 値は既に `result_slot` へ退避済みなので finally が何を積んでも安全。
        self.emit_unwind_tries(block_try_len, 0)?;
        self.emit_pops(block_pops);
        let j = self.out.emit(Op::Jump(0));
        self.flow.block_ctxs.last_mut()?.end_jumps.push(j);
        Some(())
    }

    /// loop_yield は最内の「yield 先を持つ」ブロック式（block:/for/while 式）の蓄積リストへ追加。
    /// if/match 式は透過（yield_slot=None）なので飛ばして外側へ届く。
    fn compile_loop_yield(&mut self, e: &Expr) -> Option<()> {
        let Some(yield_slot) = self.flow.block_ctxs.iter().rev().find_map(|c| c.yield_slot) else {
            // for/while 式の外の `loop_yield`（#35）。**bail せず**ツリーウォークと
            // 同じ文言で落とす（bail すると `--vm=on` だけ `VmForceError` になる）。
            self.out.emit_fail(
                "SyntaxError: 'loop_yield' can only be used inside a for/while expression (with ->list[T] annotation)",
            );
            return Some(());
        };
        // ⚠ 要素型は**最内ブロック式**のアノテーションから引く（`yield_slot` を持つ
        // ブロック式とは限らない）。ツリーウォークの `BLOCK_RETURN_EXPECTED_TYPE.last()` と同じ。
        let ann = self.enclosing_block_ann();
        self.compile_expr(e)?;
        if let Some(idx) = ann {
            // #43: **要素型**から種別を決める（`list[T]` の `T`）。
            // `list[T]` の形でなければ検査自体が無いので op を出さない
            // （`check_loop_yield_type` が `Ok(())` を返すのと同じ）。
            let tag = elem_type_of_list_ann(&self.out.chunk.names[idx as usize]).map(TypeTag::of);
            if let Some(tag) = tag.filter(|t| *t != TypeTag::Any) {
                self.out.emit(Op::CheckLoopYield(idx, tag));
            }
        }
        self.out.emit(Op::ListAppendLocal(yield_slot));
        Some(())
    }

    /// 最内のブロック式の `->T`（名前プールの index）。
    fn enclosing_block_ann(&self) -> Option<u32> {
        self.flow.block_ctxs.last().and_then(|c| c.return_type)
    }

    /// `block: <stmts>` 文（#27-c）。ツリーウォークの `exec_block_stmt`（#33 で削除）は
    /// **`block_return` を吸収**して `Normal` を返し、break/continue/return/raise は外へ通す。
    /// ブロック式のコンパイラをそのまま使い、値を捨てれば同じ意味論になる。
    /// ⚠ 文なので入口はオペランドスタックが平衡＝深さは `stmt_base` そのもの（#34）。
    /// 内部の `break`/`continue` は外側ループへ貫通する（以前は本体ごと bail していた）。
    fn compile_block_stmt(&mut self, body: &[Stmt]) -> Option<()> {
        // ⚠ `block:` **文**はツリーウォークで `BLOCK_RETURN_EXPECTED_TYPE` へ push しない
        // ので、中の `block_return` は**外側の式**のアノテーションで検査される（#35）。
        let ann = self.enclosing_block_ann();
        // ⚠ `block:` **文**は loop_yield に対して**透過**（#35）。
        // ⚠⚠ **中の `return` を通す**（python_builtins_plan.md のタスク 5-3）。`compile_block_expr` は
        //   `return` を断るが、それはブロック**式**（演算子のスタックが積まれた途中）の
        //   ため。文は入口でスタックが平衡（`stmt_base` のまま）なので、中の `return` は普通の文と同じく
        //   `emit_unwind_tries` → `Return` で抜けられる。以前は関数の中の `block:` に `return` があるだけで
        //   関数ごと `VmForceError` になり、Python の `with open(p) as f: return f.read()`（変換先が `block:`）
        //   も読めなかった。
        // ⚠ この文を**囲むブロック式**があれば、そちらの `block_body_bails` が中の `return` を見つけて断る
        //   （`P::Control` を降りる）ので、式の途中から抜ける形は従来どおり作らない。
        self.compile_block_expr_inner(body, ann, false)?;
        self.out.emit(Op::Pop);
        Some(())
    }
}
