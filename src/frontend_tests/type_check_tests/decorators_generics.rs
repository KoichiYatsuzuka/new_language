// type_check_tests/decorators_generics.rs — デコレータとコレクションジェネリクスの型検査テスト。

use super::*;

    // --- Decorator static type checking ---

    /// decorator_fn_correct_signature_ok のテスト。
    #[test]
    fn decorator_fn_correct_signature_ok() {
        assert!(ok(concat!(
            "fn log(let f: function) -> function:\n",
            "    return f\n",
            "@log\n",
            "fn greet(let name: str) -> str:\n",
            "    return name\n",
        )));
    }

    /// decorator_fn_wrong_param_type_err のテスト。
    #[test]
    fn decorator_fn_wrong_param_type_err() {
        let errors = check(concat!(
            "fn bad_dec(let x: int) -> function:\n",
            "    return x\n",
            "@bad_dec\n",
            "fn my_func(let a: int) -> int:\n",
            "    return a\n",
        ));
        assert!(errors
            .iter()
            .any(|error| matches!(&error.kind, TypeErrorKind::Definition(DefinitionError::InvalidDecorator { .. }))));
    }

    /// decorator_fn_wrong_return_type_err のテスト。
    #[test]
    fn decorator_fn_wrong_return_type_err() {
        let errors = check(concat!(
            "fn bad_dec(let f: function) -> int:\n",
            "    return 0\n",
            "@bad_dec\n",
            "fn my_func(let a: int) -> int:\n",
            "    return a\n",
        ));
        assert!(errors
            .iter()
            .any(|error| matches!(&error.kind, TypeErrorKind::Definition(DefinitionError::InvalidDecorator { .. }))));
    }

    /// decorator_fn_no_params_err のテスト。
    #[test]
    fn decorator_fn_no_params_err() {
        let errors = check(concat!(
            "fn no_param_dec() -> function:\n",
            "    pass\n",
            "@no_param_dec\n",
            "fn my_func(let a: int) -> int:\n",
            "    return a\n",
        ));
        assert!(errors
            .iter()
            .any(|error| matches!(&error.kind, TypeErrorKind::Definition(DefinitionError::InvalidDecorator { .. }))));
    }

    /// クラスのデコレータをクラスに付けると、名前はインスタンスになる（型の値ではない）ので使えない（open_bugs.md #72）。
    #[test]
    fn decorator_class_on_class_err() {
        assert!(err(concat!(
            "class Singleton:\n",
            "    mut cls: type\n",
            "    fn __init__(mut self, let cls: type) -> None:\n",
            "        self.cls = cls\n",
            "    fn __call__(self) -> type:\n",
            "        return self.cls\n",
            "@Singleton\n",
            "class MyClass:\n",
            "    pass\n",
        )));
    }

    /// decorator_class_init_wrong_param_err のテスト。
    #[test]
    fn decorator_class_init_wrong_param_err() {
        let errors = check(concat!(
            "class BadDec:\n",
            "    fn __init__(self, let x: int) -> None:\n",
            "        pass\n",
            "    fn __call__(self) -> type:\n",
            "        pass\n",
            "@BadDec\n",
            "class MyClass:\n",
            "    pass\n",
        ));
        assert!(errors
            .iter()
            .any(|error| matches!(&error.kind, TypeErrorKind::Definition(DefinitionError::InvalidDecorator { .. }))));
    }

    /// decorator_class_call_wrong_return_err のテスト。
    #[test]
    fn decorator_class_call_wrong_return_err() {
        let errors = check(concat!(
            "class BadDec:\n",
            "    fn __init__(self, let cls: type) -> None:\n",
            "        pass\n",
            "    fn __call__(self) -> int:\n",
            "        pass\n",
            "@BadDec\n",
            "class MyClass:\n",
            "    pass\n",
        ));
        assert!(errors
            .iter()
            .any(|error| matches!(&error.kind, TypeErrorKind::Definition(DefinitionError::InvalidDecorator { .. }))));
    }

    /// クラスのデコレータの `__call__` は、元の関数と同じ形でなければならない（関数を返す `__call__` ではない・open_bugs.md #72）。
    #[test]
    fn decorator_class_on_fn_is_called_through_call() {
        let source = |call: &str| {
            format!(
                "class Retry:\n    mut f: function[let int]->int\n    fn __init__(mut self, let f: function[let int]->int) -> None:\n        \
                 self.f = f\n    {call}\n@Retry\nfn my_func(let a: int) -> int:\n    return a\n"
            )
        };
        assert!(ok(&source("fn __call__(self, let a: int) -> int:\n        return self.f(a)")));
        assert!(err(&source("fn __call__(self) -> function:\n        return self.f")));
        assert!(err(concat!(
            "class Retry:\n",
            "    mut f: function\n",
            "    fn __init__(mut self, let f: function) -> None:\n",
            "        self.f = f\n",
            "    fn __call__(self) -> function:\n",
            "        return self.f\n",
            "@Retry\n",
            "fn my_func(let a: int) -> int:\n",
            "    return a\n",
        )));
    }

    /// decorator_stacked_both_valid_ok のテスト。
    #[test]
    fn decorator_stacked_both_valid_ok() {
        assert!(ok(concat!(
            "fn log(let f: function) -> function:\n",
            "    return f\n",
            "fn retry(let f: function) -> function:\n",
            "    return f\n",
            "@log\n",
            "@retry\n",
            "fn my_func(let a: int) -> int:\n",
            "    return a\n",
        )));
    }

    /// decorator_stacked_second_wrong_err のテスト。
    #[test]
    fn decorator_stacked_second_wrong_err() {
        let errors = check(concat!(
            "fn good(let f: function) -> function:\n",
            "    return f\n",
            "fn bad(let x: int) -> function:\n",
            "    return x\n",
            "@good\n",
            "@bad\n",
            "fn my_func(let a: int) -> int:\n",
            "    return a\n",
        ));
        assert!(errors
            .iter()
            .any(|error| matches!(&error.kind, TypeErrorKind::Definition(DefinitionError::InvalidDecorator { .. }))));
    }

    // --- Collection generics type checking ---

    /// list_of_int_matches_list_of_int_ok のテスト。
    #[test]
    fn list_of_int_matches_list_of_int_ok() {
        assert!(ok(concat!(
            "fn f(items: list[int]) -> int:\n",
            "    return 0\n",
            "let xs: list[int] = [1, 2, 3]\n",
            "f(xs)\n",
        )));
    }

    /// list_of_str_to_list_of_int_err のテスト。
    #[test]
    fn list_of_str_to_list_of_int_err() {
        assert!(err(concat!(
            "fn f(items: list[int]) -> int:\n",
            "    return 0\n",
            "let xs: list[str] = [\"a\", \"b\"]\n",
            "f(xs)\n",
        )));
    }

    /// list_literal_inferred_as_list_of_int_ok のテスト。
    #[test]
    fn list_literal_inferred_as_list_of_int_ok() {
        assert!(ok(concat!(
            "fn f(items: list[int]) -> int:\n",
            "    return 0\n",
            "f([1, 2, 3])\n",
        )));
    }

    /// list_literal_wrong_elem_type_err のテスト。
    #[test]
    fn list_literal_wrong_elem_type_err() {
        assert!(err(concat!(
            "fn f(items: list[int]) -> int:\n",
            "    return 0\n",
            "f([\"a\", \"b\"])\n",
        )));
    }

    /// 注釈なしの空リテラルは `list[Any]` になるので `list[int]` へは渡せない（D-11 / U-6・タスク 4.1）。
    ///
    /// ⚠⚠ **これは仕様変更。** 以前は `let xs = []` が素の `list` になり、素の `list` が
    /// `list[任意]` と適合する**双方向特例**で通っていた。その特例は「要素型を捨てること」を
    /// 「何でも通す」に変えてしまう根本原因②の実装本体だったので、タスク 4.1 で
    /// **アップキャストのみ**に締めた。`Any` は要素型の**上端**なので
    /// `list[Any]` → `list[int]` はダウンキャストになる。
    /// ⇒ **注釈を付ければ通る**（次のテスト）。
    #[test]
    fn untyped_empty_list_to_list_of_int_err() {
        assert!(err(concat!(
            "fn f(items: list[int]) -> int:
",
            "    return 0
",
            "let xs = []
",
            "f(xs)
",
        )));
    }

    /// 注釈を付けた空リテラルは通る（`list[⊥]` はあらゆる `list[T]` へアップキャスト可）。
    #[test]
    fn annotated_empty_list_to_list_of_int_ok() {
        assert!(ok(concat!(
            "fn f(items: list[int]) -> int:
",
            "    return 0
",
            "let xs: list[int] = []
",
            "f(xs)
",
        )));
    }

    /// set_of_int_to_set_of_str_err のテスト。
    #[test]
    fn set_of_int_to_set_of_str_err() {
        assert!(err(concat!(
            "fn f(s: set[str]) -> int:\n",
            "    return 0\n",
            "let xs: set[int] = {1, 2}\n",
            "f(xs)\n",
        )));
    }

    /// dict_of_str_int_ok のテスト。
    #[test]
    fn dict_of_str_int_ok() {
        assert!(ok(concat!(
            "fn f(d: dict[str,int]) -> int:\n",
            "    return 0\n",
            "let d: dict[str,int] = {\"a\": 1}\n",
            "f(d)\n",
        )));
    }

    /// dict_key_type_mismatch_err のテスト。
    #[test]
    fn dict_key_type_mismatch_err() {
        assert!(err(concat!(
            "fn f(d: dict[str,int]) -> int:\n",
            "    return 0\n",
            "let d: dict[int,int] = {1: 2}\n",
            "f(d)\n",
        )));
    }

    // --- 具体化を値として使う（フェーズ10 10-9）---

    const STACK_COUNTER: &str = concat!(
        "class Stack[T]:\n",
        "    mut items: list[T]\n",
        "    static fn empty() -> Stack[T]:\n",
        "        return Stack[T]([])\n",
        "class Counter[T]:\n",
        "    static mut n: int = 0\n",
        "    mut v: T\n",
    );

    /// 具体化の静的メソッドの結果・`static mut` の型が付く。
    #[test]
    fn template_instance_as_value_is_typed() {
        let errs = check_expanded(&format!(
            "{STACK_COUNTER}let x: Stack[str] = Stack[int].empty()\nlet k: str = Counter[int].n\n"
        ));
        assert_eq!(errs.len(), 2, "{errs:?}");
    }

    /// 正しい使い方は通る。
    #[test]
    fn template_instance_as_value_ok() {
        let errs = check_expanded(&format!(
            "{STACK_COUNTER}let x: Stack[int] = Stack[int].empty()\nlet k: int = Counter[int].n\nlet mk = Stack[str]\n"
        ));
        assert!(errs.is_empty(), "{errs:?}");
    }

