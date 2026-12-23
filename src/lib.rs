//! Arrow の処理系の本体（lib）。`arrow.exe`（`src/main.rs`）は [`main`] を呼ぶだけの薄い入口（full_compile_plan.md 3-2）。
//!
//! パイプラインは以下の順序で処理を行う:
//!   ソースファイル → Lexer（字句解析）→ Parser（構文解析）→ TypeChecker（静的型検査）→ Interpreter（実行）
//!
//! ⚠ 公開するのは [`main`] と、付属 DLL（`crates/arrow-runtime`・3-3）が使う [`run_entry`] / [`runtime_version`] だけ
//!   （ほかのモジュールはクレートの中で使う）。
#[cfg(feature = "fast_alloc")]
mod alloc;
// `ar_config.json` の読み取り（#72）。**探索方針は呼び出し側ごと**で、その地図も doc にある。
mod ar_config;
// 機械向けの診断の出力（`AR_DIAG_OUT`・gate_speed_plan.md 3-1）。
mod diag_out;
mod ast;
// 「この文はどの名前を束縛するか」の唯一の定義（#59）。resolver / exec / vm-compiler が共有する。
mod decl_names;
mod dep_syntax;
mod expr_walk;
mod stmt_walk;
mod nested_defs;
// 定義文が定義するときに評価する式の一覧（生成コードと実行時が共有する・full_compile_plan.md 5-3）。
mod toplevel_code;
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
mod partial_compiler;
mod py_stubs;
// 「読むだけの関数」の解析（copy_alloc_speed_plan.md 4-1）。
mod readonly_fns;
mod repl;
// 診断 `AR_OBJ_CENSUS=1`: オブジェクトを作った数と放した数（feature `obj_census`・object_memory_plan.md 3-8）。
mod obj_census;
// 診断 `AR_CB_COUNT=1`: コンパイル済みのコードがコールバックを呼んだ回数（object_memory_plan.md 3-15）。
mod cb_count;
// 走っている非同期タスクのスレッドの数（評価器と `shared_text` が読む）。
mod live_tasks;
// 組み込みの名前の表（パーサ・型検査・評価器が引く）。
mod builtin_names;
mod shared_text;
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
use lexer::Lexer;
use parser::Parser;

/// 利用者の引数（`--key value`）。スクリプトの `args` の dict になり、並びはコマンドラインに書いた順（open_bugs.md #123）。
/// ⚠ `HashMap` にしないこと: 種がプロセスごとに変わり、`args` の並びが走らせるたびに変わっていた。
type CliArgs = indexmap::IndexMap<String, String>;

/// インタープリタの実行モードを表す列挙型。
///
/// `parse_args()` が返す値として使われ、`main()` がモードに応じた処理へ分岐する。
enum Mode {
    /// 通常実行モード: ソースファイルをパースして実行する。第2要素はユーザー定義CLIパラメータ。
    Run(String, CliArgs),
    /// コンパイルモード: `.arc` (バイナリ) と `.ars` (スタブ) を生成する。
    Compile(String),
    /// 単独で動くプログラムのビルド: 入口から届く全モジュールをコンパイルして 1 つのフォルダに出す（第 2 要素は出力のフォルダ・
    /// full_compile_plan.md 2-3）。
    Standalone(String, String),
    /// 同じものを 1 つの exe にする（第 2 要素は exe を置くフォルダ・full_compile_plan.md 4-2）。
    StandaloneExe(String, String),
    /// `--standalone` のフォルダ（第 1 要素）を 1 つの exe（第 2 要素）にまとめる（full_compile_plan.md 4-1）。
    Bundle(String, String),
    /// C# スタブ生成モード: .NET DLL から `.ars` スタブファイルを生成する。
    CompileCs(String),
    /// cs-dll の export 生成モード: .NET DLL（マネージド）から `[UnmanagedCallersOnly]` の中継関数の C# を生成する
    /// （第 2 要素は出力先・ffi_value_exchange_plan.md 5-1）。
    GenCsExports(String, Option<String>),
    /// 標準入力モード: stdin からソースを読み込んで実行する。
    Stdin,
    /// REPL モード: stdin からブロックを受け取り、インタープリタを維持しながら実行する。
    Repl,
}

