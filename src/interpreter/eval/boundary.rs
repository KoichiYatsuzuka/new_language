// eval/boundary.rs — 外部言語の値が Arrow へ入る所の照合（インタープリターの側）。
//
// 値だけで決まる判定は `ffi_boundary.rs`（言語ごとの検査器）。ここは、宣言の型を引き、判定を例外に直し、宣言の型の中のクラス・trait・
// protocol の名前を今の大域で引いて照合する。照合する所: 外部の関数の戻り値、CPython のオブジェクトから読む要素と属性、Python が
// Arrow の関数・メソッド・クラスへ渡す引数、Python が Arrow のインスタンスのフィールドへ書く値。

use crate::interpreter::{Interpreter, Value};
use crate::token::Span;

impl Interpreter {
    /// FFI 境界検査（#16）: 外部言語の呼び出し結果が Arrow へ入る直前に、
    /// **スタブが宣言した戻り値型**（＝型検査がこの Call ノードへ焼いた解決型）と突き合わせる。
    ///
    /// 検査器は言語ごと（[`ffi_boundary::checker_for`]）。未対応言語・未採番ノード・
    /// 宣言型が無い（`Any`/`Unresolved`）場合は**素通し**なので、スタブが無い箇所の挙動は変わらない。
    /// 逆にスタブが型を宣言しているほど検査が効く。
    /// `callee_name` は表示用（エラーメッセージ）。**`&Expr` を取らない**のは、
    /// C 軸ディスパッチ（`call_value_evaled`）からも呼べるようにするため（#22-b）。
    pub(crate) fn check_ffi_return(
        &mut self,
        lang: &str,
        value: Value,
        node_id: u32,
        callee_name: &str,
        call_span: Option<&Span>,
    ) -> Result<Value, String> {
        // ⚠ 呼び出しのたびに通るので、型を写さない（注釈の表を借りる）・位置の表示はエラーのときだけ作る（pandas_import_plan.md の 4-2）
        let annotations = std::rc::Rc::clone(&self.annotations);
        let Some(declared) = annotations.resolved_type(node_id) else {
            return Ok(value);
        };
        let where_ = || call_span.map_or_else(|| "<unknown>".to_string(), |s| s.to_string());
        self.check_ffi_return_declared(lang, value, declared, callee_name, &where_)
    }

    /// [`Self::check_ffi_return`] の本体: 宣言型を注釈から引かずに受け取る。コンパイル済みコードは実行時に AST の注釈を
    /// 持たないので、生成コードが呼び出し箇所ごとに埋め込んだ宣言型・表示名・位置で同じ検査をする
    /// （`ar_call_method_ic`・native_object_access_plan.md 11-3）。`where_` は位置の表示（`Span` の `Display`）を作る関数。
    pub(crate) fn check_ffi_return_declared(
        &mut self,
        lang: &str,
        value: Value,
        declared: &crate::type_check::InferredType,
        callee_name: &str,
        where_: &dyn Fn() -> String,
    ) -> Result<Value, String> {
        use crate::interpreter::ffi_boundary::{checker_for, Verdict};

        let Some(checker) = checker_for(lang) else {
            return Ok(value);
        };

        // 届いた `list` / `dict` の配列は宣言の型で決める（object_memory_plan.md D-16・2-8）
        let what = match checker.check(&value, declared) {
            Verdict::Ok | Verdict::Unverifiable => {
                crate::interpreter::ffi_boundary::adopt_declared_layout(&value, declared);
                return Ok(value);
            }
            Verdict::Coerce(v) => {
                crate::interpreter::ffi_boundary::adopt_declared_layout(&v, declared);
                return Ok(v);
            }
            Verdict::Mismatch { actual } => format!(
                "FfiTypeError: {} function `{}` is declared to return `{}` but returned `{}`",
                checker.lang(),
                callee_name,
                declared,
                actual
            ),
            // C / C# / Rust と同じく OverflowError（7-9）
            Verdict::Overflow { value: shown } => format!(
                "OverflowError: {} function `{}` returned {}, which does not fit in `int` (64-bit; declared `{}`)",
                checker.lang(),
                callee_name,
                shown,
                declared
            ),
        };
        let msg = format!("{what} at {}", where_());
        match self.make_internal_raised_error(&msg) {
            Some(raised) => {
                self.current_exception = Some(raised);
                Err(crate::interpreter::RAISE_SENTINEL.to_string())
            }
            None => Err(msg),
        }
    }

