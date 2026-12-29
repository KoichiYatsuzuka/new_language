//! Arrow の処理系の本体（lib）。`arrow.exe`（`src/main.rs`）は [`main`] を呼ぶだけの薄い入口（full_compile_plan.md 3-2）。
//!
//! パイプラインは以下の順序で処理を行う:
//!   ソースファイル → Lexer（字句解析）→ Parser（構文解析）→ TypeChecker（静的型検査）→ Interpreter（実行）
//!
//! ⚠ 公開するのは [`main`] などの `arrow.exe` の入口と、付属 DLL（`crates/arrow-runtime`・3-3）・1 つの exe（`crates/arrow-standalone`・4-1・
//!   6-7）が呼ぶ入口だけ（ほかのモジュールはクレートの中で使う）。
//!
//! 同じソースから 2 つの lib を作る（full_compile_plan.md 6-3・D-20）: `arrow`（このフォルダの `Cargo.toml`・feature `vm`）と、VM の無い
//! `arrow-core`（`crates/arrow-core`）。VM が無いとソースの関数は走らず、機械語になった関数だけが走る。
// VM の無いビルドでは、VM とコンパイラだけが呼ぶ補助の関数が余る。分けるのは入口（`vm/mod.rs` の `absent`）だけにして、余りはリンカーが捨てる
#![cfg_attr(not(feature = "vm"), allow(dead_code, unused_imports))]
#[cfg(feature = "fast_alloc")]
mod alloc;
// `ar_config.json` の読み取り（#72）。**探索方針は呼び出し側ごと**で、その地図も doc にある。
mod ar_config;
// 機械向けの診断の出力（`AR_DIAG_OUT`・gate_speed_plan.md 3-1）。
mod diag_out;
/// `arrow.exe` だけが使う入口。
#[cfg(feature = "vm")]
mod cli;
mod ast;
// 「この文はどの名前を束縛するか」の唯一の定義（#59）。resolver / exec / vm-compiler が共有する。
mod decl_names;
mod dep_syntax;
mod expr_walk;
mod stmt_walk;
// 「この式・文の直下には何がぶら下がっているか」を、書き換えられる参照で列挙する（リゾルバが使う）。
mod walk_mut;
mod nested_defs;
// 構文木を書き直すパスの共通の歩き方と、制御構文を含む既定値を関数に出すパス（full_compile_plan.md 5-6・6-4）。
mod ast_rewrite;
mod default_fns;
mod builtin_instances;
mod nested_decorators;
mod nested_templates;
mod trait_class_fns;
// 定義文が定義するときに評価する式の一覧（生成コードと実行時が共有する・full_compile_plan.md 5-3）。
mod toplevel_code;
// `import` が束縛するテンプレートの名前（パーサと単相化が使う・open_bugs.md の #81）。
mod template_imports;
// 別のモジュールの trait を継ぐクラスへ写す宣言の書き直し（open_bugs.md #38）と、trait の宣言のうちクラスの仕上げが使うもの。
mod trait_home;
mod trait_info;
// `import` した宣言のメタ情報（`reflect(p.Engine)`・metafn_env_plan.md D-14）。
mod meta_home;
mod module_names;
// テンプレートの型変数を具体型へ置き換える AST 置換（タスク 2-7）。実行時・展開時・型検査で共有する。
mod template_subst;
// 例題スイートの構文カバレッジ計測（#85）。診断専用なので tw_stats と同じ feature に閉じる。
#[cfg(feature = "tw_stats")]
mod syntax_cov;
#[cfg(test)]
mod frontend_tests;
mod interpreter;
mod meta_expand;
mod lexer;
// import の探索規則とモジュールの同一性（相対 import・2026-10-02）。パーサと実行時が共有する。
mod module_path;
// import の処理が外界（ファイル・環境変数・Python の場所）に触る唯一の窓口。拡張（wasm）では
// ホストに頼む実装に差し替える（editor_import_resolution_plan.md 2-1）。
mod import_fs;
// コンパイル済みモジュール（`.arc`）の形式の読み取り（import の処理と拡張の wasm が使う・3-2）。
mod arc_format;
#[cfg(feature = "native")]
mod image_codec;
#[cfg(feature = "native")]
mod program_image;
// 1 つの exe にまとめたプログラムのモジュールの束（full_compile_plan.md 4-1）。
mod bundle;
// 機械語を exe に直接リンクしたプログラム（full_compile_plan.md 6-7）。
mod linked;
// C/C++ のヘッダから型の情報を読む部分（`interpreter/cpp_bridge` から切り出した・2-2）。
mod cpp_header;
// Rust crate のソースから型の情報を読む部分（`partial_compiler/rs_loader` から切り出した・2-2）。
mod rs_crate;
mod parser;
#[cfg(feature = "prof")]
mod prof;
// `.arc` の DLL をファイルに書かずにメモリから読み込む（Windows・full_compile_plan.md 4-3・D-8）。
#[cfg(all(windows, feature = "native", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod mem_dll;
// 同じことを Linux / macOS で（7-4）。
#[cfg(all(feature = "native", unix))]
mod mem_so;
// `.arc` の機械語がどの OS・CPU のものか（7-4）。
mod native_target;
// 生成コードと実行時は、64 ビットのポインタとリトルエンディアンの並びを前提にする（文字列のボックス・構造体のブロック・`.arc` の形式）。
#[cfg(all(feature = "native", not(all(target_pointer_width = "64", target_endian = "little"))))]
compile_error!("arrow runs only on 64-bit little-endian CPUs (full_compile_plan.md, goal 4)");
// 機械語を作る相手の OS と CPU（8-2）。
mod build_target;
mod build_id;
mod target_parts;
mod partial_compiler;
mod py_stubs;
// 手で書いた `__init__` が写さずに受け取れる仮引数の解析（open_bugs.md の #58 / #105）。
mod init_moves;
mod self_reads;
// 「読むだけの関数」の解析（copy_alloc_speed_plan.md 4-1）。
mod readonly_fns;
#[cfg(feature = "vm")]
mod repl;
// 診断 `AR_OBJ_CENSUS=1`: オブジェクトを作った数と放した数（feature `obj_census`・object_memory_plan.md 3-8）。
mod obj_census;
// 診断 `AR_CB_COUNT=1`: コンパイル済みのコードがコールバックを呼んだ回数（object_memory_plan.md 3-15）。
mod cb_count;
// 診断 `AR_VM_RUNS=1`: VM と解析器が走った所（full_compile_plan.md 6-1）。
mod run_report;
// 走っている非同期タスクのスレッドの数（評価器と `shared_text` が読む）。
mod live_tasks;
// インタープリターを走らせるスレッドのスタックの大きさと、深くつながった値を再帰せずにたどる仕組み（評価器と main が使う）。
mod thread_stack;
// 組み込みの名前の表（パーサ・型検査・評価器が引く）。
mod builtin_names;
mod shared_text;
// 再帰が深すぎてスタックが尽きたことの表示（Rust の `main` を通らないプログラム・full_compile_plan.md 6-7 / 7-5）。
#[cfg(all(feature = "native", not(feature = "vm")))]
mod stack_overflow;
mod token;
mod type_check;
mod vm;

