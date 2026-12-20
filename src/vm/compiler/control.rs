// vm/compiler/control.rs — `try`/`except`/`finally` と `match` 文、および脱出時の巻き戻し。
//
// ⚠ **脱出制御はオペランドスタックとハンドラスタックの両方を戻す**（#34）。以前は `try` の本体もハンドラのスタックに積んでいて、
// 跳ぶと `PopTry` を通らず**ハンドラが残り、ループを抜けた後の無関係な例外を横取りした**。今は本体を例外の表の範囲で表し
// （speed_plan.md 3-12）、スタックに積むのは例外の処理の中のフラグだけ（跳ぶ経路は `EndHandling` を出す）。


use crate::ast::{
    ExceptHandler, Expr, MatchArm, MatchPattern, Stmt,
};

use crate::vm::chunk::{TryDepth, TryRange};
use crate::vm::op::{Op, Operand};
use super::*;


impl Compiler {
    pub(super) fn emit_unwind_to_loop(&mut self) -> Option<()> {
        let loop_try_len = self.loops.last().map_or(0, |l| l.try_len);
        // break/continue の経路では値を積んでいない（pops は finally の後に出す）。
        self.emit_unwind_tries(loop_try_len, 0)?;
        let Some(depth) = self.stmt_base else {
            bail("break-unknown-depth", None);
            return None;
        };
        for _ in 0..depth {
            self.emit(Op::Pop);
        }
        Some(())
    }

    /// 脱出が跨ぐ `try` を**内側から**巻き戻す（#34/#37）。
    ///
    /// - `try/except` の本体: 命令は要らない（本体は例外の表の範囲で、命令を持たない・speed_plan.md 3-12）。
    /// - 例外の処理の中: `EndHandling`（外側で処理していた例外を戻す・known_bugs.md #63）。
    /// - `try/finally` の本体: **`finally` 本体をこの経路にも複製**する。ネストしていれば内側の finally から順に走る
    ///   （ツリーウォーク・Python と同じ順）。⚠ コピーはその `try`（とその内側の `try`）の外なので、コピーの前でそれらの範囲を閉じ、
    ///   脱出の命令の後から開き直す（範囲が切れる）。コピーの中の例外は外側の `try` が受ける。
    ///   ⚠ 以前（`PopTry`）は `return` が内側の `try/except` を閉じずに外側の `finally` を走らせ、閉じ残しの分だけずれて、その
    ///     `finally` の例外を自分の `finally` がもう一度受け取っていた（2 回走った・known_bugs.md #65）。範囲で表す今は、コピーの前で
    ///     内側の範囲も閉じるので起きない。
    ///
    /// `keep` は「跨がない外側の try の数」。break/continue は最内ループ入口、
    /// block_return は最内ブロック式入口、return は 0（全部）を渡す。
    /// ⚠ 呼び出し側がこの後に出すのは、例外を出さない命令（`Pop` / `Jump` / `Return`）だけにする（開き直した範囲に入る）。
    pub(super) fn emit_unwind_tries(&mut self, keep: usize, extra: u16) -> Option<()> {
        let mut closed = false;
        for i in (keep..self.try_stack.len()).rev() {
            let TryEntry { kind, loops, blocks, .. } = self.try_stack[i].clone();
            let fin = match kind {
                TryKind::Handling => {
                    self.emit(Op::EndHandling);
                    continue;
                }
                TryKind::Except => continue,
                TryKind::Finally(fin) => fin,
            };
            for j in (i..self.try_stack.len()).rev() {
                self.close_try_segment(j);
            }
            closed = true;
            // ⚠ 複製中は「巻き戻し済みの try」を見せない（同じ finally を二重に出さない）。
            // 外側の try は残るので、複製の中の `break` は**外側の finally を走らせてから**跳ぶ。
            let saved = self.try_stack.split_off(i);
            // `try` より内側のループ・ブロック式も見せない: `finally` の中の `break` / `continue` / `block_return` は、`try` を囲む
            // ものに効く（known_bugs.md #64）。オペランドの深さは、隠すループの入口の分を足す。
            let outer_base = self.depth_from_loop(loops);
            let saved_base = std::mem::replace(&mut self.stmt_base, outer_base);
            let inner_loops = self.loops.split_off(loops);
            let inner_blocks = self.block_ctxs.split_off(blocks);
            let ok = self.compile_finally_copy(&fin, extra);
            self.block_ctxs.extend(inner_blocks);
            self.loops.extend(inner_loops);
            self.stmt_base = saved_base;
            self.try_stack.extend(saved);
            ok?;
        }
        if closed {
            let here = self.here();
            for body in self.try_stack[keep..].iter_mut().filter_map(|t| t.body.as_mut()) {
                body.open_at.get_or_insert(here);
            }
        }
        Some(())
    }

