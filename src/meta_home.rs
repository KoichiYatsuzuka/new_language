// meta_home.rs — import した宣言のメタ情報（`reflect(Engine)`・`reflect(p.Engine)`・`f.type.class_info`・metafn_env_plan.md D-14）。
//
// import したクラスも、同じファイルのクラスと同じに読める。違うのは名前の見え方だけ: 宣言の中の名前（型・既定値・条件・本体）は、それを
// 書いたファイル（元のファイル）のもので、使う側のファイルからは見えないか、同じ名前の別のものを指す。そこで、宣言は元のファイルの文脈で
// 読み、取り出した型と `Code` の中の名前を、使う側から同じものを指す綴りにする:
//
//   1. 使う側が取り込んだ名前があれば、その名前（`Key`・`p.Key`）
//   2. 無ければ、元のモジュールを指す隠れた別名を通す（`__home__0__parts.Key`）。その `import` 文は、展開器が置いたコードの前に足す
//      （[`MetaFile::import_stmt`]）
//
// 別名と名前の引き直しは、別のモジュールの trait を継ぐクラスと同じもの（`trait_home.rs`）。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::{Expr, Stmt};
use crate::decl_names::each_declared_name;
use crate::module_names::{module_of, Module, FUEL};
use crate::module_path::{is_home_alias, type_module_name};
use crate::token::{FStrPart, Spanned, Token};
use crate::trait_home::{HomeNames, Marks, TraitHome};
use crate::type_check::names::is_builtin_class_name;

/// 名前の指すもの。
enum Target<'a> {
    /// 宣言と、それを書いたモジュール（今のファイルなら `None`）
    Decl(Option<Module<'a>>, &'a Stmt),
    Module,
}

/// `stmts` から（別のモジュールを通しても）届く `import` 文の、モジュール `name`。
fn loaded<'a>(stmts: &'a [Stmt], name: &[String], seen: &mut HashSet<&'a [String]>) -> Option<Module<'a>> {
    stmts.iter().filter_map(module_of).find_map(|m| {
        if m.name == name {
            return Some(m);
        }
        if seen.insert(m.name) { loaded(m.body, name, seen) } else { None }
    })
}

/// ファイル `scope`（`at` のモジュール）で `path`（`p.Engine` なら `["p", "Engine"]`）と書いた名前の指すもの。`root`: 今のファイルの文。
///
/// 規則は実行時と同じ: 後の束縛が勝つ。`import a.b` は `a` を束縛する。`from a import b` は、`a` に `b` が無ければサブモジュール `a.b`。
fn find<'a>(root: &'a [Stmt], at: Option<Module<'a>>, path: &[&str], fuel: usize) -> Option<Target<'a>> {
    let (first, rest) = path.split_first()?;
    let fuel = fuel.checked_sub(1)?;
    let within = |m: Module<'a>, rest: &[&str]| match rest.split_first() {
        None => Some(Target::Module),
        Some((next, below)) => find(root, Some(m), rest, fuel).or_else(|| {
            // 読み込んだサブモジュールは、パッケージの属性
            let name: Vec<String> = m.name.iter().cloned().chain([next.to_string()]).collect();
            let sub = loaded(root, &name, &mut HashSet::new())?;
            if below.is_empty() { Some(Target::Module) } else { find(root, Some(sub), below, fuel) }
        }),
    };
    for st in at.map_or(root, |m| m.body).iter().rev() {
        match st {
            Stmt::Import { bind: Some(b), .. } if b.name == *first => {
                return within(loaded(root, &b.module, &mut HashSet::new())?, rest);
            }
            Stmt::FromImport { names, .. } => {
                let Some((orig, _)) = names.iter().find(|(orig, alias)| alias.as_ref().unwrap_or(orig) == first) else { continue };
                let whole: Vec<&str> = std::iter::once(orig.as_str()).chain(rest.iter().copied()).collect();
                return within(module_of(st)?, &whole);
            }
            Stmt::Import { .. } => {}
            _ => {
                let decl = if let Stmt::MetaDecorated { target, .. } = st { target } else { st };
                let mut declares = false;
                each_declared_name(decl, &mut |n, _, _| declares |= n == *first);
                if declares {
                    return rest.is_empty().then_some(Target::Decl(at, decl));
                }
            }
        }
    }
    None
}

