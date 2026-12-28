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
