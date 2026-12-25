// llvm_codegen/owned_tests/overwritten.rs — `head = Node(i, head)` の `head` を、写さずに生成へ渡すフラグの単体テスト
// （open_bugs.md の #6・2026-12-23・`overwritten_args.rs`）。
//
// 生成のコールバックのフラグ `fresh`（bit i+1 = 引数 i は作りたて）と `built`（bit i = 引数 i は生成の結果）を IR から読み、`built` だけが
// 立つ引数を確かめる。立て忘れは遅くなるだけで結果に出ず、立てすぎは値の共有になるので、どちらもここで落とす。
// 代入 `r.f = Node(i, r.f)` の `r.f` は引数の配列の種類 4 で渡す（open_bugs.md の #58・[`field_args`]）。

use super::{functions, ir_of};

/// `body` を本体に持つ関数 `f` の IR で、生成の呼び出しごとの、写さずに渡すフラグ（bit i = 引数 i）。
fn marks(params: &str, body: &str) -> Vec<u32> {
    let body: String = body.lines().map(|l| format!("    {l}\n")).collect();
    let lines = f_of(&format!("fn f({params}) -> Option[Node]:\n{body}"));
    let mut out: Vec<u32> = flags(&lines).into_iter().map(|(fresh, built)| built & !fresh).collect();
    // 1 つの生成に速い経路と遅い経路の 2 つ（`finally` の本体は抜け方ごとに出るので、その倍数）
    assert!(!out.is_empty() && out.len() % 2 == 0, "the fast and the slow way of each construction: {out:?}");
    out.dedup();
    out
}

const NODES: &str = "class Node:\n    let v: int\n    let next: Option[Node]\n\nclass Wrap:\n    mut inner: Any\n\nclass Box:\n    mut items: list[Any]\n\n\
                     class Hand:\n    mut inner: Any\n    fn __init__(mut self, let inner: Any) -> None:\n        self.inner = inner\n\n\
                     class Twice:\n    mut a: Any\n    mut b: Any\n    fn __init__(mut self, let v: Any) -> None:\n        self.a = v\n        self.b = v\n\n\
                     fn note() -> int:\n    return 1\n\n";

/// [`NODES`] に続けて `func` を書いたモジュールの、関数 `f` の IR。
fn f_of(func: &str) -> Vec<String> {
    let ir = ir_of(&format!("{NODES}{func}"), false);
    // オブジェクトの仮引数を持つ関数の本体は `f_pre` に出て、`f_impl` はそれを呼ぶだけ
    let mut fns = functions(&ir);
    let at = |n: &str| fns.iter().position(|(name, _)| name == n);
    let i = at("f_pre").or_else(|| at("f_impl")).expect("f is compiled");
    fns.swap_remove(i).1.into_iter().map(|l| l.to_string()).collect()
}

/// 生成の呼び出しごとのフラグ `(作りたて, 生成の結果)`（どちらも bit i = 引数 i）。
fn flags(lines: &[String]) -> Vec<(u32, u32)> {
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
        out.push((flag(*fresh) >> 1, built.map_or(0, flag)));
    }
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

/// 関数 `f`（仮引数 `params`・本体 `body`）の IR が、種類 4（書き換えるフィールドの今の値）で渡す引数の番号（速い経路と遅い経路の 2 つで 1 つ）。
fn field_args(params: &str, body: &str) -> Vec<u32> {
    let classes = "class Node:\n    mut v: int\n    mut next: Option[Node]\n\nclass Pair:\n    mut a: Option[Pair]\n    mut b: int\n\n\
                   class Line:\n    mut head: Option[Node]\n    mut other: Option[Node]\n    mut pair: Option[Pair]\n    mut n: int\n    \
                   fn bump(mut self) -> int:\n        self.n += 1\n        return self.n\n\nclass Holder:\n    mut line: Line\n\n";
    let body: String = body.lines().map(|l| format!("    {l}\n")).collect();
    let ir = ir_of(&format!("{classes}fn f({params}) -> None:\n{body}"), false);
    let fns = functions(&ir);
    let body_of = |n: &str| fns.iter().find(|(name, _)| name == n);
    let (_, lines) = body_of("f_pre").or_else(|| body_of("f_impl")).expect("f is compiled");
    // 種類のポインタ `getelementptr .., i32 0, i32 <引数の番号>, i32 0` へ 4 を書く
    let place = |reg: &str| {
        let def = lines.iter().find(|l| l.starts_with(&format!("{reg} = getelementptr"))).expect("the place of a kind");
        let at: Vec<&str> = def.rsplit(", i32 ").collect();
        assert_eq!(at[0], "0", "the kind comes first: {def}");
        at[1].parse::<u32>().expect("a constant index")
    };
    let mut out: Vec<u32> = lines.iter().filter_map(|l| l.strip_prefix("store i64 4, ptr ")).map(place).collect();
    assert!(out.len() % 2 == 0, "the fast and the slow way of each construction: {out:?}");
    out.dedup();
    out
}

