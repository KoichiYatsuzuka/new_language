// native_api/callbacks/construct.rs — インスタンスの生成・生成コードの直接呼び出しのガード・新しい値の引き渡し。

use super::*;
use crate::interpreter::classes::ArgOrigins;
use crate::interpreter::Interpreter;

/// 型検査の注釈でレシーバのクラスを決めた直接呼び出しの前のガード（`method_guard`・native_object_access_plan.md 3-2・D-2）。
///
/// 注釈はヒントであって意味論の根拠ではない（`list[T]` の要素・`new_type` など、実行時に保証されない型がある）
/// ので、レシーバが本当にそのクラスのインスタンスか（クラスの型記述子）と、`mut self` のメソッドなら不変インスタンスでないかを
/// 確かめる。外れたら 0 を返し、生成コードは名前による呼び出し（[`ar_call_method_ic`]）へ回る（そちらが正しく
/// 振り分け、必要ならエラーを出す）。クラスの型記述子のポインタは箇所ごとのセルに 1 回だけ名前で引いて覚える（0 = まだ）。
/// 名前で引けなければ（シャドウなど）0 のまま返す＝毎回名前による呼び出し（遅いが正しい）。
pub(super) extern "C-unwind" fn ar_method_guard(obj_h: i64, class_ptr: *const u8, class_len: i32, cell: *mut u64, need_mutable: i32) -> i32 {
    use std::sync::atomic::{AtomicU64, Ordering};
    // ⚠ クラスの名前（の UTF-8 の検査）はセルが空のときだけ使う（copy_alloc_speed_plan.md 7-9）。以前は毎回検査していて、
    //   それがコンパイル済みの k1 の 9%（このガードの 2/3）だった。セルを埋めるのは名前が正しいときだけなので、正しくない
    //   名前は今までどおり、名前を引くたびにエラーになる。
    if cell.is_null() || obj_h < 3 {
        return 0;
    }
    let probe = with_state_once(|s| {
        // 状態も借りずに読む（speed_plan.md 5-1）。可変に借りられていれば外れ
        // SAFETY: 読み終わるまで状態を書く者はいない（このコールバックは利用者のコードも、状態を書く関数も呼ばない）
        let st = unsafe { s.try_borrow_unguarded() }.ok()?;
        match st.arena.get(obj_h as usize) {
            Some(Value::Instance(rc)) => {
                // 借りずに読む（speed_plan.md 5-1・`ar_attr_blocks` の 7-22 と同じ）: 読むだけで、読み終わるまで誰も可変に借りない
                // （コールバックの中で利用者のコードを呼ばない）。以前は `borrow()` で借用のフラグを書いて戻していた（借りられていたら
                // panic だった）。可変に借りられていたら外れ（名前による呼び出しへ）
                // SAFETY: 上のとおり
                let inst = unsafe { rc.try_borrow_unguarded() }.ok()?;
                Some((inst.class_desc().addr() as u64, inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0, st.interp_ptr))
            }
            _ => None,
        }
    });
    let Some((class_addr, immutable, interp_ptr)) = probe else { return 0 };
    // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（8 バイト境界）で、`AtomicU64` と同じレイアウト。
    let cell = unsafe { &*(cell as *const AtomicU64) };
    let mut want = cell.load(Ordering::Relaxed);
    if want == 0 {
        let Some(class_name) = native_str(class_ptr, class_len, "class name") else { return 0 };
        if interp_ptr.is_null() {
            return 0;
        }
        let interp = unsafe { &*interp_ptr };
        // ⚠ 今の大域（このモジュールの大域・`enter_native_globals`）だけを引く（known_bugs.md #30・型の照合の
        //   `names_another_class` と同じ）。`get_var` はローカルの枠を先に見るので、非同期タスクの本体が見ていた
        //   本体の同じ名前のクラスを引いて、セルに別のクラスを焼きうる。
        match interp.global_class_desc(class_name) {
            Some(desc) => {
                want = desc.addr() as u64;
                cell.store(want, Ordering::Relaxed);
            }
            None => return 0,
        }
    }
    i32::from(class_addr == want && !(need_mutable != 0 && immutable))
}

/// モジュール内のクラスの生成（`construct`・native_object_access_plan.md 5-1・D-4）。VM の `Call`（呼び先がクラス）と
/// 同じ `instantiate_evaled` を直接呼ぶ。引数の可変性（`let` 仮引数の複製）は `mut_mask` から VM と同じ規則で渡す。
/// ⚠ 以前の生成コードはクラスを `CB_GET_GLOBAL` で値として引き、`CB_CALL_FN` の低速パス（`call_value_with_args`）で
///   呼んでいた（呼び出しのたびにコールバック 2 回と値の振り分け）。
/// クラスは名前で引く（`CB_GET_GLOBAL` と同じ `get_var`。1-7 でモジュールの大域にいる）。クラスでない値に
/// 束縛されていたら（型検査が通さないはずだが）値として呼ぶ（`call_value_from_compiled`）。
pub(super) extern "C-unwind" fn ar_construct(name_ptr: *const u8, name_len: i32, args_ptr: *const i64, n_args: i32, mut_mask: u32) -> i64 {
    construct_by_name(std::ptr::null_mut(), name_ptr, name_len, args_ptr, n_args, mut_mask, SiteFlags::default())
}

