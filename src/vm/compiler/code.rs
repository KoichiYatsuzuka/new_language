// vm/compiler/code.rs — **命令列の組み立て**（[`CodeBuilder`]）。
//
// 組み立て中の `Chunk` と、一時のスロットの数・行テーブルの予約を持つ。名前がどこに置かれているか（`names.rs`）も、
// ループや `try` の入れ子（`flow.rs`）も知らない: 「この命令を足す・この定数を足す・ここへ飛ぶ」だけを受け持つ。

use crate::ast::{AttrCache, SlotCache, Stmt};
use crate::interpreter::Value;
use crate::token::Span;
use crate::vm::chunk::{Chunk, KwCall};
use crate::vm::op::{Op, Operand};

use super::diag::bail;
use super::ChunkMeta;

/// 組み立て中の `Chunk`（`Compiler` の部品）。
pub(super) struct CodeBuilder {
    /// **組み立て中の `Chunk` そのもの**（#66）。`code` / `consts` / `names` / `spans` /
    /// `stmt_spans` / `n_locals` / `n_cells` / 各副表 …… ＝ **成果オブジェクトになるフィールドは全部ここ**。
    ///
    /// ⚠ **`Chunk` にフィールドを足すときここは何もしなくてよい**（`Default` が埋める）。
    /// ⚠ 入口ごとに違う 4 つ（`local_names` / `n_params` / `captured_slots` /
    /// `captured_cells`）だけは [`ChunkMeta`] が持ち、`into_chunk` が最後に埋める。
    /// **コンパイル中にこの 4 つを読んではいけない**（空のままなので）。
    pub(super) chunk: Chunk,
    /// 「次に emit する op が文の先頭」を表す予約（#1）。`compile_stmt` が設定し `emit` が消費する。
    /// 文の先頭 op は `compile_stmt` の中で任意の深さから emit されるので、位置ではなく予約で持つ。
    pub(super) pending_stmt: Option<u32>,
    /// 名前付き slot 数（パラメータ + 全ローカル宣言）。temp slot はこの上に積む。
    named_locals: u16,
    /// 現在使用中の temp slot 数（match サブジェクト等のスタック規律の一時領域）。
    temps_in_use: u16,
}

impl CodeBuilder {
    pub(super) fn new(named_locals: u16, n_cells: usize) -> Self {
        CodeBuilder {
            chunk: Chunk { n_locals: named_locals as usize, n_cells, ..Chunk::default() },
            pending_stmt: None,
            named_locals,
            temps_in_use: 0,
        }
    }

    // ── 命令 ──

    #[inline]
    pub(super) fn emit(&mut self, op: Op) -> usize {
        self.chunk.code.push(op);
        // 行テーブルを code と 1:1 に保つ（#1）。`compile_stmt` が予約していれば
        // **この op が文の先頭**なので、そこに文の位置を記録する。
        self.chunk.stmt_spans
            .push(self.pending_stmt.take().unwrap_or(crate::vm::chunk::NOT_STMT));
        self.chunk.code.len() - 1
    }

    /// バックパッチ用: 直後に置く命令の index を現在位置として返す。
    #[inline]
    pub(super) fn here(&self) -> u32 {
        self.chunk.code.len() as u32
    }

    pub(super) fn patch_jump(&mut self, at: usize, target: u32) {
        self.chunk.code[at] = match &self.chunk.code[at] {
            Op::Jump(_) => Op::Jump(target),
            Op::JumpIfFalse(_) => Op::JumpIfFalse(target),
            Op::JumpIfFalseOrPop(_) => Op::JumpIfFalseOrPop(target),
            Op::JumpIfTrueOrPop(_) => Op::JumpIfTrueOrPop(target),
            _ => unreachable!("patch_jump on non-jump op"),
        };
    }

    /// `jumps` の飛び先を全部、今の位置にする。
    pub(super) fn patch_jumps_here(&mut self, jumps: Vec<usize>) {
        let here = self.here();
        for j in jumps {
            self.patch_jump(j, here);
        }
    }

    /// 次に emit する op を「文の先頭」として予約する（#1・行テーブル）。
    ///
    /// ツリーウォークは `exec()` の冒頭で**すべての文**について `should_pause_at` を呼ぶので、
    /// VM も**すべての文**の先頭を記録しないと停止位置が食い違う。
    /// 位置情報を持たない種類の文（`if`/`while`/`return` 等）は `STMT_NO_SPAN` を記録し、
    /// 表示スパンは `best_span_for` のフォールバック（`DebugState::last_span`）に委ねる。
    pub(super) fn mark_stmt_start(&mut self, stmt: &Stmt) {
        let idx = match crate::interpreter::debugger::stmt_span_of(stmt) {
            Some(span) => self.add_span(&span),
            None => crate::vm::chunk::STMT_NO_SPAN,
        };
        self.pending_stmt = Some(idx);
    }

