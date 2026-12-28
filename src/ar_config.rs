// ar_config.rs — `ar_config.json` の読み取り（共有・#72）。
//
// ## ⚠⚠ このファイルが持つのは「**1 個のファイルから何を読むか**」だけ
//
// 「**どのファイルを読むか**」（探索方針）は**呼び出し側それぞれの契約**で、
// #72 で調べたところ **5 つの読み手が 4 通りの方針**を持っており、
// **どれにも理由がある**（畳むと挙動が変わる）:
//
// | 読み手 | セクション | 探索方針 | 理由 |
// |---|---|---|---|
// | `Interpreter::import_search_dirs`（`load_python_search_paths`） | `python.search_paths` | import 文の**探索の起点**から**祖先を root まで**遡り、**最初の 1 個で打ち切り** | 上位の設定が下位を上書きしない、という既存の挙動（#61） |
// | `Parser::python_search_dirs_from` | `python.search_paths` | エントリのディレクトリ（CPython の `sys.path[0]` 相当）から祖先へ遡る | **#74 で上の行と揃えた**（以前は 2 箇所だけで、同じ設定が実行時（CPython の `sys.path`）からは見えて型の側（パーサ）からは見えなかった） |
// | `cpp_bridge::config::load_cpp_config` | `cpp.*` | 祖先を root まで ＋ cwd を**全部レイヤーマージ**（遠い方から適用） | **打ち切りだと中間の部分的な設定がルートの cpp 設定を丸ごと隠す**（実バグとして修正済み） |
// | `exec::find_js_config` | `javascript.*` | 探索の起点から祖先へ → cwd の順に**最初に見つかったもの** | ブリッジは 1 つだけ要るため |
// | `Parser::load_cs_lib_paths` | `csharp.lib_paths` | エントリのディレクトリから**祖先を root まで**・最初の 1 個 | `python` 側と同じ（#73 で読み取りを共有化） |
//
// **どの読み手も、最後に `arrow` のフォルダの設定（[`arrow_config`]）を見る**: 配布物を展開しただけで、どこに置いたスクリプトからも
// JS の中継などが使えるようにするため。作ったプログラム（`--standalone` など）は見ない（`import_fs::arrow_dir`）。
//
// ⚠⚠ **`python` の 2 つは #74 で揃えた**（どちらも祖先ウォーク）。揃える前は
// `examples/interop/py_subdir/` から、変換して読む方の `import[py] cfg_probe` が **ParseError** になる一方
// CPython で読む方（当時の `import[py-int]`）は通る、という食い違いが実際にあった。
// **ウォーク側へ寄せた根拠**: 5 つの読み手のうち **4 つが既にウォーク**で、2 箇所ルールが異端だった。
// ⚠ 2026-10-02 から、ドット無しの import の設定はエントリのディレクトリ（CPython の `sys.path[0]`
//   相当）から遡る（`crate::module_path`・CPython 準拠）。実行時の起点は import 文ごと
//   （`ast::ImportOrigin`）で、ドット無しならエントリのディレクトリ、相対なら書いたファイルから数えた場所。
//
// ## #72 が実際に畳んだもの
//
// `python.search_paths` の**読み取り実装が 2 つ**あった:
// - ここ（serde）
// - `parser/imports/mod.rs::parse_python_search_paths`（**手書きの文字列走査**・削除済み）
//
// #73 で `csharp.lib_paths` の手書き走査（`parse_cs_lib_paths`・削除済み）も同じ形で畳んだ。
// **そちらはセクション名で絞ってすらいなかった**のでエラーが 1 つ多い（11 ケース中 6 件相違）。
//
// 差分計測（14 ケース）で **5 件食い違い**、うち **3 件は手書き側のエラー**だった:
//
// | ケース | 手書き | serde |
// |---|---|---|
// | `{"python":{},"rust":{"search_paths":["x"]}}` | `x` を拾う（**エラー**: `python` の外） | 空 |
// | `{"python":{"search_paths":[1,"a"]}}` | `1` をパス扱い（**エラー**） | `a` のみ |
// | `{"python":{"search_paths":["a,b"]}}` | `a` と `b` に割る（**エラー**: 区切りと誤認） | `a,b` |
// | `{"python":{"search_paths":["","a"]}}` | 空要素を捨てる（**こちらが妥当**） | ← 揃えた（下記） |
// | 壊れた JSON | 拾えるだけ拾う | 空 |

