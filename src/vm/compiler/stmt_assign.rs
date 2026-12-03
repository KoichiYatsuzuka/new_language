// vm/compiler/stmt_assign.rs — **代入文のコンパイル**（#62 で `compile_stmt` から切り出し）。
//
// `x = e` / `x <op>= e` / `obj.attr = e` / `obj[k] = e` / `obj.attr <op>= e` / `obj[k] <op>= e`。
//
// ⚠⚠ **この族に共通する不変条件は「ツリーウォーク・ネイティブと同じ評価順・同じ評価回数」**。
// 代入は値が先（`obj.attr = v` は known_bugs.md #70）。複合代入は 値 → 受け手（と鍵）を **1 回** → 読み → 演算 → 書き
// （#71・2026-11-27 の利用者の決定 ②。ツリーウォークは `Interpreter::exec_attr_compound_assign`）。以前は受け手と鍵を
// 読みと書きで 2 回ずつ評価していた。
//
// ⚠ 変更したら [compare_bytecode.ps1](../../../compare_bytecode.ps1) で全例題 byte-identical を確認すること。

use crate::ast::{BinOp, Expr};
use crate::vm::op::Op;
use super::*;

impl Compiler {
    /// `x = e`（#10-b）。パラメータ（`mut`）への代入。`let` への代入は型検査が弾く。
    /// 最上位モードでは slot に無い名前は可視グローバルへの代入になる。
    pub(super) fn compile_assign(&mut self, name: &str, value: &Expr) -> Option<()> {
        match self.store_target(name)? {
            StoreTarget::Local(slot) => {
                self.compile_expr(value)?;
                self.emit(Op::StoreLocal(slot));
            }
            StoreTarget::Global(ni, ci) => {
                self.compile_expr(value)?;
                self.emit(Op::StoreGlobal(ni, ci));
            }
            // モジュール本体の代入（#42）。名前でチェーンを探して書く。
            StoreTarget::Name(ni) => {
                self.compile_expr(value)?;
                self.emit(Op::StoreName(ni));
            }
            // `static mut` への代入（#27-d）。共有セルへ直接書く。
            StoreTarget::Static(si) => {
                self.compile_expr(value)?;
                self.emit(Op::StoreStatic(si));
            }
            // セル変数への代入（#27-d 段階 2b）。共有相手からも見える。
            StoreTarget::Cell(i) => {
                self.compile_expr(value)?;
                self.emit(Op::StoreCell(i));
            }
        }
        Some(())
    }

