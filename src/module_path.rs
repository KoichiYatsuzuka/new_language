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
// | `import std_lib.a` | エントリのディレクトリ → **付属の標準ライブラリ**（`arrow.exe` の隣の `std_lib/`・[`arrow_search_dirs`]） |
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

/// 「どのモジュールから書いても同じ型を指す綴り」の先頭（`__mod__.pkg.util.Tag`・入口のファイルの型は `__mod__.__main__.Tag`）。
///
/// 単相化が、テンプレートのモジュールの本体に置く具体化の型引数に使う（`meta_expand::type_names`・open_bugs.md の #45）。利用者は書かない。
/// ⚠ 頭を識別子の形にしてあるので、型の綴りを読む所（`.` で区切った名前）はそのまま読める。続きは名前空間のメンバーの形なので、
///   名前の置き換え（`template_subst::subst_type`）も受けない。
pub const ABSOLUTE_PREFIX: &str = "__mod__.";

/// [`ABSOLUTE_PREFIX`] の後で、入口のファイルを表すモジュール名。
pub const ENTRY_SEGMENT: &str = "__main__";

/// 入口のファイルの型のうち、取り込んだモジュールにも同じ名前の型があるもの（`Tag`）の、[`ABSOLUTE_PREFIX`] の後のモジュール名
/// （`__mod__.__entry__.Tag`・open_bugs.md の #101）。型レジストリは入口のファイルの型を素の名前で持ち、素の名前は引くたびに今の文脈で
/// 引き直すので、`core` の本体の検査の中では `core.Tag` と書き分けられない。この綴りの型だけは `__entry__.Tag` の名前で登録する。
pub const CLASHING_ENTRY_SEGMENT: &str = "__entry__";

/// 組み込みの例外（`KeyError`）のうち、置くモジュールに同じ名前の型があるものの、[`ABSOLUTE_PREFIX`] の後のモジュール名
/// （`__mod__.__builtins__.KeyError`・open_bugs.md の #160）。型レジストリも、その例外だけは `__builtins__.KeyError` の名前で持つ。
pub const BUILTIN_SEGMENT: &str = "__builtins__";

thread_local! {
    /// 入口のファイルを、型レジストリに 1 つのモジュール（[`ENTRY_SEGMENT`]）として登録しているか（[`with_entry_as_module`]）。
    static ENTRY_IS_MODULE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// 単独で動くプログラムの一部としてコンパイルしているモジュールの、プログラムでの名前（[`with_program_module`]）。
    static PROGRAM_MODULE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// 単独で動くプログラムのモジュール `name`（入口は空）のコンパイル `f` を走らせる。
///
/// モジュールは 1 つずつ、それだけを入口として読むので、その型は `__mod__.__main__.Item` になる。プログラムの中では
/// `__mod__.<name>.Item` なので、機械語に焼き付く名前（テンプレートのメソッドの具体化）は [`program_absolute`] でそろえる。
/// ⚠ `--compile` の `.arc` は、どのプログラムのどの名前で読まれるか分からないので、これを使わない（[`in_program_module`] が偽）。
pub fn with_program_module<R>(name: &str, f: impl FnOnce() -> R) -> R {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            PROGRAM_MODULE.set(self.0.take());
        }
    }
    let _restore = Restore(PROGRAM_MODULE.replace(Some(name.to_string())));
    f()
}

/// [`with_program_module`] の中か。中なら、モジュールの本体の並びも、型の名前も、走らせるプログラムと同じ。
pub fn in_program_module() -> bool {
    PROGRAM_MODULE.with_borrow(|m| m.is_some())
}

