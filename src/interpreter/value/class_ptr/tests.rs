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

/// `class` の定義で作る記述は、インスタンスの並び（`instance_shape`）と欄の並びを持つ（object_memory_plan.md 3-19 の ⅰ）。
/// 名前だけの記述は並びを持たない。記述は 64 バイト（C の並び・後の段で DLL も同じ並びを出す）。
#[test]
fn class_descriptors_carry_the_instance_shape() {
    use crate::ast::ListElemKind;
    use std::rc::Rc;
    assert_eq!((std::mem::size_of::<ClassDesc>(), std::mem::align_of::<ClassDesc>()), (64, 64));
    let slots = vec![
        super::super::SlotDesc { kind: super::super::SlotKind::F64, word: 0, elem: ListElemKind::Val },
        super::super::SlotDesc { kind: super::super::SlotKind::Val, word: 1, elem: ListElemKind::Val },
    ];
    let cv = super::super::ClassValue {
        field_count: 2,
        slot_descs: Rc::from(slots.clone()),
        ..super::super::ClassValue::synthetic("P", ClassPtr::placeholder())
    };
    let p = ClassPtr::new_class("P", &cv);
    let d = p.desc();
    let shape = super::super::instance_shape(&cv);
    assert_eq!(d.name(), "P");
    assert_eq!(d.flags, DESC_LAYOUT | DESC_NO_DEFAULTS);
    assert_eq!(
        (d.inst_flags as u32, d.words as usize, d.slots as usize, d.ext as usize),
        (shape.inst_flags, shape.words, shape.slots, shape.ext)
    );
    assert_eq!((shape.words, shape.slots), (3 + 3, 2));
    // SAFETY: `new_class` が `slots` 個の欄の並びを置いた（解放しない）
    let got = unsafe { std::slice::from_raw_parts(d.slot_descs, d.slots as usize) };
    assert_eq!(got, &slots[..]);
    assert_ne!(p, ClassPtr::new_class("P", &cv), "every definition gets its own descriptor");
    let named = ClassPtr::new_user("Q").desc();
    assert_eq!((named.flags, named.words, named.slot_descs.is_null()), (0, 0, true));
    assert_eq!(ClassPtr::builtin("KeyError#class_ptr_shape").desc().flags, DESC_BUILTIN);
}
