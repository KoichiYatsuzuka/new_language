// ops/typecheck.rs — 型・真偽値の判定: is_truthy / type_name / value_matches_type_ann / check_block_return_type / value_is_type / type_name_of。

use crate::interpreter::{py_interop, ClassValue, InstanceData, Interpreter, ModuleState, Value};
use crate::type_check::MetaKind;

/// 中身ごとに照らす型の綴り（`Union[..]` / `Option[..]` / `Intersection[..]` / `Result[..]`）を、種類と中身に分ける。ほかの型なら `None`。
///
/// ⚠ 中身は最後の `]` を 1 つだけ外し、括弧の外のカンマで分ける。以前は `]` を全部外してどのカンマでも切ったので、
///   `Option[Box[int]]` の `Box[int]` が `Box[int` になり、テンプレートの具体化のインスタンスがどの型にも合わなかった
///   （オーバーロードの選択と `block_return` の照合・open_bugs.md の #63・2026-12-23）
fn type_parts(ann: &str) -> Option<(&str, Vec<&str>)> {
    let (kind, rest) = ann.split_once('[')?;
    if !matches!(kind, "Union" | "Option" | "Optional" | "Intersection" | "Result") {
        return None;
    }
    let parts = crate::type_check::split_top_level_commas(rest.strip_suffix(']')?);
    Some((kind, parts.into_iter().map(str::trim).collect()))
}

/// `"list[T]"` からアイテム型 `"T"` を取り出す。`"list"` や他の型は `None` を返す。
fn extract_list_elem_type(ann: &str) -> Option<&str> {
    let inner = ann.strip_prefix("list[")?.strip_suffix(']')?;
    Some(inner.trim())
}

/// 外部言語から受け取った値の型名（タプルの要素型名・エラーメッセージ用）。インスタンスはクラス名、`None` は
/// `NoneType`、それ以外は [`runtime_type_name`]。Python（2-6）と cs-proc / js-proc（5-2）が使う。
/// ⚠ 2-6 より前の Python の境界は表に無い型を 'unknown' と出していた。
#[cfg_attr(not(feature = "native"), allow(dead_code))]
pub(crate) fn element_type_name(val: &Value) -> String {
    match val {
        Value::None => "NoneType".to_string(),
        Value::Instance(inst) => inst.borrow().class().name.clone(),
        Value::CsObject(o) => o.class_name.clone(),
        other => runtime_type_name(other).to_string(),
    }
}

/// 値のランタイム型名（エラーメッセージ用）。**`Interpreter` を持たない場所でも使う**ため
/// 自由関数にしてある（`DictData::reject_key` がキーの型名を出すのに要る・B1-a）。
/// `Interpreter::type_name` はこれに委譲するだけ。
pub(crate) fn runtime_type_name(val: &Value) -> &'static str {
    match val {
        Value::Int(_) => "int",
        Value::UInt(_) => "uint",
        Value::Float(_) => "float",
        Value::Complex(_, _) => "complex",
        Value::Str(_) => "str",
        Value::Bytes(_) => "bytes",
        Value::Bool(_) => "bool",
        Value::None => "NoneType",
        Value::Undefined => "Undefined",
        // 展開時にしか存在しない AST 断片（設計書 §1.2）。
        Value::Code(_) => "Code",
        // ⚠ 種別ごとに違う型名を返す（`meta_class` と `meta_member` は別の型）。
        Value::Meta(m) => m.kind.name(),
        Value::List(_) => "list",
        Value::FrozenList { .. } => "fixed_list",
        Value::Function(_) | Value::OverloadedFn(_) => "function",
        Value::Class(_) | Value::Type(_) => "type",
        Value::Trait(_) => "trait",
        Value::Protocol(_) => "protocol",
        Value::Instance(_) => "object",
        Value::TemplateFn(_) | Value::TemplateClass(_) => "template",
        Value::GeneratorFn(_) | Value::TemplateGenFn(_) => "gen_function",
        Value::Generator(_) => "generator",
        Value::Dict(_) => "dict",
        Value::Tuple(_) => "tuple",
        Value::Set(_) => "set",
        Value::FrozenSet(_) => "frozenset",
        // `.params` の要素など（`meta_projection` の `record`）は、モジュールではなくメタ情報
        Value::Namespace(ns) => ns.record_kind().map_or("module", MetaKind::name),
        Value::PyObject(_) => "object",
        Value::FileObject(_) => "FileObject",
        Value::NativeFunction(_) => "function",
        Value::Ptr(_) => "Ptr",
        Value::Slice(_) => "slice",
        Value::AsyncManager(_) => "AsyncManager",
        Value::AsyncStatusVal(_) => "Async",
        Value::Signal(_) => "Signal",
        Value::EventLoop(_) => "EventLoop",
        Value::CsObject(o) => {
            let _ = o;
            "cs_object"
        }
        Value::JsProcFn(_) => "function",
        Value::ResultVal { ok, .. } => {
            if *ok { "Ok" } else { "Err" }
        }
    }
}