/// `Class(args)` の呼び出し箇所ごとのセルつき版（`construct_ic`・native_object_access_plan.md 10-2・D-11）。セルに前回の
/// クラスの型記述子のポインタ（`ClassPtr::addr`）が入っていて、インタープリタの表（`native_classes`）にあれば、名前の検査も名前で引くことも
/// しない。無ければ（最初の 1 回・ワーカーの最初の 1 回）`ar_construct` と同じく名前で引き、表とセルを埋める。
/// ⚠ 以前（`construct`）は生成のたびに名前を UTF-8 として検査し、`get_var` で引いていた（1 回 約 80 ns）。
/// 同じ箇所の名前はいつも同じクラスを指す（モジュールの最上位のクラスは束縛し直せない・ローカルに同名があれば
/// 生成コードはこの経路を使わない）。
pub(super) extern "C-unwind" fn ar_construct_ic(
    cell: *mut u64,
    name_ptr: *const u8,
    name_len: i32,
    args_ptr: *const i64,
    n_args: i32,
    mut_mask: u32,
) -> i64 {
    // 作りたてのフラグを読んで 0 に戻すのと、エラーの有無・インタープリタを読むのを、状態を 1 回借りて済ませる（7-10）
    let (fresh, has_err, interp_ptr) = with_state_once(|s| {
        let st = s.borrow();
        (st.fresh_mask.take(), st.error.is_some(), st.interp_ptr)
    });
    let flags = SiteFlags { fresh, origins: ArgOrigins::default() };
    construct_at_site(cell, name_ptr, name_len, args_ptr, n_args, mut_mask, flags, has_err, interp_ptr)
}

/// 生成の引数について、生成コードが知らせたこと: 作りたてのフラグ `fresh`（bit i+1 = 引数 i）と、出どころ（[`arg_origins`]）。
#[derive(Clone, Copy, Default)]
struct SiteFlags {
    fresh: u32,
    origins: ArgOrigins,
}

/// [`ar_construct_ic`] の本体（スレッドの状態は読んである）。
#[allow(clippy::too_many_arguments)]
fn construct_at_site(
    cell: *mut u64,
    name_ptr: *const u8,
    name_len: i32,
    args_ptr: *const i64,
    n_args: i32,
    mut_mask: u32,
    flags: SiteFlags,
    has_err: bool,
    interp_ptr: *mut Interpreter,
) -> i64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    if !cell.is_null() {
        // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（IC のセルと同じ）
        let packed = unsafe { &*(cell as *const AtomicU64) }.load(Ordering::Relaxed);
        if packed != 0 {
            if has_err {
                return TL_NONE;
            }
            if !interp_ptr.is_null() {
                let interp = unsafe { &mut *interp_ptr };
                if let Some(cls) = cell_class(interp, packed).cloned() {
                    return construct_class(interp, cls, args_ptr, n_args, mut_mask, flags);
                }
            }
        }
    }
    construct_by_name(cell, name_ptr, name_len, args_ptr, n_args, mut_mask, flags)
}

/// `construct_args`（speed_plan.md 2-6）: [`ar_construct_ic`] と同じ生成で、数の引数はボックスに入れない。箇所のクラスが決まっていて合成した
/// `__init__` の直接格納で作れるなら、引数の配列も組み立てない。ほかは引数を積んで [`ar_construct_ic`] へ。
pub(super) extern "C-unwind" fn ar_construct_args(
    cell: *mut u64,
    name_ptr: *const u8,
    name_len: i32,
    args: *const ArArg,
    n_args: i32,
    mut_mask: u32,
    fresh: u32,
) -> i64 {
    ar_construct_args_built(cell, name_ptr, name_len, args, n_args, mut_mask, fresh, 0)
}

