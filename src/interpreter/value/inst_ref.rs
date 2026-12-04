// value/inst_ref.rs — インスタンスを指す型 `InstRef`（object_memory_plan.md 1-1・2-2）。
//
// インスタンスは 1 回の確保に置く（2-2・D-14）:
//
// ```text
// [接頭部 InstanceData（インタープリタだけが使う: Rc<ClassValue>・塊の番地・語の数・欄の数）]
// [塊: 語 0 = 管理用の語（D-1）・語 1 = クラスの記述の番地・語 2 = flags・語 3〜 = フィールド（instance::block）]
//
// フィールドは、raw レイアウトのクラスなら C の並びの数、ほかのクラスなら欄（`FieldSlot` = `Option<(Value, bool)>`・40 バイト）の
// 並び（2-3。型ごとに縮めるのは 2-6）。
// ```
//
// `InstRef` は塊の語 0 の番地を持つ。参照の数と借用の印は語 0（D-1）:
//
// ```text
// bit 63      書くために借りている
// bit 62      共有中（D-2・2-7 で使う。今は立てず、定数も置いていない）
// bit 48〜61  読むために借りている数（14 bit）
// bit 0〜47   参照の数
// ```
//
// ⚠ 以前（1-1〜2-1）は `Rc<RefCell<InstanceData>>` で、確保が 2 回（`Rc` の箱と塊）だった。弱い参照は無い（D-3）。
// ⚠ 参照の数・借用の増減は原子的でない命令（`Rc` / `RefCell` と同じ）。非同期タスクと `mut` の値を共有すると競合しうるのは
//   以前からの不具合で、共有中の bit（2-7）で直す。⇒ `InstRef` は `Send` / `Sync` でない（中の生のポインタ）。
// ⚠ 語 0 は**この型だけが読み書きする**。`InstanceData` のメソッドは語 1 から先しか触らない（語 0 を覆う参照を作らない:
//   借用の印の書き換えと重なる）。

use std::marker::PhantomData;
use std::ptr::NonNull;

use super::InstanceData;

/// 管理用の語の bit（D-1）。
pub(crate) mod mgmt {
    /// 書くために借りている。
    pub const WRITE: u64 = 1 << 63;
    /// 読むために借りている数の 1。
    pub const READ1: u64 = 1 << 48;
    /// 読むために借りている数の bit。
    pub const READ_MASK: u64 = 0x3FFF << 48;
    /// 参照の数の bit。
    pub const COUNT: u64 = (1 << 48) - 1;
}

/// 接頭部の大きさ（塊はこの直後・8 バイト境界）。
const PREFIX: usize = std::mem::size_of::<InstanceData>();
const _: () = assert!(PREFIX % 8 == 0 && std::mem::align_of::<InstanceData>() <= 8);

/// 借りられないときのパニック（呼ぶ所に展開させない・`RefCell` の `panic_already_borrowed` と同じ）。
#[cold]
#[inline(never)]
#[track_caller]
fn borrow_failed(what: &str) -> ! {
    panic!("{what}")
}

/// 借りられなかった（書くために借りている者がいる・読み書きを重ねて借りようとした）。
///
/// 例: `let Ok(inst) = r.try_borrow() else { return None };`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstBorrowError;

impl std::fmt::Display for InstBorrowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the instance is already borrowed")
    }
}

