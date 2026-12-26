// callbacks/closures.rs — 入れ子の関数が捕まえる `mut` の変数の置き場（セル）と `static mut` の入口（full_compile_plan.md 5-5・D-12）。
//
// セルは VM のクロージャと同じ `Rc<RefCell<Value>>`。生成コードは中の `Value` へのポインタを持ち、数・真偽値の読み書きと文字列の連結は自分で
// 行う（種類の番号は `arc_format::CELL_*`・`llvm_codegen::module_globals`）。ほかの読みは `cell_handle`。
// - 作る: `cell_new`（参照を 1 つ、生成コードが持つ）・手放す: `cell_drop`
// - 参照を持つ値の代入: `store_cell`（共有していれば写す・`store_global` と同じ）
// - `static mut`: `static_cell`（あれば返す）・`static_create`（初期値で作る）。持つのはインタープリターの表（`static_cells`）
//
// 値として持つ入れ子の関数は、定義の文で `make_fn` が VM の `Op::MakeFn` と同じ関数の値（`FnValue` / `GeneratorFnValue`）を作る。仮引数・既定値・
// VM が走らせる本体の構文木は、DLL を読み込んだときに [`register_rows`] が `.arc` の構文木から写しておく。機械語の本体があれば
// `FnValue::closure` に入れ、呼び出し（[`Interpreter::call_native_closure`]）は捕まえた値を引数の後ろに足して入口を呼ぶ。

use super::globals::{assigned_value, current_interp};
use super::*;
use crate::arc_format as a;
use crate::ast::{Param, Stmt};
use crate::interpreter::{CapturedVar, FnGroup, FnValue, GeneratorFnValue, NativeClosure};
use crate::nested_decorators::shown_name;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Mutex;

/// セルの先頭（`RefCell`）から、中の値までの距離（バイト）。
fn value_offset() -> usize {
    let probe = RefCell::new(Value::None);
    probe.as_ptr() as usize - std::ptr::addr_of!(probe) as usize
}

/// セルの中の値のポインタ（生成コードが持つ形）。参照は増やさない。
pub(crate) fn cell_slot(cell: &Rc<RefCell<Value>>) -> *mut u64 {
    cell.as_ptr() as *mut u64
}

/// 生成コードの持つポインタ `slot`（[`cell_slot`]）のセル。参照を 1 つ足して返す。
///
/// # Safety
/// `slot` は生きているセルのポインタ（[`ar_cell_new`] が作ったものか、`Rc` を持つ VM のクロージャ・`static mut` の表のもの）
pub(crate) unsafe fn cell_of_slot(slot: *mut u64) -> Rc<RefCell<Value>> {
    let p = (slot as usize - value_offset()) as *const RefCell<Value>;
    // SAFETY: 呼ぶ側の約束
    unsafe {
        Rc::increment_strong_count(p);
        Rc::from_raw(p)
    }
}

/// `cell_new`: ハンドル `h` の値を入れた新しいセル。参照は生成コードが 1 つ持つ（[`ar_cell_drop`] が手放す）。
pub(super) extern "C-unwind" fn ar_cell_new(h: i64) -> *mut u64 {
    let value = with_state(|s| s.borrow().clone_value(h));
    let cell = Rc::new(RefCell::new(value));
    let slot = cell_slot(&cell);
    std::mem::forget(cell);
    slot
}

/// `cell_drop`: 生成コードが持つ参照を手放す。空のポインタなら何もしない。
pub(super) extern "C-unwind" fn ar_cell_drop(slot: *mut u64) {
    if slot.is_null() {
        return;
    }
    // SAFETY: `ar_cell_new` が渡した参照を 1 度だけ手放す（生成コードは手放した領域を空にする）
    unsafe { drop(Rc::from_raw((slot as usize - value_offset()) as *const RefCell<Value>)) }
}

/// `cell_handle`: セル `slot` の今の値のハンドル。
pub(super) extern "C-unwind" fn ar_cell_handle(slot: *const Value) -> i64 {
    // SAFETY: 生成コードが渡すのは、生きているセルのポインタ
    push_handle(unsafe { (*slot).clone() })
}

