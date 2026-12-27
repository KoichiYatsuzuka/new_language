// native_api/callbacks/arena.rs — ハンドルのアリーナの保存・詰め直しと、値のコピー・束縛のコールバック。

use super::*;

// ── Arena save / compact helpers ────────────────────────────────────────────
//
// Called around every intra-module function call in generated code to prevent
// arena blowup.  Without these, each call leaves ~N×ops intermediate handles
// in the arena for the entire duration of the outermost native call.

pub(super) extern "C-unwind" fn ar_arena_save() -> u64 {
    with_state(|s| s.borrow().arena.len() as u64)
}

pub(super) extern "C-unwind" fn ar_arena_compact(h: i64, saved: u64) -> i64 {
    let saved = saved as usize;
    // Special handles (None/True/False): just truncate — no arena slot.
    // ピン留めのスロット（ループ変数・`arena_store.rs`）も巻き戻しで消えない
    if h < 3 || crate::interpreter::native_api::is_pinned(h) {
        with_state(|s| s.borrow_mut().arena.truncate(saved));
        return h;
    }
    if (h as usize) < saved {
        // Handle lives before the save point — still valid after truncation.
        with_state(|s| s.borrow_mut().arena.truncate(saved));
        return h;
    }
    // Handle was allocated inside the callee: move it down to the save point (one borrow).
    let mut out = [0i64];
    with_state(|s| compact_kept(&mut s.borrow_mut().arena, &[h], &mut out, saved));
    out[0]
}

/// ループ本体終端で複数の生存変数ハンドルをまとめて保存点まで巻き戻す（[`compact_kept`]・1 回の STATE borrow）。
pub(super) extern "C-unwind" fn ar_compact_many(handles_in: *const i64, n: i32, save: u64, handles_out: *mut i64) {
    // 残す値が無いとき生成コードは null を渡す（9-1）。null から slice は作れないので先に片づける
    if n <= 0 || handles_in.is_null() || handles_out.is_null() {
        with_state(|s| s.borrow_mut().arena.truncate(save as usize));
        return;
    }
    let n = n as usize;
    let ins = unsafe { std::slice::from_raw_parts(handles_in, n) };
    let outs = unsafe { std::slice::from_raw_parts_mut(handles_out, n) };
    with_state(|s| compact_kept(&mut s.borrow_mut().arena, ins, outs, save as usize));
}

/// `drop_slot`（open_bugs.md の #171）: 変数に入れ直す前のハンドル `old` が、残すハンドル `keep`（`n` 個）のどれとも違えば、スロットの値を
/// 手放して `None` にする。同じなら、ほかの変数（か呼び出し元）がまだ使っている。
pub(super) extern "C-unwind" fn ar_drop_slot(old: i64, keep: *const i64, n: i32) {
    if old < 3 || crate::interpreter::native_api::is_pinned(old) {
        return;
    }
    // SAFETY: 生成コードはスタックに置いた `n` 個の配列を渡す（変数が 1 つはあるので空にはならない）
    let keep = unsafe { std::slice::from_raw_parts(keep, n as usize) };
    if keep.contains(&old) {
        return;
    }
    let value = with_state(|s| match s.borrow_mut().arena.get_mut(old as usize) {
        // 決まった持ち手（小さい整数など）のスロットは皆で使う
        Some(v) if fixed_handle(v).is_none() => std::mem::replace(v, Value::None),
        _ => Value::None,
    });
    // Python のデストラクタが Arrow を呼びうるので、状態を借りずに手放す
    drop(value);
}

