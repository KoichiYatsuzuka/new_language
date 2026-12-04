// value/coll_ref.rs — `list` / `dict` を指す型 `ListRef` / `DictRef`（object_memory_plan.md 1-2）。
//
// `Value::List` / `Value::Dict` が持つ「中身への参照」を型に包み、参照の数・借用・同一性・生成の操作をすべてこの型の
// メソッドに集める（インスタンスの `InstRef`〔`inst_ref.rs`・1-1〕と同じ形）。今の中身は `Rc<RefCell<..>>` のままで、
// 動作は包む前と同じ。
// ⚠ 同じ計画のフェーズ 2（2-3）で、中身を「管理用の語を先頭に持ち、決まった位置に長さ・領域の番地を置く塊」へ替える。
//   そのとき変えるのはこのファイルだけで済むように、**`Rc` / `RefCell` の API をこの型の外へ出さない**こと
//   （`Deref` で `RefCell` を見せない・中身の `Rc` を返すメソッドを作らない）。
// ⚠ 2 つの型のメソッドは同じなのでマクロで作る。フェーズ 2 で並びが分かれたら、型ごとの実装に書き分ける。

use std::cell::{BorrowError, BorrowMutError, Ref, RefCell, RefMut};
use std::rc::Rc;

use super::{DictData, ListData};

