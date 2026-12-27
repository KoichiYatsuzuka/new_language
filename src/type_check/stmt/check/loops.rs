// stmt/check/loops.rs — ループの文の検査: `while` / `for`。

use super::*;
use crate::type_check::temp_writes::Origin;

/// `for` の見出しを検査した結果（[`TypeChecker::check_for_head`]）。
pub(in crate::type_check) struct ForHead<'a> {
    /// ループ変数の名前。
    pub(in crate::type_check) targets: &'a [String],
    /// ループ変数の型（`targets` と同じ順）。
    pub(in crate::type_check) types: Vec<InferredType>,
    /// `for mut` と書いたか。
    pub(in crate::type_check) mut_targets: bool,
    /// ループ変数が可変か（`for mut` か、可変の反復対象の要素）。
    pub(in crate::type_check) mutable: bool,
    /// ループ変数が「誰からも書き換わらない値」か。
    proven: bool,
    /// 要素を写さずに取り出すイテレータを回すなら、要素を取り出す式（`next(iter)`・`TypeChecker::iterated_origins`）。
    items: Vec<std::rc::Rc<Origin>>,
}

impl ForHead<'_> {
    /// ループ変数ごとの、不変と証明できたか（`TypeChecker::for_var_proof` に積む）。
    pub(in crate::type_check) fn proof(&self) -> std::collections::HashMap<String, bool> {
        self.targets.iter().map(|t| (t.clone(), self.proven)).collect()
    }

    /// ループ変数 `target` の値を作った式（`TypeChecker::iterated_origins`）。組に分けて受けるときも、組のまま（どの要素に当たっても同じ）。
    pub(in crate::type_check) fn origins_of(&self, _target: &str) -> Vec<std::rc::Rc<Origin>> {
        self.items.clone()
    }
}

impl TypeChecker {
    /// `while` 文を検査する。
    pub(super) fn check_while(&mut self, cond: &Expr, body: &[Stmt]) {
        // 条件は反復ごとに評価するので、本体と一緒に検査し直す（`with_loop_recheck`・open_bugs.md #33）。条件の型ガードで本体を絞り込む
        self.with_loop_recheck(|c| {
            c.push_scope();
            c.check_while_cond(cond);
            c.with_jump_frame(JumpFrame::Loop, |c| c.check_stmts(body));
            c.pop_scope();
        });
    }

    /// `for` 文を検査する: 反復できるか・ループ変数の型と可変性。
    pub(super) fn check_for(&mut self, targets: &[String], mut_targets: bool, iter: &Expr, body: &[Stmt]) {
        let head = self.check_for_head(targets, mut_targets, iter);
        // ループの外で絞り込んだ変数を本体で付け替えたら検査し直す（`with_loop_recheck`・open_bugs.md #33）
        self.with_loop_recheck(|c| {
            c.push_scope();
            c.for_var_proof.push(head.proof());
            for (t, ty) in head.targets.iter().zip(head.types.iter().cloned()) {
                // ⚠ Python のオブジェクトを受けるループ変数は `for mut` と書く（D-11）。外の束縛が `mut` でも要る（実行時も
                //   `mut` と書いたかだけで判定する）
                if !head.mut_targets && t != "_" {
                    c.require_mut_for_python_object(t, "for", &ty);
                }
                // ⚠⚠ ループ変数は**ブロック内の新しい束縛**（規則 1・B4）。
                //    外側に同名があれば**再束縛**であり、`let` / `mut` の再宣言と
                //    同じくエラーにする。以前は黙って覆うだけだったので
                //      mut i = -1
                //      for i in range(3): ...
                //      print(i)          # -1（ループの i ではない）
                //    という読み違えやすい形が通っていた（B4 のケース a/d/e/f）。
                // ⚠ 検査は `Stmt::Let` / タプル展開と**同じ形**に揃えてある
                //    （`_` は除外・素の `lookup` なので組み込み名も対象）。
                //    新しいエラー種別を作らないのは、これが新規の規則ではなく
                //    **既存の再宣言規則を for ターゲットにも及ぼしただけ**だから。
                if t != "_" && c.already_declared(t) {
                    c.report_error(StaticTypeError {
                        kind: TypeErrorKind::VariableRedeclaration { name: t.clone() },
                        span: None,
                    });
                }
                c.note_binding(t, &ty);
                c.declare(t.clone(), ty, head.mutable);
                c.state.add_origins(t, head.origins_of(t));
            }
            c.with_jump_frame(JumpFrame::Loop, |c| c.check_stmts(body));
            c.for_var_proof.pop();
            c.pop_scope();
        });
    }

    /// `for` の見出し（`for targets in iter`）を検査し、ループ変数の型と可変性を決める。`for` 文と `for` 式（内包表記の脱糖先も）で共通。
    pub(in crate::type_check) fn check_for_head<'a>(&mut self, targets: &'a [String], mut_targets: bool, iter: &Expr) -> ForHead<'a> {
        let iter_ty = self.infer(iter);
        // ⚠ 反復できない型を弾く（タスク 7.1・検体 `K3`）。`None` かもしれない値は絞り込んでから（open_bugs.md #57）。
        if !self.check_not_optional(iter, &iter_ty, "iteration") {
            self.check_iterable(&iter_ty, None);
        }
        let elem_ty = self.iter_element_type(&iter_ty);
        self.note_python_iteration(iter, &iter_ty, &elem_ty);
        // 分割代入（`for k, v in pairs`）は要素がタプルのときだけ各要素型へ割り当てる。
        // ⚠⚠ 対応が付かないときは `Unresolved`。`Any` に倒すと「明示ダウンキャスト必須」になり、要素型が判らない反復対象で
        //   `str(i) + c` のような普通の式が落ちる（実測）。`Any` にするより、反復対象の型を判るようにする方が筋。
        let types: Vec<InferredType> = match (&elem_ty, targets.len()) {
            (_, 1) => vec![elem_ty.clone()],
            (InferredType::Tuple(ts), n) if ts.len() == n => ts.clone(),
            (_, n) => vec![InferredType::Unresolved; n],
        };
        // ⚠⚠ **ループ変数はコンテナの属性を引き継ぐ**（規則 1・L3）。
        //    以前は無条件に `mutable = true` だったので、
        //      let zs = [[1]]
        //      for it in zs:
        //          it.append(9)      # 通ってしまう
        //    で **`let` の `zs` の要素が変わっていた**（実測）。
        // ⚠⚠ 根が識別子でない反復対象（`range(n)` / リテラル）は**一時値**。
        //    その場で作られて誰とも共有していないが、**だからこそ書き換える意味が無い**
        //    ので `let` 扱いにする（規則 3・B4）。以前は `unwrap_or(true)` だったため
        //      for i in range(3):
        //          i = i * 10      # 通ってしまう（B4 のケース h）
        //    とループ変数そのものを潰せた。
        // `for mut x in ..`（D-11・2-10）は可変の束縛（要素を写す）
        let mutable = mut_targets || self.path_is_mutable(iter).unwrap_or(false);
        // ループ変数が「誰からも書き換わらない値」か（反復対象が証明できた経路・3-1）。`for mut` は写しなので対象外
        let proven = !mut_targets && self.proven_immutable_path(iter);
        let items = if mutable && !mut_targets { self.iterated_origins(iter, &iter_ty) } else { Vec::new() };
        ForHead { targets, types, mut_targets, mutable, proven, items }
    }
}
