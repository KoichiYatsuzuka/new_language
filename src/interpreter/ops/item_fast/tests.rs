use super::*;
use std::rc::Rc;
use crate::ast::BinOp;
use crate::interpreter::DictData;
use std::cell::RefCell;

fn list(items: Vec<Value>) -> Value {
    Value::List(crate::interpreter::ListRef::new(items))
}

/// 高速パスの有無で答えが割れやすい値（数の種類違い・同じ大きさの数・文字列・容器）。
fn values() -> Vec<Value> {
    vec![
        Value::Int(0),
        Value::Int(1),
        Value::Int(-1),
        Value::Int(i64::MIN),
        Value::Int(1 << 53),
        Value::Int((1 << 53) + 1),
        Value::UInt(1),
        Value::UInt(u64::MAX),
        Value::Float(1.0),
        Value::Float(-0.0),
        Value::Float(0.5),
        Value::Float((1u64 << 53) as f64),
        Value::Float(f64::NAN),
        Value::Bool(true),
        Value::Bool(false),
        Value::None,
        Value::str(""),
        Value::str("a"),
        Value::str("ab"),
        Value::str("1"),
        Value::Bytes(b"a".to_vec().into()),
        list(vec![Value::Int(1)]),
        Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(vec![Value::Int(1)]))),
    ]
}

/// `==` の高速パスは、今までの入口（`apply_binop_dyn`）と同じ答え（speed_plan.md 3-14）: 値の種類の総当たりと、インスタンス
/// （演算子のメソッドなし・あり）・enum のメンバー（同じ enum の同じ値・違う値、違う enum）。
#[test]
fn eq_fast_agrees_with_the_entry() {
    use crate::interpreter::value::ClassPtr;
    let mut interp = Interpreter::new();
    let instance = |class: &Rc<ClassValue>| Value::Instance(crate::interpreter::InstRef::new(crate::interpreter::InstanceData::new_empty(class.clone(), 0)));
    let plain_class = Rc::new(ClassValue::synthetic("Plain", ClassPtr::new_user("Plain")));
    let mut all = values();
    all.extend([instance(&plain_class), instance(&plain_class)]);
    all.push(Value::Set(crate::interpreter::SetRef::new(vec![Value::Int(1)].into())));
    let ran = crate::interpreter::tests::run_interp(
        "enum First:
    A
    B
enum Second:
    A
class Eq:
    mut n: int
    fn __eq__(self, let other: Any) -> bool:
        return True
let ms: list[Any] = [First.A, First.B, Second.A]
let e = Eq(1)
",
    );
    let Some(Value::List(members)) = ran.get_val("ms") else { panic!("ms") };
    all.extend(members.borrow().iter_values());
    let mut decided = 0;
    for a in &all {
        for b in &all {
            let slow = interp.apply_binop_dyn(&BinOp::Eq, a.clone(), b.clone()).unwrap();
            if let Some(eq) = eq_fast(a, b) {
                assert!(matches!(slow, Value::Bool(s) if s == eq), "{a:?} == {b:?}: {eq}, {slow:?}");
                decided += 1;
            }
        }
    }
    assert!(decided > 150, "the fast path is used ({decided})");
    // `None` と比べるインスタンスも、演算子のメソッドがあればメソッドへ
    assert_eq!(eq_fast(&instance(&plain_class), &Value::None), Some(false));
    let e = ran.get_val("e").unwrap();
    for other in [Value::None, Value::Int(1), e.clone()] {
        assert_eq!((eq_fast(&e, &other), eq_fast(&other, &e)), (None, None), "{other:?}");
    }
}