/// **組み込み型名 → 値が適合するか**（タスク 6.1）。
///
/// # なぜ 1 本にまとめたのか
///
/// 実行時の適合判定は**独立に 3 本**あり、同じ型名について答えが割れていた。
/// `uint` で実測した食い違い（`let x: uint = 5` の実体は `Value::Int`）:
///
/// | 経路 | 述語 | 結果 |
/// |---|---|---|
/// | `x is uint` | `value_is_type` | **False**（`Value::UInt` を要求） |
/// | `block ->uint: block_return 5` | `value_matches_type_ann` | **TypeError**（拒否） |
/// | フィールド代入 | `TypeTag` ＋ A-3 の相互許容 | 通る |
///
/// ⇒ **同じ値・同じ型名なのに地点で答えが違う**状態だった。
///
/// # `uint` と `int` は相互に許容する
///
/// ⚠⚠ `Value::UInt` が生まれるのは**ハンドル値と `uint()` 変換だけ**で、
/// `let x: uint = 5` も `f(v: uint)` も値としては `Value::Int` を束縛する。
/// `uint` の位置で `Value::UInt` だけを要求すると、実バグを塞がずに**正常なコードが落ちる**。
/// ⇒ 整数族は通す（`str` / `bool` の混入は弾く）。A-3 が `store_field` に入れた規則と同じ。
///
/// 戻り値 `None` は「**この表が知らない名前**」＝クラス・trait・protocol・容器の
/// 型引数つき表記など。呼び出し側がそれぞれの解決へ落とす。
pub(crate) fn primitive_ann_matches(ann: &str, val: &Value) -> Option<bool> {
    // C ABI 型（int32 等）は基底型（int/float）の別名として扱う。
    let ann = crate::ast::c_abi_base_type(ann).unwrap_or(ann);
    let r = match ann {
        "Any" => true,
        // すべての値は `object` の派生（タスク 6-10・CPython と同じ）。`x is object` / 注釈の `object` は何でも受ける。
        "object" => true,
        "None" => matches!(val, Value::None),
        "Undefined" => matches!(val, Value::Undefined),
        // ⚠ 整数族（上の doc）。
        "int" | "uint" => matches!(val, Value::Int(_) | Value::UInt(_)),
        "float" => matches!(val, Value::Float(_)),
        "complex" => matches!(val, Value::Complex(_, _)),
        "str" => matches!(val, Value::Str(_)),
        "bytes" => matches!(val, Value::Bytes(_)),
        "bool" => matches!(val, Value::Bool(_)),
        "list" => matches!(val, Value::List(_)),
        "fixed_list" => matches!(val, Value::FrozenList { .. }),
        "list_like" => matches!(val, Value::List(_) | Value::FrozenList { .. }),
        "dict" => matches!(val, Value::Dict(_)),
        "set" => matches!(val, Value::Set(_)),
        "frozenset" => matches!(val, Value::FrozenSet(_)),
        "tuple" => matches!(val, Value::Tuple(_)),
        "slice" => matches!(val, Value::Slice(_)),
        // 以前は表に無く、`x is type` がいつも偽、`let g: function = f` ごしに `type` の仮引数へ渡すと `TypeError` だった（open_bugs.md #8・2026-12-28）
        "type" => is_type_value(val),
        // ⚠ `__call__` を持つインスタンス・クラスも「呼べる」ので `function`。
        //    以前は `value_matches_type_ann` が `JsProcFn` を含み `value_is_type` が
        //    含まないという**もう 1 つの食い違い**があった。
        // ⚠ 引数と戻り値の型を書いた形（`function[int]->str`・`function->int`）も、ほかの容器と同じく外側だけ見る（呼べるか）。
        //    署名は静的検査の担当。以前は書いた形が `value_is_type` へ落ちて関数の値に合わず、`loop_yield one` を
        //    `->list[function[]->int]` に積むと `TypeError` になった（open_bugs.md #82）。
        _ if crate::builtin_names::fn_type_rest(ann).is_some() => match val {
            Value::Function(_)
            | Value::OverloadedFn(_)
            | Value::GeneratorFn(_)
            | Value::NativeFunction(_)
            | Value::JsProcFn(_) => true,
            Value::Instance(inst) => inst.borrow().class().methods.contains_key("__call__"),
            Value::Class(cls) => cls.methods.contains_key("__call__"),
            _ => false,
        },
        // `Ptr` / `Ptr[T]` は要素型まで見る（3-3・`ptr_ann_matches` の doc）
        _ if ann == "Ptr" || ann.starts_with("Ptr[") => {
            crate::interpreter::value::ptr_ann_matches(ann, val).unwrap_or(false)
        }
        // 型引数つきの容器表記は外側だけ見る（要素型は静的検査の担当）。
        _ if ann.starts_with("list[") => matches!(val, Value::List(_)),
        _ if ann.starts_with("fixed_list[") => matches!(val, Value::FrozenList { .. }),
        _ if ann.starts_with("list_like[") => {
            matches!(val, Value::List(_) | Value::FrozenList { .. })
        }
        _ if ann.starts_with("dict[") => matches!(val, Value::Dict(_)),
        _ if ann.starts_with("set[") => matches!(val, Value::Set(_)),
        _ if ann.starts_with("frozenset[") => matches!(val, Value::FrozenSet(_)),
        _ if ann.starts_with("tuple[") => matches!(val, Value::Tuple(_)),
        // 中身が CPython の list / dict / set（pandas_import_plan.md の D-12・2-7）。ほかの容器と同じく外側だけ見る（要素は
        // 静的検査と、写して受け取るときの照合の担当）。
        _ if ann == "py_list" || ann.starts_with("py_list[") => py_collection_is(val, "list"),
        _ if ann == "py_dict" || ann.starts_with("py_dict[") => py_collection_is(val, "dict"),
        _ if ann == "py_set" || ann.starts_with("py_set[") => py_collection_is(val, "set"),
        // ジェネレータも外側だけ見る（フェーズ10 10-7 で `generator[T]` を注釈に書けるようにした）。
        "generator" => matches!(val, Value::Generator(_)),
        _ if ann.starts_with("generator[") => matches!(val, Value::Generator(_)),
        // 展開時の値（メタ情報とその要素・`Code`）。以前は表に無く、`m is meta_class` が黙って偽だった（open_bugs.md #7・2026-12-28）
        _ if ann == "Code" || MetaKind::from_name(ann).is_some() => runtime_type_name(val) == ann,
        _ => return None,
    };
    Some(r)
}

