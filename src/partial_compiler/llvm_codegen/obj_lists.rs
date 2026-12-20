// llvm_codegen/obj_lists.rs — インスタンスのポインタの配列（`list[クラス]`）のスロットをポインタで読み書きする（object_memory_plan.md 3-11 の ⅴ）。
//
// `list[C]` のスロット（`x.f`・`x` は名前・`C` はこのモジュールのスロットを持つクラスか raw レイアウトのクラス）のレイアウトは、ブロックのタグが `LIST_TAG_OBJ` の
// ときタグの次の 8 バイトがレイアウトの頭（`ObjBuf`・`value/list_data/obj_run.rs`）のポインタで、頭の決まった位置に領域のポインタと長さがある。生成コードは
// スロットのポインタ（3-1 の ⅴ の ①・`gen_ref_slot_read_saving`）からインラインの関数（`coll_inline.rs`）で読む:
// - `len(x.f)`: `@_ar_list_len_obj`（タグが違う・スロットが空なら今までの `CB_LEN`）
// - `x.f[i].a`（`a` は `C` の数のフィールド・読み）/ `x.f[i].a = v`（書き）: `@_ar_list_get_obj` で要素のブロックを取り（`list` が書ける状態・
//   エラーが積まれていない・範囲の内・要素のクラスが照合のセルと同じ・要素を書くために借りている者がいない）、そのブロックから直接読み書きする
//   （`BlockSrc::Owned`・ブロックは `list` が生かす）。取れなければ従来の経路（`x.f[i]` を `CB_SUBSCRIPT_KEY` で読み、`CB_INST_BLOCK` が
//   照合のセルを埋める）で、読んだ値は使い終えたら巻き戻す。
// 添字はスロットのポインタを得た後で評価するので、何も起こさない `int` の式だけ（`slot_list_index_ok`）。
//
// ポインタで持つインスタンスの配列のローカル（3-11 の ⅶ・`owned_lists.rs` の `AddrList::obj`）: `mut xs: list[C] = []` を `CB_ALLOC_LIST` で作って名前の
// 領域に持ち、領域をスロットのポインタとして上と同じ経路を通る（`len(xs)`・`xs[i].a`・`for` は field 138）。`xs.append(C(..))` は作りたての値をポインタの
// まま移し（3-11 の ⅵ の直接書く経路も）、ほかの値は field 135。外れたときの経路の `list` のハンドルは領域のブロックから作る（`addr_list_handle`）。
//
// 要素のメソッド `xs[i].m(..)`（3-11 の ⅸ）: `m` がポインタで呼ぶ変種（`@C__m_blk`）を持ち、結果が生の数か使わない値なら、`blk.rs` の
// `emit_blk_method_call` が要素のブロックをレシーバとして渡す（`elem_receiver_class`・外れたときの経路は今までの呼び出しで、取った値は呼んだ後で巻き戻す）。
//
// ⚠ 要素のブロックを得てから使い終えるまでの間に、利用者のコードを動かすコードを出さないこと（要素が差し替えられるとブロックが捨てられうる）。

use crate::ast::Expr;
use crate::interpreter::value::SlotKind;
use crate::type_check::InferredType as T;

use super::*;

/// 要素のブロック（[`GenCtx::gen_slot_elem_block`] の答え）。
///
/// - `p`: 要素のブロックのポインタ（従来の経路で取ったものも含む・取れなければ空）
/// - `h`: `p` が空のときに使う要素のハンドル（高速パスでは 0）
/// - `fast`: 高速パスの結果（空なら従来の経路を通った・巻き戻すかの判定）
/// - `misses`: 巻き戻す保存点（要素の経路・スロットの経路）
pub(super) struct ElemBlock {
    pub(super) p: String,
    pub(super) h: String,
    fast: String,
    slot: String,
    elem_miss: SlotMiss,
    slot_miss: Option<SlotMiss>,
}

