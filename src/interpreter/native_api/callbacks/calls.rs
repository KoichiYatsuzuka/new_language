// native_api/callbacks/calls.rs — 関数・メソッド・組み込みの呼び出しのコールバック。

use super::*;

/// 純スカラー引数のハンドル 1 個を u64 スロット値へデコードする（#83 で切り出し）。
///
/// ⚠ **アリーナから直接読む**（`Value` のクローンを挟まない）。これが `TypedArgs::marshal` を
/// 通さない唯一の理由で、STATE アクセスが ~8 回 → 1〜2 回になる（#76 で残した例外）。
/// 型の許容表は共有マーシャラと同一に保つこと（`I64` は int のみ・`F64` は float と int）。
#[inline]
fn scalar_handle_slot(st: &NativeCallState, h: i64, ty: &crate::interpreter::value::AbiTy) -> Option<u64> {
    use crate::interpreter::value::AbiTy;
    let (iv, fv): (Option<i64>, Option<f64>) = match h {
        x if (3..INT_CACHE_BASE as i64).contains(&x) => (Some(x - 3), None),
        x if x >= INT_CACHE_BASE as i64 => match st.arena.get(x as usize) {
            Some(Value::Int(v)) => (Some(*v), None),
            Some(Value::Float(f)) => (None, Some(*f)),
            _ => return None,
        },
        _ => return None, // None/Bool/sentinel → ハンドル経路へ
    };
    match (iv, fv, ty) {
        (Some(v), _, AbiTy::I64) => Some(v as u64),
        (Some(v), _, AbiTy::F64) => Some((v as f64).to_bits()),
        (_, Some(f), AbiTy::F64) => Some(f.to_bits()),
        _ => None,
    }
}

/// 全引数が純スカラーのときのマーシャリング（#83 で切り出し）。`false` ＝ ハンドル経路へ。
///
/// ⚠ **1 回の STATE ボローで全引数を処理する**のが要点（借用を跨がないこと）。
#[inline]
fn marshal_scalar_handles(
    ta: &mut crate::interpreter::value::TypedArgs,
    params: &[crate::interpreter::value::AbiTy],
    args_ptr: *const i64,
    n: usize,
) -> bool {
    with_state(|s| {
        let st = s.borrow();
        for (i, ty) in params.iter().enumerate().take(n) {
            let h = unsafe { *args_ptr.add(i) };
            match scalar_handle_slot(&st, h, ty) {
                Some(v) => ta.slots[i] = v,
                None => return false,
            }
        }
        true
    })
}

/// 統一 typed ABI 最速パス（ネイティブ → C DLL）の試行（#83 で `ar_call_fn` から切り出し）。
///
/// 引数ハンドルを 1 回の STATE ボローで u64 スロットへ展開し、`{name}_typed` を直接呼ぶ。
/// `enter_native_call` / `exit_native_call`・per-arg unmarshal コールバック・結果 marshal が
/// すべて消える（STATE アクセス ~8 回 → 1〜2 回）。
///
/// - `Some(h)`: この経路で決着した（エラーも `STATE.error` に載せて `TL_NONE` を返す形で含む）
/// - `None`: この経路に載らない ⇒ **呼び出し側がハンドル経路へ落とす**
///
/// ⚠ この層は named-variable の概念がない（アリーナハンドル止まり）ため、
/// `named_mut` は常に空＝**書き戻しなし**（安全側・#76）。
///
/// ⚠⚠ **#83 以前はこれが `ar_call_fn` に直書きで、ガードが 4 段入れ子になっていた**
/// （制御ネスト 8 ＝ src 最深）。早期 return へ反転してある — **`if` を足して深くしないこと**。
///
/// ⚠⚠ **`#[inline(always)]` を外さないこと**（#83）。呼び出し元は `ar_call_fn` の 1 箇所だけで、
/// #83 以前は文字どおりインライン展開されていたコード。切り出しただけで生成コードが変わると
/// **cdll ベンチが 0.94x に動く**（実測。⚠ cdll は `ar_call_fn` を通らないので
/// **これは経路の速度ではなくコード配置の話** — 属性を戻すだけで 1.04x に振れた）。
#[inline(always)]
fn try_typed_fast_call(fn_val: &Value, args_ptr: *const i64, n_args: i32) -> Option<i64> {
    use crate::interpreter::value::{AbiTy, Marshalled, TypedArgs};
    use std::sync::atomic::Ordering;

    let Value::NativeFunction(fn_ref) = fn_val else {
        return None;
    };
    let sig = fn_ref.typed_sig.as_ref()?;
    let typed_ptr = fn_ref.typed_fn_ptr.load(Ordering::Relaxed);
    let n = n_args as usize;
    if typed_ptr == 0 || n != sig.params.len() || n > 16 {
        return None;
    }

    // 数値（`I64` / `F64`）以外の引数（構造体ポインタ・書き込みポインタ・`bool`・`bytes`・`Ptr`・`ArPtrProtocol`）を
    // 含む場合は、値に戻して共有の `marshal` を通す（P3/P4・4-4 — .claude/skills/c-abi-interop/SKILL.md）。
    let has_ptr = sig.params.iter().any(|p| !matches!(p, AbiTy::I64 | AbiTy::F64));
    // ⚠⚠ **move 禁止**（`slots` が `out_locals` を指す）。ここに置いたまま使う。
    let mut ta = TypedArgs::new();

    let ok = if !has_ptr {
        marshal_scalar_handles(&mut ta, &sig.params, args_ptr, n)
    } else {
        // 1 回の STATE ボローでハンドルを Value に解決（Instance は Rc クローンのみで安価）、
        // 以降は STATE の外で処理する。マーシャリング本体は共有実装（#76）。
        let vals: Vec<Value> = with_state(|s| {
            let st = s.borrow();
            (0..n).map(|i| st.clone_value(unsafe { *args_ptr.add(i) })).collect()
        });
        match ta.marshal(&vals, &sig.params, &[]) {
            Ok(Marshalled::Ready) => true,
            Ok(Marshalled::TypeMismatch) => false,
            Err(e) => {
                with_state(|s| s.borrow_mut().error.set(e));
                return Some(TL_NONE);
            }
        }
    };
    if !ok {
        return None; // 型不一致 → 既存のハンドル経路にフォールバック
    }

    // 呼び出し本体は 4 経路で共有（#54 / #76）。⚠ この層はエラーを戻り値で返せないので
    // `STATE.error` に載せて TL_NONE を返す — 違いはそこだけ。
    // SAFETY: `typed_ptr` は typed_sig 付き（`build_cpp_typed_sig` 検証済み）の関数。
    // 戻り値は呼び出し本体が引数のバッファの生きているうちにデコードする（4-4・`invoke_typed_abi`）。
    // ⚠ OutPtr の書き戻しは無い（名前が無いので安全側 ＝ `ta.out_wb` は常に空）。
    match unsafe {
        crate::interpreter::value::invoke_typed_abi(typed_ptr, &ta.slots, std::mem::take(&mut ta.cleanups), &sig.ret)
    } {
        // 小整数はキャッシュ済みハンドル（`push_handle` が STATE を触らない）・`None` は TL_NONE
        Ok(v) => Some(push_handle(v)),
        Err(crate::interpreter::native_api::TypedAbiError::Text(e)) => {
            with_state(|s| s.borrow_mut().error.set(e));
            Some(TL_NONE)
        }
        // 箇所を持つ例外（object_memory_plan.md 4-2 の ⅱ）は組んだまま積む（呼んだ生成コードが自分の枠を足す）
        Err(crate::interpreter::native_api::TypedAbiError::Raised(raised)) => {
            crate::interpreter::native_api::set_thrown_error(raised);
            Some(TL_NONE)
        }
    }
}

/// 関数ハンドルと引数ハンドル配列を受け取り関数を呼び出す C コールバック（引数はどれも `mut` の値とみなす）。
pub(super) extern "C-unwind" fn ar_call_fn(fn_h: i64, args_ptr: *const i64, n_args: i32) -> i64 {
    call_fn_masked(fn_h, args_ptr, n_args, u32::MAX, None, 0)
}

/// [`ar_call_fn`] の、どの引数が `mut` の値かを受け取る版（`mut_mask` の bit i+1 = 引数 i・`method_mut_mask_args`）。
///
/// 例: `let ys = pick(xs)`（`xs` は `let`・`fn pick(let v: list[int])` は `v` を返す）の `ys` は、VM と同じく `xs` と同じオブジェクト
pub(super) extern "C-unwind" fn ar_call_fn_let(fn_h: i64, args_ptr: *const i64, n_args: i32, mut_mask: u32) -> i64 {
    call_fn_masked(fn_h, args_ptr, n_args, mut_mask, None, 0)
}

/// [`ar_call_fn_let`] の、値が外部言語の関数なら戻り値を宣言型と照合する版（`info` は [`check_native_ffi_return`]・full_compile_plan.md 5-4）。
///
/// 例: `from m import[py] f`（`def f() -> int` が文字列を返す）の `f()` は、VM と同じ `FfiTypeError`
/// ⚠ 以前は照合せず、文字列が `int` の値として流れた（`m.f()` の形だけ照合していた）
/// 照合の要らない型なら `info` は空。直前の `CB_SET_FRESH` のフラグの付いた引数はスロットから取り出して渡す（CPython の参照カウント）。
pub(super) extern "C-unwind" fn ar_call_fn_checked(
    fn_h: i64,
    args_ptr: *const i64,
    n_args: i32,
    mut_mask: u32,
    info_ptr: *const u8,
    info_len: i32,
) -> i64 {
    let fresh = take_fresh_mask();
    let Some(info) = native_str(info_ptr, info_len, "call info") else { return TL_NONE };
    call_fn_masked(fn_h, args_ptr, n_args, mut_mask, Some(info).filter(|i| !i.is_empty()), fresh)
}

