// llvm_codegen/expr/direct_calls.rs — 直接呼び出しの実引数・呼び出し命令・文脈の切り替え。

use super::*;

impl<'a> GenCtx<'a> {
    /// Build the argument string for a `@{sym}_fast(...)` call.
    /// Returns None if a flattened operand has no pre-read values here (fallback to _impl).
    ///
    /// The _fast ABI of `sym` is given by the CALLEE (`FnSig::fast_flat`), parameter by parameter
    /// (the receiver is param 0): a flattened class param takes all its typed fields as scalars,
    /// any other param an i64 handle.
    ///
    /// ⚠ **全部確かめてから出力する。** 以前は途中の `?` で `None` を返すと、それまでに出した
    /// 引数の評価コードが残ったまま `_impl` 経路で評価し直していた（副作用のある引数が 2 回走る）。
    /// ⚠ 展開は呼ばれる側の表に従う。以前は「呼ぶ側に先読みがあるか」で展開を決めており、
    /// 呼ばれる側がその仮引数をハンドルで受ける（`mut`・本体で書き換える）と並びが食い違った。
    pub(in crate::partial_compiler::llvm_codegen) fn build_fast_call_args(&mut self, sym: &str, object: &Expr, args: &[CallArg]) -> Option<String> {
        let sig = self.fn_sigs.get(sym)?;
        let (flat, muts, tys) = (sig.fast_flat.clone(), sig.param_mutabilities.clone(), sig.param_tys.clone());
        let operands: Vec<&Expr> = std::iter::once(object).chain(args.iter().map(|a| a.expr())).collect();
        if flat.len() != operands.len() { return None; }

        // 1) check: every flattened operand is a pre-read receiver of the same class here
        let mut plans: Vec<Option<Vec<(String, Ty)>>> = Vec::with_capacity(operands.len());
        for (op, want) in operands.iter().zip(&flat) {
            let Some(want_cls) = want else { plans.push(None); continue };
            let name = ident_name(op)?;
            let have_cls = if name == "self" {
                self.current_class.clone()?
            } else {
                self.param_classes.get(name)?.clone()
            };
            if &have_cls != want_cls { return None; }
            let mut loads = Vec::new();
            for (field_name, _) in self.class_fields_ord.get(want_cls)? {
                loads.push(self.preread_fields.get(&format!("{name}.{field_name}"))?.clone());
            }
            plans.push(Some(loads));
        }

        // 2) emit
        let mut parts: Vec<String> = Vec::new();
        for (i, (op, plan)) in operands.iter().zip(plans).enumerate() {
            match plan {
                Some(loads) => {
                    for (al, ty) in loads {
                        let r = self.fresh_reg();
                        self.ec(&format!("{r} = load {}, ptr {al}", llvm_ty(ty)));
                        parts.push(format!("{} {r}", llvm_ty(ty)));
                    }
                }
                None => {
                    let (v, vt) = self.gen_expr(op);
                    parts.push(self.abi_operand(&v, vt, tys[i], op, muts[i], i == 0, sym, false));
                }
            }
        }
        Some(parts.join(", "))
    }

