use super::*;
use crate::interpreter::tests::run_interp;
use crate::interpreter::value::{ClassValue, FnValue, Value};

/// 共有中の値をほかのスレッドへ渡すための包み（中身は共有中のフラグを持つので、参照カウントは原子的に増減する）。
struct Sent<T>(T);
// SAFETY: テストの中で、共有中のフラグを立てた値だけを包む
unsafe impl<T> Send for Sent<T> {}

/// プログラムの大域の関数の値。
fn function_named(src: &str, name: &str) -> PtRef<FnValue> {
    match run_interp(src).get_val(name) {
        Some(Value::Function(f)) => f,
        other => panic!("expected the function {name}, got {other:?}"),
    }
}

/// 共有していない値は持ち主の値をそのまま使い、ほかに持ち主がいなければ書ける。
#[test]
fn an_unshared_reference_uses_the_owner() {
    let mut f = function_named("fn inc(let x: int) -> int:\n    return x + 1\n", "inc");
    let owner = Rc::as_ptr(f.rc()) as usize;
    assert_eq!(f.addr(), owner);
    assert!(f.shared_key().is_none());
    // ほかに参照があれば書けない・複製した参照も同じ値
    let g = f.clone();
    assert!(PtRef::get_mut(&mut f).is_none());
    assert!(PtRef::ptr_eq(&f, &g));
}

/// 共有中の関数は、フラグを立てたスレッドでは持ち主の値を、ほかのスレッドでは同じ中身の自分のコピーを使う（何度引いても同じコピー）。
/// 同一性（ポインタ・等値）はスレッドによらず持ち主の値。
#[test]
fn another_thread_calls_its_own_copy_of_a_function() {
    let f = function_named("fn inc(let x: int) -> int:\n    return x + 1\n", "inc");
    let owner = Rc::as_ptr(f.rc()) as usize;
    f.mark_shared();
    let key = f.shared_key().expect("marked");
    assert!(by_key::has_spare(key), "a spare is kept for other threads");
    assert_eq!(Rc::as_ptr(f.rc()) as usize, owner, "the marking thread keeps the owner");
    let sent = Sent(f.clone());
    let (name, copy_addr, same_twice, addr) = std::thread::spawn(move || {
        let sent = sent;
        let first = Rc::as_ptr(sent.0.rc()) as usize;
        let second = Rc::as_ptr(sent.0.rc()) as usize;
        (sent.0.name.clone(), first, first == second, sent.0.addr())
    })
    .join()
    .expect("the other thread must not panic");
    assert_eq!(name, "inc");
    assert_ne!(copy_addr, owner, "the other thread does not touch the owner");
    assert!(same_twice);
    assert_eq!(addr, owner, "identity is the owner's address on every thread");
}

/// 共有中の関数の最後の参照を捨てると（ほかのスレッドでも）、予備を捨てる。
#[test]
fn dropping_a_shared_function_drops_its_spare() {
    let f = function_named("fn dbl(let x: int) -> int:\n    return x * 2\n", "dbl");
    // 大域の表の参照を離して、この参照だけにする
    let alone = PtRef::new(Rc::new(crate::interpreter::value::copy_fn_value(f.rc(), false, Value::deep_clone)));
    drop(f);
    alone.mark_shared();
    let key = alone.shared_key().expect("marked");
    assert!(by_key::has_spare(key));
    let sent = Sent(alone);
    std::thread::spawn(move || {
        let sent = sent;
        assert_eq!(sent.0.name, "dbl");
        drop(sent);
    })
    .join()
    .expect("the other thread must not panic");
    assert!(!by_key::has_spare(key), "the last reference dropped the spare");
}

/// 共有中のクラスの値は、ほかのスレッドでは型記述子で引くコピー（共有中のインスタンスのクラスと同じ表）を使う。
#[test]
fn another_thread_uses_its_own_copy_of_a_class() {
    let c = match run_interp("class P:\n    let n: int\n").get_val("P") {
        Some(Value::Class(c)) => c,
        other => panic!("expected the class P, got {other:?}"),
    };
    let owner: &Rc<ClassValue> = c.rc();
    let (owner_addr, desc) = (Rc::as_ptr(owner) as usize, owner.desc.addr());
    c.mark_shared();
    let sent = Sent(c.clone());
    let (copy_addr, copy_desc) = std::thread::spawn(move || {
        let sent = sent;
        (Rc::as_ptr(sent.0.rc()) as usize, sent.0.desc.addr())
    })
    .join()
    .expect("the other thread must not panic");
    assert_ne!(copy_addr, owner_addr);
    assert_eq!(copy_desc, desc, "the copy is the same class");
}
