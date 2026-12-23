// async_mgr.rs — AsyncStatus, AsyncManagerData, threading logic
//
// Each async task captures the caller's scope: mut variables are shared by Rc reference
// (allowing mutation propagation), let variables are deep-cloned.  The task runs in a
// dedicated OS thread via std::thread::spawn and sends its result back through an mpsc channel.  AsyncManagerData::try_schedule starts new
// threads whenever a slot is free (up to num_thread), and poll_completed
// harvests finished threads via try_recv.

use std::collections::VecDeque;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc, Arc,
};

use crate::ast::Stmt;

use super::{ClassValue, Interpreter, Value, Var};
use crate::live_tasks::LiveTaskGuard;

// ---------------------------------------------------------------------------
// AsyncStatus
// ---------------------------------------------------------------------------

/// 非同期タスクの進行状態を表す列挙型。
#[derive(Debug, Clone, PartialEq)]
pub enum AsyncStatus {
    /// スレッドスロットが空くのを待機中。
    Waiting,
    /// スレッドが起動して実行中。
    Running,
    /// タスクが完了（成功またはエラー）。結果は `results` / `error_list` に格納済み。
    Done,
}

// ---------------------------------------------------------------------------
// Thread-boundary wrappers
//
// Value uses Rc<RefCell<...>> internally, which is not Send.  `let` values are deep-cloned before crossing the
// thread boundary, so the worker owns its copy exclusively.
// ⚠ `mut` values are shared by reference **by specification** (ffi_value_exchange_plan.md 7-20, `clone_for_task`):
// a task mutating a `mut` list changes the caller's list. Nothing synchronises that sharing, so the caller and a task
// mutating the same value at the same time is a data race — SendableEnv only asserts Send, it does not make the
// sharing safe. Thread-bound values (files, AsyncManager, Signal, EventLoop) are never shared (7-19).
// The reference counts and borrow flags of shared values are kept atomic (object_memory_plan.md D-2 / 2-7):
// `clone_for_task` marks a `mut` value and everything reachable from it as shared, and values stored into a shared
// list / dict / instance are marked too (`value/share_mark.rs`). Values counted by `Rc` (tuples, sets, functions,
// classes) cannot carry the mark; their counts are still racy (open_bugs.md).
// ---------------------------------------------------------------------------

