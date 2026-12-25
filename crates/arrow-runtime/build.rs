// build.rs — Linux と macOS のリンクの指定。ルートの `build.rs` の `keep_python_slots` / `macos_python` と同じ（full_compile_plan.md 7-3・7-10）。

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "linux") {
        println!("cargo:rustc-link-arg=-Wl,--no-relax");
    }
    // macOS: `macos_python` と同じ指定（7-10）
    if let Some(stub) = std::env::var_os("DEP_ARROW_CORE_PY_DATA") {
        println!("cargo:rustc-link-arg=-Wl,-weak_library,{}", stub.to_string_lossy());
    }
}
