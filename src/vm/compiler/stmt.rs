// vm/compiler/stmt.rs — 文のコンパイル（`compile_stmt`）。
//
// ⚠ 文の入口はオペランドスタックが平衡（#34）。この文の**最初の**式にだけ深さを伝える。
// ⚠ **必ず失敗する文は bail せず `Op::Fail` で同じ文言を出す**（#34）。bail すると
// `VmForceError` になり、本来のエラー文言が消える。


use crate::ast::{
    CallArg, Expr, Stmt, Resolution,
};

use crate::vm::op::{DeclKind, Op};
use super::*;


impl Compiler {
    pub(super) fn compile_stmt(&mut self, stmt: &Stmt) -> Option<()> {
        self.mark_stmt_start(stmt);
        self.reclaim_for_targets(stmt);
        // 文の入口はオペランドスタックが平衡（#34）。この文の**最初の**式にだけ深さを伝える。
        // `compile_expr` が `take()` するので 2 つ目以降の式は `None`（＝保守的に bail）になる。
        self.pending = self.stmt_base;
        match stmt {
            Stmt::Expr(e, ..) => {
                self.compile_expr(e)?;
                self.emit(Op::Pop);
            }
            Stmt::Return(Some(e), _) => {
                self.compile_expr(e)?;
                // #37: 開いている `finally` を**全部**走らせてから返す（内側から）。
                // ⚠ 戻り値が 1 つ積まれた上で finally が走る（#40）。
                self.emit_unwind_tries(0, 1)?;
                self.emit(Op::Return);
            }
            // `quote <Code>` は**関数を抜ける**（設計書 §1.3）。⇒ `return` と同じ形に落とす。
            // ⚠ 置く値が `Code` かどうかは型検査（1-5）と展開器が見る。VM は値を返すだけ。
            Stmt::Quote(e) => {
                self.compile_expr(e)?;
                self.emit_unwind_tries(0, 1)?;
                self.emit(Op::Return);
            }
            Stmt::Return(None, _) => {
                self.emit_unwind_tries(0, 0)?;
                self.emit(Op::ReturnNil);
            }
            Stmt::Assign { name, value, .. } => {
                // 見えていない名前への代入（R-1）。ツリーウォークと同じく右辺を評価してから落とす。
                if self.is_unbound_local(name) {
                    self.compile_expr(value)?;
                    self.emit_unbound_local(name);
                    return Some(());
                }
                self.compile_assign(name, value)?;
            }
            Stmt::CompoundAssign {
                name,
                op,
                value,
                node_id,
                ..
            } => {
                // 見えていない名前への複合代入（R-1）。現在値を読む時点で落ちる。
                if self.is_unbound_local(name) {
                    self.emit_unbound_local(name);
                    return Some(());
                }
                self.compile_compound_assign(name, op, value, *node_id)?;
            }
            Stmt::If { branches, else_body, span: _ } => {
                // 各分岐: cond, JumpIfFalse(next), body, Jump(end); next: ...
                let mut end_jumps: Vec<usize> = Vec::new();
                for (cond, body) in branches {
                    self.compile_expr(cond)?;
                    let jf = self.emit(Op::JumpIfFalse(0));
                    self.compile_block_body(body)?;
                    end_jumps.push(self.emit(Op::Jump(0)));
                    let next = self.here();
                    self.patch_jump(jf, next);
                }
                if let Some(body) = else_body {
                    self.compile_block_body(body)?;
                }
                let end = self.here();
                for j in end_jumps {
                    self.patch_jump(j, end);
                }
            }
            Stmt::While { cond, body, span: _ } => {
                let start = self.here();
                self.compile_expr(cond)?;
                let jf = self.emit(Op::JumpIfFalse(0));
                // ループコンテキストを積む: continue はここ（条件先頭）へ戻る。
                self.loops.push(LoopCtx {
                    continue_target: start,
                    break_jumps: Vec::new(),
                    try_len: self.try_stack.len(),
                    entry_base: self.stmt_base,
                });
                // 本体はこのループ入口の深さで走る（#34）。
                let saved_base = self.stmt_base.replace(0);
                let r = self.compile_block_body(body);
                self.stmt_base = saved_base;
                r?;
                self.emit(Op::Jump(start));
                let end = self.here();
                self.patch_jump(jf, end);
                // break はループ末尾（end）へバックパッチ。
                let ctx = self.loops.pop().unwrap();
                for j in ctx.break_jumps {
                    self.patch_jump(j, end);
                }
            }
            Stmt::Match { subject, arms, .. } => {
                self.compile_match(subject, arms)?;
            }
            Stmt::For { targets, mut_targets, iter, body, span: _ } => {
                self.compile_for(targets, *mut_targets, iter, body)?;
            }
            Stmt::Break(_) => {
                // 最内ループの break_jumps に登録し、末尾へジャンプ（バックパッチ）。
                // ⚠ ブロック式の途中から跳ぶときは、その式が積んだオペランドを先に捨てる（#34）。
                if self.loops.is_empty() {
                    // 囲むループが無い＝実行時に必ず失敗する。**bail せず**ツリーウォークと
                    // 同じメッセージで落とす（bail すると `--vm=on` が `VmForceError` になり、
                    // 正しいエラー報告が off/on で食い違う・#34）。
                    let n = self.add_name("SyntaxError: 'break' outside for/while loop");
                    self.emit(Op::Fail(n));
                    return Some(());
                }
                self.emit_unwind_to_loop()?;
                let j = self.emit(Op::Jump(0));
                self.loops.last_mut()?.break_jumps.push(j);
            }
            Stmt::Continue(_) => {
                let Some(target) = self.loops.last().map(|l| l.continue_target) else {
                    let n = self.add_name("SyntaxError: 'continue' outside for/while loop");
                    self.emit(Op::Fail(n));
                    return Some(());
                };
                self.emit_unwind_to_loop()?;
                self.emit(Op::Jump(target));
            }
            // ── ローカル宣言（exec_let / exec の const・mut と同一セマンティクス） ──
            // 最上位モード（#10-c）では slot ではなくグローバルへ宣言する（`DeclareGlobal`）。
            Stmt::Const(name, ty, e, _) => {
                self.compile_expr(e)?;
                self.emit_coerce_binding(ty, e);
                if name == "_" {
                    self.emit(Op::Pop);
                } else if let Some(ni) = self.toplevel_decl_name(name) {
                    self.emit(Op::DeclareGlobal(ni, DeclKind::Const));
                } else if let Some(&i) = self.cells.get(name) {
                    // 同じ名前の `mut` が捕まえられてセルになった（known_bugs.md #58）
                    self.fresh_cell_for_decl(i);
                    self.emit(Op::StoreCell(i));
                } else {
                    let slot = self.slot_of(name)?;
                    self.emit(Op::StoreLocal(slot)); // const は copy/freeze しない
                }
            }
            Stmt::Mut(name, ty, e, _) => {
                self.compile_expr(e)?;
                self.emit_coerce_binding(ty, e);
                if name == "_" {
                    self.emit(Op::Pop);
                } else if let Some(ni) = self.toplevel_decl_name(name) {
                    self.emit(Op::DeclareGlobal(ni, DeclKind::Mut));
                } else if let Some(&i) = self.cells.get(name) {
                    // 入れ子 `fn` に可変キャプチャされるローカル（#27-d 段階 2b）。
                    // deep_copy はセル版でも同じ（`Stmt::Mut` は常に複製する）。
                    self.fresh_cell_for_decl(i);
                    self.emit(Op::StoreCellDeepCopy(i));
                } else {
                    let slot = self.slot_of(name)?;
                    self.emit(Op::StoreLocalDeepCopy(slot)); // mut は常に deep_copy
                }
            }
            Stmt::Let(name, ty, e, _) if self.toplevel_decl_name(name).is_some() && name != "_" => {
                // 最上位の `let`（#10-c）。ソースが識別子のときの可変性は**コンパイル時に
                // 分からない**（`toplevel_globals` は名前の集合だけ）ので、予測せず
                // `LetFromIdent` でソース名を渡し、`exec_let` と同じ判断を実行時に行う（#27-c）。
                let kind = match super::decls::let_bind(e, |_| None) {
                    LetBind::Share => DeclKind::LetPlain,
                    LetBind::FromName(src) => DeclKind::LetFromIdent(self.add_name(src)),
                    LetBind::CopyFreezeExpr => DeclKind::LetFreezeInstance,
                    // 可変性を渡していない（`|_| None`）ので名前は全部 `FromName` になる。
                    LetBind::CopyFreezeName => unreachable!("top-level let: source mutability is not known here"),
                };
                let ni = self.toplevel_decl_name(name)?;
                self.compile_expr(e)?;
                self.emit_coerce_binding(ty, e);
                self.emit(Op::DeclareGlobal(ni, kind));
            }
            Stmt::Let(name, ty, e, _) => {
                self.compile_let(name, ty, e)?;
            }
            // `static mut x = e`（#27-d）。記憶域は `Interpreter::static_cells`（宣言位置がキー）。
            //
            // `exec_static_var` は **セルが既にあれば初期化子を評価しない**ので、
            // 「あればジャンプで飛び越す」形に落とす:
            //   StaticInit(span, after) ─ セルがあれば after へ
            //   <初期化子>
            //   StaticStore(span)       ─ セルを作って値を入れる
            //   after:
            // ⚠ ツリーウォークは毎回 `declare_var(name, Var::new_cell(cell))` するが、VM は
            // 名前の束縛を持たず読み書きを直接セルへ落とすので、宣言そのものは何も出さない。
            Stmt::Static(name, expr, span) => {
                // 採番済みの宣言位置と一致することを前提にする（prepass が入れたもの）。
                let Some(decl_span) = self.statics.get(name).cloned() else {
                    // 入れ子ブロックの中の `static`（prepass が見ていない）は非対応。
                    bail("static-nested", None);
                    return None;
                };
                debug_assert_eq!(
                    (decl_span.line, decl_span.col),
                    (span.line, span.col),
                    "static の宣言位置が prepass と compile でずれている"
                );
                let si = self.add_span(&decl_span);
                let guard = self.emit(Op::StaticInit(si, 0)); // 飛び先は後でパッチ
                self.compile_expr(expr)?;
                self.emit(Op::StaticStore(si));
                let after = self.here();
                self.chunk.code[guard] = Op::StaticInit(si, after);
            }
            Stmt::AttrAssign { target, value, span: _ } => {
                self.compile_attr_assign(target, value)?;
            }
            // 複合代入（属性・添字）。⚠ #62 で**アームを 1 つに統合**した
            // （以前は添字用のパターンガード付きアームが別にあり、同じ文種別を 2 箇所で受けていた）。
            Stmt::AttrCompoundAssign { target, op, value, span: _ } => {
                self.compile_attr_compound_assign(target, op, value)?;
            }
            Stmt::Raise { exc, span } => match exc {
                Some(e) => {
                    self.compile_expr(e)?;
                    let si = self.add_span(span);
                    self.emit(Op::Raise(si));
                }
                None => {
                    self.emit(Op::Reraise); // bare raise（再送出）
                }
            },
            Stmt::Try { body, handlers, finally_body, span: _ } => {
                self.compile_try(body, handlers, finally_body)?;
            }
            // ブロック式内: block_return は最内ブロック式の result_slot へ格納して出口へ跳ぶ。
            Stmt::BlockReturn(e, _) => {
                let ctx = self.block_ctxs.last()?;
                let result_slot = ctx.result_slot;
                let ann = ctx.return_type;
                let block_try_len = ctx.try_len;
                // #40: `finally` の複製の中から跳ぶときは、複製が載っている分を捨てる。
                //   深さは、間のループの入口の分も足して比べる（known_bugs.md #64。以前は足さず、間にループがあると捨て残した）
                let (entry_depth, block_loops) = (ctx.entry_depth, ctx.loops);
                let block_pops = match (self.in_finally, self.depth_from_loop(block_loops), entry_depth) {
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
                    let tag = crate::vm::op::TypeTag::of(&self.chunk.names[idx as usize]);
                    if tag != crate::vm::op::TypeTag::Any {
                        self.emit(Op::CheckBlockReturn(idx, tag));
                    }
                }
                self.emit(Op::StoreLocal(result_slot));
                // #37: ブロック式入口までの try を巻き戻す（finally を走らせる）。
                // ⚠ 値は既に `result_slot` へ退避済みなので finally が何を積んでも安全。
                self.emit_unwind_tries(block_try_len, 0)?;
                for _ in 0..block_pops {
                    self.emit(Op::Pop);
                }
                let j = self.emit(Op::Jump(0));
                self.block_ctxs.last_mut().unwrap().end_jumps.push(j);
            }
            // loop_yield は最内の「yield 先を持つ」ブロック式（block:/for/while 式）の蓄積リストへ追加。
            // if/match 式は透過（yield_slot=None）なので飛ばして外側へ届く。
            Stmt::LoopYield(e, _) => {
                let Some(yield_slot) = self.block_ctxs.iter().rev().find_map(|c| c.yield_slot)
                else {
                    // for/while 式の外の `loop_yield`（#35）。**bail せず**ツリーウォークと
                    // 同じ文言で落とす（bail すると `--vm=on` だけ `VmForceError` になる）。
                    let n = self.add_name(
                        "SyntaxError: 'loop_yield' can only be used inside a for/while expression (with ->list[T] annotation)",
                    );
                    self.emit(Op::Fail(n));
                    return Some(());
                };
                // ⚠ 要素型は**最内ブロック式**のアノテーションから引く（`yield_slot` を持つ
                // ブロック式とは限らない）。ツリーウォークの `BLOCK_RETURN_EXPECTED_TYPE.last()` と同じ。
                let ann = self.block_ctxs.last().and_then(|c| c.return_type);
                self.compile_expr(e)?;
                if let Some(idx) = ann {
                    // #43: **要素型**から種別を決める（`list[T]` の `T`）。
                    // `list[T]` の形でなければ検査自体が無いので op を出さない
                    // （`check_loop_yield_type` が `Ok(())` を返すのと同じ）。
                    let ann_str = self.chunk.names[idx as usize].clone();
                    match crate::vm::op::elem_type_of_list_ann(&ann_str) {
                        Some(elem) => {
                            let tag = crate::vm::op::TypeTag::of(elem);
                            if tag != crate::vm::op::TypeTag::Any {
                                self.emit(Op::CheckLoopYield(idx, tag));
                            }
                        }
                        None => {}
                    }
                }
                self.emit(Op::ListAppendLocal(yield_slot));
            }
            // ジェネレータ本体の `yield expr`（タスク #8）。値を評価して yield 収集バッファへ産出する。
            // eager 収集なので制御は継続（ツリーウォークの `Stmt::Yield` と同一）。
            Stmt::Yield(e, _) => {
                self.compile_expr(e)?;
                self.emit(Op::Yield);
            }
            // `target <- async->T: body`（タスク #9）。AsyncManager にタスクを投入する。
            Stmt::AsyncAssign { target, stmts, .. } => {
                self.compile_async_assign(target, stmts)?;
            }
            // 入れ子 `gen`（B13 段階 E）。捕捉の扱いは入れ子 `fn` と同一なので同じ経路へ。
            // ⚠ `GenDef` にデコレータは無い。戻り値型の位置には `yield_type` が入る。
            Stmt::GenDef {
                name,
                template_params,
                params,
                yield_type,
                body,
                ..
            } => {
                let group = self.fn_groups.get(&(stmt as *const Stmt)).cloned();
                self.compile_nested_fn_def(
                    name,
                    template_params,
                    params,
                    body,
                    &[],
                    yield_type,
                    true,
                    group,
                )?;
            }
            Stmt::FnDef {
                name,
                template_params,
                params,
                body,
                decorators,
                return_type,
                ..
            } => {
                let group = self.fn_groups.get(&(stmt as *const Stmt)).cloned();
                self.compile_nested_fn_def(
                    name,
                    template_params,
                    params,
                    body,
                    decorators,
                    return_type,
                    false,
                    group,
                )?;
            }
            // 関数本体の `enum` 定義（#68）。組み立ては `build_enum_classes`（ツリーウォークと
            // 同一）で、ここは**記憶域だけ**を決める。
            //
            // ⚠ `slot_of` が `None` を返したら bail する＝ **slot を持たない文脈
            // （最上位・モジュール本体）ではこのアームに載らない**。そこは
            // `is_toplevel_compile_target` が除外していて `exec_enum_def` が走る。
            // この 1 行が「載る文脈」を自分で閉じているので、入口ごとの場合分けが要らない。
            Stmt::EnumDef { src: _, name, variants, .. } => {
                let slot = self.slot_of(name)?;
                let idx = u32::try_from(self.chunk.enum_defs.len()).ok()?;
                self.chunk.enum_defs.push(crate::vm::chunk::ChunkEnumDef {
                    name: name.clone(),
                    variants: std::rc::Rc::from(&variants[..]),
                    slot,
                });
                self.emit(Op::EnumDef(idx));
            }
            // `block: <stmts>` 文（#27-c）。ツリーウォークの `exec_block_stmt`（#33 で削除）は
            // **`block_return` を吸収**して `Normal` を返し、break/continue/return/raise は外へ通す。
            // ブロック式のコンパイラをそのまま使い、値を捨てれば同じ意味論になる。
            // ⚠ 文なので入口はオペランドスタックが平衡＝深さは `stmt_base` そのもの（#34）。
            // 内部の `break`/`continue` は外側ループへ貫通する（以前は本体ごと bail していた）。
            Stmt::Block(body) => {
                // ⚠ `block:` **文**はツリーウォークで `BLOCK_RETURN_EXPECTED_TYPE` へ push しない
                // ので、中の `block_return` は**外側の式**のアノテーションで検査される（#35）。
                let ann = self.block_ctxs.last().and_then(|c| c.return_type);
                // ⚠ `block:` **文**は loop_yield に対して**透過**（#35）。
                // ⚠⚠ **中の `return` を通す**（python_builtins_plan.md のタスク 5-3）。`compile_block_expr` は
                //   `block_body_bails` で `return` を断るが、それはブロック**式**（演算子のスタックが積まれた途中）の
                //   ため。文は入口でスタックが平衡（`stmt_base` のまま）なので、中の `return` は普通の文と同じく
                //   `emit_unwind_tries` → `Return` で抜けられる。以前は関数の中の `block:` に `return` があるだけで
                //   関数ごと `VmForceError` になり、Python の `with open(p) as f: return f.read()`（変換先が `block:`）
                //   も読めなかった。
                // ⚠ この文を**囲むブロック式**があれば、そちらの `block_body_bails` が中の `return` を見つけて断る
                //   （`P::Control` を降りる）ので、式の途中から抜ける形は従来どおり作らない。
                self.compile_block_expr_inner(body, ann, false)?;
                self.emit(Op::Pop);
            }
            // `pass` は何も出さない（#27）。ツリーウォークも `ExecResult::Normal` を返すだけ。
            // 文境界の予約（`mark_stmt_start`）は入口で済んでいるので、
            // 命令を 1 つも出さなくてもデバッガの停止位置はずれない。
            Stmt::Pass => {}
            // `break_point`（#27）: デバッガ REPL へ入る。ツリーウォークと同じ `exec_breakpoint`。
            Stmt::BreakPoint { span } => {
                let si = self.add_span(span);
                self.emit(Op::BreakPoint(si));
            }
            Stmt::LetTuple { targets, value, .. } => {
                self.compile_let_tuple(stmt, targets, value)?;
            }
            // `freeze x`（#27-c）。`let x = x` と同じ結果にする（python_builtins_plan.md のタスク 1-9）。
            // 名前の引き方は `store_target` と同じ順（セル → `static` → slot → それ以外）。
            Stmt::Freeze(name, span) => {
                if self.is_unbound_local(name) {
                    // 見えていない名前の `freeze`（R-1）。`FreezeVar` のミス経路（最上位）と同じ文言。
                    let n = self.add_name(&format!("{span}: NameError: '{name}' is not defined"));
                    self.emit(Op::Fail(n));
                } else if self.cells.contains_key(name) {
                    // クロージャが捕まえた変数（`exec_freeze` と同じ文言）。
                    let n = self.add_name(&format!(
                        "{span}: TypeError: cannot freeze '{name}' because it is captured by a closure"
                    ));
                    self.emit(Op::Fail(n));
                } else if self.statics.contains_key(name) {
                    let n = self.add_name(&format!("{span}: TypeError: cannot freeze static variable '{name}'"));
                    self.emit(Op::Fail(n));
                } else if let Some(&slot) = self.slots.get(name) {
                    // ⚠⚠ 関数の中の変数（slot）。以前は `FreezeVar` が名前でスコープを探し、slot に居る
                    //   変数を見つけられず `NameError: 'c' is not defined` だった（関数の中の `freeze` が
                    //   すべて動かなかった・例題が最上位でしか書いていなかった）。
                    //   `let x = <mut 変数>` と同じ命令（深いコピーを不変にして書き戻す）。
                    self.emit(Op::LoadLocal(slot));
                    self.emit(Op::StoreLocalCopyFreeze(slot));
                } else {
                    let ni = self.add_name(name);
                    let si = self.add_span(span);
                    self.emit(Op::FreezeVar(ni, si));
                }
            }
            // `src on/once handler` / `src off handler`（#27-c）。
            // 評価順（source → handler）はツリーウォークと同じ。
            Stmt::EventSubscribe { source, handler, is_once, is_async, .. } => {
                self.compile_expr(source)?;
                self.compile_expr(handler)?;
                self.emit(Op::EventSubscribe(*is_once, *is_async));
            }
            Stmt::EventUnsubscribe { source, handler, .. } => {
                self.compile_expr(source)?;
                self.compile_expr(handler)?;
                self.emit(Op::EventUnsubscribe);
            }
            // それ以外（定義・import 等）は非対応。
            _ => {
                bail("stmt", Some(stmt));
                return None;
            }
        }
        // この文が束縛した名前は、ここから今のブロックの終わりまで見える（R-1・`visibility` の doc）。
        // ⚠ 初期化子をコンパイルした**後**に入れる（`let y = y + 1` の右辺の `y` は見えない）。
        self.make_declared_visible(stmt);
        Some(())
    }

