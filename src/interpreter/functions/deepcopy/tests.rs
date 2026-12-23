use super::*;
use crate::interpreter::tests::run_interp;
use crate::interpreter::{DictData, TupleData};

fn instance(x: i64) -> Value {
    let interp = run_interp(&format!("class P:\n    mut x: int\nmut p = P({x})\n"));
    // 大域の `p` の持ち分を除いた、ほかに持ち主のいないインスタンス
    Interpreter::deep_copy_value(interp.get_val("p").unwrap())
}

fn list(items: Vec<Value>) -> Value {
    Value::List(crate::interpreter::ListRef::new(items))
}

fn dict(key: Value, value: Value) -> Value {
    let mut d = DictData::new("Any".to_string(), "Any".to_string());
    let hash = Interpreter::default_hash(&key).unwrap();
    d.push_prehashed(hash, key, value);
    Value::Dict(crate::interpreter::DictRef::new(d))
}

/// `inner` を 1 つだけ入れた、色々な容器（1 段・2 段）と、インスタンスを含むか。
fn containers(inner: &dyn Fn() -> Value) -> Vec<Value> {
    let one: Vec<Value> = vec![
        list(vec![Value::Int(1), inner()]),
        dict(Value::Int(1), inner()),
        dict(Value::Tuple(crate::interpreter::ShRc::new(TupleData::new(vec![inner()]))), Value::Int(1)),
        Value::Tuple(crate::interpreter::ShRc::new(TupleData::new(vec![Value::None, inner()]))),
        Value::Set(crate::interpreter::SetRef::new(vec![inner()].into())),
        Value::FrozenSet(crate::interpreter::ShRc::new(vec![inner()].into())),
    ];
    let mut all: Vec<Value> = one.iter().map(|v| list(vec![Value::str("a"), Interpreter::deep_copy_value(v.clone())])).collect();
    all.extend(one);
    all
}

/// 中のどこかに持ち主がほかにいる値は「共有している」、いなければ「共有していない」（辞書のキーと値・frozenset も・入れ子も）。
/// いちばん外の参照は `outer` 個まで数える。
#[test]
fn shared_values_are_found_everywhere() {
    // 外に持ち主のいる値を入れる（`keep` が持ち続ける）
    for keep in [list(vec![Value::Int(1)]), instance(1), dict(Value::Int(1), Value::Int(2))] {
        let shared = || keep.clone();
        for v in [
            list(vec![shared()]),
            dict(Value::Int(1), shared()),
            dict(Value::Tuple(crate::interpreter::ShRc::new(TupleData::new(vec![shared()]))), Value::Int(1)),
            Value::Tuple(crate::interpreter::ShRc::new(TupleData::new(vec![shared()]))),
            Value::Set(crate::interpreter::SetRef::new(vec![shared()].into())),
            Value::FrozenSet(crate::interpreter::ShRc::new(vec![shared()].into())),
            list(vec![list(vec![dict(Value::Int(1), shared())])]),
        ] {
            assert!(!Interpreter::is_unshared(&v, 1), "{v:?}");
            // コピーは共有していない
            assert!(Interpreter::is_unshared(&Interpreter::deep_copy_value(v.clone()), 1), "{v:?}");
        }
    }
    for v in containers(&|| instance(1)).into_iter().chain(containers(&|| dict(Value::Int(1), Value::Float(2.0)))) {
        assert!(Interpreter::is_unshared(&v, 1), "{v:?}");
        let held = v.clone();
        assert!(!Interpreter::is_unshared(&v, 1) && Interpreter::is_unshared(&v, 2), "{v:?}");
        drop(held);
        assert!(Interpreter::is_unshared(&v, 1), "{v:?}");
    }
    // 書き込みで借りている間は、共有しているとみなす
    let busy = dict(Value::Int(1), Value::Int(2));
    let Value::Dict(rc) = &busy else { unreachable!() };
    let guard = rc.borrow_mut();
    assert!(!Interpreter::is_unshared(&busy, 1));
    drop(guard);
    assert!(Interpreter::is_unshared(&busy, 1));
}

/// 同じ走査が、インスタンスを含むかを答える（含まなければ、束縛はフリーズを省く）。
#[test]
fn the_walk_reports_instances() {
    let walk = |v: &Value| {
        let mut has_instance = false;
        assert!(Interpreter::walk_unshared::<true>(v, 1, &mut has_instance, &mut false), "{v:?}");
        has_instance
    };
    for v in containers(&|| instance(1)) {
        assert!(walk(&v), "{v:?}");
    }
    for v in containers(&|| list(vec![Value::Float(1.0)])) {
        assert!(!walk(&v), "{v:?}");
    }
    assert!(walk(&instance(1)) && !walk(&Value::Int(1)) && !walk(&Value::str("a")));
}

