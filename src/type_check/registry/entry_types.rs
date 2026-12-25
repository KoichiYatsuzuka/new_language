// type_check/registry/entry_types.rs — 入口のファイルの型のうち、取り込んだモジュールの型と名前がぶつかるものの登録（open_bugs.md の #101）。
//
// 型レジストリは入口のファイルの型を素の名前で持ち、名前を引くたびに今の文脈で引き直す。`core` にも `Tag` があるとき、入口のファイルの
// `Tag` を `core.first[Tag](..)` と渡すと、`core` の本体の検査の中では 2 つを書き分けられない。そこで、その型だけを `__entry__.Tag` の名前で
// 登録し、入口のファイルの `Tag` はそこへ引き直す（`from tags import Tag` した名前が `tags.Tag` を指すのと同じ仕組み）。
//
// エラーの文面・注釈テーブル・エディタの表示では、書いた名前に戻す（`module_path::shown_type`）。

use std::collections::HashMap;

use super::builder::TypeRegistryBuilder;
use crate::ast::Stmt;
use crate::module_path::{clashing_entry_type, strip_absolute};
use crate::template_imports::{arrow_import, imports_holding_instances, instance_decl_name};
use crate::template_subst::{subst_stmts, subst_type};

/// 入口のファイルの文を集める。名前がぶつかる型（[`clashing_entry_types`]）は、別の名前で登録する。
pub(in crate::type_check) fn collect_entry(builder: &mut TypeRegistryBuilder, stmts: &[Stmt]) {
    let clashing = clashing_entry_types(stmts);
    if clashing.is_empty() {
        return builder.collect(stmts);
    }
    builder.reg.scopes.table_mut(0).names.extend(clashing.clone());
    // 注釈テーブルの型は書いたままの名前を持つ（モジュールのクラスと同じ・`TypeRegistryBuilder::collect_class`）
    let classes = stmts.iter().filter_map(|st| if let Stmt::ClassDef { name, .. } = st { Some(name) } else { None });
    builder.reg.arrow_class_names.extend(classes.filter(|n| clashing.contains_key(*n)).cloned());
    builder.collect(&rename_entry_types(stmts, &clashing));
}

/// 入口のファイルの型のうち、別の名前（`__entry__.Tag`）で登録するもの → その名前（open_bugs.md の #101）。
///
/// 展開器が、取り込んだモジュールにも同じ名前の型がある入口のファイルの型をテンプレートへ渡すと、具体化の名前に
/// `__mod__.__entry__.Tag` と書く（`meta_expand::type_names`）。それを読む。ほかの型は今までどおり素の名前。
fn clashing_entry_types(stmts: &[Stmt]) -> HashMap<String, String> {
    fn note(body: &[Stmt], prefix: &str, found: &mut HashMap<String, String>) {
        for name in body.iter().filter_map(instance_decl_name) {
            for (at, _) in name.match_indices(prefix) {
                let word: String = name[at + prefix.len()..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                found.insert(word.clone(), strip_absolute(&clashing_entry_type(&word)).into_owned());
            }
        }
        for st in imports_holding_instances(body) {
            note(arrow_import(st).expect("an Arrow import").2, prefix, found);
        }
    }
    let mut found = HashMap::new();
    note(stmts, &clashing_entry_type(""), &mut found);
    found
}

/// 入口のファイルの文 `stmts` の、宣言と型注釈の中の `clashing` の型を登録する名前にした写し（`builder::qualify_module_body` と同じく、
/// 収集パスが読むだけ）。具体化の名前は `TypeRegistryBuilder::collect_instance` が引き直すので、そのまま。
fn rename_entry_types(stmts: &[Stmt], clashing: &HashMap<String, String>) -> Vec<Stmt> {
    let renamed = |st: &Stmt| {
        if matches!(st, Stmt::Import { .. } | Stmt::FromImport { .. }) {
            return st.clone();
        }
        let mut st = subst_stmts(std::slice::from_ref(st), clashing).pop().unwrap_or_else(|| st.clone());
        if let Stmt::ClassDef { name, .. }
        | Stmt::TraitDef { name, .. }
        | Stmt::ProtocolDef { name, .. }
        | Stmt::EnumDef { name, .. }
        | Stmt::NewTypeDef { name, .. } = &mut st
        {
            if let Some(q) = clashing.get(name) {
                *name = q.clone();
            }
        }
        if let Stmt::ClassDef { bases, .. } = &mut st {
            for b in bases.iter_mut() {
                *b = subst_type(b, clashing);
            }
        }
        st
    };
    stmts.iter().map(renamed).collect()
}
