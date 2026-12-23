// llvm_codegen/function.rs — 関数単位の LLVM IR 出力: emit_fn / emit_fn_fast / emit_fn_typed / emit_gen_fn。

use crate::ast::{Param, Stmt};
use super::*;
use super::status_ret::{st_ty, status_call_lines, wrap_status_rets};

impl<'a> GenCtx<'a> {
    pub(super) fn emit_fn(&mut self, name: &str, params: &[Param], ret_ann: Option<&str>, body: &[Stmt]) {
        let ret_ty = ann_ty(ret_ann);

        // Reset per-function state
        self.alloca_buf.clear();
        self.code_buf.clear();
        self.view_iters.clear();
        self.begin_module_globals(params, body);
        self.reg = 0;
        self.blk = 0;
        self.terminated = false;
        self.locals.clear();
        // 持ち上げた入れ子の `fn` の呼び出しを引く鍵（2-24・`lifted_call`）
        self.lift_fn = name.to_string();
        // セルか関数の値を持つ関数（5-5・`cells.rs`）: 値をポインタで持つ形は、入れ子の関数の中の使い方を見ずに決めるので使わない
        self.begin_cells(name);
        let framed = self.is_framed(name);
        // リゾルバが AST に書いた slot 割り当てを収穫する（#11 R2-a′）。
        // codegen は採番せず、この表を権威として `Resolution::Local` 読みを slot 索引で解決する。
        self.name_to_slot = harvest_local_slots(body);
        self.binding_mut = crate::vm::compiler::binding_mutability(params, body);
        let max_slot = self.name_to_slot.values().copied().max().map_or(0, |m| m as usize + 1);
        self.locals_by_slot = vec![None; max_slot];
        self.loop_stack.clear();
        self.loop_dirty.clear();
        self.try_stack.clear();
        self.loop_try_depth.clear();
        self.loop_owned_depth.clear();
        self.owned_scopes.clear();
        self.err_exits.clear();
        self.cur_blk = "entry".to_string();
        self.iter_scopes.clear();
        self.fresh_regs.clear();
        self.built_regs.clear();
        self.built_blocks.clear();
        self.owned_built.clear();
        self.str_built.clear();
        self.owned_build_for.clear();
        self.set_addr_local_cands(params, if framed { &[] } else { body });
        self.addr_locals.clear();
        self.addr_lists.clear();
        self.str_slots.clear();
        self.dict_addrs.clear();
        self.dict_addr_cands.clear();
        self.char_views.clear();
        self.read_checked_blocks.clear();
        self.addr_param_blocks.clear();
        self.mut_param_blocks.clear();
        self.end_self_zero();
        self.hoisted_texts.clear();
        self.plain_seqs.clear();
        self.known_num.clear();
        self.sound_locals.clear();
        self.handle_store_log.clear();
        self.declared_log.clear();
        self.ip_vars.clear();
        self.ap_vars.clear();
        self.fp_vars.clear();
        self.block_stack.clear();
        self.preread_fields.clear();
        self.let_fn_params.clear();
        self.fn_typed_ptr_cache.clear();
        self.in_init = name.ends_with("____init__");
        // `$len` の変種（len_variant.rs）: `return e` は `len(e)` を返す
        self.len_ret = len_variant::is_len_variant(name);
        self.ret_counts = (0, 0);
        self.current_fn_ret = ret_ty;
        // 戻り値を持っているポインタで返すなら、本体は `@{name}_own`（3-10 の ⅳ・`owned_returns.rs`）。入口の確かめの戻りから効かせる
        self.own_ret = self.owned_ret_fns.get(name).cloned();
        // `str` を呼ぶ側の領域へ書くなら、本体は `@{name}_str`（3-13 の ⅲ・`str_returns.rs`）
        self.str_ret = self.str_ret_fns.contains(name);
        // 数の `tuple` を呼ぶ側の領域へ書くなら、本体は `@{name}_tup`（3-27 の ⅹ・`tup_returns.rs`）
        self.tup_ret = self.tup_ret_fns.get(name).cloned();
        // この関数の `_impl` がアリーナへ積むかを数え始める（入口の先読みを含む・9-2）
        let pushes_at_start = self.push_sites;
        // 結果がアリーナのスロットにならない関数は、本体が自分で巻き戻す（3-14 の ⅱ・`self_rewind.rs`）
        self.begin_self_rewind(ret_ann);
        // エラーで戻りうるか（known_bugs.md #28）も数え始める
        let fails_at_start = self.fail_sites;
        let overflows_at_start = self.overflow_sites;
        self.cur_fn = name.to_string();

        // Populate param_classes for type-specialised field reads.
        self.param_classes.clear();
        self.flat_list_params.clear();
        self.set_param_types(params);

        // Populate flat_list_params for `let fixed_list[ClassName]` parameters.
        // Uses recursive collect_flat_leaves to support nested SWD classes.
        self.flat_list_params.clear();
        for p in params {
            if p.mutable { continue; } // only `let` params
            let Some(ann) = &p.type_ann else { continue };
            if !ann.starts_with("fixed_list[") || !ann.ends_with(']') { continue; }
            let class_name = &ann[11..ann.len() - 1]; // strip "fixed_list[" and "]"
            let leaves = collect_flat_leaves(self.all_class_fields, class_name, "", 0);
            if leaves.is_empty() { continue; }
            let stride = leaves.len() * 8;
            self.flat_list_params.insert(p.name.clone(), FlatListInfo { leaves, stride });
        }

        // 内部 ABI（4-1）: `int` / `float` 注釈の仮引数は生値で受ける（ボックスを開けるのは `_tl` の境界だけ）。
        // ⚠ 以前は全部ハンドルで受けて入口で `CB_TO_INT` / `CB_TO_FLOAT` を呼び、呼ぶ側もボックス化していた。
        let ptys = self.fn_sigs[name].param_tys.clone();
        let param_sigs: Vec<String> = params.iter().enumerate()
            .map(|(i, _)| format!("{} %_h{i}", llvm_ty(ptys[i])))
            .collect();
        for (i, p) in params.iter().enumerate() {
            // 外の関数から受け取るセル（`cells.rs`）
            if self.bind_cell_param(i, p) {
                continue;
            }
            let pt  = ptys[i];
            let st  = store_ty(pt);
            let ptr = self.alloca_var(&p.name, st);
            self.store_val(pt, &format!("%_h{i}"), &ptr.clone());
        }
        // ポインタを受け取る変種（copy_alloc_speed_plan.md 7-19）: `mut self` のメソッドで、前の反復で `self.属性` のポインタを覚えたなら、
        // 本体は `@{name}_pre(.., ptr ..)` として出し、その領域を仮引数のポインタで始める（領域は本体を出すまで決まらないので、
        // ここにフラグを置いて後で差し替える。仮引数を変数へ書いた後なので、`finish_block_cache` が足す「空にする」の後になる）
        let is_mut_method = self.current_class.is_some() && params.first().is_some_and(|p| p.name == "self" && p.mutable);
        let pre = if is_mut_method { self.pre_lists.get(name).cloned().filter(|l| !l.is_empty()) } else { None };
        // レシーバのブロックを受け取るメソッド（object_memory_plan.md 3-1 の ⅱ）: `_pre` の追加の仮引数の先頭が `ptr %_bps`（呼ぶ側が
        // 確かめた `self` のブロック・無ければ空）。本体は `self` のブロックの領域をそれで始め、入口の先読みも取り直さない
        let self_blk = self.self_block_fns.contains(name);
        // `self` のハンドルが 0 でありうる本体（3-24 の ⅹⅵ・`self_zero.rs`）
        self.begin_self_zero(name, self_blk);
        // ポインタで受け取る `let` 仮引数（3-10 の ⅲ）: `_pre` の追加の仮引数の最後に `ptr %_bpa{i}`
        let addr_ps: Vec<Option<String>> = self.addr_params.get(name).cloned().unwrap_or_default();
        let has_addr_ps = addr_ps.iter().any(Option::is_some);
        // ブロックも受け取る仮引数（object_memory_plan.md 3-24 の ⅲ）: `_pre` の追加の仮引数の最後（`%_bpa{i}` の後）に `ptr %_bpb{i}`
        let arg_blk: Vec<Option<String>> = self.arg_blk_params.get(name).cloned().unwrap_or_default();
        let has_arg_blk = arg_blk.iter().any(Option::is_some);
        // 入口の先読みが、呼ぶ側のブロックで始めた仮引数（下で領域を始め直さない）
        let mut arg_seeded: HashSet<usize> = HashSet::new();
        if pre.is_some() || self_blk || has_addr_ps || has_arg_blk {
            self.ec(PRE_BLOCKS_MARK);
        }

        // ── Approach-1 pre-reads: for class-instance params that are never written
        // in the body, read all typed fields once at function entry via a single
        // callback per field.  gen_expr then converts Expr::Attr accesses on these
        // params into plain loads (zero callbacks in the hot path).
        let mut has_preread = false;
        // 呼ぶ側がポインタで渡しうる仮引数の、入口で得たブロック（3-10 の ⅵ で入れ子の読みに使う）
        let mut passed_blocks: HashMap<usize, String> = HashMap::new();
        for (i, p) in params.iter().enumerate() {
            // self param in methods has type_ann = None; use current_class instead.
            let class_name = match &p.type_ann {
                Some(ann) if self.class_fields_ord.contains_key(ann.as_str()) => ann.clone(),
                None if p.name == "self" => match self.current_class.as_deref() {
                    Some(cls) if self.class_fields_ord.contains_key(cls) => cls.to_string(),
                    _ => continue,
                },
                _ => continue,
            };
            // Only pre-read `let` receivers that the body never writes (`param_prereadable`).
            if !param_prereadable(p, body) { continue; }
            let fields = match self.class_fields_ord.get(&class_name) {
                Some(f) => f.clone(),
                None => continue,
            };
            // ⚠ `_fast` 変種を出すかは「型付きのフィールドを持つ先読み可能なレシーバがあるか」で決める（呼ぶ側の
            //   `fast_fns` と同じ条件）。下で読むフィールドを絞っても変えない（変えると呼ぶ側が無い `@X_fast` を呼ぶ）。
            if fields.iter().any(|(_, t)| matches!(t, Ty::Float | Ty::Int)) {
                has_preread = true;
            }
            // 4-4: 本体が `p.f` の読みでしか `p` を使わないなら、参照するフィールドだけを読む。
            let uses = param_field_uses(body, &p.name);
            let wanted: Vec<&(String, Ty)> = fields
                .iter()
                .filter(|(n, t)| matches!(t, Ty::Float | Ty::Int) && !uses.as_ref().is_some_and(|u| !u.contains(n)))
                .collect();
            // 8-9: レシーバが raw レイアウトのクラスなら、ポインタを 1 回だけ取ってフィールドは生成コードが読む
            // （以前はフィールド 1 つにつきコールバック 1 回。`dot(let self, let o)` は 6 回）。ポインタが空・未初期化・
            // 幅の合わないフィールドは今までのコールバック（`emit_direct_read` の外れの経路・`emit_attr_read`）。
            let handle = format!("%_h{i}");
            let passed = addr_ps.get(i).is_some_and(Option::is_some);
            let block = if wanted.is_empty() {
                None
            } else if self_blk && p.name == "self" {
                self.emit_passed_self_block(&class_name, &handle)
            } else if passed {
                self.emit_passed_param_block(&class_name, &handle, &format!("%_bpa{i}"))
            } else if arg_blk.get(i).is_some_and(|c| c.as_deref() == Some(class_name.as_str())) {
                // 呼ぶ側が渡したブロック（3-24 の ⅲ）。空なら今までどおり取る
                arg_seeded.insert(i);
                self.emit_passed_block(&class_name, &handle, &format!("%_bpb{i}"))
            } else {
                self.emit_inst_block_once(&class_name, &handle)
            };
            // 本体が同じ仮引数のポインタをまた取らないように、変数ごとの領域に入れておく（object_memory_plan.md 3-1 の ⅰ）
            if let Some(b) = &block {
                self.seed_block_cache(&format!("%_al_{}", p.name), &class_name, b);
                if passed {
                    passed_blocks.insert(i, b.clone());
                }
            }
            for (field_name, field_ty) in wanted {
                // 呼ぶ側がポインタで渡した仮引数は、ハンドルが 0 でありうる（外れたときの経路はポインタをハンドルにする・`BlockSrc::Owned`）
                let direct = block.as_deref().and_then(|p| {
                    let src = if passed { BlockSrc::Owned { p, h: &handle } } else { BlockSrc::Block { p, h: &handle } };
                    self.emit_direct_read(&class_name, src, field_name, *field_ty)
                });
                let r = match direct {
                    Some((r, _)) => r,
                    None => self.emit_attr_read(&handle, field_name, Some(*field_ty)).0,
                };
                let al = format!("%_prf_{}_{}", p.name, field_name);
                let tstr = llvm_ty(*field_ty);
                self.alloca_buf.push_str(&format!("  {al} = alloca {tstr}, align 8\n"));
                self.ec(&format!("store {tstr} {r}, ptr {al}"));
                self.preread_fields.insert(format!("{}.{field_name}", p.name), (al, *field_ty));
            }
        }

        // ポインタで受け取る仮引数で本体が `p.c.f` を読むもの（3-10 の ⅵ）: 入口でブロックを取り（先読みで取ってあればそれ）、入れ子の読みと
        // ほかの形の読み（安全網）に使う
        // `mut` の仮引数（3-10 の ⅶ）は全部: 読み書きのたびにブロックを使う
        for (i, p) in params.iter().enumerate() {
            let Some(class) = addr_ps.get(i).cloned().flatten() else { continue };
            // 数の `list` の仮引数（3-11 の ⅲ）は `bind_addr_list_params`、`str` の仮引数（3-13 の ⅱ）は `bind_str_params` が受け取る
            if class.starts_with("list[") || class == "str" {
                continue;
            }
            if !p.mutable && !Self::param_has_child_uses(&p.name, body) {
                continue;
            }
            let handle = format!("%_h{i}");
            let block = match passed_blocks.get(&i) {
                Some(b) => Some(b.clone()),
                None => self.emit_passed_param_block(&class, &handle, &format!("%_bpa{i}")),
            };
            if let Some(b) = block {
                if p.mutable {
                    // 変数のブロックの領域をブロックで始める
                    self.seed_block_cache(&format!("%_al_{}", p.name), &class, &b);
                    self.mut_param_blocks.insert(p.name.clone());
                }
                self.addr_param_blocks.insert(p.name.clone(), (b, handle, class.clone()));
            }
        }

        // 関数型の `let` の仮引数: 値は呼び出しの間変わらないので、typed の入口のポインタを初めの呼び出しで覚えられる（`gen_fn_value_call`）
        for p in params {
            let is_fn = p.type_ann.as_deref().is_some_and(|ann| ann.starts_with("function[") || ann.starts_with("function{"));
            if is_fn && !p.mutable {
                self.let_fn_params.insert(p.name.clone());
            }
        }

        if !framed {
            // ポインタで受け取る数の `list` の仮引数（object_memory_plan.md 3-11 の ⅱ・`owned_lists.rs`）
            self.bind_addr_list_params(params, body);
            // ポインタで受け取る `str` の仮引数（3-13 の ⅱ・`str_locals.rs`）
            self.bind_str_params(params, body);
            // ブロックのポインタを持つ `dict` の仮引数と候補（3-3 の ⅳ・`dict_inline.rs`）
            self.bind_dict_addrs(params, body);
            // 要素ごとの変数で持つ数の `tuple` の仮引数（3-27 の ⅵ・`tuple_locals.rs`）
            self.bind_tuple_params(params);
            // 中身をポインタで読む `bytes` の仮引数（3-27 の ⅵ・`bytes_views.rs`）
            self.bind_bytes_params(params);
            // 別のループの中で回る `let list[str]` の仮引数の配列（3-24 の ⅹⅶ・`text_runs.rs`）
            self.begin_hoisted_text_runs(params, body);
        }

        let owned_depth = self.owned_scopes.len();
        self.promote_params(params);
        self.gen_stmts(body);
        self.end_owned_scope(owned_depth);
        self.end_hoisted_text_runs();

        // Fallback return (unreachable after optimiser)
        if ret_ty == Ty::Float {
            if !self.terminated { self.ec("ret double 0.0"); self.terminated = true; }
        } else {
            self.ret_handle("0");
        }
        // 自分で巻き戻す本体は呼ぶ側に積んだ値を残さない（3-14 の ⅱ）。領域を差し込むのと `fn_pushes` に入れるのは
        // `finish_block_cache` の後（下・どの経路でも積む本体は自分で巻き戻すのをやめる）
        let pushes_here = self.push_sites > pushes_at_start;
        if self.fail_sites > fails_at_start {
            self.fn_fails.insert(name.to_string());
        }
        if self.overflow_sites > overflows_at_start {
            self.fn_overflows.insert(name.to_string());
        }
        let (returns, fresh) = self.ret_counts;
        if ret_ty == Ty::Handle && returns > 0 && returns == fresh {
            self.fn_returns_fresh.insert(name.to_string());
        }

        let attr = export_attr();
        // 最上位の文の部分（5-3・5-4）の入口は、DLL の中の並び（`@_ar_tops`）からだけ指す
        let vis  = if module_init::is_toplevel_part(name) { "internal " } else { attr };
        let sig  = param_sigs.join(", ");

        // Float-returning functions use double ABI in _impl; others use i64 handle ABI.
        let impl_ret     = if ret_ty == Ty::Float { "double" } else { "i64" };
        let impl_ret_str = impl_ret;
        // 本体が `self.属性` のポインタを覚えた領域: (属性, 子のクラス, 領域)。次の反復の並び（`pre_found`）と、この反復の
        // 領域の始め方に使う（`finish_block_cache` が `ap_vars` を空にする前に取る）
        let mut self_slots: Vec<(String, String, String)> = Vec::new();
        if is_mut_method {
            self_slots = self
                .ap_vars
                .iter()
                .filter(|((al, _), _)| al == "%_al_self")
                .map(|((_, a), (slot, c))| (a.clone(), c.clone(), slot.clone()))
                .collect();
            self_slots.sort();
            if !self_slots.is_empty() {
                self.pre_found.insert(name.to_string(), self_slots.iter().map(|(a, c, _)| (a.clone(), c.clone())).collect());
            }
        }
        // `self` のブロックの領域（レシーバのブロックを受け取るメソッドなら、仮引数 `%_bps` で始める）
        let self_ip = self
            .ip_vars
            .get("%_al_self")
            .filter(|(_, c)| self.current_class.as_deref() == Some(c.as_str()))
            .map(|(ip, _)| ip.clone());
        // ブロックも受け取る仮引数（3-24 の ⅲ）: 領域を持った仮引数を覚え、受け取ったブロックで領域を始める命令を作る（領域を捨てる前に）
        let arg_seed = self.arg_block_slots(name, params, &addr_ps, &arg_blk, &arg_seeded);
        self.finish_block_cache();
        // 自分で巻き戻す本体は `fn_pushes` に入れない（呼ぶ側は保存点を取らない）。どの経路でも積む本体は自分で巻き戻すのを
        // やめて、今までどおり入れる（3-14 の ⅱ・`self_rewind.rs`）
        let self_rewinds = self.finish_self_rewind(true) == Some(true);
        // 本体の戻りを出し終えた（後の変種〔`_fast` など〕は今までどおりハンドルを返す）
        let own = self.own_ret.take().is_some();
        // 持っているポインタで返す本体は、自分で巻き戻しても結果のスロット（ハンドルで返す経路）を残すので積む関数のまま。呼ぶ側は
        // `own_rewinding_fns` を見て、ポインタが null のときだけ積んだと数える（3-14 の ⅴ）
        if pushes_here && (!self_rewinds || own) {
            self.fn_pushes.insert(name.to_string());
        }
        if own && self_rewinds {
            self.fn_own_rewinds.insert(name.to_string());
        }
        let strr = std::mem::take(&mut self.str_ret);
        let tupr = self.tup_ret.take().map(|t| t.len());
        let body_ret = if own { "{ ptr, i64 }" } else { impl_ret };
        let pre = match pre {
            Some(list) => Some(list),
            None if self_blk || has_addr_ps || has_arg_blk => Some(Vec::new()),
            None => None,
        };
        let addr_extra: Vec<String> =
            addr_ps.iter().enumerate().filter(|(_, c)| c.is_some()).map(|(i, _)| format!("ptr %_bpa{i}")).collect();
        let arg_extra: Vec<String> =
            arg_blk.iter().enumerate().filter(|(_, c)| c.is_some()).map(|(i, _)| format!("ptr %_bpb{i}")).collect();
        // `self` のハンドルを変換のほかに使った本体は、次の反復で 0 を受け取らない（3-24 の ⅹⅵ）
        if self.self_zero && !self.self_zero_ok() {
            self.zero_self_evicted.insert(name.to_string());
        }
        self.end_self_zero();
        match &pre {
            Some(list) => {
                // 並びの k 番目のポインタで、同じ（属性, クラス）の領域を始める。並びに無い領域は空のまま
                let mut init = String::new();
                if let (true, Some(ip)) = (self_blk, &self_ip) {
                    init.push_str(&format!("  store ptr %_bps, ptr {ip}\n"));
                }
                init.push_str(&arg_seed);
                for (k, (a, c)) in list.iter().enumerate() {
                    if let Some((_, _, slot)) = self_slots.iter().find(|(sa, sc, _)| sa == a && sc == c) {
                        init.push_str(&format!("  store ptr %_pb{k}, ptr {slot}\n"));
                    }
                }
                self.code_buf = self.code_buf.replacen(&format!("  {PRE_BLOCKS_MARK}\n"), &init, 1);
                let extra = self_blk
                    .then(|| "ptr %_bps".to_string())
                    .into_iter()
                    .chain((0..list.len()).map(|k| format!("ptr %_pb{k}")))
                    .chain(addr_extra.iter().cloned())
                    .chain(arg_extra.iter().cloned());
                let full = param_sigs.iter().cloned().chain(extra).collect::<Vec<_>>().join(", ");
                let body_name = if own { "own" } else if strr { "str" } else if tupr.is_some() { "tup" } else { "pre" };
                let body_sig = if strr {
                    format!("{full}, ptr %_rs")
                } else if tupr.is_some() {
                    format!("{full}, ptr %_rt")
                } else {
                    full.clone()
                };
                // 戻り値は状態との組（4-1 の ⅰ・`status_ret.rs`）
                let code = wrap_status_rets(&self.code_buf, body_ret);
                self.fn_defs.push_str(&format!(
                    "\ndefine internal {} @{name}_{body_name}({body_sig}) {{\nentry:\n{}{code}}}\n",
                    st_ty(body_ret), self.alloca_buf
                ));
                if own {
                    self.fn_defs.push_str(&super::owned_returns::own_settle_wrapper(name, "pre", &full));
                }
                if strr {
                    self.fn_defs.push_str(&super::str_returns::str_settle_wrapper(name, "pre", &full));
                }
                if let Some(n) = tupr {
                    self.fn_defs.push_str(&super::tup_returns::tup_settle_wrapper(name, "pre", &full, n));
                }
                // `_impl`（`_tl`・ポインタを渡さない呼び出し）は空のポインタで `_pre` を呼ぶ
                let nulls = std::iter::repeat_n("ptr null".to_string(), list.len() + usize::from(self_blk) + addr_extra.len() + arg_extra.len());
                let args = param_sigs.iter().cloned().chain(nulls).collect::<Vec<_>>().join(", ");
                let st = st_ty(impl_ret);
                self.fn_defs.push_str(&format!(
                    "\ndefine internal {st} @{name}_impl({sig}) {{\nentry:\n  %_r = call {st} @{name}_pre({args})\n  ret {st} %_r\n}}\n"
                ));
            }
            None => {
                let body_name = if own { "own" } else if strr { "str" } else if tupr.is_some() { "tup" } else { "impl" };
                let extra = if strr { Some("ptr %_rs") } else if tupr.is_some() { Some("ptr %_rt") } else { None };
                let body_sig = match (extra, sig.is_empty()) {
                    (Some(x), true) => x.to_string(),
                    (Some(x), false) => format!("{sig}, {x}"),
                    (None, _) => sig.clone(),
                };
                let code = wrap_status_rets(&self.code_buf, body_ret);
                self.fn_defs.push_str(&format!(
                    "\ndefine internal {} @{name}_{body_name}({body_sig}) {{\nentry:\n{}{code}}}\n",
                    st_ty(body_ret), self.alloca_buf
                ));
                if own {
                    self.fn_defs.push_str(&super::owned_returns::own_settle_wrapper(name, "impl", &sig));
                }
                if strr {
                    self.fn_defs.push_str(&super::str_returns::str_settle_wrapper(name, "impl", &sig));
                }
                if let Some(n) = tupr {
                    self.fn_defs.push_str(&super::tup_returns::tup_settle_wrapper(name, "impl", &sig, n));
                }
            }
        }

        // Public wrapper: {name}_tl(ptr %args, i32 %n, ptr %out) -> i32 status (the handle goes to %out)
        // インタープリタとの境界（4-1）: `int` / `float` の仮引数はここでボックスを開け、戻り値はここでボックスに入れる。
        let n = params.len();
        // 公開の入口は状態を戻り値、値を出力の引数 `%out` で返す（object_memory_plan.md D-7・4-1 の ⅱ。Windows の C ABI は 16 バイトの組の戻り値を
        // メモリ経由にするので、組では返さない）。⚠ 以前は `i64 @{name}_tl(ptr %args, i32 %_n)` で値だけを返していた
        let mut wrapper = format!("\ndefine {vis}i32 @{name}_tl(ptr %args, i32 %_n, ptr %out) {{\n");
        wrapper.push_str("  %_cb_tl = load ptr, ptr @CB\n");
        // 境界のコールバック 1 つ分（`%_cb_tl` から関数ポインタを引いて呼ぶ）
        let cb_call = |w: &mut String, tag: &str, cb: usize, ret: &str, arg_ty: &str, arg: &str| {
            w.push_str(&format!("  %_{tag}_p = getelementptr inbounds %ArCallbacks, ptr %_cb_tl, i32 0, i32 {cb}\n"));
            w.push_str(&format!("  %_{tag}_f = load ptr, ptr %_{tag}_p\n"));
            w.push_str(&format!("  %_{tag} = call {ret} ({arg_ty}) %_{tag}_f({arg_ty} {arg})\n"));
        };
        let mut load_args: Vec<String> = Vec::new();
        for i in 0..n {
            wrapper.push_str(&format!("  %_a{i} = getelementptr inbounds i64, ptr %args, i32 {i}\n"));
            wrapper.push_str(&format!("  %_v{i} = load i64, ptr %_a{i}\n"));
            match ptys[i] {
                Ty::Int => {
                    cb_call(&mut wrapper, &format!("u{i}"), CB_TO_INT, "i64", "i64", &format!("%_v{i}"));
                    load_args.push(format!("i64 %_u{i}"));
                }
                Ty::Float => {
                    cb_call(&mut wrapper, &format!("u{i}"), CB_TO_FLOAT, "double", "i64", &format!("%_v{i}"));
                    load_args.push(format!("double %_u{i}"));
                }
                _ => load_args.push(format!("i64 %_v{i}")),
            }
        }
        wrapper.push_str(&arg_conversion_check(&ptys[..n]));
        let call_args_str = load_args.join(", ");
        // 引数を読む部分（`_tlb` も同じものを使う）
        let loads = wrapper.split_once('\n').map(|(_, rest)| rest.split_once('\n').map_or("", |(_, r)| r).to_string()).unwrap_or_default();
        // 状態は見ない: インタープリターは呼んだ後にスレッドの状態を見る（例外のときの中身は今までのフラグの値・4-1 の ⅰ）
        wrapper.push_str(&status_call_lines("%_raw", impl_ret_str, &format!("@{name}_impl({call_args_str})")));
        let tail_at = wrapper.len();
        match ret_ty {
            Ty::Float => cb_call(&mut wrapper, "res", CB_MAKE_FLOAT, "i64", "double", "%_raw"),
            Ty::Int => cb_call(&mut wrapper, "res", CB_MAKE_INT, "i64", "i64", "%_raw"),
            _ => wrapper.push_str("  %_res = add i64 %_raw, 0\n"),
        }
        wrapper.push_str(ENTRY_TAIL);
        // `$len` の変種（len_variant.rs）・具体化した変種（spec.rs）は生成コードからしか呼ばない（VM との境界の入口は要らない）
        if !len_variant::is_len_variant(name) && !spec::is_spec_variant(name) {
            let tail = wrapper[tail_at..].to_string();
            // 数の仮引数を数のまま受け取る入口 `_tlv` と、どの仮引数が数かのフラグ `_tlk`（3-24 の ⅳ・`raw_arg_kinds`）
            // ポインタで受け取る `str` の仮引数（3-24 の ⅸ）: `_tlv` は引数の配列のその 8 バイト（ボックスのポインタ）を領域のポインタ `%_bpa{i}` として渡す
            let strs: Vec<bool> = (0..n).map(|i| addr_ps.get(i).is_some_and(|c| c.as_deref() == Some("str"))).collect();
            let kinds = (self.current_class.is_some() && params.first().is_some_and(|p| p.name == "self"))
                .then(|| raw_arg_kinds(&ptys[..n], &strs))
                .flatten();
            let raw = kinds.map(|mask| (mask, raw_arg_loads(&ptys[..n], &strs)));
            // `_pre` の追加の仮引数のうち `%_bps` の後ろ（子のポインタ・ポインタで受け取る仮引数・ブロックも受け取る仮引数）: `_tlb` は全部空、`_tlv`
            // （`raw_str`）はポインタで受け取る `str` の仮引数だけ引数の配列の 8 バイトのポインタ
            let pb_nulls = pre.as_ref().map_or(0, Vec::len);
            let pre_tail = |raw_str: bool| -> Vec<String> {
                std::iter::repeat_n("ptr null".to_string(), pb_nulls)
                    .chain(addr_ps.iter().enumerate().filter(|(_, c)| c.is_some()).map(|(i, _)| match raw_str && strs[i] {
                        true => format!("ptr %_a{i}"),
                        false => "ptr null".to_string(),
                    }))
                    .chain(std::iter::repeat_n("ptr null".to_string(), arg_extra.len()))
                    .collect()
            };
            // レシーバのブロックを受け取るメソッドは、レシーバのブロックのポインタも受け取る入口 `_tlb` も持つ（object_memory_plan.md 3-24 の ⅰ）
            let mut blk_entry = false;
            if let (true, Some(_), Some(class)) = (self_blk, &pre, self.current_class.clone()) {
                if let Some(tlb) = self.tlb_wrapper(name, "tlb", vis, &class, &loads, impl_ret_str, &call_args_str, &pre_tail(false), &tail) {
                    self.fn_defs.push_str(&tlb);
                    blk_entry = true;
                }
                if let (true, Some((_, (rloads, rargs)))) = (blk_entry, &raw) {
                    if let Some(tlv) = self.tlb_wrapper(name, "tlv", vis, &class, rloads, impl_ret_str, rargs, &pre_tail(true), &tail) {
                        self.fn_defs.push_str(&tlv);
                    }
                }
            }
            if let Some((mask, (rloads, rargs))) = &raw {
                // レシーバのブロックを使わないメソッドの `_tlv` は `%bps` を読まず、`_tl` と同じに `_impl` を呼ぶ。ポインタで受け取る `str` の仮引数が
                // あれば `_pre` を、レシーバのブロックを空で呼ぶ（3-24 の ⅸ）
                if !blk_entry {
                    let callee = match (strs.contains(&true), &pre) {
                        (true, Some(_)) => {
                            let extra: String = self_blk
                                .then(|| "ptr null".to_string())
                                .into_iter()
                                .chain(pre_tail(true))
                                .map(|x| format!(", {x}"))
                                .collect();
                            format!("@{name}_pre({rargs}{extra})")
                        }
                        _ => format!("@{name}_impl({rargs})"),
                    };
                    self.fn_defs.push_str(&format!(
                        "\ndefine {vis}i32 @{name}_tlv(ptr %args, i32 %_n, ptr %bps, ptr %out) {{\nentry:\n{rloads}{}{tail}",
                        status_call_lines("%_raw", impl_ret_str, &callee)
                    ));
                }
                self.fn_defs.push_str(&format!("\n@{name}_tlk = {vis}constant i64 {mask}, align 8\n"));
            }
            self.fn_defs.push_str(&wrapper);
        }

        // Emit _fast variant if there were pre-reads (class params with typed fields).
        //
        // `$len` の変種は `_fast` を作らない（呼ぶ側の `fast_fns` に入れていない）
        self.len_ret = false;
        if has_preread && self.fast_fns.contains(name) {
            self.emit_fn_fast(name, params, ret_ty, ret_ann, body);
        }

        // ポインタで呼ぶ変種（7-14）: 作れなければ `blk_evicted` に入れ、`generate_llvm_module` が呼ぶ側ごと作り直す
        if self.blk_ok.contains(name) {
            if let Some(sig) = self.blk_sigs.get(name).cloned() {
                if !self.emit_fn_blk(name, params, ret_ty, body, &sig) {
                    self.blk_evicted.insert(name.to_string());
                }
            }
        }

        self.current_fn_ret = Ty::Handle;
        self.preread_fields.clear();
    }