// exe のアロケータ（copy_alloc_speed_plan.md 5-1・D-12）。feature `fast_alloc`（既定で有効）のときだけ mimalloc にする。
// ⚠ lib に置くので、この lib をリンクした exe（`arrow.exe`・テスト）全部に効く（3-2 で main.rs から移した）。
// ⚠ 差し替わるのは **この exe が確保・解放するメモリだけ**。コンパイル済みモジュール・`import[rs]` / cpp の中継・
//   CPython はそれぞれ自分のアロケータを使う。exe が確保したものを DLL が解放する（またはその逆の）受け渡しを
//   足すときは、解放する関数を確保した側に置くこと（`import[rs]` の `Ptr` は中継の `_release_vec` が解放する）。
#[cfg(feature = "fast_alloc")]
#[global_allocator]
static GLOBAL_ALLOC: alloc::Alloc = alloc::Alloc;

use interpreter::{ExecResult, Interpreter};
use thread_stack::INTERP_STACK_SIZE;
#[cfg(feature = "vm")]
pub use cli::{build_standalone_exe, build_standalone_modules, bundle_folder, main};
#[cfg(all(feature = "native", not(feature = "vm")))]
pub use linked::{run as run_linked, LinkedSymbol};

/// 利用者の引数（`--key value`）。スクリプトの `args` の dict になり、並びはコマンドラインに書いた順（open_bugs.md #123）。
/// ⚠ `HashMap` にしないこと: 種がプロセスごとに変わり、`args` の並びが走らせるたびに変わっていた。
type CliArgs = indexmap::IndexMap<String, String>;

/// `args` の全部を利用者の引数として読む。単独で動くプログラムの引数（`arrow.exe` の入口より後と同じ規則・full_compile_plan.md 3-3）。
fn user_params(args: &[String]) -> Result<CliArgs, String> {
    let mut out = CliArgs::new();
    let mut i = 0;
    while i < args.len() {
        i = take_user_param(args, i, &mut out)?;
    }
    Ok(out)
}

