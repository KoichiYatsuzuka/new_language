// llvm_codegen/target_tests.rs — 相手の OS・CPU（`crate::build_target`・full_compile_plan.md 8-2）による生成 IR の違いの単体テスト。
// 作る側の OS によらず同じ IR になることは、`AR_DUMP_LL_TARGET` で作った IR と、相手の機械の arrow が作った IR を比べて確かめる（記録の 8-2）。

use super::{generate_llvm_module_of_file, int_ext};
use crate::build_target::Target;
use crate::lexer::Lexer;
use crate::parser::Parser;

/// クラスの表・最上位の文・`gen`・数学の関数を持つモジュールの、`target` 向けの IR。
fn ir_for(target: &str) -> String {
    let src = "class P:
    let x: int
    fn get(let self) -> int:
        return self.x
fn root(let x: float) -> float:
    return cbrt(x)
gen up(let n: int) -> int:
    for i in range(n):
        yield i
let p = P(3)
";
    let mut stmts = Parser::new(Lexer::new(src, "").tokenize(), None).parse_program().expect("parse error");
    let (errors, _, annotations) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let target = Target::parse(target).unwrap();
    let (ir, _) = generate_llvm_module_of_file(&stmts, &annotations, "", target, &mut Vec::new()).expect("eligible functions");
    int_ext::for_cpu(ir, target)
}

#[test]
fn only_the_target_decides_the_ir() {
    let (win, linux) = (ir_for("windows-x86_64"), ir_for("linux-x86_64"));
    // 公開の印と、`cbrt`（Windows は C ランタイム、ほかは arrow の表の関数）
    assert!(win.contains("define dllexport i32 @root_tl(") && win.contains("call double @cbrt("), "{win}");
    assert!(linux.contains("define i32 @root_tl(") && !linux.contains("call double @cbrt("), "{linux}");
    assert!(!linux.contains("dllexport"), "{linux}");
    // CPU では、RISC-V 64 の印だけが違う
    assert_eq!(win, ir_for("windows-aarch64"));
    assert_eq!(linux, ir_for("linux-aarch64"));
    assert_eq!(linux, ir_for("macos-aarch64"));
    let riscv = ir_for("linux-riscv64");
    assert!(riscv.contains("define signext i32 @root_tl("), "{riscv}");
    assert_eq!(linux, riscv.replace("signext ", ""));
}
