// repl.rs — persistent REPL mode (`--repl` flag)
//
// Reads code blocks from stdin. Blocks are terminated by a sentinel line
// ("##REPL_EXEC##") that the VS Code extension appends after the selection.
// The interpreter is kept alive between blocks so variables and definitions
// declared in one block are visible in the next.
//
// Last-statement expression display:
//   If the final statement in a block is a bare expression whose value is
//   not None, its repr is printed — mirroring Python / Jupyter behaviour.

use std::collections::HashSet;
use std::io::{self, BufRead};

use crate::ast::{SrcRange, Stmt};
use crate::interpreter::Interpreter;
use crate::lexer::Lexer;
use crate::meta_expand::LateMethod;
use crate::nested_templates::{class_like, method_instance_name};
use crate::parser::Parser;
use crate::template_imports::instance_decl_name;
use crate::template_subst::instance_of_entry_type;
use crate::token::Span;

const EXEC_SENTINEL: &str = "##REPL_EXEC##";

/// 対話式 REPL ループを起動する。
///
/// 標準入力からコードブロックを読み込み、センチネル行 (`##REPL_EXEC##`) を受信するたびに
/// そのブロックを実行する。インタープリタは呼び出し間で維持されるため、
/// あるブロックで宣言した変数や関数は次のブロックから参照できる。
pub fn run_repl() {
    eprintln!(
        "\x1b[32mArrow REPL\x1b[0m  — Ctrl+Enter in VS Code to run selection · Ctrl+D to exit"
    );

    let mut interp = Interpreter::new();
    // ⚠⚠ 展開器の状態はブロックをまたいで持ち続ける（D36・タスク 2-16）。実行時の具体化を
    //   廃止したので、ブロックを受け取ったら展開して具体化を置き、実行時は具体化済みの AST を読む。
    //   前のブロックで宣言したテンプレート・メタ関数も後のブロックから使える。
    let mut session = crate::meta_expand::Session::new();
    let node_ids = std::rc::Rc::new(std::cell::Cell::new(0));
    // #36/#33: 実行経路はバイトコード VM 一本（`--vm` もツリーウォークも無い）。
    // 解決情報はブロックごとに `run_block` が用意する
    // （`resolve_and_annotate` ＋ globals の積み増し。配線は #88 で 1 箇所に畳んだ）。
    let stdin = io::stdin();
    let mut pending: Vec<String> = Vec::new();
    // ⚠⚠ **実行し終えたブロックの AST を捨てない**（#36）。最上位 Chunk キャッシュ
    // （`Interpreter::vm_toplevel_chunks`）は **`Stmt` のアドレス**をキーにするので、
    // 解放するとアロケータが同じアドレスを再利用し、**別の文が前の文の Chunk を実行する**
    // （実際に `let xs = …` が `let total = …` の Chunk を引き当てた）。
    // `Vec` を move してもヒープ上の要素は動かないのでアドレスは保たれる。
    let mut kept_asts: Vec<Vec<Stmt>> = Vec::new();
    // 実行した最上位の文のコピー（型検査の環境をブロックをまたいで持ち越す・open_bugs.md #5）と、ブロックの番号（ファイル名）。
    let mut history = History::default();

    loop {
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => break, // EOF / Ctrl+D
            Ok(_) => {
                let trimmed = line.trim_end_matches(['\n', '\r']).to_string();
                if trimmed == EXEC_SENTINEL {
                    if !pending.is_empty() {
                        let code = pending.join("\n");
                        pending.clear();
                        kept_asts.extend(run_block(&mut interp, &mut session, &code, &node_ids, &mut history));
                    }
                } else {
                    pending.push(trimmed);
                }
            }
            Err(_) => break,
        }
    }
}

