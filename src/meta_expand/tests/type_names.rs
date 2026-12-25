// meta_expand/tests/type_names.rs — 外部言語のスタブの型を、取り込んだモジュールのテンプレートへ渡すときの綴り（open_bugs.md の #107）。

use super::parse;
use crate::ast::{ImportBind, ImportOrigin, Stmt};
use crate::meta_expand::type_names::TypeNames;

/// `import[lang] path as alias`（本体は `body`）。
fn import(lang: &str, path: &str, alias: &str, body: &str) -> Stmt {
    let module: Vec<String> = if path.contains('/') { vec![path.to_string()] } else { path.split('.').map(str::to_string).collect() };
    Stmt::Import {
        lang: lang.to_string(),
        module: module.clone(),
        source_module: None,
        alias: Some(alias.to_string()),
        body: parse(body).expect("a module").0,
        origin: ImportOrigin::default(),
        bind: Some(ImportBind { name: alias.to_string(), module }),
    }
}

const PERSON: &str = "class Person:\n    let v: int\n";

/// 入口のファイルの `import` が `imports` のとき、型引数 `arg` をモジュール `to` の本体に置く綴り。
fn spelled(imports: &[Stmt], arg: &str, to: &str) -> Result<String, String> {
    let mut names = TypeNames::default();
    names.scan("", imports);
    names.translate(arg, "", to)
}

#[test]
fn a_stub_type_is_named_by_its_module() {
    let cs = || import("cs-proc", "probes.cs", "cp", PERSON);
    let imports = [cs(), import("ar", "m", "m", "fn f() -> int:\n    return 1\n")];
    assert_eq!(spelled(&imports, "cp.Person", "m").unwrap(), "__mod__.probes.cs.Person");
    // `import .. as cp` だけでも、素の名前で書ける
    assert_eq!(spelled(&imports, "list[Person]", "m").unwrap(), "list[__mod__.probes.cs.Person]");
    // C / C++ の `module` はヘッダのパス
    let imports = [import("cpp-lib", "lib/geo.h", "g", PERSON), import("ar", "m", "m", PERSON)];
    assert_eq!(spelled(&imports, "g.Person", "m").unwrap(), "__mod__.geo.Person");
}

#[test]
fn a_stub_type_the_module_sees_keeps_its_name_unless_it_clashes() {
    let cs = || import("cs-proc", "cs", "cp", PERSON);
    let with = |own: &str| {
        let mut m = import("ar", "m", "m", own);
        let Stmt::Import { body, .. } = &mut m else { unreachable!() };
        body.push(cs());
        [cs(), m]
    };
    assert_eq!(spelled(&with(""), "cp.Person", "m").unwrap(), "cp.Person");
    // `m` にも `Person` がある: 型レジストリは素の名前を `m` の文脈で引くので、`cp.Person` では書き分けられない
    assert_eq!(spelled(&with(PERSON), "cp.Person", "m").unwrap(), "__mod__.cs.Person");
}

#[test]
fn a_stub_whose_name_is_shared_with_another_module_is_rejected() {
    for (lang, path, alias) in [("ar", "cs", "a"), ("js-proc", "cs", "a"), ("cpp-lib", "x/cs.h", "a"), ("py", "cs", "a")] {
        let imports = [import("cs-proc", "cs", "cp", PERSON), import(lang, path, alias, ""), import("ar", "m", "m", "")];
        let e = spelled(&imports, "cp.Person", "m").unwrap_err();
        assert!(e.contains("'cs' is the name of two modules"), "{lang}: {e}");
    }
}