    /// CPython のオブジェクトから読んだ値（`py_list` / `py_dict` の要素・回して取り出した要素）を、型検査が載せた宣言の型
    /// （注釈の `py_reads` / `py_iters`）と照合する（pandas_import_plan.md の 2-12）。共有されるので、受け取ったときに照合しても
    /// 後で Python が別の型の要素を入れうる。⇒ 読むたびに見る。`float` には int も入り、float に寄せる（PEP 484・`PythonChecker`）。
    pub(crate) fn check_python_read(&mut self, value: Value, declared: &crate::type_check::InferredType) -> Result<Value, String> {
        self.check_python_value(value, declared, &|| "an element read from Python".to_string())
    }

    /// 照合の高速パス: 宣言が `int` / `float` / `str` / `bool` で、値がそのまま合うか（Python の int / float / str / bool は Arrow の値で
    /// 届く）。偽なら [`Self::check_python_value`] の照合が要る（合わないとは限らない）。
    #[inline]
    pub(crate) fn python_scalar_fits(declared: &crate::type_check::InferredType, value: &Value) -> bool {
        use crate::type_check::InferredType as T;
        matches!(
            (declared, value),
            (T::Int, Value::Int(_)) | (T::Float, Value::Float(_)) | (T::Str, Value::Str(_)) | (T::Bool, Value::Bool(_))
        )
    }

    /// CPython のオブジェクトから読んだ値 `value` を宣言の型 `declared` と照合する（[`Self::check_python_read`] と属性の読み
    /// [`Self::check_python_attr_at`] の本体）。合わなければ `FfiTypeError`、`int` に入らない整数なら `OverflowError`
    /// （関数の戻り値の照合と同じ規則）。`what` はエラーの文の主語（`an element read from Python` など）。`float` には int も入る。
    fn check_python_value(
        &mut self,
        value: Value,
        declared: &crate::type_check::InferredType,
        what: &dyn Fn() -> String,
    ) -> Result<Value, String> {
        use crate::interpreter::ffi_boundary::{python_verdict, Verdict};
        if Self::python_scalar_fits(declared, &value) {
            return Ok(value);
        }
        let msg = match python_verdict(&value, declared) {
            Verdict::Ok | Verdict::Unverifiable => return Ok(value),
            Verdict::Coerce(v) => return Ok(v),
            Verdict::Mismatch { actual } => {
                // CPython の list / dict / set を Arrow の list などの場所へ: 型の名前だけでは分かりにくいので書き方を添える（D-12）
                let hint = match (&value, declared.arrow_collection_in_python_place()) {
                    (Value::PyObject(_), true) => {
                        " (a Python list / dict / set is a `py_list` / `py_dict` / `py_set` in Arrow: declare that type)"
                    }
                    _ => "",
                };
                format!("FfiTypeError: {} is declared `{declared}` but is `{actual}`{hint}", what())
            }
            Verdict::Overflow { value: shown } => format!(
                "OverflowError: {} is {shown}, which does not fit in `int` (64-bit; declared `{declared}`)",
                what()
            ),
        };
        self.raise_at_boundary(msg)
    }

    /// 境界の照合のエラーを、捕まえられる例外として投げる。
    fn raise_at_boundary<T>(&mut self, msg: String) -> Result<T, String> {
        match self.make_internal_raised_error(&msg) {
            Some(raised) => {
                self.current_exception = Some(raised);
                Err(crate::interpreter::RAISE_SENTINEL.to_string())
            }
            None => Err(msg),
        }
    }

