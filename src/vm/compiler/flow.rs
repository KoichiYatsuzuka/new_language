// vm/compiler/flow.rs — **制御の文脈**（[`FlowState`]）: 今開いているループ・ブロック式・`try` と、オペランドスタックの深さ。
//
// 「ここから跳ぶと何を片付けるか」を答えるための記録だけを持つ。命令を出すのは `control.rs`（巻き戻し）と
// `loops.rs` / `block_expr.rs`。

use crate::ast::Stmt;
use crate::vm::chunk::{TryDepth, TryRange};

use super::code::CodeBuilder;

/// 今コンパイルしている場所の、制御の文脈（`Compiler` の部品）。
pub(super) struct FlowState {
    /// ネストしたループのコンテキストスタック（break/continue のジャンプ先解決用）。
    pub(super) loops: Vec<LoopCtx>,
    /// ネストしたブロック式のコンテキストスタック（block_return/loop_yield 用）。
    pub(super) block_ctxs: Vec<BlockCtx>,
    /// **現在の文境界のオペランドスタック深さ**（最内ループ入口からの相対・#34）。
    ///
    /// `break`/`continue` はブロック式の**途中**から外側ループへ跳べる
    /// （`let s = 1 + block ->int: … break …` は `1` を積んだまま跳ぶ）。
    /// 跳ぶ前にこの数だけ `Op::Pop` してオペランドスタックをループ入口の深さへ戻す。
    ///
    /// ⚠ **`None`（深さ不明）なら `break`/`continue` は bail する。** 既定を `None` 側に
    /// 倒してあるので、伝播を書き忘れた式の形は「壊れる」ではなく「載らない」で止まる。
    pub(super) stmt_base: Option<u16>,
    /// **これからコンパイルする式が始まる深さ**（`stmt_base` と同じ基準・#34）。
    ///
    /// `compile_expr` が入口で `take()` するので、**直前に設定した親だけ**が値を伝えられる。
    /// 伝播するのは「末尾にブロック式が来られる」式だけでよい（`BinOp` の左右・`UnaryOp`）。
    /// カッコの中（呼び出し引数・リテラル・添字）にブロック式は**構文上置けない**ので不要。
    pub(super) pending: Option<u16>,
    /// **現在開いている `try` のスタック**（#34/#37）。各要素は種類（`TryKind`。
    /// `try/finally` は `finally` 本体を持つ）。本体は例外の表の範囲（`TryBody`・speed_plan.md 3-12）。
    ///
    /// ⚠ オペランドスタックと**同じ問題がハンドラスタックにもある**。`break` が try 本体から
    /// 外側ループへ跳ぶと（以前の）`PopTry` を通らず、**ハンドラが残って後続の例外を横取りする**
    /// （実際に踏んだ: ループを抜けた後の `raise` がループ内の `except` に捕まった）。
    /// さらに `finally` は**全出口で走らねばならない**ので、跳ぶ経路にも本体を複製する。
    ///
    /// ⚠ **式の中の `break` を見る静的判定は存在しない**（`block_body_bails` は `break`/`continue`
    /// を見ない = #34 の「2 つ目の walker を持たない」方針）。ここを数えるのが唯一の防波堤。
    pub(super) try_stack: Vec<TryEntry>,
    /// 次に開く `try` の本体の番号（`TryRange::id`・コンパイルで出会った順・speed_plan.md 3-12）。
    next_try_id: u32,
    /// `finally` 本体（脱出経路への複製を含む）をコンパイル中かどうか（#37）。
    /// **1 以上なら脱出制御は bail する**（finally の中から跳ぶのは未対応）。
    pub(super) in_finally: usize,
}

