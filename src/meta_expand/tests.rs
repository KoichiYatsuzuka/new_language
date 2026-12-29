// meta_expand/tests.rs — メタ関数の展開器のテスト（共通の補助と、展開の基本）。

mod code;
mod decorators;
mod meta_members;
mod modules;
mod projections;
mod templates;
mod type_names;

use super::*;
use crate::ast::{CodePiece, Expr};

/// ソースを展開して、残った文の種別名を並べたものを返す。
fn expand_kinds(src: &str) -> Result<Vec<&'static str>, String> {
    let out = expand(src)?;
    Ok(out.iter().map(crate::stmt_walk::stmt_kind_of).collect())
}

/// パースして、文の列と**そのパーサが使った node-id カウンタ**を返す。
///
/// ⚠ カウンタを展開器へ渡すのが要点（設計書 §0.3 / タスク 2-1）。
type Parsed = (
    Vec<Stmt>,
    std::rc::Rc<std::cell::Cell<u32>>,
    std::collections::HashMap<String, crate::parser::TraitInfo>,
);

fn parse(src: &str) -> Result<Parsed, String> {
    let tokens = crate::lexer::Lexer::new(src, "").tokenize();
    let mut parser = crate::parser::Parser::new(tokens, None);
    let stmts = parser.parse_program()?;
    Ok((stmts, parser.node_counter(), parser.known_traits()))
}

fn expand(src: &str) -> Result<Vec<Stmt>, String> {
    let (stmts, counter, traits) = parse(src)?;
    expand_program(stmts, counter, traits)
}

/// メタ関数の定義は**登録されて AST から消える**（設計書 §1.7）。
/// ⚠ 消えないと、展開後の AST に実行できない文が残る。
#[test]
fn metafn_definitions_are_removed_from_the_ast() {
    let kinds = expand_kinds(
        "meta place_it() -> None:\n    quote code:\n\nprint(1)\n",
    )
    .expect("expand");
    assert_eq!(kinds, vec!["Expr"], "`print(1)` だけが残る");
}

/// 配置メタ関数の呼び出しが、`quote` した `Code` の中身で置き換わる。
#[test]
fn a_placing_metafn_call_is_replaced_by_its_code() {
    let out = expand(
        "meta place_it() -> None:\n    quote code:\n        let placed = 1\n\nplace_it()\n",
    )
    .expect("expand");
    assert_eq!(out.len(), 1);
    assert!(
        matches!(&out[0], Stmt::Let(name, _, _, _) if name == "placed"),
        "置かれたのは `let placed = 1`: {:?}",
        crate::stmt_walk::stmt_kind_of(&out[0])
    );
}

/// 空の `code:` を `quote` すると**何も置かれない**（設計書 §1.2 の B-2）。
#[test]
fn quoting_an_empty_code_block_places_nothing() {
    let kinds = expand_kinds(
        "meta place_nothing() -> None:\n    quote code:\n\nplace_nothing()\nprint(1)\n",
    )
    .expect("expand");
    assert_eq!(kinds, vec!["Expr"], "`print(1)` だけが残る");
}

/// スプライス `<! !>` が展開時の値で埋まる（設計書 §1.4）。
/// ⚠ `str` は**識別子**になる（文字列リテラルではない）。
#[test]
fn a_splice_fills_in_an_identifier() {
    let out = expand(
        "meta bind(n: str) -> None:\n    quote code:\n        let <! n !> = 1\n\nbind(\"chosen\")\n",
    )
    .expect("expand");
    assert_eq!(out.len(), 1);
    assert!(
        matches!(&out[0], Stmt::Let(name, _, _, _) if name == "chosen"),
        "スプライスした名前で束縛される"
    );
}

/// 置いたコードがさらにメタ関数を呼ぶ形も、同じ前向きの走査で処理される。
/// ⚠ これは**反復ではない**（§1.7 の「前方のみ参照」は保たれる）。
#[test]
fn code_placed_by_a_metafn_is_expanded_too() {
    let out = expand(
        "meta inner() -> None:\n    quote code:\n        let deep = 1\n\nmeta outer() -> None:\n    quote code:\n        inner()\n\nouter()\n",
    )
    .expect("expand");
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], Stmt::Let(name, _, _, _) if name == "deep"));
}