/// `args[i]`（と、その値）を利用者の引数として `out` に入れ、次に読む位置を返す。`--<名前> [<値>]` の形でなければ、捨てずにエラー
/// （表示する文。`Error: ` は呼んだ側が付ける）。
fn take_user_param(args: &[String], i: usize, out: &mut CliArgs) -> Result<usize, String> {
    let arg = args[i].as_str();
    // バイトコード VM モード: `--vm=off|auto|force` または `--vm off` 形式（Phase V・廃止したので `run_program` が警告する）。
    if arg == "--vm" || arg.starts_with("--vm=") {
        let (mode, next) = match arg.strip_prefix("--vm=") {
            Some(eq) => (eq.to_string(), i + 1),
            None => (args.get(i + 1).cloned().unwrap_or_default(), i + 2),
        };
        out.insert("__vm__".to_string(), mode);
        return Ok(next);
    }
    // User-defined parameter: --key [value]
    let Some(key) = arg.strip_prefix("--").map(str::to_string) else {
        return Err(format!("unknown argument '{arg}' (arguments for the program are written as --<name> [<value>])"));
    };
    // If the next token exists and does not itself look like a flag, treat it as the value.
    match args.get(i + 1).filter(|v| !v.starts_with("--")) {
        Some(val) => {
            out.insert(key, val.clone());
            Ok(i + 2)
        }
        None => {
            out.insert(key, "true".to_string());
            Ok(i + 1)
        }
    }
}

/// ソースコード文字列を受け取り、字句解析・構文解析・静的型検査・実行の全パイプラインを実行する。
///
/// # 引数
/// - `source`   : 実行するソースコード文字列（`.ar` ファイルの内容など）。
/// - `filename` : エラーメッセージのスパン情報に使用するファイル名（例: `"script.ar"` や `"<stdin>"`）。
///
/// # 戻り値
/// - `Ok(())`    : プログラムが正常終了した場合。
/// - `Err(msg)`  : パースエラー・静的型エラー・実行時エラーのいずれかが発生した場合。
///                 `msg` はユーザー向けのエラーメッセージ文字列。
///
/// # エラーの種類
/// - `ParseError`      : 構文解析に失敗した場合。
/// - `StaticTypeError` : 静的型検査で1件以上のエラーが検出された場合（全件を改行区切りで返す）。
/// - 実行時エラー      : インタープリタが `Raise` または内部エラー文字列を返した場合。
fn run_program(entry: Entry, mut cli_args: CliArgs) -> Result<(), String> {
    // #33: `--vm` は廃止した（実行経路はバイトコード VM 一本）。
    // 古いスクリプトが渡してきたら**黙って無視せず**警告する（無視すると
    // `--vm=off` を渡したつもりの比較が「同じものを 2 回実行」になって空回りする）。
    if let Some(mode) = cli_args.shift_remove("__vm__") {
        eprintln!("Warning: --vm={mode} is no longer supported (the tree-walk path was removed); ignoring");
    }
    // 実行時間分布の計測（`--features prof`）。既定ビルドでは全部消える。
    #[cfg(feature = "prof")]
    prof::mark_startup_done();

    // 単独で動くプログラムは、ビルドのときに作った写しを読む（構文解析も型検査もしない・full_compile_plan.md 6-2）
    #[cfg(feature = "native")]
    if let Some(modules) = &entry.image_in {
        let dir = entry.source_dir.clone().unwrap_or_default();
        let program = program_image::load(&modules.join(partial_compiler::standalone::IMAGE), modules, &dir)?;
        for w in &program.warnings {
            eprintln!("Warning: {w}");
        }
        return run_prepared(program, entry, cli_args);
    }
    #[cfg(feature = "vm")]
    return match cli::prepare(&entry)? {
        Some(program) => run_prepared(program, entry, cli_args),
        None => Ok(()),
    };
    // VM の無いビルドはソースを走らせられない（`arrow-core`・full_compile_plan.md 6-3）
    #[cfg(not(feature = "vm"))]
    Err(format!("NativeLoadError: '{}' was not built by `arrow --standalone`; this runtime runs only such programs", entry.filename))
}

/// 走らせるだけになったプログラム（`cli::prepare` が作るもの・`program_image` が読むもの）。
#[cfg(feature = "native")]
use program_image::Prepared;

/// 評価コアだけのビルド（`native` なし）は写しを読まない。
#[cfg(not(feature = "native"))]
struct Prepared {
    stmts: Vec<ast::Stmt>,
    annotations: type_check::AstAnnotations,
    readonly: readonly_fns::ReadonlyFns,
    metafns: std::collections::HashMap<String, bool>,
}

