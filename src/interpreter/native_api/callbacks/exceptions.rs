// native_api/callbacks/exceptions.rs — 例外とセルのコールバック。

use super::*;

pub(super) extern "C" fn ar_raise_exc(type_h: i64, msg_h: i64) -> i64 {
    let (type_name, msg) = with_state(|s| {
        let st = s.borrow();
        let tn = match st.clone_value(type_h) {
            Value::Str(s) => s.to_string(),
            Value::Class(c) => c.name.clone(),
            Value::Instance(inst) => inst.borrow().class.name.clone(),
            _ => "Exception".to_string(),
        };
        let m = match st.clone_value(msg_h) {
            Value::Str(s) => s.to_string(),
            Value::None => String::new(),
            Value::Instance(inst) => {
                let b = inst.borrow();
                b.class.field_index.get("message").and_then(|&idx| {
                    match b.field_value(idx) {
                        Some(Value::Str(s)) => Some(s.to_string()),
                        _ => None,
                    }
                }).unwrap_or_default()
            }
            other => format!("{other:?}"),
        };
        (tn, m)
    });
    with_state(|s| s.borrow_mut().pending_raise = Some((type_name, msg)));
    TL_EXCEPTION
}

/// field 121（known_bugs.md #62）: `raise <値>`。VM の `raise` と同じ `vm_raise`（位置のフィールドを入れ、`current_exception` に置く）を
/// 呼び、伝播の印を誤りとして積む（入口が取り出し、VM の `except` が元の値を受け取る）。先に積まれた誤りがあれば何もしない。
pub(super) extern "C" fn ar_raise_value(h: i64, file_ptr: *const u8, file_len: i32, line: i32, col: i32) {
    let (has_err, value, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some() || st.pending_raise.is_some(), st.clone_value(h), st.interp_ptr)
    });
    if has_err {
        return;
    }
    if interp_ptr.is_null() {
        set_native_error("NativeError: interpreter not set for raise".to_string());
        return;
    }
    // SAFETY: 呼び出しの間だけ使う（ほかのコールバックと同じ）
    let interp = unsafe { &mut *interp_ptr };
    let err = match line {
        0 => interp.vm_reraise(),
        line => {
            let file = native_str(file_ptr, file_len, "file name").unwrap_or("<compiled>");
            let span = crate::token::Span { file: file.into(), line: line as usize, col: col as usize };
            interp.vm_raise(value, &span)
        }
    };
    set_native_error(err);
}

pub(super) extern "C" fn ar_make_cell(init_h: i64) -> i64 {
    with_state(|s| {
        let mut st = s.borrow_mut();
        let val = st.clone_value(init_h);
        let cell = Rc::new(RefCell::new(vec![val]));
        st.push_value(Value::List(cell))
    })
}

pub(super) extern "C" fn ar_get_cell(cell_h: i64) -> i64 {
    // Clone the Rc, release borrow, then access cell outside STATE lock.
    let maybe_list = with_state(|s| {
        if let Some(Value::List(list)) = s.borrow().arena.get(cell_h as usize) {
            Some(list.clone())
        } else {
            None
        }
    });
    if let Some(list_rc) = maybe_list {
        if let Some(v) = list_rc.borrow().first().cloned() {
            return push_handle(v);
        }
    }
    TL_NONE
}

pub(super) extern "C" fn ar_set_cell(cell_h: i64, val_h: i64) {
    let (val, maybe_list) = with_state(|s| {
        let st = s.borrow();
        let val = st.clone_value(val_h);
        let maybe_list = if let Some(Value::List(list)) = st.arena.get(cell_h as usize) {
            Some(list.clone())
        } else {
            None
        };
        (val, maybe_list)
    });
    if let Some(list_rc) = maybe_list {
        if let Some(slot) = list_rc.borrow_mut().first_mut() {
            *slot = val;
        }
    }
}

/// field 89（known_bugs.md #43）: 割る数が 0 だったときの `ZeroDivisionError` を積む。値は積まない。
/// ⚠ 先に積まれた誤りがあれば上書きしない。
pub(super) extern "C" fn ar_zero_div(kind: i32) {
    let msg = usize::try_from(kind)
        .ok()
        .and_then(|k| crate::interpreter::ops::ZERO_DIV_MESSAGES.get(k))
        .copied()
        .unwrap_or("division by zero (unknown kind of division in native code)");
    set_argument_error(format!("ZeroDivisionError: {msg}"));
}

/// field 88（known_bugs.md #28）: このスレッドに誤りか `raise` した例外が積まれていれば 1。生成コードが、例外を出しうる
/// モジュールの関数を直接呼んだ後に呼び、1 ならその関数からすぐ戻る（積まれたものは入口〔`eval/native.rs`〕が取り出す）。
pub(super) extern "C" fn ar_exc_pending() -> i32 {
    with_state(|s| {
        let st = s.borrow();
        i32::from(st.error.is_some() || st.pending_raise.is_some())
    })
}