/// ⚠ `quote` に到達せず抜けたら**エラー**（設計書 §1.1）。
/// 黙って無視すると「メタ関数を書いたのに何も起きない」になる。
#[test]
fn a_placing_metafn_that_never_quotes_is_an_error() {
    let err = expand("meta nothing() -> None:\n    pass\n\nnothing()\n")
        .expect_err("エラーになること");
    assert!(err.contains("without placing any `Code`"), "実際のエラー: {err}");
}

/// ⚠⚠ 展開時の `print` は **stderr** へ出す（設計書 §4.1 / タスク 3-4）。
/// stdout に混ざると `compare_python_impl` / `compare_outputs` の差分比較が壊れ、
/// 「意味論を守る唯一の網」が**黙って無効**になる。
#[test]
fn the_expander_redirects_print_to_stderr() {
    let mut ex = Expander::new(
        std::rc::Rc::new(std::cell::Cell::new(0)),
        std::collections::HashMap::new(),
    );
    assert!(!ex.interp.is_meta_expanding(), "前口上を読む前は既定のまま");
    ex.load_prelude().expect("prelude");
    assert!(
        ex.interp.is_meta_expanding(),
        "展開器のインタプリタが出力先を切り替えていない"
    );
}

/// `@tag_with("seen")` は `tag_with(対象, "seen")` を呼ぶ（metafn_syntax_plan.md D-2）。
#[test]
fn the_arguments_of_a_decorator_follow_its_target() {
    let out = expand(concat!(
        "meta tag_with(m, label: str) -> None:\n",
        "    let n = m.name + \"_\" + label\n",
        "    quote code:\n",
        "        let <! n !> = 1\n",
        "\n",
        "@tag_with(\"seen\")\n",
        "fn f() -> int:\n",
        "    return 1\n",
    ))
    .expect("expand");
    assert!(out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "f_seen")), "装飾子の引数が届いていない");
}

/// ⚠⚠ メタ関数に束縛した `const` は**展開時専用**なので実行時の AST から消える（タスク 4-8）。
/// 残すと実行時に**もう存在しないメタ関数の名前**を読んで `NameError` になる（実測）。
/// ⚠ `tagged` は配置メタ関数。別名で呼んでも入口の検査（3-8）を通ることもここで見ている
/// —— フラグを**名前ではなく実体で**立てているから通る。
#[test]
fn a_const_bound_to_a_metafn_works_as_a_decorator_and_vanishes() {
    let out = expand(concat!(
        "meta tagged(m) -> None:\n",
        "    quote code:\n",
        "        let tag_seen = 1\n",
        "\n",
        "const my_deco = tagged\n",
        "\n",
        "@my_deco\n",
        "fn f() -> int:\n",
        "    return 1\n",
    ))
    .expect("expand");
    let kinds: Vec<&str> = out.iter().map(crate::stmt_walk::stmt_kind_of).collect();
    assert_eq!(kinds, vec!["Let"], "`const my_deco` が残っていない・装飾子が効いていること");
}

