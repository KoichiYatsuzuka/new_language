// native_api/gen_frames.rs — 機械語の `gen` の本体を進める側（full_compile_plan.md 5-7・D-15。書く側は `llvm_codegen/gens.rs`）。
//
// 本体は `yield` ごとに中断する関数（LLVM のコルーチン）で、ローカル変数は自分のフレーム（[`gen_alloc`] が確保する）に持つ。
// 生成コードの値はアリーナの位置（ハンドル）なので、ジェネレータごとにアリーナと反復の表を 1 組持ち（[`GenStore`]）、進める間だけスレッドの
// 状態のものと入れ替える。⇒ 中断している間に呼ぶ側がアリーナを巻き戻しても、フレームの中のハンドルは変わらない。
// - [`NativeGen::step`]: 次の `yield` か本体の終わりまで進める（`throw` なら `GeneratorExit` を中断点へ投げる）
// - 捨てるとき（`Drop`）: 持っているポインタを手放してフレームを放す。`finally` は走らせない（VM のジェネレータと同じ・`gen_close` が走らせる）

use super::*;
use crate::arc_format as a;
use crate::interpreter::{GeneratorFnValue, NativeClosure, RaisedError};
use std::rc::Rc;

/// 生成コードと受け渡すセル（並びは `llvm_codegen::gens` の `CELL_TY`）。生成コードがポインタを持つので、動かさない。
#[repr(C)]
struct GenCell {
    /// `yield` した値（`kind` が決める）
    value: u64,
    /// `arc_format::GEN_*`
    kind: i64,
    /// コルーチンのフレーム。始める前と、終わった後は空
    frame: *mut u8,
    resume: Option<unsafe extern "C-unwind" fn(*mut u8)>,
    destroy: Option<unsafe extern "C-unwind" fn(*mut u8)>,
    /// 0 でなければ、次の再開で、積んである例外を中断点で投げる
    throw: i64,
    alloc: extern "C-unwind" fn(u64) -> *mut u8,
    free: extern "C-unwind" fn(*mut u8),
}

/// `gen` の入口: (引数のハンドルの配列, 個数, セル)。
type GenEntry = unsafe extern "C-unwind" fn(*const i64, i32, *mut GenCell);

/// フレームの前に置く、大きさの記録。フレームの境界（16 バイト）を保つ。
const FRAME_HEAD: usize = 16;

fn frame_layout(size: usize) -> std::alloc::Layout {
    std::alloc::Layout::from_size_align(size + FRAME_HEAD, 16).expect("a coroutine frame has a valid size")
}

extern "C-unwind" fn gen_alloc(size: u64) -> *mut u8 {
    let layout = frame_layout(size as usize);
    // SAFETY: 大きさは 0 でない。先頭に大きさを書いてから、その後ろを渡す
    unsafe {
        let p = std::alloc::alloc(layout);
        if p.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        p.cast::<u64>().write(size);
        p.add(FRAME_HEAD)
    }
}

extern "C-unwind" fn gen_free(frame: *mut u8) {
    // SAFETY: `gen_alloc` が返したポインタを、生成コードが 1 度だけ渡す
    unsafe {
        let p = frame.sub(FRAME_HEAD);
        std::alloc::dealloc(p, frame_layout(p.cast::<u64>().read() as usize));
    }
}

/// ジェネレータが持つ、ハンドルの値の表と反復の表。
struct GenStore {
    arena: Arena,
    iters: Vec<NativeIter>,
}

thread_local! {
    /// 使い終わった表（決まったハンドルの値を入れ直さずに使い回す）。
    static STORES: RefCell<Vec<GenStore>> = const { RefCell::new(Vec::new()) };
}

/// 使い回す表の数の上限。
const STORES_KEPT: usize = 16;

impl GenStore {
    fn take() -> GenStore {
        STORES
            .with(|s| s.borrow_mut().pop())
            .unwrap_or_else(|| GenStore { arena: Arena::with_fixed_values(8), iters: Vec::new() })
    }

    /// 中の値を捨てて返す。
    fn give_back(mut self) {
        self.iters.clear();
        self.arena.truncate(INT_CACHE_BASE);
        // スレッドの終わりに捨てたものは返さない
        let _ = STORES.try_with(|s| {
            let mut kept = s.borrow_mut();
            if kept.len() < STORES_KEPT {
                kept.push(self);
            }
        });
    }

    /// スレッドの状態の表と入れ替える。
    fn swap(&mut self) {
        with_state(|s| {
            let st = &mut *s.borrow_mut();
            std::mem::swap(&mut st.arena, &mut self.arena);
            std::mem::swap(&mut st.iter_table, &mut self.iters);
        });
    }
}

/// 機械語の `gen` の、中断している本体。
pub(crate) struct NativeGen {
    /// ジェネレータ関数。本体は捕まえた変数のセルのポインタを、参照を足さずに持つ
    f: Rc<GeneratorFnValue>,
    entry: Rc<NativeClosure>,
    /// 始めるまで持つ引数（宣言の順）
    args: Vec<Value>,
    cell: Box<GenCell>,
    store: Option<GenStore>,
    /// 中断した位置で処理していた例外（`except` の中の `yield`）
    handling: Vec<Option<Box<RaisedError>>>,
}