/// タスクへ送る環境（名前空間の分離・2026-09-26）。
///
/// ⚠⚠ **見えている名前だけでは足りない。** タスクの中で呼んだ関数は、自分を定義したモジュールの
/// 大域で名前を引く（`FnValue::globals`）。以前はワーカーに大域が 1 つも無く、メインの関数が
/// メインの `const` を引くだけで `NameError` になっていた（実測・名前空間の分離の前から）。
/// ⇒ 各モジュールの大域も（`capture_env` と同じ複製規則で）送り、ワーカーの同じ添字に置く。
pub(super) struct TaskEnv {
    /// 見えている名前（現関数のローカル＋今の大域）。
    pub(super) vars: Vec<(String, Value, bool)>,
    /// 各モジュールの大域（添字は `Interpreter::global_scopes` と同じ・0 がメイン）。
    pub(super) globals: Vec<Vec<(String, Value, bool)>>,
    /// タスクを出したコードの大域の添字（本体はこの大域で走る）。
    pub(super) cur_globals: u32,
    /// 各大域のモジュールの名前（`Interpreter::global_module_names` のコピー・添字は `globals` と同じ）。
    ///
    /// ⚠ 型の照合（`Interpreter::names_another_class`）は、インスタンスのクラスが今の大域のモジュールで定義された
    ///   ものなら名前を引かない（known_bugs.md #30）。以前はワーカーの表を `None` で埋めていたので、ワーカーでは
    ///   どのモジュールの中もメインに見え、モジュールの中の `x is V` が本体の `V` を通してしまう。
    pub(super) module_names: Vec<Option<String>>,
    /// 各大域の最上位の変数の置き場の並び（コンパイル済みモジュールだけ・添字は `globals` と同じ・full_compile_plan.md 5-2）。
    pub(super) layouts: Vec<Option<std::sync::Arc<crate::interpreter::global_block::GlobalLayout>>>,
    /// タスクを出したコードのクラスの文脈（`Interpreter::class_context` の深い複製）。
    ///
    /// ⚠ メソッドの中で出したタスクの本体はクラスの中のコード（型検査もそう扱う）。以前は
    ///   worker が文脈を持たず、本体の `self.secret`（private）が `AccessError` で落ちて
    ///   **結果が黙って `None` になっていた**（実測・フェーズ10 10-6）。
    pub(super) class_ctx: Option<std::rc::Rc<ClassValue>>,
    /// 環境のディープコピーで作ったクラスのコピー（型記述子ごとに 1 つ・`ClassValue::deep_clone_rc` のセッション・open_bugs.md #79 / #81）。
    /// タスクの始めにスレッドの表に入れ、終わりに `static mut` を捨てる（`thread_classes::clear_own_statics`）。
    pub(super) class_copies: Vec<std::rc::Rc<ClassValue>>,
    /// trait の `const` / `static mut` の表（`Interpreter::trait_vars` のコピー・セルはクラスのコピーと共有する・open_bugs.md #32）。
    pub(super) trait_vars: crate::interpreter::exec::TraitVars,
    /// 定義した protocol の表（以前は送らず、タスクの中の `x is P` がいつも偽だった）
    pub(super) protocols: std::sync::Arc<crate::interpreter::protocols::Protocols>,
    /// サブモジュールの表（`Interpreter::submodules` の深い複製・CPython 準拠・2026-10-02）。
    ///
    /// ⚠ これが無いと、タスクの中の `a.b`（`import a.b` の後の属性）が `AttributeError` になる
    ///   （サブモジュールは名前空間の値ではなくインタプリタの表に付いている）。
    pub(super) submodules: Vec<(String, String, Value)>,
    /// 読み込んだ DLL の表（`Interpreter::native_libs` の複製・ffi_value_exchange_plan.md 6-1）。
    ///
    /// ⚠ これが無いと、タスクの中で初めて呼ぶ C の関数（ハンドル経路の `{name}_tl` はシンボルを呼び出しのときに
    ///   引く）が `native library not loaded` になっていた。メインスレッドで一度呼んでいれば、AST に残った関数の
    ///   ポインタを使うので動いた（型つき経路は読み込みのときに引くので動いた）。`Arc` なので DLL は共有する。
    pub(super) native_libs: Vec<(std::path::PathBuf, std::sync::Arc<crate::interpreter::NativeLibWrapper>)>,
}

/// スレッド境界を越えてタスクの環境を送るためのラッパー。
struct SendableEnv(TaskEnv);
unsafe impl Send for SendableEnv {}

/// タスクの本体。
pub(crate) enum TaskBody {
    /// VM が走らせる構文木（送るために作り直したもの）
    Ast(Vec<Stmt>),
    /// 機械語の関数（full_compile_plan.md 5-7）
    #[cfg(feature = "native")]
    Native(crate::interpreter::native_api::callbacks::tasks::NativeTask),
}

/// スレッド境界を越えてタスクの本体を送るためのラッパー。
struct SendableBody(TaskBody);
unsafe impl Send for SendableBody {}

// ---------------------------------------------------------------------------
// Thread task / result
// ---------------------------------------------------------------------------

/// ペンディング状態の非同期タスク（本体とキャプチャ済み環境を保持）。
struct AsyncTask {
    body: TaskBody,
    env: TaskEnv,
}

/// スレッドから親スレッドへ返す実行結果（値またはエラー文字列）。
pub(super) struct ThreadResult {
    pub(super) value: Option<Value>,
    pub(super) error: Option<String>,
}
unsafe impl Send for ThreadResult {}

// ---------------------------------------------------------------------------
// Running slot (one per live thread)
// ---------------------------------------------------------------------------

/// 実行中スレッドのスロット（タスクインデックス・受信チャネル・JoinHandle を保持）。
struct RunningSlot {
    task_idx: usize,
    rx: mpsc::Receiver<ThreadResult>,
    _join: std::thread::JoinHandle<()>,
}

// ---------------------------------------------------------------------------
// AsyncManagerData
// ---------------------------------------------------------------------------

/// `AsyncManager` のランタイムデータ。スレッドプール・タスクキュー・進行状態を管理する。
pub struct AsyncManagerData {
    /// 同時実行するスレッドの最大数。
    pub num_thread: usize,
    /// `true` の場合、タスクが例外を送出したら即座に再送出する（デフォルト: 遅延収集）。
    pub raise_immediately: bool,

