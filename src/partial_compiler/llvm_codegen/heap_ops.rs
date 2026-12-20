// heap_ops.rs — インスタンスのブロックの確保を機械語にした内部の関数（object_memory_plan.md D-25・3-23）
//
// 生成コードは `ar_init_runtime` が写した exe の確保の関数（`@_rt_malloc`・mimalloc の `mi_malloc`）を直接呼んで、インスタンスのブロックを
// 作る（実行時の表を通さない）。関数が空のビルド（放したブロックにフラグを書く debug・`obj_census`）と確保できなかったときは、今までの表のエントリ。
// 文字列のボックスは `text_ops.rs`（`@_ar_text_new` / `@_ar_text_drop`）。
//
// - [`heap_helpers`]: 本体が使う内部の関数の定義（使ったものだけ）
//   - `@_ar_inst_new(ptr 型記述子, ptr 照合のセル, i64 可変のフラグ, i64 8 バイト単位の大きさ, i64 スロットの数, i64 ビット列の 8 バイト単位の数, i64 flags の 8 バイト, ptr スロットのレイアウト) -> ptr`:
//     型記述子だけで作るインスタンス（実行時の表のエントリ 15 `ar_alloc_instance_desc` と同じ結果・3-23 の ⅱ）
//   - `@_ar_inst_drop(ptr ブロック)`: 高速パスで減らせなかったインスタンスの参照を手放す（最後の参照で、プレフィックスのクラスが空で、スロットが放せる種類だけなら
//     スロットの参照を手放して exe の解放の関数で放す・ほかは表のエントリ 5・3-23 の ⅲ）
//   - `@_ar_inst_release(ptr ブロック)` / `@_ar_text_release(ptr ボックス)`: スロットの子の参照を 1 つ手放す（高速パスの命令か、`@_ar_inst_drop` / `@_ar_text_drop`）
//   - `@_ar_list_drop(ptr ブロック)`: 高速パスで減らせなかった `list` の参照を手放す（最後の参照で数の配列なら領域とブロックを exe の解放の関数で放す・
//     ほかは表のエントリ 5・3-23 の ⅳ）。`@_ar_list_release(ptr ブロック)` / `@_ar_dict_release(ptr ブロック)` は子の参照を 1 つ手放す（`dict` の最後の参照は表）
//   - `@_ar_list_new(i64 配列のタグ, i64 容量, ptr エラーのフラグ) -> ptr`: 数の配列の空の `list` を作る（実行時の表のエントリ 6 `ar_alloc_list` と同じ
//     結果・関数が空か確保できなければスロット 6・3-23 の ⅴ）
//   - `@_ar_tagged_drop(i64 タグ, i64 中身)`: タグ付きのスロットから外した前の値の参照を手放す（`str` とインスタンスは上の 2 つ・ほかは表のエントリ 23
//     `CB_DROP_TAGGED`・3-22 の ⅳ）
//   - `@_ar_str_lit_into(ptr 領域, ptr 箇所のセル, ptr 中身, i32 長さ, ptr エラーのフラグ)`: 文字列のリテラルを新しいボックスに写して `str` の領域へ
//     書く（前の値は `@_ar_text_release`・確保の関数が空なら表のエントリ 24 `CB_STR_LIT_INTO`・3-22 の ⅴ）
// - [`GenCtx::call_inst_new`] / [`GenCtx::call_list_new`] / [`GenCtx::emit_drop_tagged`]: その呼び出しを出す

use super::{cb_gep, GenCtx, CB_ALLOC_INSTANCE_DESC, CB_ALLOC_LIST, CB_DROP_TAGGED, CB_OBJ_RC_SLOW, CB_STR_LIT_INTO};
use crate::shared_text::{TEXT_CAPACITY_OFFSET, TEXT_DATA_OFFSET, TEXT_USED_OFFSET};
use crate::interpreter::value::owned_addr::HeapKind;
use crate::interpreter::value::{block, prefix_layout, tagged_tag, SlotKind, StaticClassDesc};

impl<'a> GenCtx<'a> {
    /// 型記述子 `@{g}`（`d`・既定値の無いクラス）だけでインスタンスを作る呼び出しを出し、結果のレジスタ（持っているポインタか null）を返す。
    /// `checked` は照合のセルの引数（`ptr ..`）、`mut_bits` は可変のフラグのバイト 0〜7。呼ぶ側から見た扱いは実行時の表のエントリ 15 と同じ（null なら
    /// 箇所のクラスを確かめる経路へ回る・エラーを積まない）。
    ///
    /// 例: `%p = call ptr @_ar_inst_new(ptr @_cd0, ptr @_chk3, i64 1, i64 5, i64 2, i64 1, i64 0, ptr @_cds0)`
    pub(super) fn call_inst_new(&mut self, g: &str, d: &StaticClassDesc, checked: &str, mut_bits: u64) -> String {
        use crate::interpreter::value::{DESC_LAYOUT, DESC_NO_DEFAULTS};
        debug_assert_eq!(d.flags & (DESC_LAYOUT | DESC_NO_DEFAULTS), DESC_LAYOUT | DESC_NO_DEFAULTS, "made from its descriptor");
        let s = &d.shape;
        assert!(s.slots == 0 || s.ext >= 1, "a class with fields has the mutability words");
        assert!(s.words >= block::HEAD_WORDS, "an instance block has at least the head words");
        let fl = (s.inst_flags >> block::FLAGS_DOWN) as u64;
        // スロットのレイアウトの定数は、型記述子がレイアウトを持つときだけ（`class_descs_ir` と同じ条件。持たなければ型記述子のスロットのレイアウトも null）
        let descs = match g.strip_prefix("_cd") {
            Some(i) if s.slots > 0 && !d.slots.is_empty() => format!("ptr @_cds{i}"),
            _ => "ptr null".to_string(),
        };
        self.note_cb_use(CB_ALLOC_INSTANCE_DESC);
        let r = self.fresh_reg();
        self.ec(&format!(
            "{r} = call ptr @_ar_inst_new(ptr @{g}, {checked}, i64 {}, i64 {}, i64 {}, i64 {}, i64 {fl}, {descs})",
            mut_bits as i64, s.words, s.slots, s.ext
        ));
        r
    }

