//! 起動用 exe（full_compile_plan.md 3-4）。`arrow --standalone <入口> -o <フォルダ>` が `<フォルダ>/<入口の名前>.exe` として写す。
//!
//! ```text
//! <フォルダ>/<入口の名前>.exe          この exe
//! <フォルダ>/arrow_runtime.dll         付属 DLL（crates/arrow-runtime）
//! <フォルダ>/modules/standalone.json   {"entry": "app/run.arc", "format": 3, "runtime": "<付属 DLL の版>"}
//! <フォルダ>/modules/...               .arc
//! ```
//!
//! 引数は全部利用者の引数として付属 DLL に渡し（`args` の dict・`arrow <入口>.ar <引数>` の入口より後と同じ規則）、DLL が返した終了コードで
//! 終わる。標準入出力はこのプロセスのものを DLL がそのまま使う。探すのはこの exe のフォルダだけ（作業ディレクトリ・PATH は見ない）。
//! ⚠ 付属 DLL の版が `standalone.json` の `runtime`（`.arc` を作った arrow の版）と違えば走らせない（`.arc` の生成コードと付属 DLL のコールバックが合わない）。

use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};

/// `standalone.json` の形の版（`src/partial_compiler/standalone.rs` の `MANIFEST_FORMAT` と同じ）。
const MANIFEST_FORMAT: u64 = 3;

type Run = unsafe extern "C" fn(*const c_char, i32, *const *const c_char) -> i32;
type Version = unsafe extern "C" fn() -> *const c_char;

fn main() {
    let code = run().unwrap_or_else(|e| {
        eprintln!("Error: {e}");
        1
    });
    std::process::exit(code);
}

fn run() -> Result<i32, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program's own file: {e}"))?;
    let dir = exe.parent().ok_or_else(|| format!("'{}' has no folder", exe.display()))?;
    let (entry, runtime) = read_manifest(&dir.join("modules"))?;
    // 利用者の引数（UTF-8 でないものはエラー。`arrow.exe` はここでパニックする）
    let args = std::env::args_os()
        .skip(1)
        .enumerate()
        .map(|(i, a)| {
            a.into_string()
                .map_err(|a| format!("argument {} is not valid Unicode: {a:?}", i + 1))
                .and_then(|s| CString::new(s).map_err(|_| format!("argument {} contains a NUL character", i + 1)))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let dll = dir.join(libloading::library_filename("arrow_runtime"));
    // ⚠ 読んだ DLL は手放さない（終わるまで使う・exit で終わる）
    let lib = unsafe { libloading::Library::new(&dll) }
        .map_err(|e| format!("cannot load '{}': {}", dll.display(), cause(&e)))?;
    let missing = |name: &str, e: libloading::Error| format!("'{}' has no function '{name}': {e}", dll.display());
    let version =
        unsafe { lib.get::<Version>(b"arrow_runtime_version\0") }.map_err(|e| missing("arrow_runtime_version", e))?;
    let have = unsafe { CStr::from_ptr(version()) }.to_string_lossy().into_owned();
    if have != runtime {
        return Err(format!(
            "'{}' is version '{have}', but the program was built for '{runtime}'; build the program again with the arrow that made this DLL",
            dll.display()
        ));
    }
    let run = unsafe { lib.get::<Run>(b"arrow_run_entry\0") }.map_err(|e| missing("arrow_run_entry", e))?;
    let entry = CString::new(entry.to_string_lossy().into_owned())
        .map_err(|_| "the entry path contains a NUL character".to_string())?;
    let argv: Vec<*const c_char> = args.iter().map(|a| a.as_ptr()).collect();
    let argc = i32::try_from(argv.len()).map_err(|_| "too many arguments".to_string())?;
    let code = unsafe { run(entry.as_ptr(), argc, argv.as_ptr()) };
    std::mem::forget(lib);
    Ok(code)
}

/// `modules/standalone.json` から、入口の `.arc` のパスと、`.arc` を作った arrow の版（`runtime`）を読む。
fn read_manifest(modules: &Path) -> Result<(PathBuf, String), String> {
    let path = modules.join("standalone.json");
    let broken = |why: String| format!("cannot read '{}': {why}", path.display());
    let text = std::fs::read_to_string(&path).map_err(|e| broken(e.to_string()))?;
    let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| broken(e.to_string()))?;
    let format = json.get("format").and_then(serde_json::Value::as_u64);
    if format != Some(MANIFEST_FORMAT) {
        return Err(broken(format!("expected \"format\": {MANIFEST_FORMAT}; build the program again")));
    }
    let field =
        |name: &str| json.get(name).and_then(serde_json::Value::as_str).ok_or_else(|| broken(format!("no \"{name}\"")));
    // 入口は `/` で区切った `modules/` からの相対
    let entry = field("entry")?.split('/').fold(modules.to_path_buf(), |p, part| p.join(part));
    Ok((entry, field("runtime")?.to_string()))
}

/// 読み込めなかった理由（`libloading` の表示は `LoadLibraryExW failed` だけなので、OS のエラーを足す）。
fn cause(e: &libloading::Error) -> String {
    match std::error::Error::source(e) {
        Some(os) => format!("{e}: {os}"),
        None => e.to_string(),
    }
}
