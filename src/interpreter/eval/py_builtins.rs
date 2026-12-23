// eval/py_builtins.rs — Python のコードを動かすために足した組み込み（python_builtins_plan.md のフェーズ 2〜）。
//
// 振り分けは `eval/builtins.rs` の `eval_builtin_evaled` のアーム。ここと `numeric.rs`・`sorting.rs`・`open.rs`・`builtin_classes.rs` には本体だけを置く。
// 名前は 3 つの表に載せること（`BUILTIN_VALUE_NAMES`・`VM_BUILTIN_NAMES`・型検査の `RUNTIME_BUILTIN_NAMES`）。

use crate::interpreter::{ClassValue, Interpreter, PairSource, Value};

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
            Value::Trait(t) => Ok(self.value_is_type(x, t.name())),
            Value::Protocol(p) => Ok(self.is_of_protocol(x, p)),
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
        let mut name = self.attr_name_arg(&name)?;
        let access = self.by_name_access(&obj, &name);
        // 呼ぶ側が示す条件を持つメソッドは、条件を確かめる入口を読む（dependent_types_plan.md の 3-4）
        let checked = match &obj {
            Value::Instance(i) => i.borrow().class().checked_entry(&name),
            Value::Class(c) => c.checked_entry(&name),
            _ => None,
        };
        name = checked.unwrap_or(name);
        match (access.and_then(|()| self.get_attr_val(obj, &name, None)), default) {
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
        match self.by_name_access(&obj, &name).and_then(|()| self.get_attr_val(obj, &name, None)) {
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
        self.by_name_access(&obj, &name)?;
        self.set_attr_checked(obj, &name, val)?;
        Ok(Value::None)
    }

    /// `obj.name = val` を、型検査を通らない所（`setattr`・Python）から行う。型に `<| |>` を持つフィールドは、長さを確かめる入口を通す
    /// （dependent_types_plan.md の 3-4）。
    pub(crate) fn set_attr_checked(&mut self, obj: Value, name: &str, val: Value) -> Result<(), String> {
        let setter = match &obj {
            Value::Instance(i) => i.borrow().class().checked_setter(name),
            _ => None,
        };
        match setter {
            Some(m) => self.call_instance_method_evaled(obj, &m, vec![(None, val, true)], None, None, true).map(|_| ()),
            None => self.set_attr_val(obj, name, val),
        }
    }

    /// 名前が文字列の属性の読み書き（`getattr` / `hasattr` / `setattr`）は、Arrow のインスタンス・クラスの public のメンバーだけを
    /// 見る（object_memory_plan.md 3-26・D-26・利用者 2026-12-16）。private / protected なら `AttributeError`。
    /// ⚠ 呼び出しの文脈（クラスのメソッドの中か）は見ない（型検査は名前が分からないので確かめられず、実行時の文脈は生成コードに
    ///   切り替えを強いていた）。Python から見るのと同じ規則（`non_public_member`）。
    /// ⚠ 検査は読み書きの**前**に 1 度だけ: 読み書きが呼ぶ利用者のコード（ディスクリプタの `__get__` など）の中の `self.x` は
    ///   型検査が確かめた形なので止めない（以前の `access_dynamic` はその間も続いていた）。
    /// 例: `hasattr(v, "secret")`（private）は偽、`getattr(v, "secret", 0)` は 0。
    fn by_name_access(&self, obj: &Value, name: &str) -> Result<(), String> {
        let hidden = match obj {
            // trait の値の `const` / `static mut`（`getattr(T, "K")`・open_bugs.md #32）
            Value::Trait(desc) => self.trait_var_hidden(*desc, name).map(|kind| (kind, desc.name().to_string())),
            _ => Self::non_public_member(obj, name),
        };
        match hidden {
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
    pub(super) fn py_key_of(&mut self, key: &Option<Value>, item: &Value) -> Result<Value, String> {
        match key {
            Some(f) => self.call_value_evaled(f.clone(), vec![(None, item.clone(), false)], "key", None, 0),
            None => Ok(item.clone()),
        }
    }

    /// `a < b`（`__lt__` も使う）の真偽。並べ替えと `min` / `max` の比較の唯一の入口。
    pub(super) fn py_less(&mut self, op: crate::ast::BinOp, a: &Value, b: &Value) -> Result<bool, String> {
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
pub(super) fn take_kw(kw: &mut Vec<(String, Value)>, name: &str) -> Option<Value> {
    let i = kw.iter().position(|(k, _)| k == name)?;
    Some(kw.remove(i).1)
}

/// 残ったキーワード引数は受けない（CPython と同じ文言）。
pub(super) fn reject_extra_kw(fname: &str, kw: &[(String, Value)]) -> Result<(), String> {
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
                        closure: None,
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
