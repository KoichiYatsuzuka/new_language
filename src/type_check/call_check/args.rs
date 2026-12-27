// type_check/call_check/args.rs — 呼び出しの引数の検査: 個数・キーワード・展開（`*` / `**`）・引数の型・`mut` 仮引数。

use super::*;

impl TypeChecker {
    /// 名前付き関数呼び出しの引数個数・型・キーワード引数名を検査する。
    /// ⚠ `args`（引数の**式**）を受け取るのは、`mut` パラメータへ `let` の値を渡していないかを
    /// 見るため（bug_fix.md B11）。型だけでは判定できない — **可変性は束縛の属性であって型ではない**。
    /// `mut` パラメータへの実引数として「不変でも構わない」型か（A7-a）。
    ///
    /// ⚠⚠ **B11 の検査が守りたいのは「呼び出し元の `let` 変数が書き変わること」**。
    /// 実測した Arrow の `mut` パラメータの意味論はこうなっている:
    ///
    /// | 実引数 | 呼び出し元へ書き戻るか |
    /// |---|---|
    /// | `mut x: int`（スカラ）| ❌ 値渡し |
    /// | `mut xs: list`（コンテナ）| ✅ 参照 |
    ///
    /// **関数値は書き戻しようがない**（中身を差し替える手段が無い）。それでも弾いていたため、
    /// `m.apply(m.base, n)` のように**関数を引数で渡す形が丸ごと通らなかった**。
    /// ⚠ 見つけたのは Python のコードを Arrow へ変換していた頃（変換器は全パラメータを `mutable: true` にした）だが、
    ///   食い違いは純 Arrow の `fn deco(mut f: function)` でも同じく通らなかった（INF-D と同じ判断）。
    /// ⚠ スカラ（`int` 等）は**対象にしない**。書き戻らないのは同じだが、
    /// そこまで緩めるかは仕様の話で、本件（関数を渡せない）とは別。
    pub(super) fn mut_arg_exempt(ty: &InferredType) -> bool {
        // `Ptr` も書き戻しようがない（Arrow から中身を書き換える手段が無い・D-11）。`T*` の引数へ `let` の
        // `Ptr` を渡せる（ffi_value_exchange_plan.md 3-3）
        match ty {
            InferredType::Function { .. } | InferredType::Ptr(_) => true,
            // `Option[Ptr[T]]`（ポインタの戻り値・4-3）も同じ（`None` も書き戻しようがない）
            InferredType::Union(ts) => ts.iter().all(|t| matches!(t, InferredType::Ptr(_) | InferredType::None)),
            _ => false,
        }
    }

    /// 呼び出し引数に `*xs` / `**d` の展開が含まれるか。
    ///
    /// ⚠⚠ 含まれるときは**引数個数・位置ごとの型検査を降りる**。展開後の個数も
    /// 並び順も実行時にしか決まらないので、位置で対応づける検査が成り立たない。
    /// ⚠ `arg_data` は展開を積まないので、`args` と zip している検査は
    /// **並びがずれる**。降りる判断はその安全性の担保でもある。
    pub(in crate::type_check) fn has_spread_arg(args: &[CallArg]) -> bool {
        args.iter()
            .any(|a| matches!(a, CallArg::Spread(_) | CallArg::KwSpread(_)))
    }

    /// `arg_data` の `i` 番目に当たる実引数の式。引数のエラーをその引数に指させる（diagnostic_position_plan.md の 3-2）。
    ///
    /// ⚠ `arg_data` は展開（`*xs` / `**d`）を積まないので、展開を飛ばして数える。可変長引数（`... = a, b`）は
    ///   引数列の最後にしか書けないので、それを除いた並び（各検査の `normal_args`）の添字もそのまま使える。
    ///   可変長引数そのものは [`Self::variadic_arg_expr`]。
    pub(super) fn arg_expr(args: &[CallArg], i: usize) -> Option<&Expr> {
        args.iter()
            .filter(|a| !matches!(a, CallArg::Spread(_) | CallArg::KwSpread(_) | CallArg::Variadic(_)))
            .nth(i)
            .map(CallArg::expr)
    }