/// 値を返すだけの `pre` は装飾子にできない（metafn_syntax_plan.md D-10）。
#[test]
fn a_pre_metafunction_is_not_a_decorator() {
    let err = expand(concat!(
        "pre not_a_deco(m) -> int:\n",
        "    return 42\n",
        "\n",
        "@not_a_deco\n",
        "fn f() -> int:\n",
        "    return 1\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("`@not_a_deco` cannot be used as a decorator") && err.contains("line 4, col 1"), "実際のエラー: {err}");
}

/// ⚠⚠ **配置メタ関数を呼んでよいのは展開器だけ**（設計書 §1.1 の表・タスク 3-8）。
/// メタ関数の本体から呼ぶと `quote` の結果はただの返り値になり、**黙って捨てられた**
/// （実測: 置いたつもりの `print("hi")` が消えて exit 0）。純粋メタ関数からも同じ。
#[test]
fn a_placing_metafn_called_from_a_metafn_is_an_error() {
    let greet = concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "        print(\"hi\")\n",
        "\n",
    );
    let from_placing = format!(
        "{greet}meta outer() -> None:\n    greet()\n    quote code:\n\nouter()\n"
    );
    let from_pure = format!(
        "{greet}pre helper() -> Code:\n    greet()\n    let c = code:\n    return c\n\n\
             meta outer() -> None:\n    quote helper()\n\nouter()\n"
    );
    for src in [from_placing, from_pure] {
        let err = expand(&src).expect_err("弾かれること");
        assert!(
            err.contains("placing metafunction 'greet' can only run as a statement"),
            "実際のエラー: {err}"
        );
        assert!(err.contains("(raised by metafunction 'outer')"), "実際のエラー: {err}");
    }
}

/// ⚠ 実引数の中（式の位置）でも同じ。展開器が呼ぶのは**文として書かれた呼び出し**だけ。
#[test]
fn a_placing_metafn_used_as_an_argument_is_an_error() {
    let err = expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "\n",
        "meta take(c) -> None:\n",
        "    quote code:\n",
        "\n",
        "take(greet())\n",
    ))
    .expect_err("弾かれること");
    assert!(
        err.contains("can only run as a statement")
            && err.contains("(raised while evaluating the arguments of 'take')"),
        "実際のエラー: {err}"
    );
}

/// ⚠⚠ 実引数の中の `compile_error` は**文面が出る**（タスク 3-8）。
/// 以前は実引数の評価だけ例外の整形を通っておらず、番兵文字列 ` __raise__` が漏れた（実測）。
#[test]
fn compile_error_in_an_argument_is_reported_with_its_message() {
    let err = expand(concat!(
        "pre checked(n: int) -> int:\n",
        "    if n < 0:\n",
        "        compile_error(\"n must not be negative\")\n",
        "    return n\n",
        "\n",
        "meta bind(value: int) -> None:\n",
        "    quote code:\n",
        "        let x = <! value !>\n",
        "\n",
        "bind(checked(-1))\n",
    ))
    .expect_err("弾かれること");
    assert!(
        err.contains("n must not be negative (raised while evaluating the arguments of 'bind')"),
        "実際のエラー: {err}"
    );
    assert!(!err.contains("__raise__"), "番兵が漏れている: {err}");
}

/// ⚠⚠ 装飾子の引数の評価の失敗は**握り潰さない**（タスク 3-8）。
/// 以前は `.ok()` で捨てていたので「前に宣言されていない」という無関係な診断になった（実測）。
#[test]
fn a_failing_argument_of_a_decorator_is_described() {
    let err = expand(concat!(
        "meta tag_with(m, n: int) -> None:\n",
        "    quote m.code()\n",
        "\n",
        "@tag_with(1 // 0)\n",
        "fn f() -> int:\n",
        "    return 1\n",
    ))
    .expect_err("弾かれること");
    assert!(
        err.contains("while evaluating the arguments of 'tag_with") && err.contains("ZeroDivisionError"),
        "実際のエラー: {err}"
    );
    assert!(!err.contains("not a metafunction declared"), "取り違えている: {err}");
}

/// ⚠ 実行時の `NameError` への書き添えは**メタ関数の名前のときだけ**（タスク 3-8）。
#[test]
fn a_runtime_name_error_on_a_removed_metafn_gets_a_note() {
    let metafns: std::collections::HashMap<String, bool> =
        [("greet".to_string(), true), ("frag".to_string(), false)].into_iter().collect();
    let placing = explain_removed_metafn("NameError: 'greet' is not defined".into(), &metafns);
    assert!(placing.contains("note: 'greet' is a placing metafunction"), "{placing}");
    let pure = explain_removed_metafn("NameError: 'frag' is not defined".into(), &metafns);
    assert!(pure.contains("note: 'frag' is a pure metafunction"), "{pure}");
    let other = explain_removed_metafn("NameError: 'other' is not defined".into(), &metafns);
    assert_eq!(other, "NameError: 'other' is not defined", "関係ない名前には書き添えない");
}

