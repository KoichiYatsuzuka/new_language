// vm/run/sites.rs — 命令の番号 `ip` から、エラーに付けるソースの位置を引く（エラーの経路でしか走らない）。

use super::*;
use crate::token::Span;
use crate::vm::chunk::STMT_NO_SPAN;

/// 失敗した `ip` の命令の位置: メソッドの呼び出しは呼んだ位置（`Chunk::ffi_call_info`・関数の呼び出しの枠と同じ位置）、ほかの命令（演算子・
/// 組み込みの呼び出し・添字など）と採番していない合成の呼び出しは、その命令を含む文の位置。
#[cold]
pub(super) fn failed_site(chunk: &Chunk, ip: usize) -> Option<Span> {
    let node_id = match &chunk.code[ip] {
        Op::CallMethod(_, _, _, node_id, _) | Op::CallMethodLocal(_, _, _, _, node_id, _) => Some(*node_id),
        Op::CallMethodKw(i) => Some(chunk.kw_calls[*i as usize].node_id),
        _ => None,
    };
    match node_id.and_then(|id| chunk.ffi_call_info.get(&id)) {
        Some(&(_, span)) => chunk.spans.get(span as usize).cloned(),
        None => stmt_site(chunk, ip),
    }
}

/// `ip` の呼び出しの位置（関数の呼び出しは [`Chunk::spans`] の番号を命令が持つ・ほかは [`failed_site`]）。
#[cold]
pub(super) fn call_site(chunk: &Chunk, ip: usize) -> Option<Span> {
    let span = match &chunk.code[ip] {
        Op::Call(_, _, _, span, _) | Op::CallLocal(_, _, _, _, span, _) | Op::CallGlobal(_, _, _, _, span, _) => *span,
        Op::CallKw(i) => chunk.kw_calls[*i as usize].span_idx,
        _ => return failed_site(chunk, ip),
    };
    chunk.spans.get(span as usize).cloned()
}

/// `ip` の命令を含む文の位置（`stmt_spans` を遡って文の先頭を探す）。無ければ `None`。
///
/// 位置を持たない文（内包を直した `for` 式の中の `loop_yield` / `if` / `for`・`ast::build_list_comprehension`）は、それを囲む文の位置にする
/// （コンパイル済みと同じ）。例: `return [1 // i for i in range(2)]` の失敗は `return` の文の位置。
/// ⚠ 以前は、位置の無い文に当たるとそこで諦め、内包の中のエラーのトレースバックが `File "", in f` になった（open_bugs.md #126）。
#[cold]
pub(super) fn stmt_site(chunk: &Chunk, ip: usize) -> Option<Span> {
    let mut i = ip.min(chunk.stmt_spans.len().saturating_sub(1));
    loop {
        match chunk.stmt_spans.get(i) {
            Some(&v) if v < STMT_NO_SPAN => return chunk.spans.get(v as usize).cloned(),
            None => return None,
            // 文の途中の命令（`NOT_STMT`）か、位置を持たない文
            Some(_) => {}
        }
        if i == 0 {
            return None;
        }
        i -= 1;
    }
}