    /// 可変長引数（`... = a, b`）の最初の式。要素型の不一致を指す。
    pub(super) fn variadic_arg_expr(args: &[CallArg]) -> Option<&Expr> {
        args.iter().find(|a| matches!(a, CallArg::Variadic(_))).map(CallArg::expr)
    }

    /// エラーを式 `at` の錨で報告する。`at` が無い（対応する実引数が見つからない）ときは今の錨のまま。
    pub(super) fn report_error_at_opt(&mut self, at: Option<&Expr>, err: StaticTypeError) {
        match at {
            Some(e) => self.report_error_at(e, err),
            None => self.report_error(err),
        }
    }

    /// `*xs` / `**d` の展開元の型を検査する。
    ///
    /// ⚠⚠ **判らないときは黙って通す**が、**明らかに展開できない型はここで捕まえる**。
    /// 実行時（`expand_spread_into`）と同じ意味の検査を静的に行う。
    /// ⚠ `Unresolved` / `Any` はエラーにしない（注釈が供給されない経路があるため）。
    ///
    /// `at` は展開する式（エラーはそこを指す・diagnostic_position_plan.md の 3-2）。
    pub(super) fn check_spread_arg(&mut self, ty: &InferredType, kw: bool, at: &Expr) {
        use InferredType as IT;
        if matches!(ty, IT::Any | IT::Unresolved) {
            return;
        }
        let ok = if kw {
            matches!(ty, IT::Dict | IT::DictOf(_, _))
        } else {
            matches!(
                ty,
                IT::List
                    | IT::ListOf(_)
                    | IT::FixedList
                    | IT::FixedListOf(_)
                    | IT::ListLike
                    | IT::ListLikeOf(_)
                    | IT::Set
                    | IT::SetOf(_)
                    | IT::FrozenSet
                    | IT::FrozenSetOf(_)
                    | IT::Tuple(_)
                    | IT::TupleAny
                    | IT::Str
                    | IT::Bytes
                    | IT::NamedInstance(_)
            )
        };
        if !ok {
            self.report_error_at(at, StaticTypeError {
                kind: TypeErrorKind::Call(CallError::SpreadArgNotIterable {
                    got: ty.to_string(),
                    kw,
                }),
                span: None,
            });
        }
    }

    /// 呼び出しで省いた仮引数の既定値が文字どおりの値なら、呼ぶ側に焼き入れる値を記録する（`AstAnnotations::baked_defaults`・
    /// call_speed_plan.md 5-1）。呼び先が 1 つに決まる関数（多重定義・テンプレート・可変長でない）・引数が位置引数だけのときだけ。
    /// ⚠ 呼び先の名前が付け替えられる束縛（`mut` の変数）・デコレータ付きの定義なら載せない（実行時に別の関数が来うる）。
    pub(in crate::type_check) fn bake_literal_defaults(&mut self, fname: &str, args: &[CallArg], node_id: u32) {
        if node_id == 0 || args.iter().any(|a| !matches!(a, CallArg::Positional(_))) {
            return;
        }
        if self.state.lookup(fname).is_some_and(|v| v.mutable || !matches!(v.ty, InferredType::Function { .. }))
            || self.registry.template_params(fname).is_some_and(|p| !p.is_empty())
        {
            return;
        }
        let Some(sigs) = self.visible_fn_sigs(fname) else { return };
        let [sig] = sigs.as_slice() else { return };
        let n = sig.params.len();
        if sig.decorated || sig.variadic_type.is_some() || args.len() >= n || sig.literal_defaults.len() != n || args.len() < sig.required_count {
            return;
        }
        let Some(values) = sig.literal_defaults[args.len()..].iter().cloned().collect::<Option<Vec<_>>>() else { return };
        self.annotations.set_baked_defaults(node_id, values);
    }