    /// `for t in iter: body`（#27。#62 で `compile_stmt` から切り出し）。
    ///
    /// ⚠⚠ **外側の同名束縛を覆うループ変数には専用 slot を割り当てる**。Arrow の `for` 変数は
    /// ブロックスコープで、ツリーウォークは反復ごとにスコープを push して宣言する
    /// （ループを抜けると外側の値が戻る）。名前ごとに 1 slot の flat モデルでこれを表現するため、
    /// **本体の間だけ** `slots` の対応を temp slot へ差し替え、ループ後に元へ戻す。
    ///
    /// ⚠ temp は LIFO。`alloc_temp` と `free_temp` の順序を崩さないこと。
    fn compile_for(&mut self, targets: &[String], mut_targets: bool, iter: &Expr, body: &[Stmt]) -> Option<()> {
        if targets.is_empty() {
            bail("for-no-target", None);
            return None;
        }
        // 受け皿の temp が要るのは 2 通り（#27-c）:
        //  - 複数ターゲット `for k, v in ...` … 要素をいったん受けてから分解する
        //  - 捨てターゲット `for _ in ...`   … `_` は `add_decl` が slot を振らない
        //    （`let _ = e` は値を捨てるため）が、`ForIter` には**書き込み先が要る**
        // ⚠ **外側の同名束縛を覆うループ変数には専用 slot を割り当てる**（#27）。
        //
        // Arrow の `for` 変数はブロックスコープで、ツリーウォークは反復ごとに
        // スコープを push して宣言する（ループを抜けると外側の値が戻る）。
        // 名前ごとに 1 slot の flat モデルでこれを表現するため、**本体の間だけ**
        // `slots` の対応を temp slot へ差し替え、ループ後に元へ戻す。
        // これにより本体内の読みは temp を、ループ後の読みは元の slot を指す。
        //
        // 差し替えは `slot_of`（`target_slot` / `target_slots` の算出）より**前**に
        // 行う必要がある。temp は LIFO なので、解放は iter/sink より後（＝最後）。
        // ⚠⚠ **差し替えは全ターゲットに行う**（規則 2・B4）。
        //    以前は「外側の同名を覆う場合」だけだったので、覆わないループ変数は
        //    関数フレームの slot をそのまま取り、**ループを抜けても読めてしまった**:
        //      fn f() -> int:
        //          for i in range(3): ...
        //          return i        # 2 が返っていた
        //    最上位では名前引きが失敗して NameError になるので、**同じコードが
        //    関数内か最上位かで振る舞いを変えていた**（B4 のケース b vs c/h）。
        // ⚠ 外側に同名が無ければループ後に `slots` から**外す**。以降の読みは
        //   未定義名と同じ経路を通り、bail ではなく実行時 `NameError` になる（実測）。
        // ⚠ 規則 1（段階 2）で外側を覆う形は静的エラーになったので、`old` が
        //   `Some` になるのは事実上パラメータ等の残存ケースだけだが、復元経路は残す。
        let mut shadow_saved: Vec<String> = Vec::new();
        for t in targets {
            if t != "_" {
                let fresh = self.alloc_temp()?;
                self.take_for_target(t, fresh, mut_targets);
                shadow_saved.push(t.clone());
            }
        }
        let unpack = targets.len() > 1;
        let sink_temp = if unpack || targets[0] == "_" {
            Some(self.alloc_temp()?)
        } else {
            None
        };
        let target_slot = match sink_temp {
            Some(t) => t,
            None => self.slot_of(&targets[0])?,
        };
        // 分解先 slot は**本体をコンパイルする前に**引いておく（`?` の早期 return で
        // temp の解放が漏れないようにするため）。`_` は捨てるので `None`。
        let mut target_slots: Vec<Option<u16>> = Vec::new();
        if unpack {
            for t in targets {
                if t == "_" {
                    target_slots.push(None);
                } else {
                    target_slots.push(Some(self.slot_of(t)?));
                }
            }
        }
        // 入れ子の関数が捕まえる `for mut` の変数のセル（#77）。受けた slot を引いた後に取る
        let cell_slots: Vec<u16> = if unpack {
            target_slots.iter().map(|s| s.unwrap_or(u16::MAX)).collect()
        } else {
            vec![target_slot]
        };
        let for_cells = self.take_for_cells(targets, &cell_slots, mut_targets, body)?;
        // イテレータ（組み込みの `range(..)` なら数のスロット）を取得して temp slot に格納（`emit_for_head`）。
        let head = self.emit_for_head(iter, targets.len())?;
        // loop_start: ForIter（ForRange）で next。EndOfIteration なら exit へ、要素なら target へ束縛。
        let loop_start = self.here();
        let fi = self.emit(head.step(target_slot, 0)); // exit は後でパッチ
        // タプル分解: 要素を push して**逆順**に StoreLocal で受ける（pop は末尾から）。
        // ループ変数の束縛の規則（D-11・2-10）は `emit_for_target_binds`（`for` 式と共有）
        self.emit_for_target_binds(fi, targets, mut_targets, unpack, target_slot, &target_slots);
        // 入れ子の関数が捕まえる `for mut` の変数は反復ごとに新しいセルへ（#77）
        self.emit_for_cell_binds(&for_cells);
        self.loops.push(LoopCtx {
            continue_target: loop_start, // continue は次の ForIter へ戻る
            break_jumps: Vec::new(),
            try_len: self.try_stack.len(),
            entry_base: self.stmt_base,
        });
        // 本体はこのループ入口の深さで走る（#34）。
        let saved_base = self.stmt_base.replace(0);
        let r = self.compile_loop_body(targets, body);
        self.stmt_base = saved_base;
        r?;
        self.emit(Op::Jump(loop_start));
        let exit = self.here();
        // ForIter の exit_ip をバックパッチ（patch_jump は Jump 系専用なので手動）。
        self.chunk.code[fi] = head.step(target_slot, exit);
        let ctx = self.loops.pop().unwrap();
        for j in ctx.break_jumps {
            self.patch_jump(j, exit);
        }
        self.free_for_head(&head); // iter_temp（`range` は数のスロット 3 つ）
        if sink_temp.is_some() {
            self.free_temp(); // タプル分解／`_` 用の受け皿（#27-c）
        }
        // ループ変数の名前を後始末する（#27 → 規則 2・B4）。
        // ⚠ temp は LIFO なので、この解放は iter/sink より**後**（割当てと逆順）。
        // ⚠⚠ **無条件に解放する**。`slots` には for ターゲットのフレーム slot が
        //    **事前に入っている**（`collect_nested_decls` が先に全宣言を入れる）ので、
        //    「`insert` が `Some` を返した＝外側に同名の束縛がある」とは**言えない**
        //    （実測：常に `Some` になり、戻す判断をすると一度も解放されなかった）。
        // ⚠ 規則 1（段階 2）で**真に外側を覆う形は静的エラー**になったので、
        //   戻すべき外側の束縛はそもそも存在しない。
        // ⚠ `slots` から外すだけだと読みが `LoadGlobal` へ落ちて**黙って `None`** になるので、
        //   `released_for_targets` にも登録して明示的に失敗させる。
        // ⚠ temp は LIFO なので、この解放は iter/sink より**後**（割当てと逆順）。
        for name in shadow_saved.into_iter().rev() {
            self.release_for_target(&name);
        }
        Some(())
    }

