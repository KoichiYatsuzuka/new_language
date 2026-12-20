// value/list_data/num_vec.rs — `list[float]` / `list[int]` の数の配列 `NumVec`（object_memory_plan.md 3-3 の ⅰ）。
//
// 中身は `Vec<T>` と同じ（大域の確保器で取った領域・長さ・容量）だが、24 バイトのレイアウトを `repr(C)` で決めてある（`Vec` のスロットのレイアウトは
// 決まっていない）。生成コードが決まった位置から長さ・容量・領域のポインタを読み、容量の内なら要素を書いて長さを 1 つ足す
// （`llvm_codegen/coll_inline.rs`）。容量を超える追加・挿入・取り除きなどは、いったん `Vec` に戻して `Vec` のメソッドで行う
// （[`NumVec::with_vec`]）。
//
// ⚠ 生成コードが読む位置は [`NUM_VEC_PTR_OFFSET`] / [`NUM_VEC_LEN_OFFSET`] / [`NUM_VEC_CAP_OFFSET`]。スロットを並べ替えたら生成コードも
//   変わる（定数を通して読むので、書き直しは要らない）。

use std::ptr::NonNull;

/// 数の配列（要素は `f64` か `i64`・`Copy` で捨てる処理が要らない）。
///
/// メンバー:
/// - `ptr`（`NonNull<T>`）: 領域の先頭のポインタ（容量 0 なら領域を指さないポインタ。`Vec` と同じ）
/// - `len`（`usize`）: 要素の数
/// - `cap`（`usize`）: 領域に入る要素の数
///
/// 読むのは `Deref`（`&[T]`）、書くのは `DerefMut`（`&mut [T]`）・[`NumVec::push`] / [`NumVec::pop`] / [`NumVec::with_vec`]。
///
/// 例:
/// ```ignore
/// let mut xs: NumVec<f64> = NumVec::with_capacity(2);
/// xs.push(1.0);
/// xs.push(2.5);
/// assert_eq!(&xs[..], &[1.0, 2.5]);
/// xs.with_vec(|v| v.insert(0, 0.5));
/// assert_eq!(xs.len(), 3);
/// ```
#[repr(C)]
pub(crate) struct NumVec<T: Copy> {
    ptr: NonNull<T>,
    len: usize,
    cap: usize,
}

/// [`NumVec`] の中の、領域の先頭のポインタの位置（バイト）。
pub(crate) const NUM_VEC_PTR_OFFSET: usize = std::mem::offset_of!(NumVec<f64>, ptr);
/// [`NumVec`] の中の、要素の数の位置（バイト）。
pub(crate) const NUM_VEC_LEN_OFFSET: usize = std::mem::offset_of!(NumVec<f64>, len);
/// [`NumVec`] の中の、容量の位置（バイト）。
pub(crate) const NUM_VEC_CAP_OFFSET: usize = std::mem::offset_of!(NumVec<f64>, cap);

// SAFETY: `Vec<T>` と同じ（領域を 1 人で持つ）
unsafe impl<T: Copy + Send> Send for NumVec<T> {}
// SAFETY: `Vec<T>` と同じ
unsafe impl<T: Copy + Sync> Sync for NumVec<T> {}

impl<T: Copy> NumVec<T> {
    /// 空の配列（要素 `n` 個分の領域を先に取る）。
    pub(crate) fn with_capacity(n: usize) -> Self {
        Self::from_vec(Vec::with_capacity(n))
    }

    /// `Vec` の領域をそのまま引き取る（写さない）。
    pub(crate) fn from_vec(v: Vec<T>) -> Self {
        let mut v = std::mem::ManuallyDrop::new(v);
        let (len, cap) = (v.len(), v.capacity());
        // SAFETY: `Vec::as_mut_ptr` は空でない（容量 0 なら dangling）
        let ptr = unsafe { NonNull::new_unchecked(v.as_mut_ptr()) };
        NumVec { ptr, len, cap }
    }