/// `store_cell`: セル `slot` の変数へ、ハンドル `h` の値を代入する。`save` と `fresh` は `ar_store_global` と同じ。
pub(super) extern "C-unwind" fn ar_store_cell(slot: *mut u64, h: i64, save: i64, fresh: i32) {
    let Some(interp) = current_interp("assigning to a captured variable") else { return };
    // SAFETY: 生成コードが渡すのは、生きているセルのポインタ
    let old = unsafe { (*(slot as *const Value)).clone() };
    match assigned_value(interp, &old, h, save, fresh) {
        // SAFETY: 同上。前の値は、置き換えてから手放す（後始末のコードがこの変数を読みうる）
        Ok(v) => drop(unsafe { std::mem::replace(&mut *(slot as *mut Value), v) }),
        Err(e) => set_native_error(e),
    }
}

fn static_span(file_ptr: *const u8, file_len: i32, line: i32, col: i32) -> crate::token::Span {
    crate::token::Span { file: super::exceptions::site_file_name(file_ptr, file_len).into(), line: line as usize, col: col as usize }
}

/// `static_cell`: `(ファイル, 行, 列)` の `static mut` のセル。まだ無ければ空（生成コードが初期値の式を評価して [`ar_static_create`] を呼ぶ）。
pub(super) extern "C-unwind" fn ar_static_cell(file_ptr: *const u8, file_len: i32, line: i32, col: i32) -> *mut u64 {
    let Some(interp) = current_interp("looking up a `static mut` variable") else { return std::ptr::null_mut() };
    match interp.vm_static_cell(&static_span(file_ptr, file_len, line, col)) {
        Some(cell) => cell_slot(&cell),
        None => std::ptr::null_mut(),
    }
}

/// `static_create`: `static mut` のセルを、ハンドル `h` の値で作る（値は `mut x = e` と同じに写す・VM の `Op::StaticStore` と同じ）。
pub(super) extern "C-unwind" fn ar_static_create(file_ptr: *const u8, file_len: i32, line: i32, col: i32, h: i64) -> *mut u64 {
    let Some(interp) = current_interp("creating a `static mut` variable") else { return std::ptr::null_mut() };
    let span = static_span(file_ptr, file_len, line, col);
    if let Err(e) = interp.vm_static_create(&span, with_state(|s| s.borrow().clone_value(h))) {
        set_native_error(e);
        return std::ptr::null_mut();
    }
    interp.vm_static_cell(&span).map_or(std::ptr::null_mut(), |c| cell_slot(&c))
}

/// DLL の定義の行 1 つ（`llvm_codegen::cells::rows_ir` が書く並び）。
#[repr(C)]
pub struct ClosureRow {
    /// 構文木の定義の番号（[`crate::nested_defs`]）
    index: i64,
    name: *const u8,
    name_len: i64,
    /// 機械語の本体の入口（`fn` は `TlEntry`、`gen` は `gen_frames` の `GenEntry`）。0 なら本体は VM が走らせる
    entry: usize,
    n_caps: i64,
    caps: *const CaptureRow,
}

/// 捕まえる名前 1 つ。
#[repr(C)]
pub(super) struct CaptureRow {
    pub(super) name: *const u8,
    pub(super) len: i64,
    /// `arc_format` の `CAPTURE_*`（タスクの仮引数なら `TASK_*`）
    pub(super) kind: i64,
}

/// 登録した定義（行のアドレスで引く）。どのスレッドのインタープリターも、初めて使うときに [`ClosureTemplate`] を作る。
struct DefSource {
    stmt: Stmt,
    qualname: Option<String>,
}

/// 登録した定義の表。
struct DefSources(HashMap<usize, DefSource>);
// SAFETY: 構文木が共有しうるのは `Arc`（文字列・ファイル名）とセルだけで、読むのも写すのも下の `Mutex` を持つ間だけ（`async_mgr` の `SendableBody` と同じ）
unsafe impl Send for DefSources {}

static DEFS: Mutex<Option<DefSources>> = Mutex::new(None);

/// 登録した定義を捨てる（診断 `AR_OBJ_CENSUS` が、インタープリターが終わった後に数えるときだけ）。
pub(crate) fn forget_definitions() {
    let sources = DEFS.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(sources);
}

/// 定義 1 つの、関数の値を作る元（インタープリターごと・`Interpreter::closure_templates`）。
pub(crate) struct ClosureTemplate {
    name: String,
    params: Vec<Param>,
    body: Rc<[Stmt]>,
    return_type: Option<String>,
    is_gen: bool,
    qualname: Option<Rc<str>>,
    /// VM で走るときのバイトコード（全部の実体が共有する・`ChunkFnDef::compiled` と同じ）
    compiled: crate::vm::chunk::SharedFnChunk,
    /// 捕まえる名前と種類（行と同じ順）
    captures: Vec<(String, i64)>,
    native: Option<Rc<NativeClosure>>,
}