use std::path::{Path, PathBuf};

/// `source_dir` から**祖先へ遡って** `ar_config.json` を探し、最初に見つけたものの
/// `python.search_paths` を（相対なら設定ファイルのある場所を基準に）絶対パス化して返す（#61）。
///
/// 消費者は `Interpreter::import_search_dirs`（`import[py]` と
/// cs-dll / cs-proc のブリッジ探索）。
///
/// ⚠ **見つかった時点で打ち切る**（読めなくても・壊れていても遡らない）。
/// 上位の設定が下位を上書きしない、という既存の挙動をそのまま保つため。
/// ⚠ **見つからない場合はドライブ root まで遡る**（打ち切りが無い）。
/// これが `interp_init` の支配項だったので、**起動時には呼ばない**（#69）。呼ぶのは
/// その import 文（py / cs）を実際に実行したときだけ。
// ⚠ 呼ぶのは実行時（インタプリタ）だけなので、拡張（`editor`）では未使用になる。
#[cfg_attr(feature = "editor", allow(dead_code))]
pub(crate) fn load_python_search_paths(source_dir: &Path) -> Vec<PathBuf> {
    match find_ancestor_config(source_dir) {
        Some((cfg_path, base)) => read_python_search_paths(&cfg_path, &base),
        None => Vec::new(),
    }
}

/// `start` から**祖先へ遡って**最初の `ar_config.json` を探す（#74 で切り出し）。
///
/// 返すのは `(設定ファイルのパス, その置き場所)`。**相対パスの基準は後者**。
/// 見つからなければドライブ root まで遡り、最後に `arrow` のフォルダ（[`arrow_config`]）を見て、無ければ `None`。
///
/// ⚠ **最初に見つかったところで打ち切る**（上位の設定が下位を上書きしない）。
/// `cpp_bridge::config::load_cpp_config` だけは**全部レイヤーマージ**する — 打ち切りだと
/// 中間の部分的な設定がルートの `cpp` 設定を丸ごと隠す実バグがあったため（モジュール doc の表）。
///
/// ⚠ `Parser::load_cs_lib_paths` はこれを使わず**自前でウォークしている**。
/// 「設定ファイルが**存在するが読めない**ときはさらに上へ遡る」という独自の挙動を持つため
/// （ここは読めなければ空を返して打ち切る）。意図的な差なので畳んでいない。
pub(crate) fn find_ancestor_config(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut walk: Option<&Path> = Some(start);
    while let Some(d) = walk {
        if let Some(found) = config_in(d) {
            return Some(found);
        }
        walk = d.parent();
    }
    arrow_config()
}

/// `arrow` のフォルダの `ar_config.json`（配布物に入っている設定・`packaging/ar_config.json`）。どの読み手も最後に見る。
pub(crate) fn arrow_config() -> Option<(PathBuf, PathBuf)> {
    config_in(&crate::import_fs::arrow_dir()?)
}

fn config_in(dir: &Path) -> Option<(PathBuf, PathBuf)> {
    let cfg_path = dir.join("ar_config.json");
    crate::import_fs::exists(&cfg_path).then(|| (cfg_path, dir.to_path_buf()))
}

/// `ar_config.json` **1 個**から `python.search_paths` を読む（#61・#72 で共有化）。
///
/// 読めない・壊れている・キーが無い場合は**空**（エラーにはしない＝従来どおり）。
/// 相対パスは `base`（＝設定ファイルのあるディレクトリ）基準で絶対化する。
///
/// ⚠ **空文字列の要素は捨てる**。捨てないと `base.join("")` ＝ `base` 自身が検索パスに入り、
/// 「設定に空文字を書いたら設定ファイルの場所が検索対象になる」という意味不明な挙動になる
/// （#72 以前の手書き実装はこちらの挙動で、そちらが妥当だったので揃えた）。
pub(crate) fn read_python_search_paths(cfg_path: &Path, base: &Path) -> Vec<PathBuf> {
    let Ok(text) = crate::import_fs::read_to_string(cfg_path) else {
        return Vec::new();
    };
    read_python_search_paths_from_str(&text, base)
}

