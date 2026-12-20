use super::*;

/// 番号は生成コード（`.arc`）に焼き込まれる。並べ替え・欠番があれば、古い `.arc` が別のメソッドを呼ぶ。
#[test]
fn method_numbers_are_stable() {
    let pinned = [
        (1, "append"),
        (2, "pop"),
        (3, "upper"),
        (4, "lower"),
        (5, "strip"),
        (6, "lstrip"),
        (7, "rstrip"),
        (8, "split"),
        (9, "join"),
        (10, "replace"),
        (11, "startswith"),
        (12, "endswith"),
        (13, "find"),
        (14, "get"),
        (15, "add"),
    ];
    let now: Vec<(i32, &str)> = FastMethod::ALL.iter().map(|m| (*m as i32, m.name())).collect();
    assert_eq!(now, pinned, "append only");
    for m in FastMethod::ALL {
        assert_eq!(FastMethod::from_name(m.name()), m);
        assert_eq!(FastMethod::from_code(m as i32), Some(m));
    }
    for code in [-1, 0, 16] {
        assert_eq!(FastMethod::from_code(code), None);
    }
    assert_eq!(FastMethod::from_name("sort"), FastMethod::Other);
    assert_eq!(FastMethod::from_name(""), FastMethod::Other);
}

fn list(items: Vec<Value>) -> Value {
    Value::List(crate::interpreter::ListRef::new(items))
}

/// 高速パスが決める結果は、名前の入口（高速パスを通らない）と同じ。高速パスが決めない形は引数を変えない。
#[test]
fn fast_methods_agree_with_the_entry_by_name() {
    let mut interp = Interpreter::new();
    let texts = ["", "a", " ab  c ", "a-b--c-", "ÀÉ-é", "日本\u{3000}語", "\tx\n", "Ǆß", "a, b, c"];
    let receivers: Vec<Value> = texts
        .iter()
        .map(|t| Value::str(*t))
        .chain([
            list(vec![]),
            list(vec![Value::Int(1), Value::str("x")]),
            Value::Int(5),
            Value::Bytes(b"ab".to_vec().into()),
        ])
        .collect();
    let s = |t: &str| Value::str(t);
    let args: Vec<Vec<Value>> = vec![
        vec![],
        vec![s("-")],
        vec![s("")],
        vec![s(", ")],
        vec![s("é")],
        vec![s("a")],
        vec![Value::None],
        vec![Value::Int(3)],
        vec![s("-"), s("+")],
        vec![s("--"), s("")],
        vec![s(""), s("_")],
        vec![s("-"), Value::Int(1)],
        vec![s("a"), Value::Int(1)],
        vec![list(vec![s("p"), s("é"), s("")])],
        vec![list(vec![s("p"), Value::Int(2)])],
        vec![list(vec![])],
        vec![s("-"), s("+"), Value::Int(1)],
    ];
    let mut decided = 0;
    for id in FastMethod::ALL {
        for r in &receivers {
            for a in &args {
                // レシーバを書き換えるメソッドのため、それぞれコピーで
                let fresh = |v: &Value| match v {
                    Value::List(items) => list(items.borrow().to_vec()),
                    other => other.clone(),
                };
                let (r1, r2) = (fresh(r), fresh(r));
                let mut given: Vec<Value> = a.iter().map(fresh).collect();
                let got = interp.method_fast(id, &r1, &mut given);
                let evaled = a.iter().map(|v| (None, fresh(v), false)).collect();
                let want = interp.eval_method_call_evaled(r2.clone(), id.name(), evaled);
                match got {
                    Some(v) => {
                        decided += 1;
                        let want = want.unwrap_or_else(|e| panic!("{id:?} of {r1:?} {a:?}: {e}"));
                        assert_eq!(interp.display(&v), interp.display(&want), "{id:?} of {r:?} {a:?}");
                        assert_eq!(interp.type_name(&v), interp.type_name(&want));
                        assert_eq!(interp.display(&r1), interp.display(&r2), "the receiver after {id:?}");
                    }
                    None => {
                        let shown = |vs: &[Value]| vs.iter().map(|v| interp.display(v)).collect::<Vec<_>>();
                        assert_eq!(shown(&given), shown(a), "the arguments are left as they were");
                    }
                }
            }
        }
    }
    assert!(decided > 100, "{decided}");
}

/// `append` の複製の要否は名前の入口と同じ: 誰とも共有していない値は写さず、共有していれば写す。自分自身も追加できる。
#[test]
fn append_copies_what_is_shared() {
    let interp = Interpreter::new();
    let same = |a: &Value, b: &Value| matches!((a, b), (Value::List(p), Value::List(q)) if crate::interpreter::ListRef::ptr_eq(p, q));
    let xs = list(vec![]);
    let last = |xs: &Value| match xs {
        Value::List(items) => items.borrow().to_vec().last().cloned().expect("an element"),
        _ => unreachable!(),
    };
    // 共有していない
    let item = list(vec![Value::Int(1)]);
    let address = |v: &Value| match v {
        Value::List(rc) => rc.addr(),
        _ => unreachable!(),
    };
    let stored = address(&item);
    let mut args = [item];
    assert!(matches!(interp.method_fast(FastMethod::Append, &xs, &mut args), Some(Value::None)));
    assert!(matches!(args[0], Value::None), "the argument is taken");
    assert_eq!(address(&last(&xs)), stored, "the value itself is stored");
    // 共有している
    let shared = list(vec![Value::Int(2)]);
    interp.method_fast(FastMethod::Append, &xs, &mut [shared.clone()]);
    assert!(!same(&last(&xs), &shared), "a copy is stored");
    // 自分自身
    let before = match &xs {
        Value::List(items) => items.borrow().len(),
        _ => unreachable!(),
    };
    interp.method_fast(FastMethod::Append, &xs, &mut [xs.clone()]);
    assert!(!same(&last(&xs), &xs));
    assert!(matches!(&last(&xs), Value::List(inner) if inner.borrow().len() == before));
}
