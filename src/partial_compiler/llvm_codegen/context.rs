// llvm_codegen/context.rs — GenCtx の低レベル IR 出力補助: コンストラクタ、レジスタ/ブロック採番、命令/alloca 出力、型変換(handle/i64/f64/cond)、CB 呼び出し、文字列定数など。

use std::collections::{HashMap, HashSet};
use crate::ast::{CallArg, Expr};
use super::*;

impl<'a> GenCtx<'a> {
    pub(super) fn new(
        module_fns:        &'a HashSet<String>,
        fn_sigs:           &'a HashMap<String, FnSig>,
        class_fields:      &'a HashMap<String, HashMap<String, Ty>>,
        class_fields_ord:  &'a HashMap<String, Vec<(String, Ty)>>,
        all_class_fields:  &'a HashMap<String, Vec<(String, String)>>,
        fast_fns:          &'a HashSet<String>,
        annotations:       &'a crate::type_check::AstAnnotations,
    ) -> Self {
        Self {
            str_globals: String::new(),
            fn_defs:     String::new(),
            alloca_buf:  String::new(),
            code_buf:    String::new(),
            reg: 0, blk: 0, terminated: false,
            locals:          HashMap::new(),
            loop_stack:      Vec::new(),
            loop_dirty:      Vec::new(),
            loop_lazy:       false,
            unmarked_push:   false,
            try_stack:       Vec::new(),
            loop_try_depth:  Vec::new(),
            cur_blk:         "entry".to_string(),
            err_exits:       Vec::new(),
            escape_sites:    0,
            iter_scopes:     Vec::new(),
            view_iters:      HashSet::new(),
            globals:         Default::default(),
            globals_slot:    false,
            own_names:       HashSet::new(),
            module_fns,
            fn_sigs,
            py_names:        Default::default(),
            arrow_classes:   Default::default(),
            own_params:      Default::default(),
            str_consts:      HashMap::new(),
            str_ctr:         0,
            ic_ctr:          0,
            pending_save:    None,
            slot_miss_save:  None,
            len_ret:         false,
            push_sites:      0,
            self_rewind:     false,
            sr_used:         false,
            pushing_fns:     HashSet::new(),
            fn_pushes:       HashSet::new(),
            own_rewinding_fns: HashSet::new(),
            fn_own_rewinds:  HashSet::new(),
            failing_fns:     HashSet::new(),
            fresh_fns:       HashSet::new(),
            fn_returns_fresh: HashSet::new(),
            ret_counts:      (0, 0),
            plain_seqs:      HashSet::new(),
            cur_fn:          String::new(),
            cur_src_fn:      String::new(),
            cur_stmt_span:   None,
            cur_call_span:   None,
            frame_sites:     HashMap::new(),
            src_file:        String::new(),
            target:          Target::HOST,
            src_names:       Vec::new(),
            fn_fails:        HashSet::new(),
            fail_sites:      0,
            overflow_fns:    HashSet::new(),
            fn_overflows:    HashSet::new(),
            overflow_sites:  0,
            handle_store_log: Vec::new(),
            top_names:       HashSet::new(),
            top_vars:        HashSet::new(),
            plain_fns:       HashMap::new(),
            overloads:       Default::default(),
            plain_methods:   HashMap::new(),
            forms:           Default::default(),
            externs:         Default::default(),
            rebound:         Default::default(),
            dispatch:        Default::default(),
            lifted_calls:    Default::default(),
            lift_fn:         String::new(),
            frames:          Default::default(),
            cell_names:      HashSet::new(),
            cells:           HashMap::new(),
            spec_calls:      Default::default(),
            spec_dispatch:   Default::default(),
            deferred_arg:    0,
            dispatch_blk:    None,
            block_stack:     Vec::new(),
            class_fields,
            class_fields_ord,
            all_class_fields,
            current_class:   None,
            param_classes:   HashMap::new(),
            param_scalars:   HashMap::new(),
            current_fn_ret:  Ty::Handle,
            fast_fns,
            preread_fields:        HashMap::new(),
            binding_mut:           HashMap::new(),
            fresh_regs:            HashSet::new(),
            py_param_regs:         Vec::new(),
            built_regs:            HashSet::new(),
            overwritten:           Default::default(),
            built_blocks:          HashMap::new(),
            owned_built:           HashMap::new(),
            str_built:             HashMap::new(),
            owned_build_for:       HashSet::new(),
            callee_vals:           Vec::new(),
            addr_local_cands:      HashMap::new(),
            cursor_cands:          HashMap::new(),
            view_cands:            HashMap::new(),
            str_views:             HashMap::new(),
            tagged_views:          HashMap::new(),
            addr_list_cands:       HashMap::new(),
            owned_dict_cands:      HashMap::new(),
            owned_dicts:           HashMap::new(),
            tuple_local_cands:     HashMap::new(),
            tuple_locals:          HashMap::new(),
            bytes_view_cands:      HashSet::new(),
            bytes_views:           HashMap::new(),
            fn_alias_cands:        HashMap::new(),
            fn_cached_lets:        HashSet::new(),
            fn_aliases:            HashMap::new(),
            fn_alias_keep:         Vec::new(),
            str_local_cands:       HashSet::new(),
            str_slots:             HashMap::new(),
            dict_addr_cands:       HashSet::new(),
            dict_addr_uses:        HashMap::new(),
            dict_addrs:            HashMap::new(),
            char_views:            HashMap::new(),
            str_ret_fns:           HashSet::new(),
            str_ret:               false,
            str_call_slot:         None,
            tup_ret_fns:           HashMap::new(),
            tup_ret:               None,
            tup_call_out:          None,
            addr_lists:            HashMap::new(),
            addr_list_vals:        HashMap::new(),
            addr_locals:           HashMap::new(),
            addr_param_blocks:     HashMap::new(),
            mut_param_blocks:      HashSet::new(),
            mut_addr_params:       HashSet::new(),
            addr_local_children:   HashMap::new(),
            child_block_slots:     HashMap::new(),
            freeze_hook_classes:   HashSet::new(),
            addr_params:           HashMap::new(),
            owned_ret_fns:         HashMap::new(),
            own_ret:               None,
            own_call:              None,
            method_arg_blocks:     None,
            copy_hook_classes:     HashSet::new(),
            read_checked_blocks:   HashSet::new(),
            fresh_unshared_classes: HashSet::new(),
            known_num:             HashMap::new(),
            declared_log:          Vec::new(),
            sound_locals:          HashMap::new(),
            flat_list_params:      HashMap::new(),
            let_fn_params:         HashSet::new(),
            fn_typed_ptr_cache:    HashMap::new(),
            typed_mode:            false,
            typed_failed:          false,
            typed_ok:              HashSet::new(),
            typed_sigs:            HashMap::new(),
            annotations,
            name_to_slot:          HashMap::new(),
            locals_by_slot:        Vec::new(),
            slot_reads:            0,
            fast_mode:             false,
            fast_failed:           false,
            fast_flattened:        HashSet::new(),
            discarded_fast:        HashSet::new(),
            attr_stats:            AttrResolutionStats::default(),
            expr_stats:            HandleFallbackStats::default(),
            ident_stats:           IdentHandleStats::default(),
            raw_classes:           HashMap::new(),
            slot_classes:          HashMap::new(),
            class_descs:           Default::default(),
            rebinds:               Default::default(),
            toplevel_names:        Default::default(),
            direct_descs:          HashMap::new(),
            ip_vars:               HashMap::new(),
            ap_vars:               HashMap::new(),
            fp_vars:               HashMap::new(),
            slot_fields:           Default::default(),
            in_init:               false,
            trait_fallback:        None,
            blk_sigs:              HashMap::new(),
            blk_ok:                HashSet::new(),
            blk_evicted:           HashSet::new(),
            blk_mode:              false,
            blk_failed:            false,
            blk_self:              None,
            blk_self_mut:          false,
            blk_reqs:              HashMap::new(),
            blk_reqs_found:        HashMap::new(),
            blk_cur_reqs:          Vec::new(),
            loop_fuse_slot:        None,
            discarded_func:        None,
            owned_test:            false,
            owned_scopes:          Vec::new(),
            loop_owned_depth:      Vec::new(),
            pre_lists:             HashMap::new(),
            pre_found:             HashMap::new(),
            arg_blk_params:        HashMap::new(),
            arg_blk_found:         HashMap::new(),
            self_block_fns:        HashSet::new(),
            pinned_safe:           std::rc::Rc::new(HashSet::new()),
            zero_self_fns:         HashSet::new(),
            zero_self_evicted:     HashSet::new(),
            self_zero:             false,
            self_h_regs:           HashSet::new(),
            self_copy_tmp:         None,
            hoisted_texts:         HashMap::new(),
        }
    }

    /// 引数・レシーバの式が `mut` の値か（VM の `arg_is_mutable` と同じ規則・D-8・native_object_access_plan.md 1-5）。
    /// `let` で束縛された名前だけが `false`（共有）。表に無い名前（グローバル等）・属性・一時値は保守的に
    /// `true`（複製する。結果は変わらず、複製が多いだけ）。
    /// ⚠ VM はモジュール最上位の `let` も共有する（`toplevel_mut`）が、ここは最上位の表を持たないので複製する。
    pub(super) fn operand_is_mutable(&self, e: &Expr) -> bool {
        // VM の `arg_is_mutable` と同じ: 型検査が不変と証明した経路は複製しない（copy_alloc_speed_plan.md 3-3）
        if e.node_id().is_some_and(|id| self.annotations.is_immutable_path(id)) {
            return false;
        }
        match e {
            Expr::Ident { name, .. } => self.binding_mut.get(name.as_str()).copied().unwrap_or(true),
            _ => true,
        }
    }

    /// 名前によるメソッド呼び出しの `mut_mask`（`CB_CALL_METHOD_IC` など）: bit 0 = レシーバ、bit i+1 = 引数 i が `mut` の値か。
    /// ⚠ 31 個目より後の引数は保守的に `mut`（呼ばれる側の `mask_arg_is_mut` も同じ解釈）。
    pub(super) fn method_mut_mask(&self, object: &Expr, args: &[CallArg]) -> u32 {
        let mut mask = u32::from(self.operand_is_mutable(object));
        for (i, a) in args.iter().enumerate().take(31) {
            if self.operand_is_mutable(a.expr()) {
                mask |= 1 << (i + 1);
            }
        }
        mask
    }

    /// 引数のハンドルのうち「作りたての値を積んだばかりのスロット」（`fresh_regs`）のフラグ（bit i+1 = 引数 i・2-4）。0 でなければ
    /// 直後の `CB_CONSTRUCT_IC` / `CB_CALL_METHOD_IC` / `CB_CALL_FN_CHECKED` / `CB_MAKE_DICT(_OF)` の前に `CB_SET_FRESH` で渡す（コールバックはスロットから値を取り出す）。
    /// ⚠ フラグを付けたレジスタは、その呼び出しの引数としてしか使わないこと（スロットは空になる）。
    pub(super) fn emit_fresh_mask(&mut self, handles: &[String]) {
        let mask = self.fresh_mask(handles);
        if mask != 0 {
            self.call_cb(CB_SET_FRESH, &[format!("i32 {mask}")]);
        }
    }

    /// メソッドの呼び出しの [`Self::emit_fresh_mask`]。レシーバ `oh` のフラグ（bit 0）も渡す（取り出すのは Python のオブジェクトだけ・5-4）。
    pub(super) fn emit_call_fresh_mask(&mut self, oh: &str, handles: &[String]) {
        let mask = self.fresh_mask(handles) | u32::from(self.recv_fresh(oh));
        if mask != 0 {
            self.call_cb(CB_SET_FRESH, &[format!("i32 {mask}")]);
        }
    }

    /// 属性・要素への代入の前に、レシーバ `oh` のフラグだけを渡す（同）。
    pub(super) fn emit_recv_fresh(&mut self, oh: &str) {
        if self.recv_fresh(oh) {
            self.call_cb(CB_SET_FRESH, &["i32 1".to_string()]);
        }
    }

    /// レシーバ `oh` がこのハンドルだけの指すスロットか。Python のモジュールを使わないモジュールでは、フラグを出さない。
    fn recv_fresh(&self, oh: &str) -> bool {
        !self.py_names.is_empty() && self.fresh_regs.contains(oh)
    }

    /// 式 `e` の値が必ず Python のオブジェクトか（`import[py]` で束縛した名前か、静的な型）。
    pub(super) fn python_value(&self, e: &Expr) -> bool {
        ident_name(e).is_some_and(|n| self.py_names.contains(n) && !self.is_local(n))
            || self.static_type(e).is_some_and(|t| self.python_type(t))
            || self.declared_ty(e).is_some_and(|t| self.python_type(&t))
    }

    /// 型検査が型を付けない式の型: メソッドの本体の `self.f` はフィールドの宣言、Arrow の `list` / `dict` の要素（`xs[i]`・`self.d["a"]`）は容器の
    /// 型から決める。注釈に書いたままの名前（`m.Node`）を持つので、[`Self::python_type`] で見る。
    fn declared_ty(&self, e: &Expr) -> Option<crate::type_check::InferredType> {
        use crate::type_check::InferredType as T;
        match e {
            Expr::Ident { .. } => self.static_type(e).cloned(),
            Expr::Attr { object, attr, .. } if ident_name(object) == Some("self") => {
                let fields = self.all_class_fields.get(self.current_class.as_ref()?)?;
                T::from_ann(&fields.iter().find(|(n, _)| n == attr)?.1)
            }
            Expr::Subscript { object, index, .. } if !matches!(**index, Expr::Slice { .. }) => match self.static_type(object).cloned().or_else(|| self.declared_ty(object))? {
                T::ListOf(t) | T::DictOf(_, t) => Some(*t),
                _ => None,
            },
            _ => None,
        }
    }

    /// 型 `t` の値が必ず Python のオブジェクトか。注釈に書いたままの名前（`m.Node` の `m`・`from m import[py] Node` の `Node` が `import[py]` の
    /// 名前）も見る。
    fn python_type(&self, t: &crate::type_check::InferredType) -> bool {
        use crate::type_check::InferredType as T;
        match t {
            T::NamedInstance(n) | T::GenericInstance { name: n, .. } => {
                self.py_names.contains(n.split('.').next().unwrap_or(n)) || self.annotations.is_python_type(t)
            }
            _ => self.annotations.is_python_type(t),
        }
    }

    /// 式 `e` の結果のハンドルが、必ず積んだばかりの自分だけのスロットか（`fresh_regs`）: Python のオブジェクトの呼び出し・属性・添字の結果は、
    /// インタープリターが実行していつも新しいスロットに積む。
    ///
    /// 例: `rc.make()` / `df["a"]` / `np.zeros(3)`
    /// ⚠ 名前（大域変数の読み出し）は [`Self::python_global`]。コンパイル済みの関数の結果は入れない（引数のハンドルをそのまま返しうる）
    pub(super) fn python_result(&self, e: &Expr) -> bool {
        if self.py_names.is_empty() {
            return false;
        }
        match e {
            Expr::Call { func, .. } => match func.as_ref() {
                Expr::Attr { object, .. } => self.python_value(object),
                f => self.python_value(f),
            },
            // Arrow の `list` の要素・インスタンスのフィールド（`xs[0]`・`self.df`）も、読むたびに新しいスロットに積む
            Expr::Attr { object, .. } | Expr::Subscript { object, .. } => self.python_value(object) || self.python_value(e),
            _ => false,
        }
    }

    /// 大域変数 `e` の読み出しが Python のオブジェクトでありうるか（静的な型が Python のものか、決まらない）。`import[py]` で束縛した名前（モジュール・
    /// 関数・クラス）は入れない: 参照の数を見られることがなく、呼び出しのたびにフラグを渡す分だけ遅くなる。
    pub(super) fn python_global(&self, e: &Expr) -> bool {
        use crate::type_check::InferredType as T;
        !self.py_names.is_empty()
            && !ident_name(e).is_some_and(|n| self.py_names.contains(n))
            && match self.static_type(e) {
                None | Some(T::Any | T::Unresolved) => true,
                Some(t) => self.python_type(t),
            }
    }

    /// 関数の値 `func` が必ず Python のものか（`from m import[py] f` の `f`・`m.Class` の値）。
    pub(super) fn python_callee(&self, func: &Expr) -> bool {
        self.python_value(func)
    }

    /// `handles` のうち作りたての値のフラグ（bit i+1 = `handles[i]`）。
    fn fresh_mask(&self, handles: &[String]) -> u32 {
        handles.iter().enumerate().take(31).filter(|(_, h)| self.fresh_regs.contains(*h)).fold(0, |m, (i, _)| m | 1 << (i + 1))
    }

    /// クラスの生成（評価済みの引数 `arg_exprs`）。数の引数はボックスに入れない（`CB_CONSTRUCT_ARGS`・speed_plan.md 2-6）。
    /// 引数に生成の結果（`built_regs`）があれば、そのフラグも渡す（`CB_CONSTRUCT_ARGS_BUILT`・object_memory_plan.md 3-1 の ⅳ の ①）。
    pub(super) fn emit_construct_args(&mut self, cell: String, class: &str, arg_exprs: &[(String, Ty)], mut_mask: u32) -> String {
        let name = self.str_const(class.as_bytes());
        let n = arg_exprs.len();
        let (arr, fresh, built) = self.spill_args(arg_exprs);
        let mut args = vec![
            cell, name, format!("i32 {}", class.len()), arr, format!("i32 {n}"), format!("i32 {}", mut_mask as i32), format!("i32 {}", fresh as i32),
        ];
        if built == 0 {
            return self.call_cb(CB_CONSTRUCT_ARGS, &args);
        }
        args.push(format!("i32 {}", built as i32));
        self.call_cb(CB_CONSTRUCT_ARGS_BUILT, &args)
    }

    /// 値の配列（`[n x { i64, i64 }]`・`ArArg`）をスタックに作り、その引数と作りたてのフラグ（bit i+1 = 値 i）・生成の結果のフラグ
    /// （bit i = 値 i・`built_regs`）を返す。数はボックスに入れない。生成の結果のフラグだけが立つ値は、代入が書き換える変数の今の値
    /// （`overwritten_args.rs`）。
    pub(super) fn spill_args(&mut self, vals: &[(String, Ty)]) -> (String, u32, u32) {
        self.spill_args_with(vals, false)
    }

    /// [`Self::spill_args`] で、ポインタで持つ `list` のローカルのブロックのポインタ（`addr_list_vals`・3-7 の ③）を種類 3（借りたブロックのポインタ）のまま
    /// 並べる。受けるのは `CB_INIT_SLOTS(_AT)` だけ（`init_slots_of`）。
    pub(super) fn spill_args_by_addr(&mut self, vals: &[(String, Ty)]) -> (String, u32, u32) {
        self.spill_args_with(vals, true)
    }

    fn spill_args_with(&mut self, vals: &[(String, Ty)], by_addr: bool) -> (String, u32, u32) {
        let n = vals.len();
        // ボックスに入れる値（真偽値・ハンドル）を先に用意する（数は入れない）
        let words: Vec<(i64, String)> = vals
            .iter()
            .map(|(v, vt)| match (vt, self.addr_list_vals.get(v).cloned()) {
                (Ty::Int, _) => (1, v.clone()),
                (Ty::Float, _) => {
                    let bits = self.fresh_reg();
                    self.ec(&format!("{bits} = bitcast double {v} to i64"));
                    (2, bits)
                }
                (Ty::Handle, Some(_)) if by_addr => {
                    let a = self.fresh_reg();
                    self.ec(&format!("{a} = ptrtoint ptr {v} to i64"));
                    (3, a)
                }
                // ハンドルを受ける経路は、ブロックのポインタからハンドルを作る（安全網と同じ・ブロックが空ならハンドル 0）
                (Ty::Handle, Some(l)) => (0, self.addr_list_block_handle(v, &l)),
                // 書き換えるフィールドの今の値（`overwritten_args.rs`）
                (Ty::Handle, None) if self.overwritten.is_field_arg(v) => (4, v.clone()),
                (Ty::Bool, _) | (Ty::Handle, None) => (0, self.to_handle(v, *vt)),
            })
            .collect();
        let fresh = words
            .iter()
            .enumerate()
            .take(31)
            .filter(|(_, (kind, v))| *kind == 4 || *kind == 0 && self.fresh_regs.contains(v))
            .fold(0u32, |m, (i, _)| m | 1 << (i + 1));
        let built = words
            .iter()
            .enumerate()
            .take(31)
            .filter(|(_, (kind, v))| *kind == 0 && (self.built_regs.contains(v) || self.overwritten.is_holder(v)))
            .fold(self.overwritten_mask(&words), |m, (i, _)| m | 1 << i);
        let arr = if n == 0 {
            "ptr null".to_string()
        } else {
            let arr = format!("%_cargs{}", self.reg);
            self.reg += 1;
            self.ea(&format!("{arr} = alloca [{n} x {{ i64, i64 }}], align 8"));
            for (i, (kind, v)) in words.iter().enumerate() {
                for (j, field) in [kind.to_string(), v.clone()].iter().enumerate() {
                    let ep = self.fresh_reg();
                    self.ec(&format!("{ep} = getelementptr inbounds [{n} x {{ i64, i64 }}], ptr {arr}, i32 0, i32 {i}, i32 {j}"));
                    self.ec(&format!("store i64 {field}, ptr {ep}"));
                }
            }
            format!("ptr {arr}")
        };
        (arr, fresh, built)
    }

    /// 列のリテラル（`CB_MAKE_SEQ`・speed_plan.md 2-26・2-22）。種類は 0 = リスト・1 = タプル・2 = set。要素が全部数のリテラルなら、配列は
    /// DLL の定数にする。
    /// 列のリテラル（`kind`: 0 = リスト・1 = タプル・2 = set）。`elem` はリストの配列の種類（型検査が書いた `ElemKindCell`・
    /// object_memory_plan.md 3-1 の ⅲ の ②。タプル・set は `Val`）。
    pub(super) fn gen_seq_literal(&mut self, kind: i32, elem: crate::ast::ListElemKind, items: &[&Expr]) -> String {
        let consts: Option<Vec<(i64, i64)>> = items
            .iter()
            .map(|e| match e {
                Expr::Int(n) => Some((1, *n)),
                Expr::Float(f) => Some((2, f.to_bits() as i64)),
                _ => None,
            })
            .collect();
        let (arr, fresh) = match consts.filter(|c| !c.is_empty()) {
            Some(c) => {
                let name = format!("@_seq{}", self.ic_ctr);
                self.ic_ctr += 1;
                let vals: Vec<String> = c.iter().map(|(k, a)| format!("{{ i64, i64 }} {{ i64 {k}, i64 {a} }}")).collect();
                self.str_globals.push_str(&format!(
                    "{name} = private unnamed_addr constant [{} x {{ i64, i64 }}] [{}], align 8\n",
                    c.len(),
                    vals.join(", ")
                ));
                (format!("ptr {name}"), 0)
            }
            None => {
                let vals: Vec<(String, Ty)> = items.iter().map(|e| self.gen_expr(e)).collect();
                self.mark_overwritten_item(items, &vals);
                let plain = items.iter().zip(&vals).all(|(e, (_, vt))| *vt != Ty::Handle || self.sound_plain(e));
                let h = self.make_seq(kind, elem, &vals);
                if plain && kind != 2 {
                    self.plain_seqs.insert(h.clone());
                }
                return h;
            }
        };
        let h = self.call_make_seq(kind, elem, arr, items.len(), fresh);
        if kind != 2 {
            self.plain_seqs.insert(h.clone());
        }
        h
    }

    /// 評価済みの値から列を作る（`elem` は [`Self::gen_seq_literal`] と同じ）。
    pub(super) fn make_seq(&mut self, kind: i32, elem: crate::ast::ListElemKind, vals: &[(String, Ty)]) -> String {
        let (arr, fresh, _) = self.spill_args(vals);
        self.call_make_seq(kind, elem, arr, vals.len(), fresh as i32)
    }

