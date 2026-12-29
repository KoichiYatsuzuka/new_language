// analyze/diagnostics.rs — 診断（import・展開・型検査のエラーと警告）を JSON にする。

use std::collections::HashSet;

use serde_json::{json, Value};

use super::{span_json, strip_ansi, Utf16Cols};
use crate::ast::Stmt;
use crate::token::Span;
use crate::type_check::{StaticTypeError, StaticTypeWarning};

/// 診断の深刻度。VS Code の `DiagnosticSeverity` に対応する。
const SEVERITY_ERROR: u8 = 0;

const SEVERITY_WARNING: u8 = 1;

/// 読めなかった `import`（`ImportOrigin::unresolved`・`Parser::try_import`）があるか（D5・タスク 5-0）。
pub(super) fn has_unloaded_import(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| {
        matches!(s, Stmt::Import { origin, .. } | Stmt::FromImport { origin, .. } if origin.unresolved)
    })
}

/// 展開の失敗の文面から、**このファイルの中で**展開を始めた位置（行・列）を拾う（D5・タスク 5-0）。
///
/// 展開器は失敗に「どのメタ関数をどこで展開していたか」を添える（`while expanding 'f' at <位置>`・
/// 外側から順）。最初の 1 行が、このファイルの文（配置呼び出し・装飾子）の位置。展開を始める前に止めたエラーは、代わりに `at <位置>` の
/// 行を持つ。位置は `ファイル:行:列`（ファイル名つき）か `line 行, col 列` の形。拾えなければ `None`（ファイル全体）。
fn meta_error_pos(message: &str, filename: &str) -> Option<(usize, usize)> {
    let own = format!("  at {filename}:");
    let line = message.lines().find(|l| l.trim_start().starts_with("while expanding '") || l.starts_with(&own))?;
    let at = &line[line.rfind(" at ")? + 4..];
    let at = at.trim();
    if let Some(rest) = at.strip_prefix("line ") {
        let (l, c) = rest.split_once(", col ")?;
        return Some((l.trim().parse().ok()?, c.trim().parse().ok()?));
    }
    let (head, col) = at.rsplit_once(':')?;
    let (_, line_no) = head.rsplit_once(':')?;
    Some((line_no.trim().parse().ok()?, col.trim().parse().ok()?))
}

fn diag_json(
    cols: &Utf16Cols,
    span: Option<&Span>,
    severity: u8,
    message: String,
    source: &str,
) -> Value {
    json!({
        "severity": severity,
        "message": message,
        "source": source,
        "at": span.map(|s| span_json(cols, s)).unwrap_or(Value::Null),
    })
}

/// このドキュメント（`filename`）の import 文ごとに、その文の位置と、その文から（入れ子の import を含めて）
/// たどり着くモジュールのファイルの集まり（known_bugs.md の #21）。順序はドキュメントの順。
///
/// ファイルはモジュールの本体の文の位置（`Stmt::position`）から取る。同じモジュールは型検査が 1 回だけ
/// 検査する（最初にたどり着く import で検査する）ので、エラーは最初に見つかった import 文に付ける。
fn import_reach(stmts: &[Stmt], filename: &str) -> Vec<(Span, HashSet<String>)> {
    fn collect(body: &[Stmt], out: &mut HashSet<String>) {
        for st in body {
            if let Some(p) = st.position() {
                out.insert(p.file.to_string());
            }
            if let Stmt::Import { body, .. } | Stmt::FromImport { body, .. } = st {
                collect(body, out);
            }
        }
    }
    let mut reach = Vec::new();
    for st in stmts {
        if let Stmt::Import { body, origin, .. } | Stmt::FromImport { body, origin, .. } = st {
            if &*origin.span.file != filename {
                continue;
            }
            let mut files = HashSet::new();
            collect(body, &mut files);
            files.remove(filename);
            reach.push((origin.span.clone(), files));
        }
    }
    reach
}

/// 読み込めなかった import（`EditorIndex::import_errors`）。CLI はここで構文解析を止める（`ParseError`）。
pub(super) fn import_errors(
    cols: &Utf16Cols,
    filename: &str,
    failed: &[((usize, usize), String)],
) -> Vec<Value> {
    failed
        .iter()
        .map(|((line, col), message)| {
            let at = (*line != 0).then(|| Span { file: std::sync::Arc::from(filename), line: *line, col: *col });
            diag_json(cols, at.as_ref(), SEVERITY_ERROR, strip_ansi(message), "ParseError")
        })
        .collect()
}

/// 展開（メタ関数・単相化）の失敗。
pub(super) fn meta_error(cols: &Utf16Cols, filename: &str, error: &str) -> Value {
    let message = strip_ansi(error);
    let at = meta_error_pos(&message, filename).map(|(line, col)| Span { file: std::sync::Arc::from(filename), line, col });
    diag_json(cols, at.as_ref(), SEVERITY_ERROR, message, "MetaError")
}

/// 型検査のエラーと警告。
pub(super) fn type_errors(
    cols: &Utf16Cols,
    filename: &str,
    stmts: &[Stmt],
    errors: &[StaticTypeError],
    warnings: &[StaticTypeWarning],
) -> Vec<Value> {
    let mut diagnostics: Vec<Value> = Vec::with_capacity(errors.len() + warnings.len());
    // ⚠ このドキュメントの位置のエラーだけを出す。import 先のモジュールの中のエラー（位置がそのファイル）を
    //   ここに出すと、このドキュメントの同じ行・列に波線が付く。
    let here = |span: Option<&Span>| span.is_none_or(|s| &*s.file == filename);
    for e in errors.iter().filter(|e| here(e.span.as_ref())) {
        diagnostics.push(diag_json(
            cols,
            e.span.as_ref(),
            SEVERITY_ERROR,
            strip_ansi(&e.detail_str()),
            e.error_type_str(),
        ));
    }
    // ⚠⚠ **import 先のモジュールの中のエラー**は、そのモジュールへたどり着く**このドキュメントの import 文**に
    //    付ける（known_bugs.md の #21・CLI はモジュールのファイルの位置で全部を挙げる）。位置をそのまま使うと
    //    このドキュメントの同じ行・列に波線が付くので、import 文を指し、文面にモジュールの位置を書く。
    //    `imported` に元の位置を持たせる（`compare_wasm_frontend` が CLI のモジュールのエラーと照らす）。
    let imports = import_reach(stmts, filename);
    for e in errors.iter().filter(|e| !here(e.span.as_ref())) {
        let Some(span) = e.span.as_ref() else { continue }; // 位置の無いエラーは上で出している
        let at = imports.iter().find(|(_, files)| files.contains(&*span.file)).map(|(at, _)| at);
        let message = format!(
            "in imported module {}:{}:{}: {}",
            span.file,
            span.line,
            span.col,
            strip_ansi(&e.detail_str())
        );
        // ⚠ たどり着く import 文が見つからないエラーも捨てない（ドキュメントの先頭に出す）。
        let mut d = diag_json(cols, at, SEVERITY_ERROR, message, e.error_type_str());
        d["imported"] = json!({ "file": &*span.file, "line": span.line, "col": span.col });
        diagnostics.push(d);
    }
    for w in warnings.iter().filter(|w| here(w.span.as_ref())) {
        diagnostics.push(diag_json(
            cols,
            w.span.as_ref(),
            SEVERITY_WARNING,
            strip_ansi(&w.detail_str()),
            "TypeWarning",
        ));
    }
    diagnostics
}
