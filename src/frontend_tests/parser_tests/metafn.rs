// frontend_tests/parser_tests/metafn.rs — メタ関数・`code:`・スプライス・`^`・装飾子の構文。

use super::*;

// ── メタ関数（コンパイル時展開）の構文 ─────────────────────────────────
// 設計は implementation_logs/comptime_metafn_design.md §1。タスク 1-1。

/// `exprconst fn` が純粋メタ関数として、`exprconst !fn` が配置メタ関数として解析されること。
#[test]
fn metafn_def_distinguishes_pure_and_placing() {
    use crate::ast::Stmt;
    let stmts = parse("exprconst fn pure() -> Code:\n    pass\nexprconst !fn place() -> None:\n    pass\n");
    let flags: Vec<(String, bool)> = stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::MetaFnDef { name, is_placing, .. } => Some((name.clone(), *is_placing)),
            _ => None,
        })
        .collect();
    assert_eq!(flags, vec![("pure".to_string(), false), ("place".to_string(), true)]);
}

/// `meta f(..)` が配置メタ関数、`pre f(..)` が純粋メタ関数の定義になること（metafn_syntax_plan.md 2-1）。
#[test]
fn meta_and_pre_define_metafunctions() {
    use crate::ast::Stmt;
    let stmts = parse("meta place(m: meta_class, n: int = 1) -> None:\n    quote m.code()\npre pure() -> int:\n    return 1\nfn f() -> None:\n    meta inner():\n        pass\n");
    let Stmt::MetaFnDef { name, params, is_placing: true, .. } = &stmts[0] else { panic!("配置メタ関数を期待") };
    assert_eq!((name.as_str(), params.len()), ("place", 2));
    assert!(matches!(&stmts[1], Stmt::MetaFnDef { name, is_placing: false, .. } if name == "pure"));
    // 関数の中の定義は、構文としては読む（展開器が止める）
    assert!(matches!(&stmts[2], Stmt::FnDef { body, .. } if matches!(body[0], Stmt::MetaFnDef { .. })));
}

/// `meta` / `pre` は予約語ではない（metafn_syntax_plan.md D-7）。
#[test]
fn meta_and_pre_are_ordinary_names_elsewhere() {
    use crate::ast::Stmt;
    let src = "fn meta(let pre: int) -> int:\n    return pre\nlet pre = meta(1)\nmeta(pre)\nmut m = [meta]\nm[0](pre)\npre.x = 1\nclass C:\n    let meta: int\n    fn pre(self) -> int:\n        return self.meta\n";
    assert!(parse(src).iter().all(|s| !matches!(s, Stmt::MetaFnDef { .. })));
    // 名前の後に `(` の無い並びは、今までどおり誤り
    assert!(parse_fails("meta f\n").contains("newline"));
}

/// メタ関数の中では関数を定義できない（metafn_syntax_plan.md D-2）。`code:` の中と、クラスのメソッドは関係ない。
#[test]
fn a_function_inside_a_metafunction_is_rejected() {
    for def in ["fn g() -> int:", "gen g() -> int:", "pre g() -> int:", "meta g() -> None:", "exprconst fn g() -> int:", "@deco\n    fn g() -> int:"] {
        for word in ["meta", "pre"] {
            let err = parse_fails(&format!("{word} f() -> None:\n    {def}\n        return 1\n"));
            assert!(err.contains("cannot be defined inside a metafunction"), "{word} / {def}: {err}");
        }
    }
    parse("meta f() -> None:\n    quote code:\n        fn g() -> int:\n            return 1\nfn after() -> int:\n    fn inner() -> int:\n        return 1\n    return inner()\n");
}

/// `quote` は `meta` の中だけに書ける（metafn_syntax_plan.md D-3）。
#[test]
fn quote_is_only_for_meta() {
    let err = parse_fails("pre f() -> Code:\n    if True:\n        quote code:\n            pass\n");
    assert!(err.contains("`quote` can only be written in `meta`"), "{err}");
    parse("meta f():\n    if True:\n        quote code:\n            pass\n");
}

