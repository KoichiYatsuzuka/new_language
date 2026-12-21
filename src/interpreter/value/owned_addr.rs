// value/owned_addr.rs — 生成コードが持つポインタ（object_memory_plan.md 3-9・D-8 / D-9 の包む段）: ポインタの指すオブジェクトの種類の番号
// （[`HeapKind`]）と、ポインタと Rust の参照の行き来。
//
// 生成コードはオブジェクト（インスタンス・`list` / `dict` / `set`・文字列のボックス）を、ブロックの管理用の 8 バイト（参照カウントの 8 バイト）のポインタで持つ。
// - 持っているポインタ: 参照カウントを 1 つ持つ。手放すときに 1 減らし、0 になったら放す
// - 借りたポインタ: 数えない（ほかの持ち主が生かしている間だけ使う）
// 参照カウントの増減は、生成コードが命令で行う（ふつうの数の経路・`llvm_codegen/owned.rs` の `emit_rc`）。共有中のオブジェクト・最後の参照・
// 放したオブジェクトのフラグに当たったときだけ、コールバック（`native_api` の `obj_rc_slow`）がここの [`retain`] / [`release`] を呼ぶ。
//
// ポインタの位置（どれもバイト 0〜7 = 参照カウントの 8 バイトのポインタ）:
// - インスタンス: `InstRef::block_ptr`（プレフィックスの後ろのブロックのバイト 0〜7・`inst_ref::mgmt` の bit）
// - `list` / `dict` / `set`: `SharedColl::block_ptr`（`CollBlock` のバイト 0〜7・同じ bit）
// - `tuple` / `frozenset` / `bytes`・関数・オーバーロード・生成器関数・クラス・生成器（3-27 の ⅰ）: `ShRc` / `PtRef` / `SharedColl` の
//   `block_ptr`（ブロックのバイト 0〜7・同じ bit・バイト 8〜15 は組み込みの型記述子のポインタ）
// - 文字列: `SharedText::head_ptr`（ボックスの頭の `refs`・最上位の bit が共有中・残りが参照カウント）。⚠ 文字列の値は（ボックス, 長さ）なので、
//   ポインタだけからは値に戻せない（[`to_value`] は `None`）。長さをボックスに持つ形（D-11・3-6）の後に戻せるようにする

use super::{
    ClassValue, DictData, FnValue, GenRef, GeneratorFnValue, InstRef, ListData, OverloadSet, PtRef, SetData, SharedBytes, SharedColl, ShRc,
    TupleData, Value,
};
use crate::shared_text::SharedText;

/// 生成コードが持つポインタの指すオブジェクトの種類（コールバックへ渡す番号・`llvm_codegen/owned.rs` の `ObjTy::heap_kind` が使う）。
///
/// 例: `HeapKind::from_code(0) == Some(HeapKind::Instance)`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum HeapKind {
    /// インスタンスのブロック
    Instance = 0,
    /// `list` のブロック
    List = 1,
    /// `dict` のブロック
    Dict = 2,
    /// `set` のブロック
    Set = 3,
    /// 文字列のボックス
    Str = 4,
    /// `tuple` のブロック（3-27 の ⅰ・ここから後も同じ）
    Tuple = 5,
    /// `frozenset` のブロック
    FrozenSet = 6,
    /// `bytes` のブロック
    Bytes = 7,
    /// 関数（クロージャ・バインドメソッドを含む）のブロック
    Function = 8,
    /// オーバーロードした関数のブロック
    OverloadedFn = 9,
    /// 生成器関数のブロック
    GeneratorFn = 10,
    /// クラスのブロック
    Class = 11,
    /// 生成器のブロック
    Generator = 12,
}

impl HeapKind {
    /// 全部の種類（番号の順）。
    pub const ALL: [HeapKind; 13] = [
        HeapKind::Instance,
        HeapKind::List,
        HeapKind::Dict,
        HeapKind::Set,
        HeapKind::Str,
        HeapKind::Tuple,
        HeapKind::FrozenSet,
        HeapKind::Bytes,
        HeapKind::Function,
        HeapKind::OverloadedFn,
        HeapKind::GeneratorFn,
        HeapKind::Class,
        HeapKind::Generator,
    ];

    /// コールバックへ渡す番号。
    pub const fn code(self) -> i32 {
        self as i32
    }