/// 今コンパイルしているモジュールで求めた綴り `spelling`（[`ABSOLUTE_PREFIX`] から書く）を、プログラムの中での綴りにする。
/// 例: モジュール `nat.mm` の `list[__mod__.__main__.Item]` → `list[__mod__.nat.mm.Item]`
pub fn program_absolute(spelling: String) -> String {
    PROGRAM_MODULE.with_borrow(|m| match m.as_deref() {
        None | Some("") => spelling,
        Some(name) => {
            spelling.replace(&format!("{ABSOLUTE_PREFIX}{ENTRY_SEGMENT}."), &format!("{ABSOLUTE_PREFIX}{name}."))
        }
    })
}

/// モジュール `module` の、プログラムの中での名前: 今コンパイルしているモジュールは入口（空文字列）として読んでいるので、その名前にする。
fn program_name(module: &str) -> std::borrow::Cow<'_, str> {
    match PROGRAM_MODULE.with_borrow(|m| m.clone()) {
        Some(name) if module.is_empty() => std::borrow::Cow::Owned(name),
        _ => std::borrow::Cow::Borrowed(module),
    }
}

/// 入口のファイルをモジュール `__main__` として登録した型レジストリで `f` を走らせる: `__mod__.__main__.Tag` と `__mod__.__entry__.Tag` は、
/// 素の名前でなく `__main__.Tag` になる。単独で動くプログラムのモジュールを 1 つずつ検査するとき、素の名前はそのモジュール自身の型なので使う
/// （`TypeChecker::check_module_with_instances`）。
pub fn with_entry_as_module<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            ENTRY_IS_MODULE.set(self.0);
        }
    }
    let _restore = Restore(ENTRY_IS_MODULE.replace(true));
    f()
}

/// [`with_entry_as_module`] の中か。
pub fn entry_is_module() -> bool {
    ENTRY_IS_MODULE.get()
}

/// 入口のファイルの、名前がほかのモジュールとぶつかる型 `name` の綴り（[`CLASHING_ENTRY_SEGMENT`]）。
pub fn clashing_entry_type(name: &str) -> String {
    absolute_type(CLASHING_ENTRY_SEGMENT, name)
}

/// [`ABSOLUTE_PREFIX`] の後の `path` が入口のファイルのものなら、その名前（`__main__.Tag`・`__entry__.Tag` → `Tag`）。
pub fn entry_name(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(ENTRY_SEGMENT).or_else(|| path.strip_prefix(CLASHING_ENTRY_SEGMENT))?;
    rest.strip_prefix('.')
}

/// 組み込みの例外の綴り（`__mod__.__builtins__.KeyError` か、型レジストリでの `__builtins__.KeyError`）なら、その名前。
pub fn builtin_name(name: &str) -> Option<&str> {
    name.strip_prefix(ABSOLUTE_PREFIX).unwrap_or(name).strip_prefix(BUILTIN_SEGMENT)?.strip_prefix('.')
}

/// [`home_alias`] の先頭。
const HOME_PREFIX: &str = "__home__";

