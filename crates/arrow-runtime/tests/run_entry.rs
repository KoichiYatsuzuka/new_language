//! 付属 DLL（`arrow_runtime.dll`）を、起動用 exe と同じく `LoadLibrary` で読んで入口の `.arc` を走らせる試験（full_compile_plan.md 3-3）。
//!
//! テストの exe（`harness = false`）が 2 役を持つ: 環境変数 `AR_RT_HOST_DLL` があれば DLL を読んで `arrow_run_entry` を呼ぶだけの
//! 起動用 exe として振る舞い、無ければ自分を子のプロセスとして走らせて結果を確かめる（DLL はプロセスで 1 回だけ呼べる）。
//! `.arc` は埋め込みのソースだけの形（version 0）で書く（機械語を作るには clang が要る。機械語の経路は `standalone_gate.ps1` が見る）。

use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};
use std::process::Command;

type Run = unsafe extern "C" fn(*const c_char, i32, *const *const c_char) -> i32;
type Version = unsafe extern "C" fn() -> *const c_char;

fn main() {
    if let Ok(dll) = std::env::var("AR_RT_HOST_DLL") {
        host(&dll);
    }
    let cases: [(&str, fn()); 4] = [
        ("runs_the_entry_with_user_args", runs_the_entry_with_user_args),
        ("file_names_are_relative_to_the_entry", file_names_are_relative_to_the_entry),
        ("rejects_an_entry_that_is_not_arc", rejects_an_entry_that_is_not_arc),
        ("reports_its_version", reports_its_version),
    ];
    for (name, case) in cases {
        case();
        println!("test {name} ... ok");
    }
    println!("test result: ok. {} passed", cases.len());
}

/// 起動用 exe の役: `AR_RT_HOST_VERSION` があれば版を出して終わり、無ければ引数の 1 つ目を入口、残りを利用者の引数として渡す。
fn host(dll: &str) -> ! {
    let args: Vec<String> = std::env::args().skip(1).collect();
    unsafe {
        let lib = libloading::Library::new(dll).unwrap_or_else(|e| panic!("cannot load {dll}: {e}"));
        if std::env::var_os("AR_RT_HOST_VERSION").is_some() {
            let version = lib.get::<Version>(b"arrow_runtime_version\0").unwrap();
            print!("{}", CStr::from_ptr(version()).to_str().unwrap());
            std::process::exit(0);
        }
        let run = lib.get::<Run>(b"arrow_run_entry\0").unwrap();
        let entry = CString::new(args[0].as_str()).unwrap();
        let user: Vec<CString> = args[1..].iter().map(|a| CString::new(a.as_str()).unwrap()).collect();
        let argv: Vec<*const c_char> = user.iter().map(|c| c.as_ptr()).collect();
        let code = run(entry.as_ptr(), argv.len() as i32, argv.as_ptr());
        std::process::exit(code);
    }
}

/// テストの exe の隣（`target/<profile>/deps`）か 1 つ上にある DLL。
fn dll_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let deps = exe.parent().unwrap();
    [deps.join("arrow_runtime.dll"), deps.parent().unwrap().join("arrow_runtime.dll")]
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| panic!("arrow_runtime.dll is not next to {}", exe.display()))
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

/// `app/main.arc`（入口）・`app/sub/m.arc`・`lib/util.arc`（入口より上）を作り、作業ディレクトリ用の別のフォルダと一緒に返す。
fn program(tag: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("ar_runtime_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    write_arc(&root.join("app/sub/m.arc"), "sub.m", "fn f() -> int:\n    return 20\n");
    write_arc(
        &root.join("lib/util.arc"),
        "__parent__.lib.util",
        "fn twice(x: int) -> int:\n    if x < 0:\n        raise ValueError(\"negative\")\n    return x * 2\n",
    );
    write_arc(
        &root.join("app/main.arc"),
        "main",
        "import sub.m\nfrom ..lib.util import twice\nprint(args)\nprint(twice(sub.m.f() + 1))\n\
         if \"fail\" in args:\n    print(twice(-1))\nprint(\"no newline\", end=\"\")\n",
    );
    let cwd = root.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    (root, cwd)
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(entry: &Path, args: &[&str], cwd: &Path) -> Ran {
    let out = Command::new(std::env::current_exe().unwrap())
        .arg(entry)
        .args(args)
        .current_dir(cwd)
        .env("AR_RT_HOST_DLL", dll_path())
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n");
    Ran { code: out.status.code(), stdout: text(&out.stdout), stderr: text(&out.stderr) }
}

/// 入口が import した 2 つのモジュールを読み、利用者の引数が書いた順に `args` に入り、改行で終わらない最後の出力も消えない。
fn runs_the_entry_with_user_args() {
    let (root, cwd) = program("args");
    let r = run(&root.join("app/main.arc"), &["--name", "x", "--alpha", "--b", "2"], &cwd);
    let want = "{'name': 'x', 'alpha': 'true', 'b': '2'}\n42\nno newline";
    assert_eq!((r.code, r.stdout.as_str(), r.stderr.as_str()), (Some(0), want, ""));
    let _ = std::fs::remove_dir_all(&root);
}

/// エラーに出すファイル名は入口のディレクトリからの相対（入口は名前だけ・入口より上は `..`）。作業ディレクトリは別のフォルダ。
fn file_names_are_relative_to_the_entry() {
    let (root, cwd) = program("names");
    let r = run(&root.join("app/main.arc"), &["--fail"], &cwd);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    let util = Path::new("..").join("lib").join("util.ar");
    for want in ["File \"main.ar\", line 6".to_string(), format!("File \"{}\", line 3", util.display())] {
        assert!(r.stderr.contains(&want), "missing {want:?} in:\n{}", r.stderr);
    }
    assert!(!r.stderr.contains(&root.display().to_string()), "an absolute path in:\n{}", r.stderr);
    let _ = std::fs::remove_dir_all(&root);
}

/// `.arc` でない入口はエラー（exit 1）。
fn rejects_an_entry_that_is_not_arc() {
    let (root, cwd) = program("not_arc");
    let source = root.join("app/plain.ar");
    std::fs::write(&source, "print(1)\n").unwrap();
    let r = run(&source, &[], &cwd);
    assert_eq!(r.code, Some(1));
    assert!(r.stderr.starts_with("Error: the entry must be a compiled module (.arc): "), "{}", r.stderr);
    assert_eq!(r.stdout, "");
    let _ = std::fs::remove_dir_all(&root);
}

/// 版は `<arrow の版> layout <レイアウトの版> build <ビルドの識別子（16 桁の 16 進）>`。
fn reports_its_version() {
    let out = Command::new(std::env::current_exe().unwrap())
        .env("AR_RT_HOST_DLL", dll_path())
        .env("AR_RT_HOST_VERSION", "1")
        .output()
        .unwrap();
    let v = String::from_utf8(out.stdout).unwrap();
    let parts: Vec<&str> = v.split(' ').collect();
    assert!(
        matches!(parts.as_slice(), [ver, "layout", n, "build", id]
            if ver.split('.').count() == 3 && n.parse::<u32>().is_ok() && id.len() == 16 && u64::from_str_radix(id, 16).is_ok()),
        "{v:?}"
    );
}
