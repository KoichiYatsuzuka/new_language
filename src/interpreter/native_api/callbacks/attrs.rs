// native_api/callbacks/attrs.rs — 属性・添字・グローバルの読み書きのコールバック。

use super::*;
use crate::interpreter::ops::item_fast::{char_at, contains_fast_inline, item_fast, list_slice_fast, num_item_ptr, replace_item_fast, slice_bound_fast, slice_fast};
use crate::interpreter::KeyRef;
use crate::shared_text::SharedText;

pub(super) extern "C-unwind" fn ar_get_attr(obj_h: i64, name_ptr: *const u8, name_len: i32) -> i64 {
    let Some(name) = native_str(name_ptr, name_len, "attribute name") else { return TL_NONE };
    let name = name.to_owned();
    let (has_err, obj, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(obj_h), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for get_attr".to_string()));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    match interp.get_attr_val(obj, &name, None) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

/// `set_attr`。⚠ **`import[rs]` の中継コードが Arrow 側のコピーを更新する経路**（`set_attr_val`）。
/// 生成された `set_{field}` は Rust の値を書き換えた後でこれを呼ぶので、`attr_assign_evaled`
/// （rs の setter へ振り分ける）にすると setter へ再入する。コンパイル済み Arrow コードの代入は
/// `ar_assign_attr_ic`（native_object_access_plan.md 1-4）。
pub(super) extern "C-unwind" fn ar_set_attr(obj_h: i64, name_ptr: *const u8, name_len: i32, val_h: i64) {
    let Some(name) = native_str(name_ptr, name_len, "attribute name") else { return };
    let name = name.to_owned();
    let (has_err, obj, val, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(obj_h), st.clone_value(val_h), st.interp_ptr)
    });
    if has_err { return; }
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for set_attr".to_string()));
        return;
    }
    let interp = unsafe { &mut *interp_ptr };
    if let Err(e) = interp.set_attr_val(obj, &name, val) {
        with_state(|s| s.borrow_mut().error.set(e));
    }
}

/// `obj.attr = v`（IC 付き・`assign_attr_ic`・native_object_access_plan.md 2-3）。VM の `SetAttr` と同じ `attr_assign_ic`。
/// `cell` は生成コードの箇所ごとの書き込みの IC（読み出しとは別のセル）。`AtomicU64`（Relaxed）として読み書きし、
/// 一時の `AttrCache` に写して渡し、埋まった値を書き戻す（`read_attr_ic` と同じ）。
pub(super) extern "C-unwind" fn ar_assign_attr_ic(obj_h: i64, name_ptr: *const u8, name_len: i32, val_h: i64, cell: *mut u64) {
    let val = clone_value_at(val_h);
    assign_attr_ic_value(obj_h, name_ptr, name_len, val, cell);
}

/// `assign_attr_fresh`（speed_plan.md 2-6）: `val_h` が作りたての値を積んだばかりのスロット（生成コードのフラグ・12-1）。値をスロットから取り出すので、持ち手が
/// 1 つになり、格納の前の複製が要らない（VM はスタックの値を渡し切る）。エラーが積まれていれば取り出さない（何もしない）。
pub(super) extern "C-unwind" fn ar_assign_attr_fresh(obj_h: i64, name_ptr: *const u8, name_len: i32, val_h: i64, cell: *mut u64) {
    let val = with_state(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_some() {
            return None;
        }
        if val_h < INT_CACHE_BASE as i64 {
            return Some(st.clone_value(val_h));
        }
        // いちばん上のスロットならスロットごと消す（反復の終わりの巻き戻しで捨てる値が減る）
        if val_h as usize + 1 == st.arena.len() {
            return st.arena.pop();
        }
        Some(st.arena.get_mut(val_h as usize).map_or(Value::None, |slot| std::mem::replace(slot, Value::None)))
    });
    if let Some(val) = val {
        assign_attr_ic_value(obj_h, name_ptr, name_len, val, cell);
    }
}

/// `obj.attr = <int>`（IC 付き・`assign_int_field_ic`・4-2）。値はハンドルにせず `Value::Int` で渡す（中身は `assign_attr_ic` と同じ）。
pub(super) extern "C-unwind" fn ar_assign_int_field_ic(obj_h: i64, name_ptr: *const u8, name_len: i32, v: i64, cell: *mut u64) {
    if assign_number_ic_hit(obj_h, name_ptr, name_len, Value::Int(v), cell) {
        return;
    }
    assign_attr_ic_value(obj_h, name_ptr, name_len, Value::Int(v), cell);
}

