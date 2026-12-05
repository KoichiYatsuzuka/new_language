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
            _ => ident_name(e).is_some_and(|n| self.locals.contains_key(n)),
        }
    }

    /// 番地で呼ぶ変種の本体の中で、`e` が `self.c`（`self` を番地で受けた）なら `c`（object_memory_plan.md 3-1 の ⅵ の ④）。
    pub(in crate::partial_compiler::llvm_codegen) fn blk_self_child<'e>(&self, e: &'e Expr) -> Option<&'e str> {
        match e {
            Expr::Attr { object, attr, .. } if self.blk_self.is_some() && ident_name(object) == Some("self") => Some(attr),
            _ => None,
        }
    }

    /// 番地で呼ぶ変種の本体の中のメソッド呼び出しを、呼ぶ先の番地で呼ぶ変種で呼ぶ（object_memory_plan.md 3-1 の ⅵ の ④）。
    /// 当てはまらなければ何も出さずに `None`（呼ぶ側が今までの呼び出しを出し、コールバックを使ったので変種は捨てられる）。
    ///
    /// 受け手は `self`（番地で受けた・同じクラス）か `self.c`（子のインスタンスの欄）。仮引数ごとに:
    /// - `mut self`（[`BlkOp::Ptr`]）: `mut self` の番地か、`mut self` の子の番地
    /// - 欄を持つクラスの `let self`（[`BlkOp::Ref`]）: `self` か子の番地
    /// - 平たくする仮引数（[`BlkOp::Flat`]）: `self` / 子の番地から数値のフィールドを読むか、この本体が平たく受けた仮引数
    ///   （`p.f` の先読み）
    /// - `int` / `float`（[`BlkOp::Num`]）: 式をそのまま評価（本体の中の評価は何も起こさないか、起こすなら変種が捨てられる）
    ///
    /// 呼ぶ先がたどる子（[`BlkChildReq`]）は、受け手が `self` ならこの本体の確かめる物に足す（この本体を呼ぶ側が確かめる）。受け手が
    /// 子なら、呼ぶ先は子をたどらないこと（確かめるのは 1 段まで）。数の引数を先に全部評価し、その後で番地・フィールドを読む
    /// （受ける側の写しは引数を全部評価した後で取る。番地とフィールドの読みは何も起こさない）。
    fn emit_blk_inner_call(&mut self, object: &Expr, attr: &str, args: &[CallArg]) -> Option<(String, Ty)> {
        /// 番地の取り方: 受けた `self` か、その子の欄
        #[derive(Clone, Copy)]
        enum Src<'e> {
            SelfBlock,
            Child(&'e str),
            /// 平たく受けた仮引数（名前）
            Flat(&'e str),
        }
        let self_class = self.current_class.clone()?;
        let child_class = |s: &Self, c: &str| -> Option<String> {
            let sc = s.slot_classes.get(&self_class).filter(|sc| sc.all_public)?;
            let idx = sc.fields.iter().position(|(n, _)| n == c)?;
            sc.inst_types.get(idx)?.clone()
        };
        let (recv_class, recv_src) = if ident_name(object) == Some("self") && self.blk_self.is_some() {
            (self_class.clone(), Src::SelfBlock)
        } else if let Some(c) = self.blk_self_child(object) {
            (child_class(self, c)?, Src::Child(c))
        } else {
            return None;
        };
        let sym = method_symbol(&recv_class, attr);
        if !self.blk_ok.contains(&sym) || !self.direct_callee(&sym, args.len(), true) {
            return None;
        }
        let sig = self.blk_sigs.get(&sym)?.clone();
        if sig.params.len() != args.len() + 1 || args.iter().any(|a| !matches!(a, CallArg::Positional(_))) {
            return None;
        }
        let callee_reqs = self.blk_reqs.get(&sym).cloned().unwrap_or_default();
        if matches!(recv_src, Src::Child(_)) && !callee_reqs.is_empty() {
            return None;
        }
        // ── 当てはまるかを、コードを出す前に全部確かめる ──
        let operands: Vec<&Expr> = std::iter::once(object).chain(args.iter().map(|a| a.expr())).collect();
        let mut plan: Vec<Option<Src<'_>>> = Vec::with_capacity(operands.len());
        for (i, (op, want)) in operands.iter().zip(&sig.params).enumerate() {
            let src = match want {
                BlkOp::Num(_) => None,
                BlkOp::Ptr(c) | BlkOp::Ref(c) | BlkOp::Flat(c) => {
                    let writes = matches!(want, BlkOp::Ptr(_));
                    let src = if i == 0 {
                        match recv_src {
                            Src::SelfBlock => Src::SelfBlock,
                            Src::Child(a) => Src::Child(a),
                            Src::Flat(_) => unreachable!("the receiver is a block"),
                        }
                    } else if ident_name(op) == Some("self") && self.blk_self.is_some() {
                        Src::SelfBlock
                    } else if let Some(a) = self.blk_self_child(op) {
                        Src::Child(a)
                    } else if let Some(n) = ident_name(op).filter(|_| matches!(want, BlkOp::Flat(_))) {
                        Src::Flat(n)
                    } else {
                        return None;
                    };
                    let class = match &src {
                        Src::SelfBlock => self_class.clone(),
                        Src::Child(a) => child_class(self, a)?,
                        Src::Flat(n) => self.param_classes.get(*n)?.clone(),
                    };
                    if &class != c {
                        return None;
                    }
                    match (&src, want) {
                        // `mut self` の番地は書ける番地からだけ（`let self` の子へは書かない）
                        (Src::SelfBlock | Src::Child(_), _) if writes && !self.blk_self_mut => return None,
                        (Src::SelfBlock | Src::Child(_), BlkOp::Flat(_)) => {
                            let fields = self.class_fields_ord.get(c)?.clone();
                            if fields.iter().any(|(f, t)| self.direct_read_plan(c, f, *t).is_none()) {
                                return None;
                            }
                        }
                        (Src::Flat(n), BlkOp::Flat(_)) => {
                            let fields = self.class_fields_ord.get(c)?.clone();
                            if fields.iter().any(|(f, _)| !self.preread_fields.contains_key(&format!("{n}.{f}"))) {
                                return None;
                            }
                        }
                        (Src::Flat(_), _) => return None,
                        _ => {}
                    }
                    Some(src)
                }
            };
            plan.push(src);
        }
        // `self` を受け手に呼ぶ先がたどる子は、この本体の呼ぶ側が確かめる
        if matches!(recv_src, Src::SelfBlock) {
            merge_blk_reqs(&mut self.blk_cur_reqs, &callee_reqs);
        }
        // ── 数の引数を先に評価する ──
        let mut nums: Vec<Option<String>> = vec![None; operands.len()];
        for (i, (op, want)) in operands.iter().zip(&sig.params).enumerate() {
            if let BlkOp::Num(t) = want {
                let (v, vt) = self.gen_expr(op);
                let v = if *t == Ty::Float { self.to_f64(&v, vt) } else { self.to_i64(&v, vt) };
                nums[i] = Some(format!("{} {v}", llvm_ty(*t)));
            }
        }
        // ── 番地とフィールドを読み、呼ぶ ──
        let mut parts: Vec<String> = Vec::new();
        for (i, (src, want)) in plan.iter().zip(&sig.params).enumerate() {
            if let Some(n) = nums[i].take() {
                parts.push(n);
                continue;
            }
            let Some(src) = src else { unreachable!("a class operand has a source") };
            let writes = matches!(want, BlkOp::Ptr(_));
            let ptr = match src {
                Src::SelfBlock => self.blk_self.clone(),
                Src::Child(a) => self.emit_blk_child_ptr(a, writes).map(|(p, _)| p),
                Src::Flat(_) => None,
            };
            match (want, src) {
                (BlkOp::Ptr(_) | BlkOp::Ref(_), _) => parts.push(format!("ptr {}", ptr?)),
                (BlkOp::Flat(c), Src::Flat(n)) => {
                    for (f, t) in self.class_fields_ord.get(c).cloned().unwrap_or_default() {
                        let (al, _) = self.preread_fields.get(&format!("{n}.{f}")).cloned()?;
                        let r = self.fresh_reg();
                        self.ec(&format!("{r} = load {}, ptr {al}", llvm_ty(t)));
                        parts.push(format!("{} {r}", llvm_ty(t)));
                    }
                }
                (BlkOp::Flat(c), _) => {
                    let p = ptr?;
                    for (f, t) in self.class_fields_ord.get(c).cloned().unwrap_or_default() {
                        let (r, _) = self.emit_trusted_read(c, &p, &f, t)?;
                        parts.push(format!("{} {r}", llvm_ty(t)));
                    }
                }
                (BlkOp::Num(_), _) => unreachable!("numbers were evaluated above"),
            }
        }
        let rt = if sig.ret == Ty::Float { "double" } else { "i64" };
        let r = self.fresh_reg();
        self.ec(&format!("{r} = call {rt} @{sym}_blk({})", parts.join(", ")));
        Some((r, sig.ret))
    }

    /// 番地で呼ぶ変種（`@X_blk`・copy_alloc_speed_plan.md 7-14）でメソッドを呼ぶ。当てはまらなければ何も出さずに `None`
    /// （呼ぶ側が今までの呼び出しを使う）。
    ///
    /// 当てはまるのは、呼ぶメソッドに番地で呼ぶ変種があり（`blk_ok`）、受け手と `let` のクラスの引数が「ローカル変数」か
    /// 「ローカル変数の属性」（`a.b`）、数値の引数が `int` / `float` と分かっている項（[`Self::numeric_leaf`]・値の評価が
    /// 何も起こさない）のとき。出すコード:
    /// 1. 受け手と引数の番地を取る（覚えた番地 `%_ip_x` / `%_apN`・8-5 / 7-13）
    /// 2. 番地ごとに: 空でない・全フィールドの初期化の印が立っている・`mut self` なら不変の印が立っていない。ガード付きの
    ///    受け手は塊の語 1（クラスの記述の番地）がガードのセル（名前で引いたクラスの記述の番地・0 はまだ）と同じ（番地を返すコールバックの表の
    ///    照合は名前と並びだけで、本体とモジュールの同じ名前・同じ並びのクラスを区別しない）
    /// 3. 平たくして渡す引数（受け手を除く）が `mut` の値なら、`__copy__` を持つクラスが無い（`let` で受ける写しが呼ぶ）
    /// 4. そろえば平たくするフィールドを読み（呼んだときの写し）、`@X_blk` を呼ぶ。外れたら今までの呼び出し
    ///    （[`Self::gen_method_call_expr`]。ガード付きなら先にガードを呼んでセルを埋める）。結果は置き場で合流する。
    /// ⚠ 外れた道は受け手と引数を AST からもう一度評価する（読むのは変数・属性・数の項だけで、何も起こさない）。
    /// ⚠ `let self` の写しは `__copy__` を呼ばない（`deep_copy`・7-7 の `ar_borrow_or_copy` と同じ）ので、受け手は 3 の対象外。
    pub(super) fn emit_blk_method_call(
        &mut self,
        func: &Expr,
        object: &Expr,
        attr: &str,
        args: &[CallArg],
        site: CallSite<'_>,
    ) -> Option<(String, Ty)> {
        use crate::interpreter::value::block;
        if self.blk_mode && !self.typed_mode && !self.terminated {
            return self.emit_blk_inner_call(object, attr, args);
        }
        if self.typed_mode || self.blk_mode || self.terminated {
            return None;
        }
        let recv = self.receiver_class(object)?;
        let sym = method_symbol(&recv.class, attr);
        if !self.blk_ok.contains(&sym) || !self.direct_callee(&sym, args.len(), true) {
            return None;
        }
        let sig = self.blk_sigs.get(&sym)?.clone();
        if sig.params.len() != args.len() + 1 || args.iter().any(|a| !matches!(a, CallArg::Positional(_))) {
            return None;
        }
        let operands: Vec<&Expr> = std::iter::once(object).chain(args.iter().map(|a| a.expr())).collect();

        // ── 1) 当てはまるかを、コードを出す前に全部確かめる ──
        for (op, want) in operands.iter().zip(&sig.params) {
            match want {
                BlkOp::Ptr(c) | BlkOp::Flat(c) | BlkOp::Ref(c) => {
                    if self.receiver_class(op).map(|r| r.class).as_ref() != Some(c) {
                        return None;
                    }
                    let local_src = match op {
                        Expr::Attr { object: parent, .. } => self.is_local_ident(parent),
                        e => self.is_local_ident(e),
                    };
                    if !local_src {
                        return None;
                    }
                    if let BlkOp::Flat(c) = want {
                        let fields = self.class_fields_ord.get(c)?.clone();
                        if fields.iter().any(|(f, t)| self.direct_read_plan(c, f, *t).is_none()) {
                            return None;
                        }
                    }
                }
                BlkOp::Num(_) => {
                    if !self.numeric_leaf(op) {
                        return None;
                    }
                }
            }
        }
        // 呼ぶ先がたどる子（3-1 の ⅵ の ④）: 受け手はローカル変数で、子の欄が受け手のクラスの表にあること
        let reqs = self.blk_reqs.get(&sym).cloned().unwrap_or_default();
        let mut req_locs: Vec<(BlkChildReq, usize, usize)> = Vec::with_capacity(reqs.len());
        if !reqs.is_empty() {
            if matches!(object, Expr::Attr { .. }) {
                return None;
            }
            for r in reqs {
                let (idx, offset) = self.inst_slot_of(&recv.class, &r.attr, &r.class)?;
                self.blk_block_fields(&r.class)?;
                req_locs.push((r, idx, offset));
            }
        }
        let ret = sig.ret;
        let rt = if ret == Ty::Float { "double" } else { "i64" };

        // ── 2) 受け手と引数の番地を取る: (親か変数のハンドル, 入れ子なら属性, 番地, 入れ子なら IC のセル) ──
        // 根（ローカル変数）を先に全部読んでから番地を取る: 同じ親の入れ子の受け手（`self.pos.add_scaled(self.vel, dt)`）は
        // `CB_ATTR_BLOCKS` の 1 回でまとめて取る（7-18）。根を読むのは何も起こさないので、順を変えても見分けられない
        type Got = (String, Option<String>, String, Option<String>);
        let mut srcs: Vec<(usize, String, String, Option<String>, Option<String>)> = Vec::new();
        for (i, (op, want)) in operands.iter().zip(&sig.params).enumerate() {
            let (BlkOp::Ptr(c) | BlkOp::Flat(c) | BlkOp::Ref(c)) = want else { continue };
            let (src_e, a, pc) = match op {
                Expr::Attr { object: parent, attr: a, .. } => {
                    (parent.as_ref(), Some(a.clone()), self.receiver_class(parent).map(|r| r.class))
                }
                e => (*e, None, None),
            };
            let (v, t) = self.gen_expr(src_e);
            let h = self.to_handle(&v, t);
            srcs.push((i, c.clone(), h, a, pc));
        }
        let items: Vec<BlockItem> =
            srcs.iter().map(|(_, c, h, a, pc)| (c.clone(), h.clone(), a.clone(), pc.clone())).collect();
        // クラスは raw レイアウトか欄を持つクラス（`blk_sig_of` で確かめた）なので表があり、必ず番地のコードを出す
        let blocks = self.emit_block_srcs(&items).expect("a raw-layout or slot class has a direct class table");
        let mut got: Vec<Option<Got>> = vec![None; operands.len()];
        for ((i, _, h, a, _), (p, ic)) in srcs.into_iter().zip(blocks) {
            got[i] = Some((h, a, p, ic));
        }

        // ── 3) 確かめる（外れたら遅い道へ） ──
        let slot = format!("%_bres{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca {rt}, align 8"));
        let (b_fast, b_slow, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let guard_cell = recv.guarded.then(|| self.ic_cell());
        for (i, (g, want)) in got.iter().zip(&sig.params).enumerate() {
            let Some((_, _, p, _)) = g else { continue };
            let (BlkOp::Ptr(c) | BlkOp::Flat(c) | BlkOp::Ref(c)) = want else { continue };
            let nonnull = self.fresh_reg();
            self.ec(&format!("{nonnull} = icmp ne ptr {p}, null"));
            let b_chk = self.fresh_blk();
            self.br_cond(&nonnull, &b_chk, &b_slow);
            self.start_block(&b_chk);
            let n_fields = self.blk_block_fields(c).unwrap_or(0);
            let init = (0..n_fields).fold(0u64, |m, k| m | block::init_bit(k));
            let mask = if matches!(want, BlkOp::Ptr(_)) { init | block::IMMUTABLE } else { init };
            let flp = self.block_flags_ptr(p);
            let head = self.fresh_reg();
            self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
            let masked = self.fresh_reg();
            // LLVM の整数の定数は符号つきの 10 進で書く
            self.ec(&format!("{masked} = and i64 {head}, {}", mask as i64));
            let mut ok = self.fresh_reg();
            self.ec(&format!("{ok} = icmp eq i64 {masked}, {}", init as i64));
            if let (0, Some(cell)) = (i, &guard_cell) {
                let cell_ref = cell.trim_start_matches("ptr ").to_string();
                // 塊の語 1（クラスの記述の番地）をガードのセル（名前で引いたクラスの記述の番地）と比べる（2-1）
                let cid = self.load_block_class(p);
                let want_id = self.fresh_reg();
                self.ec(&format!("{want_id} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
                let same = self.fresh_reg();
                self.ec(&format!("{same} = icmp eq i64 {cid}, {want_id}"));
                let known = self.fresh_reg();
                self.ec(&format!("{known} = icmp ne i64 {want_id}, 0"));
                let both = self.fresh_reg();
                self.ec(&format!("{both} = and i1 {same}, {known}"));
                let all = self.fresh_reg();
                self.ec(&format!("{all} = and i1 {ok}, {both}"));
                ok = all;
            }
            let b_next = self.fresh_blk();
            self.br_cond(&ok, &b_next, &b_slow);
            self.start_block(&b_next);
        }
        // 呼ぶ先がたどる子: 受け手の欄の子の語 1 がこの呼び出しのセル（0 は「まだ」）と同じ・子の全フィールドが初期化済み・
        // 書くなら不変でない（受け手の欄の初期化は上の受け手の印が確かめた・3-1 の ⅵ の ④）
        let recv_p = got.first().cloned().flatten().map(|(_, _, p, _)| p);
        let mut req_cells: Vec<(BlkChildReq, String)> = Vec::with_capacity(req_locs.len());
        for (r, _, offset) in &req_locs {
            let p = recv_p.clone().expect("a receiver with child requirements is a local variable with a block");
            let fp = self.fresh_reg();
            self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {p}, i64 {offset}"));
            let child = self.fresh_reg();
            self.ec(&format!("{child} = load ptr, ptr {fp}, align 8"));
            let cell = self.ic_cell();
            let cell_ref = cell.trim_start_matches("ptr ").to_string();
            let cid = self.load_block_class(&child);
            let want_id = self.fresh_reg();
            self.ec(&format!("{want_id} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
            let same = self.fresh_reg();
            self.ec(&format!("{same} = icmp eq i64 {cid}, {want_id}"));
            let known = self.fresh_reg();
            self.ec(&format!("{known} = icmp ne i64 {want_id}, 0"));
            let n_child = self.blk_block_fields(&r.class).unwrap_or(0);
            let init = (0..n_child).fold(0u64, |m, k| m | block::init_bit(k));
            let mask = if r.writes { init | block::IMMUTABLE } else { init };
            let flp = self.block_flags_ptr(&child);
            let head = self.fresh_reg();
            self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
            let masked = self.fresh_reg();
            self.ec(&format!("{masked} = and i64 {head}, {}", mask as i64));
            let inited = self.fresh_reg();
            self.ec(&format!("{inited} = icmp eq i64 {masked}, {}", init as i64));
            let both = self.fresh_reg();
            self.ec(&format!("{both} = and i1 {same}, {known}"));
            let ok = self.fresh_reg();
            self.ec(&format!("{ok} = and i1 {both}, {inited}"));
            let b_next = self.fresh_blk();
            self.br_cond(&ok, &b_next, &b_slow);
            self.start_block(&b_next);
            req_cells.push((r.clone(), cell));
        }
        let flat_mut_arg = operands.iter().zip(&sig.params).skip(1)
            .any(|(op, want)| matches!(want, BlkOp::Flat(_)) && self.operand_is_mutable(op));
        if flat_mut_arg {
            let hooks = self.load_cb_data("i8", CB_COPY_HOOKS);
            let none = self.fresh_reg();
            self.ec(&format!("{none} = icmp eq i8 {hooks}, 0"));
            self.br_cond(&none, &b_fast, &b_slow);
        } else {
            self.br(&b_fast);
        }

        // ── 4) 速い道: 平たくするフィールドを読み、`@X_blk` を呼ぶ ──
        self.start_block(&b_fast);
        let mut parts: Vec<String> = Vec::new();
        for ((op, want), g) in operands.iter().zip(&sig.params).zip(&got) {
            match (want, g) {
                (BlkOp::Ptr(_) | BlkOp::Ref(_), Some((_, _, p, _))) => parts.push(format!("ptr {p}")),
                (BlkOp::Flat(c), Some((_, _, p, _))) => {
                    let p = p.clone();
                    for (f, t) in self.class_fields_ord.get(c).cloned().unwrap_or_default() {
                        let (r, _) = self.emit_trusted_read(c, &p, &f, t).expect("checked before emitting");
                        parts.push(format!("{} {r}", llvm_ty(t)));
                    }
                }
                (BlkOp::Num(t), _) => {
                    let (v, vt) = self.gen_expr(op);
                    let v = if *t == Ty::Float { self.to_f64(&v, vt) } else { self.to_i64(&v, vt) };
                    parts.push(format!("{} {v}", llvm_ty(*t)));
                }
                _ => unreachable!("class operands always have a block"),
            }
        }
        let r = self.fresh_reg();
        self.ec(&format!("{r} = call {rt} @{sym}_blk({})", parts.join(", ")));
        self.ec(&format!("store {rt} {r}, ptr {slot}"));
        self.br(&b_join);

        // ── 5) 遅い道: 今までの呼び出し ──
        self.start_block(&b_slow);
        // 遅い道が積む値（受け手・引数のハンドル・結果）は、結果が生の数か使わない値なら道の中で巻き戻す（7-17）
        let region = (matches!(ret, Ty::Float | Ty::Int) || self.call_value_discarded(func))
            .then(|| self.begin_fallback_region())
            .flatten();
        // 次から速い道を通れるように、空だった入れ子の受け手・引数の番地の読み出しの IC のセルを埋める（`CB_ATTR_BLOCK` は
        // セルが空のうちは空を返す）。ガード付きの受け手は、ガードのセルが空なら埋める（結果は今までの呼び出しのガードが
        // もう一度決める）。番地が取れてほかの検査で外れたとき（`__copy__` を持つクラスがある など）は何も足さない。
        // ⚠ 以前は受け手のセルしか埋めず、`self.pos.add_scaled(self.vel, dt)` の `self.vel` がいつも空で、毎回この道を通った。
        for (h, a, p, ic) in got.iter().flatten().cloned().collect::<Vec<_>>() {
            let Some(a) = a else { continue };
            let empty = self.fresh_reg();
            self.ec(&format!("{empty} = icmp eq ptr {p}, null"));
            let (b_fill, b_cont) = (self.fresh_blk(), self.fresh_blk());
            self.br_cond(&empty, &b_fill, &b_cont);
            self.start_block(&b_fill);
            self.block_src_handle(BlockSrc::Field { parent_h: &h, attr: &a, pclass: None }, ic);
            self.br(&b_cont);
            self.start_block(&b_cont);
        }
        // 呼ぶ先がたどる子のセルが空なら埋める（子を読み、`CB_INST_BLOCK` が子のクラスを表と照合して埋める）。受け手は
        // ローカル変数（上で確かめた）なので、`h` が受け手のハンドル。子のクラスが表と違えばセルは空のまま（毎回この道）
        if let Some(Some((h, _, _, _))) = got.first().cloned() {
            for (r, cell) in &req_cells {
                let cell_ref = cell.trim_start_matches("ptr ").to_string();
                let have = self.fresh_reg();
                self.ec(&format!("{have} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
                let empty = self.fresh_reg();
                self.ec(&format!("{empty} = icmp eq i64 {have}, 0"));
                let (b_fill, b_cont) = (self.fresh_blk(), self.fresh_blk());
                self.br_cond(&empty, &b_fill, &b_cont);
                self.start_block(&b_fill);
                let ch = self.block_src_handle(BlockSrc::Field { parent_h: &h, attr: &r.attr, pclass: None }, None);
                let table = self.direct_class_desc(&r.class).expect("checked by `blk_block_fields`");
                self.call_cb(CB_INST_BLOCK, &[format!("i64 {ch}"), table, cell.clone()]);
                self.br(&b_cont);
                self.start_block(&b_cont);
            }
        }
        if let (Some(cell), Some(Some((h, a, _, ic)))) = (&guard_cell, got.first().cloned()) {
            let cell_ref = cell.trim_start_matches("ptr ").to_string();
            let have = self.fresh_reg();
            self.ec(&format!("{have} = load atomic i64, ptr {cell_ref} monotonic, align 8"));
            let empty = self.fresh_reg();
            self.ec(&format!("{empty} = icmp eq i64 {have}, 0"));
            let (b_fill, b_cont) = (self.fresh_blk(), self.fresh_blk());
            self.br_cond(&empty, &b_fill, &b_cont);
            self.start_block(&b_fill);
            let oh = match &a {
                Some(a) => self.block_src_handle(BlockSrc::Field { parent_h: &h, attr: a, pclass: None }, ic),
                None => h,
            };
            let cls = recv.class.clone();
            let cptr = self.str_const(cls.as_bytes());
            let need_mut = i32::from(matches!(sig.params[0], BlkOp::Ptr(_)));
            self.call_cb(CB_METHOD_GUARD, &[
                format!("i64 {oh}"), cptr, format!("i32 {}", cls.len()), cell.clone(), format!("i32 {need_mut}"),
            ]);
            self.br(&b_cont);
            self.start_block(&b_cont);
        }
        let (v, vt) = match self.gen_method_call_expr(func, args, site) {
            Some(x) => x,
            None => (self.gen_call(func, args, site), Ty::Handle),
        };
        let v = match ret {
            Ty::Float => self.to_f64(&v, vt),
            Ty::Int => self.to_i64(&v, vt),
            _ => self.to_handle(&v, vt),
        };
        if !self.terminated {
            self.ec(&format!("store {rt} {v}, ptr {slot}"));
        }
        self.end_fallback_region(region);
        self.br(&b_join);

        self.start_block(&b_join);
        let out = self.fresh_reg();
        self.ec(&format!("{out} = load {rt}, ptr {slot}"));
        Some((out, ret))
    }

    /// モジュール内のメソッドを `_impl`（ハンドル ABI）で直接呼ぶ（値渡しの複製・1-5、呼ばれる側の文脈・1-9 込み）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_direct_method_call(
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
    /// `recv_block`: 呼ぶ側が表で確かめた受け手 `oh` の塊（ガードの道・空でありうる）。受け手の塊を受け取るメソッド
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
        let (oh, explicit) = self.method_call_operands(sym, object, oh, ot, args, arg_exprs);
        let save = self.finish_call_save(outer);
        let all_params = std::iter::once(format!("i64 {oh}"))
            .chain(explicit).collect::<Vec<_>>().join(", ");
        let ret = self.fn_sigs[sym].ret;
        let plain = !self.typed_mode && !self.blk_mode;
        // 番地を受け取る変種（7-19）へ `self` の入れ子の受け手を渡すのは、受け手がこの関数の `self` の今の値そのもので（`mut self`
        // なので写さない）、呼ばれる側が `mut self` のメソッドのとき。同じクラスの `self.m(..)` だけ（Arrow のクラスは継承しないので、
        // `self` のクラスは呼ばれる側のクラス）。ほかの受け手でも、呼ばれる側が `_pre` を持てば空の番地で `_pre` を呼ぶ
        let children = (plain && self.fn_sigs[sym].param_mutabilities.first().copied() == Some(true))
            .then(|| self.pre_lists.get(sym).cloned())
            .flatten()
            .filter(|l| !l.is_empty());
        let children_from_self = ident_name(object) == Some("self") && self.fresh_var_of(&oh).as_deref() == Some("%_al_self");
        // 受け手の塊（3-1 の ⅱ）: 写さずに渡す受け手だけ（`let self` へ `mut` の値を渡すと写しを渡すので、元の塊は渡さない）。
        // ガードの道が確かめた塊があればそれ、受け手がローカル変数なら覚えた塊（無ければここで取る）、ほかは空。
        // `let self` へ `mut` の値を渡す（`copy_for_let` が写しうる）ときは、実行時に写さなかった（読むだけと分かって同じハンドルを
        // 渡す）ときだけ元の塊を渡す（3-1 の ⅴ の ④）: 写しは新しい欄に積むので、ハンドルが同じなら同じインスタンス。
        // ⚠ 以前は写しうる受け手には必ず空を渡し、呼ばれる側が `CB_INST_BLOCK` で取り直した（k4 の 1 周に 2 回）。
        let self_block = (plain && self.self_block_fns.contains(sym)).then(|| {
            if ot != Ty::Handle {
                return "null".to_string();
            }
            let blk = match recv_block {
                Some(p) => Some(p.to_string()),
                None if self.fresh_var_of(orig_oh).is_some() => self.emit_block_ptr(cls, orig_oh),
                None => None,
            };
            match blk {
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
        let pre = (self_block.is_some() || children.is_some()).then(|| PreArgs {
            self_block,
            children: children.unwrap_or_default(),
            children_from_self,
        });
        let ctx = self.enter_callee_ctx(cls, &oh);
        let out = self.call_impl(sym, &all_params, ret, save, pre);
        self.leave_callee_ctx(ctx);
        out
    }

    /// 注釈で決めた受け手 `oh` のメソッド呼び出しのガード: 受け手が本当に `cls`（今のモジュールの大域のその名前のクラス）の
    /// インスタンスで、`need_mut` なら不変でないとき `b_direct` へ、ほかは `b_name` へ飛ぶ（3-2・D-2）。
    ///
    /// 受け手の塊を受け取るメソッド（`self_block_fns`）で受け手がローカル変数なら、先に塊で確かめる（object_memory_plan.md 3-1 の
    /// ⅱ）: 覚えた塊（無ければ取る・[`Self::emit_block_ptr`]）が空でなく、塊の語 1（クラスの記述の番地）がガードのセル（名前で
    /// 引いたクラスの記述の番地・0 はまだ）と同じで、`need_mut` なら不変の印が立っていなければ `b_direct`。外れたら
    /// `CB_METHOD_GUARD`（セルを埋める）で決める。戻り値はその塊（空でありうる・`b_direct` で呼ばれる側へ渡す）。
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

    /// 注釈で決めた受け手のメソッド呼び出し（3-2・D-2）: ガード（`CB_METHOD_GUARD`）を通ったときだけ直接呼び、
    /// 外れたら名前で呼ぶ。両方の道の結果は entry の alloca に置いて合流する（道の中でブロックが増えても正しい・
    /// mem2reg が phi にする）。引数と受け手は分岐の前に 1 回だけ評価してある。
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
        // 値を使わない呼び出し（式の文）なら、名前による呼び出しが積む値（引数の箱・結果）を道の中で巻き戻す（7-17）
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

    /// [`Self::emit_guarded_method_call`] の、`int` / `float` を返すメソッドの版（copy_alloc_speed_plan.md 7-5）: 両方の道の結果を
    /// **生の値**（`i64` / `double`）で合流する。以前はハンドルで合流していたので、当たりの道でも `_impl` の `double` を
    /// 箱に詰め直し、結果を使う演算も型の無い道（`binop` のコールバック）になっていた（`e += b.kinetic()` で 1 回 4 コールバック）。
    /// 外れた道（名前による呼び出し）の結果は `CB_EXPECT_RET` で宣言の型どおりに開け、違う型なら `TypeError`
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
        // 結果は宣言の型どおりに開けた生の数なので、名前による呼び出しが積む値は道の中で巻き戻す（7-17）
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

    /// 番号で呼ぶメソッドの呼び出しなら、その番号（受け手の静的な型が組み込みの値で、位置引数だけ・speed_plan.md 2-4）。
    /// [`Self::emit_fast_method`] と [`Self::gen_fast_method_lit`] が同じ判定を使う。
    fn fast_method_id(&self, key: &str, object: &Expr, args: &[CallArg]) -> Option<crate::interpreter::FastMethod> {
        use crate::interpreter::FastMethod as M;
        let id = M::from_name(key);
        let positional = args.iter().all(|a| matches!(a, CallArg::Positional(_)));
        (id != M::Other && positional && self.builtin_receiver(object)).then_some(id)
    }

    /// 番号で呼ぶメソッドの**文字列のリテラルの引数を評価せずに**渡す（`s.replace(",", ";")`・`CB_CALL_METHOD_FAST_LIT`・
    /// speed_plan.md 2-29）。リテラルは箇所ごとの `{ セル, 番地, 長さ }` の大域（`ArStrLit`）の番地で渡し、コールバックがスレッドの
    /// 定数表から借りる（周ごとにアリーナへ積まない）。評価の順は今までと同じ（引数 → 受け手。リテラルの評価に副作用は無い）。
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
        // `append` はリストへの専用の道（`emit_fast_method`）・既定値を埋めた呼び出しは名前の道へ渡す分が違う・
        // 受け手のクラスが分かるなら直接呼ぶ道（`gen_call`）
        let has_lit = args.iter().any(|a| matches!(a.expr(), Expr::Str(_)));
        if id == M::Append || args.len() > 2 || !has_lit || site.written != args.len() || self.receiver_class(object).is_some() {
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

    /// 文字列のリテラル `s` の `ArStrLit`（`{ セル, 番地, 長さ }`）を DLL の大域に置き、その番地を `i64` の定数式で返す。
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

    /// `x.f.append(v)`（`f` は `x` のクラスの欄の `list`・[`Self::gen_ref_slot_read`]）を、リストをアリーナに積まずに欄の番地で入れる
    /// （`CB_LIST_PUSH_NUM_AT` / `CB_LIST_PUSH_AT`・object_memory_plan.md 3-1 の ⅴ の ①）。引数 `arg_exprs` は評価済み（評価の順は今までと
    /// 同じく引数 → 受け手）。欄が使えなければコールバックが今までの読み出しのハンドルで field 101 / 102 と同じことをする。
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
        if self.fast_method_id(attr, object, args)? != M::Append || site.written != 1 {
            return None;
        }
        if !matches!(self.value_ty(object), Some(crate::type_check::InferredType::ListOf(_))) {
            return None;
        }
        // 欄が空だった道で読んだリストのハンドルは、追加した後で巻き戻す（3-1 の ⅴ の ⑥）
        let (a, lh, miss) = self.gen_ref_slot_read_saving(object, crate::interpreter::value::SlotKind::List)?;
        match vt {
            // 容量の内ならその場で書く（object_memory_plan.md 3-3 の ⅰ・`coll_inline.rs`）
            Ty::Int => self.emit_inline_list_push_num(&a, &lh, v, false),
            Ty::Float => {
                let bits = self.fresh_reg();
                self.ec(&format!("{bits} = bitcast double {v} to i64"));
                self.emit_inline_list_push_num(&a, &lh, &bits, true);
            }
            Ty::Bool | Ty::Handle => {
                let h = self.to_handle(v, *vt);
                // `emit_fast_method` と同じ印（2 = 生成の結果・1 = 作りたての値）
                let fresh = if self.built_regs.contains(&h) { 2 } else { i32::from(self.fresh_regs.contains(&h)) };
                self.call_cb(CB_LIST_PUSH_AT, &[format!("ptr {a}"), format!("i64 {lh}"), format!("i64 {h}"), format!("i32 {fresh}")]);
            }
        }
        self.rewind_slot_miss(&a, miss);
        Some("0".to_string()) // `None`
    }

    /// 受け手の静的な型が組み込みの値で、番号を持つメソッドの呼び出し（位置引数だけ）なら、番号で呼ぶ（speed_plan.md 2-4）。
    /// リストへの `append` は何も積まない専用のコールバック（数は箱に入れない）。当てはまらなければ何も出さずに `None`。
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
                Ty::Bool | Ty::Handle => {
                    let h = self.to_handle(v, *vt);
                    // 2 = 生成の結果（3-1 の ⅳ の ①・入れ子の値まで共有していなければ格納の走査を省く）・1 = 作りたての値
                    let fresh = if self.built_regs.contains(&h) { 2 } else { i32::from(self.fresh_regs.contains(&h)) };
                    self.call_cb(CB_LIST_PUSH, &[format!("i64 {oh}"), format!("i64 {h}"), format!("i32 {fresh}")]);
                }
            }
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
    /// 受け手が外部言語だったときの戻り値の検査の情報（`ffi_call_info`）も渡す（11-3・D-12）。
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
        if let Some(r) = self.emit_fast_method(key, object, oh, args, arg_exprs) {
            return r;
        }
        let method_ptr = self.str_const(key.as_bytes());
        let method_len = key.len() as i32;
        let mask = self.method_mut_mask(object, args);
        let handles: Vec<String> = arg_exprs.iter()
            .map(|(v, vt)| self.to_handle(v, *vt))
            .collect();
        let (args_arr, n) = if handles.is_empty() {
            ("ptr null".to_string(), 0)
        } else {
            let n = handles.len();
            (format!("ptr {}", self.spill_handle_array(&handles, "margs")), n)
        };
        // `Trait::attr` の形（`TraitAccess`）は VM も表示情報を記録しない（外部言語の受け手にならない）
        let info = (!key.contains("::"))
            .then(|| crate::partial_compiler::llvm_codegen::ffi_call_info(self.annotations, site.node_id, site.span, object, key))
            .flatten();
        let (info_ptr, info_len) = match info {
            Some(i) => (self.str_const(i.as_bytes()), i.len()),
            None => ("ptr null".to_string(), 0),
        };
        let cell = self.ic_cell();
        self.emit_fresh_mask(&handles);
        let r = self.call_cb(CB_CALL_METHOD_IC, &[
            cell, format!("i64 {oh}"), method_ptr, format!("i32 {method_len}"),
            args_arr, format!("i32 {n}"), format!("i32 {mask}"), info_ptr, format!("i32 {info_len}"),
        ]);
        // 組み込みの値のメソッドはインタープリタが実行し、結果を必ず新しい欄に積む（コンパイル済みの関数が引数のハンドルを
        // そのまま返すことは無い）ので、束縛で共有していなければ複製しない（2-1・12-1）
        if self.builtin_receiver(object) {
            self.fresh_regs.insert(r.clone());
        }
        r
    }
}