/// 引数のハンドルに、束縛で値を変えうるもの（`__cast__[T]` を持つクラスのインスタンス・利用者の `new_type` の値）がありうるか。
/// そういうクラスを 1 つも定義していなければ、引数は見ない。
fn may_convert_args(args_ptr: *const i64, n_args: i32) -> bool {
    crate::interpreter::functions::has_cast_methods()
        && with_state(|s| {
            let st = s.borrow();
            // SAFETY: 生成コードが渡す、`n_args` 個のハンドルの配列
            (0..n_args as usize).any(|i| matches!(st.arena.get(unsafe { *args_ptr.add(i) } as usize), Some(Value::Instance(_))))
        })
}

/// 引数 `i` が `mut` の値か（印は 31 個まで。入りきらない引数は `mut` とみなして写す）。
pub(super) fn arg_is_mut(mut_mask: u32, i: usize) -> bool {
    i >= 31 || mut_mask >> (i + 1) & 1 != 0
}

/// 関数の値の呼び出しの本体。
///
/// Fast path: `Value::NativeFunction` はインタープリタを経由せず直接 DLL 関数を呼び出す。
/// Slow path: クロージャ・ユーザー定義関数などは `call_value_from_compiled` に委譲する。`ffi` は外部言語の関数の戻り値を照合する情報。
#[inline(always)]
fn call_fn_masked(fn_h: i64, args_ptr: *const i64, n_args: i32, mut_mask: u32, ffi: Option<&str>, fresh: u32) -> i64 {
    let (has_err, fn_val, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(fn_h), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    call_value_masked(fn_val, interp_ptr, args_ptr, n_args, mut_mask, ffi, fresh)
}

/// [`call_fn_masked`] の、関数の値と走らせているインタープリターを受け取る版（先に積まれたエラーが無いことは呼ぶ側が確かめる）。
#[inline(always)]
pub(super) fn call_value_masked(
    fn_val: Value,
    interp_ptr: *mut crate::interpreter::Interpreter,
    args_ptr: *const i64,
    n_args: i32,
    mut_mask: u32,
    ffi: Option<&str>,
    fresh: u32,
) -> i64 {
    use std::sync::atomic::Ordering;

    if !let_args_allowed(&fn_val, interp_ptr, args_ptr, n_args, mut_mask) {
        return TL_NONE;
    }

    // コンパイル済みモジュールの関数の値（モジュールの大域から読んだもの）は、その入口を呼ぶ（2-12）。
    // ⚠ 以前は本体を VM で走らせていた（1 回 約 190 ns）。個数が合わない呼び出し（既定値）は今までどおり宣言どおりに束縛する。
    let fn_val = match &fn_val {
        Value::Function(f) => match f.native.get() {
            Some(r) if n_args as usize == r.n_params => Value::NativeFunction(r.clone()),
            _ => fn_val,
        },
        _ => fn_val,
    };

    // コンパイル済みの入れ子の関数の値（full_compile_plan.md 5-5）: 引数のハンドルをそのまま渡す
    if let Value::Function(f) = &fn_val {
        if let Some(c) = f.closure.as_ref().filter(|c| {
            c.rust.is_none() && !interp_ptr.is_null() && f.params.len() == n_args as usize && !f.params.iter().any(|p| p.variadic) && fresh == 0 && !crate::interpreter::functions::has_cast_methods()
        }) {
            let args: &[i64] = if n_args == 0 { &[] } else { unsafe { std::slice::from_raw_parts(args_ptr, n_args as usize) } };
            return match unsafe { &mut *interp_ptr }.call_closure_handles(f.rc(), c, args, mut_mask) {
                Ok(v) => push_handle(v),
                Err(e) => {
                    with_state(|s| s.borrow_mut().error.set(e));
                    TL_NONE
                }
            };
        }
    }

    // ── 統一 typed ABI 最速パス（ネイティブ→C DLL） ─────────────────────────
    // 本体は下の `try_typed_fast_call`（#83 で切り出した）。`None` ＝ この経路に載らない
    // ので、そのままハンドル経路へ落ちる。
    if let Some(h) = try_typed_fast_call(&fn_val, args_ptr, n_args) {
        return h;
    }

    // Fast path: NativeFunction (native DLL).
    // Arg handles are already live in the arena — pass them straight through.
    // ⚠ `.arc` の関数で個数が合わない（既定値を省いた）呼び出しと、束縛で値を変えうる引数（`__cast__`・利用者の `new_type`・
    //   open_bugs.md #44）は、下の低速パスで宣言どおりに束縛する（1-11）。
    //   生成した `_tl` は渡された個数を見ずに仮引数の数だけ読むので、ここで素通しすると引数の配列の外を読む。
    if let Value::NativeFunction(ref fn_ref) = fn_val {
        if !interp_ptr.is_null() && (fn_ref.globals.is_none() || (n_args as usize == fn_ref.n_params && !may_convert_args(args_ptr, n_args))) {
            let is_outermost = enter_native_call(interp_ptr);

            // DLL: use cached_fn_ptr; resolve on first call.
            let cached = fn_ref.cached_fn_ptr.load(Ordering::Relaxed);
            let fn_ptr = if cached != 0 {
                cached
            } else {
                let sym_name = format!("{}_tl", crate::partial_compiler::llvm_codegen::dll_symbol(&fn_ref.fn_name));
                let interp = unsafe { &*interp_ptr };
                match interp.native_libs.get(&fn_ref.lib_path) {
                    Some(lib) => {
                        match unsafe { lib.symbol::<unsafe extern "C-unwind" fn(*const i64, i32) -> i64>(&sym_name) } {
                            Ok(f) => {
                                let fp = f as usize;
                                fn_ref.cached_fn_ptr.store(fp, Ordering::Relaxed);
                                fp
                            }
                            Err(e) => {
                                with_state(|s| s.borrow_mut().error.set(fn_ref.missing_symbol_error(&e)));
                                abort_native_call(is_outermost);
                                return TL_NONE;
                            }
                        }
                    }
                    None => {
                        with_state(|s| s.borrow_mut().error.set(format!(
                            "RuntimeError: native library not loaded: {}",
                            fn_ref.lib_path.display()
                        )));
                        abort_native_call(is_outermost);
                        return TL_NONE;
                    }
                }
            };
            // `let` 仮引数へ渡す `mut` の値は `copy_value` で複製してから渡す（6-2・D-8）。⚠ 以前はハンドルを素通しし、`let` で受けた値が呼び出し元の後の変更で変わりえた（1-5 と同じ形）。
            let mut owned: Vec<i64> = (0..n_args as usize).map(|i| unsafe { *args_ptr.add(i) }).collect();
            // 複製を作る前のアリーナの長さ（1-15）。呼び出しの後でここまで巻き戻し、複製を呼び出しごとに捨てる。
            let mut copied_from: Option<u64> = None;
            for (i, h) in owned.iter_mut().enumerate() {
                if arg_is_mut(mut_mask, i)
                    && !fn_ref.param_mutabilities.get(i).copied().unwrap_or(true)
                    && fn_ref.ptr_params.get(i).copied().unwrap_or(crate::interpreter::PtrParam::None)
                        == crate::interpreter::PtrParam::None
                {
                    copied_from.get_or_insert_with(|| with_state(|s| s.borrow().arena.len() as u64));
                    match unsafe { &mut *interp_ptr }.copy_value(clone_value_at(*h)) {
                        Ok(v) => *h = push_handle(v),
                        Err(e) => {
                            with_state(|s| s.borrow_mut().error.set(e));
                            abort_native_call(is_outermost);
                            return TL_NONE;
                        }
                    }
                }
            }
            // コンパイル済みモジュールの関数はそのモジュールの大域で走る（1-7）
            let prev = unsafe { &mut *interp_ptr }.enter_native_globals(fn_ref.globals);
            // SAFETY: `fn_ptr` は `fn_ref` の `_tl`（[`TlEntry`]）
            let result_h = unsafe { call_tl_entry(fn_ptr, owned.as_ptr(), n_args, None) };
            unsafe { &mut *interp_ptr }.leave_native_globals(prev);

            if with_state(|s| s.borrow().error.is_some()) {
                abort_native_call(is_outermost);
                return TL_NONE;
            }
            // 状態が例外なのにエラーが積まれていない（生成コードの誤り）。フラグの値を値として返さない
            if result_h == TL_EXCEPTION {
                with_state(|s| s.borrow_mut().error.set("NativeError: a compiled function reported an exception but none is pending".to_string()));
                abort_native_call(is_outermost);
                return TL_NONE;
            }
            // 複製を呼び出しごとに捨てる（1-15）。いちばん外の呼び出しなら下の `exit_native_call` が全部片づける
            let result_h = match copied_from {
                Some(saved) if !is_outermost => ar_arena_compact(result_h, saved),
                _ => result_h,
            };
            let result_val = exit_native_call(result_h, is_outermost);
            return push_handle(result_val);
        }
    }

    // Slow path: HV functions, closures, overloaded fns, etc.
    let args: Vec<(Option<String>, Value, bool)> = (0..n_args as usize)
        .map(|i| (None, arg_value(args_ptr, i, fresh), arg_is_mut(mut_mask, i)))
        .collect();
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set(
            "NativeError: interpreter not set for call_fn".to_string()
        ));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    call_value_checked(interp, fn_val, args, ffi).map_or_else(
        |e| {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        },
        push_handle,
    )
}