    /// モジュール内のメソッド `@{sym}_impl` へ直接渡すハンドル列（[0] = 受け手）。
    /// 呼ばれる側が `let` で受ける仮引数・`let self` には、`mut` の値を複製して渡す（D-8・1-5）。
    /// ⚠ 以前はどちらの直接呼び出しも複製せず、`mut` の値を `let` で受けたメソッドが返した値が
    /// 呼び出し元のその後の書き換えで一緒に変わった（§0.3 ⑤）。
    /// `recv_blk`: 呼ぶ側が表で確かめた受け手 `oh` の塊（受け手の塊を受け取るメソッドだけ）。あれば `let self` の写しを番地で作りうる
    /// （[`GenCtx::copy_for_let_with_block`]・3-24 の ⅱ）。戻り値の 3 つ目は、そのとき呼ばれる側へ渡す塊。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn method_call_operands(
        &mut self,
        sym: &str,
        object: &Expr,
        oh: &str,
        ot: Ty,
        args: &[CallArg],
        arg_exprs: &[(String, Ty)],
        arg_blocks: &[Option<String>],
        recv_blk: Option<&str>,
    ) -> (String, Vec<String>, Option<String>) {
        // `sym` はモジュール内の関数（`is_module_fn`）なので `fn_sigs` に必ずある。
        let muts = self.fn_sigs[sym].param_mutabilities.clone();
        let tys = self.fn_sigs[sym].param_tys.clone();
        // 仮引数より多い引数は `_impl` の型が合わず clang が落とす（ここの選択は結果に効かない）。
        let callee_mut = |i: usize| muts.get(i).copied().unwrap_or(true);
        let (recv, recv_copy_blk) = self.copy_for_let_with_block(oh, ot, object, callee_mut(0), true, sym, false, recv_blk);
        let mut out = Vec::new();
        for (i, ((v, vt), a)) in arg_exprs.iter().zip(args).enumerate() {
            // 番地で渡す引数は写さない（`let` の変数・作りたての値。ハンドルは速い道なら 0・3-10 の ⅻ）
            if arg_blocks.get(i).is_some_and(Option::is_some) {
                out.push(format!("i64 {v}"));
                continue;
            }
            let pty = tys.get(i + 1).copied().unwrap_or(Ty::Handle);
            // 受け手とほかの引数のどれとも重ならない引数（同じ変数の別のフィールド）か（4-6）
            let others: Vec<&Expr> = std::iter::once(object)
                .chain(args.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, x)| x.expr()))
                .collect();
            let disjoint = self.disjoint_from_all(a.expr(), &others);
            out.push(self.abi_operand(v, *vt, pty, a.expr(), callee_mut(i + 1), false, sym, disjoint));
        }
        (recv, out, recv_copy_blk)
    }

    /// 引数 1 つを呼ばれる側の内部 ABI（4-1・D-3）に合わせた被演算子（`i64 %x` / `double %y`）にする。
    /// `int` / `float` の仮引数は生値（型検査が同じ型しか通さない）、ほかはハンドルで、`let` で受ける `mut` の値は
    /// 複製する（D-8・1-5）。⚠ 以前は全部ハンドルに箱詰めし、呼ばれた側が入口で開けていた。
    #[allow(clippy::too_many_arguments)]
    fn abi_operand(&mut self, v: &str, vt: Ty, pty: Ty, operand: &Expr, callee_mutable: bool, is_self: bool, callee: &str, disjoint: bool) -> String {
        match pty {
            Ty::Int => format!("i64 {}", self.to_i64(v, vt)),
            Ty::Float => format!("double {}", self.to_f64(v, vt)),
            _ => {
                let h = self.to_handle(v, vt);
                format!("i64 {}", self.copy_for_let(&h, vt, operand, callee_mutable, is_self, callee, disjoint))
            }
        }
    }

    /// `@{sym}_impl` を内部 ABI（4-1）で呼び、結果をその型のまま返す: `float` → `double`、`int` → 生の i64、
    /// ほか → ハンドル。呼ばれた側がハンドルを作りうる（`pushing_fns`）か、被演算子を複製した（`save` がある）ときだけ、
    /// アリーナを保存点まで巻き戻す（1-15・9-2・copy_alloc_speed_plan.md 7-12）。
    /// `save`: 被演算子の複製の前に取った保存点（`finish_call_save`）。あればそこまで巻き戻して複製も捨てる。
    ///
    /// 値を積まない関数（`pushing_fns` に無い・`lcg` のような数値だけの関数や、フィールドを書いて `None` を返す
    /// メソッド）は、複製が無ければ前後で何もしない。ハンドルを返す場合も、呼ばれた側が何も積まないので、返るのは
    /// 呼ぶ前からある欄（引数・`None` など）で、積み直さずにそのまま使える。
    /// ⚠ 7-12 より前は `int` / ハンドルを返す呼び出しが、呼ばれた側が何も積まなくても毎回 `ar_arena_save` /
    ///   `ar_arena_compact` を払っていた（コンパイル済みの k1 で 1 体の更新に 3 組・うち 1 組は値を積まないメソッドの呼び出し）。
    /// ⚠ 「積まない」は呼ばれた側の本体が積む箇所（`push_sites`）を出さないこと。積む箇所に数えないコールバックが
    ///   走らせた利用者のコードの入れ子のネイティブ呼び出しは、その呼び出しが抜けるときに自分で巻き戻す（known_bugs.md #25）。
    ///
    /// `pre`: 番地を受け取る変種（`@{sym}_pre`・copy_alloc_speed_plan.md 7-19）へ渡すもの（[`PreArgs`]）。
    /// `self` の入れ子の受け手は、呼ぶ直前に、この関数が覚えている同じ（属性, クラス）の置き場を読んで渡す（覚えていなければ空）。
    ///
    /// 周ごとに巻き戻すループの本体では、ハンドルを返す呼び出しの後の巻き戻しを省き、ループの巻き戻しに任せる
    /// （[`Self::loop_rewinds_calls`]・object_memory_plan.md 3-1 の ⅴ の ③）。
    pub(super) fn call_impl(&mut self, sym: &str, params: &str, ret: Ty, save: Option<CallSave>, pre: Option<PreArgs>) -> (String, Ty) {
        // `CallSave::Loop`: 被演算子の複製の時点で任せると決めた（`copy_for_let`）
        let deferred = match &save {
            Some(CallSave::Loop) => true,
            None => !matches!(ret, Ty::Float | Ty::Int) && self.loop_rewinds_calls(sym),
            Some(_) => false,
        };
        let save = if deferred { None } else { self.save_before_call(sym, save) };
        // 巻き戻しを省いても、呼ばれた側が積んだものは残るので、積む箇所に数える（ループが巻き戻す・この関数も積む関数の
        // まま。省かない道の `CB_ARENA_COMPACT`（残す値あり）も 1 箇所に数えていた）
        if deferred && self.pushing_fns.contains(sym) {
            self.note_push();
        }
        // 置き場は呼ぶ直前に読む: 間にほかの呼び出しがあれば `finish_block_cache` がその後で空にしているので、読んだ値は
        // 呼ぶ時点で正しい（空なら呼ばれる側が取り直す）
        let (callee, params) = match pre {
            Some(pre) => {
                let mut ps = params.to_string();
                if let Some(b) = &pre.self_block {
                    ps.push_str(&format!(", ptr {b}"));
                }
                for (a, c) in &pre.children {
                    let slot = pre
                        .children_from_self
                        .then(|| self.ap_vars.get(&("%_al_self".to_string(), a.clone())))
                        .flatten()
                        .filter(|(_, sc)| sc == c)
                        .map(|(slot, _)| slot.clone());
                    let v = match slot {
                        Some(slot) => {
                            let p = self.fresh_reg();
                            self.ec(&format!("{p} = load ptr, ptr {slot}"));
                            p
                        }
                        None => "null".to_string(),
                    };
                    ps.push_str(&format!(", ptr {v}"));
                }
                // 番地で受け取る仮引数の番地（3-10 の ⅲ・`_pre` の追加の仮引数の最後）
                for (i, c) in self.addr_params.get(sym).cloned().unwrap_or_default().iter().enumerate() {
                    if c.is_some() {
                        let b = pre.param_blocks.get(i).cloned().flatten().unwrap_or_else(|| "null".to_string());
                        ps.push_str(&format!(", ptr {b}"));
                    }
                }
                // 塊も受け取る仮引数の塊（3-24 の ⅲ・番地で受け取る仮引数の後）
                for x in self.arg_blk_tail(sym, &pre.arg_blocks) {
                    ps.push_str(&format!(", {x}"));
                }
                (format!("@{sym}_pre"), ps)
            }
            None => (format!("@{sym}_impl"), params.to_string()),
        };
        // 呼ぶ側の置き場へ書かせる呼び出し（3-13 の ⅲ・`str_returns.rs`）: `@{sym}_str` に `_pre` の引数（番地を渡さない呼び出しは空の番地）と
        // 置き場を渡す。戻り値は書いた印かハンドル（誤り）で、呼ぶ側が見る
        if self.str_call_slot.as_ref().is_some_and(|(s, _)| s == sym) && ret == Ty::Handle {
            let (_, slot) = self.str_call_slot.take().expect("checked");
            let mut ps = params.clone();
            if callee.ends_with("_impl") {
                for c in self.addr_params.get(sym).cloned().unwrap_or_default() {
                    if c.is_some() {
                        ps.push_str(", ptr null");
                    }
                }
                for x in self.arg_blk_tail(sym, &[]) {
                    ps.push_str(&format!(", {x}"));
                }
            }
            if ps.is_empty() {
                ps = format!("ptr {slot}");
            } else {
                ps.push_str(&format!(", ptr {slot}"));
            }
            let r = self.fresh_reg();
            self.ec(&format!("{r} = call i64 @{sym}_str({ps})"));
            self.rewind_after_call(save, None);
            self.check_exc_after_call(sym, (&r, Ty::Handle));
            return (r, Ty::Int);
        }
        // 印を付けたメソッドの呼び出し（3-10 の ⅻ）: `@{sym}_own` を `_pre` / `_impl` と同じ引数で呼ぶ
        if self.own_call.as_deref() == Some(sym) && !matches!(ret, Ty::Float | Ty::Int) {
            self.own_call = None;
            if let Some(class) = self.owned_ret_fns.get(sym).cloned() {
                return self.call_own_with(sym, &callee, &params, save, &class);
            }
        }
        match ret {
            Ty::Float | Ty::Int => {
                let r = self.fresh_reg();
                let t = if ret == Ty::Float { "double" } else { "i64" };
                self.ec(&format!("{r} = call {t} {callee}({params})"));
                // 生値なので残すハンドルは無い（TL_NONE を渡して巻き戻すだけ）
                self.rewind_after_call(save, None);
                // 呼ばれた側が例外を積んだらすぐ戻る（巻き戻しの後・known_bugs.md #28）
                self.check_exc_after_call(sym, (&r, ret));
                (r, ret)
            }
            _ => {
                let raw = self.fresh_reg();
                self.ec(&format!("{raw} = call i64 {callee}({params})"));
                let h = self.rewind_after_call(save, Some(&raw));
                self.check_exc_after_call(sym, (&raw, Ty::Handle));
                // 呼ばれた側が作りたての値を返したなら、結果の欄を指すのはこのハンドルだけ（2-6）
                if self.fresh_fns.contains(sym) {
                    self.fresh_regs.insert(h.clone());
                }
                (h, Ty::Handle)
            }
        }
    }

    /// [`Self::call_impl`] の、戻り値を持っている番地で返すメソッドの版（3-10 の ⅻ）。`callee` / `params` は `_pre` か `_impl` を呼ぶ形で、
    /// `_own` は `_pre` があればそれと同じ仮引数、無ければ `_impl` と同じ（`_impl` を呼ぶ形で `_pre` の番地の仮引数があれば空を足す）。
    /// 結果は [`Self::call_own`] と同じく生成の形（`owned_built`）。
    fn call_own_with(&mut self, sym: &str, callee: &str, params: &str, save: Option<CallSave>, class: &str) -> (String, Ty) {
        let mut ps = params.to_string();
        if callee.ends_with("_impl") {
            let extras = self.addr_params.get(sym).map_or(0, |v| v.iter().filter(|c| c.is_some()).count())
                + usize::from(self.self_block_fns.contains(sym))
                // 子の番地の仮引数は `mut self` のメソッドだけ（`function.rs`）
                + if self.fn_sigs.get(sym).and_then(|s| s.param_mutabilities.first().copied()) == Some(true) {
                    self.pre_lists.get(sym).map_or(0, Vec::len)
                } else {
                    0
                }
                // 塊も受け取る仮引数（3-24 の ⅲ）
                + self.arg_blk_tail(sym, &[]).len();
            for _ in 0..extras {
                ps.push_str(", ptr null");
            }
        }
        let pair = self.fresh_reg();
        self.ec(&format!("{pair} = call {{ ptr, i64 }} @{sym}_own({ps})"));
        let blk = self.fresh_reg();
        self.ec(&format!("{blk} = extractvalue {{ ptr, i64 }} {pair}, 0"));
        let raw = self.fresh_reg();
        self.ec(&format!("{raw} = extractvalue {{ ptr, i64 }} {pair}, 1"));
        let h = self.rewind_after_call(save, Some(&raw));
        // 例外なら番地は null（呼ばれた側が放した）
        self.check_exc_after_call(sym, (&raw, Ty::Handle));
        let al = self.new_temp_owned_slot(super::super::owned::ObjTy::Instance(class.to_string()));
        self.ec(&format!("store ptr {blk}, ptr {al}"));
        self.built_blocks.insert(h.clone(), (blk.clone(), class.to_string()));
        self.owned_built.insert(h.clone(), (blk, al));
        (h, Ty::Handle)
    }

    /// 積む関数 `sym` の直接呼び出しの後の巻き戻しを、囲んでいるループに任せてよいか（object_memory_plan.md 3-1 の ⅴ の ③）。
    /// いちばん内側のループが周ごとに巻き戻す（`loop_stack` の 3 つ目）なら、呼ばれた側が積んだ値は、その周の終わり
    /// （`CB_COMPACT_MANY`）か次の周の頭（`CB_ITER_NEXT_AT` の保存点）で捨てられる。周を越えて残す値は、今までどおり
    /// ハンドルを書いたローカル変数（`handle_store_log`）だけで、呼び出しの結果もそこへ書けば残る。
    /// ⚠ `break` / `return` / `block_return` は戻り口を通らないので、最後の周に積んだ値はループの外（関数の終わり・外側の
    ///   ループの戻り口）まで残る。周ごとに増えはしない。
    /// ⚠ 生値（`int` / `float`）を返す呼び出しは任せない: 今までの巻き戻し（残す値 0）は積む箇所に数えないので、任せると
    ///   この関数が積む関数（`pushing_fns`）に変わり、呼ぶ側の巻き戻しが増える。
    /// ⚠ typed 変種・番地で呼ぶ変種はコールバックを使えないので、ここでは変えない（`call_cb` が作れなかった印を付ける）。
    ///
    /// 例: `for b in w.bodies: total += len(b.label())`（速度の調査のベンチの k4）の `label` の呼び出しは `CB_ARENA_SAVE` / `CB_ARENA_COMPACT` を出さない。
    pub(in crate::partial_compiler::llvm_codegen) fn loop_rewinds_calls(&self, sym: &str) -> bool {
        self.pushing_fns.contains(sym) && self.loop_rewinds_here()
    }

    /// `let` 仮引数へ渡す値の写し（`copy_for_let`）の後の巻き戻しを、呼ぶ関数によらず囲んでいるループに任せてよいか
    /// （object_memory_plan.md 3-14 の ⅷ）。この関数が既に積む関数（`pushing_fns`）なら、任せて積む箇所が増えても呼ぶ側の巻き戻しは
    /// 変わらない。呼び出しの前後の保存点と巻き戻し（2 回）が、写した周の戻り口の `CB_COMPACT_MANY`（1 回）になる。
    /// ⚠ 自分で巻き戻す本体（`pushing_fns` に無い）は任せない: 積む箇所が増えると、呼ばれるたびに保存点と巻き戻しを払う。
    /// ⚠ 積む関数を呼ぶ、数を返す呼び出しは任せない（`copy_for_let`）: 任せると呼ばれた側が積んだ値（Python の物など）も周の終わりまで
    ///   残り、呼んだ直後に捨てる VM と寿命が変わる（`gate/ffi/self_rewind.ar` の「compiled callers see nothing left behind」が見る）。
    ///
    /// 例: `while i < n: acc += b.count_after(b)`（`let self` へ `mut` の値を渡す・`gate/ffi/native_let_copy_loop.ar` が読むモジュール）
    pub(in crate::partial_compiler::llvm_codegen) fn loop_takes_copies(&self) -> bool {
        self.pushing_fns.contains(&self.cur_fn) && self.loop_rewinds_here()
    }

    /// いちばん内側のループが周ごとに巻き戻し、ここでコールバックを使える（typed・番地で呼ぶ変種・届かない位置でない）か。
    fn loop_rewinds_here(&self) -> bool {
        !self.typed_mode
            && !self.blk_mode
            && !self.terminated
            && self.loop_stack.last().is_some_and(|(_, _, rewinds)| *rewinds)
    }

    /// モジュール内の関数を `_impl` で直接呼ぶ（内部 ABI・4-1）。結果はその型のまま返す。
    /// `let` 仮引数は、渡す値が `mut` のときだけ `copy_value`（`__copy__` があればそれ）で複製する（D-8・6-2・
    /// メソッドの 1-5 と同じ `abi_operand`）。⚠ 以前は `let` 仮引数を引数が `let` でも毎回 `deep_copy_value` で
    /// 複製しており、余計に遅いうえ、`__copy__` を持つクラスで VM（`copy_value`）と違う写しを作っていた。
    pub(super) fn emit_module_fn_call(&mut self, name: &str, args: &[CallArg], arg_exprs: &[(String, Ty)]) -> (String, Ty) {
        self.emit_module_fn_call_with(name, args, arg_exprs, &[], None)
    }

    /// [`Self::emit_module_fn_call`] の、番地で受け取る仮引数（3-10 の ⅲ）へ番地を渡す版。`blocks[i]` が `Some` の引数は、その番地を
    /// `_pre` の `ptr %_bpa{i}` へ渡し、ハンドル（`0` でありうる）は写さずに渡す（`owned_locals.rs` の先頭）。
    /// `own` が `Some(クラス)` なら、戻り値を持っている番地で返す変種 `@{name}_own` を呼ぶ（3-10 の ⅳ・[`Self::call_own`]）。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_module_fn_call_with(
        &mut self,
        name: &str,
        args: &[CallArg],
        arg_exprs: &[(String, Ty)],
        blocks: &[Option<String>],
        own: Option<&str>,
    ) -> (String, Ty) {
        let sig = &self.fn_sigs[name];
        let (muts, tys, ret) = (sig.param_mutabilities.clone(), sig.param_tys.clone(), sig.ret);
        let outer = self.take_call_save();
        let ops: Vec<String> = arg_exprs.iter().zip(args).enumerate()
            .map(|(i, ((v, vt), a))| {
                if blocks.get(i).is_some_and(Option::is_some) {
                    return format!("i64 {v}");
                }
                let pty = tys.get(i).copied().unwrap_or(Ty::Handle);
                let others: Vec<&Expr> =
                    args.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, x)| x.expr()).collect();
                let disjoint = self.disjoint_from_all(a.expr(), &others);
                self.abi_operand(v, *vt, pty, a.expr(), muts.get(i).copied().unwrap_or(true), false, name, disjoint)
            })
            .collect();
        let save = self.finish_call_save(outer);
        // 塊も受け取る仮引数（3-24 の ⅲ）へ渡す塊（自由関数は引数の位置が仮引数の位置）
        let arg_blocks = self.arg_blk_operands(name, 0, arg_exprs, &ops);
        if let Some(class) = own {
            return self.call_own(name, &ops.join(", "), save, blocks, &arg_blocks, class);
        }
        let pre = (blocks.iter().any(Option::is_some) || arg_blocks.iter().any(Option::is_some)).then(|| PreArgs {
            self_block: None,
            children: Vec::new(),
            children_from_self: false,
            param_blocks: blocks.to_vec(),
            arg_blocks,
        });
        self.call_impl(name, &ops.join(", "), ret, save, pre)
    }
}