/// `obj.attr = <float>`（IC 付き・`assign_float_field_ic`・4-2）。
pub(super) extern "C-unwind" fn ar_assign_float_field_ic(obj_h: i64, name_ptr: *const u8, name_len: i32, v: f64, cell: *mut u64) {
    if assign_number_ic_hit(obj_h, name_ptr, name_len, Value::Float(v), cell) {
        return;
    }
    assign_attr_ic_value(obj_h, name_ptr, name_len, Value::Float(v), cell);
}

/// 数値の書き込みの IC の命中経路（copy_alloc_speed_plan.md 8-8）。書き込みの IC が当たれば、アリーナとインスタンスを 1 回
/// 借りたまま検査と格納を済ませて `true`。当たらなければ何もせずに `false`（呼ぶ側が従来の経路 `assign_attr_ic_value` へ回る）。
///
/// やることは `attr_assign_inner` の命中の枝と同じ（`ic_slot` → `field_mutability_vec` → [`Interpreter::store_field_checked`]。
/// 不変のフィールド・不変のインスタンス・型の合わない値は同じ文面のエラーになる）。違うのは通り経路だけ:
/// - レシーバをアリーナから写さない（`Rc` の増減が無い）・インタープリタを取り出さない・一時の `AttrCache` を作らない
/// - 格納の前の複製（`copy_for_store`）を呼ばない: 値は `int` / `float` で、複製しても同じ値
/// ⚠ 以前は当たっても `attr_assign_ic` を通り、`b.mass = 2.0` が 1 回 42 ns かかっていた（読み出しは 12.5 ns・§0.7）。
/// ⚠ 値がハンドルの書き込み（`assign_attr_ic`）はここを通さない: 格納の前の複製にインタープリタが要る。
pub(super) fn assign_number_ic_hit(obj_h: i64, name_ptr: *const u8, name_len: i32, val: Value, cell: *mut u64) -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    debug_assert!(matches!(val, Value::Int(_) | Value::Float(_)));
    if cell.is_null() || obj_h < 3 || name_len <= 0 || name_ptr.is_null() {
        return false;
    }
    // SAFETY: `read_ic_hit` と同じ（生成コードが渡すのは DLL 内の `i64` の大域）
    let packed = unsafe { &*(cell as *const AtomicU64) }.load(Ordering::Relaxed);
    if packed == 0 {
        return false;
    }
    with_state(|s| {
        let mut st = s.borrow_mut();
        // 先に積まれたエラーがあれば何もしない（従来の経路も、セルが埋まっていればここで戻る）
        if st.error.is_some() {
            return true;
        }
        let stored = {
            let Some(Value::Instance(rc)) = st.arena.get(obj_h as usize) else { return false };
            // 借りられない（誰かが借りたまま）なら従来の経路に任せる
            let Ok(mut inst) = rc.try_borrow_mut() else { return false };
            let Some((idx, _)) = inst.ic_slot(packed, || debug_field_name(name_ptr, name_len)) else {
                return false;
            };
            let is_mutable = inst.class().field_mutability_vec.get(idx).copied().unwrap_or(true);
            // 複製の診断（`copy_stats`）は従来の経路と同じ数え方にする（格納の入口を 1 回・写していない）
            crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Store, &val, true);
            // SAFETY: セルが埋まっている箇所の名前は、埋める前に `native_str` が UTF-8 として検査した（`site_name` と同じ）
            let name = unsafe {
                std::str::from_utf8_unchecked(std::slice::from_raw_parts(name_ptr, name_len as usize))
            };
            crate::interpreter::Interpreter::store_field_checked(&mut inst, idx, name, val, is_mutable)
        };
        // レシーバのフラグ（`emit_recv_fresh`）は Python のオブジェクトにだけ効く。ここで消さないと次の呼び出しに残る
        st.fresh_mask.set(0);
        if let Err(e) = stored {
            st.error.set(e);
        }
        true
    })
}

