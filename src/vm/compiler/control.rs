// vm/compiler/control.rs — ブロックの本体・分岐・`match`・`try`/`except`/`finally` と、脱出時の巻き戻し。
//
// ⚠ **脱出制御はオペランドスタックとハンドラスタックの両方を戻す**（#34）。以前は `try` の本体もハンドラのスタックに積んでいて、
// 跳ぶと `PopTry` を通らず**ハンドラが残り、ループを抜けた後の無関係な例外を横取りした**。今は本体を例外の表の範囲で表し
// （speed_plan.md 3-12）、スタックに積むのは例外の処理の中のフラグだけ（跳ぶ経路は `EndHandling` を出す）。

use crate::ast::{ExceptHandler, Expr, MatchArm, MatchPattern, Stmt};
use crate::vm::chunk::TryDepth;
use crate::vm::op::{Op, Operand};

use super::decls::MAX_FINALLY_NEST;
use super::diag::bail;
use super::flow::{FlowState, TryKind};
use super::kinds::may_be_python;
use super::Compiler;

impl Compiler {
    /// 文の深さを `base` にして `f` を行う（#34）。
    pub(super) fn with_stmt_base<R>(&mut self, base: Option<u16>, f: impl FnOnce(&mut Self) -> R) -> R {
        let saved = std::mem::replace(&mut self.flow.stmt_base, base);
        let r = f(self);
        self.flow.stmt_base = saved;
        r
    }

    // ── ブロックの本体 ──

    /// ブロックの本体 `stmts` を、新しいブロックとしてコンパイルする。
    pub(super) fn compile_block_body(&mut self, stmts: &[Stmt]) -> Option<()> {
        self.compile_scope(&[], stmts)
    }

    /// 新しいブロックを開き、`bound`（`for` の変数・`except` の別名）を見えるようにしてから `stmts` をコンパイルする。
    ///
    /// ⚠ 本体の文を回すループは**これを通す**こと（`for s in body { self.compile_stmt(s)?; }` と直接書くと、
    ///   その本体の宣言がブロックの外まで見えたままになる）。途中で失敗してもブロックは抜ける。
    /// ⚠ `bound` はブロックの**頭で**見えるようにする（`for` の `iter` の式の中からは見えない）。
    ///   `for` を抜けた後の読みは、`NameScopes::is_released` も外側の束縛へ向ける（B4）。
    pub(super) fn compile_scope(&mut self, bound: &[String], stmts: &[Stmt]) -> Option<()> {
        self.names.enter_block();
        for name in bound {
            self.names.make_visible(name);
        }
        self.names.note_fn_groups(stmts);
        let r = stmts.iter().try_for_each(|s| self.compile_stmt(s));
        self.names.leave_block();
        r
    }

    // ── 分岐 ──

    /// `if` / `elif` / `else` の分岐（文と式で共有）。各分岐: cond, JumpIfFalse(next), body, Jump(end); next: ...
    /// 返すのは、終わりへ跳ぶ命令の位置（呼ぶ側が飛び先を書く）。
    pub(super) fn compile_branches(
        &mut self,
        branches: &[(Expr, Vec<Stmt>)],
        else_body: &Option<Vec<Stmt>>,
    ) -> Option<Vec<usize>> {
        let mut end_jumps = Vec::new();
        for (cond, body) in branches {
            self.compile_expr(cond)?;
            end_jumps.push(self.compile_guarded_body(body, None)?);
        }
        if let Some(body) = else_body {
            self.compile_block_body(body)?;
        }
        Some(end_jumps)
    }

    /// 積んである真偽値が真なら `body`。返すのは、本体の後で終わりへ跳ぶ命令の位置。偽なら、その直後（次の分岐）へ進む。
    /// `done` は、本体の前に手放す一時のスロット。
    fn compile_guarded_body(&mut self, body: &[Stmt], done: Option<u16>) -> Option<usize> {
        let jf = self.out.emit(Op::JumpIfFalse(0));
        self.emit_release_temp(done);
        self.compile_block_body(body)?;
        let end = self.out.emit(Op::Jump(0));
        self.out.patch_jumps_here(vec![jf]);
        Some(end)
    }