/// 今のファイルの文 `root` で `path` と書いた名前が、別のモジュールの宣言か。`each`: 宣言
pub(crate) fn imported_decl<'a>(root: &'a [Stmt], path: &str) -> Option<&'a Stmt> {
    match find(root, None, &path.split('.').collect::<Vec<_>>(), FUEL)? {
        Target::Decl(Some(_), decl) => Some(decl),
        _ => None,
    }
}

/// 展開しているファイル。
#[derive(Default)]
pub struct MetaFile {
    /// モジュールの名前（入口のファイルは空文字列）
    pub(crate) module: String,
    /// このファイルのどこかで宣言しているタグ
    pub(crate) tags: HashSet<String>,
    /// このファイルのどこかで、最上位に束縛している名前
    pub(crate) names: HashSet<String>,
    /// メタ情報を読んだ別のモジュール。鍵は、このファイルに置く隠れた別名（[`crate::module_path::home_alias`]）
    homes: RefCell<HashMap<String, Rc<Home>>>,
}

impl MetaFile {
    pub(crate) fn new(module: String, tags: HashSet<String>, names: HashSet<String>) -> Self {
        Self { module, tags, names, homes: RefCell::default() }
    }

    /// 置いたコードの中の名前 `name` が隠れた別名なら、それを束縛する `import` 文。
    pub(crate) fn import_stmt(&self, name: &str) -> Option<Stmt> {
        Some(self.homes.borrow().get(name)?.module.import_stmt(&self.module))
    }
}

/// メタ情報を読んだ別のモジュール。
struct Home {
    module: TraitHome,
    alias: String,
    names: HomeNames,
}

impl Home {
    fn as_module(&self) -> Module<'_> {
        Module { lang: &self.module.lang, name: &self.module.module, body: &self.module.body }
    }
}

/// 別のファイルに書いた宣言の、元のファイル。
#[derive(Clone)]
pub struct DeclHome {
    home: Rc<Home>,
    /// 使う側のファイルと、その展開済みの文
    file: Rc<MetaFile>,
    before: Rc<RefCell<Vec<Stmt>>>,
    /// テンプレートの具体化（`reflect(Box[Tag])`）の、型パラメータ（と `Self`）→ 使う側で書いた型
    given: HashMap<String, String>,
    /// 値テンプレートに与えた値（`p.Vec<|SIZE|>`）の中の、使う側の名前
    theirs: HashSet<String>,
}

impl std::fmt::Debug for DeclHome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeclHome").field("alias", &self.home.alias).finish_non_exhaustive()
    }
}

/// 使う側のファイル。
pub(crate) struct Here<'a> {
    pub(crate) file: &'a Rc<MetaFile>,
    pub(crate) before: &'a Rc<RefCell<Vec<Stmt>>>,
}

impl Here<'_> {
    /// `spelled`（`Engine`・`p.Engine`・`p.Box[int]`）が別のモジュールの宣言なら、その写しと元のファイル。
    pub(crate) fn imported(&self, spelled: &str) -> Option<(Stmt, DeclHome)> {
        let (path, args) = crate::template_subst::split_instance_name(spelled).unwrap_or((spelled, Vec::new()));
        let words: Vec<&str> = path.split('.').collect();
        let before = self.before.borrow();
        let mut homes = self.file.homes.borrow_mut();
        // 前に引き直した型（`f.type`）の別名。使う側に `import` 文はまだ無いことがある
        let known = if is_home_alias(words[0]) { Some(Rc::clone(homes.get(words[0])?)) } else { None };
        let found = match &known {
            Some(home) => find(&before, Some(home.as_module()), &words[1..], FUEL),
            None => find(&before, None, &words, FUEL),
        };
        let Some(Target::Decl(Some(m), decl)) = found else { return None };
        let mut decl = decl.clone();
        let mut given = HashMap::new();
        if !args.is_empty() {
            let (Stmt::ClassDef { template_params, .. } | Stmt::FnDef { template_params, .. } | Stmt::GenDef { template_params, .. }) = &mut decl else {
                return None;
            };
            if template_params.len() != args.len() {
                return None;
            }
            given.extend(std::mem::take(template_params).into_iter().map(|p| p.name).zip(args));
            given.insert("Self".to_string(), spelled.to_string());
        }
        let name = type_module_name(m.name);
        let alias = crate::module_path::home_alias(&self.file.module, &name);
        let home = homes.entry(alias.clone()).or_insert_with(|| {
            let names = HomeNames::of(alias.clone(), &name, m.body);
            Rc::new(Home { module: TraitHome::new(m.lang, m.name, "", &Rc::new(m.body.to_vec())), alias, names })
        });
        Some((decl, DeclHome { home: Rc::clone(home), file: Rc::clone(self.file), before: Rc::clone(self.before), given, theirs: HashSet::new() }))
    }
}

