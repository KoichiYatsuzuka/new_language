// llvm_codegen/tasks.rs — `mng <- async->T: 本体` の本体を、値を返す内部の関数にする（full_compile_plan.md 5-7・D-15）。
//
// 本体は外の関数と別のスレッドで走るので、入れ子の関数と同じく持ち上げる: `{外のシンボル}$async.{番号}`（仮引数 = 本体が使う外の名前）。
// - 外の関数のローカル: 渡すときの値（`let` は写し、`mut` は共有。どちらもタスクの中での代入は外に見えない）
// - モジュールの `mut` の変数: タスクの大域の値で始まる、タスクの中だけの変数（関数から読む大域の値は変わらない・VM と同じ）
// 文は `CB_ASYNC_SUBMIT` にタスクの行（`@_ar_task{番号}`・[`rows_ir`]: 入口と仮引数の名前）と値を渡す。値の写しと、スレッドの用意は exe が行う
// （`callbacks/tasks.rs`・`async_mgr.rs`）。
//
// ⚠ 本体を機械語にできないタスクは、外の関数（か最上位の文）ごと VM に残す。

use super::cells::ClosureRow;
use super::lift::{self, Frame};
use super::*;
use crate::arc_format as a;

/// タスク 1 つ（[`Frame::tasks`]）。
pub(super) struct Task<'a> {
    pub(super) stmt: &'a Stmt,
    pub(super) symbol: String,
    /// 本体が使う外の名前（[`Self::sources`] と同じ順）
    pub(super) params: Vec<Param>,
    /// 値の元（`arc_format` の `TASK_*`）
    pub(super) sources: Vec<i64>,
    pub(super) body: &'a [Stmt],
    /// 本体の中の入れ子の関数の解析
    pub(super) frame: Option<Box<Frame<'a>>>,
}

/// タスクの行 1 つ。
pub(super) struct TaskRow {
    symbol: String,
    /// 仮引数の名前と、値の元（`arc_format` の `TASK_*`）
    params: Vec<(String, i64)>,
}

/// タスクの本体を、ブロック式の値を返す 1 つの文にする: `block_return v` は本体の値になり、最後まで走れば `None`。
///
/// 例: `mng <- async->int: block_return f()` の本体 → `return (block->int: block_return f())`
pub(super) fn lower(stmts: &mut Vec<Stmt>) {
    struct Bodies;
    impl crate::ast_rewrite::Rewriter for Bodies {
        fn stmt(&mut self, s: &mut Stmt) {
            if let Stmt::AsyncAssign { return_type, stmts, .. } = s {
                let value = Expr::Block { stmts: std::mem::take(stmts), return_type: return_type.clone() };
                stmts.push(Stmt::Return(Some(value), crate::token::Span::unknown()));
            }
        }
    }
    crate::ast_rewrite::in_stmts(&mut Bodies, stmts);
}

/// 同じフレームの `async` の文を、出現の順に集める（入れ子の定義とタスクの本体の中へは降りない）。
pub(super) fn sites(stmts: &[Stmt]) -> Vec<&Stmt> {
    use crate::expr_walk::SubPart;
    use crate::stmt_walk::StmtPart;
    fn in_expr<'a>(e: &'a Expr, out: &mut Vec<&'a Stmt>) {
        crate::expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => in_expr(x, out),
            SubPart::Body(b) => out.extend(sites(b)),
            SubPart::ForTarget(_) => {}
        });
    }
    let mut out = Vec::new();
    for s in stmts {
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => in_expr(e, &mut out),
            StmtPart::Control(b) => out.extend(sites(b)),
            StmtPart::AsyncBody(_) => out.push(s),
            StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::TypeBody(_) | StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
        });
    }
    out
}

