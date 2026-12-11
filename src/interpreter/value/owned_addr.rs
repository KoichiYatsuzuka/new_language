// value/owned_addr.rs — 生成コードが持つ番地（object_memory_plan.md 3-9・D-8 / D-9 の包む段）: 番地の指す物の種類の番号
// （[`HeapKind`]）と、番地と Rust の参照の行き来。
//
// 生成コードは物（インスタンス・`list` / `dict` / `set`・文字列の箱）を、塊の管理用の語（参照の数の語）の番地で持つ。
// - 持っている番地: 参照の数を 1 つ持つ。手放すときに 1 減らし、0 になったら放す
// - 借りた番地: 数えない（ほかの持ち主が生かしている間だけ使う）
// 参照の数の増減は、生成コードが命令で行う（ふつうの数の道・`llvm_codegen/owned.rs` の `emit_rc`）。共有中の物・最後の参照・
// 放した物の印に当たったときだけ、コールバック（`native_api` の field 140）がここの [`retain`] / [`release`] を呼ぶ。
//
// 番地の位置（どれも語 0 = 参照の数の語の番地）:
// - インスタンス: `InstRef::block_ptr`（接頭部の後ろの塊の語 0・`inst_ref::mgmt` の bit）
// - `list` / `dict` / `set`: `SharedColl::block_ptr`（`CollBlock` の語 0・同じ bit）
// - 文字列: `SharedText::head_ptr`（箱の頭の `refs`・最上位の bit が共有中・残りが参照の数）。⚠ 文字列の値は（箱, 長さ）なので、
//   番地だけからは値に戻せない（[`to_value`] は `None`）。長さを箱に持つ形（D-11・3-6）の後に戻せるようにする

use super::{DictData, InstRef, ListData, SetData, SharedColl, Value};
use crate::shared_text::SharedText;

/// 生成コードが持つ番地の指す物の種類（コールバックへ渡す番号・`llvm_codegen/owned.rs` の `ObjTy::heap_kind` が使う）。
///
/// 例: `HeapKind::from_code(0) == Some(HeapKind::Instance)`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub enum HeapKind {
    /// インスタンスの塊
    Instance = 0,
    /// `list` の塊
    List = 1,
    /// `dict` の塊
    Dict = 2,
    /// `set` の塊
    Set = 3,
    /// 文字列の箱
    Str = 4,
}

impl HeapKind {
    /// 全部の種類（番号の順）。
    pub const ALL: [HeapKind; 5] = [HeapKind::Instance, HeapKind::List, HeapKind::Dict, HeapKind::Set, HeapKind::Str];

    /// コールバックへ渡す番号。
    pub const fn code(self) -> i32 {
        self as i32
    }

    /// 番号から種類を引く（知らない番号は `None`）。
    pub fn from_code(code: i32) -> Option<HeapKind> {
        Self::ALL.into_iter().find(|k| k.code() == code)
    }

    /// 参照の数の語のうち、ふつうの数の道で見る bit（共有中の bit と参照の数の bit）。語のこの部分が 1 以上
    /// [`Self::rc_limit`] 未満のとき、共有中でなく生きている（生成コードの `emit_rc` が使う）。
    pub const fn rc_mask(self) -> u64 {
        match self {
            HeapKind::Str => u64::MAX,
            _ => super::mgmt::SHARED | super::mgmt::COUNT,
        }
    }

    /// 参照の数の上限（これ以上は止める・`Rc` と同じ）。共有中の bit が立った語は、[`Self::rc_mask`] で取り出すとこれより大きい。
    pub const fn rc_limit(self) -> u64 {
        match self {
            HeapKind::Str => crate::shared_text::TEXT_SHARED as u64 - 1,
            _ => super::mgmt::COUNT,
        }
    }
}

/// 番地 `p`（種類 `kind`）の物の参照の数を 1 足す（共有中なら原子的に・数があふれたら止める）。
///
/// # Safety
/// `p` は `kind` の物の語 0 の番地で、物が生きていること（放した物なら、印を見て止める・object_memory_plan.md 3-8）。
pub unsafe fn retain(p: *mut u64, kind: HeapKind) {
    // SAFETY: 呼ぶ側が守る
    unsafe {
        match kind {
            HeapKind::Instance => InstRef::retain_block(p),
            HeapKind::List => SharedColl::<ListData>::retain_block(p),
            HeapKind::Dict => SharedColl::<DictData>::retain_block(p),
            HeapKind::Set => SharedColl::<SetData>::retain_block(p),
            HeapKind::Str => SharedText::retain_head(p.cast()),
        }
    }
}