    /// 今の文のオペランドの深さを、`loops[..upto]` のいちばん内側のループの入口を基準にして数える（分からなければ `None`）。
    pub(super) fn depth_from_loop(&self, upto: usize) -> Option<u16> {
        let base = self.stmt_base?;
        self.loops[upto.min(self.loops.len())..].iter().try_fold(base, |d, l| Some(d + l.entry_base?))
    }

    /// 例外の処理の中（`except` の照合と本体・`finally` の例外の経路）を 1 つ開く。実行時のハンドラのスタックにフラグが 1 つ積まれている
    /// 間なので、抜ける経路は `EndHandling` を出す（#34・known_bugs.md #63）。
    fn push_handling(&mut self) {
        self.try_stack.push(TryEntry { kind: TryKind::Handling, loops: self.loops.len(), blocks: self.block_ctxs.len(), body: None });
    }

    /// `try` の本体を開く（`kind` は `Except` か `Finally`・speed_plan.md 3-12）。命令は出さず、ここから例外の表の範囲が始まる。
    /// 入口のオペランドの深さがコンパイルのときに分からなければ（`for` / `while` の式の本体の中）、深さをスロットに書く
    /// `SaveStackLen` だけを出す。
    fn open_try_body(&mut self, kind: TryKind) -> Option<()> {
        // 深さはループの入口を全部足した、局所変数の上の数（`depth_from_loop` の doc）
        let depth = match self.depth_from_loop(0) {
            Some(d) => TryDepth::Fixed(d),
            None => {
                let slot = self.alloc_temp()?;
                self.emit(Op::SaveStackLen(slot));
                TryDepth::Slot(slot)
            }
        };
        // `try:` の文の先頭を、命令を持たない文の先頭として控える（デバッガが `try:` の行で止まる・以前は `SetupTry` が先頭だった）
        if let Some(span_idx) = self.pending_stmt.take() {
            let here = self.here();
            self.chunk.bare_stmt_starts.push((here, span_idx));
        }
        let id = self.next_try_id;
        self.next_try_id += 1;
        let body = TryBody { id, depth, open_at: Some(self.here()), ranges: Vec::new() };
        self.try_stack.push(TryEntry { kind, loops: self.loops.len(), blocks: self.block_ctxs.len(), body: Some(body) });
        Some(())
    }

    /// `try_stack[i]` が本体で範囲が開いていれば、今の位置で閉じて例外の表に書く（landing pad は後で `finish_try_ranges` が書く）。
    fn close_try_segment(&mut self, i: usize) {
        let here = self.here();
        let Some(body) = self.try_stack[i].body.as_mut() else { return };
        let Some(start) = body.open_at.take() else { return };
        if start < here {
            body.ranges.push(self.chunk.try_ranges.len());
            self.chunk.try_ranges.push(TryRange {
                start,
                end: here,
                handler: u32::MAX,
                depth: body.depth,
                id: body.id,
                body_last: body.id,
            });
        }
    }