/// 番地を受け取る変種（`@{sym}_pre`）の追加の引数（[`GenCtx::call_impl`]）。並びは呼ばれる側の `_pre` の仮引数と同じ:
/// 受け手の塊（[`GenCtx::self_block_fns`] のメソッドだけ・object_memory_plan.md 3-1 の ⅱ）、`self` の入れ子の受け手（7-19）。
pub(in crate::partial_compiler::llvm_codegen) struct PreArgs {
    /// 受け手の塊（`ptr` の値・空なら `null`）。呼ばれる側が受け手の塊を受け取らないなら `None`
    pub self_block: Option<String>,
    /// 呼ばれる側の `pre_lists` の並び（属性, 子のクラス）
    pub children: Vec<(String, String)>,
    /// 受け手がこの関数の `self` の今の値そのものなら真（子の塊をこの関数の置き場から渡す）。偽なら全部空
    pub children_from_self: bool,
    /// 番地で受け取る仮引数（`GenCtx::addr_params`・3-10 の ⅲ）へ渡す番地（仮引数の位置ごと。自由関数は引数の位置。無ければ空を渡す）
    pub param_blocks: Vec<Option<String>>,
    /// 塊も受け取る仮引数（`GenCtx::arg_blk_params`・3-24 の ⅲ）へ渡す塊（仮引数の位置ごと。無ければ空を渡す・[`GenCtx::arg_blk_operands`]）
    pub arg_blocks: Vec<Option<String>>,
}

