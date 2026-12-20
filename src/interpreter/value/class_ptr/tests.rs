// value/class_ptr.rs のテスト（object_memory_plan.md 2-1）。
use super::*;

/// 利用者のクラスは定義ごとに別のクラス（同じ名前でも）。コピーは同じクラス。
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

/// 型記述子は 64 バイト境界で、IC の鍵はポインタを 64 で割ったもの（0 にならない）。ポインタから型記述子に戻せる。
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

/// `class` の定義で作る型記述子は、インスタンスのレイアウト（`instance_shape`）とスロットのレイアウトを持つ（object_memory_plan.md 3-19 の ⅰ）。
/// 名前だけの型記述子はレイアウトを持たない。型記述子は 88 バイトの C のレイアウトで 64 バイト境界（大きさは 128・DLL も同じレイアウトを出す・3-20 の ⅳ で先祖の
/// 並びと組み込みの番号を足した）。
#[test]
fn class_descriptors_carry_the_instance_shape() {
    use crate::ast::ListElemKind;
    use std::rc::Rc;
    assert_eq!((std::mem::size_of::<ClassDesc>(), std::mem::align_of::<ClassDesc>()), (128, 64));
    assert_eq!(std::mem::offset_of!(ClassDesc, builtin_index), 80);
    let slots = vec![
        super::super::SlotDesc { kind: super::super::SlotKind::F64, word: 0, elem: ListElemKind::Val },
        super::super::SlotDesc { kind: super::super::SlotKind::Val, word: 1, elem: ListElemKind::Val },
    ];
    let cv = super::super::ClassValue {
        field_count: 2,
        slot_descs: Rc::from(slots.clone()),
        ..super::super::ClassValue::synthetic("P", ClassPtr::placeholder())
    };
    let p = ClassPtr::new_class("P", &cv, &[]);
    let d = p.desc();
    let shape = super::super::instance_shape(&cv);
    assert_eq!(d.name(), "P");
    assert_eq!(d.flags, DESC_LAYOUT | DESC_NO_DEFAULTS);
    assert_eq!(
        (d.inst_flags as u32, d.words as usize, d.slots as usize, d.ext as usize),
        (shape.inst_flags, shape.words, shape.slots, shape.ext)
    );
    assert_eq!((shape.words, shape.slots), (3 + 3, 2));
    // SAFETY: `new_class` が `slots` 個のスロットのレイアウトを置いた（解放しない）
    let got = unsafe { std::slice::from_raw_parts(d.slot_descs, d.slots as usize) };
    assert_eq!(got, &slots[..]);
    assert_ne!(p, ClassPtr::new_class("P", &cv, &[]), "every definition gets its own descriptor");
    let named = ClassPtr::new_user("Q").desc();
    assert_eq!((named.flags, named.words, named.slot_descs.is_null()), (0, 0, true));
    assert_eq!(ClassPtr::builtin("KeyError#class_ptr_shape").desc().flags, DESC_BUILTIN);
}

/// DLL のクラスの型記述子を `class` の定義に使う条件（object_memory_plan.md 3-19 の ⅲ）: 名前・フラグ・レイアウト・スロットのレイアウトが、定義が作る型記述子と
/// 全部同じで（[`ClassDesc::agrees_with`]）、まだどの定義も使っていないこと。読み込み中のモジュールの大域の番号が違えば引かない。
#[test]
fn a_dll_descriptor_is_adopted_once_and_only_when_it_agrees() {
    use crate::ast::ListElemKind;
    use std::rc::Rc;
    let slots = vec![
        super::super::SlotDesc { kind: super::super::SlotKind::F64, word: 0, elem: ListElemKind::Val },
        super::super::SlotDesc { kind: super::super::SlotKind::Val, word: 1, elem: ListElemKind::Val },
    ];
    let cv = super::super::ClassValue {
        field_count: 2,
        slot_descs: Rc::from(slots),
        ..super::super::ClassValue::synthetic("Adopt", ClassPtr::placeholder())
    };
    // DLL の型記述子の代わり（同じレイアウトの型記述子・解放しない）
    let good = ClassPtr::new_class("Adopt", &cv, &[]);
    assert!(good.desc().agrees_with("Adopt", &cv, &[]));
    assert!(!good.desc().agrees_with("Other", &cv, &[]), "the name must agree");
    let mut wrong_words = ClassDesc { ..*good.desc() };
    wrong_words.words += 1;
    assert!(!wrong_words.agrees_with("Adopt", &cv, &[]), "the shape must agree");
    let no_slots = ClassDesc { slot_descs: std::ptr::null(), ..*good.desc() };
    assert!(!no_slots.agrees_with("Adopt", &cv, &[]), "the slot list must agree");
    let bad: &'static ClassDesc = Box::leak(Box::new(wrong_words));

    let descs: HashMap<String, usize> = [("Adopt".to_string(), good.addr()), ("Bad".to_string(), bad as *const ClassDesc as usize)].into();
    let (first, second, other_globals, bad_one) = with_module_descs(7, descs, || {
        (
            module_desc_for(7, "Adopt", &cv, &[]),
            module_desc_for(7, "Adopt", &cv, &[]),
            module_desc_for(8, "Adopt", &cv, &[]),
            module_desc_for(7, "Bad", &cv, &[]),
        )
    });
    assert_eq!(first, Some(good));
    assert_eq!(second, None, "a descriptor serves one definition");
    assert_eq!(other_globals, None);
    assert_eq!(bad_one, None);
    assert_eq!(module_desc_for(7, "Adopt", &cv, &[]), None, "nothing is looked up after the module body");
}