/// [`read_python_search_paths`] の中身（テストから直接 JSON を渡せるように分けてある・#72）。
pub(crate) fn read_python_search_paths_from_str(text: &str, base: &Path) -> Vec<PathBuf> {
    let Ok(root) = serde_json::from_str::<serde_json::Value>(text) else {
        return Vec::new();
    };
    let Some(paths) = root
        .get("python")
        .and_then(|p| p.get("search_paths"))
        .and_then(|v| v.as_array())
    else {
        return Vec::new();
    };
    resolve_path_array(paths, base)
}

/// `ar_config.json` のテキストから `csharp.lib_paths` を読む（#73 で共有化）。
///
/// `import[cs-dll]` / `import[cs-proc]` が既定の候補パスで DLL を見つけられなかったときの
/// **追加検索ディレクトリ**。空なら `None`（呼び出し側が「設定なし」と同じ扱いをするため）。
///
/// ⚠⚠ **セクション（`csharp`）で必ず絞ること。** #73 以前の手書き走査は
/// `"lib_paths"` を **JSON 全文から探して**いたので、`cpp.lib_paths` のような
/// 別セクションの値や、トップレベルの `lib_paths` を**C# の DLL 探索に使ってしまう**状態だった
/// （差分計測 11 ケース中 6 件相違・うち 5 件が手書き側のエラー）。
///
/// ⚠ `python` 側と違って**パスを取る版は用意しない** — 呼び出し側
/// （`Parser::load_cs_lib_paths`）は「存在するが読めない設定ファイル」のとき
/// **さらに上へ遡る**という独自の方針を持っており、読み込みを自分で行う必要がある。
pub(crate) fn read_cs_lib_paths_from_str(text: &str, base: &Path) -> Option<Vec<PathBuf>> {
    let root: serde_json::Value = serde_json::from_str(text).ok()?;
    let arr = root.get("csharp")?.get("lib_paths")?.as_array()?;
    let v = resolve_path_array(arr, base);
    if v.is_empty() {
        None
    } else {
        Some(v)
    }
}

/// `ar_config.json` のテキストから `test.<key>`（テストが使う環境の資源のパス・ffi_value_exchange_plan.md 7-33）を読む。
/// 相対パスは `base`（設定ファイルのあるディレクトリ）基準。書いていない・文字列でない・空なら `None`。
#[cfg(test)]
#[allow(dead_code)] // 拡張の crate（`arrow-frontend`）のテストでは `require_test_resource` ごと使わない
pub(crate) fn read_test_resource_from_str(text: &str, base: &Path, key: &str) -> Option<PathBuf> {
    let root: serde_json::Value = serde_json::from_str(text).ok()?;
    let s = root.get("test")?.get(key)?.as_str()?;
    if s.is_empty() {
        return None;
    }
    resolve_path_array(&[serde_json::Value::String(s.to_string())], base).into_iter().next()
}

/// テストが使う**このリポジトリの外の資源**（DxLib の SDK など）の場所: `ar_config.json` の `"test"` の節（7-33）。
///
/// `cargo test` のカレント（クレートのルート）から祖先へ遡り、最初に見つかった設定の `test.<key>` を読む
/// （`find_ancestor_config`）。
/// - 書いていなければ `None` を返し、**そのテストを飛ばしたことと、何を書けば走るか**を出す（資源の無い環境でも
///   `cargo test` が通る）
/// - 書いてあるのに無ければ panic（設定のエラーを黙って飛ばさない）
///
/// ⚠ 以前は `test_real_dxlib_header_structs` が git の対象外の `examples/DxLib/DxLib.h` を直接読み、DxLib の SDK の無い
///   環境では `cargo test` が落ちた。
#[cfg(test)]
#[allow(dead_code)] // 拡張の crate（`arrow-frontend`）のテストは使わない
pub(crate) fn require_test_resource(key: &str, what: &str) -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok()?;
    let found = find_ancestor_config(&cwd).and_then(|(cfg, base)| {
        let text = std::fs::read_to_string(&cfg).ok()?;
        read_test_resource_from_str(&text, &base, key)
    });
    match found {
        None => {
            eprintln!("SKIPPED: {what} (write `\"test\": {{ \"{key}\": \"<path>\" }}` in ar_config.json to run this test)");
            None
        }
        Some(p) if !p.exists() => panic!("ar_config.json: test.{key} = '{}' does not exist ({what})", p.display()),
        Some(p) => Some(p),
    }
}

