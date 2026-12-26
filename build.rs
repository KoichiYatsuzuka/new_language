// build.rs — `python312.dll`（Linux は `libpython3.12.so`・7-3、macOS は `libpython3.12.dylib`・7-10）を初めて使うときに読むための、関数の入口と書き換えるスロットを作る
// （full_compile_plan.md 3-1・D-3）。
// ビルドの識別子 `ARROW_BUILD_ID` と版 `ARROW_VERSION` も作る（`emit_build_id`・3-4）。
// VM の無い `crates/arrow-core` も同じソースとこのスクリプトを使う（6-3）。
//
// ⚠⚠ pyo3 は `python312.lib`（Python の `libs` にある import ライブラリ）をリンクするので、そのままでは `arrow.exe` が起動するときに
//   OS が `python312.dll` を読み、無ければ起動しない（0xC0000135）。OS の遅延読み込み（`/DELAYLOAD`）は、pyo3 が `PyExc_ValueError` などの
//   データを import しているので使えない（LNK1194・full_compile_log.md 1-3）。
//   そこで import ライブラリの全部の名前について、pyo3 が参照する `__imp_<名前>`（DLL の関数・データの番地を入れるスロット）と、
//   関数には `<名前>`（スロットへ飛ぶ入口）を、このクレートのオブジェクトに定義する。リンカーはオブジェクトの定義を先に使うので、
//   `python312.lib` の中身は 1 つも使われず、exe の import から `python312.dll` が消える。スロットは
//   `src/interpreter/py_interop/dll.rs` が `LoadLibrary` と `GetProcAddress` で埋める。
// ⚠ 名前は import ライブラリから読む（pyo3 がリンクするのと同じファイル）。DLL の版が違っても名前が同じなら動き、DLL に無い名前は
//   呼んだときにその名前を出して止まる（`dll.rs`）。
// ⚠ feature `native` のとき、Windows（x86-64・AArch64）・Linux（glibc・`build/py_elf.rs` にアセンブリのある CPU）・macOS（`build/py_macho.rs`）で作り、
//   cfg `ar_lazy_python` を付ける。
//   ほかは pyo3 のとおり `libpython` を普通にリンクする（起動するときに読むので、Python が要る）。

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "build/fnv.rs"]
mod fnv;
#[path = "build/py_elf.rs"]
mod py_elf;
#[path = "build/py_macho.rs"]
mod py_macho;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=PYO3_PYTHON");
    println!("cargo:rustc-check-cfg=cfg(ar_lazy_python)");
    emit_build_id();
    if std::env::var_os("CARGO_FEATURE_NATIVE").is_none() {
        return;
    }
    let cfg = |name: &str| std::env::var(format!("CARGO_CFG_TARGET_{name}")).unwrap_or_default();
    let arch = cfg("ARCH");
    let python = match cfg("OS").as_str() {
        "windows" => windows_python(&arch),
        "linux" if cfg("ENV") == "gnu" && py_elf::supported(&arch) => {
            keep_python_slots();
            linux_python(&arch)
        }
        "macos" if py_macho::supported(&arch) => macos_python(&arch),
        os => {
            println!(
                "cargo:warning=this arrow and the programs it builds will need Python to start, even when they do not use it \
                 (loading it on first use is not written for {os} {arch}; build/py_elf.rs)"
            );
            python_link_flags();
            return;
        }
    };
    println!("cargo:rerun-if-changed={}", python.lib.display());
    // Python の版（`3.12`）: DLL が見つからないときに、その版の Python を探す（`import_fs::registered_python_dir`・`py_interop/dll.rs`・3-5）
    println!("cargo:rustc-env=ARROW_PY_VERSION={}", python.version);
    println!("cargo:rustc-cfg=ar_lazy_python");
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR")).join("py_dll_slots.rs");
    std::fs::write(&out, slots_source(&python)).unwrap_or_else(|e| panic!("build.rs: cannot write '{}': {e}", out.display()));
}

/// Python のデータ（`PyExc_ValueError` など）の番地は、位置の表（GOT）の値を、Python を読んだ後に `py_interop/dll.rs` が書き換えて届ける。
/// リンカーが表を引く命令を番地の計算に直すと（relaxation）書き換えられないので、直させない。
/// ⚠ この指定はこのパッケージの exe にだけ効く。`arrow-core` をリンクするクレートは、自分の `build.rs` で同じ指定を出す。
fn keep_python_slots() {
    println!("cargo:rustc-link-arg=-Wl,--no-relax");
}

