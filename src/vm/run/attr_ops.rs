// vm/run/attr_ops.rs — `exec_op` から呼ぶ、属性の読み書き（インラインキャッシュの命中を先に見る）。

use super::*;
use crate::interpreter::ops::item_fast::class_member_fast;

/// `Op::SetAttr` の本体（speed_plan.md 3-2）。値が数・文字列（`is_plain_scalar`）で IC が当たれば、汎用の経路（`attr_assign_ic` →
/// `attr_assign_inner` の命中の経路）と同じ確かめ（フィールドの可変性・不変のインスタンスの未初期化のスロット・宣言の型）で
/// `store_field_checked` に渡す。汎用の経路との違いは、格納のためのコピー（`copy_for_store`）を呼ばないことだけで、数・文字列は
/// 写しても同じ値なので結果は同じ（診断の数え方も同じにする）。外れたら汎用の経路。
/// ⚠ `exec_op` は `#[inline(always)]` なのでここに置く（アームに展開しない・vm-pitfalls §2）。
#[inline(never)]
pub(super) fn set_attr_op(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, name_idx: u32, cache_idx: u32) -> Result<(), String> {
    let value = buf.pop().unwrap();
    let obj = buf.pop().unwrap();
    let cache = &chunk.attr_caches[cache_idx as usize];
    let name = &chunk.names[name_idx as usize];
    let value = match set_attr_fast(&obj, name, cache, value) {
        Ok(r) => return r,
        Err(value) => value,
    };
    interp.attr_assign_ic(obj, name, value, Some(cache))
}

/// `Op::SetAttrLocal` の本体（`set_attr_op` と同じ・レシーバは frame から参照で読み、汎用の経路へ回すときだけ写す）。
#[inline(never)]
pub(super) fn set_attr_local_op(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    slot: u16,
    name_idx: u32,
) -> Result<(), String> {
    let value = buf.pop().unwrap();
    let cache = &chunk.attr_caches[name_idx as usize];
    let name = &chunk.names[name_idx as usize];
    let value = match set_attr_fast(&buf[base + slot as usize], name, cache, value) {
        Ok(r) => return r,
        Err(value) => value,
    };
    let obj = buf[base + slot as usize].clone();
    interp.attr_assign_ic(obj, name, value, Some(cache))
}

/// `Op::SetAttrLocal2` の本体（layout_plan.md 2-4）: `local[slot].a.b = 頂上`。`GetAttrLocal(slot, a, a); Swap; SetAttr(b, b)` と同じ
/// 手順で、途中のレシーバを積まない（途中の読みは [`get_attr_local_value`]、書きは `set_attr_op` と同じ経路）。何も持たない値を同じ種類の
/// 値へ書き換えるだけなら、`run_hot` の `SET_ATTR_L` と同じ近道（`write_plain_field`）。
#[inline(always)]
pub(super) fn set_attr_local2_op(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    slot: u16,
    a_idx: u32,
    b_idx: u32,
) -> Result<(), String> {
    // 途中のレシーバ: 値のボックスのクラスのスロットにあるインスタンスなら、スロットを借りて参照だけを複製する（`get_attr_local_value` の IC の当たりの
    //   経路と同じ値。`field_value` に値を返させると、書いたばかりの値を 16 バイトで読み直して止まる・解釈スレッドの 13%）
    let inner = match &buf[base + slot as usize] {
        Value::Instance(outer_rc) => outer_rc.try_borrow().ok().and_then(|outer| {
            let ca = &chunk.attr_caches[a_idx as usize];
            let (ia, _) = outer.ic_slot(ca.0.get(), || &chunk.names[a_idx as usize])?;
            if outer.has_raw_layout() {
                return None;
            }
            match outer.field_ref(ia).as_deref() {
                Some(Value::Instance(r)) => Some(r.clone()),
                _ => None,
            }
        }),
        _ => None,
    };
    let obj = match inner {
        Some(r) => Value::Instance(r),
        None => get_attr_local_value(interp, chunk, buf, base, slot, a_idx)?,
    };
    let cache = &chunk.attr_caches[b_idx as usize];
    let name = &chunk.names[b_idx as usize];
    // ⚠ `copy_stats` の計測では近道を通らない（格納の入口を今までどおり数える・`run_hot` の `SET_ATTR_L` と同じ）
    if !cfg!(feature = "copy_stats") && plain_field_write(&obj, buf.last().expect("SetAttrLocal2: 値がスタックに無い"), cache, name) {
        pop_drop(buf);
        return Ok(());
    }
    let value = buf.pop().unwrap();
    let value = match set_attr_fast(&obj, name, cache, value) {
        Ok(r) => return r,
        Err(value) => value,
    };
    interp.attr_assign_ic(obj, name, value, Some(cache))
}

