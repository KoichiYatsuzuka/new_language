// value/list_data/obj_run.rs — `list[クラス]` のポインタの配列 `ObjRun`（object_memory_plan.md 3-1 の ⅲ の ④・3-11 の ⅴ）。
//
// ポインタの配列（`InstRef` のレイアウト）を、共有の数を持つ頭 [`ObjBuf`] に置き、生成コードの `for` の入口（`native_api` の
// `iter_begin_pinned`）が要素を写さずに配列ごと共有できるようにする（書き込みの前に共有していれば配列を写す・写して書く）。
//
// 頭は `repr(C)` でレイアウトを決めてある（共有の数・領域のポインタ・長さ・容量）。生成コードは `list` のブロックのタグ（`Store::Obj` = 3）の次の 8 バイトから
// 頭のポインタを読み、決まった位置から長さ・領域のポインタを読む（[`OBJ_BUF_PTR_OFFSET`] / [`OBJ_BUF_LEN_OFFSET`]・3-11 の ⅴ）。
// ⚠ 以前（〜3-11 の ⅳ）は `Arc<Vec<InstRef>>` で、`Vec` のスロットのレイアウトも `Arc` の頭の並びも決まっていないので生成コードから読めなかった。
//
// ⚠ 共有するのは `for` の入口の写しだけ。`list` のコピー（`Clone`）は今までどおり要素の参照を 1 つずつ足した別の配列にする:
//   インスタンスの参照カウントを見てコピーを省く判定（`is_unshared` など）は、並びを共有すると数が減って見え、誤って省く。`for` の入口の
//   コピーはループ変数を属性の読み書きとレシーバにしか使わない（値として外へ出ない）ので、参照カウントが見えるのは並びの参照だけで足りる。
// ⚠ 共有の数は原子的: 共有中の `list`（非同期タスクへ `mut` で渡したオブジェクト）は、2 つのスレッドが同時に `for` の入口を通りうる。書く側の
//   確かめは原子的な読み 1 回で、書くたびに原子的な書き換えはしない（`Arc` のときと同じ）。

use std::ptr::NonNull;
use std::sync::atomic::{fence, AtomicUsize, Ordering};

use super::super::InstRef;

/// ポインタの配列の頭（[`ObjRun`] / [`ObjShare`] が指す・`repr(C)`）。
///
/// メンバー:
/// - `shares`: 持ち主の数（`ObjRun` 1 つと、`for` の入口が共有した [`ObjShare`] の数）。0 になったら要素と領域を捨てる
/// - `ptr` / `len` / `cap`: 要素の領域（`Vec<InstRef>` から引き取ったポインタ・要素の数・容量）
#[repr(C)]
pub(crate) struct ObjBuf {
    shares: AtomicUsize,
    ptr: NonNull<InstRef>,
    len: usize,
    cap: usize,
}

/// [`ObjBuf`] の中の、共有の数の位置（バイト）。
pub(crate) const OBJ_BUF_SHARES_OFFSET: usize = std::mem::offset_of!(ObjBuf, shares);
/// [`ObjBuf`] の中の、領域の先頭のポインタの位置（バイト）。
pub(crate) const OBJ_BUF_PTR_OFFSET: usize = std::mem::offset_of!(ObjBuf, ptr);
/// [`ObjBuf`] の中の、要素の数の位置（バイト）。
pub(crate) const OBJ_BUF_LEN_OFFSET: usize = std::mem::offset_of!(ObjBuf, len);
/// [`ObjBuf`] の中の、容量の位置（バイト）。
pub(crate) const OBJ_BUF_CAP_OFFSET: usize = std::mem::offset_of!(ObjBuf, cap);

impl ObjBuf {
    /// `v` の領域を引き取った頭を確保する（共有の数 1）。
    fn alloc(v: Vec<InstRef>) -> NonNull<ObjBuf> {
        let mut v = std::mem::ManuallyDrop::new(v);
        let (len, cap) = (v.len(), v.capacity());
        // SAFETY: `Vec::as_mut_ptr` は空でない（容量 0 なら dangling）
        let ptr = unsafe { NonNull::new_unchecked(v.as_mut_ptr()) };
        let b = Box::new(ObjBuf { shares: AtomicUsize::new(1), ptr, len, cap });
        // SAFETY: `Box::into_raw` は空でない
        unsafe { NonNull::new_unchecked(Box::into_raw(b)) }
    }

