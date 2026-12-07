// llvm_codegen/str_locals.rs — 番地で持つ `str` のローカル（object_memory_plan.md 3-13 の ⅰ）。
//
// `str` のローカル `s` を、インスタンスの `str` の欄と同じ並び（`SharedText`: 箱の番地・長さの 16 バイト）の置き場 `%_owN` に持つ（3-9 の
// 後始末に載せる・先頭の語が箱の番地）。値は置き場が持つ参照 1 つで、アリーナに積まない:
// - 束縛・束縛し直し（`mut s = <str の式>`・`s = <str の式>`）と `s += <str の式>`: 式を連結の部分（`ArTextPart`）に分けて、
//   field 149 / 150 `str_concat_into` が結果を置き場へ書く（前の値は手放す・`s += ..` / `s = s + ..` は先頭の部分が置き場そのもので、箱に
//   余白があれば書き足す）。部分にハンドルが無ければインタープリターの状態を使わない（149・3-15 の Runtime）
// - 連結の葉（`a + s + b`）: 置き場を欄の番地として渡す（部分の種類 4・ローカルは後ろの葉の評価で変わらない）
// - `len(s)`: `@_ar_text_len`（欄の番地と同じ）
// - リテラルとの比べ・`int(s)`: 中身で行う（3-13 の ⅳ・`str_views.rs`）
// - `return s`・`for c in s`（ほかの形で読む所・安全網）: field 151 `str_slot_handle` でアリーナへ積んだハンドル
// 箱の番地が空の置き場（束縛で誤りが積まれていた）は値を持たない。読む道は空なら今までの道（誤りが積まれているので何もしない）。
//
// 当てはまるローカル（[`GenCtx::str_local_candidates`]）: 関数の中で宣言が 1 つだけ（仮引数とも重ならない）の `let` / `mut` で、型が `str`、
// ほかに現れるのが上の形だけの名前。入れ子の関数・`gen`・`async` の本体に現れたら外す（写して捕まえるので置き場を共有できない）。
// 比べ・呼び出しの引数・ほかの変数への束縛などに現れる名前は今までどおり（置き場から毎回ハンドルを作ると遅くなる）。ループの中で連結でない値
// （呼び出しの結果など・ハンドル）を束縛する名前も今までどおり（ハンドルをそのまま持てば何も呼ばないが、置き場へ写すと周ごとに 1 回呼ぶ）。

use std::collections::HashSet;

