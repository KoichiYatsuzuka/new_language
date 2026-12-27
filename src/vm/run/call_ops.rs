// vm/run/call_ops.rs — `exec_op` から呼ぶ、呼び出し（組み込み・メソッド・関数・型）。

use super::*;
use crate::interpreter::{FastBuiltin, FastMethod};

/// `Op::CallBuiltin` の本体。⚠ `exec_op` は `#[inline(always)]` なのでここに置く。
///
/// #15d: グローバルに同名のユーザー束縛があれば組み込みではなくそちらを呼ぶ。ローカルのシャドウはコンパイル時に
/// `slots.contains_key` で除外済みなので、実行時に見るのはグローバルだけでよい。番号を持つ組み込みは、束縛の有無をビット
/// 1 つで見て、引数の配列を借りたまま計算する（speed_plan.md 2-13）。ほか・エラーは名前の入口へ
/// （本体はネイティブコードの組み込み呼び出しと共有する・native_object_access_plan.md 1-3）。
#[inline(never)]
pub(super) fn call_builtin_op(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    name_idx: u32,
    argc: usize,
    id: FastBuiltin,
) -> Result<(), String> {
    let split = buf.len() - argc;
    if id != FastBuiltin::Other && !interp.fast_builtin_is_shadowed(id) {
        if let Some(r) = interp.builtin_fast(id, &buf[split..]) {
            buf.truncate(split);
            buf.push(r);
            return Ok(());
        }
    }
    let args = buf.split_off(split); // arg0..argN-1（順序保持）
    buf.push(interp.call_builtin_by_name_evaled(&chunk.names[name_idx as usize], args)?);
    Ok(())
}

/// `Op::CallBuiltin1` の本体（speed_plan.md 3-3）。⚠ アームに展開しない（`subscript_local_op` と同じ理由）。
#[inline(never)]
pub(super) fn call_builtin1_op(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    id: FastBuiltin,
    at: Operand,
    name_idx: u32,
) -> Result<(), String> {
    if !interp.fast_builtin_is_shadowed(id) {
        let top = buf.len() - at.on_stack() as usize;
        if let Some(x) = operand_ref(interp, chunk, buf, base, at, top) {
            // いちばん多い `len` は、番号の振り分けと値の受け渡しを通らずに数を直接置く
            if let (FastBuiltin::Len, Some(n)) = (id, crate::interpreter::fast_len(x)) {
                if at.on_stack() {
                    pop_drop(buf);
                }
                ScalarImg::int(n).push(buf);
                return Ok(());
            }
            if let Some(r) = interp.builtin_fast(id, std::slice::from_ref(x)) {
                if at.on_stack() {
                    pop_drop(buf);
                }
                buf.push(r);
                return Ok(());
            }
        }
    }
    let x = load_operand(interp, chunk, buf, base, at)?;
    buf.push(x);
    call_builtin_op(interp, chunk, buf, name_idx, 1, id)
}

/// メソッド呼び出しの高速パス（speed_plan.md 2-4）: レシーバが組み込みの値で、結果が決まるなら、引数（と、スタックに積んだレシーバ）を
/// 結果で置き換えて真。`local` は frame から直接読むレシーバの位置（`None` ならスタックの引数の下）。
/// ⚠ 偽のとき、引数はそのまま（名前の入口がやり直す）。
/// ⚠ 汎用の経路（`call_method_op`・大きな枠）とは別の関数にする（speed_plan.md 3-3）。
#[inline(never)]
pub(super) fn call_method_fast(interp: &Interpreter, buf: &mut Vec<Value>, local: Option<usize>, argc: usize, id: FastMethod) -> bool {
    let at = buf.len() - argc;
    let (below, args) = buf.split_at_mut(at);
    // リストの変数へ数・文字列を足す `xs.append(v)` は、結果（`None`）を受け渡さずに引数の場所へ置く（speed_plan.md 3-3・
    // `method_fast` と同じ結果。数・文字列は写さずに入る。⚠ `copy_stats` の計測では入口を数えるので通らない）
    if let (FastMethod::Append, Some(i), [v]) = (id, local, &mut *args) {
        if let (Value::List(items), true) = (&below[i], !cfg!(feature = "copy_stats") && Interpreter::is_plain_scalar(v)) {
            // 配列に入らない値（型の穴）は名前の入口へ（そちらがエラーにする）。値はそのまま
            if let Err(back) = items.borrow_mut().try_push(std::mem::replace(v, Value::None)) {
                *v = back;
                return false;
            }
            return true;
        }
    }
    let Some(r) = interp.method_fast(id, &below[local.unwrap_or(at.wrapping_sub(1))], args) else { return false };
    buf.truncate(if local.is_some() { at } else { at - 1 });
    buf.push(r);
    true
}

