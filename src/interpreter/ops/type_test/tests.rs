use super::*;
use crate::ast::{Accessibility, FieldKind, Stmt};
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
    let vs = vs.borrow().to_vec();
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

/// 覚える場所: 同じクラス → 空き → ポインタで決まる 1 つ。溢れたクラスの後も、残りの答えは変わらない。
#[test]
fn class_answers_are_kept_per_class() {
    let cls: Vec<crate::interpreter::ClassPtr> =
        (0..=TypeTest::WAYS).map(|i| crate::interpreter::ClassPtr::new_user(format!("C{i}"))).collect();
    let (first, extra) = (&cls[..TypeTest::WAYS], cls[TypeTest::WAYS]);
    let t = TypeTest::new(0, true);
    assert!(t.negated && cls.iter().all(|&c| t.class_code(c).is_none()));
    for (i, &c) in first.iter().enumerate() {
        t.remember_class(c, i as u32 % 2);
    }
    // 同じクラスは同じ場所を書き換える
    t.remember_class(first[1], TypeTest::BOUND);
    let codes = |t: &TypeTest| first.iter().map(|&c| t.class_code(c)).collect::<Vec<_>>();
    assert_eq!(codes(&t), [Some(0), Some(TypeTest::BOUND), Some(0), Some(1)]);
    // 空きが無ければ、ポインタで決まる 1 つを追い出す（ほかの答えは変わらない）
    t.remember_class(extra, TypeTest::YES);
    assert_eq!(t.class_code(extra), Some(TypeTest::YES));
    let after = codes(&t);
    let evicted: Vec<usize> = (0..TypeTest::WAYS).filter(|&i| after[i].is_none()).collect();
    assert_eq!(evicted.len(), 1, "exactly one class is evicted: {after:?}");
    let before = [Some(0), Some(TypeTest::BOUND), Some(0), Some(1)];
    assert!((0..TypeTest::WAYS).all(|i| evicted[0] == i || after[i] == before[i]), "{after:?}");
    t.forget();
    assert!(cls.iter().all(|&c| t.class_code(c).is_none()));
}

/// 名前で引いて決めた答えは、その名前の束縛が変わったら使わない。束縛の無い名前の答えは覚えない（後から protocol を定義できる）。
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
    bind(&mut interp, Value::Class(crate::interpreter::PtRef::new(foreign.clone())));
    assert!(interp.test_type(&t, &inst, "A"));
    assert_eq!(t.class_code(foreign.desc), Some(TypeTest::YES | TypeTest::BOUND));
    assert_eq!(interp.known_answer(&t, &inst), Some(true));
    // 同じ名前が別のクラスを指す
    bind(&mut interp, class_b.clone());
    assert_eq!(interp.known_answer(&t, &inst), None, "the binding changed");
    assert!(!interp.test_type(&t, &inst, "A"));
    assert_eq!(interp.known_answer(&t, &inst), Some(false));
    bind(&mut interp, Value::Class(crate::interpreter::PtRef::new(foreign.clone())));
    assert!(interp.test_type(&t, &inst, "A"));
    // クラスに束縛されていなければ覚えない
    bind(&mut interp, Value::Int(1));
    assert!(interp.test_type(&t, &inst, "A"), "the name alone decides");
    assert_eq!(interp.known_answer(&t, &inst), None);

    // 束縛の無い名前の答えは覚えない。protocol を定義すれば、その必須メンバーで決まる（組み込みの値の種類ごとの答えも覚える）
    let p = TypeTest::new(0, false);
    let known = |interp: &Interpreter| (interp.known_answer(&p, &a), interp.known_answer(&p, &Value::Int(1)));
    assert!(!interp.test_type(&p, &a, "HasA") && !interp.test_type(&p, &Value::Int(1), "HasA"));
    assert_eq!(known(&interp), (None, None));
    let define = |interp: &mut Interpreter, member: &str| {
        let field = Stmt::Field { name: member.into(), kind: FieldKind::Let, type_ann: "int".into(), default: None, access: Accessibility::Public, src: None };
        // 前の束縛を消す（最後に宣言した名前なので、ほかの名前の slot は変わらない。索引を消すと線形に引く）
        let globals = &mut interp.scopes[0];
        globals.slots.retain(|(n, _)| n != "HasA");
        globals.index = None;
        interp.exec_protocol_def("HasA", &[field]).expect("a protocol without decorators");
    };
    define(&mut interp, "a");
    assert!(interp.test_type(&p, &a, "HasA") && !interp.test_type(&p, &Value::Int(1), "HasA"));
    assert_eq!(known(&interp), (Some(true), Some(false)));
    // 同じ名前の別の protocol を定義し直す
    define(&mut interp, "__index__");
    assert_eq!(known(&interp), (None, None), "the binding changed");
    assert!(!interp.test_type(&p, &a, "HasA") && interp.test_type(&p, &Value::Int(1), "HasA"));
    assert_eq!(known(&interp), (Some(false), Some(true)));
}
