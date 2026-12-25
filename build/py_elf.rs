// build/py_elf.rs — Linux（ELF）で `libpython3.X.so` を初めて使うときに読むための、関数の入口とデータの仮の番地を作る
// （full_compile_plan.md 7-3）。`build.rs` の Windows 版（`python3XY.lib` から作る）と同じ目的で、`src/interpreter/py_interop/dll.rs` が埋める。
//
// ⚠⚠ pyo3 は `-lpython3.X` をリンクするので、そのままでは起動するときに OS が `libpython3.X.so` を読み、無ければ起動しない。
//   このクレートのオブジェクトに同じ名前を全部定義すると、リンカーは共有ライブラリの名前を 1 つも使わず、`--as-needed`（rustc の既定）が
//   `libpython` への依存（DT_NEEDED）を落とす。
//   - 関数 `<名前>`: スロットの中の番地へ飛ぶ。スロットは、はじめは読み込みの入口を指す（Windows 版と同じ）。
//   - データ（`PyExc_ValueError`・`PyUnicode_Type` など）: Windows の `__imp_<名前>` に当たるものが無く、参照する側は、リンカーが作る表（GOT）
//     から番地を読む。そこで、スロットの並び `__ar_py_slots` から、ありえないほど離れた番地（`PY_MAGIC` から `PY_MAGIC_STEP` おき）として
//     定義しておく。表にはその値が入り、`dll.rs` が、読み込んだ後に自分のデータの領域からその値を探して本当の番地に書き換える。
//     ⚠ 位置によらない値（絶対シンボル）にしない: AArch64 のアセンブラーは定数に直して `fixup value out of range` で失敗し、GNU ld は
//     位置独立の exe でエラーにする。表を使わない形（PC からの相対の番地）に直されると書き換えられないので、`--no-relax` でリンクする
//     （`build.rs` の `keep_python_slots`）。
// ⚠ どちらも隠す（`.hidden`）: 公開すると、後から読んだ `libpython` や拡張モジュールの中の参照が、こちらの入口や仮の番地につながる。

use super::Import;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

/// データの仮の番地の始まり（"ARPY"・`__ar_py_slots` からの隔たり）と間隔。`dll.rs` にも `PY_MAGIC` / `PY_MAGIC_STEP` として渡す。
const MAGIC: u64 = 0x4152_5059_0000_0000;
const MAGIC_STEP: u64 = 0x1_0000;

/// 入口のアセンブリを書いてある CPU か（無ければ、起動時に `libpython` を読む今までの形でリンクする）。
pub(super) fn supported(arch: &str) -> bool {
    matches!(arch, "x86_64" | "aarch64" | "riscv64")
}

/// 実行する機械の `libpython3.X.so`（macOS は `libpython3.X.dylib` か `Python.framework` の中の `Python`）: `ARROW_PY_LIB`（別の CPU 向けにビルドするとき）か、pyo3 と同じ Python（`PYO3_PYTHON`・無ければ
/// `python3`・`python`）に尋ねた場所。
pub(super) fn find_libpython() -> PathBuf {
    println!("cargo:rerun-if-env-changed=ARROW_PY_LIB");
    if let Some(p) = std::env::var_os("ARROW_PY_LIB") {
        return PathBuf::from(p);
    }
    if std::env::var("HOST") != std::env::var("TARGET") {
        panic!(
            "build.rs: set ARROW_PY_LIB to the libpython3.X.so of the target (Python of this machine cannot answer for it; \
             scripts/platforms/cross_build.py does this)"
        );
    }
    let script = "import os, sysconfig as s; v = s.get_config_var; \
                  print('\\n'.join(os.path.join(d, n) for d in (v('PYTHONFRAMEWORKPREFIX'), v('LIBDIR'), v('LIBPL')) for n in (v('INSTSONAME'), v('LDLIBRARY')) if d and n))";
    let candidates = match std::env::var("PYO3_PYTHON") {
        Ok(p) => vec![p],
        Err(_) => vec!["python3".to_string(), "python".to_string()],
    };
    let out = candidates
        .iter()
        .find_map(|p| Command::new(p).args(["-c", script]).output().ok().filter(|o| o.status.success()))
        .unwrap_or_else(|| panic!("build.rs: cannot run {}", candidates.join(" / ")));
    let text = String::from_utf8(out.stdout).expect("build.rs: Python printed non-UTF-8 text");
    let is_shared = |p: &&str| !p.ends_with(".a") && Path::new(p).is_file();
    text.lines().map(str::trim).find(is_shared).map(PathBuf::from).unwrap_or_else(|| {
        panic!(
            "build.rs: this Python has no shared library ({}); install it (Debian / Ubuntu: libpython3-dev) or use a Python built \
             with --enable-shared",
            text.split_whitespace().collect::<Vec<_>>().join(", ")
        )
    })
}