/// 中身 `$inner` への共有・可変の参照の型 `$name` を作る。メソッドは `InstRef` と同じ組
/// （`new` / `borrow` / `borrow_mut` / `try_borrow` / `try_borrow_mut` / `try_borrow_unguarded` / `replace` / `data_ptr` /
/// `increment_strong_count` / `ptr_eq` / `addr` / `strong_count` / `weak_count`・`Clone`・`Debug`）。
///
/// 例: `shared_coll_ref!(/** 説明 */ ListRef, ListData, Vec<Value>);`（中身の型・`new` の引数の型）
macro_rules! shared_coll_ref {
    ($(#[$meta:meta])* $name:ident, $inner:ty, $arg:ty) => {
        $(#[$meta])*
        #[repr(transparent)]
        #[derive(Clone)]
        pub struct $name(Rc<RefCell<$inner>>);

        // ⚠ 型によっては使わないメソッドがある（2 つの型と `InstRef` で同じ組をそろえておき、フェーズ 2 で中身を替える
        //   ときに呼ぶ側を変えずに済むようにするため）。
        #[allow(dead_code)]
        impl $name {
            /// 中身 `data`（`list` は要素の `Vec<Value>`・どの値も入る並び）から、参照の数 1 の参照を作る。
            #[inline]
            pub fn new(data: $arg) -> $name {
                $name(Rc::new(RefCell::new(<$inner>::from(data))))
            }

            /// 作った中身 `data` から、参照の数 1 の参照を作る（`list` の要素の並びの種類を決めて作ったとき・D-16）。
            #[inline]
            pub fn from_data(data: $inner) -> $name {
                $name(Rc::new(RefCell::new(data)))
            }

            /// 読むために借りる。書くために借りている者がいればパニックする（`RefCell::borrow` と同じ）。
            #[inline]
            #[track_caller]
            pub fn borrow(&self) -> Ref<'_, $inner> {
                self.0.borrow()
            }

            /// 書くために借りる。誰かが借りていればパニックする（`RefCell::borrow_mut` と同じ）。
            #[inline]
            #[track_caller]
            pub fn borrow_mut(&self) -> RefMut<'_, $inner> {
                self.0.borrow_mut()
            }

            /// 読むために借りる。書くために借りている者がいれば `Err`（パニックしない）。
            #[inline]
            pub fn try_borrow(&self) -> Result<Ref<'_, $inner>, BorrowError> {
                self.0.try_borrow()
            }

            /// 書くために借りる。誰かが借りていれば `Err`（パニックしない）。
            #[inline]
            pub fn try_borrow_mut(&self) -> Result<RefMut<'_, $inner>, BorrowMutError> {
                self.0.try_borrow_mut()
            }

            /// 借用の印を立てずに読む（`RefCell::try_borrow_unguarded` と同じ）。書くために借りている者がいれば `Err`。
            ///
            /// # Safety
            /// 返した参照を使い終わるまで、誰もこの中身を書くために借りないこと。
            #[inline]
            pub unsafe fn try_borrow_unguarded(&self) -> Result<&$inner, BorrowError> {
                // SAFETY: 呼ぶ側が上の条件を守る
                unsafe { self.0.try_borrow_unguarded() }
            }

            /// 中身を `data` に置き換え、前の中身を返す（`RefCell::replace` と同じ）。誰かが借りていればパニックする。
            #[inline]
            #[track_caller]
            pub fn replace(&self, data: $inner) -> $inner {
                self.0.replace(data)
            }

            /// 借用の印を見ずに中身の番地を返す（`RefCell::as_ptr` と同じ）。読み書きするときは、その間に誰も借りないことを
            /// 呼ぶ側が保証する。
            #[inline]
            pub fn data_ptr(&self) -> *mut $inner {
                self.0.as_ptr()
            }

            /// 参照の数を 1 足す。参照は作らない（呼ぶ側が値をビット単位で写して作る）。
            ///
            /// # Safety
            /// 足した 1 つ分の参照を、`std::ptr::read` などで 1 つ作って持つこと（作らなければリーク、2 つ作れば解放済みの
            /// メモリを使う）。
            #[inline(always)]
            pub unsafe fn increment_strong_count(&self) {
                // SAFETY: `self.0` は生きている `Rc` なので、その番地は `Rc::into_raw` と同じ形で有効
                unsafe { Rc::increment_strong_count(Rc::as_ptr(&self.0)) }
            }

            /// `a` と `b` が同じ中身を指すか（`===`・写しの判定）。
            #[inline]
            pub fn ptr_eq(a: &$name, b: &$name) -> bool {
                Rc::ptr_eq(&a.0, &b.0)
            }

            /// 同一性の鍵（中身の番地）。⚠ 解放した後は別の値が同じ値を使いうるので、生かしている間だけ鍵にすること。
            #[inline]
            pub fn addr(&self) -> usize {
                Rc::as_ptr(&self.0) as usize
            }

            /// 強い参照の数。
            #[inline]
            pub fn strong_count(&self) -> usize {
                Rc::strong_count(&self.0)
            }

            /// 弱い参照の数。⚠ `list` / `dict` を弱い参照で指す所は無いので、今はいつも 0（object_memory_plan.md D-3 で無くす）。
            #[inline]
            pub fn weak_count(&self) -> usize {
                Rc::weak_count(&self.0)
            }

            /// 弱い参照を作る（**テストだけ**）。弱い参照があるときに写す道（`is_unshared` / `plain_list_alone` の
            /// `weak_count() == 0`）と、値が解放されたかを確かめるテストが使う。⚠ D-3 で弱い参照を無くすとき、一緒に消す。
            ///
            /// 例: `let w = xs.downgrade(); drop(xs); assert_eq!(w.strong_count(), 0);`
            #[cfg(test)]
            pub fn downgrade(&self) -> std::rc::Weak<RefCell<$inner>> {
                Rc::downgrade(&self.0)
            }
        }

        impl std::fmt::Debug for $name {
            /// 包む前（`Rc<RefCell<..>>` の `Debug`）と同じ表示にする。
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                std::fmt::Debug::fmt(&self.0, f)
            }
        }
    };
}

shared_coll_ref!(
    /// Arrow の `list` の中身（要素の並び）への参照（共有・可変）。`Value::List` の中身。
    ///
    /// メンバー:
    /// - `0`（`Rc<RefCell<Vec<Value>>>`・private）: 今の実体
    ///
    /// 例:
    /// ```ignore
    /// let xs = ListRef::new(vec![Value::Int(1)]);
    /// xs.borrow_mut().push(Value::Int(2));
    /// assert_eq!(xs.borrow().len(), 2);
    /// ```
    ListRef,
    ListData,
    Vec<super::Value>
);

shared_coll_ref!(
    /// Arrow の `dict` の中身（[`DictData`]）への参照（共有・可変）。`Value::Dict` の中身。
    ///
    /// メンバー:
    /// - `0`（`Rc<RefCell<DictData>>`・private）: 今の実体
    ///
    /// 例:
    /// ```ignore
    /// let d = DictRef::new(DictData::new("str".to_string(), "int".to_string()));
    /// let n = d.borrow().len();
    /// ```
    DictRef,
    DictData,
    DictData
);

#[cfg(test)]
#[path = "coll_ref/tests.rs"]
mod tests;
