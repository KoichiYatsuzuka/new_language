//! 1 つの exe のプログラムの試験（full_compile_plan.md 4-1・4-2・6-7）。
//!
//! - 出来合いの exe: `.ar` から `--standalone` と同じ形のフォルダ（`modules/`）を作って（`arrow::build_standalone_modules`・clang が要る）
//!   `arrow::bundle_folder` で 1 つの exe にまとめ、フォルダを消してから、別の作業ディレクトリで exe だけを走らせる。
//! - 静的ライブラリ: `--standalone-exe`（`arrow::build_standalone_exe`）が `.ar` から作る、機械語をリンクした exe を走らせる。
//!
//! 全部のテストを `arrow <テスト>.ar` と比べるのは `standalone_gate.ps1 -Goal 2`。

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

const BASE: &str = env!("CARGO_BIN_EXE_arrow_standalone");

/// 実行時の静的ライブラリ。`cargo test` はこれを作らない（テストがリンクする形の lib ではない）ので、ここで同じ設定で作る。
fn runtime_lib() -> PathBuf {
    static LIB: OnceLock<PathBuf> = OnceLock::new();
    LIB.get_or_init(|| {
        // テストの exe は `target/<profile>/deps` にある
        let exe = std::env::current_exe().unwrap();
        let profile_dir = exe.ancestors().nth(2).unwrap();
        let mut cargo = Command::new(env!("CARGO"));
        cargo.args(["build", "-p", "arrow-standalone", "--lib", "--target-dir"]).arg(profile_dir.parent().unwrap());
        if !cfg!(debug_assertions) {
            cargo.arg("--release");
        }
        let out = cargo.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        profile_dir.join("arrow_standalone_rt.lib")
    })
    .clone()
}

