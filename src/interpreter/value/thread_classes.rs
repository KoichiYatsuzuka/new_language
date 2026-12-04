// value/thread_classes.rs — 共有中のインスタンスのクラスを、スレッドごとの写しで引く（object_memory_plan.md 2-10・D-14）。
//
// インスタンスの接頭部はクラス（`Rc<ClassValue>`）を持つ。クラスはメソッドの関数（`Rc<FnValue>`）・本体の AST（IC のセル）・
// VM のコードのキャッシュ・`static mut` のセルを持ち、どれも 1 つのスレッドだけが触る前提（`Rc` / `Cell` / `RefCell`）。
// 非同期タスクと `mut` で共有したインスタンス（共有中の印・D-2）を別のスレッドが使うと、接頭部のクラスの参照の数を増減し、
// そのクラスのメソッドを呼んで、作ったスレッドと同時にこれらを書き換えていた（2-7 の行の「残り」）。
//
// ⇒ 共有中のインスタンスのクラスは、使うスレッドが**自分の写し**を引く（`InstanceData::class`）。写しは同じ記述（`ClassPtr`・
//   `ClassValue::desc`）を持つので、型の判定・IC のセル・欄の位置は同じ。どのスレッドも接頭部のクラスの参照の数に触らない
//   （共有中のインスタンスを捨てるとき、接頭部のクラスの参照は返さない・`InstanceData` の `Drop`）。
//
// スレッドの表（`OWN`）に入れる所:
// - 非同期タスクの始め: 送られてきた大域・名前・クラスの文脈のクラス（[`register_task_classes`]。タスクの `static mut` と同じ写し）
// - インスタンスに共有中の印を立てるとき（そのインスタンスを作ったスレッドで立てる・`share_mark`）: 接頭部のクラス
//   （[`prepare_for_sharing`]）
// 表に無いとき（ほかのスレッドが作ったインスタンスで、このスレッドがそのクラスを持たない）は、印を立てたスレッドが置いた
// 予備（`SPARES`・そのクラスの深い写し・誰も使わない）を、錠を持ったままこのスレッドで深く写して表に入れる。
//
// ⚠ 表の項目は消さない（スレッドが終わるまで生かす）。[`class_for_thread`] は項目への参照を、引いたインスタンスの借用の間
//   返すため。非同期タスクはタスクごとに新しいスレッドで走るので、表はタスクと一緒に捨てる。
// ⚠ 予備から写したクラスの `static mut` は、作ったスレッドのものと別になる（タスクへ送るクラスの写しと同じ規則）。メインの
//   スレッドでは、自分が作ったインスタンスに印を立てたクラスは自分のクラスを使う。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use super::{ClassValue, Value};

thread_local! {
    /// このスレッドのクラスの写し（記述の番地 → クラス）。`Box` なので項目の番地は表が伸びても動かない。
    static OWN: RefCell<HashMap<usize, Box<Rc<ClassValue>>>> = RefCell::new(HashMap::new());
    /// このスレッドが [`prepare_for_sharing`] で予備があることを確かめた記述の番地（2 回目からは錠を取らない）。
    /// ⚠ `OWN` に入っていても予備があるとは限らない（タスクの始めに入れたクラス）。
    static READY: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
}

/// 予備のクラス（深い写し・錠を持ったまま写すだけで、誰も使わない）。
struct Spare(ClassValue);
// SAFETY: 中の `Rc` / `Cell` は予備だけのもの（ほかの値と共有しない深い写し）で、`SPARES` の錠を持つスレッドだけが触る
unsafe impl Send for Spare {}

/// 共有中のインスタンスを作ったスレッドが置く予備（記述の番地 → 予備）。
static SPARES: OnceLock<Mutex<HashMap<usize, Spare>>> = OnceLock::new();

fn spares() -> std::sync::MutexGuard<'static, HashMap<usize, Spare>> {
    SPARES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// このスレッドの表に `class` を入れる（同じ記述が既にあれば何もしない）。
fn register(class: &Rc<ClassValue>) {
    OWN.with(|own| {
        own.borrow_mut().entry(class.desc.addr()).or_insert_with(|| Box::new(class.clone()));
    });
}

/// インスタンスに共有中の印を立てるとき（そのインスタンスを作ったスレッドで）に、接頭部のクラス `class` を、このスレッドの表と
/// 予備に置く。
///
/// 例: `thread_classes::prepare_for_sharing(class);`（`InstRef::mark_shared` が印を立てる前に）
pub(crate) fn prepare_for_sharing(class: &Rc<ClassValue>) {
    let desc = class.desc.addr();
    if READY.with(|ready| ready.borrow().contains(&desc)) {
        return;
    }
    register(class);
    spares().entry(desc).or_insert_with(|| Spare(class.deep_clone()));
    READY.with(|ready| ready.borrow_mut().insert(desc));
}

/// 非同期タスクの始めに、送られてきた値（大域・名前）とクラスの文脈のクラスを、このスレッドの表に入れる。
///
/// 例: `register_task_classes(env.globals.iter().flatten().map(|(_, v, _)| v));`（`async_mgr::run_task`）
pub(crate) fn register_task_classes<'a>(values: impl Iterator<Item = &'a Value>) {
    for v in values {
        if let Value::Class(c) = v {
            register(c.rc());
        }
    }
}

/// 共有中のインスタンスのクラス（接頭部のクラスは `foreign`・ほかのスレッドのものでありうる）の、このスレッドの写し。
/// ⚠ `foreign` は記述（`desc`）を読むだけで、参照の数にも中身にも触らない。
///
/// # Panics
/// 表にも予備にも無いとき（印を立てるときに [`prepare_for_sharing`] を呼ばなかった: 内部の誤り）。
pub(crate) fn class_for_thread(foreign: &Rc<ClassValue>) -> &Rc<ClassValue> {
    // SAFETY: 表の項目は `Box` で、スレッドが終わるまで消さない（モジュールの先頭）。返す参照は、呼ぶ側のインスタンスの借用
    //   （このスレッドの中）より長く生きない
    unsafe { &*class_ptr_for_desc(foreign.desc.addr()) }
}

/// 記述の番地 `desc` のクラスの、このスレッドの写しの番地（表の項目・スレッドが終わるまで動かない）。共有中のクラスの値
/// （`Value::Class`・`thread_values`）も引く。
///
/// # Panics
/// 表にも予備にも無いとき（[`prepare_for_sharing`] を呼ばなかった: 内部の誤り）。
pub(crate) fn class_ptr_for_desc(desc: usize) -> *const Rc<ClassValue> {
    let found = OWN.with(|own| own.borrow().get(&desc).map(|b| &**b as *const Rc<ClassValue>));
    match found {
        Some(p) => p,
        None => adopt_spare(desc),
    }
}

/// 予備をこのスレッドで深く写して表に入れ、その項目の番地を返す。
#[cold]
#[inline(never)]
fn adopt_spare(desc: usize) -> *const Rc<ClassValue> {
    let copy = {
        let spares = spares();
        let spare = spares
            .get(&desc)
            .unwrap_or_else(|| panic!("internal error: the class of a shared instance was not prepared for other threads"));
        Rc::new(spare.0.deep_clone())
    };
    OWN.with(|own| {
        let mut own = own.borrow_mut();
        let entry = own.entry(desc).or_insert_with(|| Box::new(copy));
        &**entry as *const Rc<ClassValue>
    })
}

#[cfg(test)]
#[path = "thread_classes/tests.rs"]
mod tests;
