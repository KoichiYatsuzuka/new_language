// type_check/call_check/templates.rs — テンプレートの呼び出し: 型引数の代入・結果の型・引数の検査。

use super::*;

impl TypeChecker {
    /// テンプレートの実体化呼び出し（`f[int](…)` / `Box[int](…)`）の**引数型**を検査する。
    ///
    /// ⚠⚠ **ここが無いと実体化呼び出しは丸ごと素通りする。** `infer_call_inner` の
    /// `func_name` は `Expr::Ident` / `Expr::Attr` しか拾わず、`Expr::TemplateInstantiate` は
    /// `_ => None` に落ちる。そのため `check_call_args`（自由関数）も
    /// コンストラクタ検査も走らず、`Box[int]("s")` が静的にも実行時にも通っていた（実測）。
    ///
    /// 検査する型は**型引数で置換したもの**。置換しないとシグネチャ側が `T`
    /// （`NamedInstance("T")`）のままで、具体型の実引数と必ず食い違う。
    ///
    /// ⚠ 個数の不一致（型引数・実引数とも）は**ここでは報告しない**。どちらも実行時に
    /// `TemplateError` / `TypeError` で捕まるうえ、個数が合っていないと置換表が作れず
    /// 対応付け自体が嘘になる。⇒ 合っているときだけ型を見る。
    /// テンプレート実体化呼び出し `Base[T1, T2](args)` の**結果型**（タスク 2.1）。
    ///
    /// ⚠⚠ **以前はここが無く、呼び出し点は常に `Unresolved` を返していた。**
    /// `Unresolved` は `type_matches_exact` の万能受容体なので、
    ///
    /// ```text
    /// let x: int = Box[str]("s")      # 通っていた（int 変数に Box が入る）
    /// take(Box[str]("s"))             # take(let b: Box[int]) でも通っていた
    /// ```
    ///
    /// のように**下流の全義務が無効化**されていた。型引数は既に手元にあり
    /// （`check_template_call_args` が引数検査に使っている）、`GenericInstance` と
    /// `subst_type_params` も A-2 / 0-6 で揃っていたので、組んで返すだけでよかった。
    ///
    /// ⚠ 解釈できない型引数・個数不一致・オーバーロードは `Unresolved` に倒す
    /// （取りこぼす方へ。個数不一致は実行時の `TemplateError` が捕まえる）。
    /// 具体化の式（`Box[int]` / `m.Box[int]`）の**テンプレート名**（タスク 2-15）。
    ///
    /// ⚠ `m.Box[int]` は `m` が `import` したモジュールの名前空間で、`Box` をメンバーに持つときだけ
    ///   `Box` と読む。以前は識別子の形しか見ておらず、モジュールのテンプレートの具体化は
    ///   コンストラクタも結果の型も検査されなかった（型が `Unresolved` に落ちていた）。
    /// ⚠ レジストリは `import` の本体の宣言も**素の名前で**集めている（`m.Plain(..)` と同じ扱い）。
    /// 式がモジュール（の連鎖）を指していれば、その Arrow のモジュールの名前（CPython 準拠・2026-10-02）。
    ///
    /// - `a`（`import a.b` / `import a.b as a` の束縛）→ `a` / `a.b`
    /// - `a.b`（`a` がパッケージで、`a.b` がモジュール）→ `a.b`
    ///
    /// ⚠ 束縛が名前空間の型でなければ（同じ綴りのローカル変数など）モジュールとは見なさない。
    pub(in crate::type_check) fn module_path_of_expr(&self, expr: &Expr) -> Option<String> {
        match expr {
            Expr::Ident { name, .. } => {
                let is_ns = matches!(
                    self.lookup(name).map(|v| &v.ty),
                    Some(InferredType::Namespace(..) | InferredType::PyNamespace(..))
                );
                if !is_ns {
                    return None;
                }
                self.registry.scopes.module_of_alias(name).map(str::to_string)
            }
            Expr::Attr { object, attr, .. } => {
                let p = self.module_path_of_expr(object)?;
                let path = format!("{p}.{attr}");
                self.registry.scopes.is_module(&path).then_some(path)
            }
            _ => None,
        }
    }