    /// 配列の種類 `elem`（`list[float]` / `list[int]`）の空の `list` を、要素 `cap` 個分の領域を先に取って作る呼び出しを出し、結果のレジスタ
    /// （持っているポインタ・エラーが積まれていれば null）を返す。呼ぶ側から見た扱いは実行時の表のエントリ 6（`CB_ALLOC_LIST`）と同じ（3-23 の ⅴ）。
    /// 数でない配列の種類はスロット 6 を直接呼ぶ（中身の並びを生成コードが決めていない）。
    ///
    /// 例: `%l = call ptr @_ar_list_new(i64 1, i64 4, ptr %_pfv)`
    pub(super) fn call_list_new(&mut self, elem: crate::ast::ListElemKind, cap: usize) -> String {
        use crate::ast::ListElemKind;
        if !matches!(elem, ListElemKind::F64 | ListElemKind::I64) {
            return self.call_cb(CB_ALLOC_LIST, &[format!("i32 {}", elem as u8), format!("i64 {cap}")]);
        }
        let pf = self.pending_flag_ptr();
        self.note_cb_use(CB_ALLOC_LIST);
        let r = self.fresh_reg();
        // `ListElemKind` の番号は数の配列のタグ（`LIST_TAG_F64` / `LIST_TAG_I64`）と同じ
        self.ec(&format!("{r} = call ptr @_ar_list_new(i64 {}, i64 {cap}, ptr {pf})", elem as u8));
        r
    }

    /// タグ付きのスロットから外した前の値（タグ `t`・中身 `b`・どちらも `i64` のレジスタ・タグは `BOOL` より大きい）の参照を手放す呼び出しを出す
    /// （3-22 の ⅳ）。スロットには新しい値を書いた後で呼ぶこと（前の値の参照はこの呼び出しへ移る・`tagged_slot::drop_parts` と同じ約束）。
    ///
    /// 例: `call void @_ar_tagged_drop(i64 %old_t, i64 %old_b)`
    pub(super) fn emit_drop_tagged(&mut self, t: &str, b: &str) {
        self.note_cb_use(CB_DROP_TAGGED);
        self.ec(&format!("call void @_ar_tagged_drop(i64 {t}, i64 {b})"));
    }
}

/// 本体 `fn_defs` が使う、確保の内部の関数の定義（使わなければ空）。
pub(super) fn heap_helpers(fn_defs: &str) -> String {
    let mut out = String::new();
    if fn_defs.contains("@_ar_inst_new(") {
        out.push_str(&inst_new_helper());
    }
    if fn_defs.contains("@_ar_list_new(") {
        out.push_str(&list_new_helper());
    }
    let tagged = fn_defs.contains("@_ar_tagged_drop(");
    if tagged {
        out.push_str(&tagged_drop_helper());
    }
    let lit = fn_defs.contains("@_ar_str_lit_into(");
    if lit {
        // `@llvm.memcpy` は連結の関数（`text_ops::concat_helpers`・`@_ar_concat_into` を使うときだけ出る）も宣言する。2 度宣言すると
        // clang が断るので、そちらが出ないときだけ宣言する
        out.push_str(&str_lit_helper(!fn_defs.contains("@_ar_concat_into(")));
    }
    // `@_ar_tagged_drop` / `@_ar_str_lit_into` も `@_ar_inst_release` / `@_ar_text_release`（と `@_ar_inst_drop`）を使う
    let inst = tagged || lit || fn_defs.contains("@_ar_inst_drop(");
    if inst {
        out.push_str(&inst_drop_helpers());
    }
    // `list` / `dict` を手放す関数（`@_ar_inst_drop` と `@_ar_tagged_drop` も使う・3-23 の ⅳ）
    if inst || fn_defs.contains("@_ar_list_drop(") {
        out.push_str(&list_drop_helpers());
    }
    out
}

