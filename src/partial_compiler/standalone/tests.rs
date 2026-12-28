use super::*;

/// `files`（パス・中身）を置いた新しい一時フォルダ。
fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let d = std::env::temp_dir().join(format!("ar_standalone_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    for (path, text) in files {
        let p = d.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    d
}

/// [`build`]。clang が無い環境では `None`（機械語を作れないモジュールはエラーになる）。
fn build_or_skip(entry: &Path, out: &Path) -> Option<Result<(), String>> {
    build_with(entry, out, None)
}

/// [`build_or_skip`] に、写す起動用 exe と付属 DLL を渡す形。
fn build_with(entry: &Path, out: &Path, runtime: Option<RuntimeFiles>) -> Option<Result<(), String>> {
    // debug ビルドの構文解析・検査は深いので、本番と同じ大きさのスタックで走らせる
    let (entry, out) = (entry.to_path_buf(), out.to_path_buf());
    let r = std::thread::Builder::new()
        .stack_size(crate::INTERP_STACK_SIZE)
        .spawn(move || build(&entry, &out, runtime.as_ref(), Target::HOST))
        .unwrap()
        .join()
        .unwrap();
    if r.as_ref().is_err_and(|e| e.contains("clang not found")) {
        eprintln!("SKIPPED: clang is not available");
        return None;
    }
    Some(r)
}

/// 出来たフォルダの入口が、ソースなしで走る: 入口より上のモジュール・`__init__` のあるパッケージ・`__init__` の無い空のパッケージ・
/// `import[ar]`・モジュールから入口のフォルダのモジュールを読む書き方。エラーに出すファイル名は `.ar` の名前。出来たファイルには元のソースが
/// 無く（コメントも残らない・6-6）、エラーのソースの行は空になる（D-22）。
#[test]
fn the_folder_runs_without_the_sources() {
    let run = "\
from ..lib.util import f, fail
import pkg.inner
import[ar] pkg as p
import empty
import nothing
let n = f(1) + pkg.inner.g() + p.base
if n != 112:
    raise ValueError(f\"wrong modules: {n}\")
try:
    fail()
except ValueError as e:
    if not e.file.endswith(\"util.ar\") or e.line != 5 or e.code_context != \"\":
        raise ValueError(f\"wrong place: {e.file} {e.line} {e.code_context}\")
# secret in the entry
";
    let d = project(
        "run",
        &[
            ("app/run.ar", run),
            ("lib/util.ar", "fn f(let x: int) -> int:\n    return x + 1\n\nfn fail() -> None:\n    raise ValueError(\"x\")  # secret\n"),
            ("app/pkg/__init__.ar", "let base = 10\n"),
            ("app/pkg/inner.ar", "import top\nfn g() -> int:\n    return top.t()\n"),
            ("app/top.ar", "fn t() -> int:\n    return 100\n"),
            ("app/nothing.ar", "# secret in a module without statements\n"),
        ],
    );
    std::fs::create_dir_all(d.join("app/empty")).unwrap();
    let out = d.join("out");
    let Some(r) = build_or_skip(&d.join("app/run.ar"), &out) else { return };
    r.unwrap();
    let modules = ["app/run.arc", "app/top.arc", "app/nothing.arc", "app/pkg/__init__.arc", "app/pkg/inner.arc", "lib/util.arc"];
    for f in modules.into_iter().chain([IMAGE]) {
        let bytes = std::fs::read(out.join(MODULES_DIR).join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
        for text in ["secret", "return x + 1", "raise ValueError"] {
            assert!(!bytes.windows(text.len()).any(|w| w == text.as_bytes()), "{f} holds {text:?}");
        }
    }
    assert_eq!(
        std::fs::read_to_string(out.join(MODULES_DIR).join(MANIFEST)).unwrap(),
        format!("{{\"entry\":\"app/run.arc\",\"format\":3,\"runtime\":\"{}\"}}\n", crate::runtime_version().to_string_lossy())
    );
    // もう一度作ると置き換わる
    build_or_skip(&d.join("app/run.ar"), &out).unwrap().unwrap();
    std::fs::remove_dir_all(d.join("app")).unwrap();
    std::fs::remove_dir_all(d.join("lib")).unwrap();

    // 付属 DLL と同じく、写しから走らせる
    let entry = crate::load_entry(out.join("modules/app/run.arc").to_str().unwrap(), true).unwrap();
    assert!(entry.standalone && entry.image_in.is_some() && entry.source.is_none());
    // 入口でないモジュールと、`arrow.exe` に渡したものは、ソースが要るのでエラー
    for (f, relative_names) in [("modules/lib/util.arc", true), ("modules/app/run.arc", false)] {
        let e = crate::load_entry(out.join(f).to_str().unwrap(), relative_names).err().unwrap();
        assert!(e.starts_with("Error loading ") && e.contains("holds no source"), "{e}");
    }
    let ran = std::thread::Builder::new()
        .stack_size(crate::INTERP_STACK_SIZE)
        .spawn(move || crate::run_program(entry, Default::default()))
        .unwrap()
        .join()
        .unwrap();
    assert_eq!(ran, Ok(()));
    let _ = std::fs::remove_dir_all(&d);
}

/// プログラムの Python のモジュールを写す（3-5）: 型を読んだもの（`.py` と隣の `.pyi`）・それが import するもの（関数の中の import も）・
/// `python.search_paths` から見つけたもの。使わない `.py` は写さない。設定は、写した探索先だけを `python` に書いて元と同じ位置に作る。
#[test]
fn the_programs_python_modules_are_copied() {
    if crate::import_fs::python_command().is_none() {
        println!("SKIPPED: no Python");
        return;
    }
    let d = project(
        "python",
        &[
            ("app/run.ar", "import[py] helper\nimport[py] shared\nprint(helper.f() + shared.g())\n"),
            ("app/ar_config.json", "{\"python\": {\"search_paths\": [\"../pylib\", \"../nowhere\"]}, \"rust\": {\"crates_path\": \"x\"}}\n"),
            ("app/helper.py", "import side\n\ndef f():\n    import lazy_side\n    return side.K + lazy_side.K\n"),
            ("app/helper.pyi", "def f() -> int: ...\n"),
            ("app/side.py", "K = 1\n"),
            ("app/lazy_side.py", "K = 2\n"),
            ("app/unused.py", "K = 3\n"),
            ("pylib/shared.py", "def g() -> int:\n    return 4\n"),
        ],
    );
    let out = d.join("out");
    let Some(r) = build_or_skip(&d.join("app/run.ar"), &out) else { return };
    r.unwrap();
    let m = out.join(MODULES_DIR);
    for f in ["app/run.arc", "app/helper.py", "app/helper.pyi", "app/side.py", "app/lazy_side.py", "pylib/shared.py"] {
        assert!(m.join(f).is_file(), "{f}");
    }
    assert!(!m.join("app/unused.py").exists());
    let cfg: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(m.join("app/ar_config.json")).unwrap()).unwrap();
    assert_eq!(cfg, serde_json::json!({ "python": { "search_paths": ["../pylib"] } }));
    let _ = std::fs::remove_dir_all(&d);
}

/// 入口かどうかは、いちばん近い `standalone.json` が決める。読めない・形の違う `standalone.json` はエラー（full_compile_plan.md 2-4）。
#[test]
fn the_nearest_manifest_names_the_entry() {
    let d = project(
        "manifest",
        &[
            ("ok/modules/standalone.json", "{\"entry\":\"app/run.arc\",\"format\":3,\"runtime\":\"x\"}\n"),
            ("ok/modules/app/run.arc", ""),
            ("ok/modules/app/other.arc", ""),
            ("old/modules/standalone.json", "{\"entry\":\"run.arc\",\"format\":1}\n"),
            ("old/modules/run.arc", ""),
            ("bad/modules/standalone.json", "{\"entry\":"),
            ("bad/modules/run.arc", ""),
            ("none/run.arc", ""),
        ],
    );
    assert_eq!(build_entry_modules(&d.join("ok/modules/app/run.arc")), Ok(Some(d.join("ok/modules"))));
    assert_eq!(build_entry_modules(&d.join("ok/modules/app/other.arc")), Ok(None));
    assert!(build_entry_modules(&d.join("old/modules/run.arc")).is_err_and(|e| e.contains("\"format\": 3")));
    assert!(build_entry_modules(&d.join("bad/modules/run.arc")).is_err());
    assert_eq!(build_entry_modules(&d.join("none/run.arc")), Ok(None));
    let _ = std::fs::remove_dir_all(&d);
}

/// 起動用 exe を入口の名前で、付属 DLL をそのままの名前で写す。作り直すと置き換わり、ほかの人のフォルダのファイルは上書きしない（3-4）。
/// 写すファイルの中身は見ない（版を照らすのは `TargetParts::runtime_files`）ので、ここでは文字列のファイルで代える。
#[test]
fn the_launcher_and_the_dll_are_copied_into_the_folder() {
    let program = format!("hello{}", std::env::consts::EXE_SUFFIX);
    let taken = format!("taken/{program}");
    let d = project("runtime", &[("app/hello.ar", "print(1)\n"), (&taken, "mine"), ("bin/launcher", "L1"), ("bin/dll", "D1")]);
    let runtime = RuntimeFiles { launcher: d.join("bin/launcher"), dll: d.join("bin/dll") };
    let out = d.join("out");
    let Some(r) = build_with(&d.join("app/hello.ar"), &out, Some(runtime.clone())) else { return };
    r.unwrap();
    let exe = out.join(&program);
    let dll = out.join(Target::HOST.lib_file(RUNTIME_DLL));
    assert_eq!((std::fs::read_to_string(&exe).unwrap(), std::fs::read_to_string(&dll).unwrap()), ("L1".into(), "D1".into()));
    assert!(out.join(MODULES_DIR).join("hello.arc").is_file());
    // 写す元（ここでは文字列のファイル）に実行の許可が無くても、プログラムには付く
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&exe).unwrap().permissions()) & 0o111, 0o111);
    // 作り直すと置き換わる（一時ファイルは残らない）
    std::fs::write(d.join("bin/launcher"), "L2").unwrap();
    build_with(&d.join("app/hello.ar"), &out, Some(runtime.clone())).unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "L2");
    let mut names: Vec<String> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    let mut expected = [Target::HOST.lib_file(RUNTIME_DLL), program, MODULES_DIR.to_string()];
    expected.sort();
    assert_eq!(names, expected);
    // `--standalone` が作っていないフォルダの exe は上書きしない
    let e = build_with(&d.join("app/hello.ar"), &d.join("taken"), Some(runtime)).unwrap().unwrap_err();
    assert!(e.contains("was not made by `--standalone`") && e.contains("hello"), "{e}");
    assert_eq!(std::fs::read_to_string(d.join(&taken)).unwrap(), "mine");
    assert!(!d.join("taken").join(MODULES_DIR).exists());
    let _ = std::fs::remove_dir_all(&d);
}