    /// 名前つき引数の呼び出しの、仮引数の順の配列を記録する（`AstAnnotations::arg_order`・call_speed_plan.md 7-1）。VM はこれを
    /// 位置引数の呼び出しとして出す（実行時に名前を照らし合わせて並べ直さない）。呼び先の条件は [`Self::bake_literal_defaults`] と
    /// 同じ（実行時に別の関数が来ない）。載せるのは:
    /// - 名前つき引数が 1 つ以上あり、`*xs` / `**d` / 可変長の引数が無い。仮引数は 30 未満（`mut` のフラグのビットに収まる）。
    /// - どの仮引数にもちょうど 1 つの引数か、文字どおりの既定値が渡る（知らない名前・重複・既定値の無い省略は型検査のエラーなので載せない）。
    /// - 並べ直しても引数の式を評価する順が変わらない。⚠ 引数は書いた順に評価する（CPython と同じ）。仮引数の順に並べると順が
    ///   入れ替わる 2 つの引数は、片方が文字どおりの値か、両方とも名前の読みのときだけ許す（どちらも何も書き換えず、エラーも出さない。
    ///   呼び出しを含む式は、ほかの引数の名前の値を書き換えうる）。
    ///
    /// 束縛で何もしない呼び出し（[`Self::mark_trivial_fn_bind`] と同じ判定を、並べ直した順で）なら、それも記録する。
    pub(in crate::type_check) fn bake_kw_order(
        &mut self,
        fname: &str,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
        node_id: u32,
    ) {
        use crate::ast::ArgSource;
        if node_id == 0 || arg_data.len() != args.len() || !args.iter().any(|a| matches!(a, CallArg::Keyword { .. })) {
            return;
        }
        if args.iter().any(|a| !matches!(a, CallArg::Positional(_) | CallArg::Keyword { .. })) {
            return;
        }
        if self.state.lookup(fname).is_some_and(|v| v.mutable || !matches!(v.ty, InferredType::Function { .. }))
            || self.registry.template_params(fname).is_some_and(|p| !p.is_empty())
        {
            return;
        }
        let Some(sigs) = self.visible_fn_sigs(fname) else { return };
        let [sig] = sigs.as_slice() else { return };
        let n = sig.params.len();
        if sig.decorated || sig.variadic_type.is_some() || n >= 30 || args.len() > n {
            return;
        }
        // 仮引数 i に渡す、書いた引数の番号
        let mut at: Vec<Option<usize>> = vec![None; n];
        for (j, a) in args.iter().enumerate() {
            let i = match a {
                CallArg::Positional(_) => j,
                CallArg::Keyword { name, .. } => match sig.params.iter().position(|(p, _)| p == name) {
                    Some(i) => i,
                    None => return,
                },
                _ => return,
            };
            if i >= n || at[i].is_some() {
                return;
            }
            at[i] = Some(j);
        }
        let mut order = Vec::with_capacity(n);
        for (i, a) in at.iter().enumerate() {
            match a {
                Some(j) => order.push(ArgSource::Written(*j as u8)),
                None => match sig.literal_defaults.get(i) {
                    Some(Some(lit)) => order.push(ArgSource::Baked(*lit)),
                    _ => return,
                },
            }
        }
        // 評価の順: 仮引数の順に並べたとき前後が入れ替わる 2 つの引数を確かめる
        enum Kind {
            Literal,
            Name,
            Other,
        }
        let kind = |e: &Expr| match e {
            Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::Str(_) | Expr::None => Kind::Literal,
            Expr::Ident { .. } => Kind::Name,
            _ => Kind::Other,
        };
        let written: Vec<usize> = order
            .iter()
            .filter_map(|s| match s {
                ArgSource::Written(j) => Some(*j as usize),
                ArgSource::Baked(_) => None,
            })
            .collect();
        for (p, &a) in written.iter().enumerate() {
            for &b in &written[p + 1..] {
                // 書いた順では b が先、仮引数の順では a が先
                if a > b && !matches!((kind(args[a].expr()), kind(args[b].expr())), (Kind::Literal, _) | (_, Kind::Literal) | (Kind::Name, Kind::Name)) {
                    return;
                }
            }
        }
        let types = order.iter().map(|s| match s {
            ArgSource::Written(j) => arg_data[*j as usize].1.clone(),
            ArgSource::Baked(crate::ast::ConstLit::Int(_)) => InferredType::Int,
            ArgSource::Baked(crate::ast::ConstLit::Float(_)) => InferredType::Float,
            ArgSource::Baked(crate::ast::ConstLit::Bool(_)) => InferredType::Bool,
        });
        let trivial = types.zip(&sig.params).all(|(a, (_, p))| Self::binds_trivially(&a, p.as_ref()));
        let names = sig.params.iter().map(|(p, _)| p.clone()).collect();
        self.annotations.set_arg_order(node_id, order, names);
        if trivial {
            self.annotations.set_trivial_bind(node_id);
        }
    }

