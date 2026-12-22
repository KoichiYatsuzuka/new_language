// analyze/recover.rs — 構文のエラーで止まったソースを、エラーの文を差し替えて読み直す。

use std::path::PathBuf;

use super::parse_with_modules;
use crate::ast::Stmt;
use crate::lexer::editor_tokens::tokenize_with_spans;
use crate::parser::Parser;

/// 立ち直りで読み直す回数の上限（[`recover_parse`]）。1 回で 1 行の段階を 1 つ進めるので、エラーが少なければ数回で済む。
const RECOVER_MAX_PASSES: usize = 48;

/// 構文のエラーで止まったソースを、**エラーの文の行を差し替えて読み直す**（open_bugs.md #68 の ①）。読めたらその構文解析器と AST。
///
/// 打っている途中（`let b = foo(a,`）のソースは常に構文のエラーを持つ。以前はそこで宣言・型・スコープを 1 つも返さず、拡張は
/// 直前に通ったテキストの結果（`lastGood`）を今のテキストに重ねていたので、行を足し引きした後はインレイヒント・意味の色・
/// ホバーが古い位置のまま別のコードに付いた（開いた時点でエラーがあれば何も出なかった）。
///
/// 差し替えは行ごとに 2 段: ① 字下げを保ったまま `pass`（次の行の方が深く字下げしてあれば `block:`。本体を生かす）、
/// ② 空行。どの行を進めるかは、いちばん内側の読みかけの文の先頭の行（`EditorIndex::failed_stmt`）から止まった行までのうち、
/// まだ空行でない最初の行。⚠ 行の数と、差し替えない行の文字の位置は変えない（位置は元のテキストのまま使える）。
/// ⚠ 閉じていない括弧（`foo(a,`）は字句解析が改行を無視するので、続く行は 1 つの文に飲み込まれる。止まった行はその先なので、
///   括弧を開いた文の行を差し替えれば、続く行は元の文として読める。
/// ⚠ CLI の構文解析は変えない（エラーは最初の 1 つで止まる）。ここはエディタだけ。
pub(super) fn recover_parse(
    source: &str,
    filename: &str,
    source_dir: &Option<PathBuf>,
    root: &PathBuf,
    failed: &Parser,
) -> Option<(Parser, Vec<Stmt>)> {
    let mut lines: Vec<String> = source.split('\n').map(str::to_string).collect();
    // 行ごとの段階（0: 元のまま・1: `pass` / `block:`・2: 空行）。
    let mut stage = vec![0u8; lines.len()];
    // (止まった行, 読みかけの文の先頭の行)
    let stopped = |index: &crate::parser::editor_index::EditorIndex| {
        index.parse_error_pos.map(|(line, _)| (line, index.failed_stmt.map(|(l, _)| l)))
    };
    let mut at = stopped(failed.editor_index());
    for _ in 0..RECOVER_MAX_PASSES {
        let (stop_line, stmt_line) = at?;
        let first = stmt_line.filter(|&l| l <= stop_line).unwrap_or(stop_line);
        let target = (first..=stop_line).find(|&l| stage.get(l - 1).is_some_and(|&s| s < 2))?;
        let i = target - 1;
        stage[i] += 1;
        let cr = if lines[i].ends_with('\r') { "\r" } else { "" };
        let indent: String = lines[i].chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        lines[i] = if stage[i] == 1 {
            let opens_body = next_code_indent(&lines, &stage, i).is_some_and(|n| n > indent.chars().count());
            format!("{indent}{}{cr}", if opens_body { "block:" } else { "pass" })
        } else {
            cr.to_string()
        };
        let patched = lines.join("\n");
        let (tokens, _) = tokenize_with_spans(&patched, filename);
        let (parser, parsed) = parse_with_modules(tokens, source_dir, root, false);
        if let Ok(stmts) = parsed {
            return Some((parser, stmts));
        }
        at = stopped(parser.editor_index());
    }
    None
}

/// 行 `i` より後ろで、最初のコードの行（空行・コメントだけの行・空行に差し替えた行を除く）の字下げの幅（[`recover_parse`]）。
fn next_code_indent(lines: &[String], stage: &[u8], i: usize) -> Option<usize> {
    lines.iter().zip(stage).skip(i + 1).find_map(|(line, &s)| {
        let body = line.trim();
        if s == 2 || body.is_empty() || body.starts_with('#') {
            return None;
        }
        Some(line.chars().take_while(|c| *c == ' ' || *c == '\t').count())
    })
}
