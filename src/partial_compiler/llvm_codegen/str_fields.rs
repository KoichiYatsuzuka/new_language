// llvm_codegen/str_fields.rs — `str` の欄へ番地で書く（object_memory_plan.md 3-21 の ⅲ）。
//
// `obj.f = <連結>` と `obj.f += <str の式>`（`obj` は名前・`f` は欄を持つクラスの `mut` の `str` の欄・`SlotKind::Str`）を、値のハンドルを
// 作らずに欄へ書く:
// 1. 値の連結の部分（`ArTextPart`）を左から評価する（`concat_parts_ir_with`・利用者のコードはここで全部動く）
// 2. 受け手のハンドルから塊の番地を得て（`emit_block_ptr`）、書いてよいか確かめる（塊が表のとおり・不変の印が倒れている・欄の初期化の印が
//    立っている・誰も借りていない。`emit_direct_write` と同じ）
// 3. 速い道: 欄そのものを置き場として field 149 / 150 `str_concat_into` が結果を書く（前の値は手放す）。`obj.f += r` と
//    `obj.f = obj.f + <動かない葉>` は先頭の部分が欄そのもので、箱を持つのが欄だけで余白があれば書き足す（D-11）
// 4. 外れた道: 今までどおり連結のハンドル（`CB_STR_CONCAT(_AT)`）を作り、書き込みの IC（`CB_ASSIGN_ATTR(_FRESH)`）で書く
//
// 評価の順は今までの道と同じ: 値（`+=` は右辺）→ 受け手 → （`+=` は）欄の読み → 書き込み。`obj.f = obj.f + ..` の先頭の欄の読みを
// コールバックが行うのは、後ろの葉が利用者のコードを動かさないときだけ（`concat_parts_ir_with` の決まり）。
// リテラルの値 `obj.f = "lit"`（3-21 の ⅹ）は、速い道で欄を置き場として実行時の表の `CB_STR_LIT_INTO` が箇所ごとの箱を置く（使い回す・
// 外れた道は今までの `CB_MAKE_STR_IC` と書き込みの IC）。
// 外す形: 連結でもリテラルでもない値（呼び出しの結果などはハンドルで、部分にしても書くたびにコールバックが増えるだけ）・番地で持つローカルの
// 受け手（3-10 の ⅱ・受け手を評価するとハンドルにする）。

use crate::ast::{BinOp, Expr};
use crate::interpreter::value::SlotKind;
use crate::type_check::InferredType as T;

use super::*;

impl<'a> GenCtx<'a> {
    /// `object.attr = value`（`aug` なら `object.attr += value`）を `str` の欄へ番地で書く。出したら `true`、当てはまらなければ何も出さずに
    /// `false`（呼ぶ側が今までの道を使う）。
    ///
    /// 例: `b.label = b.label + "!"`・`self.log += "x" + str(i)`
    pub(super) fn gen_str_field_assign(&mut self, object: &Expr, attr: &str, value: &Expr, aug: bool) -> bool {
        let Some((class, offset)) = self.str_field_target(object, attr, value, aug) else { return false };
        if let (false, Expr::Str(t)) = (aug, value) {
            self.gen_str_field_lit(object, &class, offset, attr, t.as_bytes());
            return true;
        }
        let cp = self.concat_parts_ir_with(value, false);
        let (ov, ot) = self.gen_expr(object);
        let oh = self.to_handle(&ov, ot);
        let p = self.emit_block_ptr(&class, &oh).expect("`str_field_target` checked the class table");
        let (idx, _) = self.ref_slot_field(&class, attr, SlotKind::Str).expect("`str_field_target` checked the slot");
        let ok = self.str_field_writable(&p, idx);
        let (bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &bfast, &bslow);

        // 速い道: 欄を置き場として結果を書く
        self.start_block(&bfast);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        let mut parts = cp.parts.clone();
        if aug {
            // 先頭の部分は欄そのもの（初期化の印を確かめたので箱は空でない・部分の種類 4）
            let ai = self.fresh_reg();
            self.ec(&format!("{ai} = ptrtoint ptr {fp} to i64"));
            parts.insert(0, ["i64 4".to_string(), format!("i64 {ai}"), "i64 0".to_string()]);
        }
        let fast = super::expr::ConcatParts { parts, lens: Vec::new(), slot_parts: cp.slot_parts, has_handles: cp.has_handles };
        let arr = self.spill_text_parts(&fast);
        let cb = if cp.has_handles { CB_STR_CONCAT_INTO_H } else { CB_STR_CONCAT_INTO };
        self.call_cb(cb, &[format!("ptr {fp}"), arr, format!("i32 {}", fast.parts.len())]);
        self.br(&bdone);

        // 外れた道: 今までの連結と書き込み
        self.start_block(&bslow);
        let first = aug.then(|| self.emit_attr_read(&oh, attr, None).0);
        let res = self.emit_concat_call(first.as_deref(), &cp);
        self.emit_attr_assign(&oh, attr, &res);
        self.br(&bdone);

        self.start_block(&bdone);
        true
    }

