// eval/builtins.rs — 組み込み関数呼び出しの評価: `eval_builtin_ident_call` / `eval_builtin_evaled`。`open` は `open.rs`。


use {
    crate::ast::CallArg,
    crate::builtin_names::{COMPLEX_SUM, FLOAT_SUM},
    crate::interpreter::{
        Interpreter, Value,
    },
};

/// **値として使える**組み込みの名前（python_builtins_plan.md のタスク 1-7）。
///
/// 束縛されていない名前がここにあれば、名前の探索の**最後の段**で `Value::Type(名前)` になる
/// （[`Interpreter::builtin_value`]・CPython の `builtins` と同じ位置）。呼ぶと `call_type_constructor_evaled` が
/// 組み込み関数の表（`eval_builtin_evaled` / キーワードつきは `eval_builtin_evaled_named`）へ回す。
/// ⚠⚠ **大域へ束縛しないこと。** `int` / `str` / `len` は大域に束縛してあるので、同名の最上位の宣言が
///   `already declared` になる（`let dict = 3` が実行時の `NameError`・実測）。ここに足す名前はそうならない。
/// ⚠ `list` / `tuple` は型の名前（呼ぶと作る）。ほかは関数（表示は `<built-in function 名前>`）。
pub(crate) const BUILTIN_VALUE_NAMES: &[&str] = &[
    "print", "range", "next", "repr", "enumerate", "zip", "getenv", "open", "close", "parse_ar",
    "create_flat_int_list", "flat_get_int", "flat_set_int", "list", "tuple",
    // Python の組み込み（python_builtins_plan.md のフェーズ 2〜）
    "isinstance", "type", "getattr", "hasattr", "setattr", "issubclass", "callable",
    "all", "any", "min", "max", "sum", "sorted", "reversed", "abs", "sqrt", "cbrt", "round", "divmod", "pow",
    // 指数・対数（任意の底の汎用関数 `exp` / `log` と、底を 2 / 10 に決めた版）
    "exp", "log", "exp2", "exp10", "log2", "log10",
    "map", "filter", "iter", "hash", "ord", "chr", "hex", "oct", "bin", "ascii",
    // 書式指定の小言語（タスク 3-4）
    "format",
    // 型（呼ぶと作る・タスク 3-1）
    "frozenset", "bytes",
];

/// 生成コードが `map` / `filter` の前に呼ぶ検査の名前（[`Interpreter::check_let_elements`]）。利用者のコードからは呼べない
/// （どの一覧にも無い名前）。
pub(crate) const LET_ELEMENTS_CHECK: &str = "map/let";
/// 生成コードが、型の分からない関数の値を呼ぶ前に、引数を照らす入口の名前（引数は 呼び先・引数..・VM の `CheckArgTypes`）。
pub(crate) const ARG_TYPES_CHECK: &str = "call/types";
/// 同じ検査の、フィールドの関数の形（引数は レシーバ・フィールドの名前・引数..）。
pub(crate) const METHOD_ARG_TYPES_CHECK: &str = "method/types";

/// 引数の数が決まっている組み込み `name` を `n` 個の引数で呼んだときのエラー（数が合うか、ここで数を見ない名前なら `None`）。
/// `next` の文言は CPython と同じ。
fn arity_error(name: &str, n: usize) -> Option<String> {
    match name {
        "len" | "repr" | "id" | "close" if n != 1 => Some(format!("TypeError: {name}() takes exactly one argument")),
        "next" if n == 0 => Some("TypeError: next expected at least 1 argument, got 0".to_string()),
        "next" if n > 2 => Some(format!("TypeError: next expected at most 2 arguments, got {n}")),
        "getenv" if n == 0 || n > 2 => Some("TypeError: getenv() takes 1 or 2 arguments (name[, default])".to_string()),
        _ => None,
    }
}

/// 値として取り出したとき**関数**として表示する組み込みの名前か（`<built-in function len>`）。
/// `list` / `tuple` / `type` / `frozenset` / `bytes` と大域の型（`int` …）は型（`<class 'int'>`）。`len` / `id` は大域に束縛された関数。
/// 具体化した組み込み（`sum[float]`・open_bugs.md の #201）も関数。
pub(crate) fn is_builtin_function_name(name: &str) -> bool {
    matches!(name, "len" | "id")
        || crate::builtin_names::builtin_instance_base(name).is_some()
        || (BUILTIN_VALUE_NAMES.contains(&name) && !matches!(name, "list" | "tuple" | "type" | "frozenset" | "bytes"))
}

