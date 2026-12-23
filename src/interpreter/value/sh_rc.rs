// value/sh_rc.rs — 不変の値を指す、共有中のフラグを持てる参照 `ShRc<T>`（object_memory_plan.md 2-10・D-1・D-2）。
//
// タプル・`frozenset`・`bytes`・スライスは作った後に中身を変えないので、借用のフラグは要らず、参照カウントだけを持つ。以前は `Rc` で
// 数えていたため共有中のフラグ（D-2）を立てられず、非同期タスクと `mut` の値を共有すると、要素のタプルなどを 2 つのスレッドが同時に
// 増減して数が壊れた（2-7 の行の「残り」）。⇒ `list` / `dict`（`coll_ref.rs`）と同じブロックにし、管理用の 8 バイトで数える:
//
// ```text
// バイト 0〜7   管理用の 8 バイト（D-1・`inst_ref::mgmt` と同じ bit。借用の bit は使わない）
// バイト 8〜15   組み込みの型記述子のポインタ（D-13・`ClassPtr::builtin("tuple")` など）
// バイト 16〜 中身（`T`）
// ```
//
// ⚠ 弱い参照は無い（D-3）。`Rc` と同じ 8 バイトで、ブロックの頭も `Rc` と同じ 16 バイト。
// ⚠ 参照カウントの増減は、共有中の bit が立っていなければ原子的でない命令（`Rc` と同じ）。⇒ `Send` / `Sync` でない。
// ⚠ 中身を書き換える経路は無い（`get_mut` は参照カウントが 1 で共有中でないときだけ）。

use std::marker::PhantomData;
use std::ptr::NonNull;

use super::class_ptr::ClassPtr;
use super::inst_ref::mgmt;
use crate::thread_stack;

/// ブロックの配列。⚠ この型への参照は作らない（バイト 0〜7 を覆う参照が、ほかのスレッドの原子的な書き込みと重なる）。
#[repr(C)]
struct ShBlock<T> {
    /// バイト 0〜7: 管理用の 8 バイト（D-1）
    word: u64,
    /// バイト 8〜15: 組み込みの型記述子のポインタ（D-13）
    desc: usize,
    /// バイト 16〜: 中身
    data: T,
}

/// 中身の型ごとの組み込みの型記述子（D-13）と、共有中のフラグをたどる走査（D-2）。
pub trait ShKind: 'static {
    /// 組み込みの型記述子（プロセスで 1 つ）。
    fn desc() -> ClassPtr;
    /// 中の値すべてに共有中のフラグを立てる（`super::share_mark`）。フラグを新しく立てたときに 1 回だけ呼ぶ。
    fn mark_contents(&self);
    /// 共有中の値の最後の参照を捨てるとき、中身を捨てずに残すか（2-10 の ⅳ）。中身がフラグを持てない参照（ほかの所と共有する
    /// AST の `Rc` など）を持つ型だけ真にする（ほかのスレッドで捨てると、その参照カウントが競合する）。
    const KEEP_WHEN_SHARED: bool = false;
    /// 中にいくらでも深く値を持てるか（タプル・frozenset）。真なら、捨てるときにスタックの残りを見る（open_bugs.md の #59）。
    const NESTS: bool = false;
}

/// 不変の値 `T` への参照（共有）。`Value::Tuple` / `Value::FrozenSet` / `Value::Bytes` / `Value::Slice` の中身。
///
/// メンバー:
/// - `block`（`NonNull<ShBlock<T>>`・private）: ブロック（バイト 0〜7 が管理用の 8 バイト）のポインタ
///
/// 関数:
/// - [`Self::new`]: 参照カウント 1 の参照を作る　`clone`（`Clone`）: 参照を 1 つ増やす（中身は写さない）
/// - `Deref`: 中身を読む　[`Self::get_mut`]: ほかに持ち主がいないときだけ中身を書く
/// - [`Self::ptr_eq`] / [`Self::addr`]: 同一性　[`Self::strong_count`]: 参照カウント
/// - [`Self::mark_shared`] / [`Self::is_shared`]: 共有中のフラグ（D-2）
///
/// 例:
/// ```ignore
/// let t = ShRc::new(TupleData::new(vec![Value::Int(1)]));
/// let u = t.clone();
/// assert!(ShRc::ptr_eq(&t, &u) && t.len() == 1);
/// ```
pub struct ShRc<T: ShKind> {
    block: NonNull<ShBlock<T>>,
    _not_send: PhantomData<*mut T>,
}