/// インスタンスへの参照（共有・可変）。`Value::Instance` の中身。
///
/// メンバー:
/// - `block`（`NonNull<u64>`・private）: 塊の語 0（管理用の語）の番地。接頭部 [`InstanceData`] はその直前
///
/// 関数:
/// - [`Self::new`]: 作りたてのインスタンス（[`NewInstance`]）を共有できる参照にする
/// - `borrow` / `borrow_mut` / `try_borrow` / `try_borrow_mut` / `try_borrow_unguarded`: 中身を読む・書くために借りる
/// - `ptr_eq` / `addr`: 同一性（同じインスタンスか・同一性の鍵）
/// - `strong_count`: 参照の数（写しを省けるかの判定 `is_unshared` が使う）
/// - [`Self::block_ptr`]: 塊の番地（生成コードへ渡す）
/// - `clone`（`Clone`）: 参照を 1 つ増やす（インスタンスは写さない）
///
/// 例:
/// ```ignore
/// let r = InstRef::new(InstanceData::new_empty(class, 0));
/// let r2 = r.clone();               // 同じインスタンスを指す
/// assert!(InstRef::ptr_eq(&r, &r2));
/// r.borrow_mut().set_flags(0);
/// ```
pub struct InstRef {
    block: NonNull<u64>,
    _not_send: PhantomData<*mut InstanceData>,
}

/// 作りたてのインスタンス（誰とも共有していない）。`InstanceData` として読み書きでき（借用の印を立てない）、
/// [`InstRef::new`] で共有できる参照になる。`InstanceData::new_empty` / `from_c_bytes` / `copy_of` が作る。
///
/// メンバー:
/// - `0`（`InstRef`・private）: 参照の数 1 の参照（ほかに参照も借用も無い）
///
/// 例:
/// ```ignore
/// let mut inst = InstanceData::new_empty(class, 0);
/// inst.store_field(0, Value::Int(1), true);
/// let r = InstRef::new(inst);
/// ```
pub struct NewInstance(InstRef);

impl InstRef {
    /// 接頭部と塊を 1 回で確保して、参照の数 1 の参照を作る（`instance.rs` の作る関数が使う）。
    ///
    /// - `class`: 接頭部のクラス
    /// - `words`: 塊の語の数（`block::HEAD_WORDS` 以上）
    /// - `slots`: 塊の中の欄（`Value`）の数（raw レイアウトのクラスは 0）
    /// - `ext`: 接頭部の前に置く bit の並びの語の数（可変の印・48 番目から先の初期化の印・2-6 の ⅱ。0 で埋めてある）
    /// - `init`: 塊の語 0 の番地を受け取り、語 1 から先を書く（0 で埋めてある）。欄があれば**全部の欄を書く**こと
    ///   （0 のバイト列は `Value` ではない。書かないと、捨てるときに中身の無い値を捨てる）
    pub(super) fn alloc(
        class: std::rc::Rc<super::ClassValue>,
        words: usize,
        slots: usize,
        ext: usize,
        init: impl FnOnce(*mut u64),
    ) -> NewInstance {
        assert!(words >= super::block::HEAD_WORDS, "an instance block has at least the head words");
        let layout = Self::layout(ext, words);
        // SAFETY: 大きさは 0 でない（接頭部がある）
        let base = unsafe { std::alloc::alloc_zeroed(layout) };
        if base.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        // SAFETY: 確保した領域の中（bit の並び・接頭部の直後・8 バイト境界）
        let block = unsafe { NonNull::new_unchecked(base.add(ext * 8 + PREFIX).cast::<u64>()) };
        // SAFETY: 塊は `words` 語で、0 で埋めてある。語 0 は参照の数 1、語 1 から先は呼ぶ側が書く
        unsafe {
            block.as_ptr().write(1);
            init(block.as_ptr());
            base.add(ext * 8).cast::<InstanceData>().write(InstanceData::from_parts(class, block, words, slots, ext));
        }
        NewInstance(InstRef { block, _not_send: PhantomData })
    }