/// `Op::CallMethod` / `Op::CallMethodLocal` の本体。`local` は frame から直接読むレシーバの位置（`None` ならスタックの引数の下）。
/// ⚠ `exec_op` は `#[inline(always)]` なのでここに置く（2 つのアームに展開すると、メソッドを呼ばない命令まで遅くなった・
///   speed_plan.md 2-4）。
/// 戻り値は呼ばれる側の段を積んだか（`FRAMES` のときだけ真になりうる・[`Flow::Enter`]）。
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn call_method_op<const FRAMES: bool>(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    cells: &[std::rc::Rc<std::cell::RefCell<Value>>],
    local: Option<usize>,
    name_idx: u32,
    argc: usize,
    mut_mask: u32,
    node_id: &u32,
) -> Result<bool, String> {
    let split = buf.len() - argc;
    // IC の当たる単一のメソッドを位置引数だけで呼ぶなら、引数の配列を作らずに呼ぶ（speed_plan.md 3-1）。外れたら何も変えずに下へ
    let recv_at = local.unwrap_or(split - 1);
    if FRAMES && matches!(buf[recv_at], Value::Instance(_)) {
        // 同じループの中で呼ばれる側の段を積む（コールスタック）
        let r = interp.vm_enter_method(
            buf,
            recv_at,
            local.is_none(),
            &chunk.names[name_idx as usize],
            split,
            mut_mask,
            crate::vm::op::recv_is_mut(mut_mask, argc),
            *node_id,
            &chunk.attr_caches[name_idx as usize],
            chunk.method_fns.get(name_idx as usize),
        );
        match r {
            Ok(EnterCall::Entered) => return Ok(true),
            Ok(EnterCall::Done) => return Ok(false),
            Ok(EnterCall::NotTaken) => {}
            Err(e) => {
                buf.truncate(if local.is_none() { split - 1 } else { split });
                return Err(e);
            }
        }
    } else if FRAMES && local.is_none() && matches!(buf[recv_at], Value::Namespace(_)) {
        // `m.f(..)`: Arrow のモジュールの関数なら、ふつうの関数の呼び出しとして段を積む（speed_plan.md 3-10）
        match interp.vm_enter_module_fn(buf, split, &chunk.names[name_idx as usize], mut_mask, *node_id, chunk.ns_fns.get(name_idx as usize)) {
            Ok(EnterCall::Entered) => return Ok(true),
            Ok(EnterCall::Done) => return Ok(false),
            Ok(EnterCall::NotTaken) => {}
            Err(e) => {
                buf.truncate(split - 1);
                return Err(e);
            }
        }
    } else if !FRAMES {
        let (head, args) = buf.split_at_mut(split);
        if matches!(head[recv_at], Value::Instance(_)) {
            let r = interp.try_call_method_direct(
                &mut head[recv_at],
                local.is_none(),
                &chunk.names[name_idx as usize],
                args,
                mut_mask,
                crate::vm::op::recv_is_mut(mut_mask, argc),
                *node_id,
                &chunk.attr_caches[name_idx as usize],
            );
            let done = !matches!(r, Ok(None));
            if done {
                buf.truncate(if local.is_none() { split - 1 } else { split });
            }
            match r {
                Ok(Some(v)) => {
                    buf.push(v);
                    return Ok(false);
                }
                Ok(None) => {}
                Err(e) => return Err(e),
            }
        }
    }
    // ⚠ `split_off` で一度 `Vec` に出すと、`evaled` と合わせて呼び出しのたびに 2 回確保する（pandas_import_plan.md の 4-2）
    // 並びは領域から取る（6-3）
    let mut evaled = interp.take_evaled_buf();
    evaled.extend(buf.drain(split..).enumerate().map(|(i, v)| (None, v, crate::vm::op::arg_is_mut(mut_mask, i))));
    let _disjoint = note_disjoint_args(interp, mut_mask, &evaled, *node_id);
    // レシーバは呼び先の `self` として所有権が要るので、frame から読むときも clone は避けられないが、
    // `LoadLocal` の op ディスパッチと push/pop は省ける。
    let obj = match local {
        Some(at) => buf[at].clone(),
        None => buf.pop().unwrap(),
    };
    // メソッドはツリーウォークと同じく call_span=None（degraded フレームで一致）。
    let name = &chunk.names[name_idx as usize];
    interp.check_let_method_args(&obj, name, &evaled)?;
    let may_hold_native = !chunk.wb_targets.is_empty() && matches!(obj, Value::Namespace(_) | Value::Instance(_) | Value::Class(_));
    let r = if let Some((fn_ref, wb)) = may_hold_native.then(|| wb_native_method(interp, chunk, &obj, name, node_id)).flatten() {
        // native の `mut` ポインタ書き戻し（#48）。`mod.func(mut x)` と、フィールドに入れた関数（open_bugs.md の #169）の形はここに来る。
        let (vals, flags) = interp.native_positional(&fn_ref, evaled)?;
        let mut out = Vec::new();
        let r = interp.dispatch_native_evaled_wb(&fn_ref, vals, &flags, wb.mask, &mut out)?;
        apply_writeback(interp, chunk, buf, base, cells, wb, out)?;
        r
    } else if matches!(obj, Value::Instance(_)) {
        interp.call_instance_method_evaled(
            obj, name, evaled,
            Some(&chunk.attr_caches[name_idx as usize]), None,
            crate::vm::op::recv_is_mut(mut_mask, argc),
        )?
    } else {
        interp.vm_method_call_other(obj, name, evaled, *node_id, chunk)?
    };
    buf.push(r);
    Ok(false)
}

