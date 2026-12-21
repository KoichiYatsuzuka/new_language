// list_data の単体テスト（object_memory_plan.md 2-4 の ②）: 数の配列の読み書き・詰め直し・広げる経路・種類を保つ操作。
use super::*;

fn floats(xs: &[f64]) -> ListData {
    let mut l = ListData::from(xs.iter().map(|f| Value::Float(*f)).collect::<Vec<_>>());
    l.pack(ListElemKind::F64);
    l
}

fn shown(l: &ListData) -> String {
    format!("{l:?}")
}

#[test]
fn pack_makes_numeric_stores_only_when_every_element_fits() {
    let l = floats(&[1.0, 2.5]);
    assert_eq!(l.kind(), ListElemKind::F64);
    let mut ints = ListData::from(vec![Value::Int(1), Value::Int(2)]);
    ints.pack(ListElemKind::I64);
    assert_eq!(ints.kind(), ListElemKind::I64);
    // 入らない要素があれば Value の配列のまま（値は変わらない）
    let mut mixed = ListData::from(vec![Value::Float(1.0), Value::Int(2)]);
    mixed.pack(ListElemKind::F64);
    assert_eq!(mixed.kind(), ListElemKind::Val);
    assert_eq!(shown(&mixed), "[Float(1.0), Int(2)]");
    // bool は int の並びに入れない（表示が変わる）
    let mut bools = ListData::from(vec![Value::Bool(true)]);
    bools.pack(ListElemKind::I64);
    assert_eq!(bools.kind(), ListElemKind::Val);
}

/// VM のリテラル（`take_top`・object_memory_plan.md 4-6）は、取り出した値を詰めた `list`（`packed`）と同じで、下の値を残す。
#[test]
fn take_top_builds_the_same_list_as_packing() {
    let instance = || {
        let class = std::rc::Rc::new(crate::interpreter::ClassValue::synthetic("Item", crate::interpreter::value::ClassPtr::new_user("Item")));
        Value::Instance(InstRef::new(crate::interpreter::InstanceData::new_empty(class, 0)))
    };
    let tops = [
        vec![],
        vec![Value::Int(3), Value::Int(i64::MIN)],
        vec![Value::Float(-0.0), Value::Float(f64::NAN)],
        vec![Value::Float(1.0), Value::Int(2)],
        vec![Value::Int(1), Value::str("a")],
        vec![Value::Bool(true)],
        vec![instance(), instance()],
        vec![instance(), Value::None],
    ];
    for top in &tops {
        for kind in [ListElemKind::Val, ListElemKind::F64, ListElemKind::I64, ListElemKind::Obj] {
            let mut stack = vec![Value::str("below")];
            stack.extend(top.iter().cloned());
            let got = ListData::take_top(&mut stack, top.len(), kind);
            let want = ListData::packed(top.clone(), kind);
            assert_eq!((got.kind(), shown(&got)), (want.kind(), shown(&want)), "{kind:?}");
            assert_eq!(format!("{stack:?}"), format!("{:?}", [Value::str("below")]));
        }
    }
}

#[test]
fn numeric_store_reads_back_the_same_values() {
    let l = floats(&[1.0, 2.5, -3.0]);
    assert_eq!(l.len(), 3);
    assert!(matches!(*l.get(1).unwrap(), Value::Float(f) if f == 2.5));
    assert!(l.get(3).is_none());
    assert_eq!(shown(&l), "[Float(1.0), Float(2.5), Float(-3.0)]");
    let back: Vec<Value> = l.iter().rev().map(|v| v.to_value()).collect();
    assert_eq!(format!("{back:?}"), "[Float(-3.0), Float(2.5), Float(1.0)]");
    assert_eq!(l.with_slice(|s| s.len()), 3);
    assert!(l.values().is_none());
}

