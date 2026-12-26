// value/thread_classes.rs — 共有中のインスタンスのクラスを、スレッドごとのコピーで引く（object_memory_plan.md 2-10・D-14）。
//
// インスタンスのプレフィックスはクラス（`Rc<ClassValue>`）を持つ。クラスはメソッドの関数（`Rc<FnValue>`）・本体の AST（IC のセル）・
// VM のコードのキャッシュ・`static mut` のセルを持ち、どれも 1 つのスレッドだけが触る前提（`Rc` / `Cell` / `RefCell`）。
// 非同期タスクと `mut` で共有したインスタンス（共有中のフラグ・D-2）を別のスレッドが使うと、プレフィックスのクラスの参照カウントを増減し、
// そのクラスのメソッドを呼んで、作ったスレッドと同時にこれらを書き換えていた（2-7 の行の「残り」）。
//
// ⇒ 共有中のインスタンスのクラスは、使うスレッドが**自分の写し**を引く（`InstanceData::class`）。コピーは同じ型記述子（`ClassPtr`・
//   `ClassValue::desc`）を持つので、型の判定・IC のセル・スロットの位置は同じ。どのスレッドもプレフィックスのクラスの参照カウントに触らない
//   （共有中のインスタンスを捨てるとき、プレフィックスのクラスの参照は、そのスレッドのクラスのときだけ返す・`InstanceData` の `Drop`）。
//
// スレッドの表（`OWN`）に入れる所:
// - 非同期タスクの始め: 送られてきた大域・名前・クラスの文脈のクラス（[`register_task_classes`]。タスクの `static mut` と同じコピー）
// - インスタンスに共有中のフラグを立てるとき（そのインスタンスを作ったスレッドで立てる・`share_mark`）: プレフィックスのクラス
//   （[`prepare_for_sharing`]）
// 表に無いとき（ほかのスレッドが作ったインスタンスで、このスレッドがそのクラスを持たない）は、フラグを立てたスレッドが置いた
// 予備（`SPARES`・そのクラスのディープコピー・誰も使わない）を、錠を持ったままこのスレッドで深く写して表に入れる。
//
// ⚠ 表の項目は消さない（スレッドが終わるまで生かす）。[`class_ptr_for_desc`] が返す項目のポインタは、`InstanceData::class` が参照にして、引いたインスタンスの借用の間
//   返すため。非同期タスクはタスクごとに新しいスレッドで走るので、表はタスクと一緒に捨てる。
// ⚠ 予備から写したクラスの `static mut` は、作ったスレッドのものと別になる（タスクへ送るクラスのコピーと同じ規則）。メインの
//   スレッドでは、自分が作ったインスタンスにフラグを立てたクラスは自分のクラスを使う。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};

use super::{isolated_class_copy_session, ClassValue, Value};

thread_local! {
    /// このスレッドのクラスのコピー（型記述子のポインタ → クラス）。`Box` なので項目のポインタは表が伸びても動かない。
    static OWN: RefCell<HashMap<usize, Box<Rc<ClassValue>>>> = RefCell::new(HashMap::new());
    /// このスレッドが [`prepare_for_sharing`] で予備があることを確かめた型記述子のポインタ（2 回目からは錠を取らない）。
    /// ⚠ `OWN` に入っていても予備があるとは限らない（タスクの始めに入れたクラス）。
    static READY: RefCell<HashSet<usize>> = RefCell::new(HashSet::new());
    /// 予備から写したときに一緒に写したクラス（`static mut` の中のインスタンスのクラス）のうち、`OWN` に同じ型記述子があって入れられ
    /// なかったもの。[`clear_own_statics`] が `OWN` と同じく `static mut` を捨てる（open_bugs.md #79）。
    static ADOPTED: RefCell<Vec<Rc<ClassValue>>> = const { RefCell::new(Vec::new()) };
}

/// 予備のクラス（ディープコピー・錠を持ったまま写すだけで、誰も使わない）。`static mut` の中の自分のクラスのインスタンスは、この
/// 予備そのものを指す（`ClassValue::deep_clone_rc`。以前は `deep_clone` で、中のインスタンスがもう 1 つのコピーを指し、そのコピーと
/// インスタンスの輪が残った）。
struct Spare(Rc<ClassValue>);
// SAFETY: 中の `Rc` / `Cell` は予備だけのもの（ほかの値と共有しないディープコピー）で、`SPARES` の錠を持つスレッドだけが触る
unsafe impl Send for Spare {}

/// 共有中のインスタンスを作ったスレッドが置く予備（型記述子のポインタ → 予備）。
static SPARES: OnceLock<Mutex<HashMap<usize, Spare>>> = OnceLock::new();

