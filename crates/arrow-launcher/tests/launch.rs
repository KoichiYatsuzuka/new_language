//! 起動用 exe の試験（full_compile_plan.md 3-4）: `--standalone` と同じ形のフォルダ（起動用 exe・付属 DLL・`modules/`）を作り、
//! 別の作業ディレクトリから起動用 exe を走らせる。走らせるモジュールは `.ar` から作る（`arrow::build_standalone_modules`・clang が要る）。
//! 走る前に止まることを見るテストは、埋め込みのソースだけの `.arc`（version 0）で足りる。全部のテストを `arrow <テスト>.ar` と比べるのは
//! `standalone_gate.ps1`。

use std::ffi::{c_char, CStr};
use std::path::{Path, PathBuf};
use std::process::Command;

/// テストの exe の隣（`target/<profile>/deps`）にある付属 DLL（dev-dependency の `arrow-runtime` がビルドする）。
fn dll_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let deps = exe.parent().unwrap();
    [deps.join("arrow_runtime.dll"), deps.parent().unwrap().join("arrow_runtime.dll")]
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("arrow_runtime.dll is not next to {}", exe.display()))
}

/// 付属 DLL の版（`arrow_runtime_version`）。
fn dll_version() -> String {
    type Version = unsafe extern "C" fn() -> *const c_char;
    unsafe {
        let lib = libloading::Library::new(dll_path()).unwrap();
        let f = lib.get::<Version>(b"arrow_runtime_version\0").unwrap();
        let v = CStr::from_ptr(f()).to_str().unwrap().to_string();
        std::mem::forget(lib);
        v
    }
}

/// 埋め込みのソースだけの `.arc`（version 0: magic・版・名前・ソース）。
fn write_arc(path: &Path, module: &str, source: &str) {
    let mut b = b"TLC\0".to_vec();
    b.extend(0u32.to_le_bytes());
    for s in [module, source] {
        b.extend((s.len() as u32).to_le_bytes());
        b.extend(s.as_bytes());
    }
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b).unwrap();
}

const SUB_M: &str = "fn f(x: int) -> int:\n    if x < 0:\n        raise ValueError(\"negative\")\n    return x * 2\n";
const HELLO: &str = "import sub.m\nprint(args)\nprint(sub.m.f(21))\nif \"fail\" in args:\n    print(sub.m.f(-1))\n";

/// `root` の `modules/` を、同じソースから機械語つきで作り直す（ソースは残さない）。clang が無ければ偽。
fn compile_modules(root: &Path) -> bool {
    let source = root.join("source");
    std::fs::create_dir_all(source.join("sub")).unwrap();
    std::fs::write(source.join("hello.ar"), HELLO).unwrap();
    std::fs::write(source.join("sub/m.ar"), SUB_M).unwrap();
    std::fs::remove_dir_all(root.join("modules")).unwrap();
    match arrow::build_standalone_modules(&source.join("hello.ar"), root) {
        Err(e) if e.contains("clang not found") => return false,
        r => r.unwrap(),
    }
    std::fs::remove_dir_all(&source).unwrap();
    true
}