/// `a.b.c = v` を 1 回で行う（`assign_path_ic`・12-3・D-13）。途中の段は VM の `GetAttr` と同じ IC で読み（命中なら
/// `ic_slot`、外れたら `get_attr_val(.., Some(cache))` がセルを埋める）、最後の段は `assign_attr_ic` / `assign_int_field_ic` / `assign_float_field_ic` と同じ
/// `attr_assign_ic` で書く。途中の値はアリーナに積まない（積んで反復ごとに巻き戻していた分を省く）。
/// 属性名はセルが空のときだけ検査する（`site_name`）。
pub(super) extern "C-unwind" fn ar_assign_path_ic(root_h: i64, steps: *const i64, n_steps: i32, kind: i32, value: i64) {
    use std::sync::atomic::{AtomicU64, Ordering};
    if n_steps < 2 || steps.is_null() {
        set_native_error(format!("NativeError: invalid attribute path from native code ({n_steps} step(s))"));
        return;
    }
    // SAFETY: 生成コードは段ごとに 3 つの `i64`（名前のポインタ・長さ・セルのポインタ）を並べて渡す
    let table = unsafe { std::slice::from_raw_parts(steps, 3 * n_steps as usize) };
    let (has_err, root, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(root_h), st.interp_ptr)
    });
    if has_err { return; }
    if interp_ptr.is_null() {
        set_native_error("NativeError: interpreter not set for assign_path".to_string());
        return;
    }
    let interp = unsafe { &mut *interp_ptr };
    let val = match kind {
        0 => clone_value_at(value),
        1 => Value::Int(value),
        2 => Value::Float(f64::from_bits(value as u64)),
        _ => {
            set_native_error(format!("NativeError: unknown value kind {kind} (assign_path)"));
            return;
        }
    };
    let step = |k: usize| (table[3 * k] as *const u8, table[3 * k + 1] as i32, table[3 * k + 2] as *mut u64);
    let mut obj = root;
    let last = n_steps as usize - 1;
    for k in 0..last {
        let (np, nl, cell) = step(k);
        let Some(name) = site_name(np, nl, cell, "attribute name") else { return };
        if cell.is_null() {
            set_native_error(format!("NativeError: no inline cache cell for attribute '{name}'"));
            return;
        }
        // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（8 バイト境界）で、`AtomicU64` と同じレイアウト。
        let cell = unsafe { &*(cell as *const AtomicU64) };
        let packed = cell.load(Ordering::Relaxed);
        let hit = match &obj {
            Value::Instance(rc) => {
                let inst = rc.borrow();
                inst.ic_slot(packed, || name).and_then(|(idx, _)| inst.field_value(idx))
            }
            _ => None,
        };
        obj = match hit {
            Some(v) => v,
            None => {
                let cache = crate::ast::AttrCache(std::cell::Cell::new(packed));
                let r = interp.get_attr_val(obj, name, Some(&cache));
                cell.store(cache.0.get(), Ordering::Relaxed);
                match r {
                    Ok(v) => v,
                    Err(e) => {
                        with_state(|s| s.borrow_mut().error.set(e));
                        return;
                    }
                }
            }
        };
    }
    let (np, nl, cell) = step(last);
    let Some(name) = site_name(np, nl, cell, "attribute name") else { return };
    if cell.is_null() {
        set_native_error(format!("NativeError: no inline cache cell for attribute '{name}'"));
        return;
    }
    // SAFETY: 上と同じ
    let cell = unsafe { &*(cell as *const AtomicU64) };
    let cache = crate::ast::AttrCache(std::cell::Cell::new(cell.load(Ordering::Relaxed)));
    let r = interp.attr_assign_ic(obj, name, val, Some(&cache));
    cell.store(cache.0.get(), Ordering::Relaxed);
    if let Err(e) = r {
        with_state(|s| s.borrow_mut().error.set(e));
    }
}

/// `assign_attr_ic` / `assign_int_field_ic` / `assign_float_field_ic` の本体（値の受け取り方だけが違う）。
fn assign_attr_ic_value(obj_h: i64, name_ptr: *const u8, name_len: i32, val: Value, cell: *mut u64) {
    use std::sync::atomic::{AtomicU64, Ordering};
    let fresh = super::construct::take_fresh_mask();
    let Some(name) = site_name(name_ptr, name_len, cell, "attribute name") else { return };
    if cell.is_null() {
        with_state(|s| s.borrow_mut().error.set(format!("NativeError: no inline cache cell for attribute '{name}'")));
        return;
    }
    let (has_err, obj, interp_ptr) = with_state(|s| {
        let mut st = s.borrow_mut();
        (st.error.is_some(), super::construct::take_receiver(&mut st, obj_h, fresh & 1 != 0), st.interp_ptr)
    });
    if has_err { return; }
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for assign_attr".to_string()));
        return;
    }
    let interp = unsafe { &mut *interp_ptr };
    // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（8 バイト境界）で、`AtomicU64` と同じレイアウト。
    let cell = unsafe { &*(cell as *const AtomicU64) };
    let cache = crate::ast::AttrCache(std::cell::Cell::new(cell.load(Ordering::Relaxed)));
    let r = interp.attr_assign_ic(obj, name, val, Some(&cache));
    cell.store(cache.0.get(), Ordering::Relaxed);
    if let Err(e) = r {
        with_state(|s| s.borrow_mut().error.set(e));
    }
}

