use super::*;
use crate::interpreter::{Scope, Var};

/// 番号は生成コード（`.arc`）に焼き込まれる。並べ替え・欠番があれば、古い `.arc` が別の組み込みを呼ぶ。
#[test]
fn builtin_numbers_are_stable() {
    let pinned = [
        (1, "int"),
        (2, "float"),
        (3, "str"),
        (4, "bool"),
        (5, "len"),
        (6, "abs"),
        (7, "min"),
        (8, "max"),
        (9, "ord"),
        (10, "chr"),
        (11, "format"),
        (12, "sqrt"),
        (13, "sorted"),
    ];
    let now: Vec<(i32, &str)> = FastBuiltin::ALL.iter().map(|b| (*b as i32, b.name())).collect();
    assert_eq!(now, pinned, "append only");
    for b in FastBuiltin::ALL {
        assert_eq!(FastBuiltin::from_name(b.name()), b);
        assert_eq!(FastBuiltin::from_code(b as i32), Some(b));
        // 名前の入口が扱う名前であること（番号の経路が `None` を返したら必ずそちらへ行く）
        assert!(
            b.is_type() || crate::vm::compiler::VM_BUILTIN_NAMES.contains(&b.name()),
            "{} has no entry by name",
            b.name()
        );
    }
    for code in [-1, 0, 14, i32::MAX] {
        assert_eq!(FastBuiltin::from_code(code), None);
    }
    assert_eq!(FastBuiltin::from_name("reversed"), FastBuiltin::Other);
}

/// 大域に同名の束縛があれば番号では呼ばない。組み込み自身の登録では立たない。
#[test]
fn a_binding_of_the_same_name_is_noticed() {
    let interp = Interpreter::new();
    for b in FastBuiltin::ALL {
        assert!(!interp.fast_builtin_is_shadowed(b), "{} is not bound by the user", b.name());
    }
    for b in FastBuiltin::ALL {
        let mut scope = Scope::default();
        scope.insert("other".to_string(), Var::Immutable(Value::Int(1)));
        scope.insert(b.name().to_string(), Var::Immutable(Value::Type(b.name().to_string())));
        assert_eq!(scope.shadowed_builtins(), 0, "the registration of {}", b.name());
        scope.insert(b.name().to_string(), Var::Immutable(Value::Int(1)));
        assert_eq!(scope.shadowed_builtins(), b.bit(), "{}", b.name());
        // 後から同じ名前の型へ戻しても立ったまま（名前の入口が改めて判定する）
        scope.insert(b.name().to_string(), Var::Immutable(Value::Type(b.name().to_string())));
        assert_eq!(scope.shadowed_builtins(), b.bit());
    }
    // 別の型の値・書き換えられる束縛
    let mut scope = Scope::default();
    scope.insert("int".to_string(), Var::Immutable(Value::Type("str".to_string())));
    scope.insert("len".to_string(), Var::Mutable(Value::Type("len".to_string())));
    assert_eq!(scope.shadowed_builtins(), FastBuiltin::Int.bit() | FastBuiltin::Len.bit());
}

#[test]
fn int_text_is_the_decimal_text() {
    for n in [0, 1, -1, 9, 10, -10, 99, 100, 1_234_567_890, i64::MAX, i64::MIN, i64::MIN + 1] {
        assert_eq!(&*int_text(n), n.to_string());
    }
}

