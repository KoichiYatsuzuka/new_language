// type_check/infer/fn_types.rs — 関数・束縛メソッドを値として読んだときの型。

use super::*;

impl TypeChecker {
    /// 名前 `name` で今見える関数のシグネチャ（入れ子の関数を先に引き、無ければ最上位の関数・name_scope_plan.md の 1-7）。
    ///
    /// ⚠ 検査器から関数のシグネチャを名前で引くときは**必ずこれを使う**。レジストリの `fn_sigs` には入れ子の関数が無い。
    pub(in crate::type_check) fn visible_fn_sigs(&self, name: &str) -> Option<&Vec<crate::type_check::types::FnSig>> {
        if self.local_value_hides(name) {
            return None;
        }
        // 入れ子のテンプレートは、型引数を書くまでシグネチャが無い
        self.state.lookup_local_fn(name).or_else(|| self.registry.fn_sigs(name)).filter(|sigs| !sigs.is_empty())
    }

    /// 名前 `name` が、今の位置ではローカルの値（仮引数・ローカル変数）を指すか。指すなら、同じ名前の最上位の関数・テンプレート・クラス・
    /// `new_type`・組み込みは見えない（入れ子の関数は値でなく関数として引くので偽）。
    ///
    /// ⚠ 以前は最上位の関数が仮引数に隠れることを見ていなかったので、`fn call(let f: function[let int]->int): return f(1)` の `f(1)` が、
    ///   最上位に `fn f(let x: int, let y: int)` があると `'f' takes 2 argument(s) but 1 were given` になった（open_bugs.md の #84・2026-12-23）
    pub(in crate::type_check) fn local_value_hides(&self, name: &str) -> bool {
        self.state.lookup_depth(name).is_some_and(|d| d > 0) && self.state.lookup_local_fn(name).is_none()
    }

    /// 名前が関数を指すとき、その**関数値としての型**（タスク 2.2）。
    ///
    /// ⚠ `Expr::Ident` は変数スコープだけを引いていたので、`fn` を名前で参照した値の型が
    /// `Unresolved` になっていた。情報は `fn_sigs`（引数・戻り値）に揃っている。
    ///
    /// ⚠ **オーバーロードは `None` に倒す。** 関数値としては型が 1 つに決まらず、
    /// ここで 1 本を選ぶと嘘になる（呼び出し点は `check_call_args` が個数と型で解決する）。
    /// ⚠ **テンプレート関数も `None`。** 型引数が決まらないとシグネチャが定まらない
    /// （`f[int]` の形は `Expr::TemplateInstantiate` が扱う）。
    pub(in crate::type_check) fn fn_value_type(&self, name: &str) -> Option<InferredType> {
        if self
            .registry
            .template_params(name)
            .is_some_and(|p| !p.is_empty())
        {
            return None;
        }
        let sigs = self.visible_fn_sigs(name)?;
        if sigs.len() != 1 {
            return None; // オーバーロード
        }
        Self::fn_type_of_sig(&sigs[0], 0)
    }

    /// 名前 `name`（`m.f` の形も）が、テンプレートの `fn` / `gen` か（クラスは含まない）。
    pub(in crate::type_check) fn is_template_fn(&self, name: &str) -> bool {
        self.registry.template_params(name).is_some_and(|p| !p.is_empty()) && self.visible_fn_sigs(name).is_some()
    }

    /// 名前 `name` が、型引数を取らない関数・クラスか（`f[int](1)` は実行時に必ず `TemplateError`・open_bugs.md #193）。
    fn takes_no_type_args(&self, name: &str) -> bool {
        if self.registry.template_params(name).is_some_and(|p| !p.is_empty()) || self.is_template_fn(name) {
            return false;
        }
        self.visible_fn_sigs(name).is_some() || self.registry.arrow_class_names().contains(&*self.registry.resolve(name))
    }

