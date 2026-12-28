// llvm_codegen/src_names.rs — 送出の箇所（`ArRaiseSite`）に書くファイル名と、それを読み込む側へ知らせる表 `ar_src_names`
// （full_compile_plan.md 2-3）。
//
// `.arc` は作った場所と違う場所で読まれるので、エラーに出すファイル名（`e.file`・トレースバック）は読み込む側しか知らない。生成コードは
// `<compiled:名前>` を書き、その定数のポインタを `ar_src_names`（`{ i64 数, [数 x { ptr, i64 }] }`）として外へ出す。読み込む側
// （`exec/native_module.rs`）が、ポインタごとに表示名（`arrow x.ar` で走らせたときと同じ `x.ar`）を覚え、箇所を読む所
// （`native_api::site_file`）が引く。
//
// ⚠ 箇所の形は変えていないので、この表を出さない前の arrow の `.arc` は、以前と同じ `<compiled:名前>` のまま読める。

use crate::module_path::{self, STD_LIB};
use std::path::{Component, Path};

const HEAD: &str = "<compiled:";

/// 箇所に書くファイル名。`src_file` はコンパイルしているモジュール、`file` は箇所のファイル（どちらも構文解析に渡したファイル名）。
///
/// - 同じファイル … `<compiled:拡張子を除いた名前>`
/// - ほかの `.ar`（import したモジュールのメタ関数が置いたコード）… `<compiled:モジュールのフォルダからの相対のパス>`
/// - 付属の標準ライブラリのファイル … `<compiled:std_lib:その中での相対のパス>`（`arrow.exe` の場所は書かない。読み込む側の `std_lib` を指す）
/// - `.ar` / `.arc` でない名前（`<stdin>` など）… そのまま
///
/// 例: `baked_name("a/run.ar", "a/lib/m.ar")` → `<compiled:lib/m>`
pub(super) fn baked_name(src_file: &str, file: &str) -> String {
    let path = Path::new(file);
    let stem = || path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    if src_file.is_empty() || src_file == file {
        return format!("{HEAD}{}>", stem());
    }
    if !path.extension().is_some_and(|e| e == "ar" || e == "arc") {
        return file.to_string();
    }
    let dir = module_path::absolute(Path::new(src_file).parent().unwrap_or(Path::new("")));
    let target = module_path::absolute(path).with_extension("");
    let slashed = |parts: &[Component]| parts.iter().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
    if let Some(rel) = module_path::std_lib_file(&target, &dir) {
        return format!("{HEAD}{STD_LIB}:{}>", slashed(&rel.components().skip(1).collect::<Vec<_>>()));
    }
    let (d, t): (Vec<Component>, Vec<Component>) = (dir.components().collect(), target.components().collect());
    let common = d.iter().zip(&t).take_while(|(a, b)| a == b).count();
    if common == 0 {
        // 別のドライブ: 相対にできないので絶対パス（[`shown_name`] はそのまま使う）
        return format!("{HEAD}{}>", target.display());
    }
    format!("{HEAD}{}{}>", "../".repeat(d.len() - common), slashed(&t[common..]))
}

/// 書いてある名前 `baked` を、表示名 `module_file` で読み込んだモジュールの表示名に直す。[`baked_name`] の形でなければ `None`。
///
/// 例: `shown_name("<compiled:lib/m>", "a/run.ar")` → `a/lib/m.ar`
pub(crate) fn shown_name(baked: &str, module_file: &str) -> Option<String> {
    // テンプレートの具体化の `static mut` のセルのキー（`<compiled:m>[int]`・`ast::static_key`）
    if let Some((file, args)) = baked.split_once(">[") {
        let args = crate::ast::map_key_files(args, |file| shown_name(file, module_file).unwrap_or_else(|| file.to_string()));
        return shown_name(&format!("{file}>"), module_file).map(|file| format!("{file}[{args}"));
    }
    let rel = baked.strip_prefix(HEAD)?.strip_suffix('>')?;
    let module = Path::new(module_file);
    if module.file_stem().is_some_and(|s| s.to_string_lossy() == rel) {
        return Some(module_file.to_string());
    }
    if let Some(rel) = rel.strip_prefix(STD_LIB).and_then(|r| r.strip_prefix(':')) {
        let home = crate::import_fs::std_lib_home().unwrap_or(Path::new(""));
        return Some(format!("{}.ar", module_path::normalize(&home.join(STD_LIB).join(rel)).display()));
    }
    let path = module_path::normalize(&module.parent().unwrap_or(Path::new("")).join(rel));
    Some(format!("{}.ar", path.display()))
}

