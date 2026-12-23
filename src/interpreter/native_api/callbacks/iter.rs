// native_api/callbacks/iter.rs — 反復のコールバック。

use super::*;

/// イテラブルなオブジェクトハンドルからイテレータハンドルを生成する。
/// イテレータハンドルは `-(idx+2)` の負値でエンコードされる。
pub(super) extern "C-unwind" fn ar_iter_from(obj_h: i64) -> i64 {
    let (has_err, obj) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(obj_h))
    });
    if has_err { return TL_NONE; }
    let entry = match snapshot_items(&obj) {
        Some(items) => NativeIter::Items(items, 0),
        None => match protocol_iter(obj, "iter_from") {
            Some(g) => NativeIter::Gen(g),
            None => return TL_NONE,
        },
    };
    push_iter(entry)
}

/// ① 実体化してよい型（VM の `make_for_iterator` も実体化する型）の要素の写し。ほかの型は `None`
/// （[`protocol_iter`] で 1 つずつ取る）。反復の途中のリストの変更は反復に効かない（VM と同じ）。
fn snapshot_items(obj: &Value) -> Option<Vec<Value>> {
    match obj {
        Value::List(l) => Some(l.borrow().to_vec()),
        Value::FrozenList { state, layout } => {
            let fst = state.borrow();
            Some((0..fst.len).map(|i| layout.reconstruct_item(&fst.data, i)).collect())
        }
        Value::Tuple(t) => Some(t.all_values().to_vec()),
        Value::Str(s) => Some(s.chars().map(|c| Value::char_str(c)).collect()),
        Value::Dict(d) => Some(d.borrow().all_keys()),
        _ => None,
    }
}

/// ② 写さない型は VM と同じ反復プロトコル（`make_for_iterator` → `gen_next`・1-3）。失敗したらエラーを積んで `None`。
/// ⚠ インタープリタへ呼び戻すので、`STATE` の借用を握ったまま呼ばない（`__iter__` がネイティブを呼ぶ）。
fn protocol_iter(obj: Value, what: &str) -> Option<crate::interpreter::value::GenRef> {
    let interp_ptr = with_state(|s| s.borrow().interp_ptr);
    if interp_ptr.is_null() {
        with_state(|s| s.borrow_mut().error.set(format!("NativeError: interpreter not set for {what}")));
        return None;
    }
    let interp = unsafe { &mut *interp_ptr };
    match interp.make_for_iterator(obj) {
        Ok(Value::Generator(g)) => Some(g),
        Ok(other) => {
            let got = interp.type_name(&other);
            with_state(|s| s.borrow_mut().error.set(format!(
                "TypeError: iterator protocol returned '{got}', not a generator"
            )));
            None
        }
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            None
        }
    }
}

/// イテレータの表へ足し、ハンドル `-(idx+2)` を返す。
fn push_iter(entry: NativeIter) -> i64 {
    with_state(|s| {
        let mut st = s.borrow_mut();
        let idx = st.iter_table.len();
        st.iter_table.push(entry);
        -((idx as i64) + 2)
    })
}

/// [`ar_iter_begin`] がアリーナを伸ばすとき、要素の分に足すスロットの数（ループの本体が 1 回に積む一時値の分）。
const RUN_SLACK: usize = 1024;

