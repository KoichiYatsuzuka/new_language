// exec/native_body.rs — モジュールの本体（最上位の文の並び）を走らせる。`.arc` の DLL があれば、DLL の初期化関数が順に進める
// （full_compile_plan.md 5-3・D-10）。
//
// 初期化関数 `ar_module_body(ptr run) -> i32`（`llvm_codegen::module_init`）は、最上位の文を順に進め、文ごとにコールバック
// `module_stmt`（`native_api/callbacks/module_init.rs`）で [`ModuleRun::step`] を呼ぶ。文の機械語にした部分（`toplevel_code`）の入口の並びを渡す:
// - 定義文（`fn` / `class` / `enum`）: 定義の中の式（`const`・`static mut`・enum の値・装飾子）。クラスや関数の値を組み立てるのは
//   これまでの処理（`exec/definitions.rs`）で、式を評価するときだけその入口を呼ぶ（[`Interpreter::native_definition_value`]）
// - 変数の宣言（`let` / `mut` / `const`）: 右辺の値。束縛は [`Interpreter::declare_toplevel`]（5-4・D-11）
// - ほかの文: 文の全体（5-4）
// 入口が空の文（機械語にならない文）は、`step` の処理（VM）が走らせる。
//
// ⚠ 生成コードが書いた文の並びと、読んだ本体の並びが同じことを、番号と名前（`toplevel_code::stmt_label`）で確かめる。違えばエラーにする
//   （別の文を走らせない）。本体が長いのは、import する側が使うテンプレートの具体化を展開器が後ろに足したときだけ。
// ⚠ 初期化関数を持たない DLL（5-3 より前の `.arc`・`import[rs]` の中継）と、DLL の無いモジュールは、ここの繰り返しが順に走らせる。

use crate::ast::Stmt;
use crate::interpreter::{ExecResult, Interpreter};

/// 最上位の文 1 つを走らせる処理（入口のファイルと import したモジュールで違う）。
pub(crate) type StmtStep<'a> = &'a mut dyn FnMut(&mut Interpreter, &Stmt) -> Result<ExecResult, String>;

impl Interpreter {
    /// モジュールの本体 `body` を、`step` で 1 文ずつ順に走らせる。エラーか捕まえられない `raise`（`Ok(Raise)`）で止まる。
    ///
    /// 呼ぶ前に、今の大域をモジュールのものにし、DLL があれば結び付けておくこと（`begin_native_defs` / `begin_entry_native`）。
    pub(crate) fn run_module_stmts(&mut self, body: &[Stmt], step: StmtStep<'_>) -> Result<ExecResult, String> {
        let done = match self.run_native_body(body, step)? {
            BodyRun::Raised(r) => return Ok(r),
            BodyRun::Done(n) => n,
        };
        for stmt in &body[done..] {
            if let r @ ExecResult::Raise(_) = step(self, stmt)? {
                return Ok(r);
            }
        }
        Ok(ExecResult::Normal)
    }
}

/// [`Interpreter::run_native_body`] の答え。
enum BodyRun {
    /// 先頭からこの数の文を走らせ終えた
    Done(usize),
    /// 捕まえられない `raise` で止まった
    Raised(ExecResult),
}

#[cfg(feature = "native")]
mod bound {
    use super::*;
    use crate::ast::Expr;
    use crate::interpreter::native_api;
    use crate::interpreter::Value;
    use crate::toplevel_code::{is_package_import, stmt_label, toplevel_code, ToplevelCode, UNNAMED_IMPORT};

    /// 定義文の中の式と、その値を計算する機械語の入口（`_tl`）。
    pub(crate) type DefinitionEntry = (*const Expr, usize);

