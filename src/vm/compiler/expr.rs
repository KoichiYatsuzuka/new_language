// vm/compiler/expr.rs — 式のコンパイル（`compile_expr`・**振り分け表**）と、演算・属性の読み。
//
// ⚠ `flow.pending`（式が始まる深さ）は入口で `take()` するので、**直前に設定した親だけ**が値を渡せる。
// ⚠ 注釈（`res`・型）は**最適化ヒントであって意味論の根拠ではない**（#15e）。

use crate::ast::{BinOp, CodeLine, Expr};
use crate::interpreter::Value;
use crate::vm::op::{Op, Operand};

use super::diag::bail_expr;
use super::kinds::str_concat_leaves;
use super::Compiler;

impl Compiler {
    /// 式をコンパイルする。親の型を期待する所へ入れる `new_type` の値（型検査の `as_base` のフラグ・D-17・2-9）は、評価した後で
    /// 親の型の値にする（`Op::NewTypeValue`）。
    pub(super) fn compile_expr(&mut self, expr: &Expr) -> Option<()> {
        if self.annotations.has_as_base() {
            if let Some(steps) = expr.node_id().and_then(|id| self.annotations.as_base_steps(id)) {
                self.compile_read(expr)?;
                self.out.emit(Op::NewTypeValue(steps));
                return Some(());
            }
        }
        // 親の型を期待する所の、`new_type` の値かもしれない式（型検査の `maybe_base` のフラグ・open_bugs.md #44）
        if let Some(list) = expr.node_id().and_then(|id| self.annotations.maybe_base(id)).map(str::to_string) {
            self.compile_read(expr)?;
            let ni = self.out.add_name(&list);
            self.out.emit(Op::NewTypeAsBase(ni));
            return Some(());
        }
        // `int` を期待する所に置いた `uint` の式・算術の `uint` の被演算子（型検査の `uint_to_int` のフラグ・open_bugs.md #1）
        if expr.node_id().is_some_and(|id| self.annotations.is_uint_to_int(id)) {
            self.compile_read(expr)?;
            self.out.emit(Op::UIntToInt);
            return Some(());
        }
        // `__cast__[T]` で変えてから渡す引数（型検査の `arg_casts` のフラグ・open_bugs.md #65 / #66）: 読んだ値の `__cast__[T]()` を呼ぶ
        if let Some(method) = expr.node_id().and_then(|id| self.annotations.arg_cast(id)).map(str::to_string) {
            self.compile_read(expr)?;
            let recv_bit = if self.arg_is_mutable(expr) { 0 } else { crate::vm::op::MASK_RECV_LET };
            let ni = self.out.add_name(&method);
            self.out.emit(Op::CallMethod(ni, 0, recv_bit, 0, crate::interpreter::FastMethod::from_name(&method)));
            return Some(());
        }
        self.compile_read(expr)
    }

    /// [`Self::compile_expr_inner`] に、`if r.is_OK():` で絞り込んだ `Result` の読みの取り出し（`Op::ResultInner`・open_bugs.md #31）
    /// を足したもの。⚠ この読みはスロットを直接読む近道（`as_local` / `load_global_name` / `global_read_name`・呼び先の名前）に載せない。
    fn compile_read(&mut self, expr: &Expr) -> Option<()> {
        self.compile_expr_inner(expr)?;
        if let Some(ok) = expr.result_inner() {
            self.out.emit(Op::ResultInner(ok));
        }
        Some(())
    }

