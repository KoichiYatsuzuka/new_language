// vm/compiler/loops.rs — `for` / `while`（文と式で共有する 1 反復の形）と、ループ変数・反復子のスロット。
//
// ⚠ temp は LIFO。取る順（ループ変数 → 受け皿 → ほか）と返す順（逆）を崩さないこと。

use crate::ast::{CallArg, Expr, Resolution, Stmt};
use crate::vm::op::Op;

use super::decls::nested_fn_free_names;
use super::diag::{bail, is_vm_builtin};
use super::Compiler;

/// 開いている `for` のループ変数の置き場所（[`Compiler::open_for_targets`]）。
pub(super) struct ForTargets<'a> {
    names: &'a [String],
    /// `for mut` か。
    mutable: bool,
    /// 1 歩の命令が要素を書く slot（変数が 1 つならその変数の slot、ほかは受け皿）。
    step_slot: u16,
    /// 受け皿の temp を取ったか。
    has_sink: bool,
    /// 分解先（`names` と同じ順・`_` は `None`）。分解しなければ空。
    unpack: Vec<Option<u16>>,
    /// 入れ子の関数が捕まえる変数の（セル index, 要素を受けた slot）。
    cells: Vec<(u16, u16)>,
}

impl Compiler {
    /// `for t in iter: body` の文（#27）。
    pub(super) fn compile_for(&mut self, targets: &[String], mut_targets: bool, iter: &Expr, body: &[Stmt]) -> Option<()> {
        let vars = self.open_for_targets(targets, mut_targets, body)?;
        // イテレータ（組み込みの `range(..)` なら数のスロット）を取得して temp slot に格納する。
        let head = self.emit_for_head(iter, targets.len())?;
        let entry_base = self.flow.stmt_base;
        self.compile_for_rounds(&head, &vars, entry_base, |c| c.compile_scope(targets, body))?;
        self.free_for_head(&head);
        self.close_for_targets(vars);
        Some(())
    }

    /// `for` の 1 反復（文と式で共有）: 1 歩の命令・ループ変数の束縛・`body`・先頭へ戻る。`entry_base` は `LoopCtx::entry_base`。
    /// `break` と反復の終わりは、出した命令の直後へ跳ぶ。
    pub(super) fn compile_for_rounds<R>(
        &mut self,
        head: &ForHead,
        vars: &ForTargets,
        entry_base: Option<u16>,
        body: impl FnOnce(&mut Self) -> Option<R>,
    ) -> Option<R> {
        // loop_start: ForIter（ForRange）で next。EndOfIteration なら exit へ、要素なら target へ束縛。
        let loop_start = self.out.here();
        let step_ip = self.out.emit(head.step(vars.step_slot, 0)); // exit は後でパッチ
        self.emit_for_target_binds(step_ip, vars);
        // 入れ子の関数が捕まえる `for mut` の変数は反復ごとに新しいセルへ（#77）
        self.emit_for_cell_binds(&vars.cells);
        // continue は次の ForIter へ戻る
        let r = self.compile_loop_body(loop_start, entry_base, body)?;
        // ForIter の exit_ip をバックパッチ（patch_jump は Jump 系専用なので手動）。
        self.out.chunk.code[step_ip] = head.step(vars.step_slot, self.out.here());
        Some(r)
    }

    /// `while` の条件と 1 反復（文と式で共有）。`break` と条件の偽は、出した命令の直後へ跳ぶ。
    pub(super) fn compile_while_rounds<R>(
        &mut self,
        cond: &Expr,
        entry_base: Option<u16>,
        body: impl FnOnce(&mut Self) -> Option<R>,
    ) -> Option<R> {
        let start = self.out.here();
        self.compile_expr(cond)?;
        let jf = self.out.emit(Op::JumpIfFalse(0));
        // continue はここ（条件先頭）へ戻る。
        let r = self.compile_loop_body(start, entry_base, body)?;
        self.out.patch_jumps_here(vec![jf]);
        Some(r)
    }

    /// ループの本体 `body` をコンパイルし、先頭 `start` へ戻る。`break` の飛び先は、出した命令の直後（ループの末尾）。
    fn compile_loop_body<R>(
        &mut self,
        start: u32,
        entry_base: Option<u16>,
        body: impl FnOnce(&mut Self) -> Option<R>,
    ) -> Option<R> {
        self.flow.push_loop(start, entry_base);
        // 本体はこのループ入口の深さで走る（#34）。
        let r = self.with_stmt_base(Some(0), body)?;
        self.out.emit(Op::Jump(start));
        let ctx = self.flow.loops.pop()?;
        self.out.patch_jumps_here(ctx.break_jumps);
        Some(r)
    }

    // ── ループ変数 ──

