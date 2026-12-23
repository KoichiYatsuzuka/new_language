// value/coll_ref.rs — `list` / `dict` / `set` を指す型 `ListRef` / `DictRef` / `SetRef`（object_memory_plan.md 1-2・2-4 の ② ⅳ・
// 2-10・D-5）。
//
// `Value::List` / `Value::Dict` が持つ「中身への参照」を型に包み、参照カウント・借用・同一性・生成の操作をすべてこの型の
// メソッドに集める（インスタンスの `InstRef`〔`inst_ref.rs`〕と同じ形）。
//
// 中身は 1 回の確保のブロックに置く（D-5・2-4 の ② ⅳ）:
//
// ```text
// バイト 0〜7   管理用の 8 バイト（D-1: 参照カウント・借用のフラグ・`inst_ref::mgmt` と同じ bit）
// バイト 8〜15   組み込みの型記述子のポインタ（D-13・`ClassPtr::builtin("list")` / `("dict")`）
// バイト 16〜 中身（`ListData` / `DictData`）
// ```
//
// ⚠ 以前（〜2-4 の ② ⅲ）は `Rc<RefCell<..>>` で、ブロックの頭が `Rc` の 16 バイト（強い参照・弱い参照）と `RefCell` の借用の 8 バイトだった。
//   弱い参照は無くした（D-3）。空の `list` 1 つの確保が 64 → 48 バイト。
// ⚠ 参照カウント・借用の増減は原子的でない命令（`Rc` / `RefCell` と同じ・共有中の bit は 2-7）。⇒ `Send` / `Sync` でない。
// ⚠ バイト 0〜7 は**この型だけが読み書きする**（中身への参照はバイト 16 から先だけを覆う）。
// ⚠ 中身のレイアウト（バイト 16 から先）: `list` の数の配列（`list[float]` / `list[int]`）は、種類のタグ・領域のポインタ・長さ・容量の位置を決めてあり
//   （[`list_block`]・3-3 の ⅰ）、生成コードが容量の内の追加をコールバックなしで行う。ほかの中身はまだ Rust の型の並び。

use std::marker::PhantomData;
use std::ptr::NonNull;
use std::sync::OnceLock;

use super::class_ptr::ClassPtr;
use super::inst_ref::{mgmt, wait_shared};
use super::{DictData, ListData};
use crate::thread_stack;

/// ブロックの配列（D-5）。⚠ この型への参照は作らない（バイト 0〜7 を覆う参照が借用のフラグの書き換えと重なる）。ポインタからスロットのポインタを求めて使う。
#[repr(C)]
struct CollBlock<T> {
    /// バイト 0〜7: 管理用の 8 バイト（D-1）
    word: u64,
    /// バイト 8〜15: 組み込みの型記述子のポインタ（D-13）
    desc: usize,
    /// バイト 16〜: 中身
    data: T,
}

/// `list` のブロックの中で生成コードが読み書きする位置（バイト・ブロックの先頭から・object_memory_plan.md 3-3 の ⅰ）。
///
/// - [`list_block::WORD`]: 管理用の 8 バイト（D-1）。[`list_block::BUSY_MIN`] 以上なら、借りている者がいるか共有中（書かない）
/// - [`list_block::TAG`]: 配列の種類のタグ（`LIST_TAG_F64` / `LIST_TAG_I64` なら数の配列）
/// - [`list_block::PTR`] / [`list_block::LEN`] / [`list_block::CAP`]: 数の配列の領域のポインタ・要素の数・容量
///
/// 例（生成コード）: タグが `LIST_TAG_F64`・管理用の 8 バイトが `BUSY_MIN` 未満・`LEN < CAP` なら、`PTR` の `LEN` 番目へ書いて `LEN` を 1 つ足す。
pub(crate) mod list_block {
    use super::super::list_data::{
        LIST_NUMS_OFFSET, LIST_TAG_OFFSET, NUM_VEC_CAP_OFFSET, NUM_VEC_LEN_OFFSET, NUM_VEC_PTR_OFFSET,
    };
    use super::{mgmt, CollBlock, ListData};

