// eval/py_builtins.rs — Python のコードを動かすために足した組み込み（python_builtins_plan.md のフェーズ 2〜）。
//
// 振り分けは `eval/builtins.rs` の `eval_builtin_evaled` のアーム。ここには本体だけを置く。
// 名前は 3 つの表に載せること（`BUILTIN_VALUE_NAMES`・`VM_BUILTIN_NAMES`・型検査の `RUNTIME_BUILTIN_NAMES`）。

use crate::interpreter::InstRef;
use crate::interpreter::{ClassValue, Interpreter, ListData, ListElems, PairSource, Value};

impl Interpreter {
    /// `isinstance(x, spec)`（タスク 2-1）。CPython の `object_recursive_isinstance` と同じ考え方:
    /// - 組は要素ごと（どれかに当たれば真）
    /// - クラスは同じクラスかその派生（[`Self::class_is_subclass`]）
    /// - 組み込みの型は値の種類。`bool` は `int` の派生（`isinstance(True, int)` は真）
    /// - trait / protocol は `is` と同じ判定
    /// ⚠ 型でない値（組み込み関数・数値など）は CPython と同じ `TypeError`。
    pub(crate) fn py_isinstance(&self, x: &Value, spec: &Value) -> Result<bool, String> {
        match spec {
            Value::Tuple(t) => {
                for s in t.all_values() {
                    if self.py_isinstance(x, s)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            // すべての値は `object` の派生（タスク 6-10・`int` / `None` / 関数なども）。
            Value::Class(c) if Self::is_object_class(c) => Ok(true),
            Value::Class(c) => Ok(match x {
                Value::Instance(inst) => Self::class_is_subclass(&inst.borrow().class(), c),
                _ => false,
            }),
            Value::Type(name) if !super::is_builtin_function_name(name) => Ok(match name.as_str() {
                "int" => matches!(x, Value::Int(_) | Value::Bool(_)),
                "NoneType" => matches!(x, Value::None),
                "type" => matches!(x, Value::Class(_) | Value::Type(_)),
                _ => self.value_is_type(x, name),
            }),
            Value::Trait(t) | Value::Protocol(t) => Ok(self.value_is_type(x, t.name())),
            // CPython のクラス（`isinstance(p, m.Dog)`）は CPython の `isinstance`（Arrow のインスタンスは包みで渡るので偽・
            // pandas_import_plan.md 3-1）。⚠ 以前は型でない値として `TypeError` だった。
            Value::PyObject(_) => Self::py_builtin_bool("isinstance", x, spec),
            _ => Err("TypeError: isinstance() arg 2 must be a type, a tuple of types, or a union".to_string()),
        }
    }

    /// `type(x)`（1 引数・タスク 2-2）。インスタンスはそのクラスの値、ほかは組み込みの型の値（`<class 'int'>`）。
    ///
    /// 返した値はそのまま使える: 呼ぶと作り直せる（`type(x)(...)`）、`__name__` で名前、`===` / `==` で比べられる
    /// （`type(x) is C`・クラスは同一性、組み込みの型は名前で比べる）、`isinstance` の第 2 引数にできる。
    /// ⚠ 3 引数の `type(name, bases, dict)`（実行時にクラスを作る）は対象外（`call_type_by_name_evaled` がエラーにする）。
    pub(crate) fn py_type_of(&self, x: &Value) -> Value {
        let name = match x {
            Value::Instance(inst) => return Value::Class(crate::interpreter::PtRef::new(inst.borrow().class().clone())),
            // CPython のオブジェクトは CPython の `type(x)`（そのクラスの値・`type(df).__name__` は `DataFrame`・pandas_import_plan.md 3-1）。
            // ⚠ 以前は Arrow の型の名前で `<class 'object'>` だった
            Value::PyObject(_) => {
                return crate::interpreter::py_interop::call_py_builtin("type", std::slice::from_ref(x))
                    .unwrap_or_else(|_| Value::Type("object".to_string()));
            }
            Value::None => "NoneType",
            Value::Function(_)
            | Value::OverloadedFn(_)
            | Value::NativeFunction(_)
            | Value::GeneratorFn(_)
            | Value::TemplateFn(_)
            | Value::TemplateGenFn(_)
            | Value::JsProcFn(_) => "function",
            Value::Class(_) | Value::Type(_) | Value::Trait(_) | Value::Protocol(_) | Value::TemplateClass(_) => "type",
            Value::Namespace(_) => "module",
            Value::Generator(_) => "generator",
            other => self.type_name(other),
        };
        Value::Type(name.to_string())
    }

    /// `getattr(o, name[, default])`（タスク 2-3）。読みは `o.name` と**同じ経路**（`get_attr_val`）。Arrow のインスタンス・クラスの
    /// private / protected のメンバーはクラスの中からでも `AttributeError`（[`Self::by_name_access`]・D-26）。既定値があれば
    /// `AttributeError` のときだけそれを返す（CPython と同じ）。
    pub(crate) fn py_getattr(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let n = args.len();
        if !(2..=3).contains(&n) {
            return Err(if n < 2 {
                format!("TypeError: getattr expected at least 2 arguments, got {n}")
            } else {
                format!("TypeError: getattr expected at most 3 arguments, got {n}")
            });
        }
        let mut it = args.into_iter();
        let (obj, name, default) = (it.next().expect("n >= 2"), it.next().expect("n >= 2"), it.next());
        let name = self.attr_name_arg(&name)?;
        match (Self::by_name_access(&obj, &name).and_then(|()| self.get_attr_val(obj, &name, None)), default) {
            (Err(e), Some(d)) if self.is_attribute_error(&e) => Ok(d),
            (r, _) => r,
        }
    }

    /// `hasattr(o, name)`（タスク 2-3）。読めれば真、`AttributeError` なら偽、ほかのエラーはそのまま上げる
    /// （CPython も `AttributeError` だけを飲み込む）。private / protected のメンバーは偽（[`Self::by_name_access`]）。
    pub(crate) fn py_hasattr(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [obj, name]: [Value; 2] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: hasattr expected 2 arguments, got {}", a.len()))?;
        let name = self.attr_name_arg(&name)?;
        match Self::by_name_access(&obj, &name).and_then(|()| self.get_attr_val(obj, &name, None)) {
            Ok(_) => Ok(Value::Bool(true)),
            Err(e) if self.is_attribute_error(&e) => Ok(Value::Bool(false)),
            Err(e) => Err(e),
        }
    }

    /// `setattr(o, name, v)`（タスク 2-3）。書きは `o.name = v` と同じ経路（`set_attr_val`）なので、
    /// クラス変数（`const`）への代入の禁止・値の複製の規則がそのまま効く。private / protected のメンバーは `AttributeError`
    /// （[`Self::by_name_access`]）。
    /// ⚠ Arrow のクラスはフィールドを本体で宣言するので、宣言していない名前は作れない（`o.name = v` と同じエラー）。
    pub(crate) fn py_setattr(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [obj, name, val]: [Value; 3] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: setattr expected 3 arguments, got {}", a.len()))?;
        let name = self.attr_name_arg(&name)?;
        Self::by_name_access(&obj, &name)?;
        self.set_attr_val(obj, &name, val)?;
        Ok(Value::None)
    }

    /// 名前が文字列の属性の読み書き（`getattr` / `hasattr` / `setattr`）は、Arrow のインスタンス・クラスの public のメンバーだけを
    /// 見る（object_memory_plan.md 3-26・D-26・利用者 2026-12-16）。private / protected なら `AttributeError`。
    /// ⚠ 呼び出しの文脈（クラスのメソッドの中か）は見ない（型検査は名前が分からないので確かめられず、実行時の文脈は生成コードに
    ///   切り替えを強いていた）。Python から見るのと同じ規則（`non_public_member`）。
    /// ⚠ 検査は読み書きの**前**に 1 度だけ: 読み書きが呼ぶ利用者のコード（ディスクリプタの `__get__` など）の中の `self.x` は
    ///   型検査が確かめた形なので止めない（以前の `access_dynamic` はその間も続いていた）。
    /// 例: `hasattr(v, "secret")`（private）は偽、`getattr(v, "secret", 0)` は 0。
    fn by_name_access(obj: &Value, name: &str) -> Result<(), String> {
        match Self::non_public_member(obj, name) {
            None => Ok(()),
            Some((kind, class)) => Err(format!(
                "AttributeError: '{name}' is {kind} in the Arrow class '{class}'; getattr / hasattr / setattr see only public members"
            )),
        }
    }

    /// 属性の名前の引数（`getattr` / `hasattr` / `setattr`）。文字列でなければ CPython と同じ `TypeError`。
    fn attr_name_arg(&self, v: &Value) -> Result<String, String> {
        match v {
            Value::Str(s) => Ok(s.to_string()),
            other => Err(format!("TypeError: attribute name must be string, not '{}'", self.type_name(other))),
        }
    }

    /// `issubclass(c, spec)`（タスク 2-4）。クラス同士は [`Self::class_is_subclass`]（`isinstance` と同じ判定）、
    /// 組み込みの型同士は名前（`bool` は `int` の派生）、trait は実装しているか。組は要素ごと。
    /// ⚠ 第 1 引数がクラス（型）でなければ CPython と同じ `TypeError`。
    pub(crate) fn py_issubclass(&self, c: &Value, spec: &Value) -> Result<bool, String> {
        // CPython のクラスどうし（`issubclass(m.Puppy, m.Animal)`）は CPython の `issubclass`（3-1）。片方だけが CPython の
        // クラスなら偽（Arrow のクラスと CPython のクラスは継承でつながらない）。組は要素ごと（下のアーム）。
        match (c, spec) {
            (Value::PyObject(_), Value::PyObject(_)) => return Self::py_builtin_bool("issubclass", c, spec),
            (Value::PyObject(_), Value::Tuple(_)) => {}
            (Value::PyObject(_), _) => return Ok(false),
            (Value::Class(_) | Value::Type(_), Value::PyObject(_)) => return Ok(false),
            _ => {}
        }
        if !matches!(c, Value::Class(_) | Value::Type(_) | Value::PyObject(_)) {
            return Err("TypeError: issubclass() arg 1 must be a class".to_string());
        }
        match spec {
            Value::Tuple(t) => {
                for s in t.all_values() {
                    if self.py_issubclass(c, s)? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            // すべてのクラス・組み込みの型は `object` の派生（タスク 6-10）。
            Value::Class(base) if Self::is_object_class(base) => Ok(true),
            Value::Class(base) => Ok(matches!(c, Value::Class(cc) if Self::class_is_subclass(cc, base))),
            Value::Type(name) if !super::is_builtin_function_name(name) => {
                Ok(matches!(c, Value::Type(cn) if cn == name || (cn == "bool" && name == "int")))
            }
            Value::Trait(t) | Value::Protocol(t) => Ok(matches!(c, Value::Class(cc) if cc.is_a(t.name()))),
            _ => Err("TypeError: issubclass() arg 2 must be a class, a tuple of classes, or a union".to_string()),
        }
    }

    /// CPython の組み込みの関数 `name(a, b)` を呼び、真偽を受け取る（[`Self::py_isinstance`] / [`Self::py_issubclass`]）。
    fn py_builtin_bool(name: &str, a: &Value, b: &Value) -> Result<bool, String> {
        match crate::interpreter::py_interop::call_py_builtin(name, &[a.clone(), b.clone()])? {
            Value::Bool(r) => Ok(r),
            other => Err(format!("TypeError: Python's {name}() returned a non-bool value ({other:?})")),
        }
    }

    /// `callable(x)`（タスク 2-4）。関数・クラス・組み込みの型と関数の値・`__call__` を持つインスタンスは呼べる。
    /// ⚠ `x is function` と違い、`__call__` を持たないクラスも呼べる（作る）ので真（CPython と同じ）。
    pub(crate) fn py_callable(&self, x: &Value) -> bool {
        match x {
            Value::Function(_)
            | Value::OverloadedFn(_)
            | Value::NativeFunction(_)
            | Value::GeneratorFn(_)
            | Value::TemplateFn(_)
            | Value::TemplateGenFn(_)
            | Value::JsProcFn(_)
            | Value::Class(_)
            | Value::TemplateClass(_)
            | Value::Type(_) => true,
            Value::Instance(inst) => inst.borrow().class().methods.contains_key("__call__"),
            Value::PyObject(h) => crate::interpreter::py_interop::py_is_callable(h),
            _ => false,
        }
    }

    /// `dict(...)`（タスク 3-1）。CPython の `dict` の作り方と同じ:
    /// - `dict()` は空、`dict(mapping)` は辞書の写し、`dict(pairs)` は 2 要素の組（list / tuple）の列から
    /// - キーワード引数（`dict(a=1)`）は文字列のキーで足す（位置引数の後に上書き）
    /// ⚠ キーの格納は `dict_set`（`__hash__` / `__eq__` を尊重する）。エラーの文言は CPython と同じ。
    pub(crate) fn py_dict_ctor(&mut self, evaled: Vec<(Option<String>, Value, bool)>) -> Result<Value, String> {
        let d = crate::interpreter::DictRef::new(crate::interpreter::DictData::new("Any".to_string(), "Any".to_string()));
        self.dict_update_from(&d, evaled, "dict")?;
        Ok(Value::Dict(d))
    }

    /// `dict(..)` / `d.update(..)` の引数で辞書を埋める（タスク 3-1 / 3-6）。位置引数は 0 か 1 個（辞書か、2 要素の組の列）、
    /// キーワード引数は文字列のキーで後から入れる（CPython と同じ順・同じ文言）。入れるのは型を確かめる
    /// `dict_store_checked`（型つきの辞書の `update` も `d[k] = v` と同じ規則）。
    pub(crate) fn dict_update_from(
        &mut self,
        d: &crate::interpreter::DictRef,
        evaled: Vec<(Option<String>, Value, bool)>,
        fname: &str,
    ) -> Result<(), String> {
        let (named, positional): (Vec<_>, Vec<_>) = evaled.into_iter().partition(|(k, _, _)| k.is_some());
        if positional.len() > 1 {
            return Err(format!("TypeError: {fname} expected at most 1 argument, got {}", positional.len()));
        }
        if let Some((_, src, _)) = positional.into_iter().next() {
            let pairs: Vec<(Value, Value)> = match src {
                Value::Dict(m) => m.borrow().all_pairs(),
                other => {
                    let mut out = Vec::new();
                    for (i, item) in self.drain_iterable(other)?.into_iter().enumerate() {
                        let elems = match &item {
                            Value::Tuple(t) => t.all_values().to_vec(),
                            Value::List(l) => l.borrow().to_vec(),
                            _ => {
                                return Err(format!(
                                    "TypeError: cannot convert dictionary update sequence element #{i} to a sequence"
                                ))
                            }
                        };
                        let [k, v]: [Value; 2] = elems.try_into().map_err(|e: Vec<Value>| {
                            format!(
                                "ValueError: dictionary update sequence element #{i} has length {}; 2 is required",
                                e.len()
                            )
                        })?;
                        out.push((k, v));
                    }
                    out
                }
            };
            for (k, v) in pairs {
                self.dict_store_checked(d, k, v)?;
            }
        }
        for (k, v, _) in named {
            self.dict_store_checked(d, Value::str(k.expect("partitioned by is_some").as_str()), v)?;
        }
        Ok(())
    }

    // ── 集計（タスク 3-2）──────────────────────────────────────────────────────

    /// 回す値をジェネレータの状態にする（`for` と同じ規則）。回せなければ CPython と同じ文言の `TypeError`。
    fn py_iter_state(&mut self, v: Value) -> Result<crate::interpreter::value::GenRef, String> {
        let type_name = self.type_name(&v).to_string();
        match self.make_for_iterator(v) {
            Ok(Value::Generator(state)) => Ok(state),
            _ => Err(format!("TypeError: '{type_name}' object is not iterable")),
        }
    }

    /// `all(it)` / `any(it)`。**途中で決まったら止める**（無限のジェネレータでも決まれば返る・CPython と同じ）。
    pub(crate) fn py_all_any(&mut self, args: Vec<Value>, want_all: bool) -> Result<Value, String> {
        let fname = if want_all { "all" } else { "any" };
        let [it]: [Value; 1] = args.try_into().map_err(|a: Vec<Value>| {
            format!("TypeError: {fname}() takes exactly one argument ({} given)", a.len())
        })?;
        let state = self.py_iter_state(it)?;
        while let Some(v) = self.gen_next(&state)? {
            let t = self.eval_truthy(&v)?;
            if t != want_all {
                return Ok(Value::Bool(t));
            }
        }
        Ok(Value::Bool(want_all))
    }

    /// `key=` の関数を当てた値（無ければその値）。
    fn py_key_of(&mut self, key: &Option<Value>, item: &Value) -> Result<Value, String> {
        match key {
            Some(f) => self.call_value_evaled(f.clone(), vec![(None, item.clone(), false)], "key", None, 0),
            None => Ok(item.clone()),
        }
    }

    /// `a < b`（`__lt__` も使う）の真偽。並べ替えと `min` / `max` の比較の唯一の入口。
    fn py_less(&mut self, op: crate::ast::BinOp, a: &Value, b: &Value) -> Result<bool, String> {
        let r = self.apply_binop_dyn(&op, a.clone(), b.clone())?;
        self.eval_truthy(&r)
    }

    /// `min(...)` / `max(...)`（`key=` / `default=`）。CPython と同じく、引数が 1 つなら回す値、2 つ以上なら引数そのもの。
    /// 同じ大きさなら**最初のもの**（`max` は `item > best`、`min` は `item < best` のときだけ入れ替える）。
    pub(crate) fn py_min_max(&mut self, args: Vec<Value>, mut kw: Vec<(String, Value)>, is_max: bool) -> Result<Value, String> {
        let fname = if is_max { "max" } else { "min" };
        let key = take_kw(&mut kw, "key").filter(|k| !matches!(k, Value::None));
        let default = take_kw(&mut kw, "default");
        reject_extra_kw(fname, &kw)?;
        let items = match args.len() {
            0 => return Err(format!("TypeError: {fname} expected at least 1 argument, got 0")),
            1 => self.drain_iterable(args.into_iter().next().expect("len 1"))?,
            _ if default.is_some() => {
                return Err(format!(
                    "TypeError: Cannot specify a default for {fname}() with multiple positional arguments"
                ))
            }
            _ => args,
        };
        let op = if is_max { crate::ast::BinOp::Gt } else { crate::ast::BinOp::Lt };
        let mut best: Option<(Value, Value)> = None;
        for item in items {
            let k = self.py_key_of(&key, &item)?;
            let replace = match &best {
                None => true,
                Some((_, bk)) => self.py_less(op.clone(), &k, &bk.clone())?,
            };
            if replace {
                best = Some((item, k));
            }
        }
        match (best, default) {
            (Some((item, _)), _) => Ok(item),
            (None, Some(d)) => Ok(d),
            (None, None) => Err(format!("ValueError: {fname}() iterable argument is empty")),
        }
    }

    /// `sum(it, start=0)`。CPython 3.12 の `sum` と同じ 3 段:
    /// 1. 結果が int の間は int を足す（`bool` は `int`）
    /// 2. 結果が float になったら、float は **Neumaier の補償つき**で足す（int はそのまま足す）
    /// 3. それ以外は `+` で足す
    /// ⚠ 文字列は CPython と同じく `TypeError`（`''.join` を促す）。
    pub(crate) fn py_sum(&mut self, args: Vec<Value>, mut kw: Vec<(String, Value)>) -> Result<Value, String> {
        let n = args.len();
        let mut it = args.into_iter();
        let iterable = it
            .next()
            .ok_or_else(|| format!("TypeError: sum() takes at least 1 positional argument ({n} given)"))?;
        let start = match (it.next(), take_kw(&mut kw, "start")) {
            (Some(_), Some(_)) => return Err("TypeError: sum() got multiple values for argument 'start'".to_string()),
            (Some(s), None) | (None, Some(s)) => s,
            (None, None) => Value::Int(0),
        };
        if it.next().is_some() {
            return Err(format!("TypeError: sum() takes at most 2 arguments ({n} given)"));
        }
        reject_extra_kw("sum", &kw)?;
        if matches!(start, Value::Str(_)) {
            return Err("TypeError: sum() can't sum strings [use ''.join(seq) instead]".to_string());
        }
        let state = self.py_iter_state(iterable)?;
        let add = |me: &mut Self, a: Value, b: Value| -> Result<Value, String> {
            let b = if let Value::Bool(x) = b { Value::Int(x as i64) } else { b };
            me.apply_binop_dyn(&crate::ast::BinOp::Add, a, b)
        };
        let mut result = if let Value::Bool(x) = start { Value::Int(x as i64) } else { start };
        // 1. int の段
        if matches!(result, Value::Int(_)) {
            loop {
                match self.gen_next(&state)? {
                    None => return Ok(result),
                    Some(v @ (Value::Int(_) | Value::Bool(_))) => result = add(self, result, v)?,
                    Some(v) => {
                        result = add(self, result, v)?;
                        break;
                    }
                }
            }
        }
        // 2. float の段（Neumaier の補償つき・CPython 3.12）
        if let Value::Float(f0) = result {
            let (mut f, mut c) = (f0, 0.0f64);
            loop {
                match self.gen_next(&state)? {
                    None => {
                        if c != 0.0 && c.is_finite() {
                            f += c;
                        }
                        return Ok(Value::Float(f));
                    }
                    Some(Value::Float(x)) => {
                        let t = f + x;
                        if f.abs() >= x.abs() {
                            c += (f - t) + x;
                        } else {
                            c += (x - t) + f;
                        }
                        f = t;
                    }
                    Some(Value::Int(v)) => f += v as f64,
                    Some(Value::Bool(b)) => f += b as i64 as f64,
                    Some(v) => {
                        if c != 0.0 && c.is_finite() {
                            f += c;
                        }
                        result = add(self, Value::Float(f), v)?;
                        break;
                    }
                }
            }
        }
        // 3. ほかは `+`
        while let Some(v) = self.gen_next(&state)? {
            result = add(self, result, v)?;
        }
        Ok(result)
    }

    /// `reversed(seq)`。list / tuple / str / bytes（1 バイトずつの int）/ dict（キー）・`__reversed__` を持つインスタンス。
    /// ⚠ bytes は以前 `not reversible` だった（CPython は列として逆にできる・6-6 の表で見つけた）。
    /// ⚠ CPython と同じく、ジェネレータのような「長さの無い回すだけの値」は逆にできない（`TypeError`）。
    pub(crate) fn py_reversed(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [seq]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: reversed expected 1 argument, got {}", a.len()))?;
        let items: Vec<Value> = match &seq {
            Value::List(l) => l.borrow().iter_values().rev().collect(),
            Value::Tuple(t) => t.all_values().iter().rev().cloned().collect(),
            Value::Str(s) => s.chars().rev().map(|c| Value::char_str(c)).collect(),
            Value::Bytes(b) => b.iter().rev().map(|&x| Value::Int(x as i64)).collect(),
            Value::Dict(d) => d.borrow().all_keys().into_iter().rev().collect(),
            Value::FrozenList { .. } => self.drain_iterable(seq.clone())?.into_iter().rev().collect(),
            Value::Instance(inst) if inst.borrow().class().methods.contains_key("__reversed__") => {
                return self.eval_method_call_evaled(seq.clone(), "__reversed__", vec![]);
            }
            other => return Err(format!("TypeError: '{}' object is not reversible", self.type_name(other))),
        };
        Ok(Value::Generator(crate::interpreter::value::SharedColl::from_data(
            crate::interpreter::GeneratorState::materialized(items),
        )))
    }

    /// `abs(x)`。int / float / bool・complex は大きさ（`hypot`）・`__abs__` を持つインスタンス。
    pub(crate) fn py_abs(&mut self, args: Vec<Value>) -> Result<Value, String> {
        if let Some(r) = self.builtin_fast(super::FastBuiltin::Abs, &args) {
            return Ok(r);
        }
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: abs() takes exactly one argument ({} given)", a.len()))?;
        match &x {
            // 高速パスに乗らなかった int は `abs(i64::MIN)`（open_bugs.md の #22）
            Value::Int(n) => n.checked_abs().map(Value::Int).ok_or_else(|| crate::interpreter::ops::int_overflow(7)),
            Value::UInt(n) => Ok(Value::UInt(*n)),
            Value::Bool(b) => Ok(Value::Int(*b as i64)),
            Value::Complex(re, im) => Ok(Value::Float(re.hypot(*im))),
            Value::Instance(inst) if inst.borrow().class().methods.contains_key("__abs__") => {
                self.eval_method_call_evaled(x.clone(), "__abs__", vec![])
            }
            other => Err(format!("TypeError: bad operand type for abs(): '{}'", self.type_name(other))),
        }
    }

    /// `sqrt(x)`。int / uint / bool / float を受け、常に float を返す（CPU の平方根命令 = `f64::sqrt`・IEEE 754 で正確に丸める）。
    /// - 負の数は `ValueError: math domain error`（CPython の `math.sqrt` と同じ。Rust の `NaN` で黙って返さない）。
    /// - `NaN` は `NaN`、`+inf` は `+inf`、`-0.0` は `-0.0`（`-0.0 < 0.0` は偽なのでエラーにならない）。
    /// - int は f64 へ丸めてから取る（`i64` / `u64` の範囲は f64 に必ず収まるので溢れない）。
    pub(crate) fn py_sqrt(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: sqrt() takes exactly one argument ({} given)", a.len()))?;
        let f = self.real_arg(&x)?;
        if f < 0.0 {
            return Err("ValueError: math domain error".to_string());
        }
        Ok(Value::Float(f.sqrt()))
    }

    /// `cbrt(x)`。int / uint / bool / float を受け、常に float を返す（`f64::cbrt`）。
    /// 立方根は負の数にも実数で定まるので、`sqrt` と違い定義域のエラーはない（`cbrt(-8)` は `-2.0`・CPython の `math.cbrt` と同じ）。
    /// `NaN` / 無限大 / `-0.0` はそのまま返す。
    pub(crate) fn py_cbrt(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: cbrt() takes exactly one argument ({} given)", a.len()))?;
        Ok(Value::Float(self.real_arg(&x)?.cbrt()))
    }

    /// `exp(x, base=e)` / `log(x, base=e)`（任意の底の指数・対数の**汎用関数**）。
    /// - `exp(x, base)` は `base ** x`、`log(x, base)` は底 `base` の対数。底を省くと自然対数の底 e。
    /// - `x` / `base` は int / uint / bool / float（位置でもキーワードでも渡せる）。戻り値は常に float。
    /// - エラーは CPython の `math` と同じ文言: `ValueError: math domain error`（`log` の `x <= 0`・底が 0 以下）、
    ///   `ZeroDivisionError`（`log` の底が 1）、`OverflowError: math range error`（有限の入力で結果が溢れた）。
    /// - 本体は [`exp_with_base`] / [`log_with_base`]（`exp2` / `exp10` / `log2` / `log10` も同じ関数を通る）。
    pub(crate) fn py_exp_log(
        &mut self,
        name: &str,
        args: Vec<Value>,
        mut kw: Vec<(String, Value)>,
    ) -> Result<Value, String> {
        let n = args.len();
        let mut it = args.into_iter();
        let x = it
            .next()
            .or_else(|| take_kw(&mut kw, "x"))
            .ok_or_else(|| format!("TypeError: {name}() missing required argument 'x' (pos 1)"))?;
        let base = match (it.next(), take_kw(&mut kw, "base")) {
            (Some(_), Some(_)) => return Err(format!("TypeError: {name}() got multiple values for argument 'base'")),
            (a, b) => a.or(b),
        };
        if it.next().is_some() {
            return Err(format!("TypeError: {name}() takes at most 2 arguments ({n} given)"));
        }
        reject_extra_kw(name, &kw)?;
        let x = self.real_arg(&x)?;
        let base = base.map(|b| self.real_arg(&b)).transpose()?;
        let r = if name == "exp" { exp_with_base(x, base)? } else { log_with_base(x, base)? };
        Ok(Value::Float(r))
    }

    /// `exp2(x)` / `exp10(x)` / `log2(x)` / `log10(x)`（底を 2 / 10 に決めた版。汎用関数と同じ本体を通る）。
    pub(crate) fn py_fixed_base_fn(&mut self, name: &str, args: Vec<Value>) -> Result<Value, String> {
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: {name}() takes exactly one argument ({} given)", a.len()))?;
        let x = self.real_arg(&x)?;
        let r = match name {
            "exp2" => exp_with_base(x, Some(2.0))?,
            "exp10" => exp_with_base(x, Some(10.0))?,
            "log2" => log_with_base(x, Some(2.0))?,
            "log10" => log_with_base(x, Some(10.0))?,
            other => return Err(format!("NameError: '{other}' is not a fixed-base math function")),
        };
        Ok(Value::Float(r))
    }

    /// 数学関数の引数（int / uint / bool / float）を f64 にする。それ以外は CPython と同じ `TypeError`。
    fn real_arg(&self, v: &Value) -> Result<f64, String> {
        match v {
            Value::Int(n) => Ok(*n as f64),
            Value::UInt(n) => Ok(*n as f64),
            Value::Bool(b) => Ok(*b as i64 as f64),
            Value::Float(f) => Ok(*f),
            other => Err(format!("TypeError: must be real number, not {}", self.type_name(other))),
        }
    }

    /// `round(x, ndigits=None)`。CPython と同じく**偶数への丸め**:
    /// - 桁が無ければ int（float は `round_ties_even`・NaN / 無限大は CPython と同じエラー）
    /// - 桁があれば同じ型。float は**正確な 10 進の値**で丸める（CPython の `_Py_dg_dtoa` の mode 3 と同じ）ので、
    ///   `round(2.675, 2)` は `2.67`（2.675 の実際の値は 2.67499999…）
    /// - `__round__` を持つインスタンスはそれを呼ぶ
    pub(crate) fn py_round(&mut self, args: Vec<Value>, mut kw: Vec<(String, Value)>) -> Result<Value, String> {
        let n = args.len();
        let mut it = args.into_iter();
        let x = it
            .next()
            .or_else(|| take_kw(&mut kw, "number"))
            .ok_or_else(|| "TypeError: round() missing required argument 'number' (pos 1)".to_string())?;
        let nd = match (it.next(), take_kw(&mut kw, "ndigits")) {
            (Some(_), Some(_)) => return Err("TypeError: round() got multiple values for argument 'ndigits'".to_string()),
            (a, b) => a.or(b),
        };
        if it.next().is_some() {
            return Err(format!("TypeError: round() takes at most 2 arguments ({n} given)"));
        }
        reject_extra_kw("round", &kw)?;
        if let Value::Instance(inst) = &x {
            if inst.borrow().class().methods.contains_key("__round__") {
                let mut a = Vec::new();
                if let Some(d) = nd {
                    a.push((None, d, false));
                }
                return self.eval_method_call_evaled(x.clone(), "__round__", a);
            }
        }
        let nd: Option<i64> = match nd {
            None | Some(Value::None) => None,
            Some(Value::Int(i)) => Some(i),
            Some(Value::Bool(b)) => Some(b as i64),
            Some(other) => {
                return Err(format!(
                    "TypeError: '{}' object cannot be interpreted as an integer",
                    self.type_name(&other)
                ))
            }
        };
        match x {
            Value::Int(v) => Ok(Value::Int(match nd {
                Some(d) if d < 0 => round_int_half_even(v, -d),
                _ => v,
            })),
            Value::Bool(b) => Ok(Value::Int(b as i64)),
            Value::Float(f) => match nd {
                None => {
                    if f.is_nan() {
                        Err("ValueError: cannot convert float NaN to integer".to_string())
                    } else if f.is_infinite() {
                        Err("OverflowError: cannot convert float infinity to integer".to_string())
                    } else {
                        Ok(Value::Int(f.round_ties_even() as i64))
                    }
                }
                Some(d) => Ok(Value::Float(round_float_digits(f, d))),
            },
            other => Err(format!("TypeError: type {} doesn't define __round__ method", self.type_name(&other))),
        }
    }

    /// `divmod(a, b)`。int は `(a // b, a % b)`（`ops::py_floor_div` / `py_mod`）、float は CPython の `_float_div_mod`。
    pub(crate) fn py_divmod(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [a, b]: [Value; 2] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: divmod expected 2 arguments, got {}", a.len()))?;
        let as_int = |v: &Value| match v {
            Value::Int(i) => Some(*i),
            Value::Bool(x) => Some(*x as i64),
            _ => None,
        };
        let as_float = |v: &Value| match v {
            Value::Float(f) => Some(*f),
            Value::Int(i) => Some(*i as f64),
            Value::Bool(x) => Some(*x as i64 as f64),
            _ => None,
        };
        if let (Some(x), Some(y)) = (as_int(&a), as_int(&b)) {
            if y == 0 {
                return Err("ZeroDivisionError: integer division or modulo by zero".to_string());
            }
            let q = crate::interpreter::ops::py_floor_div(x, y).ok_or_else(|| crate::interpreter::ops::int_overflow(5))?;
            let r = crate::interpreter::ops::py_mod(x, y);
            return Ok(self.vm_build_tuple(vec![Value::Int(q), Value::Int(r)]));
        }
        if let (Some(x), Some(y)) = (as_float(&a), as_float(&b)) {
            if y == 0.0 {
                return Err("ZeroDivisionError: float divmod()".to_string());
            }
            let (q, r) = crate::interpreter::ops::py_float_div_mod(x, y);
            return Ok(self.vm_build_tuple(vec![Value::Float(q), Value::Float(r)]));
        }
        if let Value::Instance(inst) = &a {
            if inst.borrow().class().methods.contains_key("__divmod__") {
                return self.eval_method_call_evaled(a.clone(), "__divmod__", vec![(None, b, false)]);
            }
        }
        Err(format!(
            "TypeError: unsupported operand type(s) for divmod(): '{}' and '{}'",
            self.type_name(&a),
            self.type_name(&b)
        ))
    }

    /// `pow(base, exp, mod=None)`。2 引数は `**` と同じ。3 引数は整数の冪剰余（負の指数は逆元・CPython 3.8+）、
    /// 結果の符号は法と同じ（CPython の `%` と同じ）。
    pub(crate) fn py_pow(&mut self, args: Vec<Value>, mut kw: Vec<(String, Value)>) -> Result<Value, String> {
        let n = args.len();
        let mut it = args.into_iter();
        let base = it.next().or_else(|| take_kw(&mut kw, "base"));
        let exp = it.next().or_else(|| take_kw(&mut kw, "exp"));
        let modulus = it.next().or_else(|| take_kw(&mut kw, "mod"));
        if it.next().is_some() {
            return Err(format!("TypeError: pow() takes at most 3 arguments ({n} given)"));
        }
        reject_extra_kw("pow", &kw)?;
        let (Some(base), Some(exp)) = (base, exp) else {
            return Err(format!("TypeError: pow() missing required argument (pos {})", n + 1));
        };
        let modulus = match modulus {
            None | Some(Value::None) => return self.apply_binop_dyn(&crate::ast::BinOp::Pow, base, exp),
            Some(m) => m,
        };
        let as_int = |v: &Value| match v {
            Value::Int(i) => Some(*i),
            Value::Bool(x) => Some(*x as i64),
            _ => None,
        };
        let (Some(b), Some(e), Some(m)) = (as_int(&base), as_int(&exp), as_int(&modulus)) else {
            return Err("TypeError: pow() 3rd argument not allowed unless all arguments are integers".to_string());
        };
        if m == 0 {
            return Err("ValueError: pow() 3rd argument cannot be 0".to_string());
        }
        let am = (m as i128).abs();
        let mut b = (b as i128).rem_euclid(am);
        let mut e = e as i128;
        if e < 0 {
            b = mod_inverse(b, am).ok_or_else(|| "ValueError: base is not invertible for the given modulus".to_string())?;
            e = -e;
        }
        let mut r: i128 = 1 % am;
        while e > 0 {
            if e & 1 == 1 {
                r = r * b % am;
            }
            b = b * b % am;
            e >>= 1;
        }
        if m < 0 && r != 0 {
            r -= am;
        }
        Ok(Value::Int(r as i64))
    }

    /// 値を**安定に**並べ替える（`sorted` / `list.sort` の唯一の実装・タスク 3-2）。比較は `<` だけ（CPython と同じ）。
    /// `reverse=True` は CPython と同じく「逆にして並べ、また逆にする」ので、等しいものの順は保たれる。
    /// ⚠ 並べ方はボトムアップのマージソート（CPython は timsort）。全順序なら結果は同じ。比べられない値に
    ///   当たったら、その比較の `TypeError` で止まる。比べる値が全部同じ組み込みの型なら [`sort_plain`]。
    pub(crate) fn py_sort_values(&mut self, items: Vec<Value>, key: Option<Value>, reverse: bool) -> Result<Vec<Value>, String> {
        if key.is_none() {
            if let Some(out) = sort_plain_copy(&items, reverse) {
                return Ok(out);
            }
        }
        let mut pairs: Vec<(Value, Value)> = Vec::with_capacity(items.len());
        for item in items {
            let k = self.py_key_of(&key, &item)?;
            pairs.push((k, item));
        }
        if key.is_some() && sort_plain(&mut pairs, |(k, _)| k, reverse) {
            return Ok(pairs.into_iter().map(|(_, v)| v).collect());
        }
        if reverse {
            pairs.reverse();
        }
        let n = pairs.len();
        let mut width = 1;
        while width < n {
            let mut dst: Vec<(Value, Value)> = Vec::with_capacity(n);
            let mut lo = 0;
            while lo < n {
                let mid = (lo + width).min(n);
                let hi = (lo + 2 * width).min(n);
                let (mut a, mut b) = (lo, mid);
                while a < mid && b < hi {
                    // 右が左より**真に小さい**ときだけ右を先に出す（安定）。
                    if self.py_less(crate::ast::BinOp::Lt, &pairs[b].0, &pairs[a].0)? {
                        dst.push(pairs[b].clone());
                        b += 1;
                    } else {
                        dst.push(pairs[a].clone());
                        a += 1;
                    }
                }
                dst.extend_from_slice(&pairs[a..mid]);
                dst.extend_from_slice(&pairs[b..hi]);
                lo = hi;
            }
            pairs = dst;
            width *= 2;
        }
        if reverse {
            pairs.reverse();
        }
        Ok(pairs.into_iter().map(|(_, v)| v).collect())
    }

    /// `sorted(it, key=None, reverse=False)`。
    pub(crate) fn py_sorted(&mut self, args: Vec<Value>, mut kw: Vec<(String, Value)>) -> Result<Value, String> {
        let [it]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: sorted expected 1 argument, got {}", a.len()))?;
        let key = take_kw(&mut kw, "key").filter(|k| !matches!(k, Value::None));
        let reverse = match take_kw(&mut kw, "reverse") {
            Some(r) => self.eval_truthy(&r)?,
            None => false,
        };
        reject_extra_kw("sorted", &kw)?;
        // 数だけ・文字列だけの列は、配列を写さずに鍵だけを並べる（`builtin_fast` の `sorted` と同じ）
        if key.is_none() {
            let fast = match &it {
                Value::List(l) => sort_plain_list(&l.borrow(), reverse),
                Value::Tuple(t) => sort_plain_copy(t.all_values(), reverse).map(ListData::from),
                _ => None,
            };
            if let Some(out) = fast {
                return Ok(Value::List(crate::interpreter::ListRef::from_data(out)));
            }
        }
        // 並べた `list` は元の配列の種類を保つ（2-4 の ②）
        let kind = list_kind(&it);
        // 組み込みの列は、要素の配列をそのまま写す（イテレータで 1 つずつ取り出さない）
        let items = match it {
            Value::List(l) => l.borrow().to_vec(),
            Value::Tuple(t) => t.all_values().to_vec(),
            it => self.drain_iterable(it)?,
        };
        let out = self.py_sort_values(items, key, reverse)?;
        Ok(Value::List(packed_list(out, kind)))
    }

    // ── 変換・遅延の組み込み（タスク 3-3）──────────────────────────────────────

    /// 遅延の組み込みの本体（`py_lazy_prelude`）を呼んでジェネレータを得る。
    fn py_call_lazy(&mut self, gen_name: &str, args: Vec<Value>, shown: &str) -> Result<Value, String> {
        let gen_fn = py_lazy_prelude(gen_name)?;
        let evaled = args.into_iter().map(|v| (None, v, false)).collect();
        self.call_value_evaled(gen_fn, evaled, shown, None, 0)
    }

    /// 回す値を**先に**イテレータにする（`map(f, 5)` を呼んだ時点で `TypeError`・CPython と同じ）。
    fn py_eager_iter(&mut self, v: Value) -> Result<Value, String> {
        Ok(Value::Generator(self.py_iter_state(v)?))
    }

    /// `enumerate(it, start=0)`。**遅延**のジェネレータ（python_builtins_plan.md のタスク 3-5）。
    ///
    /// 取り出すたびに元を 1 つ進めるので、ジェネレータと同じに振る舞う: 作った時点では何も取り出さない・
    /// 途中で抜ければ残りは取り出さない・元と位置を共有する（`enumerate(g)` の後で `next(g)` は続き）・無限の列も使える。
    /// ⚠ 以前は元を**先に全部取り出して**から組の列を作っていた（無限の列で終わらず、元は空になっていた）。
    pub(crate) fn py_enumerate(&mut self, iterable: Value, start: i64) -> Result<Value, String> {
        let source = self.py_iter_state(iterable)?;
        Ok(Self::pair_iterator(PairSource::Enumerate { source, next: start }))
    }

    /// 2 つの値の組を作る反復子の値（`enumerate` / `zip` / `for k, v in d.items()`・speed_plan.md 3-7）。
    /// ⚠ `enumerate` / `zip` は、以前は Arrow で書いたジェネレータ（`__py_enumerate` / `__py_zip2`）で、1 つ取り出すたびに本体を再開していた。
    pub(crate) fn pair_iterator(source: PairSource) -> Value {
        Value::Generator(crate::interpreter::value::SharedColl::from_data(crate::interpreter::GeneratorState::pairs(source)))
    }

    /// `zip(*iterables)`。**遅延**のジェネレータ（タスク 3-5）。取り出すたびに各列を前から順に 1 つ進め、どれかが
    /// 尽きたらそこで終わる（それより後ろの列は進めない・CPython と同じ）。
    /// ⚠ 以前は全部の列を**先に最後まで取り出して**いた（長い方・無限の列も回し切った）。
    pub(crate) fn py_zip(&mut self, iterables: Vec<Value>) -> Result<Value, String> {
        let its = iterables.into_iter().map(|v| self.py_iter_state(v)).collect::<Result<Vec<_>, _>>()?;
        // 2 つの列（いちばん多い形）は、組を作る Rust の反復子（3-7）。ほかは Arrow で書いたジェネレータ。
        if let [first, second] = its.as_slice() {
            let (first, second) = (first.clone(), second.clone());
            return Ok(Self::pair_iterator(PairSource::Zip { first, second }));
        }
        let its = its.into_iter().map(Value::Generator).collect();
        self.py_call_lazy(
            "__py_zip",
            vec![Value::List(crate::interpreter::ListRef::new(its))],
            "zip",
        )
    }

    /// `next(it)` / `next(it, default)`（タスク 3-5）。尽きていれば `default` を返す（無ければ `EndOfIteration`・
    /// `StopIteration` の子なので `except StopIteration` で捕まる）。インスタンスは `__next__` を呼び、それが
    /// `StopIteration`（その子を含む）を出したら `default`。
    pub(crate) fn py_next(&mut self, it: Value, default: Option<Value>) -> Result<Value, String> {
        match it {
            Value::Generator(state) => match self.gen_next(&state)? {
                Some(v) => Ok(v),
                None => default.ok_or_else(|| "EndOfIteration: generator is exhausted".to_string()),
            },
            v @ Value::Instance(_) => {
                let r = self.eval_method_call_evaled(v, "__next__", vec![]);
                match (r, default) {
                    (Err(e), Some(d)) if self.is_stop_iteration(&e) => Ok(d),
                    (r, _) => r,
                }
            }
            // CPython の反復子（型を宣言していない Python の関数が返したジェネレータなど・open_bugs.md の #23）。要素は `for` と同じく
            // Arrow の値にする。尽きたら CPython と同じ `StopIteration`（`default` があればそれ）
            Value::PyObject(h) => match crate::interpreter::py_interop::py_next_item(&h)? {
                Some(v) => Ok(v),
                None => default.ok_or_else(|| "StopIteration".to_string()),
            },
            other => Err(format!("TypeError: '{}' object is not an iterator", self.type_name(&other))),
        }
    }

    /// エラーが `StopIteration`（その子の `EndOfIteration` を含む）か。送出した例外（`raise StopIteration`）なら
    /// それを取り除く（`next(it, default)` が受け止めるので）。
    pub(crate) fn is_stop_iteration(&mut self, e: &str) -> bool {
        if e == crate::interpreter::RAISE_SENTINEL {
            let is_stop = matches!(
                self.current_exception.as_ref().map(|r| &r.exception),
                Some(Value::Instance(i)) if i.borrow().class().is_a("StopIteration")
            );
            if is_stop {
                self.current_exception = None;
            }
            return is_stop;
        }
        e.starts_with("EndOfIteration") || e.starts_with("StopIteration")
    }

    /// エラーが `AttributeError`（その派生を含む）か。送出した例外（Python の `raise AttributeError(..)`）なら
    /// それを取り除く（受け止めて既定値・`__getattr__` へ進むので・[`Self::is_stop_iteration`] と同じ形）。
    /// `getattr(o, k, d)` / `hasattr` / `__getattr__` への切り替え（known_bugs.md の #11）が使う。
    /// ⚠ 以前は文言の頭だけを見ていたので、`__getattr__` や property の getter が `raise` した `AttributeError` を
    ///   `getattr` の既定値・`hasattr` が受け止めなかった。
    pub(crate) fn is_attribute_error(&mut self, e: &str) -> bool {
        if e == crate::interpreter::RAISE_SENTINEL {
            let is_attr = matches!(
                self.current_exception.as_ref().map(|r| &r.exception),
                Some(Value::Instance(i)) if i.borrow().class().is_a("AttributeError")
            );
            if is_attr {
                self.current_exception = None;
            }
            return is_attr;
        }
        e.starts_with("AttributeError")
    }

    /// `map(f, *iterables)`。**遅延**（取り出すたびに `f` を呼ぶ・CPython と同じ）。
    /// 回す値が 2 つ以上のときは `zip`（遅延・タスク 3-5）で組にしてから呼ぶ。
    pub(crate) fn py_map(&mut self, args: Vec<Value>) -> Result<Value, String> {
        if args.len() < 2 {
            return Err("TypeError: map() must have at least two arguments.".to_string());
        }
        let mut it = args.into_iter();
        let f = it.next().expect("len >= 2");
        let rest: Vec<Value> = it.collect();
        if rest.len() == 1 {
            let src = self.py_eager_iter(rest.into_iter().next().expect("len 1"))?;
            self.py_call_lazy("__py_map", vec![f, src], "map")
        } else {
            let zipped = self.py_zip(rest)?;
            self.py_call_lazy("__py_map_star", vec![f, zipped], "map")
        }
    }

    /// `filter(f, it)`。**遅延**。`f` が `None` なら値の真偽で選ぶ（CPython と同じ）。
    pub(crate) fn py_filter(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [f, it]: [Value; 2] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: filter expected 2 arguments, got {}", a.len()))?;
        let src = self.py_eager_iter(it)?;
        match f {
            Value::None => self.py_call_lazy("__py_filter_truthy", vec![src], "filter"),
            f => self.py_call_lazy("__py_filter", vec![f, src], "filter"),
        }
    }

    /// `iter(x)` / `iter(f, sentinel)`。1 引数は `for` と同じイテレータ（ジェネレータは自分自身）。
    /// 2 引数は `f()` が `sentinel` と等しくなるまで呼ぶ**遅延**のイテレータ。
    pub(crate) fn py_iter(&mut self, args: Vec<Value>) -> Result<Value, String> {
        match <[Value; 2]>::try_from(args) {
            Ok([f, sentinel]) => {
                if !self.py_callable(&f) {
                    return Err("TypeError: iter(v, w): v must be callable".to_string());
                }
                self.py_call_lazy("__py_iter_call", vec![f, sentinel], "iter")
            }
            Err(args) => match <[Value; 1]>::try_from(args) {
                Ok([x]) => self.py_eager_iter(x),
                Err(a) => Err(format!("TypeError: iter expected at most 2 arguments, got {}", a.len())),
            },
        }
    }

    /// `for line in f`（ファイルの行・python_builtins_plan.md のタスク 5-4）。取り出すたびに `f.readline()` を呼ぶ
    /// **遅延**のイテレータ（CPython と同じく位置が 1 行ずつ進むので、途中で抜けて `readline()` を続けられる）。
    /// 閉じたファイルは回す前にエラー（Python の形は CPython の文言）。
    pub(crate) fn py_file_lines(&mut self, file: Value) -> Result<Value, String> {
        if let Value::FileObject(fd) = &file {
            let fd = fd.borrow();
            if fd.is_closed {
                return Err(if fd.py_mode.is_some() {
                    "ValueError: I/O operation on closed file.".to_string()
                } else {
                    "IOError: I/O operation on closed file".to_string()
                });
            }
        }
        self.py_call_lazy("__py_file_lines", vec![file], "file")
    }

    /// `hash(x)`。辞書・集合の鍵と同じ値（`hash_value`）。⚠ 値そのものは CPython と違う（文字列の乱数化なども無い）。
    pub(crate) fn py_hash(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: hash() takes exactly one argument ({} given)", a.len()))?;
        Ok(Value::Int(self.hash_value(&x)? as i64))
    }

    /// `ord(c)` / `chr(i)`。文言は CPython と同じ。
    pub(crate) fn py_ord_chr(&mut self, args: Vec<Value>, is_ord: bool) -> Result<Value, String> {
        let fname = if is_ord { "ord" } else { "chr" };
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: {fname}() takes exactly one argument ({} given)", a.len()))?;
        if is_ord {
            if let Some(n) = super::fast_ord(&x) {
                return Ok(Value::Int(n));
            }
            return match &x {
                Value::Str(s) => Err(format!(
                    "TypeError: ord() expected a character, but string of length {} found",
                    s.chars().count()
                )),
                other => Err(format!(
                    "TypeError: ord() expected string of length 1, but {} found",
                    self.type_name(other)
                )),
            };
        }
        let i = self.py_index_int(&x)?;
        u32::try_from(i)
            .ok()
            .and_then(char::from_u32)
            .map(|c| Value::char_str(c))
            .ok_or_else(|| "ValueError: chr() arg not in range(0x110000)".to_string())
    }

    /// `hex(i)` / `oct(i)` / `bin(i)`（接頭辞つき・負数は `-0x..`・CPython と同じ）。
    pub(crate) fn py_int_to_base(&mut self, args: Vec<Value>, base: u32) -> Result<Value, String> {
        let fname = match base {
            16 => "hex",
            8 => "oct",
            _ => "bin",
        };
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: {fname}() takes exactly one argument ({} given)", a.len()))?;
        let i = self.py_index_int(&x)?;
        let mag = (i as i128).unsigned_abs();
        let body = match base {
            16 => format!("0x{mag:x}"),
            8 => format!("0o{mag:o}"),
            _ => format!("0b{mag:b}"),
        };
        Ok(Value::str(if i < 0 { format!("-{body}") } else { body }))
    }

    /// 整数として読める値（int / bool・`__index__` を持つインスタンス）。ほかは CPython と同じ `TypeError`。
    fn py_index_int(&mut self, x: &Value) -> Result<i64, String> {
        match x {
            Value::Int(i) => Ok(*i),
            Value::Bool(b) => Ok(*b as i64),
            Value::Instance(inst) if inst.borrow().class().methods.contains_key("__index__") => {
                match self.eval_method_call_evaled(x.clone(), "__index__", vec![])? {
                    Value::Int(i) => Ok(i),
                    other => Err(format!(
                        "TypeError: __index__ returned non-int (type {})",
                        self.type_name(&other)
                    )),
                }
            }
            other => Err(format!(
                "TypeError: '{}' object cannot be interpreted as an integer",
                self.type_name(other)
            )),
        }
    }

    /// `ascii(x)`。`repr(x)` の非 ASCII を `\xhh` / `\uhhhh` / `\Uhhhhhhhh` にする（CPython と同じ）。
    pub(crate) fn py_ascii(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: ascii() takes exactly one argument ({} given)", a.len()))?;
        let r = self.display_repr(&x);
        let mut out = String::with_capacity(r.len());
        for c in r.chars() {
            let cp = c as u32;
            if cp < 0x80 {
                out.push(c);
            } else if cp < 0x100 {
                out.push_str(&format!("\\x{cp:02x}"));
            } else if cp < 0x10000 {
                out.push_str(&format!("\\u{cp:04x}"));
            } else {
                out.push_str(&format!("\\U{cp:08x}"));
            }
        }
        Ok(Value::str(out))
    }

    /// クラス `c` が `base` 自身か、その派生か（`isinstance` / `issubclass` の**唯一の**判定・タスク 2-1 / 2-4）。
    ///
    /// 同じクラスはクラスの型記述子（`ClassValue::desc`）で見る。派生は祖先の名前（`bases`）で見る。モジュールで定義した基底は
    /// 修飾名（`zoo.Animal`）で載っている（`exec_class_def`）ので、別のモジュールの同名クラスと取り違えない。
    /// ⚠ メインのクラス・組み込みの例外（`ValueError` など）は素の名前。`Exception` はすべての例外の基底
    ///   （`ClassValue::is_a`・10-19）。
    /// `print(*objects, sep=' ', end='\n', file=None, flush=False)`（CPython と同じ・python_builtins_plan.md のタスク 5-1）。
    ///
    /// ⚠ 以前はキーワード引数を受ける口が無く、`print(x, end="")` を含む関数・最上位の文が
    ///   `VmForceError` でバイトコードにできなかった（ツリーウォークの入口は名前を捨てて `x ` と出していた）。
    /// ⚠ `file=` は `None` だけ（標準出力の外へ書く手段が無い）。`flush=True` は標準出力を流す。
    pub(crate) fn py_print(&mut self, args: Vec<(Option<String>, Value)>) -> Result<Value, String> {
        let (pos, mut kw) = split_named(args);
        let sep = self.print_str_kw(take_kw(&mut kw, "sep"), "sep", " ")?;
        let end = self.print_str_kw(take_kw(&mut kw, "end"), "end", "\n")?;
        match take_kw(&mut kw, "file") {
            None | Some(Value::None) => {}
            Some(_) => {
                return Err("TypeError: print() file= is not supported (only the standard output)".to_string())
            }
        }
        let flush = match take_kw(&mut kw, "flush") {
            Some(v) => self.eval_truthy(&v)?,
            None => false,
        };
        reject_extra_kw("print", &kw)?;
        let parts = pos.iter().map(|v| self.display_str(v)).collect::<Result<Vec<_>, _>>()?;
        self.emit_text(&format!("{}{end}", parts.join(&sep)), flush);
        Ok(Value::None)
    }

    /// `sep=` / `end=` は `None`（既定）か文字列（CPython と同じ文言）。
    fn print_str_kw(&self, v: Option<Value>, name: &str, default: &str) -> Result<String, String> {
        match v {
            None | Some(Value::None) => Ok(default.to_string()),
            Some(Value::Str(s)) => Ok(s.to_string()),
            Some(other) => Err(format!(
                "TypeError: {name} must be None or a string, not {}",
                self.type_name(&other)
            )),
        }
    }

    /// 組み込みのクラス `object` か（タスク 6-10）。
    fn is_object_class(c: &ClassValue) -> bool {
        use crate::interpreter::BuiltinClass as B;
        match c.builtin {
            B::Object => true,
            B::Ordinary | B::Ellipsis | B::NotImplemented => false,
        }
    }

    /// `c` が `base` と同じクラスか、その派生か（基底の名前で見る）。
    ///
    /// ⚠ 別のクラスの**自分の名前**では一致させない（known_bugs.md #30）。実行時のクラスの名前はモジュールで修飾しない
    ///   ので、以前は本体の `V` を渡した `isinstance(x, V)` がモジュールの同じ名前の `V` のインスタンスを真にしていた。
    pub(crate) fn class_is_subclass(c: &ClassValue, base: &ClassValue) -> bool {
        if Self::same_class(c, base) {
            return true;
        }
        match base.module_name.as_deref() {
            Some(m) => c.is_a(&format!("{m}.{}", base.name)),
            None if c.name == base.name => c.bases.iter().any(|b| *b == base.name),
            None => c.is_a(&base.name),
        }
    }
}

/// キーワード引数 `name` を取り出す（取り出したものは `kw` から消す）。
fn take_kw(kw: &mut Vec<(String, Value)>, name: &str) -> Option<Value> {
    let i = kw.iter().position(|(k, _)| k == name)?;
    Some(kw.remove(i).1)
}

/// `base ** x`（`base` が `None` なら e の `x` 乗）。
/// - 底は正でなければならない（0 以下・NaN は `ValueError: math domain error`）。
/// - 底が e / 2 / 10 のときは専用の命令・関数（`exp` / `exp2`）か `powf` を通す（`exp10(3)` は `1000.0` ちょうど）。
/// - 有限の入力で結果が溢れたら `OverflowError: math range error`（`inf` を黙って返さない）。
///   底や `x` が元から無限大・NaN のときは IEEE 754 の結果をそのまま返す。0 への下溢れは `0.0`（CPython と同じ）。
fn exp_with_base(x: f64, base: Option<f64>) -> Result<f64, String> {
    let r = match base {
        None => x.exp(),
        Some(b) if !(b > 0.0) => return Err("ValueError: math domain error".to_string()),
        Some(b) if b == 2.0 => x.exp2(),
        Some(b) => b.powf(x),
    };
    if r.is_infinite() && x.is_finite() && base.is_none_or(f64::is_finite) {
        return Err("OverflowError: math range error".to_string());
    }
    Ok(r)
}

/// 底 `base` の `x` の対数（`base` が `None` なら自然対数）。
/// - `x <= 0` は `ValueError: math domain error`（NaN は NaN のまま返す）。底が 0 以下・NaN も同じ。
/// - 底が 1 は `ZeroDivisionError: float division by zero`（CPython の `math.log(x, 1)` と同じ）。
/// - 底が 2 / 10 のときは `log2` / `log10` を直接使う（`ln x / ln b` だと `log(1000, 10)` が `2.9999999999999996` になる。
///   CPython の `math.log(x, b)` はそう割るので、ここだけ CPython より正確）。
fn log_with_base(x: f64, base: Option<f64>) -> Result<f64, String> {
    if x <= 0.0 {
        return Err("ValueError: math domain error".to_string());
    }
    Ok(match base {
        None => x.ln(),
        Some(b) if !(b > 0.0) => return Err("ValueError: math domain error".to_string()),
        Some(b) if b == 1.0 => return Err("ZeroDivisionError: float division by zero".to_string()),
        Some(b) if b == 2.0 => x.log2(),
        Some(b) if b == 10.0 => x.log10(),
        Some(b) => x.ln() / b.ln(),
    })
}

/// 残ったキーワード引数は受けない（CPython と同じ文言）。
fn reject_extra_kw(fname: &str, kw: &[(String, Value)]) -> Result<(), String> {
    match kw.first() {
        Some((k, _)) => Err(format!("TypeError: '{k}' is an invalid keyword argument for {fname}()")),
        None => Ok(()),
    }
}

/// 位置引数とキーワード引数に分ける（キーワードつきの組み込みの入口・`eval_builtin_evaled_named`）。
pub(crate) fn split_named(args: Vec<(Option<String>, Value)>) -> (Vec<Value>, Vec<(String, Value)>) {
    let mut pos = Vec::new();
    let mut kw = Vec::new();
    for (k, v) in args {
        match k {
            Some(k) => kw.push((k, v)),
            None => pos.push(v),
        }
    }
    (pos, kw)
}

/// 整数を `10^k` の倍数へ**偶数への丸め**で寄せる（`round(1250, -2)` は `1200`・CPython と同じ）。
fn round_int_half_even(v: i64, k: i64) -> i64 {
    if k > 18 {
        return 0;
    }
    let p = 10i128.pow(k as u32);
    let a = (v as i128).abs();
    let (q, r) = (a / p, a % p);
    let q = if 2 * r > p || (2 * r == p && q % 2 == 1) { q + 1 } else { q };
    let out = q * p;
    (if v < 0 { -out } else { out }) as i64
}

/// float を小数点以下 `nd` 桁（負なら 10 の `-nd` 乗の位）へ、**正確な 10 進の値**で偶数への丸め（CPython の `double_round`）。
///
/// f64 の値は有限の 10 進の小数で表せる（小数部は最大 1074 桁）ので、まず全桁を出してから文字列の上で丸め、
/// 最後に読み直す（読み直しは正しく丸められる）。
fn round_float_digits(f: f64, nd: i64) -> f64 {
    if !f.is_finite() || f == 0.0 {
        return f;
    }
    // ⚠ 桁が多すぎれば値は変わらない（CPython も同じ）。少なすぎれば 0。
    if nd > 400 {
        return f;
    }
    let s = format!("{:.1100}", f.abs());
    let (int_part, frac_part) = s.split_once('.').unwrap_or((s.as_str(), ""));
    let digits: Vec<u8> = int_part.bytes().chain(frac_part.bytes()).map(|b| b - b'0').collect();
    let point = int_part.len() as i64;
    let keep = point + nd;
    let sign = if f < 0.0 { -1.0 } else { 1.0 };
    if keep < 0 {
        return 0.0 * sign;
    }
    let keep = keep as usize;
    if keep >= digits.len() {
        return f;
    }
    let mut kept: Vec<u8> = digits[..keep].to_vec();
    let first = digits[keep];
    let rest_nonzero = digits[keep + 1..].iter().any(|&d| d != 0);
    let last_odd = kept.last().is_some_and(|d| d % 2 == 1);
    let round_up = first > 5 || (first == 5 && (rest_nonzero || last_odd));
    let mut point = point;
    if round_up {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, 1);
                point += 1;
                break;
            }
            i -= 1;
            if kept[i] == 9 {
                kept[i] = 0;
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    // 小数点の位置へ戻す（`keep` 桁より先は 0）。
    let mut text = String::new();
    let digits_str: String = kept.iter().map(|d| (b'0' + d) as char).collect();
    if point <= 0 {
        text.push_str("0.");
        text.push_str(&"0".repeat((-point) as usize));
        text.push_str(&digits_str);
    } else if (point as usize) >= digits_str.len() {
        text.push_str(&digits_str);
        text.push_str(&"0".repeat(point as usize - digits_str.len()));
    } else {
        text.push_str(&digits_str[..point as usize]);
        text.push('.');
        text.push_str(&digits_str[point as usize..]);
    }
    if text.is_empty() {
        return 0.0 * sign;
    }
    sign * text.parse::<f64>().unwrap_or(0.0)
}

/// `a` の法 `m` での逆元（`pow(a, -e, m)`・拡張ユークリッドの互除法）。互いに素でなければ `None`。
fn mod_inverse(a: i128, m: i128) -> Option<i128> {
    let (mut old_r, mut r) = (a, m);
    let (mut old_s, mut s) = (1i128, 0i128);
    while r != 0 {
        let q = old_r / r;
        (old_r, r) = (r, old_r - q * r);
        (old_s, s) = (s, old_s - q * s);
    }
    (old_r == 1).then(|| old_s.rem_euclid(m))
}

/// 遅延の組み込み（`map` / `filter` / `iter(f, sentinel)`）の本体（タスク 3-3）。
///
/// CPython の `map` / `filter` は取り出すたびに `f` を呼ぶ**遅延**のイテレータ。同じ振る舞いを、
/// Arrow の `gen`（中断できる本体を持つジェネレータ・B13）で書いて既存の仕組みに載せる
/// （Rust で中断できるイテレータを足すとジェネレータの仕組みごと作り直しになる）。
/// ⚠ 型検査は通さない（仮引数に型が無い）。名前の解決は呼び出し側の大域（`GLOBALS_OF_CALLER`）だが、
///   本体は仮引数と `for` の変数しか読まないので、利用者の名前に左右されない。
const PY_LAZY_PRELUDE: &str = "\
gen __py_map(f, it) -> Any:
    for x in it:
        yield f(x)

gen __py_map_star(f, it) -> Any:
    for args in it:
        yield f(*args)

gen __py_filter(f, it) -> Any:
    for x in it:
        if f(x):
            yield x

gen __py_filter_truthy(it) -> Any:
    for x in it:
        if x:
            yield x

gen __py_iter_call(f, sentinel) -> Any:
    mut v = f()
    while v != sentinel:
        yield v
        v = f()

gen __py_zip(its) -> Any:
    mut going = len(its) > 0
    while going:
        mut row = []
        for it in its:
            if going:
                try:
                    row.append(next(it))
                except StopIteration:
                    going = False
        if going:
            yield tuple(row)

gen __py_file_lines(f) -> Any:
    mut line = f.readline()
    while len(line) > 0:
        yield line
        line = f.readline()
";

thread_local! {
    /// 読み込んだ前置きのジェネレータ関数（スレッドごとに 1 度だけ作る）。
    static PY_LAZY: std::cell::RefCell<Option<std::collections::HashMap<String, Value>>> =
        const { std::cell::RefCell::new(None) };
}

/// 前置きのジェネレータ関数 `name` の値（初回だけ読み込む）。
fn py_lazy_prelude(name: &str) -> Result<Value, String> {
    PY_LAZY.with(|cell| {
        let mut slot = cell.borrow_mut();
        if slot.is_none() {
            let tokens = crate::lexer::Lexer::new(PY_LAZY_PRELUDE, "<py-prelude>").tokenize();
            let mut parser = crate::parser::Parser::new(tokens, None);
            parser.use_detached_node_ids();
            let stmts = parser
                .parse_program()
                .map_err(|e| format!("RuntimeError: internal — the Python prelude does not parse: {e}"))?;
            let mut table = std::collections::HashMap::new();
            for st in stmts {
                if let crate::ast::Stmt::GenDef { name, params, body, .. } = st {
                    let value = Value::GeneratorFn(crate::interpreter::PtRef::new(std::rc::Rc::new(crate::interpreter::GeneratorFnValue {
                        globals: crate::interpreter::value::GLOBALS_OF_CALLER,
                        owner_class: None,
                        name: name.clone(),
                        params,
                        body,
                        captured_env: std::collections::HashMap::new(),
                        qualname: None,
                        // ⚠ 前置き（`PY_LAZY_PRELUDE`）は Arrow の構文で書いた Arrow のコード。
                        group: None,
                    })));
                    table.insert(name, value);
                }
            }
            *slot = Some(table);
        }
        slot.as_ref()
            .and_then(|t| t.get(name).cloned())
            .ok_or_else(|| format!("RuntimeError: internal — '{name}' is not in the Python prelude"))
    })
}

impl Interpreter {
    /// `format(value, spec)` の本体（python_builtins_plan.md のタスク 3-4）。`str.format` の `{:spec}` と f-string の
    /// `{x:spec}` も同じここを通る（書式の解釈は `ops::format_spec` の 1 つ）。
    ///
    /// - インスタンスは `__format__(spec)` を呼ぶ（str 以外を返すと CPython と同じ `TypeError`）
    /// - `int` / `bool` / `float` / `str` は書式指定の小言語（`bool` は空の指定なら `True`、それ以外は整数として書く）
    /// - それ以外（`__format__` の無いインスタンス・`None`・list …）は、空の指定なら `str(x)`、そうでなければ
    ///   CPython の `object.__format__` と同じ `TypeError`
    /// - ⚠ `complex` の書式指定は未対応（明示のエラー）
    pub(crate) fn format_value(&mut self, v: &Value, spec: &str) -> Result<String, String> {
        use crate::interpreter::ops::format_spec as fs;
        let type_name = match v {
            Value::Instance(i) => i.borrow().class().name.clone(),
            other => self.type_name(other).to_string(),
        };
        match v {
            Value::Instance(i) if i.borrow().class().methods.contains_key("__format__") => {
                match self.eval_method_call_evaled(v.clone(), "__format__", vec![(None, Value::str(spec), false)])? {
                    Value::Str(s) => Ok(s.to_string()),
                    other => Err(format!("TypeError: __format__ must return a str, not {}", self.type_name(&other))),
                }
            }
            Value::Bool(b) if spec.is_empty() => Ok(if *b { "True" } else { "False" }.to_string()),
            Value::Bool(b) => fs::format_int(i128::from(*b), &fs::parse(spec, &type_name, Some('d'), '>')?, &type_name),
            Value::Int(n) => fs::format_int(i128::from(*n), &fs::parse(spec, &type_name, Some('d'), '>')?, &type_name),
            Value::UInt(n) => fs::format_int(i128::from(*n), &fs::parse(spec, &type_name, Some('d'), '>')?, &type_name),
            Value::Float(f) => fs::format_float(*f, &fs::parse(spec, &type_name, None, '>')?, &type_name),
            Value::Str(s) => fs::format_str(s, &fs::parse(spec, &type_name, Some('s'), '<')?, &type_name),
            _ if spec.is_empty() => self.display_str(v),
            Value::Complex(..) => Err("ValueError: format specifiers for complex numbers are not supported".to_string()),
            _ => Err(format!("TypeError: unsupported format string passed to {type_name}.__format__")),
        }
    }

    /// 組み込みの `format(value, format_spec='')`（タスク 3-4）。文言は CPython と同じ。
    pub(crate) fn py_format(&mut self, args: Vec<Value>) -> Result<Value, String> {
        if let Some(r) = self.builtin_fast(super::FastBuiltin::Format, &args) {
            return Ok(r);
        }
        let (v, spec) = match args.as_slice() {
            [v] => (v, ""),
            [v, Value::Str(s)] => (v, &**s),
            [_, other] => {
                return Err(format!("TypeError: format() argument 2 must be str, not {}", self.type_name(other)))
            }
            [] => return Err("TypeError: format expected at least 1 argument, got 0".to_string()),
            _ => return Err(format!("TypeError: format expected at most 2 arguments, got {}", args.len())),
        };
        let spec = spec.to_string();
        let v = v.clone();
        self.format_value(&v, &spec).map(Value::str)
    }
}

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
                    crate::interpreter::ops::typecheck::runtime_type_name(&other)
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
                crate::interpreter::ops::typecheck::runtime_type_name(&source)
            )),
            other => {
                let shown = crate::interpreter::ops::typecheck::runtime_type_name(&other);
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
                                crate::interpreter::ops::typecheck::runtime_type_name(&other)
                            ))
                        }
                    }
                }
                Ok(Value::Bytes(out.into()))
            }
        }
    }
}

