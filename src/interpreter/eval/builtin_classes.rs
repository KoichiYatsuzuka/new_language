// eval/builtin_classes.rs — 組み込みのクラス: `object`・唯一の値のクラス（`Ellipsis` / `NotImplemented`）と
// `bytes(..)` の作成。

use crate::interpreter::ops::typecheck::runtime_type_name;
use crate::interpreter::{ClassValue, InstRef, Interpreter, Value};

impl Interpreter {
    /// 組み込みのクラス `object`（python_builtins_plan.md のタスク 6-10）。初めて引いたときに作る。
    ///
    /// - フィールドもメソッドも持たない。インスタンスは写さずに共有し、同一性で比べる（[`crate::interpreter::BuiltinClass`]）。
    /// - すべての値が `object` の派生（`isinstance(x, object)` は真）なのは型の判定の特例（`ClassValue::is_a` /
    ///   `primitive_ann_matches` / [`Self::py_isinstance`]）。このクラスの振る舞いは引き継がない。
    /// - ⚠ クラスの値を呼んでも作れない（`instantiate_evaled`）。Python のコードの `object()` は CPython が作る。
    pub(crate) fn object_class(&mut self) -> std::rc::Rc<ClassValue> {
        self.object_class
            .get_or_insert_with(|| {
                std::rc::Rc::new(ClassValue {
                    builtin: crate::interpreter::BuiltinClass::Object,
                    ..ClassValue::synthetic("object", crate::interpreter::value::ClassPtr::new_user("object"))
                })
            })
            .clone()
    }

    /// 唯一のインスタンスしか持たない組み込みのクラスの、その値（`Ellipsis` / `NotImplemented`・タスク 6-11 / 6-12）。
    /// 初めて引いたときに作る。
    ///
    /// フィールドもメソッドも持たないクラス（`ClassValue::synthetic` にフラグを付けたもの）の唯一のインスタンス。
    /// 表示は `display`（`Ellipsis` / `NotImplemented`）、比べるのは種類（`values_eq` / `values_ref_eq`）。写さない
    /// （`deep_copy_value`）。
    /// ⚠ `kind` が唯一の値の種類でなければ内部のエラー（呼び出し側の取り違え）。
    pub(crate) fn builtin_singleton(&mut self, kind: crate::interpreter::BuiltinClass) -> Value {
        use crate::interpreter::BuiltinClass as B;
        let (slot, class_name) = match kind {
            B::Ellipsis => (&mut self.ellipsis, "ellipsis"),
            B::NotImplemented => (&mut self.not_implemented, "NotImplementedType"),
            B::Ordinary | B::Object => unreachable!("builtin_singleton: {kind:?} has no single instance"),
        };
        slot.get_or_insert_with(|| {
            let class = std::rc::Rc::new(ClassValue {
                builtin: kind,
                ..ClassValue::synthetic(class_name, crate::interpreter::value::ClassPtr::new_user(class_name))
            });
            let inst = crate::interpreter::InstanceData::new_empty(class, 0);
            Value::Instance(InstRef::new(inst))
        })
        .clone()
    }

    /// `bytes()` / `bytes(n)` / `bytes(iterable)` / `bytes(s, encoding[, errors])` / `bytes(b)`
    /// （python_builtins_plan.md のタスク 3-1）。文言は CPython 3.12 と同じ。
    pub(crate) fn py_bytes_ctor(&mut self, evaled: Vec<(Option<String>, Value, bool)>) -> Result<Value, String> {
        let mut source: Option<Value> = None;
        let mut encoding: Option<Value> = None;
        let mut errors: Option<Value> = None;
        let mut pos = 0;
        for (name, v, _) in evaled {
            let slot = match name.as_deref() {
                None => {
                    pos += 1;
                    match pos {
                        1 => &mut source,
                        2 => &mut encoding,
                        3 => &mut errors,
                        n => return Err(format!("TypeError: bytes() takes at most 3 arguments ({n} given)")),
                    }
                }
                Some("source") => &mut source,
                Some("encoding") => &mut encoding,
                Some("errors") => &mut errors,
                Some(other) => {
                    return Err(format!("TypeError: '{other}' is an invalid keyword argument for bytes()"))
                }
            };
            *slot = Some(v);
        }
        let text = |v: Option<Value>, what: &str| -> Result<Option<String>, String> {
            match v {
                None => Ok(None),
                Some(Value::Str(s)) => Ok(Some(s.to_string())),
                Some(other) => Err(format!(
                    "TypeError: bytes() argument '{what}' must be str, not {}",
                    runtime_type_name(&other)
                )),
            }
        };
        let encoding = text(encoding, "encoding")?;
        let errors = text(errors, "errors")?;
        let Some(source) = source else {
            if encoding.is_some() || errors.is_some() {
                return Err("TypeError: encoding without a string argument".to_string());
            }
            return Ok(Value::bytes(&[][..]));
        };
        if let Value::Str(s) = &source {
            let Some(enc) = encoding else {
                return Err("TypeError: string argument without an encoding".to_string());
            };
            let codec = crate::interpreter::ops::codecs::Codec::lookup(&enc)?;
            let out = crate::interpreter::ops::codecs::encode(s, codec, errors.as_deref().unwrap_or("strict"))?;
            return Ok(Value::Bytes(out.into()));
        }
        if encoding.is_some() || errors.is_some() {
            return Err("TypeError: encoding without a string argument".to_string());
        }
        match source {
            Value::Bytes(b) => Ok(Value::Bytes(b)),
            // `bytes(n)` は 0 が n 個（CPython の `bool` は int の派生なので `bytes(True)` も同じ）。
            Value::Int(n) => {
                if n < 0 {
                    return Err("ValueError: negative count".to_string());
                }
                Ok(Value::Bytes(vec![0u8; n as usize].into()))
            }
            Value::Bool(t) => Ok(Value::Bytes(vec![0u8; usize::from(t)].into())),
            Value::None | Value::Float(_) | Value::Complex(_, _) => Err(format!(
                "TypeError: cannot convert '{}' object to bytes",
                runtime_type_name(&source)
            )),
            other => {
                let shown = runtime_type_name(&other);
                let items = self
                    .drain_iterable(other)
                    .map_err(|_| format!("TypeError: cannot convert '{shown}' object to bytes"))?;
                let mut out = Vec::with_capacity(items.len());
                for v in items {
                    match v {
                        Value::Int(n) if (0..=255).contains(&n) => out.push(n as u8),
                        Value::Int(_) => return Err("ValueError: bytes must be in range(0, 256)".to_string()),
                        other => {
                            return Err(format!(
                                "TypeError: '{}' object cannot be interpreted as an integer",
                                runtime_type_name(&other)
                            ))
                        }
                    }
                }
                Ok(Value::Bytes(out.into()))
            }
        }
    }
}
