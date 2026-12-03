// value/inst_ref.rs — インスタンスを指す型 `InstRef`（object_memory_plan.md 1-1）。
//
// `Value::Instance` が持つ「インスタンスへの参照」を 1 つの型に包み、参照の数・借用・同一性・生成の操作を
// すべてこの型のメソッドに集める。今の中身は `Rc<RefCell<InstanceData>>` のままで、動作は包む前と同じ。
// ⚠ 同じ計画のフェーズ 2（2-2）で、中身を「管理用の語（参照の数・借用・共有中）を先頭に持つ 1 つの塊」へ替える。
//   そのとき変えるのはこのファイルだけで済むように、**`Rc` / `RefCell` の API をこの型の外へ出さない**こと
//   （`Deref` で `RefCell` を見せない・中身の `Rc` を返すメソッドを作らない）。

use std::cell::{BorrowError, BorrowMutError, Ref, RefCell, RefMut};
use std::rc::Rc;

use super::InstanceData;

/// インスタンスへの参照（共有・可変）。`Value::Instance` の中身。
///
/// メンバー:
/// - `0`（`Rc<RefCell<InstanceData>>`・private）: 今の実体。参照の数と借用の印は `Rc` / `RefCell` が持つ
///
/// 関数:
/// - `new`: インスタンスのデータから作る（参照の数 1）
/// - `borrow` / `borrow_mut` / `try_borrow` / `try_borrow_mut` / `try_borrow_unguarded`: 中身を読む・書くために借りる
/// - `ptr_eq` / `addr`: 同一性（同じインスタンスか・同一性の鍵）
/// - `strong_count` / `weak_count`: 参照の数（写しを省けるかの判定 `is_unshared` が使う）
/// - `clone`（`Clone`）: 参照を 1 つ増やす（インスタンスは写さない）
///
/// 例:
/// ```ignore
/// let r = InstRef::new(InstanceData::new_empty(class, 0));
/// let r2 = r.clone();               // 同じインスタンスを指す
/// assert!(InstRef::ptr_eq(&r, &r2));
/// r.borrow_mut().set_flags(0);
/// ```
#[repr(transparent)]
#[derive(Clone)]
pub struct InstRef(Rc<RefCell<InstanceData>>);

impl InstRef {
    /// インスタンスのデータ `data` から、参照の数 1 の参照を作る。
    ///
    /// 例: `InstRef::new(InstanceData::new_empty(class, 0))`
    #[inline]
    pub fn new(data: InstanceData) -> InstRef {
        InstRef(Rc::new(RefCell::new(data)))
    }