/// モジュール `from` のクラスが別のモジュールの trait を継ぐとき、クラスに入れた写しが trait のモジュール `to`（`m.tm`）の名前を引く、隠れた
/// 別名（`trait_home.rs`・open_bugs.md #38）。
///
/// `from` のディレクトリからの相対で書く（`__home__<上る数>__<その先>`）。モジュールの名前は入口のファイルのディレクトリからの名前なので、同じ
/// モジュールでも入口によって変わる。別名はコンパイル済みのコードに焼き付くので、コンパイルしたときと読み込むときで変わってはいけない。
///
/// - `home_alias("m.heir", "m.tm")` == `"__home__0__tm"`（`m/heir.ar` を入口にすれば `home_alias("", "tm")` で、同じ）
/// - `home_alias("m.heir", "tm")` == `"__home__1__tm"`
///
/// 付属の標準ライブラリの外から、その中（`std_lib.…`）を指すときは、入口からの名前のまま使う: 名前はどの入口から見ても同じで、`from` との位置の
/// 関係は決まっていない（`home_alias("pkg.m", "std_lib.tm")` == `"__home____main____std_lib__dot__tm"`）。
/// ⚠ 名前だけで決めるので、エントリのディレクトリに自分で置いた `std_lib/` も同じ扱い。その trait を継ぐモジュールを `pkg/` の中で `--compile` すると、
///   別名が合わず、名前が無いという実行時のエラーになる。
///
/// 単独で動くプログラムのモジュールを 1 つずつコンパイルするとき（[`with_program_module`]）、入口として読んでいるモジュール（空文字列）の
/// 名前はプログラムの中での名前にする: `to` はプログラムの入口からの名前で、別名は走らせるプログラムのものと同じでなければならない。
pub fn home_alias(from: &str, to: &str) -> String {
    let from = &*program_name(from);
    let ups = |path: &[&str]| path.iter().take_while(|s| **s == PARENT_SEGMENT).count();
    let from: Vec<&str> = from.split('.').collect();
    let dir = &from[..from.len() - 1];
    let to: Vec<&str> = to.split('.').collect();
    if to[0] == STD_LIB && from[0] != STD_LIB {
        return format!("{HOME_PREFIX}{ENTRY_SEGMENT}__{}", to.join("__dot__"));
    }
    let common = dir.iter().zip(&to[..to.len() - 1]).take_while(|(a, b)| a == b).count();
    let (dir, to) = (&dir[common..], &to[common..]);
    // `dir` が入口より上のディレクトリなら、`to` へ下りるディレクトリの名前が分からないので、入口からの名前のまま使う
    let climbed = ups(to);
    let up = if ups(dir) > 0 { ENTRY_SEGMENT.to_string() } else { (dir.len() + climbed).to_string() };
    let rest = if ups(dir) > 0 { to } else { &to[climbed..] };
    format!("{HOME_PREFIX}{up}__{}", rest.join("__dot__"))
}

/// 文字列の中の、モジュール `from` に置いた [`home_alias`] を、モジュールの名前にする（`from` が `m.heir` なら `__home__0__tm.Tag` → `m.tm.Tag`）。
pub fn resolve_home<'a>(from: &str, text: &'a str) -> std::borrow::Cow<'a, str> {
    if !text.contains(HOME_PREFIX) {
        return std::borrow::Cow::Borrowed(text);
    }
    let from = &*program_name(from);
    let dir: Vec<&str> = from.split('.').collect();
    let dir = &dir[..dir.len() - 1];
    map_home(text, |up, rest| {
        let mut path: Vec<&str> = match up {
            None => Vec::new(),
            Some(up) => {
                let kept = dir.len().saturating_sub(up);
                let climbed = up.saturating_sub(dir.len());
                dir[..kept].iter().copied().chain(std::iter::repeat_n(PARENT_SEGMENT, climbed)).collect()
            }
        };
        path.push(rest);
        path.join(".")
    })
}

/// 文字列の中の [`home_alias`]（上る数 `up`・その先 `rest`。`up` が `None` なら `rest` は入口からの名前）を `f` の答えに置き換える。
fn map_home(text: &str, f: impl Fn(Option<usize>, &str) -> String) -> std::borrow::Cow<'_, str> {
    if !text.contains(HOME_PREFIX) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut parts = text.split(HOME_PREFIX);
    let mut out = parts.next().unwrap_or_default().to_string();
    for p in parts {
        let end = p.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(p.len());
        let digits = p.find(|c: char| !c.is_ascii_digit()).unwrap_or(p.len());
        let up = p[..digits].parse().ok();
        let head = if up.is_some() { digits } else { ENTRY_SEGMENT.len() };
        out += &f(up, &p[(head + "__".len()).min(end)..end].replace("__dot__", "."));
        out += &p[end..];
    }
    std::borrow::Cow::Owned(out)
}

/// 名前 `name` の頭が [`home_alias`] か。
pub fn is_home_alias(name: &str) -> bool {
    name.starts_with(HOME_PREFIX)
}

