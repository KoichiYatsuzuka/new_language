// llvm_codegen/str_fields.rs — `str` のスロットへポインタで書く（object_memory_plan.md 3-21 の ⅲ）。
//
// `obj.f = <連結>` と `obj.f += <str の式>`（`obj` は名前・`f` はスロットを持つクラスの `mut` の `str` のスロット・`SlotKind::Str`）を、値のハンドルを
// 作らずにスロットへ書く:
// 1. 値の連結の部分（`ArTextPart`）を左から評価する（`concat_parts_ir_with`・利用者のコードはここで全部動く）
// 2. レシーバのハンドルからブロックのポインタを得て（`emit_block_ptr`）、書いてよいか確かめる（ブロックが表のとおり・不変のフラグがクリアされている・スロットの初期化のフラグが
//    立っている・誰も借りていない。`emit_direct_write` と同じ）
// 3. 高速パス: スロットそのものを領域として `str_concat_into` / `str_concat_into_h` `str_concat_into` が結果を書く（前の値は手放す）。`obj.f += r` と
//    `obj.f = obj.f + <動かない葉>` は先頭の部分がスロットそのもので、ボックスを持つのがスロットだけで余白があれば書き足す（D-11）
// 4. 外れたときの経路: 今までどおり連結のハンドル（`CB_STR_CONCAT(_AT)`）を作り、書き込みの IC（`CB_ASSIGN_ATTR(_FRESH)`）で書く
//
// 評価の順は従来の経路と同じ: 値（`+=` は右辺）→ レシーバ → （`+=` は）スロットの読み → 書き込み。`obj.f = obj.f + ..` の先頭のスロットの読みを
// コールバックが行うのは、後ろの葉が利用者のコードを動かさないときだけ（`concat_parts_ir_with` の決まり）。
// リテラルの値 `obj.f = "lit"`（3-21 の ⅹ）は、高速パスでスロットを領域として `@_ar_str_lit_into` がボックスを作って置く（3-22 の ⅴ・
// 外れたときの経路は今までの `CB_MAKE_STR_IC` と書き込みの IC）。
// 外す形: 連結でもリテラルでもない値（呼び出しの結果などはハンドルで、部分にしても書くたびにコールバックが増えるだけ）・ポインタで持つローカルの
// レシーバ（3-10 の ⅱ・レシーバを評価するとハンドルにする）。
//
// ポインタで持つ `str` の名前の値 `obj.f = s`（3-24 の ⅸ・[`GenCtx::gen_str_slot_field_store`]）: `s` はポインタで持つ `str` のローカルか仮引数
// （`str_locals.rs`・メソッドの仮引数は VM から呼ぶ入口 `_tlv` がボックスのポインタを渡す）。高速パスはボックスの参照カウントを 1 足してスロットへ置き、前の値（スロットが
// 初期化済みなら）を手放す。スロットが初期化されていなければ（`__init__` の最初の書き込み）可変のフラグを宣言のとおりに書き、初期化のフラグを立てる
// （数のスロットの `emit_direct_write` と同じ・`let` のスロットへは最初の書き込みだけ）。`str` を受ける `mut` のタグ付きのスロット（`Any`・`str` を含む Union）へは
// タグ `STR` とボックスのポインタを置き、前の値は `@_ar_tagged_drop`（初期化済みのスロットだけ）。外れたときの経路は領域のハンドル（`str_slot_handle`）と書き込みの IC。

use crate::ast::{BinOp, Expr};
use crate::interpreter::value::SlotKind;
use crate::type_check::InferredType as T;

use super::*;

/// [`GenCtx::gen_str_slot_field_store`] が書くスロットの種類（3-24 の ⅸ）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum StrStore {
    /// `str` のスロット（`SlotKind::Str`・ボックスのポインタ 8 バイト）。`mutable` は `mut` のスロットか（`let` のスロットは最初の書き込みだけ）
    Slot { mutable: bool },
    /// `str` を受けるタグ付きのスロット（タグ `STR` とボックスのポインタの 16 バイト・初期化済みの `mut` のスロットだけ）
    Tagged,
}

impl<'a> GenCtx<'a> {
    /// `object.attr = value`（`aug` なら `object.attr += value`）を `str` のスロットへポインタで書く。出したら `true`、当てはまらなければ何も出さずに
    /// `false`（呼ぶ側が従来の経路を使う）。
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