    pub(in crate::type_check) fn template_base_name(&self, base: &Expr) -> Option<String> {
        // ⚠ 名前は今の文脈で修飾名へ引き直す（フェーズ10 10-8）。モジュールのテンプレートは
        //   `tags.Box` の名前で登録されている（`m.Box` は別名 `m` を引き直して `tags.Box`）。
        match base {
            Expr::Ident { name, .. } if self.state.is_local_template(name) => None,
            Expr::Ident { name, .. } => Some(self.registry.resolve(name).into_owned()),
            // `a.b.Box[int]`（`import a.b` は `a` を束縛する・CPython 準拠）。
            Expr::Attr { object, attr, .. } if self.module_path_of_expr(object).is_some() => {
                // 再エクスポートしたテンプレート（`wrapper.Box`）は宣言の名前（`core.Box`）まで引き直す（open_bugs.md の #81）
                self.module_path_of_expr(object).map(|p| self.registry.declared_name(&format!("{p}.{attr}")))
            }
            Expr::Attr { object, attr, .. } => {
                let Expr::Ident { name, .. } = object.as_ref() else { return None };
                match self.lookup(name).map(|v| &v.ty) {
                    Some(InferredType::Namespace(members, _, _)) if members.contains_key(attr) => {
                        Some(self.registry.scopes.module_member(name, attr).unwrap_or_else(|| attr.clone()))
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// 具体化の式（`Box[int](..)` / `ident[int](..)`）の結果の型（タスク 2.1 / 10-4）。
    ///
    /// ⚠⚠ **型引数で置き換えない**（タスク 10-4）。展開器が具体化ごとに普通の宣言（`ident[int]`）を
    ///   置くので、その宣言の型を読む。以前はテンプレートの宣言を型引数で置き換えて読んでいた
    ///   （単相化と同じことを型検査だけで別にやっていた）。
    /// ⚠ クラスの具体化は `GenericInstance`（型の表現。メンバーは `instance_class` で具体クラスから引く）。
    /// ⚠ 具体化が無い（テンプレートの本体の中の `ident[T](x)`・型変数のまま）ときは `Unresolved`。
    pub(super) fn template_call_result_type(&self, base_name: &str, type_args: &[String]) -> InferredType {
        let Some(tparams) = self.registry.template_params(base_name) else {
            return InferredType::Unresolved; // テンプレートでない名前
        };
        if tparams.len() != type_args.len() {
            return InferredType::Unresolved; // 個数不一致（展開時の TemplateError）
        }
        if self.registry.is_known_class(base_name) {
            let mut args = Vec::with_capacity(type_args.len());
            for a in type_args {
                match InferredType::from_ann(a) {
                    Some(t) if !matches!(t, InferredType::Unresolved) => args.push(t),
                    // 未知の綴りが 1 つでも混ざったら全体を諦める（嘘の型を作らない）
                    _ => return InferredType::Unresolved,
                }
            }
            return InferredType::GenericInstance { name: base_name.to_string(), args };
        }
        // テンプレート関数 → 具体化した関数の宣言の戻り値型
        let inst = crate::template_subst::instance_name(base_name, type_args);
        match self.visible_fn_sigs(&inst) {
            // ⚠ オーバーロードは実引数で決まるのでここでは決めない
            Some(sigs) if sigs.len() == 1 => {
                sigs[0].return_type.clone().unwrap_or(InferredType::Unresolved)
            }
            _ => InferredType::Unresolved,
        }
    }

    pub(super) fn check_template_call_args(
        &mut self,
        base_name: &str,
        type_args: &[String],
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
    ) {
        if self.registry.template_params(base_name).is_none() {
            return; // テンプレートでない名前（実行時に別のエラーになる）
        }
        // ⚠ 展開（`*xs` / `**d`）があると位置で対応づけられない（`check_call_args` と同じ）。個数・型の検査を降りる
        if Self::has_spread_arg(args) {
            return;
        }
        // ⚠⚠ **具体化した宣言のシグネチャで検査する**（タスク 10-4）。型引数で置き換えない。
        //   具体化が無い（テンプレートの本体の中・型変数のまま、型引数の個数違い）なら見送る
        //   （具体化した本体の側で検査される・個数違いは展開時のエラー）。
        let inst = crate::template_subst::instance_name(base_name, type_args);
        // ⚠ 実引数の個数（名前つき引数を含む・可変長の `... = ..` を除く）が合わないときは、型の対応付けをせず個数のエラーにする。
        let normal: Vec<_> = arg_data
            .iter()
            .filter(|(k, _)| k.as_deref() != Some("..."))
            .collect();
        // シグネチャを引く。クラスなら自動生成された `__init__`（`self` が先頭）。
        let (candidates, implicit) = if self.registry.is_known_class(&inst) {
            match self
                .registry
                .class_methods(&inst)
                .and_then(|m| m.get("__init__"))
            {
                Some(sigs) => (sigs.clone(), 1usize),
                None => return, // `__init__` が無い（`new_type` ラッパ等）
            }
        } else {
            match self.visible_fn_sigs(&inst) {
                Some(sigs) => (sigs.clone(), 0usize),
                None => return,
            }
        };
        // ⚠⚠ **オーバーロードは個数で絞る**（`check_self_type_params` と同じ規約）。
        //    以前は `sigs.len() == 1` でしか検査せず、`__init__` が 2 つあるだけで
        //    `Box[int]("wrong")` が素通りしていた（実測）。
        //    絞って 1 本に決まらないときだけ見送る。
        // ⚠ 個数は普通のクラス・関数と同じく「必須の数以上・全部の数以下」で見る。以前は全部の数とちょうど同じものだけを
        //   拾い、合う候補が無いと黙って見送ったので、`Box[int]()` が実行時の `TypeError` まで通り、既定値を省いた呼び出しの
        //   型も照らさなかった（open_bugs.md の #47）
        let count = normal.len() + implicit;
        let matching: Vec<&FnSig> = candidates
            .iter()
            .filter(|s| count >= s.required_count && (s.accepts_extra_positional() || count <= s.params.len()))
            .collect();
        if matching.is_empty() {
            let func_name = if implicit == 1 { format!("{inst}.__init__") } else { inst.clone() };
            let kind = if candidates.len() == 1 {
                TypeErrorKind::Call(CallError::CallArgCountMismatch {
                    func_name,
                    expected_min: candidates[0].required_count.saturating_sub(implicit),
                    expected_max: candidates[0].params.len().saturating_sub(implicit),
                    got: normal.len(),
                    keyword_variadic: candidates[0].keyword_variadic(),
                })
            } else {
                TypeErrorKind::Call(CallError::NoMatchingOverload {
                    func_name,
                    got: normal.len(),
                    available: candidates.iter().map(|s| s.params.len().saturating_sub(implicit)).collect(),
                })
            };
            self.report_error(StaticTypeError { kind, span: None });
            return;
        }
        // 引数の名前が合わない候補を除く（open_bugs.md #194）
        let keys: Vec<Option<&str>> = normal.iter().map(|(k, _)| k.as_deref()).collect();
        let exprs: Vec<Option<&Expr>> = (0..normal.len()).map(|i| Self::arg_expr(args, i)).collect();
        let shown = if implicit == 1 { format!("{inst}.__init__") } else { inst.clone() };
        let matching = self.sigs_with_arg_names(&shown, matching.into_iter().cloned().collect(), implicit, &keys, &exprs);
        let variadic = arg_data.iter().find(|(k, _)| k.as_deref() == Some("..."));
        let matching = variadic::sigs_taking_variadic(self, &shown, matching, variadic.is_some(), args);
        let [sig] = &matching[..] else { return };
        variadic::check_variadic_elems(self, &shown, sig, variadic, args);
        let mut positional_idx = 0usize;
        for (arg_i, (key, arg_ty)) in normal.into_iter().enumerate() {
            let param_idx = match key {
                // キーワード引数は名前で引く（位置で数えると別の仮引数を見る）。
                Some(kw) => match sig.params.iter().position(|(n, _)| n == kw) {
                    Some(i) => i,
                    None => continue,
                },
                None => {
                    let i = positional_idx + implicit;
                    positional_idx += 1;
                    i
                }
            };
            let Some((_, Some(declared))) = sig.params.get(param_idx) else {
                continue;
            };
            let expected = declared.clone();
            // ⚠ protocol 期待型は適合検査へ回す（`check_expected` の doc）。
            let mutable = sig.param_mutable.get(param_idx).copied().unwrap_or(false);
            let ctx = format!("argument to `{inst}`");
            // `new_type` の値（`Meter`）は値の部分を渡す（D-17・2-9）
            // `let` 仮引数は `__cast__[T]` を持つクラスのインスタンスも受ける（関数と同じ・open_bugs.md #15）
            if !self.check_expected_param(arg_ty, &expected, mutable, &ctx)
                && !self.accept_as_base_arg(Self::arg_expr(args, arg_i), arg_ty, &expected, mutable)
            {
                self.report_error_at_opt(Self::arg_expr(args, arg_i), StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::CallArgTypeMismatch {
                        func_name: inst.clone(),
                        param_index: param_idx.saturating_sub(implicit),
                        expected,
                        got: arg_ty.clone(),
                    }),
                    span: None,
                });
            } else {
                self.mark_arg_cast(Self::arg_expr(args, arg_i), arg_ty, &expected, mutable);
            }
        }
    }
}