    /// ブロックも受け取る仮引数（object_memory_plan.md 3-24 の ⅲ）の、本体を出し終えた後（領域を捨てる前）の始末。
    /// - 本体が変数のブロックの領域（`%_ip_x`）を同じクラスで持った仮引数を [`GenCtx::arg_blk_found`] に入れる（次の反復の `_pre` の形）。
    ///   レシーバ・ポインタで受け取る仮引数（`addr_ps`）・ブロックを読めないクラスの仮引数は外す。`$len` の変種は外す（`len_of.rs` が呼ぶ）
    /// - この反復の `_pre` が受け取る仮引数（`arg_blk`）の領域を、呼ぶ側のブロック `%_bpb{i}` で始める命令を返す（`PRE_BLOCKS_MARK` に入れる・
    ///   入口の先読みが始めたもの〔`seeded`〕は除く）。領域が無ければ何もしない。
    ///
    /// 例: `fn grow(let self, mut other: Box)` の本体が `other.items` をブロックから読むなら、`other`（位置 1）を覚え、`%_ip_other` を
    /// `%_bpb1` で始める
    fn arg_block_slots(
        &mut self,
        name: &str,
        params: &[Param],
        addr_ps: &[Option<String>],
        arg_blk: &[Option<String>],
        seeded: &HashSet<usize>,
    ) -> String {
        let mut found: Vec<Option<String>> = vec![None; params.len()];
        let mut init = String::new();
        for (i, p) in params.iter().enumerate() {
            if p.name == "self" || addr_ps.get(i).is_some_and(Option::is_some) {
                continue;
            }
            let Some(ann) = p.type_ann.as_deref() else { continue };
            if !self.block_readable_class(ann) || !self.has_direct_table(ann) {
                continue;
            }
            let Some((ip, c)) = self.ip_vars.get(&format!("%_al_{}", p.name)).cloned() else { continue };
            if c != ann {
                continue;
            }
            found[i] = Some(ann.to_string());
            if arg_blk.get(i).is_some_and(|c| c.as_deref() == Some(ann)) && !seeded.contains(&i) {
                init.push_str(&format!("  store ptr %_bpb{i}, ptr {ip}\n"));
            }
        }
        if found.iter().any(Option::is_some) && !len_variant::is_len_variant(name) {
            self.arg_blk_found.insert(name.to_string(), found);
        }
        init
    }