/// `@_ar_list_drop` / `@_ar_list_release` / `@_ar_dict_release` の定義（3-23 の ⅳ）。
///
/// `@_ar_list_drop` の規則（`SharedColl::free` と同じ結果）: 管理用の 8 バイトがちょうど 1（最後の参照・借用も共有中の bit も無い）で、解放の関数があり、
/// 配列のタグが数の配列（`list[float]` / `list[int]`）なら、容量が 0 でなければ領域を、それからブロックを放す（要素は数なので手放すオブジェクトが無い）。
/// ほか（値の配列・ポインタの配列・共有中・関数が空のビルド）は何も変えずに実行時の表の `CB_OBJ_RC_SLOW`。
/// `@_ar_list_release` / `@_ar_dict_release` は `GenCtx::emit_rc` の手放す経路と同じ（高速パスの命令か、`@_ar_list_drop` / 表）。
fn list_drop_helpers() -> String {
    use crate::interpreter::value::list_block;
    use crate::interpreter::value::{LIST_TAG_F64, LIST_TAG_I64};
    let rc = {
        let (table_ty, _, idx) = cb_gep(CB_OBJ_RC_SLOW);
        format!("  %rt = load ptr, ptr @RT\n  %rfa = getelementptr inbounds {table_ty}, ptr %rt, i32 0, i32 {idx}\n  %rf = load ptr, ptr %rfa\n")
    };
    let (list_kind, dict_kind) = (HeapKind::List.code(), HeapKind::Dict.code());
    let (l_mask, l_lim) = (HeapKind::List.rc_mask() as i64, (HeapKind::List.rc_limit() - 2) as i64);
    let (d_mask, d_lim) = (HeapKind::Dict.rc_mask() as i64, (HeapKind::Dict.rc_limit() - 2) as i64);
    let (tag, ptr, cap) = (list_block::TAG, list_block::PTR, list_block::CAP);
    format!(
        "
; `list` の参照を手放す（最後の参照で数の配列なら exe の解放の関数で放す・object_memory_plan.md 3-23 の ⅳ）
define internal void @_ar_list_drop(ptr %blk) {{
entry:
  %w = load atomic i64, ptr %blk monotonic, align 8
  %last = icmp eq i64 %w, 1
  %f = load ptr, ptr @_rt_free, align 8
  %hasf = icmp ne ptr %f, null
  %c0 = and i1 %last, %hasf
  br i1 %c0, label %chk, label %table
chk:
  %tp = getelementptr inbounds i8, ptr %blk, i64 {tag}
  %t = load i64, ptr %tp, align 8
  %isf = icmp eq i64 %t, {LIST_TAG_F64}
  %isi = icmp eq i64 %t, {LIST_TAG_I64}
  %num = or i1 %isf, %isi
  br i1 %num, label %nums, label %table
nums:
  %cp = getelementptr inbounds i8, ptr %blk, i64 {cap}
  %c = load i64, ptr %cp, align 8
  %hasbuf = icmp ne i64 %c, 0
  br i1 %hasbuf, label %fbuf, label %fblk
fbuf:
  %pp = getelementptr inbounds i8, ptr %blk, i64 {ptr}
  %buf = load ptr, ptr %pp, align 8
  call void %f(ptr %buf)
  br label %fblk
fblk:
  call void %f(ptr %blk)
  ret void
table:
{rc}  call void %rf(ptr %blk, i32 {list_kind}, i32 -1)
  ret void
}}

; `list` の子の参照を 1 つ手放す（`GenCtx::emit_rc` の手放す経路と同じ・3-23 の ⅳ）
define internal void @_ar_list_release(ptr %c) {{
entry:
  %w = load atomic i64, ptr %c monotonic, align 8
  %x = and i64 %w, {l_mask}
  %y = sub i64 %x, 2
  %fast = icmp ult i64 %y, {l_lim}
  br i1 %fast, label %dec, label %slow
dec:
  %w1 = sub i64 %w, 1
  store atomic i64 %w1, ptr %c monotonic, align 8
  ret void
slow:
  call void @_ar_list_drop(ptr %c)
  ret void
}}

; `dict` の子の参照を 1 つ手放す（最後の参照は実行時の表・3-23 の ⅳ）
define internal void @_ar_dict_release(ptr %c) {{
entry:
  %w = load atomic i64, ptr %c monotonic, align 8
  %x = and i64 %w, {d_mask}
  %y = sub i64 %x, 2
  %fast = icmp ult i64 %y, {d_lim}
  br i1 %fast, label %dec, label %slow
dec:
  %w1 = sub i64 %w, 1
  store atomic i64 %w1, ptr %c monotonic, align 8
  ret void
slow:
{rc}  call void %rf(ptr %c, i32 {dict_kind}, i32 -1)
  ret void
}}
"
    )
}

