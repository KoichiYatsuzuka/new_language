// analyze/tables.rs — 構文解析器の宣言表と型検査器の記録を、拡張へ渡す表（JSON）にする。

use std::collections::HashMap;

use serde_json::{json, Value};

use super::members::def_json;
use super::{pos_json, Utf16Cols};
use crate::lexer::editor_tokens::EditorTokenSpan;
use crate::parser::editor_index::EditorIndex;
use crate::type_check::annotations::AstAnnotations;
use crate::token::{Spanned, Token};
use crate::type_check::NameUse;

/// トークンの範囲（コメントを含む）。
pub(super) fn tokens_json(cols: &Utf16Cols, token_spans: &[EditorTokenSpan]) -> Vec<Value> {
    token_spans
        .iter()
        .map(|t| {
            let (sl, sc) = cols.to_vscode(t.start.0, t.start.1);
            let (el, ec) = cols.to_vscode(t.end.0, t.end.1);
            json!({
                "kind": t.kind.as_str(),
                "line": sl, "col": sc,
                "endLine": el, "endCol": ec,
            })
        })
        .collect()
}

/// メタ関数の定義の範囲（最初の行と、本体の終わりの行・0 始まり）。拡張が、メタ関数の中でだけ使える名前と予約語を出すのに使う
/// （metafn_env_plan.md 7-2）。
///
/// 構文のエラーがあっても出せるように、AST ではなく字句から取る。終わりは、次の文の手前まで（後ろの空行を含む）。
pub(super) fn meta_fns_json(cols: &Utf16Cols, tokens: &[Spanned]) -> Vec<Value> {
    let is = |i: usize, t: Token| tokens.get(i).is_some_and(|s| s.token == t);
    let old = |i: usize| is(i, Token::ExprConst) && (is(i + 1, Token::Fn) || is(i + 1, Token::Bang) && is(i + 2, Token::Fn));
    let mut out = Vec::new();
    for (i, head) in tokens.iter().enumerate().filter(|(i, _)| old(*i) || crate::parser::meta_def_at(tokens, *i)) {
        let mut depth = 0usize;
        let mut rest = tokens[i..].iter().skip_while(|s| s.token != Token::Newline).skip(1);
        let next = rest.find(|s| {
            match s.token {
                Token::Indent => depth += 1,
                Token::Dedent => depth = depth.saturating_sub(1),
                _ => {}
            }
            depth == 0 && !matches!(s.token, Token::Indent | Token::Dedent | Token::Newline)
        });
        // 本体の終わりがファイルの終わりなら、終わりの行は無い（`-1`）
        let end = next.filter(|s| s.token != Token::Eof).map_or(-1, |s| s.span.line as i64 - 2);
        out.push(json!({ "start": pos_json(cols, head.span.line, head.span.col), "endLine": end }));
    }
    out
}

/// 宣言表。`bound` は宣言の添字 → 束縛した型（[`bound_types`]）。
pub(super) fn symbols_json(cols: &Utf16Cols, index: &EditorIndex, bound: &HashMap<usize, String>) -> Vec<Value> {
    index
        .decls
        .iter()
        .enumerate()
        .filter(|(_, d)| d.pos.0 != 0)
        .map(|(i, d)| {
            // 型注釈が無い宣言の型。型検査器が**束縛した瞬間に記録した型**を使う（`bound_types`）。
            // 初期化式の型ではなく変数の型そのものなので、リテラル・`if` 式・`mustbe` などの
            // 初期化式の種類にも、初期化式の無い束縛（ループ変数・`except as`）にも左右されない。
            let inferred = bound.get(&i).filter(|t| t.as_str() != "unknown");
            json!({
                "name": d.name,
                "kind": d.kind.as_str(),
                "at": pos_json(cols, d.pos.0, d.pos.1),
                "mutability": d.mutability,
                "typeAnn": d.type_ann,
                "inferred": inferred,
                "signature": d.signature,
                // メタ関数（装飾子に書ける）。パーサはメタ関数のシグネチャだけをこの語で始める
                "metafn": d.signature.as_deref().is_some_and(|s| ["meta ", "pre ", "exprconst "].iter().any(|w| s.starts_with(w))),
                "doc": d.doc,
                "access": d.access,
                "container": d.container,
                "bases": d.bases,
                "scope": d.scope,
                "bodyScope": d.body_scope,
                // 定義が `at` 以外（import 先のファイル）にある宣言だけ（VSIX_update_plan.md 4-4）。
                "def": def_json(d.def.as_ref()),
                // import で束縛した名前（`at` は import 文）。拡張は `def` が無くても `at` へ飛ばない。
                "imported": d.imported,
            })
        })
        .collect()
}