/// 仮引数は変数として読む（`xs[0](1)` は添字の呼び出しで、型引数の並びではない）。
#[test]
fn parameters_of_the_new_words_are_variables() {
    let call = |word: &str| format!("{word} f(xs: list[Any], i: int):\n    let a = xs[i](1)\n");
    for word in ["meta", "pre"] {
        assert!(!format!("{:?}", parse(&call(word))).contains("TemplateInstantiate"), "{word}");
    }
}

/// ⚠ `code:` の中身は**パースされない**。本体の無い `if` のような未完の断片が書けることが要件。
/// 行とインデント段数だけが取れていればよい。
#[test]
fn code_block_keeps_unparsable_fragment_as_lines() {
    use crate::ast::{Expr, Stmt};
    let stmts = parse("exprconst fn f() -> Code:\n    let a = code:\n        if x == None:\n            pass\n    return a\n");
    let Stmt::MetaFnDef { body, .. } = &stmts[0] else { panic!("MetaFnDef を期待") };
    let Stmt::Let(_, _, Expr::CodeBlock(lines), _) = &body[0] else { panic!("CodeBlock を期待") };
    assert_eq!(lines.len(), 2, "`if` 行と `pass` 行の 2 行");
    assert_eq!(lines[0].indent, 0, "断片先頭からの相対インデント");
    assert_eq!(lines[1].indent, 1, "`pass` は 1 段深い");
}

/// 空の `code:`（直後にインデントが来ない）は**空の Code** になる。設計書 §1.2 の B-2。
#[test]
fn empty_code_block_is_allowed() {
    use crate::ast::{Expr, Stmt};
    let stmts = parse("exprconst fn f() -> Code:\n    let e = code:\n    return e\n");
    let Stmt::MetaFnDef { body, .. } = &stmts[0] else { panic!("MetaFnDef を期待") };
    let Stmt::Let(_, _, Expr::CodeBlock(lines), _) = &body[0] else { panic!("CodeBlock を期待") };
    assert!(lines.is_empty(), "空ブロックは 0 行");
}

/// ⚠ `code:` の入れ子は禁止。素通しすると「中身は評価されない」規則と相まって、
/// 内側がただのテキストとして埋まる（書いた人の意図と無関係な結果になる）。
#[test]
fn nested_code_block_is_rejected() {
    let err = parse_fails("exprconst fn f() -> Code:\n    let a = code:\n        code:\n            pass\n    return a\n");
    assert!(err.contains("cannot be nested"), "実際のエラー: {err}");
}

/// `exprconst` の後は `fn` か `!fn` だけ。
#[test]
fn exprconst_requires_fn() {
    let err = parse_fails("exprconst class C:\n    let v: int\n");
    assert!(err.contains("must be followed by `fn` or `!fn`"), "実際のエラー: {err}");
}

/// ⚠ メタ関数にテンプレート型パラメータは持たせない。展開はテンプレート実体化より前に走る。
#[test]
fn metafn_rejects_template_params() {
    let err = parse_fails("exprconst fn f[T]() -> Code:\n    pass\n");
    assert!(err.contains("cannot have template parameters"), "実際のエラー: {err}");
}

/// `quote` は配置する `Code` を必ず伴う。
#[test]
fn quote_requires_a_value() {
    let err = parse_fails("exprconst !fn f() -> None:\n    quote\n");
    assert!(err.contains("requires a `Code` value"), "実際のエラー: {err}");
}

/// ⚠⚠ `quote` は**メタ関数の外では書けない**（タスク 1-6）。`Op::Return` に落ちるので、
/// 素通しすると囲む関数を**黙って抜ける**（最上位ならプログラムが exit 0 で終わる。実測）。
#[test]
fn quote_outside_a_metafunction_is_rejected() {
    for src in [
        "quote code:\n    pass\n",
        "fn g() -> None:\n    quote code:\n        pass\n    print(1)\n",
    ] {
        let err = parse_fails(src);
        assert!(
            err.contains("`quote` can only be written inside a metafunction"),
            "実際のエラー: {err}"
        );
    }
}

