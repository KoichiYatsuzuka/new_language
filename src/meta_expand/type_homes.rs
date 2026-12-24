// meta_expand/type_homes.rs — 別のモジュールのテンプレートへ渡す型引数を、どこで宣言した型かの分かる名前にする（open_bugs.md #145・#146）。
//
// `l.isit[Dog]` の具体化は、`l` の本体の末尾に置く（`monomorph.rs` の `instantiate_imported`）。書いた側の `Dog` を名前のまま写すと、`l` の中で
// 引かれて `l` の `Dog` を指した（`l` に `Dog` が無ければ「知らない型」）。ここで、`l` の中でも同じ型を指す名前に直してから置き換える:
//
//   入口の `class Dog`      → `__main__.Dog`
//   `m.ar` の `class Cow`   → `__module__.m.Cow`（`import m as x` の `x.Cow`・`from m import Cow` の `Cow` も）
//   `l.ar` 自身の `Dog`     → `Dog`（`l.isit[l.Dog]`。`l` の中で書いた `isit[Dog]` と同じ具体化になる）
//   組み込みの型            → そのまま。`l` が同じ名前の型を宣言していれば `__builtins__.KeyError`
//
// 綴りの決まりと、読む側（型検査・実行時）の入口は `crate::module_path` の `split_placed`。呼び出しの側（`l.isit[Dog](..)`）の綴りは変えない:
// 型検査はモジュールで修飾した名前で、実行時は `Interpreter::placed_type_args` で、同じ具体化を引く。
//
// ⚠ 直すのは Arrow のモジュールの型だけ。外部言語のクラス（`import[py]` など）は書いた綴りのまま（モジュールの中では「知らない型」のエラーになる）。

use std::collections::HashMap;

use crate::ast::Stmt;
use crate::module_path::{is_arrow_source_lang, placed_builtin, placed_name, split_placed, TypeHome};

/// 1 つのファイルの最上位で見える、型とモジュールの名前。
#[derive(Default, Clone)]
struct FileNames {
    /// 型の名前 → （宣言したモジュール・そこでの名前）。モジュールの名前は `a.b`、入口は空文字列
    types: HashMap<String, (String, String)>,
    /// モジュールを束縛した名前（`import m as x` の `x`）→ モジュールの名前
    modules: HashMap<String, String>,
    /// このファイルが宣言した型 → 基底の trait の名前（trait を継がない型は空）
    bases: HashMap<String, Vec<String>>,
}

/// プログラムの全部のファイルの [`FileNames`]。鍵はモジュールの名前（入口は空文字列）。
#[derive(Default)]
pub(super) struct TypeHomes {
    files: HashMap<String, FileNames>,
}

