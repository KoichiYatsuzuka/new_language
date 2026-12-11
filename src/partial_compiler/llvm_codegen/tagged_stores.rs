// llvm_codegen/tagged_stores.rs — 札つきの欄へ、作りたてのインスタンスと連結の `str` を番地のまま移す（object_memory_plan.md 3-21 の ⅸ）。
//
// 札つきの欄（`Any`・Union などのフィールド・`SlotKind::Val`・D-13）は札の語と中身の語の 2 語で、インスタンスと `str` は中身に番地を持つ
// （`tagged_slot.rs`）。数・真偽値・`None` は 3-21 の ⅷ（`GenCtx::emit_tagged_write`）が書く。ここは番地を持つ値の 2 つの形:
// - `obj.f = C(..)`（位置引数だけの生成か、`C` を持っている番地で返す関数・メソッドの呼び出し・[`GenCtx::owned_call_of`]）: 子をアリーナに
//   積まずに作り（3-10 の ⅰ）、札 `INST` と塊の番地を書く
// - `obj.f = <連結>`: 連結の結果を一時の `str` の置き場に作り（`CB_STR_CONCAT_INTO(_H)`・アリーナに積まない）、札 `STR` と箱の番地を書く。
//   リテラル `obj.f = "lit"` は箇所ごとの箱を置き場へ置く（`CB_STR_LIT_INTO`・3-21 の ⅹ）
// どちらも、欄の宣言の型が値の型そのものを受けるとき（`Any` か、その型を含む Union・[`GenCtx::tagged_slot_accepting`]）で、`f` は `mut`、
// `C` は `__copy__` を持たない（作りたての値は VM の格納も写さない）。
//
// 受け手: 番地で持つ `mut` のローカル（3-10 の ⅱ）・番地で受け取る `mut` 仮引数（3-10 の ⅶ）・ほかの名前（`self` を含む・ハンドルから
// `CB_INST_BLOCK` で塊を取る。注釈で決めた受け手はクラスが違えば空 → 外れた道）。番地で呼ぶ変種の本体（`blk_mode`）と typed の変種は外す。
//
// 評価の順は VM と同じ: 値（連結は結果まで）→ 受け手 → 書き込み。速い道の条件は 3-10 の ⅸ の子の欄と同じ（[`GenCtx::emit_child_move_paths`]:
// 親の塊と値の番地が空でない・不変の印が倒れて欄の初期化の印が立つ・書き・読みの借用と共有中の印が無い。共有中の親は、入れる値に
// 共有中の印を立てる今までの道）。速い道は前の札と中身を読み、新しい札と中身を書き、前の値が番地か箱なら実行時の表の
// `CB_DROP_TAGGED` で捨てる。外れた道は値をアリーナへ移したハンドルを今までの格納（`CB_ASSIGN_ATTR_FRESH` / `_IC`）で入れる。

use crate::ast::{BinOp, Expr};
use crate::interpreter::value::tagged_tag as tag;
use crate::type_check::InferredType as T;

use super::owned::ObjTy;
use super::owned_locals::AddrLocal;
use super::owned_stores::MoveInto;
use super::*;

/// 受け手の塊の取り方。
enum Parent {
    /// 番地で持つ `mut` のローカル
    Local(AddrLocal),
    /// 番地で受け取る `mut` 仮引数
    Param,
    /// ほかの名前（ハンドルから塊を取る）
    Handle,
}

/// 受け手の塊を読んだ結果: (速い道の塊〔空なら外れる〕, 外れた道で親のハンドルを作る塊, そのハンドル)。`Parent::Handle` は塊の 2 つ目が空で、
/// ハンドルをそのまま使う。
struct ParentBlock {
    p: String,
    real: Option<String>,
    h: String,
}