use crate::ast::{BinOp, CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;

use super::expr::PartLen;
use super::owned::ObjTy;
use super::*;

/// 本体の走査（[`GenCtx::str_local_candidates`] の材料）。
#[derive(Default)]
struct SScan {
    decls: HashMap<String, usize>,
    cands: HashSet<String>,
    bad: HashSet<String>,
    /// 今いるループの深さ（`while` / `for` の本体・式の本体）
    loops: usize,
}

impl GenCtx<'_> {
    /// 関数（仮引数 `params`・本体 `body`）の中で番地で持てる `str` のローカル（このファイルの先頭の条件）。
    ///
    /// 例: `mut s = ""; while ..: s += "x"; return s` の `s`
    pub(super) fn str_local_candidates(&self, params: &[Param], body: &[Stmt]) -> HashSet<String> {
        let mut s = SScan::default();
        for p in params {
            *s.decls.entry(p.name.clone()).or_default() += 1;
        }
        self.sscan_stmts(body, false, &mut s);
        let SScan { decls, cands, bad, .. } = s;
        cands.into_iter().filter(|n| decls.get(n) == Some(&1) && !bad.contains(n)).collect()
    }

    fn sscan_stmts(&self, body: &[Stmt], nested: bool, s: &mut SScan) {
        for st in body {
            self.sscan_stmt(st, nested, s);
        }
    }

    fn sscan_stmt(&self, stmt: &Stmt, nested: bool, s: &mut SScan) {
        crate::decl_names::each_declared_name(stmt, &mut |n, _, _| *s.decls.entry(n.to_string()).or_default() += 1);
        match stmt {
            Stmt::Let(name, ann, value, _) | Stmt::Mut(name, ann, value, _) if !nested => {
                let is_str = match ann.as_deref().map(str::trim) {
                    Some(a) => a == "str",
                    None => self.value_ty(value) == Some(T::Str),
                };
                if is_str {
                    s.cands.insert(name.clone());
                }
                if s.loops > 0 && !self.str_slot_friendly(value) {
                    s.bad.insert(name.clone());
                }
                self.sscan_expr(value, nested, s);
                return;
            }
            Stmt::Assign { name, value, .. } if !nested => {
                if s.loops > 0 && !self.str_slot_friendly(value) {
                    s.bad.insert(name.clone());
                }
                self.sscan_expr(value, nested, s);
                return;
            }
            Stmt::CompoundAssign { name, op, value, .. } if !nested => {
                if *op != BinOp::Add {
                    s.bad.insert(name.clone());
                }
                self.sscan_expr(value, nested, s);
                return;
            }
            Stmt::Return(Some(e), _) if !nested && ident_name(e).is_some() => return,
            Stmt::For { iter, body, .. } => {
                if nested || ident_name(iter).is_none() {
                    self.sscan_expr(iter, nested, s);
                }
                s.loops += 1;
                self.sscan_stmts(body, nested, s);
                s.loops -= 1;
                return;
            }
            Stmt::While { cond, body, .. } => {
                self.sscan_expr(cond, nested, s);
                s.loops += 1;
                self.sscan_stmts(body, nested, s);
                s.loops -= 1;
                return;
            }
            _ => {}
        }
        crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.sscan_expr(e, nested, s),
            StmtPart::Control(b) => self.sscan_stmts(b, nested, s),
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) => {}
            StmtPart::TargetName(n) => {
                s.bad.insert(n.to_string());
            }
            StmtPart::FnBody { params, body } => {
                for p in params {
                    *s.decls.entry(p.name.clone()).or_default() += 1;
                }
                self.sscan_stmts(body, true, s);
            }
            StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => {
                self.sscan_stmts(b, true, s)
            }
            StmtPart::ModuleBody(_) => {}
        });
    }

    fn sscan_expr(&self, expr: &Expr, nested: bool, s: &mut SScan) {
        match expr {
            // 連結の葉の名前（置き場を欄の番地として渡す）
            Expr::BinOp { op: BinOp::Add, left, right, .. } if !nested && self.is_concat(left, right) => {
                let mut leaves = Vec::new();
                self.concat_leaves(expr, &mut leaves);
                for leaf in leaves {
                    if ident_name(leaf).is_none() {
                        self.sscan_expr(leaf, nested, s);
                    }
                }
                return;
            }
            // `len(s)` / `int(s)`（3-13 の ⅳ）
            Expr::Call { func, args, .. }
                if !nested
                    && matches!(ident_name(func), Some("len" | "int"))
                    && matches!(args.as_slice(), [CallArg::Positional(a)] if ident_name(a).is_some()) =>
            {
                return;
            }
            // リテラルとの比べ（3-13 の ⅳ・中身で比べる）
            Expr::BinOp { op: BinOp::Eq | BinOp::NotEq, left, right, .. }
                if !nested
                    && ((ident_name(left).is_some() && matches!(**right, Expr::Str(_)))
                        || (ident_name(right).is_some() && matches!(**left, Expr::Str(_)))) =>
            {
                return;
            }
            e if ident_name(e).is_some() => {
                s.bad.insert(ident_name(e).unwrap_or_default().to_string());
                return;
            }
            _ => {}
        }
        crate::expr_walk::each_subpart(expr, &mut |part| match part {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => self.sscan_expr(e, nested, s),
            // 式の本体（`for` / `while` 式もある）はループとして数える（迷ったら今までの道）
            SubPart::Body(b) => {
                s.loops += 1;
                self.sscan_stmts(b, nested, s);
                s.loops -= 1;
            }
            SubPart::ForTarget(n) => *s.decls.entry(n.to_string()).or_default() += 1,
        });
    }

    /// 置き場へ書くのにハンドルを作らない値か: 文字列のリテラル・連結・数の `str(..)` / `format(..)`（ほかの値はハンドルで、置き場へ写すと
    /// 書くたびにコールバックが 1 回増える）。
    fn str_slot_friendly(&self, e: &Expr) -> bool {
        match e {
            Expr::Str(_) => true,
            Expr::BinOp { op: BinOp::Add, left, right, .. } => self.is_concat(left, right),
            e => self.text_call_arg(e).is_some_and(|(_, a)| matches!(self.value_ty(a), Some(T::Int | T::Float))),
        }
    }

    /// `e` が番地で持つ `str` のローカルの名前なら、その置き場。
    pub(super) fn str_slot_of(&self, e: &Expr) -> Option<String> {
        self.str_slots.get(ident_name(e)?).cloned()
    }

    /// 置き場 `slot` の (欄の番地, 箱の番地が空かの `i1`)（連結の部分・長さの [`PartLen::Slot`] の形）。
    pub(super) fn str_slot_addr(&mut self, slot: &str) -> (String, String) {
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {slot}"));
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {b}, null"));
        (slot.to_string(), isnull)
    }

    /// `let s = e` / `mut s = e`（`s` は番地で持つ `str` のローカルの候補）なら、置き場を作って `e` を書く。当てはまらなければ `false`
    /// （何も出さない）。
    pub(super) fn gen_str_local_decl(&mut self, name: &str, expr: &Expr) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated || !self.str_local_cands.contains(name) {
            return false;
        }
        let slot = self.new_owned_slot(name, ObjTy::Str);
        // 式は名前を置き場に結ぶ前に評価する（式の中の同じ名前は外の束縛ではない・宣言は 1 つだけ）
        self.emit_str_into(&slot, None, expr);
        self.str_slots.insert(name.to_string(), slot);
        true
    }

    /// `s = e`（`s` は番地で持つ `str` のローカル）なら置き場へ書く。当てはまらなければ `false`。
    pub(super) fn gen_str_local_assign(&mut self, name: &str, value: &Expr) -> bool {
        let Some(slot) = self.str_slots.get(name).cloned() else { return false };
        self.emit_str_into(&slot, None, value);
        true
    }

    /// `s += e`（`s` は番地で持つ `str` のローカル）なら置き場の値に足して書く。当てはまらなければ `false`。
    pub(super) fn gen_str_local_augassign(&mut self, name: &str, op: &BinOp, value: &Expr) -> bool {
        if *op != BinOp::Add {
            return false;
        }
        let Some(slot) = self.str_slots.get(name).cloned() else { return false };
        self.emit_str_into(&slot, Some(&slot), value);
        true
    }

    /// `len(s)`（`s` は番地で持つ `str` のローカル）なら文字数（`i64`）。
    pub(super) fn gen_str_local_len(&mut self, a: &Expr) -> Option<String> {
        let slot = self.str_slot_of(a)?;
        let (addr, isnull) = self.str_slot_addr(&slot);
        Some(self.emit_slot_text_len(&PartLen::Slot { addr, isnull, handle: "0".to_string(), miss: None }))
    }

    /// 番地で持つ `str` のローカル `e` を値として読む所（安全網）: 置き場の値をアリーナへ積んだハンドル（field 151）。
    pub(super) fn str_local_handle(&mut self, e: &Expr) -> Option<String> {
        let slot = self.str_slot_of(e)?;
        Some(self.call_cb(CB_STR_SLOT_HANDLE, &[format!("ptr {slot}")]))
    }

    /// 置き場 `slot` へ `prefix + e`（`prefix` は置き場そのもの・`s += e`）か `e` を書く: `e` を連結の部分に分け（連結でない式は 1 つの部分）、
    /// field 149 / 150 が結果を置き場へ書く。部分は左から評価し、置き場の値（`prefix`）はコールバックが最後に読む（ローカルは部分の評価で
    /// 変わらない）。
    pub(super) fn emit_str_into(&mut self, slot: &str, prefix: Option<&str>, e: &Expr) {
        let mut cp = self.concat_parts_ir_with(e, false);
        if let Some(p) = prefix {
            let (a, isnull) = self.str_slot_addr(p);
            let k = self.fresh_reg();
            self.ec(&format!("{k} = select i1 {isnull}, i64 0, i64 4"));
            let ai = self.fresh_reg();
            self.ec(&format!("{ai} = ptrtoint ptr {a} to i64"));
            cp.parts.insert(0, [format!("i64 {k}"), format!("i64 {ai}"), "i64 0".to_string()]);
            cp.slot_parts = true;
        }
        let arr = self.spill_text_parts(&cp);
        let cb = if cp.has_handles { CB_STR_CONCAT_INTO_H } else { CB_STR_CONCAT_INTO };
        self.call_cb(cb, &[format!("ptr {slot}"), arr, format!("i32 {}", cp.parts.len())]);
    }
}
