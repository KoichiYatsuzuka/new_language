// callbacks/tasks.rs — 生成コードの `mng <- async: ..` の文（full_compile_plan.md 5-7・D-15。書く側は `llvm_codegen/tasks.rs`）。
//
// - 文を走らせたスレッド: `async_submit` が、VM の `Op::AsyncSubmit` と同じ環境（`async_mgr::capture_env`）を作ってタスクを登録する
// - タスクのスレッド: [`NativeTask::run`] が、環境の値を引数にして本体の関数を呼ぶ

use super::closures::CaptureRow;
use super::globals::current_interp;
use super::*;
use crate::arc_format as a;
use crate::interpreter::async_mgr::TaskBody;

/// DLL のタスクの行 1 つ（`llvm_codegen::tasks::rows_ir` が書く並び）。
#[repr(C)]
pub struct TaskRow {
    /// 本体の関数の入口（`TlEntry`）
    entry: usize,
    n: i64,
    /// 仮引数の名前と、値の元（`arc_format` の `TASK_*`）
    params: *const CaptureRow,
}

/// タスクの本体の関数。スレッドを越えて送る。
pub(crate) struct NativeTask {
    entry: usize,
    /// 仮引数の名前。値は環境の同じ名前のもの
    params: Vec<String>,
}

/// `async_submit`: ハンドル `mng` の `AsyncManager` に、行 `row` のタスクを登録する。`values` は仮引数の値のハンドル（大域のものは使わない）。
pub(super) extern "C-unwind" fn ar_async_submit(row: *const TaskRow, mng: i64, values: *const i64, n: i32) {
    let Some(interp) = current_interp("submitting an async task") else { return };
    // SAFETY: 行と名前は DLL の定数で、生成コードは行と同じ数の値を渡す
    let (task, captured) = unsafe {
        debug_assert_eq!((*row).n, i64::from(n), "the row and the call list the same names");
        let params = if n == 0 { &[] } else { std::slice::from_raw_parts((*row).params, n as usize) };
        let name = |p: &CaptureRow| native_str(p.name, p.len as i32, "captured name").unwrap_or_default().to_string();
        let captured: Vec<(String, Value, bool)> = params
            .iter()
            .enumerate()
            .filter(|(_, p)| p.kind != a::TASK_GLOBAL)
            .map(|(i, p)| (name(p), clone_value_at(*values.add(i)), p.kind == a::TASK_MUT))
            .collect();
        (NativeTask { entry: (*row).entry, params: params.iter().map(name).collect() }, captured)
    };
    if let Err(e) = interp.submit_async_task(clone_value_at(mng), TaskBody::Native(task), captured) {
        set_native_error(e);
    }
}

impl NativeTask {
    /// 本体を、環境 `vars`（名前・値・可変か）の値で走らせる。
    pub(crate) fn run(self, interp: &mut Interpreter, vars: &[(String, Value, bool)]) -> Result<Value, String> {
        let is_outermost = enter_native_call(interp as *mut Interpreter);
        let value = |p: &String| vars.iter().find(|(n, ..)| n == p).map(|(_, v, _)| v.clone());
        let handles: Vec<i64> =
            self.params.iter().map(|p| push_handle(value(p).expect("the environment holds every name the task uses"))).collect();
        // SAFETY: `entry` は DLL が行に書いた `_tl` の入口で、環境がその DLL を持つ
        let r = unsafe { call_tl_entry(self.entry, handles.as_ptr(), handles.len() as i32, None) };
        crate::interpreter::native_api::drop_task_frame();
        take_tl_result(r, is_outermost)
    }
}