/// 関数の値 `fn_val` を呼ぶ前に、`let` の値の引数（`mut_mask` のビットが 0）が `mut` の仮引数へ渡らないことを確かめる（VM の呼び出しの命令と
/// 同じ `Interpreter::check_let_args`・open_bugs.md の #47）。渡るなら `TypeError` を積んで偽。
#[inline(always)]
fn let_args_allowed(fn_val: &Value, interp_ptr: *mut crate::interpreter::Interpreter, args_ptr: *const i64, n_args: i32, mut_mask: u32) -> bool {
    // 検査の要らない呼び先（ほとんど）は、引数を写さずに抜ける
    if mut_mask == u32::MAX || crate::interpreter::functions::takes_only_let(fn_val) {
        return true;
    }
    let_args_allowed_slow(fn_val, interp_ptr, args_ptr, n_args, mut_mask)
}

#[inline(never)]
fn let_args_allowed_slow(fn_val: &Value, interp_ptr: *mut crate::interpreter::Interpreter, args_ptr: *const i64, n_args: i32, mut_mask: u32) -> bool {
    if interp_ptr.is_null() {
        set_native_error("NativeError: interpreter not set for call_fn".to_string());
        return false;
    }
    let evaled: Vec<(Option<String>, Value, bool)> = (0..n_args as usize)
        // SAFETY: 生成コードは `n_args` 個のハンドルの配列を渡す
        .map(|i| (None, clone_value_at(unsafe { *args_ptr.add(i) }), arg_is_mut(mut_mask, i)))
        .collect();
    // SAFETY: 呼び出しの間、インタープリターは生きている
    match unsafe { &*interp_ptr }.check_let_args(fn_val, &evaled) {
        Ok(()) => true,
        Err(e) => {
            set_native_error(e);
            false
        }
    }
}

/// `fn_typed_ptr`（speed_plan.md 2-12）: 関数の値の typed 変種のポインタ。形が違う・コンパイル済みでない・エラーが積まれているなら 0。
pub(super) extern "C-unwind" fn ar_fn_typed_ptr(fn_h: i64, shape: i64) -> usize {
    with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return 0;
        }
        // `mut` の仮引数を持つ関数は、`let` の値が渡らないかを確かめる経路（`call_fn_let`）で呼ぶ
        let takes_mut = |f: &Value| match f {
            Value::Function(f) => f.params.iter().any(|p| p.mutable),
            Value::NativeFunction(r) => r.param_mutabilities.contains(&true),
            _ => false,
        };
        st.arena.get(fn_h as usize).filter(|f| !takes_mut(f)).map_or(0, |f| typed_entry(f, shape))
    })
}

/// 関数の値 `f` の、形 `shape` の typed 変種のポインタ。形が違う・コンパイル済みでないなら 0。
pub(super) fn typed_entry(f: &Value, shape: i64) -> usize {
    use crate::interpreter::value::AbiTy;
    let r = match f {
        Value::Function(f) => match f.native.get() {
            Some(r) => r,
            None => return 0,
        },
        // `.arc` の関数だけ（C / C++ の関数は例外の伝え方が違う）
        Value::NativeFunction(r) if r.globals.is_some() => r,
        _ => return 0,
    };
    let Some(sig) = &r.typed_sig else { return 0 };
    let code = |t: &AbiTy| match t {
        AbiTy::I64 => 1,
        AbiTy::F64 => 2,
        _ => 3,
    };
    let mut rest = shape;
    for t in std::iter::once(&sig.ret).chain(&sig.params) {
        if rest & 3 != code(t) {
            return 0;
        }
        rest >>= 2;
    }
    if rest != 0 {
        return 0;
    }
    r.typed_fn_ptr.load(std::sync::atomic::Ordering::Relaxed)
}

/// `typed_error`（speed_plan.md 2-12）: typed 変種の例外を積む（既にエラーがあれば上書きしない）。
/// 例外の名前が組み込みの例外なら、その型記述子と文面で積む（object_memory_plan.md 3-20 の ⅰ）。typed 変種が書くのは組み込みの例外だけ
/// （`emit_typed_raise` の `SIMPLE`・数学の組み込み関数の定義域・cpp の中継の `OverflowError`）。
/// ⚠ 文面は写す。`ErrSlot` の文字列は呼ばれた側の DLL の定数で、積んだエラーはその DLL より長く生きうる（インタープリターへ渡すのは
///   入口へ戻ってから）。エラーの経路なので写す費用は問わない。
/// ⚠ 組み込みの例外でない名前（空・知らない名前）は、以前と同じ `"<型>: <文>"` の文字列で積む（空の名前は `RuntimeError`）。
pub(super) extern "C-unwind" fn ar_typed_error(err: *const ErrSlot) {
    // SAFETY: 生成コードのスタックの `ErrSlot`（文字列は DLL の定数）。
    let slot = unsafe { &*err };
    // 箇所を持つエラー（typed 変種の送出・演算のエラー）は、例外にして枠ごと積む（object_memory_plan.md 4-2 の ⅱ）
    if slot.n_sites != 0 {
        if let crate::interpreter::native_api::TypedAbiError::Raised(raised) = slot.into_typed_error() {
            crate::interpreter::native_api::set_thrown_error(raised);
            return;
        }
    }
    let builtin = slot.type_name().filter(|n| {
        crate::type_check::names::BUILTIN_EXCEPTIONS.iter().any(|(b, _)| b == n)
    });
    let Some(name) = builtin else {
        set_argument_error(slot.to_error_string());
        return;
    };
    let text = slot.message();
    crate::interpreter::native_api::set_builtin_error(&name, text.into());
}

/// 名前によるメソッド呼び出し（`call_method_ic`・11-3・D-12）。箇所ごとのセルと FFI の検査の情報も受け取る。
///
/// `mut_mask` は bit 0 = レシーバが `mut` の値か、bit i+1 = 引数 i が `mut` の値か（VM の `arg_is_mutable` と同じ規則で
/// 生成コードが決める・native_object_access_plan.md 1-5・D-8）。`mut` の値を `let self` で受けるならレシーバを `deep_copy_value`、`let` 仮引数で
/// 受けるなら引数を `copy_value`（`__copy__` があればそれ）で複製してから呼ぶ（VM の `try_fast_bind` と同じ）。
/// VM の `CallMethodLocal` と同じく、名前は `&str` のまま振り分けへ渡し（検査はセルが空のときだけ・8-2 の `site_name`）、
/// 組み込み型のレシーバは `vm_method_call_other` と同じ手順（外部言語なら戻り値を宣言型と照合）で呼ぶ。
/// セルの値は「名前を検査した」フラグ（1）だけ。
pub(super) extern "C-unwind" fn ar_call_method_ic(
    cell: *mut u64,
    obj_h: i64,
    name_ptr: *const u8,
    name_len: i32,
    args_ptr: *const i64,
    n_args: i32,
    mut_mask: u32,
    info_ptr: *const u8,
    info_len: i32,
) -> i64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    let fresh = take_fresh_mask();
    let Some(name) = site_name(name_ptr, name_len, cell, "method name") else { return TL_NONE };
    if !cell.is_null() {
        // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（8 バイト境界）で、`AtomicU64` と同じレイアウト。
        unsafe { &*(cell as *const AtomicU64) }.store(1, Ordering::Relaxed);
    }
    let info = if info_ptr.is_null() {
        None
    } else {
        let Some(info) = native_str(info_ptr, info_len, "call info") else { return TL_NONE };
        Some(info)
    };
    call_method_common(obj_h, name, args_ptr, n_args, mut_mask, info, fresh)
}

/// `call_method_fast`（speed_plan.md 2-4）: 番号で呼ぶ組み込みの値のメソッド。結果が決まる形は `method_fast_borrowed`（`append` は
/// `method_fast`）がその場で計算し、ほか（エラー・静的な型と違うレシーバ・珍しい引数）は `call_method_ic` と同じ経路へ渡す。
pub(super) extern "C-unwind" fn ar_call_method_fast(code: i32, obj_h: i64, args_ptr: *const i64, n_args: i32, mut_mask: u32) -> i64 {
    use crate::interpreter::FastMethod;
    if let Some(h) = method_fast_in_arena::<false>(code, obj_h, args_ptr, n_args, 0) {
        return h;
    }
    let Some(id) = FastMethod::from_code(code) else {
        set_native_error(format!("NativeError: unknown method number {code}"));
        return TL_NONE;
    };
    let (obj, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.clone_value(obj_h), st.interp_ptr)
    });
    // `append`（レシーバが静的にはリストと分からないとき）。⚠ 引数の値を取り出すが、ここで写した値なのでスロットは変わらない
    if id == FastMethod::Append && n_args == 1 && !interp_ptr.is_null() {
        let interp = unsafe { &*interp_ptr };
        if let Some(v) = interp.method_fast(id, &obj, &mut [clone_value_at(unsafe { *args_ptr })]) {
            return push_handle(v);
        }
    }
    drop(obj);
    call_method_common(obj_h, id.name(), args_ptr, n_args, mut_mask, None, 0)
}

/// `call_method_fast_lit`（speed_plan.md 2-29）: `call_method_fast` の、文字列のリテラルの引数（`lit_mask` の位）を [`ArStrLit`] のポインタで受ける版。
/// リテラルはこのスレッドの定数表（`make_str_ic` と同じ表）から借りる。決まらないとき（その箇所を初めて通る・別のスレッド・結果が
/// 決まらない形）は、リテラルを `make_str_ic` と同じく作ってハンドルにし、`call_method_fast` へ渡す（同じ値・同じエラー）。
pub(super) extern "C-unwind" fn ar_call_method_fast_lit(
    code: i32,
    obj_h: i64,
    args_ptr: *const i64,
    n_args: i32,
    mut_mask: u32,
    lit_mask: u32,
) -> i64 {
    if let Some(h) = method_fast_in_arena::<true>(code, obj_h, args_ptr, n_args, lit_mask) {
        return h;
    }
    // 生成コードはリテラルの引数を 2 つまでの呼び出しにしか使わない（`gen_fast_method_lit`）
    if !(0..=2).contains(&n_args) {
        set_native_error(format!("NativeError: {n_args} argument(s) with string literals"));
        return TL_NONE;
    }
    let mut handles = [TL_NONE; 2];
    for (i, h) in handles.iter_mut().enumerate().take(n_args as usize) {
        let raw = unsafe { *args_ptr.add(i) };
        *h = if lit_mask & (1 << i) == 0 {
            raw
        } else {
            let lit = raw as *mut ArStrLit;
            // SAFETY: 位の立った引数は生成コードが置いた `ArStrLit` の大域のポインタ
            unsafe { ar_make_str_ic(std::ptr::addr_of_mut!((*lit).cell), (*lit).ptr, (*lit).len as i32) }
        };
    }
    ar_call_method_fast(code, obj_h, handles.as_ptr(), n_args, mut_mask)
}

