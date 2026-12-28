// type_check/call_check/steps.rs — 呼び出しの検査の各段（`infer_call_inner` が順に呼ぶ）。

use super::*;

impl TypeChecker {
    /// 引数の型を順に推論する。戻り値は `(キーワード, 型)` の列と、`f(*xs)` / `f(**d)` で展開した要素・値の型。
    pub(super) fn infer_call_args(&mut self, args: &[CallArg]) -> (Vec<(Option<String>, InferredType)>, Vec<InferredType>) {
        let mut arg_data: Vec<(Option<String>, InferredType)> = Vec::new();
        // `f(*xs)` / `f(**d)` で並ぶ引数の型（展開した要素・値）。Python へ渡す値の検査（2-11）に使う
        let mut spread_elems: Vec<InferredType> = Vec::new();
        for arg in args.iter() {
            match arg {
                CallArg::Positional(e) => arg_data.push((None, self.infer(e))),
                CallArg::Keyword { name, value } => {
                    arg_data.push((Some(name.clone()), self.infer(value)))
                }
                // ★ `f(*xs)` / `f(**d)` — **展開後の個数は実行時に決まる**ので、
                //   ここでは「型は推論するが引数列には積まない」。個数検査は
                //   `has_spread_arg` を見て降りる（下記）。
                //   ⚠ 推論だけは必ず行う（式の中のエラーを見逃さないため）。
                CallArg::Spread(e) => {
                    let ty = self.infer(e);
                    self.check_spread_arg(&ty, false, e);
                    spread_elems.push(self.iter_element_type(&ty));
                }
                CallArg::KwSpread(e) => {
                    let ty = self.infer(e);
                    self.check_spread_arg(&ty, true, e);
                    if let InferredType::DictOf(_, v) | InferredType::PyDict(_, v) = &ty {
                        spread_elems.push((**v).clone());
                    }
                }
                // `f(... = *xs)`: `xs` の要素の型のリストとして登録する（`None` は何も渡さないのと同じなので外す）
                CallArg::VariadicSpread(e) => {
                    let ty = self.infer(e);
                    let elem = variadic::variadic_spread_elem(self, &ty, e);
                    arg_data.push((Some("...".to_string()), InferredType::ListOf(Box::new(elem))));
                }
                // 可変長引数: 各要素の型を推論し、リスト型として "..." キーで登録
                //
                // ⚠⚠ **以前は「全要素が同じ型のときだけ `list[T]`、混ざったら素の `list`」**
                //    だった。素の `list` は下流の可変長検査
                //    （`Some((_, IT::ListOf(elem_ty)))` で受ける）に**当たらない**ので、
                //    `f(... = 1, "s")` のように**型が混ざった瞬間に検査が消えて**いた
                //    （全部 `str` なら捕まるのに 1 つ混ぜると通る・実測。検体 `C15`）。
                //    ⇒ 根本原因②「要素型を捨てると何とでも適合する」がここに残っていた。
                // ⚠ 合成はコレクションリテラルと同じ `join_elem_types`（タスク 2.7）を使う。
                CallArg::Variadic(exprs) => {
                    let elem_types: Vec<InferredType> =
                        exprs.iter().map(|e| self.infer(e)).collect();
                    // ⚠⚠ **空のときは `ListOf(Never)`。素の `List` に倒さないこと**（タスク 8.4）。
                    //    素の `List` は下流の可変長検査（`Some((_, IT::ListOf(elem_ty)))` で
                    //    受ける）に**当たらない**ので、そこだけ検査が消える。空リテラルの
                    //    要素型を `Never`（⊥）にしたタスク 4.1 と同じ判断。
                    // ⚠ 現状この枝は**到達しない**。`parse_type_expr` ではなく呼び出し式の
                    //   パーサ（`parser/exprs.rs` の `... = ` の処理）が
                    //   「variadic argument `... = ...` requires at least one expression」で
                    //   空を弾いているため。**それでも素の `List` を置かない**のは、
                    //   パーサ側が緩んだときに「検査が静かに消える」形で露見するのを防ぐため。
                    let list_ty = if elem_types.is_empty() {
                        InferredType::ListOf(Box::new(InferredType::Never))
                    } else {
                        InferredType::ListOf(Box::new(self.join_elem_types(elem_types)))
                    };
                    arg_data.push((Some("...".to_string()), list_ty));
                }
            }
        }
        (arg_data, spread_elems)
    }

