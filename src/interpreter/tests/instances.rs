// tests/instances.rs — インスタンスの不変性(let束縛)、freeze文、Self型、new_type のテスト。

use super::*;

// --- let-binding immutability for instances ---

/// let_instance_field_is_frozen のテスト。
#[test]
fn test_let_instance_field_is_frozen() {
    // let binding freezes all mut fields — direct field write must fail
    let src = concat!(
        "class Counter:\n",
        "    mut value: int = 0\n",
        "let c = Counter()\n",
        "c.value = 1\n",
    );
    assert!(run(src).is_err(), "assigning to a frozen field must fail");
}

/// let_instance_mut_method_forbidden のテスト。
#[test]
fn test_let_instance_mut_method_forbidden() {
    // let binding forbids calling methods with mut self
    let src = concat!(
        "class Counter:\n",
        "    mut value: int = 0\n",
        "    fn inc(mut self) -> None:\n",
        "        self.value = self.value + 1\n",
        "let c = Counter()\n",
        "c.inc()\n",
    );
    assert!(
        run(src).is_err(),
        "calling mut self method on let instance must fail"
    );
}

/// let_instance_immutable_method_allowed のテスト。
#[test]
fn test_let_instance_immutable_method_allowed() {
    // let binding still allows calling methods with (non-mut) self
    let src = concat!(
        "class Counter:\n",
        "    mut value: int = 5\n",
        "    fn get(self) -> int:\n",
        "        return self.value\n",
        "let c = Counter()\n",
        "let r = c.get()\n",
    );
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 5);
    } else {
        panic!("expected int 5");
    }
}

/// mut_instance_mut_method_allowed のテスト。
#[test]
fn test_mut_instance_mut_method_allowed() {
    // mut binding allows calling mut self methods normally
    let src = concat!(
        "class Counter:\n",
        "    mut value: int = 0\n",
        "    fn inc(mut self) -> None:\n",
        "        self.value = self.value + 1\n",
        "    fn get(self) -> int:\n",
        "        return self.value\n",
        "mut c = Counter()\n",
        "c.inc()\n",
        "c.inc()\n",
        "let r = c.get()\n",
    );
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 2);
    } else {
        panic!("expected int 2");
    }
}

/// let_instance_error_message_names_method のテスト。
#[test]
fn test_let_instance_error_message_names_method() {
    let src = concat!(
        "class Foo:\n",
        "    fn bar(mut self) -> None:\n",
        "        pass\n",
        "let f = Foo()\n",
        "f.bar()\n",
    );
    let err = run(src).expect_err("should fail");
    assert!(
        err.contains("bar"),
        "error should mention method name, got: {err}"
    );
    assert!(
        err.contains("immutable"),
        "error should mention immutable, got: {err}"
    );
}

// --- freeze statement ---

/// freeze_makes_variable_immutable のテスト。
#[test]
fn test_freeze_makes_variable_immutable() {
    // After freeze, reassigning the variable itself must fail
    let src = concat!(
        "class Foo:\n",
        "    mut x: int = 0\n",
        "mut f = Foo()\n",
        "freeze f\n",
        "f = Foo()\n", // reassign the variable
    );
    assert!(run(src).is_err(), "reassigning a frozen variable must fail");
}

/// freeze_freezes_instance_fields のテスト。
#[test]
fn test_freeze_freezes_instance_fields() {
    // After freeze, writing to a mut field must fail
    let src = concat!(
        "class Foo:\n",
        "    mut x: int = 0\n",
        "mut f = Foo()\n",
        "freeze f\n",
        "f.x = 1\n",
    );
    assert!(run(src).is_err(), "writing to a frozen field must fail");
}

/// freeze_forbids_mut_self_methods のテスト。
#[test]
fn test_freeze_forbids_mut_self_methods() {
    // After freeze, calling a mut self method must fail
    let src = concat!(
        "class Counter:\n",
        "    mut value: int = 0\n",
        "    fn inc(mut self) -> None:\n",
        "        self.value = self.value + 1\n",
        "mut c = Counter()\n",
        "freeze c\n",
        "c.inc()\n",
    );
    assert!(
        run(src).is_err(),
        "calling mut self method on frozen instance must fail"
    );
}

