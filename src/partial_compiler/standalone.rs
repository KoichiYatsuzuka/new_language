// partial_compiler/standalone.rs — `arrow --standalone <入口> -o <フォルダ>`: 入口から届く全モジュールをコンパイルして 1 つのフォルダに出す
// （full_compile_plan.md 2-3）。
//
// 出すもの:
//
// ```text
// <フォルダ>/modules/standalone.json      {"format": 1, "entry": "app/run.arc"}
// <フォルダ>/modules/app/run.arc          入口
// <フォルダ>/modules/lib/util.arc         import したモジュール
// ```
//
// `modules/` の下は、元のファイルの位置関係（全モジュールの共通の祖先のディレクトリから）をそのまま写す。import は入口・書いたファイルの
// ディレクトリから探すので（`crate::module_path`）、同じ規則のまま同じモジュールに届き、モジュールの名前（`__parent__.lib.util`）も
// 変わらない。
//
// 流れ: 入口を読んで静的に検査しながら、読んだモジュールを記録する（`parser::imports::StandaloneScan`・外部言語の import はここでエラー）
// → 1 つずつコンパイルする（スレッドで並列）→ 全部できてから書く。1 つでも失敗したら何も書かない。
//
// ⚠ `--compile` と違い、モジュールは入口から import したときと同じ起点で読む（ドット無しの import は入口のディレクトリから）。

use crate::ast::Stmt;
use crate::lexer::Lexer;
use crate::parser::imports::{ScannedModule, StandaloneScan};
use crate::parser::Parser;
use crate::type_check::AstAnnotations;
use crate::{interpreter, meta_expand, module_path, partial_compiler};
use std::cell::RefCell;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

/// 出力のフォルダの中の、モジュールを置くディレクトリと、その中の入口の記録。
pub const MODULES_DIR: &str = "modules";
pub const MANIFEST: &str = "standalone.json";
const MANIFEST_FORMAT: u32 = 1;

/// ソースを構文解析・展開・静的に検査して、コンパイルに渡す形にする（`--compile` と `--standalone` が使う）。
///
/// - `root_dir`: 入口のディレクトリ（`None` ならこのファイル自身が入口）
/// - `scan`: 読んだモジュールの記録先
///
/// エラーは表示する文字列（静的なエラーは 1 行に 1 つ）。
pub fn analyze(
    source: &str,
    filename: &str,
    source_dir: Option<PathBuf>,
    root_dir: Option<&Path>,
    scan: Option<&Rc<RefCell<StandaloneScan>>>,
) -> Result<(Vec<Stmt>, AstAnnotations), String> {
    analyze_with_written(source, filename, source_dir, root_dir, scan).map(|(stmts, annotations, _)| (stmts, annotations))
}

/// [`analyze`] の結果に、書いたとおりの文を足したもの。依存型の構文は型検査の入口で消えるが、`.ars` には書いたとおりに載せるので、
/// 依存型を書いたプログラムでは消す前の写しを返す（書いていなければ `None`: 検査した後の文と同じ）。
pub fn analyze_with_written(
    source: &str,
    filename: &str,
    source_dir: Option<PathBuf>,
    root_dir: Option<&Path>,
    scan: Option<&Rc<RefCell<StandaloneScan>>>,
) -> Result<(Vec<Stmt>, AstAnnotations, Option<Vec<Stmt>>), String> {
    let mut parser = Parser::new(Lexer::new(source, filename).tokenize(), source_dir);
    if let Some(root) = root_dir {
        parser.set_root_dir(root.to_path_buf());
    }
    parser.standalone = scan.cloned();
    let stmts = parser.parse_program().map_err(|e| format!("ParseError: {e}{}", parser.error_location(&e)))?;
    // ⚠ 置いたコードも**同じカウンタ**から採番する（設計書 §0.3 / タスク 2-1）。
    let (node_counter, known_traits) = (parser.node_counter(), parser.known_traits());

    // メタ関数の展開（タスク 2-2）。
    // ⚠⚠ **通常実行と同じ場所に入れること。** 片方だけ直すと「実行では展開されるが
    //    コンパイルでは展開されない」という最悪の食い違いになる（設計書 2-2）。
    let mut stmts = meta_expand::expand_program(stmts, node_counter, known_traits)?;

    // 型検査と同時に AST 型解決層の注釈を生成する（#16 段階(c)）。
    // ネイティブ codegen はこの注釈を消費して自前の型再導出を置き換える。
    // node-id はこのモジュールのパーサが採番したもので、codegen が扱うのも同じ
    // トップレベル定義のみ（import 済みモジュールの body は `Stmt::Import` に入れ子で
    // 型検査も codegen も踏み込まない）＝ node-id 空間が一致する。
    // ⚠ 配線は 1 箇所（#88）。⚠ Phase R / R1 の解決は**コンパイル経路でも**要る（#11 R2-a）
    // — 通していなかった頃はネイティブ codegen だけが「名前で自前解決した AST」を見ていた。
    // ⚠ この入口は `Interpreter` を持たない（注釈は codegen が直接消費する）。
    let written = crate::dep_syntax::seen().then(|| stmts.clone());
    let (type_errors, _warnings, annotations) = interpreter::resolver::resolve_and_annotate(&mut stmts);
    if !type_errors.is_empty() {
        return Err(type_errors.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("\n"));
    }
    Ok((stmts, annotations, written))
}