    // ── 一時のスロット ──

    /// スタック規律の一時 slot を確保する（match サブジェクト等）。名前付き slot の上に積む。
    /// `free_temp` と対で使う。フレーム総 slot 数（`n_locals`）を必要に応じて拡張する。
    pub(super) fn alloc_temp(&mut self) -> Option<u16> {
        let Some(slot) = self.named_locals.checked_add(self.temps_in_use) else {
            bail("temp-slot-overflow", None);
            return None;
        };
        self.temps_in_use = self.temps_in_use.checked_add(1)?;
        let total = self.named_locals as usize + self.temps_in_use as usize;
        if total > self.chunk.n_locals {
            self.chunk.n_locals = total;
        }
        Some(slot)
    }

    pub(super) fn free_temp(&mut self) {
        self.temps_in_use -= 1;
    }

    // ── 副表 ──

    pub(super) fn add_const(&mut self, v: Value) -> u32 {
        let idx = self.chunk.consts.len() as u32;
        self.chunk.consts.push(v);
        idx
    }

    /// 定数を足して積む。
    pub(super) fn emit_const(&mut self, v: Value) {
        let c = self.add_const(v);
        self.emit(Op::Const(c));
    }

    pub(super) fn add_name(&mut self, name: &str) -> u32 {
        let idx = self.chunk.names.len() as u32;
        self.chunk.names.push(name.to_string());
        self.chunk.attr_caches.push(AttrCache::default());
        self.chunk.ns_fns.push(Default::default());
        self.chunk.method_fns.push(Default::default());
        idx
    }

    pub(super) fn add_span(&mut self, span: &Span) -> u32 {
        let idx = self.chunk.spans.len() as u32;
        self.chunk.spans.push(span.clone());
        idx
    }

    /// ブロック式の `->T` アノテーションを名前プールへ入れて index を返す（#35）。
    /// 注釈が無ければ `None`（＝実行時検査を出さない＝ツリーウォークと同じ）。
    pub(super) fn add_return_type(&mut self, return_type: &Option<String>) -> Option<u32> {
        return_type.as_ref().map(|t| self.add_name(t))
    }

    /// 大域の名前の索引キャッシュを 1 枠足す。
    ///
    /// ⚠ 枠は共有しない（emit 1 回につき 1 枠）。op ごとに焼く index の意味が違う（`Op::StoreGlobal` 参照）。
    pub(super) fn add_global_cache(&mut self) -> u32 {
        let ci = self.chunk.global_caches.len() as u32;
        self.chunk.global_caches.push(SlotCache::default());
        ci
    }

    /// グローバル参照表へ 1 件積んで index を返す（#70）。
    ///
    /// ⚠ **同じ名前でも毎回 1 枠取る**（`emit_load_global` の索引キャッシュと同じ方針）。
    /// 枠を共有すると、別の使用地点のキャッシュの当たり外れが混ざる。
    pub(super) fn add_global_ref(&mut self, name: &str) -> u32 {
        let ni = self.add_name(name);
        let gi = self.chunk.global_refs.len() as u32;
        self.chunk.global_refs.push((ni, SlotCache::default()));
        gi
    }

    /// 名前付き引数の呼び出し 1 件を副表へ積んで index を返す（#27-c）。
    pub(super) fn add_kw_call(
        &mut self,
        argc: usize,
        mut_mask: u32,
        name_idx: u32,
        span_idx: u32,
        node_id: u32,
        arg_names: Vec<Option<String>>,
    ) -> Option<u32> {
        let i = u32::try_from(self.chunk.kw_calls.len()).ok()?;
        self.chunk.kw_calls.push(KwCall {
            argc: u16::try_from(argc).ok()?,
            mut_mask,
            name_idx,
            span_idx,
            node_id,
            arg_names,
            plan: Default::default(),
        });
        Some(i)
    }

    // ── よく出る組 ──

    /// `LoadGlobal`（読みのキャッシュを 1 つ足す）を作る（出さない）。
    pub(super) fn load_global_op(&mut self, name: &str) -> Op {
        let ni = self.add_name(name);
        Op::LoadGlobal(ni, self.add_global_cache())
    }

    /// `LoadGlobal` を index キャッシュ付きで emit する（#11）。name プールとキャッシュ枠を確保。
    pub(super) fn emit_load_global(&mut self, name: &str) {
        let op = self.load_global_op(name);
        self.emit(op);
    }

    /// `Op::LoadName`（名前で引く読み）を emit する。
    pub(super) fn emit_load_name(&mut self, name: &str) {
        let ni = self.add_name(name);
        self.emit(Op::LoadName(ni));
    }

    /// 実行したら必ず `message` で失敗する命令を出す。
    ///
    /// ⚠ **必ず失敗する文・式は bail せずこれを使う**（#34）。bail すると `VmForceError` になり、本来のエラー文言が消える。
    pub(super) fn emit_fail(&mut self, message: &str) {
        let n = self.add_name(message);
        self.emit(Op::Fail(n));
    }

