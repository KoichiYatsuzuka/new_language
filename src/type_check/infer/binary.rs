// type_check/infer/binary.rs — 二項演算の結果の型と、オペランドの種別。

use super::*;
use crate::ast::BinOp;

impl TypeChecker {
    /// 二項演算 `left op right` の型を推論し、結果の型とオペランドの種別を焼く。
    pub(super) fn infer_binop(&mut self, op: &BinOp, left: &Expr, right: &Expr, span: &Span, node_id: u32) -> InferredType {
        let lt = self.infer(left);
        let rt = match self.added_guard(op, left, node_id) {
            Some((name, ty)) => {
                self.push_scope();
                self.declare_narrowed(name, ty);
                let rt = self.infer(right);
                self.pop_scope();
                rt
            }
            None => self.infer(right),
        };
        // `uint` の被演算子は `int` にしてから使う（open_bugs.md #1）
        let lt = self.uint_operand(op, left, lt);
        let rt = self.uint_operand(op, right, rt);
        let (lt, rt) = self.dunder_operands(op, (Some(left), lt), (Some(right), rt));
        self.check_binop(op, &lt, &rt, span.clone());
        // 違う型に見えるときは、クラスの名前を修飾名にそろえてから比べる（known_bugs.md #61）
        // Python の値の演算は CPython が行い、結果を型スタブの宣言と照らさないので、宣言の戻り値の型を信じない（組み込みの表だけ）
        let python = self.is_python_value(&lt) || self.is_python_value(&rt);
        let result = match (python, lt == rt) {
            (false, true) => self.binop_result_type(op, &lt, &rt),
            (false, false) => self.binop_result_type(op, &self.canon_type(&lt), &self.canon_type(&rt)),
            (true, true) => crate::type_check::binop_types::infer_binop_result(op, &lt, &rt),
            (true, false) => crate::type_check::binop_types::infer_binop_result(op, &self.canon_type(&lt), &self.canon_type(&rt)),
        };
        let result = crate::type_check::binop_types::int_pow_result(op, &lt, &rt, Some(right), result);
        // ── AST 型解決層（#16）── 二項演算の**結果型**を焼く。
        self.annotations.set_resolved(node_id, result.clone());
        // 両オペランドが同一プリミティブ（int/int・float/float）なら**オペランド種別**も焼く
        // （plan A: VM が型特化 op でタグ検査・op ディスパッチを省く判断に使う）。
        // 判断は `BinOperandKind::of` に集約（`CompoundAssign` と共有）。
        let kind = crate::type_check::annotations::BinOperandKind::of(&lt, &rt);
        match kind {
            Some(k) => self.annotations.set_binop_kind(node_id, k),
            // 特化できなかった理由を数える（#16 段階 D の診断）。
            None => {
                let lu = matches!(lt, InferredType::Unresolved);
                let ru = matches!(rt, InferredType::Unresolved);
                self.annotations.note_binop_miss(lu, ru);
                // `Unresolved` を生んだ式の種類を記録する（どこを直すと効くかの特定用）。
                if lu {
                    self.annotations.note_unresolved_source(expr_kind_name(left));
                }
                if ru {
                    self.annotations.note_unresolved_source(expr_kind_name(right));
                }
            }
        }
        result
    }
}

/// 式の種類名（#16 段階 D の診断用）。`Unresolved` を生んだ式の分布を取るために使う。
fn expr_kind_name(e: &Expr) -> &'static str {
    match e {
        Expr::Ident { .. } => "Ident",
        Expr::LocalVar(_) => "LocalVar",
        Expr::Call { .. } => "Call",
        Expr::Attr { .. } => "Attr",
        Expr::TraitAccess { .. } => "TraitAccess",
        Expr::Subscript { .. } => "Subscript",
        Expr::BinOp { .. } => "BinOp",
        Expr::UnaryOp { .. } => "UnaryOp",
        Expr::Cast { .. } => "Cast",
        Expr::MustBe { .. } => "MustBe",
        Expr::TemplateInstantiate { .. } => "TemplateInstantiate",
        Expr::Block { .. } => "BlockExpr",
        Expr::IfExpr { .. } => "IfExpr",
        Expr::MatchExpr { .. } => "MatchExpr",
        Expr::ForExpr { .. } => "ForExpr",
        Expr::WhileExpr { .. } => "WhileExpr",
        Expr::Slice { .. } => "Slice",
        _ => "other",
    }
}
