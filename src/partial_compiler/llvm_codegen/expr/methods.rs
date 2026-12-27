// llvm_codegen/expr/methods.rs — メソッド呼び出しの生成（展開・直接・検査つき・名前）。

use super::*;

impl<'a> GenCtx<'a> {
    /// `e` がこの関数のローカル変数（仮引数を含む）の読みか。
    pub(in crate::partial_compiler::llvm_codegen) fn is_local_ident(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident { res: Resolution::Local(slot), .. }
                if matches!(self.locals_by_slot.get(*slot as usize), Some(Some(_))) =>
            {
                true
            }
            _ => ident_name(e).is_some_and(|n| self.is_local(n)),
        }
    }

    /// モジュール内のメソッドを `_impl`（ハンドル ABI）で直接呼ぶ（値渡しの複製・1-5、呼ばれる側の文脈・1-9 込み）。
    #[allow(clippy::too_many_arguments)]
    pub(in crate::partial_compiler::llvm_codegen) fn emit_direct_method_call(
        &mut self,
        sym: &str,
        cls: &str,
        object: &Expr,
        oh: &str,
        ot: Ty,
        args: &[CallArg],
        arg_exprs: &[(String, Ty)],
        recv_block: Option<&str>,
    ) -> String {
        let (v, t) = self.emit_direct_method_call_typed(sym, cls, object, oh, ot, args, arg_exprs, recv_block);
        self.to_handle(&v, t)
    }

    /// [`Self::emit_direct_method_call`] の本体: 結果を内部 ABI の型のまま返す（`float` → `double`・`int` → 生の i64）。
    /// ⚠⚠ `float` / `int` を返すメソッドの `_impl` はハンドルを返さない（4-1）。ハンドルとして読むと
    ///   整数レジスタのごみ・生の整数をハンドルとして扱う（3-2 で `float * None` になったのがこれ）。
    /// `recv_block`: 呼ぶ側が表で確かめたレシーバ `oh` のブロック（ガードの経路・空でありうる）。レシーバのブロックを受け取るメソッド
    /// （`self_block_fns`・object_memory_plan.md 3-1 の ⅱ）へ渡す。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_direct_method_call_typed(
        &mut self,
        sym: &str,
        cls: &str,
        object: &Expr,
        oh: &str,
        ot: Ty,
        args: &[CallArg],
        arg_exprs: &[(String, Ty)],
        recv_block: Option<&str>,
    ) -> (String, Ty) {
        // self_h is prepended to the explicit operands (already in the callee's internal ABI).
        let outer = self.take_call_save();
        let orig_oh = oh;
        // ポインタで受け取る仮引数へ渡すポインタ（3-10 の ⅻ・引数の位置ごと）
        let arg_blocks = self.method_arg_blocks.take().unwrap_or_default();
        let plain = !self.typed_mode && !self.blk_mode;
        // レシーバのブロック（3-1 の ⅱ）: ガードの経路が確かめたブロックがあればそれ、レシーバがローカル変数なら覚えたブロック（無ければここで取る）、ほかは空。
        // `let self` の写しより前に取る（コピーをポインタで作るのに使う・3-24 の ⅱ）
        let recv_blk = (plain && self.self_block_fns.contains(sym) && ot == Ty::Handle)
            .then(|| match recv_block {
                Some(p) => Some(p.to_string()),
                None if self.fresh_var_of(orig_oh).is_some() => self.emit_block_ptr(cls, orig_oh),
                None => None,
            })
            .flatten();
        let (oh, explicit, copy_blk) =
            self.method_call_operands(sym, object, oh, ot, args, arg_exprs, &arg_blocks, recv_blk.as_deref());
        // 0 のハンドルで渡した `let self` のコピー（3-24 の ⅹⅵ）: 呼んだ後で放す
        let copy_tmp = self.self_copy_tmp.take();
        let save = self.finish_call_save(outer);
        // ブロックも受け取る仮引数（3-24 の ⅲ）へ渡すブロック（仮引数の位置ごと・レシーバが 0）
        let arg_blks = self.arg_blk_operands(sym, 1, arg_exprs, &explicit);
        let all_params = std::iter::once(format!("i64 {oh}"))
            .chain(explicit).collect::<Vec<_>>().join(", ");
        let ret = self.fn_sigs[sym].ret;
        // ポインタを受け取る変種（7-19）へ `self` の入れ子のレシーバを渡すのは、レシーバがこの関数の `self` の今の値そのもので（`mut self`
        // なので写さない）、呼ばれる側が `mut self` のメソッドのとき。同じクラスの `self.m(..)` だけ（Arrow のクラスは継承しないので、
        // `self` のクラスは呼ばれる側のクラス）。ほかのレシーバでも、呼ばれる側が `_pre` を持てば空のポインタで `_pre` を呼ぶ
        let children = (plain && self.fn_sigs[sym].param_mutabilities.first().copied() == Some(true))
            .then(|| self.pre_lists.get(sym).cloned())
            .flatten()
            .filter(|l| !l.is_empty());
        let children_from_self = ident_name(object) == Some("self") && self.fresh_var_of(&oh).as_deref() == Some("%_al_self");
        // レシーバのブロック（3-1 の ⅱ）: 写さずに渡すレシーバだけ（`let self` へ `mut` の値を渡すとコピーを渡すので、元のブロックは渡さない）。
        // `let self` へ `mut` の値を渡す（`copy_for_let` が写しうる）ときは、実行時に写さなかった（読むだけと分かって同じハンドルを
        // 渡す）ときだけ元のブロックを渡す（3-1 の ⅴ の ④）: コピーは新しいスロットに積むので、ハンドルが同じなら同じインスタンス。ポインタで写した
        // ときはコピーのブロックを渡す（`copy_blk`・3-24 の ⅱ）。
        // ⚠ 以前は写しうるレシーバには必ず空を渡し、呼ばれる側が `CB_INST_BLOCK` で取り直した（k4 の 1 回に 2 回）。
        let self_block = (plain && self.self_block_fns.contains(sym)).then(|| {
            if ot != Ty::Handle {
                return "null".to_string();
            }
            if let Some(b) = copy_blk {
                return b;
            }
            match recv_blk {
                None => "null".to_string(),
                Some(b) if oh == orig_oh => b,
                Some(b) => {
                    let same = self.fresh_reg();
                    self.ec(&format!("{same} = icmp eq i64 {oh}, {orig_oh}"));
                    let p = self.fresh_reg();
                    self.ec(&format!("{p} = select i1 {same}, ptr {b}, ptr null"));
                    p
                }
            }
        });
        let has_blocks = arg_blocks.iter().any(Option::is_some) || arg_blks.iter().any(Option::is_some);
        let pre = (self_block.is_some() || children.is_some() || has_blocks).then(|| PreArgs {
            self_block,
            children: children.unwrap_or_default(),
            children_from_self,
            // 仮引数の位置ごと（`self` が 0）
            param_blocks: std::iter::once(None).chain(arg_blocks).collect(),
            arg_blocks: arg_blks,
        });
        // ⚠ メソッドのクラスの文脈は切り替えない（object_memory_plan.md 3-26・D-26: 文脈を読む `getattr` などの実行時の検査は無くなった。
        //   以前は `CB_ENTER_METHOD_CTX` / `CB_LEAVE_METHOD_CTX` で包んでいた）
        let r = self.call_impl(sym, &all_params, ret, save, pre);
        if let Some(t) = copy_tmp {
            self.release_temp_owned(&t);
        }
        r
    }

    /// 注釈で決めたレシーバ `oh` のメソッド呼び出しのガード: レシーバが本当に `cls`（今のモジュールの大域のその名前のクラス）の
    /// インスタンスで、`need_mut` なら不変でないとき `b_direct` へ、ほかは `b_name` へ飛ぶ（3-2・D-2）。
    ///
    /// レシーバのブロックを受け取るメソッド（`self_block_fns`）でレシーバがローカル変数なら、先にブロックで確かめる（object_memory_plan.md 3-1 の
    /// ⅱ）: 覚えたブロック（無ければ取る・[`Self::emit_block_ptr`]）が空でなく、ブロックのバイト 8〜15（クラスの型記述子のポインタ）がガードのセル（名前で
    /// 引いたクラスの型記述子のポインタ・0 はまだ）と同じで、`need_mut` なら不変のフラグが立っていなければ `b_direct`。外れたら
    /// `CB_METHOD_GUARD`（セルを埋める）で決める。戻り値はそのブロック（空でありうる・`b_direct` で呼ばれる側へ渡す）。
    /// ⚠ 以前は呼ぶたびに `CB_METHOD_GUARD` を呼んでいた（コンパイル済みの k2 の 25%）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_method_guard(&mut self, sym: &str, cls: &str, oh: &str, need_mut: bool, b_direct: &str, b_name: &str) -> Option<String> {
        use crate::interpreter::value::block;
        let cell = self.ic_cell();
        let inline = !self.typed_mode
            && !self.blk_mode
            && self.self_block_fns.contains(sym)
            && self.block_readable_class(cls)
            && self.fresh_var_of(oh).is_some();
        let mut block = None;
        if inline {
            if let Some(p) = self.emit_block_ptr(cls, oh) {
                let b_miss = self.fresh_blk();
                let nonnull = self.fresh_reg();
                self.ec(&format!("{nonnull} = icmp ne ptr {p}, null"));
                let b_chk = self.fresh_blk();
                self.br_cond(&nonnull, &b_chk, &b_miss);
                self.start_block(&b_chk);
                let cell_ref = cell.trim_start_matches("ptr ").to_string();
                let cid = self.load_block_class(&p);
                let want = self.fresh_reg();
                self.ec(&format!("{want} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
                let same = self.fresh_reg();
                self.ec(&format!("{same} = icmp eq i64 {cid}, {want}"));
                let known = self.fresh_reg();
                self.ec(&format!("{known} = icmp ne i64 {want}, 0"));
                let mut ok = self.fresh_reg();
                self.ec(&format!("{ok} = and i1 {same}, {known}"));
                if need_mut {
                    let flp = self.block_flags_ptr(&p);
                    let head = self.fresh_reg();
                    self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
                    let imm = self.fresh_reg();
                    self.ec(&format!("{imm} = and i64 {head}, {}", block::IMMUTABLE as i64));
                    let writable = self.fresh_reg();
                    self.ec(&format!("{writable} = icmp eq i64 {imm}, 0"));
                    let both = self.fresh_reg();
                    self.ec(&format!("{both} = and i1 {ok}, {writable}"));
                    ok = both;
                }
                self.br_cond(&ok, b_direct, &b_miss);
                self.start_block(&b_miss);
                block = Some(p);
            }
        }
        let cptr = self.str_const(cls.as_bytes());
        let ok = self.call_cb(CB_METHOD_GUARD, &[
            format!("i64 {oh}"), cptr, format!("i32 {}", cls.len()), cell, format!("i32 {}", i32::from(need_mut)),
        ]);
        let cond = self.fresh_reg();
        self.ec(&format!("{cond} = icmp ne i32 {ok}, 0"));
        self.br_cond(&cond, b_direct, b_name);
        block
    }

    /// 注釈で決めたレシーバのメソッド呼び出し（3-2・D-2）: ガード（`CB_METHOD_GUARD`）を通ったときだけ直接呼び、
    /// 外れたら名前で呼ぶ。両方の経路の結果は entry の alloca に置いて合流する（経路の中でブロックが増えても正しい・
    /// mem2reg が phi にする）。引数とレシーバは分岐の前に 1 回だけ評価してある。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_guarded_method_call(
        &mut self,
        sym: &str,
        cls: &str,
        key: &str,
        object: &Expr,
        oh: &str,
        ot: Ty,
        args: &[CallArg],
        arg_exprs: &[(String, Ty)],
        site: CallSite<'_>,
        discarded: bool,
    ) -> String {
        // `mut self` のメソッドは不変インスタンスでガードを外す（名前による呼び出しがエラーにする）
        let need_mut = self.fn_sigs[sym].param_mutabilities.first().copied().unwrap_or(true);
        let slot = format!("%_mres{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca i64, align 8"));
        let (b_direct, b_name, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let p = self.emit_method_guard(sym, cls, oh, need_mut, &b_direct, &b_name);
        self.start_block(&b_direct);
        let rd = self.emit_direct_method_call(sym, cls, object, oh, ot, args, arg_exprs, p.as_deref());
        self.ec(&format!("store i64 {rd}, ptr {slot}"));
        self.br(&b_join);
        self.start_block(&b_name);
        // 値を使わない呼び出し（式の文）なら、名前による呼び出しが積む値（引数のボックス・結果）を経路の中で巻き戻す（7-17）
        let region = discarded.then(|| self.begin_fallback_region()).flatten();
        let rn = self.emit_method_call_by_name(key, object, oh, args, arg_exprs, site);
        self.ec(&format!("store i64 {rn}, ptr {slot}"));
        self.end_fallback_region(region);
        self.br(&b_join);
        self.start_block(&b_join);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load i64, ptr {slot}"));
        r
    }

    /// [`Self::emit_guarded_method_call`] の、`int` / `float` を返すメソッドの版（copy_alloc_speed_plan.md 7-5）: 両方の経路の結果を
    /// **生の値**（`i64` / `double`）で合流する。以前はハンドルで合流していたので、当たりの経路でも `_impl` の `double` を
    /// ボックスに詰め直し、結果を使う演算も型の無い経路（`binop` のコールバック）になっていた（`e += b.kinetic()` で 1 回 4 コールバック）。
    /// 外れたときの経路（名前による呼び出し）の結果は `CB_EXPECT_RET` で宣言の型どおりに開け、違う型なら `TypeError`
    /// （黙って変換しない・利用者の決定 2026-11-17・旧 known_problems.md #1）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_guarded_method_call_typed(
        &mut self,
        sym: &str,
        cls: &str,
        key: &str,
        object: &Expr,
        oh: &str,
        ot: Ty,
        args: &[CallArg],
        arg_exprs: &[(String, Ty)],
        site: CallSite<'_>,
    ) -> (String, Ty) {
        let ret = self.fn_sigs[sym].ret;
        let t = llvm_ty(ret);
        let need_mut = self.fn_sigs[sym].param_mutabilities.first().copied().unwrap_or(true);
        let slot = format!("%_mres{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca {t}, align 8"));
        let (b_direct, b_name, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let p = self.emit_method_guard(sym, cls, oh, need_mut, &b_direct, &b_name);
        self.start_block(&b_direct);
        let (rd, rt) = self.emit_direct_method_call_typed(sym, cls, object, oh, ot, args, arg_exprs, p.as_deref());
        let rd = if ret == Ty::Float { self.to_f64(&rd, rt) } else { self.to_i64(&rd, rt) };
        self.ec(&format!("store {t} {rd}, ptr {slot}"));
        self.br(&b_join);
        self.start_block(&b_name);
        // 結果は宣言の型どおりに開けた生の数なので、名前による呼び出しが積む値は経路の中で巻き戻す（7-17）
        let region = self.begin_fallback_region();
        let rn = self.emit_method_call_by_name(key, object, oh, args, arg_exprs, site);
        let shown = format!("{cls}.{key}");
        let name = self.str_const(shown.as_bytes());
        let kind = i32::from(ret == Ty::Float);
        let bits = self.call_cb(CB_EXPECT_RET, &[format!("i64 {rn}"), format!("i32 {kind}"), name, format!("i32 {}", shown.len())]);
        let v = if ret == Ty::Float {
            let f = self.fresh_reg();
            self.ec(&format!("{f} = bitcast i64 {bits} to double"));
            f
        } else {
            bits
        };
        self.ec(&format!("store {t} {v}, ptr {slot}"));
        self.end_fallback_region(region);
        self.br(&b_join);
        self.start_block(&b_join);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load {t}, ptr {slot}"));
        (r, ret)
    }

    /// 番号で呼ぶメソッドの呼び出しなら、その番号（レシーバの静的な型が組み込みの値で、位置引数だけ・speed_plan.md 2-4）。
    /// [`Self::emit_fast_method`] と [`Self::gen_fast_method_lit`] が同じ判定を使う。
    fn fast_method_id(&self, key: &str, object: &Expr, args: &[CallArg]) -> Option<crate::interpreter::FastMethod> {
        use crate::interpreter::FastMethod as M;
        let id = M::from_name(key);
        let positional = args.iter().all(|a| matches!(a, CallArg::Positional(_)));
        (id != M::Other && positional && self.builtin_receiver(object)).then_some(id)
    }

    /// 番号で呼ぶメソッドの**文字列のリテラルの引数を評価せずに**渡す（`s.replace(",", ";")`・`CB_CALL_METHOD_FAST_LIT`・
    /// speed_plan.md 2-29）。リテラルは箇所ごとの `{ セル, ポインタ, 長さ }` の大域（`ArStrLit`）のポインタで渡し、コールバックがスレッドの
    /// 定数表から借りる（反復ごとにアリーナへ積まない）。評価の順は今までと同じ（引数 → レシーバ。リテラルの評価に副作用は無い）。
    /// 当てはまらなければ何も評価せずに `None`（`gen_call` が今までどおり評価する）。
    pub(in crate::partial_compiler::llvm_codegen) fn gen_fast_method_lit(
        &mut self,
        func: &Expr,
        args: &[CallArg],
        site: CallSite<'_>,
    ) -> Option<String> {
        use crate::interpreter::FastMethod as M;
        let Expr::Attr { object, attr, .. } = func else { return None };
        let id = self.fast_method_id(attr, object, args)?;
        // `append` はリストへの専用の経路（`emit_fast_method`）・既定値を埋めた呼び出しは名前の経路へ渡す分が違う・
        // レシーバのクラスが分かるなら直接呼ぶ経路（`gen_call`）
        let has_lit = args.iter().any(|a| matches!(a.expr(), Expr::Str(_)));
        if id == M::Append || args.len() > 2 || !has_lit || site.written != args.len() || self.receiver_class(object).is_some() {
            return None;
        }
        // ポインタを持つ `set[str]` の名前へのリテラルは `gen_push_text` が領域から足す（3-24 の ⅹⅴ）
        if id == M::Add && self.set_addr_slot(object, false).is_some() {
            return None;
        }
        let mut handles = Vec::with_capacity(args.len());
        let mut lit_mask = 0u32;
        for (i, a) in args.iter().enumerate() {
            if let Expr::Str(s) = a.expr() {
                handles.push(self.str_lit_arg(s));
                lit_mask |= 1 << i;
            } else {
                let (v, vt) = self.gen_expr(a.expr());
                handles.push(self.to_handle(&v, vt));
            }
        }
        let (ov, ot) = self.gen_expr(object);
        let oh = self.to_handle(&ov, ot);
        let mask = self.method_mut_mask(object, args);
        let arr = self.spill_handle_array(&handles, "margs");
        Some(self.call_cb(CB_CALL_METHOD_FAST_LIT, &[
            format!("i32 {}", id as i32), format!("i64 {oh}"), format!("ptr {arr}"), format!("i32 {}", handles.len()),
            format!("i32 {mask}"), format!("i32 {lit_mask}"),
        ]))
    }

    /// `s.add(<文字列>)`（`s` は `set[str]` のローカル）・`xs.append(<文字列>)`（`xs` は `list[str]` のローカル）で、引数が領域へ書ける
    /// 文字列（連結・数の `str(..)` など・[`Self::str_slot_friendly`]）なら、引数を一時の `str` の領域へ書き（`STR_CONCAT_INTO`）、
    /// `CB_PUSH_TEXT` が領域から取り出して足す（object_memory_plan.md 3-14 の ⅹ）。文字列も結果の `None` もアリーナに積まないので、
    /// 足すだけのループは反復ごとに巻き戻さない。評価の順は今までと同じ（引数 → レシーバ）。
    /// 当てはまらなければ何も評価せずに `None`。リテラルの引数は [`Self::gen_fast_method_lit`]、スロットの `list` はスロットの経路に任せる
    /// （レシーバは名前だけ）。
    ///
    /// 例: `words.add("w" + str(i % 50))`
    pub(in crate::partial_compiler::llvm_codegen) fn gen_push_text(
        &mut self,
        func: &Expr,
        args: &[CallArg],
        site: CallSite<'_>,
    ) -> Option<String> {
        use crate::type_check::InferredType as T;
        let Expr::Attr { object, attr, .. } = func else { return None };
        let [CallArg::Positional(arg)] = args else { return None };
        if self.typed_mode || self.blk_mode || site.written != 1 || ident_name(object).is_none() {
            return None;
        }
        self.fast_method_id(attr, object, args)?;
        let kind = match (attr.as_str(), self.value_ty(object)) {
            ("add", Some(T::SetOf(t))) if *t == T::Str => 0,
            ("append", Some(T::ListOf(t))) if *t == T::Str => 1,
            _ => return None,
        };
        // ポインタで持つ `str` のローカル・仮引数（3-24 の ⅸ）: ボックスの参照を 1 つ足して一時領域へ写し、`CB_PUSH_TEXT` がそれを取り出す
        let held = self.str_slot_of(arg);
        // リテラルは従来の経路（`gen_fast_method_lit`）。ポインタを持つ `set[str]` の名前（3-24 の ⅹⅴ）へはリテラルも領域から足す
        let lit_ok = kind == 0 && self.set_addr_slot(object, false).is_some();
        if held.is_none() && ((matches!(arg, Expr::Str(_)) && !lit_ok) || !self.str_slot_friendly(arg)) {
            return None;
        }
        let slot = format!("%_pt{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca ptr, align 8"));
        self.ea(&format!("store ptr null, ptr {slot}"));
        match held {
            Some(src) => self.emit_str_slot_copy(&slot, &src),
            None => self.emit_str_into(&slot, None, arg),
        }
        let (ov, ot) = self.gen_expr(object);
        let oh = self.to_handle(&ov, ot);
        // ブロックの借りたポインタを持つ `set[str]` の名前（3-24 の ⅹⅴ）: 実行時の表で足し、決まらなければ従来の経路
        if let Some(dp) = (kind == 0).then(|| self.set_addr_slot(object, false)).flatten() {
            let r = self.call_cb(CB_SET_ADD_TEXT_AT, &[format!("ptr {dp}"), format!("ptr {slot}")]);
            let ok = self.fresh_reg();
            self.ec(&format!("{ok} = icmp ne i32 {r}, 0"));
            let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
            self.br_cond(&ok, &b_done, &b_slow);
            self.start_block(&b_slow);
            self.call_cb(CB_PUSH_TEXT, &[format!("i64 {oh}"), format!("ptr {slot}"), format!("i32 {kind}")]);
            self.br(&b_done);
            self.start_block(&b_done);
            return Some("0".to_string()); // `None`
        }
        self.call_cb(CB_PUSH_TEXT, &[format!("i64 {oh}"), format!("ptr {slot}"), format!("i32 {kind}")]);
        Some("0".to_string()) // `None`
    }

    /// 文字列のリテラル `s` の `ArStrLit`（`{ セル, ポインタ, 長さ }`）を DLL の大域に置き、そのポインタを `i64` の定数式で返す。
    fn str_lit_arg(&mut self, s: &str) -> String {
        let ptr = self.str_const(s.as_bytes());
        let name = format!("_ml{}", self.ic_ctr);
        self.ic_ctr += 1;
        self.str_globals.push_str(&format!(
            "@{name} = internal global {{ i64, ptr, i64 }} {{ i64 0, {ptr}, i64 {} }}, align 8\n",
            s.len()
        ));
        format!("ptrtoint (ptr @{name} to i64)")
    }

    /// `x.f.append(v)`（`f` は `x` のクラスのスロットの `list`・[`Self::gen_ref_slot_read`]）を、リストをアリーナに積まずにスロットのポインタで入れる
    /// （`CB_LIST_PUSH_NUM_AT` / `CB_LIST_PUSH_AT`・object_memory_plan.md 3-1 の ⅴ の ①）。引数 `arg_exprs` は評価済み（評価の順は今までと
    /// 同じく引数 → レシーバ）。スロットが使えなければコールバックが今までの読み出しのハンドルで `list_push` / `list_push_num` と同じことをする。
    /// 当てはまらなければ何も出さずに `None`。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_slot_list_append(
        &mut self,
        func: &Expr,
        args: &[CallArg],
        arg_exprs: &[(String, Ty)],
        site: CallSite<'_>,
    ) -> Option<String> {
        use crate::interpreter::FastMethod as M;
        let Expr::Attr { object, attr, .. } = func else { return None };
        let [(v, vt)] = arg_exprs else { return None };
        if self.fast_method_id(attr, object, args)? != M::Append || site.written != 1 || self.callee_is_evaluated(object) {
            return None;
        }
        if !matches!(self.value_ty(object), Some(crate::type_check::InferredType::ListOf(_))) {
            return None;
        }
        // スロットが空だった経路で読んだリストのハンドルは、追加した後で巻き戻す（3-1 の ⅴ の ⑥）
        let (a, lh, miss) = self.gen_ref_slot_read_saving(object, crate::interpreter::value::SlotKind::List)?;
        match vt {
            // 容量の内ならその場で書く（object_memory_plan.md 3-3 の ⅰ・`coll_inline.rs`）
            Ty::Int => self.emit_inline_list_push_num(&a, &lh, v, false),
            Ty::Float => {
                let bits = self.fresh_reg();
                self.ec(&format!("{bits} = bitcast double {v} to i64"));
                self.emit_inline_list_push_num(&a, &lh, &bits, true);
            }
            // アリーナに積まずに作ったインスタンスはポインタのまま移す（object_memory_plan.md 3-10 の ⅴ）
            Ty::Handle if self.owned_built.contains_key(v) => {
                // 作りたての値が何も共有しないクラスなら、容量の内で配列へ直接書く（3-11 の ⅵ）
                let inline = matches!(self.value_ty(object), Some(crate::type_check::InferredType::ListOf(e))
                    if matches!(&*e, crate::type_check::InferredType::NamedInstance(c) if self.fresh_unshared_classes.contains(c)));
                self.emit_list_push_owned(Some(&a), &lh, v, inline)
            }
            Ty::Bool | Ty::Handle => {
                let h = self.to_handle(v, *vt);
                // `emit_fast_method` と同じフラグ（2 = 生成の結果・1 = 作りたての値）
                let fresh = if self.built_regs.contains(&h) { 2 } else { i32::from(self.fresh_regs.contains(&h)) };
                self.call_cb(CB_LIST_PUSH_AT, &[format!("ptr {a}"), format!("i64 {lh}"), format!("i64 {h}"), format!("i32 {fresh}")]);
            }
        }
        self.rewind_slot_miss(&a, miss);
        Some("0".to_string()) // `None`
    }

    /// `xs.append(C(..))` / `xs.append(f(..))`（`xs` の静的な型が `list[C]`・`C` は `__copy__` を持たないこのモジュールのクラス・`f` は `C` を
    /// 持っているポインタで返す関数）なら、引数の呼び出しにフラグを付ける（`owned_build_for`・object_memory_plan.md 3-10 の ⅴ）。生成はアリーナに
    /// 積まずに作り（当てはまれば `owned_built`）、`append` の経路（[`Self::emit_slot_list_append`] / [`Self::emit_fast_method`]）が
    /// [`Self::emit_list_push_owned`] でポインタのままリストへ移す。付けたフラグ（呼ぶ側が引数を評価した後で外す）。
    ///
    /// 例: `mut xs: list[P] = []; xs.append(P(1.0, 2.0))` の `P` の式のポインタ
    pub(in crate::partial_compiler::llvm_codegen) fn mark_owned_append(
        &mut self,
        func: &Expr,
        args: &[CallArg],
        site: CallSite<'_>,
    ) -> Option<usize> {
        use crate::interpreter::FastMethod as M;
        use crate::type_check::InferredType as T;
        if self.typed_mode || self.blk_mode || self.terminated || site.written != 1 {
            return None;
        }
        let Expr::Attr { object, attr, .. } = func else { return None };
        if self.fast_method_id(attr, object, args)? != M::Append {
            return None;
        }
        let [CallArg::Positional(arg)] = args else { return None };
        let Some(T::ListOf(e)) = self.value_ty(object) else { return None };
        let T::NamedInstance(class) = *e else { return None };
        let k = self.owned_append_key(arg, &class)?;
        self.owned_build_for.insert(k);
        Some(k)
    }

    /// `list[class]` へ足す引数 `arg` を、アリーナに積まずに作れる（[`Self::owned_call_of`]）なら、そのフラグの鍵（呼ぶ側が `owned_build_for` へ
    /// 入れ、評価した後で外す）。`class` は `__copy__` を持たず、`arg` はクラスの生成か `class` を持っているポインタで返す呼び出し。
    pub(in crate::partial_compiler::llvm_codegen) fn owned_append_key(&self, arg: &Expr, class: &str) -> Option<usize> {
        let Expr::Call { func: cf, .. } = arg else { return None };
        if self.typed_mode || self.blk_mode || self.terminated || self.copy_hook_classes.contains(class) {
            return None;
        }
        // 名前の呼び出しは、ローカルの名前（関数の値）でなく、クラスの生成か持っているポインタで返す関数。メソッドの呼び出しはレシーバのクラスが
        // 確かで持っているポインタで返すもの（3-10 の ⅻ・[`Self::owned_call_of`]）
        if let Some(callee) = ident_name(cf) {
            if self.is_local(callee) || (callee == class && !self.all_class_fields.contains_key(callee)) {
                return None;
            }
        }
        let (made, k) = self.owned_call_of(arg)?;
        (made == class).then_some(k)
    }

    /// アリーナに積まずに作った生成の結果 `v`（`owned_built`）を、リストの末尾へポインタのまま移す（`CB_LIST_PUSH_OWNED`・3-10 の ⅴ）。
    /// `slot` はスロットのポインタ（`x.f.append`・空なら `lh` のリスト）。従来の経路で作った（ポインタが null）ならそのハンドルを生成の結果（2）として
    /// `CB_LIST_PUSH_AT` / `CB_LIST_PUSH` で入れる。どちらの経路でも、呼ぶ前に一時領域を空にする（コールバックが参照を受け取る）。
    /// `inline`（スロットのポインタがあり、作りたての値が何も共有しないクラス・3-11 の ⅵ）なら、まず `@_ar_list_push_obj` で容量の内に直接書き、
    /// 書けなかったときだけ `list_push_owned`（コールバックと同じく写さずに入れる）。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_list_push_owned(&mut self, slot: Option<&str>, lh: &str, v: &str, inline: bool) {
        let (blk, tmp) = self.owned_built.remove(v).expect("an owned construction");
        self.forget_owned_slot(&tmp);
        if self.terminated {
            return;
        }
        let nonnull = self.fresh_reg();
        self.ec(&format!("{nonnull} = icmp ne ptr {blk}, null"));
        let (b_own, b_old, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&nonnull, &b_own, &b_old);
        self.start_block(&b_own);
        self.ec(&format!("store ptr null, ptr {tmp}"));
        let sp = slot.map_or("null".to_string(), str::to_string);
        if inline && slot.is_some() {
            let ok = self.fresh_reg();
            self.ec(&format!("{ok} = call i1 @_ar_list_push_obj(ptr {sp}, ptr {blk})"));
            let b_cb = self.fresh_blk();
            self.br_cond(&ok, &b_join, &b_cb);
            self.start_block(&b_cb);
        }
        self.call_cb(CB_LIST_PUSH_OWNED, &[format!("ptr {sp}"), format!("i64 {lh}"), format!("ptr {blk}")]);
        self.br(&b_join);
        self.start_block(&b_old);
        self.ec(&format!("store ptr null, ptr {tmp}"));
        match slot {
            Some(a) => self.call_cb(CB_LIST_PUSH_AT, &[format!("ptr {a}"), format!("i64 {lh}"), format!("i64 {v}"), "i32 2".to_string()]),
            None => self.call_cb(CB_LIST_PUSH, &[format!("i64 {lh}"), format!("i64 {v}"), "i32 2".to_string()]),
        };
        self.br(&b_join);
        self.start_block(&b_join);
    }

    /// レシーバの静的な型が組み込みの値で、番号を持つメソッドの呼び出し（位置引数だけ）なら、番号で呼ぶ（speed_plan.md 2-4）。
    /// リストへの `append` は何も積まない専用のコールバック（数はボックスに入れない）。当てはまらなければ何も出さずに `None`。
    fn emit_fast_method(
        &mut self,
        key: &str,
        object: &Expr,
        oh: &str,
        args: &[CallArg],
        arg_exprs: &[(String, Ty)],
    ) -> Option<String> {
        use crate::interpreter::FastMethod as M;
        let id = self.fast_method_id(key, object, args)?;
        let is_list = matches!(self.value_ty(object), Some(crate::type_check::InferredType::ListOf(_)));
        if let (M::Append, true, [(v, vt)]) = (id, is_list, arg_exprs) {
            match vt {
                Ty::Int => {
                    self.call_cb(CB_LIST_PUSH_NUM, &[format!("i64 {oh}"), format!("i64 {v}"), "i32 0".to_string()]);
                }
                Ty::Float => {
                    let bits = self.fresh_reg();
                    self.ec(&format!("{bits} = bitcast double {v} to i64"));
                    self.call_cb(CB_LIST_PUSH_NUM, &[format!("i64 {oh}"), format!("i64 {bits}"), "i32 1".to_string()]);
                }
                // アリーナに積まずに作ったインスタンスはポインタのまま移す（object_memory_plan.md 3-10 の ⅴ）
                Ty::Handle if self.owned_built.contains_key(v) => self.emit_list_push_owned(None, oh, v, false),
                Ty::Bool | Ty::Handle => {
                    let h = self.to_handle(v, *vt);
                    // 2 = 生成の結果（3-1 の ⅳ の ①・入れ子の値まで共有していなければ格納の走査を省く）・1 = 作りたての値
                    let fresh = if self.built_regs.contains(&h) { 2 } else { i32::from(self.fresh_regs.contains(&h)) };
                    self.call_cb(CB_LIST_PUSH, &[format!("i64 {oh}"), format!("i64 {h}"), format!("i32 {fresh}")]);
                }
            }
            return Some("0".to_string()); // `None`
        }
        // `set[int]` への整数の追加は、数をボックスに入れずに足す（何も積まない・object_memory_plan.md 3-14 の ⅸ）。要素の型が `int` でない
        // `set` は今までどおり（`set[float]` へ整数を足す形の値は VM の経路に任せる）
        let is_set = matches!(self.value_ty(object), Some(crate::type_check::InferredType::SetOf(t)) if *t == crate::type_check::InferredType::Int);
        if let (M::Add, true, [(v, Ty::Int)]) = (id, is_set, arg_exprs) {
            // ブロックの借りたポインタを持つ名前（3-24 の ⅹⅴ）: 実行時の表で足し、決まらなければ従来の経路
            let Some(dp) = self.set_addr_slot(object, true) else {
                self.call_cb(CB_SET_ADD_NUM, &[format!("i64 {oh}"), format!("i64 {v}")]);
                return Some("0".to_string()); // `None`
            };
            let r = self.call_cb(CB_SET_ADD_NUM_AT, &[format!("ptr {dp}"), format!("i64 {v}")]);
            let ok = self.fresh_reg();
            self.ec(&format!("{ok} = icmp ne i32 {r}, 0"));
            let (b_slow, b_done) = (self.fresh_blk(), self.fresh_blk());
            self.br_cond(&ok, &b_done, &b_slow);
            self.start_block(&b_slow);
            self.call_cb(CB_SET_ADD_NUM, &[format!("i64 {oh}"), format!("i64 {v}")]);
            self.br(&b_done);
            self.start_block(&b_done);
            return Some("0".to_string()); // `None`
        }
        let mask = self.method_mut_mask(object, args);
        let handles: Vec<String> = arg_exprs.iter().map(|(v, vt)| self.to_handle(v, *vt)).collect();
        let (arr, n) = if handles.is_empty() {
            ("ptr null".to_string(), 0)
        } else {
            (format!("ptr {}", self.spill_handle_array(&handles, "margs")), handles.len())
        };
        Some(self.call_cb(CB_CALL_METHOD_FAST, &[
            format!("i32 {}", id as i32), format!("i64 {oh}"), arr, format!("i32 {n}"), format!("i32 {mask}"),
        ]))
    }

    /// 名前によるメソッド呼び出し（`CB_CALL_METHOD_IC`・外のメソッド・コンパイルしていないメソッド・ガードが外れたとき）。
    /// 呼ばれる側の仮引数の `let` / `mut` はここでは分からないので、渡す値が `mut` かを `mut_mask` で渡し、
    /// 複製は `ar_call_method_ic` が呼ばれる側の宣言を見て行う（D-8・1-5）。箇所ごとのセル（名前の検査を 1 回にする）と、
    /// レシーバが外部言語だったときの戻り値の検査の情報（`ffi_call_info`）も渡す（11-3・D-12）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_method_call_by_name(
        &mut self,
        key: &str,
        object: &Expr,
        oh: &str,
        args: &[CallArg],
        arg_exprs: &[(String, Ty)],
        site: CallSite<'_>,
    ) -> String {
        // 埋めた既定値は渡さない（2-12）
        let (args, arg_exprs) = (&args[..site.written.min(args.len())], &arg_exprs[..site.written.min(args.len())]);
        // 組み込みの値のメソッドで番号があれば番号で（speed_plan.md 2-4）
        if !self.annotations.is_untyped_call(site.node_id) {
            if let Some(r) = self.emit_fast_method(key, object, oh, args, arg_exprs) {
                return r;
            }
        }
        let method_ptr = self.str_const(key.as_bytes());
        let method_len = key.len() as i32;
        let mask = self.method_mut_mask(object, args);
        let handles: Vec<String> = arg_exprs.iter()
            .map(|(v, vt)| self.to_handle(v, *vt))
            .collect();
        self.emit_arg_types_check(oh, Some(key), &handles, site);
        let (args_arr, n) = if handles.is_empty() {
            ("ptr null".to_string(), 0)
        } else {
            let n = handles.len();
            (format!("ptr {}", self.spill_handle_array(&handles, "margs")), n)
        };
        // `Trait::attr` の形（`TraitAccess`）は VM も表示情報を記録しない（外部言語のレシーバにならない）
        let info = (!key.contains("::"))
            .then(|| crate::partial_compiler::llvm_codegen::ffi_call_info(self.annotations, site.node_id, site.span, object, key))
            .flatten();
        let (info_ptr, info_len) = match info {
            Some(i) => (self.str_const(i.as_bytes()), i.len()),
            None => ("ptr null".to_string(), 0),
        };
        let cell = self.ic_cell();
        self.emit_call_fresh_mask(oh, &handles);
        let r = self.call_cb(CB_CALL_METHOD_IC, &[
            cell, format!("i64 {oh}"), method_ptr, format!("i32 {method_len}"),
            args_arr, format!("i32 {n}"), format!("i32 {mask}"), info_ptr, format!("i32 {info_len}"),
        ]);
        // 組み込みの値のメソッドはインタープリタが実行し、結果を必ず新しいスロットに積む（コンパイル済みの関数が引数のハンドルを
        // そのまま返すことは無い）ので、束縛で共有していなければ複製しない（2-1・12-1）
        if self.builtin_receiver(object) {
            self.fresh_regs.insert(r.clone());
        }
        r
    }
}