/// コンパイルしたモジュール 1 つ（`modules/` からの相対のパス・`.arc` の中身・コンパイルした関数の数）。
struct Built {
    rel: PathBuf,
    bytes: Vec<u8>,
    functions: usize,
}

/// 入口 `entry`（`.ar` か `.arc`）から届く全モジュールをコンパイルして、`out/modules/` に置く。
pub fn build(entry: &Path, out: &Path) -> Result<(), String> {
    let modules_dir = out.join(MODULES_DIR);
    if modules_dir.exists() && !modules_dir.join(MANIFEST).is_file() {
        return Err(format!(
            "Error: '{}' already exists and was not made by `--standalone`; choose another output folder",
            modules_dir.display()
        ));
    }

    // 入口を検査しながら、届くモジュールを記録する。静的なエラーは import 先の分も入口の検査で出る
    let entry_module = read_entry(entry)?;
    let root_dir = entry.parent().unwrap_or(Path::new("")).to_path_buf();
    let scan = Rc::new(RefCell::new(StandaloneScan::default()));
    analyze(&entry_module.source, &entry_module.filename, Some(root_dir.clone()), None, Some(&scan))?;
    let scan = scan.take();

    let entry_abs = entry_module.path.clone();
    let mut modules = vec![entry_module];
    modules.extend(scan.modules);
    let base = common_dir(&modules, &scan.namespace_dirs)?;
    let jobs = distinct_modules(modules, &base)?;
    let built = compile_all(&jobs, &root_dir)?;

    // 書くのは全部できてから。隣に作ってから名前を変える（途中で失敗しても、前に作ったものは残る）
    let entry_rel = output_path(&entry_abs, &base);
    let existed = out.exists();
    let tmp = out.join(format!(".{MODULES_DIR}_{}.tmp", std::process::id()));
    write_modules(&tmp, &built, &scan.namespace_dirs, &base, &entry_rel)
        .and_then(|()| if modules_dir.exists() { std::fs::remove_dir_all(&modules_dir) } else { Ok(()) })
        .and_then(|()| std::fs::rename(&tmp, &modules_dir))
        .map_err(|e| {
            // ⚠ 片付けの失敗は無視してよい（元のエラーを知らせる。ここで作ったフォルダが残るだけ）
            let _ = std::fs::remove_dir_all(&tmp);
            if !existed {
                let _ = std::fs::remove_dir(out);
            }
            format!("Error: cannot write to '{}': {e}", out.display())
        })?;

    for b in &built {
        println!("Compiled : {} ({} function(s))", modules_dir.join(&b.rel).display(), b.functions);
    }
    if let Some(at) = &scan.python_import {
        println!(
            "Note     : the program uses `import[py]` ({}:{}); Python and its modules are not copied into the folder",
            at.file, at.line
        );
    }
    println!("Entry    : {}", modules_dir.join(&entry_rel).display());
    Ok(())
}

/// 入口のファイルを読む。`.arc` は埋め込みのソースを取り出す。
fn read_entry(entry: &Path) -> Result<ScannedModule, String> {
    let read = |e: std::io::Error| format!("Error reading {}: {e}", entry.display());
    let source = if entry.extension().is_some_and(|e| e == "arc") {
        crate::arc_format::read(entry).map_err(read)?.source
    } else {
        std::fs::read_to_string(entry).map_err(read)?
    };
    let filename = entry.with_extension("ar").to_string_lossy().into_owned();
    Ok(ScannedModule { path: module_path::absolute(entry), source, filename })
}

/// 全モジュールと名前空間のディレクトリの、共通の祖先のディレクトリ。
fn common_dir(modules: &[ScannedModule], namespace_dirs: &[PathBuf]) -> Result<PathBuf, String> {
    let parent = |m: &ScannedModule| m.path.parent().unwrap_or(Path::new("")).to_path_buf();
    let mut common: Vec<Component> = Vec::new();
    let dirs: Vec<PathBuf> = modules.iter().map(parent).chain(namespace_dirs.iter().cloned()).collect();
    for (i, d) in dirs.iter().enumerate() {
        if i == 0 {
            common = d.components().collect();
            continue;
        }
        let n = common.iter().zip(d.components()).take_while(|(a, b)| **a == *b).count();
        common.truncate(n);
        if common.is_empty() {
            return Err(format!(
                "Error: the entry and the module '{}' are on different drives; a standalone program needs them on the same drive",
                d.display()
            ));
        }
    }
    Ok(common.iter().collect())
}

/// `modules/` の下での置き場所（拡張子は `.arc`）。
fn output_path(path: &Path, base: &Path) -> PathBuf {
    path.strip_prefix(base).expect("the base is an ancestor of every module").with_extension("arc")
}

