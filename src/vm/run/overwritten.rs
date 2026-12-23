// vm/run/overwritten.rs — 生成 `C(..)` の引数のうち、その文が書き換える所の今の値（`vm/compiler/overwritten.rs` が控えたもの・open_bugs.md の
// #6 / #58・2026-12-23）。

use super::*;
use crate::interpreter::ArgOrigins;
use crate::vm::chunk::{FieldPlace, PlaceRoot};

/// 呼び出し `node_id` の引数（`buf[split..]`）の出どころ。控えが無ければ既定（どれも分からない）。
#[inline]
pub(super) fn arg_origins(
    interp: &Interpreter,
    chunk: &Chunk,
    buf: &[Value],
    base: usize,
    cells: &[Rc<RefCell<Value>>],
    split: usize,
    node_id: u32,
) -> ArgOrigins {
    if chunk.overwritten_args.is_empty() {
        return ArgOrigins::default();
    }
    let Some(noted) = chunk.overwritten_args.get(&node_id) else { return ArgOrigins::default() };
    let args = &buf[split..];
    let mask = match &noted.field {
        None => noted.mask,
        Some(place) => match place_value(interp, buf, base, cells, place) {
            // 引数を読んだ後にフィールドが書き換えられていないか・property などの読みでなかったか
            Some(now) => (0..args.len().min(32))
                .filter(|&i| noted.mask & (1 << i) != 0 && Interpreter::same_heap_value(&args[i], &now))
                .fold(0, |m, i| m | 1 << i),
            None => 0,
        },
    };
    // 利用者のコードから届く所の値は、ほかの引数の束縛がそのコードを走らせうるなら、今までどおり写す
    let others_run_code = || args.iter().enumerate().any(|(i, v)| mask.checked_shr(i as u32).unwrap_or(0) & 1 == 0 && Interpreter::binding_runs_code(v));
    if mask == 0 || (noted.reachable && others_run_code()) {
        return ArgOrigins::default();
    }
    ArgOrigins { built: 0, overwritten: mask, reachable: noted.reachable }
}

/// `place` の今の値（途中も最後もふつうのフィールドのときだけ）。
fn place_value(interp: &Interpreter, buf: &[Value], base: usize, cells: &[Rc<RefCell<Value>>], place: &FieldPlace) -> Option<Value> {
    let mut v = match &place.root {
        PlaceRoot::Local(slot) => buf.get(base + *slot as usize)?.clone(),
        PlaceRoot::Cell(i) => cells.get(*i as usize)?.borrow().clone(),
        PlaceRoot::Global(name) => interp.vm_global_by_slot(interp.vm_global_slot_of(name)?)?,
        PlaceRoot::Name(name) => interp.get_val(name)?,
    };
    for f in &place.path {
        v = Interpreter::plain_field_value(&v, f)?;
    }
    Some(v)
}