    /// 型検査が書いた配列の種類 `elem` の、空のリスト（内包・`loop_yield` の蓄積先・3-1 の ⅲ の ②）。
    pub(super) fn empty_list_of(&mut self, elem: crate::ast::ListElemKind) -> String {
        if elem == crate::ast::ListElemKind::Val {
            return self.call_cb(CB_MAKE_LIST, &["ptr null".to_string(), "i32 0".to_string()]);
        }
        self.call_make_seq(0, elem, "ptr null".to_string(), 0, 0)
    }

    /// `make_seq` / `make_seq_of` の呼び出し。リストで配列の種類が `Val` でなければ `make_seq_of` で、作った後にその種類へ詰める。
    fn call_make_seq(&mut self, kind: i32, elem: crate::ast::ListElemKind, arr: String, n: usize, fresh: i32) -> String {
        let mut args = vec![format!("i32 {kind}"), arr, format!("i32 {n}"), format!("i32 {fresh}")];
        if kind == 0 && elem != crate::ast::ListElemKind::Val {
            args.push(format!("i32 {}", elem as u8));
            return self.call_cb(CB_MAKE_SEQ_OF, &args);
        }
        self.call_cb(CB_MAKE_SEQ, &args)
    }

    /// レシーバの無い呼び出し（生成・5-1）の `mut_mask`: bit i+1 = 引数 i が `mut` の値か（bit 0 は使わない）。
    pub(super) fn method_mut_mask_args(&self, args: &[CallArg]) -> u32 {
        let mut mask = 0u32;
        for (i, a) in args.iter().enumerate().take(31) {
            if self.operand_is_mutable(a.expr()) {
                mask |= 1 << (i + 1);
            }
        }
        mask
    }

    /// 呼ばれた側が `let` で受ける値を、渡す値が `mut` のときだけ複製する（D-8・1-5）。
    /// `is_self`: `let self` は `deep_copy_value`（VM も `self` には `__copy__` を呼ばない）、仮引数は `copy_value`
    /// （`__copy__` があればそれ）。`int` / `float` の生値・`mut` で受ける側・`let` の値はそのまま渡す。
    pub(super) fn copy_for_let(
        &mut self,
        h: &str,
        vt: Ty,
        operand: &Expr,
        callee_mutable: bool,
        is_self: bool,
        callee: &str,
        disjoint: bool,
    ) -> String {
        self.copy_for_let_with_block(h, vt, operand, callee_mutable, is_self, callee, disjoint, None).0
    }

