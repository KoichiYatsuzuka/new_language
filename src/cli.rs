//! `arrow.exe` だけが使う入口: コマンドラインの読み取り・ソースを走らせる形にする処理（[`prepare`]）・`--compile` などのコマンド・REPL の起動。
//!
//! feature `vm` のときだけ入る。単独で動くプログラムの中身（`crates/arrow-core`・full_compile_plan.md 6-3）は、ビルドのときに作った写しを
//! 走らせる（`run_program`）ので、ここを使わない。
mod about;
mod build_args;

use crate::build_target::Target;
use crate::target_parts::TargetParts;
use crate::interpreter;
use crate::lexer::Lexer;
use crate::parser::{self, Parser};
#[cfg(feature = "prof")]
use crate::prof;
#[cfg(feature = "tw_stats")]
use crate::syntax_cov;
use crate::{cb_count, cpp_header, dep_syntax, diag_out, meta_expand, obj_census, partial_compiler, readonly_fns, repl, type_check};
use build_args::{BuildArgs, Command};
use std::path::Path;
use crate::{load_entry, run_program, take_user_param, CliArgs, Entry, Prepared, INTERP_STACK_SIZE};

/// インタープリタの実行モードを表す列挙型。
///
/// `parse_args()` が返す値として使われ、`main()` がモードに応じた処理へ分岐する。
enum Mode {
    /// 通常実行モード: ソースファイルをパースして実行する。第2要素はユーザー定義CLIパラメータ。
    Run(String, CliArgs),
    /// ファイルを作るモード（`--compile`・`--standalone` など・[`build`]）。
    Build(&'static Command, BuildArgs),
    /// 表示だけのモード（`--version`・`--help`・[`about`]）。中身は表示する文。
    Show(String),
    /// 標準入力モード: stdin からソースを読み込んで実行する。
    Stdin,
    /// REPL モード: stdin からブロックを受け取り、インタープリタを維持しながら実行する。
    Repl,
}

/// コマンドライン引数を解析して実行モードを返す。エラーは表示する文字列。
///
/// モードの優先順位:
/// 1. ファイルを作るコマンド（`--compile <path>` など・`build_args`）→ `Mode::Build`。ほかの引数より前に書く
/// 2. ファイルより前の `--version`・`--help`（`-V`・`-h`）→ `Mode::Show`。ほかの引数があればエラー。ファイルの後ろに書いたものは利用者の引数
/// 3. `-src <path>` → `Mode::Run`
/// 4. `--repl` → `Mode::Repl`。ファイルや利用者の引数と一緒ならエラー
/// 5. `-` で始まらない最初の引数 → `Mode::Run`
/// 6. 引数なし → `Mode::Stdin`
///
/// `Mode::Run` には `--key value` 形式で渡されたユーザー定義パラメータも含まれる。
/// 値のないフラグ (`--flag`) は値 `"true"` として記録される。
///
/// どれでもない引数（`-x`・2 つ目のファイル・ファイルの無い `--key`）は、捨てずにエラーにする（2026-12-28 からの open_bugs.md #25）。
fn parse_args(args: &[String]) -> Result<Mode, String> {
    let unknown = |why: String| format!("Error: {why}\nusage: {}   (see arrow --help)", about::RUN_USAGE);
    let no_file = |name: &str| unknown(format!("unknown argument '{name}' (an argument for the program goes after its file)"));
    let mut i = 0;
    let mut file_path: Option<String> = None;
    let mut cli_params = CliArgs::new();
    // ファイルより前に書いた利用者の引数の 1 つ目。ファイルが無ければ渡す相手が無い（`--standalon a.ar -o out` のような書き間違い）
    let mut before_file: Option<&str> = None;
    let mut repl = false;

    while let Some(arg) = args.get(i).map(String::as_str) {
        if let Some(command) = Command::named(arg) {
            if file_path.is_some() || !cli_params.is_empty() || repl {
                return Err(format!("Error: write '{arg}' before the other arguments"));
            }
            return Ok(Mode::Build(command, command.read(&args[i + 1..])?));
        }
        if let Some(text) = about::text_for(arg).filter(|_| file_path.is_none()) {
            if args.len() > 1 {
                return Err(format!("Error: write '{arg}' alone (an argument for the program goes after its file: arrow <file.ar> {arg})"));
            }
            return Ok(Mode::Show(text));
        }
        i = match arg {
            "-src" if file_path.is_none() => {
                file_path = Some(args.get(i + 1).ok_or("Error: -src requires a file path")?.clone());
                i + 2
            }
            "--repl" => {
                repl = true;
                i + 1
            }
            // `x assume Sorted` の場所で述語を走らせて確かめる（dependent_types_plan.md の D-12。環境変数 `AR_CHECK_ASSUME` と同じ）
            "--check-assume" => {
                dep_syntax::check_assumes();
                i + 1
            }
            _ if file_path.is_none() && !arg.starts_with('-') => {
                file_path = Some(arg.to_string());
                i + 1
            }
            _ => {
                if file_path.is_none() {
                    before_file.get_or_insert(arg);
                }
                take_user_param(args, i, &mut cli_params).map_err(|e| match (&file_path, before_file) {
                    (None, Some(name)) => no_file(name),
                    _ => unknown(e),
                })?
            }
        };
    }

    if repl {
        if file_path.is_some() || !cli_params.is_empty() {
            return Err("Error: '--repl' takes no program and no arguments for one".to_string());
        }
        return Ok(Mode::Repl);
    }
    match (file_path, before_file) {
        (Some(path), _) => Ok(Mode::Run(path, cli_params)),
        (None, Some(name)) => Err(no_file(name)),
        (None, None) => Ok(Mode::Stdin),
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

/// 静的なエラーが 1 つでもあれば、診断を出して `Err`（表の形の文面）を返す。
fn stop_on_static_errors(errors: &[type_check::StaticTypeError]) -> Result<(), String> {
    for e in errors {
        diag_out::static_diag("static", e.kind.name(), e.span.as_ref(), &e.detail_str());
    }
    if errors.is_empty() {
        return Ok(());
    }
    Err(format_static_errors(errors))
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

/// 入口のソースを構文解析・展開・型検査する。走らせずに終わる診断（`AR_CHECK_ONLY` など）なら `None`。警告はここで出す。
pub(super) fn prepare(entry: &Entry) -> Result<Option<Prepared>, String> {
    let source = entry.source.as_deref().expect("only a program that runs from its image has no source");
    let filename = entry.filename.as_str();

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
    // メタ関数の本体は、展開の前に検査する（呼ばれないメタ関数も見る・metafn_env_plan.md 2-2）。
    stop_on_static_errors(&meta_expand::check_bodies(&stmts))?;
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
    stop_on_static_errors(&type_errors)?;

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
        #[cfg(feature = "native")]
        crate::interpreter::forget_definitions();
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
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_args(&args).unwrap_or_else(|e| fail(&e)) {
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
                source: Some(buf),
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

        Mode::Build(command, args) => build(command, &args).unwrap_or_else(|e| fail(&e)),

        Mode::Show(text) => about::show(&text),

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

/// エラーを表示して、終了コード 1 で終わる。
fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(1);
}

/// ファイルを作るコマンドを走らせる。エラーは表示する文字列。
fn build(command: &Command, args: &BuildArgs) -> Result<(), String> {
    use partial_compiler::standalone;
    let input = Path::new(&args.input);
    let out = || Path::new(args.out.as_deref().expect("`build_args` needs `-o` for this command"));
    let target = args.target.unwrap_or(Target::HOST);
    let parts = || TargetParts::find(target);
    match command.flag {
        "--compile" => compile_module(&args.input, target),
        // 部品（起動用 exe と付属 DLL・静的ライブラリ・出来合いの exe）は、コンパイルする前に確かめる（無い・古いならすぐ止める）
        "--standalone" => standalone::build(input, out(), Some(&parts()?.runtime_files()?), target),
        "--standalone-exe" => standalone::build_exe(input, out(), &parts()?.static_lib()?, target),
        "--bundle" => {
            let target = standalone::folder_target(input, args.target)?;
            standalone::bundle_folder(input, &TargetParts::find(target)?.base_exe()?, out())?;
            standalone::report_program(out(), target);
            Ok(())
        }
        "--gen-cs-exports" => gen_cs_exports(input, args.out.as_deref().map(Path::new)),
        "--compile-cs" => compile_cs_stub(input),
        other => unreachable!("`build_args` has the command {other}, but nothing runs it"),
    }
}

/// `arrow --bundle`（full_compile_plan.md 4-1）: `--standalone` のフォルダ `folder` の `modules/` を、出来合いの exe `base` の後ろに付けて
/// `out` に書く（`partial_compiler::standalone::bundle_folder`。`crates/arrow-standalone` のテストも使う）。エラーは表示する文字列。
pub fn bundle_folder(folder: &std::path::Path, base: &std::path::Path, out: &std::path::Path) -> Result<(), String> {
    partial_compiler::standalone::bundle_folder(folder, base, out)
}

/// `arrow --standalone-exe`（full_compile_plan.md 4-2・6-7）: 入口 `entry` から届く全モジュールをコンパイルし、実行時の静的ライブラリ `lib` と
/// 直接リンクして `out/<入口の名前>.exe` に書く（`partial_compiler::standalone::build_exe`。`crates/arrow-standalone` のテストも使う）。
/// 構文解析と検査は深いので、`arrow.exe` と同じ大きさのスタックのスレッドで走らせる。エラーは表示する文字列。
pub fn build_standalone_exe(entry: &std::path::Path, out: &std::path::Path, lib: &std::path::Path) -> Result<(), String> {
    let (entry, out, lib) = (entry.to_path_buf(), out.to_path_buf(), lib.to_path_buf());
    on_build_thread(move || partial_compiler::standalone::build_exe(&entry, &out, &lib, Target::HOST))
}

/// `arrow --standalone` の `modules/` だけを `out` に作る（起動用 exe と付属 DLL は写さない）。`crates/` の付属の exe のテストが使う。
pub fn build_standalone_modules(entry: &std::path::Path, out: &std::path::Path) -> Result<(), String> {
    let (entry, out) = (entry.to_path_buf(), out.to_path_buf());
    on_build_thread(move || partial_compiler::standalone::build(&entry, &out, None, Target::HOST))
}

fn on_build_thread(build: impl FnOnce() -> Result<(), String> + Send + 'static) -> Result<(), String> {
    std::thread::Builder::new()
        .stack_size(INTERP_STACK_SIZE)
        .spawn(build)
        .map_err(|e| format!("Error: failed to spawn the build thread: {e}"))?
        .join()
        .map_err(|_| "Error: the build panicked".to_string())?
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
fn compile_cs_stub(dll: &Path) -> Result<(), String> {
    let (_, stub_text) = parser::cs_assembly::generate_cs_stub_text(dll).map_err(|e| format!("Error: {e}"))?;
    let ars_path = dll.with_extension("ars");
    std::fs::write(&ars_path, &stub_text).map_err(|e| format!("Error writing stub '{}': {e}", ars_path.display()))?;
    println!("Stub     : {}", ars_path.display());
    Ok(())
}

#[cfg(feature = "editor")]
fn compile_cs_stub(_: &Path) -> Result<(), String> {
    Err("Error: --compile-cs is not available in the editor build".to_string())
}

/// `--gen-cs-exports` モード: マネージドの .NET DLL を読み、cs-dll の export（`[UnmanagedCallersOnly]` の中継関数）の
/// C# を書き出す（ffi_value_exchange_plan.md 5-1）。出力先の既定は DLL と同じディレクトリの `ArrowExports.g.cs`。
///
/// 使い方: `dotnet build` → `arrow --gen-cs-exports bin/.../X.dll -o ArrowExports.g.cs` → NativeAOT で
/// `dotnet publish`（`examples/interop/cs_interop_test/build_bridge.ps1`）。生成したクラスは `internal` なので、
/// 2 回目のビルドの DLL から作る型スタブには出ない。
#[cfg(not(feature = "editor"))]
fn gen_cs_exports(dll: &Path, out: Option<&Path>) -> Result<(), String> {
    let text = parser::cs_assembly::generate_cs_exports_text(dll).map_err(|e| format!("Error: {e}"))?;
    let out = out.map_or_else(|| dll.with_file_name("ArrowExports.g.cs"), Path::to_path_buf);
    std::fs::write(&out, &text).map_err(|e| format!("Error writing '{}': {e}", out.display()))?;
    println!("Exports  : {}", out.display());
    Ok(())
}

#[cfg(feature = "editor")]
fn gen_cs_exports(_: &Path, _: Option<&Path>) -> Result<(), String> {
    Err("Error: --gen-cs-exports is not available in the editor build".to_string())
}

/// `--compile` モード: ソースをパース・型検査して、`target` 向けの機械語を持つ `.arc` と `.ars` を生成する。
fn compile_module(path: &str, target: Target) -> Result<(), String> {
    cpp_header::build_for(target.os);
    // IR だけを書く診断（`scripts/platforms/target_ir.py`）は、部品が無い相手のものも書ける
    let ir_only = std::env::var("AR_DUMP_LL_ONLY").is_ok_and(|v| !v.is_empty());
    if target != Target::HOST && !ir_only {
        TargetParts::find(target)?;
    }
    let source = std::fs::read_to_string(path).map_err(|e| format!("Error reading {path}: {e}"))?;
    let source_dir = Path::new(path).parent().map(Path::to_path_buf);
    let (stmts, annotations, written) = partial_compiler::standalone::analyze(&source, path, source_dir, None, None)?;
    let written = written.as_deref().unwrap_or(&stmts);
    let (arc, stub) = partial_compiler::compile(&source, written, &stmts, Path::new(path), &annotations, target)
        .map_err(|e| format!("Compile error: {e}"))?;
    println!("Compiled : {}", arc.display());
    println!("Stub     : {}", stub.display());
    Ok(())
}