#[test]
fn writes_that_fit_keep_the_store_and_others_widen_it() {
    let mut l = floats(&[1.0]);
    l.push(Value::Float(2.0));
    assert_eq!(l.set(0, Value::Float(5.0)).to_string_for_test(), "Float(1.0)");
    l.push(Value::Float(4.0));
    assert_eq!(l.kind(), ListElemKind::F64);
    assert_eq!(shown(&l), "[Float(5.0), Float(2.0), Float(4.0)]");
    // 入らない値は配列を広げて書く（要素の値は変わらない）
    l.push(Value::str("s"));
    assert_eq!(l.kind(), ListElemKind::Val);
    assert_eq!(shown(&l), "[Float(5.0), Float(2.0), Float(4.0), Str(\"s\")]");
    // try_push / replace_at は広げずに値を返す
    let mut m = floats(&[1.0]);
    assert!(m.try_push(Value::Int(1)).is_err());
    assert!(m.replace_at(0, Value::Int(1)).is_err());
    assert_eq!(m.kind(), ListElemKind::F64);
    assert!(m.fits(&Value::Float(0.0)) && !m.fits(&Value::Int(0)));
}

#[test]
fn copies_and_slices_keep_the_kind() {
    let l = floats(&[1.0, 2.0, 3.0, 4.0]);
    assert_eq!(l.slice_range(1..3).kind(), ListElemKind::F64);
    assert_eq!(shown(&l.select([3, 0])), "[Float(4.0), Float(1.0)]");
    assert_eq!(l.empty_like(2).kind(), ListElemKind::F64);
    assert_eq!(l.map_copy(|v| v).kind(), ListElemKind::F64);
    let mut s = l.clone();
    s.replace_all(vec![Value::Float(9.0)]);
    assert_eq!((s.kind(), s.len()), (ListElemKind::F64, 1));
    s.splice(0..1, vec![Value::Float(7.0), Value::Float(8.0)]);
    assert_eq!(shown(&s), "[Float(7.0), Float(8.0)]");
    assert_eq!(s.pop().map(|v| format!("{v:?}")), Some("Float(8.0)".to_string()));
    assert_eq!(s.pop().map(|v| format!("{v:?}")), Some("Float(7.0)".to_string()));
    assert!(s.is_empty() && s.kind() == ListElemKind::F64);
}

#[test]
fn num_slot_ptr_points_into_the_numeric_store() {
    let mut l = floats(&[1.0, 2.0]);
    let p = l.num_slot_ptr(1, true).unwrap();
    // SAFETY: 並びに触る前に書く
    unsafe { *(p as *mut f64) = 6.5 };
    assert!(matches!(*l.get(1).unwrap(), Value::Float(f) if f == 6.5));
    assert!(l.num_slot_ptr(1, false).is_none());
    assert!(l.num_slot_ptr(2, true).is_none());
}

trait ShowForTest {
    fn to_string_for_test(&self) -> String;
}

impl ShowForTest for Value {
    fn to_string_for_test(&self) -> String {
        format!("{self:?}")
    }
}

