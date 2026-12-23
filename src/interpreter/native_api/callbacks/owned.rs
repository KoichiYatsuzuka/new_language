// native_api/callbacks/owned.rs — 生成コードが持つポインタ（object_memory_plan.md 3-9・D-8）のコールバック（`obj_rc_slow`〜`handle_obj`）:
// 参照カウントの低速パス、ポインタからハンドルへ（アリーナへ積む）、ハンドルからポインタへ（借りる）。
// 種類の番号とポインタの位置は `interpreter::value::owned_addr`。

use super::*;
use crate::interpreter::value::owned_addr::{self, HeapKind};

/// 生成コードが知らない種類の番号を渡した（生成コードとこの exe の食い違い・続けると別のオブジェクトの 8 バイトを書き換える）。
#[cold]
#[inline(never)]
fn unknown_kind(kind: i32) -> ! {
    eprintln!("internal error: generated code passed an unknown heap kind {kind} (object_memory_plan.md 3-9)");
    std::process::abort();
}

/// `obj_rc_slow`: 参照カウントの低速パス。生成コードは、共有中でなく生きていて上限に届かない管理用の 8 バイトなら命令で増減し、ほか（共有中・
/// 最後の参照を手放す・放したオブジェクトのフラグ）ではここを呼ぶ。`delta` は 1（足す）か -1（手放す・0 になったら放す）。
pub(super) extern "C-unwind" fn ar_obj_rc_slow(p: *mut u64, kind: i32, delta: i32) {
    let Some(kind) = HeapKind::from_code(kind) else { unknown_kind(kind) };
    // SAFETY: 生成コードは、持っているポインタ（手放す）か生きているオブジェクトのポインタ（足す）だけを渡す
    unsafe {
        match delta {
            1 => owned_addr::retain(p, kind),
            -1 => owned_addr::release(p, kind),
            _ => {
                eprintln!("internal error: generated code changed a reference count by {delta} (object_memory_plan.md 3-9)");
                std::process::abort();
            }
        }
    }
}

/// `obj_to_handle`: 持っているポインタか借りたポインタ `p`（種類 `kind`）のオブジェクトをアリーナへ積み、ハンドルを返す（参照カウントを 1 足す。生成コードの
/// ポインタはそのまま）。ハンドルを受けるコールバックへ渡すときの変換。文字列はポインタだけからは値に戻せないので、生成コードは呼ばない。
pub(super) extern "C-unwind" fn ar_obj_to_handle(p: *mut u64, kind: i32) -> i64 {
    let Some(kind) = HeapKind::from_code(kind) else { unknown_kind(kind) };
    // SAFETY: 生成コードは生きているオブジェクトのポインタだけを渡す
    let Some(v) = (unsafe { owned_addr::to_value(p, kind) }) else {
        eprintln!("internal error: generated code asked for a handle of a {kind:?} address (object_memory_plan.md 3-9)");
        std::process::abort();
    };
    with_state(|s| s.borrow_mut().push_value(v))
}

/// `handle_obj`: ハンドル `h` の値が種類 `kind` のオブジェクトなら、そのポインタ（借りたポインタ・参照カウントは足さない）。ほかの値なら空。ポインタは、
/// そのハンドルのスロットが値を持っている間だけ使える。
pub(super) extern "C-unwind" fn ar_handle_obj(h: i64, kind: i32) -> *mut u64 {
    let Some(kind) = HeapKind::from_code(kind) else { unknown_kind(kind) };
    if h < 3 {
        return std::ptr::null_mut();
    }
    with_state_once(|s| {
        let st = s.borrow();
        st.arena.get(h as usize).and_then(|v| owned_addr::of_value(v, kind)).unwrap_or(std::ptr::null_mut())
    })
}

/// `obj_give_handle`: 持っているポインタ `p`（種類 `kind`）の参照をアリーナの新しいスロットへ移し、ハンドルを返す（参照カウントは変えない。生成コードは
/// 以後そのポインタを持たない・object_memory_plan.md 3-10 の ⅰ）。今はインスタンスだけ（`owned_addr::take_value`）。
pub(super) extern "C-unwind" fn ar_obj_give_handle(p: *mut u64, kind: i32) -> i64 {
    let Some(kind) = HeapKind::from_code(kind) else { unknown_kind(kind) };
    // SAFETY: 生成コードは持っているポインタだけを渡し、以後使わない
    let Some(v) = (unsafe { owned_addr::take_value(p, kind) }) else {
        eprintln!("internal error: generated code gave a {kind:?} address to the arena (object_memory_plan.md 3-10)");
        std::process::abort();
    };
    with_state(|s| s.borrow_mut().push_value(v))
}
