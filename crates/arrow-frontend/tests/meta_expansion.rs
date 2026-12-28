//! エディタもメタ関数を展開してから型検査する（設計書 D5・タスク 5-0）ことの回帰テスト。
//!
//! # ⚠ ここが守る性質
//!
//! 1. **置いたコードのエラーがエディタにも出る** — 以前のエディタは展開しなかったので、
//!    メタ関数が置いたコードの型エラーは CLI にだけ出た。
//! 2. **展開に失敗したら `MetaError` だけを出す** — CLI は展開の失敗で止まり型検査へ進まない。
//!    展開前の AST の型エラーを出すと、CLI に無いエラーをエディタだけが出す
//!    （`compare_wasm_frontend.ps1` の INVENTED）。
//! 3. **終わらないメタ関数で解析が固まらない** — 展開中の VM は命令数に上限がある。
//!
//! ⚠ このクレートはワークスペースから `exclude` されている。**ルートの `cargo test` では
//!    走らない。** `cd crates/arrow-frontend && cargo test` で実行すること。

use arrow_frontend::analyze::analyze_json;
use serde_json::Value;

fn diagnostics(source: &str) -> Vec<(String, String, Value)> {
    let raw = analyze_json(source, "test.ar");
    let v: Value = serde_json::from_str(&raw).expect("analyze_json must return valid JSON");
    assert_eq!(
        v["ok"],
        Value::Bool(true),
        "source failed to parse: {}",
        v["parseError"]
    );
    v["diagnostics"]
        .as_array()
        .expect("diagnostics")
        .iter()
        .map(|d| {
            (
                d["source"].as_str().unwrap_or_default().to_string(),
                d["message"].as_str().unwrap_or_default().to_string(),
                d["at"].clone(),
            )
        })
        .collect()
}

#[test]
fn an_error_in_placed_code_is_reported() {
    let d = diagnostics(concat!(
        "exprconst !fn with_int() -> None:\n",
        "    quote code:\n",
        "        let n: int = \"not an int\"\n",
        "\n",
        "with_int()\n",
    ));
    assert!(
        d.iter().any(|(src, msg, _)| src == "StaticTypeError"
            && msg.contains("'n' is declared 'int' but initialized with 'str'")),
        "{d:?}"
    );
}

#[test]
fn a_failed_expansion_reports_only_the_meta_error_at_the_call() {
    let d = diagnostics(concat!(
        "exprconst !fn broken() -> None:\n",
        "    compile_error(\"nope\")\n",
        "\n",
        "let bad: int = \"s\"\n",
        "broken()\n",
    ));
    assert_eq!(d.len(), 1, "{d:?}");
    let (src, msg, at) = &d[0];
    assert_eq!(src, "MetaError");
    assert!(msg.contains("nope"), "{msg}");
    // 位置は `broken()` の呼び出し（5 行目・VS Code の 0 始まりで 4）。
    assert_eq!(at["line"], Value::from(4), "{at}");
}

#[test]
fn an_endless_metafunction_does_not_hang_the_editor() {
    let d = diagnostics(concat!(
        "exprconst !fn spin() -> None:\n",
        "    mut i = 0\n",
        "    while True:\n",
        "        i += 1\n",
        "    quote code:\n",
        "        print(1)\n",
        "\n",
        "spin()\n",
    ));
    assert!(
        d.iter()
            .any(|(src, msg, _)| src == "MetaError" && msg.contains("did not finish within")),
        "{d:?}"
    );
}

/// 解析の結果のうち、変数の型（宣言表の `inferred`）と、位置ごとの式の型。
fn types(source: &str) -> (Vec<(String, String)>, Value) {
    let v: Value = serde_json::from_str(&analyze_json(source, "test.ar")).expect("valid JSON");
    let of = |s: &Value| Some((s["name"].as_str()?.to_string(), s["inferred"].as_str()?.to_string()));
    (v["symbols"].as_array().unwrap().iter().filter_map(of).collect(), v)
}

const BODY: &str = concat!(
    "const LIMIT = 3\n",
    "exprconst !fn deco(m: meta_class) -> None:\n",
    "    let count = len(m.fields)\n",
    "    for f in m.fields:\n",
    "        let name = f.name\n",
    "    let more = LIMIT\n",
);
const CLASS: &str = "class Pt:\n    let x: int\n";

/// メタ関数は展開すると消えるので、本体の型は展開の前の検査から取る（metafn_env_plan.md 7-1）。
#[test]
fn the_types_in_a_metafunction_body_are_reported() {
    let want = [("LIMIT", "int"), ("count", "int"), ("f", "meta_member"), ("name", "str"), ("more", "int")];
    let want: Vec<_> = want.iter().map(|(n, t)| (n.to_string(), t.to_string())).collect();
    for (what, tail) in [
        ("not used", format!("    quote m.code()\n{CLASS}")),
        ("used", format!("    quote m.code()\n!deco\n{CLASS}")),
        ("the expansion fails", format!("    compile_error(\"stop\")\n    quote m.code()\n!deco\n{CLASS}")),
        ("a line is being typed", format!("    let y = \n    quote m.code()\n!deco\n{CLASS}")),
    ] {
        let (got, v) = types(&format!("{BODY}{tail}"));
        assert_eq!(got, want, "{what}: {v}");
        // `m.fields` の `fields`（3 行目・0 始まりで 2）の型
        let fields = serde_json::json!({ "at": { "line": 2, "col": 22 }, "type": "list[meta_member]" });
        assert!(v["exprTypes"].as_array().unwrap().contains(&fields), "{what}: {}", v["exprTypes"]);
    }
}

/// 本体の変数の使っている位置は、その宣言に結び付く。
#[test]
fn a_use_in_a_metafunction_body_points_at_its_declaration() {
    let v = types("let n = 1\nexprconst !fn f() -> None:\n    let n = \"a\"\n    print(n)\n").1;
    let used = serde_json::json!({ "at": { "line": 3, "col": 10 }, "decl": { "line": 2, "col": 8 } });
    assert!(v["uses"].as_array().unwrap().contains(&used), "{}", v["uses"]);
}