/// ⚠⚠ `code:` も**メタ関数の外では書けない**（タスク 1-6）。式文として書いた `code:` は
/// 型検査の束縛点（1-5）を通らないので、**中身が一度も走らずに黙って完走した**（実測）。
#[test]
fn code_block_outside_a_metafunction_is_rejected() {
    for src in ["code:\n    print(1)\n", "fn g() -> None:\n    code:\n        print(1)\n"] {
        let err = parse_fails(src);
        assert!(
            err.contains("`code:` blocks can only be written inside a metafunction"),
            "実際のエラー: {err}"
        );
    }
}

/// ⚠ メタ関数の中の**入れ子関数**では書ける（装飾子ファクトリが返すクロージャ・4-8）。
#[test]
fn quote_and_code_are_accepted_in_a_closure_inside_a_metafunction() {
    let stmts = parse(concat!(
        "exprconst fn factory():\n",
        "    fn deco(m) -> None:\n",
        "        quote code:\n",
        "            pass\n",
        "    return deco\n",
    ));
    assert_eq!(stmts.len(), 1);
}

/// `<! 式 !>` は `code:` の中で**唯一パースされる**場所（設計書 §1.4 / タスク 1-2）。
/// 地の文はトークンのまま、スプライスだけが式として取れていること。
#[test]
fn splice_inside_code_block_is_parsed_as_an_expression() {
    use crate::ast::{CodePiece, Expr, Stmt};
    let stmts = parse(
        "exprconst fn f(n) -> Code:\n    let a = code:\n        let <! n !> = 1\n    return a\n",
    );
    let Stmt::MetaFnDef { body, .. } = &stmts[0] else { panic!("MetaFnDef を期待") };
    let Stmt::Let(_, _, Expr::CodeBlock(lines), _) = &body[0] else { panic!("CodeBlock を期待") };
    assert_eq!(lines.len(), 1, "1 行");
    let splices: Vec<&Expr> = lines[0]
        .pieces
        .iter()
        .filter_map(|p| match p {
            CodePiece::Splice(e) => Some(e),
            CodePiece::Token(_) => None,
        })
        .collect();
    assert_eq!(splices.len(), 1, "スプライスは 1 つ");
    let Expr::Ident { name, .. } = splices[0] else { panic!("Ident を期待") };
    assert_eq!(name, "n");
    // 地の文（`let` / `=` / `1`）はトークンのまま残る。
    let tokens = lines[0].pieces.iter().filter(|p| matches!(p, CodePiece::Token(_))).count();
    assert_eq!(tokens, 3, "`let` `=` `1` の 3 トークン");
}

/// ⚠ スプライスの中は**式**なので、呼び出しや演算も書ける。
/// ここが式として取れていないと、展開器が評価すべきものを見失う。
#[test]
fn splice_accepts_a_full_expression() {
    use crate::ast::{CodePiece, Expr, Stmt};
    let stmts = parse(
        "exprconst fn f(n) -> Code:\n    let a = code:\n        <! prefix(n) + \"_x\" !>()\n    return a\n",
    );
    let Stmt::MetaFnDef { body, .. } = &stmts[0] else { panic!("MetaFnDef を期待") };
    let Stmt::Let(_, _, Expr::CodeBlock(lines), _) = &body[0] else { panic!("CodeBlock を期待") };
    let CodePiece::Splice(e) = &lines[0].pieces[0] else { panic!("先頭はスプライス") };
    assert!(matches!(e, Expr::BinOp { .. }), "二項演算として取れていること");
}

/// ⚠ 空のスプライスは書き損じである方が多いので弾く。
#[test]
fn empty_splice_is_rejected() {
    let err =
        parse_fails("exprconst fn f() -> Code:\n    let a = code:\n        <!!>\n    return a\n");
    assert!(err.contains("must contain an expression"), "実際のエラー: {err}");
}