    /// `x <op>= e`。`x = x <op> e` と同じ命令列になる（`StoreLocal` は deep_copy しない）ので、
    /// `Expr::BinOp` と同じ融合＋型特化を通す（#2b）。通さないと複合代入だけが
    /// `LoadLocal; <e>; Bin; StoreLocal` の 4 命令＋汎用ディスパッチに落ちる（実測 1.9x 遅い）。
    ///
    /// ⚠ 融合（`emit_bin_fused_slot`）が効くのは **`StoreTarget::Local` のときだけ**。
    /// 他の 4 種は記憶域が slot ではないので「読み → 右辺 → 型特化 Bin → 書き」の
    /// 同じ形になる（`emit_compound_via_stack` に畳んである）。
    pub(super) fn compile_compound_assign(
        &mut self,
        name: &str,
        op: &BinOp,
        value: &Expr,
        node_id: u32,
    ) -> Option<()> {
        use crate::type_check::BinOperandKind as K;
        match self.store_target(name)? {
            // 文字列を足す `s += <str>`: 欄の文字列へ直接書き足す（speed_plan.md 3-4）
            StoreTarget::Local(slot) if matches!(op, BinOp::Add) && self.static_str(value) => {
                self.compile_expr(value)?;
                self.emit(Op::StrAppendLocal(slot));
            }
            StoreTarget::Local(slot) => {
                let kind = self.specialized_bin_kind_slot(op, node_id, slot, value);
                if !self.emit_bin_fused_slot(slot, kind, value, op) {
                    // 融合できない右辺（属性・添字・呼び出し結果など）でもスタック版の型特化には乗る。
                    self.emit(Op::LoadLocal(slot));
                    self.compile_expr(value)?;
                    match kind {
                        Some(K::Int) => self.emit(Op::IntBinSS(op.clone())),
                        Some(K::Float) => self.emit(Op::FloatBinSS(op.clone())),
                        None => self.emit(Op::Bin(op.clone())),
                    };
                }
                self.emit(Op::StoreLocal(slot));
            }
            // 最上位のグローバルへの複合代入（#10-b）。`x = x <op> e` と同じ命令列。
            // 融合 op（`BinLocalLocal` 等）は slot 前提なので使えないが、注釈由来の
            // スタック版型特化（`IntBinSS`/`FloatBinSS`）はそのまま乗る（#2b と同じ扱い）。
            StoreTarget::Global(ni, ci) => {
                // ⚠ #70: `x <op>= e` は `x = x <op> e` と同じなので、**グローバル融合**が使える。
                // 融合前は `LoadGlobal; Const; IntBinSS; StoreGlobal` の 4 命令で、
                // 同じ `i += 1` が fn の中では 2 命令（`IntBinLC; StoreLocal`）だった。
                if self.try_emit_compound_fused_global(name, value, op, node_id) {
                    self.emit(Op::StoreGlobal(ni, ci));
                } else {
                    self.emit_load_global(name);
                    self.emit_compound_via_stack(op, node_id, value, Op::StoreGlobal(ni, ci))?;
                }
            }
            // モジュール本体への複合代入（#42）。読みは `LoadName`、書きは `StoreName`。
            StoreTarget::Name(ni) => {
                self.emit(Op::LoadName(ni));
                self.emit_compound_via_stack(op, node_id, value, Op::StoreName(ni))?;
            }
            // `static mut` への複合代入（#27-d）。グローバル版と同じ形。
            StoreTarget::Static(si) => {
                self.emit(Op::LoadStatic(si));
                self.emit_compound_via_stack(op, node_id, value, Op::StoreStatic(si))?;
            }
            // セル変数への複合代入（#27-d 段階 2b）。`static` 版と同じ形。
            StoreTarget::Cell(i) => {
                self.emit(Op::LoadCell(i));
                self.emit_compound_via_stack(op, node_id, value, Op::StoreCell(i))?;
            }
        }
        Some(())
    }

    /// 「現在値が既に積まれている」状態から `<右辺>; <型特化 Bin>; <store>` を出す（#62）。
    ///
    /// slot を持たない 4 種の記憶域（グローバル / モジュール名 / `static mut` / セル）で
    /// **逐語で同じ 8 行**が書かれていたのを畳んだもの。出る命令列は畳む前と 1 バイトも変わらない。
    fn emit_compound_via_stack(
        &mut self,
        op: &BinOp,
        node_id: u32,
        value: &Expr,
        store: Op,
    ) -> Option<()> {
        use crate::type_check::BinOperandKind as K;
        let kind = self.annot_binop_kind(node_id);
        self.compile_expr(value)?;
        match kind {
            Some(K::Int) => self.emit(Op::IntBinSS(op.clone())),
            Some(K::Float) => self.emit(Op::FloatBinSS(op.clone())),
            None => self.emit(Op::Bin(op.clone())),
        };
        self.emit(store);
        Some(())
    }