    /// レシーバのブロックを受け取るメソッド `name`（クラス `class`）の、VM・コールバックとの境界の入口
    /// `@{name}_tlb(ptr %args, i32 %_n, ptr %bps)` の定義（object_memory_plan.md 3-24 の ⅰ）。`_tl` と同じに引数を読み（`loads`）、
    /// 呼ぶ側（exe）が渡したレシーバのブロックのポインタ `%bps`（借りている者がいないと確かめたポインタか空）を、クラスの型記述子（バイト 8〜15）が箇所のセルと
    /// 同じなら確かめたブロックとして `_pre` へ渡す。空かセルと違えば（初めての呼び出し・ほかのクラス）`CB_INST_BLOCK` がレシーバのハンドルから
    /// 取り直してセルを埋める（`_tl` から `_pre` を空で呼んだときに本体の入口がすることと同じ）。`tail` は戻り値をボックスに入れる部分。
    /// 表を出せないクラスなら `None`。
    ///
    /// `suffix` は入口の名前の末尾: `tlb` は引数を全部ハンドルで読み、`tlv`（3-24 の ⅳ）は数の仮引数を数のまま読む（`loads` /
    /// `call_args` を [`raw_arg_loads`] で作る）。レシーバのブロックの扱いは同じ。`pre_tail` は `_pre` の追加の仮引数のうちレシーバのブロックの後ろ
    /// （`_tlb` は全部空・`_tlv` はポインタで受け取る `str` の仮引数の位置に引数の配列の 8 バイトのポインタ・3-24 の ⅸ）。
    ///
    /// 例: `define dllexport i32 @P__norm_tlb(ptr %args, i32 %_n, ptr %bps, ptr %out) { .. call { i64, double } @P__norm_pre(i64 %_v0, ptr %_blk) .. }`
    #[allow(clippy::too_many_arguments)]
    fn tlb_wrapper(
        &mut self,
        name: &str,
        suffix: &str,
        vis: &str,
        class: &str,
        loads: &str,
        impl_ret: &str,
        call_args: &str,
        pre_tail: &[String],
        tail: &str,
    ) -> Option<String> {
        let table = self.direct_class_desc(class)?;
        let cell = self.ic_cell();
        let cell_g = cell.strip_prefix("ptr ").unwrap_or(&cell).to_string();
        let class_off = crate::interpreter::value::block::CLASS_OFFSET;
        let extra: String = std::iter::once(", ptr %_blk".to_string()).chain(pre_tail.iter().map(|x| format!(", {x}"))).collect();
        Some(format!(
            "\ndefine {vis}i32 @{name}_{suffix}(ptr %args, i32 %_n, ptr %bps, ptr %out) {{\nentry:\n{loads}  %_bnz = icmp ne ptr %bps, null
  br i1 %_bnz, label %chk, label %slow
chk:
  %_cwp = getelementptr inbounds i8, ptr %bps, i64 {class_off}
  %_cw = load i64, ptr %_cwp, align 8
  %_cc = load i64, ptr {cell_g}, align 8
  %_ok = icmp eq i64 %_cw, %_cc
  br i1 %_ok, label %call, label %slow
slow:
  %_ibp = getelementptr inbounds %ArCallbacks, ptr %_cb_tl, i32 0, i32 {CB_INST_BLOCK}
  %_ibf = load ptr, ptr %_ibp
  %_ib = call ptr (i64, ptr, ptr) %_ibf(i64 %_v0, {table}, {cell})
  br label %call
call:
  %_blk = phi ptr [ %bps, %chk ], [ %_ib, %slow ]
{}{tail}",
            status_call_lines("%_raw", impl_ret, &format!("@{name}_pre({call_args}{extra})"))
        ))
    }

