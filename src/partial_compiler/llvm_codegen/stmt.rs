// llvm_codegen/stmt.rs — 文の LLVM IR 生成: gen_stmts / gen_stmt。

use crate::ast::{BinOp, Expr, Stmt};
use super::*;

impl<'a> GenCtx<'a> {
    pub fn gen_stmts(&mut self, stmts: &[Stmt]) {
        // この順序で宣言した持っているポインタは、並びの終わりで手放す（抜ける経路は抜ける所で手放す・object_memory_plan.md 3-9）
        let owned_depth = self.owned_scopes.len();
        // この順序で作ったセルは、並びの終わりで見えなくなる（後で読む同じ名前は外側の束縛・`cells.rs`）
        let cells = (!self.cell_names.is_empty()).then(|| self.cells.clone());
        for s in stmts { self.gen_stmt(s); }
        self.end_owned_scope(owned_depth);
        if let Some(cells) = cells {
            self.cells = cells;
        }
    }

    pub(super) fn gen_stmt(&mut self, stmt: &Stmt) {
        // 例外がこのフレームを伝わるときの枠の位置（4-2 の ⅰ）。入れ子の文を抜けたら戻す（`while` の条件のエラーは `while` の位置）
        let pos = stmt.position().filter(|s| s.line > 0).cloned();
        if pos.is_none() {
            return self.gen_stmt_at(stmt);
        }
        let prev = std::mem::replace(&mut self.cur_stmt_span, pos);
        let prev_call = self.cur_call_span.take();
        self.gen_stmt_at(stmt);
        self.promote_declared(stmt);
        self.cur_stmt_span = prev;
        self.cur_call_span = prev_call;
    }