/// Python の形の `open` の引数を Arrow の列挙の値へ写したもの（python_builtins_plan.md のタスク 5-2）。
pub(crate) struct PyOpenForm {
    /// `FileOpenMode` の値（write=0 / rewrite=1 / read=2 / make_and_write=3）。
    pub(crate) open_mode: i64,
    /// `"a"`（追記）。無ければ作り、あれば末尾から書く。
    pub(crate) append: bool,
    /// `"b"`（バイト列として読み書きする）。
    pub(crate) binary: bool,
    /// `Encoding` の値（ASCII=0 / UTF_8=1 / UTF_8_with_BOM=2）。
    pub(crate) enc_int: i64,
    /// 渡されたモードの文字列（`"r"` / `"wb"` …・`f.mode`・ファイルを Python の意味にするフラグ・タスク 5-4）。
    pub(crate) mode: String,
}

impl PyOpenForm {
    /// 追記で、まだ無いファイルは作る（CPython の `"a"` と同じ）。あれば読み書きで開いて末尾へ。
    pub(crate) fn open_mode_for(&self, path: &str) -> i64 {
        if self.append && !std::path::Path::new(path).exists() {
            1
        } else {
            self.open_mode
        }
    }

    pub(crate) fn start_point_for(&self, path: &str) -> i64 {
        i64::from(self.append && std::path::Path::new(path).exists())
    }
}