/// `k` 番目の `async` の文 `stmt` の解析。`outer_names` と `mutability` は、外の関数（シンボル `outer`）の名前とその可変性。
/// 本体を機械語にできなければ、その理由。
pub(super) fn analyze<'a>(
    outer: &str,
    k: usize,
    stmt: &'a Stmt,
    outer_names: &HashSet<String>,
    mutability: &HashMap<String, bool>,
    env: &lift::Env,
) -> Result<Task<'a>, String> {
    let Stmt::AsyncAssign { stmts: body, .. } = stmt else { unreachable!("`sites` lists only `async` statements") };
    let mut names: Vec<String> = crate::interpreter::fn_free_names(&[], body)
        .into_iter()
        .filter(|n| outer_names.contains(n) || env.globals.is_mut(n))
        .collect();
    names.sort();
    let sources: Vec<i64> = names
        .iter()
        .map(|n| match (outer_names.contains(n), mutability.get(n)) {
            (false, _) => a::TASK_GLOBAL,
            (true, Some(true)) => a::TASK_MUT,
            (true, _) => a::TASK_LET,
        })
        .collect();
    let params: Vec<Param> = names
        .iter()
        .zip(&sources)
        .map(|(n, source)| Param {
            name: n.clone(),
            mutable: *source != a::TASK_LET,
            type_ann: lift::capture_ann(body, n, env.annotations),
            default: None,
            variadic: false,
        })
        .collect();
    let symbol = format!("{outer}$async.{k}");
    let frame = lift::analyze(&symbol, &params, body, env)
        .and_then(|f| (env.check)(&params, body, f.as_ref()).map(|()| f))
        .map_err(|why| format!("the body of an `async` task is not compiled: {why}"))?;
    Ok(Task { stmt, symbol, params, sources, body, frame: frame.map(Box::new) })
}

impl TaskRow {
    pub(super) fn new(t: &Task) -> TaskRow {
        TaskRow { symbol: t.symbol.clone(), params: t.params.iter().map(|p| p.name.clone()).zip(t.sources.iter().copied()).collect() }
    }
}

/// タスクの行の IR。行は `{ ptr 入口, i64 仮引数の数, ptr 仮引数の配列 }`、配列の要素は `{ ptr 名前, i64 長さ, i64 値の元 }`
/// （捕まえる名前の配列と同じ並び・[`ClosureRow`]）。読む側は `callbacks/tasks.rs`。
pub(super) fn rows_ir(rows: &[TaskRow], mut name_ptr: impl FnMut(&str) -> String) -> String {
    let mut out = String::new();
    for (k, r) in rows.iter().enumerate() {
        let table = format!("@_ar_task{k}_params");
        let (decl, ptr) = ClosureRow::names_ir(&table, r.params.iter().map(|(n, s)| (n.as_str(), *s)), &mut name_ptr);
        out.push_str(&decl);
        out.push_str(&format!(
            "@_ar_task{k} = private constant {{ ptr, i64, ptr }} {{ ptr @{}_tl, i64 {}, {ptr} }}, align 8\n",
            r.symbol,
            r.params.len(),
        ));
    }
    out
}

impl GenCtx<'_> {
    /// `target <- async: ..` の文。
    pub(super) fn gen_async_submit(&mut self, stmt: &Stmt, target: &str) {
        let key = stmt as *const Stmt as usize;
        let plan = self.frames.get(&self.lift_fn).and_then(|f| f.tasks.get(&key)).cloned();
        let (row, params) = plan.expect("`stmt_eligible` admits only the tasks of the plan");
        let (v, t) = self.gen_expr(&lift::capture_ident(target));
        let mng = self.to_handle(&v, t);
        let values: Vec<String> = params
            .iter()
            .map(|(n, source)| match *source {
                a::TASK_GLOBAL => "0".to_string(),
                _ => {
                    let (v, t) = self.gen_expr(&lift::capture_ident(n));
                    self.to_handle(&v, t)
                }
            })
            .collect();
        let arr = if values.is_empty() { "null".to_string() } else { self.spill_handle_array(&values, "tsk") };
        self.call_cb(CB_ASYNC_SUBMIT, &[format!("ptr @_ar_task{row}"), format!("i64 {mng}"), format!("ptr {arr}"), format!("i32 {}", values.len())]);
    }
}
