// partial_compiler/linker.rs — モジュールのオブジェクトと実行時の静的ライブラリを、1 つの exe にリンクする（full_compile_plan.md 6-7・D-23）。
//
// リンクするもの:
//
//   モジュールごとのオブジェクト（`module_compiler::compile_to_object`）
//   main.ll                       記号の表（名前の順）と `main`（ここで作る・読む側は `crate::linked`）
//   arrow_standalone_rt.lib       実行時の静的ライブラリ（`crates/arrow-standalone`・VM は無い。Windows 以外は `libarrow_standalone_rt.a`）
//
// リンカーは clang が呼ぶ（`.arc` の DLL を作るときと同じもの）。部品の `lib/`（名前だけのライブラリとプログラムの始まり・8-3・8-6）があればそれと
// リンクし、作る機械のものは使わない（`TargetParts::program_link_args`）。無ければ（この機械向けだけ）、Windows は Windows SDK と VC++ のもの、Linux は
// glibc と `libgcc_s`、macOS は OS のライブラリとリンクする。どの形でも、OS のものを静的には入れない（7-5・U-13）。

use super::module_compiler::{private_temp_dir, run_clang, ModuleObject};
use crate::build_target::Target;
use crate::cpp_header::TargetOs;
use crate::linked::main_symbol;
use crate::target_parts::{weak_library, TargetParts};
use std::path::Path;

/// 静的ライブラリが使う OS のライブラリ（Windows は import ライブラリ）。依存を足してリンクが `undefined symbol` で落ちるようになったら、ここに足す。一覧は
/// `cargo rustc --release -p arrow-standalone --lib -- --print native-static-libs` が出す（`python312.lib` / `-lpython3.12` は要らない・`build.rs`）。
const SYSTEM_LIBS_WINDOWS: &[&str] = &[
    "advapi32",
    "bcrypt",
    "dbghelp",
    "kernel32",
    "legacy_stdio_definitions",
    "ntdll",
    "psapi",
    "shell32",
    // Rust 1.100 からの標準ライブラリ（`WaitOnAddress`。前の版は自分で import を持つ）
    "synchronization",
    "user32",
    "userenv",
    "ws2_32",
];
// 2.34 より前の glibc は `dlopen`・スレッドなどを別のライブラリに分けている（後の版では中身が空）
const SYSTEM_LIBS_LINUX: &[&str] = &["gcc_s", "util", "rt", "pthread", "m", "dl", "c"];
const SYSTEM_LIBS_MACOS: &[&str] = &["iconv", "System", "c", "m"];

/// VC++ のライブラリとリンクするときの、C ランタイムの指定。`arrow.exe` と同じ組み合わせにする（`.cargo/config_template.toml`・D-2）: UCRT は OS のもの、
/// VCRUNTIME は静的。
const C_RUNTIME_WINDOWS: [&str; 2] = ["-Wl,/NODEFAULTLIB:libucrt.lib", "-Wl,/DEFAULTLIB:ucrt.lib"];

/// リンカーへの指定。
/// ⚠ `/OPT:ICF`（中身の同じ関数を 1 つにまとめる）は静的ライブラリの Rust の関数だけに効く。モジュールの関数は関数ごとの節に分けていないので、
///   まとめられず、番地で見分けられる（`ar_closures` の表などが番地を鍵にする）。clang に `-ffunction-sections` を足さないこと。
const LINK_OPTIONS_WINDOWS: &[&str] = &["-Wl,/OPT:REF", "-Wl,/OPT:ICF"];
// 使わない関数と、使わないライブラリへの依存を捨て、記号の名前を消す（元の名前を残さない・6-6）。`--no-relax` は `build.rs` の
// `keep_python_slots` と同じ理由
const LINK_OPTIONS_LINUX: &[&str] = &["-fPIE", "-pie", "-Wl,--gc-sections", "-Wl,--as-needed", "-Wl,-s", "-Wl,--no-relax"];
const LINK_OPTIONS_MACOS: &[&str] = &["-Wl,-dead_strip", "-Wl,-x"];