/// JSON の文字列配列を `base` 基準の絶対パス列にする（#73 で `python` 版と共有）。
///
/// ⚠ **文字列でない要素と空文字列は捨てる。** 空文字を残すと `base.join("")` ＝ `base` 自身が
/// 検索パスに入り、「設定に空文字を書いたら設定ファイルの場所が検索対象になる」ことになる。
fn resolve_path_array(arr: &[serde_json::Value], base: &Path) -> Vec<PathBuf> {
    arr.iter()
        .filter_map(|p| p.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| {
            // ⚠ テキストのパスは `import_fs::path_from_text`（拡張では `C:/a` を絶対パスとして扱うため）。
            let pb = crate::import_fs::path_from_text(s);
            if pb.is_absolute() {
                pb
            } else {
                base.join(pb)
            }
        })
        .collect()
}


#[cfg(test)]
mod tests {
    use super::read_python_search_paths_from_str as read;
    use std::path::{Path, PathBuf};

    fn v(base: &str, xs: &[&str]) -> Vec<PathBuf> {
        xs.iter().map(|x| Path::new(base).join(x)).collect()
    }

    /// `test.<key>`（7-33）: 設定ファイルの場所を基準にしたパス。書いていない・空・`test` の外のキーは `None`
    #[test]
    fn test_resources_are_read_from_the_test_section() {
        use super::read_test_resource_from_str as res;
        let text = r#"{ "test": { "dxlib_header": "examples/DxLib/DxLib.h", "empty": "" }, "dxlib_header": "x.h" }"#;
        assert_eq!(res(text, Path::new("/r"), "dxlib_header"), Some(Path::new("/r").join("examples/DxLib/DxLib.h")));
        assert_eq!(res(text, Path::new("/r"), "empty"), None);
        assert_eq!(res(text, Path::new("/r"), "missing"), None);
        assert_eq!(res(r#"{ "dxlib_header": "x.h" }"#, Path::new("/r"), "dxlib_header"), None, "only the test section");
    }

    /// ⚠⚠ **#72 以前の手書き走査が間違えていた形**を固定する。
    /// 削除した `parse_python_search_paths` はこの 3 つを**全部取り違えていた**
    /// （差分計測で判明）。同じ実装をまた書かないための番人。
    #[test]
    fn serde_reader_fixes_hand_rolled_scanner_bugs() {
        let b = Path::new("/BASE");
        // ① `python` の**外**にある `search_paths` を拾わない（手書きは拾っていた）
        assert!(read(r#"{"python":{},"rust":{"search_paths":["x"]}}"#, b).is_empty());
        // ② 文字列でない要素を捨てる（手書きは `1` をパスにしていた）
        assert_eq!(read(r#"{"python":{"search_paths":[1,"a"]}}"#, b), v("/BASE", &["a"]));
        // ③ パス中のカンマで割らない（手書きは配列区切りと誤認していた）
        assert_eq!(read(r#"{"python":{"search_paths":["a,b"]}}"#, b), v("/BASE", &["a,b"]));
        // ④ 壊れた JSON は空（手書きは拾えるだけ拾っていた）
        assert!(read(r#"{"python":{"search_paths":["a"]"#, b).is_empty());
    }

    /// 空文字列は捨てる（`base` 自身が検索パスに入るのを防ぐ・#72）。
    #[test]
    fn empty_string_entries_are_dropped() {
        let b = Path::new("/BASE");
        assert_eq!(read(r#"{"python":{"search_paths":["","a"]}}"#, b), v("/BASE", &["a"]));
    }

    /// 絶対パスはそのまま、相対パスは設定ファイルの場所基準。
    ///
    /// ⚠ 「絶対パス」の書き方は OS で違う — Windows では `/abs` は
    /// **ドライブが無いので絶対ではない**（`is_absolute()` が偽）。
    #[test]
    fn relative_paths_resolve_against_the_config_dir() {
        let b = Path::new("/BASE");
        let abs = if cfg!(windows) { "C:/abs" } else { "/abs" };
        let json = format!(r#"{{"python":{{"search_paths":["{abs}","rel"]}}}}"#);
        let got = read(&json, b);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], PathBuf::from(abs), "absolute path must pass through");
        assert_eq!(got[1], Path::new("/BASE").join("rel"));
    }

    /// 配布物に入れる設定のひな形: JS の中継のほかは、書いていないのと同じ
    #[test]
    fn the_packaged_config_only_sets_the_js_bridge() {
        let text = include_str!("../packaging/ar_config.json");
        let b = Path::new("/BASE");
        assert!(read(text, b).is_empty());
        assert!(super::read_cs_lib_paths_from_str(text, b).is_none());
        let root: serde_json::Value = serde_json::from_str(text).unwrap();
        assert!(root.get("os").is_none(), "the same file is packaged for every system");
        assert_eq!(root["javascript"]["bridge_script"], "bridge/js_bridge.cjs");
        assert!(root["javascript"].get("bridge_root").is_none());
    }

    /// `python` セクションが無い / `search_paths` が無い → 空（エラーにしない）。
    #[test]
    fn missing_sections_yield_empty() {
        let b = Path::new("/BASE");
        assert!(read(r#"{"rust":{"crates_path":"x"}}"#, b).is_empty());
        assert!(read(r#"{"python":{"other":1}}"#, b).is_empty());
    }

    /// ⚠⚠ **#73 以前の手書き走査（`parse_cs_lib_paths`）が間違えていた形**を固定する。
    /// そちらは `"lib_paths"` を **JSON 全文から探して**いたので、
    /// **セクション違いの値を C# の DLL 探索に使って**いた。
    #[test]
    fn cs_reader_requires_the_csharp_section() {
        use super::read_cs_lib_paths_from_str as read_cs;
        let b = Path::new("/BASE");
        // ① トップレベルの `lib_paths` は拾わない（手書きは拾っていた）
        assert!(read_cs(r#"{"lib_paths":["top"]}"#, b).is_none());
        // ② **別セクション**の `lib_paths` は拾わない（手書きは `cpp` 側を返していた）
        assert_eq!(
            read_cs(r#"{"cpp":{"lib_paths":["cpp1"]},"csharp":{"lib_paths":["cs1"]}}"#, b),
            Some(v("/BASE", &["cs1"]))
        );
        assert!(read_cs(r#"{"cpp":{"lib_paths":["cpp1"]}}"#, b).is_none());
        // ③ 文字列でない要素を捨てる／カンマで割らない／壊れた JSON は None
        assert_eq!(read_cs(r#"{"csharp":{"lib_paths":[1,"a"]}}"#, b), Some(v("/BASE", &["a"])));
        assert_eq!(read_cs(r#"{"csharp":{"lib_paths":["a,b"]}}"#, b), Some(v("/BASE", &["a,b"])));
        assert!(read_cs(r#"{"csharp":{"lib_paths":["a"]"#, b).is_none());
    }

    /// 空配列・空文字列だけ → `None`（「設定なし」と同じ扱い・#73）。
    #[test]
    fn cs_empty_yields_none() {
        use super::read_cs_lib_paths_from_str as read_cs;
        let b = Path::new("/BASE");
        assert!(read_cs(r#"{"csharp":{"lib_paths":[]}}"#, b).is_none());
        assert!(read_cs(r#"{"csharp":{"lib_paths":[""]}}"#, b).is_none());
    }
}
