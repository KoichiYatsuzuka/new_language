// text_ops.rs — 実行時の表の文字列の操作を機械語にした内部の関数（object_memory_plan.md D-24・3-22）
//
// 表を無くす方向（利用者の決定 2026-12-12）で、実行時の表のコールバックが Rust で行っていた操作を、モジュールの中の IR の関数に
// 移す。コールバックは、IR で扱わない形（数の部分が `float`・ハンドルの部分など）の残りの経路としてだけ呼ぶ。
//
// - [`text_helpers`]: 本体が使う内部の関数の定義（使ったものだけ）
//   - `@_ar_concat_into(ptr 領域, ptr 部分の配列, i32 数)`: 連結を `str` の領域へ書く（`ar_str_concat_into` と同じ結果・3-22 の ⅰ）
//   - `@_ar_concat_write(ptr 先, ptr 部分の配列, i64 始め, i64 数)`: 部分の中身を先へ続けて書く
//   - `@_ar_int_write(ptr 先, i64 数) -> i64`: `str(数)` の文字を先へ書き、書いた長さを返す
//   - `@_ar_int_of_text(ptr 中身, i64 長さ) -> i64`: `int(<str>)`（`ar_int_of_text` と同じ結果・3-22 の ⅲ）
//   - `@_ar_text_new(i64 入る長さ) -> ptr`: 空の `str` のボックス（参照カウント 1・書いた長さ 0）を exe の確保の関数で作る（3-23 の ⅰ）
//   - `@_ar_text_drop(ptr ボックス)`: 高速パスで減らせなかった `str` のボックスの参照を手放す（最後の参照なら exe の解放の関数で放す・3-23 の ⅰ）
// - [`GenCtx::call_concat_into`]: 連結の呼び出しを出す（ハンドルの部分があれば今までのコールバック `CB_STR_CONCAT_INTO_H`）
// - [`GenCtx::call_int_of_text`]: `int(<str>)` の呼び出しを出す

use super::{cb_gep, GenCtx, CB_INT_OF_TEXT, CB_OBJ_RC_SLOW, CB_STR_CONCAT_INTO, CB_STR_CONCAT_INTO_H, CB_TEXT_ALLOC};
use crate::interpreter::value::owned_addr::HeapKind;

impl<'a> GenCtx<'a> {
    /// 領域 `slot` へ部分の配列 `arr`（`ptr ..` の引数・`n` 個・[`Self::spill_text_parts`]）の連結を書く呼び出しを出す。ハンドルの部分が
    /// あれば（`has_handles`）今までのコールバック、無ければ `@_ar_concat_into`（[`text_helpers`]）。呼ぶ側から見た扱い（typed の変種・
    /// ポインタで呼ぶ変種を作れないこと・`try` の中の確かめ）は `CB_STR_CONCAT_INTO` のコールバックと同じ。
    ///
    /// 例: `s += "#" + str(i)` は `call void @_ar_concat_into(ptr %s, ptr %_text3, i32 3)`
    pub(super) fn call_concat_into(&mut self, slot: &str, arr: &str, n: usize, has_handles: bool) {
        let args = [format!("ptr {slot}"), arr.to_string(), format!("i32 {n}")];
        if has_handles {
            self.call_cb(CB_STR_CONCAT_INTO_H, &args);
            return;
        }
        self.note_cb_use(CB_STR_CONCAT_INTO);
        self.ec(&format!("call void @_ar_concat_into({})", args.join(", ")));
        self.check_in_try(CB_STR_CONCAT_INTO);
    }

    /// `int(<str>)`（中身のポインタ `p` と長さ `len` の `i64` のレジスタ・`str_views.rs` の見るだけの値）の呼び出しを出し、結果のレジスタを返す。
    /// 呼ぶ側から見た扱いは `CB_INT_OF_TEXT` のコールバックと同じ（エラーを積みうる・アリーナに積まない）。
    ///
    /// 例: `int(s)` は `%r = call i64 @_ar_int_of_text(ptr %d, i64 %n)`
    pub(super) fn call_int_of_text(&mut self, p: &str, len: &str) -> String {
        self.note_cb_use(CB_INT_OF_TEXT);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = call i64 @_ar_int_of_text(ptr {p}, i64 {len})"));
        self.check_in_try(CB_INT_OF_TEXT);
        r
    }
}

