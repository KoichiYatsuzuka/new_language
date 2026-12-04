// value/class_ptr.rs — クラスの型の記述 `ClassDesc` と、それを指す `ClassPtr`（object_memory_plan.md 2-1・D-4・D-12・D-13）。
//
// クラスの同一性（`is` / `isinstance` / `except` の照合・IC のセル・`.arc` のガード）は、以前は通し番号 `class_id` で見ていた。
// この計画で番号をやめ、**型の記述への番地**で見る。インスタンスの先頭の塊の語 1 にこの番地を置き（`instance::block`）、
// 生成コードは番地を比べるだけでクラスを確かめる。
//
// ⚠ 番地の先は `ClassValue`（`Rc` の中身）ではなく、別に作る `ClassDesc`。`ClassValue` は非同期タスクへ送るときに深い
//   写しを作る（`ClassValue::deep_clone`・中に `Rc` / `Cell` を持つのでスレッドをまたいで共有できない）が、写しも元と同じ
//   クラスでなければならない（以前は写しが同じ `class_id` を持っていた）。`ClassDesc` は作った後は変えない（`Sync`）ので、
//   写しは同じ `ClassPtr` を持つ。
// ⚠ `ClassDesc` は**解放しない**（D-12）: 作るときに `Box::leak` する。IC のセルはクラスを生かさずに番地を覚えるので、解放した
//   番地を別のクラスが使い回すと、セルが誤って当たる。増えるのはクラスの数だけ（REPL の定義し直し・テンプレートの具体化）。
// ⚠ 組み込みのクラス（`ValueError`・`Path` …）は大域を作るたびに `ClassValue` を作り直すので、鍵（名前）ごとに 1 つの記述を
//   使い回す（known_bugs.md #30・[`ClassPtr::builtin`]）。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// クラスの型の記述（作った後は変えない・解放しない）。
///
/// メンバー:
/// - `name`（`Box<str>`）: 作ったときのクラスの名前（表示とデバッグ用。同一性には使わない）
/// - `builtin`（`bool`）: 組み込みのクラス（[`ClassPtr::builtin`] が作った）か
///
/// ⚠ 64 バイト境界に置く（下位 6 bit が 0）。IC のセルは番地を詰めて覚える（[`ClassPtr::ic_key`]・型の判定の覚え）。
#[repr(C, align(64))]
#[derive(Debug)]
pub struct ClassDesc {
    pub name: Box<str>,
    pub builtin: bool,
}