/// Python のオブジェクト: 容器の中にあれば見つける。インスタンスのスロットの中は見ない（束縛してよく、コピーもしない・
/// `contains_python_object` と同じ範囲）。`NO_PYTHON` でなければ（`mut` の束縛など）どこにあってもよい。
#[cfg(feature = "native")]
#[test]
fn python_objects_are_found_in_containers_but_not_in_fields() {
    let src = "import[py] py_calculator as calc\nmut c = calc.make_container([1] => py_list[int])\n";
    let py = crate::interpreter::tests::run_py_get(src, "c");
    assert!(matches!(py, Value::PyObject(_)));
    let walk = |v: &Value| Interpreter::walk_unshared::<true>(v, 1, &mut false, &mut false);
    for v in containers(&|| py.clone()) {
        assert!(!walk(&v) && Interpreter::contains_python_object(&v), "{v:?}");
        assert!(Interpreter::is_unshared(&v, 1), "{v:?}");
    }
    let held = || {
        let interp = run_interp("class Q:\n    mut v: Any\n    mut w: Any\nmut q = Q(1, 2)\n");
        let v = Interpreter::deep_copy_value(interp.get_val("q").unwrap());
        let Value::Instance(rc) = &v else { unreachable!() };
        {
            let mut inst = rc.borrow_mut();
            assert!(inst.store_field(0, py.clone(), true));
            assert!(inst.store_field(1, list(vec![py.clone()]), true));
        }
        v
    };
    for v in containers(&held).into_iter().chain([held()]) {
        assert!(walk(&v) && !Interpreter::contains_python_object(&v), "{v:?}");
    }
    assert!(!walk(&py));
}

/// 写さずにフリーズを解いた値は、フリーズを解いたコピー（`deep_copy_unfrozen`）と同じフラグになる（辞書のキーと値も）。
#[test]
fn unfreezing_in_place_matches_the_unfrozen_copy() {
    fn frozen_marks(v: &Value, out: &mut Vec<bool>) {
        match v {
            Value::Instance(rc) => {
                let inst = rc.borrow();
                out.push(inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0);
                out.extend((0..inst.field_count()).filter_map(|i| inst.field_mutable(i)).map(|mutable| !mutable));
            }
            Value::List(rc) => rc.borrow().iter().for_each(|v| frozen_marks(&v, out)),
            Value::Set(rc) => rc.borrow().iter().for_each(|v| frozen_marks(&v, out)),
            Value::FrozenSet(items) => items.iter().for_each(|v| frozen_marks(v, out)),
            Value::Tuple(t) => t.all_values().iter().for_each(|v| frozen_marks(v, out)),
            Value::Dict(rc) => rc.borrow().iter().for_each(|(k, v)| {
                frozen_marks(&k.key, out);
                frozen_marks(&v, out);
            }),
            _ => {}
        }
    }
    let marks = |v: &Value| {
        let mut out = Vec::new();
        frozen_marks(v, &mut out);
        out
    };
    let frozen = || {
        let v = instance(1);
        let Value::Instance(rc) = &v else { unreachable!() };
        Interpreter::freeze_instance(rc);
        v
    };
    for v in containers(&frozen) {
        assert!(marks(&v).contains(&true), "{v:?}");
        let copy = Interpreter::deep_copy_unfrozen(v.clone());
        Interpreter::unfreeze_in_place(&v);
        assert_eq!(marks(&v), marks(&copy), "{v:?}");
        assert!(!marks(&v).contains(&true), "{v:?}");
    }
}

/// 1 段の中の値と、その段の種類・凍らせたインスタンスか・同一性の鍵。いちばん内側（`1`）なら `None`。
fn one_level(v: &Value) -> Option<(Value, &'static str, bool, usize)> {
    let frozen = Interpreter::is_frozen_instance(v);
    let (inner, kind, addr) = match v {
        Value::List(r) => (r.borrow().iter().next()?.to_value(), "list", r.addr()),
        Value::Dict(r) => {
            let d = r.borrow();
            let (k, item) = d.iter().next()?;
            match &*k.key {
                Value::Tuple(_) => (k.key.clone(), "key", r.addr()),
                _ => (item.to_value(), "dict", r.addr()),
            }
        }
        Value::Set(r) => (r.borrow().iter().next()?.clone(), "set", r.addr()),
        Value::Tuple(t) => (t.all_values().first()?.clone(), "tuple", ShRc::addr(t)),
        Value::FrozenSet(t) => (t.iter().next()?.clone(), "frozenset", ShRc::addr(t)),
        Value::Instance(r) => (r.borrow().field_value(0)?, "instance", r.addr()),
        _ => return None,
    };
    Some((inner, kind, frozen, addr))
}