/// 行の並び。
///
/// # Safety
/// `row` は DLL が書いた定義の行（DLL は読み込んだまま）
unsafe fn capture_rows<'r>(row: *const ClosureRow) -> &'r [CaptureRow] {
    // SAFETY: 呼ぶ側の約束
    unsafe {
        match (*row).n_caps {
            0 => &[],
            n => std::slice::from_raw_parts((*row).caps, n as usize),
        }
    }
}

/// DLL の定義の表 `table`（`{ i64 数, [数 x ptr 行] }`）の行に、モジュールの構文木 `stmts` の定義を結び付ける。
/// 番号の定義が無いか名前が違えばエラー（`.arc` の構文木と機械語が別のソースから作られている）。
///
/// # Safety
/// `table` は今の版の arrow が作った DLL の `ar_closures`
pub(crate) unsafe fn register_rows(table: *const i64, stmts: &[Stmt]) -> Result<(), String> {
    let defs = crate::nested_defs::nested_defs(stmts);
    let mut sources = DEFS.lock().unwrap_or_else(|e| e.into_inner());
    let sources = sources.get_or_insert_with(|| DefSources(HashMap::new()));
    // SAFETY: 呼ぶ側の約束。行と名前は DLL の定数
    unsafe {
        let rows = table.add(1).cast::<*const ClosureRow>();
        for k in 0..table.read() as usize {
            let row = rows.add(k).read();
            let name = native_str((*row).name, (*row).name_len as i32, "nested function name").unwrap_or_default();
            let def = defs.get((*row).index as usize).filter(|d| crate::nested_defs::def_name(d.stmt).map(shown_name) == Some(name));
            let Some(def) = def else {
                return Err(format!("the compiled code defines the nested function '{name}', which its source does not have"));
            };
            sources.0.insert(row as usize, DefSource { stmt: def.stmt.clone(), qualname: def.qualname.clone() });
        }
    }
    Ok(())
}

impl ClosureTemplate {
    /// 行 `row` の定義の元。登録が無ければ `None`。
    fn new(row: *const ClosureRow) -> Option<ClosureTemplate> {
        let (stmt, qualname) = {
            let sources = DEFS.lock().unwrap_or_else(|e| e.into_inner());
            let d = sources.as_ref()?.0.get(&(row as usize))?;
            (d.stmt.clone(), d.qualname.clone())
        };
        // SAFETY: 登録してある行は DLL の定数
        let (entry, captures) = unsafe {
            let caps = capture_rows(row).iter().map(|c| {
                (native_str(c.name, c.len as i32, "captured name").unwrap_or_default().to_string(), c.kind)
            });
            ((*row).entry, caps.collect::<Vec<_>>())
        };
        let native = (entry != 0).then(|| {
            let names = captures.iter().filter(|(_, k)| k & a::CAPTURE_ENV_ONLY == 0).map(|(n, _)| n.clone());
            Rc::new(NativeClosure::machine(entry, names.collect()))
        });
        let is_gen = matches!(stmt, Stmt::GenDef { .. });
        let (name, params, body, return_type) = match stmt {
            Stmt::FnDef { name, params, body, return_type, .. } => (name, params, body, return_type),
            Stmt::GenDef { name, params, body, .. } => (name, params, body, None),
            _ => unreachable!("`nested_defs` lists only `fn` / `gen` definitions"),
        };
        Some(ClosureTemplate {
            name: shown_name(&name).to_string(),
            params,
            body: body.into(),
            return_type,
            is_gen,
            qualname: qualname.map(Into::into),
            compiled: Default::default(),
            captures,
            native,
        })
    }
}

