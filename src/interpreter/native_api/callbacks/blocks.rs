// native_api/callbacks/blocks.rs — フィールドのブロックのポインタを返すコールバックと、ポインタから直接読み書きする経路。

use super::*;

/// `attr_blocks`（copy_alloc_speed_plan.md 7-18）: 同じ親の `n` 個のフィールドが持つインスタンスの先頭のブロックのポインタを、親を 1 回だけ
/// たどって `out[i]` へ書く。1 件ごとの結果は `attr_block` を `reqs[i]` で呼んだのと同じ（読み出しの IC が当たり、slot が今持って
/// いる値が表のとおりのクラスのインスタンスのときだけポインタ・ほかは空）。先に積まれたエラーがある・親がインスタンスでないなら
/// 全部空。アリーナには積まない。
/// ⚠ 外れた件をここで読み直さない（`attr_block` と同じ理由）。生成コードがその件の IC のセルで `get_attr_ic` を呼んで埋める。
/// ⚠ 親も子も借りずに読む（`try_borrow_unguarded`・7-22）。可変に借りられているインスタンスはその件を空にする（従来の経路へ）。
///   以前は `borrow()` で借りていた: 借用のフラグを書いて戻す 2 回の書き込みと、`instance_block` の呼び出し・`out.fill` の
///   `memset` が、1 回ごとの固定費だった（借りられていたら panic だった）
pub(super) extern "C-unwind" fn ar_attr_blocks(parent_h: i64, n: i32, reqs: *const AttrBlockReq, out: *mut *mut u64) {
    use std::sync::atomic::{AtomicU64, Ordering};
    if n <= 0 || reqs.is_null() || out.is_null() {
        return;
    }
    // SAFETY: 生成コードは `n` 件の表と `n` 個の `ptr` の領域を渡す
    let reqs = unsafe { std::slice::from_raw_parts(reqs, n as usize) };
    let out = unsafe { std::slice::from_raw_parts_mut(out, n as usize) };
    let clear = |out: &mut [*mut u64]| {
        for o in out.iter_mut() {
            *o = std::ptr::null_mut();
        }
    };
    if parent_h < 3 {
        clear(out);
        return;
    }
    with_state_once(|s| {
        // 状態も借りずに読む（speed_plan.md 5-1）。可変に借りられていれば全部空
        // SAFETY: 読み終わるまで状態を書く者はいない（このコールバックは利用者のコードも、状態を書く関数も呼ばない）
        let Ok(st) = (unsafe { s.try_borrow_unguarded() }) else {
            clear(out);
            return;
        };
        if st.error.is_some() {
            clear(out);
            return;
        }
        let Some(Value::Instance(rc)) = st.arena.get(parent_h as usize) else {
            clear(out);
            return;
        };
        // SAFETY: 読むだけで、読み終わるまで誰も可変に借りない（コールバックの中で利用者のコードを呼ばない）
        let Ok(inst) = (unsafe { rc.try_borrow_unguarded() }) else {
            clear(out);
            return;
        };
        for (r, slot) in reqs.iter().zip(out.iter_mut()) {
            *slot = std::ptr::null_mut();
            if r.ic_cell.is_null() || r.class_cell.is_null() || r.desc.is_null() {
                continue;
            }
            // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（`read_ic_hit` と同じ）
            let packed = unsafe { &*(r.ic_cell as *const AtomicU64) }.load(Ordering::Relaxed);
            let Some((idx, _)) = inst.ic_slot(packed, || debug_field_name(r.name, r.name_len as i32)) else {
                continue;
            };
            if let Some(child) = inst.field_instance(idx) {
                *slot = instance_block(child, r.desc, r.class_cell);
            }
        }
    })
}