impl Interpreter {
    /// `enumerate(iterable, start=0)` の引数（3 つの入口で同じ解釈・python_builtins_plan.md のタスク 3-5）。
    /// `start` は位置でもキーワードでも渡せる（CPython と同じ）。文言も CPython と同じ。
    /// ⚠ 以前は 3 つの入口が別々に書かれ、どれも位置の `start`（`enumerate(xs, 1)`）を受けなかった。
    fn enumerate_args(&self, mut positional: Vec<Value>, start_kw: Option<Value>) -> Result<(Value, i64), String> {
        let given = positional.len() + usize::from(start_kw.is_some());
        if positional.is_empty() {
            return Err("TypeError: enumerate() missing required argument 'iterable' (pos 1)".to_string());
        }
        if given > 2 {
            return Err(format!("TypeError: enumerate() takes at most 2 arguments ({given} given)"));
        }
        let start = match start_kw.or_else(|| (positional.len() == 2).then(|| positional.pop().expect("len 2"))) {
            None => 0,
            Some(Value::Int(n)) => n,
            Some(Value::Bool(b)) => i64::from(b),
            Some(other) => {
                return Err(format!(
                    "TypeError: '{}' object cannot be interpreted as an integer",
                    self.type_name(&other)
                ))
            }
        };
        Ok((positional.into_iter().next().expect("len >= 1"), start))
    }

    /// 束縛されていない名前 `name` の**組み込みの値**（名前の探索の最後の段・タスク 1-7）。組み込みでなければ `None`。
    ///
    /// 呼び出し元は名前の読みが失敗した所すべて（ツリーウォークの `eval` の識別子 3 か所・VM の `LoadGlobal` 2 か所）。
    /// ⚠ 束縛した名前が勝つ（ここへ来るのは束縛が無いときだけ）ので、`let repr = f` の利用者の値を隠さない。
    /// ⚠ `property` は Arrow で書いたクラス（タスク 6-1）。初めて引いたときに組み立てるので `&mut self`。
    /// ⚠ 組み込みでない名前が 1 つだけある: `import` したテンプレートの具体化（`Box[int]`・[`Self::imported_instance`]）。
    pub(crate) fn builtin_value(&mut self, name: &str) -> Option<Value> {
        if name.ends_with(']') {
            if crate::builtin_names::builtin_instance_base(name).is_some() {
                return Some(Value::Type(name.to_string()));
            }
            return self.imported_instance(name);
        }
        // 組み込みのクラス `object`（タスク 6-10）。⚠ 呼んでも作れない（Python のコードの `object()` は CPython のオブジェクト）。
        if name == "object" {
            return Some(Value::Class(crate::interpreter::PtRef::new(self.object_class())));
        }
        // 唯一の値 `Ellipsis`（CPython の `Ellipsis` もこれになる・`py_to_tl`・タスク 6-11）。
        if name == "Ellipsis" {
            return Some(self.builtin_singleton(crate::interpreter::BuiltinClass::Ellipsis));
        }
        // 唯一の値 `NotImplemented`（演算子メソッドが「答えない」と返す・タスク 6-12）。
        if name == "NotImplemented" {
            return Some(self.builtin_singleton(crate::interpreter::BuiltinClass::NotImplemented));
        }
        if name == "property" {
            return Some(self.property_class_value());
        }
        BUILTIN_VALUE_NAMES.contains(&name).then(|| Value::Type(name.to_string()))
    }

    /// 組み込み関数名を受け取り、該当する組み込みを実行して結果を返す。
    /// 未知の名前には `None` を返してユーザー定義関数の探索にフォールスルーする。
    /// 評価済み引数で「純粋・共通」な組み込みを呼ぶ（VM の `CallBuiltin` op 用）。
    /// `eval_builtin_ident_call` の対応アームと**同一意味論**（引数は VM がスタックで評価済み）。
    /// ここで扱わない名前は `None`（コンパイラは扱う名前だけ `CallBuiltin` を発行する）。
    /// `print` の 1 行を出す（設計書 §4.1 / タスク 3-4）。
    ///
    /// ⚠⚠ **展開中は stderr へ。** stdout に出すと `compare_python_impl` /
    /// `compare_outputs` の差分比較が壊れる ——「意味論を守る唯一の網」が黙って無効になる。
    /// ⚠ `print` の出口を**ここ 1 箇所**にまとめてある（評価済み引数版と AST 版の 2 つが
    /// あるので、片方だけ直すと展開時の出力が漏れる）。
    pub(crate) fn emit_print(&self, line: &str) {
        if self.meta_expanding {
            if crate::meta_expand::prints_shown() {
                eprintln!("{line}");
            }
        } else {
            println!("{line}");
        }
    }

    /// 改行を足さずに書く（`print(.., end=..)`・タスク 5-1）。行き先は `emit_print` と同じ。
    pub(crate) fn emit_text(&self, text: &str, flush: bool) {
        use std::io::Write;
        if self.meta_expanding {
            if crate::meta_expand::prints_shown() {
                eprint!("{text}");
            }
        } else {
            print!("{text}");
            if flush {
                let _ = std::io::stdout().flush();
            }
        }
    }

