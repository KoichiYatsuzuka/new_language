// type_check_tests/calls.rs — 関数呼び出し引数・型注釈欠落・キーワード引数・オーバーロードの型検査テスト。

use super::*;

    // --- Function call argument checking ---

    /// call_correct_types_ok のテスト。
    #[test]
    fn call_correct_types_ok() {
        assert!(ok("fn add(a: int, b: int) -> int:\n    return 0\nadd(1, 2)\n"));
    }

    /// call_arg_type_mismatch_err のテスト。
    #[test]
    fn call_arg_type_mismatch_err() {
        assert!(err(
            "fn add(a: int, b: int) -> int:\n    return 0\nadd(1, \"hello\")\n"
        ));
    }

    /// call_arg_count_too_few_err のテスト。
    #[test]
    fn call_arg_count_too_few_err() {
        assert!(err("fn add(a: int, b: int) -> int:\n    return 0\nadd(1)\n"));
    }

    /// call_arg_count_too_many_err のテスト。
    #[test]
    fn call_arg_count_too_many_err() {
        assert!(err(
            "fn add(a: int, b: int) -> int:\n    return 0\nadd(1, 2, 3)\n"
        ));
    }

    /// call_no_annotation_no_type_mismatch のテスト。
    #[test]
    fn call_no_annotation_no_type_mismatch() {
        let errors = check("fn f(x, y):\n    pass\nf(1, \"hello\")\n");
        assert!(!errors
            .iter()
            .any(|error| matches!(&error.kind, TypeErrorKind::Call(CallError::CallArgTypeMismatch { .. }))));
    }

    /// call_unknown_arg_skipped_ok のテスト。
    #[test]
    fn call_unknown_arg_skipped_ok() {
        assert!(ok(
            "fn add(a: int, b: int) -> int:\n    return 0\nmut x = 1\nadd(x, x)\n"
        ));
    }

    /// call_forward_definition_checked のテスト。
    #[test]
    fn call_forward_definition_checked() {
        assert!(err(
            "add(1, \"oops\")\nfn add(a: int, b: int) -> int:\n    return 0\n"
        ));
    }

    /// call_return_type_inferred のテスト。
    #[test]
    fn call_return_type_inferred() {
        assert!(ok(
            "fn get_int() -> int:\n    return 0\nlet v = get_int()\nv < 10\n"
        ));
    }

    /// error_display_call_count のテスト。
    #[test]
    fn error_display_call_count() {
        let errors = check("fn f(a: int, b: int) -> None:\n    pass\nf(1)\n");
        let msg = errors[0].to_string();
        assert!(msg.contains("StaticTypeError"));
        assert!(msg.contains("f"));
        assert!(msg.contains("2"));
        assert!(msg.contains("1"));
    }

    /// error_display_call_type のテスト。
    #[test]
    fn error_display_call_type() {
        let errors = check("fn f(a: int) -> None:\n    pass\nf(\"hello\")\n");
        let msg = errors[0].to_string();
        assert!(msg.contains("StaticTypeError"));
        assert!(msg.contains("f"));
        assert!(msg.contains("int"));
        assert!(msg.contains("str"));
    }

    // --- Missing type annotation ---

    /// fn_fully_annotated_ok のテスト。
    #[test]
    fn fn_fully_annotated_ok() {
        assert!(ok("fn add(a: int, b: int) -> int:\n    return 0\n"));
    }

    /// fn_missing_param_ann_err のテスト。
    #[test]
    fn fn_missing_param_ann_err() {
        assert!(err("fn f(x) -> int:\n    return 0\n"));
    }

    /// fn_missing_return_ann_err のテスト。
    #[test]
    fn fn_missing_return_ann_err() {
        assert!(err("fn f(x: int):\n    pass\n"));
    }

    /// fn_missing_both_ann_err のテスト。
    #[test]
    fn fn_missing_both_ann_err() {
        let errors = check("fn f(x):\n    pass\n");
        assert_eq!(errors.len(), 2);
    }

    /// fn_multiple_missing_params_err のテスト。
    #[test]
    fn fn_multiple_missing_params_err() {
        let errors = check("fn f(a, b, c) -> int:\n    return 0\n");
        assert_eq!(errors.len(), 3);
    }

    /// fn_no_params_missing_return_err のテスト。
    #[test]
    fn fn_no_params_missing_return_err() {
        assert!(err("fn greet():\n    pass\n"));
    }

    /// error_display_missing_param_ann のテスト。
    #[test]
    fn error_display_missing_param_ann() {
        let errors = check("fn f(x) -> int:\n    return 0\n");
        let msg = errors[0].to_string();
        assert!(msg.contains("StaticTypeError"));
        assert!(msg.contains("x"));
        assert!(msg.contains("f"));
    }

    /// error_display_missing_return_ann のテスト。
    #[test]
    fn error_display_missing_return_ann() {
        let errors = check("fn f(x: int):\n    pass\n");
        let msg = errors[0].to_string();
        assert!(msg.contains("StaticTypeError"));
        assert!(msg.contains("f"));
    }

    // --- Keyword arguments ---

    /// kwarg_correct_ok のテスト。
    #[test]
    fn kwarg_correct_ok() {
        assert!(ok(
            "fn f(a: int, b: str) -> None:\n    pass\nf(a=1, b=\"hi\")\n"
        ));
    }

    /// kwarg_reversed_order_ok のテスト。
    #[test]
    fn kwarg_reversed_order_ok() {
        assert!(ok(
            "fn f(a: int, b: str) -> None:\n    pass\nf(b=\"hi\", a=1)\n"
        ));
    }

    /// kwarg_unknown_name_err のテスト。
    #[test]
    fn kwarg_unknown_name_err() {
        assert!(err(
            "fn f(a: int, b: int) -> None:\n    pass\nf(a=1, z=2)\n"
        ));
    }

    /// kwarg_type_mismatch_err のテスト。
    #[test]
    fn kwarg_type_mismatch_err() {
        assert!(err("fn f(a: int) -> None:\n    pass\nf(a=\"hello\")\n"));
    }

    /// kwarg_mixed_positional_keyword_ok のテスト。
    #[test]
    fn kwarg_mixed_positional_keyword_ok() {
        assert!(ok(
            "fn f(a: int, b: str) -> None:\n    pass\nf(1, b=\"hi\")\n"
        ));
    }

    /// error_display_unknown_kwarg のテスト。
    #[test]
    fn error_display_unknown_kwarg() {
        let errors = check("fn f(a: int) -> None:\n    pass\nf(z=1)\n");
        let msg = errors[0].to_string();
        assert!(msg.contains("StaticTypeError"));
        assert!(msg.contains("f"));
        assert!(msg.contains("z"));
    }

    // --- Overloading ---

    /// overload_by_count_ok のテスト。
    #[test]
    fn overload_by_count_ok() {
        assert!(ok(concat!(
            "fn f(a: int) -> None:\n    pass\n",
            "fn f(a: int, b: int) -> None:\n    pass\n",
            "f(1)\n",
            "f(1, 2)\n",
        )));
    }

    /// overload_by_type_ok のテスト。
    #[test]
    fn overload_by_type_ok() {
        assert!(ok(concat!(
            "fn show(x: int) -> None:\n    pass\n",
            "fn show(x: str) -> None:\n    pass\n",
            "show(1)\n",
            "show(\"hi\")\n",
        )));
    }

    /// overload_wrong_count_err のテスト。
    #[test]
    fn overload_wrong_count_err() {
        let errors = check(concat!(
            "fn f(a: int) -> None:\n    pass\n",
            "fn f(a: int, b: int) -> None:\n    pass\n",
            "f(1, 2, 3)\n",
        ));
        assert!(errors.iter().any(|error| matches!(
            &error.kind,
            TypeErrorKind::Call(CallError::NoMatchingOverload { got: 3, .. })
        )));
    }

    /// overload_single_def_count_err_uses_count_mismatch のテスト。
    #[test]
    fn overload_single_def_count_err_uses_count_mismatch() {
        let errors = check("fn f(a: int) -> None:\n    pass\nf(1, 2)\n");
        assert!(errors
            .iter()
            .any(|error| matches!(&error.kind, TypeErrorKind::Call(CallError::CallArgCountMismatch { .. }))));
    }

    /// overload_multiple_count_match_skips_type_check のテスト。
    #[test]
    fn overload_multiple_count_match_skips_type_check() {
        let errors = check(concat!(
            "fn f(x: int) -> None:\n    pass\n",
            "fn f(x: str) -> None:\n    pass\n",
            "f(True)\n",
        ));
        assert!(!errors
            .iter()
            .any(|error| matches!(&error.kind, TypeErrorKind::Call(CallError::CallArgTypeMismatch { .. }))));
    }

    /// overload_display_no_matching のテスト。
    #[test]
    fn overload_display_no_matching() {
        let errors = check(concat!(
            "fn f(a: int) -> None:\n    pass\n",
            "fn f(a: int, b: int) -> None:\n    pass\n",
            "f(1, 2, 3)\n",
        ));
        let msg = errors
            .iter()
            .find(|error| matches!(&error.kind, TypeErrorKind::Call(CallError::NoMatchingOverload { .. })))
            .unwrap()
            .to_string();
        assert!(msg.contains("StaticTypeError"));
        assert!(msg.contains("f"));
        assert!(msg.contains('3'));
    }


    // --- 組み込み関数の戻り値の型（`src/built_in_stab/builtins.ars`）---
    //
    // 以前は `range` / `len` / `enumerate` / `zip` 以外の組み込みの結果がすべて `Unresolved`
    // （＝何でも通る）で、`let n: int = open(..)` すら静的に通っていた。

    /// 宣言ファイルが解析できて、実行時の組み込み関数が並んでいる（壊れると全部の型が消える）。
    #[test]
    fn builtins_ars_parses() {
        let names = crate::type_check::builtins::declared_names();
        for n in ["print", "open", "close", "repr", "getenv", "id", "range", "len"] {
            assert!(names.iter().any(|d| d == n), "builtins.ars に '{n}' が無い: {names:?}");
        }
    }

    /// `open` の結果は `FileObject`。`FileObject` は注釈・型の判定に書ける。
    #[test]
    fn open_returns_file_object() {
        assert!(ok(concat!(
            "let f: FileObject = open(\"a.txt\", FileOpenMode.read)\n",
            "if f is FileObject:\n    close(f)\n",
        )));
        let errors = check("let n: int = open(\"a.txt\", FileOpenMode.read)\n");
        assert!(
            errors.iter().any(|e| e.to_string().contains("FileObject")),
            "{errors:?}"
        );
    }

    /// 宣言に戻り値の型がある組み込みは、その型で検査される。
    #[test]
    fn builtin_return_types_are_checked() {
        assert!(err("let r: int = repr(1)\n"));
        assert!(err("let s: int = getenv(\"HOME\")\n"));
        assert!(err("let x: int = print(\"a\")\n"));
        assert!(ok("let r: str = repr(1)\nlet s: str = getenv(\"HOME\", \"none\")\n"));
        // `id` は `pointer`（実行時の `new_type pointer: uint` 相当のクラス）。
        assert!(ok("let p: pointer = id(1)\nif p is pointer:\n    print(p)\n"));
    }

    /// 宣言に戻り値の型が無い組み込み（`next` / `parse_ar`）は従来どおり型を付けない。
    /// `Any` にすると結果を使う式がすべて静的エラーになる（`builtins.ars` 冒頭の規則）。
    #[test]
    fn builtin_without_declared_return_type_stays_unknown() {
        assert!(ok(concat!(
            "gen g() -> int:\n    yield 1\n",
            "let it = g()\n",
            "let n: int = next(it) + 1\n",
        )));
    }

    /// 利用者が同じ名前を宣言したら、そちらが勝つ（組み込みの宣言は使わない）。
    #[test]
    fn user_function_shadows_builtin_declaration() {
        assert!(ok("fn repr(let v: int) -> int:\n    return v\nlet r: int = repr(1)\n"));
    }

    /// 型の変換（名前が型の名前）は宣言からは型を付けない（`int` などは「型の値を呼ぶ」規則）。
    #[test]
    fn conversions_are_not_typed_from_the_declarations() {
        assert!(crate::type_check::builtins::is_conversion("int"));
        assert!(crate::type_check::builtins::is_conversion("list"));
        assert!(!crate::type_check::builtins::is_conversion("open"));
        assert!(!crate::type_check::builtins::is_conversion("Path"));
        assert!(err("let s: str = int(\"3\")\n"));
    }

    // --- 組み込みの型（`builtins.ars` の `enum` / `class`）---
    //
    // 以前は `FileOpenMode` などの組み込みの列挙と `FileObject` のメソッドに定義が無く、
    // `FileOpenMode.bogus` も `f.write(1)` も `f.nope()` も静的に通っていた。

    /// 組み込みの列挙は型の名前として書け、要素・`.value` が検査される。
    #[test]
    fn builtin_enums_are_typed() {
        assert!(ok(concat!(
            "let m: FileOpenMode = FileOpenMode.read\n",
            "let v: int = m.value\n",
            "let e: Encoding = Encoding.UTF_8\n",
        )));
        assert!(err("print(FileOpenMode.bogus)\n"));
        assert!(err("let s: str = StartPoint.top\n"));
        assert!(err("let m: FileOpenMode = Encoding.UTF_8\n"));
    }

    /// `FileObject` のメソッドは存在・引数の個数・引数の型・戻り値の型が検査される。
    /// 読みの結果（テキストなら `str`・バイトなら `bytes`）は実行時にしか決まらないので型を付けない。
    /// 書く中身は `Union[str, bytes]`（ffi_value_exchange_plan.md 7-11。以前のバイト単位は `list[int]`）。
    #[test]
    fn file_object_methods_are_checked() {
        let open = "let f = open(\"a.txt\", FileOpenMode.rewrite)\n";
        assert!(ok(&format!(
            "{open}let s: str = f.read()\nlet t = f.read_line(backward = True)\nf.write(\"x\")\nf.write_line(bytes([1, 2]))\n"
        )));
        assert!(err(&format!("{open}f.write_line([1, 2])\n")));
        assert!(err(&format!("{open}f.nope()\n")));
        assert!(err(&format!("{open}f.write(1)\n")));
        assert!(err(&format!("{open}f.read(True, False)\n")));
        assert!(err(&format!("{open}let n: int = f.write_line(\"a\")\n")));
        // Python のファイルのメソッド（python_builtins_plan.md のタスク 5-4）。`write` の戻り値は形で決まる
        // （Arrow の形は `None`・Python の形は書いた数）ので型を付けない。`read(n)` の `n` も受ける。
        assert!(ok(&format!(
            "{open}let line = f.readline()\nlet n = f.write(\"a\")\nlet head = f.read(3)\nlet at: int = f.tell()\nf.flush()\nf.close()\n"
        )));
        assert!(err(&format!("{open}let at: str = f.tell()\n")));
        assert!(ok(&format!("{open}let part = f.readline(2)\n")));
        assert!(err(&format!("{open}let part = f.readline(\"2\")\n")));
    }

    /// 組み込みの `class` は Arrow のクラスではない（VM が `Value::Instance` と見なしてはいけない）。
    #[test]
    fn builtin_classes_are_not_arrow_classes() {
        let tokens = Lexer::new("let f = open(\"a.txt\", FileOpenMode.read)\n", "").tokenize();
        let stmts = Parser::new(tokens, None).parse_program().expect("parse error");
        let (_, _, annotations) = TypeChecker::check_program(&stmts);
        assert!(!annotations.is_arrow_class("FileObject"));
    }

    // --- 組み込み関数の引数（`builtins.ars` の仮引数）---
    //
    // 以前は `range` / `len` 以外の組み込みの引数を検査していなかった
    // （`open("a.txt", 1)` / `close("x")` / `getenv(1)` が実行時まで通っていた）。

    /// 個数・キーワード引数の名前・型を宣言で検査する。
    #[test]
    fn builtin_args_are_checked_from_declarations() {
        assert!(ok(concat!(
            "let f = open(\"a.txt\", FileOpenMode.read, StartPoint.top, encoding = Encoding.UTF_8)\n",
            "let g = open(Path(\"b.txt\"), open_mode = FileOpenMode.rewrite)\n",
            "close(f)\nclose(g)\n",
            "let e: str = getenv(\"HOME\", \"none\")\n",
            "let r: str = repr([1])\n",
        )));
        // Python の形（python_builtins_plan.md のタスク 5-2）: 2 番目が文字列か省略・Python のキーワード引数。
        assert!(ok(concat!(
            "let p = open(\"a.txt\")\n",
            "let q = open(\"a.txt\", \"w\", encoding = \"utf-8\", newline = \"\")\n",
            "let b = open(\"a.txt\", mode = \"rb\")\n",
        )));
        assert!(err("let f = open(\"a.txt\", 1)\n"));
        assert!(err("let f = open()\n"));
        assert!(err("let f = open(\"a.txt\", FileOpenMode.read, mode = 1)\n"));
        assert!(err("let f = open(\"a.txt\", \"r\", nope = 1)\n"));
        assert!(err("close(\"x\")\n"));
        assert!(err("let e = getenv(1)\n"));
        assert!(err("let r = repr(1, 2)\n"));
        assert!(err("for i, x in enumerate([1], start = \"a\"):\n    print(i)\n"));
    }

    /// 個数自由の位置引数（`let ...: T`）は何個でも通し、宣言に無いキーワード引数・`... =` を弾く。
    /// `print` の `sep=` / `end=` / `flush=` は宣言したキーワード専用の仮引数（python_builtins_plan.md のタスク 5-1）。
    #[test]
    fn variadic_builtins_take_positional_args_only() {
        assert!(ok("print()\nprint(1, \"a\", [2])\nfor t in zip([1], [\"a\"], [True]):\n    print(t)\n"));
        assert!(ok("print(1, 2, sep = \", \", end = \"\")\nprint(flush = True)\n"));
        assert!(err("print(1, nope = \" \")\n"));
        assert!(err("print(1, end = 2)\n"));
        assert!(err("print(... = 1, 2)\n"));
    }

    /// `let ...: T` を持つ組み込みの固定の仮引数はキーワード専用なので、どれも既定値を持つ
    /// （位置引数は全部 `let ...` へ入る・`check_builtin_call` が前提にしている）。
    #[test]
    fn variadic_builtins_fixed_params_are_keyword_only() {
        for name in crate::type_check::builtins::declared_names() {
            let Some(decl) = crate::type_check::builtins::call_decl(&name) else { continue };
            if decl.variadic.is_some() {
                for p in &decl.params {
                    assert!(p.has_default, "'{name}' の `{}` は `let ...: T` と並ぶのに既定値が無い", p.name);
                }
            }
        }
    }

    /// `let ...: T` と並べた固定の仮引数はキーワードで渡せ、名前と型を検査する（`min(xs, key = f)`）。
    #[test]
    fn variadic_builtins_take_declared_keyword_only_args() {
        assert!(ok("let a = min([3, 1], key = abs)\nlet b = max(1, 2, 3, default = 0)\n"));
        assert!(err("let a = min([3, 1], nope = 1)\n"));
    }

    /// 同じ名前の利用者の関数があれば、そちらのシグネチャで検査する（組み込みの宣言は使わない）。
    #[test]
    fn user_function_shadows_builtin_args() {
        assert!(ok("fn close(let s: str) -> None:\n    print(s)\nclose(\"x\")\n"));
    }

    // --- `list(it)` / `tuple(it)` と組み込みの名前を値として使う（python_builtins_plan.md のタスク 1-7）---

    /// `list(xs)` は要素の list、`list()` は `[]` と同じ。組み込みの名前は値として書ける。
    #[test]
    fn list_constructor_types_ok() {
        assert!(ok(concat!(
            "let xs: list[int] = [1]\n",
            "let a: list[int] = list(xs)\n",
            "let d: dict[str, int] = {\"k\": 1}\n",
            "let ks: list[str] = list(d)\n",
            "let e: list[int] = list()\n",
            "let t = tuple(xs)\n",
            "let f = repr\n",
        )));
    }

    /// 要素の型が違えばエラー（`list(xs)` の結果に型が付く）。
    #[test]
    fn list_constructor_types_err() {
        assert!(err("let xs: list[int] = [1]\nlet a: list[str] = list(xs)\n"));
    }

    // --- `type(x)` の型（python_builtins_plan.md のタスク 2-2）---

    /// `type(x)` は x の型の型値。`__name__` は `str`。
    /// ⚠ 型値を（識別子でなく）式のまま呼ぶ形（`type(b)(5)`）の結果は従来どおり型を付けない
    ///   （クラス・enum・protocol で呼び出しの意味が違うので、`TypeValOf(NamedInstance)` の呼び出しは触らない方針）。
    #[test]
    fn type_of_types_ok() {
        assert!(ok(concat!(
            "class Box:\n",
            "    mut v: int\n",
            "let b = Box(1)\n",
            "let again: Box = type(b)(5)\n",
            "let n: str = type(b).__name__\n",
            "let k: str = type(3).__name__\n",
        )));
    }

    /// 型の取り違えはエラー（`__name__` は `str`）。
    #[test]
    fn type_of_types_err() {
        assert!(err("class Box:\n    mut v: int\nlet b = Box(1)\nlet n: int = type(b).__name__\n"));
    }

    // --- 集計の組み込みの結果の型（python_builtins_plan.md のタスク 3-2）---

    /// 要素の型が分かれば結果に型が付く。
    #[test]
    fn aggregate_types_ok() {
        assert!(ok(concat!(
            "let xs: list[int] = [3, 1]\n",
            "let a: list[int] = sorted(xs)\n",
            "let b: int = max(xs)\n",
            "let c: int = sum(xs)\n",
            "let d: bool = any(xs)\n",
            "let e: int = round(2.5)\n",
            "let f: float = round(2.5, 1)\n",
            "let g: tuple[int, int] = divmod(7, 2)\n",
        )));
    }

    /// 型の取り違えは誤り。
    #[test]
    fn aggregate_types_err() {
        assert!(err("let xs: list[int] = [3, 1]\nlet a: list[str] = sorted(xs)\n"));
        assert!(err("let xs: list[int] = [3, 1]\nlet b: str = max(xs)\n"));
    }

    /// `sort` は書き換えるメソッドなので、`let` の list には呼べない。
    #[test]
    fn list_sort_needs_mut() {
        assert!(err("let xs: list[int] = [3, 1]\nxs.sort()\n"));
        assert!(ok("mut xs: list[int] = [3, 1]\nxs.sort()\n"));
    }
