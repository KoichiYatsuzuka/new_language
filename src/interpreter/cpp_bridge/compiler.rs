// compiler.rs — Compile the generated Rust wrapper, drive MSVC for the C++ shim (Linux / macOS: `posix_shim`),
// and orchestrate the full tl_{stem}.dll build pipeline.
//
// Public API:
//   compile_wrapper   — compile a Rust cdylib source string → raw DLL bytes
//   compile_tl_dll    — full pipeline: parse → shim → wrapper → tl_XXX.dll
//   find_msvc_vcvarsall — locate vcvarsall.bat
//   gen_cpp_shim_source — generate the MSVC C++ shim source
//   MsvcPaths         — paths to the MSVC toolchain

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::codegen::gen_dll_wrapper;
use crate::cpp_header::CppBuildConfig;
use crate::cpp_header::types::{CStructDef, CFnSig, CType};

// ── Compiler constants ────────────────────────────────────────────────────────

const TMP_RS_NAME: &str = "_tl_cpp_bridge.rs";
const TMP_DLL_STEM: &str = "_tl_cpp_bridge";
const RUSTC_EDITION: &str = "2021";
const RUSTC_OPT_LEVEL: &str = "2";
const HV_DLL_PREFIX: &str = "ar_";
const TL_SYMS_EXT: &str = "syms";
const TL_SHIM_SUFFIX: &str = "_shim";
const MAX_COMPILE_PASSES: usize = 5;
/// `.syms` の 1 行目に書く恒久キャッシュの刻印の接頭辞（`cache_stamp`）。
const SYMS_STAMP_PREFIX: &str = "#stamp ";
/// 名前空間の無い関数のシムの名前の頭（`gen_cpp_shim_source`）。
pub(super) const SHIM_NAME_PREFIX: &str = "ar_shim_";

// ── MSVC toolchain ────────────────────────────────────────────────────────────

/// MSVC ツールチェーンへのパス。
pub struct MsvcPaths {
    pub vcvarsall: PathBuf,
}

/// Built-in Visual Studio installation candidates searched when no explicit
/// `msvc` path is given in `ar_config.json`.
const MSVC_CANDIDATES: &[&str] = &[
    r"C:\Program Files\Microsoft Visual Studio\2022\Enterprise\VC\Auxiliary\Build\vcvarsall.bat",
    r"C:\Program Files\Microsoft Visual Studio\2022\Professional\VC\Auxiliary\Build\vcvarsall.bat",
    r"C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvarsall.bat",
    r"C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvarsall.bat",
    r"C:\Program Files (x86)\Microsoft Visual Studio\2019\Enterprise\VC\Auxiliary\Build\vcvarsall.bat",
    r"C:\Program Files (x86)\Microsoft Visual Studio\2019\Professional\VC\Auxiliary\Build\vcvarsall.bat",
    r"C:\Program Files (x86)\Microsoft Visual Studio\2019\Community\VC\Auxiliary\Build\vcvarsall.bat",
    r"C:\Program Files (x86)\Microsoft Visual Studio\2017\Enterprise\VC\Auxiliary\Build\vcvarsall.bat",
    r"C:\Program Files (x86)\Microsoft Visual Studio\2017\Professional\VC\Auxiliary\Build\vcvarsall.bat",
    r"C:\Program Files (x86)\Microsoft Visual Studio\2017\Community\VC\Auxiliary\Build\vcvarsall.bat",
];

/// `vcvarsall.bat` を検索する。
/// `extra_paths`（`ar_config.json` の `msvc_search_paths`）、組み込みの `MSVC_CANDIDATES`、Visual Studio のインストーラーへの問い合わせ
/// （[`installed_msvc`]・新しい版と、既定でない場所）の順に探す。
/// インストールが見つからない場合は `None` を返す。
pub fn find_msvc_vcvarsall(extra_paths: &[String]) -> Option<MsvcPaths> {
    for p in extra_paths {
        if Path::new(p).exists() {
            return Some(MsvcPaths {
                vcvarsall: PathBuf::from(p),
            });
        }
    }
    for path in MSVC_CANDIDATES {
        if Path::new(path).exists() {
            return Some(MsvcPaths {
                vcvarsall: PathBuf::from(path),
            });
        }
    }
    installed_msvc().map(|vcvarsall| MsvcPaths { vcvarsall })
}