/// 型の値か（組み込みの型・クラス・trait・protocol）。`len` などの組み込みの関数も `Value::Type` で持っているが、型ではない。
pub(super) fn is_type_value(val: &Value) -> bool {
    match val {
        Value::Class(_) | Value::Trait(_) | Value::Protocol(_) => true,
        Value::Type(name) => !crate::interpreter::eval::is_builtin_function_name(name),
        _ => false,
    }
}

/// 値が型の名前に合うかの答えと、その決まり方（[`Interpreter::type_answer`]）。書いた場所に答えを覚える
/// `type_test` が使う（speed_plan.md 3-14）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TypeAnswer {
    /// 値の種類かクラスと、名前（と、書いた場所のモジュール）だけで決まる。次も同じ答えになる
    Fixed(bool),
    /// 名前が今何に束縛されているかで決めた
    Bound(bool),
}

impl TypeAnswer {
    /// 答え。
    pub(crate) fn answer(self) -> bool {
        match self {
            TypeAnswer::Fixed(b) | TypeAnswer::Bound(b) => b,
        }
    }
}

/// `val` が CPython の `kind`（`list` / `dict` / `set`）か（`py_list` などの型の照合・D-12）。
fn py_collection_is(val: &Value, kind: &str) -> bool {
    match val {
        Value::PyObject(h) => py_interop::py_collection_kind(h) == Some(kind),
        _ => false,
    }
}

/// 組み込みの値（数・文字列・コレクション …）でない種類のパターン: 関数・クラス・インスタンス・ハンドルなど（いつも真で、
/// 組み込みの表 `builtin_members` に無い）。`match` を網羅のまま 2 か所で書くためのマクロ（種類を足したらここへ）。
macro_rules! object_like_value {
    () => {
        Value::Function(_)
            | Value::OverloadedFn(_)
            | Value::Class(_)
            | Value::Instance(_)
            | Value::Type(_)
            | Value::Trait(_)
            | Value::Protocol(_)
            | Value::TemplateFn(_)
            | Value::TemplateClass(_)
            | Value::GeneratorFn(_)
            | Value::TemplateGenFn(_)
            | Value::Namespace(_)
            | Value::FileObject(_)
            | Value::NativeFunction(_)
            // ⚠ NULL の `Ptr` は無い（NULL は `None`・D-8）ので常に真。解放済みでも真（使えばエラー）
            | Value::Ptr(_)
            | Value::Slice(_)
            | Value::AsyncManager(_)
            | Value::AsyncStatusVal(_)
            | Value::Signal(_)
            | Value::EventLoop(_)
            | Value::CsObject(_)
            | Value::JsProcFn(_)
            | Value::ResultVal { .. }
    };
}

impl Interpreter {
    /// 値の真偽判定を行う。
    ///
    /// Python ライクなルール:
    /// - `Bool` → そのまま
    /// - `Int` → `0` なら偽、それ以外は真
    /// - `Float` → `0.0` なら偽、それ以外は真
    /// - `Str` → 空文字列なら偽、それ以外は真
    /// - `None` → 偽
    /// - `List` → 空リストなら偽、非空なら真
    /// - `Dict` → 空辞書なら偽、非空なら真
    /// - `Tuple` → 空タプルなら偽、非空なら真
    /// - 関数・クラス・インスタンス等 → 常に真
    ///
    /// - `val`: 真偽を判定する値
    ///
    /// 戻り値: `true` または `false`
    pub(crate) fn is_truthy(&self, val: &Value) -> bool {
        match val {
            Value::Bool(b) => *b,
            Value::Int(n) => *n != 0,
            Value::UInt(n) => *n != 0,
            Value::Float(f) => *f != 0.0,
            Value::Complex(re, im) => *re != 0.0 || *im != 0.0,
            Value::Str(s) => !s.is_empty(),
            Value::Bytes(b) => !b.is_empty(),
            Value::None => false,
            Value::Undefined => false,
            // 空の `Code`（設計書 §1.2 の B-2）は偽。`if frag:` で「何も出さない」を書ける。
            Value::Code(lines) => !lines.is_empty(),
            // メタ情報は常に真（対象が存在するから値がある）。
            Value::Meta(_) => true,
            Value::List(items) => !items.borrow().is_empty(),
            Value::FrozenList { state, .. } => state.borrow().len > 0,
            Value::Dict(d) => !d.borrow().is_empty(),
            Value::Tuple(t) => !t.is_empty(),
            Value::Set(s) => !s.borrow().is_empty(),
            Value::FrozenSet(s) => !s.is_empty(),
            // ⚠ CPython のオブジェクトの真偽は CPython に尋ねる（`__bool__` / `__len__`・投げうる）ので `eval_truthy` が先に
            //   受け持つ（2-2）。ここはエラーを返せないので、届いたら真（`__bool__` の無いオブジェクトと同じ）。届く呼び手は無い
            //   （`apply_unary` は `apply_unary_dyn` からだけ呼ばれ、そちらが CPython のオブジェクトを先に受ける）。
            Value::PyObject(_) => true,
            // 関数・クラス・インスタンス・ジェネレータ・名前空間等は常に真
            Value::Generator(_) | object_like_value!() => true,
        }
    }

