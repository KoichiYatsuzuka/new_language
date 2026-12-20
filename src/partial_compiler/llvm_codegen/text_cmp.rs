// llvm_codegen/text_cmp.rs — 文字列どうしの比べ・`in` を中身で行う（object_memory_plan.md 3-24 の ⅹⅹ）。
//
// 両辺の静的な型が `str` の `==` / `!=` / `<` / `<=` / `>` / `>=` / `in` / `not in` と、左辺が `str` で右辺が `list` / `set` / `dict` の
// `in` / `not in` を、汎用の演算のコールバック（`CB_COND_BINOP`）を呼ばずに行う:
// - 辺の中身（UTF-8 のバイトのポインタ・長さ）を読む（[`GenCtx::text_operand`]）: 文字列のリテラル・文字の見るだけの値・ポインタで持つ `str` の
//   ローカルと仮引数（`str_views.rs` の [`GenCtx::text_view_of`]）・`str` を呼ぶ側の領域へ書く関数の呼び出し（一時領域へ書かせる）。
//   ほかの式（ハンドル）は field 153 `str_borrow` で参照カウントを足さずに領域へ写して読む（ハンドルのスロットが値を生かす）
// - 比べは `@_ar_bytes_eq` / `@_ar_bytes_cmp`（バイトの辞書順。UTF-8 のバイト順は文字の番号の順と同じなので CPython の比べと同じ）、
//   `a in b` は `@_ar_bytes_find`（`coll_inline.rs`）
// - 右辺が容器の `in`: 中身をキーの種類 2（ポインタ・長さ）で `CB_CONTAINS_KEY` へ渡す（文字列を作らない）。ブロックのポインタを持つ `dict` / `set` は
//   表で引く（`dict_inline.rs`）
// 当てはまるのは、少なくとも片方の辺（容器の `in` は左辺）が上のハンドルでない形のときだけ（両方ハンドルなら `str_borrow` が 2 回になるので
// 今までの 1 回のコールバック）。
//
// ポインタで持つ名前の走査（`str_locals.rs` の `sscan_expr`・`str_views.rs` の `vscan_expr`）は、この形の辺に現れる名前を外さない（[`GenCtx::text_binop_shape`]
// を同じく使う）。

use crate::ast::{BinOp, Expr};
use crate::type_check::InferredType as T;

use super::owned::ObjTy;
use super::*;

/// [`GenCtx::text_binop_shape`] の答え。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TextBin {
    /// 両辺が `str`
    Text,
    /// 左辺が `str` で右辺が `list` / `set` / `dict`（`in` / `not in`）
    Container,
}

