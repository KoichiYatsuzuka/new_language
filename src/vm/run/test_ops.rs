// vm/run/test_ops.rs — `exec_op` から呼ぶ、比較・型の検査と、値の場所（`Operand`）の読み。

use super::*;
use crate::interpreter::ops::item_fast::{class_member_fast, contains_fast, eq_fast};
use crate::interpreter::KeyRef;

/// 判定の命令（[`Op::Test`] / [`Op::IsType`]）の結果: 次の命令が `JUMP_IF_FALSE` なら、真偽値を積まずにその分岐まで行う
/// （積んで取り出すのと同じ結果）。ほかは積む。
#[inline(always)]
pub(super) fn branch_or_push(code: &[Op], ip: usize, buf: &mut Vec<Value>, answer: bool) -> Flow {
    if let Op::JumpIfFalse(t) = &code[ip + 1] {
        return Flow::Jump(if answer { ip + 2 } else { *t as usize });
    }
    ScalarImg::bool(answer).push(buf);
    Flow::Next
}

/// 命令の値の場所 `o` の値を借りる（`Stack` なら積み場の `at`）。借りて読めなければ `None`（[`load_operand`] で読む）。
#[inline(always)]
pub(super) fn operand_ref<'v>(interp: &'v Interpreter, chunk: &'v Chunk, buf: &'v [Value], base: usize, o: Operand, at: usize) -> Option<&'v Value> {
    Some(match o {
        Operand::Stack => &buf[at],
        Operand::Local(s) => &buf[base + s as usize],
        Operand::Const(i) => &chunk.consts[i as usize],
        Operand::Member(i) => {
            let m = &chunk.global_members[i as usize];
            let slot = chunk.global_refs[m.global as usize].1.get(interp.vm_slot_epoch())?;
            return interp.class_member_at(slot, m.class_addr.get(), m.at.get() as usize);
        }
    })
}

/// 命令の値の場所 `o`（`Stack` は頂上を取り出す）の値。`Member` は `LoadGlobal` + `GetAttr` と同じ手順で読み、クラスのメンバー
/// （`class_member_fast`）だったら次から借りて読めるように覚える。
pub(super) fn load_operand(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, base: usize, o: Operand) -> Result<Value, String> {
    Ok(match o {
        Operand::Stack => buf.pop().unwrap(),
        Operand::Local(s) => buf[base + s as usize].clone(),
        Operand::Const(i) => chunk.consts[i as usize].clone(),
        Operand::Member(i) => {
            let m = &chunk.global_members[i as usize];
            let obj = load_global_ref(interp, chunk, m.global)?;
            let Value::Class(cls) = &obj else { return get_attr_value(interp, chunk, obj, m.attr) };
            let name = &chunk.names[m.attr as usize];
            if let Some(v) = class_member_fast(cls, name) {
                if let Some(at) = cls.class_vars.get_index_of(name.as_str()).and_then(|at| u32::try_from(at).ok()) {
                    m.class_addr.set(cls.desc.addr());
                    m.at.set(at);
                }
                return Ok(v);
            }
            // `static mut` など（`get_attr_value` の外れの経路と同じ）
            interp.get_attr_val(obj, name, Some(&chunk.attr_caches[m.attr as usize]))?
        }
    })
}

/// `Op::IsType` の本体（speed_plan.md 3-14）。⚠ アームに展開しない（`subscript_local_op` と同じ理由）。
#[inline(never)]
pub(super) fn is_type_op(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, base: usize, at: Operand, idx: u32) -> Result<bool, String> {
    let t = &chunk.type_tests[idx as usize];
    let name = &chunk.names[t.name as usize];
    let top = buf.len() - at.on_stack() as usize;
    let Some(v) = operand_ref(interp, chunk, buf, base, at, top) else {
        let v = load_operand(interp, chunk, buf, base, at)?;
        return Ok(interp.test_type(t, &v, name) != t.negated);
    };
    let answer = interp.test_type(t, v, name) != t.negated;
    if at.on_stack() {
        pop_drop(buf);
    }
    Ok(answer)
}

/// [`test_op`] の、借りたままでは決まらないとき: 値を読んで（左 → 右の順）`apply_binop_dyn`。
#[inline(never)]
pub(super) fn test_slow(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, base: usize, op: &BinOp, a: Operand, b: Operand) -> Result<(), String> {
    debug_assert!(!(matches!(a, Operand::Member(_)) && b.on_stack()), "a member is read after the other operand");
    let l = if a.on_stack() { None } else { Some(load_operand(interp, chunk, buf, base, a)?) };
    let r = load_operand(interp, chunk, buf, base, b)?;
    let l = match l {
        Some(l) => l,
        None => buf.pop().unwrap(),
    };
    let v = interp.apply_binop_dyn(op, l, r)?;
    buf.push(v);
    Ok(())
}

/// `Op::Test` の本体（`==` / `!=` / `in` / `not in`・speed_plan.md 3-14）。2 つの値を**借りたまま**比べる・探す。決まらない形は、
/// 局所変数・定数を写し、積んだ値を降ろして `apply_binop_dyn`。
/// ⚠ アームに展開しない（`subscript_local_op` と同じ理由）。
#[inline(never)]
pub(super) fn test_op(interp: &Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, base: usize, op: &BinOp, a: Operand, b: Operand) -> Option<bool> {
    let on_stack = a.on_stack() as usize + b.on_stack() as usize;
    let first = buf.len() - on_stack;
    let l = operand_ref(interp, chunk, buf, base, a, first);
    let r = operand_ref(interp, chunk, buf, base, b, first + a.on_stack() as usize);
    let fast = match (op, l, r) {
        (BinOp::In | BinOp::NotIn, Some(l), Some(r)) => contains_fast(r, KeyRef::of(l)).map(|found| found == matches!(op, BinOp::In)),
        (_, Some(l), Some(r)) => eq_fast(l, r).map(|eq| eq == matches!(op, BinOp::Eq)),
        _ => None,
    };
    if fast.is_some() {
        for _ in 0..on_stack {
            pop_drop(buf);
        }
    }
    fast
}