/// 用意したプログラムを走らせる。
fn run_prepared(program: Prepared, entry: Entry, cli_args: CliArgs) -> Result<(), String> {
    let Prepared { stmts, annotations, readonly, metafns, .. } = program;
    let Entry { source, filename, native, standalone, .. } = entry;

    // --- インタープリタの初期化とソーステキストの登録 ---
    #[cfg(feature = "prof")]
    let _p_init = prof::Timer::new(prof::Phase::InterpInit);
    // ソーステキストはエラー報告時のスタックトレース表示に使用される
    #[cfg(feature = "prof")]
    let _s_new = prof::SubTimer::new(prof::Sub::InterpNew);
    let mut interp = Interpreter::new();
    interp.readonly_fns = std::rc::Rc::new(readonly);
    #[cfg(feature = "prof")]
    drop(_s_new);
    // 最上位 Chunk（#10-b/#10-c/#27-c）が「この名前は scopes[0]」と判断するための集合。
    // ⚠ リゾルバ用の `toplevel_visible_globals_with`（シャドウ減算あり）**ではない**。
    // VM コンパイラは文を 1 つずつ見て、その文の束縛は `slots` に入っているので、
    // 減算するとむしろ解決できる名前を落とす（理由は `toplevel_declared_globals` の doc）。
    #[cfg(feature = "prof")]
    let _s_tg = prof::SubTimer::new(prof::Sub::ToplevelGlobals);
    interp.wire_resolution(
        annotations,
        interpreter::resolver::toplevel_declared_globals(&stmts),
        interpreter::GlobalsMode::Replace,
    );
    #[cfg(feature = "prof")]
    drop(_s_tg);
    // ⚠ 注釈は上の `wire_resolution` が最上位グローバル集合と**対で**入れている（#88）。
    #[cfg(feature = "prof")]
    let _s_as = prof::SubTimer::new(prof::Sub::AnnotSource);
    // 写しから走らせるプログラムはソースを持たない: エラーの報告は位置と関数の名前だけになり、`e.code_context` は空（6-6・D-22）
    if let Some(source) = &source {
        interp.add_source_text(&filename, source);
    }
    #[cfg(feature = "prof")]
    drop(_s_as);
    // ⚠⚠ エントリのディレクトリを実行時の import 探索先に**登録しない**（2026-10-02）。
    //   以前はここで登録していたので、`import[py]` の `sys.path`・C# のブリッジ・js-proc の
    //   設定が、サブディレクトリのファイルが書いた import でもエントリのディレクトリ基準で探された。
    //   今は各 import 文が自分の探索の起点を持つ（`ast::ImportOrigin`・`crate::module_path`）。
    // ⚠ この区間は **~0.000 ms でなければならない**（#69・`prof::Sub::CfgWalk` の doc 参照）。
    //   計測区間の並び（`prof::SUB_NAMES`）を変えないために区間だけ残してある。
    #[cfg(feature = "prof")]
    let _s_cfg = prof::SubTimer::new(prof::Sub::CfgWalk);
    #[cfg(feature = "prof")]
    drop(_s_cfg);
    // CLIパラメータを `args` dict としてグローバルスコープに登録する
    #[cfg(feature = "prof")]
    let _s_cli = prof::SubTimer::new(prof::Sub::CliArgs);
    interp.set_cli_args(cli_args);
    #[cfg(feature = "prof")]
    drop(_s_cli);
    #[cfg(feature = "prof")]
    drop(_p_init);

    // 診断フック（#10）: 実行終了時にツリーウォークの実行内訳を出す。
    struct TwStatsDump;
    impl Drop for TwStatsDump {
        fn drop(&mut self) {
            if interpreter::tw_stats::enabled() {
                interpreter::tw_stats::dump();
            }
            // 診断フック（copy_alloc_speed_plan.md 1-2）: 値の複製の入口ごとの回数を出す。
            if interpreter::copy_stats::enabled() {
                interpreter::copy_stats::dump();
            }
        }
    }
    let _tw_dump = TwStatsDump;
    // 終わるとき（正常に終わったときも、エラーで止まったときも）に、クラスの `static mut` の値を捨てる（open_bugs.md #53 ①）。
    // 自分のクラスのインスタンスを持つと参照が輪になり、輪の中のインスタンスが持つファイルが閉じられず、書いた内容が出なかった。
    // ⚠ `interp` より後に宣言する（先に drop される）。`close_all_generators` の後に走る（ジェネレータの `finally` が読める）
    struct ClearClassStatics;
    impl Drop for ClearClassStatics {
        fn drop(&mut self) {
            interpreter::value::clear_class_statics();
        }
    }
    let _clear_statics = ClearClassStatics;

    // 入口の `.arc` の機械語を開く。このあとの最上位の `fn` / `class` が、定義したときに自分の入口を引く
    // （DLL を読めない評価コアだけのビルドでは、本体のソースを VM で走らせる）
    // 単独で動くプログラムは、入口と import する `.arc` の DLL を開けなければエラーで止まる（full_compile_plan.md 2-4）
    #[cfg(feature = "native")]
    {
        interp.native_required = standalone;
        match native {
            Some((name, payload)) => interp.begin_entry_native(&name, payload, &stmts)?,
            // import したモジュールと同じ（`open_imported_dll`）: 黙って VM で走らせない（full_compile_plan.md 6-1）
            None if standalone && !stmts.is_empty() => {
                return Err("NativeLoadError: the entry of this program has no compiled code".to_string());
            }
            None => {}
        }
    }
    #[cfg(not(feature = "native"))]
    drop((native, standalone));

    // --- 各トップレベル文を順番に実行する ---
    #[cfg(feature = "prof")]
    prof::begin_exec();
    #[cfg(feature = "prof")]
    let _p_exec = prof::Timer::new(prof::Phase::Exec);
    // ⚠ 展開で消えたメタ関数を通常コードから呼んでいたら、`NameError` に理由を書き添える（タスク 3-8）。
    let explain = |msg: String| meta_expand::explain_removed_metafn(msg, &metafns);
    // 入口の `.arc` なら、文を順に進めるのは機械語の初期化関数（full_compile_plan.md 5-3・`exec/native_body.rs`）
    run_report::program_starts();
    let outcome = interp.run_module_stmts(&stmts, &mut |interp, stmt| {
        interp.forget_error_site();
        interp.exec(stmt)
    });
    match outcome {
        // `raise` 文が実行された場合: フォーマット済みエラーレポートを返す
        Ok(ExecResult::Raise(raised)) => {
            diag_out::runtime_raised(&raised);
            return Err(explain(Interpreter::format_error_report(&raised)));
        }
        // 最後の文まで走り終えた
        Ok(_) => {}
        // 内部シグナル `\x00__raise__`: インタープリタが例外を保持している場合に送出される
        Err(e) if e == "\x00__raise__" => {
            let msg = match interp.take_current_exception() {
                Some(r) => {
                    diag_out::runtime_raised(&r);
                    Interpreter::format_error_report(&r)
                }
                None => {
                    let m = "UnhandledException: (no details available)".to_string();
                    diag_out::runtime_text(&m);
                    m
                }
            };
            return Err(explain(msg));
        }
        // その他の実行時エラー文字列をそのまま返す（Python の中を通って戻ってきた Arrow の例外は元の例外の報告・2-5）
        // 失敗した文の位置があれば `<module>` の枠を持つ例外にする（open_bugs.md #61）
        Err(e) => {
            let report = match interp.uncaught_error(e) {
                Ok(raised) => {
                    diag_out::runtime_raised(&raised);
                    Interpreter::format_error_report(&raised)
                }
                Err(text) => {
                    diag_out::runtime_text(&text);
                    text
                }
            };
            return Err(explain(report));
        }
    }
    // ⚠⚠ 残った**中断中のジェネレータを閉じて `finally` を走らせる**（bug_fix.md B13 段階 D）。
    // ⚠ Rust の `Drop` からは Arrow のコードを呼べない（`&mut Interpreter` を持てず、
    //   エラーも返せず、VM が借用中に再入する危険）ので、ここで明示的に行う。
    // ⚠ **`#[cfg(feature = "prof")]` のブロックに入れないこと**。一度そこへ入れてしまい、
    //   既定ビルドでスイープが走らなかった（実測）。
    interp.close_all_generators();

    // 後始末（AST・インタープリタ・値の解放）も 1 段として計上する。
    // ⚠ 明示的に drop しないと関数末尾（＝計測の外）へ落ちる。
    #[cfg(feature = "prof")]
    {
        drop(_p_exec);
        prof::end_exec();
        let _p_td = prof::Timer::new(prof::Phase::Teardown);
        drop(interp);
        drop(stmts);
        drop(_p_td);
        prof::dump();
    }
    Ok(())
}

