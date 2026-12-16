// eval/attrs.rs — 属性アクセス・代入: メンバーアクセス可能性の検査、get_attr_val / set_attr_val / attr_assign。

use {
    crate::ast::{Accessibility, Expr},
    crate::interpreter::{
        Interpreter, Value,
    },
};

impl Interpreter {
    /// メンバー（フィールド or メソッド）のアクセス可能性を検査する。
    ///
    /// `class` の `field_access` / `method_access` マップで `member_key` を検索し、
    /// アクセス制御に違反する場合は `Err(AccessError: ...)` を返す。
    ///
    /// - `Public`    : 常に OK。
    /// - `Private`   : 今の文脈（`class_context`）の `name == class.name` のときのみ OK。
    /// - `Protected` : 今の文脈が同じクラス、またはそのクラスを基底に持つとき OK。
    /// ⚠ 実行時に見るのは `getattr` / `hasattr` / `setattr` の間だけ（[`Self::check_access_level`]）。
    pub(crate) fn check_member_access(
        &self,
        class: &crate::interpreter::ClassValue,
        member_key: &str,
        display_name: &str,
    ) -> Result<(), String> {
        let access = class
            .field_access
            .get(member_key)
            .or_else(|| class.method_access.get(member_key))
            .cloned()
            .unwrap_or(Accessibility::Public);
        self.check_access_level(class, Self::access_level(&access), display_name)
    }

    /// フィールド `attr`（スロット `idx`）のアクセス可能性を引くキー。trait 由来のフィールドは修飾名（`Trait::f`）。
    /// ⚠ 修飾名のキーを付けるのは `build_field_index` が基底の分だけなので、基底（trait）の無いクラスでは `format!` と全フィールドの
    ///   走査を省く（2-4・調査では IC が外れた読み出し 1 回の 35〜42% がここだった）。
    /// ⚠ 読み出しと代入の両方がこれで引く（以前は代入が素の名前で引き、trait の `protected:` のフィールドへの `setattr` を
    ///   止めなかった・open_bugs.md の #48）。
    fn field_access_key<'a>(cls: &'a crate::interpreter::ClassValue, attr: &'a str, idx: usize) -> &'a str {
        if cls.bases.is_empty() {
            return attr;
        }
        let suffix = format!("::{attr}");
        cls.field_index
            .iter()
            .find(|(k, &i)| k.ends_with(suffix.as_str()) && i == idx)
            .map(|(k, _)| k.as_str())
            .unwrap_or(attr)
    }

    /// `Accessibility` を IC 用のレベル定数（0=Public / 1=Private / 2=Protected）へ変換する。
    #[inline]
    pub(crate) fn access_level(access: &Accessibility) -> u8 {
        match access {
            Accessibility::Public => crate::ast::AttrCache::PUBLIC,
            Accessibility::Private => 1,
            Accessibility::Protected => 2,
        }
    }

    /// 名前空間のメンバーを読む（フェーズ10 10-11）。モジュールの `mut` 変数は、写しではなく
    /// **モジュールの大域の今の値**を返す（`NamespaceData::live` の doc）。
    pub(crate) fn namespace_member(
        &self,
        ns: &crate::interpreter::value::NamespaceData,
        name: &str,
    ) -> Option<Value> {
        if let Some(crate::interpreter::value::NsLive::Python(module)) = &ns.live {
            // `import[py]` のモジュール: 今の属性を読んで Arrow の値にする（`NsLive::Python`）。⚠ 読めない名前は
            // `None`（呼び出し側が `AttributeError` にする）。Python が投げた例外（`__getattr__` の中など）も同じ
            return crate::interpreter::py_interop::py_getattr(module, name)
                .ok()
                .or_else(|| self.submodules.get(&ns.name).and_then(|m| m.get(name)).cloned());
        }
        if let Some(crate::interpreter::value::NsLive::Globals(globals, names)) = &ns.live {
            if names.contains(name) {
                // ⚠ 今の大域は `scopes[0]` にある（置き場のその添字は空の置き物・`switch_globals`）。
                let scope = if *globals == self.cur_globals {
                    self.scopes.first()
                } else {
                    self.global_scopes.get(*globals as usize)
                };
                if let Some(v) = scope.and_then(|s| s.get(name)) {
                    return Some(v.get_value());
                }
            }
        }
        ns.members
            .get(name)
            .cloned()
            // サブモジュール（`import a.b` の後の `a.b`・CPython と同じ・`attach_submodule`）。
            .or_else(|| self.submodules.get(&ns.name).and_then(|m| m.get(name)).cloned())
    }

    /// アクセスレベル（`access_level` で得た u8）だけを使ってアクセス可否を判定する。
    /// R3 インラインキャッシュのヒット経路が `field_access` の辞書引きを飛ばして直接呼ぶ。
    ///
    /// ⚠⚠ 実行時に見るのは、名前が文字列の読み書き（`getattr` / `hasattr` / `setattr`・`access_dynamic`）の間だけ。ほかの
    ///   `obj.x` / `obj.m(..)` は型検査が `private` / `protected` を確かめた（`PrivateAccessError` / `ProtectedAccessError`）ので
    ///   見ない（利用者の決定 2026-11-29・call_speed_plan.md 5-5。原則 1 の例外・language-dev-principles）。
    /// ⚠ debug ビルドでも確かめない。実行時の文脈は字句の規則より粗い（静的メソッドを関数の値として呼ぶとクラスの文脈が
    ///   無い）ので、型検査が正しく通した形でも外れる（以前の実行時の検査はそれを `AccessError` にしていた）。
    pub(crate) fn check_access_level(
        &self,
        class: &crate::interpreter::ClassValue,
        access: u8,
        display_name: &str,
    ) -> Result<(), String> {
        if access == crate::ast::AttrCache::PUBLIC {
            return Ok(());
        }
        if !self.access_dynamic {
            return Ok(());
        }
        self.access_allowed(class, access, display_name)
    }

    /// 今の文脈（[`Self::class_context`]）から `class` の `access` のメンバーに触れられるか（[`Self::check_access_level`] の中身）。
    fn access_allowed(
        &self,
        class: &crate::interpreter::ClassValue,
        access: u8,
        display_name: &str,
    ) -> Result<(), String> {
        let current = self.class_context();
        match access {
            crate::ast::AttrCache::PUBLIC => Ok(()),
            1 => {
                // Private
                if let Some(cur) = &current {
                    if cur.name == class.name {
                        return Ok(());
                    }
                }
                Err(format!(
                    "AccessError: '{}' is private and cannot be accessed outside '{}'",
                    display_name, class.name
                ))
            }
            _ => {
                // Protected (2)
                if let Some(cur) = &current {
                    if cur.name == class.name {
                        return Ok(());
                    }
                    // subclass: the context has class.name in its bases
                    if cur.bases.contains(&class.name) {
                        return Ok(());
                    }
                }
                Err(format!(
                    "AccessError: '{}' is protected and cannot be accessed outside '{}' or its subclasses",
                    display_name, class.name
                ))
            }
        }
    }