/// クラスの型の記述への番地。クラスの同一性はこれで決まる（同じ記述を指せば同じクラス）。
///
/// メンバー:
/// - `0`（`&'static ClassDesc`・private）: 指す記述（解放しない）
///
/// 関数:
/// - [`Self::new_user`]: 利用者のクラス（定義ごとに新しい記述）
/// - [`Self::builtin`]: 組み込みのクラス（鍵ごとに 1 つ）
/// - [`Self::addr`]: 番地（塊の語 1・ガードのセル・表の鍵）
/// - [`Self::ic_key`]: 属性の IC のセルに詰める鍵（番地を 64 で割ったもの）
/// - [`Self::is_builtin`] / [`Self::from_addr`]
///
/// 例:
/// ```ignore
/// let a = ClassPtr::new_user("Vec3");
/// let b = a;                         // 写しも同じクラス
/// assert_eq!(a, b);
/// assert_ne!(a, ClassPtr::new_user("Vec3"));   // 同じ名前でも定義が違えば別のクラス
/// assert_eq!(ClassPtr::builtin("ValueError"), ClassPtr::builtin("ValueError"));
/// ```
#[derive(Clone, Copy)]
pub struct ClassPtr(&'static ClassDesc);

impl ClassPtr {
    /// 利用者のクラス（`class` の定義・テンプレートの具体化・enum・`new_type`・Python のクラスの包みなど）の新しい記述を作る。
    /// 定義を実行するたびに呼ぶ（同じ名前でも別のクラス）。
    pub fn new_user(name: impl AsRef<str>) -> ClassPtr {
        ClassPtr(Box::leak(Box::new(ClassDesc { name: name.as_ref().into(), builtin: false })))
    }

    /// 組み込みのクラスの記述。**鍵ごとにプロセスで 1 つ**（スレッドもモジュールも同じ記述）。
    ///
    /// 組み込みのクラスは大域を作るたびに作り直す（`builtin_global_scope`）ので、作るたびに新しい記述にすると、モジュールの中で
    /// 出した `ValueError` と本体の `ValueError` が別のクラスになる（known_bugs.md #30）。同じ鍵のクラスはどれも同じ関数が作る
    /// 同じ形なので、記述を共有してもフィールドの並びは食い違わない。
    pub fn builtin(key: &str) -> ClassPtr {
        static TABLE: OnceLock<Mutex<HashMap<String, ClassPtr>>> = OnceLock::new();
        let mut table = TABLE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&p) = table.get(key) {
            return p;
        }
        let p = ClassPtr(Box::leak(Box::new(ClassDesc { name: key.into(), builtin: true })));
        table.insert(key.to_string(), p);
        p
    }

    /// 番地（0 にはならない）。インスタンスの塊の語 1・`.arc` のガードのセル・クラスごとの表の鍵に使う。
    #[inline(always)]
    pub fn addr(self) -> usize {
        self.0 as *const ClassDesc as usize
    }

    /// 属性の IC のセル（`ast::AttrCache`）に詰める鍵。番地を 64 で割ったもの（記述は 64 バイト境界なので、別のクラスは
    /// 別の鍵）。
    /// ⚠ [`crate::ast::AttrCache::KEY_BITS`] bit に収まらない鍵（番地が 2^47 以上）は、詰めるとき（`AttrCache::pack`）に
    ///   断る（そのクラスでは IC を埋めない・毎回遅い道）。照合（`AttrCache::probe`）は詰めた値の鍵の部分（`KEY_BITS` bit）と
    ///   比べるので、収まらない鍵はどのセルとも一致しない。⇒ ここでは範囲を確かめない（照合の速い道に分岐を足さない）。
    ///
    /// 例: `cache.fill(cls.desc.ic_key(), idx, access)`
    #[inline(always)]
    pub fn ic_key(self) -> u64 {
        (self.addr() >> 6) as u64
    }

    /// 組み込みのクラス（[`Self::builtin`]）か。
    #[inline]
    pub fn is_builtin(self) -> bool {
        self.0.builtin
    }

    /// 番地 `addr` の記述（[`Self::addr`] が返した値・塊の語 1 から読んだ値）。0 は `None`。
    ///
    /// # Safety
    /// `addr` は 0 か、[`Self::addr`] が返した値であること（記述は解放しないので、一度返した番地はずっと有効）。
    #[inline]
    pub unsafe fn from_addr(addr: usize) -> Option<ClassPtr> {
        // SAFETY: 関数の契約
        (addr != 0).then(|| ClassPtr(unsafe { &*(addr as *const ClassDesc) }))
    }
}

impl PartialEq for ClassPtr {
    #[inline(always)]
    fn eq(&self, other: &ClassPtr) -> bool {
        std::ptr::eq(self.0, other.0)
    }
}
impl Eq for ClassPtr {}

impl std::hash::Hash for ClassPtr {
    /// 番地を 64 で割った値を 1 語で書く（記述は 64 バイト境界なので下位 6 bit がいつも 0。そのまま書くと、FxHash
    /// （`interpreter::ClassMap`）の下位 bit が偏り、表の桶が 64 個に 1 個しか使われない）。
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        h.write_u64((self.addr() >> 6) as u64)
    }
}

impl std::fmt::Debug for ClassPtr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ClassPtr({} @ {:#x})", self.0.name, self.addr())
    }
}

#[cfg(test)]
#[path = "class_ptr/tests.rs"]
mod tests;