/// 入口のファイル（`.ar` か `.arc`）を読んだ結果。
struct Entry {
    /// 入口のソース。写しから走らせるプログラム（`image_in`）は持たない
    source: Option<String>,
    /// エラーの報告に出すファイル名。`.arc` でも `.ar` の名前（`arrow x.ar` と同じ・full_compile_plan.md 2-3）。
    filename: String,
    /// import の探索の起点。⚠ `filename` から求めないこと: `.arc` の `filename` はパスではなく、親が空（今のフォルダ）になる
    /// （別のフォルダから起動すると import 先が見つからなかった・full_compile_plan.md 2-1）。
    source_dir: Option<std::path::PathBuf>,
    /// エラーに出すファイル名の基準（`Parser::shown_root`）。付属 DLL だけが入口のディレクトリを入れる。
    shown_root: Option<std::path::PathBuf>,
    /// `.arc` を読んだか（`Parser::compiled_entry`）。
    compiled: bool,
    /// 入口の機械語（`.arc` に埋め込んだもの・exe に直接リンクしたもの）と、入口のモジュールの名前（無ければソースを VM で走らせる）。
    native: Option<(String, partial_compiler::ModuleNative)>,
    /// `--standalone` で作ったフォルダの入口か（`standalone::build_entry_modules`）。`.arc` の DLL を開けなければエラーにする（full_compile_plan.md 2-4）。
    standalone: bool,
    /// 写し（`program_image`）から走らせるなら、それを置いた `modules/`。付属 DLL と 1 つの exe だけ（`arrow.exe` は `.arc` のソースから
    /// 処理する・full_compile_plan.md 6-2）
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    image_in: Option<std::path::PathBuf>,
}