/// `obj::Trait.attr`（`get_trait_attr`・1-4）。VM の `GetTraitAttr` と同じ `trait_access_evaled`。
pub(super) extern "C-unwind" fn ar_get_trait_attr(
    obj_h: i64,
    trait_ptr: *const u8,
    trait_len: i32,
    name_ptr: *const u8,
    name_len: i32,
) -> i64 {
    let Some(trait_name) = native_str(trait_ptr, trait_len, "trait name") else { return TL_NONE };
    let Some(name) = native_str(name_ptr, name_len, "attribute name") else { return TL_NONE };
    let (has_err, obj, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(obj_h), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for get_trait_attr".to_string()));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    match interp.trait_access_evaled(obj, trait_name, name) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

/// `obj::Trait.attr = v`（`assign_trait_attr`・1-4）。VM の `SetTraitAttr` と同じ `trait_assign_evaled`。
pub(super) extern "C-unwind" fn ar_assign_trait_attr(
    obj_h: i64,
    trait_ptr: *const u8,
    trait_len: i32,
    name_ptr: *const u8,
    name_len: i32,
    val_h: i64,
) {
    let Some(trait_name) = native_str(trait_ptr, trait_len, "trait name") else { return };
    let Some(name) = native_str(name_ptr, name_len, "attribute name") else { return };
    let (has_err, obj, val, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(obj_h), st.clone_value(val_h), st.interp_ptr)
    });
    if has_err { return; }
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for assign_trait_attr".to_string()));
        return;
    }
    let interp = unsafe { &mut *interp_ptr };
    if let Err(e) = interp.trait_assign_evaled(obj, trait_name, name, val) {
        with_state(|s| s.borrow_mut().error.set(e));
    }
}

pub(super) extern "C-unwind" fn ar_subscript(obj_h: i64, key_h: i64) -> i64 {
    subscript_with(obj_h, NativeKey::Handle(key_h))
}

/// `subscript_key`（speed_plan.md 2-15）: ボックスを作らないキーの添字（生の整数・定数の文字列）。
pub(super) extern "C-unwind" fn ar_subscript_key(obj_h: i64, key_kind: i32, a: i64, b: i64) -> i64 {
    match NativeKey::of(key_kind, a, b) {
        Some(key) => subscript_with(obj_h, key),
        None => TL_NONE,
    }
}

/// `contains_key`（speed_plan.md 2-15）: ボックスを作らないキーの `in`。借りたまま決まらない形は `apply_binop_dyn`（`ar_cond_binop` と同じ）。
pub(super) extern "C-unwind" fn ar_contains_key(obj_h: i64, key_kind: i32, a: i64, b: i64) -> i32 {
    let Some(key) = NativeKey::of(key_kind, a, b) else { return 0 };
    let fast = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return Some(false);
        }
        let hay = real_value(&st, obj_h)?;
        // 生成コードが次からコピーを引けるよう、set の要素のキーのコピーを作っておく（object_memory_plan.md 3-3 の ⅴ・`@_ar_set_find`）。
        // ⚠ `contains_fast_inline` の中に置かない（`set_any_equal` の呼び出し元が増え、VM の `s.add(v)` が 1 回 7 ns 遅くなった）
        if let Value::Set(items) = hay {
            if let Ok(items) = items.try_borrow() {
                items.ensure_keys();
            }
        }
        contains_fast_inline(hay, key.as_ref(&st)?)
    });
    match fast {
        Some(found) => i32::from(found),
        None => {
            let key = key.to_value();
            let key_h = push_handle(key);
            super::values::cond_binop_slow(OP_IN, key_h, obj_h)
        }
    }
}

/// 生成コードが渡すキー（`subscript_key`・`contains_key`）。
#[derive(Clone, Copy)]
enum NativeKey {
    Int(i64),
    Handle(i64),
    Lit(&'static str),
}

impl NativeKey {
    /// 知らない種類はエラーを積んで `None`。
    fn of(kind: i32, a: i64, b: i64) -> Option<NativeKey> {
        match kind {
            0 => Some(NativeKey::Int(a)),
            1 => Some(NativeKey::Handle(a)),
            2 => Some(NativeKey::Lit(lit_key(a as *const u8, b as usize))),
            other => {
                set_native_error(format!("NativeError: unknown key kind {other}"));
                None
            }
        }
    }

    /// 借りた形（決まった値のハンドル〔`None`・真偽値〕は `None`: 今までの入口が扱う）。
    #[inline]
    fn as_ref<'a>(&'a self, st: &'a NativeCallState) -> Option<KeyRef<'a>> {
        match self {
            NativeKey::Int(n) => Some(KeyRef::Int(*n)),
            NativeKey::Lit(t) => Some(KeyRef::Str(t)),
            NativeKey::Handle(h) => real_value(st, *h).map(KeyRef::of),
        }
    }