    /// `for` の反復子のスロットを取り、`iter` を評価して入れる（`compile_for` と `for` 式が共有する）。⚠ スロットは
    /// [`Self::free_for_head`] で返す（temp は LIFO）。
    ///
    /// 組み込みの `range(..)`（位置引数 1〜3 個）なら、リストを作らずに数のスロットを 3 つ取り（`ForRangePrep`・1 歩は `ForRange`・
    /// speed_plan.md 3-8）、ほかは反復子のスロットを 1 つ取る（`GetIter`・1 歩は `ForIter`）。
    /// ⚠ 組み込みかの判定は `Expr::Call` が `CallBuiltin` を出す判定と同じ（局所の束縛を見る）。大域の利用者の束縛は
    ///   `ForRangePrep` が実行時に見て、`CallBuiltin` と同じく利用者の `range` を呼ぶ。
    ///
    /// `n_targets` はループ変数の数。2 つで `range` でなければ、1 歩は 2 つの値を積む `ForIterPair`（3-7）。
    pub(super) fn emit_for_head(&mut self, iter: &Expr, n_targets: usize) -> Option<ForHead> {
        if let Some(args) = self.builtin_range_args(iter) {
            let slot = self.alloc_temp()?;
            self.alloc_temp()?; // slot + 1: stop
            self.alloc_temp()?; // slot + 2: step
            for a in &args {
                self.compile_expr(a)?;
            }
            self.emit(Op::ForRangePrep(slot, args.len() as u16));
            return Some(ForHead { slot, step: ForStep::Range });
        }
        let slot = self.alloc_temp()?;
        if n_targets != 2 || self.emit_items_iter(iter)?.is_none() {
            self.compile_expr(iter)?;
            self.emit_get_iter(iter);
        }
        self.emit(Op::StoreLocal(slot));
        let step = if n_targets == 2 { ForStep::Pair } else { ForStep::One };
        Some(ForHead { slot, step })
    }

