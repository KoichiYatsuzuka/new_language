// llvm_codegen/coll_inline.rs — `list` の中身をコールバックなしで読み書きする生成コード（object_memory_plan.md 3-3）。
//
// `list[float]` / `list[int]` の数の並びは、塊の中の位置が決めてある（`value::list_block`: 管理用の語・種類の札・領域の番地・
// 長さ・容量）。生成コードはその位置を読んで、確かめが通れば自分で読み書きし、通らなければ今までのコールバックへ回す。
//
// - [`GenCtx::emit_inline_list_push_num`]: 欄の `list` への `append(<数>)` を、容量の内ならその場で書く（3-3 の ⅰ）
//
// ⚠ 書いてよいのは、管理用の語に借用の印も共有中の印も無く（`list_block::BUSY_MIN` 未満）、札が値の種類と同じで、このスレッドに
//   誤りが積まれていないときだけ（コールバック `ar_list_push_num_at` が積まれた誤りで何もしないのと同じにする）。

use super::{GenCtx, CB_LIST_PUSH_NUM_AT};

/// 生成コードが `list` の中身を読み書きする関数（`fn_defs` が使うものだけ）。
///
/// - `@_ar_list_push_num(ptr slot, i64 bits, i64 tag, ptr pf) -> i1`: 欄の番地 `slot`（空なら偽）の `list` が札 `tag` の数の並びで、
///   書けて（借用・共有中の印が無い）、容量の内で、誤りの印 `pf` が立っていなければ、`bits` を末尾に書いて真。ほかは何もせず偽
///
/// 例: `module.push_str(&coll_helpers(&ctx.fn_defs));`
pub(super) fn coll_helpers(fn_defs: &str) -> String {
    use crate::interpreter::value::list_block::{BUSY_MIN, CAP, LEN, PTR, TAG, WORD};
    let mut out = String::new();
    if fn_defs.contains("@_ar_list_push_num(") {
        out.push_str(&format!(
            "\ndefine internal i1 @_ar_list_push_num(ptr %slot, i64 %bits, i64 %tag, ptr %pf) alwaysinline {{
entry:
  %nul = icmp eq ptr %slot, null
  br i1 %nul, label %no, label %blk
blk:
  %b = load ptr, ptr %slot, align 8
  %wp = getelementptr inbounds i8, ptr %b, i64 {WORD}
  %w = load i64, ptr %wp, align 8
  %busy = icmp uge i64 %w, {BUSY_MIN}
  %tp = getelementptr inbounds i8, ptr %b, i64 {TAG}
  %t = load i64, ptr %tp, align 8
  %other = icmp ne i64 %t, %tag
  %bad = or i1 %busy, %other
  br i1 %bad, label %no, label %room
room:
  %lp = getelementptr inbounds i8, ptr %b, i64 {LEN}
  %len = load i64, ptr %lp, align 8
  %cp = getelementptr inbounds i8, ptr %b, i64 {CAP}
  %cap = load i64, ptr %cp, align 8
  %full = icmp uge i64 %len, %cap
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %pend = icmp ne i32 %pv, 0
  %stop = or i1 %full, %pend
  br i1 %stop, label %no, label %put
put:
  %dp = getelementptr inbounds i8, ptr %b, i64 {PTR}
  %data = load ptr, ptr %dp, align 8
  %ep = getelementptr inbounds i64, ptr %data, i64 %len
  store i64 %bits, ptr %ep, align 8
  %len1 = add i64 %len, 1
  store i64 %len1, ptr %lp, align 8
  ret i1 true
no:
  ret i1 false
}}
"
        ));
    }
    out
}

impl GenCtx<'_> {
    /// 欄の番地 `slot`（空なら今までの道）の `list` へ数 `bits`（`i64` のビット・`float` なら `bitcast` 済み）を足す。
    /// `float_kind` は値が `float` か（偽なら `int`）。容量の内で書けるならその場で書き（[`coll_helpers`] の `@_ar_list_push_num`）、
    /// 書けなければ `CB_LIST_PUSH_NUM_AT`（`slot` が空なら `list_h` のハンドルで追加する）。
    ///
    /// 例: `self.emit_inline_list_push_num(&a, &lh, &bits, true)`（`x.trail.append(e)`・`e: float`）
    pub(super) fn emit_inline_list_push_num(&mut self, slot: &str, list_h: &str, bits: &str, float_kind: bool) {
        use crate::interpreter::value::{LIST_TAG_F64, LIST_TAG_I64};
        let tag = if float_kind { LIST_TAG_F64 } else { LIST_TAG_I64 };
        let pf = self.pending_flag_ptr();
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = call i1 @_ar_list_push_num(ptr {slot}, i64 {bits}, i64 {tag}, ptr {pf})"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        self.call_cb(CB_LIST_PUSH_NUM_AT, &[
            format!("ptr {slot}"),
            format!("i64 {list_h}"),
            format!("i64 {bits}"),
            format!("i32 {}", i32::from(float_kind)),
        ]);
        self.br(&b_done);
        self.start_block(&b_done);
    }
}
