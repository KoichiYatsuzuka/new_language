// value/coll_ref.rs — `list` / `dict` を指す型 `ListRef` / `DictRef`（object_memory_plan.md 1-2・2-4 の ② ⅳ・D-5）。
//
// `Value::List` / `Value::Dict` が持つ「中身への参照」を型に包み、参照の数・借用・同一性・生成の操作をすべてこの型の
// メソッドに集める（インスタンスの `InstRef`〔`inst_ref.rs`〕と同じ形）。
//
// 中身は 1 回の確保の塊に置く（D-5・2-4 の ② ⅳ）:
//
// ```text
// 語 0   管理用の語（D-1: 参照の数・借用の印・`inst_ref::mgmt` と同じ bit）
// 語 1   組み込みの型の記述の番地（D-13・`ClassPtr::builtin("list")` / `("dict")`）
// 語 2〜 中身（`ListData` / `DictData`）
// ```
//
// ⚠ 以前（〜2-4 の ② ⅲ）は `Rc<RefCell<..>>` で、塊の頭が `Rc` の 2 語（強い参照・弱い参照）と `RefCell` の借用の語だった。
//   弱い参照は無くした（D-3）。空の `list` 1 つの確保が 64 → 48 バイト。
// ⚠ 参照の数・借用の増減は原子的でない命令（`Rc` / `RefCell` と同じ・共有中の bit は 2-7）。⇒ `Send` / `Sync` でない。
// ⚠ 語 0 は**この型だけが読み書きする**（中身への参照は語 2 から先だけを覆う）。
// ⚠ 中身の並び（語 2 から先）はまだ Rust の型の並び。生成コードが決まった位置を読む形（長さ・領域の番地・要素の種類）にするのは 3-3。

use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::OnceLock;

use super::class_ptr::ClassPtr;
use super::inst_ref::mgmt;
use super::{DictData, ListData};

/// 塊の並び（D-5）。⚠ この型への参照は作らない（語 0 を覆う参照が借用の印の書き換えと重なる）。番地から欄の番地を求めて使う。
#[repr(C)]
struct CollBlock<T> {
    /// 語 0: 管理用の語（D-1）
    word: u64,
    /// 語 1: 組み込みの型の記述の番地（D-13）
    desc: usize,
    /// 語 2〜: 中身
    data: T,
}

/// 中身の型ごとの組み込みの型の記述（D-13）。
pub trait CollKind {
    /// 組み込みの型の記述（プロセスで 1 つ）。
    fn desc() -> ClassPtr;
}

impl CollKind for ListData {
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        *DESC.get_or_init(|| ClassPtr::builtin("list"))
    }
}

impl CollKind for DictData {
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        *DESC.get_or_init(|| ClassPtr::builtin("dict"))
    }
}

/// 借りられないときのパニック（呼ぶ所に展開させない）。
#[cold]
#[inline(never)]
#[track_caller]
fn borrow_failed(what: &str) -> ! {
    panic!("{what}")
}

/// 借りられなかった（書くために借りている者がいる・読み書きを重ねて借りようとした）。
///
/// 例: `let Ok(items) = xs.try_borrow() else { return None };`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CollBorrowError;

impl std::fmt::Display for CollBorrowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the collection is already borrowed")
    }
}

/// `list` / `dict` の中身 `T` への参照（共有・可変）。`Value::List`（[`ListRef`]）・`Value::Dict`（[`DictRef`]）の中身。
///
/// メンバー:
/// - `block`（`NonNull<CollBlock<T>>`・private）: 塊（語 0 が管理用の語）の番地
///
/// 関数:
/// - `new` / [`Self::from_data`]: 参照の数 1 の参照を作る
/// - `borrow` / `borrow_mut` / `try_borrow` / `try_borrow_mut` / `try_borrow_unguarded`: 中身を読む・書くために借りる
/// - `replace` / `data_ptr`: 中身を置き換える・中身の番地
/// - `ptr_eq` / `addr`: 同一性　`strong_count`: 参照の数　`increment_strong_count`: 参照を作らずに数だけ足す
/// - `clone`（`Clone`）: 参照を 1 つ増やす（中身は写さない）
///
/// 例:
/// ```ignore
/// let xs = ListRef::new(vec![Value::Int(1)]);
/// xs.borrow_mut().push(Value::Int(2));
/// assert_eq!(xs.borrow().len(), 2);
/// ```
pub struct SharedColl<T: CollKind> {
    block: NonNull<CollBlock<T>>,
    _not_send: PhantomData<*mut T>,
}