/// `<root>/hello.exe`・`arrow_runtime.dll`・`modules/`（入口 `app/hello.arc` と `app/sub/m.arc`・ソースだけ）を作り、作業ディレクトリ用の
/// 別のフォルダと返す。`runtime` は `standalone.json` に書く版。
fn folder(tag: &str, runtime: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("ar_launcher_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let modules = root.join("modules");
    write_arc(&modules.join("app/sub/m.arc"), "sub.m", SUB_M);
    write_arc(&modules.join("app/hello.arc"), "hello", HELLO);
    let manifest = serde_json::json!({ "entry": "app/hello.arc", "format": 3, "runtime": runtime });
    std::fs::write(modules.join("standalone.json"), manifest.to_string()).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_arrow_launcher"), root.join("hello.exe")).unwrap();
    std::fs::copy(dll_path(), root.join("arrow_runtime.dll")).unwrap();
    let cwd = root.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    (root, cwd)
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(root: &Path, args: &[&str], cwd: &Path) -> Ran {
    let out = Command::new(root.join("hello.exe")).args(args).current_dir(cwd).output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n");
    Ran { code: out.status.code(), stdout: text(&out.stdout), stderr: text(&out.stderr) }
}

/// 引数は書いた順に `args` に入り（`--<名前> [<値>]` でない引数は、走らせずにエラー）、終了コードは付属 DLL が返したもの
/// （正常 0・エラー 1）。エラーのファイル名は入口からの相対。
#[test]
fn runs_the_entry_of_its_folder() {
    let (root, cwd) = folder("ok", &dll_version());
    if !compile_modules(&root) {
        eprintln!("SKIPPED: clang is not available");
        let _ = std::fs::remove_dir_all(&root);
        return;
    }
    let r = run(&root, &["--b", "1", "--a"], &cwd);
    assert_eq!((r.code, r.stdout.as_str(), r.stderr.as_str()), (Some(0), "{'b': '1', 'a': 'true'}\n42\n", ""));
    let r = run(&root, &["--b", "1", "-x"], &cwd);
    assert_eq!((r.code, r.stdout.as_str()), (Some(1), ""), "{}", r.stderr);
    assert!(r.stderr.starts_with("Error: unknown argument '-x' (arguments for the program are written as --<name> [<value>])"), "{}", r.stderr);
    let r = run(&root, &["--fail"], &cwd);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert_eq!(r.stdout, "{'fail': 'true'}\n42\n");
    // ⚠ `<module>` の枠は `File ""` になる（モジュールの関数を最上位から呼んだとき・open_bugs.md #11）ので見ない
    let m = Path::new("sub").join("m.ar");
    for want in [format!("File \"{}\", line 3", m.display()), "ValueError: negative".to_string()] {
        assert!(r.stderr.contains(&want), "missing {want:?} in:\n{}", r.stderr);
    }
    assert!(!r.stderr.contains(&root.display().to_string()), "an absolute path in:\n{}", r.stderr);
    let _ = std::fs::remove_dir_all(&root);
}

/// 機械語の無いモジュールは、VM で走らせずにエラーで止まる（full_compile_plan.md 6-1）。写し（`program.image`）が無い・壊れているときも、
/// `.arc` のソースから走らせずに止まる（6-2）。
#[test]
fn refuses_modules_without_compiled_code() {
    let (root, cwd) = folder("source_only", &dll_version());
    let refused = |want: &str| {
        let r = run(&root, &[], &cwd);
        assert_eq!((r.code, r.stdout.as_str()), (Some(1), ""), "{}", r.stderr);
        assert!(r.stderr.contains(want), "missing {want:?} in:\n{}", r.stderr);
    };
    refused("program.image");
    if compile_modules(&root) {
        let modules = root.join("modules");
        write_arc(&modules.join("sub/m.arc"), "sub.m", SUB_M);
        refused("NativeLoadError: the module 'sub.m' has no compiled code");
        write_arc(&modules.join("hello.arc"), "hello", HELLO);
        refused("NativeLoadError: the entry of this program has no compiled code");
        let image = std::fs::read(modules.join("program.image")).unwrap();
        std::fs::write(modules.join("program.image"), &image[..image.len() / 2]).unwrap();
        refused("program.image");
    } else {
        eprintln!("SKIPPED: clang is not available");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// 付属 DLL の版が `standalone.json` の `runtime` と違えば走らせない。
#[test]
fn refuses_a_dll_of_another_version() {
    let (root, cwd) = folder("version", "0.0.0 layout 0 build 0000000000000000");
    let r = run(&root, &[], &cwd);
    assert_eq!((r.code, r.stdout.as_str()), (Some(1), ""));
    assert!(r.stderr.contains("but the program was built for '0.0.0 layout 0 build 0000000000000000'"), "{}", r.stderr);
    let _ = std::fs::remove_dir_all(&root);
}

/// 付属 DLL・`standalone.json` が無い、形の版が違うときはエラー（作業ディレクトリや PATH から探さない）。
#[test]
fn reports_a_broken_folder() {
    let (root, cwd) = folder("broken", &dll_version());
    // 作業ディレクトリに DLL を置いても使わない
    std::fs::rename(root.join("arrow_runtime.dll"), cwd.join("arrow_runtime.dll")).unwrap();
    let r = run(&root, &[], &cwd);
    assert!(
        r.code == Some(1) && r.stderr.contains("cannot load") && r.stderr.contains("arrow_runtime.dll"),
        "{}",
        r.stderr
    );
    std::fs::rename(cwd.join("arrow_runtime.dll"), root.join("arrow_runtime.dll")).unwrap();

    let manifest = root.join("modules/standalone.json");
    std::fs::write(&manifest, r#"{"entry": "app/hello.arc", "format": 1}"#).unwrap();
    let r = run(&root, &[], &cwd);
    assert!(r.code == Some(1) && r.stderr.contains("expected \"format\": 3"), "{}", r.stderr);

    std::fs::remove_file(&manifest).unwrap();
    let r = run(&root, &[], &cwd);
    assert!(
        r.code == Some(1) && r.stderr.contains("cannot read") && r.stderr.contains("standalone.json"),
        "{}",
        r.stderr
    );
    let _ = std::fs::remove_dir_all(&root);
}
