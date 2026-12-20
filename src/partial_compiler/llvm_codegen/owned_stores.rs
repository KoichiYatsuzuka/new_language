// llvm_codegen/owned_stores.rs — 作りたての子をフィールドへポインタのまま移す格納（object_memory_plan.md 3-10 の ⅸ）。
//
// `p.c = C(..)` を、子をアリーナに積まずに作り（3-10 の ⅰ・`owned_built`）、親のブロックのスロットへポインタのまま移す。当てはまるのは:
// - `p` がポインタで持つ `mut` のローカル（3-10 の ⅱ）か、ポインタで受け取る `mut` 仮引数（3-10 の ⅶ）
// - `c` がスロットを持つクラスの `mut` の子のインスタンスのスロット（[`GenCtx::child_field_class`]）で、`C` はその宣言のクラスそのもの（`__copy__` を
//   持たない）
// - 値が位置引数だけの `C(..)` か、`C` を持っているポインタで返す関数の呼び出し（3-10 の ⅳ）。どちらも作りたてで、誰とも共有していない
//   （従来の経路の `copy_for_store` も写さない）。変数の値（`p.c = q`）は写す（下の 3-10 の ⅺ）
//
// 出すコード:
// - 高速パス: 親のブロックが取れ（ポインタで持つローカルは領域のポインタ。`mut` 仮引数はエラーが積まれていれば空になる領域 `%_ip_p`）、子をポインタで
//   作れ、親の不変のフラグがクリアされてスロットの初期化のフラグが立ち（スロットの可変のフラグは生成コードが書かないので、初期化済みの `mut` のスロットだけ）、親の
//   管理用の 8 バイトに書き・読みの借用のフラグと共有中のフラグが無いとき: スロットの古い子のポインタを読み、新しい子のポインタを書き（子の参照をスロットへ移す・足さない）、
//   一時領域を空にし、古い子の参照を手放す（最後の参照なら `CB_OBJ_RC_SLOW` が放す）。VM の格納（`store_field_checked`）と同じ結果
// - 外れたときの経路: 子の参照をアリーナへ移したハンドル（従来の経路で作ったならそのハンドル）を、親のハンドルへ今までの格納
//   （`CB_ASSIGN_ATTR_FRESH`）で入れる。経路の中で積んだハンドルは巻き戻す（格納が値を取り出すので残す値は無い）
// - 共有中の親は、格納した値に共有中のフラグを立てる必要があるので従来の経路（`InstWriteGuard` が立てる）。不変のフラグ・未初期化のスロットも
//   従来の経路（同じエラー）
//
// `p.c = q`（3-10 の ⅺ・`q` はポインタで持つ `mut` のローカルかポインタで受け取る `mut` 仮引数で、クラスが `c` の宣言のクラスそのもの。`let` の
// ものは VM のコピーが凍ったフラグも写すが、ポインタで持つ `let` は凍らせていないので外す）: VM の格納と同じコピーを
// `CB_COPY_FOR_STORE` でポインタのまま作り（インタープリターの状態を使わない）、同じ高速パスでスロットへ移す。外れたときの経路は、コピーを作れたならアリーナへ
// 移したハンドルを `CB_ASSIGN_ATTR_FRESH` で、作れなかった（`q` が従来の経路のハンドル・エラーが積まれている）なら `q` のハンドルを今までの
// 格納（写す）で入れる（[`GenCtx::gen_var_child_store`]）。
//
// 子のポインタを覚えた領域は、格納の後で新しい子（高速パス）か空（外れたときの経路）にする: ポインタで持つローカルの `child_block_slots`（3-10 の ⅵ）と、
// `mut` 仮引数の `ap_vars`（3-10 の ⅶ）。ポインタで持つ `mut` のローカルをポインタで受け取る `mut` 仮引数へ渡した呼び出しの後も、呼ばれた側が
// 子を差し替えうるので、そのローカルの子の領域を空にする（[`GenCtx::forget_passed_children`]）。

use crate::ast::{CallArg, Expr};
use crate::interpreter::value::owned_addr::HeapKind;
use std::collections::HashMap;
use super::*;

