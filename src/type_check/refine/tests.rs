// type_check/refine/tests.rs — 制限付き依存型の判定器の単体テスト（dependent_types_plan.md の 2-1）。

use super::codes::{Group, Lit};
use super::linear::{Cond, Poly, Verdict};
use super::terms::{compare, Term, Terms};
use crate::ast::{BinOp, CallArg, Expr, Stmt, UnaryOp};

/// 式の文字列を構文木にする。
fn expr(src: &str) -> Expr {
    let tokens = crate::lexer::Lexer::new(&format!("let g = {src}\n"), "").tokenize();
    let stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("parse error");
    match stmts.into_iter().next() {
        Some(Stmt::Let(_, _, e, _)) => e,
        other => panic!("not an expression: {other:?}"),
    }
}

/// 名前ごとの番号（長さと整数で同じ番号を使ってよい）。
fn id(name: &str) -> u32 {
    name.bytes().fold(0, |h: u32, b| h * 31 + u32::from(b))
}

/// 整数の式。どの名前も整数の記号とみなし、`len(xs)` は長さの記号にする。
fn poly(t: &mut Terms, e: &Expr) -> Option<Poly> {
    match e {
        Expr::Int(k) => Some(Poly::constant(i128::from(*k))),
        Expr::Ident { name, .. } => Some(t.poly(Term::Int(id(name)))),
        Expr::UnaryOp { op: UnaryOp::Neg, operand } => poly(t, operand)?.neg(),
        Expr::BinOp { op, left, right, .. } => {
            let (a, b) = (poly(t, left)?, poly(t, right)?);
            t.arith(op, &a, &b)
        }
        Expr::Call { func, args, .. } => match (func.as_ref(), args.as_slice()) {
            (Expr::Ident { name: f, .. }, [CallArg::Positional(Expr::Ident { name, .. })]) if f == "len" => {
                Some(t.poly(Term::Len(id(name))))
            }
            (Expr::Ident { name: f, .. }, [CallArg::Positional(a), CallArg::Positional(b)]) if f == "min" || f == "max" => {
                let (a, b) = (poly(t, a)?, poly(t, b)?);
                Some(if f == "min" { t.min(a, b) } else { t.max(a, b) })
            }
            _ => None,
        },
        _ => None,
    }
}

/// 条件の式。整数の条件でないところは「判定できない条件」。
fn cond(t: &mut Terms, e: &Expr) -> Cond {
    match e {
        Expr::UnaryOp { op: UnaryOp::Not, operand } => cond(t, operand).negate(),
        Expr::BinOp { op: BinOp::And, left, right, .. } => Cond::And(vec![cond(t, left), cond(t, right)]),
        Expr::BinOp { op: BinOp::Or, left, right, .. } => Cond::Or(vec![cond(t, left), cond(t, right)]),
        Expr::BinOp { op, left, right, .. } => match (poly(t, left), poly(t, right)) {
            (Some(a), Some(b)) => compare(op, &a, &b),
            _ => Cond::Opaque,
        },
        _ => Cond::Opaque,
    }
}

fn judge(facts: &[&str], goal: &str) -> Verdict {
    let mut t = Terms::default();
    let facts: Vec<Cond> = facts.iter().map(|f| cond(&mut t, &expr(f))).collect();
    let goal = cond(&mut t, &expr(goal));
    t.judge(&facts, &goal)
}