/// `call_method_fast` / `call_method_fast_lit` の高速パス（speed_plan.md 2-29）: `append` 以外は、レシーバと引数をアリーナから**借りたまま**計算し、結果を同じ借用の
/// 中で積む（写さず・捨てず・状態を借りるのは 1 回）。`lit_mask` の位の引数は [`ArStrLit`] のポインタで、文字列はこのスレッドの定数表
/// から借りる（表にまだ無ければ決めない）。`Some` は決まった結果の持ち手（先にエラーが積まれていれば `TL_NONE`）、`None` は呼ぶ側の
/// 低速パスへ。
/// ⚠ 入口ごとに別の実体にする（`LIT`）。1 つの関数を 2 つの入口が共有すると、借用の中の閉包が展開されずに呼び出しになり、
///   リテラルを持たない `append` / `pop` が 24 → 35 ns になった。`LIT` が偽なら `lit_mask` の確かめも消える。
#[inline(always)]
fn method_fast_in_arena<const LIT: bool>(code: i32, obj_h: i64, args_ptr: *const i64, n_args: i32, lit_mask: u32) -> Option<i64> {
    use crate::interpreter::FastMethod;
    with_state(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_some() {
            return Some(TL_NONE);
        }
        let id = FastMethod::from_code(code)?;
        if id == FastMethod::Append || !(0..=2).contains(&n_args) {
            return None;
        }
        let r = {
            let st = &*st;
            let arg = |i: usize| arena_arg(st, unsafe { *args_ptr.add(i) }, LIT && lit_mask & (1 << i) != 0);
            let obj = arena_arg(st, obj_h, false)?;
            match n_args {
                0 => crate::interpreter::method_fast_borrowed(id, obj, &[]),
                1 => crate::interpreter::method_fast_borrowed(id, obj, &[arg(0)?]),
                _ => crate::interpreter::method_fast_borrowed(id, obj, &[arg(0)?, arg(1)?]),
            }
        };
        // 決まった持ち手の値（`None`・真偽値・小さい整数）は、結果を**写す前に**見て、写さずに返す。⚠ 値を変数へ移してから見ると、
        // 返ったばかりの値を 16 バイトずつ写し直し、書いた直後の値を待つ（`set.add` の 2〜3 割・2-27 と同じ形）。タグと中身の
        // 読みは待たない
        if let Some(h) = fixed_handle(r.as_ref()?) {
            // 持ち物の無い値なので、捨てる処理（`drop_in_place` の呼び出し）は要らない
            std::mem::forget(r);
            return Some(h);
        }
        let v = r?;
        let h = st.arena.len() as i64;
        st.arena.push(v);
        Some(h)
    })
}

/// [`method_fast_in_arena`] のレシーバ・引数 1 つ。`lit` ならハンドルではなく [`ArStrLit`] のポインタで、文字列をこのスレッドの定数表から
/// 借りる（表にまだ無ければ `None`）。アリーナの 0〜2 は `None`・`True`・`False` そのもの（mod.rs の「Integer handle cache」）。
/// 負の数（反復子）・アリーナの外の持ち手は `None`（呼ぶ側の低速パスが扱う）。
#[inline(always)]
fn arena_arg(st: &NativeCallState, raw: i64, lit: bool) -> Option<&Value> {
    if !lit {
        return usize::try_from(raw).ok().and_then(|i| st.arena.get(i));
    }
    // SAFETY: 位の立った引数は生成コードが置いた `ArStrLit` の大域のポインタ
    let cell = unsafe { std::ptr::addr_of_mut!((*(raw as *mut ArStrLit)).cell) };
    st.str_consts.get(site_index(cell))?.as_ref()
}

/// `list_push`（speed_plan.md 2-4）: `xs.append(v)`。レシーバが `list` でなければ（静的な型と違う値）名前の入口へ渡す。
/// 値の複製は VM と同じ（`copy_for_store`）。作りたてのスロット（`fresh`）の値は取り出すので、誰とも共有していなければ写さない。
/// `fresh`: 0 = ふつうの値、1 = 作りたての値（スロットから取り出す）、2 = 生成の式の結果（作りたてで、入れ子の値まで共有していなければ
/// 格納の走査を省く・3-1 の ⅳ の ①。前の exe は 1 と同じに扱う）。
pub(super) extern "C-unwind" fn ar_list_push(list_h: i64, item_h: i64, fresh: i32) {
    let (has_err, list, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        let list = match st.arena.get(list_h as usize) {
            Some(Value::List(rc)) => Some(rc.clone()),
            _ => None,
        };
        (st.error.is_some(), list, st.interp_ptr)
    });
    if has_err { return; }
    match list {
        Some(items) if !interp_ptr.is_null() => push_item_into(&items, item_h, fresh, interp_ptr),
        _ => {
            let fresh = if fresh != 0 { 0b10 } else { 0 };
            call_method_common(list_h, "append", &item_h, 1, u32::MAX, None, fresh);
        }
    }
}

/// [`ar_list_push`] の本体: 値のハンドル `item_h` を、VM と同じ複製（`copy_for_store`）でリスト `items` の末尾へ入れる。
/// `fresh` は `list_push` と同じ（0 / 1 / 2）。`interp_ptr` は空でないこと。
fn push_item_into(items: &crate::interpreter::value::ListRef, item_h: i64, fresh: i32, interp_ptr: *mut crate::interpreter::Interpreter) {
    let item = arg_value(&item_h, 0, if fresh != 0 { 0b10 } else { 0 });
    push_value_into(items, item, fresh == 2, interp_ptr);
}

/// [`push_item_into`] の値を受け取った後: `built`（生成の結果）で入れ子まで共有していなければ写さずに、ほかは VM と同じ複製
/// （`copy_for_store`）で入れる。`interp_ptr` は空でないこと。
fn push_value_into(
    items: &crate::interpreter::value::ListRef,
    item: Value,
    built: bool,
    interp_ptr: *mut crate::interpreter::Interpreter,
) {
    let copied = if built && crate::interpreter::Interpreter::is_fresh_construct_unshared(&item) {
        crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Store, &item, true);
        item
    } else {
        unsafe { &*interp_ptr }.copy_for_store(item)
    };
    items.borrow_mut().push(copied);
}

/// 生成コードが渡すスロットのポインタ（`slot`・空でない）が持つ `list` の参照を足したコピー（`Value::List`）。
///
/// # Safety
/// `slot` は、表で確かめたスロットを持つクラスのインスタンスの、初期化済みの `list` のスロットのポインタ（[`crate::interpreter::value::SlotKind::List`]）で、
/// インスタンスは呼び出しの間生きていること（レシーバのハンドルがアリーナにある）。
unsafe fn list_at(slot: *const u8) -> crate::interpreter::value::ListRef {
    // SAFETY: 呼ぶ側の約束
    unsafe { (*(slot as *const crate::interpreter::value::ListRef)).clone() }
}

