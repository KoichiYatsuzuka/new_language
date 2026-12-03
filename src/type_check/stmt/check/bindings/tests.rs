use crate::ast::{ConstLit, Expr};
use crate::lexer::Lexer;
use crate::parser::Parser;

/// 検査した後の、関数 `f` の `return` の式に出てくる識別子と、その `const` の値。
fn reads(source: &str, f: &str) -> Vec<(String, Option<ConstLit>)> {
    let tokens = Lexer::new(source, "").tokenize();
    let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, ..) = crate::type_check::TypeChecker::check_program(&stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let body = stmts
        .iter()
        .find_map(|s| match s {
            crate::ast::Stmt::FnDef { name, body, .. } if name == f => Some(body),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{f} is defined"));
    let mut out = Vec::new();
    fn walk(e: &Expr, out: &mut Vec<(String, Option<ConstLit>)>) {
        if let Expr::Ident { name, konst, .. } = e {
            out.push((name.clone(), konst.get()));
        }
        crate::expr_walk::each_subpart(e, &mut |p| {
            if let crate::expr_walk::SubPart::Plain(x) | crate::expr_walk::SubPart::Control(x) = p {
                walk(x, out);
            }
        });
    }
    for s in body {
        if let crate::ast::Stmt::Return(Some(e), _) = s {
            walk(e, &mut out);
        }
    }
    out
}

fn value(source: &str, f: &str, name: &str) -> Option<ConstLit> {
    let all = reads(source, f);
    all.iter().find(|(n, _)| n == name).unwrap_or_else(|| panic!("{name} is not read: {all:?}")).1
}

#[test]
fn a_constant_declared_before_is_a_value() {
    let src = "\
fn early() -> int:
    return N
const N = 3
const M: int = N * 2 - 1
const H: float = -0.5
const Q = H / 4 + N
const T = True
const D = 7 / 2
fn f(let x: float) -> Any:
    return [N, M, H, Q, T, D, x]
";
    assert_eq!(value(src, "early", "N"), None, "the constant is declared after the function");
    assert_eq!(value(src, "f", "N"), Some(ConstLit::Int(3)));
    assert_eq!(value(src, "f", "M"), Some(ConstLit::Int(5)));
    assert_eq!(value(src, "f", "H"), Some(ConstLit::Float(-0.5)));
    assert_eq!(value(src, "f", "Q"), Some(ConstLit::Float(2.875)));
    assert_eq!(value(src, "f", "T"), Some(ConstLit::Bool(true)));
    assert_eq!(value(src, "f", "D"), Some(ConstLit::Float(3.5)), "int / int is a float");
    assert_eq!(value(src, "f", "x"), None);
}

#[test]
fn what_is_not_a_value() {
    let src = "\
const OVER = 9223372036854775807 + 1
const ZERO = 1 / 0.5 - 2.0
const DIV = 1.0 / ZERO
const WIDE: Union[int, str] = 4
const S = \"s\"
const CALL = len([1, 2])
const POW = 2 ** 3
let L = 5
mut V = 6
fn f() -> Any:
    return [OVER, ZERO, DIV, WIDE, S, CALL, POW, L, V]
fn hide(let ZERO2: float, let L2: int) -> Any:
    return [ZERO2, L2]
";
    for name in ["OVER", "DIV", "WIDE", "S", "CALL", "POW", "L", "V"] {
        assert_eq!(value(src, "f", name), None, "{name}");
    }
    assert_eq!(value(src, "f", "ZERO"), Some(ConstLit::Float(0.0)));
    assert_eq!(value(src, "hide", "ZERO2"), None);
}

#[test]
fn a_name_that_hides_the_constant_is_not_the_value() {
    let src = "\
const N = 3
fn param(let N: int) -> Any:
    return [N]
fn local(let k: int) -> Any:
    const K = 8
    return [K, N]
";
    assert_eq!(value(src, "param", "N"), None);
    assert_eq!(value(src, "local", "K"), None, "a constant of the function is a local");
    assert_eq!(value(src, "local", "N"), Some(ConstLit::Int(3)));
}