/// freeze_allows_immutable_methods のテスト。
#[test]
fn test_freeze_allows_immutable_methods() {
    // After freeze, calling a (non-mut) self method must still work
    let src = concat!(
        "class Counter:\n",
        "    mut value: int = 5\n",
        "    fn get(self) -> int:\n",
        "        return self.value\n",
        "mut c = Counter()\n",
        "freeze c\n",
        "let r = c.get()\n",
    );
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 5);
    } else {
        panic!("expected int 5");
    }
}

/// freeze_calls_dunder_freeze のテスト。
#[test]
fn test_freeze_calls_dunder_freeze() {
    // freeze must call __freeze__ on the instance before freezing
    let src = concat!(
        "class Tracked:\n",
        "    mut value: int = 0\n",
        "    mut frozen_at: int = 0\n",
        "    fn __freeze__(mut self) -> None:\n",
        "        self.frozen_at = self.value + 10\n",
        "mut t = Tracked()\n",
        "t.value = 3\n",
        "freeze t\n",
        "let r = t.frozen_at\n",
    );
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 13, "expected frozen_at == value + 10 == 13");
    } else {
        panic!("expected int 13");
    }
}

/// freeze_on_let_variable_errors のテスト。
#[test]
fn test_freeze_on_let_variable_errors() {
    // freeze on an already-immutable variable must fail
    let src = concat!(
        "class Foo:\n",
        "    mut x: int = 0\n",
        "let f = Foo()\n",
        "freeze f\n",
    );
    assert!(run(src).is_err(), "freeze on a let variable must fail");
}

/// freeze_on_undefined_variable_errors のテスト。
#[test]
fn test_freeze_on_undefined_variable_errors() {
    assert!(
        run("freeze x\n").is_err(),
        "freeze on undefined variable must fail"
    );
}

// --- Self type ---

/// self_type_as_constructor_in_method のテスト。
#[test]
fn test_self_type_as_constructor_in_method() {
    // Self(...) inside a method creates a new instance of the same class.
    let src = concat!(
        "class Point:\n",
        "    mut x: int\n",
        "    mut y: int\n",
        "    fn zero(self) -> Self:\n",
        "        return Self(0, 0)\n",
        "mut p = Point(3, 4)\n",
        "mut z = p.zero()\n",
        "let r = z.x\n",
    );
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 0, "Self() should construct a new instance");
    } else {
        panic!("expected int 0");
    }
}

/// self_type_in_return_annotation のテスト。
#[test]
fn test_self_type_in_return_annotation() {
    // `-> Self` is a valid return type annotation inside a class method.
    let src = concat!(
        "class Box:\n",
        "    mut value: int\n",
        "    fn copy(self) -> Self:\n",
        "        return Self(self.value)\n",
        "let b = Box(42)\n",
        "let c = b.copy()\n",
        "let r = c.value\n",
    );
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 42, "Self() copy should preserve value");
    } else {
        panic!("expected int 42");
    }
}

/// self_type_in_param_annotation のテスト。
#[test]
fn test_self_type_in_param_annotation() {
    // `other: Self` is a valid parameter type annotation inside a class method.
    let src = concat!(
        "class Pair:\n",
        "    mut value: int\n",
        "    fn add(self, other: Self) -> int:\n",
        "        return self.value + other.value\n",
        "let a = Pair(10)\n",
        "let b = Pair(20)\n",
        "let r = a.add(b)\n",
    );
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 30);
    } else {
        panic!("expected int 30");
    }
}