    /// 組み込み関数を名前で呼ぶ: VM の `CallBuiltin` とネイティブの `ar_call_builtin` の**唯一の実装**
    /// （native_object_access_plan.md 1-3）。名前は `vm::compiler::VM_BUILTIN_NAMES` のもの。
    ///
    /// グローバルに同名のユーザー束縛があれば、組み込みではなくそちらを呼ぶ（#15d。ローカルのシャドウは
    /// 呼ぶ側がコンパイル時に除外している）。
    /// ⚠ 以前のネイティブコードは組み込み関数をグローバルの「値」として引いていたので、値として登録されて
    ///   いない `range` / `print` / `repr` / `enumerate` / `zip` / `getenv` が実行時に `NameError` になっていた。
    pub(crate) fn call_builtin_by_name_evaled(
        &mut self,
        name: &str,
        args: Vec<Value>,
    ) -> Result<Value, String> {
        if self.builtin_is_shadowed_global(name) {
            let callee = self
                .vm_load_name(name)
                .ok_or_else(|| format!("NameError: '{name}' is not defined"))?;
            let evaled = args.into_iter().map(|v| (None, v, false)).collect();
            return self.call_value_evaled(callee, evaled, name, None, 0);
        }
        match self.eval_builtin_evaled(name, args) {
            Some(r) => r,
            // 呼ぶ側は `VM_BUILTIN_NAMES`（`eval_builtin_evaled` が扱う名前の部分集合・#22-d）だけを渡す。
            None => Err(format!("NameError: '{name}' is not defined")),
        }
    }

    /// 組み込み `name` を、名前つき引数・展開（番兵の名前 `*` / `**`）のある引数で呼ぶ（VM の `Op::CallBuiltinKw` と生成コードの共通の入口）。
    /// 大域に同じ名前の束縛があればそちらを呼ぶ。引数ごとの 3 つ目は「`mut` の値か」（`let` の容器の要素を関数へ渡す形だけが見る）。
    ///
    /// ⚠ 以前は展開を広げず、`print(*xs)` が `TypeError`、`zip(*rows)` が `VmForceError` になった（open_bugs.md #199）
    pub(crate) fn call_builtin_named(&mut self, name: &str, evaled: Vec<(Option<String>, Value, bool)>) -> Result<Value, String> {
        let evaled = self.expand_spread_args(evaled)?;
        if self.builtin_is_shadowed_global(name) {
            let callee = self.vm_load_name(name).ok_or_else(|| format!("NameError: '{name}' is not defined"))?;
            let evaled = evaled.into_iter().map(|(k, v, _)| (k, v, false)).collect();
            return self.call_value_evaled(callee, evaled, name, None, 0);
        }
        if evaled.iter().any(|(_, _, is_mut)| !is_mut) {
            self.check_let_elements(name, &evaled)?;
        }
        self.call_type_constructor_evaled(name, evaled)
    }

    /// 番号を持つ組み込みを名前の入口で呼ぶ（`builtin_fast` が決めなかった形: エラー・特殊メソッド・珍しい型）。
    /// ⚠ 利用者の束縛は見ない（[`Self::call_builtin_by_name_evaled`] は見る）。
    pub(crate) fn call_fast_builtin_slow(&mut self, id: super::FastBuiltin, args: Vec<Value>) -> Result<Value, String> {
        let name = id.name();
        if id.is_type() {
            return self.call_type_by_name_evaled(name, args);
        }
        self.eval_builtin_evaled(name, args)
            .unwrap_or_else(|| Err(format!("NameError: '{name}' is not defined")))
    }

