// llvm_codegen/bytes_views.rs — `bytes` の `let` のローカルと仮引数の中身を、生成コードがポインタで読む（object_memory_plan.md 3-27 の ⅵ）。
//
// `bytes` は作った後に変わらず、ブロックのバイト 16〜23 が中身の先頭のポインタ、24〜31 が長さ（`value::sh_rc::BytesData`・`repr(C)`）。
// 名前の束縛は今までどおり（変数がハンドルを持ち、値はそれが生かす）で、束縛した所で 1 回だけブロックのポインタを借りて（`CB_HANDLE_OBJ`）
// 中身のポインタと長さを領域（`%_bvpN` / `%_bvlN`）へ写しておく:
// - `b[i]`: 範囲の中（負の添字は長さを足す）なら中身のバイトを読む。外れ（`IndexError`）は今までの `CB_SUBSCRIPT_NUM`（エラーの文面は同じ）
// - `len(b)`: 写した長さ
// ブロックのポインタが空（静的な型と違う値・エラーが積まれた後）なら長さを -1 にして、どちらも今までの経路を通る。
//
// 当てはまる名前（[`GenCtx::bytes_view_candidates`]）: 関数の中で宣言が 1 つだけの `let`（ローカルは静的な型が `bytes`・仮引数は注釈が `bytes`）で、
// `b[i]`（スライスでない）か `len(b)` が少なくとも 1 つあるもの。`let` は束縛し直せないので、写した中身は名前が生きている間ずっと正しい。

use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;
use std::collections::{HashMap, HashSet};
use super::*;

/// 中身をポインタで読む `bytes` の名前 1 つ（[`GenCtx::bytes_views`] の値）: 中身の先頭のポインタの領域と長さの領域（空のブロックなら長さ -1）。
#[derive(Clone, Debug)]
pub(super) struct BytesView {
    ptr_al: String,
    len_al: String,
}

#[derive(Default)]
struct BScan {
    decls: HashMap<String, usize>,
    /// `let` の候補 → 初期化式
    lets: HashMap<String, *const Expr>,
    /// `b[i]` か `len(b)` で読んだ名前
    reads: HashSet<String>,
}

fn bscan_stmts(body: &[Stmt], nested: bool, s: &mut BScan) {
    for st in body {
        crate::decl_names::each_declared_name(st, &mut |n, _, _| *s.decls.entry(n.to_string()).or_default() += 1);
        if let (false, Stmt::Let(name, _, e, _)) = (nested, st) {
            s.lets.insert(name.clone(), e as *const Expr);
        }
        crate::stmt_walk::each_subpart(st, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => bscan_expr(e, nested, s),
            StmtPart::Control(b) => bscan_stmts(b, nested, s),
            StmtPart::FnBody { params, body } => {
                for p in params {
                    *s.decls.entry(p.name.clone()).or_default() += 1;
                }
                bscan_stmts(body, true, s);
            }
            StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => bscan_stmts(b, true, s),
            _ => {}
        });
    }
}