    /// 領域を `Vec` として `f` に渡す（容量を変える操作の経路）。`f` が戻ったら（パニックでも）`Vec` の今の領域を引き取り直す。
    ///
    /// 例: `xs.with_vec(|v| v.remove(0))`
    pub(crate) fn with_vec<R>(&mut self, f: impl FnOnce(&mut Vec<T>) -> R) -> R {
        /// 戻るときに `Vec` を `NumVec` へ書き戻す（`f` がパニックしても二重に解放しない）。
        struct Back<'a, T: Copy> {
            owner: &'a mut NumVec<T>,
            v: std::mem::ManuallyDrop<Vec<T>>,
        }
        impl<T: Copy> Drop for Back<'_, T> {
            fn drop(&mut self) {
                self.owner.len = self.v.len();
                self.owner.cap = self.v.capacity();
                // SAFETY: `Vec::as_mut_ptr` は空でない
                self.owner.ptr = unsafe { NonNull::new_unchecked(self.v.as_mut_ptr()) };
            }
        }
        // SAFETY: `ptr` / `len` / `cap` は `Vec` から引き取ったもの（大域の確保器・`T` のレイアウト）。`Back` が書き戻すまで `self` は
        //         この `Vec` の領域を捨てない
        let v = unsafe { Vec::from_raw_parts(self.ptr.as_ptr(), self.len, self.cap) };
        let mut back = Back { owner: self, v: std::mem::ManuallyDrop::new(v) };
        f(&mut back.v)
    }

    /// 末尾に足す（容量の内なら `Vec` に戻さずに書く）。
    #[inline]
    pub(crate) fn push(&mut self, x: T) {
        if self.len < self.cap {
            // SAFETY: `len < cap` なので領域の内
            unsafe { self.ptr.as_ptr().add(self.len).write(x) };
            self.len += 1;
        } else {
            self.with_vec(|v| v.push(x));
        }
    }

    /// 末尾を取り出す。
    #[inline]
    pub(crate) fn pop(&mut self) -> Option<T> {
        if self.len == 0 {
            return None;
        }
        self.len -= 1;
        // SAFETY: 取り出す前の `len - 1` は領域の内で、書いてある
        Some(unsafe { self.ptr.as_ptr().add(self.len).read() })
    }

    /// 位置 `i`（範囲の内）の要素を取り除いて返す（残りの順は保つ）。
    pub(crate) fn remove(&mut self, i: usize) -> T {
        self.with_vec(|v| v.remove(i))
    }

    /// 領域の容量。
    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.cap
    }
}

impl<T: Copy> Drop for NumVec<T> {
    fn drop(&mut self) {
        // SAFETY: `Vec` から引き取った領域を、同じ形の `Vec` として捨てる（要素は `Copy` なので捨てる処理は無い）
        drop(unsafe { Vec::from_raw_parts(self.ptr.as_ptr(), self.len, self.cap) });
    }
}

impl<T: Copy> std::ops::Deref for NumVec<T> {
    type Target = [T];
    #[inline(always)]
    fn deref(&self) -> &[T] {
        // SAFETY: 先頭の `len` 個は書いてある
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl<T: Copy> std::ops::DerefMut for NumVec<T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: 先頭の `len` 個は書いてあり、`&mut self` が唯一の持ち主
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }
}

impl<T: Copy> Clone for NumVec<T> {
    fn clone(&self) -> Self {
        // `Vec::clone` と同じく、容量は要素の数にそろえる
        Self::from_vec(self.to_vec())
    }
}

impl<T: Copy> From<Vec<T>> for NumVec<T> {
    fn from(v: Vec<T>) -> Self {
        Self::from_vec(v)
    }
}

impl<T: Copy> FromIterator<T> for NumVec<T> {
    fn from_iter<I: IntoIterator<Item = T>>(it: I) -> Self {
        Self::from_vec(it.into_iter().collect())
    }
}