/// Python を起動するときに読む OS（入口を書いていないもの）: `--standalone-exe` のリンクに要る指定（`partial_compiler::linker` が読む・7-8）。別の機械向けの
/// ビルドでは分からないので渡さない（そのリンクは「Python の名前が無い」で止まる）。
fn python_link_flags() {
    if std::env::var("HOST") != std::env::var("TARGET") {
        return;
    }
    let python = std::env::var("PYO3_PYTHON").unwrap_or_else(|_| "python3".to_string());
    let script = "import sys, sysconfig; d = sysconfig.get_config_var('LIBDIR'); v = '%d.%d' % sys.version_info[:2]; \
                  print(f'-L{d} -lpython{v} -Wl,-rpath,{d}')";
    let out = Command::new(&python).args(["-c", script]).output();
    let Some(out) = out.ok().filter(|o| o.status.success()) else { panic!("build.rs: cannot run '{python}'") };
    println!("cargo:rustc-env=ARROW_PY_LINK={}", String::from_utf8_lossy(&out.stdout).trim());
}

/// 初めて使うときに読む Python の DLL と、そのための入口。
struct LazyPython {
    /// 名前を読んだファイル（`python312.lib`・`libpython3.12.so`）
    lib: PathBuf,
    /// 読むときの名前（`python312.dll`・`libpython3.12.so.1.0`）
    dll: String,
    version: String,
    /// スロットの順の名前（関数が先、データが後）と、関数の数
    names: Vec<String>,
    funcs: usize,
    asm: String,
    /// `dll.rs` に渡すほかの定数（Rust のソース）
    consts: String,
}

/// 名前の順にした関数とデータ（同じ名前は 1 つにする）。
fn split_imports(imports: &[Import]) -> (Vec<&Import>, Vec<&Import>) {
    let pick = |data: bool| {
        let mut v: Vec<&Import> = imports.iter().filter(|i| i.data == data).collect();
        v.sort_by(|a, b| a.symbol.cmp(&b.symbol));
        v.dedup_by(|a, b| a.symbol == b.symbol);
        v
    };
    (pick(false), pick(true))
}

fn windows_python(arch: &str) -> LazyPython {
    // C ランタイム（D-2）は `.cargo/config.toml` の rustflags で決める。このファイルは追跡しない（D-4・ひな形は `.cargo/config_template.toml`）。
    // ファイルが無い・環境変数 RUSTFLAGS があると使われず、exe が VCRUNTIME140.dll に頼る
    let features = std::env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
    if !features.split(',').any(|f| f == "crt-static") {
        println!(
            "cargo:warning=this arrow.exe will need VCRUNTIME140.dll: copy .cargo/config_template.toml to \
             .cargo/config.toml (README.md) and build without RUSTFLAGS, so that its rustflags \
             (+crt-static, full_compile_plan.md D-2) apply"
        );
    }
    let (lib, dll, version) = python_import_lib();
    let bytes = std::fs::read(&lib).unwrap_or_else(|e| panic!("build.rs: cannot read '{}': {e}", lib.display()));
    let imports = read_import_lib(&bytes, &lib);
    let (funcs, datas) = split_imports(&imports);
    LazyPython {
        lib,
        dll,
        version,
        names: funcs.iter().chain(&datas).map(|i| i.name.clone()).collect(),
        funcs: funcs.len(),
        asm: windows_asm(arch, &funcs, &datas),
        consts: String::new(),
    }
}

fn linux_python(arch: &str) -> LazyPython {
    let lib = py_elf::find_libpython();
    let bytes = std::fs::read(&lib).unwrap_or_else(|e| panic!("build.rs: cannot read '{}': {e}", lib.display()));
    let (imports, dll, version) = py_elf::read_libpython(&bytes, &lib);
    let (funcs, datas) = split_imports(&imports);
    let (asm, consts) = py_elf::generate(arch, &funcs, &datas);
    LazyPython { lib, dll, version, names: funcs.iter().chain(&datas).map(|i| i.name.clone()).collect(), funcs: funcs.len(), asm, consts }
}

