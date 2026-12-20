// llvm_codegen/self_zero.rs — `self` のハンドルが 0 でありうる `let self` のメソッド（object_memory_plan.md 3-24 の ⅹⅵ）。
//
// `mut` のレシーバを `let self` のメソッドへ渡すと、レシーバは写される。3-24 の ⅱ から、コピーはポインタのまま作る（`CB_COPY_LET_SELF`）が、
// 呼ばれる側の外れたときの経路がハンドルを要るので、コピーをアリーナへ移して（`CB_OBJ_GIVE_HANDLE`）ハンドルを渡し、ループは反復の終わりに
// 巻き戻していた（`CB_COMPACT_MANY`）。ここでは、本体が `self` のハンドルをコールバックの引数にしか使わないメソッド
// （`GenCtx::zero_self_fns`）へ、ハンドル 0 とコピーのブロック（`%_bps`）を渡し、呼んだ後でコピーを放す（アリーナを使わない）。
//
// 呼ばれる側（`_pre` の本体）は、`self` のハンドルを持つレジスタ（`%_h0` と、変数 `self` から読んだ値・`self_h_regs`）が
// コールバックの引数に来たら、0 のときだけブロックからハンドルを作って渡す（`CB_OBJ_TO_HANDLE`・外れたときの経路でだけ通る）。`CB_INST_BLOCK` は
// 0 ならブロックそのもの。本体を出し終えたら、そのレジスタがほかの所（直接の呼び出しの引数・格納・`ret`・`phi` など）に出ていないかを
// 確かめ、出ていれば外して作り直す（`zero_self_evicted`）。
// 候補は、`self` を属性の読み書き（`self.f`・`self.f.g(..)`）にしか使わないメソッド（`pinned::uses_only_members`・`self.m(..)` も
// 除く）。

use std::collections::HashSet;

use crate::ast::Param;
use crate::interpreter::value::owned_addr::HeapKind;

use super::{GenCtx, CB_INST_BLOCK, CB_OBJ_TO_HANDLE};

/// 変換の命令に付けるフラグ（[`GenCtx::self_zero_ok`] が飛ばす行）。
const SZ_TAG: &str = " ; sz";

/// `self` のハンドルが 0 でありうるメソッドの候補か（呼ぶ側と呼ばれる側が同じ集合を見る）: レシーバのブロックを受け取る（`self_block`）、
/// `let self` のメソッドで、本体が `self` を属性の読み書きにしか使わない。
///
/// 例: `fn n_after(let self, mut o: B) -> int: o.n += 1; return self.n` は候補、`return self` を含めば候補でない
pub(super) fn zero_self_candidate(params: &[Param], body: &[crate::ast::Stmt], self_block: bool) -> bool {
    self_block
        && params.first().is_some_and(|p| p.name == "self" && !p.mutable)
        && super::pinned::uses_only_members(body, "self", &|_| false)
}

impl<'a> GenCtx<'a> {
    /// 本体の生成を始める: `name` が [`GenCtx::zero_self_fns`] のメソッドの `_pre` なら、`self` のハンドルが 0 でありうるとして生成する。
    pub(super) fn begin_self_zero(&mut self, name: &str, self_block: bool) {
        self.self_h_regs.clear();
        self.self_zero = self_block && self.zero_self_fns.contains(name);
        if self.self_zero {
            self.self_h_regs.insert("%_h0".to_string());
        }
    }

    /// 生成を終える（ほかの変種の生成へ持ち越さない）。
    pub(super) fn end_self_zero(&mut self) {
        self.self_zero = false;
        self.self_h_regs.clear();
    }

    /// 変数の場所 `ptr` から読んだレジスタ `r` が `self` のハンドルなら覚える（`load_var`）。
    pub(super) fn note_self_h_load(&mut self, ptr: &str, r: &str) {
        if self.self_zero && ptr == "%_al_self" {
            self.self_h_regs.insert(r.to_string());
        }
    }