/// trait の既定のメソッドの本体のエラーは、実装するクラスの数（0 / 1 / 2）によらず 1 回だけ出る（open_bugs.md #33）。
/// ⚠ 以前は、クラスへ入れた 2 つの写し（`T::m` と `m`）の分だけ、クラスごとに並んだ（クラスが無いと 0 回）。
#[test]
fn trait_default_body_error_is_reported_once() {
    let base = concat!(
        "trait T:\n",
        "    mut n: int\n",
        "    fn re(mut self) -> None:\n",
        "        self.n = \"s\"\n",
        "        let x: int = \"s\"\n",
    );
    for classes in ["", "class C(T):\n    mut k: int\n", "class C(T):\n    mut k: int\nclass D(T):\n    mut k: int\n"] {
        let errs = check(&format!("{base}{classes}"));
        let names: Vec<&str> = errs.iter().map(|e| e.kind.name()).collect();
        assert_eq!(names, ["FieldTypeMismatch", "VarTypeMismatch"], "{classes}");
    }
}

/// 既定のメソッドが使えるのは、trait が宣言したメンバーだけ（#97・利用者の決定 2026-12-26）。実装するクラスが無くても、クラスが
/// メンバーを持っていてもエラーで、クラスの数によらず 1 回だけ知らせる。
#[test]
fn trait_default_body_uses_only_declared_members() {
    let base = "trait T:\n    fn w2(let self) -> int:\n        return self.w * 2\n";
    for classes in ["", "class C(T):\n    mut w: int\n", "class C(T):\n    mut a: int\nclass D(T):\n    mut b: int\n"] {
        let errs = check(&format!("{base}{classes}"));
        let missing = errs.iter().filter(|e| matches!(e.kind, TypeErrorKind::NoSuchMember { .. })).count();
        assert_eq!((errs.len(), missing), (1, 1), "{errs:?}");
    }
    assert!(ok("trait T:\n    let w: int\n    fn w2(let self) -> int:\n        return self.w * 2\n"));
}
