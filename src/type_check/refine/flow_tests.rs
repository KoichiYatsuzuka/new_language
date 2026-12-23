// type_check/refine/flow_tests.rs — 文を歩いて集めた事実の試験（dependent_types_plan.md の 2-2〜2-4）。
//
// `prove(条件)` を「前提条件 `c` を持つ関数 `prove(let c: bool)` の呼び出し」として照らし、行末の印と比べる:
// `# H` は示せる・`# F` は決して成り立たない・`# U` は不明。

use std::rc::Rc;

use super::flow::{Flow, ProblemKind};
use super::sigs::Tables;
use crate::ast::Expr;
use crate::type_check::TypeChecker;

const PRELUDE: &str = "fn prove(let c: bool) -> None:\n    pass\n";

/// `src` の各 `prove` の行の判定が、行末の印のとおりか。
fn check(src: &str) {
    let full = format!("{PRELUDE}{src}");
    let tokens = crate::lexer::Lexer::new(&full, "<refine test>").tokenize();
    let stmts = crate::parser::Parser::new(tokens, None).parse_program().unwrap_or_else(|e| panic!("{e:?}\n{src}"));
    let mut tc = TypeChecker::new(&stmts);
    tc.check_stmts(&stmts);
    let errors: Vec<String> = tc.diags.errors_with_stmt().map(|(e, _)| e.to_string()).collect();
    assert!(errors.is_empty(), "static errors: {errors:#?}\n{src}");
    let mut tables = Tables::collect(&stmts);
    let prove = &mut tables.fns.get_mut("prove").expect("prove is declared")[0];
    let c = Expr::Ident {
        name: "c".to_string(),
        node_id: 0,
        konst: Default::default(),
        res: crate::ast::Resolution::Unresolved,
        span: crate::token::Span::unknown(),
    };
    Rc::get_mut(prove).expect("not shared yet").conds.push(c);
    let mut flow = Flow::new(&tc, &tables, &stmts);
    flow.run_module(&stmts);
    let mut wrong = Vec::new();
    for (i, line) in full.lines().enumerate().skip(PRELUDE.lines().count()) {
        let Some((_, mark)) = line.rsplit_once("# ").filter(|_| line.contains("prove(")) else { continue };
        let got: Vec<&ProblemKind> =
            flow.problems.iter().filter(|p| p.span.as_ref().is_some_and(|s| s.line == i + 1)).map(|p| &p.kind).collect();
        let shown = match got[..] {
            [] => "H",
            [ProblemKind::Fails { .. }] => "F",
            [ProblemKind::Unproven { .. }] => "U",
            _ => "?",
        };
        if shown != mark.trim() {
            wrong.push(format!("line {}: {shown} instead of {mark}: {}  {got:?}", i - 1, line.trim()));
        }
    }
    let proofs = full.lines().filter(|l| l.contains("prove(") && l.contains("# ")).count();
    assert!(proofs > 0, "no `prove` line in the test");
    assert!(wrong.is_empty(), "{}\n{src}", wrong.join("\n"));
}

#[test]
fn branches_give_facts() {
    check(
        "
fn f(let n: int, let m: int, let ok: bool) -> int:
    prove(n > 0)  # U
    if n > 0:
        prove(n >= 1)  # H
        prove(n < 0)  # F
        prove(n > 5)  # U
    elif n == 0:
        prove(n == 0)  # H
    else:
        prove(n < 0)  # H
        prove(n <= -1)  # H
    if n > 0 and m > n:
        prove(m > 1)  # H
    if n > 0 or m > 0:
        prove(n + m > 0)  # U
    else:
        prove(n + m <= 0)  # H
    if not (n > 3):
        prove(n <= 3)  # H
    if ok:
        prove(ok)  # H
        prove(not ok)  # F
    else:
        prove(ok)  # F
    return n
",
    );
}

