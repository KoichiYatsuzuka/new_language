// llvm_codegen/expr/ops.rs — 二項演算・論理演算の生成と型の特殊化。

use super::*;

impl<'a> GenCtx<'a> {
    pub(in crate::partial_compiler::llvm_codegen) fn gen_binop(&mut self, expr: &Expr, op: &BinOp, left: &Expr, right: &Expr) -> (String, Ty) {
        // Short-circuit and/or
        match op {
            BinOp::And | BinOp::Or => {
                let (l, lt) = self.gen_expr(left);
                // 左辺がネイティブの真偽値（`i1`）なら、そのまま分岐に使う（4-3）
                if lt == Ty::Bool {
                    return self.gen_bool_logic(matches!(op, BinOp::And), &l, right);
                }
                return self.gen_logic_handle(matches!(op, BinOp::And), &l, lt, right);
            }
            // 文字列の連結（連なり全体を 1 回で・2-2）
            BinOp::Add if self.is_concat(left, right) => {
                return (self.gen_concat(None, expr), Ty::Handle);
            }
            _ => {}
        }
        // ポインタで持つ `dict` / `set` の `k in d`（3-27 の ⅴ・`owned_dicts.rs`）
        if let Some(c) = self.gen_owned_dict_in(op, left, right) {
            return (c, Ty::Bool);
        }
        // 文字列の中身とリテラルの比べ（3-13 の ⅳ・`str_views.rs`）
        if let Some(r) = self.gen_text_eq_lit(op, left, right) {
            return r;
        }
        // 文字列どうしの比べ・`in`（3-24 の ⅹⅹ・`text_cmp.rs`）
        if let Some(c) = self.gen_text_binop(op, left, right) {
            return (c, Ty::Bool);
        }
        // クラスの演算子のメソッド・enum のメンバーとの比較（2-16）
        if let Some(r) = self.emit_operator_call(op, left, right, Some(expr as *const Expr as usize)) {
            return r;
        }
        if let Some(c) = self.emit_enum_eq(op, left, right, true) {
            return (c, Ty::Bool);
        }
        // ブロックのポインタを持つ `dict` の `k in d`（3-3 の ⅳ・`dict_inline.rs`）
        if let Some(c) = self.gen_dict_in_expr(op, left, right) {
            return (c, Ty::Bool);
        }

        let (l, lt) = self.gen_expr(left);
        let (r, rt) = self.gen_expr(right);
        // 生の整数の `k in 容器`: 条件の中（`gen_cond`）と同じく、キーをボックスに入れずに `CB_CONTAINS_KEY` へ渡す（3-24 の ⅹⅹⅲ）
        if let (BinOp::In | BinOp::NotIn, Ty::Int, Ty::Handle) = (op, lt, rt) {
            if self.bool_result_is_sound(expr, op, left, right) {
                let key = self.raw_key(left, Some((&l, lt))).expect("an integer");
                return (self.emit_contains_key(op, &r, key), Ty::Bool);
            }
        }
        // 片方でもハンドルで、数の演算に落ちない比較・`in` は、真偽をボックスで受けない（2-11）
        if (lt == Ty::Handle || rt == Ty::Handle) && self.bool_result_is_sound(expr, op, left, right) {
            if let Some([(l, lt), (r, rt)]) = self.unbox_operands(op, &l, lt, &r, rt) {
                return self.specialize_binop(op, &l, lt, &r, rt);
            }
            let lh = self.to_handle(&l, lt);
            let rh = self.to_handle(&r, rt);
            return (self.emit_cond_binop(op, &lh, &rh), Ty::Bool);
        }
        self.specialize_binop(op, &l, lt, &r, rt)
    }

    /// `left + right` が文字列の連結と言えるか（両辺の型が `str`・speed_plan.md 2-2）。
    pub(in crate::partial_compiler::llvm_codegen) fn is_concat(&self, left: &Expr, right: &Expr) -> bool {
        use crate::type_check::InferredType as T;
        !self.typed_mode && !self.blk_mode && self.value_ty(left) == Some(T::Str) && self.value_ty(right) == Some(T::Str)
    }

    /// 文字列の連結の連なり `e`（`a + "#" + str(n)`・f 文字列）を、途中の文字列を作らずに 1 回で作る（`CB_STR_CONCAT`）。
    /// `first` があれば `first + e`（`s += e`。`first` の型は実行時に見る）。
    ///
    /// - 部分は左から評価する（今までと同じ順）。リテラルはアリーナに積まずポインタと長さで、`str(n)` / `format(n)` の数は数のまま渡す
    /// - 静的な型が外れていて文字列でない値が来たら、今までの演算と同じ順で計算する（同じ値・同じエラー）。違うのは、エラーになるときに
    ///   後ろの部分が先に評価されていることだけ
    pub(in crate::partial_compiler::llvm_codegen) fn gen_concat(&mut self, first: Option<&str>, e: &Expr) -> String {
        let cp = self.concat_parts_ir_with(e, false);
        let r = self.emit_concat_call(first, &cp);
        self.release_concat_temps(&cp);
        r
    }

