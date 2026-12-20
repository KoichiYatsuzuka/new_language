// llvm_codegen/expr/len_of.rs — `len(..)` を、文字列を作らずに数える経路（object_memory_plan.md 3-1 の ⅴ の ⑤）。
//
// - `len(a + "#" + str(n))`（文字列の連結の連なり）: 部分ごとの文字数を足す（リテラルはコンパイル時・`str(n)` の `int` は桁数・
//   `str` のスロットはスロットの中身を数える）。連結の文字列は作らない
// - `len(x.f)`（`str` のスロット）: スロットの中身を数える
// - `len(f(..))` / `len(x.m(..))`（`str` を返すこのモジュールの関数・メソッドで、`$len` の変種を持つもの・`len_variant.rs`）:
//   変種を呼ぶ（変種は `return e` で `len(e)` を返す）
// - `len(x)`（`x` がこのモジュールのクラスのインスタンスで、`__len__` をコンパイルしたもの）: `__len__` を直接呼ぶ（3-21 の ⅶ）
// - ほか: 今までどおり値を作って `CB_LEN`
//
// 文字数は Python と同じ（コードポイントの数）。数え方は UTF-8 の続きのバイト（`10xxxxxx`）でないバイトの数（`@_ar_text_len`）。

use super::*;
use super::ops::PartLen;
use super::super::len_variant::LEN_SUFFIX;

impl<'a> GenCtx<'a> {
    /// `len(a)` の値（生の `i64`）を出す。[`Self::gen_conversion`] の `len` と、`$len` の変種の `return` が使う。
    /// 例: `len(self.name + "#" + str(self.hits))` は `@_ar_text_len` と `@_ar_int_len` と定数の和になり、コールバックを呼ばない。
    pub(in crate::partial_compiler::llvm_codegen) fn gen_len_of(&mut self, a: &Expr) -> String {
        if !self.typed_mode && !self.blk_mode && !self.terminated {
            // ポインタで持つ数の `list`（3-11 の ⅰ）
            if let Some(r) = self.gen_addr_list_len(a) {
                return r;
            }
            // ポインタで持つ `str` のローカル（3-13 の ⅰ）
            if let Some(r) = self.gen_str_local_len(a) {
                return r;
            }
            // `str` のフィールドの値の束縛（3-24 の ⅹⅲ・`field_views.rs`）
            if let Some(r) = self.gen_str_view_len(a) {
                return r;
            }
            // ポインタで持つ `dict` / `set`（3-27 の ⅴ）
            if let Some(r) = self.gen_owned_dict_len(a) {
                return r;
            }
            // 要素ごとの変数で持つ数の `tuple`（3-27 の ⅵ）は定数
            if let Some(r) = self.gen_tuple_local_len(a) {
                return r;
            }
            // 中身をポインタで読む `bytes`（3-27 の ⅵ）
            if let Some(r) = self.gen_bytes_view_len(a) {
                return r;
            }
            // ブロックのポインタを持つ `dict`（3-3 の ⅳ）
            if let Some(r) = self.gen_dict_len(a) {
                return r;
            }
            // 文字の見るだけの値は 1 文字（3-13 の ⅳ）
            if let Some(r) = self.gen_char_view_len(a) {
                return r;
            }
            // 数の `list` のスロット（3-11 の ⅳ）
            if let Some(r) = self.gen_slot_list_len(a) {
                return r;
            }
            // インスタンスのレイアウトのスロット（3-11 の ⅴ）
            if let Some(r) = self.gen_slot_obj_list_len(a) {
                return r;
            }
            if let Expr::BinOp { op: BinOp::Add, left, right, .. } = a {
                if self.is_concat(left, right) {
                    return self.gen_concat_len(a);
                }
            }
            if let Some((addr, h, miss)) = self.gen_ref_slot_read_saving(a, crate::interpreter::value::SlotKind::Str) {
                let isnull = self.fresh_reg();
                self.ec(&format!("{isnull} = icmp eq ptr {addr}, null"));
                return self.emit_slot_text_len(&PartLen::Slot { addr, isnull, handle: h, miss });
            }
            if let Some(r) = self.gen_len_call(a) {
                return r;
            }
            if let Some(r) = self.gen_dunder_len(a) {
                return r;
            }
        }
        let (v, vt) = self.gen_expr(a);
        let h = self.to_handle(&v, vt);
        self.call_cb(CB_LEN, &[format!("i64 {h}")])
    }