/// self_type_outside_class_is_parse_error のテスト。
#[test]
fn test_self_type_outside_class_is_parse_error() {
    // `Self` used outside a class or trait must produce a parse error.
    let tokens = crate::lexer::Lexer::new("fn foo() -> Self:\n    pass\n", "").tokenize();
    let result = crate::parser::Parser::new(tokens, None).parse_program();
    assert!(
        result.is_err(),
        "Self outside class/trait must be a parse error"
    );
    assert!(
        result.unwrap_err().contains("'Self'"),
        "error should mention 'Self'"
    );
}

/// self_type_in_expression_outside_class_is_parse_error のテスト。
#[test]
fn test_self_type_in_expression_outside_class_is_parse_error() {
    // `Self` as an expression outside a class must produce a parse error.
    let tokens = crate::lexer::Lexer::new("Self(42)\n", "").tokenize();
    let result = crate::parser::Parser::new(tokens, None).parse_program();
    assert!(
        result.is_err(),
        "Self expression outside class/trait must be a parse error"
    );
}

/// trait_field_write_via_method のテスト。
#[test]
fn test_trait_field_write_via_method() {
    // A class method writes to a trait field using TraitAccess assignment.
    let src = concat!(
        "trait HasCount:\n",
        "    mut count: int\n",
        "class Counter(HasCount):\n",
        "    fn increment(mut self) -> None:\n",
        "        self::HasCount.count = self::HasCount.count + 1\n",
        "    fn get(self) -> int:\n",
        "        return self::HasCount.count\n",
        "mut c = Counter(0)\n", // mut: instance will be mutated via increment()
        "c.increment()\n",
        "c.increment()\n",
        "let r = c.get()\n",
    );
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 2);
    } else {
        panic!("expected int 2");
    }
}

// --- new_type ---

/// new_type_class_copy_same_behavior のテスト。
#[test]
fn test_new_type_class_copy_same_behavior() {
    // new_type creates a structurally identical class — field access and methods work.
    let src = concat!(
        "class Meters:\n",
        "    mut value: int\n",
        "    fn get(self) -> int:\n",
        "        return self.value\n",
        "new_type Kilometers: Meters\n",
        "let km = Kilometers(42)\n",
        "let r = km.get()\n",
    );
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 42);
    } else {
        panic!("expected 42");
    }
}

/// new_type_instances_are_distinct のテスト。
#[test]
fn test_new_type_instances_are_distinct() {
    // new_type gives a different class name — class name of instance is distinct.
    let src = concat!(
        "class Meters:\n",
        "    mut value: int\n",
        "new_type Kilometers: Meters\n",
        "let m = Meters(1)\n",
        "let km = Kilometers(2)\n",
        "let mv = m.value\n",
        "let kmv = km.value\n",
    );
    if let (Value::Int(mv), Value::Int(kmv)) = (run_get(src, "mv"), run_get(src, "kmv")) {
        assert_eq!(mv, 1);
        assert_eq!(kmv, 2);
    } else {
        panic!("expected ints");
    }
}

/// new_type_primitive_wrapper のテスト。
#[test]
fn test_new_type_primitive_wrapper() {
    // new_type from a primitive type creates a wrapper class with .value field.
    let src = concat!(
        "new_type Meters: int\n",
        "let m = Meters(100)\n",
        "let v = m.value\n",
    );
    if let Value::Int(n) = run_get(src, "v") {
        assert_eq!(n, 100);
    } else {
        panic!("expected 100");
    }
}

/// new_type_self_resolves_to_new_type のテスト。
#[test]
fn test_new_type_self_resolves_to_new_type() {
    // When a method inherited via new_type calls Self(...), it creates an instance
    // of the new_type's class, not the original.
    let src = concat!(
        "class Meters:\n",
        "    mut value: int\n",
        "    fn double(self) -> Self:\n",
        "        return Self(self.value * 2)\n",
        "new_type Kilometers: Meters\n",
        "let km = Kilometers(5)\n",
        "let km2 = km.double()\n",
        "let r = km2.value\n",
    );
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 10);
    } else {
        panic!("expected 10");
    }
}

