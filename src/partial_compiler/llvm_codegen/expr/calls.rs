// llvm_codegen/expr/calls.rs — 呼び出し式の生成（関数・クラスの生成・ハンドルの呼び出し）。

use super::*;

impl<'a> GenCtx<'a> {
    /// ハンドル ABI（[`Self::gen_call`]）で呼んでから、戻り値型に応じて**開けて返す**（#64）。
    ///
    /// `Ty::Float` はここへ来ない（呼び出し側が `double` 直返しの高速経路を選ぶ）。
    /// ⚠ #64 以前は関数版とメソッド版に逐語で同じものが書かれていた。
    fn gen_call_unwrapped(&mut self, func: &Expr, args: &[CallArg], ret_ty: Ty, site: CallSite<'_>) -> (String, Ty) {
        let h = self.gen_call(func, args, site);
        match ret_ty {
            Ty::Int => {
                let r = self.call_cb(CB_TO_INT, &[format!("i64 {h}")]);
                (r, Ty::Int)
            }
            _ => (h, Ty::Handle),
        }
    }

    /// `Class(args)` を、数値の引数をボックスに入れずに作ったばかりのインスタンスのポインタへ直接書いて作る（copy_alloc_speed_plan.md
    /// 7-11）。出せなければ何も出さずに `None`（呼ぶ側が今の `CB_CONSTRUCT_IC` を使う）。
    ///
    /// 出せるのは、`class` がこのモジュールの raw レイアウトのクラスで、`__init__` がパーサの合成したもの
    /// （`StaticRawClass::auto_init`）、引数（位置引数・評価済みの `arg_exprs`）の数がその仮引数と同じで、どの引数も格納先の
    /// フィールドに同じ種類の数として入るとき（[`raw_store_conv`]。`int` を `float` のフィールドへ渡す形は型検査が止めるので
    /// 出さない）。出すコード:
    /// 1. `CB_NEW_INSTANCE`: インスタンスを作ってアリーナに積み、先頭のブロックのポインタを返す。クラスが表のとおりでない・合成した
    ///    `__init__` の格納の順が違うときは 0（何も作らない）。`owned`（外の生成がスロットへ移す子・object_memory_plan.md 3-10 の ⅰ）なら
    ///    `CB_ALLOC_INSTANCE` でアリーナに積まずに作り、持っているポインタを一時領域に持つ（結果は `owned_built`・[`Self::settle_owned`]）
    /// 2. 作れたら、引数を幅に合わせて（切り詰め・丸め）ポインタへ書き、初期化のフラグをまとめて立てる。`store_auto_init` の格納
    ///    （束縛は数なのでそのまま・格納の検査は作ったばかりのインスタンスなので通る）と同じ結果
    /// 3. 作れなければ、引数をボックスに入れて今までの `CB_CONSTRUCT_IC` を呼ぶ（**同じセル**を渡す。結果もエラーも今までと同じ）
    /// ⚠ 引数は呼ぶ前に評価してある（評価の順は今までと同じ）。ポインタは 2 の間だけ使う（間にコールバックを挟まない）。
    fn emit_direct_construct(&mut self, class: &str, arg_exprs: &[(String, Ty)], mask: u32, owned: bool) -> Option<String> {
        use crate::interpreter::value::block;
        if self.terminated {
            return None;
        }
        let rc = self.raw_classes.get(class)?;
        let order = rc.auto_init.as_ref()?;
        if order.is_empty() || order.len() != arg_exprs.len() {
            return None;
        }
        let mut stores = Vec::with_capacity(order.len());
        for (&idx, (v, vt)) in order.iter().zip(arg_exprs) {
            let desc = rc.layout.fields[idx];
            let (ity, conv) = crate::partial_compiler::llvm_codegen::context::raw_store_conv(desc.width, *vt)?;
            stores.push((desc, ity, conv, v.clone()));
        }
        let init_bits = order.iter().fold(0u64, |b, &i| b | block::init_bit(i));
        let n = order.len();
        let table = self.direct_class_desc(class)?;
        let ord = format!("{table}_ord");
        // セルは従来の経路（`CB_CONSTRUCT_IC`）と共有する（どちらもクラスの型記述子のポインタを入れる）。照合のセルは別（確かめた
        // クラスを覚える）
        let cell = self.ic_cell();
        let checked = self.ic_cell();
        let name = self.str_const(class.as_bytes());
        let len = class.len();
        // ⚠ 番号（レジスタ・区画）を振る順は今までと同じに保つ（アリーナに積む経路の生成 IR を変えない・`compare_native_ir.ps1`）
        let (bfast, bslow, bdone, h, p, slot);
        if owned {
            let al = self.new_temp_owned_slot(super::super::owned::ObjTy::Instance(class.to_string()));
            let pa = self.emit_alloc_instance(class, &[
                cell.clone(), checked, name.clone(), format!("i32 {len}"), table, ord, format!("i32 {n}"),
            ]);
            let made = self.fresh_reg();
            self.ec(&format!("{made} = icmp ne ptr {pa}, null"));
            (bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
            self.br_cond(&made, &bfast, &bslow);
            self.start_block(&bfast);
            self.ec(&format!("store ptr {pa}, ptr {al}"));
            (h, p, slot) = ("0".to_string(), pa, Some(al));
        } else {
            let out = format!("%_nio{}", self.reg);
            self.reg += 1;
            self.ea(&format!("{out} = alloca ptr, align 8"));
            let ha = self.call_cb(CB_NEW_INSTANCE, &[
                cell.clone(), checked, name.clone(), format!("i32 {len}"), table, ord, format!("i32 {n}"), format!("ptr {out}"),
            ]);
            let made = self.fresh_reg();
            self.ec(&format!("{made} = icmp ne i64 {ha}, 0"));
            (bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
            self.br_cond(&made, &bfast, &bslow);
            self.start_block(&bfast);
            let pa = self.fresh_reg();
            self.ec(&format!("{pa} = load ptr, ptr {out}, align 8"));
            (h, p, slot) = (ha, pa, None);
        }
        for (desc, ity, conv, v) in &stores {
            let stored = match conv {
                None => v.clone(),
                Some(op) => {
                    let c = self.fresh_reg();
                    self.ec(&format!("{c} = {op} {v} to {ity}"));
                    c
                }
            };
            let fp = self.fresh_reg();
            self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {}", block::field_offset(desc.byte_offset)));
            self.ec(&format!("store {ity} {stored}, ptr {fp}, align {}", desc.width.byte_width()));
        }
        let flp = self.block_flags_ptr(&p);
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        let head2 = self.fresh_reg();
        // LLVM の整数の定数は符号つきの 10 進で書く
        self.ec(&format!("{head2} = or i64 {head}, {}", init_bits as i64));
        self.ec(&format!("store i64 {head2}, ptr {flp}, align 8"));
        let bfast_end = self.cur_blk.clone();
        self.br(&bdone);

        self.start_block(&bslow);
        let handles: Vec<String> = arg_exprs.iter().map(|(v, vt)| self.to_handle(v, *vt)).collect();
        let arr = self.spill_handle_array(&handles, "kargs");
        self.emit_fresh_mask(&handles);
        let h2 = self.call_cb(CB_CONSTRUCT_IC, &[
            cell, name, format!("i32 {len}"), format!("ptr {arr}"), format!("i32 {n}"), format!("i32 {mask}"),
        ]);
        let bslow = self.cur_blk.clone();
        self.br(&bdone);

        self.start_block(&bdone);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {h}, %{bfast_end} ], [ {h2}, %{bslow} ]"));
        // ブロックのポインタ（従来の経路を通ったら null・外の生成がポインタのスロットへ移す・3-1 の ⅳ の ②）
        let blk = self.fresh_reg();
        self.ec(&format!("{blk} = phi ptr [ {p}, %{bfast_end} ], [ null, %{bslow} ]"));
        self.built_blocks.insert(r.clone(), (blk.clone(), class.to_string()));
        match slot {
            // アリーナに積んでいない（ポインタが null でなければ `r` は 0）。外の生成がスロットへ移すか、`settle_owned` でアリーナへ移す
            Some(slot) => {
                self.owned_built.insert(r.clone(), (blk, slot));
            }
            None => {
                // どちらの経路も作りたての値を新しいスロットに積む（`CB_CONSTRUCT_IC` と同じ・12-1）。生成の結果（3-1 の ⅳ の ①）
                self.fresh_regs.insert(r.clone());
                self.built_regs.insert(r.clone());
            }
        }
        Some(r)
    }

    /// `Class(args)` を、スロットを持つクラス（`slot_classes`・3-1 の ⅰ）について生成コードの中で作る（object_memory_plan.md 3-1 の ⅳ の ②）。
    /// 出せなければ何も出さずに `None`（呼ぶ側が今の `CB_CONSTRUCT_ARGS(_BUILT)` を使う。⚠ `None` のとき `owned_built` の引数は
    /// 触っていない・呼ぶ側が [`Self::settle_owned`] する）。
    ///
    /// 出せるのは、`class` がスロットを持つクラスで、`__init__` がパーサの合成したもの（`StaticSlotClass::auto_init`）、引数の数がその
    /// 仮引数と同じで、少なくとも 1 つの引数をポインタへ書けるとき。引数ごとに:
    /// - `float` / `int` のスロットへ同じ種類の数: ポインタへ書く（`store_auto_init` の `fill_empty_field` と同じ結果）
    /// - ポインタのスロット（`SlotKind::Inst`）へ、宣言の型と同じクラスをポインタへ書いて作ったばかりの値（`built_blocks`・`__copy__` を持たない
    ///   クラス）: 子のブロックのポインタをスロットへ書く。子がアリーナに積んだ値なら子の参照カウントを 1 足す（アリーナのスロットの参照は後の片付けで減る）。
    ///   アリーナに積まずに作った子（`owned_built`・3-10 の ⅰ）は、子の持っているポインタの参照をスロットへ移す（足さない・一時領域を空にする）。
    ///   `store_auto_init` の格納（束縛は共有していない値なので写さない・フリーズの解除は作ったばかりなので何もしない・格納も写さない）と
    ///   同じ結果
    /// - ほか（文字列・`list`・真偽値・変数のインスタンスなど）: `CB_INIT_SLOTS` が合成した `__init__` と同じ規則で格納する
    ///
    /// 出すコード: 移す子のブロックがどれも null でなければ `CB_NEW_INSTANCE`（計画のスロットの可変のフラグも立てる）→ 残りの引数があれば
    /// `CB_INIT_SLOTS` → ポインタへ書いて初期化のフラグを立てる。どこかで外れたら（クラスが表のとおりでない・`__cast__` が起きうる引数）今までの
    /// `CB_CONSTRUCT_ARGS(_BUILT)`（**同じセル**。作りかけのインスタンスは捨てる。アリーナに積まずに作った子はそこでアリーナへ移す）。
    /// ⚠ `CB_INIT_SLOTS` が格納した後は戻らない（利用者の `__copy__` を 2 度呼ばない）。
    /// `owned`（この生成も外の生成がスロットへ移す子・3-10 の ⅰ）なら `CB_ALLOC_INSTANCE` / `CB_INIT_SLOTS_AT` でアリーナに積まずに作る
    /// （[`Self::emit_direct_construct`] と同じ）。
    /// 合成した `__init__` で作るインスタンスを、格納する前の状態で持っているポインタとして作る（`CB_ALLOC_INSTANCE` の引数 `args`: セル・
    /// 照合のセル・名前・長さ・表・順・数）。結果はブロックのポインタか null（外れ: 呼ぶ側は従来の経路へ）。
    /// クラスの型記述子を DLL に出し（3-19 の ⅲ）既定値の無いクラスなら、先に `@_ar_inst_new`（`heap_ops`・3-23 の ⅱ）で型記述子だけから作り
    /// （照合のセルがその型記述子を覚えていれば・3-19 の ⅳ）、作れなければ `CB_ALLOC_INSTANCE`（箇所のクラスを確かめてセルに覚える）。
    /// 可変のフラグの bit は、合成した `__init__` の格納の順のスロットのうち `mut` のスロット（`new_direct_instance` の計画と同じ: 照合が確かめる）。
    fn emit_alloc_instance(&mut self, class: &str, args: &[String]) -> String {
        use crate::interpreter::value::DESC_NO_DEFAULTS;
        let fast = self.class_desc_global(class).filter(|(_, d)| d.flags & DESC_NO_DEFAULTS != 0).map(|(g, d)| (g, d.clone()));
        let Some((g, d)) = fast else { return self.call_cb(CB_ALLOC_INSTANCE, args) };
        let mut_bits: u64 = match self.slot_classes.get(class) {
            Some(sc) => sc
                .auto_init
                .iter()
                .flatten()
                .filter(|&&i| sc.fields.get(i).is_some_and(|f| f.1))
                .fold(0, |b, &i| b | 1u64 << i),
            None => 0,
        };
        // 型記述子だけで作るのは生成コード（`heap_ops` の `@_ar_inst_new`・exe の確保の関数を直接呼ぶ・3-23 の ⅱ）
        let p1 = self.call_inst_new(&g, &d, &args[1], mut_bits);
        let miss = self.fresh_reg();
        self.ec(&format!("{miss} = icmp eq ptr {p1}, null"));
        let from = self.cur_blk.clone();
        let (bold, bjoin) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&miss, &bold, &bjoin);
        self.start_block(&bold);
        let p2 = self.call_cb(CB_ALLOC_INSTANCE, args);
        let old_end = self.cur_blk.clone();
        self.br(&bjoin);
        self.start_block(&bjoin);
        let p = self.fresh_reg();
        self.ec(&format!("{p} = phi ptr [ {p1}, %{from} ], [ {p2}, %{old_end} ]"));
        p
    }