/// 番地 `p`（種類 `kind`）の物の参照の数を 1 減らし、0 になったら放す。
///
/// # Safety
/// `p` は `kind` の物の語 0 の番地で、呼ぶ側が参照を 1 つ持っていること（その参照はここで手放す）。
pub unsafe fn release(p: *mut u64, kind: HeapKind) {
    // SAFETY: 呼ぶ側が守る
    unsafe {
        match kind {
            HeapKind::Instance => InstRef::release_block(p),
            HeapKind::List => SharedColl::<ListData>::release_block(p),
            HeapKind::Dict => SharedColl::<DictData>::release_block(p),
            HeapKind::Set => SharedColl::<SetData>::release_block(p),
            HeapKind::Str => SharedText::release_head(p.cast()),
        }
    }
}

/// 値 `v` が種類 `kind` の物なら、その番地（借りた番地・参照の数は足さない）。ほかの値は `None`。
///
/// 例: `of_value(&Value::List(l), HeapKind::List)` は `l` の塊の語 0 の番地
pub fn of_value(v: &Value, kind: HeapKind) -> Option<*mut u64> {
    match (kind, v) {
        (HeapKind::Instance, Value::Instance(r)) => Some(r.block_ptr()),
        (HeapKind::List, Value::List(l)) => Some(l.block_ptr()),
        (HeapKind::Dict, Value::Dict(d)) => Some(d.block_ptr()),
        (HeapKind::Set, Value::Set(s)) => Some(s.block_ptr()),
        (HeapKind::Str, Value::Str(t)) => Some(t.head_ptr().cast()),
        _ => None,
    }
}

/// 番地 `p`（種類 `kind`）の物を指す値を作る（参照の数を 1 足す）。文字列は番地だけからは作れないので `None`（このファイルの先頭）。
///
/// # Safety
/// `p` は `kind` の物の語 0 の番地で、物が生きていること。
pub unsafe fn to_value(p: *mut u64, kind: HeapKind) -> Option<Value> {
    // SAFETY: 呼ぶ側が守る。どれも参照を 1 つ足して作る
    unsafe {
        Some(match kind {
            HeapKind::Instance => Value::Instance(InstRef::clone_from_block(p)),
            HeapKind::List => Value::List(SharedColl::<ListData>::clone_from_block(p)),
            HeapKind::Dict => Value::Dict(SharedColl::<DictData>::clone_from_block(p)),
            HeapKind::Set => Value::Set(SharedColl::<SetData>::clone_from_block(p)),
            HeapKind::Str => return None,
        })
    }
}

/// 持っている番地 `p`（種類 `kind`）の参照を受け取って値にする（参照の数は変えない・生成コードの持っている番地をアリーナへ
/// 移す・object_memory_plan.md 3-10）。今はインスタンスだけ（ほかの種類は `None` で、何も受け取らない）。
///
/// # Safety
/// `p` は `kind` の物の語 0 の番地で、呼ぶ側が参照を 1 つ持っていること（`Some` なら、その参照は返す値が持つ）。
pub unsafe fn take_value(p: *mut u64, kind: HeapKind) -> Option<Value> {
    match kind {
        // SAFETY: 呼ぶ側が守る
        HeapKind::Instance => Some(Value::Instance(unsafe { InstRef::adopt_block(p) })),
        HeapKind::List | HeapKind::Dict | HeapKind::Set | HeapKind::Str => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 番号は生成コードが埋め込む（`.arc` に残る）ので変えない。
    #[test]
    fn heap_kind_codes_are_fixed() {
        let codes: Vec<i32> = HeapKind::ALL.iter().map(|k| k.code()).collect();
        assert_eq!(codes, vec![0, 1, 2, 3, 4]);
        assert_eq!(HeapKind::from_code(4), Some(HeapKind::Str));
        assert_eq!(HeapKind::from_code(5), None);
    }

    /// 番地で足した参照・減らした参照が、Rust の参照の数と同じ語を数える。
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

    /// 持っている番地にしたインスタンスを、参照の数を変えずに値へ戻せる（3-10 の生成の結果をアリーナへ移す道）。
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
        // SAFETY: `None` を返す種類は番地に触れない
        assert!(unsafe { take_value(p, HeapKind::List) }.is_none());
    }

    /// 文字列の箱の参照の数も番地で増減できる。値には戻せない。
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
