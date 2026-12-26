// vm/run/scalar_ops.rs — 数値の二項演算と真偽判定の高速パス。

use super::*;
use crate::interpreter::ops;

/// 値を捨てる（speed_plan.md 3-8）。数・真偽値・`None` は何も持たないので、`Value` を捨てる関数（`drop_in_place::<Value>`。
/// 種類が多く大きいのでアームに展開されず、数を捨てるだけでも呼び出しになる）を呼ばずに忘れる。ほかの種類は今までどおり捨てる。
/// ⚠ 忘れてよいのは何も持たない種類だけ（`Rc` を持つ種類を忘れると漏れる）。種類を足すときは、この並びに入れるか確かめる。
/// 文字列は `SharedText` だけを捨てる（数を 1 つ減らし、0 になったときだけ放す関数を呼ぶ・小さいのでその場に展開される）。
#[inline(always)]
pub(crate) fn drop_value(v: Value) {
    match v {
        Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::None => std::mem::forget(v),
        Value::Str(s) => drop(s),
        other => drop(other),
    }
}

/// スロット（局所変数・スタックの位置）を `v` で書き換え、古い値を [`drop_value`] で捨てる（`*slot = v` と同じ結果）。
#[inline(always)]
pub(crate) fn set_slot(slot: &mut Value, v: Value) {
    drop_value(std::mem::replace(slot, v));
}

/// スタックの頂上を捨てる（`buf.pop();` と同じ結果）。
#[inline(always)]
pub(crate) fn pop_drop(buf: &mut Vec<Value>) {
    if let Some(v) = buf.pop() {
        drop_value(v);
    }
}

/// 何も持たない種類（数・真偽値・`None`）か。⚠ [`drop_value`] / [`truncate_values`] の忘れてよい種類と同じ順序。
#[inline(always)]
pub(crate) fn is_plain(v: &Value) -> bool {
    matches!(v, Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::None)
}

/// 何も持たない値（[`is_plain`]）を `src` のスロットから `dst` のスロットへ写す（call_speed_plan.md 4-2）: 前半 16 バイトの型の無い写し。
/// `Value` を組み直さないので、`Value::clone` の種類ごとの振り分けと 32 バイトの一時領域を経ない。
/// ⚠ これらの種類の中身が前半 16 バイトに収まることは下の `const _` が確かめる（後半は詰め物で、写さなくてよい）。
/// SAFETY: `src` は何も持たない値のスロット、`dst` は `Value` を置けるスロット（古い値は呼ぶ側が手放してある）で、2 つは重ならない
#[inline(always)]
pub(crate) unsafe fn copy_plain(src: *const Value, dst: *mut Value) {
    // SAFETY: 呼ぶ側の約束
    unsafe { std::ptr::copy_nonoverlapping(src.cast::<u8>(), dst.cast::<u8>(), 16) }
}

/// `buf[i]` を積む（`buf.push(buf[i].clone())` と同じ結果）。何も持たない値なら写して真、ほかは何もせず偽。
#[inline(always)]
pub(crate) fn push_plain_copy(buf: &mut Vec<Value>, i: usize) -> bool {
    if !is_plain(&buf[i]) {
        return false;
    }
    buf.reserve(1);
    let n = buf.len();
    // SAFETY: `i < n` は上の添字で確かめた。`reserve(1)` で `n` 番のスロットがある。写してから長さを伸ばす
    unsafe {
        let p = buf.as_mut_ptr();
        copy_plain(p.add(i), p.add(n));
        buf.set_len(n + 1);
    }
    true
}

/// 頂上を取り出して `buf[i]` に置く（`let v = buf.pop(); set_slot(&mut buf[i], v)` と同じ結果）。頂上も古い値も何も持たない
/// 値なら写して真、ほかは何もせず偽。
#[inline(always)]
pub(crate) fn store_plain_copy(buf: &mut Vec<Value>, i: usize) -> bool {
    let top = buf.len() - 1;
    if !(is_plain(&buf[top]) && is_plain(&buf[i])) {
        return false;
    }
    debug_assert!(i < top, "a local slot is below the operand stack");
    // SAFETY: `i < top < len`（局所変数のスロットは積み場より下）。古い値は何も持たないので上書きしてよい。写してから長さを縮める
    unsafe {
        let p = buf.as_mut_ptr();
        copy_plain(p.add(top), p.add(i));
        buf.set_len(top);
    }
    true
}

/// インスタンスのスロット `idx` の値を `dst` に置く（`field_value(idx)` を置くのと同じ結果）。真なら置いた、偽（未初期化）なら何もしない。
/// ⚠⚠ 値は行き先へ**16 バイトの 1 回の書き込み**で置く。`field_value` の戻り値（`Option<Value>`）や外の関数の `Value::clone` の
///   結果を受けて置くと、外の関数が一時領域に書いた値をアームがすぐ 16 バイトずつ読み直して止まる（区間の 7〜9%・call_speed_plan.md 4-4）。
///   何も持たない値はスロットから 16 バイトで写し、生のレイアウト（raw layout）の数は [`ScalarImg`] で、インスタンスは参照カウントを足して
///   16 バイトで写す。ほかの種類は今までどおり `clone`。
/// SAFETY: `dst` は `Value` を置けるスロットで、`inst` の中と重ならない
#[inline(always)]
pub(crate) unsafe fn write_field(inst: &crate::interpreter::value::InstanceData, idx: usize, dst: *mut Value) -> bool {
    if inst.has_raw_layout() {
        let Some(img) = raw_field_img(inst, idx) else { return false };
        // SAFETY: 呼ぶ側の約束
        unsafe { img.write(dst) };
        return true;
    }
    let Some((kind, p)) = inst.slot_at(idx) else { return false };
    // SAFETY: 呼ぶ側の約束。`p` は初期化済みのスロット（種類 `kind`）
    unsafe { write_slot_value::<false>(kind, p, dst) }
}