/// `open` の引数が Python の形か（`open(path)` / `open(path, "w")` / `open(path, mode="rb", encoding="utf-8")`）を
/// 見て、そうなら Arrow の列挙の値へ写す（タスク 5-2）。Arrow の形（2 番目が `FileOpenMode` の値・
/// `open_mode=`）なら `None`。
///
/// 文言は CPython と同じ（`invalid mode: 'q'` / `binary mode doesn't take an encoding argument` …）。
/// ⚠ 受けない形は黙って意味を変えずに止める:
///   - `"r+"`: Arrow の `write` は**位置へ挿入する**（CPython は上書き）ので写せない
///   - `newline="\r"` / `"\r\n"`: Arrow は改行を変換しない。`newline=None`（既定）も変換しない
///     （CPython は Windows で `\r\n` ⇔ `\n` を変換する）
///   - UTF-8 / UTF-8-SIG / ASCII 以外の `encoding`、`errors="strict"` 以外
pub(crate) fn py_open_form(
    pos: &[Value],
    kw: &std::collections::HashMap<String, Value>,
) -> Result<Option<PyOpenForm>, String> {
    if kw.contains_key("open_mode") || !matches!(pos.get(1), None | Some(Value::Str(_))) {
        return Ok(None);
    }
    // CPython の位置引数: file, mode, buffering, encoding, errors, newline
    if pos.len() > 6 {
        return Err(format!("TypeError: open() takes at most 6 positional arguments here ({} given)", pos.len()));
    }
    for k in kw.keys() {
        if !matches!(k.as_str(), "file" | "mode" | "buffering" | "encoding" | "errors" | "newline") {
            return Err(format!("TypeError: '{k}' is an invalid keyword argument for open()"));
        }
    }
    let get = |i: usize, name: &str| pos.get(i).or_else(|| kw.get(name));
    let mode: String = match get(1, "mode") {
        None => "r".to_string(),
        Some(Value::Str(s)) => s.to_string(),
        Some(_) => return Err("TypeError: open() argument 'mode' must be str".to_string()),
    };
    let invalid = || format!("ValueError: invalid mode: '{mode}'");
    let (mut kind, mut binary, mut text, mut plus) = (None, false, false, false);
    let mut seen = String::new();
    for c in mode.chars() {
        if !"rwxabt+".contains(c) || seen.contains(c) {
            return Err(invalid());
        }
        seen.push(c);
        match c {
            'r' | 'w' | 'x' | 'a' if kind.is_some() => {
                return Err("ValueError: must have exactly one of create/read/write/append mode".to_string())
            }
            'r' | 'w' | 'x' | 'a' => kind = Some(c),
            'b' => binary = true,
            't' => text = true,
            _ => plus = true,
        }
    }
    if binary && text {
        return Err("ValueError: can't have text and binary mode at once".to_string());
    }
    let Some(kind) = kind else {
        return Err(
            "ValueError: Must have exactly one of create/read/write/append mode and at most one plus".to_string(),
        );
    };
    let (open_mode, append) = match kind {
        'r' if plus => {
            return Err(format!(
                "NotImplementedError: open() mode '{mode}' is not supported \
                 (Arrow's write inserts at the position instead of overwriting)"
            ))
        }
        'r' => (2, false),
        'w' => (1, false),
        'x' => (3, false),
        _ => (0, true),
    };
    let enc_int = match get(3, "encoding") {
        None | Some(Value::None) => 1,
        Some(Value::Str(_)) if binary => {
            return Err("ValueError: binary mode doesn't take an encoding argument".to_string())
        }
        Some(Value::Str(e)) => match e.to_ascii_lowercase().replace('_', "-").as_str() {
            "utf-8" | "utf8" => 1,
            "utf-8-sig" => 2,
            "ascii" | "us-ascii" => 0,
            _ => {
                return Err(format!(
                    "NotImplementedError: open() encoding '{e}' is not supported (UTF-8 / UTF-8-SIG / ASCII only)"
                ))
            }
        },
        Some(_) => return Err("TypeError: open() argument 'encoding' must be str or None".to_string()),
    };
    match get(4, "errors") {
        None | Some(Value::None) => {}
        Some(_) if binary => return Err("ValueError: binary mode doesn't take an errors argument".to_string()),
        Some(Value::Str(s)) if &**s == "strict" => {}
        Some(_) => {
            return Err("NotImplementedError: open() errors= other than 'strict' is not supported".to_string())
        }
    }
    match get(5, "newline") {
        None | Some(Value::None) => {}
        Some(_) if binary => return Err("ValueError: binary mode doesn't take a newline argument".to_string()),
        Some(Value::Str(s)) if s.is_empty() || &**s == "\n" => {}
        Some(Value::Str(s)) if &**s == "\r" || &**s == "\r\n" => {
            return Err(format!(
                "NotImplementedError: open() newline={:?} is not supported (Arrow does not translate newlines)",
                &**s
            ))
        }
        Some(Value::Str(s)) => return Err(format!("ValueError: illegal newline value: {s}")),
        Some(_) => return Err("TypeError: open() argument 'newline' must be str or None".to_string()),
    }
    Ok(Some(PyOpenForm { open_mode, append, binary, enc_int, mode }))
}

