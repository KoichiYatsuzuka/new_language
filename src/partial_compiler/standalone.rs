// partial_compiler/standalone.rs — `arrow --standalone <入口> -o <フォルダ>`: 入口から届く全モジュールをコンパイルして 1 つのフォルダに出す
// （full_compile_plan.md 2-3）。
//
// 出すもの:
//
// ```text
// <フォルダ>/run.exe                      起動用 exe（`arrow.exe` の隣の `arrow_launcher.exe` を入口の名前で写す・3-4）
// <フォルダ>/arrow_runtime.dll            付属 DLL（`arrow.exe` の隣のもの。VM は無い・3-3 / 6-5）
// <フォルダ>/modules/standalone.json      {"entry": "app/run.arc", "format": 3, "runtime": "<付属 DLL の版>"}
// <フォルダ>/modules/program.image        構文解析・展開・型検査を済ませたプログラム（6-2・`crate::program_image`）
// <フォルダ>/modules/app/run.arc          入口
// <フォルダ>/modules/lib/util.arc         import したモジュール
// <フォルダ>/modules/app/helper.py        プログラムの Python のモジュール（3-5。Python の標準ライブラリと site-packages は写さない）
// <フォルダ>/modules/app/ar_config.json   写した Python のモジュールを `python.search_paths` から見つけたときだけ（その探索先だけを書く）
// ```
//
// `modules/` の下は、元のファイルの位置関係（全モジュールの共通の祖先のディレクトリから）をそのまま写す。import は入口・書いたファイルの
// ディレクトリから探すので（`crate::module_path`）、同じ規則のまま同じモジュールに届き、モジュールの名前（`__parent__.lib.util`）も
// 変わらない。
//
// `arrow --standalone-exe <入口> -o <フォルダ>`（`build_exe`）は、`<フォルダ>/<入口の名前>.exe` 1 つにする: 全モジュールの機械語を、実行時の
// 静的ライブラリ（`arrow_standalone_rt.lib`・VM は無い）と直接リンクし（6-7・`linker`・`crate::linked`）、`.arc` のほかの `modules/` の中身を
// exe の後ろに付ける（`crate::bundle`）。exe は後ろの束を自分のフォルダの `modules` に置いたものとして読む。
// `arrow --bundle <フォルダ> -o <exe>`（4-1・`bundle_folder`）は、上のフォルダの `modules/` を `.arc` ごと、出来合いの exe
// （`arrow_standalone.exe`）の後ろに付ける。
//
// 流れ: 入口を読んで静的に検査しながら、読んだモジュールを記録する（`parser::imports::StandaloneScan`・外部言語の import はここでエラー）
// → Python のモジュールが import するものをたどる（`python_part`）→ 1 つずつコンパイルする（スレッドで並列・`compile_program`）→
// （exe なら 1 度だけリンクする）→ 全部できてから書く。1 つでも失敗したら何も書かない。
//
// ⚠ `--compile` と違い、モジュールは入口から import したときと同じ起点で読む（ドット無しの import は入口のディレクトリから）。

use crate::ast::Stmt;
use crate::build_target::Target;
use crate::lexer::Lexer;
use crate::parser::imports::{ScannedModule, StandaloneScan};
use crate::parser::Parser;
use crate::meta_expand::shared_instances::{self, SharedInstances};
use crate::type_check::{AstAnnotations, StaticTypeError, StaticTypeWarning, TypeChecker};
use super::linker;
use crate::{interpreter, meta_expand, module_path, partial_compiler};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;

/// 出力のフォルダの中の、モジュールを置くディレクトリと、その中の入口の記録。
pub const MODULES_DIR: &str = "modules";
pub const MANIFEST: &str = "standalone.json";
/// 起動時に読む写し（構文解析・展開・型検査を済ませたプログラム・`crate::program_image`・6-2）。`modules/` の直下に置く。
/// ⚠ モジュールの `.arc` とも、写した Python のファイルとも、拡張子が違うのでぶつからない。
pub const IMAGE: &str = "program.image";
/// `standalone.json` の形の版。2: 付属 DLL の版 `runtime` を足した（3-4・起動用 exe が照らす。`crates/arrow-launcher` も同じ値）。
/// 3: 写し（[`IMAGE`]）を置いた（6-2）。
const MANIFEST_FORMAT: u32 = 3;

/// 出力のフォルダに写す起動用 exe と付属 DLL（full_compile_plan.md 3-4）。
#[derive(Clone)]
pub struct RuntimeFiles {
    pub launcher: PathBuf,
    pub dll: PathBuf,
}

/// 付属 DLL の名前（ファイル名は `Target::lib_file`: `arrow_runtime.dll`）。起動用 exe が自分のフォルダで探す。
const RUNTIME_DLL: &str = "arrow_runtime";

impl RuntimeFiles {
    /// この `arrow.exe` の隣にある起動用 exe と付属 DLL。無い・付属 DLL がこの `arrow.exe` と別のソースから作ったもの（版が違う）ならエラー。
    /// ⚠ 開発中も配布の形も、3 つは同じフォルダに置く（`target/release`・`release.ps1` の配布先）。
    pub fn beside_this_exe() -> Result<Self, String> {
        let exe = std::env::current_exe().map_err(|e| format!("Error: cannot find arrow's own file: {e}"))?;
        let dir = exe.parent().unwrap_or(Path::new(""));
        let files = RuntimeFiles {
            launcher: dir.join(Target::HOST.exe_file("arrow_launcher")),
            dll: dir.join(Target::HOST.lib_file(RUNTIME_DLL)),
        };
        const HOW: &str = "build them with `cargo build --release -p arrow-runtime -p arrow-launcher`";
        for f in [&files.launcher, &files.dll] {
            if !f.is_file() {
                return Err(format!("Error: '{}' is not next to arrow; {HOW}", f.display()));
            }
        }
        let have = dll_version(&files.dll)?;
        let want = crate::runtime_version().to_string_lossy();
        if have != want {
            return Err(format!(
                "Error: '{}' is version '{have}', but this arrow is '{want}' (they were built from different sources or settings); {HOW}",
                files.dll.display()
            ));
        }
        Ok(files)
    }
}