/// ⚠⚠ 宣言は**あるが**メタ情報を持たない種類に `reflect(..)` を当てたら、**そう言う**（タスク 3-9）。
/// 以前は対象の種類だけを宣言表に入れていたので「前に何も宣言されていない」と誤報した（実測）。
#[test]
fn reflect_on_a_metafn_says_what_it_is() {
    let err = expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "\n",
        "meta show(m) -> None:\n",
        "    quote code:\n",
        "\n",
        "show(reflect(greet))\n",
    ))
    .expect_err("弾かれること");
    assert!(
        err.contains("`reflect(greet)` is not available — 'greet' is a placing metafunction"),
        "実際のエラー: {err}"
    );
}

/// ⚠⚠ `reflect(..)` が**実行時に**評価されたら「宣言されていない」ではない（タスク 3-9）。
/// `print(reflect(T))` は位置制限（1-3）を通る（呼び先がメタ関数かはパース時に分からない）ので、
/// 展開器が評価しないまま実行時に来る。以前は「前に何も宣言されていない」と誤報した（実測）。
#[test]
fn reflect_evaluated_at_run_time_says_so() {
    let interp = Interpreter::new();
    let err = interp.meta_lookup_error("Marker");
    assert!(
        err.contains("can only be evaluated while the compile-time expander runs"),
        "実際のエラー: {err}"
    );
}

/// ⚠⚠ 装飾子の失敗は**どの宣言のものか**を位置で言う（タスク 3-9）。
/// `Expr::Ident` は位置を持たないので、以前は位置の無い診断になっていた（実測）。
#[test]
fn a_decorator_failure_points_at_the_decorator() {
    let err = expand(concat!(
        "meta refuses(m, why: str) -> None:\n",
        "    compile_error(why)\n",
        "\n",
        "@refuses(\"not this one\")\n",
        "fn f() -> int:\n",
        "    return 1\n",
    ))
    .expect_err("弾かれること");
    assert!(
        err.contains("while expanding '@refuses(...)' at") && err.contains("line 4, col 1"),
        "実際のエラー: {err}"
    );
}

/// ⚠ メソッド形の射影（`has_field` など）も**どの射影か**を言う（タスク 3-9）。
#[test]
fn a_method_projection_that_does_not_fit_names_itself() {
    let err = expand(concat!(
        "fn helper() -> int:\n",
        "    return 1\n",
        "\n",
        "meta probe(m) -> None:\n",
        "    let b = m.has_field(\"x\")\n",
        "    quote code:\n",
        "\n",
        "probe(reflect(helper))\n",
    ))
    .expect_err("弾かれること");
    assert!(
        err.contains("`.has_field()` needs a class or trait"),
        "実際のエラー: {err}"
    );
}

/// ⚠⚠ 置いたコードの構文エラーは `code:` の中の**書いた位置**を指す（タスク 5-1 で発見）。
/// 2-3 で行ごとに位置を記録していたのに、この文面では使っておらず呼び出し位置しか出なかった。
#[test]
fn a_placed_code_parse_error_points_into_the_code_block() {
    let err = expand(concat!(
        "meta broken() -> None:\n",
        "    quote code:\n",
        "        let = 1\n",
        "\n",
        "broken()\n",
    ))
    .expect_err("弾かれること");
    assert!(
        err.contains("inside the `code:` block") && err.contains("line 3, col 13"),
        "実際のエラー: {err}"
    );
}

/// ⚠⚠ **メタ関数でない関数の中では、メタ関数を呼べない**（設計書 §1.1・2026-09-25 確定・タスク 2-11）。
/// 以前は展開されずに残り、**その関数を呼んだときに**実行時 `NameError` になった。
#[test]
fn a_placing_call_inside_a_function_is_rejected() {
    let err = expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "        print(\"hi\")\n",
        "\n",
        "fn work() -> None:\n",
        "    greet()\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("placing metafunction 'greet' cannot be called inside function 'work'"), "実際のエラー: {err}");
}