    /// 一時のスロット `temp` の値を捨てる（`None` なら何も出さない）。
    fn emit_release_temp(&mut self, temp: Option<u16>) {
        if let Some(s) = temp {
            self.out.emit(Op::TakeLocal(s));
            self.out.emit(Op::Pop);
        }
    }

    /// `match` のサブジェクトを一度だけ評価して temp に退避する（各アームの照合で使い回す）。temp は呼ぶ側が返す。
    /// 真偽値は、アームの本体の前に temp を手放すか: Python のオブジェクトでありうるなら、CPython と同じく本体の間は持たない（open_bugs.md #130）。
    pub(super) fn compile_match_subject(&mut self, subject: &Expr) -> Option<(u16, bool)> {
        let temp = self.out.alloc_temp()?;
        self.compile_expr(subject)?;
        self.out.emit(Op::StoreLocal(temp));
        Some((temp, may_be_python(&self.annotations, subject)))
    }

    /// `match` のアーム（文と式で共有）: `subject`（[`Self::compile_match_subject`]）を順に照合する。返すのは、終わりへ跳ぶ命令の位置。
    pub(super) fn compile_match_arms(&mut self, (subject, release): (u16, bool), arms: &[MatchArm]) -> Option<Vec<usize>> {
        let mut end_jumps = Vec::new();
        let done = release.then_some(subject);
        for arm in arms {
            match &arm.pattern {
                // ワイルドカード `case _:` は無条件マッチ。
                MatchPattern::Case(Expr::Ident { name, .. }) if name == "_" => {
                    self.emit_release_temp(done);
                    self.compile_block_body(&arm.body)?;
                    end_jumps.push(self.out.emit(Op::Jump(0)));
                    // 以降のアームは到達不能だが害はない（emit を続けても正しさは保たれる）。
                    continue;
                }
                MatchPattern::Case(pattern) => self.emit_case_test(subject, pattern)?,
                MatchPattern::IsType(type_name) => self.out.emit_type_test(Operand::Local(subject), type_name, false),
            }
            end_jumps.push(self.compile_guarded_body(&arm.body, done)?);
        }
        // どのアームにも合わなかった経路
        self.emit_release_temp(done);
        Some(end_jumps)
    }

    /// `match` 文を temp slot + ジャンプ列にコンパイルする（`exec_match_stmt`＝#33 で削除、と同一意味論）。
    pub(super) fn compile_match(&mut self, subject: &Expr, arms: &[MatchArm]) -> Option<()> {
        let subject = self.compile_match_subject(subject)?;
        let end_jumps = self.compile_match_arms(subject, arms)?;
        self.out.patch_jumps_here(end_jumps);
        self.out.free_temp();
        Some(())
    }

    // ── 脱出 ──