/// `iter_begin`（copy_alloc_speed_plan.md 7-20）: `for` の入口。[`ar_iter_from`] と同じくイテレータのハンドルを返し、写す型なら
/// 要素を**全部アリーナへ積んで**、そのハンドルの配列のポインタを `out[0]`・個数を `out[1]` へ書く。生成コードは反復ごとに並びを
/// 読むだけで、要素を取るコールバックを呼ばない。写さない型は `out[1] = -1`（`iter_next_at` で 1 つずつ）。
/// 失敗したら `TL_NONE`（エラーは積んである）と 0 個の配列（生成コードのループは 1 回もしない）。
/// - 要素は `iter_from` のコピーと同じ値（リストの要素の参照を 1 つずつ足す）で、ハンドルは `push_value` と同じ（`None`・
///   真偽値・小さい整数は決まったハンドル）。積み方は [`push_run`]（7-21）。⚠ 積んだスロットはループの保存点より下にある
///   （生成コードは保存点をこの呼び出しの後に取る）ので、反復ごとの巻き戻しでは消えない。消えるのはループの外の巻き戻し
///   （呼ぶ側の生成コード・呼び出しの出口）
/// - 並びは表の `NativeIter::Run` が持ち、`iter_drop` まで書き換えない（表が伸びても並びのポインタは動かない）
/// - ⚠ 以前（7-15）は入口で要素を `Vec` へ写し、反復ごとに `iter_next_at` が写しから取り出して積んでいた（1 回に 1 回の
///   コールバック・k1 の約 2 割）
pub(super) extern "C-unwind" fn ar_iter_begin(obj_h: i64, out: *mut i64) -> i64 {
    // SAFETY: 生成コードは 2 個の `i64` の領域を渡す
    let out = unsafe { std::slice::from_raw_parts_mut(out, 2) };
    out[0] = 0;
    out[1] = 0;
    let (has_err, obj) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(obj_h))
    });
    if has_err { return TL_NONE; }
    iter_begin_of(obj, out)
}

/// `iter_begin_at`（object_memory_plan.md 3-1 の ⅴ の ②）: `for x in <obj>.<f>`（`f` はスロットを持つクラスの `list` のスロット・数の配列でない）の入口。
/// `slot` が空でなければスロットのポインタで、リストをアリーナに積まずに入る（要素の積み方は `iter_begin` と同じ）。空なら `obj_h`（今までの読み出しで
/// 得た `<obj>.<f>` のハンドル）で `iter_begin` と同じ。
pub(super) extern "C-unwind" fn ar_iter_begin_at(slot: *const u8, obj_h: i64, out: *mut i64) -> i64 {
    if slot.is_null() {
        return ar_iter_begin(obj_h, out);
    }
    // SAFETY: 生成コードは 2 個の `i64` の領域を渡す
    let out = unsafe { std::slice::from_raw_parts_mut(out, 2) };
    out[0] = 0;
    out[1] = 0;
    if with_state(|s| s.borrow().error.is_some()) {
        return TL_NONE;
    }
    // SAFETY: 生成コードは表で確かめたブロックの、初期化のフラグが立った `list` のスロットだけを渡す
    let l = unsafe { (*(slot as *const crate::interpreter::value::ListRef)).clone() };
    iter_begin_of(Value::List(l), out)
}

/// [`ar_iter_begin`] の本体: 反復対象 `obj` のイテレータを作り、写す型なら要素を積んだハンドルの配列を `out` へ書く。
fn iter_begin_of(obj: Value, out: &mut [i64]) -> i64 {
    let hs = match &obj {
        // リストはコピーの `Vec` を作らずに要素の参照を足して積む（ほかの型は `iter_from` と同じ写しから）
        Value::List(l) => {
            let l = l.borrow();
            with_state(|s| match l.values() {
                Some(xs) => push_run(&mut s.borrow_mut(), xs.len(), xs.iter(), write_clone),
                // 数・ポインタの配列: 要素を `ElemRef` で読む（`with_slice` は写しか見せるだけの並びを確保する・3-1 の ⅲ の ③）
                None => push_run(&mut s.borrow_mut(), l.len(), l.iter(), |e, slot| write_clone(&e, slot)),
            })
        }
        _ => match snapshot_items(&obj) {
            Some(items) => with_state(|s| {
                push_run(&mut s.borrow_mut(), items.len(), items.into_iter(), |v, slot| {
                    slot.write(v);
                })
            }),
            None => {
                return match protocol_iter(obj, "iter_begin") {
                    Some(g) => {
                        out[1] = -1;
                        push_iter(NativeIter::Gen(g))
                    }
                    None => TL_NONE,
                };
            }
        },
    };
    // 並びのポインタは `Vec` を表へ移しても変わらない（中身の確保は動かない）
    out[0] = hs.as_ptr() as i64;
    out[1] = hs.len() as i64;
    push_iter(NativeIter::Run(hs))
}

