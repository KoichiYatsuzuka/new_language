// meta_expand/shared_instances.rs — import したモジュールのテンプレートの具体化を、モジュールごとに 1 つの並びにそろえる
// （単独で動くプログラムだけ・full_compile_plan.md 6-1）。
//
// 展開器は、`m.Box[int]` の具体化を、書いた側の `import m` 文の本体（`m` の本体の写し）の末尾に置く（`monomorph.rs`）。そのため同じモジュールの
// 本体が `import` 文ごとに違い、モジュールの `.arc` はどれとも違った（モジュールは単独でコンパイルするので、ほかのモジュールが使う具体化を
// 知らない）。その具体化だけが VM で走っていた。
//
// ここで、プログラムの全部の `import` 文から具体化を集め、同じモジュールの本体を全部「自分の文 + 集めた具体化」にそろえる。`.arc` を作るとき
// （`partial_compiler::standalone`）と走らせるとき（`lib.rs`）が、同じ構文木に同じ関数を使うので、並びは同じになる（違えば初期化関数が
// エラーにする・`exec/native_body.rs`）。
//
// 例: 入口の `import m` の本体が `[class Box[T], fn f, class Box[int]]`、`n.ar` の `import m` の本体が `[class Box[T], fn f, class Box[str]]`
//     → どちらも `[class Box[T], fn f, class Box[int], class Box[str]]`
//
// ⚠ 具体化は、モジュールを最初に読み込んだときに全部定義する（そろえなければ、2 回目からの `import` で足りないものを定義する・
//   `define_missing_instances`）。

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::ast::Stmt;
use crate::module_path::is_arrow_source_lang;

/// モジュールの本体の末尾に置く具体化。
#[derive(Clone, Debug, Default)]
pub struct SharedInstances {
    /// 具体化の宣言（`import` 文をたどった順・名前は 1 回ずつ）。モジュール自身の具体化も、本体の末尾にあれば入る
    pub decls: Vec<Stmt>,
    /// 型引数の名前がどのクラスを指すか、名前だけでは決まらない具体化: `l.Box[Dog]` を書いた側と `l` の両方が `Dog` を宣言している
    pub ambiguous: HashSet<String>,
}

/// 名前に型引数を持つ宣言（展開器が置いた具体化）なら、その名前。
pub fn instance_name(st: &Stmt) -> Option<&str> {
    match st {
        Stmt::ClassDef { name, template_params, .. }
        | Stmt::FnDef { name, template_params, .. }
        | Stmt::GenDef { name, template_params, .. }
            if template_params.is_empty() && name.ends_with(']') =>
        {
            Some(name)
        }
        _ => None,
    }
}

/// 具体化の名前の型引数に現れる名前（`Box[dict[str, Dog]]` の `dict` / `str` / `Dog`）。
pub fn type_arg_names(instance: &str) -> BTreeSet<&str> {
    let args = instance.find('[').map_or("", |i| &instance[i..]);
    args.split(|c: char| !(c.is_alphanumeric() || c == '_')).filter(|n| !n.is_empty()).collect()
}

/// `stmts` の最上位で宣言した型の名前（import した名前と具体化は入れない）。
pub fn declared_types(stmts: &[Stmt]) -> HashSet<&str> {
    stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::ClassDef { name, .. }
            | Stmt::TraitDef { name, .. }
            | Stmt::ProtocolDef { name, .. }
            | Stmt::EnumDef { name, .. }
            | Stmt::NewTypeDef { name, .. }
            | Stmt::TagDef { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .filter(|n| !n.ends_with(']'))
        .collect()
}

/// 展開したプログラム `stmts` の、全部の `import` 文の本体をそろえる。戻り値は、モジュールの名前（`.` でつないだもの）→ 末尾の具体化。
/// 具体化がどこにも無ければ何も変えず、空を返す。
pub fn share_instances(stmts: &mut [Stmt]) -> HashMap<String, SharedInstances> {
    let mut found = HashMap::new();
    collect(stmts, &mut found);
    if !found.is_empty() {
        rewrite(stmts, &found);
    }
    found
}

/// 本体の末尾に続く具体化が始まる位置。
fn tail_start(body: &[Stmt]) -> usize {
    body.iter().rposition(|s| instance_name(s).is_none()).map_or(0, |i| i + 1)
}

/// Arrow のモジュールの `import` 文なら、モジュールの名前と本体。
fn arrow_import(st: &Stmt) -> Option<(String, &[Stmt])> {
    match st {
        Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. } if is_arrow_source_lang(lang) => {
            Some((module.join("."), body))
        }
        _ => None,
    }
}