/// 入口のファイルを読む。`.arc` は埋め込みのソースを取り出す（写しから走らせるプログラムのものは持たない。写しから走らせないのに持たなければエラー）。
///
/// `relative_names` が真なら（付属 DLL）、エラーに出すファイル名を入口のディレクトリからの相対にする（入口は名前だけ・import した
/// モジュールは `sub\m.ar` / `..\lib\util.ar`）。作業ディレクトリによらない（full_compile_plan.md 3-3）。偽なら（`arrow.exe`）渡されたパスのまま。
fn load_entry(path: &str, relative_names: bool) -> Result<Entry, String> {
    let file = std::path::Path::new(path);
    let compiled = path.ends_with(".arc");
    let build = if compiled { partial_compiler::standalone::build_entry_modules(file)? } else { None };
    let standalone = build.is_some();
    let image_in = build.filter(|_| relative_names);
    // 付属 DLL は、起点を絶対パスにしておく（作業ディレクトリが変わっても同じモジュールに届く）
    let source_dir = match file.parent() {
        Some(p) if relative_names => Some(module_path::absolute(p)),
        p => p.map(|p| p.to_path_buf()),
    };
    let shown_root = if relative_names { source_dir.clone() } else { None };
    let shown = if relative_names { std::path::Path::new(file.file_name().unwrap_or_default()) } else { file };
    let (source, filename, native) = if compiled {
        let broken = |e: std::io::Error| format!("Error loading {}: {e}", shown.display());
        let arc = partial_compiler::load_tlc(file).map_err(broken)?;
        let source = match image_in {
            Some(_) => None,
            None => Some(arc_format::need_source(arc.source).map_err(broken)?),
        };
        let filename = shown.with_extension("ar").to_string_lossy().into_owned();
        let native = arc.native.map(|(_exports, payload)| {
            let module = Some(arc.name.clone());
            (arc.name, partial_compiler::ModuleNative { payload, module, file: Some(filename.clone()) })
        });
        (source, filename, native)
    } else {
        let source = std::fs::read_to_string(file).map_err(|e| format!("Error reading {}: {e}", shown.display()))?;
        (Some(source), shown.to_string_lossy().into_owned(), None)
    };
    Ok(Entry { source, filename, source_dir, shown_root, compiled, native, standalone, image_in })
}

/// 機械語を exe に直接リンクしたプログラムの入口（full_compile_plan.md 6-7）。`modules` は束を置いた `modules/`、`entry` は
/// `standalone.json` に書いた入口の場所（`modules/app/run.arc`・ファイルは無い）。ほかは [`load_entry`] が付属 DLL の入口に作るものと同じ。
#[cfg(feature = "native")]
fn linked_entry(modules: &std::path::Path, entry: &std::path::Path) -> Entry {
    let module = partial_compiler::standalone::module_label(entry.strip_prefix(modules).expect("the entry is inside modules/"));
    let filename = std::path::Path::new(entry.file_name().unwrap_or_default()).with_extension("ar").to_string_lossy().into_owned();
    let source_dir = entry.parent().map(module_path::absolute);
    Entry {
        source: None,
        filename: filename.clone(),
        source_dir: source_dir.clone(),
        shown_root: source_dir,
        compiled: true,
        native: program_image::linked_code(module.clone(), filename).map(|code| (module, code)),
        standalone: true,
        image_in: Some(modules.to_path_buf()),
    }
}

/// 付属 DLL（`crates/arrow-runtime`・full_compile_plan.md 3-3）から呼ぶ: 入口の `.arc` を実行し、プロセスの終了コードを返す。
///
/// - `entry` は入口の `.arc` のパス（`.arc` でなければエラー）。`args` は利用者の引数（起動用 exe の引数・`arrow.exe` の入口より後と
///   同じ規則で `args` の dict になる。`--compile` などの `arrow.exe` のコマンドも利用者の引数として読む）。
/// - エラーに出すファイル名は入口のディレクトリからの相対（[`load_entry`] の `relative_names`）。
/// - 終了コードは `arrow.exe` と同じ: 正常に終われば 0、エラーなら stderr に報告して 1、パニックなら 101。
/// - ⚠ 1 つのプロセスで 1 回だけ呼ぶこと（クラスの `static mut`・読み込んだ DLL などのプロセスの状態を初めに戻さない）。
/// - ⚠ `arrow.exe` と同じく、途中で `std::process::exit` で終わる経路がある（Python の DLL が無いなど）。この DLL の stdout は終わるときに
///   書き出す（`process::exit` も同じ）。
pub fn run_entry(entry: &str, args: &[String]) -> i32 {
    let entry = entry.to_string();
    run_loaded(args, move || {
        if !entry.ends_with(".arc") {
            return Err(format!("Error: the entry must be a compiled module (.arc): {entry}"));
        }
        load_entry(&entry, true)
    })
}

