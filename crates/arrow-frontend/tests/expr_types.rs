//! 式の型（hover・`.` の補完が引く `exprTypes`）の回帰テスト。
//!
//! 式の位置は末尾のトークンなので、`a == b` と `b` は同じ位置になる。1 つの位置には**いちばん内側の式**の型だけが来ること
//! （open_bugs.md の #30・2026-12-23）。以前は両方がハッシュの順で並び、拡張が `b` の型として `bool` を見せることがあった。
//!
//! ⚠ このクレートはワークスペースから `exclude` されている。`cd crates/arrow-frontend && cargo test` で実行すること。

use arrow_frontend::analyze::analyze_json;
use serde_json::Value;

/// `source` の `line` 行（0 始まり）の `col` 桁（0 始まり）にある式の型（いくつ来ても全部）。
fn types_at(source: &str, line: u64, col: u64) -> Vec<String> {
    let v: Value = serde_json::from_str(&analyze_json(source, "test.ar")).expect("analyze_json must return valid JSON");
    assert_eq!(v["ok"], Value::Bool(true), "source failed to parse: {}", v["parseError"]);
    v["exprTypes"]
        .as_array()
        .expect("exprTypes")
        .iter()
        .filter(|e| e["at"]["line"] == line && e["at"]["col"] == col)
        .map(|e| e["type"].as_str().expect("type").to_string())
        .collect()
}

#[test]
fn the_right_operand_keeps_its_own_type() {
    let src = concat!(
        "class P:\n",
        "    mut n: int\n",
        "fn f(let a: int, let b: int, let s: str, let p: P) -> bool:\n",
        "    let k = a == b and b >= a\n",
        "    let m = k and a < p.n\n",
        "    let t = s in [s]\n",
        "    let q = not k\n",
        "    return k or q\n",
    );
    // `a == b` / `.. and b >= a` の右の変数
    assert_eq!(types_at(src, 3, 17), ["int"]);
    assert_eq!(types_at(src, 3, 28), ["int"]);
    // `a < p.n` の `n`（属性の型）
    assert_eq!(types_at(src, 4, 24), ["int"]);
    // `not k` / `k or q` の右
    assert_eq!(types_at(src, 6, 16), ["bool"]);
    assert_eq!(types_at(src, 7, 16), ["bool"]);
}

/// 内側の式の型が分からないとき、外側の式の型をその位置の型として出さない。
#[test]
fn an_unknown_operand_does_not_borrow_the_outer_type() {
    let src = concat!(
        "fn f(let xs: list[Any], let n: int) -> list[bool]:\n",
        "    return [n == v for v in xs]\n",
    );
    let got = types_at(src, 1, 17);
    assert!(got.is_empty() || got == ["Any"], "{got:?}");
}