    /// 連結の連なり `e` の文字数（[`Self::gen_len_of`]）。部分が全部、文字数を数えられるもの（[`PartLen`] の `Other` 以外）なら
    /// 文字列を作らずに足す。そうでなければ連結を作って `CB_LEN`。
    fn gen_concat_len(&mut self, e: &Expr) -> String {
        let log_len = self.handle_store_log.len();
        let cp = self.concat_parts_ir_with(e, true);
        if cp.lens.iter().any(|l| matches!(l, PartLen::Other)) || self.handle_store_log.len() != log_len || self.terminated {
            let h = self.emit_concat_call(None, &cp);
            return self.call_cb(CB_LEN, &[format!("i64 {h}")]);
        }
        let mut total = 0usize;
        let mut terms: Vec<String> = Vec::new();
        for l in &cp.lens {
            match l {
                PartLen::Const(n) => total += n,
                PartLen::Int(v) => {
                    let r = self.fresh_reg();
                    self.ec(&format!("{r} = call i64 @_ar_int_len(i64 {v})"));
                    terms.push(r);
                }
                PartLen::Slot { .. } | PartLen::Other => {}
            }
        }
        // スロットが空だった部分は読みの前の保存点まで巻き戻すので、後ろの部分から数える（前の部分の値を先に捨てない）
        for l in cp.lens.iter().rev() {
            if matches!(l, PartLen::Slot { .. }) {
                let r = self.emit_slot_text_len(l);
                terms.push(r);
            }
        }
        let mut acc = total.to_string();
        for t in terms {
            let r = self.fresh_reg();
            self.ec(&format!("{r} = add i64 {acc}, {t}"));
            acc = r;
        }
        acc
    }

