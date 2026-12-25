// vm/run/rare_ops.rs — まれな命令の本体（layout_plan.md 2-1）。
//
// `exec_op` は全部の振り分けのループ（`run_normal` / `run_stepping` / `run_budgeted`）へ丸ごと展開される。めったに通らない命令の
// 本体がそこにあると、ループの関数が大きくなり（`run_normal` 102 KB・枠 4,912 バイトで入口ごとに `__chkstk`）、よく通る命令の
// 配置とレジスタの割り当てまで変わる。ここに集めて `#[cold]` `#[inline(never)]` にする。
//
// ⚠ 本体は `exec_op` のアームから一字一句そのまま移した（意味は変えない）。アームの中の `return Ok(Flow::NextAfterCall)` は `Ok(true)`、
//   最後まで行ったアームは `Ok(false)`（次の命令へ）。`Flow` は `exec_op` のアームで作る（vm-pitfalls: 外の関数から `Result<Flow, String>`
//   をそのまま返すと、ループの状態がレジスタから追い出される）。
// ⚠ よく通る命令（最上位の `LoadName` / `StoreName`・メソッドの `Self`）はここに入れない。

use super::*;

/// まれな命令を 1 つ実行する。`Ok(true)` は呼び出しの後（`Flow::NextAfterCall`）、`Ok(false)` は次の命令へ（`Flow::Next`）。
/// `CallKw` / `CallMethodKw` は段を積む高速パス（`call_kw_frames` / `call_method_kw_frames`）が外れた後の汎用の経路だけ。
#[cold]
#[inline(never)]
pub(super) fn exec_rare(
    interp: &mut Interpreter,
    chunk: &Chunk,
    buf: &mut Vec<Value>,
    base: usize,
    cells: &[Rc<RefCell<Value>>],
    op: &Op,
) -> Result<bool, String> {
    match op {
        Op::CallBuiltinKw(..) | Op::CallMethodKw(..) | Op::CallKw(..) | Op::CallTemplate(..) => return exec_rare_call(interp, chunk, buf, op),
        Op::DeclareName(name_idx) => {
            let v = buf.pop().unwrap();
            interp.vm_declare_debug(&chunk.names[*name_idx as usize], v)?;
        }
        Op::StaticStore(span_idx) => {
            let v = buf.pop().unwrap();
            interp.vm_static_create(&chunk.spans[*span_idx as usize], v)?;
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
        Op::FreezeVar(ni) => {
            // #27-c: `freeze x`。意味論はツリーウォークと同じ 1 実装（エラーの位置は行の表から付く）。
            interp.exec_freeze(&chunk.names[*ni as usize])?;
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
        Op::CheckPyRead(node_id) => {
            let v = buf.pop().unwrap();
            let v = interp.check_python_read_at(v, *node_id)?;
            buf.push(v);
        }
        Op::CheckPyAttr(at, name_idx) => {
            let ty = &chunk.py_attr_checks[*at as usize];
            if !crate::interpreter::Interpreter::python_scalar_fits(ty, buf.last().unwrap()) {
                let v = buf.pop().unwrap();
                let v = interp.check_python_attr_value(v, ty, &chunk.names[*name_idx as usize])?;
                buf.push(v);
            }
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
        Op::AsyncSubmit(idx) => {
            let mgr = buf.pop().unwrap();
            let block = &chunk.async_blocks[*idx as usize];
            // 捕捉変数を frame の slot から読み出す（capture_env と同じ mutable/immutable 規則は
            // vm_async_submit 内で Var 経由に適用する）。
            let mut captured: Vec<(String, Value, bool)> = block
                .captures
                .iter()
                .map(|(name, slot, is_mut)| (name.clone(), buf[base + *slot as usize].clone(), *is_mut))
                .collect();
            // セルにあるのは `mut` の変数だけ（入れ子の関数も捕まえる・known_bugs.md #141）
            captured.extend(block.cell_captures.iter().map(|(name, i)| (name.clone(), cells[*i as usize].borrow().clone(), true)));
            if block.self_class {
                captured.extend(interp.vm_self_class().map(|c| ("Self".to_string(), c, false)));
            }
            interp.vm_async_submit(mgr, &block.body, captured)?;
        }
        _ => unreachable!("exec_rare: not a rare op: {op:?}"),
    }
    Ok(false)
}

/// 引数の名前を副表から取る呼び出し。[`exec_rare`] と同じ値を返す（関数の呼び出しの後は `Ok(true)`: 呼び出し中に debug が始まった
/// 可能性を拾う・#1）。
fn exec_rare_call(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, op: &Op) -> Result<bool, String> {
    match op {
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
                if kw.mut_mask != crate::vm::op::MUT_ARG_MASK {
                    let evaled: Vec<(Option<String>, Value, bool)> = args
                        .iter()
                        .enumerate()
                        .map(|(i, v)| (kw.arg_names[i].clone(), v.clone(), crate::vm::op::arg_is_mut(kw.mut_mask, i)))
                        .collect();
                    interp.check_let_elements(name, &evaled)?;
                    if kw.arg_names.iter().all(Option::is_none) {
                        buf.push(interp.call_builtin_by_name_evaled(name, args)?);
                        return Ok(false);
                    }
                }
                let named: Vec<(Option<String>, Value)> =
                    args.into_iter().zip(kw.arg_names.iter()).map(|(v, k)| (k.clone(), v)).collect();
                match interp.eval_builtin_evaled_named(name, named) {
                    Some(r) => buf.push(r?),
                    None => return Err(format!("NameError: '{name}' is not defined")),
                }
            }
            return Ok(false);
        }
        // キーワード／可変長引数つきのメソッド呼び出し（#27-c）。
        // `CallMethod` との違いは**引数名を添えること**だけ（dispatcher は同一）。
        Op::CallMethodKw(kw_idx) => {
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
            interp.check_let_method_args(&obj, name, &evaled)?;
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
        }
        Op::CallKw(i) => {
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
            interp.check_let_args(&callee, &evaled)?;
            let r = interp.call_value_evaled(
                callee,
                evaled,
                &chunk.names[kc.name_idx as usize],
                Some(chunk.spans[kc.span_idx as usize].clone()),
                kc.node_id,
            )?;
            buf.push(r);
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
        }
        _ => unreachable!("exec_rare_call: not a call: {op:?}"),
    }
    Ok(true)
}