/// `ar_src_names` の IR。`names` は（定数のポインタ `ptr @_sN`, 長さ）。箇所が無ければ空。
pub(super) fn src_names_ir(names: &[(String, usize)], export: &str) -> String {
    name_table_ir("ar_src_names", names, export)
}

/// DLL の外へ出す文字列の表 `symbol`（`{ i64 数, [数 x { ptr, i64 }] }`）の IR。`names` は（定数のポインタ `ptr @_sN`, 長さ）。無ければ空。`export` は `Target::export_attr`。
pub(super) fn name_table_ir(symbol: &str, names: &[(String, usize)], export: &str) -> String {
    if names.is_empty() {
        return String::new();
    }
    let n = names.len();
    let entries: Vec<String> = names.iter().map(|(p, len)| format!("{{ ptr, i64 }} {{ {p}, i64 {len} }}")).collect();
    format!(
        "@{symbol} = {}constant {{ i64, [{n} x {{ ptr, i64 }}] }} {{ i64 {n}, [{n} x {{ ptr, i64 }}] [{}] }}, align 8\n",
        export,
        entries.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::{baked_name, shown_name};

    #[test]
    fn a_file_of_the_standard_library_is_the_one_of_the_arrow_that_reads_it() {
        let home = crate::import_fs::std_lib_home().expect("this repository has std_lib/");
        let file = home.join("std_lib").join("class_tools").join("__init__.ar").display().to_string();
        assert_eq!(baked_name("a/run.ar", &file), "<compiled:std_lib:class_tools/__init__>");
        assert_eq!(shown_name("<compiled:std_lib:class_tools/__init__>", "x/run.ar"), Some(file));
    }

    #[test]
    fn a_name_is_baked_relative_to_the_module_and_shown_where_it_is_loaded() {
        assert_eq!(baked_name("a/run.ar", "a/run.ar"), "<compiled:run>");
        assert_eq!(baked_name("a/run.ar", "a/lib/m.ar"), "<compiled:lib/m>");
        assert_eq!(baked_name("a/run.ar", "lib/m.ar"), "<compiled:../lib/m>");
        assert_eq!(baked_name("a/run.ar", "<stdin>"), "<stdin>");

        assert_eq!(shown_name("<compiled:run>", "x/run.ar").as_deref(), Some("x/run.ar"));
        // 表示名の区切りは、読み込む側のパスの書き方（OS の区切り）
        let p = |parts: &[&str]| parts.iter().collect::<std::path::PathBuf>().display().to_string();
        assert_eq!(shown_name("<compiled:lib/m>", "x/run.ar"), Some(p(&["x", "lib", "m.ar"])));
        assert_eq!(shown_name("<compiled:../lib/m>", "x/run.ar"), Some(p(&["lib", "m.ar"])));
        assert_eq!(shown_name("<stdin>", "x/run.ar"), None);
        // `static mut` のキーの型引数の、型を宣言したファイル
        let key = format!("{}[{}]", p(&["x", "lib", "m.ar"]), format!("list[Tag@{}|], int, Tag@x/run.ar|", p(&["x", "lib", "m.ar"])));
        assert_eq!(shown_name("<compiled:lib/m>[list[Tag@<compiled:lib/m>|], int, Tag@<compiled:run>|]", "x/run.ar"), Some(key));
    }
}
