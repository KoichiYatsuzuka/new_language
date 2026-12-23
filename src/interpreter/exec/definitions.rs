// exec/definitions.rs — 定義文の実行: 関数/ジェネレータ定義、トレイト/プロトコル/new_type/enum/クラス定義。

use crate::interpreter::CapturedVar;
use crate::ast::Resolution;
use {
    std::cell::RefCell, std::collections::HashMap,
    std::rc::Rc,
    crate::ast::{
        Accessibility, Expr, FieldKind, Param,
        Stmt, TemplateParam,
    },
    crate::interpreter::{
        ExecResult, FnValue, GeneratorFnValue,
        Interpreter, NameMap, NameSet, TemplateClassValue, TemplateFnValue, TemplateGenFnValue, Value, Var,
    },
};

impl Interpreter {
    /// `fn` 定義を実行して関数値をスコープに登録する。テンプレート関数はテンプレート値として格納する。
    /// 同名の既存値と合成して関数値を作る（`fn` のオーバーロード規則・#27）。
    ///
    /// ツリーウォーク（`exec_fn_def`）と VM（`Op::MakeFn`）の**唯一の実装**。
    /// 「同じ判断をする 2 実装は片方を委譲にして畳む」（#22 系列）。
    pub(crate) fn merge_fn_overload(fn_val: Rc<FnValue>, existing: Option<Value>) -> Value {
        match existing {
            Some(Value::Function(prev)) => Value::overloads(vec![prev.rc().clone(), fn_val]),
            Some(Value::OverloadedFn(fns)) => {
                let mut fns = fns.to_vec();
                fns.push(fn_val);
                Value::overloads(fns)
            }
            _ => Value::Function(crate::interpreter::PtRef::new(fn_val)),
        }
    }