/// ⚠ 閉じ忘れを「地の文」として飲み込まない。
#[test]
fn unclosed_splice_is_rejected() {
    let err = parse_fails(
        "exprconst fn f(n) -> Code:\n    let a = code:\n        let <! n = 1\n    return a\n",
    );
    assert!(err.contains("`<!` in this `code:` block is never closed"), "実際のエラー: {err}");
}

/// 閉じていても、中身の式の後に余りがあれば、そこを指す。
#[test]
fn splice_with_leftover_tokens_is_rejected() {
    let err = parse_fails(
        "exprconst fn f(n) -> Code:\n    let a = code:\n        let <! n = 1 !> b\n    return a\n",
    );
    assert!(err.contains("expected `!>` to close the splice"), "実際のエラー: {err}");
}

/// ⚠ 対応する `<!` の無い `!>` も弾く。素通しすると地の文に紛れて消える。
#[test]
fn unmatched_splice_close_is_rejected() {
    let err = parse_fails(
        "exprconst fn f() -> Code:\n    let a = code:\n        let x = 1 !>\n    return a\n",
    );
    assert!(err.contains("no matching `<!`"), "実際のエラー: {err}");
}

/// `<! !>` を書けるのは `code:` の中だけ（設計書 §1.4）。
/// ⚠ `unexpected token` だけだと「どこでなら書けるのか」が分からないので名指しする。
#[test]
fn splice_outside_a_code_block_is_rejected() {
    let err = parse_fails("let x = <! 1 !>\n");
    assert!(err.contains("can only appear inside a `code:` block"), "実際のエラー: {err}");
}

/// ⚠⚠ `^` は `.` より**強く**束縛する（設計書 §1.5 / 参考B）。
/// `^T.fields` は `(^T).fields`（メタ情報への射影）であって `^(T.fields)` ではない。
/// ここが逆だと参考B の射影一覧がすべて別の意味になる。
#[test]
fn meta_info_binds_tighter_than_attribute_access() {
    use crate::ast::{Expr, Stmt};
    let stmts = parse("exprconst fn f(t) -> Code:\n    let a = ^t.fields\n    return code:\n");
    let Stmt::MetaFnDef { body, .. } = &stmts[0] else { panic!("MetaFnDef を期待") };
    let Stmt::Let(_, _, Expr::Attr { object, attr, .. }, _) = &body[0] else {
        panic!("最外は Attr（射影）を期待")
    };
    assert_eq!(attr, "fields");
    assert!(matches!(**object, Expr::MetaInfo(_)), "その内側が `^t`");
}

/// `^Box[int].fields` — テンプレート実体化は**対象側**に含める。
/// ⚠ `[...]` を後置チェーンに任せると `(^Box)[int]` になり、別物になる。
#[test]
fn meta_info_takes_template_instantiation_as_its_target() {
    use crate::ast::{Expr, Stmt};
    let stmts =
        parse("exprconst fn f() -> Code:\n    let a = ^Box[int].fields\n    return code:\n");
    let Stmt::MetaFnDef { body, .. } = &stmts[0] else { panic!("MetaFnDef を期待") };
    let Stmt::Let(_, _, Expr::Attr { object, .. }, _) = &body[0] else { panic!("Attr を期待") };
    let Expr::MetaInfo(target) = &**object else { panic!("`^` が外側にあること") };
    assert!(
        matches!(**target, Expr::TemplateInstantiate { .. } | Expr::Subscript { .. }),
        "対象に `Box[int]` まで含まれること"
    );
}

/// ⚠ 既存の二項 `^`（ビット XOR）を奪っていないこと。前置と中置は位置で区別される。
#[test]
fn caret_is_still_binary_xor_in_infix_position() {
    use crate::ast::{BinOp, Expr, Stmt};
    let stmts = parse("let a = 6 ^ 3\n");
    let Stmt::Let(_, _, Expr::BinOp { op, .. }, _) = &stmts[0] else { panic!("BinOp を期待") };
    assert_eq!(*op, BinOp::BitXor);
}

