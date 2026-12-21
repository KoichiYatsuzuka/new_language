// llvm_codegen/str_returns.rs — `str` を返す関数が呼ぶ側の領域へ書く（object_memory_plan.md 3-13 の ⅲ）。
//
// 戻り値の注釈が `str` の自由関数で、どの `return` の値も領域へ書くのにハンドルを作らない形（リテラル・連結・数の `str(..)`・ポインタで持つ
// `str` のローカル・同じ形の関数の呼び出し）のものは、本体を `@f_str(.., ptr %_rs)` として出す:
// - `return e` は `e` を呼ぶ側の領域 `%_rs` へ書き（`str_locals.rs` の `emit_str_into`・前の値は手放す）、フラグ [`STR_WRITTEN`] を返す
// - エラーで抜ける経路は今までどおりハンドル（`TL_EXCEPTION`）を返し、領域は書かない（前の値のまま）
// - `@f_impl`（インタープリター・フラグの無い呼び出し）と `@f_pre`（ポインタで受け取る仮引数を持つとき）は、一時領域へ書かせてから
//   `str_slot_give` でアリーナへ移したハンドルを返す包み（[`str_settle_wrapper`]）
// 呼ぶ側（[`GenCtx::emit_str_call_into`]）: ポインタで持つ `str` のローカルの束縛・束縛し直しの値がこの関数の呼び出しそのものなら、`@f_str` に
// ローカルの領域のポインタを渡す（アリーナに積まない）。`return g(..)` も同じで、呼ぶ側の領域をそのまま渡す。
//
// 条件: 最後の文が値を返す `return` か `raise`（関数の終わりまで来ると `None` を返し、領域へ書けない）・値の無い `return` が無い・`try` が
// 無い（値を書いた後で `finally` がエラーを出すと、領域が書き換わったのに束縛は起きていないことになる）。メソッド・`gen` は外す。
// どの関数が当てはまるかは、候補から始めて、呼ぶ先が当てはまらない `return g(..)` を持つ関数を外していく（最大の不動点・再帰も残る）。
// 領域で持つローカルの候補（`k = word(i)` の `k`）も当てはまる関数の集まりに頼るので、呼ぶ側（`mod.rs`）は注釈が `str` の全部を
// 当てはまるとして始め、[`GenCtx::str_ret_fixpoint`] の結果との共通部分が変わらなくなるまで繰り返す。

use std::collections::{HashMap, HashSet};

use crate::ast::{CallArg, Expr, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;

use super::*;

/// `@f_str` が領域へ書いたことを表す戻り値（ハンドルとしては使わない負の数・`TL_EXCEPTION` は -2）。
pub(super) const STR_WRITTEN: i64 = -7;

/// 本体の `return` を集めた結果（同じフレームだけ）。値のある `return` は見つけた所で分ける（[`GenCtx::str_ret_fixpoint`] の `classify`）。
///
/// - `ok`: どの値も領域へ書ける形か
/// - `calls`: `return g(..)` の呼ぶ名前
/// - `rets` / `bare` / `has_try`: 値のある `return` の数・値の無い `return` があるか・`try` があるか
#[derive(Default)]
struct SRet {
    ok: bool,
    calls: Vec<String>,
    rets: usize,
    bare: bool,
    has_try: bool,
}

/// `return` の値の分け方: `None` は領域へ書けない形、`Some(None)` は書ける形、`Some(Some(g))` は `g(..)` の呼び出し。
type Classify<'c> = &'c dyn Fn(&Expr) -> Option<Option<String>>;

fn sret_stmts(body: &[Stmt], s: &mut SRet, f: Classify<'_>) {
    for st in body {
        sret_stmt(st, s, f);
    }
}

fn sret_stmt(stmt: &Stmt, s: &mut SRet, f: Classify<'_>) {
    match stmt {
        Stmt::Return(Some(e), _) => {
            s.rets += 1;
            match f(e) {
                None => s.ok = false,
                Some(None) => {}
                Some(Some(g)) => s.calls.push(g),
            }
        }
        Stmt::Return(None, _) => s.bare = true,
        Stmt::Try { .. } => s.has_try = true,
        _ => {}
    }
    crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
        StmtPart::Expr(e) | StmtPart::MatchPattern(e) => sret_expr(e, s, f),
        StmtPart::Control(b) => sret_stmts(b, s, f),
        StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
        // 別のフレーム
        StmtPart::FnBody { .. }
        | StmtPart::GenBody(_)
        | StmtPart::AsyncBody(_)
        | StmtPart::TypeBody(_)
        | StmtPart::ProtocolBody(_)
        | StmtPart::ModuleBody(_) => {}
    });
}

