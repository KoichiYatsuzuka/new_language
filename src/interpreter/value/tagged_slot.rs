// value/tagged_slot.rs — 型の決まらないスロットの、タグ付きの 16 バイト（object_memory_plan.md D-13・3-6 の ⅱ・3-27 の ⅰ）。
//
// インスタンスのスロットのうち、宣言の型から種類が決まらないもの（`Any`・Union・`tuple` など・`SlotKind::Val`）は、`Value`（32 バイト）ではなく
// バイト 0〜7 のタグとバイト 8〜15 の中身の 16 バイトに置く（C で書くと `struct { uint64_t tag; union { int64_t i; double f; uint64_t b; void *p; }; }`）:
// - `None`・`int`・`float`・`bool` は中身に値そのもの
// - `str` は中身にボックスのポインタ（`SharedText` のビット）
// - ブロックで持つ値（`list` / `dict` / `set`・インスタンス・`tuple` / `frozenset` / `bytes`・関数〔クロージャ・バインドメソッドを含む〕・
//   オーバーロード・生成器関数・クラス・生成器）は中身にブロックの先頭へのポインタ（参照のビット・スロットが参照を 1 つ持つ）。タグは
//   `Value` の種類ごと。ブロックのバイト 8〜15 は型記述子のポインタ（D-4・D-13）なので、生成コードはポインタから型を読める
// - ほかの珍しい値（`complex`・Python のオブジェクト・スライスなど）は `Value` を入れた別のボックス（`Box<Value>`）のポインタ（タグ `BOXED`）
// ⚠ タグの番号は `.arc` の生成コードが読みうるので、変えたら `arc_format::OBJECT_LAYOUT` を上げ、足すときは末尾に足す。古い生成コードは
//   知らないタグ（`BOXED` より大きい）を実行時の表へ回す（`@_ar_tagged_drop`・`@_ar_inst_drop` の走査・3-27 の ⅰ で `SET` から後を足した）。
//
// 読み書きは `instance.rs` のスロットの関数（`write_slot` / `drop_slot` / `view_slot` など）と `dict_table.rs` のキーだけが呼ぶ。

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
    // 3-27 の ⅰ: ブロックの先頭へのポインタ（それまでは `BOXED`）
    pub const SET: u64 = 9;
    pub const TUPLE: u64 = 10;
    pub const FROZENSET: u64 = 11;
    pub const BYTES: u64 = 12;
    pub const FUNCTION: u64 = 13;
    pub const OVERLOADED_FN: u64 = 14;
    pub const GENERATOR_FN: u64 = 15;
    pub const CLASS: u64 = 16;
    pub const GENERATOR: u64 = 17;
}

// 中身に置く参照は、どれもブロックのポインタ 1 つ（ビットのまま置く・読む）。照らすのは 64 bit のときだけ（VS Code 拡張の wasm は 32 bit で、
// コンパイル済みコードを持たず、このスロットを使わない）
#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::size_of;
    assert!(size_of::<SetRef>() == 8 && size_of::<ShRc<TupleData>>() == 8 && size_of::<ShRc<SetData>>() == 8);
    assert!(size_of::<SharedBytes>() == 8 && size_of::<PtRef<FnValue>>() == 8 && size_of::<PtRef<OverloadSet>>() == 8);
    assert!(size_of::<PtRef<GeneratorFnValue>>() == 8 && size_of::<PtRef<ClassValue>>() == 8 && size_of::<GenRef>() == 8);
};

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
            Value::Set(r) => {
                std::ptr::write(body as *mut SetRef, r);
                tag::SET
            }
            Value::Tuple(r) => {
                std::ptr::write(body as *mut ShRc<TupleData>, r);
                tag::TUPLE
            }
            Value::FrozenSet(r) => {
                std::ptr::write(body as *mut ShRc<SetData>, r);
                tag::FROZENSET
            }
            Value::Bytes(r) => {
                std::ptr::write(body as *mut SharedBytes, r);
                tag::BYTES
            }
            Value::Function(r) => {
                std::ptr::write(body as *mut PtRef<FnValue>, r);
                tag::FUNCTION
            }
            Value::OverloadedFn(r) => {
                std::ptr::write(body as *mut PtRef<OverloadSet>, r);
                tag::OVERLOADED_FN
            }
            Value::GeneratorFn(r) => {
                std::ptr::write(body as *mut PtRef<GeneratorFnValue>, r);
                tag::GENERATOR_FN
            }
            Value::Class(r) => {
                std::ptr::write(body as *mut PtRef<ClassValue>, r);
                tag::CLASS
            }
            Value::Generator(r) => {
                std::ptr::write(body as *mut GenRef, r);
                tag::GENERATOR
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
            tag::SET => std::ptr::drop_in_place(body as *mut SetRef),
            tag::TUPLE => std::ptr::drop_in_place(body as *mut ShRc<TupleData>),
            tag::FROZENSET => std::ptr::drop_in_place(body as *mut ShRc<SetData>),
            tag::BYTES => std::ptr::drop_in_place(body as *mut SharedBytes),
            tag::FUNCTION => std::ptr::drop_in_place(body as *mut PtRef<FnValue>),
            tag::OVERLOADED_FN => std::ptr::drop_in_place(body as *mut PtRef<OverloadSet>),
            tag::GENERATOR_FN => std::ptr::drop_in_place(body as *mut PtRef<GeneratorFnValue>),
            tag::CLASS => std::ptr::drop_in_place(body as *mut PtRef<ClassValue>),
            tag::GENERATOR => std::ptr::drop_in_place(body as *mut GenRef),
            _ => {}
        }
    }
}