/// `in` の高速パスは、要素を順に比べた答え（`contains_eq`）・辞書の汎用の経路と同じ。
#[test]
fn contains_fast_agrees_with_the_entry() {
    use crate::ast::ListElemKind;
    let interp = Interpreter::new();
    let all = values();
    let mut decided = 0;
    let mut packed = 0;
    for needle in &all {
        for n in 0..all.len() {
            // 1 要素と、後ろの全部
            for items in [vec![all[n].clone()], all[n..].to_vec()] {
                let slow = interp.contains_eq(&items, needle).unwrap();
                let hays = [
                    list(items.clone()),
                    Value::Set(crate::interpreter::SetRef::new(items.clone().into())),
                    Value::FrozenSet(crate::interpreter::ShRc::new(items.clone().into())),
                    Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(items.clone()))),
                ];
                // 数・ポインタの配列の `list` は、`Value` の配列の `list` と同じ答え（object_memory_plan.md 4-5）。要素が全部入る種類だけ詰まる。
                // インスタンスの配列は、要素があれば今までの入口に任せる
                for kind in [ListElemKind::F64, ListElemKind::I64, ListElemKind::Obj] {
                    let data = crate::interpreter::ListData::packed(items.clone(), kind);
                    packed += usize::from(data.kind() == kind);
                    let hay = Value::List(crate::interpreter::ListRef::from_data(data));
                    assert_eq!(contains_fast(&hay, KeyRef::of(needle)), contains_fast(&hays[0], KeyRef::of(needle)), "{needle:?} in {hay:?}");
                    let entry = interp.apply_binop(&BinOp::In, needle.clone(), hay.clone()).unwrap();
                    assert!(matches!(entry, Value::Bool(b) if b == slow), "{needle:?} in {hay:?}");
                }
                for hay in &hays {
                    // 展開する形（コンパイル済みのコールバック・2-35）も同じ答え
                    assert_eq!(contains_fast_inline(hay, KeyRef::of(needle)), contains_fast(hay, KeyRef::of(needle)));
                    if let Some(found) = contains_fast(hay, KeyRef::of(needle)) {
                        assert_eq!(found, slow, "{needle:?} in {hay:?}");
                        decided += 1;
                    }
                }
            }
        }
        for hay in ["", "a", "xaby", "1"] {
            assert_eq!(contains_fast_inline(&Value::str(hay), KeyRef::of(needle)), contains_fast(&Value::str(hay), KeyRef::of(needle)));
            if let Some(found) = contains_fast(&Value::str(hay), KeyRef::of(needle)) {
                let slow = interp.apply_binop(&BinOp::In, needle.clone(), Value::str(hay)).unwrap();
                assert!(matches!(slow, Value::Bool(b) if b == found), "{needle:?} in {hay:?}");
                decided += 1;
            }
        }
    }
    assert!(decided > 2000, "the fast path is used ({decided})");
    assert!(packed > 100, "number arrays are tried ({packed})");
    assert_eq!(contains_fast(&Value::Int(1), KeyRef::Int(1)), None);
    assert_eq!(any_equal(&[list(vec![]), Value::Int(1)], KeyRef::Int(1)), None, "containers are left to the entry");
    assert_eq!(any_equal(&[Value::Int(1), list(vec![])], KeyRef::Int(1)), Some(true), "found before it");
}

/// 文字列の部分列（speed_plan.md 2-31）は `str::contains` と同じ答え: 短い文字列（先頭と末尾のバイトで当たりを付ける）・64 バイトの
/// 境目・長い文字列・非 ASCII。針はそれぞれの部分列の全部と、その 1 バイトを変えたもの・長いもの。
#[test]
fn str_contains_agrees_with_std() {
    let long = "x".repeat(70) + "end";
    let at64 = "y".repeat(61) + "abc";
    let at65 = "y".repeat(62) + "abc";
    let hays = ["", "a", "ab", "aaaab", "abcd", "the quick brown fox", "日本語のテキスト", "héllo wörld", &long, &at64, &at65];
    let mut checked = 0;
    for hay in hays {
        let mut needles: Vec<String> = vec![String::new(), "Z".into(), "ënd".into(), format!("{hay}!"), format!("!{hay}")];
        for (i, _) in hay.char_indices() {
            for (j, _) in hay[i..].char_indices().skip(1).chain([(hay.len() - i, ' ')]) {
                let sub = &hay[i..i + j];
                needles.push(sub.to_string());
                // 間の 1 文字を変える（先頭と末尾は同じまま）
                let mut cs: Vec<char> = sub.chars().collect();
                if cs.len() >= 3 {
                    cs[1] = if cs[1] == 'q' { 'r' } else { 'q' };
                    needles.push(cs.into_iter().collect());
                }
            }
        }
        for n in &needles {
            assert_eq!(str_contains(hay, n), hay.contains(n.as_str()), "{n:?} in {hay:?}");
            checked += 1;
        }
    }
    assert!(checked > 5000, "{checked}");
}

