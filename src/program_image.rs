// program_image.rs — 単独で動くプログラムの「写し」: 構文解析・メタ関数の展開・型検査を済ませた形を、起動時に読む（full_compile_plan.md 6-2・D-19）。
//
// 以前は、単独で動くプログラムも、起動するたびに `.arc` に埋め込んだソースから同じ処理をやり直していた。写しは、ビルドのとき
// （`partial_compiler::standalone`）に入口から届く全モジュールを処理した結果で、`modules/program.image` に置く（`standalone.json` の `image`）。
// 中身のバイト列は `crate::image_codec`。書いた arrow と同じビルドだけが読む（`standalone.json` の `runtime`）。
//
// 構文木は、走らせるときに読む部分だけを書く（関数の本体や最上位の文の中身は機械語にあり、写しには残さない・[`runtime_tree`]・6-6）。
// `.arc` から読むのは機械語だけで（exe に直接リンクしたプログラムには `.arc` も無い・6-7）、元のソースはどこにも入らない。`arrow.exe` は
// 今までどおり `.ar` / `.arc` のソースから処理する。

mod runtime_tree;

use crate::ast::Stmt;
use crate::image_codec::{self, WritePaths};
use crate::partial_compiler::ModuleNative;
use crate::readonly_fns::ReadonlyFns;
use crate::type_check::AstAnnotations;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// 走らせるだけになったプログラム（入口のソースから作るもの・写しから読むもの）。
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Prepared {
    /// 展開と名前の解決を済ませた最上位の文。`import` 文は import 先の本体を持つ
    pub stmts: Vec<Stmt>,
    /// 式ごとの型
    pub annotations: AstAnnotations,
    /// 引数を写さずに渡せる関数の名前
    pub readonly: ReadonlyFns,
    /// 展開で消えたメタ関数（名前 → コードを置くものか）。実行時の `NameError` に理由を書き添える
    #[serde(with = "image_codec::sorted")]
    pub metafns: HashMap<String, bool>,
    /// 型検査の警告（走らせるたびに出す）
    pub warnings: Vec<String>,
}

/// import した Arrow のモジュール 1 つの、機械語の在りか。
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
pub struct ModuleCode {
    /// import のタグ（`ar-auto` / `ar` / `arc`）
    pub lang: String,
    /// `import` 文の本体につく名前（`pkg.util`）
    pub name: String,
    pub code: CodePlace,
    /// エラーに出すファイル名（入口のディレクトリからの相対）
    pub file: String,
}