/// 試作（2026-12-22）の 24 事例。
#[test]
fn prototype_cases() {
    use Verdict::{Fails, Holds, Unknown};
    let cases: &[(&str, &[&str], &str, Verdict)] = &[
        ("同じ記号", &["a == b"], "a == b", Holds),
        ("推移", &["a == b", "b == c"], "a == c", Holds),
        ("足す順", &[], "n + m == m + n", Holds),
        ("3 と 4", &[], "3 == 4", Fails),
        ("n と n + 1", &[], "n == n + 1", Fails),
        ("n と m", &[], "n == m", Unknown),
        ("掛ける順", &[], "n * m == m * n", Holds),
        ("for i in range(n)", &["0 <= i", "i < n"], "0 <= i and i < n", Holds),
        ("隣・range(n - 1)", &["0 <= i", "i < n - 1"], "0 <= i + 1 and i + 1 < n", Holds),
        ("隣・range(n)", &["0 <= i", "i < n"], "0 <= i + 1 and i + 1 < n", Unknown),
        ("逆順", &["0 <= i", "i < n"], "0 <= n - 1 - i and n - 1 - i < n", Holds),
        ("3 点", &["1 <= i", "i < n - 1"], "0 <= i - 1 and i + 1 < n", Holds),
        ("二分探索の中央", &["0 <= lo", "lo < hi", "hi <= n"], "0 <= (lo + hi) // 2 and (lo + hi) // 2 < n", Holds),
        ("二分探索の次の lo", &["0 <= lo", "lo < hi", "hi <= n"], "(lo + hi) // 2 + 1 <= hi", Holds),
        ("半分", &["0 <= i", "i < n"], "0 <= i // 2 and i // 2 < n", Holds),
        ("輪・8", &[], "0 <= i % 8 and i % 8 < 8", Holds),
        ("輪・n", &["0 < n"], "0 <= i % n and i % n < n", Holds),
        ("間引き", &["0 <= i", "i < n", "k == 2 * n"], "0 <= 2 * i + 1 and 2 * i + 1 < k", Holds),
        ("平らな行列", &["0 <= i", "i < n", "0 <= j", "j < m"], "0 <= i * m + j and i * m + j < n * m", Holds),
        ("平らな行列・幅 3", &["0 <= i", "i < n", "0 <= j", "j < 3"], "0 <= i * 3 + j and i * 3 + j < n * 3", Holds),
        ("連結の後ろ側", &["0 <= i", "i < n + m", "i >= n"], "0 <= i - n and i - n < m", Holds),
        ("0 でない", &["d > 0"], "d >= 1", Holds),
        ("長さは 0 以上", &[], "len(xs) >= 0", Holds),
        ("長さは負にならない", &[], "len(xs) < 0", Fails),
    ];
    for (name, facts, goal, want) in cases {
        assert_eq!(judge(facts, goal), *want, "{name}: {facts:?} |- {goal}");
    }
}

/// `!=`・`or`・`not`・等式で分かった記号を積の中まで置き換える形。
#[test]
fn case_splits_and_substitution() {
    use Verdict::{Fails, Holds, Unknown};
    let cases: &[(&[&str], &str, Verdict)] = &[
        // 早期の return の後（`if len(a) == 3: return`）は `!=` が事実
        (&["n != 3"], "n == 3", Fails),
        (&["n >= 3", "n != 3"], "n > 3", Holds),
        (&["n >= 0", "n != 0"], "n >= 1", Holds),
        (&["not (n < 3)"], "n >= 3", Holds),
        (&["n == 1 or n == 2"], "1 <= n and n <= 2", Holds),
        (&["n == 1 or n == 2"], "n == 1", Unknown),
        (&["n < 0 or n > 5", "n > 0"], "n >= 6", Holds),
        (&["r == 2", "c == 3", "k == r * c"], "k == 6", Holds),
        (&["r == 2", "c == 3", "k == 5"], "k == r * c", Fails),
        (&["k == min(n, m)", "0 <= i", "i < k"], "i < n and i < m", Holds),
        (&["k == max(n, m)", "i < n"], "i < k", Holds),
        (&["k == max(0, n)", "n > 0"], "k == n", Holds),
        // 偶数と奇数は等しくならない
        (&["a == 2 * x", "b == 2 * y + 1"], "a == b", Fails),
        (&["2 * x == 3"], "1 == 2", Holds),
        // 矛盾した事実（通らない枝）の下では何でも成り立つ
        (&["n > 3", "n < 2"], "n == 100", Holds),
        // 判定できない条件は何も言わない
        (&["f(n)"], "n == 1", Unknown),
        (&[], "f(n)", Unknown),
        (&["n == 1"], "n == 1 or f(n)", Holds),
        (&["n == 1"], "n == 2 and f(n)", Fails),
        (&["i % n == 0", "n > 0", "0 <= i", "i < n"], "i == 0", Unknown),
        (&["x == 7 // 2", "y == -7 // 2", "z == -7 % 3"], "x == 3 and y == -4 and z == 2", Holds),
        (&["x == 1 << 4", "0 <= i", "i < 32"], "i >> 1 < x", Holds),
        (&["x == n ** 2", "n == 3"], "x == 9", Holds),
    ];
    for (facts, goal, want) in cases {
        assert_eq!(judge(facts, goal), *want, "{facts:?} |- {goal}");
    }
}

