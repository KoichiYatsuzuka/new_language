// functions/let_args.rs — 呼び出しの入口で、`let` の値が `mut` の仮引数へ渡らないことを確かめる（open_bugs.md の #47・利用者の決定 2026-12-25）。
//
// 呼び先が静的に分かる呼び出しは型検査が止める（`CallMutParamWithImmutableArg`）。ここは、呼び先が実行時に決まる形のための検査:
// 型が `function` / `Any` / `type` だけの値・デコレータが差し替えた関数・`f(*xs)` の要素。
//
// - 引数が `let` の値かは、呼び出しの命令が運ぶマスク（`vm::op::arg_is_mut`・評価済みの引数の 3 つ目）で分かる。偽なのは、コンパイラが
//   不変と分かった式だけ（名前・型検査が証明した経路）。
// - ⚠ 束縛（`bind_call_arg` など）の中には置かない。組み込み（`map` / `sorted(key=)`）・特殊メソッド・Python からの呼び出しは、
//   「写さなくてよい」という意味で 3 つ目に偽を渡すので、束縛からは `let` の値と見分けられない。
// - 組み込みが要素を渡す関数（`map(f, xs)`・`sorted(xs, key=f)`）は、組み込みを呼ぶ前に `let` の容器の要素で確かめる
//   （[`Interpreter::check_let_elements`]・open_bugs.md の #102）。⚠ イテレータ（`map(f, g())`）の要素は、その場で作った値かもしれないので
//   見ない。演算子の特殊メソッドは型検査だけが止める（`type_check/call_check/let_elements.rs`）。
// - クラスの生成は、`__init__` の `mut` の仮引数へ渡る `let` の値を写す（open_bugs.md #70）ので対象外。
// - 書き換えようのない値（関数・クラス・`Ptr` …・`None`）は型検査と同じく対象外（`TypeChecker::mut_arg_exempt`）。

use std::rc::Rc;

use crate::ast::Param;
use crate::interpreter::value::{BoundMethod, BoundTarget, ClassValue};
use crate::interpreter::{FnValue, Interpreter, Value};
use crate::vm::op::arg_is_mut;

/// 評価済みの引数（名前・値・`mut` の値か）。
type Evaled = (Option<String>, Value, bool);

/// `mut` の仮引数へ渡しても書き換えようのない値か。
fn exempt(v: &Value) -> bool {
    matches!(
        v,
        Value::Function(_)
            | Value::OverloadedFn(_)
            | Value::GeneratorFn(_)
            | Value::NativeFunction(_)
            | Value::TemplateFn(_)
            | Value::TemplateClass(_)
            | Value::TemplateGenFn(_)
            | Value::Class(_)
            | Value::Type(_)
            | Value::Trait(_)
            | Value::Protocol(_)
            | Value::Namespace(_)
            | Value::Ptr(_)
            | Value::None
    )
}

/// 呼び先が、`mut` の仮引数を持たないとすぐに分かる関数か（偽は「調べないと分からない」）。検査の要らない呼び出しを早く抜けるためのもの。
pub(crate) fn takes_only_let(callee: &Value) -> bool {
    match callee {
        Value::Function(f) => f.bound.is_none() && !f.params.iter().any(|p| p.mutable),
        Value::NativeFunction(f) => !f.param_mutabilities.contains(&true),
        _ => false,
    }
}

/// `let` の値が `mut` の仮引数 `param` へ渡る。`assume` を確かめるモードの内部の関数だけは、値をそのまま返すので通す（型検査も同じ）。
#[cold]
fn immutable_arg(param: &str, callee: &str) -> Result<(), String> {
    if callee == crate::dep_syntax::TAG_ASSUMED {
        return Ok(());
    }
    Err(format!("TypeError: parameter '{param}' of '{callee}' expects a mutable argument, but got an immutable value"))
}

/// 容器の要素（`dict` はキー）。その場で値を作るもの（イテレータ・文字列・`range`・インスタンスの `__iter__`）は `None`。
fn elements_of(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::List(l) => Some(l.borrow().to_vec()),
        Value::Tuple(t) => Some(t.all_values().to_vec()),
        Value::Set(s) => Some(s.borrow().iter().cloned().collect()),
        Value::FrozenSet(s) => Some(s.iter().cloned().collect()),
        Value::Dict(d) => Some(d.borrow().all_keys()),
        _ => None,
    }
}

/// `self` を除いた仮引数。
fn without_self(params: &[Param]) -> &[Param] {
    match params.split_first() {
        Some((p, rest)) if p.name == "self" => rest,
        _ => params,
    }
}

