use super::*;
use crate::interpreter::tests::run_interp;
use crate::interpreter::value::ShRc;

/// 共有中の値をほかのスレッドへ渡すための包み（中身は共有中のフラグを持つので、参照カウントは原子的に増減する）。
struct Sent<T>(T);
// SAFETY: テストの中で、共有中のフラグを立てた値だけを包む
unsafe impl<T> Send for Sent<T> {}

/// プログラムの大域の値。
fn global(src: &str, name: &str) -> Value {
    run_interp(src).get_val(name).unwrap_or_else(|| panic!("{name} must exist"))
}

/// 共有していないジェネレータはどのスレッドの持ち物でもない。フラグを立てると、立てたスレッドが持ち主になり、ほかのスレッドが
/// 使うとエラー（中身を借りずに判定する）。最後の参照をほかのスレッドで捨てるときは中身を捨てない。
#[test]
fn marking_a_generator_makes_this_thread_its_owner() {
    let g: GenRef = SharedColl::from_data(GeneratorState::materialized(vec![Value::Int(1), Value::Int(2)]));
    assert!(check_owner(&g, "generator").is_ok());
    assert_eq!(g.borrow().owner, 0, "an unshared generator has no owner");
    mark_owned(&g);
    assert_eq!(g.borrow().owner, thread_token());
    assert!(check_owner(&g, "generator").is_ok(), "the marking thread may use it");
    let sent = Sent(g.clone());
    let (err, may_drop, ready) = std::thread::spawn(move || {
        let sent = sent;
        let err = check_owner(&sent.0, "generator").expect_err("another thread must not use it");
        let may_drop = sent.0.borrow().may_drop_here();
        let took = sent.0.borrow_mut().take_ready().is_some();
        (err, may_drop, took)
    })
    .join()
    .expect("the other thread must not panic");
    assert!(err.contains("RuntimeError: this generator belongs to the thread"), "{err}");
    assert!(!may_drop, "another thread keeps the contents of the last reference");
    assert!(!ready, "another thread takes no ready value");
    assert!(g.borrow().may_drop_here());
    // 持ち主のスレッドでは今までどおり進む
    assert!(matches!(g.borrow_mut().take_ready(), Some(Value::Int(1))));
}

/// ファイル・`AsyncManager`・`Signal`・`EventLoop` も、フラグを立てたスレッドの外では使えない（`ensure_attached`）。
#[test]
fn thread_bound_values_in_a_shared_value_stay_with_their_owner() {
    use crate::interpreter::async_mgr::ensure_attached;
    let interp = run_interp("let s = Signal[int]()\nmut mng = AsyncManager(num_thread=1)\n");
    let values: Vec<Value> = ["s", "mng", "EventLoop"]
        .iter()
        .map(|n| interp.get_val(n).unwrap_or_else(|| panic!("{n} must exist")))
        .collect();
    let list = Value::List(crate::interpreter::ListRef::new(values.clone()));
    list.mark_shared();
    for v in &values {
        assert!(ensure_attached(v).is_ok(), "the marking thread may use it");
    }
    let sent = Sent(values);
    let errors = std::thread::spawn(move || {
        let sent = sent;
        sent.0.iter().map(|v| ensure_attached(v).expect_err("another thread must not use it")).collect::<Vec<_>>()
    })
    .join()
    .expect("the other thread must not panic");
    for (err, kind) in errors.iter().zip(["Signal", "AsyncManager", "EventLoop"]) {
        assert!(err.contains(&format!("this {kind} belongs to the thread")), "{err}");
    }
}

/// 名前空間にフラグを立てるとメンバーにも立つ。ほかのスレッドでも読める（コピー・捨てるが原子的）。
#[test]
fn a_shared_namespace_marks_its_members() {
    let mut members = std::collections::HashMap::new();
    members.insert("xs".to_string(), Value::List(crate::interpreter::ListRef::new(vec![Value::Int(7)])));
    let ns = Value::Namespace(ShRc::new(NamespaceData { id: Default::default(), name: "m".into(), members, live: None }));
    ns.mark_shared();
    let Value::Namespace(n) = &ns else { unreachable!() };
    assert!(n.is_shared());
    match n.members.get("xs") {
        Some(Value::List(l)) => assert!(l.is_shared(), "a member list must be marked"),
        other => panic!("unexpected member {other:?}"),
    }
    let sent = Sent(ns.clone());
    let read = std::thread::spawn(move || {
        let sent = sent;
        let Value::Namespace(n) = &sent.0 else { unreachable!() };
        match n.members.get("xs") {
            Some(Value::List(l)) => l.borrow().len(),
            _ => 0,
        }
    })
    .join()
    .expect("the other thread must not panic");
    assert_eq!(read, 1);
}

/// 名前空間の番号は作るたびと写すたびに新しい（覚えの鍵が別の名前空間に当たらない）。
#[test]
fn every_namespace_gets_its_own_id() {
    let a = NamespaceData { id: Default::default(), name: "m".into(), members: Default::default(), live: None };
    let b = a.clone();
    let c = NamespaceData { id: Default::default(), name: "m".into(), members: Default::default(), live: None };
    assert_ne!(a.id.get(), b.id.get());
    assert_ne!(a.id.get(), c.id.get());
    assert_ne!(b.id.get(), c.id.get());
}

/// `FrozenList` のレイアウト記述子にフラグを立てると、再構成用のクラスも共有中になる（ほかのスレッドはコピーのクラスを使う）。
#[test]
fn a_shared_frozen_list_marks_its_layout_class() {
    let items = match global("class P:\n    let x: int\n    let y: float\nlet ps = [P(1, 2.0), P(3, 4.0)]\n", "ps") {
        Value::List(l) => l.borrow().to_vec(),
        other => panic!("expected a list, got {other:?}"),
    };
    let v = crate::interpreter::Interpreter::try_flat_freeze(&items).expect("a flat list of P");
    let Value::FrozenList { state, layout } = &v else { panic!("expected a FrozenList, got {v:?}") };
    let owner_class = std::rc::Rc::as_ptr(layout.class.rc()) as usize;
    v.mark_shared();
    assert!(state.is_shared() && layout.is_shared());
    let sent = Sent(v.clone());
    let (len, class_addr, class_name) = std::thread::spawn(move || {
        let sent = sent;
        let Value::FrozenList { state, layout } = &sent.0 else { unreachable!() };
        let len = state.borrow().len;
        (len, std::rc::Rc::as_ptr(layout.class.rc()) as usize, layout.class.name.clone())
    })
    .join()
    .expect("the other thread must not panic");
    assert_eq!((len, class_name.as_str()), (2, "P"));
    assert_ne!(class_addr, owner_class, "another thread uses its own copy of the class");
}
