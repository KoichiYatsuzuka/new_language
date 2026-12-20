// llvm_codegen/tup_returns.rs — 数の `tuple` を返す関数が、組を作らずに呼ぶ側の領域へ要素を書く（object_memory_plan.md 3-27 の ⅹ）。
//
// 戻り値の注釈が要素の全部 `int` / `float` の `tuple[..]` の自由関数で、どの `return` の値も同じ数の要素のリテラルの組（要素の静的な型が注釈の
// 要素と同じ）のものは、本体を `@f_tup(.., ptr %_rt)` として出す（`str_returns.rs` と同じ形）:
// - `return (a, b)` は要素を評価して、呼ぶ側の領域 `%_rt`（`[n x { i64, i64 }]`・要素ごとに種類〔1 = `int`・2 = `float`〕と値のビット）へ書き、
//   フラグ [`TUP_WRITTEN`] を返す。組もハンドルも作らない
// - エラーで抜ける経路は今までどおりハンドル（`TL_EXCEPTION`）を返し、領域は書かない
// - `@f_impl`（インタープリター・フラグの無い呼び出し）と `@f_pre`（ポインタで受け取る仮引数を持つとき）は、一時領域へ書かせてから領域の並びで
//   組を作る（`CB_MAKE_SEQ`・並びは数のリテラルの組と同じ形）包み（[`tup_settle_wrapper`]）
// 呼ぶ側（[`GenCtx::gen_tup_call`]）: 要素ごとの変数で持つ `tuple` のローカル（3-27 の ⅵ）の `let t = f(..)` と、`let a, b = f(..)` は、`@f_tup` に
// 一時領域を渡して要素を読む（アリーナに積まない）。
//
// 条件: 最後の文が値を返す `return` か `raise`（関数の終わりまで来ると `None` を返す）・値の無い `return` が無い・`try` が無い（値を書いた後で
// `finally` がエラーを出すと、領域が書き換わったのに束縛は起きていないことになる）。メソッド・`gen` は外す。

use std::collections::HashMap;

use crate::ast::{CallArg, Expr, Stmt, TupleTarget};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;

use super::*;

/// `@f_tup` が領域へ書いたことを表す戻り値（ハンドルとしては使わない負の数・`TL_EXCEPTION` は -2・`STR_WRITTEN` は -7）。
pub(super) const TUP_WRITTEN: i64 = -8;

/// 本体の `return` を集めた結果（同じフレームだけ）。値のある `return` は見つけた所で分ける（[`GenCtx::tup_ret_candidates`] の `fits`）。
///
/// - `ok`: 値のある `return` が全部要素の数の合うリテラルの組か
/// - `rets` / `bare` / `has_try`: 値のある `return` の数・値の無い `return` があるか・`try` があるか
#[derive(Default)]
struct TRet {
    ok: bool,
    rets: usize,
    bare: bool,
    has_try: bool,
}

/// `return` の値が領域へ書ける形か。
type Fits<'c> = &'c dyn Fn(&Expr) -> bool;

fn tret_stmts(body: &[Stmt], s: &mut TRet, f: Fits<'_>) {
    for st in body {
        tret_stmt(st, s, f);
    }
}

fn tret_stmt(stmt: &Stmt, s: &mut TRet, f: Fits<'_>) {
    match stmt {
        Stmt::Return(Some(e), _) => {
            s.rets += 1;
            s.ok &= f(e);
        }
        Stmt::Return(None, _) => s.bare = true,
        Stmt::Try { .. } => s.has_try = true,
        _ => {}
    }
    crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
        StmtPart::Expr(e) | StmtPart::MatchPattern(e) => tret_expr(e, s, f),
        StmtPart::Control(b) => tret_stmts(b, s, f),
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

fn tret_expr(expr: &Expr, s: &mut TRet, f: Fits<'_>) {
    crate::expr_walk::each_subpart(expr, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => tret_expr(e, s, f),
        SubPart::Body(b) => tret_stmts(b, s, f),
        SubPart::ForTarget(_) => {}
    });
}

/// 要素の種類（領域の 1 つ目の 8 バイト・`CB_MAKE_SEQ` の並びと同じ）。
fn kind_of(t: Ty) -> i64 {
    if t == Ty::Float { 2 } else { 1 }
}

