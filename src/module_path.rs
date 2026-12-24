// module_path.rs — import の探索規則とモジュールの同一性（CPython 準拠・2026-10-02）。
//
// ⚠⚠ **探索の起点の規則はここが唯一の定義。** パーサ（全言語のローダ）と実行時
//   （`import[py]` の `sys.path`・C# のブリッジ探索・js-proc の設定探索）が同じ関数を呼ぶ。
//   以前は言語と段ごとに起点がばらばらで、サブディレクトリのファイルから上の階層を指す手段が無かった。
//
// ## 規則（全言語共通・CPython と同じ。計画: implementation_logs/IMPORT_RESOLUTION_PLAN.md）
//
// | 書き方 | 探す場所 |
// |---|---|
// | `import a.b` | **エントリのディレクトリ**（CPython の `sys.path[0]`）→ 言語ごとの外部の探索先 |
// | `import .a.b` / `from . import x` | import 文を書いたファイルのディレクトリ**だけ** |
// | `import ..a.b` / `from ..m import y` | 1 つ上のディレクトリ**だけ**（ドットが 1 つ増えるごとにさらに 1 つ上） |
//
// - ドット無しの書き方は、書いたファイルのディレクトリを**探さない**（CPython に暗黙の相対 import は無い）。
//   パッケージの中から同じディレクトリのモジュールを指すときは `from . import util` か `import pkg.util`。
// - 言語ごとの外部の探索先: Python の `python.search_paths` / `PYTHONPATH` / site-packages、
//   C# の `csharp.lib_paths`、js-proc のブリッジ側の解決。**ドット付きの書き方では見ない**。
// - ⚠ CPython との差（Arrow の拡張）: `import .x` / `import ..x` も書ける。相対 import は
//   エントリのファイルからも使え、エントリのディレクトリより上へも遡れる（CPython はどちらもエラー）。
//   サブディレクトリのファイルをエントリにして上の階層を読むため（利用者の報告した不具合 1）。
// - ⚠ 2026-10-02 午前の版（フェーズ 1）は「ドット無しも書いたファイルのディレクトリから・エントリの
//   ディレクトリは探さない」だった。利用者の決定で CPython 準拠へ改めた（フェーズ 4）。
//
// ## モジュールの同一性
//
// 実行時のモジュールキャッシュ・型レジストリ・展開器は、import 文の `module`
// （`["a", "b"]`）でモジュールを区別する。書いた綴りのままだと、別のディレクトリの
// 別のファイルが同じ `util` になり、**後から読んだ側が先に読んだ側の名前空間を受け取っていた**
// （実測: `util.ar` と `pkg/util.ar`）。
// ⇒ パーサが `module` を**ファイルごとに一意な名前**（[`ModuleNames::assign`]）へ書き換える。
//   名前はエントリのディレクトリからの相対パス（`pkg.util`）＝ CPython のモジュール名（`__name__`）。
//   エントリより上のディレクトリは [`PARENT_SEGMENT`] で表す（`__parent__.util`）。型の修飾名
//   （`pkg.util.Tag`）にも使うので、各部分は識別子でなければならない（`..` は使えない）。

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

/// エントリのディレクトリより上を表すモジュール名の部分（`..` の代わり）。
pub const PARENT_SEGMENT: &str = "__parent__";

/// パスを**字句的に**正規化する（`.` を消し、`..` を手前の部分と打ち消す）。fs は引かない。
///
/// ⚠ 打ち消せない `..`（相対パスの先頭）はそのまま残す。
/// ⚠ シンボリックリンクは解かない（`canonicalize` は Windows で `\\?\` 付きになり、
///   エラーメッセージに出るパスが読みにくくなる）。
pub fn normalize(p: &Path) -> PathBuf {
    let mut out: Vec<Component> = Vec::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => match out.last() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                // ルートより上へは行けない（`/..` は `/`）。
                Some(Component::RootDir) | Some(Component::Prefix(_)) => {}
                _ => out.push(c),
            },
            _ => out.push(c),
        }
    }
    out.iter().collect()
}

/// 絶対パスにしてから正規化する（キャッシュ・同一性の鍵用）。
pub fn absolute(p: &Path) -> PathBuf {
    if p.is_absolute() {
        return normalize(p);
    }
    match crate::import_fs::current_dir() {
        Some(cwd) => normalize(&cwd.join(p)),
        None => normalize(p),
    }
}

