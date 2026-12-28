//! メタ関数の本体の型検査（metafn_env_plan.md 2-2）。利用者の書き方のテストは `gate/lang/metafn/metafn_body*.ar`。

use super::*;

#[test]
fn a_body_is_checked_without_a_call() {
    let bad = "exprconst !fn f(m: meta_class) -> None:\n    let x: int = \"a\"\n    quote m.code()\n";
    assert_eq!(body_kinds(bad), ["VarTypeMismatch"]);
}

#[test]
fn a_later_metafunction_and_a_const_are_visible() {
    let src = concat!(
        "const LIMIT = 3\n",
        "exprconst !fn f(m: meta_class) -> None:\n",
        "    if len(m.fields) > LIMIT:\n",
        "        compile_error(\"too many\")\n",
        "    quote later(m)\n",
        "exprconst fn later(m: meta_class) -> Code:\n",
        "    return m.code()\n",
    );
    assert!(body_kinds(src).is_empty());
}

#[test]
fn a_runtime_name_has_its_own_error_and_a_local_hides_it() {
    let read = "let n = 1\nexprconst !fn f() -> None:\n    print(n)\n    quote code:\n";
    assert_eq!(body_kinds(read), ["RuntimeNameInMetafunction"]);
    let local = "let n = 1\nexprconst !fn f(n: int) -> None:\n    print(n)\n    quote code:\n";
    assert!(body_kinds(local).is_empty());
}

#[test]
fn quote_takes_only_code_and_a_splice_only_what_becomes_tokens() {
    let quoted = |v: &str| body_kinds(&format!("exprconst !fn f(m: meta_function, x) -> None:\n    quote {v}\n"));
    assert_eq!(quoted("5"), ["QuoteNotCode"]);
    assert_eq!(quoted("m"), ["QuoteNotCode"]);
    for ok in ["m.code()", "x", "x.code()"] {
        assert!(quoted(ok).is_empty(), "{ok}");
    }
    let spliced = |v: &str| body_kinds(&format!("exprconst !fn f(m: meta_function, x) -> None:\n    quote code:\n        let a = <! {v} !>\n"));
    for bad in ["[1]", "None", "m", "m.params", "m.params[0]", "(1, 2)", "len"] {
        assert_eq!(spliced(bad), ["NotSpliceable"], "{bad}");
    }
    // `.type` は `Option[type]`: 差し込める型を含めば通す
    for ok in ["m.name", "1", "-1.5", "True", "int", "list[int]", "m.params[0].type", "m.return_type", "m.code()", "x"] {
        assert!(spliced(ok).is_empty(), "{ok}");
    }
}

#[test]
fn quote_returns_code_from_the_function_around_it() {
    // 入れ子の関数の `quote` は、その関数から `Code` を返す
    let nested = |ret: &str| {
        body_kinds(&format!(
            "exprconst !fn f() -> None:\n    fn part() -> {ret}:\n        quote code:\n            pass\n    print(part())\n    quote code:\n"
        ))
    };
    assert!(nested("Code").is_empty());
    assert_eq!(nested("int"), ["ReturnTypeMismatch"]);
}

#[test]
fn splices_and_the_kind_of_a_caret_target_are_checked() {
    let src = concat!(
        "class A:\n",
        "    let x: int\n",
        "exprconst !fn f() -> None:\n",
        "    let info = ^A\n",
        "    print(info.params)\n",
        "    quote code:\n",
        "        let a = <! missing !>\n",
    );
    assert_eq!(body_kinds(src), ["NoSuchMember", "UndefinedName"]);
}
