// value/tagged_slot.rs — 型の決まらないスロットの、タグ付きの 16 バイト（object_memory_plan.md D-13・3-6 の ⅱ）。
//
// インスタンスのスロットのうち、宣言の型から種類が決まらないもの（`Any`・Union・`tuple` など・`SlotKind::Val`）は、`Value`（32 バイト）ではなく
// バイト 0〜7 のタグとバイト 8〜15 の中身の 16 バイトに置く（C で書くと `struct { uint64_t tag; union { int64_t i; double f; uint64_t b; void *p; }; }`）:
// - `None`・`int`・`float`・`bool` は中身に値そのもの
// - `str` / `list` / `dict` / Arrow のインスタンスは中身にポインタ（`SharedText` / `ListRef` / `DictRef` / `InstRef` のビット・スロットが参照を 1 つ持つ）
// - ほかの珍しい値（`complex`・`tuple`・関数の値・Python のオブジェクトなど）は `Value` を入れた別のボックス（`Box<Value>`）のポインタ
// D-13 の「オブジェクト」のタグは、`str` / `list` / `dict` / インスタンスに分けた（全種類のオブジェクトのバイト 8〜15 を型記述子へのポインタに
// そろえるのは別の段で、それまではポインタから種類が分からない）。
// ⚠ タグの番号は `.arc` の生成コードが読みうるので、変えたら `arc_format::OBJECT_LAYOUT` を上げ、足すときは末尾に足す。
//
// 読み書きは `instance.rs` のスロットの関数（`write_slot` / `drop_slot` / `view_slot` など）だけが呼ぶ。

use super::*;

/// タグ（バイト 0〜7）の番号。
pub(crate) mod tag {
    pub const NONE: u64 = 0;
    pub const INT: u64 = 1;
    pub const FLOAT: u64 = 2;
    pub const BOOL: u64 = 3;
    pub const STR: u64 = 4;
    pub const LIST: u64 = 5;
    pub const DICT: u64 = 6;
    pub const INST: u64 = 7;
    /// `Value` を入れた別のボックス（`Box<Value>`）のポインタ
    pub const BOXED: u64 = 8;
}

/// 空のスロット `p`（16 バイト）に `v` を置く（スロットが参照を持つ）。
///
/// # Safety
/// `p` は 8 バイト境界の 16 バイトの空のスロット（未初期化か、中身を捨てた）であること。
#[inline]
pub(crate) unsafe fn write(p: *mut u64, v: Value) {
    // SAFETY: 呼ぶ側の約束。ポインタの値はビットのまま中身へ移す（参照はスロットが持つ）
    unsafe {
        let body = p.add(1);
        let t = match v {
            Value::None => {
                *body = 0;
                tag::NONE
            }
            Value::Int(n) => {
                *body = n as u64;
                tag::INT
            }
            Value::Float(f) => {
                *body = f.to_bits();
                tag::FLOAT
            }
            Value::Bool(b) => {
                *body = b as u64;
                tag::BOOL
            }
            Value::Str(s) => {
                std::ptr::write(body as *mut crate::shared_text::SharedText, s);
                tag::STR
            }
            Value::List(l) => {
                std::ptr::write(body as *mut ListRef, l);
                tag::LIST
            }
            Value::Dict(d) => {
                std::ptr::write(body as *mut DictRef, d);
                tag::DICT
            }
            Value::Instance(r) => {
                std::ptr::write(body as *mut InstRef, r);
                tag::INST
            }
            v => {
                *body = Box::into_raw(Box::new(v)) as u64;
                tag::BOXED
            }
        };
        *p = t;
    }
}

/// スロット `p` の値を捨てる。
///
/// # Safety
/// `p` は初期化済みのタグ付きのスロットで、この後で読まない・捨てないこと。
#[inline]
pub(super) unsafe fn drop_at(p: *mut u64) {
    // SAFETY: 呼ぶ側の約束（タグどおりの中身）
    unsafe {
        let body = p.add(1);
        match *p {
            tag::STR => std::ptr::drop_in_place(body as *mut crate::shared_text::SharedText),
            tag::LIST => std::ptr::drop_in_place(body as *mut ListRef),
            tag::DICT => std::ptr::drop_in_place(body as *mut DictRef),
            tag::INST => std::ptr::drop_in_place(body as *mut InstRef),
            tag::BOXED => drop(Box::from_raw(*body as *mut Value)),
            _ => {}
        }
    }
}

/// タグ `tag` と中身 `body`（スロットから読み出した 16 バイト・スロットにはもう別の値を置いた）の値を捨てる（生成コードがタグ付きのスロットへ数などを
/// 書いた後、前の値がポインタかボックスだったとき・実行時の表のエントリ 23・object_memory_plan.md 3-21 の ⅷ）。
///
/// # Safety
/// `tag` と `body` は初期化済みのタグ付きのスロットから読み出した 16 バイトで、その値の参照（スロットが持っていたもの）はこの呼び出しへ移っていること
/// （スロットはもう持っていない・ほかで捨てない）。
pub(crate) unsafe fn drop_parts(tag: u64, body: u64) {
    let mut w = [tag, body];
    // SAFETY: 呼ぶ側の約束（`w` はタグどおりの中身を持つ 16 バイト）
    unsafe { drop_at(w.as_mut_ptr()) }
}