impl GenCtx<'_> {
    /// `left op right` が文字列の中身で行える形か（コードは出さない）。
    pub(super) fn text_binop_shape(&self, op: &BinOp, left: &Expr, right: &Expr) -> Option<TextBin> {
        use BinOp::*;
        if self.typed_mode || self.blk_mode {
            return None;
        }
        let is_str = |e: &Expr| matches!(e, Expr::Str(_)) || self.value_ty(e) == Some(T::Str);
        if !is_str(left) {
            return None;
        }
        match op {
            Eq | NotEq | Lt | LtEq | Gt | GtEq | In | NotIn if is_str(right) => Some(TextBin::Text),
            In | NotIn if matches!(self.value_ty(right), Some(T::ListOf(_) | T::SetOf(_) | T::DictOf(..))) => Some(TextBin::Container),
            _ => None,
        }
    }

    /// 辺 `e` の中身をハンドルを作らずに読めるか（[`Self::text_operand`] がコールバックを呼ばない形・リテラルを除く）。
    fn text_operand_free(&self, e: &Expr) -> bool {
        self.is_text_view(e) || self.str_ret_call(e).is_some()
    }

    /// 文字列どうしの比べ・`in`（このファイルの先頭）を中身で行って `i1` を得る。当てはまらなければ何も出さずに `None`。
    pub(super) fn gen_text_binop(&mut self, op: &BinOp, left: &Expr, right: &Expr) -> Option<String> {
        if self.terminated {
            return None;
        }
        let shape = self.text_binop_shape(op, left, right)?;
        let worth = match shape {
            TextBin::Text => self.text_operand_free(left) || self.text_operand_free(right),
            TextBin::Container => self.text_operand_free(left),
        };
        if !worth {
            return None;
        }
        let mut temps: Vec<String> = Vec::new();
        let (lp, ll) = self.text_operand(left, &mut temps);
        let negate = matches!(op, BinOp::NotEq | BinOp::NotIn);
        let c = match shape {
            TextBin::Container => {
                let (r, rt) = self.gen_expr(right);
                let rh = self.to_handle(&r, rt);
                // 空の領域（エラーが積まれている）の長さ -1 は 0 にして渡す（コールバックはエラーを見て何もしない）
                let (pi, neg, len) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
                self.ec(&format!("{pi} = ptrtoint ptr {lp} to i64"));
                self.ec(&format!("{neg} = icmp slt i64 {ll}, 0"));
                self.ec(&format!("{len} = select i1 {neg}, i64 0, i64 {ll}"));
                let key = ["i32 2".to_string(), format!("i64 {pi}"), format!("i64 {len}")];
                let (rh2, key2, op2) = (rh.clone(), key.clone(), op.clone());
                let c = match self.gen_dict_contains(op, right, &key, move |s| s.emit_contains_key(&op2, &rh2, key2)) {
                    Some(c) => c,
                    None => self.emit_contains_key(op, &rh, key),
                };
                for t in &temps {
                    self.release_temp_owned(t);
                }
                return Some(c);
            }
            TextBin::Text => {
                let (rp, rl) = self.text_operand(right, &mut temps);
                let r = self.fresh_reg();
                match op {
                    BinOp::Eq | BinOp::NotEq => {
                        self.ec(&format!("{r} = call i1 @_ar_bytes_eq(ptr {lp}, i64 {ll}, ptr {rp}, i64 {rl})"));
                    }
                    BinOp::In | BinOp::NotIn => {
                        // 左辺が探す文字列・右辺が探される文字列
                        self.ec(&format!("{r} = call i1 @_ar_bytes_find(ptr {rp}, i64 {rl}, ptr {lp}, i64 {ll})"));
                    }
                    op => {
                        let cmp = self.fresh_reg();
                        self.ec(&format!("{cmp} = call i64 @_ar_bytes_cmp(ptr {lp}, i64 {ll}, ptr {rp}, i64 {rl})"));
                        let pred = match op {
                            BinOp::Lt => "slt",
                            BinOp::LtEq => "sle",
                            BinOp::Gt => "sgt",
                            BinOp::GtEq => "sge",
                            other => unreachable!("text_binop_shape admits no {other:?}"),
                        };
                        self.ec(&format!("{r} = icmp {pred} i64 {cmp}, 0"));
                    }
                }
                r
            }
        };
        for t in &temps {
            self.release_temp_owned(t);
        }
        if negate {
            let n = self.fresh_reg();
            self.ec(&format!("{n} = xor i1 {c}, true"));
            return Some(n);
        }
        Some(c)
    }

    /// `match subject:` のアームが全部文字列のリテラルか `_` で（リテラルが 1 つ以上）、対象の静的な型が `str` なら、リテラルのアームの数
    /// （コードは出さない・3-24 の ⅹⅹⅰ）。
    pub(super) fn text_match_arms(&self, subject: &Expr, arms: &[crate::ast::MatchArm]) -> Option<usize> {
        use crate::ast::MatchPattern;
        if self.typed_mode || self.blk_mode || self.value_ty(subject) != Some(T::Str) {
            return None;
        }
        let mut lits = 0;
        for a in arms {
            match &a.pattern {
                MatchPattern::Case(Expr::Str(_)) => lits += 1,
                MatchPattern::Case(e) if ident_name(e) == Some("_") => {}
                _ => return None,
            }
        }
        (lits > 0).then_some(lits)
    }

    /// `match subject:`（[`Self::text_match_arms`] の形）の対象の中身を読む: 見るだけの値・ポインタで持つ領域ならそのまま、ほかは評価した
    /// ハンドルを field 153 で借りる（リテラルのアームが 2 つ以上のときだけ・1 つなら今までの比べ 1 回と同じ）。当てはまらなければ何も出さずに
    /// `None`。
    pub(super) fn match_text_subject(&mut self, subject: &Expr, arms: &[crate::ast::MatchArm]) -> Option<(String, String)> {
        if self.terminated {
            return None;
        }
        let lits = self.text_match_arms(subject, arms)?;
        if self.is_text_view(subject) {
            return self.text_view_of(subject);
        }
        if lits < 2 {
            return None;
        }
        let (v, vt) = self.gen_expr(subject);
        let h = self.to_handle(&v, vt);
        Some(self.borrow_text(&h))
    }

    /// ハンドル `h`（静的な型が `str`）の文字列を参照カウントを足さずに領域へ写して（field 153）中身を読む。
    fn borrow_text(&mut self, h: &str) -> (String, String) {
        let slot = format!("%_tcb{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca ptr, align 8"));
        self.call_cb(CB_STR_BORROW, &[format!("ptr {slot}"), format!("i64 {h}")]);
        self.slot_text_view(&slot)
    }

    /// 辺 `e`（静的な型が `str`）の中身の (ポインタ `ptr`, バイトの長さ `i64`) を読むコードを出す（このファイルの先頭）。一時領域を作ったら
    /// `temps` に積む（呼ぶ側が比べた後で手放す）。空の領域（エラーが積まれている）は長さ -1。
    pub(super) fn text_operand(&mut self, e: &Expr, temps: &mut Vec<String>) -> (String, String) {
        if let Expr::Str(s) = e {
            let lp = self.str_const(s.as_bytes());
            let p = self.fresh_reg();
            self.ec(&format!("{p} = getelementptr inbounds i8, {lp}, i64 0"));
            return (p, s.len().to_string());
        }
        if self.is_text_view(e) {
            return self.text_view_of(e).expect("a text view");
        }
        if self.str_ret_call(e).is_some() {
            let tmp = self.new_temp_owned_slot(ObjTy::Str);
            if self.emit_str_call_into(&tmp, e) {
                temps.push(tmp.clone());
                return self.slot_text_view(&tmp);
            }
            self.release_temp_owned(&tmp);
        }
        // ハンドル: 参照カウントを足さずに領域へ写して読む（field 153）
        let (v, vt) = self.gen_expr(e);
        let h = self.to_handle(&v, vt);
        self.borrow_text(&h)
    }
}
