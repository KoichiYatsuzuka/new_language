// callbacks/globals.rs — モジュールの最上位の変数の置き場（`global_block.rs`・full_compile_plan.md 5-2・D-9）のうち、生成コードが
// セルを直接読み書きできないときの入口。
//
// 生成コードは置き場の先頭を `globals_block` で 1 回だけ受け取り、数・真偽値・`None` の読み書きと、束縛の有無の確かめは自分で行う
// （`llvm_codegen::module_globals`）。ここに来るのは、参照を持つ値の代入（写すかの判定と、古い値の後始末）・`freeze`・エラーになる代入。

use super::*;
use crate::interpreter::global_block::GlobalRef;
use crate::interpreter::Interpreter;

/// 走らせているインタープリター。先に積まれたエラーがあるか、インタープリターが無ければ `None`（無ければエラーを積む）。
pub(super) fn current_interp<'a>(what: &str) -> Option<&'a mut Interpreter> {
    let (has_err, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err {
        return None;
    }
    if interp_ptr.is_null() {
        set_native_error(format!("NativeError: interpreter not set ({what})"));
        return None;
    }
    // SAFETY: 生成コードを呼ぶ間だけ設定する、生きているインタープリター（ほかのコールバックと同じ）
    Some(unsafe { &mut *interp_ptr })
}

/// `globals_block`: DLL の表 `table`（`ar_globals`）のモジュールの、最上位の変数の置き場の先頭。
pub(super) extern "C-unwind" fn ar_globals_block(table: *const i64) -> *mut u64 {
    let Some(interp) = current_interp("looking up the module variables") else { return std::ptr::null_mut() };
    match interp.global_block_of(table as usize) {
        Some(p) => p,
        None => {
            set_native_error("NativeError: the module variables of this compiled code are not set up".to_string());
            std::ptr::null_mut()
        }
    }
}

/// `store_global`: 最上位の変数 `name`（セル `cell`）へ、ハンドル `h` の値を代入する。
///
/// `save` は代入する式を評価する前のアリーナの高さ（`arena_save`）。それより上のハンドルは評価の途中の一時の値なので、共有の判定
/// （`Interpreter::reassign_copy`・VM の `CopyForAssign` と同じ）で持ち手に数えない。負なら写さない（数・文字列・作りたての列）。`fresh` が 0 でなければ、`h` は作りたての値のハンドルで、`save` より下にあっても
/// （呼び出しの後の詰め直し）一時の値として扱う。
pub(super) extern "C-unwind" fn ar_store_global(cell: *mut u64, name_ptr: *const u8, name_len: i32, h: i64, save: i64, fresh: i32) {
    let name = global_name(name_ptr, name_len);
    let Some(interp) = current_interp(name) else { return };
    // SAFETY: 生成コードが渡すのは置き場のセル
    let cell = unsafe { GlobalRef::from_raw(cell) };
    let old = cell.get();
    let done = assigned_value(interp, &old, h, save, fresh).and_then(|v| {
        if cell.is_mutable() {
            cell.set(v);
            Ok(())
        } else {
            // 束縛がまだ無い・書き換えられない（エラーの文言は VM の代入と同じ）
            interp.vm_assign_global(name, v)
        }
    });
    if let Err(e) = done {
        set_native_error(e);
    }
}

/// 今の値が `old`（変数から取り出した写し）の変数へ、ハンドル `h` の値を代入するときに入れる値（共有していれば写す）。`save` と `fresh` は
/// [`ar_store_global`] の説明。
pub(super) fn assigned_value(interp: &mut Interpreter, old: &Value, h: i64, save: i64, fresh: i32) -> Result<Value, String> {
    let new = with_state(|s| s.borrow().clone_value(h));
    if save < 0 || Interpreter::is_plain_scalar(&new) {
        return Ok(new);
    }
    let (new_held, old_held) = with_state(|s| {
        let st = s.borrow();
        let from = if fresh != 0 { save.min(h) } else { save };
        let slots: &Vec<Value> = &st.arena;
        let temps = slots.get(from as usize..).unwrap_or(&[]);
        let held = |v: &Value| temps.iter().filter(|t| Interpreter::same_heap_value(t, v)).count();
        (held(&new), held(old))
    });
    // `old` のほかに持つのは、変数と、評価の途中のハンドル
    interp.reassign_copy(new, new_held, old, 1 + old_held)
}

/// `freeze_global`: 最上位の変数 `name` の `freeze`。
pub(super) extern "C-unwind" fn ar_freeze_global(name_ptr: *const u8, name_len: i32) {
    let name = global_name(name_ptr, name_len);
    let Some(interp) = current_interp(name) else { return };
    if let Err(e) = interp.freeze_global(name) {
        set_native_error(e);
    }
}