/// `^` を書けるのは**メタ関数の中か、呼び出しの実引数の中**だけ（設計書 §1.5）。
#[test]
fn meta_info_is_allowed_in_a_call_argument() {
    use crate::ast::{CallArg, Expr, Stmt};
    let stmts = parse("let y = g(^x)\n");
    let Stmt::Let(_, _, Expr::Call { args, .. }, _) = &stmts[0] else { panic!("Call を期待") };
    let CallArg::Positional(arg) = &args[0] else { panic!("位置引数を期待") };
    assert!(matches!(arg, Expr::MetaInfo(_)));
}

/// ⚠ 普通のコードで `^` を書いたら弾く。書ける場所を名指しする。
#[test]
fn meta_info_outside_a_metafn_or_call_argument_is_rejected() {
    let err = parse_fails("let x = 1\nlet y = ^x\n");
    assert!(err.contains("can only be written inside a metafunction"), "実際のエラー: {err}");
}

/// ⚠ `^^` は D10 で廃止。素通しすると `^(^x)` として通ってしまう。
#[test]
fn double_caret_is_rejected() {
    let err = parse_fails("exprconst fn f(x) -> Code:\n    let a = ^^x\n    return code:\n");
    assert!(err.contains("`^^` was removed"), "実際のエラー: {err}");
}

/// `let` の初期化子に書いた式を、メタ関数の中で読む。
fn in_metafunction(init: &str) -> crate::ast::Expr {
    use crate::ast::Stmt;
    let stmts = parse(&format!("meta f(t: meta_class):\n    let a = {init}\n"));
    let Stmt::MetaFnDef { body, .. } = &stmts[0] else { panic!("MetaFnDef を期待") };
    let Stmt::Let(_, _, init, _) = &body[0] else { panic!("Let を期待") };
    init.clone()
}

/// `reflect(..)` は、対応する `^` の式と同じ構文木になる（metafn_syntax_plan.md D-11）。
#[test]
fn reflect_is_read_like_the_caret() {
    use crate::ast::Expr;
    // 式の番号と位置は比べない
    let shape = |e: &Expr| {
        let text = format!("{e:?}");
        let mut out = String::new();
        let mut words = text.split_inclusive([',', ' ', '{', '}', '(', ')']).filter(|w| !w.chars().next().is_some_and(|c| c.is_ascii_digit()));
        words.by_ref().for_each(|w| out.push_str(w));
        out
    };
    for (new, old) in [("reflect(t)", "^t"), ("reflect(t).fields", "^t.fields"), ("reflect(Box[int]).fields", "^Box[int].fields"), ("reflect(V<|3|>)", "^V<|3|>")] {
        assert_eq!(shape(&in_metafunction(new)), shape(&in_metafunction(old)), "{new}");
    }
    // 名前を辿るのは括弧の中だけ
    let Expr::Attr { object, attr, .. } = in_metafunction("reflect(p.Engine).fields") else { panic!("射影が外側にあること") };
    let Expr::MetaInfo(target) = *object else { panic!("`reflect` がその内側にあること") };
    assert_eq!((target.dotted_path().as_deref(), attr.as_str()), (Some("p.Engine"), "fields"));
}

/// `reflect(..)` が取るのは宣言の名前 1 つ。
#[test]
fn reflect_takes_one_declaration() {
    for given in ["", "1 + 2", "a + b", "a()", "\"a\"", "a, b", "m=a", "*a", "a.b[int].c"] {
        let err = parse_fails(&format!("g(reflect({given}))\n"));
        assert!(err.contains("`reflect(..)` takes one declaration"), "reflect({given}): {err}");
    }
    let err = parse_fails("let m = reflect(a)\n");
    assert!(err.contains("can only be written inside a metafunction"), "{err}");
}

/// 文の列の中に、組み込みの `reflect(..)` があるか。
fn uses_builtin_reflect(src: &str) -> bool {
    format!("{:?}", parse(src)).contains("MetaInfo")
}