/// ループ1つ分の break/continue ジャンプ先。`continue` は `continue_target` へ、
/// `break` はループ末尾（コンパイル完了時にバックパッチ）へジャンプする。
/// Arrow の「break/continue が入れ子の if/match/block を貫通して外側ループへ届く」規則は、
/// これらが単なる絶対ジャンプなので自然に成立する（スタックは文境界で平衡）。
pub(super) struct LoopCtx {
    /// `continue` のジャンプ先（while の条件先頭）。
    pub(super) continue_target: u32,
    /// `break` 命令の位置（ループ末尾へバックパッチする）。
    pub(super) break_jumps: Vec<usize>,
    /// ループ入口時点の `try_stack` の深さ（#37）。`break`/`continue` はここまで巻き戻す
    /// ＝**ループの内側で開いた `try` だけ**を閉じ、その `finally` だけを走らせる。
    pub(super) try_len: usize,
    /// このループの文が始まるオペランドの深さ（外側のループの入口が基準）。内側のループの中に複製した `finally` から、外側のループへ
    /// 跳ぶときに足す（known_bugs.md #64）。ループの式は `None`（式を跨いで外の `try` から抜ける形は無い）。
    pub(super) entry_base: Option<u16>,
}

/// 開いている `try` の本体の、例外の表（`Chunk::try_ranges`）に書く範囲の記録（speed_plan.md 3-12）。
///
/// - `id`: `try` の番号（`TryRange::id`）
/// - `depth`: 本体の入口のオペランドの深さ
/// - `open_at`: 今の範囲の始まり。`None` は閉じている間（本体から抜ける経路の `finally` のコピーの間・`emit_unwind_tries`）
/// - `ranges`: 書いた範囲（`Chunk::try_ranges` の添字）。本体を閉じたら `body_last`、landing pad の位置が決まったら `handler` を書く
#[derive(Clone)]
pub(super) struct TryBody {
    id: u32,
    depth: TryDepth,
    open_at: Option<u32>,
    ranges: Vec<usize>,
}

#[derive(Clone)]
pub(super) enum TryKind {
    /// `try/except` の本体
    Except,
    /// `try/finally` の本体（とその `except`）。`finally` の本体を持つ
    Finally(Vec<Stmt>),
    /// 例外の処理の中（`except` の照合と本体・`finally` の例外の経路・known_bugs.md #63）
    Handling,
}

/// 開いている `try` 1 つ分（#34/#37）: 本体（例外の表の範囲）か、例外の処理の中（実行時のハンドラのスタックにフラグが 1 つ積まれている）。
#[derive(Clone)]
pub(super) struct TryEntry {
    pub(super) kind: TryKind,
    /// 本体（`Except` / `Finally`）なら、例外の表に書く範囲の記録。例外の処理の中（`Handling`）は `None`
    body: Option<TryBody>,
    /// 入ったときの `loops` / `block_ctxs` の長さ。`finally` の複製の中の `break` / `block_return` は、ここより内側のループ・式を
    /// 見ない（known_bugs.md #64）。
    pub(super) loops: usize,
    pub(super) blocks: usize,
}

/// ブロック式1つ分のコンテキスト（block:/if/while/for/match 式）。
/// `block_return` は `result_slot` に値を格納して `end_jumps`（block_return 出口へバックパッチ）へ跳ぶ。
/// `loop_yield` は `yield_slot`（Some のブロック式＝block:/for/while）のリストへ追加する。
/// if/match 式は yield に対して透過（`yield_slot=None`）＝外側の for/while/block へ届く。
pub(super) struct BlockCtx {
    /// `block_return` の値の格納先 slot。
    pub(super) result_slot: u16,
    /// `block_return` の `Jump` 命令位置（block_return 出口へバックパッチ）。
    pub(super) end_jumps: Vec<usize>,
    /// `loop_yield` の蓄積リスト slot（block:/for/while 式は Some、if/match 式は None＝透過）。
    pub(super) yield_slot: Option<u16>,
    /// ブロック式入口時点の `try_stack` の深さ（#37）。`block_return` はここまで巻き戻す。
    pub(super) try_len: usize,
    /// ブロック式入口時点のオペランド深さ（#40）。`finally` の複製の中の `block_return` は
    /// **複製が載っている分**（例外経路の `[exc]` 等）を捨ててから跳ぶ必要がある。
    pub(super) entry_depth: Option<u16>,
    /// ブロック式入口時点の `loops` の長さ（`entry_depth` の基準）。
    pub(super) loops: usize,
    /// `->T` アノテーションの名前プール index（#35）。`block_return`/`loop_yield` の実行時検査に使う。
    ///
    /// ⚠ ツリーウォークは `BLOCK_RETURN_EXPECTED_TYPE.last()`（**式のスタックの最内**）を見る。
    /// `block:` **文**は TLS へ push しないので、**外側の式のアノテーションを引き継ぐ**
    /// （`Stmt::Block` のコンパイル時に継承する）。ここを独立させると off/on が割れる。
    pub(super) return_type: Option<u32>,
}

