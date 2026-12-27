// vm/run/exec_op.rs — 1 命令の実行（`exec_op`）と、そこから呼ぶグローバルの読み出し・値の変換。ほかの本体は話題ごとのファイル（`*_ops.rs`・`op_helpers.rs`）。

use super::*;
use crate::interpreter::ops::item_fast::class_member_fast;
use crate::interpreter::{range_has, FastMethod};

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

/// `Chunk::global_refs[gi]` のグローバルを読む（#70）。
///
/// ⚠⚠ **`Op::LoadGlobal` と完全に同じ手順**でなければならない — 索引キャッシュのヒット判定、
/// 失効時の名前引きフォールバック、`NameError` の文言まで。違えると
/// 「融合したときだけ挙動が変わる」という最悪の形になる。
///
/// ⚠ `exec_op` は `#[inline(always)]` なので**アームに重い本体を書かない**（#10-b）。
/// ここは `#[inline]` に留めて、ミス経路が展開されないようにしてある。
#[inline]
pub(super) fn load_global_ref(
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

/// `Op::NewTypeValue` の本体（呼ぶ所に展開しない・2-9）: 頂上の `new_type` の値を、`steps` 段上の親の型の値に替える
/// （[`Interpreter::new_type_value`]）。
#[inline(never)]
fn new_type_value_top(interp: &Interpreter, buf: &mut [Value], steps: u8) -> Result<(), String> {
    let top = buf.last_mut().expect("NewTypeValue: 値がスタックに無い");
    let v = std::mem::replace(top, Value::None);
    *top = interp.new_type_value(v, steps)?;
    Ok(())
}

/// `Op::NewTypeAsBase` の本体（呼ぶ所に展開しない・open_bugs.md #44）: 頂上の値が一覧 `list` の `new_type` なら、親の型の値に替える
/// （[`Interpreter::new_type_as_base`]）。
#[inline(never)]
fn new_type_as_base_top(interp: &Interpreter, buf: &mut [Value], list: &str) -> Result<(), String> {
    let top = buf.last_mut().expect("NewTypeAsBase: 値がスタックに無い");
    let v = std::mem::replace(top, Value::None);
    *top = interp.new_type_as_base(v, list)?;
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

/// 単一命令を実行し、制御フローを返す。エラーは `Err` で返し、`run` がハンドラスタックへ回す。
///
/// ⚠ `#[inline(always)]`: 呼び出し元が `run` と `run_stepping` の **2 つ**になった時点で
/// `#[inline]` だけではインライン展開されなくなり、**通常経路が 3〜5% 退行した**（#1 で実測）。
/// バイトコードは byte-identical だったので、原因は生成コードではなくインライン判断だと特定できた。
///
/// ⚠ **重い op の本体はここに書かず `#[inline(never)]` の関数へ出す**（#10-b で実測）。
/// この関数は全呼び出し元へ展開されるので、その op を使わない Chunk まで巻き添えで遅くなる。
///
/// `FRAMES` は近道に載る Arrow の関数・メソッドの呼び出しを、同じループの中で段を積んで呼ぶか（[`Flow::Enter`]・`run_normal`
/// だけが真。speed_plan.md 3-1）。偽なら今までどおり Rust の再帰で呼ぶ（`run_stepping` / `run_budgeted`）。
/// `code` は `chunk.code`（呼ぶ側のループが持っている命令列。`run_normal` は段を移るときだけ取り直す・[`super::run_normal`]）。
#[inline(always)]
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
            if matches!(v, Value::PyObject(_)) {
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
        Op::CallLocal(slot, argc, _, mut_mask, span_idx, node_id) => {
            // 関数の値を積まずに枠から読んで段を積む（call_speed_plan.md 3-1）。外れたら何も変えずに外の関数へ（⚠ 外の関数は
            // `bool` を返す・[`call_local_slow`] の注意）
            let split = buf.len() - *argc as usize;
            if FRAMES {
                let span = &chunk.spans[*span_idx as usize];
                match interp.vm_enter_fn::<true>(buf, base + *slot as usize, split, *mut_mask, *node_id, *span_idx, Some(span)) {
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
        Op::CallGlobal(argc, _, cache_idx, mut_mask, span_idx, node_id) => {
            // 関数の値を積まずに大域から読んで段を積む（call_speed_plan.md 3-1）。外れたら何も変えずに外の関数へ（⚠ `bool` を返す）
            if FRAMES {
                let split = buf.len() - *argc as usize;
                let span = &chunk.spans[*span_idx as usize];
                let cache = &chunk.global_caches[*cache_idx as usize];
                match interp.vm_enter_global_fn(buf, cache, split, *mut_mask, *node_id, *span_idx, Some(span)) {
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
            // 外れたら汎用の経路（本体は `#[cold]` の `exec_rare`・layout_plan.md 2-1）
            exec_rare(interp, chunk, buf, base, cells, &code[ip])?;
            return Ok(Flow::NextAfterCall);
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
            // 外れたら汎用の経路（本体は `#[cold]` の `exec_rare`・layout_plan.md 2-1）
            exec_rare(interp, chunk, buf, base, cells, &code[ip])?;
            return Ok(Flow::NextAfterCall);
        }
        Op::LetTuple(i) => {
            // #27-c: `let a, b = t`。本体は `#[inline(never)]`（`exec_op` を太らせない）。
            let v = buf.pop().unwrap();
            let_tuple(interp, chunk, buf, base, cells, *i, v)?;
        }
        Op::LetTupleParts(i, n) => {
            let_tuple_parts(interp, chunk, buf, base, cells, *i, *n)?;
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
        Op::StrConcat(n) => {
            str_concat_op(interp, buf, *n as usize)?;
        }
        // 変数の文字列へ足す 2 つの命令（3-13 の ⅴ）はアームを 1 つにする（アームを分けると、ほかの命令の速さが揺れた: VM の空のループ 12.8 → 15.0 ns）
        op @ (Op::StrAppendLocal(..) | Op::StrAppendGlobal(..)) => {
            str_append_op(interp, chunk, buf, base, op)?;
        }
        Op::SetIndex => {
            set_index_op(interp, buf)?;
        }
        Op::SetIndexLocal(slot) => {
            set_index_local_op(interp, buf, base + *slot as usize)?;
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
        Op::BuildDictOver(n, i) => overwritten::build_dict_over(interp, chunk, buf, base, cells, *n, *i)?,
        Op::SeqFinish(kind) => {
            let acc = buf.pop().expect("SeqFinish: 蓄積リストがスタックに無い");
            buf.push(interp.vm_seq_finish(acc, *kind)?);
        }
        Op::PackElems(kind) => pack_elems_top(buf, *kind),
        Op::NewTypeValue(steps) => new_type_value_top(interp, buf, *steps)?,
        Op::NewTypeAsBase(i) => new_type_as_base_top(interp, buf, &chunk.names[*i as usize])?,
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
        // 2-4 の超命令は 1 つのアームにまとめ、`&Op` を外の関数に渡す（`SubscriptLocalConst` のアームを足した版は、`run_normal` の割り当てが
        //   動いて VM の空のループが 19 → 28 ns に遅くなった・layout_plan.md 2-4）
        op @ (Op::SubscriptLocalConst(..) | Op::SetAttrLocal2(..)) => fused_local_op(interp, chunk, buf, base, op)?,
        Op::BuildEmptyListOf(kind) => buf.push(Value::List(crate::interpreter::ListRef::from_data(
            crate::interpreter::ListData::with_kind(crate::ast::ListElemKind::from_u8(*kind), 0),
        ))),
        Op::Yield => {
            // ⚠⚠ **ここでディスパッチループを抜ける**（bug_fix.md B13）。
            //    以前は共有バッファへ積むだけで本体は最後まで走っていた（先行評価）。
            let v = buf.pop().unwrap();
            return Ok(Flow::Suspend(v));
        }

        // まれな命令（layout_plan.md 2-1）: 本体は `#[cold]` の `exec_rare`（`rare_ops.rs`）に置き、全部の振り分けのループ
        // （`run_normal` など・この関数を展開する）を小さくする。⚠ 外の関数は `bool` を返し、`Flow` はここで作る
        // （`Result<Flow, String>` をそのまま返すとループの状態がレジスタから追い出される・vm-pitfalls）
        op @ (Op::CallBuiltinKw(..)
        | Op::CallTemplate(..)
        | Op::MakeCode(..)
        | Op::MetaInfo(..)
        | Op::AsyncSubmit(..)
        | Op::StaticStore(..)
        | Op::LoadStatic(..)
        | Op::StoreStatic(..)
        | Op::CheckPyAttr(..)
        | Op::CheckPyRead(..)
        | Op::CheckArgTypes(..)
        | Op::BuildSlice
        | Op::DeclareName(..)
        | Op::EventSubscribe(..)
        | Op::EventUnsubscribe
        | Op::GetTraitAttr(..)
        | Op::SetTraitAttr(..)
        | Op::FreezeVar(..)
        | Op::DictMerge
        | Op::SeqExtend) => {
            if exec_rare(interp, chunk, buf, base, cells, op)? {
                return Ok(Flow::NextAfterCall);
            }
        }
    }
    Ok(Flow::Next)
}
