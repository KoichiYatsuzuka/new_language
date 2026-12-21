// alloc.rs — exe のアロケータ（feature `fast_alloc`・copy_alloc_speed_plan.md 5-1・speed_plan.md 2-25）。中身は mimalloc。
//
// `mimalloc` クレートの `GlobalAlloc` は、全部の確保を境界を指定する入口（`mi_malloc_aligned`）で行う。今の版（mimalloc 3.3）のこの入口は、
// 大きさの区分が 2 のべきでないとき（48・80・96 バイトなど）、その区分の空きが無ければ、境界の分だけ余分に足した**1 つ大きい区分**から
// 確保する。確保と解放を繰り返すだけの使い方（リストを作って捨てる）では、返ってきたブロックが大きい区分に入るので、もとの区分の空きはいつまでも
// できず、毎回この低速パス（と大きいブロック）を使い続けた。
// 境界が 16 バイト以下なら、ふつうの入口（`mi_malloc`）が境界を保証する（mimalloc は、大きさが 16 バイト以上のブロックを 16 バイトの境界に、
// 8 バイト以上のブロックを 8 バイトの境界に置く）。`Layout` の境界はほとんど 8 なので、こちらを使う。

use std::alloc::{GlobalAlloc, Layout};
use std::ffi::c_void;

extern "C" {
    fn mi_malloc(size: usize) -> *mut c_void;
    fn mi_zalloc(size: usize) -> *mut c_void;
    fn mi_realloc(p: *mut c_void, new_size: usize) -> *mut c_void;
    fn mi_free(p: *mut c_void);
}

/// オブジェクトのボックスを確保する関数（`size` バイト・8 バイト境界）。
pub(crate) type ObjMalloc = unsafe extern "C" fn(usize) -> *mut c_void;
/// オブジェクトのボックスを放す関数。
pub(crate) type ObjFree = unsafe extern "C" fn(*mut c_void);

/// コンパイル済みモジュールの生成コードが直接呼ぶ、mimalloc の確保と解放の入口（実行時の表の `obj_malloc`・`obj_free`・object_memory_plan.md D-25・
/// 3-23）。exe のボックス（文字列のボックス・インスタンスのブロック）は [`Alloc`] がふつうの入口（`mi_malloc`）で取り、`mi_free` で返すので、生成コードが
/// 同じ入口で作ったボックスを exe が放してよく、逆もよい。
/// ⚠ 放したブロックにフラグを書くビルド（debug・feature `obj_census`: `obj_census::POISON_ON`）では空にして、生成コードに表の経路（数える・フラグを書く・
///   返さない）を通させる。
pub(crate) const OBJ_ALLOC_FNS: (Option<ObjMalloc>, Option<ObjFree>) = match crate::obj_census::POISON_ON {
    true => (None, None),
    false => (Some(mi_malloc as ObjMalloc), Some(mi_free as ObjFree)),
};

/// ふつうの入口が保証する境界（mimalloc の `MI_MAX_ALIGN_SIZE`）。
const NATURAL_ALIGN: usize = 16;

/// `size` バイトを `align` の境界に置くのに、ふつうの入口で足りるか。
#[inline(always)]
const fn natural(size: usize, align: usize) -> bool {
    align <= NATURAL_ALIGN && align <= size
}

/// mimalloc（モジュールの doc）。
pub struct Alloc;

// SAFETY: 確保・解放はどれも mimalloc の関数で、`Layout` の境界は `natural` の条件かクレートの入口が保証する。解放はどちらの入口のブロックでも
// `mi_free` でよい（mimalloc の約束）。
unsafe impl GlobalAlloc for Alloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match natural(layout.size(), layout.align()) {
            true => mi_malloc(layout.size()).cast(),
            false => mimalloc::MiMalloc.alloc(layout),
        }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        match natural(layout.size(), layout.align()) {
            true => mi_zalloc(layout.size()).cast(),
            false => mimalloc::MiMalloc.alloc_zeroed(layout),
        }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        mimalloc::MiMalloc.dealloc(ptr, layout);
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        match natural(new_size, layout.align()) {
            true => mi_realloc(ptr.cast(), new_size).cast(),
            false => mimalloc::MiMalloc.realloc(ptr, layout, new_size),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 大きさと境界の組の全部で、境界どおり・書ける・伸縮しても中身が残る。
    #[test]
    fn blocks_are_aligned_and_keep_their_contents() {
        for align in [1usize, 2, 4, 8, 16, 32, 64, 4096] {
            for size in [1usize, 7, 8, 15, 16, 24, 40, 48, 56, 72, 80, 96, 112, 144, 200, 1000, 5000, 70_000] {
                let layout = Layout::from_size_align(size, align).unwrap();
                // SAFETY: 確保した大きさの中だけを読み書きし、同じ `Layout`（伸縮の後は新しい大きさ）で解放する
                unsafe {
                    let z = Alloc.alloc_zeroed(layout);
                    assert!(!z.is_null() && z as usize % align == 0, "{size} {align}");
                    assert!((0..size).all(|i| *z.add(i) == 0));
                    let blocks: Vec<*mut u8> = (0..20).map(|_| Alloc.alloc(layout)).collect();
                    for (k, p) in blocks.iter().enumerate() {
                        assert!(!p.is_null() && *p as usize % align == 0, "{size} {align}");
                        std::ptr::write_bytes(*p, k as u8, size);
                    }
                    for (k, p) in blocks.into_iter().enumerate() {
                        let new = if k % 2 == 0 { size * 2 + 3 } else { (size / 2).max(1) };
                        let q = Alloc.realloc(p, layout, new);
                        assert!(!q.is_null() && q as usize % align == 0, "{size} -> {new} {align}");
                        assert!((0..size.min(new)).all(|i| *q.add(i) == k as u8));
                        Alloc.dealloc(q, Layout::from_size_align(new, align).unwrap());
                    }
                    Alloc.dealloc(z, layout);
                }
            }
        }
    }
}