/// ⚠ メソッドも関数。クラス本体に**文として**書いた呼び出しとは別物。
#[test]
fn a_placing_call_inside_a_method_is_rejected() {
    let err = expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "        print(\"hi\")\n",
        "\n",
        "class C:\n",
        "    fn m(self) -> None:\n",
        "        greet()\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("cannot be called inside function 'm'"), "実際のエラー: {err}");
}

/// ⚠ 最上位でも**ブロックの中**は置き換えない。ブロックは実行時に走るが、
/// メタ関数は展開時に走る（展開時に選びたいならメタ関数の中で `const` で分岐する）。
#[test]
fn a_placing_call_inside_a_top_level_block_is_rejected() {
    let err = expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "        print(\"hi\")\n",
        "\n",
        "const DEBUG = True\n",
        "if DEBUG:\n",
        "    greet()\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("cannot be called inside a block"), "実際のエラー: {err}");
}

/// ⚠ 配置メタ関数は値を返さない（§1.1）。
#[test]
fn a_placing_metafn_used_as_a_value_is_rejected() {
    let err = expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "        print(\"hi\")\n",
        "\n",
        "let x = greet()\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("placing metafunction 'greet' cannot be used as a value"), "実際のエラー: {err}");
}

/// ⚠ 純粋メタ関数は `Code` を返す。通常コードからは呼べない（§1.1）。
#[test]
fn a_pure_metafn_called_from_ordinary_code_is_rejected() {
    let err = expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "        print(\"hi\")\n",
        "\n",
        "pre frag() -> Code:\n",
        "    let c = code:\n",
        "    return c\n",
        "\n",
        "frag()\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("pure metafunction 'frag' cannot be called from ordinary code"), "実際のエラー: {err}");
}

/// ⚠ 入れ子のメタ関数の定義は許さない（§1.1・2026-09-25 確定）。
#[test]
fn a_metafn_defined_inside_a_function_is_rejected() {
    let err = expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "        print(\"hi\")\n",
        "\n",
        "fn outer() -> None:\n",
        "    pre inner() -> Code:\n",
        "        let c = code:\n",
        "        return c\n",
        "    print(1)\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("metafunction 'inner' is defined inside function 'outer'"), "実際のエラー: {err}");
}

/// ⚠ 関数の中の `@装飾子` も展開されない。以前は実行時まで残って落ちた。
#[test]
fn a_decorator_inside_a_function_is_rejected() {
    let err = expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "        print(\"hi\")\n",
        "\n",
        "meta deco(m) -> None:\n",
        "    quote m.code()\n",
        "\n",
        "fn f() -> None:\n",
        "    @deco\n",
        "    let x = 1\n",
        "    print(x)\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("decorator '@deco' is written inside function 'f'"), "実際のエラー: {err}");
}

/// ⚠ 通常コードの `reflect(..)` は展開時に止める（以前は実行時に 3-9 の文面で落ちた）。
#[test]
fn reflect_in_ordinary_code_is_rejected_while_expanding() {
    let err = expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "        print(\"hi\")\n",
        "\n",
        "class Marker:\n",
        "    mut id: int\n",
        "\n",
        "print(reflect(Marker))\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("`reflect(Marker)` is written at the top level in ordinary code"), "実際のエラー: {err}");
}

/// ⚠⚠ 同じ名前の普通の束縛（ここでは仮引数）があるメタ関数は**調べない**（保守的・2-11）。
/// 見分けるにはスコープの追跡が要り、取り違えると正しいプログラムを弾くので。
#[test]
fn a_parameter_that_shadows_a_metafn_is_not_rejected() {
    expand(concat!(
        "meta greet() -> None:\n",
        "    quote code:\n",
        "        print(\"hi\")\n",
        "\n",
        "fn shadow(greet: int) -> int:\n",
        "    return greet + 1\n",
        "\n",
        "greet()\n",
    ))
    .expect("仮引数の `greet` はメタ関数ではない");
}