    /// シグネチャの**関数値としての型**（先頭の `skip` 個の仮引数を除く・束縛メソッドは `self` の 1 個）。
    pub(in crate::type_check) fn fn_type_of_sig(sig: &crate::type_check::types::FnSig, skip: usize) -> Option<InferredType> {
        // ⚠⚠ **可変長パラメータを持つ関数は型を作らない。** `FnTypeParam` は
        //    「個数が固定の引数列」しか表せないので、`f(... = 1, 2, 3)` を正しく検査できず
        //    `takes 0 argument(s) but 1 were given` という**嘘のエラー**になる（実測）。
        //    `resolve.rs` の `has_open_arity` と同じ理由・同じ判断。
        if sig.variadic_type.is_some() {
            return None;
        }
        let params = sig
            .params
            .iter()
            .zip(sig.param_mutable.iter())
            .enumerate()
            .skip(skip)
            .map(|(i, ((pname, pty), pmut))| crate::type_check::types::FnTypeParam {
                name: pname.clone(),
                mutable: *pmut,
                // 注釈が無い仮引数は `Any`（`from_ann` 経路と同じ既定）。
                ty: pty.clone().unwrap_or(InferredType::Any),
                // 名前でしか渡せない仮引数を持つ Python の関数（`def f(a=1, *, b)`）は、どれが必須かを個数でしか持たないので、必須と言わない
                has_default: i >= sig.required_count || !sig.variadic_keyword_only && sig.required_count < sig.params.len(),
            })
            .collect();
        Some(InferredType::Function {
            params: Some(params),
            return_type: Box::new(sig.return_type.clone().unwrap_or(InferredType::Any)),
            mutates_immutable: None,
        })
    }

    /// `obj.method` を**値として**読んだときの型（束縛メソッド・python_builtins_plan.md のタスク 1-11）。
    ///
    /// - クラスのメソッド: 多重定義が 1 つなら `self` を除いたシグネチャの関数型（型引数は置換する）、
    ///   多重定義・可変長ならシグネチャ未確定の関数型（`function`）
    /// - 組み込みの値のメソッド（`xs.append`）: シグネチャ未確定の関数型。戻り値は分かるものだけ
    /// - **レシーバが不変**（パスの根が `let` / `freeze`）で、メソッドがレシーバを書き換える（`mut self` /
    ///   `MUTATING_COLLECTION_METHODS`）なら `mutates_immutable` を付ける。呼ぶと `MutatingMethodOnImmutable`
    ///   （`c.add(1)` と同じエラー）。束縛すること自体はエラーにしない
    /// - クラスの値から読む `C.m` は [`Self::class_function_type`]
    pub(super) fn bound_method_type(
        &mut self,
        object: &Expr,
        obj_ty: &InferredType,
        attr: &str,
        class_subst: Option<&(String, std::collections::HashMap<String, InferredType>)>,
    ) -> Option<InferredType> {
        // ⚠ 要るときだけ引く（`path_is_mutable` は経路の `const` を見るので `&mut self`）。
        let immutable_root = |this: &mut Self| {
            (this.path_is_mutable(object) == Some(false))
                .then(|| Self::path_root_ident(object).unwrap_or("").to_string())
        };
        let kinds = crate::type_check::builtin_method_types::builtin_method_kinds(obj_ty);
        if !kinds.is_empty() {
            if !kinds.iter().any(|k| crate::type_check::names::is_builtin_value_method(k, attr)) {
                return None;
            }
            let mutates = Self::MUTATING_COLLECTION_METHODS.contains(&attr)
                && !matches!(obj_ty, InferredType::Str | InferredType::IteratorOf(_));
            return Some(InferredType::Function {
                params: None,
                return_type: Box::new(
                    // ⚠ 引数はまだ無い（束縛メソッドの値）。引数で型が決まるメソッド（`get` など）は分からない。
                    crate::type_check::builtin_method_types::builtin_collection_method_return(obj_ty, attr, &[]).unwrap_or(InferredType::Unresolved),
                ),
                mutates_immutable: if mutates {
                    immutable_root(self).map(|root| Box::new((attr.to_string(), root)))
                } else {
                    None
                },
            });
        }
        if matches!(obj_ty, InferredType::TypeValOf(_)) {
            return self.class_function_type(&class_subst?.0, attr);
        }
        let (class, map) = class_subst?;
        let sigs = self.collect_class_method_sigs(class).remove(attr)?;
        if self.registry.is_static_method(class, attr) {
            return None;
        }
        let skip = usize::from(sigs[0].params.first().is_some_and(|(n, _)| n == "self"));
        let ty = match sigs.as_slice() {
            [sig] => Self::fn_type_of_sig(sig, skip),
            _ => None,
        }
        .map(|t| {
            // `Self` はレシーバのクラス（直接の呼び出しの結果と同じ・`methods.rs`）
            crate::type_check::type_subst::subst_type_params(&t, map)
        })
        .unwrap_or(InferredType::Function {
            params: None,
            return_type: Box::new(InferredType::Unresolved),
            mutates_immutable: None,
        });
        let mutates = Self::all_sigs_mutate_self(&sigs);
        Some(match ty {
            InferredType::Function { params, return_type, .. } => InferredType::Function {
                params,
                return_type,
                mutates_immutable: if mutates {
                    immutable_root(self).map(|root| Box::new((attr.to_string(), root)))
                } else {
                    None
                },
            },
            other => other,
        })
    }