/// 小数の文字列: 最短の数字列を CPython の規則で並べたもの（途中の `String` を作らない版が、作る版と同じ）。
#[test]
fn float_text_is_the_python_repr() {
    fn reference(f: f64) -> String {
        if f.is_nan() {
            return "nan".to_string();
        }
        if f.is_infinite() {
            return if f > 0.0 { "inf" } else { "-inf" }.to_string();
        }
        let sci = format!("{:e}", f.abs());
        let (mant, exp) = sci.split_once('e').unwrap();
        let exp: i32 = exp.parse().unwrap();
        let digits: String = mant.chars().filter(|c| *c != '.').collect();
        let decpt = exp + 1;
        let mut out = String::new();
        if f.is_sign_negative() {
            out.push('-');
        }
        if decpt <= -4 || decpt > 16 {
            out.push_str(&digits[..1]);
            if digits.len() > 1 {
                out.push('.');
                out.push_str(&digits[1..]);
            }
            out.push_str(&format!("e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs()));
        } else if decpt <= 0 {
            out.push_str("0.");
            out.push_str(&"0".repeat((-decpt) as usize));
            out.push_str(&digits);
        } else if (decpt as usize) < digits.len() {
            out.push_str(&digits[..decpt as usize]);
            out.push('.');
            out.push_str(&digits[decpt as usize..]);
        } else {
            out.push_str(&digits);
            out.push_str(&"0".repeat(decpt as usize - digits.len()));
            out.push_str(".0");
        }
        out
    }
    let mut values = vec![
        0.0, -0.0, 1.0, -1.0, 0.1, 0.5, 100.0, 1e15, 1e16, 1e17, 123456789012345680.0, 0.0001, 0.00001, 1.5e-5, 1e-300, 5e-324,
        -2.2250738585072014e-308, f64::MAX, f64::MIN, f64::EPSILON, f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 9007199254740993.0,
        0.1 + 0.2, 1.0 / 3.0, -12345.678901234567,
    ];
    // 桁数と指数のいろいろな組
    let mut bits = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..20_000 {
        bits = bits.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        values.push(f64::from_bits(bits));
        values.push((bits >> 40) as f64 / 1000.0);
    }
    for f in values {
        assert_eq!(&*float_text(f), reference(f), "{f:e}");
        assert_eq!(crate::interpreter::ops::py_float_repr(f), reference(f));
    }
    // complex の成分は `.0` を付けない
    assert_eq!(crate::interpreter::ops::py_float_fmt(2.0, false), "2");
}

/// `min` / `max` の高速パスは `py_min_max`（高速パスを通らない）と同じ値。NaN・同じ値・混ざった型も。
#[test]
fn fast_min_max_agrees_with_the_general_one() {
    use crate::ast::ListElemKind;
    let mut interp = Interpreter::new();
    let nan = f64::NAN;
    let cases: Vec<Vec<Value>> = vec![
        vec![Value::Int(3), Value::Int(1), Value::Int(2)],
        vec![Value::Int(3), Value::Int(3)],
        vec![Value::Float(1.5), Value::Float(-2.5), Value::Float(9.0)],
        vec![Value::Float(0.0), Value::Float(-0.0)],
        vec![Value::Float(-0.0), Value::Float(0.0)],
        vec![Value::Float(nan), Value::Float(1.0)],
        vec![Value::Float(1.0), Value::Float(nan), Value::Float(0.5)],
        vec![Value::Int(i64::MIN), Value::Int(i64::MAX)],
    ];
    let same = |a: &Value, b: &Value| match (a, b) {
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        _ => false,
    };
    for args in cases {
        for id in [FastBuiltin::Min, FastBuiltin::Max] {
            let want = interp.py_min_max(args.clone(), Vec::new(), id == FastBuiltin::Max).unwrap();
            let got = interp.builtin_fast(id, &args).expect("numbers of one type");
            assert!(same(&got, &want), "{id:?}: {got:?} / {want:?}");
            // 引数 1 つの形（並びを回す）
            let list = Value::List(crate::interpreter::ListRef::new(args.clone()));
            let got = interp.builtin_fast(id, std::slice::from_ref(&list)).expect("a list of numbers");
            assert!(same(&got, &want));
            // 数の配列の `list`（object_memory_plan.md 4-5）
            let kind = if matches!(args[0], Value::Int(_)) { ListElemKind::I64 } else { ListElemKind::F64 };
            let data = crate::interpreter::ListData::packed(args.clone(), kind);
            assert_eq!(data.kind(), kind);
            let list = Value::List(crate::interpreter::ListRef::from_data(data));
            let got = interp.builtin_fast(id, std::slice::from_ref(&list)).expect("an array of numbers");
            assert!(same(&got, &want), "{id:?} of {list:?}: {got:?}");
        }
    }
    // 結果をここで決めない形
    for args in [
        vec![],
        vec![Value::Int(1), Value::Float(2.0)],
        vec![Value::Float(1.0), Value::Int(2)],
        vec![Value::str("a"), Value::str("b")],
        vec![Value::Bool(true), Value::Int(2)],
        vec![Value::List(crate::interpreter::ListRef::new(Vec::new()))],
    ] {
        assert!(interp.builtin_fast(FastBuiltin::Min, &args).is_none(), "{args:?}");
    }
    // `min` / `max` のほかは引数 1 つだけ
    for id in FastBuiltin::ALL {
        if !matches!(id, FastBuiltin::Min | FastBuiltin::Max) {
            assert!(interp.builtin_fast(id, &[Value::Int(1), Value::Int(2)]).is_none(), "{id:?}");
        }
        assert!(interp.builtin_fast(id, &[]).is_none(), "{id:?}");
    }
}

/// 変換の結果と、エラーになる値（高速パスは決めない）。
#[test]
fn conversions() {
    let interp = Interpreter::new();
    let int = |v: Value| match interp.builtin_fast(FastBuiltin::Int, &[v]) {
        Some(Value::Int(n)) => Some(n),
        None => None,
        other => panic!("{other:?}"),
    };
    assert_eq!(int(Value::Float(-2.9)), Some(-2));
    assert_eq!(int(Value::Float(f64::NAN)), Some(0));
    assert_eq!(int(Value::Float(1e300)), Some(i64::MAX));
    assert_eq!(int(Value::Float(f64::NEG_INFINITY)), Some(i64::MIN));
    assert_eq!(int(Value::Bool(true)), Some(1));
    assert_eq!(int(Value::str(" -42\n")), Some(-42));
    assert_eq!(int(Value::str("1.5")), None);
    assert_eq!(int(Value::str("")), None);
    assert_eq!(int(Value::None), None);
    let float = |v: Value| match interp.builtin_fast(FastBuiltin::Float, &[v]) {
        Some(Value::Float(f)) => Some(f),
        None => None,
        other => panic!("{other:?}"),
    };
    assert_eq!(float(Value::Int(3)), Some(3.0));
    assert_eq!(float(Value::Bool(false)), Some(0.0));
    assert_eq!(float(Value::str(" 1e3 ")), Some(1000.0));
    assert_eq!(float(Value::str("x")), None);
    assert!(float(Value::str("nan")).is_some_and(f64::is_nan));
    let text = |v: Value| match interp.builtin_fast(FastBuiltin::Str, std::slice::from_ref(&v)) {
        Some(Value::Str(s)) => {
            assert_eq!(*s, interp.display(&v));
            Some(s.to_string())
        }
        None => None,
        other => panic!("{other:?}"),
    };
    for v in [Value::Int(-7), Value::Float(2.5), Value::Bool(true), Value::Bool(false), Value::None, Value::str("é")] {
        assert!(text(v).is_some());
    }
    assert_eq!(text(Value::List(crate::interpreter::ListRef::new(Vec::new()))), None);
    assert_eq!(int(Value::UInt(1)), None, "left to the entry by name");
}