/// スロット `p`（種類 `kind`・初期化済み）の値を `dst` に置く（[`write_clone`] と同じ結果・型ごとのスロットは値を作って 1 回で置く・
/// object_memory_plan.md 2-6 の ⅲ）。`LIGHT` なら外の関数を呼ばない種類（数・真偽値・`None`・インスタンス）だけで、ほかは偽。
/// SAFETY: `p` は初期化済みのスロットで、`dst` は `Value` を置けるスロット（重ならない）
#[inline(always)]
unsafe fn write_slot_value<const LIGHT: bool>(kind: crate::interpreter::value::SlotKind, p: *mut u64, dst: *mut Value) -> bool {
    use crate::interpreter::value::SlotKind;
    // SAFETY: 呼ぶ側の約束
    unsafe {
        match kind {
            SlotKind::F64 => std::ptr::write(dst, Value::Float(*(p as *const f64))),
            SlotKind::I64 => std::ptr::write(dst, Value::Int(*(p as *const i64))),
            SlotKind::Bool => std::ptr::write(dst, Value::Bool(*p != 0)),
            SlotKind::Inst => {
                let r = &*(p as *const crate::interpreter::InstRef);
                std::ptr::write(dst, Value::Instance(r.clone()));
            }
            // タグ付きのスロット（D-13・3-6 の ⅱ）: 外の関数を呼ばない種類は値を作って置き、ほかは見せる値を写す
            SlotKind::Val => {
                if !crate::interpreter::value::write_light_tagged(p, dst) {
                    if LIGHT {
                        return false;
                    }
                    write_clone(&crate::interpreter::value::view_tagged(p), dst);
                }
            }
            SlotKind::Str if !LIGHT => {
                std::ptr::write(dst, Value::Str((*(p as *const crate::shared_text::SharedText)).clone()))
            }
            SlotKind::List if !LIGHT => std::ptr::write(dst, Value::List((*(p as *const crate::interpreter::ListRef)).clone())),
            SlotKind::Dict if !LIGHT => std::ptr::write(dst, Value::Dict((*(p as *const crate::interpreter::DictRef)).clone())),
            SlotKind::Str | SlotKind::List | SlotKind::Dict => return false,
        }
    }
    true
}

/// [`write_field`] の、外の関数を呼ばない場合だけ（内側のループ・call_speed_plan.md 4-5）: 何も持たない値・インスタンス・生の配列の数。
/// ほかの種類と未初期化のスロットは何もせず偽。
/// SAFETY: [`write_field`] と同じ
#[inline(always)]
pub(crate) unsafe fn write_field_light(inst: &crate::interpreter::value::InstanceData, idx: usize, dst: *mut Value) -> bool {
    if inst.has_raw_layout() {
        let Some(img) = raw_field_img(inst, idx) else { return false };
        // SAFETY: 呼ぶ側の約束
        unsafe { img.write(dst) };
        return true;
    }
    let Some((kind, p)) = inst.slot_at(idx) else { return false };
    // SAFETY: 呼ぶ側の約束。`p` は初期化済みのスロット（種類 `kind`）
    unsafe { write_slot_value::<true>(kind, p, dst) }
}

/// `v.clone()` を `dst` に置く（[`write_field`] の注意: なるべく 16 バイトの 1 回の書き込みで）。
/// SAFETY: `dst` は `Value` を置けるスロットで、`v` と重ならない
#[inline(always)]
pub(crate) unsafe fn write_clone(v: &Value, dst: *mut Value) {
    // SAFETY: 呼ぶ側の約束
    unsafe {
        match v {
            Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::None => copy_plain(v, dst),
            // `Rc` 1 つ（8 バイト）の種類: 参照カウントを足し、種類の番号と `Rc` を前半 16 バイトで写す（`clone` と同じ結果）
            Value::Instance(rc) => {
                rc.increment_strong_count();
                copy_plain(v, dst);
                debug_assert!(matches!(&*dst, Value::Instance(r) if crate::interpreter::InstRef::ptr_eq(r, rc)), "Value::Instance is not in the first 16 bytes");
            }
            _ => std::ptr::write(dst, v.clone()),
        }
    }
}