fn bscan_expr(expr: &Expr, nested: bool, s: &mut BScan) {
    if !nested {
        match expr {
            Expr::Subscript { object, index, .. } if !matches!(**index, Expr::Slice { .. }) => {
                if let Some(n) = ident_name(object) {
                    s.reads.insert(n.to_string());
                }
            }
            Expr::Call { func, args, .. } if ident_name(func) == Some("len") => {
                if let [CallArg::Positional(a)] = args.as_slice() {
                    if let Some(n) = ident_name(a) {
                        s.reads.insert(n.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    crate::expr_walk::each_subpart(expr, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => bscan_expr(e, nested, s),
        SubPart::Body(b) => bscan_stmts(b, nested, s),
        SubPart::ForTarget(n) => *s.decls.entry(n.to_string()).or_default() += 1,
    });
}

impl GenCtx<'_> {
    /// 関数（仮引数 `params`・本体 `body`）の中で中身をポインタで読む `bytes` の名前（このファイルの先頭の条件）。
    pub(super) fn bytes_view_candidates(&self, params: &[Param], body: &[Stmt]) -> HashSet<String> {
        let mut s = BScan::default();
        for p in params {
            *s.decls.entry(p.name.clone()).or_default() += 1;
        }
        bscan_stmts(body, false, &mut s);
        let once = |n: &str| s.decls.get(n) == Some(&1) && s.reads.contains(n);
        let mut out: HashSet<String> = params
            .iter()
            .filter(|p| !p.mutable && !p.variadic && p.type_ann.as_deref().map(str::trim) == Some("bytes") && once(&p.name))
            .map(|p| p.name.clone())
            .collect();
        for (n, e) in &s.lets {
            // SAFETY: 走査が覚えた式は `body` の中（この関数の間は動かない）
            let e = unsafe { &**e };
            if once(n) && self.value_ty(e) == Some(T::Bytes) {
                out.insert(n.clone());
            }
        }
        out
    }

    /// 名前 `name` を値のハンドル `h` で束縛した後: 候補なら中身のポインタと長さを写す。
    pub(super) fn after_bytes_bind(&mut self, name: &str, h: &str) {
        if self.typed_mode || self.blk_mode || self.terminated || !self.bytes_view_cands.contains(name) {
            return;
        }
        let k = self.reg;
        self.reg += 1;
        let (ptr_al, len_al) = (format!("%_bvp{k}"), format!("%_bvl{k}"));
        self.ea(&format!("{ptr_al} = alloca ptr, align 8"));
        self.ea(&format!("{len_al} = alloca i64, align 8"));
        let kind = crate::interpreter::value::owned_addr::HeapKind::Bytes.code();
        let blk = self.call_cb(CB_HANDLE_OBJ, &[format!("i64 {h}"), format!("i32 {kind}")]);
        let (null, pp, lp, p, l, p2, l2) =
            (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        let (b_read, b_done) = (self.fresh_blk(), self.fresh_blk());
        let here = self.cur_blk.clone();
        self.ec(&format!("{null} = icmp eq ptr {blk}, null"));
        self.br_cond(&null, &b_done, &b_read);
        self.start_block(&b_read);
        self.ec(&format!("{pp} = getelementptr inbounds i8, ptr {blk}, i64 {}", crate::interpreter::value::BYTES_PTR_OFFSET));
        self.ec(&format!("{p} = load ptr, ptr {pp}, align 8"));
        self.ec(&format!("{lp} = getelementptr inbounds i8, ptr {blk}, i64 {}", crate::interpreter::value::BYTES_LEN_OFFSET));
        self.ec(&format!("{l} = load i64, ptr {lp}, align 8"));
        self.br(&b_done);
        self.start_block(&b_done);
        self.ec(&format!("{p2} = phi ptr [ null, %{here} ], [ {p}, %{b_read} ]"));
        self.ec(&format!("{l2} = phi i64 [ -1, %{here} ], [ {l}, %{b_read} ]"));
        self.ec(&format!("store ptr {p2}, ptr {ptr_al}, align 8"));
        self.ec(&format!("store i64 {l2}, ptr {len_al}, align 8"));
        self.bytes_views.insert(name.to_string(), BytesView { ptr_al, len_al });
    }

    /// 関数の入口（仮引数を変数に入れた後）: 候補の `let` 仮引数の中身を写す。
    pub(super) fn bind_bytes_params(&mut self, params: &[Param]) {
        for (i, p) in params.iter().enumerate() {
            if self.bytes_view_cands.contains(&p.name) {
                self.after_bytes_bind(&p.name.clone(), &format!("%_h{i}"));
            }
        }
    }

    fn bytes_view_of(&self, e: &Expr) -> Option<BytesView> {
        if self.typed_mode || self.blk_mode {
            return None;
        }
        self.bytes_views.get(ident_name(e)?).cloned()
    }

    /// `b[i]`（中身をポインタで読む `bytes`）: 範囲の中なら中身のバイト、外れは今までの `CB_SUBSCRIPT_NUM`。
    pub(super) fn gen_bytes_view_get(&mut self, expr: &Expr) -> Option<(String, Ty)> {
        let Expr::Subscript { object, index, .. } = expr else { return None };
        if matches!(**index, Expr::Slice { .. }) {
            return None;
        }
        let bv = self.bytes_view_of(object)?;
        if self.value_ty(index) != Some(T::Int) && !matches!(**index, Expr::Int(_)) {
            return None;
        }
        // 評価の順は今までと同じ（容器 → 添字）
        let (obj, ot) = self.gen_expr(object);
        let h = self.to_handle(&obj, ot);
        let (iv, it) = self.gen_expr(index);
        let (iv, it) = self.unbox_num(&iv, it);
        let idx = self.to_i64(&iv, it);
        let (p, l, neg, adj, pos, has, inr, ok) = (
            self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(),
            self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(),
        );
        self.ec(&format!("{p} = load ptr, ptr {}, align 8", bv.ptr_al));
        self.ec(&format!("{l} = load i64, ptr {}, align 8", bv.len_al));
        self.ec(&format!("{neg} = icmp slt i64 {idx}, 0"));
        self.ec(&format!("{adj} = add i64 {idx}, {l}"));
        self.ec(&format!("{pos} = select i1 {neg}, i64 {adj}, i64 {idx}"));
        self.ec(&format!("{has} = icmp sge i64 {l}, 0"));
        self.ec(&format!("{inr} = icmp ult i64 {pos}, {l}"));
        self.ec(&format!("{ok} = and i1 {has}, {inr}"));
        let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_fast, &b_slow);
        self.start_block(&b_fast);
        let (bp, byte, v) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {p}, i64 {pos}"));
        self.ec(&format!("{byte} = load i8, ptr {bp}, align 1"));
        self.ec(&format!("{v} = zext i8 {byte} to i64"));
        let fast_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_slow);
        let bits = self.call_cb(CB_SUBSCRIPT_NUM, &[
            format!("i64 {h}"), format!("i64 {idx}"), "i32 0".to_string(), format!("i32 {}", super::num::kind_of(Ty::Int)),
        ]);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {v}, %{fast_end} ], [ {bits}, %{slow_end} ]"));
        Some((r, Ty::Int))
    }

    /// `len(b)`: 写した長さ（空のブロックなら今までの `CB_LEN`）。
    pub(super) fn gen_bytes_view_len(&mut self, a: &Expr) -> Option<String> {
        let bv = self.bytes_view_of(a)?;
        let (l, has) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{l} = load i64, ptr {}, align 8", bv.len_al));
        self.ec(&format!("{has} = icmp sge i64 {l}, 0"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        let here = self.cur_blk.clone();
        self.br_cond(&has, &b_done, &b_slow);
        self.start_block(&b_slow);
        let (v, vt) = self.gen_expr(a);
        let h = self.to_handle(&v, vt);
        let n = self.call_cb(CB_LEN, &[format!("i64 {h}")]);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {l}, %{here} ], [ {n}, %{slow_end} ]"));
        Some(r)
    }
}
