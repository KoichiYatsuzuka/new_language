// stmt/check/fallthrough.rs — 文の配列の終わりに届きうるか（open_bugs.md #35: 戻り値の型を宣言した関数の `return` の抜け）。

use super::*;

impl TypeChecker {
    /// 文の配列 `stmts` を上から実行して、**終わりに届きうるか**（どの文も「必ず抜ける」でない）。
    ///
    /// 「必ず抜ける」文: `return` / `quote` / `raise` / `break` / `continue`、全部の分岐が必ず抜ける `if`（`else` あり）と網羅した `match`、
    /// `break` の無い `while True:`、本体と全部の `except` が必ず抜ける `try`（`finally` が必ず抜けるときも）。
    /// ⚠ 呼んだ関数が戻らないか（`sys.exit()` など）は見ない（届きうる側に倒す）。メタ関数の `compile_error(..)` だけは抜けると見る。
    ///
    /// 例: `if x > 0: return x` だけの本体は届きうる。`if x > 0: return x` の後に `return 0` があれば届かない。
    pub(in crate::type_check) fn can_fall_through(&self, stmts: &[Stmt]) -> bool {
        stmts.iter().all(|s| self.stmt_completes(s))
    }

    /// 文 `s` を実行し終えて次の文へ進みうるか。
    fn stmt_completes(&self, s: &Stmt) -> bool {
        match s {
            // `block_return` は囲みの式（か `block:` 文）へ値を渡して抜ける
            Stmt::Return(..) | Stmt::Quote(..) | Stmt::Raise { .. } | Stmt::Break(_) | Stmt::Continue(_) | Stmt::BlockReturn(..) => false,
            Stmt::Expr(Expr::Call { func, .. }, _) if self.meta.is_some() => {
                !matches!(func.as_ref(), Expr::Ident { name, .. } if name == "compile_error")
            }
            Stmt::If { branches, else_body, .. } => match else_body {
                None => true,
                Some(e) => branches.iter().any(|(_, b)| self.can_fall_through(b)) || self.can_fall_through(e),
            },
            Stmt::Match { subject, arms, .. } => self.match_may_fall_through(subject, arms),
            // `while True:` は `break` が無ければ抜けない（`return` / `raise` でだけ抜ける）
            Stmt::While { cond, body, .. } => !matches!(cond, Expr::Bool(true)) || breaks_loop(body),
            // `block:` 文は `block_return` でも抜けて次の文へ進む
            Stmt::Block(b) => self.can_fall_through(b) || has_block_return(b),
            Stmt::Try { body, handlers, finally_body, .. } => {
                finally_body.as_ref().is_none_or(|f| self.can_fall_through(f))
                    && (self.can_fall_through(body) || handlers.iter().any(|h| self.can_fall_through(&h.body)))
            }
            _ => true,
        }
    }