/// 生のレイアウト（raw layout）のスロット `idx` の数（未初期化なら `None`）。⚠ `InstanceData::field_value` の raw のアームと同じ変換に保つこと。
#[inline(always)]
fn raw_field_img(inst: &crate::interpreter::value::InstanceData, idx: usize) -> Option<ScalarImg> {
    use crate::interpreter::value::RawWidth;
    if !inst.slot_initialized(idx) {
        return None;
    }
    let desc = inst.class().raw_layout.as_ref()?.fields.get(idx)?;
    let bytes = inst.raw_bytes();
    let o = desc.byte_offset;
    Some(match desc.width {
        RawWidth::I8 => ScalarImg::int(bytes[o] as i8 as i64),
        RawWidth::U8 => ScalarImg::int(bytes[o] as i64),
        RawWidth::I16 => ScalarImg::int(i16::from_le_bytes([bytes[o], bytes[o + 1]]) as i64),
        RawWidth::U16 => ScalarImg::int(u16::from_le_bytes([bytes[o], bytes[o + 1]]) as i64),
        RawWidth::I32 => ScalarImg::int(i32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as i64),
        RawWidth::U32 => ScalarImg::int(u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as i64),
        RawWidth::I64 | RawWidth::U64 => ScalarImg::int(i64::from_le_bytes(bytes[o..o + 8].try_into().unwrap())),
        RawWidth::F32 => ScalarImg::float(f32::from_le_bytes(bytes[o..o + 4].try_into().unwrap()) as f64),
        RawWidth::F64 => ScalarImg::float(f64::from_le_bytes(bytes[o..o + 8].try_into().unwrap())),
    })
}

/// 前半 16 バイトだけ写した値（コンパイルのときの照合）。
const fn head16(v: &std::mem::ManuallyDrop<Value>) -> std::mem::MaybeUninit<Value> {
    let mut m = std::mem::MaybeUninit::<Value>::uninit();
    // SAFETY: 16 バイトは `Value`（32 バイト）の中
    unsafe { std::ptr::copy_nonoverlapping(v as *const std::mem::ManuallyDrop<Value> as *const u8, m.as_mut_ptr() as *mut u8, 16) };
    m
}
const _: () = {
    const M: i64 = 0x1234_5678_9abc_def0;
    // SAFETY: [`img_value`] と同じ（前半 16 バイトだけで読めなければ、コンパイルのエラーになる）
    unsafe {
        assert!(matches!(head16(&std::mem::ManuallyDrop::new(Value::Int(M))).assume_init_ref(), Value::Int(y) if *y == M));
        assert!(matches!(head16(&std::mem::ManuallyDrop::new(Value::Float(-2.5))).assume_init_ref(), Value::Float(y) if *y == -2.5));
        assert!(matches!(head16(&std::mem::ManuallyDrop::new(Value::Bool(true))).assume_init_ref(), Value::Bool(true)));
        assert!(matches!(head16(&std::mem::ManuallyDrop::new(Value::None)).assume_init_ref(), Value::None));
    }
};

/// スタックを `len` まで縮める（`buf.truncate(len)` と同じ結果）。
/// ⚠ 捨てる順も `truncate` と同じ（下から）。Python のオブジェクトを放すと CPython の後始末（デストラクタ）が走りうるので、順を変えない。
/// ⚠ 値はスロットに置いたまま捨てる（`drain(..).for_each(drop_value)` は値を 1 つずつ一時領域へ写してから種類を読み、書いた
///   ばかりの数を幅の違う読み込みで読み直して止まる・call_speed_plan.md 2-4）。忘れてよい種類は [`drop_value`] と同じ。
/// ⚠ 先に長さを縮める（捨てている途中で後始末が誤っても、捨てたスロットを `Vec` がもう一度捨てない。`truncate` と同じ）。
#[inline(always)]
pub(crate) fn truncate_values(buf: &mut Vec<Value>, len: usize) {
    let n = buf.len();
    if n > len {
        // SAFETY: `len..n` は初期化済みのスロットで、長さを `len` に縮めたので `Vec` の手を離れている。各スロットを 1 度だけ捨てる
        unsafe {
            buf.set_len(len);
            let p = buf.as_mut_ptr();
            for i in len..n {
                let q = p.add(i);
                match &*q {
                    Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::None => {}
                    _ => std::ptr::drop_in_place(q),
                }
            }
        }
    }
}

/// 束縛のコピー（`Interpreter::bind_copy`）。コピーも検査も要らない値（`Interpreter::is_plain_scalar`: 数・真偽値・`None`・文字列）は
/// 呼ばずにそのまま返す（`bind_copy` も同じ値を返す。引数の束縛 `bind_param_value` と同じ近道・speed_plan.md 3-8）。
/// ⚠ `copy_stats` の計測では近道を通らない（入口に来た回数を今までどおり数える）。
#[inline(always)]
pub(super) fn bind_copy_fast(interp: &mut Interpreter, mode: BindCopy, v: Value) -> Result<Value, String> {
    if !cfg!(feature = "copy_stats") && Interpreter::is_plain_scalar(&v) {
        Ok(v)
    } else {
        interp.bind_copy(mode, v)
    }
}

/// 数・真偽値の結果を、`Value` の前半 16 バイトの姿のまま持つ（call_speed_plan.md 2-4）。
///
/// ⚠⚠ スロットへは**16 バイトの 1 回の書き込み**で置く（[`ScalarImg::push`] / [`ScalarImg::set`]）。`Value::Int(x)` と書いて置くと、
///   種類の 1 バイトと中身の 8 バイトを別々に書き、次の命令がその値を 16 バイトずつ読んで写す（`STORE_LOCAL` が頂上を取り出す・
///   `Option<Value>` を受けた側が積む）とき、書いたばかりの値を幅の違う読み込みで読み直して止まる（store forwarding の失敗・
///   2-3 の段の記録と同じ仕組み）。
/// 姿（種類の番号の位置・中身の位置）はコンパイルのときに確かめる（下の `const _`）。
#[derive(Clone, Copy)]
pub(crate) struct ScalarImg {
    lo: u64,
    hi: u64,
}

