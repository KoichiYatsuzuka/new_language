// meta_expand/tests/meta_members.rs — 名前の表（`type_check::meta_members`）が、実行時に取れる値と合うこと（metafn_env_plan.md 2-1）。

use super::*;
use crate::interpreter::value::{meta_method, project};
use crate::type_check::meta_members::{MetaAccess, MetaMember, MetaType, META_MEMBERS};
use crate::type_check::MetaKind;

/// 種別ごとの宣言。クラスの種別は、クラスと enum で取れるものが違う（`.fields` / `.variants`）ので両方を置く。
const SAMPLES: &str = concat!(
    "trait Named:\n",
    "    let name: str\n",
    "enum Color:\n",
    "    Red\n",
    "class Box[T: Named](Named):\n",
    "    mut x: int = 1\n",
    "    fn at<|K: int|>(self, let i: int = 0, let ...: int) {0 <= i} -> int:\n",
    "        return i\n",
    "let count: int = 1\n",
    "new_type Meter: float\n",
);

fn type_matches(v: &Value, ty: MetaType) -> bool {
    match (ty, v) {
        (MetaType::Str, Value::Str(_)) | (MetaType::Int, Value::Int(_)) | (MetaType::Bool, Value::Bool(_)) => true,
        (MetaType::Code, Value::Code(_)) | (MetaType::Type | MetaType::OptionType, Value::Type(_)) | (MetaType::OptionType | MetaType::OptionCode, Value::None) => true,
        (MetaType::OptionCode, Value::Code(_)) => true,
        (MetaType::Meta(kind), v) => crate::interpreter::ops::typecheck::runtime_type_name(v) == kind.to_string(),
        (MetaType::Names, Value::List(items)) => items.borrow().iter().all(|v| type_matches(&v, MetaType::Str)),
        (MetaType::Ints, Value::List(items)) => items.borrow().iter().all(|v| type_matches(&v, MetaType::Int)),
        (MetaType::Codes, Value::List(items)) => items.borrow().iter().all(|v| type_matches(&v, MetaType::Code)),
        (MetaType::ListOf(kind), Value::List(items)) => items.borrow().iter().all(|v| type_matches(&v, MetaType::Meta(kind))),
        _ => false,
    }
}

/// メタ情報の値 1 つから、表の行の値を取り出す。`Err` は種別が合わないとき。
fn read(ex: &mut Expander, value: &Value, row: &MetaMember) -> Result<Value, String> {
    match (value, row.access) {
        (Value::Meta(m), MetaAccess::Projection(p)) => project(m, p, &mut ex.interp),
        (Value::Meta(m), MetaAccess::Method(params)) => {
            let args: Vec<Value> = params.iter().map(|_| Value::str("x")).collect();
            meta_method(m, row.name, &args).expect("the method exists")
        }
        (Value::Namespace(ns), MetaAccess::Element) => ns.members.get(row.name).cloned().ok_or_else(|| "missing".to_string()),
        _ => Err("another kind".to_string()),
    }
}

fn kind_of(v: &Value) -> MetaKind {
    let name = crate::interpreter::ops::typecheck::runtime_type_name(v);
    MetaKind::ALL.iter().copied().find(|k| k.to_string() == name).unwrap_or_else(|| panic!("not a meta value: {name}"))
}

/// 見つけた値を種別ごとに集める（列の要素と、その要素の中まで）。
fn collect(ex: &mut Expander, value: Value, found: &mut Vec<Value>) {
    let kind = kind_of(&value);
    found.push(value.clone());
    for row in META_MEMBERS.iter().filter(|r| r.of.contains(&kind)) {
        match (row.ty, read(ex, &value, row)) {
            // `.owner` は元のクラスへ戻る。辿ると終わらないので、値だけ控える
            (MetaType::Meta(_), Ok(v)) if row.name == "owner" => found.push(v),
            (MetaType::Meta(_), Ok(v)) => collect(ex, v, found),
            (MetaType::ListOf(_), Ok(Value::List(items))) => {
                for v in items.borrow().iter() {
                    collect(ex, v.clone(), found);
                }
            }
            _ => {}
        }
    }
}

#[test]
fn the_table_agrees_with_the_values() {
    let tokens = crate::lexer::Lexer::new(SAMPLES, "<samples>").tokenize();
    let stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("parse");
    let mut ex = Expander::new(Default::default(), Default::default());
    let mut found = Vec::new();
    for st in &stmts {
        let name = crate::interpreter::value::MetaValue::name_of(st).expect("a name");
        let value = ex.interp.make_meta_value(&name, std::rc::Rc::new(st.clone()), true, None, None).expect("meta information");
        collect(&mut ex, value, &mut found);
    }
    for kind in MetaKind::ALL {
        let of_kind: Vec<&Value> = found.iter().filter(|v| kind_of(v) == *kind).collect();
        assert!(!of_kind.is_empty(), "no sample of {kind}");
        for row in META_MEMBERS {
            let values: Vec<Value> = of_kind.iter().filter_map(|v| read(&mut ex, v, row).ok()).collect();
            // 要素の名前は、同じ名前の別の行（`meta_param` と `meta_template_param` の `name`）からも読める
            if !row.of.contains(kind) {
                let elsewhere = META_MEMBERS.iter().any(|r| r.name == row.name && r.of.contains(kind));
                assert!(values.is_empty() || elsewhere, "`{}` of {kind} is not in the table", row.name);
                continue;
            }
            assert!(!values.is_empty(), "`{}` of {kind} has no value", row.name);
            for v in &values {
                assert!(type_matches(v, row.ty), "`{}` of {kind} is not {}", row.name, row.ty.to_inferred());
            }
        }
        // 要素の値が、表に無い名前を持たない
        for v in of_kind {
            if let Value::Namespace(ns) = v {
                for name in ns.members.keys() {
                    assert!(META_MEMBERS.iter().any(|r| r.name == name && r.of.contains(kind)), "`{name}` of {kind} is not in the table");
                }
            }
        }
    }
}
