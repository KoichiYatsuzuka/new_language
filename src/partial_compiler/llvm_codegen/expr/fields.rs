// llvm_codegen/expr/fields.rs — レシーバのクラスの決定とフィールドの読み書き。

use super::*;

/// メソッド呼び出しのレシーバのクラス（[`GenCtx::receiver_class`] の答え・3-1）。
pub(in crate::partial_compiler::llvm_codegen) struct Receiver {
    pub(in crate::partial_compiler::llvm_codegen) class: String,
    /// 型検査の注釈で決めた（実行時にクラスの型記述子を確かめてから直接呼ぶ・3-2・D-2）
    pub(in crate::partial_compiler::llvm_codegen) guarded: bool,
}

/// 型検査が型を記録する式の node-id（レシーバの注釈を引くため・3-1）。0 は未採番（合成 AST）。
pub(in crate::partial_compiler::llvm_codegen) fn expr_node_id(e: &Expr) -> Option<u32> {
    match e {
        Expr::Ident { node_id, .. }
        | Expr::Attr { node_id, .. }
        | Expr::Call { node_id, .. }
        | Expr::Subscript { node_id, .. }
        | Expr::Cast { node_id, .. } => Some(*node_id),
        _ => None,
    }
}

impl<'a> GenCtx<'a> {
    /// メソッド呼び出しのレシーバ式から**クラス**を引く（`obj.m()` の `obj`）。
    ///
    /// - `self` … 現在コンパイル中のクラス（ガード不要）
    /// - 型注釈付きの仮引数（`param_classes`）… その型（ガード不要: 引数は型検査が呼び出しで確かめる。`Any` は渡せない）
    /// - それ以外（フィールド `self.pos`・ループ変数・注釈付きのローカル・`int` / `float` のフィールドを持たないクラスの
    ///   仮引数など）… 型検査の注釈（`resolved_type` が Arrow のクラスの `NamedInstance`）。**実行時のガード付き**
    ///   （3-1・3-2・D-2: 注釈はヒントなので、外れたら名前による呼び出しへ回る）。注釈が無い／`node_id` 0 は不明
    ///
    /// ⚠ #64 以前は `gen_call_expr` と `gen_call` に**逐語で同じ `match`** が置かれていた。
    /// ⚠ 3-1 以前は `self` と `int` / `float` のフィールドを持つクラスの仮引数しか引けず、ほかは全部名前で呼んでいた。
    pub(in crate::partial_compiler::llvm_codegen) fn receiver_class(&self, object: &Expr) -> Option<Receiver> {
        match object {
            e if ident_name(e) == Some("self") => {
                self.current_class.clone().map(|class| Receiver { class, guarded: false })
            }
            e if ident_name(e).is_some_and(|n| self.param_classes.contains_key(n)) => {
                let class = self.param_classes[ident_name(e).unwrap()].clone();
                Some(Receiver { class, guarded: false })
            }
            _ => {
                use crate::type_check::InferredType;
                let nid = expr_node_id(object).filter(|&n| n != 0)?;
                match self.annotations.resolved_type(nid)? {
                    InferredType::NamedInstance(n) if self.annotations.is_arrow_class(n) => {
                        Some(Receiver { class: n.clone(), guarded: true })
                    }
                    _ => None,
                }
            }
        }
    }

