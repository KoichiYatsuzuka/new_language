// stmt/check/functions.rs — 関数・ジェネレータの定義の検査: 仮引数・既定値・戻り値・ブロック式の値。

use super::*;

impl TypeChecker {
    /// 仮引数の**既定値**の型を、その仮引数の宣言型と突き合わせる（0-12）。
    ///
    /// ⚠⚠ 既定値の式は**推論すらされていなかった**。`check_fn_def` は注釈の有無しか見ず
    /// `param.default` に触れず、`declare_param` も無視していたため
    /// `fn f(let n: int = "wrong")` が静的にも実行時にも通っていた（実測）。
    ///
    /// ⚠ 可変長パラメータは既定値を持てない（パーサが弾く）ので対象外。
    fn check_param_defaults(&mut self, func_name: &str, params: &[Param]) {
        for p in params {
            let Some(expr) = &p.default else { continue };
            // ⚠ 推論は**必ず行う**（注釈が無くても）。注釈テーブルへ焼くため。
            let got = self.infer(expr);
            let Some(declared) = p.type_ann.as_deref().and_then(InferredType::from_ann).map(|t| self.resolve_self_type(t)) else {
                continue; // 注釈なし／解釈できない綴り（欠落は別途 `MissingParamTypeAnn`）
            };
            if matches!(declared, InferredType::Unresolved | InferredType::Any)
                || self.mentions_type_param(&declared)
            {
                continue;
            }
            let ctx = format!("default value of `{}` of `{func_name}`", p.name);
            // 既定値がリストのリテラル・内包なら、作る配列の種類を仮引数の型で決める（2-4 の ②）
            crate::type_check::infer::note_list_kind(expr, &declared);
            // ⚠ `mut` 引数でも既定値は**呼び元の記憶域ではない**ので拡大を許してよい
            //    （write-back の相手が居ない）。
            // 不一致は既定値の式を指す（3-3）。
            if self.negative_into_uint(expr, &declared)
                || self.with_anchor_at(expr, |c| c.check_expected(&got, &declared, false, &ctx))
            {
                continue;
            }
            self.report_error_at(expr, StaticTypeError {
                kind: TypeErrorKind::ParamDefaultTypeMismatch {
                    func_name: func_name.to_string(),
                    param_name: p.name.clone(),
                    expected: declared,
                    got,
                },
                span: None,
            });
        }
    }

