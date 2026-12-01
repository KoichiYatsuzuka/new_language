// vm/run/hot.rs — 軽い命令だけを回す内側のループ（call_speed_plan.md 4-3・§3.8）。
//
// 状態は命令・定数・局所変数・積み場の頂上と終わりのポインタだけで、外の関数を呼ばない（`run_normal` の中でもレジスタに乗る。
// `Vec` の長さを命令ごとに読み書きし、容量を確かめる形〔§3.7 の 1・4〕が消える）。
// 属性の読み出し（`GET_ATTR_L` / `GET_ATTR_L2`・4-5）は IC が当たって欄の値を写すだけで済むときだけ扱う（`write_field_light`）。
// ⚠⚠ 約束: 命令を**最後までやり切るか、まったく触らずに抜ける**かのどちらか。扱えない命令・値（何かを持つ値・容量が足りない・
//   特化の計算が `None`）に来たら、その命令の位置で抜け、呼んだ側（`run_normal`）が `exec_op` で実行する。⇒ ここでは誤りも
//   巻き戻しも起きず、結果は `exec_op` の腕の速い道と同じ（計算は同じ関数）。
// ⚠ 中にいる間は `buf` の長さが古い（抜けるときに書き戻す）。その間に `buf` を見る者はいない（外の関数を呼ばない）。

use super::*;
use crate::interpreter::range_has;

/// [`run_hot`] が扱う命令か（入っても何もせず抜ける出入りを、重い命令が続く所で省く）。
#[inline(always)]
pub(super) fn starts_hot(op: &Op) -> bool {
    matches!(
        op,
        Op::LoadLocal(_)
            | Op::TakeLocal(_)
            | Op::StoreLocal(_)
            | Op::Pop
            | Op::Const(_)
            | Op::Nil
            | Op::IntBinLL(..)
            | Op::IntBinLC(..)
            | Op::FloatBinLL(..)
            | Op::FloatBinLC(..)
            | Op::IntBinSS(_)
            | Op::FloatBinSS(_)
            | Op::Jump(_)
            | Op::JumpIfFalse(_)
            | Op::JumpIfFalseOrPop(_)
            | Op::JumpIfTrueOrPop(_)
            | Op::Swap
            | Op::Dup
            | Op::StoreLocalDeepCopy(_)
            | Op::ForRange(..)
            | Op::GetAttrLocal(..)
            | Op::GetAttrLocal2(..)
    )
}

