// meta_expand/tests/modules.rs — import したモジュールのメタ関数。

use super::*;

/// `import` 文をディスクを読まずに組み立てて展開する（タスク 2-12 のテスト用）。
///
/// ⚠ モジュールと本体は**同じ node-id カウンタ**でパースする（パーサの `parse_sub_module` と同じ）。
pub(super) fn expand_with_module(module_src: &str, imports: &[Stmt], main_src: &str) -> Result<Vec<Stmt>, String> {
    expand_with_module_after("", module_src, imports, main_src)
}

/// [`expand_with_module`] と同じだが、`import` の**前**にメインの文 `prefix_src` を置く。
pub(super) fn expand_with_module_after(
    prefix_src: &str,
    module_src: &str,
    imports: &[Stmt],
    main_src: &str,
) -> Result<Vec<Stmt>, String> {
    let (body, counter, traits) = parse(module_src)?;
    let parse_main = |src: &str| {
        let tokens = crate::lexer::Lexer::new(src, "").tokenize();
        let mut parser = crate::parser::Parser::new(tokens, None);
        parser.set_node_counter(std::rc::Rc::clone(&counter));
        parser.parse_program()
    };
    let prefix = parse_main(prefix_src)?;
    let main = parse_main(main_src)?;
    let mut stmts: Vec<Stmt> = prefix;
    for imp in imports {
        let mut imp = imp.clone();
        match &mut imp {
            Stmt::Import { body: b, .. } | Stmt::FromImport { body: b, .. } => *b = body.clone(),
            _ => unreachable!(),
        }
        stmts.push(imp);
    }
    stmts.extend(main);
    expand_program(stmts, counter, traits)
}

pub(super) fn import_of(alias: Option<&str>) -> Stmt {
    Stmt::Import {
        lang: "ar-auto".to_string(),
        module: vec!["m".to_string()],
        source_module: None,
        alias: alias.map(str::to_string),
        body: Vec::new(),
        origin: crate::ast::ImportOrigin::default(),
        bind: Some(crate::ast::ImportBind {
            name: alias.unwrap_or("m").to_string(),
            module: vec!["m".to_string()],
        }),
    }
}

pub(super) fn from_import_of(names: &[&str]) -> Stmt {
    Stmt::FromImport {
        lang: "ar-auto".to_string(),
        module: vec!["m".to_string()],
        source_module: None,
        names: names.iter().map(|n| (n.to_string(), None)).collect(),
        body: Vec::new(),
        origin: crate::ast::ImportOrigin::default(),
    }
}

pub(super) fn module_src() -> &'static str {
    concat!(
        "const LEVEL = 3\n",
        "exprconst fn helper_line() -> Code:\n",
        "    let c = code:\n",
        "        let from_module = <! LEVEL !>\n",
        "    return c\n",
        "exprconst !fn place_it() -> None:\n",
        "    quote helper_line()\n",
        "exprconst !fn tick() -> None:\n",
        "    quote code:\n",
        "        let <! gensym(\"tick\") !> = 1\n",
        "tick()\n",
    )
}

/// ⚠⚠ **別のモジュールのメタ関数も使える**（設計書 §1.7・2026-09-25 確定・タスク 2-12）。
/// `import m` なら `m.place_it()` が配置呼び出しになる。
#[test]
fn a_module_metafn_can_be_called_through_the_module_name() {
    let out = expand_with_module(module_src(), &[import_of(None)], "m.place_it()\n").expect("expand");
    assert!(
        out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "from_module")),
        "`m.place_it()` が置き換えられていない"
    );
}

/// ⚠ `from m import name` なら素の名前で呼べる。⚠⚠ メタ関数の名前は**実行時の import から外れる**
/// （残すと実行時に `ImportError: cannot import name` になった・実測）。
#[test]
fn a_from_imported_metafn_is_called_by_its_plain_name() {
    let out = expand_with_module(module_src(), &[from_import_of(&["place_it"])], "place_it()\n")
        .expect("expand");
    assert!(out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "from_module")));
    let Some(Stmt::FromImport { names, .. }) = out.first() else { panic!("FromImport を期待") };
    assert!(names.is_empty(), "メタ関数の名前が実行時の import に残っている: {names:?}");
}

/// ⚠⚠ モジュールのメタ関数は**自分のモジュールの名前**を引く（閉包として捕まえる）。
/// 呼び出し側に同じ名前のメタ関数があっても取り違えない（実行時のモジュール関数と同じ性質）。
#[test]
fn a_module_metafn_uses_its_own_module_names() {
    let main = concat!(
        "exprconst fn helper_line() -> Code:\n",
        "    let c = code:\n",
        "        let from_main = 1\n",
        "    return c\n",
        "\n",
        "m.place_it()\n",
    );
    let out = expand_with_module(module_src(), &[import_of(None)], main).expect("expand");
    assert!(out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "from_module")));
    assert!(!out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "from_main")));
}

/// ⚠⚠ モジュールは**初めて読み込まれるときに 1 回だけ**展開する（§1.7・2026-09-25 確定）。
/// 2 回目の import は展開済みの本体を使い回す —— モジュールの中の `gensym` が 1 回しか進まない。
#[test]
fn a_module_imported_twice_is_expanded_once() {
    let out = expand_with_module(module_src(), &[import_of(None), import_of(Some("again"))], "")
        .expect("expand");
    let names_in = |s: &Stmt| -> Vec<String> {
        let Stmt::Import { body, .. } = s else { panic!("Import を期待") };
        body.iter()
            .filter_map(|st| match st {
                Stmt::Let(n, _, _, _) => Some(n.clone()),
                _ => None,
            })
            .collect()
    };
    assert_eq!(names_in(&out[0]), vec!["tick__1".to_string()]);
    assert_eq!(names_in(&out[1]), vec!["tick__1".to_string()], "2 回目も同じ本体（再展開していない）");
}

/// ⚠ モジュールの中の展開エラーは**どのモジュールか**を添える。
#[test]
fn an_error_inside_a_module_names_the_module() {
    let bad = "exprconst !fn boom() -> None:\n    compile_error(\"boom\")\n    quote code:\n\nboom()\n";
    let err = expand_with_module(bad, &[import_of(None)], "").expect_err("弾かれること");
    assert!(err.contains("boom") && err.contains("while importing module 'm'"), "実際のエラー: {err}");
}

/// ⚠ メタ関数を使うモジュールは**最上位で** import する（関数の中の import の本体は展開されない）。
#[test]
fn a_metafn_module_imported_inside_a_function_is_rejected() {
    let (body, counter, traits) = parse(module_src()).expect("parse");
    let mut imp = import_of(None);
    if let Stmt::Import { body: b, .. } = &mut imp {
        *b = body;
    }
    let tokens = crate::lexer::Lexer::new("fn f() -> None:\n    pass\n", "").tokenize();
    let mut parser = crate::parser::Parser::new(tokens, None);
    parser.set_node_counter(std::rc::Rc::clone(&counter));
    let mut main = parser.parse_program().expect("parse");
    if let Stmt::FnDef { body, .. } = &mut main[0] {
        body.insert(0, imp);
    }
    let err = expand_program(main, counter, traits).expect_err("弾かれること");
    assert!(
        err.contains("module 'm' uses metafunctions, so it must be imported at the top level"),
        "実際のエラー: {err}"
    );
}
