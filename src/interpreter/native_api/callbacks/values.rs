// native_api/callbacks/values.rs — 値を作る・真偽・演算・長さなど、値そのものを扱うコールバック。

use super::*;
use crate::interpreter::ops::item_fast::contains_fast_inline;
use crate::interpreter::KeyRef;
use crate::shared_text::{SharedText, TextWriter};

pub(super) extern "C-unwind" fn ar_make_int(n: i64) -> i64 {
    match fixed_handle(&Value::Int(n)) {
        Some(h) => h,
        None => push_built(|| Value::Int(n)),
    }
}

pub(super) extern "C-unwind" fn ar_make_float(f: f64) -> i64 {
    push_built(|| Value::Float(f))
}

pub(super) extern "C-unwind" fn ar_make_str(ptr: *const u8, len: i32) -> i64 {
    let Some(text) = native_str(ptr, len, "string") else { return TL_NONE };
    let text = SharedText::from(text);
    push_built(|| Value::Str(text))
}

/// 文字列のリテラルを呼び出し箇所ごとに 1 回だけ作る（`make_str_ic`・11-2・D-12）。
///
/// `cell`（DLL の中の箇所ごとの `u64`・プロセスに 1 つ）には、初めて評価したときにプロセスで一意の番号を入れる。
/// 文字列はスレッドの状態の表 `str_consts` のその番号の位置に置き、以後は参照数の加算で積む（VM の定数表と同じ）。
/// 別のスレッド（非同期タスクのワーカー）は同じ番号で自分の表に作る（`SharedText` はスレッドをまたげない）。
/// ⚠ 中身の検査（UTF-8）はスレッドごとに初めて作るときだけ（中身は箇所ごとに変わらない）。
pub(super) extern "C-unwind" fn ar_make_str_ic(cell: *mut u64, ptr: *const u8, len: i32) -> i64 {
    if cell.is_null() {
        return ar_make_str(ptr, len);
    }
    let idx = site_index(cell);
    // 表から借りて、コピーを新しいスロットへ直接作る（2-34）。⚠ 以前はコピーを `Option<Value>` で取り出してから積み、`join` の 1/4 がここだった
    let hit = with_state_once(|s| {
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        let Some(Some(Value::Str(text))) = st.str_consts.get(idx) else { return None };
        Some(push_with(&mut st.arena, || Value::Str(text.clone())))
    });
    if let Some(h) = hit {
        return h;
    }
    let Some(text) = native_str(ptr, len, "string") else { return TL_NONE };
    let v = Value::str(text);
    with_state(|s| {
        let mut st = s.borrow_mut();
        if st.str_consts.len() <= idx {
            st.str_consts.resize(idx + 1, None);
        }
        st.str_consts[idx] = Some(v.clone());
        st.push_value(v)
    })
}

/// 箇所のセルの番号（プロセスで一意・初めて聞かれたときに振る）。スレッドの状態の表の位置に使う。
#[inline]
pub(super) fn site_index(cell: *mut u64) -> usize {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT_ID: AtomicU64 = AtomicU64::new(1);
    // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（8 バイト境界）で、`AtomicU64` と同じレイアウト。
    let cell = unsafe { &*(cell as *const AtomicU64) };
    let mut id = cell.load(Ordering::Relaxed);
    if id == 0 {
        let fresh = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        // 別のスレッドが先に入れたらその番号を使う（どちらの番号でも同じ値になる）
        id = match cell.compare_exchange(0, fresh, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => fresh,
            Err(cur) => cur,
        };
    }
    (id - 1) as usize
}

