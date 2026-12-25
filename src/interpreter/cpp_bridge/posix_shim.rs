// posix_shim.rs — `import[cpp-lib]` のシムを、Linux / macOS の C++ コンパイラ（clang / GCC）で作る（full_compile_plan.md 7-7）。
//
// Windows（`compile_msvc_shim`）と同じ役割: 生成したシムのソース（`gen_cpp_shim_source`）を、ヘッダの隣の静的ライブラリ（`lib*.a`）とリンクして
// 1 つの共有ライブラリにする。中継コード（`gen_dll_wrapper`）がそれを読み込む。
//
// ⚠ 名前空間の無い関数 `f` のシムは `ar_shim_f`。Windows ではリンカーの指定（`/EXPORT:f=ar_shim_f`）で `f` として公開するが、ELF と Mach-O では
//   同じ名前がライブラリの側にあり重なるので、`ar_shim_f` のまま公開し、中継コードがその名前を先に引く（`PLATFORM_LOADER_POSIX`）。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::cpp_header::CppBuildConfig;

/// 設定に書いていないときに、この順に探す C++ コンパイラ。
const CXX_CANDIDATES: &[&str] = &["clang++", "c++", "g++"];

/// 使う C++ コンパイラ: `ar_config.json` の `"cpp": {"cxx": ".."}`、無ければ PATH の [`CXX_CANDIDATES`]。
pub(super) fn find_cxx(config: &CppBuildConfig) -> Result<PathBuf, String> {
    let runs = |exe: &str| Command::new(exe).arg("--version").output().is_ok_and(|o| o.status.success());
    if let Some(exe) = &config.cxx {
        return if runs(exe) {
            Ok(PathBuf::from(exe))
        } else {
            Err(format!("CppBridge: cannot run the C++ compiler '{exe}' (\"cpp\": {{\"cxx\"}} in ar_config.json)"))
        };
    }
    CXX_CANDIDATES.iter().find(|exe| runs(exe)).map(PathBuf::from).ok_or_else(|| {
        format!(
            "CppBridge: no C++ compiler found (looked for {} on PATH; required for import[cpp-lib]).\n\
             Install one (Debian / Ubuntu: `apt install clang`, macOS: `xcode-select --install`), or name it in ar_config.json:\n\
             {{\"cpp\": {{\"cxx\": \"/path/to/clang++\"}}}}",
            CXX_CANDIDATES.join(", ")
        )
    })
}

/// シムのソース `cpp_src` を、`header_path` の隣の静的ライブラリ `libs`（ファイル名）とリンクして `out` に作る。
pub(super) fn compile_shim(
    cxx: &Path,
    cpp_src: &str,
    header_path: &Path,
    libs: &[String],
    out: &Path,
    config: &CppBuildConfig,
) -> Result<(), String> {
    // ⚠ このプロセスだけの作業ディレクトリで作り、できたものを置いてから名前を変える（同じヘッダのシムを同時に作るプロセスが、書きかけを
    //   読まない・known_bugs.md #19）
    let dir = crate::partial_compiler::private_temp_dir("ar_cpp_shim").map_err(|e| format!("CppShim: cannot create a temp dir: {e}"))?;
    let result = compile_shim_in(&dir, cxx, cpp_src, header_path, libs, out, config);
    // ⚠ 片付けの失敗は無視してよい（古いものは次の `private_temp_dir` が消す）
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn compile_shim_in(
    dir: &Path,
    cxx: &Path,
    cpp_src: &str,
    header_path: &Path,
    libs: &[String],
    out: &Path,
    config: &CppBuildConfig,
) -> Result<(), String> {
    let source = dir.join(SOURCE);
    std::fs::write(&source, cpp_src).map_err(|e| format!("CppShim: cannot write '{}': {e}", source.display()))?;
    let header_dir = header_path.parent().unwrap_or(Path::new("."));
    let built = dir.join("shim.out");

    let mut cmd = Command::new(cxx);
    // ヘッダの中の警告は利用者のものなので出さない
    cmd.args(["-shared", "-fPIC", "-O2", "-w"]).arg("-I").arg(header_dir).args(&config.cxx_flags);
    cmd.arg("-o").arg(&built).arg(&source);
    let macos = cfg!(target_os = "macos");
    // 静的ライブラリどうしが参照し合っても、並びによらずに解決する（macOS のリンカーは元からそうする）。足りない関数はここでエラーにする
    // （共有ライブラリの既定は、読み込んで呼んだときに落ちる）
    if !macos {
        cmd.args(["-Wl,-z,defs", "-Wl,--start-group"]);
    }
    cmd.args(libs.iter().map(|l| header_dir.join(l)));
    if !macos {
        cmd.arg("-Wl,--end-group");
    }
    cmd.args(config.system_libs.iter().map(|l| format!("-l{l}")));

    eprintln!("CppShim: compiling '{}' with {} …", out.display(), cxx.display());
    let output = cmd.output().map_err(|e| format!("CppShim: cannot run {}: {e}", cxx.display()))?;
    if !output.status.success() {
        return Err(format!("CppShim: {} failed:\n{}", cxx.display(), String::from_utf8_lossy(&output.stderr)));
    }
    let tmp = out.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::copy(&built, &tmp).and_then(|_| std::fs::rename(&tmp, out)).map_err(|e| {
        // ⚠ 片付けの失敗は無視してよい（元のエラーを知らせる）
        let _ = std::fs::remove_file(&tmp);
        format!("CppShim: cannot write '{}': {e}", out.display())
    })?;
    eprintln!("CppShim: produced '{}'", out.display());
    Ok(())
}

/// シムのソースのファイル名（コンパイルエラーの行に出る）。
const SOURCE: &str = "shim.cpp";

/// コンパイル・リンクのエラー `err` から、シムに入れられなかった関数の名前を集める（呼ぶ側が、シムに入れた関数だけに絞る）。
///
/// - コンパイルのエラー（`…/shim.cpp:12:40: error: …`）: その行に定義した関数。シムは関数 1 つを 1 行に書く。
/// - リンクのエラー: 足りない関数の名前（GNU ld / lld / macOS の ld の書き方）。
pub(super) fn bad_fn_names(err: &str, cpp_src: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    for line in err.lines() {
        if let Some(at) = line.find(&format!("{SOURCE}:")).filter(|_| line.contains(" error: ")) {
            let number: String = line[at + SOURCE.len() + 1..].chars().take_while(char::is_ascii_digit).collect();
            let defined = number.parse::<usize>().ok().and_then(|n| cpp_src.lines().nth(n.checked_sub(1)?)).and_then(defined_name);
            names.extend(defined);
        } else if let Some(name) = missing_symbol(line) {
            names.insert(name);
        }
    }
    names
}

/// シムのソースの 1 行 `int ar_shim_f(int p0) { … }` が定義する関数の、元の名前 `f`。
fn defined_name(line: &str) -> Option<String> {
    let head = line.split('(').next()?;
    let name = head.rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).next()?;
    let name = name.strip_prefix(super::compiler::SHIM_NAME_PREFIX).unwrap_or(name);
    (!name.is_empty()).then(|| name.to_string())
}