    /// Emit `@{name}_fast(...)` — like _impl but receives class param fields as
    /// raw scalars instead of arena handles.  No callbacks inside the body; the
    /// function is pure arithmetic and LLVM can inline and hoist it freely.
    pub(super) fn emit_fn_fast(&mut self, name: &str, params: &[Param], ret_ty: Ty, ret_ann: Option<&str>, body: &[Stmt]) {
        self.fast_mode = true;
        self.fast_failed = false;
        // `_fast` が `raise` しうるか（known_bugs.md #28）は `_impl` と別に、この本体で決める
        let fails_at_start = self.fail_sites;
        let overflows_at_start = self.overflow_sites;
        self.cur_fn = fast_fail_key(name);
        self.fast_flattened.clear();
        // Build fast signature: for each param, if it's a class instance with
        // pre-readable fields → expand to scalars; otherwise keep as i64 handle.
        let mut fast_sig: Vec<String> = Vec::new();
        // Mapping: (param_name, fast_llvm_reg_name, Ty) for each scalar field
        let mut fast_field_setup: Vec<(String, String, Ty)> = Vec::new();
        // Handle params (non-class or un-pre-readable) with their LLVM names
        let mut handle_idx = 0usize;

        for p in params {
            // self param in methods has type_ann = None; resolve via current_class.
            let class_name: Option<String> = match &p.type_ann {
                Some(ann) if self.class_fields_ord.contains_key(ann.as_str()) => Some(ann.clone()),
                None if p.name == "self" => self.current_class.as_deref()
                    .filter(|cls| self.class_fields_ord.contains_key(*cls))
                    .map(|cls| cls.to_string()),
                _ => None,
            };
            if let Some(cls) = class_name {
                if param_prereadable(p, body) {
                    if let Some(fields) = self.class_fields_ord.get(&cls).cloned() {
                        for (field_name, field_ty) in &fields {
                            let reg = format!("%_fp_{}__{field_name}", p.name);
                            let tstr = llvm_ty(*field_ty);
                            fast_sig.push(format!("{tstr} {reg}"));
                            fast_field_setup.push((
                                format!("{}.{field_name}", p.name),
                                reg,
                                *field_ty,
                            ));
                        }
                        // このパラメータは平坦化された（値そのものは表現できない）。
                        self.fast_flattened.insert(p.name.clone());
                        continue; // skip handle param
                    }
                }
            }
            // Non-class or written param: the internal ABI of `_impl`（int / float は生値・4-1）
            let reg = format!("%_fph{handle_idx}");
            handle_idx += 1;
            fast_sig.push(format!("{} {reg}", llvm_ty(ann_ty(p.type_ann.as_deref()))));
        }

        if fast_sig.is_empty() { return; }

        // Reset per-function codegen state for the fast variant
        self.alloca_buf.clear();
        self.code_buf.clear();
        self.view_iters.clear();
        self.begin_module_globals(params, body);
        self.reg = 0;
        self.blk = 0;
        self.terminated = false;
        self.locals.clear();
        // 持ち上げた入れ子の `fn` の呼び出しを引く鍵（2-24・`lifted_call`）
        self.lift_fn = name.to_string();
        // リゾルバが AST に書いた slot 割り当てを収穫する（#11 R2-a′）。
        // codegen は採番せず、この表を権威として `Resolution::Local` 読みを slot 索引で解決する。
        self.name_to_slot = harvest_local_slots(body);
        self.binding_mut = crate::vm::compiler::binding_mutability(params, body);
        let max_slot = self.name_to_slot.values().copied().max().map_or(0, |m| m as usize + 1);
        self.locals_by_slot = vec![None; max_slot];
        self.loop_stack.clear();
        self.loop_dirty.clear();
        self.try_stack.clear();
        self.loop_try_depth.clear();
        self.loop_owned_depth.clear();
        self.owned_scopes.clear();
        self.err_exits.clear();
        self.cur_blk = "entry".to_string();
        self.iter_scopes.clear();
        self.fresh_regs.clear();
        self.built_regs.clear();
        self.built_blocks.clear();
        self.owned_built.clear();
        self.str_built.clear();
        self.owned_build_for.clear();
        self.set_addr_local_cands(params, body);
        self.addr_locals.clear();
        self.addr_lists.clear();
        self.str_slots.clear();
        self.dict_addrs.clear();
        self.dict_addr_cands.clear();
        self.char_views.clear();
        self.read_checked_blocks.clear();
        self.addr_param_blocks.clear();
        self.mut_param_blocks.clear();
        self.end_self_zero();
        self.hoisted_texts.clear();
        self.plain_seqs.clear();
        self.known_num.clear();
        self.sound_locals.clear();
        self.handle_store_log.clear();
        self.declared_log.clear();
        self.ip_vars.clear();
        self.ap_vars.clear();
        self.fp_vars.clear();
        self.block_stack.clear();
        self.preread_fields.clear();
        self.current_fn_ret = ret_ty;

        // Rebuild param_classes
        self.param_classes.clear();
        self.set_param_types(params);

        // Populate preread_fields from the fast scalar params (no callbacks).
        let mut handle_idx2 = 0usize;
        for p in params {
            let class_name: Option<String> = match &p.type_ann {
                Some(ann) if self.class_fields_ord.contains_key(ann.as_str()) => Some(ann.clone()),
                None if p.name == "self" => self.current_class.as_deref()
                    .filter(|cls| self.class_fields_ord.contains_key(*cls))
                    .map(|cls| cls.to_string()),
                _ => None,
            };
            if let Some(cls) = class_name {
                if param_prereadable(p, body) {
                    if let Some(fields) = self.class_fields_ord.get(&cls).cloned() {
                        for (field_name, field_ty) in &fields {
                            let reg = format!("%_fp_{}__{field_name}", p.name);
                            let al  = format!("%_fpral_{}__{field_name}", p.name);
                            let tstr = llvm_ty(*field_ty);
                            self.alloca_buf.push_str(&format!("  {al} = alloca {tstr}, align 8\n"));
                            self.ec(&format!("store {tstr} {reg}, ptr {al}"));
                            self.preread_fields.insert(format!("{}.{field_name}", p.name), (al, *field_ty));
                        }
                        // Store the handle param as the local variable so existing code
                        // that reads it for CB_CALL_METHOD etc. still works (even though
                        // for a fully-typed method the handle is never needed in the body).
                        // We don't have the handle in the fast variant, so skip alloca_var.
                        continue;
                    }
                }
            }
            // Non-class param: unwrap from handle as in _impl
            let reg = format!("%_fph{handle_idx2}");
            handle_idx2 += 1;
            let pt  = ann_ty(p.type_ann.as_deref());
            let st  = store_ty(pt);
            let al_ptr = self.alloca_var(&p.name, st);
            self.store_val(pt, &reg, &al_ptr.clone());
        }
        let _ = fast_field_setup; // already handled above

        // `_impl` と同じく、本体が自分で巻き戻す（3-14 の ⅱ）。呼ぶ側は `_impl` の `pushing_fns` を見る
        self.begin_self_rewind(ret_ann);
        self.gen_stmts(body);

        if ret_ty == Ty::Float {
            if !self.terminated { self.ec("ret double 0.0"); self.terminated = true; }
        } else {
            self.ret_handle("0");
        }

        let impl_ret = if ret_ty == Ty::Float { "double" } else { "i64" };
        let sig = fast_sig.join(", ");
        // 平坦化パラメータの値そのものが要求されていたら、この変種は不正なので捨てる。
        // 呼び出し側は `fast_fns` を見て `_fast` を選ぶため、破棄集合にも記録する。
        if self.fast_failed {
            self.discarded_fast.insert(name.to_string());
        } else {
            if self.fail_sites > fails_at_start {
                self.fn_fails.insert(fast_fail_key(name));
            }
            if self.overflow_sites > overflows_at_start {
                self.fn_overflows.insert(fast_fail_key(name));
            }
            self.finish_block_cache();
            // やめない: 呼ぶ側は `_impl` の `pushing_fns` を見るので、`_impl` が自分で巻き戻すなら `_fast` も巻き戻す
            self.finish_self_rewind(false);
            let code = wrap_status_rets(&self.code_buf, impl_ret);
            self.fn_defs.push_str(&format!(
                "\ndefine internal {} @{name}_fast({sig}) {{\nentry:\n{}{code}}}\n",
                st_ty(impl_ret), self.alloca_buf
            ));
        }
        self.fast_mode = false;
        // 捨てた変種でも、自分で巻き戻す本体のフラグを次の本体へ持ち越さない（3-14 の ⅱ）
        self.self_rewind = false;
        self.sr_used = false;
        self.fast_flattened.clear();

        self.current_fn_ret = Ty::Handle;
        self.preread_fields.clear();
    }