    fn gen_stmt_at(&mut self, stmt: &Stmt) {
        match stmt {
            // 宣言の複製は VM と同じ（`let` / `mut` は `bind_decl`・`const` はそのまま・1-6）。
            // ⚠ 以前は 3 つとも単なる格納で、`mut q = o.inner` が `o.inner` と共有されていた。
            Stmt::Let(name, ann, expr, _) | Stmt::Mut(name, ann, expr, _) | Stmt::Const(name, ann, expr, _) => {
                // ポインタで持つ数の `list`（3-11 の ⅰ）なら束縛まで済む
                if matches!(stmt, Stmt::Mut(..)) && self.gen_addr_list_decl(name, expr) {
                    return;
                }
                // ポインタで持つ `dict` / `set`（3-27 の ⅴ）なら束縛まで済む
                if matches!(stmt, Stmt::Mut(..)) && self.gen_owned_dict_decl(name, ann, expr) {
                    return;
                }
                // 呼び先へ直接呼ぶ関数・クラス・バインドメソッド（3-27 の ⅶ）なら何も出さない
                if matches!(stmt, Stmt::Let(..)) && self.gen_fn_alias_decl(name, expr) {
                    return;
                }
                // 要素ごとの変数で持つ数の `tuple`（3-27 の ⅵ）なら束縛まで済む
                if matches!(stmt, Stmt::Let(..)) && self.gen_tuple_local_decl(name, expr) {
                    return;
                }
                // フィールドの値をポインタで持つ `let`（3-24 の ⅹⅲ・`field_views.rs`）なら束縛まで済む
                if matches!(stmt, Stmt::Let(..)) && self.gen_view_decl(name, expr) {
                    return;
                }
                // ポインタで持つ `str` のローカル（3-13 の ⅰ）なら束縛まで済む
                if matches!(stmt, Stmt::Mut(..) | Stmt::Let(..)) && self.gen_str_local_decl(name, expr) {
                    return;
                }
                // ポインタで持つローカル（3-10 の ⅱ）なら束縛まで済む
                let (v, vt) = match stmt {
                    Stmt::Const(..) => self.gen_expr(expr),
                    _ => match self.gen_addr_local_decl(name, expr) {
                        Some(r) => r,
                        None => return,
                    },
                };
                // 数と言えるハンドルは取り出して、変数を数の領域にする（2-10）
                let (v, vt) = self.unbox_decl(v, vt, ann);
                // 共用体や `Any` の `mut` 変数は、後で数でない値を持ちうるのでハンドルで持つ
                let st = match stmt {
                    Stmt::Mut(..) if !super::num::decl_keeps_native(ann) => Ty::Handle,
                    _ => store_ty(vt),
                };
                let ptr = self.alloca_var(name, st);
                let coerced = match st {
                    Ty::Int   => self.to_i64(&v, vt),
                    Ty::Float => self.to_f64(&v, vt),
                    _         => {
                        let h = self.to_handle(&v, vt);
                        match stmt {
                            // 試験用のフラグ（3-9）: 束縛したオブジェクトを持っているポインタでも持つ（フラグが無ければそのまま）
                            Stmt::Let(..) => {
                                let b = self.bind_decl(&h, vt, false, expr);
                                self.owned_test_decl(name, &b, expr)
                            }
                            Stmt::Mut(..) => {
                                let b = self.bind_decl(&h, vt, true, expr);
                                self.owned_test_decl(name, &b, expr)
                            }
                            Stmt::Const(..) => h,
                            _ => unreachable!("outer arm matches only let / mut / const"),
                        }
                    }
                };
                self.store_val(st, &coerced, &ptr.clone());
                // ブロックのポインタを持つ `dict`（3-3 の ⅳ）
                if st == Ty::Handle {
                    self.after_dict_decl(name, ann, expr, &ptr);
                    // 中身をポインタで読む `bytes`（3-27 の ⅵ）
                    if matches!(stmt, Stmt::Let(..)) {
                        self.after_bytes_bind(name, &coerced);
                    }
                    // 作りたての値のブロックを変数のブロックの領域へ（3-24 の ⅵ）
                    self.seed_built_block(&ptr, &coerced);
                }
            }
            // モジュールの最上位の変数（full_compile_plan.md 5-2・`module_globals.rs`）
            Stmt::Assign { name, value, .. } if self.place_of(name).is_some() => self.gen_global_assign(name, value),
            Stmt::CompoundAssign { name, op, value, .. } if self.place_of(name).is_some() => self.gen_global_augassign(name, op, value),
            Stmt::Static(name, value, span) => self.gen_static(stmt, name, value, span),
            // 値として持つ入れ子の関数（`cells.rs`・5-5）。直接呼ぶだけの関数は何も出さない
            Stmt::FnDef { .. } | Stmt::GenDef { .. } => self.gen_nested_def(stmt),
            Stmt::Freeze(name, _) if self.module_global(name).is_some() => self.gen_global_freeze(name),
            Stmt::Assign { name, value, .. } => {
                // カーソルの `x = x.g`（3-24 の ⅻ・`cursor_locals.rs`）
                if self.gen_cursor_step(name, value) {
                    return;
                }
                // ポインタで持つローカルの束縛し直し（3-17）
                if self.gen_addr_local_rebind(name, value) {
                    return;
                }
                // ポインタで持つ `str` のローカル（3-13 の ⅰ）
                if self.gen_str_local_assign(name, value) {
                    return;
                }
                let (v, vt) = self.gen_expr(value);
                if let Some((ptr, st)) = self.locals.get(name).cloned() {
                    let coerced = match st {
                        Ty::Int   => self.to_i64(&v, vt),
                        Ty::Float => self.to_f64(&v, vt),
                        // 再代入は `mut x = e` と同じく写す（VM の `StoreLocalDeepCopy` と同じ `bind_copy`・open_bugs.md #75）。⚠ 古い値は
                        // アリーナのスロットにも残るので、VM のように放してから判定することはできない（共有していれば写す）
                        _         => {
                            let h = self.to_handle(&v, vt);
                            self.reassign_bind(name, &ptr, &h, vt, value)
                        }
                    };
                    self.store_val(st, &coerced, &ptr);
                    // 試験用のフラグ（3-9）: 領域のある変数なら新しい値を持つ
                    if st == Ty::Handle {
                        self.owned_test_assign(name, &coerced);
                    }
                }
            }
            Stmt::CompoundAssign { name, op, value, node_id, .. } => {
                // ポインタで持つ `str` のローカル（3-13 の ⅰ）
                if self.gen_str_local_augassign(name, op, value) {
                    return;
                }
                let (ptr, lt) = self.locals.get(name).cloned()
                    .unwrap_or_else(|| ("%_UNDEF".to_string(), Ty::Handle));
                // クラスの値の `x op= e`: 左のクラスの演算子のメソッドを直接呼ぶ（3-24 の ⅹⅸ）。結果の扱いは下と同じ
                let direct = self.emit_compound_operator_call(name, op, value, *node_id);
                let (lv_raw, direct) = match direct {
                    Some(r) => (String::new(), Some(r)),
                    None => {
                        let lv_raw = self.fresh_reg();
                        let t_str  = llvm_ty(lt);
                        self.ec(&format!("{lv_raw} = load {t_str}, ptr {ptr}"));
                        (lv_raw, None)
                    }
                };
                // `s += <文字列>`: 連なり全体を 1 回で（`s` が文字列かは実行時に見る・2-2）
                if direct.is_none()
                    && lt == Ty::Handle
                    && *op == BinOp::Add
                    && !self.typed_mode
                    && !self.blk_mode
                    && self.value_ty(value) == Some(crate::type_check::InferredType::Str)
                {
                    let res = self.gen_concat(Some(&lv_raw), value);
                    self.store_val(lt, &res, &ptr);
                    return;
                }
                let (res, rest) = match direct {
                    Some(r) => r,
                    None => {
                        let (rv, rt) = self.gen_expr(value);
                        self.specialize_binop(op, &lv_raw, lt, &rv, rt)
                    }
                };
                let coerced = match lt {
                    Ty::Int   => self.to_i64(&res, rest),
                    Ty::Float => self.to_f64(&res, rest),
                    // 数でない結果（`xs += ys`・`xs *= 2`）は再代入と同じく写す（#75）。数の結果（`rest` が数）は写さない
                    _ if rest != Ty::Handle => self.to_handle(&res, rest),
                    _ => {
                        let h = self.to_handle(&res, rest);
                        self.call_cb(CB_BIND_VALUE, &[format!("i32 {}", crate::interpreter::BindCopy::DeepCopy as i32), format!("i64 {h}")])
                    }
                };
                self.store_val(lt, &coerced, &ptr);
            }
            // 代入は VM の `SetAttr` / `SetTraitAttr` と同じ入口（`attr_assign_evaled` / `trait_assign_evaled`・1-4）。
            // 代入先の形は `stmt_eligible` が `obj.attr` / `obj::T.attr` に絞っている。
            // `obj[b:e:s] = v`（speed_plan.md 2-21）: 値 → 容器 → 境界の順
            Stmt::AttrAssign { target: Expr::Subscript { object, index, .. }, value, span: _ }
                if matches!(**index, Expr::Slice { .. }) =>
            {
                let Expr::Slice { begin, end, step } = &**index else { unreachable!("checked by the guard") };
                let (v, vt) = self.gen_expr(value);
                let vh = self.to_handle(&v, vt);
                let (obj, ot) = self.gen_expr(object);
                let oh = self.to_handle(&obj, ot);
                let args = self.gen_slice_parts([begin, end, step]);
                self.emit_recv_fresh(&oh);
                self.call_cb(CB_SET_SLICE, &[vec![format!("i64 {oh}")], args, vec![format!("i64 {vh}")]].concat());
            }
            // `obj[key] = v`（speed_plan.md 2-7）: VM と同じく、値 → 容器 → キーの順に評価する
            Stmt::LetTuple { targets, value, .. } => self.gen_let_tuple(targets, value),
            Stmt::AttrAssign { target: target @ Expr::Subscript { object, index, .. }, value, span: _ } => {
                // ポインタで持つ数の `list`（3-11 の ⅰ）
                if self.gen_addr_list_assign(object, index, value) {
                    return;
                }
                // ポインタで持つ `dict`（3-27 の ⅴ）
                if self.gen_owned_dict_put(object, index, value) {
                    return;
                }
                let (v, vt) = self.gen_expr(value);
                // 数の `list` のスロット（3-11 の ⅳ）
                if self.gen_slot_list_set(object, index, &v, vt) {
                    return;
                }
                let (oh, key) = self.gen_item_operands(object, index);
                // ブロックのポインタを持つ `dict` の既にあるキーへの数（3-3 の ⅳ・外れたら下と同じ従来の経路）
                if matches!(vt, Ty::Int | Ty::Float) && self.sound_num(target) == Some(vt) {
                    let (oh2, key2, v2) = (oh.clone(), key.clone(), v.clone());
                    if self.gen_dict_put_num(object, &key, &v, vt, move |s| {
                        s.with_elem_ptr(&oh2, &key2, vt, |s, p| match p {
                            Some(p) => s.ec(&format!("store {} {v2}, ptr {p}, align 8", llvm_ty(vt))),
                            None => s.emit_set_item(&oh2, &key2, &v2, vt),
                        })
                    }) {
                        return;
                    }
                }
                // 要素も値も同じ種類の数なら、今ある要素のポインタへ書く（ポインタが空なら今までの入口）
                if matches!(vt, Ty::Int | Ty::Float) && !self.typed_mode && !self.blk_mode && self.sound_num(target) == Some(vt) {
                    self.with_elem_ptr(&oh, &key, vt, |s, p| match p {
                        Some(p) => s.ec(&format!("store {} {v}, ptr {p}, align 8", llvm_ty(vt))),
                        None => s.emit_set_item(&oh, &key, &v, vt),
                    });
                    return;
                }
                self.emit_set_item(&oh, &key, &v, vt);
            }
            Stmt::AttrCompoundAssign { target: target @ Expr::Subscript { object, index, .. }, op, value, span: _ } => {
                // ポインタで持つ数の `list`（3-11 の ⅰ）
                if self.gen_addr_list_compound(object, index, op, value) {
                    return;
                }
                // ポインタで持つ `dict`（3-27 の ⅴ）
                if self.gen_owned_dict_compound(object, index, op, value) {
                    return;
                }
                self.gen_item_compound(target, object, index, op, value);
            }
            Stmt::AttrAssign { target, value, span: _ } => {
                let (object, trait_name, attr) = attr_target(target);
                // 作りたての子をポインタのままスロットへ移す `p.c = C(..)`（3-10 の ⅸ・`owned_stores.rs`）
                if trait_name.is_none() && self.gen_owned_child_store(object, attr, value) {
                    return;
                }
                // タグ付きのスロットへ作りたてのインスタンス・連結の `str` をポインタのまま移す（3-21 の ⅸ・`tagged_stores.rs`）
                if trait_name.is_none() && self.gen_tagged_obj_store(object, attr, value) {
                    return;
                }
                // ポインタで持つローカルの数のフィールド（3-10 の ⅱ）: 値 → ポインタへ書く。書けない形は下の経路（レシーバの評価がハンドルにする）
                if let (None, Some(al)) = (trait_name, self.addr_local_of(object)) {
                    if self.addr_local_writable(&al, attr) {
                        let (val, vt) = self.gen_expr(value);
                        if self.emit_addr_local_write(&al, attr, &val, vt) {
                            return;
                        }
                        let h = self.addr_local_handle(&al);
                        self.emit_attr_assign_typed(&h, attr, &val, vt);
                        return;
                    }
                }
                // ポインタで持つローカルの子の数のフィールド `p.c.f = v`（3-10 の ⅵ）: 値 → ポインタへ書く。書けなければ `p.c` を読んでから
                if let (None, Some((al, c, cc))) = (trait_name, self.addr_local_child(object)) {
                    if self.direct_write_field(&cc, attr) {
                        let (val, vt) = self.gen_expr(value);
                        if !self.emit_addr_local_child_write(object, attr, &val, vt) {
                            let h = self.addr_local_handle(&al);
                            let (oh, _) = self.emit_attr_read(&h, &c, None);
                            self.emit_attr_assign_typed(&oh, attr, &val, vt);
                        }
                        return;
                    }
                }
                // ポインタで受け取る `mut` 仮引数の数のフィールド `p.f = v` と子の `p.c.f = v`（3-10 の ⅶ）: 値 → ブロックへ書く
                if trait_name.is_none() {
                    if self.mut_addr_param_of(object).is_some_and(|c| self.direct_write_field(&c, attr)) {
                        let (val, vt) = self.gen_expr(value);
                        if !self.emit_addr_param_write(object, attr, &val, vt) {
                            let h = self.addr_param_handle(ident_name(object).unwrap_or_default()).expect("a registered parameter");
                            self.emit_attr_assign_typed(&h, attr, &val, vt);
                        }
                        return;
                    }
                    if self.addr_param_child_class(object).is_some_and(|cc| self.direct_write_field(&cc, attr)) {
                        let (val, vt) = self.gen_expr(value);
                        if !self.emit_addr_param_child_write(object, attr, &val, vt) {
                            let oh = self.addr_param_child_handle(object).expect("a registered parameter");
                            self.emit_attr_assign_typed(&oh, attr, &val, vt);
                        }
                        return;
                    }
                }
                // インスタンスの配列のスロットの要素の数のフィールド `x.f[i].a = v`（3-11 の ⅴ）
                if trait_name.is_none() && self.gen_slot_elem_write(object, attr, value) {
                    return;
                }
                // ポインタで呼ぶ変種の本体の `self.f = v`（7-14）: 検査なしで書く（呼ぶ側が不変でないことを確かめてある）
                if trait_name.is_none() && self.blk_self.is_some() && ident_name(object) == Some("self") {
                    let (val, vt) = self.gen_expr(value);
                    self.emit_blk_self_write(attr, &val, vt);
                    return;
                }
                if let (None, Some(c)) = (trait_name, self.blk_self_child(object)) {
                    let (val, vt) = self.gen_expr(value);
                    self.emit_blk_child_write(c, attr, &val, vt);
                    return;
                }
                // `a.b.f = "<リテラル>"`・`a.b.c = q`（入れ子のレシーバの `str` のスロット・子のインスタンスのスロット）を、`a.b` を積まずポインタで書く（3-24 の ⅺ）
                if trait_name.is_none()
                    && (self.gen_nested_str_lit_store(object, attr, value) || self.gen_nested_child_store(object, attr, value))
                {
                    return;
                }
                // `a.b.c = v`（途中に属性が 1 段以上）で値の評価が何も起こさなければ、途中を積まない 1 回の呼び出し（12-3）
                // `a.b.x = v` で `a.b` が raw レイアウトのクラス・値の評価が何も起こさないなら、`a.b` を積まずにポインタへ書く（8-7）
                if trait_name.is_none() && self.emit_nested_field_assign(object, attr, value) {
                    return;
                }
                // 値が raw レイアウトのクラスの数値のフィールドを読むなら、読み書きするポインタを先に確かめる（7-17 ②）
                if trait_name.is_none() && self.emit_checked_nested_assign(object, attr, value) {
                    return;
                }
                if trait_name.is_none() && self.emit_attr_path_assign(target, value) {
                    return;
                }
                // `str` のスロットへ連結をポインタで書く（3-21 の ⅲ・`str_fields.rs`）
                if trait_name.is_none() && self.gen_str_field_assign(object, attr, value, false) {
                    return;
                }
                // `str` のスロットへポインタで持つ `str` の名前を書く（3-24 の ⅸ・`str_fields.rs`）
                if trait_name.is_none() && self.gen_str_slot_field_store(object, attr, value, None) {
                    return;
                }
                // trait で宣言したフィールド `x::T.f = v` を修飾しない `x.f` と同じポインタへ書く（3-24 の ⅹ・`expr/fields.rs`）
                if let Some(t) = trait_name {
                    if self.gen_trait_field_store(object, t, attr, value) {
                        return;
                    }
                }
                // ⚠ 値を先に評価し、レシーバを後に評価する（VM・CPython・複合代入と同じ・known_bugs.md #70）。上の近道は値の評価が
                //   何も起こさない形だけなので、順は見えない
                let (val, vt) = self.gen_expr(value);
                let (obj, ot) = self.gen_expr(object);
                let oh  = self.to_handle(&obj, ot);
                match trait_name {
                    // `int` / `float` の値はボックスに入れずに書く（4-2）
                    None => self.emit_field_assign(object, &oh, attr, &val, vt),
                    Some(_) => {
                        let vh = self.to_handle(&val, vt);
                        self.emit_attr_store(&oh, trait_name, attr, &vh);
                    }
                }
            }
            Stmt::AttrCompoundAssign { target, op, value, span: _ } => {
                let (object, trait_name, attr) = attr_target(target);
                // ポインタで持つローカルの数のフィールド（3-10 の ⅱ）: 右辺 → ポインタから読む → 演算 → ポインタへ書く（下と同じ順）
                if let (None, Some(al), Expr::Attr { node_id, .. }) = (trait_name, self.addr_local_of(object), target) {
                    let known = self.field_ty_resolved(object, attr, *node_id);
                    let known = self.addr_local_field_ty(&al, attr, known);
                    let readable = known
                        .is_some_and(|t| matches!(t, Ty::Int | Ty::Float) && self.direct_read_plan(&al.class, attr, t).is_some());
                    if readable && self.addr_local_writable(&al, attr) {
                        let (rv, rt) = self.gen_expr(value);
                        if let Some((old, old_t)) = self.emit_addr_local_read(object, attr, known) {
                            let (res, rest) = self.specialize_binop(op, &old, old_t, &rv, rt);
                            if !self.emit_addr_local_write(&al, attr, &res, rest) {
                                let h = self.addr_local_handle(&al);
                                self.emit_attr_assign_typed(&h, attr, &res, rest);
                            }
                            return;
                        }
                        unreachable!("`readable` checked that the field is read from the block");
                    }
                }
                // ポインタで持つローカルの子の数のフィールド `p.c.f op= v`（3-10 の ⅵ）: 右辺 → 読み → 演算 → 書き（下と同じ順）
                if let (None, Some((al, c, cc)), Expr::Attr { node_id, .. }) = (trait_name, self.addr_local_child(object), target) {
                    let known = self.field_ty_resolved(object, attr, *node_id);
                    let readable =
                        known.is_some_and(|t| matches!(t, Ty::Int | Ty::Float) && self.direct_read_plan(&cc, attr, t).is_some());
                    if readable && self.direct_write_field(&cc, attr) {
                        let (rv, rt) = self.gen_expr(value);
                        let (old, old_t) = self
                            .emit_addr_local_child_read(object, attr, known)
                            .expect("`readable` checked that the field is read from the block");
                        let (res, rest) = self.specialize_binop(op, &old, old_t, &rv, rt);
                        if !self.emit_addr_local_child_write(object, attr, &res, rest) {
                            let h = self.addr_local_handle(&al);
                            let (oh, _) = self.emit_attr_read(&h, &c, None);
                            self.emit_attr_assign_typed(&oh, attr, &res, rest);
                        }
                        return;
                    }
                }
                // ポインタで受け取る `mut` 仮引数の `p.f op= v` / `p.c.f op= v`（3-10 の ⅶ）: 右辺 → 読み → 演算 → 書き（下と同じ順）
                if let (None, Expr::Attr { node_id, .. }) = (trait_name, target) {
                    let known = self.field_ty_resolved(object, attr, *node_id);
                    let class = self.mut_addr_param_of(object).map(|c| (c, false)).or_else(|| {
                        let cc = self.addr_param_child_class(object)?;
                        self.mut_addr_param_of(attr_parent_expr(object)?).map(|_| (cc, true))
                    });
                    let ok = class.as_ref().is_some_and(|(c, _)| {
                        known.is_some_and(|t| matches!(t, Ty::Int | Ty::Float) && self.direct_read_plan(c, attr, t).is_some())
                            && self.direct_write_field(c, attr)
                    });
                    if let (true, Some((_, child))) = (ok, class) {
                        let (rv, rt) = self.gen_expr(value);
                        let read = match child {
                            false => self.emit_addr_param_read(object, attr, known),
                            true => self.emit_addr_param_child_read(object, attr, known),
                        };
                        let (old, old_t) = read.expect("`ok` checked that the field is read from the block");
                        let (res, rest) = self.specialize_binop(op, &old, old_t, &rv, rt);
                        let wrote = match child {
                            false => self.emit_addr_param_write(object, attr, &res, rest),
                            true => self.emit_addr_param_child_write(object, attr, &res, rest),
                        };
                        if !wrote {
                            let h = match child {
                                false => self.addr_param_handle(ident_name(object).unwrap_or_default()),
                                true => self.addr_param_child_handle(object),
                            }
                            .expect("a registered parameter");
                            self.emit_attr_assign_typed(&h, attr, &res, rest);
                        }
                        return;
                    }
                }
                // ポインタで呼ぶ変種の本体の `self.f op= v`（7-14）: 右辺 → 読み → 演算 → 書き（下と同じ順）
                if trait_name.is_none() && self.blk_self.is_some() && ident_name(object) == Some("self") {
                    let (rv, rt) = self.gen_expr(value);
                    let (old, old_t) = self.emit_blk_self_read(attr);
                    let (res, rest) = self.specialize_binop(op, &old, old_t, &rv, rt);
                    self.emit_blk_self_write(attr, &res, rest);
                    return;
                }
                if let (None, Some(c)) = (trait_name, self.blk_self_child(object)) {
                    let (rv, rt) = self.gen_expr(value);
                    let (old, old_t) = self.emit_blk_child_read(c, attr);
                    let (res, rest) = self.specialize_binop(op, &old, old_t, &rv, rt);
                    self.emit_blk_child_write(c, attr, &res, rest);
                    return;
                }
                // `str` のスロットの `+=` はスロットそのものへ書き足す（3-21 の ⅲ・`str_fields.rs`・下と同じ順）
                if trait_name.is_none() && *op == BinOp::Add && self.gen_str_field_assign(object, attr, value, true) {
                    return;
                }
                // 入れ子のレシーバの数のフィールド `a.b.x op= v`（3-24 の ⅴ）: `a.b` をハンドルにせず、親のブロックのスロットから子のポインタを読んで読み書きする
                if let (None, Expr::Attr { node_id, .. }) = (trait_name, target) {
                    if self.gen_nested_num_compound(object, attr, *node_id, op, value) {
                        return;
                    }
                }
                // ⚠⚠ ツリーウォーク・VM と同じ順で評価する: 右辺 → レシーバ（**1 回**）→ 読み → 二項演算 → 書き（known_bugs.md #71・
                //   利用者の決定 ②）。以前はレシーバを先に読んで右辺を後に評価しており、右辺が同じフィールドを書き換えると
                //   （`self.n += self.bump()`）その書き換えが消えた（§0.3 ⑪）。その後は名前でないレシーバを書きでもう 1 度評価していた（#71）。
                let (rv, rt) = self.gen_expr(value);
                let (obj, ot) = self.gen_expr(object);
                let oh = self.to_handle(&obj, ot);
                // 型の分かっている `int` / `float` のフィールドは、型付きで読み → ネイティブの演算 → 型付きで書く（4-2）
                let known = match (trait_name, target) {
                    (None, Expr::Attr { node_id, .. }) => self.field_ty_resolved(object, attr, *node_id),
                    _ => None,
                };
                // raw レイアウトでないクラスの数値のフィールドは、値のポインタを 1 回のコールバックで取って書く（7-16）
                if let (None, Some(kt @ (Ty::Int | Ty::Float))) = (trait_name, known) {
                    if self.fused_compound_ok(object, attr, op, kt, rt) {
                        self.emit_fused_num_compound(object, &oh, attr, op, kt, &rv, rt);
                        return;
                    }
                }
                let (old, old_t) = match (trait_name, known) {
                    (None, Some(t @ (Ty::Int | Ty::Float))) => self.emit_field_read(object, &oh, attr, Some(t)),
                    _ => (self.emit_attr_load(&oh, trait_name, attr), Ty::Handle),
                };
                let (res, rest) = self.specialize_binop(op, &old, old_t, &rv, rt);
                match trait_name {
                    None => self.emit_field_assign(object, &oh, attr, &res, rest),
                    Some(_) => {
                        let rh = self.to_handle(&res, rest);
                        self.emit_attr_store(&oh, trait_name, attr, &rh);
                    }
                }
            }
            Stmt::Return(Some(expr), _) => {
                self.escape_sites += 1;
                // `str` を呼ぶ側の領域へ書く本体（3-13 の ⅲ・`str_returns.rs`）
                if self.str_ret && !self.len_ret && !self.typed_mode {
                    self.gen_str_return(expr);
                    return;
                }
                // 数の `tuple` を呼ぶ側の領域へ書く本体（3-27 の ⅹ・`tup_returns.rs`）
                if let (Some(tys), false) = (self.tup_ret.clone(), self.len_ret || self.typed_mode) {
                    self.gen_tup_return(&tys, expr);
                    return;
                }
                // 戻り値を持っているポインタで返す本体（3-10 の ⅳ・`owned_returns.rs`）
                if let (Some(class), false) = (self.own_ret.clone(), self.len_ret || self.typed_mode) {
                    self.gen_owned_return(&class, expr);
                    return;
                }
                // `$len` の変種（len_variant.rs）は `len(expr)` を返す
                let (v, vt) = if self.len_ret { (self.gen_len_of(expr), Ty::Int) } else { self.gen_expr(expr) };
                if self.typed_mode {
                    // ループの中の `return`: 囲む `for` のイテレータを全部捨てる（11-1）
                    self.drop_iters_from(0);
                    // typed ABI: 生値を %_ret スロットへ格納して status 0 を返す。
                    self.emit_typed_return(&v, vt);
                    return;
                }
                // 値を決めてから、囲む `finally` を内側から走らせ、イテレータを捨てて戻る（2-23・11-1）。返す値はアリーナにあるので
                // 影響しない
                match self.current_fn_ret {
                    // Float-returning _impl: return raw double, no boxing.
                    Ty::Float => {
                        let f = self.to_f64(&v, vt);
                        self.emit_finallys(0, 0, 0);
                        if !self.terminated {
                            self.ec(&format!("ret double {f}"));
                            self.terminated = true;
                        }
                    }
                    // `int` を返す _impl は生の i64 を返す（4-1・ボックスに入れるのは `_tl` の境界）
                    Ty::Int => {
                        let n = self.to_i64(&v, vt);
                        self.emit_finallys(0, 0, 0);
                        self.ret_handle(&n);
                    }
                    _ => {
                        let h = self.to_handle(&v, vt);
                        self.ret_counts.0 += 1;
                        self.ret_counts.1 += usize::from(self.fresh_regs.contains(&h));
                        self.emit_finallys(0, 0, 0);
                        self.ret_handle(&h);
                    }
                }
            }
            Stmt::Return(None, _) => {
                self.escape_sites += 1;
                self.emit_finallys(0, 0, 0);
                if self.typed_mode {
                    if !self.terminated {
                        let t = llvm_ty(self.current_fn_ret);
                        let zero = if self.current_fn_ret == Ty::Float { "0.0" } else { "0" };
                        self.ec(&format!("store {t} {zero}, ptr %_ret"));
                        self.ec("ret i32 0");
                        self.terminated = true;
                    }
                } else if self.current_fn_ret == Ty::Float {
                    if !self.terminated { self.ec("ret double 0.0"); self.terminated = true; }
                } else {
                    self.ret_handle("0");
                }
            }
            Stmt::Pass => {}
            Stmt::Break(_) => {
                self.escape_sites += 1;
                if let Some((_, exit, _)) = self.loop_stack.last().cloned() {
                    let depth = self.loop_try_depth.last().copied().unwrap_or(0);
                    let owned = self.loop_owned_depth.last().copied().unwrap_or(0);
                    self.emit_finallys(depth, self.iter_scopes.len(), owned);
                    self.br(&exit);
                }
            }
            Stmt::Continue(_) => {
                self.escape_sites += 1;
                if let Some((header, _, _)) = self.loop_stack.last().cloned() {
                    let depth = self.loop_try_depth.last().copied().unwrap_or(0);
                    let owned = self.loop_owned_depth.last().copied().unwrap_or(0);
                    self.emit_finallys(depth, self.iter_scopes.len(), owned);
                    self.br(&header);
                }
            }
            // 式の文は値を使わない: いちばん外の呼び出しの低速パスは、結果を残さずに巻き戻せる（7-17・`discarded_func`）。
            // 呼び出しの `func` の式（AST のノード）で覚えるので、引数の中の呼び出しは当たらない
            Stmt::Expr(e, ..) => {
                self.discarded_func = match e {
                    Expr::Call { func, .. } => Some(&**func as *const Expr),
                    _ => None,
                };
                // 作りたての値を作る呼び出しはアリーナに積まずに作って放す（3-21 の ⅰ・`gen_discarded_expr`）
                self.gen_discarded_expr(e);
                self.discarded_func = None;
            }
            // `freeze x` は `let x = x` と同じ結果（ディープコピーを不変にして `x` を束縛し直す・language-differences の `freeze`）。
            // VM の `LoadLocal` + `StoreLocalCopyFreeze` と同じ `ar_bind_value`（`BindCopy::CopyFreeze`）を呼ぶので、
            // `__freeze__` も 1 回呼ばれ、呼んだ側の `mut` の値は凍らない（known_bugs.md #24）。
            // ⚠ 以前は何も出さず、`__freeze__` が呼ばれず、凍らせた後の `x` が呼んだ側の値と同じ実体のままだった。
            // `int` / `float` の生値は写しても同じなので何も出さない（`bind_decl` と同じ）。
            // 名前は必ずローカルの表にある（適格判定が `assign_target_ok` で確かめる・最上位の変数は上の腕）。
            Stmt::Freeze(name, _) => {
                let Some((ptr, st)) = self.locals.get(name).cloned() else {
                    unreachable!("stmt_eligible admits `freeze` only of a local ('{name}')");
                };
                if st == Ty::Handle {
                    let cur = self.fresh_reg();
                    self.ec(&format!("{cur} = load i64, ptr {ptr}"));
                    let mode = crate::interpreter::BindCopy::CopyFreeze as i32;
                    let frozen = self.call_cb(CB_BIND_VALUE, &[format!("i32 {mode}"), format!("i64 {cur}")]);
                    self.store_val(Ty::Handle, &frozen, &ptr);
                }
            }
            // `block:` 文は中の `block_return` の行き先（値は捨てる・VM の `compile_block_expr_inner` と同じ）。⚠ 以前は行き先に積まず、
            // `block_return` が何もしない（囲むブロック式があればその式を抜ける）文になっていた（full_compile_plan.md 2-2）
            Stmt::Block(body) if block_returns_from(body) => {
                let result_al = format!("%_blk_res{}", self.blk);
                self.blk += 1;
                self.alloca_block_result(&result_al, Ty::Handle);
                let exit = self.fresh_blk();
                self.block_stack.push(BlockCtx {
                    try_depth: self.try_stack.len(), result_al, result_ty: Ty::Handle, exit_label: exit.clone(), list_al: None,
                    iter_depth: self.iter_scopes.len(), owned_depth: self.owned_scopes.len(),
                });
                self.gen_stmts(body);
                self.block_stack.pop();
                self.br(&exit);
                self.start_block(&exit);
            }
            Stmt::Block(body) => self.gen_stmts(body),

            Stmt::BlockReturn(expr, _) => {
                self.escape_sites += 1;
                if let Some(ctx) = self.block_stack.last().cloned() {
                    let (v, vt) = self.gen_expr(expr);
                    self.store_block_result(&ctx.result_al, ctx.result_ty, &v, vt);
                    // 式の中の `for` から飛び出すなら、そのイテレータを捨てる（式の出口は捨てない・11-1）
                    self.emit_finallys(ctx.try_depth, ctx.iter_depth, ctx.owned_depth);
                    self.br(&ctx.exit_label);
                }
            }

            Stmt::LoopYield(expr, _) => {
                // 溜めるのは、いちばん内側の `for` / `while` の式（間の `if` の式・`block:` は素通しする・VM と同じ）。⚠ 以前はいちばん内側の式だけを
                // 見て、間に `if` の式があると黙って捨てていた（full_compile_plan.md 2-2）
                if let Some(la) = self.block_stack.iter().rev().find_map(|c| c.list_al.clone()) {
                    self.emit_accumulate(&la, expr);
                }
            }

            Stmt::Yield(expr, _) => {
                // Inside a GenDef body compiled as eager accumulator:
                // the outermost block_stack entry is the generator's list alloca.
                if let Some(ctx) = self.block_stack.first().cloned() {
                    if let Some(la) = ctx.list_al.clone() {
                        self.emit_accumulate(&la, expr);
                    }
                }
            }

            Stmt::Raise { exc: Some(exc_expr), span } => {
                if self.typed_mode {
                    // typed ABI: ErrSlot に静的文字列を書き込み status 1 を返す。
                    // 対応パターンは `raise Name("literal")` / `raise Name()` のみ。
                    self.emit_typed_raise(exc_expr);
                    return;
                }
                // 例外の値を作り、VM の `raise` と同じ入口で送出する（known_bugs.md #62）。⚠ 以前はクラスの名前と 1 つ目の引数だけを
                //   文字列で積み、利用者の例外のクラス・フィールド・2 つ目からの引数が消えていた（`except` で捕まえられなかった）
                let h = self.gen_exception(exc_expr);
                self.emit_raise_value(&h, span);
                // この関数は `raise` しうる（直接呼ぶ側が確かめる・#28）
                self.note_fail_site();
                // 例外はスレッドの状態に積んだので、戻り値の型どおりに戻る（`float` は `ret double`・known_bugs.md #27）。枠は送出の箇所が持つ
                self.emit_exception_exit();
            }
            Stmt::Raise { exc: None, .. } => {
                // 今処理している例外の再送出（VM の `Reraise` と同じ `vm_reraise`）
                self.emit_reraise();
            }
            Stmt::Try { body, handlers, finally_body, span: _ } => self.gen_try(body, handlers, finally_body.as_deref()),

            Stmt::If { branches, else_body, span: _ } => {
                let merge = self.fresh_blk();
                for (i, (cond, body)) in branches.iter().enumerate() {
                    let then_blk = self.fresh_blk();
                    let next_blk = if i + 1 < branches.len() || else_body.is_some() {
                        self.fresh_blk()
                    } else {
                        merge.clone()
                    };
                    let cc = self.gen_cond(cond);
                    self.br_cond(&cc, &then_blk, &next_blk);
                    self.start_block(&then_blk);
                    self.gen_stmts(body);
                    self.br(&merge);
                    if next_blk != merge {
                        self.start_block(&next_blk);
                    }
                }
                if let Some(else_stmts) = else_body {
                    self.gen_stmts(else_stmts);
                    self.br(&merge);
                }
                self.start_block(&merge);
            }

            Stmt::While { cond, body, span: _ } => {
                let cond_blk = self.fresh_blk();
                let body_blk = self.fresh_blk();
                let exit_blk = self.fresh_blk();
                let pre_pos = self.loop_pre_pos();
                self.br(&cond_blk);
                self.start_block(&cond_blk);
                let cond_pushes = self.push_sites;
                let cc = self.gen_cond(cond);
                // 条件が積まなければ、保存点を遅らせて取る（3-14 の ⅶ）
                let lazy = self.push_sites == cond_pushes;
                self.br_cond(&cc, &body_blk, &exit_blk);
                self.start_block(&body_blk);
                self.loop_lazy = lazy;
                self.gen_loop_body(body, &cond_blk, &exit_blk, pre_pos, &mut |_| {}, |_| {});
                self.start_block(&exit_blk);
            }

            Stmt::For { targets, iter, body, mut_targets: _, span: _ } => {
                let target   = &targets[0];
                let exit_blk = self.fresh_blk();
                let loop_blk = self.fresh_blk();

                // ── Flat list iteration path ──────────────────────────────────
                // Activated when the iterator is a `let fixed_list[ClassName]` param.
                let flat_info: Option<FlatListInfo> = ident_name(iter)
                    .filter(|_| targets.len() == 1)
                    .and_then(|n| self.flat_list_params.get(n).cloned());

                if let Some(ref fi) = flat_info {
                    // Get flat data ptr and length (2 callbacks, paid once).
                    let (iv, it) = self.gen_expr(iter);
                    let ih = self.to_handle(&iv, it);
                    let flat_ptr_i64 = self.call_cb(CB_FLAT_DATA_PTR, &[format!("i64 {ih}")]);
                    let flat_ptr_al  = format!("%_fptr{}", self.reg); self.reg += 1;
                    self.alloca_buf.push_str(&format!("  {flat_ptr_al} = alloca i64, align 8\n"));
                    self.ec(&format!("store i64 {flat_ptr_i64}, ptr {flat_ptr_al}"));
                    let flat_len_i64 = self.call_cb(CB_FLAT_LEN, &[format!("i64 {ih}")]);
                    let flat_len_al  = format!("%_flen{}", self.reg); self.reg += 1;
                    self.alloca_buf.push_str(&format!("  {flat_len_al} = alloca i64, align 8\n"));
                    self.ec(&format!("store i64 {flat_len_i64}, ptr {flat_len_al}"));

                    // Loop index alloca.
                    let idx_al = format!("%_fidx{}", self.reg); self.reg += 1;
                    self.alloca_buf.push_str(&format!("  {idx_al} = alloca i64, align 8\n"));
                    self.ec(&format!("store i64 0, ptr {idx_al}"));

                    // Allocate pre-read allocas for each leaf; register in preread_fields.
                    // Keys are "{target}.{leaf.path}" (e.g. "item.v", "item.start.x").
                    for leaf in &fi.leaves {
                        let al   = field_reg("prf", target, &leaf.path.replace('.', "_"));
                        let tstr = llvm_ty(leaf.ty);
                        self.alloca_buf.push_str(&format!("  {al} = alloca {tstr}, align 8\n"));
                        self.preread_fields.insert(format!("{target}.{}", leaf.path), (al, leaf.ty));
                    }

                    // Dummy alloca for target handle (non-field use returns TL_NONE/0).
                    let tgt_al = self.alloca_var(target, Ty::Handle);
                    self.ec(&format!("store i64 0, ptr {tgt_al}"));

                    let pre_pos = self.loop_pre_pos();
                    self.br(&loop_blk);
                    self.start_block(&loop_blk);
                    let idx_r   = self.fresh_reg();
                    let len_r   = self.fresh_reg();
                    let is_done = self.fresh_reg();
                    self.ec(&format!("{idx_r}   = load i64, ptr {idx_al}"));
                    self.ec(&format!("{len_r}   = load i64, ptr {flat_len_al}"));
                    self.ec(&format!("{is_done} = icmp sge i64 {idx_r}, {len_r}"));
                    let body_blk = self.fresh_blk();
                    self.br_cond(&is_done, &exit_blk, &body_blk);
                    self.start_block(&body_blk);

                    // Compute element base pointer: flat_ptr + idx * stride.
                    let fp_cur  = self.fresh_reg();
                    let fp_ptr  = self.fresh_reg();
                    let eb      = self.fresh_reg();
                    let ep      = self.fresh_reg();
                    let stride  = fi.stride as i64;
                    self.ec(&format!("{fp_cur} = load i64, ptr {flat_ptr_al}"));
                    self.ec(&format!("{fp_ptr} = inttoptr i64 {fp_cur} to ptr"));
                    self.ec(&format!("{eb}     = mul i64 {idx_r}, {stride}"));
                    self.ec(&format!("{ep}     = getelementptr i8, ptr {fp_ptr}, i64 {eb}"));

                    // Load each leaf field into its pre-read alloca using byte-level GEP.
                    for leaf in &fi.leaves {
                        let byte_off = leaf.byte_offset as i64;
                        let prf_al  = field_reg("prf", target, &leaf.path.replace('.', "_"));
                        let tstr    = llvm_ty(leaf.ty);
                        let fval    = self.fresh_reg();
                        if byte_off == 0 {
                            self.ec(&format!("{fval} = load {tstr}, ptr {ep}"));
                        } else {
                            let fptr = self.fresh_reg();
                            self.ec(&format!("{fptr} = getelementptr i8, ptr {ep}, i64 {byte_off}"));
                            self.ec(&format!("{fval} = load {tstr}, ptr {fptr}"));
                        }
                        self.ec(&format!("store {tstr} {fval}, ptr {prf_al}"));
                    }

                    // 添字は戻り口で進める（`continue` も戻り口へ行く）。⚠ 以前は `continue` が見出しへ直接飛び、
                    //   添字を進めずに同じ要素を繰り返していた（終わらないループ・9-1 で発見）。
                    let (idx_r2, idx_al2) = (idx_r.clone(), idx_al.clone());
                    self.loop_lazy = true; // 見出しは積まない（3-14 の ⅶ）
                    self.gen_loop_body(body, &loop_blk, &exit_blk, pre_pos, &mut |_| {}, move |s| {
                        let idx_next = s.fresh_reg();
                        s.ec(&format!("{idx_next} = add i64 {idx_r2}, 1"));
                        s.ec(&format!("store i64 {idx_next}, ptr {idx_al2}"));
                    });
                    self.start_block(&exit_blk);

                } else {
                self.gen_for_loop(targets, iter, body, &loop_blk, &exit_blk, None);
                } // end else (original path)
            }

            Stmt::Match { subject, arms, .. } => {
                let subj  = self.begin_match(subject, arms);
                let merge = self.fresh_blk();
                for (i, arm) in arms.iter().enumerate() {
                    let is_last  = i == arms.len() - 1;
                    let body_blk = self.fresh_blk();
                    let next_blk = if is_last { merge.clone() } else { self.fresh_blk() };
                    self.emit_match_arm(&subj, &arm.pattern, &body_blk, &next_blk);

                    self.start_block(&body_blk);
                    self.gen_stmts(&arm.body);
                    self.br(&merge);

                    if !is_last {
                        self.start_block(&next_blk);
                    }
                }
                self.start_block(&merge);
            }

            _ => {} // ineligible statements are filtered before we get here
        }
    }