/// `--bundle` は、フォルダを作った相手を `standalone.json` から知る。`--target` が違う・別の arrow が作ったフォルダはエラー（8-5）。
#[test]
fn a_folder_knows_its_target() {
    let other = Target::parse(if Target::HOST.name() == "linux-riscv64" { "linux-aarch64" } else { "linux-riscv64" }).unwrap();
    let theirs = manifest_text(Path::new("run.arc"), other);
    let old = "{\"entry\":\"run.arc\",\"format\":3,\"runtime\":\"0.1.0 layout 1 build 0123456789abcdef\"}";
    let d = project("folder_target", &[("a/modules/standalone.json", &theirs), ("old/modules/standalone.json", old)]);
    assert_eq!(folder_target(&d.join("a"), None), Ok(other));
    assert_eq!(folder_target(&d.join("a"), Some(other)), Ok(other));
    let e = folder_target(&d.join("a"), Some(Target::HOST)).unwrap_err();
    assert!(e.contains(&format!("was made for {}, not for {}", other.name(), Target::HOST.name())), "{e}");
    assert!(folder_target(&d.join("old"), None).unwrap_err().contains("was made by another build of arrow"));
    let _ = std::fs::remove_dir_all(&d);
}

/// 作れないプログラムは位置つきのエラーにし、フォルダを残さない。
#[test]
fn a_program_that_cannot_be_compiled_leaves_nothing() {
    let d = project(
        "bad",
        &[
            ("run.ar", "import util\n"),
            ("util.ar", "let a = 1\nimport[rs] libm\n"),
            ("typed.ar", "import wrong\n"),
            ("wrong.ar", "let n: int = \"s\"\n"),
            ("taken/modules/mine.txt", "x"),
            ("ok.ar", "let a = 1\n"),
        ],
    );
    let out = d.join("out");
    let e = build_or_skip(&d.join("run.ar"), &out).unwrap().unwrap_err();
    assert!(e.contains("`import[rs]` cannot be used in a standalone program") && e.contains("util.ar:2:"), "{e}");
    let e = build_or_skip(&d.join("typed.ar"), &out).unwrap().unwrap_err();
    assert!(e.contains("StaticTypeError") && e.contains("wrong.ar:1:"), "{e}");
    assert!(!out.exists());
    // ほかの人のフォルダは上書きしない
    let e = build_or_skip(&d.join("ok.ar"), &d.join("taken")).unwrap().unwrap_err();
    assert!(e.contains("was not made by `--standalone`"), "{e}");
    assert!(d.join("taken/modules/mine.txt").is_file());
    let _ = std::fs::remove_dir_all(&d);
}