    /// `str` のスロットの部分の文字数: スロットがあれば `@_ar_text_len`、空なら読んだ値（ハンドル）を `CB_LEN` で数え、読む前の保存点まで
    /// 巻き戻す（読んだ値は数えたら要らない）。巻き戻したので、読みで数えた積む箇所を数えなかったことにする。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_slot_text_len(&mut self, part: &PartLen) -> String {
        let PartLen::Slot { addr, isnull, handle, miss } = part else {
            unreachable!("emit_slot_text_len takes a slot part")
        };
        let (b_hit, b_miss, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(isnull, &b_miss, &b_hit);
        self.start_block(&b_hit);
        let n_hit = self.fresh_reg();
        self.ec(&format!("{n_hit} = call i64 @_ar_text_len(ptr {addr})"));
        let hit_end = self.cur_blk.clone();
        self.br(&b_join);
        self.start_block(&b_miss);
        let n_miss = self.call_cb(CB_LEN, &[format!("i64 {handle}")]);
        if let Some(m) = miss {
            self.call_cb(CB_ARENA_COMPACT, &["i64 0".to_string(), format!("i64 {}", m.save)]);
            self.push_sites -= m.pushes;
        }
        let miss_end = self.cur_blk.clone();
        self.br(&b_join);
        self.start_block(&b_join);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {n_hit}, %{hit_end} ], [ {n_miss}, %{miss_end} ]"));
        r
    }

    /// `len(f(..))` / `len(x.m(..))` で、呼ぶ先が `$len` の変種（`len_variant.rs`）を持つなら、変種を呼んで文字数を返す。
    /// 引数は位置引数だけ（名前つき引数・既定値を省いた呼び出しは従来の経路）。評価の順は今までと同じ（引数 → レシーバ）。
    /// 当てはまらなければ何も出さずに `None`。
    fn gen_len_call(&mut self, a: &Expr) -> Option<String> {
        let Expr::Call { func, args, node_id, span, .. } = a else { return None };
        if !args.iter().all(|x| matches!(x, CallArg::Positional(_))) || self.lifted_call(func).is_some() {
            return None;
        }
        let site = CallSite { node_id: *node_id, span, written: args.len() };
        match &**func {
            Expr::Attr { object, attr, .. } => {
                let Receiver { class: cls, guarded } = self.receiver_class(object)?;
                let sym = method_symbol(&cls, attr);
                let lsym = format!("{sym}{LEN_SUFFIX}");
                if !self.direct_callee(&sym, args.len(), true) || !self.direct_callee(&lsym, args.len(), true) {
                    return None;
                }
                let arg_exprs: Vec<(String, Ty)> = args.iter().map(|x| self.gen_expr(x.expr())).collect();
                let (ov, ot) = self.gen_expr(object);
                let oh = self.to_handle(&ov, ot);
                if !guarded {
                    let (v, t) = self.emit_direct_method_call_typed(&lsym, &cls, object, &oh, ot, args, &arg_exprs, None);
                    return Some(self.to_i64(&v, t));
                }
                Some(self.emit_guarded_len_call(&sym, &lsym, &cls, attr, object, &oh, ot, args, &arg_exprs, site))
            }
            func if ident_name(func).is_some() => {
                let name = ident_name(func)?.to_string();
                let lname = format!("{name}{LEN_SUFFIX}");
                if !self.direct_callee(&name, args.len(), false) || !self.direct_callee(&lname, args.len(), false) {
                    return None;
                }
                let (v, t) = self.gen_module_fn_call(&lname, args);
                Some(self.to_i64(&v, t))
            }
            _ => None,
        }
    }

    /// `len(x)` で、`x` のレシーバのクラス（[`Self::receiver_class`]）がこのモジュールのクラスで、その `__len__` が直接呼べる
    /// （コンパイルした・`let self`・`int` を返す）なら、`__len__` を直接呼んで結果を返す（object_memory_plan.md 3-21 の ⅶ）。
    /// 組み込みの `len` はインスタンスの `__len__` を呼んで `int` か確かめるだけ（`Interpreter::len_of`）なので、同じ値になる。
    /// 注釈で決めたレシーバは、クラスのガードを通れば直接、外れたら今までどおり `CB_LEN`（インタープリターの `len`）。
    /// ⚠ `mut self` の `__len__` は選ばない（`let` のレシーバを渡すときのエラーはインタープリターの経路に任せる）。
    /// 当てはまらなければ何も出さずに `None`。
    /// 例: `fn size_of(let b: Bag) -> float: return float(len(b))` は `@Bag____len___impl` を呼び、`CB_LEN` も
    /// 呼ばれる側のレシーバのブロックを取り直す `CB_INST_BLOCK` も（ブロックを渡せるとき）呼ばない。
    fn gen_dunder_len(&mut self, a: &Expr) -> Option<String> {
        let Receiver { class: cls, guarded } = self.receiver_class(a)?;
        let sym = method_symbol(&cls, "__len__");
        if !self.direct_callee(&sym, 0, true) {
            return None;
        }
        let sig = &self.fn_sigs[&sym];
        if sig.ret != Ty::Int || sig.param_mutabilities.first().copied() != Some(false) {
            return None;
        }
        let (ov, ot) = self.gen_expr(a);
        let oh = self.to_handle(&ov, ot);
        if !guarded {
            let (v, t) = self.emit_direct_method_call_typed(&sym, &cls, a, &oh, ot, &[], &[], None);
            return Some(self.to_i64(&v, t));
        }
        let slot = format!("%_lres{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca i64, align 8"));
        let (b_direct, b_name, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let p = self.emit_method_guard(&sym, &cls, &oh, false, &b_direct, &b_name);
        self.start_block(&b_direct);
        let (rd, rt) = self.emit_direct_method_call_typed(&sym, &cls, a, &oh, ot, &[], &[], p.as_deref());
        let rd = self.to_i64(&rd, rt);
        self.ec(&format!("store i64 {rd}, ptr {slot}"));
        self.br(&b_join);
        self.start_block(&b_name);
        let n = self.call_cb(CB_LEN, &[format!("i64 {oh}")]);
        self.ec(&format!("store i64 {n}, ptr {slot}"));
        self.br(&b_join);
        self.start_block(&b_join);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load i64, ptr {slot}"));
        Some(r)
    }

    /// 注釈で決めたレシーバの `len(x.m(..))`（[`Self::emit_guarded_method_call_typed`] の `$len` 版）: ガード（`sym` のクラス）を
    /// 通れば `$len` の変種 `lsym` を直接呼び、外れたら名前で `m` を呼んで `CB_LEN` で数える（経路の中で積む値は巻き戻す）。
    #[allow(clippy::too_many_arguments)]
    fn emit_guarded_len_call(
        &mut self,
        sym: &str,
        lsym: &str,
        cls: &str,
        key: &str,
        object: &Expr,
        oh: &str,
        ot: Ty,
        args: &[CallArg],
        arg_exprs: &[(String, Ty)],
        site: CallSite<'_>,
    ) -> String {
        let need_mut = self.fn_sigs[sym].param_mutabilities.first().copied().unwrap_or(true);
        let slot = format!("%_lres{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca i64, align 8"));
        let (b_direct, b_name, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let p = self.emit_method_guard(lsym, cls, oh, need_mut, &b_direct, &b_name);
        self.start_block(&b_direct);
        let (rd, rt) = self.emit_direct_method_call_typed(lsym, cls, object, oh, ot, args, arg_exprs, p.as_deref());
        let rd = self.to_i64(&rd, rt);
        self.ec(&format!("store i64 {rd}, ptr {slot}"));
        self.br(&b_join);
        self.start_block(&b_name);
        let region = self.begin_fallback_region();
        let rn = self.emit_method_call_by_name(key, object, oh, args, arg_exprs, site);
        let n = self.call_cb(CB_LEN, &[format!("i64 {rn}")]);
        self.ec(&format!("store i64 {n}, ptr {slot}"));
        self.end_fallback_region(region);
        self.br(&b_join);
        self.start_block(&b_join);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load i64, ptr {slot}"));
        r
    }
}
