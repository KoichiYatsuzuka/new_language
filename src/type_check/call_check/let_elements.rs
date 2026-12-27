// type_check/call_check/let_elements.rs — 組み込みと演算子が関数へ渡す `let` の値が、`mut` の仮引数へ渡らないことの検査（open_bugs.md の #102）。
//
// 書いた呼び出し（`f(xs)`）は `check_mut_param_arg` が止める。ここは、呼び出しの形をしていない所:
// - `map(f, xs)` / `filter(f, xs)` / `sorted(xs, key=f)` / `min` / `max`: `xs` の要素を `f` へ渡す
// - 演算子の特殊メソッド: `a + xs`・`xs in a`・`a == xs`・`a[xs] = v` の `xs`
//   （`a[xs]` の読みは、メソッドの呼び出しとして検査する・`check_instance_method_call`。`a[k] = v` の `v` は、代入なので写して渡す）
//
// 要素の型が仮引数の型に合うかも、同じ所で見る（`map(half, ["a"])`・open_bugs.md の #202。型が `function` の値は、呼ぶときに
// `src/interpreter/functions/arg_types.rs` が照らす）。
//
// `let` / `mut` のうち、型だけでは分からない形（型が `function` の値・多重定義・`Signal` のハンドラ）は、実行時に確かめる
// （`src/interpreter/functions/let_args.rs`）。

use super::*;

impl TypeChecker {
    /// 要素を関数へ渡す組み込み `name` の呼び出し。
    pub(super) fn check_let_elements(&mut self, name: &str, args: &[CallArg], arg_data: &[(Option<String>, InferredType)]) {
        // 展開（`*xs`）があると、引数の位置が決まらない
        if args.len() != arg_data.len() || Self::has_spread_arg(args) {
            return;
        }
        let positional: Vec<usize> = (0..args.len()).filter(|&i| arg_data[i].0.is_none()).collect();
        let (callback, items) = match name {
            "map" | "filter" => match positional.split_first() {
                Some((f, rest)) => (*f, rest.to_vec()),
                None => return,
            },
            "sorted" | "min" | "max" => match arg_data.iter().position(|(k, _)| k.as_deref() == Some("key")) {
                Some(key) => (key, positional),
                None => return,
            },
            _ => return,
        };
        let InferredType::Function { params: Some(params), .. } = &arg_data[callback].1 else { return };
        let params = params.clone();
        // `min(a, b, key=f)` は引数そのものを渡す
        let direct = matches!(name, "min" | "max") && items.len() > 1;
        for (n, &i) in items.iter().enumerate() {
            let param = if name == "map" { params.get(n) } else { params.first() };
            let ty = &arg_data[i].1;
            if let Some(param) = param {
                let given = if direct { ty.clone() } else { self.iter_element_type(ty) };
                self.check_element_type(&callable_name(args[callback].expr()), if name == "map" { n } else { 0 }, param, (args[i].expr(), &given));
            }
            let passed = match ty {
                _ if direct => ty.clone(),
                InferredType::ListOf(_)
                | InferredType::FixedListOf(_)
                | InferredType::ListLikeOf(_)
                | InferredType::SetOf(_)
                | InferredType::FrozenSetOf(_)
                | InferredType::Tuple(_) => self.iter_element_type(ty),
                // 変数でない式なら、どの値から来るかを後で確かめる（`temp_writes.rs`）
                InferredType::IteratorOf(e) if self.path_is_mutable(args[i].expr()).is_none() || self.held(args[i].expr()) => (**e).clone(),
                // イテレータの要素・文字列の 1 文字は、その場で作った値かもしれない
                _ => continue,
            };
            let Some(param) = param.filter(|p| p.mutable) else { continue };
            self.report_let_into_mut(args[i].expr(), &passed, &callable_name(args[callback].expr()), &param.name);
        }
    }

    /// 関数 `func` の `index` 番目の仮引数 `param` へ渡る値（`given`: それを出す式と、値の型）の型を照らす。
    fn check_element_type(&mut self, func: &str, index: usize, param: &FnTypeParam, given: (&Expr, &InferredType)) {
        let (at, got) = given;
        // 要素の型が分からない値（注釈の無い仮引数など）は、呼ぶときに照らす
        if *got == InferredType::Unresolved || param.ty == InferredType::Any {
            return;
        }
        let site = if param.mutable { Site::MutParam } else { Site::LetParam };
        if self.types_compatible(got, &param.ty, site) || !param.mutable && self.converts_for_param(got, &param.ty) {
            return;
        }
        self.report_error_at(at, StaticTypeError {
            kind: TypeErrorKind::Call(CallError::CallArgTypeMismatch {
                func_name: func.to_string(),
                param_index: index,
                expected: param.ty.clone(),
                got: got.clone(),
            }),
            span: None,
        });
    }

