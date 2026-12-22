// frontend_tests/parser_tests/alias.rs — `alias` の置換と内包表記の脱糖。

use super::*;

    // ---- alias (compile-time AST substitution) ----

    /// alias 名が型注釈位置で右辺の型に展開される。
    #[test]
    fn test_alias_expands_in_type_position() {
        let stmts = parse("alias handle: int\nlet x: handle = 5\n");
        // alias 定義は Pass に消去され、let の型注釈は "int" に展開される。
        assert!(matches!(&stmts[0], Stmt::Pass));
        assert!(
            matches!(&stmts[1], Stmt::Let(name, Some(ty), Expr::Int(5), _) if name == "x" && ty == "int"),
            "got: {:?}",
            stmts[1]
        );
    }

    /// alias 名が式位置で右辺の式に展開される。
    #[test]
    fn test_alias_expands_in_expr_position() {
        let stmts = parse("alias handle: int\nlet y = handle\n");
        assert!(
            matches!(&stmts[1], Stmt::Let(name, None, Expr::Ident { name: id, .. }, _) if name == "y" && id == "int"),
            "got: {:?}",
            stmts[1]
        );
    }

    /// lvalue への alias は代入対象として透過的に展開される（AttrAssign へのルーティング）。
    #[test]
    fn test_alias_lvalue_transparent_assignment() {
        let stmts = parse(concat!(
            "mut d: dict[str, int] = {\"k\": 1}\n",
            "alias item: d[\"k\"]\n",
            "item = 5\n",
        ));
        // `item = 5` は `d["k"] = 5`（Subscript を target とする AttrAssign）になる。
        match &stmts[2] {
            Stmt::AttrAssign { target, value, span: _ } => {
                assert!(matches!(target, Expr::Subscript { .. }), "target: {:?}", target);
                assert!(matches!(value, Expr::Int(5)));
            }
            other => panic!("expected AttrAssign, got {:?}", other),
        }
    }

    /// 既知テンプレートの `Base[Arg]` alias はテンプレート具体化として解釈される。
    #[test]
    fn test_alias_template_instantiation() {
        let stmts = parse(concat!(
            "class Box[T]:\n",
            "    mut item: T\n",
            "alias IntBox: Box[int]\n",
            "let b = IntBox(1)\n",
        ));
        // stmts: [0] ClassDef, [1] Pass(alias), [2] Let("b", ...)
        // `IntBox(1)` → `Box[int](1)`（func が TemplateInstantiate の Call）。
        match &stmts[2] {
            Stmt::Let(name, _, Expr::Call { func, .. }, _) if name == "b" => {
                assert!(
                    matches!(func.as_ref(), Expr::TemplateInstantiate { .. }),
                    "func: {:?}",
                    func
                );
            }
            other => panic!("expected Let with Call, got {:?}", other),
        }
    }

    /// block 式（値専用）の alias を型注釈に使うとパースエラー。
    #[test]
    fn test_alias_block_expr_not_usable_as_type() {
        let err = parse_fails(concat!(
            "alias f: block->function:\n",
            "    block_return 1\n",
            "let x: f = 1\n",
        ));
        assert!(err.contains("cannot be used as a type"), "got: {err}");
    }

    /// 同一スコープでの alias 再定義はパースエラー。
    #[test]
    fn test_alias_redefinition_is_error() {
        let err = parse_fails("alias a: int\nalias a: str\n");
        assert!(err.contains("already defined"), "got: {err}");
    }

    /// alias はブロックスコープ: 宣言したブロックを抜けると不可視になる。
    #[test]
    fn test_alias_is_block_scoped() {
        let stmts = parse(concat!(
            "fn f() -> int:\n",
            "    alias k: 1\n",
            "    return k\n",
            "let y = k\n",
        ));
        // stmts: [0] FnDef, [1] Let("y", ...) — 関数外の `k` は alias 展開されず素の識別子。
        assert!(
            matches!(&stmts[1], Stmt::Let(name, None, Expr::Ident { name: id, .. }, _) if name == "y" && id == "k"),
            "got: {:?}",
            stmts[1]
        );
    }
    // -----------------------------------------------------------------------
    // 内包表記 — Arrow ネイティブ構文と Python 変換が**同じ AST**になること
    // -----------------------------------------------------------------------

    /// 式文 1 本を取り出すヘルパー。
    fn sole_expr(stmts: &[Stmt]) -> &Expr {
        match &stmts[0] {
            Stmt::Expr(e, ..) => e,
            other => panic!("expected an expression statement, got: {other:?}"),
        }
    }

    /// 内包表記が `for` 式 + `loop_yield` に脱糖されていることを検証する。
    ///
    /// 期待する形（`[v * 2 for v in xs if v > 1]`）:
    /// `ForExpr { targets: ["v"], return_type: Some("list[Any]"),
    ///            body: [If { branches: [(cond, [LoopYield(elt)])], else_body: None }] }`
    fn assert_desugared_comprehension(e: &Expr) {
        let Expr::ForExpr {
            targets,
            body,
            return_type,
            ..
        } = e
        else {
            panic!("expected Expr::ForExpr, got: {e:?}");
        };
        assert_eq!(targets, &["v".to_string()]);
        // ⚠ 要素型は付けない。`->list[T]` にすると loop_yield の実行時型検査が走ってしまう。
        assert_eq!(return_type.as_deref(), Some("list[Any]"));
        assert_eq!(body.len(), 1, "body: {body:?}");
        let Stmt::If {
            branches,
            else_body,
            span: _,
        } = &body[0]
        else {
            panic!("expected the filter to become Stmt::If, got: {:?}", body[0]);
        };
        assert!(else_body.is_none());
        assert_eq!(branches.len(), 1);
        assert!(
            matches!(branches[0].1.as_slice(), [Stmt::LoopYield(_, _)]),
            "expected the element to become Stmt::LoopYield, got: {:?}",
            branches[0].1
        );
    }

    /// Arrow のネイティブ内包表記が `for` 式 + `loop_yield` に脱糖される。
    #[test]
    fn test_list_comprehension_desugars_to_for_expr() {
        let stmts = parse("[v * 2 for v in xs if v > 1]\n");
        assert_desugared_comprehension(sole_expr(&stmts));
    }

    /// 多重 `for` は「先頭だけが `for` 式、2 つ目以降は本体の `Stmt::For`」になる。
    #[test]
    fn test_nested_comprehension_shape() {
        let stmts = parse("[a * b for a in xs for b in ys]\n");
        let Expr::ForExpr { targets, body, .. } = sole_expr(&stmts) else {
            panic!("expected Expr::ForExpr");
        };
        assert_eq!(targets, &["a".to_string()]);
        assert!(
            matches!(body.as_slice(), [Stmt::For { targets, body: inner, .. }]
                if targets == &["b".to_string()]
                    && matches!(inner.as_slice(), [Stmt::LoopYield(_, _)])),
            "got: {body:?}"
        );
    }

    /// 辞書内包は明示エラー（Arrow にペアのリストから dict を作る手段が無い）。
    #[test]
    fn test_dict_comprehension_is_rejected() {
        let err = parse_fails("{k: v for k in xs}\n");
        assert!(err.contains("dict comprehension"), "got: {err}");
    }