/// `Value` の種類の 1 バイト（先頭）を読む（コンパイルのときだけ使う）。
const fn tag_byte(v: &std::mem::ManuallyDrop<Value>) -> u8 {
    // SAFETY: 種類の番号は先頭の 1 バイト（下の `const _` が姿を確かめる。違えば読み出しか照合がコンパイルのエラーになる）
    unsafe { *(v as *const std::mem::ManuallyDrop<Value> as *const u8) }
}
const INT_TAG: u64 = tag_byte(&std::mem::ManuallyDrop::new(Value::Int(0))) as u64;
const FLOAT_TAG: u64 = tag_byte(&std::mem::ManuallyDrop::new(Value::Float(0.0))) as u64;
const BOOL_TAG: u64 = tag_byte(&std::mem::ManuallyDrop::new(Value::Bool(false))) as u64;

/// 姿を `Value` として読み直す（コンパイルのときの照合）。
const fn img_value(img: ScalarImg) -> std::mem::MaybeUninit<Value> {
    let mut m = std::mem::MaybeUninit::<Value>::uninit();
    // SAFETY: 前半 16 バイトだけ書く。後半は数・真偽値では使わない詰め物（種類の番号か中身が後半にあれば、読み直しが
    //   初期化していない値を読むコンパイルのエラーになる）
    unsafe { std::ptr::write(m.as_mut_ptr() as *mut [u64; 2], [img.lo, img.hi]) };
    m
}
/// 姿が `Value` の何に読めるか（コンパイルのときの照合）。
const fn img_is_int(img: ScalarImg, x: i64) -> bool {
    // SAFETY: [`img_value`]
    matches!(unsafe { img_value(img).assume_init_ref() }, Value::Int(y) if *y == x)
}
const fn img_is_float(img: ScalarImg, x: f64) -> bool {
    // SAFETY: [`img_value`]
    matches!(unsafe { img_value(img).assume_init_ref() }, Value::Float(y) if *y == x)
}
const fn img_is_bool(img: ScalarImg, b: bool) -> bool {
    // SAFETY: [`img_value`]
    matches!(unsafe { img_value(img).assume_init_ref() }, Value::Bool(y) if *y == b)
}
const _: () = {
    const M: i64 = 0x1234_5678_9abc_def0;
    assert!(img_is_int(ScalarImg::int(M), M));
    assert!(img_is_int(ScalarImg::int(-1), -1));
    assert!(img_is_float(ScalarImg::float(1.5), 1.5));
    assert!(img_is_bool(ScalarImg::bool(true), true));
    assert!(img_is_bool(ScalarImg::bool(false), false));
};

impl ScalarImg {
    #[inline(always)]
    pub(crate) const fn int(x: i64) -> Self {
        ScalarImg { lo: INT_TAG, hi: x as u64 }
    }
    #[inline(always)]
    pub(crate) const fn float(x: f64) -> Self {
        ScalarImg { lo: FLOAT_TAG, hi: x.to_bits() }
    }
    #[inline(always)]
    pub(crate) const fn bool(b: bool) -> Self {
        ScalarImg { lo: BOOL_TAG | (b as u64) << 8, hi: 0 }
    }

    /// `dst` に 16 バイトの 1 回の書き込みで置く。
    /// SAFETY: `dst` は `Value` を置けるスロット（古い値は呼ぶ側が先に取り出しておく）
    #[inline(always)]
    pub(super) unsafe fn write(self, dst: *mut Value) {
        #[cfg(target_arch = "x86_64")]
        // SAFETY: SSE2 は x86_64 の必須の命令。`dst` は 8 バイト揃えの 32 バイトのスロット（揃えを問わない書き込み）
        unsafe {
            use std::arch::x86_64::{_mm_set_epi64x, _mm_storeu_si128};
            _mm_storeu_si128(dst.cast(), _mm_set_epi64x(self.hi as i64, self.lo as i64));
        }
        #[cfg(not(target_arch = "x86_64"))]
        // SAFETY: 上と同じ（姿は `const _` が確かめた）
        unsafe {
            dst.cast::<[u64; 2]>().write([self.lo, self.hi]);
        }
    }

    /// スタックに積む（`buf.push(v)` と同じ結果）。
    #[inline(always)]
    pub(crate) fn push(self, buf: &mut Vec<Value>) {
        buf.reserve(1);
        let n = buf.len();
        // SAFETY: `reserve(1)` で `n` 番のスロットがある。書いてから長さを伸ばす
        unsafe {
            self.write(buf.as_mut_ptr().add(n));
            buf.set_len(n + 1);
        }
    }

    /// スロットを書き換え、古い値を [`drop_value`] で捨てる（[`set_slot`] と同じ結果・同じ順）。
    #[inline(always)]
    pub(crate) fn set(self, slot: &mut Value) {
        let p: *mut Value = slot;
        // SAFETY: 古い値を取り出してから同じスロットに書く（二重に捨てない）
        let old = unsafe {
            let old = std::ptr::read(p);
            self.write(p);
            old
        };
        drop_value(old);
    }
}

