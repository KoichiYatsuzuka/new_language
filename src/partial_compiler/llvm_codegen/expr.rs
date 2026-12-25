// llvm_codegen/expr.rs — 式の LLVM IR 生成: gen_expr とその補助(二項演算・特殊化・高速呼び出し引数・呼び出し生成)。

use crate::ast::{BinOp, CallArg, ConstLit, Expr, MatchPattern, Resolution, UnaryOp};
use super::*;

mod ops;
mod direct_calls;
use direct_calls::PreArgs;
pub(super) mod dispatch;
mod builtins;
mod fields;
mod calls;
mod methods;
mod len_of;

pub(super) use self::fields::*;
pub(super) use self::calls::*;
pub(super) use self::ops::{ConcatParts, PartLen};

impl<'a> GenCtx<'a> {
    /// 式の IR を生成し `(値, 型区分)` を返す。
    ///
    /// #16 段階 c-2: 生成結果が `Ty::Handle`（＝型が判らずボックス化ハンドルのまま）に
    /// 落ちた式のうち、AST 型解決層の注釈が具象型を持っているものを集計する。
    /// これが「注釈へ移行すると新たに型特化できる箇所」の実測値になる（`AR_ANNOT_DIFF=1`）。
    /// 評価済みのキーと値（交互に並ぶ）から `dict` のハンドルを作る。`elem` は値の配列の種類（型検査が書いた・数なら詰める・3-3 の ⅳ）。
    pub(super) fn make_dict(&mut self, elem: crate::ast::ListElemKind, vals: &[(String, Ty)]) -> String {
        self.make_dict_taking(elem, vals, None)
    }

    /// [`Self::make_dict`] で、`taken` 番目の値（代入先のフィールドの今の値・`overwritten_args.rs`）と作りたての値（`fresh_regs`・[`Self::spill_args`]
    /// と同じ）は、アリーナのスロットから取り出させる。
    fn make_dict_taking(&mut self, elem: crate::ast::ListElemKind, vals: &[(String, Ty)], taken: Option<usize>) -> String {
        let take = |me: &Self, i: usize, v: &str| taken == Some(i) || me.fresh_regs.contains(v);
        // 値 i を取り出すなら bit 8 + i（下の 8 ビットは値の配列の種類・`ar_make_dict_of`）
        let taken_bits = (0..vals.len() / 2).take(22).filter(|&i| take(self, i, &vals[2 * i + 1].0)).fold(0i32, |m, i| m | 1 << (8 + i));
        let make = |me: &mut Self, k: String, v: String, n: usize| match (elem, taken_bits) {
            (crate::ast::ListElemKind::Val, 0) => me.call_cb(CB_MAKE_DICT, &[k, v, format!("i32 {n}")]),
            (e, bits) => me.call_cb(CB_MAKE_DICT_OF, &[k, v, format!("i32 {n}"), format!("i32 {}", e as i32 | bits)]),
        };
        if vals.is_empty() {
            return make(self, "ptr null".to_string(), "ptr null".to_string(), 0);
        }
        let n = vals.len() / 2;
        let karr = format!("%_dka{}", self.reg); self.reg += 1;
        let varr = format!("%_dva{}", self.reg); self.reg += 1;
        self.ea(&format!("{karr} = alloca [{n} x i64], align 8"));
        self.ea(&format!("{varr} = alloca [{n} x i64], align 8"));
        let mut vhs = Vec::with_capacity(n);
        for (i, kv) in vals.chunks(2).enumerate() {
            let kh = self.to_handle(&kv[0].0, kv[0].1);
            let vh = self.to_handle(&kv[1].0, kv[1].1);
            let kp = self.fresh_reg();
            let vp = self.fresh_reg();
            self.ec(&format!("{kp} = getelementptr inbounds [{n} x i64], ptr {karr}, i32 0, i32 {i}"));
            self.ec(&format!("{vp} = getelementptr inbounds [{n} x i64], ptr {varr}, i32 0, i32 {i}"));
            self.ec(&format!("store i64 {kh}, ptr {kp}"));
            self.ec(&format!("store i64 {vh}, ptr {vp}"));
            vhs.push(vh);
        }
        if !self.py_names.is_empty() {
            self.emit_fresh_mask(&vhs);
        }
        make(self, format!("ptr {karr}"), format!("ptr {varr}"), n)
    }