/// 短い文字列の等しさ（speed_plan.md 2-35・16 バイトまでは 8 バイトずつ比べる）は `==` と同じ答え: 長さ 0〜24 のすべての長さで、同じ文字列・
/// 1 バイトずつ違う文字列（どの位置も）・長さの違う文字列・非 ASCII。
#[test]
fn text_eq_agrees_with_std() {
    let base: String = "abcdefghijklmnopqrstuvwx".into();
    let mut checked = 0;
    for n in 0..=base.len() {
        let a = &base[..n];
        assert!(text_eq(a, &a.to_string()), "{a:?}");
        for i in 0..n {
            let mut b = a.as_bytes().to_vec();
            b[i] = b'Z';
            let b = String::from_utf8(b).unwrap();
            assert!(!text_eq(a, &b) && !text_eq(&b, a), "{a:?} / {b:?}");
            checked += 1;
        }
        for m in 0..=base.len() {
            assert_eq!(text_eq(a, &base[..m]), n == m, "{n} / {m}");
        }
    }
    for (a, b) in [("日本", "日本"), ("日本", "日米"), ("héllo", "hello"), ("ab", "ab\0"), ("\0\0\0\0\0", "\0\0\0\0\0")] {
        assert_eq!(text_eq(a, b), a == b, "{a:?} / {b:?}");
    }
    assert!(checked > 250, "{checked}");
    // 辞書のキーの照合（小さい辞書は前から比べる）: 長さの同じキーが並ぶ。引く文字列は別の領域（ポインタでは一致しない）
    for n in [1usize, 3, 4, 7, 8, 9, 16, 17] {
        let names: Vec<String> = (0..n).map(|i| format!("{}{}", &base[..n - 1], (b'A' + i as u8) as char)).collect();
        let keys: Vec<Value> = names.iter().map(|s| Value::str(s.clone())).collect();
        let d = dict_of(&keys);
        for (i, name) in names.iter().enumerate() {
            let probe = name.clone();
            assert_eq!(d.borrow().find_simple(KeyRef::Str(&probe)), Some(Some(i)), "{probe:?}");
            assert_eq!(contains_fast_inline(&Value::Dict(d.clone()), KeyRef::Str(&probe)), Some(true));
        }
        let missing = format!("{}z", &base[..n - 1]);
        assert_eq!(d.borrow().find_simple(KeyRef::Str(&missing)), Some(None), "{missing:?}");
    }
}

fn dict_of(keys: &[Value]) -> crate::interpreter::DictRef {
    let mut d = DictData::new("Any".into(), "Any".into());
    for (i, k) in keys.iter().enumerate() {
        Interpreter::dict_set_pure(&mut d, k.clone(), Value::Int(i as i64)).unwrap();
    }
    crate::interpreter::DictRef::new(d)
}