    /// 中身（`ListData`）の位置
    const DATA: usize = std::mem::offset_of!(CollBlock<ListData>, data);
    /// 管理用の 8 バイトの位置
    pub const WORD: usize = std::mem::offset_of!(CollBlock<ListData>, word);
    /// 組み込みの型記述子のポインタの位置（3-23 の ⅴ・生成コードが作るブロックに [`desc_addr`] を書く）
    pub const DESC: usize = std::mem::offset_of!(CollBlock<ListData>, desc);
    /// ブロックの大きさ（バイト・`Box` が取る大きさ。生成コードが exe の確保の関数で同じ大きさを取る・3-23 の ⅴ）
    pub const SIZE: usize = std::mem::size_of::<CollBlock<ListData>>();
    const _: () = assert!(std::mem::align_of::<CollBlock<ListData>>() == 8);
    /// 配列の種類のタグの位置
    pub const TAG: usize = DATA + LIST_TAG_OFFSET;
    /// 数の配列の領域のポインタの位置
    pub const PTR: usize = DATA + LIST_NUMS_OFFSET + NUM_VEC_PTR_OFFSET;
    /// 数の配列の要素の数の位置
    pub const LEN: usize = DATA + LIST_NUMS_OFFSET + NUM_VEC_LEN_OFFSET;
    /// 数の配列の容量の位置
    pub const CAP: usize = DATA + LIST_NUMS_OFFSET + NUM_VEC_CAP_OFFSET;
    /// ポインタの配列（タグが `LIST_TAG_OBJ`）の頭（`ObjBuf`）のポインタの位置（3-11 の ⅴ）。`repr(u64)` の enum の変種のスロットは、どの変種もタグの次の 8 バイト
    pub const OBJ_BUF: usize = DATA + LIST_NUMS_OFFSET;
    /// 管理用の 8 バイトがこれ以上なら書けない（読む借用の数・書く借用のフラグ・共有中のフラグのどれかが立っている）
    pub const BUSY_MIN: u64 = mgmt::READ1;
    const _: () = assert!(mgmt::READ_MASK | mgmt::WRITE | mgmt::SHARED == !(BUSY_MIN - 1));

    /// 組み込みの `list` の型記述子のポインタ（`SharedColl::from_data` が [`DESC`] へ書くものと同じ・実行時の表の `list_desc`）。
    pub fn desc_addr() -> usize {
        <ListData as super::CollKind>::desc().addr()
    }
}

/// `dict` のブロックの中の位置（生成コードが表を引く・object_memory_plan.md 3-3 の ⅳ・`llvm_codegen/coll_inline.rs` の `@_ar_dict_find`）。
#[allow(dead_code)] // VS Code 拡張の解析器はネイティブ codegen を持たない
pub(crate) mod dict_block {
    use super::super::collections::{DICT_TABLE_OFFSET, DICT_VALS_OFFSET};
    use super::super::dict_table::{DICT_ENTRIES_OFFSET, DICT_INDEX_OFFSET};
    use super::super::list_data::{LIST_NUMS_OFFSET, LIST_TAG_OFFSET, NUM_VEC_LEN_OFFSET, NUM_VEC_PTR_OFFSET};
    use super::{mgmt, CollBlock, DictData};

    /// 中身（`DictData`）の位置
    const DATA: usize = std::mem::offset_of!(CollBlock<DictData>, data);
    /// 管理用の 8 バイトの位置
    pub const WORD: usize = std::mem::offset_of!(CollBlock<DictData>, word);
    /// エントリの配列の領域のポインタ・数の位置
    pub const ENTRIES_PTR: usize = DATA + DICT_TABLE_OFFSET + DICT_ENTRIES_OFFSET + NUM_VEC_PTR_OFFSET;
    pub const ENTRIES_LEN: usize = DATA + DICT_TABLE_OFFSET + DICT_ENTRIES_OFFSET + NUM_VEC_LEN_OFFSET;
    /// 索引（`u32` の配列）の領域のポインタ・大きさの位置（大きさ 0 なら索引なし）
    pub const INDEX_PTR: usize = DATA + DICT_TABLE_OFFSET + DICT_INDEX_OFFSET + NUM_VEC_PTR_OFFSET;
    pub const INDEX_LEN: usize = DATA + DICT_TABLE_OFFSET + DICT_INDEX_OFFSET + NUM_VEC_LEN_OFFSET;
    /// 値の配列（`ListData`）の種類のタグ・数の配列の領域のポインタの位置
    pub const VALS_TAG: usize = DATA + DICT_VALS_OFFSET + LIST_TAG_OFFSET;
    pub const VALS_PTR: usize = DATA + DICT_VALS_OFFSET + LIST_NUMS_OFFSET + NUM_VEC_PTR_OFFSET;
    /// 管理用の 8 バイトがこれ以上なら読まない（借用の数・書く借用のフラグ・共有中のフラグのどれかが立っている）
    pub const BUSY_MIN: u64 = mgmt::READ1;
}

