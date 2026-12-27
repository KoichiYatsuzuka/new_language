// type_check/call_check/methods.rs — メソッド呼び出しの検査: Self 型パラメータ・組み込みのメンバー・protocol のメソッド・クラスのメソッドのシグネチャ。

use super::*;

impl TypeChecker {
    /// メソッド呼び出しの引数を検査し、メソッドの戻り値型を返す。
    ///
    /// `self`/`cls` は呼び出し元が暗黙的に渡すため、`effective_count = arg_data.len() + 1`
    /// で実際のパラメータ数と照合する。
    pub(in crate::type_check) fn check_self_type_params(
        &mut self,
        cls_name: &str,
        method_name: &str,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
    ) -> Option<InferredType> {
        let sigs = self
            .registry
            .class_methods(cls_name)
            .or_else(|| self.registry.trait_methods(cls_name))
            .and_then(|m| m.get(method_name))
            .cloned()?;
        self.check_found_method_sigs(cls_name, method_name, sigs, None, arg_data, args)
    }

    /// インスタンスのメソッド呼び出し（`obj.m(..)`）の引数を検査し、戻り値の型を返す。クラスのメソッドの表に無ければ、trait の宣言の
    /// シグネチャで検査する: レシーバの型が trait（`s: Shape`）のときと、クラスが trait の既定の実装を使うとき（speed_plan.md の U-3・D-11）。
    /// 実装の戻り値の型が trait の宣言と同じことは、クラスの定義の検査が確かめている。
    /// ⚠ 以前は trait の表を引かず、戻り値が `Unresolved`（`let q: str = s.area()` が黙って通った）で、引数も検査していなかった。
    /// ⚠ 型引数を持つ trait は引かない（宣言の型変数を具体化する表を持っていない）。
    ///
    /// `recv` は呼び先の式（`obj.m`）。引数で選んだ定義が `mut self` で、レシーバが変更できなければエラーにする。
    pub(in crate::type_check) fn check_instance_method_call(
        &mut self,
        cls_name: &str,
        method_name: &str,
        recv: Option<&Expr>,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
    ) -> Option<InferredType> {
        let own = self.registry.class_methods(cls_name).and_then(|m| m.get(method_name)).cloned();
        let sigs = match own {
            Some(sigs) => sigs,
            None => self.trait_method_sigs_of(cls_name, method_name, 0)?,
        };
        self.check_found_method_sigs(cls_name, method_name, sigs, recv, arg_data, args)
    }

    /// `name`（trait か、trait を実装するクラス）から届く trait の宣言の `method` のシグネチャ（基底を順に辿る）。
    fn trait_method_sigs_of(&self, name: &str, method: &str, depth: usize) -> Option<Vec<FnSig>> {
        if depth > 32 {
            return None;
        }
        if self.registry.is_known_trait(name) && self.registry.template_params(name).is_none_or(|p| p.is_empty()) {
            if let Some(sigs) = self.registry.trait_methods(name).and_then(|m| m.get(method)) {
                return Some(sigs.clone());
            }
        }
        self.registry
            .class_bases(name)?
            .to_vec()
            .iter()
            .find_map(|b| self.trait_method_sigs_of(b, method, depth + 1))
    }

    fn check_found_method_sigs(
        &mut self,
        cls_name: &str,
        method_name: &str,
        sigs: Vec<FnSig>,
        recv: Option<&Expr>,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
    ) -> Option<InferredType> {
        // Static methods have no implicit receiver; instance/class methods add +1 for self/cls
        let is_static = self.registry.is_static_method(cls_name, method_name);
        self.check_method_sigs_of(cls_name, method_name, &sigs, is_static, recv, arg_data, args)
    }