    // ── ディスクリプタのプロトコル（python_builtins_plan.md のタスク 1-12）────────────────────────
    //
    // CPython の `object.__getattribute__` / `object.__setattr__` と同じ順:
    //   読み: ① クラス側の**データディスクリプタ**（`__get__` と `__set__` / `__delete__` を持つ）→ `__get__`
    //         ② インスタンスのフィールド ③ クラス側の非データディスクリプタ（`__get__` だけ）→ `__get__`
    //         ④ クラス側の値そのもの ⑤ メソッド（束縛メソッド）
    //   代入: クラス側のデータディスクリプタ → `__set__`。それ以外は従来どおり（フィールド・`static mut`）
    //   クラスから読む（`C.x`）: ディスクリプタなら `__get__(None, C)`（property は自分自身を返す）
    // 「クラス側の値」は `static mut`（Python のクラス属性）とクラス定数。`static mut` は Python のサブクラスへ
    // 共有セルごと引き継がれるので、基底クラスの property もサブクラスのインスタンスから当たる。
    // ⚠ メソッド呼び出し（`obj.x(..)`）はメソッドの無い名前を属性として読んで呼ぶ（タスク 1-11）ので、ここを通る。
    // ⚠ VM の `GetAttr` のキャッシュはフィールドにしか張られないので、ディスクリプタの読みは毎回ここへ来る。

    /// クラス側の値（`static mut` / クラス定数）。
    fn class_level_value(cls: &crate::interpreter::ClassValue, attr: &str) -> Option<Value> {
        if let Some(cell) = cls.static_vars.get(attr) {
            return Some(cell.borrow().clone());
        }
        cls.class_vars.get(attr).cloned()
    }

    /// 値がディスクリプタなら `Some(データディスクリプタか)`。`__get__` を持つインスタンスがディスクリプタ、
    /// さらに `__set__` か `__delete__` を持てばデータディスクリプタ（CPython の `PyDescr_IsData`）。
    pub(crate) fn descriptor_kind(v: &Value) -> Option<bool> {
        let Value::Instance(i) = v else { return None };
        let inst = i.borrow();
        let methods = &inst.class().methods;
        methods
            .contains_key("__get__")
            .then(|| methods.contains_key("__set__") || methods.contains_key("__delete__"))
    }

    /// `desc.__get__(instance, owner)`（クラスから読んだときの `instance` は `None`）。
    /// ⚠ 引数は写さずに渡す（`let` の仮引数でも受け手の書き換えが元へ届くように。`obj.m()` の `self` と同じ）。
    fn descriptor_get(&mut self, desc: Value, instance: Value, owner: Value) -> Result<Value, String> {
        self.eval_method_call_full(desc, "__get__", vec![(None, instance, false), (None, owner, false)], None)
    }

    /// `desc.__set__(instance, value)`。データディスクリプタが `__set__` を持たない（`__delete__` だけ）なら
    /// CPython と同じ `AttributeError: __set__`。
    fn descriptor_set(&mut self, desc: Value, instance: Value, value: Value) -> Result<(), String> {
        let has_set =
            matches!(&desc, Value::Instance(d) if d.borrow().class().methods.contains_key("__set__"));
        if !has_set {
            return Err("AttributeError: __set__".to_string());
        }
        self.eval_method_call_full(desc, "__set__", vec![(None, instance, false), (None, value, false)], None)
            .map(|_| ())
    }

    /// 関数の値の `__name__` / `__qualname__` / `__doc__`（python_builtins_plan.md のタスク 1-14）。
    ///
    /// - `__name__` は定義の名前
    /// - `__qualname__` は `FnValue::qualname`（メソッドは `C.m`、関数の中の関数は `outer.<locals>.inner`）。
    ///   無ければ `__name__`（最上位の関数）
    /// - `__doc__` は本体の先頭の文字列の文（docstring）。無ければ `None`
    /// - 束縛メソッドは呼び先のもの。組み込みの値のメソッド（`xs.append`）は `append` / `list.append` / `None`
    ///   （CPython と同じ）。多重定義は最初の定義のもの
    fn function_attr(&self, f: &Value, attr: &str) -> Value {
        use crate::interpreter::value::BoundTarget;
        let (name, qualname, body): (&str, Option<&str>, &[crate::ast::Stmt]) = match f {
            Value::Function(fv) => match fv.bound.as_deref() {
                Some(b) => match &b.target {
                    BoundTarget::Methods(ms) => {
                        return self.function_attr(&Value::Function(crate::interpreter::PtRef::new(ms[0].clone())), attr)
                    }
                    BoundTarget::Gen(g) => return self.function_attr(&Value::GeneratorFn(crate::interpreter::PtRef::new(g.clone())), attr),
                    BoundTarget::Builtin(n) => {
                        return match attr {
                            "__name__" => Value::str(n.as_str()),
                            "__qualname__" => Value::str(format!("{}.{n}", self.type_name(&b.receiver))),
                            _ => Value::None,
                        };
                    }
                },
                None => {
                    (fv.name.as_str(), fv.qualname.as_deref(), &fv.body)
                }
            },
            Value::OverloadedFn(fns) => return self.function_attr(&Value::Function(crate::interpreter::PtRef::new(fns[0].clone())), attr),
            Value::GeneratorFn(g) => (g.name.as_str(), g.qualname.as_deref(), &g.body),
            Value::NativeFunction(r) => (r.fn_name.as_str(), None, &[]),
            Value::TemplateFn(t) => (t.name.as_str(), None, &[]),
            Value::TemplateGenFn(t) => (t.name.as_str(), None, &[]),
            _ => return Value::None,
        };
        match attr {
            "__name__" => Value::str(name),
            "__qualname__" => Value::str(qualname.unwrap_or(name)),
            // パーサの docstring の取り出し（エディタの hover 用）と同じ形。
            _ => match body.first() {
                Some(crate::ast::Stmt::Expr(crate::ast::Expr::Str(s), ..)) => Value::Str(s.clone()),
                _ => Value::None,
            },
        }
    }