/// `num_field_ptr`（copy_alloc_speed_plan.md 7-16）: `x.f op= v`（数値のフィールド）を生成コードが 1 回で行うための、フィールドの
/// 値のポインタ。返すのは、レシーバが raw レイアウトでないクラスのインスタンスで、読み出しの IC が当たり（アクセスレベルは問わない・
/// 型検査が確かめた・call_speed_plan.md 5-5）、
/// スロットが初期化済みで可変のフラグが立ち（`let` のフィールド・凍ったインスタンスはフラグがクリアされている）、`kind` どおりの
/// `Value::Int`（0）/ `Value::Float`（1）を持つときだけ。生成コードはそこへ `old op v` を直接書く: 値の型は変わらず（宣言の
/// 型の検査 `store_field` を通る値と同じ）、可変のフラグもそのまま。ほかは空を返し、生成コードは従来の経路（同じ IC のセルで
/// 読む・`attr_assign_ic` で書く）へ回る。先に積まれたエラーがあれば空（従来の経路が何もしない）。
/// ⚠ ポインタは、次にコールバックを呼ぶまでの間だけ使える（スロットを差し替えるのはコールバックだけ）。
/// ⚠ 借りられない（誰かが借りたまま）なら空。
pub(super) extern "C-unwind" fn ar_num_field_ptr(obj_h: i64, name_ptr: *const u8, name_len: i32, cell: *mut u64, kind: i32) -> *mut u64 {
    num_field_ptr::<true>(obj_h, name_ptr, name_len, cell, kind)
}

/// `num_field_read_ptr`（speed_plan.md 2-5）: 読み出しのためのポインタ。[`ar_num_field_ptr`] と同じ条件で、スロットの可変のフラグは見ない。
pub(super) extern "C-unwind" fn ar_num_field_read_ptr(obj_h: i64, name_ptr: *const u8, name_len: i32, cell: *mut u64, kind: i32) -> *mut u64 {
    num_field_ptr::<false>(obj_h, name_ptr, name_len, cell, kind)
}

#[inline(always)]
fn num_field_ptr<const WRITE: bool>(obj_h: i64, name_ptr: *const u8, name_len: i32, cell: *mut u64, kind: i32) -> *mut u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    if cell.is_null() || obj_h < 3 || name_len <= 0 || name_ptr.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `read_ic_hit` と同じ（生成コードが渡すのは DLL 内の `i64` の大域）
    let packed = unsafe { &*(cell as *const AtomicU64) }.load(Ordering::Relaxed);
    if packed == 0 {
        return std::ptr::null_mut();
    }
    with_state_once(|s| {
        // 状態も借りずに読む（speed_plan.md 5-1）。可変に借りられていれば空。⚠ インスタンスは借りる（書き込むポインタを返すので、
        // 誰も借りていないことを `try_borrow_mut` で確かめる）
        // SAFETY: 読み終わるまで状態を書く者はいない（このコールバックは利用者のコードも、状態を書く関数も呼ばない）
        let Ok(st) = (unsafe { s.try_borrow_unguarded() }) else { return std::ptr::null_mut() };
        if st.error.is_some() {
            return std::ptr::null_mut();
        }
        let Some(Value::Instance(rc)) = st.arena.get(obj_h as usize) else { return std::ptr::null_mut() };
        let Ok(mut inst) = rc.try_borrow_mut() else { return std::ptr::null_mut() };
        if inst.has_raw_layout() {
            return std::ptr::null_mut();
        }
        let Some((idx, _)) = inst.ic_slot(packed, || debug_field_name(name_ptr, name_len)) else {
            return std::ptr::null_mut();
        };
        let p = match kind {
            0 | 1 => inst.num_field_ptr(idx, kind == 1, WRITE),
            _ => None,
        };
        let Some(p) = p else { return std::ptr::null_mut() };
        if !WRITE {
            return p;
        }
        // 格納の入口の数え方は従来の経路（`assign_number_ic_hit`）と同じにする（数値は写さない・ポインタを返すときだけ数える）
        if cfg!(feature = "copy_stats") {
            if let Some(v) = inst.field_ref(idx) {
                crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Store, &v, true);
            }
        }
        p
    })
}

