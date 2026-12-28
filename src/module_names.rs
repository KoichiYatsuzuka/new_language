// module_names.rs — `import` 文が束縛した名前のうち、モジュールを指すもの（`^p.Engine` の `p`・metafn_env_plan.md D-14）。

use std::collections::HashMap;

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

/// 名前がモジュールを指すか。パーサが `^p.Engine` の `p.` を、メタ情報の射影でなく宣言の名前と読むために使う。
#[derive(Default, Clone)]
pub(crate) struct ModuleNames {
    /// 読み込んだモジュール → その `import` 文が束縛した名前
    by_module: HashMap<Vec<String>, HashMap<String, Points>>,
    /// 今のファイルの `import` 文が束縛した名前
    bound: HashMap<String, Points>,
}

/// `import` 文が束縛した名前の指すもの。
#[derive(Clone)]
enum Points {
    Module(Vec<String>),
    /// モジュールの中の名前（`from a import b`）。モジュールなのは、サブモジュールか、`a` が `import` したモジュールのとき
    In(Vec<String>, String),
}

impl Points {
    fn of(st: &Stmt) -> Vec<(String, Points)> {
        match st {
            Stmt::Import { bind: Some(b), .. } => vec![(b.name.clone(), Points::Module(b.module.clone()))],
            Stmt::FromImport { module, names, .. } => {
                names.iter().map(|(orig, alias)| (alias.as_ref().unwrap_or(orig).clone(), Points::In(module.clone(), orig.clone()))).collect()
            }
            _ => Vec::new(),
        }
    }
}

impl ModuleNames {
    /// 最上位の `import` 文 `st` を読み込む（ほかの文なら何もしない）。
    pub(crate) fn note(&mut self, st: &Stmt) {
        if let Some(m) = module_of(st) {
            self.load(m);
            self.bound.extend(Points::of(st));
        }
    }

    fn load(&mut self, m: Module) {
        if self.by_module.contains_key(m.name) {
            return;
        }
        let imports = || m.body.iter().filter(|st| module_of(st).is_some());
        self.by_module.insert(m.name.to_vec(), imports().flat_map(Points::of).collect());
        imports().filter_map(module_of).for_each(|m| self.load(m));
    }

    /// `path`（`p`・`a.b`）がモジュールか。
    pub(crate) fn is_module(&self, path: &str) -> bool {
        let mut words = path.split('.');
        let first = words.next().and_then(|w| self.target(self.bound.get(w)?, FUEL));
        words.fold(first, |m, w| self.below(&m?, w, FUEL)).is_some()
    }

    fn target(&self, p: &Points, fuel: usize) -> Option<Vec<String>> {
        match p {
            Points::Module(m) => Some(m.clone()),
            Points::In(m, name) => self.below(m, name, fuel.checked_sub(1)?),
        }
    }

    /// モジュール `m` の名前 `name` が指すモジュール。
    fn below(&self, m: &[String], name: &str, fuel: usize) -> Option<Vec<String>> {
        if let Some(p) = self.by_module.get(m).and_then(|names| names.get(name)) {
            return self.target(p, fuel);
        }
        let sub: Vec<String> = m.iter().cloned().chain([name.to_string()]).collect();
        self.by_module.contains_key(&sub).then_some(sub)
    }
}
