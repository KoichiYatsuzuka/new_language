// frontend_tests/parser_tests.rs — 構文解析器(Parser)の単体テスト。

mod alias;
mod metafn;
mod traits;

    use crate::ast::{BinOp, CallArg, Expr, FieldKind, Stmt, UnaryOp};
    use crate::lexer::Lexer;
    use crate::parser::Parser;

    /// テスト用ヘルパー: ソース文字列を解析して AST を返す。
    fn parse(source: &str) -> Vec<Stmt> {
        let tokens = Lexer::new(source, "").tokenize();
        Parser::new(tokens, None)
            .parse_program()
            .expect("parse error")
    }

    /// テスト用ヘルパー: パースエラーが発生することを確認してエラーメッセージを返す。
    fn parse_fails(source: &str) -> String {
        let tokens = Lexer::new(source, "").tokenize();
        Parser::new(tokens, None)
            .parse_program()
            .expect_err("expected parse error")
    }

    /// `for mut` / 内包の `for mut` / `except E as mut e`（pandas_import_plan.md の D-11・2-10）。書かなければ偽。
    #[test]
    fn test_mut_implicit_bindings() {
        let stmts = parse("for mut a, b in xs:\n    pass\nfor c in xs:\n    pass\n");
        assert!(matches!(&stmts[0], Stmt::For { targets, mut_targets: true, .. } if targets.len() == 2));
        assert!(matches!(&stmts[1], Stmt::For { mut_targets: false, .. }));
        let stmts = parse("let ys = [x for mut x in xs]\n");
        assert!(matches!(&stmts[0], Stmt::Let(_, _, Expr::ForExpr { mut_targets: true, .. }, _)), "{stmts:?}");
        let stmts = parse("try:\n    pass\nexcept E as mut e:\n    pass\nexcept F as f:\n    pass\n");
        let Stmt::Try { handlers, .. } = &stmts[0] else { panic!("{stmts:?}") };
        assert!(handlers[0].name_mut && handlers[0].name.as_deref() == Some("e"));
        assert!(!handlers[1].name_mut && handlers[1].name.as_deref() == Some("f"));
    }

    /// 添字の項にスライス・`...` を書ける（`a[1:, 0]`・`a[..., 0]`・pandas_import_plan.md の 2-3）。`xs[1::2]` の `::` は
    /// スライスの区切りで、名前と `.` が続くときだけトレイトの指定。
    #[test]
    fn test_subscript_items_slices_and_ellipsis() {
        use crate::ast::SeqEntry;
        let index_of = |src: &str| match parse(src).remove(0) {
            Stmt::Expr(Expr::Subscript { index, .. }, ..) => *index,
            other => panic!("{other:?}"),
        };
        let Expr::Tuple(items) = index_of("a[1:, 0]\n") else { panic!() };
        assert!(matches!(&items[..], [SeqEntry::Item(Expr::Slice { begin: Some(_), end: None, step: None }), SeqEntry::Item(Expr::Int(0))]));
        let Expr::Tuple(items) = index_of("a[..., ::2]\n") else { panic!() };
        assert!(matches!(&items[0], SeqEntry::Item(Expr::Ident { name, .. }) if name == "Ellipsis"));
        assert!(matches!(&items[1], SeqEntry::Item(Expr::Slice { begin: None, end: None, step: Some(_) })));
        assert!(matches!(index_of("a[...]\n"), Expr::Ident { name, .. } if name == "Ellipsis"));
        assert!(matches!(index_of("xs[1::2]\n"), Expr::Slice { begin: Some(_), end: None, step: Some(_) }));
        assert!(matches!(index_of("xs[i::k]\n"), Expr::Slice { begin: Some(_), end: None, step: Some(_) }));
        assert!(matches!(&parse("p::Scored.score\n")[0], Stmt::Expr(Expr::TraitAccess { trait_name, .. }, ..) if trait_name == "Scored"));
    }

    /// literal_expr のテスト。
    #[test]
    fn test_literal_expr() {
        let stmts = parse("42");
        assert!(matches!(stmts[0], Stmt::Expr(Expr::Int(42), ..)));
    }

    /// freeze_stmt のテスト。
    #[test]
    fn test_freeze_stmt() {
        let stmts = parse("mut x = 5\nfreeze x\n");
        assert!(matches!(&stmts[0], Stmt::Mut(name, ..) if name == "x")); // ..: ignores type_ann field
        assert!(matches!(&stmts[1], Stmt::Freeze(name, ..) if name == "x"));
    }

    /// freeze_requires_ident のテスト。
    #[test]
    fn test_freeze_requires_ident() {
        let tokens = crate::lexer::Lexer::new("freeze 42\n", "").tokenize();
        let err = Parser::new(tokens, None)
            .parse_program()
            .expect_err("expected parse error");
        assert!(err.contains("expected identifier"), "got: {err}");
    }

    /// let_decl のテスト。
    #[test]
    fn test_let_decl() {
        let stmts = parse("let x = 10");
        assert!(matches!(&stmts[0], Stmt::Let(name, _, Expr::Int(10), _) if name == "x"));
    }

    /// mut_decl のテスト。
    #[test]
    fn test_mut_decl() {
        let stmts = parse("mut y = 3.14");
        assert!(matches!(&stmts[0], Stmt::Mut(name, _, Expr::Float(_), _) if name == "y"));
    }

    /// assign のテスト。
    #[test]
    fn test_assign() {
        let stmts = parse("mut x = 0\nx = 5");
        assert!(matches!(&stmts[1], Stmt::Assign { name, value: Expr::Int(5), .. } if name == "x"));
    }

    /// compound_assign のテスト。
    #[test]
    fn test_compound_assign() {
        let stmts = parse("mut x = 0\nx += 1");
        assert!(matches!(
            &stmts[1],
            Stmt::CompoundAssign { name, op: BinOp::Add, value: Expr::Int(1), .. } if name == "x"
        ));
    }

    /// binop_precedence のテスト。
    #[test]
    fn test_binop_precedence() {
        let stmts = parse("2 + 3 * 4");
        if let Stmt::Expr(Expr::BinOp {
            op: BinOp::Add,
            right,
            ..
        }, ..) = &stmts[0]
        {
            assert!(matches!(right.as_ref(), Expr::BinOp { op: BinOp::Mul, .. }));
        } else {
            panic!("unexpected AST");
        }
    }

    /// call_expr のテスト。
    #[test]
    fn test_call_expr() {
        let stmts = parse(r#"print("hello")"#);
        assert!(matches!(&stmts[0], Stmt::Expr(Expr::Call { .. }, ..)));
    }

    /// unary_neg のテスト。
    #[test]
    fn test_unary_neg() {
        let stmts = parse("-5");
        assert!(matches!(
            &stmts[0],
            Stmt::Expr(Expr::UnaryOp {
                op: UnaryOp::Neg,
                ..
            }, ..)
        ));
    }

    /// power_right_assoc のテスト。
    #[test]
    fn test_power_right_assoc() {
        let stmts = parse("2 ** 3 ** 2");
        if let Stmt::Expr(Expr::BinOp {
            op: BinOp::Pow,
            right,
            ..
        }, ..) = &stmts[0]
        {
            assert!(matches!(right.as_ref(), Expr::BinOp { op: BinOp::Pow, .. }));
        } else {
            panic!("unexpected AST");
        }
    }

    /// if_stmt のテスト。
    #[test]
    fn test_if_stmt() {
        let stmts = parse("if True:\n    pass\n");
        assert!(matches!(&stmts[0], Stmt::If { branches, else_body: None, span: _ } if branches.len() == 1));
    }

    /// if_else_stmt のテスト。
    #[test]
    fn test_if_else_stmt() {
        let stmts = parse("if True:\n    pass\nelse:\n    pass\n");
        assert!(matches!(
            &stmts[0],
            Stmt::If {
                else_body: Some(_),
                ..
            }
        ));
    }

    /// if_elif_else_stmt のテスト。
    #[test]
    fn test_if_elif_else_stmt() {
        let stmts = parse("if True:\n    pass\nelif False:\n    pass\nelse:\n    pass\n");
        if let Stmt::If {
            branches,
            else_body,
            span: _,
        } = &stmts[0]
        {
            assert_eq!(branches.len(), 2);
            assert!(else_body.is_some());
        } else {
            panic!("expected If");
        }
    }

    /// while_stmt のテスト。
    #[test]
    fn test_while_stmt() {
        let stmts = parse("while True:\n    break\n");
        assert!(matches!(&stmts[0], Stmt::While { .. }));
    }

    /// for_stmt のテスト。
    #[test]
    fn test_for_stmt() {
        let stmts = parse("for i in [1, 2, 3]:\n    pass\n");
        assert!(matches!(&stmts[0], Stmt::For { targets, .. } if targets == &["i"]));
    }

    /// block_stmt のテスト。
    #[test]
    fn test_block_stmt() {
        let stmts = parse("block:\n    pass\n");
        assert!(matches!(&stmts[0], Stmt::Block(_)));
    }

    /// list_literal のテスト。
    #[test]
    fn test_list_literal() {
        let stmts = parse("[1, 2, 3]");
        assert!(matches!(&stmts[0], Stmt::Expr(Expr::List(..), ..)));
    }

    // --- fn ---

    /// fn_def のテスト。
    #[test]
    fn test_fn_def() {
        let stmts = parse("fn add(a, b):\n    pass\n");
        assert!(matches!(&stmts[0], Stmt::FnDef { name, .. } if name == "add"));
    }

    /// fn_no_params のテスト。
    #[test]
    fn test_fn_no_params() {
        let stmts = parse("fn hello():\n    pass\n");
        if let Stmt::FnDef { params, .. } = &stmts[0] {
            assert!(params.is_empty());
        } else {
            panic!("expected FnDef");
        }
    }

    /// fn_mut_param のテスト。
    #[test]
    fn test_fn_mut_param() {
        let stmts = parse("fn modify(mut x):\n    pass\n");
        if let Stmt::FnDef { params, .. } = &stmts[0] {
            assert!(params[0].mutable);
            assert_eq!(params[0].name, "x");
        } else {
            panic!("expected FnDef");
        }
    }

    /// fn_type_annotations のテスト。
    #[test]
    fn test_fn_type_annotations() {
        let stmts = parse("fn add(a: int, b: int) -> int:\n    pass\n");
        if let Stmt::FnDef { params, .. } = &stmts[0] {
            assert_eq!(params.len(), 2);
            assert_eq!(params[0].name, "a");
            assert_eq!(params[1].name, "b");
        } else {
            panic!("expected FnDef");
        }
    }

    /// fn_generic_type_annotation のテスト。
    #[test]
    fn test_fn_generic_type_annotation() {
        let stmts = parse("fn first(items: list[int]) -> int:\n    pass\n");
        assert!(matches!(&stmts[0], Stmt::FnDef { name, .. } if name == "first"));
    }

    /// fn_with_body のテスト。
    #[test]
    fn test_fn_with_body() {
        let stmts = parse("fn abs(x):\n    if x < 0:\n        return -x\n    return x\n");
        if let Stmt::FnDef { body, .. } = &stmts[0] {
            assert_eq!(body.len(), 2);
        } else {
            panic!("expected FnDef");
        }
    }

    // --- class ---

    /// class_empty のテスト。
    #[test]
    fn test_class_empty() {
        let stmts = parse("class Foo:\n    pass\n");
        assert!(matches!(&stmts[0], Stmt::ClassDef { name, bases, .. }
            if name == "Foo" && bases.is_empty()));
    }

    /// class_with_non_trait_base_errors のテスト。
    #[test]
    fn test_class_with_non_trait_base_errors() {
        let err = parse_fails("class Bar(Foo):\n    pass\n");
        assert!(err.contains("cannot inherit from `Foo`"), "got: {err}");
    }

    /// class_multiple_non_trait_bases_errors のテスト。
    #[test]
    fn test_class_multiple_non_trait_bases_errors() {
        let err = parse_fails("class C(A, B):\n    pass\n");
        assert!(err.contains("cannot inherit from"), "got: {err}");
    }

    /// protected_in_class_is_parse_err のテスト。
    #[test]
    fn test_protected_in_class_is_parse_err() {
        let err = parse_fails("class MyClass:\n    protected:\n    mut z: int\n");
        assert!(err.contains("ParseError"), "got: {err}");
        assert!(err.contains("protected"), "got: {err}");
    }

    /// class_with_method のテスト。
    #[test]
    fn test_class_with_method() {
        let stmts = parse("class Foo:\n    fn greet(self):\n        pass\n");
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            assert!(matches!(&body[0], Stmt::FnDef { name, .. } if name == "greet"));
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_multiple_methods のテスト。
    #[test]
    fn test_class_multiple_methods() {
        let src = "class Counter:\n    fn inc(mut self):\n        pass\n    fn dec(mut self):\n        pass\n";
        let stmts = parse(src);
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            assert_eq!(body.len(), 2);
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_method_with_params のテスト。
    #[test]
    fn test_class_method_with_params() {
        let src = "class Adder:\n    fn add(self, a: int, b: int) -> int:\n        pass\n";
        let stmts = parse(src);
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            if let Stmt::FnDef { params, .. } = &body[0] {
                assert_eq!(params.len(), 3); // self, a, b
            } else {
                panic!("expected FnDef");
            }
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_with_field_and_method のテスト。
    #[test]
    fn test_class_with_field_and_method() {
        let src = "class Point:\n    mut x: int = 0\n    mut y: int = 0\n    fn move(mut self, dx: int, dy: int) -> None:\n        pass\n";
        let stmts = parse(src);
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            assert_eq!(body.len(), 3);
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_field_parsed_as_field_stmt のテスト。
    #[test]
    fn test_class_field_parsed_as_field_stmt() {
        let src = "class Foo:\n    mut x: int = 0\n    let y: str = \"\"\n";
        let stmts = parse(src);
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            assert!(
                matches!(&body[0], Stmt::Field { name, kind: FieldKind::Mut, type_ann, .. }
                if name == "x" && type_ann == "int")
            );
            assert!(
                matches!(&body[1], Stmt::Field { name, kind: FieldKind::Let, type_ann, .. }
                if name == "y" && type_ann == "str")
            );
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_auto_init_generated のテスト。
    #[test]
    fn test_class_auto_init_generated() {
        let src = "class Point:\n    mut x: int\n    mut y: int\n";
        let stmts = parse(src);
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            let init = body
                .iter()
                .find(|stmt| matches!(stmt, Stmt::FnDef { name, .. } if name == "__init__"));
            assert!(
                init.is_some(),
                "auto __init__ should be present for required fields"
            );
            if let Some(Stmt::FnDef {
                params,
                return_type,
                ..
            }) = init
            {
                assert_eq!(params.len(), 3); // self + x + y
                assert_eq!(params[0].name, "self");
                assert_eq!(params[1].name, "x");
                assert_eq!(params[2].name, "y");
                assert_eq!(params[1].type_ann.as_deref(), Some("int"));
                assert_eq!(return_type.as_deref(), Some("None"));
            }
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_auto_init_not_generated_all_fields_have_defaults のテスト。
    #[test]
    fn test_class_auto_init_not_generated_all_fields_have_defaults() {
        let src = "class Point:\n    mut x: int = 0\n    mut y: int = 0\n";
        let stmts = parse(src);
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            let init = body
                .iter()
                .find(|stmt| matches!(stmt, Stmt::FnDef { name, .. } if name == "__init__"));
            assert!(
                init.is_none(),
                "no auto __init__ when all fields have defaults"
            );
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_auto_init_generated_with_list_field のテスト。
    #[test]
    fn test_class_auto_init_generated_with_list_field() {
        let src = "class Foo:\n    mut items: list[int]\n";
        let stmts = parse(src);
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            let init = body
                .iter()
                .find(|stmt| matches!(stmt, Stmt::FnDef { name, .. } if name == "__init__"));
            assert!(
                init.is_some(),
                "auto __init__ should be present for required fields"
            );
            if let Some(Stmt::FnDef { params, .. }) = init {
                assert_eq!(params[1].type_ann.as_deref(), Some("list[int]"));
            }
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_auto_init_override_exact_match のテスト。
    #[test]
    fn test_class_auto_init_override_exact_match() {
        let src = "class Foo:\n    mut x: int\n    fn __init__(mut self, x: int) -> None:\n        self.x = x\n";
        let stmts = parse(src);
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            let inits: Vec<_> = body
                .iter()
                .filter(|stmt| matches!(stmt, Stmt::FnDef { name, .. } if name == "__init__"))
                .collect();
            assert_eq!(
                inits.len(),
                1,
                "exact-match explicit __init__ overrides auto-init"
            );
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_auto_init_overload_different_sig のテスト。
    #[test]
    fn test_class_auto_init_overload_different_sig() {
        let src = "class Foo:\n    mut x: int\n    fn __init__(mut self, x: int, y: int) -> None:\n        self.x = x\n";
        let stmts = parse(src);
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            let inits: Vec<_> = body
                .iter()
                .filter(|stmt| matches!(stmt, Stmt::FnDef { name, .. } if name == "__init__"))
                .collect();
            assert_eq!(
                inits.len(),
                2,
                "different-sig explicit __init__ + auto-init both present"
            );
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_auto_init_not_generated_without_required_fields のテスト。
    #[test]
    fn test_class_auto_init_not_generated_without_required_fields() {
        let src = "class Foo:\n    fn greet(self) -> str:\n        pass\n";
        let stmts = parse(src);
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            let init = body
                .iter()
                .find(|stmt| matches!(stmt, Stmt::FnDef { name, .. } if name == "__init__"));
            assert!(
                init.is_none(),
                "no auto __init__ when there are no required fields"
            );
        } else {
            panic!("expected ClassDef");
        }
    }

    /// class_field_requires_type_annotation のテスト。
    #[test]
    fn test_class_field_requires_type_annotation() {
        let result = std::panic::catch_unwind(|| parse("class Foo:\n    mut x = 0\n"));
        assert!(
            result.is_err(),
            "missing type annotation should cause a parse error"
        );
    }

    /// nested_if のテスト。
    #[test]
    fn test_nested_if() {
        let src = "if True:\n    if False:\n        pass\n    pass\n";
        let stmts = parse(src);
        if let Stmt::If { branches, .. } = &stmts[0] {
            assert_eq!(branches[0].1.len(), 2);
        } else {
            panic!("expected If");
        }
    }

// ---------------------------------------------------------------------------
// 同梱 `.pyi` スタブ（BYTECODE_VM_PLAN #19 / 群6 S4）
// ---------------------------------------------------------------------------

/// 同梱スタブの宣言（インデント 0 の `def` / `class` と注釈のある大域変数）が、**行単位の抽出器で 1 つも落ちない**こと
/// （pandas_import_plan.md の 1-6）。
///
/// ⚠⚠ 同梱スタブは抽出器だけで読む（`build_py_type_body`）。抽出器は読めない形を黙って飛ばすので、スタブを
///   作り直したときに宣言が消えても気付けない（以前は「Python から Arrow への変換器をエラー無しで通る」を見ていた）。
///   ⇒ ここで名前を突き合わせる。
#[test]
fn bundled_stubs_lose_no_declarations() {
    use crate::ast::Stmt;
    for name in crate::py_stubs::builtin_stub_names() {
        let src = crate::py_stubs::builtin_stub(&[name.to_string()])
            .unwrap_or_else(|| panic!("同梱スタブ '{name}' が引けない"));
        let got: std::collections::HashSet<String> = crate::parser::py_stub_extract::extract_py_type_stubs_raw(src)
            .into_iter()
            .filter_map(|s| match s {
                // `class X(Protocol)` は protocol の宣言（pandas_import_plan.md の 6-9）
                Stmt::FnDef { name, .. } | Stmt::ClassDef { name, .. } | Stmt::ProtocolDef { name, .. } | Stmt::Let(name, ..) => {
                    Some(name)
                }
                _ => None,
            })
            .collect();
        for line in src.lines() {
            let head = line.trim_end();
            let decl = head
                .strip_prefix("def ")
                .or_else(|| head.strip_prefix("async def "))
                .or_else(|| head.strip_prefix("class "))
                .map(|r| r.split(|c: char| c == '(' || c == ':' || c == '[').next().unwrap_or("").trim())
                .or_else(|| match head.split_once(':') {
                    // 注釈のある大域変数（`version: str`）
                    Some((n, _)) if !head.starts_with(char::is_whitespace)
                        && !n.is_empty()
                        && n.chars().all(|c| c.is_alphanumeric() || c == '_') => Some(n),
                    _ => None,
                });
            let Some(decl) = decl else { continue };
            if decl.is_empty() || decl.starts_with('_') {
                continue;
            }
            assert!(got.contains(decl), "同梱スタブ '{name}' の宣言 '{decl}' が抽出器で落ちた（{head}）");
        }
    }
}

/// 同梱スタブの関数が**戻り値型つきで**取り込まれること（手で書いた `math`・typeshed から作った `sys`）。
///
/// ⚠ 宣言が取り込まれても `-> float` が落ちていれば型予測は効かない（`Any` になる）。戻り値型まで見る。
#[test]
fn bundled_stubs_carry_return_types() {
    use crate::ast::Stmt;
    for (module, func, want) in [("math", "sqrt", "float"), ("sys", "getrecursionlimit", "int")] {
        let src = crate::py_stubs::builtin_stub(&[module.to_string()]).expect("同梱スタブ");
        let body = crate::parser::py_stub_extract::extract_py_type_stubs_raw(src);
        let ret = body
            .iter()
            .find_map(|s| match s {
                Stmt::FnDef { name, return_type, .. } if name == func => Some(return_type.clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{module} スタブに {func} がある"));
        assert_eq!(ret.as_deref(), Some(want), "{module}.{func} の戻り値型が落ちている");
    }
}

/// `x is Stack[int]` は型式として読む（フェーズ10 10-10。以前は `[` で ParseError）。
#[test]
fn is_guard_accepts_template_instance() {
    let stmts = parse("let b = s is Stack[int]\nlet c = p is not Pair[str, int]\n");
    match &stmts[0] {
        Stmt::Let(_, _, Expr::IsType { type_name, negated: false, .. }, _) => assert_eq!(type_name, "Stack[int]"),
        other => panic!("expected IsType, got {other:?}"),
    }
    match &stmts[1] {
        Stmt::Let(_, _, Expr::IsType { type_name, negated: true, .. }, _) => assert_eq!(type_name, "Pair[str,int]"),
        other => panic!("expected IsType, got {other:?}"),
    }
}

/// `match` の `is` アームも同じ（`is Stack[int]:`）。
#[test]
fn match_is_arm_accepts_template_instance() {
    let stmts = parse("match s:\n    is Stack[int]:\n        print(1)\n    is Box:\n        print(2)\n");
    let Stmt::Match { arms, .. } = &stmts[0] else { panic!("expected match") };
    assert!(matches!(&arms[0].pattern, crate::ast::MatchPattern::IsType(t) if t == "Stack[int]"));
    assert!(matches!(&arms[1].pattern, crate::ast::MatchPattern::IsType(t) if t == "Box"));
}

/// このファイルのテンプレートの名前に付いた `[..]` は、呼び出しでなくても具体化（フェーズ10 10-9）。
/// テンプレートでない名前の添字（`xs[0].n`）は従来どおり添字。
#[test]
fn template_name_bracket_is_instantiation_even_without_call() {
    let stmts = parse(concat!(
        "class Stack[T]:\n",
        "    mut items: list[T]\n",
        "let s = Stack[int].empty()\n",
        "let make = Stack[str]\n",
        "let xs = [1]\n",
        "let n = xs[0].real\n",
    ));
    let Stmt::Let(_, _, Expr::Call { func, .. }, _) = &stmts[1] else { panic!("expected call: {:?}", stmts[1]) };
    let Expr::Attr { object, .. } = func.as_ref() else { panic!("expected attr") };
    assert!(matches!(object.as_ref(), Expr::TemplateInstantiate { type_args, .. } if type_args == &["int".to_string()]));
    assert!(matches!(&stmts[2], Stmt::Let(_, _, Expr::TemplateInstantiate { .. }, _)));
    let Stmt::Let(_, _, Expr::Attr { object, .. }, _) = &stmts[4] else { panic!("expected attr") };
    assert!(matches!(object.as_ref(), Expr::Subscript { .. }));
}

/// 構文のエラーの位置（フェーズ10 10-17）。CLI が文面に ` at file:line:col` を添える。
#[test]
fn parse_error_location_points_at_the_failing_token() {
    let tokens = Lexer::new("let a = 1\nlet x = 1 +\n", "m.ar").tokenize();
    let mut p = Parser::new(tokens, None);
    let err = p.parse_program().expect_err("parse error");
    assert_eq!(p.error_location(&err), " at m.ar:2:12", "{err}");
    // すでに位置で終わっている文面（import 先のファイルのエラー）には足さない。
    assert_eq!(p.error_location("unexpected token at sub.ar:5:3"), "");
    assert!(Parser::ends_with_location("x at C:/a b/c.ar:10:2"));
    assert!(!Parser::ends_with_location("expected `]`, got `EOF`"));
}

/// 型注釈にモジュールの型（`t.Tag` / `a.b.Tag`・`t.Box[int]`）を書ける（フェーズ10 10-8。以前は `.` で ParseError）。
#[test]
fn dotted_type_names_in_annotations() {
    let stmts = parse("fn f(let x: t.Tag, let y: a.b.Box[int]) -> list[t.Tag]:\n    return [x]\nlet ok = v is t.Tag\n");
    let Stmt::FnDef { params, return_type, .. } = &stmts[0] else { panic!("expected fn") };
    assert_eq!(params[0].type_ann.as_deref(), Some("t.Tag"));
    assert_eq!(params[1].type_ann.as_deref(), Some("a.b.Box[int]"));
    assert_eq!(return_type.as_deref(), Some("list[t.Tag]"));
    assert!(matches!(&stmts[1], Stmt::Let(_, _, Expr::IsType { type_name, .. }, _) if type_name == "t.Tag"));
}

/// 型の定義と `import` はモジュールの最上位だけ（フェーズ10 10-16。以前は実行時の内部エラー `VmForceError`）。
#[test]
fn definitions_and_imports_only_at_module_top_level() {
    for src in [
        "fn f() -> None:\n    class C:\n        let v: int\n",
        "fn f() -> None:\n    trait T:\n        fn m(self) -> int:\n            ...\n",
        "fn f() -> None:\n    new_type Id: int\n",
        "if True:\n    class C:\n        let v: int\n",
        "fn f() -> None:\n    @deco\n    class C:\n        let v: int\n",
    ] {
        let err = parse_fails(src);
        assert!(err.contains("must be defined at the top level of a module"), "{src:?} → {err}");
    }
    for src in ["fn f() -> None:\n    import m\n", "while True:\n    from m import x\n"] {
        let err = parse_fails(src);
        assert!(err.contains("`import` must be at the top level of a module"), "{src:?} → {err}");
    }
    // 最上位は従来どおり。
    parse("class C:\n    let v: int\nfn f() -> int:\n    return 1\n");
}

/// `except` の型にモジュールを通した名前を書ける（`except m.Err:`・python_builtins_plan.md のタスク 4-3）。
#[test]
fn except_accepts_a_dotted_name() {
    let handler_types = |stmts: &[Stmt]| -> Vec<Option<String>> {
        let Some(Stmt::Try { handlers, .. }) = stmts.first() else { panic!("expected try: {stmts:?}") };
        handlers.iter().map(|h| h.exc_type.clone()).collect()
    };
    let stmts = parse("try:\n    pass\nexcept m.Err as e:\n    pass\nexcept a.b.C:\n    pass\n");
    assert_eq!(handler_types(&stmts), vec![Some("m.Err".to_string()), Some("a.b.C".to_string())]);
}

/// 文が**文の位置**（先頭のトークン）を持つ（フェーズ10 10-17）。以前は `let` / `return` / `if` などが
/// 位置を持たず、型検査のエラーが `<unknown>`・デバッガが直前の行を出し続けていた。
#[test]
fn statements_carry_their_position() {
    let stmts = parse(concat!(
        "let a = 1\n",
        "mut b = a\n",
        "if b:\n",
        "    b = 2\n",
        "while false:\n",
        "    pass\n",
        "for i in [1]:\n",
        "    pass\n",
        "try:\n",
        "    pass\n",
        "except Exception as e:\n",
        "    pass\n",
        "fn f(mut o: Box) -> int:\n",
        "    o.v = 3\n",
        "    return o.v\n",
    ));
    let lines: Vec<Option<(usize, usize)>> =
        stmts.iter().map(|s| s.position().map(|p| (p.line, p.col))).collect();
    // let / mut / if / while / for / try / fn（fn は元のソースの範囲の先頭）
    assert_eq!(
        lines,
        vec![Some((1, 1)), Some((2, 1)), Some((3, 1)), Some((5, 1)), Some((7, 1)), Some((9, 1)), Some((13, 1))]
    );
    let Stmt::FnDef { body, .. } = &stmts[6] else { panic!("expected fn") };
    // 属性への代入・return は字下げの位置（列 5）。
    assert_eq!(body[0].position().map(|p| (p.line, p.col)), Some((14, 5)));
    assert_eq!(body[1].position().map(|p| (p.line, p.col)), Some((15, 5)));
    // 位置を持たない文（`pass`）は `None`。
    let Stmt::While { body, .. } = &stmts[3] else { panic!("expected while") };
    assert!(body[0].position().is_none());
}


/// `__setattr__` / `__delattr__` / `__getattr__` は Python のモジュールのクラスだけが持てる。Arrow のクラスでは `fn` の
/// 位置でパースのエラー（`static fn` / `class_method fn` も・known_bugs.md の #10 / #11）。ほかの dunder はそのまま。
#[test]
fn arrow_class_cannot_define_attr_hooks() {
    for (src, hook) in [
        ("class C:\n    fn __setattr__(mut self, name: str, v: Any) -> None:\n        pass\n", "__setattr__"),
        ("class C:\n    static fn __delattr__(name: str) -> None:\n        pass\n", "__delattr__"),
        ("class C:\n    class_method fn __setattr__(cls: Any) -> None:\n        pass\n", "__setattr__"),
        ("class C:\n    fn __getattr__(self, name: str) -> str:\n        return name\n", "__getattr__"),
        ("class C:\n    fn __getattribute__(self, name: str) -> str:\n        return name\n", "__getattribute__"),
    ] {
        let mut p = Parser::new(Lexer::new(src, "m.ar").tokenize(), None);
        let err = p.parse_program().expect_err("attribute hook in an Arrow class");
        assert!(err.contains(&format!("`{hook}` can only be defined in a class of a Python module")), "{err}");
        assert!(p.error_location(&err).starts_with(" at m.ar:2:"), "{}", p.error_location(&err));
    }
    let ok = "class C:\n    mut x: int\n    fn __getitem__(self, k: int) -> int:\n        return k\n";
    Parser::new(Lexer::new(ok, "m.ar").tokenize(), None).parse_program().expect("other dunders parse");
}

/// 識別子・属性名の位置と、型検査のエラーの錨（`Expr::anchor_span`・diagnostic_position_plan.md の 1-1 / 1-3）。
#[test]
fn expression_anchor_points_at_the_subject_token() {
    let stmts = parse(concat!(
        "while running:\n",      // 1: 条件の識別子は列 7
        "    pass\n",
        "let y = obj.missing\n", // 3: 属性名は列 13（`.` は列 12）
        "f(a, b)\n",             // 4: 呼び出しは呼ばれる側の名前（列 1）
        "o.m(1)\n",              // 5: メソッドの呼び出しはメソッド名（列 3）
        "xs[0]\n",               // 6: 添字は対象（列 1）
        "1 + 2\n",               // 7: 二項演算は演算子（列 3）
        "-x\n",                  // 8: 単項演算は錨を持たない
        "(g)(1)\n",              // 9: 括弧で包んだ呼ばれる側も名前（列 2）
    ));
    let at = |e: &Expr| e.anchor_span().map(|s| (s.line, s.col));
    let Stmt::While { cond, .. } = &stmts[0] else { panic!("expected while") };
    assert_eq!(at(cond), Some((1, 7)));
    let Stmt::Let(_, _, init, _) = &stmts[1] else { panic!("expected let") };
    assert_eq!(at(init), Some((3, 13)));
    let Expr::Attr { span, .. } = init else { panic!("expected attr") };
    assert_eq!((span.line, span.col), (3, 12), "`.` の位置（実行時の表示が使う）は変えない");
    let expr_at = |i: usize| {
        let Stmt::Expr(e, ..) = &stmts[i] else { panic!("expected expression statement at {i}") };
        at(e)
    };
    assert_eq!(expr_at(2), Some((4, 1)));
    assert_eq!(expr_at(3), Some((5, 3)));
    assert_eq!(expr_at(4), Some((6, 1)));
    assert_eq!(expr_at(5), Some((7, 3)));
    assert_eq!(expr_at(6), None);
    assert_eq!(expr_at(7), Some((9, 2)));
}

/// 式の番号（node-id）はプログラム全体で一意（known_bugs.md #49）。f 文字列の中の式は別のパーサで読むが、番号は親と共有する。
/// 以前は 1 から振り直していて、プログラムの先頭の式と番号が衝突し、型検査の注釈を取り違えていた。
#[test]
fn node_ids_are_unique_including_f_strings() {
    use crate::ast::{Expr, Stmt};
    let source = "fn run(let a: int, let b: str) -> str:
    let c = a + a * 2
    return f\"{a} {b.upper()} {c + a:>{a}} {f'{b}{c}'}\" + b

let x = run(1, \"s\")
";
    let tokens = crate::lexer::Lexer::new(source, "").tokenize();
    let stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("parse error");
    let mut ids: Vec<u32> = Vec::new();
    fn walk(e: &Expr, ids: &mut Vec<u32>) {
        match e {
            Expr::Ident { node_id, .. }
            | Expr::Attr { node_id, .. }
            | Expr::Call { node_id, .. }
            | Expr::BinOp { node_id, .. }
            | Expr::Subscript { node_id, .. } => ids.push(*node_id),
            _ => {}
        }
        crate::expr_walk::each_subpart(e, &mut |p| {
            if let crate::expr_walk::SubPart::Plain(x) | crate::expr_walk::SubPart::Control(x) = p {
                walk(x, ids);
            }
        });
    }
    for s in &stmts {
        match s {
            Stmt::FnDef { body, .. } => {
                for b in body {
                    if let Stmt::Let(_, _, e, _) | Stmt::Return(Some(e), _) = b {
                        walk(e, &mut ids);
                    }
                }
            }
            Stmt::Let(_, _, e, _) => walk(e, &mut ids),
            _ => {}
        }
    }
    assert!(ids.len() > 20, "{ids:?}");
    // 0 = 未採番（f 文字列の脱糖が作る連結の式など・注釈を持たない）
    ids.retain(|i| *i != 0);
    let n = ids.len();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), n, "every expression has its own number");
}

/// 式の文も文の位置（先頭のトークン）を持つ（open_bugs.md #78）。以前は位置が無く、実行時のエラーの列が 1 になっていた。
#[test]
fn expression_statements_carry_their_position() {
    let stmts = parse(concat!(
        "print(1)\n",
        "if true:\n",
        "    (1 + 2)\n",
        "    xs[0]\n",
    ));
    assert_eq!(stmts[0].position().map(|p| (p.line, p.col)), Some((1, 1)));
    let Stmt::If { branches, .. } = &stmts[1] else { panic!("expected if") };
    let body = &branches[0].1;
    assert_eq!(body[0].position().map(|p| (p.line, p.col)), Some((3, 5)));
    assert_eq!(body[1].position().map(|p| (p.line, p.col)), Some((4, 5)));
}

/// 文と文の間には改行が要る（open_bugs.md の #20・2026-12-23）。以前は `let x = 1 let y = 2` が 2 つの文として走り、`print(a) b`
/// （演算子の書き忘れ）も通った。`;` も区切りにならない。構文エラーは 1 ファイルに 1 つしか出ないので、形の一覧はここで見る。
#[test]
fn statements_must_be_separated_by_newlines() {
    for src in [
        "let x = 1 let y = 2\n",
        "print(1) print(2)\n",
        "print(a) b\n",
        "fn f() -> int:\n    let x = 1 return x\n",
        "if True:\n    print(1) print(2)\n",
        "while True:\n    break break\n",
        "class A:\n    mut x: int mut y: int\n",
        "class A:\n    pass mut y: int\n",
        "trait A:\n    fn f(let self) -> int:\n        ... pass\n",
        "protocol A:\n    let x: int let y: int\n",
        "enum E:\n    A = 1 B = 2\n",
        "enum E:\n    A B\n",
        "match 1:\n    case 1:\n        print(1) print(2)\n",
        "try:\n    print(1) print(2)\nexcept Exception:\n    pass\n",
        "let xs = [\n    1,\n] print(xs)\n",
        "let x = block->int:\n    let a = 1 block_return a\n",
        "alias A: int alias B: int\n",
    ] {
        let err = parse_fails(src);
        assert!(err.contains("expected a newline after the statement"), "{src:?} → {err}");
    }
    for src in [
        "let x = 1; let y = 2\n",
        "let x = 1;\n",
        "fn f() -> None:\n    return; pass\n",
        "class A:\n    mut x: int; mut y: int\n",
        "enum E:\n    A; B\n",
        "if True:\n    print(1); print(2)\n",
    ] {
        let err = parse_fails(src);
        assert!(err.contains("`;` does not separate statements"), "{src:?} → {err}");
    }
    assert!(parse_fails(";\n").contains("`;`"));
    // 書ける形: 括弧の中の改行は文を終わらせない。ファイルの終わりには改行が無くてもよい。
    for (src, n) in [
        ("let x = 1", 1),
        ("let x = 1\nlet y = 2", 2),
        ("f(\n    1,\n    2\n)\ng()", 2),
        ("let xs = [\n    1,\n\n    2,\n]\nlet d = {\n    1: 2,\n}\n", 2),
        ("let s = (1\n    + 2)\n", 1),
        ("let s = 'a; b'  # c ; d\n", 1),
        ("enum E:\n    A = 1\n\n    B", 1),
        ("let x = block->int:\n    block_return 1\nlet y = 2\n", 2),
    ] {
        assert_eq!(parse(src).len(), n, "{src:?}");
    }
}
