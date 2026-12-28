// meta_expand/tests/projections.rs — 展開時に見える名前と `^`（宣言の情報）・装飾子による差し替え。

use super::modules::*;
use super::templates::{body_of, find_decl};
use super::*;

/// `const` は**展開時にも値が確定している**ので読める（設計書 §1.7 / タスク 3-6）。
/// ⚠ これが無いと「展開時に分岐する」用途がほぼ書けない（仮引数しか見られない）。
#[test]
fn a_const_is_readable_while_expanding() {
    let out = expand(concat!(
        "const N = 3\n",
        "\n",
        "exprconst !fn pick() -> None:\n",
        "    if N > 1:\n",
        "        quote code:\n",
        "            let big = 1\n",
        "    quote code:\n",
        "        let small = 1\n",
        "\n",
        "pick()\n",
    ))
    .expect("expand");
    let names: Vec<&str> = out
        .iter()
        .filter_map(|s| match s {
            Stmt::Let(n, _, _, _) | Stmt::Const(n, _, _, _) => Some(n.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(names, vec!["N", "big"], "`const` を見て分岐し、`const` 自体は AST に残る");
}

/// ⚠ 初期化子が実行時の値に依存する `const` は展開時に評価できない。
/// その `const` が展開時に使えないだけで**プログラムとしては正しい**ので、
/// 展開を止めず、読まれたときに 3-0 の診断を出す。
#[test]
fn a_const_that_needs_run_time_values_is_not_available_while_expanding() {
    let err = expand(concat!(
        "fn at_run_time() -> int:\n",
        "    return 7\n",
        "\n",
        "const LATE = at_run_time()\n",
        "\n",
        "exprconst !fn pick() -> None:\n",
        "    if LATE > 1:\n",
        "        quote code:\n",
        "            let big = 1\n",
        "    quote code:\n",
        "\n",
        "pick()\n",
    ))
    .expect_err("読めないこと");
    assert!(err.contains("is declared at run time"), "実際のエラー: {err}");
}

/// `^名前` が**自分より前の宣言**からメタ情報を作ること（設計書 §1.5 / タスク 4-0）。
#[test]
fn caret_builds_meta_info_from_an_earlier_declaration() {
    let out = expand(concat!(
        "class Point:\n",
        "    mut x: int\n",
        "\n",
        "exprconst !fn describe(m) -> None:\n",
        "    quote code:\n",
        "        let <! m.name !> = 1\n",
        "\n",
        "describe(^Point)\n",
    ))
    .expect("expand");
    assert!(
        out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "Point")),
        "`.name` が射影されていない: {:?}",
        out.iter().map(crate::stmt_walk::stmt_kind_of).collect::<Vec<_>>()
    );
}

/// クラスの射影（参考B #2 #4 #5・タスク 4-1）。
/// ⚠⚠ フィールド名は `decl_names` では取れない（あちらはスコープの名前を答える
/// モジュールで、クラスのフィールドは意図的に報告しない）。混ぜると `.name` が
/// **空文字列になる**（実測）。⇒ `MetaValue::name_of` を使う。
#[test]
fn class_projections_read_the_declaration() {
    let out = expand(concat!(
        "class Point:\n",
        "    mut x: int\n",
        "    let label: str\n",
        "\n",
        "    fn greet(self) -> str:\n",
        "        return \"hi\"\n",
        "\n",
        "exprconst !fn report(m) -> None:\n",
        "    let first = m.fields[0].name\n",
        "    let ok = m.has_method(\"greet\")\n",
        "    if ok:\n",
        "        quote code:\n",
        "            let <! first !> = 1\n",
        "    quote code:\n",
        "\n",
        "report(^Point)\n",
    ))
    .expect("expand");
    assert!(
        out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "x")),
        "`.fields[0].name` と `.has_method` が効いていない"
    );
}

