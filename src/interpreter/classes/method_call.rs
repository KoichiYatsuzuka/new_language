// classes/method_call.rs — メソッド呼び出し評価の中核: eval_method_call。

use {
    std::rc::Rc,
    crate::ast::CallArg,
    crate::interpreter::{
        FnValue, GeneratorState,
        // ⚠ `RaisedError` / `RAISE_SENTINEL` は #63 で `async_manager_methods.rs` へ移った。
        Interpreter, Value,
    },
};

impl Interpreter {
    /// 評価済み引数で **インスタンスメソッド** を呼び出す（VM の `CallMethod` 用）。
    /// `eval_method_call` の `Value::Instance` アームと同一のディスパッチ
    /// （copy / gen / native / static・class 判定 / 不変性フィルタ / オーバーロード）を、
    /// 評価済み引数（`is_mutable` フラグ込み）で行う。呼び出し側は obj が Instance であることを
    /// 型注釈で保証してから使う（型検査が健全性を担保）。
    ///
    /// `recv_mut` はレシーバが `mut` の値か（VM の `mut_mask` の bit 31・`arg_is_mutable` と同じ規則・6-1）。
    /// `let self` は `mut` の値を受けるときだけ複製する（D-8）。分からない呼び出し側は `true`（保守的に複製）。
    /// ⚠ オーバーロードの振り分けは今も保守的に複製する（結果は同じで遅いだけ）。
    pub(crate) fn call_instance_method_evaled(
        &mut self,
        obj: Value,
        method_name: &str,
        evaled: Vec<(Option<String>, Value, bool)>,
        cache: Option<&crate::ast::AttrCache>,
        call_span: Option<crate::token::Span>,
        recv_mut: bool,
    ) -> Result<Value, String> {
        let inst_rc = match &obj {
            Value::Instance(rc) => rc.clone(),
            _ => {
                return Err(format!(
                    "TypeError: '{}' object has no method '{method_name}'",
                    self.type_name(&obj)
                ))
            }
        };
        if method_name == "copy" {
            if !evaled.is_empty() {
                return Err(format!(
                    "TypeError: {}.copy() takes no arguments",
                    inst_rc.borrow().class().name
                ));
            }
            crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Explicit, &obj, false);
            return self.copy_value_uncounted(obj);
        }

        // method IC 命中: 単一メソッドを直接ディスパッチする（gen / native / static / class メソッドは IC に載らない）。
        // ⚠ IC にはアクセスレベルも焼いてあるが、実行時には見ない（型検査が確かめた・call_speed_plan.md 5-5。名前が文字列の形は
        //   `getattr` などが先に止める・object_memory_plan.md 3-26・D-26）。
        // ⚠ `mut self` のメソッドは、レシーバが不変（`let` の束縛・`freeze` の後）なら当たりにしない（下の低速パスがエラーを出す）。
        //   以前は `mut self` を IC に載せず、呼ぶたびにネイティブのメソッドの表・`gen` の表を引いていた（speed_plan.md 3-1）。
        if let Some(c) = cache {
            let class_key = inst_rc.borrow().class_desc().ic_key();
            if c.get(class_key).is_some() {
                let class = inst_rc.borrow().class().clone();
                if let Some(overloads) = class.methods.get(method_name) {
                    let callable = overloads.len() == 1
                        && (!overloads[0].params.first().is_some_and(|p| p.name == "self" && p.mutable)
                            || inst_rc.borrow().flags() & crate::interpreter::value::INST_IMMUTABLE == 0);
                    if callable {
                        let f = overloads[0].clone();
                        let r = self.exec_fn_evaled_recv(f, &evaled, Some(obj), recv_mut, method_name, call_span);
                        self.recycle_evaled(evaled);
                        return r;
                    }
                }
            }
        }

        let class = inst_rc.borrow().class().clone();
        let inst_immutable =
            inst_rc.borrow().flags() & crate::interpreter::value::INST_IMMUTABLE != 0;

