//! 構文のエラーからの立ち直り（open_bugs.md #68 の ①・`analyze` の `recover_parse`）の回帰テスト。
//!
//! 打っている途中のソースは常に構文のエラーを持つ。以前はエラーがあると宣言・型・スコープを 1 つも返さず（`ok: false`）、
//! 拡張は直前に通ったテキストの結果を今のテキストに重ねていた（行を足し引きした後はインレイヒント・ホバーが別のコードに
//! 付き、開いた時点でエラーがあれば何も出ない）。立ち直った解析は**今のテキストの位置**で宣言と型を返す。
//!
//! ⚠ ルートの `cargo test` では走らない。`cd crates/arrow-frontend && cargo test`（`compare_wasm_frontend.ps1` が走らせる）。

use arrow_frontend::analyze::analyze_json;
use serde_json::Value;

fn analyze(source: &str) -> Value {
    serde_json::from_str(&analyze_json(source, "test.ar")).expect("valid JSON")
}

/// 宣言の名前 → (行, 推論した型)。行は 0 始まり（VS Code と同じ）。
fn decls(v: &Value) -> Vec<(String, u64, Option<String>)> {
    v["symbols"]
        .as_array()
        .expect("symbols")
        .iter()
        .map(|s| {
            (
                s["name"].as_str().unwrap().to_string(),
                s["at"]["line"].as_u64().unwrap(),
                s["inferred"].as_str().map(str::to_string),
            )
        })
        .collect()
}

fn find<'a>(ds: &'a [(String, u64, Option<String>)], name: &str) -> Option<&'a (String, u64, Option<String>)> {
    ds.iter().find(|d| d.0 == name)
}

/// 閉じていない呼び出し（`foo(a,`）の後ろの宣言も、今の行で型が付く。エラーの文面と位置は CLI と同じ（最初のエラー）。
#[test]
fn an_unclosed_call_keeps_the_rest_of_the_file() {
    let src = concat!(
        "fn foo(let a: int, let b: int) -> int:\n",
        "    return a + b\n",
        "let a = 1\n",
        "let b = foo(a,\n",
        "let c = a + 2\n",
        "fn bar(let s: str) -> str:\n",
        "    let t = s + \"!\"\n",
        "    return t\n",
    );
    let v = analyze(src);
    assert_eq!(v["ok"], Value::Bool(false), "the source has a syntax error");
    assert_eq!(v["recovered"], Value::Bool(true));
    assert!(v["parseError"].as_str().is_some_and(|m| m.contains("unexpected token")), "{}", v["parseError"]);
    assert_eq!((v["parseErrorAt"]["line"].as_u64(), v["parseErrorAt"]["col"].as_u64()), (Some(4), Some(0)));
    assert_eq!(v["diagnostics"].as_array().map(Vec::len), Some(0), "no type diagnostics (the CLI stops at the syntax error)");
    let ds = decls(&v);
    assert_eq!(find(&ds, "c"), Some(&("c".to_string(), 4, Some("int".to_string()))));
    assert_eq!(find(&ds, "t"), Some(&("t".to_string(), 6, Some("str".to_string()))));
    assert!(find(&ds, "bar").is_some_and(|d| d.1 == 5));
    // 差し替えた行（`let b = foo(a,`）の宣言だけが無い。
    assert!(!ds.iter().any(|d| d.0 == "b" && d.1 == 3), "{ds:?}");
}

/// 関数の頭が壊れても（`fn f(let a: int, let b`）、クラスと後ろの宣言は残る。メソッドの本体の中のエラー（`self.v +`）も同じ。
#[test]
fn a_broken_header_and_a_broken_body_line() {
    let src = concat!(
        "let top = 3\n",
        "fn broken(let a: int, let b\n",
        "    let inner = a * 2\n",
        "    return inner\n",
        "class Box:\n",
        "    let v: int\n",
        "    fn get(self) -> int:\n",
        "        let r = self.v +\n",
        "        return self.v\n",
        "let after = top + 1\n",
    );
    let v = analyze(src);
    assert_eq!(v["recovered"], Value::Bool(true));
    let ds = decls(&v);
    assert!(find(&ds, "Box").is_some_and(|d| d.1 == 4), "{ds:?}");
    assert!(find(&ds, "get").is_some_and(|d| d.1 == 6), "{ds:?}");
    assert_eq!(find(&ds, "after"), Some(&("after".to_string(), 9, Some("int".to_string()))));
}

/// エラーの無いソースは今までどおり（`ok: true`・`recovered: false`）。
#[test]
fn a_clean_source_is_not_recovered() {
    let v = analyze("let a = 1\n");
    assert_eq!(v["ok"], Value::Bool(true));
    assert_eq!(v["recovered"], Value::Bool(false));
    assert!(v["parseErrorAt"].is_null());
}

/// CRLF のソースでも、差し替えない行の位置は変わらない（行の終わりの `\r` を残して差し替える）。
#[test]
fn crlf_lines_keep_their_positions() {
    let src = "let a = 1\r\nlet b = (a,\r\nlet c = a\r\n";
    let v = analyze(src);
    assert_eq!(v["recovered"], Value::Bool(true));
    let ds = decls(&v);
    assert_eq!(find(&ds, "c"), Some(&("c".to_string(), 2, Some("int".to_string()))));
}
