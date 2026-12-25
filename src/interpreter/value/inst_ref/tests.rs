use super::*;
use crate::interpreter::value::{block, ClassPtr, ClassValue, Value, INST_IMMUTABLE};
use std::rc::Rc;

/// テスト用の空のインスタンス（フィールドなしの合成クラス）。
fn empty_instance() -> InstRef {
    let class = Rc::new(ClassValue::synthetic("Probe", ClassPtr::new_user("Probe")));
    InstRef::new(InstanceData::new_empty(class, 0))
}

/// 複製は参照を 1 つ増やすだけで、同じインスタンスを指す（同一性・参照カウント・書いた内容が見える）。
#[test]
fn clone_shares_the_instance() {
    let a = empty_instance();
    assert_eq!(a.strong_count(), 1);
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

/// 参照カウントと借用はブロックのバイト 0〜7（D-1）にあり、借用を返すとバイト 0〜7 は参照カウントだけに戻る。生成コードが読むバイト 8〜15（クラスの型記述子）・
/// バイト 16〜23（flags）は借用で変わらない。
#[test]
fn the_management_word_holds_the_count_and_the_borrows() {
    let a = empty_instance();
    let word0 = || unsafe { a.block_ptr().read() };
    assert_eq!(word0(), 1);
    let b = a.clone();
    assert_eq!(word0(), 2);
    {
        let _r1 = a.borrow();
        let _r2 = b.borrow();
        assert_eq!(word0(), 2 | (2 * mgmt::READ1));
    }
    {
        let _w = a.borrow_mut();
        assert_eq!(word0(), 2 | mgmt::WRITE);
    }
    assert_eq!(word0(), 2);
    let class_word = unsafe { a.block_ptr().add(block::CLASS_WORD).read() };
    assert_eq!(class_word, a.borrow().class_desc().addr() as u64);
    drop(b);
    assert_eq!(word0(), 1);
}

/// 最後の参照を捨てると、プレフィックスの中身（フィールドの値）も捨てる。
#[test]
fn the_last_reference_frees_the_fields() {
    let mut class = ClassValue::synthetic("Holder", ClassPtr::new_user("Holder"));
    class.field_index.insert("v".to_string(), 0);
    class.field_count = 1;
    class.field_mutability_vec = vec![true];
    class.field_tags = vec![crate::vm::op::TypeTag::Other];
    class.field_checks = vec![crate::interpreter::value::FieldCheck::None];
    let class = Rc::new(class);
    let inner = empty_instance();
    let holder = {
        let mut h = InstanceData::new_empty(class, 0);
        h.store_field(0, Value::Instance(inner.clone()), true);
        InstRef::new(h)
    };
    assert_eq!(inner.strong_count(), 2, "the field holds one reference");
    let h2 = holder.clone();
    drop(holder);
    assert_eq!(inner.strong_count(), 2, "the holder is still alive");
    drop(h2);
    assert_eq!(inner.strong_count(), 1, "freeing the holder dropped its field");
}

/// `Debug` は包む前（`Rc<RefCell<InstanceData>>`）と同じ形で、バイト 0〜7 は 0 と出す。
#[test]
fn debug_keeps_the_refcell_shape() {
    let a = empty_instance();
    let _b = a.clone();
    let text = format!("{a:?}");
    assert!(text.starts_with("RefCell { value: InstanceData { raw: [0, "), "{text}");
    let _w = a.borrow_mut();
    assert_eq!(format!("{a:?}"), "RefCell { value: <borrowed> }");
}

/// 包んでも大きさはポインタ 1 つ（`Value` の大きさ 32 バイトを保つ・`size_tests.rs`）。
#[test]
fn inst_ref_has_the_size_of_a_pointer() {
    assert_eq!(std::mem::size_of::<InstRef>(), std::mem::size_of::<usize>());
    assert_eq!(std::mem::size_of::<Option<InstRef>>(), std::mem::size_of::<usize>());
}

/// 共有中のフラグ（object_memory_plan.md 2-7）: フラグを立てたインスタンスは中のフィールドの値にもフラグが立ち、2 つのスレッドから同時に
/// 複製・解放・読む借用をしても数と借用のフラグが合う。共有中のインスタンスへ書いた値には、書く借用を返すときにフラグが立つ。
#[test]
fn a_shared_instance_counts_atomically_across_threads() {
    let mut class = ClassValue::synthetic("Holder", ClassPtr::new_user("Holder"));
    class.field_index.insert("v".to_string(), 0);
    class.field_count = 1;
    class.field_mutability_vec = vec![true];
    class.field_tags = vec![crate::vm::op::TypeTag::Other];
    class.field_checks = vec![crate::interpreter::value::FieldCheck::None];
    let class = Rc::new(class);
    let inner = empty_instance();
    let holder = {
        let mut h = InstanceData::new_empty(class, 0);
        h.store_field(0, Value::Instance(inner.clone()), true);
        InstRef::new(h)
    };
    Value::Instance(holder.clone()).mark_shared();
    assert!(holder.is_shared() && inner.is_shared());
    let later = empty_instance();
    holder.borrow_mut().store_field(0, Value::Instance(later.clone()), true);
    assert!(later.is_shared(), "a value written into a shared instance is marked");

    struct SendPtr(*const InstRef);
    // SAFETY: フラグを立てたインスタンスの参照カウント・借用は原子的に数える（このテストが確かめること）。join まで生きている
    unsafe impl Send for SendPtr {}
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let p = SendPtr(&later);
            std::thread::spawn(move || {
                let p = p;
                // SAFETY: 上と同じ
                let r = unsafe { &*p.0 };
                for _ in 0..100_000 {
                    let c = r.clone();
                    drop(c.borrow());
                    // 書く借用は、ほかのスレッドの読み書きが終わるのを待つ（open_bugs.md #9）
                    drop(c.borrow_mut());
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(later.strong_count(), 2, "this test and the holder's field");
    assert_eq!(mgmt::load(later.block_ptr()) & (mgmt::WRITE | mgmt::READ_MASK), 0);
}
/// プレフィックスのクラスが空のインスタンス（object_memory_plan.md 3-19 の ⅱ）: クラスは型記述子でこのスレッドの表から引き（作ったクラスと
/// 同じ `Rc`）、インスタンスはクラスの参照を持たない。スロットの読み書き・捨てるとき・共有中のフラグを立てるときも同じ経路で動く。
#[cfg(debug_assertions)]
#[test]
fn an_instance_without_its_class_finds_it_by_the_descriptor() {
    use crate::interpreter::value::{SlotDesc, SlotKind};
    let mut class = ClassValue::synthetic("Bare", ClassPtr::placeholder());
    class.field_index.insert("v".to_string(), 0);
    class.field_count = 1;
    class.field_mutability_vec = vec![true];
    class.field_tags = vec![crate::vm::op::TypeTag::Other];
    class.field_checks = vec![crate::interpreter::value::FieldCheck::None];
    class.slot_descs = Rc::from(vec![SlotDesc { kind: SlotKind::Val, word: 0, elem: crate::ast::ListElemKind::Val }]);
    class.desc = ClassPtr::new_class("Bare", &class, &[]);
    let class = Rc::new(class);
    let inner = empty_instance();
    empty_prefix_test::force(true);
    let holder = {
        let mut h = InstanceData::new_empty(class.clone(), 0);
        h.store_field(0, Value::Instance(inner.clone()), true);
        InstRef::new(h)
    };
    empty_prefix_test::force(false);
    assert_eq!(Rc::strong_count(&class), 2, "this test and the thread's table; the instance holds none");
    assert!(Rc::ptr_eq(holder.borrow().class(), &class));
    assert_eq!(holder.borrow().class_desc(), class.desc);
    assert!(matches!(holder.borrow().field_value(0), Some(Value::Instance(ref i)) if InstRef::ptr_eq(i, &inner)));
    Value::Instance(holder.clone()).mark_shared();
    assert!(holder.is_shared() && Rc::ptr_eq(holder.borrow().class(), &class));
    assert_eq!(inner.strong_count(), 2);
    drop(holder);
    assert_eq!(inner.strong_count(), 1, "freeing the instance dropped its field");
    assert_eq!(Rc::strong_count(&class), 2, "freeing it did not touch the class");
}

/// 型記述子だけで作ったインスタンス（object_memory_plan.md 3-19 の ⅳ・`ar_alloc_instance_desc`）は、`new_empty` と同じブロックで、可変のフラグは
/// 渡した bit になり、クラスは型記述子でこのスレッドの表から引ける（プレフィックスのクラスは空・クラスの参照カウントを増やさない）。
#[test]
fn an_instance_made_from_its_descriptor_is_the_empty_instance() {
    use crate::interpreter::value::{hold_thread_class, SlotDesc, SlotKind};
    let mut class = ClassValue::synthetic("FromDesc", ClassPtr::placeholder());
    for (i, name) in ["a", "b"].into_iter().enumerate() {
        class.field_index.insert(name.to_string(), i);
    }
    class.field_count = 2;
    class.field_mutability_vec = vec![false, true];
    class.field_tags = vec![crate::vm::op::TypeTag::Other; 2];
    class.field_checks = vec![crate::interpreter::value::FieldCheck::None; 2];
    class.slot_descs = Rc::from(vec![
        SlotDesc { kind: SlotKind::Val, word: 0, elem: crate::ast::ListElemKind::Val },
        SlotDesc { kind: SlotKind::Val, word: 1, elem: crate::ast::ListElemKind::Val },
    ]);
    class.desc = ClassPtr::new_class("FromDesc", &class, &[]);
    let class = Rc::new(class);
    assert!(hold_thread_class(&class));
    let made = InstRef::new(InstanceData::new_from_desc(class.desc, 0b10));
    let mut e = InstanceData::new_empty(class.clone(), 0);
    e.apply_mut_words(&[(u64::MAX, 0b10)]);
    let empty = InstRef::new(e);
    assert_eq!(Rc::strong_count(&class), 3, "this test, the thread's table and the empty instance; not the one from the descriptor");
    assert!(Rc::ptr_eq(made.borrow().class(), &class));
    assert_eq!(made.borrow().class_desc(), class.desc);
    let (m, e) = (made.borrow(), empty.borrow());
    assert_eq!((m.words(), m.ext_words()), (e.words(), e.ext_words()));
    // ブロックの先頭の 8 バイト（管理の 8 バイト・クラスの型記述子・flags と初期化のフラグ）と、プレフィックスの前の bit の 8 バイト（可変のフラグ・ext_word_ptr）が同じ。
    // ⚠ スロットの 8 バイト（バイト 24 から）は比べない: どちらも未初期化（初期化のフラグがクリアされている）で、中身は確保した領域の残り（以前は比べていて、
    //   単独では 0 どうしで通り、`cargo test` の全部では前のテストの残りで落ちた）
    let words = |d: &InstanceData| -> (Vec<u64>, Vec<u64>) {
        let ext = d.ext_words();
        let head = crate::interpreter::value::instance::block::HEAD_WORDS;
        assert!(d.words() >= head);
        // SAFETY: ブロックは 8 × `words()` バイト（先頭の 8 × `HEAD_WORDS` バイトは作るときに書く）、ビット列はプレフィックスの直前に 8 × `ext` バイト（`InstRef::alloc`）
        unsafe {
            let bits = (d as *const InstanceData as *const u64).sub(ext);
            ((0..head).map(|i| *d.block_ptr().add(i)).collect(), (0..ext).map(|i| *bits.add(i)).collect())
        }
    };
    assert_eq!(words(&m), words(&e));
    assert!(m.ext_words() > 0, "the class has fields, so the instance has the bits");
    assert!(m.field_value(0).is_none() && m.field_value(1).is_none(), "no field is initialised yet");
}

/// `prefix_layout::mut_word_offset` は、インタープリターがスロットへ最初に書くとき（`put_slot`）に書く可変のフラグの 8 バイトを指す（生成コードが
/// `__init__` の最初の書き込みで同じ 8 バイトを書く・object_memory_plan.md 3-24 の ⅷ）。
#[test]
fn the_mutability_word_offset_reaches_the_interpreters_bits() {
    use crate::interpreter::value::{prefix_layout, SlotDesc, SlotKind};
    let mut class = ClassValue::synthetic("Bits", ClassPtr::placeholder());
    for (i, name) in ["a", "b", "c"].into_iter().enumerate() {
        class.field_index.insert(name.to_string(), i);
    }
    class.field_count = 3;
    class.field_mutability_vec = vec![false, true, true];
    class.field_tags = vec![crate::vm::op::TypeTag::Other; 3];
    class.field_checks = vec![crate::interpreter::value::FieldCheck::None; 3];
    class.slot_descs = Rc::from(
        (0..3).map(|w| SlotDesc { kind: SlotKind::Val, word: w, elem: crate::ast::ListElemKind::Val }).collect::<Vec<_>>(),
    );
    class.desc = ClassPtr::new_class("Bits", &class, &[]);
    let class = Rc::new(class);
    let mut e = InstanceData::new_empty(class.clone(), 0);
    assert!(e.store_field(0, Value::Int(1), false) && e.store_field(1, Value::Int(2), true));
    let word = |d: &InstanceData| -> u64 {
        // SAFETY: スロット 0 のフラグの 8 バイトは確保の中（ブロックのポインタから負の位置）
        unsafe { *(d.block_ptr() as *const u8).offset(prefix_layout::mut_word_offset(3, 0) as isize).cast::<u64>() }
    };
    assert_eq!(word(&e), 0b10, "a is let, b is mut, c is not written yet");
    assert_eq!((e.field_mutable(0), e.field_mutable(1), e.field_mutable(2)), (Some(false), Some(true), None));
    assert_eq!(prefix_layout::mut_word_offset(3, 2), prefix_layout::mut_word_offset(3, 0), "one word holds the first 64 bits");
    assert_eq!(prefix_layout::mut_word_offset(70, 64) - prefix_layout::mut_word_offset(70, 0), 8, "the next 64 in the next word");
}