/// Visual Studio のインストーラーが置く `vswhere.exe` に尋ねた、いちばん新しい版の `vcvarsall.bat`。
fn installed_msvc() -> Option<PathBuf> {
    let root = std::env::var_os("ProgramFiles(x86)").unwrap_or_else(|| r"C:\Program Files (x86)".into());
    let out = Command::new(Path::new(&root).join(r"Microsoft Visual Studio\Installer\vswhere.exe"))
        .args(["-latest", "-prerelease", "-products", "*", "-find", r"VC\Auxiliary\Build\vcvarsall.bat", "-utf8"])
        .output()
        .ok()?;
    let path = PathBuf::from(String::from_utf8(out.stdout).ok()?.lines().next()?.trim());
    path.is_file().then_some(path)
}

// ── Rust wrapper compiler ─────────────────────────────────────────────────────

/// `rust_src` を cdylib としてコンパイルし、生の DLL バイト列を返す。
/// `extra_link_dirs` は `-L` フラグとして渡される（`cpp-lib` がスタティックライブラリを探すために使用）。
pub fn compile_wrapper(rust_src: &str, extra_link_dirs: &[PathBuf]) -> Result<Vec<u8>, String> {
    // ⚠ このプロセスだけの作業ディレクトリでビルドする。rustc は出力の隣に中間のオブジェクトも置くので、固定の名前の
    //   ファイルを一時ディレクトリの直下に置くと、同時に走る arrow.exe どうしがリンクで取り合って落ちた
    //   （`LNK1104` / `couldn't read _tl_cpp_bridge.rs`・gate_speed_plan.md 2-1）。
    let tmp_dir = crate::partial_compiler::private_temp_dir("ar_cpp_bridge")
        .map_err(|e| format!("CppImport: cannot create a temp dir: {e}"))?;
    let result = compile_wrapper_in(&tmp_dir, rust_src, extra_link_dirs);
    // 読み込む前のバイト列を返すので、作業ディレクトリは丸ごと消せる
    let _ = std::fs::remove_dir_all(&tmp_dir);
    result
}

fn compile_wrapper_in(tmp_dir: &Path, rust_src: &str, extra_link_dirs: &[PathBuf]) -> Result<Vec<u8>, String> {
    let rs_path = tmp_dir.join(TMP_RS_NAME);
    let ext = crate::partial_compiler::native_lib_ext();
    let dll_path = tmp_dir.join(format!("{TMP_DLL_STEM}.{ext}"));

    std::fs::write(&rs_path, rust_src)
        .map_err(|e| format!("CppImport: cannot write wrapper source: {e}"))?;

    let mut cmd = Command::new("rustc");
    cmd.args([
        "--edition",
        RUSTC_EDITION,
        "--crate-type",
        "cdylib",
        "-C",
        &format!("opt-level={RUSTC_OPT_LEVEL}"),
    ]);
    for dir in extra_link_dirs {
        cmd.arg("-L").arg(dir);
    }
    // On non-Windows, ensure libdl is linked for dlopen/dlsym
    #[cfg(not(windows))]
    cmd.args(["-l", "dl"]);

    cmd.arg("-o").arg(&dll_path).arg(&rs_path);

    let output = cmd.output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "rustc not found in PATH (required for import[cpp-dll] / import[cpp-lib])".to_string()
        } else {
            format!("cannot run rustc: {e}")
        }
    })?;

    let _ = std::fs::remove_file(&rs_path);

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("rustc failed compiling cpp bridge:\n{stderr}"));
    }

    let dll_bytes = std::fs::read(&dll_path)
        .map_err(|e| format!("CppImport: cannot read compiled wrapper: {e}"))?;
    let _ = std::fs::remove_file(&dll_path);

    Ok(dll_bytes)
}

// ── MSVC C++ shim generator ───────────────────────────────────────────────────

