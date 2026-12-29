// classes/class_methods.rs — **クラスオブジェクト自身**に対するメソッド呼び出しのディスパッチ。
//
// #63 で `eval_method_call_full` の `Value::Class` アーム（71 行）を切り出したもの。
// インスタンスに対する呼び出しは `method_call.rs` の `call_instance_method_evaled`（別物）。
//
// ⚠ ふつうのメソッドは束縛しない関数として呼ぶ（`C.m(obj, ..)`・第 1 引数がインスタンス・open_bugs.md の #93）。
// ⚠ C# 相互運用（`import[cs-dll]` / `import[cs-proc]`）の **static メソッドもここを通る**。
// 判定はクラス変数 `__cs_bridge_path__` / `__cs_proc_path__` の有無で、
// これを焼き込むのは `Interpreter::exec_import`（#58 の `inject_class_var`）。

use {
    std::rc::Rc,
    crate::interpreter::{ClassValue, FnValue, Interpreter, OverloadSet, PtRef, Value},
};

/// `name` が、値を持つメンバー（フィールド・`const`・`static mut`）か。`x.name(..)` は、その値を読んで呼ぶ形になる。
pub(super) fn has_value_member(cls: &ClassValue, name: &str) -> bool {
    cls.field_index.contains_key(name) || cls.class_vars.contains_key(name) || cls.static_vars.contains_key(name)
}

impl Interpreter {
    /// クラスから読んだふつうのメソッド（`C.m`）の値: 束縛しない関数（多重定義なら全部の組）。
    pub(crate) fn unbound_methods(overloads: &[Rc<FnValue>]) -> Value {
        match overloads {
            [one] => Value::Function(PtRef::new(one.clone())),
            many => Value::OverloadedFn(PtRef::new(Rc::new(OverloadSet(many.to_vec())))),
        }
    }

    /// クラス変数（`static mut` / `const` のクラス変数）に入った**クラス**（フェーズ10 10-18）。
    ///
    /// メソッドが見つからなかったときだけ使う: `Outer.Inner()` / `self.Inner()` は Python では
    /// 「属性を読んで呼ぶ」なので、クラス変数に入れたクラス（`static mut Inner = Other`）を呼べるようにする。
    /// ⚠ クラスだけを対象にする。関数を入れたクラス変数をインスタンス経由で呼ぶと Python は `self` を
    ///   束縛する（束縛メソッド）ので、同じ扱いにすると意味が違ってしまう。
    pub(crate) fn class_var_class(cls: &ClassValue, name: &str) -> Option<Value> {
        let v = match cls.static_vars.get(name) {
            Some(cell) => cell.borrow().clone(),
            None => cls.class_vars.get(name)?.clone(),
        };
        matches!(v, Value::Class(_)).then_some(v)
    }