/// 相手の OS のライブラリと、リンカーへの指定。
fn options(os: TargetOs) -> (&'static [&'static str], &'static [&'static str]) {
    match os {
        TargetOs::Windows => (SYSTEM_LIBS_WINDOWS, LINK_OPTIONS_WINDOWS),
        TargetOs::Linux => (SYSTEM_LIBS_LINUX, LINK_OPTIONS_LINUX),
        TargetOs::MacOs => (SYSTEM_LIBS_MACOS, LINK_OPTIONS_MACOS),
    }
}

/// Python を起動するときに読む OS（`build.rs` の `python_link_flags`）だけの、`libpython` のリンクの指定。
/// ⚠ これと下の `PYTHON_DATA` は、この機械の静的ライブラリのもの。名前で指定できる相手（`Target::parse`）は全部、Python を初めて使うときに読む。
const PYTHON: Option<&str> = option_env!("ARROW_PY_LINK");

/// macOS: CPython のデータの名前を書いた空のライブラリの記述（`build.rs` の `macos_python`・7-10）。弱くリンクする。
#[cfg(all(target_os = "macos", ar_lazy_python))]
const PYTHON_DATA: Option<&str> = Some(include_str!(concat!(env!("OUT_DIR"), "/python_data.tbd")));
#[cfg(not(all(target_os = "macos", ar_lazy_python)))]
const PYTHON_DATA: Option<&str> = None;

/// 一時フォルダの中の、できた exe の名前。
const PROGRAM: &str = "program.exe";

/// `objects` を静的ライブラリ `lib` とリンクした、`target` 向けの exe の中身を返す（どちらも `target` 向けのもの）。
pub fn link(objects: &[&ModuleObject], lib: &Path, target: Target) -> Result<Vec<u8>, String> {
    let lib = crate::module_path::absolute(lib);
    let dir = private_temp_dir("ar_link").map_err(|e| format!("Error: cannot create a temp dir: {e}"))?;
    let result = link_in(&dir, objects, &lib, target);
    // ⚠ 片付けの失敗は無視してよい（古いものは次の `private_temp_dir` が消す）
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn link_in(dir: &Path, objects: &[&ModuleObject], lib: &Path, target: Target) -> Result<Vec<u8>, String> {
    let python = PYTHON.filter(|_| target == Target::HOST).unwrap_or_default();
    let (system_libs, link_options) = options(target.os);
    let own_libs = TargetParts::find(target)?.program_link_args();
    // 部品の `lib/` には、CPython のデータの名前の表もある（8-7）
    let python_data = PYTHON_DATA.filter(|_| own_libs.is_none());
    let c_libs = own_libs.unwrap_or_else(|| {
        let runtime = C_RUNTIME_WINDOWS.iter().filter(|_| target.os.is_windows()).map(|o| (*o).into());
        system_libs.iter().map(|l| format!("-l{l}").into()).chain(runtime).collect()
    });
    let write = |name: &str, bytes: &[u8]| {
        std::fs::write(dir.join(name), bytes).map_err(|e| format!("Error: cannot write '{}': {e}", dir.join(name).display()))
    };
    // ⚠ 作業ディレクトリを `dir` にして、短い相対の名前で渡す（モジュールが多くてもコマンドの長さの上限に届かないように）
    let mut inputs = vec!["main.ll".to_string()];
    for (i, o) in objects.iter().enumerate() {
        let name = format!("m{i}.o");
        write(&name, &o.bytes)?;
        inputs.push(name);
    }
    write("main.ll", main_ir(objects.iter().flat_map(|o| o.symbols.iter().map(String::as_str)), &main_symbol(target)).as_bytes())?;
    if let Some(stub) = python_data {
        write("python_data.tbd", stub.as_bytes())?;
    }
    run_clang(|clang| {
        clang.current_dir(dir).args(target.clang_flags()).args(["-O2", "-Wno-override-module", "-o", PROGRAM]).args(&inputs).arg(lib);
        clang.args(&c_libs).args(link_options);
        clang.args(python.split_whitespace());
        clang.args(python_data.map(|_| weak_library("python_data.tbd".into())).into_iter().flatten());
    })
    .map_err(|e| link_error(&e, lib, &main_symbol(target)))?;
    std::fs::read(dir.join(PROGRAM)).map_err(|e| format!("Error: cannot read the linked program: {e}"))
}

/// プログラムのファイルを書く。
pub fn write_program(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    std::fs::write(path, bytes)?;
    allow_to_run(path)
}

/// 誰でも実行できる許可を付ける（Unix。Windows のファイルにこの許可は無い）。
#[cfg(unix)]
pub fn allow_to_run(path: &Path) -> std::io::Result<()> {
    std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o755))
}