    pub(crate) fn eval_builtin_evaled(
        &mut self,
        name: &str,
        args: Vec<Value>,
    ) -> Option<Result<Value, String>> {
        // ⚠ 展開時の禁止ビルトイン（D26・タスク 3-7）。3 つの入口すべてに置く。
        if let Some(e) = self.meta_forbidden_builtin(name) {
            return Some(Err(e));
        }
        if let Some(e) = arity_error(name, args.len()) {
            return Some(Err(e));
        }
        match name {
            "print" => {
                let mut parts: Vec<String> = Vec::with_capacity(args.len());
                for v in &args {
                    match self.display_str(v) {
                        Ok(s) => parts.push(s),
                        Err(e) => return Some(Err(e)),
                    }
                }
                self.emit_print(&parts.join(" "));
                Some(Ok(Value::None))
            }
            // `parse_ar(source[, path])`（#56）。**入力は評価済みの文字列だけ**なので
            // 評価済み引数で完全に表現できる（AST が要るのは**出力**＝`Value::Namespace` ツリーの側）。
            // ⚠ #33 でフォールバックが消えた後も、#56 で削除した `is_builtin_callee` が bail し続け、
            //    **`parse_ar` は `VmForceError` で完全に死んでいた**（#55 で検出）。
            "parse_ar" => Some(self.parse_ar_evaled(args)),
            // `list(it)` / `tuple(it)`（タスク 1-7）/ `frozenset(it)`（3-1）。本体は型の呼び出し（`call_type_by_name_evaled`）に 1 本化。
            "list" | "tuple" | "type" | "frozenset" | "bytes" => Some(self.call_type_by_name_evaled(name, args)),
            // ── Python の組み込み（python_builtins_plan.md のフェーズ 2・本体は `eval/py_builtins.rs`）──
            "isinstance" => Some(match args.as_slice() {
                [x, spec] => self.py_isinstance(x, spec).map(Value::Bool),
                _ => Err(format!("TypeError: isinstance expected 2 arguments, got {}", args.len())),
            }),
            "issubclass" => Some(match args.as_slice() {
                [c, spec] => self.py_issubclass(c, spec).map(Value::Bool),
                _ => Err(format!("TypeError: issubclass expected 2 arguments, got {}", args.len())),
            }),
            "callable" => Some(match args.as_slice() {
                [x] => Ok(Value::Bool(self.py_callable(x))),
                _ => Err(format!("TypeError: callable() takes exactly one argument ({} given)", args.len())),
            }),
            // 集計（タスク 3-2）。キーワード引数つきは `eval_builtin_evaled_named`。
            "all" => Some(self.py_all_any(args, true)),
            "any" => Some(self.py_all_any(args, false)),
            "min" => Some(self.py_min_max(args, Vec::new(), false)),
            "max" => Some(self.py_min_max(args, Vec::new(), true)),
            "sum" | FLOAT_SUM | COMPLEX_SUM => Some(self.py_sum(name, args, Vec::new())),
            "sorted" => Some(self.py_sorted(args, Vec::new())),
            "reversed" => Some(self.py_reversed(args)),
            "abs" => Some(self.py_abs(args)),
            "sqrt" => Some(self.py_sqrt(args)),
            "cbrt" => Some(self.py_cbrt(args)),
            "exp" | "log" => Some(self.py_exp_log(name, args, Vec::new())),
            "exp2" | "exp10" | "log2" | "log10" => Some(self.py_fixed_base_fn(name, args)),
            "round" => Some(self.py_round(args, Vec::new())),
            "divmod" => Some(self.py_divmod(args)),
            "pow" => Some(self.py_pow(args, Vec::new())),
            // 変換・遅延の組み込み（タスク 3-3）。
            "map" => Some(self.py_map(args)),
            // 生成コードの `map` / `filter` の前の検査（1 つ目は `let` の引数のビット）
            LET_ELEMENTS_CHECK => Some(match args.split_first() {
                Some((Value::Int(lets), rest)) => {
                    let evaled: Vec<_> = rest.iter().enumerate().map(|(i, v)| (None, v.clone(), lets >> i & 1 == 0)).collect();
                    self.check_let_elements("map", &evaled).map(|()| Value::None)
                }
                _ => unreachable!("compiled code passes the bits of the `let` arguments first"),
            }),
            ARG_TYPES_CHECK | METHOD_ARG_TYPES_CHECK => {
                let mut vals = args.into_iter();
                let callee = vals.next().unwrap_or(Value::None);
                let method = if name == METHOD_ARG_TYPES_CHECK { vals.next() } else { None };
                let evaled: Vec<_> = vals.map(|v| (None, v, true)).collect();
                Some(match method {
                    Some(Value::Str(m)) => self.check_method_arg_types(&callee, &m, &evaled, true),
                    _ => self.check_arg_types(&callee, &evaled),
                }.map(|()| Value::None))
            }
            "filter" => Some(self.py_filter(args)),
            "iter" => Some(self.py_iter(args)),
            "hash" => Some(self.py_hash(args)),
            "ord" => Some(self.py_ord_chr(args, true)),
            "chr" => Some(self.py_ord_chr(args, false)),
            "hex" => Some(self.py_int_to_base(args, 16)),
            "oct" => Some(self.py_int_to_base(args, 8)),
            "bin" => Some(self.py_int_to_base(args, 2)),
            "ascii" => Some(self.py_ascii(args)),
            // 書式指定の小言語（タスク 3-4）。`str.format` / f-string の `{x:spec}` と同じ本体（`format_value`）。
            "format" => Some(self.py_format(args)),
            "getattr" => Some(self.py_getattr(args)),
            "hasattr" => Some(self.py_hasattr(args)),
            "setattr" => Some(self.py_setattr(args)),
            // flat リスト組み込み（#27-c）。ツリーウォーク側と**同一の本体**へ委譲する。
            "create_flat_int_list" | "flat_get_int" | "flat_set_int" => {
                Some(self.eval_builtin_flat_evaled(name, args))
            }
            // ファイル操作（#27-c）。VM は位置引数だけを積むので、名前無しの 3 つ組に直して
            // ツリーウォークと同じ本体へ渡す（キーワード引数つきの呼び出しはコンパイラが bail する）。
            "open" => Some(
                self.eval_builtin_open_evaled(args.into_iter().map(|v| (None, v, true)).collect()),
            ),
            "close" => {
                let val = args.into_iter().next().unwrap();
                Some(match val {
                    Value::FileObject(fd_rc) => {
                        // タスクへ送った複製（7-19）
                        if fd_rc.borrow().detached {
                            return Some(crate::interpreter::async_mgr::ensure_attached(&Value::FileObject(fd_rc)).map(|_| Value::None));
                        }
                        fd_rc.borrow_mut().close();
                        Ok(Value::None)
                    }
                    other => Err(format!(
                        "TypeError: close() argument must be FileObject, not '{}'",
                        self.type_name(&other)
                    )),
                })
            }
            "range" => Some(range_list(&args)),
            "len" => {
                let val = args.into_iter().next().unwrap();
                Some(self.len_of(val))
            }
            // `next(it)` / `next(it, default)`（本体は `py_next`・タスク 3-5）。
            "next" => {
                let mut it = args.into_iter();
                let v = it.next().expect("len >= 1");
                Some(self.py_next(v, it.next()))
            }
            "repr" => {
                let val = args.into_iter().next().unwrap();
                Some(self.repr_val(&val).map(Value::str))
            }
            "id" => {
                let val = args.into_iter().next().unwrap();
                Some(self.call_type_by_name_evaled("id", vec![val]))
            }
            // VM は位置引数のみ渡す（`start=` キーワードは `eval_builtin_evaled_named`）。`enumerate(it, 10)` も受ける。
            "enumerate" => Some(
                self.enumerate_args(args, None).and_then(|(it, start)| self.py_enumerate(it, start)),
            ),
            "zip" => Some(self.py_zip(args)),
            "getenv" => {
                let mut it = args.into_iter();
                let name = match it.next().unwrap() {
                    Value::Str(s) => s,
                    other => {
                        return Some(Err(format!(
                            "TypeError: getenv() name must be str, not '{}'",
                            self.type_name(&other)
                        )))
                    }
                };
                let default = match it.next() {
                    Some(Value::Str(s)) => s,
                    Some(other) => {
                        return Some(Err(format!(
                            "TypeError: getenv() default must be str, not '{}'",
                            self.type_name(&other)
                        )))
                    }
                    None => "".into(),
                };
                Some(Ok(Value::str(
                    std::env::var(&*name).unwrap_or_else(|_| default.to_string()),
                )))
            }
            _ => None,
        }
    }