    /// `->T` を付けた制御構文の式（`keyword`）が値を渡さずに終わりうる（`may_end_without_value`）のに、`T`（注釈 `return_type`）が
    /// `None` を受けないならエラー `ExprMayEndWithoutValue`（open_bugs.md #32）。`at` は式の位置（式を検査する前に控えたもの）。
    pub(in crate::type_check) fn check_expr_ends_with_value(
        &mut self,
        keyword: &str,
        return_type: &Option<String>,
        may_end_without_value: bool,
        at: Option<crate::token::Span>,
    ) {
        if !may_end_without_value {
            return;
        }
        let Some(expected) = return_type.as_deref().and_then(InferredType::from_ann) else { return };
        if self.return_needs_value(&expected) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::ExprMayEndWithoutValue { keyword: keyword.to_string(), expected },
                span: at,
            });
        }
    }

    /// `match` の式・文が、網羅していて全部のアームが抜けるか（`check_match_arms` が網羅を控えた後で呼ぶ）。
    pub(in crate::type_check) fn match_may_fall_through(&self, subject: &Expr, arms: &[MatchArm]) -> bool {
        !self.match_is_known_exhaustive(subject) || arms.iter().any(|a| self.can_fall_through(&a.body))
    }

    /// `subject` の `match` が網羅している（どれかのアームに必ず入る）と、`check_match_arms` が控えたか。
    pub(super) fn match_is_known_exhaustive(&self, subject: &Expr) -> bool {
        self.exhaustive_matches.contains(&(subject as *const Expr as usize))
    }

    /// `while` 式（本体 `body`・条件 `cond`）が `loop_yield` を持たず、反復を終えて抜けうるか（`while True:` で `break` が無ければ
    /// 抜けない）。
    pub(in crate::type_check) fn while_expr_may_end(cond: &Expr, body: &[Stmt]) -> bool {
        !crate::stmt_walk::body_has_loop_yield(body) && (!matches!(cond, Expr::Bool(true)) || breaks_loop(body))
    }

    /// `match` のアームのどれかに必ず入るか（対象の型 `subject_ty`）。`_` のアームがあるか、対象が enum で全部の値のアームがあるか、対象が
    /// `bool` で `True` と `False` のアームがあるか、対象の型（`Union` なら全部の型）がどれも `is` のアームの型と同じか。
    /// ⚠ `is` のアームは型が同じときだけ数える（親クラス・trait で受けるアームは届きうる側に倒す）。
    ///
    /// 例: `Color` の値 `RED` / `GREEN` の両方の `case Color.RED:` / `case Color.GREEN:` があれば網羅。
    /// `Union[int, str]` の対象に `is int:` と `is str:` のアームがあれば網羅。
    pub(in crate::type_check) fn match_is_exhaustive(&self, subject_ty: &InferredType, arms: &[MatchArm]) -> bool {
        let cases: Vec<&Expr> = arms
            .iter()
            .filter_map(|a| match &a.pattern {
                MatchPattern::Case(e) => Some(e),
                MatchPattern::IsType(_) => None,
            })
            .collect();
        if cases.iter().any(|e| matches!(e, Expr::Ident { name, .. } if name == "_")) {
            return true;
        }
        let tested: Vec<InferredType> = arms
            .iter()
            .filter_map(|a| match &a.pattern {
                MatchPattern::IsType(n) => Some(Self::type_from_guard_name(n)),
                MatchPattern::Case(_) => None,
            })
            .collect();
        let covered = |t: &InferredType| tested.iter().any(|g| g == t);
        match subject_ty {
            InferredType::Union(ts) if ts.iter().all(covered) => return true,
            t if !matches!(t, InferredType::Unresolved | InferredType::Any) && covered(t) => return true,
            _ => {}
        }
        match subject_ty {
            InferredType::Bool => {
                cases.iter().any(|e| matches!(e, Expr::Bool(true))) && cases.iter().any(|e| matches!(e, Expr::Bool(false)))
            }
            InferredType::NamedInstance(name) => match self.enum_members(name) {
                Some(members) => members.keys().all(|m| {
                    cases.iter().any(|e| matches!(e, Expr::Attr { attr, .. } if attr == m))
                }),
                None => false,
            },
            _ => false,
        }
    }
}

/// 関数の本体 `body` に `yield` の文があるか（入れ子の関数の中は数えない）。`fn` の本体の `yield` は誤り
/// （`YieldOutsideGenerator`）なので、`return` の抜け（#35）を重ねて報告しない。
pub(in crate::type_check) fn has_yield(body: &[Stmt]) -> bool {
    body.iter().any(|s| match s {
        Stmt::Yield(..) => true,
        Stmt::If { branches, else_body, .. } => {
            branches.iter().any(|(_, b)| has_yield(b)) || else_body.as_ref().is_some_and(|e| has_yield(e))
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| has_yield(&a.body)),
        Stmt::While { body, .. } | Stmt::For { body, .. } | Stmt::Block(body) => has_yield(body),
        Stmt::Try { body, handlers, finally_body, .. } => {
            has_yield(body) || handlers.iter().any(|h| has_yield(&h.body)) || finally_body.as_ref().is_some_and(|f| has_yield(f))
        }
        _ => false,
    })
}

/// ループの本体 `body` に、このループを抜ける `break` があるか（入れ子のループ・関数の中の `break` は数えない）。
fn breaks_loop(body: &[Stmt]) -> bool {
    body.iter().any(|s| match s {
        Stmt::Break(_) => true,
        Stmt::If { branches, else_body, .. } => {
            branches.iter().any(|(_, b)| breaks_loop(b)) || else_body.as_ref().is_some_and(|e| breaks_loop(e))
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| breaks_loop(&a.body)),
        Stmt::Block(b) => breaks_loop(b),
        Stmt::Try { body, handlers, finally_body, .. } => {
            breaks_loop(body)
                || handlers.iter().any(|h| breaks_loop(&h.body))
                || finally_body.as_ref().is_some_and(|f| breaks_loop(f))
        }
        _ => false,
    })
}

/// `block:` 文の本体 `body` に、その `block` を抜ける `block_return` があるか（入れ子のループ・関数の中は数えない）。
fn has_block_return(body: &[Stmt]) -> bool {
    body.iter().any(|s| match s {
        Stmt::BlockReturn(..) => true,
        Stmt::If { branches, else_body, .. } => {
            branches.iter().any(|(_, b)| has_block_return(b)) || else_body.as_ref().is_some_and(|e| has_block_return(e))
        }
        Stmt::Match { arms, .. } => arms.iter().any(|a| has_block_return(&a.body)),
        Stmt::Try { body, handlers, finally_body, .. } => {
            has_block_return(body)
                || handlers.iter().any(|h| has_block_return(&h.body))
                || finally_body.as_ref().is_some_and(|f| has_block_return(f))
        }
        _ => false,
    })
}