/// [`GenCtx::emit_child_move_paths`] が書くスロットの種類。
#[derive(Clone, Copy)]
pub(super) enum MoveInto {
    /// 子のインスタンスのスロット（`SlotKind::Inst`・ポインタの 8 バイト）
    Inst,
    /// タグ付きのスロット（`SlotKind::Val`・タグと中身の 16 バイト・3-21 の ⅸ）。値はタグの番号（`tagged_tag::INST` / `STR`）
    Tagged(u64),
}

impl<'a> GenCtx<'a> {
    /// `class.c` へ `ctor(..)` を作りたてのまま移せるか（このファイルの先頭の条件・走査の判定）。`decls` は本体の宣言の数（`ctor` が
    /// ローカルの名前なら外す）。
    ///
    /// 例: `class Body: mut pos: Vec3 ..` の `child_store_ok("Body", "pos", "Vec3", ..)` は真
    pub(super) fn child_store_ok(&self, class: &str, c: &str, ctor: &str, decls: &HashMap<String, usize>) -> bool {
        let Some(cc) = self.child_field_class(class, c) else { return false };
        !decls.contains_key(ctor) && self.child_store_field(class, c, &cc) && self.produces_class(ctor, &cc)
    }

    /// 走査の格納 `p.c = f(..)`（`p` のクラス `class`）が候補の条件を満たす使い方か: `mutable`（`mut` の変数・仮引数）で作りたての子を
    /// 移せる格納（[`Self::child_store_ok`]）か、`c` がポインタから読み書きする数のフィールド（関数の結果を書く・3-10 の ⅱ と同じ）。
    pub(super) fn store_use_ok(&self, class: &str, c: &str, ctor: &str, decls: &HashMap<String, usize>, mutable: bool) -> bool {
        (mutable && self.child_store_ok(class, c, ctor, decls)) || self.num_field_readable(class, c)
    }

    /// 走査の格納 `p.c = q`（`p` のクラス `class`）が候補の条件を満たす使い方か: `mutable` で `c` がコピーを移せる子のスロット（3-10 の ⅺ）か、
    /// `c` がポインタから読み書きする数のフィールド（`p.x = y`・3-10 の ⅱ と同じ）。`q` のクラスは生成のときに見る（違えば従来の経路）。
    pub(super) fn var_store_ok(&self, class: &str, c: &str, mutable: bool) -> bool {
        (mutable && self.child_field_class(class, c).is_some_and(|cc| self.child_store_field(class, c, &cc)))
            || self.num_field_readable(class, c)
    }

    /// [`Self::child_store_field`] の公開の版（走査の判定が使う）。
    pub(super) fn child_store_ok_class(&self, class: &str, c: &str, cc: &str) -> bool {
        self.child_store_field(class, c, cc)
    }

    /// `class.c`（子のクラス `cc`）が、作りたての子を移せるスロットか: `mut` のスロットで、`cc` が `__copy__` を持たない。
    fn child_store_field(&self, class: &str, c: &str, cc: &str) -> bool {
        let mutable = self
            .slot_classes
            .get(class)
            .is_some_and(|sc| sc.fields.iter().any(|(n, m)| n == c && *m));
        mutable && !self.copy_hook_classes.contains(cc)
    }

    /// 名前 `f` の呼び出しが `cc` の作りたての値を作るか（`cc` の生成か、`cc` を持っているポインタで返す関数・3-10 の ⅳ）。
    fn produces_class(&self, f: &str, cc: &str) -> bool {
        f == cc || self.owned_ret_fns.get(f).is_some_and(|rc| rc == cc)
    }