    /// 最後の参照を捨てるときの、接頭部の中身（クラス・欄の値〔`InstanceData` の `Drop`〕）を捨てて確保を返す道。
    /// ⚠ 呼ぶ所に展開させない（`Rc` の `drop_slow` と同じ）。展開すると `Value` を捨てる所すべてに値の解放が入り、VM の
    ///   実行の環が太る（2-2 の初めの形で、VM の k1・k3 が 5〜8% 遅くなった）。
    ///
    /// # Safety
    /// `self` が最後の参照であること（参照の数 1）。
    #[cold]
    #[inline(never)]
    unsafe fn free(&mut self) {
        debug_assert_eq!(self.word() & (mgmt::WRITE | mgmt::READ_MASK), 0, "an instance freed while borrowed");
        let prefix = self.prefix();
        // SAFETY: 最後の参照。接頭部は `alloc` が書いた `InstanceData`、確保は同じ大きさで返す
        unsafe {
            let (words, ext) = ((*prefix).words(), (*prefix).ext_words());
            std::ptr::drop_in_place(prefix);
            std::alloc::dealloc(prefix.cast::<u8>().sub(ext * 8), Self::layout(ext, words));
        }
    }

    fn layout(ext: usize, words: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align(ext * 8 + PREFIX + words * 8, 8).expect("instance layout")
    }

    /// 作りたてのインスタンスを共有できる参照にする（写さない）。
    ///
    /// 例: `InstRef::new(InstanceData::new_empty(class, 0))`
    #[inline]
    pub fn new(inst: NewInstance) -> InstRef {
        inst.0
    }

    #[inline(always)]
    fn word(&self) -> u64 {
        // SAFETY: 語 0 は生きている確保の中。この型だけが読み書きする
        unsafe { self.block.as_ptr().read() }
    }

    #[inline(always)]
    fn set_word(&self, w: u64) {
        // SAFETY: 同上
        unsafe { self.block.as_ptr().write(w) }
    }

    #[inline(always)]
    fn prefix_nn(&self) -> NonNull<InstanceData> {
        // SAFETY: 接頭部は塊の直前（`alloc`）で、null でない
        unsafe { NonNull::new_unchecked(self.prefix()) }
    }

    #[inline(always)]
    fn prefix(&self) -> *mut InstanceData {
        // SAFETY: 接頭部は塊の直前（`alloc`）
        unsafe { self.block.as_ptr().cast::<u8>().sub(PREFIX).cast::<InstanceData>() }
    }