/// コマンドライン引数を解析して実行モードを返す。
///
/// モードの優先順位:
/// 1. `--compile <path>` / `-compile <path>` → `Mode::Compile`
/// 2. `-src <path>` → `Mode::Run`
/// 3. `--repl` → `Mode::Repl`
/// 4. `-` で始まらない最初の引数 → `Mode::Run`
/// 5. 引数なし → `Mode::Stdin`
///
/// `Mode::Run` には `--key value` 形式で渡されたユーザー定義パラメータも含まれる。
/// 値のないフラグ (`--flag`) は値 `"true"` として記録される。
fn parse_args() -> Mode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    let mut file_path: Option<String> = None;
    let mut cli_params = CliArgs::new();

    while i < args.len() {
        match args[i].as_str() {
            "--compile" | "-compile" => {
                return args
                    .get(i + 1)
                    .map(|p| Mode::Compile(p.clone()))
                    .unwrap_or_else(|| {
                        eprintln!("Error: --compile requires a file path");
                        std::process::exit(1);
                    });
            }
            flag @ ("--standalone" | "--standalone-exe") => {
                let entry = args.get(i + 1).filter(|a| !a.starts_with('-'));
                let out = args.get(i + 2).filter(|a| *a == "-o" || *a == "--out").and(args.get(i + 3));
                let (Some(entry), Some(out)) = (entry, out) else {
                    eprintln!("Error: usage: arrow {flag} <entry.ar> -o <output folder>");
                    std::process::exit(1);
                };
                return if flag == "--standalone" {
                    Mode::Standalone(entry.clone(), out.clone())
                } else {
                    Mode::StandaloneExe(entry.clone(), out.clone())
                };
            }
            "--bundle" => {
                let folder = args.get(i + 1).filter(|a| !a.starts_with('-'));
                let out = args.get(i + 2).filter(|a| *a == "-o" || *a == "--out").and(args.get(i + 3));
                let (Some(folder), Some(out)) = (folder, out) else {
                    eprintln!("Error: usage: arrow --bundle <folder made by --standalone> -o <program.exe>");
                    std::process::exit(1);
                };
                return Mode::Bundle(folder.clone(), out.clone());
            }
            "--gen-cs-exports" => {
                let Some(dll) = args.get(i + 1) else {
                    eprintln!("Error: --gen-cs-exports requires a managed .dll file path");
                    std::process::exit(1);
                };
                let out = match args.get(i + 2).map(String::as_str) {
                    Some("-o" | "--out") => match args.get(i + 3) {
                        Some(o) => Some(o.clone()),
                        None => {
                            eprintln!("Error: -o requires an output file path");
                            std::process::exit(1);
                        }
                    },
                    _ => None,
                };
                return Mode::GenCsExports(dll.clone(), out);
            }
            "--compile-cs" | "-compile-cs" => {
                return args
                    .get(i + 1)
                    .map(|p| Mode::CompileCs(p.clone()))
                    .unwrap_or_else(|| {
                        eprintln!("Error: --compile-cs requires a .dll file path");
                        std::process::exit(1);
                    });
            }
            "-src" => {
                if let Some(p) = args.get(i + 1) {
                    file_path = Some(p.clone());
                    i += 2;
                    continue;
                } else {
                    eprintln!("Error: -src requires a file path");
                    std::process::exit(1);
                }
            }
            "--repl" => return Mode::Repl,
            // `x assume Sorted` の場所で述語を走らせて確かめる（dependent_types_plan.md の D-12。環境変数 `AR_CHECK_ASSUME` と同じ）
            "--check-assume" => dep_syntax::check_assumes(),
            arg if arg.starts_with("--") => {
                i = take_user_param(&args, i, &mut cli_params);
                continue;
            }
            arg if !arg.starts_with('-') => {
                // Positional argument → file path (first one wins)
                if file_path.is_none() {
                    file_path = Some(arg.to_string());
                }
                i += 1;
                continue;
            }
            _ => {}
        }
        i += 1;
    }

    match file_path {
        Some(path) => Mode::Run(path, cli_params),
        None => Mode::Stdin,
    }
}

/// `args[i]`（`--` で始まる）を利用者の引数として `out` に入れ、次に読む位置を返す。`arrow.exe` と付属 DLL が同じ規則で読む
/// （full_compile_plan.md 3-3）。
fn take_user_param(args: &[String], i: usize, out: &mut CliArgs) -> usize {
    let arg = args[i].as_str();
    // バイトコード VM モード: `--vm=off|auto|force` または `--vm off` 形式（Phase V・廃止したので `run_program` が警告する）。
    if arg == "--vm" || arg.starts_with("--vm=") {
        let (mode, next) = match arg.strip_prefix("--vm=") {
            Some(eq) => (eq.to_string(), i + 1),
            None => (args.get(i + 1).cloned().unwrap_or_default(), i + 2),
        };
        out.insert("__vm__".to_string(), mode);
        return next;
    }
    // User-defined parameter: --key [value]
    let key = arg[2..].to_string();
    // If the next token exists and does not itself look like a flag, treat it as the value.
    match args.get(i + 1).filter(|v| !v.starts_with("--")) {
        Some(val) => {
            out.insert(key, val.clone());
            i + 2
        }
        None => {
            out.insert(key, "true".to_string());
            i + 1
        }
    }
}

/// ANSI エスケープシーケンスを除去した文字列の表示幅（文字数）を返す。
fn ansi_display_len(s: &str) -> usize {
    let mut len = 0;
    let mut in_escape = false;
    for c in s.chars() {
        if in_escape {
            if c == 'm' {
                in_escape = false;
            }
        } else if c == '\x1b' {
            in_escape = true;
        } else {
            len += 1;
        }
    }
    len
}