    /// 引数が式のままの組み込みの呼び出し（ツリーウォークの入口）。引数を評価して [`Self::eval_builtin_evaled`] へ渡す
    /// （評価済みの入口とずれた実装を作らない）。未知の名前は `None`。
    pub(crate) fn eval_builtin_ident_call(
        &mut self,
        name: &str,
        args: &[CallArg],
    ) -> Option<Result<Value, String>> {
        // #55: AST 式を取るツリーウォーク入口の通過を数える（既定ビルドでは消える）。
        crate::interpreter::tw_stats::record_site(4);
        // ⚠ 展開時の禁止ビルトイン（D26・タスク 3-7）。
        if let Some(e) = self.meta_forbidden_builtin(name) {
            return Some(Err(e));
        }
        match name {
            "print" => {
                // キーワード引数（`sep=` / `end=`・タスク 5-1）があれば評価済みの入口へ回す。
                // ⚠ アームのガード（`"print" if ..`）にしないこと。`checker_knows_every_runtime_builtin_name` が
                //   `"名前" =>` の行を名前の表として読む。
                if args.iter().any(|a| matches!(a, CallArg::Keyword { .. })) {
                    return Some(self.named_args(args).and_then(|named| self.py_print(named)));
                }
                self.eval_positional_builtin(name, args)
            }
            "open" => Some(self.eval_builtin_open(args)),
            "enumerate" => Some(self.enumerate_call(args)),
            "zip" => {
                if args.iter().any(|a| matches!(a, CallArg::Keyword { .. })) {
                    return Some(Err("TypeError: zip() takes no keyword arguments".to_string()));
                }
                self.eval_positional_builtin(name, args)
            }
            "range" | "len" | "next" | "repr" | "id" | "close" | "getenv" | "parse_ar" => {
                self.eval_positional_builtin(name, args)
            }
            "create_flat_int_list" | "flat_get_int" | "flat_set_int" => self.eval_positional_builtin(name, args),
            _ => None,
        }
    }

    /// 引数を位置の順に評価して、評価済みの入口（[`Self::eval_builtin_evaled`]）で呼ぶ。引数の数が合わなければ評価しない。
    fn eval_positional_builtin(&mut self, name: &str, args: &[CallArg]) -> Option<Result<Value, String>> {
        if let Some(e) = arity_error(name, args.len()) {
            return Some(Err(e));
        }
        let vals: Result<Vec<Value>, String> = args.iter().map(|a| self.eval(a.expr())).collect();
        match vals {
            Ok(vals) => self.eval_builtin_evaled(name, vals),
            Err(e) => Some(Err(e)),
        }
    }

    /// 引数を評価して、名前（キーワード引数だけ）と値の組にする。
    fn named_args(&mut self, args: &[CallArg]) -> Result<Vec<(Option<String>, Value)>, String> {
        args.iter()
            .map(|a| match a {
                CallArg::Keyword { name, value } => Ok((Some(name.clone()), self.eval(value)?)),
                other => Ok((None, self.eval(other.expr())?)),
            })
            .collect()
    }