/// `@_ar_list_new` の定義（3-23 の ⅴ）。実行時の表のエントリ 6（`ar_alloc_list`）と同じ結果: エラーが積まれていれば null（表が返す）。ほかは
/// ブロック（`list_block::SIZE` バイト）と、容量が 0 でなければ領域（容量 × 8 バイト）を exe の確保の関数で取り、`SharedColl::from_data` と
/// `NumVec::with_capacity` が書くもの（バイト 8〜15・`list` の型記述子・レイアウトのタグ・領域のポインタ・長さ 0・容量）を書く。容量 0 の領域のポインタは `Vec` と同じ
/// 指さないポインタ（境界の 8）。ブロックと領域は exe が `Box` / `Vec` で放してよい（同じ mimalloc の入口・`alloc.rs`）。
/// 確保の関数が空のビルド（debug・`obj_census`）と確保できなかったときは表のエントリ 6。
fn list_new_helper() -> String {
    use crate::interpreter::value::list_block;
    let (table_ty, _, idx) = cb_gep(CB_ALLOC_LIST);
    let (size, desc, tag, ptr, len, cap) =
        (list_block::SIZE, list_block::DESC, list_block::TAG, list_block::PTR, list_block::LEN, list_block::CAP);
    format!(
        "
; 数の配列の空の `list` を exe の確保の関数で作る（object_memory_plan.md 3-23 の ⅴ）
define internal ptr @_ar_list_new(i64 %tag, i64 %cap, ptr %pf) {{
entry:
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %perr = icmp ne i32 %pv, 0
  %m = load ptr, ptr @_rt_malloc, align 8
  %nom = icmp eq ptr %m, null
  %slow = or i1 %perr, %nom
  br i1 %slow, label %table, label %heap
heap:
  %blk = call ptr %m(i64 {size})
  %bnull = icmp eq ptr %blk, null
  br i1 %bnull, label %table, label %hasbuf
hasbuf:
  %some = icmp ne i64 %cap, 0
  br i1 %some, label %abuf, label %init
abuf:
  %bytes = shl i64 %cap, 3
  %b = call ptr %m(i64 %bytes)
  %bufnull = icmp eq ptr %b, null
  br i1 %bufnull, label %undo, label %init
undo:
  %f = load ptr, ptr @_rt_free, align 8
  call void %f(ptr %blk)
  br label %table
init:
  %buf = phi ptr [ inttoptr (i64 8 to ptr), %hasbuf ], [ %b, %abuf ]
  store i64 1, ptr %blk, align 8
  %d = load i64, ptr @_rt_list_desc, align 8
  %dp = getelementptr inbounds i8, ptr %blk, i64 {desc}
  store i64 %d, ptr %dp, align 8
  %tp = getelementptr inbounds i8, ptr %blk, i64 {tag}
  store i64 %tag, ptr %tp, align 8
  %pp = getelementptr inbounds i8, ptr %blk, i64 {ptr}
  store ptr %buf, ptr %pp, align 8
  %lp = getelementptr inbounds i8, ptr %blk, i64 {len}
  store i64 0, ptr %lp, align 8
  %cp = getelementptr inbounds i8, ptr %blk, i64 {cap}
  store i64 %cap, ptr %cp, align 8
  ret ptr %blk
table:
  %rt = load ptr, ptr @RT
  %fa = getelementptr inbounds {table_ty}, ptr %rt, i32 0, i32 {idx}
  %tf = load ptr, ptr %fa
  %t32 = trunc i64 %tag to i32
  %r = call ptr %tf(i32 %t32, i64 %cap)
  ret ptr %r
}}
"
    )
}