/// MSVC シム C++ ソースを生成する。
/// 各関数の名前空間には `CFnSig::namespace` を使用する（実際には全 DxLib 関数が同一名前空間）。
/// `win32_lean_and_mean` が `true` の場合、Windows ヘッダのインクルード前に `#define WIN32_LEAN_AND_MEAN` を出力する。
pub fn gen_cpp_shim_source(
    sigs: &[CFnSig],
    header_name: &str,
    precompile_macros: &[String],
    win32_lean_and_mean: bool,
) -> String {
    let mut src = String::new();
    let windows = crate::cpp_header::target_os().is_windows();

    if windows && win32_lean_and_mean {
        src.push_str("#define WIN32_LEAN_AND_MEAN\n");
    }
    for m in precompile_macros {
        src.push_str(&format!("#define {m}\n"));
    }
    // `NULL`・`size_t`・`int64_t` を、それを取り込まずに使うヘッダのために先に取り込む（Windows では windows.h が持つ）
    src.push_str(if windows { "#include <windows.h>\n" } else { "#include <stddef.h>\n#include <stdint.h>\n" });
    src.push_str(&format!("#include \"{header_name}\"\n\n"));
    src.push_str("extern \"C\" {\n\n");

    for sig in sigs {
        let ret_c = sig.ret.c_type_str();

        let params: Vec<String> = sig
            .params
            .iter()
            .enumerate()
            .map(|(i, (name, ct))| {
                let n = if name.is_empty() {
                    format!("p{i}")
                } else {
                    name.clone()
                };
                format!("{} {n}", ct.c_type_str())
            })
            .collect();
        let params_str = if params.is_empty() {
            "void".to_string()
        } else {
            params.join(", ")
        };

        let args: Vec<String> = sig
            .params
            .iter()
            .enumerate()
            .map(|(i, (name, ct))| {
                let n = if name.is_empty() {
                    format!("p{i}")
                } else {
                    name.clone()
                };
                match ct {
                    // Cast away const on char pointers so the call compiles whether the header says
                    // `const char*` or `char*` (TCHAR*). Only `const char*` parameters reach the shim
                    // today: `char*` output buffers and `wchar_t*` are unsupported (1-2).
                    CType::CharPtr { wide: false, .. } => format!("(char*){n}"),
                    CType::CharPtr { wide: true, .. } => format!("(wchar_t*){n}"),
                    // Opaque struct pointer: shim param is void*; cast to real type at the call site.
                    CType::OpaqueStructPtr { type_name, mutable } => {
                        if *mutable {
                            format!("({}*){n}", type_name)
                        } else {
                            format!("(const {}*){n}", type_name)
                        }
                    }
                    // By-value struct: the shim takes it by value too, so pass it straight through (1-3).
                    CType::ByValueStruct { .. } => n,
                    // Function pointer: pass opaque void* as-is (cast to fn ptr type at C++ level).
                    CType::FnPtr => n,
                    _ => n,
                }
            })
            .collect();
        let args_str = args.join(", ");

        // Use per-function namespace from CFnSig
        let callee = match sig.namespace.as_deref() {
            Some(ns) => format!("{ns}::{}({})", sig.name, args_str),
            None => format!("{}({})", sig.name, args_str),
        };

        // Undefine Windows macros that might shadow the function name
        src.push_str(&format!("#undef {}\n", sig.name));

        // Wrapper name and export mechanism.
        //
        // Namespaced functions (DxLib-style): the real function lives in a C++
        // namespace, so a global-scope extern "C" wrapper with the same name does
        // not collide — plain `__declspec(dllexport)` works.
        //
        // Namespace-less functions (plain C headers, `extern "C" int f(V3*);`):
        // the header already declares `f` at global scope with C linkage. Defining
        // an extern "C" wrapper `f(void*)` alongside it is an illegal overload
        // (C2733), and defining it with identical parameter types would shadow the
        // library symbol and recurse into itself. Instead, define the wrapper under
        // a unique internal name and export it under the real name via the linker
        // (`/EXPORT:f=ar_shim_f` — extern "C" symbols are undecorated on x64).
        // On Linux / macOS every function is exported under the name it is defined with, and the relay looks up
        // `ar_shim_f` first (`posix_shim`).
        let (def_name, dllexport, export_pragma) = if sig.namespace.is_some() {
            (sig.name.clone(), if windows { "__declspec(dllexport) " } else { "" }, None)
        } else if !windows {
            (format!("{SHIM_NAME_PREFIX}{}", sig.name), "", None)
        } else {
            let shim_name = format!("{SHIM_NAME_PREFIX}{}", sig.name);
            let pragma = format!(
                "#pragma comment(linker, \"/EXPORT:{}={shim_name}\")\n",
                sig.name
            );
            (shim_name, "", Some(pragma))
        };

        if sig.ret == CType::Void {
            src.push_str(&format!(
                "{dllexport}{ret_c} {def_name}({params_str}) {{ {callee}; }}\n"
            ));
        } else if matches!(&sig.ret, CType::ByValueStruct { .. } | CType::PtrProtocol { by_pointer: false, .. }) {
            // By-value struct return: return it by value, like the real function (1-3).
            // ⚠ It used to be written into a per-function static buffer whose address was returned
            //   (not thread-safe, and a different calling convention from the real function).
            src.push_str(&format!(
                "{dllexport}{ret_c} {def_name}({params_str}) {{ return {callee}; }}\n"
            ));
        } else {
            src.push_str(&format!(
                "{dllexport}{ret_c} {def_name}({params_str}) {{ return ({ret_c}){callee}; }}\n"
            ));
        }
        if let Some(pragma) = export_pragma {
            src.push_str(&pragma);
        }
    }

    src.push_str("\n} // extern \"C\"\n");
    src
}