impl<'a> GenCtx<'a> {
    /// `object.attr = value` を札つきの欄へ番地のまま移す格納として出す（このファイルの先頭）。当てはまらなければ何も出さずに `false`
    /// （呼ぶ側が今までの道を使う）。
    ///
    /// 例: `n.next = Node(v)`（`mut next: Union[Node, None]`）・`self.label = "#" + str(i)`（`mut label: Union[str, None]`）
    pub(super) fn gen_tagged_obj_store(&mut self, object: &Expr, attr: &str, value: &Expr) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated || self.blk_self.is_some() {
            return false;
        }
        let Some((pclass, parent)) = self.tagged_parent(object) else { return false };
        if let Some((cc, key)) = self.owned_call_of(value) {
            // 値のクラスは表を持つ（欄を持つクラスか raw レイアウトのクラス・どちらも番地で作れる）
            if !self.has_direct_table(&cc) || self.copy_hook_classes.contains(&cc) {
                return false;
            }
            let Some(loc) = self.tagged_slot_accepting(&pclass, attr, &T::NamedInstance(cc)) else { return false };
            self.gen_tagged_child_move(object, &pclass, parent, attr, value, key, loc);
            return true;
        }
        let concat = matches!(value, Expr::BinOp { op: BinOp::Add, left, right, .. } if self.is_concat(left, right))
            || matches!(value, Expr::Str(_));
        if !concat || self.value_ty(value) != Some(T::Str) {
            return false;
        }
        let Some(loc) = self.tagged_slot_accepting(&pclass, attr, &T::Str) else { return false };
        self.gen_tagged_str_move(object, &pclass, parent, attr, value, loc);
        true
    }

    /// 受け手 `object` の (クラス, 塊の取り方)。番地で持つ `let` のローカルと、欄を持たない・表の無いクラスは `None`。
    fn tagged_parent(&self, object: &Expr) -> Option<(String, Parent)> {
        ident_name(object)?;
        let (class, parent) = match self.addr_local_of(object) {
            Some(al) if al.is_let => return None,
            Some(al) => (al.class.clone(), Parent::Local(al)),
            None => match self.mut_addr_param_of(object) {
                Some(c) => (c, Parent::Param),
                None => (self.receiver_class(object)?.class, Parent::Handle),
            },
        };
        (self.slot_classes.contains_key(&class) && self.has_direct_table(&class)).then_some((class, parent))
    }

    /// 受け手の塊を読むコードを出す（値を評価した後で呼ぶ）。
    fn load_tagged_parent(&mut self, object: &Expr, class: &str, parent: &Parent) -> ParentBlock {
        match parent {
            Parent::Local(al) => {
                let (p, h) = self.load_addr_local(al);
                ParentBlock { p: p.clone(), real: Some(p), h }
            }
            Parent::Param => {
                let name = ident_name(object).expect("checked by `tagged_parent`");
                let (p, real, h) = self.addr_param_src(name).expect("a registered parameter");
                ParentBlock { p, real: Some(real), h }
            }
            Parent::Handle => {
                let (ov, ot) = self.gen_expr(object);
                let h = self.to_handle(&ov, ot);
                let p = self.emit_block_ptr(class, &h).expect("checked by `tagged_parent` (`has_direct_table`)");
                ParentBlock { p, real: None, h }
            }
        }
    }

    /// 外れた道で使う親のハンドル。
    fn tagged_parent_handle(&mut self, pb: &ParentBlock) -> String {
        match &pb.real {
            Some(real) => self.owned_inst_handle(real, &pb.h),
            None => pb.h.clone(),
        }
    }

    /// `object.attr = C(..)`（[`Self::gen_tagged_obj_store`] の生成の形）。`key` は値の呼び出しの印、`loc` は欄の (番号, 位置)。
    #[allow(clippy::too_many_arguments)]
    fn gen_tagged_child_move(
        &mut self,
        object: &Expr,
        pclass: &str,
        parent: Parent,
        attr: &str,
        value: &Expr,
        key: usize,
        loc: (usize, usize),
    ) {
        // 値を先に評価し、受け手を後に読む（VM と同じ順・known_bugs.md #70）
        self.owned_build_for.insert(key);
        let (v, vt) = self.gen_expr(value);
        self.owned_build_for.remove(&key);
        if self.terminated {
            return;
        }
        let pb = self.load_tagged_parent(object, pclass, &parent);
        let Some((blk, tmp)) = self.owned_built.get(&v).cloned() else {
            // 値を今までの道で作った（番地で作らない生成・持っている番地で返さなかった）: 親のハンドルへ今までの格納
            if !self.terminated {
                let ph = self.tagged_parent_handle(&pb);
                self.emit_attr_assign_typed(&ph, attr, &v, vt);
            }
            return;
        };
        let fallback = |s: &mut Self| {
            let vh = s.settle_owned(&v, false);
            let ph = s.tagged_parent_handle(&pb);
            s.emit_attr_assign(&ph, attr, &vh);
        };
        let p = pb.p.clone();
        self.emit_child_move_paths(&p, loc, &blk, &tmp, None, MoveInto::Tagged(tag::INST), fallback);
        self.owned_built.remove(&v);
        self.forget_owned_slot(&tmp);
    }

    /// `object.attr = <連結>`（[`Self::gen_tagged_obj_store`] の `str` の形）。結果は一時の `str` の置き場に作る（誤りが積まれれば空のまま →
    /// 外れた道は空のハンドルを入れようとして何もしない）。
    fn gen_tagged_str_move(&mut self, object: &Expr, pclass: &str, parent: Parent, attr: &str, value: &Expr, loc: (usize, usize)) {
        let tmp = match value {
            // リテラルは箇所ごとの箱を使い回す（3-21 の ⅹ）
            Expr::Str(t) => {
                let tmp = self.new_temp_owned_slot(ObjTy::Str);
                self.emit_str_lit_into(&tmp, t.as_bytes());
                tmp
            }
            _ => {
                let cp = self.concat_parts_ir_with(value, false);
                if self.terminated {
                    return;
                }
                let tmp = self.new_temp_owned_slot(ObjTy::Str);
                let arr = self.spill_text_parts(&cp);
                let cb = if cp.has_handles { CB_STR_CONCAT_INTO_H } else { CB_STR_CONCAT_INTO };
                self.call_cb(cb, &[format!("ptr {tmp}"), arr, format!("i32 {}", cp.parts.len())]);
                tmp
            }
        };
        let pb = self.load_tagged_parent(object, pclass, &parent);
        let text = self.fresh_reg();
        self.ec(&format!("{text} = load ptr, ptr {tmp}"));
        let fallback = |s: &mut Self| {
            // 置き場の値をアリーナへ移す（置き場は空になる・空なら `None` のハンドルで、誤りが積まれているので格納は何もしない）
            let vh = s.call_cb(CB_STR_SLOT_GIVE, &[format!("ptr {tmp}")]);
            s.fresh_regs.insert(vh.clone());
            let ph = s.tagged_parent_handle(&pb);
            s.emit_attr_assign(&ph, attr, &vh);
        };
        let p = pb.p.clone();
        self.emit_child_move_paths(&p, loc, &text, &tmp, None, MoveInto::Tagged(tag::STR), fallback);
        self.forget_owned_slot(&tmp);
    }

    /// 速い道の書き込み（[`Self::emit_child_move_paths`] の札つきの欄）: 塊 `p` の `offset` の札つきの欄の前の札と中身を読み、札 `t` と
    /// 番地 `blk` を書き、一時の置き場 `tmp` を空にし（参照は欄へ移した）、前の値が番地か箱（札が `BOOL` より大きい）なら
    /// `CB_DROP_TAGGED` で捨てる（新しい値を置いてから捨てる・3-21 の ⅷ と同じ）。
    pub(super) fn emit_tagged_swap(&mut self, p: &str, offset: usize, blk: &str, t: u64, tmp: &str) {
        let (tp, bp, old_t, old_b, bi, held) =
            (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{tp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {p}, i64 {}", offset + 8));
        self.ec(&format!("{old_t} = load i64, ptr {tp}, align 8"));
        self.ec(&format!("{old_b} = load i64, ptr {bp}, align 8"));
        self.ec(&format!("{bi} = ptrtoint ptr {blk} to i64"));
        self.ec(&format!("store i64 {bi}, ptr {bp}, align 8"));
        self.ec(&format!("store i64 {t}, ptr {tp}, align 8"));
        self.ec(&format!("store ptr null, ptr {tmp}"));
        self.ec(&format!("{held} = icmp ugt i64 {old_t}, {}", tag::BOOL));
        let (bdrop, bnext) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&held, &bdrop, &bnext);
        self.start_block(&bdrop);
        self.call_cb(CB_DROP_TAGGED, &[format!("i64 {old_t}"), format!("i64 {old_b}")]);
        self.br(&bnext);
        self.start_block(&bnext);
    }
}