/// 事実が多い・絡むときは、時間をかけずに「不明」で止まる。長い鎖はつながる。
#[test]
fn many_facts_stay_fast() {
    let start = std::time::Instant::now();
    let chain: Vec<String> = (0..40).map(|k| format!("n{k} <= n{}", k + 1)).chain(["0 <= i".into(), "i < n0".into()]).collect();
    let chain: Vec<&str> = chain.iter().map(String::as_str).collect();
    assert_eq!(judge(&chain, "0 <= i and i < n40"), Verdict::Holds);
    // 3 つずつの変数が絡む 30 個の不等式
    let tangled: Vec<String> = (0..30u32)
        .map(|k| format!("x{} + {} * x{} <= 2 * x{} + {}", k % 10, k % 3 + 1, (k * 7 + 3) % 10, (k * 3 + 1) % 10, k % 9))
        .collect();
    let tangled: Vec<&str> = tangled.iter().map(String::as_str).collect();
    assert_eq!(judge(&tangled, "x0 < x1"), Verdict::Unknown);
    assert!(start.elapsed().as_secs_f64() < 2.0, "took {:?}", start.elapsed());
}

/// 値の番号: 中身が同じ値は同じ番号、違う値は違う番号（整数でない値テンプレート）。
#[test]
fn codes_of_values() {
    let mut t = Terms::default();
    let (a, b) = (t.text("a"), t.text("b"));
    let ab = t.text("ab");
    assert_eq!(t.concat(&a, &b), ab);
    assert_eq!(t.repeated(&a, &Poly::constant(3)), Some(t.text("aaa")));
    assert_eq!(t.repeated(&Poly::constant(-1), &a), Some(t.text("")));
    assert_eq!(t.repeated(&a, &Poly::constant(1 << 40)), None, "too long to write");
    // つなぎ方の順は、番号に出ない
    let (x, y) = (t.poly(Term::Int(1)), t.poly(Term::Int(2)));
    let (left, right) = (t.concat(&x, &a), t.concat(&a, &y));
    assert_eq!(t.concat(&left, &y), t.concat(&x, &right));
    assert_ne!(t.concat(&x, &y), t.concat(&y, &x));
    // どの 2 つも違う値
    let bytes = t.lit(Lit::Bytes(b"a".to_vec()), String::new);
    let yes = t.bool_code(&Cond::True).expect("a constant");
    let one_a = t.items(Group::Tuple, vec![Poly::constant(1), a.clone()]);
    let a_one = t.items(Group::Tuple, vec![a.clone(), Poly::constant(1)]);
    let listed = t.items(Group::List, vec![Poly::constant(1), a.clone()]);
    let all = [Poly::constant(0), Poly::constant(1), Terms::none(), yes, Terms::float(0.0), Terms::float(1.0), Terms::float(f64::NAN), a, b, bytes, one_a, a_one, listed];
    for (i, p) in all.iter().enumerate() {
        for (j, q) in all.iter().enumerate() {
            let want = if i == j { Verdict::Holds } else { Verdict::Fails };
            assert_eq!(super::linear::judge(&[], &Cond::eq(p, q)), want, "{} == {}", t.show(p), t.show(q));
        }
    }
    assert_eq!(Terms::float(0.0), Terms::float(-0.0));
    // 大小は番号の大小と同じ
    let sorted = [f64::NEG_INFINITY, -2.5, -0.5, 0.0, 1e-300, 0.5, 2.5, f64::INFINITY];
    assert!(sorted.windows(2).all(|w| Terms::float(w[0]).as_const() < Terms::float(w[1]).as_const()));
}

