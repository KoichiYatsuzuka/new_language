//! 出来合いの exe の試験（full_compile_plan.md 4-1）: `--standalone` と同じ形のフォルダ（`modules/`）を作って `arrow::bundle_folder` で
//! 1 つの exe にまとめ、フォルダを消してから、別の作業ディレクトリで exe だけを走らせる。`.arc` は埋め込みのソースだけの形（version 0）で
//! 書く（機械語を含む本物は `standalone_gate.ps1 -Goal 2 -ViaBundle` が `arrow <テスト>.ar` と比べる）。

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

/// `<root>/folder/modules/`（入口 `app/hello.arc` と `app/sub/m.arc`）を作り、`<root>/out/hello.exe` にまとめ、`folder` を消す。
/// 作業ディレクトリ用の別のフォルダと、exe のパスを返す。
fn bundled(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("ar_bundled_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let folder = root.join("folder");
    let modules = folder.join("modules");
    write_arc(
        &modules.join("app/sub/m.arc"),
        "sub.m",
        "fn f(x: int) -> int:\n    if x < 0:\n        raise ValueError(\"negative\")\n    return x * 2\n",
    );
    write_arc(
        &modules.join("app/hello.arc"),
        "hello",
        "import sub.m\nprint(args)\nprint(sub.m.f(21))\nif \"fail\" in args:\n    print(sub.m.f(-1))\n",
    );
    let manifest = serde_json::json!({ "entry": "app/hello.arc", "format": 2, "runtime": base_version() });
    std::fs::write(modules.join("standalone.json"), manifest.to_string()).unwrap();
    let exe = root.join("out").join("hello.exe");
    arrow::bundle_folder(&folder, Path::new(BASE), &exe).unwrap();
    std::fs::remove_dir_all(&folder).unwrap();
    let cwd = root.join("cwd");
    std::fs::create_dir_all(&cwd).unwrap();
    (root, exe, cwd)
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
    let (root, exe, cwd) = bundled("ok");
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
    write_arc(&exe.parent().unwrap().join("modules/app/sub/m.arc"), "sub.m", "fn f(x: int) -> int:\n    return 0\n");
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
    let (root, exe, _cwd) = bundled("twice");
    let r = run(&exe, &["--arrow-runtime-version"], &cwd);
    assert_eq!((r.code, r.stdout.as_str()), (Some(0), "{'arrow-runtime-version': 'true'}\n42\n"), "{}", r.stderr);
    let folder = root.join("folder");
    write_arc(&folder.join("modules/app/hello.arc"), "hello", "print(1)\n");
    let manifest = serde_json::json!({ "entry": "app/hello.arc", "format": 2, "runtime": base_version() });
    std::fs::write(folder.join("modules/standalone.json"), manifest.to_string()).unwrap();
    let e = arrow::bundle_folder(&folder, &exe, &root.join("again.exe")).unwrap_err();
    assert!(e.contains("already carries a program"), "{e}");
    let _ = std::fs::remove_dir_all(&root);
}
