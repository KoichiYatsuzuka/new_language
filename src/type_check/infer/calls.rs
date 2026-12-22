// type_check/infer/calls.rs — 呼び出しの式: 結果の型と、引数・レシーバの受け渡しのフラグ。

use super::*;
use crate::ast::CallArg;

impl TypeChecker {
    /// 呼び出しの式の型を推論し、複製を省くためのフラグと結果の型を焼く。
    pub(super) fn infer_call_expr(&mut self, func: &Expr, args: &[CallArg], node_id: u32) -> InferredType {
        let result = self.infer_call(func, args, node_id);
        // レシーバ・引数が不変と証明できた経路なら記録する（3-1。`let self` / `let` 仮引数で受けるときに複製しない）
        if let Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } = func {
            self.note_immutable_path(object);
        }
        for a in args {
            if matches!(a, CallArg::Positional(_) | CallArg::Keyword { .. }) {
                self.note_immutable_path(a.expr());
            }
        }
        // レシーバ・ほかの引数と重ならない位置引数のフラグ（4-6）。全部が位置引数の呼び出しだけ
        if !args.is_empty()
            && args.len() < 30
            && args.iter().all(|a| matches!(a, CallArg::Positional(_)))
        {
            let receiver = match func {
                Expr::Attr { object, .. } => Some(object.as_ref()),
                _ => None,
            };
            let mut mask = 0u32;
            for (i, a) in args.iter().enumerate() {
                let others: Vec<&Expr> = receiver
                    .into_iter()
                    .chain(args.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, x)| x.expr()))
                    .collect();
                let mut immutable = |e: &Expr| self.path_is_mutable(e) == Some(false);
                if crate::type_check::annotations::arg_is_disjoint(a.expr(), &others, &mut immutable) {
                    mask |= 1 << i;
                }
            }
            self.annotations.set_disjoint_args(node_id, mask);
        }
        // ── AST 型解決層（#16）── 呼び出しの**結果型**を焼く（CallInfo は infer_call_inner が充填）。
        self.annotations.set_resolved(node_id, result.clone());
        result
    }
}