    /// 連結の部分が持つ一時領域（[`ConcatParts::temps`]）を手放して表から外す。部分を使い終えた所（連結のコールバックの後）で呼ぶ。
    pub(in crate::partial_compiler::llvm_codegen) fn release_concat_temps(&mut self, cp: &ConcatParts) {
        for t in &cp.temps {
            self.release_temp_owned(t);
        }
    }

    /// `str` のスロットのポインタ `a`（空でありうる）の値を、一時領域へ写す（参照カウントを 1 足す・object_memory_plan.md 3-24 の ⅶ）。戻り値は
    /// 領域のポインタ（`a` が空なら空）で、部分の種類 4 として渡せる。後ろの葉の評価が利用者のコードを動かしてスロットを書き換えても、領域は
    /// 読んだ時の値を持つ。領域は `temps` に積み、呼ぶ側が使い終えたら手放す（抜ける経路はほかの領域と同じく手放す）。
    fn snapshot_str_slot(&mut self, a: &str, temps: &mut Vec<String>) -> String {
        let tmp = self.new_temp_owned_slot(super::super::owned::ObjTy::Str);
        temps.push(tmp.clone());
        let (b_take, b_done) = (self.fresh_blk(), self.fresh_blk());
        let from = self.cur_blk.clone();
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {a}, null"));
        self.br_cond(&isnull, &b_done, &b_take);
        self.start_block(&b_take);
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {a}, align 8"));
        self.emit_rc(&b, crate::interpreter::value::owned_addr::HeapKind::Str, 1);
        self.ec(&format!("store ptr {b}, ptr {tmp}"));
        let take_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        let r = self.fresh_reg();
        self.ec(&format!("{r} = phi ptr [ {tmp}, %{take_end} ], [ null, %{from} ]"));
        r
    }