    /// 作りかけのインスタンスのブロック `p` のフィールドから `calc` を計算する（`i64`）。あふれないと分かっている（`StaticSlotClass::calcs`）。
    fn emit_init_calc(&mut self, p: &str, slots: &[crate::interpreter::value::SlotDesc], calc: &crate::interpreter::value::InitCalc) -> String {
        use crate::ast::ListElemKind;
        use crate::interpreter::value::{block, InitCalc};
        let at = |c: &mut Self, i: usize| {
            let fp = c.fresh_reg();
            c.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {}", block::field_offset(slots[i].word as usize * 8)));
            fp
        };
        match calc {
            InitCalc::Int(n) => n.to_string(),
            InitCalc::Slot(i) => {
                let fp = at(self, *i);
                let r = self.fresh_reg();
                self.ec(&format!("{r} = load i64, ptr {fp}, align 8"));
                r
            }
            InitCalc::Len(i) => {
                let fp = at(self, *i);
                let elem = match slots[*i].elem {
                    ListElemKind::F64 => Ty::Float,
                    ListElemKind::I64 => Ty::Int,
                    ListElemKind::Val | ListElemKind::Obj => return self.call_cb(CB_LIST_LEN, &[format!("ptr {fp}")]),
                };
                let (n, neg) = (self.fresh_reg(), self.fresh_reg());
                let tag = super::super::owned_lists::list_tag(elem);
                self.ec(&format!("{n} = call i64 @_ar_list_len_num(ptr {fp}, i64 {tag})"));
                self.ec(&format!("{neg} = icmp slt i64 {n}, 0"));
                // 数の配列に詰めていない `list`
                let (b_other, b_done) = (self.fresh_blk(), self.fresh_blk());
                let from = self.cur_blk.clone();
                self.br_cond(&neg, &b_other, &b_done);
                self.start_block(&b_other);
                let m = self.call_cb(CB_LIST_LEN, &[format!("ptr {fp}")]);
                let other_end = self.cur_blk.clone();
                self.br(&b_done);
                self.start_block(&b_done);
                let r = self.fresh_reg();
                self.ec(&format!("{r} = phi i64 [ {n}, %{from} ], [ {m}, %{other_end} ]"));
                r
            }
            InitCalc::Neg(e) => {
                let v = self.emit_init_calc(p, slots, e);
                let r = self.fresh_reg();
                self.ec(&format!("{r} = sub i64 0, {v}"));
                r
            }
            InitCalc::Sum(l, minus, rhs) => {
                let (l, rhs) = (self.emit_init_calc(p, slots, l), self.emit_init_calc(p, slots, rhs));
                let r = self.fresh_reg();
                self.ec(&format!("{r} = {} i64 {l}, {rhs}", if *minus { "sub" } else { "add" }));
                r
            }
        }
    }