    /// いちばん内側の `try` の本体を閉じて降ろす。範囲に、本体の中の `try` の番号の最大を書く。
    /// 戻り値の範囲の記録に `finish_try_ranges` で landing pad を書くこと。
    fn close_try_body(&mut self) -> TryBody {
        let i = self.try_stack.len() - 1;
        self.close_try_segment(i);
        let body = self.try_stack.pop().and_then(|t| t.body).expect("the innermost try is a body");
        // ⚠ ここで決める（この後に出す `finally` のコピーの中の `try` は本体の外）
        let body_last = self.next_try_id - 1;
        for &k in &body.ranges {
            self.chunk.try_ranges[k].body_last = body_last;
        }
        if let TryDepth::Slot(_) = body.depth {
            self.free_temp();
        }
        body
    }

    /// `try` の本体の範囲に landing pad の位置を書く。
    fn finish_try_ranges(&mut self, body: &TryBody, land: u32) {
        for &k in &body.ranges {
            self.chunk.try_ranges[k].handler = land;
        }
    }

    /// `finally` 本体を**この経路のスタックの上に**複製する（#37/#40）。
    ///
    /// `extra` は「この複製が載っているオペランドの数」。例外経路は `[exc]`、`return` 経路は
    /// 戻り値が 1 つ下に積まれている。⚠ **`stmt_base` をその分だけ持ち上げる**ことで、
    /// 複製の中の `break`/`continue`（#40）が跳ぶときに**その値まで捨ててくれる**
    /// （＝ Python と同じ「保留中の動作を破棄する」意味論になる）。
    ///
    /// 複製は経路ごとに増えるので、入れ子が深いとコードが指数的に膨らむ。
    /// **`MAX_FINALLY_NEST` で頭打ちにして、それ以上は bail** する（ツリーウォークへ落とす）。
    pub(super) fn compile_finally_copy(&mut self, fin: &[Stmt], extra: u16) -> Option<()> {
        if self.in_finally >= MAX_FINALLY_NEST {
            bail("finally-nest-limit", None);
            return None;
        }
        let saved_base = self.stmt_base;
        if extra > 0 {
            self.stmt_base = self.stmt_base.map(|d| d + extra);
        }
        self.in_finally += 1;
        // 複製ごとに 1 つのブロック（R-1）。`finally` の中の宣言は外から見えない。
        let ok = self.compile_block_body(fin).is_some();
        self.in_finally -= 1;
        self.stmt_base = saved_base;
        if ok {
            Some(())
        } else {
            None
        }
    }

    /// `try/except` / `try/finally` / `try/except/finally` をコンパイルする。
    ///
    /// 3 点セットは **`try/except` を `try/finally` で包む**形に落とす（#27-c）。
    /// これは Python と同じ等価変形で、finally とハンドラの相互作用を別実装しなくて済む:
    /// - 本体が正常終了 → 内側の範囲を出る → 外側の範囲を出る → finally
    /// - ハンドラがマッチ → ハンドラ本体（`EndHandling`）→ 外側の範囲を出る → finally
    /// - どのハンドラにもマッチしない → 内側の `Reraise` が**外側の landing pad** へ落ちる
    ///   （ハンドラは内側の本体の範囲の外なので、内側で捕まり直すことはない）→ finally → 再送出
    /// - ハンドラ本体が例外を出した → 同上（外側 landing pad）→ finally → 再送出
    pub(super) fn compile_try(
        &mut self,
        body: &[Stmt],
        handlers: &[ExceptHandler],
        finally_body: &Option<Vec<Stmt>>,
    ) -> Option<()> {
        match finally_body {
            None => self.compile_try_except(body, handlers),
            Some(fin) => self.compile_try_finally(body, handlers, fin),
        }
    }