/// `iter_begin_num`（speed_plan.md 2-10）: `for x in <list[int] / list[float]>` の入口。要素の数を全部並べ、ポインタを `out[0]`・個数を
/// `out[1]` へ書く。[`ar_iter_begin`] と同じく、並びは表の `NativeIter::Run` が持ち、`iter_drop` まで動かない。アリーナには
/// 何も積まない（数なので、ハンドルも参照カウントも要らない）。
/// 要素の型が違う・リストでない（静的な型が外れている値）なら `TypeError` を積み、0 個の配列（ループは 1 回もしない）。
pub(super) extern "C-unwind" fn ar_iter_begin_num(obj_h: i64, kind: i32, out: *mut i64) -> i64 {
    // SAFETY: 生成コードは 2 個の `i64` の領域を渡す
    let out = unsafe { std::slice::from_raw_parts_mut(out, 2) };
    out[0] = 0;
    out[1] = 0;
    let (has_err, obj) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(obj_h))
    });
    if has_err { return TL_NONE; }
    let Value::List(l) = &obj else {
        set_argument_error(format!(
            "TypeError: expected a 'list' (the static type of the value), but got '{}' at run time",
            handle_type_name(obj_h)
        ));
        return TL_NONE;
    };
    num_run_of(l, kind, out)
}

/// [`ar_iter_begin_num`] の本体: リスト `l` の要素の数を全部並べ、ポインタを `out[0]`・個数を `out[1]` へ書いて、並びを持つイテレータの
/// ハンドルを返す。要素の型が違えば `TypeError` を積み、`out` は 0 のまま。
fn num_run_of(l: &crate::interpreter::value::ListRef, kind: i32, out: &mut [i64]) -> i64 {
    let l = l.borrow();
    if kind == crate::interpreter::value::ITER_KIND_STR {
        return text_run_of(&l, out);
    }
    if kind == crate::interpreter::value::ITER_KIND_TAGGED {
        // 要素をタグ付きの 16 バイトで並べる（3-27 の ⅳ）。`out[1]` は `u64` の数（要素の 2 倍）
        let run = crate::interpreter::value::TaggedRun::of(l.iter().map(|v| (*v).clone()));
        out[0] = run.as_ptr() as i64;
        out[1] = (run.len() * 2) as i64;
        return push_iter(NativeIter::Tagged(run));
    }
    let mut bits: Vec<i64> = Vec::with_capacity(l.len());
    for v in l.iter() {
        match num_bits(&v, kind) {
            Some(b) => bits.push(b),
            None => {
                set_num_mismatch(kind, crate::interpreter::ops::typecheck::runtime_type_name(&v));
                return TL_NONE;
            }
        }
    }
    out[0] = bits.as_ptr() as i64;
    out[1] = bits.len() as i64;
    push_iter(NativeIter::Run(bits))
}

/// [`num_run_of`] の種類 [`ITER_KIND_STR`](crate::interpreter::value::ITER_KIND_STR)（`for x in <list[str]>`・object_memory_plan.md 3-21 の ⅳ）: 要素の文字列の参照を 1 つずつ足して
/// 並べ、ボックスのポインタの配列を `out[0]`・個数を `out[1]` へ書く。アリーナには何も積まない。要素が `str` でない（静的な型が外れている値）なら
/// `TypeError` を積み、`out` は 0 のまま（数の配列と同じ）。
fn text_run_of(l: &crate::interpreter::value::ListData, out: &mut [i64]) -> i64 {
    let mut texts: Vec<crate::shared_text::SharedText> = Vec::with_capacity(l.len());
    for v in l.iter() {
        match &*v {
            Value::Str(s) => texts.push(s.clone()),
            other => {
                set_argument_error(format!(
                    "TypeError: expected 'str' (the static type of the value), but got '{}' at run time",
                    crate::interpreter::ops::typecheck::runtime_type_name(other)
                ));
                return TL_NONE;
            }
        }
    }
    out[0] = texts.as_ptr() as i64;
    out[1] = texts.len() as i64;
    push_iter(NativeIter::Texts(texts))
}