/// Arrow の `list` の中身（要素の並び・[`ListData`]）への参照（共有・可変）。`Value::List` の中身。
pub type ListRef = SharedColl<ListData>;

/// Arrow の `dict` の中身（[`DictData`]）への参照（共有・可変）。`Value::Dict` の中身。
pub type DictRef = SharedColl<DictData>;

impl ListRef {
    /// 要素の `Vec<Value>`（どの値も入る並び）から、参照の数 1 の参照を作る。
    #[inline]
    pub fn new(items: Vec<super::Value>) -> ListRef {
        Self::from_data(ListData::from(items))
    }
}

impl DictRef {
    /// 中身 `data` から、参照の数 1 の参照を作る。
    #[inline]
    pub fn new(data: DictData) -> DictRef {
        Self::from_data(data)
    }
}

// ⚠ 型によっては使わないメソッドがある（`list` と `dict` で同じ組をそろえておく）。
#[allow(dead_code)]
impl<T: CollKind> SharedColl<T> {
    /// 作った中身 `data` から、参照の数 1 の参照を作る（塊を 1 回で確保する）。
    #[inline]
    pub fn from_data(data: T) -> Self {
        let block = Box::new(CollBlock { word: 1, desc: T::desc().addr(), data });
        // SAFETY: `Box::into_raw` は null でない
        let block = unsafe { NonNull::new_unchecked(Box::into_raw(block)) };
        SharedColl { block, _not_send: PhantomData }
    }

    #[inline(always)]
    fn word_ptr(&self) -> *mut u64 {
        // SAFETY: 塊は生きている確保。欄の番地を求めるだけ（参照は作らない）
        unsafe { std::ptr::addr_of_mut!((*self.block.as_ptr()).word) }
    }

    #[inline(always)]
    fn data_nn(&self) -> NonNull<T> {
        // SAFETY: 同上。null でない
        unsafe { NonNull::new_unchecked(std::ptr::addr_of_mut!((*self.block.as_ptr()).data)) }
    }

    #[inline(always)]
    fn word(&self) -> u64 {
        // SAFETY: 語 0 は生きている確保の中。この型と借用の守りだけが読み書きする
        unsafe { self.word_ptr().read() }
    }

    #[inline(always)]
    fn set_word(&self, w: u64) {
        // SAFETY: 同上
        unsafe { self.word_ptr().write(w) }
    }

    /// 最後の参照を捨てるときの、中身を捨てて確保を返す道。⚠ 呼ぶ所に展開させない（`InstRef::free` と同じ理由）。
    ///
    /// # Safety
    /// `self` が最後の参照であること（参照の数 1）。
    #[cold]
    #[inline(never)]
    unsafe fn free(&mut self) {
        debug_assert_eq!(self.word() & (mgmt::WRITE | mgmt::READ_MASK), 0, "a collection freed while borrowed");
        // SAFETY: 最後の参照。塊は `from_data` が `Box` で確保した
        drop(unsafe { Box::from_raw(self.block.as_ptr()) });
    }

