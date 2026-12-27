// type_check/registry/entry_types.rs — 入口のファイルの型と外部言語のスタブの型のうち、取り込んだモジュールの型と名前がぶつかるものの登録
// （open_bugs.md の #101 / #107）。
//
// 型レジストリは入口のファイルの型を素の名前で持ち、名前を引くたびに今の文脈で引き直す。`core` にも `Tag` があるとき、入口のファイルの
// `Tag` を `core.first[Tag](..)` と渡すと、`core` の本体の検査の中では 2 つを書き分けられない。そこで、その型だけを `__entry__.Tag` の名前で
// 登録し、入口のファイルの `Tag` はそこへ引き直す（`from tags import Tag` した名前が `tags.Tag` を指すのと同じ仕組み）。
//
// エラーの文面・注釈テーブル・エディタの表示では、書いた名前に戻す（`module_path::shown_type`）。
//
// 外部言語のスタブ（C# / JS / C++ / Rust）の型も、素の名前で持つ。取り込んだモジュールのテンプレートへ `cs_probe` の `Person` を渡したら、
// そのスタブのモジュールの型は、Python のモジュールの型と同じくモジュールの名前で修飾して（`cs_probe.Person`）登録する。スタブの型と同じ名前の
// 型が、このプログラムのほかの所（入口のファイル・取り込んだモジュール・別のスタブ）にあるときも同じ（#108・[`clashing_stubs`]）。

use std::collections::{HashMap, HashSet};

use super::builder::{ambiguous_stub_names, is_arrow_source_lang, names_types_by_module, stub_names, TypeRegistryBuilder};
use super::TypeRegistry;
use crate::ast::Stmt;
use crate::module_path::{builtin_name, clashing_entry_type, strip_absolute, type_module_name, ABSOLUTE_PREFIX, CLASHING_ENTRY_SEGMENT};
use crate::nested_templates::{class_like, method_instance_name};
use crate::template_imports::{arrow_import, instance_decl_name};
use crate::template_subst::{subst_stmts, subst_type};
use crate::type_check::types::InferredType;

/// 入口のファイルの文を集める。別の名前で登録する型は [`clashing_entry_types`] と [`passed_stubs`]。
pub(in crate::type_check) fn collect_entry(builder: &mut TypeRegistryBuilder, stmts: &[Stmt]) {
    builder.qualified_stubs = passed_stubs(stmts);
    builder.qualified_stubs.extend(clashing_stubs(stmts));
    if !builder.qualified_stubs.is_empty() {
        let own: HashSet<&str> = stmts.iter().filter_map(declared_type_name).collect();
        let ambiguous = ambiguous_stub_names(stmts, &builder.qualified_stubs);
        for st in stmts {
            for (name, q) in stub_names(st, &builder.qualified_stubs) {
                if !own.contains(name.as_str()) && !ambiguous.contains(&name) {
                    builder.reg.scopes.table_mut(0).names.entry(name).or_insert(q);
                }
            }
        }
    }
    let builtins = passed_builtins(stmts);
    if !builtins.is_empty() {
        let own: HashSet<&str> = stmts.iter().filter_map(declared_type_name).collect();
        register_passed_builtins(&mut builder.reg, &builtins, &own);
    }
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
    let mut found = HashMap::new();
    if crate::module_path::entry_is_module() {
        return found;
    }
    each_absolute_arg(stmts, &mut |path| {
        if let Some(word) = path.strip_prefix(CLASHING_ENTRY_SEGMENT).and_then(|p| p.strip_prefix('.')) {
            found.insert(word.to_string(), strip_absolute(&clashing_entry_type(word)).into_owned());
        }
    });
    found
}

/// 同じ名前の型を宣言したモジュールのテンプレートへ渡した組み込みの型（例外・`enum`・`new_type`・protocol）の名前（open_bugs.md の #160・#173）。展開器が、具体化の名前に
/// `__mod__.__builtins__.KeyError` と書いたもの。
fn passed_builtins(stmts: &[Stmt]) -> Vec<String> {
    let mut found = std::collections::BTreeSet::new();
    each_absolute_arg(stmts, &mut |path| found.extend(builtin_name(path).map(str::to_string)));
    found.into_iter().collect()
}

/// 組み込みの型 `names` を、`__builtins__.KeyError` の名前で登録し直す（open_bugs.md の #160・#173）。組み込みの型だけを
/// 載せたレジストリで呼ぶ。`main_own` は、そのうち入口のファイルが同じ名前の型を宣言しているもの（そこでは素の名前がその宣言を指す）。
fn register_passed_builtins(reg: &mut TypeRegistry, names: &[String], main_own: &HashSet<&str>) {
    for n in names {
        let q = format!("{}.{n}", crate::module_path::BUILTIN_SEGMENT);
        reg.known_class_names.insert(q.clone());
        copy_entry(&mut reg.class_bases, &q, n);
        copy_entry(&mut reg.class_field_details, &q, n);
        copy_entry(&mut reg.class_fields, &q, n);
        copy_entry(&mut reg.new_type_originals, &q, n);
        copy_entry(&mut reg.known_protocols, &q, n);
        copy_entry(&mut reg.template_params, &q, n);
        if reg.builtin_protocols.contains(n) {
            reg.builtin_protocols.insert(q.clone());
        }
        // `enum` のメンバーは、その `enum` の型の値
        if let Some(members) = reg.enum_members.get(n) {
            let members = members.keys().map(|m| (m.clone(), InferredType::NamedInstance(q.clone()))).collect();
            reg.enum_members.insert(q.clone(), members);
        }
        if main_own.contains(n.as_str()) {
            reg.scopes.table_mut(0).names.insert(n.clone(), n.clone());
        }
        reg.passed_builtins.insert(n.clone(), q);
    }
    for b in reg.class_bases.values_mut().flatten() {
        if let Some(q) = reg.passed_builtins.get(b) {
            *b = q.clone();
        }
    }
}

