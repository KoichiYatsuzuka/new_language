use super::*;
use crate::interpreter::tests::run_interp;

/// 仮引数 `params`（`self` を除く）と本体 `body` の `__init__` を持つクラス `C`（フィールドは `v` / `next` / `w`）を調べた結果。
fn moves_of(params: &str, body: &str) -> InitMoves {
    let body: String = body.lines().map(|l| format!("        {l}\n")).collect();
    let src = format!(
        "fn note() -> int:\n    return 1\n\nclass C:\n    mut v: int = 0\n    mut next: Option[C] = None\n    mut w: Any = None\n    \
         fn __init__(mut self, {params}) -> None:\n{body}"
    );
    let interp = run_interp(&src);
    match interp.get_val("C") {
        Some(Value::Class(c)) => c.rc().slots().init_moves,
        other => panic!("C is a class: {other:?}"),
    }
}

const PARAMS: &str = "let v: int, let next: Option[C]";

fn moves(params: u32, quiet: bool) -> InitMoves {
    InitMoves { params, quiet }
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
    assert_eq!(moves_of(PARAMS, "self.v = v\nself.next = next\nself.w = self.next"), InitMoves::default());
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

/// 多重定義は、どれを呼ぶかが呼ぶまで決まらない。
#[test]
fn overloads_are_not_moved() {
    let src = "class C:\n    mut next: Any\n    fn __init__(mut self, let next: Option[C]) -> None:\n        self.next = next\n    \
               fn __init__(mut self, let v: int) -> None:\n        self.next = None\n";
    let interp = run_interp(src);
    let Some(Value::Class(c)) = interp.get_val("C") else { panic!("C is a class") };
    assert_eq!(c.rc().slots().init_moves, InitMoves::default());
}