fn sret_expr(expr: &Expr, s: &mut SRet, f: Classify<'_>) {
    crate::expr_walk::each_subpart(expr, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => sret_expr(e, s, f),
        SubPart::Body(b) => sret_stmts(b, s, f),
        SubPart::ForTarget(_) => {}
    });
}

/// `@{name}_{wrap}({sig})` の包み: 一時領域へ `@{name}_str` に書かせ、書いたらアリーナへ移したハンドル、ほかはその戻り値を返す。
pub(super) fn str_settle_wrapper(name: &str, wrap: &str, sig: &str) -> String {
    let args = if sig.is_empty() { "ptr %_rs".to_string() } else { format!("{sig}, ptr %_rs") };
    format!(
        "\ndefine internal {{ i64, i64 }} @{name}_{wrap}({sig}) {{\nentry:\n\
         \x20 %_rs = alloca ptr, align 8\n\
         \x20 store ptr null, ptr %_rs\n\
         \x20 %_os2 = call {{ i64, i64 }} @{name}_str({args})\n\
         \x20 %_os = extractvalue {{ i64, i64 }} %_os2, 0\n\
         \x20 %_o = extractvalue {{ i64, i64 }} %_os2, 1\n\
         \x20 %_w = icmp eq i64 %_o, {STR_WRITTEN}\n\
         \x20 br i1 %_w, label %give, label %done\n\
         \ngive:\n\
         \x20 %_cb = load ptr, ptr @CB\n\
         \x20 %_fp = getelementptr inbounds %ArCallbacks, ptr %_cb, i32 0, i32 {CB_STR_SLOT_GIVE}\n\
         \x20 %_f = load ptr, ptr %_fp\n\
         \x20 %_g = call i64 (ptr) %_f(ptr %_rs)\n\
         \x20 br label %done\n\
         \ndone:\n\
         \x20 %_r = phi i64 [ %_o, %entry ], [ %_g, %give ]\n\
         {}}}\n",
        super::status_ret::status_ret_lines("%_os", "i64", "%_r")
    )
}