/// `construct_args_built`（object_memory_plan.md 3-1 の ⅳ の ①）: [`ar_construct_args`] に、引数が生成の式の結果かのフラグ `built`（bit i = 引数 i・
/// 作りたてのフラグ `fresh` と違って bit 0 から）を足したもの。フラグの付いた引数は、入れ子の値まで誰とも共有していないと分かれば束縛と格納の
/// 走査を省く（`Interpreter::store_auto_init`）。`fresh` が立たず `built` だけ立つ引数は、代入が書き換える変数の今の値（[`arg_origins`]）。直接格納で
/// 作れないクラス（手で書いた `__init__`）では、出どころは `Interpreter::move_into_init` が使う。
#[allow(clippy::too_many_arguments)]
pub(super) extern "C-unwind" fn ar_construct_args_built(
    cell: *mut u64,
    name_ptr: *const u8,
    name_len: i32,
    args: *const ArArg,
    n_args: i32,
    mut_mask: u32,
    fresh: u32,
    built: u32,
) -> i64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    // SAFETY: 生成コードがスタックに並べた `n_args` 個。
    let args = if n_args <= 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(args, n_args as usize) } };
    let (has_err, interp_ptr) = with_state_once(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err {
        return TL_NONE;
    }
    let origins = arg_origins(args, fresh, built);
    // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（IC のセルと同じ）
    let packed = if cell.is_null() { 0 } else { unsafe { &*(cell as *const AtomicU64) }.load(Ordering::Relaxed) };
    if packed != 0 && !interp_ptr.is_null() {
        let interp = unsafe { &mut *interp_ptr };
        if let Some(cls) = cell_class(interp, packed).cloned() {
            let casts = |i: usize, p: &crate::ast::Param| {
                arg_is_handle(&args[i])
                    && with_state_once(|s| {
                        let st = s.borrow();
                        st.arena.get(args[i].a as usize).is_some_and(|v| Interpreter::may_cast_on_bind(p, v))
                    })
            };
            let take = |i: usize| (ar_arg_value(&args[i], fresh & 1u32.checked_shl(i as u32 + 1).unwrap_or(0) != 0), mask_arg_is_mut(mut_mask, i));
            if let Some(r) = interp.construct_direct(&cls, args.len(), casts, take, origins) {
                return finish_construct(r);
            }
        }
    }
    let handles: Vec<i64> = args
        .iter()
        .map(|a| match a.kind {
            1 => push_handle(Value::Int(a.a)),
            2 => push_handle(Value::Float(f64::from_bits(a.a as u64))),
            3 => push_handle(ar_arg_value(a, false)),
            _ => a.a,
        })
        .collect();
    construct_at_site(cell, name_ptr, name_len, handles.as_ptr(), n_args, mut_mask, SiteFlags { fresh, origins }, has_err, interp_ptr)
}

/// `init_slots`（object_memory_plan.md 3-1 の ⅳ の ②）: `ar_new_instance` で作ったインスタンス `h` に、生成コードがポインタへ
/// 書かない引数（`skip` の bit i が 0 の引数 i）を、合成した `__init__` と同じ規則で格納する（`Interpreter::store_auto_rest`）。
/// 引数の配列・`mut_mask`・`fresh`・`built` は `ar_construct_args_built` と同じ。
/// 戻り値: 1 = 格納した（エラーが起きたら積んである）・0 = 何もしなかった（直接格納で作れないクラス・`__cast__` が起きうる引数。生成コードは
/// 今までの生成の経路へ回る。作りかけのインスタンスは捨てる）。先に積まれたエラーがあれば何もせずに 1。
#[allow(clippy::too_many_arguments)]
pub(super) extern "C-unwind" fn ar_init_slots(
    h: i64,
    args: *const ArArg,
    n_args: i32,
    mut_mask: u32,
    fresh: u32,
    built: u32,
    skip: u32,
) -> i32 {
    let inst = with_state_once(|s| match s.borrow().arena.get(h as usize) {
        Some(Value::Instance(rc)) => Some(rc.clone()),
        _ => None,
    });
    init_slots_of(inst, args, n_args, mut_mask, fresh, built, skip)
}

/// `init_slots_at`: [`ar_init_slots`] と同じ格納を、アリーナに積んでいないインスタンス（[`ar_alloc_instance`] が返した持っているポインタ `p`）へ
/// 行う（object_memory_plan.md 3-10 の ⅰ）。ポインタの参照は生成コードが持ったまま（ここでは借りるだけ）。戻り値も同じ。
pub(super) extern "C-unwind" fn ar_init_slots_at(
    p: *mut u64,
    args: *const ArArg,
    n_args: i32,
    mut_mask: u32,
    fresh: u32,
    built: u32,
    skip: u32,
) -> i32 {
    // SAFETY: 生成コードが持っているポインタ（生きているインスタンス）。作った参照は格納の後に捨てる（数は戻る）
    let inst = (!p.is_null()).then(|| unsafe { crate::interpreter::InstRef::clone_from_block(p) });
    init_slots_of(inst, args, n_args, mut_mask, fresh, built, skip)
}

/// [`ar_init_slots`] / [`ar_init_slots_at`] の本体（インスタンス `inst` へ格納する）。
fn init_slots_of(
    inst: Option<crate::interpreter::InstRef>,
    args: *const ArArg,
    n_args: i32,
    mut_mask: u32,
    fresh: u32,
    built: u32,
    skip: u32,
) -> i32 {
    // SAFETY: 生成コードがスタックに並べた `n_args` 個。
    let args = if n_args <= 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(args, n_args as usize) } };
    let (has_err, interp_ptr) = with_state_once(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err {
        return 1;
    }
    let (Some(rc), false) = (inst, interp_ptr.is_null()) else { return 0 };
    let interp = unsafe { &mut *interp_ptr };
    let casts = |i: usize, p: &crate::ast::Param| {
        arg_is_handle(&args[i])
            && with_state_once(|s| {
                let st = s.borrow();
                st.arena.get(args[i].a as usize).is_some_and(|v| Interpreter::may_cast_on_bind(p, v))
            })
    };
    let take = |i: usize| (ar_arg_value(&args[i], fresh & 1u32.checked_shl(i as u32 + 1).unwrap_or(0) != 0), mask_arg_is_mut(mut_mask, i));
    // ⚠ 作ったばかりのインスタンスは利用者のコードから届かないので、書くために借りたまま格納してよい（`instantiate_evaled` と同じ）
    let r = {
        let mut inst = rc.borrow_mut();
        interp.store_auto_rest(&mut inst, args.len(), casts, take, arg_origins(args, fresh, built), skip)
    };
    match r {
        None => 0,
        Some(Ok(())) => 1,
        Some(Err(e)) => {
            with_state_once(|s| s.borrow_mut().error.set(e));
            1
        }
    }
}

