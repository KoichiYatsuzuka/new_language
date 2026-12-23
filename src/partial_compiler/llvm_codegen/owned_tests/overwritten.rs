// llvm_codegen/owned_tests/overwritten.rs — `head = Node(i, head)` の `head` を、写さずに生成へ渡すフラグの単体テスト
// （open_bugs.md の #6・2026-12-23・`overwritten_args.rs`）。
//
// 生成のコールバックのフラグ `fresh`（bit i+1 = 引数 i は作りたて）と `built`（bit i = 引数 i は生成の結果）を IR から読み、`built` だけが
// 立つ引数を確かめる。立て忘れは遅くなるだけで結果に出ず、立てすぎは値の共有になるので、どちらもここで落とす。

use super::{functions, ir_of};

/// `body` を本体に持つ関数 `f` の IR で、生成の呼び出しごとの、写さずに渡すフラグ（bit i = 引数 i）。
fn marks(params: &str, body: &str) -> Vec<u32> {
    let class = "class Node:\n    let v: int\n    let next: Option[Node]\n\n";
    let body: String = body.lines().map(|l| format!("    {l}\n")).collect();
    let ir = ir_of(&format!("{class}fn f({params}) -> Option[Node]:\n{body}"), false);
    let fns = functions(&ir);
    // オブジェクトの仮引数を持つ関数の本体は `f_pre` に出て、`f_impl` はそれを呼ぶだけ
    let body_of = |n: &str| fns.iter().find(|(name, _)| name == n);
    let (_, lines) = body_of("f_pre").or_else(|| body_of("f_impl")).expect("f is compiled");
    // 呼び出しの型と、末尾の引数の中の `fresh`・`built` の位置（後ろから数える。`built` を受けない形は 0）
    let forms = [
        ("call i64 (ptr, ptr, i32, ptr, i32, i32, i32, i32)", 1, Some(0)), // construct_args_built
        ("call i64 (ptr, ptr, i32, ptr, i32, i32, i32)", 0, None),         // construct_args
        ("call i32 (i64, ptr, i32, i32, i32, i32, i32)", 2, Some(1)),      // init_slots
    ];
    let mut out = Vec::new();
    for l in lines {
        let Some((_, fresh, built)) = forms.iter().find(|(ty, ..)| l.contains(&format!("{ty} "))) else { continue };
        let tail: Vec<&str> = l.trim_end_matches(')').rsplit(", i32 ").collect();
        let flag = |at: usize| tail[at].parse::<u32>().expect("a constant flag");
        out.push(built.map_or(0, flag) & !(flag(*fresh) >> 1));
    }
    // 1 つの生成に速い経路と遅い経路の 2 つ（`finally` の本体は抜け方ごとに出るので、その倍数）
    assert!(!out.is_empty() && out.len() % 2 == 0, "the fast and the slow way of each construction: {out:?}");
    out.dedup();
    out
}

#[test]
fn a_variable_overwritten_by_the_statement_is_marked() {
    let build = "mut head: Option[Node] = None\nfor i in range(n):\n    head = Node(i, head)\nreturn head";
    assert_eq!(marks("n: int", build), [0b10]);
    // 変数の型が `Option` でなくクラスそのもの。gate/ffi/native_list_building.ar は、この形の時間を見ていない
    let concrete = "mut head = seed\nfor i in range(n):\n    head = Node(i, head)\nreturn head";
    assert_eq!(marks("n: int, let seed: Node", concrete), [0b10]);
}

#[test]
fn a_variable_that_stays_alive_is_not_marked() {
    // 別の変数へ代入する（`head` は文の後も使える）
    let other = "mut head: Option[Node] = None\nmut x: Option[Node] = None\nx = Node(1, head)\nhead = x\nreturn head";
    assert_eq!(marks("n: int", other), [0]);
    // 仮引数は、呼んだ側の変数のハンドルそのもの
    assert_eq!(marks("mut head: Option[Node]", "head = Node(1, head)\nreturn head"), [0]);
}

#[test]
fn a_variable_whose_handle_may_be_kept_is_not_marked() {
    // `finally` の本体は、`return head` の値を持ったまま走る
    let finally = "mut head: Option[Node] = None\ntry:\n    return head\nfinally:\n    head = Node(1, head)";
    assert_eq!(marks("n: int", finally), [0]);
    // `match` の対象
    let matched = "mut head: Option[Node] = None\nmatch head:\n    case None:\n        head = Node(1, head)\n    case _:\n        head = None\nreturn head";
    assert_eq!(marks("n: int", matched), [0]);
}