/// `iter_begin_num_at`（object_memory_plan.md 3-1 の ⅴ の ①）: `for x in <obj>.<f>`（`f` はスロットを持つクラスの `list[int]` / `list[float]` のスロット）の入口。
/// `slot` が空でなければスロットのポインタで、リストをアリーナに積まずに読む（並べ方は `iter_begin_num` と同じ）。空なら `obj_h`（今までの読み出しで
/// 得た `<obj>.<f>` のハンドル）で `iter_begin_num` と同じ。
pub(super) extern "C-unwind" fn ar_iter_begin_num_at(slot: *const u8, obj_h: i64, kind: i32, out: *mut i64) -> i64 {
    if slot.is_null() {
        return ar_iter_begin_num(obj_h, kind, out);
    }
    // SAFETY: 生成コードは 2 個の `i64` の領域を渡す
    let out = unsafe { std::slice::from_raw_parts_mut(out, 2) };
    out[0] = 0;
    out[1] = 0;
    if with_state(|s| s.borrow().error.is_some()) {
        return TL_NONE;
    }
    // SAFETY: 生成コードは表で確かめたブロックの、初期化のフラグが立った `list` のスロットだけを渡す。数を写すだけで利用者のコードは動かない
    let l = unsafe { &*(slot as *const crate::interpreter::value::ListRef) };
    num_run_of(l, kind, out)
}

/// `iter_begin_items`（speed_plan.md 2-20）: `for k, v in d.items()` の入口。キーと値を交互に並べる（VM の `d.items()` と同じく、入口の写し。組は
/// 作らない）。種類 1 / 2 の値は数のまま、ほかは積んでハンドルにする。辞書でない・数の種類が違う（静的な型が外れている値）なら
/// `TypeError` を積み、0 個の配列。
pub(super) extern "C-unwind" fn ar_iter_begin_items(obj_h: i64, key_kind: i32, val_kind: i32, out: *mut i64) -> i64 {
    // SAFETY: 生成コードは 2 個の `i64` の領域を渡す
    let out = unsafe { std::slice::from_raw_parts_mut(out, 2) };
    out[0] = 0;
    out[1] = 0;
    let (has_err, obj) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(obj_h))
    });
    if has_err { return TL_NONE; }
    let Value::Dict(d) = &obj else {
        set_argument_error(format!(
            "TypeError: expected a 'dict' (the static type of the value), but got '{}' at run time",
            handle_type_name(obj_h)
        ));
        return TL_NONE;
    };
    let d = d.borrow();
    let n = d.len();
    let mut run: Vec<i64> = Vec::with_capacity(n * 2);
    let mismatch = with_state(|s| {
        let mut st = s.borrow_mut();
        st.arena.reserve(n * 2);
        for (k, v) in d.iter() {
            for (v, kind) in [(&*k.key, key_kind), (&*v, val_kind)] {
                run.push(match kind {
                    0 => push_clone(&mut st.arena, v),
                    kind => match num_bits(v, kind - 1) {
                        Some(b) => b,
                        None => return Some((kind - 1, crate::interpreter::ops::typecheck::runtime_type_name(v).to_string())),
                    },
                });
            }
        }
        None
    });
    if let Some((kind, got)) = mismatch {
        set_num_mismatch(kind, &got);
        return TL_NONE;
    }
    out[0] = run.as_ptr() as i64;
    out[1] = run.len() as i64;
    push_iter(NativeIter::Run(run))
}

/// `unpack`（speed_plan.md 2-20）: タプルの分解。VM の `let_tuple_values` / `unpack_tuple` と同じ検査・同じ文言・同じ束縛（`let` は共有して
/// `__freeze__`・`mut` は格納の複製・`for` の変数は共有で Python のオブジェクトを受けない）。
pub(super) extern "C-unwind" fn ar_unpack(h: i64, spec: *const u8, n: i32, names: *const u8, names_len: i32, out: *mut i64) -> i32 {
    // SAFETY: 生成コードは `n + 1` 字の定数と、`n` 個の `i64` の領域を渡す
    let (spec, out) = unsafe { (std::slice::from_raw_parts(spec, n as usize + 1), std::slice::from_raw_parts_mut(out, n as usize)) };
    out.fill(TL_NONE);
    // 変数が 1 つの `for`: 要素が Python のオブジェクトでなければ何もしない
    if spec[0] == b'S' {
        let ok = with_state(|s| {
            let st = s.borrow();
            st.error.is_none() && !matches!(st.arena.get(h as usize), Some(Value::PyObject(_)) if h >= 3)
        });
        if ok {
            return 1;
        }
    }
    let (has_err, value, interp_ptr) = with_state(|s| {
        let st = s.borrow();
        (st.error.is_some(), st.clone_value(h), st.interp_ptr)
    });
    if has_err {
        return 0;
    }
    match unpack_into(&value, spec, names, names_len, out, interp_ptr) {
        Ok(()) => 1,
        Err(e) => {
            with_state(|s| s.borrow_mut().error.set(e));
            0
        }
    }
}