/// `list_push_at`（object_memory_plan.md 3-1 の ⅴ の ①）: `<obj>.<f>.append(v)`（`f` はスロットを持つクラスの `list` のスロット）。`slot` が空でなければ
/// スロットのポインタで、リストをアリーナに積まずに入れる（値の扱いは `list_push` と同じ）。空なら `list_h`（生成コードが今までの読み出しで得た
/// `<obj>.<f>` のハンドル）で `list_push` と同じ。⚠ コピーの `__copy__` が利用者のコードを動かしうるので、スロットのリストは参照を足して持つ
/// （その間にスロットが書き換えられても、入れる先は読んだときのリスト）。
pub(super) extern "C-unwind" fn ar_list_push_at(slot: *const u8, list_h: i64, item_h: i64, fresh: i32) {
    if slot.is_null() {
        return ar_list_push(list_h, item_h, fresh);
    }
    let (has_err, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err { return; }
    // SAFETY: 生成コードは表で確かめたブロックの、初期化のフラグが立った `list` のスロットだけを渡す
    let items = unsafe { list_at(slot) };
    if interp_ptr.is_null() {
        let lh = push_handle(Value::List(items));
        let fresh = if fresh != 0 { 0b10 } else { 0 };
        call_method_common(lh, "append", &item_h, 1, u32::MAX, None, fresh);
        return;
    }
    push_item_into(&items, item_h, fresh, interp_ptr);
}

/// `list_push_owned`（object_memory_plan.md 3-10 の ⅴ）: `xs.append(C(..))` / `x.f.append(C(..))`（`xs` は `list[C]`）で、生成コードがアリーナに
/// 積まずに作ったインスタンスの持っているポインタ `p` の参照を受け取って入れる（参照カウントは変えない・生成コードは以後 `p` を持たない）。
/// 値の扱いは `list_push` / `list_push_at` に生成の結果（2）を渡したときと同じ。`slot` が空でなければスロットのポインタ（`list_push_at`）、空なら `list_h`（`list_push`）。
/// エラーが積まれていれば何もせずに参照を放す。
/// `copy_for_store`（object_memory_plan.md 3-10 の ⅺ）: インスタンスのポインタ `p`（生きているオブジェクト・参照は受け取らない）の値を、VM のフィールドへの
/// 格納と同じ規則でコピー（`Interpreter::store_copy`・変数の値は誰かが持つので写す）、コピーの持っているポインタを返す。インタープリターの状態は
/// 使わない。エラーが積まれていれば何もせずに空（生成コードは従来の経路へ回り、そこで何もしない）。
pub(super) extern "C-unwind" fn ar_copy_for_store(p: *mut u64) -> *mut u64 {
    use crate::interpreter::value::owned_addr::{self, HeapKind};
    if p.is_null() || with_state(|s| s.borrow().error.is_some()) {
        return std::ptr::null_mut();
    }
    // SAFETY: 生成コードは生きているインスタンスのポインタだけを渡す。値は参照を 1 つ足して作る
    let Some(v) = (unsafe { owned_addr::to_value(p, HeapKind::Instance) }) else {
        unreachable!("an instance address always becomes a value")
    };
    match crate::interpreter::Interpreter::store_copy(v) {
        crate::interpreter::Value::Instance(r) => r.into_block(),
        other => unreachable!("a copy of an instance is an instance: {other:?}"),
    }
}

/// `copy_num_list`（object_memory_plan.md 3-14 の ⅲ）: 生成の引数の、ポインタで持つ数の `list` のローカルのブロックのポインタ `p`（生きているオブジェクト・参照は受け取らない）
/// のコピーを作り、持っているポインタを返す。合成した `__init__` がその引数を `list` のスロットへ格納するときの値と同じ: 名前の値は誰かが持つので、束縛
/// （`let` の仮引数へ `mut` の値）か格納（共有している値）のどちらかが写す（`Interpreter::store_auto_init`）。数の配列は `__copy__` も凍ったフラグも
/// 持たないので、コピーは `deep_copy_unfrozen`（`copy_value_uncounted` の既定の経路）と同じ。インタープリターの状態は使わない。エラーが積まれていれば
/// 何もせずに空（生成コードは従来の経路へ回り、そこで何もしない）。写しきれなければ（メモリ不足）同じ文面のエラーを積んで空。
pub(super) extern "C-unwind" fn ar_copy_num_list(p: *mut u64) -> *mut u64 {
    use crate::interpreter::value::owned_addr::{self, HeapKind};
    if p.is_null() || with_state(|s| s.borrow().error.is_some()) {
        return std::ptr::null_mut();
    }
    // SAFETY: 生成コードは生きている数の `list` のブロックのポインタだけを渡す。値は参照を 1 つ足して作る
    let Some(v) = (unsafe { owned_addr::to_value(p, HeapKind::List) }) else {
        unreachable!("a list address always becomes a value")
    };
    let copied = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| crate::interpreter::Interpreter::deep_copy_unfrozen(v)));
    match copied {
        Ok(crate::interpreter::Value::List(r)) => r.into_block(),
        Ok(other) => unreachable!("a copy of a list is a list: {other:?}"),
        Err(_) => {
            with_state(|s| s.borrow_mut().error.set("MemoryError: insufficient memory for copy".to_string()));
            std::ptr::null_mut()
        }
    }
}

/// `alloc_list`（object_memory_plan.md 3-11）: 配列の種類 `elem`（`ListElemKind` の番号）の空の `list` を、要素 `cap` 個分の領域を先に取って作り、
/// 持っているポインタ（参照を 1 つ持つ）を返す。インタープリターの状態は使わない。エラーが積まれていれば何もせずに空。
pub(super) extern "C-unwind" fn ar_alloc_list(elem: i32, cap: i64) -> *mut u64 {
    if with_state(|s| s.borrow().error.is_some()) {
        return std::ptr::null_mut();
    }
    let kind = u8::try_from(elem).map_or(crate::ast::ListElemKind::Val, crate::ast::ListElemKind::from_u8);
    let data = crate::interpreter::value::ListData::with_kind(kind, usize::try_from(cap).unwrap_or(0));
    crate::interpreter::value::ListRef::from_data(data).into_block()
}

/// 実行時の表の `list_desc`（object_memory_plan.md 3-23 の ⅴ）: 組み込みの `list` の型記述子のポインタ（`SharedColl::from_data` がブロックのバイト 8〜15 へ書くもの）。
/// 生成コードの `ar_init_runtime` が 1 度だけ呼ぶ。インタープリターの状態は使わない。
pub(super) extern "C-unwind" fn ar_list_desc() -> usize {
    crate::interpreter::value::list_block::desc_addr()
}

/// 実行時の表の `copy_let_self`（object_memory_plan.md 3-24 の ⅱ）: インスタンスのポインタ `p`（生きているオブジェクト・参照は受け取らない）を `let self` のレシーバとして
/// コピー（`ar_deep_copy` と同じ `Interpreter::deep_copy_value`・共有しているオブジェクトは写さずに参照を 1 つ足す）、持っているポインタを返す。インタープリターの
/// 状態は使わない。エラーが積まれていれば何もせずに空（生成コードは今までの `CB_BORROW_OR_COPY` へ回る）。
pub(super) extern "C-unwind" fn ar_copy_let_self(p: *mut u64) -> *mut u64 {
    use crate::interpreter::value::owned_addr::{self, HeapKind};
    if p.is_null() || with_state(|s| s.borrow().error.is_some()) {
        return std::ptr::null_mut();
    }
    // SAFETY: 生成コードは表で確かめた生きているインスタンスのポインタだけを渡す。値は参照を 1 つ足して作る
    let Some(v) = (unsafe { owned_addr::to_value(p, HeapKind::Instance) }) else {
        unreachable!("an instance address always becomes a value")
    };
    crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::LetSelf, &v, false);
    match crate::interpreter::Interpreter::deep_copy_value(v) {
        crate::interpreter::Value::Instance(r) => r.into_block(),
        other => unreachable!("a copy of an instance is an instance: {other:?}"),
    }
}

/// 実行時の表の `list_push_text`（object_memory_plan.md 3-24 の ⅹⅳ）: ポインタで持つ `list[str]` のローカルの領域 `slot`（ブロックのポインタを 8 バイトで持つ）へ、`str` の
/// 領域 `text` の文字列を足す（`text` は空にする・参照は `list` へ移る）。足したら（エラーが積まれていて捨てたときも）真。`list` を
/// 書けない（借用中）・値の配列でないなら何もせずに偽（`text` はそのまま・生成コードは今までの `CB_PUSH_TEXT` へ回る）。インタープリターの
/// 状態はエラーのフラグだけを見る。
pub(super) extern "C-unwind" fn ar_list_push_text(slot: *const u8, text: *mut u8) -> i32 {
    type StrSlot = Option<crate::shared_text::SharedText>;
    if with_state(|s| s.borrow().error.is_some()) {
        // SAFETY: 生成コードの `str` の領域。エラーが積まれていれば今までの `CB_PUSH_TEXT` と同じく捨てる
        drop(unsafe { std::ptr::replace(text.cast::<StrSlot>(), None) });
        return 1;
    }
    // SAFETY: 生成コードはブロックのポインタが空でない領域だけを渡す（`ListRef` はブロックのポインタ 8 バイト）
    let items = unsafe { &*(slot as *const crate::interpreter::value::ListRef) };
    let Ok(mut w) = items.try_borrow_mut() else { return 0 };
    // SAFETY: 上と同じ `str` の領域
    let Some(t) = (unsafe { std::ptr::replace(text.cast::<StrSlot>(), None) }) else { return 1 };
    match w.try_push(Value::Str(t)) {
        Ok(()) => 1,
        Err(Value::Str(t)) => {
            // SAFETY: 上と同じ（取り出した値を戻す）
            unsafe { std::ptr::write(text.cast::<StrSlot>(), Some(t)) };
            0
        }
        Err(other) => unreachable!("a string pushed back as {other:?}"),
    }
}

/// 実行時の表の `list_len`（object_memory_plan.md 3-24 の ⅹⅳ）: ポインタで持つ `list` の領域 `slot` の長さ。領域が空・`list` を読めない（書くために
/// 借りられている）なら -1（生成コードは今までの `CB_LEN` へ回る）。インタープリターの状態は使わない。
pub(super) extern "C-unwind" fn ar_list_len(slot: *const u8) -> i64 {
    if slot.is_null() {
        return -1;
    }
    // SAFETY: 生成コードはブロックのポインタを持つ領域だけを渡す（`ListRef` はブロックのポインタ 8 バイト）
    let items = unsafe { &*(slot as *const crate::interpreter::value::ListRef) };
    items.try_borrow().map_or(-1, |r| r.len() as i64)
}

/// 実行時の表の `set_add_num_at`（object_memory_plan.md 3-24 の ⅹⅴ）: `set[int]` の名前のブロックの借りたポインタを持つ領域 `slot`（`dict_inline.rs` の `%_dpN`）
/// の `set` へ整数 `n` を足す（`set_add_borrowed`・`set_add_num` と同じ経路）。足したら（エラーが積まれていて何もしないときも）真。
/// 領域が空・決まらないなら偽（生成コードは今までの `CB_SET_ADD_NUM` へ回る）。インタープリターの状態はエラーのフラグだけを見る。
pub(super) extern "C-unwind" fn ar_set_add_num_at(slot: *const u8, n: i64) -> i32 {
    if with_state(|s| s.borrow().error.is_some()) {
        return 1;
    }
    // SAFETY: 領域は生成コードの `ptr` 8 バイト（ブロックの借りたポインタか空）
    if unsafe { *(slot as *const *const u8) }.is_null() {
        return 0;
    }
    // SAFETY: 空でない領域は、名前のハンドルが生かしている `set` のブロックのポインタ（`SetRef` はブロックのポインタ 8 バイト）
    let items = unsafe { &*(slot as *const crate::interpreter::SetRef) };
    i32::from(crate::interpreter::set_add_borrowed(items, &Value::Int(n)))
}

