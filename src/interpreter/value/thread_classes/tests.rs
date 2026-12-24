use super::*;
use crate::interpreter::value::{ClassPtr, InstRef, InstanceData};

/// テスト用のクラス（型記述子はテストごとに新しく作る: `SPARES` はプロセスで 1 つなので、テストどうしで混ざらない）。
fn probe_class(name: &str) -> Rc<ClassValue> {
    Rc::new(ClassValue::synthetic(name, ClassPtr::new_user(name)))
}

/// 共有中のインスタンスをほかのスレッドへ渡すための包み（中身は共有中のフラグを持つので、参照カウントは原子的に増減する）。
struct Sent(InstRef);
// SAFETY: テストの中で、共有中のフラグを立てたインスタンスだけを包む
unsafe impl Send for Sent {}

/// タスクへ送るクラスのディープコピー（`async_mgr` が送るコピーと同じ・ほかの値と `Rc` を共有しない）を送る包み。
struct SentClass(ClassValue);
// SAFETY: `ClassValue::deep_clone` のコピーは、ほかの値と `Rc` / `Cell` を共有しない
unsafe impl Send for SentClass {}

/// 作ったスレッドは自分のクラスを引き、ほかのスレッドは同じ型記述子を持つ自分のコピーを引く（何度引いても同じコピー）。
#[test]
fn another_thread_gets_its_own_copy_of_the_class() {
    let class = probe_class("ThreadClassProbeA");
    let inst = InstRef::new(InstanceData::new_empty(class.clone(), 0));
    assert!(inst.mark_shared());
    assert!(Rc::ptr_eq(inst.borrow().class(), &class), "the owner thread keeps its class");
    let desc = class.desc.addr();
    let sent = Sent(inst.clone());
    let (other_desc, same_twice, other_addr) = std::thread::spawn(move || {
        let sent = sent;
        let first = sent.0.borrow().class().clone();
        let second = sent.0.borrow().class().clone();
        (first.desc.addr(), Rc::ptr_eq(&first, &second), Rc::as_ptr(&first) as usize)
    })
    .join()
    .expect("the other thread must not panic");
    assert_eq!(other_desc, desc, "the copy has the same class descriptor");
    assert!(same_twice, "the thread keeps one copy");
    assert_ne!(other_addr, Rc::as_ptr(&class) as usize, "the other thread does not touch the owner's class");
}

/// タスクの始めに登録したクラス（送られてきたコピー）は、そのスレッドで共有中のインスタンスを引くときに使う。そのクラスの
/// インスタンスにフラグを立てたときも予備を置くので、登録していないスレッド（ここではメイン）からも引ける。
#[test]
fn a_class_registered_at_task_start_is_used_and_spared() {
    let class = probe_class("ThreadClassProbeB");
    let desc = class.desc.addr();
    let task_copy = SentClass(class.deep_clone());
    let sent = std::thread::spawn(move || {
        let task_copy = task_copy;
        let copy = Rc::new(task_copy.0);
        register_task_classes(std::iter::once(&Value::Class(crate::interpreter::PtRef::new(copy.clone()))));
        let inst = InstRef::new(InstanceData::new_empty(copy.clone(), 0));
        assert!(inst.mark_shared());
        assert!(Rc::ptr_eq(inst.borrow().class(), &copy), "the task uses the class it registered");
        Sent(inst)
    })
    .join()
    .expect("the task thread must not panic");
    let here = sent.0.borrow().class().clone();
    assert_eq!(here.desc.addr(), desc);
}

/// 共有中のインスタンスを捨てると、プレフィックスのクラスの参照は、クラスの持ち主のスレッドだけが返す（open_bugs.md の #41）。ほかのスレッドは
/// 参照カウントに触らない。
#[test]
fn only_the_owner_thread_returns_the_class_of_a_shared_instance() {
    let class = probe_class("ThreadClassProbeC");
    let plain = InstRef::new(InstanceData::new_empty(class.clone(), 0));
    assert_eq!(Rc::strong_count(&class), 2);
    drop(plain);
    assert_eq!(Rc::strong_count(&class), 1);
    let shared = InstRef::new(InstanceData::new_empty(class.clone(), 0));
    assert!(shared.mark_shared());
    // プレフィックスの 1 つ・このスレッドの表の 1 つ・`class`
    assert_eq!(Rc::strong_count(&class), 3);
    drop(shared);
    assert_eq!(Rc::strong_count(&class), 2);
    // ほかのスレッドが最後の参照を捨てる
    let shared = InstRef::new(InstanceData::new_empty(class.clone(), 0));
    assert!(shared.mark_shared());
    let sent = Sent(shared);
    std::thread::spawn(move || drop(sent)).join().expect("the other thread must not panic");
    assert_eq!(Rc::strong_count(&class), 3);
}