impl<'a> GenCtx<'a> {
    /// 塊も受け取る仮引数（[`GenCtx::arg_blk_params`]・object_memory_plan.md 3-24 の ⅲ）へ渡す `_pre` の追加の引数（`ptr ..`・仮引数の
    /// 位置の順・番地で受け取る仮引数の後に並べる）。`blocks` は仮引数の位置ごとの塊（無い位置は空を渡す）。
    ///
    /// 例: `grow(let self, mut other: Box)` で `other` が受け取るなら、`blocks` が `[None, Some("%_r9")]` のとき `["ptr %_r9"]`
    pub(in crate::partial_compiler::llvm_codegen) fn arg_blk_tail(&self, sym: &str, blocks: &[Option<String>]) -> Vec<String> {
        let Some(classes) = self.arg_blk_params.get(sym) else { return Vec::new() };
        classes
            .iter()
            .enumerate()
            .filter(|(_, c)| c.is_some())
            .map(|(i, _)| format!("ptr {}", blocks.get(i).cloned().flatten().unwrap_or_else(|| "null".to_string())))
            .collect()
    }

    /// 呼ばれる側 `sym` の塊も受け取る仮引数（3-24 の ⅲ）へ渡す塊を、仮引数の位置ごとに作る。`first` は `vals[0]` の仮引数の位置
    /// （自由関数は 0・メソッドは受け手の次の 1）。`vals[k]` は評価した引数、`ops[k]` はその被演算子（`let` 仮引数へ写したなら写し）。
    /// 引数がローカル変数を読んだばかりの値（[`GenCtx::fresh_var_of`]）なら、その変数の覚えた塊（無ければここで取って覚える・
    /// [`GenCtx::emit_block_ptr`]: 表で確かめた、そのハンドルの塊）を渡す。被演算子が写しうる値なら、実行時に同じハンドルだった（写さなかった）
    /// ときだけ渡す（写しは新しい欄に積むので、ハンドルが同じなら同じインスタンス）。ほかの引数と typed・番地で呼ぶ変種の中では渡さない（空）。
    ///
    /// 例: ループの中の `b.grow(b)` は、受け手の塊と同じ `b` の置き場の塊を `other` へ渡す（呼ばれた側は `CB_INST_BLOCK` を呼ばない）
    pub(in crate::partial_compiler::llvm_codegen) fn arg_blk_operands(
        &mut self,
        sym: &str,
        first: usize,
        vals: &[(String, Ty)],
        ops: &[String],
    ) -> Vec<Option<String>> {
        let Some(classes) = self.arg_blk_params.get(sym).cloned() else { return Vec::new() };
        if self.typed_mode || self.blk_mode || self.terminated {
            return Vec::new();
        }
        let mut out = vec![None; classes.len()];
        for (pos, c) in classes.iter().enumerate() {
            let Some(class) = c else { continue };
            let Some(k) = pos.checked_sub(first) else { continue };
            let (Some((v, vt)), Some(op)) = (vals.get(k), ops.get(k)) else { continue };
            if *vt != Ty::Handle || self.fresh_var_of(v).is_none() {
                continue;
            }
            let Some(op_h) = op.strip_prefix("i64 ").map(str::to_string) else { continue };
            let Some(b) = self.emit_block_ptr(class, v) else { continue };
            out[pos] = Some(if op_h == *v {
                b
            } else {
                let same = self.fresh_reg();
                self.ec(&format!("{same} = icmp eq i64 {op_h}, {v}"));
                let p = self.fresh_reg();
                self.ec(&format!("{p} = select i1 {same}, ptr {b}, ptr null"));
                p
            });
        }
        out
    }
}

