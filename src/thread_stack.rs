// thread_stack.rs — スレッドのスタックの残りと、深くつながった値をたどる処理の続き（open_bugs.md の #59 / #78・2026-12-23）。
//
// 値をコピーする・捨てる処理は、中の値を再帰でたどる。10 万個の節の連結リストのように深くつながった値では、再帰がスタックを使い切って
// プロセスごと落ちた。⇒ 子へ進む前にスタックの残りを見て（[`nearly_full`]）、少なければその子から先を再帰せずに、一覧から 1 つずつ
// 取り出して処理する（[`flat`]）。
//
// 例（共有中のフラグを立てる走査）:
//   if thread_stack::nearly_full() { let v = v.clone(); thread_stack::flat(move || mark(&v)) } else { mark(v) }
//
// 関数:
// - [`nearly_full`]: 残りが少ないか（2 命令で読んで比べるだけ）
// - [`flat`]: 1 段分の処理を一覧で走らせる。いちばん外の `flat` が、中から足されたものも全部済ませてから戻る
// - [`finished`]: `f` の中で一覧に足されたものを、戻る前に済ませる（辞書のキーのように、すぐ使う値を作るとき）
//
// ⚠ `flat` に渡すのは 1 段分だけを処理するもの（子は `nearly_full` を見直して、また `flat` に渡す）。残りの少ない所から呼ばれても終わる。

use std::cell::{Cell, RefCell};

/// インタープリターを走らせるスレッドのスタック（bug_fix.md B10 段階 2）。本体と非同期タスクのスレッドが使う。
///
/// ⚠⚠ 既定（Windows の main スレッドで 1 MB・`std::thread` で 2 MB）だと深さ 130〜300 の再帰でスタックが満ちる。`MAX_CALL_DEPTH` を
/// CPython 並み（1000）にするにはここが要る。⚠ 以前はタスクのスレッドだけ既定のままで、タスクの中の 300 段の再帰が `RecursionError` に
/// ならずにプロセスごと落ちた（open_bugs.md の #78）。
/// ⚠ 予約するだけで実メモリは触った分しか使われないので、大きめに取っても安い。
pub(crate) const INTERP_STACK_SIZE: usize = 64 * 1024 * 1024;

/// 残しておく大きさ（1 段分の処理と、その先で呼ぶ関数の分）。残りがこれより少なければ [`nearly_full`]。
/// ⚠ ほかの言語のスレッド（スタックは 1 MB のこともある）でも普通の値はそのままたどれるように、小さめにする。debug ビルドは 1 段が
///   数 KB あるので大きくする（辞書のキーのハッシュは 64 段まで再帰する）。
const MARGIN: usize = if cfg!(debug_assertions) { 1024 * 1024 } else { 256 * 1024 };

/// 1 段分の処理。
type Step = Box<dyn FnOnce()>;

thread_local! {
    /// [`flat`] / [`finished`] が一覧を済ませている間は真（中から足したものは、そちらが済ませる）。
    static RUNNING: Cell<bool> = const { Cell::new(false) };
    static STEPS: RefCell<Vec<Step>> = const { RefCell::new(Vec::new()) };
}

/// スタックの残りが少ないか。値をたどる再帰が、子へ進む前に見る。
///
/// ⚠ 値を 1 つ捨てるたびに見るので、2 命令で済ませる: 今のスタックのポインタから、OS が覚えているこのスレッドのスタックの下の端（TEB の
///   `DeallocationStack`）を引く。スレッドの変数に限りを覚える形は、小さいインスタンスの生成と解放が 6〜7% 遅くなった（#59 の測定）。
#[cfg(all(windows, target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn nearly_full() -> bool {
    let left: usize;
    // SAFETY: レジスタと、このスレッドの TEB の 1 語を読むだけ
    unsafe {
        std::arch::asm!("mov {0}, rsp", "sub {0}, gs:[0x1478]", out(reg) left, options(nostack, readonly));
    }
    left < MARGIN
}

/// [`nearly_full`]（スタックの端を直接読めない環境）: 最初に見た所から 1.5 MB までを使ってよいとみなす。
/// ⚠ 本体のスレッドとタスクのスレッドのスタックは [`INTERP_STACK_SIZE`]。VS Code 拡張の wasm のスタックは全部で 1 MB なので 512 KB まで。
#[cfg(not(all(windows, target_arch = "x86_64")))]
#[inline(always)]
pub(crate) fn nearly_full() -> bool {
    thread_local!(static FIRST: Cell<usize> = const { Cell::new(0) });
    let here = 0u8;
    let sp = std::ptr::addr_of!(here) as usize;
    if FIRST.get() == 0 {
        FIRST.set(sp);
    }
    FIRST.get().saturating_sub(sp) > if cfg!(target_arch = "wasm32") { 2 * MARGIN } else { 6 * MARGIN }
}

