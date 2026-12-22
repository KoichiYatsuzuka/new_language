// vm/compiler/fuse.rs — **1 命令に融合できる読みと演算**: 局所変数・大域・定数を積まずに読む命令と、型特化した演算を選ぶ。
//
// ⚠ 融合できないときは**何も出さない**（表にも積まない）で偽・`None` を返す。呼ぶ側が普通の命令列を出す。

use crate::ast::{BinOp, ConstLit, Expr, Resolution};
use crate::interpreter::Value;
use crate::type_check::BinOperandKind as K;
use crate::vm::op::{Op, Operand};

use super::kinds::{as_const_lit, gate_bin_kind, may_rebind_locals, pair_kind};
use super::Compiler;

impl Compiler {
    /// 積まずに読める式か（何も出さない）: 局所変数か、定数。
    pub(super) fn is_direct_read(&self, e: &Expr) -> bool {
        as_const_lit(e).is_some() || matches!(e, Expr::Str(_) | Expr::None) || self.as_local(e).is_some()
    }

    /// 式が「単純なローカル読み」なら slot を返す（超命令の融合判定, #2）。
    /// `LoadLocal` に落ちる形（`Resolution::Local` / slot 表に載る未解決 `Ident`）のみ。
    /// debug_mode では融合しない（未解決 `Ident` は `LoadName` に落ちるため）。
    /// `Resolution::Global` は対象外（`_` に落ちる）。
    pub(super) fn as_local(&self, e: &Expr) -> Option<u16> {
        if self.mode.is_debug_repl() {
            return None;
        }
        // `new_type` の値を親の型の値にする読み（2-9）・`uint` を `int` にする読み（open_bugs.md #1）は `compile_expr` が
        // `NewTypeValue` / `UIntToInt` を足すので、スロットを直接読まない
        if e.node_id().is_some_and(|id| self.annotations.converts_value(id)) {
            return None;
        }
        // 絞り込んだ `Result` の読み（open_bugs.md #31）も `compile_expr` が `ResultInner` を足すので、スロットを直接読まない
        if e.result_inner().is_some() {
            return None;
        }
        match e {
            // `static mut` / セル変数は slot を持たない（#27-d）。融合の対象外。
            // 見えていない名前（R-1）も融合しない。`compile_expr` のアームが `NameError` にする。
            Expr::Ident { name, .. }
                if self.names.is_shared(name) || self.names.is_unbound_local(name) =>
            {
                None
            }
            Expr::Ident { name, res: Resolution::Local(slot), .. } => self
                .names
                .local_slot(name, *slot)
                .filter(|s| !self.names.cell_by_slot.contains_key(s)),
            Expr::Ident { name, res: Resolution::Unresolved, .. } => self.names.slots.get(name),
            _ => None,
        }
    }

    /// 局所変数の型注釈から二項演算の特化種別を導出する（#16 段階 E）。
    ///
    /// 両オペランドが**同一プリミティブの型注釈を持つ局所変数**のときだけ種別を返す。
    /// リテラル（`Expr::Int`/`Expr::Float`）は型が自明なので相方に合わせて認める。
    /// テンプレート実体化後の関数のように「AST には具体型が書かれているが注釈テーブルは
    /// 原型を指している」ケースを拾うのが目的。
    pub(super) fn local_operand_kind(
        &self,
        left: &Expr,
        right: &Expr,
    ) -> Option<K> {
        let (l, r) = (self.expr_prim(left)?, self.expr_prim(right)?);
        // 両方がリテラルなら特化しても意味が無い（定数同士）。
        if as_const_lit(left).is_some() && as_const_lit(right).is_some() {
            return None;
        }
        pair_kind(l, r)
    }

    /// 左辺が **slot 番号で与えられる** 場合の特化種別（複合代入 `x <op>= e` 用・#2b）。
    /// `local_operand_kind` の左辺を「式」から「slot」に替えただけで、判断基準は同一。
    pub(super) fn slot_operand_kind(
        &self,
        slot: u16,
        right: &Expr,
    ) -> Option<K> {
        pair_kind(self.names.slots.prim(slot)?, self.expr_prim(right)?)
    }