impl TypeHomes {
    /// ファイル `file` の最上位の文 `stmts` が宣言・`import` した名前を覚える（同じ名前は後のもので上書きする）。
    pub(super) fn note(&mut self, file: &str, stmts: &[Stmt]) {
        for st in stmts {
            if let Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. } = st {
                let module = module.join(".");
                if is_arrow_source_lang(lang) && !self.files.contains_key(&module) {
                    self.files.insert(module.clone(), FileNames::default());
                    self.note(&module, body);
                }
            }
            self.note_one(file, st);
        }
    }

    fn note_one(&mut self, file: &str, st: &Stmt) {
        let mut types: Vec<(String, (String, String))> = Vec::new();
        let mut modules: Vec<(String, String)> = Vec::new();
        let mut declared: Option<(String, Vec<String>)> = None;
        match st {
            Stmt::ClassDef { name, bases, .. } if !name.ends_with(']') => declared = Some((name.clone(), bases.clone())),
            Stmt::TraitDef { name, .. }
            | Stmt::ProtocolDef { name, .. }
            | Stmt::EnumDef { name, .. }
            | Stmt::NewTypeDef { name, .. }
            | Stmt::TagDef { name, .. } => declared = Some((name.clone(), Vec::new())),
            // `import a.b` は `a` を束縛する（束縛名と、そこへ入るモジュールは AST の `bind`）
            Stmt::Import { lang, bind: Some(b), .. } if is_arrow_source_lang(lang) => modules.push((b.name.clone(), b.module.join("."))),
            Stmt::FromImport { lang, module, names, .. } if is_arrow_source_lang(lang) => {
                let module = module.join(".");
                for (orig, alias) in names {
                    let local = alias.clone().unwrap_or_else(|| orig.clone());
                    if let Some(home) = self.type_in(&module, orig) {
                        types.push((local, home));
                    } else if let Some(sub) = self.module_in(&module, orig) {
                        modules.push((local, sub));
                    }
                }
            }
            _ => {}
        }
        let entry = self.files.entry(file.to_string()).or_default();
        if let Some((name, bases)) = declared {
            entry.types.insert(name.clone(), (file.to_string(), name.clone()));
            entry.bases.insert(name, bases);
        }
        entry.types.extend(types);
        entry.modules.extend(modules);
    }

    fn type_in(&self, file: &str, name: &str) -> Option<(String, String)> {
        self.files.get(file)?.types.get(name).cloned()
    }

    /// `file` の中の名前 `name` が指すモジュール（`import` で束縛した名前か、パッケージ `file` のサブモジュール）。
    fn module_in(&self, file: &str, name: &str) -> Option<String> {
        if let Some(m) = self.files.get(file).and_then(|f| f.modules.get(name)) {
            return Some(m.clone());
        }
        let sub = format!("{file}.{name}");
        self.files.contains_key(&sub).then_some(sub)
    }

    /// `file` の中で書いた型の名前（`Dog` / `x.Cow` / `a.b.Cow`）の、宣言したモジュールと名前。
    fn resolve(&self, file: &str, name: &str) -> Option<(String, String)> {
        let (path, last) = match name.rsplit_once('.') {
            None => return self.type_in(file, name),
            Some(x) => x,
        };
        let mut segs = path.split('.');
        let mut at = self.files.get(file)?.modules.get(segs.next()?)?.clone();
        for seg in segs {
            at = self.module_in(&at, seg)?;
        }
        self.type_in(&at, last)
    }

    /// `from` の中で書いた型引数 `arg` を、モジュール `to` の中でも同じ型を指す綴りにする。
    ///
    /// 例: 入口（`from` は空）の `dict[str, Dog]` → `dict[str, __main__.Dog]`
    pub(super) fn place(&self, arg: &str, from: &str, to: &str) -> Result<String, String> {
        crate::module_path::map_type_words(arg, |w| self.place_word(w, from, to))
    }

    fn place_word(&self, word: &str, from: &str, to: &str) -> Result<Option<String>, String> {
        // もう直してある（テンプレートの中から別のモジュールのテンプレートを使う形）: `to` 自身の型なら素の名前に戻す
        if let Some((home, name)) = split_placed(word) {
            return Ok(matches!(home, TypeHome::Module(m) if m == to).then(|| name.to_string()));
        }
        if let Some((home, name)) = self.resolve(from, word) {
            return Ok(Some(if home == to { name } else { placed_name(&home, &name) }));
        }
        if word.contains('.') || self.type_in(to, word).is_none() {
            return Ok(None);
        }
        if crate::type_check::names::is_runtime_global_name(word) {
            return Ok(Some(placed_builtin(word)));
        }
        // ⚠ 黙って `to` の型にしない（関数の中の `enum`・外部言語のクラスなど、ここで決められない名前）
        Err(format!(
            "TemplateError: the type argument `{word}` cannot be passed to a template of module `{to}`, because that module also \
             declares a type named `{word}` and `{word}` is not a top-level Arrow type here; rename one of them"
        ))
    }

    /// [`Self::place`] の綴り（か、`file` の中の名前）で書いた型の基底の trait。Arrow のファイルが宣言した型でなければ `None`。
    pub(super) fn bases(&self, name: &str) -> Option<&Vec<String>> {
        let (home, name) = split_placed(name)?;
        let file = match home {
            TypeHome::Main => "",
            TypeHome::Module(m) => m,
            TypeHome::Builtin => return None,
        };
        self.files.get(file)?.bases.get(name)
    }
}