fn spares() -> std::sync::MutexGuard<'static, HashMap<usize, Spare>> {
    SPARES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// このスレッドの表に `class` を入れる（同じ型記述子が既にあれば何もしない）。
fn register(class: &Rc<ClassValue>) {
    OWN.with(|own| {
        own.borrow_mut().entry(class.desc.addr()).or_insert_with(|| Box::new(class.clone()));
    });
}

/// `class` をこのスレッドの表に入れ（同じ型記述子が無ければ）、表の項目が `class` そのものなら真。プレフィックスのクラスを空にした
/// インスタンスは、型記述子でこの項目を引く（object_memory_plan.md 3-19 の ⅱ）。DLL の型記述子を使った `class` の定義も入れる（その型記述子だけで
/// 作ったインスタンス・3-19 の ⅳ）。
pub(crate) fn hold(class: &Rc<ClassValue>) -> bool {
    OWN.with(|own| Rc::ptr_eq(own.borrow_mut().entry(class.desc.addr()).or_insert_with(|| Box::new(class.clone())), class))
}

/// インスタンスに共有中のフラグを立てるとき（そのインスタンスを作ったスレッドで）に、プレフィックスのクラス `class` を、このスレッドの表と
/// 予備に置く。
///
/// 例: `thread_classes::prepare_for_sharing(class);`（`InstRef::mark_shared` がフラグを立てる前に）
pub(crate) fn prepare_for_sharing(class: &Rc<ClassValue>) {
    let desc = class.desc.addr();
    if READY.with(|ready| ready.borrow().contains(&desc)) {
        return;
    }
    register(class);
    spares().entry(desc).or_insert_with(|| Spare(isolated_class_copy_session(|| class.deep_clone_rc()).0));
    READY.with(|ready| ready.borrow_mut().insert(desc));
}

/// このスレッドの表のクラスの全部。
pub(crate) fn own_classes() -> Vec<Rc<ClassValue>> {
    OWN.with(|own| own.borrow().values().map(|c| (**c).clone()).collect())
}

/// このスレッドの表の、クラスから作った `new_type`（[`ClassValue::new_type_parent`]）の全部。
pub(crate) fn own_new_types() -> Vec<Rc<ClassValue>> {
    let mut classes = own_classes();
    classes.retain(|c| c.new_type_parent.is_some());
    classes
}