    /// Arrow の宣言の型 `declared` の中の、クラス・trait・protocol の名前まで照合する（open_bugs.md の #51）。名前は、宣言を書いたモジュールの
    /// 大域 `globals` で引く。引けない名前（型変数など）は照合しない。
    ///
    /// [`Self::check_python_value`] は値だけで決まる型しか見ない。以前はそれだけだったので、Python は `fn f(let d: Dog)` に何でも
    /// 渡せ、protocol の仮引数には、メンバーの無い値も、より強い前提条件を求めるクラスの値も入った。
    fn check_python_names(
        &mut self,
        globals: u32,
        value: Value,
        declared: &crate::type_check::InferredType,
        what: &dyn Fn() -> String,
    ) -> Result<Value, String> {
        let prev = self.switch_globals(globals);
        let fits = self.python_names_fit(&value, declared);
        // `new_type` の値は、親の型の値にして入れる（書いた呼び出しと同じ・object_memory_plan.md D-17）
        let as_parent = match &value {
            Value::Instance(inst) if !fits && inst.borrow().class().is_user_new_type() => {
                self.new_type_steps_into(inst, &declared.to_string()).and_then(|steps| self.new_type_value(value.clone(), steps).ok())
            }
            _ => None,
        };
        self.switch_globals(prev);
        if fits {
            return Ok(value);
        }
        if let Some(v) = as_parent {
            return Ok(v);
        }
        let actual = self.type_name_of(&value);
        self.raise_at_boundary(format!("FfiTypeError: {} is declared `{declared}` but is `{actual}`", what()))
    }

    /// 値 `value` が、宣言の型 `declared` の中の名前に合うか（名前は今の大域で引く）。
    fn python_names_fit(&self, value: &Value, declared: &crate::type_check::InferredType) -> bool {
        use crate::interpreter::ffi_boundary::{python_verdict, Verdict};
        use crate::type_check::InferredType as T;
        let whole = |v: &Value, t: &T| {
            !matches!(python_verdict(v, t), Verdict::Mismatch { .. } | Verdict::Overflow { .. }) && self.python_names_fit(v, t)
        };
        match (declared, value) {
            (T::Union(ts), _) => ts.iter().any(|t| whole(value, t)),
            (T::Result(ok, err), _) => whole(value, ok) || whole(value, err),
            (T::Intersection(ts), _) => ts.iter().all(|t| self.python_names_fit(value, t)),
            (T::Tuple(ts), Value::Tuple(items)) => ts.len() == items.len() && items.all_values().iter().zip(ts).all(|(v, t)| whole(v, t)),
            (T::NamedInstance(name) | T::Protocol(name, _) | T::GenericInstance { name, .. }, _) => {
                // 具体化（`Box[int]`）が引ければそれ、引けなければ（総称の protocol）元の名前
                let full = declared.to_string();
                let Some((name, target)) =
                    [full.as_str(), name.as_str()].into_iter().find_map(|n| self.type_target(n).map(|t| (n, t)))
                else {
                    return true;
                };
                match (&target, value) {
                    // CPython のクラス: Arrow の値に写して届くもの（`str` の派生など）は、元のクラスが分からない
                    (Value::PyObject(class), Value::PyObject(v)) => crate::interpreter::py_interop::py_isinstance(v, class) != Some(false),
                    (Value::PyObject(_), _) => true,
                    _ => self.value_matches_type_ann(value, name),
                }
            }
            _ => true,
        }
    }

    /// CPython のオブジェクトの属性の読み（Python のモジュールの変数・Python のクラスとインスタンスの属性・property）を、型検査が載せた
    /// 宣言の型（注釈の `py_reads`・属性の node-id）と照合する（VM の `CheckPyAttr`・open_bugs.md の #21）。`attr` は属性の名前。
    /// 載っていなければそのまま返す。
    pub(crate) fn check_python_attr_at(&mut self, value: Value, node_id: u32, attr: &str) -> Result<Value, String> {
        let annotations = std::rc::Rc::clone(&self.annotations);
        match annotations.py_read(node_id) {
            Some(ty) => self.check_python_attr_value(value, ty, attr),
            None => Ok(value),
        }
    }

    /// [`Self::check_python_attr_at`] の本体: 宣言の型を注釈から引かずに受け取る（コンパイル済みコードの `check_py_attr` も使う）。
    pub(crate) fn check_python_attr_value(
        &mut self,
        value: Value,
        declared: &crate::type_check::InferredType,
        attr: &str,
    ) -> Result<Value, String> {
        self.check_python_value(value, declared, &|| format!("python attribute `{attr}`"))
    }