/// `reflect` を自分で束縛したファイルでは、メタ関数の外の `reflect(..)` は利用者のもの（metafn_syntax_plan.md D-8）。
#[test]
fn a_file_that_binds_reflect_calls_its_own() {
    for own in [
        "fn reflect(let x: int) -> int:\n    return x\n",
        "@deco\nfn reflect(let x: int) -> int:\n    return x\n",
        "class reflect:\n    let x: int\n",
        "meta reflect(m: meta_class):\n    pass\n",
        "const reflect = abs\n",
        "let a, let reflect = pair\n",
        "for reflect in [abs]:\n    pass\n",
        "if True:\n    let reflect = abs\n",
    ] {
        assert!(!uses_builtin_reflect(&format!("{own}g(reflect(a))\n")), "{own}");
        assert!(!uses_builtin_reflect(&format!("g(reflect(a))\n{own}")), "後の束縛でも同じ: {own}");
        assert!(uses_builtin_reflect(&format!("{own}meta f():\n    let m = reflect(a)\n")), "メタ関数の中は組み込み: {own}");
    }
}

/// 名前を束縛しない使い方と、ほかの関数・クラスの中の束縛は、組み込みの `reflect(..)` を隠さない。
#[test]
fn other_uses_of_the_name_do_not_hide_reflect() {
    for other in [
        "fn h(let reflect: int) -> int:\n    return reflect\n",
        "fn h(mut reflect: int) -> int:\n    return reflect\n",
        "fn h() -> int:\n    let reflect = 1\n    return reflect\n",
        "class C:\n    let reflect: int\n    fn reflect(self) -> int:\n        return 1\n",
        "meta h(reflect: str):\n    pass\n",
        "k(reflect=1)\n",
        "o.reflect(a)\n",
    ] {
        assert!(uses_builtin_reflect(&format!("{other}g(reflect(a))\n")), "{other}");
    }
    // 関数の仮引数とローカル変数は、その関数の中だけ
    for (def, body) in [("fn h(let reflect: function) -> int:", ""), ("fn h() -> int:", "    let reflect = abs\n")] {
        let inside = format!("{def}\n{body}    if True:\n        g(reflect(a))\n    return 1\n");
        assert!(!uses_builtin_reflect(&inside), "{def}");
        assert!(uses_builtin_reflect(&format!("{inside}fn after():\n    g(reflect(a))\n")), "{def}");
    }
}

/// `!装飾子` は対象の宣言を**包む**（設計書 §1.6 / タスク 1-4）。
/// ⚠ `@` の `decorators` スロットとは別物。あちらは実行時クロージャ装飾子で据え置き。
#[test]
fn meta_decorator_wraps_its_target() {
    use crate::ast::{Expr, Stmt};
    let stmts = parse("!deco\nclass C:\n    mut x: int\n");
    let Stmt::MetaDecorated { decorators, target, .. } = &stmts[0] else {
        panic!("MetaDecorated を期待")
    };
    assert_eq!(decorators.len(), 1);
    assert!(matches!(&decorators[0], Expr::Ident { name, .. } if name == "deco"));
    assert!(matches!(**target, Stmt::ClassDef { .. }));
}

/// 対象は**変数束縛**でもよい（§1.6）。`@` は `fn` / `class` しか取らない。
#[test]
fn meta_decorator_accepts_a_variable_binding() {
    use crate::ast::Stmt;
    let stmts = parse("!deco\nlet v = 1\n");
    let Stmt::MetaDecorated { target, .. } = &stmts[0] else { panic!("MetaDecorated を期待") };
    assert!(matches!(**target, Stmt::Let(..)));
}

/// 対象は**クラスフィールド**でもよい（§1.6）。
#[test]
fn meta_decorator_accepts_a_class_field() {
    use crate::ast::Stmt;
    let stmts = parse("class C:\n    !deco\n    mut x: int\n");
    let Stmt::ClassDef { body, .. } = &stmts[0] else { panic!("ClassDef を期待") };
    let Stmt::MetaDecorated { target, .. } = &body[0] else { panic!("MetaDecorated を期待") };
    assert!(matches!(**target, Stmt::Field { .. }));
}