    /// `object.attr = value` を作りたての子をスロットへ移す格納として出す（このファイルの先頭）。当てはまらなければ何も出さずに `false`
    /// （呼ぶ側が従来の経路を使う）。
    pub(super) fn gen_owned_child_store(&mut self, object: &Expr, attr: &str, value: &Expr) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated {
            return false;
        }
        let Some(name) = ident_name(object).map(str::to_string) else { return false };
        // 親: ポインタで持つ `mut` のローカルか、ポインタで受け取る `mut` 仮引数
        let (pclass, local) = match self.addr_local_of(object) {
            Some(al) if !al.is_let => (al.class.clone(), Some(al)),
            Some(_) => return false,
            None => match self.mut_addr_param_of(object) {
                Some(c) => (c, None),
                None => return false,
            },
        };
        let Some(cc) = self.child_field_class(&pclass, attr) else { return false };
        if !self.child_store_field(&pclass, attr, &cc) {
            return false;
        }
        // `p.c = q`（`q` はポインタで持つローカルかポインタで受け取る仮引数・クラスが `cc`）: コピーをポインタで作って移す（3-10 の ⅺ）
        if let Some(q) = ident_name(value) {
            return self.gen_var_child_store(&name, local.as_ref(), &pclass, attr, &cc, value, q);
        }
        // 生成・持っているポインタで返す関数・メソッドの呼び出し（3-10 の ⅳ・ⅻ）
        let Some(key) = self.owned_call_of(value).filter(|(made, _)| *made == cc).map(|(_, k)| k) else { return false };
        let Some((idx, offset)) = self.inst_slot_of(&pclass, attr, &cc) else { return false };
        // ここから先は `false` を返さない。値を先に評価し、レシーバを後に読む（VM と同じ順・known_bugs.md #70）
        self.owned_build_for.insert(key);
        let (v, vt) = self.gen_expr(value);
        self.owned_build_for.remove(&key);
        let (p, real, h) = match &local {
            Some(al) => {
                let (p, h) = self.load_addr_local(al);
                (p.clone(), p, h)
            }
            None => self.addr_param_src(&name).expect("a registered parameter"),
        };
        let cache = match &local {
            Some(_) if self.addr_local_children.get(&name).is_some_and(|cs| cs.iter().any(|c| c == attr)) => {
                Some(self.child_block_slot(&name, attr))
            }
            Some(_) => None,
            // 後で読む所が同じ領域を使うよう、無ければ作る（入口で空）
            None => self.mut_param_child_slot(&name, attr, &cc),
        };
        let Some((blk, tmp)) = self.owned_built.get(&v).cloned() else {
            // 子を従来の経路で作った（ポインタで作らない生成）: 親のハンドルへ今までの格納（作りたての値は写さない）
            if !self.terminated {
                let ph = self.owned_inst_handle(&real, &h);
                self.emit_attr_assign_typed(&ph, attr, &v, vt);
                if let Some(slot) = &cache {
                    self.ec(&format!("store ptr null, ptr {slot}"));
                }
            }
            return true;
        };
        self.emit_owned_child_move(&p, &real, &h, attr, (idx, offset), &v, (&blk, &tmp), cache.as_deref());
        self.owned_built.remove(&v);
        self.forget_owned_slot(&tmp);
        true
    }

    /// `p.c = q`（[`Self::gen_owned_child_store`] の右辺が変数の形・3-10 の ⅺ）。`q` がポインタで持つローカルかポインタで受け取る仮引数でクラスが
    /// `cc` なら、`CB_COPY_FOR_STORE` で VM の格納と同じコピーをポインタで作り（インタープリターの状態を使わない）、[`Self::emit_owned_child_move`] と
    /// 同じ高速パスでスロットへ移す。外れたときの経路は、コピーを作れたならアリーナへ移したハンドルを `CB_ASSIGN_ATTR_FRESH` で（もう写さない）、作れなかった
    /// （`q` が従来の経路のハンドル・エラーが積まれている）なら `q` のハンドルを今までの格納（写す）で入れる。当てはまらなければ何も出さずに `false`。
    #[allow(clippy::too_many_arguments)]
    fn gen_var_child_store(
        &mut self,
        name: &str,
        local: Option<&super::owned_locals::AddrLocal>,
        pclass: &str,
        attr: &str,
        cc: &str,
        value: &Expr,
        q: &str,
    ) -> bool {
        use super::owned::ObjTy;
        let Some(loc) = self.inst_slot_of(pclass, attr, cc) else { return false };
        // 右辺の (本当のブロック〔従来の経路なら空〕, ハンドル)
        // ⚠ 写す元は `mut` のもの（ポインタで持つ `mut` のローカル・ポインタで受け取る `mut` 仮引数）だけ: VM のコピーは凍ったフラグも写す
        //   （`let q = V(..); b.pos = q; b.pos.x = 5.0` は `TypeError`）が、ポインタで持つ `let` のローカル・`let` 仮引数は凍らせていない
        let src = match self.addr_local_of(value) {
            Some(al) if al.class == cc && !al.is_let => {
                let (p, h) = self.load_addr_local(&al);
                Some((p, h))
            }
            Some(_) => None,
            None => match self.addr_param_blocks.get(q) {
                Some((_, _, c)) if c == cc && self.mut_param_blocks.contains(q) => {
                    self.addr_param_src(q).map(|(_, real, h)| (real, h))
                }
                _ => None,
            },
        };
        let Some((sreal, sh)) = src else { return false };
        if self.terminated {
            return true;
        }
        let (p, real, h) = match local {
            Some(al) => {
                let (p, h) = self.load_addr_local(al);
                (p.clone(), p, h)
            }
            None => self.addr_param_src(name).expect("a registered parameter"),
        };
        let cache = match local {
            Some(_) if self.addr_local_children.get(name).is_some_and(|cs| cs.iter().any(|c| c == attr)) => {
                Some(self.child_block_slot(name, attr))
            }
            Some(_) => None,
            None => self.mut_param_child_slot(name, attr, cc),
        };
        // コピー（右辺のブロックが空なら空）。一時領域に持つ（移す前に抜ける経路で放す）
        let snull = self.fresh_reg();
        self.ec(&format!("{snull} = icmp eq ptr {sreal}, null"));
        let (b_copy, b_got) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        self.br_cond(&snull, &b_got, &b_copy);
        self.start_block(&b_copy);
        let made = self.call_cb(CB_COPY_FOR_STORE, &[format!("ptr {sreal}")]);
        let copy_end = self.cur_blk.clone();
        self.br(&b_got);
        self.start_block(&b_got);
        let c = self.fresh_reg();
        self.ec(&format!("{c} = phi ptr [ {made}, %{copy_end} ], [ null, %{from} ]"));
        let tmp = self.new_temp_owned_slot(ObjTy::Instance(cc.to_string()));
        self.ec(&format!("store ptr {c}, ptr {tmp}"));
        let fallback = |s: &mut Self| {
            // コピーを作れたならアリーナへ移して取り出して入れる（もう写さない）、作れなかったなら右辺のハンドルを写して入れる
            let ph = s.owned_inst_handle(&real, &h);
            let cn = s.fresh_reg();
            s.ec(&format!("{cn} = icmp eq ptr {c}, null"));
            let (b_give, b_plain, b_end) = (s.fresh_blk(), s.fresh_blk(), s.fresh_blk());
            s.br_cond(&cn, &b_plain, &b_give);
            s.start_block(&b_give);
            let vh = s.call_cb(CB_OBJ_GIVE_HANDLE, &[format!("ptr {c}"), format!("i32 {}", HeapKind::Instance.code())]);
            s.ec(&format!("store ptr null, ptr {tmp}"));
            s.fresh_regs.insert(vh.clone());
            s.emit_attr_assign(&ph, attr, &vh);
            s.br(&b_end);
            s.start_block(&b_plain);
            // コピーは無い（領域は初めから空。経路によらず書くので、後始末の経路のたどり〔単体テスト〕と合う）
            s.ec(&format!("store ptr null, ptr {tmp}"));
            let qh = s.owned_inst_handle(&sreal, &sh);
            s.emit_attr_assign(&ph, attr, &qh);
            s.br(&b_end);
            s.start_block(&b_end);
        };
        self.emit_child_move_paths(&p, loc, &c, &tmp, cache.as_deref(), MoveInto::Inst, fallback);
        self.forget_owned_slot(&tmp);
        true
    }

    /// `a.b.c = q`（レシーバ `object` が属性 `a.b`・`c` は `a.b` のクラスのコピーを移せる子のインスタンスのスロット・`q` はそのクラスの値の名前・
    /// object_memory_plan.md 3-24 の ⅺ）を、`a.b` をアリーナに積まず、親のスロットから読んだ子のブロック（[`BlockSrc::Field`]）のスロットへ、
    /// [`Self::gen_var_child_store`] と同じく `CB_COPY_FOR_STORE` で作ったコピーを移す。`q` はポインタで持つローカル・ポインタで受け取る仮引数・
    /// ハンドルの変数（ブロックは `CB_INST_BLOCK`・変数のブロックの領域に覚える）のどれでもよい（`let` でも: 格納のコピーは凍ったフラグを外す・
    /// `Interpreter::store_copy`）。外れたときの経路は `a.b` を読み、コピーを作れたならアリーナへ移したハンドルを `CB_ASSIGN_ATTR_FRESH` で、作れなかった
    /// なら `q` のハンドルを今までの格納（写す）で入れる（経路の中で巻き戻す）。出したら `true`、当てはまらなければ何も出さずに `false`（呼ぶ側の
    /// 従来の経路は `CB_ASSIGN_PATH_IC`）。評価の順は `q` → `a` → `a.b` → コピー → 書き込み（値が先・名前の評価は何も起こさない）。
    ///
    /// 例: `o.inner.tag = t`（`t: Tag`・`inner: Inner`・`tag: Tag`）
    pub(super) fn gen_nested_child_store(&mut self, object: &Expr, attr: &str, value: &Expr) -> bool {
        use super::owned::ObjTy;
        let Expr::Attr { object: parent, attr: pattr, .. } = object else { return false };
        if self.typed_mode || self.blk_mode || self.terminated || self.blk_self.is_some() {
            return false;
        }
        let Some(q) = ident_name(value).map(str::to_string) else { return false };
        let Some(class) = self.receiver_class(object).map(|r| r.class) else { return false };
        let Some(cc) = self.child_field_class(&class, attr) else { return false };
        if !self.child_store_field(&class, attr, &cc) || self.direct_class_desc(&class).is_none() {
            return false;
        }
        let Some(loc) = self.inst_slot_of(&class, attr, &cc) else { return false };
        // 値のクラスがスロットの宣言のクラスそのもの（違えば従来の経路）
        let local = self.addr_local_of(value);
        let vclass = match &local {
            Some(al) => Some(al.class.clone()),
            None => self.receiver_class(value).map(|r| r.class),
        };
        if vclass.as_deref() != Some(cc.as_str()) || self.direct_class_desc(&cc).is_none() {
            return false;
        }
        // 値（の本当のブロック〔従来の経路なら空〕とハンドル）を先に
        let param = self.addr_param_blocks.get(&q).is_some_and(|(_, _, c)| *c == cc);
        let (sreal, sh) = match &local {
            Some(al) => self.load_addr_local(al),
            None if param => {
                let (_, real, h) = self.addr_param_src(&q).expect("a registered parameter");
                (real, h)
            }
            None => {
                let (v, t) = self.gen_expr(value);
                let h = self.to_handle(&v, t);
                (self.emit_block_ptr(&cc, &h).expect("`direct_class_desc` checked the class table"), h)
            }
        };
        let pclass = self.receiver_class(parent).map(|r| r.class);
        let (pv, pt) = self.gen_expr(parent);
        let ph = self.to_handle(&pv, pt);
        let src = BlockSrc::Field { parent_h: &ph, attr: pattr, pclass: pclass.as_deref() };
        let (p, ic) = self.emit_block_src(&class, src).expect("`direct_class_desc` checked the class table");
        if self.terminated {
            return true;
        }
        // コピー（値のブロックが空なら空）。一時領域に持つ（移す前に抜ける経路で放す）
        let snull = self.fresh_reg();
        self.ec(&format!("{snull} = icmp eq ptr {sreal}, null"));
        let (b_copy, b_got) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        self.br_cond(&snull, &b_got, &b_copy);
        self.start_block(&b_copy);
        let made = self.call_cb(CB_COPY_FOR_STORE, &[format!("ptr {sreal}")]);
        let copy_end = self.cur_blk.clone();
        self.br(&b_got);
        self.start_block(&b_got);
        let c = self.fresh_reg();
        self.ec(&format!("{c} = phi ptr [ {made}, %{copy_end} ], [ null, %{from} ]"));
        let tmp = self.new_temp_owned_slot(ObjTy::Instance(cc.clone()));
        self.ec(&format!("store ptr {c}, ptr {tmp}"));
        let fallback = |s: &mut Self| {
            let oh = s.block_src_handle(src, ic);
            let cn = s.fresh_reg();
            s.ec(&format!("{cn} = icmp eq ptr {c}, null"));
            let (b_give, b_plain, b_end) = (s.fresh_blk(), s.fresh_blk(), s.fresh_blk());
            s.br_cond(&cn, &b_plain, &b_give);
            s.start_block(&b_give);
            let vh = s.call_cb(CB_OBJ_GIVE_HANDLE, &[format!("ptr {c}"), format!("i32 {}", HeapKind::Instance.code())]);
            s.ec(&format!("store ptr null, ptr {tmp}"));
            s.fresh_regs.insert(vh.clone());
            s.emit_attr_assign(&oh, attr, &vh);
            s.br(&b_end);
            s.start_block(&b_plain);
            s.ec(&format!("store ptr null, ptr {tmp}"));
            let qh = s.owned_inst_handle(&sreal, &sh);
            s.emit_attr_assign(&oh, attr, &qh);
            s.br(&b_end);
            s.start_block(&b_end);
        };
        self.emit_child_move_paths(&p, loc, &c, &tmp, None, MoveInto::Inst, fallback);
        self.forget_owned_slot(&tmp);
        true
    }

    /// 高速パスと外れたときの経路を出す（[`Self::gen_owned_child_store`]）。`p` は高速パスの親のブロック（空なら外れる）、`real` / `h` は外れたときの経路で親の
    /// ハンドルを作るブロックとハンドル、`loc` はスロットの (番号, ブロックの先頭からの位置)、`v` は子の値（従来の経路で作ったならそのハンドル）、`child` は
    /// (子の持っているポインタ〔従来の経路なら空〕, 一時領域)、`cache` は子のポインタを覚えた領域。
    #[allow(clippy::too_many_arguments)]
    fn emit_owned_child_move(
        &mut self,
        p: &str,
        real: &str,
        h: &str,
        attr: &str,
        loc: (usize, usize),
        v: &str,
        child: (&str, &str),
        cache: Option<&str>,
    ) {
        let (blk, tmp) = child;
        // 従来の経路: 子をアリーナへ移したハンドルを親のハンドルへ格納する（作りたての値は取り出して入れる）
        let fallback = |s: &mut Self| {
            let vh = s.settle_owned(v, false);
            let ph = s.owned_inst_handle(real, h);
            s.emit_attr_assign(&ph, attr, &vh);
        };
        self.emit_child_move_paths(p, loc, blk, tmp, cache, MoveInto::Inst, fallback);
    }

    /// 子の持っているポインタ `blk`（一時領域 `tmp` が持つ・空でありうる）を親のブロック `p` のスロット `loc`（(番号, 位置)）へ移す高速パスと、外れたときの経路
    /// `fallback`（巻き戻す経路の中で出す・今までの格納）を出す。条件は、親のブロックと子のポインタが空でなく、親の不変のフラグがクリアされてスロットの初期化のフラグが
    /// 立ち、管理用の 8 バイトに書き・読みの借用と共有中のフラグが無いこと。子のポインタを覚えた領域 `cache` は、高速パスなら新しい子・外れたときの経路なら空にする。
    /// `into` はスロットの種類: 子のインスタンスのスロット（ポインタの 8 バイト）か、タグ付きのスロット（タグと中身の 16 バイト・object_memory_plan.md 3-21 の ⅸ）。タグ付きのスロット
    /// では `blk` は `str` のボックスのポインタでもよい（タグは `into` が持つ）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_child_move_paths(
        &mut self,
        p: &str,
        loc: (usize, usize),
        blk: &str,
        tmp: &str,
        cache: Option<&str>,
        into: MoveInto,
        fallback: impl FnOnce(&mut Self),
    ) {
        if self.terminated {
            return;
        }
        let (idx, offset) = loc;
        let (bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.emit_slot_writable_branch(p, idx, Some(blk), &bfast, &bslow);

        // 古い子と入れ替え、子の参照をスロットへ移す（足さない）。古い子の参照を手放す
        self.start_block(&bfast);
        match into {
            MoveInto::Inst => {
                let (fp, old) = (self.fresh_reg(), self.fresh_reg());
                self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
                self.ec(&format!("{old} = load ptr, ptr {fp}, align 8"));
                self.ec(&format!("store ptr {blk}, ptr {fp}, align 8"));
                self.ec(&format!("store ptr null, ptr {tmp}"));
                self.emit_rc(&old, HeapKind::Instance, -1);
            }
            MoveInto::Tagged(t) => self.emit_tagged_swap(p, offset, blk, t, tmp),
        }
        // 覚えた子のポインタは新しい子（手放す呼び出しの後で書く: 呼び出しの後で領域を空にする命令より後）
        if let Some(slot) = cache {
            self.ec(&format!("store ptr {blk}, ptr {slot}"));
        }
        self.br(&bdone);

        // 従来の経路（経路の中で積んだハンドルは巻き戻す: 格納が値を取り出すか写すので残す値は無い）
        self.start_block(&bslow);
        let region = self.begin_fallback_region();
        fallback(self);
        self.end_fallback_region(region);
        if let Some(slot) = cache {
            self.ec(&format!("store ptr null, ptr {slot}"));
        }
        self.br(&bdone);

        self.start_block(&bdone);
    }

    /// 親のブロック `p` の `idx` 番目のスロットへ書いてよいなら `bfast`、ほかは `bslow` へ分かれるコードを出す（[`Self::emit_child_move_paths`] の条件）:
    /// 親のブロック（と値のポインタ `value`）が空でなく、親の不変のフラグがクリアされてスロットの初期化のフラグが立ち、管理用の 8 バイトに書き・読みの借用と共有中のフラグが無い。
    pub(super) fn emit_slot_writable_branch(&mut self, p: &str, idx: usize, value: Option<&str>, bfast: &str, bslow: &str) {
        use crate::interpreter::value::block;
        let init_bit = block::init_bit(idx);
        let (bchk, bword) = (self.fresh_blk(), self.fresh_blk());
        // 親のブロックと値のポインタがどちらも空でない
        let pnull = self.fresh_reg();
        self.ec(&format!("{pnull} = icmp eq ptr {p}, null"));
        let stop = match value {
            Some(v) => {
                let (cnull, either) = (self.fresh_reg(), self.fresh_reg());
                self.ec(&format!("{cnull} = icmp eq ptr {v}, null"));
                self.ec(&format!("{either} = or i1 {pnull}, {cnull}"));
                either
            }
            None => pnull,
        };
        self.br_cond(&stop, bslow, &bchk);

        // 不変のフラグがクリアされ、スロットの初期化のフラグが立っている
        self.start_block(&bchk);
        let flp = self.block_flags_ptr(p);
        let (head, m, ok) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        // LLVM の整数の定数は符号つきの 10 進で書く
        self.ec(&format!("{m} = and i64 {head}, {}", (block::IMMUTABLE | init_bit) as i64));
        self.ec(&format!("{ok} = icmp eq i64 {m}, {}", init_bit as i64));
        self.br_cond(&ok, &bword, bslow);

        // 管理用の 8 バイトに書き・読みの借用のフラグと共有中のフラグが無い
        self.start_block(&bword);
        let free = self.emit_unshared_free(p);
        self.br_cond(&free, bfast, bslow);
    }

    /// 自由関数の直接呼び出しの引数 `args` のうちポインタで持つ `mut` のローカルの名前（[`Self::forget_passed_children`] へ渡す）。
    pub(super) fn passed_mut_locals(&self, args: &[CallArg]) -> Vec<String> {
        args.iter()
            .filter_map(|a| {
                let n = ident_name(a.expr())?;
                self.addr_locals.get(n).filter(|al| !al.is_let).map(|_| n.to_string())
            })
            .collect()
    }

    /// 呼び出しの後: ポインタで持つ `mut` のローカル `names` の子のポインタの領域を空にする（ポインタで受け取る `mut` 仮引数へ渡したなら、呼ばれた側が
    /// 子を差し替えうる・3-10 の ⅸ）。
    pub(super) fn forget_passed_children(&mut self, names: &[String]) {
        if self.terminated {
            return;
        }
        for n in names {
            for c in self.addr_local_children.get(n).cloned().unwrap_or_default() {
                let slot = self.child_block_slot(n, &c);
                self.ec(&format!("store ptr null, ptr {slot}"));
            }
        }
    }
}