/// `enum_member_ic`（speed_plan.md 2-16）: `Color.GREEN`（このモジュールの enum のメンバー）。箇所ごとに 1 回だけ引いて、スレッドの状態に
/// 覚える（enum は宣言し直せず、メンバーは `const` なので、引き直しても同じ値）。enum のメンバーでなければ覚えない。
pub(super) extern "C-unwind" fn ar_enum_member_ic(cell: *mut u64, enum_ptr: *const u8, enum_len: i32, name_ptr: *const u8, name_len: i32) -> i64 {
    let idx = (!cell.is_null()).then(|| site_index(cell));
    let hit = with_state(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_some() {
            return Some(TL_NONE);
        }
        // SAFETY: ネイティブの呼び出しの間は、状態のインタープリタは生きている
        let uid = unsafe { st.interp_ptr.as_ref() }?.uid;
        if st.enum_consts_uid != uid {
            st.enum_consts.clear();
            st.enum_consts_uid = uid;
        }
        let st = &mut *st;
        let v = st.enum_consts.get(idx?)?.as_ref()?;
        Some(push_clone(&mut st.arena, v))
    });
    if let Some(h) = hit {
        return h;
    }
    let Some(name) = native_str(name_ptr, name_len, "enum member") else { return TL_NONE };
    let class_h = ar_get_global(enum_ptr, enum_len);
    let (class, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.clone_value(class_h), st.interp_ptr)
    });
    if interp_ptr.is_null() || with_state(|s| s.borrow().error.is_some()) {
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    match interp.get_attr_val(class, name, None) {
        Ok(v) => with_state(|s| {
            let mut st = s.borrow_mut();
            let member = matches!(&v, Value::Instance(i) if i.borrow().class().enum_of.is_some());
            if let (Some(i), true) = (idx, member) {
                if st.enum_consts.len() <= i {
                    st.enum_consts.resize(i + 1, None);
                }
                st.enum_consts[i] = Some(v.clone());
            }
            st.push_value(v)
        }),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

/// `eq_enum_member`（speed_plan.md 2-16）: `値 == Color.GREEN`。覚えてあるメンバーと借りたまま比べ、決まらなければメンバーを読んで今までの
/// `==`（`cond_binop_slow`）。
pub(super) extern "C-unwind" fn ar_eq_enum_member(
    value_h: i64,
    cell: *mut u64,
    enum_ptr: *const u8,
    enum_len: i32,
    name_ptr: *const u8,
    name_len: i32,
) -> i32 {
    if !cell.is_null() {
        let idx = site_index(cell);
        let fast = with_state(|s| {
            let st = s.borrow();
            if st.error.is_some() {
                return Some(false);
            }
            // SAFETY: ネイティブの呼び出しの間は、状態のインタープリタは生きている
            if st.enum_consts_uid != unsafe { st.interp_ptr.as_ref() }?.uid {
                return None;
            }
            match (st.arena.get(value_h as usize), st.enum_consts.get(idx)) {
                (Some(Value::Instance(x)), Some(Some(Value::Instance(m)))) => crate::interpreter::ops::item_fast::enum_eq_fast(x, m),
                _ => None,
            }
        });
        if let Some(eq) = fast {
            return i32::from(eq);
        }
    }
    let member = ar_enum_member_ic(cell, enum_ptr, enum_len, name_ptr, name_len);
    if with_state(|s| s.borrow().error.is_some()) {
        return 0;
    }
    ar_cond_binop(OP_EQ, value_h, member)
}

// Build list/tuple/dict in one borrow: clone all items then push the container.
pub(super) extern "C-unwind" fn ar_make_list(items_ptr: *const i64, n: i32) -> i64 {
    with_state(|s| {
        let mut st = s.borrow_mut();
        let items: Vec<Value> = (0..n as usize)
            .map(|i| st.clone_value(unsafe { *items_ptr.add(i) }))
            .collect();
        let list = crate::interpreter::ListRef::new(items);
        st.push_value(Value::List(list))
    })
}

/// `make_seq`（speed_plan.md 2-26・2-22）: リスト・タプル・set のリテラル。数はボックスに入れずに受け、作りたての要素はスロットから取り出す。set は VM と
/// 同じ `vm_build_set`（重なりを除く・集合に入れられない値のエラー）。先に積まれたエラーがあれば何もしない。
pub(super) extern "C-unwind" fn ar_make_seq(kind: i32, args: *const ArArg, n: i32, fresh: u32) -> i64 {
    make_seq_with(kind, args, n, fresh, crate::ast::ListElemKind::Val)
}

/// `make_seq_of`（object_memory_plan.md 3-1 の ⅲ の ②）: [`ar_make_seq`] と同じで、リストは型検査が書いた配列の種類 `elem`
/// （`ast::ListElemKind` の数）へ詰める（VM の `PackElems`・`BuildEmptyListOf` と同じ。入らない要素があれば `Value` の配列のまま）。
pub(super) extern "C-unwind" fn ar_make_seq_of(kind: i32, args: *const ArArg, n: i32, fresh: u32, elem: i32) -> i64 {
    let elem = u8::try_from(elem).map_or(crate::ast::ListElemKind::Val, crate::ast::ListElemKind::from_u8);
    make_seq_with(kind, args, n, fresh, elem)
}

/// 配列の種類 `elem` が数で、`args` が全部その種類の数（ボックスに入れずに渡したもの）なら、その数の配列の `list`。ほかは `None`
/// （ハンドルで渡した要素があるもの・ほかの種類は、呼ぶ側が値を取り出してから詰める）。
///
/// 例: `number_list_of(args, ListElemKind::I64)`
#[inline(always)]
fn number_list_of(args: &[ArArg], elem: crate::ast::ListElemKind) -> Option<crate::interpreter::ListData> {
    use crate::ast::ListElemKind;
    let all = |kind: i64| args.iter().all(|a| a.kind == kind);
    match elem {
        ListElemKind::I64 if all(1) => Some(args.iter().map(|a| a.a).collect::<Vec<i64>>().into()),
        ListElemKind::F64 if all(2) => Some(args.iter().map(|a| f64::from_bits(a.a as u64)).collect::<Vec<f64>>().into()),
        _ => None,
    }
}

/// [`ar_make_seq`] / [`ar_make_seq_of`] の本体。`elem` はリストの配列の種類。
fn make_seq_with(kind: i32, args: *const ArArg, n: i32, fresh: u32, elem: crate::ast::ListElemKind) -> i64 {
    // SAFETY: 生成コードが並べた `n` 個。
    let args = if n <= 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(args, n as usize) } };
    let made = with_state(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_some() {
            return Ok(TL_NONE);
        }
        // 数の `list` は、`Value` の配列を作らずに数の配列へ直接書く（object_memory_plan.md 4-5）
        if kind == 0 {
            if let Some(data) = number_list_of(args, elem) {
                return Ok(push_with(&mut st.arena, || Value::List(crate::interpreter::ListRef::from_data(data))));
            }
        }
        let mut items: Vec<Value> = Vec::with_capacity(args.len());
        // ⚠ 種類ごとに、要素の領域へ直接書く（一時の値にしてから写すと、書いた直後の値を 16 バイトで読み直して待つ・`write_clone` の注）
        for (i, (a, slot)) in args.iter().zip(items.spare_capacity_mut()).enumerate() {
            match a.kind {
                1 => slot.write(Value::Int(a.a)),
                2 => slot.write(Value::Float(f64::from_bits(a.a as u64))),
                _ => slot.write(super::construct::take_handle(&mut st, a.a, fresh & 1u32.checked_shl(i as u32 + 1).unwrap_or(0) != 0)),
            };
        }
        // SAFETY: 上で `args.len()` 個を書いた（確保した数と同じ）
        unsafe { items.set_len(args.len()) };
        // ボックスをスロットへ直接書く（`push_with`・speed_plan.md 2-33）
        match kind {
            0 => Ok(push_with(&mut st.arena, || {
                Value::List(crate::interpreter::ListRef::from_data(crate::interpreter::ListData::packed(items, elem)))
            })),
            1 => Ok(push_with(&mut st.arena, || Value::Tuple(crate::interpreter::ShRc::new(TupleData::new(items))))),
            _ => Err((items, st.interp_ptr)),
        }
    });
    let (items, interp_ptr) = match made {
        Ok(h) => return h,
        Err(m) => m,
    };
    if kind != 2 || interp_ptr.is_null() {
        set_native_error(format!("NativeError: unknown sequence kind {kind} or interpreter not set"));
        return TL_NONE;
    }
    // SAFETY: 呼び出しの間だけ使う（ほかのコールバックと同じ）。`==` は利用者のコードを走らせうるので、状態を借りずに作る
    match unsafe { &*interp_ptr }.vm_build_set(items) {
        Ok(v) => push_handle(v),
        Err(e) => {
            set_native_error(e);
            TL_NONE
        }
    }
}

pub(super) extern "C-unwind" fn ar_make_tuple(items_ptr: *const i64, n: i32) -> i64 {
    with_state(|s| {
        let mut st = s.borrow_mut();
        let elements: Vec<Value> = (0..n as usize)
            .map(|i| st.clone_value(unsafe { *items_ptr.add(i) }))
            .collect();
        let tuple = crate::interpreter::ShRc::new(TupleData::new(elements));
        st.push_value(Value::Tuple(tuple))
    })
}

pub(super) extern "C-unwind" fn ar_make_dict(keys_ptr: *const i64, vals_ptr: *const i64, n: i32) -> i64 {
    make_dict_with(keys_ptr, vals_ptr, n, crate::ast::ListElemKind::Val, 0)
}

/// `make_dict_of`（object_memory_plan.md 3-3 の ⅳ）: [`ar_make_dict`] と同じ辞書を、値の配列を型検査が書いた種類 `elem`（`ast::ListElemKind` の数）
/// に詰めて作る（VM の辞書のリテラルと同じ・`PackElems`）。生成コードが表から値を読めるように（`@_ar_dict_val` は数の配列だけ読む）。
/// 配列の種類は値の意味を変えない（入らない値が来たら `Value` の配列のまま）。
/// `elem` の下の 8 ビットが種類で、bit 8 + i は、値 i をスロットから取り出すか（生成コードはそのスロットを二度と読まない）: 作りたての値と、代入
/// `self.d = {"k": self.d}` の書き換えるフィールドの今の値。スロットに残すと、辞書が共有した値を持つと見えて、代入のたびに写した（open_bugs.md
/// の #79）。⚠ 上のビットを知らない exe は、種類が分からないとみなして
/// `Value` の配列で作り、取り出さない（格納で写すだけで、結果は同じ）。
pub(super) extern "C-unwind" fn ar_make_dict_of(keys_ptr: *const i64, vals_ptr: *const i64, n: i32, elem: i32) -> i64 {
    let kind = crate::ast::ListElemKind::from_u8((elem & 0xff) as u8);
    make_dict_with(keys_ptr, vals_ptr, n, kind, (elem as u32) >> 8)
}