    /// `return <値>` の型を、宣言された戻り値型と突き合わせる（0-3）。
    ///
    /// ⚠ 宣言が無い / 解決できない関数では何もしない。戻り値注釈そのものが無い場合は
    /// `MissingReturnTypeAnn` が別途出るので、ここで二重に鳴らさない。
    pub(in crate::type_check) fn check_return_type(&mut self, got: &InferredType) {
        let Some(expected) = self.state.current_fn_return().cloned() else {
            return;
        };
        if matches!(expected, InferredType::Unresolved | InferredType::Any) {
            return;
        }
        // ⚠ テンプレート型変数を含む戻り値型は検査しない（`mentions_type_param` の doc）。
        if self.mentions_type_param(&expected) {
            return;
        }
        let func_name = self.state.current_fn().unwrap_or("<fn>").to_string();
        // ⚠ 単相化したクラス（`Box[int]`）のメソッドは**どの具体化か**を名乗る（タスク 2-8 段階 2）。
        //   同じテンプレートの具体化ごとに合否が違う（`Box[int].half` だけがエラー）ので、
        //   メソッド名だけでは直す場所が分からない。⚠ `current_fn` そのものは変えない
        //   （`__init__` の判定に使われている）。
        let func_name = match self.state.current_class() {
            Some(cls) if cls.contains('[') => format!("{cls}.{func_name}"),
            _ => func_name,
        };
        // ⚠ protocol 期待型は適合検査へ回す（`check_expected` の doc）。
        let ctx = format!("return value of `{func_name}`");
        if self.check_expected(got, &expected, false, &ctx) {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::ReturnTypeMismatch {
                func_name,
                expected,
                got: got.clone(),
            },
            span: None,
        });
    }

    /// `block_return` / `loop_yield` / `yield` の値を、囲み構文が宣言した型と照合する
    /// （タスク 5.2・検体 `X1`〜`X4` / `C8`）。
    ///
    /// ⚠⚠ **3 つとも「値を囲み構文へ渡す」同じ義務**なので 1 本にした。地点ごとに
    /// 書き分けると、`block_return` だけ直して `loop_yield` が漏れる形になる
    /// （実際に 3 地点とも別々に無検査だった）。
    ///
    /// `expected` が `None` のとき（注釈なし・解決できない注釈・囲みが無い）は照合しない。`value` は値の式（`new_type` の値は
    /// 値の部分を渡すフラグを付ける・object_memory_plan.md 2-9）。
    pub(super) fn check_block_expr_value(
        &mut self,
        value: &Expr,
        got: &InferredType,
        expected: Option<InferredType>,
        keyword: &'static str,
        span: Option<Span>,
    ) {
        let Some(expected) = expected else { return };
        // ⚠ テンプレート型変数を含む型は具体型と突き合わせられない（`mentions_type_param`）。
        if self.mentions_type_param(&expected) {
            return;
        }
        // ⚠ protocol 期待型は適合検査へ回す（`check_expected` の doc）。
        let ctx = format!("value of `{keyword}`");
        // `new_type` の値（`Meter`）は値の部分を渡す（D-17・2-9）
        self.note_maybe_base(value, got, &expected, false);
        if self.negative_into_uint(value, &expected)
            || self.check_expected(got, &expected, false, &ctx)
            || self.accept_as_base(value, got, &expected)
        {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::BlockExprValueMismatch {
                keyword: keyword.to_string(),
                expected,
                got: got.clone(),
            },
            span,
        });
    }

    /// 宣言した戻り値の型 `ret` が、本体の終わりに届いたときの `None` を受けないか（open_bugs.md #35）。`None` / `Option[T]` /
    /// `None` を含む `Union` / `Any` / 解決できない型 / テンプレートの型変数を含む型（具体化した本体で検査する）は受ける。
    pub(in crate::type_check) fn return_needs_value(&self, ret: &InferredType) -> bool {
        !matches!(ret, InferredType::Unresolved | InferredType::Any | InferredType::None)
            && !self.mentions_type_param(ret)
            && !self.types_compatible(&InferredType::None, ret, crate::type_check::type_utils::Site::Other)
    }

    /// 関数定義を型検査する。パラメータ・戻り値の注釈欠落や交差型を診断し、
    /// パラメータをスコープに束縛して本体を検査する。`dep`: 依存型を消した後に残した前提条件（[`Self::check_precondition`]）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn check_fn_def(
        &mut self,
        name: &str,
        params: &[Param],
        return_type: Option<&str>,
        body: &[Stmt],
        decorators: &[Expr],
        template_params: &[crate::ast::TemplateParam],
        dep: Option<&crate::ast::DepSig>,
    ) {
        // `return` の抜け（#35）は本体を検査した後で報告するので、関数の定義の位置を控える
        let return_span = self.fallback_span();
        if !decorators.is_empty() {
            let ret = return_type.and_then(InferredType::from_ann).map(|t| self.registry.resolve_protocol_ann(t));
            let sig = self.resolve_self_in_sig(self.registry.sig_of(params, ret));
            // テンプレートの関数は、型変数を積んでおく（型変数を含む型は突き合わせない・具体化した関数で検査する）
            let saved = self.state.push_type_params(template_params.iter().map(|p| p.name.clone()));
            self.check_decorators(decorators, DecoratorTarget::function(name, &sig));
            self.state.pop_type_params(saved);
        }
        self.check_params_annotated(name, params);
        match return_type {
            // 純粋メタ関数の戻り値の型は省略できる（ファクトリ・補助の関数）
            None if self.meta.is_some() => {}
            None => self.report_error(StaticTypeError {
                kind: TypeErrorKind::Annotation(AnnotationError::MissingReturnTypeAnn { func_name: name.to_string() }),
                span: None,
            }),
            Some(rt) if self.registry.is_protocol(rt) => {
                self.report_warning(StaticTypeWarning {
                    kind: TypeWarningKind::ProtocolReturnType {
                        func_name: name.to_string(),
                        protocol_name: rt.to_string(),
                    },
                    span: None,
                });
            }
            Some(_) => {}
        }
        // ⚠⚠ **関数名は関数値としての型で宣言する**（タスク 2.2）。
        //    以前は `Unresolved` で宣言していたため、`fn` を名前で参照した値の型が
        //    `Unresolved` になり、`type_matches_exact` の万能受容体として
        //      let x: int = wrong                       # int 変数に関数が入る
        //      let f: function[int]->int = takes_str    # シグネチャ違いが通る
        //    が黙って通っていた。引数・戻り値は `fn_sigs` に揃っている。
        //    ⚠ `fn_value_type` が `None` を返す場合（オーバーロード・テンプレート関数）は
        //    従来どおり `Unresolved`。関数値としての型が 1 つに決まらないため。
        // ⚠ 関数・ブロックの中のデコレータつきの `fn` は、定義の後で束縛する（`nested_decorators.rs`・open_bugs.md #151）ので、本体からは
        //    自分の名前が見えない。本体の検査の後で宣言する。
        let bound_after = !decorators.is_empty() && self.state.scope_depth() > 0 && !self.state.in_class_body();
        let declare = |c: &mut Self| {
            c.declare_fn_value(name, params, template_params, !decorators.is_empty(), |c| {
                return_type.and_then(InferredType::from_ann).map(|t| c.registry.resolve_protocol_ann(t))
            });
        };
        if !bound_after {
            declare(self);
        }
        self.push_scope();
        // ⚠ 関数自身の型変数（`fn f[T]`）を積む。囲みクラスの型変数は `ClassDef` 側が
        //    既に積んでいるので、ここでは追加するだけでよい。
        let saved_tp =
            self.state.push_type_params(template_params.iter().map(|p| p.name.clone()));
        // ⚠⚠ **注釈の妥当性検査は型変数を積んだ後で行う**（タスク 8.1 / 8.5）。
        //    `is_type_param` は**スコープ状態**なので、積む前に見ると `fn f[T](x: T)` の
        //    `T` を「存在しない型名」と誤判定する（8.5 の計測で実測した）。
        self.check_param_anns(params, &format!("`{name}`"));
        if let Some(rt) = return_type {
            self.check_ann_not_bare(rt, &format!("return type of `{name}`"));
        }
        // ⚠ **既定値の検査は仮引数を宣言する前**に行う。既定値は他の仮引数を参照できない
        //    （参照できてしまうと評価順に依存する）ので、まだ見えていない状態で推論する。
        // ⚠ 型変数は既に積んであるので `mentions_type_param` が効く（`fn g[T](let n: T = …)`）。
        self.check_param_defaults(name, params);
        // パーサが合成した `__init__`（本体が位置を持たない `self.f = f` だけ・`generate_auto_init_if_needed`）の仮引数は
        // フィールドの `let` / `mut` に合わせてある（open_bugs.md #70）。Python のオブジェクトを `let` のフィールドに
        // 持とうとしたエラーは、利用者が書いていない仮引数ではなくフィールドの名前で言う。
        let synthesized_init = name == "__init__"
            && !body.is_empty()
            && body.iter().all(|st| matches!(st, Stmt::AttrAssign { span, .. } if span.line == 0));
        for param in params {
            self.declare_param_in(param, false, if synthesized_init { "field" } else { "parameter" });
        }
        // ⚠ 戻り値型は**注釈から**取る（0-3）。`current_fn_name` でレジストリを引くと
        //    オーバーロード・メソッド・入れ子関数で一意に定まらない。
        //    `Self` は現在のクラスへ解決しておく（`return Self(...)` を通すため）。
        let declared_ret = return_type
            .and_then(InferredType::from_ann)
            .map(|t| self.resolve_self_type(t));
        let prev_fn = self.state.enter_fn(name.to_string(), declared_ret);
        // ⚠⚠ **継承しない**。`gen` の中の入れ子 `fn` もここを通るので、
        //    false へ張り替えることでそこの `yield` もエラーになる。
        let prev_gen = self.state.enter_gen_body(false);
        // ⚠ ブロック式の照合先も**継承しない**（`with_fn_body` の doc・タスク 5.2）。
        self.state.enter_deferred_body();
        if let Some(d) = dep {
            self.check_precondition(d);
        }
        self.with_fn_body(|c| c.check_stmts(body));
        // 戻り値の型が `None` を許さないのに、本体が `return` に届かずに終わりうる（open_bugs.md #35）。⚠ 本体を検査した後で見る
        // （網羅した `match` は検査が控える）。⚠ 本体の無い抽象メソッド（`...`）は見ない
        if let Some(ret) = self.state.current_fn_return().cloned() {
            if !body.is_empty()
                && self.return_needs_value(&ret)
                && !super::fallthrough::has_yield(body)
                && self.can_fall_through(body)
            {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::MissingReturn { func_name: name.to_string(), expected: ret },
                    span: return_span,
                });
            }
        }
        self.state.exit_deferred_body();
        self.state.exit_gen_body(prev_gen);
        self.state.exit_fn(prev_fn);
        self.state.pop_type_params(saved_tp);
        self.pop_scope();
        if bound_after {
            declare(self);
        }
    }

    /// 前提条件 `{x is not None and is_even(x)}` の式に型を付け、型テストが本体で成り立つことを使う（early return と同じ絞り込み）。
    /// `and` の前の条件は、後の条件でも成り立っている。真偽の値かどうかは、依存型の検査（`refine/decl.rs`）が見る。
    ///
    /// ⚠ 値テンプレート（`d.values`）は条件の中だけの名前。本体のものは、消した構文木の `let` か隠れた引数になっている。
    fn check_precondition(&mut self, d: &crate::ast::DepSig) {
        fn each<'e>(e: &'e Expr, f: &mut dyn FnMut(&'e Expr)) {
            match e {
                Expr::BinOp { op: crate::ast::BinOp::And, left, right, node_id, .. } if *node_id < crate::dep_syntax::FIRST_NODE => {
                    each(left, f);
                    each(right, f);
                }
                e => f(e),
            }
        }
        let mut conds = Vec::new();
        d.cond.iter().for_each(|c| each(c, &mut |c| conds.push(c)));
        for c in conds {
            self.push_scope();
            for v in &d.values {
                let ty = InferredType::from_ann(&v.ty).map_or(InferredType::Unresolved, |t| self.registry.resolve_protocol_ann(t));
                self.declare(v.name.clone(), ty, false);
            }
            let _ = self.infer(c);
            self.pop_scope();
            self.narrow_from_here(c);
        }
    }

    /// protocol のメソッドの前提条件に型を付ける（`self` は protocol の値）。
    pub(super) fn check_protocol_conditions(&mut self, name: &str, template_params: &[crate::ast::TemplateParam], body: &[Stmt]) {
        let saved_tp = self.state.push_type_params(template_params.iter().map(|p| p.name.clone()));
        let args = template_params.iter().map(|p| InferredType::NamedInstance(p.name.clone())).collect();
        let this = InferredType::Protocol(name.to_string(), args);
        for m in body {
            let Stmt::FnDef { params, dep: Some(d), .. } = m else { continue };
            let outer = m.position().map(|p| self.stmt_pos.replace(p.clone()));
            self.push_scope();
            for p in params {
                match &*p.name {
                    "self" => self.declare(p.name.clone(), this.clone(), p.mutable),
                    _ => self.declare_param_in(p, false, "parameter"),
                }
            }
            self.state.enter_deferred_body();
            self.check_precondition(d);
            self.state.exit_deferred_body();
            self.pop_scope();
            if let Some(outer) = outer {
                self.stmt_pos = outer;
            }
        }
        self.state.pop_type_params(saved_tp);
    }

    /// ジェネレータ関数定義を型検査する。
    pub(super) fn check_gen_def(
        &mut self,
        name: &str,
        template_params: &[crate::ast::TemplateParam],
        params: &[Param],
        yield_type: Option<&str>,
        body: &[Stmt],
    ) {
        self.check_params_annotated(name, params);
        if yield_type.is_none() {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Annotation(AnnotationError::MissingReturnTypeAnn { func_name: name.to_string() }),
                span: None,
            });
        }
        // ⚠ `gen` の名前も関数値としての型で宣言する（`check_fn_def` と同じ・フェーズ10 10-7）。
        //   結果の型は `generator[T]`。以前は `Unresolved` だったので、入れ子の `gen` を呼んだ結果に
        //   型が付かなかった。
        // 結果の型はジェネレータ（`registry/builder.rs` の `GenDef` と同じ）。
        self.declare_fn_value(name, params, template_params, false, |c| {
            yield_type.and_then(InferredType::from_ann).map(|t| InferredType::IteratorOf(Box::new(c.registry.resolve_protocol_ann(t))))
        });
        self.push_scope();
        // ⚠⚠ **`gen` 自身の型変数（`gen take[T]`）を積んでから注釈を検査する**（フェーズ10 10-1）。
        //    以前は「`gen` には型変数の投入が無いので、ここで検査してよい」と書いてあったがエラーで、
        //    **投入が漏れていた**（タスク 8.5 の退行）。`gen take[T](xs: list[T])` が
        //    「`T` は知らない型」と誤って弾かれた。囲みクラスの型変数は `ClassDef` 側が積んでいる。
        let saved_tp =
            self.state.push_type_params(template_params.iter().map(|p| p.name.clone()));
        self.check_param_anns(params, &format!("gen `{name}`"));
        if let Some(yt) = yield_type {
            self.check_ann_not_bare(yt, &format!("yield type of gen `{name}`"));
        }
        // ⚠⚠ 仮引数は `fn` と同じく宣言する（フェーズ10 10-7）。以前は注釈から型を取るだけで、
        //    `gen` メソッドの `self` が `Unresolved`（何でも受ける）になり、本体の `self.x` を
        //    何も検査していなかった（`let s: str = self.n` も、存在しない `self.nope` も通った・実測）。
        //    既定値の検査も `fn` と同じく宣言の前に行う。
        self.check_param_defaults(name, params);
        for param in params {
            self.declare_param_in(param, true, "parameter");
        }
        // `gen` 本体の直下だけが `yield` を書ける（B13）。
        let prev_gen = self.state.enter_gen_body(true);
        // ⚠ `gen` の `->T` は**要素型**（`yield` 1 回分の型）。`check_return_type` が
        //    使う `current_fn_return` と同じ場所へ入れて `yield` の照合に使う（タスク 5.2）。
        //    `Self` は現在のクラスへ解決しておく（`yield Self(..)` を通すため・`check_fn_def` と同じ）。
        let element = yield_type.and_then(InferredType::from_ann).map(|t| self.resolve_self_type(t));
        let prev_fn = self.state.enter_fn(name.to_string(), element);
        self.state.enter_deferred_body();
        self.with_fn_body(|c| c.check_stmts(body));
        self.state.exit_deferred_body();
        self.state.exit_fn(prev_fn);
        self.state.exit_gen_body(prev_gen);
        self.state.pop_type_params(saved_tp);
        self.pop_scope();
    }

    /// 注釈の無い仮引数を報告する（`self` と可変長は除く）。`fn` と `gen` で共通。
    fn check_params_annotated(&mut self, func_name: &str, params: &[Param]) {
        // メタ関数の仮引数の型は、まだ省略できる（metafn_env_plan.md 2-5 で必須にする）
        if self.meta.is_some() {
            return;
        }
        for param in params.iter().filter(|p| p.name != "self" && !p.variadic && p.type_ann.is_none()) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Annotation(AnnotationError::MissingParamTypeAnn {
                    func_name: func_name.to_string(),
                    param_name: param.name.clone(),
                }),
                span: None,
            });
        }
    }

    /// 仮引数の注釈の妥当性を検査する。`owner` はエラーに出す持ち主（`` `f` `` / ``gen `g` ``）。
    fn check_param_anns(&mut self, params: &[Param], owner: &str) {
        for param in params {
            if let Some(ann) = param.type_ann.as_deref() {
                self.check_ann_not_bare(ann, &format!("parameter `{}` of {owner}", param.name));
            }
        }
    }

    /// `fn` / `gen` の名前を、関数の値としての型で今のスコープに宣言する。`result` は呼び出しの結果の型を注釈から作る。
    /// ⚠ メソッド（クラス・trait の本体の直下）は宣言しない（1-3・`Stmt::Field` のアームと同じ理由）。
    fn declare_fn_value(
        &mut self,
        name: &str,
        params: &[Param],
        template_params: &[crate::ast::TemplateParam],
        decorated: bool,
        result: impl FnOnce(&Self) -> Option<InferredType>,
    ) {
        if let Some(i) = self.group_predeclared.iter().position(|n| n == name) {
            // 組の名前として先に宣言済み（`predeclare_fn_group`・3-2）。
            self.group_predeclared.remove(i);
        } else if !self.state.in_class_body() {
            if !template_params.is_empty() && self.state.scope_depth() > 0 {
                self.state.declare_local_template(name);
            }
            // 入れ子の関数のシグネチャは、ここでこのスコープへ積む（name_scope_plan.md の 1-7・`CheckState::declare_local_fn`）。
            if self.state.in_deferred_body() && template_params.is_empty() {
                let ret = result(self);
                let sig = crate::type_check::types::FnSig { decorated, ..self.resolve_self_in_sig(self.registry.sig_of(params, ret)) };
                self.state.declare_local_fn(name.to_string(), sig);
            }
            let self_ty = self.fn_value_type(name).unwrap_or(InferredType::Unresolved);
            self.declare(name.to_string(), self_ty, false);
        }
    }

    /// 関数パラメータ1つをスコープに束縛する（`self`・可変長・通常引数を区別）。`in_gen` はジェネレータ関数の引数か。`binding` は Python のオブジェクトを
    /// `let` で受けたときのエラーの言い方（`"parameter"`、合成した `__init__` なら `"field"`）。
    ///
    /// ⚠ ジェネレータ関数の引数は Python のオブジェクトでも `let` で受けられる（`mut` にできない・`gen` の引数は `let` / `const` だけ。
    ///   pandas_import_plan.md の 2-13・D-3 の例外・2026-11-05 の決定）。ほかの引数は `mut` で受ける（D-3）。
    fn declare_param_in(&mut self, param: &Param, in_gen: bool, binding: &'static str) {
        if param.variadic {
            // 可変長パラメータ: local::args として Optional[list[T]] を宣言
            let elem_ty = param
                .type_ann
                .as_deref()
                .and_then(InferredType::from_ann)
                .map(|t| self.resolve_self_type(t))
                .unwrap_or(InferredType::Any);
            let local_args_ty = InferredType::Union(vec![
                InferredType::ListOf(Box::new(elem_ty)),
                InferredType::None,
            ]);
            self.declare("local::args".to_string(), local_args_ty, param.mutable);
            return;
        }
        let ty = if param.name == "self" {
            self.state
                .current_class()
                .map(Self::instance_type_of)
                .unwrap_or(InferredType::Unresolved)
        } else {
            param
                .type_ann
                .as_deref()
                .and_then(InferredType::from_ann)
                .map(|t| self.resolve_self_type(t))
                .unwrap_or(InferredType::Unresolved)
        };
        // Python のオブジェクトを受ける引数は `mut` で書く（D-3・1-2）。⚠ `self` は対象外（レシーバの可変性は別の規則）。
        if !param.mutable && param.name != "self" && !in_gen {
            self.require_mut_for_python_object(&param.name, binding, &ty);
        }
        self.declare(param.name.clone(), ty, param.mutable);
    }
}