    /// 式のプリミティブ型名。局所変数は型注釈から、数値リテラルは自明な型から。
    pub(super) fn expr_prim(&self, e: &Expr) -> Option<&'static str> {
        match e {
            Expr::Int(_) => Some("int"),
            Expr::Float(_) => Some("float"),
            Expr::Ident { konst, .. } if konst.get().is_some() => match konst.get() {
                Some(ConstLit::Int(_)) => Some("int"),
                Some(ConstLit::Float(_)) => Some("float"),
                _ => None,
            },
            _ => self.names.slots.prim(self.as_local(e)?),
        }
    }

    /// 注釈が「両オペランド int/float 確定」かつ型特化してよい op なら、その種別を返す（#16 段階(b)）。
    ///
    /// 許可する op は種別ごとに違う。`apply_binop` に対応するアームが存在するものだけを特化し、
    /// それ以外（float の `//`・`%` など）は汎用パスに委ねてエラー処理を一箇所に保つ。
    /// ゼロ除算は特化側が `None` を返して汎用へ落ちるので、op としては許可してよい。
    pub(super) fn specialized_bin_kind(
        &self,
        op: &BinOp,
        node_id: u32,
        left: &Expr,
        right: &Expr,
    ) -> Option<K> {
        let kind = match self.annotations.binop_kind(node_id) {
            Some(k) => k,
            // 注釈が無いときは**局所変数の型注釈**から導出する（#16 段階 E）。
            //
            // テンプレート実体化では `subst_params` が param の型注釈を具体型へ置き換える
            // （`fn add[T](a: T, b: T)` → `add[int]` なら `a: int, b: int`）が、
            // node-id は原型からコピーされるため注釈テーブルは**型変数のままの原型**を指す。
            // そこで実体化後の AST に書かれている型注釈を直接見る。
            // 注釈テーブルが届かない箇所（import 先モジュール等）にも同じ理由で効く。
            //
            // 特化 op は実行時型が想定外なら汎用へフォールバックするので、
            // この導出が外れていても**結果は変わらない**（速度の無駄が出るだけ）。
            None => self.local_operand_kind(left, right)?,
        };
        gate_bin_kind(kind, op)
    }

    pub(super) fn specialized_bin_kind_slot(
        &self,
        op: &BinOp,
        node_id: u32,
        slot: u16,
        right: &Expr,
    ) -> Option<K> {
        let kind = match self.annotations.binop_kind(node_id) {
            Some(k) => k,
            None => self.slot_operand_kind(slot, right)?,
        };
        gate_bin_kind(kind, op)
    }

    /// 命令が借りて読む場所（[`Operand`]・speed_plan.md 3-14）: 局所変数か定数なら、その場所（何も出さない）。ほかは `None`。
    pub(super) fn direct_operand(&mut self, e: &Expr) -> Option<Operand> {
        if let Some(slot) = self.as_local(e) {
            return Some(Operand::Local(slot));
        }
        let value = match e {
            Expr::Str(s) => Value::Str(s.clone()),
            Expr::None => Value::None,
            e => as_const_lit(e)?,
        };
        // 定数の番号が収まらない巨大な関数は積む
        let at = u16::try_from(self.out.chunk.consts.len()).ok()?;
        self.out.add_const(value);
        Some(Operand::Const(at))
    }

    /// `e` が [`Operand::Member`] で読める式（`大域の名前.属性`）なら、名前と属性（何も出さない）。
    fn member_parts<'a>(&self, e: &'a Expr) -> Option<(&'a str, &'a str)> {
        match e {
            // ⚠ CPython のオブジェクトから読んで照合する属性（#21）は `CheckPyAttr` を通すので、ここでは読まない
            // `new_type` の値を親の型の値にする読み（2-9）・`uint` を `int` にする読み（#1）も `compile_expr` を通す
            Expr::Attr { object, attr, node_id, .. }
                if self.annotations.py_read(*node_id).is_none() && !self.annotations.converts_value(*node_id) =>
            {
                Some((self.load_global_name(object)?, attr))
            }
            _ => None,
        }
    }

    /// [`Self::direct_operand`] か、`大域の名前.属性`（`Operand::Member`）。⚠ 後者は読むのに失敗しうるので、書いた順に読めるところで
    /// だけ使う。
    fn last_operand(&mut self, e: &Expr) -> Option<Operand> {
        if let Some((name, attr)) = self.member_parts(e) {
            let at = u16::try_from(self.out.chunk.global_members.len()).ok()?;
            let global = self.out.add_global_ref(name);
            let attr = self.out.add_name(attr);
            self.out.chunk.global_members.push(crate::vm::chunk::GlobalMember {
                global,
                attr,
                class_addr: Default::default(),
                at: Default::default(),
            });
            return Some(Operand::Member(at));
        }
        self.direct_operand(e)
    }

    /// 識別子の読みが `LoadGlobal` になるなら、その名前（何も出さない）。
    /// ⚠⚠ `compile_expr` の `Expr::Ident` のアームと同じ順・同じ判定に保つこと（違えば別の記憶域を読む）。分からない形は `None`
    ///   （融合しない側）に倒す。
    fn load_global_name<'a>(&self, e: &'a Expr) -> Option<&'a str> {
        let Expr::Ident { name, res, .. } = e else { return None };
        let elsewhere = self.mode.is_debug_repl()
            || e.result_inner().is_some() // 中の値を取り出す読み（#31）は `compile_expr` を通す
            || self.annotations.converts_value(e.node_id().unwrap_or(0)) // 値の部分・`uint` → `int`（2-9・#1）も
            || self.names.is_unbound_local(name)
            || self.names.is_shared(name)
            || self.names.is_released(name)
            || as_const_lit(e).is_some();
        let global = match res {
            Resolution::Local(_) => false,
            Resolution::Global(_) => true,
            Resolution::Unresolved => !self.names.slots.contains(name) && !self.reads_by_name() && name != "Self",
        };
        (!elsewhere && global).then_some(name)
    }

    /// 式が **`LoadGlobal` に落ちる読み**なら、その名前を返す（**副作用なし**・#70）。
    ///
    /// ⚠⚠ **判定は `compile_expr` の `Expr::Ident` アームと同じでなければならない。**
    /// あちらは cells → statics → `Resolution::Local` → `Resolution::Global` の順に見るので、
    /// ここでも **cells / statics を明示的に除く**（`Resolution::Global` は `Local` と排他）。
    /// 間違えると**別の記憶域を読む**（`static mut` のセルは `Interpreter::static_cells` にある）。
    ///
    /// ⚠ `CompileMode::DebugRepl` は名前引き（`LoadName`）なので融合しない。
    fn global_read_name<'a>(&self, e: &'a Expr) -> Option<&'a str> {
        // 最上位の `const` の読みは定数（speed_plan.md 2-14）
        // 中の値を取り出す読み（open_bugs.md #31）は `compile_expr` を通す
        // 値の部分を取り出す読み・`uint` を `int` にする読み（2-9・#1）も
        if self.mode.is_debug_repl()
            || as_const_lit(e).is_some()
            || e.result_inner().is_some()
            || self.annotations.converts_value(e.node_id().unwrap_or(0))
        {
            return None;
        }
        match e {
            Expr::Ident { name, res: Resolution::Global(_), .. }
                if !self.names.is_shared(name) => Some(name),
            _ => None,
        }
    }

    /// `==` / `!=` / `in` / `not in` を [`Op::Test`] として出せれば出して `true`（speed_plan.md 3-14）。ほかの演算子と、型が `int` /
    /// `float` に決まった比較（`specialized_bin_kind`・内側のループが扱う）は何も出さずに `false`。
    /// `pending` は `compile_expr` と同じ（この式を評価するときの積み場の深さ）。
    pub(super) fn try_emit_test(&mut self, left: &Expr, right: &Expr, op: &BinOp, node_id: u32, pending: Option<u16>) -> Option<bool> {
        if !matches!(op, BinOp::Eq | BinOp::NotEq | BinOp::In | BinOp::NotIn)
            || self.specialized_bin_kind(op, node_id, left, right).is_some()
        {
            return Some(false);
        }
        // 左を積まずに右の後で読むのは、右の評価が局所変数を束縛し直せないときだけ（`大域.属性` は、右も積まずに読むときだけ）
        // ⚠ 番号が収まらない巨大な関数では、右を積まずに読めるとは限らない
        let fits = |n: usize| n < usize::from(u16::MAX);
        let right_is_direct = fits(self.out.chunk.consts.len() + 1)
            && fits(self.out.chunk.global_members.len() + 1)
            && (self.is_direct_read(right) || self.member_parts(right).is_some());
        let a = if right_is_direct {
            self.last_operand(left)
        } else if may_rebind_locals(right) {
            None
        } else {
            self.direct_operand(left)
        };
        if a.is_none() {
            self.flow.pending = pending;
            self.compile_expr(left)?;
        }
        let b = self.last_operand(right);
        if b.is_none() {
            self.flow.pending = pending.map(|d| d + a.is_none() as u16);
            self.compile_expr(right)?;
        }
        self.out.emit(Op::Test(op.clone(), a.unwrap_or(Operand::Stack), b.unwrap_or(Operand::Stack)));
        Some(true)
    }

    /// `match` の `case <式>:` の照合 `subject == 式` を出す（結果の真偽値を積む）。`subject` は値を入れた一時のスロット。文と式の `match` が
    /// 共有する。
    /// 整数・小数のリテラルなら型特化の命令にする（内側のループが扱う・speed_plan.md 3-14。値の種類が違えば今までと同じ比較）。
    pub(super) fn emit_case_test(&mut self, subject: u16, pattern: &Expr) -> Option<()> {
        match as_const_lit(pattern) {
            Some(v @ Value::Int(_)) => {
                let c = self.out.add_const(v);
                self.out.emit(Op::IntBinLC(subject, c, BinOp::Eq));
                return Some(());
            }
            Some(v @ Value::Float(_)) => {
                let c = self.out.add_const(v);
                self.out.emit(Op::FloatBinLC(subject, c, BinOp::Eq));
                return Some(());
            }
            _ => {}
        }
        let b = self.last_operand(pattern);
        if b.is_none() {
            self.compile_expr(pattern)?;
        }
        // 一時のスロットはパターンの評価で変わらない（名前が無い）
        self.out.emit(Op::Test(BinOp::Eq, Operand::Local(subject), b.unwrap_or(Operand::Stack)));
        Some(())
    }

    /// 二項演算 `left <op> right` を超命令へ融合できれば emit して `true`（#2 ＋ plan A 型特化）。
    /// `local <op> local` → `BinLocalLocal`、`local <op> リテラル` → `BinLocalConst`。
    /// さらに注釈が「両オペランド int/float 確定」かつ対応 op（Add/Sub/Mul・比較）なら**型特化 op**
    /// （`IntBinLL`/`FloatBinLC` 等）を emit（タグ検査・op ディスパッチ・clone を削減）。
    /// 型特化 op は実行時型が想定外なら**汎用へフォールバック**するので、注釈が古くても健全。
    /// 融合できなければ `false`（呼び出し側が通常経路 `LoadLocal…; Bin` を出す）。意味論は不変。
    pub(super) fn try_emit_bin_fused(&mut self, left: &Expr, right: &Expr, op: &BinOp, node_id: u32) -> bool {
        if let Some(a) = self.as_local(left) {
            let kind = self.specialized_bin_kind(op, node_id, left, right);
            return self.emit_bin_fused_slot(a, kind, right, op);
        }
        // ⚠ #70: 左辺が slot でなくても、**最上位のグローバル**なら融合できる。
        // それまでは `LoadGlobal; LoadGlobal; IntBinSS` の 3 命令に落ちており、
        // 同じループが fn の中より **2.3〜2.5x 遅かった**（`bench_toplevel_loop.ar`）。
        self.try_emit_bin_fused_global(left, right, op, node_id)
    }

    /// 左辺が slot と確定している二項演算を 1 命令へ融合 emit する（`try_emit_bin_fused` の中核）。
    /// 右辺が局所変数なら `*BinLL`、定数リテラルなら `*BinLC`。どちらでもなければ `false` を返し、
    /// 呼び出し側が通常経路（オペランドを積んでから `Bin`/`*BinSS`）を出す。
    ///
    /// **評価順について**: 融合後はスタックへ積まず frame から左辺を読むので、形の上では
    /// 「右辺を用意してから左辺を読む」順になる。ただし融合する右辺は局所変数読みか定数
    /// リテラルのみで**副作用が無い**ため、観測される値は融合前と同一（`CallMethodLocal` と同じ理由）。
    pub(super) fn emit_bin_fused_slot(
        &mut self,
        a: u16,
        kind: Option<K>,
        right: &Expr,
        op: &BinOp,
    ) -> bool {
        if let Some(b) = self.as_local(right) {
            match kind {
                Some(K::Int) => self.out.emit(Op::IntBinLL(a, b, op.clone())),
                Some(K::Float) => self.out.emit(Op::FloatBinLL(a, b, op.clone())),
                None => self.out.emit(Op::BinLocalLocal(a, b, op.clone())),
            };
            true
        } else if let Some(cv) = as_const_lit(right) {
            let ci = self.out.add_const(cv);
            match kind {
                Some(K::Int) => self.out.emit(Op::IntBinLC(a, ci, op.clone())),
                Some(K::Float) => self.out.emit(Op::FloatBinLC(a, ci, op.clone())),
                None => self.out.emit(Op::BinLocalConst(a, ci, op.clone())),
            };
            true
        } else {
            false
        }
    }

    /// 最上位グローバル同士（またはグローバル＋定数）の二項演算を融合する（#70）。
    ///
    /// ⚠ **int 特化が確定しているときだけ**融合する。`Float` / 型不明のグローバル版 op は
    /// 足していない — op を増やすほど `Op` のサイズ余裕と命令列のキャッシュ密度を削るので、
    /// **実測で効くと分かった形（int のループ制御）だけ**に絞ってある。
    ///
    /// ⚠⚠ **判定を全部済ませてから表に積む**。`add_global_ref` / `add_const` は
    /// 副作用（表への push）を持つので、途中で諦めると**使われない枠が残る**。
    fn try_emit_bin_fused_global(
        &mut self,
        left: &Expr,
        right: &Expr,
        op: &BinOp,
        node_id: u32,
    ) -> bool {
        if self.specialized_bin_kind(op, node_id, left, right) != Some(K::Int) {
            return false;
        }
        let Some(lname) = self.global_read_name(left).map(str::to_string) else {
            return false;
        };
        // グローバル `<op>` グローバル
        if let Some(rname) = self.global_read_name(right).map(str::to_string) {
            let ga = self.out.add_global_ref(&lname);
            let gb = self.out.add_global_ref(&rname);
            self.out.emit(Op::IntBinGG(ga, gb, op.clone()));
            return true;
        }
        // グローバル `<op>` 定数
        if let Some(cv) = as_const_lit(right) {
            let ga = self.out.add_global_ref(&lname);
            let ci = self.out.add_const(cv);
            self.out.emit(Op::IntBinGC(ga, ci, op.clone()));
            return true;
        }
        false
    }

    /// `x <op>= e` の左辺が**最上位グローバル**のとき、読み＋二項演算を 1 命令へ融合する（#70）。
    ///
    /// 成功すると**結果がスタックに 1 つ積まれた状態**で返るので、呼び出し側が `StoreGlobal` を出す。
    /// ⚠ 融合しないときは**何も emit しない**（副作用なしで `false`）。
    ///
    /// ⚠ 左辺が `LoadGlobal` に落ちることは呼び出し側が `StoreTarget::Global` で確かめている
    /// （書きが `scopes[0]` なら読みも `emit_load_global` — 従来の経路がそう組んでいる）。
    pub(super) fn try_emit_compound_fused_global(
        &mut self,
        name: &str,
        right: &Expr,
        op: &BinOp,
        node_id: u32,
    ) -> bool {
        if self.annotations.binop_kind(node_id) != Some(K::Int) {
            return false;
        }
        if let Some(rname) = self.global_read_name(right).map(str::to_string) {
            let ga = self.out.add_global_ref(name);
            let gb = self.out.add_global_ref(&rname);
            self.out.emit(Op::IntBinGG(ga, gb, op.clone()));
            return true;
        }
        if let Some(cv) = as_const_lit(right) {
            let ga = self.out.add_global_ref(name);
            let ci = self.out.add_const(cv);
            self.out.emit(Op::IntBinGC(ga, ci, op.clone()));
            return true;
        }
        false
    }

    /// スタック上位 2 値への二項演算を、型特化つきで emit する（#2b）。
    /// `kind` が決まらなければ動的ディスパッチの `Bin`。属性複合代入の 2 経路で共有する。
    pub(super) fn emit_bin_specialized(&mut self, kind: Option<K>, op: &BinOp) {
        match kind {
            Some(K::Int) => self.out.emit(Op::IntBinSS(op.clone())),
            Some(K::Float) => self.out.emit(Op::FloatBinSS(op.clone())),
            None => self.out.emit(Op::Bin(op.clone())),
        };
    }
}