/// `expect_ret`（7-5）: ガードが外れて名前で呼んだメソッドの戻り値を、宣言の型どおりに開ける。
///
/// ガード付きの呼び出し（レシーバのクラスを型検査の注釈で決めた呼び出し）は、当たりの経路で `_impl` が返す生の `int` / `float`
/// をそのまま使う。外れるのは注釈と違うクラスの値が来たとき（型検査の穴を通ったとき）だけで、そのとき呼んだ別のクラスの
/// メソッドが宣言と違う型を返したら、黙って変換せずに `TypeError` にする（以前は `int` は `to_int` で切り捨て、`float` は
/// ボックスのまま続けていた・旧 known_problems.md #1）。
/// ⚠ 先に積まれたエラー・例外があれば何もしない（呼んだメソッドが投げた例外をこのエラーで上書きしない）。
/// ⚠ `int` に `bool` は通さない（Arrow の `bool` は `int` ではない）。`float` に `int` も通さない（VM はそのまま `int` で続ける）。
pub(super) extern "C-unwind" fn ar_expect_ret(h: i64, kind: i32, name_ptr: *const u8, name_len: i32) -> i64 {
    let (has_err, got) = with_state_once(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return (true, None);
        }
        let got = match (kind, h) {
            (0, n) if n >= 3 && (n as usize) < INT_CACHE_BASE => Some(n - 3),
            (0, n) if n >= 3 => match st.arena.get(n as usize) {
                Some(Value::Int(v)) => Some(*v),
                Some(Value::UInt(v)) => Some(*v as i64),
                _ => None,
            },
            (1, n) if n >= INT_CACHE_BASE as i64 => match st.arena.get(n as usize) {
                Some(Value::Float(f)) => Some(f.to_bits() as i64),
                _ => None,
            },
            _ => None,
        };
        (false, got)
    });
    if has_err {
        return 0;
    }
    if let Some(v) = got {
        return v;
    }
    let want = if kind == 1 { "float" } else { "int" };
    let name = native_str(name_ptr, name_len, "method name").unwrap_or("?");
    set_argument_error(format!(
        "TypeError: method '{name}' is declared to return '{want}', but the call returned '{}'",
        handle_type_name(h)
    ));
    0
}

/// `attr_block`（8-7）: 親の `name` のフィールドが持っているインスタンスの先頭のブロックのポインタ。アリーナには積まない。
///
/// 返すのは、読み出しの IC が当たり（セルが空・クラスが違う・public でないなら当たらない）、その slot が**今持っている値**が
/// 表のとおりのクラスのインスタンスのときだけ。外れたときにここで読み直さない: 外れたときの経路（`get_attr_val`）は一時値を返すことが
/// あり（ディスクリプタ・`import[rs]` のフィールド）、積まずにポインタだけ返すと、持ち主のいないブロックを指す。外れたら空を返し、
/// 生成コードが同じセルで `ar_get_attr_ic` を呼ぶ（そちらがセルを埋め、値をアリーナに積む）。
pub(super) extern "C-unwind" fn ar_attr_block(
    parent_h: i64,
    name_ptr: *const u8,
    name_len: i32,
    ic_cell: *mut u64,
    desc: *const crate::interpreter::value::DirectClassDesc,
    class_cell: *mut u64,
) -> *mut u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    if parent_h < 3 || ic_cell.is_null() || class_cell.is_null() || desc.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（`read_ic_hit` と同じ）
    let packed = unsafe { &*(ic_cell as *const AtomicU64) }.load(Ordering::Relaxed);
    with_state_once(|s| {
        let st = s.borrow();
        if st.error.is_some() {
            return std::ptr::null_mut();
        }
        let Some(Value::Instance(rc)) = st.arena.get(parent_h as usize) else { return std::ptr::null_mut() };
        // SAFETY: 読むだけで、読み終わるまで誰も可変に借りない（可変に借りられていれば空・従来の経路へ）
        let Ok(inst) = (unsafe { rc.try_borrow_unguarded() }) else { return std::ptr::null_mut() };
        let Some((idx, _)) = inst.ic_slot(packed, || debug_field_name(name_ptr, name_len)) else {
            return std::ptr::null_mut();
        };
        // インスタンスを持てるのは raw レイアウトでないクラスの slot だけ（raw レイアウトのフィールドは数値）
        match inst.field_instance(idx) {
            Some(child) => instance_block(child, desc, class_cell),
            None => std::ptr::null_mut(),
        }
    })
}

