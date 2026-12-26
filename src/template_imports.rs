// template_imports.rs — `import` 文が束縛する名前のうち、テンプレート（`class Box[T]` / `fn f[T]` / `gen g[T]`）か trait を指すもの。
//
// trait は、別のモジュールの trait を継ぐクラス（`class D(tm.Named)`・open_bugs.md #38）のためにパーサが使う（`trait_home.rs`）。
//
// パーサ（`c.Box[int]` を具体化として読む・`Parser::known_templates`）と、展開時の単相化（`meta_expand::monomorph`・具体化を
// 置くモジュールを決める）が同じ答えを使う（open_bugs.md の #81・2026-12-23）。以前は単相化だけが、`import` した本体に直に
// 書いたテンプレートだけを見ていて、再エクスポート（`from wrapper import Box`）とパッケージのモジュール（`pkg.sub.Box[int]`）は
// 具体化されず、パーサは `c.Box[int].of(3)` を添字として読んでいた。

use std::collections::BTreeMap;
use std::rc::Rc;

use crate::ast::Stmt;
use crate::trait_home::TraitHome;

/// 最上位の文がテンプレートの宣言（型パラメータ付きの `class` / `fn` / `gen`）なら、その名前。
pub(crate) fn template_decl_name(st: &Stmt) -> Option<&str> {
    match st {
        Stmt::ClassDef { name, template_params, .. }
        | Stmt::FnDef { name, template_params, .. }
        | Stmt::GenDef { name, template_params, .. }
            if !template_params.is_empty() =>
        {
            Some(name)
        }
        _ => None,
    }
}

/// 単相化が置いたテンプレートの具体化（`Box[int]` という名前の宣言）なら、その名前。
pub(crate) fn instance_decl_name(st: &Stmt) -> Option<&str> {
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

/// Arrow のソースのモジュールを読み込む `import` 文なら（言語・モジュールの名前・本体）。
/// ⚠ 外部言語のスタブ（C# の `.ars` など）は対象外: 具体化を置かない（実行時の意味が違う）。
pub(crate) fn arrow_import(st: &Stmt) -> Option<(&str, &[String], &[Stmt])> {
    match st {
        Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. }
            if crate::module_path::is_arrow_source_lang(lang) =>
        {
            Some((lang, module, body))
        }
        _ => None,
    }
}

/// モジュールの本体 `body` が `import` した Arrow のモジュールのうち、本体（とその先の `import`）に具体化を持つものの文。
///
/// 具体化はテンプレートを宣言したモジュールの本体に置く。`from wrapper import Box`（wrapper が core から取り込んだ `Box`）の
/// `Box[int]` は、wrapper の本体の中の `from core import Box` の本体にある。同じモジュールの 2 回目以降の `import` は本体を
/// 走らせないので、実行時・型レジストリ・型検査はここから具体化だけを拾う。
pub(crate) fn imports_holding_instances(body: &[Stmt]) -> Vec<&Stmt> {
    fn holds(body: &[Stmt]) -> bool {
        body.iter().any(|st| instance_decl_name(st).is_some() || arrow_import(st).is_some_and(|(_, _, b)| holds(b)))
    }
    body.iter().filter(|st| arrow_import(st).is_some_and(|(_, _, b)| holds(b))).collect()
}

/// `import` 文が束縛した、テンプレートか trait を指す名前。
pub(crate) struct Bound {
    /// `import` した側での綴り（`Box`・`c.Box`・`pkg.sub.Box`）。
    pub(crate) spelled: String,
    /// それを引くモジュール（[`module_key`]）。
    pub(crate) module: String,
    /// `module` の中での綴り（`Box`。再エクスポートした名前空間を通すなら `core.Box`）。
    pub(crate) name: String,
    /// trait なら、宣言したモジュール。テンプレートなら `None`
    pub(crate) home: Option<Rc<TraitHome>>,
}

/// モジュールの大域でテンプレートか trait を指す名前（[`Bound`] の `name`・`home`）。
#[derive(Clone)]
struct Export {
    name: String,
    home: Option<Rc<TraitHome>>,
}