    /// 式の種類ごとの振り分け。
    fn compile_expr_inner(&mut self, expr: &Expr) -> Option<()> {
        // #34: 親が「この式が始まる深さ」を伝えていれば受け取る。ここで奪うので、
        // 明示的に伝え直さない限り子の式は `None`（＝ブロック式内 `break` が bail）になる。
        let pending = self.flow.pending.take();
        match expr {
            Expr::Int(n) => self.out.emit_const(Value::Int(*n)),
            Expr::Float(f) => self.out.emit_const(Value::Float(*f)),
            Expr::Bool(b) => self.out.emit_const(Value::Bool(*b)),
            Expr::Str(s) => self.out.emit_const(Value::Str(s.clone())),
            // 虚数リテラル（#27-c）。`eval` の `ImaginaryLit(f) => Value::Complex(0.0, f)` と同じ。
            Expr::ImaginaryLit(f) => self.out.emit_const(Value::Complex(0.0, *f)),
            // `undefined` リテラル（#27）。`eval` の `Expr::Undefined => Value::Undefined` と同じ。
            Expr::Undefined => self.out.emit_const(Value::Undefined),
            Expr::None => {
                self.out.emit(Op::Nil);
            }
            Expr::MetaInfo(target) => self.emit_meta_info(target),
            Expr::CodeBlock(lines) => self.compile_code_block(lines)?,

            // ── 名前（`ident.rs`） ──
            Expr::Ident { name, res, .. } => self.compile_ident(expr, name, res)?,
            Expr::LocalVar(name) => self.compile_local_var(expr, name)?,
            // 具体化を**値として**使う形（`Stack[int].empty()` / `let make = Stack[str]`・フェーズ10 10-9）。
            // 展開時の単相化が具体クラスを `Stack[int]` という名前で宣言しているので、その名前を
            // 普通の識別子として読む（宣言した枠が関数ならローカル、最上位なら大域）。
            // ⚠ 呼び出しの形（`Stack[int](..)`）は `CallTemplate` のまま（`compile_call`）。
            // `m.Stack[int]`（import したモジュールのテンプレート）は、名前空間の `Stack[int]` を読む（open_bugs.md の #81）。
            Expr::TemplateInstantiate { base, type_args } => match crate::template_subst::instance_expr(base, type_args) {
                Some(instance) => self.compile_expr(&instance)?,
                None => return self.refuse(expr),
            },

            // ── 演算・属性・呼び出し ──
            Expr::UnaryOp { op, operand } => {
                // 被演算子は親と同じ深さで始まる（#34）。`-block ->int: …` が該当。
                self.flow.pending = pending;
                self.compile_expr(operand)?;
                self.out.emit(Op::Un(op.clone()));
            }
            Expr::BinOp { op, left, right, node_id, .. } => self.compile_bin_op(expr, op, left, right, *node_id, pending)?,
            Expr::Attr { object, attr, node_id, .. } => self.compile_attr(object, attr, *node_id)?,
            // `obj::Trait.attr` の読み（#27）。レシーバの種別はコンパイル時に保証せず、
            // `trait_access_evaled` が実行時に検査する（ツリーウォークと同じ 1 実装）。
            Expr::TraitAccess { object, trait_name, attr } => {
                self.compile_expr(object)?;
                let ti = self.out.add_name(trait_name);
                let ai = self.out.add_name(attr);
                self.out.emit(Op::GetTraitAttr(ti, ai));
            }
            Expr::Call { func, args, span, node_id, .. } => self.compile_call(func, args, span, *node_id)?,

            // ── 添字・コレクションリテラル（`collections.rs`） ──
            Expr::Subscript { object, index, node_id } => self.compile_subscript(object, index, *node_id)?,
            Expr::Slice { begin, end, step } => {
                self.compile_slice_parts([begin, end, step])?;
                self.out.emit(Op::BuildSlice);
            }
            Expr::List(items, elem_kind) => self.compile_list(items, elem_kind.get())?,
            Expr::Tuple(items) => self.compile_tuple_or_set(items, 1, Op::BuildTuple)?,
            Expr::Set(items) => self.compile_tuple_or_set(items, 2, Op::BuildSet)?,
            Expr::Dict(entries, elem_kind) => self.compile_dict(entries, elem_kind.get())?,

            // ── ブロック式（値を産む制御構文, Phase V-C・`block_expr.rs`） ──
            Expr::Block { stmts, return_type } => {
                let ann = self.out.add_return_type(return_type);
                self.compile_block_expr(stmts, pending, ann, true)?
            }
            Expr::IfExpr { branches, else_body, return_type } => {
                let ann = self.out.add_return_type(return_type);
                self.compile_if_expr(branches, else_body, pending, ann)?
            }
            Expr::MatchExpr { subject, arms, return_type } => {
                let ann = self.out.add_return_type(return_type);
                self.compile_match_expr(subject, arms, pending, ann)?
            }
            // `comprehension` は型検査だけが見る（実行は `return_type` の `list[Any]` のまま）
            Expr::ForExpr { targets, mut_targets, iter, body, return_type, comprehension: _, elem_kind } => {
                let ann = self.out.add_return_type(return_type);
                self.compile_for_expr(targets, *mut_targets, iter, body, ann, elem_kind.get())?
            }
            Expr::WhileExpr { cond, body, return_type } => {
                let ann = self.out.add_return_type(return_type);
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
                self.out.emit_type_test(at.unwrap_or(Operand::Stack), type_name, *negated);
            }
            // ⚠ 型検査は `mustbe` / `=>` にいつも `CheckBefore` を付ける。付いていない（注釈の無いコンパイル）なら検査が
            //   要るか判らないので、**検査する**（ツリーウォークと同じ・省く方へは倒さない）。⚠ 以前はここで諦めていた。
            //   ツリーウォークの経路があった頃は安全だったが、#33 の後は `VmForceError` になり、注釈を持たない別のスレッドで
            //   コンパイルする `async` のタスクの本体の `mustbe` が必ず失敗した（known_bugs.md の #14）。
            Expr::MustBe { expr, guard_type, span, .. } => {
                self.compile_expr(expr)?;
                let ni = self.out.add_name(guard_type);
                let si = self.out.add_span(span);
                self.out.emit(Op::MustBe(ni, si));
            }
            Expr::Cast { object, type_name, .. } => {
                self.compile_expr(object)?;
                let ni = self.out.add_name(type_name);
                self.out.emit(Op::Cast(ni));
            }

            // それ以外は非対応（依存型の式は型検査の前に消えている）。
            Expr::DebugVar { .. } | Expr::Dep(_) => return self.refuse(expr),
        }
        Some(())
    }