    /// クラスからふつうのメソッドを直接呼ぶ形（`C.m(obj, ..)`）なら、第 1 引数を `C` の値として検査して戻り値の型を返す（値として読んだ
    /// `C.m` の型と同じ・[`Self::class_function_type`]）。`static` / `class_method`・Python のクラスと、メソッドでない名前は `None`。
    ///
    /// ⚠ 以前は `self` を暗黙に渡すと数えたので、`C.m(obj, 1)` が個数のエラーになり、レシーバの無い `C.m(1)` が検査を通って必ず
    ///   実行時の `TypeError` になった（open_bugs.md の #93・2026-12-23）
    pub(super) fn check_unbound_method_call(
        &mut self,
        cls_name: &str,
        method_name: &str,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
    ) -> Option<Option<InferredType>> {
        let mut sigs = self.unbound_method_sigs(cls_name, method_name)?;
        for receiver in sigs.iter_mut().filter_map(|s| s.params.first_mut()) {
            receiver.1 = Some(Self::instance_type_of(cls_name));
        }
        Some(self.check_method_sigs(cls_name, method_name, &sigs, true, arg_data, args))
    }

    /// クラス `cls_name` のふつうのメソッド（`self` を取る）`method_name` のシグネチャ（[`Self::check_unbound_method_call`]）。
    pub(super) fn unbound_method_sigs(&self, cls_name: &str, method_name: &str) -> Option<Vec<FnSig>> {
        if self.registry.is_static_method(cls_name, method_name)
            || self.registry.is_cpython_class(cls_name)
            // 今の Arrow から呼べない外部言語の関数は、引数でなく呼べないことをエラーにする（スタブのシグネチャは仮のもの）
            || self.registry.ffi_unsupported_method(cls_name, method_name).is_some()
        {
            return None;
        }
        self.methods_by_name(cls_name)
            .remove(method_name)
            .filter(|sigs| sigs.iter().all(|s| s.params.first().is_some_and(|(n, _)| n == "self")))
    }

    /// `mut` の仮引数に、変更できない値（`let` の変数など）を渡していないか（関数の [`Self::check_mut_param_arg`] と同じ規則）。クラスの
    /// 生成（`__init__`）は写してから渡すので対象外。
    ///
    /// ⚠ 以前はメソッドだけ見ていなかったので、`fn take(self, mut xs: list[int])` に `let` のリストを渡すと、検査を通って呼び出し元の
    ///   `let` の中身が書き換わった（open_bugs.md の #95・2026-12-23）
    fn check_method_mut_args(
        &mut self,
        cls_name: &str,
        method_name: &str,
        sig: &FnSig,
        implicit: usize,
        normal_args: &[&(Option<String>, InferredType)],
        args: &[CallArg],
    ) {
        if method_name == "__init__" || Self::has_spread_arg(args) {
            return;
        }
        let mut position = implicit;
        for (arg_i, (key, _)) in normal_args.iter().enumerate() {
            let param = match key {
                Some(name) => sig.params.iter().position(|(n, _)| n == name),
                None => {
                    position += 1;
                    Some(position - 1)
                }
            };
            if let (Some(param), Some(arg)) = (param, Self::arg_expr(args, arg_i)) {
                self.check_mut_param_arg(&format!("{cls_name}.{method_name}"), sig, param, arg);
            }
        }
    }

    /// 組み込みの値の表のメンバー（`xs.__len__()` / `(5).__index__()` / `[1, 2].count(1)`・pandas_import_plan.md の 6-6）の
    /// 呼び出し。引く名前は実行時の `call_builtin_member` と同じ（特殊メソッドと `count` / `index`・`str` / `bytes` の
    /// `count` / `index` は種類ごとの表のまま）。表に無ければ `None`。
    pub(super) fn builtin_member_call(
        &mut self,
        recv_ty: &InferredType,
        method: &str,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
    ) -> Option<InferredType> {
        use crate::type_check::builtin_members::{self as bm, BuiltinKind, Member};
        if !(method.starts_with("__") || matches!(method, "count" | "index")) {
            return None;
        }
        let shape = bm::shape_of(recv_ty)?;
        let member = bm::members_of(shape.kind).iter().copied().find(|m| m.name() == method)?;
        if matches!(member, Member::Count | Member::Index) && matches!(shape.kind, BuiltinKind::Str | BuiltinKind::Bytes) {
            return None;
        }
        let sigs = member.sigs(&shape);
        Some(self.check_method_sigs(&recv_ty.to_string(), method, &sigs, true, arg_data, args).unwrap_or(InferredType::Unresolved))
    }