impl DeclHome {
    /// 元のファイルの文（宣言の条件・変数の型を読む文脈）。
    pub(crate) fn body(&self) -> &[Stmt] {
        &self.home.module.body
    }

    /// 外部言語のモジュール（`import[py]` など）か。宣言はスタブのもので、元のコードも既定値の式も持たない。
    pub(crate) fn is_foreign(&self) -> bool {
        !crate::module_path::is_arrow_source_lang(&self.home.module.lang)
    }

    /// 型 `t` の仮引数を、Arrow の関数で受けるなら `mut` で宣言しなければならないか。Python の仮引数は `let` / `mut` を持たず、Python の
    /// オブジェクトは `mut` にしか束縛できない（pandas_import_plan.md D-3）。
    pub(crate) fn needs_mut(&self, t: &str) -> bool {
        let mut object = false;
        crate::template_subst::map_type_names(t, |word| {
            object |= matches!(word, "py_list" | "py_dict" | "py_set") || self.home.names.is_type(word.split('.').next().unwrap_or(word));
            String::new()
        });
        object && self.home.module.lang == "py"
    }

    /// 具体化（`reflect(p.Box[Tag])`）で、`Self` の指す型を [`Self::type_here`] が答えるか。
    pub(crate) fn gives_self(&self) -> bool {
        self.given.contains_key("Self")
    }

    /// 具体化（`reflect(p.Box[Tag])`）の、使う側での綴り。
    pub(crate) fn self_here(&self) -> Option<&str> {
        self.given.get("Self").map(String::as_str)
    }

    /// 元のファイルで宣言しているタグ。
    pub(crate) fn tags(&self) -> HashSet<String> {
        let tag = |st: &Stmt| if let Stmt::TagDef { name, .. } = st { Some(name.clone()) } else { None };
        self.body().iter().filter_map(tag).collect()
    }

