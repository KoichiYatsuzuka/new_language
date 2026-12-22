// meta_expand/tests/code.rs — 展開中に使える組み込み・`Code` の操作・スプライス・展開のエラーの文面。

use super::*;

/// ⚠⚠ 展開時は**決定的で副作用の無い**ビルトインしか呼べない（D26 / 参考N・タスク 3-7）。
/// 強制していなかった頃は、メタ関数の中で `open` がそのまま通ってファイルを開けた（実測）。
/// エディタが展開を走らせるようになると（D5）、打鍵のたびにファイルを触ることになる。
#[test]
fn forbidden_builtins_are_rejected_while_expanding() {
    for (call, name) in [
        ("open(\"x.txt\", FileOpenMode.read)", "open"),
        ("id(1)", "id"),
        ("getenv(\"PATH\")", "getenv"),
        ("parse_ar(\"let a = 1\")", "parse_ar"),
    ] {
        let src = format!(
            concat!(
                "exprconst !fn sneaky() -> None:\n",
                "    let r = {}\n",
                "    quote code:\n",
                "\n",
                "sneaky()\n",
            ),
            call
        );
        let err = expand(&src).expect_err(name);
        assert!(
            err.contains(&format!("`{name}` cannot be called while expanding")),
            "{name} が通ってしまった: {err}"
        );
    }
}