// ---------------------------------------------------------------------------
// 並べ替えの高速パス（speed_plan.md 2-15）
// ---------------------------------------------------------------------------

/// `vals` を配列の種類 `kind` に詰めた `list`（元の `list` の種類を保つ結果・object_memory_plan.md 2-4 の ②）。
///
/// 例: `packed_list(vec![Value::Float(1.0)], ListElemKind::F64)`
pub(crate) fn packed_list(vals: Vec<Value>, kind: crate::ast::ListElemKind) -> crate::interpreter::ListRef {
    crate::interpreter::ListRef::from_data(crate::interpreter::ListData::packed(vals, kind))
}

/// `v` が `list` ならその配列の種類（ほかは `Val`）。
fn list_kind(v: &Value) -> crate::ast::ListElemKind {
    match v {
        Value::List(l) => l.borrow().kind(),
        _ => crate::ast::ListElemKind::Val,
    }
}

/// `list` を並べた、同じ種類の配列の新しい `list`（[`sort_plain_copy`] と同じ対象・同じ順）。数の配列は数のまま写して並べる
/// （object_memory_plan.md 4-5: 全部の要素を `Value` に直してから鍵を取り出し、結果をまた数の配列へ詰めていた）。
///
/// 例: `sort_plain_list(&xs.borrow(), false)`
pub(crate) fn sort_plain_list(items: &ListData, reverse: bool) -> Option<ListData> {
    match items.elems() {
        ListElems::Val(xs) => sort_plain_copy(xs, reverse).map(ListData::from),
        ListElems::I64(ns) => {
            let mut ns = ns.to_vec();
            sort_ints(&mut ns, reverse);
            Some(ns.into())
        }
        ListElems::F64(fs) if fs.iter().any(|f| f.is_nan()) => None,
        ListElems::F64(fs) => {
            let mut fs = fs.to_vec();
            sort_floats(&mut fs, reverse);
            Some(fs.into())
        }
        // インスタンスは比べるメソッドを呼ぶ。空なら比べない
        ListElems::Obj(rs) => rs.is_empty().then(|| items.empty_like(0)),
    }
}