    // タスクごとの進行状態（サブミット順のインデックスで管理）
    /// 各タスクの進行状態（`Waiting` / `Running` / `Done`）のリスト。
    pub progress: Vec<AsyncStatus>,
    /// 各タスクの完了結果（`Done` になった時点で設定される）。実行中は `Value::None`。
    pub results: Vec<Value>,
    /// 各タスクのエラーメッセージ（タスクが例外を送出した場合に設定される）。
    pub error_list: Vec<Option<String>>,

    /// 実行待ちタスクのキュー。スロットが空くたびに先頭から順番に取り出して実行する。
    pending: VecDeque<(usize, AsyncTask)>,
    /// 現在実行中のスレッドスロットのリスト。`num_thread` 個まで同時実行できる。
    running: Vec<RunningSlot>,
    /// すべてのスレッドに中断を要求するフラグ（`AsyncManager` がドロップされたとき設定される）。
    abort: Arc<AtomicBool>,
    /// 非同期タスクへ送った複製（7-19）。使うとエラー（[`ensure_attached`]）。
    detached: bool,
    /// 持ち主のスレッド（`thread_owned::thread_token`・0 は共有していない）。共有中の容器へ入れたときにフラグを立てたスレッドが
    /// 書く。ほかのスレッドが使うとエラー（object_memory_plan.md 2-10 の ⅳ）。
    pub(crate) owner: u64,
}

impl std::fmt::Debug for AsyncManagerData {
    /// `<AsyncManager num_thread=N tasks=M>` 形式の文字列として表示する。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "<AsyncManager num_thread={} tasks={}>",
            self.num_thread,
            self.progress.len()
        )
    }
}

impl AsyncManagerData {
    /// 指定スレッド数と `raise_immediately` フラグで新しい `AsyncManagerData` を生成する。
    pub fn new(num_thread: usize, raise_immediately: bool) -> Self {
        Self {
            num_thread,
            raise_immediately,
            progress: Vec::new(),
            results: Vec::new(),
            error_list: Vec::new(),
            pending: VecDeque::new(),
            running: Vec::new(),
            abort: Arc::new(AtomicBool::new(false)),
            detached: false,
            owner: 0,
        }
    }

    /// 非同期タスクへ送る、切り離した複製（7-19）。タスクも結果も運ばない（スレッドは送れない）。
    pub fn detached_copy(&self) -> Self {
        Self { detached: true, ..Self::new(self.num_thread, self.raise_immediately) }
    }

    /// 新しいタスクを登録し、スレッドスロットが空いていれば即座に実行を開始する。
    pub(super) fn add_task(
        &mut self,
        body: TaskBody,
        env: TaskEnv,
    ) {
        if env.vars.iter().any(|(_, v, _)| matches!(v, Value::PyObject(_))) {
            eprintln!(
                "Warning: async task captures Python objects; \
                 Python's GIL will serialize execution across tasks (no true parallelism)"
            );
        }
        let task_idx = self.progress.len();
        self.progress.push(AsyncStatus::Waiting);
        self.results.push(Value::None);
        self.error_list.push(None);
        self.pending.push_back((task_idx, AsyncTask { body, env }));
        self.try_schedule();
    }

    /// 空きスレッドスロットにペンディングタスクを順次割り当てて実行開始する。
    fn try_schedule(&mut self) {
        while self.running.len() < self.num_thread {
            let Some((task_idx, task)) = self.pending.pop_front() else {
                break;
            };

            let abort = self.abort.clone();
            let (tx, rx) = mpsc::channel::<ThreadResult>();

            let body = SendableBody(task.body);
            let env = SendableEnv(task.env);

            // 走っているタスクの数（`LIVE_TASKS`）は、スレッドを起こす**前**に増やす（起こした直後から `mut` の値を
            // 書き換えうる）。減らすのはスレッドの終わり（パニックでも減るようにガードで）。
            let live = LiveTaskGuard::enter();
            let handle = std::thread::spawn(move || {
                let _live = live;
                // Rebind whole structs so the closure captures SendableBody/SendableEnv
                // (both declared Send), not the inner Vec which is not Send (Rust 2021
                // precise-field capture would otherwise bypass our unsafe impl Send).
                let body = body;
                let env = env;
                let result = guard_task(move || run_task(body.0, env.0, abort));
                let _ = tx.send(result);
            });

            self.progress[task_idx] = AsyncStatus::Running;
            self.running.push(RunningSlot {
                task_idx,
                rx,
                _join: handle,
            });
        }
    }