impl<'a> GenCtx<'a> {

    /// `func` が、今の関数から持ち上げた入れ子の `fn` の呼び名なら、そのシンボルと捕まえた名前（2-24・`lift.rs`）。
    pub(in crate::partial_compiler::llvm_codegen) fn lifted_call(&self, func: &Expr) -> Option<(String, Vec<String>)> {
        let name = ident_name(func)?;
        if self.locals.contains_key(name) {
            return None;
        }
        self.lifted_calls.get(&self.lift_fn)?.get(name).cloned()
    }

    /// 自由関数の直接呼び出し `f(..)`（`func` は `f` の式）が、trait / protocol の仮引数を具体化した変種を呼ぶなら、そのシンボル
    /// （object_memory_plan.md 3-4 の ⅰ・`spec.rs`）。具体化した変種の本体の中では、先に変種のシンボルで引き（具体化した仮引数をそのまま
    /// 渡す呼び出し・3-4 の ⅳ）、無ければ元の関数のシンボルで引く（本体は同じ・引数の静的な型も同じ）。
    ///
    /// 例: `loop(sq, 3)`（`sq: Square`・`loop` の仮引数が `let s: Shape`）は `Some("loop$as.Square")`
    pub(in crate::partial_compiler::llvm_codegen) fn spec_callee(&self, func: &Expr) -> Option<String> {
        self.spec_callee_at(func as *const Expr as usize)
    }