    /// Resolve an attribute on any `Value`.
    /// Used by both `eval_attr` (from AST) and native callbacks (`ar_get_attr`).
    ///
    /// `cache` が `Some` かつインスタンスの own/unqualified フィールドに解決できた場合、
    /// `(クラスの鍵, slot, アクセスレベル)` を焼き込む（R3・以後は `eval_attr` の高速経路が使う）。
    ///
    pub(crate) fn get_attr_val(
        &mut self,
        obj: Value,
        attr: &str,
        cache: Option<&crate::ast::AttrCache>,
    ) -> Result<Value, String> {
        // タスクへ送った、スレッドに縛られる値の複製（7-19。`mng.results` が空のリストを黙って返していた）
        crate::interpreter::async_mgr::ensure_attached(&obj)?;
        match &obj {
            Value::Instance(inst_rc) => {
                let inst = inst_rc.borrow();
                let cls = inst.class().clone();
                // ① クラス側のデータディスクリプタ（property など）はフィールドより先（タスク 1-12）。
                if let Some(desc) = Self::class_level_value(&cls, attr) {
                    if Self::descriptor_kind(&desc) == Some(true) {
                        drop(inst);
                        self.check_member_access(&cls, attr, attr)?;
                        return self.descriptor_get(desc, obj.clone(), Value::Class(crate::interpreter::PtRef::new(cls)));
                    }
                }
                if let Some(&idx) = cls.field_index.get(attr) {
                    if let Some(v) = inst.field_value(idx) {
                        // アクセスキーの決定: trait 由来フィールドは修飾名で検索する（`field_access_key`）。
                        let access_key = Self::field_access_key(&cls, attr, idx);
                        // アクセスレベルを確定して IC に焼く（R3）。
                        let level = {
                            let acc = cls.field_access.get(access_key)
                                .or_else(|| cls.method_access.get(access_key))
                                .cloned()
                                .unwrap_or(Accessibility::Public);
                            Self::access_level(&acc)
                        };
                        if let Some(c) = cache {
                            c.fill(cls.desc.ic_key(), idx, level);
                        }
                        drop(inst);
                        self.check_access_level(&cls, level, attr)?;
                        return Ok(v);
                    }
                }
                // 無修飾の名前で trait 由来のフィールドを探す（基底の無いクラスには無い・上と同じ理由）
                if !cls.bases.is_empty() {
                    let suffix = format!("::{attr}");
                    let mut trait_matches = cls.field_index.iter()
                        .filter(|(k, _)| k.ends_with(suffix.as_str()));
                    if let Some((full_key, &idx)) = trait_matches.next() {
                        if trait_matches.next().is_some() {
                            // 2 つの trait が同名のフィールドを持つ（別々の欄・open_bugs.md #43）。型検査が `AmbiguousTraitField` で
                            // 止めるが、型の分からない受け手（`Any`）からの読みはここに来る
                            return Err(format!(
                                "AttributeError: unqualified access to field '{attr}' on '{}' is \
                                 ambiguous (inherited from multiple traits); \
                                 use explicit trait access e.g. `obj::TraitName.{attr}`",
                                cls.name
                            ));
                        }
                        if let Some(v) = inst.field_value(idx) {
                            let full_key = full_key.clone();
                            drop(inst);
                            self.check_member_access(&cls, &full_key, attr)?;
                            return Ok(v);
                        }
                    }
                }
                if let Some(v) = Self::lookup_class_var(&cls, attr) {
                    drop(inst);
                    self.check_member_access(&cls, attr, attr)?;
                    // ③ 非データディスクリプタ（`__get__` だけ）はフィールドの後（タスク 1-12）。
                    if Self::descriptor_kind(&v).is_some() {
                        return self.descriptor_get(v, obj.clone(), Value::Class(crate::interpreter::PtRef::new(cls)));
                    }
                    return Ok(v);
                }
                if let Some(cell) = cls.static_vars.get(attr).cloned() {
                    drop(inst);
                    self.check_member_access(&cls, attr, attr)?;
                    let v = cell.borrow().clone();
                    if Self::descriptor_kind(&v).is_some() {
                        return self.descriptor_get(v, obj.clone(), Value::Class(crate::interpreter::PtRef::new(cls)));
                    }
                    return Ok(v);
                }
                if cls.methods.contains_key(attr) {
                    if cls.static_method_names.contains(attr) {
                        drop(inst);
                        return Err(format!(
                            "AttributeError: static method '{}' is not accessible on an instance of '{}'; use '{}.{}'",
                            attr, cls.name, cls.name, attr
                        ));
                    }
                    if cls.class_method_names.contains(attr) {
                        drop(inst);
                        return Err(format!(
                            "AttributeError: class method '{}' is not accessible on an instance of '{}'; use '{}.{}'",
                            attr, cls.name, cls.name, attr
                        ));
                    }
                    // 束縛メソッド（タスク 1-8）。以前は束縛しない関数を返し、呼ぶと
                    // `missing argument 'self'` / `function takes 1 argument(s), got 0` だった。
                    // ⚠ アクセス制御は**ここで**見る（呼ぶ時点では見ない・`call_bound_method` の doc）。
                    let overloads = cls.methods.get(attr).unwrap().clone();
                    drop(inst);
                    self.check_member_access(&cls, attr, attr)?;
                    return Ok(Value::Function(crate::interpreter::PtRef::new(crate::interpreter::FnValue::bind(
                        obj.clone(),
                        crate::interpreter::value::BoundTarget::Methods(overloads),
                    ))));
                }
                // `gen` メソッド（タスク 1-10）。呼ぶとジェネレータ（`obj.gen_m(..)` と同じ）。
                if let Some(gen_fn) = cls.gen_methods.get(attr).cloned() {
                    drop(inst);
                    self.check_member_access(&cls, attr, attr)?;
                    return Ok(Value::Function(crate::interpreter::PtRef::new(crate::interpreter::FnValue::bind(
                        obj.clone(),
                        crate::interpreter::value::BoundTarget::Gen(gen_fn),
                    ))));
                }
                Err(format!(
                    "AttributeError: '{}' object has no attribute '{attr}'",
                    cls.name
                ))
            }
            Value::Class(cls) => {
                // `__name__` / `__qualname__` は Python の名前（`type(x).__name__`・python_builtins_plan.md のタスク 2-2）。
                // ⚠ 表示名（素の名前）を返す。モジュールの修飾名（`zoo.Dog`）は `__module__` 側の情報で、ここでは付けない。
                if matches!(attr, "__name__" | "__qualname__") {
                    return Ok(Value::str(cls.name.as_str()));
                }
                // クラスから読むディスクリプタは `__get__(None, C)`（property は自分自身を返す・タスク 1-12）。
                if let Some(v) = Self::lookup_class_var(cls.rc(), attr) {
                    if Self::descriptor_kind(&v).is_some() {
                        return self.descriptor_get(v, Value::None, obj.clone());
                    }
                    return Ok(v);
                }
                if let Some(cell) = cls.static_vars.get(attr) {
                    let v = cell.borrow().clone();
                    if Self::descriptor_kind(&v).is_some() {
                        return self.descriptor_get(v, Value::None, obj.clone());
                    }
                    return Ok(v);
                }
                // C# のスタブのクラスのメソッド（`bridge.Calculator.Sqrt`）を値として読むと、クラスを受け手に束縛した関数。
                // 呼ぶと `bridge.Calculator.Sqrt(..)` と同じ入口（`eval_class_method`）で C# へ届く（open_bugs.md #50 の ①。
                // 以前はスタブの空の本体の関数になり、`s on bridge.Calculator.Sqrt` の `emit` が黙って何もしなかった）。
                if cls.methods.contains_key(attr) && crate::interpreter::cs_values::bridge_path_of(cls.rc()).is_some() {
                    return Ok(Value::Function(crate::interpreter::PtRef::new(crate::interpreter::FnValue::bind(
                        obj.clone(),
                        crate::interpreter::value::BoundTarget::Builtin(attr.to_string()),
                    ))));
                }
                if let Some(overloads) = cls.methods.get(attr) {
                    return Ok(if overloads.len() == 1 {
                        Value::Function(crate::interpreter::PtRef::new(overloads[0].clone()))
                    } else {
                        Value::OverloadedFn(crate::interpreter::PtRef::new(std::rc::Rc::new(crate::interpreter::OverloadSet(overloads.clone()))))
                    });
                }
                // Arrow の `C.name`（クラスの名前）は、同じ名前のメンバーが無いときだけ（タスク 6-1）。
                // ⚠ 以前はメンバーより先に見ていたので、Python のクラス属性 `name`（`@property def name`・
                //   `name = "x"`）がクラスから読めなかった（型検査はメンバーの型を付けていた）。
                if attr == "name" {
                    return Ok(Value::str(cls.name.as_str()));
                }
                Err(format!(
                    "AttributeError: class '{}' has no attribute '{attr}'",
                    cls.name
                ))
            }
            // メタ情報への射影（設計書 §1.5 / タスク 4-0）。
            // ⚠⚠ **射影の一覧はここ 1 箇所**（D12）。増やすときは `meta_projection` を直す。
            Value::Meta(m) => match crate::interpreter::value::Projection::from_name(attr) {
                // ⚠ 種別違いの文面に**どの射影か**を書き込む（タスク 3-9）。
                Some(p) => crate::interpreter::value::project(m, p).map_err(|e| {
                    crate::interpreter::value::name_the_projection(e, &format!(".{attr}"))
                }),
                // ⚠ 未知の射影は**黙って `None` を返さない**。綴り間違いが通ってしまう。
                None => Err(format!(
                    "AttributeError: {} '{}' has no projection '{attr}'",
                    self.type_name(&obj),
                    m.name
                )),
            },
            Value::Namespace(ns) => self.namespace_member(ns, attr).ok_or_else(|| {
                format!(
                    "AttributeError: module '{}' has no attribute '{attr}'",
                    ns.name
                )
            }),
            Value::PyObject(handle) => crate::interpreter::py_interop::py_getattr(handle, attr),
            // 型の値の名前（`int` / `list[int]`・D23・タスク 4-2）。型の値から識別子を組み立てるのに使う
            // （`^` の `.type` は型の値を返すので、文字列としては `.name` で取り出す）。
            Value::Type(t) => match attr {
                // `__name__` / `__qualname__` は Python の名前（`type(3).__name__` は `int`・タスク 2-2）。
                "name" | "__name__" | "__qualname__" => Ok(Value::str(t.as_str())),
                // 組み込み関数の docstring は持たない（型検査が関数の `__doc__` を `Option[str]` とするのに合わせる・タスク 1-14）。
                "__doc__" if crate::interpreter::eval::is_builtin_function_name(t) => Ok(Value::None),
                _ => Err(format!("AttributeError: type '{t}' has no attribute '{attr}'")),
            },
            Value::Slice(s) => match attr {
                "begin" => Ok(s.begin.clone().unwrap_or(Value::None)),
                "end" => Ok(s.end.clone().unwrap_or(Value::None)),
                "step" => Ok(s.step.clone().unwrap_or(Value::None)),
                _ => Err(format!("AttributeError: 'slice' has no attribute '{attr}'")),
            },
            Value::Signal(sig_rc) => {
                // Signal[T] には read-only プロパティのみ。メソッドは eval_method_call が処理する。
                match attr {
                    "handler_count" => Ok(Value::Int(sig_rc.borrow().handlers.len() as i64)),
                    "external_id" => {
                        // 初回アクセス時に発番して external_handler_registry に登録する。
                        // 以後は同じ ID を返す（外部スレッドは ar_event_fire(id, ...) で発火できる）。
                        let existing = sig_rc.borrow().external_id;
                        if let Some(id) = existing {
                            return Ok(Value::Int(id as i64));
                        }
                        let id = self.events.next_external_id;
                        self.events.next_external_id += 1;
                        sig_rc.borrow_mut().external_id = Some(id);
                        self.events.external_handlers.insert(id, sig_rc.clone());
                        Ok(Value::Int(id as i64))
                    }
                    _ => Err(format!(
                        "AttributeError: 'Signal' object has no attribute '{attr}'"
                    )),
                }
            }
            Value::EventLoop(_) => {
                // EventLoop のメソッドは eval_method_call が処理する。属性アクセスのみここ。
                Err(format!(
                    "AttributeError: 'EventLoop' object has no attribute '{attr}' (use EventLoop.run() / EventLoop.post())"
                ))
            }
            Value::AsyncManager(mgr_rc) => {
                let mgr = mgr_rc.borrow();
                match attr {
                    "num_thread" => Ok(Value::UInt(mgr.num_thread as u64)),
                    "raise_immediately" => Ok(Value::Bool(mgr.raise_immediately)),
                    "thread_status" => {
                        let running: Vec<Value> = mgr
                            .progress
                            .iter()
                            .enumerate()
                            .filter(|(_, s)| **s == crate::interpreter::async_mgr::AsyncStatus::Running)
                            .map(|(i, _)| Value::Int(i as i64))
                            .collect();
                        Ok(Value::List(crate::interpreter::ListRef::new(running)))
                    }
                    "progress_status" => {
                        let statuses: Vec<Value> = mgr
                            .progress
                            .iter()
                            .map(|s| Value::AsyncStatusVal(s.clone()))
                            .collect();
                        Ok(Value::List(crate::interpreter::ListRef::new(statuses)))
                    }
                    "results" => Ok(Value::List(crate::interpreter::ListRef::new(mgr.results.clone()))),
                    "error_list" => {
                        let errs: Vec<Value> = mgr
                            .error_list
                            .iter()
                            .map(|e| match e {
                                Some(s) => Value::str(s.as_str()),
                                None => Value::None,
                            })
                            .collect();
                        Ok(Value::List(crate::interpreter::ListRef::new(errs)))
                    }
                    _ => Err(format!(
                        "AttributeError: 'AsyncManager' has no attribute '{attr}'"
                    )),
                }
            }
            Value::CsObject(obj_data) => {
                // 引数を取るインスタンスメソッド（`acc.Accumulate`）を値として読むと、オブジェクトを受け手に束縛した関数
                // （呼ぶと `acc.Accumulate(..)` と同じ入口・open_bugs.md #50 の ①。以前は下のプロパティの読みとして引数なしで
                // 呼んでいた）。⚠ 引数を取らないメンバーはプロパティの getter とスタブで見分けられないので、読むと呼ぶ（従来どおり）。
                let takes_args = obj_data.class.methods.get(attr).is_some_and(|ov| {
                    ov.iter().all(|f| f.params.iter().any(|p| p.name != "self"))
                });
                if takes_args {
                    return Ok(Value::Function(crate::interpreter::PtRef::new(crate::interpreter::FnValue::bind(
                        obj.clone(),
                        crate::interpreter::value::BoundTarget::Builtin(attr.to_string()),
                    ))));
                }
                // C# property getter: dispatch as zero-arg instance method.
                let class_name = obj_data.class_name.clone();
                let handle = obj_data.handle;
                let bp = obj_data.bridge_path.clone();
                let is_proc = obj_data.is_proc;
                let class = obj_data.class.clone();
                let (param_types, ret_type) = crate::interpreter::cs_values::method_types(&class, attr);
                if is_proc {
                    crate::interpreter::cs_proc_runtime::call_instance(
                        &bp, &class_name, handle, attr, &[],
                        ret_type.as_deref(),
                    ).map_err(|e| crate::interpreter::cs_values::tag_error(
                        &format!("CsProc: property '{attr}' on '{class_name}'"), e))
                } else {
                    match crate::interpreter::cs_dll_runtime::get_bridge(&bp) {
                        Some(bridge) => crate::interpreter::cs_dll_runtime::call_instance(
                            &bridge, &class_name, handle, attr, &[],
                            &param_types, ret_type.as_deref(),
                        ).map_err(|e| crate::interpreter::cs_values::tag_error(
                            &format!("CsDll: property '{attr}' on '{class_name}'"), e)),
                        None => Err(format!("CsDll: bridge DLL not loaded for '{class_name}'")),
                    }
                }
            }
            // ファイルの属性（python_builtins_plan.md のタスク 5-4）。`mode` は Python の形で開いたときのモードの文字列
            // （Arrow の形には無い）。メソッドを値として読む形（`f.readline`）は下の腕が束縛メソッドにする。
            Value::FileObject(fd) if matches!(attr, "closed" | "name" | "mode") => {
                let fd = fd.borrow();
                match (attr, &fd.py_mode) {
                    ("closed", _) => Ok(Value::Bool(fd.is_closed)),
                    ("name", _) => Ok(Value::str(fd.path.as_str())),
                    (_, Some(m)) => Ok(Value::str(m.as_str())),
                    (_, None) => Err(format!("AttributeError: 'FileObject' object has no attribute '{attr}'")),
                }
            }
            // 関数の値の `__name__` / `__qualname__` / `__doc__`（python_builtins_plan.md のタスク 1-14）。
            Value::Function(_)
            | Value::OverloadedFn(_)
            | Value::GeneratorFn(_)
            | Value::NativeFunction(_)
            | Value::TemplateFn(_)
            | Value::TemplateGenFn(_)
                if matches!(attr, "__name__" | "__qualname__" | "__doc__") =>
            {
                Ok(self.function_attr(&obj, attr))
            }
            _ => {
                // 組み込みの値のメソッド（`xs.append` / `s.upper` / `d.items`・タスク 1-10）は受け手を束縛した関数。
                // 読める名前は型検査と同じ表（`names::BUILTIN_VALUE_METHODS`）。呼ぶと `eval_method_call_full`。
                let kind = self.type_name(&obj);
                if crate::type_check::names::is_builtin_value_method(kind, attr) {
                    return Ok(Value::Function(crate::interpreter::PtRef::new(crate::interpreter::FnValue::bind(
                        obj.clone(),
                        crate::interpreter::value::BoundTarget::Builtin(attr.to_string()),
                    ))));
                }
                Err(format!("AttributeError: '{kind}' object has no attribute '{attr}'"))
            }
        }
    }