/// 実行時の表の `set_add_text_at`（object_memory_plan.md 3-24 の ⅹⅴ）: 上の領域の `set[str]` へ、`str` の領域 `text` の文字列を足す（`text` は空にする）。
/// 足したら（エラーが積まれていて捨てたときも）真。領域が空・決まらないなら偽（`text` はそのまま・生成コードは今までの `CB_PUSH_TEXT` へ回る）。
pub(super) extern "C-unwind" fn ar_set_add_text_at(slot: *const u8, text: *mut u8) -> i32 {
    type StrSlot = Option<crate::shared_text::SharedText>;
    if with_state(|s| s.borrow().error.is_some()) {
        // SAFETY: 生成コードの `str` の領域。エラーが積まれていれば今までの `CB_PUSH_TEXT` と同じく捨てる
        drop(unsafe { std::ptr::replace(text.cast::<StrSlot>(), None) });
        return 1;
    }
    // SAFETY: 上の `ar_set_add_num_at` と同じ
    if unsafe { *(slot as *const *const u8) }.is_null() {
        return 0;
    }
    // SAFETY: 上と同じ
    let items = unsafe { &*(slot as *const crate::interpreter::SetRef) };
    // SAFETY: 上と同じ `str` の領域
    let Some(t) = (unsafe { std::ptr::replace(text.cast::<StrSlot>(), None) }) else { return 1 };
    let v = Value::Str(t);
    if crate::interpreter::set_add_borrowed(items, &v) {
        return 1;
    }
    let Value::Str(t) = v else { unreachable!("the value made above is a string") };
    // SAFETY: 上と同じ（取り出した値を戻す）
    unsafe { std::ptr::write(text.cast::<StrSlot>(), Some(t)) };
    0
}

/// 生成コードが渡す生のキー（種類 0 = 整数 `a`・2 = UTF-8 の文字列のポインタ `a` と長さ `n`）の借りた形。ほかの種類は `None`。
/// 文字列は呼び出しの間だけ使う（生成コードの定数か、呼ぶ側が生かしている `str` の中身）。
fn raw_key<'a>(kind: i32, a: i64, n: i64) -> Option<crate::interpreter::KeyRef<'a>> {
    match kind {
        0 => Some(crate::interpreter::KeyRef::Int(a)),
        // SAFETY: 生成コードは `str` の中身（UTF-8）のポインタと長さだけを渡す（上の約束）
        2 => Some(crate::interpreter::KeyRef::Str(unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(a as *const u8, n as usize)) })),
        _ => None,
    }
}

/// 生のキーの値（足すときに使う）。
fn raw_key_value(kind: i32, a: i64, n: i64) -> Option<Value> {
    Some(match raw_key(kind, a, n)? {
        crate::interpreter::KeyRef::Int(i) => Value::Int(i),
        crate::interpreter::KeyRef::Str(s) => Value::str(s),
        crate::interpreter::KeyRef::Val(_) => unreachable!("raw_key makes only ints and strings"),
    })
}

/// 実行時の表の `alloc_coll`（object_memory_plan.md 3-27 の ⅴ）: 空の `dict`（`kind` 0・値の配列の種類 `elem`〔`ListElemKind` の番号〕で詰める）か
/// `set`（`kind` 1 は要素のキーのコピーを作っておく〔生成コードが `@_ar_set_find` で引く〕・2 は作らない〔足すたびにコピーを保つ手間を省く〕）を作り、
/// 持っているポインタ（参照を 1 つ持つ）を返す。インタープリターの状態はエラーのフラグだけを見る。エラーが積まれていれば何もせずに空。
pub(super) extern "C-unwind" fn ar_alloc_coll(kind: i32, elem: i32) -> *mut u64 {
    if with_state(|s| s.borrow().error.is_some()) {
        return std::ptr::null_mut();
    }
    match kind {
        0 => {
            let mut d = crate::interpreter::DictData::new("Any".to_string(), "Any".to_string());
            let elem = u8::try_from(elem).map_or(crate::ast::ListElemKind::Val, crate::ast::ListElemKind::from_u8);
            if elem != crate::ast::ListElemKind::Val {
                d.pack_values(elem);
            }
            crate::interpreter::DictRef::new(d).into_block()
        }
        1 | 2 => {
            let s = crate::interpreter::SetRef::new(crate::interpreter::SetData::default());
            if kind == 1 {
                s.borrow().ensure_keys();
            }
            s.into_block()
        }
        other => {
            set_native_error(format!("NativeError: unknown collection kind {other}"));
            std::ptr::null_mut()
        }
    }
}

/// 実行時の表の `dict_put_at`（object_memory_plan.md 3-27 の ⅴ）: ポインタで持つ `dict` の領域 `slot`（ブロックのポインタを 8 バイトで持つ）へ、生のキー
/// （[`raw_key`]）で数（`val_kind` 1 = 整数・2 = `float` のビット）を書く（無いキーは足す）。エラーが積まれていれば何もしない。
/// ⚠ ポインタで持つ `dict` はほかの誰も持たない（引数に渡さず、`for` で回らない）ので、領域が空（作る所でエラーが積まれたときだけ）・借用中は
///   起こらない。起これば黙って捨てずにエラーを積む。
pub(super) extern "C-unwind" fn ar_dict_put_at(slot: *const u8, key_kind: i32, a: i64, n: i64, val_kind: i32, bits: i64) {
    if with_state(|s| s.borrow().error.is_some()) {
        return;
    }
    // SAFETY: 領域は生成コードの `ptr` 8 バイト（ブロックの持っているポインタか空）
    if unsafe { *(slot as *const *const u8) }.is_null() {
        set_native_error("NativeError: the dict is missing".to_string());
        return;
    }
    // SAFETY: 空でない領域は、領域が生かしている `dict` のブロックのポインタ（`DictRef` はブロックのポインタ 8 バイト）
    let d = unsafe { &*(slot as *const crate::interpreter::DictRef) };
    let value = match val_kind {
        1 => Value::Int(bits),
        2 => Value::Float(f64::from_bits(bits as u64)),
        other => {
            set_native_error(format!("NativeError: unknown value kind {other}"));
            return;
        }
    };
    let Some(key) = raw_key_value(key_kind, a, n) else {
        set_native_error(format!("NativeError: unknown key kind {key_kind}"));
        return;
    };
    let Ok(mut data) = d.try_borrow_mut() else {
        set_native_error("NativeError: the dict is in use".to_string());
        return;
    };
    let r = crate::interpreter::Interpreter::dict_set_pure(&mut data, key, value);
    drop(data);
    if let Err(e) = r {
        set_native_error(e);
    }
}

/// 実行時の表の `coll_find_at`（object_memory_plan.md 3-27 の ⅴ）: ポインタで持つ `dict`（`set` が 0）/ `set`（1）の領域 `slot` で、生のキーを引く。
/// `dict` は位置（無ければ -1）、`set` は有れば 0・無ければ -1。領域が空・借用中・エラーが積まれている・ほかの種類のキーなら -2（生成コードは
/// 今までの経路へ回る）。インタープリターの状態はエラーのフラグだけを見る。
pub(super) extern "C-unwind" fn ar_coll_find_at(slot: *const u8, set: i32, key_kind: i32, a: i64, n: i64) -> i64 {
    if with_state(|s| s.borrow().error.is_some()) {
        return -2;
    }
    // SAFETY: 上の `ar_dict_put_at` と同じ
    if unsafe { *(slot as *const *const u8) }.is_null() {
        return -2;
    }
    let Some(key) = raw_key(key_kind, a, n) else { return -2 };
    if set != 0 {
        // SAFETY: 上と同じ（`SetRef` もブロックのポインタ 8 バイト）
        let s = unsafe { &*(slot as *const crate::interpreter::SetRef) };
        let Ok(items) = s.try_borrow() else { return -2 };
        return match crate::interpreter::ops::item_fast::set_any_equal(&items, key) {
            Some(true) => 0,
            Some(false) => -1,
            None => -2,
        };
    }
    // SAFETY: 上と同じ
    let d = unsafe { &*(slot as *const crate::interpreter::DictRef) };
    let Ok(d) = d.try_borrow() else { return -2 };
    match d.find_simple(key) {
        Some(Some(i)) => i as i64,
        Some(None) => -1,
        None => -2,
    }
}

/// 実行時の表の `coll_len_at`（object_memory_plan.md 3-27 の ⅴ）: ポインタで持つ `dict` / `set` の領域 `slot` の要素の数（生成コードが表から読めない
/// とき: 要素のキーのコピーを作らない `set`）。領域が空（作る所でエラーが積まれたとき）なら 0。
pub(super) extern "C-unwind" fn ar_coll_len_at(slot: *const u8, set: i32) -> i64 {
    // SAFETY: 上の `ar_dict_put_at` と同じ
    if unsafe { *(slot as *const *const u8) }.is_null() {
        return 0;
    }
    let n = if set != 0 {
        // SAFETY: 上と同じ（`SetRef` もブロックのポインタ 8 バイト）
        let s = unsafe { &*(slot as *const crate::interpreter::SetRef) };
        s.try_borrow().map(|s| s.len())
    } else {
        // SAFETY: 上と同じ
        let d = unsafe { &*(slot as *const crate::interpreter::DictRef) };
        d.try_borrow().map(|d| d.len())
    };
    match n {
        Ok(n) => n as i64,
        Err(_) => {
            set_native_error("NativeError: the collection is in use".to_string());
            0
        }
    }
}