    pub fn gen_expr(&mut self, expr: &Expr) -> (String, Ty) {
        // 呼んだ関数が失敗したときに足す枠の位置（4-2 の ⅰ・`push_frame_at`）。引数の中の呼び出しを抜けたら戻す
        let out = match expr {
            Expr::Call { span, .. } if span.line > 0 => {
                let prev = self.cur_call_span.replace(span.clone());
                let out = self.gen_expr_inner(expr);
                self.cur_call_span = prev;
                out
            }
            _ => self.gen_expr_inner(expr),
        };
        if out.1 == Ty::Handle && out.0.starts_with('%') && self.python_result(expr) {
            self.fresh_regs.insert(out.0.clone());
        }
        self.note_known_num(expr, &out.0, out.1);
        // #15b の消費者判定: 識別子読みが実際に型を落としているか。
        // 下の `expr_stats` 集計は `annotatable_node_id` でゲートされており、同関数は
        // 識別子系に `None` を返すので構造上ここを数えられない。だから別に数える。
        if ident_name(expr).is_some() {
            let typed = out.1 != Ty::Handle;
            // 型を落とした識別子読みについて「注釈なら答えられたか」を分ける。
            // annot_only > 0 が #15b を消費側へ配線する根拠になる。
            if !typed {
                use crate::type_check::InferredType as IT;
                let annot = annotatable_node_id(expr)
                    .and_then(|nid| self.annotations.resolved_type(nid));
                match annot {
                    // 注釈が int/float ＝ codegen は特化できたはず（#15b で取り込める箇所）。
                    Some(IT::Int) | Some(IT::Float) => self.ident_stats.annot_only += 1,
                    // 注釈が「具象だがハンドル表現が正しい型」＝ 取りこぼしではない。
                    Some(t) if !matches!(t, IT::Unresolved | IT::Any) =>
                        self.ident_stats.annot_boxed += 1,
                    // 注釈が無い or Unresolved/Any ＝ 律速は型検査の解像度。
                    _ => self.ident_stats.annot_none += 1,
                }
            }
            let s = &mut self.ident_stats;
            match expr {
                Expr::Ident { res: Resolution::Local(slot), .. }
                    if matches!(self.locals_by_slot.get(*slot as usize), Some(Some(_))) =>
                {
                    if typed { s.slot_typed += 1 } else { s.slot_handle += 1 }
                }
                _ if self.locals.contains_key(ident_name(expr).unwrap()) => {
                    if typed { s.name_typed += 1 } else { s.name_handle += 1 }
                }
                _ => s.global_ref += 1,
            }
        }
        if out.1 == Ty::Handle {
            if let Some(node_id) = annotatable_node_id(expr) {
                if let Some(t) = self.field_ty_annotated(node_id) {
                    let slot = match expr {
                        Expr::Attr { .. }      => &mut self.expr_stats.attr,
                        Expr::Subscript { .. } => &mut self.expr_stats.subscript,
                        Expr::Call { .. }      => &mut self.expr_stats.call,
                        _                      => &mut self.expr_stats.other,
                    };
                    match t {
                        Ty::Int => slot.int += 1,
                        _       => slot.float += 1,
                    }
                }
            }
        }
        out
    }

    /// `object[index]`（スライスを含む）をボックスで読むコールバックの経路。
    fn emit_subscript_handle(&mut self, object: &Expr, index: &Expr) -> String {
        if let Expr::Slice { begin, end, step } = index {
            let (obj, ot) = self.gen_expr(object);
            let oh = self.to_handle(&obj, ot);
            let args = self.gen_slice_parts([begin, end, step]);
            return self.call_cb(CB_SUBSCRIPT_SLICE, &[vec![format!("i64 {oh}")], args].concat());
        }
        let (obj, ot) = self.gen_expr(object);
        // キーが定数の文字列・生の整数ならボックスを作らない（2-15）
        let lit = matches!(index, Expr::Str(_));
        let idx = (!lit).then(|| self.gen_expr(index));
        let h1 = self.to_handle(&obj, ot);
        if let Some([kind, a, b]) = self.raw_key(index, idx.as_ref().map(|(v, t)| (v.as_str(), *t))) {
            return self.call_cb(CB_SUBSCRIPT_KEY, &[format!("i64 {h1}"), kind, a, b]);
        }
        let (idx, it) = idx.expect("not a literal");
        let h2 = self.to_handle(&idx, it);
        self.call_cb(CB_SUBSCRIPT, &[format!("i64 {h1}"), format!("i64 {h2}")])
    }

    /// CPython のオブジェクトから読んだ値 `h` を宣言の型と照合した値（`CB_CHECK_PY_ATTR`・合わなければ例外）。`attr` は属性の名前で、
    /// 要素（添字・`for`）なら空。
    pub(super) fn emit_check_python(&mut self, h: &str, attr: &str, declared: &str) -> String {
        let info = format!("{attr}\x1f{declared}");
        let ptr = self.str_const(info.as_bytes());
        self.call_cb(CB_CHECK_PY_ATTR, &[format!("i64 {h}"), ptr, format!("i32 {}", info.len())])
    }

