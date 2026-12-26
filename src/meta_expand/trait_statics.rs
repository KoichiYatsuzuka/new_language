// meta_expand/trait_statics.rs — 型引数を取る trait の既定のメソッドの `static mut` のキーの型引数を、書き方によらない綴りにする。
//
// `trait Pool[T]` のメソッドの `static mut` は、型引数ごとに 1 つ（open_bugs.md #75）。写しに持たせる型引数（`template_subst::mark_statics`）は
// クラスの基底に書いた綴りなので、別のモジュールの trait を継げる（#38）と、2 つのモジュールの違う `Tag` が同じキーになり、`Tag` と `st.Tag` の
// ように違う綴りで書いた同じ型が別のキーになる。そこで、展開が終わったあとで、名前を「名前@宣言したファイル|」にする:
//
//   class A(st.Pool[Tag])        →  ["Tag@main.ar|"]
//   class B(st.Pool[st.Tag])     →  ["Tag@m/stat.ar|"]
//
// モジュールの名前ではなくファイルで書くのは、`.arc` にコンパイルしたときの入口と、`import` したときのモジュールで、同じ名前にするため
// （生成コードは `ast::static_key` がモジュールからの相対のパスで書く）。

use std::collections::HashMap;

use super::type_names::TypeNames;
use crate::ast::Stmt;
use crate::nested_templates::method_instance_name;
use crate::template_imports::arrow_import;
use crate::template_subst::map_type_names;

/// 最上位の文 `stmts` と、そこから取り込む Arrow のモジュールのクラスの `static mut` のキーを直す。
pub(super) fn canonical(stmts: &mut [Stmt]) {
    if !needed(stmts) {
        return;
    }
    let mut names = TypeNames::default();
    names.scan("", stmts);
    let mut files = HashMap::new();
    collect_files("", stmts, &mut files);
    rewrite("", stmts, &names, &files);
}

/// 型引数に名前を書いた基底か、テンプレートのメソッドの具体化を持つクラスがあるか。
fn needed(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|st| match st {
        Stmt::ClassDef { base_args, body, .. } => {
            base_args.iter().flatten().any(|a| names_a_type(a)) || body.iter().any(|m| method_instance_name(m).is_some())
        }
        _ => arrow_import(st).is_some_and(|(_, _, body)| needed(body)),
    })
}

/// 組み込みでない型の名前を含むか。
fn names_a_type(arg: &str) -> bool {
    let mut found = false;
    map_type_names(arg, |w| {
        found |= !built_in(w);
        String::new()
    });
    found
}

/// 組み込みの型・例外の名前か、数か。
fn built_in(word: &str) -> bool {
    use crate::type_check::InferredType as T;
    let numeric = word.starts_with(|c: char| c.is_ascii_digit());
    numeric || crate::builtin_names::is_builtin_exception(word) || T::from_ann(word).is_some_and(|t| !matches!(t, T::NamedInstance(_) | T::Unresolved))
}

/// モジュールの名前 → 宣言したファイル。
fn collect_files(module: &str, stmts: &[Stmt], files: &mut HashMap<String, String>) {
    if files.contains_key(module) {
        return;
    }
    let file = stmts.iter().filter(|st| arrow_import(st).is_none()).find_map(|st| st.position()).map(|s| s.file.to_string());
    files.insert(module.to_string(), file.unwrap_or_default());
    for st in stmts {
        if let Some((_, path, body)) = arrow_import(st) {
            collect_files(&path.join("."), body, files);
        }
    }
}

fn rewrite(module: &str, stmts: &mut [Stmt], names: &TypeNames, files: &HashMap<String, String>) {
    for st in stmts {
        match st {
            Stmt::ClassDef { base_args, body, .. } => {
                // テンプレートのメソッドの具体化（`conv[Tag]`）には、それを置いたクラスのモジュールでの綴りが付いている。trait の既定の
                // メソッドの具体化は、実装する別々のモジュールのクラスが同じ変数を持つ（open_bugs.md #36）
                for m in body.iter_mut().filter(|m| method_instance_name(m).is_some()) {
                    crate::ast_rewrite::in_stmt(&mut Every(&|a| spelled(a, module, names, files)), m);
                }
                for args in base_args.iter().filter(|args| args.iter().any(|a| names_a_type(a))) {
                    let mut key = Key { written: args, canonical: args.iter().map(|a| spelled(a, module, names, files)).collect() };
                    body.iter_mut().for_each(|m| crate::ast_rewrite::in_stmt(&mut key, m));
                }
            }
            Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. } if crate::module_path::is_arrow_source_lang(lang) => {
                rewrite(&module.join("."), body, names, files);
            }
            _ => {}
        }
    }
}

/// 型引数 `arg` の中の名前を、宣言したファイルつきにしたもの。
fn spelled(arg: &str, module: &str, names: &TypeNames, files: &HashMap<String, String>) -> String {
    map_type_names(arg, |w| {
        if built_in(w) {
            return w.to_string();
        }
        // どの宣言か分からない名前（REPL の前のブロックのクラスなど）は、今のモジュールのもの
        let (home, name) = names.declared_in(module, w).unwrap_or_else(|| (module.to_string(), w.to_string()));
        match files.get(&home) {
            Some(file) => format!("{name}@{file}|"),
            // 外部言語のモジュールの型
            None => format!("{home}.{name}"),
        }
    })
}

/// 全部の型引数を書き直す。
struct Every<'a>(&'a dyn Fn(&str) -> String);

impl crate::ast_rewrite::Rewriter for Every<'_> {
    fn stmt(&mut self, st: &mut Stmt) {
        if let Stmt::Static(.., Some(args)) = st {
            args.iter_mut().for_each(|a| *a = (self.0)(a));
        }
    }
}

struct Key<'a> {
    written: &'a [String],
    canonical: Vec<String>,
}

impl crate::ast_rewrite::Rewriter for Key<'_> {
    fn stmt(&mut self, st: &mut Stmt) {
        if let Stmt::Static(.., Some(args)) = st {
            if args == self.written {
                *args = self.canonical.clone();
            }
        }
    }
}