impl<T: ShKind> ShRc<T> {
    /// 作った中身 `data` から、参照カウント 1 の参照を作る（ブロックを 1 回で確保する）。
    #[inline]
    pub fn new(data: T) -> Self {
        let block = Box::new(ShBlock { word: 1, desc: T::desc().addr(), data });
        // SAFETY: `Box::into_raw` は null でない
        let block = unsafe { NonNull::new_unchecked(Box::into_raw(block)) };
        ShRc { block, _not_send: PhantomData }
    }

    #[inline(always)]
    fn word_ptr(&self) -> *mut u64 {
        // SAFETY: ブロックは生きている確保。スロットのポインタを求めるだけ（参照は作らない）
        unsafe { std::ptr::addr_of_mut!((*self.block.as_ptr()).word) }
    }

    #[inline(always)]
    fn data_ptr(&self) -> *mut T {
        // SAFETY: 同上
        unsafe { std::ptr::addr_of_mut!((*self.block.as_ptr()).data) }
    }

    /// 共有中の bit を立て、新しく立てたら中の値もたどる（D-2）。
    ///
    /// 例: `Value::Tuple(t) => t.mark_shared(),`
    #[inline]
    pub(crate) fn mark_shared(&self) {
        if mgmt::mark(self.word_ptr()) {
            (**self).mark_contents();
        }
    }

    /// 共有中の bit が立っているか。
    #[inline]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_shared(&self) -> bool {
        mgmt::load(self.word_ptr()) & mgmt::SHARED != 0
    }

    /// ほかに持ち主がいない（参照カウント 1・共有中でない）なら中身への `&mut`（`Rc::get_mut` と同じ）。
    ///
    /// 例: `if let Some(t) = ShRc::get_mut(&mut rc) { t.values.push(v) }`
    #[inline]
    #[allow(dead_code)]
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        if mgmt::load(this.word_ptr()) & (mgmt::SHARED | mgmt::COUNT) != 1 {
            return None;
        }
        // SAFETY: ほかに参照は無く、`&mut self` が借りている間は増えない
        Some(unsafe { &mut *this.data_ptr() })
    }

    /// `a` と `b` が同じ中身を指すか（`===`・コピーの判定）。
    #[inline]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        a.block == b.block
    }

    /// 同一性の鍵（ブロックのポインタ）。⚠ 解放した後は別の値が同じ値を使いうるので、生かしている間だけ鍵にすること。
    #[inline]
    pub fn addr(&self) -> usize {
        self.block.as_ptr() as usize
    }

    /// 中身を `data` に置き換える（中身が空のコピーを先に作り、後で入れる・`copy_flat`）。
    ///
    /// # Safety
    /// 作ってからまだ誰も中身を読んでいないこと（`Deref` の参照が生きていないこと）。
    pub(super) unsafe fn fill(&self, data: T) {
        // SAFETY: 呼ぶ側の約束（中身への参照は無い）。ブロックは生きている
        unsafe { *self.data_ptr() = data }
    }

    /// 参照カウント。
    #[inline]
    #[allow(dead_code)]
    pub fn strong_count(this: &Self) -> usize {
        (mgmt::load(this.word_ptr()) & mgmt::COUNT) as usize
    }

    /// ブロックのバイト 0〜7（管理用の 8 バイト）のポインタ（生成コードの持つポインタ・タグ付きのスロットの中身・object_memory_plan.md 3-27 の ⅰ）。
    #[inline]
    pub(crate) fn block_ptr(&self) -> *mut u64 {
        self.word_ptr()
    }

    /// ブロックの先頭へのポインタ `p` が持つ参照を 1 つ受け取って参照にする（参照カウントは変えない）。
    ///
    /// # Safety
    /// `p` は生きている型 `T` のブロックの [`Self::block_ptr`] で、呼ぶ側が参照を 1 つ持っていること（その参照は返す値が持つ）。
    #[inline]
    pub(crate) unsafe fn adopt_block(p: *mut u64) -> Self {
        // SAFETY: 呼ぶ側の約束。バイト 0〜7 はブロックの先頭（`repr(C)`）
        ShRc { block: unsafe { NonNull::new_unchecked(p.cast::<ShBlock<T>>()) }, _not_send: PhantomData }
    }

    /// 最後の参照を捨てるときの、中身を捨てて確保を返す経路。
    ///
    /// # Safety
    /// `self` が最後の参照であること。
    #[inline]
    unsafe fn free(&mut self) {
        // 深くつながった値は再帰せずに捨てる（open_bugs.md の #59・定数なので、中に値を持たない型では消える）
        if T::NESTS && thread_stack::nearly_full() {
            // SAFETY: 最後の参照を渡す（`self` はこの後使われない）
            return unsafe { Self::free_flat(self.block) };
        }
        // SAFETY: 呼ぶ側の約束
        unsafe { self.free_now() }
    }

    /// 最後の参照 `block` を、再帰せずに捨てる。⚠ `free` に書くと、普通の解放が遅くなる（退避するレジスタが増える）。
    ///
    /// # Safety
    /// [`Self::free`] と同じ。
    #[cold]
    #[inline(never)]
    unsafe fn free_flat(block: NonNull<ShBlock<T>>) {
        let mut last = std::mem::ManuallyDrop::new(ShRc { block, _not_send: PhantomData });
        // SAFETY: 呼ぶ側の約束（最後の参照）
        thread_stack::flat(move || unsafe { last.free_now() });
    }

    /// [`Self::free`] の本体（スタックの残りを見ない）。
    ///
    /// # Safety
    /// [`Self::free`] と同じ。
    #[inline(always)]
    unsafe fn free_now(&mut self) {
        // 中身を残す型（`ShKind::KEEP_WHEN_SHARED`）は、共有中なら捨てない（定数なので、ほかの型では消える）
        if T::KEEP_WHEN_SHARED && mgmt::load(self.word_ptr()) & mgmt::SHARED != 0 {
            return;
        }
        // SAFETY: 最後の参照。ブロックは `new` が `Box` で確保した
        drop(unsafe { Box::from_raw(self.block.as_ptr()) });
    }
}

