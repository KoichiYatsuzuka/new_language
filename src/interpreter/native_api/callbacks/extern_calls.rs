// callbacks/extern_calls.rs — 生成コードが、import した Arrow のモジュールの関数を呼ぶ（full_compile_plan.md 5-8・D-16。書く側は
// `llvm_codegen/extern_fns.rs`）。
//
// 呼び先は、生成コードの行（呼ぶ側のモジュールでの道 `l.add`）で決まる。関数は束縛し直せないので、1 度引いた値をインタープリターが行ごとに覚える
// （`Interpreter::extern_fns`）。数だけの関数の typed の入口は、行そのものに覚える（生成コードが読んで直接呼ぶ）。

use super::calls::{call_value_masked, typed_entry};
use super::globals::current_interp;
use super::*;
use crate::interpreter::Interpreter;
use std::sync::atomic::{AtomicUsize, Ordering};

/// 生成コードの行 1 つ（`llvm_codegen::extern_fns::rows_ir` が書く並び）。
#[repr(C)]
pub struct ExternFnRow {
    /// typed の入口。0 = まだ引いていない・[`NO_TYPED`] = 無い
    typed: AtomicUsize,
    path: *const u8,
    len: i64,
}

/// 呼び先に typed の入口が無い。
const NO_TYPED: usize = 1;

/// 行 `row` の呼び先の値。
///
/// ⚠ タスクのスレッドのインタープリターは、大域もモジュールの値も自分のものを持つ。覚えた値はインタープリターごとで、大域も照らす。
fn extern_value(interp: &mut Interpreter, row: &ExternFnRow) -> Result<Value, String> {
    let key = row as *const ExternFnRow as usize;
    if let Some((globals, v)) = interp.extern_fns.get(&key) {
        if *globals == interp.cur_globals {
            return Ok(v.clone());
        }
    }
    let path = global_name(row.path, row.len as i32);
    let mut names = path.split('.');
    let head = names.next().unwrap_or(path);
    let mut v = interp
        .vm_global_slot_of(head)
        .and_then(|i| interp.vm_global_by_slot(i))
        .ok_or_else(|| format!("NameError: '{head}' is not defined"))?;
    for name in names {
        v = interp.get_attr_val(v, name, None)?;
    }
    interp.extern_fns.insert(key, (interp.cur_globals, v.clone()));
    Ok(v)
}

/// `extern_typed`: 行の関数の、形 `shape`（`fn_typed_ptr` と同じ）の typed の入口。無ければ [`NO_TYPED`]。
/// 引けないときも [`NO_TYPED`] を返して覚えない（続く `call_extern` が同じ理由でエラーにする）。
pub(super) extern "C-unwind" fn ar_extern_typed(row: *const ExternFnRow, shape: i64) -> i64 {
    let Some(interp) = current_interp("looking up an imported function") else { return NO_TYPED as i64 };
    // SAFETY: 生成コードが渡すのは DLL の中の行
    let row = unsafe { &*row };
    let Ok(v) = extern_value(interp, row) else { return NO_TYPED as i64 };
    let entry = Some(typed_entry(&v, shape)).filter(|p| *p != 0).unwrap_or(NO_TYPED);
    row.typed.store(entry, Ordering::Relaxed);
    entry as i64
}

/// `call_extern`: 行の関数を、引数のハンドル `args`（`n` 個・`mut_mask` は `call_fn_let` と同じ）で呼ぶ。
pub(super) extern "C-unwind" fn ar_call_extern(row: *const ExternFnRow, args: *const i64, n: i32, mut_mask: u32) -> i64 {
    if with_state(|s| s.borrow().error.is_some()) {
        return TL_NONE;
    }
    let Some(interp) = current_interp("calling an imported function") else { return TL_NONE };
    // SAFETY: 生成コードが渡すのは DLL の中の行
    match extern_value(interp, unsafe { &*row }) {
        Ok(v) => call_value_masked(v, interp, args, n, mut_mask, None, 0),
        Err(e) => {
            set_native_error(e);
            TL_NONE
        }
    }
}