        // IC に焼くアクセスレベル（フェーズ10 10-6）。⚠ 実行時には確かめない: クラスの外から private のメソッドを呼ぶ形は型検査の
        //   エラー（`PrivateAccessError`・5-5）、名前が文字列の形は `getattr` などが先に止める（object_memory_plan.md 3-26・D-26）。
        //   ⚠ 非公開のメソッドを持たないクラス（大半）は表を引かない（呼び出しの度に通る経路）。
        let level = if class.method_access.is_empty() {
            crate::ast::AttrCache::PUBLIC
        } else {
            class
                .method_access
                .get(method_name)
                .map_or(crate::ast::AttrCache::PUBLIC, Self::access_level)
        };
        if let Some(gen_fn) = class.gen_methods.get(method_name).cloned() {
            return self.exec_generator_evaled(gen_fn, evaled, Some(obj), recv_mut);
        }
        // ネイティブのメソッド: 引数は宣言どおりに束縛し、`let self` / `let` 仮引数は VM と同じ規則で複製する（6-3）。
        // 表に無ければ `None`（表を引くのは 1 回だけ）。
        if let Some(result) = crate::interpreter::native_api::try_dispatch_native_method_evaled(
            self,
            obj.clone(),
            method_name,
            &evaled,
            recv_mut,
        ) {
            return result;
        }
        // ⚠ 候補は借りて使う。以前は `lookup_method_in_class` が `Vec` を写していた（`mut self` のメソッドは IC が埋まらず
        //   呼び出しのたびにここを通るので、1 回ごとに 1 つ確保・copy_alloc_speed_plan.md 6-3）。
        let Some(overloads) = class.methods.get(method_name) else {
            // クラス変数に入ったクラス（`self.Inner()`・入れ子のクラス・10-18）なら、それを呼ぶ。
            if let Some(v) = Self::class_var_class(&class, method_name) {
                return self.call_value_evaled(v, evaled, method_name, None, 0);
            }
            // 属性に入れた呼べる値（`self.f(x)`・Python の `self.callback(x)`・python_builtins_plan.md のタスク 1-11）。
            // CPython と同じく**属性を読んで、その値を呼ぶ**（読みはアクセス制御も含めて `get_attr_val`）。
            // ⚠ 以前は `has no method 'f'` だった（メソッドの表しか見ていなかった）。
            if class.field_index.contains_key(method_name)
                || class.class_vars.contains_key(method_name)
                || class.static_vars.contains_key(method_name)
            {
                let callee = self.get_attr_val(obj.clone(), method_name, None)?;
                return self.call_value_evaled(callee, evaled, method_name, call_span, 0);
            }
            return Err(format!("AttributeError: '{}' has no method '{method_name}'", class.name));
        };
        let n_overloads = overloads.len();
        if class.static_method_names.contains(method_name) {
            return Err(format!(
                "AttributeError: static method '{}' must be called on the class, not an instance; use '{}.{}(...)'",
                method_name, class.name, method_name
            ));
        }
        if class.class_method_names.contains(method_name) {
            return Err(format!(
                "AttributeError: class method '{}' must be called on the class, not an instance; use '{}.{}(...)'",
                method_name, class.name, method_name
            ));
        }
        // 候補が 1 つで呼べる（可変のインスタンス、または `mut self` でない）なら、写さずにそのまま呼ぶ
        let callable_one = overloads.len() == 1
            && (!inst_immutable
                || overloads[0].params.first().map(|p| p.name != "self" || !p.mutable).unwrap_or(true));
        if callable_one {
            let f = Rc::clone(&overloads[0]);
            if let Some(c) = cache {
                Self::fill_method_ic(c, &class, n_overloads, level, method_name);
            }
            let r = self.exec_fn_evaled_recv(f, &evaled, Some(obj), recv_mut, method_name, call_span);
            self.recycle_evaled(evaled);
            return r;
        }
        let callable: Vec<Rc<FnValue>> = if inst_immutable {
            overloads
                .iter()
                .filter(|f| {
                    f.params
                        .first()
                        .map(|p| p.name != "self" || !p.mutable)
                        .unwrap_or(true)
                })
                .cloned()
                .collect()
        } else {
            overloads.clone()
        };
        if callable.is_empty() {
            return Err(format!(
                "TypeError: cannot call mutable method '{method_name}' on immutable instance of '{}'",
                class.name
            ));
        }
        if callable.len() == 1 {
            if let Some(c) = cache {
                Self::fill_method_ic(c, &class, n_overloads, level, method_name);
            }
            self.exec_fn_evaled_recv(callable[0].clone(), &evaled, Some(obj), recv_mut, method_name, call_span)
        } else {
            self.dispatch_overload_evaled(callable, evaled, Some(obj), method_name, call_span)
        }
    }

    /// method IC 充填（単一 overload・native なし）。`mut self` も載せる（当たりの経路がレシーバの可変性を見る）。
    fn fill_method_ic(
        c: &crate::ast::AttrCache,
        class: &crate::interpreter::ClassValue,
        n_overloads: usize,
        level: u8,
        method_name: &str,
    ) {
        if n_overloads == 1
            && crate::interpreter::native_api::lookup_native_method_ptr(class.desc, method_name).is_none()
        {
            c.fill(class.desc.ic_key(), 0, level);
        }
    }

    /// オブジェクトのメソッドを呼び出して結果を返す。List / Str / Instance / Dict / Generator 等の各値型へディスパッチする。
    ///
    /// `cache` が `Some` の場合、インスタンスメソッド解決を method IC（`cache.2`）で高速化する。
    /// 内部呼び出し（for ループの `next`/`__iter__` 等）は `None` を渡す。
    pub(crate) fn eval_method_call(
        &mut self,
        obj: Value,
        method_name: &str,
        args: &[CallArg],
        cache: Option<&crate::ast::NativeCallCache>,
    ) -> Result<Value, String> {
        // #55: AST 式を取るツリーウォーク入口の通過を数える（既定ビルドでは消える）。
        crate::interpreter::tw_stats::record_site(3);
        // #27-b: **引数を評価してから評価済み版へ委譲するだけ**にした。
        // 実装は `eval_method_call_full` に 1 つだけ置く（VM も同じものを通る）。
        //
        // ⚠ 評価順が 1 点だけ変わる: 以前は `expect_no_args`（旧 CallArg 版・削除済み）が**引数を評価せずに**
        // arity エラーを返していた（15 箇所）。今は先に評価する。正常系（0 引数）では
        // 差が無く、差が出るのは「no-arg メソッドに副作用つき引数を渡す」= どのみち
        // エラーになるコードだけ。`eval_one_arg`（同・削除済み）は元から全評価後に検査していたので不変。
        let evaled = self.eval_call_args(args)?;
        self.eval_method_call_full(obj, method_name, evaled, cache)
    }

    /// メソッド呼び出しの**唯一の実装**（#27-b）。評価済み引数を受ける。
    ///
    /// ツリーウォーク（`eval_method_call`）も VM（`Op::CallMethod` → `call_instance_method_evaled`
    /// の非 Instance フォールバック）も、レシーバ種別のディスパッチはすべてここを通る。
    /// **`*_evaled` 版とずれた実装を作らない**（#22 系列で実バグを 4 回出した形）。
    pub(crate) fn eval_method_call_full(
        &mut self,
        obj: Value,
        method_name: &str,
        evaled: Vec<(Option<String>, Value, bool)>,
        cache: Option<&crate::ast::NativeCallCache>,
    ) -> Result<Value, String> {
        // ⚠ 展開時の禁止レシーバ（D26 / 参考N のメソッド表・タスク 3-7）。
        //   ここは VM とツリーウォークの**唯一の**メソッド入口なので 1 か所で足りる。
        if let Some(e) = self.meta_forbidden_receiver(&obj) {
            return Err(e);
        }
        // タスクへ送った、スレッドに縛られる値の複製（7-19）
        crate::interpreter::async_mgr::ensure_attached(&obj)?;
        // Result 型のメソッド: is_OK() → bool、is_ERR() → bool
        if let Value::ResultVal { ok, .. } = &obj {
            if !evaled.is_empty() {
                return Err(format!("TypeError: Result.{method_name}() takes no arguments"));
            }
            return match method_name {
                "is_OK" => Ok(Value::Bool(*ok)),
                "is_ERR" => Ok(Value::Bool(!ok)),
                _ => Err(format!(
                    "AttributeError: '{}' object has no method '{method_name}'",
                    self.type_name(&obj)
                )),
            };
        }
        // Python のオブジェクトのメソッドは PyO3 経由で呼ぶ。⚠ レシーバと引数を手放して渡す（写すと CPython から見える参照が
        //   1 つ多くなり、pandas の inplace=True のメソッドが連鎖代入を見誤る・pandas_import_plan.md の D-5）
        let obj = match obj {
            Value::PyObject(handle) => {
                // 引数の Arrow の関数を Python が呼び戻す先（2-5）
                crate::interpreter::py_interop::register_interpreter(self);
                return crate::interpreter::py_interop::call_py_method(handle, method_name, evaled)
            }
            other => other,
        };
        // 組み込みの値の特殊メソッドと `count` / `index`（型検査と共有する表 `type_check::builtin_members`・6-6）
        if let Some(result) = self.call_builtin_member(&obj, method_name, &evaled) {
            return result;
        }
        match &obj {
            Value::List(items) => {
                match method_name {
                    "__iter__" => {
                        Self::expect_no_args_evaled(&evaled, "list", "__iter__")?;
                        return Ok(Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(items.borrow().to_vec()))));
                    }
                    "append" => {
                        let item = Self::one_arg_evaled(evaled, "list", "append")?;
                        // ⚠⚠ **格納する値は複製する**（L4）。「共有するのは `let → let` の
                        //    ときだけ」という規則をコンテナへの格納にも通す。共有したままだと
                        //    `let a = [1]; mut lst = []; lst.append(a)` のあと
                        //    `lst[0].append(9)` で **`let` の `a` が変わる**（実測）。
                        // ⚠⚠ **複製は借用の外で行う。** `borrow_mut()` を握ったまま
                        //    `deep_copy_value` を呼ぶと、`a.append(a)` のように自分自身を
                        //    渡された瞬間に `RefCell already mutably borrowed` でパニックする
                        //    （set の `add` で踏んだのと同型）。
                        let copied = self.copy_for_store(item);
                        items.borrow_mut().push(copied);
                        return Ok(Value::None);
                    }
                    // `xs.sort(key=None, reverse=False)`（python_builtins_plan.md のタスク 3-2）。
                    // 並べ方は `sorted` と同じ実装（`py_sort_values`・安定）。キーワード引数だけを受ける（CPython と同じ）。
                    // ⚠ 並べ替えの途中で比較が失敗したら、リストは元のまま（並べ終えてから書き戻す）。
                    "sort" => {
                        let mut key = None;
                        let mut reverse = false;
                        for (k, v, _) in evaled {
                            match k.as_deref() {
                                Some("key") => key = Some(v).filter(|f| !matches!(f, Value::None)),
                                Some("reverse") => reverse = self.eval_truthy(&v)?,
                                Some(other) => {
                                    return Err(format!(
                                        "TypeError: '{other}' is an invalid keyword argument for sort()"
                                    ))
                                }
                                None => return Err("TypeError: sort() takes no positional arguments".to_string()),
                            }
                        }
                        // 数だけ・文字列だけの `list` は、要素を値に直さずに並べる（`sorted` と同じ・object_memory_plan.md 4-5）
                        if key.is_none() {
                            let sorted = crate::interpreter::eval::sort_plain_list(&items.borrow(), reverse);
                            if let Some(sorted) = sorted {
                                *items.borrow_mut() = sorted;
                                return Ok(Value::None);
                            }
                        }
                        let current = items.borrow().to_vec();
                        let sorted = self.py_sort_values(current, key, reverse)?;
                        items.borrow_mut().replace_all(sorted);
                        return Ok(Value::None);
                    }
                    "pop" => {
                        Self::expect_no_args_evaled(&evaled, "list", "pop")?;
                        let mut v = items.borrow_mut();
                        if v.is_empty() {
                            return Err("IndexError: pop from empty list".to_string());
                        }
                        return Ok(v.pop().unwrap());
                    }
                    _ => {}
                }
                Err(format!(
                    "AttributeError: 'list' object has no method '{method_name}'"
                ))
            }
            Value::FrozenList { ref state, ref layout } => {
                self.eval_frozen_list_method(
                    state.clone(),
                    layout.clone(),
                    method_name,
                    evaled,
                )
            }
            // `Code` のメソッド（設計書 §1.2 / タスク 2-10）。
            // ⚠ メソッド形なので `+` より強く結合する（§1.2）。
            Value::Code(ref lines) => {
                if !evaled.is_empty() {
                    return Err(format!("TypeError: {method_name}() takes no arguments"));
                }
                let delta = match method_name {
                    "indent" => 1,
                    "dedent" => -1,
                    _ => {
                        return Err(format!(
                            "AttributeError: 'Code' has no method '{method_name}' \
                             (Code supports `+`, `.indent()`, `.dedent()` and iteration)"
                        ))
                    }
                };
                crate::meta_expand::code_shift(lines, delta).map(|l| Value::Code(crate::interpreter::value::ShRc::new(l)))
            }
            // メタ情報のメソッド形の射影（参考B #4 #5・タスク 4-1）。
            Value::Meta(ref m) => {
                let vals: Vec<Value> = evaled.iter().map(|(_, v, _)| v.clone()).collect();
                match crate::interpreter::value::meta_method(m, method_name, &vals) {
                    Some(r) => r,
                    None => Err(format!(
                        "AttributeError: {} '{}' has no method '{method_name}'",
                        self.type_name(&obj),
                        m.name
                    )),
                }
            }
            Value::Str(s) => self.eval_str_method(s.clone(), method_name, evaled),
            Value::Bytes(b) => self.eval_bytes_method(b.clone(), method_name, evaled),
            Value::Ptr(p) => self.eval_ptr_method(p.clone(), method_name, evaled),
            Value::Complex(re, im) => {
                let re = *re;
                let im = *im;
                match method_name {
                    "real" => {
                        Self::expect_no_args_evaled(&evaled, "complex", "real")?;
                        Ok(Value::Float(re))
                    }
                    "imag" => {
                        Self::expect_no_args_evaled(&evaled, "complex", "imag")?;
                        Ok(Value::Float(im))
                    }
                    "angle" => {
                        Self::expect_no_args_evaled(&evaled, "complex", "angle")?;
                        Ok(Value::Float(im.atan2(re)))
                    }
                    _ => Err(format!(
                        "AttributeError: 'complex' object has no method '{method_name}'"
                    )),
                }
            }
            // #27-b: Instance のディスパッチは `call_instance_method_evaled` に 1 本化した。
            // 以前はこのアームが同じ判断（copy／method IC／gen／native／static・class 判定／
            // 不変性フィルタ／オーバーロード）を**二重に実装**しており、VM 経路と食い違う余地があった。
            // レシーバの式が無いので `let self` は保守的に複製する（6-1）。
            Value::Instance(_) => {
                self.call_instance_method_evaled(obj, method_name, evaled, cache.map(|c| &c.2), None, true)
            }
            Value::Class(cls) => self.eval_class_method((cls.clone()).rc().clone(), method_name, evaled),
            Value::Dict(d) => self.eval_dict_method(d.clone(), method_name, evaled),
            Value::Set(s) => self.eval_set_method(s.clone(), method_name, evaled),
            Value::FrozenSet(s) => self.eval_frozenset_method(s.clone(), method_name, evaled),
            Value::Generator(state) => {
                // `close()`: 中断点へ `GeneratorExit` を投げ込み `finally` を走らせる（B13 段階 D）。
                if method_name == "close" {
                    Self::expect_no_args_evaled(&evaled, "Generator", "close")?;
                    let st = state.clone();
                    self.gen_close(&st)?;
                    return Ok(Value::None);
                }
                // `g.__iter__()` — ジェネレータは自分自身を返す（タスク 1-4・CPython の `PyObject_SelfIter`）。
                // ⚠ コピーを作らない。返した値で進めると元のジェネレータも進む（`iter(g) is g`）。
                if method_name == "__iter__" {
                    Self::expect_no_args_evaled(&evaled, "Generator", "__iter__")?;
                    return Ok(obj.clone());
                }
                if method_name != "next" {
                    return Err(format!(
                        "AttributeError: Generator object has no method '{method_name}'"
                    ));
                }
                Self::expect_no_args_evaled(&evaled, "Generator", "next")?;
                // ⚠ 借用を握らず `gen_next` へ委ねる（B13）。中断中の本体を走らせるので、
                //   ここで `borrow_mut()` を握ると再入で落ちる。
                let st = state.clone();
                match self.gen_next(&st)? {
                    Some(val) => Ok(val),
                    // ジェネレータが枯渇した: for ループはこのエラーでループを終了する
                    None => Err("EndOfIteration: generator is exhausted".to_string()),
                }
            }
            Value::Namespace(ns) => {
                // `import[py]` のモジュール: CPython の `m.f(..)` と同じく、属性を読んでそのまま呼ぶ（1 回の GIL の中・
                // レシーバのモジュールの参照も呼び出しの間だけ持つ）。⚠ `namespace_member`（`py_getattr`）で読んでから呼ぶと
                // GIL を 2 回取り、1 回の呼び出しが 0.6〜0.9 µs 遅くなった（pandas_import_plan.md の 1-4・実測）。
                // 無い名前は Python の `AttributeError`（同じ名前の Arrow の例外・2-1）
                if let Some(crate::interpreter::value::NsLive::Python(module)) = &ns.live {
                    // 引数の Arrow の関数を Python が呼び戻す先（2-5）
                    crate::interpreter::py_interop::register_interpreter(self);
                    // ⚠ 評価コア・wasm では `PyObjHandle` を作れない（中身が `Infallible`）ので、ここへは来ない
                    #[allow(unreachable_code, unused_variables)]
                    let result = crate::interpreter::py_interop::call_py_module_fn(module, method_name, evaled);
                    return result;
                }
                // モジュール名前空間の場合: メンバを取り出して関数として呼び出す
                let member = self.namespace_member(ns, method_name).ok_or_else(|| {
                    format!(
                        "AttributeError: module '{}' has no attribute '{method_name}'",
                        ns.name
                    )
                })?;
                // ── C 軸（実行方式）へ委譲する（#22-c）──
                // ここは 22-a 時点で `eval_call` / `call_value_evaled` と並ぶ **3 つ目の**
                // 実行方式ディスパッチだった。アーム集合が微妙にずれており
                // （`Type`/`Instance` が無い一方 `Namespace` だけ有る）、
                // その種のずれが実バグになった（#22-a の `JsProcFn` 欠落）。
                //
                // ⚠ `NativeFunction` だけは委譲できない。`mut` ポインタの write-back に
                // **引数の式**が要るため（評価済みの値からは書き戻し先の変数が判らない）。
                // これは `eval_call` 側に残した例外と同じ理由で、引数メタデータを
                // 運べるようにする改修（B 軸）が済めば解消できる。
                //
                // FFI 境界検査の `node_id` に 0 を渡すのは意図的。`mod.func()` の戻り値検査は
                // 呼び出し元の `eval_call`（`Expr::Attr` 分岐）が行うので、ここで検査すると二重になる。
                match member {
                    // 引数の可変性も渡す（`let` 仮引数は `mut` の値のときだけ複製・6-2）
                    Value::NativeFunction(fn_ref) => self.dispatch_native_evaled_flags(&fn_ref, evaled),
                    other => {
                        let evaled = evaled;
                        self.call_value_evaled(other, evaled, method_name, None, 0)
                    }
                }
            }
            Value::FileObject(fd_rc) => {
                let fd_rc = fd_rc.clone();
                let evaled = evaled;
                self.exec_file_method(fd_rc, method_name, &evaled)
            }
            Value::AsyncManager(mgr_rc) => {
                self.eval_async_manager_method(mgr_rc.clone(), method_name, evaled)
            }
            Value::Signal(sig_rc) => {
                self.exec_signal_method(sig_rc.clone(), method_name, evaled)
            }
            Value::EventLoop(el_rc) => {
                self.exec_event_loop_method(el_rc.clone(), method_name, evaled)
            }
            Value::CsObject(obj_data) => {
                let class_name = obj_data.class_name.clone();
                let handle = obj_data.handle;
                let bp = obj_data.bridge_path.clone();
                let is_proc = obj_data.is_proc;
                let class = obj_data.class.clone();
                let (param_types, ret_type) =
                    crate::interpreter::cs_values::method_types(&class, method_name);
                let evaled = evaled;
                let arg_vals: Vec<Value> = evaled.into_iter().map(|(_, v, _)| v).collect();
                if is_proc {
                    crate::interpreter::cs_proc_runtime::call_instance(
                        &bp, &class_name, handle, method_name, &arg_vals,
                        ret_type.as_deref(),
                    ).map_err(|e| crate::interpreter::cs_values::tag_error("CsProc", e))
                } else {
                    match crate::interpreter::cs_dll_runtime::get_bridge(&bp) {
                        Some(bridge) => crate::interpreter::cs_dll_runtime::call_instance(
                            &bridge, &class_name, handle, method_name, &arg_vals,
                            &param_types, ret_type.as_deref(),
                        ).map_err(|e| crate::interpreter::cs_values::tag_error("CsDll", e)),
                        None => Err(format!("CsDll: bridge DLL not loaded for '{class_name}'")),
                    }
                }
            }
            _ => Err(format!(
                "AttributeError: '{}' object has no method '{method_name}'",
                self.type_name(&obj)
            )),
        }
    }

    // ── メソッド引数検証ヘルパ ──────────────────────────────────────────────

    /// 引数が 0 個であることを検証する（評価済み版・#27-b）。
    ///
    /// ⚠ 旧 CallArg 版は**引数を評価せずに** arity エラーを返していた。今は先に評価される。
    /// エラーメッセージは同一なので、差が出るのは「no-arg メソッドに副作用つき引数を渡したとき、
    /// その副作用が起きるか」だけ（どのみちエラーになるコード）。
    /// ⚠ 可視性は `pub(super)`（#63）— レシーバ別ファイル（`set_methods` 等）が使う。
    /// `classes/` の外へは出さない（引数の形が `*_evaled` 版に固有のため）。
    pub(super) fn expect_no_args_evaled(
        evaled: &[(Option<String>, Value, bool)],
        type_name: &str,
        method: &str,
    ) -> Result<(), String> {
        if evaled.is_empty() {
            Ok(())
        } else {
            Err(format!("TypeError: {type_name}.{method}() takes no arguments"))
        }
    }

    /// ちょうど 1 個であることを検証してその値を返す（評価済み版・#27-b）。
    /// 旧 CallArg 版（`eval_one_arg`・削除済み）も**元から全評価後に検査**していたので意味論は完全に同じ。
    /// ⚠ 可視性は `pub(super)`（#63・`expect_no_args_evaled` と同じ理由）。
    pub(super) fn one_arg_evaled(
        evaled: Vec<(Option<String>, Value, bool)>,
        type_name: &str,
        method: &str,
    ) -> Result<Value, String> {
        if evaled.len() != 1 {
            return Err(format!("TypeError: {type_name}.{method}() takes exactly 1 argument"));
        }
        Ok(evaled.into_iter().next().unwrap().1)
    }

    // ---------------------------------------------------------------------------
    // Signal メソッド
    // ---------------------------------------------------------------------------

}