/// 付属 DLL の `arrow_runtime_version`。
/// ⚠ 読んだ DLL は手放さない（Rust の DLL を手放すと、DLL の中の後始末が走る時期を決められない。`--standalone` の 1 回だけ）。
#[cfg(feature = "native")]
fn dll_version(dll: &Path) -> Result<String, String> {
    type Version = unsafe extern "C" fn() -> *const std::ffi::c_char;
    let lib = unsafe { libloading::Library::new(dll) }.map_err(|e| format!("Error: cannot load '{}': {e}", dll.display()))?;
    let f = unsafe { lib.get::<Version>(b"arrow_runtime_version\0") }
        .map_err(|e| format!("Error: '{}' is not arrow's auxiliary DLL: {e}", dll.display()))?;
    let v = unsafe { std::ffi::CStr::from_ptr(f()) }.to_string_lossy().into_owned();
    std::mem::forget(lib);
    Ok(v)
}

#[cfg(not(feature = "native"))]
fn dll_version(dll: &Path) -> Result<String, String> {
    Err(format!("Error: this arrow cannot load DLLs (no feature `native`), so it cannot check '{}'", dll.display()))
}

/// ソースを構文解析・展開・静的に検査して、コンパイルに渡す形にする（`--compile` と `--standalone` が使う）。
///
/// - `root_dir`: 入口のディレクトリ（`None` ならこのファイル自身が入口）
/// - `scan`: 読んだモジュールの記録先
///
/// エラーは表示する文字列（静的なエラーは 1 行に 1 つ）。
///
/// 3 つめは、書いたとおりの文。依存型の構文は型検査の入口で消えるが、`.ars` には書いたとおりに載せるので、依存型を書いたプログラムでは
/// 消す前の写しを返す（書いていなければ `None`: 検査した後の文と同じ）。
pub fn analyze(
    source: &str,
    filename: &str,
    source_dir: Option<PathBuf>,
    root_dir: Option<&Path>,
    scan: Option<&Rc<RefCell<StandaloneScan>>>,
) -> Result<(Vec<Stmt>, AstAnnotations, Option<Vec<Stmt>>), String> {
    let (mut stmts, ..) = parse_and_expand(source, filename, source_dir, scan, |p| {
        if let Some(root) = root_dir {
            p.set_root_dir(root.to_path_buf());
        }
        p.reading_package_init(Path::new(filename));
        Ok(())
    })?;
    let written = (crate::dep_syntax::seen() || stmts.iter().any(crate::nested_templates::any_in)).then(|| stmts.clone());
    let (annotations, _) = check(&mut stmts)?;
    Ok((stmts, annotations, written))
}

/// [`parse_and_expand`] の答え: 展開した文・式の番号のカウンタ・展開で消えたメタ関数（名前 → コードを置くものか）。
type Expanded = (Vec<Stmt>, Rc<Cell<u32>>, HashMap<String, bool>);

/// [`analyze`] の構文解析と展開。`prepare` は、読み始める前のパーサに import の探索の条件を付ける。
fn parse_and_expand(
    source: &str,
    filename: &str,
    source_dir: Option<PathBuf>,
    scan: Option<&Rc<RefCell<StandaloneScan>>>,
    prepare: impl FnOnce(&mut Parser) -> Result<(), String>,
) -> Result<Expanded, String> {
    let mut parser = Parser::new(Lexer::new(source, filename).tokenize(), source_dir);
    parser.standalone = scan.cloned();
    prepare(&mut parser).map_err(|e| format!("ParseError: {e}"))?;
    let stmts = parser.parse_program().map_err(|e| format!("ParseError: {e}{}", parser.error_location(&e)))?;
    // ⚠ 置いたコードも**同じカウンタ**から採番する（設計書 §0.3 / タスク 2-1）。
    let (node_counter, known_traits) = (parser.node_counter(), parser.known_traits());

    // メタ関数の展開（タスク 2-2）。
    // ⚠⚠ **通常実行と同じ場所に入れること。** 片方だけ直すと「実行では展開されるが
    //    コンパイルでは展開されない」という最悪の食い違いになる（設計書 2-2）。
    let (stmts, metafns) = meta_expand::expand_program_with_metafns(stmts, Rc::clone(&node_counter), known_traits)?;
    Ok((stmts, node_counter, metafns))
}

/// [`analyze`] の静的な検査。戻り値は式ごとの型と、警告。
fn check(stmts: &mut Vec<Stmt>) -> Result<(AstAnnotations, Vec<StaticTypeWarning>), String> {
    // 型検査と同時に AST 型解決層の注釈を生成する（#16 段階(c)）。
    // ネイティブ codegen はこの注釈を消費して自前の型再導出を置き換える。
    // node-id はこのモジュールのパーサが採番したもので、codegen が扱うのも同じ
    // トップレベル定義のみ（import 済みモジュールの body は `Stmt::Import` に入れ子で
    // 型検査も codegen も踏み込まない）＝ node-id 空間が一致する。
    // ⚠ 配線は 1 箇所（#88）。⚠ Phase R / R1 の解決は**コンパイル経路でも**要る（#11 R2-a）
    // — 通していなかった頃はネイティブ codegen だけが「名前で自前解決した AST」を見ていた。
    // ⚠ この入口は `Interpreter` を持たない（注釈は codegen が直接消費する）。
    let (type_errors, warnings, annotations) = interpreter::resolver::resolve_and_annotate(stmts);
    no_errors(&type_errors)?;
    Ok((annotations, warnings))
}

fn no_errors(errors: &[StaticTypeError]) -> Result<(), String> {
    if errors.is_empty() {
        return Ok(());
    }
    Err(errors.iter().map(|e| e.to_string()).collect::<Vec<_>>().join("\n"))
}

/// モジュールの機械語に足す、プログラムのほかのモジュールが使う具体化（`m.Box[int]`・`meta_expand::shared_instances`・full_compile_plan.md 6-1）。
#[derive(Clone)]
struct UsedInstances {
    shared: SharedInstances,
    /// ほかのモジュールの型を型引数に持つ具体化があるとき、その型を読ませる `import` 文（検査だけが読む）
    users: Option<Stmt>,
}

/// 展開した入口 `entry` の全部の `import` 文から、モジュールの名前ごとの具体化を集める（`import` 文の本体はそろえる）。
fn used_instances(entry: &mut [Stmt]) -> HashMap<String, UsedInstances> {
    let shared = shared_instances::share_instances(entry);
    let with_users = |(module, shared): (String, SharedInstances)| {
        // モジュールから見えない型は、宣言したモジュールの名前から書いてある（`Box[__mod__.__main__.Dog]`・`meta_expand/type_names.rs`）
        let absolute = |n: &str| n.contains(module_path::ABSOLUTE_PREFIX);
        let methods = || shared.methods.iter().flat_map(|(_, ms)| ms).flat_map(crate::template_subst::annotations_of);
        let foreign = shared.decls.iter().filter_map(shared_instances::instance_name).any(absolute) || methods().any(|a| absolute(&a));
        let users = foreign.then(|| types_of_program(entry));
        (module, UsedInstances { shared, users })
    };
    shared.into_iter().map(with_users).collect()
}