    /// `enumerate(..)` の、引数が式のままの呼び出し。
    fn enumerate_call(&mut self, args: &[CallArg]) -> Result<Value, String> {
        let mut positional: Vec<Value> = Vec::new();
        let mut start_val: Option<Value> = None;
        for arg in args {
            match arg {
                CallArg::Positional(e) => positional.push(self.eval(e)?),
                CallArg::Keyword { name, value } if name == "start" => start_val = Some(self.eval(value)?),
                CallArg::Keyword { name, .. } => {
                    return Err(format!("TypeError: enumerate() got unexpected keyword argument '{name}'"));
                }
                CallArg::Variadic(_) | CallArg::VariadicSpread(_) => {
                    return Err("TypeError: enumerate() does not support variadic arguments".to_string());
                }
                // ⚠ `enumerate` は引数を自前で読むので展開を扱えない。
                //   黙って捨てず明示エラーにする（`enumerate(*xs)` は稀）。
                CallArg::Spread(_) | CallArg::KwSpread(_) => {
                    return Err("TypeError: enumerate() does not support `*`/`**` argument unpacking".to_string());
                }
            }
        }
        let (it, start) = self.enumerate_args(positional, start_val)?;
        self.py_enumerate(it, start)
    }

    /// `parse_ar(source[, path])` の**唯一の実装**（#56）。
    ///
    /// ソースを字句解析・構文解析して、AST を `Value::Namespace` ツリーへ変換して返す（§2.1）。
    /// `std_tools/convert_to_python/converter.ar` がこれに依存する。
    ///
    /// ⚠ **入力は文字列だけ**なので評価済み引数で表現できる。#56 で削除した `is_builtin_callee` の
    /// 「AST を値へ変換するので評価済み引数では表現できない」は**出力と入力を取り違えていた**。
    /// そのエラーのせいで #33 以降 `parse_ar` は `VmForceError` で停止していた（#55 で検出・#56 で修正）。
    pub(crate) fn parse_ar_evaled(&mut self, args: Vec<Value>) -> Result<Value, String> {
        if args.is_empty() || args.len() > 2 {
            return Err("TypeError: parse_ar() takes 1 or 2 arguments (source[, path])".to_string());
        }
        let mut it = args.into_iter();
        let source = match it.next().unwrap() {
            Value::Str(s) => s,
            other => {
                return Err(format!(
                    "TypeError: parse_ar() source must be str, not '{}'",
                    self.type_name(&other)
                ))
            }
        };
        let path = match it.next() {
            Some(Value::Str(s)) => s,
            Some(other) => {
                return Err(format!(
                    "TypeError: parse_ar() path must be str, not '{}'",
                    self.type_name(&other)
                ))
            }
            None => "".into(),
        };
        let source: &str = source.strip_prefix('\u{FEFF}').unwrap_or(&source);
        let path: &str = &path;
        let tokens = crate::lexer::Lexer::new(source, path).tokenize();
        let source_dir = std::path::Path::new(path).parent().map(|p| p.to_path_buf());
        let stmts = match crate::parser::Parser::new(tokens, source_dir).parse_program() {
            Ok(s) => s,
            // CPython の `ast.parse` と同じ例外（利用者の決定 2026-12-26・open_bugs.md #69）
            Err(e) => return Err(format!("SyntaxError: {e}")),
        };
        Ok(crate::interpreter::ast_value::stmts_to_value(&stmts))
    }

    /// 評価済み引数＋**引数名**の組み込み呼び出し（VM の `Op::CallBuiltinKw` 用・#27-c）。
    ///
    /// `eval_builtin_evaled` は位置引数しか受け取れないので、`enumerate(xs, start=1)` のような
    /// 形はコンパイラが bail していた。ここはキーワードの解釈が**ツリーウォークと一致すると
    /// 確認できた組み込みだけ**を扱う（`vm::compiler::VM_BUILTIN_KW_NAMES` と対応）。
    ///
    /// ⚠ **名前ごとにキーワードの扱いが違う**（`enumerate` は `start` だけ許容、`zip` はエラー、
    /// `len` は名前を無視して位置引数として扱う…）。一致を確認していない名前をここへ足すと
    /// off/auto がずれるので、必ず `eval_builtin_ident_call` の当該アームと突き合わせること。
    pub(crate) fn eval_builtin_evaled_named(
        &mut self,
        name: &str,
        args: Vec<(Option<String>, Value)>,
    ) -> Option<Result<Value, String>> {
        // ⚠ 展開時の禁止ビルトイン（D26・タスク 3-7）。
        if let Some(e) = self.meta_forbidden_builtin(name) {
            return Some(Err(e));
        }
        match name {
            // `print(.., sep=.., end=..)`（タスク 5-1）。`eval_builtin_ident_call` の `print` アームも同じ関数へ回す。
            "print" => Some(self.py_print(args)),
            // `eval_builtin_ident_call` の `enumerate` アームと同じ引数解釈。
            "enumerate" => {
                let mut positional: Vec<Value> = Vec::new();
                let mut start_val: Option<Value> = None;
                for (key, v) in args {
                    match key.as_deref() {
                        None => positional.push(v),
                        Some("start") => start_val = Some(v),
                        Some(other) => {
                            return Some(Err(format!(
                                "TypeError: enumerate() got unexpected keyword argument '{other}'"
                            )))
                        }
                    }
                }
                Some(self.enumerate_args(positional, start_val).and_then(|(it, start)| self.py_enumerate(it, start)))
            }
            // `open` の評価済み版は元から名前つきの 3 つ組を受け取る（そのまま渡せる）。
            "open" => Some(
                self.eval_builtin_open_evaled(
                    args.into_iter().map(|(k, v)| (k, v, true)).collect(),
                ),
            ),
            // キーワード引数を取る Python の組み込み（タスク 3-2・本体は `eval/py_builtins.rs`）。
            "min" | "max" | "sum" | FLOAT_SUM | COMPLEX_SUM | "sorted" | "round" | "pow" => {
                let (pos, kw) = super::py_builtins::split_named(args);
                Some(match name {
                    "min" => self.py_min_max(pos, kw, false),
                    "max" => self.py_min_max(pos, kw, true),
                    "sum" | FLOAT_SUM | COMPLEX_SUM => self.py_sum(name, pos, kw),
                    "sorted" => self.py_sorted(pos, kw),
                    "round" => self.py_round(pos, kw),
                    _ => self.py_pow(pos, kw),
                })
            }
            // `exp(x, base=..)` / `log(x, base=..)`。`exp2` などの底が決まった版はキーワードを取らない。
            "exp" | "log" => {
                let (pos, kw) = super::py_builtins::split_named(args);
                Some(self.py_exp_log(name, pos, kw))
            }
            // ここに無い名前はコンパイラが `CallBuiltinKw` を発行しない（到達しない）。
            _ => None,
        }
    }