    /// protocol の型の値のメソッド呼び出し（`h.get()`・`h: Holder[int]`・pandas_import_plan.md の 6-5）。protocol の要求の
    /// シグネチャ（型引数で読んだもの）で引数を検査し、戻り値の型を返す。
    /// ⚠ 以前は protocol の名前をクラスの名前として引き、クラスのメソッドの表に無いので戻り値が `Unresolved` だった
    ///   （型引数の無い protocol でも `fn f(h: Pr) -> str: return h.get()` が通った）。
    pub(super) fn check_protocol_method_call(
        &mut self,
        proto_name: &str,
        args: &[InferredType],
        method_name: &str,
        call_args: &[CallArg],
        arg_data: &[(Option<String>, InferredType)],
    ) -> InferredType {
        let Some((fields, methods)) = self.protocol_members(proto_name, args) else {
            return InferredType::Unresolved;
        };
        if let Some(sigs) = methods.get(method_name) {
            // 要求のシグネチャは `self` を含まない（静的メソッドと同じ数え方）
            return self.check_method_sigs(proto_name, method_name, sigs, true, arg_data, call_args)
                .unwrap_or(InferredType::Unresolved);
        }
        // 関数を入れたフィールドを呼ぶ形（`h.f(x)`）
        match fields.get(method_name).map(|(_, t)| t.clone()) {
            Some(InferredType::Function { params, return_type, .. }) => {
                if let Some(fn_params) = params {
                    self.check_fn_type_call(&format!("{proto_name}.{method_name}"), call_args, arg_data, &fn_params);
                }
                *return_type
            }
            // 呼べない値を入れたフィールド・型の分からないフィールド
            Some(ty) => {
                self.check_callable(&ty);
                InferredType::Unresolved
            }
            None => InferredType::Unresolved,
        }
    }

    /// メソッドの呼び出しの引数を、シグネチャ（オーバーロードの順序）で検査して戻り値の型を返す
    /// （[`Self::check_self_type_params`] と protocol のレシーバの共通の本体）。`is_static` は `self` を数えないか。
    /// `args` はエラーを指す実引数の式（無ければ今の錨・diagnostic_position_plan.md の 3-2）。
    pub(in crate::type_check) fn check_method_sigs(
        &mut self,
        cls_name: &str,
        method_name: &str,
        sigs: &[FnSig],
        is_static: bool,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
    ) -> Option<InferredType> {
        self.check_method_sigs_of(cls_name, method_name, sigs, is_static, None, arg_data, args)
    }