/// `@{name}_{wrap}({sig})` の包み: 一時領域へ `@{name}_tup` に書かせ、書いたら領域の並びで組を作ったハンドル、ほかはその戻り値を返す。
///
/// 例: `tup_settle_wrapper("pair", "impl", "i64 %_h0", 2)` は `define internal i64 @pair_impl(i64 %_h0)` を返す
pub(super) fn tup_settle_wrapper(name: &str, wrap: &str, sig: &str, n: usize) -> String {
    let args = if sig.is_empty() { "ptr %_rt".to_string() } else { format!("{sig}, ptr %_rt") };
    format!(
        "\ndefine internal {{ i64, i64 }} @{name}_{wrap}({sig}) {{\nentry:\n\
         \x20 %_rt = alloca [{n} x {{ i64, i64 }}], align 8\n\
         \x20 %_os2 = call {{ i64, i64 }} @{name}_tup({args})\n\
         \x20 %_os = extractvalue {{ i64, i64 }} %_os2, 0\n\
         \x20 %_o = extractvalue {{ i64, i64 }} %_os2, 1\n\
         \x20 %_w = icmp eq i64 %_o, {TUP_WRITTEN}\n\
         \x20 br i1 %_w, label %make, label %done\n\
         \nmake:\n\
         \x20 %_cb = load ptr, ptr @CB\n\
         \x20 %_fp = getelementptr inbounds %ArCallbacks, ptr %_cb, i32 0, i32 {CB_MAKE_SEQ}\n\
         \x20 %_f = load ptr, ptr %_fp\n\
         \x20 %_g = call i64 (i32, ptr, i32, i32) %_f(i32 1, ptr %_rt, i32 {n}, i32 0)\n\
         \x20 br label %done\n\
         \ndone:\n\
         \x20 %_r = phi i64 [ %_o, %entry ], [ %_g, %make ]\n\
         {}}}\n",
        super::status_ret::status_ret_lines("%_os", "i64", "%_r")
    )
}

