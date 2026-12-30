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
use serde_json::{json, Value};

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
        "meta with_int() -> None:\n",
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
        "meta broken() -> None:\n",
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
fn a_wrong_decorator_is_reported_at_its_line() {
    let d = diagnostics(concat!(
        "meta keep(m: meta_function) -> None:\n",
        "    quote m.code()\n",
        "fn wrap(let f: function[int]->int) -> function[int]->int:\n",
        "    return f\n",
        "@wrap\n",
        "@keep\n",
        "fn g(let x: int) -> int:\n",
        "    return x\n",
    ));
    assert_eq!(d.len(), 1, "{d:?}");
    let (src, msg, at) = &d[0];
    assert_eq!(src, "MetaError");
    assert!(msg.contains("`@wrap` is not a metafunction"), "{msg}");
    assert_eq!(at["line"], Value::from(4), "{at}");
}

#[test]
fn an_endless_metafunction_does_not_hang_the_editor() {
    let d = diagnostics(concat!(
        "meta spin() -> None:\n",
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
    "meta deco(m: meta_class) -> None:\n",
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
        ("used", format!("    quote m.code()\n@deco\n{CLASS}")),
        ("the expansion fails", format!("    compile_error(\"stop\")\n    quote m.code()\n@deco\n{CLASS}")),
        ("a line is being typed", format!("    let y = \n    quote m.code()\n@deco\n{CLASS}")),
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
    let v = types("let n = 1\nmeta f() -> None:\n    let n = \"a\"\n    print(n)\n").1;
    let used = serde_json::json!({ "at": { "line": 3, "col": 10 }, "decl": { "line": 2, "col": 8 } });
    assert!(v["uses"].as_array().unwrap().contains(&used), "{}", v["uses"]);
}

/// 補完とホバーが読む、メタ情報と `Code` のメンバ表（7-2）。メタ関数の無いプログラムには出さない。
#[test]
fn the_members_of_meta_information_are_listed() {
    let v = types("meta deco(m: meta_class) -> None:\n    let a = m.\n    quote m.code()\n").1;
    let member = |ty: &str, name: &str| {
        let of = v["members"][ty]["members"].as_array().unwrap_or_else(|| panic!("no members of {ty}"));
        of.iter().find(|m| m["name"] == name).unwrap_or_else(|| panic!("{ty}.{name}")).clone()
    };
    let fields = member("meta_class", "fields");
    assert_eq!((&fields["kind"], &fields["type"]), (&"field".into(), &"list[meta_member]".into()));
    assert!(fields["doc"].as_str().is_some_and(|d| !d.is_empty()) && fields["params"].is_null(), "{fields}");
    assert_eq!(member("meta_class", "has_field")["params"][0]["label"], "name: str");
    assert_eq!(member("meta_param", "default")["type"], "Option[Code]");
    assert_eq!(member("Code", "replace_name")["params"][1]["label"], "by: Code");

    let plain = types("let x = 1\n").1;
    assert_eq!(plain["members"], serde_json::json!({}));
    // 利用者の `Code` が勝つ
    let own = types(&format!("class Code:\n    let mine: int\n{BODY}    quote m.code()\n")).1;
    assert_eq!(own["members"]["Code"]["members"][0]["name"], "mine", "{}", own["members"]["Code"]);
}

/// 宣言のホバーと引数の表示に出すシグネチャ（7-3）。
#[test]
fn a_metafunction_shows_its_signature() {
    let v = types("meta make(name: str, n: int) -> None:\n    quote code:\n        pass\npre frag() -> Code:\n    return code:\n        pass\n").1;
    let of = |name: &str| v["symbols"].as_array().unwrap().iter().find(|s| s["name"] == name).unwrap().clone();
    assert_eq!(of("make")["signature"], "meta make(let name: str, let n: int) -> None");
    assert_eq!(of("make")["bases"], serde_json::json!(["name", "n"]));
    assert_eq!(of("frag")["signature"], "pre frag() -> Code");
    let v = types("meta make(name: str) -> None:\n    quote code:\n        pass\npre frag() -> Code:\n    return code:\n        pass\n").1;
    let decls = v["symbols"].as_array().expect("symbols").clone();
    let of = |name: &str| decls.iter().find(|d| d["name"] == name).expect("declared").clone();
    assert_eq!((&of("make")["signature"], &of("make")["metafn"]), (&json!("meta make(let name: str) -> None"), &json!("meta")));
    assert_eq!((&of("frag")["signature"], &of("frag")["metafn"]), (&json!("pre frag() -> Code"), &json!("pre")));
}

/// メタ関数の範囲（`metaFns`・7-2）は字句から取るので、構文のエラーがあっても出る。終わりは次の文の手前の行。
#[test]
fn meta_fn_ranges_come_from_the_tokens() {
    let ranges = |src: &str| {
        let out: serde_json::Value = serde_json::from_str(&arrow_frontend::analyze::analyze_json(src, "t.ar")).unwrap();
        let of = |m: &serde_json::Value| (m["start"]["line"].as_i64().unwrap(), m["start"]["col"].as_i64().unwrap(), m["endLine"].as_i64().unwrap());
        out["metaFns"].as_array().unwrap().iter().map(of).collect::<Vec<_>>()
    };
    let body = "meta a(m: meta_class) -> None:\n    if True:\n        quote m.code()\n    quote m.code()\n\nlet x = 1\n";
    assert_eq!(ranges(body), [(0, 0, 4)]);
    assert_eq!(ranges(&format!("{body}pre b() -> Code:\n    return code:\n        pass\n")), [(0, 0, 4), (6, 0, -1)]);
    // 本体が無い・途中で切れている
    assert_eq!(ranges("meta a(m: meta_class) -> None:\n\nlet x = 1\n"), [(0, 0, 1)]);
    assert_eq!(ranges("meta a(m: meta_class) -> None:\n    let y =\nlet x = 1\n"), [(0, 0, 1)]);
    assert_eq!(ranges("meta a(m: meta_class"), [(0, 0, -1)]);
    assert!(ranges("let meta = 1\nmeta(1)\n").is_empty());
    assert_eq!(ranges("meta a(m: meta_class) -> None:\n    quote m.code()\n\npre b() -> int:\n    return 1\nmeta(1)\n"), [(0, 0, 2), (3, 0, 4)]);
}

/// `meta` / `pre` / `reflect` は、構文の語として書いた所だけ予約語のトークンになる（metafn_syntax_plan.md 5-1）。
#[test]
fn soft_words_are_keyword_tokens_only_in_their_role() {
    let keywords = |src: &str| {
        let out: serde_json::Value = serde_json::from_str(&arrow_frontend::analyze::analyze_json(src, "t.ar")).unwrap();
        let of = |t: &serde_json::Value| (t["line"].as_i64().unwrap() + 1, t["col"].as_i64().unwrap());
        let word = |t: &&serde_json::Value| {
            let (line, col) = of(t);
            let text = &src.lines().nth(line as usize - 1).unwrap_or("")[col as usize..];
            t["kind"] == "keyword" && ["meta", "pre", "reflect"].iter().any(|w| text.starts_with(w))
        };
        out["tokens"].as_array().unwrap().iter().filter(word).map(|t| of(t)).collect::<Vec<_>>()
    };
    let def = "meta a(m: meta_class) -> None:\n    let n = reflect(m).name\n    quote m.code()\n";
    assert_eq!(keywords(def), [(1, 0), (2, 12)]);
    assert_eq!(keywords("class C:\n    let x: int\npre n(m: meta_class) -> int:\n    return 1\nlet k = n(reflect(C))\n"), [(3, 0), (5, 10)]);
    // 変数・メンバーの名前、利用者の `reflect`（メタ関数の中では、いつも組み込み）
    assert!(keywords("let meta = 1\nlet pre = meta\nprint(meta, pre)\n").is_empty());
    assert!(keywords("class C:\n    fn reflect(self) -> int:\n        return 1\nprint(C().reflect())\n").is_empty());
    assert_eq!(keywords(&format!("fn reflect(x: int) -> int:\n    return x\n{def}print(reflect(1))\n")), [(3, 0), (4, 12)]);
    // 構文のエラーがあっても決まる
    assert_eq!(keywords("meta a(m: meta_class) -> None:\n    let n = reflect(\n"), [(1, 0), (2, 12)]);
}

/// 予約語の説明と、メタ関数の中だけの組み込み（7-2・7-3）。
#[test]
fn meta_builtins_and_keywords() {
    let keywords: serde_json::Value = serde_json::from_str(&arrow_frontend::analyze::keywords_json()).unwrap();
    let of = |w: &str| keywords.as_array().unwrap().iter().find(|k| k["name"] == w).unwrap().clone();
    let places = |w: &str| of(w)["places"].clone();
    assert_eq!([places("quote"), places("code"), places("let")], [json!(["inside"]), json!(["inside"]), json!(null)]);
    assert_eq!([places("meta"), places("pre"), places("reflect")], [json!(["top"]), json!(["top"]), json!(["inside", "argument"])]);
    assert!(["meta", "pre", "reflect", "quote"].iter().all(|w| of(w)["doc"].is_string()) && of("let")["doc"].is_null());
    assert!(!keywords.as_array().unwrap().iter().any(|k| k["name"] == "exprconst"));
    let meta: serde_json::Value = serde_json::from_str(&arrow_frontend::analyze::meta_builtins_json()).unwrap();
    let read: serde_json::Value = serde_json::from_str(&arrow_frontend::analyze::analyze_json(meta["source"].as_str().unwrap(), "m.ar")).unwrap();
    let top = |s: &&serde_json::Value| s["kind"] == "function";
    let names: Vec<_> = read["symbols"].as_array().unwrap().iter().filter(top).map(|s| (s["name"].as_str().unwrap(), s["doc"].is_string())).collect();
    assert_eq!(names, [("compile_error", true), ("gensym", true), ("literal", true)]);
    assert_eq!(meta["decorators"][0]["name"], "checked");
}