    fn to_value(self) -> Value {
        match self {
            NativeKey::Int(n) => Value::Int(n),
            NativeKey::Lit(t) => Value::str(t),
            NativeKey::Handle(h) => with_state(|s| s.borrow().clone_value(h)),
        }
    }
}

/// 生成コードの定数の文字列のキー。
#[inline]
fn lit_key(ptr: *const u8, len: usize) -> &'static str {
    // SAFETY: 生成コードが渡すのは DLL の中の定数（コンパイラが書いた UTF-8）。値は呼び出しの間だけ使う。
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len)) }
}

/// アリーナの値を借りる（`None` / `True` / `False` の決まったハンドルは `None`）。
#[inline]
fn real_value(st: &NativeCallState, h: i64) -> Option<&Value> {
    if h < 3 {
        return None;
    }
    st.arena.get(h as usize)
}

/// `set_item`（speed_plan.md 2-7）: `obj[key] = v`。数・文字列を今ある要素に差し替えるのは借りたまま、ほかは VM の `SetIndex` と同じ入口
/// （`set_item_fast` → `eval_setitem`: 格納の複製・新しいキー・範囲外・`__setitem__`・CPython のオブジェクト）。
pub(super) extern "C-unwind" fn ar_set_item(obj_h: i64, key_kind: i32, a: i64, b: i64, val_kind: i32, v: i64) {
    let Some(key) = NativeKey::of(key_kind, a, b) else { return };
    let number = match val_kind {
        1 => Some(Value::Int(v)),
        2 => Some(Value::Float(f64::from_bits(v as u64))),
        0 | 3 => None,
        other => {
            set_native_error(format!("NativeError: unknown value kind {other}"));
            return;
        }
    };
    // `Ok` = 行った（元の値は借用の外で捨てる）、`Err` = 今までの入口で行う値
    let done = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            st.fresh_mask.set(0);
            return Ok(Value::None);
        }
        let value = match number {
            Some(n) => n,
            None => match st.arena.get(v as usize) {
                Some(s) if v >= 3 && crate::interpreter::Interpreter::is_plain_scalar(s) => s.clone(),
                _ if (0..3).contains(&v) => st.clone_value(v),
                _ => return Err(None),
            },
        };
        match real_value(&st, obj_h).zip(key.as_ref(&st)) {
            Some((obj, key)) => {
                let old = replace_item_fast(obj, key, value).map_err(Some)?;
                // レシーバのフラグ（`emit_recv_fresh`）は Python のオブジェクトにだけ効く。ここで消さないと次の呼び出しに残る
                st.fresh_mask.set(0);
                Ok(old)
            }
            None => Err(Some(value)),
        }
    });
    if let Err(value) = done {
        set_item_slow(obj_h, key, value, v, val_kind == 3);
    }
}

/// [`ar_set_item`] の、今までの入口。
#[inline(never)]
fn set_item_slow(obj_h: i64, key: NativeKey, value: Option<Value>, v: i64, fresh: bool) {
    let key = key.to_value();
    let (obj, value, interp_ptr) = with_state(|s| {
        let mut st = s.borrow_mut();
        let fresh_obj = st.fresh_mask.take() & 1 != 0;
        let value = value.unwrap_or_else(|| super::construct::take_handle(&mut st, v, fresh));
        (super::construct::take_receiver(&mut st, obj_h, fresh_obj), value, st.interp_ptr)
    });
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for item assignment".to_string()));
        return;
    }
    let interp = unsafe { &mut *interp_ptr };
    let r = match interp.set_item_fast(&obj, &key, value) {
        Ok(()) => Ok(()),
        Err(value) => interp.eval_setitem(obj, key, value),
    };
    if let Err(e) = r {
        with_state(|s| s.borrow_mut().error.set(e));
    }
}

/// `elem_num_ptr`（speed_plan.md 2-7）: `xs[i] op= <数>` が読んで書く、数の要素のポインタ（[`num_item_ptr`]）。エラーが積まれていれば空。
pub(super) extern "C-unwind" fn ar_elem_num_ptr(obj_h: i64, key_kind: i32, a: i64, b: i64, kind: i32) -> *mut u64 {
    let Some(key) = NativeKey::of(key_kind, a, b) else { return std::ptr::null_mut() };
    with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return None;
        }
        num_item_ptr(real_value(&st, obj_h)?, key.as_ref(&st)?, kind == 1)
    })
    .unwrap_or(std::ptr::null_mut())
}