/// `code[ip]` から軽い命令を続けて実行し、扱えない命令の位置を返す（その命令は実行していない）。
/// `base` は今の段の局所変数の始まり（`buf[base..]`）。
/// ⚠ `#[inline(always)]`（`run_normal` の中の入れ子のループにする）。`#[inline(never)]` の別の関数にした試作（4-3 の A2）は、
///   区間は同じだが、命令の種類を混ぜた並びが速くならなかった（傾き 6.1 ns 対 4.1 ns・振り分けが 1 か所の間接ジャンプに集まり、
///   配置によって予測が外れたと見ている）。
/// ⚠ [`starts_hot`] と下の腕は同じ命令の並びに保つ（`starts_hot` にだけある命令は入ってすぐ抜けるだけ・腕にだけある命令は
///   内側に入った後でしか扱われない）。
#[inline(always)]
pub(super) fn run_hot(chunk: &Chunk, code: &[Op], buf: &mut Vec<Value>, base: usize, ip: usize) -> usize {
    let consts = &chunk.consts[..];
    debug_assert!(ip < code.len() && base <= buf.len());
    // SAFETY: 欄の番号・飛び先・定数の番号はコンパイラが範囲を保証する（debug ビルドでは確かめる）。積むときは `sp < limit` を
    //   確かめる。命令列は `RETURN` / `RETURN_NIL` で終わる（ここでは扱わない）ので、扱った命令の次は命令列の中にある。
    //   `sp` より下は初期化済みの欄で、抜けるときに長さを `sp` に合わせる
    unsafe {
        let start = buf.as_mut_ptr();
        let locals = start.add(base);
        let limit = start.add(buf.capacity());
        let mut sp = start.add(buf.len());
        let code_p = code.as_ptr();
        let consts_p = consts.as_ptr();
        let mut ip = code_p.add(ip);
        macro_rules! local {
            ($s:expr) => {{
                let s = $s as usize;
                debug_assert!(locals.add(s) < sp, "a local slot is below the operand stack");
                locals.add(s)
            }};
        }
        macro_rules! konst {
            ($i:expr) => {{
                let i = $i as usize;
                debug_assert!(i < consts.len());
                consts_p.add(i)
            }};
        }
        macro_rules! jump {
            ($t:expr) => {{
                let t = $t as usize;
                debug_assert!(t < code.len());
                ip = code_p.add(t);
                continue;
            }};
        }
        loop {
            debug_assert!(ip < code_p.add(code.len()));
            match &*ip {
                // 何も持たない値なら、取り出しても写しても同じ（欄に残った数は読まれない）
                Op::LoadLocal(s) | Op::TakeLocal(s) => {
                    let src = local!(*s);
                    if sp == limit || !is_plain(&*src) {
                        break;
                    }
                    copy_plain(src, sp);
                    sp = sp.add(1);
                }
                Op::StoreLocal(s) => {
                    let dst = local!(*s);
                    let top = sp.sub(1);
                    if !(is_plain(&*top) && is_plain(&*dst)) {
                        break;
                    }
                    copy_plain(top, dst);
                    sp = top;
                }
                Op::Pop => {
                    let top = sp.sub(1);
                    if !is_plain(&*top) {
                        break;
                    }
                    sp = top;
                }
                Op::Const(i) => {
                    let c = konst!(*i);
                    if sp == limit || !is_plain(&*c) {
                        break;
                    }
                    copy_plain(c, sp);
                    sp = sp.add(1);
                }
                Op::Nil => {
                    if sp == limit {
                        break;
                    }
                    std::ptr::write(sp, Value::None);
                    sp = sp.add(1);
                }
                Op::IntBinLL(a, b, op) => {
                    let r = match (&*local!(*a), &*local!(*b)) {
                        (Value::Int(x), Value::Int(y)) => int_binop_specialized(*x, *y, op),
                        _ => None,
                    };
                    match r {
                        Some(v) if sp != limit => {
                            v.write(sp);
                            sp = sp.add(1);
                        }
                        _ => break,
                    }
                }
                Op::IntBinLC(a, ci, op) => {
                    let r = match (&*local!(*a), &*konst!(*ci)) {
                        (Value::Int(x), Value::Int(y)) => int_binop_specialized(*x, *y, op),
                        _ => None,
                    };
                    match r {
                        Some(v) if sp != limit => {
                            v.write(sp);
                            sp = sp.add(1);
                        }
                        _ => break,
                    }
                }
                Op::FloatBinLL(a, b, op) => {
                    let r = match (&*local!(*a), &*local!(*b)) {
                        (Value::Float(x), Value::Float(y)) => float_binop_specialized(*x, *y, op),
                        _ => None,
                    };
                    match r {
                        Some(v) if sp != limit => {
                            v.write(sp);
                            sp = sp.add(1);
                        }
                        _ => break,
                    }
                }
                Op::FloatBinLC(a, ci, op) => {
                    let r = match (&*local!(*a), &*konst!(*ci)) {
                        (Value::Float(x), Value::Float(y)) => float_binop_specialized(*x, *y, op),
                        _ => None,
                    };
                    match r {
                        Some(v) if sp != limit => {
                            v.write(sp);
                            sp = sp.add(1);
                        }
                        _ => break,
                    }
                }
                // 上の 2 つ（数）を結果 1 つに置き換える（`replace_top2` と同じ結果・捨てる値は何も持たない）
                Op::IntBinSS(op) => {
                    let (a, b) = (sp.sub(2), sp.sub(1));
                    let r = match (&*a, &*b) {
                        (Value::Int(x), Value::Int(y)) => int_binop_specialized(*x, *y, op),
                        _ => None,
                    };
                    let Some(v) = r else { break };
                    v.write(a);
                    sp = b;
                }
                Op::FloatBinSS(op) => {
                    let (a, b) = (sp.sub(2), sp.sub(1));
                    let r = match (&*a, &*b) {
                        (Value::Float(x), Value::Float(y)) => float_binop_specialized(*x, *y, op),
                        _ => None,
                    };
                    let Some(v) = r else { break };
                    v.write(a);
                    sp = b;
                }
                Op::Jump(t) => jump!(*t),
                Op::JumpIfFalse(t) => {
                    let top = sp.sub(1);
                    let Value::Bool(b) = &*top else { break };
                    let b = *b;
                    sp = top;
                    if !b {
                        jump!(*t);
                    }
                }
                // `and` / `or`（頂上が真偽値のときだけ・ほかは `exec_op` の真偽の判定へ）
                Op::JumpIfFalseOrPop(t) => {
                    let top = sp.sub(1);
                    let Value::Bool(b) = &*top else { break };
                    if !*b {
                        jump!(*t);
                    }
                    sp = top;
                }
                Op::JumpIfTrueOrPop(t) => {
                    let top = sp.sub(1);
                    let Value::Bool(b) = &*top else { break };
                    if *b {
                        jump!(*t);
                    }
                    sp = top;
                }
                // 上の 2 つを入れ替える（`buf.swap` と同じ・値の種類を問わない。参照の数は変わらない）
                Op::Swap => std::ptr::swap(sp.sub(1), sp.sub(2)),
                Op::Dup => {
                    let top = sp.sub(1);
                    if sp == limit || !is_plain(&*top) {
                        break;
                    }
                    copy_plain(top, sp);
                    sp = sp.add(1);
                }
                // 何も持たない値の深い写しはその値（`bind_copy_fast` と同じ・⚠ `copy_stats` の計測では入口を数えるので通らない）
                Op::StoreLocalDeepCopy(s) if !cfg!(feature = "copy_stats") => {
                    let dst = local!(*s);
                    let top = sp.sub(1);
                    if !(is_plain(&*top) && is_plain(&*dst)) {
                        break;
                    }
                    copy_plain(top, dst);
                    sp = top;
                }
                // IC が当たり、欄の値を外の関数を呼ばずに写せるときだけ（`exec_op` の `GET_ATTR_L` の速い道と同じ結果・4-4）。
                // ⚠ 借用は `try_borrow`（書いている途中なら抜けて、`exec_op` が同じ借用で同じ誤りにする）
                Op::GetAttrLocal(slot, name_idx, cache_idx) => {
                    if sp == limit {
                        break;
                    }
                    let Value::Instance(inst_rc) = &*local!(*slot) else { break };
                    let Ok(inst) = inst_rc.try_borrow() else { break };
                    let cache = &chunk.attr_caches[*cache_idx as usize];
                    let Some((idx, _)) = inst.ic_slot(cache.0.get(), || &chunk.names[*name_idx as usize]) else { break };
                    if !write_field_light(&inst, idx, sp) {
                        break;
                    }
                    sp = sp.add(1);
                }
                // `local[slot].a.b`: 両方の IC が当たり、`a` が値の箱のインスタンスのときだけ（`get_attr_local2_op` の速い道と同じ）
                Op::GetAttrLocal2(slot, a_idx, b_idx) => {
                    if sp == limit {
                        break;
                    }
                    let Value::Instance(outer_rc) = &*local!(*slot) else { break };
                    let Ok(outer) = outer_rc.try_borrow() else { break };
                    let ca = &chunk.attr_caches[*a_idx as usize];
                    let Some((ia, _)) = outer.ic_slot(ca.0.get(), || &chunk.names[*a_idx as usize]) else { break };
                    if outer.has_raw_layout() {
                        break;
                    }
                    let Some(Some((Value::Instance(inner_rc), _))) = outer.boxed_fields.get(ia) else { break };
                    let Ok(inner) = inner_rc.try_borrow() else { break };
                    let cb = &chunk.attr_caches[*b_idx as usize];
                    let Some((ib, _)) = inner.ic_slot(cb.0.get(), || &chunk.names[*b_idx as usize]) else { break };
                    if !write_field_light(&inner, ib, sp) {
                        break;
                    }
                    sp = sp.add(1);
                }
                // `exec_op` の `FOR_RANGE` の数の道と同じ（次の数が i64 を越えるなら `stop`）
                Op::ForRange(slot, target_slot, exit_ip) => {
                    let c = local!(*slot);
                    let tgt = local!(*target_slot);
                    let (Value::Int(cur), Value::Int(stop), Value::Int(step)) = (&*c, &*c.add(1), &*c.add(2)) else {
                        break;
                    };
                    let (cur, stop, step) = (*cur, *stop, *step);
                    if !range_has(cur, stop, step) {
                        jump!(*exit_ip);
                    }
                    if !is_plain(&*tgt) {
                        break;
                    }
                    ScalarImg::int(cur.checked_add(step).unwrap_or(stop)).write(c);
                    ScalarImg::int(cur).write(tgt);
                }
                _ => break,
            }
            ip = ip.add(1);
        }
        buf.set_len(sp.offset_from(start) as usize);
        ip.offset_from(code_p) as usize
    }
}