/// [`run_entry`] の、入口の読み方 `load` を渡す形。
fn run_loaded(args: &[String], load: impl FnOnce() -> Result<Entry, String> + Send + 'static) -> i32 {
    let args = args.to_vec();
    let child = std::thread::Builder::new()
        .stack_size(INTERP_STACK_SIZE)
        .name("arrow-main".to_string())
        .spawn(move || {
            #[cfg(all(unix, feature = "native", not(feature = "vm")))]
            stack_overflow::report_on_this_thread();
            run_loaded_on_thread(load, &args)
        });
    let code = match child.map(|c| c.join()) {
        Ok(Ok(code)) => code,
        // ⚠ パニックの内容は子スレッドが既に報告している（`main` と同じ 101）
        Ok(Err(_)) => 101,
        Err(e) => {
            eprintln!("Error: failed to spawn the interpreter thread: {e}");
            1
        }
    };
    if obj_census::enabled() {
        #[cfg(feature = "native")]
        interpreter::forget_definitions();
        obj_census::dump();
    }
    if cb_count::enabled() {
        cb_count::dump();
    }
    // ⚠ この DLL の stdout は呼んだ exe の stdout と別のバッファ。改行で終わらない残りは、戻る前に書き出さないと消える
    use std::io::Write;
    let _ = std::io::stdout().flush();
    code
}

/// 出来合いの exe `arrow_standalone.exe`（`crates/arrow-standalone`・full_compile_plan.md 4-1）の `main`: 自分のファイルの末尾に付いた
/// モジュールの束（`arrow --bundle`）を、自分のフォルダの `modules` に置いたものとして読み（`import_fs::mount`）、その `standalone.json` の
/// 入口を [`run_entry`] で実行する。終了コードを返す。
///
/// - 引数は全部利用者の引数（起動用 exe と同じ）。UTF-8 でない引数はエラー。
/// - 束の `runtime` がこの exe の版（[`runtime_version`]）と違えば走らせない。
/// - 束が付いていない exe は、引数が `--arrow-runtime-version` だけなら版を出して 0（人が確かめるため）。ほかはエラー。
pub fn run_bundled_exe() -> i32 {
    exit_code_of(|| {
        let args = user_args()?;
        let exe = own_file()?;
        let Some((_modules, entry)) = mount_own_bundle(&exe)? else {
            if args == ["--arrow-runtime-version"] {
                println!("{}", runtime_version().to_string_lossy());
                return Ok(0);
            }
            return Err(format!(
                "'{}' carries no program; make one with `arrow --bundle <folder made by --standalone> -o <program.exe>`",
                exe.display()
            ));
        };
        Ok(run_entry(&entry.to_string_lossy(), &args))
    })
}

/// 機械語を直接リンクした exe（`arrow --standalone-exe`・full_compile_plan.md 6-7）の `main`（`linked::run` が記号の表を置いてから呼ぶ）。
/// 自分のファイルの末尾に付いた束（写し・`standalone.json`・Python のモジュール）を [`run_bundled_exe`] と同じく置き、入口を走らせる。終了コードを返す。
#[cfg(feature = "native")]
pub fn run_linked_exe() -> i32 {
    exit_code_of(|| {
        let args = user_args()?;
        let exe = own_file()?;
        let Some((modules, entry)) = mount_own_bundle(&exe)? else {
            return Err(format!("the end of '{}' is missing (it holds a part of the program); build it again", exe.display()));
        };
        Ok(run_loaded(&args, move || Ok(linked_entry(&modules, &entry))))
    })
}

fn exit_code_of(run: impl FnOnce() -> Result<i32, String>) -> i32 {
    run().unwrap_or_else(|e| {
        eprintln!("Error: {e}");
        1
    })
}

/// このプロセスの exe のファイル。
fn own_file() -> Result<std::path::PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("cannot find this program's own file: {e}"))
}

/// コマンドラインの引数（全部利用者の引数）。
fn user_args() -> Result<Vec<String>, String> {
    std::env::args_os()
        .skip(1)
        .enumerate()
        .map(|(i, a)| a.into_string().map_err(|a| format!("argument {} is not valid Unicode: {a:?}", i + 1)))
        .collect()
}

