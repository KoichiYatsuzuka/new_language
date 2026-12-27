// type_check/call_check/builtin_returns.rs — 組み込み関数の呼び出しの結果の型。
//
// 分からないときは `None`（結果は `Unresolved` で、どの型の変数にも入る）。引数の型から決まるものは、ここに足すこと（open_bugs.md の #180）。

use super::*;
use crate::ast::BinOp;
use crate::type_check::binop_types::{infer_binop_result, int_pow_result};

impl TypeChecker {
    /// 組み込み関数 `name` の呼び出しの結果の型。`spread` は、展開した引数（`*xs` / `**d`）の要素の型。
    pub(super) fn builtin_fn_return(
        &mut self,
        name: &str,
        arg_data: &[(Option<String>, InferredType)],
        args: &[CallArg],
        spread: &[InferredType],
    ) -> Option<InferredType> {
        use InferredType as T;
        if Self::has_spread_arg(args) {
            return match name {
                "min" | "max" if arg_data.is_empty() => self.joined(spread.to_vec()),
                "dict" if arg_data.is_empty() && args.iter().all(|a| matches!(a, CallArg::KwSpread(_))) => {
                    Some(T::DictOf(Box::new(T::Str), Box::new(self.joined(spread.to_vec())?)))
                }
                // 引数の型によらないもの
                _ => crate::type_check::builtins::return_type(name)
                    .filter(|t| !matches!(t, T::ListOf(_) | T::SetOf(_) | T::FrozenSetOf(_) | T::DictOf(..))),
            };
        }
        match name {
            "getattr" => self.getattr_type(arg_data, args),
            // `map(len, xs)`: 組み込み関数の結果は、要素を渡した呼び出しと同じ
            "map" if arg_data.first().is_some_and(|(_, t)| !matches!(t, T::Function { .. } | T::TypeValOf(_))) => {
                let Some(Expr::Ident { name: f, .. }) = Self::arg_expr(args, 0) else { return None };
                if f == "map" || self.lookup(f).is_some() || self.visible_fn_sigs(f).is_some() {
                    return None;
                }
                let items: Vec<_> = arg_data[1..].iter().map(|(_, t)| (None, self.iter_element_type(t))).collect();
                let made = self.builtin_return_by_types(f, &items, None)?;
                Some(T::IteratorOf(Box::new(made)))
            }
            _ => self.builtin_return_by_types(name, arg_data, Self::arg_expr(args, 1)),
        }
    }

    /// `getattr(obj, name[, default])`。名前がリテラルなら `obj.name` の型（既定値があれば合わせた型）、読む名前が実行時に決まるなら `Any`。
    fn getattr_type(&mut self, arg_data: &[(Option<String>, InferredType)], args: &[CallArg]) -> Option<InferredType> {
        let (object, attr) = (Self::arg_expr(args, 0)?, Self::arg_expr(args, 1)?);
        if arg_data.first()?.1 == InferredType::Unresolved {
            return None;
        }
        let Expr::Str(attr) = attr else { return Some(InferredType::Any) };
        let span = crate::token::Span::unknown();
        let read = Expr::Attr {
            object: Box::new(object.clone()),
            attr: attr.to_string(),
            span: span.clone(),
            attr_span: span,
            cache: Default::default(),
            node_id: 0,
        };
        let found = match self.infer_quietly(&read) {
            InferredType::Unresolved => return Some(InferredType::Any),
            t => t,
        };
        match arg_data.get(2) {
            Some((_, default)) => self.joined(vec![found, default.clone()]),
            None => Some(found),
        }
    }

    /// どれかの型 `types` の値の型。分からない型が混ざれば `None`。
    pub(super) fn joined(&self, types: Vec<InferredType>) -> Option<InferredType> {
        if types.iter().any(|t| matches!(t, InferredType::Unresolved | InferredType::Any)) {
            return None;
        }
        Some(self.join_elem_types(types)).filter(|t| *t != InferredType::Unresolved)
    }

    /// `next(it)` の型。
    pub(super) fn next_type(&self, it: &InferredType) -> Option<InferredType> {
        match it {
            InferredType::IteratorOf(e) => Some((**e).clone()).filter(|t| *t != InferredType::Unresolved),
            t => self.no_arg_method_return(t, "__next__"),
        }
    }

