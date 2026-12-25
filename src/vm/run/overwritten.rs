// vm/run/overwritten.rs — 生成 `C(..)` の引数のうち、その文が書き換える所の今の値（`vm/compiler/overwritten.rs` が控えたもの・open_bugs.md の
// #6 / #58・2026-12-23）。

use super::*;
use crate::interpreter::ArgOrigins;
use crate::vm::chunk::{FieldPlace, NestedOverwrite, OverwrittenArgs, PlaceRoot};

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
    if let Some(nested) = &noted.nested {
        return nested_origins(interp, buf, base, cells, split, noted, nested);
    }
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
    ArgOrigins { overwritten: mask, reachable: noted.reachable, ..ArgOrigins::default() }
}

/// 代入先（変数かフィールド）の今の値が、右辺の入れ子の中にある代入の生成 1 つ（open_bugs.md の #79）。その値を中に持つ引数は、その値のほかに
/// 持ち主がいないかをここで確かめる（代入先の値に出会ったら、代入先と引数の中の 1 か所だけが持つなら、中はたどらない）。
#[inline(never)]
fn nested_origins(
    interp: &Interpreter,
    buf: &[Value],
    base: usize,
    cells: &[Rc<RefCell<Value>>],
    split: usize,
    noted: &OverwrittenArgs,
    nested: &NestedOverwrite,
) -> ArgOrigins {
    if !only_store(interp, buf, base, cells, nested) {
        return ArgOrigins::default();
    }
    let args = &buf[split..];
    let bits = |ok: &dyn Fn(&Value) -> bool, of: u32| (0..args.len().min(32)).filter(|&i| of & (1 << i) != 0 && ok(&args[i])).fold(0, |m, i| m | 1 << i);
    let field = !nested.place.path.is_empty();
    let (mut proven, mut overwritten) = (0, noted.mask);
    if nested.inside != 0 || field {
        let Some(now) = place_value(interp, buf, base, cells, &nested.place) else { return ArgOrigins::default() };
        proven = bits(&|v| Interpreter::reassign_keeps(v, 0, &now, 1), nested.inside);
        // フィールドは、引数を読んだ所が property などでなかったか
        overwritten = bits(&|v| !field || Interpreter::same_heap_value(v, &now), noted.mask);
    }
    ArgOrigins { overwritten, proven, reachable: noted.reachable, ..ArgOrigins::default() }
}

/// 囲む生成のクラスがどれも、値をフィールドへ入れるだけか（[`NestedOverwrite::classes`]）。
fn only_store(interp: &Interpreter, buf: &[Value], base: usize, cells: &[Rc<RefCell<Value>>], nested: &NestedOverwrite) -> bool {
    let reachable = !matches!(nested.place.root, PlaceRoot::Local(_)) || !nested.place.path.is_empty();
    nested.classes.iter().all(|e| {
        matches!(root_value(interp, buf, base, cells, &e.class), Some(Value::Class(c))
            if ArgOrigins::kept_by(c.rc(), e.arg as usize, e.n_args as usize, reachable))
    })
}

/// `Op::BuildDictOver`: 代入先の今の値を中に持つ辞書のリテラル。その値（`chunk.overwritten_dicts[at]` の `inside` 番目）は、文を終えると
/// 放す変数のほかに持ち主がいなければ、写さずに入れる。
#[inline(never)]
pub(super) fn build_dict_over(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    cells: &[Rc<RefCell<Value>>],
    n: u16,
    at: u16,
) -> Result<(), String> {
    let nested = &chunk.overwritten_dicts[at as usize];
    let split = buf.len() - 2 * n as usize;
    let keep = only_store(interp, buf, base, cells, nested)
        && place_value(interp, buf, base, cells, &nested.place)
            .is_some_and(|now| Interpreter::reassign_keeps(&buf[split + 2 * nested.inside as usize + 1], 0, &now, 1));
    let flat = buf.split_off(split);
    let d = interp.vm_build_dict_keeping(flat, keep.then_some(nested.inside as usize))?;
    buf.push(d);
    Ok(())
}

/// 変数 `root` の今の値。
fn root_value(interp: &Interpreter, buf: &[Value], base: usize, cells: &[Rc<RefCell<Value>>], root: &PlaceRoot) -> Option<Value> {
    match root {
        PlaceRoot::Local(slot) => buf.get(base + *slot as usize).cloned(),
        PlaceRoot::Cell(i) => Some(cells.get(*i as usize)?.borrow().clone()),
        PlaceRoot::Global(name) => interp.vm_global_by_slot(interp.vm_global_slot_of(name)?),
        PlaceRoot::Name(name) => interp.get_val(name),
    }
}

/// `place` の今の値（途中も最後もふつうのフィールドのときだけ）。
fn place_value(interp: &Interpreter, buf: &[Value], base: usize, cells: &[Rc<RefCell<Value>>], place: &FieldPlace) -> Option<Value> {
    let mut v = root_value(interp, buf, base, cells, &place.root)?;
    for f in &place.path {
        v = Interpreter::plain_field_value(&v, f)?;
    }
    Some(v)
}
