// llvm_codegen/spec_tests.rs — trait / protocol の仮引数の具体化（object_memory_plan.md 3-4 の ⅰ・`spec.rs`）の生成 IR の単体テスト。
// 値が元の関数と同じかは gate/ffi/native_spec.ar が確かめる。

use super::generate_llvm_module;
use crate::lexer::Lexer;
use crate::parser::Parser;

/// `src` を型検査して生成した IR と、公開の表の名前。
fn ir_and_exports(src: &str) -> (String, Vec<String>) {
    let tokens = Lexer::new(src, "").tokenize();
    let mut stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let (ir, exports) = generate_llvm_module(&stmts, &annotations).expect("eligible functions");
    (ir, exports.into_iter().map(|e| e.name).collect())
}

/// 関数 `sym` の本体（`define` の行から `}` の前まで）。
fn body_of(ir: &str, sym: &str) -> String {
    let pat = format!("@{sym}(");
    let lines: Vec<&str> = ir.lines().skip_while(|l| !(l.starts_with("define ") && l.contains(&pat))).collect();
    assert!(!lines.is_empty(), "{sym} is defined:\n{ir}");
    lines.into_iter().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
}

const SHAPES: &str = "trait Shape:
    fn area(let self) -> float:
        ...

protocol HasArea:
    fn area(let self) -> float:
        ...

class Square(Shape):
    mut w: float

    fn area(let self) -> float:
        return self.w * self.w

class Circle(Shape):
    mut r: float

    fn area(let self) -> float:
        return 3.0 * self.r * self.r
";

/// 引数のクラスが静的に分かる呼び出しは、仮引数をそのクラスにした変種を呼ぶ。変種は VM との境界（`_tl`）にも公開の表にも出さず、
/// 引数の型が trait のままの呼び出しと VM からの呼び出しは元の関数を通る。protocol の仮引数も同じ。
#[test]
fn calls_with_known_classes_call_the_specialized_variant() {
    let src = format!(
        "{SHAPES}
fn total(let s: Shape, let n: int) -> float:
    mut acc = 0.0
    mut i = 0
    while i < n:
        acc += s.area()
        i += 1
    return acc

fn twice(let p: HasArea) -> float:
    return p.area() * 2.0

fn drive() -> float:
    let sq = Square(2.0)
    let anything: Shape = sq
    return total(sq, 3) + total(Circle(1.0), 2) + total(anything, 1) + twice(sq)
"
    );
    let (ir, exports) = ir_and_exports(&src);
    for sym in ["total$as.Square_impl", "total$as.Circle_impl", "twice$as.Square_impl", "total_impl", "twice_impl"] {
        assert!(ir.contains(&format!("@{sym}(")), "{sym}:\n{ir}");
    }
    let drive = body_of(&ir, "drive_impl");
    // 変種はポインタを渡せれば `_pre`、渡せなければ `_impl`（3-4 の ⅱ）
    for (callee, n) in [("total$as.Square_", 1), ("total$as.Circle_", 1), ("total_impl", 1), ("twice$as.Square_", 1)] {
        assert_eq!(drive.matches(&format!("@{callee}")).count(), n, "{callee}:\n{drive}");
    }
    // 変種は `s.area()` をクラスを確かめずに直接呼ぶ（元の関数はレシーバのクラスを確かめる）
    let spec = body_of(&ir, "total$as.Square_fast");
    assert!(spec.contains("@Square__area_fast("), "{spec}");
    assert!(body_of(&ir, "total_impl").contains("i32 64\n") || body_of(&ir, "total_impl").contains(", i32 64"), "the original keeps the guard");
    assert!(!ir.contains("$as.Square_tl(") && !ir.contains("$as.Circle_tl("), "{ir}");
    assert!(exports.iter().all(|e| !e.contains('$')), "{exports:?}");
}

