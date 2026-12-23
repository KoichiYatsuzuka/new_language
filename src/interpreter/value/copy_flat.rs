// value/copy_flat.rs — 深くつながった値を、再帰せずに写す（open_bugs.md の #59・`thread_stack`）。
//
// 値のコピー（`Interpreter::deep_copy_value` / `deep_copy_unfrozen`・スレッドへ送る `Value::deep_clone`）は中の値を再帰で写す。スタックの
// 残りが少なくなったら、中の値は [`copy_flat`] で写す: 中身の空のコピーをすぐ返し、中身は一覧（`thread_stack::flat`）で 1 段ずつ入れる。
//
// 例: `if thread_stack::nearly_full() { copy_flat(v, &KEEP_RULES) } else { Interpreter::deep_copy_value(v.clone()) }`
//
// ⚠ 中身の空のコピーは、一覧を全部済ませるまで誰にも読ませない（いちばん外の `flat` が済ませてから戻る）。例外は辞書のキー
//   （写した値のハッシュを取る）で、中身を入れ終えてから辞書を組み立てる。

use std::cell::RefCell;
use std::rc::Rc;

use crate::interpreter::Interpreter;
use crate::thread_stack;

use super::{ClassValue, DictData, DictRef, InstRef, InstanceData, ListData, ListRef, SetData, SetRef, ShRc, TupleData, Value};

/// コピーの種類ごとの規則（`deep_copy_value` / `deep_copy_unfrozen` / `deep_clone` の違い）。
///
/// メンバー:
/// - `child`（`fn(&Value) -> Value`）: 中の値 1 つのコピー（残りが少なければ、また [`copy_flat`] に来る）
/// - `whole`（`fn(&Value) -> Value`）: 中に値を持たない種類のコピー
/// - `shares`（`fn(&InstRef) -> bool`）: 写さずに同じものを指すインスタンスか（`object()` など）
/// - `class`（`fn(&InstanceData) -> Rc<ClassValue>`）: コピーのクラス（スレッドへ送るときは、クラスもコピー）
/// - `unfreeze`（`bool`）: 凍らせたインスタンスのコピーを、書ける値にする
pub(crate) struct CopyRules {
    pub child: fn(&Value) -> Value,
    pub whole: fn(&Value) -> Value,
    pub shares: fn(&InstRef) -> bool,
    pub class: fn(&InstanceData) -> Rc<ClassValue>,
    pub unfreeze: bool,
}

/// `src` のコピーを、再帰せずに作る。スタックの残りが少ない所だけが呼ぶ。
///
/// 例: `copy_flat(&Value::List(xs), &KEEP_RULES)`
#[cold]
#[inline(never)]
pub(crate) fn copy_flat(src: &Value, rules: &'static CopyRules) -> Value {
    match src {
        Value::List(xs) => {
            let out = ListRef::from_data(ListData::default());
            let (from, to) = (xs.clone(), out.clone());
            thread_stack::flat(move || {
                let data = from.borrow().map_copy(|v| (rules.child)(&v));
                *to.borrow_mut() = data;
            });
            Value::List(out)
        }
        Value::Dict(d) => {
            let out = DictRef::new(DictData::empty_like(&d.borrow()));
            let (from, to) = (d.clone(), out.clone());
            thread_stack::flat(move || {
                // キーのハッシュは、キーの中身を入れ終えてから取る。一覧は後から足したものを先に済ませるので、辞書を組み立てる処理を
                // 先に足し、キーのコピー（の中身を入れる処理）を後から足す
                let keys = Rc::new(RefCell::new(Vec::new()));
                let (d, copied) = (from.clone(), keys.clone());
                thread_stack::flat(move || {
                    let src = d.borrow();
                    let mut copied = copied.take().into_iter();
                    let data = Interpreter::dict_copy_with(&src, |_| copied.next().expect("one copy per key"), rules.child);
                    *to.borrow_mut() = data;
                });
                *keys.borrow_mut() = from.borrow().iter().map(|(k, _)| (rules.child)(&k.key)).collect();
            });
            Value::Dict(out)
        }
        Value::Set(xs) => {
            let out = SetRef::new(SetData::default());
            let (from, to) = (xs.clone(), out.clone());
            thread_stack::flat(move || {
                let data: SetData = from.borrow().iter().map(rules.child).collect();
                *to.borrow_mut() = data;
            });
            Value::Set(out)
        }
        Value::Tuple(t) => {
            let out = ShRc::new(TupleData::new(Vec::new()));
            let (from, to) = (t.clone(), out.clone());
            thread_stack::flat(move || {
                let data = TupleData::new(from.all_values().iter().map(rules.child).collect());
                // SAFETY: `to` は上で作ったばかりで、一覧を済ませるまで誰も読まない
                unsafe { to.fill(data) }
            });
            Value::Tuple(out)
        }
        Value::FrozenSet(xs) => {
            let out = ShRc::new(SetData::default());
            let (from, to) = (xs.clone(), out.clone());
            thread_stack::flat(move || {
                let data: SetData = from.iter().map(rules.child).collect();
                // SAFETY: 同上
                unsafe { to.fill(data) }
            });
            Value::FrozenSet(out)
        }
        Value::Instance(rc) if (rules.shares)(rc) => Value::Instance(rc.clone()),
        Value::Instance(rc) if rc.borrow().slots() > 0 => {
            let out = {
                let inst = rc.borrow();
                InstRef::new(InstanceData::copy_unfilled(&inst, (rules.class)(&inst)))
            };
            let (from, to) = (rc.clone(), out.clone());
            thread_stack::flat(move || {
                let mut new = to.borrow_mut();
                new.fill_from(&from.borrow(), rules.child);
                if rules.unfreeze && new.flags() & super::INST_IMMUTABLE != 0 {
                    new.unfreeze_fields();
                }
            });
            Value::Instance(out)
        }
        // 中にいくらでも深くつながる値を持たない種類
        other => (rules.whole)(other),
    }
}