/// `instances` から、検査で消えたテンプレートのメソッドの具体化を除く（走らせる本体と同じ並びにする）。
fn keep_used_methods(checked: &[Stmt], instances: &mut HashMap<String, UsedInstances>) {
    for (_, module, body) in checked.iter().filter_map(crate::template_imports::arrow_import) {
        if let Some(used) = instances.get_mut(&module.join(".")) {
            used.shared.keep_methods_in(body);
        }
        keep_used_methods(body, instances);
    }
}

/// 入口 `entry` をモジュール `__main__` として読み込む `import` 文（名前は束縛しない）。本体は、型の宣言と import だけ: 入口の型は
/// `__main__.Dog`、入口から届くモジュールの型は `m.Cow` で引ける。
fn types_of_program(entry: &[Stmt]) -> Stmt {
    let is_type = |s: &&Stmt| {
        matches!(
            s,
            Stmt::Import { .. }
                | Stmt::FromImport { .. }
                | Stmt::ClassDef { .. }
                | Stmt::TraitDef { .. }
                | Stmt::ProtocolDef { .. }
                | Stmt::EnumDef { .. }
                | Stmt::NewTypeDef { .. }
                | Stmt::TagDef { .. }
        )
    };
    Stmt::Import {
        lang: "ar-auto".to_string(),
        module: vec!["__main__".to_string()],
        alias: None,
        body: entry.iter().filter(is_type).cloned().collect(),
        source_module: None,
        bind: None,
        origin: Default::default(),
    }
}

/// 作るプログラムの形。
#[derive(Clone, Copy, PartialEq, Eq)]
enum Form {
    /// モジュールごとの `.arc`（[`build`]）
    Folder,
    /// 機械語をリンクした 1 つの exe（[`build_exe`]・6-7）
    Linked,
}

/// コンパイルするモジュール 1 つ。
struct Job {
    /// `.arc` の、`modules/` からの相対のパス
    rel: PathBuf,
    /// 公開の記号の頭にする名前（[`module_label`]。`.arc` の見出しにも書く）
    label: String,
    module: ScannedModule,
}

/// コンパイルしたモジュール 1 つ。
struct Built {
    /// [`Job::rel`]
    rel: PathBuf,
    code: Code,
    /// コンパイルした関数の数
    functions: usize,
}

enum Code {
    /// `.arc` の中身（[`Form::Folder`]）
    Arc(Vec<u8>),
    /// リンクするオブジェクト（[`Form::Linked`]。文の無いモジュールは `None`）
    Object(Option<partial_compiler::ModuleObject>),
}

/// コンパイルしたプログラム（[`build`] はフォルダに書き、[`build_exe`] は 1 つの exe にする）。
struct Program {
    built: Vec<Built>,
    /// 起動時に読む写し（[`IMAGE`]）
    image: Vec<u8>,
    /// 写すファイル（Python のファイルと設定・3-5）。`modules/` からの相対
    copies_in: Vec<(PathBuf, Vec<u8>)>,
    /// `__init__` の無い空のパッケージのディレクトリ（`modules/` からの相対。ファイルが無いので別に作る）
    namespace_dirs: Vec<PathBuf>,
    /// 入口の `.arc`（`modules/` からの相対）
    entry_rel: PathBuf,
    /// 最初の `import[py]` の位置
    python_import: Option<crate::token::Span>,
}

/// 入口 `entry`（`.ar` か `.arc`）を検査しながら届くモジュールを記録し、全部を `target` 向けの `form` の形にコンパイルする（何も書かない）。
fn compile_program(entry: &Path, form: Form, target: Target) -> Result<Program, String> {
    crate::cpp_header::build_for(target.os);
    // 静的なエラーは import 先の分も入口の検査で出る
    let entry_module = read_entry(entry)?;
    let root_dir = entry.parent().unwrap_or(Path::new("")).to_path_buf();
    let scan = Rc::new(RefCell::new(StandaloneScan::default()));
    let (mut stmts, _, metafns) =
        parse_and_expand(&entry_module.source, &entry_module.filename, Some(root_dir.clone()), Some(&scan), |_| Ok(()))?;
    let mut instances = used_instances(&mut stmts);
    let (annotations, warnings) = check(&mut stmts)?;
    keep_used_methods(&stmts, &mut instances);
    let scan = scan.take();

    let entry_abs = entry_module.path.clone();
    let mut modules = vec![entry_module];
    modules.extend(scan.modules);
    let python = python_part(&scan.python_files, &root_dir)?;
    let mut dirs = scan.namespace_dirs.clone();
    dirs.extend(python.files.iter().map(|f| f.parent().unwrap_or(Path::new("")).to_path_buf()));
    dirs.extend(python.config.iter().map(|(dir, _)| dir.clone()));
    let base = common_dir(&modules, &dirs)?;
    let labels = module_labels(&modules, &base, form);
    let image = program_image(stmts, annotations, metafns, &warnings, &modules, &labels, &base, form, target)?;
    let jobs = distinct_modules(modules, labels, &base)?;
    let built = compile_all(&jobs, &instances, &root_dir, form, target)?;
    let mut copies_in = Vec::new();
    for f in &python.files {
        let bytes = std::fs::read(f).map_err(|e| format!("Error reading {}: {e}", f.display()))?;
        copies_in.push((rel_under(f, &base), bytes));
    }
    if let Some((dir, text)) = &python.config {
        copies_in.push((rel_under(dir, &base).join(CONFIG_FILE), text.clone().into_bytes()));
    }
    let namespace_dirs = scan.namespace_dirs.iter().map(|d| rel_under(d, &base)).collect();
    Ok(Program { built, copies_in, image, namespace_dirs, entry_rel: output_path(&entry_abs, &base), python_import: scan.python_import })
}

/// モジュールの名前: `modules/` からの相対のパス `rel` の拡張子を除き、`.` でつないだもの。例: `lib/util.arc` → `lib.util`
pub fn module_label(rel: &Path) -> String {
    let parts: Vec<_> = rel.with_extension("").components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    parts.join(".")
}