    /// Python の呼び先 `callee` へ、Arrow の list / dict / set をキャストせずに渡していないか（D-12・2-11）。
    pub(super) fn check_python_call_args(
        &mut self,
        callee: &str,
        args: &[CallArg],
        arg_data: &[(Option<String>, InferredType)],
        spread_elems: &[InferredType],
    ) {
        for (i, (key, ty)) in arg_data.iter().enumerate() {
            let context = match key {
                Some(k) => format!("keyword argument `{k}` of `{callee}`"),
                None => format!("argument {i} of `{callee}`"),
            };
            // エラーはその引数を指す（diagnostic_position_plan.md の 3-2）
            let at = Self::arg_expr(args, i).and_then(|e| e.anchor_span()).cloned();
            self.with_anchor(at, |c| c.check_no_arrow_collection_to_python(ty, context));
        }
        for ty in spread_elems {
            self.check_no_arrow_collection_to_python(ty, format!("an unpacked argument of `{callee}`"));
        }
    }

    /// 名前で決まる呼び先（`len` / `uint` / `new_type` のコンストラクタ）の引数を検査する。
    pub(super) fn check_named_call_args(&mut self, func: &Expr, args: &[CallArg], arg_data: &[(Option<String>, InferredType)]) {
        // ⚠ `len()` の引数は「大きさを持つ型」（タスク 7.4）。
        if let Expr::Ident { name, .. } = func {
            if name == "len" && self.lookup("len").is_some() {
                self.check_len_argument(arg_data, args);
            }
            // `uint(-1)` は負の数で `uint` を作る（open_bugs.md #62・静的なエラー。定数でなければ実行時の `OverflowError`）
            if name == "uint" && self.lookup("uint").is_some() && args.len() == 1 {
                if let Some(arg) = Self::arg_expr(args, 0) {
                    self.negative_into_uint(arg, &InferredType::UInt);
                }
            }
        }

        // ⚠ `new_type` のコンストラクタ引数（タスク 5.6・検体 `T3`）。
        if let Expr::Ident { name, .. } = func {
            if let Some(original) = self.registry.new_type_original(name).map(str::to_string) {
                self.check_new_type_arg(name, &original, arg_data, args);
            }
        }
    }

    /// ── AST 型解決層（#16）── Call 構造化注釈を焼く（arg_data・func_name はここで確定済み）。
    /// 呼び先＝シンボル参照（名前）、引数＝(型, 検査指示)。
    /// 検査指示（境界検査・点4 の畳み込み）: **直接関数呼び出し（単一シグネチャ・全引数が位置引数）**で、
    /// param が具象・arg が動的（`Any`/`Unresolved`）のとき `CheckBefore(param型)`。それ以外は保守的に `None`
    /// （overload・メソッド・キーワード/可変長・関数型変数などは次段で精緻化）。
    pub(super) fn annotate_call(
        &mut self,
        node_id: u32,
        func: &Expr,
        func_type: &InferredType,
        func_name: Option<&str>,
        method: Option<&(String, String)>,
        on_instance: bool,
        arg_data: &[(Option<String>, InferredType)],
    ) {
        // パラメータ型の取得（全引数が位置引数のときのみ・単一シグネチャに限る）。
        // overload・キーワード/可変長・関数{params:None}・静的メソッドは静的に param 型が一意でないため None。
        let positional_only = arg_data.iter().all(|(k, _)| k.is_none());
        let param_types: Option<Vec<Option<InferredType>>> = if !positional_only {
            None
        } else if let Some((cls, method_name)) = method {
            // インスタンスメソッド呼び出し: 単一シグネチャ・非 static のとき self(先頭)を除いて対応付け。
            // クラスから呼ぶ `C.m(obj, ..)` は第 1 引数が `self` なので対応がずれる
            if self.registry.is_static_method(cls, method_name)
                || (!on_instance && self.unbound_method_sigs(cls, method_name).is_some())
            {
                None
            } else {
                self.registry.class_methods(cls).and_then(|m| m.get(method_name)).and_then(|sigs| {
                    (sigs.len() == 1).then(|| {
                        sigs[0].params.iter().skip(1).map(|(_, t)| t.clone()).collect()
                    })
                })
            }
        } else if let IT::Function { params: Some(fn_params), .. } = func_type {
            // 関数型変数/パラメータ: シグネチャの各 param 型を使う。
            Some(fn_params.iter().map(|p| Some(p.ty.clone())).collect())
        } else if let Expr::Ident { name, .. } = func {
            // 直接グローバル関数呼び出し（単一シグネチャ）。
            self.visible_fn_sigs(name).and_then(|sigs| {
                (sigs.len() == 1)
                    .then(|| sigs[0].params.iter().map(|(_, t)| t.clone()).collect())
            })
        } else {
            None
        };

        let mut args_ann = Vec::with_capacity(arg_data.len());
        for (i, (_, arg_ty)) in arg_data.iter().enumerate() {
            let tid = self.annotations.intern(arg_ty.clone());
            let directive = match param_types.as_ref().and_then(|p| p.get(i)) {
                Some(Some(param_ty))
                    if is_specific_param(param_ty) && is_dynamic_arg(arg_ty) =>
                {
                    let ptid = self.annotations.intern(param_ty.clone());
                    crate::type_check::annotations::Directive::CheckBefore(ptid)
                }
                _ => crate::type_check::annotations::Directive::None,
            };
            args_ann.push(crate::type_check::annotations::ArgAnnotation { ty: tid, directive });
        }
        self.annotations.set_call(
            node_id,
            crate::type_check::annotations::CallInfo {
                callee: func_name.map(str::to_string),
                args: args_ann,
            },
        );
    }