    /// `try: <body> except ...:` を例外の表の範囲（本体）＋ landing pad にコンパイルする（speed_plan.md 3-12）。
    /// 本体は命令を持たない（投げないときの費用は 0）。本体から抜ける `break` / `continue` / `block_return` / `return` は
    /// `emit_unwind_tries` が扱う（#37）。
    pub(super) fn compile_try_except(&mut self, body: &[Stmt], handlers: &[ExceptHandler]) -> Option<()> {
        self.open_try_body(TryKind::Except)?;
        let r = self.compile_block_body(body);
        let try_body = self.close_try_body();
        r?;
        let mut end_jumps = vec![self.emit(Op::Jump(0))]; // 正常終了 → END
        // landing pad: 例外時にここへ来る（スタック = [exc]）。
        let land = self.here();
        self.finish_try_ranges(&try_body, land);
        // ここから先は例外の処理の中（実行時のハンドラのスタックにフラグが 1 つ・known_bugs.md #63）。
        self.push_handling();
        let r = self.compile_handlers(handlers, &mut end_jumps);
        self.try_stack.pop();
        r?;
        // どのハンドラにもマッチしなかった: [exc] を捨てて再送出。
        self.emit(Op::Pop);
        self.emit(Op::Reraise);
        let end = self.here();
        for j in end_jumps {
            self.patch_jump(j, end);
        }
        Some(())
    }

    fn compile_handlers(&mut self, handlers: &[ExceptHandler], end_jumps: &mut Vec<usize>) -> Option<()> {
        for h in handlers {
            match &h.exc_type {
                // bare `except:` — 無条件マッチ。
                None => {
                    self.bind_or_pop_exc(h)?;
                    self.compile_handler_body(h.name.as_ref(), &h.body)?;
                    self.emit(Op::EndHandling);
                    end_jumps.push(self.emit(Op::Jump(0)));
                    // bare except 以降のハンドラは到達不能（パーサが末尾を保証）。
                }
                // `except E [as e]:` — 型マッチ。
                Some(type_name) => {
                    self.emit(Op::Dup); // [exc, exc]
                    let ni = self.add_name(type_name);
                    self.emit(Op::ExcMatch(ni)); // [exc, bool]
                    let jf = self.emit(Op::JumpIfFalse(0)); // bool を pop・不一致は next へ
                    self.bind_or_pop_exc(h)?; // 一致: [exc] を束縛 or 破棄
                    self.compile_handler_body(h.name.as_ref(), &h.body)?;
                    self.emit(Op::EndHandling);
                    end_jumps.push(self.emit(Op::Jump(0)));
                    let next = self.here();
                    self.patch_jump(jf, next);
                }
            }
        }
        Some(())
    }

    /// `try: <body> [except ...:] finally: <fin>`。正常経路・例外経路の両方で finally を走らせる。
    ///
    /// `handlers` が空でなければ、**内側に `try/except` をそのまま埋め込む**（`compile_try` の doc）。
    pub(super) fn compile_try_finally(
        &mut self,
        body: &[Stmt],
        handlers: &[ExceptHandler],
        fin: &[Stmt],
    ) -> Option<()> {
        // #37/#40: 本体・ハンドラ・`finally` 本体のいずれの脱出も
        // `emit_unwind_tries` / `compile_finally_copy` が扱う（旧 `has_escape` の門は削除済み）。
        // 本体から跳ぶ脱出は `finally` を走らせてから跳ぶ（#37）。そのために本体を
        // **この finally 付きで**登録する。⚠ **式の中の `break` を見る静的判定は無い**ので、
        // ブロック式の中の `break` はこの登録だけが捕まえる。
        self.open_try_body(TryKind::Finally(fin.to_vec()))?;
        let r = (|| {
            if handlers.is_empty() {
                self.compile_block_body(body)?;
            } else {
                self.compile_try_except(body, handlers)?;
            }
            Some(())
        })();
        let try_body = self.close_try_body();
        r?;
        // 正常経路の finally（オペランドは積まれていない）。本体の範囲の外。
        self.compile_finally_copy(fin, 0)?;
        let normal_jump = self.emit(Op::Jump(0)); // END
        // 例外 landing pad: スタック = [exc]。finally はスタック中立なので [exc] は底に残る。
        let land = self.here();
        self.finish_try_ranges(&try_body, land);
        // 例外経路の finally。⚠ `[exc]` が 1 つ積まれた上で走る（#40）。
        // ここから `break`/`return` で跳ぶと `Pop`/`Reraise` を飛ばす＝**例外は破棄される**
        // （ツリーウォーク・Python と同じ）。
        self.push_handling();
        let r = self.compile_finally_copy(fin, 1);
        self.try_stack.pop();
        r?;
        self.emit(Op::Pop); // [exc] を捨てる
        self.emit(Op::Reraise); // 今処理している例外を送出し直す
        let end = self.here();
        self.patch_jump(normal_jump, end);
        Some(())
    }