/// ブロックをまたいで持ち越す型検査の環境（open_bugs.md #5・2026-12-15 の利用者の決定「提案の通り」）。
///
/// 型検査は 1 つのプログラムしか見ないので、実行した最上位の文のコピーを新しいブロックの前に並べて検査する（前のブロックの変数・
/// 関数・クラスを知っている）。エラーは新しいブロックのものだけを出す: ブロックごとにファイル名（`<repl:N>`）を変え、位置で見分ける。
#[derive(Default)]
struct History {
    /// 実行し終えた最上位の文のコピー（実行時のエラーで止まった文とその後は入れない: その名前は束縛されていない）。
    stmts: Vec<Stmt>,
    /// 受け取ったブロックの数（ファイル名 `<repl:N>` の `N`）。
    blocks: usize,
}

/// 前のブロックの最上位の文が変数（`let` / `mut` / `const` / 組 / `static mut`）として束縛した名前（[`run_block`] がパーサに渡す）。
fn history_variables(stmts: &[Stmt]) -> Vec<String> {
    use crate::decl_names::DeclOrigin as D;
    let mut out = Vec::new();
    for s in stmts {
        crate::decl_names::each_declared_name(s, &mut |n, origin, _| {
            if matches!(origin, D::Let | D::Mut | D::TupleLet | D::TupleMut | D::Static) {
                out.push(n.to_string());
            }
        });
    }
    out
}

/// `stmts` から、`names`（後のブロックが定義し直した名前）の古い定義を外す（型検査の前置き）。
///
/// `from m import a, b` は、定義し直した名前だけを外す。以前は文ごと外したので、`a` を取り込み直すと `b` まで「定義されていない」に
/// なっていた（open_bugs.md の #100）。
fn drop_redeclared(stmts: &mut Vec<Stmt>, names: &HashSet<String>) {
    stmts.retain_mut(|stmt| {
        if let Stmt::FromImport { names: imported, .. } = stmt {
            let before = imported.len();
            imported.retain(|(orig, alias)| !names.contains(alias.as_ref().unwrap_or(orig)));
            return before == 0 || !imported.is_empty();
        }
        let mut hit = false;
        crate::decl_names::each_declared_name(stmt, &mut |n, _, _| hit |= names.contains(n));
        !hit
    });
}

/// 型検査した前のブロックの文 `checked` のうち、入口のファイルの型 `types`（このブロックが宣言し直すもの）を型引数に持つテンプレートの
/// 具体化の宣言。クラス・trait の本体は、そのメソッドだけ。具体化を持つ `import` 文は、文ごと。
fn stale_instances(checked: &[Stmt], types: &HashSet<String>) -> Vec<Stmt> {
    let mut out = Vec::new();
    for st in checked {
        if instance_decl_name(st).is_some_and(|n| instance_of_entry_type(n, types, true)) {
            out.push(st.clone());
        } else if class_like(st).is_some() {
            out.extend(with_methods(st, &|n| instance_of_entry_type(n, types, true)));
        } else if holds_stale(st, types) {
            out.push(st.clone());
        }
    }
    out
}

/// 取り込んだモジュールの本体に、入口のファイルの型 `types` を型引数に持つ具体化があるか。
fn holds_stale(import: &Stmt, types: &HashSet<String>) -> bool {
    let (Stmt::Import { body, .. } | Stmt::FromImport { body, .. }) = import else { return false };
    let stale = |n: &str| instance_of_entry_type(n, types, false);
    body.iter().any(|st| {
        instance_decl_name(st).is_some_and(stale)
            || class_like(st).is_some_and(|(_, body)| body.iter().filter_map(method_instance_name).any(stale))
            || holds_stale(st, types)
    })
}

/// クラス・trait の宣言 `st` の本体を、`keep` が残すテンプレートのメソッドの具体化だけにしたもの。1 つも無ければ `None`。
fn with_methods(st: &Stmt, keep: &dyn Fn(&str) -> bool) -> Option<Stmt> {
    let mut st = st.clone();
    let (Stmt::ClassDef { body, .. } | Stmt::TraitDef { body, .. } | Stmt::ProtocolDef { body, .. }) = &mut st else {
        unreachable!("the caller checks class_like")
    };
    body.retain(|m| method_instance_name(m).is_some_and(keep));
    (!body.is_empty()).then_some(st)
}