/// `set` のブロックの中の位置（生成コードが要素のキーのコピーを引く・object_memory_plan.md 3-3 の ⅴ・`@_ar_set_find`）。
#[allow(dead_code)]
pub(crate) mod set_block {
    use super::super::collections::{SET_KEYS_ENTRIES_OFFSET, SET_KEYS_INDEX_OFFSET, SET_KEYS_OFFSET, SET_KEYS_STATE_OFFSET};
    use super::super::list_data::{NUM_VEC_LEN_OFFSET, NUM_VEC_PTR_OFFSET};
    use super::{mgmt, CollBlock};
    use super::super::SetData;

    const KEYS: usize = std::mem::offset_of!(CollBlock<SetData>, data) + SET_KEYS_OFFSET;
    pub const WORD: usize = std::mem::offset_of!(CollBlock<SetData>, word);
    /// コピーの状態（`SET_KEYS_READY` なら引ける）
    pub const STATE: usize = KEYS + SET_KEYS_STATE_OFFSET;
    pub const ENTRIES_PTR: usize = KEYS + SET_KEYS_ENTRIES_OFFSET + NUM_VEC_PTR_OFFSET;
    pub const ENTRIES_LEN: usize = KEYS + SET_KEYS_ENTRIES_OFFSET + NUM_VEC_LEN_OFFSET;
    pub const INDEX_PTR: usize = KEYS + SET_KEYS_INDEX_OFFSET + NUM_VEC_PTR_OFFSET;
    pub const INDEX_LEN: usize = KEYS + SET_KEYS_INDEX_OFFSET + NUM_VEC_LEN_OFFSET;
    pub const BUSY_MIN: u64 = mgmt::READ1;
}

/// 中身の型ごとの組み込みの型記述子（D-13）と、共有中のフラグをたどる走査（D-2・2-7）。
pub trait CollKind: 'static {
    /// 診断 `obj_census` で数える種類（object_memory_plan.md 3-8）。`list` / `dict` / `set` だけ数え、ほかは `None`。
    const CENSUS: Option<crate::obj_census::ObjKind> = None;
    /// 組み込みの型記述子（プロセスで 1 つ）。
    fn desc() -> ClassPtr;
    /// 中の値すべてに共有中のフラグを立てる（`super::share_mark`）。共有中の容器を書いた借用を返すときに呼ぶ。
    fn mark_contents(&self);
    /// 共有中の値の最後の参照をこのスレッドで捨てるとき、中身を捨ててよいか（2-10 の ⅳ）。偽なら中身を捨てずに残す。
    /// 既定は真。持ち主のスレッドだけが使う値（ジェネレータ・ファイルなど・`super::thread_owned`）は、中身がフラグの無い参照を
    /// 持つので、ほかのスレッドでは捨てない。
    #[inline]
    fn may_drop_here(&self) -> bool {
        true
    }
}

impl CollKind for ListData {
    const CENSUS: Option<crate::obj_census::ObjKind> = Some(crate::obj_census::ObjKind::List);
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        *DESC.get_or_init(|| ClassPtr::builtin("list"))
    }
    fn mark_contents(&self) {
        super::share_mark::mark_list_contents(self)
    }
}