/// 実行時の表のエントリ `field` のポインタを `reg` に引く 2 行（`%rt` を使う関数の中で使う）。
fn rt_field(reg: &str, field: usize) -> String {
    let (table_ty, _, idx) = cb_gep(field);
    format!("  {reg}a = getelementptr inbounds {table_ty}, ptr %rt, i32 0, i32 {idx}\n  {reg} = load ptr, ptr {reg}a\n")
}

/// 本体 `fn_defs` が使う、文字列の操作の内部の関数の定義（使わなければ空）。`@_ar_int_len`（`len_variant::len_helpers`）を使うので、
/// 呼ぶ側はこの文字列も含めて `len_helpers` に渡すこと。
pub(super) fn text_helpers(fn_defs: &str) -> String {
    let mut out = concat_helpers(fn_defs);
    if fn_defs.contains("@_ar_int_of_text(") {
        out.push_str(&int_of_text_helper());
    }
    // `str * int`（3-24 の ⅹⅹⅱ・`text_repeat.rs`）: `@_ar_text_new` を使う
    out.push_str(&super::text_repeat::repeat_helper(fn_defs));
    let used = format!("{fn_defs}{out}");
    if used.contains("@_ar_text_new(") {
        out.push_str(&text_new_helper());
    }
    if used.contains("@_ar_text_drop(") {
        out.push_str(&text_drop_helper());
    }
    out
}

/// `@_ar_text_new`（中身が `cap` バイト入る空の `str` のボックス・参照カウント 1・書いた長さ 0。`SharedText::alloc_box` と同じボックス）の定義。
/// 確保は `ar_init_runtime` が写した exe の確保の関数（`@_rt_malloc`・mimalloc の `mi_malloc`・object_memory_plan.md D-25・3-23 の ⅰ）を
/// 直接呼ぶ。関数が空（放したブロックにフラグを書くビルド）か確保できなければ、実行時の表の `CB_TEXT_ALLOC`（数える・確保できなければ止まる）。
/// ⚠ `cap` は 4 GiB 未満（呼ぶ側が確かめる）。
fn text_new_helper() -> String {
    use crate::shared_text::{TEXT_CAPACITY_OFFSET, TEXT_DATA_OFFSET, TEXT_USED_OFFSET};
    let alloc = rt_field("%af", CB_TEXT_ALLOC);
    format!(
        "
; 空の `str` のボックスを exe の確保の関数で作る（object_memory_plan.md 3-23 の ⅰ）
define internal ptr @_ar_text_new(i64 %cap) {{
entry:
  %m = load ptr, ptr @_rt_malloc, align 8
  %nom = icmp eq ptr %m, null
  br i1 %nom, label %table, label %heap
heap:
  %sz = add i64 %cap, {TEXT_DATA_OFFSET}
  %p = call ptr %m(i64 %sz)
  %pnull = icmp eq ptr %p, null
  br i1 %pnull, label %table, label %init
init:
  store i64 1, ptr %p, align 8
  %up = getelementptr inbounds i8, ptr %p, i64 {TEXT_USED_OFFSET}
  store i32 0, ptr %up, align 4
  %cp = getelementptr inbounds i8, ptr %p, i64 {TEXT_CAPACITY_OFFSET}
  %c32 = trunc i64 %cap to i32
  store i32 %c32, ptr %cp, align 4
  ret ptr %p
table:
  %rt = load ptr, ptr @RT
{alloc}  %q = call ptr %af(i64 %cap)
  ret ptr %q
}}
"
    )
}