/// リンカーの「記号が無い」の行の、その記号の関数の名前。
fn missing_symbol(line: &str) -> Option<String> {
    let after = |mark: &str| line.find(mark).map(|at| &line[at + mark.len()..]);
    let symbol = if let Some(s) = after("undefined reference to `") {
        s
    } else if let Some(s) = after("undefined symbol: ") {
        s
    } else {
        // macOS: `  "_f", referenced from:`（C の名前には `_` が付く）
        let s = after("\"").filter(|_| line.contains("\", referenced from:"))?;
        s.strip_prefix('_').unwrap_or(s)
    };
    // `ns::f(int)`（C++ の名前は元の形に戻して出る）・`f'`・`f"`
    let name = symbol.split(['(', '\'', '"', ' ']).next()?.rsplit("::").next()?;
    (!name.is_empty()).then(|| name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SRC: &str = "#include \"lib.h\"\n\nextern \"C\" {\n\n#undef f\nsigned int ar_shim_f(signed int p0) { return (signed int)f(p0); }\n#undef g\nvoid g(void* p0) { ns::g((T*)p0); }\n";

    #[test]
    fn a_compile_error_names_the_function_of_its_line() {
        let err = "/tmp/x/shim.cpp:8:20: error: no matching function for call to 'g'\n    8 | void g(void* p0)\n\
                   /tmp/x/lib.h:6:1: note: candidate\n/tmp/x/shim.cpp:6:9: warning: unused\n1 error generated.\n";
        assert_eq!(bad_fn_names(err, SRC), HashSet::from(["g".to_string()]));
        let gcc = "/tmp/x/shim.cpp: In function 'int ar_shim_f(int)':\n/tmp/x/shim.cpp:6:60: error: too few arguments to function 'int f(int, int)'\n";
        assert_eq!(bad_fn_names(gcc, SRC), HashSet::from(["f".to_string()]));
    }

    #[test]
    fn a_link_error_names_the_missing_function() {
        let gnu = "/usr/bin/ld: /tmp/shim-1.o: in function `ar_shim_f':\nshim.cpp:(.text+0x4): undefined reference to `f'\n\
                   /usr/bin/ld: shim.cpp:(.text+0x24): undefined reference to `ns::g(T*)'\n";
        assert_eq!(bad_fn_names(gnu, SRC), HashSet::from(["f".to_string(), "g".to_string()]));
        let lld = "ld.lld: error: undefined symbol: ns::g(T*)\n>>> referenced by shim.cpp\n";
        assert_eq!(bad_fn_names(lld, SRC), HashSet::from(["g".to_string()]));
        let mac = "Undefined symbols for architecture arm64:\n  \"_f\", referenced from:\n      _ar_shim_f in shim-1.o\n";
        assert_eq!(bad_fn_names(mac, SRC), HashSet::from(["f".to_string()]));
    }
}