    /// ループ変数を、本体の間だけ専用の temp slot に置く（文と式で共有）。[`Self::close_for_targets`] と対。
    ///
    /// ⚠⚠ Arrow の `for` 変数はブロックスコープで、ツリーウォークは反復ごとにスコープを push して宣言する
    /// （ループを抜けると見えない）。名前ごとに 1 slot の flat モデルでこれを表現するため、**本体の間だけ**
    /// `slots` の対応を temp slot へ差し替える（規則 2・B4）。
    ///    以前は「外側の同名を覆う場合」だけだったので、覆わないループ変数は
    ///    関数フレームの slot をそのまま取り、**ループを抜けても読めてしまった**:
    ///      fn f() -> int:
    ///          for i in range(3): ...
    ///          return i        # 2 が返っていた
    ///    最上位では名前引きが失敗して NameError になるので、**同じコードが
    ///    関数内か最上位かで振る舞いを変えていた**（B4 のケース b vs c/h）。
    /// ⚠ `for` 式（内包表記）も同じ。片方だけ直すと、内包表記だけが別の規則になる（この非対称が実際に穴だった:
    ///   関数内の `[v * 2 for v in range(3)]` の後で `v` が読めていた）。
    ///
    /// 受け皿の temp が要るのは 2 通り（#27-c）:
    ///  - 複数ターゲット `for k, v in ...` … 要素をいったん受けてから分解する
    ///  - 捨てターゲット `for _ in ...`   … `_` は `SlotTable::declare` が slot を振らない
    ///    （`let _ = e` は値を捨てるため）が、`ForIter` には**書き込み先が要る**
    pub(super) fn open_for_targets<'a>(&mut self, names: &'a [String], mutable: bool, body: &[Stmt]) -> Option<ForTargets<'a>> {
        if names.is_empty() {
            bail("for-no-target", None);
            return None;
        }
        // 差し替えは `slot_of`（下の `step_slot` / `unpack` の算出）より**前**に行う必要がある。
        for t in names.iter().filter(|t| *t != "_") {
            let fresh = self.out.alloc_temp()?;
            self.names.take_for_target(t, fresh, mutable);
        }
        let unpacks = names.len() > 1;
        let has_sink = unpacks || names[0] == "_";
        let step_slot = if has_sink { self.out.alloc_temp()? } else { self.names.slot_of(&names[0])? };
        let mut unpack: Vec<Option<u16>> = Vec::new();
        if unpacks {
            for t in names {
                // `_` は捨てるので `None`
                unpack.push(if t == "_" { None } else { Some(self.names.slot_of(t)?) });
            }
        }
        // 入れ子の関数が捕まえる `for mut` の変数のセル（#77）。⚠ 受けた slot を引いた後に取る（名前がセルに入ると `slot_of` は引けない）
        let cells = if mutable { self.take_for_cells(names, step_slot, &unpack, body)? } else { Vec::new() };
        Some(ForTargets { names, mutable, step_slot, has_sink, unpack, cells })
    }

    /// ループを抜けた後の [`Self::open_for_targets`] の後始末（temp を割り当てと逆順に返し、名前を外す）。
    pub(super) fn close_for_targets(&mut self, vars: ForTargets) {
        if vars.has_sink {
            self.out.free_temp();
        }
        for name in vars.names.iter().rev().filter(|t| *t != "_") {
            self.names.release_for_target(name);
            self.out.free_temp();
        }
    }

    /// 1 歩の命令（位置 `step_ip`）の直後の、ループ変数の束縛（D-11・2-10）。
    ///
    /// - `for mut x in ..`: 要素を `mut` の宣言と同じく写して束縛する（`StoreLocalDeepCopy`・Arrow の値は `let` の
    ///   リストの要素を書き換えない。Python のオブジェクトは写しても同じオブジェクトを指す）
    /// - `mut` と書かない 1 つの変数: `ForIter` がそのまま束縛し、要素が Python のオブジェクトのときだけエラーにする（位置を
    ///   `implicit_for_targets` に控える・普通のループに命令を足さない）
    /// - `mut` と書かない分解（`for k, v in ..`）: 各変数を `StoreLocalImplicit` で受ける（Python のオブジェクトならエラー）
    fn emit_for_target_binds(&mut self, step_ip: usize, vars: &ForTargets) {
        if vars.unpack.is_empty() {
            let name = &vars.names[0];
            if name == "_" {
                return;
            }
            if vars.mutable {
                self.out.emit(Op::LoadLocal(vars.step_slot));
                self.out.emit(Op::StoreLocalDeepCopy(vars.step_slot));
            } else {
                let n = self.out.add_name(&format!("for:{name}"));
                self.out.chunk.implicit_for_targets.push((step_ip as u32, n));
            }
            return;
        }
        // タプル分解: 要素を push して**逆順**に StoreLocal で受ける（pop は末尾から）。
        // `ForIterPair` は 2 つの値を積んである（3-7）
        if !matches!(self.out.chunk.code[step_ip], Op::ForIterPair(..)) {
            self.out.emit(Op::UnpackTuple(vars.step_slot, vars.names.len() as u16));
        }
        for (name, slot) in vars.names.iter().zip(&vars.unpack).rev() {
            match slot {
                Some(slot) if vars.mutable => self.out.emit(Op::StoreLocalDeepCopy(*slot)),
                Some(slot) => {
                    let n = self.out.add_name(&format!("for:{name}"));
                    self.out.emit(Op::StoreLocalImplicit(*slot, n))
                }
                None => self.out.emit(Op::Pop), // `for k, _ in ...` の捨て要素
            };
        }
    }

    /// `for mut` のループ変数のうち、本体の入れ子の関数が捕まえるものに、このループ専用のセルを取る（open_bugs.md #77）。
    /// 返すのは（セル index, 要素を受けた slot）のレイアウトで、[`Self::emit_for_cell_binds`] が反復の始めにセルへ移す。
    ///
    /// Arrow のブロックのスコープでは、ループ変数は反復ごとに新しい変数（利用者の決定 2026-12-18・A 案）。`for mut` の変数を捕まえた
    /// 関数は、その反復の変数をセルで共有する（その反復の中の書き込みは互いに見える）が、次の反復の変数は別のセルになる（CPython の
    /// 「最後の値」と違う）。⚠ 以前は temp のスロットを捕まえられず、ループを含む関数が `VmForceError` だった。
    /// ⚠ セルは関数の枠の大域のセル（外側の `mut` と同じ名前でも）と分ける: ループの後で同じ名前を宣言し直したとき、最後の反復の
    ///   セルへ書き込まない。
    fn take_for_cells(&mut self, names: &[String], step_slot: u16, unpack: &[Option<u16>], body: &[Stmt]) -> Option<Vec<(u16, u16)>> {
        let free = nested_fn_free_names(body);
        let mut out = Vec::new();
        for (i, name) in names.iter().enumerate().filter(|(_, t)| *t != "_" && free.contains(*t)) {
            let cell = u16::try_from(self.out.chunk.n_cells).ok()?;
            self.out.chunk.n_cells += 1;
            self.names.take_for_cell(name, cell);
            out.push((cell, unpack.get(i).copied().flatten().unwrap_or(step_slot)));
        }
        Some(out)
    }

    /// 反復の始め（ループ変数を束縛した直後）に、[`Self::take_for_cells`] のセルを新しいセルに取り替えて要素を移す（open_bugs.md #77）。
    fn emit_for_cell_binds(&mut self, cells: &[(u16, u16)]) {
        for &(idx, slot) in cells {
            self.out.emit(Op::FreshCell(idx));
            self.out.emit(Op::TakeLocal(slot));
            self.out.emit(Op::StoreCell(idx));
        }
    }

    // ── 反復子 ──

    /// `for` の反復子のスロットを取り、`iter` を評価して入れる。⚠ スロットは
    /// [`Self::free_for_head`] で返す（temp は LIFO）。
    ///
    /// 組み込みの `range(..)`（位置引数 1〜3 個）なら、リストを作らずに数のスロットを 3 つ取り（`ForRangePrep`・1 歩は `ForRange`・
    /// speed_plan.md 3-8）、ほかは反復子のスロットを 1 つ取る（`GetIter`・1 歩は `ForIter`）。
    /// ⚠ 組み込みかの判定は `Expr::Call` が `CallBuiltin` を出す判定と同じ（局所の束縛を見る）。大域の利用者の束縛は
    ///   `ForRangePrep` が実行時に見て、`CallBuiltin` と同じく利用者の `range` を呼ぶ。
    ///
    /// `n_targets` はループ変数の数。2 つで `range` でなければ、1 歩は 2 つの値を積む `ForIterPair`（3-7）。
    pub(super) fn emit_for_head(&mut self, iter: &Expr, n_targets: usize) -> Option<ForHead> {
        if let Some(args) = self.builtin_range_args(iter) {
            let slot = self.out.alloc_temp()?;
            self.out.alloc_temp()?; // slot + 1: stop
            self.out.alloc_temp()?; // slot + 2: step
            for a in &args {
                self.compile_expr(a)?;
            }
            self.out.emit(Op::ForRangePrep(slot, args.len() as u16));
            return Some(ForHead { slot, step: ForStep::Range });
        }
        let slot = self.out.alloc_temp()?;
        if n_targets != 2 || self.emit_items_iter(iter)?.is_none() {
            self.compile_expr(iter)?;
            self.emit_get_iter(iter);
        }
        self.out.emit(Op::StoreLocal(slot));
        let step = if n_targets == 2 { ForStep::Pair } else { ForStep::One };
        Some(ForHead { slot, step })
    }

    /// `iter` が引数の無い `<式>.items()` なら、レシーバが辞書のときに組のリストを作らない反復子の入口（`DictItems`・speed_plan.md
    /// 3-7）を出す。違う形なら何も出さずに `Some(None)`。レシーバが辞書でなければ、`Expr::Call` と同じメソッド呼び出しと `GetIter`。
    fn emit_items_iter(&mut self, iter: &Expr) -> Option<Option<()>> {
        let Expr::Call { func, args, span, node_id, .. } = iter else { return Some(None) };
        let Expr::Attr { object, attr, .. } = func.as_ref() else { return Some(None) };
        if attr != "items" || !args.is_empty() || self.annotations.py_iter(*node_id).is_some() {
            return Some(None);
        }
        self.record_ffi_call_info(*node_id, object, attr, span);
        let recv_bit = if self.arg_is_mutable(object) { 0 } else { crate::vm::op::MASK_RECV_LET };
        self.flow.pending = None;
        self.compile_expr(object)?;
        let dict_items = self.out.emit(Op::DictItems(0));
        let mask = recv_bit | self.disjoint_info_bit(0, *node_id) | self.trivial_bind_bit(0, *node_id);
        let name = self.out.add_name(attr);
        self.out.emit(Op::CallMethod(name, 0, mask, *node_id, crate::interpreter::FastMethod::from_name(attr)));
        self.out.emit(Op::GetIter);
        self.out.chunk.code[dict_items] = Op::DictItems(self.out.here());
        Some(Some(()))
    }

    /// [`Self::emit_for_head`] が取ったスロットを返す。
    pub(super) fn free_for_head(&mut self, head: &ForHead) {
        for _ in 0..if head.step == ForStep::Range { 3 } else { 1 } {
            self.out.free_temp();
        }
    }

    /// `iter` が組み込みの `range(..)` の呼び出し（位置引数 1〜3 個）なら、その引数。
    fn builtin_range_args<'e>(&self, iter: &'e Expr) -> Option<Vec<&'e Expr>> {
        let Expr::Call { func, args, .. } = iter else { return None };
        let Expr::Ident { name, res: Resolution::Unresolved, .. } = func.as_ref() else { return None };
        // `Expr::Call` の `CallBuiltin` と同じ判定（見えていない名前は従来の経路が `NameError` にする）
        if name != "range" || !is_vm_builtin(name) || self.names.slots.contains(name) || self.names.is_unbound_local(name) {
            return None;
        }
        // CPython のオブジェクトの照合を載せた式は従来の経路（`GetIterChecked`）
        if iter.node_id().is_some_and(|n| self.annotations.py_iter(n).is_some()) {
            return None;
        }
        if args.is_empty() || args.len() > 3 {
            return None;
        }
        args.iter()
            .map(|a| match a {
                CallArg::Positional(e) => Some(e),
                _ => None,
            })
            .collect()
    }

    /// `for` の反復子を作る命令。CPython のオブジェクトから取り出す要素に型検査が型を載せていれば照合つき（`GetIterChecked`・
    /// pandas_import_plan.md の 2-12）、ほかは今までどおり `GetIter`（バイトコードを変えない）。
    fn emit_get_iter(&mut self, iter: &Expr) {
        match iter.node_id().filter(|n| self.annotations.py_iter(*n).is_some()) {
            Some(n) => self.out.emit(Op::GetIterChecked(n)),
            None => self.out.emit(Op::GetIter),
        };
    }
}

/// `for` の反復子のスロット（[`Compiler::emit_for_head`]）。
pub(super) struct ForHead {
    slot: u16,
    step: ForStep,
}

/// `for` の 1 歩の形。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ForStep {
    /// 反復子から 1 つ（`ForIter`）。
    One,
    /// 反復子から 2 つの値（`for a, b in ..`・`ForIterPair`・speed_plan.md 3-7）。
    Pair,
    /// 組み込みの `range(..)`: 数のスロットが `slot..slot + 3`（`ForRangePrep` / `ForRange`・3-8）。
    Range,
}

impl ForHead {
    /// 1 歩の命令（`exit` が飛び先）。
    fn step(&self, target: u16, exit: u32) -> Op {
        match self.step {
            ForStep::One => Op::ForIter(self.slot, target, exit),
            ForStep::Pair => Op::ForIterPair(self.slot, target, exit),
            ForStep::Range => Op::ForRange(self.slot, target, exit),
        }
    }
}
