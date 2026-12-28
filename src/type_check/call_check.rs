use crate::ast::{BinOp, CallArg, Expr};
use crate::type_check::types::InferredType as IT;

use super::errors::{CallError, MutabilityError, OperationError, StaticTypeError, TypeErrorKind};
use super::types::{FnSig, FnTypeParam, InferredType};
use super::type_utils::Site;
use super::TypeChecker;

mod methods;
mod arg_names;
mod args;
mod templates;
mod variadic;
mod overloads;
mod builtin_calls;
mod builtin_returns;
mod builtin_templates;
mod py_values;
mod callables;
mod receiver;
mod let_elements;
mod operand_methods;
mod steps;

use self::args::*;

impl TypeChecker {
    /// 関数呼び出し式の型を推論し、引数の型・個数・Self 型パラメータを検査する。
    pub(super) fn infer_call(
        &mut self,
        func: &Expr,
        args: &[CallArg],
        node_id: u32,
    ) -> InferredType {
        // __freeze__ may only be invoked via the `freeze` keyword, never as a direct call.
        let freeze_span = match func {
            // 属性名を指す（diagnostic_position_plan.md の 3-5）。
            Expr::Attr { attr, span, attr_span, .. } if attr == "__freeze__" => {
                Some(if attr_span.line != 0 { attr_span.clone() } else { span.clone() })
            }
            Expr::Ident { name, .. } if name == "__freeze__" => None,
            _ => {
                // Not a __freeze__ call — proceed normally.
                #[allow(clippy::needless_return)]
                return self.infer_call_inner(func, args, node_id);
            }
        };
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Call(CallError::DirectFreezeCall),
            span: freeze_span,
        });
        InferredType::Unresolved
    }

    /// [`Self::infer_call`] の本体。レシーバ → 呼び先の値 → 引数 → 呼び先の種類ごとの検査の順に進む（各段は `receiver.rs` と
    /// `steps.rs`）。
    fn infer_call_inner(&mut self, func: &Expr, args: &[CallArg], node_id: u32) -> InferredType {
        // `assume` を確かめるモードの `Sorted.__checked__assumed(x, "a.ar:3")` は `x` をそのまま返す（書けない名前なので、
        // `type_check::refine::lower` が足したものだけ）。型も `x` のもの: 述語の仮引数の型にすると、モードで型が変わる
        if matches!(func, Expr::Attr { attr, .. } if attr == crate::dep_syntax::TAG_ASSUMED) {
            let types: Vec<InferredType> = std::iter::once(func).chain(args.iter().map(CallArg::expr)).map(|e| self.infer(e)).collect();
            return types.into_iter().nth(1).unwrap_or(InferredType::Unresolved);
        }
        let recv = match self.infer_receiver(func, args) {
            Ok(recv) => recv,
            Err(known) => return known,
        };
        let func_name = self.callee_name(func);
        let method_of_value = self.is_method_of_value(func);
        // 呼び先の名前がローカルの値（仮引数など）なら、同じ名前の最上位の宣言では検査しない（open_bugs.md の #84）
        let local_value = matches!(func, Expr::Ident { name, .. } if self.local_value_hides(name));

        // Only evaluate func type when not a method call. For method calls the object
        // was already inferred above; re-calling self.infer(func) would re-evaluate
        // the object expression and potentially duplicate errors.
        let func_type = if recv.method.is_none() {
            // 呼び先の属性式は「読み」ではない（`attr_is_callee` の doc・10-14）。
            self.attr_is_callee = matches!(func, Expr::Attr { .. });
            let t = self.infer(func);
            self.attr_is_callee = false;
            t
        } else {
            InferredType::Unresolved
        };
        // ⚠ 呼び出せない型を弾く（タスク 7.1・検体 `C13`）。
        self.check_callable(&func_type);
        if let (Expr::Ident { name, span, .. }, IT::Function { .. }) = (func, &func_type) {
            self.note_held_method_call(name, span);
        }
        if let Expr::Attr { object, attr, node_id: attr_id, .. } = func {
            let protocol = recv.protocol.as_ref().and_then(|(p, a)| self.protocol_members(p, a));
            let protocol_field = protocol.is_some_and(|(fields, _)| fields.contains_key(attr));
            // クラスのメンバーで、メソッドでないもの
            let class_field = recv.protocol.is_none() && recv.method.as_ref().is_some_and(|(c, m)| !self.collect_class_method_sigs(c).contains_key(m));
            if (matches!(func_type, IT::Function { .. }) || protocol_field || class_field) && self.module_path_of_expr(object).is_none() {
                self.annotations.set_held_call(*attr_id);
            }
        }

        self.note_untyped_call(func, &func_type, recv.method.is_some(), node_id);

        let (arg_data, spread_elems) = self.infer_call_args(args);

        // Python の関数・メソッド・クラスへ Arrow の list / dict / set をキャストせずに渡さない（D-12・2-11）。⚠ 呼ぶ先が
        //   Python と型で分かるときだけ（`from m import f` した `f(xs)` などは実行時の `TypeError`）
        let python_callee = recv.builtin.as_ref().is_some_and(|(recv, _, _)| self.is_python_value(recv))
            || matches!(&func_type, InferredType::TypeValOf(inner) if self.is_python_value(inner));
        if python_callee {
            let callee = func_name.as_deref().unwrap_or("the Python call");
            self.check_python_call_args(callee, args, &arg_data, &spread_elems);
        }

        if !local_value {
            self.check_named_call_args(func, args, &arg_data);
        }

        // ⚠ 組み込みコレクションメソッドの引数型（タスク 5.2c・検体 `L14`）。
        let mut builtin_ret: Option<InferredType> = None;
        if let Some((recv_ty, method, span)) = recv.builtin {
            self.check_builtin_collection_method_args(&recv_ty, &method, &arg_data, args, &span);
            // ★ 戻り値型も分かる範囲で付ける。
            builtin_ret = crate::type_check::builtin_method_types::builtin_collection_method_return(&recv_ty, &method, &arg_data);
            // 表のメンバー（特殊メソッドと `count` / `index`・6-6）は、表のシグネチャで引数と戻り値を検査する
            // （実行時は `call_builtin_member`）
            if builtin_ret.is_none() {
                builtin_ret = self.builtin_member_call(&recv_ty, &method, &arg_data, args);
            }
        }

        self.annotate_call(node_id, func, &func_type, func_name.as_deref(), recv.method.as_ref(), recv.is_instance, &arg_data);

        // ── テンプレート実体化呼び出し（`f[int](…)` / `Box[int](…)`）────────────
        // ⚠ `func_name` は `Expr::Ident` / `Expr::Attr` しか拾わないので、この形は
        //    下の経路すべてを素通りする。型引数で置換したシグネチャと突き合わせる。
        // ⚠ 戻り値型は従来どおり `Unresolved` のまま返す。`NamedInstance(base)` に
        //    変えるとフィールド型が `T`（= 呼び出し点では未知のクラス名）として下流へ
        //    流れ、`a.v = "s"` などが偽エラーになる（型変数の実体化は別タスク）。
        if let Expr::TemplateInstantiate { base, type_args } = func {
            if let Some(name) = self.template_base_name(base) {
                let name = name.to_string();
                self.check_template_call_args(&name, type_args, &arg_data, args);
                // ⚠ タスク 2.1: 結果型を返す（以前は常に `Unresolved` を捨て返していた）。
                return self.template_call_result_type(&name, type_args);
            }
            return InferredType::Unresolved;
        }

        // ⚠⚠ **直接の関数名呼び出しは `check_call_args` に残す**（タスク 2.2）。
        //    2.2 で関数名に `Function` 型を付けたため、`f(1)` のような**直接呼び出し**が
        //    下の `Function` アーム（= 関数**値**用の `check_fn_type_call`）へ迂回し、
        //    可変長引数が `takes 0 argument(s)` になる／`mut` 引数の判定が変わる等で
        //    **13 例題が壊れた**（実測）。`check_fn_type_call` は「シグネチャだけ判っている
        //    関数値」（import したモジュールのメンバ等）用で、`check_call_args` の方が
        //    可変長・既定値・`mut` 引数・オーバーロードを正しく扱う。
        //    ⇒ 名前が `fn_sigs` に在るなら従来どおり下の `check_call_args` へ落とす。
        // ★ 組み込みコレクションのメソッドで戻り値型が判ったものは、ここで確定させる
        //   （`func_type` は `Unresolved` なので下の分岐では何も付かない）。
        if let Some(ret) = builtin_ret {
            return ret;
        }
        if let Some(ret) = self.call_builtin_fn(func, args, &arg_data, &spread_elems) {
            return ret;
        }
        // Python の関数の `@overload`（`pd.read_csv(path)` は `DataFrame`・1-3）
        if let Some(ret) = self.select_py_overload(func, args, &arg_data) {
            return ret;
        }
        let direct_fn_call = matches!(func, Expr::Ident { .. })
            && func_name
                .as_deref()
                .is_some_and(|n| self.visible_fn_sigs(n).is_some());
        if !direct_fn_call {
            if let Some(ret) = self.call_value(func_type, func_name.as_deref(), args, &arg_data) {
                return ret;
            }
        }

        // 引数の型で 1 つに決まったオーバーロードの戻り値の型。⚠ 以前は個数で決まらない組の結果が「分からない」で、
        // `let s: str = twice(3)`（`int` の定義）が黙って通った（open_bugs.md の #62・2026-12-23）
        let mut chosen_ret = None;
        if let (Some((_, ref method_name)), Some((pname, pargs))) = (&recv.method, &recv.protocol) {
            return self.check_protocol_method_call(pname, pargs, method_name, args, &arg_data);
        }
        if let Some((ref cls_name, ref method_name)) = recv.method {
            return self.call_class_method(cls_name, method_name, recv.is_instance.then_some(func), args, &arg_data, node_id);
        } else if let Some(fname) = func_name.as_ref().filter(|_| !method_of_value && !local_value) {
            // ⚠⚠ **テンプレートを型引数なしで呼んだ場合はここで打ち切る。**
            //    Arrow に暗黙実体化は無く、実行時も
            //    `TemplateError: template must be called with explicit type arguments` になる。
            //    打ち切らないとシグネチャの型変数（`T`）が具体型と突き合わされて
            //    `argument 0 of 'Box.__init__' expects 'T' but got 'int'` という
            //    **型変数を漏らした読めないメッセージ**になる（実測）。
            if self
                .registry
                .template_params(fname)
                .is_some_and(|p| !p.is_empty())
            {
                // 関数は、呼び先を推論したとき（`infer_ident`・`infer_attr`）に報告してある
                if !self.is_template_fn(fname) {
                    self.report_error(StaticTypeError {
                        kind: TypeErrorKind::Call(CallError::TemplateMissingTypeArgs { name: fname.clone() }),
                        span: None,
                    });
                }
                return InferredType::Unresolved;
            }
            chosen_ret = self.check_call_args(fname, &arg_data, args);
            self.bake_literal_defaults(fname, args, node_id);
            self.mark_trivial_fn_bind(fname, &arg_data, args, node_id);
            self.bake_kw_order(fname, &arg_data, args, node_id);
        }

        if let Some(fname) = func_name.as_ref().filter(|_| !local_value) {
            if let Some(ty) = self.call_type_name(fname, args, &arg_data) {
                return ty;
            }
        }

        if let Some(ret) = chosen_ret {
            return ret;
        }
        func_name
            .as_deref()
            .and_then(|n| self.visible_fn_sigs(n))
            .and_then(|sigs| {
                let call_count = arg_data
                    .iter()
                    .filter(|(k, _)| k.as_deref() != Some("..."))
                    .count();
                let matching: Vec<_> = sigs
                    .iter()
                    .filter(|s| {
                        call_count >= s.required_count
                            && (s.accepts_extra_positional() || call_count <= s.params.len())
                    })
                    .collect();
                if matching.len() == 1 {
                    matching[0].return_type.clone()
                } else {
                    None
                }
            })
            .unwrap_or(InferredType::Unresolved)
    }
}