/// 束の付いていない exe が答える版。
fn base_version() -> String {
    let out = Command::new(BASE).arg("--arrow-runtime-version").output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().trim().to_string()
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

/// `<root>/folder/modules/`（入口 `hello.arc` と `sub/m.arc`）を作り、`<root>/out/hello.exe` にまとめ、`folder` とソースを消す。
/// 作業ディレクトリ用の別のフォルダと、exe のパスを返す。clang が無ければ `None`。
fn bundled(tag: &str) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let root = std::env::temp_dir().join(format!("ar_bundled_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (source, folder) = (root.join("source"), root.join("folder"));
    std::fs::create_dir_all(source.join("sub")).unwrap();
    std::fs::write(
        source.join("sub/m.ar"),
        "fn f(x: int) -> int:\n    if x < 0:\n        raise ValueError(\"negative\")\n    return x * 2\n",
    )
    .unwrap();
    std::fs::write(
        source.join("hello.ar"),
        "import sub.m\nimport empty\nprint(args)\nprint(sub.m.f(21))\nif \"fail\" in args:\n    print(sub.m.f(-1))\n",
    )
    .unwrap();
    // `__init__` の無い空のパッケージ（ファイルが無いので、束には `/` で終わる名前で入る）
    std::fs::create_dir_all(source.join("empty")).unwrap();
    match arrow::build_standalone_modules(&source.join("hello.ar"), &folder) {
        Err(e) if e.contains("clang not found") => {
            eprintln!("SKIPPED: clang is not available");
            let _ = std::fs::remove_dir_all(&root);
            return None;
        }
        r => r.unwrap(),
    }
    assert!(folder.join("modules/sub/m.arc").is_file());
    let exe = root.join("out").join("hello.exe");
    arrow::bundle_folder(&folder, Path::new(BASE), &exe).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::remove_dir_all(&source).unwrap();
    let cwd = root.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    Some((root, exe, cwd))
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn run(exe: &Path, args: &[&str], cwd: &Path) -> Ran {
    let out = Command::new(exe).args(args).current_dir(cwd).output().unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n");
    Ran { code: out.status.code(), stdout: text(&out.stdout), stderr: text(&out.stderr) }
}

/// exe 1 つだけで、入口とそれが import するモジュールが動く。引数は書いた順に `args` に入り、エラーのファイル名は入口からの相対
/// （目標 1 の起動用 exe と同じ）。exe の隣にディスクの `modules/` があっても読まない。
#[test]
fn runs_the_bundled_entry_alone() {
    let Some((root, exe, cwd)) = bundled("ok") else { return };
    assert_eq!(std::fs::read_dir(exe.parent().unwrap()).unwrap().count(), 1, "the output folder has only the exe");
    let r = run(&exe, &["--b", "1", "--a"], &cwd);
    assert_eq!((r.code, r.stdout.as_str(), r.stderr.as_str()), (Some(0), "{'b': '1', 'a': 'true'}\n42\n", ""));
    let r = run(&exe, &["--b", "1", "2"], &cwd);
    assert!(r.code == Some(1) && r.stdout.is_empty() && r.stderr.starts_with("Error: unknown argument '2' "), "{}", r.stderr);
    let r = run(&exe, &["--fail"], &cwd);
    assert_eq!(r.code, Some(1), "{}", r.stderr);
    assert_eq!(r.stdout, "{'fail': 'true'}\n42\n");
    let m = Path::new("sub").join("m.ar");
    for want in [format!("File \"{}\", line 3", m.display()), "ValueError: negative".to_string()] {
        assert!(r.stderr.contains(&want), "missing {want:?} in:\n{}", r.stderr);
    }
    assert!(!r.stderr.contains(&root.display().to_string()), "an absolute path in:\n{}", r.stderr);

    // 同じ場所のディスクのモジュールは見ない（束だけで答える）
    write_arc(&exe.parent().unwrap().join("modules/sub/m.arc"), "sub.m", "fn f(x: int) -> int:\n    return 0\n");
    let r = run(&exe, &[], &cwd);
    assert_eq!((r.code, r.stdout.as_str()), (Some(0), "{}\n42\n"), "{}", r.stderr);
    let _ = std::fs::remove_dir_all(&root);
}

/// 束の付いていない exe は版だけを答え、ほかはエラー。束の付いた exe は元の exe にできない。
#[test]
fn the_bare_exe_tells_its_version_only() {
    let cwd = std::env::temp_dir();
    let r = run(Path::new(BASE), &[], &cwd);
    assert!(r.code == Some(1) && r.stderr.contains("carries no program"), "{}", r.stderr);
    let Some((root, exe, _cwd)) = bundled("twice") else { return };
    let r = run(&exe, &["--arrow-runtime-version"], &cwd);
    assert_eq!((r.code, r.stdout.as_str()), (Some(0), "{'arrow-runtime-version': 'true'}\n42\n"), "{}", r.stderr);
    let folder = root.join("folder");
    write_arc(&folder.join("modules/app/hello.arc"), "hello", "print(1)\n");
    let manifest = serde_json::json!({ "entry": "app/hello.arc", "format": 3, "runtime": base_version() });
    std::fs::write(folder.join("modules/standalone.json"), manifest.to_string()).unwrap();
    let e = arrow::bundle_folder(&folder, &exe, &root.join("again.exe")).unwrap_err();
    assert!(e.contains("already carries a program"), "{e}");
    let _ = std::fs::remove_dir_all(&root);
}

/// 一時フォルダ `root` に `files`（パス・中身）を置く。
fn write_files(root: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
}

/// `--standalone-exe`（4-2・6-7）: 入口の `.ar` から、フォルダに exe 1 つだけを作る。ソースを消しても動き（空のパッケージ・文の無い
/// モジュール・入口より上のモジュールを含む）、作り直すと置き換わる。機械語は exe にリンクしてあり、後ろの束に `.arc` は無い。
/// `--standalone-exe` が作っていない exe は上書きしない。
#[test]
fn the_entry_becomes_one_exe() {
    let root = std::env::temp_dir().join(format!("ar_standalone_exe_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let run_ar = "\
from ..lib.util import f
import empty
import nothing
fn deep(n: int) -> int:
    if n == 0:
        return 0
    return deep(n - 1) + 1
print(f(41))
print(args)
if \"fail\" in args:
    f(-1)
if \"deep\" in args:
    print(deep(100000000))
";
    write_files(
        &root,
        &[
            ("app/run.ar", run_ar),
            ("app/nothing.ar", "# no statement\n"),
            ("lib/util.ar", "fn f(let x: int) -> int:\n    if x < 0:\n        raise ValueError(\"negative\")\n    return x + 1\n"),
            ("taken/run.exe", "mine"),
        ],
    );
    std::fs::create_dir_all(root.join("app/empty")).unwrap();
    let (entry, out, lib) = (root.join("app/run.ar"), root.join("out"), runtime_lib());
    match arrow::build_standalone_exe(&entry, &out, &lib) {
        Err(e) if e.contains("clang not found") => {
            eprintln!("SKIPPED: clang is not available");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        r => r.unwrap(),
    }
    // 作り直すと置き換わる（一時ファイルは残らない）
    arrow::build_standalone_exe(&entry, &out, &lib).unwrap();
    let names: Vec<_> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, ["run.exe"]);
    let e = arrow::build_standalone_exe(&entry, &root.join("taken"), &lib).unwrap_err();
    assert!(e.contains("was not made by `--standalone-exe`"), "{e}");
    assert_eq!(std::fs::read_to_string(root.join("taken/run.exe")).unwrap(), "mine");
    // 別のソースから作った静的ライブラリ（ここでは空の書庫）とはリンクしない
    std::fs::write(root.join("old.lib"), "!<arch>\n").unwrap();
    let e = arrow::build_standalone_exe(&entry, &root.join("old"), &root.join("old.lib")).unwrap_err();
    assert!(e.contains("was built from different sources or settings than this arrow"), "{e}");
    assert!(!root.join("old").exists());

    std::fs::remove_dir_all(root.join("app")).unwrap();
    std::fs::remove_dir_all(root.join("lib")).unwrap();
    let cwd = root.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let exe = out.join("run.exe");
    let r = run(&exe, &["--x", "1"], &cwd);
    assert_eq!((r.code, r.stdout.as_str(), r.stderr.as_str()), (Some(0), "42\n{'x': '1'}\n", ""));
    let r = run(&exe, &["-x"], &cwd);
    assert!(r.code == Some(1) && r.stdout.is_empty() && r.stderr.starts_with("Error: unknown argument '-x' "), "{}", r.stderr);
    // エラーのファイル名は、リンクしたモジュールのものも入口からの相対
    let r = run(&exe, &["--fail"], &cwd);
    let util = Path::new("..").join("lib").join("util.ar");
    for want in [format!("File \"{}\", line 3", util.display()), "File \"run.ar\", line 11".to_string(), "ValueError: negative".to_string()] {
        assert!(r.code == Some(1) && r.stderr.contains(&want), "missing {want:?} in:\n{}", r.stderr);
    }

    // 深すぎる再帰で落ちるときは、理由を出す（`main` が Rust のものでないので、標準ライブラリの表示が付かない）
    let r = run(&exe, &["--deep"], &cwd);
    assert!(r.code != Some(0) && r.stderr.contains("thread 'arrow-main' has overflowed its stack"), "{:?}\n{}", r.code, r.stderr);

    // exe の中の PE は exe 自身だけ（モジュールの DLL は無い）で、公開する記号も無い
    let bytes = std::fs::read(&exe).unwrap();
    let u32_at = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let is_pe = |at: usize| at + 0x40 < bytes.len() && bytes[at..].starts_with(b"MZ") && {
        let pe = at + u32_at(at + 0x3c);
        pe + 4 <= bytes.len() && bytes[pe..].starts_with(b"PE\0\0")
    };
    assert_eq!((0..bytes.len()).filter(|&at| is_pe(at)).collect::<Vec<_>>(), [0]);
    assert_eq!(u32_at(u32_at(0x3c) + 24 + 112), 0, "the exe has an export table");
    // 後ろの束が無くなった exe は、足りないことを言って止まる
    std::fs::write(&exe, &bytes[..bytes.len() - 1]).unwrap();
    let r = run(&exe, &[], &cwd);
    assert!(r.code == Some(1) && r.stderr.contains("it holds a part of the program"), "{}", r.stderr);
    let _ = std::fs::remove_dir_all(&root);
}

/// `import m` と `import[ar] m` の両方で読むファイルは 1 つのモジュール（open_bugs.md #157）: クラスは同じ型で、`static mut` は 1 つ、機械語も
/// 1 つ。以前は別々のモジュールで、機械語も 2 つ持った。
#[test]
fn a_file_read_through_two_tags_is_one_module() {
    let root = std::env::temp_dir().join(format!("ar_standalone_twice_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    write_files(
        &root,
        &[
            (
                "run.ar",
                "import m\nimport[ar] m as k\nimport other\nclass Own:\n    let n: int\n    fn __init__(mut self, n: int) -> None:\n        self.n = n\n\
                 let a = m.Tag(1)\nlet b = k.Tag(2)\nlet c = k.Tag(3)\n\
                 print(m.Tag.made, k.Tag.made, isinstance(a, m.Tag), isinstance(b, m.Tag), isinstance(b, k.Tag))\nprint(m.adder(1)(10), k.adder(2)(10))\n\
                 print(Own(5).n, other.made())\n",
            ),
            (
                "m.ar",
                "class Tag:\n    static mut made: int = 0\n    let n: int\n    fn __init__(mut self, n: int) -> None:\n        self.n = n\n        Tag.made += 1\n\
                 fn adder(a: int) -> function[let int]->int:\n    fn add(b: int) -> int:\n        return a + b\n    return add\n",
            ),
            ("other.ar", "import[ar] m\nfn made() -> int:\n    return m.Tag.made\n"),
        ],
    );
    let expected = "3 3 True True True\n11 12\n5 3\n";
    match arrow::build_standalone_exe(&root.join("run.ar"), &root.join("out"), &runtime_lib()) {
        Err(e) if e.contains("clang not found") => {
            eprintln!("SKIPPED: clang is not available");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        r => r.unwrap(),
    }
    let r = run(&root.join("out/run.exe"), &[], &root);
    assert_eq!((r.code, r.stdout.as_str(), r.stderr.as_str()), (Some(0), expected, ""));
    let _ = std::fs::remove_dir_all(&root);
}

/// 機械語にならない関数・文（デバッガの文）があれば、ビルドがエラーになる: exe に VM は無い（6-5）。
#[test]
fn a_debugger_statement_is_a_build_error() {
    let root = std::env::temp_dir().join(format!("ar_standalone_dbg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("run.ar"), "fn f(let x: int) -> int:\n    break_point\n    return x\nprint(f(1))\n").unwrap();
    let e = arrow::build_standalone_exe(&root.join("run.ar"), &root.join("out"), &runtime_lib()).unwrap_err();
    assert!(e.contains("contains no interpreter") && e.contains("`f`: a debugger statement"), "{e}");
    assert!(!root.join("out/run.exe").exists());
    let _ = std::fs::remove_dir_all(&root);
}