    /// `expr`（関数へ渡るのは型 `passed` の値）が `let` の値なら、`mut` の仮引数 `param` へ渡せないことを報告する。
    fn report_let_into_mut(&mut self, expr: &Expr, passed: &InferredType, func: &str, param: &str) {
        if Self::mut_arg_exempt(passed) {
            return;
        }
        match self.path_is_mutable(expr) {
            Some(false) if !matches!(self.infer_quietly(expr), InferredType::IteratorOf(_)) => {}
            // `let` の変数で受けたイテレータも、要素がどの値から来るかは、作った式で決まる
            _ => return self.note_mut_arg(expr, func, param),
        }
        self.report_error_at(expr, StaticTypeError {
            kind: TypeErrorKind::Call(CallError::CallMutParamWithImmutableArg { func_name: func.to_string(), param_name: param.to_string() }),
            span: None,
        });
    }

    /// 二項演算 `left op right` の、特殊メソッドが受ける側の被演算子。実行時と同じく左の `__add__` が先で、左がクラスのインスタンスで
    /// なければ右の `__radd__`。`in` は右の `__contains__` が左を受ける。
    pub(in crate::type_check) fn check_let_operand(&mut self, op: &BinOp, left: (Option<&Expr>, &InferredType), right: (Option<&Expr>, &InferredType)) {
        if matches!(op, BinOp::In | BinOp::NotIn) {
            return self.check_let_into_method(right.1, &["__contains__"], left);
        }
        // `!=` は、`__ne__` が無ければ `__eq__`
        let forward: &[&str] = match op {
            BinOp::NotEq => &["__ne__", "__eq__"],
            BinOp::Eq => &["__eq__"],
            _ => match op.dunder_pair() {
                Some((forward, reflected)) => {
                    let own = self.class_and_subst(left.1).is_some_and(|(c, _)| self.operator_method_sigs(&c, forward).is_some());
                    return match own {
                        true => self.check_let_into_method(left.1, &[forward], right),
                        false => self.check_let_into_method(right.1, &[reflected], left),
                    };
                }
                None => return,
            },
        };
        self.check_let_into_method(left.1, forward, right);
    }

    /// `object[index] = v` の `index`（`__setitem__` の 1 つ目の引数）。
    pub(in crate::type_check) fn check_let_key(&mut self, object: &Expr, index: &Expr) {
        let recv = self.infer_quietly(object);
        if !matches!(recv, InferredType::NamedInstance(_) | InferredType::GenericInstance { .. } | InferredType::Union(_)) {
            return;
        }
        let key = self.infer_quietly(index);
        self.check_let_into_method(&recv, &["__setitem__"], (Some(index), &key));
    }

    /// `recv` の特殊メソッド（`methods` のうち、持っている最初のもの）の 1 つ目の引数へ `operand` を渡す。多重定義は、型の合う定義が
    /// 全部 `mut` のときだけエラー。
    fn check_let_into_method(&mut self, recv: &InferredType, methods: &[&str], operand: (Option<&Expr>, &InferredType)) {
        let (Some(expr), ty) = operand else { return };
        if let InferredType::Union(members) = recv {
            for m in members.clone() {
                self.check_let_into_method(&m, methods, operand);
            }
            return;
        }
        let Some((class, subst)) = self.class_and_subst(recv) else { return };
        // Python のクラスのメソッドは `let` / `mut` を持たない（スタブの仮引数の印は、呼び出しの決まりではない）
        if self.registry.is_cpython_class(&class) {
            return;
        }
        let Some((method, sigs)) = methods.iter().find_map(|m| Some((*m, self.operator_method_sigs(&class, m)?))) else { return };
        let fitting: Vec<&FnSig> = sigs.iter().filter(|s| self.operand_fits(s, &subst, ty)).collect();
        let mutable = |s: &&FnSig| s.param_mutable.get(1).copied().unwrap_or(false);
        if fitting.is_empty() || !fitting.iter().all(mutable) {
            return;
        }
        let param = fitting[0].params.get(1).map(|(n, _)| n.clone()).unwrap_or_default();
        self.report_let_into_mut(expr, ty, &format!("{class}.{method}"), &param);
    }
}

/// エラーに出す、関数の式の名前。
fn callable_name(e: &Expr) -> String {
    match e {
        Expr::Ident { name, .. } => name.clone(),
        Expr::Attr { attr, .. } => attr.clone(),
        _ => "<function>".to_string(),
    }
}
