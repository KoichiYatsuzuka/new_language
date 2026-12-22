// eval/builtin_classes.rs — 組み込みのクラス: Arrow で書いた `property`・`object`・唯一の値のクラス（`Ellipsis` / `NotImplemented`）と
// `bytes(..)` の作成。

use crate::interpreter::ops::typecheck::runtime_type_name;
use crate::interpreter::{ClassValue, InstRef, Interpreter, Value};

/// 組み込みのクラス `property`（python_builtins_plan.md のタスク 6-1）。CPython 3.12 の `property` と同じ振る舞いを
/// Arrow のクラスで書いたもの。読み書きはディスクリプタのプロトコル（タスク 1-12・`eval/attrs.rs`）が
/// `__get__` / `__set__` へ回す。
/// - 文言は CPython と同じ（`property 'x' of 'C' object has no setter`。名前が無ければ `property of 'C' object ..`）。
///   名前は `__set_name__` で入る（Arrow のクラスでは呼ぶ人が呼ぶ。CPython ではクラスを作るときに `type.__new__` が呼ぶ）。
/// - `getter` / `setter` / `deleter` は名前ごと写した新しい property を返す（CPython 3.12 の `property_copy`）。
/// - ⚠ CPython 3.12 の property は `__name__` を持たない（3.13 から）ので、名前は `private` のフィールドに置く。
/// - ⚠ `__doc__` は渡した `doc` だけ（CPython は `doc` が無ければ getter の `__doc__` を引き継ぐ・タスク 6-7）。
/// - ⚠ `obj` を書き換える getter / setter にコピーを渡さないよう、仮引数は `mut obj`。
/// - ⚠ `__get__` は `mut self`: クラスから読む `C.x` は property **そのもの**を返す（`C.x is C.x`・`C.x.__set_name__(..)`
///   が置いてある property に届く）。`self` のままだと `return self` がコピーを返す（Arrow の値の規則）。
const PY_PROPERTY_SRC: &str = r#"class property:
    mut fget: Any
    mut fset: Any
    mut fdel: Any
    mut __doc__: Any
    private:
    mut _name: Any
    public:

    fn __init__(mut self, fget: Any = None, fset: Any = None, fdel: Any = None, doc: Any = None) -> None:
        self.fget = fget
        self.fset = fset
        self.fdel = fdel
        self.__doc__ = doc
        self._name = None

    fn __set_name__(mut self, owner: Any, name: Any) -> None:
        self._name = name

    fn __get__(mut self, mut obj: Any, owner: Any = None) -> Any:
        if obj is None:
            return self
        if self.fget is None:
            raise AttributeError(self._missing(obj, "getter"))
        return self.fget(obj)

    fn __set__(self, mut obj: Any, value: Any) -> None:
        if self.fset is None:
            raise AttributeError(self._missing(obj, "setter"))
        self.fset(obj, value)

    fn __delete__(self, mut obj: Any) -> None:
        if self.fdel is None:
            raise AttributeError(self._missing(obj, "deleter"))
        self.fdel(obj)

    fn getter(self, fget: Any) -> property:
        return self._copy(fget, self.fset, self.fdel)

    fn setter(self, fset: Any) -> property:
        return self._copy(self.fget, fset, self.fdel)

    fn deleter(self, fdel: Any) -> property:
        return self._copy(self.fget, self.fset, fdel)

    private:
    fn _copy(self, fget: Any, fset: Any, fdel: Any) -> property:
        mut p = property(fget, fset, fdel, self.__doc__)
        p._name = self._name
        return p

    fn _missing(self, obj: Any, what: str) -> str:
        if self._name is None:
            return f"property of '{type(obj).__name__}' object has no {what}"
        return f"property '{self._name}' of '{type(obj).__name__}' object has no {what}"
"#;

/// Arrow で書いた組み込みのクラスの名前（[`Interpreter::py_builtin_class`] が組み立てる）。
/// ⚠ 以前は `cached_property`（タスク 6-5）もあった。インスタンスに同じ名前のフィールドが要り、それを宣言できるのは
///   Python から Arrow への変換器だけだったので、変換器と一緒に消した（pandas_import_plan.md の 3-3）。Python のクラスの
///   `@functools.cached_property` は CPython のもの。
pub(crate) const PY_BUILTIN_CLASS_NAMES: &[&str] = &["property"];

impl Interpreter {
    /// Arrow で書いた組み込みのクラス（`property`）の値。どれかを初めて引いたときに
    /// まとめて組み立てる（[`PY_PROPERTY_SRC`]）。
    ///
    /// 自分の大域（組み込みだけ）の枠でクラスを定義するので、メソッドの本体は利用者の名前を見ない
    /// （モジュールの本体と同じ・`enter_module_frame`）。クラスの名前に修飾は付かない（`type(p).__name__` は `property`）。
    pub(crate) fn py_builtin_class(&mut self, name: &str) -> Result<Value, String> {
        if self.py_builtin_classes.is_none() {
            let mut stmts = Vec::new();
            // トレースバックのファイル名はクラスの名前（`File "<property>", line 29, in __set__`）。
            for (src, file) in [(PY_PROPERTY_SRC, "<property>")] {
                let tokens = crate::lexer::Lexer::new(src, file).tokenize();
                let mut parser = crate::parser::Parser::new(tokens, None);
                parser.use_detached_node_ids();
                stmts.extend(
                    parser
                        .parse_program()
                        .map_err(|e| format!("RuntimeError: internal — a builtin class does not parse: {e}"))?,
                );
            }
            let frame = self.enter_module_frame(&[]);
            let result = stmts.iter().try_for_each(|st| self.exec(st).map(|_| ()));
            let classes: std::collections::HashMap<String, Value> = PY_BUILTIN_CLASS_NAMES
                .iter()
                .filter_map(|n| self.scopes[0].get(n).map(|v| (n.to_string(), v.get_value())))
                .collect();
            self.leave_module_frame(frame);
            result.map_err(|e| format!("RuntimeError: internal — a builtin class failed: {e}"))?;
            self.py_builtin_classes = Some(classes);
        }
        self.py_builtin_classes
            .as_ref()
            .and_then(|m| m.get(name).cloned())
            .ok_or_else(|| format!("RuntimeError: internal — the builtin '{name}' was not defined"))
    }
}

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