/// `path` をディレクトリ `base` からの相対にする（字句的に・fs は引かない。`base` より上は `..`）。エラーに出すファイル名を作業
/// ディレクトリによらない形にする（付属 DLL・full_compile_plan.md 3-3）。
/// ⚠ 先頭（ドライブ・ルート）を共有しないとき（別のドライブ）は、相対にできないので絶対パスのまま返す。
pub fn relative_to(path: &Path, base: &Path) -> PathBuf {
    let (path, base) = (absolute(path), absolute(base));
    let file: Vec<Component> = path.components().collect();
    let dir: Vec<Component> = base.components().collect();
    let common = file.iter().zip(&dir).take_while(|(a, b)| a == b).count();
    if common == 0 {
        return path;
    }
    let mut out = PathBuf::new();
    for _ in common..dir.len() {
        out.push("..");
    }
    for c in &file[common..] {
        out.push(c.as_os_str());
    }
    out
}

/// import の探索の起点（[`search_base`] とエントリのディレクトリの使い分け）。
///
/// - `level` 0（ドット無し）… `entry_dir`（CPython の `sys.path[0]`）
/// - `level` ≥ 1 … `file_dir`（import 文を書いたファイルのディレクトリ）から数える
pub fn import_base(file_dir: &Path, entry_dir: &Path, level: u32) -> PathBuf {
    if level == 0 {
        entry_dir.to_path_buf()
    } else {
        search_base(file_dir, level)
    }
}

/// 相対 import の起点。`dir` は import 文を書いたファイルのディレクトリ、`level` は先頭のドットの数。
///
/// - `level` 0・1（`.`）… `dir` そのもの
/// - `level` k（k ≥ 2）… `dir` の k-1 個上
pub fn search_base(dir: &Path, level: u32) -> PathBuf {
    if level <= 1 {
        return dir.to_path_buf();
    }
    let mut p = dir.to_path_buf();
    for _ in 1..level {
        p.push("..");
    }
    normalize(&p)
}

/// **Arrow のソース**のモジュールか（`.ar` / `.arc`。旧名 `tl` 系を含む）。
///
/// ⚠ モジュールの名前の書き換え・型の修飾名・メンバーが確定した名前空間（無いメンバーは誤り）は、この言語だけに効く。
pub fn is_arrow_source_lang(lang: &str) -> bool {
    matches!(lang, "ar" | "tl" | "ar-auto" | "tl-auto" | "arc" | "tlc")
}

// ── どこで宣言した型かの分かる名前（open_bugs.md #145）──────────────────────────────
//
// テンプレートの具体化は、テンプレートのモジュールの中に置く。書いた側の型を指す型引数は、そこでも同じ型を指すように、宣言した場所を付けて書く
// （作るのは `meta_expand/type_homes.rs`）。`__` で始まるこの 3 つの頭は、利用者の書く型の名前には現れない。
// ⚠ 利用者に見せる文面では外す（[`shown_type`]）。

const PLACED_MAIN: &str = "__main__.";
const PLACED_MODULE: &str = "__module__.";
const PLACED_BUILTIN: &str = "__builtins__.";

/// [`split_placed`] が答える、型を宣言した場所。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeHome<'a> {
    /// 入口のファイル
    Main,
    /// モジュール（`a.b`）
    Module(&'a str),
    /// 組み込みの型
    Builtin,
}

/// モジュール `home`（入口は空文字列）が宣言した型 `name` の、どのモジュールの中でも同じ型を指す名前。
///
/// 例: `placed_name("a.b", "Dog")` → `__module__.a.b.Dog`、`placed_name("", "Dog")` → `__main__.Dog`
pub fn placed_name(home: &str, name: &str) -> String {
    if home.is_empty() { format!("{PLACED_MAIN}{name}") } else { format!("{PLACED_MODULE}{home}.{name}") }
}

/// 組み込みの型 `name` の、同じ名前の型を宣言したモジュールの中でも組み込みを指す名前。
pub fn placed_builtin(name: &str) -> String {
    format!("{PLACED_BUILTIN}{name}")
}