/// 文字列の中の型の綴りを、利用者に見せる形にする（[`strip_absolute`] に加えて `__entry__.Tag` → `Tag`・`__builtins__.KeyError` → `KeyError`・
/// [`home_alias`] → モジュールのファイルの名前。どのモジュールに置いた別名か分かるところでは [`resolve_home`] を使う）。
pub fn shown_type(text: &str) -> std::borrow::Cow<'_, str> {
    let mut text = strip_absolute(text);
    if text.contains(HOME_PREFIX) {
        text = std::borrow::Cow::Owned(map_home(&text, |_, rest| rest.to_string()).into_owned());
    }
    if !text.contains(CLASHING_ENTRY_SEGMENT) && !text.contains(BUILTIN_SEGMENT) {
        return text;
    }
    std::borrow::Cow::Owned(text.replace(&format!("{CLASHING_ENTRY_SEGMENT}."), "").replace(&format!("{BUILTIN_SEGMENT}."), ""))
}

/// モジュール `module`（入口のファイルは空文字列）の型 `name` の、どのモジュールから書いても同じ型を指す綴り。
pub fn absolute_type(module: &str, name: &str) -> String {
    let module = if module.is_empty() { ENTRY_SEGMENT } else { module };
    format!("{ABSOLUTE_PREFIX}{module}.{name}")
}

/// 型の綴り（`cs_probe.Person`）で使う、`import` 文の `module` の名前。C / C++ の `module` はヘッダのパスなので、束縛する名前と同じく
/// ヘッダの名前にする（拡張子とディレクトリを除く・open_bugs.md の #107）。
pub fn type_module_name(module: &[String]) -> String {
    match module {
        [header] if header.contains(|c: char| !(c.is_alphanumeric() || c == '_')) => {
            let stem = Path::new(header).file_stem().map_or(header.as_str().into(), |s| s.to_string_lossy());
            stem.replace(|c: char| !(c.is_alphanumeric() || c == '_'), "_")
        }
        _ => module.join("."),
    }
}

/// 文字列の中の [`absolute_type`] の綴りを、型レジストリの修飾名（`pkg.util.Tag`・入口のファイルの型は `Tag` か `__entry__.Tag`）にする。
pub fn strip_absolute(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains(ABSOLUTE_PREFIX) {
        return std::borrow::Cow::Borrowed(text);
    }
    if entry_is_module() {
        let clashing = format!("{ABSOLUTE_PREFIX}{CLASHING_ENTRY_SEGMENT}.");
        return std::borrow::Cow::Owned(text.replace(&clashing, &format!("{ENTRY_SEGMENT}.")).replace(ABSOLUTE_PREFIX, ""));
    }
    let entry = format!("{ABSOLUTE_PREFIX}{ENTRY_SEGMENT}.");
    std::borrow::Cow::Owned(text.replace(&entry, "").replace(ABSOLUTE_PREFIX, ""))
}

/// 付属の標準ライブラリのフォルダの名前で、そのモジュールの名前の頭（`std_lib.class_tools`・metafn_env_plan.md D-10）。
pub const STD_LIB: &str = "std_lib";

/// Arrow のモジュール `module` を探すディレクトリ（探す順）: 起点 `base`（[`import_base`]）と、ドット無しの `std_lib…` なら、付属の `std_lib/` が
/// あるところ。
///
/// `base` に自分の `std_lib`（フォルダか `std_lib.ar`）があれば、それだけを見る（CPython で、先に見つけたパッケージが後のものを隠すのと同じ。
/// 2 つを混ぜると、`std_lib` という 1 つの名前が 2 つのフォルダを指す）。
pub fn arrow_search_dirs(level: u32, module: &[String], base: PathBuf) -> Vec<PathBuf> {
    if !uses_external_paths(level) || module.first().is_none_or(|m| m != STD_LIB) {
        return vec![base];
    }
    let own = base.join(STD_LIB);
    let hidden = crate::import_fs::is_dir(&own) || ["ar", "arc"].iter().any(|e| crate::import_fs::exists(&own.with_extension(e)));
    let home = crate::import_fs::std_lib_home().filter(|_| !hidden).map(Path::to_path_buf);
    std::iter::once(base).chain(home).collect()
}