/// `@_ar_text_drop`（`str` のボックス `b` の参照を 1 つ手放す・`GenCtx::emit_rc` の高速パスで減らせなかったとき）の定義。最後の参照
/// （管理用の 8 バイトが 1: 共有中の bit が無い）なら exe の解放の関数（`@_rt_free`・`mi_free`・3-23 の ⅰ）で放す。ほか（共有中・放したオブジェクトのフラグ・
/// 関数が空のビルド）は実行時の表の `CB_OBJ_RC_SLOW`（Rust の参照と同じ規則）。
fn text_drop_helper() -> String {
    debug_assert_eq!(HeapKind::Str.rc_mask(), u64::MAX, "a string's reference count word has no other bits");
    let rc = rt_field("%rf", CB_OBJ_RC_SLOW);
    let str_kind = HeapKind::Str.code();
    format!(
        "
; `str` のボックスの参照を手放す（最後の参照なら exe の解放の関数で放す・object_memory_plan.md 3-23 の ⅰ）
define internal void @_ar_text_drop(ptr %b) {{
entry:
  %w = load atomic i64, ptr %b monotonic, align 8
  %last = icmp eq i64 %w, 1
  %f = load ptr, ptr @_rt_free, align 8
  %hasf = icmp ne ptr %f, null
  %can = and i1 %last, %hasf
  br i1 %can, label %free, label %table
free:
  call void %f(ptr %b)
  ret void
table:
  %rt = load ptr, ptr @RT
{rc}  call void %rf(ptr %b, i32 {str_kind}, i32 -1)
  ret void
}}
"
    )
}