    /// クラス・protocol の値 `ty` のメソッド `method`（引数なし）の戻り値の型。
    fn no_arg_method_return(&self, ty: &InferredType, method: &str) -> Option<InferredType> {
        let resolved = self.resolve_protocols(ty);
        let sigs = match &resolved {
            InferredType::Protocol(p, args) => self.protocol_members(p, args)?.1.get(method)?.clone(),
            _ => {
                let (class, subst) = self.class_and_subst(ty)?;
                let sigs = self.registry.class_methods(&class)?.get(method)?;
                sigs.iter().map(|s| s.subst(&subst)).collect()
            }
        };
        match sigs.as_slice() {
            [only] => only.return_type.clone().filter(|t| *t != InferredType::Unresolved),
            _ => None,
        }
    }

    /// `dict(..)` の型。元は、辞書か、2 つ組の反復。名前つき引数はキーが `str`。
    fn dict_type(&self, arg_data: &[(Option<String>, InferredType)]) -> Option<InferredType> {
        use InferredType as T;
        let (mut keys, mut values) = (Vec::new(), Vec::new());
        for (key, t) in arg_data {
            let (k, v) = match (key, t) {
                (Some(_), v) => (T::Str, v.clone()),
                (None, T::DictOf(k, v) | T::PyDict(k, v)) => ((**k).clone(), (**v).clone()),
                (None, t) => match self.iter_element_type(t) {
                    T::Tuple(kv) if kv.len() == 2 => (kv[0].clone(), kv[1].clone()),
                    T::ListOf(e) => ((*e).clone(), (*e).clone()),
                    _ => return None,
                },
            };
            // 空の `{}` は、ほかの組の型に合わせる
            if k != T::Never {
                keys.push(k);
                values.push(v);
            }
        }
        if keys.is_empty() {
            return Some(T::DictOf(Box::new(T::Never), Box::new(T::Never)));
        }
        Some(T::DictOf(Box::new(self.joined(keys)?), Box::new(self.joined(values)?)))
    }