    /// ★ 組み込み**関数**（`enumerate` / `zip`）の戻り値型。
    ///   ⚠⚠ **シャドウを先に見る**。`let enumerate = tagged` のように同名の変数や
    ///     関数が宣言されていればそちらが勝つ（`examples/basics/builtin_shadow.ar`）。
    ///     `lookup` を落とすとこの例題が壊れる（実際に踏んだ）。
    /// `spread` は、展開した引数の要素の型。
    pub(super) fn call_builtin_fn(
        &mut self,
        func: &Expr,
        args: &[CallArg],
        arg_data: &[(Option<String>, InferredType)],
        spread: &[InferredType],
    ) -> Option<InferredType> {
        if let Expr::Ident { name, .. } = func {
            if self.visible_fn_sigs(name).is_none() && self.lookup(name).is_none() {
                // `object()` は Arrow のコードからは呼べない（タスク 6-10 の決定・Python のコードの `object()` は CPython）。
                if name == "object" {
                    self.report_error(StaticTypeError { kind: TypeErrorKind::Call(CallError::ObjectCallInArrow), span: None });
                    return Some(InferredType::Unresolved);
                }
                // 引数は宣言（`builtins.ars`）の仮引数で検査する（`check_builtin_call`）。
                self.check_builtin_call(name, args, arg_data);
                self.check_builtin_operand_methods(name, arg_data, args);
                self.check_let_elements(name, args, arg_data);
                if let Some(ret) = self.builtin_fn_return(name, arg_data, args, spread) {
                    self.note_builtin_instance(func, args, &ret);
                    return Some(ret);
                }
            }
        }
        None
    }

    /// 呼び先の値の型が、仮引数の型を持たない（`function` / `Any` / `type`）なら、引数を呼ぶときに照らす呼び出しとして記録する
    /// （open_bugs.md の #200）。`member` は `obj.f(..)` の形（フィールドに入れた関数でありうる）。
    pub(super) fn note_untyped_call(&mut self, func: &Expr, func_type: &InferredType, member: bool, node_id: u32) {
        let held = member && matches!(func, Expr::Attr { node_id, .. } if self.annotations.is_held_call(*node_id));
        let read = held.then(|| self.infer_quietly(func));
        let ty = read.as_ref().unwrap_or(func_type);
        if matches!(ty, InferredType::Function { params: None, .. } | InferredType::Any | InferredType::TypeVal) {
            self.annotations.set_untyped_call(node_id);
        }
    }