/// [`placed_name`] / [`placed_builtin`] の名前を、宣言した場所と名前（型引数が付いていればそれも）に分ける。ほかの名前は `None`。
///
/// 例: `__module__.a.b.Box[int]` → `(Module("a.b"), "Box[int]")`
pub fn split_placed(name: &str) -> Option<(TypeHome<'_>, &str)> {
    if !name.starts_with("__") {
        return None;
    }
    if let Some(rest) = name.strip_prefix(PLACED_MAIN) {
        return Some((TypeHome::Main, rest));
    }
    if let Some(rest) = name.strip_prefix(PLACED_BUILTIN) {
        return Some((TypeHome::Builtin, rest));
    }
    let rest = name.strip_prefix(PLACED_MODULE)?;
    let word = rest.find('[').unwrap_or(rest.len());
    let dot = rest[..word].rfind('.')?;
    Some((TypeHome::Module(&rest[..dot]), &rest[dot + 1..]))
}

/// 型の綴り `s` の中に [`placed_name`] / [`placed_builtin`] の名前があるか。
pub fn has_placed(s: &str) -> bool {
    s.contains("__") && (s.contains(PLACED_MAIN) || s.contains(PLACED_MODULE) || s.contains(PLACED_BUILTIN))
}

/// 利用者に見せる綴り: 宣言した場所の頭を外す（`Box[__main__.Dog]` → `Box[Dog]`、`__module__.m.Cow` → `m.Cow`）。
pub fn shown_type(s: &str) -> std::borrow::Cow<'_, str> {
    if !has_placed(s) {
        return std::borrow::Cow::Borrowed(s);
    }
    std::borrow::Cow::Owned(s.replace(PLACED_MAIN, "").replace(PLACED_MODULE, "").replace(PLACED_BUILTIN, ""))
}

/// 型の綴り `s` の中の名前（`.` でつないだものは 1 つ）を `f` で置き換える。`f` が `None` を返した名前と、値テンプレートの文字列
/// （`Quantity<|"m"|>`）の中はそのまま。
pub fn map_type_words<E>(s: &str, mut f: impl FnMut(&str) -> Result<Option<String>, E>) -> Result<String, E> {
    let mut parts: Vec<(bool, &str)> = Vec::new();
    let (mut from, mut in_word) = (0, false);
    crate::dep_syntax::each_char(s, &mut |i, c, quoted| {
        let is_word = !quoted && (c.is_alphanumeric() || c == '_' || c == '.');
        if is_word != in_word {
            parts.push((in_word, &s[from..i]));
            (from, in_word) = (i, is_word);
        }
    });
    parts.push((in_word, &s[from..]));
    let mut out = String::with_capacity(s.len());
    for (is_word, part) in parts {
        match if is_word { f(part)? } else { None } {
            Some(new) => out.push_str(&new),
            None => out.push_str(part),
        }
    }
    Ok(out)
}

/// 言語が**パッケージの階層**を持つか（Arrow / py・CPython 準拠・2026-10-02）。
///
/// これらの言語では `import a.b` が `a` を束縛し、パッケージ `a` → `a.b` を順に読み込む。
/// ⚠ 外部言語（cpp / cs / js / rs）のドット区切りは**ファイルの場所**なので対象外
///   （束縛は別名か末尾・cpp はヘッダの stem）。
pub fn has_packages(lang: &str) -> bool {
    is_arrow_source_lang(lang) || lang == "py"
}

/// 言語ごとの外部の探索先を見てよいか（ドット付きの書き方では見ない）。
pub fn uses_external_paths(level: u32) -> bool {
    level == 0
}

/// ソースに書かれた綴り（`..lib.helper`）。
pub fn written_spelling(level: u32, module: &[String]) -> String {
    format!("{}{}", ".".repeat(level as usize), module.join("."))
}

/// モジュールファイルの**同一性の鍵**（絶対パスから拡張子を落としたもの）。
///
/// - `a/b.ar` と `a/b.arc` は同じモジュール（コンパイル済みかどうかの違いだけ）。
/// - `a/b/__init__.ar` は `a/b`。
pub fn module_identity(file: &Path) -> PathBuf {
    let abs = absolute(file);
    let is_init = abs.file_stem().is_some_and(|s| s == "__init__");
    if is_init {
        return abs.parent().map(Path::to_path_buf).unwrap_or(abs);
    }
    abs.with_extension("")
}