fn unpack_into(
    value: &Value,
    spec: &[u8],
    names: *const u8,
    names_len: i32,
    out: &mut [i64],
    interp_ptr: *mut crate::interpreter::Interpreter,
) -> Result<(), String> {
    let (mode, kinds) = (spec[0], &spec[1..]);
    let need_interp = || match interp_ptr.is_null() {
        true => Err("NativeError: interpreter not set for unpacking".to_string()),
        // SAFETY: 呼び出しの間だけ使う（ほかのコールバックと同じ）
        false => Ok(unsafe { &mut *interp_ptr }),
    };
    // SAFETY: 生成コードの定数（コンパイラが書いた UTF-8）
    let names = || unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(names, names_len as usize)) };
    if mode == b'S' {
        return need_interp()?.implicit_py_binding_error(&format!("for:{}", names()), value).map_or(Ok(()), Err);
    }
    let Value::Tuple(t) = value else {
        let place = if mode == b'F' { "for loop" } else { "tuple assignment" };
        return Err(format!("TypeError: cannot unpack non-tuple value in {place}"));
    };
    let named = kinds.iter().filter(|k| **k != b'*').count();
    let rest = named < kinds.len();
    match (mode, rest) {
        (_, true) if named > t.len() => {
            return Err(format!("TypeError: not enough values to unpack (need at least {named}, got {})", t.len()))
        }
        (_, true) => {}
        (b'F', _) if named != t.len() => {
            return Err(format!("ValueError: not enough values to unpack (expected {named}, got {})", t.len()))
        }
        _ if named != t.len() => return Err(format!("TypeError: not enough values to unpack (expected {named}, got {})", t.len())),
        _ => {}
    }
    // `for` の変数は Python のオブジェクトを受けない（VM は後ろの変数から束縛する）
    if mode == b'F' && t.all_values().iter().any(|v| matches!(v, Value::PyObject(_))) {
        for ((v, kind), name) in t.all_values().iter().zip(kinds).zip(names().split('\x1f').collect::<Vec<_>>()).rev() {
            if !matches!(*kind, b'_' | b'h') {
                if let Some(e) = need_interp()?.implicit_py_binding_error(&format!("for:{name}"), v) {
                    return Err(e);
                }
            }
        }
    }
    for ((v, kind), slot) in t.all_values().iter().zip(kinds).zip(out.iter_mut()) {
        *slot = match kind {
            b'*' => break,
            b'_' => TL_NONE,
            b'i' | b'd' => {
                let kind = i32::from(*kind == b'd');
                match num_bits(v, kind) {
                    Some(b) => b,
                    None => return Err(num_mismatch(kind, crate::interpreter::ops::typecheck::runtime_type_name(v))),
                }
            }
            b'm' => push_handle(need_interp()?.copy_for_store(v.clone())),
            b'l' => {
                if matches!(v, Value::Instance(_)) {
                    need_interp()?.apply_freeze_to_value(v, false)?;
                }
                push_handle(v.clone())
            }
            // 書き換えられうる右辺の `let` の要素: 写して凍らせる（VM の `let_tuple_values` と同じ・known_bugs.md #59 の ②）
            b'c' => push_handle(need_interp()?.bind_copy(crate::interpreter::BindCopy::CopyFreeze, v.clone())?),
            // `f`: `for` の変数・`h`: `for mut` の隠した変数（どちらも要素を共有する）
            _ => push_handle(v.clone()),
        };
    }
    Ok(())
}