    /// 載せられない式。
    fn refuse(&self, expr: &Expr) -> Option<()> {
        bail_expr("expr", expr);
        None
    }

    /// メタ情報演算子 `^名前`（設計書 §1.5 / 1-3）。展開器（Phase 2）が AST から消すので、
    /// ここへ来たのは**展開が走っていない**証拠。
    ///
    /// ⚠ bail せず `Op::Fail` にする。bail だと `VmForceError` になり、同じコードが
    ///   ツリーウォーク側では MetaError という食い違いになる（`compile_ident` の解放済みの `for` の変数
    ///   と同じ理由）。force_gate も `VmForceError` 0 件を要求している。
    fn emit_meta_info(&mut self, target: &Expr) {
        let name = match target {
            Expr::Ident { name, .. } => Some(name.clone()),
            // `^Box[int]` — 展開時の単相化（タスク 2-8）が置いた宣言 `Box[int]` を引く。
            Expr::TemplateInstantiate { base, type_args } => match &**base {
                Expr::Ident { name, .. } => Some(crate::template_subst::instance_name(name, type_args)),
                _ => None,
            },
            _ => None,
        };
        match name {
            Some(name) => {
                let n = self.out.add_name(&name);
                self.out.emit(Op::MetaInfo(n));
            }
            // それ以外の式は対象にできない。
            None => self
                .out
                .emit_fail("MetaError: `^` takes a declared name or a template instantiation (such as `^Point` or `^Box[int]`)"),
        }
    }

    /// `code:` ブロック（設計書 §1.2・タスク 2-0）。
    /// ⚠ メタ関数の本体は展開器が VM で走らせる。⇒ ここを埋めないと
    ///   メタ関数が 1 つも動かない（`MetaFnDef` の本体は `is_toplevel_compile_target`
    ///   の対象外なので、通常実行ではここへ来ない）。
    fn compile_code_block(&mut self, lines: &[CodeLine]) -> Option<()> {
        let holes = crate::meta_expand::splice_count(lines);
        let ci = self.out.add_const(Value::Code(crate::interpreter::value::ShRc::new(lines.to_vec())));
        if holes == 0 {
            // 穴が無ければただの定数。
            self.out.emit(Op::Const(ci));
            return Some(());
        }
        // ⚠ **出現順に**積む。`fill_splices` は同じ順で取り出す。
        for piece in lines.iter().flat_map(|line| &line.pieces) {
            if let crate::ast::CodePiece::Splice(e) = piece {
                self.compile_expr(e)?;
            }
        }
        self.out.emit(Op::MakeCode(ci));
        Some(())
    }