/// 関数の射影（参考B #1）。⚠ 仮引数の記録は name / type / mutable / has_default / variadic。
#[test]
fn function_projections_read_the_signature() {
    let out = expand(concat!(
        "fn greet(mut who: str, times: int = 2) -> str:\n",
        "    return who\n",
        "\n",
        "exprconst !fn report(m) -> None:\n",
        "    let n = m.params[0].name + \"_\" + m.return_type.name\n",
        "    quote code:\n",
        "        let <! n !> = 1\n",
        "\n",
        "report(^greet)\n",
    ))
    .expect("expand");
    assert!(
        out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "who_str")),
        "仮引数名と戻り値型が取れていない"
    );
}

/// ⚠⚠ **型注釈にしか現れない具体化も作る**（タスク 10-4）。`fn take(let b: Box[int])` の
/// `Box[int]` は、以前は作られず、型検査がテンプレートの宣言を型引数で置き換えて読んでいた。
#[test]
fn an_instantiation_written_only_in_an_annotation_is_made() {
    let out = expand(concat!(
        "class Box[T]:\n",
        "    mut v: T\n",
        "\n",
        "fn take(let b: Box[int]) -> int:\n",
        "    return b.v\n",
    ))
    .expect("expand");
    assert!(find_decl(&out, "Box[int]").is_some(), "注釈の具体化が作られていない");
}

/// ⚠ 注釈を集める走査は `import` の本体（モジュールの中身）へ降りない（タスク 10-4）。
/// 降りると、モジュールのテンプレートの宣言の中の `Box[V]`（型変数のまま）を具体化してしまった（実測）。
#[test]
fn annotations_inside_an_imported_template_are_not_instantiated() {
    let out = expand_with_module(
        concat!(
            "class Box[T]:\n",
            "    mut v: T\n",
            "\n",
            "class Pair[K, V]:\n",
            "    mut k: K\n",
            "    mut v: V\n",
            "    fn boxed(self) -> Box[V]:\n",
            "        return Box[V](self.v)\n",
        ),
        &[import_of(None)],
        "let p = m.Pair[str, int](\"k\", 1)\n",
    )
    .expect("expand");
    let body = body_of(&out, 0);
    assert!(find_decl(body, "Box[int]").is_some(), "具体化の中の Box[int] は作る");
    let leaked: Vec<&str> = body
        .iter()
        .filter_map(|s| match s {
            Stmt::ClassDef { name, .. } if name.contains("[V]") || name.contains("[K") => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert!(leaked.is_empty(), "型変数のままの具体化: {leaked:?}");
}

/// ⚠⚠ **型は型の値で返る**（D23・タスク 4-2・2026-09-27）。`.type` / 仮引数の `type` /
/// `.return_type` は `int` と等しく、合成（`list[t]` / `dict[k, v]`）も差し込みもそのまま書ける。
#[test]
fn type_projections_return_type_values_that_compose_and_splice() {
    let out = expand(concat!(
        "class Point:\n",
        "    mut x: int\n",
        "    mut names: dict[str, int]\n",
        "\n",
        "exprconst !fn declare(m) -> None:\n",
        "    let t = m.fields[0].type\n",
        "    if t != int:\n",
        "        compile_error(\"not a type value\")\n",
        "    if dict[str, t] != m.fields[1].type:\n",
        "        compile_error(\"a composed type differs from the same annotation\")\n",
        "    quote code:\n",
        "        let xs: <! list[t] !> = []\n",
        "        let d: <! dict[str, t] !> = {}\n",
        "        let <! t.name + \"_named\" !> = 1\n",
        "\n",
        "declare(^Point)\n",
    ))
    .expect("expand");
    let ann = |name: &str| {
        out.iter().find_map(|s| match s {
            Stmt::Let(n, t, _, _) if n == name => t.clone(),
            _ => None,
        })
    };
    assert_eq!(ann("xs").as_deref(), Some("list[int]"));
    // ⚠ 綴りは型注釈と同じ（パーサの正規の綴り・`canonical_type`）。
    assert_eq!(ann("d").as_deref(), Some("dict[str,int]"));
    assert!(out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "int_named")));
}