    /// 読むために借りる。書くために借りている者がいればパニックする（`RefCell::borrow` と同じ）。
    #[inline]
    #[track_caller]
    pub fn borrow(&self) -> CollReadGuard<'_, T> {
        match self.try_borrow() {
            Ok(g) => g,
            Err(_) => borrow_failed("already mutably borrowed: the collection is being written"),
        }
    }

    /// 書くために借りる。誰かが借りていればパニックする（`RefCell::borrow_mut` と同じ）。
    #[inline]
    #[track_caller]
    pub fn borrow_mut(&self) -> CollWriteGuard<'_, T> {
        match self.try_borrow_mut() {
            Ok(g) => g,
            Err(_) => borrow_failed("already borrowed: the collection is being read or written"),
        }
    }

    /// 読むために借りる。書くために借りている者がいれば `Err`（パニックしない）。読みの数が 14 bit を超えるならパニックする。
    #[inline]
    pub fn try_borrow(&self) -> Result<CollReadGuard<'_, T>, CollBorrowError> {
        let w = self.word();
        if w & mgmt::WRITE != 0 {
            return Err(CollBorrowError);
        }
        if w & mgmt::READ_MASK == mgmt::READ_MASK {
            borrow_failed("too many simultaneous reads of a collection");
        }
        self.set_word(w + mgmt::READ1);
        Ok(CollReadGuard { data: self.data_nn(), word: self.word_ptr(), _life: PhantomData })
    }

    /// 書くために借りる。誰かが借りていれば `Err`（パニックしない）。
    #[inline]
    pub fn try_borrow_mut(&self) -> Result<CollWriteGuard<'_, T>, CollBorrowError> {
        let w = self.word();
        if w & (mgmt::WRITE | mgmt::READ_MASK) != 0 {
            return Err(CollBorrowError);
        }
        self.set_word(w | mgmt::WRITE);
        Ok(CollWriteGuard { data: self.data_nn(), word: self.word_ptr(), _life: PhantomData })
    }

    /// 借用の印を立てずに読む（`RefCell::try_borrow_unguarded` と同じ）。書くために借りている者がいれば `Err`。
    ///
    /// # Safety
    /// 返した参照を使い終わるまで、誰もこの中身を書くために借りないこと。
    #[inline]
    pub unsafe fn try_borrow_unguarded(&self) -> Result<&T, CollBorrowError> {
        if self.word() & mgmt::WRITE != 0 {
            return Err(CollBorrowError);
        }
        // SAFETY: 呼ぶ側が上の条件を守る
        Ok(unsafe { self.data_nn().as_ref() })
    }

    /// 中身を `data` に置き換え、前の中身を返す（`RefCell::replace` と同じ）。誰かが借りていればパニックする。
    #[inline]
    #[track_caller]
    pub fn replace(&self, data: T) -> T {
        std::mem::replace(&mut *self.borrow_mut(), data)
    }

    /// 借用の印を見ずに中身の番地を返す（`RefCell::as_ptr` と同じ）。読み書きするときは、その間に誰も借りないことを
    /// 呼ぶ側が保証する。
    #[inline]
    pub fn data_ptr(&self) -> *mut T {
        self.data_nn().as_ptr()
    }

    /// 参照の数を 1 足す。参照は作らない（呼ぶ側が値をビット単位で写して作る）。数があふれたら止める（`Rc` と同じ）。
    ///
    /// # Safety
    /// 足した 1 つ分の参照を、`std::ptr::read` などで 1 つ作って持つこと（作らなければリーク、2 つ作れば解放済みの
    /// メモリを使う）。
    #[inline(always)]
    pub unsafe fn increment_strong_count(&self) {
        let w = self.word();
        if w & mgmt::COUNT == mgmt::COUNT {
            std::process::abort();
        }
        self.set_word(w + 1);
    }

    /// `a` と `b` が同じ中身を指すか（`===`・写しの判定）。
    #[inline]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        a.block == b.block
    }

    /// 同一性の鍵（塊の番地）。⚠ 解放した後は別の値が同じ値を使いうるので、生かしている間だけ鍵にすること。
    #[inline]
    pub fn addr(&self) -> usize {
        self.block.as_ptr() as usize
    }

    /// 参照の数。
    #[inline]
    pub fn strong_count(&self) -> usize {
        (self.word() & mgmt::COUNT) as usize
    }

    /// 塊の語 1（組み込みの型の記述の番地・D-13）。
    #[inline]
    pub fn desc_addr(&self) -> usize {
        // SAFETY: 語 1 は作った後は変えない
        unsafe { std::ptr::addr_of!((*self.block.as_ptr()).desc).read() }
    }
}