/// 1 段分の処理 `step` を、再帰せずに走らせる。もう一覧を済ませている途中（[`flat`] の中から呼ばれた）なら足すだけで戻る。
/// そうでなければ、`step` と、その中から足されたものを全部済ませてから戻る。
///
/// 例: `thread_stack::flat(move || rest.mark_children())`
#[cold]
#[inline(never)]
pub(crate) fn flat(step: impl FnOnce() + 'static) {
    let mut step: Option<Step> = Some(Box::new(step));
    let base = STEPS.try_with(|s| {
        let mut s = s.borrow_mut();
        s.push(step.take().expect("the step is moved once"));
        s.len() - 1
    });
    match base {
        Ok(base) if !RUNNING.get() => run_down_to(base),
        Ok(_) => {}
        // スレッドの終わりで一覧がもう無い（スレッドの変数の後始末の中）: その場で済ませる
        Err(_) => {
            if let Some(step) = step {
                step();
            }
        }
    }
}

/// `f` を呼び、その中で [`flat`] に渡されたものを全部済ませてから戻る。
///
/// 例: `let key = thread_stack::finished(|| copy(k)); let hash = hash_of(&key);`
pub(crate) fn finished<R>(f: impl FnOnce() -> R) -> R {
    // 済ませる途中でなければ、`flat` が自分で済ませる
    if !RUNNING.get() {
        return f();
    }
    let base = STEPS.with(|s| s.borrow().len());
    let r = f();
    run_down_to(base);
    r
}

/// 一覧を、長さ `base` になるまで済ませる。
#[cold]
#[inline(never)]
fn run_down_to(base: usize) {
    /// 済ませ終えたら（パニックでも）元に戻す。パニックで残ったものは走らせない。
    struct Reset {
        was_running: bool,
        base: usize,
    }
    impl Drop for Reset {
        fn drop(&mut self) {
            let rest = STEPS.with(|s| s.borrow_mut().split_off(self.base));
            RUNNING.set(self.was_running);
            drop(rest);
        }
    }
    let _reset = Reset { was_running: RUNNING.replace(true), base };
    while let Some(step) = STEPS.with(|s| {
        let mut s = s.borrow_mut();
        if s.len() > base { s.pop() } else { None }
    }) {
        step();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    /// `flat` は、中から足されたものも済ませてから戻る（入れ子の `flat` は足すだけ）。
    #[test]
    fn flat_finishes_everything_before_it_returns() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let (a, b) = (log.clone(), log.clone());
        flat(move || {
            a.borrow_mut().push(1);
            flat(move || b.borrow_mut().push(2));
            a.borrow_mut().push(3);
        });
        assert_eq!(*log.borrow(), [1, 3, 2]);
        assert!(!RUNNING.get());
    }

    /// `finished` は、済ませている途中でも、自分の中で足されたものだけを先に済ませる。
    #[test]
    fn finished_runs_only_its_own_steps() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let (a, b, c) = (log.clone(), log.clone(), log.clone());
        flat(move || {
            flat(move || b.borrow_mut().push("outer"));
            finished(|| flat(move || c.borrow_mut().push("inner")));
            a.borrow_mut().push("after");
        });
        assert_eq!(*log.borrow(), ["inner", "after", "outer"]);
    }

    /// 処理がパニックしても、残りを捨てて元の状態に戻る（次の `flat` は普通に走る）。
    #[test]
    fn a_panic_leaves_nothing_behind() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let a = log.clone();
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            flat(move || {
                flat(move || a.borrow_mut().push("dropped"));
                panic!("expected by the test");
            })
        }));
        assert!(failed.is_err());
        assert!(!RUNNING.get() && STEPS.with(|s| s.borrow().is_empty()) && log.borrow().is_empty());
        let b = log.clone();
        flat(move || b.borrow_mut().push("next"));
        assert_eq!(*log.borrow(), ["next"]);
    }

    /// 残りの少ない所まで再帰すると `nearly_full` が真になる（スタックは使い切らない）。
    #[test]
    fn nearly_full_stops_a_recursion_before_the_end() {
        fn down(n: usize) -> usize {
            let pad = std::hint::black_box([n; 32]);
            if nearly_full() { n } else { down(n + 1).max(pad[0]) }
        }
        let depth = std::thread::Builder::new()
            .stack_size(4 * MARGIN)
            .spawn(|| down(0))
            .unwrap()
            .join()
            .unwrap();
        assert!(depth > 1000, "stopped at {depth}");
    }
}
