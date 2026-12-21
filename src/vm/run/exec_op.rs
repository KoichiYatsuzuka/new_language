// vm/run/exec_op.rs — 1 命令の実行（`exec_op`）と、そこから呼ぶグローバルの読み出し・引数のフラグ。

use super::*;
use crate::interpreter::ops::item_fast::{char_at, class_member_fast, contains_fast, eq_fast, item_fast, list_slice_fast, slice_bound_fast, slice_fast};
use crate::interpreter::{FastBuiltin, FastMethod, KeyRef};
use crate::interpreter::{range_bounds, range_has};
use crate::shared_text::SharedText;

/// 単一命令を実行し、制御フローを返す。エラーは `Err` で返し、`run` がハンドラスタックへ回す。
///
/// ⚠ `#[inline(always)]`: 呼び出し元が `run` と `run_stepping` の **2 つ**になった時点で
/// `#[inline]` だけではインライン展開されなくなり、**通常経路が 3〜5% 退行した**（#1 で実測）。
/// バイトコードは byte-identical だったので、原因は生成コードではなくインライン判断だと特定できた。
///
/// ⚠ **重い op の本体はここに書かず `#[inline(never)]` の関数へ出す**（#10-b で実測）。
/// この関数は全呼び出し元へ展開されるので、その op を使わない Chunk まで巻き添えで遅くなる。
/// `Chunk::global_refs[gi]` のグローバルを読む（#70）。
///
/// ⚠⚠ **`Op::LoadGlobal` と完全に同じ手順**でなければならない — 索引キャッシュのヒット判定、
/// 失効時の名前引きフォールバック、`NameError` の文言まで。違えると
/// 「融合したときだけ挙動が変わる」という最悪の形になる。
///
/// ⚠ `exec_op` は `#[inline(always)]` なので**アームに重い本体を書かない**（#10-b）。
/// ここは `#[inline]` に留めて、ミス経路が展開されないようにしてある。
/// 索引キャッシュが**当たっているとき限定**で、グローバルの `i64` を clone せずに読む（#70）。
///
/// ⚠ キャッシュミス時は解決を**しない**（`None` を返す）。解決とキャッシュ充填は
/// `load_global_ref` の 1 箇所に閉じておきたいため — 2 箇所で埋めると
/// 「どちらが埋めたか」で `NameError` の出方が変わりうる。
#[inline]
fn cached_global_int(interp: &Interpreter, chunk: &Chunk, gi: u32) -> Option<i64> {
    let (_, cache) = &chunk.global_refs[gi as usize];
    let idx = cache.get(interp.vm_slot_epoch())?;
    interp.vm_global_int_by_slot(idx)
}

#[inline]
fn load_global_ref(
    interp: &mut Interpreter,
    chunk: &Chunk,
    gi: u32,
) -> Result<Value, String> {
    let (ni, cache) = &chunk.global_refs[gi as usize];
    let epoch = interp.vm_slot_epoch();
    if let Some(idx) = cache.get(epoch) {
        if let Some(v) = interp.vm_global_by_slot(idx) {
            return Ok(v);
        }
        // 想定外（index 失効）は名前引きへフォールバック。
    }
    let name = &chunk.names[*ni as usize];
    match interp.vm_global_slot_of(name) {
        Some(idx) => {
            cache.fill(epoch, idx as u32);
            interp
                .vm_global_by_slot(idx)
                .ok_or_else(|| format!("NameError: '{name}' is not defined"))
        }
        // 束縛が無ければ組み込みの値（名前の探索の最後の段・タスク 1-7・`Op::LoadGlobal` と同じ）。
        None => interp
            .builtin_value(name)
            .ok_or_else(|| format!("NameError: '{name}' is not defined")),
    }
}