    /// 読むために借りる。書くために借りている者がいればパニックする（`RefCell::borrow` と同じ）。
    ///
    /// 例: `let n = r.borrow().boxed_fields().len();`
    #[inline]
    #[track_caller]
    pub fn borrow(&self) -> InstReadGuard<'_> {
        match self.try_borrow() {
            Ok(g) => g,
            Err(_) => borrow_failed("already mutably borrowed: the instance is being written"),
        }
    }

    /// 書くために借りる。誰かが借りていればパニックする（`RefCell::borrow_mut` と同じ）。
    ///
    /// 例: `r.borrow_mut().flags_or(INST_IMMUTABLE);`
    #[inline]
    #[track_caller]
    pub fn borrow_mut(&self) -> InstWriteGuard<'_> {
        match self.try_borrow_mut() {
            Ok(g) => g,
            Err(_) => borrow_failed("already borrowed: the instance is being read or written"),
        }
    }

    /// 読むために借りる。書くために借りている者がいれば `Err`（パニックしない）。読みの数が 14 bit を超えるならパニックする
    /// （`RefCell` の数があふれたときと同じ扱い）。
    ///
    /// 例: `let Ok(inst) = r.try_borrow() else { return None };`
    #[inline]
    pub fn try_borrow(&self) -> Result<InstReadGuard<'_>, InstBorrowError> {
        let w = self.word();
        if w & mgmt::WRITE != 0 {
            return Err(InstBorrowError);
        }
        if w & mgmt::READ_MASK == mgmt::READ_MASK {
            borrow_failed("too many simultaneous reads of an instance");
        }
        self.set_word(w + mgmt::READ1);
        Ok(InstReadGuard { data: self.prefix_nn(), block: self.block, _life: PhantomData })
    }

    /// 書くために借りる。誰かが借りていれば `Err`（パニックしない）。
    ///
    /// 例: `let Ok(mut inst) = r.try_borrow_mut() else { return false };`
    #[inline]
    pub fn try_borrow_mut(&self) -> Result<InstWriteGuard<'_>, InstBorrowError> {
        let w = self.word();
        if w & (mgmt::WRITE | mgmt::READ_MASK) != 0 {
            return Err(InstBorrowError);
        }
        self.set_word(w | mgmt::WRITE);
        Ok(InstWriteGuard { data: self.prefix_nn(), block: self.block, _life: PhantomData })
    }

    /// 借用の印を立てずに読む（`RefCell::try_borrow_unguarded` と同じ）。書くために借りている者がいれば `Err`。
    ///
    /// # Safety
    /// 返した参照を使い終わるまで、誰もこのインスタンスを書くために借りないこと。
    // 使うのはネイティブのコールバックだけ（評価コアのビルドでは使わない・instance.rs の先頭と同じ）
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    #[inline]
    pub unsafe fn try_borrow_unguarded(&self) -> Result<&InstanceData, InstBorrowError> {
        if self.word() & mgmt::WRITE != 0 {
            return Err(InstBorrowError);
        }
        // SAFETY: 呼ぶ側が上の条件を守る
        Ok(unsafe { &*self.prefix() })
    }

    /// 塊の語 0（管理用の語）の番地。生成コードはここから決まった位置（`block`）を読み書きする。
    ///
    /// 番地を作るだけなら安全だが、読み書きするときは、その間に誰もこのインスタンスを借りないことを呼ぶ側が保証する
    /// （生成コードへ塊の番地を渡す道・copy_alloc_speed_plan.md D-13 ④）。⚠ 語 0 は書かないこと。
    ///
    /// 例: `let block = rc.block_ptr();`
    // 使うのはネイティブのコールバックだけ（評価コアのビルドでは使わない）
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    #[inline]
    pub fn block_ptr(&self) -> *mut u64 {
        self.block.as_ptr()
    }

    /// 参照の数を 1 足す。`InstRef` は作らない（呼ぶ側が値をビット単位で写して作る）。
    /// `Value::clone` を通さずに `Value::Instance` を写す速い道（call_speed_plan.md 5-1）が使う。
    ///
    /// # Safety
    /// 足した 1 つ分の参照を、`std::ptr::read` などで `InstRef`（を含む `Value`）を 1 つ作って持つこと。
    /// 作らなければリークし、2 つ作れば解放済みのメモリを使う。
    ///
    /// 例: `unsafe { r.increment_strong_count(); std::ptr::read(v) }`（`v: &Value` が `r` を持つ）
    #[inline(always)]
    pub unsafe fn increment_strong_count(&self) {
        let w = self.word();
        if w & mgmt::COUNT == mgmt::COUNT {
            std::process::abort();
        }
        self.set_word(w + 1);
    }

    /// `a` と `b` が同じインスタンスを指すか（`===`・写しの判定）。
    ///
    /// 例: `if InstRef::ptr_eq(&a, &b) { .. }`
    #[inline]
    pub fn ptr_eq(a: &InstRef, b: &InstRef) -> bool {
        a.block == b.block
    }

    /// 同一性の鍵（インスタンスの塊の番地）。同じインスタンスを指す参照は同じ値を返し、生きている別のインスタンスとは
    /// 違う値になる。⚠ 解放した後は別のインスタンスが同じ値を使いうるので、生かしている間だけ鍵にすること。
    ///
    /// 例: `seen.insert(r.addr())`
    #[inline]
    pub fn addr(&self) -> usize {
        self.block.as_ptr() as usize
    }

    /// 参照の数（このインスタンスを指す `InstRef` の数）。
    ///
    /// 例: `r.strong_count() <= 1`
    #[inline]
    pub fn strong_count(&self) -> usize {
        (self.word() & mgmt::COUNT) as usize
    }
}

