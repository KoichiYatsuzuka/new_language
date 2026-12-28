// config.rs — Build configuration loaded from `ar_config.json`.
//
// Public API:
//   CppBuildConfig  — struct holding all build options
//   load_cpp_config — search for and parse ar_config.json

use std::collections::HashMap;
use std::path::{Path, PathBuf};

// ── Default constants ─────────────────────────────────────────────────────────

const CONFIG_FILE_NAME: &str = "ar_config.json";

/// Windows だけ（ほかの OS は `-l` で渡す名前を `"system_libs"` に書く・既定は無し・full_compile_plan.md 7-7）。
pub(crate) const DEFAULT_SYSTEM_LIBS: &[&str] = &[
    "winmm.lib",
    "imm32.lib",
    "ws2_32.lib",
    "dxguid.lib",
    "d3d9.lib",
    "d3d11.lib",
    "dxgi.lib",
    "dinput8.lib",
    "d3dcompiler.lib",
];
// Ordered by preference: more specific (versioned) first.
pub(crate) const DEFAULT_LIB_PATTERNS: &[&str] = if cfg!(windows) { &["_vs2015_x64_md.lib", "_x64.lib"] } else { &[".a"] };
/// 中継 DLL は同じプロセスに読むので、動いている `arrow` と同じ CPU（full_compile_plan.md 7-8）。
pub(crate) const DEFAULT_TARGET_ARCH: &str = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };

// ── Build config ──────────────────────────────────────────────────────────────

/// `ar_config.json` から読み込まれる C++ ビルド設定。
pub struct CppBuildConfig {
    /// `vcvarsall.bat` への明示パス。`None` の場合は自動検出を使用する。
    pub msvc: Option<PathBuf>,
    /// `msvc` が `None` の場合に `MSVC_CANDIDATES` より先に試みる追加検索パス。`"msvc_search_paths"` キーで設定する。
    pub msvc_search_paths: Vec<String>,
    /// シムの `#include` 前に `#define` するプリプロセッサマクロ。
    pub precompile_macros: Vec<String>,
    /// `vcvarsall.bat` に渡すターゲットアーキテクチャ（デフォルト: `"amd64"`・AArch64 の `arrow` では `"arm64"`）。
    pub target_arch: String,
    /// `cl.exe` 呼び出しに追加するフラグ（固定フラグの後に追記）。
    pub cl_extra_flags: Vec<String>,
    /// `cl.exe` の `/link` セクションに追加するフラグ。
    pub link_extra_flags: Vec<String>,
    /// Windows 以外で使う C++ コンパイラ（`"cxx"`・無ければ PATH の `clang++` / `c++` / `g++`・full_compile_plan.md 7-7）。
    pub cxx: Option<String>,
    /// Windows 以外で C++ コンパイラに足すフラグ（`"cxx_flags"`・コンパイルとリンクの両方。MSVC の `cl_extra_flags` / `link_extra_flags` は使わない）。
    pub cxx_flags: Vec<String>,
    /// リンクするシステム / SDK ライブラリ。デフォルトは `DEFAULT_SYSTEM_LIBS`（Windows）。ほかの OS では `-l` に続ける名前（`"m"`・`"pthread"`）。
    pub system_libs: Vec<String>,
    /// シムに `#define WIN32_LEAN_AND_MEAN` を出力するかどうか（デフォルト: `true`）。
    pub win32_lean_and_mean: bool,
    /// 組み込みテーブルより先に参照する追加 C 型 → tl プリミティブ マッピング。
    /// キーは C 型名（`*` や修飾子なし）、値は tl プリミティブ名（`"int"` / `"long"` / `"float"` / `"double"` / `"bool"` / `"void"`）。
    pub custom_type_map: HashMap<String, String>,
    /// ヘッダ隣接ライブラリを検出するサフィックスパターン（優先度の高い順）。デフォルトは `DEFAULT_LIB_PATTERNS`。
    pub lib_patterns: Vec<String>,
    /// typedef エイリアス解決のためにロードする OS/SDK システムヘッダ。
    pub system_headers: Vec<String>,
    /// 使う OS（最上位の `"os": "windows"` / `"linux"` / `"macos"`・ffi_value_exchange_plan.md 7-32）。C の `long` と
    /// `wchar_t` の幅を決める（`target::apply_config_os`）。`None` は書いていない（動いている OS を使う）。
    pub os: Option<String>,
}