/// `importer`（入口のファイルかモジュールの本体）の `import` 文から具体化を集める。
fn collect(importer: &[Stmt], found: &mut HashMap<String, SharedInstances>) {
    let imports: Vec<_> = importer.iter().filter_map(arrow_import).collect();
    if imports.is_empty() {
        return;
    }
    let mine = declared_types(importer);
    for (module, body) in imports {
        collect(body, found);
        let (own, tail) = body.split_at(tail_start(body));
        if tail.is_empty() {
            continue;
        }
        let theirs = declared_types(own);
        let shared = found.entry(module).or_default();
        for decl in tail {
            let Some(name) = instance_name(decl) else { continue };
            if type_arg_names(name).iter().any(|n| mine.contains(n) && theirs.contains(n)) {
                shared.ambiguous.insert(name.to_string());
            }
            if !shared.decls.iter().any(|d| instance_name(d) == Some(name)) {
                shared.decls.push(decl.clone());
            }
        }
    }
}

fn rewrite(stmts: &mut [Stmt], found: &HashMap<String, SharedInstances>) {
    for st in stmts {
        let (Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. }) = st else { continue };
        if !is_arrow_source_lang(lang) {
            continue;
        }
        rewrite(body, found);
        if let Some(shared) = found.get(&module.join(".")) {
            body.truncate(tail_start(body));
            body.extend(shared.decls.iter().cloned());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 文 1 つのソースを読み、クラスの名前を `name` にする（具体化の名前 `Box[int]` はソースに書けない）。
    fn class(name: &str) -> Stmt {
        let tokens = crate::lexer::Lexer::new("class A:\n    let n: int\n", "t.ar").tokenize();
        let stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("a class");
        let mut st = stmts.into_iter().next().expect("one statement");
        if let Stmt::ClassDef { name: n, .. } = &mut st {
            *n = name.to_string();
        }
        st
    }

    fn import(module: &str, body: Vec<Stmt>) -> Stmt {
        Stmt::Import { lang: "ar-auto".into(), module: vec![module.into()], source_module: None, alias: None, body, bind: None, origin: Default::default() }
    }

    fn names(st: &Stmt) -> Vec<&str> {
        let (_, body) = arrow_import(st).expect("an import");
        body.iter().filter_map(|s| if let Stmt::ClassDef { name, .. } = s { Some(name.as_str()) } else { None }).collect()
    }

    #[test]
    fn every_import_of_a_module_gets_the_same_instances() {
        let nested = import("n", vec![class("N"), import("m", vec![class("Box"), class("Dog"), class("Box[str]"), class("Box[int]")])]);
        let mut stmts = vec![class("Dog"), nested, import("m", vec![class("Box"), class("Dog"), class("Box[int]"), class("Box[Dog]")])];
        let found = share_instances(&mut stmts);
        assert_eq!(names(&stmts[2]), ["Box", "Dog", "Box[str]", "Box[int]", "Box[Dog]"]);
        let (_, n_body) = arrow_import(&stmts[1]).expect("an import");
        assert_eq!(names(&n_body[1]), ["Box", "Dog", "Box[str]", "Box[int]", "Box[Dog]"]);
        assert_eq!(found["m"].ambiguous, HashSet::from(["Box[Dog]".to_string()]));
        assert!(!found.contains_key("n"));
    }

    /// 途中の具体化（後ろにほかの文がある）は、モジュール自身のもので、動かさない。
    #[test]
    fn a_program_without_trailing_instances_is_unchanged() {
        let mut stmts = vec![import("m", vec![class("Box"), class("Box[int]"), class("C")])];
        assert!(share_instances(&mut stmts).is_empty());
        assert_eq!(names(&stmts[0]), ["Box", "Box[int]", "C"]);
    }
}