/// 最上位の文が定義する名前のうち、REPL で定義し直してよいもの（関数・クラス・trait・enum・import など）。実行時は上書きする。
/// 変数（`let` / `mut` / `const`）は入れない: 実行時も宣言し直しは `NameError: variable 'x' is already declared`
/// （`redeclaration_error`）なので、古い宣言を前置きに残して型検査でも同じエラーにする。
fn redefined_names(stmts: &[Stmt]) -> HashSet<String> {
    use crate::decl_names::DeclOrigin as D;
    let mut out = HashSet::new();
    for s in stmts {
        crate::decl_names::each_declared_name(s, &mut |n, origin, _| {
            if !matches!(origin, D::Let | D::Mut | D::TupleLet | D::TupleMut | D::Static) {
                out.insert(n.to_string());
            }
        });
    }
    out
}

/// `stmts` の最上位の、テンプレートの具体化（`f[int]`）の、元のソースの範囲。
fn instance_sources(stmts: &[Stmt]) -> impl Iterator<Item = &SrcRange> {
    stmts.iter().filter(|st| instance_decl_name(st).is_some()).filter_map(source_of)
}

/// 定義 `st` の、元のソースの範囲。
fn source_of(st: &Stmt) -> Option<&SrcRange> {
    match st {
        Stmt::FnDef { src, .. } | Stmt::GenDef { src, .. } | Stmt::ClassDef { src, .. } => src.as_ref(),
        _ => None,
    }
}

/// 位置 `span` が、ソースの範囲 `src` の中か（行で見る）。
fn covers(src: &SrcRange, span: &Span) -> bool {
    let tokens = &src.tokens[src.start..src.end];
    match (tokens.first(), tokens.last()) {
        (Some(a), Some(b)) => a.span.file == span.file && (a.span.line..=b.span.line).contains(&span.line),
        _ => false,
    }
}

/// 型検査した前のブロックの文 `checked` のクラス・trait のうち、`late` のメソッドを残しているもの。本体は、そのメソッドだけ。
fn late_classes(checked: &[Stmt], late: &[LateMethod]) -> Vec<Stmt> {
    let mut out = Vec::new();
    for st in checked {
        let Some((class, _)) = class_like(st) else { continue };
        let wanted: Vec<_> = late.iter().filter(|l| l.class == class).filter_map(|l| method_instance_name(&l.method)).collect();
        if !wanted.is_empty() {
            out.extend(with_methods(st, &|n| wanted.contains(&n)));
        }
    }
    out
}

/// `added`（[`late_classes`]）に `late` のメソッドがあるか。
fn holds(added: &[Stmt], late: &LateMethod) -> bool {
    let name = method_instance_name(&late.method);
    added.iter().filter_map(class_like).any(|(class, body)| class == late.class && body.iter().any(|m| method_instance_name(m) == name))
}