/// 上の 2 つを `v` 1 つに置き換える（二項演算の結果）。
#[inline(always)]
pub(super) fn replace_top2(buf: &mut Vec<Value>, v: ScalarImg) {
    pop_drop(buf);
    let top = buf.len() - 1;
    v.set(&mut buf[top]);
}

/// int 型特化二項演算（plan A）。`apply_bin_fast` の (Int,Int) アームと同一意味論。
/// ゼロ除算・64 bit に入らない結果・負のシフト量は `None`（汎用の `apply_binop` がエラーにする・文言を 1 か所に保つ・
/// open_bugs.md の #22。以前は折り返した）。
/// ⚠ debug ビルドでは展開しない: 展開した先（`run_normal` の命令のアームごと）に `?` の一時のスロットが積もり、ループの関数の枠が大きくなって、
///   入れ子のジェネレータの再帰（`gate/lang/functions/recursion_limit.ar`）が上限 1000 より前にスタックを使い切った。
#[cfg_attr(not(debug_assertions), inline(always))]
#[cfg_attr(debug_assertions, inline(never))]
pub(super) fn int_binop_specialized(x: i64, y: i64, op: &BinOp) -> Option<ScalarImg> {
    Some(match op {
        BinOp::Add => ScalarImg::int(x.checked_add(y)?),
        BinOp::Sub => ScalarImg::int(x.checked_sub(y)?),
        BinOp::Mul => ScalarImg::int(x.checked_mul(y)?),
        // ゼロ除算は `None` を返して汎用パスへ委ねる。エラーメッセージ（`ZeroDivisionError: …` の
        // 3 種の文言）を `apply_binop` の一箇所に保つため、ここでは複製しない。
        BinOp::Div => {
            if y == 0 {
                return None;
            }
            ScalarImg::float(x as f64 / y as f64)
        }
        BinOp::FloorDiv => {
            if y == 0 {
                return None;
            }
            ScalarImg::int(ops::py_floor_div(x, y)?)
        }
        BinOp::Mod => {
            if y == 0 {
                return None;
            }
            ScalarImg::int(ops::py_mod(x, y))
        }
        // 指数が非負なら整数冪、負なら float（`apply_binop` の Int/Int アームと同一）。
        BinOp::Pow => {
            if y >= 0 {
                ScalarImg::int(ops::int_pow(x, y)?)
            } else {
                ScalarImg::float(ops::float_pow(x as f64, y as f64)?)
            }
        }
        BinOp::BitAnd => ScalarImg::int(x & y),
        BinOp::BitOr => ScalarImg::int(x | y),
        BinOp::BitXor => ScalarImg::int(x ^ y),
        BinOp::LShift if y >= 0 => ScalarImg::int(ops::int_shl(x, y)?),
        BinOp::RShift if y >= 0 => ScalarImg::int(ops::int_shr(x, y)),
        BinOp::Lt => ScalarImg::bool(x < y),
        BinOp::Gt => ScalarImg::bool(x > y),
        BinOp::LtEq => ScalarImg::bool(x <= y),
        BinOp::GtEq => ScalarImg::bool(x >= y),
        BinOp::Eq => ScalarImg::bool(x == y),
        BinOp::NotEq => ScalarImg::bool(x != y),
        _ => return None,
    })
}

/// float 型特化二項演算（plan A）。`apply_bin_fast` の (Float,Float) アームと同一意味論。
#[inline(always)]
pub(super) fn float_binop_specialized(x: f64, y: f64, op: &BinOp) -> Option<ScalarImg> {
    Some(match op {
        BinOp::Add => ScalarImg::float(x + y),
        BinOp::Sub => ScalarImg::float(x - y),
        BinOp::Mul => ScalarImg::float(x * y),
        // ゼロ除算は汎用の `apply_binop` がエラーにする（open_bugs.md の #22・2026-12-23。以前は inf / NaN を返した）。
        // `//` と `%` は特化しない（`gate_bin_kind` が許さない・汎用の `apply_binop` が CPython の手順で計算する）。
        BinOp::Div => {
            if y == 0.0 {
                return None;
            }
            ScalarImg::float(x / y)
        }
        // 0 の負の数乗・負の数の小数乗とあふれも、汎用の `apply_binop` がエラーにする（open_bugs.md の #68）
        BinOp::Pow => ScalarImg::float(ops::float_pow(x, y)?),
        BinOp::Lt => ScalarImg::bool(x < y),
        BinOp::Gt => ScalarImg::bool(x > y),
        BinOp::LtEq => ScalarImg::bool(x <= y),
        BinOp::GtEq => ScalarImg::bool(x >= y),
        BinOp::Eq => ScalarImg::bool(x == y),
        BinOp::NotEq => ScalarImg::bool(x != y),
        _ => return None,
    })
}