/// `Op::CallKw` で関数の値を呼ぶとき、宣言の順の位置引数に並べ直してコールスタックに積む（speed_plan.md 3-10・`run_normal` だけ）。
/// 積んだら `Flow::Enter`、積まずに呼び終えたら `Flow::NextAfterCall`、載らなければ何も変えずに `None`（呼ぶ側は汎用の経路へ）。
/// ⚠ `exec_op` は `#[inline(always)]` なのでここに置く（アームに展開すると、名前つき引数を使わない命令まで遅くなりうる・vm-pitfalls §2）。
#[inline(never)]
pub(super) fn call_kw_frames(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, kw_idx: u32) -> Result<Option<Flow>, String> {
    let kc = &chunk.kw_calls[kw_idx as usize];
    let split = buf.len() - kc.argc as usize;
    // 引数を照らす呼び出し（`KwCall::untyped`）は汎用の経路へ
    if kc.untyped || !matches!(buf[split - 1], Value::Function(_)) {
        return Ok(None);
    }
    let span = &chunk.spans[kc.span_idx as usize];
    match interp.vm_enter_fn_shaped(buf, split, kc.mut_mask, kc.span_idx, Some(span), Some(kc)) {
        Ok(EnterCall::Entered) => Ok(Some(Flow::Enter)),
        Ok(EnterCall::Done) => Ok(Some(Flow::NextAfterCall)),
        Ok(EnterCall::NotTaken) => Ok(None),
        Err(e) => {
            buf.truncate(split - 1);
            Err(e)
        }
    }
}

/// `Op::CallMethodKw` で IC の当たるメソッドを呼ぶとき、並べ直してコールスタックに積む（[`call_kw_frames`] のメソッド版）。
#[inline(never)]
pub(super) fn call_method_kw_frames(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, kw_idx: u32) -> Result<Option<Flow>, String> {
    let kc = &chunk.kw_calls[kw_idx as usize];
    let split = buf.len() - kc.argc as usize;
    if kc.untyped || !matches!(buf[split - 1], Value::Instance(_)) {
        return Ok(None);
    }
    let name = &chunk.names[kc.name_idx as usize];
    match interp.vm_enter_method_kw(buf, split, name, kc, &chunk.attr_caches[kc.name_idx as usize], chunk.method_fns.get(kc.name_idx as usize)) {
        Ok(EnterCall::Entered) => Ok(Some(Flow::Enter)),
        Ok(EnterCall::Done) => Ok(Some(Flow::NextAfterCall)),
        Ok(EnterCall::NotTaken) => Ok(None),
        Err(e) => {
            buf.truncate(split - 1);
            Err(e)
        }
    }
}

