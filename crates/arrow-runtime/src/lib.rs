//! 付属 DLL `arrow_runtime.dll`（full_compile_plan.md 3-3）。`.arc` の機械語で、入口を実行する（VM は入っていない・6-5）。
//!
//! 公開する C の関数はこの 2 つだけ（文字列は UTF-8・NUL で終わる）:
//!
//! ```c
//! // 入口の .arc を実行し、プロセスの終了コード（0 = 正常・1 = エラー・101 = パニック）を返す。
//! // argv は利用者の引数（起動用 exe の引数から exe の名前を除いたもの）。1 つのプロセスで 1 回だけ呼ぶこと。
//! int32_t arrow_run_entry(const char *entry, int32_t argc, const char *const *argv);
//! // この DLL の版（"<arrow の版> layout <オブジェクトのレイアウトの版> build <ビルドの識別子>"）。.arc と合うかを確かめるのに使う
//! // （起動用 exe が standalone.json の runtime と照らす・3-4）。
//! const char *arrow_runtime_version(void);
//! ```
//!
//! 処理は全部 `arrow-core`（ルートの `arrow` と同じ `src/` の、VM の無い lib）の `run_entry` / `runtime_version` にある。ここは C の形に直すだけ。

use std::ffi::{c_char, CStr};

/// 入口の `.arc` を実行し、終了コードを返す（[`arrow_core::run_entry`]）。
///
/// # Safety
/// `entry` は NUL で終わる文字列、`argv` は `argc` 個の NUL で終わる文字列へのポインタの配列（`argc` が 0 なら NULL でよい）。
#[no_mangle]
pub unsafe extern "C" fn arrow_run_entry(entry: *const c_char, argc: i32, argv: *const *const c_char) -> i32 {
    let utf8 = |p: *const c_char, what: &str| -> Result<String, String> {
        if p.is_null() {
            return Err(format!("Error: arrow_run_entry: {what} is NULL"));
        }
        CStr::from_ptr(p)
            .to_str()
            .map(str::to_string)
            .map_err(|_| format!("Error: arrow_run_entry: {what} is not UTF-8"))
    };
    let parsed = (|| {
        let entry = utf8(entry, "the entry")?;
        let n = usize::try_from(argc).map_err(|_| format!("Error: arrow_run_entry: argc is negative ({argc})"))?;
        if n > 0 && argv.is_null() {
            return Err("Error: arrow_run_entry: argv is NULL".to_string());
        }
        let args = (0..n).map(|i| utf8(*argv.add(i), &format!("argv[{i}]"))).collect::<Result<Vec<_>, _>>()?;
        Ok((entry, args))
    })();
    match parsed {
        Ok((entry, args)) => arrow_core::run_entry(&entry, &args),
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// この DLL の版（[`arrow_core::runtime_version`]）。返す文字列は DLL が持ち続ける（解放しない）。
#[no_mangle]
pub extern "C" fn arrow_runtime_version() -> *const c_char {
    arrow_core::runtime_version().as_ptr()
}