/// [`ar_make_dict`] / [`ar_make_dict_of`] の本体。直前の `CB_SET_FRESH` のフラグ（bit i+1 = 値 i）の付いた Python のオブジェクトはスロットから
/// 取り出す（残すと CPython の参照が 1 つ多くなる・full_compile_plan.md 5-4）。`moved` のビット i があれば、値 i をどの種類でも取り出す
/// （[`ar_make_dict_of`]）。
///
/// キーのクラスの `__hash__` / `__eq__` は利用者のコードなので、状態を借りずに走らせる（full_compile_plan.md 6-4。⚠ 以前は `__hash__` を呼べない検索で入れたので、`{P(1): 1}` がコンパイル済みの
/// ときだけ `TypeError` だった）。
fn make_dict_with(keys_ptr: *const i64, vals_ptr: *const i64, n: i32, elem: crate::ast::ListElemKind, moved: u32) -> i64 {
    let n = n.max(0) as usize;
    // SAFETY: 生成コードが並べた `n` 個ずつのハンドル（空なら読まない）
    let (keys, vals) = match n {
        0 => (&[][..], &[][..]),
        _ => unsafe { (std::slice::from_raw_parts(keys_ptr, n), std::slice::from_raw_parts(vals_ptr, n)) },
    };
    let made = with_state(|s| {
        let mut st = s.borrow_mut();
        let fresh = st.fresh_mask.take();
        let take = |st: &mut crate::interpreter::native_api::NativeCallState, i: usize, v: i64| {
            if moved.checked_shr(i as u32).unwrap_or(0) & 1 != 0 {
                super::construct::take_handle(st, v, true)
            } else {
                super::construct::take_receiver(st, v, i < 31 && fresh >> (i + 1) & 1 != 0)
            }
        };
        if !keys.iter().all(|&k| st.arena.get(k as usize).is_some_and(plain_key)) {
            let pairs: Vec<(Value, Value)> = keys
                .iter()
                .zip(vals)
                .enumerate()
                .map(|(i, (&k, &v))| (st.clone_value(k), take(&mut st, i, v)))
                .collect();
            return Err((pairs, st.interp_ptr));
        }
        let mut dict = DictData::new("Any".to_string(), "Any".to_string());
        for (i, (&k, &v)) in keys.iter().zip(vals).enumerate() {
            let k = st.clone_value(k);
            let v = take(&mut st, i, v);
            // ⚠ ここは `extern "C"` で `Result` を返せないので、**エラースロットへ積む**
            // （`take_error` が呼び出し境界で拾う）。黙って捨てない（B1-a）。
            if let Err(e) = crate::interpreter::Interpreter::dict_set_pure(&mut dict, k, v) {
                if st.error.is_none() {
                    st.error.set(e);
                }
                break;
            }
        }
        if elem != crate::ast::ListElemKind::Val {
            dict.pack_values(elem);
        }
        Ok(st.push_value(Value::Dict(crate::interpreter::DictRef::new(dict))))
    });
    let (pairs, interp_ptr) = match made {
        Ok(h) => return h,
        Err(m) => m,
    };
    match build_dict(pairs, interp_ptr, elem) {
        Ok(v) => push_handle(v),
        Err(e) => {
            set_native_error(e);
            TL_NONE
        }
    }
}

/// 辞書のキー `v` のハッシュと等値が、利用者のコードを呼ばずに決まるか（数・文字列・`None` と、それだけのタプル）。
fn plain_key(v: &Value) -> bool {
    match v {
        Value::Int(_) | Value::Float(_) | Value::Str(_) | Value::Bool(_) | Value::None => true,
        Value::Tuple(t) => t.values.iter().all(plain_key),
        // ほかの値は、インタープリターで調べる（利用者のコードが無ければ、結果は同じ）
        _ => false,
    }
}

/// キーと値の組 `pairs` の辞書を、キーの `__hash__` / `__eq__` を呼んで作る。値の配列は `elem` の種類に詰める（入らない値があれば `Value` の配列のまま）。
fn build_dict(pairs: Vec<(Value, Value)>, interp_ptr: *mut crate::interpreter::Interpreter, elem: crate::ast::ListElemKind) -> Result<Value, String> {
    if interp_ptr.is_null() {
        return Err("NativeError: interpreter not set".to_string());
    }
    // SAFETY: 呼び出しの間だけ使う（ほかのコールバックと同じ）。状態は借りていない
    let interp = unsafe { &mut *interp_ptr };
    let d = crate::interpreter::DictRef::new(DictData::new("Any".to_string(), "Any".to_string()));
    for (k, v) in pairs {
        interp.dict_put_owned(&d, k, v)?;
    }
    if elem != crate::ast::ListElemKind::Val {
        d.borrow_mut().pack_values(elem);
    }
    Ok(Value::Dict(d))
}

pub(super) extern "C-unwind" fn ar_is_truthy(h: i64) -> i32 {
    // Phase 1: extract value and interp_ptr.
    let (v, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.clone_value(h), st.interp_ptr)
    });
    if interp_ptr.is_null() {
        return match &v {
            Value::None => 0,
            Value::Bool(b) => i32::from(*b),
            Value::Int(n) => i32::from(*n != 0),
            Value::Float(f) => i32::from(*f != 0.0),
            Value::Str(s) => i32::from(!s.is_empty()),
            _ => 1,
        };
    }
    // VM の条件と同じ `eval_truthy`（`__bool__` を呼ぶ・native_object_access_plan.md 1-14）。⚠ 以前は `is_truthy` で
    // `__bool__` を見ていなかった。失敗は呼び出しの出口で例外になる（ほかのコールバックと同じ）。
    let interp = unsafe { &mut *interp_ptr };
    match interp.eval_truthy(&v) {
        Ok(b) => i32::from(b),
        Err(e) => {
            with_state(|s| {
                let mut st = s.borrow_mut();
                if st.error.is_none() {
                    st.error.set(e);
                }
            });
            0
        }
    }
}

pub(super) extern "C-unwind" fn ar_binop(op: i32, a: i64, b: i64) -> i64 {
    let (has_err, lhs, rhs, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(a), st.clone_value(b), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    let ast_op = match i32_to_binop(op) {
        Some(o) => o,
        None => {
            with_state(|s| s.borrow_mut().error.set(format!("NativeError: invalid binop code {op}")));
            return TL_NONE;
        }
    };
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for binop".to_string()));
        return TL_NONE;
    }
    // VM の `BinOp` と同じ `apply_binop_dyn`（`__add__` / `__eq__` などを呼ぶ・`in` の `__eq__`・1-14）。
    // ⚠ 以前は `apply_binop` で演算子のメソッドを見ず、`a + b` が TypeError、`a == b` が `__eq__` でなく構造の比較になっていた。
    let interp = unsafe { &mut *interp_ptr };
    match interp.apply_binop_dyn(&ast_op, lhs, rhs) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

pub(super) extern "C-unwind" fn ar_unop(op: i32, a: i64) -> i64 {
    let (has_err, operand, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(a), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    use crate::ast::UnaryOp;
    let ast_op = match op {
        UOP_NEG => UnaryOp::Neg,
        UOP_NOT => UnaryOp::Not,
        UOP_BIT_NOT => UnaryOp::BitNot,
        _ => {
            with_state(|s| s.borrow_mut().error.set(format!("NativeError: invalid unop code {op}")));
            return TL_NONE;
        }
    };
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for unop".to_string()));
        return TL_NONE;
    }
    // VM の単項演算と同じ `apply_unary_dyn`（`__neg__` などを呼ぶ・1-14）。⚠ 以前は `apply_unary` で見ていなかった。
    let interp = unsafe { &mut *interp_ptr };
    match interp.apply_unary_dyn(&ast_op, operand) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

pub(super) extern "C-unwind" fn ar_is_type(obj_h: i64, name_ptr: *const u8, name_len: i32) -> i64 {
    let Some(name) = native_str(name_ptr, name_len, "type name") else { return TL_NONE };
    let (obj, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.clone_value(obj_h), st.interp_ptr)
    });
    let result = if !interp_ptr.is_null() {
        let interp = unsafe { &*interp_ptr };
        interp.value_is_type(&obj, name)
    } else {
        match &obj {
            Value::Int(_) => name == "int",
            Value::Float(_) => name == "float",
            Value::Str(_) => name == "str",
            Value::Bool(_) => name == "bool",
            Value::None => name == "None" || name == "NoneType",
            Value::List(_) => name == "list" || name == "list_like",
            Value::FrozenList { .. } => name == "fixed_list" || name == "list_like",
            Value::Dict(_) => name == "dict",
            Value::Tuple(_) => name == "tuple",
            _ => false,
        }
    };
    if result { TL_TRUE } else { TL_FALSE }
}