    /// `iter` が引数の無い `<式>.items()` なら、レシーバが辞書のときに組のリストを作らない反復子の入口（`DictItems`・speed_plan.md
    /// 3-7）を出す。違う形なら何も出さずに `Some(None)`。レシーバが辞書でなければ、`Expr::Call` と同じメソッド呼び出しと `GetIter`。
    fn emit_items_iter(&mut self, iter: &Expr) -> Option<Option<()>> {
        let Expr::Call { func, args, span, node_id, .. } = iter else { return Some(None) };
        let Expr::Attr { object, attr, .. } = func.as_ref() else { return Some(None) };
        if attr != "items" || !args.is_empty() || self.annotations.py_iter(*node_id).is_some() {
            return Some(None);
        }
        self.record_ffi_call_info(*node_id, object, attr, span);
        let recv_bit = if self.arg_is_mutable(object) { 0 } else { crate::vm::op::MASK_RECV_LET };
        self.pending = None;
        self.compile_expr(object)?;
        let dict_items = self.emit(Op::DictItems(0));
        let mask = recv_bit | self.disjoint_info_bit(0, *node_id) | self.trivial_bind_bit(0, *node_id);
        let name = self.add_name(attr);
        self.emit(Op::CallMethod(name, 0, mask, *node_id, crate::interpreter::FastMethod::from_name(attr)));
        self.emit(Op::GetIter);
        self.chunk.code[dict_items] = Op::DictItems(self.here());
        Some(Some(()))
    }