/// 読んだモジュール `modules`（先頭が入口）ごとの、公開の記号の頭にする名前。
///
/// `.arc` にするなら、ファイルの名前（[`module_label`]）。リンクするなら、記号に書くと同じになる 2 つ目のモジュールから `:2` を付けて、別の
/// 記号にする（`a b.ar` と `a/20b.ar`）: exe の中では、中の大域（型記述子・定数の表）はモジュールごとに 1 組。`:` はファイルの名前に使えない。
/// `import m` と `import[ar] m` は同じモジュールなので同じ名前（[`module_path::module_lang`]）。
fn module_labels(modules: &[ScannedModule], base: &Path, form: Form) -> Vec<String> {
    let mut used = HashSet::new();
    let mut named: HashMap<(PathBuf, &str), String> = HashMap::new();
    let label = |m| {
        let ScannedModule { path, name, .. }: &ScannedModule = m;
        let place = output_path(path, base);
        let first = module_label(&place);
        if form == Form::Folder {
            return first;
        }
        if let Some(l) = named.get(&(place.clone(), name.as_str())) {
            return l.clone();
        }
        // 記号に書く形で比べる（書けない文字は置き換わる）
        let head = |l: &String| partial_compiler::llvm_codegen::public_names::symbol_head(l);
        let copies = (2..).map(|n| format!("{first}:{n}"));
        let label = std::iter::once(first.clone()).chain(copies).find(|l| used.insert(head(l))).expect("some number is free");
        named.insert((place, name.as_str()), label.clone());
        label
    };
    modules.iter().map(label).collect()
}

/// 起動時に読む写し（`crate::program_image`・6-2）。検査を済ませた入口の文 `stmts` と、読んだモジュール `modules`（先頭が入口・`labels` は
/// その名前）から作る。
#[cfg(feature = "native")]
#[allow(clippy::too_many_arguments)]
fn program_image(
    stmts: Vec<Stmt>,
    annotations: AstAnnotations,
    metafns: HashMap<String, bool>,
    warnings: &[StaticTypeWarning],
    modules: &[ScannedModule],
    labels: &[String],
    base: &Path,
    form: Form,
    target: Target,
) -> Result<Vec<u8>, String> {
    use crate::image_codec::WritePaths;
    use crate::program_image::{write, CodePlace, ModuleCode, Prepared};
    let entry_dir = modules[0].path.parent().unwrap_or(Path::new("")).to_path_buf();
    // 付属 DLL が `.arc` を読むときに付けていた名前（`load_entry` / `ar_modules` の `shown_root`）と同じ
    let shown = |m: &ScannedModule| target.path_text(&module_path::relative_to(&m.path, &entry_dir).with_extension("ar"));
    let paths = WritePaths { files: modules.iter().map(|m| (m.filename.clone(), shown(m))).collect(), entry_dir: entry_dir.clone(), target };
    let warnings = warnings
        .iter()
        .map(|w| {
            let mut w = w.clone();
            if let Some(span) = &mut w.span {
                span.file = paths.shown(&span.file).into();
            }
            w.to_string()
        })
        .collect();
    let code = |(m, label): (&ScannedModule, &String)| {
        let arc = || output_path(&m.path, base).components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>();
        let code = match form {
            Form::Folder => CodePlace::Arc(arc().join("/")),
            Form::Linked => CodePlace::Linked(label.clone()),
        };
        ModuleCode { lang: m.lang.to_string(), name: m.name.clone(), code, file: shown(m) }
    };
    let readonly = crate::readonly_fns::analyze(&stmts);
    let imported = modules.iter().zip(labels).skip(1).map(code).collect();
    write(Prepared { stmts, annotations, readonly, metafns, warnings }, imported, paths)
}

#[cfg(not(feature = "native"))]
#[allow(clippy::too_many_arguments)]
fn program_image(
    _: Vec<Stmt>,
    _: AstAnnotations,
    _: HashMap<String, bool>,
    _: &[StaticTypeWarning],
    _: &[ScannedModule],
    _: &[String],
    _: &Path,
    _: Form,
    _: Target,
) -> Result<Vec<u8>, String> {
    Err("Error: this arrow cannot build standalone programs (no feature `native`)".to_string())
}

/// 何を作ったかを表示する。`shown` は `modules/` からの相対のパスを表示する形、`where_` は Python の注意の「どこに写さないか」。
fn report(program: &Program, shown: impl Fn(&Path) -> String, where_: &str) {
    for b in &program.built {
        println!("Compiled : {} ({} function(s))", shown(&b.rel), b.functions);
    }
    for (rel, _) in &program.copies_in {
        println!("Copied   : {}", shown(rel));
    }
    if let Some(at) = &program.python_import {
        let ver = crate::import_fs::python_version().map_or(String::new(), |v| format!(" {v}"));
        println!(
            "Note     : the program uses `import[py]` ({}:{}); it needs Python{ver} where it runs \
             (Python's own modules and site-packages are not copied into {where_})",
            at.file, at.line
        );
    }
    println!("Entry    : {}", shown(&program.entry_rel));
}

