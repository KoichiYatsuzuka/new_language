// tests/ptr.rs — 外部のメモリを指す値 `Value::Ptr` のテスト（ffi_value_exchange_plan.md 3-2）。
//
// ⚠ Arrow のコードから `Ptr` を作る手段はまだ無い（作るのはフェーズ 4 のブリッジ）。ここでは値を直接作り、
//   インタプリタの入口（メソッド呼び出し・等値・ハッシュ・表示・`deep_clone`）に通す。
// ⚠ 解放の回数は `ctx` の指す数え先で数える（テストは並列に走るので、テストごとに別の数え先を使う）。

use super::*;
use crate::interpreter::{PtrHandle, PtrOwner};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

unsafe extern "C" fn count_release(ctx: *mut std::ffi::c_void, _address: u64) {
    (*(ctx as *const AtomicUsize)).fetch_add(1, Ordering::SeqCst);
}

fn owned_ptr(counter: &AtomicUsize) -> Value {
    let ctx = counter as *const AtomicUsize as usize;
    let h = PtrHandle::new(0x1000, "int32", 0, Some(4), PtrOwner::Owned { release: count_release, ctx }, None).unwrap();
    Value::Ptr(Arc::new(h))
}

fn borrowed_ptr() -> Value {
    Value::Ptr(Arc::new(PtrHandle::new(0x2000, "void", 0, None, PtrOwner::Borrowed, None).unwrap()))
}

#[test]
fn release_method_frees_once_and_then_errors() {
    let n = AtomicUsize::new(0);
    let p = owned_ptr(&n);
    let copy = p.clone();
    let mut interp = Interpreter::new();
    let r = interp.eval_method_call_full(p.clone(), "release", vec![], None).unwrap();
    assert!(matches!(r, Value::None));
    assert_eq!(n.load(Ordering::SeqCst), 1);
    // コピーは同じ `Ptr` なので、コピーから解放しようとしてもエラー（2 回目は呼ばない）
    let e = interp.eval_method_call_full(copy, "release", vec![], None).unwrap_err();
    assert!(e.starts_with("ValueError:") && e.contains("already released"), "{e}");
    assert!(interp.display(&p).contains("released"));
    drop(p);
    assert_eq!(n.load(Ordering::SeqCst), 1);
}

#[test]
fn last_reference_releases_and_deep_clone_shares() {
    let n = AtomicUsize::new(0);
    let p = owned_ptr(&n);
    // 非同期タスクへ渡すときの `deep_clone` も共有（2 回解放しない・別々に解放しない）
    let task_copy = p.deep_clone();
    match (&p, &task_copy) {
        (Value::Ptr(a), Value::Ptr(b)) => assert!(Arc::ptr_eq(a, b)),
        _ => unreachable!(),
    }
    drop(p);
    assert_eq!(n.load(Ordering::SeqCst), 0, "the task's copy is still alive");
    drop(task_copy);
    assert_eq!(n.load(Ordering::SeqCst), 1);
}

#[test]
fn borrowed_pointer_cannot_be_released() {
    let mut interp = Interpreter::new();
    let e = interp.eval_method_call_full(borrowed_ptr(), "release", vec![], None).unwrap_err();
    assert!(e.contains("borrowed"), "{e}");
    let e = interp.eval_method_call_full(borrowed_ptr(), "address", vec![], None).unwrap_err();
    assert!(e.starts_with("AttributeError:"), "the address is never exposed: {e}");
}

#[test]
fn equality_and_hash_are_identity() {
    let interp = Interpreter::new();
    let p = borrowed_ptr();
    let same = p.clone();
    // 同じアドレスを指す別の `Ptr`
    let other = Value::Ptr(Arc::new(PtrHandle::new(0x2000, "void", 0, None, PtrOwner::Borrowed, None).unwrap()));
    assert!(interp.values_eq(&p, &same).unwrap());
    assert!(!interp.values_eq(&p, &other).unwrap());
    assert!(!interp.values_eq(&p, &Value::Int(0x2000)).unwrap());
    // 等値なら同じハッシュ（辞書のキー・集合の要素に使える）
    assert_eq!(Interpreter::default_hash(&p).ok(), Interpreter::default_hash(&same).ok());
    assert!(Interpreter::default_hash(&p).is_ok());
}

/// C の構造体のバイト列から、コンストラクタを呼ばずにインスタンスを作る（4-6）。2^63 以上の符号なし 64 ビットは OverflowError。
#[test]
fn instances_from_c_bytes() {
    use crate::interpreter::InstanceData;
    let Value::Class(class) = run_get("class S:\n    mut x: int32\n    mut y: int32\n", "S") else { panic!("class") };
    let bytes = [7i32.to_le_bytes(), (-2i32).to_le_bytes()].concat();
    let inst = InstanceData::from_c_bytes((class.clone()).rc().clone(), &bytes).unwrap();
    assert!(matches!(inst.field_value(0), Some(Value::Int(7))));
    assert!(matches!(inst.field_value(1), Some(Value::Int(-2))));
    assert!(InstanceData::from_c_bytes(class.rc().clone(), &bytes[..4]).is_err(), "too few bytes");
    let Value::Class(big) = run_get("class B:\n    mut v: uint64\n", "B") else { panic!("class") };
    let e = InstanceData::from_c_bytes(big.rc().clone(), &u64::MAX.to_le_bytes()).err().unwrap();
    assert!(e.starts_with("OverflowError"), "{e}");
}

/// 構造体のインスタンスの `list` を `ArPtrProtocol` にする（C の sizeof ずつ並べる・4-7）。書き込み用なら書き戻す。
#[test]
fn struct_list_as_protocol_argument() {
    use crate::interpreter::value::protocol_arg;
    let interp = run_interp("class P:\n    mut x: int32\n    mut y: int32\nmut ps = [P(1, 2), P(3, 4)]\n");
    let list = interp.get_val("ps").unwrap();
    let a = protocol_arg(&list, true).unwrap();
    assert_eq!(unsafe { std::ffi::CStr::from_ptr(a.raw.elem_type) }.to_bytes(), b"P");
    let xs = unsafe { std::slice::from_raw_parts_mut(a.raw.address as usize as *mut i32, 4) };
    assert_eq!(xs, &[1, 2, 3, 4]);
    xs[3] = 40;
    a.finish();
    let Value::List(items) = &list else { unreachable!() };
    let Value::Instance(second) = &items.borrow().value_at(1) else { unreachable!() };
    assert!(matches!(second.borrow().field_value(1), Some(Value::Int(40))));
}

#[test]
fn display_and_type_name_hide_the_address() {
    let interp = Interpreter::new();
    let p = borrowed_ptr();
    assert_eq!(interp.display(&p), "<Ptr[void]>");
    assert_eq!(interp.type_name(&p), "Ptr");
    assert_eq!(interp.type_name_of(&p), "Ptr[void]");
    assert!(interp.is_truthy(&p), "a Ptr is never NULL (NULL is None)");
}