#[test]
fn a_field_overwritten_by_the_statement_is_marked() {
    assert_eq!(field_args("mut s: Line, n: int", "s.head = Node(n, s.head)"), [1]);
    assert_eq!(field_args("mut h: Holder, n: int", "h.line.head = Node(n, h.line.head)"), [1]);
    assert_eq!(field_args("n: int", "mut s = Line(None, None, None, 0)\ns.head = Node(n, s.head)"), [1]);
    assert_eq!(field_args("mut s: Line, n: int", "s.pair = Pair(s.pair, n + 1)"), [0]);
    // 前の引数は、フィールドを読む前に評価する
    assert_eq!(field_args("mut s: Line", "s.head = Node(s.bump(), s.head)"), [1]);
}

#[test]
fn a_field_that_may_differ_at_the_construction_is_not_marked() {
    let none: [u32; 0] = [];
    // 別のフィールド・別のレシーバ
    assert_eq!(field_args("mut s: Line, n: int", "s.head = Node(n, s.other)"), none);
    assert_eq!(field_args("mut s: Line, mut t: Line, n: int", "s.head = Node(n, t.head)"), none);
    // 後ろの引数が利用者のコードを走らせる
    assert_eq!(field_args("mut s: Line", "s.pair = Pair(s.pair, s.bump())"), none);
    // 変数へ束縛してから渡す（変数も値を持つ）
    assert_eq!(field_args("mut s: Line, n: int", "mut h = s.head\ns.head = Node(n, h)"), none);
}

const NONE: [u32; 0] = [];

/// 本体 `body`（`x` は `Any` の変数、`h` は `Wrap` の仮引数）の (生成ごとの、フラグ `built` だけか両方が立つ引数, 辞書ごとの、スロットから取り出す
/// 値, 種類 4 の数)。
fn nested(body: &str) -> (Vec<(u32, u32)>, Vec<u32>, usize) {
    let body: String = body.lines().map(|l| format!("    {l}\n")).collect();
    let lines = f_of(&format!("fn f(mut h: Wrap, n: int) -> Any:\n    mut x: Any = 0\n{body}    return x\n"));
    let mut calls = flags(&lines);
    calls.dedup();
    let dict = |l: &String| l.contains("call i64 (ptr, ptr, i32, i32) ").then(|| l.trim_end_matches(')').rsplit(", i32 ").next()?.parse::<u32>().ok()).flatten();
    (calls, lines.iter().filter_map(dict).map(|w| w >> 8).collect(), lines.iter().filter(|l| l.starts_with("store i64 4, ptr ")).count())
}

#[test]
fn a_literal_that_holds_the_overwritten_value_is_marked() {
    // `[x]` は作りたてで、生成の結果と同じに扱う
    assert_eq!(nested("x = Box([x])"), (vec![(0b1, 0b1)], vec![], 0));
    assert_eq!(nested("x = Wrap({\"n\": n, \"k\": x})"), (vec![(0b1, 0b1)], vec![], 0));
    // 入れ子の生成。中の生成の引数は変数の値そのもの
    assert_eq!(nested("x = Wrap(Wrap(x))"), (vec![(0, 0b1), (0b1, 0b1)], vec![], 0));
    // 変数の値を持たないリテラル・別の変数へ入れる
    assert_eq!(nested("x = Wrap([n])").0, [(0b1, 0)]);
    assert_eq!(nested("mut y: Any = None\ny = Box([x])").0, [(0b1, 0)]);
}

#[test]
fn a_literal_that_may_share_another_value_is_not_marked() {
    // 2 回使う・ほかの要素が数や文字列と分からない（参照が 2 つの要素を、変数の値と取り違える）
    assert_eq!(nested("x = Box([x, x])").0, [(0b1, 0)]);
    assert_eq!(nested("x = Box([x, h])").0, [(0b1, 0)]);
    // `__init__` が引数を 2 回入れるクラスは、中の生成（1 つ目）へ知らせない
    assert_eq!(nested("x = Wrap(Twice([x]))").0[0], (0b1, 0));
}

#[test]
fn a_class_whose_init_only_stores_the_argument_is_marked() {
    // 手で書いた `__init__` でも、引数をフィールドへ入れるだけなら、合成した `__init__` と同じ（open_bugs.md の #105）
    assert_eq!(nested("x = Wrap(Hand([x]))").0, [(0b1, 0b1)]);
}

#[test]
fn a_field_inside_a_literal_is_taken_from_its_slot() {
    assert_eq!(nested("h.inner = [h.inner]").2, 1);
    assert_eq!(nested("h.inner = Box([h.inner])").2, 1);
    assert_eq!(nested("h.inner = {\"n\": n, \"k\": h.inner}").1, [0b10]);
    // ほかの部分がフィールドを書き換えうる
    assert_eq!(nested("h.inner = [h.inner, note()]").2, 0);
    assert_eq!(nested("h.inner = {\"n\": note(), \"k\": h.inner}").1, NONE);
}

#[test]
fn a_new_value_in_a_dict_is_taken_from_its_slot() {
    assert_eq!(nested("x = {\"a\": n, \"k\": [x], \"j\": [n]}").1, [0b110]);
    // 変数の値は、変数のスロットに残す
    assert_eq!(nested("x = {\"k\": x}").1, NONE);
}
