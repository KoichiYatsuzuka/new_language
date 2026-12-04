// value/class_ptr.rs のテスト（object_memory_plan.md 2-1）。
use super::*;

/// 利用者のクラスは定義ごとに別のクラス（同じ名前でも）。写しは同じクラス。
#[test]
fn user_classes_are_distinct_and_copies_are_equal() {
    let a = ClassPtr::new_user("Vec3");
    let b = ClassPtr::new_user("Vec3");
    let a2 = a;
    assert_eq!(a, a2);
    assert_ne!(a, b);
    assert_ne!(a.addr(), b.addr());
    assert!(!a.is_builtin());
    assert!(format!("{a:?}").starts_with("ClassPtr(Vec3 @ "), "{a:?}");
}

/// 組み込みのクラスは鍵ごとに 1 つ（スレッドをまたいでも同じ）。
#[test]
fn builtin_classes_are_one_per_key() {
    let here = ClassPtr::builtin("ValueError#class_ptr_test");
    let there = std::thread::spawn(|| ClassPtr::builtin("ValueError#class_ptr_test").addr()).join().unwrap();
    assert_eq!(here.addr(), there);
    assert!(here.is_builtin());
    assert_ne!(here, ClassPtr::builtin("TypeError#class_ptr_test"));
}

/// 記述は 64 バイト境界で、IC の鍵は番地を 64 で割ったもの（0 にならない）。番地から記述に戻せる。
#[test]
fn ic_key_and_addr_round_trip() {
    let a = ClassPtr::new_user("K");
    assert_eq!(a.addr() % 64, 0);
    assert_eq!(a.ic_key(), (a.addr() >> 6) as u64);
    assert_ne!(a.ic_key(), 0);
    // 詰められた鍵は照合で当たり、詰められない鍵（KEY_BITS bit に収まらない）は詰めず、照合でも当たらない
    let packed = crate::ast::AttrCache::pack(a.ic_key(), 5, 0).expect("a real descriptor fits");
    assert_eq!(crate::ast::AttrCache::probe(packed, a.ic_key()), Some((5, 0)));
    let huge = 1u64 << crate::ast::AttrCache::KEY_BITS;
    assert_eq!(crate::ast::AttrCache::pack(huge, 5, 0), None);
    assert_eq!(crate::ast::AttrCache::probe(packed, huge | a.ic_key()), None);
    // SAFETY: `addr` が返した値
    assert_eq!(unsafe { ClassPtr::from_addr(a.addr()) }, Some(a));
    // SAFETY: 0 は `None`
    assert_eq!(unsafe { ClassPtr::from_addr(0) }, None);
}