/// `Op::CallBuiltin` の本体。⚠ `exec_op` は `#[inline(always)]` なのでここに置く。
///
/// #15d: グローバルに同名のユーザー束縛があれば組み込みではなくそちらを呼ぶ。ローカルのシャドウはコンパイル時に
/// `slots.contains_key` で除外済みなので、実行時に見るのはグローバルだけでよい。番号を持つ組み込みは、束縛の有無をビット
/// 1 つで見て、引数の配列を借りたまま計算する（speed_plan.md 2-13）。ほか・エラーは名前の入口へ
/// （本体はネイティブコードの組み込み呼び出しと共有する・native_object_access_plan.md 1-3）。
#[inline(never)]
fn call_builtin_op(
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
fn call_builtin1_op(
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
fn call_method_fast(interp: &Interpreter, buf: &mut Vec<Value>, local: Option<usize>, argc: usize, id: FastMethod) -> bool {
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
fn call_method_op<const FRAMES: bool>(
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
    let r = if matches!(obj, Value::Instance(_)) {
        interp.call_instance_method_evaled(
            obj, name, evaled,
            Some(&chunk.attr_caches[name_idx as usize]), None,
            crate::vm::op::recv_is_mut(mut_mask, argc),
        )?
    } else if let Some((fn_ref, wb)) = (matches!(obj, Value::Namespace(_)))
        .then(|| wb_native_method(chunk, &obj, name, node_id))
        .flatten()
    {
        // native の `mut` ポインタ書き戻し（#48）。`mod.func(mut x)` の形はここに来る。
        let (vals, flags) = interp.native_positional(&fn_ref, evaled)?;
        let mut out = Vec::new();
        let r = interp.dispatch_native_evaled_wb(&fn_ref, vals, &flags, wb.mask, &mut out)?;
        apply_writeback(interp, chunk, buf, base, cells, wb, out)?;
        r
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
fn call_kw_frames(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, kw_idx: u32) -> Result<Option<Flow>, String> {
    let kc = &chunk.kw_calls[kw_idx as usize];
    let split = buf.len() - kc.argc as usize;
    if !matches!(buf[split - 1], Value::Function(_)) {
        return Ok(None);
    }
    let span = &chunk.spans[kc.span_idx as usize];
    match interp.vm_enter_fn_shaped(buf, split, kc.mut_mask, &chunk.names[kc.name_idx as usize], kc.span_idx, Some(span), Some(kc)) {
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
fn call_method_kw_frames(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, kw_idx: u32) -> Result<Option<Flow>, String> {
    let kc = &chunk.kw_calls[kw_idx as usize];
    let split = buf.len() - kc.argc as usize;
    if !matches!(buf[split - 1], Value::Instance(_)) {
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

/// `Op::SetAttr` の本体（speed_plan.md 3-2）。値が数・文字列（`is_plain_scalar`）で IC が当たれば、汎用の経路（`attr_assign_ic` →
/// `attr_assign_inner` の命中の経路）と同じ確かめ（フィールドの可変性・不変のインスタンスの未初期化のスロット・宣言の型）で
/// `store_field_checked` に渡す。汎用の経路との違いは、格納のためのコピー（`copy_for_store`）を呼ばないことだけで、数・文字列は
/// 写しても同じ値なので結果は同じ（診断の数え方も同じにする）。外れたら汎用の経路。
/// ⚠ `exec_op` は `#[inline(always)]` なのでここに置く（アームに展開しない・vm-pitfalls §2）。
#[inline(never)]
fn set_attr_op(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, name_idx: u32, cache_idx: u32) -> Result<(), String> {
    let value = buf.pop().unwrap();
    let obj = buf.pop().unwrap();
    let cache = &chunk.attr_caches[cache_idx as usize];
    let name = &chunk.names[name_idx as usize];
    let value = match set_attr_fast(&obj, name, cache, value) {
        Ok(r) => return r,
        Err(value) => value,
    };
    interp.attr_assign_ic(obj, name, value, Some(cache))
}

/// `Op::SetAttrLocal` の本体（`set_attr_op` と同じ・レシーバは frame から参照で読み、汎用の経路へ回すときだけ写す）。
#[inline(never)]
fn set_attr_local_op(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    slot: u16,
    name_idx: u32,
) -> Result<(), String> {
    let value = buf.pop().unwrap();
    let cache = &chunk.attr_caches[name_idx as usize];
    let name = &chunk.names[name_idx as usize];
    let value = match set_attr_fast(&buf[base + slot as usize], name, cache, value) {
        Ok(r) => return r,
        Err(value) => value,
    };
    let obj = buf[base + slot as usize].clone();
    interp.attr_assign_ic(obj, name, value, Some(cache))
}

/// `Op::ForIter` の 1 歩（`ForRange` の、数でないスロットの経路も同じ・speed_plan.md 3-8）: `buf[iter_idx]` の反復子を進め、要素を
/// `buf[target_idx]` へ束縛して真、尽きたら偽。`ip` は `for` の命令の位置（暗黙の束縛の検査が引く）。
#[inline(always)]
fn for_iter_next(
    interp: &mut Interpreter,
    chunk: &Chunk,
    ip: usize,
    buf: &mut [Value],
    iter_idx: usize,
    target_idx: usize,
) -> Result<bool, String> {
    // 高速パス: Generator（range/list/str/set/tuple/gen __iter__ の実体）は
    // index を直接進める（eval_method_call のディスパッチを丸ごと回避）。
    // メソッド呼び出しの Generator "next" アームと同一意味論。
    // ⚠⚠ **借用を握ったまま再開しない**（B13）。以前は `state.borrow_mut()` を
    //    握ったまま値を取っていた。中断を入れた今、その中で本体を走らせると
    //    `RefCell already mutably borrowed` で**プロセスごと落ちる**。
    //    ⇒ `Rc` だけ複製して借用を落としてから `gen_next` へ。
    let gen_rc = match &buf[iter_idx] {
        Value::Generator(state) => Some(state.clone()),
        _ => None, // 非 Generator（カスタムイテレータ）はフォールバック
    };
    let next: Option<Option<Value>> = match gen_rc {
        Some(state) => Some(interp.gen_next(&state)?),
        None => None,
    };
    match next {
        Some(Some(val)) => {
            // Python のオブジェクトを `mut` でないループ変数で受けたらエラー（D-11・普通の値は判別子を見るだけ）
            if matches!(val, Value::PyObject(_)) {
                for_target_check(interp, chunk, ip, &val)?;
            }
            set_slot(&mut buf[target_idx], val);
            Ok(true)
        }
        Some(None) => Ok(false),
        None => {
            // フォールバック: カスタムイテレータ等は .next() を呼ぶ。
            let iter = buf[iter_idx].clone();
            match interp.eval_method_call(iter, "next", &[], None) {
                Ok(item) => {
                    if matches!(item, Value::PyObject(_)) {
                        for_target_check(interp, chunk, ip, &item)?;
                    }
                    set_slot(&mut buf[target_idx], item);
                    Ok(true)
                }
                Err(ref e) if e.starts_with("EndOfIteration") => Ok(false),
                Err(e) => Err(e),
            }
        }
    }
}

/// 反復子の手元に並んでいる次の値を、ループ変数のスロットへ直接写す（speed_plan.md 3-7）。真なら 1 つ進めた。偽なら何もしていない
/// （並んでいる値が無い・Python のオブジェクト〔束縛の検査が要る〕・ほかの種類の反復子。呼ぶ側が汎用の経路で進める）。
/// ⚠ `gen_next` は値をメモリ経由で返すので、書いた直後の値を待つ。
#[inline(never)]
fn for_iter_ready(buf: &mut [Value], iter_idx: usize, target_idx: usize) -> bool {
    let Ok([Value::Generator(state), target]) = buf.get_disjoint_mut([iter_idx, target_idx]) else { return false };
    let Ok(mut state) = state.try_borrow_mut() else { return false };
    match state.values.get(state.index) {
        Some(Value::PyObject(_)) | None => return false,
        Some(_) => {}
    }
    let Some(v) = state.take_ready() else { return false };
    set_slot(target, v.clone());
    true
}

/// `Op::NewTypeValue` の本体（呼ぶ所に展開しない・2-9）: 頂上の `new_type` の値を、`steps` 段上の親の型の値に替える
/// （[`Interpreter::new_type_value`]）。
#[inline(never)]
fn new_type_value_top(interp: &Interpreter, buf: &mut [Value], steps: u8) -> Result<(), String> {
    let top = buf.last_mut().expect("NewTypeValue: 値がスタックに無い");
    let v = std::mem::replace(top, Value::None);
    *top = interp.new_type_value(v, steps)?;
    Ok(())
}

/// `Op::ResultInner` の本体（呼ぶ所に展開しない・open_bugs.md #31）: 頂上の `Ok(..)` / `Err(..)` を中の値に替える
/// （[`Interpreter::result_inner`]）。
#[inline(never)]
fn result_inner_top(interp: &Interpreter, buf: &mut [Value], ok: bool) -> Result<(), String> {
    let top = buf.last_mut().expect("ResultInner: 値がスタックに無い");
    let v = std::mem::replace(top, Value::None);
    *top = interp.result_inner(v, ok)?;
    Ok(())
}

/// `Op::UIntToInt` の本体（呼ぶ所に展開しない・open_bugs.md #1）: 頂上の `uint` の値を `int` の値に替える
/// （[`Interpreter::uint_to_int`]）。
#[inline(never)]
fn uint_to_int_top(interp: &Interpreter, buf: &mut [Value]) -> Result<(), String> {
    let top = buf.last_mut().expect("UIntToInt: 値がスタックに無い");
    let v = std::mem::replace(top, Value::None);
    *top = interp.uint_to_int(v)?;
    Ok(())
}

/// `Op::BuildListOf` の本体（呼ぶ所に展開しない・object_memory_plan.md 4-6）: 頂上の `n` 個を種類 `kind` の配列の `list` に替える。
#[inline(never)]
fn build_list_of_top(buf: &mut Vec<Value>, n: usize, kind: u8) {
    let data = crate::interpreter::ListData::take_top(buf, n, crate::ast::ListElemKind::from_u8(kind));
    buf.push(Value::List(crate::interpreter::ListRef::from_data(data)));
}

/// `Op::PackElems` の本体（呼ぶ所に展開しない・object_memory_plan.md 2-4 の ② / ③）: 頂上の `list` の要素・`dict` の値を種類 `kind` の
/// 配列に詰め直す。
#[inline(never)]
fn pack_elems_top(buf: &mut [Value], kind: u8) {
    let kind = crate::ast::ListElemKind::from_u8(kind);
    match buf.last() {
        Some(Value::List(list)) => list.borrow_mut().pack(kind),
        Some(Value::Dict(d)) => d.borrow_mut().pack_values(kind),
        _ => {}
    }
}

/// [`for_iter_next`] のアームに展開しない版（`ForRange` で利用者の `range` を回すときだけ通る）。
#[inline(never)]
fn for_iter_next_cold(
    interp: &mut Interpreter,
    chunk: &Chunk,
    ip: usize,
    buf: &mut [Value],
    iter_idx: usize,
    target_idx: usize,
) -> Result<bool, String> {
    for_iter_next(interp, chunk, ip, buf, iter_idx, target_idx)
}

/// `Op::ForIterPair` の本体（speed_plan.md 3-7）: 2 つの値を積んで真、尽きたら偽。
#[inline(never)]
fn for_iter_pair(
    interp: &mut Interpreter,
    chunk: &Chunk,
    ip: usize,
    buf: &mut Vec<Value>,
    iter_idx: usize,
    sink_idx: usize,
) -> Result<bool, String> {
    if let Value::Generator(state) = &buf[iter_idx] {
        let state = state.clone();
        if let Some(more) = interp.gen_next_pair(&state, buf)? {
            return Ok(more);
        }
    }
    if !for_iter_next(interp, chunk, ip, buf, iter_idx, sink_idx)? {
        return Ok(false);
    }
    unpack_tuple(buf, sink_idx, 0, 2)?;
    Ok(true)
}

/// `Op::DictItems` の本体（speed_plan.md 3-7）: 頂上が辞書なら反復子に置き換えて真。
#[inline(never)]
fn dict_items_iter(buf: &mut [Value]) -> bool {
    let Some(top) = buf.last_mut() else { return false };
    let Value::Dict(d) = &*top else { return false };
    let entries = d.borrow().all_pairs();
    *top = Interpreter::pair_iterator(crate::interpreter::PairSource::Items { entries, index: 0 });
    true
}

/// `Op::ForRangePrep` の本体（speed_plan.md 3-8）。`c` は数のスロットの先頭（`base + slot`）。
#[inline(never)]
fn for_range_prep(interp: &mut Interpreter, buf: &mut Vec<Value>, c: usize, argc: usize) -> Result<(), String> {
    let split = buf.len() - argc;
    if !interp.builtin_is_shadowed_global("range") {
        if let Ok((start, stop, step)) = range_bounds(&buf[split..]) {
            truncate_values(buf, split);
            set_slot(&mut buf[c], Value::Int(start));
            set_slot(&mut buf[c + 1], Value::Int(stop));
            set_slot(&mut buf[c + 2], Value::Int(step));
            return Ok(());
        }
    }
    // `CallBuiltin` + `GetIter` と同じ（利用者の `range` を呼ぶ・エラーの文言も同じ）
    let args = buf.split_off(split);
    let r = interp.call_builtin_by_name_evaled("range", args)?;
    let it = interp.make_for_iterator(r)?;
    set_slot(&mut buf[c], it);
    set_slot(&mut buf[c + 1], Value::None);
    set_slot(&mut buf[c + 2], Value::None);
    Ok(())
}

/// `Op::GetAttrLocal2`（`local[slot].a.b`）の本体（speed_plan.md 3-2）。両方の IC が当たり、`a` が値のボックスに入ったインスタンスなら、
/// 写さずに借用したまま `b` を読む。外れたら `GetAttrLocal(slot, a, a); GetAttr(b, b)` と同じ手順（[`get_attr_local_value`] →
/// [`get_attr_value`]）で読む。⚠ `exec_op` は `#[inline(always)]` なのでここに置く（アームに展開しない・vm-pitfalls §2）。
#[inline(never)]
fn get_attr_local2_op(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    slot: u16,
    a_idx: u32,
    b_idx: u32,
) -> Result<(), String> {
    // 積むのもここで行う（結果を返してアームで積むと、書いたばかりの値を読み直して止まる・[`write_field`]・call_speed_plan.md 4-4）
    buf.reserve(1);
    let n = buf.len();
    let p = buf.as_mut_ptr();
    // SAFETY: `GetAttrLocal` のアームと同じ（`n` 番のスロットは確保してあり、レシーバのスロットの参照と重ならない）
    let done = unsafe {
        'fast: {
            let Value::Instance(outer_rc) = &*p.add(base + slot as usize) else { break 'fast false };
            let outer = outer_rc.borrow();
            let Some((ia, _)) = outer.ic_slot(chunk.attr_caches[a_idx as usize].0.get(), || &chunk.names[a_idx as usize]) else {
                break 'fast false;
            };
            if outer.has_raw_layout() {
                break 'fast false;
            }
            let Some(field) = outer.field_ref(ia) else { break 'fast false };
            let Value::Instance(inner_rc) = &*field else { break 'fast false };
            let inner = inner_rc.borrow();
            let Some((ib, _)) = inner.ic_slot(chunk.attr_caches[b_idx as usize].0.get(), || &chunk.names[b_idx as usize]) else {
                break 'fast false;
            };
            write_field(&inner, ib, p.add(n))
        }
    };
    if done {
        // SAFETY: `n` 番のスロットに書いた
        unsafe { buf.set_len(n + 1) };
        return Ok(());
    }
    let mid = get_attr_local_value(interp, chunk, buf, base, slot, a_idx)?;
    let v = get_attr_value(interp, chunk, mid, b_idx)?;
    buf.push(v);
    Ok(())
}

/// `Op::GetAttrLocal(slot, n, n)` と同じ読み（IC の当たりの経路 → 外れたら `get_attr_val`）。`get_attr_local2_op` の外れの経路。
/// ⚠ `exec_op` の `GetAttrLocal` のアームと同じ手順を保つこと。
fn get_attr_local_value(interp: &mut Interpreter, chunk: &Chunk, buf: &[Value], base: usize, slot: u16, name_idx: u32) -> Result<Value, String> {
    let cache = &chunk.attr_caches[name_idx as usize];
    if let Value::Instance(inst_rc) = &buf[base + slot as usize] {
        let inst = inst_rc.borrow();
        if let Some((idx, _)) = inst.ic_slot(cache.0.get(), || &chunk.names[name_idx as usize]) {
            if let Some(fv) = inst.field_value(idx) {
                return Ok(fv);
            }
        }
    }
    let obj = buf[base + slot as usize].clone();
    interp.get_attr_val(obj, &chunk.names[name_idx as usize], Some(cache))
}

/// `Op::GetAttr(n, n)` と同じ読み（IC の当たりの経路 → クラスのメンバー → 外れたら `get_attr_val`）。`get_attr_local2_op` の外れの経路。
/// ⚠ `exec_op` の `GetAttr` のアームと同じ手順を保つこと。
fn get_attr_value(interp: &mut Interpreter, chunk: &Chunk, obj: Value, name_idx: u32) -> Result<Value, String> {
    let cache = &chunk.attr_caches[name_idx as usize];
    if let Value::Instance(inst_rc) = &obj {
        let inst = inst_rc.borrow();
        if let Some((idx, _)) = inst.ic_slot(cache.0.get(), || &chunk.names[name_idx as usize]) {
            if let Some(fv) = inst.field_value(idx) {
                return Ok(fv);
            }
        }
    }
    let name = &chunk.names[name_idx as usize];
    // `Color.GREEN` / `C.K`（2-16）
    if let Value::Class(cls) = &obj {
        if let Some(v) = class_member_fast(cls, name) {
            return Ok(v);
        }
    }
    interp.get_attr_val(obj, name, Some(cache))
}

/// 書きの IC の高速パス（`set_attr_op` / `set_attr_local_op` が共有する）: 値が数・文字列で IC が当たれば格納の結果（`Ok`）、
/// 外れたら値を返す（`Err`・何も変えていない）。
#[inline(always)]
fn set_attr_fast(obj: &Value, name: &str, cache: &crate::ast::AttrCache, value: Value) -> Result<Result<(), String>, Value> {
    if let (Value::Instance(inst_rc), true) = (obj, Interpreter::is_plain_scalar(&value)) {
        let mut inst = inst_rc.borrow_mut();
        if let Some((idx, _)) = inst.ic_slot(cache.0.get(), || name) {
            crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Store, &value, true);
            let is_mutable = inst.class().field_mutability_vec.get(idx).copied().unwrap_or(true);
            return Ok(Interpreter::store_field_checked(&mut inst, idx, name, value, is_mutable));
        }
    }
    Err(value)
}

/// `Op::Subscript`。借りたまま読める形（リスト・辞書・組）は、容器とキーを写さない（speed_plan.md 2-15）。
#[inline(never)]
fn subscript_op(interp: &mut Interpreter, buf: &mut Vec<Value>) -> Result<(), String> {
    let top = buf.len() - 2;
    if let Some(c) = str_char_fast(&buf[top], &buf[top + 1]) {
        // SAFETY: 頂上は整数の鍵（持ち物が無いので捨てる処理は要らない）
        unsafe { buf.set_len(top + 1) };
        set_slot(&mut buf[top], Value::Str(c));
        return Ok(());
    }
    if let Some(v) = subscript_fast(&buf[top], &buf[top + 1]) {
        buf.pop();
        buf[top] = v;
        return Ok(());
    }
    let key = buf.pop().unwrap();
    let obj = buf.pop().unwrap();
    let v = interp.eval_subscript(obj, key)?;
    buf.push(v);
    Ok(())
}

/// `Op::SubscriptLocal` の本体（`subscript_op` と同じ高速パス → 汎用の経路・speed_plan.md 3-8）。`at` は容器のスロット。
/// ⚠ アームに展開しない（リストの経路だけアームに書いた版は、ほかの命令の配置が動いて基本の演算が 4〜10% 遅くなった）。
#[inline(never)]
fn subscript_local_op(interp: &mut Interpreter, buf: &mut Vec<Value>, at: usize) -> Result<(), String> {
    let top = buf.len() - 1;
    if let Some(c) = str_char_fast(&buf[at], &buf[top]) {
        // SAFETY: 頂上は整数の鍵（持ち物が無いので、捨てずに上書きしてよい）
        unsafe { std::ptr::write(&mut buf[top], Value::Str(c)) };
        return Ok(());
    }
    if let Some(v) = subscript_fast(&buf[at], &buf[top]) {
        set_slot(&mut buf[top], v);
        return Ok(());
    }
    let key = buf.pop().unwrap();
    let obj = buf[at].clone();
    let v = interp.eval_subscript(obj, key)?;
    buf.push(v);
    Ok(())
}

/// 文字列の 1 文字の添字（`Subscript` / `SubscriptLocal` の最初の経路）。鍵は整数。決まらなければ `None`。
/// ⚠ 結果（レジスタで返る `SharedText`）をスタックのスロットへ直接書くため、[`subscript_fast`] と分けている。`Option<Value>` で合流させると、
/// 値をスタックで組み立ててから 16 バイトずつ写し、書いた直後の値を待った（speed_plan.md 2-31・2-27 と同じ形）。
#[inline(always)]
fn str_char_fast(obj: &Value, key: &Value) -> Option<SharedText> {
    match (obj, key) {
        (Value::Str(s), Value::Int(i)) => char_at(s, *i),
        _ => None,
    }
}

/// 添字の読みの高速パス（`Subscript` / `SubscriptLocal` が共有する）: 借りたまま読める形。決まらなければ `None`。
#[inline(always)]
fn subscript_fast(obj: &Value, key: &Value) -> Option<Value> {
    item_fast(obj, KeyRef::of(key), Value::clone)
}

/// 判定の命令（[`Op::Test`] / [`Op::IsType`]）の結果: 次の命令が `JUMP_IF_FALSE` なら、真偽値を積まずにその分岐まで行う
/// （積んで取り出すのと同じ結果）。ほかは積む。
#[inline(always)]
fn branch_or_push(code: &[Op], ip: usize, buf: &mut Vec<Value>, answer: bool) -> Flow {
    if let Op::JumpIfFalse(t) = &code[ip + 1] {
        return Flow::Jump(if answer { ip + 2 } else { *t as usize });
    }
    ScalarImg::bool(answer).push(buf);
    Flow::Next
}

/// 命令の値の場所 `o` の値を借りる（`Stack` なら積み場の `at`）。借りて読めなければ `None`（[`load_operand`] で読む）。
#[inline(always)]
fn operand_ref<'v>(interp: &'v Interpreter, chunk: &'v Chunk, buf: &'v [Value], base: usize, o: Operand, at: usize) -> Option<&'v Value> {
    Some(match o {
        Operand::Stack => &buf[at],
        Operand::Local(s) => &buf[base + s as usize],
        Operand::Const(i) => &chunk.consts[i as usize],
        Operand::Member(i) => {
            let m = &chunk.global_members[i as usize];
            let slot = chunk.global_refs[m.global as usize].1.get(interp.vm_slot_epoch())?;
            return interp.class_member_at(slot, m.class_addr.get(), m.at.get() as usize);
        }
    })
}

/// 命令の値の場所 `o`（`Stack` は頂上を取り出す）の値。`Member` は `LoadGlobal` + `GetAttr` と同じ手順で読み、クラスのメンバー
/// （`class_member_fast`）だったら次から借りて読めるように覚える。
fn load_operand(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, base: usize, o: Operand) -> Result<Value, String> {
    Ok(match o {
        Operand::Stack => buf.pop().unwrap(),
        Operand::Local(s) => buf[base + s as usize].clone(),
        Operand::Const(i) => chunk.consts[i as usize].clone(),
        Operand::Member(i) => {
            let m = &chunk.global_members[i as usize];
            let obj = load_global_ref(interp, chunk, m.global)?;
            let Value::Class(cls) = &obj else { return get_attr_value(interp, chunk, obj, m.attr) };
            let name = &chunk.names[m.attr as usize];
            if let Some(v) = class_member_fast(cls, name) {
                if let Some(at) = cls.class_vars.get_index_of(name.as_str()).and_then(|at| u32::try_from(at).ok()) {
                    m.class_addr.set(cls.desc.addr());
                    m.at.set(at);
                }
                return Ok(v);
            }
            // `static mut` など（`get_attr_value` の外れの経路と同じ）
            interp.get_attr_val(obj, name, Some(&chunk.attr_caches[m.attr as usize]))?
        }
    })
}

/// `Op::IsType` の本体（speed_plan.md 3-14）。⚠ アームに展開しない（`subscript_local_op` と同じ理由）。
#[inline(never)]
fn is_type_op(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, base: usize, at: Operand, idx: u32) -> Result<bool, String> {
    let t = &chunk.type_tests[idx as usize];
    let name = &chunk.names[t.name as usize];
    let top = buf.len() - at.on_stack() as usize;
    let Some(v) = operand_ref(interp, chunk, buf, base, at, top) else {
        let v = load_operand(interp, chunk, buf, base, at)?;
        return Ok(interp.test_type(t, &v, name) != t.negated);
    };
    let answer = interp.test_type(t, v, name) != t.negated;
    if at.on_stack() {
        pop_drop(buf);
    }
    Ok(answer)
}

/// [`test_op`] の、借りたままでは決まらないとき: 値を読んで（左 → 右の順）`apply_binop_dyn`。
#[inline(never)]
fn test_slow(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, base: usize, op: &BinOp, a: Operand, b: Operand) -> Result<(), String> {
    debug_assert!(!(matches!(a, Operand::Member(_)) && b.on_stack()), "a member is read after the other operand");
    let l = if a.on_stack() { None } else { Some(load_operand(interp, chunk, buf, base, a)?) };
    let r = load_operand(interp, chunk, buf, base, b)?;
    let l = match l {
        Some(l) => l,
        None => buf.pop().unwrap(),
    };
    let v = interp.apply_binop_dyn(op, l, r)?;
    buf.push(v);
    Ok(())
}

/// `Op::Test` の本体（`==` / `!=` / `in` / `not in`・speed_plan.md 3-14）。2 つの値を**借りたまま**比べる・探す。決まらない形は、
/// 局所変数・定数を写し、積んだ値を降ろして `apply_binop_dyn`。
/// ⚠ アームに展開しない（`subscript_local_op` と同じ理由）。
#[inline(never)]
fn test_op(interp: &Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, base: usize, op: &BinOp, a: Operand, b: Operand) -> Option<bool> {
    let on_stack = a.on_stack() as usize + b.on_stack() as usize;
    let first = buf.len() - on_stack;
    let l = operand_ref(interp, chunk, buf, base, a, first);
    let r = operand_ref(interp, chunk, buf, base, b, first + a.on_stack() as usize);
    let fast = match (op, l, r) {
        (BinOp::In | BinOp::NotIn, Some(l), Some(r)) => contains_fast(r, KeyRef::of(l)).map(|found| found == matches!(op, BinOp::In)),
        (_, Some(l), Some(r)) => eq_fast(l, r).map(|eq| eq == matches!(op, BinOp::Eq)),
        _ => None,
    };
    if fast.is_some() {
        for _ in 0..on_stack {
            pop_drop(buf);
        }
    }
    fast
}


/// `Op::SubscriptSlice`（同上）。
#[inline(never)]
fn subscript_slice_op(interp: &mut Interpreter, buf: &mut Vec<Value>) -> Result<(), String> {
    let top = buf.len() - 4;
    if let [obj, b, e, s] = &buf[top..] {
        let bounds = (slice_bound_fast(b), slice_bound_fast(e), slice_bound_fast(s));
        if let (Some(b), Some(e), Some(s)) = bounds {
            // リストは結果のボックスをスタックのスロットへ直接書く（`list_slice_fast`・speed_plan.md 2-33）
            if let Value::List(items) = obj {
                if let Some(rc) = list_slice_fast(items, b, e, s.unwrap_or(1)) {
                    buf.truncate(top + 1);
                    set_slot(&mut buf[top], Value::List(rc));
                    return Ok(());
                }
            }
            if let Some(v) = slice_fast(obj, b, e, s.unwrap_or(1)) {
                buf.truncate(top + 1);
                buf[top] = v;
                return Ok(());
            }
        }
    }
    let step = buf.pop().unwrap();
    let end = buf.pop().unwrap();
    let begin = buf.pop().unwrap();
    let obj = buf.pop().unwrap();
    let key = interp.slice_from_values(begin, end, step)?;
    let v = interp.eval_subscript(obj, key)?;
    buf.push(v);
    Ok(())
}

/// `Op::SetIndex`（同上）。
#[inline(never)]
fn set_index_op(interp: &mut Interpreter, buf: &mut Vec<Value>) -> Result<(), String> {
    let value = buf.pop().unwrap();
    let top = buf.len() - 2;
    match interp.set_item_fast(&buf[top], &buf[top + 1], value) {
        Ok(()) => {
            buf.truncate(top);
            Ok(())
        }
        Err(value) => {
            let key = buf.pop().unwrap();
            let obj = buf.pop().unwrap();
            interp.eval_setitem(obj, key, value)
        }
    }
}

/// `Op::SetIndexLocal` の本体（`set_index_op` と同じ高速パス → 汎用の経路・speed_plan.md 3-8）。`at` は容器のスロット。
#[inline(never)]
fn set_index_local_op(interp: &mut Interpreter, buf: &mut Vec<Value>, at: usize) -> Result<(), String> {
    let key = buf.pop().unwrap();
    let value = buf.pop().unwrap();
    match interp.set_item_fast(&buf[at], &key, value) {
        Ok(()) => {
            drop_value(key);
            Ok(())
        }
        Err(value) => {
            let obj = buf[at].clone();
            interp.eval_setitem(obj, key, value)
        }
    }
}

/// `Op::CallType` の高速パス: 利用者の束縛が無く、結果が決まる値なら、スタックの頂上を変換した値に置き換えて真。
#[inline(never)]
fn call_type_fast(interp: &Interpreter, buf: &mut [Value], id: FastBuiltin) -> bool {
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
fn call_type_slow(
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
fn call_op<const FRAMES: bool>(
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
        match interp.vm_enter_fn::<false>(buf, split - 1, split, mut_mask, *node_id, &chunk.names[name_idx as usize], span_idx, Some(span)) {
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
        match interp.try_call_fn_direct(fv.rc(), args, mut_mask, *node_id, &chunk.names[name_idx as usize], span) {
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
    if class_callee && construct_from_stack_op(interp, buf, split, callee.as_ref(), mut_mask)? {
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
fn construct_from_stack_op(
    interp: &mut Interpreter,
    buf: &mut Vec<Value>,
    split: usize,
    callee: Option<&Value>,
    mut_mask: u32,
) -> Result<bool, String> {
    let Value::Class(cls) = callee.unwrap_or(&buf[split - 1]) else { return Ok(false) };
    let cls = cls.clone();
    let Some(r) = interp.construct_from_stack(cls.rc(), &mut buf[split..], mut_mask) else { return Ok(false) };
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
fn call_local_slow<const FRAMES: bool>(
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
fn call_global_slow<const FRAMES: bool>(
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

/// `FRAMES` は近道に載る Arrow の関数・メソッドの呼び出しを、同じループの中で段を積んで呼ぶか（[`Flow::Enter`]・`run_normal`
/// だけが真。speed_plan.md 3-1）。偽なら今までどおり Rust の再帰で呼ぶ（`run_stepping` / `run_budgeted`）。
#[inline(always)]
/// `code` は `chunk.code`（呼ぶ側のループが持っている命令列。`run_normal` は段を移るときだけ取り直す・[`super::run_normal`]）。
#[allow(clippy::too_many_arguments)]
pub(super) fn exec_op<const FRAMES: bool>(
    interp: &mut Interpreter,
    chunk: &Chunk,
    code: &[Op],
    buf: &mut Vec<Value>,
    base: usize,
    ip: usize,
    handlers: &mut Vec<Handler>,
    // #27-d 段階 2b: フレームのセル表（`n_cells == 0` の関数では空スライス）。書けるのはセルを取り替える `FreshCell` のため（#77）
    cells: &mut [Rc<RefCell<Value>>],
) -> Result<Flow, String> {
    match &code[ip] {
        Op::Const(i) => buf.push(chunk.consts[*i as usize].clone()),
        Op::Nil => buf.push(Value::None),
        Op::TakeLocal(s) => {
            let v = std::mem::replace(&mut buf[base + *s as usize], Value::None);
            buf.push(v);
        }
        Op::LoadLocal(s) => {
            // 何も持たない値は種類の振り分けなしに 16 バイトで写す（call_speed_plan.md 4-2）
            if push_plain_copy(buf, base + *s as usize) {
                return Ok(Flow::Next);
            }
            // ⚠ 関数の値（呼び出しの前の `LOAD_LOCAL f`）は積み場へ直接書く。`Value::clone` は種類ごとのアームで一時領域に
            //   値を組んでから `push` で写す形になり、書いたばかりの値を幅の違う読み込みで読み直して止まる
            //   （call_speed_plan.md 2-4）。`buf.push(Value::Function(f))` も同じ形になるので、スロットに直接書く
            if let Value::Function(f) = &buf[base + *s as usize] {
                let f = f.clone();
                buf.reserve(1);
                let n = buf.len();
                // SAFETY: `reserve(1)` で `n` 番のスロットがある。書いてから長さを伸ばす
                unsafe {
                    std::ptr::write(buf.as_mut_ptr().add(n), Value::Function(f));
                    buf.set_len(n + 1);
                }
                return Ok(Flow::Next);
            }
            let v = buf[base + *s as usize].clone();
            buf.push(v);
        }
        Op::LoadGlobal(ni, ci) => {
            // #11: グローバル索引キャッシュ。ヒット時は名前ハッシュ引きを飛ばし slot 直読み。
            let cache = &chunk.global_caches[*ci as usize];
            let epoch = interp.vm_slot_epoch();
            if let Some(idx) = cache.get(epoch) {
                if let Some(v) = interp.vm_global_by_slot(idx) {
                    buf.push(v);
                    return Ok(Flow::Next);
                }
                // 想定外（index 失効）は名前引きへフォールバック。
            }
            let name = &chunk.names[*ni as usize];
            match interp.vm_global_slot_of(name) {
                Some(idx) => {
                    cache.fill(epoch, idx as u32);
                    // 直前に解決した index からそのまま読む（None は理論上起きない）。
                    match interp.vm_global_by_slot(idx) {
                        Some(v) => buf.push(v),
                        None => return Err(format!("NameError: '{name}' is not defined")),
                    }
                }
                // 束縛が無ければ組み込みの値（名前の探索の最後の段・タスク 1-7）。
                // ⚠ `load_global_ref` も同じ手順にすること（上の doc の「完全に同じ手順」）。
                None => match interp.builtin_value(name) {
                    Some(v) => buf.push(v),
                    None => return Err(format!("NameError: '{name}' is not defined")),
                },
            }
        }
        Op::StoreGlobal(ni, ci) => {
            // インラインキャッシュ（`LoadGlobal` と同じ形）。**ヒット経路だけをここに置き**、
            // 初回・失効時は `#[inline(never)]` の `store_global_miss` へ落とす。
            // `exec_op` は `#[inline(always)]` なので、ミス経路まで展開すると
            // この op を使わない Chunk のホットループを巻き添えにする（同関数のコメント参照）。
            let v = buf.pop().unwrap();
            let cache = &chunk.global_caches[*ci as usize];
            match cache.get(interp.vm_slot_epoch()) {
                Some(idx) => {
                    if let Some(v) = interp.vm_store_global_by_cell(idx, v) {
                        // 想定外（index 失効）は名前引きへフォールバック。
                        store_global_miss(interp, chunk, *ni, cache, v)?;
                    }
                }
                None => store_global_miss(interp, chunk, *ni, cache, v)?,
            }
        }
        Op::StoreLocal(s) => {
            // 頂上も古い値も何も持たない値なら 16 バイトで写す（call_speed_plan.md 4-2）
            if !store_plain_copy(buf, base + *s as usize) {
                let v = buf.pop().unwrap();
                set_slot(&mut buf[base + *s as usize], v);
            }
        }
        // 束縛の複製は `Interpreter::bind_copy` が唯一の実装（ツリーウォーク・ネイティブと共有・1-6）。
        // 再代入（`x = e`）も通る（open_bugs.md #75）: 古い値（スロットの今の値）と照らし、`cur = cur.next`・`head = Node(i, head)` は写さない
        // （`Interpreter::reassign_copy`）。宣言（`mut x = e`）のスロットは空か前の反復の値で、同じ規則でよい
        Op::StoreLocalDeepCopy(s) => {
            let v = buf.pop().unwrap();
            let slot = base + *s as usize;
            let v = if !cfg!(feature = "copy_stats") && Interpreter::is_plain_scalar(&v) {
                v
            } else {
                interp.reassign_copy(v, 0, &buf[slot], 0)?
            };
            set_slot(&mut buf[slot], v);
        }
        // `let x = <mut 変数>` と、関数の中の `freeze x`（`LoadLocal` + これ・タスク 1-9）。
        Op::StoreLocalCopyFreeze(s) => {
            let v = bind_copy_fast(interp, BindCopy::CopyFreeze, buf.pop().unwrap())?;
            set_slot(&mut buf[base + *s as usize], v);
        }
        // `let x = <グローバル識別子>`（#27-c）。ソースの可変性は実行時にしか分からないので
        // `vm_let_value_from_ident`（`DeclKind::LetFromIdent` と**同一の実装**）へ委譲する。
        Op::StoreLocalImplicit(s, ni) => {
            let v = buf.pop().unwrap();
            if matches!(v, Value::PyObject(_)) && !chunk.builtin_prelude {
                implicit_binding_check(interp, &chunk.names[*ni as usize], &v)?;
            }
            set_slot(&mut buf[base + *s as usize], v);
        }
        Op::StoreLocalFromIdent(s, ni) => {
            let v = buf.pop().unwrap();
            let src_mutable = interp.vm_global_is_mutable(&chunk.names[*ni as usize]);
            let v = interp.vm_let_value_from_ident(src_mutable, v)?;
            buf[base + *s as usize] = v;
        }
        // ⚠ 名前に反して `Instance` 以外も複製する（L2）。以前は `Instance` だけで、関数の中の
        //   `let it = ys[0]` が `ys[0]` と共有された（ツリーウォーク・最上位とずれていた・1-6）。
        Op::StoreLocalFreezeInstance(s) => {
            let v = bind_copy_fast(interp, BindCopy::CopyFreeze, buf.pop().unwrap())?;
            set_slot(&mut buf[base + *s as usize], v);
        }
        Op::Pop => {
            pop_drop(buf);
        }
        // 案 B（2026-09-08）: `float` 注釈の宣言でストア直前に置かれる。
        // ツリーウォークの `coerce_binding` と同一の判断（`Int` のときだけ昇格・他は素通し）。
        Op::CoerceFloat => {
            if let Some(Value::Int(n)) = buf.last() {
                let f = *n as f64;
                *buf.last_mut().unwrap() = Value::Float(f);
            }
        }
        Op::Bin(op) => {
            let b = buf.pop().unwrap();
            let a = buf.pop().unwrap();
            let r = apply_bin_fast(interp, op, a, b)?;
            buf.push(r);
        }
        Op::Test(op, a, b) => match test_op(interp, chunk, buf, base, op, *a, *b) {
            Some(answer) => return Ok(branch_or_push(code, ip, buf, answer)),
            None => test_slow(interp, chunk, buf, base, op, *a, *b)?,
        },
        // 超命令（#2）: オペランドを frame/const から直接読み、push/pop とディスパッチを省く。
        Op::BinLocalLocal(a, b, op) => {
            let lhs = buf[base + *a as usize].clone();
            let rhs = buf[base + *b as usize].clone();
            let r = apply_bin_fast(interp, op, lhs, rhs)?;
            buf.push(r);
        }
        Op::BinLocalConst(a, ci, op) => {
            let lhs = buf[base + *a as usize].clone();
            let rhs = chunk.consts[*ci as usize].clone();
            let r = apply_bin_fast(interp, op, lhs, rhs)?;
            buf.push(r);
        }
        // 型特化（plan A）: オペランドを参照で読み、int/float 直接算術。想定外型は汎用へ委譲。
        Op::IntBinLL(a, b, op) => {
            let r = match (&buf[base + *a as usize], &buf[base + *b as usize]) {
                (Value::Int(x), Value::Int(y)) => int_binop_specialized(*x, *y, op),
                _ => None,
            };
            match r {
                Some(v) => v.push(buf),
                None => {
                    let l = buf[base + *a as usize].clone();
                    let rr = buf[base + *b as usize].clone();
                    let v = apply_bin_fast(interp, op, l, rr)?;
                    buf.push(v);
                }
            }
        }
        // #70: 最上位ループ用のグローバル融合。`LoadGlobal` 相当の読みを**同じ順序で**行う。
        // ⚠ 重い本体はここに書かない（`exec_op` は `#[inline(always)]`・#10-b）。
        //    グローバル読みは `#[inline]` の `load_global_ref` へ出してある。
        Op::IntBinGG(ga, gb, op) => {
            // 速い経路（#70）: 索引キャッシュが当たっていて両方 int なら**clone せずに**計算する。
            // ⚠ ここを通らない場合（キャッシュミス・非 int・未定義）は下の通常経路へ落ちる
            //   — `NameError` の文言と `apply_bin_fast` の意味論を保つため。
            if let (Some(x), Some(y)) = (
                cached_global_int(interp, chunk, *ga),
                cached_global_int(interp, chunk, *gb),
            ) {
                if let Some(v) = int_binop_specialized(x, y, op) {
                    v.push(buf);
                    return Ok(Flow::Next);
                }
            }
            let a = load_global_ref(interp, chunk, *ga)?;
            let b = load_global_ref(interp, chunk, *gb)?;
            let r = match (&a, &b) {
                (Value::Int(x), Value::Int(y)) => int_binop_specialized(*x, *y, op),
                _ => None,
            };
            match r {
                Some(v) => v.push(buf),
                None => {
                    let v = apply_bin_fast(interp, op, a, b)?;
                    buf.push(v);
                }
            }
        }
        Op::IntBinGC(ga, ci, op) => {
            // 速い経路（#70）。`IntBinGG` と同じ理由。
            if let (Some(x), Value::Int(y)) = (
                cached_global_int(interp, chunk, *ga),
                &chunk.consts[*ci as usize],
            ) {
                if let Some(v) = int_binop_specialized(x, *y, op) {
                    v.push(buf);
                    return Ok(Flow::Next);
                }
            }
            let a = load_global_ref(interp, chunk, *ga)?;
            let r = match (&a, &chunk.consts[*ci as usize]) {
                (Value::Int(x), Value::Int(y)) => int_binop_specialized(*x, *y, op),
                _ => None,
            };
            match r {
                Some(v) => v.push(buf),
                None => {
                    let b = chunk.consts[*ci as usize].clone();
                    let v = apply_bin_fast(interp, op, a, b)?;
                    buf.push(v);
                }
            }
        }
        Op::IntBinLC(a, ci, op) => {
            let r = match (&buf[base + *a as usize], &chunk.consts[*ci as usize]) {
                (Value::Int(x), Value::Int(y)) => int_binop_specialized(*x, *y, op),
                _ => None,
            };
            match r {
                Some(v) => v.push(buf),
                None => {
                    let l = buf[base + *a as usize].clone();
                    let rr = chunk.consts[*ci as usize].clone();
                    let v = apply_bin_fast(interp, op, l, rr)?;
                    buf.push(v);
                }
            }
        }
        Op::FloatBinLL(a, b, op) => {
            let r = match (&buf[base + *a as usize], &buf[base + *b as usize]) {
                (Value::Float(x), Value::Float(y)) => float_binop_specialized(*x, *y, op),
                _ => None,
            };
            match r {
                Some(v) => v.push(buf),
                None => {
                    let l = buf[base + *a as usize].clone();
                    let rr = buf[base + *b as usize].clone();
                    let v = apply_bin_fast(interp, op, l, rr)?;
                    buf.push(v);
                }
            }
        }
        Op::FloatBinLC(a, ci, op) => {
            let r = match (&buf[base + *a as usize], &chunk.consts[*ci as usize]) {
                (Value::Float(x), Value::Float(y)) => float_binop_specialized(*x, *y, op),
                _ => None,
            };
            match r {
                Some(v) => v.push(buf),
                None => {
                    let l = buf[base + *a as usize].clone();
                    let rr = chunk.consts[*ci as usize].clone();
                    let v = apply_bin_fast(interp, op, l, rr)?;
                    buf.push(v);
                }
            }
        }
        // 型特化（#16 段階(b)(iii)）: オペランドの形を問わずスタック上の2値を参照で見る。
        // 属性・添字・呼び出し結果など `LL`/`LC` では拾えなかった式にも特化が乗る。
        Op::IntBinSS(op) => {
            let n = buf.len();
            let r = match (&buf[n - 2], &buf[n - 1]) {
                (Value::Int(x), Value::Int(y)) => int_binop_specialized(*x, *y, op),
                _ => None,
            };
            match r {
                Some(v) => replace_top2(buf, v),
                None => {
                    let b = buf.pop().unwrap();
                    let a = buf.pop().unwrap();
                    let v = apply_bin_fast(interp, op, a, b)?;
                    buf.push(v);
                }
            }
        }
        Op::FloatBinSS(op) => {
            let n = buf.len();
            let r = match (&buf[n - 2], &buf[n - 1]) {
                (Value::Float(x), Value::Float(y)) => float_binop_specialized(*x, *y, op),
                _ => None,
            };
            match r {
                Some(v) => replace_top2(buf, v),
                None => {
                    let b = buf.pop().unwrap();
                    let a = buf.pop().unwrap();
                    let v = apply_bin_fast(interp, op, a, b)?;
                    buf.push(v);
                }
            }
        }
        Op::Un(op) => {
            let a = buf.pop().unwrap();
            let r = interp.apply_unary_dyn(op, a)?;
            buf.push(r);
        }
        Op::GetAttr(name_idx, cache_idx) => {
            let obj = buf.pop().unwrap();
            let cache = &chunk.attr_caches[*cache_idx as usize];
            // R3 インラインキャッシュのヒット（public フィールド）を VM ループ内で直接処理し、
            // get_attr_val の関数呼び出しを避ける。ミス・非 public・非インスタンスはフルパスへ。
            // 命中判定は `InstanceData::ic_slot`（ツリーウォーク・ネイティブと共有・2-1）。
            let v = 'get: {
                if let Value::Instance(inst_rc) = &obj {
                    let inst = inst_rc.borrow();
                    #[cfg(feature = "prof")]
                    crate::prof::note_ic(cache.get(inst.class().desc.ic_key()).is_some(), cache.is_empty());
                    if let Some((idx, _)) = inst.ic_slot(cache.0.get(), || &chunk.names[*name_idx as usize]) {
                        if let Some(fv) = inst.field_value(idx) {
                            break 'get fv;
                        }
                    }
                }
                let name = &chunk.names[*name_idx as usize];
                // `Color.GREEN` / `C.K`（2-16）
                if let Value::Class(cls) = &obj {
                    if let Some(v) = class_member_fast(cls, name) {
                        break 'get v;
                    }
                }
                interp.get_attr_val(obj, name, Some(cache))?
            };
            buf.push(v);
        }
        // 超命令（#16 段階(b)(i)）: レシーバを frame から**参照で**読む。`GetAttr` と同一意味論だが
        // `LoadLocal` の `Value` clone（＝`Rc` refcount 増減）と push/pop が消える。
        // IC ミス・非 public・非インスタンスのときだけ clone してフルパスへ回す。
        Op::GetAttrLocal(slot, name_idx, cache_idx) => {
            let cache = &chunk.attr_caches[*cache_idx as usize];
            // IC が当たればスロットから積み場の次のスロットへ直接写す（[`write_field`] の注意・call_speed_plan.md 4-4）
            buf.reserve(1);
            let n = buf.len();
            let p = buf.as_mut_ptr();
            // SAFETY: `reserve(1)` で `n` 番のスロットがある（この間 `buf` は伸ばさない）。`as_mut_ptr` は参照を作らないので、レシーバのスロットの
            //   参照と次のスロットへの書き込みは重ならない。書いてから長さを伸ばす
            unsafe {
                if let Value::Instance(inst_rc) = &*p.add(base + *slot as usize) {
                    let inst = inst_rc.borrow();
                    #[cfg(feature = "prof")]
                    crate::prof::note_ic(cache.get(inst.class().desc.ic_key()).is_some(), cache.is_empty());
                    if let Some((idx, _)) = inst.ic_slot(cache.0.get(), || &chunk.names[*name_idx as usize]) {
                        if write_field(&inst, idx, p.add(n)) {
                            drop(inst);
                            buf.set_len(n + 1);
                            return Ok(Flow::Next);
                        }
                    }
                }
            }
            let obj = buf[base + *slot as usize].clone();
            let v = interp.get_attr_val(obj, &chunk.names[*name_idx as usize], Some(cache))?;
            buf.push(v);
        }
        Op::GetAttrLocal2(slot, a_idx, b_idx) => get_attr_local2_op(interp, chunk, buf, base, *slot, *a_idx, *b_idx)?,
        // 書き込みの IC（2-3）。命中経路・ミス経路とも `attr_assign_ic`（ネイティブと共有）。数・文字列の値の命中は `set_attr_op` の
        // 短い経路（speed_plan.md 3-2）
        Op::SetAttr(name_idx, cache_idx) => set_attr_op(interp, chunk, buf, *name_idx, *cache_idx)?,
        Op::SetAttrLocal(slot, name_idx) => set_attr_local_op(interp, chunk, buf, base, *slot, *name_idx)?,
        Op::Swap => {
            let n = buf.len();
            buf.swap(n - 1, n - 2);
        }
        Op::IsType(at, idx) => {
            let answer = is_type_op(interp, chunk, buf, base, *at, *idx)?;
            return Ok(branch_or_push(code, ip, buf, answer));
        }
        // `CheckBefore` 指示の消費（#16 段階(b)(ii)）。
        // 検査本体はツリーウォークと**同一メソッド**（`mustbe_check`）を呼ぶので意味論が構造的に一致する。
        Op::MustBe(type_idx, span_idx) => {
            let v = buf.pop().unwrap();
            let r = interp.mustbe_check(
                v,
                &chunk.names[*type_idx as usize],
                &chunk.spans[*span_idx as usize],
            )?;
            buf.push(r);
        }
        Op::Cast(type_idx) => {
            let v = buf.pop().unwrap();
            let r = interp.eval_cast_evaled(v, &chunk.names[*type_idx as usize])?;
            buf.push(r);
        }
        Op::CallBuiltin(name_idx, argc, id) => {
            call_builtin_op(interp, chunk, buf, *name_idx, *argc as usize, *id)?;
        }
        Op::CallBuiltin1(id, at, name_idx) => call_builtin1_op(interp, chunk, buf, base, *id, *at, *name_idx)?,
        Op::CallType(id, name_idx, mut_mask, span_idx, node_id) => {
            if !call_type_fast(interp, buf, *id) {
                call_type_slow(interp, chunk, buf, base, cells, *id, *name_idx, *mut_mask, *span_idx, *node_id)?;
                return Ok(Flow::NextAfterCall); // #1
            }
        }
        // キーワード引数つきの組み込み呼び出し（#27-c）。`CallBuiltin` と同じ経路だが、
        // 引数名を一緒に渡して `eval_builtin_evaled_named` に解釈させる。
        Op::CallBuiltinKw(kw_idx) => {
            let kw = &chunk.kw_calls[*kw_idx as usize];
            let n = kw.argc as usize;
            let split = buf.len() - n;
            let args = buf.split_off(split); // arg0..argN-1（順序保持）
            let name = &chunk.names[kw.name_idx as usize];
            if interp.builtin_is_shadowed_global(name) {
                // グローバルにユーザー束縛があれば組み込みではなくそちらを呼ぶ（`CallBuiltin` と同じ）。
                let callee = interp
                    .vm_load_name(name)
                    .ok_or_else(|| format!("NameError: '{name}' is not defined"))?;
                let evaled = args
                    .into_iter()
                    .zip(kw.arg_names.iter())
                    .map(|(v, k)| (k.clone(), v, false))
                    .collect();
                let name = name.clone(); // interp の可変借用のため名前を退避する
                buf.push(interp.call_value_evaled(callee, evaled, &name, None, 0)?);
            } else {
                let named: Vec<(Option<String>, Value)> =
                    args.into_iter().zip(kw.arg_names.iter()).map(|(v, k)| (k.clone(), v)).collect();
                match interp.eval_builtin_evaled_named(name, named) {
                    Some(r) => buf.push(r?),
                    None => return Err(format!("NameError: '{name}' is not defined")),
                }
            }
        }
        Op::GetIter => {
            let iterable = buf.pop().unwrap();
            let iter = interp.make_for_iterator(iterable)?;
            buf.push(iter);
        }
        Op::GetIterChecked(node_id) => {
            let iterable = buf.pop().unwrap();
            let iter = interp.make_for_iterator_checked(iterable, Some(*node_id))?;
            buf.push(iter);
        }
        Op::ForIter(iter_slot, target_slot, exit_ip) => {
            if for_iter_ready(buf, base + *iter_slot as usize, base + *target_slot as usize) {
                return Ok(Flow::Next);
            }
            if !for_iter_next(interp, chunk, ip, buf, base + *iter_slot as usize, base + *target_slot as usize)? {
                return Ok(Flow::Jump(*exit_ip as usize));
            }
        }
        Op::ForIterPair(iter_slot, sink_slot, exit_ip) => {
            if !for_iter_pair(interp, chunk, ip, buf, base + *iter_slot as usize, base + *sink_slot as usize)? {
                return Ok(Flow::Jump(*exit_ip as usize));
            }
        }
        Op::DictItems(after) => {
            if dict_items_iter(buf) {
                return Ok(Flow::Jump(*after as usize));
            }
        }
        Op::ForRangePrep(slot, argc) => {
            for_range_prep(interp, buf, base + *slot as usize, *argc as usize)?;
        }
        Op::ForRange(slot, target_slot, exit_ip) => {
            let c = base + *slot as usize;
            let now = match (&buf[c], &buf[c + 1], &buf[c + 2]) {
                (Value::Int(cur), Value::Int(stop), Value::Int(step)) => Some((*cur, *stop, *step)),
                _ => None,
            };
            match now {
                Some((cur, stop, step)) => {
                    if !range_has(cur, stop, step) {
                        return Ok(Flow::Jump(*exit_ip as usize));
                    }
                    // 次の数が i64 を越えるなら `stop`（次の歩で尽きる・`range_list` と同じ）
                    if let Value::Int(n) = &mut buf[c] {
                        *n = cur.checked_add(step).unwrap_or(stop);
                    }
                    set_slot(&mut buf[base + *target_slot as usize], Value::Int(cur));
                }
                None => {
                    if !for_iter_next_cold(interp, chunk, ip, buf, c, base + *target_slot as usize)? {
                        return Ok(Flow::Jump(*exit_ip as usize));
                    }
                }
            }
        }
        Op::Jump(t) => return Ok(Flow::Jump(*t as usize)),
        Op::JumpIfFalse(t) => {
            let c = buf.pop().unwrap();
            let truthy = truthy_fast(interp, &c)?;
            drop_value(c);
            if !truthy {
                return Ok(Flow::Jump(*t as usize));
            }
        }
        Op::JumpIfFalseOrPop(t) => {
            let truthy = truthy_fast(interp, buf.last().unwrap())?;
            if !truthy {
                return Ok(Flow::Jump(*t as usize));
            }
            pop_drop(buf);
        }
        Op::JumpIfTrueOrPop(t) => {
            let truthy = truthy_fast(interp, buf.last().unwrap())?;
            if truthy {
                return Ok(Flow::Jump(*t as usize));
            }
            pop_drop(buf);
        }
        Op::Call(argc, mut_mask, name_idx, span_idx, node_id) => {
            return call_op::<FRAMES>(interp, chunk, buf, base, cells, *argc, *mut_mask, *name_idx, *span_idx, node_id);
        }
        Op::CallLocal(slot, argc, name_idx, mut_mask, span_idx, node_id) => {
            // 関数の値を積まずに枠から読んで段を積む（call_speed_plan.md 3-1）。外れたら何も変えずに外の関数へ（⚠ 外の関数は
            // `bool` を返す・[`call_local_slow`] の注意）
            let split = buf.len() - *argc as usize;
            if FRAMES {
                let span = &chunk.spans[*span_idx as usize];
                let name = &chunk.names[*name_idx as usize];
                match interp.vm_enter_fn::<true>(buf, base + *slot as usize, split, *mut_mask, *node_id, name, *span_idx, Some(span)) {
                    Ok(EnterCall::Entered) => return Ok(Flow::Enter),
                    Ok(EnterCall::Done) => return Ok(Flow::NextAfterCall),
                    Ok(EnterCall::NotTaken) => {}
                    Err(e) => {
                        buf.truncate(split);
                        return Err(e);
                    }
                }
            }
            if call_local_slow::<FRAMES>(interp, chunk, buf, base, cells, &code[ip])? {
                return Ok(Flow::Enter);
            }
            return Ok(Flow::NextAfterCall); // #1
        }
        Op::CallGlobal(argc, name_idx, cache_idx, mut_mask, span_idx, node_id) => {
            // 関数の値を積まずに大域から読んで段を積む（call_speed_plan.md 3-1）。外れたら何も変えずに外の関数へ（⚠ `bool` を返す）
            if FRAMES {
                let split = buf.len() - *argc as usize;
                let span = &chunk.spans[*span_idx as usize];
                let name = &chunk.names[*name_idx as usize];
                let cache = &chunk.global_caches[*cache_idx as usize];
                match interp.vm_enter_global_fn(buf, cache, split, *mut_mask, *node_id, name, *span_idx, Some(span)) {
                    Ok(EnterCall::Entered) => return Ok(Flow::Enter),
                    Ok(EnterCall::Done) => return Ok(Flow::NextAfterCall),
                    Ok(EnterCall::NotTaken) => {}
                    Err(e) => {
                        buf.truncate(split);
                        return Err(e);
                    }
                }
            }
            if call_global_slow::<FRAMES>(interp, chunk, buf, base, cells, &code[ip])? {
                return Ok(Flow::Enter);
            }
            return Ok(Flow::NextAfterCall); // #1
        }
        // 超命令（#16 段階(b)(i)）: レシーバを frame から直接取る。`CallMethod` と同一意味論。
        Op::CallMethodLocal(slot, name_idx, argc, mut_mask, node_id, id) => {
            let local = Some(base + *slot as usize);
            if *id != FastMethod::Other && call_method_fast(interp, buf, local, *argc as usize, *id) {
                return Ok(Flow::Next);
            }
            if call_method_op::<FRAMES>(interp, chunk, buf, base, cells, local, *name_idx, *argc as usize, *mut_mask, node_id)? {
                return Ok(Flow::Enter);
            }
            return Ok(Flow::NextAfterCall); // #1
        }
        Op::CallMethod(name_idx, argc, mut_mask, node_id, id) => {
            if *id != FastMethod::Other && call_method_fast(interp, buf, None, *argc as usize, *id) {
                return Ok(Flow::Next);
            }
            if call_method_op::<FRAMES>(interp, chunk, buf, base, cells, None, *name_idx, *argc as usize, *mut_mask, node_id)? {
                return Ok(Flow::Enter);
            }
            return Ok(Flow::NextAfterCall); // #1
        }
        // キーワード／可変長引数つきのメソッド呼び出し（#27-c）。
        // `CallMethod` との違いは**引数名を添えること**だけ（dispatcher は同一）。
        Op::CallMethodKw(kw_idx) => {
            // IC の当たるメソッドなら、宣言の順の位置引数に並べ直してコールスタックに積む（speed_plan.md 3-10）。外れたら何も変えずに下へ
            if FRAMES {
                if let Some(flow) = call_method_kw_frames(interp, chunk, buf, *kw_idx)? {
                    return Ok(flow);
                }
            }
            let kw = &chunk.kw_calls[*kw_idx as usize];
            let n = kw.argc as usize;
            let split = buf.len() - n;
            let arg_vals = buf.split_off(split);
            let obj = buf.pop().unwrap();
            // レシーバの可変性は展開前の引数の個数で読む（6-1）
            let recv_mut = crate::vm::op::recv_is_mut(kw.mut_mask, n);
            let evaled: Vec<(Option<String>, Value, bool)> = arg_vals
                .into_iter()
                .enumerate()
                .map(|(i, v)| (kw.arg_names[i].clone(), v, crate::vm::op::arg_is_mut(kw.mut_mask, i)))
                .collect();
            // ★ メソッド呼び出しの `o.m(*xs)` / `o.m(**d)` も同じ規則で広げる。
            let evaled = interp.expand_spread_args(evaled)?;
            let name = &chunk.names[kw.name_idx as usize];
            let r = if matches!(obj, Value::Instance(_)) {
                interp.call_instance_method_evaled(
                    obj,
                    name,
                    evaled,
                    Some(&chunk.attr_caches[kw.name_idx as usize]),
                    None,
                    recv_mut,
                )?
            } else {
                interp.vm_method_call_other(obj, name, evaled, kw.node_id, chunk)?
            };
            buf.push(r);
            return Ok(Flow::NextAfterCall); // #1
        }
        Op::Return => return Ok(Flow::Return(buf.pop().unwrap())),
        Op::ReturnNil => return Ok(Flow::Return(Value::None)),
        // ── 例外処理（Phase V-C） ──
        // `try` の本体の入口の深さが分からないときだけ（`Chunk::try_ranges` の `TryDepth::Slot`・speed_plan.md 3-12）
        Op::SaveStackLen(slot) => {
            let len = buf.len() as i64;
            buf[base + *slot as usize] = Value::Int(len);
        }
        // 例外の処理を終える
        Op::EndHandling => {
            // ⚠ フラグが無いのはコンパイラのエラー（黙って続けると、外側で処理していた例外を戻し損ねる）
            handlers.pop().expect("EndHandling without a handling mark").leave();
        }
        Op::Raise(span_idx) => {
            let exc = buf.pop().unwrap();
            let sentinel = interp.vm_raise(exc, &chunk.spans[*span_idx as usize]);
            return Err(sentinel);
        }
        Op::Reraise => {
            let sentinel = interp.vm_reraise();
            return Err(sentinel);
        }
        Op::Dup => {
            let v = buf.last().unwrap().clone();
            buf.push(v);
        }
        Op::ExcMatch(name_idx) => {
            let v = buf.pop().unwrap();
            let r = interp.vm_exc_matches(&v, &chunk.names[*name_idx as usize]);
            buf.push(Value::Bool(r));
        }
        // #34: 実行時に必ず失敗する文（囲むループの無い break/continue）を、
        // ツリーウォークと**一字一句同じ**メッセージで落とす。
        Op::Fail(idx) => return Err(chunk.names[*idx as usize].clone()),
        // #35: block_return / loop_yield の実行時型検査。どちらも**値を消費しない**
        // （直後に StoreLocal / ListAppendLocal が使う）。判定はツリーウォークと同じ 1 実装へ委譲。
        // #42: モジュール本体の代入。`assign_var` はスコープチェーンを探すので
        // `StoreGlobal`（`scopes[0]` 限定）と違い push 済みスコープの名前にも当たる。
        Op::StoreName(idx) => {
            let v = buf.pop().unwrap();
            interp.vm_assign_by_name(&chunk.names[*idx as usize], v)?;
        }
        // #43: 種別が合えばここで終わり（文字列に触らない）。外れたときだけ一般判定へ落として
        // **同じ実装から同じ文言**のエラーを出す（`Other` は常に一般判定）。
        Op::CheckBlockReturn(idx, tag) => {
            let v = buf.last().unwrap();
            if !tag.matches(v) {
                interp.check_block_return_type(v, &chunk.names[*idx as usize])?;
            }
        }
        Op::CheckLoopYield(idx, tag) => {
            let v = buf.last().unwrap();
            if !tag.matches(v) {
                interp.check_loop_yield_type(v, &chunk.names[*idx as usize])?;
            }
        }
        Op::BuildEmptyList => buf.push(Value::List(crate::interpreter::ListRef::new(Vec::new()))),
        Op::ListAppendLocal(slot) => {
            let v = buf.pop().unwrap();
            if let Value::List(list) = &buf[base + *slot as usize] {
                // ⚠ 格納する値は複製する（L4）。ツリーウォークの `append` と同じ規則で
                //    ないと、VM 経路だけ共有が残る。Python のコードの中は写さない（known_bugs.md の #1）。
                let copied = interp.copy_for_store(v);
                list.borrow_mut().push(copied);
            }
        }
        Op::ListOrNone => {
            let list = buf.pop().unwrap();
            let empty = matches!(&list, Value::List(l) if l.borrow().is_empty());
            buf.push(if empty { Value::None } else { list });
        }
        Op::LoadName(name_idx) => {
            let name = &chunk.names[*name_idx as usize];
            match interp.vm_load_name(name) {
                Some(v) => buf.push(v),
                None => return Err(format!("NameError: '{name}' is not defined")),
            }
        }
        Op::DeclareName(name_idx) => {
            let v = buf.pop().unwrap();
            interp.vm_declare_debug(&chunk.names[*name_idx as usize], v)?;
        }
        Op::MakeFn(idx) => {
            // #27: 入れ子 `fn` 定義。本体は `#[inline(never)]`（`exec_op` を太らせない）。
            make_fn(interp, chunk, buf, base, *idx, cells);
        }
        Op::EnumDef(idx) => {
            // #68: 関数本体の `enum` 定義。本体は `#[inline(never)]`。
            enum_def_op(interp, chunk, buf, base, *idx)?;
        }
        // ── `static mut`（#27-d）。記憶域は `Interpreter::static_cells`（span キー） ──
        // `exec_static_var` と同じく、**セルが既にあれば初期化子を評価しない**。
        Op::StaticInit(span_idx, after_init) => {
            if interp.vm_static_cell(&chunk.spans[*span_idx as usize]).is_some() {
                return Ok(Flow::Jump(*after_init as usize));
            }
        }
        Op::StaticStore(span_idx) => {
            let v = buf.pop().unwrap();
            interp.vm_static_create(&chunk.spans[*span_idx as usize], v);
        }
        Op::LoadStatic(span_idx) => {
            let span = &chunk.spans[*span_idx as usize];
            match interp.vm_static_cell(span) {
                Some(cell) => {
                    let v = cell.borrow().clone();
                    buf.push(v);
                }
                // `StaticInit` を必ず先に通るので理論上起きない。
                None => return Err("NameError: static variable is not initialized".to_string()),
            }
        }
        Op::StoreStatic(span_idx) => {
            let v = buf.pop().unwrap();
            let span = &chunk.spans[*span_idx as usize];
            match interp.vm_static_cell(span) {
                Some(cell) => *cell.borrow_mut() = v,
                None => return Err("NameError: static variable is not initialized".to_string()),
            }
        }
        // ── セル変数（#27-d 段階 2b）。共有相手（外側フレーム／クロージャ）から見える ──
        Op::LoadCell(i) => {
            let v = cells[*i as usize].borrow().clone();
            buf.push(v);
        }
        Op::StoreCell(i) => {
            let v = buf.pop().unwrap();
            *cells[*i as usize].borrow_mut() = v;
        }
        // 反復ごとに新しいループ変数（`for mut` を入れ子の関数が捕まえる・open_bugs.md #77）。前のセルは捕まえた関数が持つ
        Op::FreshCell(i) => {
            cells[*i as usize] = Rc::new(RefCell::new(Value::None));
        }
        // 古い値と照らす（`StoreLocalDeepCopy` と同じ・#75）。古い値はコピーを 1 つ持つ
        Op::StoreCellDeepCopy(i) => {
            let v = buf.pop().unwrap();
            let old = cells[*i as usize].borrow().clone();
            let v = interp.reassign_copy(v, 0, &old, 1)?;
            *cells[*i as usize].borrow_mut() = v;
            drop(old);
        }
        Op::UnpackTuple(src, n) => {
            // #27-c: `for k, v in ...`。本体は `#[inline(never)]`（`exec_op` を太らせない）。
            unpack_tuple(buf, base, *src, *n)?;
        }
        Op::CallKw(i) => {
            // #27-c: キーワード/可変長引数つき呼び出し。スタック配置は `Op::Call` と同じで、
            // 引数名だけ副表から取る（`eval_call_args` が作る 3 つ組と同じ形にする）。
            // 関数の値を呼ぶなら、宣言の順の位置引数に並べ直してコールスタックに積む（speed_plan.md 3-10）。外れたら何も変えずに下へ
            if FRAMES {
                if let Some(flow) = call_kw_frames(interp, chunk, buf, *i)? {
                    return Ok(flow);
                }
            }
            let kc = &chunk.kw_calls[*i as usize];
            let n = kc.argc as usize;
            let split = buf.len() - n;
            let arg_vals = buf.split_off(split);
            let callee = buf.pop().unwrap();
            let evaled: Vec<(Option<String>, Value, bool)> = arg_vals
                .into_iter()
                .enumerate()
                .map(|(j, v)| (kc.arg_names[j].clone(), v, crate::vm::op::arg_is_mut(kc.mut_mask, j)))
                .collect();
            // ★ `f(*xs)` / `f(**d)` の番兵を実際の引数列へ広げる（ツリーウォークと同じ規則）。
            let evaled = interp.expand_spread_args(evaled)?;
            let r = interp.call_value_evaled(
                callee,
                evaled,
                &chunk.names[kc.name_idx as usize],
                Some(chunk.spans[kc.span_idx as usize].clone()),
                kc.node_id,
            )?;
            buf.push(r);
            return Ok(Flow::NextAfterCall);
        }
        Op::CallTemplate(t, argc, mut_mask) => {
            // #27-c: `Tmpl[T](args)`。引数の作り方は `Op::Call` と同じ。名前付き引数の名前は副表
            // （`type_arg_kw_names`・open_bugs.md #58）から取り、`Op::CallKw` と同じく番兵を広げる。
            let n = *argc as usize;
            let split = buf.len() - n;
            let arg_vals = buf.split_off(split);
            let tmpl = buf.pop().unwrap();
            let names = chunk.type_arg_kw_names[*t as usize].as_ref();
            let evaled: Vec<(Option<String>, Value, bool)> = arg_vals
                .into_iter()
                .enumerate()
                .map(|(i, v)| (names.and_then(|ns| ns[i].clone()), v, crate::vm::op::arg_is_mut(*mut_mask, i)))
                .collect();
            let evaled = if names.is_some() { interp.expand_spread_args(evaled)? } else { evaled };
            let r = interp.instantiate_template_evaled(
                tmpl,
                &chunk.type_arg_lists[*t as usize],
                evaled,
            )?;
            buf.push(r);
            return Ok(Flow::NextAfterCall); // 呼び出し中に debug が始まった可能性を拾う
        }
        Op::LetTuple(i) => {
            // #27-c: `let a, b = t`。本体は `#[inline(never)]`（`exec_op` を太らせない）。
            let v = buf.pop().unwrap();
            let_tuple(interp, chunk, buf, base, cells, *i, v)?;
        }
        Op::LetTupleParts(i, n) => {
            let_tuple_parts(interp, chunk, buf, base, cells, *i, *n)?;
        }
        Op::FreezeVar(ni, si) => {
            // #27-c: `freeze x`。意味論はツリーウォークと同じ 1 実装。
            interp.exec_freeze(&chunk.names[*ni as usize], &chunk.spans[*si as usize])?;
        }
        Op::EventSubscribe(once, is_async) => {
            // #27-c: `src on/once handler`。
            let handler = buf.pop().unwrap();
            let source = buf.pop().unwrap();
            interp.event_subscribe_evaled(source, handler, *once, *is_async)?;
        }
        Op::EventUnsubscribe => {
            // #27-c: `src off handler`。
            let handler = buf.pop().unwrap();
            let source = buf.pop().unwrap();
            interp.event_unsubscribe_evaled(source, handler)?;
        }
        Op::BuildSlice => {
            // #27-c: `a[b:e:s]`。検査・エラー文言はツリーウォークと同じ 1 実装。
            let step = buf.pop().unwrap();
            let end = buf.pop().unwrap();
            let begin = buf.pop().unwrap();
            buf.push(interp.slice_from_values(begin, end, step)?);
        }
        Op::DeclareGlobal(ni, kind) => {
            // #10-c: 最上位の `let`/`mut`/`const`。本体は `#[inline(never)]`（`exec_op` を太らせない）。
            let v = buf.pop().unwrap();
            declare_global(interp, chunk, *ni, *kind, v)?;
        }
        Op::LoadSelfClass => {
            // #27: メソッド本体の `Self`。ツリーウォークが宣言する `Self` と同じ値
            // （レシーバのクラス・`Interpreter::class_context`）。
            match interp.vm_self_class() {
                Some(v) => buf.push(v),
                None => return Err("NameError: 'Self' is not defined".to_string()),
            }
        }
        Op::GetTraitAttr(ti, ai) => {
            // #27: `obj::Trait.attr`。本体は `#[inline(never)]`（`exec_op` を太らせない）。
            let obj = buf.pop().unwrap();
            let v = get_trait_attr(interp, chunk, *ti, *ai, obj)?;
            buf.push(v);
        }
        Op::SetTraitAttr(ti, ai) => {
            // #27: `obj::Trait.attr = v`。スタックは `[obj, value]`（`SetAttr` と同順）。
            let v = buf.pop().unwrap();
            let obj = buf.pop().unwrap();
            set_trait_attr(interp, chunk, *ti, *ai, obj, v)?;
        }
        Op::BreakPoint(si) => {
            // #27: VM 内の `break_point`。
            // ⚠ **`exec_breakpoint` を直接呼んではいけない**。それだと REPL から
            //    このフレームのローカルが見えず `NameError` になる（off/auto 不一致・実際に踏んだ）。
            //    #1 の `vm_debug_pause` が「flat buffer の slot を一時スコープへ移す」処理を
            //    持っているので、停止は必ずそこを通す。
            // ⚠ `NextAfterCall` を返すこと。ここでデバッグセッションが始まるので、
            //    `Next` だとこのフレームが停止判定を持たないまま走り抜ける（#1 の既存バグと同型）。
            breakpoint_op(interp, chunk, buf, base, ip, *si)?;
            return Ok(Flow::NextAfterCall);
        }
        Op::Subscript => {
            subscript_op(interp, buf)?;
        }
        Op::SubscriptLocal(slot) => {
            subscript_local_op(interp, buf, base + *slot as usize)?;
        }
        Op::SubscriptSlice => {
            subscript_slice_op(interp, buf)?;
        }
        Op::CheckPyRead(node_id) => {
            let v = buf.pop().unwrap();
            let v = interp.check_python_read_at(v, *node_id)?;
            buf.push(v);
        }
        Op::StrConcat(n) => {
            str_concat_op(interp, buf, *n as usize)?;
        }
        // 変数の文字列へ足す 2 つの命令（3-13 の ⅴ）はアームを 1 つにする（アームを分けると、ほかの命令の速さが揺れた: VM の空のループ 12.8 → 15.0 ns）
        op @ (Op::StrAppendLocal(..) | Op::StrAppendGlobal(..)) => {
            str_append_op(interp, chunk, buf, base, op)?;
        }
        Op::CheckPyAttr(at, name_idx) => {
            let ty = &chunk.py_attr_checks[*at as usize];
            if !crate::interpreter::Interpreter::python_scalar_fits(ty, buf.last().unwrap()) {
                let v = buf.pop().unwrap();
                let v = interp.check_python_attr_value(v, ty, &chunk.names[*name_idx as usize])?;
                buf.push(v);
            }
        }
        Op::SetIndex => {
            set_index_op(interp, buf)?;
        }
        Op::SetIndexLocal(slot) => {
            set_index_local_op(interp, buf, base + *slot as usize)?;
        }
        Op::MetaInfo(n) => {
            let name = &chunk.names[*n as usize];
            match interp.meta_lookup(name) {
                Some(v) => buf.push(v),
                None => return Err(interp.meta_lookup_error(name)),
            }
        }
        Op::MakeCode(c) => {
            let template = match &chunk.consts[*c as usize] {
                Value::Code(lines) => lines.clone(),
                other => {
                    return Err(format!(
                        "MetaError: MAKE_CODE expects a `Code` template, got '{}'",
                        interp.type_name(other)
                    ))
                }
            };
            let holes = crate::meta_expand::splice_count(&template);
            let split = buf.len() - holes;
            let vals = buf.split_off(split);
            buf.push(Value::Code(crate::interpreter::value::ShRc::new(
                crate::meta_expand::fill_splices(&template, &vals)?,
            )));
        }
        Op::BuildList(n) => {
            let split = buf.len() - *n as usize;
            let vals = buf.split_off(split);
            buf.push(interp.vm_build_list(vals));
        }
        Op::BuildListOf(n, kind) => build_list_of_top(buf, *n as usize, *kind),
        Op::BuildTuple(n) => {
            let split = buf.len() - *n as usize;
            let vals = buf.split_off(split);
            buf.push(interp.vm_build_tuple(vals));
        }
        Op::BuildSet(n) => {
            let split = buf.len() - *n as usize;
            let vals = buf.split_off(split);
            buf.push(interp.vm_build_set(vals)?);
        }
        Op::BuildDict(n) => {
            let split = buf.len() - 2 * *n as usize;
            let flat = buf.split_off(split);
            buf.push(interp.vm_build_dict(flat)?);
        }
        Op::SeqFinish(kind) => {
            let acc = buf.pop().expect("SeqFinish: 蓄積リストがスタックに無い");
            buf.push(interp.vm_seq_finish(acc, *kind)?);
        }
        Op::PackElems(kind) => pack_elems_top(buf, *kind),
        Op::NewTypeValue(steps) => new_type_value_top(interp, buf, *steps)?,
        Op::ResultInner(ok) => result_inner_top(interp, buf, *ok)?,
        Op::UIntToInt => uint_to_int_top(interp, buf)?,
        // [.., 新しい値, 代入先の今の値] → [.., 新しい値（写したもの）]（#75）
        Op::CopyForAssign => {
            let old = buf.pop().expect("CopyForAssign: 古い値がスタックに無い");
            let top = buf.last_mut().expect("CopyForAssign: 値がスタックに無い");
            if !Interpreter::is_plain_scalar(top) {
                let v = std::mem::replace(top, Value::None);
                *top = interp.reassign_copy(v, 0, &old, 1)?;
            }
        }
        Op::BuildEmptyListOf(kind) => buf.push(Value::List(crate::interpreter::ListRef::from_data(
            crate::interpreter::ListData::with_kind(crate::ast::ListElemKind::from_u8(*kind), 0),
        ))),
        Op::SeqExtend => {
            let src = buf.pop().expect("SeqExtend: 展開元がスタックに無い");
            let dest = buf.last().expect("SeqExtend: 追加先がスタックに無い").clone();
            interp.vm_seq_extend(&dest, src)?;
        }
        Op::DictMerge => {
            let src = buf.pop().expect("DictMerge: 展開元がスタックに無い");
            let dest = buf.last().expect("DictMerge: 合成先がスタックに無い").clone();
            interp.vm_dict_merge(&dest, src)?;
        }
        Op::Yield => {
            // ⚠⚠ **ここでディスパッチループを抜ける**（bug_fix.md B13）。
            //    以前は共有バッファへ積むだけで本体は最後まで走っていた（先行評価）。
            let v = buf.pop().unwrap();
            return Ok(Flow::Suspend(v));
        }
        Op::AsyncSubmit(idx) => {
            let mgr = buf.pop().unwrap();
            let block = &chunk.async_blocks[*idx as usize];
            // 捕捉変数を frame の slot から読み出す（capture_env と同じ mutable/immutable 規則は
            // vm_async_submit 内で Var 経由に適用する）。
            let captured: Vec<(String, Value, bool)> = block
                .captures
                .iter()
                .map(|(name, slot, is_mut)| (name.clone(), buf[base + *slot as usize].clone(), *is_mut))
                .collect();
            interp.vm_async_submit(mgr, &block.body, captured)?;
        }

    }
    Ok(Flow::Next)
}