    /// [`Self::spec_callee`] の、`func` の式の番地で引く版（走査が覚えた呼び出し・3-4 の ⅱ）。
    pub(in crate::partial_compiler::llvm_codegen) fn spec_callee_at(&self, func_addr: usize) -> Option<String> {
        let own = self.spec_calls.get(&(self.lift_fn.clone(), func_addr));
        let base = || self.spec_calls.get(&(spec::base_symbol(&self.lift_fn).to_string(), func_addr));
        own.or_else(base).filter(|s| self.module_fns.contains(s.as_str())).cloned()
    }

    /// 受け手のクラスが `class` のメソッドの呼び出し `x.method(args)` で呼ぶシンボル: 仮引数を具体化したメソッドの変種があればそれ
    /// （object_memory_plan.md 3-4 の ⅳ の ③・表は引数の並びの番地で引く）、無ければ `C__method`。変種は受け手のクラスが表を作ったときと
    /// 同じときだけ使う。
    ///
    /// 例: `b.hit(sq)`（`b: Ball`・`hit(let self, let s: Shape)`・`sq: Square`）は `"Ball__hit$as.Square"`
    pub(in crate::partial_compiler::llvm_codegen) fn method_callee(&self, class: &str, method: &str, args: &[CallArg]) -> String {
        let sym = super::super::method_symbol(class, method);
        if args.is_empty() {
            return sym;
        }
        match self.spec_callee_at(args.as_ptr() as usize) {
            Some(s) if spec::base_symbol(&s) == sym => s,
            _ => sym,
        }
    }