    /// `obj.attr = value` / `obj[k] = value` / `obj::Trait.attr = value`。
    ///
    /// ⚠ **レシーバの種類で絞らない**（#27-c）。`attr_assign_evaled` が
    /// ツリーウォークの `attr_assign` の**唯一の実装**になったので、
    /// `Value::Instance` / `Value::Class` / それ以外のエラーまで一致する。
    /// 以前は `object_is_instance` で絞っていたが、それは 2 実装の差を
    /// 隠すためのもので、型注釈の無いグローバルが bail する原因だった。
    pub(super) fn compile_attr_assign(&mut self, target: &Expr, value: &Expr) -> Option<()> {
        match target {
            // `obj.attr = value`。⚠ **値を先に**評価し、受け手を後に評価する（CPython・添字への代入・複合代入と同じ。known_bugs.md #70・
            //   2026-11-27 の利用者の決定）。以前は受け手を先に積んでいたので、`get_obj().v = side()` の副作用の順が逆になり、右辺で
            //   受け手の変数を束縛し直すと古い受け手に書いていた。
            Expr::Attr { object, attr, .. } => {
                self.compile_expr(value)?;
                let ni = self.add_name(attr);
                if let Some(slot) = self.as_local(object) {
                    // 受け手が局所変数なら、積まずに値の後で frame から参照で読む（`SetAttrLocal`・speed_plan.md 3-2）
                    self.emit(Op::SetAttrLocal(slot, ni));
                } else {
                    // #34: 受け手の評価中は値が 1 つ積まれている
                    self.pending = self.stmt_base.map(|d| d + 1);
                    self.compile_expr(object)?;
                    // [value, obj] → [obj, value]
                    self.emit(Op::Swap);
                    self.emit(Op::SetAttr(ni, ni));
                }
            }
            // `obj[i] = value` — tree-walk は value(rhs) を先に評価するので temp に退避して順序を合わせる。
            Expr::Subscript { object, index, .. } => {
                // 容器が局所変数なら、積まずに鍵の後で frame から借りて書く（`SetIndexLocal`・speed_plan.md 3-8）。値 → 鍵の順は
                // 今までと同じで、容器を鍵の後に読むので、鍵の評価が局所変数を束縛し直せない形だけ（`SubscriptLocal` と同じ条件）
                if let Some(slot) = self.as_local(object).filter(|_| !Self::may_rebind_locals(index)) {
                    self.compile_expr(value)?;
                    // #34: 鍵の評価中は値が 1 つ積まれている
                    self.pending = self.stmt_base.map(|d| d + 1);
                    self.compile_expr(index)?;
                    self.emit(Op::SetIndexLocal(slot));
                    return Some(());
                }
                let vtmp = self.alloc_temp()?;
                self.compile_expr(value)?; // value を先に評価
                self.emit(Op::StoreLocal(vtmp));
                self.compile_expr(object)?; // obj
                self.compile_expr(index)?; // key
                self.emit(Op::LoadLocal(vtmp)); // value
                self.emit(Op::SetIndex);
                self.free_temp();
            }
            // `obj::Trait.attr = value`（#27）。`SetAttr` と同じく値を先に評価し（#70）、`[obj, value]` の順にそろえる。
            Expr::TraitAccess { object, trait_name, attr } => {
                self.compile_expr(value)?;
                self.pending = self.stmt_base.map(|d| d + 1); // 受け手の評価中は値が 1 つ積まれている（#34）
                self.compile_expr(object)?;
                self.emit(Op::Swap);
                let ti = self.add_name(trait_name);
                let ai = self.add_name(attr);
                self.emit(Op::SetTraitAttr(ti, ai));
            }
            // 非 instance 属性は非対応。
            other => {
                bail_expr("assign-target", other);
                return None;
            }
        }
        Some(())
    }