    fn emit_slot_construct(&mut self, class: &str, arg_exprs: &[(String, Ty)], mask: u32, owned: bool) -> Option<String> {
        use crate::interpreter::value::{block, SlotKind};
        use super::super::owned::ObjTy;
        use crate::interpreter::value::owned_addr::HeapKind;
        enum Put {
            Num(&'static str, u32),
            /// (子のブロック, 8 バイトの値, アリーナに積まずに作った子の一時領域)
            Move(String, u32, Option<String>),
            /// (領域へ作った `str` の一時領域, 8 バイトの値)（3-14 の ⅲ）
            StrMove(String, u32),
            /// (ポインタで持つ数の `list` のローカルのブロック, 8 バイトの値, 要素の型, コピーの〔ポインタ, 一時領域〕・作ってから入れる)（3-14 の ⅲ）
            ListCopy(String, u32, Ty, Option<(String, String)>),
            /// 数・真偽値・`None` をタグ付きのスロットへ（8 バイトの値・3-21 の ⅺ）
            Tagged(u32),
            Rest,
        }
        if self.terminated {
            return None;
        }
        let sc = self.slot_classes.get(class)?;
        let calcs: Vec<_> = sc.calcs.iter().map(|(i, c)| (sc.slots[*i].word, *i, c.clone())).collect();
        let slots = if calcs.is_empty() { Vec::new() } else { sc.slots.clone() };
        let order = sc.auto_init.clone().filter(|o| !o.is_empty() && o.len() == arg_exprs.len() && o.len() <= 31)?;
        let mut puts = Vec::with_capacity(order.len());
        // タグ付きのスロットへ移す子・`str` のタグ（3-21 の ⅺ・`Put::Move` / `Put::StrMove` のスロットがタグ付きのとき）
        let mut tags: Vec<Option<u64>> = Vec::with_capacity(order.len());
        let (mut skip, mut init_bits) = (0u32, 0u64);
        for (i, (&idx, (v, vt))) in order.iter().zip(arg_exprs).enumerate() {
            let d = sc.slots[idx];
            let mut tagged = None;
            let put = match (d.kind, vt) {
                (SlotKind::F64, Ty::Float) => Put::Num("double", d.word),
                (SlotKind::I64, Ty::Int) => Put::Num("i64", d.word),
                // 昇格・型の違う数は従来の経路（`store_auto_init` の変換とエラー）
                (SlotKind::F64 | SlotKind::I64, Ty::Int | Ty::Float) => return None,
                (SlotKind::Inst, Ty::Handle) => match (self.built_blocks.get(v), sc.inst_types[idx].as_ref()) {
                    (Some((blk, c)), Some(t)) if c == t && !self.copy_hook_classes.contains(c) => {
                        Put::Move(blk.clone(), d.word, self.owned_built.get(v).map(|(_, al)| al.clone()))
                    }
                    _ => Put::Rest,
                },
                (SlotKind::Str, _) if self.str_built.contains_key(v) => Put::StrMove(self.str_built[v].clone(), d.word),
                (SlotKind::List, Ty::Handle) => match self.num_list_field_arg(class, idx, v) {
                    Some(l) => Put::ListCopy(v.clone(), d.word, l.elem, None),
                    None => Put::Rest,
                },
                // タグ付きのスロット（`Any`・Union・3-21 の ⅺ）: 宣言の型が値の型そのものを受けるとき、数・真偽値・`None` は中身の 8 バイトで、
                // 領域へ作った `str` と作りたてのインスタンスはポインタで（`store_auto_init` はタグ付きのスロットの値を変えずに置く）
                (SlotKind::Val, _) => {
                    use crate::interpreter::value::tagged_tag as tag;
                    use crate::type_check::InferredType as T;
                    if Self::tagged_scalar_ty(v, *vt).is_some_and(|w| self.tagged_field_accepts(class, idx, &w)) {
                        Put::Tagged(d.word)
                    } else if self.str_built.contains_key(v) && self.tagged_field_accepts(class, idx, &T::Str) {
                        tagged = Some(tag::STR);
                        Put::StrMove(self.str_built[v].clone(), d.word)
                    } else {
                        match self.built_blocks.get(v) {
                            Some((blk, c))
                                if !self.copy_hook_classes.contains(c)
                                    && self.tagged_field_accepts(class, idx, &T::NamedInstance(c.clone())) =>
                            {
                                tagged = Some(tag::INST);
                                Put::Move(blk.clone(), d.word, self.owned_built.get(v).map(|(_, al)| al.clone()))
                            }
                            _ => Put::Rest,
                        }
                    }
                }
                _ => Put::Rest,
            };
            if !matches!(put, Put::Rest) {
                skip |= 1 << i;
                init_bits |= block::init_bit(idx);
            }
            puts.push(put);
            tags.push(tagged);
        }
        if skip == 0 {
            return None;
        }
        let table = self.direct_class_desc(class)?;
        // ここから先は `None` を返さない。スロットへ移さないアリーナに積まずに作った子は、先にアリーナへ移す（`CB_INIT_SLOTS` が読む）
        let mut args: Vec<(String, Ty)> = arg_exprs.to_vec();
        for (put, a) in puts.iter().zip(args.iter_mut()) {
            if matches!(put, Put::Rest) {
                a.0 = self.settle_owned(&a.0, true);
            }
        }
        let has_rest = puts.iter().any(|p| matches!(p, Put::Rest));
        let n = order.len();
        let ord = format!("{table}_ord");
        // セルは従来の経路（`CB_CONSTRUCT_ARGS(_BUILT)`）と共有する（どちらもクラスの型記述子のポインタを入れる）。照合のセルは別
        let cell = self.ic_cell();
        let checked = self.ic_cell();
        let name = self.str_const(class.as_bytes());
        let len = class.len();
        // ⚠ 番号を振る順は今までと同じ（[`Self::emit_direct_construct`]）
        let out = (!owned).then(|| {
            let out = format!("%_nio{}", self.reg);
            self.reg += 1;
            self.ea(&format!("{out} = alloca ptr, align 8"));
            out
        });
        let (btry, bfill, binl, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        // 移す子のブロックがどれも取れていること（子が従来の経路で作られたら null）。領域へ作った `str` はボックスがあること（空ならエラーが積まれて
        // いる）。数の `list` はコピーを作って一時領域に持ち、作れたこと（3-14 の ⅲ）
        let mut all_blocks: Option<String> = None;
        for p in puts.iter_mut() {
            let b = match p {
                Put::Move(b, _, _) => b.clone(),
                Put::StrMove(slot, _) => {
                    let bp = self.fresh_reg();
                    self.ec(&format!("{bp} = load ptr, ptr {slot}"));
                    bp
                }
                Put::ListCopy(src, _, elem, copy) => {
                    use crate::type_check::InferredType as T;
                    let et = if *elem == Ty::Float { T::Float } else { T::Int };
                    let tmp = self.new_temp_owned_slot(ObjTy::List(et));
                    let c = self.call_cb(CB_COPY_NUM_LIST, &[format!("ptr {src}")]);
                    self.ec(&format!("store ptr {c}, ptr {tmp}"));
                    *copy = Some((c.clone(), tmp));
                    c
                }
                _ => continue,
            };
            let c = self.fresh_reg();
            self.ec(&format!("{c} = icmp ne ptr {b}, null"));
            all_blocks = Some(match all_blocks {
                None => c,
                Some(acc) => {
                    let a = self.fresh_reg();
                    self.ec(&format!("{a} = and i1 {acc}, {c}"));
                    a
                }
            });
        }
        match &all_blocks {
            Some(ok) => self.br_cond(ok, &btry, &bslow),
            None => self.br(&btry),
        }

        self.start_block(&btry);
        // (アリーナのハンドル〔持っているポインタなら 0〕, ブロックのポインタ, 持っているポインタの一時領域)
        // ブロックのポインタは、アリーナに積む経路ではポインタへ書く区画の頭で読む（今までと同じ位置）
        let (h, p_owned, slot) = if let Some(out) = &out {
            let h = self.call_cb(CB_NEW_INSTANCE, &[
                cell.clone(), checked, name, format!("i32 {len}"), table, ord, format!("i32 {n}"), format!("ptr {out}"),
            ]);
            let made = self.fresh_reg();
            self.ec(&format!("{made} = icmp ne i64 {h}, 0"));
            self.br_cond(&made, &bfill, &bslow);
            self.start_block(&bfill);
            (h, None, None)
        } else {
            let slot = self.new_temp_owned_slot(ObjTy::Instance(class.to_string()));
            let p = self.emit_alloc_instance(class, &[
                cell.clone(), checked, name, format!("i32 {len}"), table, ord, format!("i32 {n}"),
            ]);
            let made = self.fresh_reg();
            self.ec(&format!("{made} = icmp ne ptr {p}, null"));
            self.br_cond(&made, &bfill, &bslow);
            self.start_block(&bfill);
            self.ec(&format!("store ptr {p}, ptr {slot}"));
            ("0".to_string(), Some(p), Some(slot))
        };
        if has_rest {
            // ポインタで持つ `list` のローカルはブロックのポインタのまま（種類 3・3-7 の ③）
            let (arr, fresh, built) = self.spill_args_by_addr(&args);
            let tail = [
                arr, format!("i32 {n}"), format!("i32 {}", mask as i32), format!("i32 {}", fresh as i32),
                format!("i32 {}", built as i32), format!("i32 {}", skip as i32),
            ];
            let done = match &p_owned {
                Some(p) => self.call_cb(CB_INIT_SLOTS_AT, &[[format!("ptr {p}")].as_slice(), &tail].concat()),
                None => self.call_cb(CB_INIT_SLOTS, &[[format!("i64 {h}")].as_slice(), &tail].concat()),
            };
            let ok = self.fresh_reg();
            self.ec(&format!("{ok} = icmp ne i32 {done}, 0"));
            match (&slot, &p_owned) {
                // 何も格納しなかった: アリーナに積まずに作ったインスタンスを放してから従来の経路へ
                (Some(slot), Some(p)) => {
                    let bundo = self.fresh_blk();
                    self.br_cond(&ok, &binl, &bundo);
                    self.start_block(&bundo);
                    self.ec(&format!("store ptr null, ptr {slot}"));
                    self.emit_rc(p, HeapKind::Instance, -1);
                    self.br(&bslow);
                }
                _ => self.br_cond(&ok, &binl, &bslow),
            }
        } else {
            self.br(&binl);
        }

        self.start_block(&binl);
        let p = match (p_owned, &out) {
            (Some(p), _) => p,
            (None, Some(out)) => {
                let p = self.fresh_reg();
                self.ec(&format!("{p} = load ptr, ptr {out}, align 8"));
                p
            }
            (None, None) => unreachable!("an owned construction has its address"),
        };
        for ((put, (v, vt)), tg) in puts.iter().zip(&args).zip(&tags) {
            let (ity, word, val, tg) = match put {
                Put::Num(ity, word) => (*ity, *word, v.clone(), None),
                Put::Tagged(word) => {
                    let (t, body) = self.emit_tagged_scalar_body(v, *vt);
                    ("i64", *word, body, Some(t))
                }
                Put::Move(b, word, _) => ("ptr", *word, b.clone(), *tg),
                // 領域のボックスの参照をスロットへ移す（領域は下で空に）
                Put::StrMove(tmp, word) => {
                    let bp = self.fresh_reg();
                    self.ec(&format!("{bp} = load ptr, ptr {tmp}"));
                    ("ptr", *word, bp, *tg)
                }
                Put::ListCopy(_, word, _, copy) => ("ptr", *word, copy.as_ref().expect("made above").0.clone(), None),
                Put::Rest => continue,
            };
            // タグ付きのスロットはタグの 8 バイトの次が中身の 8 バイト（まだ空のスロットなので前の値は無い）
            let mut off = block::field_offset(word as usize * 8);
            if let Some(t) = tg {
                let tp = self.fresh_reg();
                self.ec(&format!("{tp} = getelementptr inbounds i8, ptr {p}, i64 {off}"));
                self.ec(&format!("store i64 {t}, ptr {tp}, align 8"));
                off += 8;
            }
            let fp = self.fresh_reg();
            self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {off}"));
            self.ec(&format!("store {ity} {val}, ptr {fp}, align 8"));
            match put {
                // 子の持っているポインタの参照をスロットへ移す（一時領域は空に・数は変えない）
                Put::Move(_, _, Some(child_slot)) | Put::StrMove(child_slot, _) | Put::ListCopy(_, _, _, Some((_, child_slot))) => {
                    self.ec(&format!("store ptr null, ptr {child_slot}"))
                }
                Put::Move(b, _, None) => {
                    // 子の参照カウントを 1 足す（バイト 0〜7 の下位・作ったばかりで共有中でも借用中でもない）
                    let (w, w1) = (self.fresh_reg(), self.fresh_reg());
                    self.ec(&format!("{w} = load i64, ptr {b}, align 8"));
                    self.ec(&format!("{w1} = add i64 {w}, 1"));
                    self.ec(&format!("store i64 {w1}, ptr {b}, align 8"));
                }
                _ => {}
            }
        }
        // 引数を全部書いた後で、値テンプレートを計算して書く（`store_auto_init` と同じ順）
        for (word, idx, calc) in &calcs {
            let v = self.emit_init_calc(&p, &slots, calc);
            let fp = self.fresh_reg();
            self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {}", block::field_offset(*word as usize * 8)));
            self.ec(&format!("store i64 {v}, ptr {fp}, align 8"));
            init_bits |= block::init_bit(*idx);
        }
        let flp = self.block_flags_ptr(&p);
        let (head, head2) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        // LLVM の整数の定数は符号つきの 10 進で書く
        self.ec(&format!("{head2} = or i64 {head}, {}", init_bits as i64));
        self.ec(&format!("store i64 {head2}, ptr {flp}, align 8"));
        let binl_end = self.cur_blk.clone();
        self.br(&bdone);

        self.start_block(&bslow);
        // 数の `list` のコピーは放す（従来の経路が名前の値から写す）
        for p in &puts {
            if let Put::ListCopy(_, _, _, Some((_, tmp))) = p {
                self.drop_temp_owned(tmp);
            }
        }
        // アリーナに積まずに作った子・領域へ作った `str` は、ここでアリーナへ移す（従来の経路はハンドルで受ける）
        let slow_args: Vec<(String, Ty)> = args.iter().map(|(v, t)| (self.settle_owned(v, false), *t)).collect();
        let h2 = self.emit_construct_args(cell, class, &slow_args, mask);
        let bslow_end = self.cur_blk.clone();
        self.br(&bdone);

        self.start_block(&bdone);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {h}, %{binl_end} ], [ {h2}, %{bslow_end} ]"));
        let blk = self.fresh_reg();
        self.ec(&format!("{blk} = phi ptr [ {p}, %{binl_end} ], [ null, %{bslow_end} ]"));
        // スロットへ移した子（どの経路でも一時領域は空になった）を表から外す
        for put in &puts {
            if let Put::Move(_, _, Some(child_slot)) | Put::StrMove(child_slot, _) | Put::ListCopy(_, _, _, Some((_, child_slot))) = put {
                self.forget_owned_slot(child_slot);
            }
        }
        for (v, _) in arg_exprs {
            self.owned_built.remove(v);
            self.str_built.remove(v);
        }
        self.built_blocks.insert(r.clone(), (blk.clone(), class.to_string()));
        match slot {
            Some(slot) => {
                self.owned_built.insert(r.clone(), (blk, slot));
            }
            None => {
                self.fresh_regs.insert(r.clone());
                self.built_regs.insert(r.clone());
            }
        }
        Some(r)
    }

    /// クラス `func` の生成（位置引数 `n` 個）の `i` 番目の引数 `e` を、一時の `str` の領域へ作る（object_memory_plan.md 3-14 の ⅲ）。
    /// 当てはまらなければ何も出さずに `None`（呼ぶ側が今までどおり評価する）。
    ///
    /// 当てはまるのは、`func` がスロットを持つクラス（`__init__` がパーサの合成したもの・引数の数が仮引数と同じ）で、引数が
    /// 入るスロットが `str` のスロット（[`SlotKind::Str`]）か宣言の型が `str` を受けるタグ付きのスロット（3-21 の ⅺ）、`e` が領域へハンドルを作らずに書ける式
    /// （[`Self::str_slot_friendly`]・リテラル〔箇所ごとのボックス・3-21 の ⅹ〕・連結・数の `str(..)`・`s[i]`・領域へ書く関数の呼び出し）のとき。
    /// 値は [`Self::emit_str_into`] が領域へ書き（アリーナに積まない）、領域は `str_built` に載る。返すレジスタはボックスのポインタを整数にした
    /// もの（ハンドルではない）で、生成（[`Self::emit_slot_construct`]）がスロットへ移すか、[`Self::settle_owned`] がアリーナへ移す。
    ///
    /// ポインタで持つ `str` の名前（`str_locals.rs`）の引数（3-24 の ⅹⅲ）は、ボックスの参照を 1 つ足して一時領域へ写す（`emit_str_slot_copy`・
    /// コールバックを呼ばない。名前の領域が空なら一時領域も空で、生成は従来の経路へ回る）。
    ///
    /// 例: `Body("s" + str(i), ..)`（`Body` の最初のフィールドが `name: str`）の `"s" + str(i)`・`Node(i, None, s)` の `s`
    pub(super) fn str_construct_arg(&mut self, func: &Expr, i: usize, n: usize, e: &Expr) -> Option<(String, Ty)> {
        if self.terminated || self.typed_mode || self.blk_mode {
            return None;
        }
        let class = ident_name(func)?;
        let named = self.str_slot_of(e);
        if !self.str_construct_slot_fits(class, i, n, e) || (named.is_none() && !self.str_slot_friendly(e)) {
            return None;
        }
        let slot = self.new_temp_owned_slot(super::super::owned::ObjTy::Str);
        match &named {
            Some(src) => self.emit_str_slot_copy(&slot, src),
            None => self.emit_str_into(&slot, None, e),
        }
        let (bp, r) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{bp} = load ptr, ptr {slot}"));
        self.ec(&format!("{r} = ptrtoint ptr {bp} to i64"));
        self.str_built.insert(r.clone(), slot);
        Some((r, Ty::Handle))
    }

    /// クラス `class` の生成（位置引数 `n` 個）の `i` 番目の引数 `e` が入るスロットが、`str` のスロット（[`SlotKind::Str`]）か宣言の型が `str` を受ける
    /// タグ付きのスロット（3-21 の ⅺ）か（[`Self::str_construct_arg`] と、ポインタで持つ `str` の名前を引数に渡してよいかの走査・`str_locals.rs`）。
    /// `class` はスロットを持つクラスで `__init__` がパーサの合成したもの（引数の数が仮引数と同じ）。
    pub(in crate::partial_compiler::llvm_codegen) fn str_construct_slot_fits(&self, class: &str, i: usize, n: usize, e: &Expr) -> bool {
        use crate::interpreter::value::SlotKind;
        use crate::type_check::InferredType as T;
        let Some(sc) = self.slot_classes.get(class) else { return false };
        let Some(order) = sc.auto_init.as_ref().filter(|o| o.len() == n && n <= 31) else { return false };
        let idx = order[i];
        match sc.slots[idx].kind {
            SlotKind::Str => true,
            SlotKind::Val => self.value_ty(e) == Some(T::Str) && self.tagged_field_accepts(class, idx, &T::Str),
            _ => false,
        }
    }

    /// 生成の引数 `v` が、クラス `class` の `idx` 番目のフィールド（`list` のスロット）へコピーをポインタで入れられる、ポインタで持つ数の `list` のローカル
    /// （`addr_list_vals`・3-7 の ③）か（3-14 の ⅲ）: 配列が数で、フィールドの宣言の型が同じ要素の `list[float]` / `list[int]` のとき。
    fn num_list_field_arg(&self, class: &str, idx: usize, v: &str) -> Option<super::super::owned_lists::AddrList> {
        let l = self.addr_list_vals.get(v).filter(|l| l.obj.is_none())?;
        let sc = self.slot_classes.get(class)?;
        let fname = &sc.fields.get(idx)?.0;
        let ann = &self.all_class_fields.get(class)?.iter().find(|(f, _)| f == fname)?.1;
        let ann: String = ann.chars().filter(|c| !c.is_whitespace()).collect();
        let want = match l.elem {
            Ty::Float => "list[float]",
            Ty::Int => "list[int]",
            _ => return None,
        };
        (ann == want).then(|| l.clone())
    }

    /// クラス `func`（このモジュールのスロットを持つクラス）の生成の引数のうち、ポインタのスロットへ移す子の生成（宣言の型と同じクラスの `C(..)`）の
    /// 呼び出しにフラグを付ける（`owned_build_for`・object_memory_plan.md 3-10 の ⅰ）。子はアリーナに積まずに作る（当てはまれば）。
    /// 付けたフラグ（呼ぶ側が引数を評価した後で外す）。
    fn mark_owned_children(&mut self, func: &Expr, args: &[CallArg]) -> Vec<usize> {
        use crate::interpreter::value::SlotKind;
        let mut marks = Vec::new();
        if self.typed_mode || self.blk_mode || self.terminated {
            return marks;
        }
        let Some(name) = ident_name(func) else { return marks };
        if self.is_local(name) || !self.all_class_fields.contains_key(name) {
            return marks;
        }
        let Some(sc) = self.slot_classes.get(name) else { return marks };
        let Some(order) = sc.auto_init.as_ref().filter(|o| o.len() == args.len() && o.len() <= 31) else { return marks };
        for (&idx, a) in order.iter().zip(args) {
            let CallArg::Positional(Expr::Call { func: cf, args: cargs, .. }) = a else { continue };
            let Some(cn) = ident_name(cf) else { continue };
            // ポインタのスロットは宣言の型と同じクラス、タグ付きのスロットは宣言の型がそのクラスを受けるとき（3-21 の ⅺ・表を持つクラス）
            let fits = match sc.slots[idx].kind {
                SlotKind::Inst => sc.inst_types[idx].as_deref() == Some(cn),
                SlotKind::Val => {
                    self.all_class_fields.contains_key(cn)
                        && self.has_direct_table(cn)
                        && self.tagged_field_accepts(name, idx, &crate::type_check::InferredType::NamedInstance(cn.to_string()))
                }
                _ => false,
            };
            if fits
                && !self.is_local(cn)
                && !self.copy_hook_classes.contains(cn)
                && cargs.iter().all(|c| matches!(c, CallArg::Positional(_)))
            {
                marks.push(&**cf as *const Expr as usize);
            }
        }
        self.owned_build_for.extend(marks.iter().copied());
        marks
    }

    /// 引数ハンドルを **entry ブロックの `alloca` 配列**へ積んでポインタ名を返す（#64）。
    ///
    /// ⚠ `alloca` は **entry ブロック**へ出す（`ea`）。ループ本体に置くと反復ごとに
    /// スタックが伸びる。⚠ #64 以前は `gen_call` に**逐語で 3 回**書かれていた
    /// （違ったのは生成 IR 側の配列名の接頭辞 margs / targs / cargs だけ）。
    pub(in crate::partial_compiler::llvm_codegen) fn spill_handle_array(&mut self, handles: &[String], tag: &str) -> String {
        let n = handles.len();
        let arr = format!("%_{tag}{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{arr} = alloca [{n} x i64], align 8"));
        for (i, h) in handles.iter().enumerate() {
            let ep = self.fresh_reg();
            self.ec(&format!("{ep} = getelementptr inbounds [{n} x i64], ptr {arr}, i32 0, i32 {i}"));
            self.ec(&format!("store i64 {h}, ptr {ep}"));
        }
        arr
    }