    /// `for target in iter: body` の生成（文と式の `for` が共有）。`ctx` は式の `for` の結果の受け皿（`iter_depth` は
    /// ここで入れる）。ループの経路は 3 つ:
    /// 1. 組み込みの `range(..)` で引数が全部 `int`: カウンタのループ（5-2）
    /// 2. `list[int]` / `list[float]`: 要素の数を並べて読む（ハンドルもコールバックも無い・speed_plan.md 2-10）
    /// 3. ほか: 要素のハンドルの配列（`CB_ITER_BEGIN`）か 1 つずつ（`CB_ITER_NEXT_AT`・7-20）
    pub(super) fn gen_for_loop(
        &mut self,
        targets: &[String],
        iter: &Expr,
        body: &[Stmt],
        loop_blk: &str,
        exit_blk: &str,
        ctx: Option<BlockCtx>,
    ) {
        match targets {
            [target] => self.gen_single_for(target, iter, body, loop_blk, exit_blk, ctx, &mut |_| {}),
            _ => self.gen_unpacking_for(targets, iter, body, loop_blk, exit_blk, ctx),
        }
    }

    /// `for a, b in ..`（speed_plan.md 2-20）。組を作らずに済む形（`enumerate(リスト)`・`d.items()`）は、番号と要素・キーと値を直接受ける。
    /// ほかは要素を 1 つ取って分解する（`CB_UNPACK`）。できなければループを抜ける（エラーが積まれている）。
    fn gen_unpacking_for(
        &mut self,
        targets: &[String],
        iter: &Expr,
        body: &[Stmt],
        loop_blk: &str,
        exit_blk: &str,
        ctx: Option<BlockCtx>,
    ) {
        if let ([idx, elem], Some((inner, start))) = (targets, self.enumerate_call(iter)) {
            return self.gen_enumerate_for(idx, elem, inner, start, body, loop_blk, exit_blk, ctx);
        }
        if let ([k, v], Some((dict, kinds))) = (targets, self.items_call(iter)) {
            return self.gen_items_for([k, v], dict, kinds, body, loop_blk, exit_blk, ctx);
        }
        let kinds = self.unpack_kinds(self.iter_elem_type(iter).as_ref(), targets.len());
        let (iv, it) = self.gen_expr(iter);
        let ih = self.to_handle(&iv, it);
        let fl = self.emit_for_begin(&ih, None, None);
        let tuple_al = format!("%_ftup{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{tuple_al} = alloca i64, align 8"));
        let fuse = self.new_loop_fuse_slot();
        let pre_pos = self.loop_pre_pos();
        self.br(loop_blk);
        self.start_block(loop_blk);
        self.emit_for_next(&fl, &fuse, &tuple_al, exit_blk);
        self.emit_python_elem_check(iter, &tuple_al);
        self.push_for_ctx(&ctx);
        self.loop_fuse_slot = Some(fuse);
        let mut head = |s: &mut Self| {
            let h = s.fresh_reg();
            s.ec(&format!("{h} = load i64, ptr {tuple_al}"));
            let spec: Vec<(Option<&str>, u8)> = targets
                .iter()
                .zip(&kinds)
                .map(|(t, k)| match t.as_str() {
                    "_" => (None, b'_'),
                    // `for mut` の隠した変数は Python のオブジェクトも受ける
                    t => (Some(t), k.map_or(if super::for_mut::is_hidden(t) { b'h' } else { b'f' }, num_spec)),
                })
                .collect();
            s.emit_unpack(&h, b'F', &spec, Some(exit_blk));
        };
        self.gen_loop_body(body, loop_blk, exit_blk, pre_pos, &mut head, |_| {});
        self.pop_for_ctx(&ctx);
        self.start_block(exit_blk);
        self.drop_iter_scope(&fl.iter_al);
    }

    pub(super) fn push_for_ctx(&mut self, ctx: &Option<BlockCtx>) {
        if let Some(c) = ctx {
            let c = BlockCtx { iter_depth: self.iter_scopes.len(), owned_depth: self.owned_scopes.len(), ..c.clone() };
            self.block_stack.push(c);
        }
    }

    pub(super) fn pop_for_ctx(&mut self, ctx: &Option<BlockCtx>) {
        if ctx.is_some() {
            self.block_stack.pop();
        }
    }

    /// `enumerate(xs)` / `enumerate(xs, <数のリテラルか int のローカル>)` で、`xs` が（Python のオブジェクトを含みえない）リスト・文字列・辞書なら、
    /// `xs` と始めの数。VM の `enumerate` も、これらは呼んだ時点のコピーを回す。
    fn enumerate_call<'e>(&self, iter: &'e Expr) -> Option<(&'e Expr, Option<&'e Expr>)> {
        let Expr::Call { func, args, .. } = iter else { return None };
        if self.typed_mode || self.blk_mode || !self.plain_builtin(func, "enumerate") {
            return None;
        }
        let (inner, start) = match args.as_slice() {
            [crate::ast::CallArg::Positional(x)] => (x, None),
            [crate::ast::CallArg::Positional(x), crate::ast::CallArg::Positional(s)] => (x, Some(s)),
            _ => return None,
        };
        let start_ok = match start {
            None | Some(Expr::Int(_)) => true,
            Some(Expr::Ident { name, .. }) => self.locals.get(name).is_some_and(|(_, t)| *t == Ty::Int),
            Some(_) => false,
        };
        let inner_ok = match self.value_ty(inner)? {
            crate::type_check::InferredType::ListOf(t) => self.arrow_only(&t),
            crate::type_check::InferredType::Str => true,
            crate::type_check::InferredType::DictOf(k, _) => self.arrow_only(&k),
            _ => false,
        };
        (start_ok && inner_ok).then_some((inner, start))
    }

    /// `for target in iter: body` のループ変数をピン留めのスロットで持てるなら（3-1 の ⅱ の ⑤）、要素のクラス。条件:
    /// - 要素の静的な型がこのモジュールの、ブロックを読めるクラス（表を出せる）
    /// - 本体がループ変数を属性の読み書きとレシーバにしか使わず、レシーバにするコンパイル済みのメソッドが `self` を外へ出さない
    ///   （`pinned::uses_only_members`・`pinned_safe`）
    ///
    /// 実行時にリストでない・要素が表のとおりでないなどで入れなければ、入口のコールバックが今までの並びを返す。
    fn pinned_loop_class(&self, target: &str, iter: &Expr, body: &[Stmt]) -> Option<String> {
        if target == "_" || self.typed_mode || self.blk_mode {
            return None;
        }
        let crate::type_check::InferredType::NamedInstance(class) = self.iter_elem_type(iter)? else { return None };
        if !(self.annotations.is_arrow_class(&class) && self.block_readable_class(&class) && self.has_direct_table(&class)) {
            return None;
        }
        let ok_method = |m: &str| {
            let sym = super::method_symbol(&class, m);
            !self.module_fns.contains(&sym) || self.pinned_safe.contains(&sym)
        };
        super::pinned::uses_only_members(body, target, &ok_method).then_some(class)
    }

    /// 値が必ず Arrow の値（Python のオブジェクトでない）と言える型か。`Any`・共用体・型の分からないものは偽。
    fn arrow_only(&self, t: &crate::type_check::InferredType) -> bool {
        use crate::type_check::InferredType as T;
        match t {
            T::Int | T::Float | T::Bool | T::Str | T::Bytes => true,
            T::ListOf(_) | T::DictOf(..) | T::SetOf(_) | T::Tuple(_) => true,
            T::NamedInstance(n) => self.annotations.is_arrow_class(n),
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn gen_enumerate_for(
        &mut self,
        idx: &str,
        elem: &str,
        inner: &Expr,
        start: Option<&Expr>,
        body: &[Stmt],
        loop_blk: &str,
        exit_blk: &str,
        ctx: Option<BlockCtx>,
    ) {
        let ctr = format!("%_enum{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{ctr} = alloca i64, align 8"));
        let first = match start {
            Some(e) => self.gen_expr(e).0,
            None => "0".to_string(),
        };
        self.ec(&format!("store i64 {first}, ptr {ctr}"));
        let mut head = |s: &mut Self| {
            let (n, n1) = (s.fresh_reg(), s.fresh_reg());
            s.ec(&format!("{n} = load i64, ptr {ctr}"));
            s.ec(&format!("{n1} = add i64 {n}, 1"));
            s.ec(&format!("store i64 {n1}, ptr {ctr}"));
            if idx != "_" {
                let al = s.alloca_var(idx, Ty::Int);
                s.store_val(Ty::Int, &n, &al);
            }
        };
        self.gen_single_for(elem, inner, body, loop_blk, exit_blk, ctx, &mut head);
    }

    /// `d.items()` で、`d` の静的な型が（Python のオブジェクトを含みえない）辞書なら、`d` とキー・値の型区分。
    fn items_call<'e>(&self, iter: &'e Expr) -> Option<(&'e Expr, [Ty; 2])> {
        let Expr::Call { func, args, .. } = iter else { return None };
        let Expr::Attr { object, attr, .. } = func.as_ref() else { return None };
        if self.typed_mode || self.blk_mode || attr != "items" || !args.is_empty() {
            return None;
        }
        let Some(crate::type_check::InferredType::DictOf(k, v)) = self.value_ty(object) else { return None };
        if !self.arrow_only(&k) || !self.arrow_only(&v) {
            return None;
        }
        let ty = |t: &crate::type_check::InferredType| super::num::num_ty(t).unwrap_or(Ty::Handle);
        Some((object.as_ref(), [ty(&k), ty(&v)]))
    }

    #[allow(clippy::too_many_arguments)]
    fn gen_items_for(
        &mut self,
        targets: [&str; 2],
        dict: &Expr,
        kinds: [Ty; 2],
        body: &[Stmt],
        loop_blk: &str,
        exit_blk: &str,
        ctx: Option<BlockCtx>,
    ) {
        let (dv, dt) = self.gen_expr(dict);
        let dh = self.to_handle(&dv, dt);
        // 捨てる変数は数として受けない（積まずに済むのは数だけなので、そのまま）
        let fl = self.emit_items_begin(&dh, kinds);
        let cur = [0, 1].map(|_| {
            let al = format!("%_item{}", self.reg);
            self.reg += 1;
            self.ea(&format!("{al} = alloca i64, align 8"));
            al
        });
        let fuse = self.new_loop_fuse_slot();
        let pre_pos = self.loop_pre_pos();
        self.br(loop_blk);
        self.start_block(loop_blk);
        self.emit_run_next(&fl, &fuse, &[(&cur[0], Ty::Int), (&cur[1], Ty::Int)], exit_blk);
        self.push_for_ctx(&ctx);
        self.loop_fuse_slot = Some(fuse);
        let mut head = |s: &mut Self| {
            for ((target, al), ty) in targets.iter().zip(&cur).zip(kinds) {
                if *target == "_" {
                    continue;
                }
                let bits = s.fresh_reg();
                s.ec(&format!("{bits} = load i64, ptr {al}"));
                let v = if ty == Ty::Float { s.num_from_bits(&bits, ty).0 } else { bits };
                let var = s.alloca_var(target, ty);
                s.store_val(ty, &v, &var);
            }
        };
        self.loop_lazy = true; // 見出しは積まない（3-14 の ⅶ）
        self.gen_loop_body(body, loop_blk, exit_blk, pre_pos, &mut head, |_| {});
        self.pop_for_ctx(&ctx);
        self.start_block(exit_blk);
        self.drop_iter_scope(&fl.iter_al);
    }

    /// `for` の反復対象の要素の静的な型。
    fn iter_elem_type(&self, iter: &Expr) -> Option<crate::type_check::InferredType> {
        use crate::type_check::InferredType as T;
        let nid = annotatable_node_id(iter).filter(|n| *n != 0)?;
        if self.annotations.py_iter(nid).is_some() {
            return None;
        }
        match self.value_ty(iter)? {
            T::ListOf(t) | T::FixedListOf(t) | T::ListLikeOf(t) | T::SetOf(t) | T::FrozenSetOf(t) | T::IteratorOf(t) | T::DictOf(t, _) => Some(*t),
            T::Str => Some(T::Str),
            T::Bytes => Some(T::Int),
            _ => None,
        }
    }

    /// 型 `t`（`n` 要素の組）の各要素が数なら、その型区分（分解で数のまま受ける）。
    fn unpack_kinds(&self, t: Option<&crate::type_check::InferredType>, n: usize) -> Vec<Option<Ty>> {
        match t {
            Some(crate::type_check::InferredType::Tuple(ts)) if ts.len() == n && !self.typed_mode && !self.blk_mode => {
                ts.iter().map(super::num::num_ty).collect()
            }
            _ => vec![None; n],
        }
    }

    /// 組 `h` を分解して変数に束縛する（`CB_UNPACK`）。`spec` は変数ごとの（名前・指定の 1 字）。`on_error` があれば、できないとき
    /// そこへ飛ぶ。
    pub(super) fn emit_unpack(&mut self, h: &str, mode: u8, spec: &[(Option<&str>, u8)], on_error: Option<&str>) {
        let n = spec.len();
        let out = format!("%_unp{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{out} = alloca [{n} x i64], align 8"));
        let bytes: Vec<u8> = std::iter::once(mode).chain(spec.iter().map(|(_, k)| *k)).collect();
        let spec_ptr = self.str_const(&bytes);
        let names = spec.iter().map(|(n, _)| n.map_or("_", distinct_names::shown_name)).collect::<Vec<_>>().join("\x1f");
        let names_ptr = self.str_const(names.as_bytes());
        // 積むもの（ハンドルで受ける変数）があれば数える（戻り値は `i32`）
        if spec.iter().any(|(_, k)| matches!(k, b'l' | b'c' | b'm' | b'f' | b'h')) {
            self.note_push();
        }
        let ok = self.call_cb(CB_UNPACK, &[
            format!("i64 {h}"), spec_ptr, format!("i32 {n}"), names_ptr, format!("i32 {}", names.len()), format!("ptr {out}"),
        ]);
        if let Some(exit) = on_error {
            let cont = self.fresh_blk();
            let done = self.fresh_reg();
            self.ec(&format!("{done} = icmp ne i32 {ok}, 0"));
            self.br_cond(&done, &cont, exit);
            self.start_block(&cont);
        }
        for (i, (name, kind)) in spec.iter().enumerate() {
            let Some(name) = name else { continue };
            let ty = match kind {
                b'i' => Ty::Int,
                b'd' => Ty::Float,
                b'l' | b'c' | b'm' | b'f' | b'h' => Ty::Handle,
                b'_' | b'*' => continue,
                // ⚠ 知らない種類を黙って飛ばさない（変数が宣言されず、後の読みが別の名前を引く）
                k => panic!("unpack spec kind '{}' binds nothing", *k as char),
            };
            let (ep, bits) = (self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{ep} = getelementptr inbounds [{n} x i64], ptr {out}, i32 0, i32 {i}"));
            self.ec(&format!("{bits} = load i64, ptr {ep}, align 8"));
            let v = if ty == Ty::Float { self.num_from_bits(&bits, ty).0 } else { bits };
            let var = self.alloca_var(name, ty);
            self.store_val(ty, &v, &var);
        }
    }

    /// `let a, mut b = t`（speed_plan.md 2-20）。右辺が組のリテラルで、要素が全部数・文字列などなら、組を作らずに束縛する。
    fn gen_let_tuple(&mut self, targets: &[crate::ast::TupleTarget], value: &Expr) {
        use crate::ast::TupleTarget as T;
        // 要素ごとの変数で持つ数の `tuple`（3-27 の ⅵ）は変数を写す
        if self.gen_tuple_local_unpack(targets, value) {
            return;
        }
        // 数の `tuple` を領域へ書く関数の呼び出し（3-27 の ⅹ）は組を作らずに要素を読む
        if self.gen_tup_call_unpack(targets, value) {
            return;
        }
        // `let` の要素を共有するか写すか（VM と同じ `let_bind`・known_bugs.md #59 の ②）: 書き換えられない名前の組だけ共有する（`l`）、ほかは
        // 写して凍らせる（`c`）
        let local_mut = |e: &Expr| ident_name(e).and_then(|n| self.binding_mut.get(n).copied());
        let let_kind = match crate::vm::compiler::let_bind(value, local_mut) {
            crate::vm::compiler::LetBind::Share => b'l',
            _ => b'c',
        };
        let named: Vec<(Option<&str>, u8)> = targets
            .iter()
            .map(|t| match t {
                T::Let(n) | T::Bare(n) => (Some(n.as_str()).filter(|n| *n != "_"), let_kind),
                T::Mut(n) => (Some(n.as_str()).filter(|n| *n != "_"), b'm'),
                T::Wildcard => (None, b'*'),
            })
            .collect();
        let items: Option<Vec<&Expr>> = match value {
            Expr::Tuple(items) if items.len() == targets.len() && items.iter().all(|e| !e.is_spread()) => {
                Some(items.iter().map(|e| e.expr()).collect())
            }
            _ => None,
        };
        if let (Some(items), false) = (items, named.iter().any(|(_, k)| *k == b'*')) {
            let vals: Vec<(String, Ty)> = items
                .iter()
                .map(|e| {
                    let (v, vt) = self.gen_expr(e);
                    self.unbox_num(&v, vt)
                })
                .collect();
            if items.iter().zip(&vals).all(|(e, (_, vt))| *vt != Ty::Handle || self.sound_plain(e)) {
                for ((name, _), (v, vt)) in named.iter().zip(&vals) {
                    let Some(name) = name else { continue };
                    let st = store_ty(*vt);
                    let v = if st == Ty::Handle { self.to_handle(v, *vt) } else { v.clone() };
                    let al = self.alloca_var(name, st);
                    self.store_val(st, &v, &al);
                }
                return;
            }
            let h = self.make_seq(1, crate::ast::ListElemKind::Val, &vals);
            return self.emit_unpack(&h, b'L', &named, None);
        }
        let kinds = self.unpack_kinds(self.value_ty(value).as_ref(), targets.len());
        let spec: Vec<(Option<&str>, u8)> = named
            .into_iter()
            .zip(kinds)
            .map(|((n, k), num)| (n, if k == b'*' { k } else { num.map_or(k, num_spec) }))
            .collect();
        let (v, vt) = self.gen_expr(value);
        let h = self.to_handle(&v, vt);
        self.emit_unpack(&h, b'L', &spec, None);
    }

    /// 変数が 1 つの `for`。`head` は、要素を変数に入れた後・本体の前に出すコード（ループの反復ごとの積みとして数える）。
    #[allow(clippy::too_many_arguments)]
    fn gen_single_for(
        &mut self,
        target: &str,
        iter: &Expr,
        body: &[Stmt],
        loop_blk: &str,
        exit_blk: &str,
        ctx: Option<BlockCtx>,
        head: &mut dyn FnMut(&mut Self),
    ) {
        // 0. 文字列を回る（3-13 の ⅳ・`str_views.rs`）: 文字列を作らずに中身のバイトを読んで進む
        if self.str_view_loop_ok(target, iter, body) {
            self.push_for_ctx(&ctx);
            self.emit_str_view_loop(target, iter, body, loop_blk, exit_blk, head);
            self.pop_for_ctx(&ctx);
            return;
        }
        // 入口で並びを作った `let list[str]` の仮引数（3-24 の ⅹⅶ・`text_runs.rs`）: 反復対象を読まずに、その並びを回る
        if let Some(fl) = ident_name(iter).and_then(|n| self.hoisted_texts.get(n)).cloned() {
            if self.str_elem_loop_ok(target, iter, body) {
                self.emit_str_elem_loop(target, "0", None, body, loop_blk, exit_blk, &ctx, head, Some(&fl));
                return;
            }
        }
        // 1. カウンタのループ（イテレータもループ変数のボックス化も作らない）。
        // 載らなければ、評価済みの引数で range を作って従来の経路へ（引数は 1 回だけ評価する）。
        // 数の配列の `x.f`（スロットを持つクラスの `list` のスロット）は、スロットのポインタを入口へ渡す（object_memory_plan.md 3-1 の ⅴ の ①）
        let mut slot_addr: Option<String> = None;
        let ih = match range_call_args(iter).filter(|_| self.plain_builtin(range_callee(iter), "range")) {
            Some(rargs) => {
                let evaled: Vec<(String, Ty)> = rargs
                    .iter()
                    .map(|a| {
                        let (v, vt) = self.gen_expr(a);
                        self.unbox_num(&v, vt)
                    })
                    .collect();
                if let Some(step) = range_counter_step(&evaled, rargs) {
                    self.push_for_ctx(&ctx);
                    self.emit_range_loop(target, &evaled, step, body, loop_blk, exit_blk, head);
                    self.pop_for_ctx(&ctx);
                    return;
                }
                let handles: Vec<String> = evaled.iter().map(|(v, vt)| self.to_handle(v, *vt)).collect();
                self.emit_builtin_call("range", &handles)
            }
            // ポインタで持つ数の `list`（3-11 の ⅰ）は領域をスロットのポインタとして渡す
            None if self.addr_list_of(iter).is_some() => {
                let (a, h) = self.addr_list_iter(iter).expect("an address-held list");
                slot_addr = Some(a);
                h
            }
            None => match self.gen_ref_slot_read(iter, crate::interpreter::value::SlotKind::List) {
                Some((a, h)) => {
                    slot_addr = Some(a);
                    h
                }
                None => {
                    let (iv, it) = self.gen_expr(iter);
                    self.to_handle(&iv, it)
                }
            },
        };
        // 2. 数の配列
        if let Some(t) = self.num_list_iter(iter) {
            let fl = match &slot_addr {
                // 本体が何も動かさなければ、リストを写さずに回る（3-3 の ⅱ・`coll_inline.rs`）
                Some(a) if self.inert_num_body(body, target) => self.emit_num_for_view_at(a, &ih, t),
                Some(a) => self.emit_num_for_begin_at(a, &ih, t),
                None => self.emit_num_for_begin(&ih, t),
            };
            let tgt_al = self.alloca_var(target, t);
            let fuse = self.new_loop_fuse_slot();
            let pre_pos = self.loop_pre_pos();
            self.br(loop_blk);
            self.start_block(loop_blk);
            self.emit_num_for_next(&fl, &fuse, &tgt_al, t, exit_blk);
            self.push_for_ctx(&ctx);
            self.loop_fuse_slot = Some(fuse);
            self.loop_lazy = true; // 見出しは積まない（3-14 の ⅶ）
            self.gen_loop_body(body, loop_blk, exit_blk, pre_pos, head, |_| {});
            self.pop_for_ctx(&ctx);
            self.start_block(exit_blk);
            self.drop_iter_scope(&fl.iter_al);
            return;
        }
        // 2'. `str` の配列（3-21 の ⅳ・`str_views.rs`）: ループ変数を借りた `str` の領域にして、要素をアリーナへ積まない
        if self.str_elem_loop_ok(target, iter, body) {
            self.emit_str_elem_loop(target, &ih, slot_addr.as_deref(), body, loop_blk, exit_blk, &ctx, head, None);
            return;
        }
        // 2''. `list[Any]` / 共用体の要素の配列（3-27 の ⅳ・`tagged_views.rs`）: ループ変数をタグ付きの 16 バイトの借りた領域にして、要素をアリーナへ積まない
        if self.tagged_elem_loop_ok(target, iter, body) {
            self.emit_tagged_elem_loop(target, &ih, slot_addr.as_deref(), body, loop_blk, exit_blk, &ctx, head);
            return;
        }
        // 3. 要素の配列（`CB_ITER_BEGIN`）か 1 つずつ（`CB_ITER_NEXT_AT`）の経路（7-20）
        let elem = self.sound_iter_num(iter);
        // ループ変数をピン留めのスロットで持てるなら、要素を積まない入口（3-1 の ⅱ の ⑤）
        let pinned = self.pinned_loop_class(target, iter, body);
        let fl = self.emit_for_begin(&ih, pinned.as_deref(), slot_addr.as_deref());
        // 名前の場所は `alloca_var` が決める（同じ名前の 2 つ目の `for`・1-10）
        let tgt_al = self.alloca_var(target, Ty::Handle);
        if let Some(t) = elem {
            self.sound_locals.insert(target.to_string(), t);
        }
        let fuse = self.new_loop_fuse_slot();
        let pre_pos = self.loop_pre_pos();
        self.br(loop_blk);
        self.start_block(loop_blk);
        self.emit_for_next(&fl, &fuse, &tgt_al, exit_blk);
        self.emit_python_elem_check(iter, &tgt_al);
        self.push_for_ctx(&ctx);
        self.loop_fuse_slot = Some(fuse);
        // `mut` でないループ変数は Python のオブジェクトを受けない（D-11・VM の `implicit_for_targets`。known_bugs.md #60）。要素が Arrow の値と
        // 分かる型なら確かめない。`for mut` の隠した変数は受ける
        let check = target != "_" && !super::for_mut::is_hidden(target) && !self.iter_elem_type(iter).is_some_and(|t| self.arrow_only(&t));
        let mut head = |s: &mut Self| {
            if check {
                let h = s.fresh_reg();
                s.ec(&format!("{h} = load i64, ptr {tgt_al}"));
                s.emit_unpack(&h, b'S', &[(Some(target), b'_')], Some(exit_blk));
            }
            head(s);
        };
        self.gen_loop_body(body, loop_blk, exit_blk, pre_pos, &mut head, |_| {});
        self.pop_for_ctx(&ctx);
        self.start_block(exit_blk);
        self.drop_iter_scope(&fl.iter_al);
        // ループの後の名前は、この `for` の変数ではない
        self.sound_locals.remove(target);
    }

    /// `for target in range(start, stop[, step])` のカウンタのループ（5-2）。`step` はコンパイル時に分かる 0 でない値。
    /// 刻みは本体の前に進めるので、`continue`（見出しへ飛ぶ）でも次の値になる。ループ変数は `int` の場所。
    pub(super) fn emit_range_loop(
        &mut self,
        target: &str,
        evaled: &[(String, Ty)],
        step: i64,
        body: &[Stmt],
        header: &str,
        exit: &str,
        head: &mut dyn FnMut(&mut Self),
    ) {
        let (start, stop) = match evaled {
            [stop] => ("0".to_string(), stop.0.clone()),
            [start, stop, ..] => (start.0.clone(), stop.0.clone()),
            [] => unreachable!("range_call_args gives 1 to 3 arguments"),
        };
        let cnt = format!("%_rng{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{cnt} = alloca i64, align 8"));
        self.ec(&format!("store i64 {start}, ptr {cnt}"));
        let tgt = self.alloca_var(target, Ty::Int);
        let pre_pos = self.loop_pre_pos();
        self.br(header);
        self.start_block(header);
        let c = self.fresh_reg();
        self.ec(&format!("{c} = load i64, ptr {cnt}"));
        let cond = self.fresh_reg();
        let pred = if step > 0 { "slt" } else { "sgt" };
        self.ec(&format!("{cond} = icmp {pred} i64 {c}, {stop}"));
        let body_blk = self.fresh_blk();
        self.br_cond(&cond, &body_blk, exit);
        self.start_block(&body_blk);
        self.ec(&format!("store i64 {c}, ptr {tgt}"));
        let next = self.fresh_reg();
        // 刻みが ±1 なら `c < stop` からあふれない。ほかは i64 の端で止める（端は `stop` を越えているので次の見出しで抜ける）。⚠ 以前は一回りして
        // 回り続けた（full_compile_plan.md 2-2）
        match step {
            1 | -1 => self.ec(&format!("{next} = add i64 {c}, {step}")),
            _ => self.ec(&format!("{next} = call i64 @llvm.sadd.sat.i64(i64 {c}, i64 {step})")),
        }
        self.ec(&format!("store i64 {next}, ptr {cnt}"));
        self.loop_lazy = true; // 見出しは積まない（3-14 の ⅶ）
        self.gen_loop_body(body, header, exit, pre_pos, head, |_| {});
        self.start_block(exit);
    }

    /// `x.f op= v`（型 `kt` の数値のフィールド・右辺は評価済みで型 `rt`）を、値のポインタを返すコールバック
    /// （`CB_NUM_FIELD_PTR`）の 1 回で行えるか（copy_alloc_speed_plan.md 7-16）。
    /// - レシーバが名前（`self`・ローカル）: 以前は VM が名前でないレシーバを書く前にもう 1 度評価していたので、評価の回数がそろう名前に
    ///   限った（known_bugs.md #71 でレシーバは 1 回にそろったので、名前でないレシーバへ広げる余地がある）
    /// - レシーバのクラスが raw レイアウトのクラスでない: raw レイアウトならポインタから直接読み書きする経路（8-3・8-4）の方が速い
    /// - 演算の結果の型がフィールドの型と同じ形で、演算が何も呼ばない: `int` は `+` `-` `*`（`int` の右辺）、`float` は
    ///   `+` `-` `*` `/`（`int` / `float` の右辺）。`int` のフィールドへ `float` を足すと型のエラーになるので従来の経路
    pub(super) fn fused_compound_ok(&self, object: &Expr, attr: &str, op: &crate::ast::BinOp, kt: Ty, rt: Ty) -> bool {
        use crate::ast::BinOp;
        if self.typed_mode || self.blk_mode || self.terminated || ident_name(object).is_none() {
            return false;
        }
        if self.receiver_class(object).is_some_and(|r| self.direct_read_plan(&r.class, attr, kt).is_some()) {
            return false;
        }
        match kt {
            Ty::Int => rt == Ty::Int && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul),
            Ty::Float => matches!(rt, Ty::Int | Ty::Float) && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div),
            _ => false,
        }
    }

    /// [`Self::fused_compound_ok`] の形のコード: ポインタを取り（`CB_NUM_FIELD_PTR`）、空でなければ読んで演算して書く
    /// （その間に何も呼ばない）。空なら従来の経路（同じ IC のセルで型付きで読む → 演算 → `emit_field_assign`）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn emit_fused_num_compound(
        &mut self,
        object: &Expr,
        oh: &str,
        attr: &str,
        op: &crate::ast::BinOp,
        kt: Ty,
        rv: &str,
        rt: Ty,
    ) {
        let cell = self.ic_cell();
        let name = self.str_const(attr.as_bytes());
        let len = attr.len();
        let kind = i32::from(kt == Ty::Float);
        // レシーバがローカル変数の今の値なら、ポインタを覚えて使い回す（speed_plan.md 2-5）
        let class = self.receiver_class(object).map(|r| r.class);
        let p = match class.and_then(|c| self.slot_field_ptr(&c, oh, attr, kt, true, &cell)) {
            Some(p) => p,
            None => self.call_cb(CB_NUM_FIELD_PTR, &[
                format!("i64 {oh}"), name.clone(), format!("i32 {len}"), cell.clone(), format!("i32 {kind}"),
            ]),
        };
        let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let empty = self.fresh_reg();
        self.ec(&format!("{empty} = icmp eq ptr {p}, null"));
        self.br_cond(&empty, &b_slow, &b_fast);

        self.start_block(&b_fast);
        let t = llvm_ty(kt);
        let old = self.fresh_reg();
        self.ec(&format!("{old} = load {t}, ptr {p}, align 8"));
        let (res, rest) = self.specialize_binop(op, &old, kt, rv, rt);
        debug_assert_eq!(rest, kt, "fused_compound_ok only lets through operations that keep the field's type");
        self.ec(&format!("store {t} {res}, ptr {p}, align 8"));
        self.br(&b_done);

        // 外れ: 読み出しは同じ IC のセルで（外れの経路がセルを埋め、次からポインタが取れる）
        self.start_block(&b_slow);
        let cb = if kt == Ty::Float { CB_GET_FLOAT_FIELD_IC } else { CB_GET_INT_FIELD_IC };
        let old2 = self.call_cb(cb, &[format!("i64 {oh}"), name, format!("i32 {len}"), cell]);
        let (res2, rest2) = self.specialize_binop(op, &old2, kt, rv, rt);
        self.emit_attr_assign_typed(oh, attr, &res2, rest2);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    /// スライスの境界 3 つ（`CB_SUBSCRIPT_SLICE` の種類と値の 4 引数）。整数はボックスに入れない。
    pub(super) fn gen_slice_parts(&mut self, parts: [&Option<Box<Expr>>; 3]) -> Vec<String> {
        let mut kinds = 0;
        let words = [0, 1, 2].map(|i| match parts[i] {
            None => "i64 0".to_string(),
            Some(e) => {
                let (v, vt) = self.gen_expr(e);
                let (v, vt) = self.unbox_num(&v, vt);
                let (kind, v) = match vt {
                    Ty::Int => (1, v),
                    _ => (2, self.to_handle(&v, vt)),
                };
                kinds |= kind << (2 * i);
                format!("i64 {v}")
            }
        });
        [vec![format!("i32 {kinds}")], words.to_vec()].concat()
    }

    /// 添字の容器のハンドルとキー（`CB_SET_ITEM` の 3 引数）。容器 → キーの順に評価する。
    fn gen_item_operands(&mut self, object: &Expr, index: &Expr) -> (String, [String; 3]) {
        let (obj, ot) = self.gen_expr(object);
        let idx = (!matches!(index, Expr::Str(_))).then(|| self.gen_expr(index));
        let oh = self.to_handle(&obj, ot);
        let key = match self.raw_key(index, idx.as_ref().map(|(v, t)| (v.as_str(), *t))) {
            Some(key) => key,
            None => {
                let (v, t) = idx.expect("a literal key is a raw key");
                let h = self.to_handle(&v, t);
                ["i32 1".to_string(), format!("i64 {h}"), "i64 0".to_string()]
            }
        };
        (oh, key)
    }

    /// `obj[key] = v`（容器・キー・値は評価済み）。数はボックスに入れず、作りたての値はスロットから取り出す。
    fn emit_set_item(&mut self, oh: &str, key: &[String; 3], v: &str, vt: Ty) {
        let (kind, word) = match vt {
            Ty::Int => (1, v.to_string()),
            Ty::Float => {
                let bits = self.fresh_reg();
                self.ec(&format!("{bits} = bitcast double {v} to i64"));
                (2, bits)
            }
            Ty::Bool | Ty::Handle => {
                let h = self.to_handle(v, vt);
                (if self.fresh_regs.contains(&h) { 3 } else { 0 }, h)
            }
        };
        let [k, a, b] = key.clone();
        self.emit_recv_fresh(oh);
        self.call_cb(CB_SET_ITEM, &[format!("i64 {oh}"), k, a, b, format!("i32 {kind}"), format!("i64 {word}")]);
    }

    /// `obj[key] op= v`。VM と同じ順: 右辺 → 容器・キー（**1 回**）→ 読み → 演算 → 書き（known_bugs.md #71・利用者の決定 ②）。容器と
    /// キーの評価が何も起こさないなら、読みと書きで評価し直しても同じなので、型の分かる読み（`gen_expr`）とポインタの経路を使う。要素が数なら
    /// 要素のポインタ（`CB_ELEM_NUM_PTR`）で読んで演算して書く。
    fn gen_item_compound(&mut self, target: &Expr, object: &Expr, index: &Expr, op: &BinOp, value: &Expr) {
        // 文字列の連結: 右辺の評価が何も起こさないなら、連なり全体を 1 回で（2-2）
        let text = crate::type_check::InferredType::Str;
        // 容器とキーの評価が何も起こさない（読みと書きで評価し直しても見えない）
        let pure = self.pure_container(object) && self.effect_free_value(index);
        if *op == BinOp::Add
            && pure
            && !self.typed_mode
            && !self.blk_mode
            && self.effect_free_value(value)
            && self.value_ty(value).as_ref() == Some(&text)
            && self.value_ty(target) == Some(text)
        {
            let (old, ot) = self.gen_expr(target);
            let old = self.to_handle(&old, ot);
            let res = self.gen_concat(Some(&old), value);
            let (oh, key) = self.gen_item_operands(object, index);
            self.emit_set_item(&oh, &key, &res, Ty::Handle);
            return;
        }
        let (rv, rt) = self.gen_expr(value);
        // 数の `list` のスロット（3-11 の ⅳ）
        if self.gen_slot_list_compound(object, index, op, &rv, rt) {
            return;
        }
        if let Some(kt) = self.fused_item_kind(target, object, index, op, rt) {
            self.emit_fused_item(object, index, op, kt, &rv, rt);
            return;
        }
        if pure {
            let (old, ot) = self.gen_expr(target);
            let (res, rest) = self.specialize_binop(op, &old, ot, &rv, rt);
            let (oh, key) = self.gen_item_operands(object, index);
            self.emit_set_item(&oh, &key, &res, rest);
            return;
        }
        // 容器・キーを 1 回だけ評価し、同じキーで読んで書く（`CB_SUBSCRIPT_KEY` の種類 1 はハンドルのキー・`ar_subscript` と同じ）
        let (oh, key) = self.gen_item_operands(object, index);
        let [k, a, b] = key.clone();
        let old = self.call_cb(CB_SUBSCRIPT_KEY, &[format!("i64 {oh}"), k, a, b]);
        let (res, rest) = self.specialize_binop(op, &old, Ty::Handle, &rv, rt);
        self.emit_set_item(&oh, &key, &res, rest);
    }

    /// 要素のポインタで読み書きできる複合代入なら、要素の型区分。演算の結果が要素と同じ種類で、演算が（0 で割るエラーのほかに）何も
    /// 呼ばないもの。
    fn fused_item_kind(&self, target: &Expr, object: &Expr, index: &Expr, op: &BinOp, rt: Ty) -> Option<Ty> {
        if self.typed_mode || self.blk_mode || self.terminated || !self.pure_container(object) || !self.effect_free_value(index) {
            return None;
        }
        let kt = self.sound_num(target)?;
        let ok = match kt {
            Ty::Int => rt == Ty::Int && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::FloorDiv | BinOp::Mod),
            Ty::Float => matches!(rt, Ty::Int | Ty::Float) && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div),
            _ => false,
        };
        ok.then_some(kt)
    }

    /// 読んでも何も起こさない容器の式: 名前と、このモジュールのクラスのフィールドのレイアウト（`self.cells`・`a.b.xs`）。
    fn pure_container(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident { .. } => true,
            Expr::Attr { object, attr, .. } => {
                let class = match self.static_type(object) {
                    Some(crate::type_check::InferredType::NamedInstance(n)) => Some(n.as_str()),
                    _ if ident_name(object) == Some("self") => self.current_class.as_deref(),
                    _ => None,
                };
                self.pure_container(object)
                    && class.and_then(|c| self.all_class_fields.get(c)).is_some_and(|fs| fs.iter().any(|(n, _)| n == attr))
            }
            _ => false,
        }
    }

    /// [`Self::fused_item_kind`] の形のコード。ポインタが空（範囲外・無いキー・種類の違う値・`__setitem__`）なら、読み・演算・書きを
    /// 今までのコールバックで行う。
    fn emit_fused_item(&mut self, object: &Expr, index: &Expr, op: &BinOp, kt: Ty, rv: &str, rt: Ty) {
        let (oh, key) = self.gen_item_operands(object, index);
        self.with_elem_ptr(&oh, &key, kt, |s, p| match p {
            Some(p) => {
                let t = llvm_ty(kt);
                let old = s.fresh_reg();
                s.ec(&format!("{old} = load {t}, ptr {p}, align 8"));
                let (res, rest) = s.specialize_binop(op, &old, kt, rv, rt);
                debug_assert_eq!(rest, kt, "fused_item_kind only lets through operations that keep the element's type");
                s.ec(&format!("store {t} {res}, ptr {p}, align 8"));
            }
            None => {
                let kind = i32::from(kt == Ty::Float);
                let bits = match index {
                    Expr::Str(t) => {
                        let ptr = s.str_const(t.as_bytes());
                        s.call_cb(CB_SUBSCRIPT_LIT_NUM, &[format!("i64 {oh}"), ptr, format!("i32 {}", t.len()), format!("i32 {kind}")])
                    }
                    _ => {
                        let [k, a, _] = key.clone();
                        s.call_cb(CB_SUBSCRIPT_NUM, &[format!("i64 {oh}"), a, k, format!("i32 {kind}")])
                    }
                };
                let old = s.num_from_bits(&bits, kt).0;
                let (res, rest) = s.specialize_binop(op, &old, kt, rv, rt);
                s.emit_set_item(&oh, &key, &res, rest);
            }
        });
    }

    /// 数の要素のポインタを取り（`CB_ELEM_NUM_PTR`）、あれば `gen(Some(ポインタ))`、空なら `gen(None)` の経路へ分ける。
    fn with_elem_ptr(&mut self, oh: &str, key: &[String; 3], kt: Ty, mut gen: impl FnMut(&mut Self, Option<&str>)) {
        let [k, a, b] = key.clone();
        let p = self.call_cb(CB_ELEM_NUM_PTR, &[format!("i64 {oh}"), k, a, b, format!("i32 {}", i32::from(kt == Ty::Float))]);
        let (b_fast, b_slow, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let empty = self.fresh_reg();
        self.ec(&format!("{empty} = icmp eq ptr {p}, null"));
        self.br_cond(&empty, &b_slow, &b_fast);
        self.start_block(&b_fast);
        gen(self, Some(&p));
        self.br(&b_done);
        self.start_block(&b_slow);
        gen(self, None);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    /// `loop_yield` / `yield`（溜めてから回す `gen`）: 溜め先のリスト（領域 `la`・式やループより前に作ったもの）へ値を足す。数はボックスに入れずに
    /// 足し（`CB_LIST_PUSH_NUM`）、ほかは今までどおり共有して足す（`CB_LIST_APPEND`）。どちらも何も積まないので、ループの反復ごとの巻き戻しを
    /// 要らなくする（speed_plan.md 2-17）。⚠ 以前は足すコールバックの戻り値（同じリストのハンドル）を領域へ書き直し、積んだ値として数えて
    /// いたので、溜めるループが毎回アリーナを巻き戻していた。
    fn emit_accumulate(&mut self, la: &str, expr: &Expr) {
        let list_cur = self.fresh_reg();
        self.ec(&format!("{list_cur} = load i64, ptr {la}"));
        let (v, vt) = self.gen_expr(expr);
        match vt {
            Ty::Int => {
                self.call_cb(CB_LIST_PUSH_NUM, &[format!("i64 {list_cur}"), format!("i64 {v}"), "i32 0".to_string()]);
            }
            Ty::Float => {
                let bits = self.fresh_reg();
                self.ec(&format!("{bits} = bitcast double {v} to i64"));
                self.call_cb(CB_LIST_PUSH_NUM, &[format!("i64 {list_cur}"), format!("i64 {bits}"), "i32 1".to_string()]);
            }
            _ => {
                let h = self.to_handle(&v, vt);
                // 戻り値は同じリストのハンドル（使わない）
                self.call_cb(CB_LIST_APPEND, &[format!("i64 {list_cur}"), format!("i64 {h}")]);
            }
        }
    }

    /// 今処理している例外を送出し直す（VM の `Reraise`・`CB_RERAISE`・3-20 の ⅸ）。
    /// ⚠ 以前は `raise_value` の行 0（`vm_reraise` でインタープリターの `current_exception` に置いていた）。
    fn emit_reraise(&mut self) {
        if self.terminated {
            return;
        }
        self.call_cb(CB_RERAISE, &[]);
        self.note_fail_site();
        // 伝わってきた枠を持つ例外なので、枠は足さない
        self.emit_exception_exit();
    }

    /// `try` / `except` / `finally`（speed_plan.md 2-23）。本体の中では、エラーを積みうるコールバック・直接の呼び出しの直後に確かめて
    /// 飛ぶ（[`GenCtx::check_cb_error`]・`check_exc_after_call`）ので、エラーの後の文は走らない。投げない経路に足すのはその確かめだけ。
    /// - 例外にできないエラー（`vm_begin_handling` が `None`）は、VM と同じく `finally` も走らせずに関数から戻る
    /// - `finally` の本体は、正常の経路・例外の経路と、`return` / `break` / `continue` / `block_return` で抜ける経路のそれぞれに出す（VM と同じ）
    fn gen_try(&mut self, body: &[Stmt], handlers: &[crate::ast::ExceptHandler], finally: Option<&[Stmt]>) {
        if self.typed_mode || self.blk_mode {
            self.typed_failed |= self.typed_mode;
            self.blk_failed |= self.blk_mode;
            return;
        }
        let Some(fin) = finally else { return self.gen_try_except(body, handlers) };
        let (land, done) = (self.fresh_blk(), self.fresh_blk());
        self.push_try(TryKind::Body { handler: land.clone(), finally: Some(std::rc::Rc::new(fin.to_vec())) });
        match handlers.is_empty() {
            true => self.gen_stmts(body),
            false => self.gen_try_except(body, handlers),
        }
        self.try_stack.pop();
        if !self.terminated {
            self.gen_stmts(fin);
            self.br(&done);
        }
        self.start_block(&land);
        let mut region = self.begin_handler_region();
        self.emit_catch(&mut region);
        self.push_try(TryKind::Handling);
        self.gen_stmts(fin);
        self.rewind_handler(&mut region);
        self.emit_rewound_reraise(&mut region);
        self.try_stack.pop();
        self.end_handler_region(region);
        self.start_block(&done);
    }

    /// 巻き戻した後の送出し直し（経路から抜けるが、巻き戻してあるので `escape_sites` に数えない）。
    fn emit_rewound_reraise(&mut self, region: &mut super::context::HandlerRegion) {
        let escapes = self.escape_sites;
        self.emit_reraise();
        region.escapes += self.escape_sites - escapes;
    }

    fn gen_try_except(&mut self, body: &[Stmt], handlers: &[crate::ast::ExceptHandler]) {
        let (land, done) = (self.fresh_blk(), self.fresh_blk());
        self.push_try(TryKind::Body { handler: land.clone(), finally: None });
        self.gen_stmts(body);
        self.try_stack.pop();
        self.br(&done);

        self.start_block(&land);
        let mut region = self.begin_handler_region();
        let exc = self.emit_catch(&mut region);
        self.push_try(TryKind::Handling);
        for h in handlers {
            let next = self.fresh_blk();
            // `as mut` と書かなければ、Python で定義した例外は受けられない（D-11）
            let alias = h.name.as_deref().filter(|_| !h.name_mut).unwrap_or("");
            let ty = h.exc_type.as_deref().unwrap_or("");
            if !ty.is_empty() || !alias.is_empty() {
                let b_hit = self.fresh_blk();
                // `E` をコンパイル時に型記述子に決められれば、まず今処理している例外の型記述子で照らす（3-20 の ⅴ / ⅸ・D-23）。決めない（2）
                // ときだけ名前で照らす
                if let Some(entry) = (!ty.is_empty()).then(|| self.except_entry(ty)).flatten() {
                    let r = self.call_cb(CB_HANDLED_IS, &[format!("i64 {entry}")]);
                    let (decided, b_dec, b_slow) = (self.fresh_reg(), self.fresh_blk(), self.fresh_blk());
                    self.ec(&format!("{decided} = icmp ne i32 {r}, 2"));
                    self.br_cond(&decided, &b_dec, &b_slow);
                    self.start_block(&b_dec);
                    let hit = self.fresh_reg();
                    self.ec(&format!("{hit} = icmp eq i32 {r}, 1"));
                    self.br_cond(&hit, &b_hit, &next);
                    self.start_block(&b_slow);
                }
                let (tp, ap) = (self.str_const(ty.as_bytes()), self.str_const(alias.as_bytes()));
                let exc = self.handled_handle(&exc);
                let m = self.call_cb(CB_EXC_MATCH, &[
                    format!("i64 {exc}"), tp, format!("i32 {}", ty.len()), ap, format!("i32 {}", alias.len()),
                ]);
                let hit = self.fresh_reg();
                self.ec(&format!("{hit} = icmp eq i32 {m}, 1"));
                if alias.is_empty() {
                    self.br_cond(&hit, &b_hit, &next);
                } else {
                    // 束縛のエラー（-1）は、この `try` の外側へ
                    let (b_miss, b_err) = (self.fresh_blk(), self.fresh_blk());
                    self.br_cond(&hit, &b_hit, &b_miss);
                    self.start_block(&b_miss);
                    let bad = self.fresh_reg();
                    self.ec(&format!("{bad} = icmp slt i32 {m}, 0"));
                    self.br_cond(&bad, &b_err, &next);
                    self.start_block(&b_err);
                    self.rewind_handler(&mut region);
                    let escapes = self.escape_sites;
                    self.emit_exception_return();
                    region.escapes += self.escape_sites - escapes;
                }
                self.start_block(&b_hit);
            }
            if let Some(n) = &h.name {
                let (e, blk) = self.handled_handle_block(&exc);
                let al = self.alloca_var(n, Ty::Handle);
                self.store_val(Ty::Handle, &e, &al);
                // `except C as e`（`C` はこのモジュールのクラス）: 例外のインスタンスのブロックを `e` のブロックの領域へ（3-24 の ⅵ）。クラスは
                // ブロックのクラスの 8 バイトで確かめる（同じ名前の別のクラス・レイアウトの違うクラスなら `CB_INST_BLOCK` が空を返す）
                if let Some(ty) = h.exc_type.as_deref().filter(|t| self.raw_classes.contains_key(*t) || self.slot_classes.contains_key(*t)) {
                    self.seed_checked_block(&al, ty, &blk, &e);
                }
                if self.cell_names.contains(n) {
                    self.promote_to_cell(n);
                }
            }
            self.gen_stmts(&h.body);
            self.rewind_handler(&mut region);
            if !self.terminated {
                self.call_cb(CB_END_HANDLING, &[]);
            }
            self.br(&done);
            self.start_block(&next);
        }
        // どれにも合わなければ送出し直す（照合だけの経路なので、`except` の本体の書き込みには関係なく巻き戻せる）
        self.rewind_handler(&mut region);
        self.emit_rewound_reraise(&mut region);
        self.try_stack.pop();
        self.end_handler_region(region);
        self.start_block(&done);
    }

    fn push_try(&mut self, kind: TryKind) {
        self.try_stack.push(TryCtx {
            kind,
            iters: self.iter_scopes.len(),
            loops: self.loop_stack.len(),
            blocks: self.block_stack.len(),
            owned: self.owned_scopes.len(),
        });
    }

    /// 積まれたエラーを今処理している例外にする（3-20 の ⅸ）。まず `CB_CATCH_PENDING` が、インタープリターを引かずに
    /// 例外にできる形（送出した場で組んだインスタンス・組み込みの例外の型記述子と文面）を処理に入れる。ほかの形（インタープリターの経路の
    /// エラー・CPython の例外）は今までどおり `CB_CATCH_EXCEPTION` が例外の値のハンドルにし、例外にできないエラーなら関数から
    /// 戻る。返すのは例外のハンドルの領域（`i64`）: `catch_exception` の経路ではそのハンドル、実行時の表の `catch_pending` の経路では 0（要るときに
    /// [`Self::handled_handle`] が作る）。
    fn emit_catch(&mut self, region: &mut super::context::HandlerRegion) -> String {
        let slot = format!("%_exc{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca i64, align 8"));
        self.ec(&format!("store i64 0, ptr {slot}"));
        let r = self.call_cb(CB_CATCH_PENDING, &[]);
        let interp = self.fresh_reg();
        self.ec(&format!("{interp} = icmp ne i32 {r}, 0"));
        let (b_interp, b_ok) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&interp, &b_interp, &b_ok);
        self.start_block(&b_interp);
        let h = self.call_cb(CB_CATCH_EXCEPTION, &[]);
        let bad = self.fresh_reg();
        self.ec(&format!("{bad} = icmp eq i64 {h}, -1"));
        let (b_bad, b_store) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&bad, &b_bad, &b_store);
        self.start_block(&b_bad);
        // 何も積んでいないので、途中から抜ける経路に数えない
        let escapes = self.escape_sites;
        self.emit_uncatchable_return();
        region.escapes += self.escape_sites - escapes;
        self.start_block(&b_store);
        self.ec(&format!("store i64 {h}, ptr {slot}"));
        self.br(&b_ok);
        self.start_block(&b_ok);
        slot
    }

    /// 今処理している例外のハンドル（`as e` の束縛と、名前での照合 `CB_EXC_MATCH` に渡す・3-20 の ⅸ）。領域 `slot`（[`Self::emit_catch`]）が
    /// 0 なら、例外のインスタンスの借りたポインタ（`CB_HANDLED_ADDR`）をハンドルにして（`obj_to_handle`・参照を 1 つ足してアリーナへ
    /// 積む）領域へ書く。ハンドルは `except` の経路の巻き戻し（`rewind_handler`）まで使える。
    fn handled_handle(&mut self, slot: &str) -> String {
        self.handled_handle_block(slot).0
    }

    /// [`Self::handled_handle`] と、例外のインスタンスのブロックのポインタ（ハンドルをここで作ったときだけ・ほかは空。3-24 の ⅵ: `as e` の `e` の
    /// ブロックの領域へ入れる）。
    fn handled_handle_block(&mut self, slot: &str) -> (String, String) {
        let h0 = self.fresh_reg();
        self.ec(&format!("{h0} = load i64, ptr {slot}"));
        let none = self.fresh_reg();
        self.ec(&format!("{none} = icmp eq i64 {h0}, 0"));
        let b_entry = self.cur_blk.clone();
        let (b_make, b_done) = (self.fresh_blk(), self.fresh_blk());
        self.br_cond(&none, &b_make, &b_done);
        self.start_block(&b_make);
        let p = self.call_cb(CB_HANDLED_ADDR, &[]);
        let kind = super::owned::ObjTy::Instance(String::new()).heap_kind().code();
        let h1 = self.call_cb(CB_OBJ_TO_HANDLE, &[format!("ptr {p}"), format!("i32 {kind}")]);
        self.ec(&format!("store i64 {h1}, ptr {slot}"));
        let b_make_end = self.cur_blk.clone();
        self.br(&b_done);
        self.start_block(&b_done);
        // ⚠ `phi` はブロックの先頭に置く
        let blk = self.fresh_reg();
        self.ec(&format!("{blk} = phi ptr [ null, %{b_entry} ], [ {p}, %{b_make_end} ]"));
        let h = self.fresh_reg();
        self.ec(&format!("{h} = load i64, ptr {slot}"));
        (h, blk)
    }

    /// `try_stack[depth..]` を内側から抜け（例外の処理を終え、`finally` を走らせる）、`iter_scopes[iters..]` のイテレータを捨て、
    /// `owned_scopes[owned..]` の持っているポインタを手放す（`return` / `break` / `continue` / `block_return`・3-9）。複製した `finally` の
    /// 中のエラー・脱出は、その `try` の外側のもの（`try` の中のループ・式は見せず、イテレータとポインタは先に手放す・known_bugs.md #64）。
    /// 生成の続きのために、表は全部戻す。
    pub(super) fn emit_finallys(&mut self, depth: usize, iters: usize, owned: usize) {
        // 捨て終わったイテレータ・手放し終わったポインタの位置（同じものを 2 回捨てない）
        let mut dropped = self.iter_scopes.len();
        let mut released = self.owned_scopes.len();
        if self.try_stack.len() > depth {
            let saved = (self.try_stack.clone(), self.iter_scopes.clone(), self.loop_stack.clone(), self.loop_try_depth.clone());
            let saved_dirty = self.loop_dirty.clone();
            let saved_names = (self.block_stack.clone(), self.locals.clone(), self.locals_by_slot.clone(), self.sound_locals.clone(), self.cells.clone());
            let saved_owned = (self.owned_scopes.clone(), self.loop_owned_depth.clone());
            while self.try_stack.len() > depth && !self.terminated {
                let Some(t) = self.try_stack.pop() else { break };
                let fin = match t.kind {
                    TryKind::Handling => {
                        self.call_cb(CB_END_HANDLING, &[]);
                        continue;
                    }
                    TryKind::Body { finally: None, .. } => continue,
                    TryKind::Body { finally: Some(fin), .. } => fin,
                };
                if t.iters < dropped {
                    self.drop_iters_from(t.iters);
                    dropped = t.iters;
                }
                if t.owned < released {
                    self.drop_owned_range(t.owned, released);
                    released = t.owned;
                }
                self.iter_scopes.truncate(t.iters);
                self.owned_scopes.truncate(t.owned);
                self.loop_stack.truncate(t.loops);
                self.loop_dirty.truncate(t.loops);
                self.loop_try_depth.truncate(t.loops);
                self.loop_owned_depth.truncate(t.loops);
                self.block_stack.truncate(t.blocks);
                self.gen_stmts(&fin);
            }
            (self.try_stack, self.iter_scopes, self.loop_stack, self.loop_try_depth) = saved;
            self.loop_dirty = saved_dirty;
            (self.block_stack, self.locals, self.locals_by_slot, self.sound_locals, self.cells) = saved_names;
            (self.owned_scopes, self.loop_owned_depth) = saved_owned;
        }
        if iters < dropped {
            self.drop_iters_from(iters);
        }
        if owned < released {
            self.drop_owned_range(owned, released);
        }
    }

    /// `raise` する例外の値。組み込みの例外クラス（隠されていないもの）の生成は、箇所のセルにクラスを覚える生成で行う。
    fn gen_exception(&mut self, e: &Expr) -> String {
        if let Expr::Call { func, args, .. } = e {
            let name = ident_name(func).filter(|n| crate::type_check::names::is_builtin_exception(n) && self.plain_builtin(func, n));
            if let (Some(name), true) = (name, args.iter().all(|a| matches!(a, crate::ast::CallArg::Positional(_)))) {
                let mask = self.method_mut_mask_args(args);
                let vals: Vec<(String, Ty)> = args.iter().map(|a| self.gen_expr(a.expr())).collect();
                let cell = self.ic_cell();
                return self.emit_construct_args(cell, name, &vals, mask);
            }
        }
        let (v, vt) = self.gen_expr(e);
        self.to_handle(&v, vt)
    }

    /// 例外の値 `h` を送出する（`CB_RAISE_AT`・3-20 の ⅷ）。インスタンスなら借りたポインタ（`CB_HANDLE_OBJ`）と送出の箇所（DLL の定数
    /// `ArRaiseSite`: ファイル名は〔`<compiled:名前>`〕で、読み込む側が表示名に結び付ける〔`src_names`〕、関数の名前はソースの名前〔VM の
    /// 枠と同じ〕）を渡し、実行時の側が例外を組む。インスタンスでない（CPython の例外）なら今までどおり `CB_RAISE_VALUE`。
    /// ⚠ 以前は全部 `raise_value` に位置だけを渡し、関数の名前はインタープリターへ渡すときの呼び出しの名前だった。
    fn emit_raise_value(&mut self, h: &str, span: &crate::token::Span) {
        let fn_name = self.cur_src_fn.clone();
        let (file_ptr, file_len) = self.src_file_const(&span.file);
        let fn_ptr = self.str_const(fn_name.as_bytes());
        let site = format!("_rs{}", self.str_ctr);
        self.str_ctr += 1;
        self.str_globals.push_str(&format!(
            "@{site} = private unnamed_addr constant {{ ptr, i64, i64, i64, ptr, i64 }} {{ {file_ptr}, i64 {}, i64 {}, i64 {}, {fn_ptr}, i64 {} }}, align 8\n",
            file_len, span.line.max(1), span.col, fn_name.len(),
        ));
        let addr = self.borrow_from_handle(h, super::owned::ObjTy::Instance(String::new()));
        let (b_inst, b_other, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let other = self.fresh_reg();
        self.ec(&format!("{other} = icmp eq ptr {}, null", addr.reg));
        self.br_cond(&other, &b_other, &b_inst);
        self.start_block(&b_inst);
        self.call_cb(CB_RAISE_AT, &[format!("ptr {}", addr.reg), format!("ptr @{site}")]);
        self.br(&b_done);
        self.start_block(&b_other);
        self.call_cb(CB_RAISE_VALUE, &[
            format!("i64 {h}"), file_ptr, format!("i32 {file_len}"), format!("i32 {}", span.line.max(1)), format!("i32 {}", span.col),
        ]);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    /// `for` の見出しが読む保存点の場所を作り、ループに入るたびに -1（巻き戻さない）にする（7-15）。ループの本体が値を
    /// 積み、反復の終わりに残す値が無ければ、`gen_loop_body` がループに入る所で保存点を書く。⚠ `loop_pre_pos` より前に呼ぶ
    /// （保存点の書き込みは -1 の後に差し込まれる）。
    /// 領域と対のフラグ [`fuse_dirty`]（`i8`・反復で積んだか・3-14 の ⅵ）も作る: レイアウトを読む見出し（[`Self::emit_fused_rewind`]）は、フラグが
    /// 立っている反復だけ巻き戻す。
    pub(super) fn new_loop_fuse_slot(&mut self) -> String {
        let slot = format!("%_itsave{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca i64, align 8"));
        self.ea(&format!("{} = alloca i8, align 1", fuse_dirty(&slot)));
        self.ec(&format!("store i64 -1, ptr {slot}"));
        self.ec(&format!("store i8 0, ptr {}", fuse_dirty(&slot)));
        slot
    }

    /// レイアウトを読む `for` の見出しの巻き戻し（7-15）: 場所 `fuse` が保存点（0 以上）で、この反復で積んだ（フラグ [`fuse_dirty`] が立っている・
    /// 3-14 の ⅵ）なら、フラグを下ろして保存点まで巻き戻す。⚠ 以前は保存点があれば反復ごとに `CB_ARENA_COMPACT` を呼び、低速パスやエラーの経路でだけ
    /// 積むループ（gate/ffi/native_try.ar の many）でも毎回払っていた。
    pub(super) fn emit_fused_rewind(&mut self, fuse: &str) {
        let (b_mark, b_rewind, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let save = self.fresh_reg();
        self.ec(&format!("{save} = load i64, ptr {fuse}"));
        let taken = self.fresh_reg();
        self.ec(&format!("{taken} = icmp sge i64 {save}, 0"));
        self.br_cond(&taken, &b_mark, &b_done);
        self.start_block(&b_mark);
        let dirty = fuse_dirty(fuse);
        let (d, pushed) = (self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{d} = load i8, ptr {dirty}"));
        self.ec(&format!("{pushed} = icmp ne i8 {d}, 0"));
        self.br_cond(&pushed, &b_rewind, &b_done);
        self.start_block(&b_rewind);
        self.ec(&format!("store i8 0, ptr {dirty}"));
        self.call_cb(CB_ARENA_COMPACT, &["i64 0".to_string(), format!("i64 {save}")]);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    /// `for` の見出しの取り出し（7-15）: 場所の保存点（-1 なら巻き戻さない）まで巻き戻してから次の要素（`CB_ITER_NEXT_AT`）。
    pub(super) fn emit_iter_next_at(&mut self, iter_al: &str, slot: &str) -> String {
        let it = self.fresh_reg();
        self.ec(&format!("{it} = load i64, ptr {iter_al}"));
        let save = self.fresh_reg();
        self.ec(&format!("{save} = load i64, ptr {slot}"));
        self.call_cb(CB_ITER_NEXT_AT, &[format!("i64 {it}"), format!("i64 {save}")])
    }

    /// `for x in <式>` の入口（copy_alloc_speed_plan.md 7-20）: 反復対象のハンドル `ih` から `CB_ITER_BEGIN` でイテレータを
    /// 作り、写す型（リストなど）なら要素のハンドルの配列（ポインタと個数）を受け取る。イテレータは `iter_scopes` に積む
    /// （出口で `drop_iter_scope`）。⚠ ループの保存点（`gen_loop_body` が `loop_pre_pos` に差し込む）はこの後に取るので、
    /// レイアウトの要素のスロットは反復ごとの巻き戻しで消えない。
    /// 並びのポインタと個数は、コールバックへ渡した領域から、渡さない領域へ写す（LLVM がループの中で読み直さずに済む）。
    /// `pinned` があれば（ループ変数をピン留めのスロットで持てるクラス・[`Self::pinned_loop_class`]・3-1 の ⅱ の ⑤）、`CB_ITER_BEGIN_PINNED`
    /// で入り、ピン留めの経路に入れたときは配列が要素のブロックのポインタになる。スロットの値の中の `InstRef` のスロットのポインタ（入れなければ空）とスロットの
    /// ハンドルを領域に写し、[`Self::emit_for_next`] が反復ごとに使う。
    /// `slot` があれば反復対象はスロットを持つクラスの `list` のスロットで、そのポインタ（空なら `ih` が今までの読み出しのハンドル）を入口へ渡す
    /// （`CB_ITER_BEGIN_PINNED_AT` / `CB_ITER_BEGIN_AT`・object_memory_plan.md 3-1 の ⅴ の ②）。
    pub(super) fn emit_for_begin(&mut self, ih: &str, pinned: Option<&str>, slot: Option<&str>) -> ForLoop {
        let n = self.reg;
        self.reg += 1;
        let out = format!("%_runout{n}");
        let table = pinned.and_then(|c| Some((self.direct_class_desc(c)?, c.to_string())));
        let mut fl = ForLoop {
            iter_al: format!("%_iter{n}"),
            rptr_al: format!("%_rptr{n}"),
            rlen_al: format!("%_rlen{n}"),
            ridx_al: format!("%_ridx{n}"),
            pinned: None,
        };
        let words = if table.is_some() { 4 } else { 2 };
        self.ea(&format!("{out} = alloca [{words} x i64], align 8"));
        self.ea(&format!("{} = alloca i64, align 8", fl.iter_al));
        self.ea(&format!("{} = alloca ptr, align 8", fl.rptr_al));
        self.ea(&format!("{} = alloca i64, align 8", fl.rlen_al));
        self.ea(&format!("{} = alloca i64, align 8", fl.ridx_al));
        let mut pin_cell = String::new();
        let iter_h = match (&table, slot) {
            (Some((desc, _)), None) => {
                pin_cell = self.ic_cell();
                self.call_cb(CB_ITER_BEGIN_PINNED, &[format!("i64 {ih}"), format!("ptr {out}"), desc.clone(), pin_cell.clone()])
            }
            (Some((desc, _)), Some(a)) => {
                pin_cell = self.ic_cell();
                self.call_cb(CB_ITER_BEGIN_PINNED_AT, &[
                    format!("ptr {a}"), format!("i64 {ih}"), format!("ptr {out}"), desc.clone(), pin_cell.clone(),
                ])
            }
            (None, None) => self.call_cb(CB_ITER_BEGIN, &[format!("i64 {ih}"), format!("ptr {out}")]),
            (None, Some(a)) => self.call_cb(CB_ITER_BEGIN_AT, &[format!("ptr {a}"), format!("i64 {ih}"), format!("ptr {out}")]),
        };
        self.ec(&format!("store i64 {iter_h}, ptr {}", fl.iter_al));
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr {out}"));
        self.ec(&format!("store ptr {p}, ptr {}", fl.rptr_al));
        let lp = self.fresh_reg();
        let len = self.fresh_reg();
        self.ec(&format!("{lp} = getelementptr inbounds [{words} x i64], ptr {out}, i32 0, i32 1"));
        self.ec(&format!("{len} = load i64, ptr {lp}"));
        if let Some((_, class)) = table {
            let (pay_al, slot_al) = (format!("%_rpay{n}"), format!("%_rslot{n}"));
            self.ea(&format!("{pay_al} = alloca ptr, align 8"));
            self.ea(&format!("{slot_al} = alloca i64, align 8"));
            let (pp, pay, sp, slot) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{pp} = getelementptr inbounds [4 x i64], ptr {out}, i32 0, i32 2"));
            self.ec(&format!("{pay} = load ptr, ptr {pp}"));
            self.ec(&format!("store ptr {pay}, ptr {pay_al}"));
            self.ec(&format!("{sp} = getelementptr inbounds [4 x i64], ptr {out}, i32 0, i32 3"));
            self.ec(&format!("{slot} = load i64, ptr {sp}"));
            self.ec(&format!("store i64 {slot}, ptr {slot_al}"));
            fl.pinned = Some(PinnedLoop { pay_al, slot_al, class, cell: pin_cell });
        }
        self.ec(&format!("store i64 {len}, ptr {}", fl.rlen_al));
        self.ec(&format!("store i64 0, ptr {}", fl.ridx_al));
        self.iter_scopes.push(fl.iter_al.clone());
        fl
    }

    /// `for` の見出し（7-20）: 次の要素のハンドルを `tgt_al` へ書き、本体の最初のブロックで終わる（終わりなら `exit` へ）。
    /// - 並び（個数 ≥ 0）: 場所 `fuse` の保存点が 0 以上なら巻き戻し（`CB_ARENA_COMPACT(0, ..)`・7-15 の `iter_next_at`
    ///   と同じ）、添字が個数に届いていなければ並びから読む。**本体が値を積まないループは 1 回にコールバックを 1 つも呼ばない**
    /// - 1 つずつ（個数 -1・ジェネレータ・`__iter__` など）: 今までどおり `CB_ITER_NEXT_AT`
    ///
    /// ⚠ 並びの経路は反復ごとに積まれたエラーを見ない（`for i in range(..)` のカウンタのループ・`while` と同じ）。エラーの後の
    ///   コールバックは何もせず、ポインタを取るコールバックは空を返すので、残りの反復は何も書かずに回り切る。
    pub(super) fn emit_for_next(&mut self, fl: &ForLoop, fuse: &str, tgt_al: &str, exit: &str) {
        let (b_run, b_check, b_get, b_one, b_body) =
            (self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        let n = self.fresh_reg();
        self.ec(&format!("{n} = load i64, ptr {}", fl.rlen_al));
        let is_run = self.fresh_reg();
        self.ec(&format!("{is_run} = icmp sge i64 {n}, 0"));
        self.br_cond(&is_run, &b_run, &b_one);

        self.start_block(&b_run);
        self.emit_fused_rewind(fuse);
        self.br(&b_check);
        self.start_block(&b_check);
        let i = self.fresh_reg();
        self.ec(&format!("{i} = load i64, ptr {}", fl.ridx_al));
        let done = self.fresh_reg();
        self.ec(&format!("{done} = icmp sge i64 {i}, {n}"));
        self.br_cond(&done, exit, &b_get);
        self.start_block(&b_get);
        let (p, ep, h, i1) = (self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg());
        self.ec(&format!("{p} = load ptr, ptr {}", fl.rptr_al));
        self.ec(&format!("{ep} = getelementptr inbounds i64, ptr {p}, i64 {i}"));
        self.ec(&format!("{h} = load i64, ptr {ep}"));
        self.ec(&format!("{i1} = add i64 {i}, 1"));
        self.ec(&format!("store i64 {i1}, ptr {}", fl.ridx_al));
        match &fl.pinned {
            // ピン留めの経路（3-1 の ⅱ の ⑤）: 配列は要素のブロックのポインタ。スロットの値をその要素に替え、ループ変数はスロットのハンドル。変数のブロックの
            // 領域は確かめたブロックで始める（`finish_block_cache` がフラグを領域への `store` に替える。変数への `store` の直後に領域を
            // 空にする命令が入り、その後でブロックを入れる。領域が無ければフラグは消える）。入れなかったループ（領域が空）は従来の経路
            Some(pl) => {
                let (b_pin, b_plain) = (self.fresh_blk(), self.fresh_blk());
                let (pay, isp) = (self.fresh_reg(), self.fresh_reg());
                self.ec(&format!("{pay} = load ptr, ptr {}", pl.pay_al));
                self.ec(&format!("{isp} = icmp ne ptr {pay}, null"));
                self.br_cond(&isp, &b_pin, &b_plain);
                self.start_block(&b_pin);
                let (bp, slot) = (self.fresh_reg(), self.fresh_reg());
                self.ec(&format!("{bp} = inttoptr i64 {h} to ptr"));
                self.ec(&format!("store ptr {bp}, ptr {pay}"));
                self.ec(&format!("{slot} = load i64, ptr {}", pl.slot_al));
                self.ec(&format!("store i64 {slot}, ptr {tgt_al}"));
                // 要素の確かめ（3-1 の ⅲ の ④・入口はポインタの配列を確かめずに共有する）: ブロックのバイト 8〜15（クラスの型記述子）が照合のセルと同じで、
                // バイト 0〜7 の「書くために借りている」bit（63）が立っていなければ、変数のブロックの領域をこのブロックで始める。外れたら空で始める
                // （使う所が `CB_INST_BLOCK` で取り直し、表と合わなければ今までのコールバックの経路）
                let (w1p, w1, cv, ok1, w0, ok0, ok, chk) = (
                    self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(),
                    self.fresh_reg(), self.fresh_reg(), self.fresh_reg(), self.fresh_reg(),
                );
                self.ec(&format!("{w1p} = getelementptr inbounds i64, ptr {bp}, i64 1"));
                self.ec(&format!("{w1} = load i64, ptr {w1p}, align 8"));
                self.ec(&format!("{cv} = load i64, {}, align 8", pl.cell));
                self.ec(&format!("{ok1} = icmp eq i64 {w1}, {cv}"));
                self.ec(&format!("{w0} = load i64, ptr {bp}, align 8"));
                self.ec(&format!("{ok0} = icmp sge i64 {w0}, 0"));
                self.ec(&format!("{ok} = and i1 {ok1}, {ok0}"));
                self.ec(&format!("{chk} = select i1 {ok}, ptr {bp}, ptr null"));
                self.ec(&format!("{FOR_BLOCK_MARK} {tgt_al} {} {chk}", pl.class));
                self.br(&b_body);
                self.start_block(&b_plain);
                self.ec(&format!("store i64 {h}, ptr {tgt_al}"));
                self.br(&b_body);
            }
            None => {
                self.ec(&format!("store i64 {h}, ptr {tgt_al}"));
                self.br(&b_body);
            }
        }

        self.start_block(&b_one);
        let next = self.emit_iter_next_at(&fl.iter_al, fuse);
        self.ec(&format!("store i64 {next}, ptr {tgt_al}"));
        let stop = self.fresh_reg();
        self.ec(&format!("{stop} = icmp eq i64 {next}, -1"));
        self.br_cond(&stop, exit, &b_body);

        self.start_block(&b_body);
        self.note_handle_store(tgt_al);
    }

    /// CPython のオブジェクトを回す `for` の要素（場所 `al`）を、型検査が載せた宣言の型と照合する（VM の `GetIterChecked`・5-4）。
    /// 載っていなければ何も出さない。
    fn emit_python_elem_check(&mut self, iter: &Expr, al: &str) {
        let Some(declared) = annotatable_node_id(iter).and_then(|n| self.annotations.py_iter(n)).map(|d| d.to_string()) else { return };
        let h = self.fresh_reg();
        self.ec(&format!("{h} = load i64, ptr {al}"));
        let v = self.emit_check_python(&h, "", &declared);
        self.ec(&format!("store i64 {v}, ptr {al}"));
        self.note_handle_store(al);
    }

    /// ループに入る直前（見出しへの `br` を出す前）の `code_buf` の位置。ループの前が到達しないなら `None`（9-1）。
    pub(super) fn loop_pre_pos(&self) -> Option<usize> {
        (!self.terminated).then_some(self.code_buf.len())
    }

    /// ループの本体を生成し、反復の終わりの戻り口を作る（native_object_access_plan.md 9-1・D-10）。本体の終わりと
    /// `continue` は戻り口へ行き、戻り口で `latch_extra`（添字を進めるなど）の後、`header` へ戻る。
    /// 本体がアリーナへ値を積みうる（`push_sites` が増えた）ときだけ、戻り口で、ループに入る前の保存点（`pre_pos` に
    /// 後から差し込む・積まないループのコードは変わらない）まで `CB_COMPACT_MANY` で巻き戻す。残すのは本体でハンドルを
    /// 書き込んだローカル変数（`handle_store_log`）で、詰め直した新しいハンドルを書き戻す。ほかのハンドル（式の途中の値・
    /// 呼び出しの結果）は反復の中でしか使わず、オブジェクト・大域・コンテナへの格納は `Value` の複製なので、捨てても読まれない。
    /// ループの前に作った値は保存点より下なので触らない。`break` は戻り口を通らない（最後の反復の値はループの後も使う）。
    /// 巻き戻すのは積んだ反復だけ（object_memory_plan.md 3-14 の ⅳ）: 反復で積んだかのフラグ `%_ldN`（`loop_dirty`）をループに入る直前に 0 にし、
    /// 積む箇所（`note_push`）が囲んでいるループの全部のフラグを 1 にし、戻り口はフラグが立っていれば 0 に戻して巻き戻す。積まなかった反復は何も
    /// 積まれていないので、巻き戻しても変わらない（低速パスでだけ積む本体が、反復ごとに `CB_COMPACT_MANY` を呼んでいた）。
    /// ⚠ 以前は反復ごとに巻き戻さず、ループの中で作った値がいちばん外の呼び出しが終わるまで残った（`Vec3(..)` を 100 万回
    /// 作るループが最大 419 MB・1 回 1,083 ns。ファイル・外部言語のポインタも閉じるのが遅れた・§0.5）。
    /// `a.b.c = v` を `CB_ASSIGN_PATH_IC` の 1 回で書く（12-3・D-13）。載らなければ何も出さずに `false`。
    ///
    /// 載る形: 代入先が `Expr::Attr` の 2 段以上の連なり（`Trait::attr` を含まない）で、値の評価が何も起こさないもの
    /// （[`Self::effect_free_value`]）。根は今までどおり先に評価し、値を評価してから途中の段を読む。VM は途中の段を
    /// 値より先に読むが、値の評価が何も起こさないので順の違いは見分けられない（途中の読み出しはどちらの順でも同じ値）。
    fn emit_attr_path_assign(&mut self, target: &Expr, value: &Expr) -> bool {
        let mut names: Vec<&str> = Vec::new();
        let mut cur = target;
        while let Expr::Attr { object, attr, .. } = cur {
            names.push(attr.as_str());
            cur = object.as_ref();
        }
        if names.len() < 2 || !self.effect_free_value(value) {
            return false;
        }
        names.reverse();
        let (rv, rt) = self.gen_expr(cur);
        let root = self.to_handle(&rv, rt);
        let (val, vt) = self.gen_expr(value);
        let (kind, bits) = match vt {
            Ty::Int => (1, val),
            Ty::Float => {
                let b = self.fresh_reg();
                self.ec(&format!("{b} = bitcast double {val} to i64"));
                (2, b)
            }
            _ => (0, self.to_handle(&val, vt)),
        };
        let n = names.len();
        let arr = format!("%_path{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{arr} = alloca [{} x i64], align 8", 3 * n));
        for (k, name) in names.iter().enumerate() {
            let sp = self.str_const(name.as_bytes());
            let cell = self.ic_cell();
            let entries = [
                sp.trim_start_matches("ptr ").to_string(),
                name.len().to_string(),
                cell.trim_start_matches("ptr ").to_string(),
            ];
            for (j, e) in entries.iter().enumerate() {
                let slot = self.fresh_reg();
                self.ec(&format!("{slot} = getelementptr inbounds [{} x i64], ptr {arr}, i32 0, i32 {}", 3 * n, 3 * k + j));
                if j == 1 {
                    self.ec(&format!("store i64 {e}, ptr {slot}"));
                } else {
                    let p = self.fresh_reg();
                    self.ec(&format!("{p} = ptrtoint ptr {e} to i64"));
                    self.ec(&format!("store i64 {p}, ptr {slot}"));
                }
            }
        }
        self.call_cb(CB_ASSIGN_PATH_IC, &[
            format!("i64 {root}"), format!("ptr {arr}"), format!("i32 {n}"), format!("i32 {kind}"), format!("i64 {bits}"),
        ]);
        true
    }

    /// `a.b.x = v`（レシーバ `object` が属性 `a.b`）を、`a.b` をアリーナに積まずにポインタへ書く（copy_alloc_speed_plan.md 8-7・
    /// D-13 ⑥）。出したら `true`。当てはまらなければ何も出さずに `false`。
    ///
    /// 当てはまるのは、`a.b` のクラスがこのモジュールの raw レイアウトのクラスで `x` が `mut` の数値のフィールド、かつ
    /// **値の評価が何も起こさない**とき（[`Self::effect_free_value`]）。評価の順は `a` → 値 → `a.b` の読み出し → 書き込みで、
    /// `emit_attr_path_assign`（12-3）と同じ（VM は `a.b` を値より先に読むが、値の評価が何も起こさないので見分けられない）。
    /// ⚠ 値の評価が何かを起こしうる式（呼び出し・属性の読み出しを含む）は対象外: `a.b` を値より先に読んでアリーナに
    ///   積む今までの順でないと、値の評価が `a.b` を差し替えたときに書く先が変わる（そちらは `emit_field_assign` が
    ///   ハンドルからポインタを取って書く・8-4）。
    fn emit_nested_field_assign(&mut self, object: &Expr, attr: &str, value: &Expr) -> bool {
        let Expr::Attr { object: parent, attr: pattr, .. } = object else { return false };
        if !self.effect_free_value(value) {
            return false;
        }
        let Some(class) = self.receiver_class(object).map(|r| r.class) else { return false };
        if !self.direct_write_field(&class, attr) {
            return false;
        }
        let pclass = self.receiver_class(parent).map(|r| r.class);
        let (pv, pt) = self.gen_expr(parent);
        let ph = self.to_handle(&pv, pt);
        let (val, vt) = self.gen_expr(value);
        let src = BlockSrc::Field { parent_h: &ph, attr: pattr, pclass: pclass.as_deref() };
        if !self.emit_direct_write(&class, src, attr, &val, vt) {
            // 値の型がフィールドに入らない（`float` を整数のフィールドへ など）: 従来の経路（読んでから IC 付きで書く）
            let (oh, _) = self.emit_attr_read(&ph, pattr, None);
            self.emit_attr_assign_typed(&oh, attr, &val, vt);
        }
        true
    }

    /// `a.b.x op= v`（レシーバ `object` が属性 `a.b`・`x` は数のフィールド・`node_id` は対象の式）を、`a.b` をアリーナに積まず、親のブロックのスロットから
    /// 子のポインタを読んで（[`BlockSrc::Field`]・[`Self::emit_nested_field_assign`] と同じ）読み → 演算 → 書きする（object_memory_plan.md 3-24 の ⅴ）。
    /// 出したら `true`。当てはまらなければ何も出さずに `false`（呼ぶ側の従来の経路は `a.b` を `CB_GET_ATTR_IC` でハンドルにし、読みと書きで
    /// `CB_INST_BLOCK` を 1 回ずつ呼んでいた）。
    ///
    /// 当てはまるのは、`a.b` のクラス（型検査の注釈）が表を出せるクラスで、`x` がポインタから読めて書ける数のフィールドのとき。評価の順は
    /// 従来の経路と同じ: 右辺 → `a` → `a.b` の読み出し（子のポインタ）→ 読み → 演算 → 書き。子のポインタは親の変数の今の値ごとに覚えるので
    /// （[`Self::cacheable_field`]）、書きは読みで覚えたポインタを使う。外れたときの経路（ポインタが空・借用中・不変）は各々ハンドルで読み書きして巻き戻す。
    /// 値の型がフィールドに入らない書き（`int` のフィールドへ `float` など・静的にエラー）は今までどおり `a.b` を読んで IC 付きで書く。
    ///
    /// 例: `other.inner.v += 100`（`other: Bag`・`inner: Inner`・`v: int`）
    fn gen_nested_num_compound(&mut self, object: &Expr, attr: &str, node_id: u32, op: &BinOp, value: &Expr) -> bool {
        let Expr::Attr { object: parent, attr: pattr, .. } = object else { return false };
        if self.typed_mode || self.blk_mode || self.terminated {
            return false;
        }
        let Some(ty @ (Ty::Int | Ty::Float)) = self.field_ty_resolved(object, attr, node_id) else { return false };
        let Some(class) = self.receiver_class(object).map(|r| r.class) else { return false };
        // コードを出す前に確かめる（親を評価した後で引き返すと 2 回評価する）
        if self.direct_read_plan(&class, attr, ty).is_none() || !self.direct_write_field(&class, attr) || self.direct_class_desc(&class).is_none() {
            return false;
        }
        let pclass = self.receiver_class(parent).map(|r| r.class);
        let (rv, rt) = self.gen_expr(value);
        let (pv, pt) = self.gen_expr(parent);
        let ph = self.to_handle(&pv, pt);
        // 親が変数でない（`xs[i].c.v += 2`）なら、親のブロックを 1 回だけ取り、読みと書きの両方で親のスロットから子を読む（3-24 の ⅵ。変数なら
        // 領域に覚えたポインタを使うので要らない）。
        // 外れたときの経路は親のハンドル `ph` を使う（`real` を空にして `owned_inst_handle` がそのまま返す）
        let parent_blk = match pclass.as_deref() {
            Some(pc) if self.fresh_var_of(&ph).is_none() && self.inst_slot_of(pc, pattr, &class).is_some() => {
                self.emit_block_ptr(pc, &ph).map(|p| (pc.to_string(), p))
            }
            _ => None,
        };
        let rd_p = parent_blk.as_ref().map(|(_, p)| p.clone());
        fn src<'a>(p: &'a Option<String>, pb: &'a Option<(String, String)>, ph: &'a str, pattr: &'a str, pclass: Option<&'a str>) -> BlockSrc<'a> {
            match (p, pb) {
                (Some(p), Some((pc, _))) => BlockSrc::OwnedField { p, real: "null", h: ph, attr: pattr, pclass: pc, cache: None },
                _ => BlockSrc::Field { parent_h: ph, attr: pattr, pclass },
            }
        }
        let (old, old_t) = match self.emit_direct_read(&class, src(&rd_p, &parent_blk, &ph, pattr, pclass.as_deref()), attr, ty) {
            Some(r) => r,
            // 上で確かめたので来ない（来たら従来の経路で読む）
            None => {
                let (oh, _) = self.emit_attr_read(&ph, pattr, None);
                self.emit_attr_read(&oh, attr, Some(ty))
            }
        };
        let (res, rest) = self.specialize_binop(op, &old, old_t, &rv, rt);
        if !self.emit_direct_write(&class, src(&rd_p, &parent_blk, &ph, pattr, pclass.as_deref()), attr, &res, rest) {
            let (oh, _) = self.emit_attr_read(&ph, pattr, None);
            self.emit_attr_assign_typed(&oh, attr, &res, rest);
        }
        true
    }

    /// `a.b.x = <数の式>` を、読み書きするポインタを先に確かめてから検査なしで行う（copy_alloc_speed_plan.md 7-17 ②）。
    /// 出したら `true`。当てはまらなければ何も出さずに `false`。
    ///
    /// 当てはまるのは、`a` がローカル変数で、`a.b` がこのモジュールの raw レイアウトのクラス・`x` がそこへ値の型のまま書ける
    /// フィールド、値が数のリテラル・数のローカル変数・**確かめられる読み出し**（`L.f` / `L.c.f`: `L` はローカル変数、
    /// レシーバは raw レイアウトのクラスで `f` は数値のフィールド）の `+` / `-` / `*` だけのとき（[`Self::checked_num_ty`]）。
    ///
    /// 出すコード:
    /// 1. 書き込み先と読み出し先のポインタを取る（`CB_ATTR_BLOCK` / `CB_INST_BLOCK`・覚えたポインタは使い回す）
    /// 2. 確かめる: ポインタが空でない（クラスが表のとおり）・読むフィールドの初期化のフラグ・書き込み先が不変でない
    /// 3. 高速パス: 検査なしで読んで演算し、書いて初期化のフラグを立てる
    /// 4. 低速パス: 従来の経路（`a.b` を読んでアリーナに積み → 値 → 書き込み）。文は値を残さないので経路の中で巻き戻す（①）
    ///
    /// ⚠ 評価の順: 1 でポインタを取るコールバックは利用者のコードを走らせず何も書き換えないので、外れて従来の経路（VM と
    ///   同じ `a.b` → 値の順）を通っても、先にポインタを取ったことは見分けられない。高速パスは何も起こさない読み出しと演算だけ。
    /// ⚠ 以前は `emit_nested_field_assign`（8-7）だけで、値の評価が何も起こさない式に限るため、属性を読む値
    ///   （`Body.bounce` の `self.vel.x = 0.0 - self.vel.x`）は `a.b` を積んだ。積む箇所があると関数が「値を積む関数」になり、
    ///   呼ぶ側が毎回保存点と巻き戻しで囲む。
    fn emit_checked_nested_assign(&mut self, object: &Expr, attr: &str, value: &Expr) -> bool {
        use crate::interpreter::value::block;
        if self.typed_mode || self.blk_mode || self.terminated {
            return false;
        }
        let Expr::Attr { object: parent, attr: pattr, .. } = object else { return false };
        let Some(pname) = ident_name(parent).filter(|_| self.is_local_ident(parent)) else { return false };
        let Some(tclass) = self.receiver_class(object).map(|r| r.class) else { return false };

        // ── 1) 当てはまるかを、コードを出す前に全部確かめる ──
        let mut reads: Vec<CheckedRead<'_>> = Vec::new();
        let Some(vt) = self.checked_num_ty(value, &mut reads) else { return false };
        // 読み出しが無い値は 8-7 の形（そちらで出せなかったものは、ここでも出せない）
        if reads.is_empty() {
            return false;
        }
        let Some((tidx, tdesc, (tity, tconv))) = self.direct_write_plan(&tclass, attr, vt) else { return false };
        // ポインタごと（ローカル変数, 属性）に確かめるフラグ。書き込み先が先頭（同じポインタを読むならフラグをまとめる）
        // スロットを持つクラスへは初期化したスロットにだけ書く（スロットの可変のフラグは生成コードが書かない・object_memory_plan.md 3-1 の ⅰ）
        let tinit = if self.is_slot_class(&tclass) { block::init_bit(tidx) } else { 0 };
        let mut blks: Vec<CheckedBlock<'_>> = vec![CheckedBlock {
            recv: parent,
            name: pname.to_string(),
            attr: Some(pattr.clone()),
            class: tclass.clone(),
            mask: block::IMMUTABLE | tinit,
        }];
        for r in &reads {
            let bit = block::init_bit(r.idx);
            match blks.iter_mut().find(|b| b.name == r.name && b.attr == r.attr) {
                Some(b) if b.class == r.class => b.mask |= bit,
                // 同じレシーバを別のクラスとして読む（注釈が食い違う）: 従来の経路
                Some(_) => return false,
                None => blks.push(CheckedBlock {
                    recv: r.recv,
                    name: r.name.clone(),
                    attr: r.attr.clone(),
                    class: r.class.clone(),
                    mask: bit,
                }),
            }
        }

        // ── 2) ポインタを取る: (親か変数のハンドル, ポインタ, 入れ子なら IC のセル)。根（ローカル変数）を先に全部読み、同じ親の
        //    入れ子のレシーバは `CB_ATTR_BLOCKS` の 1 回でまとめて取る（7-18） ──
        let mut hs: Vec<String> = Vec::with_capacity(blks.len());
        for b in &blks {
            let (v, t) = self.gen_expr(b.recv);
            hs.push(self.to_handle(&v, t));
        }
        let items: Vec<BlockItem> = blks
            .iter()
            .zip(&hs)
            .map(|(b, h)| {
                let pc = b.attr.as_ref().and_then(|_| self.receiver_class(b.recv)).map(|r| r.class);
                (b.class.clone(), h.clone(), b.attr.clone(), pc)
            })
            .collect();
        // クラスは raw レイアウト（`direct_read_plan` / `direct_write_plan` で確かめた）なので表があり、必ずポインタのコードを出す
        let blocks = self.emit_block_srcs(&items).expect("a raw-layout class has a direct class table");
        let got: Vec<(String, String, Option<String>)> =
            hs.into_iter().zip(blocks).map(|(h, (p, ic))| (h, p, ic)).collect();

        // ── 3) 確かめる（外れたら低速パスへ） ──
        let (b_fast, b_slow, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        for (k, (b, (_, p, _))) in blks.iter().zip(&got).enumerate() {
            let nonnull = self.fresh_reg();
            self.ec(&format!("{nonnull} = icmp ne ptr {p}, null"));
            let b_chk = self.fresh_blk();
            self.br_cond(&nonnull, &b_chk, &b_slow);
            self.start_block(&b_chk);
            let flp = self.block_flags_ptr(p);
            let head = self.fresh_reg();
            self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
            let masked = self.fresh_reg();
            // LLVM の整数の定数は符号つきの 10 進で書く。不変のフラグは立っていないこと・初期化のフラグは立っていること
            self.ec(&format!("{masked} = and i64 {head}, {}", b.mask as i64));
            let inited = self.fresh_reg();
            self.ec(&format!("{inited} = icmp eq i64 {masked}, {}", (b.mask & !block::IMMUTABLE) as i64));
            // 借用の確かめ（3-12）: 書く先（先頭）は誰も借りていない、読むだけのレシーバは書くために借りている者がいない
            let free = self.emit_borrow_ok(p, k == 0);
            let ok = self.fresh_reg();
            self.ec(&format!("{ok} = and i1 {inited}, {free}"));
            let b_next = self.fresh_blk();
            self.br_cond(&ok, &b_next, &b_slow);
            self.start_block(&b_next);
        }
        self.br(&b_fast);

        // ── 4) 高速パス: 検査なしで読んで演算し、書く ──
        self.start_block(&b_fast);
        let ptrs: Vec<String> = got.iter().map(|(_, p, _)| p.clone()).collect();
        let (v, t) = self.emit_checked_num(value, &blks, &ptrs);
        debug_assert_eq!(t, vt, "checked_num_ty and emit_checked_num agree on the type");
        let stored = match tconv {
            None => v,
            Some(op) => {
                let c = self.fresh_reg();
                self.ec(&format!("{c} = {op} {v} to {tity}"));
                c
            }
        };
        let tp = &ptrs[0];
        let fp = self.fresh_reg();
        self.ec(&format!("{fp} = getelementptr inbounds i8, ptr {tp}, i64 {}", block::field_offset(tdesc.byte_offset)));
        self.ec(&format!("store {tity} {stored}, ptr {fp}, align {}", tdesc.width.byte_width()));
        let tp = tp.clone();
        let flp = self.block_flags_ptr(&tp);
        let head = self.fresh_reg();
        self.ec(&format!("{head} = load i64, ptr {flp}, align 8"));
        let head2 = self.fresh_reg();
        self.ec(&format!("{head2} = or i64 {head}, {}", block::init_bit(tidx)));
        self.ec(&format!("store i64 {head2}, ptr {flp}, align 8"));
        self.br(&b_join);

        // ── 5) 低速パス: 従来の経路 ──
        self.start_block(&b_slow);
        let region = self.begin_fallback_region();
        // 次から高速パスを通れるように、空だった入れ子のポインタの読み出しの IC のセルを埋める（`CB_ATTR_BLOCK` はセルが空の
        // うちは空を返す。7-14 の低速パスと同じ）。ポインタが取れてほかの検査で外れたときは何も足さない
        for (b, (h, p, ic)) in blks.iter().zip(got.clone()) {
            let Some(a) = &b.attr else { continue };
            let empty = self.fresh_reg();
            self.ec(&format!("{empty} = icmp eq ptr {p}, null"));
            let (b_fill, b_cont) = (self.fresh_blk(), self.fresh_blk());
            self.br_cond(&empty, &b_fill, &b_cont);
            self.start_block(&b_fill);
            self.block_src_handle(BlockSrc::Field { parent_h: &h, attr: a, pclass: None }, ic);
            self.br(&b_cont);
            self.start_block(&b_cont);
        }
        let (obj, ot) = self.gen_expr(object);
        let (val, vt2) = self.gen_expr(value);
        let oh = self.to_handle(&obj, ot);
        self.emit_field_assign(object, &oh, attr, &val, vt2);
        self.end_fallback_region(region);
        self.br(&b_join);

        self.start_block(&b_join);
        true
    }

    /// [`Self::emit_checked_nested_assign`] の値の型（`int` / `float`）。載らない式は `None`。確かめられる読み出し
    /// （`L.f` / `L.c.f`）を `reads` に足す。関数の入口で先読みしたフィールド（`preread_fields`）は読み出しに数えない
    /// （`gen_expr` が領域から読む）。
    fn checked_num_ty<'e>(&self, e: &'e Expr, reads: &mut Vec<CheckedRead<'e>>) -> Option<Ty> {
        match e {
            Expr::Int(_) => Some(Ty::Int),
            Expr::Float(_) => Some(Ty::Float),
            Expr::Ident { name, .. } => {
                self.locals.get(name).map(|(_, t)| *t).filter(|t| matches!(t, Ty::Int | Ty::Float))
            }
            Expr::Attr { object: o, attr: f, .. } => {
                if let Some((_, t)) = preread_path(e).and_then(|p| self.preread_fields.get(&p)) {
                    return matches!(t, Ty::Int | Ty::Float).then_some(*t);
                }
                let (l, a) = match o.as_ref() {
                    Expr::Attr { object: l, attr: a, .. } => (l.as_ref(), Some(a.clone())),
                    l => (l, None),
                };
                let name = ident_name(l).filter(|_| self.is_local_ident(l))?;
                let class = self.receiver_class(o)?.class;
                let ty = self.class_fields.get(&class)?.get(f.as_str()).copied()?;
                if !matches!(ty, Ty::Int | Ty::Float) {
                    return None;
                }
                let (idx, _, _) = self.direct_read_plan(&class, f, ty)?;
                reads.push(CheckedRead { recv: l, name: name.to_string(), attr: a, class, idx });
                Some(ty)
            }
            Expr::BinOp { op: crate::ast::BinOp::Add | crate::ast::BinOp::Sub | crate::ast::BinOp::Mul, left, right, .. } => {
                let lt = self.checked_num_ty(left, reads)?;
                let rt = self.checked_num_ty(right, reads)?;
                Some(if lt == Ty::Int && rt == Ty::Int { Ty::Int } else { Ty::Float })
            }
            _ => None,
        }
    }

    /// [`Self::checked_num_ty`] が通した式を、確かめ済みのポインタ `ptrs`（`blks` と同じ順序）から検査なしで評価する。
    fn emit_checked_num(&mut self, e: &Expr, blks: &[CheckedBlock<'_>], ptrs: &[String]) -> (String, Ty) {
        match e {
            Expr::BinOp { op, left, right, .. } => {
                let (l, lt) = self.emit_checked_num(left, blks, ptrs);
                let (r, rt) = self.emit_checked_num(right, blks, ptrs);
                self.specialize_binop(op, &l, lt, &r, rt)
            }
            Expr::Attr { object: o, attr: f, .. }
                if preread_path(e).is_none_or(|p| !self.preread_fields.contains_key(&p)) =>
            {
                let (l, a) = match o.as_ref() {
                    Expr::Attr { object: l, attr: a, .. } => (l.as_ref(), Some(a.as_str())),
                    l => (l, None),
                };
                let name = ident_name(l).expect("checked by checked_num_ty");
                let k = blks
                    .iter()
                    .position(|b| b.name == name && b.attr.as_deref() == a)
                    .expect("every checked read has a block");
                let class = blks[k].class.clone();
                let ty = self.class_fields.get(&class).and_then(|m| m.get(f.as_str())).copied().expect("checked");
                self.emit_trusted_read(&class, &ptrs[k], f, ty).expect("checked by checked_num_ty")
            }
            // リテラル・数のローカル変数・先読みしたフィールド: 何も起こさない
            _ => self.gen_expr(e),
        }
    }

    /// 値の評価が何も起こさないか（利用者のコード・外部言語のコードを走らせず、何も書き換えない）。12-3 で途中の段の
    /// 読み出しを値の後へ回してよいかの判定。リテラル・名前（読むだけ）と、`int` / `float` と分かっている項の演算だけ。
    /// ⚠ 属性の読み出しは入れない（C# のプロパティ・Python の属性は読むだけでコードを走らせる）。演算も項がインスタンスなら
    ///   `__add__` などを呼ぶので、数と分かっている項だけ。
    pub(super) fn effect_free_value(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::None | Expr::Str(_) => true,
            Expr::Ident { .. } => true,
            Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand, .. } => self.numeric_leaf(operand),
            Expr::BinOp { op, left, right, .. } => {
                matches!(op, crate::ast::BinOp::Add | crate::ast::BinOp::Sub | crate::ast::BinOp::Mul)
                    && self.numeric_leaf(left)
                    && self.numeric_leaf(right)
            }
            _ => false,
        }
    }

    /// `int` / `float` と分かっている項（数のリテラル・`int` / `float` のローカル変数・その演算）。
    pub(super) fn numeric_leaf(&self, e: &Expr) -> bool {
        match e {
            Expr::Int(_) | Expr::Float(_) => true,
            Expr::Ident { name, .. } => self.locals.get(name).is_some_and(|(_, t)| matches!(t, Ty::Int | Ty::Float)),
            Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand, .. } => self.numeric_leaf(operand),
            Expr::BinOp { op, left, right, .. } => {
                matches!(op, crate::ast::BinOp::Add | crate::ast::BinOp::Sub | crate::ast::BinOp::Mul)
                    && self.numeric_leaf(left)
                    && self.numeric_leaf(right)
            }
            _ => false,
        }
    }

    /// `for` のループの出口（終わり・`break` の飛び先）: このループのイテレータを捨てる（`CB_ITER_DROP`・11-1・D-12）。
    /// VM はイテレータを関数のローカルのスロットに置くので、ループを抜けた後は使われずに関数の終わりで消える。
    pub(super) fn drop_iter_scope(&mut self, iter_al: &str) {
        debug_assert_eq!(self.iter_scopes.last().map(String::as_str), Some(iter_al));
        self.iter_scopes.pop();
        self.emit_iter_drop(iter_al);
    }

    /// ループを飛び出す `return` / `block_return`: `iter_scopes[depth..]` のイテレータを捨てる。表はその位置まで縮むので、
    /// いちばん外のもの（`depth` 番目）を渡せば内側のものも捨てる。⚠ 生成の続きのために `iter_scopes` は変えない。
    pub(super) fn drop_iters_from(&mut self, depth: usize) {
        if let Some(al) = self.iter_scopes.get(depth).cloned() {
            self.emit_iter_drop(&al);
        }
    }

    pub(super) fn drop_iters_from_al(&mut self, iter_al: &str) {
        self.emit_iter_drop(iter_al);
    }

    fn emit_iter_drop(&mut self, iter_al: &str) {
        // typed 変種はコールバックを使えない（イテレータも作らない）。到達しない位置にも出さない
        if self.terminated || self.typed_mode {
            return;
        }
        let h = self.fresh_reg();
        self.ec(&format!("{h} = load i64, ptr {iter_al}"));
        if !self.view_iters.contains(iter_al) {
            self.call_cb(CB_ITER_DROP, &[format!("i64 {h}")]);
            return;
        }
        // 写さずに回ったループ（3-3 の ⅱ）はイテレータを作っていない
        let (b_drop, b_done) = (self.fresh_blk(), self.fresh_blk());
        let is_view = self.fresh_reg();
        self.ec(&format!("{is_view} = icmp eq i64 {h}, {}", super::VIEW_ITER));
        self.br_cond(&is_view, &b_done, &b_drop);
        self.start_block(&b_drop);
        self.call_cb(CB_ITER_DROP, &[format!("i64 {h}")]);
        self.br(&b_done);
        self.start_block(&b_done);
    }

    pub(super) fn gen_loop_body(
        &mut self,
        body: &[Stmt],
        header: &str,
        exit: &str,
        pre_pos: Option<usize>,
        head: &mut dyn FnMut(&mut Self),
        latch_extra: impl FnOnce(&mut Self),
    ) {
        let latch = self.fresh_blk();
        let pushes_before = self.push_sites;
        let log_before = self.handle_store_log.len();
        let declared_before = self.declared_log.len();
        // 見出しが巻き戻しを受け持てるループ（7-15）。本体の入れ子のループに渡さないよう、本体を出す前に取り出す
        let fuse = self.loop_fuse_slot.take();
        // 反復ごとに巻き戻すか: 下の巻き戻しの条件のうち、本体を出す前に分かるもの（積む箇所が増えたかは本体の後）
        let rewinds = pre_pos.is_some() && !self.typed_mode;
        // 保存点を遅らせて取るか（3-14 の ⅶ）: 見出しが積まないループ（呼ぶ側が `loop_lazy` を立てる）は、ループに入る所で保存点を
        // 取らず、本体の積む箇所の前で初めて取る（`loop_lazy_saves`）。領域は見出しが巻き戻しを受け持つループならその領域
        let lazy = std::mem::take(&mut self.loop_lazy) && rewinds;
        let lazy_slot = lazy.then(|| match &fuse {
            Some(f) => f.clone(),
            None => {
                let s = format!("%_ls{}", self.reg);
                self.reg += 1;
                self.ea(&format!("{s} = alloca i64, align 8"));
                s
            }
        });
        self.loop_stack.push((latch.clone(), exit.to_string(), rewinds));
        // 反復で積んだかのフラグ（3-14 の ⅳ）。ループに入る直前（保存点の後）に 0 にし、積む箇所が 1 にする。見出しが巻き戻しを
        // 受け持てるループは、見出しが読む領域と対のフラグを使う（3-14 の ⅵ）
        let dirty = rewinds.then(|| {
            if let Some(f) = &fuse {
                return fuse_dirty(f);
            }
            let d = format!("%_ld{}", self.reg);
            self.reg += 1;
            self.ea(&format!("{d} = alloca i8, align 1"));
            d
        });
        let tag = format!(" ; lm{}", self.reg);
        self.reg += 1;
        self.loop_dirty.push(dirty.clone().map(|d| LoopMark { dirty: d, lazy: lazy_slot.clone(), tag: tag.clone() }));
        // 本体に出したフラグの行の始まり（巻き戻さずに終わったら、ここから後の `tag` の行を消す）
        let marks_from = self.code_buf.len();
        self.loop_try_depth.push(self.try_stack.len());
        self.loop_owned_depth.push(self.owned_scopes.len());
        head(self);
        self.gen_stmts(body);
        self.loop_owned_depth.pop();
        self.loop_try_depth.pop();
        self.loop_dirty.pop();
        self.loop_stack.pop();
        self.br(&latch);
        self.start_block(&latch);
        latch_extra(self);
        // typed 変種はコールバックを使えない（積む箇所も無いので巻き戻しは要らない）
        if let (true, Some(pos), false) = (self.push_sites > pushes_before, pre_pos, self.typed_mode) {
            let mut live: Vec<String> = Vec::new();
            // 本体の中で宣言した変数は残さない（2-1）。ブロックスコープなので、次の反復は宣言し直すまで読めず、ループの後からも
            // 見えない（読む形は静的なエラー）。同じ場所を前に使った別の変数（名前が同じ・見えなくなった宣言）も、もう読めない。
            // ⚠ 以前は残していたので、ループの中の `let s = ..` が毎回、写して積み直された。
            let dead = &self.declared_log[declared_before..];
            for p in &self.handle_store_log[log_before..] {
                if !live.contains(p) && !dead.contains(p) {
                    live.push(p.clone());
                }
            }
            // 保存点はループに入る直前（見出しへの `br` の前）に差し込む
            let tail = self.code_buf.split_off(pos);
            // 保存点を遅らせて取るループは、場所を -1 にするだけ（見出しの場所は `new_loop_fuse_slot` が -1 にしている）
            let save = match &lazy_slot {
                Some(slot) => {
                    if fuse.as_ref() != Some(slot) {
                        self.ec(&format!("store volatile i64 -1, ptr {slot}, align 8"));
                    }
                    None
                }
                None => Some(self.call_cb(CB_ARENA_SAVE, &[])),
            };
            // 残す値が無く、見出しが `CB_ITER_NEXT_AT` で読むなら、巻き戻しは次の反復の頭の取り出しに任せる（7-15）。
            // 保存点を見出しの場所へ書き（ループに入るたび・場所の -1 の後）、戻り口では何も呼ばない。`break` は
            // 見出しを通らないので、今までどおり最後の反復の値を残す。
            if let (true, Some(slot)) = (live.is_empty(), &fuse) {
                if let Some(save) = &save {
                    self.ec(&format!("store i64 {save}, ptr {slot}"));
                }
                self.ec(&format!("store i8 0, ptr {}", fuse_dirty(slot)));
                self.code_buf.push_str(&tail);
                self.br(header);
                return;
            }
            let dirty = dirty.expect("a loop that rewinds has its mark");
            self.ec(&format!("store i8 0, ptr {dirty}"));
            self.code_buf.push_str(&tail);
            // 積まなかった反復は巻き戻さない（何も積まれていない・3-14 の ⅳ）
            let (b_comp, b_next) = (self.fresh_blk(), self.fresh_blk());
            let (d, pushed) = (self.fresh_reg(), self.fresh_reg());
            self.ec(&format!("{d} = load i8, ptr {dirty}"));
            self.ec(&format!("{pushed} = icmp ne i8 {d}, 0"));
            self.br_cond(&pushed, &b_comp, &b_next);
            self.start_block(&b_comp);
            self.ec(&format!("store i8 0, ptr {dirty}"));
            let n = live.len();
            let (ins, outs) = if n == 0 {
                ("null".to_string(), "null".to_string())
            } else {
                let ins = format!("%_lin{}", self.reg);
                let outs = format!("%_lout{}", self.reg);
                self.reg += 1;
                self.ea(&format!("{ins} = alloca [{n} x i64], align 8"));
                self.ea(&format!("{outs} = alloca [{n} x i64], align 8"));
                for (i, p) in live.iter().enumerate() {
                    let v = self.fresh_reg();
                    let slot = self.fresh_reg();
                    self.ec(&format!("{v} = load i64, ptr {p}"));
                    self.ec(&format!("{slot} = getelementptr inbounds [{n} x i64], ptr {ins}, i32 0, i32 {i}"));
                    self.ec(&format!("store i64 {v}, ptr {slot}"));
                }
                (ins, outs)
            };
            // 遅らせて取ったループは領域を読む（フラグが立っていれば、積む箇所の前で取ってある）
            let save = match (&save, &lazy_slot) {
                (Some(s), _) => s.clone(),
                (None, Some(slot)) => {
                    let s = self.fresh_reg();
                    self.ec(&format!("{s} = load volatile i64, ptr {slot}, align 8"));
                    s
                }
                (None, None) => unreachable!("an eager loop has its save point"),
            };
            self.call_cb(CB_COMPACT_MANY, &[
                format!("ptr {ins}"), format!("i32 {n}"), format!("i64 {save}"), format!("ptr {outs}"),
            ]);
            for (i, p) in live.iter().enumerate() {
                let slot = self.fresh_reg();
                let v = self.fresh_reg();
                self.ec(&format!("{slot} = getelementptr inbounds [{n} x i64], ptr {outs}, i32 0, i32 {i}"));
                self.ec(&format!("{v} = load i64, ptr {slot}"));
                self.ec(&format!("store i64 {v}, ptr {p}"));
            }
            self.br(&b_next);
            self.start_block(&b_next);
        } else if dirty.is_some() {
            // 反復ごとに巻き戻さないループ: 本体に出したフラグと遅らせた保存点の行は要らない（場所を -1 にもしていない）
            let tail = self.code_buf.split_off(marks_from);
            self.code_buf.extend(tail.split_inclusive('\n').filter(|l| !l.trim_end().ends_with(tag.as_str())));
        }
        self.br(header);
    }

    /// 属性の値を読む（複合代入の左辺）。`trait_name` があれば `obj::Trait.attr`（VM の `GetTraitAttr`）。
    fn emit_attr_load(&mut self, oh: &str, trait_name: Option<&str>, attr: &str) -> String {
        match trait_name {
            None => self.emit_attr_read(oh, attr, None).0,
            Some(t) => {
                let ptr = self.str_const(attr.as_bytes());
                let len = attr.len() as i32;
                let tptr = self.str_const(t.as_bytes());
                let tlen = t.len() as i32;
                self.call_cb(CB_GET_TRAIT_ATTR, &[format!("i64 {oh}"), tptr, format!("i32 {tlen}"), ptr, format!("i32 {len}")])
            }
        }
    }

    /// 属性へ書く（VM の `SetAttr` / `SetTraitAttr` と同じ入口・1-4）。
    fn emit_attr_store(&mut self, oh: &str, trait_name: Option<&str>, attr: &str, vh: &str) {
        match trait_name {
            None => self.emit_attr_assign(oh, attr, vh),
            Some(t) => {
                let ptr = self.str_const(attr.as_bytes());
                let len = attr.len() as i32;
                let tptr = self.str_const(t.as_bytes());
                let tlen = t.len() as i32;
                self.call_cb(CB_ASSIGN_TRAIT_ATTR, &[
                    format!("i64 {oh}"), tptr, format!("i32 {tlen}"), ptr, format!("i32 {len}"), format!("i64 {vh}"),
                ]);
            }
        }
    }

    // ── Emit a complete function into fn_defs ─────────────────────────────────

}