    /// `@{name}_typed(ptr %_args, ptr %_ret, ptr %_err) -> i32` — 統一 typed ABI。
    ///
    /// - 引数は u64 スロット列から生値（i64 / double ビットパターン）を直接ロード
    /// - 戻り値は `%_ret` に生値で格納、status 0 を返す
    /// - raise は `%_err`（ErrSlot）へ静的文字列を書いて status 1 を返す
    /// - コールバック（TLS・アリーナ）を一切使わない。使用が必要になった時点で破棄
    ///
    /// 戻り値: 生成に成功したら関数定義テキスト、コールバックが必要なら `None`。
    pub(super) fn emit_fn_typed(
        &mut self,
        name: &str,
        params: &[Param],
        ret_ann: Option<&str>,
        body: &[Stmt],
    ) -> Option<String> {
        let ret_ty = ann_ty(ret_ann);

        // Reset per-function state
        self.alloca_buf.clear();
        self.code_buf.clear();
        self.view_iters.clear();
        self.begin_module_globals(params, body);
        self.reg = 0;
        self.blk = 0;
        self.terminated = false;
        self.locals.clear();
        // 持ち上げた入れ子の `fn` の呼び出しを引く鍵（2-24・`lifted_call`）
        self.lift_fn = name.to_string();
        // リゾルバが AST に書いた slot 割り当てを収穫する（#11 R2-a′）。
        // codegen は採番せず、この表を権威として `Resolution::Local` 読みを slot 索引で解決する。
        self.name_to_slot = harvest_local_slots(body);
        self.binding_mut = crate::vm::compiler::binding_mutability(params, body);
        let max_slot = self.name_to_slot.values().copied().max().map_or(0, |m| m as usize + 1);
        self.locals_by_slot = vec![None; max_slot];
        self.loop_stack.clear();
        self.loop_dirty.clear();
        self.try_stack.clear();
        self.loop_try_depth.clear();
        self.loop_owned_depth.clear();
        self.owned_scopes.clear();
        self.err_exits.clear();
        self.cur_blk = "entry".to_string();
        self.iter_scopes.clear();
        self.fresh_regs.clear();
        self.built_regs.clear();
        self.built_blocks.clear();
        self.owned_built.clear();
        self.str_built.clear();
        self.owned_build_for.clear();
        self.set_addr_local_cands(params, body);
        self.addr_locals.clear();
        self.addr_lists.clear();
        self.str_slots.clear();
        self.dict_addrs.clear();
        self.dict_addr_cands.clear();
        self.char_views.clear();
        self.read_checked_blocks.clear();
        self.addr_param_blocks.clear();
        self.mut_param_blocks.clear();
        self.end_self_zero();
        self.hoisted_texts.clear();
        self.plain_seqs.clear();
        self.known_num.clear();
        self.sound_locals.clear();
        self.handle_store_log.clear();
        self.declared_log.clear();
        self.ip_vars.clear();
        self.ap_vars.clear();
        self.fp_vars.clear();
        self.block_stack.clear();
        self.preread_fields.clear();
        self.let_fn_params.clear();
        self.fn_typed_ptr_cache.clear();
        self.param_classes.clear();
        self.param_scalars.clear();
        self.flat_list_params.clear();
        self.current_fn_ret = ret_ty;
        self.typed_mode = true;
        self.typed_failed = false;

        // 引数展開: u64 スロットから生値をロード（コールバックなし）。
        // float は同じ 8 バイトを double としてロードするだけ（ビット再解釈）。
        for (i, p) in params.iter().enumerate() {
            let pt = ann_ty(p.type_ann.as_deref()); // 候補選別済みなので Int | Float
            let ptr = self.alloca_var(&p.name, pt);
            let slot = self.fresh_reg();
            self.ec(&format!("{slot} = getelementptr inbounds i64, ptr %_args, i32 {i}"));
            let r = self.fresh_reg();
            self.ec(&format!("{r} = load {}, ptr {slot}", llvm_ty(pt)));
            self.store_val(pt, &r, &ptr.clone());
        }

        self.gen_stmts(body);

        // Fallback terminator（到達不能だが LLVM 上必須）
        if !self.terminated {
            let t = llvm_ty(ret_ty);
            let zero = if ret_ty == Ty::Float { "0.0" } else { "0" };
            self.ec(&format!("store {t} {zero}, ptr %_ret"));
            self.ec("ret i32 0");
            self.terminated = true;
        }

        self.typed_mode = false;
        self.current_fn_ret = Ty::Handle;
        if self.typed_failed {
            return None;
        }

        let attr = export_attr();
        let vis = if attr.is_empty() { "" } else { attr };
        self.finish_block_cache();
        Some(format!(
            "\ndefine {vis}i32 @{name}_typed(ptr %_args, ptr %_ret, ptr %_err) {{\nentry:\n{}{}}}\n",
            self.alloca_buf, self.code_buf
        ))
    }

