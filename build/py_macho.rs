// build/py_macho.rs — macOS（Mach-O）で libpython を初めて使うときに読むための、関数の入口とデータの空のライブラリを作る
// （full_compile_plan.md 7-10）。`build/py_elf.rs`（Linux）と同じ目的で、`src/interpreter/py_interop/dll.rs` が埋める。
//
// - 関数 `<名前>`: Linux と同じ（スロットの中の番地へ飛ぶ。スロットは、はじめは読み込みの入口を指す）。
// - データ（`PyExc_ValueError`・`PyUnicode_Type` など）: Linux の「仮の番地」は使えない。macOS のリンカーは、同じ exe の中で定義した名前なら、
//   位置の表（`__got`）を引く命令を番地の計算に直し、止める指定も無い。そこで、名前だけを書いたライブラリの記述（`.tbd`）に「弱く」リンクする:
//   そのライブラリはどこにも無いので、OS のローダーは表に 0 を入れて起動を続ける。`dll.rs` が Python を読んだ後に、表を名前で引いて
//   本当の番地に書き換える。
// ⚠ pyo3 に `-lpython3.X` を渡させない（`Cargo.toml` の macOS だけの feature `extension-module`）。渡ると、データの名前がそちらにつながり、
//   起動のときに libpython が要る。

use super::Import;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

/// 空のライブラリの名前（どの機械にも無いパス）。
const NOWHERE: &str = "/arrow/python-is-loaded-on-first-use.dylib";

/// 入口のアセンブリを書いてある CPU か。
pub(super) fn supported(arch: &str) -> bool {
    matches!(arch, "x86_64" | "aarch64")
}

/// 版（`3.12`）: `libpython3.12.dylib` か `Python.framework/Versions/3.12/Python`。
pub(super) fn version(lib: &Path) -> String {
    let file = lib.file_name().and_then(|f| f.to_str()).unwrap_or_default();
    let of_file = file.strip_prefix("libpython").and_then(|f| f.strip_suffix(".dylib"));
    let of_folder = || lib.parent().and_then(Path::file_name).and_then(|f| f.to_str());
    match of_file.or_else(of_folder).filter(|v| v.starts_with(|c: char| c.is_ascii_digit()) && v.contains('.')) {
        Some(v) => v.to_string(),
        None => panic!("build.rs: cannot read the Python version from the path '{}'", lib.display()),
    }
}

/// libpython が公開する CPython の名前（関数とデータ）。`nm -m` は名前ごとに `<番地> (__TEXT,__text) external _PyObject_Call` の形で節を出す。
/// 別の機械で作るときは、`ARROW_NM` の道具（`llvm-nm`）を使う（`scripts/platforms/cross_build.py`・8-7）。
pub(super) fn read_libpython(arch: &str, lib: &Path) -> Vec<Import> {
    let arch = if arch == "aarch64" { "arm64" } else { arch };
    println!("cargo:rerun-if-env-changed=ARROW_NM");
    let nm = std::env::var("ARROW_NM").unwrap_or_else(|_| "nm".to_string());
    let out = Command::new(&nm)
        .args(["-gUm", "-arch", arch])
        .arg(lib)
        .output()
        .unwrap_or_else(|e| panic!("build.rs: cannot run '{nm}' (part of the Xcode command line tools): {e}"));
    if !out.status.success() {
        panic!("build.rs: '{nm}' cannot read '{}': {}", lib.display(), String::from_utf8_lossy(&out.stderr));
    }
    let imports = parse_nm(&String::from_utf8_lossy(&out.stdout));
    if !imports.iter().any(|i| i.data) || !imports.iter().any(|i| !i.data) {
        panic!("build.rs: '{}' has no CPython symbols for {arch}", lib.display());
    }
    imports
}

fn parse_nm(text: &str) -> Vec<Import> {
    let mut imports = Vec::new();
    for line in text.lines() {
        let Some(name) = line.split_whitespace().last().and_then(|s| s.strip_prefix('_')) else { continue };
        if !(name.starts_with("Py") || name.starts_with("_Py")) {
            continue;
        }
        let section = line.split_once('(').and_then(|(_, r)| r.split_once(')')).map_or("", |(s, _)| s);
        match section {
            "__TEXT,__text" => imports.push(Import { symbol: name.to_string(), name: name.to_string(), data: false }),
            // スレッドごとの変数（`_Py_tss_tstate`）は入れない（`py_elf::read_libpython` の ⚠ と同じ）
            s if s.contains("__thread_") => {}
            s if s.starts_with("__DATA") || s.starts_with("__TEXT,") => {
                imports.push(Import { symbol: name.to_string(), name: name.to_string(), data: true });
            }
            _ => panic!("build.rs: cannot read this line of nm: {line}"),
        }
    }
    imports
}

/// データの名前を書いた空のライブラリの記述（`.tbd`）。
pub(super) fn data_stub(datas: &[&Import]) -> String {
    let names: Vec<String> = datas.iter().map(|i| format!("_{}", i.symbol)).collect();
    format!(
        "--- !tapi-tbd\ntbd-version:     4\ntargets:         [ x86_64-macos, arm64-macos ]\ninstall-name:    '{NOWHERE}'\nexports:\n  \
         - targets:         [ x86_64-macos, arm64-macos ]\n    symbols:         [ {} ]\n...\n",
        names.join(",\n                       ")
    )
}

/// 入口とスロットのアセンブリ（`funcs` が先、データの `datas` 個が後のスロットの並び）。
/// ⚠ 名前は 1 つずつ別のかたまり（`.subsections_via_symbols`）として扱われるので、次の名前へ流れ落ちる形にしない。
pub(super) fn generate(arch: &str, funcs: &[&Import], datas: usize) -> String {
    let mut asm = String::from(
        "    .section __DATA,__data\n    .p2align 3\n    .globl ___ar_py_slots\n    .private_extern ___ar_py_slots\n___ar_py_slots:\n",
    );
    for i in 0..funcs.len() {
        let _ = writeln!(asm, "    .quad l_ar_py_lazy_{i}");
    }
    let _ = writeln!(asm, "    .zero {}", (datas * 8).max(8));
    asm.push_str("    .section __TEXT,__text,regular,pure_instructions\n");
    for (i, imp) in funcs.iter().enumerate() {
        let at = i * 8;
        let (jump, lazy) = match arch {
            "x86_64" => (
                format!("    jmp qword ptr [rip + ___ar_py_slots + {at}]"),
                format!("    lea r11, [rip + ___ar_py_slots + {at}]\n    jmp l_ar_py_lazy_common"),
            ),
            "aarch64" => (
                format!("    adrp x16, ___ar_py_slots@PAGE+{at}\n    ldr x16, [x16, ___ar_py_slots@PAGEOFF+{at}]\n    br x16"),
                format!(
                    "    adrp x17, ___ar_py_slots@PAGE+{at}\n    add x17, x17, ___ar_py_slots@PAGEOFF+{at}\n    b l_ar_py_lazy_common"
                ),
            ),
            a => panic!("build.rs: no entry code for {a}"),
        };
        let _ = writeln!(
            asm,
            "    .globl _{0}\n    .private_extern _{0}\n    .p2align 4\n_{0}:\n{jump}\n    .p2align 2\nl_ar_py_lazy_{i}:\n{lazy}",
            imp.symbol
        );
    }
    asm.push_str("    .p2align 4\nl_ar_py_lazy_common:\n");
    asm.push_str(&super::py_elf::lazy_common(arch));
    asm
}