/// `for` の見出しの領域 `slot`（[`GenCtx::new_loop_fuse_slot`]）と対の、反復で積んだかのフラグの名前（3-14 の ⅵ）。
///
/// 例: `fuse_dirty("%_itsave20")` → `"%_itsave20d"`
pub(super) fn fuse_dirty(slot: &str) -> String {
    format!("{slot}d")
}

/// `block:` 文の本体 `body` に、その文を抜ける `block_return` があるか（中の `block:` 文・ブロック式の `block_return` は、そちらを抜ける）。
fn block_returns_from(body: &[Stmt]) -> bool {
    use crate::stmt_walk::StmtPart;
    body.iter().any(|s| match s {
        Stmt::BlockReturn(..) => true,
        Stmt::Block(_) => false,
        s => {
            let mut found = false;
            crate::stmt_walk::each_subpart(s, &mut |part| {
                if let StmtPart::Control(b) = part {
                    found |= block_returns_from(b);
                }
            });
            found
        }
    })
}

/// 属性の代入先を `(オブジェクト, trait 名, 属性名)` に分ける。
/// ⚠ ほかの形は `stmt_eligible` が弾いているので来ない（来たら生成を誤るより止める）。
/// `range(..)` の呼び出しなら、その位置引数（1〜3 個）。呼び先が組み込みの range かは呼ぶ側が `plain_builtin` で見る。
fn range_call_args(iter: &Expr) -> Option<Vec<&Expr>> {
    let Expr::Call { func, args, .. } = iter else { return None };
    if ident_name(func) != Some("range") || args.is_empty() || args.len() > 3 {
        return None;
    }
    args.iter()
        .map(|a| match a {
            crate::ast::CallArg::Positional(e) => Some(e),
            _ => None,
        })
        .collect()
}