/// 入口 `entry`（`.ar` か `.arc`）から届く全モジュールをコンパイルして、`out/modules/` に置く。`runtime` があれば、起動用 exe を
/// `out/<入口の名前>.exe`、付属 DLL を `out/` に写す（`None` はモジュールだけ・単体テスト）。機械語も写すものも `target` 向け。
pub fn build(entry: &Path, out: &Path, runtime: Option<&RuntimeFiles>, target: Target) -> Result<(), String> {
    let modules_dir = out.join(MODULES_DIR);
    let ours = modules_dir.join(MANIFEST).is_file();
    if modules_dir.exists() && !ours {
        return Err(format!(
            "Error: '{}' already exists and was not made by `--standalone`; choose another output folder",
            modules_dir.display()
        ));
    }
    let stem = entry.file_stem().ok_or_else(|| format!("Error: '{}' has no file name", entry.display()))?;
    let copies: Vec<(&Path, PathBuf)> = match runtime {
        Some(r) => vec![
            (r.launcher.as_path(), out.join(target.exe_file(&stem.to_string_lossy()))),
            (r.dll.as_path(), out.join(target.lib_file(RUNTIME_DLL))),
        ],
        None => Vec::new(),
    };
    // Windows 以外の exe には拡張子が無いので、`modules.ar` のプログラムは `modules/` と同じ名前になる
    if copies.iter().any(|(_, to)| *to == modules_dir) {
        return Err(format!(
            "Error: a program named '{MODULES_DIR}' cannot be placed next to the folder '{MODULES_DIR}/' that holds its modules; \
             rename '{}' or use `--standalone-exe`",
            entry.display()
        ));
    }
    // ⚠ `--standalone` が作っていないフォルダのファイルは上書きしない（`modules` と同じ）
    if let Some((_, to)) = copies.iter().find(|(_, to)| !ours && to.exists()) {
        return Err(format!(
            "Error: '{}' already exists and was not made by `--standalone`; choose another output folder",
            to.display()
        ));
    }

    let program = compile_program(entry, Form::Folder, target)?;

    // 書くのは全部できてから。隣に作ってから名前を変える（途中で失敗しても、前に作ったものは残る）
    let existed = out.exists();
    let tmp = out.join(format!(".{MODULES_DIR}_{}.tmp", std::process::id()));
    write_modules(&tmp, &program)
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
    // 起動用 exe と付属 DLL。隣に写してから名前を変える（前に作ったものを置き換える。走っている exe は置き換えられずエラー）
    for (from, to) in &copies {
        let tmp = to.with_extension(format!("{}.tmp", std::process::id()));
        std::fs::copy(from, &tmp).and_then(|_| std::fs::rename(&tmp, to)).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("Error: cannot write '{}': {e}", to.display())
        })?;
    }

    report(&program, |rel| modules_dir.join(rel).display().to_string(), "the folder");
    if let Some((_, exe)) = copies.first() {
        println!("Program  : {}", exe.display());
    }
    Ok(())
}

/// 入口のファイルを読む。`.arc` は埋め込みのソースを取り出す。
fn read_entry(entry: &Path) -> Result<ScannedModule, String> {
    let read = |e: std::io::Error| format!("Error reading {}: {e}", entry.display());
    let source = if entry.extension().is_some_and(|e| e == "arc") {
        crate::arc_format::read(entry).and_then(|arc| crate::arc_format::need_source(arc.source)).map_err(read)?
    } else {
        std::fs::read_to_string(entry).map_err(read)?
    };
    let filename = entry.with_extension("ar").to_string_lossy().into_owned();
    Ok(ScannedModule { path: module_path::absolute(entry), source, filename, name: String::new(), lang: "" })
}

/// 写した Python のファイルのための設定ファイル（`python.search_paths` だけを書く）。
const CONFIG_FILE: &str = "ar_config.json";

/// プログラムの Python の部分（full_compile_plan.md 3-5・D-5）。
struct PythonPart {
    /// 写す Python のファイル（絶対パス・並べてある）
    files: Vec<PathBuf>,
    /// 写したファイルを `python.search_paths` から見つけたときの設定: 元の設定ファイルのディレクトリと、写した探索先だけを書いた中身
    config: Option<(PathBuf, String)>,
}

/// プログラムの Python のモジュールが import するモジュールを、CPython の `ast` でたどる。引数は `{"path": [探索先], "modules": [名前]}`
/// の JSON、出力は見つけたファイル（1 行に 1 つ）。
/// - 拾う import は `ast.walk` の全部（関数の中・`try` の中も。CPython の `modulefinder` と同じ範囲）。相対の import も解く。
/// - 探索先はプログラムのディレクトリだけ。標準ライブラリと site-packages のモジュールは見つからずに飛ばす（写さない）。
/// - `a.b.c` を見つけたら、親のパッケージの `__init__.py` もたどる（CPython は先に実行する）。`__init__` の無いディレクトリは
///   名前空間のパッケージ（ファイルは無い）。
/// - 構文の誤りは落とす（ビルドのエラーにする。走らせても import で落ちる）。
/// ⚠ `modulefinder` を使わないのは、名前空間のパッケージ（`gate/ffi/test_modules`）で落ちるため（3.12 の `_find_module`）。
const PY_IMPORT_CLOSURE: &str = include_str!("standalone/py_import_closure.py");