    /// 二項演算 `expr` = `left <op> right`。`pending` はこの式が始まる深さ（#34）。
    fn compile_bin_op(
        &mut self,
        expr: &Expr,
        op: &BinOp,
        left: &Expr,
        right: &Expr,
        node_id: u32,
        pending: Option<u16>,
    ) -> Option<()> {
        // 左辺の後（右辺の評価中）は左辺の値が 1 つ積まれている（#34）。
        let above_left = pending.map(|d| d + 1);
        // 短絡評価: `a and b` / `a or b` は Python 意味論（値を返す）で書き下す。
        if matches!(op, BinOp::And | BinOp::Or) {
            self.flow.pending = pending;
            self.compile_expr(left)?;
            // `JumpIf*OrPop` は短絡したときだけ残す＝右辺へ進む経路でも push 済み（#34）。
            let j = self.out.emit(if *op == BinOp::And { Op::JumpIfFalseOrPop(0) } else { Op::JumpIfTrueOrPop(0) });
            self.flow.pending = above_left;
            self.compile_expr(right)?;
            self.out.patch_jumps_here(vec![j]);
            return Some(());
        }
        // 文字列の連結の連なり（3 つ以上・f 文字列）は 1 命令でつなぐ（speed_plan.md 3-4）
        let leaves = str_concat_leaves(&self.annotations, expr);
        if leaves.len() >= 3 {
            self.flow.pending = pending;
            let n = self.compile_str_parts(&leaves)?;
            self.out.emit(Op::StrConcat(n));
            return Some(());
        }
        // 超命令融合（#2）＋型特化（plan A）: 単純オペランドなら LoadLocal…+Bin を1命令に。
        // ⚠ 融合対象は単純オペランドだけなのでブロック式は来ない（深さ伝播は不要）。
        if self.try_emit_test(left, right, op, node_id, pending)? || self.try_emit_bin_fused(left, right, op, node_id) {
            return Some(());
        }
        self.flow.pending = pending;
        self.compile_expr(left)?;
        self.flow.pending = above_left;
        self.compile_expr(right)?;
        // 融合できない形（属性・添字・呼び出し結果など）でも、注釈が型を確定して
        // いればスタック版の型特化 op に落とす（#16 段階(b)(iii)）。
        let kind = self.specialized_bin_kind(op, node_id, left, right);
        self.emit_bin_specialized(kind, op);
        Some(())
    }

    /// 連結の部分を左から積み、部分の数を返す（`i` 番目の評価中は前の `i` 個が積まれている・#34）。
    pub(super) fn compile_str_parts(&mut self, parts: &[&Expr]) -> Option<u16> {
        let pending = self.flow.pending.take();
        for (i, e) in parts.iter().enumerate() {
            self.flow.pending = pending.map(|d| d + i as u16);
            self.compile_expr(e)?;
        }
        u16::try_from(parts.len()).ok()
    }

    /// `object.attr` の読み。
    fn compile_attr(&mut self, object: &Expr, attr: &str, node_id: u32) -> Option<()> {
        let name_idx = self.out.add_name(attr);
        // 超命令融合（#16 段階(b)(i)）: レシーバが局所変数なら frame から参照読みする
        // 専用 op に落とし、`Value` clone（Rc refcount 増減）と push/pop を省く。
        if let Some(slot) = self.as_local(object) {
            self.out.emit(Op::GetAttrLocal(slot, name_idx, name_idx));
        } else if let Some((slot, inner)) = self.member_of_local(object) {
            // `local.a.b`: 途中のインスタンスを積まずに 1 命令で読む（`GetAttrLocal2`・speed_plan.md 3-2）。
            let inner_idx = self.out.add_name(inner);
            self.out.emit(Op::GetAttrLocal2(slot, inner_idx, name_idx));
        } else {
            self.compile_expr(object)?;
            self.out.emit(Op::GetAttr(name_idx, name_idx));
        }
        // CPython のオブジェクトから読んだ値の照合（型検査が載せたときだけ・open_bugs.md の #21）
        if let Some(ty) = self.annotations.py_read(node_id).cloned() {
            let at = self.out.chunk.py_attr_checks.len() as u32;
            self.out.chunk.py_attr_checks.push(ty);
            self.out.emit(Op::CheckPyAttr(at, name_idx));
        }
        Some(())
    }

    /// `object` が `局所変数.属性` で、途中の値を積まずに 1 命令で読み書きできれば（`GetAttrLocal2` / `SetAttrLocal2`）、そのスロットと
    /// 属性。⚠ 途中の読みを照合する（CPython のオブジェクトから読む・#21）なら融合しない。
    pub(super) fn member_of_local<'e>(&self, object: &'e Expr) -> Option<(u16, &'e str)> {
        match object {
            Expr::Attr { object: base, attr, node_id, .. } if self.annotations.py_read(*node_id).is_none() => {
                Some((self.as_local(base)?, attr))
            }
            _ => None,
        }
    }
}