/// `cond_binop`（speed_plan.md 2-11）: 比較・`in`・`===` の結果を、ボックス（真偽値のハンドル）を作らずに 0 / 1 で返す。
///
/// 文字列どうしはその場で比べる（`apply_binop` と同じ規則）。ほかは [`ar_binop`] と同じ `apply_binop_dyn`（`__eq__` などを
/// 呼ぶ）。結果が真偽値でなければ [`ar_is_truthy`] と同じ規則で判定する。⚠ エラーは積んで 0（ほかのコールバックと同じ）。
pub(super) extern "C-unwind" fn ar_cond_binop(op: i32, a: i64, b: i64) -> i32 {
    let fast = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return Some(0);
        }
        let (x, y) = match (st.arena.get(a as usize), st.arena.get(b as usize)) {
            (Some(Value::Str(x)), Some(Value::Str(y))) => (x, y),
            // `in`: 借りたまま探せる形は容器を写さない（2-15）。⚠ 決まったハンドル（`None`・真偽値）は値のスロットを持たない
            (Some(x), Some(hay)) if (op == OP_IN || op == OP_NOTIN) && a >= 3 && b >= 3 => {
                return contains_fast_inline(hay, KeyRef::of(x)).map(|found| i32::from(found == (op == OP_IN)));
            }
            (Some(Value::Instance(x)), Some(Value::Instance(y))) if op == OP_EQ || op == OP_NE => {
                let eq = crate::interpreter::ops::item_fast::enum_eq_fast(x, y)?;
                return Some(i32::from(eq == (op == OP_EQ)));
            }
            _ => return None,
        };
        let r = match op {
            OP_EQ => x == y,
            OP_NE => x != y,
            OP_LT => x < y,
            OP_LE => x <= y,
            OP_GT => x > y,
            OP_GE => x >= y,
            OP_IN => y.contains(&**x),
            OP_NOTIN => !y.contains(&**x),
            _ => return None,
        };
        Some(i32::from(r))
    });
    match fast {
        Some(r) => r,
        None => cond_binop_slow(op, a, b),
    }
}

#[inline(never)]
pub(super) fn cond_binop_slow(op: i32, a: i64, b: i64) -> i32 {
    let (lhs, rhs, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.clone_value(a), st.clone_value(b), st.interp_ptr)
    });
    let Some(ast_op) = i32_to_binop(op) else {
        with_state(|s| s.borrow_mut().error.set(format!("NativeError: invalid binop code {op}")));
        return 0;
    };
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for binop".to_string()));
        return 0;
    }
    let interp = unsafe { &mut *interp_ptr };
    let r = match interp.apply_binop_dyn(&ast_op, lhs, rhs) {
        Ok(Value::Bool(b)) => Ok(b),
        Ok(v) => interp.eval_truthy(&v),
        Err(e) => Err(e),
    };
    r.map_or_else(
        |e| {
            with_state(|s| {
                let mut st = s.borrow_mut();
                if st.error.is_none() {
                    st.error.set(e);
                }
            });
            0
        },
        i32::from,
    )
}

/// `is_type_ic`（speed_plan.md 2-11）: `x is T`。判定は [`ar_is_type`] と同じ `value_is_type`。
///
/// 値がクラスのインスタンスなら、クラスごとの答えを箇所のセルに覚える（答えはクラスと型の名前だけで決まる: 名前は
/// このモジュールの大域のクラス・trait・protocol で、実行中に別のものへ束縛し直せない。[`ar_method_guard`] と同じ）。セルの
/// 下位 1 bit が答え、残りがクラスの型記述子のポインタ（64 バイト境界なので下位 bit は 0・object_memory_plan.md 2-1）。⚠ インスタンスでない値は覚えない（組み込みの型は値の種類を見るだけ、CPython の
/// オブジェクトはオブジェクトごとに違う）。
pub(super) extern "C-unwind" fn ar_is_type_ic(cell: *mut u64, obj_h: i64, name_ptr: *const u8, name_len: i32) -> i32 {
    use std::sync::atomic::{AtomicU64, Ordering};
    let class_addr = with_state(|s| match s.borrow().arena.get(obj_h as usize) {
        Some(Value::Instance(rc)) => rc.try_borrow().ok().map(|i| i.class_desc().addr() as u64),
        _ => None,
    });
    let known = match class_addr {
        Some(key) if !cell.is_null() => {
            // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（8 バイト境界）で、`AtomicU64` と同じレイアウト。
            let cell = unsafe { &*(cell as *const AtomicU64) };
            let v = cell.load(Ordering::Relaxed);
            if v & !1 == key {
                return (v & 1) as i32;
            }
            Some((cell, key))
        }
        _ => None,
    };
    let answer = i32::from(ar_is_type(obj_h, name_ptr, name_len) == TL_TRUE);
    if let Some((cell, key)) = known {
        // 名前を正しく読めなかったとき（エラーが積まれる）は覚えない
        if with_state(|s| s.borrow().error.is_none()) {
            cell.store(key | answer as u64, Ordering::Relaxed);
        }
    }
    answer
}

/// `char*` / `wchar_t*` の戻り値（4-3・D-9）。`len` バイトを `bytes` へコピーする（借用なので解放しない・D-7）。
pub(super) extern "C-unwind" fn ar_make_bytes(ptr: *const u8, len: i64) -> i64 {
    if len < 0 || (ptr.is_null() && len > 0) {
        set_argument_error(format!("RuntimeError: invalid byte string from native code (len {len})"));
        return TL_NONE;
    }
    // SAFETY: 中継コードが NUL 終端の長さ（`wchar_t` は 2 倍）を数えて渡す。長さ 0 は NULL でも空。
    let data = if len == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(ptr, len as usize) }.to_vec() };
    push_handle(Value::bytes(data))
}

/// ポインタの戻り値（4-3・D-7・D-8）。借用の `Ptr[elem]`（Arrow は解放しない）。NULL は `None`。
/// ⚠ DLL への参照は持たせない: C の DLL は中継 DLL が `LoadLibrary` したまま解放しないので、プロセスが終わるまで
///   アンロードされない（`PtrProtocol` の解放関数を持つ所有の `Ptr` は 4-5 で扱う）。
pub(super) extern "C-unwind" fn ar_make_ptr(address: u64, elem: *const u8, elem_len: i32) -> i64 {
    if address == 0 {
        return TL_NONE;
    }
    let Some(elem) = native_str(elem, elem_len, "pointer element type") else { return TL_NONE };
    match crate::interpreter::PtrHandle::new(address, elem, 0, None, crate::interpreter::PtrOwner::Borrowed, None) {
        Ok(h) => push_handle(Value::Ptr(std::sync::Arc::new(h))),
        Err(e) => {
            set_argument_error(e);
            TL_NONE
        }
    }
}

// ── Feature-extension callbacks ──────────────────────────────────────────────