/// 辞書は、小さくても大きくても、整数・文字列のキーを型厳密に引く。複製・取り除きの後も同じ。
#[test]
fn simple_keys_are_found_strictly_in_dicts_of_every_size() {
    let keys: Vec<Value> = values()
        .into_iter()
        .filter(|k| DictData::reject_key(k).is_none())
        .collect();
    for extra in [0usize, 1, 7, 8, 9, 30, 300] {
        let mut all: Vec<Value> = (0..extra as i64).flat_map(|i| [Value::Int(1000 + i), Value::str(format!("pad{i}"))]).collect();
        all.extend(keys.iter().cloned());
        for n in [0, 1, all.len() / 2, all.len()] {
            let d = dict_of(&all[..n]);
            for (i, k) in all.iter().enumerate() {
                let got = d.borrow().find_simple(KeyRef::of(k));
                assert_eq!(d.borrow().find_simple_inline(KeyRef::of(k)), got, "{k:?} (the inlined form, 2-35)");
                let simple = matches!(k, Value::Int(_) | Value::Str(_));
                assert_eq!(got, simple.then_some((i < n).then_some(i)), "{k:?} of {n} (+{extra})");
            }
            let copy = Rc::new(RefCell::new(Interpreter::dict_copy_with(&d.borrow(), Value::clone, Value::clone)));
            assert!(all[..n].iter().all(|k| copy.borrow().find_simple(KeyRef::of(k)) != Some(None)));
        }
        // 先頭を取り除くと、残りの位置がずれる
        let d = dict_of(&all);
        d.borrow_mut().remove_at(0);
        assert_eq!(d.borrow().find_simple(KeyRef::of(&all[1])).flatten(), matches!(all[1], Value::Int(_) | Value::Str(_)).then_some(0));
    }
    // 1 つのハッシュの入口（`simple_hash`）を、全部の経路が使う
    let mut interp = Interpreter::new();
    for k in [Value::Int(5), Value::str("k")] {
        let h = Interpreter::simple_hash(&k).unwrap();
        assert_eq!(Interpreter::default_hash(&k).unwrap(), h);
        assert_eq!(interp.hash_value(&k).unwrap(), h);
    }
}

/// 添字の読み・書きの高速パスは `eval_subscript` / `eval_setitem` と同じ。決めない形は何もしない。
#[test]
fn items_agree_with_the_entry() {
    let mut interp = Interpreter::new();
    let dict = Value::Dict(dict_of(&[Value::Int(1), Value::str("a"), Value::Float(1.0)]));
    let objs = [
        list(vec![Value::Int(10), Value::str("x"), Value::Float(2.5)]),
        list(vec![]),
        Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(vec![Value::Int(1), Value::str("t")]))),
        dict,
        Value::str("héy"),
        Value::Int(3),
    ];
    let keys: Vec<Value> = (-5..5).map(Value::Int).chain([Value::str("a"), Value::str("z"), Value::Float(1.0), Value::None]).collect();
    let text = |v: &Value| format!("{v:?}");
    for obj in &objs {
        for key in &keys {
            let slow = interp.eval_subscript(obj.clone(), key.clone());
            if let Some(v) = item_fast(obj, KeyRef::of(key), Value::clone) {
                assert_eq!(text(&v), text(&slow.unwrap()), "{obj:?}[{key:?}]");
            }
            // 書き込みは、同じ中身のコピーの 2 つへ
            let (a, b) = (Interpreter::deep_copy_value(obj.clone()), Interpreter::deep_copy_value(obj.clone()));
            let value = list(vec![Value::Int(7)]);
            match interp.set_item_fast(&a, key, value.clone()) {
                Ok(()) => {
                    interp.eval_setitem(b.clone(), key.clone(), value.clone()).unwrap();
                    assert_eq!(text(&a), text(&b), "{obj:?}[{key:?}] = ..");
                    // 格納した値は写し
                    if let Value::List(v) = &value {
                        v.borrow_mut().push(Value::Int(8));
                    }
                    assert_eq!(text(&a), text(&b));
                }
                Err(v) => {
                    assert_eq!(text(&v), text(&value), "the value comes back");
                    assert_eq!(text(&a), text(obj), "nothing is stored");
                }
            }
        }
    }
    // 型つきの辞書は、値の型が違えば入口へ（入口が TypeError にする）
    let mut d = DictData::new("str".into(), "int".into());
    Interpreter::dict_set_pure(&mut d, Value::str("k"), Value::Int(1)).unwrap();
    let d = Value::Dict(crate::interpreter::DictRef::new(d));
    assert!(interp.set_item_fast(&d, &Value::str("k"), Value::str("no")).is_err());
    assert!(interp.set_item_fast(&d, &Value::str("k"), Value::Int(2)).is_ok());
    assert!(interp.set_item_fast(&d, &Value::str("new"), Value::Int(2)).is_err(), "new keys are left to the entry");
    // 自分自身の格納（借用の外で写す）
    let xs = list(vec![Value::Int(1)]);
    assert!(interp.set_item_fast(&xs, &Value::Int(0), xs.clone()).is_ok());
    assert_eq!(text(&xs), text(&list(vec![list(vec![Value::Int(1)])])));
}