/// new_type_const_is_parse_error のテスト。
#[test]
fn test_new_type_const_is_parse_error() {
    // Reassigning a new_type binding is a parse error.
    let src = concat!(
        "class Foo:\n",
        "    mut x: int\n",
        "new_type Bar: Foo\n",
        "Bar = Foo\n",
    );
    let tokens = crate::lexer::Lexer::new(src, "").tokenize();
    let result = crate::parser::Parser::new(tokens, None).parse_program();
    assert!(
        result.is_err(),
        "expected parse error when reassigning a new_type binding"
    );
}


/// クラスの宣言から静的に求めた raw レイアウト（コンパイル済みコードが使う・copy_alloc_speed_plan.md 8-2）が、実行時の
/// クラスと一致する: 持つ・持たないの判定が同じで、持つクラスは名前・位置・幅・`mut` かの表が実行時のクラスに合う
/// （`matches_direct_desc`。ポインタを返すコールバックが確かめるのと同じ照合）。private のフィールドを持つクラスも同じレイアウトで、
/// 直接の経路の対象になる（アクセスは型検査が確かめる・object_memory_plan.md 3-25 の ⅰ）。
#[test]
fn test_static_class_layout_matches_runtime_class() {
    use crate::interpreter::value::{direct_field_info, static_class_layout};
    let src = "trait Named:
    fn label(let self) -> str:
        return \"n\"
class Plain:
    mut x: float
    let id: int
    mut small: int8
    mut wide: uint32
    mut ratio: float32
    const LIMIT: int = 3
    static mut count: int = 0
    fn sum(let self) -> float:
        return self.x
class WithStr:
    mut x: float
    mut name: str
class WithTrait(Named):
    mut x: float
    fn label(let self) -> str:
        return \"t\"
class Hidden:
    mut x: float
    private:
    mut secret: int
class Empty:
    fn f(let self) -> int:
        return 1
";
    let (stmts, mut interp) = prepare(src).expect("parse");
    for stmt in &stmts {
        interp.exec(stmt).expect("run");
    }
    let mut seen = Vec::new();
    for st in &stmts {
        let Stmt::ClassDef { name, bases, body, .. } = st else { continue };
        let cls = match interp.get_val(name) {
            Some(Value::Class(c)) => c,
            other => panic!("expected class {name}, got {other:?}"),
        };
        let stat = static_class_layout(bases, body);
        assert_eq!(stat.is_some(), cls.raw_layout.is_some(), "class {name}: static and runtime disagree");
        if stat.is_some() {
            assert!(static_desc_agrees(&cls, stat.as_ref(), None, body), "class {name}: the static descriptor disagrees");
        }
        let matches = stat.as_ref().is_some_and(|s| {
            let table: Vec<(&str, u64)> = s
                .fields
                .iter()
                .zip(&s.layout.fields)
                .map(|((n, m), d)| (n.as_str(), direct_field_info(*d, *m)))
                .collect();
            cls.matches_direct_desc(name, &table)
        });
        seen.push((name.as_str(), stat.is_some(), matches));
    }
    assert_eq!(
        seen,
        [
            ("Plain", true, true),
            ("WithStr", false, false),
            ("WithTrait", false, false),
            ("Hidden", true, true),
            ("Empty", false, false),
        ]
    );
}