    /// 関数の値・型の値（`int` など）の呼び出し。結果の型が決まれば返す（決まらなければ、呼び先の名前で調べる）。
    pub(super) fn call_value(
        &mut self,
        func_type: InferredType,
        func_name: Option<&str>,
        args: &[CallArg],
        arg_data: &[(Option<String>, InferredType)],
    ) -> Option<InferredType> {
        // 束縛メソッドが不変のレシーバを書き換える（`let c` の `let add = c.add` の後の `add(1)`・タスク 1-11）。
        // `c.add(1)` を直接書いたのと同じエラー。束縛すること自体はエラーにしない。
        if let InferredType::Function { mutates_immutable: Some(m), .. } = &func_type {
            let (method, root_name) = (**m).clone();
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Mutability(MutabilityError::MutatingMethodOnImmutable { method, root_name }),
                span: None,
            });
        }
        match func_type {
            InferredType::Function {
                params: Some(fn_params),
                return_type,
                ..
            } => {
                let fname = func_name.unwrap_or("<function>").to_string();
                let ret = *return_type;
                self.check_fn_type_call(&fname, args, arg_data, &fn_params);
                return Some(ret);
            }
            InferredType::Function { params: None, return_type, .. } => {
                return Some(*return_type);
            }
            InferredType::NamedInstance(_) | InferredType::GenericInstance { .. } => return self.call_instance(&func_type, args, arg_data),
            // ── 型値の呼び出し＝変換（タスク 2.4 / 決定 D-6）────────────────────
            //
            // ⚠⚠ **組み込み関数に静的な戻り値型が 1 つも無かった。**
            //      let s: str = float(n)    # 通っていた（結果が `Unresolved` だったため）
            //      let s: str = int("3")    # 同じ
            //    `Unresolved` は `type_matches_exact` の万能受容体なので、変換を経由した
            //    全ての義務が無効化されていた。これは **D-5（暗黙 `int → float` の廃止）の
            //    前提**で、受け皿の `float(n)` が無検査だと穴が閉じずに移動するだけになる。
            //
            // ⚠ **名前を新しく占有しない形で解く。** 大域の名前を占有する組み込みの登録（当時の
            //    `builtin_fns`・2026-09-30 に撤去し `builtins::GLOBAL_FNS` へ移した）に
            //    `len` 等を足す案は「グローバル名を占有して `let len = ...` が
            //    already declared になる」ため前任者が見送っており、実際に例題が
            //    `len` を変数名に使っている（実測 3 箇所）。
            //    ⇒ `int` / `float` / `str` / `bool` は**既に `TypeValOf` として登録済み**なので、
            //      「**型値を呼ぶとその型になる**」という一般規則を入れれば足りる。
            //      クラスの `C(..)` は別経路（`NamedInstance` を返す）。
            // ⚠ クラスの名前を書いた呼び出し（`C(..)`）は、呼び先の名前で調べる（呼び出しの意味がクラス・enum・protocol で違う）。
            //   名前でない呼び先（`Self(..)`・`cls(..)`・クラスを入れた変数）は下の `call_class_value`。
            InferredType::TypeValOf(ref inner) => {
                if matches!(
                    **inner,
                    InferredType::Int
                        | InferredType::UInt
                        | InferredType::Float
                        | InferredType::Str
                        | InferredType::Bytes
                        | InferredType::Bool
                        | InferredType::Complex
                ) {
                    self.check_builtin_operand_methods(&inner.to_string(), arg_data, args);
                    return Some((**inner).clone());
                }
                if let InferredType::NamedInstance(name) = &**inner {
                    if self.enum_members(name).is_some() {
                        self.report_error(StaticTypeError {
                            kind: TypeErrorKind::Call(CallError::EnumCalled { enum_name: name.clone() }),
                            span: None,
                        });
                        return Some((**inner).clone());
                    }
                }
                return self.call_class_value(inner, func_name, args, arg_data);
            }
            _ => {}
        }
        None
    }

    /// クラスの値（`Self`・`cls`・`let K = C` の `K`・`ks[0]`）の呼び出しを、そのクラスの名前を書いた呼び出し `C(..)` と同じに検査して
    /// 型を返す。クラスの名前を書いた呼び出しと、中のクラスが 1 つに決まらない値（trait・protocol）は `None`。
    ///
    /// ⚠ 以前はどの検査も通らず、`let s: str = cls("x")` も `K(1, 2)` も通った（open_bugs.md の #80・2026-12-23）
    fn call_class_value(
        &mut self,
        instance: &InferredType,
        func_name: Option<&str>,
        args: &[CallArg],
        arg_data: &[(Option<String>, InferredType)],
    ) -> Option<InferredType> {
        let class = match instance {
            InferredType::NamedInstance(c) => c.clone(),
            InferredType::GenericInstance { .. } => self.registry.instance_class(&instance.to_string())?.clone(),
            _ => return None,
        };
        if func_name == Some(class.as_str()) || !self.registry.is_known_class(&class) {
            return None;
        }
        self.call_type_name(&class, args, arg_data).map(|_| instance.clone())
    }

    /// Arrow のクラスのインスタンス（型 `ty`）を呼ぶ形（`obj(1)`）を、`__call__` のシグネチャで検査して戻り値の型を返す。`__call__` が
    /// 無ければ、実行時に必ず失敗するのでエラー。
    ///
    /// ⚠ 以前は引数も結果の型も見なかった（open_bugs.md #184・#194）
    fn call_instance(&mut self, ty: &InferredType, args: &[CallArg], arg_data: &[(Option<String>, InferredType)]) -> Option<InferredType> {
        if self.instance_lacks(ty, &["__call__"]) {
            self.report_error(StaticTypeError { kind: TypeErrorKind::Call(CallError::NotCallable { ty: ty.clone() }), span: None });
            return Some(InferredType::Unresolved);
        }
        let (class, subst) = self.class_and_subst(ty)?;
        if !self.registry.arrow_class_names().contains(&class) || self.registry.class_methods(&class)?.get("__call__").is_none() {
            return None;
        }
        self.check_instance_method_call(&class, "__call__", None, arg_data, args).map(|t| crate::type_check::type_subst::subst_type_params(&t, &subst))
    }

    /// クラス `cls_name` のメソッド（かクラス変数・フィールドの値）`method_name` の呼び出しを検査し、戻り値の型を返す。`recv` はレシーバが
    /// インスタンスのときの呼び先の式（`obj.m`）。クラスから呼ぶ形（`C.m(..)`）なら `None`。
    pub(super) fn call_class_method(
        &mut self,
        cls_name: &str,
        method_name: &str,
        recv: Option<&Expr>,
        args: &[CallArg],
        arg_data: &[(Option<String>, InferredType)],
        node_id: u32,
    ) -> InferredType {
        // クラス変数に入ったクラスを呼ぶ形（`Outer.Inner()` / `self.Inner()`・フェーズ10 10-18）。
        // 実行時もメソッドが無いときだけクラス変数のクラスを呼ぶ（`Interpreter::class_var_class`）。
        if !self.collect_class_method_sigs(cls_name).contains_key(method_name) {
            // クラス側のディスクリプタは `__get__` の戻り値を呼ぶ（タスク 1-12）。
            let member_ty = match self.class_descriptor(cls_name, method_name) {
                Some(d) => Some(d.read),
                None => self.declared_field_type_pub(cls_name, method_name),
            };
            match member_ty {
                Some(InferredType::TypeValOf(inner)) => {
                    if let InferredType::NamedInstance(c) = *inner {
                        return InferredType::NamedInstance(c);
                    }
                }
                // 関数を入れたフィールドを呼ぶ形（`self.f(x)`・python_builtins_plan.md のタスク 1-11）。
                // 実行時は「属性を読んで、その値を呼ぶ」。関数型で引数・戻り値を検査する。
                Some(InferredType::Function { params, return_type, .. }) => {
                    if let Some(fn_params) = params {
                        self.check_fn_type_call(&format!("{cls_name}.{method_name}"), args, arg_data, &fn_params);
                    }
                    return *return_type;
                }
                // 呼べない値を入れたフィールド（`self.n(1)` の `n: int`）は値を呼ぶのと同じエラー。
                Some(ty) => self.check_callable(&ty),
                None => {}
            }
        }
        // 今の Arrow から正しく呼べない C# のメソッド（コレクションを受け渡す など・2-1）
        if let Some((what, reason)) = self.registry.ffi_unsupported_method(cls_name, method_name) {
            let (what, reason) = (what.to_string(), reason.to_string());
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Call(CallError::FfiUnsupported {
                    what,
                    function: format!("{cls_name}.{method_name}"),
                    reason,
                }),
                span: None,
            });
        }
        // Python のクラスのメソッドの `@overload`（6-4）
        if let Some(ret) = self.select_py_method_overload(cls_name, method_name, args, arg_data) {
            return ret;
        }
        // self/cls is passed implicitly; check_self_type_params accounts for the +1
        let ret_ty = match recv {
            Some(_) => self.check_instance_method_call(cls_name, method_name, recv, arg_data, args),
            None => match self.check_unbound_method_call(cls_name, method_name, arg_data, args) {
                Some(ret) => ret,
                None => self.check_self_type_params(cls_name, method_name, arg_data, args),
            },
        };
        if recv.is_some() {
            self.mark_trivial_method_bind(cls_name, method_name, arg_data, args, node_id);
        }
        ret_ty.unwrap_or(InferredType::Unresolved)
    }

    /// 組み込みの例外は名前つき引数を取らない（`ValueError(msg="a")` は実行時の `TypeError`・open_bugs.md #194）。
    fn check_exception_keywords(&mut self, class: &str, args: &[CallArg], arg_data: &[(Option<String>, InferredType)]) {
        let own = self.registry.arrow_class_names().contains(&*self.registry.resolve(class));
        if own || Self::has_spread_arg(args) || !crate::builtin_names::is_builtin_exception(class) {
            return;
        }
        if let Some((i, name)) = arg_data.iter().enumerate().find_map(|(i, (k, _))| Some((i, k.clone()?))) {
            let kind = TypeErrorKind::Call(CallError::UnknownKeywordArg { func_name: class.to_string(), arg_name: name });
            self.report_error_at_opt(Self::arg_expr(args, i), StaticTypeError { kind, span: None });
        }
    }

    /// 名前 `fname` が protocol・クラスなら、その呼び出し（構築）を検査して型を返す。
    pub(super) fn call_type_name(&mut self, fname: &str, args: &[CallArg], arg_data: &[(Option<String>, InferredType)]) -> Option<InferredType> {
        if self.registry.is_protocol(fname) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Call(CallError::ProtocolInstantiation {
                    protocol_name: fname.to_string(),
                }),
                span: None,
            });
            return Some(InferredType::Protocol(fname.to_string(), Vec::new()));
        }
        if self.registry.is_known_class(fname) {
            // ── コンストラクタ引数の検査（0-5）─────────────────────────
            // `C(...)` は上の `check_call_args` では**必ず素通りする**。
            // あれは `fn_sigs` を引くが、クラス名は関数として登録されていないため。
            //
            // ⚠ 自前で仮引数列を組み立てないこと。**パーサが `__init__` を自動生成
            //    している**（`generate_auto_init_if_needed`。並びは
            //    `fn __init__(mut self, trait_field..., class_field...)`）ので、
            //    それは既に `class_method_sigs` に載っている。メソッド呼び出しと
            //    同じ経路へ流せば、並び（trait 由来が先・own が後）も自動的に
            //    実行時の `build_field_index` と一致する。
            // ⚠ `__init__` を持たないクラス（`new_type` ラッパ・組み込み例外）では
            //    `check_self_type_params` が早期 `None` を返すので何も報告されない。
            //
            // 外部言語のクラスも、スタブの `__init__` で検査する（ffi_value_exchange_plan.md 7-31・利用者の決定: 分かる範囲で
            // 検査し、静的に分からない部分は `Any`）。各ブリッジのスタブは実際のコンストラクタを書く: C# は公開の
            // コンストラクタごと（5-1）、Rust の構造体は `new` / 構造体リテラル、Python は `__init__`（7-27。基底が分からない
            // クラスは引数を問わない `*args, **kwargs`）、cpp の構造体はフィールドのレイアウト（7-31）、js-proc は利用者の `.ars`。
            // 引数の型が分からないところはスタブが `Any` と書く。`__init__` の無いスタブは検査しない（何も分からない）。
            // ⚠ 以前は外部言語のクラスをすべて除外していた（#27-a。当時の C# のスタブが `__init__` を引数 0 個で
            //   持っていたため。5-1 で公開のコンストラクタごとに書くようになっていた）。
            // Arrow から構築できない外部言語のクラス（private フィールドで `new` の無い Rust の構造体・2-5、中身の見えない
            // cpp の構造体・4-3）は、引数の数ではなく構築できないことをエラーにする。
            if let Some((what, reason)) = self.registry.ffi_unsupported_method(fname, "__init__") {
                let (what, reason) = (what.replace(" method", " constructor"), reason.to_string());
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::FfiUnsupported { what, function: format!("{fname}(...)"), reason }),
                    span: None,
                });
            } else {
                self.check_exception_keywords(fname, args, arg_data);
                self.check_self_type_params(fname, "__init__", arg_data, args);
            }
            return Some(InferredType::NamedInstance(fname.to_string()));
        }
        None
    }
}
