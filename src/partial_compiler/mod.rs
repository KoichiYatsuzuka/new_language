/// Partial compiler: native code generation, .arc/.ars writing, and stub generation.
///
/// Submodules:
///   llvm_codegen    — LLVM IR text generator (compiled to a DLL by clang)
///   module_compiler — .arc (v0/v1) and .ars writer + runtime cache
///   linker          — links module objects and the runtime library into one exe (`--standalone-exe`)
///   standalone      — `--standalone`: compiles every module a program reaches into one folder
///   stub_gen        — .ars stub text generator
pub mod llvm_codegen;
mod module_compiler;
mod linker;
// ⚠ Rust crate ローダ（`import[rs]`）。外部 `cargo` を起動して DLL を作るので
//   `native` 限定（評価コア切り出し #5）。参照元は `parser/imports/dispatch.rs`
//   （`editor` では型だけを読む `crate::rs_crate::load_types` を使う）と `module_compiler`。
#[cfg(feature = "native")]
pub mod rs_loader;
pub mod stub_gen;

pub mod standalone;

#[cfg(test)]
pub(crate) use module_compiler::arc_of_source;
pub use module_compiler::{
    cache_native, compile, compile_to_bytes, compile_to_object, load_tlc, materialize_native_lib, memory_native_lib_name, native_from_file, native_lib_ext,
    private_temp_dir, take_native_bytes,
    ModuleNative, ModuleObject, NativePayload,
};