/// 生成コードのフラグ `fresh`（bit i+1 = 引数 i は作りたて）と `built`（bit i = 引数 i）から、引数の出どころを作る。生成の結果はいつも作りたてなので、
/// `built` だけが立つ引数は、代入 `x = C(.., x, ..)` が書き換える変数 `x` の今の値（`llvm_codegen/overwritten_args.rs`・open_bugs.md の #6・
/// 2026-12-23）。変数のスロットと取り出した引数で、参照カウントは 2 になる。
///
/// 種類 4 の引数は、代入 `r.f = C(.., r.f, ..)` が書き換えるフィールドの今の値（open_bugs.md の #58・2026-12-23）。フィールドは変数と違って利用者のほかの
/// コードから届くので、ほかの引数の束縛がそのコードを走らせうるなら（`__copy__` など）控えない（VM の `vm/run/overwritten.rs` と同じ）。
fn arg_origins(args: &[ArArg], fresh: u32, built: u32) -> ArgOrigins {
    let made = fresh >> 1;
    let origins = ArgOrigins { built: built & made, overwritten: built & !made, reachable: false };
    let fields = args.iter().take(31).enumerate().filter(|(_, a)| a.kind == 4).fold(0u32, |m, (i, _)| m | 1 << i);
    if fields == 0 {
        return origins;
    }
    let others_run_code = with_state_once(|s| {
        let st = s.borrow();
        args.iter()
            .any(|a| a.kind == 0 && st.arena.get(a.a as usize).is_some_and(Interpreter::binding_runs_code))
    });
    if others_run_code {
        return origins;
    }
    ArgOrigins { overwritten: origins.overwritten | fields, reachable: true, ..origins }
}

/// 引数 `a` がアリーナのハンドルか（種類 0・4）。
fn arg_is_handle(a: &ArArg) -> bool {
    matches!(a.kind, 0 | 4)
}

/// 生成の引数 1 つ（`ArArg`）の値。ハンドルは作りたてのフラグ `fresh` があればスロットから取り出す（[`take_handle`]）。種類 3（`list` の借りた
/// ブロックのポインタ・object_memory_plan.md 3-7 の ③）は参照を 1 つ足した値にする（ポインタは生成コードが持ったまま）。
pub(super) fn ar_arg_value(a: &ArArg, fresh: bool) -> Value {
    match a.kind {
        1 => Value::Int(a.a),
        2 => Value::Float(f64::from_bits(a.a as u64)),
        3 => {
            use crate::interpreter::value::owned_addr::{self, HeapKind};
            let p = a.a as *mut u64;
            // ブロックが空なのは作る所でエラーが積まれていたときだけで、そのときは格納まで来ない
            // SAFETY: 空でなければ、生成コードが持っている生きている `list` のブロックのポインタ
            match (!p.is_null()).then(|| unsafe { owned_addr::to_value(p, HeapKind::List) }).flatten() {
                Some(v) => v,
                None => {
                    eprintln!("internal error: generated code passed an empty list address to a construction (object_memory_plan.md 3-7)");
                    std::process::abort();
                }
            }
        }
        _ => with_state_once(|s| take_handle(&mut s.borrow_mut(), a.a, fresh)),
    }
}

/// ハンドルの値。作りたてのフラグ（`fresh`）があればスロットから取り出す（決まったスロット・小さい整数のスロットは取り出さない）。
pub(in crate::interpreter::native_api) fn take_handle(st: &mut crate::interpreter::native_api::NativeCallState, h: i64, fresh: bool) -> Value {
    if fresh && h >= crate::interpreter::native_api::INT_CACHE_BASE as i64 {
        return st.arena.get_mut(h as usize).map_or(Value::None, |slot| std::mem::replace(slot, Value::None));
    }
    st.clone_value(h)
}