/// プログラムの Python のファイルを集める: パーサが型を読んだもの（`StandaloneScan::python_files`）・それらが import するもの
/// （[`PY_IMPORT_CLOSURE`]・関数の中の import も）・`.py` の隣の `.pyi`。どれも元の位置関係のまま写すので、出来たフォルダでも同じ規則で届く。
/// `python.search_paths` から見つけたものがあれば、その探索先を書いた設定ファイルを、元の設定ファイルと同じ位置に作る。
fn python_part(found: &[(PathBuf, PathBuf)], root_dir: &Path) -> Result<PythonPart, String> {
    if found.is_empty() {
        return Ok(PythonPart { files: Vec::new(), config: None });
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for (dir, file) in found {
        if !dirs.contains(dir) {
            dirs.push(dir.clone());
        }
        let mut parts: Vec<String> = file
            .strip_prefix(dir)
            .expect("a Python file is inside the directory it was found in")
            .with_extension("")
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        if parts.last().is_some_and(|p| p == "__init__") {
            parts.pop();
        }
        let name = parts.join(".");
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
    }
    let python = crate::import_fs::python_command().ok_or_else(|| {
        format!(
            "Error: cannot follow the imports of the program's Python modules: {}",
            crate::import_fs::python_not_found().unwrap_or_else(|| "Python was not found".to_string())
        )
    })?;
    let arg = serde_json::json!({ "path": dirs.iter().map(|d| d.to_string_lossy()).collect::<Vec<_>>(), "modules": names });
    let out = std::process::Command::new(python)
        .args(["-I", "-X", "utf8", "-c", PY_IMPORT_CLOSURE, &arg.to_string()])
        .output()
        .map_err(|e| format!("Error: cannot run '{}': {e}", python.to_string_lossy()))?;
    if !out.status.success() {
        return Err(format!(
            "Error: cannot follow the imports of the program's Python modules ({}):\n{}",
            names.join(", "),
            String::from_utf8_lossy(&out.stderr).trim_end()
        ));
    }
    let mut files: Vec<PathBuf> = found.iter().map(|(_, f)| f.clone()).collect();
    for line in String::from_utf8_lossy(&out.stdout).lines().map(str::trim).filter(|l| !l.is_empty()) {
        let f = module_path::absolute(Path::new(line));
        // ⚠ 探索先の外は写さない（スクリプトは探索先の中しか探さない。念のため）
        if dirs.iter().any(|d| f.starts_with(d)) {
            files.push(f);
        }
    }
    let stubs: Vec<PathBuf> = files
        .iter()
        .filter(|f| f.extension().is_some_and(|e| e == "py"))
        .map(|f| f.with_extension("pyi"))
        .filter(|f| f.is_file())
        .collect();
    files.extend(stubs);
    files.sort();
    files.dedup();

    // `python.search_paths` の探索先のうち、写したファイルがあるものを、設定ファイルのディレクトリからの相対で書く
    let mut config = None;
    if let Some((cfg_path, cfg_dir)) = crate::ar_config::find_ancestor_config(&module_path::absolute(root_dir)) {
        let cfg_dir = module_path::absolute(&cfg_dir);
        let used: Vec<String> = crate::ar_config::read_python_search_paths(&cfg_path, &cfg_dir)
            .iter()
            .map(|p| module_path::absolute(p))
            .filter(|p| dirs.contains(p))
            .map(|p| module_path::relative_to(&p, &cfg_dir).to_string_lossy().replace('\\', "/"))
            .collect();
        if !used.is_empty() {
            let text = serde_json::json!({ "python": { "search_paths": used } });
            config = Some((cfg_dir, format!("{}\n", serde_json::to_string_pretty(&text).expect("JSON of strings"))));
        }
    }
    Ok(PythonPart { files, config })
}

/// `base` の下での置き場所（拡張子は変えない）。
fn rel_under(path: &Path, base: &Path) -> PathBuf {
    path.strip_prefix(base).expect("the base is an ancestor of every file").to_path_buf()
}

/// 全モジュールと、ほかに写すもののディレクトリ（名前空間のパッケージ・Python のファイル・設定）の、共通の祖先のディレクトリ。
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

/// 置き場所と名前（[`module_labels`]）ごとに 1 つにする。同じモジュールを `.ar` と `.arc` の両方で読むプログラムで、中身が違えば（`.arc` が古い）エラー。
fn distinct_modules(modules: Vec<ScannedModule>, labels: Vec<String>, base: &Path) -> Result<Vec<Job>, String> {
    let mut out: Vec<Job> = Vec::new();
    for (module, label) in modules.into_iter().zip(labels) {
        let job = Job { rel: output_path(&module.path, base), label, module };
        match out.iter().find(|j| j.rel == job.rel && j.label == job.label) {
            None => out.push(job),
            Some(first) if first.module.source.replace("\r\n", "\n") == job.module.source.replace("\r\n", "\n") => {}
            Some(first) => {
                return Err(format!(
                    "Error: the program reads both '{}' and '{}', and their sources differ; recompile the .arc",
                    first.module.path.display(),
                    job.module.path.display()
                ))
            }
        }
    }
    Ok(out)
}

/// 1 つずつコンパイルする（スレッドで並列）。失敗したモジュールのエラーは全部並べる。
///
/// ほかのモジュールが使う具体化 `instances` を足すモジュールは、このスレッドでコンパイルする（構文木は別のスレッドへ渡せない）。
fn compile_all(
    modules: &[Job],
    instances: &HashMap<String, UsedInstances>,
    root_dir: &Path,
    form: Form,
    target: Target,
) -> Result<Vec<Built>, String> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let (here, jobs): (Vec<_>, Vec<_>) = modules.iter().partition(|j| instances.contains_key(&j.module.name));
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(jobs.len());
    let worker = || {
        crate::cpp_header::build_for(target.os);
        let mut done = Vec::new();
        while let Some(job) = jobs.get(next.fetch_add(1, Ordering::Relaxed)) {
            done.push((&job.label, compile_one(job, None, root_dir, form, target)));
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
        let mut all: Vec<_> =
            here.iter().map(|j| (&j.label, compile_one(j, instances.get(&j.module.name).cloned(), root_dir, form, target))).collect();
        for t in threads {
            all.extend(t.join().map_err(|_| "Error: a compiler thread panicked".to_string())?);
        }
        Ok::<_, String>(all)
    })?;
    done.sort_by_key(|(label, _)| *label);
    let mut built = Vec::new();
    let mut errors = Vec::new();
    for (_, r) in done {
        match r {
            Ok(b) => built.push(b),
            Err(e) => errors.push(e),
        }
    }
    if errors.is_empty() {
        Ok(built)
    } else {
        Err(errors.join("\n"))
    }
}

/// モジュールを、ほかのモジュールが使う具体化 `used` を足して、`form` の形にコンパイルする。
fn compile_one(job: &Job, used: Option<UsedInstances>, root_dir: &Path, form: Form, target: Target) -> Result<Built, String> {
    module_path::with_program_module(&job.module.name, || compile_module(job, used, root_dir, form, target))
}

fn compile_module(job: &Job, used: Option<UsedInstances>, root_dir: &Path, form: Form, target: Target) -> Result<Built, String> {
    let m = &job.module;
    let file = Path::new(&m.filename);
    let dir = file.parent().map(Path::to_path_buf);
    // メタ関数の `print` は、プログラム全体を展開したときに出した
    let (mut stmts, counter, _) = meta_expand::without_prints(|| {
        parse_and_expand(&m.source, &m.filename, dir, None, |p| p.read_as_scanned(root_dir.to_path_buf(), m))
    })?;
    let annotations = match used {
        Some(used) => check_with_instances(&mut stmts, used, &counter)?,
        None => check(&mut stmts)?.0,
    };
    let compiled = match form {
        Form::Folder => partial_compiler::compile_to_bytes(&stmts, file, &job.label, &annotations, target).map(|(arc, n)| (Code::Arc(arc), n)),
        Form::Linked => partial_compiler::compile_to_object(&stmts, file, &job.label, &annotations, target).map(|o| {
            let functions = o.as_ref().map_or(0, |o| o.functions);
            (Code::Object(o), functions)
        }),
    };
    let (code, functions) = compiled.map_err(|e| format!("Error: cannot compile '{}': {e}", m.filename))?;
    Ok(Built { rel: job.rel.clone(), code, functions })
}