/// `Op::StrConcat(n)`（speed_plan.md 3-4）: 積み場の上の `n` 個の文字列を左からつなぐ。どれも文字列なら、先頭の文字列の後ろに残りの長さを
/// 足した 1 つの文字列を 1 回で作る（先頭のボックスに余白があればそこへ書き足す・`SharedText::join`）。文字列でない値があれば `+` を左から
/// 順に行う（`apply_binop_dyn`・同じ値・同じエラー。違うのは、エラーのとき後ろの部分も評価済みであることだけ）。
/// ⚠ `#[inline(never)]`（`exec_op` のアームに重い本体を置かない）。
#[inline(never)]
pub(super) fn str_concat_op(interp: &mut Interpreter, buf: &mut Vec<Value>, n: usize) -> Result<(), String> {
    let at = buf.len() - n;
    let parts = &buf[at..];
    if let [Value::Str(head), rest @ ..] = parts {
        let mut added = 0;
        for p in rest {
            match p {
                Value::Str(t) => added += t.len(),
                _ => return str_concat_slow(interp, buf, at),
            }
        }
        let joined = crate::shared_text::SharedText::join(Some(head), added, |w| {
            for p in rest {
                if let Value::Str(t) = p {
                    w.push(t);
                }
            }
        });
        buf.truncate(at);
        buf.push(Value::Str(joined));
        return Ok(());
    }
    str_concat_slow(interp, buf, at)
}

/// `Op::StrAppendLocal` / `Op::StrAppendGlobal` のアーム（`exec_op` に 1 つのアームだけを置き、重い本体はここ・`#[inline(never)]`）。
#[inline(never)]
pub(super) fn str_append_op(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, base: usize, op: &Op) -> Result<(), String> {
    match *op {
        Op::StrAppendLocal(slot, n) => str_append_local_op(interp, buf, base + slot as usize, n as usize),
        Op::StrAppendGlobal(ni, ci, n) => str_append_global_op(interp, chunk, buf, ni, ci, n as usize),
        _ => unreachable!("str_append_op takes only the two string append ops"),
    }
}

/// `Op::StrAppendLocal`（speed_plan.md 3-4・object_memory_plan.md 3-13 の ⅴ）: 積み場の上の `n` 個の部分をスロット `at` の文字列の後ろへ足し、スロットの値を
/// 結果で置き換える（[`append_in_place`]・文字列でない値があれば [`append_slow`]）。[`str_append_op`] の中に展開する。
#[inline(always)]
pub(super) fn str_append_local_op(interp: &mut Interpreter, buf: &mut Vec<Value>, at: usize, n: usize) -> Result<(), String> {
    // 部分が 1 つ（`s += x`・`s = s + x`）: 部分を回さない直接の経路（回す形にすると `s += "x"` が 1 回 32 → 38 ns になった）
    if n == 1 {
        let rhs = buf.pop().expect("the right-hand side");
        if let (Value::Str(cur), Value::Str(add)) = (&mut buf[at], &rhs) {
            cur.push_replacing(add.len(), |w| w.push(add));
            return Ok(());
        }
        let v = append_slow(interp, buf[at].clone(), std::slice::from_ref(&rhs))?;
        buf[at] = v;
        return Ok(());
    }
    let from = buf.len() - n;
    let (vars, parts) = buf.split_at_mut(from);
    if !append_in_place(&mut vars[at], parts) {
        let v = append_slow(interp, vars[at].clone(), parts)?;
        vars[at] = v;
    }
    buf.truncate(from);
    Ok(())
}

/// `Op::StrAppendGlobal`（object_memory_plan.md 3-13 の ⅴ）: 積み場の上の `n` 個の部分を最上位のグローバル `chunk.names[ni]` の文字列の後ろへ
/// 足す。書きのキャッシュ（`StoreGlobal` と同じ枠 `ci`）が当たれば、昇格済みのセルの値を結果で置き換える（[`append_in_place`]）。外れれば
/// `LoadGlobal` と同じ名前引きで読み（束縛が無ければ組み込みの値・`NameError`）、`StoreGlobal` のミス経路で書く（可変性の確かめ・
/// キャッシュを焼く）。[`str_append_op`] の中に展開する。
#[inline(always)]
pub(super) fn str_append_global_op(interp: &mut Interpreter, chunk: &Chunk, buf: &mut Vec<Value>, ni: u32, ci: u32, n: usize) -> Result<(), String> {
    let from = buf.len() - n;
    let cache = &chunk.global_caches[ci as usize];
    if let Some(cell) = cache.get(interp.vm_slot_epoch()).and_then(|idx| interp.vm_global_cell(idx)).cloned() {
        // 部分の評価（利用者のコード）は済んでいて、文字列をつなぐ間は誰もセルを借りない
        let done = cell.with_mut(|cur| append_in_place(cur, &buf[from..]));
        if !done {
            // ⚠ 汎用の `+` は利用者のコード（`__add__`）を呼びうるので、セルを借りずに計算してから書く
            let v = append_slow(interp, cell.get(), &buf[from..])?;
            cell.set(v);
        }
        buf.truncate(from);
        return Ok(());
    }
    let name = &chunk.names[ni as usize];
    let cur = match interp.vm_global_slot_of(name) {
        Some(idx) => interp.vm_global_by_slot(idx),
        None => interp.builtin_value(name),
    }
    .ok_or_else(|| format!("NameError: '{name}' is not defined"))?;
    let v = append_slow(interp, cur, &buf[from..])?;
    buf.truncate(from);
    super::op_helpers::store_global_miss(interp, chunk, ni, cache, v)
}

