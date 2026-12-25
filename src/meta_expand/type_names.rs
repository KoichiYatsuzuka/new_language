// meta_expand/type_names.rs — 型引数の名前を、別のモジュールから見える綴りに書き直す（open_bugs.md の #45）。
//
// テンプレートの具体化（`first[l.Tag]`）は、テンプレートを宣言したモジュールの本体に置く（`monomorph` の冒頭）。型引数の綴りは呼び出し側の
// 名前なので、そのまま置くと本体のモジュールから見えないか、**同じ名前の別のクラス**を指す。そこで、型引数の中の名前を 1 つずつ:
//
//   1. 置くモジュールでも同じものを指すなら、そのまま
//   2. 置くモジュールの宣言なら素の名前（`l.Tag` → `Tag`）、取り込んだ名前があればその名前（`o.Tag`）
//   3. どちらでもなければ、モジュールの名前から書いた綴り（`__mod__.mm.other.Tag`・[`ABSOLUTE_PREFIX`]）
//
// 呼び出し側の式（`l.first[l.Tag](xs)`）は書き換えない。型検査は綴りを修飾名へ引き直して照らし、実行時は型引数の指すクラスで照らす
// （`Interpreter::template_instance`）。

use std::collections::{HashMap, HashSet};

use crate::ast::Stmt;
use crate::module_path::{absolute_type, is_arrow_source_lang};

/// 型の名前が指すもの。
#[derive(Clone, PartialEq, Eq, Debug)]
struct Target {
    home: Home,
    name: String,
}

/// 型を宣言した場所。
#[derive(Clone, PartialEq, Eq, Debug)]
enum Home {
    /// Arrow のモジュール（入口のファイルは空文字列）か、Python のモジュール。
    Module(String),
    /// C# / JS / C++ / Rust のスタブ。型レジストリは素の名前で持つので、どのモジュールからも素の名前で書く。
    Foreign,
}

/// 1 つのモジュールの最上位の名前。
#[derive(Default)]
struct Scope {
    /// 宣言した型 → 基底（書いたままの綴り。`class` でなければ空）
    own: HashMap<String, Vec<String>>,
    /// `from m import x as y` した名前 → それが指すもの
    imported: HashMap<String, Target>,
    /// `import a.b as c` の `c` → `a.b`
    modules: HashMap<String, String>,
    /// 外部言語のモジュールの別名 → そのスタブのクラス
    foreign: HashMap<String, HashSet<String>>,
}

/// プログラム全体の、モジュールごとの型の名前（鍵はモジュールの名前・入口のファイルは空文字列）。
#[derive(Default)]
pub(super) struct TypeNames {
    scopes: HashMap<String, Scope>,
    /// Python のモジュールの名前から書いたクラス（`zoo2.Dog`）→ 宣言したモジュールの名前から書いたもの（`zoo.Dog`）。
    py_homes: HashMap<String, String>,
}

/// 型の宣言なら、その名前と基底。
fn declared_type(st: &Stmt) -> Option<(&str, &[String])> {
    match st {
        Stmt::MetaDecorated { target, .. } => declared_type(target),
        Stmt::ClassDef { name, bases, .. } if !name.contains('[') => Some((name, bases)),
        Stmt::TraitDef { name, .. }
        | Stmt::ProtocolDef { name, .. }
        | Stmt::EnumDef { name, .. }
        | Stmt::NewTypeDef { name, .. } => Some((name, &[])),
        _ => None,
    }
}