// ── Full build pipeline ───────────────────────────────────────────────────────

/// `header_path` の隣に `tl_{stem}.dll` を生成する。
/// 手順: (1) 既存 DLL があれば即座に返す (2) MSVC を検索 (3) C++ シム DLL をコンパイル (4) Rust ラッパーを DLL に変換。
/// 生成後は削除しない限り再ビルドしない。
pub fn compile_tl_dll(
    header_path: &Path,
    sigs: &[CFnSig],
    struct_defs: &[CStructDef],
    config: &CppBuildConfig,
) -> Result<(PathBuf, Vec<CFnSig>), String> {
    let header_abs =
        std::fs::canonicalize(header_path).unwrap_or_else(|_| header_path.to_path_buf());
    let header_dir = header_abs.parent().unwrap_or(Path::new("."));
    let stem = header_abs
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("lib");
    let ext = crate::partial_compiler::native_lib_ext();

    let dll_path = header_dir.join(format!("{HV_DLL_PREFIX}{stem}.{ext}"));
    let shim_path = header_dir.join(format!("{HV_DLL_PREFIX}{stem}{TL_SHIM_SUFFIX}.{ext}"));
    // 同じフォルダを 2 つの OS で使っても、互いの一覧を書き換えないように、Windows 以外は名前を分ける（`ar_lib.so.syms`）
    let syms_name = if cfg!(windows) { format!("{HV_DLL_PREFIX}{stem}") } else { format!("{HV_DLL_PREFIX}{stem}.{ext}") };
    let syms_path = header_dir.join(format!("{syms_name}.{TL_SYMS_EXT}"));

    // Deduplicate by name: extern "C" cannot have overloaded functions.
    // Keep first occurrence of each name.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    // 今の Arrow から正しく呼べない関数（`CFnSig::unsupported_reason`）はシムにも中継 DLL にも入れない。
    // 型スタブ側は同じ判定で呼び出しを静的エラーにする（1-2）。⚠ 以前は入れていて、シムのコンパイル失敗
    // （`wchar_t*` など）の再試行で黙って落ちるか、生成されても値が壊れていた。
    let mut effective_sigs: Vec<CFnSig> = sigs
        .iter()
        .filter(|s| seen.insert(s.name.clone()))
        .filter(|s| s.unsupported_reason(struct_defs).is_none())
        .cloned()
        .collect();

    let header_name = header_abs
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("header.h");
    // 中継 DLL はシムを**ファイル名だけ**で指し、自分と同じディレクトリから読む（生成ローダーの `resolve`）。
    // ⚠ 以前は絶対パスを埋め込んでいたので、生成物を別のチェックアウトへ持っていくと元の場所のシムを読んでいた。
    let shim_name = format!("{HV_DLL_PREFIX}{stem}{TL_SHIM_SUFFIX}.{ext}");

    // Permanent cache: reuse the wrapper DLL only while its stamp matches what we would generate now
    // (ffi_value_exchange_plan.md 1-5). A stale DLL (generator, header or config changed) is rebuilt.
    let stamp = cache_stamp(&effective_sigs, struct_defs, header_name, &shim_name, config);
    if dll_path.exists() {
        match read_syms_file(&syms_path, sigs) {
            Some((Some(saved), effective)) if saved == stamp => {
                eprintln!("CppBridge: loading '{}' (permanent)", dll_path.display());
                return Ok((dll_path, effective));
            }
            _ => eprintln!(
                "CppBridge: '{}' is stale (generator, header or build config changed), rebuilding",
                dll_path.display()
            ),
        }
    }

    let compiler = ShimCompiler::find(config)?;

    // Iterative compile: on C/LNK errors, extract offending function names, remove
    // them, and retry. Repeats up to MAX_COMPILE_PASSES times.
    for pass in 0..MAX_COMPILE_PASSES {
        let shim_src = gen_cpp_shim_source(
            &effective_sigs,
            header_name,
            &config.precompile_macros,
            config.win32_lean_and_mean,
        );
        match compiler.compile(&shim_src, &header_abs, &shim_path, config) {
            Ok(()) => break,
            Err(err_msg) => {
                let quoted = compiler.bad_fn_names(&err_msg, &shim_src);
                let removed = failed_fn_names(&quoted, &effective_sigs);
                // 外せる関数が無い（エラーが型や名前空間についてのもの）なら、再試行しても同じ所で落ちる
                if removed.is_empty() || pass == MAX_COMPILE_PASSES - 1 {
                    return Err(err_msg);
                }
                effective_sigs.retain(|s| !removed.contains(&s.name));
                eprintln!(
                    "CppBridge: pass {}: removed {} incompatible fn(s) ({}), retrying",
                    pass + 1,
                    removed.len(),
                    removed.join(", ")
                );
            }
        }
    }

    // Generate Rust wrapper source that loads the shim (next to the wrapper) at runtime.
    let wrapper_src = gen_dll_wrapper(&shim_name, &effective_sigs, struct_defs);

    // Compile Rust wrapper → tl_{stem}.dll
    let wrapper_bytes = compile_wrapper(&wrapper_src, &[])?;
    std::fs::write(&dll_path, &wrapper_bytes)
        .map_err(|e| format!("CppBridge: cannot write '{}': {e}", dll_path.display()))?;

    // Save the stamp and the effective function list so future cache hits know what was compiled.
    let names: Vec<&str> = effective_sigs.iter().map(|s| s.name.as_str()).collect();
    let syms = format!("{SYMS_STAMP_PREFIX}{stamp}\n{}", names.join("\n"));
    std::fs::write(&syms_path, syms)
        .map_err(|e| format!("CppBridge: cannot write '{}': {e}", syms_path.display()))?;

    eprintln!("CppBridge: generated '{}'", dll_path.display());
    Ok((dll_path, effective_sigs))
}