/// レシーバの値。Python のオブジェクトで、生成コードのフラグ `fresh`（`CB_SET_FRESH` の bit 0: このスロットを指すのは渡したハンドルだけ）があれば
/// スロットから取り出す（呼び出しの間の CPython の参照が VM と同じ数になる・full_compile_plan.md 5-4）。
///
/// 例: `rc.make().count_self()` の `sys.getrefcount(self)` は CPython と同じ 2（スロットに残すと 3 になり、numpy の `resize` が
/// 「ほかから参照されている」エラーになった）
pub(super) fn take_receiver(st: &mut crate::interpreter::native_api::NativeCallState, h: i64, fresh: bool) -> Value {
    let python = fresh && matches!(usize::try_from(h).ok().and_then(|i| st.arena.get(i)), Some(Value::PyObject(_)));
    take_handle(st, h, python)
}

/// クラスを名前で引いて生成する（`construct` と `construct_ic` の外れたときの経路）。`cell` があればクラスを表とセルに入れる。
/// 直後の生成・名前によるメソッド呼び出しの「作りたての引数」のフラグを入れる（`set_fresh`・2-4）。
pub(super) extern "C-unwind" fn ar_set_fresh(mask: u32) {
    with_state_once(|s| s.borrow().fresh_mask.set(mask));
}

/// フラグを読んで 0 に戻す。⚠ `ar_construct_ic` / `ar_call_method_ic` は**入口の最初に**読む（途中で抜けても、次の
/// 呼び出しにフラグが残らないように。`ar_construct_ic` はエラーの有無と一緒に、状態を借りる 1 回の中で読む・7-10）。
pub(super) fn take_fresh_mask() -> u32 {
    with_state_once(|s| s.borrow().fresh_mask.take())
}

/// 引数 `i` の値。作りたてのフラグ（`fresh` の bit i+1）が付いていれば、アリーナのスロットから**取り出す**（スロットは `None` になる。
/// 生成コードはそのスロットを二度と読まない）。付いていなければ今までどおりスロットの値の写し。
/// ⚠ 小さい整数・真偽値・`None` の共有のスロット（`INT_CACHE_BASE` より前）は取り出さない。
pub(super) fn arg_value(args_ptr: *const i64, i: usize, fresh: u32) -> Value {
    with_state_once(|s| arg_value_in(&mut s.borrow_mut(), args_ptr, i, fresh))
}

/// [`arg_value`] の本体。スレッドの状態を借りたまま引数を続けて読む所（生成・7-10）が使う。
fn arg_value_in(st: &mut crate::interpreter::native_api::NativeCallState, args_ptr: *const i64, i: usize, fresh: u32) -> Value {
    let h = unsafe { *args_ptr.add(i) };
    if i < 31 && fresh & (1 << (i + 1)) != 0 && h >= crate::interpreter::native_api::INT_CACHE_BASE as i64 {
        return match st.arena.get_mut(h as usize) {
            Some(slot) => std::mem::replace(slot, Value::None),
            None => Value::None,
        };
    }
    st.clone_value(h)
}