/// ⚠ 型引数は型に限る。型でない値で合成しようとしたら展開時のエラー（壊れた型を黙って作らない）。
#[test]
fn composing_a_type_with_a_non_type_is_an_error() {
    let err = expand(concat!(
        "exprconst !fn bad() -> None:\n",
        "    let t = list[3]\n",
        "    quote code:\n",
        "        let xs: <! t !> = []\n",
        "\n",
        "bad()\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("the type arguments of `list[...]` must be types"), "{err}");
}

/// ⚠⚠ 種別と噛み合わない射影は**エラー**（タスク 4-1）。空のリストを返すと
/// 「フィールドが 0 個」と読めてしまい、取り違えが通ってしまう。
#[test]
fn a_projection_that_does_not_fit_the_kind_is_an_error() {
    let err = expand(concat!(
        "fn greet() -> str:\n",
        "    return \"hi\"\n",
        "\n",
        "exprconst !fn wrong(m) -> None:\n",
        "    let f = m.fields\n",
        "    quote code:\n",
        "\n",
        "wrong(^greet)\n",
    ))
    .expect_err("弾かれること");
    // ⚠ **どの射影か**まで言う（タスク 3-9）。以前は「this projection」とだけ出て、
    //   メタ関数の中に射影が幾つもあると、どれが間違いか分からなかった。
    assert!(
        err.contains("`.fields` needs a class or trait, but 'greet' is a meta_function"),
        "実際のエラー: {err}"
    );
}

/// ⚠ 展開は前方のみ（§1.7）。**後ろの宣言には `^` を当てられない**。
/// ⚠ 「まだ宣言されていない」と「メタ情報を取れない種類」を言い分ける。
#[test]
fn caret_on_a_later_declaration_says_it_is_not_visible_yet() {
    let err = expand(concat!(
        "exprconst !fn d(m) -> None:\n",
        "    quote code:\n",
        "\n",
        "d(^Later)\n",
        "\n",
        "class Later:\n",
        "    mut a: int\n",
    ))
    .expect_err("見えないこと");
    assert!(
        err.contains("refers to nothing declared before this point"),
        "実際のエラー: {err}"
    );
}

/// ⚠ 綴り間違いの射影は**黙って `None` を返さない**。通してしまうと気づかれない。
#[test]
fn an_unknown_projection_is_an_error() {
    let err = expand(concat!(
        "class C:\n",
        "    mut a: int\n",
        "\n",
        "exprconst !fn d(m) -> None:\n",
        "    let x = m.typo\n",
        "    quote code:\n",
        "\n",
        "d(^C)\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("has no projection"), "実際のエラー: {err}");
}

/// 装飾子の第一引数は**メタ情報**（タスク 4-0）。`parse_ar` の `Namespace` 木ではない。
#[test]
fn a_decorator_receives_meta_information() {
    let out = expand(concat!(
        "exprconst !fn rename(m) -> None:\n",
        "    quote code:\n",
        "        let <! m.kind !> = 1\n",
        "\n",
        "!rename\n",
        "class Widget:\n",
        "    mut w: int\n",
    ))
    .expect("expand");
    assert!(
        out.iter().any(|s| matches!(s, Stmt::Let(n, _, _, _) if n == "meta_class")),
        "装飾子が受け取ったのはメタ情報ではない"
    );
}

/// ⚠⚠ 実行時の値を読もうとしたら**そう言う**（設計書 §1.8 / タスク 3-0）。
/// 素の `NameError` のままだと「定義したのに無いと言われた」と読めてしまう。
#[test]
fn reading_a_run_time_value_says_so() {
    let err = expand(concat!(
        "let runtime_v = 5\n",
        "\n",
        "exprconst !fn choose() -> None:\n",
        "    if runtime_v > 3:\n",
        "        quote code:\n",
        "            print(1)\n",
        "    quote code:\n",
        "\n",
        "choose()\n",
    ))
    .expect_err("弾かれること");
    assert!(
        err.contains("is declared at run time"),
        "実際のエラー: {err}"
    );
}

/// ⚠ 実行時の宣言**ではない**名前は言い直さない（元の `NameError` をそのまま出す）。
/// 誤検知で正しい診断を隠さないこと。
#[test]
fn an_unknown_name_keeps_its_original_error() {
    let err = expand(concat!(
        "exprconst !fn choose() -> None:\n",
        "    if never_declared > 3:\n",
        "        quote code:\n",
        "            print(1)\n",
        "    quote code:\n",
        "\n",
        "choose()\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("NameError"), "実際のエラー: {err}");
    assert!(!err.contains("is declared at run time"), "実際のエラー: {err}");
}

/// ⚠⚠ メタ関数が無限再帰したときの診断が**読める形で外へ出る**こと（タスク 2-6）。
/// インタプリタは例外を**番兵文字列**で返すので、そのまま出すと
/// `MetaError: while expanding 'go':  __raise__` という何も分からない診断になる（実測）。
/// ⚠ **大きめのスタックを持つスレッドで走らせる。** インタプリタの再帰上限は 1000 段で、
/// debug ビルドの 1 フレームは release より厚い。既定のテストスレッド（2 MiB）だと
/// **上限が発火する前に Rust 側のスタックが溢れる**（実測: STATUS_STACK_OVERFLOW）。
/// ⚠ これは 2-6 が持ち込んだ性質ではなく、debug ビルドのインタプリタ全体の性質。
#[test]
fn a_recursive_metafn_reports_a_readable_error() {
    let handle = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(|| {
            expand(concat!(
                "exprconst fn rec(n: int) -> Code:\n",
                "    return rec(n + 1)\n",
                "\n",
                "exprconst !fn go() -> None:\n",
                "    quote rec(0)\n",
                "\n",
                "go()\n",
            ))
            // ⚠ `Vec<Stmt>` は `Rc` を含むのでスレッドを跨げない。見たいのはエラー文字列だけ。
            .map(|_| ())
        })
        .expect("spawn");
    let err = handle.join().expect("join").expect_err("止まること");
    assert!(err.contains("RecursionError"), "実際のエラー: {err}");
    assert!(!err.contains("__raise__"), "番兵がそのまま漏れている: {err}");
}

/// ⚠ 自分自身を置き続けるメタ関数は止まらない。⇒ 歩数上限で切る（本番の診断は 2-6）。
#[test]
fn a_self_placing_metafn_is_stopped_by_the_step_budget() {
    let err = expand(
        "exprconst !fn loop_forever() -> None:\n    quote code:\n        loop_forever()\n\nloop_forever()\n",
    )
    .expect_err("止まること");
    assert!(err.contains("did not finish within"), "実際のエラー: {err}");
}

/// `!装飾子` が対象の宣言を置き換える（設計書 §1.6）。
#[test]
fn a_decorator_replaces_its_target() {
    let out = expand(
        "exprconst !fn swap(target) -> None:\n    quote code:\n        let swapped = 1\n\n!swap\nlet original = 0\n",
    )
    .expect("expand");
    assert_eq!(out.len(), 1);
    assert!(matches!(&out[0], Stmt::Let(name, _, _, _) if name == "swapped"));
}

/// ⚠ 自分より**前**に宣言されたメタ関数しか見えない（§1.7 の逐次展開）。
/// ⚠⚠ 後ろにあるものを呼んだら**展開時のエラー**（前方参照のみ・2026-09-25 確定・タスク 2-11）。
/// 以前は展開されずに残り、実行時の `NameError` になっていた。
#[test]
fn a_metafn_declared_later_is_not_visible() {
    let err = expand(
        "later()\nexprconst !fn later() -> None:\n    quote code:\n        let x = 1\n",
    )
    .expect_err("弾かれること");
    assert!(err.contains("is called before it is declared"), "実際のエラー: {err}");
}

/// ⚠⚠ 置いたコードの node-id は**本体と衝突してはならない**（設計書 §0.3 / タスク 2-1）。
/// 衝突すると型検査の注釈が**別のノードのもの**になる（per-module 採番で FFI 境界検査の
/// 誤検知が実際に再現した）。⇒ 展開器は本体と同じカウンタから採番する。
#[test]
fn placed_nodes_do_not_reuse_node_ids() {
    let src = concat!(
        "exprconst !fn place_it() -> None:\n",
        "    quote code:\n",
        "        let placed = other\n",
        "\n",
        "let other = 1\n",
        "let a = other\n",
        "let b = other\n",
        "let c = other\n",
        "place_it()\n",
    );
    let (stmts, counter, traits) = parse(src).expect("parse");
    // 本体をパースし終えた時点の採番位置。置いたコードはこれより**後ろ**から採番される。
    let before = counter.get();
    assert!(before > 0, "本体が node-id を採番していること");
    let out = expand_program(stmts, std::rc::Rc::clone(&counter), traits).expect("expand");

    let mut ids: Vec<u32> = Vec::new();
    collect_node_ids(&out, &mut ids);
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), ids.len(), "node-id が重複している: {ids:?}");
    assert!(!ids.contains(&0), "未採番（0）が混ざっている: {ids:?}");
    // ⚠⚠ **これが本命の検査**。カウンタを共有していなければ置いたコードは 1 から
    //   採番され、`before` を超える id は 1 つも出ない（＝ここで落ちる）。
    assert!(
        ids.iter().any(|id| *id > before),
        "置いたコードが本体と同じカウンタから採番されていない (before={before}, ids={ids:?})"
    );
}

/// テスト用: 文の列に現れる `Expr::Ident` の node-id を集める。
fn collect_node_ids(stmts: &[Stmt], out: &mut Vec<u32>) {
    for st in stmts {
        crate::stmt_walk::each_subpart(st, &mut |part| {
            if let crate::stmt_walk::StmtPart::Expr(e) = part {
                collect_expr_ids(e, out);
            }
        });

    }
}

fn collect_expr_ids(e: &Expr, out: &mut Vec<u32>) {
    if let Expr::Ident { node_id, .. } = e {
        out.push(*node_id);
    }
    crate::expr_walk::each_subpart(e, &mut |sub| {
        if let crate::expr_walk::SubPart::Plain(x) | crate::expr_walk::SubPart::Control(x) = sub
        {
            collect_expr_ids(x, out);
        }
    });
}

/// ⚠⚠ **スプライスで差し込んだトークンと、組み直した `Indent`/`Newline` は**
/// **元の位置を持たない**（値やブロック構造には位置が無い）。⇒ 行の位置を代わりに使う
/// （タスク 2-3）。位置不明のまま出すと「どこで間違えたのか分からない」診断になる。
///
/// ⚠ 地の文のトークンは**もともと自分の `Span` を持っている**ので、そちらを見る検査は
/// 2-3 の有無に関わらず通ってしまう。⇒ ここでは**差し込んだトークン**を直接見る。
#[test]
fn spliced_tokens_carry_the_line_position() {
    let src = concat!(
        "exprconst fn f(n) -> Code:\n",      // 1 行目
        "    let a = code:\n",               // 2 行目
        "        let <! n !> = 1\n",         // 3 行目 ← ここを指してほしい
        "    return a\n",
    );
    let (stmts, _, _) = parse(src).expect("parse");
    let Stmt::MetaFnDef { body, .. } = &stmts[0] else { panic!("MetaFnDef を期待") };
    let Stmt::Let(_, _, Expr::CodeBlock(lines), _) = &body[0] else { panic!("CodeBlock を期待") };
    assert_eq!(lines[0].span.line, 3, "行の位置が記録されていること");

    let filled = fill_splices(lines, &[Value::Str("chosen".into())]).expect("fill");
    let spliced = filled[0]
        .pieces
        .iter()
        .filter_map(|p| match p {
            CodePiece::Token(t) => Some(t),
            CodePiece::Splice(_) => None,
        })
        .find(|t| matches!(&t.token, crate::token::Token::Ident(n) if n == "chosen"))
        .expect("差し込んだ識別子があること");
    assert_eq!(spliced.span.line, 3, "差し込んだトークンが行の位置を持つこと");
}

/// 置いたコードのノードが元の位置を保つこと（地の文のトークン由来）。
#[test]
fn placed_nodes_point_back_at_the_code_block_line() {
    let src = concat!(
        "exprconst !fn place_it() -> None:\n",   // 1 行目
        "    quote code:\n",                     // 2 行目
        "        missing_name()\n",              // 3 行目 ← ここを指してほしい
        "\n",
        "place_it()\n",                          // 5 行目
    );
    let out = expand(src).expect("expand");
    assert_eq!(out.len(), 1);
    let Stmt::Expr(Expr::Call { span, .. }, ..) = &out[0] else { panic!("Call を期待") };
    assert_eq!(span.line, 3, "`code:` の中身が書かれていた行を指すこと");
}

/// クラス本体のメンバー装飾子もその場で展開される。
/// ⚠ ここを歩かないと、クラスのメンバーに付けた装飾子が**黙って無視される**。
#[test]
fn decorators_inside_a_class_body_are_expanded() {
    let out = expand(
        "exprconst !fn tag(target) -> None:\n    quote code:\n        mut tagged: int\n\nclass C:\n    !tag\n    mut original: int\n",
    )
    .expect("expand");
    let Stmt::ClassDef { body, .. } = &out[0] else { panic!("ClassDef を期待") };
    let fields: Vec<&str> = body
        .iter()
        .filter_map(|s| match s {
            Stmt::Field { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(fields, vec!["tagged"], "装飾された宣言が置き換わっていること");
}

/// ⚠⚠ クラス本体へ置けるのは**メンバー宣言だけ**（タスク 2-5）。
/// `pass` を素通しすると「装飾子が `pass` を置いてメンバーが**黙って消える**」形になる。
/// メンバーを消したいなら空の `Code` を `quote` する（§1.2 の B-2）。
#[test]
fn placing_pass_in_a_class_body_is_rejected() {
    let err = expand(concat!(
        "exprconst !fn passy(t) -> None:\n",
        "    quote code:\n",
        "        pass\n",
        "\n",
        "class C:\n",
        "    mut a: int\n",
        "    !passy\n",
        "    mut b: int\n",
    ))
    .expect_err("弾かれること");
    assert!(err.contains("cannot be placed in a class or trait body"), "実際のエラー: {err}");
}

/// 空の `Code` を置けばメンバーは**意図して消える**（上の `pass` との対）。
#[test]
fn quoting_an_empty_code_removes_the_decorated_member() {
    let out = expand(concat!(
        "exprconst !fn drop_it(t) -> None:\n",
        "    let empty = code:\n",
        "    quote empty\n",
        "\n",
        "class C:\n",
        "    mut a: int\n",
        "    !drop_it\n",
        "    mut b: int\n",
    ))
    .expect("expand");
    let Stmt::ClassDef { body, .. } = &out[0] else { panic!("ClassDef を期待") };
    let fields: Vec<&str> = body
        .iter()
        .filter_map(|s| match s {
            Stmt::Field { name, .. } => Some(name.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(fields, vec!["a"], "装飾されたメンバーだけが消えること");
}

/// ⚠⚠ **自動 `__init__` は展開で増えたフィールドを見ていなければならない**（タスク 2-4）。
/// パース時に生成していた頃は、装飾子が足したフィールドが引数に入らず
/// 「そのフィールドを渡せないクラス」ができていた（実測）。
#[test]
fn the_auto_init_sees_fields_added_by_a_decorator() {
    let out = expand(concat!(
        "exprconst !fn add_counter(target) -> None:\n",
        "    quote code:\n",
        "        mut hits: int\n",
        "\n",
        "class Page:\n",
        "    mut title: str\n",
        "    !add_counter\n",
        "    mut placeholder: int\n",
    ))
    .expect("expand");
    let Stmt::ClassDef { body, .. } = &out[0] else { panic!("ClassDef を期待") };
    let init = body
        .iter()
        .find_map(|s| match s {
            Stmt::FnDef { name, params, .. } if name == "__init__" => Some(params),
            _ => None,
        })
        .expect("自動 `__init__` が生成されていること");
    let names: Vec<&str> = init.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["self", "title", "hits"],
        "装飾子が足した `hits` が引数に入り、置き換えられた `placeholder` は消えていること"
    );
}

/// 組み込みの `!checked` を付けられない宣言は、理由を言う（dependent_types_plan.md の D-14）。
#[test]
fn checked_says_why_it_cannot_be_applied() {
    let cases = [
        ("!checked\nfn f(let n: int) -> int:\n    return n\n", "`f` has no condition to check"),
        ("!checked\ngen f(let n: int) -> int:\n    yield n\n", "only a function (`fn`)"),
        ("!checked\nclass C:\n    let n: int\n", "only a function (`fn`)"),
        ("!checked\nlet x: int = 1\n", "only a function (`fn`)"),
        ("!checked\nfn f(let n: int, let ...: int) {n > 0} -> int:\n    return n\n", "the `...` parameter of `f`"),
        ("!checked\nfn f(let xs: Option[list[int]<|2|>]) -> int:\n    return 1\n", "cannot be checked at run time"),
        ("!checked\nfn f(let c: C<|3|>) -> int:\n    return 1\nclass C<|N: int|>:\n    let xs: list[int]<|N|>\n", "the class `C` must be declared before `f`"),
        ("!checked\nfn f(let n: Intersection[int, Pos]) -> int:\n    return n\nfn is_pos(let n: int) -> bool:\n    return n > 0\ntag Pos by is_pos\n", "the tag `Pos` must be declared before `f`"),
        ("class C<|N: int|>:\n    let xs: list[int]<|N|>\n    !checked\n    fn __init__(mut self, let n: int) {n == 0} -> None:\n        self.N = n\n        self.xs = []\n", "a constructor"),
        ("trait T:\n    !checked\n    static fn f(let n: int) {n > 0} -> int:\n        return n\n", "`T.f` does not take `self`"),
        ("!checked\n!checked\nfn f(let n: int) {n > 0} -> int:\n    return n\n", "produced 2 statements"),
    ];
    for (src, why) in cases {
        let e = expand(src).err().unwrap_or_else(|| panic!("エラーになるはず: {src}"));
        assert!(e.contains(why), "{src}\n{e}");
    }
}

/// `!checked` は元の宣言の後に `<名前>_checked` を置く。前提条件は本体に移る。
#[test]
fn checked_adds_a_function_after_the_original() {
    let out = expand("!checked\nfn f(let n: int, let k: int = 2) {n > 0 and k > n} -> int:\n    return n\n").expect("expand");
    let [Stmt::FnDef { name: a, .. }, Stmt::FnDef { name: b, params, body, dep, .. }] = &out[..] else {
        panic!("関数 2 つを期待");
    };
    assert_eq!((a.as_str(), b.as_str()), ("f", "f_checked"));
    assert!(dep.is_none(), "確かめる版は呼ぶ側に何も求めない");
    assert!(params[1].default.is_some(), "既定値を写す");
    assert_eq!(body.len(), 3, "条件 2 つと `return`");
}

/// 印は `<| |>` の中の名前だけに付く（型の名前・`.` の後・別の名前の一部・文字列の中には付かない・metafn_env_plan.md 4-2）。
#[test]
fn only_names_inside_value_templates_are_marked() {
    let marked = crate::dep_syntax::mark_bound("dict[N,list[N]<|N + KN * c.N + self.N + size(N, \"N\")|>]", &["N"]);
    assert_eq!(marked.replace(crate::dep_syntax::BOUND, "'"), "dict[N,list[N]<|N' + KN * c.N + self.N + size(N', \"N\")|>]");
    assert_eq!(crate::dep_syntax::without_bound(&marked), "dict[N,list[N]<|N + KN * c.N + self.N + size(N, \"N\")|>]");
}