/// macOS: データの名前は、どこにも無いライブラリ（`python_data.tbd`・`build/py_macho.rs` の先頭）に弱くリンクする。
/// ⚠ リンクの指定はこのパッケージの exe にだけ効くので、`arrow-core` をリンクするクレートは、自分の `build.rs` で同じ指定を出す
///   （ファイルの場所は `DEP_ARROW_CORE_PY_DATA`）。`--standalone-exe` のリンクは `partial_compiler::linker` が渡す。
fn macos_python(arch: &str) -> LazyPython {
    let lib = py_elf::find_libpython();
    let imports = py_macho::read_libpython(arch, &lib);
    let (funcs, datas) = split_imports(&imports);
    let stub = PathBuf::from(std::env::var_os("OUT_DIR").expect("cargo sets OUT_DIR")).join("python_data.tbd");
    std::fs::write(&stub, py_macho::data_stub(&datas)).unwrap_or_else(|e| panic!("build.rs: cannot write '{}': {e}", stub.display()));
    println!("cargo:rustc-link-arg=-Wl,-weak_library,{}", stub.display());
    println!("cargo:py_data={}", stub.display());
    let version = py_macho::version(&lib);
    LazyPython {
        lib,
        dll: format!("libpython{version}.dylib"),
        version,
        names: funcs.iter().chain(&datas).map(|i| i.name.clone()).collect(),
        funcs: funcs.len(),
        asm: py_macho::generate(arch, &funcs, datas.len()),
        consts: String::new(),
    }
}

/// ビルドの識別子 `ARROW_BUILD_ID`（`arrow::runtime_version` に入る・full_compile_plan.md 3-4）: `src/` の全ファイル・`build.rs`・`build/`・
/// `Cargo.toml`・`Cargo.lock`・有効な feature・プロファイル・ターゲットの FNV-1a（64 bit）。`arrow.exe` と付属 DLL は同じ lib から
/// 作るので、同じソースから作れば同じになる（VM の無い `arrow-core` から作っても同じ: feature `vm` は混ぜない・6-3）。`--standalone` が付属 DLL の古さを見分け、起動用 exe が `.arc` を作った arrow と DLL を照らす。
/// ⚠ ファイルの名前の区切りと改行は揃えてから混ぜる: 作る側の OS と git の取り出し方（`core.autocrlf`）が違っても、同じソースなら同じにする
///   （別の相手の部品は、別の機械で作った arrow からも使う・D-28）。ターゲットは最後に混ぜる: 混ぜる前の値 `ARROW_BUILD_SEED` から、
///   `src/build_id.rs` がほかの相手の部品の識別子を計算する（8-3）。
/// ⚠ `src/` の何を変えても、このスクリプトは走り直す（ディレクトリの `rerun-if-changed` は下を全部見る）。
fn emit_build_id() {
    // `src/` のあるフォルダ（`crates/arrow-core` からは 2 つ上）
    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"));
    let root = manifest_dir
        .ancestors()
        .find(|d| d.join("src/lib.rs").is_file())
        .unwrap_or_else(|| panic!("build.rs: no src/lib.rs above '{}'", manifest_dir.display()));
    let mut files = Vec::new();
    collect_files(&root.join("src"), &mut files);
    files.sort();
    let manifests = ["build.rs", "build/fnv.rs", "build/py_elf.rs", "build/py_macho.rs", "Cargo.toml", "Cargo.lock", "crates/arrow-core/Cargo.toml"].map(|f| root.join(f));
    files.extend(manifests.iter().filter(|p| p.is_file()).cloned());
    let named = |f: &Path| f.strip_prefix(root).unwrap_or(f).to_string_lossy().replace('\\', "/");
    let mut files: Vec<(String, PathBuf)> = files.into_iter().map(|f| (named(&f), f)).collect();
    files.sort();
    let mut seed = fnv::START;
    for (rel, f) in &files {
        let mut bytes = std::fs::read(f).unwrap_or_else(|e| panic!("build.rs: cannot read '{}': {e}", f.display()));
        bytes.retain(|b| *b != b'\r');
        seed = fnv::feed(fnv::feed(seed, rel.as_bytes()), &bytes);
    }
    let mut keys: Vec<String> = std::env::vars().map(|(k, _)| k)
        .filter(|k| k.starts_with("CARGO_FEATURE_") && k != "CARGO_FEATURE_VM")
        .collect();
    keys.sort();
    keys.push(std::env::var("PROFILE").unwrap_or_default());
    seed = keys.iter().fold(seed, |h, k| fnv::feed(h, k.as_bytes()));
    let hash = fnv::feed(seed, std::env::var("TARGET").unwrap_or_default().as_bytes());
    println!("cargo:rerun-if-changed={}", root.join("src").display());
    for m in &manifests {
        println!("cargo:rerun-if-changed={}", m.display());
    }
    println!("cargo:rustc-env=ARROW_BUILD_ID={hash:016x}");
    println!("cargo:rustc-env=ARROW_BUILD_SEED={seed:016x}");
    // `arrow-core`（`links = "arrow_core"`）に頼るクレートのビルドスクリプトが `DEP_ARROW_CORE_BUILD_ID` で読む（`crates/arrow-standalone`・6-7）
    println!("cargo:build_id={hash:016x}");
    println!("cargo:rustc-env=ARROW_VERSION={}", package_version(&root.join("Cargo.toml")));
}