    /// 実行中スレッドの完了結果をノンブロッキングでポーリングする。
    /// `raise_immediately` フラグにより中断が発生した場合は `true` を返す。
    pub fn poll_completed(&mut self) -> bool {
        let mut i = 0;
        let mut abort_triggered = false;
        while i < self.running.len() {
            match self.running[i].rx.try_recv() {
                Ok(result) => {
                    // タスクのスレッドが終わるのを待ってから値に触る（スレッドの後始末がクラスのコピーの参照カウントを減らすのと重ならない）。
                    // 送った直後に本体を抜けるので、待つのはスレッドの後始末だけ
                    let slot = self.running.swap_remove(i);
                    let _ = slot._join.join();
                    let idx = slot.task_idx;
                    self.progress[idx] = AsyncStatus::Done;
                    if let Some(e) = &result.error {
                        self.error_list[idx] = Some(e.clone());
                        if self.raise_immediately && !self.abort.load(Ordering::Relaxed) {
                            self.abort.store(true, Ordering::Relaxed);
                            abort_triggered = true;
                        }
                    }
                    let value = result.value.unwrap_or(Value::None);
                    // 返した値のインスタンスをこのスレッドのクラスに付け替える（open_bugs.md #79）
                    rehome_result(&value, &mut std::collections::HashSet::new());
                    self.results[idx] = value;
                    // don't advance i — swap_remove put the last element here
                }
                Err(mpsc::TryRecvError::Empty) => {
                    i += 1;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    // 送らずに終わった（本体の外での panic。本体の panic は `guard_task` がエラーにして送る）
                    let idx = self.running[i].task_idx;
                    self.progress[idx] = AsyncStatus::Done;
                    self.error_list[idx] = Some("AsyncError: thread panicked".to_string());
                    if self.raise_immediately && !self.abort.load(Ordering::Relaxed) {
                        self.abort.store(true, Ordering::Relaxed);
                        abort_triggered = true;
                    }
                    self.running.swap_remove(i);
                }
            }
        }
        abort_triggered
    }

    /// `try_schedule` の公開エイリアス（`classes.rs` から呼ばれる）。
    pub fn try_schedule_pub(&mut self) {
        self.try_schedule();
    }

    /// すべてのタスクが完了し、ペンディングおよび実行中スロットが空かどうかを返す。
    pub fn all_done(&self) -> bool {
        self.progress.iter().all(|s| *s == AsyncStatus::Done)
            && self.pending.is_empty()
            && self.running.is_empty()
    }

    /// `error_list` 内の最初のエラー文字列を返す（`raise_immediately` 伝播用）。
    pub fn first_error(&self) -> Option<String> {
        self.error_list.iter().find_map(|e| e.clone())
    }

    /// ペンディング中（未開始）のタスクをすべてキャンセルしてエラー状態にする。
    pub fn cancel_pending(&mut self) {
        for (task_idx, _) in self.pending.drain(..) {
            self.progress[task_idx] = AsyncStatus::Done;
            self.error_list[task_idx] =
                Some("AsyncError: task cancelled (raise_immediately)".to_string());
        }
    }
}

// ---------------------------------------------------------------------------
// Thread body
// ---------------------------------------------------------------------------

/// タスクの本体 `f` を走らせ、本体の中の panic をタスクのエラー（`error_list` の文字列）にする（open_bugs.md #54）。
/// 以前は panic でスレッドが送らずに終わり、レシーバは「`AsyncError: thread panicked`」とだけ記録して、何で止まったか
/// （`already borrowed` など）がエラーに残らなかった。panic の文はこれまでどおり標準エラーにも出る（panic の既定の出力）。
/// ⚠ タスクのインタープリターは本体と一緒に捨てる（panic の後の状態を使わない）ので、捕まえて続けても壊れた状態は残らない。
fn guard_task(f: impl FnOnce() -> ThreadResult) -> ThreadResult {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_else(|payload| ThreadResult {
        value: None,
        error: Some(format!("AsyncError: thread panicked: {}", panic_text(payload.as_ref()))),
    })
}

/// panic の値の文（`panic!("..")` の `&str` / `String`）。ほかの型は型が分からないとだけ書く。
fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "(a panic value that is not a string)".to_string()
    }
}