/// スコープ木。
pub(super) fn scopes_json(index: &EditorIndex) -> Vec<Value> {
    index
        .scopes
        .iter()
        .map(|s| {
            json!({
                "parent": s.parent.map(|p| p as i64).unwrap_or(-1),
                "startLine": (s.start_line as i64) - 1,
                // 開いたまま終わったスコープ（構文エラー時）はファイル末尾まで有効とみなす。
                "endLine": if s.end_line == usize::MAX { -1i64 } else { (s.end_line as i64) - 1 },
            })
        })
        .collect()
}

/// 式の推論型。
///
/// `node_spans`（パーサが控えた node-id → 位置）と `AstAnnotations`（型検査器が
/// 焼いた node-id → 推論型）の突き合わせ。両者を繋ぐのがこの 1 箇所だけなので、
/// 「エディタが表示する型」と「型検査器が使う型」が構造的にずれない。
///
/// 式の位置は末尾のトークンなので、`a == b` と `b` は同じ位置になる。1 つの位置には**いちばん内側の式**の型だけを出す（open_bugs.md の #30・
/// 2026-12-23）: 採番は式を読み終えた順なので、同じ位置では番号の小さい方が内側。⚠ 以前は全部をハッシュの順で出していて、拡張が `b` の型として
/// `a == b` の `bool` を見せることがあった。
///
/// `bodies` はメタ関数の本体の型（展開すると消えるので、`annotations` には無い・metafn_env_plan.md 7-1）。
pub(super) fn expr_types_json(cols: &Utf16Cols, index: &EditorIndex, annotations: &AstAnnotations, bodies: &AstAnnotations) -> Vec<Value> {
    let mut typed: Vec<_> = index
        .node_spans
        .iter()
        .filter_map(|(node_id, pos)| annotations.resolved_type(*node_id).or_else(|| bodies.resolved_type(*node_id)).map(|ty| (*pos, *node_id, ty)))
        .collect();
    typed.sort_unstable_by_key(|(pos, node_id, _)| (*pos, *node_id));
    typed.dedup_by_key(|(pos, _, _)| *pos); // 残るのは最初の 1 つ（いちばん内側）
    typed
        .into_iter()
        // `unknown`（`InferredType::Unresolved`）は出さない。出すと
        // 「型が付いていない」ことを「型が unknown である」と誤解させる。
        // ⚠ 外側の式の型で補わない（内側の式の型に見えてしまう）
        .map(|(pos, _, ty)| (pos, crate::module_path::shown_type(&ty.to_string()).into_owned()))
        .filter(|(_, rendered)| rendered != "unknown")
        .map(|(pos, rendered)| json!({ "at": pos_json(cols, pos.0, pos.1), "type": rendered }))
        .collect()
}

/// 型参照。
///
/// 「この識別子は型位置にある」というパーサだけが知る事実。拡張はこれを
/// 名前引きより**先に**見る。無いと `int` のような型名/組み込み関数の兼用名が
/// すべて関数として着色・hover される（`EditorIndex::type_refs` の doc 参照）。
pub(super) fn type_refs_json(cols: &Utf16Cols, index: &EditorIndex) -> Vec<Value> {
    index
        .type_refs
        .iter()
        .map(|(pos, name)| {
            json!({
                "at": pos_json(cols, pos.0, pos.1),
                "name": name,
            })
        })
        .collect()
}

