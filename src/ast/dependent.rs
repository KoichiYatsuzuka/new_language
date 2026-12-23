// ast/dependent.rs — 制限付き依存型の構文木（dependent_types_plan.md の D-4・D-5・D-11）。
//
// 型検査の前に消える（`type_check::refine::lower`）。関数の前提条件だけは、型検査がその型を調べるので残る（実行はしない）。

use super::Expr;
use crate::token::Span;

/// 関数・クラス・trait の宣言に書いた依存型の部分。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
pub struct DepSig {
    /// 値テンプレートの宣言 `<|N: int, unit: str|>`
    pub values: Vec<ValueParam>,
    /// 前提条件 `{0 <= i and i < N}`（関数だけ）
    pub cond: Option<Expr>,
    /// 基底に書いた値テンプレート（クラスだけ・`class V(Vector<|3|>)` の `3`）。1 つでもあれば、`bases` と同じ並び・同じ長さ
    pub bases: Vec<Vec<Expr>>,
}

impl DepSig {
    /// 何も書いていなければ `None`（構文木の `dep` に入れる形）。
    pub fn boxed(self) -> Option<Box<DepSig>> {
        let written = !self.values.is_empty() || self.cond.is_some() || !self.bases.is_empty();
        written.then(|| Box::new(self))
    }
}

/// 値テンプレートの宣言 1 つ。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct ValueParam {
    pub name: String,
    /// 型注釈（どの型でもよい）
    pub ty: String,
    pub span: Span,
}

/// 依存型の式。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum DepExpr {
    /// 呼び先に付けた値テンプレート `dot<|3|>` / `Mat<|2, 3|>`（必ず [`Expr::Call`] の `func` に入る）
    ValueArgs { base: Expr, values: Vec<Expr> },
    /// `x assume Sorted`
    Assume { value: Expr, tag: String, span: Span },
}