/// `Op::CallType` の高速パス: 利用者の束縛が無く、結果が決まる値なら、スタックの頂上を変換した値に置き換えて真。
#[inline(never)]
pub(super) fn call_type_fast(interp: &Interpreter, buf: &mut [Value], id: FastBuiltin) -> bool {
    if interp.fast_builtin_is_shadowed(id) {
        return false;
    }
    let Some(top) = buf.last_mut() else { return false };
    // 数どうしの変換は、番号の振り分けを通らずにその場で（いちばん軽い形）
    let r = match (id, &*top) {
        (FastBuiltin::Float, Value::Int(n)) => Value::Float(*n as f64),
        (FastBuiltin::Int, Value::Float(f)) => Value::Int(*f as i64),
        _ => match interp.builtin_fast(id, std::slice::from_ref(top)) {
            Some(r) => r,
            None => return false,
        },
    };
    *top = r;
    true
}

/// `Op::CallType` の残り: エラー・特殊メソッド・珍しい型（`call_type_by_name_evaled`）と、大域に利用者の束縛があるとき
/// （`Op::Call` と同じ手順でそれを呼ぶ）。
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn call_type_slow(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    cells: &[std::rc::Rc<std::cell::RefCell<Value>>],
    id: FastBuiltin,
    name_idx: u32,
    mut_mask: u32,
    span_idx: u32,
    node_id: u32,
) -> Result<(), String> {
    let name = &chunk.names[name_idx as usize];
    let arg = buf.pop().expect("one argument");
    if !interp.fast_builtin_is_shadowed(id) {
        let r = interp.call_fast_builtin_slow(id, vec![arg])?;
        buf.push(r);
        return Ok(());
    }
    let callee = interp.vm_load_name(name).ok_or_else(|| format!("NameError: '{name}' is not defined"))?;
    let mut evaled = interp.take_evaled_buf();
    evaled.push((None, arg, mut_mask & 1 == 1));
    let _disjoint = note_disjoint_args(interp, mut_mask, &evaled, node_id);
    interp.check_let_args(&callee, &evaled)?;
    let r = match &callee {
        Value::NativeFunction(fn_ref) => {
            let fn_ref = fn_ref.clone();
            native_call_with_wb(interp, chunk, buf, base, cells, &fn_ref, evaled, &node_id)?
        }
        _ => interp.call_value_evaled(callee, evaled, name, Some(chunk.spans[span_idx as usize].clone()), node_id)?,
    };
    buf.push(r);
    Ok(())
}

/// 呼び出しに「重ならない引数」のフラグがあれば（[`crate::vm::op::MASK_DISJOINT_INFO`]）、束縛が見られるように
/// インタープリタへ置く（copy_alloc_speed_plan.md 4-6）。返すガードが落ちるとき（呼び出しの終わり・エラーでも）に消す。
/// ⚠ フラグは**この呼び出しの評価済みの引数の配列**（ポインタ）と対で置く。束縛は並びのポインタが同じときだけ使うので、
///   途中で走るほかの呼び出し（特殊メソッド・組み込みが呼ぶ関数）には当たらない。
/// ⚠ `exec_op` は `#[inline(always)]` なので、ここは判定 1 つだけにして本体を外に出す。
#[inline(always)]
fn note_disjoint_args(
    interp: &mut Interpreter,
    mut_mask: u32,
    evaled: &[(Option<String>, Value, bool)],
    node_id: u32,
) -> Option<DisjointArgsGuard> {
    if mut_mask & crate::vm::op::MASK_DISJOINT_INFO == 0 {
        return None;
    }
    Some(note_disjoint_args_slow(interp, mut_mask, evaled, node_id))
}

#[inline(never)]
fn note_disjoint_args_slow(
    interp: &mut Interpreter,
    mut_mask: u32,
    evaled: &[(Option<String>, Value, bool)],
    node_id: u32,
) -> DisjointArgsGuard {
    // 引数が少ない呼び出しは、コンパイラがフラグを `mut_mask` に詰めている（`evaled` は命令の引数そのもの・call_speed_plan.md 7-2）
    let disjoint = match crate::vm::op::packed_disjoint(mut_mask, evaled.len()) {
        Some(d) => {
            debug_assert_eq!(d, interp.annotations.disjoint_args(node_id) & ((1u32 << evaled.len()) - 1), "packed disjoint_args of node {node_id}");
            d
        }
        None => interp.annotations.disjoint_args(node_id),
    };
    interp.pending_disjoint = (evaled.as_ptr() as usize, disjoint);
    DisjointArgsGuard(interp as *mut Interpreter)
}