/// 誰でも実行できる許可を付ける（Unix。Windows のファイルにこの許可は無い）。
#[cfg(not(unix))]
pub fn allow_to_run(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// リンクの失敗 `e` の説明。`main` が呼ぶ関数が無いのは、静的ライブラリがこの arrow と違うソースから作ったものだから
/// （`main_symbol`。ふつうは [`crate::target_parts`] が先に見つける）。
fn link_error(e: &str, lib: &Path, main_symbol: &str) -> String {
    // lld・MSVC の link・GNU ld の言い方
    let says = ["undefined symbol", "unresolved external", "undefined reference"];
    let missing = |l: &str| l.contains(main_symbol) && says.iter().any(|s| l.contains(s));
    if e.lines().any(missing) {
        return format!(
            "Error: '{}' was built from different sources or settings than this arrow; \
             build them together (`cargo build --release -p arrow -p arrow-standalone`)",
            lib.display()
        );
    }
    format!("Error: cannot link the program: {e}")
}

/// 記号の表と `main` の IR。表は名前のバイトの順（`crate::linked::symbol` が二分探索で引く）。
fn main_ir<'a>(symbols: impl Iterator<Item = &'a str>, main_symbol: &str) -> String {
    let mut symbols: Vec<&str> = symbols.collect();
    symbols.sort_unstable();
    let mut ir = String::from("; symbols of the modules linked into this program (src/linked.rs)\n%Sym = type { ptr, i64, ptr }\n");
    for (i, s) in symbols.iter().enumerate() {
        // 関数か大域かによらず、番地だけを使う
        ir.push_str(&format!("@n{i} = private constant [{} x i8] c\"{s}\"\n@{s} = external global i8\n", s.len()));
    }
    let rows: Vec<String> =
        symbols.iter().enumerate().map(|(i, s)| format!("  %Sym {{ ptr @n{i}, i64 {}, ptr @{s} }}", s.len())).collect();
    ir.push_str(&format!("@table = private constant [{n} x %Sym] [\n{}\n]\n", rows.join(",\n"), n = symbols.len()));
    ir.push_str(&format!(
        "declare i32 @{main_symbol}(ptr, i64)\n\
         define i32 @main() {{\n  %r = call i32 @{main_symbol}(ptr @table, i64 {})\n  ret i32 %r\n}}\n",
        symbols.len()
    ));
    ir
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: &str = "arrow_linked_main_0123";

    #[test]
    fn the_table_is_sorted_by_name() {
        let ir = main_ir(["ar$b$f_tl", "ar$a$ar_init", "ar$a.b$f_tl"].into_iter(), MAIN);
        let table = ir.split("@table").nth(1).unwrap();
        let at = |s: &str| table.find(s).unwrap_or_else(|| panic!("{s} in {ir}"));
        assert!(at("ptr @ar$a$ar_init") < at("ptr @ar$a.b$f_tl") && at("ptr @ar$a.b$f_tl") < at("ptr @ar$b$f_tl"), "{ir}");
        assert!(ir.contains("[3 x %Sym]") && ir.contains(&format!("@{MAIN}(ptr @table, i64 3)")), "{ir}");
    }

    #[test]
    fn an_old_library_is_named_in_the_error() {
        let old = format!("clang failed:\nlld-link: error: undefined symbol: {MAIN}\n>>> referenced by main.obj");
        assert!(link_error(&old, Path::new("rt.lib"), MAIN).contains("'rt.lib' was built from different sources"));
        let gnu = format!("clang failed:\n/usr/bin/ld: /tmp/main-1.o: in function `main':\nmain.ll:(.text+0x10): undefined reference to `{MAIN}'");
        assert!(link_error(&gnu, Path::new("rt.a"), MAIN).contains("'rt.a' was built from different sources"));
        // 静的ライブラリの中の、ほかの記号が足りない
        let other = format!("clang failed:\nlld-link: error: undefined symbol: CreateThing\n>>> referenced by rt.lib(x.o):({MAIN})");
        assert!(link_error(&other, Path::new("rt.lib"), MAIN).starts_with("Error: cannot link the program: clang failed"));
    }
}
