// builtin_instances.rs — 組み込み関数の名前を、型検査が決めた具体化の名前に書き直す（open_bugs.md の #201・利用者の決定 2026-12-27）。
//
//   let xs: list[float] = []
//   print(sum(xs))                →   print(sum[float](xs))        # 0.0
//   print(list(map(sum, [xs])))   →   print(list(map(sum[float], [xs])))
//
// 組み込みの `sum` は `fn sum[T](iterable: Iterable[T], start: T = 0) -> T` で、`T` は引数の型から決まる。空の列では要素から型が分からないので、
// 静的に決まった `T` を名前で渡す。型検査の直後に 1 回だけ書き直すので、VM も機械語も同じ名前の組み込みを呼ぶ。
// 引数の型が静的に分からない呼び出し（`let f: function = sum`）は書き直さず、実行時に `list` の要素の配列の種類で決める（`Interpreter::py_sum`）。

use std::collections::HashMap;

use crate::ast::{Expr, Stmt};
use crate::ast_rewrite::{self, Rewriter};

/// `stmts` と、import したモジュールの本体の中の、`instances`（Ident の node_id → 具体化の名前）の名前を書き直す。
pub(crate) fn rename(stmts: &mut [Stmt], instances: &HashMap<u32, &'static str>) {
    if instances.is_empty() {
        return;
    }
    let mut pass = Rename { instances };
    stmts.iter_mut().for_each(|s| ast_rewrite::in_stmt(&mut pass, s));
}

struct Rename<'a> {
    instances: &'a HashMap<u32, &'static str>,
}

impl Rewriter for Rename<'_> {
    fn stmt(&mut self, stmt: &mut Stmt) {
        if let Stmt::Import { body, .. } | Stmt::FromImport { body, .. } = stmt {
            rename(body, self.instances);
        }
    }

    fn expr(&mut self, expr: &mut Expr) {
        if let Expr::Ident { name, node_id, .. } = expr {
            if let Some(instance) = self.instances.get(node_id) {
                *name = instance.to_string();
            }
        }
    }
}