/// [`note_disjoint_args`] が置いたフラグを、呼び出しを抜けるときに消す。
struct DisjointArgsGuard(*mut Interpreter);

impl Drop for DisjointArgsGuard {
    fn drop(&mut self) {
        // SAFETY: ガードは `exec_op` の 1 つの命令の中だけで生き、その間 `interp` は生きている
        unsafe { (*self.0).pending_disjoint = (0, 0) };
    }
}

/// `Op::Call` の本体（スタックは `[callee, arg0, .., argN-1]`）。`CallLocal` / `CallGlobal` の外れの経路（[`call_local_slow`] /
/// [`call_global_slow`]）も関数の値を引数の下に差し込んでからここへ来る（call_speed_plan.md 3-1）。
#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(super) fn call_op<const FRAMES: bool>(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    cells: &[Rc<RefCell<Value>>],
    argc: u16,
    mut_mask: u32,
    name_idx: u32,
    span_idx: u32,
    node_id: &u32,
) -> Result<Flow, String> {
    let n = argc as usize;
    let split = buf.len() - n;
    // 関数の値を位置引数だけで呼ぶなら、引数の配列を作らずに呼ぶ（speed_plan.md 3-1）。`FRAMES` なら同じループの中で
    // 呼ばれる側の段を積む（コールスタック）。外れたら何も変えずに下の汎用の経路へ
    if FRAMES && matches!(buf[split - 1], Value::Function(_)) {
        let span = &chunk.spans[span_idx as usize];
        match interp.vm_enter_fn::<false>(buf, split - 1, split, mut_mask, *node_id, span_idx, Some(span)) {
            Ok(EnterCall::Entered) => return Ok(Flow::Enter),
            Ok(EnterCall::Done) => return Ok(Flow::NextAfterCall),
            Ok(EnterCall::NotTaken) => {}
            Err(e) => {
                buf.truncate(split - 1);
                return Err(e);
            }
        }
    }
    let (head, args) = buf.split_at_mut(split);
    if let (false, Value::Function(fv)) = (FRAMES, &head[split - 1]) {
        let span = &chunk.spans[span_idx as usize];
        match interp.try_call_fn_direct(fv.rc(), args, mut_mask, *node_id, span) {
            Ok(Some(r)) => {
                buf.truncate(split - 1);
                buf.push(r);
                return Ok(Flow::NextAfterCall);
            }
            Ok(None) => {}
            Err(e) => {
                buf.truncate(split - 1);
                return Err(e);
            }
        }
    }
    call_general(interp, chunk, buf, base, cells, split, None, mut_mask, name_idx, span_idx, node_id)
}