    /// `self` のハンドルが 0 でありうる本体で、引数に `self` のハンドルを含むコールバックを呼ぶ（[`GenCtx::call_cb`] の入口）。
    /// 含まなければ `None`（呼ぶ側が今までどおり呼ぶ）。
    pub(super) fn call_cb_self_zero(&mut self, field: usize, args: &[String]) -> Option<String> {
        if !self.self_zero || self.terminated {
            return None;
        }
        let selfs: Vec<bool> =
            args.iter().map(|a| a.strip_prefix("i64 ").is_some_and(|r| self.self_h_regs.contains(r))).collect();
        if !selfs.iter().any(|s| *s) {
            return None;
        }
        // レシーバのブロック: 0 なら渡されたブロックそのもの（コピーのクラスは呼ぶ側が確かめた）
        if field == CB_INST_BLOCK && selfs[0] {
            let h = args[0]["i64 ".len()..].to_string();
            let (b_zero, b_call, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
            let z = self.fresh_reg();
            self.ec(&format!("{z} = icmp eq i64 {h}, 0{SZ_TAG}"));
            self.br_cond(&z, &b_zero, &b_call);
            self.start_block(&b_zero);
            self.br(&b_join);
            self.start_block(&b_call);
            // 0 でない経路は同じハンドル（フラグを付けたコピーのレジスタで渡す・ほかの引数は下の経路が変える）
            let hc = self.fresh_reg();
            self.ec(&format!("{hc} = add i64 {h}, 0{SZ_TAG}"));
            let rest: Vec<String> = std::iter::once(format!("i64 {hc}")).chain(args[1..].iter().cloned()).collect();
            let r = self.call_cb(field, &rest);
            let call_end = self.cur_blk.clone();
            self.br(&b_join);
            self.start_block(&b_join);
            let p = self.fresh_reg();
            self.ec(&format!("{p} = phi ptr [ %_bps, %{b_zero} ], [ {r}, %{call_end} ]"));
            return Some(p);
        }
        let mut out = Vec::with_capacity(args.len());
        for (a, s) in args.iter().zip(selfs) {
            if !s {
                out.push(a.clone());
                continue;
            }
            let h = a["i64 ".len()..].to_string();
            let (b_conv, b_join) = (self.fresh_blk(), self.fresh_blk());
            let from = self.cur_blk.clone();
            let z = self.fresh_reg();
            self.ec(&format!("{z} = icmp eq i64 {h}, 0{SZ_TAG}"));
            self.br_cond(&z, &b_conv, &b_join);
            self.start_block(&b_conv);
            let c = self.call_cb(CB_OBJ_TO_HANDLE, &["ptr %_bps".to_string(), format!("i32 {}", HeapKind::Instance.code())]);
            let conv_end = self.cur_blk.clone();
            self.br(&b_join);
            self.start_block(&b_join);
            let r = self.fresh_reg();
            self.ec(&format!("{r} = phi i64 [ {h}, %{from} ], [ {c}, %{conv_end} ]{SZ_TAG}"));
            out.push(format!("i64 {r}"));
        }
        Some(self.call_cb(field, &out))
    }

    /// `self` のハンドルが 0 でありうる本体を出し終えた後で、`self` のハンドルのレジスタが変換（フラグ `; sz`）と定義のほかに出ていないか。
    /// 変数 `self` の場所も、入口の格納とハンドルの読み（[`Self::note_self_h_load`]）のほかに出ていないこと。
    pub(super) fn self_zero_ok(&self) -> bool {
        self_h_lines_ok(self.alloca_buf.lines().chain(self.code_buf.lines()), &self.self_h_regs)
    }
}

/// [`GenCtx::self_zero_ok`] の本体: 行の配列 `lines` で、`self` のハンドルのレジスタ `regs` と変数 `self` の場所が、変換の行（フラグ
/// `; sz`）・変数の場所の確保・入口の格納・`regs` のレジスタへの読みのほかに出ていないか。
///
/// 例: `self_h_lines_ok(["%_r1 = load i64, ptr %_al_self", "ret i64 %_r1"].into_iter(), &regs)` は `false`（`ret` に出た）
fn self_h_lines_ok<'l>(mut lines: impl Iterator<Item = &'l str>, regs: &HashSet<String>) -> bool {
    lines.all(|line| {
        if line.ends_with(SZ_TAG) {
            return true;
        }
        let toks: Vec<&str> = line.split(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '%' | '_' | '.'))).collect();
        let has_reg = toks.iter().any(|t| regs.contains(*t));
        let has_var = toks.contains(&"%_al_self");
        if !has_reg && !has_var {
            return true;
        }
        let l = line.trim();
        l == "%_al_self = alloca i64, align 8"
            || l == "store i64 %_h0, ptr %_al_self"
            || l.strip_suffix(" = load i64, ptr %_al_self").is_some_and(|r| regs.contains(r))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn regs(rs: &[&str]) -> HashSet<String> {
        rs.iter().map(|r| r.to_string()).collect()
    }

    /// 変換の行・読み・入口の格納だけなら通し、ほかの所（`ret`・直接の呼び出し・格納・フラグの無いコールバック）に出れば外す。
    /// 名前の一部が同じレジスタ（`%_r10` と `%_r1`）は別物として見る。
    #[test]
    fn self_handle_uses_outside_conversions_evict() {
        let rs = regs(&["%_h0", "%_r1"]);
        let ok = [
            "  %_al_self = alloca i64, align 8",
            "  store i64 %_h0, ptr %_al_self",
            "  %_r1 = load i64, ptr %_al_self",
            "  %_r2 = icmp eq i64 %_r1, 0 ; sz",
            "  %_r4 = phi i64 [ %_r1, %_bb0 ], [ %_r3, %_bb1 ] ; sz",
            "  %_r5 = call i64 (i64) %_f(i64 %_r4)",
            "  %_r10 = add i64 %_r11, 1",
        ];
        assert!(self_h_lines_ok(ok.iter().copied(), &rs));
        for bad in [
            "  ret i64 %_r1",
            "  %_r6 = call i64 @T__m_pre(i64 %_r1, ptr null)",
            "  store i64 %_h0, ptr %_args",
            "  %_r7 = call i64 (i64) %_f(i64 %_r1)",
            // 覚えていないレジスタへの読み
            "  %_r8 = load i64, ptr %_al_self",
        ] {
            let lines = ok.iter().copied().chain(std::iter::once(bad));
            assert!(!self_h_lines_ok(lines, &rs), "{bad}");
        }
    }

    /// 候補は `let self` のメソッドで、`self` を属性の読み書きにしか使わないもの（レシーバのブロックを受け取ること）。
    #[test]
    fn candidates_use_self_only_through_attributes() {
        let parse = |src: &str| {
            let tokens = crate::lexer::Lexer::new(src, "").tokenize();
            crate::parser::Parser::new(tokens, None).parse_program().expect("parse error")
        };
        let stmts = parse(
            "class T:\n    mut n: int\n    fn a(let self) -> int:\n        return self.n\n    fn b(let self) -> T:\n        return self\n    fn c(mut self) -> int:\n        return self.n\n    fn d(let self) -> int:\n        return self.e()\n    fn e(let self) -> int:\n        return 1\n",
        );
        let crate::ast::Stmt::ClassDef { body, .. } = &stmts[0] else { panic!("a class") };
        let got: Vec<(String, bool)> = body
            .iter()
            .filter_map(|s| match s {
                crate::ast::Stmt::FnDef { name, params, body, .. } => Some((name.clone(), zero_self_candidate(params, body, true))),
                _ => None,
            })
            .collect();
        let want: Vec<(String, bool)> =
            [("a", true), ("b", false), ("c", false), ("d", false), ("e", true), ("__init__", false)].iter().map(|(n, b)| (n.to_string(), *b)).collect();
        assert_eq!(got, want);
        let crate::ast::Stmt::FnDef { params, body, .. } = body.iter().find(|s| matches!(s, crate::ast::Stmt::FnDef { .. })).unwrap()
        else {
            unreachable!()
        };
        assert!(!zero_self_candidate(params, body, false), "without the receiver block");
    }
}