// ── ポインタから直接読み書きする経路（copy_alloc_speed_plan.md 8-2・D-13） ──────────────

/// セルに覚える値: 確かめたクラスの型記述子のポインタ（0 にならないので、0 の「まだ」と区別できる・object_memory_plan.md 2-1）。
pub(super) fn direct_cell_value(desc: crate::interpreter::ClassPtr) -> u64 {
    desc.addr() as u64
}

/// 生成コードの表を読む: (クラスの名前, フィールドごとの (名前, `direct_field_info`))。UTF-8 でない名前・負の長さは `None`。
///
/// # Safety
/// `desc` は [`DirectClassDesc`] と、それに続く `n_fields` 個の [`DirectFieldDesc`]（生成コードが DLL の中に置く定数）を指すこと。
pub(super) unsafe fn read_direct_desc<'a>(
    desc: *const crate::interpreter::value::DirectClassDesc,
) -> Option<(&'a str, Vec<(&'a str, u64)>)> {
    use crate::interpreter::value::{DirectClassDesc, DirectFieldDesc};
    let text = |p: *const u8, len: i64| -> Option<&'a str> {
        if p.is_null() || len <= 0 {
            return None;
        }
        // SAFETY: 関数の契約（生成コードが `len` バイトの定数を渡す）
        std::str::from_utf8(unsafe { std::slice::from_raw_parts(p, len as usize) }).ok()
    };
    // SAFETY: 関数の契約
    let head: &DirectClassDesc = unsafe { &*desc };
    // raw レイアウトは 24 フィールドまで（`RawLayout::from_fields`）、スロットを持つクラスは初期化のフラグがバイト 16〜23 にある数まで
    // （`DIRECT_SLOT_FIELDS_MAX`・object_memory_plan.md 3-1 の ⅰ）。それを超える表は読まない
    if !(1..crate::interpreter::value::DIRECT_SLOT_FIELDS_MAX as i64).contains(&head.n_fields) {
        return None;
    }
    let name = text(head.name, head.name_len)?;
    // SAFETY: 表は先頭の直後に `n_fields` 個続く（レイアウトは `repr(C)` で、どちらも 8 バイト境界）
    let fields = unsafe { std::slice::from_raw_parts(desc.add(1) as *const DirectFieldDesc, head.n_fields as usize) };
    let fields = fields.iter().map(|f| Some((text(f.name, f.name_len)?, f.info))).collect::<Option<Vec<_>>>()?;
    Some((name, fields))
}

/// `inst_block` の本体: インスタンスのクラスが生成コードの表のとおりなら、先頭のブロックのポインタ。
#[inline(always)]
fn instance_block(
    rc: &crate::interpreter::value::InstRef,
    desc: *const crate::interpreter::value::DirectClassDesc,
    cell: *mut u64,
) -> *mut u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    // SAFETY: 生成コードが渡すのは DLL 内の `i64` の大域（8 バイト境界）で、`AtomicU64` と同じレイアウト。
    let cell = unsafe { &*(cell as *const AtomicU64) };
    // SAFETY: 読むだけで、読み終わるまで誰も可変に借りない
    let Ok(inst) = (unsafe { rc.try_borrow_unguarded() }) else { return std::ptr::null_mut() };
    // ⚠ クラスは `inst.class` の型記述子で見る。ブロックの先頭の 8 バイトの番号で見る形を試すと k1 が 0.94x になった（`class` は
    //   どのインスタンスでも同じで速い記憶にあるが、ブロックはインスタンスごとの行で、ここでその行を待つことになる・7-22）
    let want = direct_cell_value(inst.class_desc());
    if cell.load(Ordering::Relaxed) != want && !fill_direct_cell(inst, desc, cell, want) {
        return std::ptr::null_mut();
    }
    // ブロックはインスタンスが生きている間動かない（プレフィックスと同じ確保・2-2）。
    // 生成コードは、このポインタを使う間そのインスタンスを借りている者がいない所でだけ読み書きする（D-13 ④）。
    rc.block_ptr()
}