/// シムを作るコンパイラ。
enum ShimCompiler {
    Msvc(MsvcPaths),
    /// Linux / macOS（`posix_shim`）
    Cxx(PathBuf),
}

impl ShimCompiler {
    fn find(config: &CppBuildConfig) -> Result<Self, String> {
        if !cfg!(windows) {
            return super::posix_shim::find_cxx(config).map(Self::Cxx);
        }
        if let Some(p) = &config.msvc {
            if !p.exists() {
                return Err(format!("CppBridge: msvc path '{}' not found (check ar_config.json)", p.display()));
            }
            return Ok(Self::Msvc(MsvcPaths { vcvarsall: p.clone() }));
        }
        find_msvc_vcvarsall(&config.msvc_search_paths).map(Self::Msvc).ok_or_else(|| {
            "CppBridge: MSVC not found.\n\
             Install Visual Studio 2017 or later (C++ tools), or add its path to ar_config.json:\n\
             {\"cpp\": {\"msvc_search_paths\": [\"C:/path/to/vcvarsall.bat\"]}}"
                .to_string()
        })
    }

    fn compile(&self, cpp_src: &str, header: &Path, out: &Path, config: &CppBuildConfig) -> Result<(), String> {
        match self {
            Self::Msvc(msvc) => compile_msvc_shim(cpp_src, msvc, header, out, config),
            Self::Cxx(cxx) => {
                let dir = header.parent().unwrap_or(Path::new("."));
                super::posix_shim::compile_shim(cxx, cpp_src, header, &libs_beside_header(dir, header, "a", config), out, config)
            }
        }
    }

    fn bad_fn_names(&self, err: &str, cpp_src: &str) -> std::collections::HashSet<String> {
        match self {
            Self::Msvc(_) => super::super::msvc_errors::extract_bad_fn_names(err),
            Self::Cxx(_) => super::posix_shim::bad_fn_names(err, cpp_src),
        }
    }
}

/// シムのコンパイルエラーから集めた名前（`extract_bad_fn_names`）のうち、シムに入れた関数の名前だけを返す（並びはシムの順）。
///
/// ⚠ MSVC のエラー行は引用符で型名（`HWND`）や名前空間（`DxLib`）も挙げるので、集めた名前は関数名とは限らない
/// （ffi_value_exchange_plan.md 7-29）。以前は集めた名前をそのまま「外した関数」としてログに出していた（外した数と
/// 名前の数が合わない）。関数と同じ名前の型（C の `struct stat` と `stat()`）が挙がればその関数も外れるが、
/// 外れた関数は呼ぶと理由つきのエラーになる（`load_cpp_wrapper_dll` の `unavailable`・7-28）ので黙っては消えない。
fn failed_fn_names(quoted: &std::collections::HashSet<String>, sigs: &[CFnSig]) -> Vec<String> {
    sigs.iter().filter(|s| quoted.contains(&s.name)).map(|s| s.name.clone()).collect()
}