/// ルートの `Cargo.toml` の `[package]` の `version`。
fn package_version(manifest: &Path) -> String {
    let text = std::fs::read_to_string(manifest).unwrap_or_else(|e| panic!("build.rs: cannot read '{}': {e}", manifest.display()));
    text.lines()
        .skip_while(|l| l.trim() != "[package]")
        .find_map(|l| l.trim().strip_prefix("version = \"")?.strip_suffix('"').map(str::to_string))
        .unwrap_or_else(|| panic!("build.rs: no package version in '{}'", manifest.display()))
}

fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("build.rs: cannot read '{}': {e}", dir.display()));
    for e in entries {
        let path = e.unwrap_or_else(|e| panic!("build.rs: cannot read '{}': {e}", dir.display())).path();
        if path.is_dir() {
            collect_files(&path, out);
        } else {
            out.push(path);
        }
    }
}

/// pyo3 がリンクする import ライブラリ（`<base_prefix>\libs\python3XY.lib`）・DLL の名前（`python3XY.dll`）・版（`3.12`）。
/// Python は pyo3 と同じく `PYO3_PYTHON`（無ければ PATH の `python`）に尋ねる。別の CPU 向けにビルドするときは、その CPU の import ライブラリを
/// `ARROW_PY_LIB` に書く（`scripts/platforms/cross_build.py`・7-8）。
fn python_import_lib() -> (PathBuf, String, String) {
    println!("cargo:rerun-if-env-changed=ARROW_PY_LIB");
    if let Some(lib) = std::env::var_os("ARROW_PY_LIB").map(PathBuf::from) {
        let stem = lib.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
        let Some((major, minor)) = stem.strip_prefix("python").and_then(|d| d.split_at_checked(1)).filter(|(_, m)| !m.is_empty()) else {
            panic!("build.rs: ARROW_PY_LIB is '{}', which is not named python3XY.lib", lib.display());
        };
        let version = format!("{major}.{minor}");
        return (lib, format!("{stem}.dll"), version);
    }
    let python = std::env::var("PYO3_PYTHON").unwrap_or_else(|_| "python".to_string());
    let out = Command::new(&python)
        .args(["-c", "import sys; print(sys.base_prefix); print('%d.%d' % sys.version_info[:2])"])
        .output()
        .unwrap_or_else(|e| panic!("build.rs: cannot run '{python}': {e}"));
    if !out.status.success() {
        panic!("build.rs: '{python}' failed: {}", String::from_utf8_lossy(&out.stderr));
    }
    let text = String::from_utf8(out.stdout).expect("build.rs: Python printed non-UTF-8 text");
    let mut lines = text.lines();
    let (Some(prefix), Some(ver)) = (lines.next(), lines.next()) else {
        panic!("build.rs: unexpected output from '{python}': {text:?}");
    };
    let (ver, digits) = (ver.trim(), ver.trim().replace('.', ""));
    let lib = Path::new(prefix.trim()).join("libs").join(format!("python{digits}.lib"));
    (lib, format!("python{digits}.dll"), ver.to_string())
}

/// import ライブラリの 1 つの名前。
struct Import {
    /// リンカーが探す名前（`__imp_` を付ける前）。
    symbol: String,
    /// `GetProcAddress` に渡す名前。
    name: String,
    data: bool,
}