    /// [`Self::gen_concat`] の前半: 連結の葉を左から評価し、`CB_STR_CONCAT(_AT)` へ渡す部分（[`ArTextPart`] の 24 バイト）と、部分ごとの
    /// 長さの決め方（[`PartLen`]・[`Self::gen_concat_len`] が使う）を作る。コールバックはまだ呼ばない。
    ///
    /// [`ArTextPart`]: crate::interpreter::native_api::ArTextPart
    /// `for_len`（[`Self::gen_concat_len`] から）なら、空だった `str` のスロットの読みの前に保存点を取る（[`PartLen::Slot`] の `miss`）。
    ///
    /// [`Self::gen_concat_len`]: GenCtx::gen_concat_len
    pub(in crate::partial_compiler::llvm_codegen) fn concat_parts_ir_with(&mut self, e: &Expr, for_len: bool) -> ConcatParts {
        let mut leaves: Vec<&Expr> = Vec::new();
        self.concat_leaves(e, &mut leaves);
        let mut parts: Vec<[String; 3]> = Vec::with_capacity(leaves.len());
        let mut lens: Vec<PartLen> = Vec::with_capacity(leaves.len());
        let handle = |h: String| ["i64 0".to_string(), format!("i64 {h}"), "i64 0".to_string()];
        // `str` のスロットをポインタで渡した部分があるか（部分の種類 4・`CB_STR_CONCAT_AT`・object_memory_plan.md 3-1 の ⅴ の ①）。スロットはコールバックが
        // 読むので、渡してよいのは後ろの葉の評価が利用者のコードを動かさないときだけ（[`Self::concat_leaf_inert`]）
        let mut slot_parts = false;
        let mut has_handles = false;
        let mut temps: Vec<String> = Vec::new();
        let n_leaves = leaves.len();
        for (li, leaf) in leaves.iter().copied().enumerate() {
            // 文字の見るだけの値（3-13 の ⅳ）: ポインタと長さ（部分の種類 1）。回る文字列は一時領域が持つ
            if let Some(part) = self.char_view_part(leaf) {
                parts.push(part);
                lens.push(PartLen::Const(1));
                continue;
            }
            // ポインタで持つ `str` のローカル（3-13 の ⅰ・`str_locals.rs`）: 領域をスロットのポインタとして渡す。ローカルは後ろの葉の評価で変わらない
            if let Some(slot) = self.str_slot_of(leaf) {
                let (a, isnull) = self.str_slot_addr(&slot);
                let k = self.fresh_reg();
                self.ec(&format!("{k} = select i1 {isnull}, i64 0, i64 4"));
                let ai = self.fresh_reg();
                self.ec(&format!("{ai} = ptrtoint ptr {a} to i64"));
                parts.push([format!("i64 {k}"), format!("i64 {ai}"), "i64 0".to_string()]);
                lens.push(PartLen::Slot { addr: a, isnull, handle: "0".to_string(), miss: None });
                slot_parts = true;
                continue;
            }
            // 領域へ書く `str` の関数の呼び出し（3-24 の ⅹⅷ・`str_returns.rs`）: 一時領域へ書かせて（`@f_str`）、領域をスロットのポインタとして
            // 渡す（アリーナに積まない）。領域は呼び出しの結果だけが持つので、後ろの葉の評価で変わらない。エラーで抜けたら領域は空のまま
            // `str * int`（3-24 の ⅹⅹⅱ・`text_repeat.rs`）も同じく一時領域へ書く
            if !for_len && !self.terminated && (self.str_ret_call(leaf).is_some() || self.str_repeat_of(leaf).is_some()) {
                let tmp = self.new_temp_owned_slot(super::super::owned::ObjTy::Str);
                if self.emit_str_call_into(&tmp, leaf) || self.emit_str_repeat_into(&tmp, leaf) {
                    temps.push(tmp.clone());
                    let (a, isnull) = self.str_slot_addr(&tmp);
                    let k = self.fresh_reg();
                    self.ec(&format!("{k} = select i1 {isnull}, i64 0, i64 4"));
                    let ai = self.fresh_reg();
                    self.ec(&format!("{ai} = ptrtoint ptr {a} to i64"));
                    let v = self.fresh_reg();
                    self.ec(&format!("{v} = select i1 {isnull}, i64 0, i64 {ai}"));
                    parts.push([format!("i64 {k}"), format!("i64 {v}"), "i64 0".to_string()]);
                    lens.push(PartLen::Slot { addr: a, isnull, handle: "0".to_string(), miss: None });
                    slot_parts = true;
                    continue;
                }
                self.release_temp_owned(&tmp);
            }
            let inert_after = || leaves[li + 1..n_leaves].iter().all(|l| self.concat_leaf_inert(l));
            // 文字列の `str(s)` / `format(s)`（f 文字列の `{x.f}`）は元の文字列なので、引数のスロットを渡す
            let target = match self.text_call_arg(leaf) {
                Some((_, a)) if self.value_ty(a) == Some(crate::type_check::InferredType::Str) => a,
                _ => leaf,
            };
            let slot = match (inert_after(), for_len) {
                // 後ろの葉が利用者のコードを動かす: スロットの値を一時領域へ写して、領域を渡す（3-24 の ⅶ）。長さだけを数える経路は今までどおり
                (false, false) => self
                    .gen_ref_slot_read(target, crate::interpreter::value::SlotKind::Str)
                    .map(|(a, h)| (self.snapshot_str_slot(&a, &mut temps), h, None)),
                (false, true) => None,
                (true, false) => self.gen_ref_slot_read(target, crate::interpreter::value::SlotKind::Str).map(|(a, h)| (a, h, None)),
                (true, true) => self.gen_ref_slot_read_saving(target, crate::interpreter::value::SlotKind::Str),
            };
            if let Some((a, h, miss)) = slot {
                let isnull = self.fresh_reg();
                self.ec(&format!("{isnull} = icmp eq ptr {a}, null"));
                let k = self.fresh_reg();
                self.ec(&format!("{k} = select i1 {isnull}, i64 0, i64 4"));
                let ai = self.fresh_reg();
                self.ec(&format!("{ai} = ptrtoint ptr {a} to i64"));
                let v = self.fresh_reg();
                self.ec(&format!("{v} = select i1 {isnull}, i64 {h}, i64 {ai}"));
                parts.push([format!("i64 {k}"), format!("i64 {v}"), "i64 0".to_string()]);
                lens.push(PartLen::Slot { addr: a, isnull, handle: h, miss });
                slot_parts = true;
                continue;
            }
            match leaf {
                Expr::Str(s) if s.is_empty() => {}
                Expr::Str(s) => {
                    let ptr = self.str_const(s.as_bytes());
                    parts.push(["i64 1".to_string(), ptr, format!("i64 {}", s.len())]);
                    lens.push(PartLen::Const(s.chars().count()));
                }
                leaf => {
                    let text_call = self.text_call_arg(leaf);
                    let (v, vt) = self.gen_expr(text_call.map_or(leaf, |(_, a)| a));
                    let (v, vt) = if text_call.is_some() { self.unbox_num(&v, vt) } else { (v, vt) };
                    lens.push(match (text_call, vt) {
                        (Some(_), Ty::Int) => PartLen::Int(v.clone()),
                        _ => PartLen::Other,
                    });
                    parts.push(match (text_call, vt) {
                        (Some(_), Ty::Int) => ["i64 2".to_string(), format!("i64 {v}"), "i64 0".to_string()],
                        (Some(_), Ty::Float) => {
                            let bits = self.fresh_reg();
                            self.ec(&format!("{bits} = bitcast double {v} to i64"));
                            ["i64 3".to_string(), format!("i64 {bits}"), "i64 0".to_string()]
                        }
                        // 文字列の `str(s)` / `format(s)` は元の文字列
                        (Some((_, a)), _) if self.value_ty(a) == Some(crate::type_check::InferredType::Str) => {
                            handle(self.to_handle(&v, vt))
                        }
                        (Some((id, _)), _) => {
                            let h = self.to_handle(&v, vt);
                            handle(self.emit_fast_builtin(id, &[h]))
                        }
                        (None, _) => handle(self.to_handle(&v, vt)),
                    });
                    has_handles |= parts.last().is_some_and(|p| p[0] == "i64 0");
                }
            }
        }
        ConcatParts { parts, lens, slot_parts, has_handles, temps }
    }

