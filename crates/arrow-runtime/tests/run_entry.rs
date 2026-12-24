//! 付属 DLL（`arrow_runtime.dll`）を、起動用 exe と同じく `LoadLibrary` で読んで入口の `.arc` を走らせる試験（full_compile_plan.md 3-3）。
//!
//! テストの exe（`harness = false`）が 2 役を持つ: 環境変数 `AR_RT_HOST_DLL` があれば DLL を読んで `arrow_run_entry` を呼ぶだけの
//! 起動用 exe として振る舞い、無ければ自分を子のプロセスとして走らせて結果を確かめる（DLL はプロセスで 1 回だけ呼べる）。
//! `.arc` は `.ar` から作る（`arrow::build_standalone_modules`・clang が要る）。DLL に VM は無い（6-5）ので、ソースだけの `.arc` は走らない。

use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};
use std::process::Command;

type Run = unsafe extern "C" fn(*const c_char, i32, *const *const c_char) -> i32;
type Version = unsafe extern "C" fn() -> *const c_char;

fn main() {
    if let Ok(dll) = std::env::var("AR_RT_HOST_DLL") {
        host(&dll);
    }
    let cases: [(&str, fn()); 5] = [
        ("runs_the_entry_with_user_args", runs_the_entry_with_user_args),
        ("file_names_are_relative_to_the_entry", file_names_are_relative_to_the_entry),
        ("rejects_an_entry_that_is_not_arc", rejects_an_entry_that_is_not_arc),
        ("reports_its_version", reports_its_version),
        ("exports_only_its_two_functions", exports_only_its_two_functions),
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

/// `modules/app/main.arc`（入口）・`modules/app/sub/m.arc`・`modules/lib/util.arc`（入口より上）を作り、作業ディレクトリ用の別のフォルダと
/// 一緒に返す（ソースは残さない）。clang が無ければ `None`。
fn program(tag: &str) -> Option<(PathBuf, PathBuf)> {
    let root = std::env::temp_dir().join(format!("ar_runtime_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let source = root.join("source");
    let files = [
        ("app/sub/m.ar", "fn f() -> int:\n    return 20\n"),
        ("lib/util.ar", "fn twice(x: int) -> int:\n    if x < 0:\n        raise ValueError(\"negative\")\n    return x * 2\n"),
        (
            "app/main.ar",
            "import sub.m\nfrom ..lib.util import twice\nprint(args)\nprint(twice(sub.m.f() + 1))\n\
             if \"fail\" in args:\n    print(twice(-1))\nprint(\"no newline\", end=\"\")\n",
        ),
    ];
    for (path, text) in files {
        let p = source.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    match arrow::build_standalone_modules(&source.join("app/main.ar"), &root) {
        Err(e) if e.contains("clang not found") => {
            eprintln!("SKIPPED: clang is not available");
            let _ = std::fs::remove_dir_all(&root);
            return None;
        }
        r => r.unwrap(),
    }
    std::fs::remove_dir_all(&source).unwrap();
    let cwd = root.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    Some((root, cwd))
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
    let Some((root, cwd)) = program("args") else { return };
    let r = run(&root.join("modules/app/main.arc"), &["--name", "x", "--alpha", "--b", "2"], &cwd);
    let want = "{'name': 'x', 'alpha': 'true', 'b': '2'}\n42\nno newline";
    assert_eq!((r.code, r.stdout.as_str(), r.stderr.as_str()), (Some(0), want, ""));
    let _ = std::fs::remove_dir_all(&root);
}

/// エラーに出すファイル名は入口のディレクトリからの相対（入口は名前だけ・入口より上は `..`）。作業ディレクトリは別のフォルダ。元のソースは
/// 配らないので、ソースの行は出ない（full_compile_plan.md D-22）。
fn file_names_are_relative_to_the_entry() {
    let Some((root, cwd)) = program("names") else { return };
    let r = run(&root.join("modules/app/main.arc"), &["--fail"], &cwd);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    let util = Path::new("..").join("lib").join("util.ar");
    let want = format!(
        "Traceback (most recent call last):\n  File \"main.ar\", line 6, col 16, in <module>\n  File \"{}\", line 3, col 9, in twice\nValueError: negative\n",
        util.display()
    );
    assert_eq!(r.stderr, want);
    let _ = std::fs::remove_dir_all(&root);
}

/// `.arc` でない入口はエラー（exit 1）。
fn rejects_an_entry_that_is_not_arc() {
    let root = std::env::temp_dir().join(format!("ar_runtime_not_arc_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let source = root.join("plain.ar");
    std::fs::write(&source, "print(1)\n").unwrap();
    let r = run(&source, &[], &root);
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

/// 公開するのは 2 つの関数だけ。cdylib は、リンクした lib の `#[no_mangle]` / `#[export_name]` の関数も公開してしまうので、`arrow-core` に
/// 付けるとここで落ちる。
fn exports_only_its_two_functions() {
    let dll = std::fs::read(dll_path()).unwrap();
    let u16_at = |at: usize| u16::from_le_bytes(dll[at..at + 2].try_into().unwrap()) as usize;
    let u32_at = |at: usize| u32::from_le_bytes(dll[at..at + 4].try_into().unwrap()) as usize;
    // PE の見出し（PE32+）: 公開の表の番地はデータの表の先頭、節の表はその後ろ
    let pe = u32_at(0x3c);
    let sections = pe + 24 + u16_at(pe + 20);
    let offset = |rva: usize| {
        (0..u16_at(pe + 6))
            .map(|i| sections + 40 * i)
            .find(|&s| (u32_at(s + 12)..u32_at(s + 12) + u32_at(s + 8)).contains(&rva))
            .map(|s| rva - u32_at(s + 12) + u32_at(s + 20))
            .unwrap_or_else(|| panic!("no section holds {rva:#x}"))
    };
    let exports = offset(u32_at(pe + 24 + 112));
    let names = offset(u32_at(exports + 32));
    let name = |i: usize| CStr::from_bytes_until_nul(&dll[offset(u32_at(names + 4 * i))..]).unwrap().to_str().unwrap();
    let got: Vec<&str> = (0..u32_at(exports + 24)).map(name).collect();
    assert_eq!(got, ["arrow_run_entry", "arrow_runtime_version"]);
}
