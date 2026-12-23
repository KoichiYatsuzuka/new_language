// vm/depth.rs — 呼び出しの入れ子の深さの検査。VM の入口のほか、機械語のジェネレータと組み込みの反復子が使うので、VM の無いビルド
// （full_compile_plan.md 6-3）にも入る。

use crate::interpreter::Interpreter;

/// 入れ子の深さを検査して +1 する（`run` / `resume_frame` の共通部・bug_fix.md B10）。
///
/// ⚠ 減算は呼び出し側（`interp.call_depth -= 1`）。`Drop` ガードにすると `&mut Interpreter` を
///   握り続けることになり、その間 VM を回せない。
/// ⚠⚠ **上限に当たったときの文言はここ 1 箇所**。2 箇所に書くとずれる（コールスタックに積むとき〔`vm_push_frame`〕もここを通る）。
// 呼び出すところ（`run.rs` など）と別のファイルなので、付けないと呼び出しのたびの関数呼び出しになる
#[inline]
pub(crate) fn enter_depth(interp: &mut Interpreter) -> Result<(), String> {
    if interp.call_depth >= crate::interpreter::MAX_CALL_DEPTH {
        // ⚠ ここではまだ増やしていないので戻す必要も無い。
        return Err(format!(
            "RecursionError: maximum recursion depth exceeded (limit {})",
            crate::interpreter::MAX_CALL_DEPTH
        ));
    }
    interp.call_depth += 1;
    Ok(())
}