/// 単一のコードブロックを字句解析・構文解析・型検査・実行する。
///
/// 最後の文が式文であり、その評価結果が `None` 以外の場合は標準出力に repr を出力する。
/// パースエラー・静的なエラー（型検査）があれば実行せずに標準エラー出力に表示する。警告は表示して実行する。実行時エラーは
/// 標準エラー出力に（トレースバックつきで）表示してブロックの処理を中断する。
/// 戻り値は実行したブロックの AST（前のブロックのクラスに足したメソッドも）。**呼び出し側が保持し続けること**（上記の不変条件）。
fn run_block(
    interp: &mut Interpreter,
    session: &mut crate::meta_expand::Session,
    code: &str,
    node_ids: &std::rc::Rc<std::cell::Cell<u32>>,
    history: &mut History,
) -> Vec<Vec<Stmt>> {
    // ブロックごとのファイル名（エラーがどのブロックのものかを位置で見分ける・トレースバックが前のブロックの関数の行を正しく出す）
    history.blocks += 1;
    let file = format!("<repl:{}>", history.blocks);
    let tokens = Lexer::new(code, file.as_str()).tokenize();
    // import 文の探索の起点はカレントディレクトリ（open_bugs.md の #110。無いと C# のホスト・JS のモジュールを探せない）
    let mut parser = Parser::new(tokens, Some(".".into()));
    // ⚠ 式の番号（node-id）はブロックをまたいで続ける。関数は初めて呼ぶときにコンパイルするので、前のブロックの関数が後の
    //   ブロックの注釈表で引かれる。番号が 1 から振り直されると、別の式の注釈（「不変の経路」のフラグなど）を取り違えて、
    //   `let self` の複製が省かれるなど誤った結果になっていた（known_bugs.md #50）。
    parser.set_node_counter(std::rc::Rc::clone(node_ids));
    // 前のブロックの変数（`fs[i]()` を添字の呼び出しと読む・open_bugs.md #84。このブロックのトークンには宣言が無い）
    parser.add_known_variables(history_variables(&history.stmts));
    // 前のブロックで宣言・`import` したテンプレート（`Box[int].of(3)` を具体化と読む・open_bugs.md の #81）
    parser.add_known_templates(&history.stmts);
    let stmts = match parser.parse_program() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("ParseError: {e}");
            return Vec::new();
        }
    };
    if stmts.is_empty() {
        return Vec::new();
    }
    // メタ関数の展開と、テンプレートの具体化（D36・タスク 2-16）。実行する前に済ませる。
    let crate::meta_expand::Block { stmts, late } = match session.expand_block(stmts, parser.node_counter(), parser.known_traits(), &history.stmts) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("{e}");
            return Vec::new();
        }
    };
    if stmts.is_empty() {
        return Vec::new();
    }
    // Register source text so tracebacks show context lines.
    interp.add_source_text(&file, code);
    interp.forget_instance_lookups();

    // ── 型検査（open_bugs.md #5）──
    // 前のブロックで実行した文のコピーを前に並べて検査する（前のブロックの名前を知っている）。このブロックが定義し直す関数・
    // クラスなどの古い定義は外す（REPL では定義し直してよい・実行時も上書きする）。⚠ 外した定義を読む前のブロックの文の
    // エラーは、このブロックのエラーとしては出さない（下のファイル名で見分ける）。
    let redeclared = redefined_names(&stmts);
    let mut combined: Vec<Stmt> = history.stmts.clone();
    drop_redeclared(&mut combined, &redeclared);
    // 前のブロックのクラスに足す、テンプレートのメソッドの具体化（open_bugs.md #36）
    crate::meta_expand::add_late(&mut combined, &late);
    let prefix_len = combined.len();
    // 依存型の構文は検査で、テンプレートのメソッドと入れ子のテンプレートの宣言は名前の解決で消える（実行するのは消した形）。履歴には
    // 消す前の形を残す（後のブロックの検査が `<| |>` を見る・後のブロックがそのテンプレートを具体化する）
    let keep_surface = crate::dep_syntax::seen() || stmts.iter().any(crate::nested_templates::any_in);
    let mut surface = keep_surface.then(|| stmts.clone());
    combined.extend(stmts);
    // 前のブロックで取り込んだモジュールのクラスの具体化は、置き直した `import` 文の本体にある
    crate::meta_expand::share_methods(&mut combined);
    let (errors, warnings, annotations) = crate::type_check::TypeChecker::check_and_lower(&mut combined);
    let mut stmts = combined.split_off(prefix_len);
    // このブロックの診断か: このブロックのファイル、位置の無いもの、ブロック以外のファイル（このブロックが import した
    // モジュール。前のブロックが import したモジュールはエラーが無かった〔あれば実行していない〕ので出ない）
    // このブロックが作った、前のブロックのテンプレートの具体化のエラーも出す（位置はテンプレートを書いたブロック・open_bugs.md #190）
    let made: Vec<_> = instance_sources(&stmts).chain(late.iter().filter_map(|l| source_of(&l.method))).cloned().collect();
    let in_block = |span: Option<&crate::token::Span>| match span {
        None => true,
        Some(s) => s.line == 0 || *s.file == *file || !s.file.starts_with("<repl:") || made.iter().any(|src| covers(src, s)),
    };
    for w in warnings.iter().filter(|w| in_block(w.span.as_ref())) {
        eprintln!("{w}");
    }
    let errors: Vec<_> = errors.into_iter().filter(|e| in_block(e.span.as_ref())).collect();
    if !errors.is_empty() {
        for e in &errors {
            eprintln!("{e}");
        }
        return Vec::new();
    }

    // #36: ブロックごとに本番と同じ解決情報を用意する（`run_program` の 3 点）。
    //
    // ⚠ **グローバル名は積み増す**（`extend_`）。前のブロックで宣言した名前も
    // 「`scopes[0]` を指す」と判断できないと、後のブロックの代入が VM に載らない。
    // ⚠ **注釈はブロックごとに差し替える**。前のブロックの文のコピーも検査したので、前のブロックの関数を後で初めて呼んでも
    //   注釈が載っている（同じ node-id・同じコード）。宣言し直して外した古い関数の注釈は載らないだけで、別のノードは見ない。
    // ⚠ 型検査 → 解決の順（`resolve_and_annotate` と同じ）。
    session.keep_block();
    // 前のブロックのクラスに足すメソッドのうち、型検査が残した（使う）もの。クラスの宣言の形にして、ブロックの文より先に足す
    let mut added = late_classes(&combined, &late);
    // このブロックが宣言し直す型の、前のブロックの具体化。宣言し直した直後に定義し直す
    let mut stale = stale_instances(&combined, &redeclared);
    drop(combined);
    if let Some(s) = &mut surface {
        crate::meta_expand::drop_unused(s, &stmts);
    }
    crate::interpreter::resolver::resolve_program(&mut added);
    crate::interpreter::resolver::resolve_program(&mut stale);
    crate::interpreter::resolver::resolve_program(&mut stmts);
    let mut globals = crate::interpreter::resolver::toplevel_declared_globals(&stmts);
    globals.extend(crate::interpreter::resolver::toplevel_declared_globals(&added));
    interp.wire_resolution(annotations, globals, crate::interpreter::GlobalsMode::Extend);
    if let Err(e) = interp.define_late_methods(&added) {
        eprintln!("{}", interp.uncaught_error_report(e));
        return vec![added, stale];
    }
    let late: Vec<_> = late.into_iter().filter(|l| holds(&added, l)).collect();
    crate::meta_expand::add_late(&mut history.stmts, &late);

    let last = stmts.len() - 1;
    let mut executed = stmts.len();
    // このブロックで定義した関数。同じブロックの中の同じ名前の `fn` は多重定義、前のブロックのものは定義し直し（型検査と同じ・
    // `redefined_names`）
    let mut defined = HashSet::new();
    for (i, stmt) in stmts.iter().enumerate() {
        interp.forget_error_site();
        if let Stmt::FnDef { name, .. } = stmt {
            if defined.insert(name.as_str()) {
                interp.forget_repl_fn(name);
            }
        }
        match interp.exec_repl_stmt(stmt, i == last) {
            Ok(out) => {
                if let Some(out) = out {
                    println!("{out}");
                }
                let retyped = redefined_names(std::slice::from_ref(stmt));
                if let Err(e) = interp.redefine_instances_of(&retyped, &stale, &stmts[..i]) {
                    eprintln!("{}", interp.uncaught_error_report(e));
                    executed = i + 1;
                    break;
                }
            }
            Err(e) => {
                eprintln!("{}", interp.uncaught_error_report(e));
                executed = i;
                break; // stop the block on first error（AST は返して保持させる）
            }
        }
    }
    // 実行した文を型検査の前置きに足す（止まった文とその後は束縛していないので入れない）。定義し直した名前の古い定義は外す
    let done = &stmts[..executed];
    let redeclared = redefined_names(done);
    drop_redeclared(&mut history.stmts, &redeclared);
    match &surface {
        // 名前の解決が足した関数（既定値・trait の関数）は、消す前の形には無い
        Some(s) => {
            let n = done.iter().filter(|st| !matches!(st, Stmt::FnDef { name, .. } if name.contains('$'))).count();
            history.stmts.extend(s[..n].iter().cloned());
        }
        None => history.stmts.extend(done.iter().cloned()),
    }
    crate::meta_expand::share_methods(&mut history.stmts);
    vec![added, stale, stmts]
}