    /// `f(args)` / `obj.m(args)` の**式としての**コード生成（#64 で `gen_expr_inner` から切り出し）。
    ///
    /// ## ⚠⚠ [`gen_call`] との役割分担（#64 で確かめた結果・**畳んではいけない**）
    ///
    /// | | ここ（`gen_call_expr`） | [`gen_call`] |
    /// |---|---|---|
    /// | 戻り値 | `(値, ネイティブ型)` | **i64 ハンドル 1 本** |
    /// | 呼び出し規約 | 戻り値が `Ty::Float` のときだけ **`double` を返す `_impl` / `_fast`** を直接呼ぶ | **ハンドル ABI 一本** |
    /// | アリーナ | 呼ばれた側が積むとき・被演算子を複製したときだけ `CB_ARENA_SAVE` → `CB_ARENA_COMPACT` を挟む（9-2・7-12・どちらも `call_impl`） | 同左（7-12 より前は必ず挟んでいた） |
    /// | boxing | 無し（スカラーのまま） | 有り |
    ///
    /// ⇒ **同じ呼び先に対する 2 つの ABI** であって、重複実装ではない。
    /// 片方に寄せると **float の高速経路が消える**（アリーナ操作と boxing が復活する）か、
    /// 逆に**アリーナの巻き戻しが漏れる**。`Ty::Float` 以外はここから `gen_call` へ委譲し、
    /// `Ty::Int` だけ `CB_TO_INT` で開ける（[`Self::gen_call_unwrapped`]）。
    ///
    /// ⚠ **重複していたのは判断のほうだった** — 「この名前はモジュール内関数か」
    /// （[`Self::is_module_fn`]）と「レシーバのクラスは何か」（[`Self::receiver_class`]）を
    /// 両方が各自で書いていた。#64 でそこだけ 1 箇所に畳んである。
    pub(super) fn gen_call_expr(&mut self, func: &Expr, args: &[CallArg], site: CallSite<'_>) -> (String, Ty) {
        // 書き直した形（full_compile_plan.md 5-6・`forms.rs`）
        if let Some(r) = self.gen_form(func, args) {
            return (r, Ty::Handle);
        }
        // 名前つき引数・既定値を省いた呼び出しは、宣言の順の位置引数にそろえる（2-12）
        let normalized = self.normalized_args(func, args);
        let args = normalized.as_deref().unwrap_or(args);
        // クラスの名前で呼ぶ `static fn` / `class_method fn` は、記号の名前の直接呼び出しにする（open_bugs.md #159）
        let class_call = self.class_fn_call(func, args);
        let (func, args) = class_call.as_ref().map_or((func, args), |(f, a)| (f, a.as_slice()));
        let callee_first = self.begin_callee_first(func, args);
        let out = self.gen_call_paths(func, args, site);
        if callee_first {
            self.end_callee_first(func);
        }
        out
    }