/// 機械語の在りか。
#[derive(serde::Serialize, serde::Deserialize, Debug, PartialEq)]
pub enum CodePlace {
    /// `.arc`（`modules/` からの相対・`/` 区切り）
    Arc(String),
    /// exe に直接リンクしたモジュールの名前（公開の記号の頭になる・`crate::linked`・6-7）
    Linked(String),
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Image {
    program: Prepared,
    modules: Vec<ModuleCode>,
    /// 組み込みの型の宣言（`builtins.ars` を解析したもの）
    builtin_types: Vec<Stmt>,
    /// 依存型の構文を使うか（`dep_syntax::seen`。解析しないので、ビルドのときの答えを運ぶ）
    dependent: bool,
}

/// 写しのバイト列を作る。構文木と式ごとの型は、走らせるときに読むものだけにする（[`runtime_tree`]）。
pub fn write(mut program: Prepared, modules: Vec<ModuleCode>, paths: WritePaths) -> Result<Vec<u8>, String> {
    let (stmts, nodes) = runtime_tree::runtime_tree(&program.stmts);
    program.stmts = stmts;
    program.annotations.retain_nodes(&nodes);
    let image = Image { program, modules, builtin_types: crate::type_check::builtins::type_decls(), dependent: crate::dep_syntax::seen() };
    image_codec::write_with_paths(&image, paths).map_err(|e| format!("Error: cannot write the program image: {e}"))
}

/// 写し `file` を読む。機械語の在りかと組み込みの型の宣言は、このあとの処理が使うように置く。`modules` は `modules/`、`entry_dir` は入口の
/// `.arc` のディレクトリ（どちらも絶対パス）。
pub fn load(file: &Path, modules: &Path, entry_dir: &Path) -> Result<Prepared, String> {
    let broken = |e: String| format!("Error: cannot read '{}': {e}", file.display());
    let bytes = crate::import_fs::read(file).map_err(|e| broken(e.to_string()))?;
    let image: Image = image_codec::read_with_paths(&bytes, entry_dir).map_err(|e| broken(e.to_string()))?;
    let table = image.modules.into_iter().map(|m| {
        let place = match m.code {
            CodePlace::Arc(arc) => Found::Arc(arc.split('/').fold(modules.to_path_buf(), |p, part| p.join(part))),
            CodePlace::Linked(module) => Found::Linked(module),
        };
        ((m.lang, m.name), (place, m.file))
    });
    MODULES.with(|t| t.borrow_mut().extend(table));
    let types = image_codec::to_bytes(&image.builtin_types).map_err(|e| broken(e.to_string()))?;
    // ⚠ 1 つのプロセスで走らせるプログラムは 1 つ（`run_entry`）。2 度目に読んでも、組み込みの宣言は同じもの
    let _ = BUILTIN_TYPES.set(types);
    if image.dependent {
        crate::dep_syntax::note();
    }
    Ok(image.program)
}

thread_local! {
    /// まだ読み込んでいないモジュールの機械語の在りか（タグと名前 → 在りか・エラーに出すファイル名）
    static MODULES: RefCell<HashMap<(String, String), (Found, String)>> = RefCell::new(HashMap::new());
}

/// [`CodePlace`] の、`.arc` を絶対パスにしたもの。
enum Found {
    Arc(PathBuf),
    Linked(String),
}

/// 組み込みの型の宣言のバイト列。構文木は別のスレッドへ渡せないので、使うスレッドが 1 度ずつ読む。
static BUILTIN_TYPES: OnceLock<Vec<u8>> = OnceLock::new();

/// 写しから読んだプログラムの、モジュール `name`（`import[lang]` で読むもの）の機械語。写しに無ければ `None`。
pub fn module_code(lang: &str, name: &str) -> Result<Option<ModuleNative>, String> {
    let Some((place, file)) = MODULES.with(|t| t.borrow_mut().remove(&(lang.to_string(), name.to_string()))) else { return Ok(None) };
    let arc = match place {
        Found::Linked(module) => return Ok(linked_code(module, file)),
        Found::Arc(arc) => arc,
    };
    let loaded = crate::partial_compiler::load_tlc(&arc).map_err(|e| format!("NativeLoadError: cannot load '{file}': {e}"))?;
    Ok(loaded.native.map(|(_, payload)| ModuleNative { payload, module: Some(loaded.name), file: Some(file) }))
}

/// この exe に直接リンクしたモジュール `module` の機械語。文の無いモジュールはリンクするものが無いので `None`。`file` はエラーに出すファイル名。
pub fn linked_code(module: String, file: String) -> Option<ModuleNative> {
    let head = crate::partial_compiler::llvm_codegen::public_names::symbol_head(&module);
    crate::linked::has_module(&head)
        .then_some(ModuleNative { payload: crate::partial_compiler::NativePayload::Linked, module: Some(module), file: Some(file) })
}

/// 写しが持つ組み込みの型の宣言。写しから走らせていなければ `None`（`builtins.ars` を解析する）。
pub fn builtin_types() -> Option<Vec<Stmt>> {
    let bytes = BUILTIN_TYPES.get()?;
    // 同じプロセスの `load` が書いたバイト列なので、読めないことは無い
    Some(image_codec::from_bytes(bytes).expect("the built-in types were written by this process"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 文と式の種類をひととおり使ったプログラムを書いて読み、もう一度書くと同じバイト列になる（読み落とし・番号のずれが無い）。
    #[test]
    fn a_program_comes_back_the_same() {
        let source = r#"
enum Color:
    Red
    Blue

trait Named:
    fn name(self) -> str:
        return "n"

new_type Meter: float

class Point(Named):
    const K: int = 3
    static mut made: int = 0
    mut x: float
    private:
    let tag: str
    public:
    fn __init__(mut self, x: float, tag: str = "t") -> None:
        self.x = x
        self.tag = tag
        Point.made += 1

fn pick[T](xs: list[T], i: int) -> T:
    return xs[i]

gen count(n: int) -> int:
    for i in range(n):
        yield i

fn work(mut xs: list[int], more: int = 1) -> Union[int, None]:
    fn add(a: int) -> int:
        return a + more
    try:
        xs[0] = pick[int](xs, 1)
        xs[1:2] = [add(v) for v in xs if v > 0]
    except ValueError as e:
        raise e
    finally:
        pass
    match xs[0]:
        case 1:
            return None
        case _:
            return xs[-1]

let p = Point(1.5)
let m: Meter = Meter(2.0)
mut d: dict[str, int] = {"a": 1}
let v = if p.x > 1.0 ->int:
    block_return 1
else:
    block_return 2
for k, n in d.items():
    if n is int and not (k == "b"):
        print(f"{k}={n:>3}", [n, 2][0], (n, 1.5))
while v > 5:
    break
freeze d
"#;
        let tokens = crate::lexer::Lexer::new(source, "run.ar").tokenize();
        let mut parser = crate::parser::Parser::new(tokens, None);
        let stmts = parser.parse_program().expect("parse");
        let (mut stmts, metafns) =
            crate::meta_expand::expand_program_with_metafns(stmts, parser.node_counter(), parser.known_traits()).expect("expand");
        let (_, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
        let readonly = crate::readonly_fns::analyze(&stmts);
        let paths = || WritePaths { files: HashMap::new(), entry_dir: PathBuf::from("C:/work"), target: crate::build_target::Target::HOST };
        let read = |bytes: &[u8]| -> Image { image_codec::read_with_paths(bytes, Path::new("C:/work")).unwrap() };
        let program = Prepared { stmts, annotations, readonly, metafns, warnings: vec!["w".into()] };
        let whole = Image { program, modules: Vec::new(), builtin_types: crate::type_check::builtins::type_decls(), dependent: false };
        let bytes = image_codec::write_with_paths(&whole, paths()).unwrap();
        let back = read(&bytes);
        assert!(back.program.stmts.len() > 10 && !back.builtin_types.is_empty());
        assert!(image_codec::write_with_paths(&back, paths()).unwrap() == bytes);
        // 写しに書くのは、走らせるときに要る部分だけ。読んで書き直しても変わらない
        let trimmed = write(back.program, back.modules, paths()).unwrap();
        assert!(trimmed.len() < bytes.len());
        let back = read(&trimmed);
        assert!(write(back.program, back.modules, paths()).unwrap() == trimmed);
    }
}
