// llvm_codegen/expr/ops.rs — 二項演算・論理演算の生成と型の特殊化。

use super::*;

impl<'a> GenCtx<'a> {
    pub(in crate::partial_compiler::llvm_codegen) fn gen_binop(&mut self, expr: &Expr, op: &BinOp, left: &Expr, right: &Expr) -> (String, Ty) {
        // Short-circuit and/or
        match op {
            BinOp::And | BinOp::Or => {
                let (l, lt) = self.gen_expr(left);
                // 左辺がネイティブの真偽値（`i1`）なら、そのまま分岐に使う（4-3）
                if lt == Ty::Bool {
                    return self.gen_bool_logic(matches!(op, BinOp::And), &l, right);
                }
                return self.gen_logic_handle(matches!(op, BinOp::And), &l, lt, right);
            }
            _ => {}
        }

        let (l, lt) = self.gen_expr(left);
        let (r, rt) = self.gen_expr(right);
        // 片方でもハンドルで、数の演算に落ちない比較・`in` は、真偽を箱で受けない（2-11）
        if (lt == Ty::Handle || rt == Ty::Handle) && self.bool_result_is_sound(expr, op, left, right) {
            if let Some([(l, lt), (r, rt)]) = self.unbox_operands(op, &l, lt, &r, rt) {
                return self.specialize_binop(op, &l, lt, &r, rt);
            }
            let lh = self.to_handle(&l, lt);
            let rh = self.to_handle(&r, rt);
            return (self.emit_cond_binop(op, &lh, &rh), Ty::Bool);
        }
        self.specialize_binop(op, &l, lt, &r, rt)
    }

    /// 左辺が `i1` の `and` / `or`（4-3）。短絡の順は変えない（`and` は左辺が偽なら右辺を評価しない・`or` は真なら）。
    /// 結果は Python と同じく「決めた側の値」で、右辺も `i1` なら `i1`（`CB_IS_TRUTHY` の往復なし）、
    /// 右辺がほかの型ならハンドル（左辺の `i1` は `select` でハンドルにする）。
    /// ⚠ 以前は左辺を箱に入れて `CB_IS_TRUTHY` で開け、結果もハンドルで返していた（`if a < b and c < d:` で往復 3 回）。
    fn gen_bool_logic(&mut self, is_and: bool, l: &str, right: &Expr) -> (String, Ty) {
        let rblk = self.fresh_blk();
        let mblk = self.fresh_blk();
        let tag = if is_and { "and" } else { "or" };
        let slot_b = format!("%_{tag}_b{}", self.blk);
        let slot_h = format!("%_{tag}_h{}", self.blk);
        self.blk += 1;
        self.ea(&format!("{slot_b} = alloca i1, align 1"));
        self.ea(&format!("{slot_h} = alloca i64, align 8"));
        self.ec(&format!("store i1 {l}, ptr {slot_b}"));
        let lh = self.to_handle(l, Ty::Bool);
        self.ec(&format!("store i64 {lh}, ptr {slot_h}"));
        if is_and {
            self.br_cond(l, &rblk, &mblk);
        } else {
            self.br_cond(l, &mblk, &rblk);
        }
        self.start_block(&rblk);
        let (r, rt) = self.gen_expr(right);
        if rt == Ty::Bool {
            self.ec(&format!("store i1 {r}, ptr {slot_b}"));
        } else {
            let rh = self.to_handle(&r, rt);
            self.ec(&format!("store i64 {rh}, ptr {slot_h}"));
        }
        self.br(&mblk);
        self.start_block(&mblk);
        let res = self.fresh_reg();
        if rt == Ty::Bool {
            self.ec(&format!("{res} = load i1, ptr {slot_b}"));
            (res, Ty::Bool)
        } else {
            self.ec(&format!("{res} = load i64, ptr {slot_h}"));
            (res, Ty::Handle)
        }
    }

    /// 左辺が `i1` でない `and` / `or`: 左辺をハンドルにして `CB_IS_TRUTHY` で判定し、結果はハンドル（今までどおり）。
    fn gen_logic_handle(&mut self, is_and: bool, l: &str, lt: Ty, right: &Expr) -> (String, Ty) {
        match is_and {
            true => {
                let lh   = self.to_handle(l, lt);
                let lc   = self.to_cond(&lh, Ty::Handle);
                let rblk = self.fresh_blk();
                let mblk = self.fresh_blk();
                let res_al = format!("%_and_res{}", self.blk);
                self.blk += 1;
                self.alloca_buf.push_str(&format!("  {res_al} = alloca i64, align 8\n"));
                // store lh into res before branch
                self.ec(&format!("store i64 {lh}, ptr {res_al}"));
                self.br_cond(&lc, &rblk, &mblk);
                self.start_block(&rblk);
                let (r2, r2t) = self.gen_expr(right);
                let rh = self.to_handle(&r2, r2t);
                self.ec(&format!("store i64 {rh}, ptr {res_al}"));
                self.br(&mblk);
                self.start_block(&mblk);
                let result = self.fresh_reg();
                self.ec(&format!("{result} = load i64, ptr {res_al}"));
                (result, Ty::Handle)
            }
            false => {
                let lh   = self.to_handle(l, lt);
                let lc   = self.to_cond(&lh, Ty::Handle);
                let rblk = self.fresh_blk();
                let mblk = self.fresh_blk();
                let res_al = format!("%_or_res{}", self.blk);
                self.blk += 1;
                self.alloca_buf.push_str(&format!("  {res_al} = alloca i64, align 8\n"));
                self.ec(&format!("store i64 {lh}, ptr {res_al}"));
                self.br_cond(&lc, &mblk, &rblk); // if truthy, skip right
                self.start_block(&rblk);
                let (r2, r2t) = self.gen_expr(right);
                let rh = self.to_handle(&r2, r2t);
                self.ec(&format!("store i64 {rh}, ptr {res_al}"));
                self.br(&mblk);
                self.start_block(&mblk);
                let result = self.fresh_reg();
                self.ec(&format!("{result} = load i64, ptr {res_al}"));
                (result, Ty::Handle)
            }
        }
    }