/// 具体化しない形: 本体か入れ子の関数が束縛し直す `mut` の仮引数・既定値を持つ関数・引数の静的な型が trait のままのもの。
#[test]
fn mut_params_defaults_and_unknown_classes_are_not_specialized() {
    let src = format!(
        "{SHAPES}
fn grow(mut s: Shape) -> float:
    if s.area() > 1.0:
        s = Circle(1.0)
    return s.area()

fn grow_nested(mut s: Shape) -> float:
    fn swap() -> None:
        s = Circle(1.0)
    swap()
    return s.area()

fn with_default(let s: Shape, let k: float = 1.0) -> float:
    return s.area() * k

fn drive(mut sq: Square) -> float:
    return grow(sq) + grow_nested(sq) + with_default(sq) + with_default(sq, 2.0)
"
    );
    let (ir, _) = ir_and_exports(&src);
    assert!(!ir.contains("$as."), "{ir}");
}

/// 束縛し直さない `mut` の仮引数は具体化する（3-4 の ⅳ）。変種の本体が具体化した仮引数をそのまま渡す呼び出しは、仮引数のクラスで
/// 具体化した変種を呼ぶ（2 段でも）。元の関数の本体の同じ呼び出しは元の関数を呼ぶ。
#[test]
fn mut_params_and_passed_on_params_are_specialized() {
    let src = format!(
        "{SHAPES}
fn scale(mut s: Shape) -> float:
    return s.area() * 2.0

fn inner(let s: Shape) -> float:
    return s.area()

fn middle(let s: Shape) -> float:
    return inner(s) + 1.0

fn outer(let s: Shape) -> float:
    return middle(s) * 2.0

fn drive(mut sq: Square) -> float:
    let anything: Shape = Circle(1.0)
    return scale(sq) + outer(sq) + outer(anything)
"
    );
    let (ir, _) = ir_and_exports(&src);
    assert!(ir.contains("@scale$as.Square_"), "{ir}");
    for (caller, callee) in [("outer$as.Square_", "@middle$as.Square_"), ("middle$as.Square_", "@inner$as.Square_")] {
        let sym = ["pre", "impl"].iter().map(|v| format!("{caller}{v}")).find(|s| ir.contains(&format!("@{s}("))).unwrap();
        assert!(body_of(&ir, &sym).contains(callee), "{sym}:
{ir}");
    }
    assert!(body_of(&ir, "middle_impl").contains("@inner_impl("), "the original calls the original");
    assert!(!ir.contains("$as.Circle"), "{ir}");
}

/// 具体化は関数ごとに 16 個まで（D-10）: 超えた組の呼び出しは元の関数を呼ぶ。
#[test]
fn at_most_sixteen_variants_per_function() {
    let mut src = String::from("trait Tag:\n    fn rank(let self) -> int:\n        ...\n");
    for i in 1..=5 {
        src.push_str(&format!("\nclass T{i}(Tag):\n    mut n: int\n\n    fn rank(let self) -> int:\n        return {i} + self.n\n"));
    }
    src.push_str("\nfn mix(let a: Tag, let b: Tag) -> int:\n    return a.rank() * 10 + b.rank()\n\nfn drive() -> int:\n    mut t = 0\n");
    for i in 1..=5 {
        src.push_str(&format!("    let v{i} = T{i}(0)\n"));
    }
    for i in 1..=5 {
        for j in 1..=5 {
            src.push_str(&format!("    t += mix(v{i}, v{j})\n"));
        }
    }
    src.push_str("    return t\n");
    let (ir, _) = ir_and_exports(&src);
    let variants: Vec<&str> = ir.lines().filter(|l| l.starts_with("define internal { i64, i64 } @mix$as.") && l.contains("_impl(")).collect();
    assert_eq!(variants.len(), 16, "{variants:?}");
    let drive = body_of(&ir, "drive_impl");
    assert_eq!(drive.matches("@mix$as.").count(), 16, "{drive}");
    assert_eq!(drive.matches("@mix_impl(").count(), 25 - 16, "{drive}");
    // 見つけた順に作る: 最後の組（T5, T5）は元の関数
    assert!(ir.contains("@mix$as.T1.T1_impl(") && ir.contains("@mix$as.T4.T1_impl(") && !ir.contains("@mix$as.T5.T5_impl("), "{ir}");
}

/// 変種の仮引数をポインタで受け取る（object_memory_plan.md 3-4 の ⅱ）: フィールドを持たない trait だけを実装するクラスはスロットのレイアウトを持つ
/// （メソッドに `_blk` ができる）ので、レシーバにしか使わない仮引数もポインタで受け取り（`_pre`）、`s.area()` は `_blk` を呼ぶ。呼ぶ側は `let` の
/// ローカルのポインタを渡し、入口でフィールドをコールバックで先読みしない。フィールドを持つ trait を実装するクラスもスロットのレイアウトを持つ（trait の
/// フィールドが先頭・object_memory_plan.md 3-25 の ⅱ）ので同じ。
#[test]
fn specialized_receivers_take_block_addresses() {
    let src = format!(
        "{SHAPES}
trait HasId:
    mut id: int
    fn ident(let self) -> int:
        ...

class Tagged(HasId):
    mut w: float

    fn ident(let self) -> int:
        return self.id

fn total(let s: Shape, let n: int) -> float:
    mut acc = 0.0
    mut i = 0
    while i < n:
        acc += s.area()
        i += 1
    return acc

fn ids(let t: HasId) -> int:
    return t.ident()

fn drive() -> float:
    let sq = Square(2.0)
    let tg = Tagged(1, 2.0)
    return total(sq, 3) + float(ids(tg))
"
    );
    let (ir, _) = ir_and_exports(&src);
    assert!(ir.contains("@Square__area_blk(") && ir.contains("@Tagged__ident_blk("), "{ir}");
    let spec = body_of(&ir, "total$as.Square_pre");
    assert!(spec.contains("ptr %_bpa0") && spec.contains("call { i64, double } @Square__area_blk("), "{spec}");
    let field_ics = |body: &str| {
        [super::CB_GET_FLOAT_FIELD_IC, super::CB_GET_INT_FIELD_IC]
            .iter()
            .map(|n| body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count())
            .sum::<usize>()
    };
    assert_eq!(field_ics(&spec), 1, "only the miss path reads through the callback:\n{spec}");
    let drive = body_of(&ir, "drive_impl");
    let call = drive.lines().find(|l| l.contains("@total$as.Square_pre(")).unwrap_or_else(|| panic!("{drive}"));
    assert!(!call.contains("ptr null"), "{call}");
    // フィールドを持つ trait の実装クラスもポインタで受け取る（3-25 の ⅱ・以前は受け取らなかった）
    assert!(ir.contains("@ids$as.Tagged_pre("), "{ir}");
}

/// 仮引数のクラスが静的に決まる関数（具体化した変種・クラスで注釈した仮引数）は、`x is T` と `match` の `is T` のアームを、T がこの
/// モジュールで一度だけ宣言したクラスか trait なら畳む（object_memory_plan.md 3-4 の ⅲ）。protocol は構造で確かめるので実行時のまま。
/// 元の関数（仮引数が trait のまま）は今までどおり実行時に確かめる。
#[test]
fn type_tests_on_known_classes_are_folded() {
    let src = format!(
        "{SHAPES}
fn kind(let s: Shape) -> int:
    mut k = 0
    if s is Square:
        k += 1
    if s is Shape:
        k += 10
    if s is HasArea:
        k += 100
    match (s):
        is Circle:
            k += 1000
        is Square:
            k += 2000
    return k

fn drive() -> int:
    let anything: Shape = Square(1.0)
    return kind(Square(2.0)) + kind(anything)
"
    );
    let (ir, _) = ir_and_exports(&src);
    let type_tests = |body: &str| {
        [super::CB_IS_TYPE_IC, super::CB_IS_TYPE]
            .iter()
            .map(|n| body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {n}"))).count())
            .sum::<usize>()
    };
    // 具体化した変種の仮引数（`Square`）はブロックも受け取るので本体は `_pre`（object_memory_plan.md 3-24 の ⅲ）
    assert_eq!(type_tests(&body_of(&ir, "kind$as.Square_pre")), 1, "only the protocol stays");
    assert_eq!(type_tests(&body_of(&ir, "kind_impl")), 5, "the original tests every type at run time");
}

/// メソッドの仮引数も具体化する（3-4 の ⅳ の ③）: レシーバのクラスが分かる呼び出し（ローカル・`self`）は仮引数を具体化したメソッドの変種を
/// 呼び、変種の本体の `self.m(s)` も変種を呼ぶ。変種は `_tl` を持たず、引数の型が trait のままの呼び出しは元のメソッドを呼ぶ。
#[test]
fn method_params_are_specialized() {
    let src = format!(
        "{SHAPES}
class Ball:
    mut hits: int

    fn hit(mut self, let s: Shape) -> float:
        self.hits += 1
        return s.area()

    fn hit_twice(mut self, let s: Shape) -> float:
        return self.hit(s) + self.hit(s)

fn drive() -> float:
    mut b = Ball(0)
    let anything: Shape = Circle(1.0)
    return b.hit(Square(2.0)) + b.hit_twice(Circle(1.0)) + b.hit(anything)
"
    );
    let (ir, exports) = ir_and_exports(&src);
    let drive = body_of(&ir, "drive_impl");
    for callee in ["@Ball__hit$as.Square_", "@Ball__hit_twice$as.Circle_"] {
        assert!(drive.contains(callee), "{callee}:\n{drive}");
    }
    assert!(drive.contains("@Ball__hit_pre(") || drive.contains("@Ball__hit_impl("), "the original for a trait argument:\n{drive}");
    let twice = ["impl", "pre"].iter().map(|v| format!("Ball__hit_twice$as.Circle_{v}")).map(|s| body_of(&ir, &s)).collect::<String>();
    assert!(twice.contains("@Ball__hit$as.Circle_"), "{twice}");
    assert!(!ir.contains("$as.Square_tl(") && !ir.contains("$as.Circle_tl("), "{ir}");
    assert!(exports.iter().all(|e| !e.contains('$')), "{exports:?}");
}

/// Union の仮引数（3-4 の ⅴ）: 引数の静的な型が要素の `int` / `float` / このモジュールのクラスなら、注釈をその要素にした変種を呼ぶ。
/// 数は生の値で受け取り、変種の中の `x is T` は畳む。引数の型が Union のままの呼び出しは元の関数。
#[test]
fn union_params_are_specialized() {
    let src = format!(
        "{SHAPES}
fn scale(let x: Union[int, float], let k: int) -> float:
    match (x):
        is int:
            return float(x * k)
        is float:
            return x * float(k)
    return 0.0

fn area_or(let s: Union[Square, None]) -> float:
    if s is Square:
        return s.area()
    return -1.0

fn drive() -> float:
    let u: Union[int, float] = 2
    return scale(3, 2) + scale(1.5, 2) + scale(u, 2) + area_or(Square(2.0))
"
    );
    let (ir, _) = ir_and_exports(&src);
    assert!(ir.contains("@scale$as.int_impl(i64 %_h0, i64 %_h1)") && ir.contains("@scale$as.float_impl(double %_h0, i64 %_h1)"), "{ir}");
    let drive = body_of(&ir, "drive_impl");
    for callee in ["@scale$as.int_impl(i64 3, i64 2)", "@scale$as.float_impl(double 1.5", "@scale_impl(", "@area_or$as.Square_"] {
        assert!(drive.contains(callee), "{callee}:\n{drive}");
    }
    let is_type = |body: &str| {
        body.lines().filter(|l| l.contains("getelementptr inbounds %ArCallbacks") && l.ends_with(&format!(", i32 {}", super::CB_IS_TYPE_IC))).count()
    };
    assert_eq!(is_type(&body_of(&ir, "scale$as.int_impl")), 0, "folded");
    assert_eq!(is_type(&body_of(&ir, "scale_impl")), 2, "the original tests at run time");
}

#[test]
fn union_members_split_at_the_top_level() {
    use super::spec::union_members;
    assert_eq!(union_members("Union[int, float]"), Some(vec!["int".to_string(), "float".to_string()]));
    assert_eq!(union_members("Optional[Square]"), Some(vec!["Square".to_string(), "None".to_string()]));
    assert_eq!(union_members("int | None"), Some(vec!["int".to_string(), "None".to_string()]));
    assert_eq!(union_members("Union[list[int], dict[str, int]]"), Some(vec!["list[int]".to_string(), "dict[str, int]".to_string()]));
    assert_eq!(union_members("list[int]"), None);
    assert_eq!(union_members("Shape"), None);
}