    fn gen_expr_inner(&mut self, expr: &Expr) -> (String, Ty) {
        match expr {
            Expr::Int(n)    => (format!("{n}"), Ty::Int),
            Expr::Float(f)  => (fmt_float(*f), Ty::Float),
            Expr::Bool(b)   => (if *b { "1" } else { "2" }.to_string(), Ty::Handle), // TL_TRUE / TL_FALSE
            Expr::None      => ("0".to_string(), Ty::Handle),
            Expr::Str(s) => {
                // VM の定数表と同じく、箇所ごとに 1 回だけ作って使い回す（11-2・D-12）
                let bytes = s.as_bytes();
                let ptr   = self.str_const(bytes);
                let len   = bytes.len() as i32;
                let cell  = self.ic_cell();
                let r = self.call_cb(CB_MAKE_STR_IC, &[cell, ptr, format!("i32 {len}")]);
                (r, Ty::Handle)
            }

            // 最上位の `const` の数・真偽値（speed_plan.md 2-14。型検査が読みのノードに値を書く）
            Expr::Ident { konst, .. } if konst.get().is_some() => match konst.get() {
                Some(ConstLit::Int(n)) => (format!("{n}"), Ty::Int),
                Some(ConstLit::Float(f)) => (fmt_float(f), Ty::Float),
                Some(ConstLit::Bool(b)) => (if b { "1" } else { "2" }.to_string(), Ty::Handle),
                None => unreachable!("guarded"),
            },

            e if ident_name(e).is_some() => {
                let name = ident_name(e).unwrap();
                // ポインタで持つ `str` のローカル（3-13 の ⅰ）を値として読む（`return s`・安全網）: ハンドルにする
                if let Some(h) = self.str_local_handle(e) {
                    return (h, Ty::Handle);
                }
                // `str` のフィールドの値の束縛（3-24 の ⅹⅲ）を値として読む（安全網）: ハンドルにする
                if let Some(h) = self.str_view_handle(e) {
                    return (h, Ty::Handle);
                }
                // タグ付きのスロットの値の束縛（3-27 の ⅲ）を値として読む（安全網）: ハンドルにする
                if let Some(h) = self.tagged_view_handle(e) {
                    return (h, Ty::Handle);
                }
                // 文字の見るだけの値（3-13 の ⅳ）を値として読む（安全網）: 文字列を作る
                if let Some(h) = self.char_view_handle(e) {
                    return (h, Ty::Handle);
                }
                // ポインタで持つ数の `list`（3-11 の ⅰ）を上の形のほかで読む（`return xs`・安全網）: ハンドルにする
                if let Some(l) = self.addr_list_of(e) {
                    return (self.addr_list_handle(&l), Ty::Handle);
                }
                // ポインタで持つ `dict` / `set`（3-27 の ⅴ）を上の形のほかで読む（`return d`・安全網）: ハンドルにする
                if let Some(h) = self.owned_dict_handle(e) {
                    return (h, Ty::Handle);
                }
                // 要素ごとの変数で持つ数の `tuple` のローカル（3-27 の ⅵ）を上の形のほかで読む（安全網）: 組を作る
                if let Some(h) = self.tuple_local_handle(e) {
                    return (h, Ty::Handle);
                }
                // ポインタで持つローカル（3-10 の ⅱ）を `p.f` のほかの形で読む（安全網）: ハンドルにする
                if let Some(al) = self.addr_local_of(e) {
                    return (self.addr_local_handle(&al), Ty::Handle);
                }
                // ポインタで受け取る仮引数（3-10 の ⅵ）も同じ（ハンドルが 0 でありうる）
                if let Some(h) = self.addr_param_handle(name) {
                    return (h, Ty::Handle);
                }
                // 入れ子の関数へ渡すセルのポインタ（`lift::capture_ident`・full_compile_plan.md 5-5）
                if let Some(cell) = name.strip_prefix('&') {
                    return (self.cell_bits(cell), Ty::Handle);
                }
                // 捕まえた変数・`static mut`（`cells.rs`・同）
                if self.cells.contains_key(name) {
                    let name = name.to_string();
                    return match self.global_num_ty(e) {
                        Some(t) => self.emit_get_global_num(&name, t),
                        None => (self.emit_get_global(&name), Ty::Handle),
                    };
                }
                // 解決済みローカル参照は slot 索引で引く（#11 R2-a′）。
                // **slot 表に載っているときだけ**この経路に入る。未登録なら以降の
                // 従来分岐（名前引き → module_fn → グローバル）へそのまま落とす。
                if let Expr::Ident { res: Resolution::Local(slot), .. } = e {
                    if matches!(self.locals_by_slot.get(*slot as usize), Some(Some(_))) {
                        let slot = *slot;
                        return self.load_var_by_slot(slot, "");
                    }
                }
                if self.locals.contains_key(name) {
                    self.load_var(name)
                } else if self.module_fns.contains(name) {
                    // Intra-module fn reference: fetch as global
                    (self.emit_get_global(name), Ty::Handle)
                } else {
                    // `_fast` 生成中に、平坦化したパラメータの値そのものを要求された。
                    // このまま出すと「存在しないグローバル」を引く不正コードになるので
                    // 変種を破棄する（`typed_failed` と同じ扱い）。
                    if self.fast_mode && self.fast_flattened.contains(name) {
                        self.fast_failed = true;
                    }
                    // 静的な型が数の大域はボックスなしで読む（speed_plan.md 2-14）
                    if let Some(t) = self.global_num_ty(e) {
                        let name = name.to_string();
                        return self.emit_get_global_num(&name, t);
                    }
                    let h = self.emit_get_global(name);
                    // Python のオブジェクトは、読んだスロットから取り出して渡す（CPython の参照が変数と渡す分だけになる・5-4）
                    if self.python_global(e) {
                        self.fresh_regs.insert(h.clone());
                    }
                    (h, Ty::Handle)
                }
            }

            Expr::BinOp { op, left, right, .. } => self.gen_binop(expr, op, left, right),

            // `not` は必ず bool を返す（インタープリタも `!is_truthy`）ので、結果は `i1` のまま（4-3）。
            // `bool` / `int` / `float` は命令だけで、ほかは `CB_IS_TRUTHY`（`CB_UNOP` と同じ真偽の規則）で判定する。
            // ⚠ 以前は `CB_UNOP` を呼んで結果をハンドルで返し、`if not x:` はそれをまた `CB_IS_TRUTHY` で開けていた。
            Expr::UnaryOp { op: UnaryOp::Not, operand } => {
                let c = self.gen_cond(operand);
                let r = self.fresh_reg();
                self.ec(&format!("{r} = xor i1 {c}, true"));
                (r, Ty::Bool)
            }

            Expr::UnaryOp { op, operand } => {
                // クラスの `__neg__` / `__invert__`（3-24 の ⅹⅸ）
                if let Some(r) = self.emit_unary_operator_call(op, operand, Some(expr as *const Expr as usize)) {
                    return r;
                }
                let op_code = match op { UnaryOp::Neg => 0i32, UnaryOp::Not => 1, UnaryOp::BitNot => 2 };
                let (v, vt) = self.gen_expr(operand);
                // 数の `-x` / `~n` は命令 1 つ（speed_plan.md 2-14）。`int` の `-i64::MIN` は `OverflowError`（open_bugs.md の #22）
                let (v, vt) = self.unbox_num(&v, vt);
                if let (UnaryOp::Neg, Ty::Int) = (op, vt) {
                    return (self.emit_checked_int("ssub", "0", &v, 6), Ty::Int);
                }
                let native = match (op, vt) {
                    (UnaryOp::Neg, Ty::Float) => Some((format!("fneg double {v}"), Ty::Float)),
                    (UnaryOp::BitNot, Ty::Int) => Some((format!("xor i64 {v}, -1"), Ty::Int)),
                    _ => None,
                };
                if let Some((ins, t)) = native {
                    let r = self.fresh_reg();
                    self.ec(&format!("{r} = {ins}"));
                    return (r, t);
                }
                let h = self.to_handle(&v, vt);
                let r = self.call_cb(CB_UNOP, &[format!("i32 {op_code}"), format!("i64 {h}")]);
                (r, Ty::Handle)
            }

            Expr::Call { func, args, node_id, span, .. } => {
                // 呼び先へ直接呼ぶ関数・クラス・バインドメソッドの名前（3-27 の ⅶ・`fn_aliases.rs`）
                if let Some(t) = self.fn_alias_target(func) {
                    return self.gen_call_expr(&t, args, CallSite { node_id: *node_id, span, written: args.len() });
                }
                // ポインタで持つ数の `list` の `append`（3-11 の ⅰ）
                if let Some(r) = self.gen_addr_list_append(func, args) {
                    return (r, Ty::Handle);
                }
                // ポインタで持つ `set` の `add`（3-27 の ⅴ）
                if let Some(r) = self.gen_owned_set_add(func, args) {
                    return (r, Ty::Handle);
                }
                // 持ち上げた入れ子の `fn`（2-24）: 捕まえた名前を引数に足して直接呼ぶ
                if let Some((symbol, captures)) = self.lifted_call(func) {
                    let (f, all) = super::lift::lifted_call_parts(&symbol, &captures, args);
                    return self.gen_call_expr(&f, &all, CallSite { node_id: *node_id, span, written: all.len() });
                }
                // 引数の静的な型で 1 つに決まるオーバーロード（`overloads.rs`・open_bugs.md の #3）と、`twice[int](..)` / `Box[int](..)`
                // （展開が具体化を宣言した名前・open_bugs.md の #11）は、その名前を呼ぶ
                if let Some(f) = self.static_overload_fn(func, args).or_else(|| template_instance_expr(func)) {
                    return self.gen_call_expr(&f, args, CallSite { node_id: *node_id, span, written: args.len() });
                }
                self.gen_call_expr(func, args, CallSite { node_id: *node_id, span, written: args.len() })
            }

            Expr::Attr { object, attr, node_id, .. } => {
                // このモジュールの enum のメンバー（2-16）
                if let Some(r) = self.emit_enum_member(object, attr) {
                    return (r, Ty::Handle);
                }
                // CPython のオブジェクトから読む属性: ボックスのまま読んで宣言の型と照合する（VM の `CheckPyAttr`・open_bugs.md の #21）。
                // ⚠ 数として直接読む経路（宣言の型が `int` でも値は 64 bit に入らない Python の int でありうる）は使わない
                if let Some(declared) = self.annotations.py_read(*node_id).map(|d| d.to_string()) {
                    let (obj, ot) = self.gen_expr(object);
                    let h = self.to_handle(&obj, ot);
                    let (v, _) = self.emit_attr_read(&h, attr, None);
                    return (self.emit_check_python(&v, attr, &declared), Ty::Handle);
                }
                // ポインタで呼ぶ変種の本体の `self.f`（`mut self` をポインタで受けた・7-14）: 検査なしで読む
                if self.blk_self.is_some() && ident_name(object) == Some("self") {
                    return self.emit_blk_self_read(attr);
                }
                // 同じく `self.c.f`（`c` は子のインスタンスのスロット・3-1 の ⅵ の ④）: 子のポインタをスロットから読み、検査なしで読む
                if let Some(c) = self.blk_self_child(object) {
                    return self.emit_blk_child_read(c, attr);
                }
                // Fast path: check preread_fields using the full dotted path.
                // Covers class params ("self.x", "p.x"), flat list loop vars ("item.v"),
                // and nested flat fields ("item.start.x").
                if let Some(path) = preread_path(expr) {
                    if let Some((al_ptr, ty)) = self.preread_fields.get(&path).cloned() {
                        let r = self.fresh_reg();
                        self.ec(&format!("{r} = load {}, ptr {al_ptr}", llvm_ty(ty)));
                        return (r, ty);
                    }
                }
                // Also check single-level preread for "self.attr" and param class attrs.
                let preread_key = match object.as_ref() {
                    e if ident_name(e) == Some("self") && self.current_class.is_some() => {
                        Some(format!("self.{attr}"))
                    }
                    e if ident_name(e).is_some_and(|n| self.param_classes.contains_key(n)) => {
                        Some(format!("{}.{attr}", ident_name(e).unwrap()))
                    }
                    _ => None,
                };
                if let Some(key) = preread_key {
                    if let Some((al_ptr, ty)) = self.preread_fields.get(&key).cloned() {
                        let r = self.fresh_reg();
                        self.ec(&format!("{r} = load {}, ptr {al_ptr}", llvm_ty(ty)));
                        return (r, ty);
                    }
                }

                // Callback path: typed single-callback read for known typed fields, a handle otherwise —
                // both with a per-site inline cache shared with the VM's `GetAttr` (2-2).
                let known_ty = self.field_ty_resolved(object, attr, *node_id);
                // ポインタで持つローカルの数のフィールド（3-10 の ⅱ）
                if let Some(r) = self.emit_addr_local_read(object, attr, known_ty) {
                    return r;
                }
                // タグ付きのスロットの値の束縛の数のフィールド（3-27 の ⅲ）
                if let Some(r) = self.emit_tagged_view_read(object, attr, known_ty) {
                    return r;
                }
                // ポインタで持つローカルの子の数のフィールド `p.c.f`（3-10 の ⅵ）
                if let Some(r) = self.emit_addr_local_child_read(object, attr, known_ty) {
                    return r;
                }
                if let Some(r) = self.emit_addr_param_child_read(object, attr, known_ty) {
                    return r;
                }
                // ポインタで受け取る `mut` 仮引数の数のフィールド（3-10 の ⅶ）
                if let Some(r) = self.emit_addr_param_read(object, attr, known_ty) {
                    return r;
                }
                if let Some(r) = self.emit_nested_field_read(object, attr, known_ty) {
                    return r;
                }
                // インスタンスの配列のスロットの要素の数のフィールド `x.f[i].a`（3-11 の ⅴ）
                if let Some(r) = self.gen_slot_elem_read(object, attr, known_ty) {
                    return r;
                }
                let (obj, ot) = self.gen_expr(object);
                let h = self.to_handle(&obj, ot);
                self.emit_field_read(object, &h, attr, known_ty)
            }

            // `obj::Trait.attr`: VM の `GetTraitAttr` と同じ `trait_access_evaled`（1-4）。
            // 以前は `CB_GET_ATTR` に `"Trait::attr"` という名前を渡していた。
            Expr::TraitAccess { object, trait_name, attr } => {
                let (obj, ot) = self.gen_expr(object);
                let h    = self.to_handle(&obj, ot);
                let tptr = self.str_const(trait_name.as_bytes());
                let tlen = trait_name.len() as i32;
                let ptr  = self.str_const(attr.as_bytes());
                let len  = attr.len() as i32;
                let r    = self.call_cb(CB_GET_TRAIT_ATTR, &[
                    format!("i64 {h}"), tptr, format!("i32 {tlen}"), ptr, format!("i32 {len}"),
                ]);
                (r, Ty::Handle)
            }

            Expr::Subscript { object, index, node_id, .. } => {
                // CPython のオブジェクトの要素（`py_list` / `py_dict` の `pl[i]`）: ボックスのまま読んで宣言の型と照合する（VM の
                // `CheckPyRead`・5-4）。⚠ 以前は照合せず、Python が後から入れた別の型の値が、宣言の型の値として流れた
                if let Some(declared) = self.annotations.py_read(*node_id).map(|d| d.to_string()) {
                    let v = self.emit_subscript_handle(object, index);
                    return (self.emit_check_python(&v, "", &declared), Ty::Handle);
                }
                // ポインタで持つ数の `list`（3-11 の ⅰ）
                if let Some(r) = self.gen_addr_list_get(expr) {
                    return r;
                }
                // ポインタで持つ `dict`（3-27 の ⅴ）
                if let Some(r) = self.gen_owned_dict_get(expr) {
                    return r;
                }
                // 要素ごとの変数で持つ数の `tuple` の `t[c]`（3-27 の ⅵ）
                if let Some(r) = self.gen_tuple_local_get(expr) {
                    return r;
                }
                // 中身をポインタで読む `bytes` の `b[i]`（3-27 の ⅵ）
                if let Some(r) = self.gen_bytes_view_get(expr) {
                    return r;
                }
                // ポインタで持つ `str` のローカルの `s[i]`（3-3 の ⅵ）
                if let Some(r) = self.gen_str_slot_index(expr) {
                    return r;
                }
                // 数の `list` のスロット（3-11 の ⅳ）
                if let Some(r) = self.gen_slot_list_get(expr) {
                    return r;
                }
                // 要素が数と分かっているならボックスを作らずに読む（2-10）
                if let Some(r) = self.emit_subscript_num(expr) {
                    return r;
                }
                (self.emit_subscript_handle(object, index), Ty::Handle)
            }

            // `x is T`: 真偽をボックスで受けない（2-11）
            Expr::IsType { expr, negated, type_name, .. } => {
                // 対象がクラスの決まる仮引数で、答えが名前だけで決まるなら比べない（object_memory_plan.md 3-4 の ⅲ）
                if let Some(b) = self.static_is_type(expr, type_name) {
                    return (if b != *negated { "true" } else { "false" }.to_string(), Ty::Bool);
                }
                // カーソル（3-24 の ⅻ）とフィールドの値の束縛（3-24 の ⅹⅲ）の `x is None` / `x is C` / `x is str`（`field_views.rs`）
                if let Some(r) = self.gen_view_is_type(expr, type_name, *negated) {
                    return r;
                }
                // タグ付きのスロットの `r.f is T`（3-27 の ⅱ・`type_tests.rs`）
                let r = match self.gen_tagged_is_type(expr, type_name) {
                    Some(r) => r,
                    None => {
                        let (v, vt) = self.gen_expr(expr);
                        let h = self.to_handle(&v, vt);
                        self.emit_is_type(&h, type_name)
                    }
                };
                if *negated {
                    let nr = self.fresh_reg();
                    self.ec(&format!("{nr} = xor i1 {r}, true"));
                    (nr, Ty::Bool)
                } else {
                    (r, Ty::Bool)
                }
            }

            Expr::List(items, _) | Expr::Tuple(items) | Expr::Set(items) => {
                // ⚠ `*other` は `expr_eligible` が弾いているのでここには来ない。来たら黙って落とさず panic させる
                let items: Vec<&Expr> = items
                    .iter()
                    .map(|e| match e {
                        crate::ast::SeqEntry::Item(e) => e,
                        _ => unreachable!("`*` を含む列リテラルはネイティブ非適格（expr_eligible）"),
                    })
                    .collect();
                let (kind, elem) = match expr {
                    Expr::List(_, elem_kind) => (0, elem_kind.get()),
                    Expr::Tuple(_) => (1, crate::ast::ListElemKind::Val),
                    _ => (2, crate::ast::ListElemKind::Val),
                };
                (self.gen_seq_literal(kind, elem, &items), Ty::Handle)
            }

            Expr::Dict(pairs, elem) => {
                // ⚠ `**other` は `expr_eligible` が弾いているのでここには来ない。
                //   来たら黙って落とさず panic させる（silent drop を作らない）。
                let pairs: Vec<(&Expr, &Expr)> = pairs
                    .iter()
                    .map(|e| match e {
                        crate::ast::DictEntry::Pair(k, v) => (k, v),
                        crate::ast::DictEntry::Spread(_) => unreachable!(
                            "`**` を含む辞書リテラルはネイティブ非適格（expr_eligible）"
                        ),
                    })
                    .collect();
                // キーと値を交互に評価する（VM と同じ順）
                let parts: Vec<&Expr> = pairs.iter().flat_map(|(k, v)| [*k, *v]).collect();
                let vals: Vec<(String, Ty)> = parts.iter().map(|e| self.gen_expr(e)).collect();
                let taken = self.mark_overwritten_item(&parts, &vals).map(|i| i / 2);
                (self.make_dict_taking(elem.get(), &vals, taken), Ty::Handle)
            }

            // 具体化を値として読む（`let make = Box[int]`）: 展開が宣言した名前（VM の `compile_expr` と同じ・open_bugs.md の #11）。
            // ⚠ 以前は `base`（テンプレートそのもの）を読み、型引数を黙って捨てていた。`base` が識別子でない形は `expr_eligible` が外す
            Expr::TemplateInstantiate { .. } => match template_instance_expr(expr) {
                Some(inst) => self.gen_expr(&inst),
                None => unreachable!("expr_eligible keeps only `Name[..]`"),
            },

            // ── Control-flow expressions ──────────────────────────────────────

            Expr::Block { stmts, return_type, .. } => {
                let result_al = format!("%_blk_res{}", self.blk);
                self.blk += 1;
                let result_ty = self.block_result_ty(return_type.as_deref(), &[stmts], true);
                self.alloca_block_result(&result_al, result_ty);
                let exit_lbl = self.fresh_blk();
                self.block_stack.push(BlockCtx { try_depth: self.try_stack.len(), result_al: result_al.clone(), result_ty, exit_label: exit_lbl.clone(), list_al: None, iter_depth: self.iter_scopes.len(), owned_depth: self.owned_scopes.len() });
                self.gen_stmts(stmts);
                self.block_stack.pop();
                self.br(&exit_lbl);
                self.start_block(&exit_lbl);
                let r = self.fresh_reg();
                self.ec(&format!("{r} = load {}, ptr {result_al}", llvm_ty(result_ty)));
                (r, result_ty)
            }

            Expr::IfExpr { branches, else_body, return_type, .. } => {
                let result_al = format!("%_if_res{}", self.blk);
                self.blk += 1;
                let mut bodies: Vec<&[crate::ast::Stmt]> = branches.iter().map(|(_, b)| b.as_slice()).collect();
                bodies.extend(else_body.iter().map(|b| b.as_slice()));
                let result_ty = self.block_result_ty(return_type.as_deref(), &bodies, else_body.is_some());
                self.alloca_block_result(&result_al, result_ty);
                let merge = self.fresh_blk();
                self.block_stack.push(BlockCtx { try_depth: self.try_stack.len(), result_al: result_al.clone(), result_ty, exit_label: merge.clone(), list_al: None, iter_depth: self.iter_scopes.len(), owned_depth: self.owned_scopes.len() });
                for (cond, body) in branches {
                    let then_blk = self.fresh_blk();
                    let next_blk = self.fresh_blk();
                    let cc = self.gen_cond(cond);
                    self.br_cond(&cc, &then_blk, &next_blk);
                    self.start_block(&then_blk);
                    self.gen_stmts(body);
                    self.br(&merge);
                    self.start_block(&next_blk);
                }
                if let Some(else_stmts) = else_body {
                    self.gen_stmts(else_stmts);
                }
                self.br(&merge);
                self.block_stack.pop();
                self.start_block(&merge);
                let r = self.fresh_reg();
                self.ec(&format!("{r} = load {}, ptr {result_al}", llvm_ty(result_ty)));
                (r, result_ty)
            }

            // ⚠ 多ターゲット（`for k, v in ...`）はネイティブ非適格にしてある
            //   （`expr_eligible` 側）。ここでは先頭 1 つだけを見る。
            Expr::ForExpr { targets, iter, body, elem_kind, .. } => {
                // Accumulator list (for loop_yield) or result slot (for block_return)
                let result_al = format!("%_for_res{}", self.blk);
                self.blk += 1;
                self.alloca_buf.push_str(&format!("  {result_al} = alloca i64, align 8\n"));
                self.ec(&format!("store i64 0, ptr {result_al}"));
                let has_yield = body_has_loop_yield(body);
                let list_al = if has_yield {
                    let la = format!("%_for_list{}", self.blk);
                    self.blk += 1;
                    self.declared_log.push(la.clone());
                    self.alloca_buf.push_str(&format!("  {la} = alloca i64, align 8\n"));
                    // 型検査が書いた配列の種類で作る（3-1 の ⅲ の ②・VM の `BuildEmptyListOf` と同じ）
                    let empty = self.empty_list_of(elem_kind.get());
                    self.ec(&format!("store i64 {empty}, ptr {la}"));
                    Some(la)
                } else { None };

                let exit_blk = self.fresh_blk();
                let loop_blk = self.fresh_blk();
                // 文の `for` と同じ経路（range のカウンタ・数の配列・ハンドルの配列）で回す（2-10）
                let ctx = BlockCtx {
                    try_depth: self.try_stack.len(), result_al: result_al.clone(), result_ty: Ty::Handle, exit_label: exit_blk.clone(), list_al: list_al.clone(),
                    iter_depth: 0, owned_depth: 0,
                };
                self.gen_for_loop(targets, iter, body, &loop_blk, &exit_blk, Some(ctx));
                // Return list if loop_yield was used, else result slot
                let r = self.fresh_reg();
                if let Some(la) = &list_al {
                    self.ec(&format!("{r} = load i64, ptr {la}"));
                } else {
                    self.ec(&format!("{r} = load i64, ptr {result_al}"));
                }
                (r, Ty::Handle)
            }

            Expr::WhileExpr { cond, body, .. } => {
                let result_al = format!("%_whl_res{}", self.blk);
                self.blk += 1;
                self.alloca_buf.push_str(&format!("  {result_al} = alloca i64, align 8\n"));
                self.ec(&format!("store i64 0, ptr {result_al}"));
                let has_yield = body_has_loop_yield(body);
                let list_al = if has_yield {
                    let la = format!("%_whl_list{}", self.blk);
                    self.blk += 1;
                    self.declared_log.push(la.clone());
                    self.alloca_buf.push_str(&format!("  {la} = alloca i64, align 8\n"));
                    let empty = self.call_cb(CB_MAKE_LIST, &["ptr null".to_string(), "i32 0".to_string()]);
                    self.ec(&format!("store i64 {empty}, ptr {la}"));
                    Some(la)
                } else { None };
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
                self.block_stack.push(BlockCtx {
                    try_depth: self.try_stack.len(), result_al: result_al.clone(), result_ty: Ty::Handle, exit_label: exit_blk.clone(), list_al: list_al.clone(),
                    iter_depth: self.iter_scopes.len(), owned_depth: self.owned_scopes.len(),
                });
                self.loop_lazy = lazy;
                self.gen_loop_body(body, &cond_blk, &exit_blk, pre_pos, &mut |_| {}, |_| {});
                self.block_stack.pop();
                self.start_block(&exit_blk);
                let r = self.fresh_reg();
                if let Some(la) = &list_al {
                    self.ec(&format!("{r} = load i64, ptr {la}"));
                } else {
                    self.ec(&format!("{r} = load i64, ptr {result_al}"));
                }
                (r, Ty::Handle)
            }

            Expr::MatchExpr { subject, arms, return_type, .. } => {
                let result_al = format!("%_mtch_res{}", self.blk);
                self.blk += 1;
                let bodies: Vec<&[crate::ast::Stmt]> = arms.iter().map(|a| a.body.as_slice()).collect();
                let has_default = arms.last().is_some_and(|a| matches!(&a.pattern, MatchPattern::Case(e) if ident_name(e) == Some("_")));
                let result_ty = self.block_result_ty(return_type.as_deref(), &bodies, has_default);
                self.alloca_block_result(&result_al, result_ty);
                let merge = self.fresh_blk();
                let subj = self.begin_match(subject, arms);
                self.block_stack.push(BlockCtx { try_depth: self.try_stack.len(), result_al: result_al.clone(), result_ty, exit_label: merge.clone(), list_al: None, iter_depth: self.iter_scopes.len(), owned_depth: self.owned_scopes.len() });
                for (i, arm) in arms.iter().enumerate() {
                    let is_last = i == arms.len() - 1;
                    let body_blk = self.fresh_blk();
                    let next_blk = if is_last { merge.clone() } else { self.fresh_blk() };
                    self.emit_match_arm(&subj, &arm.pattern, &body_blk, &next_blk);
                    self.start_block(&body_blk);
                    self.gen_stmts(&arm.body);
                    self.br(&merge);
                    if !is_last { self.start_block(&next_blk); }
                }
                self.block_stack.pop();
                self.start_block(&merge);
                let r = self.fresh_reg();
                self.ec(&format!("{r} = load {}, ptr {result_al}", llvm_ty(result_ty)));
                (r, result_ty)
            }

            // `expr_eligible` が外す形。⚠ 以前は黙って `None` にしていて、複素数のリテラルが `None` になった（full_compile_plan.md 2-2）
            other => unreachable!("expr_eligible keeps this expression in the VM: {other:?}"),
        }
    }
}