/// 文字列の添字は、文字を並べて取り出した答えと同じ（負の番号・ASCII でない文字・範囲外）。
#[test]
fn characters_of_strings() {
    for s in ["", "a", "abc", "héllo", "日本語", "ab日", "\u{0}x\u{7f}\u{80}", "👍a"] {
        let chars: Vec<char> = s.chars().collect();
        let n = chars.len() as i64;
        for i in -n - 2..n + 2 {
            let at = if i < 0 { i + n } else { i };
            let expected = (0..n).contains(&at).then(|| chars[at as usize].to_string());
            assert_eq!(char_at(s, i).as_deref(), expected.as_deref(), "{s:?}[{i}]");
        }
        assert_eq!(char_at(s, i64::MIN), None);
        assert_eq!(char_at(s, i64::MAX), None);
    }
}

/// 演算子のメソッドの一覧は、演算の振り分け（`dunder_pair`）の名前の全部（フラグが欠けると、`==` がメソッドを呼ばない）。
#[test]
fn operator_methods_cover_every_operator() {
    use crate::interpreter::ops::OPERATOR_METHODS;
    use BinOp::*;
    let ops = [
        Add, Sub, Mul, Div, FloorDiv, Mod, Pow, BitAnd, BitOr, BitXor, LShift, RShift, Eq, NotEq, Lt, Gt, LtEq, GtEq, RefEq, And, Or, In, NotIn,
    ];
    let mut names: Vec<&str> = ops.iter().filter_map(BinOp::dunder_pair).flat_map(|(f, r)| [f, r]).collect();
    names.sort_unstable();
    names.dedup();
    let mut listed = OPERATOR_METHODS.to_vec();
    listed.sort_unstable();
    assert_eq!(names, listed);
}

/// enum のメンバーの比較・クラスの `const` の読みの高速パスは、今までの入口と同じ。
#[test]
fn enum_members_and_class_constants_agree_with_the_entry() {
    let src = "enum Color:\n    RED = 1\n    BLUE = 3\n    AGAIN = 3\n\
               enum Other:\n    RED = 1\n\
               class C:\n    mut n: int\n    const K: int = 7\n    const L: list[int] = [1]\n    fn __eq__(let self, let o: Any) -> bool:\n        return True\n";
    let tokens = crate::lexer::Lexer::new(src, "").tokenize();
    let mut stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("parse error");
    let (errors, _, _) = crate::interpreter::resolver::resolve_and_annotate(&mut stmts);
    assert!(errors.is_empty(), "{errors:?}");
    let mut interp = Interpreter::new();
    for s in &stmts {
        interp.exec(s).unwrap();
    }
    let class = |interp: &Interpreter, name: &str| match interp.get_val(name) {
        Some(Value::Class(c)) => c,
        other => panic!("{other:?}"),
    };
    let (color, other, c) = (class(&interp, "Color"), class(&interp, "Other"), class(&interp, "C"));
    let mut members = Vec::new();
    for (cls, names) in [(&color, vec!["RED", "BLUE", "AGAIN", "NONE", "__name__", "name"]), (&other, vec!["RED"]), (&c, vec!["K", "L", "n", "name"])] {
        for name in names {
            let slow = interp.get_attr_val(Value::Class(cls.clone()), name, None);
            if let Some(v) = class_member_fast(cls, name) {
                assert_eq!(format!("{v:?}"), format!("{:?}", slow.unwrap()), "{name}");
                members.push(v);
            }
        }
    }
    assert_eq!(members.len(), 6, "RED, BLUE, AGAIN, RED, K, L");
    members.push(interp.instantiate_evaled((c.clone()).rc().clone(), vec![(None, Value::Int(1), true)]).unwrap());
    members.push(Interpreter::deep_copy_value(members[0].clone()));
    let mut decided = 0;
    for a in &members {
        for b in &members {
            let (Value::Instance(x), Value::Instance(y)) = (a, b) else { continue };
            if let Some(eq) = enum_eq_fast(x, y) {
                assert_eq!(eq, interp.values_eq(a, b).unwrap(), "{a:?} == {b:?}");
                decided += 1;
            }
        }
    }
    assert!(decided >= 16, "members of one enum are decided ({decided})");
    // 書くために借りている間は決めない（読みの数を足さずに借りる形でも・object_memory_plan.md 4-5）
    let inst = |v: &Value| match Interpreter::deep_copy_value(v.clone()) {
        Value::Instance(r) => r,
        other => panic!("{other:?}"),
    };
    let (held, differs) = (inst(&members[0]), inst(&members[1]));
    assert_eq!(enum_eq_fast(&held, &differs), Some(false));
    {
        let _writing = held.try_borrow_mut().ok().expect("nobody borrows it");
        assert_eq!((enum_eq_fast(&held, &differs), enum_eq_fast(&differs, &held)), (None, None));
    }
    assert_eq!(enum_eq_fast(&held, &inst(&members[0])), Some(true));
    let Value::Instance(user) = &members[6] else { panic!() };
    assert_eq!(enum_eq_fast(user, user), None, "classes with __eq__ are left to the entry");
}