impl GenCtx<'_> {
    /// `x.f` がこのモジュールのクラス `C` の `list[C]` のスロットなら `C`（ポインタで読める表を持つクラス）。コードは出さない。
    fn slot_obj_list(&self, e: &Expr) -> Option<String> {
        match self.slot_list_elem(e)? {
            T::NamedInstance(c) if self.annotations.is_arrow_class(&c) && self.has_direct_table(&c) => Some(c),
            _ => None,
        }
    }

    /// `xs` が要素をポインタで読めるインスタンスの配列なら要素のクラス: `list[C]` のスロット `x.f`（[`Self::slot_obj_list`]）か、ポインタで持つ
    /// インスタンスの配列のローカル（3-11 の ⅶ）。コードは出さない。
    pub(super) fn obj_list_class(&self, xs: &Expr) -> Option<String> {
        if self.typed_mode || self.blk_mode || self.terminated {
            return None;
        }
        match self.addr_list_of(xs).and_then(|l| l.obj) {
            Some(c) => Some(c),
            None => self.slot_obj_list(xs),
        }
    }

    /// `len(x.f)`（`x.f` は `list[C]` のスロット）なら、スロットのポインタから長さ（`i64`）を出す（3-11 の ⅴ）。
    pub(super) fn gen_slot_obj_list_len(&mut self, a: &Expr) -> Option<String> {
        let class = self.slot_obj_list(a)?;
        let (slot, lh, miss) = self.gen_ref_slot_read_saving(a, SlotKind::List)?;
        let r = self.emit_obj_list_len(&slot, |s| s.field_list_handle(&slot, &lh, T::NamedInstance(class)));
        self.rewind_slot_miss(&slot, miss);
        Some(r)
    }

    /// スロットのポインタ `slot`（空なら従来の経路）のインスタンスの配列の長さ（`i64`）。タグが違う・スロットが空なら、`handle` が出す `list` のハンドルで
    /// `CB_LEN`（経路の中で巻き戻す）。
    pub(super) fn emit_obj_list_len(&mut self, slot: &str, handle: impl FnOnce(&mut Self) -> String) -> String {
        let n = self.fresh_reg();
        self.ec(&format!("{n} = call i64 @_ar_list_len_obj(ptr {slot})"));
        let neg = self.fresh_reg();
        self.ec(&format!("{neg} = icmp slt i64 {n}, 0"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        self.br_cond(&neg, &b_slow, &b_done);
        self.start_block(&b_slow);
        let region = self.begin_fallback_region();
        let h = handle(self);
        let slow = self.call_cb(CB_LEN, &[format!("i64 {h}")]);
        self.end_fallback_region(region);
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {n}, %{from} ], [ {slow}, %{slow_end} ]"));
        r
    }

    /// `xs.append(a)`（`xs` はポインタで持つインスタンスの配列のローカル `l`・要素のクラス `class`・3-11 の ⅶ）。作りたての値はポインタのまま
    /// 並びへ移し（作りたての値が何も共有しないクラスなら容量の内で直接書く・3-11 の ⅵ）、ほかの値は領域をスロットのポインタとして field 135。
    pub(super) fn gen_addr_obj_list_append(&mut self, l: &owned_lists::AddrList, class: &str, a: &Expr) -> String {
        let key = self.owned_append_key(a, class);
        if let Some(k) = key {
            self.owned_build_for.insert(k);
        }
        let (v, vt) = self.gen_expr(a);
        if let Some(k) = key {
            self.owned_build_for.remove(&k);
        }
        let slot = self.addr_list_slot(&l.al);
        // スロットのポインタが空のときだけ使うハンドル（仮引数はそのハンドル・ローカルは 0）
        let lh = self.addr_list_raw_handle(l);
        if vt == Ty::Handle && self.owned_built.contains_key(&v) {
            let inline = self.fresh_unshared_classes.contains(class);
            self.emit_list_push_owned(Some(&slot), &lh, &v, inline);
        } else {
            let h = self.to_handle(&v, vt);
            let fresh = if self.built_regs.contains(&h) { 2 } else { i32::from(self.fresh_regs.contains(&h)) };
            self.call_cb(CB_LIST_PUSH_AT, &[format!("ptr {slot}"), format!("i64 {lh}"), format!("i64 {h}"), format!("i32 {fresh}")]);
        }
        "0".to_string()
    }

    /// `x.f[i]`（`e`・`x.f` は `list[C]` のスロット・`i` は何も起こさない `int` の式）の要素のブロックを取るコードを出す。当てはまらなければ何も
    /// 出さずに `None`。呼ぶ側はブロックを使い終えたら [`Self::end_slot_elem`] を呼ぶ。
    pub(super) fn gen_slot_elem_block(&mut self, e: &Expr) -> Option<(String, ElemBlock)> {
        let Expr::Subscript { object, index, .. } = e else { return None };
        let class = self.obj_list_class(object)?;
        if !self.slot_list_index_ok(index) {
            return None;
        }
        // 表を先に出しておく（コードを出してから引き返さない）
        let table = self.direct_class_desc(&class)?;
        // ポインタで持つローカル（3-11 の ⅶ）は領域をスロットのポインタとして使う（外れたときの経路は領域のブロックからハンドルを作る）
        let local = self.addr_list_of(object).filter(|l| l.obj.is_some());
        let (slot, lh, slot_miss) = match &local {
            Some(l) => (self.addr_list_slot(&l.al), String::new(), None),
            None => self.gen_ref_slot_read_saving(object, SlotKind::List)?,
        };
        let (iv, it) = self.gen_expr(index);
        let idx = self.to_i64(&iv, it);
        let cell = self.ic_cell();
        let pf = self.pending_flag_ptr();
        let fast = self.fresh_reg();
        self.ec(&format!("{fast} = call ptr @_ar_list_get_obj(ptr {slot}, i64 {idx}, {cell}, ptr {pf})"));
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {fast}, null"));
        let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        self.br_cond(&isnull, &b_slow, &b_done);
        // 従来の経路: 要素のハンドルを読み（`IndexError` などのエラーも今までどおり）、表と照らしてブロックを取る（照合のセルを埋める）
        self.start_block(&b_slow);
        let save = self.call_cb(CB_ARENA_SAVE, &[]);
        let pushes = self.push_sites;
        let list_h = match &local {
            Some(l) => self.addr_list_handle(l),
            None => self.field_list_handle(&slot, &lh, T::NamedInstance(class.clone())),
        };
        let eh = self.call_cb(CB_SUBSCRIPT_KEY, &[format!("i64 {list_h}"), "i32 0".to_string(), format!("i64 {idx}"), "i64 0".to_string()]);
        let slow_p = self.call_cb(CB_INST_BLOCK, &[format!("i64 {eh}"), table, cell]);
        let read_pushes = self.push_sites - pushes;
        let slow_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let (p, h, sv) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{p} = phi ptr [ {fast}, %{from} ], [ {slow_p}, %{slow_end} ]"));
        // どちらの経路のブロックも、書くために借りている者がいないと確かめてある（`@_ar_list_get_obj` はバイト 0〜7 を・`CB_INST_BLOCK` は借りて）（3-12）
        self.read_checked_blocks.insert(p.clone());
        self.ec(&format!("{h} = phi i64 [ 0, %{from} ], [ {eh}, %{slow_end} ]"));
        self.ec(&format!("{sv} = phi i64 [ 0, %{from} ], [ {save}, %{slow_end} ]"));
        let eb = ElemBlock { p, h, fast, slot, elem_miss: SlotMiss { save: sv, pushes: read_pushes }, slot_miss };
        Some((class, eb))
    }

    /// [`Self::gen_slot_elem_block`] で取った要素を使い終えた所: 従来の経路を通ったなら、読む前の保存点まで巻き戻す（要素の経路・スロットの経路の順）。
    pub(super) fn end_slot_elem(&mut self, eb: ElemBlock) {
        self.rewind_slot_miss(&eb.fast, Some(eb.elem_miss));
        self.rewind_slot_miss(&eb.slot, eb.slot_miss);
    }

    /// `e` が要素のブロックを取れる `xs[i]`（`xs` は [`Self::obj_list_class`] の並び・添字は何も起こさない `int` の式）なら要素のクラス。コードは
    /// 出さない（3-11 の ⅸ・ポインタで呼ぶ変種のレシーバ）。
    pub(super) fn elem_receiver_class(&self, e: &Expr) -> Option<String> {
        let Expr::Subscript { object, index, .. } = e else { return None };
        let class = self.obj_list_class(object)?;
        self.slot_list_index_ok(index).then_some(class)
    }

    /// `x.f[i].a`（`object` は `x.f[i]`・`a` は要素のクラスの数のフィールド・型 `known_ty`）を要素のブロックから読む（3-11 の ⅴ）。当てはまら
    /// なければ何も出さずに `None`。
    pub(super) fn gen_slot_elem_read(&mut self, object: &Expr, attr: &str, known_ty: Option<Ty>) -> Option<(String, Ty)> {
        let ty = known_ty.filter(|t| matches!(t, Ty::Int | Ty::Float))?;
        let Expr::Subscript { object: list, .. } = object else { return None };
        let class = self.obj_list_class(list)?;
        self.direct_read_plan(&class, attr, ty)?;
        let (class, eb) = self.gen_slot_elem_block(object)?;
        let r = self
            .emit_direct_read(&class, BlockSrc::Owned { p: &eb.p, h: &eb.h }, attr, ty)
            .expect("direct_read_plan said the field is readable");
        self.end_slot_elem(eb);
        Some(r)
    }

    /// `x.f[i].a = v`（`object` は `x.f[i]`・`a` は要素のクラスの `mut` の数のフィールド）を要素のブロックへ書く（3-11 の ⅴ）。VM と同じ順: 値 →
    /// レシーバ。当てはまらなければ何も出さずに `false`。値が数でなければ従来の経路（レシーバを評価してハンドルで書く）。
    pub(super) fn gen_slot_elem_write(&mut self, object: &Expr, attr: &str, value: &Expr) -> bool {
        let Expr::Subscript { object: list, index, .. } = object else { return false };
        let Some(class) = self.obj_list_class(list) else { return false };
        if !self.direct_write_field(&class, attr) || !self.slot_list_index_ok(index) {
            return false;
        }
        let (v, vt) = self.gen_expr(value);
        if matches!(vt, Ty::Int | Ty::Float) && self.direct_write_plan(&class, attr, vt).is_some() {
            if let Some((class, eb)) = self.gen_slot_elem_block(object) {
                let done = self.emit_direct_write(&class, BlockSrc::Owned { p: &eb.p, h: &eb.h }, attr, &v, vt);
                debug_assert!(done, "direct_write_plan said the field is writable");
                self.end_slot_elem(eb);
                return true;
            }
        }
        let (ov, ot) = self.gen_expr(object);
        let oh = self.to_handle(&ov, ot);
        self.emit_field_assign(object, &oh, attr, &v, vt);
        true
    }
}