    /// Python が呼んだ Arrow の関数の引数（`py_to_tl` で受けた値）を、仮引数の注釈と照合する（open_bugs.md の #21）。
    ///
    /// - `callee`: 呼ぶ値。関数・ジェネレータ関数・メソッドが 1 つの束縛メソッド・`__init__` が 1 つのクラスの仮引数を見る
    ///   （`self` は除く）。多重定義は照合しない（呼び出しの選択が見る）
    /// - `args`: `(キーワード名, 値, 可変か)` の列。照合で `float` へ寄せた値は**書き換える**
    /// - `name`: エラーの文に出す関数の名前
    ///
    /// 合わなければ `FfiTypeError`、`int` に入らない整数なら `OverflowError`（Python の関数の戻り値と同じ規則）。以前は照合せず、
    /// `fn cb(mut x: int)` に `10 ** 30` や Python のオブジェクトがそのまま入った。
    /// 例: `pm.call_with(cb)` で Python が `cb(10 ** 30)` を呼ぶと `OverflowError: argument `x` of the Arrow function `cb` ...`。
    pub(crate) fn check_python_args(
        &mut self,
        callee: &Value,
        args: &mut [(Option<String>, Value, bool)],
        name: &str,
    ) -> Result<(), String> {
        use crate::interpreter::value::BoundTarget;
        let (params, globals): (&[crate::ast::Param], u32) = match callee {
            // 束縛メソッドの包みの仮引数は `self`（`class_method` は `cls`）を除いた最初の実体のもの（`FnValue::bind`）。多重定義は照合しない
            Value::Function(f) => match f.bound.as_deref().map(|b| &b.target) {
                Some(BoundTarget::Methods(fs) | BoundTarget::Class(fs)) if fs.len() > 1 => return Ok(()),
                _ => (&f.params, f.globals),
            },
            Value::GeneratorFn(g) => (&g.params, g.globals),
            // クラス（Python がインスタンスを作る）: `__init__`（合成したものはフィールドの型の仮引数）の `self` の後
            Value::Class(c) => match c.methods.get("__init__").map(Vec::as_slice) {
                Some([init]) => (init.params.get(1..).unwrap_or_default(), init.globals),
                _ => return Ok(()),
            },
            _ => return Ok(()),
        };
        // ⚠ 仮引数は呼ぶ値から借りる（呼び出しのたびに写さない）
        self.check_python_args_against(params, globals, args, &|p| {
            format!("argument `{p}` of the Arrow function `{name}` called from Python")
        })
    }

    /// Python が呼んだ Arrow のインスタンスの特殊メソッド（`_arrow_special`・`__add__` / `__getitem__` …）の引数を、メソッドの
    /// 仮引数の注釈と照合する（[`Self::check_python_args`] と同じ規則・open_bugs.md の #21）。メソッドが 1 つでなければ照合しない。
    pub(crate) fn check_python_method_args(
        &mut self,
        obj: &Value,
        method: &str,
        args: &mut [(Option<String>, Value, bool)],
    ) -> Result<(), String> {
        let Value::Instance(rc) = obj else { return Ok(()) };
        // メソッドの `Rc` だけを持ち出す（インスタンスを借りたまま照合しない・仮引数は写さない）
        let (m, class_name) = {
            let inst = rc.borrow();
            match inst.class().methods.get(method).map(Vec::as_slice) {
                Some([m]) => (m.clone(), inst.class().name.clone()),
                _ => return Ok(()),
            }
        };
        self.check_python_args_against(m.params.get(1..).unwrap_or_default(), m.globals, args, &|p| {
            format!("argument `{p}` of the method `{class_name}.{method}` called from Python")
        })
    }

    /// 引数 `args` を仮引数 `params`（`self` を除く）の注釈と照合する。位置の引数は順に、キーワードは名前で、可変長の仮引数は
    /// 残りの位置の引数全部に対応する。注釈のクラスの名前は、関数を定義したモジュールの大域 `globals` で引く。注釈の無い・読めない仮引数は照合しない。`what` は仮引数の名前からエラーの文の主語を作る。
    fn check_python_args_against(
        &mut self,
        params: &[crate::ast::Param],
        globals: u32,
        args: &mut [(Option<String>, Value, bool)],
        what: &dyn Fn(&str) -> String,
    ) -> Result<(), String> {
        let mut position = 0;
        for (keyword, value, _) in args.iter_mut() {
            let param = match keyword {
                Some(k) => params.iter().find(|p| &p.name == k),
                None => {
                    let p = params.get(position).or_else(|| params.last().filter(|p| p.variadic));
                    position += 1;
                    p
                }
            };
            let Some(param) = param else { continue };
            // 高速パス: よくある注釈に合う値は注釈を読み直さない（呼ばれるたびに通る）
            let ann = param.type_ann.as_deref().unwrap_or("");
            if matches!(
                (ann, &*value),
                ("int", Value::Int(_)) | ("float", Value::Float(_)) | ("str", Value::Str(_)) | ("bool", Value::Bool(_)) | ("Any", _)
            ) {
                continue;
            }
            let Some(declared) = param.type_ann.as_deref().and_then(crate::type_check::InferredType::from_ann) else {
                continue;
            };
            let v = std::mem::replace(value, Value::None);
            let v = self.check_python_value(v, &declared, &|| what(&param.name))?;
            *value = self.check_python_names(globals, v, &declared, &|| what(&param.name))?;
        }
        Ok(())
    }

