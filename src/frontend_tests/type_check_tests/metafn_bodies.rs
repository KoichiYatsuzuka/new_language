//! メタ関数の本体の型検査（metafn_env_plan.md 2-2）。利用者の書き方のテストは `gate/lang/metafn/metafn_body*.ar`。

use super::*;

#[test]
fn a_body_is_checked_without_a_call() {
    let bad = "meta f(m: meta_class) -> None:\n    let x: int = \"a\"\n    quote m.code()\n";
    assert_eq!(body_kinds(bad), ["VarTypeMismatch"]);
}

#[test]
fn a_later_metafunction_and_a_const_are_visible() {
    let src = concat!(
        "const LIMIT = 3\n",
        "meta f(m: meta_class) -> None:\n",
        "    if len(m.fields) > LIMIT:\n",
        "        compile_error(\"too many\")\n",
        "    quote later(m)\n",
        "pre later(m: meta_class) -> Code:\n",
        "    return m.code()\n",
    );
    assert!(body_kinds(src).is_empty());
}

#[test]
fn a_runtime_name_has_its_own_error_and_a_local_hides_it() {
    let read = "let n = 1\nmeta f() -> None:\n    print(n)\n    quote code:\n";
    assert_eq!(body_kinds(read), ["RuntimeNameInMetafunction"]);
    let local = "let n = 1\nmeta f(n: int) -> None:\n    print(n)\n    quote code:\n";
    assert!(body_kinds(local).is_empty());
}

#[test]
fn quote_takes_only_code_and_a_splice_only_what_becomes_tokens() {
    let quoted = |v: &str| body_kinds(&format!("meta f(m: meta_function, x: Any) -> None:\n    quote {v}\n"));
    assert_eq!(quoted("5"), ["QuoteNotCode"]);
    assert_eq!(quoted("m"), ["QuoteNotCode"]);
    assert_eq!(quoted("x"), ["QuoteNotCode"]);
    assert!(quoted("m.code()").is_empty());
    let spliced = |v: &str| body_kinds(&format!("meta f(m: meta_function, x: Any) -> None:\n    quote code:\n        let a = <! {v} !>\n"));
    for bad in ["[1]", "None", "m", "m.params", "m.params[0]", "(1, 2)", "len"] {
        assert_eq!(spliced(bad), ["NotSpliceable"], "{bad}");
    }
    // `.type` は `Option[type]`: 差し込める型を含めば通す
    for ok in ["m.name", "1", "-1.5", "True", "int", "list[int]", "m.params[0].type", "m.return_type", "m.code()", "x"] {
        assert!(spliced(ok).is_empty(), "{ok}");
    }
}

#[test]
fn a_parameter_needs_its_type_and_a_result_does_not() {
    assert_eq!(body_kinds("meta f(a, b: int) -> None:\n    quote code:\n"), ["MissingParamTypeAnn"]);
    assert_eq!(body_kinds("pre f(a: int, b):\n    return a\n"), ["MissingParamTypeAnn"]);
    assert!(body_kinds("pre f(a: int):\n    return a\n").is_empty());
}

#[test]
fn a_union_of_kinds_is_narrowed_by_its_kind() {
    let body = |b: &str| body_kinds(&format!("meta f(m: Union[meta_class, meta_function]) -> None:\n{b}    quote m.code()\n"));
    assert!(body("    print(m.name, m.kind)\n").is_empty());
    assert_eq!(body("    print(m.fields)\n"), ["MetaMemberNotInAll"]);
    assert!(body("    if m.kind == \"meta_class\":\n        print(m.fields)\n    else:\n        print(m.params)\n").is_empty());
    assert!(body("    if m.kind != \"meta_class\":\n        compile_error(\"a class\")\n    print(m.fields)\n").is_empty());
    assert_eq!(body("    if m.kind == \"meta_class\":\n        print(m.params)\n"), ["NoSuchMember"]);
}

#[test]
fn splices_and_the_kind_of_a_reflect_target_are_checked() {
    let src = concat!(
        "class A:\n",
        "    let x: int\n",
        "meta f() -> None:\n",
        "    let info = reflect(A)\n",
        "    print(info.params)\n",
        "    quote code:\n",
        "        let a = <! missing !>\n",
    );
    assert_eq!(body_kinds(src), ["NoSuchMember", "UndefinedName"]);
}
