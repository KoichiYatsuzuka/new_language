use super::*;
use crate::interpreter::Value;

/// 複製は参照を 1 つ増やすだけで、同じ `list` を指す（同一性・参照の数・書いた内容が見える）。
#[test]
fn list_clone_shares_the_items() {
    let a = ListRef::new(vec![Value::Int(1)]);
    assert_eq!((a.strong_count(), a.weak_count()), (1, 0));
    let b = a.clone();
    assert_eq!(a.strong_count(), 2);
    assert!(ListRef::ptr_eq(&a, &b));
    assert_eq!(a.addr(), b.addr());
    b.borrow_mut().push(Value::Int(2)).unwrap();
    assert_eq!(a.borrow().len(), 2);
    drop(b);
    assert_eq!(a.strong_count(), 1);
    assert!(!ListRef::ptr_eq(&a, &ListRef::new(vec![Value::Int(1), Value::Int(2)])));
}

/// `dict` も同じ（中身が同じでも別に作った物は別）。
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

/// 包んでも大きさは `Rc` と同じ（`Value` の大きさ 32 バイトを保つ）。
#[test]
fn coll_refs_have_the_size_of_a_pointer() {
    assert_eq!(std::mem::size_of::<ListRef>(), std::mem::size_of::<usize>());
    assert_eq!(std::mem::size_of::<DictRef>(), std::mem::size_of::<usize>());
    assert_eq!(std::mem::size_of::<Option<ListRef>>(), std::mem::size_of::<usize>());
}