/// 実行時の表の `set_add_at`（object_memory_plan.md 3-27 の ⅴ）: ポインタで持つ `set` の領域 `slot` へ生のキーを足す（`s.add(k)`）。エラーが積まれていれば
/// 何もしない。⚠ 上の `ar_dict_put_at` と同じく、領域が空・借用中は起こらない（起これば黙って捨てずにエラーを積む）。
pub(super) extern "C-unwind" fn ar_set_add_at(slot: *const u8, key_kind: i32, a: i64, n: i64) {
    if with_state(|s| s.borrow().error.is_some()) {
        return;
    }
    // SAFETY: 上の `ar_dict_put_at` と同じ
    if unsafe { *(slot as *const *const u8) }.is_null() {
        set_native_error("NativeError: the set is missing".to_string());
        return;
    }
    // SAFETY: 上と同じ（`SetRef` もブロックのポインタ 8 バイト）
    let items = unsafe { &*(slot as *const crate::interpreter::SetRef) };
    let Some(v) = raw_key_value(key_kind, a, n) else {
        set_native_error(format!("NativeError: unknown key kind {key_kind}"));
        return;
    };
    // 整数・文字列は借りたまま比べて足せる（決まらないのは借用中だけ）。要素のキーのコピーを作る所（実行時の表の `alloc_coll` の種類 1）で作れば、足す所
    // （`SetData::push_new`）が保つので、生成コードは次も `@_ar_set_find` / `@_ar_set_len` で読める
    if !crate::interpreter::set_add_borrowed(items, &v) {
        set_native_error("NativeError: the set is in use".to_string());
    }
}

pub(super) extern "C-unwind" fn ar_list_push_owned(slot: *const u8, list_h: i64, p: *mut u64) {
    use crate::interpreter::value::owned_addr::{self, HeapKind};
    // SAFETY: 生成コードは持っているポインタだけを渡し、以後使わない
    let Some(item) = (unsafe { owned_addr::take_value(p, HeapKind::Instance) }) else {
        unreachable!("an instance address always becomes a value")
    };
    let (has_err, list, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        let list = match slot.is_null() {
            true => match st.arena.get(list_h as usize) {
                Some(Value::List(rc)) => Some(rc.clone()),
                _ => None,
            },
            // SAFETY: 生成コードは表で確かめたブロックの、初期化のフラグが立った `list` のスロットだけを渡す
            false => Some(unsafe { list_at(slot) }),
        };
        (st.error.is_some(), list, st.interp_ptr)
    });
    if has_err {
        return;
    }
    match list {
        Some(items) if !interp_ptr.is_null() => push_value_into(&items, item, true, interp_ptr),
        // 今までの名前の呼び出しへ（値をアリーナに積んで渡す・`list_push` と同じ）
        list => {
            let lh = match list {
                Some(items) => push_handle(Value::List(items)),
                None => list_h,
            };
            let item_h = push_handle(item);
            call_method_common(lh, "append", &item_h, 1, u32::MAX, None, 0b10);
        }
    }
}

/// `list_push_num`（speed_plan.md 2-4）: `xs.append(<数>)`。数をボックスに入れずに受け、何も積まない。
pub(super) extern "C-unwind" fn ar_list_push_num(list_h: i64, bits: i64, kind: i32) {
    let v = || if kind == 1 { Value::Float(f64::from_bits(bits as u64)) } else { Value::Int(bits) };
    let done = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return true;
        }
        match st.arena.get(list_h as usize) {
            // 配列に入らない数（型の穴）は名前の呼び出しへ（そちらがエラーにする）
            Some(Value::List(rc)) => rc.borrow_mut().try_push(v()).is_ok(),
            _ => false,
        }
    });
    if !done {
        let h = push_handle(v());
        call_method_common(list_h, "append", &h, 1, u32::MAX, None, 0);
    }
}

/// `set_add_num`（object_memory_plan.md 3-14 の ⅸ）: `s.add(<int>)`（レシーバが静的に `set`）。数をボックスに入れずに足し、アリーナに何も積まない
/// （`CALL_METHOD_FAST` は数のボックスと、結果の `None` を返すので積む箇所に数えられ、ループの反復ごとの巻き戻しを呼んでいた）。
/// 足し方は VM の `s.add(v)` の高速パス（`method_fast_borrowed`）と同じ。決まらなければ（レシーバが `set` でない・借りられない）
/// 数を積んで名前の呼び出しへ（`list_push_num` の低速パスと同じ）。
pub(super) extern "C-unwind" fn ar_set_add_num(set_h: i64, n: i64) {
    use crate::interpreter::FastMethod;
    let done = with_state(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return true;
        }
        match st.arena.get(set_h as usize) {
            Some(set @ Value::Set(_)) => crate::interpreter::method_fast_borrowed(FastMethod::Add, set, &[&Value::Int(n)]).is_some(),
            _ => false,
        }
    });
    if !done {
        let h = push_handle(Value::Int(n));
        call_method_common(set_h, "add", &h, 1, u32::MAX, None, 0);
    }
}

/// `list_push_num_at`（object_memory_plan.md 3-1 の ⅴ の ①）: `<obj>.<f>.append(<数>)`（`f` はスロットを持つクラスの `list` のスロット）。`slot` が空でなければ
/// スロットのポインタで、リストをアリーナに積まずに数を入れる。空なら `list_h`（今までの読み出しで得たハンドル）で `list_push_num` と同じ。
/// 配列に入らない数（型の穴）は、リストを積んで名前の呼び出しへ（`list_push_num` と同じく、そちらがエラーにする）。
pub(super) extern "C-unwind" fn ar_list_push_num_at(slot: *const u8, list_h: i64, bits: i64, kind: i32) {
    if slot.is_null() {
        return ar_list_push_num(list_h, bits, kind);
    }
    let v = || if kind == 1 { Value::Float(f64::from_bits(bits as u64)) } else { Value::Int(bits) };
    let done = with_state(|s| {
        if s.borrow().error.is_some() {
            return true;
        }
        // SAFETY: 生成コードは表で確かめたブロックの、初期化のフラグが立った `list` のスロットだけを渡す。数を入れるだけで利用者のコードは動かない
        let items = unsafe { &*(slot as *const crate::interpreter::value::ListRef) };
        items.borrow_mut().try_push(v()).is_ok()
    });
    if !done {
        // SAFETY: 上と同じ
        let lh = push_handle(Value::List(unsafe { list_at(slot) }));
        let h = push_handle(v());
        call_method_common(lh, "append", &h, 1, u32::MAX, None, 0);
    }
}

/// 生成コードが埋め込んだ FFI の検査の情報（`表示名 \x1f 宣言型 \x1f 位置`）で戻り値を照合する（VM の
/// `check_ffi_return` と同じ検査・同じ文言）。宣言型はコンパイルのときに `InferredType::from_ann` で読み戻せることを
/// 確かめてある（読み戻せない型の呼び出しを含む関数はコンパイルしない）ので、読めなければ壊れた `.arc` としてエラーにする。
fn check_native_ffi_return(
    interp: &mut crate::interpreter::Interpreter,
    lang: &str,
    value: Value,
    info: &str,
) -> Result<Value, String> {
    let mut parts = info.splitn(3, '\x1f');
    let (Some(name), Some(decl), Some(where_)) = (parts.next(), parts.next(), parts.next()) else {
        return Err(format!("NativeError: malformed call info from native code: {info:?}"));
    };
    let Some(declared) = crate::type_check::InferredType::from_ann(decl) else {
        return Err(format!("NativeError: the declared type `{decl}` of `{name}` from native code cannot be read"));
    };
    interp.check_ffi_return_declared(lang, value, &declared, name, &|| where_.to_string())
}

/// `mut_mask` の引数 `i`（bit i+1）が `mut` の値か。31 個目より後の引数はビットが無いので保守的に `mut`
/// （生成コードの `method_mut_mask` と同じ解釈）。
pub(super) fn mask_arg_is_mut(mask: u32, i: usize) -> bool {
    i + 1 >= 32 || mask & (1 << (i + 1)) != 0
}

