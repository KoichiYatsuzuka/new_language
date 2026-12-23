// llvm_codegen/str_views.rs — 文字列の中身をポインタで読む: 文字を回るループ・リテラルとの比べ・`int(..)`（object_memory_plan.md 3-13 の ⅳ）。
//
// 文字列の中身（UTF-8 のバイトのポインタ・長さ）を「見るだけの値」として読む:
// - `for c in <str の式>`: 式の値を一時の `str` の領域（`str_locals.rs` と同じレイアウト）に持ち、中身のバイトを先頭から読んで 1 文字ずつ進む
//   （先頭のバイトから 1〜4 バイト）。ループ変数 `c` は文字の見るだけの値（ポインタ・長さの領域）で、文字列を作らない。今までは入口で全部の
//   文字を文字列にしてアリーナへ積んでいた（`CB_ITER_BEGIN`）。領域はループを抜けると手放す（抜ける経路は 3-9 の後始末）
// - `c == "x"` / `c != "x"`（リテラルとの比べ）: `@_ar_bytes_eq`（`coll_inline.rs`）で中身を比べる。ポインタで持つ `str` のローカルも同じ
// - `len(c)` は 1（Python の文字列を回ると 1 文字の文字列）・`int(c)` は `int_of_text`（VM の `int(<str>)` と同じ規則）
// - 連結の葉の `c`: 部分の種類 1（ポインタ・長さ）
// - ほかの形で読む所（安全網）: `CB_MAKE_STR` で文字列を作ってハンドルにする
// ループの形にするのは、本体での `c` の現れ方が全部上の形のときだけ（[`GenCtx::str_view_loop_ok`]・ほかの形が多いと反復ごとに文字列を作る）。

