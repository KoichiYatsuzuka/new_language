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
// クラスの本体に置いたテンプレートのメソッドの具体化（`conv[int]`）も、同じ並びにそろえる。
//
// ⚠ 具体化は、モジュールを最初に読み込んだときに全部定義する（そろえなければ、2 回目からの `import` で足りないものを定義する・
//   `define_missing_instances`）。

use std::collections::HashMap;

use crate::ast::Stmt;
use crate::module_path::is_arrow_source_lang;
use crate::nested_templates::{class_like, method_instance_name};

/// モジュールの本体の末尾に置く具体化。
#[derive(Clone, Debug, Default)]
pub struct SharedInstances {
    /// 具体化の宣言（`import` 文をたどった順・名前は 1 回ずつ）。モジュール自身の具体化も、本体の末尾にあれば入る
    pub decls: Vec<Stmt>,
    /// クラス・trait・protocol の名前と、その本体に置いたテンプレートのメソッドの具体化（open_bugs.md #36）。持つものだけ
    pub methods: Vec<(String, Vec<Stmt>)>,
}

impl SharedInstances {
    /// モジュールの本体 `body` のクラスの、テンプレートのメソッドの具体化を、[`Self::methods`] のとおり（名前と順）にする。`copy` は、足す
    /// ものの写しを作る。
    pub(crate) fn set_methods(&self, body: &mut [Stmt], mut copy: impl FnMut(&Stmt) -> Stmt) {
        for st in body {
            let Some((name, _)) = class_like(st) else { continue };
            let wanted = self.methods.iter().find(|(c, _)| c == name).map_or(&[][..], |(_, ms)| ms);
            let (Stmt::ClassDef { body, .. } | Stmt::TraitDef { body, .. } | Stmt::ProtocolDef { body, .. }) = st else {
                unreachable!("checked above")
            };
            let (own, mut members): (Vec<Stmt>, _) = std::mem::take(body).into_iter().partition(|m| method_instance_name(m).is_some());
            for w in wanted {
                let own = own.iter().find(|m| method_instance_name(m) == method_instance_name(w));
                members.push(own.cloned().unwrap_or_else(|| copy(w)));
            }
            *body = members;
        }
    }

    /// 検査し終えたモジュールの本体 `body` に残っていない具体化（使わないクラスに置いたもの・`type_check::method_instances`）を除く。
    pub(crate) fn keep_methods_in(&mut self, body: &[Stmt]) {
        for (class, methods) in &mut self.methods {
            let kept: Vec<&str> = body
                .iter()
                .filter_map(class_like)
                .filter(|(c, _)| c == class)
                .flat_map(|(_, members)| members.iter().filter_map(method_instance_name))
                .collect();
            methods.retain(|m| method_instance_name(m).is_some_and(|n| kept.contains(&n)));
        }
    }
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
    for (module, body) in importer.iter().filter_map(arrow_import) {
        collect(body, found);
        let tail = &body[tail_start(body)..];
        let methods = body.iter().filter_map(class_like).any(|(_, members)| members.iter().any(|m| method_instance_name(m).is_some()));
        if tail.is_empty() && !methods {
            continue;
        }
        let shared = found.entry(module).or_default();
        for (class, members) in body.iter().filter_map(class_like) {
            for m in members.iter().filter(|m| method_instance_name(m).is_some()) {
                let at = shared.methods.iter().position(|(c, _)| c == class).unwrap_or_else(|| {
                    shared.methods.push((class.to_string(), Vec::new()));
                    shared.methods.len() - 1
                });
                let all = &mut shared.methods[at].1;
                if !all.iter().any(|a| method_instance_name(a) == method_instance_name(m)) {
                    all.push(m.clone());
                }
            }
        }
        for decl in tail {
            let Some(name) = instance_name(decl) else { continue };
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
            shared.set_methods(body, Stmt::clone);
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