/// 名前によるメソッド呼び出しの共通部。`name` は生成コードの定数（呼び出しの間は有効）なので複製しない（11-3）。
/// `ffi` は FFI の検査の情報（`call_method_ic` だけが渡す・`check_native_ffi_return`）。
pub(super) fn call_method_common(
    obj_h: i64,
    name: &str,
    args_ptr: *const i64,
    n_args: i32,
    mut_mask: u32,
    ffi: Option<&str>,
    fresh: u32,
) -> i64 {

    let (has_err, obj, interp_ptr) = with_state(|s| {
        let mut st = s.borrow_mut();
        (st.error.is_some(), super::construct::take_receiver(&mut st, obj_h, fresh & 1 != 0), st.interp_ptr)
    });
    if has_err { return TL_NONE; }

    // Native dispatch: check NATIVE_METHODS table first.
    if let Value::Instance(ref inst_rc) = obj {
        let native = crate::interpreter::native_api::lookup_native_method(inst_rc.borrow().class_desc(), name);
        let fn_ptr = native.map(|m| m.fn_ptr);
        // 値渡しの複製に要る呼ばれた側の仮引数の可変性。オーバーロードがあれば
        // どれが呼ばれるか分からないので、ネイティブへ直行せずインタープリタの振り分けへ回す。
        let callee_params: Option<Vec<bool>> = fn_ptr.and_then(|_| {
            let cls = inst_rc.borrow().class().clone();
            match cls.methods.get(name) {
                Some(ov) if ov.len() == 1 => Some(ov[0].params.iter().map(|p| p.mutable).collect()),
                _ => None,
            }
        });
        // ⚠ 個数が宣言と合わない（既定値を省いた・1-11）呼び出しはインタープリタの振り分けへ回す（宣言どおりに束縛
        //   する）。生成した `_tl` は渡された個数を見ずに仮引数の数だけ読むので、直行すると引数の配列の外を読む。
        let direct = fn_ptr.zip(callee_params).filter(|(_, params)| params.len() == n_args as usize + 1);
        if let Some((ptr, pm)) = direct {
            let mut all_args = Vec::with_capacity(1 + n_args as usize);
            // レシーバのブロック（`_tlb` へ渡す・3-24 の ⅰ）。複製を渡すときは複製のブロック
            let mut blk = crate::interpreter::native_api::recv_block(&obj);
            // 複製を作る前のアリーナの長さ（1-15）。呼び出しの後でここまで巻き戻し、複製を呼び出しごとに捨てる。
            let mut copied_from: Option<u64> = None;
            let arena_len = || with_state(|s| s.borrow().arena.len() as u64);
            if interp_ptr.is_null() {
                with_state(|s| s.borrow_mut().error.set(format!("NativeError: interpreter not set for call_method '{name}'")));
                return TL_NONE;
            }
            let interp = unsafe { &mut *interp_ptr };
            // レシーバ（param 0 = self）
            let self_let = pm.first().is_some_and(|m| !m);
            // 読むだけのメソッドへは複製せずに渡す（4-4・VM と同じ判定）。引くのは複製が起きるときだけ
            let wants_copy = (self_let && mut_mask & 1 != 0)
                || (0..n_args as usize).any(|i| pm.get(i + 1).is_some_and(|m| !m) && mask_arg_is_mut(mut_mask, i));
            let borrow = wants_copy && interp.may_borrow_for(name);
            if self_let && mut_mask & 1 != 0 && borrow {
                all_args.push(obj_h);
            } else if self_let && mut_mask & 1 != 0 {
                copied_from.get_or_insert_with(arena_len);
                crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::LetSelf, &obj, false);
                let copy = crate::interpreter::Interpreter::deep_copy_value(obj.clone());
                blk = crate::interpreter::native_api::recv_block(&copy);
                all_args.push(push_handle(copy));
            } else {
                all_args.push(obj_h);
            }
            for i in 0..n_args as usize {
                let h = unsafe { *args_ptr.add(i) };
                let param_let = pm.get(i + 1).is_some_and(|m| !m);
                if param_let && mask_arg_is_mut(mut_mask, i) && borrow && !interp.has_copy_hook(&clone_value_at(h)) {
                    all_args.push(h);
                } else if param_let && mask_arg_is_mut(mut_mask, i) {
                    copied_from.get_or_insert_with(arena_len);
                    // 作りたてのフラグの付いた引数は、スロットの 1 個を数えずに共有を判定する（2-4。写さなければ同じスロットを渡す）
                    let is_fresh = i < 31 && fresh & (1 << (i + 1)) != 0 && h >= crate::interpreter::native_api::INT_CACHE_BASE as i64;
                    let val = clone_value_at(h);
                    let copied = if is_fresh {
                        interp.copy_value_held(val.clone(), 2).map(|v| {
                            if crate::interpreter::Interpreter::same_heap_value(&v, &val) { h } else { push_handle(v) }
                        })
                    } else {
                        interp.copy_value(val).map(push_handle)
                    };
                    match copied {
                        Ok(nh) => all_args.push(nh),
                        Err(e) => {
                            with_state(|s| s.borrow_mut().error.set(e));
                            return TL_NONE;
                        }
                    }
                } else {
                    all_args.push(h);
                }
            }
            // メソッドはクラスを定義したモジュールの大域で、レシーバのクラスの文脈で走る（1-7・1-9）
            let Some(m) = native.filter(|m| m.fn_ptr == ptr) else { unreachable!("`ptr` comes from `native`") };
            let class = inst_rc.borrow().class().clone();
            let prev = unsafe { &mut *interp_ptr }.enter_native_method(m.globals, class);
            // SAFETY: `all_args[0]` は `blk` のレシーバのハンドルで、アリーナのスロットが呼び出しの間生かす
            let r = unsafe { crate::interpreter::native_api::call_native_entry(m, &all_args, blk) };
            unsafe { &mut *interp_ptr }.leave_native_method(prev);
            return match copied_from {
                Some(saved) => ar_arena_compact(r, saved),
                None => r,
            };
        }
    }

    // Interpreter fallback.
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set(format!("NativeError: interpreter not set for call_method '{name}'")));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    // 引数の可変性は `mut_mask` の bit i+1。インタープリタの束縛が `let` 仮引数 ← `mut` の値を複製する。
    // 引数は 1 つの `Vec` に直接（11-3・以前は値の `Vec` を作ってから詰め直していた）
    let evaled: Vec<(Option<String>, Value, bool)> = (0..n_args as usize)
        .map(|i| (None, arg_value(args_ptr, i, fresh), mask_arg_is_mut(mut_mask, i)))
        .collect();
    let allowed = interp.check_let_method_args(&obj, name, &evaled);
    match allowed.and_then(|()| call_method_evaled(interp, obj, name, evaled, mut_mask & 1 != 0, ffi)) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}

/// 評価済みの引数でメソッド `name` を呼ぶ（インタープリターの入口）。`ffi` は外部言語の戻り値を照合する情報。
pub(super) fn call_method_evaled(
    interp: &mut crate::interpreter::Interpreter,
    obj: Value,
    name: &str,
    evaled: Vec<(Option<String>, Value, bool)>,
    recv_mut: bool,
    ffi: Option<&str>,
) -> Result<Value, String> {
    // インスタンスは VM の `CallMethod` と同じ入口へ、レシーバの可変性を添えて渡す（6-1）。
    // `let self` は `mut` のレシーバだけ複製する。
    if matches!(obj, Value::Instance(_)) {
        return interp.call_from_compiled(|me| me.call_instance_method_evaled(obj, name, evaled, None, None, recv_mut));
    }
    // VM の `vm_method_call_other` と同じ手順: 呼ぶ前に外部言語かを見て、戻り値を宣言型と照合する（11-3）。
    // 情報が無い（型検査が戻り値の型を付けていない・番号で呼ぶメソッド）ときは VM の未採番と同じく照合しない
    let lang = crate::interpreter::Interpreter::foreign_call_lang(&obj, name);
    let r = interp.call_from_compiled(|me| me.eval_method_call_evaled(obj, name, evaled));
    match (r, lang, ffi) {
        (Ok(v), Some(l), Some(info)) => check_native_ffi_return(interp, l, v, info),
        (r, _, _) => r,
    }
}

/// 関数の値 `callee` を評価済みの引数で呼ぶ（インタープリターの入口）。`ffi` は外部言語の戻り値を照合する情報。
pub(super) fn call_value_checked(
    interp: &mut crate::interpreter::Interpreter,
    callee: Value,
    evaled: Vec<(Option<String>, Value, bool)>,
    ffi: Option<&str>,
) -> Result<Value, String> {
    let lang = match &callee {
        Value::PyObject(_) => Some("py"),
        Value::JsProcFn(_) => Some("js-proc"),
        _ => None,
    };
    let r = interp.call_value_from_compiled(callee, evaled);
    match (r, lang, ffi) {
        (Ok(v), Some(l), Some(info)) => check_native_ffi_return(interp, l, v, info),
        (r, _, _) => r,
    }
}

/// 番号で呼ぶ組み込み（`call_fast_builtin`・speed_plan.md 2-13）。結果が決まる値は `builtin_fast` がその場で計算し、ほか（エラー・特殊
/// メソッド・珍しい型）は VM と同じ名前の入口へ渡す。
/// ⚠ 利用者の束縛は見ない: 生成コードが、その名前をモジュールの最上位でも局所でも束縛していないと確かめて出す（`plain_builtin`）。
pub(super) extern "C-unwind" fn ar_call_fast_builtin(code: i32, args_ptr: *const i64, n_args: i32) -> i64 {
    let (has_err, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    let Some(id) = crate::interpreter::FastBuiltin::from_code(code) else {
        set_native_error(format!("NativeError: unknown builtin number {code}"));
        return TL_NONE;
    };
    if interp_ptr.is_null() {
        set_native_error(format!("NativeError: interpreter not set (calling '{}')", id.name()));
        return TL_NONE;
    }
    let interp = unsafe { &mut *interp_ptr };
    let arg = |i: usize| clone_value_at(unsafe { *args_ptr.add(i) });
    // 引数 1 つ・2 つは並びを確保しない
    let fast = match n_args {
        1 => interp.builtin_fast(id, &[arg(0)]),
        2 => interp.builtin_fast(id, &[arg(0), arg(1)]),
        _ => None,
    };
    if let Some(v) = fast {
        return push_handle(v);
    }
    let args: Vec<Value> = (0..n_args.max(0) as usize).map(arg).collect();
    match interp.call_fast_builtin_slow(id, args) {
        Ok(v) => push_handle(v),
        Err(e) => {
            set_native_error(e);
            TL_NONE
        }
    }
}

/// 組み込み関数を名前で呼ぶ（`call_builtin`・native_object_access_plan.md 1-3）。本体は VM の `CallBuiltin` と同じ
/// `Interpreter::call_builtin_by_name_evaled`（同名のグローバル束縛があればそちらを呼ぶ）。
/// ⚠ 以前は `get_global` で組み込み関数を値として引いており、値として登録されていない
///   `range` / `print` / `repr` / `enumerate` / `zip` / `getenv` がコンパイル済みコードで `NameError` になっていた。
pub(super) extern "C-unwind" fn ar_call_builtin(name_ptr: *const u8, name_len: i32, args_ptr: *const i64, n_args: i32) -> i64 {
    let Some(name) = native_str(name_ptr, name_len, "builtin name") else { return TL_NONE };
    let (has_err, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.interp_ptr)
    });
    if has_err { return TL_NONE; }
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set(format!("NativeError: interpreter not set (calling '{name}')")));
        return TL_NONE;
    }
    let args: Vec<Value> = (0..n_args.max(0) as usize)
        .map(|i| clone_value_at(unsafe { *args_ptr.add(i) }))
        .collect();
    let interp = unsafe { &mut *interp_ptr };
    match interp.call_builtin_by_name_evaled(name, args) {
        Ok(v) => push_handle(v),
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            TL_NONE
        }
    }
}