/// `libpython3.X.so` が公開する CPython の名前（関数とデータ）・読むときの名前（`libpython3.12.so.1.0`）・版（`3.12`）。
/// ⚠ スレッドごとの変数（`_Py_tss_tstate`）は入れない: 後から読んだライブラリのものは参照できず、pyo3 も使わない（使えば `libpython` への依存が
///   残り、`platform_gate.py` の DEPS が落ちる）。
pub(super) fn read_libpython(bytes: &[u8], path: &Path) -> (Vec<Import>, String, String) {
    let elf = Elf { bytes, path };
    let sections = elf.sections();
    let find = |kind: u32| {
        *sections.iter().find(|s| s.kind == kind).unwrap_or_else(|| elf.bad(&format!("no section of type {kind}")))
    };
    let (dynsym, dynamic) = (find(11), find(6));
    let strings = |s: &Section| sections.get(s.link as usize).copied().unwrap_or_else(|| elf.bad("string table"));
    let names = strings(&dynsym);
    let mut imports = Vec::new();
    for at in (dynsym.offset..dynsym.offset + dynsym.size).step_by(24) {
        let (name, info, section) = (elf.u32(at), elf.byte(at + 4), elf.u16(at + 6));
        let name = elf.string(names.offset + name as usize);
        if section == 0 || !(name.starts_with("Py") || name.starts_with("_Py")) {
            continue;
        }
        match info & 15 {
            1 => imports.push(Import { symbol: name.clone(), name, data: true }), // STT_OBJECT
            2 => imports.push(Import { symbol: name.clone(), name, data: false }), // STT_FUNC
            // 関数でもデータでもないもの: スレッドごとの変数（上の ⚠）と、CPython のアセンブリの中の札（`_Py_trampoline_func_start`・`_end`。
            // C のヘッダに宣言が無く、pyo3 も使わない）
            6 | 0 => {}
            t => elf.bad(&format!("symbol type {t} of '{name}'")),
        }
    }
    if imports.is_empty() {
        elf.bad("no CPython symbols");
    }
    let names = strings(&dynamic);
    let soname = (dynamic.offset..dynamic.offset + dynamic.size)
        .step_by(16)
        .find(|&at| elf.u64(at) == 14)
        .map(|at| elf.string(names.offset + elf.u64(at + 8) as usize))
        .unwrap_or_else(|| elf.bad("no DT_SONAME"));
    let version = soname
        .strip_prefix("libpython")
        .and_then(|s| s.split_once(".so"))
        .map(|(v, _)| v.to_string())
        .unwrap_or_else(|| elf.bad(&format!("unexpected DT_SONAME '{soname}'")));
    (imports, soname, version)
}

/// 64 ビット・リトルエンディアンの ELF。範囲の外を読んだら止める。
struct Elf<'a> {
    bytes: &'a [u8],
    path: &'a Path,
}

#[derive(Clone, Copy)]
struct Section {
    kind: u32,
    link: u32,
    offset: usize,
    size: usize,
}