/// 持ち主の値 `cur`（局所変数のスロット・グローバルのセル）も `parts` も文字列なら、`cur` の後ろに `parts` を 1 回でつないで `true`
/// （`SharedText::push_replacing`: 持ち主の値を積み場へ写していないので、ほかに持ち手が無ければ参照カウントは 1 で、ボックスを伸ばす）。
/// 文字列でない値があれば何もせず `false`。
#[inline(always)]
fn append_in_place(cur: &mut Value, parts: &[Value]) -> bool {
    let Value::Str(head) = cur else { return false };
    let mut added = 0;
    for p in parts {
        match p {
            Value::Str(t) => added += t.len(),
            _ => return false,
        }
    }
    // 部分は積み場の値（参照カウントに入っている）で、`head` と同じボックスでも `head` を伸ばさない（参照カウントが 2 以上）
    head.push_replacing(added, |w| {
        for p in parts {
            if let Value::Str(t) = p {
                w.push(t);
            }
        }
    });
    true
}

/// [`append_in_place`] の文字列でない値があったときの経路: `cur` から `parts` を `+` で左から順に（`s = s + a + b` と同じ値・同じエラー）。
#[cold]
fn append_slow(interp: &mut Interpreter, cur: Value, parts: &[Value]) -> Result<Value, String> {
    let mut acc = cur;
    for p in parts {
        acc = apply_bin_fast(interp, &BinOp::Add, acc, p.clone())?;
    }
    Ok(acc)
}

/// [`str_concat_op`] の文字列でない値があったときの経路: `buf[at..]` を `+` で左から順に。
#[cold]
fn str_concat_slow(interp: &mut Interpreter, buf: &mut Vec<Value>, at: usize) -> Result<(), String> {
    let mut parts = buf.drain(at..);
    let mut acc = parts.next().expect("at least one part");
    let rest: Vec<Value> = parts.collect();
    for v in rest {
        acc = interp.apply_binop_dyn(&BinOp::Add, acc, v)?;
    }
    buf.push(acc);
    Ok(())
}

/// int/float の算術・順序比較を高速パスで処理し、それ以外は `apply_binop_dyn` へ委譲する。
/// 高速パスは `apply_binop` の該当アームと同一セマンティクス。
#[inline]
pub(super) fn apply_bin_fast(
    interp: &mut Interpreter,
    op: &BinOp,
    a: Value,
    b: Value,
) -> Result<Value, String> {
    use Value::{Float, Int};
    let r = match (op, &a, &b) {
        // ⚠ int の加減乗は 64 bit に入るときだけ（入らなければ汎用の経路が `OverflowError`・open_bugs.md の #22）
        (BinOp::Add, Int(x), Int(y)) if x.checked_add(*y).is_some() => Int(*x + *y),
        (BinOp::Add, Float(x), Float(y)) => Float(*x + *y),
        (BinOp::Add, Int(x), Float(y)) => Float(*x as f64 + *y),
        (BinOp::Add, Float(x), Int(y)) => Float(*x + *y as f64),
        (BinOp::Sub, Int(x), Int(y)) if x.checked_sub(*y).is_some() => Int(*x - *y),
        (BinOp::Sub, Float(x), Float(y)) => Float(*x - *y),
        (BinOp::Sub, Int(x), Float(y)) => Float(*x as f64 - *y),
        (BinOp::Sub, Float(x), Int(y)) => Float(*x - *y as f64),
        (BinOp::Mul, Int(x), Int(y)) if x.checked_mul(*y).is_some() => Int(*x * *y),
        (BinOp::Mul, Float(x), Float(y)) => Float(*x * *y),
        (BinOp::Mul, Int(x), Float(y)) => Float(*x as f64 * *y),
        (BinOp::Mul, Float(x), Int(y)) => Float(*x * *y as f64),
        (BinOp::Lt, Int(x), Int(y)) => Value::Bool(*x < *y),
        (BinOp::Lt, Float(x), Float(y)) => Value::Bool(*x < *y),
        (BinOp::Gt, Int(x), Int(y)) => Value::Bool(*x > *y),
        (BinOp::Gt, Float(x), Float(y)) => Value::Bool(*x > *y),
        (BinOp::LtEq, Int(x), Int(y)) => Value::Bool(*x <= *y),
        (BinOp::LtEq, Float(x), Float(y)) => Value::Bool(*x <= *y),
        (BinOp::GtEq, Int(x), Int(y)) => Value::Bool(*x >= *y),
        (BinOp::GtEq, Float(x), Float(y)) => Value::Bool(*x >= *y),
        // int/float 混在の順序比較（#16 段階(b)(iii)）。`apply_binop` の混在アームと同一意味論。
        // 以前はここが無く `apply_binop_dyn` → 巨大 match まで降りていた。
        // `LtEq`/`GtEq` は #18 で `apply_binop` 側にアームが入ったので、ここでも高速パスに載せる。
        // Eq/NotEq は `apply_binop` が `values_eq` の catch-all で処理するため特化しない。
        (BinOp::Lt, Int(x), Float(y)) => Value::Bool((*x as f64) < *y),
        (BinOp::Lt, Float(x), Int(y)) => Value::Bool(*x < *y as f64),
        (BinOp::Gt, Int(x), Float(y)) => Value::Bool((*x as f64) > *y),
        (BinOp::Gt, Float(x), Int(y)) => Value::Bool(*x > *y as f64),
        (BinOp::LtEq, Int(x), Float(y)) => Value::Bool((*x as f64) <= *y),
        (BinOp::LtEq, Float(x), Int(y)) => Value::Bool(*x <= *y as f64),
        (BinOp::GtEq, Int(x), Float(y)) => Value::Bool((*x as f64) >= *y),
        (BinOp::GtEq, Float(x), Int(y)) => Value::Bool(*x >= *y as f64),
        // float の入る除算（ゼロ除算はフルパスがエラーにする・open_bugs.md の #22）。
        (BinOp::Div, Int(x), Float(y)) if *y != 0.0 => Float(*x as f64 / *y),
        (BinOp::Div, Float(x), Int(y)) if *y != 0 => Float(*x / *y as f64),
        (BinOp::Div, Float(x), Float(y)) if *y != 0.0 => Float(*x / *y),
        (BinOp::Pow, Float(x), Float(y)) => float_pow_value(*x, *y)?,
        (BinOp::Pow, Int(x), Float(y)) => float_pow_value(*x as f64, *y)?,
        (BinOp::Pow, Float(x), Int(y)) => float_pow_value(*x, *y as f64)?,
        // その他の型・ゼロ除算・ゼロ除算しうる int 演算はフルパスへ。
        _ => return interp.apply_binop_dyn(op, a, b),
    };
    Ok(r)
}