/// `subscript_slice`（speed_plan.md 2-21）: 切り出し。組み込みの値で境界が整数か省略なら、スライスの値を作らない。
pub(super) extern "C-unwind" fn ar_subscript_slice(obj_h: i64, kinds: i32, b: i64, e: i64, s: i64) -> i64 {
    // 状態を 1 回だけ借りてその場で積む（speed_plan.md 2-33）。リストは結果のボックスをスロットへ直接書く（[`push_with`]）
    let fast = with_state(|st| {
        let mut st = st.borrow_mut();
        if st.error.is_some() {
            return Some(TL_NONE);
        }
        let obj = real_value(&st, obj_h)?;
        let bounds = [(0, b), (2, e), (4, s)].map(|(shift, v)| slice_word(&st, kinds >> shift & 3, v));
        let [Some(b), Some(e), Some(s)] = bounds else { return None };
        if let Value::List(items) = obj {
            let rc = list_slice_fast(items, b, e, s.unwrap_or(1))?;
            return Some(push_with(&mut st.arena, || Value::List(rc)));
        }
        let v = slice_fast(obj, b, e, s.unwrap_or(1))?;
        Some(st.push_value(v))
    });
    if let Some(h) = fast {
        return h;
    }
    let Some((interp, obj, key)) = slice_operands(obj_h, kinds, [b, e, s], false) else { return TL_NONE };
    match interp.eval_subscript(obj, key) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

/// `set_slice`（speed_plan.md 2-21）: スライスへの代入（VM の `SetIndex` と同じ `eval_setitem`）。
pub(super) extern "C-unwind" fn ar_set_slice(obj_h: i64, kinds: i32, b: i64, e: i64, s: i64, v: i64) {
    let fresh = super::construct::take_fresh_mask();
    let value = with_state(|st| st.borrow().clone_value(v));
    let Some((interp, obj, key)) = slice_operands(obj_h, kinds, [b, e, s], fresh & 1 != 0) else { return };
    if let Err(e) = interp.eval_setitem(obj, key, value) {
        with_state(|s| s.borrow_mut().error.set(e));
    }
}

/// 境界 1 つ（0 = 省略・1 = `int`・2 = ハンドル）。整数か省略でなければ空。
#[inline]
fn slice_word(st: &NativeCallState, kind: i32, v: i64) -> Option<Option<i64>> {
    match kind {
        0 => Some(None),
        1 => Some(Some(v)),
        _ => match v {
            TL_NONE => Some(None),
            v if v < 3 => None,
            v => slice_bound_fast(st.arena.get(v as usize)?),
        },
    }
}

/// スライスの値を作る（今までの入口へ渡す）。エラーが積まれていれば空。
/// `fresh`: `obj_h` がこの呼び出しだけのスロット（[`super::construct::take_receiver`]）。
fn slice_operands(
    obj_h: i64,
    kinds: i32,
    words: [i64; 3],
    fresh: bool,
) -> Option<(&'static mut crate::interpreter::Interpreter, Value, Value)> {
    let (has_err, obj, parts, interp_ptr) = with_state(|s| {
        let mut st = s.borrow_mut();
        let part = |i: usize| match kinds >> (2 * i) & 3 {
            0 => Value::None,
            1 => Value::Int(words[i]),
            _ => st.clone_value(words[i]),
        };
        let parts = [part(0), part(1), part(2)];
        (st.error.is_some(), super::construct::take_receiver(&mut st, obj_h, fresh), parts, st.interp_ptr)
    });
    if has_err {
        return None;
    }
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for slicing".to_string()));
        return None;
    }
    // SAFETY: 呼び出しの間だけ使う（ほかのコールバックと同じ）
    let interp = unsafe { &mut *interp_ptr };
    let [b, e, s] = parts;
    match interp.slice_from_values(b, e, s) {
        Ok(key) => Some((interp, obj, key)),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            None
        }
    }
}