/// スレッド内でタスク本体を実行し、結果またはエラーを `ThreadResult` として返す。
fn run_task(
    body: TaskBody,
    mut env: TaskEnv,
    abort: Arc<AtomicBool>,
) -> ThreadResult {
    if abort.load(Ordering::Relaxed) {
        return ThreadResult {
            value: None,
            error: Some("AsyncError: task aborted".to_string()),
        };
    }

    let mut interp = Interpreter::new();
    // イベントループはインタプリタに 1 つ（組み込みの大域 `EventLoop`）。送られてきた `EventLoop`（`deep_clone` が
    // 切り離した複製）はワーカー自身のものにする（7-19）。⚠ 黙って差し替えるのが仕様: `EventLoop` の値はどれも
    // 「このインタプリタのイベントループ」で、メインのものはワーカーから動かせない。以前は大域ごと送られて、
    // ワーカーの `EventLoop` がメインのものを `Rc` で共有していた
    let own_loop = interp.event_loop_value.clone();
    for (_, v, _) in env.globals.iter_mut().flatten().chain(env.vars.iter_mut()) {
        if matches!(v, Value::EventLoop(_)) {
            *v = own_loop.clone();
        }
    }
    // C# のクラスの表はスレッドごと（クラスが `Rc`）なので、送られてきた値から登録し直す（6-2）
    crate::interpreter::cs_values::register_task_classes(
        env.globals.iter().flatten().chain(env.vars.iter()).map(|(_, v, _)| v),
    );
    // 共有中のインスタンス（`mut` で渡したもの）のクラスは、このスレッドのコピーを引く。送られてきたクラスをコピーとして登録する
    // （object_memory_plan.md 2-10・`thread_classes`。タスクの中で作ったインスタンスと同じクラスになる）
    crate::interpreter::value::register_task_classes(
        env.globals.iter().flatten().chain(env.vars.iter()).map(|(_, v, _)| v),
    );
    // 環境のディープコピーで作ったクラスのコピーも全部入れる（大域に名前の無いクラスも、終わりに `static mut` を捨てる・#79）
    crate::interpreter::value::register_classes(&env.class_copies);
    // 各モジュールの大域を同じ添字に置き、タスクを出したコードの大域へ切り替える（`TaskEnv` の doc）。
    interp.install_task_globals(env.globals, env.cur_globals, env.module_names, env.layouts);
    // タスクの本体は段の無い入口から走る（段の数 0 が入口の高さ）
    let _ = interp.enter_class(env.class_ctx);
    for (parent, name, v) in env.submodules {
        interp.submodules.entry(parent).or_default().insert(name, v);
    }
    interp.native_libs.extend(env.native_libs);
    interp.trait_vars = env.trait_vars;
    interp.protocols = env.protocols;
    let env = env.vars;

    let body = match body {
        TaskBody::Ast(stmts) => stmts,
        #[cfg(feature = "native")]
        TaskBody::Native(task) => {
            let result = task.run(&mut interp, &env);
            let result = finish_task(&mut interp, result);
            drop(env);
            crate::interpreter::value::clear_own_statics();
            return result;
        }
    };

    // ── VM 経路（#32）──────────────────────────────────────────────────────
    // タスク本体は「値を返すブロック式」なので `compile_async_body` で Chunk 化する。
    // これが無いと**本体の文は全部ツリーウォーク**で、本体に直接書いたループが
    // 同じループを関数へ出した場合の 3.53x 遅さになっていた（実測・#32）。
    //
    // ⚠ worker は `Interpreter::new()` なので**型注釈を引き継げない**
    // （`AstAnnotations` は `Rc` ベースで `Send` でない）。空の注釈でコンパイルするので
    // 型特化 op は乗らないが、注釈は意味論の根拠ではない（#15e）ので結果は変わらない。
    let capture_names: Vec<(String, bool)> = env.iter().map(|(n, _, m)| (n.clone(), *m)).collect();
    let chunk = crate::vm::compile_async_body(&body, interp.annotations.clone(), &capture_names);
    if let Some(chunk) = chunk {
        let mut buf: Vec<Value> = vec![Value::None; chunk.n_locals];
        for (name, slot) in &chunk.captured_slots {
            if let Some((_, v, _)) = env.iter().find(|(n, _, _)| n == name) {
                if let Some(cell) = buf.get_mut(*slot as usize) {
                    *cell = v.clone();
                }
            }
        }
        // 捕捉値のうち slot に載らなかったもの（本体が同名を宣言している等）は
        // 従来どおりスコープにも置く。`Op::LoadName` の落ち先になる。
        interp.push_scope();
        for (name, value, is_mutable) in env {
            interp.declare_var(name, Var::new(value, is_mutable));
        }
        let result = crate::vm::run(&mut interp, &chunk, &mut buf, 0, None);
        let result = finish_task(&mut interp, result);
        // このタスクのクラスのコピーの `static mut` を捨てる（自分のインスタンスを持つと輪になり、タスクごとに残った・#79）。
        // 返す値のインスタンスは、受け取る側が自分のクラスに付け替える（`rehome_result`）
        drop(buf);
        crate::interpreter::value::clear_own_statics();
        return result;
    }
    // #25 と同じ規約: フォールバックは存在しない（#33 でツリーウォーク経路ごと削除）。
    ThreadResult {
        value: None,
        error: Some("VmForceError: cannot compile async task body to bytecode".to_string()),
    }
}

