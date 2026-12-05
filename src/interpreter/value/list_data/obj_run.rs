// value/list_data/obj_run.rs — `list[クラス]` の番地の並び `ObjRun`（object_memory_plan.md 3-1 の ⅲ の ④）。
//
// 番地の並び（`Vec<InstRef>`）を `Arc` で持ち、生成コードの `for` の入口（`native_api` の `iter_begin_pinned`）が要素を写さずに
// 並びごと共有できるようにする（書き込みの前に共有していれば並びを写す・写して書く）。
//
// ⚠ 共有するのは `for` の入口の写しだけ。`list` の写し（`Clone`）は今までどおり要素の参照を 1 つずつ足した別の並びにする:
//   インスタンスの参照の数を見て写しを省く判定（`is_unshared` など）は、並びを共有すると数が減って見え、誤って省く。`for` の入口の
//   写しはループ変数を属性の読み書きと受け手にしか使わない（値として外へ出ない）ので、参照の数が見えるのは並びの参照だけで足りる。
// ⚠ `Arc`（原子的な数）にした: 共有中の `list`（非同期タスクへ `mut` で渡した物）は、2 つのスレッドが同時に `for` の入口を通りうる。
//   書く側の確かめは原子的な読み 1 回（`strong_count`。弱い参照は作らない）で、書くたびに原子的な書き換えはしない。

use std::sync::Arc;

use super::super::InstRef;

/// `list[クラス]` の番地の並び。
///
/// メンバー:
/// - `0`（`Arc<Vec<InstRef>>`・private）: 要素の参照の並び（`InstRef` は `repr(transparent)` なので塊の番地の並び）
///
/// 読むのは `Deref`（`&Vec<InstRef>`）、書くのは [`ObjRun::make_mut`]、`for` の入口が共有するのは [`ObjRun::share`]。
///
/// 例:
/// ```ignore
/// let mut run = ObjRun::with_capacity(2);
/// run.make_mut().push(inst);
/// let snap = run.share();        // 並びを写さずに共有する
/// run.make_mut().pop();          // 共有しているので、先に並びを写してから書く（`snap` は変わらない）
/// ```
pub(super) struct ObjRun(Arc<Vec<InstRef>>);

impl ObjRun {
    /// 空の並び（要素 `n` 個分の領域を先に取る）。
    pub(super) fn with_capacity(n: usize) -> Self {
        ObjRun(Arc::new(Vec::with_capacity(n)))
    }

    /// 参照の並び `items` から。
    pub(super) fn from_vec(items: Vec<InstRef>) -> Self {
        ObjRun(Arc::new(items))
    }

    /// 書くための並び。`for` の入口と共有していれば、先に並びを写す（要素の参照を 1 つずつ足す）。
    #[inline(always)]
    pub(super) fn make_mut(&mut self) -> &mut Vec<InstRef> {
        if Arc::strong_count(&self.0) != 1 {
            self.unshare();
        }
        // 共有していた側が捨てた後の並びを書く: 捨てた側（`Release` の減算）より後に読み書きする
        std::sync::atomic::fence(std::sync::atomic::Ordering::Acquire);
        // SAFETY: 参照の数は 1 で弱い参照は作らない（`&mut self` が唯一の持ち主なので、ほかの誰も増やせない）
        unsafe { &mut *(Arc::as_ptr(&self.0) as *mut Vec<InstRef>) }
    }

    /// 共有している並びを写して自分の並びにする（[`Self::make_mut`] の遅い道）。
    #[cold]
    #[inline(never)]
    fn unshare(&mut self) {
        self.0 = Arc::new((*self.0).clone());
    }

    /// 並びの中身を取り出す（共有していれば写す）。`Value` の並びに広げる道が使う。
    pub(super) fn into_vec(self) -> Vec<InstRef> {
        Arc::try_unwrap(self.0).unwrap_or_else(|shared| (*shared).clone())
    }

    /// 並びを写さずに共有する（`for` の入口の写し・要素の参照の数は変えない）。
    #[inline]
    pub(super) fn share(&self) -> Arc<Vec<InstRef>> {
        Arc::clone(&self.0)
    }
}

impl Clone for ObjRun {
    /// 別の並び（要素の参照を 1 つずつ足す・モジュールの頭の説明）。
    fn clone(&self) -> Self {
        ObjRun(Arc::new((*self.0).clone()))
    }
}

impl std::ops::Deref for ObjRun {
    type Target = Vec<InstRef>;
    #[inline(always)]
    fn deref(&self) -> &Vec<InstRef> {
        &self.0
    }
}
