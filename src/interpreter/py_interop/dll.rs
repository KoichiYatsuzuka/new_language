// interpreter/py_interop/dll.rs — `python3XY.dll` を初めて使うときに読む（full_compile_plan.md 3-1・D-3）。
//
// ⚠⚠ `arrow.exe` は `python3XY.dll` を import しない。pyo3 が参照する `__imp_<名前>` のスロットと関数の入口は `build.rs` が作り、
//   このクレートのオブジェクトに入る（`python312.lib` の中身はリンクされない）。ここはそのスロットを `LoadLibrary` / `GetProcAddress`
//   で埋める。⇒ Python を使わないプログラムは `python3XY.dll` が無くても動く。
// ⚠ 読むのは次のどれかが最初に起きたとき:
//   - Arrow が CPython を使い始める入口（`import[py]`・`=> py_list[T]` などのキャスト）が [`require_python`] を呼んだとき。
//     読めなければ例外（`RuntimeError`）にする。
//   - それ以外の経路で pyo3 が CPython の関数を呼んだとき（関数のスロットははじめ読み込みの入口を指す）。読めなければ
//     理由を出して終わる（exit 1）。⚠ 入口を通さずに CPython へ入る経路を作らないこと（例外にできない）。
// DLL の探し方（3-5）:
//   1. `LoadLibrary` の既定（exe のフォルダ・System32・PATH など）。3-1 より前の `arrow.exe` が起動時に探したのと同じで、PATH で選べる。
//   2. 無ければ、登録された Python（PEP 514・`import_fs::registered_python_dir`）のフォルダの DLL。python.org のインストーラーは PATH に
//      足さなくても登録する。DLL が頼る `vcruntime140.dll` もそのフォルダから読む（`LOAD_WITH_ALTERED_SEARCH_PATH`）。
// ⚠ 標準ライブラリは CPython が DLL の隣（`Lib\os.py`）に探す。2 は `Lib\os.py` が無ければ使わない（CPython の初期化は失敗すると
//   プロセスごと止まり、例外にできない）。1 は確かめない（3-1 より前と同じ。PYTHONHOME などで CPython が別に見つけることがある）。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

include!(concat!(env!("OUT_DIR"), "/py_dll_slots.rs"));

extern "C" {
    /// `build.rs` が作ったスロット（`__imp_<名前>` が並ぶ）。関数のスロットははじめ `__ar_py_lazy_<i>` を指し、データは 0。
    static __ar_py_slots: [AtomicUsize; PY_SLOTS];
}

/// 読み込んだ結果（1 回だけ読む。失敗も覚えておき、同じ理由を返す）。成功なら、DLL に無かった関数のスロットの番号。
static LOADED: OnceLock<Result<Vec<usize>, String>> = OnceLock::new();

/// `python3XY.dll` を読み、スロットを埋める（2 回目からは結果を返すだけ）。`what` は使おうとしたもの（エラーの文に入れる）。
pub(crate) fn require_python(what: &str) -> Result<(), String> {
    match LOADED.get_or_init(load) {
        Ok(_) => Ok(()),
        Err(e) => Err(format!("RuntimeError: this program uses Python ({what}), but {e}")),
    }
}

/// このビルドが使う Python の版（`3.12`・`build.rs`）。
const PY_VERSION: &str = env!("ARROW_PY_VERSION");

/// `python3XY.dll` を探して読む（探し方はこのファイルの先頭）。見つからなければ、何が足りないかの説明。
fn open_python_dll() -> Result<libloading::os::windows::Library, String> {
    use libloading::os::windows::{Library, LOAD_WITH_ALTERED_SEARCH_PATH};
    let on_path = match unsafe { Library::new(PY_DLL) } {
        Ok(lib) => return Ok(lib),
        Err(e) => load_error(&e),
    };
    let Some(dir) = crate::import_fs::registered_python_dir() else {
        return Err(format!(
            "Python {PY_VERSION} was not found: {PY_DLL} is not next to the program, in System32 or on PATH ({on_path}), \
             and no Python {PY_VERSION} is registered (HKEY_CURRENT_USER or HKEY_LOCAL_MACHINE \
             Software\\Python\\PythonCore\\{PY_VERSION}); install Python {PY_VERSION} (64-bit) from python.org"
        ));
    };
    let landmark = dir.join("Lib").join("os.py");
    if !landmark.is_file() {
        return Err(format!(
            "the Python {PY_VERSION} registered at '{}' has no standard library ('{}' is missing); reinstall Python {PY_VERSION}",
            dir.display(),
            landmark.display()
        ));
    }
    let path = dir.join(PY_DLL);
    unsafe { Library::load_with_flags(&path, LOAD_WITH_ALTERED_SEARCH_PATH) }.map_err(|e| {
        format!("{PY_DLL} of the Python {PY_VERSION} registered at '{}' could not be loaded ({})", dir.display(), load_error(&e))
    })
}