    /// `break`/`continue` が外側ループへ跳ぶ前に、途中のブロック式が積んだオペランドを捨てる（#34）。
    ///
    /// Arrow の `break` は入れ子の `if`/`match`/`block:` **式**を貫通して外側ループへ届く。
    /// ブロック式は値をすべて temp slot に置くので、跳ぶ時点でオペランドスタックに残るのは
    /// **そのブロック式より外側の式が積んだ分**だけ（`let s = 1 + block ->int: … break …` の `1`）。
    /// その数が `stmt_base`。ループ入口は必ず深さ 0 基準なので、ここまで戻せば跳び先と平衡する。
    ///
    /// `None`（深さ不明）なら bail する。深さを伝えていない式の形は「壊れる」のではなく
    /// 「VM に載らない」で止まるので、伝播の書き漏らしは安全側に倒れる。
    pub(super) fn emit_unwind_to_loop(&mut self) -> Option<()> {
        let loop_try_len = self.flow.loops.last().map_or(0, |l| l.try_len);
        // break/continue の経路では値を積んでいない（pops は finally の後に出す）。
        self.emit_unwind_tries(loop_try_len, 0)?;
        let Some(depth) = self.flow.stmt_base else {
            bail("break-unknown-depth", None);
            return None;
        };
        self.emit_pops(depth);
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
        for i in (keep..self.flow.try_stack.len()).rev() {
            let fin = match &self.flow.try_stack[i].kind {
                TryKind::Handling => {
                    self.out.emit(Op::EndHandling);
                    continue;
                }
                TryKind::Except => continue,
                TryKind::Finally(fin) => fin.clone(),
            };
            self.flow.close_try_segments(i, &mut self.out);
            closed = true;
            let hidden = self.flow.hide_from(i);
            let r = self.compile_finally_copy(&fin, extra);
            self.flow.restore(hidden);
            r?;
        }
        if closed {
            let here = self.out.here();
            self.flow.reopen_try_segments(keep, here);
        }
        Some(())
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
    fn compile_finally_copy(&mut self, fin: &[Stmt], extra: u16) -> Option<()> {
        if self.flow.in_finally >= MAX_FINALLY_NEST {
            bail("finally-nest-limit", None);
            return None;
        }
        self.flow.in_finally += 1;
        let base = self.flow.stmt_base.map(|d| d + extra);
        // 複製ごとに 1 つのブロック（R-1）。`finally` の中の宣言は外から見えない。
        let r = self.with_stmt_base(base, |c| c.compile_block_body(fin));
        self.flow.in_finally -= 1;
        r
    }

    // ── `try` ──

    /// `try` の本体を開く（`kind` は `Except` か `Finally`・speed_plan.md 3-12）。命令は出さず、ここから例外の表の範囲が始まる。
    /// 入口のオペランドの深さがコンパイルのときに分からなければ（`for` / `while` の式の本体の中）、深さをスロットに書く
    /// `SaveStackLen` だけを出す。
    fn open_try_body(&mut self, kind: TryKind) -> Option<()> {
        // 深さはループの入口を全部足した、局所変数の上の数（`depth_from_loop` の doc）
        let depth = match self.flow.depth_from_loop(0) {
            Some(d) => TryDepth::Fixed(d),
            None => {
                let slot = self.out.alloc_temp()?;
                self.out.emit(Op::SaveStackLen(slot));
                TryDepth::Slot(slot)
            }
        };
        let here = self.out.here();
        // `try:` の文の先頭を、命令を持たない文の先頭として控える（デバッガが `try:` の行で止まる・以前は `SetupTry` が先頭だった）
        if let Some(span_idx) = self.out.pending_stmt.take() {
            self.out.chunk.bare_stmt_starts.push((here, span_idx));
        }
        self.flow.push_try_body(kind, depth, here);
        Some(())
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
    fn compile_try_except(&mut self, body: &[Stmt], handlers: &[ExceptHandler]) -> Option<()> {
        self.open_try_body(TryKind::Except)?;
        self.compile_block_body(body)?;
        let try_body = self.flow.close_try_body(&mut self.out);
        let mut end_jumps = vec![self.out.emit(Op::Jump(0))]; // 正常終了 → END
        // landing pad: 例外時にここへ来る（スタック = [exc]）。
        FlowState::finish_try_ranges(&try_body, &mut self.out);
        // ここから先は例外の処理の中（実行時のハンドラのスタックにフラグが 1 つ・known_bugs.md #63）。
        self.flow.push_handling();
        self.compile_handlers(handlers, &mut end_jumps)?;
        // どのハンドラにもマッチしなかった: [exc] を捨てて再送出。
        self.close_handling();
        self.out.patch_jumps_here(end_jumps);
        Some(())
    }

    /// 例外の処理の中を閉じる: `[exc]` を捨てて、今処理している例外を送出し直す。
    fn close_handling(&mut self) {
        self.flow.try_stack.pop();
        self.out.emit(Op::Pop);
        self.out.emit(Op::Reraise);
    }

    /// 各ハンドラ: 例外の型の照合 → 別名の束縛 → 本体 → 終わりへ（`end_jumps` に足す）。
    fn compile_handlers(&mut self, handlers: &[ExceptHandler], end_jumps: &mut Vec<usize>) -> Option<()> {
        for h in handlers {
            // `except E [as e]:` — 型マッチ。bare `except:` は無条件マッチ（以降のハンドラは到達不能・パーサが末尾を保証）。
            let mismatch = h.exc_type.as_ref().map(|type_name| {
                self.out.emit(Op::Dup); // [exc, exc]
                let ni = self.out.add_name(type_name);
                self.out.emit(Op::ExcMatch(ni)); // [exc, bool]
                self.out.emit(Op::JumpIfFalse(0)) // bool を pop・不一致は next へ
            });
            self.bind_or_pop_exc(h)?; // 一致: [exc] を束縛 or 破棄
            self.compile_scope(h.name.as_slice(), &h.body)?;
            self.out.emit(Op::EndHandling);
            end_jumps.push(self.out.emit(Op::Jump(0)));
            self.out.patch_jumps_here(mismatch.into_iter().collect());
        }
        Some(())
    }

    /// `try: <body> [except ...:] finally: <fin>`。正常経路・例外経路の両方で finally を走らせる。
    ///
    /// `handlers` が空でなければ、**内側に `try/except` をそのまま埋め込む**（`compile_try` の doc）。
    fn compile_try_finally(&mut self, body: &[Stmt], handlers: &[ExceptHandler], fin: &[Stmt]) -> Option<()> {
        // #37/#40: 本体・ハンドラ・`finally` 本体のいずれの脱出も
        // `emit_unwind_tries` / `compile_finally_copy` が扱う（旧 `has_escape` の門は削除済み）。
        // 本体から跳ぶ脱出は `finally` を走らせてから跳ぶ（#37）。そのために本体を
        // **この finally 付きで**登録する。⚠ **式の中の `break` を見る静的判定は無い**ので、
        // ブロック式の中の `break` はこの登録だけが捕まえる。
        self.open_try_body(TryKind::Finally(fin.to_vec()))?;
        if handlers.is_empty() {
            self.compile_block_body(body)?;
        } else {
            self.compile_try_except(body, handlers)?;
        }
        let try_body = self.flow.close_try_body(&mut self.out);
        // 正常経路の finally（オペランドは積まれていない）。本体の範囲の外。
        self.compile_finally_copy(fin, 0)?;
        let normal_jump = self.out.emit(Op::Jump(0)); // END
        // 例外 landing pad: スタック = [exc]。finally はスタック中立なので [exc] は底に残る。
        FlowState::finish_try_ranges(&try_body, &mut self.out);
        // 例外経路の finally。⚠ `[exc]` が 1 つ積まれた上で走る（#40）。
        // ここから `break`/`return` で跳ぶと `Pop`/`Reraise` を飛ばす＝**例外は破棄される**
        // （ツリーウォーク・Python と同じ）。
        self.flow.push_handling();
        self.compile_finally_copy(fin, 1)?;
        self.close_handling();
        self.out.patch_jumps_here(vec![normal_jump]);
        Some(())
    }

    /// 積んである値を `n` 個捨てる。
    pub(super) fn emit_pops(&mut self, n: u16) {
        for _ in 0..n {
            self.out.emit(Op::Pop);
        }
    }

    /// except ハンドラ landing の [exc] を、別名があれば slot へ束縛、なければ捨てる。
    fn bind_or_pop_exc(&mut self, h: &ExceptHandler) -> Option<()> {
        if let Some(alias) = &h.name {
            // 前の `for alias in ..` / 内包が外した slot を戻す（`except as` の名前は文の宣言する名前に入らない・open_bugs.md の #18）
            self.names.reclaim_for_target(alias);
            let slot = self.names.slots.get(alias)?;
            if h.name_mut {
                self.out.emit(Op::StoreLocal(slot)); // exc を束縛（消費）
            } else {
                // `as mut` と書かなければ、Python で定義した例外（CPython のオブジェクト）は受けられない（D-11・2-10）
                let n = self.out.add_name(&format!("except:{alias}"));
                self.out.emit(Op::StoreLocalImplicit(slot, n));
            }
        } else {
            self.out.emit(Op::Pop); // exc を破棄
        }
        Some(())
    }
}
