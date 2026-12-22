// tests/expressions/escape.rs — 制御フローの式と `finally` を抜ける `break` / `continue` / `block_return` と、式の値の実行時の型検査のテスト。

use super::*;

// ---------------------------------------------------------------------------
// #34: break / continue が制御フロー「式」を貫通して外側ループへ届く
//
// ⚠ ここは長らく**例題が 1 本も無く**、`force_gate` にも `compare_vm_modes` にも
//    映らなかった領域。基準は参照実装（`python -m impl_python`）の出力。
//    例題は examples/basics/control_flow_expr_escape{,_error}.ar。
// ---------------------------------------------------------------------------

/// `continue` が block: 式を貫通して外側 for へ届く（#34）。
/// **以前は `SyntaxError` になっていた**（ツリーウォークのバグ）。
#[test]
fn test_continue_through_block_expr_reaches_loop() {
    let src = "
mut s = 0
for i in range(6):
    let v = 100 + block ->int:
        if i < 3:
            continue
        block_return i
    s = s + v
";
    assert_int(run_get(src, "s"), 312); // 103 + 104 + 105
}

/// `continue` が if 式を貫通して外側 for へ届く（#34）。
/// **以前は黙って握り潰されて `None` が返り** `int + None` の TypeError になっていた。
#[test]
fn test_continue_through_if_expr_reaches_loop() {
    let src = "
mut t = 0
for i in range(6):
    let v = if i < 3 ->int:
        continue
    else:
        block_return i
    t = t + v
";
    assert_int(run_get(src, "t"), 12); // 3 + 4 + 5
}

/// `continue` が while 文でも貫通する（#34）。
#[test]
fn test_continue_through_block_expr_in_while() {
    let src = "
mut s = 0
mut i = 0
while i < 6:
    i += 1
    let v = 100 + block ->int:
        if i < 3:
            continue
        block_return i
    s = s + v
";
    assert_int(run_get(src, "s"), 418); // 103 + 104 + 105 + 106
}

/// 跳ぶ時点でオペランドが積まれている形（`1 + 2 * block …`）でも正しく抜ける（#34）。
/// VM はここで積んだ値を捨ててからジャンプする（`stmt_base` 分の `Pop`）。
#[test]
fn test_break_with_pending_operands() {
    let src = "
mut r = 0
for i in range(5):
    r = 1 + 2 * block ->int:
        if i == 3:
            break
        block_return i
";
    assert_int(run_get(src, "r"), 5); // i=2 の 1 + 2*2
}

/// 入れ子のブロック式を 2 段貫通する（#34）。
#[test]
fn test_break_through_nested_block_exprs() {
    let src = "
mut deep = -1
for i in range(5):
    let a = 1 + block ->int:
        let b = 2 + block ->int:
            if i == 2:
                break
            block_return i
        block_return b
    deep = a
";
    assert_int(run_get(src, "deep"), 4); // i=1 の 1 + (2 + 1)
}

/// `break` は最内ループだけを抜ける（外側へ漏れない）（#34）。
#[test]
fn test_break_through_block_expr_reaches_innermost_loop_only() {
    let src = "
mut n = 0
for i in range(3):
    for j in range(5):
        let _ = block ->int:
            if j == 2:
                break
            block_return j
        n += 1
";
    assert_int(run_get(src, "n"), 6); // 外ループ 3 反復 × 内ループ 2 回
}

/// `block:` **文**の中の `break` も外側ループへ届く（#34）。
#[test]
fn test_break_inside_block_stmt_exits_loop() {
    let src = "
mut bs = -1
for i in range(5):
    block:
        if i == 3:
            break
        bs = i
";
    assert_int(run_get(src, "bs"), 2);
}

// ---------------------------------------------------------------------------
// #35: block_return / loop_yield の実行時型検査
//
// ⚠ ここも長らく **`--vm=off` にしか無い検査**で、VM 経路は素通りしていた。
//    以下はツリーウォーク側の固定。VM 側は
//    examples/basics/block_return_typecheck{,_error}.ar ＋ compare_vm_modes が押さえる。
// ---------------------------------------------------------------------------

/// `loop_yield` の値が `->list[T]` の要素型に合わなければ実行時エラー（#35）。
#[test]
fn test_loop_yield_element_type_check_error() {
    let src = "let x = for i in range(3) ->list[int]:\n    loop_yield \"s\"\n";
    let err = run(src).unwrap_err();
    assert!(err.contains("loop_yield value has type 'str'"), "got: {err}");
    assert!(err.contains("element type 'int'"), "got: {err}");
}

/// 素の `->list`（要素型なし）は `loop_yield` を検査しない（#35）。
#[test]
fn test_loop_yield_bare_list_ann_is_unchecked() {
    let src = "let x = for i in range(2) ->list:\n    loop_yield \"any\"\n";
    assert!(run(src).is_ok());
}

/// `block:` **文**の中の `block_return` は**外側の式**のアノテーションで検査される（#35）。
///
/// ⚠ ツリーウォークは `block:` 文で `BLOCK_RETURN_EXPECTED_TYPE` へ push しない。
/// VM 側で独立したコンテキストにすると off/on が割れる（`Stmt::Block` は継承する）。
#[test]
fn test_block_stmt_block_return_uses_enclosing_annotation() {
    let src = "let x = block ->int:\n    block:\n        block_return \"bad\"\n    block_return 1\n";
    let err = run(src).unwrap_err();
    assert!(err.contains("block_return value has type 'str'"), "got: {err}");
}

// ---------------------------------------------------------------------------
// #37: finally を跨ぐ脱出
//
// ⚠ VM 側の回帰検知が本命（`emit_unwind_tries` が finally 本体を脱出経路へ複製する）。
//    例題は examples/exceptions/try_finally_escape.ar。
// ---------------------------------------------------------------------------

/// `break` が `finally` を走らせてからループを抜ける（#37）。
#[test]
fn test_break_through_finally_runs_it() {
    let src = "
mut log = []
mut r = -1
for i in range(4):
    try:
        if i == 2:
            break
        r = i
    finally:
        log.append(i)
";
    assert_int_list(run_get(src, "log"), &[0, 1, 2]);
    assert_int(run_get(src, "r"), 1);
}

/// 入れ子の `finally` は**内側から**走る（#37）。
#[test]
fn test_nested_finally_runs_innermost_first() {
    let src = "
mut log = []
fn f() -> int:
    try:
        try:
            return 1
        finally:
            log.append(1)
    finally:
        log.append(2)
let v = f()
";
    assert_int_list(run_get(src, "log"), &[1, 2]);
}

/// `block_return` も `finally` を走らせてからブロック式を抜ける（#37）。
#[test]
fn test_block_return_through_finally_runs_it() {
    let src = "
mut log = []
let b = block ->int:
    try:
        block_return 7
    finally:
        log.append(1)
";
    assert_int(run_get(src, "b"), 7);
    assert_int_list(run_get(src, "log"), &[1]);
}

/// `loop_yield` は脱出ではないので `try` の中でもそのまま蓄積が続く（#37）。
///
/// ⚠ 旧 `has_escape`（削除済み）が `LoopYield` を脱出扱いしていたため、この形は**丸ごと bail** していた。
#[test]
fn test_loop_yield_inside_try_is_not_an_escape() {
    let src = "
let y = for i in range(3) ->list[int]:
    try:
        loop_yield i
    finally:
        let _ = 0
";
    assert_int_list(run_get(src, "y"), &[0, 1, 2]);
}