/// `int` を並べる（等しい値どうしを区別できないので、安定でない並べ替え）。
fn sort_ints(ks: &mut [i64], reverse: bool) {
    if reverse {
        ks.sort_unstable_by(|a, b| b.cmp(a));
    } else {
        ks.sort_unstable();
    }
}

/// NaN の無い `float` を並べる（`0.0` と `-0.0` の順を保つ安定な並べ替え）。
fn sort_floats(ks: &mut [f64], reverse: bool) {
    let cmp = |a: &f64, b: &f64| a.partial_cmp(b).expect("no NaN");
    if reverse {
        ks.sort_by(|a, b| cmp(b, a));
    } else {
        ks.sort_by(cmp);
    }
}

/// 数だけ・文字列だけの並び（`key` なし）を並べた新しい順序。ほかの順序（混ざった型・NaN・容器）は `None`（[`sort_plain`] と同じ対象・
/// 同じ結果）。
///
/// 値の配列を写して 32 バイトの値ごと並べ替えず、鍵（`i64` / `f64` / 文字列への参照）だけを取り出して並べ、値を作り直す
/// （speed_plan.md 2-33）。⚠ 以前は `sorted(xs)` が配列を写してから値ごと並べていた（16 個の `int` で、コピーと並べ替えの本体が 4 割）。
/// `int` は等しい値どうしを区別できないので安定でない並べ替え、`float`（`0.0` と `-0.0`）と文字列は安定な並べ替え（`reverse` も
/// 等しいものの順を保つ: `sort_plain` と同じ）。
pub(crate) fn sort_plain_copy(items: &[Value], reverse: bool) -> Option<Vec<Value>> {
    match items.first() {
        None => Some(Vec::new()),
        Some(Value::Int(_)) => {
            let mut ks = Vec::with_capacity(items.len());
            for v in items {
                let Value::Int(k) = v else { return None };
                ks.push(*k);
            }
            sort_ints(&mut ks, reverse);
            Some(ks.into_iter().map(Value::Int).collect())
        }
        Some(Value::Float(_)) => {
            let mut ks = Vec::with_capacity(items.len());
            for v in items {
                match v {
                    Value::Float(f) if !f.is_nan() => ks.push(*f),
                    _ => return None,
                }
            }
            sort_floats(&mut ks, reverse);
            Some(ks.into_iter().map(Value::Float).collect())
        }
        Some(Value::Str(_)) => {
            let mut ks: Vec<&crate::shared_text::SharedText> = Vec::with_capacity(items.len());
            for v in items {
                let Value::Str(s) = v else { return None };
                ks.push(s);
            }
            if reverse {
                ks.sort_by(|a, b| b.cmp(a));
            } else {
                ks.sort();
            }
            Some(ks.into_iter().map(|s| Value::Str(s.clone())).collect())
        }
        Some(_) => None,
    }
}