/// [`instance_block`] のセルが外れたとき: 生成コードの表とクラスを突き合わせ、合えばセルを埋めて `true`。
#[cold]
#[inline(never)]
fn fill_direct_cell(
    inst: &crate::interpreter::value::InstanceData,
    desc: *const crate::interpreter::value::DirectClassDesc,
    cell: &std::sync::atomic::AtomicU64,
    want: u64,
) -> bool {
    // SAFETY: `desc` は生成コードが DLL の中に置いた表
    let Some((name, fields)) = (unsafe { read_direct_desc(desc) }) else { return false };
    if !inst.class().matches_direct_desc(name, &fields) {
        return false;
    }
    cell.store(want, std::sync::atomic::Ordering::Relaxed);
    true
}

/// `iter_begin_pinned`（object_memory_plan.md 3-1 の ⅱ の ⑤）: `for x in <list[クラス]>` の入口で、要素をアリーナへ積まずに回る経路。
///
/// - `obj_h`: 反復対象（静的な型が `list[クラス]`）
/// - `out`: 4 個の `i64` の領域。ピン留めの経路に入れたら `out[0]` = 要素のブロックのポインタの配列（`NativeIter::Pinned` のコピー）、
///   `out[1]` = 個数、`out[2]` = ピン留めのスロットの値の中の `InstRef` のスロットのポインタ（生成コードが反復ごとに要素のブロックのポインタを書く）、
///   `out[3]` = ピン留めのスロットのハンドル（ループ変数のハンドル）。入れなければ [`ar_iter_begin`] と同じ（`out[0]` / `out[1]`）で
///   `out[2]` = 0
/// - `desc` / `cell`: `inst_block` と同じ、クラスの型記述子の表と箇所ごとのセル
///
/// ピン留めの経路に入れるのは、エラーが積まれておらず、リストの要素が 1 個以上で、全部の要素のクラスが表のとおり（[`instance_block`]）で、
/// 空いたピン留めのスロットがあるときだけ。要素は入口で参照カウントを 1 つずつ足して写す（ループの中でリストを変えても入口の要素を回る・
/// VM と同じ）。ピン留めのスロットの位置は、表にあるピン留めの経路のイテレータの数（イテレータの表は積み上げで、捨てるときは上から）。
/// 戻り値はイテレータのハンドル（[`ar_iter_begin`] と同じ）。
pub(super) extern "C-unwind" fn ar_iter_begin_pinned(
    obj_h: i64,
    out: *mut i64,
    desc: *const crate::interpreter::value::DirectClassDesc,
    cell: *mut u64,
) -> i64 {
    // SAFETY: 生成コードは 4 個の `i64` の領域を渡す
    let out_all = unsafe { std::slice::from_raw_parts_mut(out, 4) };
    out_all[2] = 0;
    out_all[3] = 0;
    if !desc.is_null() && !cell.is_null() {
        let pinned = with_state(|s| {
            let mut st = s.borrow_mut();
            if obj_h < 3 {
                return None;
            }
            let l = match st.arena.get(obj_h as usize) {
                Some(Value::List(l)) => l.clone(),
                _ => return None,
            };
            begin_pinned(&mut st, &l, out_all, desc, cell)
        });
        if let Some(iter_h) = pinned {
            return iter_h;
        }
    }
    ar_iter_begin(obj_h, out)
}