    /// 頭 `p` の持ち主を 1 つ減らし、最後なら要素と領域と頭を捨てる。
    ///
    /// # Safety
    /// `p` は [`ObjBuf::alloc`] で作った頭で、呼ぶ側がその持ち主の 1 つ（この後 `p` を使わない）。
    unsafe fn release(p: NonNull<ObjBuf>) {
        // SAFETY: 呼ぶ側が持ち主の 1 つなので、頭はまだ生きている
        if unsafe { p.as_ref() }.shares.fetch_sub(1, Ordering::Release) != 1 {
            return;
        }
        // ほかの持ち主が捨てた（`Release` の減算）後で中身を捨てる
        fence(Ordering::Acquire);
        // SAFETY: 最後の持ち主。頭は `Box` で、領域は `Vec` から引き取ったもの
        let b = unsafe { Box::from_raw(p.as_ptr()) };
        drop(unsafe { Vec::from_raw_parts(b.ptr.as_ptr(), b.len, b.cap) });
    }

    /// 要素の配列（先頭の `len` 個）。
    #[inline(always)]
    fn items(&self) -> &[InstRef] {
        // SAFETY: 先頭の `len` 個は書いてある
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

/// `list[クラス]` のポインタの配列（[`ObjBuf`] を指す・持ち主の 1 つ）。
///
/// 読むのは `Deref`（`&[InstRef]`）、書くのは [`ObjRun::with_vec`] / [`ObjRun::push`] / [`ObjRun::pop`] / [`ObjRun::slice_mut`]、
/// `for` の入口が共有するのは [`ObjRun::share`]。
///
/// 例:
/// ```ignore
/// let mut run = ObjRun::with_capacity(2);
/// run.push(inst);
/// let snap = run.share();        // 配列を写さずに共有する
/// run.pop();                     // 共有しているので、先に配列を写してから書く（共有した配列は変わらない）
/// ```
pub(super) struct ObjRun(NonNull<ObjBuf>);

impl ObjRun {
    /// 空の配列（要素 `n` 個分の領域を先に取る）。
    pub(super) fn with_capacity(n: usize) -> Self {
        Self::from_vec(Vec::with_capacity(n))
    }

    /// 参照の並び `items` から（領域を引き取る・写さない）。
    pub(super) fn from_vec(items: Vec<InstRef>) -> Self {
        ObjRun(ObjBuf::alloc(items))
    }

    #[inline(always)]
    fn buf(&self) -> &ObjBuf {
        // SAFETY: `self` が持ち主の 1 つなので頭は生きている
        unsafe { self.0.as_ref() }
    }

    /// 書く前に: `for` の入口と共有していれば、先に配列を写して自分の配列にする（要素の参照を 1 つずつ足す）。戻ったら持ち主は
    /// `self` だけ。
    #[inline(always)]
    fn unique(&mut self) -> &mut ObjBuf {
        if self.buf().shares.load(Ordering::Acquire) != 1 {
            self.unshare();
        }
        // SAFETY: 持ち主は `self` だけ（共有の数 1）で、`&mut self` が唯一の持ち主なので、ほかの誰も増やせない
        unsafe { self.0.as_mut() }
    }

    /// 共有している配列を写して自分の並びにする（[`Self::unique`] の低速パス）。
    #[cold]
    #[inline(never)]
    fn unshare(&mut self) {
        let fresh = ObjBuf::alloc(self.buf().items().to_vec());
        let old = std::mem::replace(&mut self.0, fresh);
        // SAFETY: `old` は `self` が持っていた持ち主の 1 つ（共有した側がまだ持つので、ここでは捨てない）
        unsafe { ObjBuf::release(old) };
    }

    /// 領域を `Vec` として `f` に渡す（容量を変える操作の経路）。共有していれば先に写す。`f` が戻ったら（パニックでも）`Vec` の今の
    /// 領域を引き取り直す。
    ///
    /// 例: `run.with_vec(|v| v.remove(0))`
    pub(super) fn with_vec<R>(&mut self, f: impl FnOnce(&mut Vec<InstRef>) -> R) -> R {
        /// 戻るときに `Vec` を頭へ書き戻す（`f` がパニックしても二重に解放しない）。
        struct Back<'a> {
            owner: &'a mut ObjBuf,
            v: std::mem::ManuallyDrop<Vec<InstRef>>,
        }
        impl Drop for Back<'_> {
            fn drop(&mut self) {
                self.owner.len = self.v.len();
                self.owner.cap = self.v.capacity();
                // SAFETY: `Vec::as_mut_ptr` は空でない
                self.owner.ptr = unsafe { NonNull::new_unchecked(self.v.as_mut_ptr()) };
            }
        }
        let owner = self.unique();
        // SAFETY: `ptr` / `len` / `cap` は `Vec` から引き取ったもの。`Back` が書き戻すまで頭はこの領域を捨てない
        let v = unsafe { Vec::from_raw_parts(owner.ptr.as_ptr(), owner.len, owner.cap) };
        let mut back = Back { owner, v: std::mem::ManuallyDrop::new(v) };
        f(&mut back.v)
    }

