// llvm_codegen/public_names.rs — DLL の外へ出す記号に、モジュールの名前を付ける（full_compile_plan.md 5-8・D-16）。
//
//   モジュール `pkg.util` の `f_tl`   →   `ar$pkg.util$f_tl`
//
// 生成コードはモジュールの中だけで一意な名前（`ar_init`・`f_tl` など）を書き、でき上がった IR の公開の名前をここで一度に変える。
// 複数のモジュールの機械語を 1 つの exe にリンクしても（6-7・[`for_linking`]）ぶつからない。読み込む側は `NativeLibWrapper::symbol` が同じ頭を付けて引く。
// モジュールの名前は `.arc` の見出しに書いた名前（`arrow --compile` はファイル名・単独で動くプログラムのビルドはプログラムの中で一意な名前）。
//
// ⚠ 公開の記号は、`internal` / `private` でない定義の全部。

use super::dll_symbol;
use std::collections::HashSet;

/// モジュール `module` の公開の記号の頭。
///
/// 例: `symbol_head("pkg.util")` → `"ar$pkg.util$"`・`symbol_head("三倍")` → `"ar$.e4.b8.89.e5.80.8d$"`
pub(crate) fn symbol_head(module: &str) -> String {
    format!("ar${}$", dll_symbol(module))
}

/// IR `ir` の公開の記号の定義と参照に、モジュール `module` の頭を付ける。もう付いている名前（`AR_REPLACE_LL` で渡した、保存した IR）は変えない。
pub(crate) fn with_module_names(ir: &str, module: &str) -> String {
    let head = symbol_head(module);
    let public: HashSet<&str> = ir.lines().filter_map(public_definition).filter(|n| !n.starts_with(&head)).collect();
    let mut out = String::with_capacity(ir.len() + ir.len() / 16);
    let mut rest = ir;
    // 文字列の定数 `c".."` の中の `@` は名前ではない（`"` は `\22` と書かれるので、閉じる `"` は次の `"`）
    while let Some(at) = rest.find(['@', '"']) {
        let (before, tail) = rest.split_at(at);
        out.push_str(before);
        if tail.starts_with('"') {
            let end = tail[1..].find('"').map_or(tail.len(), |i| i + 2);
            out.push_str(&tail[..end]);
            rest = &tail[end..];
            continue;
        }
        let name = symbol_at(&tail[1..]);
        out.push('@');
        if public.contains(name) {
            out.push_str(&head);
        }
        out.push_str(name);
        rest = &tail[1 + name.len()..];
    }
    out + rest
}

/// exe に直接リンクするオブジェクトの IR（full_compile_plan.md 6-7）: `ir` から `dllexport` を外したものと、公開の記号の名前。
/// ⚠ 付けたままだと、exe が全部の記号を公開する表と `.lib` ができる。
pub(crate) fn for_linking(ir: &str) -> (String, Vec<String>) {
    let mut names = Vec::new();
    let mut out = String::with_capacity(ir.len());
    for line in ir.split_inclusive('\n') {
        let Some(name) = public_definition(line) else {
            out.push_str(line);
            continue;
        };
        names.push(name.to_string());
        match (line.strip_prefix("define dllexport "), line.split_once(" = ")) {
            (Some(rest), _) => {
                out.push_str("define ");
                out.push_str(rest);
            }
            (None, Some((name, value))) if name.starts_with('@') => {
                out.push_str(name);
                out.push_str(" = ");
                out.push_str(value.strip_prefix("dllexport ").unwrap_or(value));
            }
            _ => out.push_str(line),
        }
    }
    (out, names)
}

/// `s` の頭にある、引用符の無い記号の名前。
fn symbol_at(s: &str) -> &str {
    let end = s.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '$' | '.' | '_'))).unwrap_or(s.len());
    &s[..end]
}

/// 行 `line` が公開の関数か大域の定義なら、その名前。
fn public_definition(line: &str) -> Option<&str> {
    let hidden = |s: &str| s.starts_with("internal ") || s.starts_with("private ");
    if let Some(def) = line.strip_prefix("define ") {
        return (!hidden(def)).then(|| def.split_once('@').map(|(_, n)| symbol_at(n))).flatten();
    }
    let (name, value) = line.strip_prefix('@')?.split_once(" = ")?;
    (!hidden(value) && !value.starts_with("external ")).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_public_names_get_the_module() {
        let ir = "@_s0 = private constant [6 x i8] c\"@f_tl\\00\"\n\
                  @ar_globals = dllexport constant { i64, ptr } { i64 1, ptr @_s0 }, align 8\n\
                  define internal i64 @f_impl(i64 %a) {\n  ret i64 %a\n}\n\
                  define dllexport i32 @f_tl(ptr %a) {\n  %r = call i64 @f_impl(i64 1)\n  ret i32 0\n}\n\
                  @t = private constant { ptr, ptr } { ptr @f_tl, ptr @f_tlb }\n";
        let named = with_module_names(ir, "pkg.util");
        assert!(named.contains("c\"@f_tl\\00\""), "{named}");
        assert!(named.contains("@ar$pkg.util$ar_globals = dllexport constant { i64, ptr } { i64 1, ptr @_s0 }"), "{named}");
        assert!(named.contains("define internal i64 @f_impl(") && named.contains("call i64 @f_impl("), "{named}");
        assert!(named.contains("define dllexport i32 @ar$pkg.util$f_tl(ptr %a)"), "{named}");
        assert!(named.contains("{ ptr @ar$pkg.util$f_tl, ptr @f_tlb }"), "{named}");
        // 保存した IR をもう 1 度通しても同じ
        assert_eq!(with_module_names(&named, "pkg.util"), named);
    }

    #[test]
    fn an_object_for_an_exe_exports_nothing() {
        let ir = "@_s0 = private constant [5 x i8] c\" = dllexport \\00\"\n\
                  @ar$m$ar_globals = dllexport constant { i64 } { i64 1 }, align 8\n\
                  define internal i64 @f_impl(i64 %a) {\n  ret i64 %a\n}\n\
                  define dllexport i32 @ar$m$f_tl(ptr %a) {\n  ret i32 0\n}\n";
        let (linked, names) = for_linking(ir);
        assert_eq!(names, ["ar$m$ar_globals", "ar$m$f_tl"]);
        assert!(linked.contains("c\" = dllexport \\00\""), "{linked}");
        assert!(linked.contains("\n@ar$m$ar_globals = constant { i64 } { i64 1 }, align 8\n"), "{linked}");
        assert!(linked.contains("\ndefine i32 @ar$m$f_tl(ptr %a) {\n"), "{linked}");
    }

    #[test]
    fn a_module_name_that_llvm_cannot_write_is_encoded() {
        assert_eq!(symbol_head("3d model"), "ar$.33d.20model$");
    }
}