/// タスクの実行結果を `ThreadResult` へ変換する（VM 経路・ツリーウォーク経路で共有・#32）。
/// `raise` はスレッド内の例外をこのスレッドのインタプリタから取り出して文字列化する。
fn finish_task(
    interp: &mut Interpreter,
    result: Result<Value, String>,
) -> ThreadResult {
    match result {
        Ok(value) => ThreadResult {
            value: Some(value),
            error: None,
        },
        Err(e) if e == super::RAISE_SENTINEL => {
            // raise inside the thread: extract and format the exception from
            // the thread-local interpreter so the main thread gets a plain string.
            let msg = interp
                .take_current_exception()
                .map(|r| super::Interpreter::format_error_report(&r))
                .unwrap_or_else(|| "UnhandledException: (no details available)".to_string());
            ThreadResult {
                value: None,
                error: Some(msg),
            }
        }
        Err(e) => ThreadResult {
            value: None,
            error: Some(e),
        },
    }
}

// ---------------------------------------------------------------------------
// Expose AsyncStatus as Value helper (used in ops.rs / eval.rs)
// ---------------------------------------------------------------------------

impl AsyncStatus {
    /// `"Async.Waiting"` / `"Async.Running"` / `"Async.Done"` の表示文字列を返す。
    pub fn display_str(&self) -> &'static str {
        match self {
            AsyncStatus::Waiting => "Async.Waiting",
            AsyncStatus::Running => "Async.Running",
            AsyncStatus::Done => "Async.Done",
        }
    }
}

// ---------------------------------------------------------------------------
// Collect captured environment from interpreter scopes (deep-cloned)
// ---------------------------------------------------------------------------

/// インタープリタのスコープスタックから非同期タスク用の環境スナップショットを取得する。
/// `mut` 変数は Rc クローン（変更が伝播）、`let` 変数はディープクローン（独立コピー）となる。
///
/// ⚠ 環境全体を 1 つのディープコピーのセッション（`class_copy_session`）で作る: 同じ型記述子のクラスは 1 回だけ写し、送る値のインスタンス・
///   クラスの値・`static mut` の中身が同じコピーを指す（open_bugs.md #81: 以前はインスタンスごとにクラスを写し、`static mut` が
///   自分のクラスのインスタンスを持つとコピーが終わらなかった）。
pub(super) fn capture_env(interp: &Interpreter) -> TaskEnv {
    let (mut env, copies) = crate::interpreter::value::class_copy_session(|| {
        let (globals, cur_globals, module_names) = interp.snapshot_globals_for_task();
        let class_ctx = interp.class_context().map(|c| c.deep_clone_rc());
        let submodules = interp
            .submodules
            .iter()
            .flat_map(|(parent, children)| {
                children.iter().map(move |(name, v)| (parent.clone(), name.clone(), v.deep_clone()))
            })
            .collect();
        let native_libs = interp.native_libs.iter().map(|(p, l)| (p.clone(), l.clone())).collect();
        let vars = capture_vars(interp, &globals[cur_globals as usize]);
        let trait_vars = interp.trait_vars_for_task();
        let layouts = interp.global_layouts_for_task();
        TaskEnv { vars, globals, cur_globals, module_names, layouts, class_ctx, trait_vars, protocols: std::sync::Arc::clone(&interp.protocols), submodules, native_libs, class_copies: Vec::new() }
    });
    env.class_copies = copies;
    env
}