    /// 番号から種類を引く（知らない番号は `None`）。
    pub fn from_code(code: i32) -> Option<HeapKind> {
        Self::ALL.into_iter().find(|k| k.code() == code)
    }

    /// 参照カウントの 8 バイトのうち、ふつうの数の経路で見る bit（共有中の bit と参照カウントの bit）。この部分が 1 以上
    /// [`Self::rc_limit`] 未満のとき、共有中でなく生きている（生成コードの `emit_rc` が使う）。
    pub const fn rc_mask(self) -> u64 {
        match self {
            HeapKind::Str => u64::MAX,
            _ => super::mgmt::SHARED | super::mgmt::COUNT,
        }
    }

    /// 参照カウントの上限（これ以上は止める・`Rc` と同じ）。共有中の bit が立った 8 バイトは、[`Self::rc_mask`] で取り出すとこれより大きい。
    pub const fn rc_limit(self) -> u64 {
        match self {
            HeapKind::Str => crate::shared_text::TEXT_SHARED as u64 - 1,
            _ => super::mgmt::COUNT,
        }
    }
}

/// ポインタ `p`（種類 `kind`）のオブジェクトの参照カウントを 1 足す（共有中なら原子的に・数があふれたら止める）。
///
/// # Safety
/// `p` は `kind` のオブジェクトの先頭へのポインタで、オブジェクトが生きていること（放したオブジェクトなら、フラグを見て止める・object_memory_plan.md 3-8）。
pub unsafe fn retain(p: *mut u64, kind: HeapKind) {
    // SAFETY: 呼ぶ側が守る
    unsafe {
        match kind {
            HeapKind::Instance => InstRef::retain_block(p),
            HeapKind::List => SharedColl::<ListData>::retain_block(p),
            HeapKind::Dict => SharedColl::<DictData>::retain_block(p),
            HeapKind::Set => SharedColl::<SetData>::retain_block(p),
            HeapKind::Str => SharedText::retain_head(p.cast()),
            // どれも同じ管理用の 8 バイト（D-1）
            HeapKind::Tuple
            | HeapKind::FrozenSet
            | HeapKind::Bytes
            | HeapKind::Function
            | HeapKind::OverloadedFn
            | HeapKind::GeneratorFn
            | HeapKind::Class
            | HeapKind::Generator => super::mgmt::inc(p),
        }
    }
}

/// ポインタ `p`（種類 `kind`）のオブジェクトの参照カウントを 1 減らし、0 になったら放す。
///
/// # Safety
/// `p` は `kind` のオブジェクトの先頭へのポインタで、呼ぶ側が参照を 1 つ持っていること（その参照はここで手放す）。
pub unsafe fn release(p: *mut u64, kind: HeapKind) {
    // SAFETY: 呼ぶ側が守る
    unsafe {
        match kind {
            HeapKind::Instance => InstRef::release_block(p),
            HeapKind::List => SharedColl::<ListData>::release_block(p),
            HeapKind::Dict => SharedColl::<DictData>::release_block(p),
            HeapKind::Set => SharedColl::<SetData>::release_block(p),
            HeapKind::Str => SharedText::release_head(p.cast()),
            // ほかは値にして捨てる（中身の型ごとの後始末）
            _ => drop(take_value(p, kind)),
        }
    }
}

/// 値 `v` が種類 `kind` のオブジェクトなら、そのポインタ（借りたポインタ・参照カウントは足さない）。ほかの値は `None`。
///
/// 例: `of_value(&Value::List(l), HeapKind::List)` は `l` のブロックの先頭へのポインタ
pub fn of_value(v: &Value, kind: HeapKind) -> Option<*mut u64> {
    match (kind, v) {
        (HeapKind::Instance, Value::Instance(r)) => Some(r.block_ptr()),
        (HeapKind::List, Value::List(l)) => Some(l.block_ptr()),
        (HeapKind::Dict, Value::Dict(d)) => Some(d.block_ptr()),
        (HeapKind::Set, Value::Set(s)) => Some(s.block_ptr()),
        (HeapKind::Str, Value::Str(t)) => Some(t.head_ptr().cast()),
        (HeapKind::Tuple, Value::Tuple(t)) => Some(t.block_ptr()),
        (HeapKind::FrozenSet, Value::FrozenSet(t)) => Some(t.block_ptr()),
        (HeapKind::Bytes, Value::Bytes(b)) => Some(b.block_ptr()),
        (HeapKind::Function, Value::Function(f)) => Some(f.block_ptr()),
        (HeapKind::OverloadedFn, Value::OverloadedFn(f)) => Some(f.block_ptr()),
        (HeapKind::GeneratorFn, Value::GeneratorFn(f)) => Some(f.block_ptr()),
        (HeapKind::Class, Value::Class(c)) => Some(c.block_ptr()),
        (HeapKind::Generator, Value::Generator(g)) => Some(g.block_ptr()),
        _ => None,
    }
}