    /// 読むために借りる。書くために借りている者がいればパニックする（`RefCell::borrow` と同じ）。
    ///
    /// 例: `let n = r.borrow().boxed_fields.len();`
    #[inline]
    #[track_caller]
    pub fn borrow(&self) -> Ref<'_, InstanceData> {
        self.0.borrow()
    }

    /// 書くために借りる。誰かが借りていればパニックする（`RefCell::borrow_mut` と同じ）。
    ///
    /// 例: `r.borrow_mut().flags_or(INST_IMMUTABLE);`
    #[inline]
    #[track_caller]
    pub fn borrow_mut(&self) -> RefMut<'_, InstanceData> {
        self.0.borrow_mut()
    }

    /// 読むために借りる。書くために借りている者がいれば `Err`（パニックしない）。
    ///
    /// 例: `let Ok(inst) = r.try_borrow() else { return None };`
    #[inline]
    pub fn try_borrow(&self) -> Result<Ref<'_, InstanceData>, BorrowError> {
        self.0.try_borrow()
    }

    /// 書くために借りる。誰かが借りていれば `Err`（パニックしない）。
    ///
    /// 例: `let Ok(mut inst) = r.try_borrow_mut() else { return false };`
    #[inline]
    pub fn try_borrow_mut(&self) -> Result<RefMut<'_, InstanceData>, BorrowMutError> {
        self.0.try_borrow_mut()
    }

    /// 借用の印を立てずに読む（`RefCell::try_borrow_unguarded` と同じ）。書くために借りている者がいれば `Err`。
    ///
    /// # Safety
    /// 返した参照を使い終わるまで、誰もこのインスタンスを書くために借りないこと。
    // 使うのはネイティブのコールバックだけ（評価コアのビルドでは使わない・instance.rs の先頭と同じ）
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    #[inline]
    pub unsafe fn try_borrow_unguarded(&self) -> Result<&InstanceData, BorrowError> {
        // SAFETY: 呼ぶ側が上の条件を守る
        unsafe { self.0.try_borrow_unguarded() }
    }

    /// 中身を `data` に置き換え、前の中身を返す（`RefCell::replace` と同じ）。誰かが借りていればパニックする。
    /// 利用者のコードを呼ぶ間、中身を借りたままにしないために使う（取り出して処理し、戻す）。
    ///
    /// 例: `let mut inst = r.replace(InstanceData::new_empty(class.clone(), 0)); ..; r.replace(inst);`
    #[inline]
    #[track_caller]
    pub fn replace(&self, data: InstanceData) -> InstanceData {
        self.0.replace(data)
    }

    /// 借用の印を見ずに中身の番地を返す（`RefCell::as_ptr` と同じ）。
    ///
    /// 番地を作るだけなら安全だが、読み書きするときは、その間に誰もこのインスタンスを借りないことを呼ぶ側が保証する
    /// （生成コードへ塊の番地を渡す道・copy_alloc_speed_plan.md D-13 ④）。
    ///
    /// 例: `let block = unsafe { (*r.data_ptr()).raw.as_mut_ptr() };`
    // 使うのはネイティブのコールバックだけ（評価コアのビルドでは使わない・instance.rs の先頭と同じ）
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    #[inline]
    pub fn data_ptr(&self) -> *mut InstanceData {
        self.0.as_ptr()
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
        // SAFETY: `self.0` は生きている `Rc` なので、その番地は `Rc::into_raw` と同じ形で有効
        unsafe { Rc::increment_strong_count(Rc::as_ptr(&self.0)) }
    }

    /// `a` と `b` が同じインスタンスを指すか（`===`・写しの判定）。
    ///
    /// 例: `if InstRef::ptr_eq(&a, &b) { .. }`
    #[inline]
    pub fn ptr_eq(a: &InstRef, b: &InstRef) -> bool {
        Rc::ptr_eq(&a.0, &b.0)
    }

    /// 同一性の鍵（インスタンスの番地）。同じインスタンスを指す参照は同じ値を返し、生きている別のインスタンスとは
    /// 違う値になる。⚠ 解放した後は別のインスタンスが同じ値を使いうるので、生かしている間だけ鍵にすること。
    ///
    /// 例: `seen.insert(r.addr())`
    #[inline]
    pub fn addr(&self) -> usize {
        Rc::as_ptr(&self.0) as usize
    }

    /// 強い参照の数（このインスタンスを指す `InstRef` の数）。
    ///
    /// 例: `r.strong_count() <= 1`
    #[inline]
    pub fn strong_count(&self) -> usize {
        Rc::strong_count(&self.0)
    }

    /// 弱い参照の数。⚠ インスタンスを弱い参照で指す所は無いので、今はいつも 0（object_memory_plan.md D-3 で無くす）。
    ///
    /// 例: `r.weak_count() == 0`
    #[inline]
    pub fn weak_count(&self) -> usize {
        Rc::weak_count(&self.0)
    }
}

impl std::fmt::Debug for InstRef {
    /// 包む前（`Rc<RefCell<InstanceData>>` の `Debug`）と同じ表示にする。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.0, f)
    }
}

#[cfg(test)]
#[path = "inst_ref/tests.rs"]
mod tests;