/// set の索引（speed_plan.md 2-19）: 索引で引いた答えが、前から比べた答えと同じ（数の種類違い・`-0.0`・NaN・大きな整数・
/// 消した後・足した後・表の作り直しをまたいで）。
#[test]
fn set_index_agrees_with_scanning() {
    use crate::interpreter::SetData;
    let interp = Interpreter::new();
    let mut base: Vec<Value> = Vec::new();
    for i in 0..40 {
        base.push(Value::Int(i * 3 - 20));
        base.push(Value::str(format!("s{i}")));
    }
    base.extend([
        Value::Float(0.5),
        Value::Float(-0.0),
        Value::Float(f64::NAN),
        Value::Int(i64::MAX),
        Value::Int((1 << 53) + 1),
        Value::Float(1e300),
    ]);
    let needles: Vec<Value> = [
        Value::Int(1),
        Value::Int(-20),
        Value::Float(-20.0),
        Value::Float(1.0),
        Value::Float(0.0),
        Value::Int(0),
        Value::Float(f64::NAN),
        Value::Float(i64::MAX as f64),
        Value::Float((1u64 << 53) as f64),
        Value::Int(1 << 53),
        Value::str("s7"),
        Value::str("s99"),
        Value::Bool(true),
        Value::None,
        Value::Float(0.5),
    ]
    .into();
    let check = |set: &SetData, what: &str| {
        for n in &needles {
            let slow = interp.contains_eq(set, n).unwrap();
            assert_eq!(interp.set_contains(set, n).unwrap(), slow, "{what}: {n:?}");
            if let Some(fast) = set_any_equal(set, KeyRef::of(n)) {
                assert_eq!(fast, slow, "{what} (fast): {n:?}");
            }
        }
    };
    let mut set: SetData = base.clone().into();
    check(&set, "built");
    // 消す（索引を捨てる）・足す（索引を保つ・表を作り直す）
    set.retain(|v| !matches!(v, Value::Int(n) if n % 2 == 0));
    check(&set, "after removing");
    for i in 0..200 {
        let v = Value::Int(1000 + i);
        if !interp.set_contains(&set, &v).unwrap() {
            set.push_new(v);
        }
    }
    check(&set, "after adding");
    assert!(interp.set_contains(&set, &Value::Float(1100.0)).unwrap());
    // 数と文字列でない要素が入ると、前から比べる
    set.push_new(Value::Bool(false));
    check(&set, "with a bool");
    assert!(interp.set_contains(&set, &Value::Bool(false)).unwrap());
}
