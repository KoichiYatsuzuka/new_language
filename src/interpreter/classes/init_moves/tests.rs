use super::*;
use crate::ast::Stmt;
use crate::interpreter::tests::run_interp;

/// 仮引数 `params`（`self` を除く）と本体 `body` の `__init__` を持つクラス `C`（フィールドは `v` / `next` / `w`）の、その `__init__` を調べた結果。
fn moves_of(params: &str, body: &str) -> InitMoves {
    let body: String = body.lines().map(|l| format!("        {l}\n")).collect();
    let src = format!(
        "fn note() -> int:\n    return 1\n\nclass C:\n    mut v: int = 0\n    mut next: Option[C] = None\n    mut w: Any = None\n    \
         fn __init__(mut self, {params}) -> None:\n{body}"
    );
    let interp = run_interp(&src);
    match interp.get_val("C") {
        Some(Value::Class(c)) => {
            let found = c.rc().slots().init_moves.last().expect("an analysed __init__").clone();
            // 単独で動くプログラムの写しに置く形（open_bugs.md の #165）も、同じ結果になる
            let class = c.rc();
            let init = class.methods["__init__"].last().expect("an __init__");
            let plain = |f: &str| class.field_index.contains_key(f) && !class.static_vars.contains_key(f);
            let short = crate::init_moves::outline(&init.params, &init.body);
            let again = |body: &[Stmt]| InitMoves::of_inits(&[(&init.params[..], body)], &plain);
            assert_eq!(again(&short), again(&init.body), "{short:?}");
            assert!(crate::ast::synthesized_init(&init.params, &short).is_none());
            found
        }
        other => panic!("C is a class: {other:?}"),
    }
}

const PARAMS: &str = "let v: int, let next: Option[C]";

fn moves(params: u32, quiet: bool) -> InitMoves {
    InitMoves { arity: 2, params, quiet, reads: Vec::new(), closed: true }
}

#[test]
fn a_parameter_stored_once_is_moved() {
    assert_eq!(moves_of(PARAMS, "self.v = v\nself.next = next"), moves(0b11, true));
    // 式の中で使う仮引数は対象でない
    assert_eq!(moves_of(PARAMS, "self.v = v * 2\nself.next = next"), moves(0b10, true));
    // 条件と `raise` は、残るインスタンスが作られるときに利用者のコードを走らせない
    let checked = "if v < 0:\n    raise ValueError(\"negative\")\nself.v = v\nself.next = next";
    assert_eq!(moves_of(PARAMS, checked), moves(0b10, true));
}

#[test]
fn a_parameter_that_can_be_reached_after_the_store_is_not_moved() {
    // 2 回使う
    assert_eq!(moves_of(PARAMS, "self.v = v\nself.next = next\nself.w = next"), moves(0b01, true));
    // 枝の中の格納（最上位の文でない）
    assert_eq!(moves_of(PARAMS, "self.v = v\nif v > 0:\n    self.next = next"), moves(0, true));
    // `self` を読む: 格納した値にフィールドから届く
    assert_eq!(moves_of(PARAMS, "self.v = v\nself.next = next\nself.w = self.next"), InitMoves { closed: false, ..moves(0, false) });
    // 入れ子の関数が取り込む
    let captured = "fn f() -> bool:\n    return next is None\nself.v = v\nself.next = next\nself.w = f";
    assert_eq!(moves_of(PARAMS, captured).params, 0b01);
}

#[test]
fn a_body_that_may_run_other_code_is_not_quiet() {
    assert_eq!(moves_of(PARAMS, "self.v = v + note()\nself.next = next"), moves(0b10, false));
    // 型の分からない値の演算は、利用者の演算子を呼びうる
    assert_eq!(moves_of("let w: Any, let next: Option[C]", "self.w = [w]\nself.next = next"), moves(0b10, true));
    assert_eq!(moves_of(PARAMS, "self.v = v\nself.next = next\nnote()"), moves(0b11, false));
    // `try` の中の失敗は、インスタンスが残りうる
    let caught = "try:\n    raise ValueError(\"x\")\nexcept ValueError:\n    self.v = v\nself.next = next";
    assert_eq!(moves_of(PARAMS, caught), moves(0b10, false));
}

/// `let` の仮引数は、値を残さない読み方なら何回使ってもよい。読んだフィールドの値が数・文字列かは、呼ぶときに見る。
#[test]
fn a_parameter_that_is_only_looked_at_is_moved() {
    assert_eq!(moves_of(PARAMS, "self.v = v\nself.next = next\nif next is None:\n    self.v = 0"), moves(0b11, true));
    let read = moves_of(PARAMS, "self.v = next.v + v\nself.next = next");
    assert_eq!(read, InitMoves { reads: vec![(1, "v".to_string())], ..moves(0b10, true) });
    // `mut` の仮引数は、フィールドへの代入かもしれない
    assert_eq!(moves_of("let v: int, mut next: Option[C]", "self.v = next.v\nself.next = next"), moves(0, false));
    // メソッドは利用者のコード（フィールドとして読めないので、呼ぶときに外れる）
    assert_eq!(moves_of(PARAMS, "self.v = next.size()\nself.next = next").reads, vec![(1, "size".to_string())]);
    // 入れ子の関数の中で読む: 値を取り込む
    let captured = "fn f() -> bool:\n    return next is None\nself.v = v\nself.next = next";
    assert_eq!(moves_of(PARAMS, captured).params, 0b01);
}

/// 引数の数だけで決まらない多重定義は、どれを呼ぶかが呼ぶまで決まらない。
#[test]
fn overloads_are_not_moved() {
    let src = "class C:\n    mut next: Any\n    fn __init__(mut self, let next: Option[C]) -> None:\n        self.next = next\n    \
               fn __init__(mut self, let v: int) -> None:\n        self.next = None\n";
    let interp = run_interp(src);
    let Some(Value::Class(c)) = interp.get_val("C") else { panic!("C is a class") };
    assert_eq!(c.rc().slots().init_moves, []);
    // 合成した `__init__`（仮引数 2 つ）も候補に残るクラス
    let src = "class C:\n    mut next: Any\n    mut last: bool\n    fn __init__(mut self, let next: Any) -> None:\n        self.next = next\n        \
               self.last = next is None\n";
    let interp = run_interp(src);
    let Some(Value::Class(c)) = interp.get_val("C") else { panic!("C is a class") };
    let mut found: Vec<(usize, u32)> = c.rc().slots().init_moves.iter().map(|m| (m.arity, m.params)).collect();
    found.sort();
    assert_eq!(found, [(1, 0b1), (2, 0b11)]);
}