/// `make_fn`: 定義の行 `row` の関数の値を作る（VM の `op_helpers::make_fn` と同じ）。`caps` は捕まえた値の並び（行と同じ順）、
/// `existing` は同じブロックで先に書いた同名の関数のハンドルか -1。
pub(super) extern "C-unwind" fn ar_make_fn(row: *const ClosureRow, caps: *const i64, n: i32, existing: i64) -> i64 {
    let Some(interp) = current_interp("defining a nested function") else { return TL_NONE };
    let t = match interp.closure_templates.get(&(row as usize)) {
        Some(t) => t.clone(),
        None => match ClosureTemplate::new(row) {
            Some(t) => {
                let t = Rc::new(t);
                interp.closure_templates.insert(row as usize, t.clone());
                t
            }
            None => {
                set_native_error("NativeError: the source of a compiled nested function is not registered".to_string());
                return TL_NONE;
            }
        },
    };
    debug_assert_eq!(t.captures.len(), n as usize, "the row and the call list the same captured names");
    let (mut values, mut cells, mut markers) = (Vec::new(), Vec::new(), Vec::new());
    for (i, (name, kind)) in t.captures.iter().enumerate() {
        let name = name.clone();
        // SAFETY: 生成コードは行と同じ数の値を渡す
        let bits = unsafe { *caps.add(i) };
        match kind & !a::CAPTURE_ENV_ONLY & 0xff {
            a::CAPTURE_VALUE => values.push((name, clone_value_at(bits))),
            a::CAPTURE_COPY => values.push((name, Interpreter::capture_copy(clone_value_at(bits)))),
            // SAFETY: 生きているセルのポインタ（外の関数の領域か `static mut` の表が参照を持つ）
            a::CAPTURE_CELL => cells.push((name, unsafe { cell_of_slot(bits as *mut u64) })),
            a::CAPTURE_SELF => markers.push((name, CapturedVar::SelfFn)),
            a::CAPTURE_SIBLING => markers.push((name, CapturedVar::Sibling((kind >> 8) as usize))),
            other => unreachable!("unknown capture kind {other}"),
        }
    }
    // クラスの関数の中の関数は、VM で走るときも `Self` を引けるように、外の関数のクラスを覚える（`llvm_codegen/self_class.rs`）
    let class = values.iter().find_map(|(n, v)| match v {
        Value::Class(c) if n.as_ref() as &str == a::SELF_CLASS_LOCAL => Some(c.rc().clone()),
        _ => None,
    });
    let prev = class.map(|c| interp.enter_class(Some(c)));
    let mut v = if t.is_gen {
        interp.make_nested_gen_value(&t.name, &t.params, &t.body, values, cells, t.qualname.clone(), t.native.clone())
    } else {
        let existing = if existing < 0 { Value::None } else { clone_value_at(existing) };
        let (body, chunk) = (t.body.clone(), Some(t.compiled.clone()));
        interp.make_nested_fn_value(&t.name, &t.params, body, t.return_type.as_deref(), values, cells, existing, chunk, t.qualname.clone(), t.native.clone())
    };
    if let Some(prev) = prev {
        interp.leave_class(prev);
    }
    v.add_capture_markers(markers);
    push_handle(v)
}

/// `link_fns`: 続けて定義した組のメンバー（ハンドル `handles`）を互いに繋ぐ。ハンドルの指す値をその場で直す（VM の `link_fn_group` と同じ）。
pub(super) extern "C-unwind" fn ar_link_fns(handles: *const i64, n: i32) {
    // SAFETY: 生成コードが渡す配列
    let handles: Vec<i64> = (0..n as usize).map(|i| unsafe { *handles.add(i) }).collect();
    let mut members: Vec<Value> = handles.iter().map(|h| clone_value_at(*h)).collect();
    let Some(group) = FnGroup::of(members.iter()) else { return };
    // 差し替える前の値は、状態の借用を外してから捨てる
    let old: Vec<Value> = with_state(|s| {
        let slots: &mut Vec<Value> = &mut s.borrow_mut().arena;
        handles.iter().map(|h| std::mem::replace(&mut slots[*h as usize], Value::None)).collect()
    });
    drop(old);
    for v in &mut members {
        group.join(v);
    }
    with_state(|s| {
        let slots: &mut Vec<Value> = &mut s.borrow_mut().arena;
        for (h, v) in handles.iter().zip(members) {
            slots[*h as usize] = v;
        }
    });
}

impl Interpreter {
    /// 入れ子の関数 `f` の機械語の本体 `c` を、宣言の順にそろえた引数 `vals`（写しを済ませたもの）で走らせる。大域は `f` のものにしてあること。
    pub(crate) fn call_native_closure(&mut self, f: &Rc<FnValue>, c: &NativeClosure, vals: Vec<Value>) -> Result<Value, String> {
        let is_outermost = enter_native_call(self as *mut Interpreter);
        let mut handles: Vec<i64> = Vec::with_capacity(vals.len() + c.captures.len());
        handles.extend(vals.into_iter().map(push_handle));
        run_closure_body(f, c, handles, is_outermost)
    }