use crate::ast::{BinOp, CallArg, Expr, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;

use super::owned::ObjTy;
use super::*;

impl GenCtx<'_> {
    /// `e` が文字の見るだけの値 `c`（[`Self::emit_str_view_loop`] のループ変数）かポインタで持つ `str` のローカルなら、中身の (ポインタ `ptr`, バイトの長さ
    /// `i64`) を読むコードを出す。領域のボックスが空（エラーが積まれている）なら長さ -1（どのリテラルとも同じでない）。
    pub(super) fn text_view_of(&mut self, e: &Expr) -> Option<(String, String)> {
        if let Some((pv, lv)) = ident_name(e).and_then(|n| self.char_views.get(n)).cloned() {
            let (p, l) = (self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{p} = load ptr, ptr {pv}"));
            self.ec(&format!("{l} = load i64, ptr {lv}"));
            return Some((p, l));
        }
        let slot = self.str_slot_of(e)?;
        Some(self.slot_text_view(&slot))
    }

    /// `str` の領域 `slot` の中身の (ポインタ `ptr`, バイトの長さ `i64`)。ボックスが空なら長さ -1。
    pub(super) fn slot_text_view(&mut self, slot: &str) -> (String, String) {
        use crate::shared_text::TEXT_DATA_OFFSET;
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load ptr, ptr {slot}"));
        let (data, l) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{data} = getelementptr inbounds i8, ptr {head}, i64 {TEXT_DATA_OFFSET}"));
        self.ec(&format!("{l} = call i64 @_ar_text_box_len(ptr {head}, i64 -1)"));
        (data, l)
    }

    /// `a == "lit"` / `a != "lit"`（どちらの順でも・`a` は [`Self::text_view_of`] の値）を中身で比べる。当てはまらなければ何も出さずに `None`。
    pub(super) fn gen_text_eq_lit(&mut self, op: &BinOp, left: &Expr, right: &Expr) -> Option<(String, Ty)> {
        if !matches!(op, BinOp::Eq | BinOp::NotEq) || self.typed_mode || self.blk_mode {
            return None;
        }
        // `s[i] == "x"`（`s` はポインタで持つ `str` のローカル・3-3 の ⅵ）
        match (left, right) {
            (v, Expr::Str(s)) | (Expr::Str(s), v) if self.str_index_of(v).is_some_and(|(o, _)| self.str_slot_of(o).is_some()) => {
                return Some(self.gen_char_index_eq_lit(op, v, s));
            }
            _ => {}
        }
        // `x.f == "lit"`（`f` は `x` のクラスの `str` のスロット・object_memory_plan.md 3-24 の ⅶ）: スロットのボックスの中身で比べる。リテラルは利用者のコードを
        // 動かさないので、スロットのポインタを得てから比べるまでにスロットは変わらない
        if let (v @ Expr::Attr { .. }, Expr::Str(s)) | (Expr::Str(s), v @ Expr::Attr { .. }) = (left, right) {
            if let Some((a, h)) = self.gen_ref_slot_read(v, crate::interpreter::value::SlotKind::Str) {
                return Some(self.gen_field_eq_lit(op, &a, &h, s));
            }
        }
        let (view, lit) = match (left, right) {
            (v, Expr::Str(s)) if self.is_text_view(v) => (v, s),
            (Expr::Str(s), v) if self.is_text_view(v) => (v, s),
            _ => return None,
        };
        let (p, l) = self.text_view_of(view)?;
        let lp = self.str_const(lit.as_bytes());
        let eq = self.fresh_reg();
        self.ec(&format!("{eq} = call i1 @_ar_bytes_eq(ptr {p}, i64 {l}, {lp}, i64 {})", lit.len()));
        if *op == BinOp::Eq {
            return Some((eq, Ty::Bool));
        }
        let ne = self.fresh_reg();
        self.ec(&format!("{ne} = xor i1 {eq}, true"));
        Some((ne, Ty::Bool))
    }

    /// `x.f == lit` / `!=`（[`Self::gen_ref_slot_read`] のスロットのポインタ `a`・空なら読んだ値のハンドル `h`）: スロットがあればボックスの中身とリテラルを
    /// `@_ar_bytes_eq` で比べる。空なら読んだ値とリテラルを今までどおり比べる。
    fn gen_field_eq_lit(&mut self, op: &BinOp, a: &str, h: &str, lit: &crate::shared_text::SharedText) -> (String, Ty) {
        use crate::shared_text::TEXT_DATA_OFFSET;
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {a}, null"));
        let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&isnull, &b_slow, &b_fast);
        self.start_block(&b_fast);
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load ptr, ptr {a}, align 8"));
        let (data, l) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{data} = getelementptr inbounds i8, ptr {head}, i64 {TEXT_DATA_OFFSET}"));
        self.ec(&format!("{l} = call i64 @_ar_text_box_len(ptr {head}, i64 -1)"));
        let lp = self.str_const(lit.as_bytes());
        let eq = self.fresh_reg();
        self.ec(&format!("{eq} = call i1 @_ar_bytes_eq(ptr {data}, i64 {l}, {lp}, i64 {})", lit.len()));
        let fast_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_slow);
        let (lv, lt) = self.gen_expr(&Expr::Str(lit.clone()));
        let lh = self.to_handle(&lv, lt);
        let c = self.emit_cond_binop(&BinOp::Eq, h, &lh);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i1 [ {eq}, %{fast_end} ], [ {c}, %{slow_end} ]"));
        if *op == BinOp::NotEq {
            let ne = self.fresh_reg();
            self.ec(&format!("{ne} = xor i1 {r}, true"));
            return (ne, Ty::Bool);
        }
        (r, Ty::Bool)
    }

    /// `s[i] == lit` / `!=`（`v` は `s[i]`・`s` はポインタで持つ `str` のローカル）: 先頭から添字の文字までが ASCII で範囲の内なら、その 1 バイトと
    /// リテラルを比べる（文字列を作らない・`@_ar_text_char_at`）。外れたら（負の添字・ASCII でない・範囲の外）`str_char_at` で 1 文字のハンドルを
    /// 作って今までの比べ（範囲の外の `IndexError` も今までどおり）。
    fn gen_char_index_eq_lit(&mut self, op: &BinOp, v: &Expr, lit: &crate::shared_text::SharedText) -> (String, Ty) {
        let (object, index) = self.str_index_of(v).expect("checked by the caller");
        let slot = self.str_slot_of(object).expect("checked by the caller");
        let (iv, it) = self.gen_expr(index);
        let i = self.to_i64(&iv, it);
        let k = self.reg;
        self.reg += 1;
        let (out, res) = (format!("%_tco{k}"), format!("%_tcr{k}"));
        self.ea(&format!("{out} = alloca ptr, align 8"));
        self.ea(&format!("{res} = alloca i1, align 1"));
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = call i1 @_ar_text_char_at(ptr {slot}, i64 {i}, ptr {out})"));
        let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_fast, &b_slow);
        self.start_block(&b_fast);
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr {out}"));
        let lp = self.str_const(lit.as_bytes());
        let eq = self.fresh_reg();
        self.ec(&format!("{eq} = call i1 @_ar_bytes_eq(ptr {p}, i64 1, {lp}, i64 {})", lit.len()));
        self.ec(&format!("store i1 {eq}, ptr {res}"));
        self.br(&b_done);
        self.start_block(&b_slow);
        let region = self.begin_fallback_region();
        let h = self.call_cb(CB_STR_CHAR_AT, &[format!("ptr {slot}"), format!("i64 {i}")]);
        let (lv, lt) = self.gen_expr(&Expr::Str(lit.clone()));
        let lh = self.to_handle(&lv, lt);
        let c = self.emit_cond_binop(&BinOp::Eq, &h, &lh);
        self.ec(&format!("store i1 {c}, ptr {res}"));
        self.end_fallback_region(region);
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load i1, ptr {res}"));
        if *op == BinOp::NotEq {
            let ne = self.fresh_reg();
            self.ec(&format!("{ne} = xor i1 {r}, true"));
            return (ne, Ty::Bool);
        }
        (r, Ty::Bool)
    }

    /// `e` が [`Self::text_view_of`] で読める名前か（コードは出さない）。
    pub(super) fn is_text_view(&self, e: &Expr) -> bool {
        ident_name(e).is_some_and(|n| self.char_views.contains_key(n)) || self.str_slot_of(e).is_some()
    }

    /// `int(a)`（`a` は [`Self::text_view_of`] の値）なら `@_ar_int_of_text` で数にする（読めなければ実行時の表の `int_of_text` がエラーにする・3-22 の ⅲ）。
    pub(super) fn gen_int_of_text(&mut self, a: &Expr) -> Option<String> {
        if !self.is_text_view(a) {
            return None;
        }
        let (p, l) = self.text_view_of(a)?;
        Some(self.call_int_of_text(&p, &l))
    }

    /// `len(c)`（`c` は文字の見るだけの値）は 1。
    pub(super) fn gen_char_view_len(&self, a: &Expr) -> Option<String> {
        ident_name(a).filter(|n| self.char_views.contains_key(*n)).map(|_| "1".to_string())
    }

    /// 連結の葉の文字の見るだけの値: 部分の種類 1（ポインタ・長さ）の 24 バイト。
    pub(super) fn char_view_part(&mut self, e: &Expr) -> Option<[String; 3]> {
        if !ident_name(e).is_some_and(|n| self.char_views.contains_key(n)) {
            return None;
        }
        let (p, l) = self.text_view_of(e)?;
        let pi = self.fresh_reg();
        self.ec(&format!("{pi} = ptrtoint ptr {p} to i64"));
        Some(["i64 1".to_string(), format!("i64 {pi}"), format!("i64 {l}")])
    }

    /// 文字の見るだけの値を値として読む所（安全網）: 文字列を作ってハンドルにする（`CB_MAKE_STR`）。
    pub(super) fn char_view_handle(&mut self, e: &Expr) -> Option<String> {
        if !ident_name(e).is_some_and(|n| self.char_views.contains_key(n)) {
            return None;
        }
        let (p, l) = self.text_view_of(e)?;
        let l32 = self.fresh_reg();
        self.ec(&format!("{l32} = trunc i64 {l} to i32"));
        Some(self.call_cb(CB_MAKE_STR, &[format!("ptr {p}"), format!("i32 {l32}")]))
    }

    /// `for target in iter`（`iter` の型が `str`）を文字の見るだけの値で回ってよいか: 本体での `target` の現れ方が全部、リテラルとの比べ・
    /// `int(target)`・`len(target)`・連結の葉で、`target` を書き換えず、入れ子の関数で使わない。
    pub(super) fn str_view_loop_ok(&self, target: &str, iter: &Expr, body: &[Stmt]) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated || self.value_ty(iter) != Some(T::Str) || super::gens::body_yields(body) {
            return false;
        }
        let mut ok = true;
        self.vscan_stmts(body, target, false, true, &mut ok);
        ok
    }

    /// `exempt`: ここの `raise e` / `return e` はループに入るごとに高々 1 回しか走らない（本体の中の `try` の内でない）。その式で `t` を値として
    /// 読むのは安全網（文字列・ハンドルを作る）で、回数が反復の数に比例しないので許す（3-21 の ⅳ）。
    pub(super) fn vscan_stmts(&self, body: &[Stmt], t: &str, nested: bool, exempt: bool, ok: &mut bool) {
        for st in body {
            if !*ok {
                return;
            }
            self.vscan_stmt(st, t, nested, exempt, ok);
        }
    }

    fn vscan_stmt(&self, stmt: &Stmt, t: &str, nested: bool, exempt: bool, ok: &mut bool) {
        crate::decl_names::each_declared_name(stmt, &mut |n, _, _| {
            if n == t {
                *ok = false;
            }
        });
        if exempt && !nested {
            if let Stmt::Raise { exc: Some(e), .. } | Stmt::Return(Some(e), _) = stmt {
                self.vscan_value_expr(e, t, ok);
                return;
            }
        }
        // `try` の内の `raise` は同じ反復の `except` が受けうる（反復ごとに走りうる）
        let exempt = exempt && !matches!(stmt, Stmt::Try { .. });
        // 文字列のリテラルのアームだけの `match t:`（3-24 の ⅹⅹⅰ）: 対象は中身を読む
        if let Stmt::Match { subject, arms, .. } = stmt {
            if !nested && ident_name(subject) == Some(t) && self.text_match_arms(subject, arms).is_some() {
                for a in arms {
                    self.vscan_stmts(&a.body, t, nested, exempt, ok);
                }
                return;
            }
        }
        // `s += c`: 連結の葉 1 つ（`s` が文字列でなければ、連結の低速パスが部分から値を作って今までの演算をする）
        if let Stmt::CompoundAssign { name, op: BinOp::Add, value, .. } = stmt {
            if !nested && name != t && ident_name(value) == Some(t) {
                return;
            }
        }
        crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.vscan_expr(e, t, nested, ok),
            StmtPart::Control(b) => self.vscan_stmts(b, t, nested, exempt, ok),
            StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) | StmtPart::TargetName(n) => {
                if n == t {
                    *ok = false;
                }
            }
            StmtPart::FnBody { body, .. } => self.vscan_stmts(body, t, true, false, ok),
            StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => {
                self.vscan_stmts(b, t, true, false, ok)
            }
            StmtPart::ModuleBody(_) => {}
        });
    }

    fn vscan_expr(&self, e: &Expr, t: &str, nested: bool, ok: &mut bool) {
        let is_t = |x: &Expr| ident_name(x) == Some(t);
        if !nested {
            match e {
                Expr::BinOp { op: BinOp::Eq | BinOp::NotEq, left, right, .. }
                    if (is_t(left) && matches!(**right, Expr::Str(_))) || (is_t(right) && matches!(**left, Expr::Str(_))) =>
                {
                    return;
                }
                Expr::Call { func, args, .. }
                    if matches!(ident_name(func), Some("int" | "len")) && matches!(args.as_slice(), [CallArg::Positional(a)] if is_t(a)) =>
                {
                    return;
                }
                Expr::BinOp { op: BinOp::Add, left, right, .. } if self.is_concat(left, right) => {
                    let mut leaves = Vec::new();
                    self.concat_leaves(e, &mut leaves);
                    for leaf in leaves {
                        if !is_t(leaf) {
                            self.vscan_expr(leaf, t, nested, ok);
                        }
                    }
                    return;
                }
                // 文字列のリテラルのアームだけの `match t ->T:`（3-24 の ⅹⅹⅰ）
                Expr::MatchExpr { subject, arms, .. } if is_t(subject) && self.text_match_arms(subject, arms).is_some() => {
                    for a in arms {
                        self.vscan_stmts(&a.body, t, nested, false, ok);
                    }
                    return;
                }
                // 文字列どうしの比べ・`in`（3-24 の ⅹⅹ・`text_cmp.rs`）: `t` の辺は中身を読む（容器の `in` は左辺だけ）
                Expr::BinOp { op, left, right, .. } if self.text_binop_shape(op, left, right).is_some() => {
                    let container = self.text_binop_shape(op, left, right) == Some(super::text_cmp::TextBin::Container);
                    if !is_t(left) {
                        self.vscan_expr(left, t, nested, ok);
                    }
                    if container || !is_t(right) {
                        self.vscan_expr(right, t, nested, ok);
                    }
                    return;
                }
                _ => {}
            }
        }
        if is_t(e) {
            *ok = false;
            return;
        }
        crate::expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => self.vscan_expr(x, t, nested, ok),
            SubPart::Body(b) => self.vscan_stmts(b, t, nested, false, ok),
            SubPart::ForTarget(n) => {
                if n == t {
                    *ok = false;
                }
            }
        });
    }

    /// 高々 1 回走る `raise e` / `return e` の式（[`Self::vscan_stmts`] の `exempt`）: `t` を値として読んでよい。式の中の本体（`for` 式など）は
    /// 今までどおり確かめる。
    fn vscan_value_expr(&self, e: &Expr, t: &str, ok: &mut bool) {
        if ident_name(e) == Some(t) {
            return;
        }
        crate::expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => self.vscan_value_expr(x, t, ok),
            SubPart::Body(b) => self.vscan_stmts(b, t, false, false, ok),
            SubPart::ForTarget(n) => {
                if n == t {
                    *ok = false;
                }
            }
        });
    }

    /// `for target in iter` を文字の見るだけの値で回る（このファイルの先頭）。`header` / `exit` はループの見出しと出口のブロック、`head` は
    /// 変数に入れた後・本体の前に出すコード。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_str_view_loop(
        &mut self,
        target: &str,
        iter: &Expr,
        body: &[Stmt],
        header: &str,
        exit: &str,
        head: &mut dyn FnMut(&mut Self),
    ) {
        use crate::shared_text::TEXT_DATA_OFFSET;
        // 回る文字列は一時領域が持つ（本体が元の変数を書き換えても、回るのは入ったときの値）
        let tmp = self.new_temp_owned_slot(ObjTy::Str);
        self.emit_str_into(&tmp, None, iter);
        let headp = self.fresh_reg();
        self.ec(&format!("{headp} = load ptr, ptr {tmp}"));
        let (data, n) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{data} = getelementptr inbounds i8, ptr {headp}, i64 {TEXT_DATA_OFFSET}"));
        // ボックスが空（エラーが積まれている）なら回らない
        self.ec(&format!("{n} = call i64 @_ar_text_box_len(ptr {headp}, i64 0)"));
        let k = self.reg;
        self.reg += 1;
        let (idx, pv, lv) = (format!("%_svi{k}"), format!("%_svp{k}"), format!("%_svl{k}"));
        self.ea(&format!("{idx} = alloca i64, align 8"));
        self.ea(&format!("{pv} = alloca ptr, align 8"));
        self.ea(&format!("{lv} = alloca i64, align 8"));
        self.ec(&format!("store i64 0, ptr {idx}"));
        let prev = self.char_views.insert(target.to_string(), (pv.clone(), lv.clone()));
        let pre_pos = self.loop_pre_pos();
        self.br(header);
        self.start_block(header);
        let i = self.fresh_reg();
        self.ec(&format!("{i} = load i64, ptr {idx}"));
        let more = self.fresh_reg();
        self.ec(&format!("{more} = icmp slt i64 {i}, {n}"));
        let body_blk = self.fresh_blk();
        self.br_cond(&more, &body_blk, exit);
        self.start_block(&body_blk);
        // 先頭のバイトから文字のバイト数（UTF-8: 0xxxxxxx 1・110xxxxx 2・1110xxxx 3・11110xxx 4）
        let (p, b, bz, w) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{p} = getelementptr inbounds i8, ptr {data}, i64 {i}"));
        self.ec(&format!("{b} = load i8, ptr {p}, align 1"));
        self.ec(&format!("{bz} = zext i8 {b} to i64"));
        let (lt80, lte0, ltf0, w3, w2) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{lt80} = icmp ult i64 {bz}, 128"));
        self.ec(&format!("{lte0} = icmp ult i64 {bz}, 224"));
        self.ec(&format!("{ltf0} = icmp ult i64 {bz}, 240"));
        self.ec(&format!("{w3} = select i1 {ltf0}, i64 3, i64 4"));
        self.ec(&format!("{w2} = select i1 {lte0}, i64 2, i64 {w3}"));
        self.ec(&format!("{w} = select i1 {lt80}, i64 1, i64 {w2}"));
        self.ec(&format!("store ptr {p}, ptr {pv}"));
        self.ec(&format!("store i64 {w}, ptr {lv}"));
        let next = self.fresh_reg();
        self.ec(&format!("{next} = add i64 {i}, {w}"));
        self.ec(&format!("store i64 {next}, ptr {idx}"));
        self.loop_lazy = true; // 見出しは積まない（3-14 の ⅶ）
        self.gen_loop_body(body, header, exit, pre_pos, head, |_| {});
        self.start_block(exit);
        match prev {
            Some(v) => self.char_views.insert(target.to_string(), v),
            None => self.char_views.remove(target),
        };
        self.release_temp_owned(&tmp);
    }

    /// `for target in iter`（`iter` の型が `list[str]`）を、ループ変数を借りた `str` の領域にして回ってよいか（このファイルの先頭）: 本体での
    /// `target` の現れ方が文字を回るループ（[`Self::str_view_loop_ok`]）と同じ形だけで、関数の中でまだ名前を持っていない。
    ///
    /// 例: `for x in xs: if len(x) == 2: ..`（`xs: list[str]`）
    pub(super) fn str_elem_loop_ok(&self, target: &str, iter: &Expr, body: &[Stmt]) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated || target == "_" || super::gens::body_yields(body) {
            return false;
        }
        if !matches!(self.static_type(iter), Some(T::ListOf(e)) if **e == T::Str) {
            return false;
        }
        // 同じ名前の外の変数（前の `for` の変数など）があれば従来の経路（名前の引き方を混ぜない）
        if self.is_local(target) || self.str_slots.contains_key(target) || self.char_views.contains_key(target) {
            return false;
        }
        let mut ok = true;
        self.vscan_stmts(body, target, false, true, &mut ok);
        ok
    }

    /// `for target in <list[str]>` を、ループ変数を借りた `str` の領域で回る（3-21 の ⅳ）。入口（`iter_begin_num` / `iter_begin_num_at` の種類
    /// [`ITER_KIND_STR`](crate::interpreter::value::ITER_KIND_STR)）が要素の文字列の参照を足してボックスのポインタを並べ（アリーナに積まない）、
    /// 反復ごとに次のボックスのポインタを領域へ写す（参照カウントは足さない・並びはループを抜けて `drop_iter_scope` が捨てるまで要素を生かす）。
    /// 領域はポインタで受け取る `str` の仮引数と同じく [`GenCtx::str_slots`] に載せるので、`len(x)`・リテラルとの比べ・`int(x)`・連結の葉は
    /// 中身を読み、ほかの所（安全網）は `str_slot_handle` でハンドルにする。`ih` は反復対象のハンドル、`slot_addr` はスロットのポインタで入るときのスロット。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_str_elem_loop(
        &mut self,
        target: &str,
        ih: &str,
        slot_addr: Option<&str>,
        body: &[Stmt],
        header: &str,
        exit: &str,
        ctx: &Option<BlockCtx>,
        head: &mut dyn FnMut(&mut Self),
        hoisted: Option<&super::num::NumForLoop>,
    ) {
        // 入口で作った並び（3-24 の ⅹⅶ・`text_runs.rs`）は番号の領域だけ新しくして回り、抜けても捨てない
        let fl = match hoisted {
            Some(h) => self.reuse_run(h),
            None => self.emit_text_for_begin(ih, slot_addr),
        };
        let slot = format!("%_sel{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca ptr, align 8"));
        let fuse = self.new_loop_fuse_slot();
        let pre_pos = self.loop_pre_pos();
        self.br(header);
        self.start_block(header);
        // ボックスのポインタを `i64` として読み、領域へそのまま写す
        self.emit_run_next(&fl, &fuse, &[(&slot, Ty::Int)], exit);
        self.str_slots.insert(target.to_string(), slot);
        self.push_for_ctx(ctx);
        self.loop_fuse_slot = Some(fuse);
        self.loop_lazy = true; // 見出しは積まない（3-14 の ⅶ）
        self.gen_loop_body(body, header, exit, pre_pos, head, |_| {});
        self.pop_for_ctx(ctx);
        self.start_block(exit);
        self.str_slots.remove(target);
        if hoisted.is_none() {
            self.drop_iter_scope(&fl.iter_al);
        }
    }
}