/// **ディレクトリ**（パッケージ）の同一性の鍵（[`module_identity`] の `__init__` と同じになる）。
pub fn dir_identity(dir: &Path) -> PathBuf {
    absolute(dir)
}

/// 識別子として書ける綴りか（モジュール名の各部分・型の修飾名に使うため）。
fn is_ident(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && cs.all(|c| c.is_alphanumeric() || c == '_')
}

/// エントリのディレクトリ（`root`）からの相対で、モジュールの名前を作る。
///
/// `identity` は [`module_identity`] の結果。`root` より上は [`PARENT_SEGMENT`] になる。
/// 作れない（別のドライブ・識別子でないディレクトリ名を通る）ときは `None`。
pub fn root_relative_name(identity: &Path, root: &Path) -> Option<Vec<String>> {
    let root = absolute(root);
    let file: Vec<Component> = identity.components().collect();
    let base: Vec<Component> = root.components().collect();
    let common = file.iter().zip(&base).take_while(|(a, b)| a == b).count();
    // ⚠ 先頭（ドライブ・ルート）すら共有しないなら相対にできない。
    if common == 0 {
        return None;
    }
    let mut out: Vec<String> = Vec::new();
    for _ in common..base.len() {
        out.push(PARENT_SEGMENT.to_string());
    }
    for c in &file[common..] {
        let Component::Normal(s) = c else { return None };
        let s = s.to_str()?;
        if !is_ident(s) {
            return None;
        }
        out.push(s.to_string());
    }
    // エントリのディレクトリそのもの（`import .` 相当）は名前にならない。
    if out.is_empty() {
        return None;
    }
    Some(out)
}

/// ファイル ↔ モジュール名の対応表（プログラム全体で 1 つ。サブパーサと共有する）。
///
/// - 同じファイルは、どの綴りで import しても**同じ名前**になる（最初に付けた名前）。
///   例: `import util`（エントリから）と `import ..util`（`pkg/` から）。
/// - 違うファイルに同じ名前は付けない（付けようとしたら明示エラー）。
#[derive(Default, Debug)]
pub struct ModuleNames {
    by_identity: HashMap<PathBuf, Vec<String>>,
    by_name: HashMap<String, PathBuf>,
}