impl Default for CppBuildConfig {
    /// `CppBuildConfig` のデフォルト値を返す。各フィールドはデフォルト定数で初期化される。
    fn default() -> Self {
        CppBuildConfig {
            msvc: None,
            msvc_search_paths: Vec::new(),
            precompile_macros: Vec::new(),
            target_arch: DEFAULT_TARGET_ARCH.to_string(),
            cl_extra_flags: Vec::new(),
            link_extra_flags: Vec::new(),
            cxx: None,
            cxx_flags: Vec::new(),
            system_libs: if cfg!(windows) { DEFAULT_SYSTEM_LIBS.iter().map(|s| s.to_string()).collect() } else { Vec::new() },
            win32_lean_and_mean: true,
            custom_type_map: HashMap::new(),
            lib_patterns: DEFAULT_LIB_PATTERNS.iter().map(|s| s.to_string()).collect(),
            system_headers: Vec::new(),
            os: None,
        }
    }
}

// ── Config loader ─────────────────────────────────────────────────────────────

/// `start_dir` から親ディレクトリへと遡りながら `ar_config.json` を検索してロードする。
/// 見つからなければ現在のワーキングディレクトリも確認する。いちばん遠い層は `arrow` のフォルダの設定（`ar_config::arrow_config`）。
///
/// 途中の全ディレクトリの設定を**レイヤーマージ**する（遠い方から順に適用し、
/// 近い方がキー単位で上書き）。例: リポジトリルートの `cpp.msvc` は
/// `examples/ar_config.json`（rust 設定のみ）があっても有効なまま —
/// 以前は最初に見つかった 1 ファイルで探索を打ち切っており、中間ディレクトリの
/// 部分的な設定ファイルがルートの cpp 設定を丸ごと隠してしまっていた。
pub fn load_cpp_config(start_dir: &Path) -> CppBuildConfig {
    let mut config = CppBuildConfig::default();

    let mut search: Vec<PathBuf> = Vec::new();
    let canon = crate::import_fs::canonicalize(start_dir).unwrap_or_else(|| start_dir.to_path_buf());
    let mut d = canon;
    loop {
        search.push(d.clone());
        match d.parent() {
            Some(p) if p != d => d = p.to_path_buf(),
            _ => break,
        }
    }
    if let Some(cwd) = crate::import_fs::current_dir() {
        if !search.contains(&cwd) {
            search.push(cwd);
        }
    }
    if let Some((_, dir)) = crate::ar_config::arrow_config() {
        if !search.contains(&dir) {
            search.push(dir);
        }
    }

    // 遠い方（ルート/cwd）から近い方（start_dir）の順に適用 — 近い設定がキー単位で勝つ。
    // parse_tl_config_json はファイルに存在するキーだけを上書きする。
    for dir in search.iter().rev() {
        let cfg_path = dir.join(CONFIG_FILE_NAME);
        if crate::import_fs::exists(&cfg_path) {
            if let Ok(text) = crate::import_fs::read_to_string(&cfg_path) {
                parse_tl_config_json(&text, &mut config);
            }
        }
    }

    config
}