impl<T: ShKind> std::ops::Deref for ShRc<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        // SAFETY: 中身は作った後に変えない（`get_mut` はほかに参照が無いときだけ）。参照は生きている
        unsafe { &*self.data_ptr() }
    }
}

impl<T: ShKind> Clone for ShRc<T> {
    /// 参照を 1 つ増やす（中身は写さない）。
    #[inline]
    fn clone(&self) -> Self {
        mgmt::inc(self.word_ptr());
        ShRc { block: self.block, _not_send: PhantomData }
    }
}

impl<T: ShKind> Drop for ShRc<T> {
    /// 参照を 1 つ減らし、0 になったら中身を捨てる（[`ShRc::free`]）。
    #[inline]
    fn drop(&mut self) {
        if mgmt::dec_is_last(self.word_ptr()) {
            // SAFETY: 最後の参照
            unsafe { self.free() }
        }
    }
}

impl<T: ShKind + std::fmt::Debug> std::fmt::Debug for ShRc<T> {
    /// 包む前（`Rc` の `Debug`）と同じく中身を出す。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

impl<T: ShKind> AsRef<T> for ShRc<T> {
    #[inline]
    fn as_ref(&self) -> &T {
        self
    }
}

impl<T: ShKind> From<T> for ShRc<T> {
    #[inline]
    fn from(data: T) -> Self {
        ShRc::new(data)
    }
}

// ---------------------------------------------------------------------------
// bytes
// ---------------------------------------------------------------------------

/// `bytes` の中身（作った後に変えないバイト列）。[`SharedBytes`] が指す。
///
/// ⚠ レイアウトは決めてある（`repr(C)`・object_memory_plan.md 3-27 の ⅵ）: 先頭の 8 バイトがバイト列の先頭のポインタ、続く 8 バイトが長さ。
/// 生成コードはブロックのバイト 16〜23（[`BYTES_PTR_OFFSET`]）と 24〜31（[`BYTES_LEN_OFFSET`]）を読む。中身は `Box<[u8]>` から分けた 2 つで、
/// 捨てるときに `Box` へ戻す。
#[repr(C)]
pub struct BytesData {
    ptr: NonNull<u8>,
    len: usize,
}

/// ブロックの先頭から、バイト列の先頭のポインタと長さまでのバイト数（生成コードが読む・ブロックの頭は 16 バイト）。
#[allow(dead_code)]
pub(crate) const BYTES_PTR_OFFSET: usize = 16 + std::mem::offset_of!(BytesData, ptr);
#[allow(dead_code)]
pub(crate) const BYTES_LEN_OFFSET: usize = 16 + std::mem::offset_of!(BytesData, len);
// 生成コードが読むのは 64 bit のときだけ（VS Code 拡張の wasm は 32 bit で、コンパイル済みコードを持たない）
#[cfg(target_pointer_width = "64")]
const _: () = assert!(BYTES_PTR_OFFSET == 16 && BYTES_LEN_OFFSET == 24);

// SAFETY: 中身は作った後に変えないバイト列で、`BytesData` だけが持つ（`Box<[u8]>` と同じ）
unsafe impl Send for BytesData {}
// SAFETY: 同上（読むだけ）
unsafe impl Sync for BytesData {}

impl BytesData {
    fn new(b: Box<[u8]>) -> Self {
        let len = b.len();
        // SAFETY: `Box::into_raw` は null でない（空でも並びのぶら下がりのポインタ）
        let ptr = unsafe { NonNull::new_unchecked(Box::into_raw(b) as *mut u8) };
        BytesData { ptr, len }
    }