    /// クラス・trait `name` の名前から呼べるメソッドのシグネチャ（trait は宣言したもの・open_bugs.md #94）。
    pub(in crate::type_check) fn methods_by_name(&self, name: &str) -> std::collections::HashMap<String, Vec<crate::type_check::types::FnSig>> {
        match self.registry.trait_methods(name) {
            Some(methods) => methods.clone(),
            None => self.collect_class_method_sigs(name),
        }
    }

    /// クラスの値から読んだ関数 `C.m` の型: `class_method` は `cls` を除いた仮引数（クラスを束縛した値になる）、`static` はそのまま、
    /// ふつうのメソッドは第 1 引数が `C` の関数（束縛しない）。多重定義・可変長はシグネチャ未確定の関数型。Python のクラスは対象外。
    ///
    /// ⚠ 以前は `Unresolved` で、`let h = C.add` のあとの `h("x")` も `let f: function[let int]->str = C.add` も検査を通っていた
    ///   （open_bugs.md の #82・2026-12-23）
    fn class_function_type(&self, class: &str, attr: &str) -> Option<InferredType> {
        if self.registry.is_cpython_class(class) {
            return None;
        }
        let sigs = self.methods_by_name(class).remove(attr)?;
        let unknown = InferredType::Function { params: None, return_type: Box::new(InferredType::Unresolved), mutates_immutable: None };
        let [sig] = sigs.as_slice() else { return Some(unknown) };
        let class_method = self.registry.is_class_method(class, attr);
        let mut ty = Self::fn_type_of_sig(sig, usize::from(class_method));
        if let (false, false, Some(InferredType::Function { params: Some(ps), .. })) =
            (class_method, self.registry.is_static_method(class, attr), &mut ty)
        {
            if let Some(receiver) = ps.first_mut() {
                receiver.ty = Self::instance_type_of(class);
            }
        }
        let map = crate::type_check::type_subst::self_subst(Self::instance_type_of(class));
        Some(ty.map(|t| crate::type_check::type_subst::subst_type_params(&t, &map)).unwrap_or(unknown))
    }

    /// `Box[int]` を**呼び出さずに**値として使う形（`let c = Box[int]` 等）。
    /// ⚠ 呼び出し `Box[int](..)` の結果型は `template_call_result_type`（タスク 2.1）。
    ///    こちらは**型値**なので、素のクラス名 `C` が `TypeValOf(NamedInstance("C"))`
    ///    になるのと揃えて `TypeValOf(GenericInstance{..})` を返す。
    pub(super) fn infer_template_value(&mut self, base: &Expr, type_args: &[String]) -> InferredType {
        // 入れ子のテンプレートの本体の中の `inner[T](x)`（型変数のまま）。型は、具体化した関数の中で決まる
        if matches!(base, Expr::Ident { name, .. } if self.state.is_local_template(name)) {
            return InferredType::Unresolved;
        }
        self.walk_template_base(base);
        // `m.Box[int]` も `Box` と読む（タスク 2-15・`template_base_name` の doc）。
        let Some(name) = self.template_base_name(base) else {
            return InferredType::Unresolved;
        };
        let name = name.to_string();
        if self.takes_no_type_args(&name) {
            let kind = TypeErrorKind::Call(CallError::MethodTypeArgs { method: name, args: type_args.to_vec(), params: 0, constraints: Vec::new() });
            self.report_error(StaticTypeError { kind, span: None });
            return InferredType::Unresolved;
        }
        if !self.registry.is_known_class(name.as_str()) {
            // テンプレート関数の具体化（`let f = tid[int]`）: 展開器が置いた宣言 `tid[int]` の関数の型。以前は型が決まらず、
            // `f("a")` も `let s: str = f(3)` も検査を通っていた（open_bugs.md の #81）。
            return self.fn_value_type(&crate::template_subst::instance_name(&name, type_args)).unwrap_or(InferredType::Unresolved);
        }
        let Some(tparams) = self.registry.template_params(name.as_str()) else {
            return InferredType::Unresolved;
        };
        if tparams.len() != type_args.len() {
            return InferredType::Unresolved;
        }
        let mut args = Vec::with_capacity(type_args.len());
        for a in type_args {
            match InferredType::from_ann(a) {
                Some(t) if !matches!(t, InferredType::Unresolved) => args.push(t),
                _ => return InferredType::Unresolved,
            }
        }
        InferredType::TypeValOf(Box::new(InferredType::GenericInstance {
            name: name.clone(),
            args,
        }))
    }
}