/// `exe`（自分のファイル）の末尾に付いた束を、そのフォルダの `modules` に置く（`import_fs::mount`）。戻り値はその `modules` と、`standalone.json` に
/// 書いた入口。束が付いていなければ `None`。
fn mount_own_bundle(exe: &std::path::Path) -> Result<Option<(std::path::PathBuf, std::path::PathBuf)>, String> {
    let Some(files) = bundle::read_from_file(exe)? else { return Ok(None) };
    let modules = exe.with_file_name(partial_compiler::standalone::MODULES_DIR);
    import_fs::mount(&modules, files)?;
    let (entry, runtime) = partial_compiler::standalone::read_manifest(&modules).map_err(|e| {
        e.strip_prefix("Error: ").map(str::to_string).unwrap_or(e)
    })?;
    let have = runtime_version().to_string_lossy();
    if have != runtime {
        return Err(format!("this program's modules were built for '{runtime}', but it runs them with '{have}'; build it again"));
    }
    Ok(Some((modules, entry)))
}

fn run_loaded_on_thread(load: impl FnOnce() -> Result<Entry, String>, args: &[String]) -> i32 {
    #[cfg(feature = "prof")]
    prof::mark_start();
    diag_out::init();
    let result = user_params(args)
        .map_err(|e| format!("Error: {e}"))
        .and_then(|cli_args| run_program(load()?, cli_args));
    interpreter::flush_python_stdio();
    match result {
        Ok(()) => 0,
        Err(e) => {
            #[cfg(feature = "prof")]
            prof::dump();
            eprintln!("{e}");
            1
        }
    }
}

/// 付属 DLL の版（`arrow_runtime_version`）: クレートの版・`.arc` の生成コードが前提にするオブジェクトのレイアウトの版
/// （[`arc_format::OBJECT_LAYOUT`]）・ビルドの識別子（`build.rs` が作る `ARROW_BUILD_ID`。同じソースと設定から作れば同じ・`build_id.rs`）。
/// `--standalone` は隣の付属 DLL がこの `arrow.exe` と同じかを照らしてから写し、この版を `standalone.json` に書く。起動用 exe は
/// 読み込んだ DLL の版と照らす（3-4）。
pub fn runtime_version() -> &'static std::ffi::CStr {
    static VERSION: std::sync::OnceLock<std::ffi::CString> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        std::ffi::CString::new(build_id::runtime_version_here()).expect("the version has no NUL")
    })
}

#[cfg(test)]
mod entry_tests {
    /// `.arc` を入口にしたとき、import はその `.arc` のフォルダから探す（カレントディレクトリではない）。
    /// ドット無し・相対・パッケージの 3 つの書き方で確かめる（full_compile_plan.md 2-1）。
    #[test]
    fn arc_entry_imports_from_its_own_directory() {
        let d = std::env::temp_dir().join(format!("ar_arc_entry_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("entry_pkg")).unwrap();
        std::fs::write(d.join("entry_dep.ar"), "fn f() -> int:\n    return 7\n").unwrap();
        std::fs::write(d.join("entry_pkg/__init__.ar"), "let base = 1\n").unwrap();
        std::fs::write(d.join("entry_pkg/inner.ar"), "import entry_dep\nfn g() -> int:\n    return entry_dep.f() + 1\n").unwrap();
        let source = "import entry_dep\nfrom .entry_dep import f\nimport entry_pkg.inner\n\
                      if entry_dep.f() + f() + entry_pkg.inner.g() + entry_pkg.base != 23:\n    raise ValueError(\"wrong modules\")\n";
        let arc = d.join("run.arc");
        std::fs::write(&arc, crate::partial_compiler::arc_of_source(source, "run")).unwrap();

        let entry = super::load_entry(arc.to_str().unwrap(), false).unwrap();
        assert_eq!((entry.filename.as_str(), entry.source_dir.as_deref()), (d.join("run.ar").to_str().unwrap(), Some(d.as_path())));
        // debug ビルドの実行は深いので、本番と同じ大きさのスタックで走らせる
        let ran = std::thread::Builder::new()
            .stack_size(super::INTERP_STACK_SIZE)
            .spawn(move || super::run_program(entry, Default::default()))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(ran, Ok(()));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// 利用者の引数はコマンドラインに書いた順に並ぶ（同じキーは値が後のもの・位置が初めのもの。open_bugs.md #123）。
    #[test]
    fn user_params_keep_the_command_line_order() {
        let args = ["--zeta", "1", "--flag", "--alpha", "-2", "--zeta", "3"].map(String::from);
        let out = super::user_params(&args).unwrap();
        let got: Vec<(&str, &str)> = out.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(got, [("zeta", "3"), ("flag", "true"), ("alpha", "-2")]);
    }

    /// `--<名前> [<値>]` の形でないものは、捨てずにエラー（2026-12-28 からの open_bugs.md #25）。
    #[test]
    fn user_params_refuse_what_has_no_name() {
        for (args, unknown) in [(&["-x"][..], "-x"), (&["--n", "1", "2"], "2"), (&["--n", "-1", "-V"], "-V"), (&["a.ar", "--n"], "a.ar")] {
            let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
            let e = super::user_params(&args).unwrap_err();
            assert!(e.starts_with(&format!("unknown argument '{unknown}' ")), "{args:?}: {e}");
        }
    }
}
