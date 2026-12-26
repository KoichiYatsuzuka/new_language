// tests/functions.rs — 組み込み関数、関数定義・再帰、および関数オーバーロードのテスト。

use super::*;

// --- builtins ---

/// range_builtin のテスト。
#[test]
fn test_range_builtin() {
    if let Value::List(items) = eval_expr("range(3)") {
        assert_eq!(items.borrow().len(), 3);
    } else {
        panic!();
    }
}

/// len_builtin のテスト。
#[test]
fn test_len_builtin() {
    assert!(matches!(eval_expr("len([1, 2, 3])"), Value::Int(3)));
}

// --- functions ---

/// fn_call_returns_value のテスト。
#[test]
fn test_fn_call_returns_value() {
    let src = "fn add(a: int, b: int) -> int:\n    return a + b\nlet result = add(3, 4)\n";
    if let Value::Int(n) = run_get(src, "result") {
        assert_eq!(n, 7);
    } else {
        panic!();
    }
}

/// fn_no_return_gives_none のテスト。
#[test]
fn test_fn_no_return_gives_none() {
    let src = "fn noop() -> None:\n    pass\nlet r = noop()\n";
    assert!(matches!(run_get(src, "r"), Value::None));
}

/// fn_recursion のテスト。
#[test]
fn test_fn_recursion() {
    let src = "fn fact(n: int) -> int:\n    if n <= 1:\n        return 1\n    return n * fact(n - 1)\nlet r = fact(5)\n";
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 120);
    } else {
        panic!();
    }
}

/// fn_kwarg_call のテスト。
#[test]
fn test_fn_kwarg_call() {
    let src = "fn sub(a: int, b: int) -> int:\n    return a - b\nlet r = sub(b=1, a=10)\n";
    if let Value::Int(n) = run_get(src, "r") {
        assert_eq!(n, 9);
    } else {
        panic!();
    }
}

/// fn_scope_isolation のテスト。
#[test]
fn test_fn_scope_isolation() {
    let src = "fn f() -> None:\n    let x = 99\nf()\n";
    assert!(run(&format!("{src}print(x)\n")).is_err());
}

// --- overloading ---

/// overload_by_count のテスト。
#[test]
fn test_overload_by_count() {
    // Two overloads differing only in argument count.
    let src = concat!(
        "fn describe(x: int) -> str:\n",
        "    return \"one\"\n",
        "fn describe(x: int, y: int) -> str:\n",
        "    return \"two\"\n",
        "let a = describe(1)\n",
        "let b = describe(1, 2)\n",
    );
    if let (Value::Str(a), Value::Str(b)) = (run_get(src, "a"), run_get(src, "b")) {
        assert_eq!(&*a, "one");
        assert_eq!(&*b, "two");
    } else {
        panic!();
    }
}

/// overload_by_type のテスト。
#[test]
fn test_overload_by_type() {
    // Two overloads with the same argument count but different types.
    let src = concat!(
        "fn process(x: int) -> str:\n",
        "    return \"int\"\n",
        "fn process(x: str) -> str:\n",
        "    return \"str\"\n",
        "let a = process(42)\n",
        "let b = process(\"hello\")\n",
    );
    if let (Value::Str(a), Value::Str(b)) = (run_get(src, "a"), run_get(src, "b")) {
        assert_eq!(&*a, "int");
        assert_eq!(&*b, "str");
    } else {
        panic!();
    }
}

/// overload_three_variants のテスト。
#[test]
fn test_overload_three_variants() {
    let src = concat!(
        "fn show(x: int) -> str:\n",
        "    return \"int\"\n",
        "fn show(x: str) -> str:\n",
        "    return \"str\"\n",
        "fn show(x: bool) -> str:\n",
        "    return \"bool\"\n",
        "let a = show(1)\n",
        "let b = show(\"hi\")\n",
        "let c = show(True)\n",
    );
    if let (Value::Str(a), Value::Str(b), Value::Str(c)) =
        (run_get(src, "a"), run_get(src, "b"), run_get(src, "c"))
    {
        assert_eq!(&*a, "int");
        assert_eq!(&*b, "str");
        assert_eq!(&*c, "bool");
    } else {
        panic!();
    }
}

/// overload_wrong_count_err のテスト。
#[test]
fn test_overload_wrong_count_err() {
    let src = concat!(
        "fn f(x: int) -> None:\n    pass\n",
        "fn f(x: int, y: int) -> None:\n    pass\n",
        "f(1, 2, 3)\n",
    );
    assert!(run(src).is_err());
}