    #[inline(always)]
    fn as_slice(&self) -> &[u8] {
        // SAFETY: `new` が分けた `Box<[u8]>` の先頭と長さ（捨てるまで生きている）
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }
}

impl Drop for BytesData {
    fn drop(&mut self) {
        // SAFETY: `new` が `Box::into_raw` で分けたものを 1 回だけ戻す
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.ptr.as_ptr(), self.len)) });
    }
}

impl std::fmt::Debug for BytesData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("BytesData").field(&self.as_slice()).finish()
    }
}

impl ShKind for BytesData {
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: std::sync::OnceLock<ClassPtr> = std::sync::OnceLock::new();
        *DESC.get_or_init(|| ClassPtr::builtin("bytes"))
    }
    /// 中に値を持たない。
    fn mark_contents(&self) {}
}

/// `Value::Bytes` の中身: 不変のバイト列への参照（[`ShRc`]）。`&**b` / `b.len()` / `b[..]` で `[u8]` として読む（以前の
/// `Rc<[u8]>` と同じ書き方）。
///
/// 例: `let b = SharedBytes::from(vec![1u8, 2]); assert_eq!(&*b, &[1, 2]);`
#[derive(Clone, Debug)]
pub struct SharedBytes(ShRc<BytesData>);

impl SharedBytes {
    /// 共有中の bit を立てる（D-2）。
    #[inline]
    pub(crate) fn mark_shared(&self) {
        self.0.mark_shared()
    }

    /// `a` と `b` が同じ中身を指すか。
    #[inline]
    #[allow(dead_code)]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        ShRc::ptr_eq(&a.0, &b.0)
    }

    /// 共有中の bit が立っているか。
    #[inline]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_shared(&self) -> bool {
        self.0.is_shared()
    }

    /// 同一性の鍵（ブロックのポインタ）。
    #[inline]
    pub fn addr(&self) -> usize {
        self.0.addr()
    }

    /// ブロックのバイト 0〜7 のポインタ（[`ShRc::block_ptr`]）。
    #[inline]
    pub(crate) fn block_ptr(&self) -> *mut u64 {
        self.0.block_ptr()
    }

    /// ポインタが持つ参照を受け取る（[`ShRc::adopt_block`]）。
    ///
    /// # Safety
    /// [`ShRc::adopt_block`] と同じ。
    #[inline]
    pub(crate) unsafe fn adopt_block(p: *mut u64) -> Self {
        // SAFETY: 呼ぶ側の約束
        SharedBytes(unsafe { ShRc::adopt_block(p) })
    }
}

impl std::ops::Deref for SharedBytes {
    type Target = [u8];
    #[inline(always)]
    fn deref(&self) -> &[u8] {
        self.0.as_slice()
    }
}

/// 比べ方は中身（以前の `Rc<[u8]>` と同じ）。
impl PartialEq for SharedBytes {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        **self == **other
    }
}

impl Eq for SharedBytes {}

impl PartialOrd for SharedBytes {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SharedBytes {
    #[inline]
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        (**self).cmp(&**other)
    }
}

impl std::hash::Hash for SharedBytes {
    #[inline]
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (**self).hash(state)
    }
}

impl AsRef<[u8]> for SharedBytes {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl From<Box<[u8]>> for SharedBytes {
    #[inline]
    fn from(b: Box<[u8]>) -> Self {
        SharedBytes(ShRc::new(BytesData::new(b)))
    }
}

impl From<Vec<u8>> for SharedBytes {
    #[inline]
    fn from(b: Vec<u8>) -> Self {
        Self::from(b.into_boxed_slice())
    }
}

impl From<&[u8]> for SharedBytes {
    #[inline]
    fn from(b: &[u8]) -> Self {
        Self::from(Box::<[u8]>::from(b))
    }
}

impl<const N: usize> From<&[u8; N]> for SharedBytes {
    #[inline]
    fn from(b: &[u8; N]) -> Self {
        Self::from(&b[..])
    }
}

#[cfg(test)]
#[path = "sh_rc/tests.rs"]
mod tests;