fn subscript_with(obj_h: i64, key: NativeKey) -> i64 {
    // 状態を 1 回だけ借り、結果をその場でアリーナへ積む（speed_plan.md 2-31）。⚠ 以前は借用の中で値を作って返し、借用の外の
    // `push_handle` でもう一度借りていた。返ったばかりの 32 バイトの値を 16 バイトずつ読み直して書いた直後の値を待ち（2-27・2-29 と
    // 同じ形）、`s[2]` の自己時間の 5 割がここだった
    let fast = with_state(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_some() {
            return Some(TL_NONE);
        }
        let (obj, key) = real_value(&st, obj_h).zip(key.as_ref(&st))?;
        // 文字列の 1 文字は、結果（`SharedText`）をアリーナのスロットへ直接書く。⚠ ほかのアームと `Option<Value>` で合流させると、
        // 値をスタックで組み立てて（詰め物のバイトまで 1・2・4 バイトずつ）から 16 バイトずつ写し、書いた直後の値を待った
        // （積むのは別の関数: 同じ関数に置くと、LLVM が下のアームの積む処理とまとめてスタックを通した）
        if let (Value::Str(s), KeyRef::Int(i)) = (obj, key) {
            let c = char_at(s, i)?;
            return Some(push_str_handle(&mut st.arena, c));
        }
        let r = item_fast(obj, key, Value::clone);
        // 決まった持ち手の値（`None`・真偽値・小さい整数）は、結果を写す前に見て積まない（`method_fast_in_arena` と同じ）
        if let Some(h) = fixed_handle(r.as_ref()?) {
            // 持ち物の無い値なので、捨てる処理は要らない
            std::mem::forget(r);
            return Some(h);
        }
        let v = r?;
        let h = st.arena.len() as i64;
        st.arena.push(v);
        Some(h)
    });
    match fast {
        Some(h) => h,
        None => match subscript_slow(obj_h, key) {
            Some(v) => push_handle(v),
            None => TL_NONE,
        },
    }
}

/// 文字列をアリーナへ積む（[`subscript_with`] の 1 文字）。`s` はレジスタで渡り、スロットへ直接書く（[`push_with`]）。
#[inline(never)]
fn push_str_handle(arena: &mut Vec<Value>, s: SharedText) -> i64 {
    push_with(arena, || Value::Str(s))
}

/// 今までの添字（範囲外・キーなしのエラー・`__getitem__`）。エラーは積んで `None`。
#[cold]
#[inline(never)]
fn subscript_slow(obj_h: i64, key: NativeKey) -> Option<Value> {
    let key = key.to_value();
    let (obj, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.clone_value(obj_h), st.interp_ptr)
    });
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for subscript".to_string()));
        return None;
    }
    let interp = unsafe { &mut *interp_ptr };
    match interp.eval_subscript(obj, key) {
        Ok(v) => Some(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            None
        }
    }
}

/// `subscript_num`（speed_plan.md 2-10）: 要素が数と分かっている添字。ボックスを作らずに数を返す。
///
/// リストと生の `int` の添字は、その場で要素を見る（範囲の中・種類どおりのときだけ）。ほかは今までの添字
/// （`eval_subscript`・範囲外やキーなしのエラー・`__getitem__`）を呼び、結果の型を確かめて取り出す。
pub(super) extern "C-unwind" fn ar_subscript_num(obj_h: i64, key: i64, key_kind: i32, kind: i32) -> i64 {
    enum Fast {
        Done(i64),
        Slow,
    }
    let key = if key_kind == 0 { NativeKey::Int(key) } else { NativeKey::Handle(key) };
    let fast = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return Fast::Done(0);
        }
        // リストと生の `int` は、容器の種類の振り分けの前に（いちばん多い形）
        if let (NativeKey::Int(i), Some(Value::List(l))) = (key, real_value(&st, obj_h)) {
            if let Ok(items) = l.try_borrow() {
                let i = if i < 0 { i + items.len() as i64 } else { i };
                if i >= 0 {
                    if let Some(bits) = items.get(i as usize).and_then(|v| num_bits(&v, kind)) {
                        return Fast::Done(bits);
                    }
                }
            }
            return Fast::Slow;
        }
        num_item(&st, obj_h, key, kind).map_or(Fast::Slow, Fast::Done)
    });
    match fast {
        Fast::Done(v) => v,
        Fast::Slow => subscript_num_slow(obj_h, key, kind),
    }
}

/// 借りたまま読める要素（リスト・辞書・組）の数。
#[inline]
fn num_item(st: &NativeCallState, obj_h: i64, key: NativeKey, kind: i32) -> Option<i64> {
    item_fast(real_value(st, obj_h)?, key.as_ref(st)?, |v| num_bits(v, kind))?
}

/// `subscript_lit_num`（speed_plan.md 2-15）: [`ar_subscript_num`] の、定数の文字列のキー（`d["name"]`）の版。キーの文字列を作らない。
pub(super) extern "C-unwind" fn ar_subscript_lit_num(obj_h: i64, ptr: *const u8, len: i32, kind: i32) -> i64 {
    let key = NativeKey::Lit(lit_key(ptr, len as usize));
    let fast = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return Some(0);
        }
        num_item(&st, obj_h, key, kind)
    });
    fast.unwrap_or_else(|| subscript_num_slow(obj_h, key, kind))
}