    /// 書くための要素の配列（共有していれば先に写す）。
    #[inline]
    pub(super) fn slice_mut(&mut self) -> &mut [InstRef] {
        let b = self.unique();
        // SAFETY: 先頭の `len` 個は書いてあり、持ち主は `self` だけ
        unsafe { std::slice::from_raw_parts_mut(b.ptr.as_ptr(), b.len) }
    }

    /// 末尾に足す（容量の内なら `Vec` に戻さずに書く）。
    #[inline]
    pub(super) fn push(&mut self, x: InstRef) {
        let b = self.unique();
        if b.len < b.cap {
            // SAFETY: `len < cap` なので領域の内
            unsafe { b.ptr.as_ptr().add(b.len).write(x) };
            b.len += 1;
        } else {
            self.with_vec(|v| v.push(x));
        }
    }

    /// 末尾を取り出す。
    #[inline]
    pub(super) fn pop(&mut self) -> Option<InstRef> {
        let b = self.unique();
        if b.len == 0 {
            return None;
        }
        b.len -= 1;
        // SAFETY: 取り出す前の `len - 1` は領域の内で、書いてある（長さを減らしたので二重に捨てない）
        Some(unsafe { b.ptr.as_ptr().add(b.len).read() })
    }

    /// 並びの中身を取り出す（共有していれば写す）。`Value` の配列に広げる経路が使う。
    pub(super) fn into_vec(mut self) -> Vec<InstRef> {
        let v = self.with_vec(std::mem::take);
        drop(self);
        v
    }

    /// 配列を写さずに共有する（`for` の入口のコピー・要素の参照カウントは変えない）。
    #[inline]
    pub(super) fn share(&self) -> ObjShare {
        self.buf().shares.fetch_add(1, Ordering::Relaxed);
        ObjShare(self.0)
    }
}

impl Drop for ObjRun {
    fn drop(&mut self) {
        // SAFETY: `self` は持ち主の 1 つで、この後使わない
        unsafe { ObjBuf::release(self.0) }
    }
}

impl Clone for ObjRun {
    /// 別の配列（要素の参照を 1 つずつ足す・モジュールの頭の説明）。
    fn clone(&self) -> Self {
        Self::from_vec(self.buf().items().to_vec())
    }
}

impl std::ops::Deref for ObjRun {
    type Target = [InstRef];
    #[inline(always)]
    fn deref(&self) -> &[InstRef] {
        self.buf().items()
    }
}

/// `for` の入口が共有したポインタの配列（[`ObjRun::share`] か、`Value` の配列から写した [`ObjShare::from_vec`]）。共有している間、`list` の
/// 側は並びを書かない（書く前に写す）ので、要素のポインタは動かない。読むのは `Deref`（`&[InstRef]`）。
pub struct ObjShare(NonNull<ObjBuf>);

impl ObjShare {
    /// 参照の並び `items` から（だれとも共有しない並び）。
    pub fn from_vec(items: Vec<InstRef>) -> Self {
        ObjShare(ObjBuf::alloc(items))
    }
}

impl Drop for ObjShare {
    fn drop(&mut self) {
        // SAFETY: `self` は持ち主の 1 つで、この後使わない
        unsafe { ObjBuf::release(self.0) }
    }
}

impl std::ops::Deref for ObjShare {
    type Target = [InstRef];
    #[inline(always)]
    fn deref(&self) -> &[InstRef] {
        // SAFETY: `self` が持ち主の 1 つなので頭は生きている
        unsafe { self.0.as_ref() }.items()
    }
}