    /// [`Self::copy_for_let`] に、`let self` のレシーバのブロック `recv_blk`（呼ぶ側が表で確かめた `h` のブロック・実行時に空でありうる）を足したもの
    /// （object_memory_plan.md 3-24 の ⅱ）。戻り値の 2 つ目は、呼ばれる側へ渡すブロック（結果のハンドルのブロックか空）: 写しうる経路を出したときだけ
    /// `Some`（ほかは呼ぶ側が今までどおり決める）。
    ///
    /// 写しうる経路で、セルが「写す」（2）と覚えていてブロックが空でなければ、レシーバをポインタのままコピー（実行時の表の `CB_COPY_LET_SELF`・
    /// `CB_BORROW_OR_COPY` の `let self` のコピーと同じ `deep_copy_value`）、コピーをアリーナへ移して（`CB_OBJ_GIVE_HANDLE`・呼び出しの後の
    /// 巻き戻しが捨てる）、コピーのブロックを渡す。⚠ 以前はコピーをハンドルだけで渡し、呼ばれた側が入口で `CB_INST_BLOCK` を呼んでいた。
    /// コピーのクラスは元と同じなので、確かめたブロックのコピーは確かめなくてよい。ほか（セルがまだ・エラーが積まれていた）は今までのコールバック。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn copy_for_let_with_block(
        &mut self,
        h: &str,
        vt: Ty,
        operand: &Expr,
        callee_mutable: bool,
        is_self: bool,
        callee: &str,
        disjoint: bool,
        recv_blk: Option<&str>,
    ) -> (String, Option<String>) {
        if callee_mutable || vt != Ty::Handle || !self.operand_is_mutable(operand) {
            return (h.to_string(), None);
        }
        // 複製の前に保存点を取り、呼び出しの後で巻き戻す（1-15）。⚠ 取らないと複製がいちばん外の呼び出しが
        // 終わるまでアリーナに残り、ループの中の呼び出しでは反復の数だけ溜まった（`let self` の深いコピーで 1 GB 超）。
        // 呼ばれた側が値を積まないなら、保存点は複製しうる経路（下の `note_lazy_save`）でだけ取る（7-12・`CallSave::Lazy`）。
        if self.pending_save.is_none() {
            // ハンドルを返す呼び出しの巻き戻しをループに任せるなら（`call_impl` の `deferred` と同じ条件）、複製もループが捨てる。
            // この関数が積む関数なら、積まない関数の呼び出しの複製もループに任せる（3-14 の ⅷ・`loop_takes_copies`）
            let numeric_ret = self.fn_sigs.get(callee).is_some_and(|s| matches!(s.ret, Ty::Int | Ty::Float));
            let callee_pushes = self.pushing_fns.contains(callee);
            self.pending_save = Some(if (!numeric_ret && self.loop_rewinds_calls(callee)) || (!callee_pushes && self.loop_takes_copies()) {
                CallSave::Loop
            } else if callee_pushes || self.terminated {
                CallSave::Taken(self.call_cb(CB_ARENA_SAVE, &[]))
            } else {
                let slot = self.fresh_reg();
                self.ea(&format!("{slot} = alloca i64, align 8"));
                self.ec(&format!("store i64 -1, ptr {slot}"));
                CallSave::Lazy(slot)
            });
        }
        // 作りたての値を積んだばかりのスロット（`fresh_regs`）は、誰とも共有していなければ複製しない（2-4・`ar_copy_fresh`）
        if self.fresh_regs.contains(h) {
            return (self.call_copy_cb(CB_COPY_FRESH, h, &[format!("i64 {h}"), format!("i32 {}", i32::from(is_self))]), None);
        }
        // 呼ぶ関数が読むだけなら複製しない（4-4・`ar_borrow_or_copy`）。読むだけかは実行時に、プログラム全体の
        // 判定（`Interpreter::readonly_fns`）を呼ぶ関数の名前で引く（箇所ごとのセルに覚える）。そうでなければ
        // コールバックの中で今までの複製（`let self` は `deep_copy_value`・仮引数は `copy_value`）をする。
        let name = self.callee_fn_name(callee).to_string();
        let name_ptr = self.str_const(name.as_bytes());
        let cell = self.ic_cell();
        // 種類: 1 = `let self`・2 = レシーバやほかの引数と重ならない `let` 仮引数（4-6）・0 = ほかの `let` 仮引数
        let kind = if is_self { 1 } else if disjoint { 2 } else { 0 };
        // 7-7: セルが「読むだけ」（1）と覚えていて、走っているタスクが無く、（仮引数なら）`__copy__` を持つクラスが 1 つも
        // 無ければ、コールバックを呼ばずに同じハンドルを使う（コールバックと同じ判定・値を見ないので `__copy__` のフラグは
        // プロセス全体で見る）。ほかは今までどおりコールバックが判定し、必要なら複製する（セルを埋めるのもこちら）。
        if self.terminated {
            return (self.call_copy_cb(CB_BORROW_OR_COPY, h, &[
                format!("i64 {h}"), format!("i32 {kind}"), name_ptr, format!("i32 {}", name.len()), cell,
            ]), None);
        }
        let (bchk, bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let cell_ref = cell.trim_start_matches("ptr ").to_string();
        let known = self.fresh_reg();
        self.ec(&format!("{known} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
        let is_ro = self.fresh_reg();
        self.ec(&format!("{is_ro} = icmp eq i64 {known}, 1"));
        self.br_cond(&is_ro, &bchk, &bslow);
        self.start_block(&bchk);
        let lt = self.load_cb_data("i64", CB_LIVE_TASKS);
        let no_tasks = self.fresh_reg();
        self.ec(&format!("{no_tasks} = icmp eq i64 {lt}, 0"));
        let ok = if is_self {
            no_tasks
        } else {
            let ch = self.load_cb_data("i8", CB_COPY_HOOKS);
            let no_hooks = self.fresh_reg();
            self.ec(&format!("{no_hooks} = icmp eq i8 {ch}, 0"));
            let both = self.fresh_reg();
            self.ec(&format!("{both} = and i1 {no_tasks}, {no_hooks}"));
            both
        };
        self.br_cond(&ok, &bfast, &bslow);
        self.start_block(&bfast);
        self.br(&bdone);
        self.start_block(&bslow);
        let cb_args = [format!("i64 {h}"), format!("i32 {kind}"), name_ptr, format!("i32 {}", name.len()), cell];
        let Some(rb) = recv_blk.filter(|_| is_self) else {
            let copied = self.call_copy_cb(CB_BORROW_OR_COPY, h, &cb_args);
            let bslow = self.cur_blk.clone();
            self.br(&bdone);
            self.start_block(&bdone);
            let r = self.fresh_reg();
            self.ec(&format!("{r} = phi i64 [ {h}, %{bfast} ], [ {copied}, %{bslow} ]"));
            return (r, None);
        };
        // 3-24 の ⅱ: セルが「写す」と覚えていてブロックがあれば、ポインタのまま写す。保存点は両方の経路の前で 1 回だけ取る
        // 3-24 の ⅹⅵ: 呼ばれる側が `self` のハンドル 0 を受け取れる（`zero_self_fns`）なら、コピーはアリーナへ移さずに一時領域で持ち、
        // ハンドル 0 とコピーのブロックを渡して、呼んだ後で放す（呼ぶ側が `self_copy_tmp` を放す）。ポインタの経路は積まないので、保存点は
        // コールバックの経路でだけ取る
        let zero = self.zero_self_fns.contains(callee);
        if !zero {
            self.note_lazy_save();
        }
        let tmp = zero.then(|| self.new_temp_owned_slot(super::owned::ObjTy::Instance(String::new())));
        let (baddr, bgive, bcb) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let is_copy = self.fresh_reg();
        self.ec(&format!("{is_copy} = icmp eq i64 {known}, 2"));
        let has_blk = self.fresh_reg();
        self.ec(&format!("{has_blk} = icmp ne ptr {rb}, null"));
        let by_addr = self.fresh_reg();
        self.ec(&format!("{by_addr} = and i1 {is_copy}, {has_blk}"));
        self.br_cond(&by_addr, &baddr, &bcb);
        self.start_block(&baddr);
        let p2 = self.call_cb(CB_COPY_LET_SELF, &[format!("ptr {rb}")]);
        let p2_ok = self.fresh_reg();
        self.ec(&format!("{p2_ok} = icmp ne ptr {p2}, null"));
        self.br_cond(&p2_ok, &bgive, &bcb);
        self.start_block(&bgive);
        // コピーはアリーナへ移す: `call_copy_cb` と同じく、呼び出しの後の巻き戻しが捨てるので積む箇所に数えない（ループに任せる
        // ときは数え、この経路は必ず写すので「この反復で積んだ」のフラグを立てる）
        let h2 = if let Some(t) = &tmp {
            self.ec(&format!("store ptr {p2}, ptr {t}"));
            "0".to_string()
        } else if matches!(self.pending_save, Some(CallSave::Loop)) {
            self.unmarked_push = true;
            let r = self.call_cb(CB_OBJ_GIVE_HANDLE, &[format!("ptr {p2}"), format!("i32 {}", crate::interpreter::value::owned_addr::HeapKind::Instance.code())]);
            self.note_pushed_if("true");
            r
        } else {
            let before = self.push_sites;
            let r = self.call_cb(CB_OBJ_GIVE_HANDLE, &[format!("ptr {p2}"), format!("i32 {}", crate::interpreter::value::owned_addr::HeapKind::Instance.code())]);
            self.push_sites = before;
            r
        };
        let bgive_end = self.cur_blk.clone();
        self.br(&bdone);
        self.start_block(&bcb);
        let copied = match zero {
            true => self.call_copy_cb(CB_BORROW_OR_COPY, h, &cb_args),
            false => self.call_copy_cb_saved(CB_BORROW_OR_COPY, h, &cb_args),
        };
        self.self_copy_tmp = tmp;
        // 写さなかった（同じハンドル）なら元のブロック、写したなら空（呼ばれた側が取る）
        let same = self.fresh_reg();
        self.ec(&format!("{same} = icmp eq i64 {copied}, {h}"));
        let cb_blk = self.fresh_reg();
        self.ec(&format!("{cb_blk} = select i1 {same}, ptr {rb}, ptr null"));
        let bcb_end = self.cur_blk.clone();
        self.br(&bdone);
        self.start_block(&bdone);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi i64 [ {h}, %{bfast} ], [ {h2}, %{bgive_end} ], [ {copied}, %{bcb_end} ]"));
        let blk = self.fresh_reg();
        self.ec(&format!("{blk} = phi ptr [ {rb}, %{bfast} ], [ {p2}, %{bgive_end} ], [ {cb_blk}, %{bcb_end} ]"));
        (r, Some(blk))
    }

    /// [`Self::copy_for_let`] の、`let` で受ける値を写しうるコールバック（`CB_COPY_FRESH` / `CB_BORROW_OR_COPY`）を、組み立て中の
    /// 呼び出しの保存点を取ってから呼ぶ。写した値は、この呼び出しの後の巻き戻し（[`Self::rewind_after_call`]・どの経路でも呼ぶ）が
    /// 必ず捨てるので、アリーナへ積む箇所（`push_sites`）に数えない（call_speed_plan.md 7-4）。⚠ 数えると、`let self` のメソッドを
    /// 呼ぶループが、コピーの経路を通らない反復でも反復の終わりに `CB_COMPACT_MANY` を呼び（1 反復 11 ns の 22%）、呼ぶ関数も「積む関数」
    /// （`pushing_fns`）になって、その呼び出しの前後で保存点を取っていた。
    /// ⚠ `CallSave::Loop` では呼び出しの後に巻き戻さず、ループが捨てるので、積む箇所に数える（数えないとループが巻き戻さない）。
    ///   ループの「この反復で積んだ」のフラグは、写したとき（結果が渡した値 `h` と違うとき）だけ立てる（3-14 の ⅷ・読むだけの関数へ
    ///   渡した反復は巻き戻さない）。
    fn call_copy_cb(&mut self, field: usize, h: &str, args: &[String]) -> String {
        self.note_lazy_save();
        self.call_copy_cb_saved(field, h, args)
    }

    /// [`Self::call_copy_cb`] の、保存点を取った後の部分（呼ぶ側が先に `note_lazy_save` を済ませた経路・3-24 の ⅱ）。
    fn call_copy_cb_saved(&mut self, field: usize, h: &str, args: &[String]) -> String {
        debug_assert!(self.pending_save.is_some(), "a let copy outside a call that rewinds after it");
        if matches!(self.pending_save, Some(CallSave::Loop)) {
            self.unmarked_push = true;
            let r = self.call_cb(field, args);
            if !self.terminated {
                let copied = self.fresh_reg();
                self.ec(&format!("{copied} = icmp ne i64 {r}, {h}"));
                self.note_pushed_if(&copied);
            }
            return r;
        }
        let before = self.push_sites;
        let r = self.call_cb(field, args);
        self.push_sites = before;
        r
    }

    /// `func` が値を使わない呼び出し（式の文のいちばん外の呼び出し）の `func` か（7-17・`discarded_func`）。
    pub(super) fn call_value_discarded(&self, func: &Expr) -> bool {
        self.discarded_func == Some(func as *const Expr)
    }

    /// 低速パス（直接の経路から外れたときの従来の経路）の始まり（copy_alloc_speed_plan.md 7-17）: 保存点を取り、そこまでに数えた
    /// 積む箇所の数を覚える。[`Self::end_fallback_region`] で巻き戻し、経路の中の積む箇所を数えない（関数が値を積まない関数の
    /// ままになり、呼ぶ側が前後で巻き戻さなくて済む）。⚠ 経路の結果は生の `int` / `float` か、使わない値であること（ハンドルの
    /// 結果は巻き戻すと消える）。到達しない位置・typed / ポインタで呼ぶ変種の中では何もしない（`None`）。
    pub(super) fn begin_fallback_region(&mut self) -> Option<FallbackRegion> {
        if self.terminated || self.typed_mode || self.blk_mode {
            return None;
        }
        let pushes = self.push_sites;
        let log_len = self.handle_store_log.len();
        let save = self.call_cb(CB_ARENA_SAVE, &[]);
        Some(FallbackRegion { save, pushes, log_len })
    }

    /// [`Self::begin_fallback_region`] の終わり: 保存点まで巻き戻し（残す値は無い）、経路の中の積む箇所を数えなかったことにする。
    /// 経路がローカル変数へハンドルを書いた（`handle_store_log` が伸びた）・経路の終わりへ届かない（`return` など）ときは何もせず、
    /// 積む箇所はそのまま数える（巻き戻すと変数の値が消える・巻き戻しを出せない）。
    pub(super) fn end_fallback_region(&mut self, region: Option<FallbackRegion>) {
        let Some(r) = region else { return };
        if self.terminated || self.handle_store_log.len() != r.log_len {
            return;
        }
        self.call_cb(CB_ARENA_COMPACT, &["i64 0".to_string(), format!("i64 {}", r.save)]);
        self.push_sites = r.pushes;
    }

    /// 例外の処理の経路（`except` の照合と本体・`finally` の例外の経路）の始まり（speed_plan.md 2-23）: 保存点を取り、そこまでに数えた
    /// 積む箇所の数を覚える。例外のハンドルを積むので、巻き戻さなければ、投げないループの反復ごとの巻き戻しまで要るようになる。
    pub(super) fn begin_handler_region(&mut self) -> HandlerRegion {
        let save = self.call_cb(CB_ARENA_SAVE, &[]);
        HandlerRegion {
            save,
            pushes: self.push_sites,
            log_len: self.handle_store_log.len(),
            decl_len: self.declared_log.len(),
            escapes: self.escape_sites,
            exact: true,
        }
    }

    /// 経路から抜ける所（本体の終わり・送出し直す前）: 保存点まで巻き戻す。経路の中で、外の変数へハンドルを書いていたら、その値が
    /// 消えるので巻き戻さない（経路の中で積む箇所は、そのまま数える）。
    pub(super) fn rewind_handler(&mut self, r: &mut HandlerRegion) {
        let declared: HashSet<&String> = self.declared_log[r.decl_len..].iter().collect();
        if !self.handle_store_log[r.log_len..].iter().all(|s| declared.contains(s)) {
            r.exact = false;
        } else if !self.terminated {
            self.call_cb(CB_ARENA_COMPACT, &["i64 0".to_string(), format!("i64 {}", r.save)]);
        }
    }

    /// 経路の終わり: 途中から抜ける経路も無く、どの終わりでも巻き戻したなら、経路の中で積む箇所を数えなかったことにする。
    pub(super) fn end_handler_region(&mut self, r: HandlerRegion) {
        if r.exact && self.escape_sites == r.escapes {
            self.push_sites = r.pushes;
        }
    }

    /// コールバックの表のエントリ `field` にあるデータのポインタから、型 `ty` の値を原子的に読む（7-7・`CB_LIVE_TASKS` など）。ポインタは
    /// `ar_init_runtime` が写したモジュールの大域から読み、表は引かない（[`super::RT_DATA_GLOBALS`]・object_memory_plan.md 3-22 の ⅱ）。
    pub(super) fn load_cb_data(&mut self, ty: &str, field: usize) -> String {
        let p = self.fresh_reg();
        match super::RT_DATA_GLOBALS.iter().find(|(f, _)| *f == field) {
            Some((_, global)) => self.ec(&format!("{p} = load ptr, ptr {global}, align 8")),
            None => {
                let (table_ty, table, idx) = super::cb_gep(field);
                let cb = self.fresh_reg();
                self.ec(&format!("{cb} = load ptr, ptr {table}"));
                let fp = self.fresh_reg();
                self.ec(&format!("{fp} = getelementptr inbounds {table_ty}, ptr {cb}, i32 0, i32 {idx}"));
                self.ec(&format!("{p} = load ptr, ptr {fp}"));
            }
        }
        let v = self.fresh_reg();
        let align = if ty == "i64" { 8 } else { 1 };
        self.ec(&format!("{v} = load atomic {ty}, ptr {p} monotonic, align {align}"));
        v
    }

    /// `arg` が、`others`（レシーバとほかの引数）のどれとも**重ならない**と言えるか（copy_alloc_speed_plan.md 4-6）。
    /// 言えるのは、`arg` と相手が同じ変数を根にした属性だけの経路で、途中で別のフィールドへ分かれるとき
    /// （`self.pos` と `self.vel`。格納のたびに複製するので、別のフィールドの中身は共有しない）。
    /// 相手が `let` の値（書き換えられない）なら見なくてよい。それ以外（別の変数・添字・呼び出しの結果・片方が
    /// もう片方の中）は「重なりうる」。⚠ 迷ったら `false`（複製する側）。
    pub(super) fn disjoint_from_all(&self, arg: &Expr, others: &[&Expr]) -> bool {
        // 規則は型検査と同じ 1 つ（`type_check::annotations::arg_is_disjoint`）。「書き換えられない値」の判定だけが
        // 生成コードの `operand_is_mutable`
        let mut immutable = |e: &Expr| !self.operand_is_mutable(e);
        crate::type_check::arg_is_disjoint(arg, others, &mut immutable)
    }

    /// 直接呼び出しのシンボル（`{クラス}__{メソッド}` か関数名）から、関数・メソッドの名前を取り出す。
    pub(super) fn callee_fn_name<'s>(&self, sym: &'s str) -> &'s str {
        // `$len` の変種（`len_variant.rs`）は元の関数の名前で引く（本体は同じ）
        let sym = sym.strip_suffix(len_variant::LEN_SUFFIX).unwrap_or(sym);
        // 具体化した変種（`spec.rs`）も元の関数の名前で引く（本体は同じ）
        let sym = overloads::base_symbol(spec::base_symbol(sym));
        match sym.split_once("__") {
            Some((class, method)) if self.all_class_fields.contains_key(class) => method,
            _ => sym,
        }
    }

    /// 直接呼び出しの被演算子を組み立てる前に呼ぶ: 外側の呼び出しの保存点を退避する（1-15）。
    pub(super) fn take_call_save(&mut self) -> Option<CallSave> {
        self.pending_save.take()
    }

    /// 被演算子を組み立てた後に呼ぶ: この呼び出しの複製の前に取った保存点（無ければ `None`）を返し、外側の
    /// 呼び出しの保存点を戻す（1-15）。
    pub(super) fn finish_call_save(&mut self, outer: Option<CallSave>) -> Option<CallSave> {
        std::mem::replace(&mut self.pending_save, outer)
    }

    /// 組み立て中の呼び出しの保存点が `CallSave::Lazy` なら、ここで保存点を取る（今の長さと場所の小さい方を置く）。
    /// `copy_for_let` が、値を積みうる（複製しうる）コールバックの直前で呼ぶ（7-12）。
    fn note_lazy_save(&mut self) {
        if let Some(CallSave::Lazy(slot)) = self.pending_save.clone() {
            self.emit_lazy_save(&slot);
        }
    }

    /// `slot` に保存点を置く: 取っていなければ今の長さ、取ってあれば小さい方（初めに取った方）。`-1` は u64 の最大なので
    /// 「取っていない」も同じ比較で済む。
    fn emit_lazy_save(&mut self, slot: &str) {
        let now = self.call_cb(CB_ARENA_SAVE, &[]);
        let old = self.fresh_reg();
        self.ec(&format!("{old} = load i64, ptr {slot}"));
        let lt = self.fresh_reg();
        self.ec(&format!("{lt} = icmp ult i64 {now}, {old}"));
        let m = self.fresh_reg();
        self.ec(&format!("{m} = select i1 {lt}, i64 {now}, i64 {old}"));
        self.ec(&format!("store i64 {m}, ptr {slot}"));
    }

    /// 直接呼び出し（`@{sym}_impl` / `_fast`）の直前に呼ぶ: 呼ばれた側がハンドルを作りうる（`pushing_fns`）なら、
    /// 保存点が必ずあるようにする（9-2・7-12）。作らないなら被演算子の複製の保存点（あれば）のまま。
    pub(super) fn save_before_call(&mut self, sym: &str, save: Option<CallSave>) -> Option<CallSave> {
        if !self.pushing_fns.contains(sym) {
            return save;
        }
        match save {
            None => Some(CallSave::Taken(self.call_cb(CB_ARENA_SAVE, &[]))),
            // 複製の時点でループに任せた（3-14 の ⅷ・`_fast` の呼び出し）: 呼ばれた側が積むものもループが捨てるので、積む箇所に数える
            Some(CallSave::Loop) => {
                self.note_push();
                Some(CallSave::Loop)
            }
            Some(CallSave::Lazy(slot)) => {
                // `copy_for_let` も同じ `pushing_fns` を見るのでここへは来ないが、来ても保存点を取れば正しい
                self.emit_lazy_save(&slot);
                Some(CallSave::Lazy(slot))
            }
            taken => taken,
        }
    }

    /// 直接呼び出しの直後に呼ぶ: [`Self::save_before_call`] の保存点まで巻き戻す。`raw` は呼び出しが返したハンドル
    /// （`int` / `float` を返す呼び出しは `None`・残すハンドルが無い）。戻り値は巻き戻した後の結果のハンドル
    /// （`raw` が `None` なら `"0"`）。保存点が無ければ何もせず `raw` のまま（呼ばれた側は何も積んでいない・7-12）。
    /// `CallSave::Lazy` は、保存点を取ったとき（複製しうる経路を通ったとき）だけ巻き戻す。`CallSave::Loop` は巻き戻さない（ループが捨てる）。
    pub(super) fn rewind_after_call(&mut self, save: Option<CallSave>, raw: Option<&str>) -> String {
        let keep = format!("i64 {}", raw.unwrap_or("0"));
        match save {
            None | Some(CallSave::Loop) => raw.unwrap_or("0").to_string(),
            Some(CallSave::Taken(s)) => {
                let h = self.call_cb(CB_ARENA_COMPACT, &[keep, format!("i64 {s}")]);
                if raw.is_some() { h } else { "0".to_string() }
            }
            // 到達しないコード（ブロックが終端した後）にはブロックを作らない（`copy_for_let` と同じ）
            Some(CallSave::Lazy(_)) if self.terminated => raw.unwrap_or("0").to_string(),
            Some(CallSave::Lazy(slot)) => {
                let s = self.fresh_reg();
                self.ec(&format!("{s} = load i64, ptr {slot}"));
                let taken = self.fresh_reg();
                self.ec(&format!("{taken} = icmp ne i64 {s}, -1"));
                let (bc, bs, bd) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
                self.br_cond(&taken, &bc, &bs);
                self.start_block(&bc);
                let h = self.call_cb(CB_ARENA_COMPACT, &[keep, format!("i64 {s}")]);
                self.br(&bd);
                self.start_block(&bs);
                self.br(&bd);
                self.start_block(&bd);
                match raw {
                    Some(r) => {
                        let p = self.fresh_reg();
                        self.ec(&format!("{p} = phi i64 [ {h}, %{bc} ], [ {r}, %{bs} ]"));
                        p
                    }
                    None => "0".to_string(),
                }
            }
        }
    }

    /// 宣言（`let` / `mut`）で束縛する値を VM と同じ規則で複製する（§0.3 ⑥・1-6）。
    /// `mut` は常に深いコピー、`let` は `let_bind`（VM の `compile_let` と共有）の答えに従う。
    /// `int` / `float` / `bool` の生値は複製しても同じなのでそのまま。`const` はここを通らない（VM も複製しない）。
    pub(super) fn bind_decl(&mut self, h: &str, vt: Ty, is_mut: bool, expr: &Expr) -> String {
        use crate::interpreter::BindCopy;
        use crate::vm::compiler::LetBind;
        // 数・文字列などは写しても同じ値で、フリーズも何もしない（2-1）
        if vt != Ty::Handle || self.sound_plain(expr) || self.plain_seqs.contains(h) {
            return h.to_string();
        }
        let mode = if is_mut {
            BindCopy::DeepCopy
        } else {
            let local_mut = |e: &Expr| ident_name(e).and_then(|n| self.binding_mut.get(n).copied());
            match crate::vm::compiler::let_bind(expr, local_mut) {
                LetBind::Share => return h.to_string(),
                LetBind::CopyFreezeName | LetBind::CopyFreezeExpr => BindCopy::CopyFreeze,
                LetBind::FromName(n) => {
                    let p = self.str_const(n.as_bytes());
                    return self.call_cb(CB_LET_FROM_NAME, &[p, format!("i32 {}", n.len()), format!("i64 {h}")]);
                }
            }
        };
        // 作りたての値を積んだばかりのスロットなら、共有していないときに複製を省いてよい（12-1・`ar_bind_value`）
        let fresh = if self.fresh_regs.contains(h) { crate::interpreter::BindCopy::FRESH_BIT } else { 0 };
        let r = self.call_cb(CB_BIND_VALUE, &[format!("i32 {}", mode as i32 | fresh), format!("i64 {h}")]);
        self.carry_built_block(h, &r, mode == BindCopy::CopyFreeze);
        r
    }

    /// 生成コードがポインタへ書いて作った値 `h`（[`GenCtx::built_blocks`]）を `CB_BIND_VALUE` で束縛した結果 `r` へ、ブロックのポインタを引き継ぐ
    /// （object_memory_plan.md 3-24 の ⅵ）。宣言の文が変数のブロックの領域へ入れ、最初の `x.f` の `CB_INST_BLOCK` を省く
    /// （[`GenCtx::seed_built_block`]）。
    ///
    /// 引き継ぐのは `r == h` のときだけ（ほかは空）。作りたての値はアリーナの 1 つのスロットだけが持ち（利用者のコードは動いていない）、
    /// `ar_bind_value` はいちばん上のスロットのまま束縛する（`bind_fresh_in_place`・同じスロット・同じオブジェクト）。外れるのは、`let` で `__freeze__` を持ちうる
    /// クラス（フックが写しうる・スロットを取り出して積み直すので番号は同じでも別のオブジェクトでありうる）なので、それは引き継がない（`freezes`）。
    /// 積み直す経路の番号はスロットがいちばん上でないときに変わる（`r != h`）ので空になる。
    fn carry_built_block(&mut self, h: &str, r: &str, freezes: bool) {
        let Some((blk, class)) = self.built_blocks.get(h).cloned() else { return };
        if freezes && self.freeze_hook_classes.contains(&class) {
            return;
        }
        let same = self.fresh_reg();
        self.ec(&format!("{same} = icmp eq i64 {r}, {h}"));
        let p = self.fresh_reg();
        self.ec(&format!("{p} = select i1 {same}, ptr {blk}, ptr null"));
        self.built_blocks.insert(r.to_string(), (p, class));
    }

    /// 宣言で変数の領域 `al` へ書いた値 `v` が、ブロックのポインタを知っている値（[`GenCtx::built_blocks`]・[`Self::carry_built_block`]）なら、
    /// そのポインタを変数のブロックの領域へ入れる（3-24 の ⅵ）。空（従来の経路を通った・束縛が写した）なら領域も空で、最初の読みが今までどおり
    /// `CB_INST_BLOCK` で取る。⚠ 変数への `store` の後に出すこと（`finish_block_cache` が `store` の直後に領域を空にする命令を差し込む）。
    pub(super) fn seed_built_block(&mut self, al: &str, v: &str) {
        let Some((blk, class)) = self.built_blocks.get(v).cloned() else { return };
        if self.direct_class_desc(&class).is_none() {
            return;
        }
        self.seed_block_cache(al, &class, &blk);
    }

    /// 変数の領域 `al` へ書いたハンドル `h` のオブジェクトのブロックのポインタ `p`（空でありうる・クラスは確かめていない）を、クラス `class` のブロックとして
    /// 変数のブロックの領域へ入れる（3-24 の ⅵ・`except E as e` の `e`）。`p` のブロックのクラスの 8 バイトが箇所のセル（`CB_INST_BLOCK` が覚えたクラス）と
    /// 同じならそのまま、違えば（初めて・別のクラス・レイアウトの違う同じ名前のクラス）`CB_INST_BLOCK` で確かめて取る（レシーバのブロックを受け取る
    /// 入口 `_tlb` と同じ形・`function.rs` の `tlb_wrapper`）。`p` が空なら領域も空（最初の読みが今までどおり取る）。
    /// ⚠ 変数への `store` の後に出すこと（[`Self::seed_built_block`] と同じ）。
    pub(super) fn seed_checked_block(&mut self, al: &str, class: &str, p: &str, h: &str) {
        let Some(table) = self.direct_class_desc(class) else { return };
        let cell = self.ic_cell();
        let cell_g = cell.strip_prefix("ptr ").unwrap_or(&cell).to_string();
        let (bchk, bok, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let bentry = self.cur_blk.clone();
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {p}, null"));
        self.br_cond(&isnull, &bdone, &bchk);
        self.start_block(&bchk);
        let cwp = self.fresh_reg();
        self.ec(&format!(
            "{cwp} = getelementptr inbounds i8, ptr {p}, i64 {}",
            crate::interpreter::value::block::CLASS_OFFSET
        ));
        let cw = self.fresh_reg();
        self.ec(&format!("{cw} = load i64, ptr {cwp}, align 8"));
        let cc = self.fresh_reg();
        self.ec(&format!("{cc} = load i64, ptr {cell_g}, align 8"));
        let same = self.fresh_reg();
        self.ec(&format!("{same} = icmp eq i64 {cw}, {cc}"));
        self.br_cond(&same, &bok, &bslow);
        self.start_block(&bok);
        self.br(&bdone);
        self.start_block(&bslow);
        let q = self.call_cb(CB_INST_BLOCK, &[format!("i64 {h}"), table, cell]);
        let bslow_end = self.cur_blk.clone();
        self.br(&bdone);
        self.start_block(&bdone);
        let blk = self.fresh_reg();
        self.ec(&format!("{blk} = phi ptr [ null, %{bentry} ], [ {p}, %{bok} ], [ {q}, %{bslow_end} ]"));
        self.seed_block_cache(al, class, &blk);
    }

    /// Look up the native type of a field access on a known class instance.
    /// Returns Some(Ty) only if the field is typed int/float in the class definition.
    ///
    /// **自前の型再導出**（#16 段階(c) で置換対象）。レシーバが `self` か、型注釈から
    /// クラスが判るパラメータのときしか解決できない。
    pub(super) fn field_ty(&self, object: &Expr, attr: &str) -> Option<Ty> {
        let class_name = match ident_name(object) {
            Some("self") => self.current_class.as_deref(),
            Some(n) => self.param_classes.get(n).map(|s| s.as_str()),
            None => None,
        }?;
        self.class_fields.get(class_name)?.get(attr).copied()
    }

    /// AST 型解決層の注釈（#16）から属性アクセスの型を引く。
    ///
    /// 型検査は `Expr::Attr` の node-id に**フィールドの宣言型**を焼いている
    /// （レシーバが `NamedInstance` と解決できたとき・`infer_attr`）。`field_ty` と違い
    /// レシーバの式の形を問わないため、局所変数や入れ子属性（`a.b.c`）でも解決できる。
    ///
    /// `Ty::Int` / `Ty::Float` に対応する型のみ返す（`field_ty` と同じ判定粒度に揃える）。
    /// node_id==0（未採番＝合成 AST・テンプレート置換）や未注釈は `None`。
    pub(super) fn field_ty_annotated(&self, node_id: u32) -> Option<Ty> {
        use crate::type_check::InferredType;
        match self.annotations.resolved_type(node_id)? {
            InferredType::Int => Some(Ty::Int),
            InferredType::Float => Some(Ty::Float),
            _ => None,
        }
    }

    /// 属性アクセスの型を決める（#16 段階 c-3）。
    ///
    /// **AST 型解決層の注釈を第一の根拠にする**（＝ツリーウォーク／VM／ネイティブが同じ解決を共有する）。
    /// 自前導出 `field_ty` は注釈が無いときのフォールバックとしてのみ残す。
    ///
    /// 実測（代表 6 モジュール）では `legacy_only = 0`・`conflict = 0` で、
    /// **自前導出が注釈より広く解けるケースは 1 件も無い**。それでも撤去せず残しているのは、
    /// node-id が付かない合成 AST 等でゼロコストの保険になるため。
    /// 一致状況は `AR_ANNOT_DIFF=1` で引き続き観測できる。
    pub(super) fn field_ty_resolved(&mut self, object: &Expr, attr: &str, node_id: u32) -> Option<Ty> {
        let legacy = self.field_ty(object, attr);
        let annotated = self.field_ty_annotated(node_id);
        match (legacy, annotated) {
            (Some(a), Some(b)) if a == b => self.attr_stats.agree += 1,
            (Some(_), Some(_)) => self.attr_stats.conflict += 1,
            (Some(_), None) => self.attr_stats.legacy_only += 1,
            (None, Some(_)) => self.attr_stats.annot_only += 1,
            (None, None) => self.attr_stats.neither += 1,
        }
        annotated.or(legacy)
    }

    pub(super) fn fresh_reg(&mut self) -> String { let r = self.reg; self.reg += 1; format!("%_r{r}") }
    pub(super) fn fresh_blk(&mut self) -> String { let b = self.blk; self.blk += 1; format!("_bb{b}") }

    /// Emit a line into the alloca buffer (entry block).
    pub(super) fn ea(&mut self, line: &str) { self.alloca_buf.push_str("  "); self.alloca_buf.push_str(line); self.alloca_buf.push('\n'); }

    /// Emit a line into the code buffer.
    pub(super) fn ec(&mut self, line: &str) {
        if !self.terminated {
            self.code_buf.push_str("  ");
            self.code_buf.push_str(line);
            self.code_buf.push('\n');
        }
    }

    /// Start a new basic block label in the code buffer.
    pub(super) fn start_block(&mut self, label: &str) {
        self.code_buf.push('\n');
        self.code_buf.push_str(label);
        self.code_buf.push_str(":\n");
        self.cur_blk = label.to_string();
        self.terminated = false;
    }

    /// Emit an unconditional branch if the current block is not yet terminated.
    pub(super) fn br(&mut self, target: &str) {
        if !self.terminated {
            self.ec(&format!("br label %{target}"));
            self.terminated = true;
        }
    }

    /// Emit a conditional branch.
    pub(super) fn br_cond(&mut self, cond: &str, then_lbl: &str, else_lbl: &str) {
        if !self.terminated {
            self.ec(&format!("br i1 {cond}, label %{then_lbl}, label %{else_lbl}"));
            self.terminated = true;
        }
    }

    /// Emit a ret instruction. 戻り値を持っているポインタで返す本体（`own_ret`・3-10 の ⅳ）では (null, `val`) を返す。
    pub(super) fn ret_handle(&mut self, val: &str) {
        if self.own_ret.is_some() {
            self.ret_pair("null", val);
            return;
        }
        if !self.terminated {
            self.ec(&format!("ret i64 {val}"));
            self.terminated = true;
        }
    }

    /// 例外が積まれた（`CB_RAISE` の後・直接呼んだ関数が例外を積んだ）ときに、この `_impl` からすぐ戻る
    /// （known_bugs.md #27 / #28）。例外はスレッドの状態にあり、受け取る側（インタープリタの入口・呼んだ側の
    /// `check_exc_after_call`）がそれを見るので、戻り値は `_impl` の戻り値の型に合う何かでよい: `float` は `0.0`、
    /// ほかは `TL_EXCEPTION`（`-2`・`int` を返す関数では値として読まれうるが、読む側が先に状態を見る）。
    /// ⚠ 以前の `raise` は型を見ずに `ret i64 -2` を出し、`float` を返す関数で clang が落ちてモジュール全体の DLL が
    ///   作られなかった（#27）。
    /// ⚠ 戻る前か `except` へ飛ぶ前に、エラースタックへこのフレームの文の位置の枠を足す（object_memory_plan.md 4-2 の ⅰ）。呼んだ関数の
    /// 失敗は [`Self::emit_exception_return_at_call`]（呼び出しの位置）、`raise` と送出し直しは [`Self::emit_exception_exit`]（足さない）。
    pub(super) fn emit_exception_return(&mut self) {
        self.push_frame_at(false);
        self.emit_exception_exit();
    }

    /// [`Self::emit_exception_return`] の、呼んだ関数（コールバックを含む）の失敗の版: 枠の位置は呼び出しの位置（VM が呼ばれた側のフレームを
    /// 抜けるときに足す呼んだ側の枠と同じ・`vm_call_failed`）。
    pub(super) fn emit_exception_return_at_call(&mut self) {
        self.push_frame_at(true);
        self.emit_exception_exit();
    }

    /// 例外がこのフレームを伝わるとき、エラースタックへこのフレームの位置（今の関数の名前・文か呼び出しの位置）の枠を足す（実行時の表の `push_frame`
    /// `CB_PUSH_FRAME`・箇所は DLL の定数 `ArRaiseSite`・object_memory_plan.md 4-2 の ⅰ）。エラーの経路でだけ通る。位置が分からなければ
    /// 足さない。typed の変種は TLS に触れないので足さない（4-2 の ⅱ）。
    /// ⚠ 以前は生成コードのフレームが枠を足さず、トレースバックに送出の箇所と VM のフレームしか出なかった（open_bugs.md #10）。
    pub(super) fn push_frame_at(&mut self, at_call: bool) {
        if self.terminated || self.typed_mode {
            return;
        }
        let Some(site) = self.frame_site(at_call) else { return };
        self.call_cb(CB_PUSH_FRAME, &[format!("ptr @{site}")]);
    }

    /// 今のフレームの位置（`at_call` なら呼び出しの位置・無ければ文の位置）の箇所の定数 `@_fsN` の名前（同じ箇所は 1 つ・4-2 の ⅰ / ⅱ）。
    /// 位置が分からなければ `None`。
    pub(super) fn frame_site(&mut self, at_call: bool) -> Option<String> {
        let span = if at_call { self.cur_call_span.clone().or_else(|| self.cur_stmt_span.clone()) } else { self.cur_stmt_span.clone() };
        let span = span.filter(|s| s.line > 0)?;
        let key = (self.cur_src_fn.clone(), span.line, span.col);
        let site = match self.frame_sites.get(&key) {
            Some(site) => site.clone(),
            None => {
                let fn_name = self.cur_src_fn.clone();
                let (file_ptr, file_len) = self.src_file_const(&span.file);
                let fn_ptr = self.str_const(fn_name.as_bytes());
                let site = format!("_fs{}", self.str_ctr);
                self.str_ctr += 1;
                self.str_globals.push_str(&format!(
                    "@{site} = private unnamed_addr constant {{ ptr, i64, i64, i64, ptr, i64 }} {{ {file_ptr}, i64 {}, i64 {}, i64 {}, {fn_ptr}, i64 {} }}, align 8\n",
                    file_len, span.line, span.col, fn_name.len(),
                ));
                self.frame_sites.insert(key, site.clone());
                site
            }
        };
        Some(site)
    }

    /// 例外でこの関数から戻る（`try` の中ならその `except` / `finally` へ飛ぶ）。枠は足さない: `raise`（送出の箇所の枠を持つ）・送出し直し
    /// （伝わってきた枠を持つ）・すでに枠を足した経路が使う。
    pub(super) fn emit_exception_exit(&mut self) {
        if self.terminated {
            return;
        }
        self.escape_sites += 1;
        // `try` の中なら、その `except` / `finally` へ（間の例外の処理を終え、`try` の中で開いた反復を閉じてから・2-23）
        for t in self.try_stack.clone().into_iter().rev() {
            match t.kind {
                TryKind::Handling => {
                    self.call_cb(CB_END_HANDLING, &[]);
                }
                TryKind::Body { handler, .. } => {
                    self.drop_iters_from(t.iters);
                    // `try` の中で宣言した持っているポインタを手放す（3-9）
                    self.drop_owned_from(t.owned);
                    self.br(&handler);
                    return;
                }
            }
        }
        self.emit_fn_return_after_error();
    }

    /// `try` の本体の中か（エラーを積みうるものの後で確かめて飛ぶ）。
    pub(super) fn in_try_body(&self) -> bool {
        self.try_stack.iter().any(|t| matches!(t.kind, TryKind::Body { .. }))
    }

    /// この関数が、呼ぶ側の知らないところでエラーを残して戻りうることを数える（`try` の中のエラーは捕まるので数えない・#28・2-23）。
    pub(super) fn note_fail_site(&mut self) {
        if !self.in_try_body() {
            self.fail_sites += 1;
        }
    }

    /// [`Self::note_fail_site`] の、int のあふれ（と、あふれうる関数のフラグを見る確かめ）だけの版（speed_plan.md 3-15・`overflow_fns`）:
    /// エラーのフラグを返してすぐ戻る経路なので、呼ぶ側は戻り値で見分けられる。
    pub(super) fn note_overflow_site(&mut self) {
        if !self.in_try_body() {
            self.overflow_sites += 1;
        }
    }

    /// 囲む `try` を飛ばして、この関数から戻る（例外にできないエラー）。
    pub(super) fn emit_uncatchable_return(&mut self) {
        self.fail_sites += 1;
        for t in self.try_stack.clone().into_iter().rev() {
            if matches!(t.kind, TryKind::Handling) {
                self.call_cb(CB_END_HANDLING, &[]);
            }
        }
        self.emit_fn_return_after_error();
    }

    fn emit_fn_return_after_error(&mut self) {
        // 開いている `for` の反復を閉じる（呼ぶ側が例外を捕まえて続けうる）。反復は、いちばん外の反復ごとの共通の区画で
        // 捨てる（`err_exits`）。持っているポインタは経路ごとに手放す（宣言の位置で経路ごとに違う・3-9）
        self.drop_owned_from(0);
        if let (Some(al), false) = (self.iter_scopes.first().cloned(), self.terminated) {
            let label = match self.err_exits.iter().find(|(a, _)| *a == al) {
                Some((_, l)) => l.clone(),
                None => {
                    let l = format!("_errx{}", self.err_exits.len());
                    self.err_exits.push((al, l.clone()));
                    l
                }
            };
            self.br(&label);
            return;
        }
        self.ret_exc();
    }

    /// モジュールの関数 `sym` を直接（`@{sym}_impl` / `_pre` / `_fast` / `_blk` / `_own` / `_str` / `_tup`）呼んだ直後に置く（known_bugs.md #28）:
    /// 呼ばれた側が例外を出しうる（`failing_fns`・あふれでだけエラーになる `overflow_fns`）なら、呼び出しの状態 `status`（[`Self::call_status`]・
    /// object_memory_plan.md 4-1 の ⅰ）が 0 でなければこの関数からもすぐ戻る（[`Self::emit_exception_return`]）。⚠ 以前は見ずに続きを走らせ
    /// （後の `print` もレシーバへの書き込みも走る）、呼ぶ側が普通に戻ると、戻り値のフラグ `-2` を持たない限り例外が消えていた。
    /// ⚠ 4-1 の ⅰ より前は、状態の代わりにスレッドの「エラーが積まれている」フラグを読み、あふれでだけエラーになる関数は戻り値がフラグ
    ///   （`-2` / `0.0`）のときだけ読んでいた。
    /// コールバックが積んだエラーでも呼ばれた側はすぐ戻る（[`Self::check_cb_error`]）ので、状態だけを見ればよい（4-3 の ⅰ より前は、`try` の中で
    /// コールバックを持つ関数を呼んだ後だけ、状態に出ないエラーのためにフラグを読んでいた）。
    /// ⚠ アリーナの巻き戻し（`rewind_after_call`）の**後**に置く。巻き戻しの経路は `phi` で合流するので、その前で区切ると
    ///   `phi` の入り口の区画の名前がずれる。
    /// typed 変種（zero-TLS）は `_impl` を呼ばず、`_typed` どうしの呼び出しが例外を `ErrSlot` の status で伝える
    /// （`gen_typed_call`）ので何も足さない。ポインタで呼ぶ変種（`blk_mode`）の本体では、ほかのポインタで呼ぶ変種（`sym` は
    /// `blk_fail_key`）の後にだけ出し、状態 1 を返して戻る（object_memory_plan.md 3-1 の ⅵ の ④ の ②。ほかの直接の呼び出しは
    /// `calls_only_intrinsics` がその変種を捨てる）。
    pub(super) fn check_exc_after_call(&mut self, sym: &str, status: &str) {
        let raises = self.failing_fns.contains(sym);
        let overflows = self.overflow_fns.contains(sym);
        if self.typed_mode || self.terminated || !(raises || overflows) {
            return;
        }
        let bad = self.fresh_reg();
        self.ec(&format!("{bad} = icmp ne i64 {status}, 0"));
        let (exc, cont) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&bad, &exc, &cont);
        self.start_block(&exc);
        // 確かめて戻る経路を持つので、この関数も例外を出しうる関数になる（呼ぶ側も確かめる）。あふれでだけエラーになる関数を呼んだなら、
        // この関数もあふれでだけエラーになる関数のまま
        if raises {
            self.note_fail_site();
        } else {
            self.note_overflow_site();
        }
        self.emit_exception_return_at_call();
        self.start_block(&cont);
    }

    /// エラーを積みうるコールバックの直後に、戻り値 `r` で失敗を確かめ、失敗なら続きを走らせずに抜ける（`try` の中ならその `except` /
    /// `finally` へ、外なら関数から戻る・object_memory_plan.md 4-3 の ⅰ）。失敗の値は [`cb_fail`]。必ず送出するものは、呼ぶ側がすぐ飛ぶ。
    /// ⚠ 以前は `try` の中でだけスレッドのフラグを読んで確かめ、外では続きを走っていた（known_bugs.md #38 の 2026-11-24 の決定・エラーの後の
    ///   レシーバへの書き込みや `print` が走った）。続きを走ると 0・`None` の値で終わらないループと再帰がありえたので、256 回に 1 回の確かめを
    ///   足していた（#53）。
    ///
    /// ⚠ ほかのファイルが「エラーが積まれていれば空」と書いている領域・ポインタの空の確かめは、エラーの後に通ることはもう無い（値を移した後の
    ///   空の領域・確保できなかったときのために残してある）。
    ///
    /// 例: `%h = call i64 ..`（`CB_BINOP`）の後に `icmp eq i64 %h, -2` と、抜ける経路
    pub(super) fn check_cb_error(&mut self, field: usize, r: &str) {
        if self.typed_mode || self.blk_mode || self.terminated {
            return;
        }
        let (cond, certain) = match cb_fail(field) {
            CbFail::Never | CbFail::Always => return,
            CbFail::Flag => (format!("icmp slt i32 {r}, 0"), true),
            CbFail::Handle => (format!("icmp eq i64 {r}, {TL_EXCEPTION}"), true),
            CbFail::Iter => (format!("icmp eq i64 {r}, 0"), true),
            CbFail::Num => (format!("icmp eq i64 {r}, {TL_EXCEPTION}"), false),
            CbFail::Float => (format!("fcmp oeq double {r}, -1.0"), false),
            CbFail::Addr => (format!("icmp eq ptr {r}, null"), false),
        };
        self.note_fail_site();
        let failed = self.fresh_reg();
        self.ec(&format!("{failed} = {cond}"));
        let (exc, cont) = (self.fresh_blk(), self.fresh_blk());
        if certain {
            self.br_cond(&failed, &exc, &cont);
        } else {
            // 正しい値と重なる値: スレッドにエラーが積まれているかを聞く（めったに通らない経路）
            let ask = self.fresh_blk();
            self.br_cond(&failed, &ask, &cont);
            self.start_block(&ask);
            let n = self.call_cb(CB_EXC_PENDING, &[]);
            let is_set = self.fresh_reg();
            self.ec(&format!("{is_set} = icmp ne i32 {n}, 0"));
            self.br_cond(&is_set, &exc, &cont);
        }
        self.start_block(&exc);
        if cb_is_call(field) {
            self.emit_exception_return_at_call();
        } else {
            self.emit_exception_return();
        }
        self.start_block(&cont);
    }

    // ── Typed ABI helpers ─────────────────────────────────────────────────────

    /// typed モードの return: 値を関数の戻り値型に合わせて `%_ret` に格納し status 0 を返す。
    /// Handle 値の強制変換はコールバックを要するため typed_failed が立つ（自動検出）。
    pub(super) fn emit_typed_return(&mut self, v: &str, vt: Ty) {
        if self.terminated { return; }
        match self.current_fn_ret {
            Ty::Float => {
                let f = self.to_f64(v, vt);
                self.ec(&format!("store double {f}, ptr %_ret"));
            }
            _ => {
                let iv = self.to_i64(v, vt);
                self.ec(&format!("store i64 {iv}, ptr %_ret"));
            }
        }
        self.ec("ret i32 0");
        self.terminated = true;
    }

    /// typed モードの raise: `raise Name("literal")` / `raise Name()` パターンを
    /// ErrSlot への静的文字列書き込み + `ret i32 1` に展開する。
    /// それ以外のパターン（動的メッセージなど）は typed_failed を立てる。
    pub(super) fn emit_typed_raise(&mut self, exc_expr: &Expr) {
        // 文字列から作り直しても同じ例外になるもの（組み込みの単純な例外で、引数が無いか文字列のリテラル 1 つ）だけ（known_bugs.md #62）。
        // ⚠ 以前はどのクラスの名前でも・どの引数でも、名前と 1 つ目の文字列だけを書いていた。`KeyError`（`str(e)` が違う）・
        //   `OSError` の系統（引数の読み方が違う）・利用者のクラスは typed 変種を作らない
        const SIMPLE: &[&str] = &[
            "ValueError", "TypeError", "IndexError", "RuntimeError", "ZeroDivisionError", "ArithmeticError", "OverflowError",
            "NotImplementedError", "AssertionError",
        ];
        if let Expr::Call { func, args, .. } = exc_expr {
            let name = ident_name(func).filter(|n| SIMPLE.contains(n) && self.plain_builtin(func, n));
            let msg = match args.as_slice() {
                [] => Some(String::new()),
                [CallArg::Positional(Expr::Str(s))] if !s.is_empty() => Some(s.to_string()),
                _ => None,
            };
            if let (Some(name), Some(msg)) = (name, msg) {
                let name = name.to_string();
                return self.emit_typed_error_return(&name, &msg, true);
            }
        }
        self.typed_failed = true;
    }

    /// typed モードで、静的な例外名・メッセージを ErrSlot へ書いて `ret i32 1` する（`raise` と数学の組み込み関数の定義域のエラーが共有）。
    /// 文の位置の箇所（`@_fsN`）を 1 つ目の箇所として書き、`raised`（`raise` 文か）を書く（呼んだ側が例外の位置のフィールドと枠にする・
    /// object_memory_plan.md 4-2 の ⅱ）。TLS には触れない。
    pub(super) fn emit_typed_error_return(&mut self, type_name: &str, msg: &str, raised: bool) {
        if self.terminated { return; }
        let site = self.frame_site(false);
        let tp = self.str_const(type_name.as_bytes());
        let mp = self.str_const(msg.as_bytes());
        let tlen = type_name.len();
        let mlen = msg.len();
        // ErrSlot layout: +0 type_ptr, +8 type_len, +16 msg_ptr, +24 msg_len
        let e1 = self.fresh_reg();
        let e2 = self.fresh_reg();
        let e3 = self.fresh_reg();
        self.ec(&format!("store {tp}, ptr %_err"));
        self.ec(&format!("{e1} = getelementptr inbounds i8, ptr %_err, i64 8"));
        self.ec(&format!("store i64 {tlen}, ptr {e1}"));
        self.ec(&format!("{e2} = getelementptr inbounds i8, ptr %_err, i64 16"));
        self.ec(&format!("store {mp}, ptr {e2}"));
        self.ec(&format!("{e3} = getelementptr inbounds i8, ptr %_err, i64 24"));
        self.ec(&format!("store i64 {mlen}, ptr {e3}"));
        // +32 箇所の数・+40 `raise` か・+48 箇所（4-2 の ⅱ）
        let (e4, e5, e6) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{e4} = getelementptr inbounds i8, ptr %_err, i64 32"));
        self.ec(&format!("store i64 {}, ptr {e4}", u8::from(site.is_some())));
        self.ec(&format!("{e5} = getelementptr inbounds i8, ptr %_err, i64 40"));
        self.ec(&format!("store i64 {}, ptr {e5}", u8::from(raised)));
        if let Some(site) = site {
            self.ec(&format!("{e6} = getelementptr inbounds i8, ptr %_err, i64 48"));
            self.ec(&format!("store ptr @{site}, ptr {e6}"));
        }
        self.ec("ret i32 1");
        self.terminated = true;
    }

    /// typed 変種の呼び出しが失敗したとき、`ErrSlot`（`err`）の箇所の列の後ろへ呼び出しの位置を足す（object_memory_plan.md 4-2 の ⅱ・
    /// [`ERR_SLOT_SITES`](crate::arc_format::ERR_SLOT_SITES) を超えたら数だけ足す）。TLS には触れない。
    pub(super) fn typed_append_call_site(&mut self, err: &str) {
        let Some(site) = self.frame_site(true) else { return };
        let (np, n, full, i, at, n1) =
            (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        let (put, skip) = (self.fresh_blk(), self.fresh_blk());
        self.ec(&format!("{np} = getelementptr inbounds i8, ptr {err}, i64 32"));
        self.ec(&format!("{n} = load i64, ptr {np}"));
        self.ec(&format!("{full} = icmp uge i64 {n}, {}", crate::arc_format::ERR_SLOT_SITES));
        self.br_cond(&full, &skip, &put);
        self.start_block(&put);
        self.ec(&format!("{i} = shl i64 {n}, 3"));
        self.ec(&format!("{at} = getelementptr inbounds i8, ptr {err}, i64 48"));
        let slot = self.fresh_reg();
        self.ec(&format!("{slot} = getelementptr inbounds i8, ptr {at}, i64 {i}"));
        self.ec(&format!("store ptr @{site}, ptr {slot}"));
        self.br(&skip);
        self.start_block(&skip);
        self.ec(&format!("{n1} = add i64 {n}, 1"));
        self.ec(&format!("store i64 {n1}, ptr {np}"));
    }

    /// typed モードのモジュール内呼び出し: `@{name}_typed(args*, ret*, err*)` を発行し、
    /// status != 0 なら即 return で呼び出し元へ伝播する（C のエラー伝播と同型）。
    /// `%_err` ポインタは横流しなので、最内の raise 情報がそのまま最外へ届く。
    pub(super) fn gen_typed_call(&mut self, name: &str, args: &[CallArg], ptys: &[Ty], rty: Ty) -> (String, Ty) {
        let n = ptys.len();
        // 呼び出しサイトごとの引数バッファ・戻り値スロット（entry ブロックに alloca）
        let args_al = if n > 0 {
            let a = format!("%_tca{}", self.reg);
            self.reg += 1;
            self.ea(&format!("{a} = alloca [{n} x i64], align 8"));
            a
        } else {
            String::new()
        };
        let ret_al = format!("%_tcr{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{ret_al} = alloca i64, align 8"));

        for (i, (arg, pty)) in args.iter().zip(ptys).enumerate() {
            let (v, vt) = self.gen_expr(arg.expr());
            let slot = self.fresh_reg();
            self.ec(&format!(
                "{slot} = getelementptr inbounds [{n} x i64], ptr {args_al}, i32 0, i32 {i}"
            ));
            match pty {
                Ty::Float => {
                    let f = self.to_f64(&v, vt);
                    self.ec(&format!("store double {f}, ptr {slot}"));
                }
                _ => {
                    let iv = self.to_i64(&v, vt);
                    self.ec(&format!("store i64 {iv}, ptr {slot}"));
                }
            }
        }
        let args_ref = if n > 0 { format!("ptr {args_al}") } else { "ptr null".to_string() };
        let st = self.fresh_reg();
        self.ec(&format!(
            "{st} = call i32 @{name}_typed({args_ref}, ptr {ret_al}, ptr %_err)"
        ));
        let ok = self.fresh_reg();
        let cont = self.fresh_blk();
        let eprop = self.fresh_blk();
        self.ec(&format!("{ok} = icmp eq i32 {st}, 0"));
        self.br_cond(&ok, &cont, &eprop);
        self.start_block(&eprop);
        // 呼び出しの位置を箇所の列へ足して伝える（4-2 の ⅱ）
        self.typed_append_call_site("%_err");
        self.ec(&format!("ret i32 {st}"));
        self.terminated = true;
        self.start_block(&cont);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load {}, ptr {ret_al}", llvm_ty(rty)));
        (r, rty)
    }

    // ── Alloca helpers ────────────────────────────────────────────────────────

    pub(super) fn alloca_var(&mut self, name: &str, ty: Ty) -> String {
        // 宣言し直した名前は、前の宣言の「必ず数」を引き継がない（`for` の変数は宣言の後で入れる・2-10）
        self.sound_locals.remove(name);
        self.cells.remove(name);
        let reg = self.alloca_var_slot(name, ty);
        // ループの本体で宣言した変数は、反復の終わりに残さない（2-1・`gen_loop_body`）
        self.declared_log.push(reg.clone());
        reg
    }

    fn alloca_var_slot(&mut self, name: &str, ty: Ty) -> String {
        // ⚠⚠ 同じ名前をもう一度宣言する（2 つ目の `for i in ..`・兄弟のブロックの `let x`）: 型が同じなら同じ場所を
        //   使う（VM も関数ごとに名前 1 つの slot・`collect_nested_decls`）。型が違えば別の名前で取る。
        //   以前は毎回 `%_al_{name}` を出していたので、LLVM が同じ名前の定義を 2 つ持てず clang が落ち、
        //   **モジュール全体が**ネイティブにならなかった（`--compile` は「skipped」と出すだけ・§0.3 ⑫・1-10）。
        let reg = match self.locals.get(name) {
            Some((r, t)) if *t == ty && self.alloca_buf.contains(&format!("  {r} = alloca")) => r.clone(),
            _ => {
                let base = var_reg(name);
                let mut reg = base.clone();
                let mut k = 1;
                while self.alloca_buf.contains(&format!("  {reg} = alloca")) {
                    reg = format!("{base}.{k}");
                    k += 1;
                }
                let t = llvm_ty(ty);
                self.ea(&format!("{reg} = alloca {t}, align 8"));
                reg
            }
        };
        self.locals.insert(name.to_string(), (reg.clone(), ty));
        // リゾルバが slot を割り当てている名前なら slot 索引側にも載せる（#11 R2-a′）。
        // 合成ローカル（preread の一時変数など）は slot を持たないので名前引きのみ。
        if let Some(&slot) = self.name_to_slot.get(name) {
            if let Some(e) = self.locals_by_slot.get_mut(slot as usize) {
                *e = Some((reg.clone(), ty));
            }
        }
        reg
    }

    /// `Resolution::Local(slot)` の読み取り（#11 R2-a′）。
    /// リゾルバの割り当てた slot で直接引き、未登録なら名前引きへフォールバックする
    /// （リゾルバが解決を諦めた関数・合成ローカル）。
    pub(super) fn load_var_by_slot(&mut self, slot: u32, name: &str) -> (String, Ty) {
        if let Some(Some((ptr, ty))) = self.locals_by_slot.get(slot as usize).cloned() {
            self.slot_reads += 1;
            let t = llvm_ty(ty);
            let r = self.fresh_reg();
            self.ec(&format!("{r} = load {t}, ptr {ptr}"));
            self.note_self_h_load(&ptr, &r);
            return (r, ty);
        }
        self.load_var(name)
    }

    pub(super) fn store_val(&mut self, ty: Ty, val: &str, ptr: &str) {
        let t = llvm_ty(ty);
        self.ec(&format!("store {t} {val}, ptr {ptr}"));
        if ty == Ty::Handle {
            self.note_handle_store(ptr);
        }
    }

    /// ローカル変数の場所へハンドルを書き込んだことを記録する（9-1・ループの反復の終わりに残す値）。
    pub(super) fn note_handle_store(&mut self, ptr: &str) {
        if !self.terminated {
            self.handle_store_log.push(ptr.to_string());
        }
    }

    pub(super) fn load_var(&mut self, name: &str) -> (String, Ty) {
        let (ptr, ty) = self.locals.get(name).cloned()
            .unwrap_or_else(|| ("%_UNDEF".to_string(), Ty::Handle));
        let t = llvm_ty(ty);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load {t}, ptr {ptr}"));
        self.note_self_h_load(&ptr, &r);
        (r, ty)
    }

    // ── String constant pool ──────────────────────────────────────────────────

    /// 送出の箇所・枠の箇所に書くファイル名の定数（ポインタと長さ）。`file` は構文解析に渡したファイル名（`Span::file`）。
    /// 書くのは `<compiled:名前>`（[`src_names::baked_name`]）で、読み込む側がこのポインタを表示名に結び付ける（`ar_src_names`）。
    pub(super) fn src_file_const(&mut self, file: &str) -> (String, usize) {
        let text = src_names::baked_name(&self.src_file, file);
        self.baked_file_const(&text, file)
    }

    /// ファイル `file` を表す文字列 `text` の定数。`file` のままでなければ、読み込む側が直すように `ar_src_names` へ載せる。
    pub(super) fn baked_file_const(&mut self, text: &str, file: &str) -> (String, usize) {
        let ptr = self.str_const(text.as_bytes());
        if text != file && !self.src_names.iter().any(|(p, _)| *p == ptr) {
            self.src_names.push((ptr.clone(), text.len()));
        }
        (ptr, text.len())
    }

    pub(super) fn str_const(&mut self, bytes: &[u8]) -> String {
        if let Some(name) = self.str_consts.get(bytes) {
            return format!("ptr @{name}");
        }
        let name = format!("_s{}", self.str_ctr);
        self.str_ctr += 1;
        self.str_consts.insert(bytes.to_vec(), name.clone());
        let esc = escape_for_llvm(bytes);
        let len = bytes.len() + 1;
        self.str_globals.push_str(&format!(
            "@{name} = private unnamed_addr constant [{len} x i8] c\"{esc}\\00\", align 1\n"
        ));
        format!("ptr @{name}")
    }

    /// `obj.attr` を**箇所ごとの IC 付きで**読む（native_object_access_plan.md 2-2・D-1）。`ty` が `Float` / `Int` なら
    /// その型で（変換規則は `to_float` / `to_int` と同じ）、ほかはハンドルで返す。
    /// IC のセルは DLL 内の `i64` の大域（初期値 0）で、命中・ミスの判定は VM の `GetAttr` と同じ関数が行う。
    /// ⚠ 以前は IC を持たず、毎回 `get_attr_val` の名前引き（`format!` と全フィールドの走査を含む）を通っていた。
    pub(super) fn emit_attr_read(&mut self, h: &str, attr: &str, ty: Option<Ty>) -> (String, Ty) {
        let cell = self.ic_cell();
        let ptr = self.str_const(attr.as_bytes());
        let args = [format!("i64 {h}"), ptr, format!("i32 {}", attr.len()), cell];
        match ty {
            Some(Ty::Float) => (self.call_cb(CB_GET_FLOAT_FIELD_IC, &args), Ty::Float),
            Some(Ty::Int) => (self.call_cb(CB_GET_INT_FIELD_IC, &args), Ty::Int),
            _ => {
                let r = self.call_cb(CB_GET_ATTR_IC, &args);
                self.note_field_value(&r);
                (r, Ty::Handle)
            }
        }
    }

    /// クラスの表（`DirectClassDesc` ＋ フィールドごとの `DirectFieldDesc`）を DLL の定数として出し、`ptr @名前` を返す
    /// （copy_alloc_speed_plan.md 8-3）。クラスごとに 1 回だけ出す。ポインタを返すコールバックが、実行時のクラスと照合する。
    /// クラスの `__init__` が合成したものなら、その格納の順（slot の `i64` の配列）も `@名前_ord` として出す（7-11・
    /// `CB_NEW_INSTANCE` が実行時の計画と照合する。使わなければ LLVM が消す）。
    pub(super) fn direct_class_desc(&mut self, class: &str) -> Option<String> {
        if let Some(g) = self.direct_descs.get(class) {
            return Some(format!("ptr @{g}"));
        }
        // (名前, `mut` か, 表の `info`)。raw レイアウトのクラスは位置と幅、スロットを持つクラスは位置とスロットの種類（3-1 の ⅰ）
        let (fields, auto_init, mark): (Vec<(String, bool, u64)>, Option<Vec<usize>>, i64) = match self.raw_classes.get(class) {
            Some(rc) => (
                rc.fields
                    .iter()
                    .zip(&rc.layout.fields)
                    .map(|((f, m), d)| (f.clone(), *m, crate::interpreter::value::direct_field_info(*d, *m)))
                    .collect(),
                rc.auto_init.clone(),
                0,
            ),
            None => {
                let sc = self.slot_classes.get(class)?;
                let fields = sc
                    .fields
                    .iter()
                    .zip(&sc.slots)
                    .map(|((f, m), d)| (f.clone(), *m, crate::interpreter::value::direct_slot_field_info(*d, *m)))
                    .collect();
                let mark = crate::interpreter::value::init_calc_mark(sc.calcs.iter().map(|(i, c)| (*i, c)));
                (fields, sc.auto_init.clone(), mark)
            }
        };
        let n = fields.len();
        let cname = self.str_const(class.as_bytes());
        let mut items = Vec::with_capacity(n);
        for (fname, _, info) in &fields {
            let fp = self.str_const(fname.as_bytes());
            items.push(format!("{{ ptr, i64, i64 }} {{ {fp}, i64 {}, i64 {info} }}", fname.len()));
        }
        let g = format!("_dcd{}", self.direct_descs.len());
        self.str_globals.push_str(&format!(
            "@{g} = private constant {{ ptr, i64, i64, [{n} x {{ ptr, i64, i64 }}] }} {{ {cname}, i64 {}, i64 {n}, [{n} x {{ ptr, i64, i64 }}] [{}] }}, align 8\n",
            class.len(),
            items.join(", ")
        ));
        if let Some(order) = auto_init.as_ref().filter(|o| !o.is_empty()) {
            let k = order.len();
            // 先頭の項目の上の 32 ビットは、続けて計算するフィールドの印（`auto_init_direct_ok` が照らす）
            let slots: Vec<String> =
                order.iter().enumerate().map(|(k, i)| format!("i64 {}", *i as i64 | if k == 0 { mark } else { 0 })).collect();
            self.str_globals.push_str(&format!("@{g}_ord = private constant [{k} x i64] [{}], align 8\n", slots.join(", ")));
        }
        self.direct_descs.insert(class.to_string(), g.clone());
        Some(format!("ptr @{g}"))
    }

    /// 数値のフィールド `class.attr` を型 `ty` としてポインタから直接読めるか（読めるなら slot・位置と幅・読む型と広げ方）。
    /// 読めるのは: 到達するコードで、`class` がこのモジュールの raw レイアウトのクラスで、フィールドの
    /// 幅が `ty` に合う（整数の幅 → `Int`・`float32` / `float` → `Float`。合わなければ従来の経路が変換する）。または、全フィールドが
    /// public のスロットのレイアウトのクラスの `float` / `int` のスロット（[`Self::slot_num_field`]・object_memory_plan.md 3-1 の ⅰ）。
    /// ⚠ コードを出す前の判定にも使う（[`Self::emit_direct_read`] はこれが `Some` なら必ず出す）。
    #[allow(clippy::type_complexity)]
    pub(super) fn direct_read_plan(
        &self,
        class: &str,
        attr: &str,
        ty: Ty,
    ) -> Option<(usize, crate::interpreter::value::RawFieldDesc, (&'static str, Option<&'static str>))> {
        use crate::interpreter::value::RawWidth;
        // 終わったブロックの後（到達しないコード）には分岐を出さない
        if self.terminated {
            return None;
        }
        if let Some((idx, desc, _)) = self.slot_num_field(class, attr, ty) {
            let conv = if ty == Ty::Float { ("double", None) } else { ("i64", None) };
            return Some((idx, desc, conv));
        }
        let rc = self.raw_classes.get(class)?;
        let idx = rc.fields.iter().position(|(n, _)| n == attr)?;
        let desc = rc.layout.fields[idx];
        // (読む型, 広げ方)。`None` はそのまま
        let conv = match (desc.width, ty) {
            (RawWidth::I64 | RawWidth::U64, Ty::Int) => ("i64", None),
            (RawWidth::I32, Ty::Int) => ("i32", Some("sext")),
            (RawWidth::U32, Ty::Int) => ("i32", Some("zext")),
            (RawWidth::I16, Ty::Int) => ("i16", Some("sext")),
            (RawWidth::U16, Ty::Int) => ("i16", Some("zext")),
            (RawWidth::I8, Ty::Int) => ("i8", Some("sext")),
            (RawWidth::U8, Ty::Int) => ("i8", Some("zext")),
            (RawWidth::F64, Ty::Float) => ("double", None),
            (RawWidth::F32, Ty::Float) => ("float", Some("fpext")),
            _ => return None,
        };
        Some((idx, desc, conv))
    }

    /// `class.attr` が、ポインタから直接書けるフィールドか（値の型を見る前の判定）: raw レイアウトのクラスか、スロットのレイアウトの
    /// クラスの `float` / `int` のスロット（3-1 の ⅰ）で、フィールドが `mut`。
    pub(super) fn direct_write_field(&self, class: &str, attr: &str) -> bool {
        if self.terminated {
            return false;
        }
        if let Some(sc) = self.slot_classes.get(class) {
            return sc.fields.iter().zip(&sc.slots).any(|((n, m), d)| {
                use crate::interpreter::value::SlotKind;
                n == attr && *m && matches!(d.kind, SlotKind::F64 | SlotKind::I64)
            });
        }
        self.raw_classes
            .get(class)
            
            .is_some_and(|rc| rc.fields.iter().any(|(n, m)| n == attr && *m))
    }

    /// スロットを持つクラス（[`Self::slot_classes`]・object_memory_plan.md 3-1 の ⅰ）の数のスロット `class.attr` を型 `ty` としてポインタから読み書き
    /// できるか（できるなら slot・位置と幅〔`RawFieldDesc` の形・スロットは 8 バイト〕・`mut` か）。数のスロットは `float` が `f64`・`int` が `i64`。
    pub(super) fn slot_num_field(&self, class: &str, attr: &str, ty: Ty) -> Option<(usize, crate::interpreter::value::RawFieldDesc, bool)> {
        use crate::interpreter::value::{RawFieldDesc, RawWidth, SlotKind};
        let sc = self.slot_classes.get(class)?;
        let idx = sc.fields.iter().position(|(n, _)| n == attr)?;
        let d = sc.slots[idx];
        let width = match (d.kind, ty) {
            (SlotKind::F64, Ty::Float) => RawWidth::F64,
            (SlotKind::I64, Ty::Int) => RawWidth::I64,
            _ => return None,
        };
        Some((idx, RawFieldDesc { byte_offset: d.word as usize * 8, width }, sc.fields[idx].1))
    }

    /// `class` がスロットを持つクラスとしてポインタから読み書きするクラスか（[`Self::slot_classes`]）。書き込みの前に初期化のフラグも見る
    /// （スロットの可変のフラグはプレフィックスの前にあり生成コードは書かないので、初期化していないスロットへは書かない・3-1 の ⅰ）。
    pub(super) fn is_slot_class(&self, class: &str) -> bool {
        self.slot_classes.get(class).is_some()
    }

    /// スロットを持つクラス `pclass` の、子のインスタンスのスロット `attr`（宣言の型が `class`）の (slot, ブロックの先頭からの位置)。ポインタから子のブロックを読む
    /// （3-1 の ⅰ）。
    pub(super) fn inst_slot_of(&self, pclass: &str, attr: &str, class: &str) -> Option<(usize, usize)> {
        use crate::interpreter::value::{block, SlotKind};
        let sc = self.slot_classes.get(pclass)?;
        let idx = sc.fields.iter().position(|(n, _)| n == attr)?;
        let d = sc.slots[idx];
        (d.kind == SlotKind::Inst && self.has_direct_table(class)).then(|| (idx, block::field_offset(d.word as usize * 8)))
    }

    /// スロットを持つクラス `class` の、種類が `kind`（`list` / `dict` / `str` のスロット）のフィールド `attr` の
    /// (slot, ブロックの先頭からの位置)。生成コードがスロットのポインタをコールバックへ渡す（object_memory_plan.md 3-1 の ⅴ の ①・[`Self::emit_ref_slot_addr`]）。
    pub(super) fn ref_slot_field(&self, class: &str, attr: &str, kind: crate::interpreter::value::SlotKind) -> Option<(usize, usize)> {
        use crate::interpreter::value::block;
        let sc = self.slot_classes.get(class)?;
        let idx = sc.fields.iter().position(|(n, _)| n == attr)?;
        let d = sc.slots[idx];
        (d.kind == kind).then(|| (idx, block::field_offset(d.word as usize * 8)))
    }

    /// `obj.attr`（レシーバは評価済みのハンドル `h`・クラス `class`・`attr` は [`Self::ref_slot_field`] のスロット (slot `idx`, 位置 `offset`)）の
    /// スロットのポインタを得るコードを出す（object_memory_plan.md 3-1 の ⅴ の ①）。戻り値は (ポインタか空 `ptr`, 空のときの値のハンドル `i64`)。
    /// 1. レシーバのブロックのポインタを得る（[`Self::emit_block_ptr`]。表のとおりでなければ空）
    /// 2. ブロックがありスロットの初期化のフラグが立っていれば、スロットのポインタ（ハンドルは 0）
    /// 3. ほかは今までの読み出し（`CB_GET_ATTR_IC`。結果もエラーの文面も今までと同じ）のハンドルと、空のポインタ
    ///
    /// ⚠ ポインタを受けるコールバックは、スロットが持つ値をレシーバが生きている間だけ使う（レシーバのハンドルはアリーナにある）。ポインタを得てから
    ///   コールバックを呼ぶまでの間に、利用者のコードを動かすコードを出さないこと（スロットが書き換わると、読む値が今までと違う）。
    pub(super) fn emit_ref_slot_addr(&mut self, class: &str, h: &str, attr: &str, idx: usize, offset: usize) -> (String, String) {
        let p = self.emit_block_ptr(class, h).expect("the caller checked the class table (`direct_class_desc`)");
        self.emit_ref_slot_at(&p, idx, offset, |s| s.emit_attr_read(h, attr, None).0)
    }

    /// [`Self::emit_ref_slot_addr`] の、レシーバのブロックのポインタ `p`（空でありうる）が分かっている版（object_memory_plan.md 3-24 の ⅶ: 入れ子の
    /// レシーバ）。外れたときの経路で値のハンドルを読むコードは `slow` が出す。
    pub(super) fn emit_ref_slot_at(
        &mut self,
        p: &str,
        idx: usize,
        offset: usize,
        slow: impl FnOnce(&mut Self) -> String,
    ) -> (String, String) {
        use crate::interpreter::value::block;
        let (bchk, bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {p}, null"));
        self.br_cond(&isnull, &bslow, &bchk);

        self.start_block(&bchk);
        let flp = self.block_flags_ptr(p);
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        let bit = self.fresh_reg();
        self.ec(&format!("{bit} = and i64 {head}, {}", block::init_bit(idx)));
        let inited = self.fresh_reg();
        self.ec(&format!("{inited} = icmp ne i64 {bit}, 0"));
        // スロットの値（`list` / `str` のポインタ）を読むので、書くために借りている者がいない（3-12）
        let free = self.emit_borrow_ok(p, false);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {inited}, {free}"));
        self.br_cond(&ok, &bfast, &bslow);
        let fast = |s: &mut Self| {
            let fp = s.fresh_reg();
            s.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
            fp
        };
        self.emit_slot_paths((&bfast, &bslow, &bdone), fast, slow)
    }

    /// スロットを読む 2 つの経路（ブロック `bfast` / `bslow` へは分岐済み）を出し、`bdone` で 1 つにする: `fast` はスロットのポインタ
    /// （ハンドルは 0）、`slow` は値のハンドル（ポインタは空）を出す。
    pub(super) fn emit_slot_paths(
        &mut self,
        (bfast, bslow, bdone): (&str, &str, &str),
        fast: impl FnOnce(&mut Self) -> String,
        slow: impl FnOnce(&mut Self) -> String,
    ) -> (String, String) {
        self.start_block(bfast);
        let fp = fast(self);
        self.br(bdone);

        self.start_block(bslow);
        // スロットが空だったら読む前に保存点を取る（`slot_miss_save` を立てた呼ぶ側が、読んだ値を使い終えたら巻き戻す・3-1 の ⅴ の ⑤）
        let want_save = matches!(self.slot_miss_save, Some(None));
        let save = want_save.then(|| self.call_cb(CB_ARENA_SAVE, &[]));
        let pushes = self.push_sites;
        let vh = slow(self);
        let read_pushes = self.push_sites - pushes;
        let bslow_end = self.cur_blk.clone();
        self.br(bdone);

        self.start_block(bdone);
        let a = self.fresh_reg();
        self.ec(&format!("{a} = phi ptr [ {fp}, %{bfast} ], [ null, %{bslow_end} ]"));
        let hh = self.fresh_reg();
        self.ec(&format!("{hh} = phi i64 [ 0, %{bfast} ], [ {vh}, %{bslow_end} ]"));
        if let Some(save) = save {
            let sp = self.fresh_reg();
            self.ec(&format!("{sp} = phi i64 [ 0, %{bfast} ], [ {save}, %{bslow_end} ]"));
            self.slot_miss_save = Some(Some(SlotMiss { save: sp, pushes: read_pushes }));
        }
        (a, hh)
    }

    /// `class` のインスタンスのブロックを `CB_INST_BLOCK` で取って読めるか（raw レイアウトのクラスかスロットを持つクラス）。
    pub(super) fn block_readable_class(&self, class: &str) -> bool {
        self.raw_classes.get(class).is_some() || self.is_slot_class(class)
    }

    /// `class` の表（[`Self::direct_class_desc`]）を出せるか（raw レイアウトのクラスか、スロットを持つクラス）。
    pub(super) fn has_direct_table(&self, class: &str) -> bool {
        self.raw_classes.contains_key(class) || self.is_slot_class(class)
    }

    /// 型 `vt` の値を `class.attr` へポインタから直接書けるか（書けるなら slot・位置と幅・格納する型と値の変換）。
    /// [`Self::direct_write_field`] に加えて、値の型がフィールドに入ること（`InstanceData::store_field` と同じ規則）。
    #[allow(clippy::type_complexity)]
    pub(super) fn direct_write_plan(
        &self,
        class: &str,
        attr: &str,
        vt: Ty,
    ) -> Option<(usize, crate::interpreter::value::RawFieldDesc, (&'static str, Option<&'static str>))> {
        use crate::interpreter::value::RawWidth;
        if !self.direct_write_field(class, attr) {
            return None; // `let` のフィールド・表を持たないクラスなど
        }
        if self.is_slot_class(class) {
            return self.slot_write_plan(class, attr, vt);
        }
        let rc = self.raw_classes.get(class)?;
        let idx = rc.fields.iter().position(|(n, _)| n == attr)?;
        let desc = rc.layout.fields[idx];
        let conv = match (desc.width, vt) {
            // `int` → `float` のフィールドの昇格（代入は `InstanceData::store_field` が `int` を直接その幅へ変換する）
            (RawWidth::F64, Ty::Int) => ("double", Some("sitofp i64")),
            (RawWidth::F32, Ty::Int) => ("float", Some("sitofp i64")),
            _ => raw_store_conv(desc.width, vt)?,
        };
        Some((idx, desc, conv))
    }

    /// スロットを持つクラス `class` の数のスロット `attr` へ型 `vt` の値を書く (slot, 位置と幅, 格納する型と値の変換)。フィールドが `mut` かは見ない
    /// （[`Self::direct_write_plan`] と、`let` のスロットへの最初の書き込み〔[`Self::let_slot_first_write`]〕が使う）。
    #[allow(clippy::type_complexity)]
    fn slot_write_plan(
        &self,
        class: &str,
        attr: &str,
        vt: Ty,
    ) -> Option<(usize, crate::interpreter::value::RawFieldDesc, (&'static str, Option<&'static str>))> {
        // スロットは宣言の型の幅（`f64` / `i64`）。`int` は `float` のスロットへ昇格する（`write_slot` と同じ）
        let (idx, desc, _) = match vt {
            Ty::Int => self.slot_num_field(class, attr, Ty::Int).or_else(|| self.slot_num_field(class, attr, Ty::Float))?,
            _ => self.slot_num_field(class, attr, vt)?,
        };
        let conv = match (desc.width, vt) {
            (crate::interpreter::value::RawWidth::F64, Ty::Int) => ("double", Some("sitofp i64")),
            _ => raw_store_conv(desc.width, vt)?,
        };
        Some((idx, desc, conv))
    }

    /// `class.attr` がスロットを持つクラスの `let` の数のスロットで、型 `vt` の値を最初の書き込み（`__init__` の `self.n = n`）としてポインタで書けるなら
    /// その計画（object_memory_plan.md 3-24 の ⅷ）。書くのはスロットが初期化されていないときだけ（初期化済みの `let` のスロットへは従来の経路が
    /// エラーにする）。
    #[allow(clippy::type_complexity)]
    fn let_slot_first_write(
        &self,
        class: &str,
        attr: &str,
        vt: Ty,
    ) -> Option<(usize, crate::interpreter::value::RawFieldDesc, (&'static str, Option<&'static str>))> {
        let sc = self.slot_classes.get(class)?;
        if self.terminated || !sc.fields.iter().any(|(n, m)| n == attr && !*m) {
            return None;
        }
        self.slot_write_plan(class, attr, vt)
    }

    /// ハンドル `h` の先頭のブロックのポインタを 1 回だけ取るコードを出す（変数ごとの領域は使わない）。同じレシーバのフィールドを
    /// 続けて読む所（関数の入口の先読み・8-9）が、返ったポインタを [`BlockSrc::Block`] で使い回す。`class` が直接読める
    /// クラス（このモジュールの raw レイアウトのクラス）でなければ何も出さずに `None`。
    /// ⚠ ポインタを使い回してよいのは、その間 `h` のスロットが同じインスタンスを持っているときだけ（仮引数のハンドルは呼ぶ側のスロットで、
    ///   関数の入口では動かない）。
    pub(super) fn emit_inst_block_once(&mut self, class: &str, h: &str) -> Option<String> {
        if self.terminated || !self.block_readable_class(class) {
            return None;
        }
        let table = self.direct_class_desc(class)?;
        let cell = self.ic_cell();
        Some(self.call_cb(CB_INST_BLOCK, &[format!("i64 {h}"), table, cell]))
    }

    /// レシーバのブロックを受け取るメソッド（`_pre` の `ptr %_bps`・object_memory_plan.md 3-1 の ⅱ）の入口で、`self`（ハンドル `h`）のブロックを
    /// 得る: 呼ぶ側が渡したブロックが空でなければそれを使い、ほかは [`Self::emit_inst_block_once`] で取る。呼ぶ側が渡すのは、表で確かめた
    /// レシーバそのもののブロックだけ。
    pub(super) fn emit_passed_self_block(&mut self, class: &str, h: &str) -> Option<String> {
        self.emit_passed_block(class, h, "%_bps")
    }

    /// [`Self::emit_passed_self_block`] の、呼ぶ側が渡したブロックの仮引数 `pin`（`%_bps` か、ブロックも受け取る仮引数の `%_bpb{i}`・3-24 の ⅲ）を
    /// 選べる版。`pin` は呼ぶ側が表で確かめた、ハンドル `h` そのもののブロック（空でありうる）。
    pub(super) fn emit_passed_block(&mut self, class: &str, h: &str, pin: &str) -> Option<String> {
        if self.terminated || !self.block_readable_class(class) {
            return None;
        }
        let nonnull = self.fresh_reg();
        self.ec(&format!("{nonnull} = icmp ne ptr {pin}, null"));
        let (b_have, b_fetch, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&nonnull, &b_have, &b_fetch);
        self.start_block(&b_have);
        self.br(&b_join);
        self.start_block(&b_fetch);
        let fetched = self.emit_inst_block_once(class, h)?;
        let fetch_end = self.cur_blk.clone();
        self.br(&b_join);
        self.start_block(&b_join);
        let p = self.fresh_reg();
        self.ec(&format!("{p} = phi ptr [ {pin}, %{b_have} ], [ {fetched}, %{fetch_end} ]"));
        Some(p)
    }

    /// レシーバ `src` の先頭のブロックのポインタを得るコードを出す。戻り値は (ポインタ, 入れ子のレシーバなら親の読み出しの IC のセル)。
    /// 入れ子のレシーバ（[`BlockSrc::Field`]・8-7）は `CB_ATTR_BLOCK` の 1 回で、子をアリーナに積まない。
    /// 親がローカル変数から読んだばかりの値なら、子のポインタを（変数, 属性）ごとに覚えて使い回す（7-13・[`Self::cacheable_field`]）。
    /// そうでなければポインタは直後の読み書きにだけ使う（子を生かしているのは親のフィールドなので、間にコールバックを挟まない）。
    pub(super) fn emit_block_src(&mut self, class: &str, src: BlockSrc<'_>) -> Option<(String, Option<String>)> {
        match src {
            BlockSrc::Handle(h) => Some((self.emit_block_ptr(class, h)?, None)),
            BlockSrc::Block { p, .. } | BlockSrc::Owned { p, .. } | BlockSrc::Gated { p, .. } => Some((p.to_string(), None)),
            BlockSrc::Field { parent_h, attr, pclass } => {
                let table = self.direct_class_desc(class)?;
                let class_cell = self.ic_cell();
                let ic = self.ic_cell();
                let name = self.str_const(attr.as_bytes());
                let args = [
                    format!("i64 {parent_h}"), name, format!("i32 {}", attr.len()), ic.clone(), table, class_cell.clone(),
                ];
                // 親がスロットを持つクラスなら、親のブロックのスロットから子のポインタを読む（3-1 の ⅰ）
                let inline = pclass.and_then(|pc| self.inst_slot_of(pc, attr, class).map(|loc| (pc.to_string(), loc)));
                let p = match (self.cacheable_field(parent_h, attr, class), inline) {
                    (Some(slot), Some((pc, loc))) => {
                        let p0 = self.fresh_reg();
                        self.ec(&format!("{p0} = load ptr, ptr {slot}"));
                        let empty = self.fresh_reg();
                        self.ec(&format!("{empty} = icmp eq ptr {p0}, null"));
                        let (bfetch, bhave) = (self.fresh_blk(), self.fresh_blk());
                        self.br_cond(&empty, &bfetch, &bhave);
                        self.start_block(&bfetch);
                        let p1 = self.emit_child_block(&pc, parent_h, loc, &class_cell, &args)?;
                        self.ec(&format!("store ptr {p1}, ptr {slot}"));
                        self.br(&bhave);
                        self.start_block(&bhave);
                        let p = self.fresh_reg();
                        self.ec(&format!("{p} = load ptr, ptr {slot}"));
                        p
                    }
                    (Some(slot), None) => self.load_or_fetch_block(&slot, CB_ATTR_BLOCK, &args),
                    (None, Some((pc, loc))) => self.emit_child_block(&pc, parent_h, loc, &class_cell, &args)?,
                    (None, None) => self.call_cb(CB_ATTR_BLOCK, &args),
                };
                Some((p, Some(ic)))
            }
            BlockSrc::OwnedField { p, real, h, attr, pclass, cache } => {
                // 親のブロックのスロットから読める子だけ（コードを出す前に確かめる）
                let loc = self.inst_slot_of(pclass, attr, class)?;
                let table = self.direct_class_desc(class)?;
                let class_cell = self.ic_cell();
                let ic = self.ic_cell();
                let name = self.str_const(attr.as_bytes());
                let (cc, icc) = (class_cell.clone(), ic.clone());
                let fetch = move |s: &mut Self| {
                    s.emit_child_block_at(p, loc, &class_cell, |s| {
                        // 外れたときの経路: 親をハンドルにして今までの `CB_ATTR_BLOCK`（そちらがセルを埋める）。親のハンドルは子のポインタを取るだけに
                        // 使うので経路の中で巻き戻す（子は親のスロットが、親は領域が生かす。積む箇所に数えない・7-17）
                        let region = s.begin_fallback_region();
                        let ph = s.owned_inst_handle(real, h);
                        let r = s.call_cb(CB_ATTR_BLOCK, &[format!("i64 {ph}"), name, format!("i32 {}", attr.len()), icc, table, cc]);
                        s.end_fallback_region(region);
                        r
                    })
                };
                let r = match cache {
                    None => fetch(self),
                    // 覚えた子のポインタを使う（空なら読んで入れる）
                    Some(slot) => {
                        let c0 = self.fresh_reg();
                        self.ec(&format!("{c0} = load ptr, ptr {slot}"));
                        let empty = self.fresh_reg();
                        self.ec(&format!("{empty} = icmp eq ptr {c0}, null"));
                        let (bfetch, bhave) = (self.fresh_blk(), self.fresh_blk());
                        self.br_cond(&empty, &bfetch, &bhave);
                        self.start_block(&bfetch);
                        let c1 = fetch(self);
                        self.ec(&format!("store ptr {c1}, ptr {slot}"));
                        self.br(&bhave);
                        self.start_block(&bhave);
                        let c = self.fresh_reg();
                        self.ec(&format!("{c} = load ptr, ptr {slot}"));
                        c
                    }
                };
                Some((r, Some(ic)))
            }
        }
    }

    /// スロットを持つクラス `pclass` の親（ハンドル `parent_h`）の、子のインスタンスのスロット（(slot, 位置) = `loc`）が持つ子のブロックのポインタを、
    /// 親のブロックから読むコードを出す（object_memory_plan.md 3-1 の ⅰ）。親のブロックのポインタは [`Self::emit_block_ptr`]（`CB_INST_BLOCK`・
    /// 変数ごとに覚える）。高速パスに入るのは、親のブロックがあり（クラスが表のとおり）、スロットが初期化済みで、子のバイト 8〜15（クラスの型記述子のポインタ）が
    /// 子のクラスのセル `class_cell`（`CB_ATTR_BLOCK` が子のクラスを表と照合して埋める・0 は「まだ」）と同じときだけ。ほかは今までの
    /// `CB_ATTR_BLOCK`（`args`）で、そちらがセルを埋める。結果は `CB_ATTR_BLOCK` と同じ（子は親のスロットが生かし、アリーナに積まない）。
    fn emit_child_block(&mut self, pclass: &str, parent_h: &str, loc: (usize, usize), class_cell: &str, args: &[String]) -> Option<String> {
        let pp = self.emit_block_ptr(pclass, parent_h)?;
        Some(self.emit_child_block_at(&pp, loc, class_cell, |s| s.call_cb(CB_ATTR_BLOCK, args)))
    }

    /// [`Self::emit_child_block`] の、親のブロックのポインタ `pp`（空のことがある）が分かっている版（3-10 の ⅵ: 親がポインタで持つローカル）。
    /// 外れたときの経路のコードは `slow` が出す（子のポインタか空を返す）。
    fn emit_child_block_at(
        &mut self,
        pp: &str,
        loc: (usize, usize),
        class_cell: &str,
        slow: impl FnOnce(&mut Self) -> String,
    ) -> String {
        use crate::interpreter::value::block;
        let (idx, offset) = loc;
        let (bchk, bload, bok, bslow, bdone) =
            (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {pp}, null"));
        self.br_cond(&isnull, &bslow, &bchk);

        self.start_block(&bchk);
        let flp = self.block_flags_ptr(&pp);
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        let bit = self.fresh_reg();
        self.ec(&format!("{bit} = and i64 {head}, {}", block::init_bit(idx)));
        let inited = self.fresh_reg();
        self.ec(&format!("{inited} = icmp ne i64 {bit}, 0"));
        // 親のスロット（子のポインタ）を読むので、親を書くために借りている者がいない（3-12）
        let free = self.emit_borrow_ok(&pp, false);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {inited}, {free}"));
        self.br_cond(&ok, &bload, &bslow);

        self.start_block(&bload);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {pp}, i64 {offset}"));
        let child = self.fresh_reg();
        self.ec(&format!("{child} = load ptr, ptr {fp}, align 8"));
        let have = self.load_block_class(&child);
        let cell_ref = class_cell.trim_start_matches("ptr ").to_string();
        let want = self.fresh_reg();
        self.ec(&format!("{want} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
        let same = self.fresh_reg();
        self.ec(&format!("{same} = icmp eq i64 {have}, {want}"));
        self.br_cond(&same, &bok, &bslow);

        self.start_block(&bok);
        self.br(&bdone);

        self.start_block(&bslow);
        let slow = slow(self);
        let bslow_end = self.cur_blk.clone();
        self.br(&bdone);

        self.start_block(&bdone);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi ptr [ {child}, %{bok} ], [ {slow}, %{bslow_end} ]"));
        r
    }

    /// レシーバのポインタを並べて取る（[`Self::emit_block_src`] の複数版・copy_alloc_speed_plan.md 7-18）。`items` は
    /// (クラス, 親か変数のハンドル, 入れ子なら親の属性)。戻り値は `items` と同じ順序の (ポインタ, 入れ子なら IC のセル)。
    /// どれかのクラスが直接読めるクラスでなければ何も出さずに `None`。
    ///
    /// 同じ親の変数から読んだばかりの入れ子のレシーバ（`self.pos` と `self.vel`）が 2 つ以上あり、どれもポインタを覚えてよい
    /// （[`Self::cacheable_field`]）なら、領域のどれかが空のとき `CB_ATTR_BLOCKS` の 1 回で全部の領域を埋める（親を 1 回
    /// たどる。1 件ごとの結果は `CB_ATTR_BLOCK` と同じ）。ほかは 1 つずつ。ポインタを取るコールバックは利用者のコードを走らせない
    /// ので、まとめて取る順の違いは見分けられない。
    pub(super) fn emit_block_srcs(&mut self, items: &[BlockItem]) -> Option<Vec<(String, Option<String>)>> {
        if items.iter().any(|(c, _, _, _)| !self.has_direct_table(c)) {
            return None;
        }
        // 親の変数ごとの組: (変数の領域, items の位置)。同じ (変数, 属性) は 2 つ目から 1 つずつの側（埋まった領域を読む）
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for (i, (class, h, a, pc)) in items.iter().enumerate() {
            let Some(a) = a else { continue };
            // 親のブロックのスロットから読める子はまとめない（コールバックを呼ばない・3-1 の ⅰ）
            if pc.as_deref().is_some_and(|pc| self.inst_slot_of(pc, a, class).is_some()) {
                continue;
            }
            let Some(al) = self.fresh_var_of(h) else { continue };
            if self.ap_vars.get(&(al.clone(), a.clone())).is_some_and(|(_, c)| c != class) {
                continue; // 同じ (変数, 属性) を別のクラスとして覚えている: 覚えない（1 つずつ・毎回呼ぶ）
            }
            match groups.iter_mut().find(|(g, _)| *g == al) {
                Some((_, v)) if v.iter().any(|&j| items[j].2.as_deref() == Some(a.as_str())) => {}
                Some((_, v)) => v.push(i),
                None => groups.push((al, vec![i])),
            }
        }
        let mut out: Vec<Option<(String, Option<String>)>> = vec![None; items.len()];
        for (_, idxs) in groups.iter().filter(|(_, v)| v.len() >= 2) {
            let got = self.emit_grouped_field_blocks(items, idxs);
            for (&i, g) in idxs.iter().zip(got) {
                out[i] = Some(g);
            }
        }
        for (i, (class, h, a, pc)) in items.iter().enumerate() {
            if out[i].is_some() {
                continue;
            }
            let src = match a {
                Some(a) => BlockSrc::Field { parent_h: h, attr: a, pclass: pc.as_deref() },
                None => BlockSrc::Handle(h),
            };
            out[i] = Some(self.emit_block_src(class, src)?);
        }
        Some(out.into_iter().map(|g| g.expect("every item has a block")).collect())
    }

    /// [`Self::emit_block_srcs`] の 1 つの組（同じ親の変数の、属性の違う入れ子のレシーバ `idxs`）のコード: 領域のどれかが空
    /// なら `CB_ATTR_BLOCKS` で全部埋め、領域からポインタを読む。件ごとの表（名前・IC のセル・クラスの表・クラスのセル）は DLL の
    /// 定数（`@_abN`）。外れた件は空のまま置くので、次の箇所が 1 つずつ取り直す（`load_or_fetch_block` と同じ）。
    fn emit_grouped_field_blocks(&mut self, items: &[BlockItem], idxs: &[usize]) -> Vec<(String, Option<String>)> {
        let n = idxs.len();
        let mut elems = Vec::with_capacity(n);
        let mut cells = Vec::with_capacity(n);
        let mut slots = Vec::with_capacity(n);
        for &i in idxs {
            let (class, h, a, _) = &items[i];
            let a = a.as_deref().expect("grouped items are nested receivers");
            let table = self.direct_class_desc(class).expect("checked by emit_block_srcs");
            let class_cell = self.ic_cell();
            let ic = self.ic_cell();
            let name = self.str_const(a.as_bytes());
            elems.push(format!("{{ ptr, i64, ptr, ptr, ptr }} {{ {name}, i64 {}, {ic}, {table}, {class_cell} }}", a.len()));
            slots.push(self.cacheable_field(h, a, class).expect("checked by emit_block_srcs"));
            cells.push(ic);
        }
        let table = format!("@_ab{}", self.ic_ctr);
        self.ic_ctr += 1;
        self.str_globals.push_str(&format!(
            "{table} = private constant [{n} x {{ ptr, i64, ptr, ptr, ptr }}] [{}], align 8\n",
            elems.join(", ")
        ));
        let outp = format!("%_abo{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{outp} = alloca [{n} x ptr], align 8"));
        let mut any: Option<String> = None;
        for slot in &slots {
            let p0 = self.fresh_reg();
            self.ec(&format!("{p0} = load ptr, ptr {slot}"));
            let empty = self.fresh_reg();
            self.ec(&format!("{empty} = icmp eq ptr {p0}, null"));
            any = Some(match any {
                None => empty,
                Some(prev) => {
                    let o = self.fresh_reg();
                    self.ec(&format!("{o} = or i1 {prev}, {empty}"));
                    o
                }
            });
        }
        let (bfetch, bhave) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&any.expect("a group has two items or more"), &bfetch, &bhave);
        self.start_block(&bfetch);
        let parent_h = items[idxs[0]].1.clone();
        self.call_cb(CB_ATTR_BLOCKS, &[
            format!("i64 {parent_h}"), format!("i32 {n}"), format!("ptr {table}"), format!("ptr {outp}"),
        ]);
        for (k, slot) in slots.iter().enumerate() {
            let at = self.fresh_reg();
            self.ec(&format!("{at} = getelementptr inbounds [{n} x ptr], ptr {outp}, i32 0, i32 {k}"));
            let p = self.fresh_reg();
            self.ec(&format!("{p} = load ptr, ptr {at}"));
            self.ec(&format!("store ptr {p}, ptr {slot}"));
        }
        self.br(&bhave);
        self.start_block(&bhave);
        slots
            .iter()
            .zip(cells)
            .map(|(slot, ic)| {
                let p = self.fresh_reg();
                self.ec(&format!("{p} = load ptr, ptr {slot}"));
                (p, Some(ic))
            })
            .collect()
    }

    /// ポインタの領域 `slot` が空のときだけ `cb`（`CB_INST_BLOCK` / `CB_ATTR_BLOCK`）を呼んで埋め、領域のポインタを返すコードを出す
    /// （8-5・7-13）。空（クラスが表のとおりでない・先に積まれたエラーがある）を返されたら空のまま置くので、次の箇所でまた呼ぶ。
    fn load_or_fetch_block(&mut self, slot: &str, cb: usize, args: &[String]) -> String {
        let p0 = self.fresh_reg();
        self.ec(&format!("{p0} = load ptr, ptr {slot}"));
        let empty = self.fresh_reg();
        self.ec(&format!("{empty} = icmp eq ptr {p0}, null"));
        let (bfetch, bhave) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&empty, &bfetch, &bhave);
        self.start_block(&bfetch);
        let p1 = self.call_cb(cb, args);
        self.ec(&format!("store ptr {p1}, ptr {slot}"));
        self.br(&bhave);
        self.start_block(&bhave);
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr {slot}"));
        p
    }

    /// 入れ子のレシーバ `a.b`（親のハンドル `h`・属性 `attr`・子のクラス `class`）のポインタを覚えてよいなら、その領域（初めてなら
    /// 関数の入口で空にした領域を作る）。覚えてよいのは、`h` が親の変数の今の値（[`Self::fresh_var_of`]）で、同じ
    /// （変数, 属性）を別のクラスとして覚えていないとき（copy_alloc_speed_plan.md 7-13）。
    ///
    /// 覚えたポインタが正しい条件と、その守り方（どちらも [`Self::finish_block_cache`] が捨てる命令を差し込む）:
    /// - **親の変数が同じインスタンスを指している間だけ使う。** 変数へ書いたら捨てる（8-5 と同じ）。
    /// - **親のフィールドが同じ子を持っている間だけ使う。** フィールドを差し替えるのはコールバック（代入・名前による呼び出し・
    ///   利用者のコード）と直接呼び出しだけで、ポインタを取るコールバックのほかの呼び出しの後で捨てる（#26 と同じ規則）。
    ///   ポインタへの直接の読み書きは数値のフィールドだけで、インスタンスを持つ slot（raw レイアウトでないクラスの slot）は変えない。
    /// - **子が生きていること。** 親のフィールドが持っている間は捨てられない。親は変数のスロットが生かしている。
    fn cacheable_field(&mut self, h: &str, attr: &str, class: &str) -> Option<String> {
        let al = self.fresh_var_of(h)?;
        let key = (al, attr.to_string());
        if let Some((slot, c)) = self.ap_vars.get(&key) {
            return (c == class).then(|| slot.clone());
        }
        let slot = format!("%_ap{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca ptr, align 8"));
        self.ea(&format!("store ptr null, ptr {slot}"));
        self.ap_vars.insert(key, (slot.clone(), class.to_string()));
        Some(slot)
    }

    /// raw レイアウトでないクラスの数値のフィールド `h.attr` のスロットのポインタ（speed_plan.md 2-5・D-7）。`h` がローカル変数の今の値
    /// （[`Self::fresh_var_of`]）のときだけ、ポインタを（変数, フィールド）ごとに覚えて使い回す。覚えられなければ何も出さずに `None`。
    /// ポインタが取れない（未初期化・`write` で可変でない・種類の違う値・IC が空・別のクラス）なら空で、呼ぶ側が今までのコールバックへ回す
    /// （そのとき**同じセル**を渡すと IC が埋まり、次から取れる）。
    ///
    /// ポインタは `boxed_fields` の値の中身（`Value::Int` / `Value::Float` の数）を指す。覚えたポインタが正しい条件と守り方は
    /// 入れ子のレシーバ（[`Self::cacheable_field`]・7-13）と同じ: 変数へ書いたら捨てる・ポインタを取るコールバックのほかの呼び出しの後で
    /// 捨てる（スロットの値の種類を変えるのも、インスタンスを捨てるのもその中だけ）。ポインタへの書き込みは同じ種類の数だけ。
    pub(super) fn slot_field_ptr(&mut self, class: &str, h: &str, attr: &str, ty: Ty, write: bool, cell: &str) -> Option<String> {
        if self.typed_mode || self.blk_mode || self.terminated {
            return None;
        }
        let (fty, mutable) = *self.slot_fields.get(&(class.to_string(), attr.to_string()))?;
        if fty != ty || (write && !mutable) {
            return None;
        }
        let al = self.fresh_var_of(h)?;
        if self.in_init && al == "%_al_self" {
            return None;
        }
        let key = (al, attr.to_string(), write);
        let slot = match self.fp_vars.get(&key) {
            Some(s) => s.clone(),
            None => {
                let slot = format!("%_fp{}", self.reg);
                self.reg += 1;
                self.ea(&format!("{slot} = alloca ptr, align 8"));
                self.ea(&format!("store ptr null, ptr {slot}"));
                self.fp_vars.insert(key, slot.clone());
                slot
            }
        };
        let name = self.str_const(attr.as_bytes());
        let cb = if write { CB_NUM_FIELD_PTR } else { CB_NUM_FIELD_READ_PTR };
        let args = [
            format!("i64 {h}"), name, format!("i32 {}", attr.len()), cell.to_string(), format!("i32 {}", i32::from(ty == Ty::Float)),
        ];
        Some(self.load_or_fetch_block(&slot, cb, &args))
    }

    /// `obj.attr` をスロットのポインタから読む（[`Self::slot_field_ptr`]）。出せなければ何も出さずに `None`。
    pub(super) fn emit_slot_read(&mut self, class: &str, h: &str, attr: &str, ty: Ty) -> Option<(String, Ty)> {
        let cell = self.ic_cell();
        let p = self.slot_field_ptr(class, h, attr, ty, false, &cell)?;
        let t = llvm_ty(ty);
        let (bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let empty = self.fresh_reg();
        self.ec(&format!("{empty} = icmp eq ptr {p}, null"));
        self.br_cond(&empty, &bslow, &bfast);
        self.start_block(&bfast);
        let fast = self.fresh_reg();
        self.ec(&format!("{fast} = load {t}, ptr {p}, align 8"));
        self.br(&bdone);
        self.start_block(&bslow);
        let name = self.str_const(attr.as_bytes());
        let cb = if ty == Ty::Float { CB_GET_FLOAT_FIELD_IC } else { CB_GET_INT_FIELD_IC };
        let slow = self.call_cb(cb, &[format!("i64 {h}"), name, format!("i32 {}", attr.len()), cell]);
        let bslow = self.cur_blk.clone();
        self.br(&bdone);
        self.start_block(&bdone);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi {t} [ {fast}, %{bfast} ], [ {slow}, %{bslow} ]"));
        Some((r, ty))
    }

    /// `obj.attr = v`（フィールドと同じ種類の生の数）をスロットのポインタへ書く。出せなければ何も出さずに `false`。
    pub(super) fn emit_slot_write(&mut self, class: &str, h: &str, attr: &str, v: &str, vt: Ty) -> bool {
        // 外れたときの経路が修飾しない名前で書くので、`x::T.f`（3-24 の ⅹ）は出さない
        if self.trait_fallback.is_some() {
            return false;
        }
        let cell = self.ic_cell();
        let Some(p) = self.slot_field_ptr(class, h, attr, vt, true, &cell) else { return false };
        let (bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let empty = self.fresh_reg();
        self.ec(&format!("{empty} = icmp eq ptr {p}, null"));
        self.br_cond(&empty, &bslow, &bfast);
        self.start_block(&bfast);
        self.ec(&format!("store {} {v}, ptr {p}, align 8", llvm_ty(vt)));
        self.br(&bdone);
        self.start_block(&bslow);
        let name = self.str_const(attr.as_bytes());
        let (cb, val) = match vt {
            Ty::Int => (CB_ASSIGN_INT_FIELD_IC, format!("i64 {v}")),
            _ => (CB_ASSIGN_FLOAT_FIELD_IC, format!("double {v}")),
        };
        self.call_cb(cb, &[format!("i64 {h}"), name, format!("i32 {}", attr.len()), val, cell]);
        self.br(&bdone);
        self.start_block(&bdone);
        true
    }

    /// 直接の経路から外れたときに使うレシーバのハンドル。入れ子のレシーバは、ここで初めて今までの読み出し（`CB_GET_ATTR_IC`）を
    /// 呼んでアリーナに積む（`CB_ATTR_BLOCK` と**同じ IC のセル**を渡す。外れた最初の 1 回でセルが埋まり、次から当たる）。
    pub(super) fn block_src_handle(&mut self, src: BlockSrc<'_>, ic: Option<String>) -> String {
        match src {
            BlockSrc::Handle(h) | BlockSrc::Block { h, .. } => h.to_string(),
            BlockSrc::Owned { p, h } => self.owned_inst_handle(p, h),
            BlockSrc::Gated { real, h, .. } => self.owned_inst_handle(real, h),
            BlockSrc::OwnedField { real, h, attr, .. } => {
                let ph = self.owned_inst_handle(real, h);
                let cell = ic.unwrap_or_else(|| self.ic_cell());
                let name = self.str_const(attr.as_bytes());
                self.call_cb(CB_GET_ATTR_IC, &[format!("i64 {ph}"), name, format!("i32 {}", attr.len()), cell])
            }
            BlockSrc::Field { parent_h, attr, .. } => {
                let cell = ic.unwrap_or_else(|| self.ic_cell());
                let name = self.str_const(attr.as_bytes());
                self.call_cb(CB_GET_ATTR_IC, &[format!("i64 {parent_h}"), name, format!("i32 {}", attr.len()), cell])
            }
        }
    }

    /// ハンドル `h` の指すインスタンスの先頭のブロックのポインタ（クラスが `class` の表のとおりでなければ空）を得るコードを出す
    /// （copy_alloc_speed_plan.md 8-3・8-5）。
    ///
    /// `h` がローカル変数から読んだばかりの値なら、**ポインタを変数ごとに覚えて使い回す**（8-5・D-13 ⑤）: 変数の隣にポインタの
    /// 領域（関数の入口で空）を持ち、空のときだけ `CB_INST_BLOCK` を呼ぶ。そうでなければ毎回呼ぶ。
    ///
    /// 覚えたポインタが正しい条件と、その守り方:
    /// - **変数が同じ値を指している間だけ使う。** 変数へ書いたら捨てる。書き込みは 1 つ残らず変数の領域への `store` なので、
    ///   関数を出力するときに本体の文面を走査し、その `store` の直後へ「ポインタを捨てる」命令を差し込む
    ///   （[`Self::finish_block_cache`]。書き込みを出す側の関数にフラグを足す方式だと、足し忘れた 1 か所が解放済みのポインタを読む）。
    /// - **`h` が変数の今の値であること。** `h` を読んだ `load` の後に、その変数への `store` が 1 つも出ていないときだけ覚える
    ///   （`x.f = block: x = other ..` のように、レシーバを読んだ後で値の評価が変数を差し替える式は覚えない）。
    /// - **ポインタの指すブロックが生きていること。** 変数のスロット（アリーナ）がインスタンスを持っている間、ブロックは動かず解放されない。
    ///   反復の巻き戻しは残す変数のスロットを積み直して変数へ書き戻す（= `store` なので捨てる）。残さない変数は次に使う前に代入される。
    ///   外部言語の `T*` の書き戻しは、インタープリタが作った別のスロットへ書き、結果は値として呼ぶ側へ返る
    ///   （生成コードの変数のスロットは差し替えられない・`eval/native.rs`）。
    /// - **1 つの変数に 1 つのクラス。** 同じ変数を別のクラスとして読む箇所は覚えない（毎回呼ぶ）。
    /// - **取ってから、ポインタを取るコールバックのほかに何も呼んでいないこと**（known_bugs.md #26）。ほかの呼び出しはエラーを
    ///   積みうるので、その直後で捨てる（これも [`Self::finish_block_cache`]）。ポインタを取り直すコールバックが、先に積まれた
    ///   エラーを見て空を返し、従来の経路（エラーがあれば何もしない）へ回す。
    pub(super) fn emit_block_ptr(&mut self, class: &str, h: &str) -> Option<String> {
        let table = self.direct_class_desc(class)?;
        let cell = self.ic_cell();
        let args = [format!("i64 {h}"), table, cell];
        let Some(al) = self.cacheable_var(h, class) else {
            return Some(self.call_cb(CB_INST_BLOCK, &args));
        };
        let ip = format!("%_ip_{}", &al["%_al_".len()..]);
        if !self.ip_vars.contains_key(&al) {
            self.ea(&format!("{ip} = alloca ptr, align 8"));
            self.ea(&format!("store ptr null, ptr {ip}"));
            self.ip_vars.insert(al, (ip.clone(), class.to_string()));
        }
        Some(self.load_or_fetch_var_block(&ip, &args))
    }

    /// 変数の値のブロックの領域 `ip`（`%_ip_x`）から読む。空なら `CB_INST_BLOCK` で取り直す（クラスが表と違えば空が返り、呼ぶ側は従来の経路へ
    /// 回る）。領域は呼び出しの後も捨てない（[`Self::finish_block_cache`]・object_memory_plan.md 3-1 の ⅱ）。
    fn load_or_fetch_var_block(&mut self, ip: &str, args: &[String]) -> String {
        let p0 = self.fresh_reg();
        self.ec(&format!("{p0} = load ptr, ptr {ip}"));
        let empty = self.fresh_reg();
        self.ec(&format!("{empty} = icmp eq ptr {p0}, null"));
        let (bfetch, bhave) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&empty, &bfetch, &bhave);
        self.start_block(&bfetch);
        let p1 = self.call_cb(CB_INST_BLOCK, args);
        self.ec(&format!("store ptr {p1}, ptr {ip}"));
        self.br(&bhave);
        self.start_block(&bhave);
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr {ip}"));
        p
    }

    /// 変数の領域 `al`（`%_al_x`）が今持っている値のブロックのポインタ `p`（クラス `class` として取った）を、ポインタの領域（[`Self::emit_block_ptr`]）
    /// に入れる（関数の入口で仮引数のポインタを 1 回取ったとき・object_memory_plan.md 3-1 の ⅰ）。同じ変数を別のクラスで覚えていれば何もしない。
    /// 捨てる規則は [`Self::emit_block_ptr`] と同じ（[`Self::finish_block_cache`] が、変数へ書いた後とほかの呼び出しの後に空にする）。
    pub(super) fn seed_block_cache(&mut self, al: &str, class: &str, p: &str) {
        if !self.locals.values().any(|(a, _)| a == al) {
            return;
        }
        let ip = match self.ip_vars.get(al) {
            Some((_, c)) if c != class => return,
            Some((ip, _)) => ip.clone(),
            None => {
                let ip = format!("%_ip_{}", &al["%_al_".len()..]);
                self.ea(&format!("{ip} = alloca ptr, align 8"));
                self.ea(&format!("store ptr null, ptr {ip}"));
                self.ip_vars.insert(al.to_string(), (ip.clone(), class.to_string()));
                ip
            }
        };
        self.ec(&format!("store ptr {p}, ptr {ip}"));
    }

    /// `h` が「ローカル変数の領域から読んだばかりで、その後その変数へ書いていない値」なら、その領域（`%_al_x`）。
    /// 別のクラスで覚えた変数は `None`（[`Self::emit_block_ptr`] の 2 つ目と 4 つ目の条件）。
    fn cacheable_var(&self, h: &str, class: &str) -> Option<String> {
        let al = self.fresh_var_of(h)?;
        match self.ip_vars.get(&al) {
            Some((_, c)) if c != class => None,
            _ => Some(al),
        }
    }

    /// `h` が「ローカル変数の領域から読んだばかりで、その後その変数へ書いていない値」なら、その領域（`%_al_x`）。
    /// 生成済みの本体の文面から決める（`h` を定義した `load` の後に、その領域への `store` が無いこと）。
    pub(super) fn fresh_var_of(&self, h: &str) -> Option<String> {
        let def = format!("  {h} = load i64, ptr ");
        let at = self.code_buf.rfind(&def)?;
        let rest = &self.code_buf[at + def.len()..];
        let (al, after) = rest.split_once('\n')?;
        if !al.starts_with("%_al_") {
            return None;
        }
        let store_tail = format!(", ptr {al}");
        if after.lines().any(|l| l.trim_start().starts_with("store ") && l.ends_with(&store_tail)) {
            return None;
        }
        Some(al.to_string())
    }

    /// 関数の本体を出力する直前に呼ぶ（8-5）: ポインタを覚えた変数の領域への `store` の直後に、ポインタの領域を空にする
    /// 命令を差し込む。変数の領域が `load` / `store` 以外（呼び出しの引数など）に出てきた行の後にも差し込む
    /// （領域のポインタを外へ渡す所は今は無いが、できたときに古いポインタを読まないように）。
    ///
    /// **ポインタを取るコールバック（`CB_INST_BLOCK` / `CB_ATTR_BLOCK`）と LLVM の組み込み以外の `call` の直後でも、覚えた
    /// 子のポインタを全部捨てる**: ほかのコールバック（と直接呼び出し）は親のフィールドを差し替えうる。
    /// ⚠ 呼び出しがエラーを積んだときは、その直後に抜ける（[`Self::check_cb_error`]・object_memory_plan.md 4-3 の ⅰ）ので、覚えたポインタを使って
    ///   エラーの後に書くことは無い（known_bugs.md #26。以前は続きを走っていたので、呼び出しのたびにフラグを読んで領域を空にしていた）。
    /// どのコールバックかは文面から引く（`getelementptr inbounds %ArCallbacks, .., i32 N` → `load` → `call`・
    /// [`cb_field_of_call`]）。引けない呼び出し（関数の値・トランポリン・直接呼び出し）は捨てる側に倒す。
    ///
    /// 入れ子のレシーバのポインタ（`ap_vars`・7-13）も同じ規則で捨てる: 親の変数へ書いたとき（親が別のインスタンスになる）と、
    /// ほかの呼び出しの後（親のフィールドが差し替えられうる）。
    pub(super) fn finish_block_cache(&mut self) {
        // エラーで抜ける経路の共通の区画（`emit_fn_return_after_error`）を、本体の後ろに出す
        for (al, label) in std::mem::take(&mut self.err_exits) {
            self.start_block(&label);
            self.drop_iters_from_al(&al);
            self.ret_exc();
        }
        let for_mark = format!("  {} ", super::stmt::FOR_BLOCK_MARK);
        if self.ip_vars.is_empty() && self.ap_vars.is_empty() && self.fp_vars.is_empty() {
            if self.code_buf.contains(&for_mark) {
                self.code_buf = self.code_buf.lines().filter(|l| !l.starts_with(&for_mark)).map(|l| format!("{l}\n")).collect();
            }
            return;
        }
        // ループ変数のブロックの領域（3-1 の ⅱ の ⑤・`FOR_BLOCK_MARK` を替える先）
        let var_slots: HashMap<String, (String, String)> = self.ip_vars.clone().into_iter().collect();
        // (変数の領域, ポインタの領域, 呼び出しの後で捨てるか)。入れ子のレシーバは親の変数の領域で並べる。差し込む順を決めるために
        // 並べ替える（表から取り出す順は実行ごとに変わり、生成 IR が毎回違ってしまう）。
        // 変数の値のブロック（`%_ip_x`）は呼び出しの後も捨てない（object_memory_plan.md 3-1 の ⅱ）: ブロックは変数のスロット（アリーナ）が生かしていて、
        // 変数へ書くまで同じインスタンスを指す。子のブロック（`%_apN`）と値のポインタ（`fp_vars`）は、呼び出しが親のフィールドを差し替えうるので捨てる。
        let mut vars: Vec<(String, String, bool)> = self.ip_vars.drain().map(|(al, (ip, _))| (al, ip, false)).collect();
        vars.extend(self.ap_vars.drain().map(|((al, _), (ap, _))| (al, ap, true)));
        vars.extend(self.fp_vars.drain().map(|((al, _, _), fp)| (al, fp, true)));
        vars.sort();
        let mut out = String::with_capacity(self.code_buf.len() + 64);
        let mut cb_regs: HashMap<String, usize> = HashMap::new();
        for line in self.code_buf.lines() {
            if let Some(rest) = line.strip_prefix(&for_mark) {
                // `<変数の領域> <クラス> <ブロック>`: 同じクラスで覚えた領域があればブロックを入れる（変数への `store` の後に領域を空にする
                // 命令が入った後）。無ければ消す
                let mut parts = rest.split(' ');
                if let (Some(al), Some(class), Some(b)) = (parts.next(), parts.next(), parts.next()) {
                    if var_slots.get(al).is_some_and(|(_, c)| c == class) {
                        out.push_str(&format!("  store ptr {b}, ptr {}\n", var_slots[al].0));
                    }
                }
                continue;
            }
            out.push_str(line);
            out.push('\n');
            let body = line.trim_start();
            if let Some(callee) = cb_field_of_call(body, &mut cb_regs) {
                if !matches!(callee, CallKind::KeepsBlocks) {
                    for (_, ip, _) in vars.iter().filter(|(_, _, after_calls)| *after_calls) {
                        out.push_str(&format!("  store ptr null, ptr {ip}\n"));
                    }
                    continue;
                }
            }
            for (al, ip, _) in &vars {
                let writes = if body.starts_with("store ") {
                    line.ends_with(&format!(", ptr {al}"))
                } else if body.contains(" = load ") {
                    false
                } else {
                    // 領域の名前そのもの（`%_al_x` の後に名前の続きが無い）が出てくる行
                    line.match_indices(al.as_str()).any(|(i, _)| {
                        !line[i + al.len()..].starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '.')
                    })
                };
                if writes {
                    out.push_str(&format!("  store ptr null, ptr {ip}\n"));
                }
            }
        }
        self.code_buf = out;
    }

    /// ブロック `p`（空でない）の管理用の 8 バイト（バイト 0〜7）を見て、借用の確かめ（D-1・object_memory_plan.md 3-12）が通るかの `i1` を出す: `write` なら
    /// 誰も借りていない（書きのフラグも読みの数も無い・[`block::BORROW_BITS`]）、ほかは書くために借りている者がいない（管理用の 8 バイトが負でない）。
    /// 通らなければ呼ぶ側が今までのコールバックへ回り、そちらが借りて今までと同じエラーにする。
    /// ⚠ ふつうの読み込みにする（LLVM がループの外へ出したりまとめたりできる）。フラグを立てるのは Rust の側だけで、同じスレッドでは生成コードを
    ///   呼ぶ前に下ろしている。ほかのスレッドが立てうるのは共有中の値だけで、その書き込みはもともと利用者の責任（D-2）なので、確かめは
    ///   できる範囲でよい。
    /// ⚠ 書くために借りていないと確かめ済みのブロック（[`GenCtx::read_checked_blocks`]）の読みの確かめは出さない（真）。
    ///
    /// [`block::BORROW_BITS`]: crate::interpreter::value::block::BORROW_BITS
    pub(super) fn emit_borrow_ok(&mut self, p: &str, write: bool) -> String {
        if !write && self.read_checked_blocks.contains(p) {
            return "true".to_string();
        }
        let w = self.fresh_reg();
        self.ec(&format!("{w} = load i64, ptr {p}, align 8"));
        let ok = self.fresh_reg();
        if write {
            let m = self.fresh_reg();
            // LLVM の整数の定数は符号つきの 10 進で書く
            self.ec(&format!("{m} = and i64 {w}, {}", crate::interpreter::value::block::BORROW_BITS as i64));
            self.ec(&format!("{ok} = icmp eq i64 {m}, 0"));
        } else {
            self.ec(&format!("{ok} = icmp sge i64 {w}, 0"));
        }
        ok
    }

    /// ブロック `p` の管理用の 8 バイトに書き・読みの借用のフラグと共有中のフラグが無いかの `i1`（ポインタを持つ値をスロットへ書く前の確かめ: 共有中の親へ入れる
    /// 値には共有中のフラグを立てる必要があり、それは従来の経路がする）。
    pub(super) fn emit_unshared_free(&mut self, p: &str) -> String {
        use crate::interpreter::value::mgmt;
        let (w, f, free) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{w} = load atomic i64, ptr {p} monotonic, align 8"));
        // LLVM の整数の定数は符号つきの 10 進で書く
        self.ec(&format!("{f} = and i64 {w}, {}", (mgmt::WRITE | mgmt::SHARED | mgmt::READ_MASK) as i64));
        self.ec(&format!("{free} = icmp eq i64 {f}, 0"));
        free
    }

    /// インスタンスの先頭のブロック `p` の flags の 8 バイト（初期化のフラグ・不変のフラグ・`block::FLAGS_WORD`）のポインタを出す。
    /// ⚠ ブロックの先頭は管理用の 8 バイトで、flags はバイト 16〜23（object_memory_plan.md 2-1）。flags を読み書きするコードは必ずここを通すこと。
    ///
    /// 例: `let fp = self.block_flags_ptr(&p); self.ec(&format!("{head} = load i64, ptr {fp}, align 8"));`
    pub(super) fn block_flags_ptr(&mut self, p: &str) -> String {
        let r = self.fresh_reg();
        self.ec(&format!(
            "{r} = getelementptr inbounds i8, ptr {p}, i64 {}",
            crate::interpreter::value::block::FLAGS_OFFSET
        ));
        r
    }

    /// インスタンスの先頭のブロック `p` のクラスの型記述子のポインタ（`block::CLASS_WORD`）を `i64` で読む（ガードの照合・2-1）。
    pub(super) fn load_block_class(&mut self, p: &str) -> String {
        let cp = self.fresh_reg();
        self.ec(&format!(
            "{cp} = getelementptr inbounds i8, ptr {p}, i64 {}",
            crate::interpreter::value::block::CLASS_OFFSET
        ));
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load i64, ptr {cp}, align 8"));
        r
    }

    /// `obj.attr`（数値のフィールド）を**ポインタから直接読む**（copy_alloc_speed_plan.md 8-3・D-9・D-13）。出せなければ
    /// 何も出さずに `None`（呼ぶ側が [`Self::emit_attr_read`] を使う）。
    ///
    /// 出せるのは、レシーバのクラス `class` がこのモジュールの raw レイアウトのクラスで、フィールドの幅が読む型 `ty` に合うとき
    /// （整数の幅 → `Int`・`float32` / `float` → `Float`）。出すコード:
    /// 1. 先頭のブロックのポインタを得る（[`Self::emit_block_ptr`]: `CB_INST_BLOCK`。レシーバがローカル変数なら覚えたポインタを使い回す）。
    ///    インスタンスのクラスが表のとおりでなければ空（注釈が外れた・private のフィールドがある・別のモジュールの同じ名前のクラス）
    /// 2. 先頭の 8 バイトの初期化のフラグを見る
    /// 3. 立っていれば、ブロックの先頭から静的に決めた位置を、幅どおりに読んで広げる（`InstanceData::field_value` と同じ変換）
    /// 4. ポインタが空・未初期化なら今までのコールバック（[`Self::emit_attr_read`]。結果もエラーの文面も今までと同じ）
    ///
    /// ⚠ 位置・幅・フラグの bit は `interpreter::value::block` と `RawLayout` から取る（レイアウトの定義は 1 か所・8-2）。
    pub(super) fn emit_direct_read(&mut self, class: &str, src: BlockSrc<'_>, attr: &str, ty: Ty) -> Option<(String, Ty)> {
        use crate::interpreter::value::block;
        let (idx, desc, (ity, ext)) = self.direct_read_plan(class, attr, ty)?;
        let offset = block::field_offset(desc.byte_offset);
        let init_bit = block::init_bit(idx);
        let t = llvm_ty(ty);

        let (p, ic) = self.emit_block_src(class, src)?;
        let (bchk, bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {p}, null"));
        self.br_cond(&isnull, &bslow, &bchk);

        self.start_block(&bchk);
        let flp = self.block_flags_ptr(&p);
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        let bit = self.fresh_reg();
        self.ec(&format!("{bit} = and i64 {head}, {init_bit}"));
        let inited = self.fresh_reg();
        self.ec(&format!("{inited} = icmp ne i64 {bit}, 0"));
        // 書くために借りている者がいない（3-12）
        let free = self.emit_borrow_ok(&p, false);
        let ok = self.fresh_reg();
        self.ec(&format!("{ok} = and i1 {inited}, {free}"));
        self.br_cond(&ok, &bfast, &bslow);

        self.start_block(&bfast);
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        let rawv = self.fresh_reg();
        self.ec(&format!("{rawv} = load {ity}, ptr {fp}, align {}", desc.width.byte_width()));
        let fast = match ext {
            None => rawv,
            Some(op) => {
                let w = self.fresh_reg();
                self.ec(&format!("{w} = {op} {ity} {rawv} to {t}"));
                w
            }
        };
        self.br(&bdone);

        self.start_block(&bslow);
        // 入れ子のレシーバの外れは `a.b` を積むが、結果は生の数なので経路の中で巻き戻す（積む箇所に数えない・7-17）
        let region = matches!(src, BlockSrc::Field { .. } | BlockSrc::Owned { .. } | BlockSrc::OwnedField { .. } | BlockSrc::Gated { .. }).then(|| self.begin_fallback_region()).flatten();
        let h = self.block_src_handle(src, ic);
        let (slow, _) = self.emit_attr_read(&h, attr, Some(ty));
        self.end_fallback_region(region);
        let bslow = self.cur_blk.clone();
        self.br(&bdone);

        self.start_block(&bdone);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi {t} [ {fast}, %{bfast} ], [ {slow}, %{bslow} ]"));
        Some((r, ty))
    }

    /// `obj.attr = v`（数値のフィールド・`v` は `int` / `float` の生値）を**ポインタへ直接書く**（copy_alloc_speed_plan.md 8-4・
    /// D-13 ③）。出せなければ何も出さずに `false`（呼ぶ側が [`Self::emit_attr_assign_typed`] を使う）。
    ///
    /// 出せるのは、レシーバのクラス `class` がこのモジュールの raw レイアウトのクラスで、フィールドが `mut`、値の型がフィールドに
    /// 入るとき（`int` → 整数の幅・`float` → 小数の幅・`int` → 小数の幅は変換する。`InstanceData::store_field` と同じ規則）。
    /// `let` のフィールドと、入らない型（`float` を整数のフィールドへ）は静的に分かるので直接の経路を出さない（今までの
    /// コールバックがエラーにする）。出すコード:
    /// 1. `CB_INST_BLOCK` で先頭のブロックのポインタを得る（クラスが表のとおりでなければ空。表は `mut` かどうかも照合する）
    /// 2. 先頭の 8 バイトの不変のフラグを見る。立っていれば今までのコールバック（エラーの文面を保つ）
    /// 3. 値を幅に合わせて（切り詰め・変換）書き、初期化のフラグを立てる
    /// スロットを持つクラスは、スロットが初期化されていなければ（`__init__` の最初の書き込み）可変のフラグも書く（`InstanceData::put_slot` と同じ・
    /// object_memory_plan.md 3-24 の ⅷ）。`let` のスロットへは初期化されていないときだけ書く（初期化済みなら従来の経路がエラーにする）。
    /// ⚠ 書き込みの IC が当たったときに省いている検査（定数のクラス変数・`static mut`・setter・アクセスの検査）は、
    ///   クラスが表のとおり（ふつうのフィールド）と確かめてあるので要らない。
    pub(super) fn emit_direct_write(&mut self, class: &str, src: BlockSrc<'_>, attr: &str, v: &str, vt: Ty) -> bool {
        use crate::interpreter::value::block;
        let (plan, mutable) = match self.direct_write_plan(class, attr, vt) {
            Some(plan) => (plan, true),
            None => match self.let_slot_first_write(class, attr, vt) {
                Some(plan) => (plan, false),
                None => return false,
            },
        };
        let (idx, desc, (ity, conv)) = plan;
        let slot_class = self.is_slot_class(class);
        let offset = block::field_offset(desc.byte_offset);
        let init_bit = block::init_bit(idx);
        let Some((p, ic)) = self.emit_block_src(class, src) else { return false };
        let (bchk, bfast, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {p}, null"));
        self.br_cond(&isnull, &bslow, &bchk);

        self.start_block(&bchk);
        let flp = self.block_flags_ptr(&p);
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        // 不変のフラグがクリアされていること。`let` のスロットは初期化のフラグもクリアされていること（最初の書き込みだけ・3-24 の ⅷ）
        let clear = if mutable { 0 } else { init_bit };
        let imm = self.fresh_reg();
        // LLVM の整数の定数は符号つきの 10 進で書く
        self.ec(&format!("{imm} = and i64 {head}, {}", (block::IMMUTABLE | clear) as i64));
        let frozen = self.fresh_reg();
        self.ec(&format!("{frozen} = icmp ne i64 {imm}, 0"));
        // 誰も借りていない（3-12）
        let free = self.emit_borrow_ok(&p, true);
        let busy = self.fresh_reg();
        self.ec(&format!("{busy} = xor i1 {free}, true"));
        let stop = self.fresh_reg();
        self.ec(&format!("{stop} = or i1 {frozen}, {busy}"));
        self.br_cond(&stop, &bslow, &bfast);

        self.start_block(&bfast);
        let stored = match conv {
            None => v.to_string(),
            Some(op) => {
                let c = self.fresh_reg();
                self.ec(&format!("{c} = {op} {v} to {ity}"));
                c
            }
        };
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        self.ec(&format!("store {ity} {stored}, ptr {fp}, align {}", desc.width.byte_width()));
        if slot_class {
            // スロットが初期化されていなければ、可変のフラグを宣言のとおりに書く（初期化済みのスロットのフラグは宣言のとおり・不変のフラグがクリアされている）
            self.emit_first_write_mut_bit(class, &p, &head, idx, mutable);
        }
        let head2 = self.fresh_reg();
        self.ec(&format!("{head2} = or i64 {head}, {init_bit}"));
        self.ec(&format!("store i64 {head2}, ptr {flp}, align 8"));
        self.br(&bdone);

        self.start_block(&bslow);
        // 入れ子のレシーバの外れは `a.b` を積むが、結果は無いので経路の中で巻き戻す（7-17）
        let region = matches!(src, BlockSrc::Field { .. } | BlockSrc::Owned { .. } | BlockSrc::OwnedField { .. } | BlockSrc::Gated { .. }).then(|| self.begin_fallback_region()).flatten();
        let h = self.block_src_handle(src, ic);
        self.emit_attr_assign_typed(&h, attr, v, vt);
        self.end_fallback_region(region);
        self.br(&bdone);

        self.start_block(&bdone);
        true
    }

    /// スロットを持つクラス `class` のブロック `p`（先頭のバイト 16〜23 を読んだ値が `head`）のスロット `idx` が初期化されていなければ、可変のフラグを `mutable` にする
    /// コードを出す（`InstanceData::put_slot` が最初の書き込みで書くフラグ・object_memory_plan.md 3-24 の ⅷ）。フラグの 8 バイトはプレフィックスの前
    /// （`prefix_layout::mut_word_offset`）。
    pub(super) fn emit_first_write_mut_bit(&mut self, class: &str, p: &str, head: &str, idx: usize, mutable: bool) {
        use crate::interpreter::value::{block, prefix_layout};
        let slots = self.slot_classes.get(class).expect("a class with slots").slots.len();
        let off = prefix_layout::mut_word_offset(slots, idx);
        let was = self.fresh_reg();
        self.ec(&format!("{was} = and i64 {head}, {}", block::init_bit(idx)));
        let fresh = self.fresh_reg();
        self.ec(&format!("{fresh} = icmp eq i64 {was}, 0"));
        let (bset, bjoin) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&fresh, &bset, &bjoin);
        self.start_block(&bset);
        let mp = self.fresh_reg();
        self.ec(&format!("{mp} = getelementptr inbounds i8, ptr {p}, i64 {off}"));
        let w = self.fresh_reg();
        self.ec(&format!("{w} = load i64, ptr {mp}, align 8"));
        let bit = 1u64 << (idx % 64);
        let w2 = self.fresh_reg();
        match mutable {
            true => self.ec(&format!("{w2} = or i64 {w}, {}", bit as i64)),
            false => self.ec(&format!("{w2} = and i64 {w}, {}", !bit as i64)),
        }
        self.ec(&format!("store i64 {w2}, ptr {mp}, align 8"));
        self.br(&bjoin);
        self.start_block(&bjoin);
    }

    /// スロットを持つクラス `class` のタグ付きのスロット（`Any`・Union などのフィールド・D-13）`attr` へ、型 `vt` の値 `v` を
    /// ポインタで書けるか（書けるなら (slot, ブロックの先頭からの位置)）。フィールドが `mut` で、値が数・真偽値・`None`（ハンドルの定数 `0`）で、
    /// 宣言の型がその値を受けるとき（`Any`・その型を含む Union）だけ。格納の規則（`InstanceData::store_field`）はタグ付きのスロットの値を
    /// 変えずに置く（`int` は `float` にしない）ので、生成コードも値のタグのまま置く（object_memory_plan.md 3-21 の ⅷ）。
    ///
    /// 例: `mut u: Optional[int]` へ `int` は書ける・`float` は書けない（静的なエラー）、`mut a: Any` へは数・真偽値・`None` が書ける
    pub(super) fn tagged_write_slot(&self, class: &str, attr: &str, v: &str, vt: Ty) -> Option<(usize, usize)> {
        if self.terminated {
            return None;
        }
        self.tagged_slot_accepting(class, attr, &Self::tagged_scalar_ty(v, vt)?)
    }

    /// 型 `vt` の値 `v` がタグ付きのスロットへ中身の 8 バイトのまま書ける値（数・真偽値・`None`）なら、その型。ハンドルはほかの値なので `None`。
    pub(super) fn tagged_scalar_ty(v: &str, vt: Ty) -> Option<crate::type_check::InferredType> {
        use crate::type_check::InferredType as T;
        Some(match vt {
            Ty::Int => T::Int,
            Ty::Float => T::Float,
            // 真偽値はハンドルの定数（`TL_TRUE` = 1 / `TL_FALSE` = 2・リテラルの `True` / `False` もこの形）・`None` は 0
            Ty::Bool => T::Bool,
            Ty::Handle if v == "0" => T::None,
            Ty::Handle if v == "1" || v == "2" => T::Bool,
            Ty::Handle => return None,
        })
    }

    /// [`Self::tagged_scalar_ty`] の値 `v` の (タグ, 中身の 8 バイト) を出す: 整数はそのまま、浮動小数点数はビット列、真偽値は 1 / 0、`None` は 0。
    pub(super) fn emit_tagged_scalar_body(&mut self, v: &str, vt: Ty) -> (u64, String) {
        use crate::interpreter::value::tagged_tag as tag;
        match vt {
            Ty::Int => (tag::INT, v.to_string()),
            Ty::Float => {
                let b = self.fresh_reg();
                self.ec(&format!("{b} = bitcast double {v} to i64"));
                (tag::FLOAT, b)
            }
            Ty::Bool => {
                // 比較などの結果の真偽値は `i1`（[`Ty::Bool`]）。スロットの中身は 1 / 0
                // ⚠ 3-21 の ⅷ はここで `icmp eq i64` と書いていて、`obj.f = a == b` を含むモジュールは clang が通らず機械語なしの
                // .arc になっていた（3-21 の ⅺ で見つけた）
                let b = self.fresh_reg();
                self.ec(&format!("{b} = zext i1 {v} to i64"));
                (tag::BOOL, b)
            }
            Ty::Handle if v == "1" => (tag::BOOL, "1".to_string()),
            Ty::Handle if v == "2" => (tag::BOOL, "0".to_string()),
            Ty::Handle => (tag::NONE, "0".to_string()),
        }
    }

    /// スロットを持つクラス `class` の `mut` のタグ付きのスロット `attr` の宣言の型が、型 `want` の値を変えずに受けるなら
    /// (slot, ブロックの先頭からの位置)。受けるのは `Any` と、`want` そのものを含む Union だけ（親のクラス・トレイトを含む Union は外す）。
    ///
    /// 例: `mut next: Union[Node, None]` は `NamedInstance("Node")` と `None` を受ける・`mut a: Any` はどれも受ける
    pub(super) fn tagged_slot_accepting(&self, class: &str, attr: &str, want: &crate::type_check::InferredType) -> Option<(usize, usize)> {
        use crate::interpreter::value::block;
        let sc = self.slot_classes.get(class)?;
        let idx = sc.fields.iter().position(|(n, _)| n == attr)?;
        if !sc.fields[idx].1 {
            return None;
        }
        self.tagged_field_accepts(class, idx, want).then(|| (idx, block::field_offset(sc.slots[idx].word as usize * 8)))
    }

    /// スロットを持つクラス `class` の `idx` 番目のフィールドがタグ付きのスロットで、宣言の型が型 `want` の値を変えずに受けるか（`Any` と、`want` そのものを
    /// 含む Union と、`want` そのもの〔`tuple[int, str]` のスロットへ同じ型のタプル・3-21 の ⅻ〕だけ）。`mut` かは問わない（生成の初期化は `let` のスロットにも書く・3-21 の ⅺ）。
    pub(super) fn tagged_field_accepts(&self, class: &str, idx: usize, want: &crate::type_check::InferredType) -> bool {
        use crate::interpreter::value::SlotKind;
        use crate::type_check::InferredType as T;
        let Some(sc) = self.slot_classes.get(class) else { return false };
        let (Some(d), Some((name, _))) = (sc.slots.get(idx), sc.fields.get(idx)) else { return false };
        if d.kind != SlotKind::Val {
            return false;
        }
        let Some(ann) = self.all_class_fields.get(class).and_then(|fs| fs.iter().find(|(n, _)| n == name)) else { return false };
        match T::from_ann(&ann.1) {
            Some(T::Any) => true,
            Some(T::Union(members)) => members.contains(want),
            Some(t) => t == *want,
            None => false,
        }
    }

    /// `obj.attr = v`（レシーバのクラス `class`・値は数・真偽値・`None`）を、タグ付きのスロットへ**ポインタで書く**（[`Self::tagged_write_slot`]・
    /// object_memory_plan.md 3-21 の ⅷ）。出せなければ何も出さずに `false`。出すコード:
    /// 1. ブロックのポインタを得る（[`Self::emit_block_src`]・クラスが表のとおりでなければ空 → 今までのコールバック）
    /// 2. スロットが初期化済みで、インスタンスが不変でなく、誰も借りていないこと（[`Self::emit_direct_write`] と同じ）
    /// 3. 前の値の 16 バイトを読み、タグと中身を書き、前の値がポインタかボックス（タグが `BOOL` より大きい）なら `@_ar_tagged_drop` で捨てる（[`Self::emit_drop_tagged`]・3-22 の ⅳ）
    ///    （新しい値を置いてから捨てる）
    pub(super) fn emit_tagged_write(&mut self, class: &str, src: BlockSrc<'_>, attr: &str, v: &str, vt: Ty) -> bool {
        use crate::interpreter::value::{block, tagged_tag as tag};
        let Some((idx, offset)) = self.tagged_write_slot(class, attr, v, vt) else { return false };
        let init_bit = block::init_bit(idx);
        let Some((p, ic)) = self.emit_block_src(class, src) else { return false };
        let (bchk, bfast, bdrop, bslow, bdone) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {p}, null"));
        self.br_cond(&isnull, &bslow, &bchk);

        self.start_block(&bchk);
        let flp = self.block_flags_ptr(&p);
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        let imm = self.fresh_reg();
        // LLVM の整数の定数は符号つきの 10 進で書く
        self.ec(&format!("{imm} = and i64 {head}, {}", (block::IMMUTABLE | init_bit) as i64));
        let frozen = self.fresh_reg();
        self.ec(&format!("{frozen} = icmp ne i64 {imm}, {}", init_bit as i64));
        let free = self.emit_borrow_ok(&p, true);
        let busy = self.fresh_reg();
        self.ec(&format!("{busy} = xor i1 {free}, true"));
        let stop = self.fresh_reg();
        self.ec(&format!("{stop} = or i1 {frozen}, {busy}"));
        self.br_cond(&stop, &bslow, &bfast);

        self.start_block(&bfast);
        let (t, body) = self.emit_tagged_scalar_body(v, vt);
        let tp = self.fresh_reg();
        self.ec(&format!("{tp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
        let bp = self.fresh_reg();
        self.ec(&format!("{bp} = getelementptr inbounds i8, ptr {p}, i64 {}", offset + 8));
        let old_t = self.fresh_reg();
        self.ec(&format!("{old_t} = load i64, ptr {tp}, align 8"));
        let old_b = self.fresh_reg();
        self.ec(&format!("{old_b} = load i64, ptr {bp}, align 8"));
        self.ec(&format!("store i64 {body}, ptr {bp}, align 8"));
        self.ec(&format!("store i64 {t}, ptr {tp}, align 8"));
        let held = self.fresh_reg();
        self.ec(&format!("{held} = icmp ugt i64 {old_t}, {}", tag::BOOL));
        self.br_cond(&held, &bdrop, &bdone);

        self.start_block(&bdrop);
        self.emit_drop_tagged(&old_t, &old_b);
        self.br(&bdone);

        self.start_block(&bslow);
        let region = matches!(src, BlockSrc::Field { .. } | BlockSrc::Owned { .. } | BlockSrc::OwnedField { .. } | BlockSrc::Gated { .. }).then(|| self.begin_fallback_region()).flatten();
        let h = self.block_src_handle(src, ic);
        self.emit_attr_assign_typed(&h, attr, v, vt);
        self.end_fallback_region(region);
        self.br(&bdone);

        self.start_block(&bdone);
        true
    }

    /// `obj.attr = v` を**箇所ごとの書き込みの IC 付きで**行う（2-3・VM の `SetAttr` と同じ `attr_assign_ic`）。
    /// セルは読み出しとは別（`attr_assign_ic` の doc）。
    pub(super) fn emit_attr_assign(&mut self, oh: &str, attr: &str, vh: &str) {
        // `x::T.f` をポインタで書く経路から外れた（3-24 の ⅹ）: 今までの trait のフィールドへの書き込み
        if let Some(t) = self.trait_fallback.clone() {
            let ptr = self.str_const(attr.as_bytes());
            let tptr = self.str_const(t.as_bytes());
            self.call_cb(CB_ASSIGN_TRAIT_ATTR, &[
                format!("i64 {oh}"), tptr, format!("i32 {}", t.len()), ptr, format!("i32 {}", attr.len()), format!("i64 {vh}"),
            ]);
            return;
        }
        let cell = self.ic_cell();
        let ptr = self.str_const(attr.as_bytes());
        // 作りたての値はスロットから取り出して格納する（2-6）
        let cb = if self.fresh_regs.contains(vh) { CB_ASSIGN_ATTR_FRESH } else { CB_ASSIGN_ATTR_IC };
        self.emit_recv_fresh(oh);
        self.call_cb(cb, &[format!("i64 {oh}"), ptr, format!("i32 {}", attr.len()), format!("i64 {vh}"), cell]);
    }

    /// `obj.attr = v` を値の型のまま書く（4-2）: `int` / `float` の生値はボックスに入れずに渡す（`assign_int_field_ic` / `assign_float_field_ic`）、
    /// ほかはハンドル（`emit_attr_assign`）。中身はどれも VM の `SetAttr` と同じ `attr_assign_ic`。
    pub(super) fn emit_attr_assign_typed(&mut self, oh: &str, attr: &str, v: &str, vt: Ty) {
        let (cb, val) = match vt {
            Ty::Int if self.trait_fallback.is_none() => (CB_ASSIGN_INT_FIELD_IC, format!("i64 {v}")),
            Ty::Float if self.trait_fallback.is_none() => (CB_ASSIGN_FLOAT_FIELD_IC, format!("double {v}")),
            _ => {
                let vh = self.to_handle(v, vt);
                return self.emit_attr_assign(oh, attr, &vh);
            }
        };
        let cell = self.ic_cell();
        let ptr = self.str_const(attr.as_bytes());
        self.emit_recv_fresh(oh);
        self.call_cb(cb, &[format!("i64 {oh}"), ptr, format!("i32 {}", attr.len()), val, cell]);
    }

    /// 箇所ごとの IC のセル（DLL 内の `i64` の大域・初期値 0）を 1 つ作り、`ptr @_icN` を返す（2-2 / 2-3 / 3-2）。
    pub(super) fn ic_cell(&mut self) -> String {
        let cell = format!("_ic{}", self.ic_ctr);
        self.ic_ctr += 1;
        self.str_globals.push_str(&format!("@{cell} = internal global i64 0, align 8\n"));
        format!("ptr @{cell}")
    }

    // ── Callback dispatch ─────────────────────────────────────────────────────

    /// Load @CB (the runtime table @RT for a runtime field, `cb_gep`), GEP to field, load fn ptr, call it. Returns result register (or "void").
    pub(super) fn call_cb(&mut self, field: usize, args: &[String]) -> String {
        // `self` のハンドルが 0 でありうる本体（3-24 の ⅹⅵ・`self_zero.rs`）: 0 ならブロックからハンドルを作って渡す
        if let Some(r) = self.call_cb_self_zero(field, args) {
            return r;
        }
        self.note_cb_use(field);
        let (ret_ty, param_tys) = cb_sig(field);
        // アリーナへ積みうるか（9-1）: ハンドルを返すもの。生の整数・保存点・トークンを返すものは積まない
        // 結果を残さない巻き戻し（`int` / `float` を返す呼び出しの後・残す値 0）も積まない（9-2）
        let compact_none = field == CB_ARENA_COMPACT && args.first().is_some_and(|a| a == "i64 0");
        if ret_ty == "i64"
            && !compact_none
            && !matches!(field, CB_TO_INT | CB_ARENA_SAVE | CB_GET_INT_FIELD_IC | CB_LEN | CB_LIST_APPEND
                | CB_FLAT_DATA_PTR | CB_FLAT_LEN | CB_EXPECT_NUM | CB_SUBSCRIPT_NUM | CB_ITER_BEGIN_NUM | CB_ITER_BEGIN_NUM_AT | CB_NUM_OF | CB_GET_GLOBAL_NUM
                | CB_SUBSCRIPT_LIT_NUM | CB_INT_OF_TEXT | CB_LIST_LEN)
        {
            // 自分で巻き戻す本体では、積む前に場所の保存点を取る（3-14 の ⅱ・`self_rewind.rs`）
            if std::mem::take(&mut self.unmarked_push) {
                self.note_own_call_before();
            } else {
                self.note_push();
            }
        }
        debug_assert!(!self.unmarked_push, "an unmarked push is only for a callback that pushes");
        let cb  = self.fresh_reg();
        let fp  = self.fresh_reg();
        let fn_ = self.fresh_reg();
        let (table_ty, table, idx) = super::cb_gep(field);
        self.ec(&format!("{cb} = load ptr, ptr {table}"));
        self.ec(&format!("{fp} = getelementptr inbounds {table_ty}, ptr {cb}, i32 0, i32 {idx}"));
        self.ec(&format!("{fn_} = load ptr, ptr {fp}"));
        let args_str = args.join(", ");
        let fn_ty = if param_tys.is_empty() {
            format!("{ret_ty} ()")
        } else {
            format!("{ret_ty} ({param_tys})")
        };
        if ret_ty == "void" {
            debug_assert!(matches!(cb_fail(field), CbFail::Never | CbFail::Always), "a failing callback returns its status");
            self.ec(&format!("call {fn_ty} {fn_}({args_str})"));
            "void".to_string()
        } else {
            let r = self.fresh_reg();
            self.ec(&format!("{r} = call {fn_ty} {fn_}({args_str})"));
            // 自分で巻き戻す本体で取った保存点は、場所が空なら場所にもする（3-14 の ⅱ）
            if field == CB_ARENA_SAVE {
                self.sr_note_save(&r);
                self.loop_note_save(&r);
            }
            // 結果を必ず新しいスロットに積むコールバック（`push_handle` で返す・12-1）
            // クラスの生成の結果（3-1 の ⅳ の ①）
            if matches!(field, CB_CONSTRUCT_IC | CB_CONSTRUCT | CB_CONSTRUCT_ARGS | CB_CONSTRUCT_ARGS_BUILT) {
                self.built_regs.insert(r.clone());
            }
            if matches!(field, CB_CONSTRUCT_IC | CB_CONSTRUCT | CB_CONSTRUCT_ARGS | CB_CONSTRUCT_ARGS_BUILT | CB_BINOP | CB_MAKE_LIST | CB_MAKE_TUPLE | CB_MAKE_DICT | CB_MAKE_DICT_OF | CB_STR_CHAR_AT | CB_CALL_BUILTIN
                | CB_CALL_FAST_BUILTIN | CB_STR_OF_INT | CB_STR_OF_FLOAT | CB_CALL_METHOD_FAST | CB_CALL_METHOD_FAST_LIT | CB_STR_CONCAT | CB_SUBSCRIPT_SLICE | CB_MAKE_SEQ | CB_MAKE_SEQ_OF) {
                self.fresh_regs.insert(r.clone());
            }
            self.check_cb_error(field, &r);
            r
        }
    }

    /// 計算だけの実行時の表のエントリ `field` を呼ぶ（ハンドル・エラー・スレッドの状態を使わないので、typed の変種やポインタで呼ぶ変種の中でも
    /// 呼べる）。戻り値は結果のレジスタ。
    pub(super) fn call_pure_rt(&mut self, field: usize, args: &str) -> String {
        let (ret_ty, param_tys) = cb_sig(field);
        let (table_ty, table, idx) = super::cb_gep(field);
        let (rt, slot, f, r) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{rt} = load ptr, ptr {table}"));
        self.ec(&format!("{slot} = getelementptr inbounds {table_ty}, ptr {rt}, i32 0, i32 {idx}"));
        self.ec(&format!("{f} = load ptr, ptr {slot}"));
        self.ec(&format!("{r} = call {ret_ty} ({param_tys}) {f}({args})"));
        r
    }

    /// コールバック `field`（か、それを機械語にした内部の関数・`text_ops.rs`）を呼ぶ箇所の覚え: typed の変種・ポインタで呼ぶ変種を作れない
    /// こと（[`Self::call_cb`] が呼ぶ）。
    pub(super) fn note_cb_use(&mut self, field: usize) {
        // typed モード中はコールバック禁止 — 必要になった時点で typed 変種を破棄する。
        // （typed エントリは TLS・アリーナに一切触れないことが保証されるため）
        if self.typed_mode {
            self.typed_failed = true;
        }
        // ポインタで呼ぶ変種（7-14）もコールバックを持たない（呼ぶ側が確かめたポインタを、確かめずに使う）。エラーを積むだけのものは
        // 呼んでよい（呼んだらすぐフラグを返して戻る・object_memory_plan.md 3-1 の ⅵ の ④ の ②）
        if self.blk_mode && !super::blk::blk_allowed_cb(field) {
            self.blk_failed = true;
        }
    }

    // ── Type coercions ────────────────────────────────────────────────────────

    /// Coerce an (expr_reg, Ty) to an i64 handle.
    pub(super) fn to_handle(&mut self, val: &str, ty: Ty) -> String {
        match ty {
            Ty::Handle => val.to_string(),
            Ty::Int    => self.call_cb(CB_MAKE_INT,   &[format!("i64 {val}")]),
            Ty::Float  => self.call_cb(CB_MAKE_FLOAT, &[format!("double {val}")]),
            Ty::Bool   => {
                let r = self.fresh_reg();
                self.ec(&format!("{r} = select i1 {val}, i64 1, i64 2"));
                r
            }
        }
    }

    /// Coerce an (expr_reg, Ty) to a raw i64.
    pub(super) fn to_i64(&mut self, val: &str, ty: Ty) -> String {
        match ty {
            Ty::Int    => val.to_string(),
            Ty::Float  => { let r = self.fresh_reg(); self.ec(&format!("{r} = fptosi double {val} to i64")); r }
            Ty::Bool   => { let r = self.fresh_reg(); self.ec(&format!("{r} = zext i1 {val} to i64")); r }
            Ty::Handle => self.call_cb(CB_TO_INT, &[format!("i64 {val}")]),
        }
    }

    /// Coerce to a double.
    pub(super) fn to_f64(&mut self, val: &str, ty: Ty) -> String {
        match ty {
            Ty::Float  => val.to_string(),
            Ty::Int    => { let r = self.fresh_reg(); self.ec(&format!("{r} = sitofp i64 {val} to double")); r }
            Ty::Bool   => { let r = self.fresh_reg(); self.ec(&format!("{r} = uitofp i1 {val} to double")); r }
            Ty::Handle => self.call_cb(CB_TO_FLOAT, &[format!("i64 {val}")]),
        }
    }

    /// Coerce to i1 for use as a branch condition.
    pub(super) fn to_cond(&mut self, val: &str, ty: Ty) -> String {
        match ty {
            Ty::Bool   => val.to_string(),
            Ty::Int    => { let r = self.fresh_reg(); self.ec(&format!("{r} = icmp ne i64 {val}, 0")); r }
            Ty::Float  => { let r = self.fresh_reg(); self.ec(&format!("{r} = fcmp une double {val}, 0.0")); r }
            Ty::Handle => {
                let tr = self.call_cb(CB_IS_TRUTHY, &[format!("i64 {val}")]);
                let r  = self.fresh_reg();
                self.ec(&format!("{r} = icmp ne i32 {tr}, 0"));
                r
            }
        }
    }

    // ── Expression generation ─────────────────────────────────────────────────

}

/// 型 `vt` の値を幅 `w` のフィールドへポインタから直接書くときの (格納する型, 値の変換)（変換が `None` ならそのまま）。
/// 値の型とフィールドの幅が同じ種類（整数 / 小数）のときだけ: `InstanceData::store_field` と同じく、整数は幅に切り詰め、
/// `float32` は丸める。代入（8-4・[`GenCtx::direct_write_plan`]）と、合成した `__init__` の生成（7-11）が共有する。
/// ⚠ `int` を小数のフィールドへ書く変換はここに無い（代入と生成で規則が違う: 代入は `int` を直接その幅へ、生成は束縛で
///   いったん `float` にしてから。生成のほうは型検査が止めるので出さない）。入らない型は `None`（従来の経路がエラーにする）。
pub(super) fn raw_store_conv(
    w: crate::interpreter::value::RawWidth,
    vt: Ty,
) -> Option<(&'static str, Option<&'static str>)> {
    use crate::interpreter::value::RawWidth;
    Some(match (w, vt) {
        (RawWidth::I64 | RawWidth::U64, Ty::Int) => ("i64", None),
        (RawWidth::I32 | RawWidth::U32, Ty::Int) => ("i32", Some("trunc i64")),
        (RawWidth::I16 | RawWidth::U16, Ty::Int) => ("i16", Some("trunc i64")),
        (RawWidth::I8 | RawWidth::U8, Ty::Int) => ("i8", Some("trunc i64")),
        (RawWidth::F64, Ty::Float) => ("double", None),
        (RawWidth::F32, Ty::Float) => ("float", Some("fptrunc double")),
        // 入らない型（`float` を整数のフィールドへ・`bool`・ハンドル）
        _ => return None,
    })
}


/// 本体の `call` の、覚えたポインタ（8-5）にとっての分類（[`GenCtx::finish_block_cache`]・known_bugs.md #26）。
#[derive(Debug, PartialEq)]
pub(super) enum CallKind {
    /// ポインタを取るコールバック（`CB_INST_BLOCK` / `CB_ATTR_BLOCK` / `CB_ATTR_BLOCKS` / `CB_NUM_FIELD_PTR` /
    /// `CB_NUM_FIELD_READ_PTR` / `CB_ELEM_NUM_PTR`）・保存点を取るだけの `CB_ARENA_SAVE`・エラーが積まれているかを見るだけの `CB_EXC_PENDING`・
    /// ポインタで呼ぶ変種（`@X_blk`）・LLVM の組み込み: インスタンスを持つフィールドを書き換えず、エラーも積まない（7-19）
    KeepsBlocks,
    /// ほかの呼び出し（ほかのコールバック・直接呼び出し・関数の値・引けなかったもの）
    ///
    /// ⚠ 作りたてのインスタンスを作るだけの `CB_ALLOC_INSTANCE` / `CB_ALLOC_INSTANCE_DESC`（3-19 の ⅳ）もここ: 作った値を
    ///   インスタンスのスロットへ書くインラインの格納（`b.v = V(..)`）は子のブロックの領域（`%_apN`）を自分では空にせず、値を作る呼び出しの
    ///   後で空になることに頼っている（別名の `a.v` の覚えたブロックが古くなる・`gate/ffi/direct_field_nested_cache.ar` の関数 two_names）
    Other,
}

/// 本体の 1 行（字下げを除いたもの）が `call` ならその分類を返す（`call` でなければ `None`）。コールバックの番号は、同じ
/// 関数の前の行の `%a = getelementptr inbounds %ArCallbacks, ptr .., i32 0, i32 N`（実行時の表は `%ArRuntime`・[`super::cb_field_of_gep`]）と
/// `%f = load ptr, ptr %a` から `regs` に覚える（[`GenCtx::call_cb`] の出す形）。⚠ 読めない形は [`CallKind::Other`]（覚えたポインタを捨てる側）に倒す。
pub(super) fn cb_field_of_call(body: &str, regs: &mut HashMap<String, usize>) -> Option<CallKind> {
    if let Some((dst, n)) = super::cb_field_of_gep(body) {
        if let Some(n) = n {
            regs.insert(dst.to_string(), n);
        }
        return None;
    }
    if let Some((dst, rest)) = body.split_once(" = ") {
        if let Some(src) = rest.strip_prefix("load ptr, ptr ") {
            if let Some(&n) = regs.get(src.trim()) {
                regs.insert(dst.to_string(), n);
            }
            return None;
        }
    }
    let at = if body.starts_with("call ") { 0 } else { body.find(" call ")? + 1 };
    let rest = &body[at + "call ".len()..];
    // 呼ぶ先は `call` の後の最初の `%` / `@` の名前（戻り値の型と関数の型は名前を含まない）
    let callee = rest
        .find(['%', '@'])
        .and_then(|s| rest[s..].split_once('(').map(|(name, _)| name));
    Some(match callee {
        // `gen` の中断（`gens.rs`）: 再開するまでにほかのコードが走る
        Some("@llvm.coro.suspend") => CallKind::Other,
        Some(name) if name.starts_with("@llvm.") => CallKind::KeepsBlocks,
        Some(name) if matches!(regs.get(name), Some(&(CB_INST_BLOCK | CB_ATTR_BLOCK | CB_ATTR_BLOCKS | CB_ARENA_SAVE | CB_NUM_FIELD_PTR | CB_NUM_FIELD_READ_PTR | CB_ELEM_NUM_PTR | CB_EXC_PENDING))) => CallKind::KeepsBlocks,
        // ポインタで呼ぶ変種（7-14）: 本体は何も呼ばず、渡されたブロックの数値のフィールドだけを読み書きする（子を差し替えず、エラーも
        // 積まない・作れなかった変種は呼ぶ側ごと作り直すので、呼び出しが残るのは作れた変種だけ）。覚えたポインタはそのまま使える（7-19）
        Some(name) if name.starts_with('@') && name.ends_with("_blk") => CallKind::KeepsBlocks,
        // 自分で巻き戻す本体の場所の保存点を取るだけ（`@_ar_lazy_save`・3-14 の ⅱ）
        Some("@_ar_lazy_save") => CallKind::KeepsBlocks,
        // `list` の中身をコールバックなしで読み書きするインラインの関数（`coll_inline.rs`・object_memory_plan.md 3-3 / 3-11）: 数の配列の
        // 要素と長さだけを読み書きし、何も呼ばずエラーも積まない（インスタンスのスロットも差し替えない）
        Some(name) if name.starts_with("@_ar_list_") => CallKind::KeepsBlocks,
        _ => CallKind::Other,
    })
}

/// 例外の処理の経路の巻き戻しの区切り（[`GenCtx::begin_handler_region`]）。
pub(super) struct HandlerRegion {
    save: String,
    pushes: usize,
    log_len: usize,
    decl_len: usize,
    /// 始まりまでの `escape_sites`。送出し直す経路は、巻き戻してから抜けるので数えない（呼ぶ側が足す）
    pub(super) escapes: usize,
    exact: bool,
}

/// 低速パスの巻き戻しの区切り（copy_alloc_speed_plan.md 7-17・[`GenCtx::begin_fallback_region`]）。
pub(super) struct FallbackRegion {
    /// 経路の始まりの保存点（`CB_ARENA_SAVE` の結果のレジスタ）
    save: String,
    /// 経路の始まりまでに数えた積む箇所の数
    pushes: usize,
    /// 経路の始まりの `handle_store_log` の長さ
    log_len: usize,
}