/// 3-1 の ⅲ: 要素が全部インスタンスならポインタの配列に詰め、読み出し・書き込み・コピー・取り出しは同じインスタンスを返す。
/// インスタンスでない値を書くと `Value` の配列に広がる（参照カウントは詰める・広げるで変わらない）。
#[test]
fn obj_store_holds_instances_by_address() {
    use crate::interpreter::value::{ClassPtr, ClassValue, InstanceData};
    use crate::interpreter::InstRef;
    let cls = std::rc::Rc::new(ClassValue::synthetic("Item", ClassPtr::new_user("Item")));
    let a = InstRef::new(InstanceData::new_empty(cls.clone(), 0));
    let b = InstRef::new(InstanceData::new_empty(cls, 0));
    let mut l = ListData::from(vec![Value::Instance(a.clone()), Value::Instance(b.clone())]);
    l.pack(ListElemKind::Obj);
    assert_eq!(l.kind(), ListElemKind::Obj);
    assert!(!l.is_numeric(), "an address store holds instances (freezing must look inside)");
    // 詰めても参照カウントは同じ（`Value` から移す）
    assert_eq!(a.strong_count(), 2);
    assert!(matches!(&*l.get(1).unwrap(), Value::Instance(r) if InstRef::ptr_eq(r, &b)));
    // 見せるだけの読み出しは参照カウントを変えない
    assert_eq!(l.iter().count(), 2);
    l.with_slice(|xs| assert!(matches!(&xs[0], Value::Instance(r) if InstRef::ptr_eq(r, &a))));
    assert_eq!(a.strong_count(), 2);
    // 写す・切り出す・選ぶはポインタの配列を保ち、参照を 1 つずつ足す
    let c = l.clone();
    assert_eq!((c.kind(), a.strong_count()), (ListElemKind::Obj, 3));
    drop(c);
    assert_eq!(l.slice_range(0..1).kind(), ListElemKind::Obj);
    assert_eq!(l.select([1, 0]).kind(), ListElemKind::Obj);
    assert_eq!(l.map_copy(|v| v).kind(), ListElemKind::Obj);
    assert_eq!(a.strong_count(), 2);
    // 置き換え・取り出し
    let old = l.set(0, Value::Instance(b.clone()));
    assert!(matches!(&old, Value::Instance(r) if InstRef::ptr_eq(r, &a)));
    drop(old);
    assert_eq!((a.strong_count(), b.strong_count()), (1, 3));
    assert!(matches!(l.pop(), Some(Value::Instance(r)) if InstRef::ptr_eq(&r, &b)));
    // インスタンスでない値は広げてから書く（要素は同じインスタンスのまま）
    l.push(Value::Int(3));
    assert_eq!(l.kind(), ListElemKind::Val);
    assert!(matches!(&*l.get(0).unwrap(), Value::Instance(r) if InstRef::ptr_eq(r, &b)));
    assert_eq!(b.strong_count(), 2);
    // インスタンスでない要素があれば詰めない
    let mut mixed = ListData::from(vec![Value::Instance(a.clone()), Value::None]);
    mixed.pack(ListElemKind::Obj);
    assert_eq!(mixed.kind(), ListElemKind::Val);
}

/// 数の配列のブロックの配列（object_memory_plan.md 3-3 の ⅰ）: 生成コードが読む位置（`list_block`）に、タグ・領域のポインタ・長さ・容量があり、
/// 容量の内で書いて長さを足せば、`ListData` から同じ値が読める。
#[test]
fn numeric_store_layout_matches_the_generated_code_offsets() {
    use crate::interpreter::value::{list_block, ListRef};
    // タグの 8 バイトの分は以前から持っていた（空の `list` の確保は 48 バイトのまま・2-4 の ② ⅳ）
    assert_eq!(std::mem::size_of::<ListData>(), 32);
    let l = ListRef::from_data(ListData::with_kind(ListElemKind::F64, 4));
    l.borrow_mut().push(Value::Float(1.5));
    let ints = ListRef::from_data(ListData::with_kind(ListElemKind::I64, 0));
    let floats_lens = {
        // `ListRef` はブロックのポインタ 8 バイト（生成コードがスロットから読む値）
        let b: *mut u8 = unsafe { std::mem::transmute_copy::<ListRef, *mut u8>(&l) };
        let rd = |off: usize| unsafe { (b.add(off) as *const u64).read() };
        assert_eq!(rd(list_block::TAG), LIST_TAG_F64);
        assert!(rd(list_block::WORD) < list_block::BUSY_MIN);
        let (len, cap) = (rd(list_block::LEN), rd(list_block::CAP));
        assert_eq!((len, cap), (1, 4));
        // 生成コードと同じ書き方で 1 つ足す
        let data = rd(list_block::PTR) as *mut f64;
        unsafe {
            data.add(len as usize).write(2.25);
            (b.add(list_block::LEN) as *mut u64).write(len + 1);
        }
        // 借りている間は書けないフラグが立つ
        let guard = l.borrow();
        let busy = rd(list_block::WORD) >= list_block::BUSY_MIN;
        drop(guard);
        (busy, rd(list_block::LEN))
    };
    assert_eq!(floats_lens, (true, 2));
    assert_eq!(format!("{:?}", &*l.borrow()), "[Float(1.5), Float(2.25)]");
    let b: *mut u8 = unsafe { std::mem::transmute_copy::<ListRef, *mut u8>(&ints) };
    assert_eq!(unsafe { (b.add(list_block::TAG) as *const u64).read() }, LIST_TAG_I64);
    // 伸ばす経路（容量 0 から）と取り除く経路は `Vec` の操作に戻して行う
    {
        let mut d = ints.borrow_mut();
        for k in 0..5 {
            d.push(Value::Int(k));
        }
        d.remove(0);
        assert_eq!(d.pop().map(|v| format!("{v:?}")), Some("Int(4)".to_string()));
    }
    assert_eq!(format!("{:?}", &*ints.borrow()), "[Int(1), Int(2), Int(3)]");
}

