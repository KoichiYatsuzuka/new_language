// vm/compiler/expr.rs — 式のコンパイル（`compile_expr`）。
//
// ⚠ `pending`（式が始まる深さ）は入口で `take()` するので、**直前に設定した親だけ**が値を渡せる。
// ⚠ 注釈（`res`・型）は**最適化ヒントであって意味論の根拠ではない**（#15e）。


use crate::ast::{
    BinOp, Expr, Resolution,
};
use crate::interpreter::{FastMethod, Value};

use crate::vm::op::{Op, Operand};
use super::*;


impl Compiler {
    /// 展開を含む列リテラルを「蓄積リスト ＋ `SeqExtend`」へコンパイルする。
    ///
    /// `[a, *b, c]` なら:
    /// ```text
    /// BuildList(0)          # 蓄積先
    /// a を push → BuildList(1) → SeqExtend   # 連続する通常要素はまとめて足す
    /// b を push → SeqExtend                  # 展開元はそのまま足す
    /// c を push → BuildList(1) → SeqExtend
    /// ```
    /// 仕上げは呼び出し側が `SeqFinish` を出す（list/tuple/set の作り分け）。
    ///
    /// ⚠ **順序どおりに足す**こと。`{*a, *b}` の重複排除は `SeqFinish` が最後に行う。
    fn compile_seq_spread(&mut self, items: &[crate::ast::SeqEntry]) -> Option<()> {
        use crate::ast::SeqEntry;
        self.emit(Op::BuildList(0)); // 蓄積先
        let mut run: Vec<&crate::ast::Expr> = Vec::new();
        let flush = |c: &mut Self, run: &mut Vec<&crate::ast::Expr>| -> Option<()> {
            if run.is_empty() {
                return Some(());
            }
            let n = u16::try_from(run.len()).ok()?;
            for e in run.iter() {
                c.compile_expr(e)?;
            }
            c.emit(Op::BuildList(n));
            c.emit(Op::SeqExtend);
            run.clear();
            Some(())
        };
        for it in items {
            match it {
                SeqEntry::Item(e) => run.push(e),
                SeqEntry::Spread(e) => {
                    flush(self, &mut run)?;
                    self.compile_expr(e)?;
                    self.emit(Op::SeqExtend);
                }
            }
        }
        flush(self, &mut run)?;
        Some(())
    }

    /// スライスの `b:e:s` を 3 つ積む。省略された要素は `Op::Nil`（= `Value::None`）。
    fn compile_slice_parts(&mut self, parts: [&Option<Box<Expr>>; 3]) -> Option<()> {
        for part in parts {
            match part {
                Some(e) => self.compile_expr(e)?,
                None => {
                    self.emit(Op::Nil);
                }
            }
        }
        Some(())
    }

    /// 式をコンパイルする。親の型を期待する所へ入れる `new_type` の値（型検査の `as_base` のフラグ・D-17・2-9）は、評価した後で
    /// 親の型の値にする（`Op::NewTypeValue`）。
    pub(super) fn compile_expr(&mut self, expr: &Expr) -> Option<()> {
        if self.annotations.has_as_base() {
            if let Some(steps) = expr.node_id().and_then(|id| self.annotations.as_base_steps(id)) {
                self.compile_read(expr)?;
                self.emit(Op::NewTypeValue(steps));
                return Some(());
            }
        }
        // `int` を期待する所に置いた `uint` の式・算術の `uint` の被演算子（型検査の `uint_to_int` のフラグ・open_bugs.md #1）
        if expr.node_id().is_some_and(|id| self.annotations.is_uint_to_int(id)) {
            self.compile_read(expr)?;
            self.emit(Op::UIntToInt);
            return Some(());
        }
        self.compile_read(expr)
    }

    /// [`Self::compile_expr_inner`] に、`if r.is_OK():` で絞り込んだ `Result` の読みの取り出し（`Op::ResultInner`・open_bugs.md #31）
    /// を足したもの。⚠ この読みはスロットを直接読む近道（`as_local` / `load_global_name` / `global_read_name`・呼び先の名前）に載せない。
    fn compile_read(&mut self, expr: &Expr) -> Option<()> {
        self.compile_expr_inner(expr)?;
        if let Some(ok) = expr.result_inner() {
            self.emit(Op::ResultInner(ok));
        }
        Some(())
    }