    /// 束縛で何もしない関数の呼び出しなら記録する（`AstAnnotations::trivial_binds`・call_speed_plan.md 5-4）。呼び先の条件は
    /// [`Self::bake_literal_defaults`] と同じ（実行時に別の関数が来ない）。省いた既定値は焼き入れたものだけ数える（焼き入れなければ
    /// 並べ直す入口を通り、フラグは使われない）。
    pub(in crate::type_check) fn mark_trivial_fn_bind(
        &mut self,
        fname: &str,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
        node_id: u32,
    ) {
        if node_id == 0 || args.iter().any(|a| !matches!(a, CallArg::Positional(_))) || arg_data.len() != args.len() {
            return;
        }
        if self.state.lookup(fname).is_some_and(|v| v.mutable || !matches!(v.ty, InferredType::Function { .. }))
            || self.registry.template_params(fname).is_some_and(|p| !p.is_empty())
        {
            return;
        }
        let Some(sigs) = self.visible_fn_sigs(fname) else { return };
        let [sig] = sigs.as_slice() else { return };
        if sig.decorated || sig.variadic_type.is_some() || args.len() > sig.params.len() {
            return;
        }
        let baked = self.annotations.baked_defaults(node_id).map_or(0, |b| b.len());
        if args.len() + baked != sig.params.len() {
            return;
        }
        let written = arg_data.iter().map(|(_, t)| t.clone());
        let defaults = sig.literal_defaults[args.len()..].iter().map(|d| match d {
            Some(crate::ast::ConstLit::Int(_)) => InferredType::Int,
            Some(crate::ast::ConstLit::Float(_)) => InferredType::Float,
            Some(crate::ast::ConstLit::Bool(_)) => InferredType::Bool,
            None => InferredType::Unresolved,
        });
        if written.chain(defaults).zip(&sig.params).all(|(a, (_, p))| Self::binds_trivially(&a, p.as_ref())) {
            self.annotations.set_trivial_bind(node_id);
        }
    }

    /// 束縛で何もしないインスタンスメソッドの呼び出しなら記録する（[`Self::mark_trivial_fn_bind`] のメソッド版）。クラスのメソッドが
    /// 1 つに決まり（多重定義・静的メソッド・trait の既定のメソッドでない）、引数が位置引数だけで数がちょうどのとき。⚠ レシーバのコピーの
    /// 規則（`let self` と `mut` のレシーバ）は今までどおり実行時に見る（読むだけの関数かと非同期のタスクの有無で決まる）。
    pub(in crate::type_check) fn mark_trivial_method_bind(
        &mut self,
        cls_name: &str,
        method_name: &str,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
        node_id: u32,
    ) {
        if node_id == 0 || args.iter().any(|a| !matches!(a, CallArg::Positional(_))) || arg_data.len() != args.len() {
            return;
        }
        if self.registry.is_static_method(cls_name, method_name) {
            return;
        }
        let Some(sigs) = self.registry.class_methods(cls_name).and_then(|m| m.get(method_name)) else { return };
        let [sig] = sigs.as_slice() else { return };
        let skip = usize::from(sig.params.first().is_some_and(|(n, _)| n == "self"));
        if skip == 0 || sig.variadic_type.is_some() || sig.params.len() != args.len() + skip {
            return;
        }
        if arg_data.iter().zip(&sig.params[skip..]).all(|((_, a), (_, p))| Self::binds_trivially(a, p.as_ref())) {
            self.annotations.set_trivial_bind(node_id);
        }
    }