pub(super) extern "C-unwind" fn ar_list_append(list_h: i64, item_h: i64) -> i64 {
    // Clone the Rc (cheap) while holding the borrow, then mutate outside.
    let (has_err, item, maybe_list) = with_state(|s| {
        let st = s.borrow();
        let item = st.clone_value(item_h);
        let maybe_list = if let Some(Value::List(list)) = st.arena.get(list_h as usize) {
            Some(list.clone())
        } else {
            None
        };
        (st.error.is_some(), item, maybe_list)
    });
    if has_err { return list_h; }
    if let Some(list_rc) = maybe_list {
        list_rc.borrow_mut().push(item);
    }
    list_h
}

/// `len(x)`（`len`・native_object_access_plan.md 5-2）。組み込みの `len` と同じ `len_of`（唯一の実装）を呼び、
/// 結果を生の int で返す。⚠ 以前の生成コードは `len` を `CB_GET_GLOBAL` で値として引き、`CB_CALL_FN` で呼んで
/// ハンドルを受け、`CB_TO_INT` で開けていた。
pub(super) extern "C-unwind" fn ar_len(h: i64) -> i64 {
    // 組み込みのコンテナは複製せずに数える（speed_plan.md 2-13）
    let fast = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return Some(0);
        }
        st.arena.get(h as usize).and_then(crate::interpreter::eval::fast_len)
    });
    if let Some(n) = fast { return n; }
    let (v, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.clone_value(h), st.interp_ptr)
    });
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for len".to_string()));
        return 0;
    }
    match unsafe { &mut *interp_ptr }.len_of(v) {
        Ok(Value::Int(n)) => n,
        Ok(other) => {
            with_state(|s| s.borrow_mut().error.set(format!("TypeError: len() returned a non-int value: {other:?}")));
            0
        }
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            0
        }
    }
}

/// `num_of`（speed_plan.md 2-13）: `int(x)` / `float(x)` / `ord(x)` の数を、ボックスを作らずに返す（`float` はビットのまま）。
/// 決まらない値（エラー・珍しい型）は VM と同じ名前の入口へ渡す。
pub(super) extern "C-unwind" fn ar_num_of(h: i64, code: i32) -> i64 {
    use crate::interpreter::{eval, FastBuiltin};
    let id = FastBuiltin::from_code(code).unwrap_or(FastBuiltin::Other);
    let fast = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return Some(0);
        }
        let v = st.arena.get(h as usize)?;
        match id {
            FastBuiltin::Int => eval::fast_int(v),
            FastBuiltin::Float => eval::fast_float(v).map(|f| f.to_bits() as i64),
            FastBuiltin::Ord => eval::fast_ord(v),
            _ => None,
        }
    });
    match fast {
        Some(n) => n,
        None => num_of_slow(h, id),
    }
}

#[inline(never)]
fn num_of_slow(h: i64, id: crate::interpreter::FastBuiltin) -> i64 {
    let (v, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.clone_value(h), st.interp_ptr)
    });
    if interp_ptr.is_null() {
        set_native_error(format!("NativeError: interpreter not set (calling '{}')", id.name()));
        return 0;
    }
    let r = unsafe { &mut *interp_ptr }.call_fast_builtin_slow(id, vec![v]);
    match r {
        Ok(Value::Int(n)) => n,
        Ok(Value::Float(f)) => f.to_bits() as i64,
        Ok(other) => {
            set_native_error(format!("TypeError: {}() returned a non-number value: {other:?}", id.name()));
            0
        }
        Err(e) => {
            set_native_error(e);
            0
        }
    }
}

/// `str_concat`（speed_plan.md 2-2・2-32）: 文字列の連結を 1 回で。状態を 1 回だけ借りて、長さを先に数えてから値を 1 つ作る。
/// 先頭の文字列のボックスに余白があれば書き足す（[`SharedText::join`]。`s += ..` も `s = s + ..` も）。
/// 文字列でない値があれば（静的な型と違う・`s += ..` の `s` がほかの型）、今までの演算と同じ順で計算する。
/// `str_concat_at`（object_memory_plan.md 3-1 の ⅴ の ①）も同じ関数で、部分の種類 4（スロットを持つクラスの `str` のスロットのポインタ）を
/// 使う生成コードはこちらを呼ぶ。
pub(super) extern "C-unwind" fn ar_str_concat(first: i64, parts: *const ArTextPart, n: i32) -> i64 {
    // SAFETY: 生成コードがスタックに並べた `n` 個。
    let parts = if n <= 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(parts, n as usize) } };
    let done = with_state(|s| {
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        if st.error.is_some() {
            return Some(TL_NONE);
        }
        let text = concat_parts(&st.arena, &mut st.number_scratch, first, parts, false)?;
        Some(push_with(&mut st.arena, || Value::Str(text)))
    });
    match done {
        Some(h) => h,
        None => str_concat_slow(first, parts),
    }
}

/// 生成コードの `str` の領域（`SharedText` のレイアウト・ボックスのポインタが空なら値を持たない・object_memory_plan.md 3-13）を読み書きする型。
type StrSlot = Option<SharedText>;

/// `str_concat_into` / `str_concat_into_h`（object_memory_plan.md 3-13 の ⅰ）: 連結 `parts`（`ArTextPart`・種類 4 は `str` のスロットか領域のポインタ）の結果を、生成コードの
/// `str` の領域 `slot` へ書く（前の値は手放す・アリーナに積まない）。`s += x` は先頭の部分が領域そのもので、ボックスに余白があれば書き足す
/// （[`SharedText::join`]）。エラーが積まれていれば何もしない（領域はそのまま）。文字列でない値が来たら（型の穴）今までの演算で連結し、
/// 結果が文字列でなければ `TypeError`（領域は `str` しか持てない・黙って置き換えない）。
/// `str_concat_into` は部分にハンドル（種類 0）を含まない生成コードが、150 は含む生成コードが呼ぶ（同じ関数・3-15 の頼り方を分ける）。
/// 先頭の部分が書く領域そのもの（`s += ..` / `s = s + ..`）なら、領域の値を結果で置き換える連結（`SharedText::join_as` の `replacing`・3-13 の ⅴ・参照カウントが 1 ならボックスを伸ばす）。
pub(super) extern "C-unwind" fn ar_str_concat_into(slot: *mut u8, parts: *const ArTextPart, n: i32) {
    // SAFETY: 生成コードがスタックに並べた `n` 個。
    let parts = if n <= 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(parts, n as usize) } };
    let replacing = parts.first().is_some_and(|p| p.kind == 4 && p.a as usize == slot as usize);
    let done = with_state(|s| {
        let mut guard = s.borrow_mut();
        let st = &mut *guard;
        if st.error.is_some() {
            return Some(None);
        }
        concat_parts(&st.arena, &mut st.number_scratch, -1, parts, replacing).map(Some)
    });
    let text = match done {
        Some(None) => return,
        Some(Some(t)) => t,
        None => {
            let h = str_concat_slow(-1, parts);
            match clone_value_at(h) {
                Value::Str(t) => t,
                _ if with_state(|s| s.borrow().error.is_some()) => return,
                other => {
                    set_native_error(format!("TypeError: expected 'str' (the static type of the value), but got '{}' at run time", crate::interpreter::ops::typecheck::runtime_type_name(&other)));
                    return;
                }
            }
        }
    };
    // SAFETY: 生成コードの `str` の領域（16 バイト・8 バイト境界）。部分は全部読み終えた（`text` は新しい値）ので、古い値を捨ててよい
    drop(unsafe { std::ptr::replace(slot.cast::<StrSlot>(), Some(text)) });
}

