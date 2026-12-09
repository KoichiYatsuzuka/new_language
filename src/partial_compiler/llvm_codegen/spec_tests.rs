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
    let start = ir.find(&format!("@{sym}(")).and_then(|i| ir[..i].rfind("define ")).unwrap_or_else(|| panic!("{sym} is defined:\n{ir}"));
    ir[start..].lines().take_while(|l| *l != "}").collect::<Vec<_>>().join("\n")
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
    for (callee, n) in [("total$as.Square_impl", 1), ("total$as.Circle_impl", 1), ("total_impl", 1), ("twice$as.Square_impl", 1)] {
        assert_eq!(drive.matches(&format!("@{callee}(")).count(), n, "{callee}:\n{drive}");
    }
    // 変種は `s.area()` をクラスを確かめずに直接呼ぶ（元の関数は受け手のクラスを確かめる）
    let spec = body_of(&ir, "total$as.Square_fast");
    assert!(spec.contains("@Square__area_fast("), "{spec}");
    assert!(body_of(&ir, "total_impl").contains("i32 64\n") || body_of(&ir, "total_impl").contains(", i32 64"), "the original keeps the guard");
    assert!(!ir.contains("$as.Square_tl(") && !ir.contains("$as.Circle_tl("), "{ir}");
    assert!(exports.iter().all(|e| !e.contains('$')), "{exports:?}");
}

/// 具体化しない形: `mut` の仮引数（本体が束縛し直しうる）・既定値を持つ関数・引数の静的な型が trait のままのもの。
#[test]
fn mut_params_defaults_and_unknown_classes_are_not_specialized() {
    let src = format!(
        "{SHAPES}
fn grow(mut s: Shape) -> float:
    return s.area()

fn with_default(let s: Shape, let k: float = 1.0) -> float:
    return s.area() * k

fn drive(mut sq: Square) -> float:
    return grow(sq) + with_default(sq) + with_default(sq, 2.0)
"
    );
    let (ir, _) = ir_and_exports(&src);
    assert!(!ir.contains("$as."), "{ir}");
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
    let variants: Vec<&str> = ir.lines().filter(|l| l.starts_with("define internal i64 @mix$as.") && l.contains("_impl(")).collect();
    assert_eq!(variants.len(), 16, "{variants:?}");
    let drive = body_of(&ir, "drive_impl");
    assert_eq!(drive.matches("@mix$as.").count(), 16, "{drive}");
    assert_eq!(drive.matches("@mix_impl(").count(), 25 - 16, "{drive}");
    // 見つけた順に作る: 最後の組（T5, T5）は元の関数
    assert!(ir.contains("@mix$as.T1.T1_impl(") && ir.contains("@mix$as.T4.T1_impl(") && !ir.contains("@mix$as.T5.T5_impl("), "{ir}");
}
