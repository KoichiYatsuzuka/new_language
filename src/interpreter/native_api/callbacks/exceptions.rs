// native_api/callbacks/exceptions.rs — 例外とセルのコールバック。

use super::*;

pub(super) extern "C-unwind" fn ar_raise_exc(type_h: i64, msg_h: i64) -> i64 {
    let (type_name, msg) = with_state(|s| {
        let st = s.borrow();
        let tn = match st.clone_value(type_h) {
            Value::Str(s) => s.to_string(),
            Value::Class(c) => c.name.clone(),
            Value::Instance(inst) => inst.borrow().class().name.clone(),
            _ => "Exception".to_string(),
        };
        let m = match st.clone_value(msg_h) {
            Value::Str(s) => s.to_string(),
            Value::None => String::new(),
            Value::Instance(inst) => {
                let b = inst.borrow();
                b.class().field_index.get("message").and_then(|&idx| {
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
    // 先に積まれたエラーがあれば、それが先
    with_state(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_none() {
            st.error.set(format!("{type_name}: {msg}"));
        }
    });
    TL_EXCEPTION
}

/// 送出の箇所のファイル名（DLL の定数）の表示名（`native_api::site_file`）。登録が無ければ書いてある文字列。
pub(super) fn site_file_name<'a>(ptr: *const u8, len: i32) -> &'a str {
    crate::interpreter::native_api::site_file(ptr).or_else(|| native_str(ptr, len, "file name")).unwrap_or("<compiled>")
}

/// `raise_value`（known_bugs.md #62）: `raise <値>`。送出した値と位置をエラーのスロットに積む（3-20 の ⅱ）。インタープリターへ渡すとき
/// （`take_error`）に VM の `raise` と同じ `vm_raise`（位置のフィールドを入れ、`current_exception` に置く）が例外にし、VM の `except` が
/// 元の値を受け取る。先に積まれたエラーがあれば何もしない。生成コードはインスタンスでない値（CPython の例外）の `raise` にだけ使う（インスタンスは
/// [`ar_raise_at`]、裸の `raise` は [`ar_reraise`]）。
/// ⚠ 以前は送出する場で `vm_raise` を呼んでいた（`PendingError` の説明）。位置のフィールドを書くのは渡すときになったが、その間に
///   動くのは生成コードの後始末だけ（`finally` と `except` は `CATCH_EXCEPTION` で受け取ってから走る）なので、見える違いは無い。
pub(super) extern "C-unwind" fn ar_raise_value(h: i64, file_ptr: *const u8, file_len: i32, line: i32, col: i32) {
    let (has_err, value) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(h))
    });
    if has_err {
        return;
    }
    let file = site_file_name(file_ptr, file_len);
    let span = crate::token::Span { file: file.into(), line: line as usize, col: col as usize };
    crate::interpreter::native_api::set_raised_error(value, span);
}

/// 実行時の表の `raise_at`（object_memory_plan.md 3-20 の ⅷ）: インスタンスの `raise <値>`（`p` は借りたポインタ）。送出した場で、VM の `raise` と同じ `raise_site::build_raised_error`
/// で位置のフィールドを書き、送出の箇所の枠を持つ例外を組んで積む（`PendingError::Thrown`）。関数の名前は `site` のもの（コンパイル時に
/// 決めた関数の名前）。先に積まれたエラーがあれば何もしない。インタープリターを引かない。
/// ⚠ 以前（`raise_value`・3-20 の ⅱ〜ⅶ）は値と位置だけを積み、組むのはインタープリターへ渡すとき（`vm_raise`）だった。位置のフィールドは
///   同じインスタンスを持つほかの変数からも見える（`let err = ..; raise err` の後の `err.line`）ので、組むのを遅らせられない。関数の
///   名前は、そのときのインタープリターの呼び出しの名前（コンパイル済みの関数は名前を積まないので、呼んだ側の名前か `<module>`）だった。
pub(super) extern "C-unwind" fn ar_raise_at(p: *mut u64, site: *const ArRaiseSite) {
    if with_state(|s| s.borrow().error.is_some()) {
        return;
    }
    use crate::interpreter::owned_addr::{to_value, HeapKind};
    // SAFETY: 生成コードは、ハンドルのスロットが持っている例外のインスタンスの借りたポインタを渡す（`CB_HANDLE_OBJ`・参照を 1 つ足して作る）。
    // インスタンスのポインタは必ず値になる（`None` は文字列のポインタだけ）
    let value = unsafe { to_value(p, HeapKind::Instance) }.expect("an instance address always makes a value");
    // SAFETY: 生成コードが DLL の定数のポインタを渡す（`ArRaiseSite` のレイアウト・プロセスの終わりまで動かない）
    let site = unsafe { &*site };
    let file = site_file_name(site.file, site.file_len as i32);
    let Some(fn_name) = native_str(site.fn_name, site.fn_len as i32, "function name") else { return };
    let span = crate::token::Span { file: file.into(), line: site.line as usize, col: site.col as usize };
    let raised = crate::interpreter::raise_site::build_raised_error(value, &span, fn_name);
    crate::interpreter::native_api::set_thrown_error(raised);
}

/// 実行時の表の `push_frame`（object_memory_plan.md 4-2 の ⅰ・D-7 のエラースタック）: 積まれたエラーが生成コードのフレームを伝わるとき、そのフレームの
/// 位置（`site`: ファイル名・行・列・関数の名前）を枠にして足す（`ErrorSlot::frames`）。VM がフレームを抜けるときに呼んだ側の枠を足す
/// （`vm_call_failed`）のと同じ。枠の文脈の行は送出の箇所と同じ `raise_site::site_texts`。何も積まれていなければ何もしない
/// （生成コードは積まれたときだけ呼ぶ）。インタープリターを引かない。
pub(super) extern "C-unwind" fn ar_push_frame(site: *const ArRaiseSite) {
    if with_state(|s| s.borrow().error.is_none()) {
        return;
    }
    // SAFETY: 生成コードが DLL の定数のポインタを渡す（`ArRaiseSite` のレイアウト・プロセスの終わりまで動かない）
    let site = unsafe { &*site };
    let file = site_file_name(site.file, site.file_len as i32);
    let fn_name = native_str(site.fn_name, site.fn_len as i32, "function name").unwrap_or("<compiled>");
    let span = crate::token::Span { file: file.into(), line: site.line as usize, col: site.col as usize };
    let context = crate::interpreter::raise_site::site_texts(&span).1;
    let frame = crate::interpreter::StackFrame { file: span.file, line: span.line, col: span.col, fn_name: fn_name.to_string(), context };
    crate::interpreter::native_api::push_error_frame(frame);
}

/// 実行時の表の `catch_pending`（object_memory_plan.md 3-20 の ⅸ）: `except` の入口。積まれたエラーがインタープリターを引かずに例外にできる形
/// （送出した場で組んだインスタンスの例外・組み込みの例外の型記述子と文面）なら、今処理している例外にして 0。ほかは積んだまま 1
/// （生成コードは `catch_exception` へ回る）。
pub(super) extern "C-unwind" fn ar_catch_pending() -> i32 {
    match crate::interpreter::native_api::take_runtime_catchable() {
        Some(raised) => {
            crate::interpreter::handling::begin_handling(raised);
            0
        }
        None => 1,
    }
}

/// 実行時の表の `handled_is`（3-20 の ⅸ）: `except E` を、コンパイル時に決めた `E` の型記述子で、今処理している例外と照らす（D-23）。`entry` は `E` の
/// 先祖の配列の 1 つの形（[`crate::interpreter::value::ancestor_entry`]: モジュールのクラス・trait なら DLL の型記述子のポインタ、組み込みなら
/// `(番号 << 1) | 1`）。合えば 1、合わなければ 0、ここで決めないとき（例外が Arrow のインスタンスでない・DLL の型記述子を `class` の定義が使わなかった・
/// 処理している例外が無い）は 2（生成コードは名前で照らす [`ar_exc_match`] へ回る）。
pub(super) extern "C-unwind" fn ar_handled_is(entry: u64) -> i32 {
    use crate::interpreter::value::{is_claimed, ANCESTOR_BUILTIN};
    if entry & ANCESTOR_BUILTIN == 0 && !is_claimed(entry as usize) {
        return 2;
    }
    crate::interpreter::handling::with_handled(|r| match r.map(|r| &r.exception) {
        Some(Value::Instance(inst)) => {
            let inst = inst.borrow();
            match inst.class_desc().is_or_descends_entry(entry) {
                true => 1,
                // `new_type` の例外は、元のクラスの `except` でも捕まる（先祖の配列に無い・open_bugs.md の #91）ので、名前で照らす
                false if inst.class().new_type_parent.is_some() => 2,
                false => 0,
            }
        }
        _ => 2,
    })
}

/// 実行時の表の `handled_addr`（3-20 の ⅸ）: 今処理している例外のインスタンスの借りたポインタ（処理を抜けるまで使える）。生成コードは実行時の表の `catch_pending` で処理に
/// 入ったときだけ呼ぶので、例外は必ずインスタンス（そうでなければ生成コードのエラーなので止める）。
pub(super) extern "C-unwind" fn ar_handled_addr() -> *mut u64 {
    use crate::interpreter::owned_addr::{of_value, HeapKind};
    let addr = crate::interpreter::handling::with_handled(|r| r.and_then(|r| of_value(&r.exception, HeapKind::Instance)));
    addr.unwrap_or_else(|| {
        eprintln!("internal error: generated code asked for the address of a handled exception that is not an instance (object_memory_plan.md 3-20)");
        std::process::abort();
    })
}

/// 実行時の表の `reraise`（3-20 の ⅸ）: 裸の `raise`（どの `except` にも合わなかったとき・`finally` の後の送出し直しも）。今処理している例外を
/// 積み直す（VM の `vm_reraise` と同じ例外・枠）。無ければ `RuntimeError`。先に積まれたエラーがあれば何もしない。
/// ⚠ 以前（`raise_value` の行 0）は `vm_reraise` でインタープリターの `current_exception` に置き、フラグの文字列を積んでいた。
pub(super) extern "C-unwind" fn ar_reraise() {
    if with_state(|s| s.borrow().error.is_some()) {
        return;
    }
    match crate::interpreter::handling::handled_exception() {
        Some(raised) => crate::interpreter::native_api::set_thrown_error(raised),
        None => crate::interpreter::native_api::set_builtin_error("RuntimeError", "no active exception to re-raise".into()),
    }
}

/// `catch_exception`（speed_plan.md 2-23）: 積まれたエラーを取り出し、VM の `except` と同じ `vm_begin_handling` で例外の値にする。
/// 外側で処理していた例外は、`ar_end_handling` が戻す。
pub(super) extern "C-unwind" fn ar_catch_exception() -> i64 {
    let interp_ptr = with_state(|s| s.borrow().interp_ptr);
    let Some(err) = crate::interpreter::native_api::take_error() else {
        set_native_error("NativeError: no pending exception to catch".to_string());
        return -1;
    };
    if !interp_ptr.is_null() {
        // SAFETY: 呼び出しの間だけ使う（ほかのコールバックと同じ）
        if let Some(v) = unsafe { &mut *interp_ptr }.vm_begin_handling(&err) {
            return push_handle(v);
        }
    }
    set_native_error(err);
    -1
}

/// 実行時の表の `end_handling`（もとはインタープリターの表の `end_handling`・speed_plan.md 2-23）: 例外の処理を抜ける（VM の `EndHandling` と同じ
/// `handling::end_handling`）。エラーが積まれていても戻す。処理している例外の積みはスレッドの状態で、インタープリターを引かない
/// （object_memory_plan.md 3-20 の ⅶ）。
pub(super) extern "C-unwind" fn ar_end_handling() {
    crate::interpreter::handling::end_handling();
}

/// このスレッドの「エラーが積まれている」フラグのポインタ。
pub(super) fn ar_pending_flag() -> *const std::sync::atomic::AtomicU32 {
    // SAFETY: ポインタを作るだけ。`STATE` はスレッドが終わるまで動かない（`with_state`）
    with_state(|s| unsafe { &raw const (*s.as_ptr()).error.flag })
}

/// `check_param`（open_bugs.md #121）: `mut` でない仮引数の値 `h` が Python のオブジェクトなら、VM の束縛と同じ `TypeError`
/// （`check_param_binding`）を積む。機械語の関数の入口が呼ぶ。
pub(super) extern "C-unwind" fn ar_check_param(h: i64, name_ptr: *const u8, name_len: i32) {
    // ほとんどの値は Python のオブジェクトではない
    let object = with_state_once(|s| s.borrow().arena.get(h as usize).filter(|v| matches!(v, Value::PyObject(_))).cloned());
    let Some(v) = object else { return };
    let Some(name) = native_str(name_ptr, name_len, "parameter name") else { return };
    if let Err(e) = crate::interpreter::Interpreter::check_param_binding(false, name, &v) {
        set_native_error(e);
    }
}

/// `check_py_attr`（open_bugs.md の #21）: CPython のオブジェクトから読んだ属性の値を宣言の型と照合する（VM の `CheckPyAttr` と同じ
/// `check_python_attr_value`）。`info` は `属性の名前 \x1f 宣言型`。照合した値を積んで返す。合わなければエラーを積む。
/// 属性の名前が空なら、`py_list` などから読んだ要素（添字・`for`）の照合（VM の `CheckPyRead` / `GetIterChecked` と同じ `check_python_read`・5-4）。
pub(super) extern "C-unwind" fn ar_check_py_attr(h: i64, info_ptr: *const u8, info_len: i32) -> i64 {
    // 読んだ値はスロットから取り出す（残すと、照合した値と合わせて CPython の参照が 1 つ多くなる）
    let (value, interp_ptr) = with_state(|s| {
        let mut st = s.borrow_mut();
        (super::construct::take_handle(&mut st, h, true), st.interp_ptr)
    });
    let Some(info) = native_str(info_ptr, info_len, "python attribute") else { return TL_NONE };
    if interp_ptr.is_null() {
        set_native_error("NativeError: interpreter not set for a python attribute".to_string());
        return TL_NONE;
    }
    let (attr, decl) = info.split_once('\x1f').unwrap_or((info, ""));
    let Some(declared) = crate::type_check::InferredType::from_ann(decl) else {
        set_native_error(format!("NativeError: the declared type `{decl}` of `{attr}` from native code cannot be read"));
        return TL_NONE;
    };
    // SAFETY: 呼び出しの間だけ使う（ほかのコールバックと同じ）
    let interp = unsafe { &mut *interp_ptr };
    let checked = match attr {
        "" => interp.check_python_read(value, &declared),
        _ => interp.check_python_attr_value(value, &declared, attr),
    };
    match checked {
        Ok(v) => push_handle(v),
        Err(e) => {
            set_native_error(e);
            TL_NONE
        }
    }
}

/// `exc_match`（speed_plan.md 2-23）: `except E [as e]`（VM の `ExcMatch` と同じ `vm_exc_matches`・束縛の検査は `StoreLocalImplicit` と同じ）。
pub(super) extern "C-unwind" fn ar_exc_match(h: i64, name_ptr: *const u8, name_len: i32, alias_ptr: *const u8, alias_len: i32) -> i32 {
    let (exc, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.clone_value(h), st.interp_ptr)
    });
    if interp_ptr.is_null() {
        set_native_error("NativeError: interpreter not set for except".to_string());
        return -1;
    }
    // SAFETY: 呼び出しの間だけ使う（ほかのコールバックと同じ）
    let interp = unsafe { &*interp_ptr };
    if name_len > 0 {
        let Some(name) = native_str(name_ptr, name_len, "exception type") else { return -1 };
        if !interp.vm_exc_matches(&exc, name) {
            return 0;
        }
    }
    if alias_len > 0 {
        let Some(alias) = native_str(alias_ptr, alias_len, "name") else { return -1 };
        if let Some(e) = interp.implicit_py_binding_error(&format!("except:{alias}"), &exc) {
            set_native_error(e);
            return -1;
        }
    }
    1
}