impl<T: CollKind> Clone for SharedColl<T> {
    /// 参照を 1 つ増やす（中身は写さない）。
    #[inline]
    fn clone(&self) -> Self {
        // SAFETY: すぐ下で 1 つ作る
        unsafe { self.increment_strong_count() };
        SharedColl { block: self.block, _not_send: PhantomData }
    }
}

impl<T: CollKind> Drop for SharedColl<T> {
    /// 参照を 1 つ減らし、0 になったら中身を捨てて確保を返す（[`SharedColl::free`]）。
    #[inline]
    fn drop(&mut self) {
        // 最後の参照なら語 0 はちょうど 1（借用の守りは参照を借りて生きるので、最後の参照を捨てるときに借用の印は立っていない）。
        // ⚠ 参照の数の bit だけを取り出して比べない: `Value` を捨てる所すべてに展開される命令を 1 つでも減らす（2-4 の ② ⅳ で、
        //   この形にする前は VM の k3 で `Value` を捨てる時間が `Rc` の頃の倍近くになった）
        self.release();
    }
}

impl<T: CollKind> SharedColl<T> {
    /// 参照を 1 つ減らす（[`Drop`] の本体・呼ぶ所に展開させない）。
    #[inline(never)]
    fn release(&mut self) {
        let w = self.word();
        if w != 1 {
            self.set_word(w - 1);
            return;
        }
        // SAFETY: 最後の参照
        unsafe { self.free() }
    }
}

impl<T: CollKind + std::fmt::Debug> std::fmt::Debug for SharedColl<T> {
    /// 包む前（`Rc<RefCell<..>>` の `Debug`）と同じ形に出す。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.try_borrow() {
            Ok(data) => f.debug_struct("RefCell").field("value", &*data).finish(),
            Err(_) => f.write_str("RefCell { value: <borrowed> }"),
        }
    }
}

/// 読むための借用（`std::cell::Ref` に当たる）。捨てると読みの数を 1 減らす。中身と語 0 の番地をそのまま持つ（`InstReadGuard` と
/// 同じ理由）。
pub struct CollReadGuard<'a, T> {
    data: NonNull<T>,
    word: *mut u64,
    _life: PhantomData<&'a T>,
}

impl<T> std::ops::Deref for CollReadGuard<'_, T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        // SAFETY: 読みの数を足してあるので、誰も書くために借りない。参照は生きている（`'a`）
        unsafe { self.data.as_ref() }
    }
}

impl<T> Drop for CollReadGuard<'_, T> {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: 語 0 は生きている確保の中
        unsafe { *self.word -= mgmt::READ1 };
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for CollReadGuard<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

/// 書くための借用（`std::cell::RefMut` に当たる）。捨てると書きの印を下ろす。
pub struct CollWriteGuard<'a, T> {
    data: NonNull<T>,
    word: *mut u64,
    _life: PhantomData<&'a T>,
}

impl<T> std::ops::Deref for CollWriteGuard<'_, T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        // SAFETY: 書きの印を立ててあるので、ほかに借りている者はいない
        unsafe { self.data.as_ref() }
    }
}

impl<T> std::ops::DerefMut for CollWriteGuard<'_, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: 同上
        unsafe { self.data.as_mut() }
    }
}

impl<T> Drop for CollWriteGuard<'_, T> {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: 語 0 は生きている確保の中
        unsafe { *self.word &= !mgmt::WRITE };
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for CollWriteGuard<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

#[cfg(test)]
#[path = "coll_ref/tests.rs"]
mod tests;
