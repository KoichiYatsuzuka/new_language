//! 出来合いの exe の試験（full_compile_plan.md 4-1・4-2）: `.ar` から `--standalone` と同じ形のフォルダ（`modules/`）を作って
//! （`arrow::build_standalone_modules`・clang が要る）`arrow::bundle_folder` で 1 つの exe にまとめ、フォルダを消してから、別の作業
//! ディレクトリで exe だけを走らせる。`--standalone-exe`（`arrow::build_standalone_exe`）は `.ar` から exe を直接作る。全部のテストを
//! `arrow <テスト>.ar` と比べるのは `standalone_gate.ps1 -Goal 2`。

use std::path::{Path, PathBuf};
use std::process::Command;

const BASE: &str = env!("CARGO_BIN_EXE_arrow_standalone");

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

/// `--standalone-exe`（4-2）: 入口の `.ar` から、フォルダに exe 1 つだけを作る。ソースを消しても動き（空のパッケージ・入口より上の
/// モジュールを含む）、作り直すと置き換わる。`--standalone-exe` が作っていない exe は上書きしない。
#[test]
fn the_entry_becomes_one_exe() {
    let root = std::env::temp_dir().join(format!("ar_standalone_exe_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let files = [
        ("app/run.ar", "from ..lib.util import f\nimport empty\nprint(f(41))\nprint(args)\n"),
        ("lib/util.ar", "fn f(let x: int) -> int:\n    return x + 1\n"),
        ("taken/run.exe", "mine"),
    ];
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    std::fs::create_dir_all(root.join("app/empty")).unwrap();
    let (entry, out) = (root.join("app/run.ar"), root.join("out"));
    match arrow::build_standalone_exe(&entry, &out, Path::new(BASE)) {
        Err(e) if e.contains("clang not found") => {
            eprintln!("SKIPPED: clang is not available");
            let _ = std::fs::remove_dir_all(&root);
            return;
        }
        r => r.unwrap(),
    }
    // 作り直すと置き換わる（一時ファイルは残らない）
    arrow::build_standalone_exe(&entry, &out, Path::new(BASE)).unwrap();
    let names: Vec<_> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, ["run.exe"]);
    let e = arrow::build_standalone_exe(&entry, &root.join("taken"), Path::new(BASE)).unwrap_err();
    assert!(e.contains("was not made by `--standalone-exe`"), "{e}");
    assert_eq!(std::fs::read_to_string(root.join("taken/run.exe")).unwrap(), "mine");

    std::fs::remove_dir_all(root.join("app")).unwrap();
    std::fs::remove_dir_all(root.join("lib")).unwrap();
    let cwd = root.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    let r = run(&out.join("run.exe"), &["--x", "1"], &cwd);
    assert_eq!((r.code, r.stdout.as_str(), r.stderr.as_str()), (Some(0), "42\n{'x': '1'}\n", ""));
    let _ = std::fs::remove_dir_all(&root);
}

/// 機械語にならない関数・文（デバッガの文）があれば、ビルドがエラーになる: exe に VM は無い（6-5）。
#[test]
fn a_debugger_statement_is_a_build_error() {
    let root = std::env::temp_dir().join(format!("ar_standalone_dbg_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("run.ar"), "fn f(let x: int) -> int:\n    break_point\n    return x\nprint(f(1))\n").unwrap();
    let e = arrow::build_standalone_exe(&root.join("run.ar"), &root.join("out"), Path::new(BASE)).unwrap_err();
    assert!(e.contains("contains no interpreter") && e.contains("`f`: a debugger statement"), "{e}");
    assert!(!root.join("out/run.exe").exists());
    let _ = std::fs::remove_dir_all(&root);
}