/// `let` の値の引数が、`mut` の仮引数へ渡るならエラー。`params` はレシーバを除く仮引数。
fn check_params(callee: &str, params: &[Param], evaled: &[Evaled]) -> Result<(), String> {
    let mut positional = params.iter().filter(|p| !p.variadic);
    for (key, v, arg_mut) in evaled {
        let param = match key.as_deref() {
            None => positional.next(),
            Some(name) => params.iter().find(|p| p.name == name),
        };
        match param {
            Some(p) if p.mutable && !arg_mut && !exempt(v) => return immutable_arg(&p.name, callee),
            _ => {}
        }
    }
    Ok(())
}

impl Interpreter {
    /// 位置引数だけの呼び出しの段を積む前の検査（コールスタック・近道）: `args` は評価した引数、`params` はレシーバを除く仮引数、
    /// `mask` は命令のマスク。
    #[inline]
    pub(crate) fn check_let_stack_args(callee: &str, params: &[Param], args: &[Value], mask: u32) -> Result<(), String> {
        let breach = |(i, (p, v)): (usize, (&Param, &Value))| p.mutable && !arg_is_mut(mask, i) && !exempt(v);
        match params.iter().zip(args).enumerate().position(breach) {
            Some(i) => immutable_arg(&params[i].name, callee),
            None => Ok(()),
        }
    }

    /// 値 `callee` を呼ぶ前の検査（引数の配列を作る汎用の経路）。
    #[inline]
    pub(crate) fn check_let_args(&self, callee: &Value, evaled: &[Evaled]) -> Result<(), String> {
        if takes_only_let(callee) || evaled.iter().all(|(_, v, arg_mut)| *arg_mut || exempt(v)) {
            return Ok(());
        }
        self.check_let_args_slow(callee, evaled)
    }

    /// メソッドの呼び出し `obj.name(..)` の前の検査（引数の配列を作る汎用の経路）。
    #[inline]
    pub(crate) fn check_let_method_args(&self, obj: &Value, name: &str, evaled: &[Evaled]) -> Result<(), String> {
        if evaled.iter().all(|(_, v, arg_mut)| *arg_mut || exempt(v)) {
            return Ok(());
        }
        self.check_let_method_args_slow(obj, name, evaled)
    }

    #[inline(never)]
    fn check_let_args_slow(&self, callee: &Value, evaled: &[Evaled]) -> Result<(), String> {
        match callee {
            Value::Function(f) => match &f.bound {
                Some(bound) => self.check_let_bound_args(bound, evaled),
                None => check_params(&f.name, &f.params, evaled),
            },
            Value::OverloadedFn(fns) => self.check_let_overload_args(fns, evaled, false),
            Value::Instance(_) => self.check_let_method_args_slow(callee, "__call__", evaled),
            // 組み込みを値として呼ぶ（`let f = map` の `f(g, xs)`）
            Value::Type(name) => self.check_let_elements(name, evaled),
            // C / C++ の関数は、仮引数の名前を持たない
            Value::NativeFunction(f) => {
                // コンパイル済みの関数は、宣言から仮引数の名前を引く
                if let Some(Value::Function(decl)) = f.globals.and_then(|g| self.global_value_in(g, &f.fn_name)) {
                    if decl.bound.is_none() && decl.name == f.fn_name && decl.params.len() == f.n_params {
                        return check_params(&decl.name, &decl.params, evaled);
                    }
                }
                let breach = evaled.iter().zip(&f.param_mutabilities).position(|((_, v, arg_mut), p)| *p && !arg_mut && !exempt(v));
                match breach {
                    Some(i) => immutable_arg(&format!("#{}", i + 1), &f.fn_name),
                    None => Ok(()),
                }
            }
            // クラスの生成は写す（冒頭の説明）。`gen` の仮引数は `let` だけ。組み込みの型・Python / JS / C# の関数は `mut` の仮引数を持たない。ほかは呼べない値で、呼び出しがエラーにする
            _ => Ok(()),
        }
    }

    /// 要素を関数へ渡す組み込み `name`（`map` / `filter` / `sorted` / `min` / `max`）を呼ぶ前の検査: `let` の容器の要素が、その関数の `mut` の
    /// 仮引数へ渡るならエラー。ほかの組み込みは何もしない。
    #[inline(never)]
    pub(crate) fn check_let_elements(&self, name: &str, evaled: &[Evaled]) -> Result<(), String> {
        let positional: Vec<&Evaled> = evaled.iter().filter(|(k, ..)| k.is_none()).collect();
        let (callback, items) = match (name, positional.split_first()) {
            ("map" | "filter", Some((f, rest))) => (&f.1, rest.to_vec()),
            ("sorted" | "min" | "max", _) => match evaled.iter().find(|(k, ..)| k.as_deref() == Some("key")) {
                Some((_, key, _)) => (key, positional),
                None => return Ok(()),
            },
            _ => return Ok(()),
        };
        if takes_only_let(callback) || items.iter().all(|(_, _, is_mut)| *is_mut) {
            return Ok(());
        }
        // `min(a, b, key=f)` は引数そのものを渡す
        if matches!(name, "min" | "max") && items.len() > 1 {
            return items.iter().try_for_each(|(_, v, is_mut)| self.check_let_args(callback, &[(None, v.clone(), *is_mut)]));
        }
        // 引数ごとの要素。中身が決まっていない値（イテレータなど）は `None`
        let columns: Vec<Option<Vec<Value>>> = items.iter().map(|(_, v, _)| elements_of(v)).collect();
        let rounds = columns.iter().flatten().map(Vec::len).min().unwrap_or(0);
        for i in 0..rounds {
            let args: Vec<Evaled> = columns
                .iter()
                .zip(&items)
                .map(|(c, (_, _, is_mut))| match c {
                    Some(c) => (None, c[i].clone(), *is_mut),
                    None => (None, Value::None, true),
                })
                .collect();
            self.check_let_args(callback, &args)?;
        }
        Ok(())
    }

