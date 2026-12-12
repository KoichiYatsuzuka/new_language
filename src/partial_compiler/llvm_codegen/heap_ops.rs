// heap_ops.rs — インスタンスの塊の確保を機械語にした内部の関数（object_memory_plan.md D-25・3-23）
//
// 生成コードは `ar_init_runtime` が写した exe の確保の関数（`@_rt_malloc`・mimalloc の `mi_malloc`）を直接呼んで、インスタンスの塊を
// 作る（実行時の表を通さない）。関数が空のビルド（放した塊に印を書く debug・`obj_census`）と確保できなかったときは、今までの表の欄。
// 文字列の箱は `text_ops.rs`（`@_ar_text_new` / `@_ar_text_drop`）。
//
// - [`heap_helpers`]: 本体が使う内部の関数の定義（使ったものだけ）
//   - `@_ar_inst_new(ptr 記述, ptr 照合のセル, i64 可変の印, i64 語の数, i64 欄の数, i64 bit の並びの語の数, i64 flags の語, ptr 欄の並び) -> ptr`:
//     記述だけで作るインスタンス（実行時の表の欄 15 `ar_alloc_instance_desc` と同じ結果・3-23 の ⅱ）
// - [`GenCtx::call_inst_new`]: その呼び出しを出す

use super::{cb_gep, GenCtx, CB_ALLOC_INSTANCE_DESC};
use crate::interpreter::value::{block, prefix_layout, StaticClassDesc};

impl<'a> GenCtx<'a> {
    /// 記述 `@{g}`（`d`・既定値の無いクラス）だけでインスタンスを作る呼び出しを出し、結果のレジスタ（持っている番地か null）を返す。
    /// `checked` は照合のセルの引数（`ptr ..`）、`mut_bits` は可変の印の語 0。呼ぶ側から見た扱いは実行時の表の欄 15 と同じ（null なら
    /// 箇所のクラスを確かめる道へ回る・誤りを積まない）。
    ///
    /// 例: `%p = call ptr @_ar_inst_new(ptr @_cd0, ptr @_chk3, i64 1, i64 5, i64 2, i64 1, i64 0, ptr @_cds0)`
    pub(super) fn call_inst_new(&mut self, g: &str, d: &StaticClassDesc, checked: &str, mut_bits: u64) -> String {
        use crate::interpreter::value::{DESC_LAYOUT, DESC_NO_DEFAULTS};
        debug_assert_eq!(d.flags & (DESC_LAYOUT | DESC_NO_DEFAULTS), DESC_LAYOUT | DESC_NO_DEFAULTS, "made from its descriptor");
        let s = &d.shape;
        assert!(s.slots == 0 || s.ext >= 1, "a class with fields has the mutability words");
        assert!(s.words >= block::HEAD_WORDS, "an instance block has at least the head words");
        let fl = (s.inst_flags >> block::FLAGS_DOWN) as u64;
        // 欄の並びの定数は、記述が並びを持つときだけ（`class_descs_ir` と同じ条件。持たなければ記述の欄の並びも null）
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
}

/// 本体 `fn_defs` が使う、確保の内部の関数の定義（使わなければ空）。
pub(super) fn heap_helpers(fn_defs: &str) -> String {
    let mut out = String::new();
    if fn_defs.contains("@_ar_inst_new(") {
        out.push_str(&inst_new_helper());
    }
    out
}

/// `@_ar_inst_new` の定義。`InstanceData::new_from_desc`（`InstRef::alloc` に接頭部のクラス空で渡す形）と同じ塊を作る:
/// [bit の並び（`ext` 語・0、欄があれば語 0 を可変の印）][接頭部（クラス空・塊・大きさ・欄の並び）][塊（語 0 は参照の数 1・語 1 は記述・
/// 語 2 は flags・欄の無いクラスは残りの語も 0・欄の語は書かない）]。
/// 照合のセルが記述を覚えていない・誤りが積まれていれば null（表の欄 15 と同じ条件・記述の印は呼ぶ側がコンパイル時に確かめた）。
/// 確保の関数が空か確保できなければ表の欄 15。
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

; 記述だけでインスタンスを作る（実行時の表の `ar_alloc_instance_desc` を機械語にしたもの・object_memory_plan.md 3-23 の ⅱ）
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