    /// 組み込み**関数**の戻り値型（分かるものだけ）。宣言がテンプレートのもの（`enumerate` / `sum` …）は引数から型引数を決め
    /// （`builtin_templates.rs`）、`zip` / `map` などはここで組み立て、他は宣言ファイル `builtins.ars` の戻り値の型（`builtins::return_type`）。
    ///
    /// ⚠⚠ **`enumerate` / `zip` に型が付いていなかった**ので、
    /// `for i, c in enumerate(xs):` のループ変数が `Unresolved` 止まりになり、
    /// `str(i) + c` のような普通の式で型特化も検査も効かなかった。
    ///
    /// ⚠ 実行時の値は `Value::Generator` なので **`ListOf` ではなく `IteratorOf`** を返す。
    /// `ListOf` にすると `len()` や添字が静的に通ってしまい、実行時に落ちる
    /// （「反復すると T が出る」以上のことを約束しない型が要る）。
    ///
    /// ⚠ 判らない引数は `Any` にする（`Unresolved` は万能受容体になり検査を消す）。
    fn builtin_return_by_types(
        &self,
        name: &str,
        arg_data: &[(Option<String>, InferredType)],
        exponent: Option<&Expr>,
    ) -> Option<InferredType> {
        use InferredType as T;
        // 要素型を引く。判らなければ `Any`。
        let elem = |t: &T| -> T {
            match self.iter_element_type(t) {
                T::Unresolved => T::Any,
                other => other,
            }
        };
        // 並びを受け取る関数（`sum` / `max` / `sorted` / `list` …）は、宣言がテンプレート（open_bugs.md の #201）
        if let Some(decl) = crate::type_check::builtins::template(name) {
            return self.builtin_template_return(name, &decl, arg_data);
        }
        match name {
            // `zip(a, b, ...)` → 各列の要素を並べたタプルの列。
            "zip" => {
                if arg_data.is_empty() {
                    return None;
                }
                let ts: Vec<T> = arg_data.iter().map(|(_, t)| elem(t)).collect();
                Some(T::IteratorOf(Box::new(T::Tuple(ts))))
            }
            // 真偽を返す Python の組み込み（python_builtins_plan.md のフェーズ 2）。
            "isinstance" | "hasattr" | "issubclass" | "callable" => Some(T::Bool),
            // 変換・遅延の組み込み（タスク 3-3）。`map` は `f` の型に戻り値があるときだけ
            "map" => match arg_data.first()? {
                (None, T::Function { return_type, .. }) => Some((**return_type).clone()),
                (None, T::TypeValOf(made)) => Some((**made).clone()),
                _ => None,
            }
            .filter(|t| !matches!(t, T::Unresolved | T::Any))
            .map(|t| T::IteratorOf(Box::new(t))),
            // `Ok(x)` / `Err(x)` は `Result[typeof(x), ⊥]` / `Result[⊥, typeof(x)]`（`⊥` は何へでも上がる）。宣言の
            // `Result[T, E]` と中身を照らす（open_bugs.md の #44。以前は `Unresolved` で、`-> Result[int, str]` の
            // `return Ok("s")` が通った）。⚠ 注釈の無い束縛では `⊥` を `Unresolved` へ開く（`open_never_to_any`）。
            "Ok" | "Err" => match arg_data {
                [(None, t)] if name == "Ok" => Some(T::Result(Box::new(t.clone()), Box::new(T::Never))),
                [(None, t)] => Some(T::Result(Box::new(T::Never), Box::new(t.clone()))),
                _ => None,
            },
            "hash" | "ord" => Some(T::Int),
            "chr" | "hex" | "oct" | "bin" | "ascii" | "format" => Some(T::Str),
            "abs" => match arg_data {
                [(None, T::Int)] => Some(T::Int),
                [(None, T::Bool)] => Some(T::Int),
                [(None, T::Float | T::Complex)] => Some(T::Float),
                [(None, t)] => self.no_arg_method_return(t, "__abs__"),
                _ => None,
            },
            "sqrt" | "cbrt" => match arg_data {
                [(None, T::Int | T::Float | T::Bool)] => Some(T::Float),
                _ => None,
            },
            // 指数・対数。引数（`base=` のキーワードも含む）がすべて数値と分かるときだけ float。
            "exp" | "log" | "exp2" | "exp10" | "log2" | "log10"
                if !arg_data.is_empty() && arg_data.iter().all(|(_, t)| matches!(t, T::Int | T::Float | T::Bool)) =>
            {
                Some(T::Float)
            }
            "round" => match arg_data {
                [(None, T::Int | T::Float)] => Some(T::Int),
                [(None, t @ (T::Int | T::Float)), (_, T::Int)] => Some(t.clone()),
                _ => None,
            },
            "divmod" => match arg_data {
                [(None, T::Int), (None, T::Int)] => Some(T::Tuple(vec![T::Int, T::Int])),
                [(None, T::Int | T::Float), (None, T::Int | T::Float)] => Some(T::Tuple(vec![T::Float, T::Float])),
                _ => None,
            },
            "pow" => match arg_data {
                [(None, T::Int), (None, T::Int), (None, T::Int)] => Some(T::Int),
                [(None, b), (None, e)] => match infer_binop_result(&BinOp::Pow, b, e) {
                    T::Unresolved => None,
                    // 指数の符号で変わる（`b ** e` と同じ・`int_pow_result`）
                    t => Some(int_pow_result(&BinOp::Pow, b, e, exponent, t)),
                },
                _ => None,
            },
            "setattr" => Some(T::None),
            // `type(x)` は x の型の**型値**（タスク 2-2）。`type(x)(...)` が x と同じ型になり、`__name__` が引ける。
            // ⚠ クラスとプリミティブだけ。判らない型・3 引数の形は `None`（嘘の型を返さない）。
            "type" => match arg_data {
                [(None, t @ (T::NamedInstance(_) | T::Int | T::Float | T::Str | T::Bool | T::Complex))] => {
                    Some(T::TypeValOf(Box::new(t.clone())))
                }
                _ => None,
            },
            // 要素の数は、タプルからでなければ分からない
            "tuple" => match arg_data {
                [] => Some(T::Tuple(Vec::new())),
                [(None, t @ T::Tuple(_))] => Some(t.clone()),
                [(None, t)] if self.iter_element_type(t) != T::Unresolved => Some(T::TupleAny),
                _ => None,
            },
            "dict" => self.dict_type(arg_data),
            // `bytes(..)`（タスク 3-1）。どの形でも bytes（失敗は実行時のエラー）。
            "bytes" => Some(T::Bytes),
            // 他の組み込み関数は宣言（`src/built_in_stab/builtins.ars`）の戻り値の型
            // （`open` → `FileObject`・`repr` → `str` …）。宣言に型が無いものは `None`（従来どおり）。
            _ => crate::type_check::builtins::return_type(name),
        }
    }
}
