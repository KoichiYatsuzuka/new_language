use super::*;
use crate::interpreter::value::{ClassPtr, ClassValue, INST_IMMUTABLE};

/// テスト用の空のインスタンス（フィールドなしの合成クラス）。
fn empty_instance() -> InstRef {
    let class = Rc::new(ClassValue::synthetic("Probe", ClassPtr::new_user("Probe")));
    InstRef::new(InstanceData::new_empty(class, 0))
}

/// 複製は参照を 1 つ増やすだけで、同じインスタンスを指す（同一性・参照の数・書いた内容が見える）。
#[test]
fn clone_shares_the_instance() {
    let a = empty_instance();
    assert_eq!(a.strong_count(), 1);
    assert_eq!(a.weak_count(), 0);
    let b = a.clone();
    assert_eq!(a.strong_count(), 2);
    assert!(InstRef::ptr_eq(&a, &b));
    assert_eq!(a.addr(), b.addr());
    b.borrow_mut().flags_or(INST_IMMUTABLE);
    assert_ne!(a.borrow().flags() & INST_IMMUTABLE, 0);
    drop(b);
    assert_eq!(a.strong_count(), 1);
}

/// 別に作ったインスタンスは、中身が同じでも同じものではない。
#[test]
fn separate_instances_are_distinct() {
    let a = empty_instance();
    let b = empty_instance();
    assert!(!InstRef::ptr_eq(&a, &b));
    assert_ne!(a.addr(), b.addr());
}

/// 借用の規則は `RefCell` と同じ: 読んでいる間は書けない・書いている間は読めない・読みは重ねられる。
#[test]
fn borrows_follow_refcell_rules() {
    let a = empty_instance();
    {
        let _r1 = a.borrow();
        let _r2 = a.try_borrow().expect("two readers are allowed");
        assert!(a.try_borrow_mut().is_err());
    }
    {
        let _w = a.borrow_mut();
        assert!(a.try_borrow().is_err());
        assert!(a.try_borrow_mut().is_err());
        // SAFETY: 書くために借りている間なので Err が返るだけ（参照は作られない）
        assert!(unsafe { a.try_borrow_unguarded() }.is_err());
    }
    assert!(a.try_borrow_mut().is_ok());
}

/// 包んでも大きさは `Rc` と同じ（`Value` の大きさ 32 バイトを保つ・`size_tests.rs`）。
#[test]
fn inst_ref_has_the_size_of_a_pointer() {
    assert_eq!(std::mem::size_of::<InstRef>(), std::mem::size_of::<usize>());
    assert_eq!(std::mem::size_of::<Option<InstRef>>(), std::mem::size_of::<usize>());
}
