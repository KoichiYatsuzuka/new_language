// llvm_codegen/text_runs.rs — `let list[str]` の仮引数を回るループの並びを、関数の入口で 1 回だけ作る（object_memory_plan.md 3-24 の ⅹⅶ）。
//
// `for x in xs`（`xs` は `list[str]`）は、入るたびに要素の文字列のボックスのポインタを並べ（`CB_ITER_BEGIN_NUM` の種類 `ITER_KIND_STR`）、
// 抜けるときに捨てる（`CB_ITER_DROP`）。別のループの中で回ると、外の反復ごとに 2 回のコールバックになる。`let` の仮引数は関数の中で
// 変わらない（呼ぶ側は `mut` の値を写して渡すか、呼ばれる側が読むだけのときだけ写さずに渡す・`let` の値は誰も書けない）ので、
// 入ったときの要素を回る意味は、入口で作った並びを回っても同じ。そこで、本体が別のループの中で `for x in xs` と回る `let list[str]`
// の仮引数は、入口で並びを作ってイテレータの表のいちばん下（`iter_scopes[0]`）に置き、ループは番号の領域だけを新しく作って
// 回る（抜けても捨てない）。並びは関数のどの出口でも捨てる（`return` は `emit_finallys(0, ..)`・エラーの出口は `iter_scopes[0]` から・
// 最後に落ちる経路は [`GenCtx::end_hoisted_text_runs`]）。
// ⚠ 表は積み上げ（捨てるときはその位置まで縮める）ので、並びは関数のほかのどのイテレータよりも前（入口）に作る。

use crate::ast::{Param, Stmt};
use crate::stmt_walk::StmtPart;

use super::{ident_name, GenCtx};

/// 入口で並びを作る仮引数の位置: `let` で注釈が `list[str]` の仮引数のうち、本体が別のループ（`for` / `while`）の中で
/// `for x in <仮引数>`（ループ変数 1 つ）と回り、そのループのどれかが `usable(ループ変数, 本体)` なもの。
///
/// 例: `fn f(let n: int, let xs: list[str]) -> int: for i in range(n): for x in xs: ..` は `[1]`
pub(super) fn hoistable_text_params(params: &[Param], body: &[Stmt], usable: &dyn Fn(&str, &[Stmt]) -> bool) -> Vec<usize> {
    params
        .iter()
        .enumerate()
        .filter(|(_, p)| !p.mutable && p.name != "self" && p.type_ann.as_deref().map(str::trim) == Some("list[str]"))
        .filter(|(_, p)| nested_for_over(body, &p.name, 0, usable))
        .map(|(i, _)| i)
        .collect()
}

/// `stmts`（ループの深さ `depth` の中）に、深さ 1 以上で `usable` な `for x in <name>` があるか。入れ子の関数の本体は見ない。
fn nested_for_over(stmts: &[Stmt], name: &str, depth: usize, usable: &dyn Fn(&str, &[Stmt]) -> bool) -> bool {
    stmts.iter().any(|s| match s {
        Stmt::For { targets, iter, body, .. } => {
            (depth > 0 && targets.len() == 1 && ident_name(iter) == Some(name) && usable(&targets[0], body))
                || nested_for_over(body, name, depth + 1, usable)
        }
        Stmt::While { body, .. } => nested_for_over(body, name, depth + 1, usable),
        _ => {
            let mut found = false;
            crate::stmt_walk::each_subpart(s, &mut |part| {
                if let StmtPart::Control(b) = part {
                    found |= nested_for_over(b, name, depth, usable);
                }
            });
            found
        }
    })
}

impl<'a> GenCtx<'a> {
    /// 関数の入口（仮引数を受け取った後・本体の前）: [`hoistable_text_params`] の仮引数の配列を作り、名前で覚える。
    pub(super) fn begin_hoisted_text_runs(&mut self, params: &[Param], body: &[Stmt]) {
        self.hoisted_texts.clear();
        if self.typed_mode || self.blk_mode || self.terminated {
            return;
        }
        debug_assert!(self.iter_scopes.is_empty(), "the runs are made before any other iterator of the function");
        // 内のループが借りた `str` の領域で回れる（`str_elem_loop_ok` の本体の確かめと同じ）ときだけ。⚠ 回れないループは従来の経路
        // （入るたびに作る）なので、作っても使われない
        let usable = |t: &str, b: &[Stmt]| {
            let mut ok = t != "_";
            self.vscan_stmts(b, t, false, true, &mut ok);
            ok
        };
        let idxs = hoistable_text_params(params, body, &usable);
        for i in idxs {
            let fl = self.emit_text_for_begin(&format!("%_h{i}"), None);
            self.hoisted_texts.insert(params[i].name.clone(), fl);
        }
    }

    /// 本体の最後に落ちる経路: 入口で作った並びを捨てる（ほかの出口は `return` / エラーの出口が捨てる）。
    pub(super) fn end_hoisted_text_runs(&mut self) {
        if !self.hoisted_texts.is_empty() {
            self.drop_iters_from(0);
        }
        self.hoisted_texts.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fn_parts(src: &str) -> (Vec<Param>, Vec<Stmt>) {
        let tokens = crate::lexer::Lexer::new(src, "").tokenize();
        let stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("parse error");
        match stmts.into_iter().next() {
            Some(Stmt::FnDef { params, body, .. }) => (params, body),
            _ => panic!("a function"),
        }
    }

    /// 別のループの中で回る `let list[str]` の仮引数だけ（外のループだけで回る・`mut`・ほかの型・`while` の中も見る）。
    #[test]
    fn only_let_text_lists_iterated_inside_another_loop() {
        let (p, b) = fn_parts(
            "fn f(let n: int, let xs: list[str], let ys: list[str], mut zs: list[str], let ws: list[int], let vs: list[str]) -> int:\n    mut c = 0\n    for y in ys:\n        c += 1\n    for i in range(n):\n        if i > 0:\n            for x in xs:\n                c += len(x)\n        for z in zs:\n            c += 1\n        for w in ws:\n            c += w\n    while c < 0:\n        for v in vs:\n            c += 1\n    return c\n",
        );
        assert_eq!(hoistable_text_params(&p, &b, &|_, _| true), vec![1, 5]);
        // 内のループが使えなければ作らない
        assert_eq!(hoistable_text_params(&p, &b, &|t, _| t == "v"), vec![5]);
    }
}