/// タグ付きの 16 バイトの並び（`for x in <list[Any]>` の入口が作る・object_memory_plan.md 3-27 の ⅳ）。要素ごとに値の参照を 1 つ持ち、捨てるときに
/// 全部手放す。生成コードは並びの先頭のポインタから反復ごとに 16 バイトずつ読む（並びは捨てるまで動かない）。
pub(crate) struct TaggedRun(Vec<[u64; 2]>);

impl TaggedRun {
    /// 値（並びが参照を持つ・呼ぶ側が写したもの）を順に並べる。
    pub(crate) fn of(vals: impl Iterator<Item = Value>) -> TaggedRun {
        let mut run = Vec::new();
        for v in vals {
            let mut w = [0u64; 2];
            // SAFETY: `w` は 8 バイト境界の空の 16 バイト
            unsafe { write(w.as_mut_ptr(), v) };
            run.push(w);
        }
        TaggedRun(run)
    }

    /// 並びの先頭のポインタ（`u64` で 2 × 要素の数）。
    pub(crate) fn as_ptr(&self) -> *const u64 {
        self.0.as_ptr() as *const u64
    }

    /// 要素の数。
    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

impl Drop for TaggedRun {
    fn drop(&mut self) {
        for w in &mut self.0 {
            // SAFETY: `of` が書いた 16 バイトで、ほかで捨てない
            unsafe { drop_at(w.as_mut_ptr()) };
        }
    }
}

/// タグ `tag` と中身 `body`（スロットから読み出した 16 バイト・スロットにはもう別の値を置いた）の値を捨てる（生成コードがタグ付きのスロットへ数などを
/// 書いた後、前の値がポインタかボックスだったとき・実行時の表の `drop_tagged`・object_memory_plan.md 3-21 の ⅷ）。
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
            tag::SET => ElemRef::view(Value::Set(std::ptr::read(body as *const SetRef))),
            tag::TUPLE => ElemRef::view(Value::Tuple(std::ptr::read(body as *const ShRc<TupleData>))),
            tag::FROZENSET => ElemRef::view(Value::FrozenSet(std::ptr::read(body as *const ShRc<SetData>))),
            tag::BYTES => ElemRef::view(Value::Bytes(std::ptr::read(body as *const SharedBytes))),
            tag::FUNCTION => ElemRef::view(Value::Function(std::ptr::read(body as *const PtRef<FnValue>))),
            tag::OVERLOADED_FN => ElemRef::view(Value::OverloadedFn(std::ptr::read(body as *const PtRef<OverloadSet>))),
            tag::GENERATOR_FN => ElemRef::view(Value::GeneratorFn(std::ptr::read(body as *const PtRef<GeneratorFnValue>))),
            tag::CLASS => ElemRef::view(Value::Class(std::ptr::read(body as *const PtRef<ClassValue>))),
            tag::GENERATOR => ElemRef::view(Value::Generator(std::ptr::read(body as *const GenRef))),
            tag::BOXED => ElemRef::Ref(&*(*body as *const Value)),
            t => unreachable!("unknown tagged slot tag {t}"),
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