/// モジュールの文 `stmts` の末尾に、ほかのモジュールが使う具体化 `used` を足して検査する。走らせるときの本体
/// （[`shared_instances::share_instances`] がそろえたもの）と同じ並びになる。
fn check_with_instances(stmts: &mut Vec<Stmt>, used: UsedInstances, counter: &Rc<Cell<u32>>) -> Result<AstAnnotations, String> {
    let UsedInstances { shared, users } = used;
    let decls = &shared.decls;
    let own: HashSet<String> = stmts.iter().filter_map(shared_instances::instance_name).map(str::to_string).collect();
    // 式の番号は入口のものなので、このモジュールの番号に振り直す
    stmts.extend(
        decls
            .iter()
            .filter(|d| shared_instances::instance_name(d).is_some_and(|n| !own.contains(n)))
            .map(|d| crate::template_subst::subst_stmt_renumbered(d, &HashMap::new(), counter)),
    );
    shared.set_methods(stmts, |m| crate::template_subst::subst_stmt_renumbered(m, &HashMap::new(), counter));
    let (errors, annotations) = TypeChecker::check_module_with_instances(stmts, users.as_ref());
    no_errors(&errors)?;
    interpreter::resolver::resolve_program(stmts);
    Ok(annotations)
}

/// `dir` に全部のモジュール・写すファイル（Python のファイルと設定・3-5）・空の名前空間パッケージのディレクトリ・入口の記録を書く。
fn write_modules(dir: &Path, program: &Program) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for d in &program.namespace_dirs {
        std::fs::create_dir_all(dir.join(d))?;
    }
    for (rel, bytes) in program_files(program) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().expect("a module is inside the folder"))?;
        std::fs::write(&path, bytes)?;
    }
    std::fs::write(dir.join(IMAGE), &program.image)?;
    std::fs::write(dir.join(MANIFEST), manifest_text(&program.entry_rel))
}

/// プログラムのファイル（`.arc` と写すファイル）の、`modules/` からの相対のパスと中身。
fn program_files(program: &Program) -> impl Iterator<Item = (&PathBuf, &Vec<u8>)> {
    let arcs = program.built.iter().filter_map(|b| match &b.code {
        Code::Arc(bytes) => Some((&b.rel, bytes)),
        // exe にリンクする
        Code::Object(_) => None,
    });
    arcs.chain(program.copies_in.iter().map(|(rel, bytes)| (rel, bytes)))
}

/// `standalone.json` の中身。入口は `/` で区切った `modules/` からの相対（機械語をリンクした exe には、その名前のファイルは無い。入口の
/// 名前と場所だけを示す）。
/// `runtime` はこの arrow の版（写す付属 DLL・リンクする静的ライブラリと同じ。`RuntimeFiles::beside_this_exe` と `linker` が照らした）。
fn manifest_text(entry_rel: &Path) -> String {
    let entry: Vec<_> = entry_rel.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    let runtime = crate::runtime_version().to_string_lossy();
    let manifest = serde_json::json!({ "format": MANIFEST_FORMAT, "entry": entry.join("/"), "runtime": runtime });
    format!("{manifest}\n")
}

/// `arc` が `--standalone` で作ったフォルダの入口か: 祖先のディレクトリのうちいちばん近い `standalone.json` が、`arc` を入口に書いているか。
/// 入口なら、単独で動くプログラムとして走らせる（`.arc` の DLL を開けなければエラー・full_compile_plan.md 2-4）。
///
/// 入口なら、その `modules/`（絶対パス）を返す。読めない・形の違う `standalone.json` はエラー（入口かどうかを黙って決めない）。
/// ⚠ ファイルは `import_fs` で読む（1 つの exe にまとめたプログラムは、`modules/` をメモリの中の表で答える・full_compile_plan.md 4-1）。
pub fn build_entry_modules(arc: &Path) -> Result<Option<PathBuf>, String> {
    use crate::import_fs;
    let abs = module_path::absolute(arc);
    let Some(arc) = import_fs::canonicalize(arc) else { return Ok(None) };
    let Some((up, dir)) = arc.ancestors().enumerate().skip(1).find(|(_, d)| import_fs::is_file(&d.join(MANIFEST))) else {
        return Ok(None);
    };
    let (entry, _runtime) = read_manifest(dir)?;
    // 入口に書いたファイルが無ければ、`arc` はそのフォルダの入口ではない
    let is_entry = import_fs::canonicalize(&entry).is_some_and(|e| e == arc);
    // `canonicalize` の形（`\\?\`）ではなく、渡されたパスの形で返す
    Ok(is_entry.then(|| abs.ancestors().nth(up).unwrap_or(dir).to_path_buf()))
}

/// `modules/standalone.json`（`modules` はそのディレクトリ）から、入口の `.arc` のパスと、`.arc` を作った arrow の版（`runtime`）を読む。
/// 読めない・形の違うものはエラー。⚠ `import_fs` で読む（[`build_entry_modules`] と同じ）。
pub fn read_manifest(modules: &Path) -> Result<(PathBuf, String), String> {
    let manifest = modules.join(MANIFEST);
    let broken = |why: String| format!("Error: cannot read '{}': {why}", manifest.display());
    let text = crate::import_fs::read_to_string(&manifest).map_err(|e| broken(e.to_string()))?;
    let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| broken(e.to_string()))?;
    if json.get("format").and_then(serde_json::Value::as_u64) != Some(u64::from(MANIFEST_FORMAT)) {
        return Err(broken(format!("expected \"format\": {MANIFEST_FORMAT}")));
    }
    let field =
        |name: &str| json.get(name).and_then(serde_json::Value::as_str).ok_or_else(|| broken(format!("no \"{name}\"")));
    // 入口は `/` で区切った `modules/` からの相対
    let entry = field("entry")?.split('/').fold(modules.to_path_buf(), |p, part| p.join(part));
    Ok((entry, field("runtime")?.to_string()))
}

/// `--bundle` が束を付ける元の exe（VM の無い出来合いの exe `arrow_standalone.exe`・`crates/arrow-standalone`・full_compile_plan.md 4-1）
/// のファイル名。
pub fn standalone_exe_name() -> String {
    Target::HOST.exe_file("arrow_standalone")
}

/// この `arrow.exe` の隣の出来合いの exe（`--bundle`。起動用 exe・付属 DLL と同じ置き場・[`RuntimeFiles::beside_this_exe`]）。無ければエラー。
pub fn standalone_exe_beside_this_exe() -> Result<PathBuf, String> {
    file_beside_this_exe(&standalone_exe_name())
}

/// この `arrow.exe` の隣の、実行時の静的ライブラリ（`--standalone-exe`・`crates/arrow-standalone`）。無ければエラー。
pub fn runtime_lib_beside_this_exe() -> Result<PathBuf, String> {
    file_beside_this_exe(&Target::HOST.static_lib_file(linker::RUNTIME_LIB))
}