/// アリーナを保存点 `save` まで巻き戻し、`ins` の持ち手の値だけを残す（新しい持ち手を `outs` の同じ位置に書く）。
///
/// 保存点より上の残す値は、**写さずに**番号の小さい順に保存点から詰める（speed_plan.md 2-30）。⚠ 以前は残す値を全部写して `Vec` に
/// 集め（参照カウントを増やす・確保）、縮めて（写した元を捨てる）から積み直していた。
/// 返す持ち手と捨てる順は以前と同じ:
/// - 決まった持ち手（`None`・真偽値・小さい整数）の値は決まった持ち手。範囲の外・負の数は `None`（以前の `clone_value` と同じ）。
///   保存点より下のスロットはそのまま（巻き戻しで消えない）
/// - 捨てる値（一時的な値）はスロットの番号の小さい順に捨てる（以前の `truncate` と同じ順。CPython のオブジェクトの `__del__` が見える）
/// - 同じ持ち手が 2 度あれば同じ新しい持ち手（スロットはその場で書き換えないので、コピーを 2 つ持つのと同じ）
pub(super) fn compact_kept(arena: &mut Vec<Value>, ins: &[i64], outs: &mut [i64], save: usize) {
    let n = ins.len();
    // 持ち手の小さい順の配列（数は少ないので、多くなければスタックに置く）
    let mut small = [0u32; 16];
    let mut large = Vec::new();
    let order: &mut [u32] = if n <= small.len() {
        &mut small[..n]
    } else {
        large.resize(n, 0);
        &mut large
    };
    for (i, o) in order.iter_mut().enumerate() {
        *o = i as u32;
    }
    order.sort_unstable_by_key(|&i| ins[i as usize]);
    let len = arena.len();
    let save = save.min(len);
    // [save, w) は残した値、[w, next) は捨てた後の空き（**未初期化**）、[next, len) はまだ見ていないスロット。
    // ⚠ 空きに `None` を書かない。書いた直後に残す値のスロットとして 16 バイトずつ読むと、書いた直後の値を待った（`s += "x"` の
    //   巻き戻しの自己時間の 3 割）。先に長さを保存点にするので、捨てる処理が途中で panic しても二重に捨てない（漏れるだけ）
    let base = arena.as_mut_ptr();
    // SAFETY: [save, len) は以下で手で扱う（読む・動かす・捨てる）。どれも 1 度だけ
    unsafe { arena.set_len(save) };
    let (mut w, mut next) = (save, save);
    let mut prev: Option<(i64, i64)> = None;
    for &i in order.iter() {
        let (i, h) = (i as usize, ins[i as usize]);
        if let Some((ph, out)) = prev.filter(|&(ph, _)| ph == h) {
            outs[i] = out;
            prev = Some((ph, out));
            continue;
        }
        let out = match usize::try_from(h) {
            // ピン留めのスロット（ループ変数・`arena_store.rs`）は巻き戻しで消えず動かない
            Ok(_) if h < 3 || crate::interpreter::native_api::is_pinned(h) => h,
            // SAFETY: `u < len`。持ち手の小さい順に見るので `next <= u`（まだ捨てていないスロット）
            Ok(u) if u < len => match fixed_handle(unsafe { &*base.add(u) }) {
                Some(f) => f,
                None if u < save => h,
                None => {
                    // `u` より前の一時的な値を順に捨て、残す値を `w`（空きか、`u` そのもの）へ動かす
                    unsafe {
                        while next < u {
                            std::ptr::drop_in_place(base.add(next));
                            next += 1;
                        }
                        if w != u {
                            std::ptr::copy_nonoverlapping(base.add(u), base.add(w), 1);
                        }
                    }
                    next = u + 1;
                    w += 1;
                    (w - 1) as i64
                }
            },
            _ => TL_NONE,
        };
        outs[i] = out;
        prev = Some((h, out));
    }
    // 残りの一時的な値を順に捨てる（[w, next) は空き）
    // SAFETY: [next, len) はまだ捨てていない値、[save, w) は残した値
    unsafe {
        std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(base.add(next), len - next));
        arena.set_len(w);
    }
}

// ── Typed value extraction ───────────────────────────────────────────────────

