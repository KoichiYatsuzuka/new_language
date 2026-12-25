// vm/compiler/overwritten.rs — 代入 `x = C(.., x, ..)` / `r.f = C(.., r.f, ..)` の、代入先の今の値を渡す引数を控える（open_bugs.md の
// #6 / #58・2026-12-23）。
//
// 文を終えると、その値を持つのは新しいインスタンスだけになるので、格納は入れ子の値をたどらず・写さずに済む（`ArgOrigins::overwritten`）。控えないと、
// 代入先と共有しているとみなして、つなぐたびに連なり全体を写した（連結リストの構築が節の数の 2 乗の時間）。控える先は `Chunk::overwritten_args`。

use crate::ast::{ArgSource, CallArg, Expr};
use crate::vm::chunk::{FieldPlace, OverwrittenArgs};

use super::kinds::{as_const_lit, may_rebind_locals, static_plain};
use super::Compiler;

mod nested;

impl Compiler {
    /// 生成 `C(args)` の引数を、積む順に（名前つき引数は型検査が決めた順・`compile_ordered_args`。焼き入れた既定値は定数なので `None`）。順が
    /// 決まらない呼び出しは `None`。
    fn pushed_args<'e>(&self, args: &'e [CallArg], node_id: u32) -> Option<Vec<Option<&'e Expr>>> {
        match self.annotations.arg_order(node_id) {
            Some((order, _)) => Some(
                order
                    .iter()
                    .map(|src| match *src {
                        ArgSource::Written(j) => args.get(j as usize).map(|a| a.expr()),
                        ArgSource::Baked(_) => None,
                    })
                    .collect(),
            ),
            None if args.iter().all(|a| matches!(a, CallArg::Positional(_))) => Some(args.iter().map(|a| Some(a.expr())).collect()),
            None => None,
        }
    }

    /// `x = C(.., x, ..)` の、`x` の今の値を渡す引数を控える。
    ///
    /// 控えてよいのは、引数の `x` を読んでから生成が値を格納するまで、積んだ値と変数の値が同じで、ほかの引数の評価と束縛がその値に触れないとき:
    /// - スロットの変数（`local`）: 後ろの引数が局所変数を束縛し直さない（[`may_rebind_locals`]）。ほかの関数からは変数に届かない
    /// - 大域・セル・`static mut`: 呼んだ関数や束縛の `__copy__` からも届くので、ほかの引数はどれも数・文字列で、後ろの引数は名前とリテラルだけ
    ///
    /// 右辺の入れ子の中にある `x` は [`Self::record_nested_overwrite`]。
    pub(super) fn record_overwritten_args(&mut self, name: &str, local: bool, value: &Expr) {
        self.record_nested_overwrite(&(name, Vec::new()), local, value);
        let Expr::Call { args, node_id, .. } = value else { return };
        if *node_id == 0 {
            return; // 未採番の呼び出しは実行時に引けない
        }
        let Some(pushed) = self.pushed_args(args, *node_id) else { return };
        let is_target = |e: &Expr| matches!(e, Expr::Ident { name: n, .. } if n == name);
        if !local && !pushed.iter().flatten().all(|e| is_target(e) || static_plain(&self.annotations, e)) {
            return;
        }
        let keeps_value = |e: &Expr| match e {
            _ if local => !may_rebind_locals(e),
            Expr::Str(_) | Expr::None | Expr::Ident { .. } => true,
            e => as_const_lit(e).is_some(),
        };
        let mut mask = 0u32;
        // 後ろから見て、値を変えうる引数に当たったら、それより前は控えない
        for (i, e) in pushed.iter().enumerate().rev() {
            let Some(e) = e else { continue };
            if is_target(e) {
                if i < 32 {
                    mask |= 1 << i;
                }
            } else if !keeps_value(e) {
                break;
            }
        }
        if mask != 0 {
            self.out.chunk.overwritten_args.insert(*node_id, OverwrittenArgs { mask, reachable: !local, field: None, nested: None });
        }
    }

    /// `r.f = C(.., r.f, ..)`（`r` は変数か、変数からフィールドをたどったもの）の、`r.f` の今の値を渡す引数を控える。
    ///
    /// ⚠ 変数と違って、`r.f` の値を変える書き方は引数の式からは分からない（`Node(self.head, self.pop())`）し、`f` は property かもしれない。そこで、
    ///   生成の直前に、今のフィールドの値と引数が同じ実体かを確かめる（`vm/run/overwritten.rs`）。
    ///
    /// 右辺の入れ子の中にある `r.f` は [`Self::record_nested_overwrite`]。
    pub(super) fn record_overwritten_field(&mut self, target: &Expr, value: &Expr) {
        let Some(place) = field_path(target) else { return };
        self.record_nested_overwrite(&place, false, value);
        let (root, path) = place;
        let Expr::Call { args, node_id, .. } = value else { return };
        if *node_id == 0 {
            return;
        }
        let Some(pushed) = self.pushed_args(args, *node_id) else { return };
        let is_target = |e: &&Expr| is_place(e, &(root, path.clone()));
        let mask = pushed.iter().take(32).enumerate().filter(|(_, e)| e.as_ref().is_some_and(is_target)).fold(0u32, |m, (i, _)| m | 1 << i);
        if mask == 0 {
            return;
        }
        let Some(root) = self.place_root(root) else { return };
        let path = path.into_iter().map(str::to_string).collect();
        self.out.chunk.overwritten_args.insert(*node_id, OverwrittenArgs { mask, reachable: true, field: Some(FieldPlace { root, path }), nested: None });
    }
}

/// 書き換える所: 変数と、そこからたどるフィールドの名前の列（変数そのものなら空）。
type Target<'e> = (&'e str, Vec<&'e str>);

/// 式 `e` が、書き換える所 `target` を読むだけの式か。
fn is_place(e: &Expr, target: &Target) -> bool {
    match e {
        Expr::Ident { name, .. } => target.1.is_empty() && name == target.0,
        e => field_path(e).is_some_and(|p| p == *target),
    }
}

/// `r.a.b` の形の式なら、変数 `r` とフィールドの名前の列（外から）。
fn field_path(e: &Expr) -> Option<Target<'_>> {
    let Expr::Attr { object, attr, .. } = e else { return None };
    match object.as_ref() {
        Expr::Ident { name, .. } => Some((name, vec![attr])),
        inner => {
            let (root, mut path) = field_path(inner)?;
            path.push(attr);
            Some((root, path))
        }
    }
}

#[cfg(test)]
#[path = "overwritten/tests.rs"]
mod tests;