/// 恒久キャッシュの刻印（ffi_value_exchange_plan.md 1-5）。シムと中継 DLL の**生成ソース**と、
/// ビルドに効く設定から計算する。ヘッダの関数・構造体、ラッパーの生成内容、設定のどれが変わっても値が変わる。
///
/// - 生成物の置き場所には依存しない（ヘッダもシムもファイル名で入る）。別のチェックアウトでも同じ値になる
/// - ⚠ 実装ライブラリ（`.lib`）の中身は含めない。ライブラリだけを作り直したときは生成物（`ar_*`）を消すこと
/// - ハッシュは FNV-1a 64（`exec/mod.rs` の `simple_hash` と同じ）。Rust の版で値が変わらないものを使う
fn cache_stamp(
    sigs: &[CFnSig],
    struct_defs: &[CStructDef],
    header_name: &str,
    shim_name: &str,
    config: &CppBuildConfig,
) -> String {
    let shim_src = gen_cpp_shim_source(
        sigs,
        header_name,
        &config.precompile_macros,
        config.win32_lean_and_mean,
    );
    let wrapper_src = gen_dll_wrapper(shim_name, sigs, struct_defs);
    let cfg = format!(
        "{}|{:?}|{:?}|{:?}|{:?}",
        config.target_arch,
        config.cl_extra_flags,
        config.link_extra_flags,
        config.system_libs,
        config.lib_patterns
    );
    let cfg = if cfg!(windows) { cfg } else { format!("{cfg}|{}|{:?}|{:?}", std::env::consts::ARCH, config.cxx, config.cxx_flags) };
    let mut h: u64 = 0xcbf29ce484222325;
    for b in shim_src.bytes().chain(wrapper_src.bytes()).chain(cfg.bytes()) {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// `.syms` コンパニオンファイルを読み込み、`(刻印, コンパイル済みの all_sigs のサブセット)` を返す。
/// ファイルが無ければ `None`。1 行目が刻印でない（1-5 より前の）ファイルは刻印が `None`（作り直しになる）。
fn read_syms_file(syms_path: &Path, all_sigs: &[CFnSig]) -> Option<(Option<String>, Vec<CFnSig>)> {
    let text = std::fs::read_to_string(syms_path).ok()?;
    let mut lines = text.lines().peekable();
    let stamp = match lines.peek() {
        Some(first) if first.starts_with(SYMS_STAMP_PREFIX) => {
            let s = first[SYMS_STAMP_PREFIX.len()..].trim().to_string();
            lines.next();
            Some(s)
        }
        _ => None,
    };
    let allowed: std::collections::HashSet<&str> = lines.collect();
    let effective = all_sigs
        .iter()
        .filter(|s| allowed.contains(s.name.as_str()))
        .cloned()
        .collect();
    Some((stamp, effective))
}

// ── MSVC shim compiler ────────────────────────────────────────────────────────

/// `cpp_src` を MSVC `cl.exe` を使って `out_dll` に DLL としてコンパイルする。
/// ライブラリは `header_path` と同じディレクトリから `config.lib_patterns` に従って選択される（同名で複数存在する場合は最も具体的なパターンが優先）。
/// `config.system_libs` は SDK / Windows システムライブラリを提供し、アーキテクチャは `config.target_arch`、追加フラグは `config.cl_extra_flags` / `config.link_extra_flags` から取得する。
fn compile_msvc_shim(
    cpp_src: &str,
    msvc: &MsvcPaths,
    header_path: &Path,
    out_dll: &Path,
    config: &CppBuildConfig,
) -> Result<(), String> {
    // If shim already exists and source is unchanged, skip recompilation.
    // 前に作ったシムのソースの記録（`%TEMP%\ar_build_<stem>\shim.cpp`）。読めなければ作り直す（記録が無いのと同じ）。
    let stem = out_dll
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("shim");
    let record_dir = std::env::temp_dir().join(format!("ar_build_{stem}"));
    let record_file = record_dir.join("shim.cpp");
    let prev_src = std::fs::read_to_string(&record_file).unwrap_or_default();
    if out_dll.exists() && prev_src == cpp_src {
        eprintln!(
            "CppShim: shim source unchanged, reusing '{}'",
            out_dll.display()
        );
        return Ok(());
    }

    // ⚠ ビルド（`shim.cpp`・`build.bat`・cl.exe の `.obj`）はこのプロセスだけの作業ディレクトリで行う（known_bugs.md #19・
    //   中継の `compile_wrapper` と同じ `private_temp_dir`）。以前は記録と同じ `ar_build_<stem>` で行い、同じヘッダのシムを
    //   同時に作る 2 つのプロセスが互いの `shim.cpp` / `build.bat` を書き換えた。記録もビルドの前に書いていたので、ビルドに
    //   失敗すると次の回は新しいソースと合わない前のシムを「変わっていない」として使っていた。記録は成功した後に書く。
    let temp_dir = crate::partial_compiler::private_temp_dir("ar_cpp_shim")
        .map_err(|e| format!("CppShim: cannot create a temp dir: {e}"))?;
    let result = compile_msvc_shim_in(&temp_dir, cpp_src, msvc, header_path, out_dll, config);
    // 出力（`out_dll`）は作業ディレクトリの外に書くので、作業ディレクトリは丸ごと消せる
    let _ = std::fs::remove_dir_all(&temp_dir);
    result?;
    // 記録は省くためのフラグでしかないので、書けなくても（別のプロセスが同時に書いている）エラーにしない（次の回が作り直すだけ）
    if std::fs::create_dir_all(&record_dir).is_ok() {
        let _ = std::fs::write(&record_file, cpp_src);
    }
    Ok(())
}

fn compile_msvc_shim_in(
    temp_dir: &Path,
    cpp_src: &str,
    msvc: &MsvcPaths,
    header_path: &Path,
    out_dll: &Path,
    config: &CppBuildConfig,
) -> Result<(), String> {
    let cpp_file = temp_dir.join("shim.cpp");
    std::fs::write(&cpp_file, cpp_src)
        .map_err(|e| format!("CppShim: cannot write shim.cpp: {e}"))?;

    // Absolute header/lib directory (bat runs from temp_dir).
    // canonicalize() on Windows produces \\?\ UNC paths that cl.exe does not
    // accept for /I or /LIBPATH — strip that prefix to get a plain absolute path.
    let lib_dir = header_path.parent().unwrap_or(Path::new("."));
    let lib_dir_abs = std::fs::canonicalize(lib_dir).unwrap_or_else(|_| lib_dir.to_path_buf());
    let libdir_str = strip_unc_prefix(&lib_dir_abs);

    let mut final_libs = libs_beside_header(&lib_dir_abs, header_path, "lib", config);
    // Append system libs from config (defaults to DEFAULT_SYSTEM_LIBS)
    for syslib in &config.system_libs {
        final_libs.push(syslib.clone());
    }
    let libs_str = final_libs.join(" ");

    let vcvarsall_str = strip_unc_prefix(&msvc.vcvarsall);
    let cpp_str = strip_unc_prefix(&cpp_file);
    let dll_str = strip_unc_prefix(out_dll);
    let bat_file = temp_dir.join("build.bat");

    let extra_cl = config.cl_extra_flags.join(" ");
    let extra_link = config.link_extra_flags.join(" ");
    let arch = &config.target_arch;

    let bat = format!(
        "@echo off\r\n\
         call \"{vcvarsall_str}\" {arch}\r\n\
         cl.exe /nologo /LD /MD /W3 {extra_cl} \
             /I \"{libdir_str}\" \
             /Fe\"{dll_str}\" \
             \"{cpp_str}\" \
             {libs_str} \
             /link /LIBPATH:\"{libdir_str}\" /SUBSYSTEM:WINDOWS /NODEFAULTLIB:LIBCMT {extra_link}\r\n\
         exit /b %ERRORLEVEL%\r\n"
    );
    std::fs::write(&bat_file, to_acp_bytes(&bat))
        .map_err(|e| format!("CppShim: cannot write build.bat: {e}"))?;

    eprintln!("CppShim: compiling '{}' with MSVC …", out_dll.display());

    let output = Command::new("cmd")
        .args(["/c", bat_file.to_str().unwrap_or("build.bat")])
        .current_dir(temp_dir)
        .output()
        .map_err(|e| format!("CppShim: cannot run cmd.exe: {e}"))?;

    if !output.status.success() || !out_dll.exists() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!("CppShim: cl.exe failed:\n{stdout}{stderr}"));
    }

    eprintln!("CppShim: produced '{}'", out_dll.display());
    Ok(())
}