impl GenCtx<'_> {
    /// 数の `tuple` を呼ぶ側の領域へ書く自由関数 → 要素の型区分（このファイルの先頭の条件）。`fns` は (シンボル, 仮引数, 本体, 戻り値の注釈)。
    pub(super) fn tup_ret_candidates(&self, fns: &[(String, &[crate::ast::Param], &[Stmt], Option<&str>)]) -> HashMap<String, Vec<Ty>> {
        // 要素の静的な型（数のリテラルは注釈を持たないので種類から）
        let elem_ty = |e: &Expr| match e {
            Expr::Int(_) => Some(T::Int),
            Expr::Float(_) => Some(T::Float),
            e => self.value_ty(e),
        };
        let mut out = HashMap::new();
        for (sym, _, body, ret) in fns {
            let Some(T::Tuple(ts)) = ret.and_then(|a| T::from_ann(a.trim())) else { continue };
            let Some(tys) = ts.iter().map(super::num::num_ty).collect::<Option<Vec<Ty>>>() else { continue };
            if tys.is_empty() || !matches!(body.last(), Some(Stmt::Return(Some(_), _) | Stmt::Raise { .. })) {
                continue;
            }
            let fits = |e: &Expr| match e {
                Expr::Tuple(items) => {
                    items.len() == ts.len()
                        && items.iter().zip(&ts).all(|(i, t)| !i.is_spread() && elem_ty(i.expr()).as_ref() == Some(t))
                }
                _ => false,
            };
            let mut s = TRet { ok: true, ..TRet::default() };
            tret_stmts(body, &mut s, &fits);
            if s.ok && !s.bare && !s.has_try && s.rets > 0 {
                out.insert(sym.clone(), tys);
            }
        }
        out
    }

    /// `@f_tup` の本体の `return (a, b)`: 要素を左から評価して呼ぶ側の領域 `%_rt` へ書き、囲む `finally` を走らせてフラグを返す。
    /// リテラルの組でない値（条件が外すので来ない）は、今までどおりハンドルを返す（呼ぶ側が分解する）。
    pub(super) fn gen_tup_return(&mut self, tys: &[Ty], e: &Expr) {
        let Expr::Tuple(items) = e else {
            let (v, vt) = self.gen_expr(e);
            let h = self.to_handle(&v, vt);
            self.emit_finallys(0, 0, 0);
            self.ret_handle(&h);
            return;
        };
        let vals: Vec<String> = items
            .iter()
            .zip(tys)
            .map(|(i, &t)| {
                let (v, vt) = self.gen_expr(i.expr());
                let (v, vt) = self.unbox_num(&v, vt);
                if t == Ty::Float {
                    let f = self.to_f64(&v, vt);
                    let b = self.fresh_reg();
                    self.ec(&format!("{b} = bitcast double {f} to i64"));
                    b
                } else {
                    self.to_i64(&v, vt)
                }
            })
            .collect();
        let n = tys.len();
        for (i, (v, &t)) in vals.iter().zip(tys).enumerate() {
            for (j, w) in [kind_of(t).to_string(), v.clone()].iter().enumerate() {
                let p = self.fresh_reg();
                self.ec(&format!("{p} = getelementptr inbounds [{n} x {{ i64, i64 }}], ptr %_rt, i32 0, i32 {i}, i32 {j}"));
                self.ec(&format!("store i64 {w}, ptr {p}, align 8"));
            }
        }
        self.emit_finallys(0, 0, 0);
        self.ret_handle(&TUP_WRITTEN.to_string());
    }

    /// `e` が数の `tuple` を呼ぶ側の領域へ書く関数の、直接呼べる呼び出し（位置引数だけ・ローカルの名前でない）なら、(呼ぶシンボル, 要素の型区分)
    /// （仮引数を具体化した変種があればそれ・3-4 の ⅴ）。
    fn tup_ret_call(&self, e: &Expr) -> Option<(String, Vec<Ty>)> {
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
        let tys = self.tup_ret_fns.get(&sym)?.clone();
        Some((sym, tys))
    }

    /// `e`（[`Self::tup_ret_call`] の呼び出し）の要素を、組を作らずに読む: `@f_tup` に一時領域を渡し、書いたなら領域から読む。書かなかった（エラーで
    /// 抜けた・エラーが積まれている）なら戻り値のハンドルを今までどおり分解する（`CB_UNPACK` はエラーが積まれていれば何もしない）。当てはまらなければ
    /// 何も出さずに `None`。
    pub(super) fn gen_tup_call(&mut self, e: &Expr) -> Option<Vec<(String, Ty)>> {
        if self.typed_mode || self.blk_mode || self.terminated {
            return None;
        }
        let (sym, tys) = self.tup_ret_call(e)?;
        let Expr::Call { args, .. } = e else { return None };
        let n = tys.len();
        let out = format!("%_tup{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{out} = alloca [{n} x {{ i64, i64 }}], align 8"));
        self.tup_call_out = Some((sym.clone(), out.clone()));
        let (r, _) = self.gen_module_fn_call(&sym, args);
        if self.tup_call_out.take().is_some() || self.terminated {
            // 呼び出しが `@f_tup` を使わなかった（ハンドルが返った）: 今までどおり分解する
            if self.terminated {
                return Some(tys.iter().map(|&t| (if t == Ty::Float { "0.0" } else { "0" }.to_string(), t)).collect());
            }
            return Some(self.unpack_tup_handle(&r, &tys));
        }
        let w = self.fresh_reg();
        self.ec(&format!("{w} = icmp eq i64 {r}, {TUP_WRITTEN}"));
        let (b_read, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&w, &b_read, &b_slow);
        self.start_block(&b_read);
        let fast: Vec<String> = tys
            .iter()
            .enumerate()
            .map(|(i, &t)| {
                let p = self.fresh_reg();
                self.ec(&format!("{p} = getelementptr inbounds [{n} x {{ i64, i64 }}], ptr {out}, i32 0, i32 {i}, i32 1"));
                let b = self.fresh_reg();
                self.ec(&format!("{b} = load i64, ptr {p}, align 8"));
                if t == Ty::Float {
                    let f = self.fresh_reg();
                    self.ec(&format!("{f} = bitcast i64 {b} to double"));
                    f
                } else {
                    b
                }
            })
            .collect();
        let read_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_slow);
        let slow = self.unpack_tup_handle(&r, &tys);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        Some(
            fast.iter()
                .zip(&slow)
                .zip(&tys)
                .map(|((f, (s, _)), &t)| {
                    let p = self.fresh_reg();
                    self.ec(&format!("{p} = phi {} [ {f}, %{read_end} ], [ {s}, %{slow_end} ]", llvm_ty(t)));
                    (p, t)
                })
                .collect(),
        )
    }

    /// ハンドル `h` の組を分解して、要素の値を読む（[`Self::gen_tup_call`] の書かなかった経路・`CB_UNPACK`）。
    fn unpack_tup_handle(&mut self, h: &str, tys: &[Ty]) -> Vec<(String, Ty)> {
        let id = self.reg;
        self.reg += 1;
        // 呼び名は識別子にならない（`.` を含む）ので、利用者の名前と重ならない
        let names: Vec<String> = (0..tys.len()).map(|i| format!("_tup{id}.t{i}")).collect();
        let spec: Vec<(Option<&str>, u8)> = names.iter().zip(tys).map(|(n, &t)| (Some(n.as_str()), if t == Ty::Float { b'd' } else { b'i' })).collect();
        self.emit_unpack(h, b'L', &spec, None);
        names
            .iter()
            .zip(tys)
            .map(|(n, &t)| {
                let al = self.locals[n].0.clone();
                let r = self.fresh_reg();
                self.ec(&format!("{r} = load {}, ptr {al}, align 8", llvm_ty(t)));
                (r, t)
            })
            .collect()
    }

    /// `let a, mut b = f(..)`（`f` は数の `tuple` を領域へ書く関数）: 要素を変数へ入れる（当てはまらなければ `false`・何も出さない）。
    pub(super) fn gen_tup_call_unpack(&mut self, targets: &[TupleTarget], value: &Expr) -> bool {
        let Some((_, tys)) = self.tup_ret_call(value) else { return false };
        // 左辺は要素の数と同じ（`_` を最後に置く形は今までどおり）
        if targets.len() != tys.len() || targets.iter().any(|t| matches!(t, TupleTarget::Wildcard)) {
            return false;
        }
        let Some(vals) = self.gen_tup_call(value) else { return false };
        for (tg, (v, ty)) in targets.iter().zip(vals) {
            let (TupleTarget::Let(n) | TupleTarget::Bare(n) | TupleTarget::Mut(n)) = tg else { continue };
            if n == "_" {
                continue;
            }
            let al = self.alloca_var(n, ty);
            self.store_val(ty, &v, &al);
        }
        true
    }
}
