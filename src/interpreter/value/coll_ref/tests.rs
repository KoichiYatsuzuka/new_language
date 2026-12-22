use super::*;
use crate::interpreter::Value;

/// 複製は参照を 1 つ増やすだけで、同じ `list` を指す（同一性・参照カウント・書いた内容が見える）。
#[test]
fn list_clone_shares_the_items() {
    let a = ListRef::new(vec![Value::Int(1)]);
    assert_eq!(a.strong_count(), 1);
    let b = a.clone();
    assert_eq!(a.strong_count(), 2);
    assert!(ListRef::ptr_eq(&a, &b));
    assert_eq!(a.addr(), b.addr());
    b.borrow_mut().push(Value::Int(2));
    assert_eq!(a.borrow().len(), 2);
    drop(b);
    assert_eq!(a.strong_count(), 1);
    assert!(!ListRef::ptr_eq(&a, &ListRef::new(vec![Value::Int(1), Value::Int(2)])));
}

/// `dict` も同じ（中身が同じでも別に作ったオブジェクトは別）。
#[test]
fn dict_clone_shares_the_entries() {
    let a = DictRef::new(DictData::new("str".to_string(), "int".to_string()));
    let b = a.clone();
    assert!(DictRef::ptr_eq(&a, &b));
    assert_eq!(a.strong_count(), 2);
    let c = DictRef::new(DictData::new("str".to_string(), "int".to_string()));
    assert!(!DictRef::ptr_eq(&a, &c));
    assert_ne!(a.addr(), c.addr());
}

/// 借用の規則は `RefCell` と同じ。`replace` は前の中身を返す。
#[test]
fn borrows_and_replace_follow_refcell_rules() {
    let a = ListRef::new(vec![Value::Int(1)]);
    {
        let _r1 = a.borrow();
        assert!(a.try_borrow().is_ok());
        assert!(a.try_borrow_mut().is_err());
    }
    {
        let _w = a.borrow_mut();
        assert!(a.try_borrow().is_err());
        // SAFETY: 書くために借りている間なので Err が返るだけ（参照は作られない）
        assert!(unsafe { a.try_borrow_unguarded() }.is_err());
    }
    let old = a.replace(ListData::from(vec![Value::Int(5), Value::Int(6)]));
    assert_eq!(old.len(), 1);
    assert_eq!(a.borrow().len(), 2);
}

/// ブロックの頭は 16 バイト（管理用の 8 バイト・型記述子）で、バイト 8〜15 は組み込みの型記述子（D-5・D-13・2-4 の ② ⅳ）。
#[test]
fn coll_block_head_is_the_word_and_the_type_descriptor() {
    let a = ListRef::new(vec![]);
    let d = DictRef::new(DictData::new("Any".to_string(), "Any".to_string()));
    assert_eq!(a.desc_addr(), crate::interpreter::ClassPtr::builtin("list").addr());
    assert_eq!(d.desc_addr(), crate::interpreter::ClassPtr::builtin("dict").addr());
    assert_eq!(a.data_ptr() as usize - a.addr(), 16, "the items start at word 2");
    assert_eq!(std::mem::size_of::<CollBlock<ListData>>(), 48, "an empty list is one 48-byte allocation");
}

/// 最後の参照を捨てると中身を捨てる（要素の参照カウントが減る）。
#[test]
fn dropping_the_last_reference_drops_the_items() {
    let inner = ListRef::new(vec![Value::Int(1)]);
    let outer = ListRef::new(vec![Value::List(inner.clone())]);
    assert_eq!(inner.strong_count(), 2);
    let outer2 = outer.clone();
    drop(outer);
    assert_eq!(inner.strong_count(), 2, "one reference to the outer list is left");
    drop(outer2);
    assert_eq!(inner.strong_count(), 1);
}

/// 包んでも大きさは `Rc` と同じ（`Value` の大きさ 32 バイトを保つ）。
#[test]
fn coll_refs_have_the_size_of_a_pointer() {
    assert_eq!(std::mem::size_of::<ListRef>(), std::mem::size_of::<usize>());
    assert_eq!(std::mem::size_of::<DictRef>(), std::mem::size_of::<usize>());
    assert_eq!(std::mem::size_of::<Option<ListRef>>(), std::mem::size_of::<usize>());
}

/// 共有中のフラグ（object_memory_plan.md 2-7）: `Value::mark_shared` は list・dict・文字列の入れ子をたどってフラグを立てる。
#[test]
fn mark_shared_reaches_nested_values() {
    use crate::shared_text::SharedText;
    let s = SharedText::from("leaf");
    let inner = ListRef::new(vec![Value::Str(s.clone())]);
    let mut d = DictData::new("str".to_string(), "list".to_string());
    let key = SharedText::from("k");
    d.push_prehashed(7, Value::Str(key.clone()), Value::List(inner.clone()));
    let dict = DictRef::new(d);
    let outer = ListRef::new(vec![Value::Int(1), Value::Dict(dict.clone())]);
    assert!(!outer.is_shared() && !inner.is_shared() && !SharedText::is_shared(&s));
    Value::List(outer.clone()).mark_shared();
    assert!(outer.is_shared());
    assert!(dict.is_shared());
    assert!(inner.is_shared());
    assert!(SharedText::is_shared(&s));
    assert!(SharedText::is_shared(&key));
}