/// [`ar_iter_begin`] の並びを作る: `n` 個の要素 `items` を積み、ハンドルの配列を返す（ハンドルは `push_value` と同じ・
/// [`fixed_handle`]）。要素はアリーナの空きエントリへ直接書く（copy_alloc_speed_plan.md 7-21）。
/// - アリーナは 1 回だけ、ちょうど要る大きさ（と本体の一時値の分）に伸ばす。⚠ 1 つずつ積むと倍々に伸び、伸ばす途中の
///   確保と余りの分だけ最大の量が増えた（10 万要素の k5 で、コピーの `Vec` だけだった以前より 約 6 MB・7-20）
/// - ⚠ `n` は `items` の個数（空きエントリをこの数で確保する。超えて空きエントリが尽きたら添字の検査で止まる）。`write` は
///   アリーナに触らないこと（空きエントリを借りている）
/// - ⚠ 以前（7-20）は `&mut dyn Iterator` から `push_value` で 1 つずつ積んでいた。`next()` がメモリ経由で返した要素を
///   16 バイトずつ読み直す命令（要素の種類の 1 バイトとポインタの 8 バイトを別々に書いた直後なので、書いた値を読みへ
///   直接渡せない）で待ち、k1 の 18%（ほぼ全部がその 1 命令）を占めていた
#[inline(always)]
fn push_run<T: std::borrow::Borrow<Value>>(
    st: &mut NativeCallState,
    n: usize,
    items: impl Iterator<Item = T>,
    write: impl Fn(T, &mut std::mem::MaybeUninit<Value>),
) -> Vec<i64> {
    if st.arena.capacity() - st.arena.len() < n + RUN_SLACK {
        st.arena.reserve_exact(n + RUN_SLACK);
    }
    let base = st.arena.len();
    let spare = st.arena.spare_capacity_mut();
    let mut k = 0usize;
    let hs: Vec<i64> = items
        .map(|v| match fixed_handle(v.borrow()) {
            Some(h) => h,
            None => {
                write(v, &mut spare[k]);
                k += 1;
                (base + k - 1) as i64
            }
        })
        .collect();
    // SAFETY: 空きエントリの先頭 `k` 個は上で書いた（途中で止まったら書いた値は捨てられずに残るだけで、未初期化は読まない）
    unsafe { st.arena.set_len(base + k) };
    hs
}

/// リストの要素の複製を空きエントリ `slot` へ書く（[`ar_iter_begin`]）。よく出る種類はその場で複製して直接書く
/// （同じ値・`Value::clone` と同じ意味）。
/// ⚠ 複製を一時の値にしてから写すと、LLVM が一時領域へ 1〜8 バイトずつ書いて 16 バイトで読み直す形にし、
///   7-20 と同じ待ちが出た（試作で k1 の 11% がその 1 命令）。`Value::clone`（derive）も結果をメモリ経由で返す。
#[inline(always)]
fn write_clone(v: &Value, slot: &mut std::mem::MaybeUninit<Value>) {
    match v {
        Value::Instance(rc) => {
            slot.write(Value::Instance(rc.clone()));
        }
        Value::Str(s) => {
            slot.write(Value::Str(s.clone()));
        }
        Value::Float(f) => {
            slot.write(Value::Float(*f));
        }
        Value::Int(n) => {
            slot.write(Value::Int(*n));
        }
        _ => {
            slot.write(v.clone_other());
        }
    }
}

/// `for` のループを抜けたときにイテレータを捨てる（`iter_drop`・11-1・D-12）。表を `iter_h` の位置まで縮めるので、
/// このループの中で作り、`return` などで捨て損ねたイテレータも一緒に捨てる（ループは入れ子なので、後ろにあるのは
/// 内側のものだけ）。
/// ⚠ 表に無いハンドルは黙って無視しない。`ar_iter_from` が失敗した（`TL_NONE` を返した）ときは、エラーが既に
///   入っているのでそのまま返す。
pub(super) extern "C-unwind" fn ar_iter_drop(iter_h: i64) {
    with_state(|s| {
        let mut st = s.borrow_mut();
        let idx = (-(iter_h + 2)) as usize;
        if iter_h <= -2 && idx < st.iter_table.len() {
            st.iter_table.truncate(idx);
        } else if st.error.is_none() {
            st.error.set(format!("NativeError: invalid iter handle {iter_h} (iter_drop)"));
        }
    })
}

/// イテレータハンドルから次の要素ハンドルを取得する。
pub(super) extern "C-unwind" fn ar_iter_next(iter_h: i64) -> i64 {
    iter_next_impl(iter_h, None)
}

