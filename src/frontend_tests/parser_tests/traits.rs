// frontend_tests/parser_tests/traits.rs — キーワード引数・trait・合成した `__init__`。

use super::*;

    // --- keyword arguments ---

    /// call_positional_args のテスト。
    #[test]
    fn test_call_positional_args() {
        let stmts = parse("f(1, 2)");
        if let Stmt::Expr(Expr::Call { args, .. }, ..) = &stmts[0] {
            assert_eq!(args.len(), 2);
            assert!(matches!(&args[0], CallArg::Positional(_)));
            assert!(matches!(&args[1], CallArg::Positional(_)));
        } else {
            panic!("expected Call");
        }
    }

    /// call_keyword_arg のテスト。
    #[test]
    fn test_call_keyword_arg() {
        let stmts = parse("f(x=1, y=2)");
        if let Stmt::Expr(Expr::Call { args, .. }, ..) = &stmts[0] {
            assert_eq!(args.len(), 2);
            assert!(matches!(&args[0], CallArg::Keyword { name, .. } if name == "x"));
            assert!(matches!(&args[1], CallArg::Keyword { name, .. } if name == "y"));
        } else {
            panic!("expected Call");
        }
    }

    /// call_mixed_args のテスト。
    #[test]
    fn test_call_mixed_args() {
        let stmts = parse("f(1, y=2)");
        if let Stmt::Expr(Expr::Call { args, .. }, ..) = &stmts[0] {
            assert_eq!(args.len(), 2);
            assert!(matches!(&args[0], CallArg::Positional(_)));
            assert!(matches!(&args[1], CallArg::Keyword { name, .. } if name == "y"));
        } else {
            panic!("expected Call");
        }
    }

    // --- trait ---

    /// trait_empty のテスト。
    #[test]
    fn test_trait_empty() {
        let stmts = parse("trait Foo:\n    pass\n");
        assert!(matches!(&stmts[0], Stmt::TraitDef { name, .. } if name == "Foo"));
    }

    /// trait_with_fields のテスト。
    #[test]
    fn test_trait_with_fields() {
        let stmts = parse("trait HasName:\n    mut name: str\n    let id: int\n");
        if let Stmt::TraitDef { body, .. } = &stmts[0] {
            assert!(
                matches!(&body[0], Stmt::Field { name, kind: FieldKind::Mut, type_ann, .. }
                if name == "name" && type_ann == "str")
            );
            assert!(
                matches!(&body[1], Stmt::Field { name, kind: FieldKind::Let, type_ann, .. }
                if name == "id" && type_ann == "int")
            );
        } else {
            panic!("expected TraitDef");
        }
    }

    /// trait_virtual_method_is_abstract のテスト。
    #[test]
    fn test_trait_virtual_method_is_abstract() {
        let stmts = parse("trait Animal:\n    fn speak(self) -> str:\n        ...\n");
        if let Stmt::TraitDef { body, .. } = &stmts[0] {
            assert!(
                matches!(&body[0], Stmt::FnDef { name, is_abstract: true, .. } if name == "speak"),
                "method with `...` body should have is_abstract: true"
            );
        } else {
            panic!("expected TraitDef");
        }
    }

    /// trait_non_virtual_method_is_not_virtual のテスト。
    #[test]
    fn test_trait_non_virtual_method_is_not_virtual() {
        let stmts = parse("trait Logger:\n    fn log(self, msg: str) -> None:\n        pass\n");
        if let Stmt::TraitDef { body, .. } = &stmts[0] {
            assert!(
                matches!(&body[0], Stmt::FnDef { name, is_abstract: false, .. } if name == "log"),
                "method with real body should have is_abstract: false"
            );
        } else {
            panic!("expected TraitDef");
        }
    }

    /// trait_virtual_body_is_empty のテスト。
    #[test]
    fn test_trait_virtual_body_is_empty() {
        let stmts = parse("trait T:\n    fn f(self) -> int:\n        ...\n");
        if let Stmt::TraitDef { body, .. } = &stmts[0] {
            if let Stmt::FnDef {
                body: fn_body,
                is_abstract,
                ..
            } = &body[0]
            {
                assert!(*is_abstract);
                assert!(fn_body.is_empty(), "virtual method body should be empty");
            } else {
                panic!("expected FnDef");
            }
        } else {
            panic!("expected TraitDef");
        }
    }

    /// trait_cannot_inherit のテスト。
    #[test]
    fn test_trait_cannot_inherit() {
        let result = std::panic::catch_unwind(|| parse("trait Foo(Bar):\n    pass\n"));
        assert!(
            result.is_err(),
            "trait with base class should cause a parse error"
        );
    }

    /// class_inherits_trait_ok のテスト。
    #[test]
    fn test_class_inherits_trait_ok() {
        let stmts = parse(concat!(
            "trait Animal:\n",
            "    fn speak(self) -> str:\n",
            "        ...\n",
            "class Dog(Animal):\n",
            "    fn speak(self) -> str:\n",
            "        pass\n",
        ));
        assert_eq!(stmts.len(), 2);
        assert!(matches!(&stmts[0], Stmt::TraitDef { name, .. } if name == "Animal"));
        assert!(matches!(&stmts[1], Stmt::ClassDef { name, .. } if name == "Dog"));
    }

    /// class_missing_virtual_override_error のテスト。
    #[test]
    fn test_class_missing_virtual_override_error() {
        let result = std::panic::catch_unwind(|| {
            parse(concat!(
                "trait Animal:\n",
                "    fn speak(self) -> str:\n",
                "        ...\n",
                "class Cat(Animal):\n",
                "    pass\n",
            ))
        });
        assert!(
            result.is_err(),
            "missing virtual method override should cause a parse error"
        );
    }

    /// class_inherits_trait_combined_init_generated のテスト。
    #[test]
    fn test_class_inherits_trait_combined_init_generated() {
        let stmts = parse(concat!(
            "trait HasX:\n",
            "    mut x: int\n",
            "class Point(HasX):\n",
            "    mut y: int\n",
        ));
        if let Stmt::ClassDef { body, .. } = &stmts[1] {
            let init = body
                .iter()
                .find(|stmt| matches!(stmt, Stmt::FnDef { name, .. } if name == "__init__"));
            assert!(init.is_some(), "combined __init__ should be generated");
            if let Some(Stmt::FnDef {
                params,
                return_type,
                ..
            }) = init
            {
                assert_eq!(params.len(), 3);
                assert_eq!(params[0].name, "self");
                assert_eq!(params[1].name, "x");
                assert_eq!(params[2].name, "y");
                assert_eq!(params[1].type_ann.as_deref(), Some("int"));
                assert_eq!(params[2].type_ann.as_deref(), Some("int"));
                assert_eq!(return_type.as_deref(), Some("None"));
            }
        } else {
            panic!("expected ClassDef at stmts[1]");
        }
    }

    /// class_inherits_trait_combined_init_body_uses_trait_access のテスト。
    #[test]
    fn test_class_inherits_trait_combined_init_body_uses_trait_access() {
        let stmts = parse(concat!(
            "trait HasX:\n",
            "    mut x: int\n",
            "class Point(HasX):\n",
            "    mut y: int\n",
        ));
        if let Stmt::ClassDef { body, .. } = &stmts[1] {
            if let Some(Stmt::FnDef {
                body: init_body, ..
            }) = body
                .iter()
                .find(|stmt| matches!(stmt, Stmt::FnDef { name, .. } if name == "__init__"))
            {
                assert!(
                    matches!(&init_body[0],
                        Stmt::AttrAssign { target: Expr::TraitAccess { trait_name, attr, .. }, .. }
                        if trait_name == "HasX" && attr == "x"
                    ),
                    "trait field assignment should use TraitAccess"
                );
                assert!(
                    matches!(&init_body[1],
                        Stmt::AttrAssign { target: Expr::Attr { attr, .. }, .. }
                        if attr == "y"
                    ),
                    "class field assignment should use Attr"
                );
            } else {
                panic!("__init__ not found");
            }
        } else {
            panic!("expected ClassDef");
        }
    }

    /// trait_access_expr_parsed のテスト。
    #[test]
    fn test_trait_access_expr_parsed() {
        let stmts = parse("self::MyTrait.field\n");
        if let Stmt::Expr(Expr::TraitAccess {
            trait_name, attr, ..
        }, ..) = &stmts[0]
        {
            assert_eq!(trait_name, "MyTrait");
            assert_eq!(attr, "field");
        } else {
            panic!("expected Stmt::Expr(Expr::TraitAccess, ..)");
        }
    }

    /// fn_is_not_virtual_by_default のテスト。
    #[test]
    fn test_fn_is_not_virtual_by_default() {
        let stmts = parse("fn hello() -> None:\n    pass\n");
        assert!(matches!(
            &stmts[0],
            Stmt::FnDef {
                is_abstract: false,
                ..
            }
        ));
    }

    /// class_method_is_not_virtual のテスト。
    #[test]
    fn test_class_method_is_not_virtual() {
        let stmts = parse("class Foo:\n    fn greet(self) -> str:\n        pass\n");
        if let Stmt::ClassDef { body, .. } = &stmts[0] {
            assert!(
                matches!(&body[0], Stmt::FnDef { name, is_abstract: false, .. } if name == "greet")
            );
        } else {
            panic!("expected ClassDef");
        }
    }

    /// trait_combined_init_override_by_exact_match のテスト。
    #[test]
    fn test_trait_combined_init_override_by_exact_match() {
        let stmts = parse(concat!(
            "trait HasX:\n",
            "    mut x: int\n",
            "class Foo(HasX):\n",
            "    mut y: int\n",
            "    fn __init__(mut self, x: int, y: int) -> None:\n",
            "        pass\n",
        ));
        if let Stmt::ClassDef { body, .. } = &stmts[1] {
            let inits: Vec<_> = body
                .iter()
                .filter(|stmt| matches!(stmt, Stmt::FnDef { name, .. } if name == "__init__"))
                .collect();
            assert_eq!(
                inits.len(),
                1,
                "exact-match explicit __init__ should override auto-init"
            );
        } else {
            panic!("expected ClassDef");
        }
    }

    /// trait_with_multiple_virtual_methods_all_must_be_overridden のテスト。
    #[test]
    fn test_trait_with_multiple_virtual_methods_all_must_be_overridden() {
        let result = std::panic::catch_unwind(|| {
            parse(concat!(
                "trait Ops:\n",
                "    fn add(self, x: int) -> int:\n",
                "        ...\n",
                "    fn sub(self, x: int) -> int:\n",
                "        ...\n",
                "class MyOps(Ops):\n",
                "    fn add(self, x: int) -> int:\n",
                "        pass\n",
            ))
        });
        assert!(
            result.is_err(),
            "not overriding all virtual methods should be a parse error"
        );
    }

    /// trait_class_only_trait_required_fields_no_class_fields のテスト。
    #[test]
    fn test_trait_class_only_trait_required_fields_no_class_fields() {
        let stmts = parse(concat!(
            "trait Named:\n",
            "    mut name: str\n",
            "class Widget(Named):\n",
            "    pass\n",
        ));
        if let Stmt::ClassDef { body, .. } = &stmts[1] {
            let init = body
                .iter()
                .find(|stmt| matches!(stmt, Stmt::FnDef { name, .. } if name == "__init__"));
            assert!(init.is_some());
            if let Some(Stmt::FnDef { params, .. }) = init {
                assert_eq!(params.len(), 2); // self + name
                assert_eq!(params[1].name, "name");
            }
        } else {
            panic!("expected ClassDef");
        }
    }