/// 直接呼び出しの `let self` / `let` 仮引数へ渡す作りたての値（`copy_fresh`・2-4）。`h` のスロットの 1 個は数えずに、
/// 誰とも共有していなければ複製しない（VM の `copy_value_held` / レシーバの `deep_copy_value` と同じ結果）。
pub(super) extern "C-unwind" fn ar_copy_fresh(h: i64, is_self: i32) -> i64 {
    let (has_err, val, interp_ptr) = with_state_once(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(h), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    if interp_ptr.is_null() {
        with_state_once(|s| s.borrow_mut().error.set("NativeError: interpreter not set for copy_fresh".to_string()));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    if is_self != 0 {
        // `let self`: `deep_copy_value`（`__copy__` を呼ばない・フラグを保つ）。共有していなければそのまま
        let unshared = h >= crate::interpreter::native_api::INT_CACHE_BASE as i64 && Interpreter::is_unshared(&val, 2);
        crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::LetSelf, &val, unshared);
        if unshared {
            return h;
        }
        return push_handle(Interpreter::deep_copy_value(val));
    }
    let held = usize::from(h >= crate::interpreter::native_api::INT_CACHE_BASE as i64);
    match interp.copy_value_held(val.clone(), held + 1) {
        // 写さなかった（同じ実体）ならスロットをそのまま使う
        Ok(v) if Interpreter::same_heap_value(&v, &val) => h,
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state_once(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

/// 直接呼び出しの `let self` / `let` 仮引数へ渡す `mut` の値（`borrow_or_copy`・4-4）。呼ぶ関数が読むだけで、走っている
/// タスクが無ければ複製しない（VM の `try_fast_bind` と同じ判定・`Interpreter::may_borrow_for`）。
/// ⚠ セルはプロセスに 1 つだが、覚えるのは「名前が読むだけの集合にあるか」だけ。非同期タスクのワーカーは
///   自分が走っているタスクなので、セルが 1 でも必ず複製する（`no_live_tasks` が偽）。
///
/// `is_self` は種類: 0 = `let` 仮引数・1 = `let self`・2 = `let` 仮引数で、渡す値がレシーバ・ほかの引数と**重ならない**と
/// 生成コードが言えたもの（同じ変数の別のフィールド・4-6）。2 のときは、呼ぶ関数が自分の `mut` 仮引数だけを書き換える
/// 関数（`ReadonlyFns::is_confined_writer`）でも複製しない。
pub(super) extern "C-unwind" fn ar_borrow_or_copy(h: i64, is_self: i32, name_ptr: *const u8, name_len: i32, cell: *mut u64) -> i64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    if !cell.is_null() && h >= crate::interpreter::native_api::INT_CACHE_BASE as i64 && crate::live_tasks::no_live_tasks() {
        // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（IC のセルと同じ）
        let cell = unsafe { &*(cell as *const AtomicU64) };
        let mut known = cell.load(Ordering::Relaxed);
        if known == 0 {
            let interp_ptr = with_state_once(|s| s.borrow().interp_ptr);
            if let (Some(name), false) = (native_str(name_ptr, name_len, "function name"), interp_ptr.is_null()) {
                let interp = unsafe { &*interp_ptr };
                let ok = if is_self == 2 {
                    interp.readonly_fns.is_confined_writer(name)
                } else {
                    interp.readonly_fns.contains(name)
                };
                known = if ok { 1 } else { 2 };
                cell.store(known, Ordering::Relaxed);
            }
        }
        if known == 1 {
            if is_self == 1 {
                return h;
            }
            // 仮引数: `__copy__` を持つクラスの値は今までどおり `__copy__` を呼ぶ
            let (val, interp_ptr) = with_state_once(|s| {
                let st = s.borrow();
                (st.clone_value(h), st.interp_ptr)
            });
            if !interp_ptr.is_null() && !unsafe { &*interp_ptr }.has_copy_hook(&val) {
                return h;
            }
        }
    }
    if is_self == 1 {
        ar_deep_copy(h)
    } else {
        ar_copy_arg(h)
    }
}

fn construct_by_name(
    cell: *mut u64,
    name_ptr: *const u8,
    name_len: i32,
    args_ptr: *const i64,
    n_args: i32,
    mut_mask: u32,
    flags: SiteFlags,
) -> i64 {
    let Some(name) = native_str(name_ptr, name_len, "class name") else { return TL_NONE };
    let (has_err, interp_ptr) = with_state_once(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    if interp_ptr.is_null() {
        with_state_once(|s| s.borrow_mut().error.set(format!("NativeError: interpreter not set (constructing '{name}')")));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    // クラスの定義より前の呼び出しは、同じ名前の組み込みを呼ぶ（VM の `LoadGlobal` と同じ順。例: `class abs` の前の `abs(-5)`・5-4）
    match interp.global_var(name).map(|v| v.get_value()).or_else(|| interp.builtin_value(name)) {
        Some(Value::Class(cls)) => {
            remember_site_class(interp, cell, cls.rc());
            construct_class(interp, cls.rc().clone(), args_ptr, n_args, mut_mask, flags)
        }
        Some(other) => {
            let args = (0..n_args as usize)
                .map(|i| (None, clone_value_at(unsafe { *args_ptr.add(i) }), super::calls::arg_is_mut(mut_mask, i)))
                .collect();
            finish_construct(interp.call_value_from_compiled(other, args))
        }
        None => finish_construct(Err(format!("NameError: '{name}' is not defined"))),
    }
}

/// クラスを VM の `Call` と同じ `instantiate_evaled` で生成する。引数の可変性は `mut_mask` から VM と同じ規則で渡す。
fn construct_class(
    interp: &mut Interpreter,
    cls: std::rc::Rc<crate::interpreter::ClassValue>,
    args_ptr: *const i64,
    n_args: i32,
    mut_mask: u32,
    flags: SiteFlags,
) -> i64 {
    // 作りたてのフラグの付いた引数はスロットから取り出す（2-4・参照カウントを VM と同じにして、束縛と格納の複製を省く）。
    // 並びは領域から取り（`instantiate_evaled` が戻す）、引数は状態を 1 回借りて全部読む（7-10）
    let mut evaled = interp.take_evaled_buf();
    with_state_once(|s| {
        let mut st = s.borrow_mut();
        evaled.extend(
            (0..n_args.max(0) as usize).map(|i| (None, arg_value_in(&mut st, args_ptr, i, flags.fresh), mask_arg_is_mut(mut_mask, i))),
        );
    });
    finish_construct(interp.call_from_compiled(|me| me.instantiate_evaled_from(cls, evaled, flags.origins)))
}

fn finish_construct(r: Result<Value, String>) -> i64 {
    match r {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state_once(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

/// 生成の箇所のセルの値 `packed`（0 でないこと）のクラス（インタープリタの表 `native_classes` にあれば）。
fn cell_class(
    interp: &Interpreter,
    packed: u64,
) -> Option<&std::rc::Rc<crate::interpreter::ClassValue>> {
    // SAFETY: セルに入れるのは [`remember_site_class`] が書いた `ClassPtr::addr` だけ（型記述子は解放しない）
    let desc = unsafe { crate::interpreter::ClassPtr::from_addr(packed as usize) }?;
    interp.native_classes.get(&desc)
}

/// 生成の箇所のセルとインタープリタの表に、名前で引いたクラスを覚える（2 回目からは名前で引かない・10-2）。
fn remember_site_class(
    interp: &mut Interpreter,
    cell: *mut u64,
    cls: &std::rc::Rc<crate::interpreter::ClassValue>,
) {
    use std::sync::atomic::{AtomicU64, Ordering};
    if !cell.is_null() {
        interp.native_classes.insert(cls.desc, cls.clone());
        // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（IC のセルと同じ）
        unsafe { &*(cell as *const AtomicU64) }.store(cls.desc.addr() as u64, Ordering::Relaxed);
    }
}

/// 生成の箇所 `cell`（null でないこと）のクラス。`ar_construct_ic` と同じ引き方: セルが埋まっていて表にあればそれ、
/// 無ければ名前で引いて覚える。クラスでない値・見つからない名前は `None`（呼ぶ側は従来の経路へ回り、そちらがエラーを出す）。
fn site_class(
    interp: &mut Interpreter,
    cell: *mut u64,
    name_ptr: *const u8,
    name_len: i32,
) -> Option<std::rc::Rc<crate::interpreter::ClassValue>> {
    use std::sync::atomic::{AtomicU64, Ordering};
    // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（IC のセルと同じ）
    let packed = unsafe { &*(cell as *const AtomicU64) }.load(Ordering::Relaxed);
    if packed != 0 {
        if let Some(cls) = cell_class(interp, packed) {
            return Some(cls.clone());
        }
    }
    let name = native_str(name_ptr, name_len, "class name")?;
    // クラスの定義より前の呼び出しは、同じ名前の組み込みを呼ぶ（VM の `LoadGlobal` と同じ順。例: `class abs` の前の `abs(-5)`・5-4）
    match interp.global_var(name).map(|v| v.get_value()).or_else(|| interp.builtin_value(name)) {
        Some(Value::Class(cls)) => {
            remember_site_class(interp, cell, cls.rc());
            Some(cls.rc().clone())
        }
        _ => None,
    }
}

/// 合成した `__init__` で作るインスタンスを、引数を格納する前の状態で作ってアリーナに積む（`new_instance`・
/// copy_alloc_speed_plan.md 7-11）。生成コードはこのあと数値の引数をポインタ `*out` へ直接書き、初期化のフラグを立てる。これは
/// `store_auto_init` が `store_field_checked` で行う格納と同じ結果になる: 作ったばかりのインスタンスは不変でなく、どの slot も
/// まだ初期化されていないので格納の検査は通り、値の変換（幅への切り詰め・`float32` への丸め）は生成コードが
/// `InstanceData::store_field` と同じ規則で行う。
/// クラスは `ar_construct_ic` と同じセル・同じ引き方（[`site_class`]）で決め、生成コードの表（`DirectClassDesc`）のとおりか
/// （並び・幅・`mut`）と、合成した `__init__` の格納の順が `slots` と同じか（`Interpreter::auto_init_direct_ok`）を
/// 確かめる。確かめたクラスは照合のセル `checked` に型記述子のポインタで覚え、2 回目からは照合しない（答えはクラスと、箇所ごとに
/// 決まった表と順だけで決まる。`ar_inst_block` のセルと同じ考え）。外れ・先に積まれたエラーは 0 を返して何もしない
/// （生成コードは今までの `ar_construct_ic` へ回り、結果もエラーも今までどおり）。
#[allow(clippy::too_many_arguments)]
pub(super) extern "C-unwind" fn ar_new_instance(
    cell: *mut u64,
    checked: *mut u64,
    name_ptr: *const u8,
    name_len: i32,
    desc: *const crate::interpreter::value::DirectClassDesc,
    slots: *const i64,
    n: i32,
    out: *mut *mut u64,
) -> i64 {
    if out.is_null() {
        return 0;
    }
    let Some(rc) = new_checked_instance(cell, checked, name_ptr, name_len, desc, slots, n) else { return 0 };
    // ブロックはインスタンスが生きている間動かない（プレフィックスと同じ確保・2-2）。インスタンスはすぐ下でアリーナのスロットに置き、生成コードは
    // 次にコールバックを呼ぶ前に書き終える（その間インスタンスを借りている者はいない・D-13 ④）。
    let block = rc.block_ptr();
    let h = push_built(|| Value::Instance(rc));
    unsafe { *out = block };
    h
}

/// `alloc_instance`: [`ar_new_instance`] と同じ確かめで、合成した `__init__` で作るインスタンスを引数を格納する前の状態で作り、アリーナに
/// 積まずに**持っているポインタ**（ブロックのバイト 0〜7・参照を 1 つ持つ）を返す（object_memory_plan.md 3-10 の ⅰ）。外れ・先に積まれたエラーは
/// null（何も作らない）。生成コードは数の引数をポインタへ書いてから、残りを [`ar_init_slots_at`] で格納し、親のスロットへ移すか
/// `ar_obj_give_handle` でアリーナへ移す。
#[allow(clippy::too_many_arguments)]
pub(super) extern "C-unwind" fn ar_alloc_instance(
    cell: *mut u64,
    checked: *mut u64,
    name_ptr: *const u8,
    name_len: i32,
    desc: *const crate::interpreter::value::DirectClassDesc,
    slots: *const i64,
    n: i32,
) -> *mut u64 {
    match new_checked_instance(cell, checked, name_ptr, name_len, desc, slots, n) {
        Some(rc) => rc.into_block(),
        None => std::ptr::null_mut(),
    }
}

/// 実行時の表の `alloc_instance_desc`（object_memory_plan.md 3-19 の ⅳ）: クラスの型記述子 `desc`（DLL の定数・`class` の定義がそのクラスの型記述子に使った
/// もの・3-19 の ⅲ）だけで、[`ar_alloc_instance`] と同じインスタンス（格納する前・持っているポインタ）を作る。インタープリターに触らない:
/// プレフィックスのクラスは空で（クラスは型記述子でこのスレッドの表から引く・3-19 の ⅱ）、可変のフラグは生成コードが渡す `mut_bits`（合成した
/// `__init__` の格納の順のスロットのうち `mut` のスロットの bit）。
/// 作るのは、照合のセル `checked` が `desc` を覚えているとき（[`new_checked_instance`] が箇所のクラス・表・格納の順を確かめた: クラスの
/// 型記述子が `desc` なら、フラグの bit も `alloc_instance` の計画と同じ）で、型記述子が既定値の無いクラスのもので、エラーが積まれていないときだけ。ほかは
/// null を返して何もしない（生成コードは `alloc_instance` の従来の経路へ回る）。
pub(super) extern "C-unwind" fn ar_alloc_instance_desc(
    desc: *const crate::interpreter::value::ClassDesc,
    checked: *const u64,
    mut_bits: i64,
) -> *mut u64 {
    use crate::interpreter::value::{ClassPtr, DESC_LAYOUT, DESC_NO_DEFAULTS};
    use std::sync::atomic::{AtomicU64, Ordering};
    if desc.is_null() || checked.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（IC のセルと同じ）
    if unsafe { &*(checked as *const AtomicU64) }.load(Ordering::Relaxed) != desc as u64 {
        return std::ptr::null_mut();
    }
    // SAFETY: ポインタを読むだけ（`ar_pending_flag` と同じ）
    if unsafe { &*ar_pending_flag() }.load(Ordering::Relaxed) != 0 {
        return std::ptr::null_mut();
    }
    // SAFETY: セルが覚えているポインタは、`class` の定義がクラスの型記述子に使った（解放しない）型記述子
    let Some(p) = (unsafe { ClassPtr::from_addr(desc as usize) }) else { return std::ptr::null_mut() };
    let want = DESC_LAYOUT | DESC_NO_DEFAULTS;
    if p.desc().flags & want != want {
        return std::ptr::null_mut();
    }
    crate::interpreter::InstRef::new(crate::interpreter::InstanceData::new_from_desc(p, mut_bits as u64)).into_block()
}

/// [`ar_new_instance`] / [`ar_alloc_instance`] の本体: 箇所のクラスを引き（[`site_class`]）、表と格納の順を 1 度だけ照らして
/// （照合のセル `checked`）、格納する前のインスタンスを作る。外れ・先に積まれたエラーは `None`。
#[allow(clippy::too_many_arguments)]
fn new_checked_instance(
    cell: *mut u64,
    checked: *mut u64,
    name_ptr: *const u8,
    name_len: i32,
    desc: *const crate::interpreter::value::DirectClassDesc,
    slots: *const i64,
    n: i32,
) -> Option<crate::interpreter::InstRef> {
    use std::sync::atomic::{AtomicU64, Ordering};
    if cell.is_null() || checked.is_null() || desc.is_null() || n <= 0 || slots.is_null() {
        return None;
    }
    let (has_err, interp_ptr) = with_state_once(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err || interp_ptr.is_null() {
        return None;
    }
    let interp = unsafe { &mut *interp_ptr };
    let cls = site_class(interp, cell, name_ptr, name_len)?;
    // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（IC のセルと同じ）
    let checked = unsafe { &*(checked as *const AtomicU64) };
    let id1 = cls.desc.addr() as u64;
    if checked.load(Ordering::Relaxed) != id1 {
        // SAFETY: `desc` は生成コードが DLL の中に置いた表
        let (cname, fields) = unsafe { read_direct_desc(desc) }?;
        // SAFETY: 生成コードが渡す `n` 個の `i64` の定数（DLL の中）
        let want = unsafe { std::slice::from_raw_parts(slots, n as usize) };
        if !cls.matches_direct_desc(cname, &fields) || !interp.auto_init_direct_ok(&cls, want) {
            return None;
        }
        checked.store(id1, Ordering::Relaxed);
    }
    // スロットを持つクラスは計画のスロットの可変のフラグも立てる（生成コードは書かない・3-1 の ⅳ の ②）
    Some(crate::interpreter::InstRef::new(Interpreter::new_direct_instance(&cls)))
}