/// import ライブラリ（`!<arch>` の中の短い import の記述）から名前を全部読む。
/// ⚠ 読めない形（序数だけの import・知らない種類）は止める（黙って飛ばすと、その名前だけ `python312.dll` の import が残る）。
fn read_import_lib(bytes: &[u8], path: &Path) -> Vec<Import> {
    let bad = |what: &str| -> ! {
        panic!("build.rs: '{}' is not an import library this script reads: {what}", path.display())
    };
    if !bytes.starts_with(b"!<arch>\n") {
        bad("no '!<arch>' header");
    }
    let mut pos = 8;
    let mut imports = Vec::new();
    while pos + 60 <= bytes.len() {
        let header = &bytes[pos..pos + 60];
        let size: usize = std::str::from_utf8(&header[48..58])
            .ok()
            .and_then(|s| s.trim().parse().ok())
            .unwrap_or_else(|| bad("member size"));
        let start = pos + 60;
        let end = start.checked_add(size).filter(|&e| e <= bytes.len()).unwrap_or_else(|| bad("member past the end"));
        let data = &bytes[start..end];
        // 短い import の記述（Sig1 = 0・Sig2 = 0xFFFF）。ほかの member（リンカーの索引・import の記述子）は使わない
        if data.len() >= 20 && data[0..2] == [0, 0] && data[2..4] == [0xFF, 0xFF] {
            imports.push(read_short_import(data).unwrap_or_else(|e| bad(&e)));
        }
        pos = end + (size & 1);
    }
    if imports.is_empty() {
        bad("no import entries");
    }
    imports
}

fn read_short_import(data: &[u8]) -> Result<Import, String> {
    let info = u16::from_le_bytes([data[18], data[19]]);
    let kind = info & 3;
    let name_type = (info >> 2) & 7;
    let rest = &data[20..];
    let nul = rest.iter().position(|&b| b == 0).ok_or("unterminated symbol name")?;
    let symbol = std::str::from_utf8(&rest[..nul]).map_err(|_| "symbol name is not UTF-8")?.to_string();
    if symbol.is_empty() || !symbol.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(format!("symbol name '{symbol}' is not a plain identifier"));
    }
    let data_kind = match kind {
        0 => false,    // IMPORT_OBJECT_CODE
        1 | 2 => true, // IMPORT_OBJECT_DATA / CONST
        k => return Err(format!("unknown import type {k} for '{symbol}'")),
    };
    let name = match name_type {
        1 => symbol.clone(),                                         // IMPORT_OBJECT_NAME
        2 => symbol.trim_start_matches(['?', '@', '_']).to_string(), // NAME_NOPREFIX（先頭の 1 文字を落とす）
        3 => symbol.trim_start_matches(['?', '@', '_']).split('@').next().unwrap_or("").to_string(), // NAME_UNDECORATE
        t => return Err(format!("import by ordinal or name type {t} for '{symbol}'")),
    };
    Ok(Import { symbol, name, data: data_kind })
}