impl ModuleNames {
    /// `identity` のモジュールの名前を決める。初めてなら `preferred` を付ける。
    ///
    /// ⚠ `preferred` が別のファイルに付いていたら `Err`（2 つのファイルが同じ名前を取り合う）。
    pub fn assign(&mut self, identity: &Path, preferred: Vec<String>) -> Result<Vec<String>, String> {
        if let Some(name) = self.by_identity.get(identity) {
            return Ok(name.clone());
        }
        let joined = preferred.join(".");
        if let Some(other) = self.by_name.get(&joined) {
            if other != identity {
                return Err(format!(
                    "module name '{joined}' refers to two different files: '{}' and '{}'",
                    other.display(),
                    identity.display()
                ));
            }
        }
        self.by_name.insert(joined, identity.to_path_buf());
        self.by_identity.insert(identity.to_path_buf(), preferred.clone());
        Ok(preferred)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn placed_names_split_into_the_home_and_the_name() {
        assert_eq!(placed_name("", "Dog"), "__main__.Dog");
        assert_eq!(split_placed("__main__.Dog"), Some((TypeHome::Main, "Dog")));
        assert_eq!(split_placed("__module__.a.b.Box[__main__.Dog]"), Some((TypeHome::Module("a.b"), "Box[__main__.Dog]")));
        assert_eq!(split_placed(&placed_builtin("KeyError")), Some((TypeHome::Builtin, "KeyError")));
        assert_eq!(split_placed("a.b.Dog"), None);
        // 上のディレクトリのモジュールは、利用者の書く名前も `__` で始まる
        assert_eq!(split_placed("__parent__.util.Dog"), None);
        assert_eq!(shown_type("Box[__module__.m.Cow]"), "Box[m.Cow]");
    }

    #[test]
    fn type_words_are_replaced_whole() {
        let f = |w: &str| Ok::<_, ()>((w == "Dog").then(|| "__main__.Dog".to_string()));
        assert_eq!(map_type_words("dict[str, list[Dog]]", f), Ok("dict[str, list[__main__.Dog]]".to_string()));
        assert_eq!(map_type_words("m.Dog", f), Ok("m.Dog".to_string()));
        assert_eq!(map_type_words("Tagged<|\"Dog\"|>", f), Ok("Tagged<|\"Dog\"|>".to_string()));
    }

    #[test]
    fn normalize_folds_parent_components() {
        assert_eq!(normalize(&p("pkg/../util.ar")), p("util.ar"));
        assert_eq!(normalize(&p("a/./b/../c")), p("a/c"));
        // 打ち消せない `..` は残す。
        assert_eq!(normalize(&p("../x")), p("../x"));
        assert_eq!(normalize(&p("a/../../x")), p("../x"));
        // 空のディレクトリ（`main.ar` の親）は空のまま。
        assert_eq!(normalize(&p("")), p(""));
    }

    #[test]
    fn search_base_by_level() {
        assert_eq!(search_base(&p("pkg"), 0), p("pkg"));
        assert_eq!(search_base(&p("pkg"), 1), p("pkg"));
        assert_eq!(search_base(&p("pkg"), 2), p(""));
        assert_eq!(search_base(&p("pkg"), 3), p(".."));
        assert_eq!(search_base(&p("a/b"), 3), p(""));
    }

    #[test]
    fn relative_to_goes_up_with_parent_components() {
        let root = absolute(&p("proj/app"));
        assert_eq!(relative_to(&root.join("run.ar"), &root), p("run.ar"));
        assert_eq!(relative_to(&root.join("sub/m.ar"), &root), p("sub/m.ar"));
        assert_eq!(relative_to(&absolute(&p("proj/lib/util.ar")), &root), p("../lib/util.ar"));
        // 相対で渡しても、作業ディレクトリからの絶対パスとして比べる
        assert_eq!(relative_to(&p("proj/lib/util.ar"), &p("proj/app")), p("../lib/util.ar"));
    }

    #[cfg(windows)]
    #[test]
    fn relative_to_keeps_another_drive_absolute() {
        assert_eq!(relative_to(&p(r"Z:\x\m.ar"), &p(r"Y:\app")), p(r"Z:\x\m.ar"));
    }

    #[test]
    fn written_spelling_keeps_dots() {
        let m = vec!["lib".to_string(), "helper".to_string()];
        assert_eq!(written_spelling(0, &m), "lib.helper");
        assert_eq!(written_spelling(2, &m), "..lib.helper");
    }

    #[test]
    fn identity_drops_extension_and_init() {
        let root = absolute(&p("proj"));
        assert_eq!(module_identity(&p("proj/a.ar")), root.join("a"));
        assert_eq!(module_identity(&p("proj/a.arc")), root.join("a"));
        assert_eq!(module_identity(&p("proj/a/__init__.ar")), root.join("a"));
    }

    #[test]
    fn root_relative_names() {
        let root = absolute(&p("proj/pkg"));
        let id = |s: &str| module_identity(&p(s));
        assert_eq!(root_relative_name(&id("proj/pkg/util.ar"), &root).unwrap(), ["util"]);
        assert_eq!(root_relative_name(&id("proj/pkg/a/b.ar"), &root).unwrap(), ["a", "b"]);
        assert_eq!(
            root_relative_name(&id("proj/util.ar"), &root).unwrap(),
            [PARENT_SEGMENT, "util"]
        );
        assert_eq!(
            root_relative_name(&id("proj/lib/helper.ar"), &root).unwrap(),
            [PARENT_SEGMENT, "lib", "helper"]
        );
        // 識別子でないディレクトリ名を通るなら作れない。
        assert!(root_relative_name(&id("proj/pkg/my-dir/x.ar"), &root).is_none());
    }

    #[test]
    fn names_are_unique_per_file() {
        let mut names = ModuleNames::default();
        let a = p("/proj/util");
        let b = p("/proj/pkg/util");
        assert_eq!(names.assign(&a, vec!["util".into()]).unwrap(), ["util"]);
        // 同じファイルは最初の名前のまま。
        assert_eq!(names.assign(&a, vec!["other".into()]).unwrap(), ["util"]);
        // 違うファイルが同じ名前を取ろうとしたらエラー。
        assert!(names.assign(&b, vec!["util".into()]).is_err());
        assert_eq!(names.assign(&b, vec!["pkg".into(), "util".into()]).unwrap(), ["pkg", "util"]);
    }
}