/// [`FlowState::hide_from`] が隠した文脈。
pub(super) struct Hidden {
    tries: Vec<TryEntry>,
    loops: Vec<LoopCtx>,
    blocks: Vec<BlockCtx>,
    stmt_base: Option<u16>,
}

impl FlowState {
    pub(super) fn new() -> Self {
        FlowState {
            loops: Vec::new(),
            block_ctxs: Vec::new(),
            // 文の入口はオペランドスタックが平衡（#34）。
            stmt_base: Some(0),
            // ⚠ 既定は `None`（＝深さ不明なら `break`/`continue` は bail する安全側）。
            // `Some(0)` を要るのは「Chunk の先頭がそのまま式」の入口だけ（`DefinitionExpr`）。
            pending: None,
            try_stack: Vec::new(),
            next_try_id: 0,
            in_finally: 0,
        }
    }

    /// ループを開く。`entry_base` は [`LoopCtx::entry_base`]。
    pub(super) fn push_loop(&mut self, continue_target: u32, entry_base: Option<u16>) {
        self.loops.push(LoopCtx { continue_target, break_jumps: Vec::new(), try_len: self.try_stack.len(), entry_base });
    }

    /// ブロック式を開く（`stmt_base` は本体の深さにしてから呼ぶ）。
    pub(super) fn push_block(&mut self, result_slot: u16, yield_slot: Option<u16>, return_type: Option<u32>) {
        self.block_ctxs.push(BlockCtx {
            result_slot,
            end_jumps: Vec::new(),
            yield_slot,
            return_type,
            try_len: self.try_stack.len(),
            entry_depth: self.stmt_base,
            loops: self.loops.len(),
        });
    }

    /// 今の文の深さに `extra` 個積んだ深さを、次の式へ伝える（#34）。
    pub(super) fn expect_above_stmt(&mut self, extra: u16) {
        self.pending = self.stmt_base.map(|d| d + extra);
    }

    /// 今の文のオペランドの深さを、`loops[..upto]` のいちばん内側のループの入口を基準にして数える（分からなければ `None`）。
    pub(super) fn depth_from_loop(&self, upto: usize) -> Option<u16> {
        let base = self.stmt_base?;
        self.loops[upto.min(self.loops.len())..].iter().try_fold(base, |d, l| Some(d + l.entry_base?))
    }

    // ── `try` ──

    fn push_try(&mut self, kind: TryKind, body: Option<TryBody>) {
        self.try_stack.push(TryEntry { kind, body, loops: self.loops.len(), blocks: self.block_ctxs.len() });
    }

    /// 例外の処理の中（`except` の照合と本体・`finally` の例外の経路）を 1 つ開く。実行時のハンドラのスタックにフラグが 1 つ積まれている
    /// 間なので、抜ける経路は `EndHandling` を出す（#34・known_bugs.md #63）。
    pub(super) fn push_handling(&mut self) {
        self.push_try(TryKind::Handling, None);
    }