    /// インスタンスの属性に値をセットする。
    /// ネイティブコールバック `ar_set_attr` から呼ばれる。⚠ 使うのは `import[rs]` の中継コードが
    /// Arrow 側の写しを更新するときだけ（`attr_assign_evaled` だと rs の setter へ再入する）。
    /// コンパイル済み Arrow コードの代入は `attr_assign_evaled`（`ar_assign_attr`・native_object_access_plan.md 1-4）。
    /// ⚠ `static mut` への代入・不変インスタンスの判定は `attr_assign_evaled` と違う（写しの更新には要らない）。
    /// ⚠⚠ **格納する値は関数の入口で複製する**（L4）。「共有するのは `let → let` の
    /// ときだけ」という規則をフィールドへの格納にも通す。共有したままだと
    /// `mut o = N([]); o.f = src` のあと `src.append(9)` で `o.f` が変わり、
    /// `p.f = [p]` で**循環まで作れてしまう**（どちらも実測）。
    ///
    /// ⚠⚠ **複製は `borrow_mut()` を取る前に済ませること。** 値が対象インスタンス自身を
    /// 含む（`p.f = [p]`）と、複製がそのインスタンスを `borrow()` して
    /// `RefCell already mutably borrowed` でパニックする。実際に踏んだ。
    pub(crate) fn set_attr_val(
        &mut self,
        obj: Value,
        attr: &str,
        val: Value,
    ) -> Result<(), String> {
        // ⚠ 借用を取る前に複製する（doc の警告を参照）。
        let val = self.copy_for_store(val);
        match obj {
            Value::Instance(inst_rc) => {
                let inst_class = inst_rc.borrow().class().clone();
                // クラス側のデータディスクリプタは `__set__`（`attr_assign_evaled` と同じ・タスク 1-12）。
                if let Some(desc) = Self::class_level_value(&inst_class, attr) {
                    if Self::descriptor_kind(&desc) == Some(true) {
                        self.check_member_access(&inst_class, attr, attr)?;
                        return self.descriptor_set(desc, Value::Instance(inst_rc), val);
                    }
                }
                if Self::lookup_class_var(&inst_class, attr).is_some() {
                    return Err(format!(
                        "TypeError: cannot assign to class variable '{attr}' (declared const)"
                    ));
                }
                let Some(&idx) = inst_class.field_index.get(attr) else {
                    self.check_member_access(&inst_class, attr, attr)?;
                    return Err(Self::no_field_to_assign(&inst_class, attr));
                };
                let access_key = Self::field_access_key(&inst_class, attr, idx);
                self.check_member_access(&inst_class, access_key, attr)?;
                let mut inst = inst_rc.borrow_mut();
                if inst.field_mutable(idx) == Some(false) {
                    return Err(format!(
                        "TypeError: cannot assign to immutable field '{attr}'"
                    ));
                }
                if inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
                    return Err(format!(
                        "TypeError: cannot assign field '{attr}' on immutable instance"
                    ));
                }
                let is_mutable = inst_class.field_mutability.get(attr).copied().unwrap_or(true);
                if !inst.store_field(idx, val, is_mutable) {
                    return Err(format!(
                        "TypeError: value does not match declared type of field '{attr}'"
                    ));
                }
                Ok(())
            }
            _ => Err("AttributeError: cannot set attribute on non-instance".to_string()),
        }
    }

    /// 評価済みのオブジェクトと値で属性に代入する。
    ///
    /// `obj.attr = v` の**唯一の実装**（#27-c）。ツリーウォークの `attr_assign` も
    /// `object` を評価してここへ委譲する。以前は `attr_assign` 側に `Value::Class`
    /// （`static mut` への代入）のアームが**もう 1 つ**あり、VM 側にだけ無かった。
    /// コンパイラが「レシーバが Arrow インスタンスと確定できるときだけ `SetAttr`」と
    /// 絞ることで差を隠していたが、絞れないレシーバ（型注釈の無いグローバル等）が
    /// そのまま bail になっていた。
    /// ⚠ 格納する値は**入口で**複製する（L4。`set_attr_val` の doc と同じ理由・同じ罠）。
    pub(crate) fn attr_assign_evaled(
        &mut self,
        obj: Value,
        attr: &str,
        rhs: Value,
    ) -> Result<(), String> {
        self.attr_assign_inner(obj, attr, rhs, None)
    }

    /// `obj.attr = v` の IC 付きの入口（native_object_access_plan.md 2-3・D-6）。VM の `SetAttr` とネイティブの
    /// `ar_assign_attr_ic` が呼ぶ（`cache` が `None` なら `attr_assign_evaled` と同じ）。
    ///
    /// 命中（`cache` にこのクラスの public なふつうのフィールドが入っている）なら、名前による表引き（定数のクラス変数・
    /// `import[rs]` の setter・`static mut`・アクセスの検査・`field_index`・`field_mutability`）を省く。省けないのは
    /// インスタンスごとの検査（不変のフィールド・不変インスタンスの未初期化 slot）と格納時の型検査で、
    /// 命中・ミスとも [`Self::store_field_checked`] が行う。外れたら下の道を通り、ふつうのフィールドに格納できたとき
    /// だけ埋める（`static mut`・setter・クラス変数・public でないフィールドは埋めない＝毎回この道を通る）。
    /// ⚠ 読み出しの IC とセルを共有しない。読みは `import[rs]` の構造体のフィールドでも埋まるが、書きはそこで
    ///   setter を通さなければならない（共有すると命中経路が setter を飛ばす）。
    pub(crate) fn attr_assign_ic(
        &mut self,
        obj: Value,
        attr: &str,
        rhs: Value,
        cache: Option<&crate::ast::AttrCache>,
    ) -> Result<(), String> {
        self.attr_assign_inner(obj, attr, rhs, cache)
    }

    /// `obj.attr = v` の本体。
    fn attr_assign_inner(
        &mut self,
        obj: Value,
        attr: &str,
        rhs: Value,
        cache: Option<&crate::ast::AttrCache>,
    ) -> Result<(), String> {
        // ⚠ 借用を取る前に複製する（doc の警告を参照）。
        let rhs = self.copy_for_store(rhs);
        if let (Some(c), Value::Instance(inst_rc)) = (cache, &obj) {
            let hit = {
                let inst = inst_rc.borrow();
                inst.ic_slot(c.0.get(), || attr).map(|(idx, _)| idx)
            };
            if let Some(idx) = hit {
                let mut inst = inst_rc.borrow_mut();
                // 埋めるときに名前の表と一致することを確かめてある（下の `fill`）
                let is_mutable = inst.class().field_mutability_vec.get(idx).copied().unwrap_or(true);
                return Self::store_field_checked(&mut inst, idx, attr, rhs, is_mutable);
            }
        }
        match obj {
            Value::Instance(inst_rc) => {
                let inst_class = inst_rc.borrow().class().clone();
                // クラス側のデータディスクリプタへの代入は `__set__(obj, v)`（property の setter・タスク 1-12）。
                // `static mut` の書き換え・フィールドより先（CPython の `object.__setattr__` と同じ）。
                // 非データディスクリプタ（`__get__` だけ）と同じ名前のフィールドがあれば、代入はフィールドへ
                // （CPython ではインスタンスの `__dict__` へ入り、以後は読みでも勝つ・タスク 6-5）。
                // ⚠ Arrow のクラスは同じ名前を 2 度宣言できないので、今そうした組を作るものは無い（作っていたのは
                //   Python から Arrow への変換器・pandas_import_plan.md の 3-3 で削除）。CPython と同じ規則として残す。
                let mut shadowed_static = false;
                if let Some(desc) = Self::class_level_value(&inst_class, attr) {
                    match Self::descriptor_kind(&desc) {
                        Some(true) => {
                            self.check_member_access(&inst_class, attr, attr)?;
                            return self.descriptor_set(desc, Value::Instance(inst_rc), rhs);
                        }
                        Some(false) => shadowed_static = inst_class.field_index.contains_key(attr),
                        None => {}
                    }
                }
                if !shadowed_static && Self::lookup_class_var(&inst_class, attr).is_some() {
                    return Err(format!(
                        "TypeError: cannot assign to class variable '{attr}' (declared const)"
                    ));
                }
                // `import[rs]` の構造体のフィールド: Rust の値そのものを書き換える（生成した `set_{field}` が
                // 構造体と、Arrow 側に写したフィールドの両方を更新する・ffi_value_exchange_plan.md 2-5）。
                // ⚠ 以前は Arrow 側の写しだけが変わり、Rust のメソッドは古い値を見ていた。
                // ⚠ ネイティブ側からの `set_attr`（写しの更新）は `set_attr_val` を通るので、ここへは来ない（再入しない）。
                if inst_class.field_index.contains_key("__rs_handle__") && attr != "__rs_handle__" {
                    let setter = format!("set_{attr}");
                    if crate::interpreter::native_api::lookup_native_method_ptr(inst_class.desc, &setter).is_some() {
                        self.check_member_access(&inst_class, attr, attr)?;
                        return match crate::interpreter::native_api::try_dispatch_native_method(
                            self,
                            Value::Instance(inst_rc.clone()),
                            &setter,
                            vec![rhs],
                        ) {
                            Some(r) => r.map(|_| ()),
                            None => Err(format!("NativeError: setter '{setter}' of '{}' is not loaded", inst_class.name)),
                        };
                    }
                }
                // static mut 変数への代入: 共有セルを更新する
                if let Some(cell) = inst_class.static_vars.get(attr).filter(|_| !shadowed_static).cloned() {
                    self.check_member_access(&inst_class, attr, attr)?;
                    *cell.borrow_mut() = rhs;
                    return Ok(());
                }
                let Some(&idx) = inst_class.field_index.get(attr) else {
                    self.check_member_access(&inst_class, attr, attr)?;
                    return Err(Self::no_field_to_assign(&inst_class, attr));
                };
                let access_key = Self::field_access_key(&inst_class, attr, idx);
                self.check_member_access(&inst_class, access_key, attr)?;
                let mut inst = inst_rc.borrow_mut();
                let is_mutable = inst.class().field_mutability.get(attr).copied().unwrap_or(true);
                Self::store_field_checked(&mut inst, idx, attr, rhs, is_mutable)?;
                // IC を埋めるのは public のふつうのフィールドで、slot の可変性（命中経路が引く）が名前の表と
                // 一致するときだけ（組み込みの例外クラスは slot の表だけが `false`）。
                if let Some(c) = cache {
                    let public = inst_class
                        .field_access
                        .get(access_key)
                        .or_else(|| inst_class.method_access.get(access_key))
                        .map_or(true, |a| matches!(a, Accessibility::Public));
                    let same_mutability =
                        inst_class.field_mutability_vec.get(idx).copied().unwrap_or(true) == is_mutable;
                    if public && same_mutability {
                        c.fill(inst_class.desc.ic_key(), idx, crate::ast::AttrCache::PUBLIC);
                    }
                }
                Ok(())
            }
            Value::Class(cls) => {
                // クラスオブジェクトへの代入: static mut 変数のみ許可
                if let Some(cell) = cls.static_vars.get(attr).cloned() {
                    *cell.borrow_mut() = rhs;
                    return Ok(());
                }
                if Self::lookup_class_var(cls.rc(), attr).is_some() {
                    return Err(format!(
                        "TypeError: cannot assign to class variable '{attr}' (declared const)"
                    ));
                }
                Err(format!(
                    "AttributeError: class '{}' has no static field '{attr}'",
                    cls.name
                ))
            }
            // ⚠⚠ **import したモジュールの `mut` のグローバル変数は外から代入できる**（CPython と同じ・
            //    `implementation_plans/enum_member_type_plan.md` 6-2）。書くのはモジュールの大域そのもの
            //    （`namespace_member` が今の値を読む所）。以前は名前空間への代入に腕が無く、`mut` でも
            //    `cannot set attribute on non-instance` になっていた。
            //    `let` / `const`・関数などは型検査が弾く（6-1）。ここは型検査を通らない経路の砦。
            Value::Namespace(ns) => {
                // `import[py]` のモジュール: CPython の `setattr`（Python のモジュールの大域は外から書き換えられる・2-9）
                if let Some(crate::interpreter::value::NsLive::Python(module)) = &ns.live {
                    return crate::interpreter::py_interop::py_setattr(module, attr, &rhs);
                }
                if let Some(crate::interpreter::value::NsLive::Globals(globals, names)) = &ns.live {
                    if names.contains(attr) {
                        // ⚠ 今の大域は `scopes[0]` にある（`namespace_member` と同じ）。
                        let scope = if *globals == self.cur_globals {
                            self.scopes.first_mut()
                        } else {
                            self.global_scopes.get_mut(*globals as usize)
                        };
                        if let Some(var) = scope.and_then(|s| s.get_mut(attr)) {
                            if var.is_mutable() {
                                var.set_value(rhs);
                                return Ok(());
                            }
                        }
                    }
                }
                if self.namespace_member(&ns, attr).is_some() {
                    return Err(format!(
                        "TypeError: cannot assign to '{}.{attr}': only `mut` module variables can be assigned",
                        ns.name
                    ));
                }
                Err(format!("AttributeError: module '{}' has no attribute '{attr}'", ns.name))
            }
            // CPython の物（`df.columns = [..]`・2-9）。⚠ 以前は腕が無く `cannot set attribute on non-instance` だった
            Value::PyObject(handle) => crate::interpreter::py_interop::py_setattr(&handle, attr, &rhs),
            _ => Err("AttributeError: cannot set attribute on non-instance".to_string()),
        }
    }

    /// インスタンスごとの検査（不変のフィールド・不変インスタンスの未初期化 slot）と格納時の型検査をしてから格納する。
    /// [`Self::attr_assign_ic`] の命中経路とミス経路が共有する（IC で省けない検査はここに集める・2-3）。
    pub(crate) fn store_field_checked(
        inst: &mut crate::interpreter::value::InstanceData,
        idx: usize,
        attr: &str,
        rhs: Value,
        is_mutable: bool,
    ) -> Result<(), String> {
        if inst.field_mutable(idx) == Some(false) {
            return Err(format!("TypeError: cannot assign to immutable field '{attr}'"));
        }
        if !inst.slot_initialized(idx) && inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
            return Err(format!("TypeError: cannot assign field '{attr}' on immutable instance"));
        }
        if !inst.store_field(idx, rhs, is_mutable) {
            return Err(format!("TypeError: value does not match declared type of field '{attr}'"));
        }
        Ok(())
    }

    // --- 属性代入ヘルパー ---

    /// 属性・添字に値を代入する。`AttrAssign` 文と `AttrCompoundAssign` 文から呼ばれる。
    ///
    // ---------------------------------------------------------------------------
    // ブロック式 / 制御フロー式 の共通ヘルパー
    // ---------------------------------------------------------------------------

    /// 対応する代入ターゲット:
    /// - `Expr::Attr { object, attr }`: インスタンスフィールドへの代入（可変性・const チェック付き）
    /// - `Expr::TraitAccess { object, trait_name, attr }`: トレイトフィールドへの代入
    /// - `Expr::Subscript { object, index, .. }`: 辞書への添字代入（型制約チェック付き）
    ///
    /// - `target`: 代入先の式（`Attr` / `TraitAccess` / `Subscript`）
    /// - `rhs`: 代入する値（評価済み）
    ///
    /// 戻り値: `Ok(())` — 成功。`Err(message)` — 型エラー・不変フィールドへの代入エラー等
    /// `obj.attr op= v` / `obj::Trait.attr op= v` / `obj[k] op= v`（木の評価器・VM・ネイティブと同じ順）: 値 → 受け手（と鍵）を
    /// **1 回** → 読み → 演算 → 書き（known_bugs.md #71・2026-11-27 の利用者の決定 ②。`obj.attr = v` の #70 と同じく値が先）。
    /// ⚠ 以前は `attr_assign` で書いたので、受け手と鍵を読みと書きで 2 回ずつ評価していた。
    pub(crate) fn exec_attr_compound_assign(&mut self, target: &Expr, op: &crate::ast::BinOp, value: &Expr) -> Result<(), String> {
        let rhs = self.eval(value)?;
        match target {
            Expr::Attr { object, attr, cache, .. } => {
                let obj = self.eval(object)?;
                let lhs = self.get_attr_val(obj.clone(), attr, Some(cache))?;
                let result = self.apply_binop_dyn(op, lhs, rhs)?;
                self.attr_assign_evaled(obj, attr, result)
            }
            Expr::TraitAccess { object, trait_name, attr } => {
                let obj = self.eval(object)?;
                let lhs = self.trait_access_evaled(obj.clone(), trait_name, attr)?;
                let result = self.apply_binop_dyn(op, lhs, rhs)?;
                self.trait_assign_evaled(obj, trait_name, attr, result)
            }
            Expr::Subscript { object, index, node_id } => {
                let obj = self.eval(object)?;
                let key = self.eval(index)?;
                let lhs = self.eval_subscript(obj.clone(), key.clone())?;
                // `py_list` / `py_dict` から読んだ要素の照合（`eval` の `Expr::Subscript` と同じ）
                let lhs = self.check_python_read_at(lhs, *node_id)?;
                let result = self.apply_binop_dyn(op, lhs, rhs)?;
                self.eval_setitem(obj, key, result)
            }
            _ => Err("SyntaxError: invalid assignment target".to_string()),
        }
    }

    pub(crate) fn attr_assign(&mut self, target: &Expr, rhs: Value) -> Result<(), String> {
        if let Expr::Attr { object, attr, .. } = target {
            let obj_val = self.eval(object)?;
            self.attr_assign_evaled(obj_val, attr, rhs)
        } else if let Expr::TraitAccess {
            object,
            trait_name,
            attr,
        } = target
        {
            let obj_val = self.eval(object)?;
            self.trait_assign_evaled(obj_val, trait_name, attr, rhs)
        } else if let Expr::Subscript { object, index, .. } = target {
            let obj_val = self.eval(object)?;
            let key = self.eval(index)?;
            self.eval_setitem(obj_val, key, rhs)
        } else {
            Err("SyntaxError: invalid assignment target".to_string())
        }
    }

    /// `obj::Trait.attr = value` の代入（評価済みレシーバ版・#27）。
    ///
    /// VM の `Op::SetTraitAttr` とツリーウォークの `attr_assign` の**唯一の実装**。
    /// 可変性検査・不変インスタンス検査・宣言型検査はすべてここに集約する
    /// （`*_evaled` 版とずれた実装を作らない — #22 系列）。
    /// ⚠ `#[inline(never)]`: トレイトフィールド代入は稀なので `attr_assign` へ展開させない。
    #[inline(never)]
    /// ⚠ 格納する値は**入口で**複製する（L4。`set_attr_val` の doc と同じ理由・同じ罠）。
    pub(crate) fn trait_assign_evaled(
        &mut self,
        obj_val: Value,
        trait_name: &str,
        attr: &str,
        rhs: Value,
    ) -> Result<(), String> {
        // ⚠ 借用を取る前に複製する（doc の警告を参照）。
        let rhs = self.copy_for_store(rhs);
        match obj_val {
                Value::Instance(inst_rc) => {
                    // Trait fields are stored with a namespaced key "TraitName::field"
                    let key = format!("{}::{}", trait_name, attr);
                    let inst_class = inst_rc.borrow().class().clone();
                    // アクセス制御チェック（トレイトフィールドのキーで検索）
                    self.check_member_access(&inst_class, &key, attr)?;
                    let Some(&idx) = inst_class.field_index.get(&key) else {
                        return Err(format!(
                            "AttributeError: trait field '{trait_name}::{attr}' not found on '{}'",
                            inst_class.name
                        ));
                    };
                    let mut inst = inst_rc.borrow_mut();
                    if inst.field_mutable(idx) == Some(false) {
                        return Err(format!(
                            "TypeError: cannot assign to immutable trait field '{attr}'"
                        ));
                    }
                    if inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
                        return Err(format!(
                            "TypeError: cannot assign field '{attr}' on immutable instance"
                        ));
                    }
                    let is_mutable = inst_class.field_mutability.get(&key).copied().unwrap_or(true);
                    if !inst.store_field(idx, rhs, is_mutable) {
                        return Err(format!(
                            "TypeError: value does not match declared type of field '{attr}'"
                        ));
                    }
                    Ok(())
                }
                _ => Err("AttributeError: cannot set trait field on non-instance".to_string()),
            }
    }

    /// 宣言していないフィールドへの代入の誤り。`object()` / `Ellipsis` は CPython と同じ文言（属性を持てない・タスク 6-10）。
    fn no_field_to_assign(class: &crate::interpreter::ClassValue, attr: &str) -> String {
        match class.builtin {
            crate::interpreter::BuiltinClass::Object
            | crate::interpreter::BuiltinClass::Ellipsis
            | crate::interpreter::BuiltinClass::NotImplemented => {
                format!("AttributeError: '{}' object has no attribute '{attr}'", class.name)
            }
            // 2 つの trait が持つ名前は無修飾では書けない（別々の欄・open_bugs.md #43。読みの文言と同じ）
            crate::interpreter::BuiltinClass::Ordinary
                if !class.bases.is_empty()
                    && class.field_index.keys().filter(|k| k.strip_suffix(attr).is_some_and(|p| p.ends_with("::"))).count() >= 2 =>
            {
                format!(
                    "AttributeError: unqualified access to field '{attr}' on '{}' is ambiguous (inherited from multiple \
                     traits); use explicit trait access e.g. `obj::TraitName.{attr}`",
                    class.name
                )
            }
            crate::interpreter::BuiltinClass::Ordinary => format!(
                "AttributeError: '{}' has no field '{attr}'; all fields must be declared in the class body",
                class.name
            ),
        }
    }

}
