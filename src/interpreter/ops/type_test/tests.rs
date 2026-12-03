use super::*;
use crate::interpreter::tests::run_interp;

/// 同じ場所に色々な値を 2 回ずつ通しても、毎回判定する `value_is_type` と同じ答え（覚える数より多いクラスも）。
#[test]
fn remembered_answers_agree_with_the_rule() {
    let interp = run_interp(
        "trait T:
    mut t: int
class A(T):
    mut a: int
class B(T):
    mut a: int
class C:
    mut a: int
class D:
    mut a: int
class E:
    fn __call__(self) -> int:
        return 1
enum Color:
    RED
class Box[X]:
    mut x: X
    fn __init__(mut self, let x: X) -> None:
        self.x = x
protocol HasA:
    mut a: int
let vs: list[Any] = [A(1, 1), B(1, 1), C(1), D(1), E(), Color.RED, Box[int](1), Box[str](\"s\"), KeyError(\"k\"), 1, 1.5, \"s\", True, None, [1], (1,), {1}, {1: 1}, b\"b\", frozenset([1]), uint(3), range, A]
",
    );
    let Some(Value::List(vs)) = interp.get_val("vs") else { panic!("vs") };
    let vs = vs.borrow().clone();
    let names = [
        "A", "B", "C", "D", "E", "T", "Color", "Box", "Box[int]", "HasA", "KeyError", "LookupError", "Exception", "Sized", "object", "Any",
        "function", "int", "uint", "float", "str", "bool", "None", "list", "list[int]", "dict", "set", "frozenset", "tuple", "bytes", "a.B", "Nothing",
    ];
    let mut remembered = 0;
    for (i, name) in names.iter().enumerate() {
        let t = TypeTest::new(i as u32, false);
        for turn in 0..3 {
            for v in &vs {
                assert_eq!(interp.test_type(&t, v, name), interp.value_is_type(v, name), "{v:?} is {name} (turn {turn})");
                remembered += interp.known_answer(&t, v).is_some() as usize;
            }
        }
    }
    assert!(remembered > 900, "most answers are remembered ({remembered})");
}

/// 覚える場所: 同じクラス → 空き → 番号で決まる 1 つ。溢れたクラスの後も、残りの答えは変わらない。
#[test]
fn class_answers_are_kept_per_class() {
    let t = TypeTest::new(0, true);
    assert!(t.negated && (1..9).all(|id| t.class_code(id).is_none()));
    for id in 1..=TypeTest::WAYS as u32 {
        t.remember_class(id, id % 2);
    }
    t.remember_class(2, TypeTest::BOUND);
    assert_eq!([1, 2, 3, 4].map(|id| t.class_code(id)), [Some(1), Some(TypeTest::BOUND), Some(1), Some(0)]);
    t.remember_class(9, TypeTest::YES);
    assert_eq!([1, 2, 3, 4, 9].map(|id| t.class_code(id)), [Some(1), None, Some(1), Some(0), Some(TypeTest::YES)]);
    t.forget();
    assert!((1..10).all(|id| t.class_code(id).is_none()));
}

/// 名前で引いて決めた答えは、その名前の束縛が変わったら使わない。protocol が増えたら全部忘れる。
#[test]
fn answers_are_dropped_when_the_binding_changes() {
    let mut interp = run_interp("class A:\n    mut a: int\nclass B:\n    mut a: int\nlet a = A(1)\nlet n = 1\n");
    let get = |interp: &Interpreter, name: &str| interp.get_val(name).unwrap();
    let (a, class_b) = (get(&interp, "a"), get(&interp, "B"));
    // 別のモジュールのクラスにする（`TypeAnswer::Bound`）
    let Value::Class(class_a) = get(&interp, "A") else { panic!("A") };
    let mut foreign = (*class_a).deep_clone();
    foreign.module_name = Some(Rc::from("other"));
    let foreign = Rc::new(foreign);
    let inst = Value::Instance(crate::interpreter::InstRef::new(crate::interpreter::InstanceData::new_empty(foreign.clone(), 0)));
    let bind = |interp: &mut Interpreter, v: Value| drop(interp.scopes[0].insert("A".to_string(), Var::Immutable(v)));

    let t = TypeTest::new(0, false);
    bind(&mut interp, Value::Class(foreign.clone()));
    assert!(interp.test_type(&t, &inst, "A"));
    assert_eq!(t.class_code(foreign.class_id), Some(TypeTest::YES | TypeTest::BOUND));
    assert_eq!(interp.known_answer(&t, &inst), Some(true));
    // 同じ名前が別のクラスを指す
    bind(&mut interp, class_b.clone());
    assert_eq!(interp.known_answer(&t, &inst), None, "the binding changed");
    assert!(!interp.test_type(&t, &inst, "A"));
    assert_eq!(interp.known_answer(&t, &inst), Some(false));
    bind(&mut interp, Value::Class(foreign.clone()));
    assert!(interp.test_type(&t, &inst, "A"));
    // クラスに束縛されていなければ覚えない
    bind(&mut interp, Value::Int(1));
    assert!(interp.test_type(&t, &inst, "A"), "the name alone decides, as before");
    assert_eq!(interp.known_answer(&t, &inst), None);

    // protocol が増えたら忘れる（同じ名前の protocol なら答えが変わる）
    let p = TypeTest::new(0, false);
    assert!(!interp.test_type(&p, &a, "HasA") && !interp.test_type(&p, &Value::Int(1), "HasA"));
    assert_eq!((interp.known_answer(&p, &a), interp.known_answer(&p, &Value::Int(1))), (Some(false), Some(false)));
    interp.protocol_required_members.insert("HasA".to_string(), vec!["a".to_string()]);
    assert!(interp.test_type(&p, &a, "HasA") && !interp.test_type(&p, &Value::Int(1), "HasA"));
    assert_eq!((interp.known_answer(&p, &a), interp.known_answer(&p, &Value::Int(1))), (None, None), "protocols are not remembered");
}