    /// `obj.attr <op>= value` / `obj[k] <op>= value`。
    ///
    /// ⚠ #62 以前は `Stmt::AttrCompoundAssign` の**アームが 2 つ**（添字用のパターンガード付きと
    /// 一般用）に分かれていた。同じ文種別を 2 箇所で受けると片方だけ直す事故が起きるので、
    /// **入口を 1 つにして中で分岐**させてある。
    pub(super) fn compile_attr_compound_assign(
        &mut self,
        target: &Expr,
        op: &BinOp,
        value: &Expr,
    ) -> Option<()> {
        match target {
            // 添字への複合代入 `obj[k] op= value`（#27-c）。
            //
            // ⚠ 順は 値 → 容器 → 鍵（どちらも **1 回**）→ 読み → 演算 → 書き（known_bugs.md #71・2026-11-27 の利用者の決定 ②。
            //   `obj.attr = v` の #70 と同じく値が先。CPython は容器・鍵が先）。以前は木の評価器の `attr_assign` に合わせて、容器と鍵を
            //   読みと書きで 2 回ずつ評価していた（`get_xs()[idx()] += v` で副作用が 2 回・違う容器を返せば読みと書きの物が違う）。
            Expr::Subscript { object, index, .. } => {
                let rhs_tmp = self.alloc_temp()?;
                self.compile_expr(value)?; // 1. rhs を先に評価
                self.emit(Op::StoreLocal(rhs_tmp));
                // 容器が局所変数なら、容器は積まずに frame から読み書きする（`SubscriptLocal` / `SetIndexLocal`・speed_plan.md 3-8）。
                // ほかは評価した容器を一時の欄に置き、同じ命令で読み書きする
                let (cont, cont_tmp) = match self.as_local(object).filter(|_| !Self::may_rebind_locals(index)) {
                    Some(slot) => (slot, false),
                    None => {
                        let o = self.alloc_temp()?;
                        self.compile_expr(object)?; // 2. 容器（1 回）
                        self.emit(Op::StoreLocal(o));
                        (o, true)
                    }
                };
                // 3. 鍵（1 回）。局所変数・定数なら読み直しても同じ値なので一時の欄に置かない
                let key_pure = self.as_local(index).is_some() || Self::as_const_lit(index).is_some();
                let key_tmp = if key_pure { None } else { Some(self.alloc_temp()?) };
                self.compile_expr(index)?;
                if let Some(k) = key_tmp {
                    self.emit(Op::Dup);
                    self.emit(Op::StoreLocal(k));
                }
                self.emit(Op::SubscriptLocal(cont)); // 4. 読み
                self.emit(Op::LoadLocal(rhs_tmp));
                self.emit(Op::Bin(op.clone())); // 5. 二項演算
                match key_tmp {
                    Some(k) => {
                        self.emit(Op::LoadLocal(k));
                    }
                    None => {
                        self.pending = self.stmt_base.map(|d| d + 1); // #34: 結果が 1 つ積まれている
                        self.compile_expr(index)?;
                    }
                }
                self.emit(Op::SetIndexLocal(cont)); // 6. 書き
                if key_tmp.is_some() {
                    self.free_temp();
                }
                if cont_tmp {
                    self.free_temp();
                }
                self.free_temp(); // rhs_tmp
                Some(())
            }
            // 属性複合代入 `obj.attr op= value`。
            //
            // ⚠ **レシーバの種類で絞らない**（#27）。読みは `GetAttr`（ツリーウォークの
            // `eval_attr` と同じ `get_attr_val`）、書きは `SetAttr`（`attr_assign` と**同一の**
            // `attr_assign_evaled`）なので、`Value::Class` の `static mut` まで意味論が一致する。
            // 以前あった `object_is_instance` の条件は「2 実装の差」ではなく、下の
            // **局所 slot 前提の最適化**を守るためのもの。受け手はどちらの道でも 1 回だけ評価する（#71）。
            Expr::Attr { object, attr, node_id, .. } => {
                let ni = self.add_name(attr);
                // 型特化（#2b）: フィールドの型は注釈テーブルが `Expr::Attr` の node_id に焼いている。
                // 右辺は `expr_prim`（リテラル / 型注釈つき局所変数）で見る。
                let kind = self
                    .annot_prim(*node_id)
                    .zip(self.expr_prim(value))
                    .and_then(|(l, r)| Self::pair_kind(l, r))
                    .and_then(|k| Self::gate_bin_kind(k, op));
                match self.as_local(object) {
                    // レシーバが局所 slot（`self`・ローカル変数）のとき。読みも書きも frame から参照で読む（`GetAttrLocal` /
                    // `SetAttrLocal`）。⚠ どちらも値の**後に**読むので、値の評価が受け手の変数を束縛し直せば、読みも書きも束縛し直した
                    // 後の受け手（値 → 受け手の順・#71）。以前は書きのベースだけ値の前に積んでいて、読みと書きで受け手が割れた。
                    Some(obj_slot) => {
                        // value が**副作用を持たない**（局所変数読み or 定数リテラル）なら、先に現在値を読んでも観測結果は同じなので
                        // `Swap` を落とす（#2a）
                        let value_pure =
                            self.as_local(value).is_some() || Self::as_const_lit(value).is_some();
                        if !value_pure {
                            self.compile_expr(value)?; // rhs を先に評価（順序保存）
                        }
                        self.emit(Op::GetAttrLocal(obj_slot, ni, ni));
                        if value_pure {
                            // [cur, value] → Bin → [new]（Swap 不要）
                            self.compile_expr(value)?;
                        } else {
                            // [value, cur] → Swap → [cur, value] → Bin → [new]
                            self.emit(Op::Swap);
                        }
                        self.emit_bin_specialized(kind, op);
                        // 書き込みは読み出しと別の IC（`attr_assign_ic` の doc）
                        let wi = self.add_name(attr);
                        self.emit(Op::SetAttrLocal(obj_slot, wi));
                    }
                    // 一般レシーバ（グローバル変数・クラス名・属性・呼び出し結果／`CompileMode::DebugRepl`）。
                    //
                    // 値 → 受け手（**1 回**・`Dup` で読みと書きに使う）→ 読み → 演算 → 書き（#71・利用者の決定 ②）。以前は木の評価器の
                    // `attr_assign` に合わせて受け手を 2 回評価していた（`pick().n += 5` で `pick` が 2 回呼ばれた）。
                    None => {
                        let rhs_tmp = self.alloc_temp()?;
                        self.compile_expr(value)?; // 1. rhs を先に評価
                        self.emit(Op::StoreLocal(rhs_tmp));
                        self.compile_expr(object)?; // 2. 受け手（1 回）
                        self.emit(Op::Dup);
                        self.emit(Op::GetAttr(ni, ni)); // 3. 読み → [obj, cur]
                        self.emit(Op::LoadLocal(rhs_tmp));
                        self.emit_bin_specialized(kind, op); // 4. 二項演算 → [obj, new]
                        let wi = self.add_name(attr);
                        self.emit(Op::SetAttr(wi, wi)); // 5. 書き
                        self.free_temp();
                    }
                }
                Some(())
            }
            // `obj::Trait.attr <op>= value`（タスク 9.1）。
            //
            // ⚠⚠ **アームが無かったので `VmForceError` になっていた。**
            //    通常代入（`compile_attr_assign`）には `TraitAccess` のアームがあるのに、
            //    複合代入側だけ抜けており、`p::Scored.score += 5` が
            //    `cannot compile ... AttrCompoundAssign to bytecode` で実行不能だった
            //    （修飾しない `p.score += 5` は通る）。型検査は通っていたので**実行段だけの穴**。
            //
            // ⚠ 順は `obj.attr op= v` と同じ: 値 → 受け手（1 回・`Dup`）→ 読み → 演算 → 書き（known_bugs.md #71）。
            Expr::TraitAccess { object, trait_name, attr } => {
                let ti = self.add_name(trait_name);
                let ai = self.add_name(attr);
                let rhs_tmp = self.alloc_temp()?;
                self.compile_expr(value)?; // 1. rhs を先に評価
                self.emit(Op::StoreLocal(rhs_tmp));
                self.compile_expr(object)?; // 2. 受け手（1 回）
                self.emit(Op::Dup);
                self.emit(Op::GetTraitAttr(ti, ai)); // 3. 読み → [obj, cur]
                self.emit(Op::LoadLocal(rhs_tmp));
                self.emit(Op::Bin(op.clone())); // 4. 二項演算 → [obj, new]
                self.emit(Op::SetTraitAttr(ti, ai)); // 5. 書き
                self.free_temp();
                Some(())
            }
            other => {
                bail_expr("attr-compound-target", other);
                None
            }
        }
    }
}