/// 非同期タスクが返した値のインスタンスを、受け取ったスレッドのクラス（同じ型記述子・`thread_classes` の表）に付け替える
/// （open_bugs.md #79）。タスクのクラスはメインから送ったコピーで、タスクの終わりにその `static mut` を捨てる。付け替えないと、
/// 返したインスタンスのメソッドが `self.all` でコピーの（捨てた）`static mut` を読み、メインの `Reg.all` と食い違った。
///
/// ⚠ 呼ぶのはタスクのスレッドを join した後（コピーの参照カウントを数えるスレッドがもういない）。中の値をたどって付け替え、
///   値そのものは作り直さない（返した値の中の同じオブジェクトは同じオブジェクトのまま）。共有中の値（`mut` で渡したもの）はたどらない
///   （インスタンスのクラスは使うスレッドの表から引く）。付け替え先の無いクラス（このスレッドで定義していない）はそのまま。
/// ⚠ 関数・クラスの値・束縛メソッドが持つコピーのクラスは付け替えない（作り直さないと替えられない・返す形はまれ）。
fn rehome_result(v: &Value, seen: &mut std::collections::HashSet<usize>) {
    match v {
        Value::Instance(r) => {
            if r.is_shared() || !seen.insert(r.addr()) {
                return;
            }
            let held: Vec<Value> = {
                let Ok(mut inst) = r.try_borrow_mut() else { return };
                if let Some(own) = crate::interpreter::value::own_class(inst.class_desc().addr()) {
                    inst.rehome_class(&own);
                }
                inst.held_values().map(|e| e.to_value()).collect()
            };
            for h in &held {
                rehome_result(h, seen);
            }
        }
        Value::List(r) => {
            if r.is_shared() || !seen.insert(r.addr()) {
                return;
            }
            let items: Vec<Value> = match r.try_borrow() {
                Ok(d) if !d.is_numeric() => d.iter().map(|e| e.to_value()).collect(),
                _ => return,
            };
            for x in &items {
                rehome_result(x, seen);
            }
        }
        Value::Dict(r) => {
            if r.is_shared() || !seen.insert(r.addr()) {
                return;
            }
            let items: Vec<Value> = match r.try_borrow() {
                Ok(d) => d.iter().flat_map(|(k, v)| [k.key.clone(), v.to_value()]).collect(),
                Err(_) => return,
            };
            for x in &items {
                rehome_result(x, seen);
            }
        }
        Value::Set(r) => {
            if r.is_shared() || !seen.insert(r.addr()) {
                return;
            }
            let items: Vec<Value> = match r.try_borrow() {
                Ok(d) => d.iter().cloned().collect(),
                Err(_) => return,
            };
            for x in &items {
                rehome_result(x, seen);
            }
        }
        Value::Tuple(t) => {
            for x in t.all_values().iter() {
                rehome_result(x, seen);
            }
        }
        Value::FrozenSet(t) => {
            for x in t.iter() {
                rehome_result(x, seen);
            }
        }
        Value::ResultVal { inner, .. } => rehome_result(inner, seen),
        // 中にインスタンスを持たない値と、作り直さないと付け替えられない値（上の ⚠）
        _ => {}
    }
}

/// タスクへ送る値の複製規則（見えている名前・各モジュールの大域で共通）。
/// `mut` は Rc クローン（変更が伝播）、`let` はディープクローン（独立コピー）。
pub(super) fn clone_for_task(var: &Var) -> Value {
    let value = var.get_value();
    // ⚠ スレッドに縛られる値は `mut` でも共有しない（7-19）。`mut mng = AsyncManager(..)` が全タスクへ `Rc` を
    //   共有したまま送られ、ワーカーの終了時に別スレッドで参照カウントを減らしていた
    // ⚠ ジェネレータも共有しない（object_memory_plan.md 2-10 の ⅲ・利用者の決定 2026-12-05: 状態を持ち写せないので、`mut` で
    //   共有しようとするとエラー）。`deep_clone` は止まっている本体を写せないフラグを付け、タスクの中で取り出すとエラーになる
    //   （作り終えた値の列だけのジェネレータは写せる）。以前は `Rc` を共有したまま送り、数が競合していた
    let thread_bound = matches!(
        value,
        Value::FileObject(_) | Value::AsyncManager(_) | Value::Signal(_) | Value::EventLoop(_) | Value::Generator(_)
    );
    if var.is_mutable() && !thread_bound {
        // 共有中のフラグを立てる（object_memory_plan.md D-2・2-7）: 以後、この値と届く値の参照カウント・借用は原子的に数える
        value.mark_shared();
        value
    } else {
        value.deep_clone()
    }
}

