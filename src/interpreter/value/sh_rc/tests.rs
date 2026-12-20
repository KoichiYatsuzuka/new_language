// value/sh_rc/tests.rs — `ShRc` / `SharedBytes` / `SetRef` の単体テスト（object_memory_plan.md 2-10）。

use super::*;
use crate::interpreter::{SetData, SetRef, SliceValue, TupleData, Value};
use crate::shared_text::SharedText;

/// 複製は中身を写さず参照カウントを足し、最後の参照で捨てる。
#[test]
fn clone_shares_and_counts() {
    let t = ShRc::new(TupleData::new(vec![Value::Int(1), Value::str("a")]));
    let u = t.clone();
    assert!(ShRc::ptr_eq(&t, &u));
    assert_eq!(t.addr(), u.addr());
    assert_eq!(ShRc::strong_count(&t), 2);
    assert_eq!(u.len(), 2);
    drop(u);
    assert_eq!(ShRc::strong_count(&t), 1);
}

/// `get_mut` はほかに参照が無く、共有中でないときだけ通る。
#[test]
fn get_mut_only_when_alone() {
    let mut t = ShRc::new(TupleData::new(vec![Value::Int(1)]));
    assert!(ShRc::get_mut(&mut t).is_some());
    let u = t.clone();
    assert!(ShRc::get_mut(&mut t).is_none());
    drop(u);
    Value::Tuple(t.clone()).mark_shared();
    assert!(ShRc::get_mut(&mut t).is_none(), "a shared tuple is never written");
}

/// ブロックの頭は管理用の 8 バイトと組み込みの型記述子（D-13）。参照は 8 バイト。
#[test]
fn block_head_is_the_word_and_the_type_descriptor() {
    let t = ShRc::new(TupleData::new(vec![]));
    // SAFETY: ブロックのバイト 8〜15 を読むだけ
    let desc = unsafe { (t.addr() as *const usize).add(1).read() };
    assert_eq!(desc, ClassPtr::builtin("tuple").addr());
    assert_eq!(std::mem::size_of::<ShRc<TupleData>>(), std::mem::size_of::<usize>());
    assert_eq!(std::mem::size_of::<SharedBytes>(), std::mem::size_of::<usize>());
    assert_eq!(std::mem::size_of::<SetRef>(), std::mem::size_of::<usize>());
}

/// `bytes` は中身で比べ、`[u8]` として読む（以前の `Rc<[u8]>` と同じ）。
#[test]
fn bytes_read_and_compare_by_contents() {
    let a = SharedBytes::from(vec![1u8, 2, 3]);
    let b = SharedBytes::from(&[1u8, 2, 3][..]);
    assert_eq!(a, b);
    assert!(!SharedBytes::ptr_eq(&a, &b));
    assert!(a < SharedBytes::from(b"\x01\x02\x04"));
    assert_eq!(&a[..2], &[1, 2]);
    assert_eq!(a.len(), 3);
}

/// 共有中のフラグは、タプル・frozenset・set・bytes・スライスの中の値までたどる。set / frozenset は索引を作っておく。
#[test]
fn mark_shared_reaches_inside_tuples_sets_and_slices() {
    let s = SharedText::from("leaf");
    let inner = ShRc::new(TupleData::new(vec![Value::Str(s.clone())]));
    let bytes = SharedBytes::from(vec![7u8]);
    let many: Vec<Value> = (0..20).map(Value::Int).collect();
    let set = SetRef::new(SetData::from(many.clone()));
    let frozen = ShRc::new(SetData::from(many));
    let slice = ShRc::new(SliceValue { begin: Some(Value::Tuple(inner.clone())), end: None, step: None });
    let outer = ShRc::new(TupleData::new(vec![
        Value::Slice(slice.clone()),
        Value::Bytes(bytes.clone()),
        Value::Set(set.clone()),
        Value::FrozenSet(frozen.clone()),
    ]));
    Value::Tuple(outer.clone()).mark_shared();
    assert!(outer.is_shared() && slice.is_shared() && inner.is_shared());
    assert!(SharedText::is_shared(&s));
    assert!(bytes.is_shared() && set.is_shared() && frozen.is_shared());
    assert!(set.borrow().has_index(), "the index was built when marked");
    assert!(frozen.has_index(), "the index was built when marked");
}

/// 値を入れた共有中の set は、書く借用を返すときに入れた値にフラグを立てる。
#[test]
fn values_added_to_a_shared_set_are_marked() {
    let set = SetRef::new(SetData::default());
    Value::Set(set.clone()).mark_shared();
    let t = ShRc::new(TupleData::new(vec![Value::Int(1)]));
    set.borrow_mut().push(Value::Tuple(t.clone()));
    assert!(t.is_shared());
}

/// フラグを立てたタプルは 4 つのスレッドから同時に複製・解放しても数が合う（2-7 の行の「残り」）。
#[test]
fn a_shared_tuple_counts_atomically_across_threads() {
    let t = ShRc::new(TupleData::new(vec![Value::Int(1), Value::str("x")]));
    Value::Tuple(t.clone()).mark_shared();
    struct SendPtr(*const ShRc<TupleData>);
    // SAFETY: フラグを立てたタプルの参照カウントは原子的に数える（このテストが確かめること）。`t` は join まで生きている
    unsafe impl Send for SendPtr {}
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let p = SendPtr(&t);
            std::thread::spawn(move || {
                let p = p;
                // SAFETY: 上と同じ
                let t = unsafe { &*p.0 };
                for _ in 0..100_000 {
                    let c = t.clone();
                    assert_eq!(c.len(), 2);
                    drop(c);
                }
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    assert_eq!(ShRc::strong_count(&t), 1);
}