/// `NumVec` の `with_vec` は、操作の後の領域を引き取り直す（伸ばしても縮めても、元の `Vec` と同じ値・容量）。
#[test]
fn num_vec_round_trips_through_vec() {
    let mut v: num_vec::NumVec<i64> = num_vec::NumVec::with_capacity(1);
    v.push(1);
    v.push(2);
    v.with_vec(|x| x.splice(0..1, [7, 8, 9]).for_each(drop));
    assert_eq!(&v[..], &[7, 8, 9, 2]);
    assert!(v.capacity() >= 4);
    let c = v.clone();
    assert_eq!(&c[..], &v[..]);
    let s: num_vec::NumVec<i64> = c.iter().rev().copied().collect();
    assert_eq!(&s[..], &[2, 9, 8, 7]);
}

/// ポインタの配列のブロックの配列（object_memory_plan.md 3-11 の ⅴ）: タグが `LIST_TAG_OBJ` で、タグの次の 8 バイト（`list_block::OBJ_BUF`）が頭 `ObjBuf` の
/// ポインタ。頭の決まった位置に共有の数・領域のポインタ・長さ・容量があり、領域はブロックのポインタの配列。`for` の入口が共有すると共有の数が増え、
/// 書く側は配列を写す（共有した配列は変わらない）。
#[test]
fn obj_store_layout_matches_the_generated_code_offsets() {
    use crate::interpreter::value::{list_block, ClassPtr, ClassValue, InstanceData, ListRef};
    use crate::interpreter::InstRef;
    let cls = std::rc::Rc::new(ClassValue::synthetic("Item", ClassPtr::new_user("Item")));
    let a = InstRef::new(InstanceData::new_empty(cls.clone(), 0));
    let b = InstRef::new(InstanceData::new_empty(cls, 0));
    let l = ListRef::from_data(ListData::with_kind(ListElemKind::Obj, 4));
    l.borrow_mut().push(Value::Instance(a.clone()));
    l.borrow_mut().push(Value::Instance(b.clone()));
    let blk: *mut u8 = unsafe { std::mem::transmute_copy::<ListRef, *mut u8>(&l) };
    let rd = |p: *mut u8, off: usize| unsafe { (p.add(off) as *const u64).read() };
    assert_eq!(rd(blk, list_block::TAG), LIST_TAG_OBJ);
    let buf = rd(blk, list_block::OBJ_BUF) as *mut u8;
    assert_eq!((rd(buf, OBJ_BUF_SHARES_OFFSET), rd(buf, OBJ_BUF_LEN_OFFSET), rd(buf, OBJ_BUF_CAP_OFFSET)), (1, 2, 4));
    let data = rd(buf, OBJ_BUF_PTR_OFFSET) as *const *mut u64;
    assert_eq!(unsafe { (data.read(), data.add(1).read()) }, (a.block_ptr(), b.block_ptr()));
    // 共有している間に書くと、書く側が配列を写す（共有した配列の長さは 2 のまま・頭のポインタが変わる）
    let snap = l.borrow().obj_run().expect("an Obj store");
    assert_eq!(rd(buf, OBJ_BUF_SHARES_OFFSET), 2);
    l.borrow_mut().pop();
    assert_eq!(snap.len(), 2);
    let buf2 = rd(blk, list_block::OBJ_BUF) as *mut u8;
    assert_ne!(buf, buf2);
    assert_eq!((rd(buf2, OBJ_BUF_SHARES_OFFSET), rd(buf2, OBJ_BUF_LEN_OFFSET)), (1, 1));
    drop(snap);
    assert_eq!(l.borrow().len(), 1);
}