    /// [`Self::check_method_sigs`] の、レシーバの可変性も見る形（`recv` は呼び先の式 `obj.m`・インスタンスの呼び出しのとき）。
    #[allow(clippy::too_many_arguments)]
    fn check_method_sigs_of(
        &mut self,
        cls_name: &str,
        method_name: &str,
        sigs: &[FnSig],
        is_static: bool,
        recv: Option<&Expr>,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
    ) -> Option<InferredType> {
        // 宣言の中の `Self` はレシーバのクラスの型。⚠ 以前は戻り値だけ読み替えたので、`fn f(self, let xs: list[Self])` に
        //   `list[C]` を渡すと `expects 'list[Self]' but got 'list[C]'` の偽のエラーで、`Self` の仮引数にはクラスのインスタンスで
        //   ない値（`c.eq(3)`）が検査なしで入った（open_bugs.md の #37・#96）
        let written = sigs;
        let sigs: &[FnSig] = &{
            let map = crate::type_check::type_subst::self_subst(Self::instance_type_of(cls_name));
            written.iter().map(|s| s.subst(&map)).collect::<Vec<_>>()
        };
        // 展開（`c.m(*xs)`）の個数は実行時に決まる（関数の呼び出しと同じ）。⚠ 以前は展開を 0 個と数えて、個数のエラーにした（open_bugs.md の #180）
        if Self::has_spread_arg(args) {
            return self.spread_call_return(sigs);
        }
        // 可変長引数エントリを除いた通常引数のみでカウント
        let normal_args: Vec<_> = arg_data
            .iter()
            .filter(|(k, _)| k.as_deref() != Some("..."))
            .collect();
        let variadic_entry = arg_data.iter().find(|(k, _)| k.as_deref() == Some("..."));
        let effective_count = if is_static {
            normal_args.len()
        } else {
            normal_args.len() + 1
        };
        let count_matching: Vec<FnSig> = sigs
            .iter()
            // ⚠ 外部言語・組み込みの可変長（`*args` / `**kwargs`）なら引数の上限は無い。Arrow のメソッドの可変長は
            //   `... = a, b` でしか受けない（open_bugs.md の #36）
            .filter(|s| {
                effective_count >= s.required_count
                    && (s.accepts_extra_positional() || effective_count <= s.params.len())
            })
            .cloned()
            .collect();
        if count_matching.is_empty() {
            // Arg count mismatch: for instance/class methods subtract 1 to exclude implicit self/cls
            let implicit = usize::from(!is_static);
            if sigs.len() == 1 {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::CallArgCountMismatch {
                        func_name: format!("{cls_name}.{method_name}"),
                        expected_min: sigs[0].required_count.saturating_sub(implicit),
                        expected_max: sigs[0].params.len().saturating_sub(implicit),
                        got: normal_args.len(),
                        keyword_variadic: sigs[0].keyword_variadic(),
                    }),
                    span: None,
                });
            } else {
                let available = sigs
                    .iter()
                    .map(|s| s.params.len().saturating_sub(implicit))
                    .collect();
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::NoMatchingOverload {
                        func_name: format!("{cls_name}.{method_name}"),
                        got: normal_args.len(),
                        available,
                    }),
                    span: None,
                });
            }
            return None;
        }
        // 引数の名前が合わない候補を除く（open_bugs.md #194）。⚠ 以前はメソッドとコンストラクタの無い名前を黙って飛ばしたので、
        //   `c.m(typo=1)` が実行時の `TypeError` だった
        let implicit = usize::from(!is_static);
        let keys: Vec<Option<&str>> = normal_args.iter().map(|(k, _)| k.as_deref()).collect();
        let exprs: Vec<Option<&Expr>> = (0..normal_args.len()).map(|i| Self::arg_expr(args, i)).collect();
        let count_matching = self.sigs_with_arg_names(&format!("{cls_name}.{method_name}"), count_matching, implicit, &keys, &exprs);
        // ⚠ 個数で 1 本に絞れないときは**実引数の型**で絞る（タスク 5.7・検体 `C12`）。
        let count_matching = self.narrow_overloads_by_arg_types(
            &format!("{cls_name}.{method_name}"),
            count_matching,
            arg_data,
            !is_static,
        );
        // 引数で選んだ定義が `mut self` なのに、レシーバが変更できない（open_bugs.md の #64・2026-12-23）。定義が全部 `mut self` なら
        // `infer_receiver` がもうエラーにしている。⚠ 以前は選んだ後に見なかったので、実行時に `let self` の別の定義が走った
        if let Some(Expr::Attr { object, attr_span, span, .. }) = recv {
            if Self::all_sigs_mutate_self(&count_matching) && !Self::all_sigs_mutate_self(sigs) {
                self.report_mut_self_receiver(object, method_name, if attr_span.line != 0 { attr_span } else { span });
            }
        }
        if count_matching.len() != 1 {
            return None;
        }
        let sig = &count_matching[0];
        // 可変長引数の型チェック
        if let (Some((_, IT::ListOf(elem_ty))), Some(expected_elem_ty)) =
            (variadic_entry, &sig.variadic_type)
        {
            // ⚠ これは**要素型同士**の比較で、仮引数への束縛ではない（実行時に
            //    `__cast__` は挟まらない）ので `Site::Other`。
            if !self.types_compatible(elem_ty, expected_elem_ty, Site::Other) {
                self.report_error_at_opt(Self::variadic_arg_expr(args), StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::CallArgTypeMismatch {
                        func_name: format!("{cls_name}.{method_name}"),
                        param_index: usize::MAX,
                        expected: expected_elem_ty.clone(),
                        got: *elem_ty.clone(),
                    }),
                    span: None,
                });
            }
        }
        // ── 引数の型検査（0-4）─────────────────────────────────────────────
        // ⚠⚠ ここは長らく**個数と `SelfType` しか見ていなかった**ので、インスタンス／
        //    クラス／`static` すべてのメソッドで引数型が素通りしていた（実測）。
        //    検査内容は `check_call_args`（自由関数側）と揃える。
        // ⚠ `self`/`cls` の分だけ添字がずれる。`implicit` は arity 検査と**同じ規約**。
        let mut positional_idx = 0usize;
        for (arg_i, (key, arg_ty)) in normal_args.iter().enumerate() {
            let param_idx = match key {
                // キーワード引数は**名前で**引く（位置で数えると別の仮引数を見る）。知らない名前がここに来るのは、それも受ける
                // 外部言語・組み込みの可変長だけ（受けないものは `sigs_with_arg_names` がエラーにした）。
                Some(kwarg_name) => match sig.params.iter().position(|(n, _)| n == kwarg_name) {
                    Some(i) => i,
                    None => continue,
                },
                None => {
                    let i = positional_idx + implicit;
                    positional_idx += 1;
                    i
                }
            };
            let Some((_, Some(expected))) = sig.params.get(param_idx) else {
                continue;
            };
            // ⚠ protocol 期待型は適合検査へ回す（`check_expected` の doc）。
            let expected = expected.clone();
            let mutable = sig.param_mutable.get(param_idx).copied().unwrap_or(false);
            let ctx = format!("argument to `{cls_name}.{method_name}`");
            // `Self` と書いた仮引数は、レシーバと同じクラスのインスタンスだけを受ける（`new_type` も別のクラス）
            let written_self = written
                .iter()
                .any(|s| s.params.get(param_idx).is_some_and(|(n, t)| *n == sig.params[param_idx].0 && *t == Some(InferredType::SelfType)));
            if written_self {
                let same = match arg_ty {
                    InferredType::NamedInstance(got) => got == cls_name,
                    // protocol の要求の `Self` は、実装したクラスが分からない
                    _ => self.registry.is_protocol(cls_name) || self.check_expected_param(arg_ty, &expected, mutable, &ctx),
                };
                if !same {
                    self.report_error_at_opt(Self::arg_expr(args, arg_i), StaticTypeError {
                        kind: TypeErrorKind::Call(CallError::SelfTypeMismatch {
                            method: method_name.to_string(),
                            param_name: sig.params[param_idx].0.clone(),
                            expected_class: cls_name.to_string(),
                            got_class: arg_ty.to_string(),
                        }),
                        span: None,
                    });
                }
                continue;
            }
            // `new_type` の値（`Meter`）は値の部分を渡す（D-17・2-9）
            // `let` 仮引数は `__cast__[T]` を持つクラスのインスタンスも受ける（関数と同じ・open_bugs.md #15）
            if !self.check_expected_param(arg_ty, &expected, mutable, &ctx)
                && !self.accept_as_base_arg(Self::arg_expr(args, arg_i), arg_ty, &expected, mutable)
            {
                self.report_error_at_opt(Self::arg_expr(args, arg_i), StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::CallArgTypeMismatch {
                        func_name: format!("{cls_name}.{method_name}"),
                        // 呼び出し側から見た位置に直す（`self` を数えない）。
                        param_index: param_idx.saturating_sub(implicit),
                        expected,
                        got: (*arg_ty).clone(),
                    }),
                    span: None,
                });
            } else {
                self.mark_arg_cast(Self::arg_expr(args, arg_i), arg_ty, &expected, mutable);
            }
        }
        self.check_method_mut_args(cls_name, method_name, sig, implicit, &normal_args, args);
        sig.return_type.clone()
    }
}