    /// flat リスト組み込み（`create_flat_int_list` / `flat_get_int` / `flat_set_int`）の**唯一の実装**。
    ///
    /// ツリーウォーク（`eval_builtin_ident_call`）と VM（`CallBuiltin` → `eval_builtin_evaled`）の
    /// 両方がここへ委譲する（#27-c）。以前はツリーウォーク側にしか無く、VM は `is_builtin_callee` で
    /// bail していた（`langtons_ant.ar` / `langtons_ant_profile.ar` の最上位が丸ごとツリーウォーク）。
    ///
    /// 全て**評価済み引数の純関数**（副作用は `flat_set_int` のバッファ書き込みのみ）なので、
    /// 評価順の違いは生じない。
    pub(crate) fn eval_builtin_flat_evaled(
        &mut self,
        name: &str,
        args: Vec<Value>,
    ) -> Result<Value, String> {
        match name {
            // create_flat_int_list(size, val) → fixed_list[Cell]
            // フラットなバイト列を直接確保する（Cell インスタンスは作らない）。
            // 'Cell' クラスがスコープに要る（`from ant_render import Cell`）。
            "create_flat_int_list" => {
                if args.len() != 2 {
                    return Err(
                        "TypeError: create_flat_int_list() takes exactly 2 arguments".to_string()
                    );
                }
                let size = match &args[0] {
                    Value::Int(n) => *n as usize,
                    _ => {
                        return Err(
                            "TypeError: create_flat_int_list: size must be int".to_string()
                        )
                    }
                };
                let init = match &args[1] {
                    Value::Int(n) => *n,
                    _ => {
                        return Err("TypeError: create_flat_int_list: val must be int".to_string())
                    }
                };
                let cell_class = match self.get_val("Cell") {
                    Some(Value::Class(c)) => c,
                    _ => {
                        return Err(
                            "NameError: create_flat_int_list requires 'Cell' class in scope"
                                .to_string(),
                        )
                    }
                };
                let init_bytes = init.to_le_bytes();
                let mut raw = vec![0u8; size * 8];
                for chunk in raw.chunks_exact_mut(8) {
                    chunk.copy_from_slice(&init_bytes);
                }
                let flat_data = crate::interpreter::value::FlatListData {
                    data: raw,
                    len: size,
                    allocated_size: size,
                };
                let layout = crate::interpreter::value::FlatLayout {
                    class_name: "Cell".to_string(),
                    fields: vec![(
                        "v".to_string(),
                        crate::interpreter::value::FlatFieldTy::Int,
                    )],
                    stride: 8,
                    class: cell_class.clone(),
                };
                Ok(Value::FrozenList {
                    state: crate::interpreter::value::SharedColl::from_data(flat_data),
                    layout: crate::interpreter::value::ShRc::new(layout),
                })
            }
            // flat_get_int(grid, idx) → int
            "flat_get_int" => {
                if args.len() != 2 {
                    return Err("TypeError: flat_get_int() takes exactly 2 arguments".to_string());
                }
                let idx = match &args[1] {
                    Value::Int(n) => *n as usize,
                    _ => return Err("TypeError: flat_get_int: idx must be int".to_string()),
                };
                match &args[0] {
                    Value::FrozenList { state, .. } => {
                        let s = state.borrow();
                        if idx >= s.len {
                            return Err(format!(
                                "IndexError: flat_get_int index {idx} out of range (len {})",
                                s.len
                            ));
                        }
                        let off = idx * 8;
                        let bytes: [u8; 8] = s.data[off..off + 8].try_into().unwrap();
                        Ok(Value::Int(i64::from_le_bytes(bytes)))
                    }
                    other => Err(format!(
                        "TypeError: flat_get_int expects fixed_list, got {}",
                        self.type_name(other)
                    )),
                }
            }
            // flat_set_int(grid, idx, val) → None — フラットバッファへ直接書き込む
            "flat_set_int" => {
                if args.len() != 3 {
                    return Err("TypeError: flat_set_int() takes exactly 3 arguments".to_string());
                }
                let idx = match &args[1] {
                    Value::Int(n) => *n as usize,
                    _ => return Err("TypeError: flat_set_int: idx must be int".to_string()),
                };
                let val = match &args[2] {
                    Value::Int(n) => *n,
                    _ => return Err("TypeError: flat_set_int: val must be int".to_string()),
                };
                match &args[0] {
                    Value::FrozenList { state, .. } => {
                        let mut s = state.borrow_mut();
                        if idx >= s.len {
                            return Err(format!(
                                "IndexError: flat_set_int index {idx} out of range"
                            ));
                        }
                        let off = idx * 8;
                        s.data[off..off + 8].copy_from_slice(&val.to_le_bytes());
                        Ok(Value::None)
                    }
                    other => Err(format!(
                        "TypeError: flat_set_int expects fixed_list, got {}",
                        self.type_name(other)
                    )),
                }
            }
            other => Err(format!("NameError: '{other}' is not defined")),
        }
    }
}