/// `iter_begin_pinned_at`（object_memory_plan.md 3-1 の ⅴ の ②）: `for x in <obj>.<f>`（`f` はスロットを持つクラスの `list[クラス]` のスロット）をピン留めのスロットで回る
/// 入口。`slot` が空でなければスロットのポインタで、リストをアリーナに積まずに入る（入れなければ `iter_begin_at` と同じ経路）。空なら `obj_h`（今までの
/// 読み出しで得た `<obj>.<f>` のハンドル）で `iter_begin_pinned` と同じ。`out` / `desc` / `cell` は `iter_begin_pinned` と同じ。
pub(super) extern "C-unwind" fn ar_iter_begin_pinned_at(
    slot: *const u8,
    obj_h: i64,
    out: *mut i64,
    desc: *const crate::interpreter::value::DirectClassDesc,
    cell: *mut u64,
) -> i64 {
    if slot.is_null() {
        return ar_iter_begin_pinned(obj_h, out, desc, cell);
    }
    // SAFETY: 生成コードは 4 個の `i64` の領域を渡す
    let out_all = unsafe { std::slice::from_raw_parts_mut(out, 4) };
    out_all[2] = 0;
    out_all[3] = 0;
    if !desc.is_null() && !cell.is_null() {
        // SAFETY: 生成コードは表で確かめたブロックの、初期化のフラグが立った `list` のスロットだけを渡す。入口は利用者のコードを動かさない
        let l = unsafe { &*(slot as *const crate::interpreter::value::ListRef) };
        if let Some(iter_h) = with_state(|s| begin_pinned(&mut s.borrow_mut(), l, out_all, desc, cell)) {
            return iter_h;
        }
    }
    super::iter::ar_iter_begin_at(slot, obj_h, out)
}

/// [`ar_iter_begin_pinned`] のピン留めの経路（反復対象はリスト `l`）。入れなければ `None`（何も変えない）。
fn begin_pinned(
    st: &mut NativeCallState,
    l: &crate::interpreter::value::ListRef,
    out: &mut [i64],
    desc: *const crate::interpreter::value::DirectClassDesc,
    cell: *mut u64,
) -> Option<i64> {
    if st.error.is_some() {
        return None;
    }
    let slot = st.iter_table.iter().filter(|it| matches!(it, NativeIter::Pinned(_))).count();
    if slot >= crate::interpreter::native_api::PINNED_SLOTS {
        return None;
    }
    // 要素を読む間だけ借りる（書いている途中のリスト〔借用中〕は従来の経路へ）
    let l = l.try_borrow().ok()?;
    let refs = match l.obj_run() {
        // ポインタの配列（`list[クラス]`・3-1 の ⅲ の ④）: 配列を写さずに共有する（この `list` に書く側が配列を写す・`ObjRun`）。
        // 要素ごとの確かめ（クラスが表のとおりか・書くために借りていないか）は、生成コードが反復ごとにブロックのバイト 8〜15・バイト 0〜7 で行う（外れた反復は
        // 変数のブロックの領域を空にして今までのコールバックの経路・`emit_for_next`）。ここでは先頭の要素で照合のセルを埋める
        // ⚠ 以前（③）は要素ごとに表と照らして参照を足して写し、ループの後で捨てていた（k1 の 15%・k2 の 3 割）
        Some(run) => {
            if instance_block(run.first()?, desc, cell).is_null() {
                return None;
            }
            run
        }
        // `Value` の配列: 要素がみな表のとおりのインスタンスのときだけ、参照を足して写す。⚠ 先に要素の数だけ確保して積む
        // （`Option` へ集める形は個数の見込みが 0 で、伸ばし直しの確保が入口の費用の過半だった）
        None => {
            let xs = l.values()?;
            let mut refs = Vec::with_capacity(xs.len());
            for v in xs {
                match v {
                    Value::Instance(rc) if !instance_block(rc, desc, cell).is_null() => refs.push(rc.clone()),
                    _ => return None,
                }
            }
            crate::interpreter::value::ObjShare::from_vec(refs)
        }
    };
    drop(l);
    let first = refs.first()?;
    // SAFETY: スロットの値が指す要素は `refs`（表の `NativeIter::Pinned`）が捨てられるまで生かす。生成コードはスロットのハンドルを
    //   ループの外へ出さない（`arena_store.rs` の先頭）
    let payload = unsafe { st.arena.pin_alias(slot, first) };
    out[0] = refs.as_ptr() as i64;
    out[1] = refs.len() as i64;
    out[2] = payload as i64;
    out[3] = crate::interpreter::native_api::PINNED_BASE + slot as i64;
    let idx = st.iter_table.len();
    // 並びのポインタは表へ移しても変わらない（中身の確保は動かない・共有している間は誰も書かない）
    st.iter_table.push(NativeIter::Pinned(refs));
    Some(-((idx as i64) + 2))
}

