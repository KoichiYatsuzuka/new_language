// vm/mod.rs — バイトコード VM（Phase V）。公開 API: compile_* / run。
//
// **解釈経路の唯一の実行形**（D2）。Phase R で解決済みの AST（`Resolution::Local` 等）を入力に
// Chunk へコンパイルし、専用スタックマシンで実行する。入口は 6 つ:
// 関数本体（`compile_fn`）／最上位の 1 文（`compile_toplevel_stmt`）／import モジュール本体の
// 1 文（`compile_module_stmt`・#42）／定義文脈の式（`compile_definition_expr`・#41）／
// async 本体（`compile_async_body`）／デバッガ REPL の 1 文（`compile_debug`）。
//
// ⚠ **フォールバックは存在しない**（#3 → #33 で `VmMode`・`--vm`・ツリーウォークの制御フローを
// すべて削除した）。載せられない構文に出会ったらコンパイラは `None` を返し、呼び出し側は
// **`VmForceError` で停止する**。ツリーウォーク（`exec()`）が実行するのは**定義文だけ**（#10-d）。
//
// ⚠ VM は「解決情報が揃っている」前提（#3/#36）。`resolve_and_annotate`（#88 で 1 本化）＋
// `set_toplevel_globals` を供給しない入口では、正しいコードでも `VmForceError` になる。
// **入口ごとに配線する責任がある**（`run_program`・REPL・テストヘルパー・モジュール本体）。
//
// ── feature `vm`（既定で有効・full_compile_plan.md 6-3・D-20）──
// 外すと、バイトコードのコンパイラ（`compiler` の大部分）・命令（`op`）・実行（`run`）・チャンク（`chunk`）が無いビルドになる
// （`crates/arrow-core`: 単独で動くプログラムの付属 DLL と exe の中身）。代わりに同じ名前の `absent` が入る: チャンクは作れない型なので、
// VM を走らせるコードはビルドの時点で消える。`call_mask` / `type_tag` / `depth` / `run_report` と、`compiler` の `decls` / `slots`（宣言の規則）・
// `diag`（組み込みの名前の表）は、VM に頼らないので、どちらのビルドにも入る。

pub(crate) mod call_mask;
pub(crate) mod depth;
pub(crate) mod run_report;
pub(crate) mod type_tag;

#[cfg(feature = "vm")]
pub mod chunk;
#[cfg(feature = "vm")]
pub mod compiler;
#[cfg(feature = "vm")]
pub mod disasm;
#[cfg(feature = "vm")]
pub mod op;
/// op → 宣言順インデックス / 名前表（`--features prof` 専用・自動生成）。
#[cfg(feature = "prof")]
pub mod op_prof;
#[cfg(feature = "vm")]
mod operands;
#[cfg(feature = "vm")]
pub mod peephole;
#[cfg(feature = "vm")]
pub mod run;

#[cfg(feature = "vm")]
pub use chunk::Chunk;
#[cfg(feature = "vm")]
pub use compiler::{
    compile_async_body, compile_debug, compile_definition_expr, compile_fn, compile_module_stmt, compile_toplevel_stmt,
};
pub use compiler::is_toplevel_compile_target;
#[cfg(feature = "vm")]
pub use run::run;

#[cfg(not(feature = "vm"))]
mod absent;
#[cfg(not(feature = "vm"))]
pub use absent::*;
/// 宣言の規則と組み込みの名前の表だけ（コンパイラ本体は無い）。
#[cfg(not(feature = "vm"))]
pub mod compiler {
    mod decls;
    mod diag;
    mod slots;
    pub use decls::is_toplevel_compile_target;
    pub(crate) use decls::{binding_mutability, let_bind, LetBind, MAX_FINALLY_NEST};
    pub use diag::expr_kind;
    pub(crate) use diag::{VM_BUILTIN_KW_NAMES, VM_BUILTIN_NAMES};
}

/// バイトコードにできなかった（VM の無いビルドでは、機械語の無い）`what` を走らせようとしたときのエラー。
/// ⚠ 黙って飛ばさない: フォールバックは無い（#3・#33）。
pub(crate) fn not_runnable(what: &str) -> String {
    if cfg!(feature = "vm") {
        format!("VmForceError: cannot compile {what} to bytecode")
    } else {
        format!("NativeLoadError: {what} has no compiled code, and this program has no VM")
    }
}