    /// Python が Arrow のインスタンス `obj` のフィールド `name` へ書く値（`py_to_tl` で受けた値）を、フィールドの宣言の型と照合する
    /// （`ArrowObject.__setattr__`・open_bugs.md の #21）。合わなければ `FfiTypeError`、`int` に入らない整数なら `OverflowError`。
    /// 照合で `float` へ寄せた値を返す。宣言の型は `int` / `float` / `str` / `bool`（`ClassValue::field_tags`）と型引数つきの型
    /// （`FieldCheck::Typed`）で、`static mut` も見る（open_bugs.md の #40）。
    /// 以前は `list[int]` のスロットに `[10 ** 30]` が入り、`int` のスロットの `10 ** 30` は「型が合わない」の `TypeError` だった。
    pub(crate) fn check_python_field(&mut self, obj: &Value, name: &str, value: Value) -> Result<Value, String> {
        use crate::interpreter::value::FieldCheck;
        use crate::type_check::InferredType;
        use crate::vm::op::TypeTag;
        let Value::Instance(rc) = obj else { return Ok(value) };
        let (class_name, member, globals) = {
            let inst = rc.borrow();
            let class = &inst.class();
            let Some(member) = Self::declared_member(class, name) else { return Ok(value) };
            // 宣言の型の中の名前は、クラスを定義したモジュールの大域（メソッドの大域）で引く
            (class.name.clone(), member, class.methods.values().flatten().next().map(|m| m.globals))
        };
        let what = || format!("the value Python assigned to field `{name}` of the Arrow object `{class_name}`");
        let declared = match (&member.check, member.tag) {
            (FieldCheck::Typed(t), _) => (**t).clone(),
            (_, TypeTag::Int) => InferredType::Int,
            (_, TypeTag::Float) => InferredType::Float,
            (_, TypeTag::Str) => InferredType::Str,
            (_, TypeTag::Bool) => InferredType::Bool,
            (FieldCheck::Class { name: t, .. }, _) => InferredType::NamedInstance(t.to_string()),
            (FieldCheck::Trait(t), _) => InferredType::NamedInstance(t.name().to_string()),
            (FieldCheck::Protocol(p), _) => InferredType::NamedInstance(p.name().to_string()),
            (FieldCheck::None, _) => return Ok(value),
        };
        // クラス・trait・protocol のフィールドは、クラスの定義のときに引いた型と照らす（open_bugs.md の #51）
        if matches!(member.check, FieldCheck::Class { .. } | FieldCheck::Trait(_) | FieldCheck::Protocol(_)) {
            let actual = self.type_name_of(&value);
            return match self.admit_declared(value, &member) {
                Some(v) => Ok(v),
                None => self.raise_at_boundary(format!("FfiTypeError: {} is declared `{declared}` but is `{actual}`", what())),
            };
        }
        let value = self.check_python_value(value, &declared, &what)?;
        match globals {
            Some(g) => self.check_python_names(g, value, &declared, &what),
            None => Ok(value),
        }
    }

    /// [`Self::check_python_read`] の、宣言の型を添字の node-id で注釈（`py_reads`）から引く形（VM の `CheckPyRead`）。
    pub(crate) fn check_python_read_at(&mut self, value: Value, node_id: u32) -> Result<Value, String> {
        let annotations = std::rc::Rc::clone(&self.annotations);
        match annotations.py_read(node_id) {
            Some(ty) => self.check_python_read(value, ty),
            None => Ok(value),
        }
    }
}