/// `path` が、`home` にある標準ライブラリの中なら、`home` からの相対（`std_lib/class_tools/__init__.ar`）。エントリのディレクトリ `root` も
/// その中なら（標準ライブラリのファイルを入口にした）`None`: ふつうのプログラムと同じに扱う。
fn in_std_lib<'a>(path: &'a Path, root: &Path, home: &Path) -> Option<&'a Path> {
    let lib = home.join(STD_LIB);
    (path.starts_with(&lib) && !absolute(root).starts_with(&lib)).then(|| path.strip_prefix(home).expect("the library is inside its home"))
}

/// 単独で動くプログラム（入口のディレクトリが `root`）の中での、ファイル `path` の置き場所。付属の標準ライブラリのファイルは、入口の隣の `std_lib/`
/// にあるものとして置く（`arrow.exe` の場所は、別のドライブのこともあり、プログラムとは関係が無い）。ほかは元のまま。
pub fn program_place(path: &Path, root: &Path) -> PathBuf {
    std_lib_file(path, root).map_or_else(|| path.to_path_buf(), |rel| absolute(root).join(rel))
}

/// `path` が付属の標準ライブラリのファイルなら、`std_lib/` から書いた位置（[`in_std_lib`]）。
pub fn std_lib_file<'a>(path: &'a Path, root: &Path) -> Option<&'a Path> {
    crate::import_fs::std_lib_home().and_then(|home| in_std_lib(path, root, home))
}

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

