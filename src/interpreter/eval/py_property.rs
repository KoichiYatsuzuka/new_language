// eval/py_property.rs — 組み込みのクラス `property`（python_builtins_plan.md のタスク 6-1）。
//
// CPython 3.12 の `property` と同じ振る舞い。読み書きはディスクリプタのプロトコル（タスク 1-12・`eval/attrs.rs`）が `__get__` / `__set__` へ
// 回す。
// - 文言は CPython と同じ（`property 'x' of 'C' object has no setter`。名前が無ければ `property of 'C' object ..`）。
//   名前は `__set_name__` で入る（Arrow のクラスでは呼ぶ人が呼ぶ。CPython ではクラスを作るときに `type.__new__` が呼ぶ）。
// - `getter` / `setter` / `deleter` は名前ごと写した新しい property を返す（CPython 3.12 の `property_copy`）。
// - ⚠ CPython 3.12 の property は `__name__` を持たない（3.13 から）ので、名前は `private` のフィールドに置く。
// - ⚠ `__doc__` は渡した `doc` だけ（CPython は `doc` が無ければ getter の `__doc__` を引き継ぐ・タスク 6-7）。
// - ⚠ `obj` を書き換える getter / setter にコピーを渡さないよう、仮引数は `mut obj`。
// - ⚠ `__get__` は `mut self`: クラスから読む `C.x` は property **そのもの**を返す（`C.x is C.x`・`C.x.__set_name__(..)` が置いてある
//   property に届く）。`let self` だとコピーを返す（Arrow の値の規則）。
//
// クラスの形は利用者のクラスと同じで、メソッドの本体だけが Rust の関数（[`RustBody`]）。⚠ 以前は Arrow で書いたソースを、初めて引いたときに
// 構文解析して VM で走らせていた（単独で動くプログラムに VM を含めないので改めた・full_compile_plan.md 6-1）。

use crate::ast::{Accessibility, Expr, Param};
use crate::interpreter::value::{ClassPtr, FieldCheck};
use crate::interpreter::{ClassValue, FnValue, Interpreter, NameMap, NativeClosure, PtRef, RustBody, Value};
use std::rc::Rc;

/// フィールド（スロットの順）。最後の `_name` は `private`。
const FIELDS: [&str; 5] = ["fget", "fset", "fdel", "__doc__", "_name"];