/// 値の番号どうしの `!=` は、いくつあっても場合分けにならない。どの式とも結び付かない旗も、消去の相手にならない。
#[test]
fn free_symbols_stay_fast() {
    let start = std::time::Instant::now();
    let x = |k: u32| Poly::atom(k);
    let mut facts: Vec<Cond> = (0..40).flat_map(|a| (0..a).map(move |b| Cond::ne(&x(a), &x(b)))).collect();
    facts.extend((100..300).flat_map(|k| [Cond::Ge(x(k)), Cond::le(&x(k), &Poly::constant(1))]));
    facts.push(Cond::ne(&x(100), &x(0)));
    assert_eq!(super::linear::judge(&facts, &Cond::eq(&x(0), &x(1))), Verdict::Fails);
    assert_eq!(super::linear::judge(&facts, &Cond::eq(&x(0), &x(50))), Verdict::Unknown);
    // 範囲の空の旗は、ほかと結び付いていなくても矛盾
    facts.push(Cond::Ge(x(150).add_const(-2).expect("small")));
    facts.push(Cond::ne(&x(150), &x(100)));
    assert_eq!(super::linear::judge(&facts, &Cond::eq(&x(100), &x(0))), Verdict::Holds);
    assert!(start.elapsed().as_secs_f64() < 2.0, "took {:?}", start.elapsed());
}

/// 係数があふれる式は「不明」になる（黙って回り込まない）。
#[test]
fn overflow_is_unknown() {
    let big = i64::MAX;
    let product = format!("n * {big} * {big} * {big}");
    assert_eq!(judge(&["n >= 1"], &format!("{product} >= 1")), Verdict::Unknown);
    assert_eq!(judge(&[], &format!("n < n + {big}")), Verdict::Holds);
}

/// 健全さ: 「合う」「合わない」と答えたら、小さい範囲の全部の値で本当にそうなっている（反例が無い）。
#[test]
fn verdicts_agree_with_brute_force() {
    // 決まった種の乱数（線形合同法）
    let mut seed = 20_261_223u64;
    let mut next = move |n: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % n
    };
    /// 変数 `v` の値での、多項式の値。
    fn value(p: &Poly, v: &[i128; 3]) -> i128 {
        p.terms().map(|(m, c)| c * m.iter().map(|a| v[*a as usize]).product::<i128>()).sum()
    }
    fn truth(c: &Cond, v: &[i128; 3]) -> bool {
        match c {
            Cond::True => true,
            Cond::False => false,
            Cond::Ge(p) => value(p, v) >= 0,
            Cond::Eq(p) => value(p, v) == 0,
            Cond::Ne(p) => value(p, v) != 0,
            Cond::And(cs) => cs.iter().all(|c| truth(c, v)),
            Cond::Or(cs) => cs.iter().any(|c| truth(c, v)),
            Cond::Opaque => panic!("not generated"),
        }
    }
    fn random_cond(next: &mut dyn FnMut(u64) -> u64, depth: u32) -> Cond {
        if depth > 0 && next(4) == 0 {
            let cs = (0..2).map(|_| random_cond(next, depth - 1)).collect();
            return if next(2) == 0 { Cond::And(cs) } else { Cond::Or(cs) };
        }
        let mut p = Poly::constant(next(9) as i128 - 4);
        for a in 0..3 {
            p = p.add_scaled(&Poly::atom(a), next(7) as i128 - 3).unwrap();
        }
        // ときどき積の項を混ぜる
        if next(4) == 0 {
            let q = Poly::atom(next(3) as u32).mul(&Poly::atom(next(3) as u32)).unwrap();
            p = p.add_scaled(&q, next(3) as i128 - 1).unwrap();
        }
        match next(4) {
            0 | 1 => Cond::Ge(p),
            2 => Cond::Eq(p),
            _ => Cond::Ne(p),
        }
    }
    let (mut holds, mut fails) = (0, 0);
    // 2026-12-23 に 4000 例・各変数 -5..=5 で反例が無いことを確かめた。常設するのは 1 秒で終わる大きさ
    for _ in 0..400 {
        let facts: Vec<Cond> = (0..1 + next(4)).map(|_| random_cond(&mut next, 1)).collect();
        let goal = random_cond(&mut next, 2);
        let verdict = super::linear::judge(&facts, &goal);
        if verdict == Verdict::Unknown {
            continue;
        }
        *(if verdict == Verdict::Holds { &mut holds } else { &mut fails }) += 1;
        for k in 0..7i128.pow(3) {
            let v = [k % 7 - 3, k / 7 % 7 - 3, k / 49 - 3];
            if facts.iter().all(|f| truth(f, &v)) {
                assert_eq!(truth(&goal, &v), verdict == Verdict::Holds, "{facts:?} |- {goal:?} at {v:?}: {verdict:?}");
            }
        }
    }
    // 試験そのものが空回りしていないこと
    assert!(holds > 10 && fails > 10, "holds {holds}, fails {fails}");
}
