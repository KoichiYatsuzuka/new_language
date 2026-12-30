// module_names.rs — `import` 文が読み込んだモジュール（metafn_env_plan.md D-14）。

use crate::ast::Stmt;

/// `import` 文が読み込んだモジュール。
#[derive(Clone, Copy)]
pub(crate) struct Module<'a> {
    pub(crate) lang: &'a str,
    pub(crate) name: &'a [String],
    pub(crate) body: &'a [Stmt],
}

/// `import` 文なら、読み込んだモジュール。外部言語のもの（`import[py]` など）の本体は、スタブの宣言。
pub(crate) fn module_of(st: &Stmt) -> Option<Module<'_>> {
    match st {
        Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. } => Some(Module { lang, name: module, body }),
        _ => None,
    }
}

/// 再エクスポートとパッケージをたどる段数の上限（循環に備える）。
pub(crate) const FUEL: usize = 32;