/// 仮引数 1 つ: 名前・`mut` か・省けば `None` を渡すか。
type ParamSpec = (&'static str, bool, bool);

/// メソッド: 名前・仮引数（`self` から）・本体。
const METHODS: &[(&str, &[ParamSpec], RustBody)] = &[
    (
        "__init__",
        &[("self", true, false), ("fget", false, true), ("fset", false, true), ("fdel", false, true), ("doc", false, true)],
        init,
    ),
    ("__set_name__", &[("self", true, false), ("owner", false, false), ("name", false, false)], set_name),
    ("__get__", &[("self", true, false), ("obj", true, false), ("owner", false, true)], get),
    ("__set__", &[("self", false, false), ("obj", true, false), ("value", false, false)], set),
    ("__delete__", &[("self", false, false), ("obj", true, false)], delete),
    ("getter", &[("self", false, false), ("fget", false, false)], getter),
    ("setter", &[("self", false, false), ("fset", false, false)], setter),
    ("deleter", &[("self", false, false), ("fdel", false, false)], deleter),
];

/// 束縛した引数（`self` を含む）を、宣言した個数の配列で受ける。
fn take<const N: usize>(args: Vec<Value>) -> [Value; N] {
    args.try_into().unwrap_or_else(|a: Vec<Value>| unreachable!("the binder passes every declared parameter ({} of {N})", a.len()))
}

fn init(interp: &mut Interpreter, args: Vec<Value>) -> Result<Value, String> {
    let [this, fget, fset, fdel, doc] = take(args);
    for (field, v) in FIELDS.iter().zip([fget, fset, fdel, doc, Value::None]) {
        interp.attr_assign_evaled(this.clone(), field, v)?;
    }
    Ok(Value::None)
}

fn set_name(interp: &mut Interpreter, args: Vec<Value>) -> Result<Value, String> {
    let [this, _owner, name] = take(args);
    interp.attr_assign_evaled(this, "_name", name)?;
    Ok(Value::None)
}

fn get(interp: &mut Interpreter, args: Vec<Value>) -> Result<Value, String> {
    let [this, obj, _owner] = take(args);
    if matches!(obj, Value::None) {
        return Ok(this);
    }
    let f = accessor(interp, &this, &obj, "fget", "getter")?;
    interp.call_value_evaled(f, vec![(None, obj, true)], "fget", None, 0)
}

fn set(interp: &mut Interpreter, args: Vec<Value>) -> Result<Value, String> {
    let [this, obj, value] = take(args);
    let f = accessor(interp, &this, &obj, "fset", "setter")?;
    interp.call_value_evaled(f, vec![(None, obj, true), (None, value, false)], "fset", None, 0)?;
    Ok(Value::None)
}

fn delete(interp: &mut Interpreter, args: Vec<Value>) -> Result<Value, String> {
    let [this, obj] = take(args);
    let f = accessor(interp, &this, &obj, "fdel", "deleter")?;
    interp.call_value_evaled(f, vec![(None, obj, true)], "fdel", None, 0)?;
    Ok(Value::None)
}

fn getter(interp: &mut Interpreter, args: Vec<Value>) -> Result<Value, String> {
    let [this, f] = take(args);
    copy_with(interp, &this, 0, f)
}

fn setter(interp: &mut Interpreter, args: Vec<Value>) -> Result<Value, String> {
    let [this, f] = take(args);
    copy_with(interp, &this, 1, f)
}

fn deleter(interp: &mut Interpreter, args: Vec<Value>) -> Result<Value, String> {
    let [this, f] = take(args);
    copy_with(interp, &this, 2, f)
}

/// フィールド `field` の関数。無ければ `AttributeError`（`what` は `getter` / `setter` / `deleter`）。
fn accessor(interp: &mut Interpreter, this: &Value, obj: &Value, field: &str, what: &str) -> Result<Value, String> {
    let f = interp.get_attr_val(this.clone(), field, None)?;
    if !matches!(f, Value::None) {
        return Ok(f);
    }
    let class = match obj {
        Value::Instance(i) => i.borrow().class().name.clone(),
        Value::PyObject(h) => crate::interpreter::py_interop::py_type_name(h),
        other => interp.type_name(other).to_string(),
    };
    let name = match interp.get_attr_val(this.clone(), "_name", None)? {
        Value::None => String::new(),
        n => format!(" '{}'", interp.display_str(&n)?),
    };
    Err(format!("AttributeError: property{name} of '{class}' object has no {what}"))
}

/// フィールドの `at` 番目だけを `f` に差し替えた、新しい property（名前も写す）。
fn copy_with(interp: &mut Interpreter, this: &Value, at: usize, f: Value) -> Result<Value, String> {
    let mut fields = Vec::with_capacity(FIELDS.len());
    for name in FIELDS {
        fields.push(interp.get_attr_val(this.clone(), name, None)?);
    }
    fields[at] = f;
    let name = fields.pop().expect("FIELDS is not empty");
    let class = interp.property_class();
    let copy = interp.instantiate_evaled(class, fields.into_iter().map(|v| (None, v, false)).collect())?;
    interp.attr_assign_evaled(copy.clone(), "_name", name)?;
    Ok(copy)
}

impl Interpreter {
    /// 組み込みのクラス `property`。初めて引いたときに作る。
    pub(crate) fn property_class(&mut self) -> Rc<ClassValue> {
        self.property_class.get_or_insert_with(|| Rc::new(build())).clone()
    }

    /// `property` のクラスの値（名前を読んだとき）。
    pub(crate) fn property_class_value(&mut self) -> Value {
        Value::Class(PtRef::new(self.property_class()))
    }
}

fn build() -> ClassValue {
    let by_slot = || FIELDS.iter().enumerate();
    let methods: NameMap<_> = METHODS.iter().map(|(name, params, body)| (name.to_string(), vec![Rc::new(method(name, params, *body))])).collect();
    ClassValue {
        methods,
        field_mutability: by_slot().map(|(_, f)| (f.to_string(), true)).collect(),
        field_index: by_slot().map(|(i, f)| (f.to_string(), i)).collect(),
        field_count: FIELDS.len(),
        field_mutability_vec: vec![true; FIELDS.len()],
        field_tags: vec![crate::vm::op::TypeTag::Any; FIELDS.len()],
        field_checks: vec![FieldCheck::None; FIELDS.len()],
        field_access: [("_name".to_string(), Accessibility::Private)].into_iter().collect(),
        // ⚠ クラスの型記述子は名前ごとに 1 つ（known_bugs.md #30・`ClassPtr::builtin`）
        ..ClassValue::synthetic("property", ClassPtr::builtin("property"))
    }
}

fn method(name: &str, params: &[ParamSpec], body: RustBody) -> FnValue {
    let params = params
        .iter()
        .map(|&(name, mutable, optional)| Param {
            name: name.to_string(),
            mutable,
            type_ann: None,
            default: optional.then_some(Expr::None),
            variadic: false,
        })
        .collect();
    FnValue {
        native: Default::default(),
        capture_plan: Default::default(),
        closure: Some(Rc::new(NativeClosure::rust(body))),
        globals: crate::interpreter::value::GLOBALS_OF_CALLER,
        owner_class: None,
        name: name.to_string(),
        params,
        body: Rc::from(Vec::new()),
        captured_env: Default::default(),
        return_type: None,
        vm_chunk: None,
        bound: None,
        qualname: None,
        group: None,
    }
}