/// クラスの宣言から静的に求めたスロットのレイアウト（コンパイル済みコードが使う・object_memory_plan.md 3-1 の ⅰ）が、実行時のクラスのスロットの
/// 並びと一致する（`matches_direct_desc`。ポインタを返すコールバックが確かめるのと同じ照合）。フィールドの型の名前が Arrow のクラスかは、
/// 定義の時点の束縛で決まる: 前に定義したクラスはポインタのスロット、後に定義するクラス・trait・組み込みのクラスは `Value` のスロット。
/// raw レイアウトのクラスは対象外（フィールドの無い trait だけなら数だけでもスロットのレイアウト・3-4 の ⅱ）。private のフィールドを持つクラス
/// （3-25 の ⅰ）と、フィールドを持つ trait・組み込みの `Error` を実装するクラス（trait のフィールドが基の順に
/// 先頭・3-25 の ⅱ）も直接の経路の対象になる。2 つの trait が同じ名前のフィールドを持つクラスは対象外（実行時は別々のスロット・open_bugs.md #43・
/// 3-24 の ⅸ で直した。以前は静的なレイアウトが 1 つのスロットに畳み、表が合わなかった）。
#[test]
fn test_static_slot_layout_matches_runtime_class() {
    use crate::interpreter::value::{direct_slot_field_info, static_slot_layout, FieldTypeName};
    let src = "trait Named:
    fn label(let self) -> str:
        return \"n\"
class Vec3:
    mut x: float
    mut y: float
class Body:
    mut name: str
    mut pos: Vec3
    mut mass: float
    let hits: int
    mut alive: bool
    mut trail: list[float]
    mut tags: dict[str, int]
    mut later: Later
    mut named: Named
    mut err: ValueError
    mut any: Any
    mut maybe: Union[int, str]
    const LIMIT: int = 3
    static mut count: int = 0
class Later:
    mut v: Vec3
    mut b: Body
class OnlyValues:
    mut a: Any
    mut b: tuple[int, int]
class WithTrait(Named):
    mut name: str
    fn label(let self) -> str:
        return \"t\"
class Hidden:
    mut name: str
    private:
    mut secret: int
trait HasId:
    mut id: int
class WithFieldTrait(HasId):
    mut name: str
class WithTraitNums(Named):
    mut x: float
    mut n: int
class WithDefault:
    mut n: int = 3
    mut name: str
trait HasTag:
    mut tag: str
    let born: float
class TwoTraits(HasTag, HasId):
    mut x: float
    mut pos: Vec3
class Boom(Error):
    mut why: str
    mut n: int
class BoomId(Error, HasId, Named):
    mut why: str
class OnlyTraitFields(HasId):
    pass
trait HasHp:
    mut hp: int
trait AlsoHp:
    mut hp: int
class SameName(HasHp, AlsoHp):
    mut tag: str
    fn __init__(mut self, let tag: str) -> None:
        self::HasHp.hp = 1
        self::AlsoHp.hp = 2
        self.tag = tag
";
    let (stmts, mut interp) = prepare(src).expect("parse");
    for stmt in &stmts {
        interp.exec(stmt).expect("run");
    }
    let mut defined: Vec<String> = Vec::new();
    let mut seen = Vec::new();
    let trait_fields = crate::interpreter::value::static_trait_fields(&stmts);
    for st in &stmts {
        let Stmt::ClassDef { name, bases, body, .. } = st else { continue };
        let cls = match interp.get_val(name) {
            Some(Value::Class(c)) => c,
            other => panic!("expected class {name}, got {other:?}"),
        };
        let stat = static_slot_layout(bases, body, &trait_fields, |n| {
            if defined.iter().any(|d| d == n) { FieldTypeName::ArrowClass } else { FieldTypeName::Other }
        });
        defined.push(name.clone());
        if stat.is_some() {
            assert!(static_desc_agrees(&cls, None, stat.as_ref(), body), "class {name}: the static descriptor disagrees");
        }
        let matches = stat.as_ref().is_some_and(|s| {
            let table: Vec<(&str, u64)> = s
                .fields
                .iter()
                .zip(&s.slots)
                .map(|((n, m), d)| (n.as_str(), direct_slot_field_info(*d, *m)))
                .collect();
            cls.matches_direct_desc(name, &table)
        });
        seen.push((name.as_str(), stat.is_some(), matches));
    }
    assert_eq!(
        seen,
        [
            ("Vec3", false, false),
            ("Body", true, true),
            ("Later", true, true),
            ("OnlyValues", true, true),
            ("WithTrait", true, true),
            ("Hidden", true, true),
            ("WithFieldTrait", true, true),
            ("WithTraitNums", true, true),
            ("WithDefault", true, true),
            ("TwoTraits", true, true),
            ("Boom", true, true),
            ("BoomId", true, true),
            ("OnlyTraitFields", true, true),
            ("SameName", false, false),
        ]
    );
}