    /// 値テンプレートに、使う側で書いた値 `values` を与えた宣言の元のファイル。値は宣言の型と条件に入るので、その中の名前は使う側のまま残す。
    pub(crate) fn with_values<'v>(&self, values: impl Iterator<Item = &'v Expr>) -> Result<Self, String> {
        let mut new = self.clone();
        for text in values.filter_map(crate::dep_syntax::text) {
            crate::template_subst::map_type_names(&text, |word| {
                new.theirs.insert(word.split('.').next().unwrap_or(word).to_string());
                String::new()
            });
        }
        match new.theirs.iter().find(|n| self.home.names.has(n)) {
            Some(n) => Err(format!(
                "MetaError: the value `{n}` given to a declaration of module '{}' has the name of a declaration of that module; rename it here",
                self.module()
            )),
            None => Ok(new),
        }
    }

    fn module(&self) -> String {
        type_module_name(&self.home.module.module)
    }

    /// 元のファイルの宣言 `name` を、モジュールを通して指す綴り。
    pub(crate) fn through(&self, name: &str) -> String {
        format!("{}.{name}", self.home.alias)
    }

    /// 元のファイルの宣言 `name` を指す、使う側での綴り。
    pub(crate) fn spelled(&self, name: &str) -> String {
        self.visible(&[name]).unwrap_or_else(|| self.through(name))
    }

    /// 元のファイルで `words` と書いた宣言を、使う側が取り込んでいれば、その名前。
    fn visible(&self, words: &[&str]) -> Option<String> {
        let before = self.before.borrow();
        let of = |t: Option<Target>| match t? {
            Target::Decl(Some(m), decl) => {
                let mut declared = Vec::new();
                each_declared_name(decl, &mut |n, _, _| declared.push(n.to_string()));
                Some((m.name.to_vec(), declared))
            }
            _ => None,
        };
        let wanted = of(find(&before, Some(self.home.as_module()), words, FUEL))?;
        let same = |spelled: &String| of(find(&before, None, &spelled.split('.').collect::<Vec<_>>(), FUEL)).as_ref() == Some(&wanted);
        let name = wanted.1.first()?;
        let direct = before.iter().filter(|st| module_of(st).is_some()).filter_map(|st| match st {
            Stmt::FromImport { names, .. } => Some(names.iter().map(|(orig, alias)| alias.as_ref().unwrap_or(orig).clone())),
            _ => None,
        });
        let through = before.iter().filter_map(|st| match st {
            Stmt::Import { bind: Some(b), .. } if wanted.0.starts_with(&b.module) && !is_home_alias(&b.name) => {
                let below = wanted.0[b.module.len()..].iter().map(String::as_str);
                Some(std::iter::once(b.name.as_str()).chain(below).chain([name.as_str()]).collect::<Vec<_>>().join("."))
            }
            _ => None,
        });
        direct.flatten().find(same).or_else(|| through.into_iter().find(same))
    }

    /// 使う側のファイルが、元のファイルでは組み込みの名前 `name` を、別のものとして宣言しているとき。
    fn hidden(&self, name: &str) -> Result<(), String> {
        if !self.file.names.contains(name) {
            return Ok(());
        }
        Err(format!(
            "MetaError: a declaration of module '{}' uses the built-in `{name}`, which this file declares with another meaning; rename the declaration here",
            self.module()
        ))
    }

    /// 型の綴り `t` を、使う側のファイルでの綴りにする。`own`: 宣言自身の型パラメータ・値テンプレート・仮引数の名前。
    pub(crate) fn type_here(&self, t: &str, own: &HashSet<&str>) -> Result<String, String> {
        let mut failed = Ok(());
        let out = crate::template_subst::map_type_names(t, |word| {
            if let Some(arg) = self.given.get(word) {
                return arg.clone();
            }
            let words: Vec<&str> = word.split('.').collect();
            if own.contains(words[0]) || self.theirs.contains(words[0]) || words[0] == "self" {
                return word.to_string();
            }
            if let Some(seen) = self.visible(&words) {
                return seen;
            }
            if let Some(spelled) = self.home.names.through(words[0]) {
                return spelled + &word[words[0].len()..];
            }
            if is_builtin_class_name(word) && self.file.names.contains(word) {
                return crate::module_path::absolute_type(crate::module_path::BUILTIN_SEGMENT, word);
            }
            if failed.is_ok() {
                failed = self.hidden(word);
            }
            word.to_string()
        });
        failed.map(|()| out)
    }

    /// 条件の式 `e` を、使う側のファイルで同じ意味の式にする。
    pub(crate) fn expr_here(&self, e: &Expr, own: &HashSet<&str>) -> Result<Expr, String> {
        let own = own.iter().copied().chain(self.theirs.iter().map(String::as_str)).collect();
        let (new, outer) = self.home.names.rewrite_expr(e, &own)?;
        outer.iter().try_for_each(|n| self.hidden(n))?;
        Ok(crate::template_subst::subst_expr(&new, &self.given))
    }

    /// 宣言 `decl` の元のソースの字句 `tokens`（全部か一部）の中の名前を、使う側のファイルで同じものを指す綴りにする。
    ///
    /// 例: `parts.ar` の `return clamp(self.rpm)` → `return __home__0__parts.clamp(self.rpm)`
    pub(crate) fn tokens_here(&self, decl: &Stmt, tokens: &[Spanned], own: &HashSet<&str>) -> Result<Vec<Spanned>, String> {
        let Some(first) = tokens.first() else { return Ok(Vec::new()) };
        // 具体化（`reflect(p.Box[int])`）の字句も、書いたままのテンプレートのもの
        let own = &own.iter().copied().chain(self.given.keys().map(String::as_str)).collect();
        let marks = self.home.names.marks(decl, own, &first.span.file)?;
        marks.outer.iter().filter(|n| !own.contains(n.as_str())).try_for_each(|n| self.hidden(n))?;
        let mut out: Vec<Spanned> = Vec::with_capacity(tokens.len());
        // `<| |>` の深さ・`for` と `in` の間か
        let (mut values, mut for_targets) = (0usize, false);
        for (i, t) in tokens.iter().enumerate() {
            let before = i.checked_sub(1).map(|i| &tokens[i].token);
            let after = tokens.get(i + 1).map(|t| &t.token);
            let name = match &t.token {
                Token::Ident(name) => name,
                other => {
                    match other {
                        Token::ValueOpen => values += 1,
                        Token::ValueClose => values = values.saturating_sub(1),
                        Token::For => for_targets = true,
                        Token::In => for_targets = false,
                        _ => {}
                    }
                    let token = match other {
                        Token::FStr(parts) => Token::FStr(parts.iter().map(|p| self.fstring_here(p, &marks, own)).collect::<Result<_, _>>()?),
                        _ => other.clone(),
                    };
                    out.push(Spanned { token, span: t.span.clone() });
                    continue;
                }
            };
            if matches!(before, Some(Token::ColonColon)) && self.home.names.is_trait(name) {
                return Err(format!("MetaError: the code of a declaration of module '{}' uses `::{name}`, which cannot be written in another file", self.module()));
            }
            // 式の中の名前: 局所の変数か、元のファイルの名前かは、構文木から分かっている
            let spelled = match marks.read.get(&(t.span.line, t.span.col)) {
                Some(through) => through.then(|| self.through(name)),
                None if for_targets || is_declared(before, after) => None,
                None => {
                    let builtin = self.file.names.contains(name) && is_builtin_class_name(name);
                    let a_type = self.home.names.is_type(name) || builtin;
                    let read = !own.contains(name.as_str()) && (a_type || (values > 0 && !marks.bound.contains(name)));
                    if read { Some(self.type_here(name, own)?).filter(|s| s != name) } else { None }
                }
            };
            match spelled {
                None => out.push(t.clone()),
                Some(s) => {
                    let read = crate::lexer::Lexer::new(&s, "<name>").tokenize().into_iter().filter(|t| !matches!(t.token, Token::Newline | Token::Eof));
                    out.extend(read.map(|r| Spanned { token: r.token, span: t.span.clone() }));
                }
            }
        }
        Ok(out)
    }

    /// f-string の `{ }` の 1 つ。中の式はまだ文字列なので、位置でなく名前で見分ける。
    fn fstring_here(&self, part: &FStrPart, marks: &Marks, own: &HashSet<&str>) -> Result<FStrPart, String> {
        let FStrPart::Expr(text) = part else { return Ok(part.clone()) };
        let mut failed = Ok(());
        let new = crate::template_subst::map_type_names(text, |word| {
            let first = word.split('.').next().unwrap_or(word);
            if own.contains(first) || !self.home.names.has(first) {
                return word.to_string();
            }
            if marks.bound.contains(first) && failed.is_ok() {
                failed = Err(format!(
                    "MetaError: an f-string of a declaration of module '{}' reads `{first}`, which is both a local name there and a name of the module; rename one of them",
                    self.module()
                ));
            }
            self.through(word)
        });
        failed.map(|()| FStrPart::Expr(new))
    }
}

/// 字句の並びの中の名前が、宣言する名前か、値を読まない名前（`x.name`・`f(name = 1)`・`fn name`・`name: int`）か。
fn is_declared(before: Option<&Token>, after: Option<&Token>) -> bool {
    use Token::*;
    matches!(before, Some(Dot | ColonColon | Fn | Gen | Class | Trait | Enum | Let | Mut | Const | Static | As))
        || (matches!(after, Some(Eq | Colon)) && matches!(before, Some(LParen | Comma | ValueOpen)))
}