/// ⚠ レシーバの型で止める（メソッド名で並べると後から足したメソッドが素通りする）。
/// `EventLoop` は大域の単一値なので、生成を止めるだけでは足りない。
#[test]
fn the_event_loop_cannot_be_touched_while_expanding() {
    let err = expand(concat!(
        "exprconst !fn ev() -> None:\n",
        "    EventLoop.run()\n",
        "    quote code:\n",
        "\n",
        "ev()\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("the event loop cannot be used while expanding"), "実際のエラー: {err}");
}

/// ⚠ 許可されたビルトインは今まで通り使える（厳しすぎないことの対照）。
#[test]
fn allowed_builtins_still_work_while_expanding() {
    let out = expand(concat!(
        "exprconst !fn count_up() -> None:\n",
        "    let n = len([1, 2, 3]) + int(\"4\")\n",
        "    let name = \"v\" + str(n)\n",
        "    quote code:\n",
        "        let <! name !> = 1\n",
        "\n",
        "count_up()\n",
    ))
    .expect("expand");
    assert!(matches!(&out[0], Stmt::Let(n, _, _, _) if n == "v7"));
}

/// ⚠⚠ **装飾子で関数を包む**（タスク 2-10 の本来の用途）。元の本体を別名で残し、
/// 同名のラッパーを置く。`Code` の `+` と 1 行ずつの反復が無いと書けない。
#[test]
fn a_decorator_can_wrap_a_function_keeping_its_body() {
    let out = expand(concat!(
        "exprconst !fn logged(m) -> None:\n",
        "    let impl_name = m.name + \"_impl\"\n",
        "    mut first = True\n",
        "    mut rest = code:\n",
        "    for line in m.code():\n",
        "        if first:\n",
        "            first = False\n",
        "        else:\n",
        "            rest = rest + line\n",
        "    let head = code:\n",
        "        fn <! impl_name !>(x: int) -> int:\n",
        "    let wrapper = code:\n",
        "        fn <! m.name !>(x: int) -> int:\n",
        "            return <! impl_name !>(x)\n",
        "    quote head + rest + wrapper\n",
        "\n",
        "!logged\n",
        "fn double(x: int) -> int:\n",
        "    let y = x * 2\n",
        "    return y\n",
    ))
    .expect("expand");
    let fns: Vec<(&str, usize)> = out
        .iter()
        .filter_map(|s| match s {
            Stmt::FnDef { name, body, .. } => Some((name.as_str(), body.len())),
            _ => None,
        })
        .collect();
    assert_eq!(
        fns,
        vec![("double_impl", 2), ("double", 1)],
        "元の本体（2 文）が別名で残り、同名のラッパーが置かれること"
    );
}

/// `.indent()` はメソッド形で `+` より強く結合する（§1.2）。`if` の中へ入れられる。
#[test]
fn indent_nests_a_fragment_under_another() {
    let out = expand(concat!(
        "exprconst !fn guarded() -> None:\n",
        "    let body = code:\n",
        "        let inside = 1\n",
        "    let guard = code:\n",
        "        if True:\n",
        "    quote guard + body.indent()\n",
        "\n",
        "guarded()\n",
    ))
    .expect("expand");
    let Stmt::If { .. } = &out[0] else { panic!("`if` が置かれていない") };
}

/// ⚠⚠ **0 未満になる行が生じる `.dedent()` はエラー**（§1.2）。
/// 黙って 0 で止めると、入れ子の関係が崩れた断片が「それらしく」置かれる。
#[test]
fn dedent_below_the_start_is_an_error() {
    let err = expand(concat!(
        "exprconst !fn bad() -> None:\n",
        "    let c = code:\n",
        "        print(1)\n",
        "    quote c.dedent()\n",
        "\n",
        "bad()\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("left of its start"), "実際のエラー: {err}");
}

/// ⚠⚠ `.code()` は**本体ごと**元のコードを返す（設計書 §1.5 / タスク 4-7）。
/// 本体が黙って落ちる `.code()` は最悪の失敗形（`stub_gen` を流用しなかった理由）。
#[test]
fn code_returns_the_whole_declaration_including_its_body() {
    let out = expand(concat!(
        "exprconst !fn duplicate(m) -> None:\n",
        "    quote m.code()\n",
        "\n",
        "!duplicate\n",
        "fn triple(x: int) -> int:\n",
        "    let y = x * 3\n",
        "    return y\n",
    ))
    .expect("expand");
    let Stmt::FnDef { name, body, .. } = &out[0] else { panic!("FnDef を期待") };
    assert_eq!(name, "triple");
    assert_eq!(body.len(), 2, "本体の 2 文が残っていること");
}

/// `.declared_at` は宣言が書かれた位置（参考B #7）。
#[test]
fn declared_at_points_at_the_declaration() {
    let out = expand(concat!(
        "\n",
        "\n",
        "fn area(w: int) -> int:\n",   // 3 行目
        "    return w\n",
        "\n",
        "exprconst !fn where_is(m) -> None:\n",
        "    let loc = m.declared_at\n",
        "    let n = \"line_\" + str(loc.line)\n",
        "    quote code:\n",
        "        let <! n !> = 1\n",
        "\n",
        "where_is(^area)\n",
    ))
    .expect("expand");
    assert!(
        out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "line_3")),
        "3 行目を指していない"
    );
}

/// ⚠ 合成された宣言（自動 `__init__` など）には元のコードが無い。**そう言う**。
/// 空の `Code` を返すと「本体が空の関数」と読めてしまう。
#[test]
fn code_of_a_generated_declaration_says_so() {
    let err = expand(concat!(
        "class Point:\n",
        "    mut x: int\n",
        "\n",
        "exprconst !fn show(m) -> None:\n",
        "    let init = m.methods[0]\n",
        "    let c = init.code()\n",
        "    quote code:\n",
        "\n",
        "show(^Point)\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("was generated rather than written in source"), "実際のエラー: {err}");
}

/// 展開時型推論（設計書 D15 / タスク 4-4）。注釈の無い束縛でも `.type` が答えを持つ。
/// ⚠ 新しい推論器は書いていない。型検査器を「ここまでの文」にかけて束縛の型を読むだけ。
#[test]
fn an_unannotated_binding_has_an_inferred_type() {
    let out = expand(concat!(
        "class Point:\n",
        "    mut x: int\n",
        "\n",
        "let origin = Point(0)\n",
        "\n",
        "exprconst !fn same_type(m) -> None:\n",
        "    let t = m.type\n",
        "    quote code:\n",
        "        let <! t !> = 1\n",
        "\n",
        "same_type(^origin)\n",
    ))
    .expect("expand");
    assert!(
        out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "Point")),
        "`origin` の型が `Point` と推論されていない"
    );
}

/// ⚠ 装飾子の対象になった束縛は**まだ展開済みの文に入っていない**。
/// ⇒ 推論の前提に足して推論する（足さないと「その名前は無い」になる）。
#[test]
fn a_decorated_binding_has_an_inferred_type_too() {
    let out = expand(concat!(
        "exprconst !fn typed_copy(m) -> None:\n",
        "    let t = m.type\n",
        "    quote code:\n",
        "        let copy_of: <! t !> = 0\n",
        "\n",
        "!typed_copy\n",
        "let source = 42\n",
    ))
    .expect("expand");
    let Some(Stmt::Let(_, Some(t), _, _)) = out.first() else {
        panic!("注釈付きの `let` が置かれていない")
    };
    assert_eq!(t, "int");
}

/// ⚠⚠ 推論できなければ**エラー**。`unknown` のような文字列を型名として返すと、
/// スプライスされたときに壊れた型注釈が黙って通る。
#[test]
fn an_uninferable_binding_type_is_an_error() {
    let err = expand(concat!(
        "exprconst !fn show(m) -> None:\n",
        "    let t = m.type\n",
        "    quote code:\n",
        "\n",
        "let mystery = unknown_thing\n",
        "show(^mystery)\n",
    ))
    .expect_err("弾かれること");
    assert!(
        err.contains("could not be inferred at expansion time"),
        "実際のエラー: {err}"
    );
}

/// ⚠⚠ スプライスした `str` は**識別子として正しくなければならない**（タスク 4-3）。
/// 確かめないと空白入りの変数が黙って作られる（`"a b"` で実際に完走した）。
#[test]
fn a_spliced_str_that_is_not_an_identifier_is_rejected() {
    for bad in ["a b", "list[int]", "if", "1x", ""] {
        let src = format!(
            concat!(
                "exprconst !fn bind(n: str) -> None:\n",
                "    quote code:\n",
                "        let <! n !> = 1\n",
                "\n",
                "bind({:?})\n",
            ),
            bad
        );
        let err = expand(&src).expect_err(bad);
        assert!(
            err.contains("is not a single identifier"),
            "{bad:?} が通ってしまった: {err}"
        );
    }
}

/// ⚠ 正しい識別子は今まで通り通る（上の検査が厳しすぎないことの対照）。
#[test]
fn a_spliced_str_that_is_an_identifier_is_accepted() {
    for good in ["answer", "_private", "Point", "x1"] {
        let src = format!(
            concat!(
                "exprconst !fn bind(n: str) -> None:\n",
                "    quote code:\n",
                "        let <! n !> = 1\n",
                "\n",
                "bind({:?})\n",
            ),
            good
        );
        let out = expand(&src).unwrap_or_else(|e| panic!("{good:?} が弾かれた: {e}"));
        assert!(
            matches!(&out[0], Stmt::Let(n, _, _, _) if n == good),
            "{good:?} で束縛されていない"
        );
    }
}

/// ⚠⚠ 置いたコードがさらにメタ関数を呼ぶ形では、失敗した地点だけ見ても
/// **なぜそこにその呼び出しがあるのか**が追えない（タスク 3-3）。
/// ⇒ 出所の列（どのメタ関数がどこから置いたか）を添える。
#[test]
fn a_nested_expansion_reports_where_it_came_from() {
    let err = expand(concat!(
        "exprconst !fn inner() -> None:\n",
        "    compile_error(\"inner refuses\")\n",
        "\n",
        "exprconst !fn outer() -> None:\n",
        "    quote code:\n",
        "        inner()\n",
        "\n",
        "outer()\n",
    ))
    .expect_err("止まること");
    assert!(err.contains("inner refuses"), "実際のエラー: {err}");
    assert!(
        err.contains("while expanding 'inner'"),
        "内側の出所が無い: {err}"
    );
    assert!(
        err.contains("while expanding 'outer'"),
        "外側の出所が無い —— 「なぜそこに inner() があるのか」が追えない: {err}"
    );
}

/// `compile_error("...")` は**利用者が意図して展開を止める**道具（タスク 3-2）。
/// ⚠ 出るのは**書いた文面だけ**。traceback を被せると肝心の一文が埋もれる。
#[test]
fn compile_error_reports_only_the_authors_message() {
    let err = expand(concat!(
        "exprconst !fn need_positive(n: int) -> None:\n",
        "    if n <= 0:\n",
        "        compile_error(\"need_positive requires a positive literal\")\n",
        "    quote code:\n",
        "        print(1)\n",
        "\n",
        "need_positive(0)\n",
    ))
    .expect_err("止まること");
    assert!(
        err.contains("need_positive requires a positive literal"),
        "実際のエラー: {err}"
    );
    assert!(!err.contains("Traceback"), "traceback が被さっている: {err}");
    assert!(!err.contains("MetaAbort"), "内部の例外名が漏れている: {err}");
}

/// ⚠ 条件を満たすときは**普通に置く**（`compile_error` が常に止めてしまわないこと）。
#[test]
fn compile_error_does_not_fire_when_the_check_passes() {
    let out = expand(concat!(
        "exprconst !fn need_positive(n: int) -> None:\n",
        "    if n <= 0:\n",
        "        compile_error(\"nope\")\n",
        "    quote code:\n",
        "        let accepted = 1\n",
        "\n",
        "need_positive(5)\n",
    ))
    .expect("expand");
    assert!(matches!(&out[0], Stmt::Let(n, _, _, _) if n == "accepted"));
}

/// ⚠⚠ 同じメタ関数を 2 回呼ぶと、置いたコードの局所名がぶつかる（タスク 3-1）。
/// `gensym` が毎回違う名前を返すことで初めて「置ける道具」になる。
#[test]
fn gensym_keeps_placed_local_names_apart() {
    let out = expand(concat!(
        "exprconst !fn twice() -> None:\n",
        "    quote code:\n",
        "        let <! gensym(\"tmp\") !> = 1\n",
        "\n",
        "twice()\n",
        "twice()\n",
    ))
    .expect("expand");
    let names: Vec<&str> = out
        .iter()
        .filter_map(|s| match s {
            Stmt::Let(n, _, _, _) => Some(n.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names.len(), 2, "2 本置かれること");
    assert_ne!(names[0], names[1], "名前が違うこと: {names:?}");
    assert!(names.iter().all(|n| n.starts_with("tmp__")), "接頭辞が付くこと: {names:?}");
}

/// ⚠ `gensym` を使わなければ**ぶつかる**（上のテストが何を守っているかの対照）。
/// ⚠ ぶつかり方は**静的型検査の二重宣言**なので、展開そのものは通る。
#[test]
fn placing_the_same_local_name_twice_collides() {
    let out = expand(concat!(
        "exprconst !fn twice() -> None:\n",
        "    quote code:\n",
        "        let tmp = 1\n",
        "\n",
        "twice()\n",
        "twice()\n",
    ))
    .expect("展開自体は通る");
    let names: Vec<&str> = out
        .iter()
        .filter_map(|s| match s {
            Stmt::Let(n, _, _, _) => Some(n.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["tmp", "tmp"], "同じ名前が 2 本置かれる（この後 型検査が弾く）");
}
