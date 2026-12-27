// type_check/infer/block_exprs.rs — 制御構文の式（`block` / `if` / `for` / `while` / `match`）の型。

use super::*;
use crate::ast::{ElemKindCell, MatchArm, Stmt};
use crate::type_check::stmt::check::ForHead;

impl TypeChecker {
    /// `block` 式の型。
    pub(super) fn infer_block_expr(&mut self, stmts: &[Stmt], return_type: &Option<String>) -> InferredType {
        let at = self.fallback_span();
        // ⚠ `->T` を **`block_return` の照合先**として積む（タスク 5.2）。
        let ann = self.ann_or_none(return_type);
        self.with_block_expr(ann, |c| {
            c.push_scope();
            c.check_stmts(stmts);
            c.pop_scope();
        });
        // `block_return` に届かずに終わりうるなら、値は `None`（open_bugs.md #32）
        let may_end = self.can_fall_through(stmts);
        self.check_expr_ends_with_value("block", return_type, may_end, at);
        self.ann_or_unresolved(return_type)
    }

    /// `if` 式の型。
    pub(super) fn infer_if_expr(&mut self, branches: &[(Expr, Vec<Stmt>)], else_body: &Option<Vec<Stmt>>, return_type: &Option<String>) -> InferredType {
        let at = self.fallback_span();
        let ann = self.ann_or_none(return_type);
        // 型ガードの絞り込み（後ろの `elif` / `else` の残りの型も）は `if` 文と同じ（open_bugs.md #33）
        self.with_block_expr(ann, |c| {
            c.check_if_chain(branches, else_body);
        });
        // `else` が無いか、`block_return` に届かない分岐があれば、値は `None`（open_bugs.md #32）
        let may_end = match else_body {
            None => true,
            Some(e) => branches.iter().any(|(_, b)| self.can_fall_through(b)) || self.can_fall_through(e),
        };
        self.check_expr_ends_with_value("if", return_type, may_end, at);
        self.ann_or_unresolved(return_type)
    }

    /// `for` 式（内包表記の脱糖先も）の型。見出しは `for` 文と同じ [`TypeChecker::check_for_head`] で検査済み。
    pub(super) fn infer_for_expr(
        &mut self,
        head: ForHead<'_>,
        body: &[Stmt],
        return_type: &Option<String>,
        comprehension: bool,
        elem_kind: &ElemKindCell,
    ) -> InferredType {
        let at = self.fallback_span();
        // ⚠ 積むのは `->list[T]` **そのもの**。要素を取り出すのは `loop_yield`
        //    側で、内側の注釈が `list[T]` でなければ照合しない（タスク 5.2）。
        let ann = self.ann_or_none(return_type);
        // ループの外で絞り込んだ変数を本体で付け替えたら検査し直す（`with_loop_recheck`・open_bugs.md #33）
        let mut yields = Vec::new();
        self.with_loop_recheck(|c| yields = c.with_loop_expr_yielding(ann.clone(), |c| {
            if comprehension {
                c.state.begin_comprehension();
            }
            c.push_scope();
            c.for_var_proof.push(head.proof());
            for (target, ty) in head.targets.iter().zip(head.types.iter().cloned()) {
                // 規則 1: 外側に同名があれば再束縛（`Stmt::For` と同じ形）。
                if target != "_" && c.already_declared(target) {
                    c.report_error(StaticTypeError {
                        kind: TypeErrorKind::VariableRedeclaration {
                            name: target.clone(),
                        },
                        span: None,
                    });
                }
                // Python のオブジェクトを受けるループ変数は `for mut` と書く（D-11・`Stmt::For` と同じ）
                if !head.mut_targets && target != "_" {
                    c.require_mut_for_python_object(target, "for", &ty);
                }
                // 規則 3: 反復対象の属性を継ぐ（一時値は `let`）。
                c.note_binding(target, &ty);
                c.declare(target.clone(), ty, head.mutable);
                c.state.add_origins(target, head.origins_of(target));
            }
            c.check_stmts(body);
            c.for_var_proof.pop();
            c.pop_scope();
            if comprehension {
                c.state.end_comprehension()
            } else {
                Vec::new()
            }
        }));
        // `loop_yield` の無い `for` 式は、要素が無ければ（`block_return` に届かなければ）値が `None`（open_bugs.md #32）。
        // `loop_yield` を持つ式（内包表記も）の値は積んだリストで、要素が無ければ `[]`
        let may_end = !comprehension && !crate::stmt_walk::body_has_loop_yield(body);
        self.check_expr_ends_with_value("for", return_type, may_end, at);
        // 内包表記の型は要素の式の型から（known_bugs.md の #15・`Expr::ForExpr` の `comprehension`）
        let t = if comprehension && !yields.is_empty() {
            InferredType::ListOf(Box::new(self.join_elem_types(yields)))
        } else {
            self.ann_or_unresolved(return_type)
        };
        // 作る配列の種類（2-4 の ②・`Expr::List` と同じ。蓄積先は `list` なので `list` の型のときだけ）
        if elem_kind.get() == crate::ast::ListElemKind::Val && matches!(t, InferredType::ListOf(_)) {
            elem_kind.set(list_elem_kind(&t));
        }
        t
    }