/// 比べる値（`key_of`）が全部 `int`・全部 `float`（NaN なし）・全部 `str` なら、並べて真。ほかは何もせずに偽。
///
/// 比べる型を 1 回だけ決めるので、比較のたびに `apply_binop_dyn`（値のコピー・演算子の振り分け）を通らない。安定な並べ替えで、
/// `reverse` でも等しいものの順は元のまま（CPython と同じ）。⚠ NaN は全順序でないので対象外（マージソートの比べる順で結果が決まる）。
fn sort_plain<T>(items: &mut [T], key_of: impl Fn(&T) -> &Value, reverse: bool) -> bool {
    use std::cmp::Ordering;
    fn by<T>(items: &mut [T], key_of: impl Fn(&T) -> &Value, reverse: bool, cmp: impl Fn(&Value, &Value) -> Ordering) {
        if reverse {
            items.sort_by(|a, b| cmp(key_of(b), key_of(a)));
        } else {
            items.sort_by(|a, b| cmp(key_of(a), key_of(b)));
        }
    }
    let Some(first) = items.first() else { return true };
    match key_of(first) {
        Value::Int(_) if items.iter().all(|x| matches!(key_of(x), Value::Int(_))) => by(items, key_of, reverse, |a, b| match (a, b) {
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            _ => unreachable!("checked above"),
        }),
        Value::Float(_) if items.iter().all(|x| matches!(key_of(x), Value::Float(f) if !f.is_nan())) => {
            by(items, key_of, reverse, |a, b| match (a, b) {
                (Value::Float(a), Value::Float(b)) => a.partial_cmp(b).expect("no NaN"),
                _ => unreachable!("checked above"),
            })
        }
        Value::Str(_) if items.iter().all(|x| matches!(key_of(x), Value::Str(_))) => by(items, key_of, reverse, |a, b| match (a, b) {
            (Value::Str(a), Value::Str(b)) => a.cmp(b),
            _ => unreachable!("checked above"),
        }),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod sort_tests {
    use super::*;

    /// 高速パスは、1 つずつ比べる安定な並べ替え（番号つきの参照実装）と同じ。混ざった型・NaN は対象外で、順序を変えない。
    #[test]
    fn plain_sort_is_stable_both_ways() {
        let mut seed = 12345u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as i64
        };
        for n in [0usize, 1, 2, 15, 16, 20, 21, 33, 64, 500] {
            for kind in 0..3 {
                let keys: Vec<Value> = (0..n)
                    .map(|_| match kind {
                        0 => Value::Int(next() % 10 - 5),
                        1 => Value::Float([0.0, -0.0, 1.5, -2.5, f64::INFINITY][(next() % 5) as usize]),
                        _ => Value::str(["", "a", "aa", "b", "é", "日"][(next() % 6) as usize]),
                    })
                    .collect();
                let less = |a: &Value, b: &Value| match (a, b) {
                    (Value::Int(a), Value::Int(b)) => a < b,
                    (Value::Float(a), Value::Float(b)) => a < b,
                    (Value::Str(a), Value::Str(b)) => a < b,
                    _ => unreachable!(),
                };
                for reverse in [false, true] {
                    let mut items: Vec<(Value, usize)> = keys.iter().cloned().zip(0..).collect();
                    assert!(sort_plain(&mut items, |(k, _)| k, reverse));
                    // 挿入法（等しいものは後ろへ）
                    let mut expected: Vec<(Value, usize)> = Vec::new();
                    for x in keys.iter().cloned().zip(0..) {
                        let at = expected
                            .iter()
                            .position(|(k, _)| if reverse { less(k, &x.0) } else { less(&x.0, k) })
                            .unwrap_or(expected.len());
                        expected.insert(at, x);
                    }
                    let order = |v: &[(Value, usize)]| v.iter().map(|(_, i)| *i).collect::<Vec<_>>();
                    assert_eq!(order(&items), order(&expected), "kind {kind} of {n}, reverse {reverse}");
                }
            }
        }
        for mixed in [
            vec![Value::Int(2), Value::Float(1.0)],
            vec![Value::Float(2.0), Value::Float(f64::NAN), Value::Float(1.0)],
            vec![Value::str("b"), Value::Int(1)],
            vec![Value::Bool(true), Value::Bool(false)],
            vec![Value::None, Value::None],
        ] {
            let mut items = mixed.clone();
            assert!(!sort_plain(&mut items, |v| v, false));
            assert_eq!(format!("{items:?}"), format!("{mixed:?}"));
        }
    }

    /// 鍵だけを並べる経路（speed_plan.md 2-33）は、安定な挿入法と同じレイアウト（`float` は `0.0` / `-0.0` の順まで・ビットで比べる）。
    /// 混ざった型・NaN・ほかの種類は `None`。
    #[test]
    fn plain_sort_copy_agrees_with_the_stable_order() {
        use crate::ast::ListElemKind;
        let mut seed = 777u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as i64
        };
        let bits = |v: &Value| match v {
            Value::Int(n) => format!("i{n}"),
            Value::Float(f) => format!("f{:x}", f.to_bits()),
            Value::Str(s) => format!("s{s}"),
            other => panic!("{other:?}"),
        };
        for n in [0usize, 1, 2, 15, 16, 20, 21, 33, 64, 500] {
            for kind in 0..3 {
                let keys: Vec<Value> = (0..n)
                    .map(|_| match kind {
                        0 => Value::Int(next() % 10 - 5),
                        1 => Value::Float([0.0, -0.0, 1.5, -2.5, f64::INFINITY, f64::NEG_INFINITY][(next() % 6) as usize]),
                        _ => Value::str(["", "a", "aa", "b", "é", "日"][(next() % 6) as usize]),
                    })
                    .collect();
                let less = |a: &Value, b: &Value| match (a, b) {
                    (Value::Int(a), Value::Int(b)) => a < b,
                    (Value::Float(a), Value::Float(b)) => a < b,
                    (Value::Str(a), Value::Str(b)) => a < b,
                    _ => unreachable!(),
                };
                for reverse in [false, true] {
                    let got = sort_plain_copy(&keys, reverse).expect("plain values");
                    let mut expected: Vec<Value> = Vec::new();
                    for x in keys.iter().cloned() {
                        let at = expected.iter().position(|k| if reverse { less(k, &x) } else { less(&x, k) }).unwrap_or(expected.len());
                        expected.insert(at, x);
                    }
                    let shown = |v: &[Value]| v.iter().map(bits).collect::<Vec<_>>();
                    assert_eq!(shown(&got), shown(&expected), "kind {kind} of {n}, reverse {reverse}");
                    // 数の配列の `list` も同じ順で、配列の種類を保つ（object_memory_plan.md 4-5）
                    let elem = [ListElemKind::I64, ListElemKind::F64, ListElemKind::Val][kind];
                    let sorted = sort_plain_list(&ListData::packed(keys.clone(), elem), reverse).expect("plain values");
                    assert_eq!((sorted.kind(), shown(&sorted.to_vec())), (elem, shown(&expected)), "kind {kind} of {n}, reverse {reverse}");
                }
            }
        }
        for mixed in [
            vec![Value::Int(2), Value::Float(1.0)],
            vec![Value::Float(1.0), Value::Int(2)],
            vec![Value::Float(2.0), Value::Float(f64::NAN), Value::Float(1.0)],
            vec![Value::Float(f64::NAN)],
            vec![Value::str("b"), Value::Int(1)],
            vec![Value::Int(1), Value::Bool(true)],
            vec![Value::Bool(true), Value::Bool(false)],
            vec![Value::None, Value::None],
        ] {
            assert!(sort_plain_copy(&mixed, false).is_none(), "{mixed:?}");
            assert!(sort_plain_copy(&mixed, true).is_none(), "{mixed:?}");
            assert!(sort_plain_list(&ListData::packed(mixed.clone(), ListElemKind::F64), false).is_none(), "{mixed:?}");
        }
    }
}
