// vm/absent.rs — VM の無いビルド（feature `vm` なし・full_compile_plan.md 6-3・D-20）で `vm` の代わりに入る、同じ名前の型と関数。
//
// `Chunk`（バイトコード）は値を作れない型なので、チャンクを受け取る関数は呼べず、VM の経路は全部ここで行き止まりになる。コンパイルする
// 関数（`compile_*`）は「載らない」（`None`）を返し、呼ぶ側はいつもの経路でエラーにする（黙って飛ばさない）。
// 値の型（関数の値）とインタープリターの状態が VM のスロットを持つので、型の名前だけは要る。

use crate::ast::{Expr, Param, Stmt};
use crate::interpreter::{CapturedVar, Interpreter, Value};
use crate::token::Span;
use crate::type_check::AstAnnotations;
use std::collections::HashMap;
use std::convert::Infallible;
use std::rc::Rc;

pub use chunk::Chunk;

pub mod op {
    pub(crate) use crate::vm::call_mask::*;
    pub use crate::vm::type_tag::{DeclKind, TypeTag};
}

pub mod chunk {
    use super::*;

    /// バイトコード。⚠ `never` があるので値は作れない。ほかのスロットは、VM の外のコードが読む名前だけ。
    pub struct Chunk {
        pub(super) never: Infallible,
        pub fn_name: String,
        pub n_locals: usize,
        pub local_names: Vec<String>,
        pub captured_slots: Vec<(String, u16)>,
        pub param_plain: u32,
        pub param_float: u32,
        pub ret_float: bool,
        pub readonly_name: bool,
        pub confined_writer_name: bool,
        pub names: Vec<String>,
        pub spans: Vec<Span>,
        pub ffi_call_info: HashMap<u32, (u32, u32)>,
    }

    impl Chunk {
        pub fn set_nested_qualnames(&mut self, _: &str) {
            match self.never {}
        }
    }

    /// 定義サイトのチャンクの置き場。いつも「載らない」。
    #[derive(Clone, Default, Debug)]
    pub struct SharedFnChunk;

    impl SharedFnChunk {
        pub fn lookup(&self, _: &Rc<AstAnnotations>) -> Option<Option<Rc<Chunk>>> {
            Some(None)
        }
        pub fn store(&self, _: Rc<AstAnnotations>, _: Option<Rc<Chunk>>) {}
    }
}

pub mod run {
    use super::*;
    pub(crate) use crate::vm::depth::enter_depth;

    /// VM のコールスタックの段。積むのは VM だけなので、値は作れない。
    pub(crate) struct CallFrame {
        pub(crate) self_val: Option<Value>,
        pub(crate) callee: Rc<Chunk>,
        never: Infallible,
    }

    /// 呼び出しの段を積めたか。積むのは VM だけなので、値は使われない。
    #[allow(dead_code)]
    pub(crate) enum EnterCall {
        Entered,
        NotTaken,
    }

    /// 例外の処理の中のフラグ（VM のフレームが持つ）。
    pub(crate) struct Handler(#[allow(dead_code)] Infallible);
}

/// `vm::run::run` と同じ。チャンクの値が無いので呼べない。
pub fn run(
    _: &mut Interpreter,
    chunk: &Chunk,
    _: &mut Vec<Value>,
    _: usize,
    _: Option<&HashMap<String, CapturedVar>>,
) -> Result<Value, String> {
    match chunk.never {}
}

pub fn compile_fn(_: &[Param], _: &[Stmt], _: Rc<AstAnnotations>, _: &[String], _: &[String]) -> Option<Chunk> {
    None
}

pub fn compile_toplevel_stmt(_: &Stmt, _: Rc<AstAnnotations>, _: &HashMap<String, bool>) -> Option<Chunk> {
    None
}

pub fn compile_module_stmt(_: &Stmt, _: Rc<AstAnnotations>, _: &HashMap<String, bool>) -> Option<Chunk> {
    None
}

pub fn compile_definition_expr(_: &Expr, _: Rc<AstAnnotations>) -> Option<Chunk> {
    None
}

pub fn compile_async_body(_: &[Stmt], _: Rc<AstAnnotations>, _: &[(String, bool)]) -> Option<Chunk> {
    None
}
