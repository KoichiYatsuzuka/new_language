// llvm_codegen/text_repeat.rs — `str * int` を一時の `str` の領域へ書く（object_memory_plan.md 3-24 の ⅹⅹⅱ）。
//
// 連結の葉の `"x" * k` / `k * s`（文字列の辺の静的な型が `str`・数の辺が `int`）は、今まで汎用の演算（`CB_BINOP`）でハンドルを作り、連結が
// ハンドルの部分として受けていた（`CB_STR_CONCAT_INTO_H` / `CB_STR_CONCAT`）。ここでは結果を一時領域へ書き（[`repeat_helper`] の
// `@_ar_str_repeat_into`・ボックスは `@_ar_text_new`）、連結へ領域のポインタの部分（種類 4）として渡す（`expr/ops.rs` の `concat_parts_ir_with`）。
// - 文字列の辺の中身は `text_cmp.rs` の [`GenCtx::text_operand`]（リテラル・見るだけの値・ポインタで持つ領域・ハンドルは借りる）
// - 評価の順は書いた順（`k * s` は数が先）
// - 結果が 4 GiB 以上（掛け算のあふれも）なら今までの演算（`CB_MAKE_STR` で文字列の辺を作り直して `CB_BINOP`）で作り、領域へ書く
//   （`str_concat_into_h`）。負の回数は空の文字列（CPython と同じ）

use crate::ast::{BinOp, Expr};
use crate::type_check::InferredType as T;

use super::*;

impl GenCtx<'_> {
    /// `e` が `str * int` / `int * str` なら (文字列の辺, 数の辺, 文字列が左か)（コードは出さない）。
    pub(super) fn str_repeat_of<'e>(&self, e: &'e Expr) -> Option<(&'e Expr, &'e Expr, bool)> {
        let Expr::BinOp { op: BinOp::Mul, left, right, .. } = e else { return None };
        if self.typed_mode || self.blk_mode {
            return None;
        }
        let is_str = |x: &Expr| matches!(x, Expr::Str(_)) || self.value_ty(x) == Some(T::Str);
        let is_int = |x: &Expr| matches!(x, Expr::Int(_)) || self.value_ty(x) == Some(T::Int);
        if is_str(left) && is_int(right) {
            return Some((left, right, true));
        }
        if is_int(left) && is_str(right) {
            return Some((right, left, false));
        }
        None
    }

    /// 一時領域 `slot`（空）へ `e`（[`Self::str_repeat_of`] の形）の結果を書く。当てはまらなければ何も出さずに `false`。
    pub(super) fn emit_str_repeat_into(&mut self, slot: &str, e: &Expr) -> bool {
        if self.terminated {
            return false;
        }
        let Some((text, count, text_first)) = self.str_repeat_of(e) else { return false };
        let mut temps: Vec<String> = Vec::new();
        let gen_count = |s: &mut Self| {
            let (v, vt) = s.gen_expr(count);
            s.to_i64(&v, vt)
        };
        let ((p, len), k) = if text_first {
            let t = self.text_operand(text, &mut temps);
            (t, gen_count(self))
        } else {
            let k = gen_count(self);
            (self.text_operand(text, &mut temps), k)
        };
        self.note_cb_use(CB_TEXT_ALLOC);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = call i1 @_ar_str_repeat_into(ptr {slot}, ptr {p}, i64 {len}, i64 {k})"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &b_done, &b_slow);
        self.start_block(&b_slow);
        // 大きすぎる結果: 今までの演算（同じエラー）
        let l32 = self.fresh_reg();
        self.ec(&format!("{l32} = trunc i64 {len} to i32"));
        let th = self.call_cb(CB_MAKE_STR, &[format!("ptr {p}"), format!("i32 {l32}")]);
        let kh = self.to_handle(&k, Ty::Int);
        let (lh, rh) = if text_first { (th, kh) } else { (kh, th) };
        let h = self.call_cb(CB_BINOP, &[format!("i32 {}", binop_code(&BinOp::Mul)), format!("i64 {lh}"), format!("i64 {rh}")]);
        self.emit_handle_into_slot(slot, &h);
        self.br(&b_done);
        self.start_block(&b_done);
        for t in &temps {
            self.release_temp_owned(t);
        }
        true
    }
}