    /// クラスオブジェクトのメソッドを評価済み引数で呼ぶ（#63 で切り出し）。
    /// 呼び出し元は `eval_method_call_full` のみ。
    pub(crate) fn eval_class_method(
        &mut self,
        cls: Rc<ClassValue>,
        method_name: &str,
        mut evaled: Vec<(Option<String>, Value, bool)>,
    ) -> Result<Value, String> {
        // cs-dll static method dispatch
        if let Some(Value::Str(bp)) = cls.class_vars.get("__cs_bridge_path__") {
            let bp_path = std::path::PathBuf::from(&**bp);
            let class_name = cls.name.clone();
            let (param_types, ret_type) = crate::interpreter::cs_values::method_types(&cls, method_name);
            // ⚠ ブリッジが無ければエラー（6-2。以前はスタブの本体 `pass` へ落ちて黙って None を返した）
            let Some(bridge) = crate::interpreter::cs_dll_runtime::get_bridge(&bp_path) else {
                return Err(format!("RuntimeError: the C# bridge DLL is not loaded for '{class_name}'"));
            };
            {
                let arg_vals: Vec<Value> = evaled.into_iter().map(|(_, v, _)| v).collect();
                return crate::interpreter::cs_dll_runtime::call_static(
                    &bridge,
                    &class_name,
                    method_name,
                    &arg_vals,
                    &param_types,
                    ret_type.as_deref(),
                )
                .map_err(|e| crate::interpreter::cs_values::tag_error("CsDll", e));
            }
        }
        // cs-proc static method dispatch
        if let Some(Value::Str(pp)) = cls.class_vars.get("__cs_proc_path__") {
            let pp_path = std::path::PathBuf::from(&**pp);
            let class_name = cls.name.clone();
            let (_, ret_type) = crate::interpreter::cs_values::method_types(&cls, method_name);
            let arg_vals: Vec<Value> = evaled.into_iter().map(|(_, v, _)| v).collect();
            return crate::interpreter::cs_proc_runtime::call_static(
                &pp_path,
                &class_name,
                method_name,
                &arg_vals,
                ret_type.as_deref(),
            )
            .map_err(|e| crate::interpreter::cs_values::tag_error("CsProc", e));
        }

        // クラスオブジェクトに対するメソッド呼び出し: static / class_method のみ許可
        let Some(overloads) = self.lookup_method_in_class(&cls, method_name) else {
            // 組み込みの例外の `__init__`（`super().__init__(..)` の変換先・`ValueError.__init__(self, ..)`）。
            // 組み込みの例外は `__init__` を持たない（`make_error_class`）ので、ここで `args` を入れ直す（タスク 4-2）。
            if method_name == "__init__" && Self::in_exception_hierarchy(&cls) {
                if let Some((None, Value::Instance(inst), _)) = evaled.first() {
                    let inst = inst.clone();
                    let args = Self::exc_positional_args(&cls, &evaled[1..])?;
                    self.exc_set_args(&inst, args)?;
                    return Ok(Value::None);
                }
            }
            // `gen` メソッド（`C.items(obj)`・open_bugs.md の #93）
            if let Some(g) = cls.gen_methods.get(method_name) {
                return self.exec_generator_evaled(g.clone(), evaled, None, true);
            }
            // クラス変数（`static mut` / `const`）に入った呼べる値（関数・入れ子のクラス・10-18）: CPython と同じく**属性を読んで、
            // その値を呼ぶ**。クラスから読んだ関数は `self` を束縛しない。⚠ 以前はクラスだけを呼び、`static mut cb: function[..]` の
            // `F.cb(5)` は型検査を通ったあとで `has no method 'cb'` になっていた（open_bugs.md #152）。
            let class = Value::Class(PtRef::new(cls.clone()));
            return match self.get_attr_val(class, method_name, None) {
                Ok(callee) => self.call_value_evaled(callee, evaled, method_name, None, 0),
                Err(_) => Err(format!("AttributeError: class '{}' has no method '{method_name}'", cls.name)),
            };
        };
        // ⚠ アクセス制御（10-6）は実行時には見ない: クラスの外から `private:` の static メソッドを呼ぶ形は型検査のエラー
        //   （call_speed_plan.md 5-5）、名前が文字列の形は `getattr` などが先に止める（object_memory_plan.md 3-26・D-26）。

        if cls.static_method_names.contains(method_name) {
            return if overloads.len() == 1 {
                self.in_class_ctx(&cls, |me| me.exec_fn_evaled(overloads[0].clone(), &mut evaled, None, None))
            } else {
                self.in_class_ctx(&cls, |me| me.dispatch_overload_evaled(&overloads, evaled, None, true, None))
            };
        }

        if cls.class_method_names.contains(method_name) {
            // ⚠ `class_method` は**第 1 引数にクラス自身**を渡す（`self` の代わり）。
            let cls_val = Value::Class(crate::interpreter::PtRef::new(cls.clone()));
            let mut all_evaled: Vec<(Option<String>, Value, bool)> = vec![(None, cls_val, true)];
            all_evaled.extend(evaled);
            return if overloads.len() == 1 {
                self.in_class_ctx(&cls, |me| me.exec_fn_evaled(overloads[0].clone(), &mut all_evaled, None, None))
            } else {
                self.in_class_ctx(&cls, |me| me.dispatch_overload_evaled(&overloads, all_evaled, None, true, None))
            };
        }

        // ふつうのメソッドは束縛しない関数で、第 1 引数がインスタンス（`C.m(obj, ..)`・値として読んだ `C.m` を呼ぶのと同じ・
        // open_bugs.md の #93）
        self.call_value_evaled(Self::unbound_methods(&overloads), evaled, method_name, None, 0)
    }

    /// 静的メソッド・クラスメソッドを**そのクラスの文脈で**呼ぶ（フェーズ10 10-6）。
    ///
    /// 呼ばれた関数が `exec_fn_evaled` の入口で `class_call_ctx` を取り去って自分の文脈にする。
    /// 取られずに終わった（引数の数のエラーなどで関数に入らなかった）ときのために、戻りで元へ戻す。
    fn in_class_ctx(
        &mut self,
        cls: &Rc<ClassValue>,
        call: impl FnOnce(&mut Self) -> Result<Value, String>,
    ) -> Result<Value, String> {
        let prev = self.class_call_ctx.replace(cls.clone());
        let out = call(self);
        self.class_call_ctx = prev;
        out
    }
}