impl CollKind for DictData {
    const CENSUS: Option<crate::obj_census::ObjKind> = Some(crate::obj_census::ObjKind::Dict);
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        *DESC.get_or_init(|| ClassPtr::builtin("dict"))
    }
    fn mark_contents(&self) {
        super::share_mark::mark_dict_contents(self)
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
/// - `block`（`NonNull<CollBlock<T>>`・private）: ブロック（バイト 0〜7 が管理用の 8 バイト）のポインタ
///
/// 関数:
/// - `new` / [`Self::from_data`]: 参照カウント 1 の参照を作る
/// - `borrow` / `borrow_mut` / `try_borrow` / `try_borrow_mut` / `try_borrow_unguarded`: 中身を読む・書くために借りる
/// - `replace` / `data_ptr`: 中身を置き換える・中身のポインタ
/// - `ptr_eq` / `addr`: 同一性　`strong_count`: 参照カウント　`increment_strong_count`: 参照を作らずに数だけ足す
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

/// Arrow の `list` の中身（要素の配列・[`ListData`]）への参照（共有・可変）。`Value::List` の中身。
pub type ListRef = SharedColl<ListData>;

/// Arrow の `dict` の中身（[`DictData`]）への参照（共有・可変）。`Value::Dict` の中身。
pub type DictRef = SharedColl<DictData>;

/// Arrow の `set` の中身（[`SetData`]）への参照（共有・可変）。`Value::Set` の中身（object_memory_plan.md 2-10。以前は
/// `Rc<RefCell<SetData>>` で、共有中のフラグを持てなかった）。
pub type SetRef = SharedColl<super::SetData>;

impl SetRef {
    /// 中身 `data` から、参照カウント 1 の参照を作る。
    #[inline]
    pub fn new(data: super::SetData) -> SetRef {
        Self::from_data(data)
    }
}

impl ListRef {
    /// 要素の `Vec<Value>`（どの値も入る並び）から、参照カウント 1 の参照を作る。
    #[inline]
    pub fn new(items: Vec<super::Value>) -> ListRef {
        Self::from_data(ListData::from(items))
    }
}

impl DictRef {
    /// 中身 `data` から、参照カウント 1 の参照を作る。
    #[inline]
    pub fn new(data: DictData) -> DictRef {
        Self::from_data(data)
    }
}

// ⚠ 型によっては使わないメソッドがある（`list` と `dict` で同じ組をそろえておく）。
#[allow(dead_code)]
impl<T: CollKind> SharedColl<T> {
    /// 作った中身 `data` から、参照カウント 1 の参照を作る（ブロックを 1 回で確保する）。
    #[inline]
    pub fn from_data(data: T) -> Self {
        let block = Box::new(CollBlock { word: 1, desc: T::desc().addr(), data });
        // SAFETY: `Box::into_raw` は null でない
        let block = unsafe { NonNull::new_unchecked(Box::into_raw(block)) };
        if let Some(kind) = T::CENSUS {
            crate::obj_census::made(kind);
        }
        SharedColl { block, _not_send: PhantomData }
    }

    #[inline(always)]
    fn word_ptr(&self) -> *mut u64 {
        // SAFETY: ブロックは生きている確保。スロットのポインタを求めるだけ（参照は作らない）
        unsafe { std::ptr::addr_of_mut!((*self.block.as_ptr()).word) }
    }

    #[inline(always)]
    fn data_nn(&self) -> NonNull<T> {
        // SAFETY: 同上。null でない
        unsafe { NonNull::new_unchecked(std::ptr::addr_of_mut!((*self.block.as_ptr()).data)) }
    }

    #[inline(always)]
    fn word(&self) -> u64 {
        mgmt::load(self.word_ptr())
    }

    /// 共有中の bit を立てる（D-2・2-7）。新しく立てたら真。
    #[inline]
    pub(crate) fn mark_shared(&self) -> bool {
        mgmt::mark(self.word_ptr())
    }

    /// 共有中の bit が立っているか。
    #[inline]
    pub(crate) fn is_shared(&self) -> bool {
        self.word() & mgmt::SHARED != 0
    }

    /// 最後の参照を捨てるときの、中身を捨てて確保を返す経路。⚠ 呼ぶ所に展開させない（`InstRef::free` と同じ理由）。
    ///
    /// # Safety
    /// `self` が最後の参照であること（参照カウント 1）。
    #[cold]
    #[inline(never)]
    unsafe fn free(&mut self) {
        // 深くつながった値は再帰せずに捨てる（open_bugs.md の #59）
        if thread_stack::nearly_full() {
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
    unsafe fn free_flat(block: NonNull<CollBlock<T>>) {
        let mut last = std::mem::ManuallyDrop::new(SharedColl { block, _not_send: PhantomData });
        // SAFETY: 呼ぶ側の約束（最後の参照）
        thread_stack::flat(move || unsafe { last.free_now() });
    }

    /// [`Self::free`] の本体（スタックの残りを見ない）。
    ///
    /// # Safety
    /// [`Self::free`] と同じ。
    #[inline(always)]
    unsafe fn free_now(&mut self) {
        debug_assert_eq!(self.word() & (mgmt::WRITE | mgmt::READ_MASK), 0, "a collection freed while borrowed");
        // 持ち主のスレッドだけが使う値をほかのスレッドで捨てるときは、中身を残す（`CollKind::may_drop_here`・2-10 の ⅳ）
        // SAFETY: 最後の参照なので、ほかに中身を触る者はいない
        if self.word() & mgmt::SHARED != 0 && !unsafe { self.data_nn().as_ref() }.may_drop_here() {
            return;
        }
        if let Some(kind) = T::CENSUS {
            crate::obj_census::freed(kind);
        }
        // 放したブロックのフラグ（3-8）。feature のビルドは確保を返さず、中身だけ捨てる（フラグをアロケータに上書きさせない・`QUARANTINE`）
        if crate::obj_census::QUARANTINE {
            // SAFETY: 最後の参照。中身は 1 度だけ捨て、ブロックは使わない
            unsafe {
                std::ptr::drop_in_place(self.data_nn().as_ptr());
                self.word_ptr().write(mgmt::POISON);
            }
            return;
        }
        // SAFETY: 最後の参照。ブロックは `from_data` が `Box` で確保した
        drop(unsafe { Box::from_raw(self.block.as_ptr()) });
    }

    /// 読むために借りる。書くために借りている者がいればパニックする（`RefCell::borrow` と同じ。共有中なら、返すのを待つ・[`wait_shared`]）。
    #[inline]
    #[track_caller]
    pub fn borrow(&self) -> CollReadGuard<'_, T> {
        match self.try_borrow() {
            Ok(g) => g,
            Err(_) => wait_shared(self.word_ptr(), || self.try_borrow().ok())
                .unwrap_or_else(|| borrow_failed("already mutably borrowed: the collection is being written")),
        }
    }

    /// 書くために借りる。誰かが借りていればパニックする（`RefCell::borrow_mut` と同じ。共有中なら、返すのを待つ・[`wait_shared`]）。
    #[inline]
    #[track_caller]
    pub fn borrow_mut(&self) -> CollWriteGuard<'_, T> {
        match self.try_borrow_mut() {
            Ok(g) => g,
            Err(_) => wait_shared(self.word_ptr(), || self.try_borrow_mut().ok())
                .unwrap_or_else(|| borrow_failed("already borrowed: the collection is being read or written")),
        }
    }

    /// 読むために借りる。書くために借りている者がいれば `Err`（パニックしない）。読みの数が 14 bit を超えるならパニックする。
    #[inline]
    pub fn try_borrow(&self) -> Result<CollReadGuard<'_, T>, CollBorrowError> {
        if !mgmt::try_read(self.word_ptr()) {
            return Err(CollBorrowError);
        }
        Ok(CollReadGuard { data: self.data_nn(), word: self.word_ptr(), _life: PhantomData })
    }

    /// [`Self::try_borrow`] と同じ。ただし共有中でも、書くために借りている者を待たない。
    /// このスレッド自身が書くために借りている間に来うる所が使う（待つと返る者がいない）。
    pub(crate) fn try_borrow_now(&self) -> Result<CollReadGuard<'_, T>, CollBorrowError> {
        if !mgmt::try_read_now(self.word_ptr()) {
            return Err(CollBorrowError);
        }
        Ok(CollReadGuard { data: self.data_nn(), word: self.word_ptr(), _life: PhantomData })
    }

    /// 書くために借りる。誰かが借りていれば `Err`（パニックしない）。
    #[inline]
    pub fn try_borrow_mut(&self) -> Result<CollWriteGuard<'_, T>, CollBorrowError> {
        if !mgmt::try_write(self.word_ptr()) {
            return Err(CollBorrowError);
        }
        // 借りた時点で共有中でなければ、返すときに共有中になっていたら中を走査する（借りている間に共有中の容器へ入った・
        // タスクへ渡した: フラグを立てた側は書く借用のため中をたどれない）
        let scan = self.word() & mgmt::SHARED == 0;
        Ok(CollWriteGuard { data: self.data_nn(), word: self.word_ptr(), scan, _life: PhantomData })
    }

    /// 借用のフラグを立てずに読む（`RefCell::try_borrow_unguarded` と同じ）。書くために借りている者がいれば `Err`。
    ///
    /// # Safety
    /// 返した参照を使い終わるまで、誰もこの中身を書くために借りないこと。
    #[inline]
    pub unsafe fn try_borrow_unguarded(&self) -> Result<&T, CollBorrowError> {
        if !mgmt::unwritten(self.word_ptr()) {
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

    /// 借用のフラグを見ずに中身のポインタを返す（`RefCell::as_ptr` と同じ）。読み書きするときは、その間に誰も借りないことを
    /// 呼ぶ側が保証する。
    #[inline]
    pub fn data_ptr(&self) -> *mut T {
        self.data_nn().as_ptr()
    }

    /// 参照カウントを 1 足す。参照は作らない（呼ぶ側が値をビット単位で写して作る）。数があふれたら止める（`Rc` と同じ）。
    ///
    /// # Safety
    /// 足した 1 つ分の参照を、`std::ptr::read` などで 1 つ作って持つこと（作らなければリーク、2 つ作れば解放済みの
    /// メモリを使う）。
    #[inline(always)]
    pub unsafe fn increment_strong_count(&self) {
        mgmt::inc(self.word_ptr());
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

    /// 参照カウント。
    #[inline]
    pub fn strong_count(&self) -> usize {
        (self.word() & mgmt::COUNT) as usize
    }

    /// ポインタ `addr`（[`Self::addr`] が返した値）のブロックへの参照を 1 つ作る（参照カウントを 1 足す）。
    ///
    /// # Safety
    /// `addr` は型 `T` のブロックで、確保を返していないこと（生きているか、捨てずに残したブロック・`CollKind::may_drop_here`）。
    ///
    /// 例: `let g = unsafe { GenRef::from_addr(addr) };`（生きているジェネレータの表から）
    #[inline]
    pub unsafe fn from_addr(addr: usize) -> Self {
        // SAFETY: 呼ぶ側がブロックの生存を守る。null でない
        let r = SharedColl { block: unsafe { NonNull::new_unchecked(addr as *mut CollBlock<T>) }, _not_send: PhantomData };
        // SAFETY: 上で 1 つ作った
        unsafe { r.increment_strong_count() };
        r
    }

    /// ブロックのバイト 0〜7（管理用の 8 バイト）のポインタ（生成コードの持つポインタ・object_memory_plan.md 3-9・`owned_addr`）。
    #[inline]
    pub(crate) fn block_ptr(&self) -> *mut u64 {
        self.word_ptr()
    }

    /// ブロックの先頭へのポインタ `p` の参照カウントを 1 足す（`owned_addr::retain`）。
    ///
    /// # Safety
    /// `p` は生きている型 `T` のブロックの [`Self::block_ptr`]。
    pub(crate) unsafe fn retain_block(p: *mut u64) {
        mgmt::inc(p);
    }

    /// ブロックの先頭へのポインタ `p` の参照を 1 つ手放す（0 になったら放す・`owned_addr::release`）。
    ///
    /// # Safety
    /// `p` は生きている型 `T` のブロックの [`Self::block_ptr`] で、呼ぶ側が参照を 1 つ持っていること。
    pub(crate) unsafe fn release_block(p: *mut u64) {
        // SAFETY: 呼ぶ側が持つ 1 つの参照をここで作って捨てる（バイト 0〜7 はブロックの先頭・`repr(C)`）
        drop(SharedColl::<T> { block: unsafe { NonNull::new_unchecked(p.cast::<CollBlock<T>>()) }, _not_send: PhantomData });
    }

    /// ブロックの先頭へのポインタ `p` が持つ参照を 1 つ受け取って参照にする（参照カウントは変えない・タグ付きのスロットの中身・3-27 の ⅰ）。
    ///
    /// # Safety
    /// `p` は生きている型 `T` のブロックの [`Self::block_ptr`] で、呼ぶ側が参照を 1 つ持っていること（その参照は返す値が持つ）。
    #[inline]
    pub(crate) unsafe fn adopt_block(p: *mut u64) -> Self {
        // SAFETY: 呼ぶ側の約束（バイト 0〜7 はブロックの先頭・`repr(C)`）
        SharedColl { block: unsafe { NonNull::new_unchecked(p.cast::<CollBlock<T>>()) }, _not_send: PhantomData }
    }

    /// 参照を 1 つ持ったまま、ブロックの先頭へのポインタにする（生成コードの持っているポインタ・object_memory_plan.md 3-11）。参照はポインタが持ち、
    /// [`Self::release_block`] か `owned_addr::release` で手放す。
    pub(crate) fn into_block(self) -> *mut u64 {
        let p = self.block_ptr();
        std::mem::forget(self);
        p
    }

    /// ブロックの先頭へのポインタ `p` のブロックを指す参照を 1 つ作る（参照カウントを 1 足す・`owned_addr::to_value`）。
    ///
    /// # Safety
    /// `p` は生きている型 `T` のブロックの [`Self::block_ptr`]。
    pub(crate) unsafe fn clone_from_block(p: *mut u64) -> Self {
        // SAFETY: 呼ぶ側がブロックの生存を守る
        unsafe { Self::from_addr(p as usize) }
    }

    /// ブロックのバイト 8〜15（組み込みの型記述子のポインタ・D-13）。
    #[inline]
    pub fn desc_addr(&self) -> usize {
        // SAFETY: バイト 8〜15 は作った後は変えない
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
        // 最後の参照ならバイト 0〜7 はちょうど 1（借用の守りは参照を借りて生きるので、最後の参照を捨てるときに借用のフラグは立っていない）。
        // ⚠ 参照カウントの bit だけを取り出して比べない: `Value` を捨てる所すべてに展開される命令を 1 つでも減らす（2-4 の ② ⅳ で、
        //   この形にする前は VM の k3 で `Value` を捨てる時間が `Rc` の頃の倍近くになった）
        self.release();
    }
}

impl<T: CollKind> SharedColl<T> {
    /// 参照を 1 つ減らす（[`Drop`] の本体・呼ぶ所に展開させない）。
    #[inline(never)]
    fn release(&mut self) {
        if !mgmt::dec_is_last(self.word_ptr()) {
            return;
        }
        // SAFETY: 最後の参照
        unsafe { self.free() }
    }
}

impl<T: CollKind + std::fmt::Debug> std::fmt::Debug for SharedColl<T> {
    /// 包む前（`Rc<RefCell<..>>` の `Debug`）と同じ形に出す。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.try_borrow_now() {
            Ok(data) => f.debug_struct("RefCell").field("value", &*data).finish(),
            Err(_) => f.write_str("RefCell { value: <borrowed> }"),
        }
    }
}