/// 本体 `fn_defs` が `@_ar_str_repeat_into` を使えばその定義（`@_ar_text_new` を使う・[`super::text_ops`] より先に足すこと）。
///
/// `@_ar_str_repeat_into(ptr 領域, ptr 中身, i64 長さ, i64 回数) -> i1`: 中身を回数だけ並べた新しいボックスを空の領域へ置いて真。長さが負（空の
/// 領域・エラーが積まれている）なら何もせず真。結果が 4 GiB 以上なら何もせず偽（呼ぶ側が今までの演算で作る）。
pub(super) fn repeat_helper(fn_defs: &str) -> String {
    use crate::shared_text::{TEXT_DATA_OFFSET, TEXT_HEAD_OFFSET, TEXT_USED_OFFSET};
    if !fn_defs.contains("@_ar_str_repeat_into(") {
        return String::new();
    }
    let max_capacity = u32::MAX;
    format!(
        "
declare {{ i64, i1 }} @llvm.umul.with.overflow.i64(i64, i64)

; `str * int` を空の `str` の領域へ書く（object_memory_plan.md 3-24 の ⅹⅹⅱ）
define internal i1 @_ar_str_repeat_into(ptr %slot, ptr %src, i64 %len, i64 %k) {{
entry:
  %lneg = icmp slt i64 %len, 0
  br i1 %lneg, label %yes, label %chk
chk:
  %kneg = icmp slt i64 %k, 0
  %lz = icmp eq i64 %len, 0
  %none = or i1 %kneg, %lz
  %kk = select i1 %none, i64 0, i64 %k
  %m = call {{ i64, i1 }} @llvm.umul.with.overflow.i64(i64 %len, i64 %kk)
  %tot = extractvalue {{ i64, i1 }} %m, 0
  %o = extractvalue {{ i64, i1 }} %m, 1
  %big = icmp ugt i64 %tot, {max_capacity}
  %bad = or i1 %o, %big
  br i1 %bad, label %no, label %alloc
alloc:
  %nb = call ptr @_ar_text_new(i64 %tot)
  %nd = getelementptr inbounds i8, ptr %nb, i64 {TEXT_DATA_OFFSET}
  br label %outer
outer:
  %i = phi i64 [ 0, %alloc ], [ %i1, %copied ]
  %more = icmp ult i64 %i, %kk
  br i1 %more, label %start, label %fin
start:
  %off = mul i64 %i, %len
  %dst = getelementptr inbounds i8, ptr %nd, i64 %off
  br label %copy
copy:
  %j = phi i64 [ 0, %start ], [ %j1, %copy ]
  %sp = getelementptr inbounds i8, ptr %src, i64 %j
  %dp = getelementptr inbounds i8, ptr %dst, i64 %j
  %b = load i8, ptr %sp, align 1
  store i8 %b, ptr %dp, align 1
  %j1 = add i64 %j, 1
  %cmore = icmp ult i64 %j1, %len
  br i1 %cmore, label %copy, label %copied
copied:
  %i1 = add i64 %i, 1
  br label %outer
fin:
  %up = getelementptr inbounds i8, ptr %nb, i64 {TEXT_USED_OFFSET}
  %t32 = trunc i64 %tot to i32
  store i32 %t32, ptr %up, align 4
  %hp = getelementptr inbounds i8, ptr %slot, i64 {TEXT_HEAD_OFFSET}
  store ptr %nb, ptr %hp, align 8
  ret i1 true
yes:
  ret i1 true
no:
  ret i1 false
}}
"
    )
}
