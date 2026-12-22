// vm/run/item_ops.rs — `exec_op` から呼ぶ、添字の読み書き・配列の組み立て。

use super::*;
use crate::interpreter::ops::item_fast::{char_at, item_fast, list_slice_fast, slice_bound_fast, slice_fast};
use crate::interpreter::KeyRef;
use crate::shared_text::SharedText;

/// `Op::BuildListOf` の本体（呼ぶ所に展開しない・object_memory_plan.md 4-6）: 頂上の `n` 個を種類 `kind` の配列の `list` に替える。
#[inline(never)]
pub(super) fn build_list_of_top(buf: &mut Vec<Value>, n: usize, kind: u8) {
    let data = crate::interpreter::ListData::take_top(buf, n, crate::ast::ListElemKind::from_u8(kind));
    buf.push(Value::List(crate::interpreter::ListRef::from_data(data)));
}

/// `Op::PackElems` の本体（呼ぶ所に展開しない・object_memory_plan.md 2-4 の ② / ③）: 頂上の `list` の要素・`dict` の値を種類 `kind` の
/// 配列に詰め直す。
#[inline(never)]
pub(super) fn pack_elems_top(buf: &mut [Value], kind: u8) {
    let kind = crate::ast::ListElemKind::from_u8(kind);
    match buf.last() {
        Some(Value::List(list)) => list.borrow_mut().pack(kind),
        Some(Value::Dict(d)) => d.borrow_mut().pack_values(kind),
        _ => {}
    }
}

/// `Op::Subscript`。借りたまま読める形（リスト・辞書・組）は、容器とキーを写さない（speed_plan.md 2-15）。
#[inline(never)]
pub(super) fn subscript_op(interp: &mut Interpreter, buf: &mut Vec<Value>) -> Result<(), String> {
    let top = buf.len() - 2;
    if let Some(c) = str_char_fast(&buf[top], &buf[top + 1]) {
        // SAFETY: 頂上は整数の鍵（持ち物が無いので捨てる処理は要らない）
        unsafe { buf.set_len(top + 1) };
        set_slot(&mut buf[top], Value::Str(c));
        return Ok(());
    }
    if let Some(v) = subscript_fast(&buf[top], &buf[top + 1]) {
        buf.pop();
        buf[top] = v;
        return Ok(());
    }
    let key = buf.pop().unwrap();
    let obj = buf.pop().unwrap();
    let v = interp.eval_subscript(obj, key)?;
    buf.push(v);
    Ok(())
}

/// `Op::SubscriptLocal` の本体（`subscript_op` と同じ高速パス → 汎用の経路・speed_plan.md 3-8）。`at` は容器のスロット。
/// ⚠ アームに展開しない（リストの経路だけアームに書いた版は、ほかの命令の配置が動いて基本の演算が 4〜10% 遅くなった）。
#[inline(never)]
pub(super) fn subscript_local_op(interp: &mut Interpreter, buf: &mut Vec<Value>, at: usize) -> Result<(), String> {
    let top = buf.len() - 1;
    if let Some(c) = str_char_fast(&buf[at], &buf[top]) {
        // SAFETY: 頂上は整数の鍵（持ち物が無いので、捨てずに上書きしてよい）
        unsafe { std::ptr::write(&mut buf[top], Value::Str(c)) };
        return Ok(());
    }
    if let Some(v) = subscript_fast(&buf[at], &buf[top]) {
        set_slot(&mut buf[top], v);
        return Ok(());
    }
    let key = buf.pop().unwrap();
    let obj = buf[at].clone();
    let v = interp.eval_subscript(obj, key)?;
    buf.push(v);
    Ok(())
}

/// layout_plan.md 2-4 の超命令（`SubscriptLocalConst` / `SetAttrLocal2`）の振り分け。
#[inline(never)]
pub(super) fn fused_local_op(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, base: usize, op: &Op) -> Result<(), String> {
    match *op {
        Op::SubscriptLocalConst(slot, k) => subscript_local_const_op(interp, chunk, buf, base + slot as usize, k),
        Op::SetAttrLocal2(slot, a_idx, b_idx) => set_attr_local2_op(interp, chunk, buf, base, slot, a_idx, b_idx),
        _ => unreachable!("fused_local_op: {op:?}"),
    }
}

