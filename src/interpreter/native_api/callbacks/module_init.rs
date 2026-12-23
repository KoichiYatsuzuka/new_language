// callbacks/module_init.rs — モジュールの初期化関数（`ar_module_body`・`llvm_codegen::module_init`・full_compile_plan.md 5-3）が、
// 最上位の文 1 つごとに呼ぶ入口。中身は `exec/native_body.rs`。

use crate::interpreter::ModuleRun;

/// `module_stmt`: `run`（初期化関数が受け取った [`ModuleRun`]）の `index` 番目の文を走らせる。`label` は生成コードが書いた文の名前、`entries` は
/// 定義の中の式ごとの機械語の入口（`_tl`・機械語にならない式は 0）の配列。戻り値は状態（0 = 次の文へ・1 = 止まる）。
///
/// ⚠ ほかのコールバックと違い、エラーをスレッドの状態に積まない（`ModuleRun` が持つ）: 初期化関数を呼ぶ間は「コンパイル済みコードの呼び出し」に
///   数えない（`enter_native_call` をしない）ので、最上位の文が呼ぶ関数はこれまでどおり一番外の呼び出しで、終わるたびにアリーナを片づける。
pub(super) extern "C-unwind" fn ar_module_stmt(
    run: *mut std::ffi::c_void,
    index: i32,
    label_ptr: *const u8,
    label_len: i32,
    entries: *const usize,
    n_entries: i32,
) -> i32 {
    // SAFETY: `run` は `run_native_body` が初期化関数に渡した `ModuleRun`（呼び出しの間生きている）。名前と入口は DLL の定数
    let (run, label, entries) = unsafe {
        (
            &mut *run.cast::<ModuleRun<'_>>(),
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(label_ptr, label_len as usize)),
            if n_entries == 0 { &[][..] } else { std::slice::from_raw_parts(entries, n_entries as usize) },
        )
    };
    i32::from(!run.step(index as usize, label, entries))
}