/// 読むための借用（`std::cell::Ref` に当たる）。捨てると読みの数を 1 減らす。中身と先頭へのポインタをそのまま持つ（`InstReadGuard` と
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
        mgmt::end_read(self.word);
    }
}

impl<T: std::fmt::Debug> std::fmt::Debug for CollReadGuard<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

/// 書くための借用（`std::cell::RefMut` に当たる）。捨てると書きのフラグを下ろす。
///
/// 共有中（D-2・2-7）の容器へ入れた値には共有中のフラグを立てる: 書いた借用を返すとき、容器が共有中なら中を走査する（`scan`）。
/// `push` / `set` などの格納（下の `impl CollWriteGuard<'_, ListData>` / `<'_, DictData>`）は入れる値だけにフラグを立て、走査を
/// 起こさない（共有中の list へ足し続けるループが要素の数の 2 乗にならない）。
///
/// - `scan`: 返すときに中を走査するか。中身を `&mut` で触った（`deref_mut`）か、借りた時点で共有中でなかったら真
pub struct CollWriteGuard<'a, T: CollKind> {
    data: NonNull<T>,
    word: *mut u64,
    scan: bool,
    _life: PhantomData<&'a T>,
}

impl<T: CollKind> std::ops::Deref for CollWriteGuard<'_, T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        // SAFETY: 書きのフラグを立ててあるので、ほかに借りている者はいない
        unsafe { self.data.as_ref() }
    }
}

