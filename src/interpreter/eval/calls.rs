// eval/calls.rs — 呼び出し評価: 関数呼び出し・キャスト・型コンストラクタ呼び出し・値呼び出し・AsyncManager 生成。


use crate::interpreter::InstRef;
use crate::ast::Resolution;
use crate::module_path::shown_type;
use {
    std::rc::Rc, std::sync::Arc,
    crate::ast::{CallArg, Expr},
    crate::token::Span,
    crate::interpreter::{
        Interpreter, NativeFnRef, Value, Var,
    },
};
use super::*;

impl Interpreter {
    /// `obj.attr(...)` の呼び先が外部言語なら、その言語タグを返す（FFI 境界検査用）。
    ///
    /// 名前空間のメンバを読むだけで副作用は無いので、実際の呼び出し前に安全に判定できる。
    /// 新しい言語を足すときは、その言語の関数を表す `Value` 変種をここに 1 行足す。
    pub(crate) fn foreign_call_lang(obj: &Value, attr: &str) -> Option<&'static str> {
        match obj {
            // Python オブジェクトのメソッド呼び出し。
            Value::PyObject(_) => Some("py"),
            // モジュール名前空間経由（`mod.func()`）。メンバの種別で言語が決まる。
            Value::Namespace(ns) => match ns.members.get(attr) {
                Some(Value::PyObject(_)) => Some("py"),
                Some(Value::JsProcFn(_)) => Some("js-proc"),
                _ => None,
            },
            _ => None,
        }
    }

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
        match self.make_internal_raised_error(&msg) {
            Some(raised) => {
                self.current_exception = Some(raised);
                Err(crate::interpreter::RAISE_SENTINEL.to_string())
            }
            None => Err(msg),
        }
    }

    /// `new_type` の値を、`steps` 段上の親の型の値として入れる値にする（型検査の `as_base` のフラグ・object_memory_plan.md D-17・2-9。
    /// VM の `Op::NewTypeValue` とツリーウォークが呼ぶ）。`new_type` は値の部分の配列が基の型と同じサブクラスなので:
    /// - `steps == 0`: 根の組み込みの型の値（包みの `value`・`Meter(1.5)` は `1.5`）
    /// - `steps > 0`: `steps` 段上のクラス（連鎖の途中の `new_type` か、根のクラス）の、同じフィールドを持つインスタンス
    ///   （`new_type Pos: Vec2` の `Pos(3.0, 4.0)` を `Vec2` のスロットへ入れると `Vec2(3.0, 4.0)`）
    ///
    /// ⚠ 型検査は利用者の `new_type` の値の式にだけフラグを付けるので、そうでない値・親を引けないクラスは `TypeError`（型の穴）。
    ///
    /// 例: `interp.new_type_value(Meter(1.5), 0)` は `Value::Float(1.5)`。
    pub(crate) fn new_type_value(&self, v: Value, steps: u8) -> Result<Value, String> {
        let hole = |v: &Value| {
            format!(
                "TypeError: internal: expected a new_type value to store as its parent type, got '{}'",
                crate::interpreter::ops::typecheck::runtime_type_name(v)
            )
        };
        let Value::Instance(inst_rc) = &v else { return Err(hole(&v)) };
        if steps == 0 {
            let inst = inst_rc.borrow();
            if inst.class().new_type_base.is_some() {
                if let Some(inner) = inst.class().field_index.get("value").and_then(|&idx| inst.field_value(idx)) {
                    return Ok(inner);
                }
            }
            drop(inst);
            return Err(hole(&v));
        }
        let mut class = inst_rc.borrow().class().clone();
        for _ in 0..steps {
            let Some(parent) = class.new_type_parent.clone() else { return Err(hole(&v)) };
            class = self.new_type_parent_class(&parent).ok_or_else(|| hole(&v))?;
        }
        let src = inst_rc.borrow();
        let mut out = crate::interpreter::InstanceData::new_empty(class, 0);
        for idx in 0..src.field_count() {
            if let Some(val) = src.field_value(idx) {
                let mutable = src.field_mutable(idx).unwrap_or(false);
                if !out.store_field(idx, val, mutable) {
                    drop(src);
                    return Err(hole(&v));
                }
            }
        }
        Ok(Value::Instance(crate::interpreter::InstRef::new(out)))
    }

    /// `new_type` の親のクラス（[`crate::interpreter::value::NewTypeParent`]: 定義したモジュールの大域で名前を引く・`geo.Vec2` は
    /// 名前空間をたどる）。クラスに束縛されていなければ `None`。
    fn new_type_parent_class(&self, parent: &crate::interpreter::value::NewTypeParent) -> Option<Rc<crate::interpreter::ClassValue>> {
        let mut parts = parent.name.split('.');
        let mut cur = self.global_value_in(parent.globals, parts.next()?)?;
        for seg in parts {
            cur = match &cur {
                Value::Namespace(ns) => self.namespace_member(ns, seg)?,
                _ => return None,
            };
        }
        match cur {
            Value::Class(c) => Some(c.rc().clone()),
            _ => None,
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
        let params: &[crate::ast::Param] = match callee {
            // 束縛メソッドの包みの仮引数は `self` を除いた最初の実体のもの（`FnValue::bind`）。多重定義は照合しない
            Value::Function(f) => match f.bound.as_deref().map(|b| &b.target) {
                Some(crate::interpreter::value::BoundTarget::Methods(fs)) if fs.len() > 1 => return Ok(()),
                _ => &f.params,
            },
            Value::GeneratorFn(g) => &g.params,
            // クラス（Python がインスタンスを作る）: `__init__`（合成したものはフィールドの型の仮引数）の `self` の後
            Value::Class(c) => match c.methods.get("__init__").map(Vec::as_slice) {
                Some([init]) => init.params.get(1..).unwrap_or_default(),
                _ => return Ok(()),
            },
            _ => return Ok(()),
        };
        // ⚠ 仮引数は呼ぶ値から借りる（呼び出しのたびに写さない）
        self.check_python_args_against(params, args, &|p| {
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
        self.check_python_args_against(m.params.get(1..).unwrap_or_default(), args, &|p| {
            format!("argument `{p}` of the method `{class_name}.{method}` called from Python")
        })
    }

    /// 引数 `args` を仮引数 `params`（`self` を除く）の注釈と照合する。位置の引数は順に、キーワードは名前で、可変長の仮引数は
    /// 残りの位置の引数全部に対応する。注釈の無い・読めない仮引数は照合しない。`what` は仮引数の名前からエラーの文の主語を作る。
    fn check_python_args_against(
        &mut self,
        params: &[crate::ast::Param],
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
            *value = self.check_python_value(v, &declared, &|| what(&param.name))?;
        }
        Ok(())
    }

    /// Python が Arrow のインスタンス `obj` のフィールド `name` へ書く値（`py_to_tl` で受けた値）を、フィールドの宣言の型と照合する
    /// （`ArrowObject.__setattr__`・open_bugs.md の #21）。合わなければ `FfiTypeError`、`int` に入らない整数なら `OverflowError`。
    /// 照合で `float` へ寄せた値を返す。宣言の型は `int` / `float` / `str` / `bool`（`ClassValue::field_tags`）と型引数つきの型
    /// （`FieldCheck::Typed`）。クラス・trait のスロットやフィールドでない名前はそのまま返す（格納が見る）。
    /// 以前は `list[int]` のスロットに `[10 ** 30]` が入り、`int` のスロットの `10 ** 30` は「型が合わない」の `TypeError` だった。
    pub(crate) fn check_python_field(&mut self, obj: &Value, name: &str, value: Value) -> Result<Value, String> {
        use crate::interpreter::value::FieldCheck;
        use crate::type_check::InferredType;
        use crate::vm::op::TypeTag;
        let Value::Instance(rc) = obj else { return Ok(value) };
        let (declared, class_name) = {
            let inst = rc.borrow();
            let class = &inst.class();
            let Some(&idx) = class.field_index.get(name) else { return Ok(value) };
            let declared = match (class.field_checks.get(idx), class.field_tags.get(idx)) {
                (Some(FieldCheck::Typed(t)), _) => (**t).clone(),
                (_, Some(TypeTag::Int)) => InferredType::Int,
                (_, Some(TypeTag::Float)) => InferredType::Float,
                (_, Some(TypeTag::Str)) => InferredType::Str,
                (_, Some(TypeTag::Bool)) => InferredType::Bool,
                _ => return Ok(value),
            };
            (declared, class.name.clone())
        };
        self.check_python_value(value, &declared, &|| {
            format!("the value Python assigned to field `{name}` of the Arrow object `{class_name}`")
        })
    }

    /// [`Self::check_python_read`] の、宣言の型を添字の node-id で注釈（`py_reads`）から引く形（VM の `CheckPyRead`）。
    pub(crate) fn check_python_read_at(&mut self, value: Value, node_id: u32) -> Result<Value, String> {
        let annotations = std::rc::Rc::clone(&self.annotations);
        match annotations.py_read(node_id) {
            Some(ty) => self.check_python_read(value, ty),
            None => Ok(value),
        }
    }

    /// 関数呼び出し式 `func(args)` を評価する。
    /// テンプレート instantiate・メソッド呼び出し・組み込み関数・ユーザー定義関数・クラスコンストラクタ・
    /// ジェネレータ・ネイティブ関数・型コンストラクタなど、呼び出し先の種別に応じて適切なパスへ分岐する。
    ///
    /// `node_id` は AST 型解決層の注釈を引くキー（#16）。FFI 境界検査が
    /// 「スタブがこの呼び出しの戻り値をどう宣言しているか」を知るために使う。0 = 未採番。
    pub(crate) fn eval_call(
        &mut self,
        func: &Expr,
        args: &[CallArg],
        call_span: &Span,
        cache: &crate::ast::NativeCallCache,
        node_id: u32,
    ) -> Result<Value, String> {
        // #55: AST 式を取るツリーウォーク入口の通過を数える（既定ビルドでは消える）。
        crate::interpreter::tw_stats::record_site(0);
        // ── インラインキャッシュ命中: AST に焼き込まれた typed ネイティブ関数 ──
        // スコープ検索・Value マッチ・組み込みチェックをすべて跳ばして直接ディスパッチ。
        // （充填条件: 不変バインディング + typed ABI あり — 下の NativeFunction アーム参照）
        let cached = cache.0.borrow().clone();
        if let Some(any_arc) = cached {
            if let Some(fn_ref) = any_arc.downcast_ref::<NativeFnRef>() {
                return self.dispatch_native_typed_exprs(fn_ref, &any_arc, args);
            }
        }

        if let Expr::TemplateInstantiate { base, type_args } = func {
            let tmpl_val = self.eval(base)?;
            return self.instantiate_template(tmpl_val, type_args, args);
        }
        if let Expr::Attr { object, attr, .. } = func {
            let obj_val = self.eval(object)?;
            // `mod.func()` 形式の外部言語呼び出しはここを通る（`eval_method_call` へ委譲される）。
            // 委譲先の署名を増やさずに済むよう、**呼ぶ前に**呼び先の言語を覗いておく。
            let lang = Self::foreign_call_lang(&obj_val, attr);
            let r = self.eval_method_call(obj_val, attr, args, Some(cache))?;
            return match lang {
                Some(l) => {
                    let n = callee_display_name(func);
                    self.check_ffi_return(l, r, node_id, &n, Some(call_span))
                }
                None => Ok(r),
            };
        }
        // ── R4: Arrow 関数呼び先キャッシュ命中（Ident のみ） ──
        // 不変グローバル関数と初回解決済みなら、builtin 判定・名前引き・name.clone を跳ばして
        // `scopes[0]` の slot から直接ディスパッチする。
        if let Expr::Ident { name, res: Resolution::Unresolved, .. } = func {
            if let Some(idx) = cache.1.get(self.slot_epoch) {
                let cached_fn = match self.scopes[0].slot(idx) {
                    Some(Var::Immutable(Value::Function(f))) => Some(f.clone()),
                    _ => None,
                };
                if let Some(f) = cached_fn {
                    #[cfg(debug_assertions)]
                    {
                        // キャッシュした呼び先が、名前引き解決と一致することを検証する。
                        let live = self.get_val(name);
                        debug_assert!(
                            matches!(&live, Some(Value::Function(lf)) if crate::interpreter::PtRef::ptr_eq(lf, &f)),
                            "R4 callee cache mismatch for '{name}'"
                        );
                    }
                    return self.exec_fn(f.rc().clone(), args, None, name, Some(call_span.clone()));
                }
                // 想定外（束縛が変わった等）は通常経路へ委譲する。
            }
        }

        // ── 組み込みへの振り分け（#15d）──
        // `Resolution::Local`/`Global` は「リゾルバがユーザー変数と解決済み」＝組み込みではないので、
        // ここへは来ない（`Unresolved` に限定してある）。
        //
        // ただし **`Unresolved` は「シャドウが無い」ことを意味しない**。リゾルバが処理するのは
        // トップレベル関数の本体だけで、**モジュール最上位・テンプレート本体・合成 AST は常に
        // `Unresolved`** になる。そこで `let repr = my_fn` としても、名前だけで振り分けていた
        // 従来コードは組み込みを呼んでしまっていた（実測: print/next/zip/enumerate/getenv/repr の 6 件）。
        //
        // よってスコープに束縛があるかを見てから振り分ける。VM の
        // `is_vm_builtin(name) && !slots.contains_key(name)`（[vm/compiler.rs](../../vm/compiler.rs)）と同じ規則で、
        // これでツリーウォークと VM の健全性が揃う。
        // #22-d: `res` を条件から外した。組み込み名は AST で宣言される名前ではないため
        // リゾルバの `globals` に載らず、`res` は常に `Unresolved` になる＝**条件が実質無条件**で、
        // 「`res` を見て組み込みか判定している」と読めてしまう misleading な依存だった。
        // 判定の根拠は `builtin_is_shadowed`（実際の束縛）だけで足りる（#15e の原則）。
        // ユーザーが `let repr = f` と最上位で宣言した場合、関数本体からの参照は
        // `res == Global` になるが、`builtin_is_shadowed` が束縛を見つけるので結果は同じ。
        if let Expr::Ident { name, res, .. } = func {
            // `res` が解決済み ⟹ **必ずユーザーの束縛がある** ので組み込みではない。
            // これは意味論の判定ではなく、`builtin_is_shadowed` と**同値な高速パス**:
            // リゾルバが `Local`/`Global` を付けるのは AST で宣言された名前だけで、
            // 組み込み名は宣言できない（`let len = ...` は「already declared」で弾かれる）。
            // ＝ `res` が解決済みなら `builtin_is_shadowed(name)` は必ず true。
            //
            // #21-b で最上位の識別子が `Global` になったため、この高速パスが無いと
            // **最上位の全呼び出しで `builtin_is_shadowed` のスコープ走査が走る**。
            // （なお `bench_field_access` の 1.05→1.11s は 21-b 無効化でも再現したので
            //   21-b 由来ではない。この分岐は退行の修復ではなく純粋な無駄取り。）
            let resolved = !matches!(res, Resolution::Unresolved);
            if !resolved && !self.builtin_is_shadowed(name) {
                if let Some(result) = self.eval_builtin_ident_call(name, args) {
                    return result;
                }
            }
        }
        // トレースバック表示名（#15d）。`res` を問わず識別子の名前を使う。
        // 以前は `Unresolved` に限っていたため、**リゾルバが解決した呼び先＝関数本体からの呼び出しが
        // すべて `<anonymous>` になっていた**（VM 経路は名前を出すので off/auto で出力が食い違っていた）。
        let call_name: &str = match func {
            Expr::Ident { name: n, .. } => n,
            _ => "<anonymous>",
        };
        let callee = self.eval(func)?;

        // ── C 軸（実行方式）へ委譲する（#22-b）──
        // 以前はここに 11 アームの match があり、`call_value_evaled` および
        // `eval_method_call` の `Namespace` アームと**別々のアーム集合**で三重化していた。
        // ずれが実バグになったため（#22-a: `JsProcFn` 欠落による off/auto 不一致）、
        // 実行方式の判断は `call_value_evaled` 1 本に寄せる。
        //
        // ここに残すのは **A 軸（同定）の後処理**と、**引数の式が要る呼び先**だけ:
        match callee {
            // A 軸: 不変グローバル関数への Ident 呼び出しなら global slot を焼き込む（R4）。
            // 焼き込みは「どこから呼ばれたか」を知っている呼び出し側の責務なので C 軸へは移さない。
            Value::Function(fn_val) => {
                if let Expr::Ident { name, res: Resolution::Unresolved, .. } = func {
                    if !self.scopes[self.frame_floor..].iter().any(|s| s.contains_key(name)) {
                        if let Some(idx) = self.scopes[0].slot_of(name) {
                            if matches!(self.scopes[0].slot(idx), Some(Var::Immutable(_))) {
                                cache.1.fill(self.slot_epoch, idx as u32);
                            }
                        }
                    }
                }
                self.exec_fn(fn_val.rc().clone(), args, None, call_name, Some(call_span.clone()))
            }
            // **C 軸へ渡せない唯一の呼び先**: ネイティブ関数。
            // `mut` ポインタ引数の write-back は「どの変数に書き戻すか」を知る必要があり、
            // 評価済みの値だけでは判定できない（`dispatch_native_evaled` は書き戻しをしない）。
            // typed IC の焼き込み（A 軸）も引数が全て位置引数かを式で見るためここに置く。
            Value::NativeFunction(fn_ref) => {
                if fn_ref.typed_sig.is_some()
                    && fn_ref.typed_fn_ptr.load(std::sync::atomic::Ordering::Relaxed) != 0
                    && fn_ref.n_params <= 16
                    && args.len() == fn_ref.n_params
                    && args.iter().all(|a| matches!(a, CallArg::Positional(_)))
                {
                    if let Expr::Ident { name, .. } = func {
                        let immutable_binding =
                            self.get_var(name).map(|v| !v.is_mutable()).unwrap_or(false);
                        if immutable_binding {
                            *cache.0.borrow_mut() =
                                Some(fn_ref.clone() as Arc<dyn std::any::Any + Send + Sync>);
                        }
                    }
                }
                self.call_native_function(&fn_ref, args)
            }
            // 残り全部（型コンストラクタ・クラス・ジェネレータ・オーバーロード・`__call__`・
            // py/js・テンプレート未実体化・非 callable）は C 軸が扱う。
            // `Value::Type` は 22-b では例外だったが、22-c で
            // `call_type_constructor_evaled`（キーワード名を保持）を用意して寄せた。
            other => {
                let evaled = self.eval_call_args(args)?;
                self.call_value_evaled(
                    other,
                    evaled,
                    call_name,
                    Some(call_span.clone()),
                    node_id,
                )
            }
        }
    }

    /// キャスト式 `obj => TypeName` を評価する。
    ///
    /// 動作:
    /// 1. ターゲット型が `new_type` クラスの場合 → コンストラクタ呼び出し `TypeName(inner_val)`
    ///    (obj 自身が new_type インスタンスのときは先に `.value` を取り出してからラップする)
    /// 2. obj が new_type インスタンスかつターゲット型がそのベース型の場合 → `.value` を返す
    /// 3. オブジェクトがインスタンスで `__cast__[TypeName]` メソッドを持つ場合 → そのメソッドを呼び出す
    /// 4. それ以外 → TypeError
    pub(crate) fn eval_cast(&mut self, object: &crate::ast::Expr, type_name: &str) -> Result<Value, String> {
        let obj = self.eval(object)?;
        self.eval_cast_evaled(obj, type_name)
    }

    /// 評価済みの値に対するキャスト `obj => TypeName`（VM の `Op::Cast` から使う）。
    /// `eval_cast` は被演算子を評価してからこれを呼ぶだけなので、両経路の意味論は同一。
    pub(crate) fn eval_cast_evaled(&mut self, obj: Value, type_name: &str) -> Result<Value, String> {

        // new_type インスタンスなら内部値を先に取り出しておく
        let inner_val = if let Value::Instance(ref inst_rc) = obj {
            let b = inst_rc.borrow();
            if b.class().new_type_base.is_some() {
                b.class().field_index.get("value").and_then(|&idx| b.field_value(idx))
            } else {
                None
            }
        } else {
            None
        };

        // --- new_type へのダウンキャスト: TypeName(obj) と等価 ---
        // obj 自身が new_type インスタンスの場合は内部値を渡してネストを防ぐ
        if let Some(target_val) = self.placed_value(type_name).or_else(|| self.get_val(type_name)) {
            if let Value::Class(ref cls) = target_val {
                if cls.new_type_base.is_some() {
                    let cls_rc = cls.clone();
                    let arg = inner_val.unwrap_or(obj);
                    return self.instantiate_evaled(cls_rc.rc().clone(), vec![(None, arg, true)]);
                }
            }
        }

        // --- `py_list` / `py_dict` / `py_set` と Arrow の list / dict / set の間（pandas_import_plan.md の D-12・2-7）---
        // キャスト先の型の深さまで写し、要素を照合する（`py_interop` の `cast_to_python` / `cast_from_python`）。
        {
            use crate::type_check::InferredType as T;
            let target = T::from_ann(type_name);
            match (&target, &obj) {
                (Some(t @ (T::PyList(_) | T::PyDict(..) | T::PySet(_))), _) => {
                    return crate::interpreter::py_interop::cast_to_python(&obj, t);
                }
                (Some(t @ (T::ListOf(_) | T::DictOf(..) | T::SetOf(_))), Value::PyObject(h)) => {
                    return crate::interpreter::py_interop::cast_from_python(h, t);
                }
                (Some(T::List | T::Dict | T::Set), Value::PyObject(h)) => {
                    let any = Box::new(T::Any);
                    let t = match target {
                        Some(T::List) => T::ListOf(any),
                        Some(T::Set) => T::SetOf(any),
                        _ => T::DictOf(any.clone(), any),
                    };
                    return crate::interpreter::py_interop::cast_from_python(h, &t);
                }
                _ => {}
            }
        }

        // --- list ⇒ fixed_list: flat conversion ---
        let target_is_fixed = type_name == "fixed_list"
            || type_name.starts_with("fixed_list[");
        let target_is_list = type_name == "list"
            || type_name.starts_with("list[");
        if target_is_fixed {
            return match obj {
                Value::FrozenList { .. } => Ok(obj),  // already a fixed_list
                Value::List(ref rc) => {
                    let items = rc.borrow().to_vec();
                    Self::try_flat_freeze(&items).ok_or_else(|| {
                        "CastError: cannot cast list to fixed_list: \
                         elements must be homogeneous class instances \
                         with only int/float fields".to_string()
                    })
                }
                _ => Err(format!(
                    "CastError: cannot cast '{}' to 'fixed_list'",
                    self.type_name(&obj)
                )),
            };
        }
        if target_is_list {
            if let Value::FrozenList { ref state, ref layout } = obj {
                let st = state.borrow();
                let items = (0..st.len).map(|i| layout.reconstruct_item(&st.data, i)).collect();
                return Ok(Value::List(crate::interpreter::ListRef::new(items)));
            }
        }

        // --- インスタンスの __cast__[TypeName] メソッド呼び出し ---
        match &obj {
            Value::Instance(inst_rc) => {
                let class = inst_rc.borrow().class().clone();
                let type_name = self.cast_target(&class, type_name);

                // new_type インスタンスをそのベース型にキャスト: .value を返す
                if let Some(ref base) = class.new_type_base {
                    if base == type_name {
                        let b = inst_rc.borrow();
                        let val = b.class().field_index.get("value").and_then(|&idx| b.field_value(idx));
                        return val.ok_or_else(|| {
                            format!("TypeError: '{}' has no 'value' field", class.name)
                        });
                    }
                }

                let method_key = format!("__cast__[{}]", type_name);
                let overloads = self
                    .lookup_method_in_class(&class, &method_key)
                    .ok_or_else(|| {
                        format!(
                        "TypeError: '{}' is not castable to '{}' (no __cast__[{}] method defined)",
                        class.name, shown_type(type_name), shown_type(type_name)
                    )
                    })?;
                if overloads.len() == 1 {
                    self.exec_fn(overloads[0].clone(), &[], Some(obj), "__cast__", None)
                } else {
                    self.dispatch_overload(overloads, &[], Some(obj), None)
                }
            }
            other => Err(format!(
                "TypeError: cast operator '=>' requires an instance or new_type target, \
                 got '{}' cast to '{}'",
                self.type_name(other),
                shown_type(type_name)
            )),
        }
    }

    /// 型コンストラクタの評価済み引数版（#22-c）— **C 軸から呼べる形**。
    ///
    /// `call_type_by_name_evaled` と分けてあるのは、`AsyncManager` が**キーワード引数**を、
    /// `Signal[T]()` がテンプレート形を取り、どちらも「値のベクタ」では表現できないため。
    /// `evaled` はキーワード名（`Option<String>`）を保持しているのでここでは解ける。
    /// これにより `Value::Type` を `eval_call` の例外から外し、C 軸へ寄せられた。
    pub(crate) fn call_type_constructor_evaled(
        &mut self,
        type_name: &str,
        evaled: Vec<(Option<String>, Value, bool)>,
    ) -> Result<Value, String> {
        // `let f = int` / `key=len` のような呼び出し。番号を持つ名前なら、引数の配列を作り直さない（speed_plan.md 2-13）。
        if let [(None, v, _)] = evaled.as_slice() {
            if let Some(r) = self.builtin_fast(super::FastBuiltin::from_name(type_name), std::slice::from_ref(v)) {
                return Ok(r);
            }
        }
        // ⚠ 展開時は非同期・シグナルを作らせない（D26・タスク 3-7）。
        //   メソッドはレシーバの型で止めているが、生成そのものも止めておく（スレッドを起こさない）。
        if self.is_meta_expanding() && (type_name == "AsyncManager" || type_name == "Signal") {
            return Err(format!(
                "`{type_name}` cannot be created while expanding — metafunctions may \
                 only use deterministic, side-effect-free operations"
            ));
        }
        if type_name == "AsyncManager" {
            return self.make_async_manager_evaled(evaled);
        }
        // Signal[T]() — Arrow ネイティブのイベントソースを生成する。
        // テンプレート引数 T はランタイムでは無視する。
        if type_name == "Signal" {
            return Ok(Value::Signal(crate::interpreter::value::SharedColl::from_data(
                crate::interpreter::event_loop::SignalData::new(),
            )));
        }
        // `dict(...)`（python_builtins_plan.md のタスク 3-1）。キーワード引数（`dict(a=1)`）を使うので名前を落とす前に。
        if type_name == "dict" {
            return self.py_dict_ctor(evaled);
        }
        // `bytes(source, encoding, errors)`（タスク 3-1）。`encoding=` をキーワードで書けるのでここで。
        if type_name == "bytes" {
            return self.py_bytes_ctor(evaled);
        }
        // 値として取り出した組み込み関数（`let f = repr` / `key=len`・タスク 1-7）は組み込み関数の表へ回す。
        // ⚠ キーワード引数つきは `eval_builtin_evaled_named`（扱う名前だけ）。扱わない名前はキーワードを受けない。
        if super::builtins::is_builtin_function_name(type_name) && !matches!(type_name, "len" | "id") {
            if evaled.iter().any(|(k, _, _)| k.is_some()) {
                let named: Vec<(Option<String>, Value)> = evaled.into_iter().map(|(k, v, _)| (k, v)).collect();
                return self.eval_builtin_evaled_named(type_name, named).unwrap_or_else(|| {
                    Err(format!("TypeError: {type_name}() takes no keyword arguments"))
                });
            }
            let vals: Vec<Value> = evaled.into_iter().map(|(_, v, _)| v).collect();
            return self
                .eval_builtin_evaled(type_name, vals)
                .unwrap_or_else(|| Err(format!("NameError: '{type_name}' is not defined")));
        }
        let vals: Vec<Value> = evaled.into_iter().map(|(_, v, _)| v).collect();
        self.call_type_by_name_evaled(type_name, vals)
    }

    /// Dispatch an already-evaluated argument list to a built-in type constructor.
    /// Called by `call_type_constructor_evaled` and `call_value_with_args`
    /// (from native callbacks that hold a `Value::Type`).
    pub(crate) fn call_type_by_name_evaled(
        &mut self,
        type_name: &str,
        vals: Vec<Value>,
    ) -> Result<Value, String> {
        // 数の変換・`len` など（結果が決まる形はここだけが計算する・speed_plan.md 2-13）。下のアームは残りの形とエラー。
        if let Some(r) = self.builtin_fast(super::FastBuiltin::from_name(type_name), &vals) {
            return Ok(r);
        }
        match type_name {
            // `print` と同じ `display_str`（`__str__` → `__repr__`・コンテナの要素は `repr`・タスク 1-15）。
            "str" => match vals.as_slice() {
                [] => Ok(Value::str("")),
                [v] => {
                    let v = v.clone();
                    self.display_str(&v).map(Value::str)
                }
                _ => Err("TypeError: str() takes at most 1 argument".to_string()),
            },
            "int" => match vals.as_slice() {
                [] => Ok(Value::Int(0)),
                [Value::Str(s)] => Err(format!("ValueError: invalid literal for int(): '{s}'")),
                [other] => Err(format!(
                    "TypeError: int() argument must be a string or a number, not '{}'",
                    self.type_name(other)
                )),
                _ => Err("TypeError: int() takes at most 1 argument".to_string()),
            },
            "float" => match vals.as_slice() {
                [] => Ok(Value::Float(0.0)),
                [Value::Str(s)] => Err(format!("ValueError: invalid literal for float(): '{s}'")),
                [other] => Err(format!(
                    "TypeError: float() argument must be a string or a number, not '{}'",
                    self.type_name(other)
                )),
                _ => Err("TypeError: float() takes at most 1 argument".to_string()),
            },
            "complex" => match vals.as_slice() {
                [] => Ok(Value::Complex(0.0, 0.0)),
                [Value::Complex(re, im)] => Ok(Value::Complex(*re, *im)),
                [Value::Float(f)] => Ok(Value::Complex(*f, 0.0)),
                [Value::Int(n)] => Ok(Value::Complex(*n as f64, 0.0)),
                [Value::Complex(re, _), Value::Float(im2)] => Ok(Value::Complex(*re, *im2)),
                [Value::Float(re), Value::Float(im)] => Ok(Value::Complex(*re, *im)),
                [Value::Int(re), Value::Int(im)] => Ok(Value::Complex(*re as f64, *im as f64)),
                [Value::Int(re), Value::Float(im)] => Ok(Value::Complex(*re as f64, *im)),
                [Value::Float(re), Value::Int(im)] => Ok(Value::Complex(*re, *im as f64)),
                [other] => Err(format!(
                    "TypeError: complex() argument must be a number, not '{}'",
                    self.type_name(other)
                )),
                _ => Err("TypeError: complex() takes at most 2 arguments".to_string()),
            },
            // `bool(x)` は `if x:` と同じ規則（`eval_truthy`・`__bool__` も見る）。
            // ⚠ 以前は型ごとのアームを手で並べていて、空の tuple / dict / frozenset が真になっていた（タスク 3-1 で直した）。
            "bool" => match vals.as_slice() {
                [] => Ok(Value::Bool(false)),
                [x] => {
                    let x = x.clone();
                    Ok(Value::Bool(self.eval_truthy(&x)?))
                }
                _ => Err("TypeError: bool() takes at most 1 argument".to_string()),
            },
            // `type(x)`（python_builtins_plan.md のタスク 2-2・本体は `py_type_of`）。
            // ⚠ 3 引数の `type(name, bases, dict)`（実行時にクラスを作る）は対象外。
            "type" => match vals.as_slice() {
                [x] => Ok(self.py_type_of(x)),
                [_, _, _] => Err(
                    "TypeError: type() with 3 arguments (creating a class at run time) is not supported".to_string(),
                ),
                _ => Err("TypeError: type() takes 1 or 3 arguments".to_string()),
            },
            // `list(it)` / `tuple(it)`（タスク 1-7）。どのイテラブルも `for` と同じ規則で最後まで回す
            // （辞書はキー・遅延のジェネレータ・`__iter__` を持つインスタンス・`range` …）。
            // ⚠ `list(xs)` は**新しい list**（CPython の浅いコピー）。以前は同じ `Rc` を返していたので、
            //   結果へ `append` すると元の list も伸びた（ただし `list` が名前として引けず届かない経路だった）。
            "list" | "tuple" => {
                let items = match vals.len() {
                    0 => Vec::new(),
                    1 => {
                        let v = vals.into_iter().next().expect("checked length");
                        self.drain_iterable(v)?
                    }
                    n => return Err(format!("TypeError: {type_name} expected at most 1 argument, got {n}")),
                };
                if type_name == "list" {
                    Ok(Value::List(crate::interpreter::ListRef::new(items)))
                } else {
                    Ok(self.vm_build_tuple(items))
                }
            }
            "set" => match vals {
                ref v if v.is_empty() => Ok(Value::Set(crate::interpreter::SetRef::new(crate::interpreter::SetData::default()))),
                _ if vals.len() == 1 => {
                    let arg = vals.into_iter().next().unwrap();
                    // ⚠ どのイテラブルも `for` と同じ規則で回す（辞書はキー・遅延のジェネレータ・タスク 3-3）。
                    //   以前は list / str / tuple / set だけで、`set(g())` が `'generator' object is not iterable` だった。
                    let items: Vec<Value> = match arg {
                        Value::Set(s) => s.borrow().to_vec(),
                        Value::FrozenSet(s) => s.to_vec(),
                        other => self.drain_iterable(other)?,
                    };
                    let mut result = crate::interpreter::SetData::default();
                    for v in items {
                        set_insert(&mut result, v, self)?;
                    }
                    Ok(Value::Set(crate::interpreter::SetRef::new(result.into())))
                }
                _ => Err("TypeError: set() takes at most 1 argument".to_string()),
            },
            // 位置引数だけの経路（ネイティブのコールバック・組み込み関数の表）。本体は `py_bytes_ctor`（タスク 3-1）。
            "bytes" => self.py_bytes_ctor(vals.into_iter().map(|v| (None, v, false)).collect()),
            // `frozenset()` / `frozenset(iterable)`（python_builtins_plan.md のタスク 3-1）。`set(..)` と同じく
            // 重複を除き、作った順に並べる。frozenset を渡せばそのまま返す（CPython も同じものを返す）。
            "frozenset" => match vals.len() {
                0 => Ok(Value::FrozenSet(crate::interpreter::ShRc::new(crate::interpreter::SetData::default()))),
                1 => {
                    let arg = vals.into_iter().next().expect("checked length");
                    if let Value::FrozenSet(_) = arg {
                        return Ok(arg);
                    }
                    let items: Vec<Value> = match arg {
                        Value::Set(s) => s.borrow().to_vec(),
                        other => self.drain_iterable(other)?,
                    };
                    let mut result = crate::interpreter::SetData::default();
                    for v in items {
                        set_insert(&mut result, v, self)?;
                    }
                    Ok(Value::FrozenSet(crate::interpreter::ShRc::new(result.into())))
                }
                n => Err(format!("TypeError: frozenset expected at most 1 argument, got {n}")),
            },
            // 境界は何でも持てる（CPython と同じ・使うときに確かめる・2-3）。作るのは `slice_from_values` だけ。
            "slice" => match <[Value; 2]>::try_from(vals) {
                Ok([begin, end]) => self.slice_from_values(begin, end, Value::None),
                Err(vals) => match <[Value; 3]>::try_from(vals) {
                    Ok([begin, end, step]) => self.slice_from_values(begin, end, step),
                    Err(_) => Err("TypeError: slice() takes 2 or 3 arguments".to_string()),
                },
            },
            "uint" => match vals.as_slice() {
                [] => Ok(Value::UInt(0)),
                [Value::UInt(n)] => Ok(Value::UInt(*n)),
                // 負の数は `uint` に入らない（open_bugs.md #62・以前は黙って `2**64 + n` に折り返した。定数なら静的なエラー）
                [Value::Int(n)] => u64::try_from(*n)
                    .map(Value::UInt)
                    .map_err(|_| format!("OverflowError: can't convert negative int to uint ({n})")),
                [Value::Bool(b)] => Ok(Value::UInt(if *b { 1 } else { 0 })),
                [other] => Err(format!(
                    "TypeError: uint() argument must be an integer, not '{}'",
                    self.type_name(other)
                )),
                _ => Err("TypeError: uint() takes at most 1 argument".to_string()),
            },
            "id" => {
                if vals.len() != 1 {
                    return Err("TypeError: id() takes exactly one argument".to_string());
                }
                let val = vals.into_iter().next().unwrap();
                let raw: u64 = match &val {
                    Value::Instance(rc) => rc.addr() as u64,
                    Value::List(rc) => rc.addr() as u64,
                    Value::Dict(rc) => rc.addr() as u64,
                    Value::Function(rc) => Rc::as_ptr(rc.rc()) as u64,
                    Value::OverloadedFn(v) => v.as_ptr() as u64,
                    Value::Generator(rc) => rc.addr() as u64,
                    Value::GeneratorFn(rc) => Rc::as_ptr(rc.rc()) as u64,
                    Value::Tuple(rc) => rc.addr() as u64,
                    Value::Int(n) => *n as u64,
                    Value::UInt(n) => *n,
                    Value::Float(f) => f.to_bits(),
                    Value::Bool(b) => *b as u64,
                    Value::Str(s) => {
                        use std::hash::{Hash, Hasher};
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        s.hash(&mut h);
                        h.finish()
                    }
                    Value::None => 0u64,
                    _ => 0u64,
                };
                let pointer_cls = match self.get_val("pointer") {
                    Some(Value::Class(cls)) => cls,
                    _ => return Err("RuntimeError: 'pointer' type is not defined".to_string()),
                };
                let mut inst = crate::interpreter::InstanceData::new_empty(pointer_cls.rc().clone(), 0);
                inst.store_field(0, Value::UInt(raw), true);
                Ok(Value::Instance(InstRef::new(inst)))
            }
            "len" => match <[Value; 1]>::try_from(vals) {
                Ok([v]) => self.len_of(v),
                Err(_) => Err("TypeError: len() takes exactly 1 argument".to_string()),
            },
            // Result コンストラクタ: Ok(value) / Err(error)
            "Ok" => match vals.as_slice() {
                [v] => Ok(Value::ResultVal { ok: true, inner: Box::new(v.clone()) }),
                _ => Err("TypeError: Ok() takes exactly 1 argument".to_string()),
            },
            "Err" => match vals.as_slice() {
                [v] => Ok(Value::ResultVal { ok: false, inner: Box::new(v.clone()) }),
                _ => Err("TypeError: Err() takes exactly 1 argument".to_string()),
            },
            other => Err(format!("TypeError: '{}' object is not callable", other)),
        }
    }

    // --- ネイティブ関数呼び出し ---

    /// 任意の呼び出し可能な `Value` を評価済み引数リストで呼び出す（シグナルのハンドラ・`EventLoop` の `post`）。
    /// 生成コードのコールバックは [`Self::call_value_from_compiled`]。
    pub(crate) fn call_value_with_args(
        &mut self,
        callee: Value,
        args: Vec<Value>,
    ) -> Result<Value, String> {
        // ネイティブ呼び出しは引数を保守的に mutable 扱い（従来動作）。
        let evaled: Vec<(Option<String>, Value, bool)> =
            args.into_iter().map(|v| (None, v, true)).collect();
        self.call_value_evaled(callee, evaled, "<fn>", None, 0)
    }

    /// 生成コードのコールバック（`ar_call_fn` の汎用の経路・コンストラクタの名前がクラスでないとき）から呼ぶ（object_memory_plan.md 4-2 の ⅲ）。
    /// [`Self::call_value_with_args`] と同じだが、呼んだ側の枠を生成コードに任せ（`call_from_compiled`）、関数の枠の名前を関数自身の名前にする
    /// （以前は `<fn>`）。
    pub(crate) fn call_value_from_compiled(&mut self, callee: Value, evaled: Vec<(Option<String>, Value, bool)>) -> Result<Value, String> {
        // 名前は関数の値から借りる（`Rc` を 1 つ持っておく・文字列を写さない）
        let named = match &callee {
            Value::Function(f) => Some(f.rc().clone()),
            _ => None,
        };
        let fn_name = named.as_ref().map_or("<fn>", |f| f.name.as_str());
        self.call_from_compiled(|me| me.call_value_evaled(callee, evaled, fn_name, None, 0))
    }

    /// 評価済み引数（`is_mutable` フラグ込み）で任意の呼び出し可能値をディスパッチする。
    /// VM の `Call` op（正しい `is_mutable` フラグをコンパイル時に算出）と `call_value_with_args`
    /// の共通実装。
    /// **C 軸（実行方式）の唯一の実装**（#22-b）。
    ///
    /// 呼び先の値を 4 分類のどれかで実行する:
    ///
    /// - **組み込み**: `Type`（型コンストラクタ）
    /// - **非コンパイルの Arrow 関数・メソッド**: `Function` / `OverloadedFn` / `Class` /
    ///   `GeneratorFn` / `Instance`（`__call__`）
    /// - **C ABI シンボル**: `NativeFunction`。Arrow をコンパイルしたものと外部ライブラリは同一表現
    ///   （違いは出自であって呼び出し経路ではない）
    /// - **翻訳機経由**: `PyObject` / `JsProcFn`（C# はブリッジ側で処理）
    ///
    /// 以前はこのディスパッチが `eval_call` / ここ / `eval_method_call` の `Namespace` アームの
    /// **3 箇所に別々のアーム集合で**存在し、ずれが実バグになっていた（#22-a で `JsProcFn` 欠落による
    /// off/auto 不一致を検出）。呼び先の同定（A 軸）と正規化（B 軸）は呼び出し側の責務とし、
    /// ここは「値を受け取って実行方式を選ぶ」だけに保つこと。
    ///
    /// `node_id` は FFI 境界検査（#16）が宣言型を引くキー。**0 = 未採番＝検査しない**。
    /// これを運ばないと VM 経路で境界検査が丸ごと効かなくなる（#22-a 発見 2）。
    ///
    /// ⚠ `NativeFunction` の **write-back（`mut` ポインタ引数の書き戻し）だけは
    /// 引数の式が要る**ため、ここには来ず `eval_call` 側の `call_native_function` が扱う。
    /// この経路（評価済み引数）は書き戻しを行わない — 判定不能なので安全側に倒している。
    pub(crate) fn call_value_evaled(
        &mut self,
        callee: Value,
        evaled: Vec<(Option<String>, Value, bool)>,
        fn_name: &str,
        call_span: Option<Span>,
        node_id: u32,
    ) -> Result<Value, String> {
        match callee {
            Value::Function(fn_val) => {
                // コンパイル済みの関数は機械語を呼ぶ（full_compile_plan.md 2-2）。バイトコードに変換しないので、VM の速い経路
                // （変換済みの関数だけ・`trivial_bind_chunk` など）には載らず、いつもここへ来る
                if let Some(fn_ref) = fn_val.native.get() {
                    let fn_ref = fn_ref.clone();
                    return self.dispatch_native_evaled_flags(&fn_ref, evaled).map_err(|e| self.native_call_failed(e, call_span.as_ref()));
                }
                let r = self.exec_fn_evaled(fn_val.rc().clone(), &evaled, None, fn_name, call_span);
                self.recycle_evaled(evaled);
                r
            }
            Value::OverloadedFn(candidates) => {
                self.dispatch_overload_evaled(candidates.to_vec(), evaled, None, fn_name, call_span)
            }
            Value::Class(cls) => self.instantiate_evaled(cls.rc().clone(), evaled),
            // ジェネレータ関数呼び出し（VM の Call op 用）。ツリーウォークの `eval_call` の
            // `GeneratorFn => exec_generator` に対応。本体は eager 実行し `Value::Generator` を返す。
            Value::GeneratorFn(gen_fn) => self.exec_generator_evaled(gen_fn.rc().clone(), evaled, None, true),
            Value::NativeFunction(fn_ref) => self.dispatch_native_evaled_flags(&fn_ref, evaled),
            // #22-c: キーワード引数を保持したまま渡すので `AsyncManager`/`Signal` も扱える。
            Value::Type(type_name) => self.call_type_constructor_evaled(&type_name, evaled),
            Value::Instance(_) => self.eval_method_call_evaled(callee, "__call__", evaled),
            // ⚠ 呼ぶオブジェクトと引数を手放して渡す（写すと CPython から見える参照が 1 つ多くなる・pandas_import_plan.md の D-5）
            Value::PyObject(handle) => {
                // 引数の Arrow の関数を Python が呼び戻す先（2-5）
                crate::interpreter::py_interop::register_interpreter(self);
                let r = crate::interpreter::py_interop::call_py_object(handle, evaled)?;
                self.check_ffi_return("py", r, node_id, fn_name, call_span.as_ref())
            }
            // #22-a で欠落が判明したアーム。`eval_call` には有ったが**ここには無く**、
            // VM の `Op::Call` はこの関数を使うため、`let f = js_mod.func` を
            // VM 化された関数内から呼ぶと `'function' object is not callable` で落ちていた
            // （当時は `--vm=off` では通る＝off/auto の不一致だった。`--vm` は #33 で削除）。
            //
            // ⚠ 残る差: ツリーウォーク側は続けて `check_ffi_return` で戻り値を検査するが、
            // 検査は**型検査が Call ノードへ焼いた宣言型**（node_id 索引）を根拠にするため、
            // node_id を持たないこの経路では行えない。`PyObject` アームも同じ状態で、
            // **VM 経路では FFI 境界検査が効いていない**。C 軸を 1 本化する #22-b で解消する。
            Value::JsProcFn(ref data) => {
                let vals: Vec<Value> = evaled.into_iter().map(|(_, v, _)| v).collect();
                let r = crate::interpreter::js_proc_runtime::call_function(
                    &data.bridge_key,
                    &data.module_name,
                    &data.fn_name,
                    &vals,
                )?;
                self.check_ffi_return("js-proc", r, node_id, fn_name, call_span.as_ref())
            }
            // エラー文言も 1 箇所に揃える（以前は `eval_call` にしか無かった）。
            Value::Protocol(proto) => Err(format!(
                "TypeError: protocol '{}' cannot be instantiated", proto.name()
            )),
            Value::TemplateFn(_) | Value::TemplateClass(_) | Value::TemplateGenFn(_) => Err(
                "TemplateError: template must be called with explicit type arguments (e.g. `Func[T](args)`)".to_string()
            ),
            other => Err(format!(
                "TypeError: '{}' object is not callable",
                self.type_name(&other)
            )),
        }
    }

    /// グローバルスコープ（`scopes[0]`）での名前 → slot 番号（#11: VM の LoadGlobal 索引化）。
    /// 呼び出し元スコープを跨がず、トップレベル関数の自由名＝グローバルという規則に一致する。
    /// グローバルは追記のみで index は安定。`LoadGlobal` の runtime index cache 充填に使う。
    pub(crate) fn vm_global_slot_of(&self, name: &str) -> Option<usize> {
        self.scopes[0].slot_of(name)
    }

    /// グローバル slot 番号から値を読む（`vm_global_slot_of` で解決した index の再利用）。
    pub(crate) fn vm_global_by_slot(&self, idx: usize) -> Option<Value> {
        self.scopes[0].slot(idx).map(|v| v.get_value())
    }

    /// 大域のスロット `slot` が型記述子のポインタ `class_addr` のクラス（`ClassPtr::addr`）なら、その `at` 番の `const` のクラス変数・enum のメンバー（借りて返す・
    /// `class_member_fast` と同じ値・speed_plan.md 3-14）。`at` は `class_member_fast` で引けた名前の番号（`class_vars` の入れた順）。
    #[inline(always)]
    pub(crate) fn class_member_at(&self, slot: usize, class_addr: usize, at: usize) -> Option<&Value> {
        match self.scopes[0].slot(slot)? {
            crate::interpreter::Var::Immutable(Value::Class(c)) if c.desc.addr() == class_addr => c.class_vars.get_index(at).map(|(_, v)| v),
            _ => None,
        }
    }

    /// 大域のスロット `idx` の名前が `name` か（コンパイル済みコードの箇所のセルの確かめ・speed_plan.md 2-14）。
    #[inline]
    pub(crate) fn global_slot_is(&self, idx: usize, name: &str) -> bool {
        self.scopes[0].slot_name(idx) == Some(name)
    }

    /// 大域のスロット `idx` の数（種類 0 = `int` / 1 = `float`・`float` はビットのまま）。型が違えば実際の型の名前（speed_plan.md 2-14）。
    pub(crate) fn global_num(&self, idx: usize, kind: i32) -> Result<i64, String> {
        use crate::interpreter::Var;
        let read = |v: &Value| match (kind, v) {
            (0, Value::Int(n)) => Ok(*n),
            (1, Value::Float(f)) => Ok(f.to_bits() as i64),
            (_, other) => Err(self.type_name(other).to_string()),
        };
        match self.scopes[0].slot(idx) {
            Some(Var::Immutable(v) | Var::Mutable(v)) => read(v),
            Some(Var::Cell(rc) | Var::SlotCell(rc)) => read(&rc.borrow()),
            Some(Var::Global(g)) => g.with(read),
            None => Err("undefined".to_string()),
        }
    }

    /// `scopes[0]` の slot が `Value::Int` ならその値を返す（**`Value` を clone しない**・#70）。
    ///
    /// `vm_global_by_slot` は `Var::get_value()` を通すので**必ず `Value` を clone する**。
    /// `IntBinLL`（slot 版）は `&buf[..]` を参照のまま match していて clone しないので、
    /// グローバル融合だけが余分な clone を払っていた。
    /// ⚠ 非 int・未初期化は `None` を返し、呼び出し側は**通常経路へ落ちる**（エラー文言を保つため）。
    pub(crate) fn vm_global_int_by_slot(&self, idx: usize) -> Option<i64> {
        match self.scopes[0].slot(idx)? {
            crate::interpreter::Var::Immutable(Value::Int(n))
            | crate::interpreter::Var::Mutable(Value::Int(n)) => Some(*n),
            crate::interpreter::Var::Cell(rc) | crate::interpreter::Var::SlotCell(rc) => {
                match &*rc.borrow() {
                    Value::Int(n) => Some(*n),
                    _ => None,
                }
            }
            crate::interpreter::Var::Global(g) => g.with(|v| match v {
                Value::Int(n) => Some(*n),
                _ => None,
            }),
            _ => None,
        }
    }

    /// `slot_epoch`（`freeze` で進む）。VM の LoadGlobal cache の世代検証に使う。
    pub(crate) fn vm_slot_epoch(&self) -> u32 {
        self.slot_epoch
    }

    /// AsyncManager(num_thread=N [, raise_immediately=bool]) コンストラクタ
    /// `AsyncManager(...)` の評価済み引数版（#22-c）。
    /// キーワード引数（`num_thread=` / `raise_immediately=`）を見るので、
    /// **キーワード名を保持した `evaled` を受け取る**必要がある。
    pub(crate) fn make_async_manager_evaled(
        &mut self,
        evaled: Vec<(Option<String>, Value, bool)>,
    ) -> Result<Value, String> {
        let mut num_thread: usize = 1;
        let mut raise_immediately: bool = false;

        match evaled.as_slice() {
            [] => {}
            _ => {
                for (kw, val, _) in &evaled {
                    match kw.as_deref() {
                        Some("num_thread") | None => {
                            match val {
                                Value::Int(n) if *n > 0 => num_thread = *n as usize,
                                Value::UInt(n) => num_thread = *n as usize,
                                other => return Err(format!(
                                    "TypeError: AsyncManager num_thread must be a positive int, got '{}'",
                                    self.type_name(other)
                                )),
                            }
                        }
                        Some("raise_immediately") => {
                            match val {
                                Value::Bool(b) => raise_immediately = *b,
                                other => return Err(format!(
                                    "TypeError: AsyncManager raise_immediately must be bool, got '{}'",
                                    self.type_name(other)
                                )),
                            }
                        }
                        Some(k) => return Err(format!(
                            "TypeError: AsyncManager() got unexpected keyword argument '{k}'"
                        )),
                    }
                }
            }
        }

        let mgr = crate::interpreter::async_mgr::AsyncManagerData::new(num_thread, raise_immediately);
        Ok(Value::AsyncManager(crate::interpreter::value::SharedColl::from_data(mgr)))
    }
}

/// 呼び先の表示名（FFI 境界検査のエラーメッセージ用）。`mod.fn` 形式を優先する。
fn callee_display_name(func: &Expr) -> String {
    match func {
        Expr::Ident { name: n, .. } => n.clone(),
        Expr::Attr { object, attr, .. } => match object.as_ref() {
            Expr::Ident { name: base, .. } => format!("{base}.{attr}"),
            _ => attr.clone(),
        },
        _ => "<callee>".to_string(),
    }
}