/// ポインタ `p`（種類 `kind`）のオブジェクトを指す値を作る（参照カウントを 1 足す）。文字列はポインタだけからは作れないので `None`（このファイルの先頭）。
///
/// # Safety
/// `p` は `kind` のオブジェクトの先頭へのポインタで、オブジェクトが生きていること。
pub unsafe fn to_value(p: *mut u64, kind: HeapKind) -> Option<Value> {
    // SAFETY: 呼ぶ側が守る。どれも参照を 1 つ足して作る
    unsafe {
        Some(match kind {
            HeapKind::Instance => Value::Instance(InstRef::clone_from_block(p)),
            HeapKind::List => Value::List(SharedColl::<ListData>::clone_from_block(p)),
            HeapKind::Dict => Value::Dict(SharedColl::<DictData>::clone_from_block(p)),
            HeapKind::Set => Value::Set(SharedColl::<SetData>::clone_from_block(p)),
            HeapKind::Str => return None,
            _ => {
                super::mgmt::inc(p);
                return take_value(p, kind);
            }
        })
    }
}

/// 持っているポインタ `p`（種類 `kind`）の参照を受け取って値にする（参照カウントは変えない・生成コードの持っているポインタをアリーナへ
/// 移す・object_memory_plan.md 3-10）。インスタンスと 3-27 の ⅰ で足した種類だけ（`list` / `dict` / `set`・文字列は `None` で、何も受け取らない）。
///
/// # Safety
/// `p` は `kind` のオブジェクトの先頭へのポインタで、呼ぶ側が参照を 1 つ持っていること（`Some` なら、その参照は返す値が持つ）。
pub unsafe fn take_value(p: *mut u64, kind: HeapKind) -> Option<Value> {
    match kind {
        // SAFETY: 呼ぶ側が守る
        HeapKind::Instance => Some(Value::Instance(unsafe { InstRef::adopt_block(p) })),
        HeapKind::List | HeapKind::Dict | HeapKind::Set | HeapKind::Str => None,
        // SAFETY: 呼ぶ側が守る（`p` はその種類のブロック）
        HeapKind::Tuple => Some(Value::Tuple(unsafe { ShRc::<TupleData>::adopt_block(p) })),
        HeapKind::FrozenSet => Some(Value::FrozenSet(unsafe { ShRc::<SetData>::adopt_block(p) })),
        HeapKind::Bytes => Some(Value::Bytes(unsafe { SharedBytes::adopt_block(p) })),
        HeapKind::Function => Some(Value::Function(unsafe { PtRef::<FnValue>::adopt_block(p) })),
        HeapKind::OverloadedFn => Some(Value::OverloadedFn(unsafe { PtRef::<OverloadSet>::adopt_block(p) })),
        HeapKind::GeneratorFn => Some(Value::GeneratorFn(unsafe { PtRef::<GeneratorFnValue>::adopt_block(p) })),
        HeapKind::Class => Some(Value::Class(unsafe { PtRef::<ClassValue>::adopt_block(p) })),
        HeapKind::Generator => Some(Value::Generator(unsafe { GenRef::adopt_block(p) })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 番号は生成コードが埋め込む（`.arc` に残る）ので変えない。
    #[test]
    fn heap_kind_codes_are_fixed() {
        let codes: Vec<i32> = HeapKind::ALL.iter().map(|k| k.code()).collect();
        assert_eq!(codes, (0..13).collect::<Vec<i32>>());
        assert_eq!(HeapKind::from_code(4), Some(HeapKind::Str));
        assert_eq!(HeapKind::from_code(12), Some(HeapKind::Generator));
        assert_eq!(HeapKind::from_code(13), None);
    }

    /// ポインタで足した参照・減らした参照が、Rust の参照カウントと同じ 8 バイトを数える。
    #[test]
    fn retain_release_round_trip() {
        let l = crate::interpreter::ListRef::new(vec![Value::Int(1)]);
        let v = Value::List(l.clone());
        let p = of_value(&v, HeapKind::List).expect("a list");
        assert_eq!(l.strong_count(), 2);
        // SAFETY: `l` が生かしている
        unsafe { retain(p, HeapKind::List) };
        assert_eq!(l.strong_count(), 3);
        // SAFETY: 上で足した 1 つを手放す
        unsafe { release(p, HeapKind::List) };
        assert_eq!(l.strong_count(), 2);
        // SAFETY: 生きている
        let w = unsafe { to_value(p, HeapKind::List) }.expect("a list value");
        assert_eq!(l.strong_count(), 3);
        drop(w);
        drop(v);
        assert_eq!(l.strong_count(), 1);
        assert!(of_value(&Value::Int(1), HeapKind::List).is_none());
    }

    /// 3-27 の ⅰ で足した種類（`tuple` / `bytes` / `frozenset`）も、ポインタと値を行き来し、足した参照・減らした参照が Rust の参照カウントと同じ。
    #[test]
    fn block_kinds_round_trip() {
        use super::super::ShRc;
        let t = ShRc::new(TupleData::new(vec![Value::Int(1)]));
        let cases = [
            (Value::Tuple(t.clone()), HeapKind::Tuple),
            (Value::bytes(vec![7u8]), HeapKind::Bytes),
            (Value::FrozenSet(ShRc::new(SetData::from(vec![Value::Int(2)]))), HeapKind::FrozenSet),
        ];
        for (v, kind) in cases {
            let p = of_value(&v, kind).expect("a block");
            assert!(of_value(&v, HeapKind::List).is_none());
            // SAFETY: `v` が生かしている。足した 1 つを値にして捨てる・足して手放す
            unsafe {
                let w = to_value(p, kind).expect("a value");
                assert!(crate::interpreter::Interpreter::values_eq_pure(&w, &v).unwrap_or(false));
                drop(w);
                retain(p, kind);
                release(p, kind);
            }
        }
        assert_eq!(ShRc::strong_count(&t), 1);
    }

    /// 持っているポインタにしたインスタンスを、参照カウントを変えずに値へ戻せる（3-10 の生成の結果をアリーナへ移す経路）。
    #[test]
    fn instance_block_into_and_take_keep_the_count() {
        use crate::interpreter::value::{ClassPtr, ClassValue, InstanceData};
        let cls = std::rc::Rc::new(ClassValue::synthetic("Probe", ClassPtr::new_user("Probe")));
        let r = InstRef::new(InstanceData::new_empty(cls, 0));
        let keep = r.clone();
        assert_eq!(keep.strong_count(), 2);
        let p = r.into_block();
        assert_eq!(keep.strong_count(), 2);
        // SAFETY: `into_block` が持たせた 1 つを受け取る
        let v = unsafe { take_value(p, HeapKind::Instance) }.expect("an instance");
        assert_eq!(keep.strong_count(), 2);
        drop(v);
        assert_eq!(keep.strong_count(), 1);
        // ほかの種類は受け取らない
        // SAFETY: `None` を返す種類はポインタに触れない
        assert!(unsafe { take_value(p, HeapKind::List) }.is_none());
    }

    /// 文字列のボックスの参照カウントもポインタで増減できる。値には戻せない。
    #[test]
    fn str_heads_count_but_do_not_round_trip() {
        let t = SharedText::from("abc");
        let v = Value::Str(t.clone());
        let p = of_value(&v, HeapKind::Str).expect("a str");
        assert_eq!(SharedText::ref_count(&t), 2);
        // SAFETY: `t` が生かしている
        unsafe { retain(p, HeapKind::Str) };
        assert_eq!(SharedText::ref_count(&t), 3);
        // SAFETY: 上で足した 1 つを手放す
        unsafe { release(p, HeapKind::Str) };
        assert_eq!(SharedText::ref_count(&t), 2);
        // SAFETY: 生きている
        assert!(unsafe { to_value(p, HeapKind::Str) }.is_none());
    }
}