/// 実行時の表の `text_alloc`（object_memory_plan.md 3-22 の ⅰ）: 中身が `capacity` バイト入る空の `str` のボックスの頭のポインタ（[`SharedText::alloc_box`]）。
/// 生成コードの連結（`@_ar_concat_into`）が中身と書いた長さを書き、領域へ置く。⚠ 4 GiB 以上はパニックする（生成コードは呼ぶ前に
/// 確かめ、超えるならこの表の連結 `ar_str_concat_into` に任せる）。
pub(super) extern "C-unwind" fn ar_text_alloc(capacity: i64) -> *mut u8 {
    SharedText::alloc_box(capacity.max(0) as usize)
}

/// `str_slot_handle`（object_memory_plan.md 3-13 の ⅰ）: 生成コードの `str` の領域 `slot` の値をアリーナへ積んだハンドル（参照カウントを足したコピー）。
/// エラーが積まれていれば（領域が空のこともある）`None` のハンドル。
pub(super) extern "C-unwind" fn ar_str_slot_handle(slot: *const u8) -> i64 {
    // SAFETY: 生成コードの `str` の領域
    let v = unsafe { &*slot.cast::<StrSlot>() };
    with_state(|s| {
        let mut st = s.borrow_mut();
        match v {
            Some(t) if st.error.is_none() => st.push_value(Value::Str(t.clone())),
            _ => TL_NONE,
        }
    })
}

/// `int_of_text`（object_memory_plan.md 3-13 の ⅳ）: 文字列の中身（UTF-8 のバイトのポインタ `ptr`・長さ `len`）の `int(..)`。VM の `int(<str>)` と同じ規則
/// （前後の空白を除いて 10 進の `i64` として読む・読めなければ `ValueError: invalid literal for int(): '..'`）。エラーが積まれていれば 0。
pub(super) extern "C-unwind" fn ar_int_of_text(ptr: *const u8, len: i64) -> i64 {
    if with_state(|s| s.borrow().error.is_some()) {
        return 0;
    }
    // SAFETY: 生成コードは `str` のボックスの中身（UTF-8・呼ぶ間はボックスを持っている）の範囲を渡す
    let text = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len.max(0) as usize)) };
    match text.trim().parse::<i64>() {
        Ok(n) => n,
        Err(_) => {
            let e = format!("ValueError: invalid literal for int(): '{text}'");
            with_state(|s| s.borrow_mut().error.set(e));
            0
        }
    }
}

thread_local! {
    /// [`ar_str_lit_into`] の、箇所ごとの文字列のリテラルのボックス（位置は [`site_index`]・スレッドごと: `SharedText` の参照カウントはスレッドを
    /// またげない）。スレッドが終わると捨てる（`obj_census` の数はスレッドの後に出すので、残らない）。
    static STR_LITS: std::cell::RefCell<Vec<Option<SharedText>>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// 実行時の表の `str_lit_into`（object_memory_plan.md 3-21 の ⅹ）: 文字列のリテラル（UTF-8 のバイトのポインタ `ptr`・長さ `len`）を、生成コードの `str` の
/// 領域 `slot` へ書く（前の値は手放す）。ボックスは呼び出し箇所 `cell` ごとにスレッドで 1 つだけ作り、以後は参照カウントを足して置く（VM の定数表・
/// `make_str_ic` と同じく使い回す。アリーナにもインタープリターの状態にも触らない）。エラーが積まれていれば何もしない（領域は
/// そのまま・`str_concat_into` と同じ）。
pub(super) extern "C-unwind" fn ar_str_lit_into(slot: *mut u8, cell: *mut u64, ptr: *const u8, len: i32) {
    if with_state(|s| s.borrow().error.is_some()) {
        return;
    }
    let idx = site_index(cell);
    let text = STR_LITS.with(|t| {
        let mut t = t.borrow_mut();
        if t.len() <= idx {
            t.resize(idx + 1, None);
        }
        t[idx]
            .get_or_insert_with(|| {
                // SAFETY: 生成コードはリテラルの中身（コンパイラーの `str` のバイト・UTF-8）の定数と長さを渡す
                let s = unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr, len.max(0) as usize)) };
                SharedText::from(s)
            })
            .clone()
    });
    // SAFETY: 生成コードの `str` の領域（8 バイト・8 バイト境界）。古い値を捨てる
    drop(unsafe { std::ptr::replace(slot.cast::<StrSlot>(), Some(text)) });
}

/// 実行時の表の `tagged_of`（object_memory_plan.md 3-21 の ⅻ）: 部分の配列 `parts`（`n` 個）から `list`（`kind` 0・配列の種類 `elem`）・タプル（1）・
/// `dict`（2・キーと値が交互・値の配列の種類 `elem`）を作り、タグ付きの 16 バイト `out` へ置く（`out` が参照を持つ）。部分の種類は 1 = `int`・
/// 2 = `float`（ビット）・3 = `bool`（0 / 1）・4 = `None`・5 = `str` の領域のポインタ（ボックスを取り出して領域を空にする）。作った値はハンドルの値と同じ
/// （`ar_make_seq_of` / `ar_make_dict_of` と同じ配列の種類で詰める）。アリーナにもインタープリターの状態にも触らない。エラーが積まれていれば
/// 何も置かずに 0（受け取ったボックスは捨てる）、置いたら 1。
pub(super) extern "C-unwind" fn ar_tagged_of(out: *mut u64, kind: i32, parts: *const ArArg, n: i32, elem: i32) -> i32 {
    // SAFETY: 生成コードが並べた `n` 個。
    let parts = if n <= 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(parts, n as usize) } };
    let value_of = |p: &ArArg| match p.kind {
        1 => Some(Value::Int(p.a)),
        2 => Some(Value::Float(f64::from_bits(p.a as u64))),
        3 => Some(Value::Bool(p.a != 0)),
        4 => Some(Value::None),
        // SAFETY: 生成コードの `str` の領域（8 バイト・8 バイト境界）。ボックスを取り出して領域を空にする（参照はここへ移る）
        5 => unsafe { std::ptr::replace(p.a as *mut StrSlot, None) }.map(Value::Str),
        k => unreachable!("tagged_of: unknown part kind {k}"),
    };
    // 先に全部の部分を取り出す（途中で戻っても領域にボックスを残さない）
    let items: Vec<Option<Value>> = parts.iter().map(value_of).collect();
    if with_state(|s| s.borrow().error.is_some()) || items.iter().any(Option::is_none) {
        // エラーが積まれている（領域が空なのもエラーが積まれて書かれなかったとき）: 取り出したボックスは `items` と一緒に捨てる
        return 0;
    }
    let items: Vec<Value> = items.into_iter().flatten().collect();
    let elem = u8::try_from(elem).map_or(crate::ast::ListElemKind::Val, crate::ast::ListElemKind::from_u8);
    let v = match kind {
        0 => Value::List(crate::interpreter::ListRef::from_data(crate::interpreter::ListData::packed(items, elem))),
        1 => Value::Tuple(crate::interpreter::ShRc::new(TupleData::new(items))),
        2 => {
            let mut dict = DictData::new("Any".to_string(), "Any".to_string());
            let mut it = items.into_iter();
            while let (Some(k), Some(v)) = (it.next(), it.next()) {
                // ⚠ `extern "C"` で `Result` を返せないので、エラーは積む（`ar_make_dict_of` と同じ・黙って捨てない）
                if let Err(e) = crate::interpreter::Interpreter::dict_set_pure(&mut dict, k, v) {
                    with_state(|s| {
                        let mut st = s.borrow_mut();
                        if st.error.is_none() {
                            st.error.set(e);
                        }
                    });
                    return 0;
                }
            }
            if elem != crate::ast::ListElemKind::Val {
                dict.pack_values(elem);
            }
            Value::Dict(crate::interpreter::DictRef::new(dict))
        }
        k => unreachable!("tagged_of: unknown container kind {k}"),
    };
    // SAFETY: 生成コードの 16 バイトの一時領域（8 バイト境界・空）
    unsafe { crate::interpreter::value::write_tagged(out, v) };
    1
}