/// タスクへ送った、スレッドに縛られる値（ファイル・`AsyncManager`・`Signal`・`EventLoop`）の複製を使おうとしたら
/// エラー（7-19。`Value::deep_clone` が切り離した複製を作る）。メソッド・属性・`<-`・`on` / `off`・`close()` が呼ぶ。
pub(crate) fn ensure_attached(v: &Value) -> Result<(), String> {
    // 共有中の容器に入れた値は、フラグを立てたスレッドだけが使う（object_memory_plan.md 2-10 の ⅳ）。借りる前に見る
    match v {
        Value::FileObject(rc) => crate::interpreter::value::check_owner(rc, "file object")?,
        Value::AsyncManager(rc) => crate::interpreter::value::check_owner(rc, "AsyncManager")?,
        Value::Signal(rc) => crate::interpreter::value::check_owner(rc, "Signal")?,
        Value::EventLoop(rc) => crate::interpreter::value::check_owner(rc, "EventLoop")?,
        _ => {}
    }
    let kind = match v {
        Value::FileObject(rc) if rc.borrow().detached => "file object",
        Value::AsyncManager(rc) if rc.borrow().detached => "AsyncManager",
        Value::Signal(rc) if rc.borrow().detached => "Signal",
        Value::EventLoop(rc) if rc.borrow().detached => "EventLoop",
        _ => return Ok(()),
    };
    Err(format!(
        "RuntimeError: this {kind} belongs to the thread that created it and cannot be used inside an async task \
         (create it inside the task, or pass the data it holds)"
    ))
}

/// 見えている名前（現関数のローカル＋今の大域）の複製。
///
/// ⚠ 大域の名前は、大域の複製（`cur_globals`・`snapshot_globals_for_task` が作ったもの）と**同じ値**を使う（7-19）。
///   別々に複製すると、ワーカーの中で 1 つの大域が 2 つの値になり、同一性で引く表が外れる（テンプレートの具体化の
///   キャッシュ: 本体の `Box[int](7)` が `TemplateError` になった）。どちらも同じワーカーへ送るので共有してよい。
fn capture_vars(interp: &Interpreter, cur_globals: &[(String, Value, bool)]) -> Vec<(String, Value, bool)> {
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut env: Vec<(String, Value, bool)> = Vec::new();
    // 可視スコープ = 現関数のローカル（frame_floor..、内側優先）+ グローバル（0）。
    // 呼び出し元のローカルは隔離されているため対象外。
    let floor = interp.frame_floor;
    for scope in interp.scopes[floor..].iter().rev() {
        for (name, var) in scope.iter() {
            if seen.insert(name.clone()) {
                env.push((name.clone(), clone_for_task(var), var.is_mutable()));
            }
        }
    }
    // 今の大域（`scopes[0]`）は、その複製をそのまま使う（同じ名前・同じレイアウト）
    for (name, value, is_mutable) in cur_globals {
        if seen.insert(name.clone()) {
            env.push((name.clone(), value.clone(), *is_mutable));
        }
    }
    env
}

// ---------------------------------------------------------------------------
// Value::deep_clone — helper referenced from interpreter.rs
// ---------------------------------------------------------------------------
// Implemented as an inherent method on Value in interpreter.rs (see below).
// This module just re-exports the capture helper.

#[cfg(test)]
mod guard_tests {
    use super::*;

    // open_bugs.md #54: タスクの本体の panic は、文を持ったエラーになる（結果は無い）
    #[test]
    fn a_panic_in_a_task_becomes_its_error() {
        let r = std::thread::spawn(|| guard_task(|| panic!("already borrowed: the collection is being read or written")))
            .join()
            .expect("guard_task は panic を外へ出さない");
        assert!(r.value.is_none());
        assert_eq!(
            r.error.as_deref(),
            Some("AsyncError: thread panicked: already borrowed: the collection is being read or written")
        );
        let r = std::thread::spawn(|| guard_task(|| panic!("{} items", 3))).join().unwrap();
        assert_eq!(r.error.as_deref(), Some("AsyncError: thread panicked: 3 items"));
        let r = guard_task(|| ThreadResult { value: Some(Value::Int(1)), error: None });
        assert!(matches!(r.value, Some(Value::Int(1))) && r.error.is_none());
    }
}