/// モジュールの例外のクラス（組み込みの `Error` を実装する）の、宣言から静的に求めた型記述子（object_memory_plan.md 3-20 の ⅵ）が、実行時の
/// `class` の定義が作った型記述子と同じフラグ・レイアウト・スロットのレイアウトか（`Error` のフィールドが先・自分のフィールドの種類・既定値のフラグ・フィールドの無い
/// trait を一緒に実装する形）。`Error` を基に持たないクラス・フィールドを持つ trait を一緒に実装するクラスは対象外。
#[test]
fn test_static_exception_desc_matches_runtime_class() {
    use crate::interpreter::value::{static_exception_desc, FieldTypeName};
    let src = "trait Named:
    fn label(let self) -> str:
        return \"n\"
trait HasId:
    mut id: int
class Vec3:
    mut x: float
class Plain(Error):
    pass
class WithNum(Error):
    mut num: int
class Rich(Error, Named):
    let tag: str
    mut pos: Vec3
    mut later: Later
    mut xs: list[float]
    mut k: float = 1.0
    const LIMIT: int = 3
    fn label(let self) -> str:
        return \"r\"
class Later:
    mut v: float
class WithId(Error, HasId):
    mut n: int
class NotErr(Named):
    mut n: int
";
    let (stmts, mut interp) = prepare(src).expect("parse");
    for stmt in &stmts {
        interp.exec(stmt).expect("run");
    }
    let mut defined: Vec<String> = Vec::new();
    let mut seen = Vec::new();
    for st in &stmts {
        let Stmt::ClassDef { name, bases, body, .. } = st else { continue };
        let Some(Value::Class(cls)) = interp.get_val(name) else { panic!("expected class {name}") };
        let stat = static_exception_desc(bases, body, |b| b == "Named", |n| {
            if defined.iter().any(|d| d == n) { FieldTypeName::ArrowClass } else { FieldTypeName::Other }
        });
        defined.push(name.clone());
        if let Some(d) = &stat {
            let rt = cls.desc.desc();
            let want = (d.flags, u64::from(d.shape.inst_flags), d.shape.words as u64, d.shape.slots as u64, d.shape.ext as u64);
            assert_eq!((rt.flags, rt.inst_flags, rt.words, rt.slots, rt.ext), want, "class {name}");
            assert_eq!(rt.slot_list(), &d.slots[..], "class {name}");
        }
        seen.push((name.as_str(), stat.is_some()));
    }
    assert_eq!(
        seen,
        [("Vec3", false), ("Plain", true), ("WithNum", true), ("Rich", true), ("Later", false), ("WithId", false), ("NotErr", false)]
    );
}

/// 宣言から静的に求めたクラスの型記述子（`.arc` の DLL が出す・object_memory_plan.md 3-19 の ⅲ）が、実行時の `class` の定義が作った型記述子と
/// 同じフラグ・レイアウト・スロットのレイアウトか。
fn static_desc_agrees(
    cls: &crate::interpreter::value::ClassValue,
    raw: Option<&crate::interpreter::value::StaticRawClass>,
    slot: Option<&crate::interpreter::value::StaticSlotClass>,
    body: &[Stmt],
) -> bool {
    let Some(d) = crate::interpreter::value::static_class_desc(raw, slot, body) else { return false };
    let rt = cls.desc.desc();
    let want = (d.flags, u64::from(d.shape.inst_flags), d.shape.words as u64, d.shape.slots as u64, d.shape.ext as u64);
    (rt.flags, rt.inst_flags, rt.words, rt.slots, rt.ext) == want && rt.slot_list() == &d.slots[..] && rt.agrees_with(rt.name(), cls, rt.ancestor_list())
}