/// overload_method_by_type のテスト。
#[test]
fn test_overload_method_by_type() {
    // Method overloading inside a class.
    let src = concat!(
        "class Printer:\n",
        "    fn print_val(self, x: int) -> str:\n",
        "        return \"int\"\n",
        "    fn print_val(self, x: str) -> str:\n",
        "        return \"str\"\n",
        "let p = Printer()\n",
        "let a = p.print_val(42)\n",
        "let b = p.print_val(\"hi\")\n",
    );
    if let (Value::Str(a), Value::Str(b)) = (run_get(src, "a"), run_get(src, "b")) {
        assert_eq!(&*a, "int");
        assert_eq!(&*b, "str");
    } else {
        panic!();
    }
}

/// overload_method_by_count のテスト。
#[test]
fn test_overload_method_by_count() {
    let src = concat!(
        "class Calc:\n",
        "    fn add(self, x: int) -> int:\n",
        "        return x\n",
        "    fn add(self, x: int, y: int) -> int:\n",
        "        return x + y\n",
        "let c = Calc()\n",
        "let a = c.add(5)\n",
        "let b = c.add(3, 4)\n",
    );
    if let (Value::Int(a), Value::Int(b)) = (run_get(src, "a"), run_get(src, "b")) {
        assert_eq!(a, 5);
        assert_eq!(b, 7);
    } else {
        panic!();
    }
}


/// 入口の `.arc` の機械語は、最上位の `fn` / `class` を定義したときに結び付く（full_compile_plan.md 2-2）。結び付かなくても VM で走って同じ
/// 結果になり、ゲートでは気付けないので、機械語の入口を持つことを直に確かめる。装飾した関数の名前は、装飾子が返した値のまま。
// ⚠ 拡張（feature `editor`）は `partial_compiler` を持たない
#[cfg(not(feature = "editor"))]
#[test]
fn an_entry_arc_binds_its_native_functions() {
    let src = "\
fn twice(let f: function{let x: int}->int) -> function{let x: int}->int:
    fn w(let x: int) -> int:
        return f(x) * 2
    return w
fn plain(let x: int) -> int:
    return x + 1
@twice
fn decorated(let x: int) -> int:
    return x + 1
class C:
    mut n: int
    fn get(let self) -> int:
        return self.n + 1
let r = plain(1) * 100 + decorated(1) * 10 + C(1).get()
";
    let d = std::env::temp_dir().join(format!("ar_entry_native_{}", std::process::id()));
    std::fs::create_dir_all(&d).unwrap();
    let mut parsed = Parser::new(Lexer::new(src, "").tokenize(), None).parse_program().unwrap();
    let (errors, _, annotations) = super::super::resolver::resolve_and_annotate(&mut parsed);
    assert!(errors.is_empty(), "{errors:?}");
    let (arc, _) = crate::partial_compiler::compile(src, &parsed, &parsed, &d.join("entry_native.ar"), &annotations, crate::build_target::Target::HOST).unwrap();
    let native = crate::partial_compiler::load_tlc(&arc).unwrap().native;
    let _ = std::fs::remove_dir_all(&d);
    let Some((_, payload)) = native else {
        eprintln!("SKIPPED: clang is not available");
        return;
    };

    let (stmts, mut interp) = prepare(src).unwrap();
    interp
        .begin_entry_native("entry_native", crate::partial_compiler::ModuleNative { payload, module: Some("entry_native".to_string()), file: Some("entry_native.ar".to_string()) }, &stmts)
        .unwrap();
    for stmt in &stmts {
        interp.exec(stmt).unwrap();
    }
    let is_native = |interp: &Interpreter, name: &str| match interp.get_val(name) {
        Some(Value::Function(f)) => f.native.get().is_some(),
        other => panic!("{name} is not a function: {}", other.is_some()),
    };
    assert_eq!((is_native(&interp, "plain"), is_native(&interp, "decorated")), (true, false));
    assert!(matches!(interp.get_val("r"), Some(Value::Int(242))));
}

/// 単独で動くプログラム（`native_required`）は、入口の `.arc` の DLL を開けなければ VM へ回らずエラーにする（full_compile_plan.md 2-4）。
/// そうでなければ、本体は VM で走る。
#[cfg(not(feature = "editor"))]
#[test]
fn a_standalone_entry_stops_when_its_dll_cannot_be_loaded() {
    let broken = || crate::partial_compiler::ModuleNative {
        payload: crate::partial_compiler::NativePayload::Dll(b"not a dll".to_vec()),
        module: Some("broken".to_string()),
        file: Some("broken.ar".to_string()),
    };
    let (_, mut interp) = prepare("let x = 1\n").unwrap();
    assert_eq!(interp.begin_entry_native("broken", broken(), &[]), Ok(()));
    interp.native_required = true;
    let e = interp.begin_entry_native("broken", broken(), &[]).unwrap_err();
    // 形の分からない機械語は、読み込む前に見分ける（full_compile_plan.md 7-4）
    let why = "its native code is not a file this arrow knows (not PE, ELF or Mach-O)";
    assert!(e.starts_with(&format!("NativeLoadError: cannot load the compiled code of 'broken.ar': {why}")), "{e}");
}