/// `str_borrow`（object_memory_plan.md 3-13 の ⅱ）: ハンドル `h` の文字列を、参照カウントを足さずに生成コードの `str` の領域 `slot` へ写す（借りた値・
/// 領域は手放さない・ハンドルのスロットが関数の終わりまで生かす）。エラーが積まれていれば空の領域（ボックスのポインタが空）。文字列でなければ `TypeError`
/// と空の領域（静的な型は `str`・黙って置き換えない）。
pub(super) extern "C-unwind" fn ar_str_borrow(slot: *mut u8, h: i64) {
    // SAFETY: 生成コードの `str` の領域（16 バイト・8 バイト境界）。空にしてから、文字列なら同じビットを写す（捨てない）
    unsafe { std::ptr::write_bytes(slot, 0, std::mem::size_of::<SharedText>()) };
    let got = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return Ok(());
        }
        match st.arena.get(h as usize) {
            Some(Value::Str(t)) => {
                // SAFETY: 写すのはビットだけ（`SharedText` は `repr(C)` の 16 バイト）。参照カウントは足さない
                unsafe { std::ptr::copy_nonoverlapping((t as *const SharedText).cast::<u8>(), slot, std::mem::size_of::<SharedText>()) };
                Ok(())
            }
            _ => Err(()),
        }
    });
    if got.is_err() {
        set_native_error(format!(
            "TypeError: expected 'str' (the static type of the value), but got '{}' at run time",
            super::convert::handle_type_name(h)
        ));
    }
}

/// `s[i]` の 1 文字（VM の `str` の添字と同じ・負の添字は後ろから）。範囲の外は `IndexError`（VM と同じ文面）を積んで `None`。
fn char_of(s: &str, i: i64) -> Option<SharedText> {
    let c = crate::interpreter::ops::item_fast::char_at(s, i);
    if c.is_none() {
        set_native_error(format!("IndexError: string index {i} out of range"));
    }
    c
}

/// `str_char_into`（object_memory_plan.md 3-3 の ⅵ）: 生成コードの `str` の領域 `src` の `s[i]` の 1 文字を領域 `dst` へ書く（前の値は手放す・
/// アリーナに積まない）。エラーが積まれていれば・範囲の外（`IndexError`）なら `dst` は書かない（前の値のまま）。
pub(super) extern "C-unwind" fn ar_str_char_into(dst: *mut u8, src: *const u8, i: i64) {
    if with_state(|s| s.borrow().error.is_some()) {
        return;
    }
    // SAFETY: 生成コードの `str` の領域（`dst` と同じでもよい: 1 文字を作ってから書く）
    let c = match unsafe { &*src.cast::<StrSlot>() } {
        Some(t) => char_of(t, i),
        None => return,
    };
    if let Some(c) = c {
        // SAFETY: 生成コードの `str` の領域
        drop(unsafe { std::ptr::replace(dst.cast::<StrSlot>(), Some(c)) });
    }
}

/// `str_char_into_h`（3-3 の ⅵ）: [`ar_str_char_into`] の、読む `s` がハンドルの版（文字列でなければ `TypeError`・領域は書かない）。
pub(super) extern "C-unwind" fn ar_str_char_into_h(dst: *mut u8, h: i64, i: i64) {
    let c = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return Ok(None);
        }
        match st.arena.get(h as usize) {
            Some(Value::Str(t)) => Ok(Some(crate::interpreter::ops::item_fast::char_at(t, i))),
            _ => Err(()),
        }
    });
    let c = match c {
        Ok(None) => return,
        Ok(Some(Some(c))) => c,
        Ok(Some(None)) => {
            set_native_error(format!("IndexError: string index {i} out of range"));
            return;
        }
        Err(()) => {
            set_native_error(format!(
                "TypeError: expected 'str' (the static type of the value), but got '{}' at run time",
                super::convert::handle_type_name(h)
            ));
            return;
        }
    };
    // SAFETY: 生成コードの `str` の領域
    drop(unsafe { std::ptr::replace(dst.cast::<StrSlot>(), Some(c)) });
}

/// `str_char_at`（3-3 の ⅵ）: 生成コードの `str` の領域 `src` の `s[i]` をアリーナへ積んだハンドル（範囲の外は `IndexError` を積んで `None`）。
pub(super) extern "C-unwind" fn ar_str_char_at(src: *const u8, i: i64) -> i64 {
    if with_state(|s| s.borrow().error.is_some()) {
        return TL_NONE;
    }
    // SAFETY: 生成コードの `str` の領域
    let c = match unsafe { &*src.cast::<StrSlot>() } {
        Some(t) => char_of(t, i),
        None => return TL_NONE,
    };
    match c {
        Some(c) => with_state(|s| s.borrow_mut().push_value(Value::Str(c))),
        None => TL_NONE,
    }
}

/// `key_seeds`（object_memory_plan.md 3-3 の ⅳ）: 辞書のキーのハッシュの種（32 バイト・プロセスの終わりまで変わらない）のポインタ。生成コードは
/// 初めに 1 回だけ呼んで DLL の大域に覚え、整数のキーのハッシュを自分で計算して表を引く（`@_ar_dict_find`）。
pub(super) extern "C-unwind" fn ar_key_seeds() -> *const u64 {
    crate::interpreter::ops::key_hash::seeds_ptr()
}

/// `str_slot_give`（object_memory_plan.md 3-13 の ⅲ）: 生成コードの `str` の領域 `slot` の値をアリーナへ移したハンドル（参照は移す・領域は空にする）。
/// `str` を呼ぶ側の領域へ書く本体（`@f_str`）を、インタープリター・フラグの無い呼び出しから呼ぶ包みが使う。領域が空（エラーが積まれていた）
/// なら `None` のハンドル。
pub(super) extern "C-unwind" fn ar_str_slot_give(slot: *mut u8) -> i64 {
    // SAFETY: 生成コードの `str` の領域。値を取り出して領域を空にする（以後は誰も手放さない）
    let v = unsafe { std::ptr::replace(slot.cast::<StrSlot>(), None) };
    match v {
        Some(t) => with_state(|s| s.borrow_mut().push_value(Value::Str(t))),
        None => TL_NONE,
    }
}

/// `push_text`（object_memory_plan.md 3-14 の ⅹ）: 生成コードの一時の `str` の領域 `slot`（連結などを `STR_CONCAT_INTO` が書いた）から
/// 文字列を取り出し（領域は空になる）、`kind` 0 なら `set` へ足し（`s.add(t)`）、1 なら `list` の末尾へ足す（`xs.append(t)`）。
/// 文字列はアリーナに積まない（今までは連結の結果をハンドルにし、足すだけのループが反復ごとに巻き戻していた）。足し方は VM の
/// `s.add(v)` の高速パス・`list` の `try_push` と同じで、文字列は写さない（同じ値）。決まらなければ（レシーバの種類が違う・配列に入らない）
/// 文字列を積んで名前の呼び出しへ。領域が空（連結の前にエラーが積まれていた）かエラーが積まれていれば何もしない（取り出した値は捨てる）。
pub(super) extern "C-unwind" fn ar_push_text(obj_h: i64, slot: *mut u8, kind: i32) {
    use crate::interpreter::FastMethod;
    // SAFETY: 生成コードの `str` の領域。値を取り出して領域を空にする（以後は誰も手放さない）
    let Some(t) = (unsafe { std::ptr::replace(slot.cast::<StrSlot>(), None) }) else { return };
    let v = Value::Str(t);
    let rest = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return None;
        }
        match (kind, st.arena.get(obj_h as usize)) {
            (0, Some(set @ Value::Set(_))) => {
                if crate::interpreter::method_fast_borrowed(FastMethod::Add, set, &[&v]).is_some() { None } else { Some(v) }
            }
            (1, Some(Value::List(rc))) => rc.borrow_mut().try_push(v).err(),
            _ => Some(v),
        }
    });
    if let Some(v) = rest {
        let h = push_handle(v);
        let name = if kind == 0 { "add" } else { "append" };
        super::calls::call_method_common(obj_h, name, &h, 1, u32::MAX, None, 0);
    }
}