/// リンクするモジュールの名前は、同じモジュールを 2 度読めば同じで、記号に書くと同じになるファイルがあっても、1 つずつ違う。`.arc` の名前はファイルごと。
#[test]
fn linked_modules_have_distinct_names() {
    let base = module_path::absolute(Path::new("app"));
    let module = |(path, name): (&str, &str)| ScannedModule {
        path: base.join(path),
        place: base.join(path),
        source: String::new(),
        filename: path.to_string(),
        name: name.to_string(),
        lang: "ar",
    };
    // `lib/m` は `.ar` と `.arc` の両方で読む 1 つのモジュール。`a b` は記号に `a.20b` と書くので、フォルダ `a` の `20b` と同じになる
    let modules = [("run.ar", ""), ("lib/m.ar", "lib.m"), ("lib/m.arc", "lib.m"), ("a b.ar", "a b"), ("a/20b.ar", "a.20b")].map(module);
    let linked = module_labels(&modules, &base, Form::Linked);
    assert_eq!(linked, ["run", "lib.m", "lib.m", "a b", "a.20b:2"]);
    let arcs = module_labels(&modules, &base, Form::Folder);
    assert_eq!(arcs, ["run", "lib.m", "lib.m", "a b", "a.20b"]);
}

/// 1 つのテンプレートを、テンプレートのモジュールが自分の `Dog` で、入口が入口の `Dog` で使う（同じ名前の違うクラス）。モジュールだけを
/// 検査するときも、2 つの具体化を取り違えない。
#[test]
fn a_module_and_the_entry_use_one_template_with_their_own_class() {
    let d = project(
        "own_dog",
        &[
            (
                "l.ar",
                "class Dog:\n    let n: int\nclass Row[T]:\n    let xs: list[T]\n    fn at(let self, let i: int) -> T:\n        return self.xs[i]\n\
                 fn own() -> int:\n    let r: Row[Dog] = Row[Dog]([Dog(1), Dog(2)])\n    return r.at(0).n + r.xs[1].n\n",
            ),
            (
                "main.ar",
                "import l\nclass Dog:\n    let name: str\nlet r = l.Row[Dog]([Dog(\"p\")])\nprint(l.own(), r.at(0).name, r.xs[0].name)\n",
            ),
        ],
    );
    if let Some(built) = build_or_skip(&d.join("main.ar"), &d.join("out")) {
        built.unwrap();
    }
    let _ = std::fs::remove_dir_all(&d);
}