    pub(super) fn emit_gen_fn(&mut self, name: &str, params: &[Param], body: &[Stmt]) {
        // Reset per-function state
        self.alloca_buf.clear();
        self.code_buf.clear();
        self.view_iters.clear();
        self.begin_module_globals(params, body);
        self.reg = 0; self.blk = 0; self.terminated = false;
        self.locals.clear();
        // 持ち上げた入れ子の `fn` の呼び出しを引く鍵（2-24・`lifted_call`）
        self.lift_fn = name.to_string();
        // リゾルバが AST に書いた slot 割り当てを収穫する（#11 R2-a′）。
        // codegen は採番せず、この表を権威として `Resolution::Local` 読みを slot 索引で解決する。
        self.name_to_slot = harvest_local_slots(body);
        self.binding_mut = crate::vm::compiler::binding_mutability(params, body);
        let max_slot = self.name_to_slot.values().copied().max().map_or(0, |m| m as usize + 1);
        self.locals_by_slot = vec![None; max_slot];
        self.loop_stack.clear();
        self.loop_dirty.clear();
        self.try_stack.clear();
        self.loop_try_depth.clear();
        self.loop_owned_depth.clear();
        self.owned_scopes.clear();
        self.err_exits.clear();
        self.cur_blk = "entry".to_string();
        self.iter_scopes.clear();
        self.fresh_regs.clear();
        self.built_regs.clear();
        self.built_blocks.clear();
        self.owned_built.clear();
        self.str_built.clear();
        self.owned_build_for.clear();
        self.set_addr_local_cands(params, body);
        self.addr_locals.clear();
        self.addr_lists.clear();
        self.str_slots.clear();
        self.dict_addrs.clear();
        self.dict_addr_cands.clear();
        self.char_views.clear();
        self.read_checked_blocks.clear();
        self.addr_param_blocks.clear();
        self.mut_param_blocks.clear();
        self.end_self_zero();
        self.hoisted_texts.clear();
        self.plain_seqs.clear();
        self.known_num.clear();
        self.sound_locals.clear();
        self.handle_store_log.clear();
        self.declared_log.clear();
        self.ip_vars.clear();
        self.ap_vars.clear();
        self.fp_vars.clear();
        self.block_stack.clear();

        let param_sigs: Vec<String> = params.iter().enumerate()
            .map(|(i, _)| format!("i64 %_h{i}"))
            .collect();

        // 仮引数の変換も失敗しうるので、その前から数える
        let fails_at_start = self.fail_sites;
        let overflows_at_start = self.overflow_sites;
        for (i, p) in params.iter().enumerate() {
            let pt = ann_ty(p.type_ann.as_deref());
            let st = store_ty(pt);
            let ptr = self.alloca_var(&p.name, st);
            match pt {
                Ty::Int   => { let r = self.call_cb(CB_TO_INT,   &[format!("i64 %_h{i}")]); self.store_val(Ty::Int,   &r, &ptr.clone()); }
                Ty::Float => { let r = self.call_cb(CB_TO_FLOAT, &[format!("i64 %_h{i}")]); self.store_val(Ty::Float, &r, &ptr.clone()); }
                _         => { self.store_val(Ty::Handle, &format!("%_h{i}"), &ptr.clone()); }
            }
        }

        // Pre-allocate the accumulator list
        let list_al = "%_gen_list".to_string();
        self.ea(&format!("{list_al} = alloca i64, align 8"));
        let empty = self.call_cb(CB_MAKE_LIST, &["ptr null".to_string(), "i32 0".to_string()]);
        self.ec(&format!("store i64 {empty}, ptr {list_al}"));

        // Push a block context so Stmt::Yield can append to it
        let exit_lbl = self.fresh_blk();
        self.block_stack.push(BlockCtx {
            try_depth: 0,
            result_al: list_al.clone(),
            result_ty: Ty::Handle,
            exit_label: exit_lbl.clone(),
            list_al: Some(list_al.clone()),
            iter_depth: self.iter_scopes.len(),
            owned_depth: self.owned_scopes.len(),
        });

        self.cur_fn = name.to_string();
        self.gen_stmts(body);
        self.block_stack.pop();
        // 本体が `raise` するか、`raise` しうる関数を直接呼んだ（known_bugs.md #28・`fn_fails`）。あふれ（speed_plan.md 3-15）も
        // ここでは `fn_fails` に数える（ジェネレータの戻り値のフラグを見る呼び出しは無い）
        if self.fail_sites > fails_at_start || self.overflow_sites > overflows_at_start {
            self.fn_fails.insert(name.to_string());
        }

        // Return the accumulated list
        let list_final = self.fresh_reg();
        self.ec(&format!("{list_final} = load i64, ptr {list_al}"));
        self.ret_handle(&list_final);

        let attr = export_attr();
        let vis = if attr.is_empty() { "" } else { attr };
        let sig = param_sigs.join(", ");
        self.finish_block_cache();
        let code = wrap_status_rets(&self.code_buf, "i64");
        self.fn_defs.push_str(&format!(
            "\ndefine internal {} @{name}_impl({sig}) {{\nentry:\n{}{code}}}\n",
            st_ty("i64"), self.alloca_buf
        ));

        // Public wrapper: fname_tl(ptr %args, i32 %n, ptr %out) -> i32 status
        let n = params.len();
        let mut wrapper = format!("\ndefine {vis}i32 @{name}_tl(ptr %args, i32 %_n, ptr %out) {{\n");
        let mut load_args: Vec<String> = Vec::new();
        for i in 0..n {
            wrapper.push_str(&format!("  %_a{i} = getelementptr inbounds i64, ptr %args, i32 {i}\n"));
            wrapper.push_str(&format!("  %_v{i} = load i64, ptr %_a{i}\n"));
            load_args.push(format!("i64 %_v{i}"));
        }
        let call_args = load_args.join(", ");
        wrapper.push_str(&status_call_lines("%_raw", "i64", &format!("@{name}_impl({call_args})")));
        wrapper.push_str("  %_res = add i64 %_raw, 0\n");
        wrapper.push_str(ENTRY_TAIL);
        self.fn_defs.push_str(&wrapper);
    }

}