/// ANSI コード付き文字列を視覚的幅 `width` に右パディングする。
fn ansi_pad(s: &str, width: usize) -> String {
    let visible = ansi_display_len(s);
    let pad = width.saturating_sub(visible);
    format!("{}{}", s, " ".repeat(pad))
}

/// ANSI コード付き文字列をスペース区切りで折り返す。各行の視覚的幅は `budget` 以内。
fn word_wrap_ansi(s: &str, budget: usize) -> Vec<String> {
    if budget < 4 {
        return vec![s.to_string()];
    }
    let mut lines: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut current_len = 0usize;
    for word in s.split(' ') {
        let wlen = ansi_display_len(word);
        if current.is_empty() {
            current.push_str(word);
            current_len = wlen;
        } else if current_len + 1 + wlen <= budget {
            current.push(' ');
            current.push_str(word);
            current_len += 1 + wlen;
        } else {
            lines.push(std::mem::take(&mut current));
            current.push_str(word);
            current_len = wlen;
        }
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

/// 現在のターミナル幅を返す。取得できない場合は 120 を返す。
fn terminal_width() -> usize {
    use terminal_size::{terminal_size, Width};
    terminal_size()
        .map(|(Width(w), _)| w as usize)
        .unwrap_or(120)
}

/// 静的型エラーをテーブル形式にフォーマットして返す。
fn format_static_errors(errors: &[type_check::StaticTypeError]) -> String {
    const R: &str = "\x1b[31m";
    const Y: &str = "\x1b[33m";
    const C: &str = "\x1b[1;36m";
    const X: &str = "\x1b[0m";

    let rows: Vec<(String, String, &str, String)> = errors
        .iter()
        .map(|e| {
            (
                e.file_str(),
                e.line_col_str(),
                e.error_type_str(),
                e.detail_str(),
            )
        })
        .collect();

    let w1 = rows
        .iter()
        .map(|(f, _, _, _)| f.len())
        .max()
        .unwrap_or(0)
        .max("File".len());
    let w2 = rows
        .iter()
        .map(|(_, l, _, _)| l.len())
        .max()
        .unwrap_or(0)
        .max("Line:Col".len());
    let w3 = "StaticTypeError".len().max("Error Type".len());

    // col separators: 3 × "  " = 6 chars; compute remaining width for message column
    let fixed = w1 + w2 + w3 + 6;
    let msg_budget = terminal_width().saturating_sub(fixed).max(20);

    let sep = format!(
        "{}{}{X}  {}{}{X}  {}{}{X}  {}{}{X}",
        Y,
        "─".repeat(w1),
        Y,
        "─".repeat(w2),
        Y,
        "─".repeat(w3),
        Y,
        "─".repeat(msg_budget)
    );
    let header = format!(
        "{}{}{}  {}{}{}  {}{}{}  {}{}{}",
        C,
        ansi_pad("File", w1),
        X,
        C,
        ansi_pad("Line:Col", w2),
        X,
        C,
        ansi_pad("Error Type", w3),
        X,
        C,
        "Message",
        X,
    );

    // blank prefix for continuation lines (cols 1-3 replaced by spaces)
    let blank_prefix = format!(
        "{}  {}  {}  ",
        " ".repeat(w1),
        " ".repeat(w2),
        " ".repeat(w3)
    );

    let mut lines = vec![header, sep];
    for (file, loc, etype, msg) in &rows {
        let msg_lines = word_wrap_ansi(msg, msg_budget);
        let first = msg_lines.first().map(String::as_str).unwrap_or("");
        lines.push(format!(
            "{}{}{}  {}{}{}  {}{}{}  {}",
            Y,
            ansi_pad(file, w1),
            X,
            Y,
            ansi_pad(loc, w2),
            X,
            R,
            ansi_pad(etype, w3),
            X,
            first,
        ));
        for cont in msg_lines.iter().skip(1) {
            lines.push(format!("{}{}", blank_prefix, cont));
        }
    }
    format!("\n\n{}\n\n", lines.join("\n"))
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
    match prepare(&entry)? {
        Some(program) => run_prepared(program, entry, cli_args),
        None => Ok(()),
    }
}

/// 走らせるだけになったプログラム（[`prepare`] が作るもの・`program_image` が読むもの）。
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

/// 入口のソースを構文解析・展開・型検査する。走らせずに終わる診断（`AR_CHECK_ONLY` など）なら `None`。警告はここで出す。
fn prepare(entry: &Entry) -> Result<Option<Prepared>, String> {
    let (source, filename) = (entry.source.as_str(), entry.filename.as_str());

    // --- 字句解析: ソースをトークン列（Vec<Spanned>）に変換する ---
    #[cfg(feature = "prof")]
    let _p_lex = prof::Timer::new(prof::Phase::Lex);
    let tokens = Lexer::new(source, filename).tokenize();
    #[cfg(feature = "prof")]
    drop(_p_lex);

    // --- 構文解析: トークン列を AST（Vec<Stmt>）に変換する ---
    #[cfg(feature = "prof")]
    let _p_parse = prof::Timer::new(prof::Phase::Parse);
    let mut parser = Parser::new(tokens, entry.source_dir.clone());
    parser.compiled_entry = entry.compiled;
    parser.shown_root = entry.shown_root.clone();
    // ⚠ エラーに位置を添える（`Parser::error_location`・フェーズ10 10-17）。
    let mut stmts = match parser.parse_program() {
        Ok(s) => s,
        Err(e) => {
            let at = parser.error_location(&e);
            let full = format!("ParseError: {e}{at}");
            diag_out::parse_error(&full);
            return Err(full);
        }
    };
    // ⚠ 展開器が置いたコードも**同じカウンタ**から採番する（設計書 §0.3 / タスク 2-1）。
    let node_counter = parser.node_counter();
    let known_traits = parser.known_traits();
    #[cfg(feature = "prof")]
    drop(_p_parse);

    // 構文カバレッジ（#85）。⚠ **実行せずにここで終わる** — GUI・async・FFI を起こさずに
    // 全例題を舐めるための仕掛け（`AR_SYNTAX_COV` はどのゲートも立てない）。
    #[cfg(feature = "tw_stats")]
    if syntax_cov::enabled() {
        syntax_cov::dump_program(&stmts);
        return Ok(None);
    }

    // --- コンパイル時メタ関数の展開（設計書 §1.7 / タスク 2-2）---
    // ⚠⚠ **型検査・解決より前。** 展開で生えた宣言をリゾルバ・型検査・VM が見られるように。
    // ⚠⚠ **構文カバレッジより後**（上の早期 return）。展開すると `MetaFnDef` / `Quote` /
    //    `MetaDecorated` / `CodeBlock` が AST から消えるので、先に展開すると
    //    `syntax_cov` が「その構文は一度も書かれていない」と報告してしまう。
    // ⚠ 消したメタ関数の一覧も受け取る。通常コードから呼ばれていたら実行時に `NameError` に
    //   なるので、その文面に理由を書き添える（タスク 3-8。下の実行ループ）。
    let (expanded, metafns) =
        meta_expand::expand_program_with_metafns(stmts, node_counter, known_traits).map_err(|e| {
            // 診断フック: `AR_EXPANSION_MARK=1` で「展開で止まった（実行の前）」ことを 1 行添える。
            // ⚠ 型引数の数違い・制約違反は展開時の `TemplateError` になった（D36）が、文面は実行時のものと
            //   同じなので、`type_obligations.ps1` が「実行が始まってから落ちた」と数え違える。
            if std::env::var_os("AR_EXPANSION_MARK").is_some() {
                eprintln!("ExpansionStopped");
            }
            diag_out::expand_error(&e);
            e
        })?;
    stmts = expanded;
    // 単独で動くプログラムのモジュールの `.arc` は、プログラムの全部が使う具体化を持つ（作ったときと同じ並びにそろえる・full_compile_plan.md 6-1）
    if entry.standalone {
        meta_expand::shared_instances::share_instances(&mut stmts);
    }

    // --- 静的型検査（#16 段階(a)）＋ Phase R / R1 のローカル slot 解決 ---
    // ⚠ **配線は 1 箇所**（#88。`resolve_and_annotate` の doc に「畳んだ差」と
    // 「畳まなかった差」の一覧がある）。型エラーの扱いだけが入口ごとに違うので
    // ここで決める（この入口は**停止する**）。
    let (type_errors, type_warnings, annotations) =
        interpreter::resolver::resolve_and_annotate(&mut stmts);
    for w in &type_warnings {
        eprintln!("Warning: {w}");
        diag_out::static_diag("warning", w.kind.name(), w.span.as_ref(), &w.detail_str());
    }
    for e in &type_errors {
        diag_out::static_diag("static", e.kind.name(), e.span.as_ref(), &e.detail_str());
    }
    if !type_errors.is_empty() {
        return Err(format_static_errors(&type_errors));
    }

    // 読むだけの関数の解析（copy_alloc_speed_plan.md 4-1・4-6）。`let` 仮引数・`let self` が `mut` の値を受けるときの複製を
    // 省くのに使う（`Interpreter::readonly_fns` → `Chunk::readonly_name` / `confined_writer_name` → `bind_call_arg`）。
    // 省いても実行の結果は変わらない。`AR_READONLY_FNS=1` で、判定した名前を stderr に出す。
    let readonly = readonly_fns::analyze(&stmts);
    if std::env::var("AR_READONLY_FNS").is_ok_and(|v| !v.is_empty()) {
        eprintln!(
            "ReadonlyFns: defs={} readonly_defs={} names={}",
            readonly.defs_total,
            readonly.defs_readonly,
            readonly.sorted_names().join(",")
        );
        eprintln!("ConfinedWriterFns: names={}", readonly.sorted_confined().join(","));
    }

    // 診断フック: `AR_CHECK_ONLY=1` で**静的検査まで**で終わる（実行しない）。`compare_wasm_frontend.ps1` が
    // 全例題の静的なエラーを拡張と突き合わせるのに使う（GUI・FFI・待ちを起こさずに・3-3）。
    if std::env::var_os("AR_CHECK_ONLY").is_some() {
        return Ok(None);
    }

    // 診断フック（#16 段階(b)(ii)）: `AR_ANNOT_DIFF=1` で境界検査指示の生成状況を出す。
    // 「Call 注釈のうち引数に CheckBefore が付いたものが何件か」を全例題で測るために使う。
    if std::env::var("AR_ANNOT_DIFF").is_ok_and(|v| !v.is_empty()) {
        let (calls, checked) = annotations.call_check_stats();
        eprintln!("AnnotCalls: calls={calls} args_with_CheckBefore={checked}");
        let m = annotations.binop_miss();
        eprintln!(
            "AnnotBinop: specialized={} miss_both_unresolved={} miss_one_unresolved={} miss_resolved_mixed={}",
            annotations.binop_kind_len(),
            m.both_unresolved,
            m.one_unresolved,
            m.resolved_but_mixed
        );
        let srcs: Vec<String> = annotations
            .unresolved_sources()
            .into_iter()
            .map(|(k, n)| format!("{k}={n}"))
            .collect();
        eprintln!("AnnotUnresolvedSrc: {}", srcs.join(" "));
    }

    #[cfg(feature = "native")]
    return Ok(Some(Prepared { stmts, annotations, readonly, metafns, warnings: Vec::new() }));
    #[cfg(not(feature = "native"))]
    Ok(Some(Prepared { stmts, annotations, readonly, metafns }))
}

/// 用意したプログラムを走らせる。
fn run_prepared(program: Prepared, entry: Entry, cli_args: CliArgs) -> Result<(), String> {
    let Prepared { stmts, annotations, readonly, metafns, .. } = program;
    let Entry { source, filename, native, standalone, .. } = entry;
    let (source, filename) = (source.as_str(), filename.as_str());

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
    interp.add_source_text(filename, source);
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
    vm::run_report::program_starts();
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


/// プログラムのエントリーポイント。
/// インタプリタを走らせるスレッドのスタック（bug_fix.md B10 段階 2）。
///
/// ⚠⚠ main スレッドの既定（Windows で 1MB）だと**深さ ~134 でスタックが満ちる**。
/// `MAX_CALL_DEPTH` を CPython 並み（1000）へ上げるにはここを先に広げる必要がある。
/// ⚠ 予約するだけで実メモリは触った分しか使われないので、大きめに取っても安い。
const INTERP_STACK_SIZE: usize = 64 * 1024 * 1024;

/// ⚠⚠ **本体は専用スタックのスレッドで走らせる**（bug_fix.md B10 段階 2）。
///
/// ⚠ GUI を開く例題（DxLib / WinForms）もこのスレッドで完結する。
///   ウィンドウの生成とメッセージループが**同じスレッド**にいればよいので問題ないが、
///   変更時は `force_gate` （窓を閉じて終了するまで検査する）で必ず確かめること。
/// ⚠ 引数はプロセスのコマンドライン（`std::env::args`）から読み、エラーは `std::process::exit` で終わる（`arrow.exe` と同じ振る舞い）。
pub fn main() {
    let child = std::thread::Builder::new()
        .stack_size(INTERP_STACK_SIZE)
        .name("arrow-main".to_string())
        .spawn(interpreter_main)
        .expect("failed to spawn interpreter thread");
    if child.join().is_err() {
        // ⚠ パニックの内容は子スレッドが既に報告している。ここは終了コードだけ。
        //   101 は Rust のパニック時の既定終了コードに合わせてある。
        std::process::exit(101);
    }
    // 診断（object_memory_plan.md 3-8）: インタープリタのスレッドが終わり、スレッドごとの表（アリーナ・キャッシュ）も捨てた後に
    // 作った数と放した数を出す。⚠ エラーで `process::exit` した実行は出さない（`obj_census.ps1` は正常に終わったテストだけ比べる）
    if obj_census::enabled() {
        obj_census::dump();
    }
    if cb_count::enabled() {
        cb_count::dump();
    }
}

fn interpreter_main() {
    #[cfg(feature = "prof")]
    prof::mark_start();
    diag_out::init();
    if std::env::var("AR_CHECK_ASSUME").is_ok_and(|v| !v.is_empty() && v != "0") {
        dep_syntax::check_assumes();
    }
    match parse_args() {
        Mode::Run(path, cli_args) => {
            let entry = load_entry(&path, false).unwrap_or_else(|e| {
                eprintln!("{e}");
                std::process::exit(1);
            });
            let result = run_program(entry, cli_args);
            // ⚠ CPython の出力の残り（改行で終わらない分）は、エラーの文言より前に出す（CPython を後始末しないので、出さないと消える）
            interpreter::flush_python_stdio();
            if let Err(e) = result {
                #[cfg(feature = "prof")]
                prof::dump();
                eprintln!("{e}");
                std::process::exit(1);
            }
        }

        Mode::Stdin => {
            use std::io::Read;
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .expect("failed to read stdin");
            let entry = Entry {
                source: buf,
                filename: "<stdin>".to_string(),
                source_dir: Some(std::path::PathBuf::new()),
                shown_root: None,
                compiled: false,
                native: None,
                standalone: false,
                image_in: None,
            };
            let result = run_program(entry, CliArgs::new());
            interpreter::flush_python_stdio();
            if let Err(e) = result {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }

        Mode::Compile(path) => {
            compile_module(&path);
        }

        Mode::Standalone(entry, out) => {
            // 起動用 exe と付属 DLL は、コンパイルする前に確かめる（無い・古いならすぐ止める）
            let built = partial_compiler::standalone::RuntimeFiles::beside_this_exe().and_then(|runtime| {
                partial_compiler::standalone::build(std::path::Path::new(&entry), std::path::Path::new(&out), Some(&runtime))
            });
            if let Err(e) = built {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }

        Mode::StandaloneExe(entry, out) => {
            let built = partial_compiler::standalone::standalone_exe_beside_this_exe().and_then(|base| {
                partial_compiler::standalone::build_exe(std::path::Path::new(&entry), std::path::Path::new(&out), &base)
            });
            if let Err(e) = built {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }

        Mode::Bundle(folder, out) => {
            // 出来合いの exe はこの `arrow.exe` の隣のもの（起動用 exe・付属 DLL と同じ・`RuntimeFiles::beside_this_exe`）
            let built = partial_compiler::standalone::standalone_exe_beside_this_exe().and_then(|base| {
                partial_compiler::standalone::bundle_folder(std::path::Path::new(&folder), &base, std::path::Path::new(&out))
            });
            if let Err(e) = built {
                eprintln!("{e}");
                std::process::exit(1);
            }
        }

        Mode::GenCsExports(path, out) => {
            #[cfg(not(feature = "editor"))]
            gen_cs_exports(&path, out.as_deref());
            #[cfg(feature = "editor")]
            {
                let _ = (path, out);
                eprintln!("Error: --gen-cs-exports is not available in the editor build");
                std::process::exit(1);
            }
        }

        Mode::CompileCs(path) => {
            #[cfg(not(feature = "editor"))]
            compile_cs_stub(&path);
            // ⚠ `editor` ビルドでは FFI を持たないので、このモードは受け付けない（#1）。
            #[cfg(feature = "editor")]
            {
                let _ = path;
                eprintln!("Error: --compile-cs is not available in the editor build");
                std::process::exit(1);
            }
        }

        Mode::Repl => {
            repl::run_repl();
            // 診断フック（#55）: REPL 経路にも内訳を出す。⚠ ここが抜けていたので
            // **対話 REPL は `AR_TW_STATS` に一度も映っていなかった**（`run_program` 側だけ配線済み）。
            if interpreter::tw_stats::enabled() {
                interpreter::tw_stats::dump();
            }
            if interpreter::copy_stats::enabled() {
                interpreter::copy_stats::dump();
            }
        }
    }
}

/// 入口のファイル（`.ar` か `.arc`）を読んだ結果。
struct Entry {
    source: String,
    /// エラーの報告に出すファイル名。`.arc` でも `.ar` の名前（`arrow x.ar` と同じ・full_compile_plan.md 2-3）。
    filename: String,
    /// import の探索の起点。⚠ `filename` から求めないこと: `.arc` の `filename` はパスではなく、親が空（今のフォルダ）になる
    /// （別のフォルダから起動すると import 先が見つからなかった・full_compile_plan.md 2-1）。
    source_dir: Option<std::path::PathBuf>,
    /// エラーに出すファイル名の基準（`Parser::shown_root`）。付属 DLL だけが入口のディレクトリを入れる。
    shown_root: Option<std::path::PathBuf>,
    /// `.arc` を読んだか（`Parser::compiled_entry`）。
    compiled: bool,
    /// `.arc` に埋め込んだ機械語と、その `.arc` の名前（無ければソースを VM で走らせる）。
    native: Option<(String, partial_compiler::ModuleNative)>,
    /// `--standalone` で作ったフォルダの入口か（`standalone::build_entry_modules`）。`.arc` の DLL を開けなければエラーにする（full_compile_plan.md 2-4）。
    standalone: bool,
    /// 写し（`program_image`）から走らせるなら、それを置いた `modules/`。付属 DLL と 1 つの exe だけ（`arrow.exe` は `.arc` のソースから
    /// 処理する・full_compile_plan.md 6-2）
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    image_in: Option<std::path::PathBuf>,
}

/// 入口のファイルを読む。`.arc` は埋め込みのソースを取り出す。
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
        let arc = partial_compiler::load_tlc(file).map_err(|e| format!("Error loading {}: {e}", shown.display()))?;
        let filename = shown.with_extension("ar").to_string_lossy().into_owned();
        let native = arc.native.map(|(_exports, payload)| {
            let module = Some(arc.name.clone());
            (arc.name, partial_compiler::ModuleNative { payload, module, file: Some(filename.clone()) })
        });
        (arc.source, filename, native)
    } else {
        let source = std::fs::read_to_string(file).map_err(|e| format!("Error reading {}: {e}", shown.display()))?;
        (source, shown.to_string_lossy().into_owned(), None)
    };
    Ok(Entry { source, filename, source_dir, shown_root, compiled, native, standalone, image_in })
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
    let (entry, args) = (entry.to_string(), args.to_vec());
    let child = std::thread::Builder::new()
        .stack_size(INTERP_STACK_SIZE)
        .name("arrow-main".to_string())
        .spawn(move || run_entry_on_thread(&entry, &args));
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
/// - 束が付いていない exe は、引数が `--arrow-runtime-version` だけなら版を出して 0（`arrow --bundle` が確かめる）。ほかはエラー。
pub fn run_bundled_exe() -> i32 {
    match run_bundled_exe_inner() {
        Ok(code) => code,
        Err(e) => {
            eprintln!("Error: {e}");
            1
        }
    }
}

/// `arrow --bundle`（full_compile_plan.md 4-1）: `--standalone` のフォルダ `folder` の `modules/` を、出来合いの exe `base` の後ろに付けて
/// `out` に書く（`partial_compiler::standalone::bundle_folder`。`crates/arrow-standalone` のテストも使う）。エラーは表示する文字列。
pub fn bundle_folder(folder: &std::path::Path, base: &std::path::Path, out: &std::path::Path) -> Result<(), String> {
    partial_compiler::standalone::bundle_folder(folder, base, out)
}

/// `arrow --standalone-exe`（full_compile_plan.md 4-2）: 入口 `entry` から届く全モジュールをコンパイルし、出来合いの exe `base` の後ろに付けて
/// `out/<入口の名前>.exe` に書く（`partial_compiler::standalone::build_exe`。`crates/arrow-standalone` のテストも使う）。
/// 構文解析と検査は深いので、`arrow.exe` と同じ大きさのスタックのスレッドで走らせる。エラーは表示する文字列。
pub fn build_standalone_exe(entry: &std::path::Path, out: &std::path::Path, base: &std::path::Path) -> Result<(), String> {
    let (entry, out, base) = (entry.to_path_buf(), out.to_path_buf(), base.to_path_buf());
    on_build_thread(move || partial_compiler::standalone::build_exe(&entry, &out, &base))
}

/// `arrow --standalone` の `modules/` だけを `out` に作る（起動用 exe と付属 DLL は写さない）。`crates/` の付属の exe のテストが使う。
pub fn build_standalone_modules(entry: &std::path::Path, out: &std::path::Path) -> Result<(), String> {
    let (entry, out) = (entry.to_path_buf(), out.to_path_buf());
    on_build_thread(move || partial_compiler::standalone::build(&entry, &out, None))
}

fn on_build_thread(build: impl FnOnce() -> Result<(), String> + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new()
        .stack_size(INTERP_STACK_SIZE)
        .spawn(build)
        .map_err(|e| format!("Error: failed to spawn the build thread: {e}"))?
        .join()
        .map_err(|_| "Error: the build panicked".to_string())?
}

fn run_bundled_exe_inner() -> Result<i32, String> {
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program's own file: {e}"))?;
    let args = std::env::args_os()
        .skip(1)
        .enumerate()
        .map(|(i, a)| a.into_string().map_err(|a| format!("argument {} is not valid Unicode: {a:?}", i + 1)))
        .collect::<Result<Vec<_>, _>>()?;
    let Some(files) = bundle::read_from_file(&exe)? else {
        if args == ["--arrow-runtime-version"] {
            println!("{}", runtime_version().to_string_lossy());
            return Ok(0);
        }
        return Err(format!(
            "'{}' carries no program; make one with `arrow --bundle <folder made by --standalone> -o <program.exe>`",
            exe.display()
        ));
    };
    let modules = exe.with_file_name(partial_compiler::standalone::MODULES_DIR);
    import_fs::mount(&modules, files)?;
    let (entry, runtime) = partial_compiler::standalone::read_manifest(&modules).map_err(|e| {
        e.strip_prefix("Error: ").map(str::to_string).unwrap_or(e)
    })?;
    let have = runtime_version().to_string_lossy();
    if have != runtime {
        return Err(format!("this program's modules were built for '{runtime}', but it runs them with '{have}'; build it again"));
    }
    Ok(run_entry(&entry.to_string_lossy(), &args))
}

fn run_entry_on_thread(entry: &str, args: &[String]) -> i32 {
    #[cfg(feature = "prof")]
    prof::mark_start();
    diag_out::init();
    if !entry.ends_with(".arc") {
        eprintln!("Error: the entry must be a compiled module (.arc): {entry}");
        return 1;
    }
    let mut cli_args = CliArgs::new();
    let mut i = 0;
    while i < args.len() {
        // `arrow.exe` は `-` で始まらない引数を入口のファイルと読み、2 つ目からは捨てる。ここに入口は来ないので全部捨てる
        i = if args[i].starts_with("--") { take_user_param(args, i, &mut cli_args) } else { i + 1 };
    }
    let result = load_entry(entry, true).and_then(|e| run_program(e, cli_args));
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
/// （[`arc_format::OBJECT_LAYOUT`]）・ビルドの識別子（`build.rs` が作る `ARROW_BUILD_ID`。同じソースと設定から作れば同じ）。
/// `--standalone` は隣の付属 DLL がこの `arrow.exe` と同じかを照らしてから写し、この版を `standalone.json` に書く。起動用 exe は
/// 読み込んだ DLL の版と照らす（3-4）。
pub fn runtime_version() -> &'static std::ffi::CStr {
    static VERSION: std::sync::OnceLock<std::ffi::CString> = std::sync::OnceLock::new();
    VERSION.get_or_init(|| {
        let v = format!("{} layout {} build {}", env!("CARGO_PKG_VERSION"), arc_format::OBJECT_LAYOUT, env!("ARROW_BUILD_ID"));
        std::ffi::CString::new(v).expect("the version has no NUL")
    })
}

/// ファイルを読み込む。失敗したら stderr に出力して終了する。
fn read_file(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| {
        eprintln!("Error reading {path}: {e}");
        std::process::exit(1);
    })
}

/// `--compile-cs` モード: .NET DLL を読み込んで `.ars` スタブファイルを生成する。
///
/// `import[cs-dll]` / `import[cs-proc]` が内部的に生成する型情報と同一の内容を、
/// コーダーが参照できる `.ars` ファイルとして書き出す。
/// Python の `stubgen` に相当する明示的なスタブ生成コマンド。
///
/// ⚠ `editor` ビルドでは `parser::cs_assembly` ごと外れるので、このモードも落とす
/// （評価コア切り出し #1）。`editor` は「FFI を持たない解析ビルド」なので、
/// .NET アセンブリを読むコマンドは定義上存在しない。
#[cfg(not(feature = "editor"))]
fn compile_cs_stub(path: &str) {
    let dll_path = std::path::Path::new(path);

    let (_, stub_text) = match parser::cs_assembly::generate_cs_stub_text(dll_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };

    let ars_path = dll_path.with_extension("ars");
    if let Err(e) = std::fs::write(&ars_path, &stub_text) {
        eprintln!("Error writing stub '{}': {e}", ars_path.display());
        std::process::exit(1);
    }

    println!("Stub     : {}", ars_path.display());
}

/// `--gen-cs-exports` モード: マネージドの .NET DLL を読み、cs-dll の export（`[UnmanagedCallersOnly]` の中継関数）の
/// C# を書き出す（ffi_value_exchange_plan.md 5-1）。出力先の既定は DLL と同じディレクトリの `ArrowExports.g.cs`。
///
/// 使い方: `dotnet build` → `arrow --gen-cs-exports bin/.../X.dll -o ArrowExports.g.cs` → NativeAOT で
/// `dotnet publish`（`examples/interop/cs_interop_test/build_bridge.ps1`）。生成したクラスは `internal` なので、
/// 2 回目のビルドの DLL から作る型スタブには出ない。
#[cfg(not(feature = "editor"))]
fn gen_cs_exports(path: &str, out: Option<&str>) {
    let dll_path = std::path::Path::new(path);
    let text = match parser::cs_assembly::generate_cs_exports_text(dll_path) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("Error: {e}");
            std::process::exit(1);
        }
    };
    let out_path = match out {
        Some(o) => std::path::PathBuf::from(o),
        None => dll_path.with_file_name("ArrowExports.g.cs"),
    };
    if let Err(e) = std::fs::write(&out_path, &text) {
        eprintln!("Error writing '{}': {e}", out_path.display());
        std::process::exit(1);
    }
    println!("Exports  : {}", out_path.display());
}

/// `--compile` モード: ソースをパース・型検査して `.arc` と `.ars` を生成する。
fn compile_module(path: &str) {
    let source = read_file(path);
    let source_dir = std::path::Path::new(path).parent().map(|p| p.to_path_buf());
    let (stmts, annotations, written) =
        partial_compiler::standalone::analyze(&source, path, source_dir, None, None).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1);
        });

    let written = written.as_deref().unwrap_or(&stmts);
    match partial_compiler::compile(&source, written, &stmts, std::path::Path::new(path), &annotations) {
        Ok((tlc, tls)) => {
            println!("Compiled : {}", tlc.display());
            println!("Stub     : {}", tls.display());
        }
        Err(e) => {
            eprintln!("Compile error: {e}");
            std::process::exit(1);
        }
    }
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
        let args: Vec<String> = ["--zeta", "1", "--flag", "--alpha", "2", "--zeta", "3"].map(String::from).to_vec();
        let mut out = super::CliArgs::new();
        let mut i = 0;
        while i < args.len() {
            i = super::take_user_param(&args, i, &mut out);
        }
        let got: Vec<(&str, &str)> = out.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(got, [("zeta", "3"), ("flag", "true"), ("alpha", "2")]);
    }
}