fn load() -> Result<Vec<usize>, String> {
    // ⚠ 読んだ DLL は手放さない（CPython は終わるまで使い続ける）
    let lib = open_python_dll()?;
    let mut missing = Vec::new();
    for (i, name) in PY_NAMES.iter().enumerate() {
        let addr =
            unsafe { lib.get::<*const ()>(name.to_bytes_with_nul()) }.map(|s| s.into_raw().map_or(0, |f| f as usize));
        match addr {
            Ok(a) if a != 0 => unsafe { __ar_py_slots[i].store(a, Ordering::Release) },
            // ⚠ DLL に無い名前（版の違う DLL）は、関数ならはじめの値（読み込みの入口）のまま残し、呼ばれたら名前を出して止まる
            //   （`__ar_py_lazy_load`）。データは 0 のまま（読むのは pyo3 だけで、同じ版の DLL なら全部ある）。
            _ if i < PY_FUNCS => missing.push(i),
            _ => {}
        }
    }
    std::mem::forget(lib);
    Ok(missing)
}

fn load_error(e: &libloading::Error) -> String {
    match std::error::Error::source(e) {
        Some(os) => format!("{os}"),
        None => format!("{e}"),
    }
}

/// 関数のスロットがまだ読み込みの入口を指しているときに、`build.rs` の `__ar_py_lazy_common` から呼ばれる。`slot` はそのスロットの番地。
/// 戻ると、埋まったスロットへ飛び直す。読めない・DLL にその関数が無いときは理由を出して終わる（ここからは例外にできない）。
/// ⚠ `#[no_mangle]` にしない: アセンブリは `sym` で引き（`build.rs`）、名前を固定すると付属 DLL がこの関数を公開してしまう（3-3）。
extern "C" fn __ar_py_lazy_load(slot: *const AtomicUsize) {
    let base = unsafe { __ar_py_slots.as_ptr() };
    let index = (slot as usize - base as usize) / std::mem::size_of::<AtomicUsize>();
    let name = PY_NAMES.get(index).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let failure = match LOADED.get_or_init(load) {
        Err(e) => Some(format!("RuntimeError: this program uses Python (it called '{name}'), but {e}")),
        Ok(missing) if missing.contains(&index) => Some(format!("RuntimeError: {PY_DLL} has no function '{name}'")),
        Ok(_) => None,
    };
    if let Some(msg) = failure {
        eprintln!("{msg}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::types::PyAnyMethods;
    use std::process::Command;

    /// 子のプロセスで走らせるテスト（`AR_PY_DLL_CHILD` が無ければ何もしない）。テストのプロセスは 1 つなので、ほかのテストが
    /// DLL を読んだ後では、はじめの状態を試せない。
    #[test]
    fn child() {
        let Ok(mode) = std::env::var("AR_PY_DLL_CHILD") else { return };
        match mode.as_str() {
            // `require_python` を通らずに pyo3 が CPython へ入る: スロットのはじめの値（読み込みの入口）が DLL を読み、呼び出しを続ける
            "lazy" => {
                assert!(LOADED.get().is_none());
                let v: i64 =
                    pyo3::Python::with_gil(|py| py.eval_bound("6 * 7", None, None).unwrap().extract().unwrap());
                assert_eq!(v, 42);
                assert!(matches!(LOADED.get(), Some(Ok(_))));
            }
            // DLL が見つからない: 入口は例外の文を返し、それ以外の経路は理由を出して exit 1
            "missing" => {
                let e = require_python("test").unwrap_err();
                assert!(
                    e.starts_with(&format!(
                        "RuntimeError: this program uses Python (test), but Python {PY_VERSION} was not found: {PY_DLL} is not"
                    )),
                    "{e}"
                );
                assert!(e.contains(&format!("install Python {PY_VERSION} (64-bit) from python.org")), "{e}");
                pyo3::Python::with_gil(|_| ());
                unreachable!("the lazy entry should have exited");
            }
            other => panic!("unknown AR_PY_DLL_CHILD={other}"),
        }
    }

    /// `narrow`: PATH を System32 と Windows だけにする。`registry`: 登録された Python を見るか（見ないのは Python の無い機械の代わり）。
    fn run_child(mode: &str, narrow: bool, registry: bool) -> std::process::Output {
        let name = format!("{}::child", module_path!().split_once("::").map_or(module_path!(), |(_, rest)| rest));
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", &name, "--nocapture", "--test-threads=1"]).env("AR_PY_DLL_CHILD", mode);
        if narrow {
            let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
            cmd.env("PATH", format!(r"{root}\System32;{root}"));
        }
        if !registry {
            cmd.env("AR_PY_NO_REGISTRY", "1");
        }
        cmd.output().unwrap()
    }

    #[test]
    fn python_dll_is_loaded_on_first_use() {
        let out = run_child("lazy", false, true);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"), "{}", String::from_utf8_lossy(&out.stdout));
    }

    /// PATH に無くても、登録された Python（PEP 514）の DLL を読み、CPython が標準ライブラリを見つけて動く（3-5）。
    #[test]
    fn python_dll_is_found_through_the_registry() {
        if crate::import_fs::registered_python_dir().is_none() {
            println!("SKIPPED: no Python {PY_VERSION} is registered");
            return;
        }
        let out = run_child("lazy", true, true);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stdout).contains("1 passed"), "{}", String::from_utf8_lossy(&out.stdout));
    }

    #[test]
    fn a_missing_python_dll_is_reported() {
        let out = run_child("missing", true, false);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(1), "{stderr}");
        assert!(stderr.contains("RuntimeError: this program uses Python (it called '"), "{stderr}");
        assert!(stderr.contains(&format!("but Python {PY_VERSION} was not found: {PY_DLL} is not")), "{stderr}");
    }
}