fn file_beside_this_exe(name: &str) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|e| format!("Error: cannot find arrow's own file: {e}"))?;
    let file = exe.with_file_name(name);
    if file.is_file() {
        Ok(file)
    } else {
        Err(format!("Error: '{}' is not next to arrow; build it with `cargo build --release -p arrow-standalone`", file.display()))
    }
}

/// `arrow --standalone-exe <入口> -o <フォルダ>`（full_compile_plan.md 4-2・6-7）: 入口から届く全モジュールをコンパイルし、実行時の静的
/// ライブラリ `lib`（`target` 向けのもの）と直接リンクして `out/<入口の名前>.exe` に書く。機械語でないもの（写し・`standalone.json`・Python のモジュール）は exe の後ろに
/// 付ける。フォルダに置くのはこの exe 1 つだけ（目標 2）。
/// ⚠ 前に `--standalone-exe` か `--bundle` が作った exe（束の付いた exe）だけを置き換え、ほかのファイルは上書きしない。
pub fn build_exe(entry: &Path, out: &Path, lib: &Path, target: Target) -> Result<(), String> {
    let stem = entry.file_stem().ok_or_else(|| format!("Error: '{}' has no file name", entry.display()))?;
    let exe = out.join(target.exe_file(&stem.to_string_lossy()));
    if exe.exists() && !matches!(crate::bundle::read_from_file(&exe), Ok(Some(_))) {
        return Err(format!(
            "Error: '{}' already exists and was not made by `--standalone-exe`; choose another output folder",
            exe.display()
        ));
    }

    let program = compile_program(entry, Form::Linked, target)?;
    let name = |rel: &Path| -> Result<String, String> {
        let parts: Option<Vec<&str>> = rel.components().map(|c| c.as_os_str().to_str()).collect();
        parts.map(|p| p.join("/")).ok_or_else(|| format!("Error: '{}' is not a Unicode path; it cannot go into an exe", rel.display()))
    };
    let mut files = crate::bundle::Files::new();
    for (rel, data) in program_files(&program) {
        files.push((name(rel)?, data.clone()));
    }
    // 空のパッケージのディレクトリは `/` で終わる名前（`modules/` 自身は要らない）
    for d in program.namespace_dirs.iter().filter(|d| !d.as_os_str().is_empty()) {
        files.push((format!("{}/", name(d)?), Vec::new()));
    }
    files.push((IMAGE.to_string(), program.image.clone()));
    files.push((MANIFEST.to_string(), manifest_text(&program.entry_rel).into_bytes()));
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let objects = program.built.iter().filter_map(|b| match &b.code {
        Code::Object(o) => o.as_ref(),
        Code::Arc(_) => None,
    });
    let mut bytes = linker::link(&objects.collect::<Vec<_>>(), lib, target)?;
    bytes.extend(crate::bundle::pack(&files));

    // 隣に書いてから名前を変える（途中で失敗しても、前に作った exe は残る。走っている exe は置き換えられずエラー）
    let existed = out.exists();
    let tmp = exe.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::create_dir_all(out).and_then(|()| linker::write_program(&tmp, &bytes)).and_then(|()| std::fs::rename(&tmp, &exe)).map_err(
        |e| {
            // ⚠ 片付けの失敗は無視してよい（元のエラーを知らせる）
            let _ = std::fs::remove_file(&tmp);
            if !existed {
                let _ = std::fs::remove_dir(out);
            }
            format!("Error: cannot write '{}': {e}", exe.display())
        },
    )?;
    // リンクしたモジュールは exe の中のファイルではないので、ソースの名前で出す
    let shown = |rel: &Path| match rel.extension() {
        Some(e) if e == "arc" => rel.with_extension("ar").display().to_string(),
        _ => format!("{MODULES_DIR} > {}", rel.display()),
    };
    report(&program, shown, "the program");
    println!("Program  : {}", exe.display());
    Ok(())
}

/// 出来合いの exe `base` を読み、束が付いていないことと、版が `want` であることを確かめて中身を返す（`whose` は `want` の持ち主・エラーに出す）。
fn check_base(base: &Path, want: &str, whose: &str) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(base).map_err(|e| format!("Error: cannot read '{}': {e}", base.display()))?;
    if crate::bundle::find(&bytes).is_some() {
        return Err(format!("Error: '{}' already carries a program; use arrow's own '{}'", base.display(), standalone_exe_name()));
    }
    let have = exe_runtime_version(base)?;
    if have != want {
        return Err(format!(
            "Error: '{}' is version '{have}', but {whose} is '{want}' (they were built from different sources or settings); \
             build them with the same arrow",
            base.display()
        ));
    }
    Ok(bytes)
}

/// `arrow --bundle <フォルダ> -o <exe>`（full_compile_plan.md 4-1）: `--standalone` で作ったフォルダ（目標 1）の `modules/` を 1 つにまとめ、
/// 出来合いの exe `base`（`arrow_standalone.exe`）の後ろに付けて `out` に書く。できた exe は 1 つだけで動く（目標 2）: `modules/` を
/// 自分のフォルダの `modules` に置いたものとして読む（`import_fs::mount`）。
/// ⚠ `base` は `standalone.json` の `runtime` と同じ版か（`base --arrow-runtime-version` が答える）を確かめる。`folder` は変えない。
pub fn bundle_folder(folder: &Path, base: &Path, out: &Path) -> Result<(), String> {
    let modules = folder.join(MODULES_DIR);
    let (_entry, runtime) = read_manifest(&modules)?;
    let mut bytes = check_base(base, &runtime, &format!("'{}'", folder.display()))?;
    let files = crate::bundle::collect_folder(&modules).map_err(|e| format!("Error: cannot read '{}': {e}", modules.display()))?;
    bytes.extend(crate::bundle::pack(&files));
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir).map_err(|e| format!("Error: cannot create '{}': {e}", dir.display()))?;
    }
    linker::write_program(out, &bytes).map_err(|e| format!("Error: cannot write '{}': {e}", out.display()))
}

/// 出来合いの exe の版（何も付けていない exe を `--arrow-runtime-version` で走らせた出力・[`crate::run_bundled_exe`]）。
fn exe_runtime_version(exe: &Path) -> Result<String, String> {
    let out = std::process::Command::new(exe)
        .arg("--arrow-runtime-version")
        .output()
        .map_err(|e| format!("Error: cannot run '{}': {e}", exe.display()))?;
    if !out.status.success() {
        return Err(format!(
            "Error: '{}' did not tell its version: {}",
            exe.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests;