pub(super) extern "C-unwind" fn ar_inst_block(h: i64, desc: *const crate::interpreter::value::DirectClassDesc, cell: *mut u64) -> *mut u64 {
    if h < 3 || cell.is_null() || desc.is_null() {
        return std::ptr::null_mut();
    }
    with_state_once(|s| {
        let st = s.borrow();
        // 先に積まれたエラーがあれば直接の経路に入れない（従来の経路が何もせずに戻る）
        if st.error.is_some() {
            return std::ptr::null_mut();
        }
        match st.arena.get(h as usize) {
            Some(Value::Instance(rc)) => instance_block(rc, desc, cell),
            _ => std::ptr::null_mut(),
        }
    })
}

/// 実行時の表の `drop_tagged`（object_memory_plan.md 3-21 の ⅷ）: 生成コードがタグ付きのエントリ（`Any`・Union などのフィールド・D-13）へ数・真偽値・
/// `None` をポインタで書いた後、スロットから読み出しておいた前の値（タグ `tag` と中身 `body`）を捨てる。前の値がポインタ（`str` / `list` / `dict` /
/// インスタンス）かボックスのときだけ呼ばれる（数などは捨てるオブジェクトが無い）。インタープリターにもアリーナにも触らない。
/// ⚠ 新しい値をスロットに置いてから捨てる（捨てることで動くコード〔Python のオブジェクトの後始末など〕がスロットを読んでも、前の値は見えない）。
/// `tagged_handle`（object_memory_plan.md 3-27 の ⅳ）: タグ付きの 16 バイト `p` の値をアリーナへ積み、ハンドルを返す（参照を 1 つ足す）。
pub(super) extern "C-unwind" fn ar_tagged_handle(p: *mut u64) -> i64 {
    // SAFETY: 生成コードは初期化済みのタグ付きの 16 バイト（ループの並びが持つ値を写した借りた領域など）だけを渡し、読む間は書き換えない
    let v = unsafe { (*crate::interpreter::value::view_tagged(p)).clone() };
    with_state(|s| s.borrow_mut().push_value(v))
}

/// `handle_tagged`（object_memory_plan.md 3-27 の ⅸ）: ハンドル `h` の値のタグと中身を `out`（16 バイト）へ書く。参照は足さない（呼ぶ側は `h` が生きている間だけ
/// 使う）。`None` / `int` / `float` / `bool` / インスタンス（中身はブロックのポインタ）のほかはタグ `BOXED` と中身 0 で、呼ぶ側はハンドルのまま
/// 今までの経路で扱う（分けるための判定で、値を取り違えない）。
pub(super) extern "C-unwind" fn ar_handle_tagged(h: i64, out: *mut u64) {
    use crate::interpreter::value::{owned_addr::{self, HeapKind}, tagged_tag as tg};
    let (t, body) = with_state_once(|s| {
        let st = s.borrow();
        match st.arena.get(h as usize) {
            Some(Value::None) => (tg::NONE, 0),
            Some(Value::Bool(b)) => (tg::BOOL, *b as u64),
            Some(Value::Int(n)) => (tg::INT, *n as u64),
            Some(Value::Float(f)) => (tg::FLOAT, f.to_bits()),
            Some(v @ Value::Instance(_)) => match owned_addr::of_value(v, HeapKind::Instance) {
                Some(p) => (tg::INST, p as u64),
                None => (tg::BOXED, 0),
            },
            _ => (tg::BOXED, 0),
        }
    });
    // SAFETY: 生成コードは関数の入口に取った 8 バイト境界の 16 バイトを渡す
    unsafe {
        *out = t;
        *out.add(1) = body;
    }
}

pub(super) extern "C-unwind" fn ar_drop_tagged(tag: u64, body: u64) {
    // SAFETY: 生成コードはスロットから読み出した 16 バイトを渡し、スロットには新しい値を書いてある（前の値の参照はここへ移った）
    unsafe { crate::interpreter::value::drop_tagged_parts(tag, body) }
}