    /// `object.attr = "<リテラル>"`（[`Self::gen_str_field_assign`] の形・中身 `bytes`）: 受け手の塊を確かめ、速い道は欄を置き場として
    /// `CB_STR_LIT_INTO` が箇所ごとの箱を置く。外れた道は今までのリテラルのハンドル（`CB_MAKE_STR_IC`）と書き込みの IC。
    fn gen_str_field_lit(&mut self, object: &Expr, class: &str, offset: usize, attr: &str, bytes: &[u8]) {
        let (ov, ot) = self.gen_expr(object);
        let oh = self.to_handle(&ov, ot);
        let p = self.emit_block_ptr(class, &oh).expect("`str_field_target` checked the class table");
        let (idx, _) = self.ref_slot_field(class, attr, SlotKind::Str).expect("`str_field_target` checked the slot");
        let ok = self.str_field_writable(&p, idx);
        let (bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &bfast, &bslow);
        self.start_block(&bfast);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        self.emit_str_lit_into(&fp, bytes);
        self.br(&bdone);
        self.start_block(&bslow);
        let ptr = self.str_const(bytes);
        let cell = self.ic_cell();
        let vh = self.call_cb(CB_MAKE_STR_IC, &[cell, ptr, format!("i32 {}", bytes.len())]);
        self.emit_attr_assign(&oh, attr, &vh);
        self.br(&bdone);
        self.start_block(&bdone);
    }

    /// [`Self::gen_str_field_assign`] が出せる形なら (受け手のクラス, 欄の位置〔バイト〕)。
    fn str_field_target(&self, object: &Expr, attr: &str, value: &Expr, aug: bool) -> Option<(String, usize)> {
        if self.typed_mode || self.blk_mode || self.terminated || self.blk_self.is_some() || ident_name(object).is_none() {
            return None;
        }
        if self.addr_local_of(object).is_some() || self.value_ty(value) != Some(T::Str) {
            return None;
        }
        // `=` は連結とリテラルの値だけ（呼び出しの結果は今までの道が速い）
        let concat = matches!(value, Expr::BinOp { op: BinOp::Add, left, right, .. } if self.is_concat(left, right))
            || matches!(value, Expr::Str(_));
        if !aug && !concat {
            return None;
        }
        // 注釈で決めた受け手（`guarded`）も同じ: 塊を取るコールバック（`CB_INST_BLOCK`）がクラスの記述を確かめ、外れたら空を返して外れた道へ
        // 回る（3-21 の ⅴ・以前は外していた）
        let recv = self.receiver_class(object)?;
        let sc = self.slot_classes.get(&recv.class).filter(|sc| sc.all_public)?;
        let (idx, offset) = self.ref_slot_field(&recv.class, attr, SlotKind::Str)?;
        if !sc.fields[idx].1 {
            return None; // `let` の欄（今までの道が誤りにする）
        }
        self.has_direct_table(&recv.class).then_some((recv.class, offset))
    }

    /// 塊 `p`（空なら表のとおりでない）の `idx` 番目の欄へ書いてよいかの `i1`: 塊があり、不変の印が倒れ、欄の初期化の印が立ち、誰も
    /// 借りておらず、共有中でない（共有中のインスタンスへ入れる値には共有中の印を立てる必要があり、それは今までの道の
    /// `InstWriteGuard` が立てる・3-21 の ⅸ で直した。以前は数の欄と同じ確かめで、共有中の親へ印の無い `str` を書いていた）。
    fn str_field_writable(&mut self, p: &str, idx: usize) -> String {
        use crate::interpreter::value::block;
        let (bchk, bdone) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {p}, null"));
        self.br_cond(&isnull, &bdone, &bchk);
        self.start_block(&bchk);
        let flp = self.block_flags_ptr(p);
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        let need = block::init_bit(idx);
        let bits = self.fresh_reg();
        // LLVM の整数の定数は符号つきの 10 進で書く
        self.ec(&format!("{bits} = and i64 {head}, {}", (block::IMMUTABLE | need) as i64));
        let open = self.fresh_reg();
        self.ec(&format!("{open} = icmp eq i64 {bits}, {}", need as i64));
        let free = self.emit_unshared_free(p);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {open}, {free}"));
        let chk_end = self.cur_blk.clone();
        self.br(&bdone);
        self.start_block(&bdone);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i1 [ false, %{from} ], [ {ok}, %{chk_end} ]"));
        r
    }
}
