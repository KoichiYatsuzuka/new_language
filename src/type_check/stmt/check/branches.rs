// stmt/check/branches.rs — 分岐の検査: `if` / `match` / `except` の条件とパターン・型ガードの絞り込み。

use super::*;

impl TypeChecker {
    /// `match` 文を型検査する。`is Type` パターンでは対象変数を各アームスコープ内で絞り込む。
    pub(super) fn check_match(&mut self, subject: &Expr, arms: &[MatchArm]) {
        self.check_match_arms(subject, arms);
    }

    /// 型ガードの型名が存在するかを検査する（**妥当性検査**・タスク 3.4・検体 X6）。
    ///
    /// ⚠⚠ これが無いと `is NoSuchType:` が**黙って通り、アームが永久に死ぬ**。さらにアームの中では
    /// 対象変数がその存在しないクラスへ絞り込まれるので、**メンバーアクセスが全て無検査**に
    /// なる（`d.totally_missing_field` が通っていた・実測）。
    ///
    /// ⚠ 整合性検査（3 分類）ではなく**妥当性検査**。「2 つの型が適合するか」ではなく
    /// 「名前が在るか」を見る別系統（D-14）。
    /// ⚠ **判らない名前は通さない**が、型変数（`fn f[T]` の `T`）は正当なので除く。
    ///
    /// ⚠⚠ **`match` のアームだけでなく `x is T` のすべて**で呼ぶ（フェーズ10 10-10）。以前は `match` の
    ///   アームからしか呼ばれておらず、`if x is NoSuch:` も式の `x is Nope` も黙って通っていた（実測）。
    /// ⚠ import 先を読めていない環境（エディタ）では、名前が無いことをエラーと言えないので見送る
    ///   （`check_ann_names_exist` と同じ判断）。
    pub(crate) fn check_guard_type_exists(&mut self, type_name: &str) {
        if self.registry_incomplete {
            return;
        }
        // プリミティブ・`Any` 等は `from_ann` が解釈できるので、それで判定する。
        // ⚠ `from_ann` は**大文字始まりの未知の識別子をクラス名にする**ので、
        //    `Some(..)` でも「在る」ことの証明にはならない（`NamedInstance` は要確認）。
        let untestable = |outer: Option<&str>| TypeErrorKind::Annotation(AnnotationError::GuardTypeNotTestable {
            type_name: type_name.to_string(),
            outer: outer.map(str::to_string),
        });
        match InferredType::from_ann(type_name) {
            Some(InferredType::NamedInstance(n)) => {
                // ⚠ import していないモジュールの型は書けない（2026-10-02）。
                if self.report_unimported_module_type(&n) {
                    return;
                }
                // テンプレート型変数・クラス・trait・protocol・`generator`（実行時の型名）は正当。
                if self.type_name_exists(n.as_str()) {
                    return;
                }
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Annotation(AnnotationError::UnknownGuardType { type_name: type_name.to_string() }),
                    span: None,
                });
            }
            // テンプレートの具体化（`is Stack[int]`・10-10）。単相化した具体クラスなので判定できる。
            // ⚠ テンプレートでない名前・知らない名前に `[..]` が付いていたら未知の型として弾く。
            Some(InferredType::GenericInstance { ref name, .. }) => {
                if self.report_unimported_module_type(name) {
                    return;
                }
                // 総称の protocol（`is Holder[int]`・6-5）は型引数を実行時に確かめられない（CPython の `isinstance` と
                // 同じ）。素の名前（`is Holder`）は構造で確かめる。
                if self.registry.is_protocol(&self.registry.resolve(name)) {
                    self.report_error(StaticTypeError { kind: untestable(Some(name.as_str())), span: None });
                    return;
                }
                let is_template = self
                    .registry
                    .template_params(name)
                    .is_some_and(|p| !p.is_empty());
                if is_template || self.state.is_type_param(name) {
                    return;
                }
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Annotation(AnnotationError::UnknownGuardType { type_name: type_name.to_string() }),
                    span: None,
                });
            }
            // `Ptr[T]` は要素型まで実行時に判定できる（ffi_value_exchange_plan.md 3-3・`ptr_ann_matches`）。
            // 要素は注釈と同じ規則（C の型か、名前の在る構造体）で見る。
            Some(InferredType::Ptr(ref e)) => {
                let crate::type_check::PtrElem::Type(t) = &**e else { return };
                if !self.bad_ptr_elems(&InferredType::Ptr(e.clone())).is_empty() {
                    self.report_error(StaticTypeError {
                        kind: TypeErrorKind::Annotation(AnnotationError::PtrElemNotCType { elem: t.clone(), what: "type guard".to_string() }),
                        span: None,
                    });
                    return;
                }
                let mut names = Vec::new();
                t.collect_type_names(&mut names);
                for n in names {
                    if !self.report_unimported_module_type(&n) && !self.type_name_exists(&n) {
                        self.report_error(StaticTypeError {
                            kind: TypeErrorKind::Annotation(AnnotationError::UnknownGuardType { type_name: type_name.to_string() }),
                            span: None,
                        });
                    }
                }
            }
            // 型引数つきの組み込み型は `is` で判定できない（`GuardTypeNotTestable` の doc）。
            // 容器（`list[int]` …）は外側しか確かめられず、`Union[..]` / 関数型などは実行時の `is`
            // （`value_is_type`・クラス名と組み込みの型名だけを見る）では常に偽になる。
            // ⚠ `[` の無い綴り（`is list` / `is function`）は従来どおり正当。
            Some(ref t) if type_name.contains('[') => {
                let outer = match t {
                    InferredType::ListOf(_) => Some("list"),
                    InferredType::FixedListOf(_) => Some("fixed_list"),
                    InferredType::ListLikeOf(_) => Some("list_like"),
                    InferredType::SetOf(_) => Some("set"),
                    InferredType::FrozenSetOf(_) => Some("frozenset"),
                    InferredType::DictOf(_, _) => Some("dict"),
                    InferredType::Tuple(_) => Some("tuple"),
                    InferredType::IteratorOf(_) => Some("generator"),
                    _ => None,
                };
                self.report_error(StaticTypeError { kind: untestable(outer), span: None });
            }
            // プリミティブ・コレクション・`Union` 等は解釈できた時点で存在が確かめられている。
            Some(_) => {}
            // `from_ann` が解釈できない綴りは未知として扱う。
            None => self.report_error(StaticTypeError {
                kind: TypeErrorKind::Annotation(AnnotationError::UnknownGuardType { type_name: type_name.to_string() }),
                span: None,
            }),
        }
    }

    /// `match` のアームを型検査する（**文と式で共有**・タスク 2.9）。
    ///
    /// ⚠⚠ **以前は `match` 式がこの絞り込みを持っていなかった。** `Expr::MatchExpr`
    /// （`infer.rs`）は `Case` の infer とアーム本体の検査だけで `IsType` の絞り込みを
    /// していなかったため、**文と式で意味論が違った**（実測）:
    ///
    /// ```arrow
    /// match v:                     # 文 → 絞り込まれる
    ///     is Dog:
    ///         let s: str = v.n     # ✅ int → str でエラー
    ///
    /// let r = match v ->int:       # 式 → 絞り込まれなかった
    ///     is Dog:
    ///         let s: str = v.n     # ⛔ 通っていた
    /// ```
    ///
    /// ⇒ アームの処理を 1 箇所に集約し、文・式の両方から呼ぶ。**別々に書くと再びずれる。**
    pub(crate) fn check_match_arms(&mut self, subject: &Expr, arms: &[MatchArm]) {
        let subject_ty = self.infer(subject);
        // アームのどれかに必ず入るなら控える（本体の終わりに届くかの判定・`fallthrough.rs`・open_bugs.md #35）
        if self.match_is_exhaustive(&subject_ty, arms) {
            self.exhaustive_matches.insert(subject as *const Expr as usize);
        }
        // 絞り込めるのは対象が**単なる識別子**のときだけ（再 `declare` で実装しているため）。
        let subject_name: Option<String> = if let Expr::Ident { name: n, .. } = subject {
            Some(n.clone())
        } else {
            None
        };
        // 前の `is` のアームのどれにも合わなかったことから分かる対象の型（最後の `case _:` の本体から見える・open_bugs.md #155）
        let mut rest: Option<InferredType> = None;
        for arm in arms {
            self.push_scope();
            if let (Some(name), Some(ty)) = (&subject_name, &rest) {
                self.declare_narrowed(name.clone(), ty.clone());
            }
            if let (Some(name), MatchPattern::IsType(t)) = (&subject_name, &arm.pattern) {
                let guard = (name.clone(), t.clone(), false, Span::unknown());
                rest = self.guard_false_side(Some(&guard)).map(|(_, ty)| ty).or(rest);
            }
            self.push_scope();
            match &arm.pattern {
                MatchPattern::Case(expr) => {
                    // ⚠ パターンの型が subject と決して一致しない＝**アームが死ぬ**（タスク 5.4・検体 X5）。
                    let pat_ty = self.infer(expr);
                    if !self.check_case_type_pattern(&subject_ty, &pat_ty, expr) {
                        self.check_case_pattern_type(&subject_ty, &pat_ty);
                    }
                }
                MatchPattern::IsType(type_name) => {
                    self.check_guard_type_exists(type_name);
                    if let Some(ref var_name) = subject_name {
                        let narrowed = Self::type_from_guard_name(type_name);
                        let narrowed = match self.lookup(var_name).map(|v| v.ty.clone()) {
                            Some(t) => self.guard_true_type(&t, narrowed),
                            None => narrowed,
                        };
                        self.declare_narrowed(var_name.clone(), narrowed);
                    }
                }
            }
            self.check_stmts(&arm.body);
            self.pop_scope();
            self.pop_scope();
        }
    }

    /// `case` のパターン `pattern`（型は `pat_ty`）が型なのに、対象が型の値でなければ報告して `true` を返す（open_bugs.md #155）。
    ///
    /// 例: 対象が `Any` の `case list:` は、対象が型 `list` そのもののときにしか当たらない。`is list:` と書く。対象が `type` か、項に
    /// `type` を持つ `Union`（`Option[type]`）なら、型どうしの比較として書ける。
    fn check_case_type_pattern(&mut self, subject_ty: &InferredType, pat_ty: &InferredType, pattern: &Expr) -> bool {
        let is_type = |t: &InferredType| matches!(t, InferredType::TypeVal | InferredType::TypeValOf(_));
        let subject_may_be_type = match subject_ty {
            InferredType::Union(ts) => ts.iter().any(is_type),
            // 読めていない import 先の型（エディタ）は、エラーと言えない
            InferredType::Unresolved => self.registry_incomplete,
            t => is_type(t) || *t == InferredType::Never,
        };
        let path = pattern.dotted_path();
        // 組み込みの型の名前（`list` / `range` …）の読みは型の値の型を持たない（`Unresolved`）ので、名前で見る
        let builtin = |n: &str| {
            crate::type_check::BUILTIN_TYPE_NAMES.iter().any(|t| t.name == n) || matches!(n, "slice" | "range") || self.type_name_exists(n)
        };
        // `case generator:` など、注釈にしか書けない型の名前は `UndefinedName` になっているので重ねない
        let free = |n: &str| self.lookup(n).is_none() && self.visible_fn_sigs(n).is_none() && !self.already_reported_undefined(n);
        let named = path.as_deref().is_some_and(|n| free(n) && builtin(n));
        if !(is_type(pat_ty) || named) || subject_may_be_type {
            return false;
        }
        let written = match pat_ty {
            // 型の値を入れた変数（`let t: type = int`）は、`is` に書ける名前が無い
            InferredType::TypeVal => None,
            InferredType::TypeValOf(t) => path.or_else(|| Some(t.to_string())),
            _ => path,
        };
        let kind = OperationError::CaseTypePattern { pattern: written, subject: subject_ty.clone() };
        self.with_anchor(pattern.anchor_span().cloned(), |c| {
            c.report_error(StaticTypeError { kind: TypeErrorKind::Operation(kind), span: None })
        });
        true
    }

    /// `except T:` の `T` が例外クラスかを検査する（タスク 7.1・検体 `E2`）。
    ///
    /// ⚠⚠ これは「型が違う」ではなく「**アームが永久に死ぬ**」という妥当性の指摘
    /// （3.4 の `UnknownGuardType` と同じ系統）。実測では `except NotAnError:` は
    /// 一致せず、例外がそのまま伝播して実行時 `Traceback` になる。
    ///
    /// ⚠ 例外クラスの判定は `raise` 側と**同じ述語**（`class_implements_trait(.., "Error")`）を
    /// 使う。組み込み例外は `class_bases = ["Error"]` で登録されており、利用者の
    /// `class MyErr(Error)` も同じ経路で通る。
    pub(super) fn check_except_type(&mut self, type_name: &str) {
        // `except Error` は「すべての例外」のつもりで書かれる。書くべきは `except Exception`（10-19）。
        if type_name == "Error" {
            self.report_error(StaticTypeError { kind: TypeErrorKind::ExceptOnErrorTrait, span: None });
            return;
        }
        // ⚠ import していないモジュールの例外クラスは書けない（2026-10-02）。
        if self.report_unimported_module_type(type_name) {
            return;
        }
        // テンプレートの本体の型変数（`except T as e:`）は、具体化した本体で検査する（open_bugs.md #174）
        if self.state.is_type_param(type_name) {
            return;
        }
        // 未知の名前は「存在しないクラス」として弾く（`UnknownGuardType` と同じ理由）。
        if !self.registry.is_known_class(type_name) {
            // ⚠ trait / protocol 名は `is_known_class` に載らないので、そちらも見てから判断する。
            if self.registry.is_known_trait(type_name) || self.registry.is_protocol(type_name) {
                return;
            }
            // ⚠ import 先を読めていない環境（エディタ）では、名前が無いことをエラーと言えない
            //   （`check_guard_type_exists` と同じ判断）。`except m.Err:`（タスク 4-3）の `m` のクラスが
            //   見えず、正しいプログラムに偽のエラーを出していた（`compare_wasm_frontend` の INVENTED）。
            if self.registry_incomplete {
                return;
            }
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::ExceptNotError {
                    type_name: type_name.to_string(),
                    reason: "not a known type",
                },
                span: None,
            });
            return;
        }
        if self.class_implements_trait(type_name, "Error") {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::ExceptNotError {
                type_name: type_name.to_string(),
                reason: "not an exception class",
            },
            span: None,
        });
    }

    /// `if` / `while` の条件が `bool` かを検査する（決定 D-12・タスク 5.5・検体 `K1` / `K2`）。
    ///
    /// ## Arrow は真偽性を使わない
    ///
    /// | 書き方 | 真偽性（旧） | **`bool` 厳密（決定）** |
    /// |---|---|---|
    /// | `if 0:` | 書けた（偽） | **静的エラー** → `if n != 0:` |
    /// | `if xs:`（リスト） | 書けた（空なら偽） | **静的エラー** → `if len(xs) > 0:` |
    /// | `if some_func:` | 書けた（**常に真**） | **静的エラー** |
    ///
    /// 実利は「**常に真になる条件の書き間違い**」（`()` を忘れた `if some_func:` など）を
    /// 静的に捕まえられること。
    ///
    /// ⚠⚠ **`is_truthy` は撤去していない。** `not` / `and` / `or` の評価と、ネイティブ ABI の
    /// 関数表 export（C ABI なので削除・改名すると FFI が壊れる）で要る。D-12 は
    /// 「条件位置に静的検査を足す」ことであって実行時の真偽性の撤去ではない。
    ///
    /// ⚠ 前提はタスク 2.5（D-10）。`and` / `or` が結果型を**被演算子の join** にしたので
    /// `if a and b:`（非 bool）がここで落ちる。結果型が `Bool` 固定のままなら通ってしまう。
    pub(crate) fn check_condition_is_bool(&mut self, cond: &Expr, keyword: &'static str) {
        let ty = self.infer(cond);
        // ⚠ 本当に判らない型だけ見送る。クラスや数値は**弾く対象**（常に真になる書き間違い）。
        if matches!(ty, InferredType::Unresolved | InferredType::Any | InferredType::Never) {
            return;
        }
        if matches!(ty, InferredType::Bool) {
            return;
        }
        // 条件の式を指す（3-3）。錨が無ければ今の錨（`if` 式）か文の位置（`if` / `while`）。
        self.report_error_at(cond, StaticTypeError {
            kind: TypeErrorKind::ConditionNotBool {
                keyword: keyword.to_string(),
                got: ty,
            },
            span: None,
        });
    }

    /// `case` パターンが subject と**一致しうるか**を検査する（タスク 5.4・検体 `X5`）。
    ///
    /// ## これは「型の不一致」ではなく「**アームが死ぬ**」という指摘
    ///
    /// ⚠⚠ タスク 4.4 で `==` の異型比較を厳密化しようとして**撤回した**のを混同しないこと。
    /// `1 == "a"` が `False` を返すのは**仕様**（意味のある答えがある）。一方
    /// `match (a: int): case "s":` は**到達できない分岐**で、`UnknownGuardType`（3.4）と
    /// 同じ「書いた本人の意図と結果が食い違う」系統。
    ///
    /// ## 判定は `==` と同じ規則に合わせる（実測）
    ///
    /// | subject | pattern | 実行時 |
    /// |---|---|---|
    /// | `int` | `1.0` | **一致する**（`uint → int → float` の昇格ラティス） |
    /// | `float` | `1` | **一致する** |
    /// | `int` | `True` | 一致しない（`bool` はラティスの対象外） |
    /// | `str` | `"x"` | 一致する |
    ///
    /// ⚠ クラス（`__eq__` を定義できる）・enum・`Union`・`Any`・`Unresolved` は
    /// **素通し**。判定材料が無いものを弾くと偽陽性になる。
    fn check_case_pattern_type(&mut self, subject_ty: &InferredType, pat_ty: &InferredType) {
        use InferredType as T;
        let opaque = |t: &T| {
            matches!(
                t,
                T::Unresolved
                    | T::Any
                    | T::Never
                    | T::NamedInstance(_)
                    | T::GenericInstance { .. }
                    | T::SelfType
                    | T::Protocol(..)
                    | T::Union(_)
                    | T::Intersection(_)
                    | T::Result(_, _)
                    | T::Namespace(..)
                    | T::PyNamespace(..)
                    | T::TypeVal
                    | T::TypeValOf(_)
            )
        };
        if opaque(subject_ty) || opaque(pat_ty) {
            return;
        }
        // ⚠ 数値は昇格ラティスで比較されるので相互に一致しうる（`bool` は含めない）。
        let numeric = |t: &T| matches!(t, T::Int | T::Float | T::Complex);
        if numeric(subject_ty) && numeric(pat_ty) {
            return;
        }
        // ⚠ 記憶域ではないので `Site::Other`（`__cast__` は挿入されない）。
        //    どちらの向きでも通れば一致しうるとみなす（`list[⊥]` のような下界を通すため）。
        let site = crate::type_check::type_utils::Site::Other;
        if self.types_compatible(pat_ty, subject_ty, site)
            || self.types_compatible(subject_ty, pat_ty, site)
        {
            return;
        }
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Operation(OperationError::CasePatternNeverMatches {
                subject: subject_ty.clone(),
                pattern: pat_ty.clone(),
            }),
            span: None,
        });
    }

    /// `if` / `elif` / `else` を型検査する。各分岐の条件が型ガード
    /// (`is Type` / `x.is_OK()` / `x.is_ERR()`) のとき、その分岐スコープ内で
    /// 対象変数の型を絞り込む。
    ///
    /// ⚠ 後ろの `elif` / `else` には、**前の条件の型ガードが偽だったこと**から分かる型を入れる（open_bugs.md の #69）:
    /// `Union` / `Option` の変数は `x is T` の後ろで `T` を除いた残りの型（`x is not T` の後ろでは `T`）、`Result` の変数は
    /// `r.is_OK()` の後ろで `Err` の中の値（`r.is_ERR()` の後ろで `Ok` の中の値）。`Union[int, float, str]` の `if x is str:`
    /// の `else:` の `x` は `Union[int, float]`。
    /// ⚠ `Union` / `Option` の残りは後ろの `elif` の**条件**からも見える（`elif x > 0:`）。`Result` の残りは `elif` の本体と
    ///   `else` の本体だけ（条件の `r.is_ERR()` は `Result` の値を読むので、中の値を取り出す読みにしない）。
    /// ⚠ 全部の分岐が必ず抜け（`return` / `raise` / `break` / `continue`）、`else` が無ければ、後ろの文にも残りの型を持ち越す
    ///   （早期 return・open_bugs.md #33）。`if x is None: return 0` の後ろの `x` は `int`。持ち越すのは今のスコープ（`if` を書いた
    ///   ブロック）の終わりまでで、代入で絞り込んだ型と違う値を入れたら外れる（`declare_narrowed`）。`Result` の中の値は付け替えの
    ///   できない変数（`let`）だけ。モジュールの最上位では `let` の変数だけ（後で定義する関数の本体が絞り込んだ型で読むので、`mut` の
    ///   大域を後で付け替えると合わなくなる）。
    pub(super) fn check_if(&mut self, branches: &[(Expr, Vec<Stmt>)], else_body: &Option<Vec<Stmt>>) {
        let (rest, rest_result) = self.check_if_chain(branches, else_body);
        if else_body.is_some() || branches.iter().any(|(_, b)| self.can_fall_through(b)) {
            return;
        }
        let top_level = self.state.scope_depth() == 0;
        for (name, ty) in rest {
            if !(top_level && self.lookup(&name).is_some_and(|i| i.mutable)) {
                self.declare_narrowed(name, ty);
            }
        }
        for (name, ty, is_ok) in rest_result {
            if self.lookup(&name).is_some_and(|i| !i.mutable) {
                self.declare_result_narrowed(name, ty, is_ok);
            }
        }
    }

    /// `if` / `elif` / `else` の連なり（文と式 `->T` で共有）を検査し、全部の条件が偽だったことから分かる型（`Union` / `Option` の
    /// 変数の残りの型と、`Result` の変数の中の値）を返す。
    #[allow(clippy::type_complexity)]
    pub(crate) fn check_if_chain(
        &mut self,
        branches: &[(Expr, Vec<Stmt>)],
        else_body: &Option<Vec<Stmt>>,
    ) -> (Vec<(String, InferredType)>, Vec<(String, InferredType, bool)>) {
        // 前の分岐の条件が偽だったことから分かる型（変数名 → 型）。`Result` は（型・`Ok` の側か）
        let mut rest: Vec<(String, InferredType)> = Vec::new();
        let mut rest_result: Vec<(String, InferredType, bool)> = Vec::new();
        for (cond, body) in branches {
            // 外側のスコープ: 前の分岐で残った `Union` / `Option` の型（条件からも見える）
            let outer = !rest.is_empty();
            if outer {
                self.push_scope();
                for (name, ty) in &rest {
                    self.declare_narrowed(name.clone(), ty.clone());
                }
            }
            let (guard_opt, partial) = self.detect_type_guard(cond);
            // Result 型ガード (`x.is_OK()` / `x.is_ERR()`) は type_guard より優先する。
            let result_guard = self.detect_result_guard(cond);
            // この条件が偽のときに分かる型（後ろの `elif` / `else` へ持ち越す）
            let false_side = match partial {
                false => self.guard_false_side(guard_opt.as_ref()),
                true => guard_opt.as_ref().filter(|g| g.2).and_then(|g| {
                    let known = self.known_elements(&g.0, &g.1, true);
                    known.map(|t| (g.0.clone(), t)).or_else(|| self.guard_false_side(Some(g)))
                }),
            };
            let result_false_side = self.result_guard_false_side(cond);
            let (narrowed, error_info) = self.narrow_by_guard(guard_opt, partial);

            // ⚠ 条件は `bool` でなければならない（D-12・検体 K1）。
            self.check_condition_is_bool(cond, "if");

            if let Some((var_name, var_type, span)) = error_info {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::Operation(OperationError::IsNotOnNonUnion { var_name, var_type }),
                    span: Some(span),
                });
            }

            self.push_scope();
            for (name, ty, is_ok) in &rest_result {
                self.declare_result_narrowed(name.clone(), ty.clone(), *is_ok);
            }
            if let Some((var_name, narrowed_ty, is_ok)) = result_guard {
                self.declare_result_narrowed(var_name, narrowed_ty, is_ok);
            } else if let Some((var_name, narrowed_ty, _is_mut)) = narrowed {
                self.declare_narrowed(var_name, narrowed_ty);
            }
            self.check_stmts(body);
            self.pop_scope();
            if outer {
                self.pop_scope();
            }
            if let Some((name, ty)) = false_side {
                rest.retain(|(n, _)| *n != name);
                rest.push((name, ty));
            }
            if let Some((name, ty, is_ok)) = result_false_side {
                rest_result.retain(|(n, _, _)| *n != name);
                rest_result.push((name, ty, is_ok));
            }
        }
        if let Some(body) = else_body {
            self.push_scope();
            for (name, ty) in &rest {
                self.declare_narrowed(name.clone(), ty.clone());
            }
            for (name, ty, is_ok) in &rest_result {
                self.declare_result_narrowed(name.clone(), ty.clone(), *is_ok);
            }
            self.check_stmts(body);
            self.pop_scope();
        }
        (rest, rest_result)
    }

    /// `while` の条件（文と式で共有）を検査し、条件が型ガード（`x is T` / `x is not T`）なら今のスコープ（本体のスコープ）で
    /// 対象の変数を絞り込む（open_bugs.md #33）。`while cur is not None:` の本体の `cur` は `None` を除いた型。
    /// ⚠ 本体で付け替えると絞り込みは外れ、外れたら本体を検査し直す（呼ぶ側の `with_loop_recheck`）。
    pub(crate) fn check_while_cond(&mut self, cond: &Expr) {
        // ⚠ 条件は `bool` でなければならない（D-12・検体 K2）。
        self.check_condition_is_bool(cond, "while");
        self.narrow_from_here(cond);
    }

    /// 条件 `cond` が真だと分かった所から後ろで、型ガードの変数を絞り込む（今のスコープ）。
    pub(super) fn narrow_from_here(&mut self, cond: &Expr) {
        let (guard, partial) = self.detect_type_guard(cond);
        let (narrowed, error_info) = self.narrow_by_guard(guard, partial);
        if let Some((var_name, var_type, span)) = error_info {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Operation(OperationError::IsNotOnNonUnion { var_name, var_type }),
                span: Some(span),
            });
        }
        if let Some((var_name, narrowed_ty, _)) = narrowed {
            self.declare_narrowed(var_name, narrowed_ty);
        }
    }

    /// `x is T` / `x is not T` の条件が**偽**のときの `x` の型（[`Self::check_if`] の後ろの `elif` / `else`・open_bugs.md の #69）。
    /// 今の `x` の型が `Union`（`Option` を含む）のときだけ: `is T` なら `T` を除いた残り、`is not T` なら `T`（`Union` の
    /// 項に `T` があるとき）。残りが無い（どの項も除いた）なら絞り込まない。
    fn guard_false_side(&self, guard: Option<&(String, String, bool, Span)>) -> Option<(String, InferredType)> {
        let (var_name, type_name, negated, _) = guard?;
        let InferredType::Union(types) = &self.lookup(var_name)?.ty else {
            return None;
        };
        // protocol（構造で満たす型）は `Union` の項と同じ型とは限らないので、残りを決められない
        if self.registry.is_protocol(type_name.as_str()) {
            return None;
        }
        let guard_ty = Self::type_from_guard_name(type_name);
        if *negated {
            let hit = types.iter().any(|t| *t == guard_ty || self.is_new_type_under(t, &guard_ty));
            return hit.then(|| (var_name.clone(), self.guard_true_type(&self.lookup(var_name).expect("looked up above").ty, guard_ty)));
        }
        let remaining: Vec<InferredType> =
            types.iter().filter(|t| **t != guard_ty && !self.is_new_type_under(t, &guard_ty)).cloned().collect();
        if remaining.len() == types.len() {
            return None;
        }
        let ty = match remaining.len() {
            0 => return None,
            1 => remaining.into_iter().next()?,
            _ => InferredType::Union(remaining),
        };
        Some((var_name.clone(), ty))
    }

    /// `r.is_OK()` / `r.is_ERR()` の条件が**偽**のときの `r`（`(変数名, 中の値の型, `Ok` の側か)`）。`is_OK()` が偽なら `Err` の中、
    /// `is_ERR()` が偽なら `Ok` の中（[`Self::check_if`]・open_bugs.md の #69）。
    fn result_guard_false_side(&self, cond: &Expr) -> Option<(String, InferredType, bool)> {
        let (name, _, is_ok) = self.detect_result_guard(cond)?;
        let InferredType::Result(ok_ty, err_ty) = &self.lookup(&name)?.ty else {
            return None;
        };
        Some(if is_ok { (name, *err_ty.clone(), false) } else { (name, *ok_ty.clone(), true) })
    }

    /// 条件式が `is Type` ガードなら `(変数名, 型名, 否定か, span)` を返す。
    ///
    /// 2 つ目は、型のほかの条件も付いているか: `x is C<|3|>` を消した `x is C and ..`（`refine::lower` の `sized_test`）は、真なら
    /// `x` は `C` だが、偽でも `C` かもしれない。⚠ 利用者が書いた `and` は絞り込まない（足したノードの番号で見分ける）。
    #[allow(clippy::type_complexity)]
    fn detect_type_guard(&self, cond: &Expr) -> (Option<(String, String, bool, Span)>, bool) {
        let (mut test, mut partial, mut flipped) = (cond, false, false);
        if let Expr::UnaryOp { op: crate::ast::UnaryOp::Not, operand } = cond {
            (test, flipped) = (operand, true);
        }
        while let Expr::BinOp { op: crate::ast::BinOp::And, left, node_id, .. } = test {
            if *node_id < crate::dep_syntax::FIRST_NODE {
                break;
            }
            (test, partial) = (left, true);
        }
        let Expr::IsType { expr, type_name, negated, span, .. } = test else {
            // メタ関数の本体の `m.kind == "meta_class"` は `m is meta_class` と同じ
            let kind = self.meta.is_some().then(|| crate::type_check::meta_bodies::kind_test(test)).flatten();
            return (kind.map(|(name, kind, negated, span)| (name, kind, negated != flipped, span)), false);
        };
        if flipped && !partial {
            return (None, false);
        }
        let var_name = match expr.as_ref() {
            Expr::Ident { name, .. } => name.clone(),
            // `if local::args is not None:` も絞り込む（型検査は `local::args` を名前 `local::args` で引く・open_bugs.md #57）
            Expr::LocalVar(name) => format!("local::{name}"),
            _ => return (None, false),
        };
        (Some((var_name, type_name.clone(), *negated || flipped, span.clone())), partial)
    }

    /// 条件式が Result 型ガード (`x.is_OK()` / `x.is_ERR()`) なら、絞り込んだ
    /// `(変数名, 絞り込み後の型, `Ok` の側か)` を返す。
    fn detect_result_guard(&self, cond: &Expr) -> Option<(String, InferredType, bool)> {
        let Expr::Call { func, args, .. } = cond else {
            return None;
        };
        if !args.is_empty() {
            return None;
        }
        let Expr::Attr { object, attr, .. } = func.as_ref() else {
            return None;
        };
        if attr != "is_OK" && attr != "is_ERR" {
            return None;
        }
        let Expr::Ident { name: var_name, .. } = object.as_ref() else {
            return None;
        };
        let info = self.lookup(var_name)?;
        let InferredType::Result(ok_ty, err_ty) = &info.ty else {
            return None;
        };
        let narrowed_ty = if attr == "is_OK" {
            *ok_ty.clone()
        } else {
            *err_ty.clone()
        };
        Some((var_name.clone(), narrowed_ty, attr == "is_OK"))
    }

    /// 依存型の型テスト `x is list[list[float]<|2|>]` を消した `x is list and ..` の頭 `list` を、変数 `name` の静的な型で分かっている
    /// 要素の型つきにしたもの。要素の型が 1 つに決まらなければ `None`。`union`: `Union` の変数に限る。
    fn known_elements(&self, name: &str, head: &str, union: bool) -> Option<InferredType> {
        let same = |t: &InferredType| match t {
            InferredType::ListOf(_) => head == "list",
            InferredType::DictOf(..) => head == "dict",
            InferredType::Tuple(_) => head == "tuple",
            _ => false,
        };
        match &self.lookup(name)?.ty {
            InferredType::Union(ts) => {
                let mut found = ts.iter().filter(|t| same(t));
                found.next().filter(|_| found.next().is_none()).cloned()
            }
            t => (!union && same(t)).then(|| t.clone()),
        }
    }

    /// 依存型の型テストを消した `x is list and len(x) == 3`（番号 `node_id` の、足した `and`）の右側での、`x` の型。
    pub(in crate::type_check) fn added_guard(&self, op: &crate::ast::BinOp, left: &Expr, node_id: u32) -> Option<(String, InferredType)> {
        if node_id < crate::dep_syntax::FIRST_NODE || *op != crate::ast::BinOp::And {
            return None;
        }
        let (name, head, _, _) = self.detect_type_guard(left).0.filter(|g| !g.2)?;
        let ty = self.known_elements(&name, &head, false).unwrap_or_else(|| Self::type_from_guard_name(&head));
        Some((name, ty))
    }

    /// 型ガード（[`Self::detect_type_guard`]）が真の側の絞り込み。`partial`: 型のほかの条件も付いている（依存型の型テスト）。
    #[allow(clippy::type_complexity)]
    fn narrow_by_guard(
        &mut self,
        guard: Option<(String, String, bool, Span)>,
        partial: bool,
    ) -> (Option<(String, InferredType, bool)>, Option<(String, InferredType, Span)>) {
        if !partial {
            return self.narrow_by_type_guard(guard);
        }
        let guard = guard.filter(|g| !g.2);
        let known = guard.as_ref().and_then(|g| self.known_elements(&g.0, &g.1, false));
        let (narrowed, error) = self.narrow_by_type_guard(guard);
        (narrowed.map(|(name, ty, m)| (name, known.unwrap_or(ty), m)), error)
    }

    /// `is Type` ガードから分岐スコープの絞り込みを計算する。
    /// 戻り値は `(絞り込み束縛, `is not` を非 Union に使ったときのエラー情報)`。
    #[allow(clippy::type_complexity)]
    fn narrow_by_type_guard(
        &mut self,
        guard_opt: Option<(String, String, bool, Span)>,
    ) -> (
        Option<(String, InferredType, bool)>,
        Option<(String, InferredType, Span)>,
    ) {
        let Some((var_name, type_name, negated, span)) = guard_opt else {
            return (None, None);
        };
        let guard_ty = if self.registry.is_protocol(type_name.as_str()) {
            InferredType::Protocol(type_name.clone(), Vec::new())
        } else {
            Self::type_from_guard_name(&type_name)
        };
        let (var_ty, is_mut, narrowed) = self
            .lookup(&var_name)
            .map(|v| (v.ty.clone(), v.mutable, v.narrowed_from.is_some()))
            .unwrap_or((InferredType::Unresolved, false, false));

        if negated {
            match &var_ty {
                InferredType::Union(types) => {
                    let remaining: Vec<InferredType> =
                        types.iter().filter(|t| **t != guard_ty && !self.is_new_type_under(t, &guard_ty)).cloned().collect();
                    let narrowed_ty = match remaining.len() {
                        0 => InferredType::Unresolved,
                        1 => remaining.into_iter().next().unwrap(),
                        _ => InferredType::Union(remaining),
                    };
                    (Some((var_name, narrowed_ty, is_mut)), None)
                }
                InferredType::Unresolved => (None, None),
                // 早期 return などで絞り込んだ変数への確かめ直し（`if v is None: return` の後の `if v is not None:`）はエラーにしない
                // （open_bugs.md #33）。型は絞り込んだまま
                // メタ関数の `m.kind != "meta_class"` は値の比較なので、種別が 1 つに決まっている `m` にも書ける
                _ if narrowed || self.meta.is_some() => (None, None),
                _ => (None, Some((var_name, var_ty.clone(), span))),
            }
        } else {
            // `is TypeName` guard: var_ty が交差型ならガード型の適合を検証する
            if let InferredType::Intersection(isect_types) = &var_ty {
                let isect_cloned = isect_types.clone();
                self.check_intersection_guard_type(&type_name, &isect_cloned, Some(span));
            }
            let guard_ty = self.guard_true_type(&var_ty, guard_ty);
            (Some((var_name, guard_ty, is_mut)), None)
        }
    }
}