impl GenCtx<'_> {
    /// `str` を呼ぶ側の場所へ書く自由関数の集まり（このファイルの先頭の条件・最大の不動点）。`fns` は (シンボル, 仮引数, 本体, 戻り値の注釈)。
    pub(super) fn str_ret_fixpoint(&self, fns: &[(String, &[crate::ast::Param], &[Stmt], Option<&str>)]) -> HashSet<String> {
        // 候補ごとの `return g(..)` の呼ぶ名前
        let mut cands: HashMap<String, Vec<String>> = HashMap::new();
        for (sym, params, body, ret) in fns {
            if ret.map(str::trim) != Some("str") {
                continue;
            }
            if !matches!(body.last(), Some(Stmt::Return(Some(_), _) | Stmt::Raise { .. })) {
                continue;
            }
            let locals = self.str_local_candidates(params, body, None);
            let declared = super::owned_locals::declared_names(params, body);
            let classify = |e: &Expr| -> Option<Option<String>> {
                match e {
                    e if ident_name(e).is_some() => locals.contains(ident_name(e).unwrap_or_default()).then_some(None),
                    Expr::Call { func, args, .. } if ident_name(func).is_some() && self.text_call_arg(e).is_none() => {
                        let callee = ident_name(func).unwrap_or_default();
                        if declared.contains(callee) || !args.iter().all(|a| matches!(a, CallArg::Positional(_))) {
                            return None;
                        }
                        Some(Some(callee.to_string()))
                    }
                    // 本体で宣言した名前（入れ子の `fn str(..)` など）を呼ぶ形は組み込みの `str(..)` ではない
                    Expr::Call { func, .. } if ident_name(func).is_some_and(|n| declared.contains(n)) => None,
                    e => self.str_slot_friendly(e).then_some(None),
                }
            };
            let mut s = SRet { ok: true, ..SRet::default() };
            sret_stmts(body, &mut s, &classify);
            if s.bare || s.has_try || s.rets == 0 {
                continue;
            }
            let (ok, calls) = (s.ok, s.calls);
            if ok {
                cands.insert(sym.clone(), calls);
            }
        }
        loop {
            let drop: Vec<String> =
                cands.iter().filter(|(_, calls)| calls.iter().any(|c| !cands.contains_key(c))).map(|(n, _)| n.clone()).collect();
            if drop.is_empty() {
                break;
            }
            for n in drop {
                cands.remove(&n);
            }
        }
        cands.into_keys().collect()
    }

    /// `e` が `str` を呼ぶ側の領域へ書く関数の、直接呼べる呼び出し（位置引数だけ・ローカルの名前でない）なら、呼ぶシンボル（仮引数を
    /// 具体化した変種があればそれ・3-4 の ⅴ）。
    pub(super) fn str_ret_call(&self, e: &Expr) -> Option<String> {
        let Expr::Call { func, args, .. } = e else { return None };
        let name = ident_name(func)?;
        if self.locals.contains_key(name)
            || self.lifted_call(func).is_some()
            || !args.iter().all(|a| matches!(a, CallArg::Positional(_)))
            || !self.direct_callee(name, args.len(), false)
        {
            return None;
        }
        let sym = self.spec_callee(func).unwrap_or_else(|| name.to_string());
        self.str_ret_fns.contains(&sym).then_some(sym)
    }

    /// 領域 `slot` へ `e`（[`Self::str_ret_call`] の呼び出し）の結果を書かせる: `@f_str` に領域を渡す。書かなかった（エラーで抜けた）なら
    /// 戻り値のハンドルを従来の経路で領域へ書く（エラーが積まれていれば何もしない）。当てはまらなければ何も出さずに `false`。
    pub(super) fn emit_str_call_into(&mut self, slot: &str, e: &Expr) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated {
            return false;
        }
        let Some(name) = self.str_ret_call(e) else { return false };
        let Expr::Call { args, .. } = e else { return false };
        self.str_call_slot = Some((name.clone(), slot.to_string()));
        let (r, _) = self.gen_module_fn_call(&name, args);
        if self.str_call_slot.take().is_some() || self.terminated {
            // 呼び出しが `@f_str` を使わなかった（ハンドルが返った）: 従来の経路で領域へ書く
            if !self.terminated {
                self.emit_handle_into_slot(slot, &r);
            }
            return true;
        }
        let w = self.fresh_reg();
        self.ec(&format!("{w} = icmp eq i64 {r}, {STR_WRITTEN}"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&w, &b_done, &b_slow);
        self.start_block(&b_slow);
        self.emit_handle_into_slot(slot, &r);
        self.br(&b_done);
        self.start_block(&b_done);
        true
    }

    /// ハンドル `h` の文字列を領域へ書く（`str_concat_into_h` に部分 1 つ・文字列でなければ `TypeError`・エラーが積まれていれば何もしない）。
    pub(super) fn emit_handle_into_slot(&mut self, slot: &str, h: &str) {
        let arr = format!("%_text{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{arr} = alloca [1 x {{ i64, i64, i64 }}], align 8"));
        for (j, field) in ["i64 0".to_string(), format!("i64 {h}"), "i64 0".to_string()].iter().enumerate() {
            let ep = self.fresh_reg();
            self.ec(&format!("{ep} = getelementptr inbounds [1 x {{ i64, i64, i64 }}], ptr {arr}, i32 0, i32 0, i32 {j}"));
            self.ec(&format!("store {field}, ptr {ep}"));
        }
        self.call_cb(CB_STR_CONCAT_INTO_H, &[format!("ptr {slot}"), format!("ptr {arr}"), "i32 1".to_string()]);
    }

    /// `@f_str` の本体の `return e`: `e` を呼ぶ側の領域 `%_rs` へ書き、囲む `finally` を走らせてフラグを返す。
    pub(super) fn gen_str_return(&mut self, e: &Expr) {
        self.emit_str_into("%_rs", None, e);
        self.emit_finallys(0, 0, 0);
        self.ret_handle(&STR_WRITTEN.to_string());
    }
}