    /// [`Self::emit_for_head`] が取ったスロットを返す。
    pub(super) fn free_for_head(&mut self, head: &ForHead) {
        for _ in 0..if head.step == ForStep::Range { 3 } else { 1 } {
            self.free_temp();
        }
    }

    /// `iter` が組み込みの `range(..)` の呼び出し（位置引数 1〜3 個）なら、その引数。
    fn builtin_range_args<'e>(&self, iter: &'e Expr) -> Option<Vec<&'e Expr>> {
        let Expr::Call { func, args, .. } = iter else { return None };
        let Expr::Ident { name, res: Resolution::Unresolved, .. } = func.as_ref() else { return None };
        // `Expr::Call` の `CallBuiltin` と同じ判定（見えていない名前は従来の経路が `NameError` にする）
        if name != "range" || !is_vm_builtin(name) || self.slots.contains_key(name) || self.is_unbound_local(name) {
            return None;
        }
        // CPython のオブジェクトの照合を載せた式は従来の経路（`GetIterChecked`）
        if iter.node_id().is_some_and(|n| self.annotations.py_iter(n).is_some()) {
            return None;
        }
        if args.is_empty() || args.len() > 3 {
            return None;
        }
        args.iter()
            .map(|a| match a {
                CallArg::Positional(e) => Some(e),
                _ => None,
            })
            .collect()
    }

    /// `for` の反復子を作る命令。CPython のオブジェクトから取り出す要素に型検査が型を載せていれば照合つき（`GetIterChecked`・
    /// pandas_import_plan.md の 2-12）、ほかは今までどおり `GetIter`（バイトコードを変えない）。`for` 文と `for` 式が共有する。
    pub(super) fn emit_get_iter(&mut self, iter: &Expr) {
        match iter.node_id().filter(|n| self.annotations.py_iter(*n).is_some()) {
            Some(n) => self.emit(Op::GetIterChecked(n)),
            None => self.emit(Op::GetIter),
        };
    }

    /// `ForIter` の直後の、ループ変数の束縛（`compile_for` と `for` 式の `compile_for_expr_inner` が共有・D-11・2-10）。
    ///
    /// - `for mut x in ..`: 要素を `mut` の宣言と同じく写して束縛する（`StoreLocalDeepCopy`・Arrow の値は `let` の
    ///   リストの要素を書き換えない。Python のオブジェクトは写しても同じオブジェクトを指す）
    /// - `mut` と書かない 1 つの変数: `ForIter` がそのまま束縛し、要素が Python のオブジェクトのときだけエラーにする（位置を
    ///   `implicit_for_targets` に控える・普通のループに命令を足さない）
    /// - `mut` と書かない分解（`for k, v in ..`）: 各変数を `StoreLocalImplicit` で受ける（Python のオブジェクトならエラー）
    pub(super) fn emit_for_target_binds(
        &mut self,
        for_iter_ip: usize,
        targets: &[String],
        mut_targets: bool,
        unpack: bool,
        target_slot: u16,
        target_slots: &[Option<u16>],
    ) {
        if !unpack {
            if targets[0] == "_" {
                return;
            }
            if mut_targets {
                self.emit(Op::LoadLocal(target_slot));
                self.emit(Op::StoreLocalDeepCopy(target_slot));
            } else {
                let n = self.add_name(&format!("for:{}", targets[0]));
                self.chunk.implicit_for_targets.push((for_iter_ip as u32, n));
            }
            return;
        }
        // `ForIterPair` は 2 つの値を積んである（3-7）
        if !matches!(self.chunk.code[for_iter_ip], Op::ForIterPair(..)) {
            self.emit(Op::UnpackTuple(target_slot, targets.len() as u16));
        }
        for (t, ts) in targets.iter().zip(target_slots.iter()).rev() {
            match ts {
                Some(slot) if mut_targets => self.emit(Op::StoreLocalDeepCopy(*slot)),
                Some(slot) => {
                    let n = self.add_name(&format!("for:{t}"));
                    self.emit(Op::StoreLocalImplicit(*slot, n))
                }
                None => self.emit(Op::Pop), // `for k, _ in ...` の捨て要素
            };
        }
    }

    /// `let x = e`（関数本体・入れ子ブロック側。#62 で `compile_stmt` から切り出し）。
    ///
    /// ⚠ **最上位の `let` は別アーム**（`toplevel_decl_name` が引ける場合・#10-c）。
    /// そちらは `DeclareGlobal` に落ちるので、この関数には来ない。
    fn compile_let(&mut self, name: &str, type_ann: &Option<String>, e: &Expr) -> Option<()> {
        if name == "_" {
            self.compile_expr(e)?;
            self.emit(Op::Pop);
        } else {
            // 同じ名前の `mut`（兄弟のブロックなど）が入れ子の `fn` に捕まえられると、名前はセルになる（known_bugs.md #58）。
            // 束縛の規則（複製・フリーズ）は slot への格納で行い、できた値をセルへ移す。
            let cell = self.cells.get(name).copied();
            let slot = match cell {
                Some(_) => self.alloc_temp()?,
                None => self.slot_of(name)?,
            };
            // ソースの種類で store op を選ぶ（exec_let のセマンティクスに一致）。
            //
            // ⚠ **`exec_let` は `Resolution` を見ない**。`Expr::Ident` なら何であれ
            // `get_var(src)` の可変性で分岐する。よってここも**識別子は全て識別子として
            // 扱う**こと（`Resolution::Global` を非識別子式の枝へ落とすと、可変グローバルを
            // ソースにした `let` でコピー＆フリーズが漏れる）。
            // ident ソースのうち**可変性がコンパイル時に分かる**もの（＝slot にある）。
            // 可変なら copy+freeze、不変ならそのまま。slot に無い ident（グローバル・未定義）は
            // **実行時に**ソースの可変性を見る（`FromName`）。判断そのものは `let_bind`（ネイティブと共有）。
            let store = match super::decls::let_bind(e, |e| self.source_mutability(e)) {
                LetBind::Share => Op::StoreLocal(slot),
                LetBind::CopyFreezeName => Op::StoreLocalCopyFreeze(slot),
                LetBind::CopyFreezeExpr => Op::StoreLocalFreezeInstance(slot),
                LetBind::FromName(nm) => {
                    let ni = self.add_name(nm);
                    Op::StoreLocalFromIdent(slot, ni)
                }
            };
            self.compile_expr(e)?;
            self.emit_coerce_binding(type_ann, e);
            self.emit(store);
            if let Some(i) = cell {
                self.fresh_cell_for_decl(i);
                self.emit(Op::LoadLocal(slot));
                self.emit(Op::StoreCell(i));
                self.free_temp();
            }
        }
        Some(())
    }

    /// 入れ子 `fn` 定義（#27。#62 で `compile_stmt` から切り出し）。
    ///
    /// ⚠ **本体はここではコンパイルしない**。`Op::MakeFn` が参照する `ChunkFnDef` に積むだけで、
    /// 実際のコンパイルは初回呼び出し時に**定義サイト単位**で行う（#30）。
    fn compile_nested_fn_def(
        &mut self,
        name: &str,
        template_params: &[crate::ast::TemplateParam],
        params: &[crate::ast::Param],
        body: &[Stmt],
        decorators: &[Expr],
        return_type: &Option<String>,
        is_generator: bool,
        // 続けて定義した入れ子の関数の組（メンバーの名前・自分の位置）。組でなければ `None`（3-3）。
        group: Option<(std::rc::Rc<[String]>, usize)>,
    ) -> Option<()> {
        if !template_params.is_empty() {
            bail("nested-fn-template", None);
            return None;
        }
        if !decorators.is_empty() {
            bail("nested-fn-decorator", None);
            return None;
        }
        let Some((captures, cell_captures, static_captures)) =
            self.nested_fn_captures(params, body)
        else {
            // 事前解析（`nested_fn_free_names`）が拾えなかった可変キャプチャ。
            bail("nested-fn-mutable-capture", None);
            return None;
        };
        // 定義の時点でまだ見えていない外側の名前を捕まえる形（R-1・name_scope_plan.md の D-1 = (a)）。
        // 入れ子の関数は定義した時点の値を写すので、その時点に無い名前は写せない。以前は書かれていない枠
        // （`None`）を写し、後で `print(x)` が `None`、`b()` が `'NoneType' object is not callable` になっていた。
        // ⚠ **自分の名前と組の相手は対象外**（name_scope_plan.md のフェーズ 3）。値を写さず、呼び出すときに
        //   自分（`CapturedVar::SelfFn`）・組から作った相手（`CapturedVar::Sibling`）を渡す（`run.rs` の `make_fn`）。
        let members: std::rc::Rc<[String]> = group.as_ref().map(|(m, _)| m.clone()).unwrap_or_else(|| std::rc::Rc::from([]));
        if let Some(unbound) = captures
            .iter()
            .chain(cell_captures.iter())
            .map(|(n, _)| n.as_str())
            .find(|n| *n != name && !members.iter().any(|m| m == n) && self.is_unbound_local(n))
        {
            let unbound = unbound.to_string();
            self.emit_unbound_local(&unbound);
            return Some(());
        }
        let slot = self.slot_of(name)?;
        // 同じブロックで先に書いた同名の `fn` だけを多重定義にまとめる（known_bugs.md #42）。枠は関数全体で 1 つの平らな表
        // なので、枠の値を見るだけでは、前の反復・並んだ別のブロックの同名の関数が残っている。
        let merge = match self.block_fns.last_mut() {
            Some(fns) if !is_generator => !fns.insert(name.to_string()),
            _ => false,
        };
        let idx = u32::try_from(self.chunk.fn_defs.len()).ok()?;
        // 組の最初のメンバーで添字を控え、最後のメンバーの `MakeFn` が組を繋ぐ（3-3）。
        let group_first = match &group {
            Some((_, 0)) => {
                self.group_start = Some(idx);
                None
            }
            Some((m, k)) if *k + 1 == m.len() => self.group_start.take(),
            _ => None,
        };
        let copy_captures: Vec<String> =
            captures.iter().filter(|(n, _)| self.for_targets.contains_key(n)).map(|(n, _)| n.clone()).collect();
        self.chunk.fn_defs.push(crate::vm::chunk::ChunkFnDef {
            name: name.to_string(),
            params: params.to_vec(),
            // #45: ここで 1 回だけ複製する。以降の実体は Rc を clone するだけ。
            body: std::rc::Rc::from(body),
            return_type: return_type.clone(),
            is_generator,
            slot,
            captures,
            copy_captures,
            cell_captures,
            static_captures,
            // #30: 実体ごとではなく**定義サイトごと**に本体をコンパイルする。
            // 最初の呼び出しで埋まり、以降の実体は同じ `Rc<Chunk>` を共有する。
            compiled: Default::default(),
            // 外側の名前はコンパイラが知らない（呼び出し側が `Chunk::set_nested_qualnames` で埋める）。
            qualname: None,
            group: members,
            group_first,
            merge,
        });
        self.emit(Op::MakeFn(idx));
        Some(())
    }

    /// ループ変数 `name` を、本体の間だけ `fresh` に置く。関数の枠の slot は [`Self::reclaim_for_targets`] のために覚える。
    /// `let x = <名前>` のソースの可変性（[`super::decls::let_bind`] に渡す）。コンパイル時に分からなければ `None`。
    pub(super) fn source_mutability(&self, e: &Expr) -> Option<bool> {
        match e {
            // `for` の変数は要素を共有している（書き換えられうる容器の要素）ので可変として写す（known_bugs.md #59 の ①。
            // ネイティブの `binding_mutability` も `for` の対象を可変とする）。⚠ 以前は一時の slot の可変性（表に無いので不変）を
            // 引いて共有し、`for v in xs: let b = v; v.x = 9.0` の `b.x` が 9.0 になった
            Expr::Ident { name: nm, .. } if self.for_targets.contains_key(nm) => Some(true),
            // ⚠⚠ 採番のずれをデバッグビルドで捕まえる（#86）。**この直下のアームが
            // 同じ判断を `self.slots` 経由でやっている**ので、2 つがずれたら
            // `let` のコピー＆フリーズが**ソースによって変わる**（黙って違う挙動になる）。
            // ⚠ **ガードにはしない** — `local_slot` が `None` を返すのは slot が u16 に
            // 収まらない場合だけで、そこでアームを外すと**別の枝へ落ちて挙動が変わる**。
            // ここは検査のためだけに呼ぶ。
            Expr::Ident { name: nm, res: Resolution::Local(s), .. } => {
                let _ = self.local_slot(nm, *s);
                Some(self.slot_mut.get(*s as usize).copied().unwrap_or(false))
            }
            // 捕まえられた `mut` のローカル（セル）は可変。⚠ 以前は大域の名前として実行時に引き、無いので共有していた（#58）
            Expr::Ident { name: nm, .. } if self.cells.contains_key(nm) => Some(true),
            Expr::Ident { name: nm, .. } => self
                .slots
                .get(nm)
                .map(|&s| self.slot_mut.get(s as usize).copied().unwrap_or(false)),
            _ => None,
        }
    }

    /// `for mut` のループ変数のうち、本体の入れ子の関数が捕まえるものに、このループ専用のセルを取る（open_bugs.md #77）。
    /// 返すのは（セル index, 要素を受けた slot）のレイアウトで、[`Self::emit_for_cell_binds`] が反復の始めにセルへ移す。
    ///
    /// Arrow のブロックのスコープでは、ループ変数は反復ごとに新しい変数（利用者の決定 2026-12-18・A 案）。`for mut` の変数を捕まえた
    /// 関数は、その反復の変数をセルで共有する（その反復の中の書き込みは互いに見える）が、次の反復の変数は別のセルになる（CPython の
    /// 「最後の値」と違う）。⚠ 以前は temp のスロットを捕まえられず、ループを含む関数が `VmForceError` だった。
    /// ⚠ セルは関数の枠の大域のセル（外側の `mut` と同じ名前でも）と分ける: ループの後で同じ名前を宣言し直したとき、最後の反復の
    ///   セルへ書き込まない。
    /// ⚠ 要素を受けた slot を先に引いてから呼ぶ（名前がセルに入ると `slot_of` は引けない）。
    pub(super) fn take_for_cells(
        &mut self,
        targets: &[String],
        target_slots: &[u16],
        mut_targets: bool,
        body: &[Stmt],
    ) -> Option<Vec<(u16, u16)>> {
        if !mut_targets {
            return Some(Vec::new());
        }
        let free = super::decls::nested_fn_free_names(body);
        let mut out = Vec::new();
        for (t, &slot) in targets.iter().zip(target_slots) {
            if t == "_" || !free.contains(t) {
                continue;
            }
            let idx = u16::try_from(self.chunk.n_cells).ok()?;
            self.chunk.n_cells += 1;
            self.cells.insert(t.clone(), idx);
            self.for_cell_targets.insert(t.clone());
            out.push((idx, slot));
        }
        Some(out)
    }

    /// 捕まえられた変数（セル `i`）の宣言で、書く前に新しいセルに取り替える（`FreshCell`・open_bugs.md #83）。
    ///
    /// ブロックのスコープでは、宣言を実行するたびに新しい変数ができる。VM は関数の枠に名前ごとに 1 つのセルを置くので、宣言が
    /// 中身を書き換えるだけだと、ループの本体の宣言を捕まえた関数が全部の反復で 1 つの変数を共有し、ループの後で呼ぶと全部
    /// 最後の反復の値になった（#77 のループ変数と同じ）。取り替えるのは、ループの中の宣言（2 回目からの実行）と、同じセルを前の
    /// 宣言でもう書いたとき（兄弟のブロックの同じ名前・known_bugs.md #58。前のブロックで作った関数が後の宣言の値を見ない）。
    /// どちらでもない宣言（セルの最初の宣言）は取り替えない（枠の始めの空のセルに書けばよい・命令列も変わらない）。
    /// ⚠ 右辺を評価した後に出す（右辺が同じ名前の前の変数を読むことは無い〔同じ名前を外側で宣言し直すのは静的なエラー〕が、
    ///   命令の配列を宣言の書き込みの直前にそろえる）。
    pub(super) fn fresh_cell_for_decl(&mut self, i: u16) {
        let again = !self.declared_cells.insert(i);
        if again || !self.loops.is_empty() {
            self.emit(Op::FreshCell(i));
        }
    }

    /// 反復の始め（ループ変数を束縛した直後）に、[`Self::take_for_cells`] のセルを新しいセルに取り替えて要素を移す（open_bugs.md #77）。
    pub(super) fn emit_for_cell_binds(&mut self, cells: &[(u16, u16)]) {
        for &(idx, slot) in cells {
            self.emit(Op::FreshCell(idx));
            self.emit(Op::TakeLocal(slot));
            self.emit(Op::StoreCell(idx));
        }
    }

    pub(super) fn take_for_target(&mut self, name: &str, fresh: u16, mutable: bool) {
        self.for_targets.insert(name.to_string(), mutable);
        if let Some(i) = self.cells.remove(name) {
            self.hidden_cells.insert(name.to_string(), i);
        }
        if let Some(frame) = self.slots.insert(name.to_string(), fresh) {
            self.for_frame_slots.entry(name.to_string()).or_insert(frame);
        }
    }

    /// ループを抜けた後の [`Self::take_for_target`] の後始末。
    pub(super) fn release_for_target(&mut self, name: &str) {
        self.for_targets.remove(name);
        // このループ専用のセル（`take_for_cells`）は名前から外す。下で隠したセルがあれば戻す
        if self.for_cell_targets.remove(name) {
            self.cells.remove(name);
        }
        self.slots.remove(name);
        match self.hidden_cells.remove(name) {
            Some(i) => {
                self.cells.insert(name.to_string(), i);
            }
            None => {
                self.released_for_targets.insert(name.to_string());
            }
        }
        self.free_temp();
    }

    /// `for` の後で、ループ変数と同じ名前を宣言する文（`for a in ..` の後の `let a = ..`）: 外した枠の slot を戻す（known_bugs.md
    /// #57）。ブロックスコープなので、ループの後の同じ名前は新しい変数。⚠ 以前は外したままで、宣言の置き先が無く `VmForceError`
    /// だった。
    fn reclaim_for_targets(&mut self, stmt: &Stmt) {
        if self.released_for_targets.is_empty() {
            return;
        }
        let mut again: Vec<String> = Vec::new();
        crate::decl_names::each_declared_name(stmt, &mut |name, _, _| again.push(name.to_string()));
        for name in again {
            self.reclaim_for_target(&name);
        }
    }

    /// [`Self::reclaim_for_targets`] の 1 つの名前の分: `name` がループを抜けて外した名前なら、外した枠の slot を戻す。
    /// 文の宣言する名前に入らない束縛（`except .. as x`）は、束縛の前にここを呼ぶ（open_bugs.md の #18。以前は戻らず、
    /// `for x in ..` や内包の後の `except .. as x` が束縛先を見つけられずに `VmForceError` だった）。
    pub(super) fn reclaim_for_target(&mut self, name: &str) {
        if !self.released_for_targets.contains(name) || self.slots.contains_key(name) {
            return;
        }
        if let Some(&frame) = self.for_frame_slots.get(name) {
            self.slots.insert(name.to_string(), frame);
            self.released_for_targets.remove(name);
        }
    }

    /// `let a, b = t`（#27-c。#62 で `compile_stmt` から切り出し）。
    ///
    /// 束縛先は slot（制御フロー内の宣言）とグローバル宣言（最上位の宣言文）の 2 通り。
    /// `collect_nested_decls` が入れ子のターゲットにだけ slot を割り当てるので、その有無で判別できる。
    /// ⚠ 混ぜると `for` の 2 回目で「already declared」になる（`built_in.ar` の `zx`）。
    fn compile_let_tuple(
        &mut self,
        stmt: &Stmt,
        targets: &[crate::ast::TupleTarget],
        value: &Expr,
    ) -> Option<()> {
        use crate::ast::TupleTarget;
        let name_of = |t: &TupleTarget| match t {
            TupleTarget::Let(n) | TupleTarget::Bare(n) | TupleTarget::Mut(n) => {
                Some(n.clone())
            }
            TupleTarget::Wildcard => None,
        };
        let slots: Vec<Option<u16>> = targets
            .iter()
            .map(|t| name_of(t).and_then(|n| self.slots.get(&n).copied()))
            .collect();
        // 入れ子の `fn` に可変に捕捉された名前は、slot からセルへ移っている（known_bugs.md #51）。
        let cells: Vec<Option<u16>> = targets
            .iter()
            .map(|t| name_of(t).and_then(|n| self.cells.get(&n).copied()))
            .collect();
        let any_slot = slots.iter().chain(&cells).any(|s| s.is_some());
        if any_slot {
            // 一部だけ slot に載る形は想定外（`collect_nested_decls` は全ターゲットを
            // まとめて登録する）。取りこぼしを黙って混ぜないよう弾く。
            if targets
                .iter()
                .zip(slots.iter().zip(&cells))
                .any(|(t, (s, c))| name_of(t).is_some_and(|n| n != "_") && s.is_none() && c.is_none())
            {
                bail("let-tuple-partial-slots", Some(stmt));
                return None;
            }
        } else if !self.writes_toplevel_globals() {
            // 最上位モードでないのに slot も無い ＝ 束縛先が決まらない。
            bail("let-tuple-no-target", Some(stmt));
            return None;
        }
        // `let` の要素を写すか（known_bugs.md #59 の ②・`let x = <右辺>` と同じ判断）。書き換えられない名前の組だけ共有する
        let local = |e: &Expr| match self.writes_toplevel_globals() {
            true => None,
            false => self.source_mutability(e),
        };
        let share = match super::decls::let_bind(value, local) {
            LetBind::Share => crate::vm::chunk::LetShare::Share,
            LetBind::FromName(n) => crate::vm::chunk::LetShare::FromName(self.add_name(n)),
            LetBind::CopyFreezeName | LetBind::CopyFreezeExpr => crate::vm::chunk::LetShare::Copy,
        };
        let exact = any_slot && !targets.iter().any(|t| matches!(t, TupleTarget::Wildcard));
        // 右辺が同じ数の組の表示なら、組を作らずに受ける（`LetTupleParts`・speed_plan.md 3-7）
        let parts = match value {
            Expr::Tuple(items) if exact && items.len() == targets.len() && !items.iter().any(|e| e.is_spread()) => Some(items),
            _ => None,
        };
        match parts {
            Some(items) => {
                // `Expr::Tuple` と同じく、要素には深さを渡さない
                self.pending = None;
                for item in items {
                    self.compile_expr(item.expr())?;
                }
            }
            None => self.compile_expr(value)?,
        }
        if any_slot {
            for &c in cells.iter().flatten() {
                self.fresh_cell_for_decl(c);
            }
        }
        let i = u32::try_from(self.chunk.tuple_decls.len()).ok()?;
        self.chunk.tuple_decls.push(crate::vm::chunk::TupleDecl {
            exact,
            share,
            targets: targets.to_vec(),
            slots: if any_slot { slots } else { Vec::new() },
            cells: if any_slot { cells } else { Vec::new() },
        });
        match parts {
            Some(items) => self.emit(Op::LetTupleParts(i, u16::try_from(items.len()).ok()?)),
            None => self.emit(Op::LetTuple(i)),
        };
        Some(())
    }
}

/// `for` の反復子のスロット（[`Compiler::emit_for_head`]）。
pub(super) struct ForHead {
    slot: u16,
    step: ForStep,
}

/// `for` の 1 歩の形。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ForStep {
    /// 反復子から 1 つ（`ForIter`）。
    One,
    /// 反復子から 2 つの値（`for a, b in ..`・`ForIterPair`・speed_plan.md 3-7）。
    Pair,
    /// 組み込みの `range(..)`: 数のスロットが `slot..slot + 3`（`ForRangePrep` / `ForRange`・3-8）。
    Range,
}

impl ForHead {
    /// 1 歩の命令（`exit` が飛び先）。
    pub(super) fn step(&self, target: u16, exit: u32) -> Op {
        match self.step {
            ForStep::One => Op::ForIter(self.slot, target, exit),
            ForStep::Pair => Op::ForIterPair(self.slot, target, exit),
            ForStep::Range => Op::ForRange(self.slot, target, exit),
        }
    }
}