/// `range_call_args` が `Some` のときの呼び先（`range` の識別子）。
fn range_callee(iter: &Expr) -> &Expr {
    match iter {
        Expr::Call { func, .. } => func,
        other => other,
    }
}

/// カウンタのループにできるなら刻み: 引数が全部 `int` で、刻みが無い（1）か 0 でない int のリテラル（`-1` を含む）。
/// 刻みが変数のときは符号と 0 の検査が実行時に要るので載せない（従来の経路で range が確かめる）。
fn range_counter_step(evaled: &[(String, Ty)], rargs: Vec<&Expr>) -> Option<i64> {
    if evaled.iter().any(|(_, t)| *t != Ty::Int) {
        return None;
    }
    if rargs.len() < 3 {
        return Some(1);
    }
    let step = match rargs[2] {
        Expr::Int(n) => *n,
        Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand } => match operand.as_ref() {
            Expr::Int(n) => -*n,
            _ => return None,
        },
        _ => return None,
    };
    (step != 0).then_some(step)
}

fn attr_target(target: &Expr) -> (&Expr, Option<&str>, &str) {
    match target {
        Expr::Attr { object, attr, .. } => (object, None, attr),
        Expr::TraitAccess { object, trait_name, attr } => (object, Some(trait_name), attr),
        other => unreachable!("attribute assignment target must be checked by stmt_eligible: {other:?}"),
    }
}