    #[inline(never)]
    fn check_let_method_args_slow(&self, obj: &Value, name: &str, evaled: &[Evaled]) -> Result<(), String> {
        match obj {
            Value::Instance(inst) => {
                let class = inst.borrow().class().clone();
                if class.methods.contains_key(name) {
                    return self.check_let_class_args(&class, name, evaled);
                }
                // 関数を持つフィールド（`h.callback(xs)`）
                let field = class.field_index.get(name).and_then(|&i| inst.borrow().field_value(i));
                match field.or_else(|| class.class_vars.get(name).cloned()) {
                    Some(f) => self.check_let_args_slow(&f, evaled),
                    None => Ok(()),
                }
            }
            Value::Class(class) => match class.class_vars.get(name) {
                Some(f) => self.check_let_args_slow(f, evaled),
                // インスタンスのメソッドは、先頭の引数がレシーバ（`C.take(c, xs)`）
                None => {
                    let takes_self = |f: &Rc<FnValue>| f.params.first().is_some_and(|p| p.name == "self");
                    let has_receiver = class.methods.get(name).is_some_and(|fns| fns.iter().any(takes_self));
                    self.check_let_class_args(class.rc(), name, evaled.get(usize::from(has_receiver)..).unwrap_or_default())
                }
            },
            // モジュールの関数。Python のモジュールの関数は `mut` の仮引数を持たない（属性を読むと Python のコードが走りうるので引かない）
            Value::Namespace(ns) if !matches!(ns.live, Some(crate::interpreter::value::NsLive::Python(_))) => {
                match self.namespace_member(ns, name) {
                    Some(f) => self.check_let_args_slow(&f, evaled),
                    None => Ok(()),
                }
            }
            // 組み込みの値のメソッドは、引数を `let` と同じく写して受け取る
            _ => Ok(()),
        }
    }

    /// クラスのメソッド `name` の定義（1 つ以上）への引数。`class_method` は先頭の `cls` にクラスが入る。
    fn check_let_class_args(&self, class: &Rc<ClassValue>, name: &str, evaled: &[Evaled]) -> Result<(), String> {
        let Some(fns) = class.methods.get(name) else { return Ok(()) };
        if class.class_method_names.contains(name) {
            let mut with_cls = vec![(None, Value::class(Rc::clone(class)), true)];
            with_cls.extend_from_slice(evaled);
            return self.check_let_overload_args(fns, &with_cls, false);
        }
        self.check_let_overload_args(fns, evaled, true)
    }

    fn check_let_bound_args(&self, bound: &BoundMethod, evaled: &[Evaled]) -> Result<(), String> {
        match (&bound.target, &bound.receiver) {
            (BoundTarget::Methods(fns), _) => self.check_let_overload_args(fns, evaled, true),
            (BoundTarget::Class(fns), Value::Class(class)) => self.check_let_class_args(class.rc(), &fns[0].name, evaled),
            (BoundTarget::Class(_), other) => unreachable!("a class method is bound to its class, not to {other:?}"),
            // `gen` の仮引数は `let` だけ。組み込みの値のメソッドは引数を写して受け取る
            (BoundTarget::Gen(_) | BoundTarget::Builtin(_), _) => Ok(()),
        }
    }

    /// 多重定義なら、実行時に選ぶものと同じ定義（[`Self::overload_for`]）への引数。
    fn check_let_overload_args(&self, fns: &[Rc<FnValue>], evaled: &[Evaled], is_method: bool) -> Result<(), String> {
        if !fns.iter().any(|f| without_self(&f.params).iter().any(|p| p.mutable)) {
            return Ok(());
        }
        let chosen = match fns {
            [only] => Some(only),
            _ => self.overload_for(fns, evaled, is_method),
        };
        match chosen {
            Some(f) => check_params(&f.name, if is_method { without_self(&f.params) } else { &f.params }, evaled),
            // 合う定義が無い（呼び出しがエラーにする）
            None => Ok(()),
        }
    }
}