/// `@_ar_str_lit_into` の定義（3-22 の ⅴ）。実行時の表のエントリ 24（`ar_str_lit_into`）と同じ結果: エラーが積まれていれば何もしない（領域は
/// そのまま）。ほかは中身 `len` バイトを新しいボックス（参照カウント 1・書いた長さと入る長さは `len`・`SharedText` のレイアウト）に写して領域へ置き、
/// 前の値（空でなければ）の参照を手放す（新しい値を置いてから・`std::ptr::replace` と同じ順）。表の版は箇所ごとのボックスを使い回すが、
/// 生成コードのボックスはスレッドをまたげない参照カウントを持つので、毎回作る（`str` の同一性は値に出ない: `id()` は中身のハッシュ）。
/// 確保の関数が空のビルド（debug・`obj_census`）と確保できなかったときは表のエントリ 24（箇所のセル `cell` を使う）。
/// `declare_memcpy` が真なら `@llvm.memcpy` の宣言も出す。
fn str_lit_helper(declare_memcpy: bool) -> String {
    let (table_ty, _, idx) = cb_gep(CB_STR_LIT_INTO);
    let memcpy = if declare_memcpy { "
declare void @llvm.memcpy.p0.p0.i64(ptr, ptr, i64, i1)
" } else { "" };
    format!(
        "{memcpy}
; 文字列のリテラルを新しいボックスに写して `str` の領域へ書く（object_memory_plan.md 3-22 の ⅴ）
define internal void @_ar_str_lit_into(ptr %slot, ptr %cell, ptr %data, i32 %len, ptr %pf) {{
entry:
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %perr = icmp ne i32 %pv, 0
  br i1 %perr, label %done, label %go
go:
  %m = load ptr, ptr @_rt_malloc, align 8
  %nom = icmp eq ptr %m, null
  br i1 %nom, label %table, label %heap
heap:
  %l64 = zext i32 %len to i64
  %sz = add i64 %l64, {TEXT_DATA_OFFSET}
  %p = call ptr %m(i64 %sz)
  %pnull = icmp eq ptr %p, null
  br i1 %pnull, label %table, label %init
init:
  store i64 1, ptr %p, align 8
  %up = getelementptr inbounds i8, ptr %p, i64 {TEXT_USED_OFFSET}
  store i32 %len, ptr %up, align 4
  %cp = getelementptr inbounds i8, ptr %p, i64 {TEXT_CAPACITY_OFFSET}
  store i32 %len, ptr %cp, align 4
  %dp = getelementptr inbounds i8, ptr %p, i64 {TEXT_DATA_OFFSET}
  call void @llvm.memcpy.p0.p0.i64(ptr align 1 %dp, ptr align 1 %data, i64 %l64, i1 false)
  %old = load ptr, ptr %slot, align 8
  store ptr %p, ptr %slot, align 8
  %had = icmp ne ptr %old, null
  br i1 %had, label %rel, label %done
rel:
  call void @_ar_text_release(ptr %old)
  br label %done
table:
  %rt = load ptr, ptr @RT
  %fa = getelementptr inbounds {table_ty}, ptr %rt, i32 0, i32 {idx}
  %f = load ptr, ptr %fa
  call void %f(ptr %slot, ptr %cell, ptr %data, i32 %len)
  br label %done
done:
  ret void
}}
"
    )
}

/// `@_ar_tagged_drop` の定義（3-22 の ⅳ）。`tagged_slot::drop_parts` と同じ結果: タグが `str` ならボックスの参照、インスタンスならブロックの参照、
/// `list` / `dict` ならブロックの参照を手放す（`@_ar_text_release` / `@_ar_inst_release` / `@_ar_list_release` / `@_ar_dict_release`・3-23 の ⅳ）。
/// ほか（ボックスのタグ）は実行時の表の `CB_DROP_TAGGED`。数・真偽値・`None` のタグは呼ぶ側が渡さない（渡されても表が何もしない）。
fn tagged_drop_helper() -> String {
    let (table_ty, _, idx) = cb_gep(CB_DROP_TAGGED);
    let (t_str, t_list, t_dict, t_inst) = (tagged_tag::STR, tagged_tag::LIST, tagged_tag::DICT, tagged_tag::INST);
    format!(
        "
; タグ付きのスロットから外した前の値の参照を手放す（object_memory_plan.md 3-22 の ⅳ・3-23 の ⅳ）
define internal void @_ar_tagged_drop(i64 %t, i64 %b) {{
entry:
  switch i64 %t, label %table [ i64 {t_str}, label %str
                                i64 {t_list}, label %list
                                i64 {t_dict}, label %dict
                                i64 {t_inst}, label %inst ]
list:
  %lp = inttoptr i64 %b to ptr
  call void @_ar_list_release(ptr %lp)
  ret void
dict:
  %dp = inttoptr i64 %b to ptr
  call void @_ar_dict_release(ptr %dp)
  ret void
str:
  %sp = inttoptr i64 %b to ptr
  call void @_ar_text_release(ptr %sp)
  ret void
inst:
  %ip = inttoptr i64 %b to ptr
  call void @_ar_inst_release(ptr %ip)
  ret void
table:
  %rt = load ptr, ptr @RT
  %fa = getelementptr inbounds {table_ty}, ptr %rt, i32 0, i32 {idx}
  %f = load ptr, ptr %fa
  call void %f(i64 %t, i64 %b)
  ret void
}}
"
    )
}

/// `@_ar_inst_drop` と、それが使う `@_ar_inst_release` / `@_ar_text_release` の定義（3-23 の ⅲ）。`@_ar_text_drop` は `text_ops` が
/// 定義する（呼ぶ側は `text_helpers` に、この文字列も含めて渡すこと）。
///
/// `@_ar_inst_drop` の規則（`InstRef::free` と同じ結果）: 管理用の 8 バイトがちょうど 1（最後の参照・借用も共有中の bit も無い）で、解放の関数があり、
/// プレフィックスのクラスが空（型記述子だけで作ったインスタンス）なら、初期化済みのスロットの子の参照を手放して（宣言の順・`InstanceData` の `Drop` と同じ）
/// ブロックを放す。子は `str`・インスタンス・`list`（`@_ar_list_release`）・`dict`（`@_ar_dict_release`）を生成コードが、ボックスのタグは実行時の表の
/// `CB_DROP_TAGGED` が 1 つずつ手放す（3-23 の ⅳ・どれも子だけの後始末なので、親を表へ回す必要は無い）。ほか（知らないスロットの種類・タグ・
/// プレフィックスのクラスを持つ・共有中など）は何も変えずに実行時の表の `CB_OBJ_RC_SLOW`。
fn inst_drop_helpers() -> String {
    let rc = {
        let (table_ty, _, idx) = cb_gep(CB_OBJ_RC_SLOW);
        format!("  %rfa = getelementptr inbounds {table_ty}, ptr %rt, i32 0, i32 {idx}\n  %rf = load ptr, ptr %rfa\n")
    };
    let inst_kind = HeapKind::Instance.code();
    let (prefix, head) = (prefix_layout::BYTES, block::HEAD_WORDS);
    let (p_class, p_sizes, p_descs) = (prefix_layout::CLASS, prefix_layout::SIZES, prefix_layout::DESCS);
    let (init_in_word, init_shift, flags_off) = (block::INIT_IN_WORD, block::INIT_SHIFT, block::FLAGS_OFFSET);
    let (k_val, k_f64, k_i64, k_bool, k_str, k_list, k_dict, k_inst) = (
        SlotKind::Val as u8,
        SlotKind::F64 as u8,
        SlotKind::I64 as u8,
        SlotKind::Bool as u8,
        SlotKind::Str as u8,
        SlotKind::List as u8,
        SlotKind::Dict as u8,
        SlotKind::Inst as u8,
    );
    let (t_str, t_list, t_dict, t_inst, t_boxed) =
        (tagged_tag::STR, tagged_tag::LIST, tagged_tag::DICT, tagged_tag::INST, tagged_tag::BOXED);
    debug_assert!(tagged_tag::NONE < t_str && tagged_tag::INT < t_str && tagged_tag::FLOAT < t_str && tagged_tag::BOOL < t_str);
    debug_assert!(t_boxed > t_str && t_boxed > t_list && t_boxed > t_dict && t_boxed > t_inst, "the boxed tag is the largest");
    let drop_tagged = {
        let (table_ty, _, idx) = cb_gep(CB_DROP_TAGGED);
        format!("  %r_rt = load ptr, ptr @RT\n  %r_dfa = getelementptr inbounds {table_ty}, ptr %r_rt, i32 0, i32 {idx}\n  %r_df = load ptr, ptr %r_dfa\n")
    };
    let (i_mask, i_lim) = (HeapKind::Instance.rc_mask() as i64, (HeapKind::Instance.rc_limit() - 2) as i64);
    let s_lim = (HeapKind::Str.rc_limit() - 2) as i64;
    // スロット `%X_i` の初期化のフラグと種類・位置（`InstanceData::slot_initialized` / `slot_desc`）を求め、`%X_kind` / `%X_sp`（スロットのポインタ）を置いて
    // `X_have` の終わりまで書く。初期化されていなければ `X_next` へ。
    let visit = |x: &str| {
        format!(
            "{x}_body:
  %{x}_lo = icmp ult i64 %{x}_i, {init_in_word}
  br i1 %{x}_lo, label %{x}_in_w, label %{x}_in_e
{x}_in_w:
  %{x}_sh = add i64 %{x}_i, {init_shift}
  %{x}_bw = shl i64 1, %{x}_sh
  %{x}_aw = and i64 %flw, %{x}_bw
  %{x}_iw = icmp ne i64 %{x}_aw, 0
  br label %{x}_init
{x}_in_e:
  %{x}_k = sub i64 %{x}_i, {init_in_word}
  %{x}_kw = lshr i64 %{x}_k, 6
  %{x}_ew = add i64 %mwords, %{x}_kw
  %{x}_ep = getelementptr inbounds i64, ptr %base, i64 %{x}_ew
  %{x}_ev = load i64, ptr %{x}_ep, align 8
  %{x}_kb = and i64 %{x}_k, 63
  %{x}_be = shl i64 1, %{x}_kb
  %{x}_ae = and i64 %{x}_ev, %{x}_be
  %{x}_ie = icmp ne i64 %{x}_ae, 0
  br label %{x}_init
{x}_init:
  %{x}_on = phi i1 [ %{x}_iw, %{x}_in_w ], [ %{x}_ie, %{x}_in_e ]
  br i1 %{x}_on, label %{x}_desc, label %{x}_next
{x}_desc:
  br i1 %nodescs, label %{x}_val, label %{x}_dsc
{x}_val:
  %{x}_vw = shl i64 %{x}_i, 1
  br label %{x}_have
{x}_dsc:
  %{x}_dwp = getelementptr inbounds {{ i32, i8, i8 }}, ptr %descs, i64 %{x}_i, i32 0
  %{x}_dw32 = load i32, ptr %{x}_dwp, align 4
  %{x}_dw = zext i32 %{x}_dw32 to i64
  %{x}_dkp = getelementptr inbounds {{ i32, i8, i8 }}, ptr %descs, i64 %{x}_i, i32 1
  %{x}_dk8 = load i8, ptr %{x}_dkp, align 1
  %{x}_dk = zext i8 %{x}_dk8 to i64
  br label %{x}_have
{x}_have:
  %{x}_kind = phi i64 [ {k_val}, %{x}_val ], [ %{x}_dk, %{x}_dsc ]
  %{x}_word = phi i64 [ %{x}_vw, %{x}_val ], [ %{x}_dw, %{x}_dsc ]
  %{x}_sw = add i64 %{x}_word, {head}
  %{x}_sp = getelementptr inbounds i64, ptr %blk, i64 %{x}_sw
"
        )
    };
    let (scan, rel) = (visit("s"), visit("r"));
    format!(
        "
; インスタンスの参照を手放す（最後の参照で放せる形なら exe の解放の関数で放す・object_memory_plan.md 3-23 の ⅲ）
define internal void @_ar_inst_drop(ptr %blk) {{
entry:
  %w = load atomic i64, ptr %blk monotonic, align 8
  %last = icmp eq i64 %w, 1
  %f = load ptr, ptr @_rt_free, align 8
  %hasf = icmp ne ptr %f, null
  %c0 = and i1 %last, %hasf
  br i1 %c0, label %pre_chk, label %table
pre_chk:
  %pre = getelementptr inbounds i8, ptr %blk, i64 -{prefix}
  %pcp = getelementptr inbounds i8, ptr %pre, i64 {p_class}
  %cls = load ptr, ptr %pcp, align 8
  %nocls = icmp eq ptr %cls, null
  br i1 %nocls, label %sizes, label %table
sizes:
  %psp = getelementptr inbounds i8, ptr %pre, i64 {p_sizes}
  %sz = load i64, ptr %psp, align 8
  %slots0 = lshr i64 %sz, 32
  %slots = and i64 %slots0, 65535
  %ext = lshr i64 %sz, 48
  %pdp = getelementptr inbounds i8, ptr %pre, i64 {p_descs}
  %descs = load ptr, ptr %pdp, align 8
  %nodescs = icmp eq ptr %descs, null
  %e8 = shl i64 %ext, 3
  %ne8 = sub i64 0, %e8
  %base = getelementptr inbounds i8, ptr %pre, i64 %ne8
  %fwp = getelementptr inbounds i8, ptr %blk, i64 {flags_off}
  %flw = load i64, ptr %fwp, align 8
  %mw = add i64 %slots, 63
  %mwords = lshr i64 %mw, 6
  br label %scan
scan:
  %s_i = phi i64 [ 0, %sizes ], [ %s_i1, %s_next ]
  %s_more = icmp ult i64 %s_i, %slots
  br i1 %s_more, label %s_body, label %rel_start
{scan}  switch i64 %s_kind, label %table [ i64 {k_f64}, label %s_next
                                     i64 {k_i64}, label %s_next
                                     i64 {k_bool}, label %s_next
                                     i64 {k_str}, label %s_next
                                     i64 {k_list}, label %s_next
                                     i64 {k_dict}, label %s_next
                                     i64 {k_inst}, label %s_next
                                     i64 {k_val}, label %s_tag ]
s_tag:
  %s_t = load i64, ptr %s_sp, align 8
  %s_ok = icmp ule i64 %s_t, {t_boxed}
  br i1 %s_ok, label %s_next, label %table
s_next:
  %s_i1 = add i64 %s_i, 1
  br label %scan
rel_start:
  br label %rel
rel:
  %r_i = phi i64 [ 0, %rel_start ], [ %r_i1, %r_next ]
  %r_more = icmp ult i64 %r_i, %slots
  br i1 %r_more, label %r_body, label %free
{rel}  switch i64 %r_kind, label %r_next [ i64 {k_str}, label %r_str
                                     i64 {k_list}, label %r_list
                                     i64 {k_dict}, label %r_dict
                                     i64 {k_inst}, label %r_inst
                                     i64 {k_val}, label %r_tag ]
r_tag:
  %r_t = load i64, ptr %r_sp, align 8
  %r_pp = getelementptr inbounds i64, ptr %r_sp, i64 1
  switch i64 %r_t, label %r_next [ i64 {t_str}, label %r_tstr
                                   i64 {t_list}, label %r_tlist
                                   i64 {t_dict}, label %r_tdict
                                   i64 {t_inst}, label %r_tinst
                                   i64 {t_boxed}, label %r_tboxed ]
r_list:
  %r_sl = load ptr, ptr %r_sp, align 8
  br label %r_listgo
r_tlist:
  %r_tl = load ptr, ptr %r_pp, align 8
  br label %r_listgo
r_listgo:
  %r_l = phi ptr [ %r_sl, %r_list ], [ %r_tl, %r_tlist ]
  call void @_ar_list_release(ptr %r_l)
  br label %r_next
r_dict:
  %r_sd = load ptr, ptr %r_sp, align 8
  br label %r_dictgo
r_tdict:
  %r_td = load ptr, ptr %r_pp, align 8
  br label %r_dictgo
r_dictgo:
  %r_d = phi ptr [ %r_sd, %r_dict ], [ %r_td, %r_tdict ]
  call void @_ar_dict_release(ptr %r_d)
  br label %r_next
r_tboxed:
  %r_bx = load i64, ptr %r_pp, align 8
{drop_tagged}  call void %r_df(i64 {t_boxed}, i64 %r_bx)
  br label %r_next
r_str:
  %r_sb = load ptr, ptr %r_sp, align 8
  br label %r_strgo
r_tstr:
  %r_tb = load ptr, ptr %r_pp, align 8
  br label %r_strgo
r_strgo:
  %r_b = phi ptr [ %r_sb, %r_str ], [ %r_tb, %r_tstr ]
  call void @_ar_text_release(ptr %r_b)
  br label %r_next
r_inst:
  %r_sc = load ptr, ptr %r_sp, align 8
  br label %r_instgo
r_tinst:
  %r_tc = load ptr, ptr %r_pp, align 8
  br label %r_instgo
r_instgo:
  %r_c = phi ptr [ %r_sc, %r_inst ], [ %r_tc, %r_tinst ]
  call void @_ar_inst_release(ptr %r_c)
  br label %r_next
r_next:
  %r_i1 = add i64 %r_i, 1
  br label %rel
free:
  call void %f(ptr %base)
  ret void
table:
  %rt = load ptr, ptr @RT
{rc}  call void %rf(ptr %blk, i32 {inst_kind}, i32 -1)
  ret void
}}

; インスタンスの子の参照を 1 つ手放す（`GenCtx::emit_rc` の手放す経路と同じ・3-23 の ⅲ）
define internal void @_ar_inst_release(ptr %c) {{
entry:
  %w = load atomic i64, ptr %c monotonic, align 8
  %x = and i64 %w, {i_mask}
  %y = sub i64 %x, 2
  %fast = icmp ult i64 %y, {i_lim}
  br i1 %fast, label %dec, label %slow
dec:
  %w1 = sub i64 %w, 1
  store atomic i64 %w1, ptr %c monotonic, align 8
  ret void
slow:
  call void @_ar_inst_drop(ptr %c)
  ret void
}}

; `str` のボックスの参照を 1 つ手放す（`GenCtx::emit_rc` の手放す経路と同じ・3-23 の ⅲ）
define internal void @_ar_text_release(ptr %b) {{
entry:
  %w = load atomic i64, ptr %b monotonic, align 8
  %y = sub i64 %w, 2
  %fast = icmp ult i64 %y, {s_lim}
  br i1 %fast, label %dec, label %slow
dec:
  %w1 = sub i64 %w, 1
  store atomic i64 %w1, ptr %b monotonic, align 8
  ret void
slow:
  call void @_ar_text_drop(ptr %b)
  ret void
}}
"
    )
}

/// `@_ar_inst_new` の定義。`InstanceData::new_from_desc`（`InstRef::alloc` にプレフィックスのクラス空で渡す形）と同じブロックを作る:
/// [ビット列（8 × `ext` バイト・0、スロットがあればバイト 0〜7 を可変のフラグ）][プレフィックス（クラス空・ブロック・大きさ・スロットのレイアウト）][ブロック（バイト 0〜7 は参照カウント 1・バイト 8〜15 は型記述子・
/// バイト 16〜23 は flags・スロットの無いクラスは残りの 8 バイトも 0・スロットの 8 バイトは書かない）]。
/// 照合のセルが型記述子を覚えていない・エラーが積まれていれば null（表のエントリ 15 と同じ条件・型記述子のフラグは呼ぶ側がコンパイル時に確かめた）。
/// 確保の関数が空か確保できなければ表のエントリ 15。
fn inst_new_helper() -> String {
    let alloc = {
        let (table_ty, _, idx) = cb_gep(CB_ALLOC_INSTANCE_DESC);
        format!("  %fa = getelementptr inbounds {table_ty}, ptr %rt, i32 0, i32 {idx}\n  %f = load ptr, ptr %fa\n")
    };
    let (prefix, head) = (prefix_layout::BYTES, block::HEAD_WORDS);
    let (p_class, p_block, p_sizes, p_descs) = (prefix_layout::CLASS, prefix_layout::BLOCK, prefix_layout::SIZES, prefix_layout::DESCS);
    let (class_off, flags_off) = (block::CLASS_OFFSET, block::FLAGS_OFFSET);
    format!(
        "
declare void @llvm.memset.p0.i64(ptr, i8, i64, i1)

; 型記述子だけでインスタンスを作る（実行時の表の `ar_alloc_instance_desc` を機械語にしたもの・object_memory_plan.md 3-23 の ⅱ）
define internal ptr @_ar_inst_new(ptr %desc, ptr %checked, i64 %mut, i64 %words, i64 %slots, i64 %ext, i64 %fl, ptr %descs) {{
entry:
  %cv = load atomic i64, ptr %checked monotonic, align 8
  %di = ptrtoint ptr %desc to i64
  %hit = icmp eq i64 %cv, %di
  br i1 %hit, label %pend, label %miss
pend:
  %pf = call ptr @_pf_get()
  %pv = load atomic i32, ptr %pf monotonic, align 4
  %perr = icmp ne i32 %pv, 0
  br i1 %perr, label %miss, label %heap0
heap0:
  %m = load ptr, ptr @_rt_malloc, align 8
  %nom = icmp eq ptr %m, null
  br i1 %nom, label %table, label %heap
heap:
  %e8 = shl i64 %ext, 3
  %w8 = shl i64 %words, 3
  %s0 = add i64 %e8, {prefix}
  %sz = add i64 %s0, %w8
  %base = call ptr %m(i64 %sz)
  %bnull = icmp eq ptr %base, null
  br i1 %bnull, label %table, label %init
init:
  call void @llvm.memset.p0.i64(ptr align 8 %base, i8 0, i64 %e8, i1 false)
  %pre = getelementptr inbounds i8, ptr %base, i64 %e8
  %blk = getelementptr inbounds i8, ptr %pre, i64 {prefix}
  %has = icmp ne i64 %slots, 0
  %zw = select i1 %has, i64 {head}, i64 %words
  %z8 = shl i64 %zw, 3
  call void @llvm.memset.p0.i64(ptr align 8 %blk, i8 0, i64 %z8, i1 false)
  store i64 1, ptr %blk, align 8
  %cwp = getelementptr inbounds i8, ptr %blk, i64 {class_off}
  store i64 %di, ptr %cwp, align 8
  %fwp = getelementptr inbounds i8, ptr %blk, i64 {flags_off}
  store i64 %fl, ptr %fwp, align 8
  %pcp = getelementptr inbounds i8, ptr %pre, i64 {p_class}
  store ptr null, ptr %pcp, align 8
  %pbp = getelementptr inbounds i8, ptr %pre, i64 {p_block}
  store ptr %blk, ptr %pbp, align 8
  %sl = shl i64 %slots, 32
  %ex = shl i64 %ext, 48
  %sz1 = or i64 %words, %sl
  %sz2 = or i64 %sz1, %ex
  %psp = getelementptr inbounds i8, ptr %pre, i64 {p_sizes}
  store i64 %sz2, ptr %psp, align 8
  %pdp = getelementptr inbounds i8, ptr %pre, i64 {p_descs}
  store ptr %descs, ptr %pdp, align 8
  br i1 %has, label %mutw, label %done
mutw:
  store i64 %mut, ptr %base, align 8
  br label %done
done:
  ret ptr %blk
table:
  %rt = load ptr, ptr @RT
{alloc}  %q = call ptr %f(ptr %desc, ptr %checked, i64 %mut)
  ret ptr %q
miss:
  ret ptr null
}}
"
    )
}