    /// 型 `arg` の値を型注釈 `param` の仮引数へ束縛するとき、何もしないか（数・真偽値・文字列はコピーもキャストも要らない。`float` の
    /// 仮引数への `int` は昇格が要るので偽）。注釈の無い仮引数・`Any` は何もしない。
    fn binds_trivially(arg: &InferredType, param: Option<&InferredType>) -> bool {
        let scalar = matches!(arg, InferredType::Int | InferredType::Float | InferredType::Bool | InferredType::Str);
        scalar && match param {
            None | Some(InferredType::Any) => true,
            Some(p) => p == arg,
        }
    }

    /// 関数 `fname` の直接の呼び出しを検査する。引数で定義が 1 つに決まれば、その戻り値の型を返す（オーバーロードの結果の型・
    /// 書いていない戻り値の型と、決まらない形は `None`）。
    pub(in crate::type_check) fn check_call_args(
        &mut self,
        fname: &str,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
    ) -> Option<InferredType> {
        // ⚠ 展開があると位置で対応づけられない（上の doc）。個数・型検査を降りる。
        if Self::has_spread_arg(args) {
            return None;
        }
        let sigs = match self.visible_fn_sigs(fname).cloned() {
            Some(s) => s,
            None => return None,
        };

        // 可変長引数エントリを分離
        let variadic_entry = arg_data.iter().find(|(k, _)| k.as_deref() == Some("..."));
        // ⚠ 引数の**式**も同じ絞り込みで並べる（B11 の可変性検査に要る）。
        //   `arg_data` と `args` は同じ順序なので、zip してから同じ条件で filter する。
        let normal_args: Vec<_> = arg_data
            .iter()
            .zip(args.iter())
            .filter(|((k, _), _)| k.as_deref() != Some("..."))
            .collect();
        let call_count = normal_args.len();

        let count_matching: Vec<FnSig> = sigs
            .iter()
            .filter(|s| {
                        call_count >= s.required_count
                            && (s.accepts_extra_positional() || call_count <= s.params.len())
                    })
            .cloned()
            .collect();

        if count_matching.is_empty() {
            if sigs.len() == 1 {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::CallArgCountMismatch {
                        func_name: fname.to_string(),
                        expected_min: sigs[0].required_count,
                        expected_max: sigs[0].params.len(),
                        got: call_count,
                        keyword_variadic: sigs[0].keyword_variadic(),
                    }),
                    span: None,
                });
            } else {
                let available = sigs.iter().map(|s| s.params.len()).collect();
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::NoMatchingOverload {
                        func_name: fname.to_string(),
                        got: call_count,
                        available,
                    }),
                    span: None,
                });
            }
            return None;
        }
        // 引数の名前が合わない候補を除く（open_bugs.md #194）
        let keys: Vec<Option<&str>> = normal_args.iter().map(|((k, _), _)| k.as_deref()).collect();
        let exprs: Vec<Option<&Expr>> = normal_args.iter().map(|(_, a)| Some(a.expr())).collect();
        let count_matching = self.sigs_with_arg_names(fname, count_matching, 0, &keys, &exprs);
        // ⚠ 個数で 1 本に絞れないときは**実引数の型**で絞る（タスク 5.7・検体 `C12`）。
        let count_matching =
            self.narrow_overloads_by_arg_types(fname, count_matching, arg_data, false);
        if count_matching.len() != 1 {
            return None;
        }

        let sig = &count_matching[0];
        let ret = sig.return_type.clone();
        let mut positional_idx = 0usize;
        for ((key, arg_ty), call_arg) in &normal_args {
            match key {
                Some(kwarg_name) => {
                    match sig.params.iter().position(|(n, _)| n == kwarg_name) {
                        // 知らない名前も受ける外部言語の関数（`**kwargs`）。受けない関数は `sigs_with_arg_names` がエラーにした
                        None => {}
                        Some(param_pos) => {
                            self.check_mut_param_arg(fname, sig, param_pos, call_arg.expr());
                            if let Some(expected) = &sig.params[param_pos].1 {
                                // ⚠ `mut` 引数（write-back）は拡大を許さない（`type_matches` の doc）。
                                // `new_type` の値（`Meter`）は値の部分を渡す（D-17・2-9）
                                let mutable = sig.param_mutable.get(param_pos).copied().unwrap_or(false);
                                if !self.negative_into_uint(call_arg.expr(), expected)
                                    && !self.param_type_matches(sig, param_pos, arg_ty, expected)
                                    && !self.accept_as_base_arg(Some(call_arg.expr()), arg_ty, expected, mutable)
                                {
                                    self.report_error_at(call_arg.expr(), StaticTypeError {
                                        kind: TypeErrorKind::Call(CallError::CallArgTypeMismatch {
                                            func_name: fname.to_string(),
                                            param_index: param_pos,
                                            expected: expected.clone(),
                                            got: (*arg_ty).clone(),
                                        }),
                                        span: None,
                                    });
                                } else {
                                    self.mark_arg_cast(Some(call_arg.expr()), arg_ty, expected, mutable);
                                }
                            }
                        }
                    }
                }
                None => {
                    if let Some((_, Some(expected))) = sig.params.get(positional_idx) {
                        // ⚠ `mut` 引数（write-back）は拡大を許さない（`type_matches` の doc）。
                        // `new_type` の値（`Meter`）は値の部分を渡す（D-17・2-9）
                        let mutable = sig.param_mutable.get(positional_idx).copied().unwrap_or(false);
                        if !self.negative_into_uint(call_arg.expr(), expected)
                            && !self.param_type_matches(sig, positional_idx, arg_ty, expected)
                            && !self.accept_as_base_arg(Some(call_arg.expr()), arg_ty, expected, mutable)
                        {
                            self.report_error_at(call_arg.expr(), StaticTypeError {
                                kind: TypeErrorKind::Call(CallError::CallArgTypeMismatch {
                                    func_name: fname.to_string(),
                                    param_index: positional_idx,
                                    expected: expected.clone(),
                                    got: (*arg_ty).clone(),
                                }),
                                span: None,
                            });
                        } else {
                            self.mark_arg_cast(Some(call_arg.expr()), arg_ty, expected, mutable);
                        }
                    }
                    self.check_mut_param_arg(fname, sig, positional_idx, call_arg.expr());
                    positional_idx += 1;
                }
            }
        }

        // 可変長引数の型チェック
        if let (Some((_, IT::ListOf(elem_ty))), Some(expected_elem_ty)) =
            (variadic_entry, &sig.variadic_type)
        {
            // ⚠ これは**要素型同士**の比較で、仮引数への束縛ではない（実行時に
            //    `__cast__` は挟まらない）ので `Site::Other`。
            if !self.types_compatible(elem_ty, expected_elem_ty, Site::Other) {
                self.report_error_at_opt(Self::variadic_arg_expr(args), StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::CallArgTypeMismatch {
                        func_name: fname.to_string(),
                        param_index: usize::MAX, // 可変長引数を示す特殊値
                        expected: expected_elem_ty.clone(),
                        got: *elem_ty.clone(),
                    }),
                    span: None,
                });
            }
        }

        // Protocol 型パラメータへの引数の適合チェック
        let mut pos_idx = 0usize;
        for ((key, arg_ty), _call_arg) in &normal_args {
            let param_ty_opt = match key {
                Some(kwarg_name) => sig.params.iter().find(|(n, _)| n == kwarg_name).and_then(|(_, t)| t.clone()),
                None => {
                    let t = sig.params.get(pos_idx).and_then(|(_, t)| t.clone());
                    pos_idx += 1;
                    t
                }
            };
            if let Some(InferredType::Protocol(proto_name, proto_args)) = param_ty_opt {
                let context = format!("argument to `{fname}`");
                self.check_protocol_conformance(arg_ty, &proto_name, &proto_args, None, &context);
            }
        }
        ret
    }

    /// `mut` パラメータへ `let` の値を渡していないか検査する（bug_fix.md B11）。
    ///
    /// ⚠⚠ 関数の `let` / `mut` は「**関数内で値を書き換えるか**」の宣言であって、
    /// 変数束縛の規則（`let → let` だけ共有）とは**別のルール**。
    /// `mut` パラメータに `mut` 変数を渡して呼び出し元まで書き変わるのは正しい仕様だが、
    /// `let` 変数を渡すのはエラーでなければならない。以前は素通りしており、
    /// `fn g(mut v: list)` に `let a` を渡すと **`let` の `a` が書き換わっていた**（実測）。
    ///
    /// ⚠ 判定は**パスの根**で行う（`o.f` / `xs[0]` も根の属性を継ぐ・規則 1）。
    /// ⚠ 根が識別子でない式（リテラル・呼び出しの戻り値）は**一時値**で誰とも共有して
    /// いないので通す。ここを弾くと `g([1, 2])` のような正しい呼び出しまで落ちる。
    pub(super) fn check_mut_param_arg(
        &mut self,
        fname: &str,
        sig: &FnSig,
        param_pos: usize,
        arg_expr: &Expr,
    ) {
        if !sig.param_mutable.get(param_pos).copied().unwrap_or(false) {
            return;
        }
        let writable = self.path_is_mutable(arg_expr);
        if writable == Some(true) {
            return;
        }
        // ⚠ 関数値は書き戻しようがないので弾かない（A7-a。`mut_arg_exempt` の doc 参照）。
        //   ⚠ **`FnTypeParam` 経路と同じ規則にすること**。片方だけ緩めると
        //     「同じ関数が呼び方で通ったり落ちたりする」形が戻る（INF-D で潰した失敗）。
        let arg_ty = self.infer(arg_expr);
        if Self::mut_arg_exempt(&arg_ty) {
            return;
        }
        let param_name = sig.params.get(param_pos).map(|(n, _)| n.clone()).unwrap_or_default();
        if writable.is_none() {
            return self.note_mut_arg(arg_expr, fname, &param_name);
        }
        self.report_error_at(arg_expr, StaticTypeError {
            kind: TypeErrorKind::Call(CallError::CallMutParamWithImmutableArg {
                func_name: fname.to_string(),
                param_name,
            }),
            span: None,
        });
    }
}

// ── AST 型解決層（#16）の引数検査指示ヘルパ ──
/// 引数の静的型が「完全に動的（実行時まで型が不明）」か。`Any`/`Unresolved` のとき true。
/// これらは呼び出し前に対象型で検査しないと具象パラメータへ渡せない（境界検査）。
pub(super) fn is_dynamic_arg(t: &InferredType) -> bool {
    matches!(t, InferredType::Any | InferredType::Unresolved)
}

/// パラメータ型が「具象（検査に値する特定の型）」か。`Any`/`Unresolved` 以外なら true。
pub(super) fn is_specific_param(t: &InferredType) -> bool {
    !matches!(t, InferredType::Any | InferredType::Unresolved)
}
