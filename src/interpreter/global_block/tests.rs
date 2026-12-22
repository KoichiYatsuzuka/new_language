// 置き場のセルの読み書きと、値の持ち手の数の確かめ。

use super::*;
use crate::interpreter::value::ListRef;
use crate::interpreter::{Scope, Var};

fn layout(names: &[&str]) -> Arc<GlobalLayout> {
    GlobalLayout::new(16, names.iter().map(|n| n.to_string()))
}

#[test]
fn cells_hold_and_release_values() {
    let xs = ListRef::new(vec![Value::Int(1)]);
    let value = || Value::List(xs.clone());
    {
        let block = GlobalBlock::new(layout(&["a", "b"]));
        let a = block.cell("a").unwrap();
        assert!(a.declare(value(), true).is_none());
        assert_eq!(xs.strong_count(), 2);
        assert!(matches!(a.get(), Value::List(_)));
        // 差し替えると古い値を手放す
        a.set(Value::Int(3));
        assert_eq!(xs.strong_count(), 1);
        // 宣言し直すと前の値と可変性を返す
        assert!(matches!(a.declare(value(), false), Some((Value::Int(3), true))));
        assert!(!a.is_mutable());
        assert!(block.cell("c").is_none());
        assert!(block.base_of(16).is_some() && block.base_of(8).is_none());
        assert_eq!(xs.strong_count(), 2);
    }
    // 置き場を捨てると値を手放す
    assert_eq!(xs.strong_count(), 1);
}

#[test]
fn scope_puts_listed_names_in_the_block() {
    let mut scope = Scope::default();
    scope.attach_block(layout(&["n", "k"]));
    scope.insert("n".to_string(), Var::new(Value::Int(1), true));
    scope.insert("other".to_string(), Var::new(Value::Int(9), true));
    assert!(matches!(scope.get("n"), Some(Var::Global(_))));
    assert!(matches!(scope.get("other"), Some(Var::Mutable(_))));
    scope.get_mut("n").unwrap().set_value(Value::Int(5));
    assert!(matches!(scope.get("n").unwrap().get_value(), Value::Int(5)));
    // 同じ名前の宣言し直しは前の束縛を返し、同じセルに置く
    let old = scope.insert("n".to_string(), Var::new(Value::Int(7), false));
    assert!(matches!(old, Some(Var::Mutable(Value::Int(5)))));
    assert!(!scope.get("n").unwrap().is_mutable());
}

#[test]
fn a_binding_made_before_the_block_moves_in_when_declared_again() {
    // 組み込み（`len`）と同じ名前の変数: 宣言までは組み込みの束縛のまま、宣言すると置き場に移る
    let mut scope = Scope::default();
    scope.insert("len".to_string(), Var::new(Value::Type("len".to_string()), false));
    scope.attach_block(layout(&["len"]));
    assert!(matches!(scope.get("len"), Some(Var::Immutable(_))));
    let old = scope.insert("len".to_string(), Var::new(Value::Int(1), true));
    assert!(matches!(old, Some(Var::Immutable(Value::Type(_)))));
    assert!(matches!(scope.get("len"), Some(Var::Global(_))));
}

#[test]
fn with_mut_keeps_one_holder() {
    let xs = ListRef::new(vec![Value::Int(1)]);
    let block = GlobalBlock::new(layout(&["s"]));
    let s = block.cell("s").unwrap();
    s.declare(Value::List(xs.clone()), true);
    // 取り出している間も、置き場の分の持ち手は 1 つだけ
    s.with_mut(|v| {
        assert_eq!(xs.strong_count(), 2);
        *v = Value::Int(4);
    });
    assert_eq!(xs.strong_count(), 1);
    assert!(s.with(|v| matches!(v, Value::Int(4))));
}