/// 連結の関数（`@_ar_concat_into` とそれが使うもの）の定義。使わなければ空。
///
/// タスクの数は `ar_init_runtime` が写したポインタ（`@_rt_live_tasks`・3-22 の ⅱ）から読む。
///
/// `@_ar_concat_into` の規則（`ar_str_concat_into` / `SharedText::join_as` と同じ・3-13 の ⅴ）:
/// - エラーが積まれていれば何もしない
/// - 部分の種類は 1（定数のポインタと長さ）・2（`int`）・4（`str` のスロット・領域のポインタ）だけを扱う。ほか（0 ハンドル・3 `float`）と空のボックスはコールバック
/// - 先頭が領域そのもの（`s += ..`）なら: 足す長さ 0 は何もしない。ボックスを指す値が領域だけ（参照カウント 1・共有中でない）で、タスクが無く、
///   余白が足りれば、ボックスを伸ばして書き足す
/// - ほか: 先頭が `str` なら、足す長さ 0 はそのボックスを共有し、ほかは書き足しの余白を持つボックス（`roomy_capacity`）、先頭が `str` でなければ
///   ちょうどのボックス（`@_ar_text_new`）に書き、領域の前の値を手放す（最後の参照なら `@_ar_text_drop` が放す）
fn concat_helpers(fn_defs: &str) -> String {
    use crate::shared_text::{TEXT_CAPACITY_OFFSET, TEXT_DATA_OFFSET, TEXT_HEAD_OFFSET, TEXT_USED_OFFSET};
    if !fn_defs.contains("@_ar_concat_into(") {
        return String::new();
    }
    let head = TEXT_DATA_OFFSET; // ボックスの頭の大きさ（中身は頭の直後）
    let limit = HeapKind::Str.rc_limit();
    debug_assert_eq!(HeapKind::Str.rc_mask(), u64::MAX, "a string's reference count word has no other bits");
    let str_kind = HeapKind::Str.code();
    let max_capacity = u32::MAX;
    let rc_share = rt_field("%rsf", CB_OBJ_RC_SLOW);
    let slow = rt_field("%slf", CB_STR_CONCAT_INTO);
    format!(
        "
declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)
declare i64 @llvm.ctlz.i64(i64, i1)

; `str(v)` の文字を `dst` へ書き、長さを返す（object_memory_plan.md 3-22 の ⅰ）
define internal i64 @_ar_int_write(ptr %dst, i64 %v) {{
entry:
  %len = call i64 @_ar_int_len(i64 %v)
  %neg = icmp slt i64 %v, 0
  %m = sub i64 0, %v
  %u = select i1 %neg, i64 %m, i64 %v
  %end = getelementptr i8, ptr %dst, i64 %len
  br label %loop
loop:
  %x = phi i64 [ %u, %entry ], [ %q, %loop ]
  %p = phi ptr [ %end, %entry ], [ %p1, %loop ]
  %p1 = getelementptr i8, ptr %p, i64 -1
  %q = udiv i64 %x, 10
  %q10 = mul i64 %q, 10
  %r = sub i64 %x, %q10
  %r8 = trunc i64 %r to i8
  %c = add i8 %r8, 48
  store i8 %c, ptr %p1, align 1
  %more = icmp ne i64 %q, 0
  br i1 %more, label %loop, label %sign
sign:
  br i1 %neg, label %minus, label %out
minus:
  store i8 45, ptr %dst, align 1
  br label %out
out:
  ret i64 %len
}}

; 部分 [from, n) の中身を `dst0` から続けて書く（種類は 1 / 2 / 4 だけ・`@_ar_concat_into` が確かめた）
define internal void @_ar_concat_write(ptr %dst0, ptr %parts, i64 %from, i64 %n) {{
entry:
  br label %loop
loop:
  %i = phi i64 [ %from, %entry ], [ %i1, %next ]
  %dst = phi ptr [ %dst0, %entry ], [ %dst1, %next ]
  %more = icmp slt i64 %i, %n
  br i1 %more, label %part, label %end
part:
  %kp = getelementptr inbounds {{ i64, i64, i64 }}, ptr %parts, i64 %i, i32 0
  %k = load i64, ptr %kp, align 8
  %ap = getelementptr inbounds {{ i64, i64, i64 }}, ptr %parts, i64 %i, i32 1
  %a = load i64, ptr %ap, align 8
  %bp = getelementptr inbounds {{ i64, i64, i64 }}, ptr %parts, i64 %i, i32 2
  %b = load i64, ptr %bp, align 8
  switch i64 %k, label %w_text [ i64 1, label %w_lit
                                 i64 2, label %w_int ]
w_lit:
  %lp = inttoptr i64 %a to ptr
  call void @llvm.memcpy.p0.p0.i64(ptr %dst, ptr %lp, i64 %b, i1 false)
  br label %next
w_int:
  %il = call i64 @_ar_int_write(ptr %dst, i64 %a)
  br label %next
w_text:
  %tp = inttoptr i64 %a to ptr
  %thp = getelementptr inbounds i8, ptr %tp, i64 {TEXT_HEAD_OFFSET}
  %tb = load ptr, ptr %thp, align 8
  %tup = getelementptr inbounds i8, ptr %tb, i64 {TEXT_USED_OFFSET}
  %tu32 = load i32, ptr %tup, align 4
  %tu = zext i32 %tu32 to i64
  %td = getelementptr inbounds i8, ptr %tb, i64 {TEXT_DATA_OFFSET}
  call void @llvm.memcpy.p0.p0.i64(ptr %dst, ptr %td, i64 %tu, i1 false)
  br label %next
next:
  %w = phi i64 [ %b, %w_lit ], [ %il, %w_int ], [ %tu, %w_text ]
  %dst1 = getelementptr i8, ptr %dst, i64 %w
  %i1 = add i64 %i, 1
  br label %loop
end:
  ret void
}}

; 連結を `str` の領域へ書く（実行時の表の `ar_str_concat_into` を機械語にしたもの・object_memory_plan.md 3-22 の ⅰ）
define internal void @_ar_concat_into(ptr %slot, ptr %parts, i32 %n32) {{
entry:
  %pf = call ptr @_pf_get()
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %perr = icmp ne i32 %pv, 0
  br i1 %perr, label %done, label %start
start:
  %n = sext i32 %n32 to i64
  %slot_i = ptrtoint ptr %slot to i64
  %some = icmp sgt i64 %n, 0
  br i1 %some, label %first, label %count_pre
first:
  %k0p = getelementptr inbounds {{ i64, i64, i64 }}, ptr %parts, i64 0, i32 0
  %k0 = load i64, ptr %k0p, align 8
  %a0p = getelementptr inbounds {{ i64, i64, i64 }}, ptr %parts, i64 0, i32 1
  %a0 = load i64, ptr %a0p, align 8
  %is_t = icmp eq i64 %k0, 4
  %is_self0 = icmp eq i64 %a0, %slot_i
  %is_s = and i1 %is_t, %is_self0
  br label %count_pre
count_pre:
  %head_text = phi i1 [ false, %start ], [ %is_t, %first ]
  %head_self = phi i1 [ false, %start ], [ %is_s, %first ]
  br label %count
count:
  %i = phi i64 [ 0, %count_pre ], [ %i1, %count_next ]
  %tot = phi i64 [ 0, %count_pre ], [ %tot1, %count_next ]
  %more = icmp slt i64 %i, %n
  br i1 %more, label %count_part, label %counted
count_part:
  %kp = getelementptr inbounds {{ i64, i64, i64 }}, ptr %parts, i64 %i, i32 0
  %k = load i64, ptr %kp, align 8
  %ap = getelementptr inbounds {{ i64, i64, i64 }}, ptr %parts, i64 %i, i32 1
  %a = load i64, ptr %ap, align 8
  %bp = getelementptr inbounds {{ i64, i64, i64 }}, ptr %parts, i64 %i, i32 2
  %b = load i64, ptr %bp, align 8
  switch i64 %k, label %slow [ i64 1, label %len_lit
                               i64 2, label %len_int
                               i64 4, label %len_text ]
len_lit:
  br label %count_next
len_int:
  %li = call i64 @_ar_int_len(i64 %a)
  br label %count_next
len_text:
  %tp = inttoptr i64 %a to ptr
  %thp = getelementptr inbounds i8, ptr %tp, i64 {TEXT_HEAD_OFFSET}
  %tb = load ptr, ptr %thp, align 8
  %tnull = icmp eq ptr %tb, null
  br i1 %tnull, label %slow, label %len_text2
len_text2:
  %tup = getelementptr inbounds i8, ptr %tb, i64 {TEXT_USED_OFFSET}
  %tu32 = load i32, ptr %tup, align 4
  %tl = zext i32 %tu32 to i64
  br label %count_next
count_next:
  %pl = phi i64 [ %b, %len_lit ], [ %li, %len_int ], [ %tl, %len_text2 ]
  %tot1 = add i64 %tot, %pl
  %i1 = add i64 %i, 1
  br label %count
counted:
  %rt = load ptr, ptr @RT
  br i1 %head_self, label %grow_chk, label %fresh
grow_chk:
  %hhp = getelementptr inbounds i8, ptr %slot, i64 {TEXT_HEAD_OFFSET}
  %hb = load ptr, ptr %hhp, align 8
  %hup = getelementptr inbounds i8, ptr %hb, i64 {TEXT_USED_OFFSET}
  %hu32 = load i32, ptr %hup, align 4
  %hu = zext i32 %hu32 to i64
  %add = sub i64 %tot, %hu
  %nothing = icmp eq i64 %add, 0
  br i1 %nothing, label %done, label %grow_chk2
grow_chk2:
  %hw = load atomic i64, ptr %hb monotonic, align 8
  %only = icmp eq i64 %hw, 1
  %hcp = getelementptr inbounds i8, ptr %hb, i64 {TEXT_CAPACITY_OFFSET}
  %hc32 = load i32, ptr %hcp, align 4
  %hc = zext i32 %hc32 to i64
  %room = sub i64 %hc, %hu
  %fits = icmp ule i64 %add, %room
  %can = and i1 %only, %fits
  br i1 %can, label %grow_chk3, label %fresh
grow_chk3:
  %ltp = load ptr, ptr @_rt_live_tasks, align 8
  %lt = load atomic i64, ptr %ltp monotonic, align 8
  %nolt = icmp eq i64 %lt, 0
  br i1 %nolt, label %grow, label %fresh
grow:
  %hd = getelementptr inbounds i8, ptr %hb, i64 {TEXT_DATA_OFFSET}
  %gdst = getelementptr inbounds i8, ptr %hd, i64 %hu
  call void @_ar_concat_write(ptr %gdst, ptr %parts, i64 1, i64 %n)
  %gtot = trunc i64 %tot to i32
  store i32 %gtot, ptr %hup, align 4
  br label %done
fresh:
  br i1 %head_text, label %fresh_t, label %alloc
fresh_t:
  %a0q = getelementptr inbounds {{ i64, i64, i64 }}, ptr %parts, i64 0, i32 1
  %a0r = load i64, ptr %a0q, align 8
  %h0p = inttoptr i64 %a0r to ptr
  %h0hp = getelementptr inbounds i8, ptr %h0p, i64 {TEXT_HEAD_OFFSET}
  %h0 = load ptr, ptr %h0hp, align 8
  %h0up = getelementptr inbounds i8, ptr %h0, i64 {TEXT_USED_OFFSET}
  %h0u32 = load i32, ptr %h0up, align 4
  %h0u = zext i32 %h0u32 to i64
  %same = icmp eq i64 %h0u, %tot
  br i1 %same, label %share, label %roomy
share:
  %sw = load atomic i64, ptr %h0 monotonic, align 8
  %sy = sub i64 %sw, 1
  %sfast = icmp ult i64 %sy, {share_lim}
  br i1 %sfast, label %share_fast, label %share_slow
share_fast:
  %sw1 = add i64 %sw, 1
  store atomic i64 %sw1, ptr %h0 monotonic, align 8
  br label %put
share_slow:
{rc_share}  call void %rsf(ptr %h0, i32 {str_kind}, i32 1)
  br label %put
roomy:
  %rt0 = add i64 %tot, {head}
  %lz = call i64 @llvm.ctlz.i64(i64 %rt0, i1 true)
  %lg = sub i64 63, %lz
  %pw = shl i64 1, %lg
  %st0 = lshr i64 %pw, 2
  %stbig = icmp ugt i64 %st0, 16
  %st = select i1 %stbig, i64 %st0, i64 16
  %stm1 = sub i64 %st, 1
  %r1 = add i64 %rt0, %stm1
  %nm = xor i64 %stm1, -1
  %r2 = and i64 %r1, %nm
  %rc = sub i64 %r2, {head}
  br label %alloc
alloc:
  %cap = phi i64 [ %rc, %roomy ], [ %tot, %fresh ]
  %big = icmp ugt i64 %cap, {max_capacity}
  br i1 %big, label %slow, label %alloc2
alloc2:
  %nb = call ptr @_ar_text_new(i64 %cap)
  %nd = getelementptr inbounds i8, ptr %nb, i64 {TEXT_DATA_OFFSET}
  call void @_ar_concat_write(ptr %nd, ptr %parts, i64 0, i64 %n)
  %nup = getelementptr inbounds i8, ptr %nb, i64 {TEXT_USED_OFFSET}
  %ntot = trunc i64 %tot to i32
  store i32 %ntot, ptr %nup, align 4
  br label %put
put:
  %new = phi ptr [ %h0, %share_fast ], [ %h0, %share_slow ], [ %nb, %alloc2 ]
  %php = getelementptr inbounds i8, ptr %slot, i64 {TEXT_HEAD_OFFSET}
  %old = load ptr, ptr %php, align 8
  store ptr %new, ptr %php, align 8
  %onull = icmp eq ptr %old, null
  br i1 %onull, label %done, label %rel
rel:
  %ow = load atomic i64, ptr %old monotonic, align 8
  %oy = sub i64 %ow, 2
  %ofast = icmp ult i64 %oy, {rel_lim}
  br i1 %ofast, label %rel_fast, label %rel_slow
rel_fast:
  %ow1 = sub i64 %ow, 1
  store atomic i64 %ow1, ptr %old monotonic, align 8
  br label %done
rel_slow:
  call void @_ar_text_drop(ptr %old)
  br label %done
slow:
  %rts = load ptr, ptr @RT
{slow}  call void %slf(ptr %slot, ptr %parts, i32 %n32)
  br label %done
done:
  ret void
}}
",
        share_lim = (limit - 1) as i64,
        rel_lim = (limit - 2) as i64,
        slow = slow.replace("ptr %rt,", "ptr %rts,"),
    )
}