/// モジュールを区別する鍵に使う言語。Arrow のソースはタグ（`import` / `import[ar]` / `import[arc]`）が違っても同じモジュールなので、1 つにまとめる
/// （open_bugs.md #157・以前はタグごとに別のモジュールになり、本体が 2 回走って、クラスも別の型だった）。ほかの言語はタグのまま。
pub fn module_lang(lang: &str) -> &str {
    if is_arrow_source_lang(lang) {
        "ar"
    } else {
        lang
    }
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
/// `identity` は [`module_identity`] の結果。`root` より上は [`PARENT_SEGMENT`] になる。付属の標準ライブラリのモジュールは、置き場所によらず
/// `std_lib.class_tools`（相対の書き方で届いても同じ）。
/// 作れない（別のドライブ・識別子でないディレクトリ名を通る）ときは `None`。
pub fn root_relative_name(identity: &Path, root: &Path) -> Option<Vec<String>> {
    let placed = program_place(identity, root);
    let (identity, root) = (&*placed, absolute(root));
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
    fn entry_types_keep_a_name_of_their_own_only_when_they_clash() {
        // 入口のファイルの型は素の名前、ほかのモジュールと名前がぶつかるものは別の名前で登録し、どちらも利用者には素の名前で見せる
        let (plain, clashing) = (absolute_type("", "Tag"), clashing_entry_type("Tag"));
        assert_eq!(strip_absolute(&plain), "Tag");
        assert_eq!(strip_absolute(&clashing), "__entry__.Tag");
        for t in [&plain, &clashing] {
            assert_eq!(entry_name(t.strip_prefix(ABSOLUTE_PREFIX).unwrap()), Some("Tag"));
            assert_eq!(shown_type(&format!("Box[{t}, list[{t}]]")), "Box[Tag, list[Tag]]");
        }
        let builtin = absolute_type(BUILTIN_SEGMENT, "KeyError");
        assert_eq!([builtin_name(&builtin), builtin_name(&strip_absolute(&builtin)), builtin_name("KeyError")], [Some("KeyError"), Some("KeyError"), None]);
        assert_eq!(shown_type(&format!("Box[{builtin}]")), "Box[KeyError]");
        assert_eq!(shown_type(&absolute_type("a.b", "Tag")), "a.b.Tag");
        assert_eq!(entry_name("a.b.Tag"), None);
        assert_eq!(entry_name("__main__x.Tag"), None);
    }

    #[test]
    fn home_aliases_do_not_depend_on_the_entry() {
        // 同じ 2 つのファイル（heir.ar と tm.ar）を、`m/` の外・中の入口から見る
        assert_eq!(home_alias("m.heir", "m.tm"), "__home__0__tm");
        assert_eq!(home_alias("", "tm"), "__home__0__tm");
        assert_eq!(home_alias("m.heir", "tm"), home_alias("", "__parent__.tm"));
        assert_eq!(home_alias("m.sub.heir", "m.lib.tm"), home_alias("", "__parent__.lib.tm"));
        // パッケージそのもの（`m/__init__.ar`）
        assert_eq!(home_alias("m.heir", "m"), "__home__1__m");
        // 単独で動くプログラムのモジュールは、入口として読んでも、プログラムの中と同じ別名になる
        with_program_module("m.heir", || {
            assert_eq!(home_alias("", "m.tm"), home_alias("m.heir", "m.tm"));
            assert_eq!(home_alias("m.other", "tm"), "__home__1__tm");
            assert_eq!(resolve_home("", "__home__0__tm.Tag"), "m.tm.Tag");
        });
        for (from, to) in [
            ("m.heir", "m.tm"),
            ("", "a.b.tm"),
            ("m.sub.heir", "m.lib.tm"),
            ("m.heir", "__parent__.x.tm"),
            ("__parent__.heir", "m.tm"),
            ("__parent__.a.heir", "__parent__.b.tm"),
            ("m.heir", "m"),
        ] {
            let text = format!("list[{}.Tag, int]", home_alias(from, to));
            assert_eq!(resolve_home(from, &text), format!("list[{to}.Tag, int]"), "{from} -> {to}");
        }
        assert_eq!(shown_type(&home_alias("", "a.b.tm")), "a.b.tm");
        assert_eq!(shown_type(&home_alias("__parent__.heir", "m.tm")), "m.tm");
    }

    #[test]
    fn the_standard_library_has_the_same_names_everywhere() {
        let (home, app) = (absolute(&p("arrow")), absolute(&p("work/app")));
        let file = home.join("std_lib/tools/__init__.ar");
        assert_eq!(in_std_lib(&file, &app, &home), Some(Path::new("std_lib/tools/__init__.ar")));
        // 標準ライブラリの隣のファイル・標準ライブラリのファイルを入口にしたとき
        assert_eq!(in_std_lib(&home.join("other.ar"), &app, &home), None);
        assert_eq!(in_std_lib(&file, &home.join("std_lib/tools"), &home), None);
        // 相対の書き方で届いたファイル（リポジトリの中のプログラムの `from ..std_lib.class_tools import ..`）も同じ名前
        let real = crate::import_fs::std_lib_home().expect("this repository has std_lib/").join("std_lib");
        assert_eq!(root_relative_name(&real.join("class_tools"), &app).unwrap(), ["std_lib", "class_tools"]);
        assert_eq!(root_relative_name(&real, &app).unwrap(), ["std_lib"]);
        assert_eq!(program_place(&real.join("class_tools/__init__.ar"), &app), app.join("std_lib/class_tools/__init__.ar"));
        // 名前から作る別名も、使うモジュールの場所と、入口によらない
        assert_eq!(home_alias("pkg.m", "std_lib.tools"), home_alias("", "std_lib.tools"));
        assert_eq!(home_alias("std_lib.tools", "std_lib.other"), home_alias("", "other"));
        assert_eq!(home_alias("std_lib.tools.a", "std_lib.other"), home_alias("", "__parent__.other"));
        assert_eq!(resolve_home("pkg.m", &format!("{}.Tag", home_alias("pkg.m", "std_lib.tools"))), "std_lib.tools.Tag");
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