/// `class` にメソッドを足した後で（`exec/methods.rs`）、予備があれば作り直す（後で始めるタスクが、足したメソッドも引けるように）。
pub(crate) fn renew_spare(class: &Rc<ClassValue>) {
    let desc = class.desc.addr();
    if !spares().contains_key(&desc) {
        return;
    }
    let (copy, _) = isolated_class_copy_session(|| class.deep_clone_rc());
    let old = spares().insert(desc, Spare(copy));
    drop(old);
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

/// 型記述子のポインタ `desc` のクラスの、このスレッドのコピーのポインタ（表の項目・スレッドが終わるまで動かない）。共有中のインスタンスと
/// 共有中のクラスの値（`Value::Class`・`thread_values`）、プレフィックスのクラスが空のインスタンス（[`hold`]・3-19 の ⅱ）が引く。
///
/// # Panics
/// 表にも予備にも無いとき（[`prepare_for_sharing`] / [`hold`] を呼ばなかった: 内部のエラー）。
pub(crate) fn class_ptr_for_desc(desc: usize) -> *const Rc<ClassValue> {
    let found = OWN.with(|own| own.borrow().get(&desc).map(|b| &**b as *const Rc<ClassValue>));
    match found {
        Some(p) => p,
        None => adopt_spare(desc),
    }
}

/// 予備をこのスレッドで深く写して表に入れ、その項目のポインタを返す。
#[cold]
#[inline(never)]
fn adopt_spare(desc: usize) -> *const Rc<ClassValue> {
    let (copy, made) = {
        let spares = spares();
        let spare = spares
            .get(&desc)
            .unwrap_or_else(|| panic!("internal error: the class of a shared instance was not prepared for other threads"));
        isolated_class_copy_session(|| spare.0.deep_clone_rc())
    };
    // 一緒に写したクラスも表に入れる（同じ型記述子が既にあれば、`static mut` を捨てるためだけに別に持つ）
    for c in &made {
        if !Rc::ptr_eq(c, &copy) && !hold(c) {
            ADOPTED.with(|a| a.borrow_mut().push(c.clone()));
        }
    }
    OWN.with(|own| {
        let mut own = own.borrow_mut();
        let entry = own.entry(desc).or_insert_with(|| Box::new(copy));
        &**entry as *const Rc<ClassValue>
    })
}

/// このスレッドの表の、型記述子のポインタ `desc` のクラス（無ければ `None`・予備は写さない）。非同期タスクが返した値のインスタンスを、
/// 受け取ったスレッドのクラスに付け替えるときに引く（`async_mgr::rehome_result`・open_bugs.md #79）。
pub(crate) fn own_class(desc: usize) -> Option<Rc<ClassValue>> {
    OWN.with(|own| own.borrow().get(&desc).map(|b| (**b).clone()))
}

/// 非同期タスクの始めに、送られてきた環境のディープコピーで作ったクラスのコピー（`ClassValue::deep_clone_rc` のセッションの並び）を、この
/// スレッドの表に入れる（大域に名前の無いクラス〔インスタンスだけが持つクラス〕も、タスクの終わりに `static mut` を捨てるため）。
pub(crate) fn register_classes(classes: &[Rc<ClassValue>]) {
    for c in classes {
        register(c);
    }
}

/// このスレッドの表のクラスの `static mut` の値を全部捨てる（非同期タスクの終わり・open_bugs.md #79）。
///
/// タスクの中のクラスはメインから送ったコピー（タスクのスレッドのもの）で、`static mut` に自分のクラスのインスタンスを入れると
/// コピー → `static mut` → インスタンス → コピーの輪になり、タスクごとに放されずに残った。タスクが返した値のインスタンスは、
/// 受け取ったスレッドのクラスに付け替える（`async_mgr::rehome_result`）ので、コピーの `static mut` を後から読む者はいない。
/// ⚠ 値を捨てるのは借用と表の借用を返してから（捨てた値の後始末が表を引くことがある）。
/// メインのスレッドでも終わるときに呼ぶ（予備から写したクラス・`lib.rs` の `ClearClassStatics`）。
pub(crate) fn clear_own_statics() {
    let mut classes: Vec<Rc<ClassValue>> = OWN.with(|own| own.borrow().values().map(|b| (**b).clone()).collect());
    classes.extend(ADOPTED.with(|a| a.borrow().clone()));
    let mut dropped: Vec<Value> = Vec::new();
    for class in &classes {
        take_statics(class, &mut dropped);
    }
    drop(dropped);
}

/// 共有中のインスタンスのプレフィックスのクラス `class` が、このスレッドの表のクラスそのものか（参照カウントに触ってよいか）。ほかのスレッドの
/// クラスでも、比べるのはポインタと型記述子（作った後に変わらない）だけ。スレッドの終わり（表を捨てた後）は偽。
pub(super) fn is_own(class: &Rc<ClassValue>) -> bool {
    OWN.try_with(|own| own.try_borrow().is_ok_and(|own| own.get(&class.desc.addr()).is_some_and(|c| Rc::ptr_eq(c, class))))
        .unwrap_or(false)
}

/// 予備のクラスの `static mut` と `const` の値を全部捨てる（プロセスの終わり・メインのスレッドで・open_bugs.md #79）。予備は解放しない
/// （D-12）ので、`static mut` が自分のクラスのインスタンスを持つと、予備とインスタンスの輪が終わりまで残る。
/// ⚠ 値を捨てるのは錠を返してから（捨てた値の後始末が [`class_ptr_for_desc`] から錠を取ることがある）。
/// ⚠ 値を取り出すのは錠の中（待たなかったタスクがまだ予備を写していても、取り出す前か後の予備を写す）。
pub(crate) fn clear_spare_statics() {
    let mut dropped: Vec<Value> = Vec::new();
    {
        let spares = spares();
        for spare in spares.values() {
            take_statics(&spare.0, &mut dropped);
        }
    }
    drop(dropped);
    // `const` の値も捨てる（open_bugs.md #41。以前は `const NAMES: list[str]` の list が終わりまで残った）。`static mut` の中のインスタンスが
    // 予備を指していることがあるので、それを捨てて予備を指すものが無くなってから取り出す
    let mut consts: Vec<Value> = Vec::new();
    for spare in spares().values_mut() {
        if let Some(class) = Rc::get_mut(&mut spare.0) {
            consts.extend(class.class_vars.values_mut().map(|v| std::mem::replace(v, Value::None)));
        }
    }
    drop(consts);
}

/// `class` の `static mut` の値を `None` に置き換え、元の値を `out` に積む（借りられているスロットは飛ばす）。
fn take_statics(class: &ClassValue, out: &mut Vec<Value>) {
    for cell in class.static_vars.values() {
        if let Ok(mut v) = cell.try_borrow_mut() {
            out.push(std::mem::replace(&mut *v, Value::None));
        }
    }
}

#[cfg(test)]
#[path = "thread_classes/tests.rs"]
mod tests;