    /// 生成コードからの、入れ子の関数 `f` の値の呼び出し（位置引数だけで個数が合うもの）。引数 `args` のハンドルはそのまま渡す。
    ///
    /// [`Self::exec_fn_evaled`] から [`Self::call_native_closure`] へ進むのと同じ結果で、引数の値の並びを作らない。仮引数のキャストのメソッド
    /// （`has_cast_methods`）があるときは使わない（呼ぶ側が確かめる）。
    pub(super) fn call_closure_handles(&mut self, f: &Rc<FnValue>, c: &NativeClosure, args: &[i64], mut_mask: u32) -> Result<Value, String> {
        let is_outermost = enter_native_call(self as *mut Interpreter);
        let mut handles: Vec<i64> = Vec::with_capacity(args.len() + c.captures.len());
        for (i, (h, p)) in args.iter().zip(&f.params).enumerate() {
            // `mut` 仮引数は同じ値を受ける。`let` 仮引数へ渡す `mut` の値は写す（`bind_native_args` と同じ）
            let shared = p.mutable || with_state(|s| s.borrow().arena.get(*h as usize).is_some_and(Interpreter::is_plain_scalar));
            let bound = match shared {
                true => Ok(*h),
                false => {
                    let v = clone_value_at(*h);
                    Self::check_param_binding(p.mutable, &p.name, &v).and_then(|()| match super::calls::arg_is_mut(mut_mask, i) {
                        true => self.copy_value(v).map(push_handle),
                        false => Ok(*h),
                    })
                }
            };
            match bound {
                Ok(h) => handles.push(h),
                Err(e) => {
                    abort_native_call(is_outermost);
                    return Err(e);
                }
            }
        }
        let owner = self.class_call_ctx.take().or_else(|| f.owner_class.clone());
        let globals = self.switch_globals(f.globals);
        let class = self.enter_class(owner);
        let r = run_closure_body(f, c, handles, is_outermost);
        self.leave_class(class);
        self.switch_globals(globals);
        r.map(|v| crate::interpreter::exec::vars::coerce_binding(f.return_type.as_deref(), v))
    }
}

/// 引数のハンドル `handles` の後ろに捕まえた値を足し、機械語の本体を走らせて呼び出しを抜ける。
fn run_closure_body(f: &Rc<FnValue>, c: &NativeClosure, mut handles: Vec<i64>, is_outermost: bool) -> Result<Value, String> {
    push_closure_captures(f, c, &mut handles);
    // SAFETY: `entry` は DLL が行に書いた `_tl` の入口
    let r = unsafe { call_tl_entry(c.entry, handles.as_ptr(), handles.len() as i32, None) };
    take_tl_result(r, is_outermost)
}

/// 機械語の本体へ渡す、捕まえた値を `handles` の後ろに足す（値はハンドル、セルは中の値のポインタ）。
fn push_closure_captures(f: &Rc<FnValue>, c: &NativeClosure, handles: &mut Vec<i64>) {
    push_captures(&c.captures, &f.captured_env, f.group.as_ref(), handles, || Value::Function(crate::interpreter::PtRef::new(f.clone())));
}

/// [`push_closure_captures`] の `gen` の版。
pub(crate) fn push_gen_captures(f: &Rc<GeneratorFnValue>, c: &NativeClosure, handles: &mut Vec<i64>) {
    push_captures(&c.captures, &f.captured_env, f.group.as_ref(), handles, || Value::GeneratorFn(crate::interpreter::PtRef::new(f.clone())));
}

fn push_captures(
    names: &[String],
    env: &HashMap<String, CapturedVar>,
    group: Option<&Rc<FnGroup>>,
    handles: &mut Vec<i64>,
    own: impl Fn() -> Value,
) {
    for name in names {
        handles.push(match env.get(name) {
            Some(CapturedVar::Immutable(v)) => push_handle(v.clone()),
            Some(CapturedVar::Mutable(cell)) => cell_slot(cell) as i64,
            Some(CapturedVar::SelfFn) => push_handle(own()),
            Some(CapturedVar::Sibling(j)) => match group {
                Some(g) => push_handle(g.member_value(*j)),
                None => unreachable!("a compiled nested function that refers to its group is linked right after its definition"),
            },
            None => unreachable!("`make_fn` captured every name of the row"),
        });
    }
}