    /// 割る数 `r` が 0 なら `ZeroDivisionError` を出して戻る検査（known_bugs.md #43）。0 でないリテラルなら何も出さない。
    ///
    /// 0 だったら、typed 変種は `ErrSlot` へ書いて `ret i32 1`、ほかは `CB_ZERO_DIV` で誤りを積み、`raise` と同じくすぐ戻る
    /// （`fail_sites` を数えるので、直接呼んだ側も `check_exc_after_call` で戻る）。番地で呼ぶ変種（`blk_mode`）は
    /// コールバックを持てないので捨てられる。
    /// ⚠ 以前は検査が無く、`int` の `//` / `%` は CPU の例外で**プロセスごと落ち**、`int / int` は `inf`、`float` の `//` / `%` は `nan` になった。
    fn emit_zero_guard(&mut self, r: &str, ty: Ty, kind: i32) {
        // `fmt_float` の形（`2.0` / `1e+300`）か整数のリテラル。レジスタ（`%..`）は parse に失敗する
        let literal = match ty {
            Ty::Float => r.parse::<f64>().ok().map(|v| v != 0.0),
            _ => r.parse::<i64>().ok().map(|v| v != 0),
        };
        if literal == Some(true) {
            return;
        }
        let bad_c = self.fresh_reg();
        match ty {
            Ty::Float => self.ec(&format!("{bad_c} = fcmp oeq double {r}, 0.0")),
            _ => self.ec(&format!("{bad_c} = icmp eq i64 {r}, 0")),
        }
        let (bad, ok) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&bad_c, &bad, &ok);
        self.start_block(&bad);
        if self.typed_mode {
            let msg = crate::interpreter::ops::ZERO_DIV_MESSAGES[kind as usize];
            self.emit_typed_error_return("ZeroDivisionError", msg);
        } else {
            self.call_cb(CB_ZERO_DIV, &[format!("i32 {kind}")]);
            self.fail_sites += 1;
            self.emit_exception_return();
        }
        self.start_block(&ok);
    }

    pub(in crate::partial_compiler::llvm_codegen) fn specialize_binop(&mut self, op: &BinOp, l: &str, lt: Ty, r: &str, rt: Ty) -> (String, Ty) {
        // If either side is a handle: 両方とも数と言えるなら取り出してネイティブの演算（2-10）、ほかは cb_binop.
        if lt == Ty::Handle || rt == Ty::Handle {
            if let Some([(l, lt), (r, rt)]) = self.unbox_operands(op, l, lt, r, rt) {
                return self.specialize_binop(op, &l, lt, &r, rt);
            }
            let op_code = binop_code(op);
            let lh = self.to_handle(l, lt);
            let rh = self.to_handle(r, rt);
            let res = self.call_cb(CB_BINOP, &[format!("i32 {op_code}"), format!("i64 {lh}"), format!("i64 {rh}")]);
            return (res, Ty::Handle);
        }

        // Promote mixed Int/Float → Float
        let (l_s, r_s, nt): (String, String, Ty) = match (lt, rt) {
            (Ty::Int, Ty::Float) => {
                let lf = self.to_f64(l, lt); (lf, r.to_string(), Ty::Float)
            }
            (Ty::Float, Ty::Int) => {
                let rf = self.to_f64(r, rt); (l.to_string(), rf, Ty::Float)
            }
            _ => (l.to_string(), r.to_string(), lt),
        };
        let (l, r) = (l_s.as_str(), r_s.as_str());

        match (op, nt) {
            (BinOp::Add, Ty::Int)  => { let res = self.fresh_reg(); self.ec(&format!("{res} = add i64 {l}, {r}")); (res, Ty::Int) }
            (BinOp::Sub, Ty::Int)  => { let res = self.fresh_reg(); self.ec(&format!("{res} = sub i64 {l}, {r}")); (res, Ty::Int) }
            (BinOp::Mul, Ty::Int)  => { let res = self.fresh_reg(); self.ec(&format!("{res} = mul i64 {l}, {r}")); (res, Ty::Int) }
            (BinOp::Div, Ty::Int)  => {
                self.emit_zero_guard(r, Ty::Int, 0);
                let lf = self.to_f64(l, Ty::Int);
                let rf = self.to_f64(r, Ty::Int);
                let res = self.fresh_reg();
                self.ec(&format!("{res} = fdiv double {lf}, {rf}"));
                (res, Ty::Float)
            }
            (BinOp::FloorDiv, Ty::Int) => {
                self.emit_zero_guard(r, Ty::Int, 1);
                let res = self.fresh_reg();
                self.ec(&format!("{res} = call i64 @_tl_idiv(i64 {l}, i64 {r})"));
                (res, Ty::Int)
            }
            (BinOp::Mod, Ty::Int) => {
                self.emit_zero_guard(r, Ty::Int, 2);
                let res = self.fresh_reg();
                self.ec(&format!("{res} = call i64 @_tl_imod(i64 {l}, i64 {r})"));
                (res, Ty::Int)
            }
            (BinOp::BitAnd, Ty::Int) => { let res = self.fresh_reg(); self.ec(&format!("{res} = and i64 {l}, {r}")); (res, Ty::Int) }
            (BinOp::BitOr,  Ty::Int) => { let res = self.fresh_reg(); self.ec(&format!("{res} = or i64 {l}, {r}")); (res, Ty::Int) }
            (BinOp::BitXor, Ty::Int) => { let res = self.fresh_reg(); self.ec(&format!("{res} = xor i64 {l}, {r}")); (res, Ty::Int) }
            // シフトの量は VM と同じく下位 6 bit（`i64` の `<<` / `>>`・LLVM は 64 以上の量の結果を決めていない）
            (BinOp::LShift | BinOp::RShift, Ty::Int) => {
                let amount = self.fresh_reg();
                self.ec(&format!("{amount} = and i64 {r}, 63"));
                let res = self.fresh_reg();
                let ins = if matches!(op, BinOp::LShift) { "shl" } else { "ashr" };
                self.ec(&format!("{res} = {ins} i64 {l}, {amount}"));
                (res, Ty::Int)
            }

            (BinOp::Add, Ty::Float) => { let res = self.fresh_reg(); self.ec(&format!("{res} = fadd double {l}, {r}")); (res, Ty::Float) }
            (BinOp::Sub, Ty::Float) => { let res = self.fresh_reg(); self.ec(&format!("{res} = fsub double {l}, {r}")); (res, Ty::Float) }
            (BinOp::Mul, Ty::Float) => { let res = self.fresh_reg(); self.ec(&format!("{res} = fmul double {l}, {r}")); (res, Ty::Float) }
            (BinOp::Div, Ty::Float) => { let res = self.fresh_reg(); self.ec(&format!("{res} = fdiv double {l}, {r}")); (res, Ty::Float) }
            // ⚠ CPython の `_float_div_mod` と同じ手順（`fmod` で余りを出し、符号を割る数へ合わせる）。
            //   以前は `floor(a/b)` / `a - floor(a/b)*b` で、`a/b` の丸めを拾って端でずれていた
            //   （`0.1 % 0.01` が `0.0`・`-1.0 % inf` が `nan`）。インタープリタの `ops::py_float_div_mod` と同じ式。
            // ゼロ除算はインタープリタと同じ `ZeroDivisionError`（known_bugs.md #43）。`float / float` の 0 は inf / nan（同じ）。
            (BinOp::FloorDiv, Ty::Float) => {
                self.emit_zero_guard(r, Ty::Float, 3);
                let res = self.fresh_reg();
                self.ec(&format!("{res} = call double @_tl_ffloordiv(double {l}, double {r})"));
                (res, Ty::Float)
            }
            (BinOp::Mod, Ty::Float) => {
                self.emit_zero_guard(r, Ty::Float, 4);
                let res = self.fresh_reg();
                self.ec(&format!("{res} = call double @_tl_fmod(double {l}, double {r})"));
                (res, Ty::Float)
            }
            (BinOp::Pow, Ty::Float) => {
                let res = self.fresh_reg();
                self.ec(&format!("{res} = call double @llvm.pow.f64(double {l}, double {r})"));
                (res, Ty::Float)
            }

            // Comparisons (work for both Int and Float)
            (BinOp::Eq,    Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp eq  i64 {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::NotEq, Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp ne  i64 {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::Lt,    Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp slt i64 {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::LtEq,  Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp sle i64 {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::Gt,    Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp sgt i64 {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::GtEq,  Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp sge i64 {l}, {r}")); (r2, Ty::Bool) }

            (BinOp::Eq,    Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp oeq double {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::NotEq, Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp une double {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::Lt,    Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp olt double {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::LtEq,  Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp ole double {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::Gt,    Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp ogt double {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::GtEq,  Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp oge double {l}, {r}")); (r2, Ty::Bool) }

            _ => {
                // Fall back to cb_binop for anything not directly lowered
                let op_code = binop_code(op);
                let lh  = self.to_handle(l, nt);
                let rh  = self.to_handle(r, nt);
                let res = self.call_cb(CB_BINOP, &[format!("i32 {op_code}"), format!("i64 {lh}"), format!("i64 {rh}")]);
                (res, Ty::Handle)
            }
        }
    }
}