impl Elf<'_> {
    fn bad(&self, what: &str) -> ! {
        panic!("build.rs: '{}' is not a libpython3.X.so this script reads: {what}", self.path.display())
    }

    fn slice(&self, at: usize, len: usize) -> &[u8] {
        self.bytes.get(at..at + len).unwrap_or_else(|| self.bad("truncated file"))
    }

    fn byte(&self, at: usize) -> u8 {
        self.slice(at, 1)[0]
    }

    fn u16(&self, at: usize) -> u16 {
        u16::from_le_bytes(self.slice(at, 2).try_into().unwrap())
    }

    fn u32(&self, at: usize) -> u32 {
        u32::from_le_bytes(self.slice(at, 4).try_into().unwrap())
    }

    fn u64(&self, at: usize) -> u64 {
        u64::from_le_bytes(self.slice(at, 8).try_into().unwrap())
    }

    fn string(&self, at: usize) -> String {
        let rest = self.bytes.get(at..).unwrap_or_else(|| self.bad("string past the end"));
        let end = rest.iter().position(|&b| b == 0).unwrap_or_else(|| self.bad("unterminated string"));
        String::from_utf8(rest[..end].to_vec()).unwrap_or_else(|_| self.bad("a name is not UTF-8"))
    }

    fn sections(&self) -> Vec<Section> {
        if self.slice(0, 6) != b"\x7fELF\x02\x01" {
            self.bad("not a 64-bit little-endian ELF file");
        }
        let (table, size, count) = (self.u64(40) as usize, self.u16(58) as usize, self.u16(60) as usize);
        (0..count)
            .map(|i| {
                let at = table + i * size;
                Section {
                    kind: self.u32(at + 4),
                    link: self.u32(at + 40),
                    offset: self.u64(at + 24) as usize,
                    size: self.u64(at + 32) as usize,
                }
            })
            .collect()
    }
}

/// 入口とスロットのアセンブリ（`funcs` が先、`datas` が後のスロットの並び）と、`dll.rs` に渡す定数。
pub(super) fn generate(arch: &str, funcs: &[&Import], datas: &[&Import]) -> (String, String) {
    let mut asm = String::from("    .data\n    .p2align 3\n    .globl __ar_py_slots\n    .hidden __ar_py_slots\n__ar_py_slots:\n");
    for i in 0..funcs.len() {
        let _ = writeln!(asm, "    .quad .Lar_py_lazy_{i}");
    }
    let _ = writeln!(asm, "    .zero {}", (datas.len() * 8).max(8));
    for (i, imp) in datas.iter().enumerate() {
        let _ = writeln!(asm, "    .globl {0}\n    .hidden {0}\n    .set {0}, __ar_py_slots + {1:#x}", imp.symbol, MAGIC + i as u64 * MAGIC_STEP);
    }
    asm.push_str("    .text\n");
    for (i, imp) in funcs.iter().enumerate() {
        let slot = format!("__ar_py_slots + {}", i * 8);
        let (jump, lazy) = match arch {
            "x86_64" => (
                format!("    jmp qword ptr [rip + {slot}]"),
                format!("    lea r11, [rip + {slot}]\n    jmp .Lar_py_lazy_common"),
            ),
            "aarch64" => (
                format!("    adrp x16, {slot}\n    ldr x16, [x16, :lo12:{slot}]\n    br x16"),
                format!("    adrp x17, {slot}\n    add x17, x17, :lo12:{slot}\n    b .Lar_py_lazy_common"),
            ),
            // `tail` は t1 を使うので、スロットは t3 で渡す
            "riscv64" => (
                format!("    lla t3, {slot}\n    ld t3, 0(t3)\n    jr t3"),
                format!("    lla t3, {slot}\n    tail .Lar_py_lazy_common"),
            ),
            a => panic!("build.rs: no entry code for {a}"),
        };
        let _ = writeln!(
            asm,
            "    .globl {0}\n    .hidden {0}\n    .type {0}, @function\n    .p2align 4\n{0}:\n{jump}\n.Lar_py_lazy_{i}:\n{lazy}\n    .size {0}, . - {0}",
            imp.symbol
        );
    }
    asm.push_str("    .p2align 4\n.Lar_py_lazy_common:\n");
    asm.push_str(&lazy_common(arch));
    let consts = format!(
        "/// データの仮の番地の始まり（`__ar_py_slots` からの隔たり）と間隔（`build/py_elf.rs`）。\n\
         pub(super) const PY_MAGIC: usize = {MAGIC:#x};\npub(super) const PY_MAGIC_STEP: usize = {MAGIC_STEP:#x};\n"
    );
    (asm, consts)
}