// ── Utilities ─────────────────────────────────────────────────────────────────

/// `dir`（ヘッダのディレクトリ）の静的ライブラリ（拡張子 `ext`）のうち、`config.lib_patterns` に合うもののファイル名。デバッグ版と、別のライブラリの
/// 変種は除き、同じ名前で複数あれば最も優先度の高いパターンのものだけにする。
fn libs_beside_header(dir: &Path, header_path: &Path, ext: &str, config: &CppBuildConfig) -> Vec<String> {
    let header_stem = header_path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_lowercase();
    let patterns: Vec<String> = config.lib_patterns.iter().map(|p| p.to_lowercase()).collect();
    let mut names: Vec<String> = Vec::new();
    // 読めないディレクトリはライブラリが無いのと同じ（足りない関数はリンカーが言う）
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let lower = name.to_lowercase();
        // Skip debug builds (e.g. DxLib_d.lib, DxLib_x64_d.lib)
        if path.extension().and_then(|e| e.to_str()) != Some(ext) || lower.contains("_d.") {
            continue;
        }
        // Accept only files whose name ends with a configured pattern.
        // Skip variants from a different library family: e.g. exclude DxLibW_x64.lib when the header stem is
        // DxLib. Strip any matching pattern suffix to get the base name (without `lib` of `libfoo.a`); if it
        // starts with the header stem but is longer, it's another family.
        let mut bases = patterns.iter().filter_map(|pat| lower.strip_suffix(pat.as_str())).peekable();
        let other_family = |base: &str| {
            let base = if ext == "a" { base.strip_prefix("lib").unwrap_or(base) } else { base };
            base.starts_with(&header_stem) && base.len() > header_stem.len()
        };
        if bases.peek().is_none() || bases.any(other_family) {
            continue;
        }
        names.push(name.to_string());
    }
    // `read_dir` の並びはファイルシステムしだいなので、決まった並びにする
    names.sort();
    // Prefer versioned/specific patterns over generic ones for the same base name.
    dedup_by_pattern_priority(names, &patterns)
}