    /// [`Self::gen_call_expr`] の本体: 当てはまる経路を順に試す。
    fn gen_call_paths(&mut self, func: &Expr, args: &[CallArg], site: CallSite<'_>) -> (String, Ty) {
        // Cell built-ins: __make_cell / __get_cell / __set_cell
        if let Some(n) = ident_name(func) {
            if n == "__make_cell" || n == "__get_cell" || n == "__set_cell" {
                let arg_vals: Vec<(String, Ty)> = args.iter()
                    .map(|a| self.gen_expr(a.expr()))
                    .collect();
                let handles: Vec<String> = arg_vals.iter()
                    .map(|(v, vt)| { let h = self.to_handle(v, *vt); format!("i64 {h}") })
                    .collect();
                return match n {
                    "__make_cell" => {
                        let init = handles.first().cloned().unwrap_or("i64 0".to_string());
                        let r = self.call_cb(CB_MAKE_CELL, &[init]);
                        (r, Ty::Handle)
                    }
                    "__get_cell" => {
                        let cell = handles.first().cloned().unwrap_or("i64 0".to_string());
                        let r = self.call_cb(CB_GET_CELL, &[cell]);
                        (r, Ty::Handle)
                    }
                    _ => { // __set_cell
                        if handles.len() >= 2 {
                            self.call_cb(CB_SET_CELL, &[handles[0].clone(), handles[1].clone()]);
                        }
                        let r = handles.first().cloned().unwrap_or("0".to_string());
                        (r.trim_start_matches("i64 ").to_string(), Ty::Handle)
                    }
                };
            }
        }
        // ── 数学の組み込み関数（abs / sqrt / cbrt / exp / log …）: 数値の引数なら LLVM の命令へ直接落とす ──
        // ⚠ typed モードより前に置く（コールバックを要さないので、これらを呼んでも typed 変種は破棄されない）。
        if let Some(r) = self.gen_math_builtin(func, args) {
            return r;
        }
        // ── 数の変換・`len` / `ord` / `str`（2-13）: 数どうしは命令 1 つ、ほかは番号で呼ぶ ──
        if let Some(r) = self.gen_conversion(func, args) {
            return r;
        }
        if let Some(r) = self.gen_min_max(func, args) {
            return r;
        }
        // ── typed モード: _typed 同士の直接呼び出し（status 伝播） ─────
        if self.typed_mode {
            if let Some(name) = ident_name(func) {
                if self.typed_ok.contains(name)
                    && !self.is_local(name)
                {
                    if let Some((ptys, rty)) = self.typed_sigs.get(name).cloned() {
                        if args.len() == ptys.len() {
                            let name = name.to_string();
                            return self.gen_typed_call(&name, args, &ptys, rty);
                        }
                    }
                }
            }
            // typed 変種のない呼び出し先 → ハンドル経路が必要 → typed 破棄
            self.typed_failed = true;
            return ("0".to_string(), Ty::Handle);
        }
        // ── import したモジュールの関数（full_compile_plan.md 5-8・`extern_fns.rs`） ──
        if let Some(r) = self.gen_extern_call(func, args) {
            return r;
        }
        // ── 関数の値（`function[float]->float`）: コンパイル済みなら typed 変種をポインタで呼ぶ（2-12） ──
        if let Some(r) = self.gen_fn_value_call(func, args, site) {
            return r;
        }
        // ── Typed intra-module direct function calls ──────────────────
        if let Some(name) = ident_name(func) {
            if self.direct_callee(name, args.len(), false) {
                // 内部 ABI（4-1）: `int` / `float` は生値で渡し、生値で受ける（ボックス化しない）。
                // trait / protocol の仮引数を具体化した変種があればそれを呼ぶ（3-4 の ⅰ・`spec.rs`）
                let name = self.spec_callee(func).unwrap_or_else(|| name.to_string());
                // 戻り値を持っているポインタで返す関数の、フラグを付けた呼び出し（3-10 の ⅳ・`let p = f(..)` など）は `@f_own` を呼ぶ
                if self.owned_build_for.remove(&(func as *const Expr as usize)) {
                    let own = self.owned_ret_fns.get(&name).cloned();
                    if let (Some(class), false) = (own, self.typed_mode || self.blk_mode) {
                        return self.gen_module_fn_call_owned(&name, args, &class);
                    }
                }
                // 引数の静的な型が Union なら、呼ぶ側でタグを分けて具体化した変種を呼ぶ（3-27 の ⅸ・`tag_dispatch.rs`）
                if let Some(r) = self.gen_tag_dispatch_call(&name, func, args) {
                    return r;
                }
                // ポインタで受け取る仮引数へはポインタを渡す（3-10 の ⅲ）
                return self.gen_module_fn_call(&name, args);
            }
        }
        // ── ポインタで呼ぶ変種（7-14）: レシーバと引数のポインタが確かめられたときだけ。外れたら下の今までの呼び出し ──
        if let Expr::Attr { object, attr, .. } = func {
            if let Some(r) = self.emit_blk_method_call(func, object, attr, args, site) {
                return r;
            }
        }
        if let Some(r) = self.gen_method_call_expr(func, args, site) {
            return r;
        }
        // trait 型のレシーバ: このモジュールの実装を確かめて直接呼ぶ（2-16）
        if let Some(r) = self.emit_trait_method_call(func, args, site) {
            return r;
        }
        (self.gen_call(func, args, site), Ty::Handle)
    }

