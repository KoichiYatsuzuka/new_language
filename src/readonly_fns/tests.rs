use super::analyze;
use crate::lexer::Lexer;
use crate::parser::Parser;

fn names(source: &str) -> Vec<String> {
    let tokens = Lexer::new(source, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    analyze(&stmts).sorted_names().into_iter().map(str::to_string).collect()
}

const CLASS_V: &str = "class V:\n    mut x: int\n";

/// 読むだけと判定するもの・しないものの表（copy_alloc_speed_plan.md 4-2）。
#[test]
fn verdicts() {
    let src = format!(
        "{CLASS_V}
    fn get(let self) -> int:
        return self.x
    fn add(let self, let o: V) -> int:
        return self.x + o.get()
    fn set(mut self, let v: int) -> None:
        self.x = v
    fn me(let self) -> V:
        return self
    fn same(let self, let o: V) -> bool:
        return self === o
    fn poke(let self, mut o: V) -> int:
        o.x = 1
        return self.x

fn total(let vs: list[V]) -> int:
    mut s = 0
    for v in vs:
        s += v.get()
    return s

fn grows(let vs: list[V]) -> int:
    mut ys = vs
    ys.append(V(1))
    return len(ys)

fn calls_value(let f: int, let v: V) -> int:
    return f(v)

mut counter = 0
fn bumps(let v: V) -> int:
    counter = counter + 1
    return v.x
"
    );
    assert_eq!(names(&src), ["add", "get", "total"]);
}

/// 自分の `mut` 仮引数だけを書き換える関数（4-6）。
#[test]
fn confined_writers() {
    let src = format!(
        "{CLASS_V}
    fn bump(mut self, let o: V) -> None:
        self.x = self.x + o.x
    fn leak(mut self, let o: V) -> V:
        self.x = o.x
        return o
    fn get(let self) -> int:
        return self.x

mut total = 0
fn tally(mut v: V) -> None:
    v.x = 0
    total = total + 1
"
    );
    let tokens = Lexer::new(&src, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let r = analyze(&stmts);
    // パーサが合成した `__init__`（`self.x = x` だけ）も入る
    assert_eq!(r.sorted_confined(), ["__init__", "bump"]);
    assert!(r.is_confined_writer("get") && r.is_confined_writer("bump") && !r.is_confined_writer("tally"));
}

/// 同じ名前の定義が 1 つでも外れれば、その名前は入らない。
#[test]
fn same_name_is_closed_over_every_definition() {
    let src = "class A:\n    mut k: int\n    fn read(let self) -> int:\n        return self.k\n\
                   class B:\n    mut k: int\n    fn read(mut self) -> int:\n        self.k = 0\n        return self.k\n\
                   fn use_a(let a: A) -> int:\n    return a.read()\n";
    assert!(names(src).is_empty());
}

/// 読むだけでない特殊メソッドがあれば、どの関数も入れない（演算子が何を呼ぶかは名前から分からない）。
#[test]
fn impure_special_method_clears_everything() {
    let ok = format!("{CLASS_V}    fn get(let self) -> int:\n        return self.x\n    fn __str__(let self) -> str:\n        return str(self.x)\n");
    assert_eq!(names(&ok), ["__str__", "get"]);
    let bad = format!("{CLASS_V}    fn get(let self) -> int:\n        return self.x\n    fn __str__(mut self) -> str:\n        self.x = 0\n        return str(self.x)\n");
    assert!(names(&bad).is_empty());
}

/// 数だけのクラスの生成と、それを返す関数（speed_plan.md 2-6）。受けた値・その一部を返す関数、数だけでないクラス、
/// 利用者の `__init__` のあるクラス、別名・ほかの束縛に使われた名前は今までどおり除く。
#[test]
fn new_objects_of_scalar_classes() {
    let src = "\
class V:
    mut x: float
    let tag: str
    const K: int = 1
    fn __add__(let self, let o: V) -> V:
        return V(self.x + o.x, self.tag)
    fn me(let self) -> V:
        return self
    fn either(let self, let o: V) -> V:
        if o.x > 0.0:
            return V(1.0, \"e\")
        return o
    fn half(let self) -> float:
        let h = V(self.x * 0.5, self.tag)
        return h.x
    fn named(let self) -> V:
        let v = V(self.x, self.tag)
        return v

class Holds:
    mut v: V

class Own:
    mut x: float
    fn __init__(mut self, let x: float) -> None:
        self.x = x * 2.0

class Wide:
    mut a: Any

fn boxed(let v: V) -> Holds:
    return Holds(v)
fn own(let v: V) -> float:
    let o = Own(v.x)
    return o.x
fn wide(let v: V) -> float:
    let w = Wide(v)
    return v.x
fn chained(let v: V) -> V:
    return V(v.half(), v.tag)
fn hidden(let V: function[let float, let str]->float, let o: Own) -> float:
    return V(o.x, \"\")
fn mixed(let v: V) -> V:
    return v + v
";
    assert_eq!(names(src), ["__add__", "chained", "half"]);
    // 演算子が読むだけでなければ、全部が外れる
    let bad = src.replace("return V(self.x + o.x, self.tag)", "return o");
    assert_eq!(names(&bad), [""; 0]);
    // 名前が最上位で別の値にも束縛されている（別のファイルの `V` でも、どの `V(..)` か決まらない）
    let rebound = format!("{src}\nlet other = boxed\n").replace("fn chained(let v: V) -> V:\n    return V(v.half(), v.tag)", "fn chained(let v: V) -> float:\n    return other(v)");
    assert_eq!(names(&rebound), ["__add__", "half"]);
    let alias = "class V:\n    mut x: float\n    fn get(let self) -> float:\n        return self.x\n\
        fn read(let v: V) -> float:\n    return v.get()\n\
        fn poke(mut v: V) -> float:\n    v.x = 0.0\n    return v.x\n\
        let get2 = poke\n\
        fn uses(let v: V) -> float:\n    return get2(v) + read(v)\n";
    assert_eq!(names(alias), ["get", "read"]);
    let renamed = alias.replace("let get2 = poke\n", "").replace("get2(v)", "read(v)").replace("fn uses", "let read = poke\nfn uses");
    assert_eq!(names(&renamed), ["get", "read"], "`read(..)` in a module that also binds `read` is not known");
    // 同じ名前の別のクラス（利用者の `__init__`）があれば、その名前は数だけのクラスではない
    let shadow = "class V:\n    mut x: float\nclass W:\n    mut x: float\n    fn __init__(mut self, let x: float) -> None:\n        self.x = x\n\
        fn a(let o: V) -> V:\n    return V(o.x)\nfn b(let o: W) -> W:\n    return W(o.x)\n";
    assert_eq!(names(shadow), ["a"]);
    for (decl, why) in [
        ("class V[T]:\n    mut x: float\n", "template"),
        ("trait T:\n    fn t(let self) -> int:\n        ...\nclass V(T):\n    mut x: float\n    fn t(let self) -> int:\n        return 1\n", "base"),
        ("class V:\n    mut x: list[float]\n", "a list"),
        ("class V:\n    mut x: V\n", "an instance"),
        ("class V:\n    mut x: Option[float]\n", "an option"),
    ] {
        let src = format!("{decl}fn f(let o: int) -> V:\n    return V(1.0)\n");
        assert!(!names(&src).contains(&"f".to_string()), "{why}");
    }
}