impl Interpreter {
    /// 組み込みの `len(x)` の本体（7-18）。`__len__` を持つインスタンスはそれを呼ぶ。
    ///
    /// ⚠ 以前は 3 つの呼び出し経路（`eval/builtins.rs` に 2 つ・`eval/calls.rs` に 1 つ）がそれぞれ同じ規則を写していて、
    ///   3-1 で `bytes` を足したときに `calls.rs` の写しだけ取りこぼした（Python のオブジェクトも無かった）。型注釈の無い
    ///   経路（非同期タスクの本体など）の `len(bytes)` が TypeError になっていた。
    pub(crate) fn len_of(&mut self, val: Value) -> Result<Value, String> {
        // 組み込みのコンテナ（結果が決まる形は `fast_len` だけが数える・speed_plan.md 2-13）
        if let Some(n) = super::builtin_fast::fast_len(&val) {
            return Ok(Value::Int(n));
        }
        let has_instance_len = match &val {
            Value::Instance(inst_rc) => inst_rc.borrow().class().methods.contains_key("__len__"),
            _ => false,
        };
        if has_instance_len {
            // borrow を落としてから呼ぶ
            return self.eval_method_call_evaled(val, "__len__", vec![]).and_then(|r| match r {
                Value::Int(n) => Ok(Value::Int(n)),
                other => Err(format!("TypeError: __len__ must return int, not '{}'", self.type_name(&other))),
            });
        }
        match &val {
            Value::PyObject(handle) => crate::interpreter::py_interop::py_len(handle),
            _ => Err(format!("TypeError: object of type '{}' has no len()", self.type_name(&val))),
        }
    }
}

/// `range(..)` の評価済みの引数から `(start, stop, step)`。引数が 1〜3 個の `int` でなければ `TypeError`、刻みが 0 なら
/// `ValueError`（CPython と同じ・known_bugs.md #72。以前は黙って空のリストだった）。
/// ⚠ 数の配列の規則はここと [`range_has`] だけ。組み込みの `range`（[`range_list`]）と VM の `for t in range(..)`
/// （`Op::ForRangePrep` / `Op::ForRange`・リストを作らずに回す・speed_plan.md 3-8）が共有する。
pub(crate) fn range_bounds(args: &[Value]) -> Result<(i64, i64, i64), String> {
    match args {
        [Value::Int(stop)] => Ok((0, *stop, 1)),
        [Value::Int(start), Value::Int(stop)] => Ok((*start, *stop, 1)),
        [Value::Int(start), Value::Int(stop), Value::Int(step)] => {
            if *step == 0 {
                return Err("ValueError: range() arg 3 must not be zero".to_string());
            }
            Ok((*start, *stop, *step))
        }
        _ => Err("TypeError: range() takes 1\u{2013}3 integer arguments".to_string()),
    }
}

/// `cur` が `range(.., stop, step)` の列の中か（`step` は 0 でない）。
#[inline(always)]
pub(crate) fn range_has(cur: i64, stop: i64, step: i64) -> bool {
    if step > 0 {
        cur < stop
    } else {
        cur > stop
    }
}

/// `range(..)` の値（数のリスト）。
/// ⚠ 次の数が `i64` を越えるなら、そこで終わる（越えた数は `stop` の先にある）。以前は `i += step` が桁あふれした。
fn range_list(args: &[Value]) -> Result<Value, String> {
    let (start, stop, step) = range_bounds(args)?;
    let mut items = Vec::new();
    let mut i = start;
    while range_has(i, stop, step) {
        items.push(Value::Int(i));
        match i.checked_add(step) {
            Some(n) => i = n,
            None => break,
        }
    }
    Ok(Value::List(crate::interpreter::ListRef::new(items)))
}