    /// `while` 式の型。
    pub(super) fn infer_while_expr(&mut self, cond: &Expr, body: &[Stmt], return_type: &Option<String>) -> InferredType {
        let at = self.fallback_span();
        let ann = self.ann_or_none(return_type);
        // 条件は反復ごとに評価するので本体と一緒に検査し直す。条件の型ガードで本体を絞り込む（`while` 文と同じ・open_bugs.md #33）
        self.with_loop_recheck(|c| {
            c.with_loop_expr_yielding(ann.clone(), |c| {
                c.push_scope();
                c.check_while_cond(cond);
                c.check_stmts(body);
                c.pop_scope();
            });
        });
        // `for` 式と同じ（`loop_yield` を持てば積んだリスト・open_bugs.md #32）
        let may_end = Self::while_expr_may_end(cond, body);
        self.check_expr_ends_with_value("while", return_type, may_end, at);
        self.ann_or_unresolved(return_type)
    }

    /// `match` 式の型。
    pub(super) fn infer_match_expr(&mut self, subject: &Expr, arms: &[MatchArm], return_type: &Option<String>) -> InferredType {
        // ⚠ アームの処理は `match` **文**と共有する（タスク 2.9）。以前はここに
        //    独自の走査があり `is Type` の絞り込みを持っていなかったので、
        //    **文では効く絞り込みが式では効かない**という意味論のずれがあった。
        let at = self.fallback_span();
        let ann = self.ann_or_none(return_type);
        self.with_block_expr(ann, |c| {
            c.check_match_arms(subject, arms);
        });
        // 網羅しない（どのアームにも入らないことがある）か、`block_return` に届かないアームがあれば、値は `None`（open_bugs.md #32）
        let may_end = self.match_may_fall_through(subject, arms);
        self.check_expr_ends_with_value("match", return_type, may_end, at);
        self.ann_or_unresolved(return_type)
    }

    /// `->T` 注釈を**照合に使える型**として返す。注釈なし・解決できない注釈は `None`
    /// （＝照合しない）。`Unresolved` を返してしまうと「何でも通る期待型」になる。
    /// ブロック式（`if:` / `match:` / `block:` / `for` / `while`）の `->T` 注釈を解く。
    ///
    /// ⚠⚠ **素の容器型注釈の検査（タスク 8.1・案 A）をここに置いてある。**
    /// ブロック式の `->T` は 5 箇所から作られるが、**全部この 1 本を通る**ので、
    /// ここに置けば `->list` の書き漏らしを一つ残らず捕まえられる。
    /// ⇒ 呼び出し側で個別に検査を足さないこと（足すと二重に鳴る）。
    pub(in crate::type_check) fn ann_or_none(&mut self, return_type: &Option<String>) -> Option<InferredType> {
        if let Some(ann) = return_type.as_deref() {
            self.check_ann_not_bare(ann, "block expression result");
        }
        match return_type.as_deref().and_then(InferredType::from_ann).map(|t| self.resolve_self_type(t)) {
            Some(t) if !matches!(t, InferredType::Unresolved | InferredType::Any) => Some(t),
            _ => None,
        }
    }

    fn ann_or_unresolved(&self, return_type: &Option<String>) -> InferredType {
        return_type
            .as_deref()
            .and_then(InferredType::from_ann)
            .map_or(InferredType::Unresolved, |t| self.resolve_self_type(t))
    }
}