/// AArch64 の引数のレジスタとスロットの番地（x17）を `[sp + 16]` からに残す（`op` = `stp`）・戻す（`ldp`）。Windows も同じレジスタ（`build.rs`）。
pub(super) fn aarch64_args(op: &str) -> String {
    let mut s = String::new();
    for (i, (p, q)) in [("x0", "x1"), ("x2", "x3"), ("x4", "x5"), ("x6", "x7"), ("x8", "x17")].iter().enumerate() {
        let _ = writeln!(s, "    {op} {p}, {q}, [sp, #{}]", 16 + i * 16);
    }
    for i in 0..4 {
        let _ = writeln!(s, "    {op} q{}, q{}, [sp, #{}]", i * 2, i * 2 + 1, 96 + i * 32);
    }
    s
}

/// 引数のレジスタ（整数・浮動小数点・可変長の引数の印）を残して `dll.rs` の `__ar_py_lazy_load(スロット)` を呼び、埋まったスロットへ飛び直す。
/// スタックの引数は触らない。
pub(super) fn lazy_common(arch: &str) -> String {
    let mut s = String::new();
    match arch {
        "x86_64" => {
            // 入口で rsp ≡ 8 (mod 16)。整数 8 本（64）+ xmm 8 本（128）+ 8 で 16 の倍数にする
            let ints = ["rdi", "rsi", "rdx", "rcx", "r8", "r9", "rax", "r11"];
            s.push_str("    sub rsp, 200\n");
            for (i, r) in ints.iter().enumerate() {
                let _ = writeln!(s, "    mov qword ptr [rsp + {}], {r}", i * 8);
            }
            for i in 0..8 {
                let _ = writeln!(s, "    movups xmmword ptr [rsp + {}], xmm{i}", 64 + i * 16);
            }
            s.push_str("    mov rdi, r11\n    call {lazy}\n");
            for i in 0..8 {
                let _ = writeln!(s, "    movups xmm{i}, xmmword ptr [rsp + {}]", 64 + i * 16);
            }
            for (i, r) in ints.iter().enumerate() {
                let _ = writeln!(s, "    mov {r}, qword ptr [rsp + {}]", i * 8);
            }
            s.push_str("    add rsp, 200\n    jmp qword ptr [r11]\n");
        }
        "aarch64" => {
            // x29・x30（16）+ x0〜x8・x17（80）+ q0〜q7（128）
            s.push_str("    stp x29, x30, [sp, #-224]!\n    mov x29, sp\n");
            let _ = write!(s, "{}    mov x0, x17\n    bl {{lazy}}\n{}", aarch64_args("stp"), aarch64_args("ldp"));
            s.push_str("    ldp x29, x30, [sp], #224\n    ldr x16, [x17]\n    br x16\n");
        }
        "riscv64" => {
            let body = |int: &str, float: &str| {
                let mut b = String::new();
                let _ = writeln!(b, "    {int} ra, 0(sp)\n    {int} t3, 8(sp)");
                for i in 0..8 {
                    let _ = writeln!(b, "    {int} a{i}, {}(sp)\n    {float} fa{i}, {}(sp)", 16 + i * 8, 80 + i * 8);
                }
                b
            };
            let _ = write!(
                s,
                "    addi sp, sp, -144\n{}    mv a0, t3\n    call {{lazy}}\n{}    addi sp, sp, 144\n    ld t3, 0(t3)\n    jr t3\n",
                body("sd", "fsd"),
                body("ld", "fld")
            );
        }
        a => panic!("build.rs: no entry code for {a}"),
    }
    s
}
