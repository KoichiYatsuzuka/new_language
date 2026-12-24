// llvm_codegen/for_mut.rs — `for mut x in ..` を、隠した変数で回る `for` と本体の先頭の `mut x = ..` に書き直す（full_compile_plan.md 5-5・D-12）。
//
//   for mut a, _ in ps:          for $a, _ in ps:
//       <本体>             →         mut a = $a
//                                    <本体>
//
// `for mut` の変数は反復ごとの新しい `mut` の変数で、要素を `mut` の宣言と同じく写して束縛する（D-11・known_bugs.md #59）。書き直した形は
// その意味そのものなので、以降のコード生成は `for mut` を知らなくてよい。書き直すのは生成コードへ渡す写しだけで、VM が走らせる構文木は変えない。
//
// 隠した変数の名前は `$` で始める（利用者の名前には使えない字）。`mut` でないループ変数は Python のオブジェクトを受けないが、隠した変数は受ける
// （[`is_hidden`]・`mut a = $a` は Python のオブジェクトをそのまま共有する）。

use crate::ast::{Expr, Stmt};
use crate::token::Span;

/// `name` が [`lower`] の作った隠したループ変数か。
pub(super) fn is_hidden(name: &str) -> bool {
    name.starts_with('$')
}

/// `stmts`（モジュールの最上位の文の写し）の `for mut` を全部書き直す。
pub(super) fn lower(stmts: &mut Vec<Stmt>) {
    crate::ast_rewrite::in_stmts(&mut ForMut, stmts);
}

struct ForMut;

impl crate::ast_rewrite::Rewriter for ForMut {
    fn stmt(&mut self, stmt: &mut Stmt) {
        if let Stmt::For { targets, mut_targets, body, span, .. } = stmt {
            hide_targets(targets, mut_targets, body, span);
        }
    }

    fn expr(&mut self, expr: &mut Expr) {
        if let Expr::ForExpr { targets, mut_targets, iter, body, .. } = expr {
            let span = iter.anchor_span().cloned().unwrap_or_else(Span::unknown);
            hide_targets(targets, mut_targets, body, &span);
        }
    }
}

/// `for` の変数を隠した名前に替え、`mut x = $x` を本体の先頭に足す。
fn hide_targets(targets: &mut [String], mut_targets: &mut bool, body: &mut Vec<Stmt>, span: &Span) {
    if !std::mem::take(mut_targets) {
        return;
    }
    let mut binds = Vec::new();
    for t in targets.iter_mut().filter(|t| *t != "_") {
        let hidden = format!("${t}");
        let value = Expr::Ident {
            name: hidden.clone(),
            node_id: 0,
            konst: Default::default(),
            res: crate::ast::Resolution::Unresolved,
            span: span.clone(),
        };
        binds.push(Stmt::Mut(std::mem::replace(t, hidden), None, value, span.clone()));
    }
    body.splice(0..0, binds);
}