/// モジュールを見分ける鍵（`言語:a/b`）。
pub(crate) fn module_key(lang: &str, module: &[String]) -> String {
    format!("{lang}:{}", module.join("/"))
}

/// 1 つの枠（メイン・モジュール）で `import` したモジュールごとの、テンプレートと trait を指す名前。
#[derive(Default, Clone)]
pub(crate) struct ModuleExports {
    /// [`module_key`] → そのモジュールの大域でテンプレートか trait を指す名前（`Box`・`core.Box`）。
    by_module: BTreeMap<String, Rc<[Export]>>,
}

impl ModuleExports {
    /// `import` 文 `st` を読み込み、`st` が束縛する名前のうちテンプレートか trait を指すものを返す（ほかの文なら空）。
    ///
    /// ⚠ 束縛の規則は実行時と同じ（CPython 準拠）: `import a.b` は `a` を束縛し、読み込んだサブモジュールはパッケージの属性に
    ///   なる。`from a import b` は、`a` の名前に `b` が無ければサブモジュール `a.b`。パッケージの連鎖とサブモジュールは、パーサが
    ///   手前に置いた束縛しない `import` 文（`bind: None`）で先に読み込まれている。
    pub(crate) fn note(&mut self, st: &Stmt) -> Vec<Bound> {
        let Some((lang, module, body)) = arrow_import(st) else { return Vec::new() };
        let key = module_key(lang, module);
        let exports = self.by_module.entry(key.clone()).or_insert_with(|| exports_of(lang, module, body)).clone();
        let mut out = Vec::new();
        match st {
            Stmt::Import { bind: Some(b), .. } => {
                let root = module_key(lang, &b.module);
                for (key, names) in &self.by_module {
                    let Some(rest) = key.strip_prefix(root.as_str()) else { continue };
                    if !(rest.is_empty() || rest.starts_with('/')) {
                        continue;
                    }
                    let prefix = format!("{}{}", b.name, rest.replace('/', "."));
                    out.extend(names.iter().map(|n| n.bound(format!("{prefix}.{}", n.name), key)));
                }
            }
            Stmt::FromImport { names, .. } => {
                for (orig, alias) in names {
                    let bound = alias.as_deref().unwrap_or(orig);
                    // モジュールの名前 `orig` と、`orig` がモジュールなら、それを通した名前（`orig.Box`）
                    let mut found = false;
                    for n in exports.iter() {
                        let Some(rest) = n.name.strip_prefix(orig.as_str()) else { continue };
                        if rest.is_empty() || rest.starts_with('.') {
                            found = true;
                            out.push(n.bound(format!("{bound}{rest}"), &key));
                        }
                    }
                    if found {
                        continue;
                    }
                    let sub = format!("{key}/{orig}");
                    for n in self.by_module.get(&sub).into_iter().flat_map(|names| names.iter()) {
                        out.push(n.bound(format!("{bound}.{}", n.name), &sub));
                    }
                }
            }
            _ => {}
        }
        out
    }
}

impl Export {
    fn bound(&self, spelled: String, module: &str) -> Bound {
        Bound { spelled, module: module.to_string(), name: self.name.clone(), home: self.home.clone() }
    }
}

/// モジュール（言語 `lang`・名前 `module`）の本体 `body` の大域で、テンプレートか trait を指す名前（自分の宣言と、`import` で束縛した名前）。
/// 同じ名前は後の束縛が勝つ。
fn exports_of(lang: &str, module: &[String], body: &[Stmt]) -> Rc<[Export]> {
    let mut scope = ModuleExports::default();
    let mut out: BTreeMap<String, Option<Rc<TraitHome>>> = BTreeMap::new();
    let mut shared: Option<Rc<Vec<Stmt>>> = None;
    for st in body {
        if let Some(name) = template_decl_name(st) {
            out.insert(name.to_string(), None);
        } else if let Stmt::TraitDef { name, .. } = st {
            let body = shared.get_or_insert_with(|| Rc::new(body.to_vec()));
            out.insert(name.clone(), Some(Rc::new(TraitHome::new(lang, module, name, body))));
        }
        out.extend(scope.note(st).into_iter().map(|b| (b.spelled, b.home)));
    }
    out.into_iter().map(|(name, home)| Export { name, home }).collect()
}