        // 高速パス: スロットを領域として結果を書く
        self.start_block(&bfast);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        let mut parts = cp.parts.clone();
        if aug {
            // 先頭の部分はスロットそのもの（初期化のフラグを確かめたのでボックスは空でない・部分の種類 4）
            let ai = self.fresh_reg();
            self.ec(&format!("{ai} = ptrtoint ptr {fp} to i64"));
            parts.insert(0, ["i64 4".to_string(), format!("i64 {ai}"), "i64 0".to_string()]);
        }
        let fast = super::expr::ConcatParts { parts, lens: Vec::new(), slot_parts: cp.slot_parts, has_handles: cp.has_handles, temps: Vec::new() };
        let arr = self.spill_text_parts(&fast);
        self.call_concat_into(&fp, &arr, fast.parts.len(), cp.has_handles);
        self.br(&bdone);

        // 外れたときの経路: 今までの連結と書き込み
        self.start_block(&bslow);
        let first = aug.then(|| self.emit_attr_read(&oh, attr, None).0);
        let res = self.emit_concat_call(first.as_deref(), &cp);
        self.emit_attr_assign(&oh, attr, &res);
        self.br(&bdone);

        self.start_block(&bdone);
        self.release_concat_temps(&cp);
        true
    }

    /// `object.attr = "<リテラル>"`（[`Self::gen_str_field_assign`] の形・中身 `bytes`）: レシーバのブロックを確かめ、高速パスはスロットを領域として
    /// `@_ar_str_lit_into` がボックスを作って置く（[`Self::emit_str_lit_into`]）。外れたときの経路は今までのリテラルのハンドル（`CB_MAKE_STR_IC`）と書き込みの IC。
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

    /// `a.b.f = "<リテラル>"`（レシーバ `object` が属性 `a.b`・`f` は `a.b` のクラスの `mut` の `str` のスロット・object_memory_plan.md 3-24 の ⅺ）を、
    /// `a.b` をアリーナに積まず、親のスロットから読んだ子のブロック（[`BlockSrc::Field`]・数の [`Self::emit_direct_write`] と同じ）のスロットへ
    /// [`Self::gen_str_field_lit`] と同じ高速パスで書く。外れたときの経路は `a.b` を読んで今までのリテラルのハンドルと書き込みの IC（経路の中で巻き戻す）。
    /// 出したら `true`、当てはまらなければ何も出さずに `false`（呼ぶ側の従来の経路は `CB_ASSIGN_PATH_IC`）。評価の順は `a` → `a.b` → 書き込みで、
    /// 値は何も起こさない（VM は値を先に評価するが見分けられない）。
    ///
    /// 例: `o.inner.s = "hi"`
    pub(super) fn gen_nested_str_lit_store(&mut self, object: &Expr, attr: &str, value: &Expr) -> bool {
        let (Expr::Attr { object: parent, attr: pattr, .. }, Expr::Str(text)) = (object, value) else { return false };
        if self.typed_mode || self.blk_mode || self.terminated || self.blk_self.is_some() {
            return false;
        }
        let Some(class) = self.receiver_class(object).map(|r| r.class) else { return false };
        let Some((idx, offset)) = self.ref_slot_field(&class, attr, SlotKind::Str) else { return false };
        // `let` のスロットは従来の経路（エラーの文面）
        if !self.slot_classes.get(&class).is_some_and(|sc| sc.fields[idx].1) || self.direct_class_desc(&class).is_none() {
            return false;
        }
        let pclass = self.receiver_class(parent).map(|r| r.class);
        let (pv, pt) = self.gen_expr(parent);
        let ph = self.to_handle(&pv, pt);
        let src = BlockSrc::Field { parent_h: &ph, attr: pattr, pclass: pclass.as_deref() };
        let (p, ic) = self.emit_block_src(&class, src).expect("`direct_class_desc` checked the class table");
        let ok = self.str_field_writable(&p, idx);
        let (bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&ok, &bfast, &bslow);
        self.start_block(&bfast);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        self.emit_str_lit_into(&fp, text.as_bytes());
        self.br(&bdone);
        self.start_block(&bslow);
        let region = self.begin_fallback_region();
        let oh = self.block_src_handle(src, ic);
        let ptr = self.str_const(text.as_bytes());
        let cell = self.ic_cell();
        let vh = self.call_cb(CB_MAKE_STR_IC, &[cell, ptr, format!("i32 {}", text.len())]);
        self.emit_attr_assign(&oh, attr, &vh);
        self.end_fallback_region(region);
        self.br(&bdone);
        self.start_block(&bdone);
        true
    }

    /// `object.attr = value`（`value` はポインタで持つ `str` の名前）を `str` のスロットへポインタで書く（このファイルの先頭・3-24 の ⅸ）。出したら `true`、
    /// 当てはまらなければ何も出さずに `false`（呼ぶ側が従来の経路を使う）。
    ///
    /// trait `T` で宣言したフィールドを修飾した名前で書く `object::T.attr = value` は `trait_name` が `Some(T)`（3-24 の ⅹ・
    /// [`GenCtx::gen_trait_field_store`] が外れたときの経路を `CB_ASSIGN_TRAIT_ATTR` にする）。
    ///
    /// 例: `fn __init__(mut self, let tag: str): self.tag = tag`
    pub(super) fn gen_str_slot_field_store(&mut self, object: &Expr, attr: &str, value: &Expr, trait_name: Option<&str>) -> bool {
        use crate::interpreter::value::{block, owned_addr::HeapKind};
        if self.typed_mode || self.blk_mode || self.terminated || self.blk_self.is_some() {
            return false;
        }
        let Some(slot) = self.str_slot_of(value) else { return false };
        let cls = self.current_class.clone();
        let Some((class, idx, offset, store)) = self.str_slot_store_target(object, attr, cls.as_deref(), trait_name) else { return false };
        // ポインタで持つローカルのレシーバ（3-10 の ⅱ）は、そのポインタ（外れたときの経路はハンドルにする）
        let al = self.addr_local_of(object);
        if al.as_ref().is_some_and(|al| al.class != class) {
            return false;
        }
        // 値は名前（評価は何も起こさない）→ レシーバ → 書き込み（従来の経路と同じ順）
        let (p, oh) = match &al {
            Some(al) => (self.load_addr_local(al).0, None),
            None => {
                let (ov, ot) = self.gen_expr(object);
                let oh = self.to_handle(&ov, ot);
                (self.emit_block_ptr(&class, &oh).expect("`str_slot_store_target` checked the class table"), Some(oh))
            }
        };
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {slot}, align 8"));
        let (bchk, bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        // ブロックがある（表のとおり）・領域が値を持つ（空なら束縛でエラーが積まれている）
        let (pn, bn, either) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{pn} = icmp eq ptr {p}, null"));
        self.ec(&format!("{bn} = icmp eq ptr {b}, null"));
        self.ec(&format!("{either} = or i1 {pn}, {bn}"));
        self.br_cond(&either, &bslow, &bchk);

        // 不変のフラグがクリアされている（`let` のスロットは初期化のフラグもクリアされている）・誰も借りていない・共有中でない（`str_field_writable` と同じ）
        self.start_block(&bchk);
        let flp = self.block_flags_ptr(&p);
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        let init_bit = block::init_bit(idx);
        // `str` の `let` のスロットは初期化のフラグもクリアされている（最初の書き込みだけ）。タグ付きのスロットは初期化のフラグが立っている（`emit_tagged_write` と同じ）
        let (clear, want) = match store {
            StrStore::Slot { mutable: true } => (block::IMMUTABLE, 0),
            StrStore::Slot { mutable: false } => (block::IMMUTABLE | init_bit, 0),
            StrStore::Tagged => (block::IMMUTABLE | init_bit, init_bit),
        };
        let (imm, frozen) = (self.fresh_reg(), self.fresh_reg());
        // LLVM の整数の定数は符号つきの 10 進で書く
        self.ec(&format!("{imm} = and i64 {head}, {}", clear as i64));
        self.ec(&format!("{frozen} = icmp ne i64 {imm}, {}", want as i64));
        let free = self.emit_unshared_free(&p);
        let (busy, stop) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{busy} = xor i1 {free}, true"));
        self.ec(&format!("{stop} = or i1 {frozen}, {busy}"));
        self.br_cond(&stop, &bslow, &bfast);

        // 高速パス: 参照を 1 つ足して置き、前の値を手放す（同じボックスでも先に足すので放さない）
        self.start_block(&bfast);
        self.emit_rc(&b, HeapKind::Str, 1);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        if store == StrStore::Tagged {
            // タグ付きのスロット: 前の 16 バイトを読み、タグ `STR` とボックスのポインタを置いてから、前の値がポインタかボックスなら捨てる（`emit_tagged_write` と同じ）
            use crate::interpreter::value::tagged_tag as tag;
            let bp = self.fresh_reg();
            self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {p}, i64 {}", offset + 8));
            let (old_t, old_b, bi) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{old_t} = load i64, ptr {fp}, align 8"));
            self.ec(&format!("{old_b} = load i64, ptr {bp}, align 8"));
            self.ec(&format!("{bi} = ptrtoint ptr {b} to i64"));
            self.ec(&format!("store i64 {bi}, ptr {bp}, align 8"));
            self.ec(&format!("store i64 {}, ptr {fp}, align 8", tag::STR));
            let held = self.fresh_reg();
            self.ec(&format!("{held} = icmp ugt i64 {old_t}, {}", tag::BOOL));
            let bdrop = self.fresh_blk();
            self.br_cond(&held, &bdrop, &bdone);
            self.start_block(&bdrop);
            self.emit_drop_tagged(&old_t, &old_b);
            self.br(&bdone);
        } else {
            let mutable = store == StrStore::Slot { mutable: true };
            self.emit_slot_str_put(&class, &p, &head, &flp, (idx, &fp), &b, mutable);
            self.br(&bdone);
        }

        // 外れたときの経路: 領域のハンドルを書き込みの IC で（従来の経路のエラーの文面）
        self.start_block(&bslow);
        let oh = match (oh, &al) {
            (Some(oh), _) => oh,
            (None, Some(al)) => self.addr_local_handle(al),
            (None, None) => unreachable!("the receiver is a handle or a local held by address"),
        };
        let vh = self.str_local_handle(value).expect("`str_slot_of` found the slot");
        self.emit_attr_assign(&oh, attr, &vh);
        self.br(&bdone);
        self.start_block(&bdone);
        true
    }

    /// `str` のスロット（ポインタ `fp`・スロットの番号 `idx`・ブロック `p` のバイト 16〜23 を読んだ値が `head`・そのポインタが `flp`）へ、参照を足したボックス `b` を置く
    /// （[`Self::gen_str_slot_field_store`] の高速パス）。初期化済みなら前のボックスを手放し、初期化されていなければ可変のフラグ（`mutable`）と
    /// 初期化のフラグを書く。
    #[allow(clippy::too_many_arguments)]
    fn emit_slot_str_put(&mut self, class: &str, p: &str, head: &str, flp: &str, (idx, fp): (usize, &str), b: &str, mutable: bool) {
        use crate::interpreter::value::{block, owned_addr::HeapKind};
        let init_bit = block::init_bit(idx);
        if mutable {
            let (was, had) = (self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{was} = and i64 {head}, {init_bit}"));
            self.ec(&format!("{had} = icmp ne i64 {was}, 0"));
            let (brel, bput, bset) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
            self.br_cond(&had, &brel, &bput);
            self.start_block(&brel);
            let old = self.fresh_reg();
            self.ec(&format!("{old} = load ptr, ptr {fp}, align 8"));
            self.ec(&format!("store ptr {b}, ptr {fp}, align 8"));
            self.emit_rc(&old, HeapKind::Str, -1);
            self.br(&bset);
            self.start_block(&bput);
            self.ec(&format!("store ptr {b}, ptr {fp}, align 8"));
            self.br(&bset);
            self.start_block(&bset);
        } else {
            self.ec(&format!("store ptr {b}, ptr {fp}, align 8"));
        }
        self.emit_first_write_mut_bit(class, p, head, idx, mutable);
        let head2 = self.fresh_reg();
        self.ec(&format!("{head2} = or i64 {head}, {init_bit}"));
        self.ec(&format!("store i64 {head2}, ptr {flp}, align 8"));
    }

    /// `str` の領域 `src` の値を、空の領域 `dst` へ写す（ボックスの参照を 1 つ足す・`src` が空なら `dst` も空のまま）。
    pub(super) fn emit_str_slot_copy(&mut self, dst: &str, src: &str) {
        use crate::interpreter::value::owned_addr::HeapKind;
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {src}, align 8"));
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {b}, null"));
        let (bput, bdone) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&isnull, &bdone, &bput);
        self.start_block(&bput);
        self.emit_rc(&b, HeapKind::Str, 1);
        self.ec(&format!("store ptr {b}, ptr {dst}, align 8"));
        self.br(&bdone);
        self.start_block(&bdone);
    }

    /// [`Self::gen_str_slot_field_store`] が出せる形なら (レシーバのクラス, スロットの番号, スロットの位置〔バイト〕, スロットの種類)。レシーバは名前で、
    /// `self`（`cls` は関数のクラス）か、型検査の注釈が Arrow のクラスの名前（実行時はブロックを取るコールバックがクラスの型記述子を確かめる）。
    /// スロットを持つクラスの `str` のスロット（`SlotKind::Str`）か、`str` を受ける `mut` のタグ付きのスロット（`Any`・`str` を含む Union・
    /// `tagged_slot_accepting`）。⚠ ポインタで受け取る `str` の仮引数の判定（`str_locals.rs`）が、呼ぶ側の形を決める所と本体の入口で同じ答えを
    /// 出すよう、関数の外の状態を見ない。修飾した名前 `object::T.attr`（`trait_name` が `Some(T)`・3-24 の ⅹ）は、クラスが `T` を基に持ち
    /// `attr` が `T` のフィールドのときだけ（[`Self::trait_slot_field`]）。
    pub(super) fn str_slot_store_target(
        &self,
        object: &Expr,
        attr: &str,
        cls: Option<&str>,
        trait_name: Option<&str>,
    ) -> Option<(String, usize, usize, StrStore)> {
        let class = match ident_name(object)? {
            "self" => cls?.to_string(),
            _ => {
                let nid = super::expr::expr_node_id(object).filter(|&n| n != 0)?;
                match self.annotations.resolved_type(nid)? {
                    T::NamedInstance(n) if self.annotations.is_arrow_class(n) => n.clone(),
                    _ => return None,
                }
            }
        };
        if trait_name.is_some_and(|t| !self.trait_slot_field(&class, t, attr)) {
            return None;
        }
        let sc = self.slot_classes.get(&class)?;
        let (idx, offset, store) = match self.ref_slot_field(&class, attr, SlotKind::Str) {
            Some((idx, offset)) => (idx, offset, StrStore::Slot { mutable: sc.fields[idx].1 }),
            None => {
                let (idx, offset) = self.tagged_slot_accepting(&class, attr, &T::Str)?;
                (idx, offset, StrStore::Tagged)
            }
        };
        self.has_direct_table(&class).then_some((class, idx, offset, store))
    }

    /// [`Self::gen_str_field_assign`] が出せる形なら (レシーバのクラス, スロットの位置〔バイト〕)。
    fn str_field_target(&self, object: &Expr, attr: &str, value: &Expr, aug: bool) -> Option<(String, usize)> {
        if self.typed_mode || self.blk_mode || self.terminated || self.blk_self.is_some() || ident_name(object).is_none() {
            return None;
        }
        if self.addr_local_of(object).is_some() || self.value_ty(value) != Some(T::Str) {
            return None;
        }
        // `=` は連結とリテラルの値だけ（呼び出しの結果は従来の経路が速い）
        let concat = matches!(value, Expr::BinOp { op: BinOp::Add, left, right, .. } if self.is_concat(left, right))
            || matches!(value, Expr::Str(_));
        if !aug && !concat {
            return None;
        }
        // 注釈で決めたレシーバ（`guarded`）も同じ: ブロックを取るコールバック（`CB_INST_BLOCK`）がクラスの型記述子を確かめ、外れたら空を返して外れたときの経路へ
        // 回る（3-21 の ⅴ・以前は外していた）
        let recv = self.receiver_class(object)?;
        let sc = self.slot_classes.get(&recv.class)?;
        let (idx, offset) = self.ref_slot_field(&recv.class, attr, SlotKind::Str)?;
        if !sc.fields[idx].1 {
            return None; // `let` のスロット（従来の経路がエラーにする）
        }
        self.has_direct_table(&recv.class).then_some((recv.class, offset))
    }

    /// ブロック `p`（空なら表のとおりでない）の `idx` 番目のスロットへ書いてよいかの `i1`: ブロックがあり、不変のフラグがクリアされ、スロットの初期化のフラグが立ち、誰も
    /// 借りておらず、共有中でない（共有中のインスタンスへ入れる値には共有中のフラグを立てる必要があり、それは従来の経路の
    /// `InstWriteGuard` が立てる・3-21 の ⅸ で直した。以前は数のスロットと同じ確かめで、共有中の親へフラグの無い `str` を書いていた）。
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