/// `Op::Call` の汎用の経路（引数の配列を作って `call_value_evaled` / ネイティブの関数で呼ぶ）。`callee` が `None` なら呼ぶオブジェクトは引数の
/// すぐ下（`Op::Call`）、`Some` なら積み場に無い（`Op::CallGlobal` の外れの経路・call_speed_plan.md 3-1）。
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn call_general(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    cells: &[Rc<RefCell<Value>>],
    split: usize,
    callee: Option<Value>,
    mut_mask: u32,
    name_idx: u32,
    span_idx: u32,
    node_id: &u32,
) -> Result<Flow, String> {
    // クラスの生成（合成した `__init__`）は引数の配列を作らずに積み場から作る（speed_plan.md 3-5）。⚠ ここに置くのは種類の判定だけ
    //   （本体は `#[inline(never)]` の外の関数・`bool` を返す）
    let class_callee = match &callee {
        Some(c) => matches!(c, Value::Class(_)),
        None => matches!(buf[split - 1], Value::Class(_)),
    };
    if class_callee && construct_from_stack_op(interp, chunk, buf, base, cells, split, callee.as_ref(), mut_mask, *node_id)? {
        return Ok(Flow::NextAfterCall);
    }
    // ⚠ `split_off` で一度 `Vec` に出すと、`evaled` と合わせて呼び出しのたびに 2 回確保する
    //   （`CallMethodLocal` と同じ・copy_alloc_speed_plan.md 6-3）。引数を取り出してから呼ぶオブジェクトを取る
    let mut evaled = interp.take_evaled_buf();
    evaled.extend(buf.drain(split..).enumerate().map(|(i, v)| (None, v, crate::vm::op::arg_is_mut(mut_mask, i))));
    let callee = match callee {
        Some(c) => c,
        None => buf.pop().unwrap(),
    };
    interp.check_let_args(&callee, &evaled)?;
    let _disjoint = note_disjoint_args(interp, mut_mask, &evaled, *node_id);
    // native の `mut` ポインタ書き戻し（#48）。
    //
    // ⚠⚠ ここに置いてよいのは **discriminant 1 個の判定だけ**。`exec_op` は
    // `#[inline(always)]` なので、副表の `is_empty()`／ハッシュ引き／`has_writeback()`
    // （`ptr_params` の線形走査）をここへ展開すると、**native を 1 度も呼ばない
    // Chunk のホットループまで巻き添えで遅くなる**（実測: `fn_call` / `closure_call` /
    // `block_expr` が 0.91x。`f(mut x)` は普通に書かれるので副表はまず空にならない）。
    // 判定の残りと本体は `#[inline(never)]` の `native_call_with_wb` に置く。
    if let Value::NativeFunction(fn_ref) = &callee {
        // 計測（`--features prof`）: 呼び先本体を `Call` と別バケットにする。
        #[cfg(feature = "prof")]
        crate::prof::note_native_callee();
        let fn_ref = fn_ref.clone();
        let r = native_call_with_wb(
            interp, chunk, buf, base, cells, &fn_ref, evaled, node_id,
        )?;
        buf.push(r);
        return Ok(Flow::NextAfterCall);
    }
    // 呼び出し元名・位置をトレースバック用に渡す（V-E）。
    // `node_id` は FFI 境界検査の宣言型キー（#22-b）。
    let r = interp.call_value_evaled(
        callee,
        evaled,
        &chunk.names[name_idx as usize],
        Some(chunk.spans[span_idx as usize].clone()),
        *node_id,
    )?;
    buf.push(r);
    Ok(Flow::NextAfterCall) // #1: 呼び出し中に debug が始まった可能性を拾う
}

/// [`call_general`] の呼ぶオブジェクトがクラスのとき（speed_plan.md 3-5）: 合成した `__init__` の直接格納で作れるなら、積み場の引数（`buf[split..]`）
/// から作って、引数と呼ぶオブジェクト（`callee` が `None` なら引数のすぐ下）を降ろし、作った値を積む。作れないなら何も変えずに偽
/// （汎用の経路が引数の配列を作って `instantiate_evaled` へ）。エラーのときも引数と呼ぶオブジェクトは降ろす（汎用の経路と同じ）。
/// ⚠ 以前は汎用の経路で、引数の配列の組み立て（6〜14%）・`call_value_evaled` の振り分け・計画の表引きを毎回通っていた。
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn construct_from_stack_op(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    cells: &[Rc<RefCell<Value>>],
    split: usize,
    callee: Option<&Value>,
    mut_mask: u32,
    node_id: u32,
) -> Result<bool, String> {
    let Value::Class(cls) = callee.unwrap_or(&buf[split - 1]) else { return Ok(false) };
    let cls = cls.clone();
    let origins = overwritten::arg_origins(interp, chunk, buf, base, cells, split, node_id);
    let r = match interp.construct_from_stack(cls.rc(), &mut buf[split..], mut_mask, origins) {
        Some(r) => r,
        None if origins.overwritten | origins.proven == 0 => return Ok(false),
        // 手で書いた `__init__`: 引数の出どころを渡して、汎用の経路と同じ手順で呼ぶ（open_bugs.md の #58）
        None => {
            let mut evaled = interp.take_evaled_buf();
            evaled.extend(buf.drain(split..).enumerate().map(|(i, v)| (None, v, crate::vm::op::arg_is_mut(mut_mask, i))));
            let _disjoint = note_disjoint_args(interp, mut_mask, &evaled, node_id);
            interp.instantiate_evaled_from(cls.rc().clone(), evaled, origins)
        }
    };
    buf.truncate(if callee.is_some() { split } else { split - 1 });
    buf.push(r?);
    Ok(true)
}