#[cold]
#[inline(never)]
fn subscript_num_slow(obj_h: i64, key: NativeKey, kind: i32) -> i64 {
    match subscript_slow(obj_h, key) {
        Some(v) => num_bits(&v, kind).unwrap_or_else(|| {
            set_num_mismatch(kind, crate::interpreter::ops::typecheck::runtime_type_name(&v));
            0
        }),
        None => 0,
    }
}

/// 大域のスロットの番号を、箇所のセル（番号 + 1・0 は未解決）から引く。覚えたスロットの名前が違えば（別のインタープリタ＝非同期のスレッドは
/// スロットのレイアウトが違いうる）引き直す。大域に無ければ `None`。
#[inline]
fn global_slot(interp: &crate::interpreter::Interpreter, cell: *mut u64, name: &str) -> Option<usize> {
    use std::sync::atomic::{AtomicU64, Ordering};
    // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（8 バイト境界）で、`AtomicU64` と同じレイアウト。
    let cell = (!cell.is_null()).then(|| unsafe { &*(cell as *const AtomicU64) });
    if let Some(c) = cell {
        let v = c.load(Ordering::Relaxed);
        if v != 0 && interp.global_slot_is(v as usize - 1, name) {
            return Some(v as usize - 1);
        }
    }
    let i = interp.vm_global_slot_of(name)?;
    if let Some(c) = cell {
        c.store(i as u64 + 1, Ordering::Relaxed);
    }
    Some(i)
}

/// 生成コードが DLL の定数として渡す名前（コンパイラが書いた UTF-8）。
pub(super) fn global_name<'a>(ptr: *const u8, len: i32) -> &'a str {
    // SAFETY: 生成コードが渡すのは DLL の中の定数で、長さも生成コードが書いた値。
    unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len as usize)) }
}

/// `get_global_ic`（speed_plan.md 2-14）: モジュールの大域を読む（箇所のセルにスロットの番号を覚える）。
/// ⚠ [`ar_get_global`] は名前を `String` に写し、スコープの鎖を名前で引く。コンパイル済みのコードは自分のモジュールの
///   大域で走る（`enter_native_globals`）ので、読むのは大域（`scopes[0]`）だけでよい（VM の `LoadGlobal` と同じ）。
pub(super) extern "C-unwind" fn ar_get_global_ic(cell: *mut u64, name_ptr: *const u8, name_len: i32) -> i64 {
    let (has_err, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    let name = global_name(name_ptr, name_len);
    if interp_ptr.is_null() {
        set_native_error(format!("NativeError: interpreter not set (looking up '{name}')"));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    let v = match global_slot(interp, cell, name) {
        Some(i) => interp.vm_global_by_slot(i),
        None => interp.builtin_value(name),
    };
    match v {
        Some(v) => push_handle(v),
        None => {
            set_native_error(format!("NameError: '{name}' is not defined"));
            TL_NONE
        }
    }
}

/// `get_global_num`（speed_plan.md 2-14）: 静的な型が数の大域を、ボックスを作らずに読む。
pub(super) extern "C-unwind" fn ar_get_global_num(cell: *mut u64, name_ptr: *const u8, name_len: i32, kind: i32) -> i64 {
    let (has_err, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err { return 0; }
    let name = global_name(name_ptr, name_len);
    if interp_ptr.is_null() {
        set_native_error(format!("NativeError: interpreter not set (looking up '{name}')"));
        return 0;
    }
    let interp = unsafe { &*interp_ptr };
    let Some(i) = global_slot(interp, cell, name) else {
        set_native_error(format!("NameError: '{name}' is not defined"));
        return 0;
    };
    match interp.global_num(i, kind) {
        Ok(bits) => bits,
        Err(got) => {
            set_num_mismatch(kind, &got);
            0
        }
    }
}

pub(super) extern "C-unwind" fn ar_get_global(name_ptr: *const u8, name_len: i32) -> i64 {
    let Some(name) = native_str(name_ptr, name_len, "global name") else { return TL_NONE };
    let name = name.to_owned();
    let (has_err, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set(format!("NativeError: interpreter not set (looking up '{name}')")));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    // 今の大域だけを引く（open_bugs.md #55・`global_var`）。C++ の中継コードが引く構造体のクラスは、ライブラリを import したモジュールの
    // どれかにある（関数の値を受け取ったモジュールは import していないことがある・open_bugs.md の #108）
    let found = interp.global_var(&name).map(|v| v.get_value());
    let found = found.or_else(|| name.starts_with(crate::interpreter::cpp_bridge::STRUCT_KEY_MARK).then(|| interp.global_value_anywhere(&name)).flatten());
    match found {
        Some(v) => push_handle(v),
        None => {
            with_state(|s| s.borrow_mut().error.set(format!("NameError: '{name}' is not defined")));
            TL_NONE
        }
    }
}