    /// [`Self::gen_concat`] の後半: 部分を並べて `CB_STR_CONCAT`（スロットのポインタの部分があれば `CB_STR_CONCAT_AT`）を呼び、結果のハンドルを返す。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_concat_call(&mut self, first: Option<&str>, cp: &ConcatParts) -> String {
        let arr = self.spill_text_parts(cp);
        let n = cp.parts.len();
        let cb = if cp.slot_parts { CB_STR_CONCAT_AT } else { CB_STR_CONCAT };
        self.call_cb(cb, &[format!("i64 {}", first.unwrap_or("-1")), arr, format!("i32 {n}")])
    }

    /// 連結の部分 `cp` を並べた領域（`ArTextPart` のレイアウト）の `ptr` の引数（部分が無ければ `ptr null`）。
    pub(in crate::partial_compiler::llvm_codegen) fn spill_text_parts(&mut self, cp: &ConcatParts) -> String {
        let parts = &cp.parts;
        let n = parts.len();
        let arr = format!("%_text{}", self.reg);
        self.reg += 1;
        if n > 0 {
            self.ea(&format!("{arr} = alloca [{n} x {{ i64, i64, i64 }}], align 8"));
        }
        for (i, part) in parts.iter().enumerate() {
            for (j, field) in part.iter().enumerate() {
                let ep = self.fresh_reg();
                self.ec(&format!("{ep} = getelementptr inbounds [{n} x {{ i64, i64, i64 }}], ptr {arr}, i32 0, i32 {i}, i32 {j}"));
                self.ec(&format!("store {field}, ptr {ep}"));
            }
        }
        if n > 0 { format!("ptr {arr}") } else { "ptr null".to_string() }
    }

    /// 連結の連なりの葉（左から）。
    pub(in crate::partial_compiler::llvm_codegen) fn concat_leaves<'e>(&self, e: &'e Expr, out: &mut Vec<&'e Expr>) {
        match e {
            Expr::BinOp { op: BinOp::Add, left, right, .. } if self.is_concat(left, right) => {
                self.concat_leaves(left, out);
                self.concat_leaves(right, out);
            }
            e => out.push(e),
        }
    }

    /// `str(x)` / 1 引数の `format(x)`（組み込みそのもの）なら、その番号と引数。
    pub(in crate::partial_compiler::llvm_codegen) fn text_call_arg<'e>(&self, e: &'e Expr) -> Option<(crate::interpreter::FastBuiltin, &'e Expr)> {
        use crate::interpreter::FastBuiltin as B;
        let Expr::Call { func, args, .. } = e else { return None };
        let [CallArg::Positional(a)] = args.as_slice() else { return None };
        // 同じ名前の入れ子の関数（持ち上げた `fn`・2-24）は組み込みではない
        if self.lifted_call(func).is_some() {
            return None;
        }
        [B::Str, B::Format].into_iter().find(|b| self.plain_builtin(func, b.name())).map(|b| (b, a))
    }

    /// 左辺が `i1` の `and` / `or`（4-3）。短絡の順は変えない（`and` は左辺が偽なら右辺を評価しない・`or` は真なら）。
    /// 結果は Python と同じく「決めた側の値」で、右辺も `i1` なら `i1`（`CB_IS_TRUTHY` の往復なし）、
    /// 右辺がほかの型ならハンドル（左辺の `i1` は `select` でハンドルにする）。
    /// ⚠ 以前は左辺をボックスに入れて `CB_IS_TRUTHY` で開け、結果もハンドルで返していた（`if a < b and c < d:` で往復 3 回）。
    fn gen_bool_logic(&mut self, is_and: bool, l: &str, right: &Expr) -> (String, Ty) {
        let rblk = self.fresh_blk();
        let mblk = self.fresh_blk();
        let tag = if is_and { "and" } else { "or" };
        let slot_b = format!("%_{tag}_b{}", self.blk);
        let slot_h = format!("%_{tag}_h{}", self.blk);
        self.blk += 1;
        self.ea(&format!("{slot_b} = alloca i1, align 1"));
        self.ea(&format!("{slot_h} = alloca i64, align 8"));
        self.ec(&format!("store i1 {l}, ptr {slot_b}"));
        let lh = self.to_handle(l, Ty::Bool);
        self.ec(&format!("store i64 {lh}, ptr {slot_h}"));
        if is_and {
            self.br_cond(l, &rblk, &mblk);
        } else {
            self.br_cond(l, &mblk, &rblk);
        }
        self.start_block(&rblk);
        let (r, rt) = self.gen_expr(right);
        if rt == Ty::Bool {
            self.ec(&format!("store i1 {r}, ptr {slot_b}"));
        } else {
            let rh = self.to_handle(&r, rt);
            self.ec(&format!("store i64 {rh}, ptr {slot_h}"));
        }
        self.br(&mblk);
        self.start_block(&mblk);
        let res = self.fresh_reg();
        if rt == Ty::Bool {
            self.ec(&format!("{res} = load i1, ptr {slot_b}"));
            (res, Ty::Bool)
        } else {
            self.ec(&format!("{res} = load i64, ptr {slot_h}"));
            (res, Ty::Handle)
        }
    }

    /// 左辺が `i1` でない `and` / `or`: 左辺をハンドルにして `CB_IS_TRUTHY` で判定し、結果はハンドル（今までどおり）。
    fn gen_logic_handle(&mut self, is_and: bool, l: &str, lt: Ty, right: &Expr) -> (String, Ty) {
        match is_and {
            true => {
                let lh   = self.to_handle(l, lt);
                let lc   = self.to_cond(&lh, Ty::Handle);
                let rblk = self.fresh_blk();
                let mblk = self.fresh_blk();
                let res_al = format!("%_and_res{}", self.blk);
                self.blk += 1;
                self.alloca_buf.push_str(&format!("  {res_al} = alloca i64, align 8\n"));
                // store lh into res before branch
                self.ec(&format!("store i64 {lh}, ptr {res_al}"));
                self.br_cond(&lc, &rblk, &mblk);
                self.start_block(&rblk);
                let (r2, r2t) = self.gen_expr(right);
                let rh = self.to_handle(&r2, r2t);
                self.ec(&format!("store i64 {rh}, ptr {res_al}"));
                self.br(&mblk);
                self.start_block(&mblk);
                let result = self.fresh_reg();
                self.ec(&format!("{result} = load i64, ptr {res_al}"));
                (result, Ty::Handle)
            }
            false => {
                let lh   = self.to_handle(l, lt);
                let lc   = self.to_cond(&lh, Ty::Handle);
                let rblk = self.fresh_blk();
                let mblk = self.fresh_blk();
                let res_al = format!("%_or_res{}", self.blk);
                self.blk += 1;
                self.alloca_buf.push_str(&format!("  {res_al} = alloca i64, align 8\n"));
                self.ec(&format!("store i64 {lh}, ptr {res_al}"));
                self.br_cond(&lc, &mblk, &rblk); // if truthy, skip right
                self.start_block(&rblk);
                let (r2, r2t) = self.gen_expr(right);
                let rh = self.to_handle(&r2, r2t);
                self.ec(&format!("store i64 {rh}, ptr {res_al}"));
                self.br(&mblk);
                self.start_block(&mblk);
                let result = self.fresh_reg();
                self.ec(&format!("{result} = load i64, ptr {res_al}"));
                (result, Ty::Handle)
            }
        }
    }

    /// 割る数 `r` が 0 なら `ZeroDivisionError` を出して戻る検査（known_bugs.md #43）。0 でないリテラルなら何も出さない。
    ///
    /// 0 だったら、typed 変種は `ErrSlot` へ書いて `ret i32 1`、ほかは `CB_ZERO_DIV` でエラーを積み、`raise` と同じくすぐ戻る
    /// （`fail_sites` を数えるので、直接呼んだ側も `check_exc_after_call` で戻る）。ポインタで呼ぶ変種（`blk_mode`）も同じ経路
    /// （`CB_ZERO_DIV` はエラーを積むだけなので持てる・`blk_allowed_cb`）。
    /// ⚠ 以前は検査が無く、`int` の `//` / `%` は CPU の例外で**プロセスごと落ち**、`int / int` は `inf`、`float` の `//` / `%` は `nan` になった。
    fn emit_zero_guard(&mut self, r: &str, ty: Ty, kind: i32) {
        // `fmt_float` の形（`2.0` / `1e+300`）か整数のリテラル。レジスタ（`%..`）は parse に失敗する
        let literal = match ty {
            Ty::Float => r.parse::<f64>().ok().map(|v| v != 0.0),
            _ => r.parse::<i64>().ok().map(|v| v != 0),
        };
        if literal == Some(true) {
            return;
        }
        let bad_c = self.fresh_reg();
        match ty {
            Ty::Float => self.ec(&format!("{bad_c} = fcmp oeq double {r}, 0.0")),
            _ => self.ec(&format!("{bad_c} = icmp eq i64 {r}, 0")),
        }
        self.emit_zero_div_error(&bad_c, kind);
    }

    /// `bad_c` が真なら `ZeroDivisionError`（文言は `ops::ZERO_DIV_MESSAGES` の `kind` 番）を出して戻る（[`Self::emit_zero_guard`] の本体）。
    fn emit_zero_div_error(&mut self, bad_c: &str, kind: i32) {
        let (bad, ok) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(bad_c, &bad, &ok);
        self.start_block(&bad);
        if self.typed_mode {
            let msg = crate::interpreter::ops::ZERO_DIV_MESSAGES[kind as usize];
            self.emit_typed_error_return("ZeroDivisionError", msg, false);
        } else {
            self.call_cb(CB_ZERO_DIV, &[format!("i32 {kind}")]);
            self.note_fail_site();
            self.emit_exception_return();
        }
        self.start_block(&ok);
    }

    /// int の結果があふれたら（`bad` が真なら）`OverflowError` を出して戻る（open_bugs.md の #22）。`kind` は
    /// `ops::ARITH_ERRORS` の番号（例外の種類もその表が決める）。typed 変種は ErrSlot へ書いて `ret i32 1`、ほかは `CB_INT_OVERFLOW` でエラーを積んで戻る
    /// （[`Self::emit_zero_guard`] と同じ形。ポインタで呼ぶ変種も同じ経路で、フラグを返して戻る・object_memory_plan.md 3-1 の ⅵ の ④ の ②）。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_overflow_guard(&mut self, bad: &str, kind: usize) {
        let (bad_blk, ok) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(bad, &bad_blk, &ok);
        self.start_block(&bad_blk);
        if self.typed_mode {
            let (class, msg) = crate::interpreter::ops::ARITH_ERRORS[kind];
            self.emit_typed_error_return(class, msg, false);
        } else {
            self.call_cb(CB_INT_OVERFLOW, &[format!("i32 {kind}")]);
            // エラーのフラグを返してすぐ戻るので、呼ぶ側は戻り値で見分ける（speed_plan.md 3-15・`overflow_fns`）
            self.note_overflow_site();
            self.emit_exception_return();
        }
        self.start_block(&ok);
    }

    /// `double` のべき乗 `l ** r`。有限の数どうしの結果が無限大なら、底が 0 のとき `ZeroDivisionError`、ほかは `OverflowError`、`nan` なら `ValueError` を出して戻る
    /// （インタープリターの `ops::float_pow` と同じ決まり・open_bugs.md の #68。以前は `inf` を返した）。
    fn emit_float_pow(&mut self, l: &str, r: &str) -> String {
        const INF: &str = "0x7FF0000000000000";
        let res = self.fresh_reg();
        self.ec(&format!("{res} = call double @llvm.pow.f64(double {l}, double {r})"));
        // `|v|` と無限大の比較（`cond`: `ueq` = 無限大か `nan`・`one` = 有限）
        let abs_cmp = |g: &mut Self, v: &str, cond: &str| {
            let (abs, c) = (g.fresh_reg(), g.fresh_reg());
            g.ec(&format!("{abs} = call double @llvm.fabs.f64(double {v})"));
            g.ec(&format!("{c} = fcmp {cond} double {abs}, {INF}"));
            c
        };
        let odd = abs_cmp(self, &res, "ueq");
        let (check, done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&odd, &check, &done);
        self.start_block(&check);
        let (lf, rf) = (abs_cmp(self, l, "one"), abs_cmp(self, r, "one"));
        let (finite, zero, zero_neg) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{finite} = and i1 {lf}, {rf}"));
        self.ec(&format!("{zero} = fcmp oeq double {l}, 0.0"));
        self.ec(&format!("{zero_neg} = and i1 {finite}, {zero}"));
        self.emit_zero_div_error(&zero_neg, 6);
        let (nan, fraction) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{nan} = fcmp uno double {res}, 0.0"));
        self.ec(&format!("{fraction} = and i1 {finite}, {nan}"));
        self.emit_overflow_guard(&fraction, 9);
        self.emit_overflow_guard(&finite, 8);
        self.br(&done);
        self.start_block(&done);
        res
    }

    /// int の加減乗（`sadd` / `ssub` / `smul`）をあふれの確かめつきで出す（open_bugs.md の #22。以前は折り返した）。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_checked_int(&mut self, name: &str, l: &str, r: &str, kind: usize) -> String {
        let pair = self.fresh_reg();
        self.ec(&format!("{pair} = call {{ i64, i1 }} @llvm.{name}.with.overflow.i64(i64 {l}, i64 {r})"));
        let res = self.fresh_reg();
        self.ec(&format!("{res} = extractvalue {{ i64, i1 }} {pair}, 0"));
        let bad = self.fresh_reg();
        self.ec(&format!("{bad} = extractvalue {{ i64, i1 }} {pair}, 1"));
        self.emit_overflow_guard(&bad, kind);
        res
    }

    pub(in crate::partial_compiler::llvm_codegen) fn specialize_binop(&mut self, op: &BinOp, l: &str, lt: Ty, r: &str, rt: Ty) -> (String, Ty) {
        // If either side is a handle: 両方とも数と言えるなら取り出してネイティブの演算（2-10）、ほかは cb_binop.
        if lt == Ty::Handle || rt == Ty::Handle {
            if let Some([(l, lt), (r, rt)]) = self.unbox_operands(op, l, lt, r, rt) {
                return self.specialize_binop(op, &l, lt, &r, rt);
            }
            let op_code = binop_code(op);
            let lh = self.to_handle(l, lt);
            let rh = self.to_handle(r, rt);
            let res = self.call_cb(CB_BINOP, &[format!("i32 {op_code}"), format!("i64 {lh}"), format!("i64 {rh}")]);
            return (res, Ty::Handle);
        }

        // Promote mixed Int/Float → Float
        let (l_s, r_s, nt): (String, String, Ty) = match (lt, rt) {
            (Ty::Int, Ty::Float) => {
                let lf = self.to_f64(l, lt); (lf, r.to_string(), Ty::Float)
            }
            (Ty::Float, Ty::Int) => {
                let rf = self.to_f64(r, rt); (l.to_string(), rf, Ty::Float)
            }
            _ => (l.to_string(), r.to_string(), lt),
        };
        let (l, r) = (l_s.as_str(), r_s.as_str());

        match (op, nt) {
            // 64 bit に入らなければ `OverflowError`（VM の `apply_binop` と同じ・open_bugs.md の #22）
            (BinOp::Add, Ty::Int)  => (self.emit_checked_int("sadd", l, r, 0), Ty::Int),
            (BinOp::Sub, Ty::Int)  => (self.emit_checked_int("ssub", l, r, 1), Ty::Int),
            (BinOp::Mul, Ty::Int)  => (self.emit_checked_int("smul", l, r, 2), Ty::Int),
            (BinOp::Div, Ty::Int)  => {
                self.emit_zero_guard(r, Ty::Int, 0);
                let lf = self.to_f64(l, Ty::Int);
                let rf = self.to_f64(r, Ty::Int);
                let res = self.fresh_reg();
                self.ec(&format!("{res} = fdiv double {lf}, {rf}"));
                (res, Ty::Float)
            }
            (BinOp::FloorDiv, Ty::Int) => {
                self.emit_zero_guard(r, Ty::Int, 1);
                // `i64::MIN // -1` は 64 bit に入らない（割る数が -1 でないリテラルなら確かめない）
                if r.parse::<i64>().map_or(true, |d| d == -1) {
                    let (c1, c2, bad) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
                    self.ec(&format!("{c1} = icmp eq i64 {l}, {}", i64::MIN));
                    self.ec(&format!("{c2} = icmp eq i64 {r}, -1"));
                    self.ec(&format!("{bad} = and i1 {c1}, {c2}"));
                    self.emit_overflow_guard(&bad, 5);
                }
                let res = self.fresh_reg();
                self.ec(&format!("{res} = call i64 @_tl_idiv(i64 {l}, i64 {r})"));
                (res, Ty::Int)
            }
            (BinOp::Mod, Ty::Int) => {
                self.emit_zero_guard(r, Ty::Int, 2);
                let res = self.fresh_reg();
                self.ec(&format!("{res} = call i64 @_tl_imod(i64 {l}, i64 {r})"));
                (res, Ty::Int)
            }
            (BinOp::BitAnd, Ty::Int) => { let res = self.fresh_reg(); self.ec(&format!("{res} = and i64 {l}, {r}")); (res, Ty::Int) }
            (BinOp::BitOr,  Ty::Int) => { let res = self.fresh_reg(); self.ec(&format!("{res} = or i64 {l}, {r}")); (res, Ty::Int) }
            (BinOp::BitXor, Ty::Int) => { let res = self.fresh_reg(); self.ec(&format!("{res} = xor i64 {l}, {r}")); (res, Ty::Int) }
            // シフトの量が 0〜63 のリテラル: 命令 1 つ（`<<` は上の桁が落ちたら `OverflowError`・open_bugs.md の #22）。
            // ほかの量（負は `ValueError`・64 以上・変数）は VM と同じ `apply_binop` へ（以前は量の下位 6 bit を使い、折り返した）
            (BinOp::LShift | BinOp::RShift, Ty::Int) if r.parse::<i64>().is_ok_and(|s| (0..64).contains(&s)) => {
                let res = self.fresh_reg();
                if matches!(op, BinOp::RShift) {
                    self.ec(&format!("{res} = ashr i64 {l}, {r}"));
                } else {
                    self.ec(&format!("{res} = shl i64 {l}, {r}"));
                    let (back, bad) = (self.fresh_reg(), self.fresh_reg());
                    self.ec(&format!("{back} = ashr i64 {res}, {r}"));
                    self.ec(&format!("{bad} = icmp ne i64 {back}, {l}"));
                    self.emit_overflow_guard(&bad, 4);
                }
                (res, Ty::Int)
            }

            (BinOp::Add, Ty::Float) => { let res = self.fresh_reg(); self.ec(&format!("{res} = fadd double {l}, {r}")); (res, Ty::Float) }
            (BinOp::Sub, Ty::Float) => { let res = self.fresh_reg(); self.ec(&format!("{res} = fsub double {l}, {r}")); (res, Ty::Float) }
            (BinOp::Mul, Ty::Float) => { let res = self.fresh_reg(); self.ec(&format!("{res} = fmul double {l}, {r}")); (res, Ty::Float) }
            // ゼロ除算は `ZeroDivisionError`（open_bugs.md の #22・2026-12-23。以前は `inf` / `nan`）。割る数がリテラルなら確かめは出ない
            (BinOp::Div, Ty::Float) => {
                self.emit_zero_guard(r, Ty::Float, 5);
                let res = self.fresh_reg();
                self.ec(&format!("{res} = fdiv double {l}, {r}"));
                (res, Ty::Float)
            }
            // ⚠ CPython の `_float_div_mod` と同じ手順（`fmod` で余りを出し、符号を割る数へ合わせる）。
            //   以前は `floor(a/b)` / `a - floor(a/b)*b` で、`a/b` の丸めを拾って端でずれていた
            //   （`0.1 % 0.01` が `0.0`・`-1.0 % inf` が `nan`）。インタープリタの `ops::py_float_div_mod` と同じ式。
            // ゼロ除算はインタープリタと同じ `ZeroDivisionError`（known_bugs.md #43）。
            (BinOp::FloorDiv, Ty::Float) => {
                self.emit_zero_guard(r, Ty::Float, 3);
                let res = self.fresh_reg();
                self.ec(&format!("{res} = call double @_tl_ffloordiv(double {l}, double {r})"));
                (res, Ty::Float)
            }
            (BinOp::Mod, Ty::Float) => {
                self.emit_zero_guard(r, Ty::Float, 4);
                let res = self.fresh_reg();
                self.ec(&format!("{res} = call double @_tl_fmod(double {l}, double {r})"));
                (res, Ty::Float)
            }
            (BinOp::Pow, Ty::Float) => {
                (self.emit_float_pow(l, r), Ty::Float)
            }

            // Comparisons (work for both Int and Float)
            (BinOp::Eq,    Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp eq  i64 {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::NotEq, Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp ne  i64 {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::Lt,    Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp slt i64 {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::LtEq,  Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp sle i64 {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::Gt,    Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp sgt i64 {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::GtEq,  Ty::Int)   => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = icmp sge i64 {l}, {r}")); (r2, Ty::Bool) }

            (BinOp::Eq,    Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp oeq double {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::NotEq, Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp une double {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::Lt,    Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp olt double {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::LtEq,  Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp ole double {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::Gt,    Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp ogt double {l}, {r}")); (r2, Ty::Bool) }
            (BinOp::GtEq,  Ty::Float) => { let r2 = self.fresh_reg(); self.ec(&format!("{r2} = fcmp oge double {l}, {r}")); (r2, Ty::Bool) }

            _ => {
                // Fall back to cb_binop for anything not directly lowered
                let op_code = binop_code(op);
                let lh  = self.to_handle(l, nt);
                let rh  = self.to_handle(r, nt);
                let res = self.call_cb(CB_BINOP, &[format!("i32 {op_code}"), format!("i64 {lh}"), format!("i64 {rh}")]);
                (res, Ty::Handle)
            }
        }
    }
}

/// 連結の部分の配列（[`GenCtx::concat_parts_ir_with`]）。
///
/// - `parts`（`Vec<[String; 3]>`）: `ArTextPart` の 24 バイト（`i64 <種類>`・`i64 <a>`・`i64 <b>`）
/// - `lens`（`Vec<PartLen>`）: 部分ごとの長さ（文字数）の決め方（`parts` と同じ順序）
/// - `slot_parts`（`bool`）: スロットのポインタの部分（種類 4）があるか
pub(in crate::partial_compiler::llvm_codegen) struct ConcatParts {
    pub(in crate::partial_compiler::llvm_codegen) parts: Vec<[String; 3]>,
    pub(in crate::partial_compiler::llvm_codegen) lens: Vec<PartLen>,
    pub(in crate::partial_compiler::llvm_codegen) slot_parts: bool,
    /// 部分に値のハンドル（種類 0）があるか（スロットのポインタの部分が空のときのハンドルは数えない・3-13 の頼り方の区別）
    pub(in crate::partial_compiler::llvm_codegen) has_handles: bool,
    /// スロットの値を写した一時領域（3-24 の ⅶ・`GenCtx::snapshot_str_slot`）。使い終えたら [`GenCtx::release_concat_temps`] で手放す
    pub(in crate::partial_compiler::llvm_codegen) temps: Vec<String>,
}

/// 連結の部分 1 つの文字数を、文字列を作らずに決める方法（object_memory_plan.md 3-1 の ⅴ の ⑤）。
pub(in crate::partial_compiler::llvm_codegen) enum PartLen {
    /// リテラル（文字数はコンパイル時に分かる）
    Const(usize),
    /// `str(n)` / `format(n)` の `int`（生の値のレジスタ・桁数を生成コードが数える）
    Int(String),
    /// `str` のスロットのポインタ（`addr`・空なら `isnull` が真で、部分は読んだ値のハンドル `handle`）。`miss` は空のときに読む前に取った
    /// 保存点（[`GenCtx::concat_parts_ir_with`] の `for_len` のときだけ）
    Slot { addr: String, isnull: String, handle: String, miss: Option<SlotMiss> },
    /// ほか（ハンドル・`float`）: 文字列を作って数える
    Other,
}