/// 数の変数の、分解の指定の 1 字（`CB_UNPACK`）。
fn num_spec(t: Ty) -> u8 {
    if t == Ty::Float { b'd' } else { b'i' }
}

/// [`GenCtx::checked_num_ty`] が見つけた、確かめてから読むフィールド（7-17 ②）: レシーバ（ローカル変数 `name`・入れ子なら
/// 属性 `attr`）、レシーバのクラス、フィールドの位置（初期化のフラグの番号）。
struct CheckedRead<'e> {
    recv: &'e Expr,
    name: String,
    attr: Option<String>,
    class: String,
    idx: usize,
}

/// [`GenCtx::emit_checked_nested_assign`] が確かめるポインタ: レシーバ（ローカル変数 `name`・入れ子なら属性 `attr`）と、先頭の 8 バイトで
/// 見るフラグ（`mask`: 立っていてはいけない不変のフラグと、立っていなければいけない初期化のフラグ）。
struct CheckedBlock<'e> {
    recv: &'e Expr,
    name: String,
    attr: Option<String>,
    class: String,
    mask: u64,
}

/// ループ変数のブロックの領域を、要素のブロックで始めるフラグ（[`GenCtx::emit_for_next`]・3-1 の ⅱ の ⑤）。
/// 形は `; @for-block <変数の領域> <クラス> <ブロック>`。[`GenCtx::finish_block_cache`] が領域への `store` に替えるか消す。
pub(super) const FOR_BLOCK_MARK: &str = "; @for-block";