/// スロットと入口のアセンブリ（Windows）。下は x86-64 の形で、AArch64 は `build/py_elf.rs` と同じレジスタを使う。
///
/// - `__ar_py_slots`: スロットの並び（関数が先、データが後）。関数のスロットは、はじめはその関数の `__ar_py_lazy_<i>` を指す。
///   データのスロットははじめ 0（データは関数を呼んで GIL を取った後にしか読まれない）。
/// - `<名前>`: `jmp [__imp_<名前>]`。`__ar_py_lazy_<i>`: スロットの番地を持って `__ar_py_lazy_common` へ。
/// - `__ar_py_lazy_common`: 引数のレジスタ（rcx / rdx / r8 / r9・xmm0〜3）を残して `dll.rs` の `__ar_py_lazy_load(スロット)`（`sym` で渡す）を呼び、
///   埋まったスロットへ飛び直す。スタックの引数は触らない（可変長の引数の関数も同じ）。
fn windows_asm(arch: &str, funcs: &[&Import], datas: &[&Import]) -> String {
    let mut asm = String::new();
    asm.push_str("    .data\n    .p2align 3\n    .globl __ar_py_slots\n__ar_py_slots:\n");
    for (i, imp) in funcs.iter().chain(datas).enumerate() {
        let init = if imp.data { "0".to_string() } else { format!("__ar_py_lazy_{i}") };
        let _ = writeln!(asm, "    .globl __imp_{0}\n__imp_{0}:\n    .quad {init}", imp.symbol);
    }
    asm.push_str("    .text\n");
    for (i, imp) in funcs.iter().enumerate() {
        let slot = format!("__imp_{}", imp.symbol);
        let (jump, lazy) = match arch {
            "x86_64" => (
                format!("    jmp qword ptr [rip + {slot}]"),
                format!("    lea rax, [rip + {slot}]\n    jmp __ar_py_lazy_common"),
            ),
            "aarch64" => (
                format!("    adrp x16, {slot}\n    ldr x16, [x16, :lo12:{slot}]\n    br x16"),
                format!("    adrp x17, {slot}\n    add x17, x17, :lo12:{slot}\n    b __ar_py_lazy_common"),
            ),
            a => panic!("build.rs: loading python3XY.dll on first use is not written for Windows on {a}"),
        };
        let _ = writeln!(asm, "    .globl {0}\n    .p2align 4\n{0}:\n{jump}\n__ar_py_lazy_{i}:\n{lazy}", imp.symbol);
    }
    asm.push_str(
        "    .p2align 4
    .def __ar_py_lazy_common
    .scl 3
    .type 32
    .endef
    .seh_proc __ar_py_lazy_common
__ar_py_lazy_common:
",
    );
    if arch == "aarch64" {
        let (save, restore) = (py_elf::aarch64_args("stp"), py_elf::aarch64_args("ldp"));
        let _ = write!(
            asm,
            "    stp x29, x30, [sp, #-224]!
    .seh_save_fplr_x 224
    mov x29, sp
    .seh_set_fp
    .seh_endprologue
{save}    mov x0, x17
    bl {{lazy}}
{restore}    .seh_startepilogue
    ldp x29, x30, [sp], #224
    .seh_save_fplr_x 224
    .seh_endepilogue
    ldr x16, [x17]
    br x16
    .seh_endproc
"
        );
        return asm;
    }
    // 入口で rsp ≡ 8 (mod 16)。5 回積んで 0、96 バイト（呼び出しの影の領域 32 + xmm 4 本 64）引いても 0 のまま。
    asm.push_str(
        "    push rcx
    .seh_pushreg rcx
    push rdx
    .seh_pushreg rdx
    push r8
    .seh_pushreg r8
    push r9
    .seh_pushreg r9
    push rax
    .seh_pushreg rax
    sub rsp, 96
    .seh_stackalloc 96
    movdqu xmmword ptr [rsp + 32], xmm0
    movdqu xmmword ptr [rsp + 48], xmm1
    movdqu xmmword ptr [rsp + 64], xmm2
    movdqu xmmword ptr [rsp + 80], xmm3
    .seh_endprologue
    mov rcx, rax
    call {lazy}
    movdqu xmm0, xmmword ptr [rsp + 32]
    movdqu xmm1, xmmword ptr [rsp + 48]
    movdqu xmm2, xmmword ptr [rsp + 64]
    movdqu xmm3, xmmword ptr [rsp + 80]
    add rsp, 96
    pop rax
    pop r9
    pop r8
    pop rdx
    pop rcx
    jmp qword ptr [rax]
    .seh_endproc
",
    );
    asm
}

/// `dll.rs` が取り込む Rust のソース（名前の表・定数・入口のアセンブリ）。
fn slots_source(python: &LazyPython) -> String {
    let LazyPython { lib, dll, names, funcs, asm, consts, .. } = python;
    let mut src = String::new();
    let _ = writeln!(src, "// build.rs が '{}' から作った（手で直さない）。", lib.display());
    let _ = writeln!(src, "pub(super) const PY_DLL: &str = {dll:?};");
    let _ = writeln!(src, "/// スロットの数（関数が先の {funcs} 個、データが後の {} 個）。", names.len() - funcs);
    let _ = writeln!(src, "pub(super) const PY_SLOTS: usize = {};", names.len());
    let _ = writeln!(src, "pub(super) const PY_FUNCS: usize = {funcs};");
    src.push_str(consts);
    let _ = writeln!(src, "/// DLL から引く名前（スロットと同じ順）。");
    let _ = writeln!(src, "pub(super) static PY_NAMES: [&::core::ffi::CStr; PY_SLOTS] = [");
    for name in names {
        let _ = writeln!(src, "    c{name:?},");
    }
    src.push_str("];\n");
    // `__ar_py_lazy_load` は名前でなく `sym` で引く: `#[no_mangle]` にすると、付属 DLL（cdylib）が公開してしまう（3-3）
    let _ = writeln!(src, "::core::arch::global_asm!({asm:?}, lazy = sym __ar_py_lazy_load);");
    src
}