    /// 関数の値の呼び出しの `mut` の引数の印。どの引数も `mut` の値なら `None`。`let` の値があれば、呼び先は `mut` の仮引数へ渡らないかを確かめ
    /// （open_bugs.md の #47・VM の呼び出しの命令と同じ検査）、`let` の仮引数へは写さずに渡せる（full_compile_plan.md 2-2）。
    fn let_arg_mask(&self, args: &[CallArg]) -> Option<u32> {
        let mask = self.method_mut_mask_args(args);
        (0..args.len().min(31)).any(|i| mask >> (i + 1) & 1 == 0).then_some(mask)
    }

    /// `let` の容器の要素を関数へ渡す `map` / `filter` の前に、`mut` の仮引数へ渡らないかの検査を置く（open_bugs.md の #102・VM の
    /// `CallBuiltinKw` と同じ検査）。`key=` を取る `sorted` などは、名前つきの引数なのでここへは来ない。
    fn emit_let_elements_check(&mut self, name: &str, args: &[CallArg], handles: &[String]) {
        if !matches!(name, "map" | "filter") {
            return;
        }
        let mask = self.method_mut_mask_args(args);
        // 0 番目は関数
        let lets: i64 = (1..args.len().min(31)).filter(|i| mask >> (i + 1) & 1 == 0).map(|i| 1 << i).sum();
        if lets != 0 {
            let lets = self.to_handle(&lets.to_string(), Ty::Int);
            let checked: Vec<String> = std::iter::once(lets).chain(handles.iter().cloned()).collect();
            self.emit_builtin_call(crate::interpreter::LET_ELEMENTS_CHECK, &checked);
        }
    }

    /// 呼び先の型が静的に分からない呼び出し（`AstAnnotations::untyped_calls`）の前に、引数を呼び先の注釈と照らす検査を置く（VM の
    /// `CheckArgTypes` と同じ・open_bugs.md の #200）。`callee` は関数の値か、`method` という名前のフィールドに関数を持つ値。
    pub(super) fn emit_arg_types_check(&mut self, callee: &str, method: Option<&str>, handles: &[String], site: CallSite) {
        if handles.is_empty() || !self.annotations.is_untyped_call(site.node_id) {
            return;
        }
        let mut vals = vec![callee.to_string()];
        let check = match method {
            Some(m) => {
                let (v, t) = self.gen_expr(&Expr::Str(m.into()));
                vals.push(self.to_handle(&v, t));
                crate::interpreter::METHOD_ARG_TYPES_CHECK
            }
            None => crate::interpreter::ARG_TYPES_CHECK,
        };
        vals.extend(handles.iter().cloned());
        self.emit_builtin_call(check, &vals);
    }