/// `obj.name = *v` を、何も持たない値（[`is_plain`]）を同じ種類の値へ書き換えるだけで済ませられれば書いて真（IC が当たり、可変の
/// フィールド。raw レイアウトでなければ `run_hot` の `SET_ATTR_L` と同じ条件、raw レイアウトは 64 ビットの数のフィールドに同じ種類の数）。
/// ほかは何もせず偽。
#[inline(always)]
fn plain_field_write(obj: &Value, v: &Value, cache: &crate::ast::AttrCache, name: &str) -> bool {
    let (Value::Instance(inst_rc), true) = (obj, is_plain(v)) else { return false };
    let Ok(mut inst) = inst_rc.try_borrow_mut() else { return false };
    let Some((idx, _)) = inst.ic_slot(cache.0.get(), || name) else { return false };
    if !inst.class().field_mutability_vec.get(idx).copied().unwrap_or(true) {
        return false;
    }
    if inst.has_raw_layout() {
        return inst.write_plain_raw_field(idx, v);
    }
    // SAFETY: `v` は何も持たない値のスロット（上で確かめた）
    unsafe { inst.write_plain_field(idx, v) }
}

/// `Op::GetAttrLocal2`（`local[slot].a.b`）の本体（speed_plan.md 3-2）。両方の IC が当たり、`a` が値のボックスに入ったインスタンスなら、
/// 写さずに借用したまま `b` を読む。外れたら `GetAttrLocal(slot, a, a); GetAttr(b, b)` と同じ手順（[`get_attr_local_value`] →
/// [`get_attr_value`]）で読む。⚠ `exec_op` は `#[inline(always)]` なのでここに置く（アームに展開しない・vm-pitfalls §2）。
#[inline(never)]
pub(super) fn get_attr_local2_op(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    slot: u16,
    a_idx: u32,
    b_idx: u32,
) -> Result<(), String> {
    // 積むのもここで行う（結果を返してアームで積むと、書いたばかりの値を読み直して止まる・[`write_field`]・call_speed_plan.md 4-4）
    buf.reserve(1);
    let n = buf.len();
    let p = buf.as_mut_ptr();
    // SAFETY: `GetAttrLocal` のアームと同じ（`n` 番のスロットは確保してあり、レシーバのスロットの参照と重ならない）
    let done = unsafe {
        'fast: {
            let Value::Instance(outer_rc) = &*p.add(base + slot as usize) else { break 'fast false };
            let outer = outer_rc.borrow();
            let Some((ia, _)) = outer.ic_slot(chunk.attr_caches[a_idx as usize].0.get(), || &chunk.names[a_idx as usize]) else {
                break 'fast false;
            };
            if outer.has_raw_layout() {
                break 'fast false;
            }
            let Some(field) = outer.field_ref(ia) else { break 'fast false };
            let Value::Instance(inner_rc) = &*field else { break 'fast false };
            let inner = inner_rc.borrow();
            let Some((ib, _)) = inner.ic_slot(chunk.attr_caches[b_idx as usize].0.get(), || &chunk.names[b_idx as usize]) else {
                break 'fast false;
            };
            write_field(&inner, ib, p.add(n))
        }
    };
    if done {
        // SAFETY: `n` 番のスロットに書いた
        unsafe { buf.set_len(n + 1) };
        return Ok(());
    }
    let mid = get_attr_local_value(interp, chunk, buf, base, slot, a_idx)?;
    let v = get_attr_value(interp, chunk, mid, b_idx)?;
    buf.push(v);
    Ok(())
}

/// `Op::GetAttrLocal(slot, n, n)` と同じ読み（IC の当たりの経路 → 外れたら `get_attr_val`）。`get_attr_local2_op` の外れの経路。
/// ⚠ `exec_op` の `GetAttrLocal` のアームと同じ手順を保つこと。
fn get_attr_local_value(interp: &mut Interpreter, chunk: &Chunk, buf: &[Value], base: usize, slot: u16, name_idx: u32) -> Result<Value, String> {
    let cache = &chunk.attr_caches[name_idx as usize];
    if let Value::Instance(inst_rc) = &buf[base + slot as usize] {
        let inst = inst_rc.borrow();
        if let Some((idx, _)) = inst.ic_slot(cache.0.get(), || &chunk.names[name_idx as usize]) {
            if let Some(fv) = inst.field_value(idx) {
                return Ok(fv);
            }
        }
    }
    let obj = buf[base + slot as usize].clone();
    interp.get_attr_val(obj, &chunk.names[name_idx as usize], Some(cache))
}

/// `Op::GetAttr(n, n)` と同じ読み（IC の当たりの経路 → クラスのメンバー → 外れたら `get_attr_val`）。`get_attr_local2_op` の外れの経路。
/// ⚠ `exec_op` の `GetAttr` のアームと同じ手順を保つこと。
pub(super) fn get_attr_value(interp: &mut Interpreter, chunk: &Chunk, obj: Value, name_idx: u32) -> Result<Value, String> {
    let cache = &chunk.attr_caches[name_idx as usize];
    if let Value::Instance(inst_rc) = &obj {
        let inst = inst_rc.borrow();
        if let Some((idx, _)) = inst.ic_slot(cache.0.get(), || &chunk.names[name_idx as usize]) {
            if let Some(fv) = inst.field_value(idx) {
                return Ok(fv);
            }
        }
    }
    let name = &chunk.names[name_idx as usize];
    // `Color.GREEN` / `C.K`（2-16）
    if let Value::Class(cls) = &obj {
        if let Some(v) = class_member_fast(cls, name) {
            return Ok(v);
        }
    }
    interp.get_attr_val(obj, name, Some(cache))
}

/// 書きの IC の高速パス（`set_attr_op` / `set_attr_local_op` が共有する）: 値が数・文字列で IC が当たれば格納の結果（`Ok`）、
/// 外れたら値を返す（`Err`・何も変えていない）。
#[inline(always)]
fn set_attr_fast(obj: &Value, name: &str, cache: &crate::ast::AttrCache, value: Value) -> Result<Result<(), String>, Value> {
    if let (Value::Instance(inst_rc), true) = (obj, Interpreter::is_plain_scalar(&value)) {
        let mut inst = inst_rc.borrow_mut();
        if let Some((idx, _)) = inst.ic_slot(cache.0.get(), || name) {
            crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Store, &value, true);
            let is_mutable = inst.class().field_mutability_vec.get(idx).copied().unwrap_or(true);
            // ⚠ 結果をそのまま返さない（layout_plan.md 2-4）: `Ok(())` は判別の 8 バイトだけが書かれ、返した結果を呼ぶ側へ写すときに
            //   16 バイトで読み直して止まる（`SetAttrLocal2` の解釈スレッドの 7%）。判別だけを読んで `Ok(())` を書き直す
            return match Interpreter::store_field_checked(&mut inst, idx, name, value, is_mutable) {
                Ok(()) => Ok(Ok(())),
                Err(e) => Ok(Err(e)),
            };
        }
    }
    Err(value)
}