/// `for` のループの領域（[`GenCtx::emit_for_begin`]・copy_alloc_speed_plan.md 7-20）: イテレータのハンドル、要素のハンドルの
/// 並びのポインタと個数（1 つずつ取る反復対象なら個数 -1）、次に読む添字。ループ変数をピン留めのスロットで持つループ（3-1 の ⅱ の ⑤）は
/// その領域（`pinned`）。
pub(super) struct ForLoop {
    pub(super) iter_al: String,
    rptr_al: String,
    rlen_al: String,
    ridx_al: String,
    pinned: Option<PinnedLoop>,
}

/// ピン留めのスロットで回るループの領域（[`GenCtx::emit_for_begin`]・3-1 の ⅱ の ⑤）。
///
/// メンバー:
/// - `pay_al`: スロットの値の中の `InstRef` のスロットのポインタの領域（`ptr`・ピン留めの経路に入れなかったら空）
/// - `slot_al`: スロットのハンドルの領域（`i64`）
/// - `class`: 要素を確かめたクラス（ループ変数のブロックの領域のクラスと照らす）
struct PinnedLoop {
    pay_al: String,
    slot_al: String,
    class: String,
    /// 入口のコールバックへ渡した照合のセル（`ptr @_icN`）。反復ごとに要素のブロックのバイト 8〜15 と比べる（3-1 の ⅲ の ④）
    cell: String,
}

