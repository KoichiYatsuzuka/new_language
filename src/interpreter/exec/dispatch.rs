// exec/dispatch.rs — exec のメインディスパッチャ: 文の種類に応じて各専用メソッドへ委譲する。

// ⚠ #58 で `Stmt::Import` の本体（210 行）を `exec/modules.rs` へ移したので、
// このファイルは**もう import 関連の型を一切知らない**（`PathBuf` / `ModuleState` /
// `Value` / `use super::*` はそこでだけ要るものだった）。**ディスパッチ表に必要なオブジェクトだけ**を残す。
use {
    crate::ast::Stmt,
    crate::interpreter::{
        debugger::DbgMode, ExecResult,
        Interpreter, Var,
    },
};

impl Interpreter {
    /// 文（`Stmt`）を実行して `ExecResult` を返す。各 Stmt バリアントを専用メソッドに委譲する。
    pub fn exec(&mut self, stmt: &Stmt) -> Result<ExecResult, String> {
        // 実行時間分布の計測（`--features prof`）: ここから先は「VM の外」。
        // ⚠ 既定ビルドでは消える（#10-a: env 判定だけにすると 11% 退行する）。
        #[cfg(feature = "prof")]
        crate::prof::note_outside();

        // Step-mode check: pause before this statement if the debugger asked us to.
        // Skip the check when we're already inside a break_point (would re-enter).
        if crate::interpreter::debugger::DBG_MODE.with(|m| *m.borrow() != DbgMode::Inactive) {
            if let Some(span) = self.should_pause_at(stmt) {
                self.exec_breakpoint(&span, crate::interpreter::debugger::PauseAt::BeforeStmt)?;
            }
        }

        // 最上位の文は VM で回せることがある（#10-b/#10-c/#10-c2）。
        //
        // ⚠ **各アームに分散させず、ここ 1 箇所に置くこと。** 対象の文種別が増えるたびに
        // アームへ足していくと同じ 3 行が 10 箇所以上に散る。
        // ⚠ **デバッガの `should_pause_at` より後**であること（#1 で直した既存バグと同じ形で、
        // 先に置くと off/auto でステッピングが食い違う）。
        // ⚠ `toplevel_vm_candidate` は**フィールド 3 本の比較だけ**（`#[inline(always)]`）。
        // `exec()` は全文で呼ばれるので、ここに重い判定を足すと全体が遅くなる（#10-a で 11% 実測）。
        if self.toplevel_vm_candidate() {
            if let Some(r) = self.try_run_toplevel_stmt(stmt)? {
                return Ok(r);
            }
        }

        // 診断フック（#10）: ツリーウォークが実際に実行している文を数える。
        // ⚠ **VM 試行より後に置くこと。** 前に置くと「VM へ渡した文」まで数えてしまい、
        // 「ツリーウォークの負荷」という指標の意味が崩れる（#10-c2 で 1,368 件を過大計上した）。
        if crate::interpreter::tw_stats::enabled() {
            crate::interpreter::tw_stats::record_stmt(stmt);
        }

        match stmt {
            // ⚠ ここへ到達したら**メタ関数が展開されずに実行まで来てしまった**ということ。
            //   黙って無視せず明示エラーにする。
            //   ⚠ 展開器が走らない入口はまだある（import 先のモジュール・REPL・デバッガ。
            //     設計書 2-12）。以前の文面「展開器は未実装」は 2-2 の配線で嘘になっていた（3-9）。
            Stmt::MetaFnDef { name, .. } => Err(format!(
                "MetaError: metafunction '{name}' was not expanded \
                 (the compile-time expander does not run in the REPL or the debugger, and a module that uses metafunctions must be imported at the top level)"
            )),
            // ⚠ 装飾子は展開器（Phase 2）が AST から消す。ここへ来たのは展開が走っていない証拠。
            //   ⚠ 名前を出せるときは出す（`!deco` と書いた本人に届く診断にするため）。
            Stmt::MetaDecorated { decorators, .. } => {
                let what = match decorators.first() {
                    Some(crate::ast::Expr::Ident { name, .. }) => format!("`!{name}`"),
                    Some(_) => "this decorator".to_string(),
                    None => "a decorator".to_string(),
                };
                Err(format!(
                    "MetaError: {what} was not expanded \
                     (the compile-time expander does not run in the REPL or the debugger, and a module that uses metafunctions must be imported at the top level)"
                ))
            }
            // ⚠ メタ関数の外の `quote` はパースで弾く（1-6）ので、ここへ来るのは
            //   展開されなかったメタ関数の中身だけ。
            Stmt::TagDef { .. } => Err(crate::dep_syntax::not_lowered()),
            Stmt::Quote(_) => Err(
                "MetaError: `quote` reached run time (it is only valid inside a metafunction, \
                 which the expander removes before the program runs)"
                    .to_string(),
            ),
            Stmt::Expr(expr, ..) => {
                self.eval(expr)?;
                Ok(ExecResult::Normal)
            }
            Stmt::Let(name, ty, expr, _) => self.exec_let(name, ty.as_deref(), expr),
            Stmt::Const(name, ty, expr, _) => {
                if let Some(e) = self.redeclaration_error(name) {
                    return Err(e);
                }
                let value = self.eval(expr)?;
                // 案 B: `float` 注釈なら昇格する（VM の `Op::CoerceFloat` と同じ位置・同じ判断）。
                let value = crate::interpreter::exec::vars::coerce_binding(ty.as_deref(), value);
                self.declare_var(name.clone(), Var::new(value, false));
                Ok(ExecResult::Normal)
            }
            Stmt::Mut(name, ty, expr, _) => {
                if let Some(e) = self.redeclaration_error(name) {
                    return Err(e);
                }
                let value = self.eval(expr)?;
                let value = self.bind_copy(crate::interpreter::BindCopy::DeepCopy, value)?;
                let value = crate::interpreter::exec::vars::coerce_binding(ty.as_deref(), value);
                self.declare_var(name.clone(), Var::new(value, true));
                Ok(ExecResult::Normal)
            }
            Stmt::LetTuple { targets, value, .. } => self.exec_let_tuple(targets, value),
            Stmt::Static(name, expr, span) => self.exec_static_var(name, expr, span),
            Stmt::Assign { name, value, slot, .. } => {
                // スロットキャッシュ命中: スコープ検索なしの直接セル書き込み
                if let Some(idx) = slot.get(self.slot_epoch) {
                    let value = self.eval(value)?;
                    let value = self.assign_copy_cell(&self.global_slot_cells[idx].clone(), value)?;
                    *self.global_slot_cells[idx].borrow_mut() = value;
                    return Ok(ExecResult::Normal);
                }
                let value = self.eval(value)?;
                let value = self.assign_copy_var(name, value)?;
                self.assign_var(name, value)?;
                self.try_fill_slot(name, slot);
                Ok(ExecResult::Normal)
            }
            Stmt::AttrAssign { target, value, span: _ } => {
                let rhs = self.eval(value)?;
                self.attr_assign(target, rhs)?;
                Ok(ExecResult::Normal)
            }
            Stmt::AttrCompoundAssign { target, op, value, span: _ } => {
                self.exec_attr_compound_assign(target, op, value)?;
                Ok(ExecResult::Normal)
            }
            Stmt::CompoundAssign {
                name, op, value, slot, node_id, ..
            } => self.exec_compound_assign(name, op, value, slot, *node_id),
            Stmt::Pass => Ok(ExecResult::Normal),
            Stmt::Field { .. } => Ok(ExecResult::Normal),
            // #33: 制御フロー文は**必ずバイトコード VM が実行する**（ツリーウォークの実装は削除した）。
            // 入口の一覧と根拠は `eval()` の同じアーム（`eval/core.rs`）を参照。
            // ⚠ ここへ来たら配線の穴なので、黙って動かず落とす。
            Stmt::Break(_)
            | Stmt::Continue(_)
            | Stmt::Return(_, _)
            | Stmt::BlockReturn(..)
            | Stmt::LoopYield(_, _)
            | Stmt::If { .. }
            | Stmt::Match { .. }
            | Stmt::While { .. }
            | Stmt::For { .. }
            | Stmt::Block(_)
            | Stmt::Try { .. } => Err(format!(
                "VmForceError: control-flow statement `{}` reached the tree-walk executor",
                crate::stmt_walk::stmt_kind_of(stmt)
            )),
            Stmt::FnDef {
                name,
                template_params,
                params,
                body,
                decorators,
                return_type,
                ..
            } => self.exec_fn_def(name, template_params, params, body, decorators, return_type.as_deref()),
            // ⚠⚠ **到達不能**（bug_fix.md B13）。ジェネレータ本体は必ず VM のチャンクへ載り、
            //    `yield` は段階 A で「`gen` 本体の直下だけ」を静的に保証してある。
            //    以前はここが共有バッファへ積んでいた（先行評価）。
            //    ⚠ 黙って握り潰さず明示的に落とす。素通りさせると「yield が消える」
            //      種類のバグ（B12）を再び見えなくする。
            Stmt::Yield(_, _) => {
                Err("RuntimeError: internal: `yield` outside a generator body".to_string())
            }
            Stmt::GenDef {
                name,
                template_params,
                params,
                body,
                ..
            } => self.exec_gen_def(name, template_params, params, body),
            Stmt::TraitDef { name, body, .. } => self.exec_trait_def(name, body),
            Stmt::ProtocolDef { name, body, .. } => self.exec_protocol_def(name, body),
            Stmt::NewTypeDef { name, original } => self.exec_new_type_def(name, original),
            Stmt::EnumDef { src: _, name, variants, .. } => self.exec_enum_def(name, variants),
            // ⚠ 実行時のフィールド索引は `bases` の名前だけで決まる。`base_args`（基底 trait の具体型引数・タスク 9.9）は、型引数ごとに別の値を
            //   持つ trait の `const` / `static mut` を選ぶのにだけ使う（open_bugs.md #32）。
            Stmt::ClassDef { src: _,
                name,
                template_params,
                bases,
                base_args,
                body,
                decorators,
                dep: _, // クラスのものは、型検査の前に消えている
            } => {
                let r = self.exec_class_def(name, template_params, bases, base_args, body, decorators)?;
                // テンプレートのクラス（`Box[T]`）そのものはメソッドを持たない（具体化した `Box[int]` が持つ・3-25 の ⅲ）
                if template_params.is_empty() {
                    self.bind_native_methods(name, body);
                }
                Ok(r)
            }
            Stmt::Freeze(name, span) => self.exec_freeze(name, span),
            Stmt::Raise { exc, span } => self.exec_raise(exc, span),

            // ⚠ 本体は `exec/modules.rs` の `exec_import`（#58 で 210 行のアームを切り出した）。
            Stmt::Import {
                lang,
                module,
                source_module,
                alias: _,
                body,
                origin,
                bind,
            } => self.exec_import(lang, module, source_module.as_deref(), body, origin, bind.as_ref()),
            Stmt::FromImport {
                lang,
                module,
                source_module: _,
                names,
                body,
                origin,
            } => {
                let ns = self.exec_module(lang, module, body, origin)?;
                self.attach_submodule(module, &ns);
                for (orig_name, alias) in names {
                    let bind_name = alias.clone().unwrap_or_else(|| orig_name.clone());
                    // ⚠ メンバー（再エクスポートを含む）→ サブモジュール（`from pkg import sub`）の順
                    //   （`namespace_member`・CPython と同じ）。
                    let val = self.namespace_member(&ns, orig_name.as_str()).ok_or_else(|| {
                        format!(
                            "ImportError: cannot import name '{}' from '{}'",
                            orig_name,
                            module.join(".")
                        )
                    })?;
                    self.declare_var(bind_name, Var::new(val, false));
                }
                Ok(ExecResult::Normal)
            }
            Stmt::AsyncAssign { target, stmts, .. } => self.exec_async_assign(target, stmts),
            Stmt::BreakPoint { span } => self.exec_breakpoint(span, crate::interpreter::debugger::PauseAt::BreakStmt),
            Stmt::DebugLet(name, expr) => {
                let value = self.eval(expr)?;
                self.dbg.vars.insert(name.clone(), Var::new(value, false));
                Ok(ExecResult::Normal)
            }
            Stmt::EventSubscribe {
                source,
                handler,
                is_once,
                is_async,
                ..
            } => self.exec_event_subscribe(source, handler, *is_once, *is_async),
            Stmt::EventUnsubscribe {
                source, handler, ..
            } => self.exec_event_unsubscribe(source, handler),
        }
    }

    // ---------------------------------------------------------------------------
    // Variable declarations & assignment
    // ---------------------------------------------------------------------------

}