impl NativeGen {
    /// `f` の本体 `entry` を、束縛を済ませた引数 `args` で始める前の状態。
    pub(crate) fn new(f: Rc<GeneratorFnValue>, entry: Rc<NativeClosure>, args: Vec<Value>) -> NativeGen {
        let cell = GenCell {
            value: 0,
            kind: a::GEN_DONE,
            frame: std::ptr::null_mut(),
            resume: None,
            destroy: None,
            throw: 0,
            alloc: gen_alloc,
            free: gen_free,
        };
        NativeGen { f, entry, args, cell: Box::new(cell), store: None, handling: Vec::new() }
    }

    /// 次の `yield` まで進め、その値を返す。本体が終われば `None`。`throw` なら中断点へ `GeneratorExit` を投げてから進める。
    ///
    /// 大域・クラスの文脈・呼び出しの名前は、呼ぶ側（`Interpreter::resume_producer`）が張る。
    pub(crate) fn step(&mut self, interp: &mut Interpreter, throw: bool) -> Result<Option<Value>, String> {
        let started = !self.cell.frame.is_null();
        if throw && !started {
            // 始まっていない本体に、走らせる `finally` は無い
            return Ok(None);
        }
        crate::vm::run::enter_depth(interp)?;
        let mut store = self.store.take().unwrap_or_else(GenStore::take);
        store.swap();
        let outermost = with_state(|s| {
            let mut st = s.borrow_mut();
            st.call_depth += 1;
            let outermost = st.call_depth == 1;
            if outermost {
                st.interp_ptr = interp as *mut Interpreter;
            }
            outermost
        });
        let handling = crate::interpreter::handling::handling_depth();
        crate::interpreter::handling::put_handling(std::mem::take(&mut self.handling));
        if throw {
            callbacks::set_native_error("GeneratorExit: generator is being closed".to_string());
            self.cell.throw = 1;
        }

        let cell: *mut GenCell = &mut *self.cell;
        let running = Running(cell);
        if started {
            // SAFETY: 中断しているフレームを、入口が書いた関数で再開する
            unsafe { (*cell).resume.expect("a started generator wrote its functions")((*cell).frame) };
        } else {
            let mut handles: Vec<i64> = Vec::with_capacity(self.args.len() + self.entry.captures.len());
            handles.extend(self.args.drain(..).map(push_handle));
            callbacks::push_gen_captures(&self.f, &self.entry, &mut handles);
            // SAFETY: `entry` は、今の exe か版の合う arrow が作った DLL の `_gen` の入口。セルはジェネレータが終わるまで動かない
            unsafe {
                let start: GenEntry = std::mem::transmute(self.entry.entry);
                start(handles.as_ptr(), handles.len() as i32, cell);
            }
        }

        drop(running);
        let out = self.outcome();
        let inside = crate::interpreter::handling::handling_depth() - handling;
        if inside > 0 {
            self.handling = crate::interpreter::handling::take_handling(inside);
        }
        with_state(|s| {
            let mut st = s.borrow_mut();
            st.call_depth -= 1;
            if outermost {
                st.interp_ptr = std::ptr::null_mut();
                st.cstr_bufs.clear();
                st.protocol_args.clear();
                st.nested_saves.clear();
            }
        });
        store.swap();
        interp.call_depth -= 1;
        match out {
            Ok(Some(_)) => self.store = Some(store),
            Ok(None) | Err(_) => {
                self.cell.frame = std::ptr::null_mut();
                store.give_back();
            }
        }
        out
    }

    /// 生成コードがセルに書いた結果。エラーは、スレッドの状態がインタープリターを指している間に取り出す。
    fn outcome(&self) -> Result<Option<Value>, String> {
        let bits = self.cell.value;
        Ok(Some(match self.cell.kind {
            a::GEN_INT => Value::Int(bits as i64),
            a::GEN_FLOAT => Value::Float(f64::from_bits(bits)),
            a::GEN_HANDLE => with_state(|s| s.borrow().clone_value(bits as i64)),
            a::GEN_FRESH => with_state(|s| callbacks::take_handle(&mut s.borrow_mut(), bits as i64, true)),
            a::GEN_DONE => return take_error().map_or(Ok(None), Err),
            a::GEN_FAILED => {
                return Err(take_error().unwrap_or_else(|| "NativeError: a generator failed without an error".to_string()));
            }
            other => unreachable!("unknown generator state {other}"),
        }))
    }
}

/// 本体が走っている印。本体の中の panic がここを通ったら（コールバックは `extern "C-unwind"`）、フレームは中断した位置に無いので、
/// 捨てる関数に渡さずに手放す（確保は残る。panic したタスクはインタープリターごと捨てる・`async_mgr::guard_task`）。
struct Running(*mut GenCell);

impl Drop for Running {
    fn drop(&mut self) {
        if std::thread::panicking() {
            // SAFETY: セルは `NativeGen` が持ち、`step` の間は動かない
            unsafe { (*self.0).frame = std::ptr::null_mut() };
        }
    }
}

impl Drop for NativeGen {
    fn drop(&mut self) {
        let frame = std::mem::replace(&mut self.cell.frame, std::ptr::null_mut());
        if !frame.is_null() {
            // SAFETY: 中断しているフレームを 1 度だけ捨てる。DLL はインタープリターが値を捨て終えるまで読み込んだまま
            unsafe { self.cell.destroy.expect("a started generator wrote its functions")(frame) };
        }
        if let Some(store) = self.store.take() {
            store.give_back();
        }
    }
}
