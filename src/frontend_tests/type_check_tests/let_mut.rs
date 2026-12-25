// type_check_tests/let_mut.rs — `let` / `mut` をシグネチャの一部として比べる検査（open_bugs.md の #47 / #48）:
// 関数の型・trait / protocol の実装・オーバーロード。
    use super::*;

    const FNS: &str = concat!(
        "fn shorten(mut xs: list[int]) -> int:\n",
        "    return xs.pop()\n",
        "fn size(let xs: list[int]) -> int:\n",
        "    return len(xs)\n",
    );

    /// `mut` の仮引数の関数は、`let` と書いた型へ入らない。逆は入る。
    #[test]
    fn a_mut_function_does_not_go_into_a_let_function_type() {
        assert!(err(&format!("{FNS}let f: function[let list[int]]->int = shorten\n")));
        assert!(ok(&format!("{FNS}let f: function[mut list[int]]->int = size\n")));
        assert!(ok(&format!("{FNS}let f: function[mut list[int]]->int = shorten\n")));
    }

    /// 関数の型の引数の中では向きが逆になる（受け取る側が `mut` で呼ぶ関数を、`let` で呼ぶ関数の代わりにはできる）。
    #[test]
    fn the_rule_is_reversed_inside_a_function_parameter() {
        let src = |given: &str, wanted: &str| {
            format!(
                "fn call(let g: function[{given} list[int]]->int) -> int:\n    return g([1])\n\
                 let f: function[let function[{wanted} list[int]]->int]->int = call\n"
            )
        };
        assert!(ok(&src("mut", "let")));
        assert!(ok(&src("mut", "mut")));
        assert!(err(&src("let", "mut")));
    }

    fn reason_of(errs: &[StaticTypeError]) -> Vec<&str> {
        errs.iter()
            .filter_map(|e| match &e.kind {
                TypeErrorKind::Definition(
                    DefinitionError::TraitConformanceFailed { reason, .. } | DefinitionError::ProtocolConformanceFailed { reason, .. },
                ) => Some(reason.as_str()),
                _ => None,
            })
            .collect()
    }

    /// 宣言と実装の (`self` の `mut`・引数の修飾子) の組ごとの、クラスの定義のエラー。
    fn implement(kind: &str, declared: (&str, &str), own: (&str, &str)) -> Vec<StaticTypeError> {
        let (base, use_it) = if kind == "trait" { ("(P)", "") } else { ("", "let p: P = C()\n") };
        check(&format!(
            "{kind} P:\n    fn m({}, {} xs: list[int]) -> int:\n        ...\n\
             class C{base}:\n    fn m({}, {} xs: list[int]) -> int:\n        return len(xs)\n{use_it}",
            declared.0, declared.1, own.0, own.1
        ))
    }

    #[test]
    fn traits_and_protocols_compare_let_and_mut() {
        for kind in ["trait", "protocol"] {
            let errs = implement(kind, ("self", "let"), ("self", "mut"));
            assert!(matches!(reason_of(&errs)[..], [r] if r.contains("takes `xs` as `mut`")), "{kind}: {errs:?}");
            let errs = implement(kind, ("self", "let"), ("mut self", "let"));
            assert!(matches!(reason_of(&errs)[..], [r] if r.contains("takes `mut self`")), "{kind}: {errs:?}");
            // 書き換えないだけの実装と、同じ宣言は合う
            assert!(implement(kind, ("mut self", "mut"), ("self", "let")).is_empty(), "{kind}");
            assert!(implement(kind, ("mut self", "mut"), ("mut self", "mut")).is_empty(), "{kind}");
        }
    }

    fn indistinguishable(src: &str) -> usize {
        check(src).iter().filter(|e| matches!(e.kind, TypeErrorKind::Call(CallError::OverloadNotDistinguishable { .. }))).count()
    }

    /// `let` / `mut`・戻り値の型だけが違う定義は、どの種類でもオーバーロードにならない。
    #[test]
    fn overloads_may_not_differ_only_in_let_mut_or_the_return_type() {
        let pairs = [
            ("fn f(let x: list[int]) -> int:\n    return 1\n", "fn f(mut x: list[int]) -> int:\n    return 2\n"),
            ("fn f(let x: int) -> int:\n    return 1\n", "fn f(let x: int) -> str:\n    return \"a\"\n"),
            ("fn f[T](let x: list[T]) -> int:\n    return 1\n", "fn f[U](mut x: list[U]) -> int:\n    return 2\n"),
            ("gen f(let x: int) -> int:\n    yield 1\n", "gen f(let x: int) -> str:\n    yield \"a\"\n"),
        ];
        for (a, b) in pairs {
            assert_eq!(indistinguishable(&format!("{a}{b}")), 1, "{a}{b}");
        }
        let members = "    fn f(self) -> int:\n        ...\n    fn f(mut self) -> int:\n        ...\n";
        assert_eq!(indistinguishable(&format!("trait P:\n{members}")), 1);
        assert_eq!(indistinguishable(&format!("protocol P:\n{members}")), 1);
    }

    /// `__cast__[T]` は変換先が違えば別の定義。
    #[test]
    fn casts_to_different_types_are_different_definitions() {
        let cast = |t: &str, v: &str| format!("    fn __cast__[{t}](self) -> {t}:\n        return {v}\n");
        let class = |a: &str, b: &str| format!("class C:\n    let n: int\n{a}{b}");
        assert_eq!(indistinguishable(&class(&cast("int", "1"), &cast("str", "\"a\""))), 0);
        assert_eq!(indistinguishable(&class(&cast("int", "1"), &cast("int", "2"))), 1);
    }