/// `@_ar_int_of_text(ptr p, i64 len) -> i64` の定義（object_memory_plan.md 3-22 の ⅲ）: 中身 `[p, p + len)` の前後の ASCII の空白（`\t` `\n`
/// `\v` `\f` `\r` と空白・Rust の `str::trim` のうち 1 バイトのもの）を除き、符号（`+` / `-`）と 10 進の数字を `i64` として読む（`ar_int_of_text`
/// の `trim().parse::<i64>()` と同じ）。エラーが積まれていれば 0。読めないもの（空・数字でない文字・桁あふれ）と、空白を除いた端が ASCII で
/// ないもの（Unicode の空白は Rust が除く）は、エラーの文面を作るコールバック `CB_INT_OF_TEXT` に任せる。
fn int_of_text_helper() -> String {
    let (table_ty, _, idx) = cb_gep(CB_INT_OF_TEXT);
    format!(
        "
; `int(<str>)`（実行時の表の `ar_int_of_text` を機械語にしたもの・object_memory_plan.md 3-22 の ⅲ）
define internal i64 @_ar_int_of_text(ptr %p, i64 %len) {{
entry:
  %pf = call ptr @_pf_get()
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %perr = icmp ne i32 %pv, 0
  br i1 %perr, label %zero, label %lead
lead:
  %i = phi i64 [ 0, %entry ], [ %i1, %lead_ws ]
  %lin = icmp slt i64 %i, %len
  br i1 %lin, label %lead_b, label %slow
lead_b:
  %lp = getelementptr inbounds i8, ptr %p, i64 %i
  %lc = load i8, ptr %lp, align 1
  %lsp = icmp eq i8 %lc, 32
  %lct = sub i8 %lc, 9
  %lcc = icmp ult i8 %lct, 5
  %lws = or i1 %lsp, %lcc
  br i1 %lws, label %lead_ws, label %lead_end
lead_ws:
  %i1 = add i64 %i, 1
  br label %lead
lead_end:
  %lhi = icmp slt i8 %lc, 0
  br i1 %lhi, label %slow, label %trail
trail:
  %j = phi i64 [ %len, %lead_end ], [ %jm, %trail_ws ]
  %jm = sub i64 %j, 1
  %tp = getelementptr inbounds i8, ptr %p, i64 %jm
  %tc = load i8, ptr %tp, align 1
  %tsp = icmp eq i8 %tc, 32
  %tct = sub i8 %tc, 9
  %tcc = icmp ult i8 %tct, 5
  %tws = or i1 %tsp, %tcc
  br i1 %tws, label %trail_ws, label %trail_end
trail_ws:
  br label %trail
trail_end:
  %thi = icmp slt i8 %tc, 0
  br i1 %thi, label %slow, label %sign
sign:
  %minus = icmp eq i8 %lc, 45
  %plus = icmp eq i8 %lc, 43
  %signed = or i1 %minus, %plus
  %i_1 = add i64 %i, 1
  %start = select i1 %signed, i64 %i_1, i64 %i
  %some = icmp slt i64 %start, %j
  br i1 %some, label %dig, label %slow
dig:
  %k = phi i64 [ %start, %sign ], [ %k1, %dig_next ]
  %acc = phi i64 [ 0, %sign ], [ %acc2, %dig_next ]
  %dp = getelementptr inbounds i8, ptr %p, i64 %k
  %dc = load i8, ptr %dp, align 1
  %d8 = sub i8 %dc, 48
  %isd = icmp ult i8 %d8, 10
  br i1 %isd, label %dig_mul, label %slow
dig_mul:
  %d = zext i8 %d8 to i64
  ; 負の側で数える（`i64::MIN` も表せる）
  %m = call {{ i64, i1 }} @llvm.smul.with.overflow.i64(i64 %acc, i64 10)
  %mv = extractvalue {{ i64, i1 }} %m, 0
  %mo = extractvalue {{ i64, i1 }} %m, 1
  %s = call {{ i64, i1 }} @llvm.ssub.with.overflow.i64(i64 %mv, i64 %d)
  %acc2 = extractvalue {{ i64, i1 }} %s, 0
  %so = extractvalue {{ i64, i1 }} %s, 1
  %ov = or i1 %mo, %so
  br i1 %ov, label %slow, label %dig_next
dig_next:
  %k1 = add i64 %k, 1
  %more = icmp slt i64 %k1, %j
  br i1 %more, label %dig, label %digits
digits:
  br i1 %minus, label %ret_neg, label %ret_pos
ret_neg:
  ret i64 %acc2
ret_pos:
  %ps = call {{ i64, i1 }} @llvm.ssub.with.overflow.i64(i64 0, i64 %acc2)
  %pos = extractvalue {{ i64, i1 }} %ps, 0
  %po = extractvalue {{ i64, i1 }} %ps, 1
  br i1 %po, label %slow, label %ret_pos2
ret_pos2:
  ret i64 %pos
zero:
  ret i64 0
slow:
  %rt = load ptr, ptr @RT
  %fa = getelementptr inbounds {table_ty}, ptr %rt, i32 0, i32 {idx}
  %f = load ptr, ptr %fa
  %r = call i64 %f(ptr %p, i64 %len)
  ret i64 %r
}}
"
    )
}