/// 公開の入口（`_tl` / `_tlb`）が数の仮引数を変換した（`CB_TO_INT` / `CB_TO_FLOAT`・値は `%_u{i}`）後の確かめ: どれかが失敗したら本体を呼ばずに状態 1 で
/// 戻る（object_memory_plan.md 4-3 の ⅰ）。失敗の値（`-2` / `-1.0`・[`cb_fail`]）は正しい値のこともあるので、そのときだけ `CB_EXC_PENDING` で確かめる。
/// 数の仮引数が無ければ空。⚠ 以前は確かめずに、0 の値で本体を走らせていた。
///
/// 例: `[Ty::Int]` は `%_ub0 = icmp eq i64 %_u0, -2` と、`%_uask` / `%_uerr` / `%_uok` の 3 つの区画
fn arg_conversion_check(ptys: &[Ty]) -> String {
    let mut out = String::new();
    let mut any: Option<String> = None;
    for (i, t) in ptys.iter().enumerate() {
        let cond = match t {
            Ty::Int => format!("icmp eq i64 %_u{i}, {TL_EXCEPTION}"),
            Ty::Float => format!("fcmp oeq double %_u{i}, -1.0"),
            _ => continue,
        };
        out.push_str(&format!("  %_ub{i} = {cond}\n"));
        any = Some(match any {
            None => format!("%_ub{i}"),
            Some(prev) => {
                out.push_str(&format!("  %_uo{i} = or i1 {prev}, %_ub{i}\n"));
                format!("%_uo{i}")
            }
        });
    }
    let Some(any) = any else { return out };
    let (table_ty, table, idx) = cb_gep(CB_EXC_PENDING);
    out.push_str(&format!(
        "  br i1 {any}, label %_uask, label %_uok
_uask:
  %_uert = load ptr, ptr {table}
  %_uep = getelementptr inbounds {table_ty}, ptr %_uert, i32 0, i32 {idx}
  %_uef = load ptr, ptr %_uep
  %_uen = call i32 () %_uef()
  %_ues = icmp ne i32 %_uen, 0
  br i1 %_ues, label %_uerr, label %_uok
_uerr:
  ret i32 1
_uok:
"
    ));
    out
}