    /// `name` が**このモジュールでコンパイルされた関数**か（＝`@{name}_impl` を直接呼べるか）。
    ///
    /// ⚠ `locals` を必ず除く。同名のローカル変数があるとそちらが優先されるので、
    /// 直接呼び出しに落とすと**別のものを呼ぶ**。
    /// ⚠ #64 以前はこの 2 条件が `gen_call_expr` と `gen_call` に**計 4 箇所**書かれていた。
    fn is_module_fn(&self, name: &str) -> bool {
        self.module_fns.contains(name) && !self.locals.contains_key(name)
    }

    /// `sym` をモジュール内の直接呼び出し（`_impl` / `_fast`）で呼べるか（1-13・§0.3 ⑰）: モジュールの関数で、
    /// 書かれた引数の数が仮引数の数（メソッドは受け手を含む・`with_self`）とちょうど同じこと。
    /// 既定値を省いた呼び出しは直接呼ばず、名前による呼び出しへ回す（宣言どおりの束縛が既定値を埋める・1-11）。
    /// ⚠ 以前は書かれた数のまま `_impl` を呼び、足りない引数がごみになっていた（`fdef(10)` が 7 でなく 10）。
    pub(in crate::partial_compiler::llvm_codegen) fn direct_callee(&self, sym: &str, n_args: usize, with_self: bool) -> bool {
        self.is_module_fn(sym)
            && self.fn_sigs.get(sym).is_some_and(|s| s.param_tys.len() == n_args + usize::from(with_self))
    }