/// `ar_config.json` の内容を最小限の JSON パーサで解析し `config` に設定値を反映する。外部依存なし。
fn parse_tl_config_json(content: &str, config: &mut CppBuildConfig) {
    // 最上位の `"os"`（7-32）。`cpp` の節の外にあるので先に読む（`cpp` の節が無いファイルでも効く）
    if let Some(v) = extract_json_string(content, "os") {
        config.os = Some(v);
    }
    let cpp_block = match extract_json_object(content, "cpp") {
        Some(b) => b,
        None => return,
    };

    if let Some(v) = extract_json_string(&cpp_block, "msvc") {
        config.msvc = Some(PathBuf::from(v));
    }
    if let Some(v) = extract_json_array(&cpp_block, "msvc_search_paths") {
        config.msvc_search_paths = v;
    }
    if let Some(v) = extract_json_array(&cpp_block, "precompile_macros") {
        config.precompile_macros = v;
    }
    if let Some(v) = extract_json_string(&cpp_block, "target_arch") {
        config.target_arch = v;
    }
    if let Some(v) = extract_json_array(&cpp_block, "cl_extra_flags") {
        config.cl_extra_flags = v;
    }
    if let Some(v) = extract_json_array(&cpp_block, "link_extra_flags") {
        config.link_extra_flags = v;
    }
    if let Some(v) = extract_json_string(&cpp_block, "cxx") {
        config.cxx = Some(v);
    }
    if let Some(v) = extract_json_array(&cpp_block, "cxx_flags") {
        config.cxx_flags = v;
    }
    if let Some(v) = extract_json_array(&cpp_block, "system_libs") {
        config.system_libs = v;
    }
    if let Some(v) = extract_json_bool(&cpp_block, "win32_lean_and_mean") {
        config.win32_lean_and_mean = v;
    }
    if let Some(v) = extract_json_string_map(&cpp_block, "custom_type_map") {
        config.custom_type_map = v;
    }
    if let Some(v) = extract_json_array(&cpp_block, "lib_patterns") {
        config.lib_patterns = v;
    }
    if let Some(v) = extract_json_array(&cpp_block, "system_headers") {
        config.system_headers = v;
    }
}

// ── Minimal JSON helpers ──────────────────────────────────────────────────────

/// 指定キーに対応する JSON 文字列値の内容を取り出して返す。
fn extract_json_string(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key);
    let pos = json.find(&needle)?;
    let after_key = &json[pos + needle.len()..];
    let colon_pos = after_key.find(':')?;
    let after_colon = after_key[colon_pos + 1..].trim_start();
    if !after_colon.starts_with('"') {
        return None;
    }
    let inner = &after_colon[1..];
    let end = inner.find('"')?;
    Some(
        inner[..end]
            .replace("\\\\", "\\")
            .replace("\\\"", "\"")
            .replace("\\/", "/"),
    )
}

/// 指定キーに対応する JSON 真偽値を取り出して返す。
fn extract_json_bool(json: &str, key: &str) -> Option<bool> {
    let needle = format!("\"{}\"", key);
    let pos = json.find(&needle)?;
    let after_key = &json[pos + needle.len()..];
    let colon_pos = after_key.find(':')?;
    let after_colon = after_key[colon_pos + 1..].trim_start();
    if after_colon.starts_with("true") {
        Some(true)
    } else if after_colon.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

/// 指定キーに対応する JSON 文字列配列を取り出して返す。
fn extract_json_array(json: &str, key: &str) -> Option<Vec<String>> {
    let needle = format!("\"{}\"", key);
    let pos = json.find(&needle)?;
    let after_key = &json[pos + needle.len()..];
    let colon_pos = after_key.find(':')?;
    let after_colon = after_key[colon_pos + 1..].trim_start();
    if !after_colon.starts_with('[') {
        return None;
    }
    let bracket_end = after_colon.find(']')?;
    let arr_content = &after_colon[1..bracket_end];
    let items = arr_content
        .split(',')
        .filter_map(|item| {
            let t = item.trim();
            if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 {
                Some(t[1..t.len() - 1].to_string())
            } else {
                None
            }
        })
        .collect();
    Some(items)
}

/// 指定キーに対応する JSON オブジェクト `{ "key": "value", ... }` を `HashMap<String, String>` として取り出す。文字列値のキーのみ抽出し、非文字列値はスキップする。
fn extract_json_string_map(json: &str, key: &str) -> Option<HashMap<String, String>> {
    let block = extract_json_object(json, key)?;
    let mut map = HashMap::new();
    let mut rest = block.as_str();
    while let Some(q1) = rest.find('"') {
        rest = &rest[q1 + 1..];
        let q2 = match rest.find('"') {
            Some(i) => i,
            None => break,
        };
        let k = rest[..q2].to_string();
        rest = &rest[q2 + 1..];
        let colon = match rest.find(':') {
            Some(i) => i,
            None => break,
        };
        rest = rest[colon + 1..].trim_start();
        if !rest.starts_with('"') {
            continue;
        }
        rest = &rest[1..];
        let q3 = match rest.find('"') {
            Some(i) => i,
            None => break,
        };
        let v = rest[..q3].to_string();
        rest = &rest[q3 + 1..];
        map.insert(k, v);
    }
    Some(map)
}

/// 指定キーに対応する JSON オブジェクト `{ ... }` の内容文字列を取り出して返す。
fn extract_json_object(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key);
    let pos = json.find(&needle)?;
    let after_key = &json[pos + needle.len()..];
    let colon_pos = after_key.find(':')?;
    let after_colon = after_key[colon_pos + 1..].trim_start();
    if !after_colon.starts_with('{') {
        return None;
    }
    // Find matching closing brace
    let mut depth = 0usize;
    for (i, ch) in after_colon.char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(after_colon[1..i].to_string());
                }
            }
            _ => {}
        }
    }
    None
}