/// [`ar_str_concat`] の本体: `first`（負なら無し）と `parts` をつないだ文字列。文字列でない値があれば `None`。
/// `numbers` は数の文字列の領域（中身は呼ぶたびに捨てる）。`replacing` は、呼んだ側が結果で先頭の文字列の持ち主（生成コードの領域）を
/// 書き換えるか（[`SharedText::join_as`]）。
#[inline(always)]
fn concat_parts(
    arena: &crate::interpreter::native_api::arena_store::Arena,
    numbers: &mut Vec<u8>,
    first: i64,
    parts: &[ArTextPart],
    replacing: bool,
) -> Option<SharedText> {
    let text_at = |h: i64| match arena.get(h as usize) {
        Some(Value::Str(t)) => Some(t),
        _ => None,
    };
    // 文字列の部分（種類 0 = ハンドル・4 = スロットのポインタ）
    let part_text = |p: &ArTextPart| match p.kind {
        // SAFETY: 生成コードは表で確かめたブロックの、初期化のフラグが立った `str` のスロットだけを渡す（レシーバのハンドルがアリーナにあり、
        // 呼び出しの間は利用者のコードが動かないので、スロットは書き換わらない）
        4 => Some(unsafe { &*(p.a as *const SharedText) }),
        _ => text_at(p.a),
    };
    let (head, rest) = match parts {
        _ if first >= 0 => (Some(text_at(first)?), parts),
        [p, rest @ ..] if p.kind == 0 || p.kind == 4 => (Some(part_text(p)?), rest),
        _ => (None, parts),
    };
    numbers.clear();
    let mut added = 0;
    for p in rest {
        added += match p.kind {
            0 | 4 => part_text(p)?.len(),
            1 => p.b as usize,
            _ => with_part_text(p, |t| {
                // 数の文字列は 32 バイトまで（`FloatBuf`）なので、長さは 1 バイトに収まる
                numbers.push(t.len() as u8);
                numbers.extend_from_slice(t.as_bytes());
                t.len()
            }),
        };
    }
    let fill = |w: &mut TextWriter<'_>| {
        let mut numbers = numbers.as_slice();
        for p in rest {
            match p.kind {
                0 | 4 => w.push(part_text(p).expect("checked when the length was counted")),
                1 => with_part_text(p, |t| w.push(t)),
                _ => {
                    let (number, after) = numbers[1..].split_at(numbers[0] as usize);
                    // SAFETY: 上で `with_part_text` の `&str` をそのまま置いた
                    w.push(unsafe { std::str::from_utf8_unchecked(number) });
                    numbers = after;
                }
            }
        }
    };
    Some(match head {
        Some(head) if added == 0 => head.clone(),
        head => SharedText::join_as(head, replacing, added, fill),
    })
}

/// ハンドルでない部分（定数・数）の文字列を `f` に渡す。
#[inline(always)]
fn with_part_text<R>(p: &ArTextPart, f: impl FnOnce(&str) -> R) -> R {
    match p.kind {
        // SAFETY: 生成コードの定数（コンパイラが書いた UTF-8）のポインタと長さ。
        1 => f(unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(p.a as *const u8, p.b as usize)) }),
        2 => f(crate::interpreter::eval::int_digits(p.a, &mut [0u8; 20])),
        _ => {
            let mut buf = crate::interpreter::ops::FloatBuf::new();
            f(crate::interpreter::ops::write_py_float(f64::from_bits(p.a as u64), true, &mut buf))
        }
    }
}

#[inline(never)]
fn str_concat_slow(first: i64, parts: &[ArTextPart]) -> i64 {
    let interp_ptr = with_state(|s| s.borrow().interp_ptr);
    if interp_ptr.is_null() {
        set_native_error("NativeError: interpreter not set for a concatenation".to_string());
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    let add = |interp: &mut crate::interpreter::Interpreter, l: Value, r: Value| interp.apply_binop_dyn(&crate::ast::BinOp::Add, l, r);
    let mut acc: Option<Value> = None;
    let mut result = Ok(Value::None);
    // 部分の値は演算（利用者の `__add__` を動かしうる）より先に全部取る（スロットのポインタの部分は、その後にスロットが書き換わっても読んだときの値）
    let values: Vec<Value> = parts
        .iter()
        .map(|p| match p.kind {
            0 => clone_value_at(p.a),
            // SAFETY: `concat_parts` と同じ
            4 => Value::Str(unsafe { &*(p.a as *const SharedText) }.clone()),
            _ => with_part_text(p, |t| Value::str(t)),
        })
        .collect();
    for v in values {
        match acc.take() {
            None => acc = Some(v),
            Some(l) => match add(interp, l, v) {
                Ok(r) => acc = Some(r),
                Err(e) => {
                    result = Err(e);
                    break;
                }
            },
        }
    }
    if result.is_ok() {
        let rest = acc.unwrap_or_else(|| Value::str(""));
        result = if first >= 0 { add(interp, clone_value_at(first), rest) } else { Ok(rest) };
    }
    match result {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| {
                let mut st = s.borrow_mut();
                if st.error.is_none() {
                    st.error.set(e);
                }
            });
            TL_NONE
        }
    }
}

/// `str(<float>)`（`str_of_float`・speed_plan.md 2-13）。`display` と同じ文字列を、値をボックスに入れずに作る。
pub(super) extern "C-unwind" fn ar_str_of_float(f: f64) -> i64 {
    push_text(|| crate::interpreter::eval::float_text(f))
}

/// `make` が作る文字列を積む（エラーが積まれていれば作らない）。状態を借りるのは 1 回で、新しいスロットへ直接書く（2-34）。
/// ⚠ 以前はエラーを見るときと積むときの 2 回借り、値をスタックで組み立ててから写していた（`str(i)` の自己時間の 3 割）。
#[inline(always)]
fn push_text(make: impl FnOnce() -> SharedText) -> i64 {
    with_state_once(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_some() {
            return TL_NONE;
        }
        let text = make();
        push_with(&mut st.arena, || Value::Str(text))
    })
}

/// `str(<int>)`（`str_of_int`・5-2）。`display` と同じ文字列を、値をボックスに入れずに作る。
pub(super) extern "C-unwind" fn ar_str_of_int(n: i64) -> i64 {
    push_text(|| crate::interpreter::eval::int_text(n))
}

pub(super) extern "C-unwind" fn ar_flat_data_ptr(h: i64) -> i64 {
    if with_state(|s| s.borrow().error.is_some()) { return 0; }
    match clone_value_at(h) {
        Value::FrozenList { state, .. } => state.borrow().data.as_ptr() as i64,
        _ => 0,
    }
}

pub(super) extern "C-unwind" fn ar_flat_len(h: i64) -> i64 {
    if with_state(|s| s.borrow().error.is_some()) { return 0; }
    match clone_value_at(h) {
        Value::FrozenList { state, .. } => state.borrow().len as i64,
        _ => 0,
    }
}