/// 引数付きの装飾子（`!deco(1, "x")`）も書ける。呼び出し式としてパースされる。
#[test]
fn meta_decorator_can_take_arguments() {
    use crate::ast::{Expr, Stmt};
    let stmts = parse("!deco(1, \"x\")\nfn g() -> int:\n    return 1\n");
    let Stmt::MetaDecorated { decorators, .. } = &stmts[0] else { panic!("MetaDecorated を期待") };
    assert!(matches!(&decorators[0], Expr::Call { .. }));
}

/// 複数の装飾子は 1 つの `MetaDecorated` にまとまる（上から順）。
#[test]
fn stacked_meta_decorators_collect_into_one_wrapper() {
    use crate::ast::{Expr, Stmt};
    let stmts = parse("!a\n!b\nfn g() -> int:\n    return 1\n");
    let Stmt::MetaDecorated { decorators, target, .. } = &stmts[0] else {
        panic!("MetaDecorated を期待")
    };
    let names: Vec<&str> = decorators
        .iter()
        .map(|d| match d {
            Expr::Ident { name, .. } => name.as_str(),
            _ => panic!("Ident を期待"),
        })
        .collect();
    assert_eq!(names, vec!["a", "b"], "書いた順に並ぶ");
    assert!(matches!(**target, Stmt::FnDef { .. }));
}

/// メタ関数だけが付けられる宣言とメンバーの `@` は、`!` と同じに宣言を包む（metafn_syntax_plan.md 2-3）。
#[test]
fn at_wraps_the_declarations_only_metafunctions_can_decorate() {
    use crate::ast::Stmt;
    let wrapped = |st: &Stmt, line: &str| {
        let Stmt::MetaDecorated { decorators, spans, target, .. } = st else { panic!("{line}: MetaDecorated を期待") };
        assert_eq!((decorators.len(), spans.len()), (2, 2), "{line}");
        assert!(!matches!(**target, Stmt::MetaDecorated { .. }), "{line}");
    };
    for line in ["let v = 1", "mut v = 1", "const V: int = 1", "enum E:\n    A", "new_type M: float", "gen g() -> int:\n    yield 1"] {
        wrapped(&parse(&format!("@a\n\n@b(1,\n   2)\n{line}\n"))[0], line);
    }
    let members = ["let x: int", "const K: int = 1", "fn f(self) -> int:\n        return 1", "static fn f() -> int:\n        return 1", "gen g(self) -> int:\n        yield 1"];
    for (line, head) in members.iter().flat_map(|m| [(m, "class C"), (m, "trait T")]) {
        let stmts = parse(&format!("{head}:\n    @a\n    @m.b\n    {line}\n"));
        let (Stmt::ClassDef { body, .. } | Stmt::TraitDef { body, .. }) = &stmts[0] else { panic!("{head}") };
        wrapped(&body[0], line);
    }
}

/// `fn` と `class` の前の `@` は、実行時の装飾子と同じに `decorators` に入る（どちらかは展開器が決める）。`@[..]` の行までは、
/// メタ関数だけが書けるので包む。
#[test]
fn at_before_a_function_or_a_class_is_left_to_the_expander() {
    use crate::ast::{Expr, Stmt};
    for decl in ["fn f() -> int:\n    return 1", "class C:\n    let x: int"] {
        let stmts = parse(&format!("@a\n@b\n{decl}\n"));
        let (Stmt::FnDef { decorators, .. } | Stmt::ClassDef { decorators, .. }) = &stmts[0] else { panic!("{decl}") };
        assert_eq!(decorators.len(), 2);

        let stmts = parse(&format!("@a\n@[b, c(1)]\n@d\n{decl}\n"));
        let Stmt::MetaDecorated { decorators, target, .. } = &stmts[0] else { panic!("{decl}") };
        assert!(matches!(&decorators[..], [Expr::Ident { .. }, Expr::List(items, _)] if items.len() == 2));
        let (Stmt::FnDef { decorators, .. } | Stmt::ClassDef { decorators, .. }) = &**target else { panic!("{decl}") };
        assert!(matches!(&decorators[..], [Expr::Ident { name, .. }] if name == "d"));
    }
}

