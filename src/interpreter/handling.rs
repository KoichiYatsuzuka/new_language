// handling.rs — 処理している例外の積み（object_memory_plan.md D-20・3-20 の ⅶ）。
//
// `except` の本体・`finally` の例外の経路の中で「今処理している例外」と、その外側で処理していた例外の積み。裸の `raise` と、
// どの `except` にも合わなかったとき・`finally` の後の送出し直しがこれを使う（known_bugs.md #63・CPython の例外の状態の積み重ね）。
// VM のフレーム・ツリーウォーク・コンパイル済みコード（field 122 / 実行時のエントリ 16 `ar_end_handling`）が同じ積みを使う。
// 評価コア（`native` なし）でも VM が使うので、`native_api` の外に置く。
//
// ⚠ 以前は `Interpreter` のスロット（`handled` / `handling`）で、生成コードが処理を抜けるたびに（END_HANDLING）インタープリターを引いていた。
//   インタープリターなしで動く実行時（D-18）が持つよう、スレッドの状態にした。
// ⚠ スレッドに 1 つ（以前はインタープリターごと）。同じスレッドで 2 つのインタープリターが動くのは入れ子だけ（モジュールの読み込みの
//   中の `meta` の展開など）で、入る・抜けるは必ず対になるので、積みは崩れない。違うのは、内側のインタープリターの、どの `except` の
//   中でもない裸の `raise` が外側の処理中の例外を送出し直すこと（以前は「no active exception」）だけ。
//
// 中身:
// - [`HandlingStack`]: 今処理している例外 `handled` と、外側の処理の積み `outer`
// - [`begin_handling`] / [`end_handling`]: 処理に入る・抜ける（対で呼ぶ）
// - [`handled_exception`]: 今処理している例外のコピー（送出し直し用）
// - [`with_handled`]: 今処理している例外を写さずに見る（生成コードの `except E` の照合・`as e` のポインタ・3-20 の ⅸ）
// - [`take_handling`] / [`put_handling`]: ジェネレータの中断・再開で、フレームの中で入った処理を外す・戻す

use std::cell::RefCell;

use crate::interpreter::RaisedError;

/// 処理している例外の積み（スレッドごとに 1 つ・[`HANDLING`]）。
///
/// - `handled`: 今処理している例外（無ければ `None`）
/// - `outer`: 処理に入るたびに、それまでの `handled` を積む（抜けるときに戻す）
struct HandlingStack {
    handled: Option<Box<RaisedError>>,
    outer: Vec<Option<Box<RaisedError>>>,
}

thread_local! {
    static HANDLING: RefCell<HandlingStack> = const { RefCell::new(HandlingStack { handled: None, outer: Vec::new() }) };
}

/// 例外の処理に入る: `raised` を今処理している例外にし、それまでのものは外側に積む（[`end_handling`] で戻す）。
///
/// 例: VM の `except` の入口（`vm_begin_handling`）・生成コードの `except` の入口（実行時のエントリ 18 `catch_pending`・古い `.arc` は
/// field 122 `CATCH_EXCEPTION`）
pub(crate) fn begin_handling(raised: RaisedError) {
    HANDLING.with(|h| {
        let mut st = h.borrow_mut();
        let outer = st.handled.replace(Box::new(raised));
        st.outer.push(outer);
    });
}

/// 例外の処理を抜ける: 外側で処理していた例外を戻す。[`begin_handling`] と 1 対 1 で呼ぶ（積みが空なら何もしない）。
/// 捨てる例外は積みを借りていないところで落とす（例外のオブジェクトを落とすと CPython のオブジェクトの後始末などが走りうる）。
pub(crate) fn end_handling() {
    let dropped = HANDLING.with(|h| {
        let mut st = h.borrow_mut();
        let back = st.outer.pop().flatten();
        std::mem::replace(&mut st.handled, back)
    });
    drop(dropped);
}

/// 今処理している例外のコピー（無ければ `None`）。裸の `raise`・送出し直しが使う。
pub(crate) fn handled_exception() -> Option<RaisedError> {
    HANDLING.with(|h| h.borrow().handled.as_deref().cloned())
}

/// 今処理している例外（無ければ `None`）を写さずに `f` へ見せる。`f` の中で処理に入る・抜けることはしない（積みを借りている）。
///
/// 例: `with_handled(|r| r.is_some())`
pub(crate) fn with_handled<R>(f: impl FnOnce(Option<&RaisedError>) -> R) -> R {
    HANDLING.with(|h| f(h.borrow().handled.as_deref()))
}

/// ジェネレータの中断: いちばん内側の `n` 個（中断するフレームの中で入った分）の処理を外して返す。処理している例外も一緒に外し、
/// 再開した側のものを戻す（CPython のジェネレータが自分の例外の状態を持つのと同じ）。戻すのは [`put_handling`]。
pub(crate) fn take_handling(n: usize) -> Vec<Option<Box<RaisedError>>> {
    HANDLING.with(|h| {
        let mut st = h.borrow_mut();
        let at = st.outer.len().saturating_sub(n);
        let mut taken = st.outer.split_off(at);
        // 先頭は「フレームのいちばん外の処理に入る前の例外」＝再開した側のもの。処理している例外と入れ替える
        if let Some(first) = taken.first_mut() {
            std::mem::swap(first, &mut st.handled);
        }
        taken
    })
}

/// ジェネレータの再開: [`take_handling`] で外した処理を戻す。
pub(crate) fn put_handling(mut taken: Vec<Option<Box<RaisedError>>>) {
    HANDLING.with(|h| {
        let mut st = h.borrow_mut();
        if let Some(first) = taken.first_mut() {
            std::mem::swap(first, &mut st.handled);
            st.outer.append(&mut taken);
        }
    });
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::interpreter::Value;

    fn raised(tag: &str) -> RaisedError {
        RaisedError { exception: Value::Str(tag.into()), frames: Vec::new() }
    }

    /// 外側の処理の数（入っている処理の数）。
    fn handling_depth() -> usize {
        HANDLING.with(|h| h.borrow().outer.len())
    }

    fn handled_tag() -> Option<String> {
        handled_exception().map(|r| match r.exception {
            Value::Str(s) => s.to_string(),
            other => panic!("unexpected {other:?}"),
        })
    }

    /// 入れ子の処理は抜けると外側を戻し、ジェネレータの中断・再開は中で入った分だけを外して戻す（以前の `Interpreter` の
    /// スロットと同じ動き・3-20 の ⅶ で削除済みの `Interpreter` のメソッドから移した）。
    #[test]
    fn the_handling_stack_nests_and_moves_with_a_suspended_frame() {
        let base = handling_depth();
        assert_eq!(handled_tag(), None);
        begin_handling(raised("a"));
        begin_handling(raised("b"));
        assert_eq!(handled_tag().as_deref(), Some("b"));
        // ジェネレータが "b" の処理の中で中断する: 再開した側の "a" に戻る
        let taken = take_handling(1);
        assert_eq!(handled_tag().as_deref(), Some("a"));
        assert_eq!(handling_depth(), base + 1);
        // 再開すると "b" の処理の中に戻る
        put_handling(taken);
        assert_eq!(handled_tag().as_deref(), Some("b"));
        end_handling();
        assert_eq!(handled_tag().as_deref(), Some("a"));
        end_handling();
        assert_eq!(handled_tag(), None);
        assert_eq!(handling_depth(), base);
        // 何も外していない再開は何もしない
        put_handling(take_handling(0));
        assert_eq!(handled_tag(), None);
    }
}