/// 名前空間を除いた名前（`c.Named` → `Named`）。
fn bare(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// 型の綴り `spelling` の中の名前（`.` でつないだものは 1 つ）を `f` の答えに置き換える。
fn map_words(spelling: &str, mut f: impl FnMut(&str) -> String) -> String {
    let mut out = String::with_capacity(spelling.len());
    let mut word = String::new();
    let mut flush = |word: &mut String, out: &mut String| {
        if !word.is_empty() {
            out.push_str(&f(word));
            word.clear();
        }
    };
    crate::dep_syntax::each_char(spelling, &mut |_, c, quoted| {
        if !quoted && (c.is_alphanumeric() || matches!(c, '_' | '.')) {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    });
    flush(&mut word, &mut out);
    out
}

impl TypeNames {
    /// モジュール `module` の最上位の文 `stmts` と、そこから取り込む Arrow のモジュールの名前を控える。
    pub(super) fn scan(&mut self, module: &str, stmts: &[Stmt]) {
        self.scan_unseen(module, stmts, &mut HashSet::new());
    }

    fn scan_unseen(&mut self, module: &str, stmts: &[Stmt], seen: &mut HashSet<String>) {
        for st in stmts {
            self.note(module, st);
            if let Stmt::Import { lang, module: path, body, .. } | Stmt::FromImport { lang, module: path, body, .. } = st {
                let path = path.join(".");
                if is_arrow_source_lang(lang) && !path.is_empty() && seen.insert(path.clone()) {
                    self.scan_unseen(&path, body, seen);
                }
            }
        }
        self.scopes.entry(module.to_string()).or_default();
    }

    /// モジュール `module` の最上位の文 1 つが束縛する型とモジュールの名前を控える。
    pub(super) fn note(&mut self, module: &str, st: &Stmt) {
        if let Stmt::Import { lang, module: path, body, .. } | Stmt::FromImport { lang, module: path, body, .. } = st {
            if lang == "py" {
                for class in body {
                    let Stmt::ClassDef { name, decorators, .. } = class else { continue };
                    if let Some(home) = crate::parser::py_stub_extract::py_home_of(decorators) {
                        self.py_homes.insert(format!("{}.{name}", path.join(".")), home.to_string());
                    }
                }
            }
        }
        let scope = self.scopes.entry(module.to_string()).or_default();
        if let Some((name, bases)) = declared_type(st) {
            scope.imported.remove(name);
            scope.own.insert(name.to_string(), bases.to_vec());
            return;
        }
        let stub = |body: &[Stmt]| body.iter().filter_map(declared_type).map(|(n, _)| n.to_string()).collect::<HashSet<_>>();
        match st {
            Stmt::Import { lang, body, bind: Some(b), .. } => {
                if is_arrow_source_lang(lang) || lang == "py" {
                    scope.modules.insert(b.name.clone(), b.module.join("."));
                } else {
                    scope.foreign.entry(b.name.clone()).or_default().extend(stub(body));
                }
            }
            Stmt::FromImport { lang, module: path, names, body, .. } => {
                let foreign = (!is_arrow_source_lang(lang) && lang != "py").then(|| stub(body));
                for (orig, alias) in names {
                    let home = match &foreign {
                        Some(classes) if classes.contains(orig) => Home::Foreign,
                        Some(_) => continue,
                        None => Home::Module(path.join(".")),
                    };
                    let bound = alias.as_ref().unwrap_or(orig).clone();
                    scope.own.remove(&bound);
                    scope.imported.insert(bound, Target { home, name: orig.clone() });
                }
            }
            _ => {}
        }
    }

    /// `a.b.c.X` を、知っているいちばん長いモジュールの名前（`a.b`）と残りに分ける。
    fn split(&self, path: &str) -> Option<(String, String)> {
        let at = path.match_indices('.').map(|(i, _)| i).filter(|i| self.scopes.contains_key(&path[..*i])).last()?;
        Some((path[..at].to_string(), path[at + 1..].to_string()))
    }

    /// モジュール `module` の中で `word`（`Tag`・`l.Tag`）と書いた型。組み込みの型・知らない名前なら `None`。
    fn resolve(&self, module: &str, word: &str) -> Option<Target> {
        if let Some(path) = word.strip_prefix(crate::module_path::ABSOLUTE_PREFIX) {
            let (home, name) = match crate::module_path::entry_name(path) {
                Some(name) => (String::new(), name.to_string()),
                None => self.split(path).or_else(|| path.rsplit_once('.').map(|(m, n)| (m.to_string(), n.to_string())))?,
            };
            return Some(Target { home: Home::Module(home), name });
        }
        let (mut module, mut word) = (module.to_string(), word.to_string());
        // 再エクスポート（`from core import x` した名前を、さらに取り込む）をたどる。段数は限る（循環に備える）
        for _ in 0..16 {
            // 知らないモジュール（Python）の名前は、これ以上たどれない
            let Some(scope) = self.scopes.get(&module) else { return Some(Target { home: Home::Module(module), name: word }) };
            let next = match word.split_once('.') {
                None if scope.own.contains_key(&word) => return Some(Target { home: Home::Module(module), name: word }),
                None => match scope.imported.get(&word)? {
                    Target { home: Home::Module(m), name } => (m.clone(), name.clone()),
                    foreign => return Some(foreign.clone()),
                },
                Some((head, rest)) => {
                    if scope.foreign.get(head).is_some_and(|classes| classes.contains(rest)) {
                        return Some(Target { home: Home::Foreign, name: rest.to_string() });
                    }
                    // `import` の別名か、`from pkg import sub` したモジュール `pkg.sub`
                    let path = match (scope.modules.get(head), scope.imported.get(head)) {
                        (Some(m), _) => m.clone(),
                        (None, Some(Target { home: Home::Module(m), name })) => format!("{m}.{name}"),
                        _ => return None,
                    };
                    let full = format!("{path}.{rest}");
                    self.split(&full).unwrap_or((path, rest.to_string()))
                }
            };
            if next.0 == module && next.1 == word {
                return None;
            }
            (module, word) = next;
        }
        None
    }

    /// モジュール `from` で書いた型引数 `arg` を、モジュール `to` の本体に置く綴りにする。
    ///
    /// `Err`: 外部言語のスタブの型と同じ名前の型が `to` にあるとき。型検査はスタブの型を素の名前で持つので、`to` の本体の中では 2 つを
    /// 書き分けられない（以前は黙って `to` の型を指していた）。入口のファイルの型は、名前がぶつかるものだけ別の名前で登録する
    /// （[`Self::clashes`]・open_bugs.md の #101）。
    pub(super) fn translate(&self, arg: &str, from: &str, to: &str) -> Result<String, String> {
        let mut failed = None;
        let out = map_words(arg, |word| {
            self.spell(word, from, to).unwrap_or_else(|e| {
                failed = Some(e);
                String::new()
            })
        });
        failed.map_or(Ok(out), Err)
    }

    /// モジュール `module` で書いた型引数 `arg` の、書き方によらない綴り（`l.Tag` も、`from .. import` した `Tag` も同じになる）。
    /// 具体化が作り済みかを照らすのに使う。以前は書いた綴りで照らしたので、`Box[l.Tag]` と `Box[Tag]` が 2 つのクラスになり、型検査では
    /// 同じ型なのに `x is Box[Tag]` が偽だった（open_bugs.md の #103）。
    pub(super) fn identity(&self, arg: &str, module: &str) -> String {
        map_words(arg, |word| match self.resolve(module, word) {
            Some(Target { home: Home::Module(m), name }) => match self.py_homes.get(&format!("{m}.{name}")) {
                Some(home) => format!("{}{home}", crate::module_path::ABSOLUTE_PREFIX),
                None => absolute_type(&m, &name),
            },
            Some(Target { home: Home::Foreign, name }) => name,
            None => word.to_string(),
        })
    }

    fn spell(&self, word: &str, from: &str, to: &str) -> Result<String, String> {
        let Some(target) = self.resolve(from, word) else { return Ok(word.to_string()) };
        let same = |w: &str| self.resolve(to, w).as_ref() == Some(&target);
        if same(word) {
            return Ok(word.to_string());
        }
        match &target.home {
            Home::Module(m) if m == to => return Ok(target.name),
            Home::Module(m) if m.is_empty() && self.clashes(&target.name) => return Ok(crate::module_path::clashing_entry_type(&target.name)),
            _ => {}
        }
        if target.home == Home::Foreign && self.resolve(to, &target.name).is_some() {
            return Err(format!(
                "TemplateError: type argument '{word}' cannot be passed to a template of module '{to}', because the module has another \
                 type named '{0}'; rename one of the two",
                target.name
            ));
        }
        let scope = self.scopes.get(to);
        let bound = scope.into_iter().flat_map(|s| s.imported.keys()).filter(|w| same(w)).min();
        if let Some(name) = bound {
            return Ok(name.clone());
        }
        let through = scope.into_iter().flat_map(|s| s.modules.keys()).map(|a| format!("{a}.{}", target.name)).filter(|w| same(w)).min();
        if let Some(name) = through {
            return Ok(name);
        }
        Ok(match target.home {
            Home::Foreign => target.name,
            Home::Module(m) => absolute_type(&m, &target.name),
        })
    }

    /// 入口のファイルの型 `name` と同じ名前の型が、取り込んだモジュールのどれかで見えるか。どのテンプレートへ渡すときも同じ答えにする
    /// （型レジストリでの名前は 1 つなので）。
    fn clashes(&self, name: &str) -> bool {
        self.scopes.keys().any(|m| !m.is_empty() && self.resolve(m, name).is_some())
    }

    /// モジュール `module` が型 `name` を宣言しているか。
    pub(super) fn declares(&self, module: &str, name: &str) -> bool {
        self.scopes.get(module).is_some_and(|s| s.own.contains_key(name))
    }

    /// 型引数 `arg`（モジュール `module` での綴り）が trait `constraint` を実装するか。クラスでなければ `None`。
    ///
    /// ⚠ trait は名前だけで見る（実行時の `check_template_constraints` と同じ）: 別のモジュールの trait は継承できない（open_bugs.md の #38）
    ///   ので、どのモジュールの trait かまで見ると、取り込んだテンプレートの制約を満たすクラスを書けなくなる。具体化した本体は
    ///   具体的なクラスで検査するので、足りないメソッドはそこでエラーになる。
    pub(super) fn implements(&self, module: &str, arg: &str, constraint: &str) -> Option<bool> {
        let Target { home: Home::Module(home), name } = self.resolve(module, arg)? else { return None };
        let bases = self.scopes.get(&home)?.own.get(&name)?;
        Some(bases.iter().any(|b| bare(b) == bare(constraint)))
    }
}
