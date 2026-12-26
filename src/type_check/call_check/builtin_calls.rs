// type_check/call_check/builtin_calls.rs — 組み込み関数・組み込みコレクションのメソッド・`Ptr` のメソッドの検査と戻り値の型。

use super::*;

impl TypeChecker {
    /// `len()` の引数が**大きさを持つ型**かを検査する（タスク 7.4）。
    ///
    /// ## 実測した実行時の規則
    ///
    /// | 大きさを持つ | 持たない |
    /// |---|---|
    /// | `list` ・ `fixed_list` ・ `list_like` ・ `str` ・ `dict` ・ `set` ・ `tuple` | `int` ・ `float` ・ `bool` ・ `None` |
    /// | `__len__` を持つクラス | `__len__` を持たないクラス（`object of type 'object' has no len()`） |
    ///
    /// ⚠ `InferredType` に「大きさを持つ型」は無いので、仮引数の型は `Any` にして
    /// **明らかに持たない型だけ**をここで弾く（7.1 と同じ「判っていて不可なら報告」）。
    /// ⚠ クラスは、`__len__` が無いと分かるもの（[`Self::lacks_len`]）だけ。`Union` は、長さを持たない型を 1 つでも含めば、絞り込んでから使う
    ///   （`None` と同じ `OperationOnUnion`・open_bugs.md の #49）。以前はどちらも通り、実行時の `TypeError` になっていた。
    pub(super) fn check_len_argument(&mut self, arg_data: &[(Option<String>, InferredType)], args: &[CallArg]) {
        use InferredType as T;
        let [(None, got)] = arg_data else { return };
        // `None` かもしれない値（`len(local::args)`）は絞り込んでから（open_bugs.md #57）
        if let Some(arg) = Self::arg_expr(args, 0) {
            if self.check_not_optional(arg, got, "len()") {
                return;
            }
        }
        let kind = match got {
            T::Union(ms) if ms.iter().any(|m| self.lacks_len(m)) => TypeErrorKind::Operation(OperationError::OperationOnUnion {
                union_type: got.to_string(),
                op: "len()".to_string(),
            }),
            t if self.lacks_len(t) => TypeErrorKind::Call(CallError::NotSized { ty: got.clone() }),
            _ => return,
        };
        self.report_error_at_opt(Self::arg_expr(args, 0), StaticTypeError { kind, span: None });
    }

    /// 型 `ty` の値が、必ず長さを持たないか（`len()` が実行時に `TypeError`）。分からない型（`Any`・型変数・CPython のクラス）は偽。
    fn lacks_len(&self, ty: &InferredType) -> bool {
        use InferredType as T;
        match ty {
            T::Int | T::UInt | T::Float | T::Complex | T::Bool | T::None | T::Undefined => true,
            T::Function { .. } | T::IteratorOf(_) => true,
            T::NamedInstance(_) | T::GenericInstance { .. } | T::Protocol(..) if !self.is_python_value(ty) => {
                self.class_and_subst(ty).is_some_and(|(class, _)| !self.member_exists(&class, "__len__"))
            }
            _ => false,
        }
    }