    /// ローカルの関数の値の呼び出しで、型検査の型が「数の仮引数・数の戻り値」なら、値の typed 変種（zero-TLS）のポインタを取って呼ぶ
    /// （speed_plan.md 2-12）。ポインタが取れない値（VM の関数・クロージャ・形の違う関数）は今までの `CB_CALL_FN`。当てはまらなければ
    /// 何も評価せずに `None`。
    /// ⚠ ポインタは呼ぶたびに取る（値は変わりうる。`let` の関数の仮引数だけ初めの 1 回で覚える・`fn_typed_ptr`）。型検査の型は「数で渡して数で受ける」ためのヒントで、実際の形はコールバックが
    ///   確かめる。
    fn gen_fn_value_call(&mut self, func: &Expr, args: &[CallArg], site: CallSite) -> Option<(String, Ty)> {
        use crate::type_check::InferredType as T;
        if self.typed_mode || self.blk_mode || !ident_name(func).is_some_and(|n| self.is_local(n)) {
            return None;
        }
        let T::Function { params: Some(params), return_type, .. } = self.static_type(func)?.clone() else { return None };
        let num = |t: &T| match t {
            T::Int => Some(Ty::Int),
            T::Float => Some(Ty::Float),
            _ => None,
        };
        let ret = num(&return_type)?;
        if params.len() != args.len() || args.is_empty() || args.len() > 8 {
            return None;
        }
        // 引数が数と分かる式だけ（評価してから戻ると 2 度評価することになる）
        let mut tys = Vec::with_capacity(args.len());
        for (p, a) in params.iter().zip(args) {
            let CallArg::Positional(e) = a else { return None };
            let t = num(&p.ty)?;
            if self.num_expr_ty(e) != Some(t) {
                return None;
            }
            tys.push(t);
        }
        let (fv, ft) = self.gen_expr(func);
        let fn_h = self.to_handle(&fv, ft);
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            let (v, vt) = self.gen_expr(a.expr());
            vals.push(self.unbox_num(&v, vt).0);
        }
        let shape = Self::typed_shape(&tys, ret);
        let r = self.gen_typed_ptr_call(
            &vals,
            &tys,
            ret,
            |c| {
                let tp = c.fn_typed_ptr(func, &fn_h, shape);
                let has = c.fresh_reg();
                c.ec(&format!("{has} = icmp ne ptr {tp}, null"));
                (tp, has)
            },
            |c, handles| {
                let arr = c.spill_handle_array(handles, "fvargs");
                c.emit_fn_value_call(func, &fn_h, &format!("ptr {arr}"), handles, c.let_arg_mask(args), site)
            },
        );
        Some((r, ret))
    }

    /// 数の仮引数 `tys`・数の戻り値 `ret` の typed の入口の形: 下位から 2 ビットずつ、戻り値・仮引数の順（1 = int・2 = float）。
    pub(in crate::partial_compiler::llvm_codegen) fn typed_shape(tys: &[Ty], ret: Ty) -> i64 {
        let code = |t: Ty| if t == Ty::Float { 2i64 } else { 1 };
        tys.iter().rev().fold(0i64, |acc, t| acc << 2 | code(*t)) << 2 | code(ret)
    }

    /// typed の入口をポインタで呼ぶ。`entry` は（ポインタ, 使えるか〔`i1`〕）を出し、使えなければ `boxed` が、ボックスに入れた引数のハンドルで呼んで
    /// 戻り値のハンドルを返す。結果は数 `ret` のレジスタ。
    pub(in crate::partial_compiler::llvm_codegen) fn gen_typed_ptr_call(
        &mut self,
        vals: &[String],
        tys: &[Ty],
        ret: Ty,
        entry: impl FnOnce(&mut Self) -> (String, String),
        boxed: impl FnOnce(&mut Self, &[String]) -> String,
    ) -> String {
        let id = self.reg;
        self.reg += 1;
        let n = vals.len();
        let (args_al, ret_al) = (format!("%_fva{id}"), format!("%_fvr{id}"));
        self.ea(&format!("{args_al} = alloca [{n} x i64], align 8"));
        self.ea(&format!("{ret_al} = alloca i64, align 8"));
        let (tp, has) = entry(self);
        let (b_fast, b_slow, b_ok, b_err, b_done) =
            (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&has, &b_fast, &b_slow);

        // ポインタで呼ぶ
        self.start_block(&b_fast);
        for (i, (v, t)) in vals.iter().zip(tys).enumerate() {
            let slot = self.fresh_reg();
            self.ec(&format!("{slot} = getelementptr inbounds [{n} x i64], ptr {args_al}, i32 0, i32 {i}"));
            self.ec(&format!("store {} {v}, ptr {slot}", llvm_ty(*t)));
        }
        let err = self.err_slot();
        let st = self.fresh_reg();
        self.ec(&format!("{st} = call i32 {tp}(ptr {args_al}, ptr {ret_al}, ptr {err})"));
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = icmp eq i32 {st}, 0"));
        self.br_cond(&ok, &b_ok, &b_err);
        self.start_block(&b_err);
        self.call_cb(CB_TYPED_ERROR, &[format!("ptr {err}")]);
        self.note_fail_site();
        self.emit_exception_return_at_call();
        self.start_block(&b_ok);
        self.br(&b_done);

        // 今までの呼び出し（ボックスに入れて渡し、数として受ける）
        self.start_block(&b_slow);
        let handles: Vec<String> = vals.iter().zip(tys).map(|(v, t)| self.to_handle(v, *t)).collect();
        let h = boxed(self, &handles);
        let bits = self.call_cb(CB_EXPECT_NUM, &[format!("i64 {h}"), format!("i32 {}", i32::from(ret == Ty::Float))]);
        self.ec(&format!("store i64 {bits}, ptr {ret_al}"));
        self.br(&b_done);

        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load {}, ptr {ret_al}", llvm_ty(ret)));
        r
    }

    /// 関数の値 `fn_h`（式 `func`）の形 `shape` の typed 変種のポインタ（無ければ null・`CB_FN_TYPED_PTR`）。`func` が `let` の関数の仮引数
    /// （`let_fn_params`・値は呼び出しの間変わらず、呼んだ側が持っている）なら、初めの呼び出しで取って領域に覚え、2 回目からは読むだけ
    /// （3-21 の ⅱ）。
    ///
    /// 例: `fn apply(let f: function{let x: int}->int, ..)` のループの中の `f(i)` は、ポインタを取るのが呼び出しごとから 1 回になる
    fn fn_typed_ptr(&mut self, func: &Expr, fn_h: &str, shape: i64) -> String {
        let Some(name) = ident_name(func).filter(|n| self.let_fn_params.contains(*n)).map(str::to_string) else {
            return self.call_cb(CB_FN_TYPED_PTR, &[format!("i64 {fn_h}"), format!("i64 {shape}")]);
        };
        let (got, ptr) = match self.fn_typed_ptr_cache.get(&(name.clone(), shape)) {
            Some(c) => c.clone(),
            None => {
                let id = self.reg;
                self.reg += 1;
                let c = (format!("%_ftk{id}"), format!("%_ftp{id}"));
                self.ea(&format!("{} = alloca i8, align 1", c.0));
                self.ea(&format!("store i8 0, ptr {}", c.0));
                self.ea(&format!("{} = alloca ptr, align 8", c.1));
                self.fn_typed_ptr_cache.insert((name, shape), c.clone());
                c
            }
        };
        let k = self.fresh_reg();
        self.ec(&format!("{k} = load i8, ptr {got}"));
        let have = self.fresh_reg();
        self.ec(&format!("{have} = icmp ne i8 {k}, 0"));
        let (b_get, b_use) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&have, &b_use, &b_get);
        self.start_block(&b_get);
        let tp = self.call_cb(CB_FN_TYPED_PTR, &[format!("i64 {fn_h}"), format!("i64 {shape}")]);
        self.ec(&format!("store ptr {tp}, ptr {ptr}"));
        self.ec(&format!("store i8 1, ptr {got}"));
        self.br(&b_use);
        self.start_block(&b_use);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load ptr, ptr {ptr}"));
        r
    }

    /// typed 変種を呼ぶための `ErrSlot`（関数に 1 つ・entry の alloca）。
    fn err_slot(&mut self) -> String {
        const SLOT: &str = "%_fverr";
        if !self.alloca_buf.contains(&format!("  {SLOT} = alloca")) {
            // `ErrSlot` の形（+32 箇所の数・+40 `raise` か・+48 箇所の列・object_memory_plan.md 4-2 の ⅱ）。箇所の数は 0 にしておく（cpp の中継は書かない）。
            // 失敗したら戻るので、使い回しても数は 0 のまま
            self.ea(&format!(
                "{SLOT} = alloca {{ ptr, i64, ptr, i64, i64, i64, [{} x ptr] }}, align 8",
                crate::arc_format::ERR_SLOT_SITES
            ));
            self.ea(&format!("%_fverrn = getelementptr inbounds i8, ptr {SLOT}, i64 32"));
            self.ea("store i64 0, ptr %_fverrn");
        }
        SLOT.to_string()
    }

    /// `obj.m(args)` を、このモジュールのメソッドの直接呼び出しで呼ぶ（レシーバのクラスが分かり、呼べるメソッドのとき）。
    /// 当てはまらなければ何も出さずに `None`（呼ぶ側がハンドル ABI の [`Self::gen_call`] を使う）。
    pub(in crate::partial_compiler::llvm_codegen) fn gen_method_call_expr(&mut self, func: &Expr, args: &[CallArg], site: CallSite<'_>) -> Option<(String, Ty)> {
        // ── Typed intra-module method calls on known class instances ──
        if let Expr::Attr { object, attr, .. } = func {
            let receiver = self.receiver_class(object);
            if let Some(Receiver { class: cls, guarded }) = &receiver {
                let sym = self.method_callee(cls, attr, args);
                if self.direct_callee(&sym, args.len(), true) {
                    let ret_ty = self.fn_sigs.get(&sym).map(|s| s.ret).unwrap_or(Ty::Handle);

                    // ガード付き（注釈で決めたレシーバ）は生値を返す経路を使わず、ハンドル ABI の
                    // ガード付き呼び出し（`gen_call`）で呼ぶ（外れたときの名前による呼び出しはハンドルを返す）。
                    if matches!(ret_ty, Ty::Float | Ty::Int) && !*guarded {
                        // Preferred: _fast variant — passes pre-read field values as
                        // scalars; zero callbacks and LLVM-inlineable pure arithmetic.
                        // 破棄された `_fast` 変種は選ばない（生成側と条件を揃える）。
                        if ret_ty == Ty::Float
                            && self.fast_fns.contains(&sym)
                            && !self.discarded_fast.contains(&sym)
                        {
                            let outer = self.take_call_save();
                            let fast_args = self.build_fast_call_args(&sym, object, args);
                            let save = self.finish_call_save(outer);
                            if let Some(fast_args) = fast_args {
                                // 呼ばれた側がハンドルを作りうるなら前後で巻き戻す（9-2・`call_impl` と同じ）
                                let save = self.save_before_call(&sym, save);
                                let (st, r) = self.call_status("double", &format!("@{sym}_fast({fast_args})"));
                                // 被演算子を複製したとき（1-15・7-12）・呼ばれた側が積むとき（9-2）に巻き戻す
                                self.rewind_after_call(save, None);
                                // `_fast` の本体が例外を出しうるなら確かめる（`_impl` とは別に決める・#28）
                                self.check_exc_after_call(&fast_fail_key(&sym), &st);
                                return Some((r, Ty::Float));
                            }
                            // `build_fast_call_args` は被演算子を作る前にしか `None` を返さない（作った複製は無い）
                            debug_assert!(save.is_none());
                        }
                        // _impl を内部 ABI で呼び、`double` / 生の i64 をそのまま受ける（4-1）
                        let arg_exprs: Vec<(String, Ty)> = args.iter()
                            .map(|a| self.gen_expr(a.expr())).collect();
                        let (ov, ot) = self.gen_expr(object);
                        let oh = self.to_handle(&ov, ot);
                        let cls = cls.clone();
                        return Some(self.emit_direct_method_call_typed(&sym, &cls, object, &oh, ot, args, &arg_exprs, None));
                    }

                    // ガード付きのレシーバで `int` / `float` を返すメソッド: 当たりの経路の生の値のまま合流する（7-5）
                    if matches!(ret_ty, Ty::Float | Ty::Int) {
                        let arg_exprs: Vec<(String, Ty)> = args.iter()
                            .map(|a| self.gen_expr(a.expr())).collect();
                        let (ov, ot) = self.gen_expr(object);
                        let oh = self.to_handle(&ov, ot);
                        let cls = cls.clone();
                        return Some(self.emit_guarded_method_call_typed(&sym, &cls, attr, object, &oh, ot, args, &arg_exprs, site));
                    }

                    // ハンドルを返すメソッド: ハンドル ABI。
                    return Some(self.gen_call_unwrapped(func, args, ret_ty, site));
                }
            }
        }
        None
    }

    pub(in crate::partial_compiler::llvm_codegen) fn gen_call(&mut self, func: &Expr, args: &[CallArg], site: CallSite<'_>) -> String {
        if let Some(r) = self.gen_form(func, args) {
            return r;
        }
        if let Some((v, t)) = self.gen_extern_call(func, args) {
            return self.to_handle(&v, t);
        }
        // 番号で呼ぶメソッドの文字列のリテラルの引数は評価せずに渡す（speed_plan.md 2-29）
        if let Some(r) = self.gen_fast_method_lit(func, args, site) {
            return r;
        }
        // `set[str]` / `list[str]` のローカルへ連結などの文字列を足す: 文字列を積まずに足す（object_memory_plan.md 3-14 の ⅹ）
        if let Some(r) = self.gen_push_text(func, args, site) {
            return r;
        }
        // ポインタで受け取る仮引数を持つ自由関数の直接呼び出し（3-10 の ⅲ）: 引数の評価から（下の経路と同じ順）
        // 仮引数を具体化した変種があればそれを呼ぶ（3-4 の ⅴ・`spec.rs`）
        let spec_name = ident_name(func).and_then(|n| self.direct_callee(n, args.len(), false).then(|| self.spec_callee(func)).flatten());
        if let Some(name) = spec_name.as_deref().or(ident_name(func)).filter(|n| self.addr_params.contains_key(*n)) {
            if self.direct_callee(name, args.len(), false) && args.iter().all(|a| matches!(a, CallArg::Positional(_))) {
                let name = name.to_string();
                let (v, t) = self.gen_module_fn_call(&name, args);
                return self.to_handle(&v, t);
            }
        }
        // ポインタで受け取る仮引数を持つメソッドの、レシーバのクラスが確かな直接呼び出し（3-10 の ⅻ）: 引数の評価から（下の経路と同じ順）
        if let Some(r) = self.gen_addr_method_call(func, args) {
            return r;
        }
        // ポインタのスロットへ移す子の生成・`list[C]` へ入れる生成はアリーナに積まずに作る（object_memory_plan.md 3-10 の ⅰ・ⅴ）
        let append_mark = self.mark_owned_append(func, args, site);
        let marks = self.mark_owned_children(func, args);
        // 生成の引数のポインタで持つ `list` のローカルは、ブロックのポインタのまま渡す（3-7 の ③・ハンドルを作らない）
        let by_addr = ident_name(func).is_some_and(|n| self.is_module_construct(n))
            && args.iter().all(|a| matches!(a, CallArg::Positional(_)));
        // `str` のスロットへ入る連結などは、一時領域へ作ってスロットへ移す（3-14 の ⅲ・アリーナに積まない）
        let mut arg_exprs: Vec<(String, Ty)> = args.iter()
            .enumerate()
            .map(|(i, a)| match by_addr.then(|| self.addr_list_construct_arg(a.expr())).flatten() {
                Some(r) => r,
                None => match by_addr.then(|| self.str_construct_arg(func, i, args.len(), a.expr())).flatten() {
                    Some(r) => r,
                    None => self.gen_expr(a.expr()),
                },
            })
            .collect();
        for k in marks.into_iter().chain(append_mark) {
            self.owned_build_for.remove(&k);
        }
        // `append` の経路がポインタのまま移す（下の `settle_owned_args` でアリーナへ移さない）
        let held = append_mark.and_then(|_| {
            let v = arg_exprs.first()?.0.clone();
            self.owned_built.remove(&v).map(|h| (v, h))
        });
        let construct = ident_name(func).filter(|name| {
            self.all_class_fields.contains_key(*name)
                && !self.is_local(name)
                && args.iter().all(|a| matches!(a, CallArg::Positional(_)))
        });
        // ポインタのまま渡す引数は、生成の経路（下の `construct`）だけが受ける
        debug_assert!(!by_addr || construct.is_some());
        if construct.is_none() {
            self.settle_owned_args(&mut arg_exprs);
        }
        if let Some((v, h)) = held {
            self.owned_built.insert(v, h);
        }

        // Method call via attribute access: obj.method(args)
        if let Expr::Attr { object, attr, .. } | Expr::TraitAccess { object, attr, .. } = func {
            let key = if let Expr::TraitAccess { trait_name, .. } = func {
                crate::trait_home::member_key(trait_name, attr)
            } else {
                attr.clone()
            };
            // `x.f.append(v)` の `list` のスロットはポインタで（object_memory_plan.md 3-1 の ⅴ の ①）
            if let Some(r) = self.emit_slot_list_append(func, args, &arg_exprs, site) {
                return r;
            }
            let (ov, ot) = self.gen_expr(object);
            let oh = self.to_handle(&ov, ot);

            // ── Direct intra-module method dispatch ───────────────────────────
            // If the method was compiled in this module, call its _impl directly —
            // no CB_CALL_METHOD overhead, no NATIVE_METHODS table lookup.
            if let Some(Receiver { class: cls, guarded }) = self.receiver_class(object) {
                let sym = self.method_callee(&cls, &key, args);
                if self.direct_callee(&sym, args.len(), true) {
                    if !guarded {
                        // フラグを付けた呼び出し（`let p = self.m(..)` など・3-10 の ⅻ）は `@{sym}_own` を呼ぶ
                        let own = self.owned_build_for.remove(&(func as *const Expr as usize))
                            && self.owned_ret_fns.contains_key(&sym)
                            && !self.typed_mode
                            && !self.blk_mode;
                        if own {
                            self.own_call = Some(sym.clone());
                        }
                        let r = self.emit_direct_method_call(&sym, &cls, object, &oh, ot, args, &arg_exprs, None);
                        self.own_call = None;
                        return r;
                    }
                    let discarded = self.call_value_discarded(func);
                    return self.emit_guarded_method_call(&sym, &cls, &key, object, &oh, ot, args, &arg_exprs, site, discarded);
                }
            }
            return self.emit_method_call_by_name(&key, object, &oh, args, &arg_exprs, site);
        }

        // Intra-module direct call（内部 ABI・4-1。ここは文として呼んだときなどハンドルが要る所）
        if let Some(name) = ident_name(func) {
            if self.direct_callee(name, args.len(), false) {
                let name = spec_name.unwrap_or_else(|| name.to_string());
                let (v, t) = self.emit_module_fn_call(&name, args, &arg_exprs);
                return self.to_handle(&v, t); // always return a handle; gen_expr unwraps for typed callees
            }
        }

        // 組み込み関数（VM が `CallBuiltin` を出す名前）: グローバルから値として引かず、VM と同じ入口
        // （`ar_call_builtin` → `call_builtin_by_name_evaled`）で呼ぶ（native_object_access_plan.md 1-3）。
        // 判定は VM のコンパイラと同じ: 未解決の識別子で、ローカルに同名が無いこと（グローバルの同名は
        // 呼び出し時に `builtin_is_shadowed_global` が見る）。
        if let Expr::Ident { name, res: Resolution::Unresolved, .. } = func {
            if crate::vm::compiler::VM_BUILTIN_NAMES.contains(&name.as_str())
                && !self.is_local(name)
            {
                let handles: Vec<String> = arg_exprs.iter()
                    .map(|(v, vt)| self.to_handle(v, *vt))
                    .collect();
                let name = name.clone();
                self.emit_let_elements_check(&name, args, &handles);
                return self.emit_builtin_call_of(func, &name, &handles);
            }
        }

        // モジュール内のクラスの生成（5-1・D-4）: 値として引かず、VM の `Call` と同じ `instantiate_evaled` を直接呼ぶ。
        // ローカルに同名があればそちら（`is_module_fn` と同じ理由）。キーワード引数は今までどおり汎用の経路。
        if let Some(name) = construct {
            return self.gen_construct_call(name, func, args, arg_exprs);
        }

        // Generic call through cb_call_fn
        let (fn_h_val, fn_h_ty) = self.gen_expr(func);
        let fn_h = self.to_handle(&fn_h_val, fn_h_ty);
        let handles: Vec<String> = arg_exprs.iter()
            .map(|(v, vt)| self.to_handle(v, *vt))
            .collect();
        self.emit_arg_types_check(&fn_h, None, &handles, site);
        if handles.is_empty() {
            self.emit_fn_value_call(func, &fn_h, "ptr null", &[], None, site)
        } else {
            let arr = self.spill_handle_array(&handles, "cargs");
            let mask = self.let_arg_mask(args);
            self.emit_fn_value_call(func, &fn_h, &format!("ptr {arr}"), &handles, mask, site)
        }
    }

    /// 関数の値 `fn_h`（式 `func`）を、ハンドル `handles` を置いた配列 `args` で呼ぶ。`mask` は `mut` の引数の印（全部 `mut` とみなすなら `None`）。
    /// 型検査が戻り値の型を付けていれば、値が外部言語の関数のときに照合する入口（`CB_CALL_FN_CHECKED`・5-4）で呼ぶ。
    fn emit_fn_value_call(&mut self, func: &Expr, fn_h: &str, args: &str, handles: &[String], mask: Option<u32>, site: CallSite) -> String {
        let base = [format!("i64 {fn_h}"), args.to_string(), format!("i32 {}", handles.len())];
        let info = crate::partial_compiler::llvm_codegen::ffi_value_call_info(self.annotations, site.node_id, site.span, func);
        // Python の関数なら、照合の要らない型でも同じ入口（引数の作りたてのフラグを読む）で呼ぶ
        if let Some(info) = info.or_else(|| self.python_callee(func).then(String::new)) {
            let ptr = self.str_const(info.as_bytes());
            self.emit_fresh_mask(handles);
            let mask = format!("i32 {}", mask.map_or(-1, |m| m as i32));
            return self.call_cb(CB_CALL_FN_CHECKED, &[&base[..], &[mask, ptr, format!("i32 {}", info.len())]].concat());
        }
        match mask {
            Some(m) => self.call_cb(CB_CALL_FN_LET, &[&base[..], &[format!("i32 {m}")]].concat()),
            None => self.call_cb(CB_CALL_FN, &base),
        }
    }

    /// モジュール内のクラスの生成 `func(args)`（`name` はクラス・評価済みの引数 `arg_exprs`）。ポインタのまま渡した `list` のローカル
    /// （`addr_list_vals`・3-7 の ③）は、終わったら表から外す。
    fn gen_construct_call(&mut self, name: &str, func: &Expr, args: &[CallArg], arg_exprs: Vec<(String, Ty)>) -> String {
        let by_addr: Vec<String> = arg_exprs.iter().map(|(v, _)| v.clone()).filter(|v| self.addr_list_vals.contains_key(v)).collect();
        let r = self.gen_construct_args_of(name, func, args, arg_exprs);
        for v in by_addr {
            self.addr_list_vals.remove(&v);
        }
        r
    }

    fn gen_construct_args_of(&mut self, name: &str, func: &Expr, args: &[CallArg], mut arg_exprs: Vec<(String, Ty)>) -> String {
        let mask = self.method_mut_mask_args(args);
        // `head = Node(i, head)` の `head`（`overwritten_args.rs`・open_bugs.md の #6・2026-12-23）
        self.mark_overwritten_args(args, &arg_exprs);
        // 外の生成がスロットへ移す子なら、アリーナに積まずに作る（3-10 の ⅰ・`mark_owned_children`）
        let owned = self.owned_build_for.remove(&(func as *const Expr as usize));
        // 全フィールドが数値のクラスを合成した `__init__` で作るなら、数値の引数をポインタへ直接書く（7-11）
        if let Some(r) = self.emit_direct_construct(name, &arg_exprs, mask, owned) {
            return r;
        }
        // スロットを持つクラスは、ポインタへ書ける引数を生成コードが書く（3-1 の ⅳ の ②）
        if let Some(r) = self.emit_slot_construct(name, &arg_exprs, mask, owned) {
            return r;
        }
        self.settle_owned_args(&mut arg_exprs);
        // 呼び出し箇所ごとのセルにクラスの番号を覚えさせ、2 回目からは名前で引かない（10-2・`ar_construct_ic`）
        let cell = self.ic_cell();
        self.emit_construct_args(cell, name, &arg_exprs, mask)
    }
}

/// 呼び出し式の node-id と位置（FFI の検査の情報・`ffi_call_info`・11-3）。
#[derive(Clone, Copy)]
pub(in crate::partial_compiler::llvm_codegen) struct CallSite<'s> {
    pub(in crate::partial_compiler::llvm_codegen) node_id: u32,
    pub(in crate::partial_compiler::llvm_codegen) span: &'s crate::token::Span,
    /// ソースに書かれた引数の数。メソッドの呼び出しで省いた既定値を埋めたとき（2-12）、名前による呼び出し（ガードが外れたときの経路）には
    /// 書かれた分だけを渡す（既定値は実際のクラスのもの）。
    pub(in crate::partial_compiler::llvm_codegen) written: usize,
}