    /// 初期化関数が進めているモジュールの本体。生成コードはポインタを受け取ってコールバックへ渡すだけで、中は見ない。
    pub(crate) struct ModuleRun<'a> {
        interp: *mut Interpreter,
        body: &'a [Stmt],
        step: StmtStep<'a>,
        /// 走らせ終えた文の数
        done: usize,
        /// 生成コードが進めた文の数（[`Self::run_helpers`] の分だけ `done` より少ない）
        steps: usize,
        /// 止まった理由（エラーか `raise`）。初期化関数は状態だけを返す
        stopped: Option<Result<ExecResult, String>>,
    }

    impl ModuleRun<'_> {
        /// `index` 番目の文（生成コードが書いた名前 `label`）を走らせる。`entries` は文の部分ごとの機械語の入口（無ければ 0・
        /// `toplevel_code` の順）。止まるなら偽（理由は `stopped`）。
        pub(crate) fn step(&mut self, index: usize, label: &str, entries: &[usize]) -> bool {
            match self.step_result(index, label, entries) {
                Ok(ExecResult::Raise(e)) => self.stopped = Some(Ok(ExecResult::Raise(e))),
                Ok(_) => {
                    (self.done, self.steps) = (self.done + 1, index + 1);
                    return true;
                }
                Err(e) => self.stopped = Some(Err(e)),
            }
            false
        }

        /// `label` の文の手前にある、生成コードが最上位の文に数えていない文を走らせる:
        /// - メソッドの具体化のために置いた関数（1 つのモジュールだけをコンパイルした `.arc`。取り込む側も足すので・
        ///   `nested_templates::is_instance_helper`）
        /// - パッケージを先に読み込む文（`toplevel_code::is_package_import`。古い `.arc` は `UNNAMED_IMPORT` の名前で数えている）
        fn run_helpers(&mut self, label: &str) -> Result<ExecResult, String> {
            let uncounted = |s: &&Stmt| match is_package_import(s) {
                true => label != UNNAMED_IMPORT,
                false => crate::nested_templates::is_instance_helper(s) && stmt_label(s) != label,
            };
            while let Some(s) = self.body.get(self.done).filter(uncounted) {
                // SAFETY: `step_result` と同じ
                let interp = unsafe { &mut *self.interp };
                if let r @ ExecResult::Raise(_) = (self.step)(interp, s)? {
                    return Ok(r);
                }
                self.done += 1;
            }
            Ok(ExecResult::Normal)
        }

        fn step_result(&mut self, index: usize, label: &str, entries: &[usize]) -> Result<ExecResult, String> {
            if index == self.steps {
                if let r @ ExecResult::Raise(_) = self.run_helpers(label)? {
                    return Ok(r);
                }
            }
            let found = self.body.get(self.done).filter(|_| index == self.steps);
            let shown = found.map_or("nothing".to_string(), stmt_label);
            let same = found.map(|s| (s, toplevel_code(s))).filter(|(s, c)| {
                let named = shown == label || label == UNNAMED_IMPORT && matches!(s, Stmt::Import { .. });
                named && c.entries() == entries.len()
            });
            let Some((stmt, code)) = same else {
                return Err(format!(
                    "NativeError: the compiled code does not match the module: statement {} is '{label}' in the compiled code and '{shown}' in the source (compile the module again)",
                    index + 1
                ));
            };
            // SAFETY: `run_native_body` が渡した、生きているインタープリター。初期化関数を呼んでいる間、ほかに使う者はいない
            let interp = unsafe { &mut *self.interp };
            let exprs = match code {
                ToplevelCode::Definition(exprs) => exprs,
                // デバッガで進めているときは VM で走らせる（文と行ごとに止まれるように）
                ToplevelCode::Declaration(_) | ToplevelCode::Statement if entries[0] == 0 || crate::interpreter::debugger::dbg_active() => {
                    return (self.step)(interp, stmt);
                }
                ToplevelCode::Declaration(_) => {
                    interp.forget_error_site();
                    let value = interp.call_toplevel_part(entries[0])?;
                    return interp.declare_toplevel(stmt, value).map(|()| ExecResult::Normal);
                }
                ToplevelCode::Statement => {
                    interp.forget_error_site();
                    return interp.call_toplevel_part(entries[0]).map(|_| ExecResult::Normal);
                }
            };
            let given = exprs.iter().zip(entries).filter(|(_, &f)| f != 0).map(|(e, &f)| (*e as *const Expr, f)).collect();
            let outer = std::mem::replace(&mut interp.definition_entries, given);
            let result = (self.step)(interp, stmt);
            let unused = std::mem::replace(&mut interp.definition_entries, outer);
            match result {
                // 定義が評価しなかった式の入口が残った: `toplevel_code` と定義の処理がずれている
                Ok(ExecResult::Normal) if !unused.is_empty() => {
                    Err(format!("NativeError: '{label}' did not evaluate {} of its compiled values", unused.len()))
                }
                other => other,
            }
        }
    }

    impl Interpreter {
        /// 今のモジュールの DLL が初期化関数を持てば、それで `body` を走らせる。持たなければ何もしない（`Done(0)`）。
        pub(super) fn run_native_body(&mut self, body: &[Stmt], step: StmtStep<'_>) -> Result<BodyRun, String> {
            let Some(init) = self.native_module_body() else { return Ok(BodyRun::Done(0)) };
            let mut run = ModuleRun { interp: self, body, step, done: 0, steps: 0, stopped: None };
            // SAFETY: `init` は今のモジュールの DLL の初期化関数で、`run` は呼び出しの間生きている
            let status = unsafe { init((&raw mut run).cast()) };
            match (status, run.stopped) {
                (0, None) => Ok(BodyRun::Done(run.done)),
                (_, Some(Ok(raised))) => Ok(BodyRun::Raised(raised)),
                (_, Some(Err(e))) => Err(e),
                (s, None) => Err(format!("NativeError: the module initialisation stopped with status {s} and no error")),
            }
        }

        /// 定義の中の式 `expr` に機械語の入口があれば、それで値を計算する。無ければ `None`（呼ぶ側が VM で評価する）。
        pub(crate) fn native_definition_value(&mut self, expr: &Expr) -> Option<Result<Value, String>> {
            let i = self.definition_entries.iter().position(|(e, _)| std::ptr::eq(*e, expr))?;
            let (_, entry) = self.definition_entries.swap_remove(i);
            Some(self.call_toplevel_part(entry))
        }

        /// 最上位の文の部分の関数を呼ぶ。`entry` は引数の無い `_tl` の入口。
        fn call_toplevel_part(&mut self, entry: usize) -> Result<Value, String> {
            let outermost = native_api::enter_native_call(self);
            // SAFETY: `entry` は `.arc` の生成コードの、引数の無い `_tl`
            let h = unsafe { native_api::call_tl_entry(entry, std::ptr::null(), 0, None) };
            let failed = match native_api::take_error() {
                None if h == native_api::TL_EXCEPTION => {
                    Some("NativeError: a compiled top-level statement reported an exception but none is pending".to_string())
                }
                e => e,
            };
            match failed {
                Some(e) => {
                    native_api::abort_native_call(outermost);
                    Err(e)
                }
                None => Ok(native_api::exit_native_call(h, outermost)),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// 生成コードが書いた並びと本体が違えば、文を走らせずに止まる。定義が使わなかった入口が残っても止まる。
        #[test]
        fn a_different_module_is_stopped() {
            let body = [Stmt::Pass, Stmt::EnumDef { name: "E".into(), variants: vec![("A".into(), Some(Expr::Int(1)))], doc: None, src: None }];
            let reason = |index: usize, label: &str, entries: &[usize]| {
                let mut interp = Interpreter::new();
                let mut ran = 0;
                let mut step = |_: &mut Interpreter, _: &Stmt| {
                    ran += 1;
                    Ok(ExecResult::Normal)
                };
                let mut run = ModuleRun { interp: &raw mut interp, body: &body, step: &mut step, done: 1, steps: 1, stopped: None };
                let go_on = run.step(index, label, entries);
                let why = match run.stopped {
                    Some(Err(e)) => e,
                    _ => String::new(),
                };
                (go_on, ran, why)
            };
            assert_eq!(reason(1, "enum E", &[0]), (true, 1, String::new()));
            // 名前・部分の数・番号（走らせ終えた文の次でない・本体より後）の違い
            for (index, label, entries) in [(1, "enum F", &[0][..]), (1, "enum E", &[]), (0, "statement", &[0]), (2, "statement", &[0])] {
                let (go_on, ran, why) = reason(index, label, entries);
                assert!(!go_on && ran == 0 && why.contains("does not match the module"), "{index} {label}: {why}");
            }
            let (go_on, ran, why) = reason(1, "enum E", &[8]);
            assert!(!go_on && ran == 1 && why.contains("did not evaluate 1 of its compiled values"), "{why}");
        }
    }
}

#[cfg(feature = "native")]
pub(crate) use bound::{DefinitionEntry, ModuleRun};

/// 評価コア（`native` なし）は DLL を読まない。
#[cfg(not(feature = "native"))]
impl Interpreter {
    fn run_native_body(&mut self, _body: &[Stmt], _step: StmtStep<'_>) -> Result<BodyRun, String> {
        Ok(BodyRun::Done(0))
    }

    pub(crate) fn native_definition_value(
        &mut self,
        _expr: &crate::ast::Expr,
    ) -> Option<Result<crate::interpreter::Value, String>> {
        None
    }
}