pub(super) extern "C-unwind" fn ar_make_cell(init_h: i64) -> i64 {
    with_state(|s| {
        let mut st = s.borrow_mut();
        let val = st.clone_value(init_h);
        let cell = crate::interpreter::ListRef::new(vec![val]);
        st.push_value(Value::List(cell))
    })
}

pub(super) extern "C-unwind" fn ar_get_cell(cell_h: i64) -> i64 {
    // Clone the Rc, release borrow, then access cell outside STATE lock.
    let maybe_list = with_state(|s| {
        if let Some(Value::List(list)) = s.borrow().arena.get(cell_h as usize) {
            Some(list.clone())
        } else {
            None
        }
    });
    if let Some(list_rc) = maybe_list {
        if let Some(v) = list_rc.borrow().first().map(|v| v.to_value()) {
            return push_handle(v);
        }
    }
    TL_NONE
}

pub(super) extern "C-unwind" fn ar_set_cell(cell_h: i64, val_h: i64) {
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
        let mut cell = list_rc.borrow_mut();
        if !cell.is_empty() {
            cell.set(0, val);
        }
    }
}

/// `zero_div`（known_bugs.md #43）: 割る数が 0 だったときの `ZeroDivisionError` を積む。値は積まない。
/// 組み込みの例外の型記述子と静的な文面で積む（object_memory_plan.md 3-20 の ⅰ・文字列にするのはインタープリターへ渡すとき）。
/// ⚠ 先に積まれたエラーがあれば上書きしない。
pub(super) extern "C-unwind" fn ar_zero_div(kind: i32) {
    let msg = usize::try_from(kind)
        .ok()
        .and_then(|k| crate::interpreter::ops::ZERO_DIV_MESSAGES.get(k))
        .copied()
        .unwrap_or("division by zero (unknown kind of division in native code)");
    crate::interpreter::native_api::set_builtin_error("ZeroDivisionError", msg.into());
}