/// 表の `from` の行を `to` の名前でも引けるようにする。
fn copy_entry<V: Clone>(table: &mut HashMap<String, V>, to: &str, from: &str) {
    if let Some(v) = table.get(from).cloned() {
        table.insert(to.to_string(), v);
    }
}

/// 型をモジュールの名前で修飾して登録する、外部言語のスタブのモジュール（open_bugs.md の #107）。展開器が、具体化の名前に
/// `__mod__.cs_probe.Person` と書いたもの（[`clashing_entry_types`] と同じ）。
fn passed_stubs(stmts: &[Stmt]) -> HashSet<String> {
    fn stubs(body: &[Stmt], found: &mut HashSet<String>, seen: &mut HashSet<String>) {
        for st in body {
            let (Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. }) = st else { continue };
            if !names_types_by_module(lang) {
                found.insert(type_module_name(module));
            } else if is_arrow_source_lang(lang) && seen.insert(module.join(".")) {
                stubs(body, found, seen);
            }
        }
    }
    let mut named = HashSet::new();
    each_absolute_arg(stmts, &mut |path| {
        if let Some((module, _)) = path.rsplit_once('.') {
            named.insert(module.to_string());
        }
    });
    if named.is_empty() {
        return named;
    }
    let mut found = HashSet::new();
    stubs(stmts, &mut found, &mut HashSet::new());
    found.retain(|m| named.contains(m));
    found
}

/// 型をモジュールの名前で修飾して登録する、外部言語のスタブのモジュールのうち、同じ名前の型がほかにもあるもの（open_bugs.md の #108・
/// 利用者の決定 2026-12-26: どの言語でも別の型）。ほかの型とは、入口のファイルと取り込んだ Arrow のモジュールの最上位で宣言した型、そこで
/// `from m import X` した名前、別のスタブのクラス。
///
/// ⚠ 以前は両方を素の名前で登録していたので、後から集めた宣言が前のものに混ざり、`cs_probe` の `Person` に自分の `Person` のメンバーを求めた。
fn clashing_stubs(stmts: &[Stmt]) -> HashSet<String> {
    #[derive(Default)]
    struct Names {
        own: HashSet<String>,
        stubs: std::collections::BTreeMap<String, HashSet<String>>,
        seen: HashSet<String>,
    }
    fn walk(body: &[Stmt], out: &mut Names) {
        for st in body {
            out.own.extend(declared_type_name(st).filter(|n| !n.contains('[')).map(str::to_string));
            let (Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. }) = st else { continue };
            if !names_types_by_module(lang) {
                let classes = body.iter().filter_map(declared_type_name).map(str::to_string);
                out.stubs.entry(type_module_name(module)).or_default().extend(classes);
                continue;
            }
            if let Stmt::FromImport { names, .. } = st {
                out.own.extend(names.iter().map(|(orig, alias)| alias.as_ref().unwrap_or(orig).clone()));
            }
            if is_arrow_source_lang(lang) && out.seen.insert(module.join(".")) {
                walk(body, out);
            }
        }
    }
    let mut found = Names::default();
    walk(stmts, &mut found);
    let in_other_stub = |module: &str, class: &String| found.stubs.iter().any(|(m, classes)| m != module && classes.contains(class));
    let clashes = |module: &str, classes: &HashSet<String>| classes.iter().any(|c| found.own.contains(c) || in_other_stub(module, c));
    found.stubs.iter().filter(|(m, classes)| clashes(m, classes)).map(|(m, _)| m.clone()).collect()
}

/// 具体化の型引数のうち、どのモジュールからも同じ型を指す綴り（[`ABSOLUTE_PREFIX`]）の続き（`cs_probe.Person`）を順に渡す。
///
/// 最上位の具体化は名前に、クラスの本体の具体化（`conv[Tag]`・open_bugs.md の #36）は型注釈にある（名前は、書き方によらない別の綴り）。
fn each_absolute_arg(body: &[Stmt], f: &mut impl FnMut(&str)) {
    let mut each_in = |text: &str| {
        for (at, prefix) in text.match_indices(ABSOLUTE_PREFIX) {
            let rest = &text[at + prefix.len()..];
            f(&rest[..rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.'))).unwrap_or(rest.len())]);
        }
    };
    for st in body {
        instance_decl_name(st).into_iter().for_each(&mut each_in);
        let methods = class_like(st).map_or(&[][..], |(_, members)| members);
        for m in methods.iter().filter(|m| method_instance_name(m).is_some()) {
            crate::template_subst::annotations_of(m).iter().for_each(|a| each_in(a));
        }
    }
    for (_, _, inner) in body.iter().filter_map(arrow_import) {
        each_absolute_arg(inner, f);
    }
}

/// 型の宣言なら、その名前。
fn declared_type_name(st: &Stmt) -> Option<&str> {
    match st {
        Stmt::ClassDef { name, .. }
        | Stmt::TraitDef { name, .. }
        | Stmt::ProtocolDef { name, .. }
        | Stmt::EnumDef { name, .. }
        | Stmt::NewTypeDef { name, .. } => Some(name),
        _ => None,
    }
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