/// 使っている位置 → 束縛（name_scope_plan.md の 2-2・D-2 = (b)）。
///
/// 型検査器が識別子ごとに決めた結び付き（`NameUse`）を、使っている位置（`node_spans`）と宣言の位置
/// （`bound_types` が突き合わせた宣言表の添字）に直す。`decl: null` は「ここから見えない名前」。
/// ⚠ 束縛が宣言表と突き合わなかったもの（`record_decls` に無い）は出さない。拡張は従来どおりスコープ木から引く。
pub(super) fn uses_json(
    cols: &Utf16Cols,
    index: &EditorIndex,
    uses_of: &[NameUse],
    record_decls: &HashMap<usize, usize>,
) -> Vec<Value> {
    let mut uses: Vec<Value> = Vec::new();
    for u in uses_of {
        let Some(pos) = index.node_spans.get(&u.node_id) else { continue };
        let decl = match u.binding {
            None => Value::Null,
            Some(b) => match record_decls.get(&b).and_then(|&i| index.decls.get(i)) {
                Some(d) if d.pos.0 != 0 => pos_json(cols, d.pos.0, d.pos.1),
                _ => continue,
            },
        };
        uses.push(json!({ "at": pos_json(cols, pos.0, pos.1), "decl": decl }));
    }
    uses
}

/// 宣言表の束縛（`Decl::binding`）に、型検査器が記録した束縛の型（`BindingRecord`）を割り当てる。
/// 戻り値は「宣言表の添字 → 型の表示」と「束縛の記録の添字 → 宣言表の添字」（使っている位置の結び付き・2-2）。
///
/// 両側とも鍵は「束縛を含む文の位置（`Stmt::position`）＋名前」で、同じ鍵の中は束縛した順に並ぶ
/// （パーサは `bind_anchors`、型検査器は `bind_pos` が同じ規則で決める）。ここは**突き合わせるだけ**で、
/// 型を推し量ることはしない。
///
/// ⚠ 数が合わない鍵は、型検査器の側が多いときに**全部同じ型**なら使い、それ以外は出さない。
///   多くなるのは、宣言表に載せていない束縛（内包表記の変数）が同じ文・同じ名前にあるとき。
///   誤った型を見せるより、出さないほうがよい。
/// ⚠ このファイルの位置を持たない記録（import 先の本体＝`<stub>` など）は除く。位置を持つ文の外の
///   束縛（`pos` が `None`）も、宣言表の側の位置が無い（`(0, 0)`）ので突き合わせない。
pub(super) fn bound_types(
    index: &EditorIndex,
    records: &[crate::type_check::BindingRecord],
    filename: &str,
) -> (HashMap<usize, String>, HashMap<usize, usize>) {
    type Key<'a> = ((usize, usize), &'a str);
    let mut checked: HashMap<Key, Vec<(usize, String)>> = HashMap::new();
    for (ri, r) in records.iter().enumerate() {
        let Some(pos) = r.pos.as_ref().filter(|p| &*p.file == filename) else {
            continue;
        };
        checked
            .entry(((pos.line, pos.col), r.name.as_str()))
            .or_default()
            .push((ri, crate::module_path::shown_type(&r.ty.to_string()).into_owned()));
    }
    let mut declared: HashMap<Key, Vec<(usize, usize)>> = HashMap::new();
    for (i, d) in index.decls.iter().enumerate() {
        let Some(seq) = d.binding else { continue };
        let Some(&anchor) = index.bind_anchors.get(seq) else { continue };
        if anchor.0 == 0 {
            continue;
        }
        declared.entry((anchor, d.name.as_str())).or_default().push((seq, i));
    }
    let mut out = HashMap::new();
    let mut record_decls = HashMap::new();
    for (key, mut decls) in declared {
        let Some(types) = checked.get(&key) else { continue };
        decls.sort_unstable();
        if decls.len() == types.len() {
            for ((_, i), (ri, t)) in decls.iter().zip(types) {
                out.insert(*i, t.clone());
                record_decls.insert(*ri, *i);
            }
        } else if types.len() > decls.len() && types.iter().all(|(_, t)| *t == types[0].1) {
            // ⚠ 数が合わない鍵は型だけを使い、使っている位置の結び付きには使わない（どの宣言か決まらない）。
            for (_, i) in &decls {
                out.insert(*i, types[0].1.clone());
            }
        }
    }
    (out, record_decls)
}