    /// except ハンドラ landing の [exc] を、別名があれば slot へ束縛、なければ捨てる。
    pub(super) fn bind_or_pop_exc(&mut self, h: &ExceptHandler) -> Option<()> {
        if let Some(alias) = &h.name {
            // 前の `for alias in ..` / 内包が外した slot を戻す（`except as` の名前は文の宣言する名前に入らない・open_bugs.md の #18）
            self.reclaim_for_target(alias);
            let slot = *self.slots.get(alias)?;
            if h.name_mut {
                self.emit(Op::StoreLocal(slot)); // exc を束縛（消費）
            } else {
                // `as mut` と書かなければ、Python で定義した例外（CPython のオブジェクト）は受けられない（D-11・2-10）
                let n = self.add_name(&format!("except:{alias}"));
                self.emit(Op::StoreLocalImplicit(slot, n));
            }
        } else {
            self.emit(Op::Pop); // exc を破棄
        }
        Some(())
    }

    /// `match` 文を temp slot + ジャンプ列にコンパイルする（`exec_match_stmt`＝#33 で削除、と同一意味論）。
    /// サブジェクトを一度だけ評価して temp に格納し、各アームを順に照合する。
    pub(super) fn compile_match(&mut self, subject: &Expr, arms: &[MatchArm]) -> Option<()> {
        // サブジェクトを一度評価して temp に退避（各アームの照合で使い回す）。
        let temp = self.alloc_temp()?;
        self.compile_expr(subject)?;
        self.emit(Op::StoreLocal(temp));

        let mut end_jumps: Vec<usize> = Vec::new();
        for arm in arms {
            match &arm.pattern {
                // ワイルドカード `case _:` は無条件マッチ。
                MatchPattern::Case(Expr::Ident { name: n, .. }) if n == "_" => {
                    self.compile_block_body(&arm.body)?;
                    end_jumps.push(self.emit(Op::Jump(0)));
                    // 以降のアームは到達不能だが害はない（emit を続けても正しさは保たれる）。
                }
                MatchPattern::Case(pattern_expr) => {
                    self.emit_case_test(temp, pattern_expr)?;
                    let jf = self.emit(Op::JumpIfFalse(0));
                    self.compile_block_body(&arm.body)?;
                    end_jumps.push(self.emit(Op::Jump(0)));
                    let next = self.here();
                    self.patch_jump(jf, next);
                }
                MatchPattern::IsType(type_name) => {
                    self.emit_type_test(Operand::Local(temp), type_name, false);
                    let jf = self.emit(Op::JumpIfFalse(0));
                    self.compile_block_body(&arm.body)?;
                    end_jumps.push(self.emit(Op::Jump(0)));
                    let next = self.here();
                    self.patch_jump(jf, next);
                }
            }
        }
        let end = self.here();
        for j in end_jumps {
            self.patch_jump(j, end);
        }
        self.free_temp();
        Some(())
    }
}
