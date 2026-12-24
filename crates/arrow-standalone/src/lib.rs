//! 実行時の静的ライブラリ `arrow_standalone_rt.lib`（full_compile_plan.md 6-7）。`arrow --standalone-exe` が、モジュールの機械語と 1 つの exe に
//! リンクする。
//!
//! 中身は `arrow_core`（VM は入っていない・6-5）と、生成した `main` が呼ぶ入口だけ。

use arrow_core::{run_linked, LinkedSymbol};

/// 生成した `main` が呼ぶ入口（`src/linked.rs` の `MAIN_SYMBOL` と同じ名前）。プログラムを走らせ、プロセスを終える。
///
/// # Safety
/// `table` は `count` 個の [`LinkedSymbol`]（exe の中の定数・名前の順）。
#[export_name = concat!("arrow_linked_main_", env!("ARROW_BUILD_ID"))]
pub unsafe extern "C" fn linked_main(table: *const LinkedSymbol, count: usize) -> i32 {
    // SAFETY: 呼ぶ側の約束
    unsafe { run_linked(table, count) }
}