/// `Op::CallLocal` が段を積めなかったとき（関数でない値・既定値を省いた呼び出し・近道に載らない関数・`FRAMES` が偽）: 関数の値を
/// 引数の下に差し込み、`Op::Call` と同じ経路で呼ぶ（`LoadLocal(slot); ..; Call(..)` と同じ結果）。戻り値は段を積んだか。
/// ⚠⚠ 戻り値を `Result<Flow, String>` にしないこと（call_speed_plan.md 3-1）。`run_normal` のアームが外の関数の `Result<Flow, String>`
///   をそのまま返す形にすると、ループの状態（命令の位置など）がレジスタから枠へ追い出され、呼び出しの無い命令まで遅くなった
///   （空のループ 23.4 → 34.4 ns）。`call_method_op` と同じく `bool` を返し、`Flow` はアームの中で作る。
#[inline(never)]
pub(super) fn call_local_slow<const FRAMES: bool>(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    cells: &[Rc<RefCell<Value>>],
    op: &Op,
) -> Result<bool, String> {
    let &Op::CallLocal(slot, argc, name_idx, mut_mask, span_idx, ref node_id) = op else { unreachable!("call_local_slow: {op:?}") };
    let split = buf.len() - argc as usize;
    let callee = buf[base + slot as usize].clone();
    buf.insert(split, callee);
    match call_op::<FRAMES>(interp, chunk, buf, base, cells, argc, mut_mask, name_idx as u32, span_idx, node_id)? {
        Flow::Enter => Ok(true),
        Flow::NextAfterCall => Ok(false),
        _ => unreachable!("call_op returns Enter or NextAfterCall"),
    }
}

/// `Op::CallGlobal` が段を積めなかったとき（初回のキャッシュの外れ・関数でない値・近道に載らない関数・`FRAMES` が偽）:
/// `Op::LoadGlobal` と同じ手順で大域を引き（キャッシュの充填・組み込みの値・`NameError` の文言まで同じ）、`Op::Call` と同じ経路で
/// 呼ぶ。戻り値は段を積んだか（⚠ [`call_local_slow`] と同じく `bool` を返す）。
/// ⚠ 名前は引数の評価の後に引く。コンパイラは引数が定数と局所変数の読み出しだけの呼び出しにだけ `CallGlobal` を出すので、
///   `LoadGlobal` を先に読んだときと同じ値・同じエラーになる（`Compiler::compile_global_call`）。
#[inline(never)]
pub(super) fn call_global_slow<const FRAMES: bool>(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    cells: &[Rc<RefCell<Value>>],
    op: &Op,
) -> Result<bool, String> {
    let &Op::CallGlobal(argc, name_idx, cache_idx, mut_mask, span_idx, ref node_id) = op else { unreachable!("call_global_slow: {op:?}") };
    let cache = &chunk.global_caches[cache_idx as usize];
    let epoch = interp.vm_slot_epoch();
    let hit = cache.get(epoch).and_then(|idx| interp.vm_global_by_slot(idx));
    let callee = match hit {
        Some(v) => v,
        None => {
            let name = &chunk.names[name_idx as usize];
            match interp.vm_global_slot_of(name) {
                Some(idx) => {
                    cache.fill(epoch, idx as u32);
                    interp.vm_global_by_slot(idx).ok_or_else(|| format!("NameError: '{name}' is not defined"))?
                }
                None => interp.builtin_value(name).ok_or_else(|| format!("NameError: '{name}' is not defined"))?,
            }
        }
    };
    let split = buf.len() - argc as usize;
    // 関数でない値（クラス・ネイティブの関数など）は段を積まないので、差し込まずに汎用の経路へ渡す
    let flow = if !matches!(callee, Value::Function(_)) {
        call_general(interp, chunk, buf, base, cells, split, Some(callee), mut_mask, name_idx as u32, span_idx, node_id)?
    } else {
        buf.insert(split, callee);
        call_op::<FRAMES>(interp, chunk, buf, base, cells, argc, mut_mask, name_idx as u32, span_idx, node_id)?
    };
    match flow {
        Flow::Enter => Ok(true),
        Flow::NextAfterCall => Ok(false),
        _ => unreachable!("call_op returns Enter or NextAfterCall"),
    }
}