impl<T: CollKind> std::ops::DerefMut for CollWriteGuard<'_, T> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut T {
        self.scan = true;
        // SAFETY: 同上
        unsafe { self.data.as_mut() }
    }
}

impl<T: CollKind> CollWriteGuard<'_, T> {
    /// 共有中の容器へ入れる値に共有中のフラグを立てる（容器が共有中でなければ何もしない）。
    #[inline(always)]
    fn mark_stored(&self, v: &super::Value) {
        if mgmt::load(self.word) & mgmt::SHARED != 0 {
            super::share_mark::mark_value_cold(v);
        }
    }

    /// 中身への `&mut`（走査の要否を変えない: 呼ぶ側が入れる値にフラグを立てた）。
    #[inline(always)]
    fn data_mut(&mut self) -> &mut T {
        // SAFETY: 書きのフラグを立ててあるので、ほかに借りている者はいない
        unsafe { self.data.as_mut() }
    }

    /// 共有中の容器の書く借用を返す（中を走査してから書きのフラグを下ろす）。
    #[cold]
    #[inline(never)]
    fn end_write_shared(&mut self) {
        if self.scan {
            // SAFETY: まだ書きのフラグを立ててある
            unsafe { self.data.as_ref() }.mark_contents();
        }
        mgmt::end_write(self.word);
    }
}