/// 同じベース名を持つライブラリのうち、最高優先度（`patterns` の最小インデックス）のパターンに一致するものだけを残す。どのパターンにも一致しないライブラリはそのまま保持する。
fn dedup_by_pattern_priority(libs: Vec<String>, patterns: &[String]) -> Vec<String> {
    if patterns.len() <= 1 {
        return libs;
    }

    // For each lib find (priority_index, base_name)
    let match_info = |name: &str| -> Option<(usize, String)> {
        let lower = name.to_lowercase();
        patterns
            .iter()
            .enumerate()
            .find(|(_, pat)| lower.ends_with(pat.as_str()))
            .map(|(i, pat)| (i, lower[..lower.len() - pat.len()].to_string()))
    };

    // Best (lowest index) priority per base name
    let mut best: HashMap<String, usize> = HashMap::new();
    for lib in &libs {
        if let Some((pri, base)) = match_info(lib) {
            let entry = best.entry(base).or_insert(usize::MAX);
            if pri < *entry {
                *entry = pri;
            }
        }
    }

    libs.into_iter()
        .filter(|lib| match match_info(lib) {
            Some((pri, base)) => best.get(&base).is_none_or(|&best_pri| pri <= best_pri),
            None => true,
        })
        .collect()
}

/// `std::fs::canonicalize` が付加する Windows 拡張パスプレフィックス `\\?\` を除去する。
/// `cl.exe` は `/I` や `/LIBPATH` フラグでこのプレフィックスを受け付けないため必要。
pub(crate) fn strip_unc_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

/// UTF-8 文字列をシステムの ANSI コードページバイト列に変換する。
/// 日本語 Windows では ANSI コードページは Shift-JIS（932）であり、.bat ファイルをこのエンコーディングで書き込むことで
/// cmd.exe が非 ASCII ディレクトリパス（DxLib インストールパス中の日本語文字など）を正しく解釈できる。
fn to_acp_bytes(s: &str) -> Vec<u8> {
    #[cfg(windows)]
    {
        extern "system" {
            fn WideCharToMultiByte(
                code_page: u32,
                flags: u32,
                wide_str: *const u16,
                wide_chars: i32,
                mb_str: *mut u8,
                mb_chars: i32,
                default_char: *const u8,
                used_default: *mut i32,
            ) -> i32;
        }
        let wide: Vec<u16> = s.encode_utf16().collect();
        let needed = unsafe {
            WideCharToMultiByte(
                0,
                0,
                wide.as_ptr(),
                wide.len() as i32,
                std::ptr::null_mut(),
                0,
                std::ptr::null(),
                std::ptr::null_mut(),
            )
        };
        if needed > 0 {
            let mut buf = vec![0u8; needed as usize];
            unsafe {
                WideCharToMultiByte(
                    0,
                    0,
                    wide.as_ptr(),
                    wide.len() as i32,
                    buf.as_mut_ptr(),
                    needed,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                );
            }
            return buf;
        }
    }
    s.as_bytes().to_vec()
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod shim_tests;