/// float のべき乗の値（0 の負の数乗とあふれはエラー・open_bugs.md の #68）。
#[inline]
fn float_pow_value(a: f64, b: f64) -> Result<Value, String> {
    ops::float_pow(a, b).map(Value::Float).ok_or_else(|| ops::float_pow_error(a, b))
}

/// `Value::Bool` のみ直接判定し（比較演算子の結果＝ホットな条件）、それ以外は
/// セマンティクス一致のため既存 `eval_truthy` へ委譲する。
#[inline]
pub(super) fn truthy_fast(interp: &mut Interpreter, v: &Value) -> Result<bool, String> {
    match v {
        Value::Bool(b) => Ok(*b),
        _ => interp.eval_truthy(v),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 連結の連なり（`Op::StrConcat`）と `s += <str>`（`Op::StrAppendLocal`・speed_plan.md 3-4）: 文字列ならつなぎ、文字列でない値が
    /// 来たら `+` を左から順に行う（型検査を通った Arrow のコードからは届かない経路なので、ここで直接確かめる）。
    #[test]
    fn string_concatenation_falls_back_to_plus() {
        let mut interp = Interpreter::new();
        let mut buf = vec![Value::str("x"), Value::str("ü"), Value::str("z")];
        str_concat_op(&mut interp, &mut buf, 3).unwrap();
        assert!(matches!(&buf[..], [Value::Str(t)] if &**t == "xüz"), "{buf:?}");
        // 文字列でない値: 同じエラー
        let want = interp.apply_binop_dyn(&BinOp::Add, Value::str("a"), Value::Int(1)).unwrap_err();
        let mut buf = vec![Value::str("a"), Value::Int(1), Value::str("b")];
        assert_eq!(str_concat_op(&mut interp, &mut buf, 3).unwrap_err(), want);
        // `+` が通る値なら同じ値（int + int + int）
        let mut buf = vec![Value::Int(1), Value::Int(2), Value::Int(3)];
        str_concat_op(&mut interp, &mut buf, 3).unwrap();
        assert!(matches!(&buf[..], [Value::Int(6)]), "{buf:?}");
        // `s += <str>`: スロットの文字列へ足す。スロットが文字列でなければ汎用の `+`
        let mut buf = vec![Value::str("ab"), Value::str("c")];
        str_append_local_op(&mut interp, &mut buf, 0, 1).unwrap();
        assert!(matches!(&buf[..], [Value::Str(t)] if &**t == "abc"), "{buf:?}");
        let mut buf = vec![Value::Int(1), Value::str("c")];
        let want = interp.apply_binop_dyn(&BinOp::Add, Value::Int(1), Value::str("c")).unwrap_err();
        assert_eq!(str_append_local_op(&mut interp, &mut buf, 0, 1).unwrap_err(), want);
        // `s = s + a + b`（部分が 2 つ・3-13 の ⅴ）: スロットの値から左から順に。エラーならスロットは元のまま
        let mut buf = vec![Value::str("a"), Value::str("b"), Value::str("é")];
        str_append_local_op(&mut interp, &mut buf, 0, 2).unwrap();
        assert!(matches!(&buf[..], [Value::Str(t)] if &**t == "abé"), "{buf:?}");
        let mut buf = vec![Value::Int(1), Value::Int(2), Value::Int(3)];
        str_append_local_op(&mut interp, &mut buf, 0, 2).unwrap();
        assert!(matches!(&buf[..], [Value::Int(6)]), "{buf:?}");
        let mut buf = vec![Value::str("a"), Value::str("b"), Value::Int(1)];
        let want = interp.apply_binop_dyn(&BinOp::Add, Value::str("ab"), Value::Int(1)).unwrap_err();
        assert_eq!(str_append_local_op(&mut interp, &mut buf, 0, 2).unwrap_err(), want);
        assert!(matches!(&buf[0], Value::Str(t) if &**t == "a"), "{buf:?}");
    }
}
