// vm/run/iter_ops.rs — `exec_op` から呼ぶ、`for` の 1 歩と反復の始まり。

use super::*;
use crate::interpreter::range_bounds;

/// `Op::ForIter` の 1 歩（`ForRange` の、数でないスロットの経路も同じ・speed_plan.md 3-8）: `buf[iter_idx]` の反復子を進め、要素を
/// `buf[target_idx]` へ束縛して真、尽きたら偽。`ip` は `for` の命令の位置（暗黙の束縛の検査が引く）。
#[inline(always)]
pub(super) fn for_iter_next(
    interp: &mut Interpreter,
    chunk: &Chunk,
    ip: usize,
    buf: &mut [Value],
    iter_idx: usize,
    target_idx: usize,
) -> Result<bool, String> {
    // 高速パス: Generator（range/list/str/set/tuple/gen __iter__ の実体）は
    // index を直接進める（eval_method_call のディスパッチを丸ごと回避）。
    // メソッド呼び出しの Generator "next" アームと同一意味論。
    // ⚠⚠ **借用を握ったまま再開しない**（B13）。以前は `state.borrow_mut()` を
    //    握ったまま値を取っていた。中断を入れた今、その中で本体を走らせると
    //    `RefCell already mutably borrowed` で**プロセスごと落ちる**。
    //    ⇒ `Rc` だけ複製して借用を落としてから `gen_next` へ。
    let gen_rc = match &buf[iter_idx] {
        Value::Generator(state) => Some(state.clone()),
        _ => None, // 非 Generator（カスタムイテレータ）はフォールバック
    };
    let next: Option<Option<Value>> = match gen_rc {
        Some(state) => Some(interp.gen_next(&state)?),
        None => None,
    };
    match next {
        Some(Some(val)) => {
            // Python のオブジェクトを `mut` でないループ変数で受けたらエラー（D-11・普通の値は判別子を見るだけ）
            if matches!(val, Value::PyObject(_)) {
                for_target_check(interp, chunk, ip, &val)?;
            }
            set_slot(&mut buf[target_idx], val);
            Ok(true)
        }
        Some(None) => Ok(false),
        None => {
            // フォールバック: カスタムイテレータ等は .next() を呼ぶ。
            let iter = buf[iter_idx].clone();
            match interp.eval_method_call(iter, "next", &[], None) {
                Ok(item) => {
                    if matches!(item, Value::PyObject(_)) {
                        for_target_check(interp, chunk, ip, &item)?;
                    }
                    set_slot(&mut buf[target_idx], item);
                    Ok(true)
                }
                Err(ref e) if e.starts_with("EndOfIteration") => Ok(false),
                Err(e) => Err(e),
            }
        }
    }
}

/// 反復子の手元に並んでいる次の値を、ループ変数のスロットへ直接写す（speed_plan.md 3-7）。真なら 1 つ進めた。偽なら何もしていない
/// （並んでいる値が無い・Python のオブジェクト〔束縛の検査が要る〕・ほかの種類の反復子。呼ぶ側が汎用の経路で進める）。
/// ⚠ `gen_next` は値をメモリ経由で返すので、書いた直後の値を待つ。
#[inline(never)]
pub(super) fn for_iter_ready(buf: &mut [Value], iter_idx: usize, target_idx: usize) -> bool {
    let Ok([Value::Generator(state), target]) = buf.get_disjoint_mut([iter_idx, target_idx]) else { return false };
    let Ok(mut state) = state.try_borrow_mut() else { return false };
    match state.values.get(state.index) {
        Some(Value::PyObject(_)) | None => return false,
        Some(_) => {}
    }
    let Some(v) = state.take_ready() else { return false };
    set_slot(target, v.clone());
    true
}

/// [`for_iter_next`] のアームに展開しない版（`ForRange` で利用者の `range` を回すときだけ通る）。
#[inline(never)]
pub(super) fn for_iter_next_cold(
    interp: &mut Interpreter,
    chunk: &Chunk,
    ip: usize,
    buf: &mut [Value],
    iter_idx: usize,
    target_idx: usize,
) -> Result<bool, String> {
    for_iter_next(interp, chunk, ip, buf, iter_idx, target_idx)
}

/// `Op::ForIterPair` の本体（speed_plan.md 3-7）: 2 つの値を積んで真、尽きたら偽。
#[inline(never)]
pub(super) fn for_iter_pair(
    interp: &mut Interpreter,
    chunk: &Chunk,
    ip: usize,
    buf: &mut Vec<Value>,
    iter_idx: usize,
    sink_idx: usize,
) -> Result<bool, String> {
    if let Value::Generator(state) = &buf[iter_idx] {
        let state = state.clone();
        if let Some(more) = interp.gen_next_pair(&state, buf)? {
            return Ok(more);
        }
    }
    if !for_iter_next(interp, chunk, ip, buf, iter_idx, sink_idx)? {
        return Ok(false);
    }
    unpack_tuple(buf, sink_idx, 0, 2)?;
    Ok(true)
}

/// `Op::DictItems` の本体（speed_plan.md 3-7）: 頂上が辞書なら反復子に置き換えて真。
#[inline(never)]
pub(super) fn dict_items_iter(buf: &mut [Value]) -> bool {
    let Some(top) = buf.last_mut() else { return false };
    let Value::Dict(d) = &*top else { return false };
    let entries = d.borrow().all_pairs();
    *top = Interpreter::pair_iterator(crate::interpreter::PairSource::Items { entries, index: 0 });
    true
}

/// `Op::ForRangePrep` の本体（speed_plan.md 3-8）。`c` は数のスロットの先頭（`base + slot`）。
#[inline(never)]
pub(super) fn for_range_prep(interp: &mut Interpreter, buf: &mut Vec<Value>, c: usize, argc: usize) -> Result<(), String> {
    let split = buf.len() - argc;
    if !interp.builtin_is_shadowed_global("range") {
        if let Ok((start, stop, step)) = range_bounds(&buf[split..]) {
            truncate_values(buf, split);
            set_slot(&mut buf[c], Value::Int(start));
            set_slot(&mut buf[c + 1], Value::Int(stop));
            set_slot(&mut buf[c + 2], Value::Int(step));
            return Ok(());
        }
    }
    // `CallBuiltin` + `GetIter` と同じ（利用者の `range` を呼ぶ・エラーの文言も同じ）
    let args = buf.split_off(split);
    let r = interp.call_builtin_by_name_evaled("range", args)?;
    let it = interp.make_for_iterator(r)?;
    set_slot(&mut buf[c], it);
    set_slot(&mut buf[c + 1], Value::None);
    set_slot(&mut buf[c + 2], Value::None);
    Ok(())
}
