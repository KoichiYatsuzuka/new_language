// live_tasks.rs — 走っている非同期タスクのスレッドの数。
//
// 数えるのは `interpreter/async_mgr.rs`、読むのは値の複製を省く所（評価器・コンパイル済みのコード）と文字列の書き足し
// （`shared_text`）。`shared_text` は評価器より下の層なので、どちらにも依存しないここに置く（structure_plan.md 2-1）。

use std::sync::atomic::{AtomicUsize, Ordering};

/// 走っている非同期タスクのスレッドの数（プロセスに 1 つ・copy_alloc_speed_plan.md D-8）。
///
/// `mut` の値を `let self` / `let` 仮引数で受けるときの複製は、タスクが同じ値を書き換えている最中でも `let` の
/// 見え方を守る役目を持つ（同 D-7）。読むだけの関数へ渡すときにこの複製を省くのは、**この数が 0 のときだけ**
/// （[`no_live_tasks`]）。1 つでも走っていれば今までどおり複製する。
/// ⚠ Arrow のコードを別のスレッドで走らせる所は `AsyncManagerData::try_schedule` だけ。増やしたら、ここで数えること。
pub(crate) static LIVE_TASKS: AtomicUsize = AtomicUsize::new(0);

/// 走っているタスクのスレッドが 1 つも無いか。
/// ⚠ タスクのスレッドの中から呼べば、自分が数に入っているので必ず `false`（タスクの中では省かない）。
#[inline]
pub(crate) fn no_live_tasks() -> bool {
    LIVE_TASKS.load(Ordering::Relaxed) == 0
}

/// `LIVE_TASKS` を 1 つ増やし、落とされたとき（スレッドの終わり・パニック）に 1 つ減らす。
pub(crate) struct LiveTaskGuard;

impl LiveTaskGuard {
    pub(crate) fn enter() -> Self {
        LIVE_TASKS.fetch_add(1, Ordering::SeqCst);
        LiveTaskGuard
    }
}

impl Drop for LiveTaskGuard {
    fn drop(&mut self) {
        LIVE_TASKS.fetch_sub(1, Ordering::SeqCst);
    }
}