    /// 値のランタイム型名を文字列として返す（エラーメッセージや型検査に使用）。
    ///
    /// - `val`: 型名を取得する値
    ///
    /// 戻り値: `"int"`, `"str"`, `"list"`, `"object"` 等の静的文字列
    pub(crate) fn type_name(&self, val: &Value) -> &'static str {
        runtime_type_name(val)
    }

    /// ランタイム値が、**変えずに**型アノテーション文字列の型の値として使えるかを判定する（`mustbe` / block_return / loop_yield /
    /// オーバーロードの選択）。`new_type` の値は元の型に合わない（元の型を期待する所へは値の部分を入れる・D-17。型テスト `is` は真・#91）。
    ///
    /// - `Any` は常に true。`list[T]`, `dict[K,V]` 等はアウター型のみチェック（`list` として扱う）。
    /// - `Optional[T]` / `Option[T]` は None またはインナー型、`Union[T,U,...]` は各候補のいずれか、`Intersection[T,U,...]` は全部、
    ///   `Result[T, E]` は `Ok` の値なら T・`Err` の値なら E。
    /// - クラス名（テンプレートの具体化 `Box[int]` は綴りの全体）・トレイト名は `value_is_type` に委譲する。
    pub(crate) fn value_matches_type_ann(&self, val: &Value, ann: &str) -> bool {
        // C ABI 型（int32 等）は基底型（int/float）の別名として扱う
        let ann = crate::ast::c_abi_base_type(ann).unwrap_or(ann);
        // ⚠⚠ 組み込み型名は**唯一の表**で判定する（タスク 6.1）。ここに arm を足すと
        //    `value_is_type` / `TypeTag` とずれるので、足すなら `primitive_ann_matches` へ。
        if let Some(r) = primitive_ann_matches(ann, val) {
            return r;
        }
        if let Some((kind, parts)) = type_parts(ann) {
            let ok = |t: &&str| self.value_matches_type_ann(val, t);
            return match kind {
                "Union" => parts.iter().any(ok),
                "Intersection" => parts.iter().all(ok),
                "Result" => matches!(val, Value::ResultVal { ok, inner }
                    if parts.get(usize::from(!*ok)).is_some_and(|t| self.value_matches_type_ann(inner, t))),
                _ => matches!(val, Value::None) || parts.iter().all(ok), // Option / Optional
            };
        }
        // protocol の型引数は確かめようが無い（メンバーがあるかだけを見る）ので、名前だけで照らす（`Iterable[int]`・open_bugs.md の #106）
        let outer = ann.find('[').map(|i| &ann[..i]).filter(|o| matches!(self.type_target(o), Some(Value::Protocol(_))));
        self.own_type_answer(val, outer.unwrap_or(ann)).answer()
    }

    /// `block_return` の値の型をアノテーション文字列に対してチェックする。不一致の場合は `Err(TypeError: ...)` を返す。
    pub(crate) fn check_block_return_type(&self, val: &Value, ann: &str) -> Result<(), String> {
        if self.value_matches_type_ann(val, ann) {
            return Ok(());
        }
        let ann = crate::module_path::shown_type(ann);
        Err(format!("TypeError: block_return value has type '{}', but '{ann}' was expected", self.type_name(val)))
    }

    /// `loop_yield` の値の型を、for/while 式の `->list[T]` アノテーションに対して検査する（#35）。
    ///
    /// `ann` が `list[T]` の形でなければ検査しない（`Ok(())`）。
    /// ⚠ **`Op::CheckLoopYield` の唯一の実装**（ツリーウォークの `exec_loop_yield` は #33 で削除）。
    /// メッセージが 1 文字でもずれると off/on 比較が割れる。
    pub(crate) fn check_loop_yield_type(&self, val: &Value, ann: &str) -> Result<(), String> {
        let Some(elem_type) = extract_list_elem_type(ann) else {
            return Ok(());
        };
        if self.value_matches_type_ann(val, elem_type) {
            return Ok(());
        }
        Err(format!(
            "TypeError: loop_yield value has type '{}', but element type '{}' was expected (from ->{})",
            self.type_name(val),
            crate::module_path::shown_type(elem_type),
            crate::module_path::shown_type(ann)
        ))
    }

    /// 組み込みの値の種類（protocol の型テストが組み込みの表 `builtin_members` を引く・pandas_import_plan.md の 6-6）。
    /// 組み込みの値でないオブジェクト（インスタンス・関数・CPython のオブジェクトなど）は `None`。
    ///
    /// ⚠ `match` は網羅（`_` を書かない）。値の種類を足したら、ここで組み込みの値かを決めること（静的な側は
    ///   `builtin_members::shape_of`）。
    pub(crate) fn builtin_kind_of_value(val: &Value) -> Option<crate::type_check::builtin_members::BuiltinKind> {
        use crate::type_check::builtin_members::BuiltinKind as K;
        Some(match val {
            Value::Int(_) | Value::UInt(_) => K::Int,
            Value::Bool(_) => K::Bool,
            Value::Float(_) => K::Float,
            Value::Complex(..) => K::Complex,
            Value::Str(_) => K::Str,
            Value::Bytes(_) => K::Bytes,
            Value::None => K::NoneValue,
            Value::List(_) | Value::FrozenList { .. } => K::List,
            Value::Tuple(_) => K::Tuple,
            Value::Dict(_) => K::Dict,
            Value::Set(_) => K::Set,
            Value::FrozenSet(_) => K::FrozenSet,
            Value::Generator(_) => K::Generator,
            Value::Undefined | Value::Code(_) | Value::Meta(_) | Value::PyObject(_) | object_like_value!() => return None,
        })
    }

    /// 値が指定した型名に一致するかを判定する（`is` 型ガードのランタイム検査）。答えの決まり方は [`Self::type_answer`]。
    pub(crate) fn value_is_type(&self, val: &Value, type_name: &str) -> bool {
        self.type_answer(val, type_name).answer()
    }

    /// `val` が `type_name` かの答えと、その決まり方（`is` / `match` の `is T:` の規則）。`new_type` の値は、元のクラス・元の組み込みの
    /// 型と、連鎖の途中の `new_type` にも真（open_bugs.md の #91・2026-12-27 の利用者の決定）。ほかは [`Self::own_type_answer`]。
    pub(crate) fn type_answer(&self, val: &Value, type_name: &str) -> TypeAnswer {
        let own = self.own_type_answer(val, type_name);
        let Value::Instance(inst) = val else { return own };
        if own.answer() {
            return own;
        }
        let inst = inst.borrow();
        let class = inst.class();
        if !class.is_user_new_type() {
            return own;
        }
        if class.is_new_type_of_builtin(type_name) {
            return TypeAnswer::Fixed(true);
        }
        match self.type_target(type_name) {
            Some(Value::Class(t)) if class.is_new_type_of(t.desc) => TypeAnswer::Bound(true),
            Some(Value::TemplateClass(t)) if self.new_type_of_instantiation(&class, &t) => TypeAnswer::Bound(true),
            _ => own,
        }
    }

    /// `class` が、テンプレート `tmpl` の具体化から作った `new_type` か（`new_type B: Box[int]` の `B` は `Box` に真）。
    fn new_type_of_instantiation(&self, class: &ClassValue, tmpl: &crate::interpreter::TemplateClassValue) -> bool {
        let mut parent = class.new_type_parent.as_ref().and_then(|p| self.new_type_parent_class(p));
        while let Some(c) = parent {
            if self.is_instantiation_of(&c, tmpl) {
                return true;
            }
            parent = c.new_type_parent.as_ref().and_then(|p| self.new_type_parent_class(p));
        }
        false
    }

    /// `val` が、変えずに `type_name` の値として使えるかの答えと、その決まり方（[`Self::type_answer`] と [`Self::value_matches_type_ann`] の
    /// **唯一の規則**）。
    ///
    /// 1. 組み込みの型の名前（`int` / `object` / `function` …）は表 `primitive_ann_matches` が答える
    /// 2. ほかの名前は、今の大域で指すもの（[`Self::type_target`]）を引き、**型記述子**で照らす: クラスは同じクラスかその派生、
    ///    trait は先祖の配列に載っているか、protocol は必須メンバーを全部持つか、テンプレートはその具体化か
    /// 3. 指すものが無い名前（関数の中の enum・外部の言語のクラスなど）は、クラスの名前で照らす
    ///
    /// ⚠ 以前は 2 を引かずに名前だけで照らしていたので、`from tags import Tag as T` した `T`・モジュールの trait と protocol
    ///   （`x is m.Shape`）がいつも偽、別のモジュールの同じ名前の trait・protocol が真、非同期タスクの中の利用者の protocol が偽だった
    ///   （open_bugs.md の #89・2026-12-23）。
    fn own_type_answer(&self, val: &Value, type_name: &str) -> TypeAnswer {
        use TypeAnswer::{Bound, Fixed};
        // ⚠⚠ 組み込み型名は**唯一の表**で判定する（タスク 6.1）。以前はここに 2 本目のコピーがあり、`uint`（`Value::UInt` だけを要求）・
        //    `function`（`JsProcFn` を含まない）・`fixed_list` / `list_like` の扱いが `value_matches_type_ann` と食い違っていた。
        if let Some(r) = primitive_ann_matches(type_name, val) {
            return Fixed(r);
        }
        if let Value::Instance(inst) = val {
            // 今の大域のモジュールで定義したクラスなら、引くまでもなくその名前はこのクラス（1 つのモジュールに同じ名前のクラスは 1 つだけ）。
            // ⚠ 名前を毎回引くと、`is` を回すだけのループが 15%（写さずに引いても 9%）遅くなった。
            // ⚠ 対話 REPL でクラスを定義し直すと、前のクラスのインスタンスも名前で一致する。
            let inst = inst.borrow();
            if Self::named_as(&inst.class(), type_name) && self.defined_here(&inst.class()) {
                return Fixed(true);
            }
        }
        if type_name == "Self" {
            return Bound(self.is_self_instance(val));
        }
        let target = self.type_target(type_name);
        if let Some(Value::Protocol(p)) = &target {
            return Bound(self.is_of_protocol(val, p));
        }
        Bound(match val {
            Value::Instance(inst) => return Self::instance_answer(self, &inst.borrow(), type_name, target.as_ref()),
            Value::Class(cls) => match &target {
                Some(Value::Class(t)) => Self::same_class(cls, t),
                _ => cls.name == type_name,
            },
            Value::FileObject(_) => type_name == "FileObject",
            // C# のオブジェクト（cs-dll / cs-proc・ffi_value_exchange_plan.md 2-1）。名前で照らすのは、何も指さない名前（`import .. as cp` だけの
            // ときの素の `Person`）だけ（同じ名前の Arrow のクラスにも真だった・open_bugs.md の #107）。
            Value::CsObject(o) => match &target {
                Some(Value::Class(t)) => std::rc::Rc::ptr_eq(t.rc(), o.class.rc()) || t.desc == o.class.desc,
                Some(_) => false,
                None => o.class.name == type_name,
            },
            // Python のオブジェクト（Python のクラスのインスタンス・ffi_value_exchange_plan.md 7-27）: 名前が CPython のクラスを指すなら、
            // CPython の `isinstance` で判定する（pandas_import_plan.md の 1-3）。⚠ 名前と `__module__` の照合だと、再エクスポートした
            // クラス（`pk.Frame` の `__module__` は定義元の `pk.frames`）が偽になっていた
            #[cfg(feature = "native")]
            Value::PyObject(h) => {
                if let Some(Value::PyObject(cls)) = &target {
                    if let Some(r) = py_interop::py_isinstance(h, cls) {
                        return Bound(r);
                    }
                }
                // 引けない名前は、クラスとその基底（MRO）の名前で判定する。型をモジュールで修飾して書いたとき（`pc.Box`）は、モジュールの
                // 名前空間の名前とクラスの `__module__` も一致すること（別のモジュールの同名のクラスを取り違えない）
                let (qualifier, bare) = match type_name.rsplit_once('.') {
                    Some((q, b)) => (Some(q), b),
                    None => (None, type_name),
                };
                let module = qualifier.and_then(|q| match self.dotted_value(q) {
                    Some(Value::Namespace(ns)) => Some(ns.name.clone()),
                    _ => None,
                });
                py_interop::py_class_mro(h)
                    .iter()
                    .any(|(m, n)| n == bare && module.as_deref().is_none_or(|want| want == m))
            }
            _ => false,
        })
    }

    /// `val` が `Self`（今の本体のクラス・[`Self::class_context`]）のインスタンスか（`x mustbe Self`・`x => Self`・`->Self` のブロック式）。
    ///
    /// `new_type` に写した本体では、元のクラスのインスタンス（本体に `C(..)` と書いた値）も受ける: 静的な検査は元のクラスの本体として見ている。
    ///
    /// ⚠ 以前は `Self` という名前のクラスを探したので、いつも偽だった（open_bugs.md の #96・2026-12-23）
    fn is_self_instance(&self, val: &Value) -> bool {
        let Value::Instance(inst) = val else { return false };
        let class = inst.borrow().class().clone();
        let mut target = self.class_context();
        while let Some(t) = target {
            if Self::class_is_subclass(&class, &t) {
                return true;
            }
            target = t.new_type_parent.as_ref().and_then(|p| self.new_type_parent_class(p));
        }
        false
    }

    /// インスタンス `inst` が、名前 `type_name` の指すもの `target`（protocol を除く）か。
    fn instance_answer(&self, inst: &InstanceData, type_name: &str, target: Option<&Value>) -> TypeAnswer {
        use TypeAnswer::{Bound, Fixed};
        let class = inst.class();
        match target {
            // ⚠ enum のメンバーのクラスは、引いた `Name` クラス（メンバーを持つ方）とは別のクラス（`build_enum_classes`）。
            //   `Self::same_class` が同じ enum かで見る。
            Some(Value::Class(t)) => {
                let yes = Self::class_is_subclass(&class, t);
                // どちらのクラスも自分の名前のままで名前が違えば、その名前が別のモジュールの同じ名前のクラスを指しても偽のまま
                if !yes && t.name == type_name && !Self::named_as(&class, type_name) {
                    return Fixed(false);
                }
                Bound(yes)
            }
            // テンプレートの名前（`is Box` / `is m.Box`）は、どの具体化にも真（known_bugs.md #39・フェーズ10 10-10）
            Some(Value::TemplateClass(t)) => Bound(self.is_instantiation_of(&class, t)),
            Some(Value::Trait(t)) => Bound(inst.class_desc().is_or_descends(*t)),
            // 指すものが無い: 名前で照らす（関数の中の enum・モジュールの正式な名前 `tags.Tag` / `tags.Box[int]`）
            _ => Bound(class.is_a(type_name) || Self::named_as(&class, type_name) || Self::qualified_class_matches(&class, type_name)),
        }
    }

    /// `class` が自分の名前 `name` で定義されたクラスか（単相化したクラスは具体化の名前 `Stack[int]` でも・フェーズ10 10-10）。
    fn named_as(class: &ClassValue, name: &str) -> bool {
        class.name == name || class.instance_name.as_deref() == Some(name)
    }

    /// 型の名前 `name` が今の大域で指すもの（クラス・テンプレート・trait・protocol・CPython のクラス）。ほかの値か、束縛が無ければ `None`。
    ///
    /// 例: `tags.Tag`（モジュールのクラス）、`from tags import Tag as T` の `T`、取り込んだテンプレートの具体化 `Box[int]`
    ///
    /// ⚠ 裸の名前は今の大域（`scopes[0]`）だけを引く。クラスとその `import` は最上位にしか書けない（10-16）ので、型の名前は大域の
    ///   束縛。`get_var` はローカルの枠を先に見るが、VM で関数を呼んでも呼び出し側の枠は残るので、非同期タスクの本体が
    ///   見ていた本体の `V`（タスクの枠に置かれる）をモジュールの関数の中から引いてしまっていた。
    pub(crate) fn type_target(&self, name: &str) -> Option<Value> {
        let is_type = |v: &Value| {
            matches!(v, Value::Class(_) | Value::TemplateClass(_) | Value::Trait(_) | Value::Protocol(_) | Value::PyObject(_))
        };
        if let Some(var) = self.scopes[0].get(name) {
            return var.with_value(|v| is_type(v).then(|| v.clone()));
        }
        if name.contains(['.', '[']) {
            return self.dotted_value(name).filter(is_type);
        }
        None
    }

    /// `class` が今の大域のモジュールで定義した（組み込みでない）クラスか。
    /// ⚠ 組み込みのクラス（`module_name` は本体と同じ `None`）は含めない（本体の `class KeyError` と、モジュールの中で出た組み込みの
    ///   `KeyError` を取り違える）。
    pub(crate) fn defined_here(&self, class: &ClassValue) -> bool {
        let here = self.global_module_names.get(self.cur_globals as usize).and_then(|n| n.as_deref());
        class.module_name.as_deref() == here && !class.desc.is_builtin()
    }

    /// `class` がテンプレート `tmpl` の具体化か（known_bugs.md #39）: 具体化のクラス（`instance_name` を持つ）で、名前と
    /// 定義したモジュールが同じ。具体化は展開のときにテンプレートと同じモジュールの最上位で作る（`register_mono_instance`）。
    /// 1 つのモジュールに同じ名前のテンプレートは 1 つなので、別のモジュールの同じ名前のテンプレートとは区別できる。
    pub(crate) fn is_instantiation_of(
        &self,
        class: &crate::interpreter::ClassValue,
        tmpl: &crate::interpreter::TemplateClassValue,
    ) -> bool {
        class.instance_name.is_some()
            && class.name == tmpl.name
            && class.module_name.as_deref() == tmpl.module_name.as_deref()
    }

    /// 今の大域（`scopes[0]`）で `name` に束縛された、このモジュールがその名前で定義したクラスの型記述子。クラスでないとき・クラスの
    /// デコレータが別のクラスに替えたとき（open_bugs.md の #71）は `None`。
    /// コンパイル済みコードのガード（`ar_method_guard`）が使う。⚠ ローカルの枠は見ない（`type_target` と同じ理由）。
    pub(crate) fn global_class_desc(&self, name: &str) -> Option<crate::interpreter::ClassPtr> {
        self.scopes[0].get(name).and_then(|var| {
            var.with_value(|v| match v {
                Value::Class(cls) if Self::class_defined_as(cls, name, self.module_name_of(self.cur_globals)) => Some(cls.desc),
                _ => None,
            })
        })
    }

    /// 大域の番号 `globals` のモジュールの名前（本体のファイルなら `None`）。
    pub(crate) fn module_name_of(&self, globals: u32) -> Option<&str> {
        self.global_module_names.get(globals as usize)?.as_deref()
    }

    /// `class` が、モジュール `module` の本体が `name` という名前で定義したクラスか（テンプレートの具体化は `Pair[str, int]`・空白は見ない）。
    ///
    /// クラスのデコレータが別のクラスを返すと、名前はそのクラスを指す（open_bugs.md の #71）。コンパイル済みコードが名前で引いたクラスに、
    /// 書いた本体の機械語を使ってよいかはこれで決める。
    pub(crate) fn class_defined_as(class: &crate::interpreter::ClassValue, name: &str, module: Option<&str>) -> bool {
        let same_name = match class.instance_name.as_deref() {
            Some(inst) => name.chars().filter(|c| !c.is_whitespace()).eq(inst.chars()),
            None => class.name == name,
        };
        same_name && class.module_name.as_deref() == module
    }

    /// `class` が、名前で引いたクラス `target` と同じクラスか: クラスの型記述子が同じか、`class` が enum のメンバーの
    /// クラスで `target` がその enum（`build_enum_classes` はメンバーごとに別のクラスを作るので型記述子が違う。
    /// 同じモジュールの同じ名前の enum かで見る）。
    pub(crate) fn same_class(class: &crate::interpreter::ClassValue, target: &crate::interpreter::ClassValue) -> bool {
        target.desc == class.desc
            || class.enum_of.as_ref().is_some_and(|e| {
                target.enum_of.is_none() && &target.name == e && target.module_name == class.module_name
            })
    }

    /// `tags.Tag` / `tags.Box[int]` が、モジュール tags で定義したそのクラスか（10-8）。
    fn qualified_class_matches(class: &crate::interpreter::ClassValue, type_name: &str) -> bool {
        let Some(module) = class.module_name.as_deref() else {
            return false;
        };
        let Some(rest) = type_name.strip_prefix(module).and_then(|r| r.strip_prefix('.')) else {
            return false;
        };
        if rest == class.name {
            return true;
        }
        // 具体化の名前は空白を除いた正規形（`ClassValue::instance_name`）。
        match class.instance_name.as_deref() {
            Some(inst) => rest.chars().filter(|c| !c.is_whitespace()).eq(inst.chars()),
            None => false,
        }
    }

    /// 大域 `globals` で書いた名前 `name`（`Tag`・`l.Tag`）が指す値。
    pub(crate) fn type_value_in(&self, globals: u32, name: &str) -> Option<Value> {
        if let Some(absolute) = name.strip_prefix(crate::module_path::ABSOLUTE_PREFIX) {
            return self.absolute_value(absolute);
        }
        let mut parts = name.split('.');
        let first = self.global_value_in(globals, parts.next()?)?;
        parts.try_fold(first, |cur, seg| match &cur {
            Value::Namespace(ns) => self.namespace_member(ns, seg),
            _ => None,
        })
    }

    /// 読み込んだモジュールの名前から書いた名前（`pkg.util.Tag`・入口のファイルは `__main__.Tag`）が指す値
    /// （[`crate::module_path::ABSOLUTE_PREFIX`] の続き）。
    fn absolute_value(&self, path: &str) -> Option<Value> {
        let names = &path[..path.find('[').unwrap_or(path.len())];
        if let Some(name) = crate::module_path::entry_name(path) {
            return self.global_value_in(0, name);
        }
        if let Some(name) = crate::module_path::builtin_name(path) {
            return self.builtin_type_value(name);
        }
        // いちばん長いモジュールの名前から
        for (at, _) in names.match_indices('.').collect::<Vec<_>>().into_iter().rev() {
            let (module, rest) = (&path[..at], &path[at + 1..]);
            if let Some(g) = self.global_module_names.iter().rposition(|n| n.as_deref() == Some(module)) {
                // 具体化は型引数の指すクラスで引く（[`Self::namespace_member`] と同じ）
                let Some((base, args)) = crate::template_subst::split_instance_name(rest) else { return self.global_value_in(g as u32, rest) };
                return self.template_instance(&self.global_value_in(g as u32, base)?, args);
            }
            let parts: Vec<String> = module.split('.').map(str::to_string).collect();
            if let Some(ns) = self.loaded_module(&parts) {
                return rest.split('.').try_fold(Value::Namespace(ns), |cur, seg| match &cur {
                    Value::Namespace(ns) => self.namespace_member(ns, seg),
                    _ => None,
                });
            }
        }
        // C / C++ のスタブは、ヘッダのパスで読み込んである
        path.rsplit_once('.').and_then(|(module, name)| ModuleState::stub_class(self, Some(module), name))
    }

    /// `a.b`（名前空間を通した名前）が指す値。引けなければ `None`（7-27・Python のモジュールの名前空間を引く）。
    /// 最後の名前はテンプレートの具体化でもよい（`m.Box[t.Tag]`・型引数の中の `.` では分けない・open_bugs.md の #81）。
    /// ⚠ 評価コア（`native` なし）でも使う（別名で書いたテンプレート `m.Box`・known_bugs.md #39）。
    pub(crate) fn dotted_value(&self, path: &str) -> Option<Value> {
        if let Some(absolute) = path.strip_prefix(crate::module_path::ABSOLUTE_PREFIX) {
            return self.absolute_value(absolute);
        }
        let (names, args) = path.split_at(path.find('[').unwrap_or(path.len()));
        let last = names.rfind('.').map_or(0, |i| i + 1);
        let mut parts = names[..last].split_terminator('.').chain(std::iter::once(&path[last..]));
        let first = parts.next()?;
        // ⚠ 先頭のモジュールの名前は今の大域から引く（`import` は最上位にしか書けない・[`Self::type_target`] と同じ理由）
        let mut cur = match self.global_var(first) {
            Some(v) => v.get_value(),
            None if !args.is_empty() => self.imported_instance(first)?,
            None => return None,
        };
        for seg in parts {
            cur = match &cur {
                Value::Namespace(ns) => self.namespace_member(ns, seg)?,
                _ => return None,
            };
        }
        Some(cur)
    }

    /// `mustbe` エラーメッセージ用: 値のランタイム型名を返す。
    pub(crate) fn type_name_of(&self, val: &Value) -> String {
        match val {
            Value::Int(_) => "int".to_string(),
            Value::UInt(_) => "uint".to_string(),
            Value::Float(_) => "float".to_string(),
            Value::Complex(_, _) => "complex".to_string(),
            Value::Str(_) => "str".to_string(),
            Value::Bool(_) => "bool".to_string(),
            Value::None => "None".to_string(),
            Value::Undefined => "Undefined".to_string(),
            Value::List(_) => "list".to_string(),
            Value::FrozenList { .. } => "fixed_list".to_string(),
            Value::Dict(_) => "dict".to_string(),
            Value::Set(_) => "set".to_string(),
            Value::FrozenSet(_) => "frozenset".to_string(),
            Value::Bytes(_) => "bytes".to_string(),
            Value::Tuple(_) => "tuple".to_string(),
            Value::Function(f) => format!("function({})", f.name),
            Value::OverloadedFn(_) => "function(overloaded)".to_string(),
            Value::GeneratorFn(g) => format!("generator_fn({})", g.name),
            Value::NativeFunction(n) => format!("function({})", n.fn_name),
            Value::Ptr(p) => format!("Ptr[{}]", p.elem_type()),
            Value::Class(c) => format!("class({})", c.name),
            // テンプレートの具体化は型引数まで（`Box[int]`・`mustbe Box[str]` の失敗で違いが分かるように）
            Value::Instance(i) => {
                let class = i.borrow().class().clone();
                crate::module_path::shown_type(class.instance_name.as_deref().unwrap_or(&class.name)).into_owned()
            }
            Value::CsObject(o) => o.class_name.clone(),
            Value::Slice(_) => "slice".to_string(),
            // Python のオブジェクトはそのクラスの名前（`mustbe` のエラーに出す・7-27）
            #[cfg(feature = "native")]
            Value::PyObject(h) => py_interop::py_class_mro(h)
                .first()
                .map(|(_, n)| n.clone())
                .unwrap_or_else(|| "object".to_string()),
            Value::ResultVal { ok, inner } => format!("{}({})", if *ok { "Ok" } else { "Err" }, self.type_name_of(inner)),
            other => runtime_type_name(other).to_string(),
        }
    }

}