    /// モジュール内のメソッドを `_impl` で直接呼ぶ前に、呼ばれるメソッドのクラスの文脈へ入る（1-9）。
    /// 呼ぶ側（今コンパイル中の関数のクラス・自由関数なら無し）と同じクラスなら何もしない（`self.m()` の大半）。
    /// 違えば `CB_ENTER_METHOD_CTX` で `current_class` を受け手のクラスにし、その印を返す。
    /// ⚠ `_fast` 変種はコールバックを呼ばない（アクセスの検査が無い）ので包まない。
    /// ⚠ private / protected のメンバーを持つクラスが 1 つも無い間（`value::RESTRICTED_MEMBERS` が立っていない）は、文脈を読む者が
    ///   いないので切り替えない。その印を番地から読んで、立っていなければコールバックを呼ばずに印 `-1`（`CTX_UNCHANGED`・切り替えて
    ///   いない）にする（speed_plan.md 5-2。以前は毎回呼び、すぐ戻るだけの呼び出しがコンパイル済みの k1 の 5% だった）。印が呼び出しの
    ///   途中で立つことは無い（立てるクラスの定義が、コンパイル済みコードの呼び出しの中なら誤りになる・`exec_class_def`）。
    pub(super) fn enter_callee_ctx(&mut self, callee_class: &str, receiver_h: &str) -> Option<String> {
        if self.current_class.as_deref() == Some(callee_class) {
            return None;
        }
        let slot = format!("%_ctx{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca i64, align 8"));
        self.ec(&format!("store i64 -1, ptr {slot}"));
        let flag = self.load_cb_data("i8", CB_RESTRICTED_MEMBERS);
        let on = self.fresh_reg();
        self.ec(&format!("{on} = icmp ne i8 {flag}, 0"));
        let (enter, join) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&on, &enter, &join);
        self.start_block(&enter);
        let entered = self.call_cb(CB_ENTER_METHOD_CTX, &[format!("i64 {receiver_h}")]);
        self.ec(&format!("store i64 {entered}, ptr {slot}"));
        self.br(&join);
        self.start_block(&join);
        let token = self.fresh_reg();
        self.ec(&format!("{token} = load i64, ptr {slot}"));
        self.ctx_tokens.push(token.clone());
        Some(token)
    }

    /// [`Self::enter_callee_ctx`] の後始末（呼び出しの直後・エラーがあっても必ず通る）。切り替えていなければ（印 `-1`）呼ばない。
    pub(super) fn leave_callee_ctx(&mut self, token: Option<String>) {
        if let Some(t) = token {
            self.ctx_tokens.pop();
            let changed = self.fresh_reg();
            self.ec(&format!("{changed} = icmp ne i64 {t}, -1"));
            let (leave, done) = (self.fresh_blk(), self.fresh_blk());
            self.br_cond(&changed, &leave, &done);
            self.start_block(&leave);
            self.call_cb(CB_LEAVE_METHOD_CTX, &[format!("i64 {t}")]);
            self.br(&done);
            self.start_block(&done);
        }
    }
}