    /// **組み込みコレクションのメソッド引数**を要素型と照合する（タスク 5.2c・検体 `L14`）。
    ///
    /// ## 対象は「要素を 1 つ受け取るメソッド」だけ
    ///
    /// | レシーバ | メソッド | 引数 |
    /// |---|---|---|
    /// | `list` / `fixed_list` / `list_like` | `append` | 要素 |
    /// | `set` | `add` ・ `discard` ・ `remove` | 要素 |
    ///
    /// ⚠⚠ **実装側と必ず突き合わせること。** 実在するのは
    /// `src/interpreter/classes/method_call.rs`（list）・`set_methods.rs`（set）・
    /// `frozen_list_methods.rs`（fixed_list）に書かれているものだけで、
    /// `insert` / `extend` / `remove`（list）/ `index` / `count` / `get`（dict）は
    /// **存在しない**（実測: `AttributeError: 'list' object has no method 'insert'`）。
    /// 推測で足すと「実在しないメソッドの引数を検査する」死んだ枝になる。
    ///
    /// ⚠ `union` / `intersection` 等は**集合そのもの**を受け取るので対象外
    /// （要素型と突き合わせると偽エラーになる）。
    ///
    /// ⚠ 弾かなかった場合に何が起きるかは地点で違う（実測）:
    /// `list.append` と `set.add` は**黙って異型を入れる**（`[1, 's']` / `{1, 's'}`）、
    /// `set.discard` は黙って何もしない、`set.remove` は `KeyError`。
    /// どれも「要素型が守られない」ことに変わりはない。
    /// 組み込み**関数**の戻り値型（分かるものだけ）。`enumerate` / `zip` は引数から組み立て、
    /// 他は宣言ファイル `builtins.ars` の戻り値の型（`builtins::return_type`）。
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
    pub(super) fn builtin_fn_return(
        &self,
        name: &str,
        arg_data: &[(Option<String>, InferredType)],
    ) -> Option<InferredType> {
        use InferredType as T;
        // 要素型を引く。判らなければ `Any`。
        let elem = |t: &T| -> T {
            match self.iter_element_type(t) {
                T::Unresolved => T::Any,
                other => other,
            }
        };
        match name {
            // `enumerate(xs)` / `enumerate(xs, start)` → (index, 要素) の列。
            "enumerate" => {
                let (_, first) = arg_data.first()?;
                Some(T::IteratorOf(Box::new(T::Tuple(vec![T::Int, elem(first)]))))
            }
            // `zip(a, b, ...)` → 各列の要素を並べたタプルの列。
            "zip" => {
                if arg_data.is_empty() {
                    return None;
                }
                let ts: Vec<T> = arg_data.iter().map(|(_, t)| elem(t)).collect();
                Some(T::IteratorOf(Box::new(T::Tuple(ts))))
            }
            // 真偽を返す Python の組み込み（python_builtins_plan.md のフェーズ 2）。
            "isinstance" | "hasattr" | "issubclass" | "callable" | "all" | "any" => Some(T::Bool),
            // 集計（タスク 3-2）。⚠ 要素の型が分からないときは `None`（`Any` にすると下流が静的なエラーになる）。
            "sorted" | "reversed" | "min" | "max" | "sum" => {
                let positional: Vec<&T> =
                    arg_data.iter().filter(|(k, _)| k.is_none()).map(|(_, t)| t).collect();
                let has_kw = |n: &str| arg_data.iter().any(|(k, _)| k.as_deref() == Some(n));
                let known_elem = |t: &T| match self.iter_element_type(t) {
                    T::Unresolved | T::Any => None,
                    e => Some(e),
                };
                match (name, positional.as_slice()) {
                    ("sorted", [t]) => known_elem(t).map(|e| T::ListOf(Box::new(e))),
                    ("reversed", [t]) => known_elem(t).map(|e| T::IteratorOf(Box::new(e))),
                    // `default=` は別の型を返しうるので付けない。
                    ("min" | "max", [t]) if !has_kw("default") => known_elem(t),
                    ("min" | "max", [first, rest @ ..])
                        if !rest.is_empty() && rest.iter().all(|t| t == first) && !matches!(first, T::Unresolved | T::Any) =>
                    {
                        Some((*first).clone())
                    }
                    ("sum", [t]) if !has_kw("start") => match known_elem(t) {
                        Some(T::Int) => Some(T::Int),
                        Some(T::Float) => Some(T::Float),
                        _ => None,
                    },
                    _ => None,
                }
            }
            // 変換・遅延の組み込み（タスク 3-3）。`map` は `f` の戻り値が分からないので付けない。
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
            "filter" | "iter" => {
                let src = match (name, arg_data) {
                    ("filter", [_, (None, t)]) | ("iter", [(None, t)]) => Some(t),
                    _ => None,
                };
                src.and_then(|t| match self.iter_element_type(t) {
                    T::Unresolved | T::Any => None,
                    e => Some(T::IteratorOf(Box::new(e))),
                })
            }
            "abs" => match arg_data {
                [(None, T::Int)] => Some(T::Int),
                [(None, T::Float | T::Complex)] => Some(T::Float),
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
            // `list()` は `[]` と同じ（要素型 `Never`）、`list(xs)` は要素の list（タスク 1-7）。
            // ⚠ 要素型が分からない（Python 由来の値など）ときは `None`（`list[Any]` にすると要素の操作が静的なエラーになる）。
            "list" => match arg_data {
                [] => Some(T::ListOf(Box::new(T::Never))),
                [(None, t)] => match self.iter_element_type(t) {
                    T::Unresolved => None,
                    e => Some(T::ListOf(Box::new(e))),
                },
                _ => None,
            },
            // `bytes(..)`（タスク 3-1）。どの形でも bytes（失敗は実行時のエラー）。
            "bytes" => Some(T::Bytes),
            // `frozenset()` / `frozenset(xs)`（タスク 3-1）。`list(..)` と同じ考え方。
            "frozenset" => match arg_data {
                [] => Some(T::FrozenSetOf(Box::new(T::Never))),
                [(None, t)] => match self.iter_element_type(t) {
                    T::Unresolved => None,
                    e => Some(T::FrozenSetOf(Box::new(e))),
                },
                _ => None,
            },
            // 他の組み込み関数は宣言（`src/built_in_stab/builtins.ars`）の戻り値の型
            // （`open` → `FileObject`・`repr` → `str` …）。宣言に型が無いものは `None`（従来どおり）。
            _ => crate::type_check::builtins::return_type(name),
        }
    }

    pub(super) fn check_builtin_collection_method_args(
        &mut self,
        recv_ty: &InferredType,
        method: &str,
        arg_data: &[(Option<String>, InferredType)],
        args: &[crate::ast::CallArg],
        span: &crate::token::Span,
    ) {
        use InferredType as T;
        if let T::Ptr(elem) = recv_ty {
            self.check_ptr_method(recv_ty, elem, method, arg_data, span);
            return;
        }
        // 位置の引数（`xs.insert(i, x)` の `i`・`xs.pop(i)`・open_bugs.md の #7・2026-12-23）
        if matches!((recv_ty, method), (T::ListOf(_) | T::List | T::PyList(_), "insert" | "pop")) {
            if let Some((None, got)) = arg_data.first() {
                if !self.check_expected(got, &T::Int, false, &format!("argument of `{method}`")) {
                    self.report_method_arg_mismatch(format!("index argument of `{recv_ty}.{method}()`"), &T::Int, got, span);
                }
            }
        }
        // `xs.extend(it)`: 足すのは `it` の要素なので、要素の型どうしを照らす（要素の型が分からなければ触らない）
        if let (T::ListOf(e), "extend", [(None, got)]) = (recv_ty, method, arg_data) {
            let item = self.iter_element_type(got);
            if !matches!(**e, T::Unresolved | T::Any | T::Never)
                && !self.mentions_type_param(e)
                && item != T::Unresolved
                && !self.check_expected(&item, e, false, "argument of `extend`")
            {
                self.report_method_arg_mismatch(format!("an element of the argument of `{recv_ty}.extend()`"), e, &item, span);
            }
            return;
        }
        let elem = match (recv_ty, method) {
            (T::ListOf(e), "append" | "remove" | "insert")
            | (T::FixedListOf(e), "append")
            | (T::ListLikeOf(e), "append") => e,
            (T::SetOf(e), "add") | (T::SetOf(e), "discard") | (T::SetOf(e), "remove") => e,
            // `py_list` / `py_set`（D-12・2-7）
            (T::PyList(e), "append" | "remove" | "index" | "count" | "insert") | (T::PySet(e), "add" | "discard" | "remove") => e,
            // 要素型の判らない素の `list` / `set`、クラス、その他のメソッドは対象外。
            _ => return,
        };
        // 判定材料が無い要素型（`list[Any]`・型変数）は照合しない。
        if matches!(**elem, T::Unresolved | T::Any | T::Never) || self.mentions_type_param(elem) {
            return;
        }
        // ⚠ 位置引数の数が合わなければ、実装側が個数エラーを出す形。ここでは触らない。
        let (at, got) = match (method, arg_data) {
            ("insert", [(None, _), (None, got)]) => (1, got),
            ("insert", _) => return,
            (_, [(None, got)]) => (0, got),
            _ => return,
        };
        // `new_type` の値を元の型の値として入れる所（下の `accept_as_base` と同じ）
        let stores = matches!((recv_ty, method), (T::ListOf(_), "append" | "insert" | "remove") | (T::SetOf(_), "add" | "discard" | "remove"));
        if let (true, Some(arg)) = (stores, Self::arg_expr(args, at)) {
            self.note_maybe_base(arg, got, elem, false);
        }
        // ⚠ protocol 期待型は適合検査へ回す（`check_expected` の doc）。
        let ctx = format!("argument of `{method}`");
        if self.check_expected(got, elem, false, &ctx) {
            return;
        }
        // `new_type` の値（`Meter`）は値の部分を入れる（D-17・2-9・Arrow の `list` の `append` / `insert` / `remove` と `set` の `add` /
        // `discard` / `remove`）
        if stores {
            if let Some(arg) = Self::arg_expr(args, at) {
                if self.accept_as_base(arg, got, elem) {
                    return;
                }
            }
        }
        self.report_method_arg_mismatch(format!("argument of `{recv_ty}.{method}()`"), elem, got, span);
    }

    /// 組み込みコレクションのメソッドの引数の型違い（[`Self::check_builtin_collection_method_args`]）。
    fn report_method_arg_mismatch(&mut self, context: String, expected: &InferredType, got: &InferredType, span: &crate::token::Span) {
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Operation(OperationError::SubscriptTypeMismatch { context, expected: expected.clone(), got: got.clone() }),
            span: Some(span.clone()),
        });
    }

    /// 組み込み関数の呼び出しの引数を、宣言（`src/built_in_stab/builtins.ars`）の仮引数で検査する。
    ///
    /// ⚠⚠ 以前は `range` / `len`（大域の関数型・`check_fn_type_call`）以外の組み込みの引数を
    ///   検査していなかった。`open("a.txt", 1)` / `close("x")` / `getenv(1)` は実行時まで通っていた。
    /// - 仮引数が固定の関数は、関数値の呼び出しと同じ検査（[`Self::check_fn_type_call`]・個数・
    ///   キーワード引数の名前・型）。
    /// - `let ...: T`（`print` / `zip` / `min`）は位置引数をそれぞれ `T` と突き合わせ、`... =` を弾く
    ///   （実行時も通らない）。キーワード引数は、宣言で `let ...` と並べた**固定の仮引数**（既定値つき・
    ///   キーワード専用・`min(xs, key = f)` / `print(x, end = "")`）の名前と型で検査し、ほかは弾く。
    ///   ⚠ 固定の仮引数を `let ...` の**前**に書くのは、Arrow の構文が `...` を最後の仮引数に限るため
    ///   （CPython の `min(*args, key=None)` の列は書けない）。位置引数は固定の仮引数へ入らない
    ///   （`builtins.ars` の規則・単体テスト `variadic_builtins_fixed_params_are_keyword_only` が守る）。
    /// ⚠ 型の変換（`int(x)` …）は検査しない（`builtins::call_decl`）。
    /// ⚠ 呼ぶのは同じ名前の利用者の関数・変数が無いときだけ（呼ぶ側 `infer_call_inner`）。
    pub(super) fn check_builtin_call(
        &mut self,
        name: &str,
        args: &[CallArg],
        arg_data: &[(Option<String>, InferredType)],
    ) {
        let Some(decl) = crate::type_check::builtins::call_decl(name) else { return };
        let Some(elem) = decl.variadic else {
            self.check_fn_type_call(name, args, arg_data, &decl.params);
            return;
        };
        // ⚠ 展開（`print(*xs)`）は位置で対応づけられない。`check_fn_type_call` と同じく降りる。
        if Self::has_spread_arg(args) {
            return;
        }
        for (i, (key, arg_ty)) in arg_data.iter().enumerate() {
            let at = args.get(i).map(CallArg::expr);
            if let Some(arg_name) = key {
                match decl.params.iter().position(|p| &p.name == arg_name) {
                    Some(param_pos) => {
                        let param = &decl.params[param_pos];
                        if param.ty != InferredType::Any && !self.types_compatible(arg_ty, &param.ty, Site::LetParam) {
                            self.report_error_at_opt(at, StaticTypeError {
                                kind: TypeErrorKind::Call(CallError::CallArgTypeMismatch {
                                    func_name: name.to_string(),
                                    param_index: param_pos,
                                    expected: param.ty.clone(),
                                    got: arg_ty.clone(),
                                }),
                                span: None,
                            });
                        }
                    }
                    None => self.report_error_at_opt(at, StaticTypeError {
                        kind: TypeErrorKind::Call(CallError::UnknownKeywordArg {
                            func_name: name.to_string(),
                            arg_name: arg_name.clone(),
                        }),
                        span: None,
                    }),
                }
                continue;
            }
            if elem != InferredType::Any && !self.types_compatible(arg_ty, &elem, Site::LetParam) {
                self.report_error_at_opt(at, StaticTypeError {
                    kind: TypeErrorKind::Call(CallError::CallArgTypeMismatch {
                        func_name: name.to_string(),
                        param_index: i,
                        expected: elem.clone(),
                        got: arg_ty.clone(),
                    }),
                    span: None,
                });
            }
        }
    }

    /// `Ptr[T]` のメソッド（ffi_value_exchange_plan.md 3-3）。`release()` / `to_list()` / `to_bytes()` だけ。
    ///
    /// - `to_list()` は要素型が分かるときだけ（`Ptr[void]` は `mustbe Ptr[T]` で変換してから）
    /// - `to_bytes()` は文字型の要素（`int8` / `uint8` / `uint16`）のときだけ
    /// - ほかのメソッドは無い（アドレスを取り出す手段を作らない・D-3）
    fn check_ptr_method(
        &mut self,
        recv_ty: &InferredType,
        elem: &crate::type_check::types::PtrElem,
        method: &str,
        arg_data: &[(Option<String>, InferredType)],
        span: &crate::token::Span,
    ) {
        use crate::type_check::types::PtrElem;
        let reason = match method {
            "release" | "to_list" | "to_bytes" if !arg_data.is_empty() => {
                Some(format!("{method}() takes no arguments"))
            }
            "release" => None,
            "to_list" => match elem {
                PtrElem::Void | PtrElem::Unknown => Some(
                    "its element type is unknown, so there is nothing to read; convert it first with `p mustbe Ptr[T]`"
                        .to_string(),
                ),
                PtrElem::Num(_) | PtrElem::Type(_) => None,
            },
            "to_bytes" if elem.is_char() => None,
            "to_bytes" => Some(
                "only a Ptr to character data (int8 / uint8 / uint16) can be copied into bytes; use to_list()"
                    .to_string(),
            ),
            _ => Some("a Ptr only has release(), to_list() and to_bytes() (its address is never exposed)".to_string()),
        };
        if let Some(reason) = reason {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Operation(OperationError::PtrMethodUnavailable {
                    ptr_ty: recv_ty.clone(),
                    method: method.to_string(),
                    reason,
                }),
                span: Some(span.clone()),
            });
        }
    }
}