/// 公開の入口（`_tl` / `_tlb` / `_tlv`）の終わり: 値 `%_res`（ハンドル）を出力の引数 `%out` へ書き、内部の変種の状態 `%_raw_s` を返す
/// （object_memory_plan.md 4-1 の ⅱ）。例外のときの値は今までのフラグの値をボックスに入れたもの（読む側は状態か、スレッドの状態を先に見る）。
const ENTRY_TAIL: &str = "  store i64 %_res, ptr %out\n  %_st = trunc i64 %_raw_s to i32\n  ret i32 %_st\n}\n";

/// [`GenCtx::emit_fn`] が本体の頭に置くフラグ（copy_alloc_speed_plan.md 7-19）。本体を出した後で、`self.属性` のポインタの領域を
/// 仮引数のポインタで始める `store` に差し替える（LLVM の注釈の行なので、差し替え忘れても意味は変わらない）。
const PRE_BLOCKS_MARK: &str = "; @pre-blocks";

/// 仮引数の種類 `ptys` から、数を数のまま受け取る入口 `_tlv` のフラグ（object_memory_plan.md 3-24 の ⅳ）: 仮引数 `i` の 2 bit が `int` なら
/// [`RAW_ARG_INT`]、`float` なら [`RAW_ARG_FLOAT`]、ポインタで受け取る `str` の仮引数（`strs`・3-24 の ⅸ）なら [`RAW_ARG_STR`]、ほかは 0
/// （ハンドル）。数と `str` の仮引数が無いか、[`RAW_ARG_MAX`] を超えれば `None`（入口を作らない）。
///
/// 例: `fn __init__(mut self, x: int, w: float, s: str)` → `Some(0b00_10_01_00)`（`s` をポインタで受け取るなら `Some(0b11_10_01_00)`）
fn raw_arg_kinds(ptys: &[Ty], strs: &[bool]) -> Option<u64> {
    if ptys.len() > RAW_ARG_MAX {
        return None;
    }
    let mask = ptys.iter().enumerate().fold(0u64, |m, (i, t)| match t {
        Ty::Int => m | (RAW_ARG_INT << (2 * i)),
        Ty::Float => m | (RAW_ARG_FLOAT << (2 * i)),
        _ if strs.get(i) == Some(&true) => m | (RAW_ARG_STR << (2 * i)),
        _ => m,
    });
    (mask != 0).then_some(mask)
}

/// `_tlv` の引数を読む部分と、`_impl` / `_pre` へ渡す引数の配列（3-24 の ⅳ）。`_tl` と同じ名前（`%_cb_tl`・`%_v{i}`）を作るので、
/// レシーバのブロックを取り直す経路（`%_v0`）と戻り値をボックスに入れる部分（`%_cb_tl`）をそのまま使える。`int` は読んだ 8 バイトそのもの、`float` は
/// その bit を `double` に読み替える（`_tl` の `CB_TO_INT` / `CB_TO_FLOAT` の代わり・値を確かめたのは exe）。
///
/// ポインタで受け取る `str` の仮引数（`strs`）は、ハンドルの代わりに 0 を渡す（領域のポインタ `%_a{i}` は呼ぶ側が `_pre` の追加の仮引数に渡す・3-24 の ⅸ）。
///
/// 例: `[Handle, Int, Float]` → `.. %_v1 = load i64 ..  %_u2 = bitcast i64 %_v2 to double` と `"i64 %_v0, i64 %_v1, double %_u2"`
fn raw_arg_loads(ptys: &[Ty], strs: &[bool]) -> (String, String) {
    let mut loads = String::from("  %_cb_tl = load ptr, ptr @CB\n");
    let mut args: Vec<String> = Vec::with_capacity(ptys.len());
    for (i, t) in ptys.iter().enumerate() {
        loads.push_str(&format!("  %_a{i} = getelementptr inbounds i64, ptr %args, i32 {i}\n  %_v{i} = load i64, ptr %_a{i}\n"));
        match t {
            Ty::Float => {
                loads.push_str(&format!("  %_u{i} = bitcast i64 %_v{i} to double\n"));
                args.push(format!("double %_u{i}"));
            }
            _ if strs.get(i) == Some(&true) => args.push("i64 0".to_string()),
            _ => args.push(format!("i64 %_v{i}")),
        }
    }
    (loads, args.join(", "))
}