    /// `Op::MakeFn` の実体（#27）: 入れ子 `fn` の関数値を作る。
    ///
    /// キャプチャは 2 種類（ツリーウォークの `capture_env` と同じ区別・#27-d 段階 2b）:
    /// - `captured`（不変）= **生成時点の値を複製**する。呼び出し側が VM フレームの slot から読む。
    /// - `cell_captured`（可変）= **`Rc<RefCell<Value>>` を共有**する。外側フレームのセル表
    ///   （`Op::LoadCell`/`StoreCell` の相手）か `Interpreter::static_cells` から取る。
    ///
    /// ⚠ **自由変数の集合が `capture_env` とずれると閉包変数が黙って消える／共有が切れる**。
    /// VM コンパイラ側の判定は `nested_fn_captures` に 1 本化してある。
    /// `existing` は slot の現在値（オーバーロード合成用。未宣言なら `Value::None`）。
    // 引数が多いのは「クロージャ生成に要る素材」が単に多いから（名前・シグネチャ・本体・
    // 不変キャプチャ・可変キャプチャ・オーバーロード合成用の既存値）。struct に束ねると
    // 呼び出し側（`Op::MakeFn` の `#[inline(never)]` 本体）で組み立てコストが増えるだけ。
    #[allow(clippy::too_many_arguments)]
    /// 入れ子 `gen` のジェネレータ関数値を作る（bug_fix.md B13 段階 E）。
    ///
    /// `Op::MakeFn` の**ジェネレータ側**。捕捉の集め方は入れ子 `fn` と完全に同じで、
    /// 違いは作る値だけ（`FnValue` ではなく `GeneratorFnValue`）。
    /// ⚠ `fn` 側と違いオーバーロード合成は無い（`gen` に多重定義は無い）ので `existing` は見ない。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn make_nested_gen_value(
        &mut self,
        name: &str,
        params: &[Param],
        body: &[Stmt],
        captured: Vec<(String, Value)>,
        cell_captured: Vec<(String, std::rc::Rc<std::cell::RefCell<Value>>)>,
        // `outer.<locals>.inner`（`ChunkFnDef::qualname`・タスク 1-14）。
        qualname: Option<Rc<str>>,
        // 機械語の本体（コンパイル済みの関数の中の定義だけ・full_compile_plan.md 5-7）
        closure: Option<Rc<crate::interpreter::NativeClosure>>,
    ) -> Value {
        let mut env: HashMap<String, CapturedVar> = HashMap::new();
        // 不変は生成時点の値（複製済み）、可変はセルを共有する。
        for (n, v) in captured {
            env.insert(n, CapturedVar::Immutable(v));
        }
        for (n, c) in cell_captured {
            env.insert(n, CapturedVar::Mutable(c));
        }
        Value::GeneratorFn(crate::interpreter::PtRef::new(Rc::new(GeneratorFnValue {
            globals: self.cur_globals,
            owner_class: self.class_context(),
            name: name.to_string(),
            params: params.to_vec(),
            body: body.to_vec(),
            captured_env: env,
            qualname,
            group: None,
            closure,
        })))
    }

    pub(crate) fn make_nested_fn_value(
        &mut self,
        name: &str,
        params: &[Param],
        // ⚠ `&[Stmt]` ではなく `Rc` を受け取る（#45）。`Op::MakeFn` は定義サイトが持つ
        // `ChunkFnDef::body` の `Rc` をそのまま渡すので、**実体ごとの AST 複製が消える**
        // （本体 1 文で 0.2µs・1 文増えるごとに +0.19µs）。
        body: std::rc::Rc<[Stmt]>,
        return_type: Option<&str>,
        captured: Vec<(String, Value)>,
        // 可変キャプチャ（#27-d 段階 2b）。**セルを共有**するので値ではなく `Rc` を受け取る。
        cell_captured: Vec<(String, std::rc::Rc<std::cell::RefCell<Value>>)>,
        existing: Value,
        // 定義サイト共有の Chunk（#30）。`Op::MakeFn` は `ChunkFnDef::compiled` を渡す。
        // ツリーウォークの `exec_fn_def` 経由は定義サイトの器を持たないので `None`。
        vm_chunk: Option<crate::vm::chunk::SharedFnChunk>,
        // `outer.<locals>.inner`（`ChunkFnDef::qualname`・タスク 1-14）。
        qualname: Option<Rc<str>>,
        // 機械語の本体（コンパイル済みの関数の中の定義だけ・full_compile_plan.md 5-5）
        closure: Option<Rc<crate::interpreter::NativeClosure>>,
    ) -> Value {
        use crate::interpreter::CapturedVar;
        let mut captured_env: HashMap<String, CapturedVar> = captured
            .into_iter()
            .map(|(n, v)| (n, CapturedVar::Immutable(v)))
            .collect();
        for (n, cell) in cell_captured {
            captured_env.insert(n, CapturedVar::Mutable(cell));
        }
        let fn_val = Rc::new(FnValue {
            native: Default::default(),
            capture_plan: Default::default(),
            closure,
            globals: self.cur_globals,
            owner_class: self.class_context(),
            name: name.to_string(),
            params: params.to_vec(),
            body,
            captured_env,
            return_type: return_type.map(|s| s.to_string()),
            vm_chunk,
            bound: None,
            qualname,
            group: None,
        });
        let existing = match existing {
            Value::None => None,
            v => Some(v),
        };
        Self::merge_fn_overload(fn_val, existing)
    }

    pub(crate) fn exec_fn_def(
        &mut self,
        name: &str,
        template_params: &[TemplateParam],
        params: &[Param],
        body: &[Stmt],
        decorators: &[Expr],
        return_type: Option<&str>,
    ) -> Result<ExecResult, String> {
        if !template_params.is_empty() {
            let tmpl = Rc::new(TemplateFnValue {
                name: name.to_string(),
                template_params: template_params.to_vec(),
            });
            self.scopes
                .last_mut()
                .unwrap()
                .insert(name.to_string(), Var::new(Value::TemplateFn(crate::interpreter::PtRef::new(tmpl)), false));
            return Ok(ExecResult::Normal);
        }

        let captured_env = if self.scopes.len() > self.frame_floor {
            self.capture_env(body, params)
        } else {
            HashMap::new()
        };
        let fn_val = Rc::new(FnValue {
            native: self.native_fn_cell(name, params, return_type),
            capture_plan: Default::default(),
            closure: self.native_top_body(name, false),
            globals: self.cur_globals,
            owner_class: self.class_context(),
            // ⚠ 単相化した関数（`ident[str]`）の値の名前はテンプレートの名前（タスク 2-8）。
            //   実行時の具体化と同じ（traceback の `in ident`）。束縛名は `ident[str]` のまま。
            name: crate::template_subst::display_name(name).to_string(),
            params: params.to_vec(),
            body: std::rc::Rc::from(body),
            captured_env,
            return_type: return_type.map(|s| s.to_string()),
            // 定義サイトの器を持たない関数も、関数の値ごとの領域を持つ（copy_alloc_speed_plan.md 6-3）。
            // ⚠ 無いと `get_or_compile_chunk` が呼び出しのたびに `vm_chunks`（SipHash の表）を引き、`Weak` を戻していた。
            vm_chunk: Some(Default::default()),
            bound: None,
            // 最上位（とツリーウォークで走る本体の中）の関数は名前と同じ。
            qualname: None,
            group: None,
        });

        // 単相化した関数は、このスコープのテンプレートの具体化として登録する（タスク 2-15）。
        // ⚠ 置換で型が区別されるので、単相化した関数どうしが多重定義に合成されることは無い。
        if name.ends_with(']') {
            self.register_mono_instance(name, &Value::Function(crate::interpreter::PtRef::new(Rc::clone(&fn_val))));
        }
        if decorators.is_empty() {
            let existing = self
                .scopes
                .last()
                .and_then(|s| s.get(name))
                .map(|v| v.get_value());
            let new_value = Self::merge_fn_overload(fn_val, existing);
            self.scopes
                .last_mut()
                .unwrap()
                .insert(name.to_string(), Var::new(new_value, false));
        } else {
            let mut value = Value::Function(crate::interpreter::PtRef::new(fn_val));
            for dec_expr in decorators.iter().rev() {
                let dec = self.eval_definition_expr(dec_expr)?;
                value = self.apply_value_call(dec, value, name)?;
            }
            self.scopes
                .last_mut()
                .unwrap()
                .insert(name.to_string(), Var::new(value, false));
        }
        Ok(ExecResult::Normal)
    }

    /// `gen` 定義を実行してジェネレータ関数値をスコープに登録する。
    pub(crate) fn exec_gen_def(
        &mut self,
        name: &str,
        template_params: &[TemplateParam],
        params: &[Param],
        body: &[Stmt],
    ) -> Result<ExecResult, String> {
        if !template_params.is_empty() {
            let tmpl = Rc::new(TemplateGenFnValue {
                name: name.to_string(),
                template_params: template_params.to_vec(),
            });
            self.scopes.last_mut().unwrap().insert(
                name.to_string(),
                Var::new(Value::TemplateGenFn(crate::interpreter::PtRef::new(tmpl)), false),
            );
        } else {
            let captured_env = if self.scopes.len() > 1 {
                self.capture_env(body, params)
            } else {
                HashMap::new()
            };
            let gen_fn = Rc::new(GeneratorFnValue {
                globals: self.cur_globals,
                owner_class: self.class_context(),
                // ⚠ 単相化したジェネレータの値の名前はテンプレートの名前（タスク 2-8）。
                name: crate::template_subst::display_name(name).to_string(),
                params: params.to_vec(),
                body: body.to_vec(),
                captured_env,
                qualname: None,
                group: None,
                closure: self.native_top_body(name, true),
            });
            if name.ends_with(']') {
                self.register_mono_instance(name, &Value::GeneratorFn(crate::interpreter::PtRef::new(Rc::clone(&gen_fn))));
            }
            self.scopes.last_mut().unwrap().insert(
                name.to_string(),
                Var::new(Value::GeneratorFn(crate::interpreter::PtRef::new(gen_fn)), false),
            );
        }
        Ok(ExecResult::Normal)
    }

    // ---------------------------------------------------------------------------
    // Type definitions
    // ---------------------------------------------------------------------------

    /// `trait` 定義を実行してトレイト値をスコープに登録する。アクセス制御情報とフィールド順序も収集する。
    pub(crate) fn exec_trait_def(&mut self, name: &str, body: &[Stmt]) -> Result<ExecResult, String> {
        reject_unexpanded_member_decorators("trait", name, body)?;
        let mut trait_access: HashMap<String, Accessibility> = HashMap::new();
        let mut field_order: Vec<(String, bool, String)> = Vec::new();
        let mut has_vars = false;
        for stmt in body {
            if let Stmt::Field {
                name: fname,
                kind,
                type_ann,
                access,
                ..
            } = stmt
            {
                // `const` / `static mut` はインスタンスのフィールドではない（`define_trait_vars`・open_bugs.md #32）。コンパイル済みコードの
                // 静的なレイアウト（`value::static_trait_fields`）も同じ規則
                if matches!(kind, FieldKind::Const | FieldKind::StaticMut) {
                    has_vars = true;
                } else {
                    // ⚠ 型注釈も運ぶ。`build_field_index` が slot 順の `field_tags`
                    //   （実行時型判定）を組むのに要る。
                    field_order.push((fname.clone(), *kind == FieldKind::Mut, type_ann.clone()));
                }
                if *access != Accessibility::Public {
                    trait_access.insert(fname.clone(), access.clone());
                }
            }
            if let Stmt::FnDef {
                name: mname,
                access,
                ..
            } = stmt
            {
                if *access != Accessibility::Public {
                    trait_access.insert(mname.clone(), access.clone());
                }
            }
        }
        if !field_order.is_empty() {
            self.trait_field_order.insert(name.to_string(), field_order);
        }
        if !trait_access.is_empty() {
            self.trait_field_access
                .insert(name.to_string(), trait_access);
        }
        // `.arc` のモジュールでは DLL が出した trait の型記述子を使う（生成コードが型記述子のポインタで指せる・3-20 の ⅳ）
        let desc = crate::interpreter::value::module_trait_desc_for(self.cur_globals, name, false)
            .unwrap_or_else(|| crate::interpreter::ClassPtr::new_trait(name, false));
        if has_vars {
            self.define_trait_vars(desc, body)?;
        }
        self.declare_var(name.to_string(), Var::new(Value::Trait(desc), false));
        Ok(ExecResult::Normal)
    }

    /// `protocol` 定義を実行してプロトコル値をスコープに登録し、必須メンバーの表（[`Self::define_protocol`]）に足す。
    /// プロトコルは静的型チェック専用で、インスタンス化できない。
    pub(crate) fn exec_protocol_def(&mut self, name: &str, body: &[Stmt]) -> Result<ExecResult, String> {
        reject_unexpanded_member_decorators("protocol", name, body)?;
        let desc = crate::interpreter::value::module_trait_desc_for(self.cur_globals, name, true)
            .unwrap_or_else(|| crate::interpreter::ClassPtr::new_trait(name, true));
        self.define_protocol(desc, body);
        self.declare_var(name.to_string(), Var::new(Value::Protocol(desc), false));
        Ok(ExecResult::Normal)
    }

    /// `new_type name: OriginalType` を実行して新しい型をスコープに登録する。
    ///
    /// ⚠ `original` は**型式の文字列**（`int` / `list[int]` / `dict[str,int]`）であって
    /// 変数名とは限らない。`get_val` で引けるのは `int` や利用者クラスのように
    /// **同名の束縛がある**ものだけで、`list[int]` のような具体化済みジェネリクスは
    /// スコープに存在しない。そこで引けなかった場合は `Value::Type` に落として
    /// 下の「プリミティブを包む」経路へ流す。
    ///
    /// ⚠⚠ **落とす条件を「`from_ann` が通る」だけにしてはいけない。** 未知の裸の名前は
    /// `NamedInstance` として通ってしまい、`new_type N: Nonexistent` の `NameError` が
    /// 消える（実際に踏んだ）。⇒ **構造を持つ型（`list[int]` など）だけ**を落とし、
    /// 裸の名前は従来どおり `NameError` にする。
    pub(crate) fn exec_new_type_def(&mut self, name: &str, original: &str) -> Result<ExecResult, String> {
        let structural = crate::type_check::InferredType::from_ann(original)
            .is_some_and(|t| !matches!(t, crate::type_check::InferredType::NamedInstance(_)));
        let orig_val = match self.get_val(original) {
            Some(v) => v,
            None if structural => Value::Type(original.to_string()),
            None => return Err(format!("NameError: type '{original}' is not defined")),
        };
        match orig_val {
            Value::Class(orig_cls) => {
                let new_cls = Rc::new(crate::interpreter::ClassValue {
                    bases: orig_cls.bases.clone(),
                    methods: orig_cls.methods.clone(),
                    gen_methods: orig_cls.gen_methods.clone(),
                    field_defaults: orig_cls.field_defaults.clone(),
                    class_vars: orig_cls.class_vars.clone(),
                    field_mutability: orig_cls.field_mutability.clone(),
                    field_index: orig_cls.field_index.clone(),
                    field_count: orig_cls.field_count,
                    field_mutability_vec: orig_cls.field_mutability_vec.clone(),
                    field_access: orig_cls.field_access.clone(),
                    method_access: orig_cls.method_access.clone(),
                    static_method_names: orig_cls.static_method_names.clone(),
                    class_method_names: orig_cls.class_method_names.clone(),
                    static_vars: orig_cls.static_vars.clone(),
                    new_type_base: orig_cls.new_type_base.clone(),
                    // 親の型の値として入れる所（2-9）が親のクラスを引く
                    new_type_parent: Some(crate::interpreter::value::NewTypeParent {
                        globals: self.cur_globals,
                        name: original.to_string(),
                    }),
                    is_exception: orig_cls.is_exception,
                    raw_layout: orig_cls.raw_layout.clone(),
                    ..crate::interpreter::ClassValue::synthetic(name.to_string(), crate::interpreter::value::ClassPtr::new_user(name))
                });
                self.declare_var(name.to_string(), Var::new(Value::Class(crate::interpreter::PtRef::new(new_cls)), false));
            }
            Value::Type(type_name) => {
                // `new_type Meters: int` → `class Meters: mut value: int` と等価
                let init_body = vec![Stmt::AttrAssign {
                    target: Expr::Attr {
                        object: Box::new(Expr::Ident { name: "self".to_string(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: crate::token::Span::unknown() }),
                        attr: "value".to_string(),
                        span: crate::token::Span::unknown(),
                        attr_span: crate::token::Span::unknown(),
                        cache: Default::default(),
                        node_id: 0, // #16: 合成/変換コード（注釈対象外）
                    },
                    value: Expr::Ident { name: "value".to_string(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: crate::token::Span::unknown() },
                    span: crate::token::Span::unknown(),
                }];
                let init_fn = Rc::new(FnValue {
                    native: Default::default(),
                    capture_plan: Default::default(),
                    closure: None,
                    globals: self.cur_globals,
                    owner_class: None,
                    name: "__init__".to_string(),
                    params: vec![
                        crate::ast::Param {
                            name: "self".to_string(),
                            mutable: true,
                            type_ann: None,
                            default: None,
                            variadic: false,
                        },
                        crate::ast::Param {
                            name: "value".to_string(),
                            mutable: false,
                            type_ann: Some(type_name.clone()),
                            default: None,
                            variadic: false,
                        },
                    ],
                    body: std::rc::Rc::from(init_body),
                    captured_env: HashMap::new(),
                return_type: None,
                vm_chunk: None,
                bound: None,
                qualname: None,
                    group: None,
                });
                let mut methods: NameMap<_> = Default::default();
                methods.insert("__init__".to_string(), vec![init_fn]);
                let new_cls = Rc::new(crate::interpreter::ClassValue {
                    methods,
                    field_mutability: NameMap::from_iter([("value".to_string(), true)]),
                    field_index: NameMap::from_iter([("value".to_string(), 0usize)]),
                    field_count: 1,
                    field_mutability_vec: vec![true],
                    new_type_base: Some(type_name.clone()),
                    ..crate::interpreter::ClassValue::synthetic(name.to_string(), crate::interpreter::value::ClassPtr::new_user(name))
                });
                self.declare_var(name.to_string(), Var::new(Value::Class(crate::interpreter::PtRef::new(new_cls)), false));
            }
            _ => {
                return Err(format!(
                    "TypeError: cannot create new_type from '{original}' — only classes and primitive types are supported"
                ));
            }
        }
        Ok(ExecResult::Normal)
    }

    /// `enum` 定義を実行して列挙型クラスと各バリアントをスコープに登録する。
    pub(crate) fn exec_enum_def(
        &mut self,
        name: &str,
        variants: &[(String, Option<Expr>)],
    ) -> Result<ExecResult, String> {
        let mut values = Vec::with_capacity(variants.len());
        for (variant, value) in variants {
            values.push((variant.as_str(), value.as_ref().map(|e| self.eval_definition_expr(e)).transpose()?));
        }
        let enum_cls = self.build_enum_classes(name, values)?;
        self.declare_var(name.to_string(), Var::new(Value::Class(crate::interpreter::PtRef::new(enum_cls)), false));
        Ok(ExecResult::Normal)
    }

    /// 関数の中の `enum` 用（VM の `Op::EnumDef`〔#68〕・生成コードの `FORM_ENUM`）。`Name` クラスを**値として返す**
    /// （呼び出し側がフレームの slot へ入れる）。名前での宣言はしない。`variants` は（メンバーの名前・評価した明示の値）。
    pub(crate) fn vm_enum_def(
        &mut self,
        name: &str,
        variants: Vec<(&str, Option<Value>)>,
    ) -> Result<Value, String> {
        Ok(Value::Class(crate::interpreter::PtRef::new(self.build_enum_classes(name, variants)?)))
    }

    /// `enum` 定義から、メンバーのクラスと `Name` クラスの 2 つを組み立てて `Name` クラスを返す（#68）。
    ///
    /// - メンバーのクラス … 名前は **enum と同じ `Name`**、`value` フィールドを 1 つ持つ。
    ///   `ClassValue::enum_of` が `Some(Name)`。各メンバー（`Name.X`）はこのクラスのインスタンス。
    /// - `Name` クラス … メンバーを `const` クラス変数として持つ（`Name.X` で引く）。
    ///
    /// ⚠⚠ **メンバーのクラス名は enum の名前**（`implementation_plans/enum_member_type_plan.md` 1-2）。
    ///   以前は `enum_item_Name` という別の名前で、`x is Name` / `case Name:` / `mustbe Name` /
    ///   `Name` 型のフィールドがメンバーを受けなかった（`Name` 型の値が実行時に存在しなかった）。
    ///   メンバーのクラスは**名前で宣言しない**（`enum_item_Name` は廃止した名前）。
    ///
    /// **スコープへの登録はしない**。呼び出し元が記憶域を決める:
    /// - ツリーウォーク（`exec_enum_def`）は `Name` を `declare_var` する（最上位・モジュール本体）。
    /// - VM（`Op::EnumDef`）は `Name` を**フレームの slot** へ入れる（関数内の `enum`）。
    ///   リゾルバの `collect_base_decls` が `Name` に base slot を採番するので、
    ///   読みは `LoadLocal` になる＝ slot に入れないと**別の変数を読む**。
    ///
    /// ⚠ **組み立てと登録を分けたのは #68 の実バグのため**。分ける前は「組み立て」と「`declare_var`」が
    /// 一体だったので、VM から呼ぶと `Name` が slot ではなく**呼び出し元のスコープ**へ
    /// 入ってしまい、載せようが無かった（＝ `compile_stmt` が bail し `VmForceError`）。
    fn build_enum_classes(
        &mut self,
        name: &str,
        variants: Vec<(&str, Option<Value>)>,
    ) -> Result<Rc<crate::interpreter::ClassValue>, String> {
        // メンバーのクラス（`value: int` を持つだけ）。`is tags.Name` のためにモジュール名も付ける。
        let module_name = self.global_module_names.get(self.cur_globals as usize).cloned().flatten();
        let init_body = vec![Stmt::AttrAssign {
            target: Expr::Attr {
                object: Box::new(Expr::Ident { name: "self".to_string(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: crate::token::Span::unknown() }),
                attr: "value".to_string(),
                span: crate::token::Span::unknown(),
                attr_span: crate::token::Span::unknown(),
                cache: Default::default(),
                node_id: 0, // #16: 合成/変換コード（注釈対象外）
            },
            value: Expr::Ident { name: "value".to_string(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: crate::token::Span::unknown() },
            span: crate::token::Span::unknown(),
        }];
        let init_fn = Rc::new(FnValue {
            native: Default::default(),
            capture_plan: Default::default(),
            closure: None,
            globals: self.cur_globals,
            owner_class: None,
            name: "__init__".to_string(),
            params: vec![
                crate::ast::Param {
                    name: "self".to_string(),
                    mutable: true,
                    type_ann: None,
                    default: None,
                    variadic: false,
                },
                crate::ast::Param {
                    name: "value".to_string(),
                    mutable: false,
                    type_ann: Some("int".to_string()),
                    default: None,
                    variadic: false,
                },
            ],
            body: std::rc::Rc::from(init_body),
            captured_env: HashMap::new(),
        return_type: None,
        vm_chunk: None,
        bound: None,
        qualname: None,
            group: None,
        });
        let mut item_methods: NameMap<_> = Default::default();
        item_methods.insert("__init__".to_string(), vec![init_fn]);
        let item_cls_desc = crate::interpreter::value::ClassPtr::new_user(name);
        // ⚠⚠ **`value` は不変**。メンバーは値なので中身を書き換えられない（`Color.BLUE.value = 5` は
        //    `TypeError`）。以前は可変で、**共有のメンバーそのものが書き換わっていた**。
        //    `__init__` の中の最初の代入（`self.value = value`）は `let` フィールドと同じく通る。
        let item_cls = Rc::new(crate::interpreter::ClassValue {
            methods: item_methods,
            field_mutability: NameMap::from_iter([("value".to_string(), false)]),
            field_index: NameMap::from_iter([("value".to_string(), 0usize)]),
            field_count: 1,
            field_mutability_vec: vec![false],
            module_name: module_name.clone(),
            enum_of: Some(name.to_string()),
            ..crate::interpreter::ClassValue::synthetic(name.to_string(), item_cls_desc)
        });
        // ⚠ ここで `declare_var` はしない（#68）。記憶域は呼び出し元が決める。

        // 各バリアントの値を計算し、enum クラスの const クラス変数として登録する
        let mut class_vars: crate::interpreter::NameIndexMap<Value> = Default::default();
        let mut next_value: i64 = 0;
        for (variant_name, value) in variants {
            let int_val = match value {
                None => next_value,
                Some(Value::Int(n)) => n,
                Some(other) => {
                    return Err(format!(
                        "TypeError: enum variant '{}' value must be int, got '{}'",
                        variant_name,
                        self.type_name(&other)
                    ))
                }
            };
            next_value = int_val + 1;
            let inst =
                self.instantiate_evaled(item_cls.clone(), vec![(None, Value::Int(int_val), true)])?;
            class_vars.insert(variant_name.to_string(), inst);
        }

        Ok(Rc::new(crate::interpreter::ClassValue {
            class_vars,
            module_name,
            ..crate::interpreter::ClassValue::synthetic(name.to_string(), crate::interpreter::value::ClassPtr::new_user(name))
        }))
    }

    /// クラスのメソッドの `__qualname__`（`C.m`・python_builtins_plan.md のタスク 1-14）。
    ///
    /// 具体化したクラス（`Box[int]`）はテンプレートの名前（`Box.get`）。
    fn method_qualname(&self, class_name: &str, method: &str) -> Rc<str> {
        Rc::from(format!("{}.{method}", crate::template_subst::display_name(class_name)))
    }

    /// クラス `name` の基の名前 `bases` から、型記述子の先祖の配列（[`crate::interpreter::value::ancestor_entry`] の形・3-20 の ⅳ・D-22）を作る。
    ///
    /// 載せるのは `ClassValue::is_a` が名前で認めるものと同じ: 基に書いた名前（今の大域で引いたクラス・trait・protocol）、基に
    /// `Error` / `Exception` があれば `Exception` と `BaseException`（利用者の例外）、`object`。基のクラスの先祖はたどらない（`is_a` と同じ）。
    /// ⚠ テンプレートの具体化の名前（`Holder[int]`）は載せない: `except` には名前 1 つしか書けず、照らす相手にならない。
    fn class_ancestors(&self, name: &str, bases: &[String]) -> Result<Vec<u64>, String> {
        use crate::interpreter::value::{ancestor_entry, builtin_desc_index, ANCESTOR_BUILTIN};
        let builtin = |n: &str| builtin_desc_index(n).map(|i| ((i as u64) << 1) | ANCESTOR_BUILTIN);
        let mut out: Vec<u64> = Vec::new();
        for b in bases.iter().filter(|b| !b.contains('[')) {
            let e = match self.get_val(b) {
                Some(Value::Class(c)) => ancestor_entry(c.desc),
                Some(Value::Trait(t) | Value::Protocol(t)) => ancestor_entry(t),
                other => {
                    return Err(format!(
                        "TypeError: the base '{b}' of class '{name}' is not a class, trait or protocol (got {})",
                        other.map_or("nothing", |v| self.type_name(&v))
                    ))
                }
            };
            out.push(e);
        }
        if bases.iter().any(|b| b == "Error" || b == "Exception") {
            out.extend(["Exception", "BaseException"].into_iter().filter_map(builtin));
        }
        out.extend(builtin("object"));
        let mut seen = std::collections::HashSet::new();
        out.retain(|e| seen.insert(*e));
        Ok(out)
    }

    /// `class` 定義を実行してクラス値をスコープに登録する。トレイト継承・フィールド・メソッドを処理する。
    pub(crate) fn exec_class_def(
        &mut self,
        name: &str,
        template_params: &[TemplateParam],
        bases: &[String],
        base_args: &[Vec<String>],
        body: &[Stmt],
        decorators: &[Expr],
    ) -> Result<ExecResult, String> {
        reject_unexpanded_member_decorators("class", name, body)?;

        if !template_params.is_empty() {
            let tmpl = Rc::new(TemplateClassValue {
                name: name.to_string(),
                template_params: template_params.to_vec(),
                module_name: self.global_module_names.get(self.cur_globals as usize).cloned().flatten(),
            });
            self.declare_var(
                name.to_string(),
                Var::new(Value::TemplateClass(crate::interpreter::PtRef::new(tmpl)), false),
            );
            return Ok(ExecResult::Normal);
        }

        let mut methods: NameMap<Vec<Rc<FnValue>>> = Default::default();
        let mut gen_methods: NameMap<Rc<GeneratorFnValue>> = Default::default();
        let mut field_defaults = Vec::new();
        let mut class_vars: crate::interpreter::NameIndexMap<Value> = Default::default();
        let mut field_mutability: NameMap<bool> = Default::default();
        let mut own_field_order: Vec<(String, bool, String)> = Vec::new();
        let mut own_field_types: Vec<(String, String)> = Vec::new();
        let mut field_access: NameMap<Accessibility> = Default::default();
        let mut method_access: NameMap<Accessibility> = Default::default();
        let mut static_method_names: NameSet = Default::default();
        let mut class_method_names: NameSet = Default::default();
        let mut static_vars: NameMap<Rc<RefCell<Value>>> = Default::default();

        // 継承トレイトのフィールドアクセス可能性を引き継ぐ
        for base in bases {
            if let Some(trait_acc) = self.trait_field_access.get(base) {
                for (fname, acc) in trait_acc {
                    field_access.insert(format!("{}::{}", base, fname), acc.clone());
                }
            }
        }

        // 同じ名前のメソッドを今までに見た数（機械語の本体の記号を決める・full_compile_plan.md 5-6）
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for stmt in body {
            match stmt {
                Stmt::FnDef {
                    name: mname,
                    template_params,
                    params,
                    body: mbody,
                    decorators: mdecs,
                    access: macc,
                    is_static,
                    is_class_method,
                    return_type: mret,
                    ..
                } => {
                    let nth = seen.entry(mname).or_default();
                    let closure = self.native_method_body(name, mname, *nth, false);
                    *nth += 1;
                    let fn_val = Rc::new(FnValue {
                        native: Default::default(),
                        capture_plan: Default::default(),
                        closure,
                        globals: self.cur_globals,
                        owner_class: None,
                        name: mname.clone(),
                        params: params.clone(),
                        body: std::rc::Rc::from(&mbody[..]),
                        captured_env: HashMap::new(),
                        return_type: mret.clone(),
                        // メソッドも値ごとの領域を持つ（上の `exec_fn_def` と同じ理由・6-3）
                        vm_chunk: Some(Default::default()),
                        bound: None,
                        qualname: Some(self.method_qualname(name, mname)),
                        group: None,
                    });
                    // `__cast__[TypeName]` メソッドはキャスト専用のキー名で格納する。
                    // テンプレートパラメータの名前（具体型名）をキーとして使用する。
                    let storage_name = if mname == "__cast__" && !template_params.is_empty() {
                        crate::interpreter::functions::note_cast_method();
                        format!("__cast__[{}]", template_params[0].name)
                    } else {
                        mname.clone()
                    };
                    if *is_static {
                        static_method_names.insert(storage_name.clone());
                    }
                    if *is_class_method {
                        class_method_names.insert(storage_name.clone());
                    }
                    if *macc != Accessibility::Public {
                        method_access.insert(storage_name.clone(), macc.clone());
                    }
                    if mdecs.is_empty() {
                        methods.entry(storage_name).or_default().push(fn_val);
                    } else {
                        let mut value = Value::Function(crate::interpreter::PtRef::new(fn_val));
                        for dec_expr in mdecs.iter().rev() {
                            let dec = self.eval_definition_expr(dec_expr)?;
                            value = self.apply_value_call(dec, value, mname)?;
                        }
                        match value {
                            Value::Function(f) => {
                                methods.entry(storage_name).or_default().push(f.rc().clone())
                            }
                            other => return Err(format!(
                                "TypeError: method decorator on '{}' must return a function, got '{}'",
                                mname,
                                self.type_name(&other)
                            )),
                        }
                    }
                }
                Stmt::GenDef {
                    name: mname,
                    params,
                    body: mbody,
                    access: macc,
                    ..
                } => {
                    if *macc != Accessibility::Public {
                        method_access.insert(mname.clone(), macc.clone());
                    }
                    let nth = seen.entry(mname).or_default();
                    let closure = self.native_method_body(name, mname, *nth, true);
                    *nth += 1;
                    gen_methods.insert(
                        mname.clone(),
                        Rc::new(GeneratorFnValue {
                            globals: self.cur_globals,
                            owner_class: None,
                            name: mname.clone(),
                            params: params.clone(),
                            body: mbody.clone(),
                            captured_env: HashMap::new(),
                            qualname: Some(self.method_qualname(name, mname)),
                            group: None,
                            closure,
                        }),
                    );
                }
                Stmt::Field {
                    name: fname,
                    kind: FieldKind::Const,
                    type_ann,
                    default: Some(init),
                    access: facc,
                    ..
                } => {
                    if *facc != Accessibility::Public {
                        field_access.insert(fname.clone(), facc.clone());
                    }
                    let val = self.eval_definition_expr(init)?;
                    // 案 B（0-B2 と同じ規則）: `float` 注釈なら昇格する。
                    // ⚠ `const` はクラス変数なので `store_field` の raw レイアウト昇格を
                    //   通らない。ここで揃えないと `const F: float = 3` が `3` を返す（実測）。
                    let val = crate::interpreter::exec::vars::coerce_binding(Some(type_ann), val);
                    class_vars.insert(fname.clone(), val);
                }
                Stmt::Field {
                    name: fname,
                    kind: FieldKind::StaticMut,
                    type_ann,
                    default,
                    access: facc,
                    ..
                } => {
                    if *facc != Accessibility::Public {
                        field_access.insert(fname.clone(), facc.clone());
                    }
                    let val = if let Some(init) = default {
                        // `const` と同じ理由で昇格を揃える（`static_cells` も raw レイアウト外）。
                        let v = self.eval_definition_expr(init)?;
                        crate::interpreter::exec::vars::coerce_binding(Some(type_ann), v)
                    } else {
                        Value::None
                    };
                    let cell = Rc::new(RefCell::new(val));
                    // 終わるときに中身を捨てる（自分のインスタンスを持つと輪になる・open_bugs.md #53 ①）
                    crate::interpreter::value::register_class_static_cell(&cell);
                    static_vars.insert(fname.clone(), cell);
                }
                Stmt::Field {
                    name: fname,
                    kind,
                    type_ann,
                    default,
                    access: facc,
                    ..
                } => {
                    if *facc != Accessibility::Public {
                        field_access.insert(fname.clone(), facc.clone());
                    }
                    let mutable = *kind == FieldKind::Mut;
                    own_field_order.push((fname.clone(), mutable, type_ann.clone()));
                    own_field_types.push((fname.clone(), type_ann.clone()));
                    field_mutability.insert(fname.clone(), mutable);
                    if let Some(init) = default {
                        let val = self.eval_definition_expr(init)?;
                        field_defaults.push((fname.clone(), val, mutable));
                    }
                }
                _ => {}
            }
        }

        let (field_index, field_mutability_vec, field_tags, field_checks, field_count) =
            self.build_field_index(&own_field_order, bases);
        // 基底の trait の `const` / `static mut`（open_bugs.md #32）
        self.inherit_trait_vars(bases, base_args, &mut class_vars, &mut static_vars);
        // 名前で書く経路が引く表に、trait のフィールドも入れる（修飾した名前と、曖昧でない無修飾の名前）。スロットの表から作るので
        // IC・生成コードの経路と同じ可変性になる。以前は自分のフィールドだけで、無い名前を可変とみなす側に倒れ、trait の `let` の
        // フィールドが何度でも書けた（open_bugs.md #4）。
        // 組み込みの `Error` のフィールド（`message` …）も同じ（`let`・open_bugs.md #31）。
        for (fname, &idx) in &field_index {
            if !field_mutability.contains_key(fname) {
                field_mutability.insert(fname.clone(), field_mutability_vec[idx]);
            }
        }

        // raw ブロックレイアウト（.claude/skills/c-abi-interop/SKILL.md P1）:
        // trait 継承なし・全フィールドがプリミティブ（int/float/C ABI 型）・24 フィールド以下の
        // クラスはフィールドを InstanceData.raw の C ABI レイアウト領域に格納する。
        // ⚠ 判定は `RawLayout::for_class` の 1 つ（コンパイル済みコードの静的なレイアウトと同じ関数・copy_alloc_speed_plan.md 8-2）。
        let raw_layout =
            crate::interpreter::value::RawLayout::for_class(bases.is_empty(), &own_field_types, field_count).map(Rc::new);
        // スロットのレイアウト（raw レイアウトを持たないクラスだけ・object_memory_plan.md 2-6 の ⅲ）。ポインタのスロットにするのは、宣言の型が Arrow の
        // 利用者のクラス（例外・組み込みのクラスでない）のフィールドだけ（ほかのクラス名のスロットは Python のオブジェクトなどが入りうる）
        let slot_descs: Rc<[crate::interpreter::value::SlotDesc]> = if raw_layout.is_some() {
            Rc::from(Vec::new())
        } else {
            crate::interpreter::value::SlotDesc::for_fields(&field_tags, &field_checks, |n| {
                matches!(self.get_val(n), Some(Value::Class(c)) if !c.desc.is_builtin() && !c.is_exception)
            })
        };

        // `__copy__` を持つクラスなら、コンパイル済みコードが値を見ずに複製を省くのをやめる（7-7）
        crate::interpreter::value::note_class_copy_hook(methods.contains_key("__copy__"));
        let mut class_value = crate::interpreter::ClassValue {
            // モジュールで定義したクラスはモジュールの名前を持つ（`tags.Tag` の判定・10-8）。
            // ⚠ 関数の中の定義でも、関数は定義したモジュールの大域で走る（`switch_globals`）ので正しく引ける。
            module_name: self.global_module_names.get(self.cur_globals as usize).cloned().flatten(),
            // 単相化したクラスは具体化の名前も持つ（`x is Stack[int]` の判定・10-10）。
            // ⚠ 綴りはパーサの正規形（空白なし・`Pair[str,int]`）に揃える。展開器の束縛名は
            //   `Pair[str, int]`（`template_subst::instance_name`）で、そのままだと一致しない（実測）。
            instance_name: name
                .ends_with(']')
                .then(|| name.chars().filter(|c| !c.is_whitespace()).collect()),
            bases: bases.to_vec(),
            methods,
            gen_methods,
            field_defaults,
            class_vars,
            field_mutability,
            field_index,
            field_count,
            field_mutability_vec,
            field_tags,
            field_checks,
            field_access,
            method_access,
            static_method_names,
            class_method_names,
            static_vars,
            raw_layout,
            slot_descs,
            // ⚠⚠ 単相化したクラス（`Box[int]`）の値の名前はテンプレートの名前（タスク 2-8）。
            //   以前の実行時の具体化（削除済み）と同じにする —— `<Box object>` の表示・
            //   型引数を省いた `Box` 注釈との照合（`mut bare: Box = Box[str](..)`）が変わらないように。
            //   束縛名は `Box[int]` のまま（`declare_var` は `name` を使う）。
            ..crate::interpreter::ClassValue::synthetic(
                crate::template_subst::display_name(name).to_string(),
                crate::interpreter::value::ClassPtr::placeholder(),
            )
        };
        // 型記述子はレイアウトを埋め終えたクラスから作る（インスタンスのレイアウトを持つ・object_memory_plan.md 3-19 の ⅰ）。`.arc` のモジュールでは、
        // DLL が出したレイアウトの同じ型記述子を使う（生成コードが型記述子のポインタでこのクラスを指せる・3-19 の ⅲ）
        // 型記述子は先祖の配列（基の trait・組み込みの例外の階層・`object`）も持つ（`except E` を型記述子で照らす・3-20 の ⅳ）
        let ancestors = self.class_ancestors(name, bases)?;
        let dll_desc = crate::interpreter::value::module_desc_for(self.cur_globals, name, &class_value, &ancestors);
        class_value.desc =
            dll_desc.unwrap_or_else(|| crate::interpreter::value::ClassPtr::new_class(name, &class_value, &ancestors));
        let cls = Rc::new(class_value);
        // このスレッドの表にクラスを入れておく（タスクのスレッドは、送られてきた大域のクラスを始めに入れる・`register_task_classes`）:
        // - 生成コードは DLL の型記述子だけでインスタンスを作る（プレフィックスのクラスは空・3-19 の ⅳ）
        // - 非同期タスクが返したインスタンスを、型記述子でこのクラスに付け替える（`async_mgr::rehome_result`・open_bugs.md #79）
        // ⚠ 表はクラスを生かすが、クラスはもともとプロセスの終わりまで放さない（D-12）
        crate::interpreter::value::hold_thread_class(&cls);
        let mut value = Value::Class(crate::interpreter::PtRef::new(cls));
        for dec_expr in decorators.iter().rev() {
            let dec = self.eval_definition_expr(dec_expr)?;
            value = self.apply_value_call(dec, value, name)?;
        }
        // 単相化したクラスは、このスコープのテンプレートの具体化として登録する（タスク 2-15）。
        if name.ends_with(']') {
            self.register_mono_instance(name, &value);
        }
        self.declare_var(name.to_string(), Var::new(value, false));
        Ok(ExecResult::Normal)
    }

    // ---------------------------------------------------------------------------
    // Exception handling
    // ---------------------------------------------------------------------------

}

/// クラス／トレイト／プロトコル本体に残った `!装飾子` を明示エラーにする（タスク 1-4）。
///
/// ⚠⚠ **本体の文は `exec` を通らない**（フィールド・メソッドとして読み取られるだけ）ので、
/// [`Stmt::MetaDecorated`] を放っておくと**黙って無視される**。「装飾子を書いたのに何も
/// 起きない」は最悪の失敗形なので、展開器（Phase 2）が消すまではここで止める。
fn reject_unexpanded_member_decorators(
    kind: &str,
    name: &str,
    body: &[Stmt],
) -> Result<(), String> {
    for st in body {
        if let Stmt::MetaDecorated { decorators, .. } = st {
            let what = match decorators.first() {
                Some(Expr::Ident { name: d, .. }) => format!("`!{d}`"),
                Some(_) => "this decorator".to_string(),
                None => "a decorator".to_string(),
            };
            return Err(format!(
                "MetaError: {what} on a member of {kind} '{name}' was not expanded \
                 (the compile-time expander does not run in the REPL or the debugger, and a module that uses metafunctions must be imported at the top level)"
            ));
        }
    }
    Ok(())
}