    fn compile_expr_inner(&mut self, expr: &Expr) -> Option<()> {
        // #34: 親が「この式が始まる深さ」を伝えていれば受け取る。ここで奪うので、
        // 明示的に伝え直さない限り子の式は `None`（＝ブロック式内 `break` が bail）になる。
        let pending = self.pending.take();
        match expr {
            Expr::Int(n) => {
                let c = self.add_const(Value::Int(*n));
                self.emit(Op::Const(c));
            }
            Expr::Float(f) => {
                let c = self.add_const(Value::Float(*f));
                self.emit(Op::Const(c));
            }
            Expr::Bool(b) => {
                let c = self.add_const(Value::Bool(*b));
                self.emit(Op::Const(c));
            }
            Expr::Str(s) => {
                let c = self.add_const(Value::Str(s.clone()));
                self.emit(Op::Const(c));
            }
            Expr::None => {
                self.emit(Op::Nil);
            }
            // `obj::Trait.attr` の読み（#27）。レシーバの種別はコンパイル時に保証せず、
            // `trait_access_evaled` が実行時に検査する（ツリーウォークと同じ 1 実装）。
            Expr::TraitAccess { object, trait_name, attr } => {
                self.compile_expr(object)?;
                let ti = self.add_name(trait_name);
                let ai = self.add_name(attr);
                self.emit(Op::GetTraitAttr(ti, ai));
            }
            // 虚数リテラル（#27-c）。`eval` の `ImaginaryLit(f) => Value::Complex(0.0, f)` と同じ。
            Expr::ImaginaryLit(f) => {
                let ci = self.add_const(Value::Complex(0.0, *f));
                self.emit(Op::Const(ci));
            }
            // メタ情報演算子（設計書 §1.5 / 1-3）。展開器（Phase 2）が AST から消すので、
            // ここへ来たのは**展開が走っていない**証拠。
            // ⚠ bail せず `Op::Fail` にする。bail だと `VmForceError` になり、同じコードが
            //   ツリーウォーク側では MetaError という食い違いになる（上の `released_for_targets`
            //   と同じ理由）。force_gate も `VmForceError` 0 件を要求している。
            Expr::MetaInfo(target) => match &**target {
                Expr::Ident { name, .. } => {
                    let n = self.add_name(name);
                    self.emit(Op::MetaInfo(n));
                }
                // `^Box[int]` — 展開時の単相化（タスク 2-8）が置いた宣言 `Box[int]` を引く。
                Expr::TemplateInstantiate { base, type_args }
                    if matches!(**base, Expr::Ident { .. }) =>
                {
                    let Expr::Ident { name, .. } = &**base else {
                        unreachable!("checked by the guard")
                    };
                    let n = self.add_name(&crate::template_subst::instance_name(name, type_args));
                    self.emit(Op::MetaInfo(n));
                }
                // ⚠ それ以外の式は対象にできない。
                //   ⚠ bail せず `Op::Fail`。bail だと `VmForceError` になり、
                //     ツリーウォーク側の MetaError と食い違う。
                _ => {
                    let n = self.add_name(
                        "MetaError: `^` takes a declared name or a template instantiation \
                         (such as `^Point` or `^Box[int]`)",
                    );
                    self.emit(Op::Fail(n));
                }
            },
            // `code:` ブロック（設計書 §1.2・タスク 2-0）。
            // ⚠ メタ関数の本体は展開器が VM で走らせる。⇒ ここを埋めないと
            //   メタ関数が 1 つも動かない（`MetaFnDef` の本体は `is_toplevel_compile_target`
            //   の対象外なので、通常実行ではここへ来ない）。
            Expr::CodeBlock(lines) => {
                let holes = crate::meta_expand::splice_count(lines);
                let ci = self.add_const(Value::Code(crate::interpreter::value::ShRc::new(lines.clone())));
                if holes == 0 {
                    // 穴が無ければただの定数。
                    self.emit(Op::Const(ci));
                } else {
                    // ⚠ **出現順に**積む。`fill_splices` は同じ順で取り出す。
                    for line in lines {
                        for piece in &line.pieces {
                            if let crate::ast::CodePiece::Splice(e) = piece {
                                self.compile_expr(e)?;
                            }
                        }
                    }
                    self.emit(Op::MakeCode(ci));
                }
            }
            // `undefined` リテラル（#27）。`eval` の `Expr::Undefined => Value::Undefined` と同じ。
            Expr::Undefined => {
                let ci = self.add_const(Value::Undefined);
                self.emit(Op::Const(ci));
            }
            // **見えていない名前**の読み（ブロックの外・宣言より前・name_scope_plan.md の R-1）。
            // ⚠⚠ **どの記憶域のアームよりも先に置く**（セル・`Resolution::Local`・`slots` のどれに当たっても、
            //    読むのは書かれていない枠か前の反復の値で、黙って `None` / 古い値になる）。
            //    注釈は**ヒントであって意味論ではない**（B4 のアームと同じ理由）。
            // 読むのはブロックの外の束縛（組み込み・大域）。呼び出しのアーム（`Call`）と同じ（open_bugs.md の #9）。外側にも
            // 束縛が無ければ `LoadGlobal` が実行時に `NameError` にする（型検査が先に静的なエラーにする）。
            Expr::Ident { name, .. } if self.is_unbound_local(name) => {
                self.emit_callee_load(name);
            }
            // **セル変数**の読み（#27-d 段階 2b）。slot を持たないので slot 系より先に判定する。
            Expr::Ident { name, .. } if self.cells.contains_key(name) => {
                let i = self.cells[name];
                self.emit(Op::LoadCell(i));
            }
            // `static mut` の読み（#27-d）。**slot 系より先に判定する**（slot を持たない名前）。
            // ⚠ `Resolution::Local` より先に置くこと。`static` を含む関数はリゾルバが
            // 解決を諦める（`collect_base_decls` が未対応の宣言文で false を返す）ので
            // 実際には `Local` は付かないが、順序で守っておく。
            Expr::Ident { name, .. } if self.statics.contains_key(name) => {
                let span = self.statics[name].clone();
                let si = self.add_span(&span);
                self.emit(Op::LoadStatic(si));
            }
            // ループを抜けて解放された `for` ターゲットの読み（規則 2・B4）。
            //
            // ⚠⚠ **リゾルバの注釈より優先させる**。リゾルバはループ変数に
            //    フレーム slot を振ったままなので、ここを `Resolution::Local` アームより
            //    後ろに置くと `LOAD_LOCAL <未書き込み slot>` が出て**黙って `None`** になる（実測）。
            //    注釈は**ヒントであって意味論ではない** —— 発行を決めるのはこちら。
            // ⚠ `!slots.contains_key` のガードは必須。同じ名前の**後続の** `for` の
            //   本体内では temp slot が入っているので、普通に読まなければならない。
            // ⚠ bail せず `Op::Fail` にするのは、bail だと `VmForceError` になり
            //   同じコードが最上位だと `NameError` という食い違いになるため
            //   （`Stmt::Break` が囲むループ無しのときに `Op::Fail` を使うのと同じ理由）。
            Expr::Ident { name, .. }
                if self.released_for_targets.contains(name) && !self.slots.contains_key(name) =>
            {
                let n = self.add_name(&format!("NameError: '{name}' is not defined"));
                self.emit(Op::Fail(n));
            }
            // 具体化を**値として**使う形（`Stack[int].empty()` / `let make = Stack[str]`・フェーズ10 10-9）。
            // 展開時の単相化が具体クラスを `Stack[int]` という名前で宣言しているので、その名前を
            // 普通の識別子として読む（宣言した枠が関数ならローカル、最上位なら大域）。
            // ⚠ 呼び出しの形（`Stack[int](..)`）は `CallTemplate` のまま（下の `Call` のアーム）。
            // ⚠ `m.Stack[int]`（import したモジュールのテンプレート）は対象外（パーサも添字として読む）。
            Expr::TemplateInstantiate { base, type_args } if matches!(**base, Expr::Ident { .. }) => {
                let Expr::Ident { name, node_id, span, .. } = &**base else {
                    unreachable!("checked by the guard")
                };
                let inst = Expr::Ident {
                    name: crate::template_subst::instance_name(name, type_args),
                    node_id: *node_id,
                    konst: Default::default(), res: Resolution::Unresolved,
                    span: span.clone(),
                };
                self.compile_expr(&inst)?;
            }
            // 最上位の `const` の数・真偽値の読みは定数（speed_plan.md 2-14。型検査が読みのノードに値を書く）
            Expr::Ident { konst, .. } if konst.get().is_some() && !self.mode.is_debug_repl() => {
                let v = Self::as_const_lit(expr)?;
                let i = self.add_const(v);
                self.emit(Op::Const(i));
            }
            Expr::Ident { name, res: Resolution::Local(slot), .. } => {
                // ⚠ 採番のずれをデバッグビルドで捕まえる（#86。`local_slot` の doc）。
                let s = self.local_slot(name, *slot)?;
                // セル化された base slot（#27-d 段階 2b）。slot は穴なので読んではいけない。
                match self.cell_by_slot.get(&s) {
                    Some(&i) => self.emit(Op::LoadCell(i)),
                    None => self.emit(Op::LoadLocal(s)),
                };
            }
            // 解決済みグローバル参照（R2-b）。リゾルバが「最上位宣言かつ非シャドウ」と
            // 確定した読み取りなので、slots 走査も builtin 判定も要らず直接 LoadGlobal。
            Expr::Ident { name, res: Resolution::Global(_), .. } => {
                self.emit_load_global(name);
            }
            // メソッド本体の `Self` を値として読む（#27）。呼び出し以外の位置でも使える。
            Expr::Ident { name, .. }
                if name == "Self" && self.self_slot.is_some() && !self.slots.contains_key(name) =>
            {
                self.emit(Op::LoadSelfClass);
            }
            // 未解決 Ident は slot にあればローカル読み、無ければグローバル読み。
            // デバッグモードでは停止スコープからの名前引き（LoadName）。
            Expr::Ident { name, .. } => {
                if self.mode.is_debug_repl() {
                    let ni = self.add_name(name);
                    self.emit(Op::LoadName(ni));
                } else {
                    match self.slots.get(name) {
                        Some(&slot) => {
                            self.emit(Op::LoadLocal(slot));
                        }
                        // slot にもグローバル解決にも載らない識別子（組み込み型名 `Signal`/`dict`、
                        // リゾルバがシャドウ懸念で外した名前など）。
                        //
                        // ツリーウォークの `Resolution::Unresolved` は `get_val(name)` そのもので、
                        // `Op::LoadName`（= `vm_load_name` = `get_val`）と**エラー文言まで同一**。
                        // よって最上位ではそのまま置き換えられる（#27-c）。
                        //
                        // ⚠ **関数本体では `LoadName` は使えない**。スコープの隔離は `frame_floor`
                        // が担うが、VM フレームは `exec_fn_evaled` の `frame_floor` 前進より手前で
                        // 分岐するので、`get_val` が**呼び出し元のローカルまで見えてしまう**。最上位は
                        // `toplevel_vm_candidate` が `scopes.len() == 1` を保証するので安全。
                        None if self.reads_by_name() => {
                            let ni = self.add_name(name);
                            self.emit(Op::LoadName(ni));
                        }
                        // 関数本体側は `LoadGlobal`（**`scopes[0]` だけを見る**）で載せる（#27）。
                        //
                        // ここへ来る名前が**この関数のローカルではない**ことはコンパイル時に確定している:
                        // base slot の採番と `collect_nested_decls` が本体の全宣言（for ターゲット・
                        // 入れ子ブロックの宣言を含む）を**先に** `slots` へ入れるので、`slots` を引いて
                        // 外れた名前はどの束縛にも当たらない。よってツリーウォークの `get_val`
                        // （`scopes[frame_floor..]` を走査 → `scopes[0]`）と**結果が一致する**
                        // （前段の走査は必ず外れる）。`LoadName` と違い呼び出し元のローカルを覗かないので
                        // `frame_floor` の問題も起きない。未定義時の `NameError: '<name>' is not defined`
                        // も文言まで同一（`Op::LoadGlobal` のミス経路）。
                        None => {
                            self.emit_load_global(name);
                        }
                    }
                }
            }
            // 可変長引数の読み `local::args`（#27）。ツリーウォークは `get_val("local::args")`
            // だが、VM では `compile_fn_inner` が同名で slot を採番しているので slot 読みで足りる。
            // slot が無い＝可変長パラメータを持たない関数での参照＝ツリーウォークでも
            // `NameError` になる形なので、そちらへ委ねる。
            // `local::name` の読み（可変長パラメータの `local::args` など）。
            //
            // ⚠ **`cells` を `slots` より先に引く**（`Expr::Ident` と同じ順序）。
            //   入れ子 `fn` に可変キャプチャされる名前は slot からセルへ昇格し、
            //   **slot は穴として残る**ので、slot だけを見ると読めない or 別物を読む。
            //   `mut ...` の可変長パラメータがまさにこれで、`let ...` は動くのに
            //   `mut ...` だけ `VmForceError` になっていた（B7）。
            Expr::LocalVar(name) => {
                let key = format!("local::{name}");
                if let Some(&i) = self.cells.get(key.as_str()) {
                    self.emit(Op::LoadCell(i));
                } else {
                    match self.slots.get(key.as_str()) {
                        Some(&slot) => self.emit(Op::LoadLocal(slot)),
                        None => {
                            bail_expr("localvar-unbound", expr);
                            return None;
                        }
                    };
                }
            }
            Expr::UnaryOp { op, operand } => {
                // 被演算子は親と同じ深さで始まる（#34）。`-block ->int: …` が該当。
                self.pending = pending;
                self.compile_expr(operand)?;
                self.emit(Op::Un(op.clone()));
            }
            Expr::BinOp { op, left, right, node_id, .. } => match op {
                // 短絡評価: `a and b` / `a or b` は Python 意味論（値を返す）で書き下す。
                BinOp::And => {
                    self.pending = pending;
                    self.compile_expr(left)?;
                    let j = self.emit(Op::JumpIfFalseOrPop(0));
                    // 右辺の評価中は左辺の値が 1 つ積まれている（`JumpIf*OrPop` は
                    // 短絡したときだけ残す＝右辺へ進む経路でも push 済み・#34）。
                    self.pending = pending.map(|d| d + 1);
                    self.compile_expr(right)?;
                    let end = self.here();
                    self.patch_jump(j, end);
                }
                BinOp::Or => {
                    self.pending = pending;
                    self.compile_expr(left)?;
                    let j = self.emit(Op::JumpIfTrueOrPop(0));
                    self.pending = pending.map(|d| d + 1);
                    self.compile_expr(right)?;
                    let end = self.here();
                    self.patch_jump(j, end);
                }
                // 文字列の連結の連なり（3 つ以上・f 文字列）は 1 命令でつなぐ（speed_plan.md 3-4）
                BinOp::Add if self.str_concat_leaves(expr).len() >= 3 => {
                    let leaves = self.str_concat_leaves(expr);
                    for (i, leaf) in leaves.iter().enumerate() {
                        // `i` 番目の部分の評価中は、前の部分が積まれている（#34）
                        self.pending = pending.map(|d| d + i as u16);
                        self.compile_expr(leaf)?;
                    }
                    self.emit(Op::StrConcat(u16::try_from(leaves.len()).ok()?));
                }
                _ => {
                    // 超命令融合（#2）＋型特化（plan A）: 単純オペランドなら LoadLocal…+Bin を1命令に。
                    // ⚠ 融合対象は単純オペランドだけなのでブロック式は来ない（深さ伝播は不要）。
                    if !self.try_emit_test(left, right, op, *node_id, pending)?
                        && !self.try_emit_bin_fused(left, right, op, *node_id)
                    {
                        use crate::type_check::BinOperandKind as K;
                        self.pending = pending;
                        self.compile_expr(left)?;
                        // 右辺の評価中は左辺の値が 1 つ積まれている（#34）。
                        self.pending = pending.map(|d| d + 1);
                        self.compile_expr(right)?;
                        // 融合できない形（属性・添字・呼び出し結果など）でも、注釈が型を確定して
                        // いればスタック版の型特化 op に落とす（#16 段階(b)(iii)）。
                        match self.specialized_bin_kind(op, *node_id, left, right) {
                            Some(K::Int) => self.emit(Op::IntBinSS(op.clone())),
                            Some(K::Float) => self.emit(Op::FloatBinSS(op.clone())),
                            None => self.emit(Op::Bin(op.clone())),
                        };
                    }
                }
            },
            Expr::Attr { object, attr, node_id, .. } => {
                let name_idx = self.add_name(attr);
                // 超命令融合（#16 段階(b)(i)）: レシーバが局所変数なら frame から参照読みする
                // 専用 op に落とし、`Value` clone（Rc refcount 増減）と push/pop を省く。
                if let Some(slot) = self.as_local(object) {
                    self.emit(Op::GetAttrLocal(slot, name_idx, name_idx));
                } else if let Some((slot, inner)) = match object.as_ref() {
                    // `local.a.b`: 途中のインスタンスを積まずに 1 命令で読む（`GetAttrLocal2`・speed_plan.md 3-2）。
                    // ⚠ 途中の読みを照合する（CPython のオブジェクトから読む・#21）なら融合しない
                    Expr::Attr { object: base, attr: inner, node_id: inner_id, .. }
                        if self.annotations.py_read(*inner_id).is_none() =>
                    {
                        self.as_local(base).map(|s| (s, inner))
                    }
                    _ => None,
                } {
                    let inner_idx = self.add_name(inner);
                    self.emit(Op::GetAttrLocal2(slot, inner_idx, name_idx));
                } else {
                    self.compile_expr(object)?;
                    self.emit(Op::GetAttr(name_idx, name_idx));
                }
                // CPython のオブジェクトから読んだ値の照合（型検査が載せたときだけ・open_bugs.md の #21）
                if let Some(ty) = self.annotations.py_read(*node_id).cloned() {
                    let at = self.chunk.py_attr_checks.len() as u32;
                    self.chunk.py_attr_checks.push(ty);
                    self.emit(Op::CheckPyAttr(at, name_idx));
                }
            }
            // 関数呼び出し `func(args)` / メソッド呼び出し `obj.method(args)`。
            Expr::Call { func, args, span, node_id, .. } => {
                if let Expr::Attr { object, attr, .. } = func.as_ref() {
                    // ── メソッド呼び出し ──
                    // #27-b: **レシーバの型を問わない**。実行時の `vm_method_call_other` が
                    // ツリーウォークと同じ統一実装（`eval_method_call_full`）へ委ねるので、
                    // list/str/dict/CsObject/Signal… どれでも同じ結果になる。
                    // 以前は `Value::Instance` 専用経路しか無く `object_is_instance` で
                    // 弾いていた（最上位・関数あわせて 110 件が bail していた）。
                    //
                    // ⚠ `node_id` を必ず渡すこと。FFI 戻り値検査のキーで、落とすと
                    // 外部言語メソッドの検査が VM 経路だけ素通りする。
                    // FFI 境界検査のエラーメッセージ用（#27-b）。ツリーウォークは
                    // `callee_display_name(func)`（= `L.get_int`）と呼び出し位置を渡すので、
                    // 同じものをコンパイル時に作って副表へ置く（op は太らせない）。
                    self.record_ffi_call_info(*node_id, object, attr, span);
                    // ⚠ **レシーバを push するかは引数をコンパイルする前に決める**（#27-c）。
                    // 名前付き引数があると `CallMethodLocal`（frame 直読み融合）は使えないので、
                    // 引数の形を先に見て融合の可否を確定させる。
                    let fuse_slot = if has_named_args(args) { None } else { self.as_local(object) };
                    // レシーバが `let` の名前なら `let self` は共有する（6-1・D-8）。規則は引数と同じ
                    // `arg_is_mutable`（名前でない式は保守的に `mut`）。引数が 32 個なら bit 31 は引数のもの。
                    let recv_bit = if args.len() < 32 && !self.arg_is_mutable(object) {
                        crate::vm::op::MASK_RECV_LET
                    } else {
                        0
                    };
                    if let Some(slot) = fuse_slot {
                        // 超命令融合（#16 段階(b)(i)）: レシーバが局所変数なら push せず frame 直読み。
                        let (mask, _) = self.compile_call_args(args, Some(*node_id))?;
                        let mask = mask | recv_bit | self.disjoint_info_bit(args.len(), *node_id) | self.trivial_bind_bit(args.len(), *node_id);
                        let ni = self.add_name(attr);
                        let id = FastMethod::from_name(attr);
                        self.emit(Op::CallMethodLocal(slot, ni, args.len() as u16, mask, *node_id, id));
                    } else {
                        self.compile_expr(object)?; // receiver を push
                        let (mask, kw) = self.compile_call_args(args, Some(*node_id))?;
                        let mask = mask | recv_bit;
                        let ni = self.add_name(attr);
                        match kw {
                            None => {
                                let mask = mask | self.disjoint_info_bit(args.len(), *node_id) | self.trivial_bind_bit(args.len(), *node_id);
                                let id = FastMethod::from_name(attr);
                                self.emit(Op::CallMethod(ni, args.len() as u16, mask, *node_id, id));
                            }
                            // 名前付き／可変長引数（#27-c）。dispatcher は同じで、
                            // 引数名を `kw_calls` 経由で運ぶだけ。
                            Some(arg_names) => {
                                let i = u32::try_from(self.chunk.kw_calls.len()).ok()?;
                                self.chunk.kw_calls.push(crate::vm::chunk::KwCall {
                                    argc: u16::try_from(args.len()).ok()?,
                                    mut_mask: mask,
                                    name_idx: ni,
                                    // メソッドは call_span=None で呼ぶので span は使わない。
                                    span_idx: 0,
                                    node_id: *node_id,
                                    arg_names,
                                    plan: Default::default(),
                                });
                                self.emit(Op::CallMethodKw(i));
                            }
                        }
                    }
                    return Some(()); // メソッド呼び出しは span 不要
                }
                let site = self.add_span(span); // 関数呼び出しはトレースバック用の呼び出し位置を記録
                // 見えていない名前を呼ぶ（R-1）: ブロックの外の束縛（組み込み・大域）を呼ぶ（open_bugs.md の #9）。
                // `fn f():` の中の `if True: fn float(..)` の後の `float(1)` は組み込みの `float`（型検査も組み込みと見る）。
                // ⚠ 枠（`slots` / `cells`）は見ない。枠にはブロックの中の値が残っている（`Resolution` も見ない: 本体の直下の
                //   宣言より前の読みは、リゾルバが `Local` を付ける）。
                // ⚠ 以前はここで `NameError` にしていた（関数の中だけ。最上位はスコープを積むので組み込みに落ちた）。
                //   外側にも束縛が無ければ、`LoadGlobal` が実行時に `NameError` にする（型検査が先に静的なエラーにする）。
                // 絞り込んだ `Result` の中の関数を呼ぶ（`if f.is_OK(): f(1)`・open_bugs.md #31）: 名前のスロットを直接読む呼び出しにせず、
                // 呼び先の式として読んで（`ResultInner` を通して）呼ぶ
                if let Expr::Ident { name, .. } = func.as_ref() {
                    if func.result_inner().is_some() {
                        self.compile_expr(func)?;
                        let (mask, kw) = self.compile_call_args(args, Some(*node_id))?;
                        let ni = self.add_name(name);
                        return self.emit_call(args.len(), mask, ni, site, *node_id, kw);
                    }
                }
                if let Expr::Ident { name, .. } = func.as_ref() {
                    if self.is_unbound_local(name) {
                        if is_vm_builtin(name) {
                            return self.compile_vm_builtin_call(name, args, site, *node_id);
                        }
                        if let Some(id) = self.type_conversion(name, args) {
                            let ni = self.add_name(name);
                            let (mask, kw) = self.compile_call_args(args, Some(*node_id))?;
                            Self::no_kw(kw)?;
                            let mask = mask | self.disjoint_info_bit(args.len(), *node_id);
                            self.emit(Op::CallType(id, ni, mask, site, *node_id));
                            return Some(());
                        }
                        return self.compile_global_call(name, func.node_id().unwrap_or(0), args, site, *node_id);
                    }
                }
                if let Expr::Ident { name, res: Resolution::Unresolved, .. } = func.as_ref() {
                    // ── VM 対応組み込み（print/range/len）── 評価済み引数で直接呼ぶ。
                    // ローカル slot に同名（シャドウ）がなければ組み込みとして扱う。
                    if is_vm_builtin(name) && !self.slots.contains_key(name) {
                        self.compile_vm_builtin_call(name, args, site, *node_id)?;
                    } else if let Some(&ci) = self.cells.get(name) {
                        // ⚠⚠ **捕捉変数（セル）が関数値を保持している場合**（A7-b）。
                        //    ここが無かったため `f(x)` が下の `emit_callee_load` へ落ち、
                        //    グローバル名として引かれて `NameError: 'f' is not defined` に
                        //    なっていた。**値として読む経路（`Expr::Ident`）は `cells` を
                        //    先に見ている**のに、呼び出し先の解決だけが見ていなかった。
                        //    ⇒ `g = f` と一旦別名に入れれば動く（slot になるため）という
                        //      非対称が出ていた（実測で切り分け）。
                        //    ⚠ **`slots` より先に引く**（セルは slot を持たない。`Expr::Ident`
                        //      と同じ順序にすること）。
                        self.emit(Op::LoadCell(ci));
                        let (mask, kw) = self.compile_call_args(args, Some(*node_id))?;
                        let ni = self.add_name(name);
                        self.emit_call(args.len(), mask, ni, site, *node_id, kw)?;
                    } else if let Some(&slot) = self.slots.get(name) {
                        // ローカル/パラメータが関数値を保持している場合は slot 読み。
                        self.compile_local_call(slot, name, args, site, *node_id)?;
                    } else if name == "Self" && self.self_slot.is_some() {
                        // メソッド本体の `Self(...)`（#27）: レシーバのクラスを積んで通常の
                        // `Call` へ流す（`call_value_evaled` の `Value::Class` アーム＝
                        // ツリーウォークと同一のインスタンス化経路）。
                        self.emit(Op::LoadSelfClass);
                        let (mask, kw) = self.compile_call_args(args, Some(*node_id))?;
                        let ni = self.add_name(name);
                        self.emit_call(args.len(), mask, ni, site, *node_id, kw)?;
                    } else if name == "Self" {
                        // メソッド本体の外の `Self(...)`。**そもそも不正なコード**だが、現状は
                        // bail するので `VmForceError` になる（本来は `NameError: 'Self' is not defined`）。
                        // ⚠ #34 の「必ず失敗する文は bail せず同じ文言を出す」に反している。#56 の
                        // 調査で見つけたが、#56 で削除した `is_builtin_callee` と違い**正しいコードは壊していない**
                        // ので分離した（別タスク）。
                        //
                        // ⚠⚠ **bail を足す前に「bail した先で何が起きるか」を確かめること。**
                        // #33 でツリーウォークへのフォールバックは消えたので **bail ＝ 停止**である。
                        // `is_builtin_callee` はこの取り違えで `parse_ar` を丸ごと殺していた（#55/#56）。
                        if crate::interpreter::tw_stats::enabled() {
                            crate::interpreter::tw_stats::record_bail("callee-builtin", name);
                        }
                        return None;
                    } else if let Some(id) = self.type_conversion(name, args) {
                        // `int(x)` / `float(x)` / `str(x)` / `bool(x)`（speed_plan.md 2-13）
                        let ni = self.add_name(name);
                        let (mask, kw) = self.compile_call_args(args, Some(*node_id))?;
                        Self::no_kw(kw)?; // 位置引数 1 つだけ（`type_conversion` が確かめた）
                        let mask = mask | self.disjoint_info_bit(args.len(), *node_id);
                        self.emit(Op::CallType(id, ni, mask, site, *node_id));
                    } else {
                        // 自由な名前の呼び出し。⚠ **読み側と同じ判定**（`emit_callee_load`）。
                        // デバッガ REPL とモジュール本体・最上位は名前引き、関数本体は
                        // 索引キャッシュ付き `LoadGlobal`。B6 はここが割れていたのが原因。
                        self.compile_global_call(name, func.node_id().unwrap_or(0), args, site, *node_id)?;
                    }
                } else if let Expr::Ident { name, res: Resolution::Global(_), .. } = func.as_ref() {
                    // 解決済みグローバル関数呼び出し（R2-b）。
                    // 分類はリゾルバ済みなので builtin/slots の判定は不要。
                    // ただしデバッグモードは停止スコープの名前引きに合わせる。
                    // ⚠ ここもヘルパ経由（B6）。リゾルバが最上位グローバルと確定した名前なので
                    //    本来 `LoadGlobal` で足りるが、判定を 2 種類持つと再び割れる。
                    self.compile_global_call(name, func.node_id().unwrap_or(0), args, site, *node_id)?;
                } else if let Expr::Ident { name, res: Resolution::Local(slot), .. } = func.as_ref() {
                    // 解決済みローカル関数値の呼び出し。
                    // ⚠ 採番のずれをデバッグビルドで捕まえる（#86）。
                    let s = self.local_slot(name, *slot)?;
                    self.compile_local_call(s, name, args, site, *node_id)?;
                } else if let Expr::TemplateInstantiate { base, type_args } = func.as_ref() {
                    // テンプレート呼び出し `Tmpl[T](args)`（#27-c）。ツリーウォークの
                    // `eval_call` と同じく「base を評価 → `instantiate_template` 本体」。
                    self.compile_expr(base)?;
                    // テンプレート実体化は Arrow 関数なので native 書き戻しは無い（#48）。
                    let (mask, kw) = self.compile_call_args(args, None)?;
                    // 名前付き引数の名前は型引数と同じ番号の副表へ（open_bugs.md #58）
                    let ti = u32::try_from(self.chunk.type_arg_lists.len()).ok()?;
                    self.chunk.type_arg_lists.push(type_args.clone());
                    self.chunk.type_arg_kw_names.push(kw);
                    self.emit(Op::CallTemplate(ti, args.len() as u16, mask));
                } else {
                    // その他の呼び先式（`block:` 式・添字結果・属性以外の任意式）。
                    //
                    // ツリーウォークの `eval_call` も「呼び先式を評価 → `call_value_evaled`」なので、
                    // 素直に **[callee, args...] を積んで `Call`** すればよい（#27-c）。
                    // ⚠ トレースバック表示名は **`<anonymous>`**（`eval_call` の `call_name` が
                    // 識別子以外に付ける名前と揃える。ここを関数名にすると off/auto で出力が食い違う）。
                    self.compile_expr(func)?;
                    let (mask, kw) = self.compile_call_args(args, Some(*node_id))?;
                    let ni = self.add_name("<anonymous>");
                    self.emit_call(args.len(), mask, ni, site, *node_id, kw)?;
                }
            }
            // ── 添字・コレクションリテラル（タスク #5） ──
            Expr::Subscript { object, index, node_id } => {
                // 容器が局所変数なら、積まずに鍵の後で frame から借りて読む（`SubscriptLocal`・speed_plan.md 3-8）。容器を鍵の後に
                // 読むので、鍵の評価が局所変数を束縛し直せない形だけ（そのとき容器は前後で同じ・順は見えない）
                let local = match index.as_ref() {
                    Expr::Slice { .. } => None,
                    _ => self.as_local(object).filter(|_| !Self::may_rebind_locals(index)),
                };
                if let Some(slot) = local {
                    // 鍵が文字列の定数なら、鍵を積まない命令にする（`SubscriptLocalConst`・layout_plan.md 2-4）。
                    // ⚠ 整数の定数（`xs[0]`）は対象にしない（`SubscriptLocal` は内側のループ〔`run_hot`〕が扱う）
                    if let Expr::Str(s) = index.as_ref() {
                        let c = self.add_const(Value::Str(s.clone()));
                        self.emit(Op::SubscriptLocalConst(slot, c));
                    } else {
                        self.compile_expr(index)?;
                        self.emit(Op::SubscriptLocal(slot));
                    }
                    if self.annotations.py_read(*node_id).is_some() {
                        self.emit(Op::CheckPyRead(*node_id));
                    }
                    return Some(());
                }
                self.compile_expr(object)?;
                if let Expr::Slice { begin, end, step } = &**index {
                    self.compile_slice_parts([begin, end, step])?;
                    self.emit(Op::SubscriptSlice);
                } else {
                    self.compile_expr(index)?;
                    self.emit(Op::Subscript);
                }
                // `py_list` / `py_dict` から読んだ要素の照合（型検査が載せたときだけ・pandas_import_plan.md の 2-12）
                if self.annotations.py_read(*node_id).is_some() {
                    self.emit(Op::CheckPyRead(*node_id));
                }
            }
            Expr::Slice { begin, end, step } => {
                self.compile_slice_parts([begin, end, step])?;
                self.emit(Op::BuildSlice);
            }
            Expr::List(items, elem_kind) => {
                // 型検査が決めた配列の種類（`list[float]` は `f64` の配列・2-4 の ②）
                let kind = elem_kind.get();
                let typed = kind != crate::ast::ListElemKind::Val;
                // 展開が無ければ 1 命令
                if items.iter().any(|e| e.is_spread()) {
                    self.compile_seq_spread(items)?;
                    self.emit(Op::SeqFinish(0));
                    if typed {
                        self.emit(Op::PackElems(kind as u8));
                    }
                } else if items.is_empty() && typed {
                    // 型の付いた空の `[]`（`mut xs: list[float] = []`・2-4 の ②）
                    self.emit(Op::BuildEmptyListOf(kind as u8));
                } else {
                    let n = u16::try_from(items.len()).ok()?;
                    for it in items {
                        self.compile_expr(it.expr())?;
                    }
                    self.emit(if typed { Op::BuildListOf(n, kind as u8) } else { Op::BuildList(n) });
                }
            }
            Expr::Tuple(items) => {
                // 展開が無ければ従来どおり 1 命令（**バイトコードを変えない**）。
                if items.iter().any(|e| e.is_spread()) {
                    self.compile_seq_spread(items)?;
                    self.emit(Op::SeqFinish(1));
                } else {
                    let n = u16::try_from(items.len()).ok()?;
                    for it in items {
                        self.compile_expr(it.expr())?;
                    }
                    self.emit(Op::BuildTuple(n));
                }
            }
            Expr::Set(items) => {
                // 展開が無ければ従来どおり 1 命令（**バイトコードを変えない**）。
                if items.iter().any(|e| e.is_spread()) {
                    self.compile_seq_spread(items)?;
                    self.emit(Op::SeqFinish(2));
                } else {
                    let n = u16::try_from(items.len()).ok()?;
                    for it in items {
                        self.compile_expr(it.expr())?;
                    }
                    self.emit(Op::BuildSet(n));
                }
            }
            Expr::Dict(entries, elem_kind) => {
                use crate::ast::DictEntry;
                // 展開が無ければ従来どおり 1 命令（**バイトコードを変えない**）。
                if entries.iter().all(|e| matches!(e, DictEntry::Pair(..))) {
                    let n = u16::try_from(entries.len()).ok()?;
                    for e in entries {
                        let DictEntry::Pair(k, v) = e else { unreachable!("直前で絞り込み済み") };
                        self.compile_expr(k)?;
                        self.compile_expr(v)?;
                    }
                    self.emit(Op::BuildDict(n));
                } else {
                    // `{a: 1, **b, c: 2}` → 連続するペアを束ねた辞書を作り、
                    // 展開元も辞書として `DictMerge` で合成していく。
                    // ⚠ **順序どおりに合成する**（後から来たキーが勝つ）。
                    self.emit(Op::BuildDict(0)); // 合成先
                    let mut run: Vec<(&Expr, &Expr)> = Vec::new();
                    let flush = |c: &mut Self, run: &mut Vec<(&Expr, &Expr)>| -> Option<()> {
                        if run.is_empty() {
                            return Some(());
                        }
                        let n = u16::try_from(run.len()).ok()?;
                        for (k, v) in run.iter() {
                            c.compile_expr(k)?;
                            c.compile_expr(v)?;
                        }
                        c.emit(Op::BuildDict(n));
                        c.emit(Op::DictMerge);
                        run.clear();
                        Some(())
                    };
                    for e in entries {
                        match e {
                            DictEntry::Pair(k, v) => run.push((k, v)),
                            DictEntry::Spread(src) => {
                                flush(self, &mut run)?;
                                self.compile_expr(src)?;
                                self.emit(Op::DictMerge);
                            }
                        }
                    }
                    flush(self, &mut run)?;
                }
                // 型検査が決めた値の配列の種類（`dict[str, float]` は `f64` の配列・2-4 の ③）
                if elem_kind.get() != crate::ast::ListElemKind::Val {
                    self.emit(Op::PackElems(elem_kind.get() as u8));
                }
            }
            // ── ブロック式（値を産む制御構文, Phase V-C） ──
            Expr::Block { stmts, return_type } => {
                let ann = self.add_return_type(return_type);
                self.compile_block_expr(stmts, pending, ann, true)?
            }
            Expr::IfExpr { branches, else_body, return_type } => {
                let ann = self.add_return_type(return_type);
                self.compile_if_expr(branches, else_body, pending, ann)?
            }
            Expr::MatchExpr { subject, arms, return_type } => {
                let ann = self.add_return_type(return_type);
                self.compile_match_expr(subject, arms, pending, ann)?
            }
            // `comprehension` は型検査だけが見る（実行は `return_type` の `list[Any]` のまま）
            Expr::ForExpr { targets, mut_targets, iter, body, return_type, comprehension: _, elem_kind } => {
                let ann = self.add_return_type(return_type);
                self.compile_for_expr(targets, *mut_targets, iter, body, ann, elem_kind.get())?
            }
            Expr::WhileExpr { cond, body, return_type } => {
                let ann = self.add_return_type(return_type);
                self.compile_while_expr(cond, body, ann)?
            }

            // ── 動的型検査（#16 段階(b)(ii)）──
            // 型検査が付けた `CheckBefore` 指示を消費して検査 op を出す。
            // 指示が無い（＝未採番ノード等）場合も**保守的に検査を出す**: 検査を落とす方向へは倒さない。
            Expr::IsType { expr, negated, type_name, .. } => {
                let at = self.direct_operand(expr);
                if at.is_none() {
                    self.compile_expr(expr)?;
                }
                self.emit_type_test(at.unwrap_or(Operand::Stack), type_name, *negated);
            }
            // ⚠ 型検査は `mustbe` / `=>` にいつも `CheckBefore` を付ける。付いていない（注釈の無いコンパイル）なら検査が
            //   要るか判らないので、**検査する**（ツリーウォークと同じ・省く方へは倒さない）。⚠ 以前はここで諦めていた。
            //   ツリーウォークの経路があった頃は安全だったが、#33 の後は `VmForceError` になり、注釈を持たない別のスレッドで
            //   コンパイルする `async` のタスクの本体の `mustbe` が必ず失敗した（known_bugs.md の #14）。
            Expr::MustBe { expr, guard_type, span, .. } => {
                self.compile_expr(expr)?;
                let ni = self.add_name(guard_type);
                let si = self.add_span(span);
                self.emit(Op::MustBe(ni, si));
            }
            Expr::Cast { object, type_name, .. } => {
                self.compile_expr(object)?;
                let ni = self.add_name(type_name);
                self.emit(Op::Cast(ni));
            }

            // それ以外は非対応。
            _ => {
                bail_expr("expr", expr);
                return None;
            }
        }
        Some(())
    }
}