/// 共有中の容器へ入れた値にもフラグが立つ: 格納のメソッド（`push` / `set`）は入れる値に、ほかの書き方（`&mut` で触った）は借用を
/// 返すときの走査で。
#[test]
fn values_stored_into_a_shared_list_are_marked() {
    let shared = ListRef::new(vec![Value::Int(0)]);
    Value::List(shared.clone()).mark_shared();
    let pushed = ListRef::new(vec![]);
    shared.borrow_mut().push(Value::List(pushed.clone()));
    assert!(pushed.is_shared(), "push marks the value");
    let set = ListRef::new(vec![]);
    shared.borrow_mut().set(0, Value::List(set.clone()));
    assert!(set.is_shared(), "set marks the value");
    let extended = ListRef::new(vec![]);
    {
        let mut g = shared.borrow_mut();
        let data: &mut ListData = &mut g;
        data.extend([Value::List(extended.clone())]);
        assert!(!extended.is_shared(), "marked when the borrow ends");
    }
    assert!(extended.is_shared(), "the write borrow scanned the shared list");
    // 共有していない list へ入れた値には立たない
    let plain = ListRef::new(vec![]);
    let other = ListRef::new(vec![]);
    plain.borrow_mut().push(Value::List(other.clone()));
    assert!(!plain.is_shared() && !other.is_shared());
}

/// 書くために借りている間に共有中になった容器は、借用を返すときに中をたどる（フラグを立てた側は借りられない）。
#[test]
fn a_list_marked_while_written_is_scanned_when_released() {
    let elem = ListRef::new(vec![]);
    let list = ListRef::new(vec![Value::List(elem.clone())]);
    let g = list.borrow_mut();
    Value::List(list.clone()).mark_shared();
    assert!(list.is_shared());
    assert!(!elem.is_shared(), "cannot read the contents while they are written");
    drop(g);
    assert!(elem.is_shared());
    assert_eq!(list.word() & (mgmt::WRITE | mgmt::READ_MASK), 0);
}

/// 共有中の list の借用がほかのスレッドの借用とぶつかったら、返るのを待つ（open_bugs.md の #9・2026-12-23）。以前は書いている間の読み・
/// 読んでいる間の書きがパニックした。書きは 1 つずつ行われる（足した数が合う）。
#[test]
fn a_shared_list_waits_for_the_other_threads_borrow() {
    let list = ListRef::new(vec![Value::Int(0)]);
    Value::List(list.clone()).mark_shared();
    struct SendPtr(*const ListRef);
    // SAFETY: 共有中の list の借用は原子的に数える（このテストが確かめること）。`list` は join まで生きている
    unsafe impl Send for SendPtr {}
    let handles: Vec<_> = (0..4)
        .map(|k| {
            let p = SendPtr(&list);
            std::thread::spawn(move || {
                let p = p;
                // SAFETY: 上と同じ
                let list = unsafe { &*p.0 };
                for _ in 0..20_000 {
                    if k < 2 {
                        let mut g = list.borrow_mut();
                        let n = match g.get(0).as_deref() {
                            Some(Value::Int(n)) => *n,
                            _ => panic!("an int"),
                        };
                        g.set(0, Value::Int(n + 1));
                    } else {
                        assert_eq!(list.borrow().len(), 1);
                        // SAFETY: 長さは変わらない（どのスレッドも要素を置き換えるだけ）
                        assert_eq!(unsafe { list.try_borrow_unguarded() }.unwrap().len(), 1);
                    }
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert!(matches!(list.borrow().get(0).as_deref(), Some(Value::Int(40_000))), "{list:?}");
    assert_eq!(list.word() & (mgmt::WRITE | mgmt::READ_MASK), 0);
}

/// このスレッド自身が借りているときは、共有中でもいつまでも待たない（上限を過ぎたら `Err`）。`try_borrow_now` は待たない。
#[test]
fn a_shared_list_does_not_wait_forever_for_its_own_borrow() {
    let list = ListRef::new(vec![Value::Int(1)]);
    Value::List(list.clone()).mark_shared();
    let g = list.borrow_mut();
    let start = std::time::Instant::now();
    assert!(list.try_borrow_now().is_err());
    assert!(start.elapsed() < std::time::Duration::from_millis(500), "no wait");
    assert!(list.try_borrow().is_err());
    drop(g);
    let _r = list.borrow();
    assert!(list.try_borrow_mut().is_err());
}

/// フラグを立てた list は 2 つのスレッドから同時に複製・解放・読む借用をしても数と借用のフラグが合う。
#[test]
fn a_shared_list_counts_atomically_across_threads() {
    let list = ListRef::new(vec![Value::Int(1)]);
    Value::List(list.clone()).mark_shared();
    struct SendPtr(*const ListRef);
    // SAFETY: フラグを立てた list の参照カウント・借用は原子的に数える（このテストが確かめること）。`list` は join まで生きている
    unsafe impl Send for SendPtr {}
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let p = SendPtr(&list);
            std::thread::spawn(move || {
                let p = p;
                // SAFETY: 上と同じ
                let list = unsafe { &*p.0 };
                for _ in 0..100_000 {
                    let c = list.clone();
                    assert_eq!(c.borrow().len(), 1);
                    // 書く借用は、ほかのスレッドの読み書きが終わるのを待つ（open_bugs.md #9）
                    drop(c.borrow_mut());
                    drop(c);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(list.strong_count(), 1);
    assert_eq!(list.word() & (mgmt::WRITE | mgmt::READ_MASK), 0);
}