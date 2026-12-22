use super::*;
use crate::ast::Stmt;
use crate::type_check::builtins::{declared_names, is_conversion, type_decls};

/// protocol の表は `builtins.ars` の宣言と、名前・型引数の個数・順序まで同じ。
#[test]
fn protocols_match_the_declarations() {
    let declared: Vec<(String, usize)> = type_decls()
        .into_iter()
        .filter_map(|s| match s {
            Stmt::ProtocolDef { name, template_params, .. } => Some((name, template_params.len())),
            _ => None,
        })
        .collect();
    let table: Vec<(String, usize)> = BUILTIN_PROTOCOLS.iter().map(|(n, a)| (n.to_string(), *a)).collect();
    assert_eq!(table, declared);
}

/// 小文字の型の名前は、型の表（`InferredType::from_ann`）の答えと同じ。表の名前・宣言した全部の関数・補完に出す型・C ABI の型・
/// 型の名前に似た名前で見る。
#[test]
fn lowercase_type_names_match_from_ann() {
    let mut names: Vec<String> = declared_names();
    names.extend(LOWERCASE_TYPE_NAMES.iter().map(|n| n.to_string()));
    names.extend(crate::type_check::BUILTIN_TYPE_NAMES.iter().map(|t| t.name.to_string()));
    names.extend(crate::ast::C_ABI_TYPES.iter().map(|(n, _)| n.to_string()));
    names.extend(["function", "functional", "generator", "module", "ndarray", "dtype", "list2", "int128"].map(String::from));
    for n in names.iter().filter(|n| n.starts_with(|c: char| c.is_ascii_lowercase())) {
        assert_eq!(is_lowercase_type_name(n), is_conversion(n), "`{n}`");
    }
}