/// `@` の後ろに書けない形のエラーは、書いた印で示す。
#[test]
fn at_on_a_wrong_target_is_rejected() {
    for (src, wants) in [
        ("@a\nprint(1)\n", "`@` decorators can only be applied to"),
        ("@a\ntrait T:\n    let x: int\n", "`@` decorators can only be applied to"),
        ("class C:\n    @a\n    pass\n", "`@` decorators can only be applied to"),
        ("fn f() -> int:\n    @a\n    class C:\n        let x: int\n    return 1\n", "top level of a module"),
        ("@[]\nlet x = 1\n", "`@[]` applies no decorator"),
        ("@[a, [b]]\nlet x = 1\n", "`@[..]` takes the decorators"),
        ("@[a][0]\nfn f() -> int:\n    return 1\n", "`@[..]` takes the decorators"),
    ] {
        let err = parse_fails(src);
        assert!(err.contains(wants), "{src}: {err}");
    }
}

/// ⚠ 対象にできない文を黙って包まない。包むと展開器が扱えない形が AST に入る。
#[test]
fn meta_decorator_on_a_non_declaration_is_rejected() {
    let err = parse_fails("!deco\nprint(1)\n");
    assert!(
        err.contains("can only be applied to a class, enum, new_type, function, field or variable binding"),
        "実際のエラー: {err}"
    );
}

/// ⚠ `private:` 節の中の装飾子付きフィールドにもアクセス指定が効くこと。
/// 包みを剥がさずに access を入れると、装飾したフィールドだけ public のまま残る。
#[test]
fn access_section_reaches_through_a_meta_decorator() {
    use crate::ast::{Accessibility, Stmt};
    let stmts = parse("class C:\n    private:\n    !deco\n    mut secret: int\n");
    let Stmt::ClassDef { body, .. } = &stmts[0] else { panic!("ClassDef を期待") };
    let Stmt::MetaDecorated { target, .. } = &body[0] else { panic!("MetaDecorated を期待") };
    let Stmt::Field { access, .. } = &**target else { panic!("Field を期待") };
    assert_eq!(*access, Accessibility::Private);
}

/// ⚠⚠ `quote` は関数を抜ける（設計書 §1.3）。同じブロックのそれ以降は**決して走らない**。
/// 黙って捨てると「書いたのに動かない」——メタ関数で一番避けたい失敗形になる（タスク 3-5）。
#[test]
fn a_statement_after_quote_is_rejected() {
    let err = parse_fails("exprconst !fn f() -> None:\n    quote code:\n        pass\n    print(1)\n");
    assert!(err.contains("never runs"), "実際のエラー: {err}");
}

/// ⚠ **`if` の枝の中の `quote` の後に、その `if` より後ろの文が続くのは正常**。
/// 枝を通らなければ走る。⇒ 見るのは「同じブロックの後ろ」だけ。
#[test]
fn a_quote_inside_an_if_does_not_make_the_rest_unreachable() {
    use crate::ast::Stmt;
    let stmts = parse(
        "exprconst !fn f(n: int) -> None:\n    if n > 0:\n        quote code:\n            pass\n    quote code:\n",
    );
    let Stmt::MetaFnDef { body, .. } = &stmts[0] else { panic!("MetaFnDef を期待") };
    assert_eq!(body.len(), 2, "`if` と後続の `quote` の 2 文");
}

/// 入れ子のブロックの中でも同じ規則が効くこと。
#[test]
fn a_statement_after_quote_inside_a_nested_block_is_rejected() {
    let err = parse_fails(
        "exprconst !fn f(n: int) -> None:\n    if n > 0:\n        quote code:\n            pass\n        print(1)\n    quote code:\n",
    );
    assert!(err.contains("never runs"), "実際のエラー: {err}");
}