/// `let` 仮引数へ `mut` の値を渡すときの複製（`copy_arg`・native_object_access_plan.md 1-5）。
/// VM の `try_fast_bind` と同じ `copy_value`（`__copy__` があればそれ・無ければ凍結を解いた deep copy）。
/// ⚠ `ar_deep_copy`（`deep_copy_value`）は `let self` 用（VM も `self` には `__copy__` を呼ばない）。
pub(super) extern "C-unwind" fn ar_copy_arg(h: i64) -> i64 {
    let (has_err, val, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(h), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for copy_arg".to_string()));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    match interp.copy_value(val) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

/// 宣言の複製（`bind_value`・native_object_access_plan.md 1-6）。`mode` は `BindCopy` の符号（0 = `mut` の
/// 深いコピー・1 = `let` の複製＋フリーズ）で、VM の `StoreLocalDeepCopy` / `StoreLocalCopyFreeze` /
/// `StoreLocalFreezeInstance` と同じ `bind_copy` を呼ぶ。表に無い符号はエラー。
/// ⚠ 以前の生成コードは宣言で何も複製せず、`mut q = o.inner; q.v = 7` が `o.inner` を書き換えていた。
///
/// `mode` の [`crate::interpreter::BindCopy::FRESH_BIT`] の bit は「`h` はコールバックが作りたての値を積んだばかりのスロット」（生成コードが付ける・12-1）。
/// そのときだけ、誰とも共有していなければ複製しない（`bind_copy_held`。数えない参照はそのスロットの 1 つ）。
/// ⚠ 付いていないときは必ず複製する: ローカル変数のハンドルは番号で同じスロットを指し、参照を数えないので、
///   `if` 式などが変数のスロットをそのまま返すと共有を見抜けない。
pub(super) extern "C-unwind" fn ar_bind_value(mode: i32, h: i64) -> i64 {
    let fresh_bit = crate::interpreter::BindCopy::FRESH_BIT;
    let fresh = mode & fresh_bit != 0;
    // 作りたての値がいちばん上のスロットにあり、コピーもフリーズのフックも要らなければ、スロットのまま束縛する（speed_plan.md 2-6）
    if fresh && h >= INT_CACHE_BASE as i64 {
        let done = with_state_once(|s| {
            let st = s.borrow();
            st.error.is_none()
                && h as usize + 1 == st.arena.len()
                && crate::interpreter::BindCopy::from_code(mode & !fresh_bit)
                    .is_some_and(|m| crate::interpreter::Interpreter::bind_fresh_in_place(m, &st.arena[h as usize]))
        });
        if done {
            return h;
        }
    }
    let (has_err, val, interp_ptr, held) = with_state(|s| {
        let mut st = s.borrow_mut();
        let has_err = st.error.is_some();
        // 作りたての値がいちばん上のスロットにあれば、写さずに取り出す（このスロットを指すハンドルは `h` だけで、束縛した値を積み直した
        // 同じスロットのハンドルを返す・speed_plan.md 2-1）。持ち主はこの値だけになる（数えない参照は 0）
        if fresh && !has_err && h >= INT_CACHE_BASE as i64 && h as usize + 1 == st.arena.len() {
            let v = st.arena.pop().unwrap_or(Value::None);
            return (false, v, st.interp_ptr, Some(0));
        }
        (has_err, st.clone_value(h), st.interp_ptr, fresh.then_some(1))
    });
    if has_err { return TL_NONE; }
    let mode = mode & !fresh_bit;
    let Some(mode) = crate::interpreter::BindCopy::from_code(mode) else {
        with_state(|s| s.borrow_mut().error.set(format!("NativeError: unknown binding mode {mode}")));
        return TL_NONE;
    };
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for bind_value".to_string()));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    match interp.bind_copy_held(mode, val, held) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

/// 再代入 `x = e` のコピー（`reassign_value`・open_bugs.md #75）: `x` の今の値 `old_h` と照らして、写さずに入れてよければ `new_h` のまま、
/// 共有していれば写して積む（VM の `StoreLocalDeepCopy` と同じ `Interpreter::reassign_keeps` / `bind_copy`）。
/// ⚠ 生成コードが呼ぶのは、`new_h` がどの変数のスロットでもないとき（作りたての値・属性の読み）だけ。変数のスロットそのもの（`x = y`）だと、
///   参照カウントがスロット 1 つ分で、`y` と共有しているのを見抜けない（`ar_bind_value` の ⚠ と同じ）。参照カウントは、スロットと、ここで取り出したコピーの
///   2 つずつを除いて数える。
pub(super) extern "C-unwind" fn ar_reassign_value(new_h: i64, old_h: i64) -> i64 {
    let (has_err, new, old, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(new_h), st.clone_value(old_h), st.interp_ptr)
    });
    if has_err {
        return TL_NONE;
    }
    if crate::interpreter::Interpreter::is_plain_scalar(&new) || crate::interpreter::Interpreter::reassign_keeps(&new, 1, &old, 1) {
        return new_h;
    }
    drop(old);
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for reassign_value".to_string()));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    match interp.bind_copy_held(crate::interpreter::BindCopy::DeepCopy, new, None) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

/// `let x = <名前>` で名前がこの関数のローカルでないとき（`let_from_name`・1-6）。ソースの可変性は値を引いた
/// `ar_get_global` と同じ探し方（`get_var`）で引き、VM の `StoreLocalFromIdent` と同じ `vm_let_value_from_ident`
/// で決める（`mut` → 複製＋フリーズ・`let` → そのまま・変数でない → 複製＋フリーズ）。
pub(super) extern "C-unwind" fn ar_let_from_name(name_ptr: *const u8, name_len: i32, h: i64) -> i64 {
    let Some(name) = native_str(name_ptr, name_len, "variable name") else { return TL_NONE };
    let name = name.to_owned();
    let (has_err, val, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(h), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set(format!("NativeError: interpreter not set (binding from '{name}')")));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    let src_mutable = interp.global_var(&name).map(|v| v.is_mutable());
    match interp.vm_let_value_from_ident(src_mutable, val) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

pub(super) extern "C-unwind" fn ar_deep_copy(h: i64) -> i64 {
    let val = clone_value_at(h);
    crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::LetSelf, &val, false);
    let copied = crate::interpreter::Interpreter::deep_copy_value(val);
    push_handle(copied)
}
