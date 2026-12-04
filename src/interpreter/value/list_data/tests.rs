// list_data の単体テスト（object_memory_plan.md 2-4 の ②）: 数の並びの読み書き・詰め直し・広げる道・種類を保つ操作。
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
    // 入らない要素があれば Value の並びのまま（値は変わらない）
    let mut mixed = ListData::from(vec![Value::Float(1.0), Value::Int(2)]);
    mixed.pack(ListElemKind::F64);
    assert_eq!(mixed.kind(), ListElemKind::Val);
    assert_eq!(shown(&mixed), "[Float(1.0), Int(2)]");
    // bool は int の並びに入れない（表示が変わる）
    let mut bools = ListData::from(vec![Value::Bool(true)]);
    bools.pack(ListElemKind::I64);
    assert_eq!(bools.kind(), ListElemKind::Val);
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
    // 入らない値は並びを広げて書く（要素の値は変わらない）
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