/// `iter_next_at`（copy_alloc_speed_plan.md 7-15）: アリーナを保存点 `save`（0 以上のとき）まで巻き戻してから次の要素。
/// 反復の終わりに残す値が無いループの巻き戻しを、次の反復の頭のこの呼び出しにまとめる。
pub(super) extern "C-unwind" fn ar_iter_next_at(iter_h: i64, save: i64) -> i64 {
    iter_next_impl(iter_h, usize::try_from(save).ok())
}

/// [`ar_iter_next`] / [`ar_iter_next_at`] の本体。リストなどのコピー（`NativeIter::Items`）の要素は、複製せずに写しから
/// **取り出して**積む（コピーの要素は 1 回しか使わない・7-15）。巻き戻し・取り出し・積むのを 1 回の借用で行う。
/// ⚠ 以前は要素を複製して積み（コピーにも残る）、`push_handle` でもう 1 回状態を借りていた。要素はインスタンスの `Rc` で、
///   参照カウントはばらばらのブロックにあるので、触るたびに離れたメモリを読む（`Value::clone` が k2 の自己時間の 14%）。
/// ⚠ 巻き戻しはエラーがあってもする（反復の終わりの `compact_many` と同じ）。
fn iter_next_impl(iter_h: i64, rewind: Option<usize>) -> i64 {
    enum Step { Done(i64), Gen(crate::interpreter::value::GenRef) }
    enum Next { Val(Value), Stop, Gen(crate::interpreter::value::GenRef), Bad }
    let (step, interp_ptr) = with_state(|s| {
        let mut st = s.borrow_mut();
        if let Some(len) = rewind {
            st.arena.truncate(len);
        }
        if st.error.is_some() { return (Step::Done(TL_STOP_ITER), st.interp_ptr); }
        let ip = st.interp_ptr;
        if iter_h > -2 {
            st.error.set(format!("NativeError: invalid iter handle {iter_h}"));
            return (Step::Done(TL_STOP_ITER), ip);
        }
        let idx = (-(iter_h + 2)) as usize;
        let next = match st.iter_table.get_mut(idx) {
            Some(NativeIter::Items(items, pos)) => match items.get_mut(*pos) {
                Some(slot) => {
                    *pos += 1;
                    Next::Val(std::mem::replace(slot, Value::None))
                }
                None => Next::Stop,
            },
            Some(NativeIter::Gen(g)) => Next::Gen(g.clone()),
            // 並び（`ar_iter_begin`）は生成コードがポインタから読む。ここで進めると生成コードの添字とずれるので止める
            Some(NativeIter::Run(_) | NativeIter::Pinned(_) | NativeIter::Texts(_) | NativeIter::Tagged(_)) => {
                st.error.set(format!("NativeError: iter handle {iter_h} is a handle run (iter_begin); read it directly"));
                return (Step::Done(TL_STOP_ITER), ip);
            }
            None => Next::Bad,
        };
        let step = match next {
            Next::Val(v) => Step::Done(st.push_value(v)),
            Next::Stop => Step::Done(TL_STOP_ITER),
            Next::Gen(g) => Step::Gen(g),
            // ⚠ 表に無いハンドル（最外の呼び出しを抜けて捨てた後など）を黙って「終わり」にしない
            Next::Bad => {
                st.error.set(format!("NativeError: invalid iter handle {iter_h}"));
                Step::Done(TL_STOP_ITER)
            }
        };
        (step, ip)
    });
    match step {
        Step::Done(h) => h,
        // ⚠ `gen_next` は本体（ジェネレータ・`__next__`）を走らせうるので、`STATE` の借用を落としてから呼ぶ。
        Step::Gen(g) => {
            if interp_ptr.is_null() {
                with_state(|s| s.borrow_mut().error.set("NativeError: interpreter not set for iter_next".to_string()));
                return TL_STOP_ITER;
            }
            let interp = unsafe { &mut *interp_ptr };
            match interp.gen_next(&g) {
                Ok(Some(v)) => push_handle(v),
                Ok(None) => TL_STOP_ITER,
                Err(e) => {
                    with_state(|s| s.borrow_mut().error.set(e));
                    TL_STOP_ITER
                }
            }
        }
    }
}