/// 格納（D-2・2-7: 入れる値だけにフラグを立てる・`ListData` の同じ名前のメソッドを覆う）。
impl CollWriteGuard<'_, ListData> {
    #[inline(always)]
    pub fn push(&mut self, v: super::Value) {
        self.mark_stored(&v);
        self.data_mut().push(v)
    }

    #[inline(always)]
    pub fn try_push(&mut self, v: super::Value) -> Result<(), super::Value> {
        self.mark_stored(&v);
        self.data_mut().try_push(v)
    }

    #[inline(always)]
    pub fn set(&mut self, i: usize, v: super::Value) -> super::Value {
        self.mark_stored(&v);
        self.data_mut().set(i, v)
    }

    #[inline(always)]
    pub fn replace_at(&mut self, i: usize, v: super::Value) -> Result<super::Value, super::Value> {
        self.mark_stored(&v);
        self.data_mut().replace_at(i, v)
    }
}

/// 格納（上と同じ・`DictData` の同じ名前のメソッドを覆う）。
impl CollWriteGuard<'_, DictData> {
    #[inline(always)]
    pub(crate) fn push_prehashed(&mut self, hash: u64, key: super::Value, value: super::Value) {
        self.mark_stored(&key);
        self.mark_stored(&value);
        self.data_mut().push_prehashed(hash, key, value)
    }

    #[inline(always)]
    pub(crate) fn set_at(&mut self, idx: usize, value: super::Value) {
        self.mark_stored(&value);
        self.data_mut().set_at(idx, value)
    }

    #[inline(always)]
    pub(crate) fn replace_at(&mut self, idx: usize, value: super::Value) -> Result<super::Value, super::Value> {
        self.mark_stored(&value);
        self.data_mut().replace_at(idx, value)
    }
}

impl<T: CollKind> Drop for CollWriteGuard<'_, T> {
    #[inline(always)]
    fn drop(&mut self) {
        let w = mgmt::load(self.word);
        if w & mgmt::SHARED != 0 {
            self.end_write_shared();
        } else {
            mgmt::end_write_unshared(self.word, w);
        }
    }
}

impl<T: CollKind + std::fmt::Debug> std::fmt::Debug for CollWriteGuard<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

#[cfg(test)]
#[path = "coll_ref/tests.rs"]
mod tests;