/// `Op::SubscriptLocalConst` の本体（layout_plan.md 2-4）: 鍵を定数から借りて高速パスで引き、決まらなければ鍵を積んで
/// `subscript_local_op` と同じ経路（エラーの文言も同じ）。
#[inline(always)]
fn subscript_local_const_op(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, at: usize, k: u32) -> Result<(), String> {
    let key = &chunk.consts[k as usize];
    if let Some(v) = subscript_fast(&buf[at], key) {
        buf.push(v);
        return Ok(());
    }
    buf.push(key.clone());
    subscript_local_op(interp, buf, at)
}

/// 文字列の 1 文字の添字（`Subscript` / `SubscriptLocal` の最初の経路）。鍵は整数。決まらなければ `None`。
/// ⚠ 結果（レジスタで返る `SharedText`）をスタックのスロットへ直接書くため、[`subscript_fast`] と分けている。`Option<Value>` で合流させると、
/// 値をスタックで組み立ててから 16 バイトずつ写し、書いた直後の値を待った（speed_plan.md 2-31・2-27 と同じ形）。
#[inline(always)]
fn str_char_fast(obj: &Value, key: &Value) -> Option<SharedText> {
    match (obj, key) {
        (Value::Str(s), Value::Int(i)) => char_at(s, *i),
        _ => None,
    }
}

/// 添字の読みの高速パス（`Subscript` / `SubscriptLocal` が共有する）: 借りたまま読める形。決まらなければ `None`。
#[inline(always)]
fn subscript_fast(obj: &Value, key: &Value) -> Option<Value> {
    item_fast(obj, KeyRef::of(key), Value::clone)
}

/// `Op::SubscriptSlice`（同上）。
#[inline(never)]
pub(super) fn subscript_slice_op(interp: &mut Interpreter, buf: &mut Vec<Value>) -> Result<(), String> {
    let top = buf.len() - 4;
    if let [obj, b, e, s] = &buf[top..] {
        let bounds = (slice_bound_fast(b), slice_bound_fast(e), slice_bound_fast(s));
        if let (Some(b), Some(e), Some(s)) = bounds {
            // リストは結果のボックスをスタックのスロットへ直接書く（`list_slice_fast`・speed_plan.md 2-33）
            if let Value::List(items) = obj {
                if let Some(rc) = list_slice_fast(items, b, e, s.unwrap_or(1)) {
                    buf.truncate(top + 1);
                    set_slot(&mut buf[top], Value::List(rc));
                    return Ok(());
                }
            }
            if let Some(v) = slice_fast(obj, b, e, s.unwrap_or(1)) {
                buf.truncate(top + 1);
                buf[top] = v;
                return Ok(());
            }
        }
    }
    let step = buf.pop().unwrap();
    let end = buf.pop().unwrap();
    let begin = buf.pop().unwrap();
    let obj = buf.pop().unwrap();
    let key = interp.slice_from_values(begin, end, step)?;
    let v = interp.eval_subscript(obj, key)?;
    buf.push(v);
    Ok(())
}

/// `Op::SetIndex`（同上）。
#[inline(never)]
pub(super) fn set_index_op(interp: &mut Interpreter, buf: &mut Vec<Value>) -> Result<(), String> {
    let value = buf.pop().unwrap();
    let top = buf.len() - 2;
    match interp.set_item_fast(&buf[top], &buf[top + 1], value) {
        Ok(()) => {
            buf.truncate(top);
            Ok(())
        }
        Err(value) => {
            let key = buf.pop().unwrap();
            let obj = buf.pop().unwrap();
            interp.eval_setitem(obj, key, value)
        }
    }
}

/// `Op::SetIndexLocal` の本体（`set_index_op` と同じ高速パス → 汎用の経路・speed_plan.md 3-8）。`at` は容器のスロット。
#[inline(never)]
pub(super) fn set_index_local_op(interp: &mut Interpreter, buf: &mut Vec<Value>, at: usize) -> Result<(), String> {
    let key = buf.pop().unwrap();
    let value = buf.pop().unwrap();
    match interp.set_item_fast(&buf[at], &key, value) {
        Ok(()) => {
            drop_value(key);
            Ok(())
        }
        Err(value) => {
            let obj = buf[at].clone();
            interp.eval_setitem(obj, key, value)
        }
    }
}
