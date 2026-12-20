use super::*;

/// スロット 1 つ（16 バイト・8 バイト境界）。
fn slot() -> [u64; 2] {
    [0, 0]
}

/// どの種類も書いて読むと同じ値で、タグは種類ごと（ボックス入りは `Value` のボックス）。
#[test]
fn values_round_trip() {
    let list = Value::List(ListRef::new(vec![Value::Int(1), Value::str("a")]));
    let cases: Vec<(Value, u64)> = vec![
        (Value::None, tag::NONE),
        (Value::Int(-7), tag::INT),
        (Value::Int(i64::MIN), tag::INT),
        (Value::Float(-0.5), tag::FLOAT),
        (Value::Float(f64::NAN), tag::FLOAT),
        (Value::Bool(true), tag::BOOL),
        (Value::str("héllo"), tag::STR),
        (list, tag::LIST),
        (Value::Complex(1.0, 2.0), tag::BOXED),
        (Value::Tuple(ShRc::new(TupleData::new(vec![Value::Int(1), Value::str("t")]))), tag::TUPLE),
        (Value::Set(SetRef::new(SetData::from(vec![Value::Int(3)]))), tag::SET),
        (Value::FrozenSet(ShRc::new(SetData::from(vec![Value::str("f")]))), tag::FROZENSET),
        (Value::bytes(vec![1, 2, 3]), tag::BYTES),
    ];
    for (v, want) in cases {
        let mut s = slot();
        let p = s.as_mut_ptr();
        // SAFETY: 空のスロットに書き、読み、捨てる
        unsafe {
            write(p, v.clone());
            assert_eq!(*p, want, "{v:?}");
            let seen = view(p);
            let same = crate::interpreter::Interpreter::values_eq_pure(&seen, &v).unwrap_or(false);
            assert!(same || matches!(v, Value::Float(f) if f.is_nan()), "{v:?} → {:?}", *seen);
            drop(seen);
            drop_at(p);
        }
    }
}

/// ポインタの値はスロットが参照を 1 つ持ち、見せても数は変わらず、捨てると返す。
#[test]
fn the_slot_holds_one_reference() {
    let t = crate::shared_text::SharedText::from("counted");
    let mut s = slot();
    let p = s.as_mut_ptr();
    // SAFETY: 空のスロットに書き、読み、捨てる
    unsafe {
        write(p, Value::Str(t.clone()));
        assert_eq!(crate::shared_text::SharedText::ref_count(&t), 2);
        {
            let seen = view(p);
            assert!(matches!(&*seen, Value::Str(x) if &**x == "counted"));
        }
        assert_eq!(crate::shared_text::SharedText::ref_count(&t), 2);
        drop_at(p);
    }
    assert_eq!(crate::shared_text::SharedText::ref_count(&t), 1);
}

/// ブロックで持つ値（3-27 の ⅰ）はボックスに入れずブロックの先頭へのポインタを置き、スロットが参照を 1 つ持つ。
#[test]
fn block_values_are_held_by_pointer() {
    let t = ShRc::new(TupleData::new(vec![Value::Int(1)]));
    let mut s = slot();
    let p = s.as_mut_ptr();
    // SAFETY: 空のスロットに書き、読み、捨てる
    unsafe {
        write(p, Value::Tuple(t.clone()));
        assert_eq!((*p, *p.add(1)), (tag::TUPLE, t.block_ptr() as u64));
        assert_eq!(ShRc::strong_count(&t), 2);
        {
            let seen = view(p);
            assert!(matches!(&*seen, Value::Tuple(x) if ShRc::ptr_eq(x, &t)));
        }
        assert_eq!(ShRc::strong_count(&t), 2);
        drop_at(p);
    }
    assert_eq!(ShRc::strong_count(&t), 1);
}

/// 数のポインタは種類が合うときだけ。同じ種類の何も持たない値だけを上書きする。外の関数を呼ばずに写せる種類。
#[test]
fn numbers_and_plain_values() {
    let mut s = slot();
    let p = s.as_mut_ptr();
    // SAFETY: 初期化済みのスロットだけを読み書きする
    unsafe {
        write(p, Value::Int(5));
        assert!(num_ptr(p, true).is_none());
        let n = num_ptr(p, false).expect("an int");
        *n = 9;
        assert!(matches!(*view(p), Value::Int(9)));
        assert!(write_plain(p, &Value::Int(11)) && matches!(*view(p), Value::Int(11)));
        assert!(!write_plain(p, &Value::Float(1.0)) && matches!(*view(p), Value::Int(11)));
        let mut out = std::mem::MaybeUninit::<Value>::uninit();
        assert!(write_light(p, out.as_mut_ptr()) && matches!(out.assume_init_read(), Value::Int(11)));
        drop_at(p);
        write(p, Value::str("s"));
        assert!(!write_plain(p, &Value::None) && !write_light(p, out.as_mut_ptr()) && num_ptr(p, false).is_none());
        drop_at(p);
        write(p, Value::None);
        assert!(write_plain(p, &Value::None) && write_light(p, out.as_mut_ptr()) && matches!(out.assume_init_read(), Value::None));
        drop_at(p);
    }
}