/// `int_overflow`（open_bugs.md の #22・#68）: 数の演算が計算できない（[`crate::interpreter::ops::ARITH_ERRORS`]・VM の `apply_binop` と同じ文言）。
/// `ar_zero_div` と同じく記述と静的な文面で積む（3-20 の ⅰ）。先に積まれたエラーがあれば上書きしない。
pub(super) extern "C-unwind" fn ar_int_overflow(kind: i32) {
    let (class, msg) = usize::try_from(kind)
        .ok()
        .and_then(|k| crate::interpreter::ops::ARITH_ERRORS.get(k))
        .copied()
        .unwrap_or(("OverflowError", "an int result does not fit in 64 bits (unknown kind of operation in native code)"));
    crate::interpreter::native_api::set_builtin_error(class, msg.into());
}

/// `exc_pending`（known_bugs.md #28）: このスレッドにエラーか `raise` した例外が積まれていれば 1。生成コードが、例外を出しうる
/// モジュールの関数を直接呼んだ後に呼び、1 ならその関数からすぐ戻る（積まれたものは入口〔`eval/native.rs`〕が取り出す）。
pub(super) extern "C-unwind" fn ar_exc_pending() -> i32 {
    with_state(|s| {
        let st = s.borrow();
        i32::from(st.error.is_some())
    })
}