/// 全部の段の（種類・凍らせたか・同一性の鍵）。再帰しない。
fn levels(v: &Value) -> Vec<(&'static str, bool, usize)> {
    let (mut out, mut cur) = (Vec::new(), v.clone());
    while let Some((inner, kind, frozen, addr)) = one_level(&cur) {
        out.push((kind, frozen, addr));
        cur = inner;
    }
    assert!(matches!(cur, Value::Int(1)));
    out
}

/// 深くつながった値（色々な容器と凍らせたインスタンスを順に 3000 段ずつ）を、再帰では足りない 4 MB のスタックで、コピー・スレッドへ送るコピー・
/// フリーズの解除・共有中のフラグ・解放のどれもできる（open_bugs.md の #59）。
#[test]
fn deeply_nested_values_do_not_need_a_deep_stack() {
    const EACH: usize = 3000;
    fn body() {
        let template = instance_any();
        let mut v = Value::Int(1);
        for i in 0..EACH * 7 {
            v = match i % 7 {
                0 => list(vec![v]),
                1 => dict(Value::Int(1), v),
                // キーの中（深いので、ハッシュは取り直せず引き継ぐ）
                2 => {
                    let mut d = DictData::new("Any".to_string(), "Any".to_string());
                    d.push_prehashed(7, Value::Tuple(ShRc::new(TupleData::new(vec![v]))), Value::Int(2));
                    Value::Dict(crate::interpreter::DictRef::new(d))
                }
                3 => Value::Set(crate::interpreter::SetRef::new(vec![v].into())),
                4 => Value::FrozenSet(ShRc::new(vec![v].into())),
                5 => Value::Tuple(ShRc::new(TupleData::new(vec![v]))),
                _ => {
                    let out = Interpreter::deep_copy_value(template.clone());
                    let Value::Instance(rc) = &out else { unreachable!() };
                    assert!(rc.borrow_mut().store_field(0, v, true));
                    Interpreter::freeze_instance(rc);
                    out
                }
            };
        }
        let source = levels(&v);
        // 7 種類の段に、キーの中のタプルが 1 段ずつ加わる
        assert_eq!(source.len(), EACH * 8);
        let kinds = |l: &[(&'static str, bool, usize)]| l.iter().map(|x| x.0).collect::<Vec<_>>();
        let frozen = |l: &[(&'static str, bool, usize)]| l.iter().filter(|x| x.1).count();
        let separate = |l: &[(&'static str, bool, usize)]| l.iter().zip(&source).all(|(a, b)| a.2 != b.2);

        for (copy, frozen_count) in [
            (Interpreter::deep_copy_value(v.clone()), EACH),
            (v.deep_clone(), EACH),
            (Interpreter::deep_copy_unfrozen(v.clone()), 0),
        ] {
            let got = levels(&copy);
            assert_eq!(kinds(&got), kinds(&source));
            assert_eq!(frozen(&got), frozen_count);
            assert!(separate(&got));
        }
        assert_eq!(frozen(&levels(&v)), EACH);
        // 深すぎる値は「共有している」とみなす（コピーするだけ）
        assert!(!Interpreter::is_unshared(&v, 1));
        assert!(!Interpreter::contains_python_object(&v));
        Interpreter::unfreeze_in_place(&v);
        assert_eq!(frozen(&levels(&v)), 0);
        v.mark_shared();
        let mut cur = v.clone();
        while let Some((inner, ..)) = one_level(&cur) {
            let marked = match &cur {
                Value::List(r) => r.is_shared(),
                Value::Dict(r) => r.is_shared(),
                Value::Set(r) => r.is_shared(),
                Value::Tuple(t) => t.is_shared(),
                Value::FrozenSet(t) => t.is_shared(),
                Value::Instance(r) => r.is_shared(),
                _ => unreachable!(),
            };
            assert!(marked);
            cur = inner;
        }
        // `cur` を捨てた後、`v` の最後の参照を捨てる
        drop((cur, v));
    }
    fn instance_any() -> Value {
        let interp = run_interp("class P:\n    mut x: Any\nmut p = P(0)\n");
        Interpreter::deep_copy_value(interp.get_val("p").unwrap())
    }
    std::thread::Builder::new().stack_size(4 * 1024 * 1024).spawn(body).unwrap().join().unwrap();
}