    /// `obj.attr` の読み出し（レシーバは評価済みのハンドル `h`）。数値のフィールドで、レシーバのクラスがこのモジュールの
    /// raw レイアウトのクラスと分かるならポインタから直接読む（copy_alloc_speed_plan.md 8-3）。ほかは IC 付きのコールバック。
    /// ⚠ レシーバのクラスは注釈・仮引数の型から決めたヒントで、実行時に合っているかはポインタを返すコールバックが確かめる。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_field_read(&mut self, object: &Expr, h: &str, attr: &str, known_ty: Option<Ty>) -> (String, Ty) {
        if let Some(ty @ (Ty::Int | Ty::Float)) = known_ty {
            if let Some(recv) = self.receiver_class(object) {
                if let Some(r) = self.emit_direct_read(&recv.class, BlockSrc::Handle(h), attr, ty) {
                    return r;
                }
                // raw レイアウトでないクラス: スロットのポインタを覚える（2-5）
                if let Some(r) = self.emit_slot_read(&recv.class, h, attr, ty) {
                    return r;
                }
            }
        }
        self.emit_attr_read(h, attr, known_ty)
    }

    /// `a.b.x` の読み出し（レシーバ `object` が属性 `a.b` で、まだ評価していない）: `a.b` のクラスがこのモジュールの raw レイアウトの
    /// クラスで `x` が数値のフィールドなら、`a.b` をアリーナに積まず、1 回のコールバックでポインタを取って読む
    /// （copy_alloc_speed_plan.md 8-7）。当てはまらなければ何も出さずに `None`（呼ぶ側がレシーバを評価して従来の経路を使う）。
    /// ⚠ 判定はコードを出す前に済ませる（親を評価した後で引き返すと、親を 2 回評価することになる）。
    pub(super) fn emit_nested_field_read(&mut self, object: &Expr, attr: &str, known_ty: Option<Ty>) -> Option<(String, Ty)> {
        let ty = known_ty.filter(|t| matches!(t, Ty::Int | Ty::Float))?;
        let Expr::Attr { object: parent, attr: pattr, .. } = object else { return None };
        let class = self.receiver_class(object)?.class;
        self.direct_read_plan(&class, attr, ty)?;
        let pclass = self.receiver_class(parent).map(|r| r.class);
        let (pv, pt) = self.gen_expr(parent);
        let ph = self.to_handle(&pv, pt);
        self.emit_direct_read(&class, BlockSrc::Field { parent_h: &ph, attr: pattr, pclass: pclass.as_deref() }, attr, ty)
    }

    /// `e` が `x.f`（`x` は名前・`f` は `x` のクラスの、種類が `kind` のスロット [`Self::ref_slot_field`]）なら、`x` を評価してスロットのポインタを得る
    /// コードを出す（object_memory_plan.md 3-1 の ⅴ の ①・[`Self::emit_ref_slot_addr`]）。戻り値は (ポインタか空 `ptr`, 空のときの `x.f` の
    /// ハンドル)。当てはまらなければ何も出さずに `None`（呼ぶ側が `e` を今までどおり評価する）。
    /// レシーバが `x.c`（`c` は `x` のクラスの子のインスタンスのスロット・object_memory_plan.md 3-24 の ⅶ）でもよい: 子のブロックは親のブロックのスロットから読み
    /// （[`BlockSrc::Field`]）、子をアリーナに積まない。外れたときの経路は `x.c` と `x.c.f` を今までどおり読む。
    /// ⚠ レシーバは名前とその子だけ（評価で利用者のコードを動かさず、値がアリーナにあってスロットを生かす。子は親のスロットが生かす）。ポインタで呼ぶ変種の
    ///   本体（`self` はポインタ）と、Python のオブジェクトから読む属性は従来の経路。
    pub(in crate::partial_compiler::llvm_codegen) fn gen_ref_slot_read(
        &mut self,
        e: &Expr,
        kind: crate::interpreter::value::SlotKind,
    ) -> Option<(String, String)> {
        // `str` の最上位の変数（full_compile_plan.md 5-2）
        if kind == crate::interpreter::value::SlotKind::Str && !self.terminated && ident_name(e).is_some() {
            return self.gen_global_str_slot(e);
        }
        let Expr::Attr { object, attr, node_id, .. } = e else { return None };
        if self.terminated || self.blk_self.is_some() || self.annotations.py_read(*node_id).is_some() || self.callee_is_evaluated(e) {
            return None;
        }
        let class = self.receiver_class(object)?.class;
        let (idx, offset) = self.ref_slot_field(&class, attr, kind)?;
        if !self.slot_read_receiver(object, &class) {
            return None;
        }
        // 表を先に出しておく（コードを出してから引き返さない）
        self.direct_class_desc(&class)?;
        if ident_name(object).is_some() {
            let (ov, ot) = self.gen_expr(object);
            let h = self.to_handle(&ov, ot);
            return Some(self.emit_ref_slot_addr(&class, &h, attr, idx, offset));
        }
        // `x.c.f`: 子のブロックを親のブロックのスロットから読む（3-24 の ⅶ）
        let Expr::Attr { object: parent, attr: pattr, .. } = &**object else { unreachable!("checked by `slot_read_receiver`") };
        let pclass = self.receiver_class(parent).expect("checked by `slot_read_receiver`").class;
        self.direct_class_desc(&pclass)?;
        let (pv, pt) = self.gen_expr(parent);
        let ph = self.to_handle(&pv, pt);
        let src = BlockSrc::Field { parent_h: &ph, attr: pattr, pclass: Some(&pclass) };
        let (p, ic) = self.emit_block_src(&class, src).expect("the caller checked both class tables and the child slot");
        Some(self.emit_ref_slot_at(&p, idx, offset, |s| {
            // 子は `CB_ATTR_BLOCK` と同じ IC のセルで読む（外れた最初の 1 回でセルが埋まり、次から当たる）
            let ch = s.block_src_handle(BlockSrc::Field { parent_h: &ph, attr: pattr, pclass: Some(&pclass) }, ic);
            s.emit_attr_read(&ch, attr, None).0
        }))
    }

    /// [`Self::gen_ref_slot_read`] がレシーバとして取れる式か（クラス `class` のレシーバ・コードは出さない）: 名前か、`x.c`（`x` は名前で、`c` は
    /// `x` のクラスの子のインスタンスのスロット・宣言の型が `class`・3-24 の ⅶ）。
    pub(in crate::partial_compiler::llvm_codegen) fn slot_read_receiver(&self, object: &Expr, class: &str) -> bool {
        if ident_name(object).is_some() {
            return true;
        }
        let Expr::Attr { object: parent, attr: pattr, node_id, .. } = object else { return false };
        ident_name(parent).is_some()
            && self.annotations.py_read(*node_id).is_none()
            && self.receiver_class(parent).is_some_and(|r| self.inst_slot_of(&r.class, pattr, class).is_some())
    }

    /// [`Self::gen_ref_slot_read`] の、スロットが空だったら読む前に保存点を取る版（object_memory_plan.md 3-1 の ⅴ の ⑤・⑥）。スロットの値（ハンドル）を
    /// すぐに使い終える呼ぶ側が使う: 使い終えたら [`Self::rewind_slot_miss`] で保存点まで巻き戻し、読みで数えた積む箇所を数えなかった
    /// ことにする（関数が値を積む関数にならず、呼ぶループが反復ごとに巻き戻さない）。戻り値の 3 つ目はスロットを読んだときの [`SlotMiss`]。
    pub(in crate::partial_compiler::llvm_codegen) fn gen_ref_slot_read_saving(
        &mut self,
        e: &Expr,
        kind: crate::interpreter::value::SlotKind,
    ) -> Option<(String, String, Option<SlotMiss>)> {
        let before = std::mem::replace(&mut self.slot_miss_save, Some(None));
        let r = self.gen_ref_slot_read(e, kind);
        let miss = std::mem::replace(&mut self.slot_miss_save, before).flatten();
        r.map(|(a, h)| (a, h, miss))
    }

    /// [`Self::gen_ref_slot_read_saving`] で読んだスロットの値を使い終えた所: スロットが空だった（ポインタ `addr` が空の）経路だけ、読む前の保存点まで
    /// 巻き戻す。⚠ 保存点の後に積んだ値は全部捨てるので、呼ぶ側はその後に積んだ値を使わないこと。
    pub(in crate::partial_compiler::llvm_codegen) fn rewind_slot_miss(&mut self, addr: &str, miss: Option<SlotMiss>) {
        let Some(m) = miss else { return };
        if self.terminated {
            return;
        }
        let (b_miss, b_done) = (self.fresh_blk(), self.fresh_blk());
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {addr}, null"));
        self.br_cond(&isnull, &b_miss, &b_done);
        self.start_block(&b_miss);
        self.call_cb(CB_ARENA_COMPACT, &["i64 0".to_string(), format!("i64 {}", m.save)]);
        self.br(&b_done);
        self.start_block(&b_done);
        self.push_sites -= m.pushes;
    }

    /// 読んでも利用者のコードを動かさない文字列の連結の葉か（[`Self::gen_concat`] が、`str` のスロットをポインタで渡してよいかを決める・3-1 の ⅴ の ①）:
    /// リテラル・名前・型の決まったレシーバ（`self` と型注釈の付いた仮引数）の宣言したフィールド、それらの組み込みの `str(..)` /
    /// `format(..)`（値の型が `int` / `float` / `str`）。
    pub(in crate::partial_compiler::llvm_codegen) fn concat_leaf_inert(&self, leaf: &Expr) -> bool {
        use crate::type_check::InferredType as T;
        let plain = |e: &Expr| match e {
            Expr::Str(_) | Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) => true,
            e if ident_name(e).is_some() => true,
            Expr::Attr { object, attr, .. } => {
                ident_name(object).is_some()
                    && self.receiver_class(object).is_some_and(|r| {
                        !r.guarded
                            && (self.class_fields_ord.get(&r.class).is_some_and(|f| f.iter().any(|(n, _)| n == attr))
                                || self.slot_classes.get(&r.class).is_some_and(|sc| sc.fields.iter().any(|(n, _)| n == attr)))
                    })
            }
            _ => false,
        };
        if plain(leaf) {
            return true;
        }
        self.text_call_arg(leaf)
            .is_some_and(|(_, a)| plain(a) && matches!(self.value_ty(a), Some(T::Int | T::Float | T::Str)))
    }

    /// `obj.attr = v` の書き込み（レシーバは評価済みのハンドル `oh`・値は評価済み）。`int` / `float` の値を、このモジュールの
    /// raw レイアウトのクラスの `mut` の数値のフィールドへ書くならポインタへ直接書く（copy_alloc_speed_plan.md 8-4）。
    /// ほかは今までのコールバック（[`Self::emit_attr_assign_typed`]）。
    pub(in crate::partial_compiler::llvm_codegen) fn emit_field_assign(&mut self, object: &Expr, oh: &str, attr: &str, v: &str, vt: Ty) {
        if matches!(vt, Ty::Int | Ty::Float) {
            if let Some(recv) = self.receiver_class(object) {
                if self.emit_direct_write(&recv.class, BlockSrc::Handle(oh), attr, v, vt) {
                    return;
                }
                if self.emit_slot_write(&recv.class, oh, attr, v, vt) {
                    return;
                }
            }
        }
        // タグ付きのスロット（`Any`・Union などのフィールド）へ数・真偽値・`None` をポインタで書く（object_memory_plan.md 3-21 の ⅷ）
        if let Some(recv) = self.receiver_class(object) {
            if self.emit_tagged_write(&recv.class, BlockSrc::Handle(oh), attr, v, vt) {
                return;
            }
        }
        self.emit_attr_assign_typed(oh, attr, v, vt);
    }

    /// スロットを持つクラス `class` の修飾した名前 `T::attr`（trait `T` で宣言したフィールド）が、修飾しない `attr` と同じスロットか
    /// （`StaticSlotClass::trait_fields`・実行時の `Interpreter::build_field_index` も同じスロットに 2 つの名前を付ける・3-24 の ⅹ）。
    pub(in crate::partial_compiler::llvm_codegen) fn trait_slot_field(&self, class: &str, trait_name: &str, attr: &str) -> bool {
        self.slot_classes
            .get(class)
            .is_some_and(|sc| sc.trait_fields.iter().any(|(t, f)| t == trait_name && f == attr))
    }

    /// `object::T.attr = value`（trait `T` で宣言したフィールド・object_memory_plan.md 3-24 の ⅹ）を、レシーバのクラスがスロットを持ち `T` を基に
    /// 持つとき（[`Self::trait_slot_field`]）、修飾しない `object.attr = value` と同じポインタの経路で書く: ポインタで持つ `str` の名前は
    /// [`Self::gen_str_slot_field_store`]、ほかは値とレシーバを評価して [`Self::emit_field_assign`]（数・タグ付きのスロット）。外れたときの経路は
    /// [`GenCtx::trait_fallback`] で今までの `CB_ASSIGN_TRAIT_ATTR`（エラーの文面を保つ）。当てはまらなければ何も出さずに `false`。
    /// ⚠ `trait_fallback` を立てるのは書き込みの間だけ（値の評価の中の `block:` などの書き込みは修飾しない名前のまま）。
    ///
    /// 例: 合成した `__init__` の `self::Error.message = message`（例外のクラスの `message`）
    pub(in crate::partial_compiler::llvm_codegen) fn gen_trait_field_store(
        &mut self,
        object: &Expr,
        trait_name: &str,
        attr: &str,
        value: &Expr,
    ) -> bool {
        let cls = self.current_class.clone();
        let by_name = self.str_slot_of(value).is_some()
            && self.str_slot_store_target(object, attr, cls.as_deref(), Some(trait_name)).is_some();
        let by_class = self.receiver_class(object).is_some_and(|r| self.trait_slot_field(&r.class, trait_name, attr));
        if !by_name && !by_class {
            return false;
        }
        // 値は名前（評価は何も起こさない）・レシーバは名前なので、書き込みの間だけ立てる
        self.trait_fallback = Some(trait_name.to_string());
        let stored = by_name && self.gen_str_slot_field_store(object, attr, value, Some(trait_name));
        self.trait_fallback = None;
        if stored {
            return true;
        }
        // 値を先に評価し、レシーバを後に（従来の経路と同じ順）
        let (val, vt) = self.gen_expr(value);
        let (obj, ot) = self.gen_expr(object);
        let oh = self.to_handle(&obj, ot);
        self.trait_fallback = Some(trait_name.to_string());
        self.emit_field_assign(object, &oh, attr, &val, vt);
        self.trait_fallback = None;
        true
    }
}