/// スロット `p` の値を、写さずに見せる（ポインタの値は参照カウントを足さない・ボックス入りはボックスの中の値への参照）。
///
/// # Safety
/// `p` は初期化済みのタグ付きのスロットで、返した値を使い終わるまで書き換えないこと（`'a` はインスタンスの借用）。
#[inline(always)]
pub(crate) unsafe fn view<'a>(p: *mut u64) -> ElemRef<'a> {
    // SAFETY: 呼ぶ側の約束。ポインタの値はビットのまま見せる（捨てない・`ElemRef::view`）
    unsafe {
        let body = p.add(1);
        match *p {
            tag::NONE => ElemRef::view(Value::None),
            tag::INT => ElemRef::num(Value::Int(*body as i64)),
            tag::FLOAT => ElemRef::num(Value::Float(f64::from_bits(*body))),
            tag::BOOL => ElemRef::view(Value::Bool(*body != 0)),
            tag::STR => ElemRef::view(Value::Str(std::ptr::read(body as *const crate::shared_text::SharedText))),
            tag::LIST => ElemRef::view(Value::List(std::ptr::read(body as *const ListRef))),
            tag::DICT => ElemRef::view(Value::Dict(std::ptr::read(body as *const DictRef))),
            tag::INST => ElemRef::view(Value::Instance(std::ptr::read(body as *const InstRef))),
            _ => ElemRef::Ref(&*(*body as *const Value)),
        }
    }
}

/// スロット `p` がインスタンスなら、その参照（参照カウントは足さない）。
///
/// # Safety
/// `p` は初期化済みのタグ付きのスロットで、返した参照を使い終わるまで書き換えないこと。
#[inline(always)]
pub(super) unsafe fn instance<'a>(p: *mut u64) -> Option<&'a InstRef> {
    // SAFETY: 呼ぶ側の約束
    unsafe {
        match *p {
            tag::INST => Some(&*(p.add(1) as *const InstRef)),
            tag::BOXED => match &*(*p.add(1) as *const Value) {
                Value::Instance(r) => Some(r),
                _ => None,
            },
            _ => None,
        }
    }
}

/// スロット `p` が `float`（`float` が真）/ `int`（偽）なら、その数のポインタ（中身の 8 バイト・同じ種類の数だけを書いてよい）。
///
/// # Safety
/// `p` は初期化済みのタグ付きのスロット。
#[inline(always)]
pub(super) unsafe fn num_ptr(p: *mut u64, float: bool) -> Option<*mut u64> {
    // SAFETY: 呼ぶ側の約束
    let t = unsafe { *p };
    (t == if float { tag::FLOAT } else { tag::INT }).then(|| unsafe { p.add(1) })
}

/// スロット `p` の今の値と `v` が同じ種類の何も持たない値（数・真偽値・`None`）なら、`v` を書いて真（古い値は何も持たないので捨てない）。
/// ほかは何もせず偽。
///
/// # Safety
/// `p` は初期化済みのタグ付きのスロット。
#[inline(always)]
pub(super) unsafe fn write_plain(p: *mut u64, v: &Value) -> bool {
    // SAFETY: 呼ぶ側の約束。タグが同じ何も持たない種類なら中身を上書きしてよい
    unsafe {
        let t = *p;
        let bits = match (t, v) {
            (tag::INT, Value::Int(n)) => *n as u64,
            (tag::FLOAT, Value::Float(f)) => f.to_bits(),
            (tag::BOOL, Value::Bool(b)) => *b as u64,
            (tag::NONE, Value::None) => 0,
            _ => return false,
        };
        *p.add(1) = bits;
    }
    true
}

/// スロット `p` の値が、外の関数を呼ばずに写せる種類（数・真偽値・`None`・インスタンス）なら、そのコピー（インスタンスは参照カウントを足す）を
/// `dst` に置いて真。ほかは何もせず偽（VM の属性の読み・`write_slot_value`）。⚠ 値を作って返す形（`Option<Value>`）にすると、
/// VM の `r.b = r.b` のループが 1 反復 3 ns 遅かった。
///
/// # Safety
/// `p` は初期化済みのタグ付きのスロット、`dst` は `Value` を置けるスロット（重ならない・古い値は捨てない）。
#[inline(always)]
pub(crate) unsafe fn write_light(p: *mut u64, dst: *mut Value) -> bool {
    // SAFETY: 呼ぶ側の約束
    unsafe {
        let body = *p.add(1);
        match *p {
            tag::INT => std::ptr::write(dst, Value::Int(body as i64)),
            tag::FLOAT => std::ptr::write(dst, Value::Float(f64::from_bits(body))),
            tag::NONE => std::ptr::write(dst, Value::None),
            tag::BOOL => std::ptr::write(dst, Value::Bool(body != 0)),
            tag::INST => std::ptr::write(dst, Value::Instance((*(p.add(1) as *const InstRef)).clone())),
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
#[path = "tagged_slot/tests.rs"]
mod tests;