impl Clone for InstRef {
    /// 参照を 1 つ増やす（インスタンスは写さない）。数があふれたら止める（`Rc` と同じ）。
    #[inline]
    fn clone(&self) -> InstRef {
        // SAFETY: すぐ下で 1 つ作る
        unsafe { self.increment_strong_count() };
        InstRef { block: self.block, _not_send: PhantomData }
    }
}

impl Drop for InstRef {
    /// 参照を 1 つ減らし、0 になったら接頭部の中身（クラス・フィールドの値）を捨てて確保を返す（[`InstRef::free`]）。
    #[inline]
    fn drop(&mut self) {
        let w = self.word();
        if w & mgmt::COUNT != 1 {
            self.set_word(w - 1);
            return;
        }
        // SAFETY: 最後の参照
        unsafe { self.free() }
    }
}

impl std::fmt::Debug for InstRef {
    /// 包む前（`Rc<RefCell<InstanceData>>` の `Debug`）と同じ形に出す。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.try_borrow() {
            Ok(inst) => f.debug_struct("RefCell").field("value", &*inst).finish(),
            Err(_) => f.write_str("RefCell { value: <borrowed> }"),
        }
    }
}

impl std::ops::Deref for NewInstance {
    type Target = InstanceData;
    #[inline]
    fn deref(&self) -> &InstanceData {
        // SAFETY: 作りたてで、ほかに参照も借用も無い
        unsafe { &*self.0.prefix() }
    }
}

impl std::ops::DerefMut for NewInstance {
    #[inline]
    fn deref_mut(&mut self) -> &mut InstanceData {
        // SAFETY: 同上
        unsafe { &mut *self.0.prefix() }
    }
}

impl std::fmt::Debug for NewInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

/// 読むための借用（`std::cell::Ref` に当たる）。捨てると読みの数を 1 減らす。
/// ⚠ 接頭部と塊の番地をそのまま持つ（`Ref` と同じ形）。`&InstRef` を持って毎回番地を求めると、読みが 1 段深くなる
///   （2-2 の初めの形で、VM の k2 が 7% 遅くなった）。
pub struct InstReadGuard<'a> {
    data: NonNull<InstanceData>,
    block: NonNull<u64>,
    _life: PhantomData<&'a InstRef>,
}

impl std::ops::Deref for InstReadGuard<'_> {
    type Target = InstanceData;
    #[inline(always)]
    fn deref(&self) -> &InstanceData {
        // SAFETY: 読みの数を足してあるので、誰も書くために借りない。参照は生きている（`'a`）
        unsafe { self.data.as_ref() }
    }
}

impl Drop for InstReadGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: 語 0 は生きている確保の中（`InstRef` だけが読み書きする）
        unsafe { *self.block.as_ptr() -= mgmt::READ1 };
    }
}

/// 書くための借用（`std::cell::RefMut` に当たる）。捨てると書きの印を下ろす。番地を持つ理由は [`InstReadGuard`] と同じ。
pub struct InstWriteGuard<'a> {
    data: NonNull<InstanceData>,
    block: NonNull<u64>,
    _life: PhantomData<&'a InstRef>,
}

impl std::ops::Deref for InstWriteGuard<'_> {
    type Target = InstanceData;
    #[inline(always)]
    fn deref(&self) -> &InstanceData {
        // SAFETY: 書きの印を立ててあるので、ほかに借りている者はいない
        unsafe { self.data.as_ref() }
    }
}

impl std::ops::DerefMut for InstWriteGuard<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut InstanceData {
        // SAFETY: 同上
        unsafe { self.data.as_mut() }
    }
}

impl Drop for InstWriteGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        // SAFETY: 語 0 は生きている確保の中
        unsafe { *self.block.as_ptr() &= !mgmt::WRITE };
    }
}

#[cfg(test)]
#[path = "inst_ref/tests.rs"]
mod tests;