#[test]
fn early_exit_keeps_the_negation() {
    check(
        "
fn f(let n: int, let xs: list[int]) -> int:
    if n < 0:
        raise ValueError(\"n\")
    prove(n >= 0)  # H
    if len(xs) == 0:
        return 0
    prove(len(xs) > 0)  # H
    if n >= len(xs):
        return 1
    prove(n < len(xs))  # H
    prove(n + 1 <= len(xs))  # H
    prove(n + 1 < len(xs))  # U
    return xs[n]
",
    );
}

#[test]
fn joins_keep_what_both_sides_know() {
    check(
        "
fn f(let n: int, let b: bool) -> int:
    mut x = 0
    if b:
        x = 3
    else:
        x = 5
    prove(x >= 3)  # H
    prove(x <= 5)  # H
    prove(x != 4)  # H
    prove(x == 3)  # U
    if b:
        prove(x == 3)  # H
    mut k = n
    if n < 0:
        k = 0
    prove(k >= 0)  # H
    prove(k >= n)  # H
    let y = if n > 10 ->int:
        block_return 10
    else:
        block_return n
    prove(y <= 10)  # H
    prove(y <= n)  # H
    return k + y
",
    );
}

#[test]
fn writes_drop_facts() {
    check(
        "
fn grow(mut xs: list[int]) -> None:
    xs.append(1)

fn look(let xs: list[int]) -> int:
    return len(xs)

fn f(mut xs: list[int], mut ys: list[int], let n: int) -> None:
    if len(xs) == 3 and len(ys) == 3:
        prove(len(xs) == 3)  # H
        look(xs)
        prove(len(xs) == 3)  # H
        xs[0] = 5
        prove(len(xs) == 3)  # H
        prove(xs[0] == 5)  # H
        prove(len(ys) == 3)  # H
        xs.append(1)
        prove(len(xs) == 4)  # H
        prove(len(ys) == 3)  # U
        grow(xs)
        prove(len(xs) == 4)  # U

fn g() -> None:
    mut xs = [1, 2, 3]
    mut ys = xs
    xs.append(4)
    prove(len(xs) == 4)  # H
    prove(len(ys) == 3)  # H
    prove(xs[1] == 2)  # H
    grow(xs)
    prove(len(xs) == 5)  # U
    prove(len(ys) == 3)  # H
    let zs = ys
    grow(ys)
    prove(len(zs) == 3)  # H
    ys = [0]
    prove(len(ys) == 1)  # H
",
    );
}

#[test]
fn captured_variables_are_not_facts() {
    check(
        "
fn f() -> None:
    mut n = 3
    mut k = 4
    let c = 5
    fn bump() -> None:
        n = n + 1
        prove(c == 5)  # H
        prove(k == 4)  # U
    prove(k == 4)  # H
    prove(n == 3)  # H
    bump()
    prove(n == 3)  # U
    prove(k == 4)  # H
    n = 3
    let later: function[]->None = bump
    prove(n == 3)  # H
    later()
    prove(n == 3)  # U
    prove(k == 4)  # H
    k = 6
",
    );
}

#[test]
fn elements_of_the_iterated_list() {
    check(
        "
fn f(mut xs: list[list[int]]) -> None:
    for v in xs:
        if len(v) == 2:
            v.append(1)
            prove(len(v) == 3)  # H
            xs[0].append(1)
            prove(len(v) == 3)  # U
    if len(xs) == 2:
        for v in xs:
            v.append(1)
        prove(len(xs) == 2)  # H
",
    );
}

#[test]
fn fields_follow_writes() {
    check(
        "
class P:
    mut xs: list[int]
    let n: int
    mut k: int

    fn grow(mut self) -> None:
        self.k += 1

    fn look(let self) -> int:
        return self.k

fn f(mut p: P) -> None:
    if len(p.xs) == 2 and p.k == 1 and p.n == 7:
        p.look()
        prove(p.k == 1)  # H
        p.k += 1
        prove(p.k == 2)  # H
        prove(len(p.xs) == 2)  # H
        p.xs.append(1)
        prove(len(p.xs) == 3)  # H
        p.grow()
        prove(p.k == 2)  # U
        prove(p.n == 7)  # H

mut q = P([1, 2], 7, 0)
prove(len(q.xs) == 2)  # H
prove(q.n == 7)  # H
q.xs = [1]
prove(len(q.xs) == 1)  # H
",
    );
}

#[test]
fn try_and_match() {
    check(
        "
fn g(let n: int) -> int:
    if n > 3:
        raise ValueError(\"n\")
    return n

fn f(let n: int) -> int:
    mut x = 1
    try:
        x = 2
        g(n)
        x = 3
    except ValueError:
        prove(x == 1)  # U
        x = 4
    prove(x >= 3)  # H
    match n:
        case 1:
            prove(n == 1)  # H
            x = 0
        case 2:
            return 0
        case _:
            prove(n != 2)  # H
            x = 1
    prove(n != 2)  # H
    prove(x <= 1)  # H
    return x
",
    );
}

#[test]
fn loops_keep_invariants() {
    check(
        "
fn f(let xs: list[int], let n: int) -> int:
    mut i = 0
    while i < len(xs):
        prove(0 <= i)  # H
        prove(i < len(xs))  # H
        i += 1
    prove(i == len(xs))  # H
    mut count = 0
    for v in xs:
        if v > 0:
            count += 1
    prove(count <= len(xs))  # H
    prove(count >= 0)  # H
    prove(count == len(xs))  # U
    mut total = 0
    for j in range(1, n, 2):
        prove(j >= 1)  # H
        prove(j < n)  # H
        prove(j % 2 == 1)  # H
        total += 2
    mut lo = 0
    mut hi = len(xs)
    while lo < hi:
        let mid = (lo + hi) // 2
        prove(0 <= mid and mid < len(xs))  # H
        if xs[mid] < n:
            lo = mid + 1
        else:
            hi = mid
    prove(0 <= lo and lo <= len(xs))  # H
    return lo
",
    );
}

#[test]
fn loops_with_breaks_and_lists() {
    check(
        "
fn f(let xs: list[int], let n: int) -> list[int]:
    mut out: list[int] = []
    mut seen: list[int] = []
    for v in xs:
        out.append(v)
        if v == 3:
            break
        seen.append(v)
    prove(len(out) <= len(xs))  # H
    prove(len(seen) <= len(out))  # H
    mut a = 0
    mut b = 10
    while True:
        a += 1
        b -= 1
        if a == 5:
            break
    prove(a == 5)  # H
    prove(b == 5)  # H
    for i in range(n):
        for j in range(i):
            prove(0 <= j and j < i and i < n)  # H
    mut stack: list[int] = [1]
    while len(stack) > 0:
        prove(len(stack) >= 1)  # H
        stack.pop()
    prove(len(stack) == 0)  # H
    return out
",
    );
}

/// 整数でない値の比較。`float` は `NaN` があるので、`<` の否定は `>=` ではない。
#[test]
fn values_of_other_types() {
    check(
        r#"
enum Mode:
    Read = 0
    Write = 1

class P:
    let x: int
    let y: str

fn f(let s: str, let t: str, let m: Mode, let x: float, let p: P, let q: P, let u: tuple[int, str]) -> int:
    if s == "a" and t == s:
        prove(t == "a")               # H
        prove(t == "b")               # F
        prove(len(t) == 1)            # H
    if s != "":
        prove(len(s) > 0)             # H
        prove(s == "a")               # U
    if m == Mode.Read:
        prove(m == Mode.Write)        # F
    if x < 1.0:
        prove(x < 2.0)                # H
        prove(x >= 1.0)               # F
        prove(x == x)                 # H
    else:
        prove(x >= 1.0)               # U
    prove(x == x)                     # U
    if p.x == q.x and p.y == q.y:
        prove(p.y == q.y)             # H
        prove(p.x == q.x + 1)         # F
    if u == (3, "k"):
        prove(u[0] == 3)              # H
        prove(u[1] == "a")            # F
    if u[0] == 3 and u[1] == "k":
        prove(u == (3, "k"))          # H
    return 0
"#,
    );
}

#[test]
fn builtin_lengths() {
    check(
        "
fn f(let xs: list[int], let ys: list[int], let n: int) -> None:
    prove(len(xs + ys) == len(xs) + len(ys))  # H
    prove(len([x * 2 for x in xs]) == len(xs))  # H
    prove(len([x for x in xs if x > 0]) <= len(xs))  # H
    prove(len([x for x in xs if x > 0]) == len(xs))  # U
    prove(len(sorted(xs)) == len(xs))  # H
    prove(len([0] * n) == n)  # U
    prove(len([i for i in range(len(xs))]) == len(xs))  # H
    prove(len([a + b for a, b in zip(xs, ys)]) <= len(xs))  # H
    if n >= 0:
        prove(len([0] * n) == n)  # H
        prove(len(range(n)) == n)  # H
        prove(len(range(2, n + 2)) == n)  # H
        prove(len([0 for i in range(n) for j in range(3)]) == 3 * n)  # H
        prove(len([0 for i in range(n) for j in range(len(xs))]) == n * len(xs))  # H
    if len(xs) >= 2:
        prove(len(xs[1:]) == len(xs) - 1)  # H
        prove(len(xs[:-1]) == len(xs) - 1)  # H
        prove(len(xs[0:2]) == 2)  # H
        prove(len(xs[::-1]) == len(xs))  # H
    prove(len(xs[:3]) <= 3)  # H
    for i, x in enumerate(xs):
        prove(i < len(xs))  # H
    prove(min(n, 3) <= 3)  # H
    prove(max(n, 3) >= n)  # H
    prove(abs(n) >= 0)  # H
    prove(n % 4 < 4)  # H
    prove(len(\"abc\" + \"de\") == 5)  # H
",
    );
}