    /// 見えていない名前 `name` の読み書き。最上位（スコープを積むツリーウォーク）と同じ文言で落とす。
    pub(super) fn emit_unbound_local(&mut self, name: &str) {
        self.emit_fail(&format!("NameError: '{name}' is not defined"));
    }

    /// `x is T` / `x is not T` を出す（結果の真偽値を積む）。`at` は値の場所。
    pub(super) fn emit_type_test(&mut self, at: Operand, type_name: &str, negated: bool) {
        let name = self.add_name(type_name);
        let idx = self.chunk.type_tests.len() as u32;
        self.chunk.type_tests.push(crate::interpreter::ops::type_test::TypeTest::new(name, negated));
        self.emit(Op::IsType(at, idx));
    }

    // ── 仕上げ ──

    /// 覗き穴最適化を掛けてから `Chunk` に固める（#52）。**通常の入口はすべてこちら**。
    ///
    /// 覗き穴最適化（#2a）は、コード生成を「素直に出す」ままに保ちつつ構造的に出る無駄
    /// （`else` 無し `if` の次命令への `Jump` 等）を回収する。意味論は不変。
    ///
    /// ⚠ **`peephole::optimize_with` の呼び出しはこの 1 箇所**にしてある。
    pub(super) fn finish(mut self, meta: ChunkMeta) -> Chunk {
        crate::vm::peephole::optimize_with(
            &mut self.chunk.code,
            &mut self.chunk.stmt_spans,
            &mut [&mut self.chunk.implicit_for_targets, &mut self.chunk.bare_stmt_starts],
            &mut self.chunk.try_ranges,
        );
        self.into_chunk(meta)
    }

    /// `Chunk` を組み立てるだけ（**覗き穴最適化を掛けない**）。
    ///
    /// ⚠ 掛けないのは `compile_debug` だけ — #52 以前からそうで、**この差を消すのは
    /// 挙動の変更**（デバッガ REPL の 1 文に最適化を新たに通すこと）になるので保存した。
    /// 通したいなら独立したタスクとして A/B と golden 比較つきで判断すること。
    pub(super) fn into_chunk(self, meta: ChunkMeta) -> Chunk {
        #[cfg_attr(not(debug_assertions), allow(unused_mut))]
        let mut chunk = Chunk {
            local_names: meta.local_names,
            n_params: meta.n_params,
            captured_slots: meta.captured_slots,
            captured_cells: meta.captured_cells,
            ..self.chunk
        };
        // ⚠ 出来上がった Chunk の記憶域索引を検査する（#86）。**release では消える**。
        #[cfg(debug_assertions)]
        verify_storage_indices(&mut chunk);
        chunk
    }
}

/// **Chunk の記憶域索引の事後条件**をデバッグビルドで検査する（#86）。
///
/// ⚠⚠ 採番のずれには 2 つの壊れ方がある:
/// ① **別の変数を読む**（番号は範囲内だが指す先が違う）… `NameScopes::local_slot` が
///    コンパイル時にリゾルバと突き合わせて捕まえる。
/// ② **範囲外を読む**（`static` を飛ばして実際に起きた）… こちらがそれ。
///    `Resolution` を経由しない経路（`slot_of` / `alloc_temp` / 融合 op）も通るので、
///    **Chunk が出来上がった時点で全命令を見る**のが唯一の網になる。
///
/// ⚠ `local_names` は**名前付き slot だけ**の表で、`alloc_temp` が伸ばした `n_locals` より
/// 短い（temp は名前を持たない）。⇒ 等しさではなく `<=` を検査する。
#[cfg(debug_assertions)]
fn verify_storage_indices(chunk: &mut Chunk) {
    let (n_locals, n_cells, named) = (chunk.n_locals, chunk.n_cells, chunk.local_names.len());
    debug_assert!(named <= n_locals, "デバッグ名テーブルがフレームより長い: local_names={named} n_locals={n_locals}");
    debug_assert!(chunk.n_params <= named, "パラメータ数が名前表を超えた: n_params={} local_names={named}", chunk.n_params);
    for (ip, op) in chunk.code.iter_mut().enumerate() {
        let used = crate::vm::operands::operands(op);
        let (locals, cell) = (used.locals, used.cell);
        for s in locals.into_iter().flatten() {
            debug_assert!(
                (s as usize) < n_locals,
                "ローカル slot が範囲外: ip={ip} op={op:?} slot={s} n_locals={n_locals} \
(プランの「採番はリゾルバと同順・同数」。`collect_nested_decls` の採番と `alloc_temp` を見ること)",
            );
        }
        if let Some(c) = cell {
            debug_assert!((c as usize) < n_cells, "セル索引が範囲外: ip={ip} op={op:?} cell={c} n_cells={n_cells}");
        }
    }
}