/// 置き場所ごとに 1 つにする。同じモジュールを `.ar` と `.arc` の両方で読むプログラムで、中身が違えば（`.arc` が古い）エラー。
fn distinct_modules(modules: Vec<ScannedModule>, base: &Path) -> Result<Vec<(PathBuf, ScannedModule)>, String> {
    let mut out: Vec<(PathBuf, ScannedModule)> = Vec::new();
    for m in modules {
        let rel = output_path(&m.path, base);
        match out.iter().find(|(r, _)| *r == rel) {
            None => out.push((rel, m)),
            Some((_, first)) if first.source.replace("\r\n", "\n") == m.source.replace("\r\n", "\n") => {}
            Some((_, first)) => {
                return Err(format!(
                    "Error: the program reads both '{}' and '{}', and their sources differ; recompile the .arc",
                    first.path.display(),
                    m.path.display()
                ))
            }
        }
    }
    Ok(out)
}

/// 1 つずつコンパイルする（スレッドで並列）。失敗したモジュールのエラーは全部並べる。
fn compile_all(jobs: &[(PathBuf, ScannedModule)], root_dir: &Path) -> Result<Vec<Built>, String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(jobs.len());
    let worker = || {
        let mut done = Vec::new();
        while let Some((rel, m)) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
            done.push((rel.clone(), compile_one(m, root_dir)));
        }
        done
    };
    let mut done = std::thread::scope(|s| {
        let threads: Vec<_> = (0..workers)
            .map(|_| {
                std::thread::Builder::new()
                    .stack_size(crate::INTERP_STACK_SIZE)
                    .spawn_scoped(s, worker)
                    .map_err(|e| format!("Error: cannot start a compiler thread: {e}"))
            })
            .collect::<Result<_, String>>()?;
        let mut all = Vec::new();
        for t in threads {
            all.extend(t.join().map_err(|_| "Error: a compiler thread panicked".to_string())?);
        }
        Ok::<_, String>(all)
    })?;
    done.sort_by(|a, b| a.0.cmp(&b.0));
    let mut built = Vec::new();
    let mut errors = Vec::new();
    for (rel, r) in done {
        match r {
            Ok((bytes, functions)) => built.push(Built { rel, bytes, functions }),
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() {
        Ok(built)
    } else {
        Err(errors.join("\n"))
    }
}

fn compile_one(m: &ScannedModule, root_dir: &Path) -> Result<(Vec<u8>, usize), String> {
    let file = Path::new(&m.filename);
    let dir = file.parent().map(Path::to_path_buf);
    let (stmts, annotations) = analyze(&m.source, &m.filename, dir, Some(root_dir), None)?;
    partial_compiler::compile_to_bytes(&m.source, &stmts, file, &annotations)
        .map_err(|e| format!("Error: cannot compile '{}': {e}", m.filename))
}

/// `dir` に全部のモジュール・空の名前空間パッケージのディレクトリ・入口の記録を書く。
fn write_modules(
    dir: &Path,
    built: &[Built],
    namespace_dirs: &[PathBuf],
    base: &Path,
    entry_rel: &Path,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for d in namespace_dirs {
        std::fs::create_dir_all(dir.join(d.strip_prefix(base).expect("the base is an ancestor of every directory")))?;
    }
    for b in built {
        let path = dir.join(&b.rel);
        std::fs::create_dir_all(path.parent().expect("a module is inside the folder"))?;
        std::fs::write(&path, &b.bytes)?;
    }
    let entry: Vec<_> = entry_rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let manifest = serde_json::json!({ "format": MANIFEST_FORMAT, "entry": entry.join("/") });
    std::fs::write(dir.join(MANIFEST), format!("{manifest}\n"))
}

/// `arc` が `--standalone` で作ったフォルダの入口か: 祖先のディレクトリのうちいちばん近い `standalone.json` が、`arc` を入口に書いているか。
/// 入口なら、単独で動くプログラムとして走らせる（`.arc` の DLL を開けなければ VM へ回らずエラー・full_compile_plan.md 2-4）。
///
/// 読めない・形の違う `standalone.json` はエラー（入口かどうかを黙って決めない）。
pub fn is_build_entry(arc: &Path) -> Result<bool, String> {
    let Ok(arc) = std::fs::canonicalize(arc) else { return Ok(false) };
    let Some(dir) = arc.ancestors().skip(1).find(|d| d.join(MANIFEST).is_file()) else { return Ok(false) };
    let manifest = dir.join(MANIFEST);
    let broken = |why: String| format!("Error: cannot read '{}': {why}", manifest.display());
    let text = std::fs::read_to_string(&manifest).map_err(|e| broken(e.to_string()))?;
    let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| broken(e.to_string()))?;
    if json.get("format").and_then(serde_json::Value::as_u64) != Some(u64::from(MANIFEST_FORMAT)) {
        return Err(broken(format!("expected \"format\": {MANIFEST_FORMAT}")));
    }
    let entry = json.get("entry").and_then(serde_json::Value::as_str).ok_or_else(|| broken("no \"entry\"".to_string()))?;
    // 入口に書いたファイルが無ければ、`arc` はそのフォルダの入口ではない
    Ok(std::fs::canonicalize(dir.join(entry)).is_ok_and(|e| e == arc))
}

#[cfg(test)]
mod tests;
