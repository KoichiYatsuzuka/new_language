// type_check/refine/reach/asked.rs — 前提条件に書いた呼び出しの、呼び先の名前。
//
// 結果に記号を付ける（`refine/asked.rs`）のは、この名前の呼び出しだけ。ほかのプログラムでは、何も変わらない。

use std::collections::HashSet;

use super::callee_expr;
use super::super::calls::operator_name;
use super::super::flow::Names;
use crate::ast::{BinOp, Expr, UnaryOp};
use crate::expr_walk::{self, SubPart};

#[derive(Default)]
pub(in crate::type_check::refine) struct Asked {
    pub(in crate::type_check::refine) names: Names,
    /// モジュールと、そこに書いた条件の呼び先
    pub(super) of_module: HashSet<(String, String)>,
    /// `in` を使うか
    pub(in crate::type_check::refine) contains: bool,
    /// 型テスト `is` を使うか
    pub(in crate::type_check::refine) tests: bool,
}

impl Asked {
    pub(super) fn add(&mut self, module: &str, cond: &Expr) {
        match cond {
            Expr::Call { func, .. } => {
                match callee_expr(func) {
                    Expr::Ident { name: n, .. } | Expr::Attr { attr: n, .. } | Expr::TraitAccess { attr: n, .. } => self.name(module, n),
                    Expr::TemplateInstantiate { base, .. } => {
                        if let Expr::Ident { name: n, .. } | Expr::Attr { attr: n, .. } = base.as_ref() {
                            self.name(module, n);
                        }
                    }
                    _ => {}
                }
                self.name(module, "__call__");
            }
            Expr::BinOp { op: BinOp::In | BinOp::NotIn, .. } => {
                self.contains = true;
                self.name(module, "__contains__");
            }
            Expr::BinOp { op, .. } => {
                if let Some(n) = operator_name(op) {
                    self.name(module, n);
                }
                // `__ne__` が無ければ `not __eq__`
                if *op == BinOp::NotEq {
                    self.name(module, "__eq__");
                }
            }
            Expr::UnaryOp { op: UnaryOp::Neg, .. } => self.name(module, "__neg__"),
            Expr::UnaryOp { op: UnaryOp::BitNot, .. } => self.name(module, "__invert__"),
            Expr::Subscript { .. } => self.name(module, "__getitem__"),
            Expr::IsType { .. } => self.tests = true,
            _ => {}
        }
        expr_walk::each_subpart(cond, &mut |p| {
            if let SubPart::Plain(e) | SubPart::Control(e) = p {
                self.add(module, e);
            }
        });
    }

    fn name(&mut self, module: &str, n: &str) {
        self.names.insert(n.to_string());
        self.of_module.insert((module.to_string(), n.to_string()));
    }
}