/// `e` が `x.属性` なら `x`（3-10 の ⅶ）。
fn attr_parent_expr(e: &Expr) -> Option<&Expr> {
    match e {
        Expr::Attr { object, .. } => Some(object),
        _ => None,
    }
}

impl GenCtx<'_> {
    /// 再代入 `name = value` のハンドルの値を束縛する（open_bugs.md #75・VM の `StoreLocalDeepCopy` と同じ規則）。数・文字列はそのまま。
    /// 新しい値が作りたてのスロット（`head = Node(i, head)`）か代入先の属性の読み（`cur = cur.next`）なら、今の値と照らす `reassign_value`
    /// （`reassign_value`）で、写さずに入れられるものは写さない。ほかは宣言と同じ `bind_decl`（共有していれば写す）。
    pub(super) fn reassign_bind(&mut self, name: &str, ptr: &str, h: &str, vt: Ty, value: &Expr) -> String {
        if vt != Ty::Handle || self.sound_plain(value) || self.plain_seqs.contains(h) {
            return h.to_string();
        }
        let child_of_target = matches!(value, Expr::Attr { object, .. } if ident_name(object) == Some(name))
            // ポインタで持つローカルは変数が 0 でありうるので照らさない。カーソルの外れたときの経路は変数が今の値のハンドルを持つ（3-24 の ⅻ）
            && !self.addr_locals.get(name).is_some_and(|a| a.cursor.is_none());
        if self.fresh_regs.contains(h) || child_of_target {
            let old = self.fresh_reg();
            self.ec(&format!("{old} = load i64, ptr {ptr}"));
            return self.call_cb(CB_REASSIGN_VALUE, &[format!("i64 {h}"), format!("i64 {old}")]);
        }
        self.bind_decl(h, vt, true, value)
    }
}