#[cfg(test)]
mod tests {
    use super::*;

    /// 中間ディレクトリの部分的な ar_config.json（rust 設定のみ等）が、
    /// ルートの cpp 設定（msvc 等）を隠さないこと（レイヤーマージの回帰テスト）。
    #[test]
    fn layered_config_merges_ancestors() {
        let root = std::env::temp_dir().join(format!("ar_cfg_test_{}", std::process::id()));
        let mid = root.join("examples");
        let leaf = mid.join("test_modules");
        std::fs::create_dir_all(&leaf).unwrap();

        std::fs::write(
            root.join(CONFIG_FILE_NAME),
            r#"{ "cpp": { "msvc": "C:/vs/vcvarsall.bat", "target_arch": "amd64" } }"#,
        )
        .unwrap();
        // 中間: cpp キーなし（以前はここで探索が打ち切られ msvc が失われていた）
        std::fs::write(
            mid.join(CONFIG_FILE_NAME),
            r#"{ "rust": { "crates_path": "rs_crates" } }"#,
        )
        .unwrap();

        let config = load_cpp_config(&leaf);
        assert_eq!(
            config.msvc.as_deref(),
            Some(std::path::Path::new("C:/vs/vcvarsall.bat"))
        );

        // 近い方の cpp キーはルートをキー単位で上書きする
        std::fs::write(
            mid.join(CONFIG_FILE_NAME),
            r#"{ "cpp": { "target_arch": "x86" } }"#,
        )
        .unwrap();
        let config = load_cpp_config(&leaf);
        assert_eq!(config.target_arch, "x86"); // 近い方が勝つ
        assert!(config.msvc.is_some()); // ルートの msvc は残る

        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod os_tests {
    use super::*;

    /// 配布物に入れる設定のひな形（`packaging/ar_config.json`）は、C++ の既定を変えない
    #[test]
    fn the_packaged_config_keeps_the_cpp_defaults() {
        let mut cfg = CppBuildConfig::default();
        parse_tl_config_json(include_str!("../../packaging/ar_config.json"), &mut cfg);
        let d = CppBuildConfig::default();
        assert_eq!((cfg.msvc, cfg.os, cfg.cxx), (d.msvc, d.os, d.cxx));
        assert_eq!((cfg.msvc_search_paths, cfg.precompile_macros), (d.msvc_search_paths, d.precompile_macros));
        assert_eq!((cfg.system_headers, cfg.system_libs), (d.system_headers, d.system_libs));
    }

    /// 最上位の `"os"`（7-32）は `cpp` の節が無いファイルでも読み、近いファイルが上書きする
    #[test]
    fn top_level_os_is_read() {
        let mut cfg = CppBuildConfig::default();
        assert_eq!(cfg.os, None);
        parse_tl_config_json("{ \"os\": \"windows\", \"cpp\": { \"precompile_macros\": [\"A\"] } }", &mut cfg);
        assert_eq!(cfg.os.as_deref(), Some("windows"));
        parse_tl_config_json("{ \"os\": \"linux\" }", &mut cfg);
        assert_eq!(cfg.os.as_deref(), Some("linux"));
        assert_eq!(cfg.precompile_macros, vec!["A".to_string()], "the other keys are kept");
    }
}