    /// `try` の本体を開く。入口のオペランドの深さは `depth`、例外の表の範囲は `at` から始まる。
    pub(super) fn push_try_body(&mut self, kind: TryKind, depth: TryDepth, at: u32) {
        let id = self.next_try_id;
        self.next_try_id += 1;
        self.push_try(kind, Some(TryBody { id, depth, open_at: Some(at), ranges: Vec::new() }));
    }

    /// `try_stack[from..]` の本体の範囲を今の位置で閉じて例外の表に書く（landing pad は後で [`Self::finish_try_ranges`] が書く）。
    pub(super) fn close_try_segments(&mut self, from: usize, out: &mut CodeBuilder) {
        let here = out.here();
        for body in self.try_stack[from..].iter_mut().rev().filter_map(|t| t.body.as_mut()) {
            let Some(start) = body.open_at.take() else { continue };
            if start < here {
                body.ranges.push(out.chunk.try_ranges.len());
                out.chunk.try_ranges.push(TryRange {
                    start,
                    end: here,
                    handler: u32::MAX,
                    depth: body.depth,
                    id: body.id,
                    body_last: body.id,
                });
            }
        }
    }

    /// `try_stack[from..]` の閉じた範囲を `at` から開き直す。
    pub(super) fn reopen_try_segments(&mut self, from: usize, at: u32) {
        for body in self.try_stack[from..].iter_mut().filter_map(|t| t.body.as_mut()) {
            body.open_at.get_or_insert(at);
        }
    }

    /// いちばん内側の `try` の本体を閉じて降ろす。範囲に、本体の中の `try` の番号の最大を書く。
    /// 戻り値の範囲の記録に [`Self::finish_try_ranges`] で landing pad を書くこと。
    pub(super) fn close_try_body(&mut self, out: &mut CodeBuilder) -> TryBody {
        self.close_try_segments(self.try_stack.len() - 1, out);
        let body = self.try_stack.pop().and_then(|t| t.body).expect("the innermost try is a body");
        // ⚠ ここで決める（この後に出す `finally` のコピーの中の `try` は本体の外）
        let body_last = self.next_try_id - 1;
        for &k in &body.ranges {
            out.chunk.try_ranges[k].body_last = body_last;
        }
        if let TryDepth::Slot(_) = body.depth {
            out.free_temp();
        }
        body
    }

    /// `try` の本体の範囲に landing pad の位置（今の位置）を書く。
    pub(super) fn finish_try_ranges(body: &TryBody, out: &mut CodeBuilder) {
        let land = out.here();
        for &k in &body.ranges {
            out.chunk.try_ranges[k].handler = land;
        }
    }

    /// `try_stack[i]` と、それより内側の `try`・ループ・ブロック式を隠す（`finally` の複製をコンパイルする間）。
    ///
    /// - 複製中は「巻き戻し済みの try」を見せない（同じ finally を二重に出さない）。外側の try は残るので、複製の中の `break` は
    ///   **外側の finally を走らせてから**跳ぶ。
    /// - `try` より内側のループ・ブロック式も見せない: `finally` の中の `break` / `continue` / `block_return` は、`try` を囲む
    ///   ものに効く（known_bugs.md #64）。オペランドの深さは、隠すループの入口の分を足す。
    pub(super) fn hide_from(&mut self, i: usize) -> Hidden {
        let tries = self.try_stack.split_off(i);
        let (loops, blocks) = (tries[0].loops, tries[0].blocks);
        let outer_base = self.depth_from_loop(loops);
        Hidden {
            stmt_base: std::mem::replace(&mut self.stmt_base, outer_base),
            loops: self.loops.split_off(loops),
            blocks: self.block_ctxs.split_off(blocks),
            tries,
        }
    }

    /// [`Self::hide_from`] で隠したものを戻す。
    pub(super) fn restore(&mut self, hidden: Hidden) {
        self.block_ctxs.extend(hidden.blocks);
        self.loops.extend(hidden.loops);
        self.stmt_base = hidden.stmt_base;
        self.try_stack.extend(hidden.tries);
    }
}
