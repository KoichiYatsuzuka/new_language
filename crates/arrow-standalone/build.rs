// build.rs — `arrow-core` のビルドの識別子を、静的ライブラリの入口の名前（`src/lib.rs`）に使えるようにする（full_compile_plan.md 6-7）。

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    // ルートの `build.rs` が出す（`crates/arrow-core/Cargo.toml` の `links`）
    let id = std::env::var("DEP_ARROW_CORE_BUILD_ID").expect("arrow-core's build script gives its build id");
    println!("cargo:rustc-env=ARROW_BUILD_ID={id}");
    // ルートの `build.rs` の `keep_python_slots` と同じ指定（full_compile_plan.md 7-3）
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "linux") {
        println!("cargo:rustc-link-arg=-Wl,--no-relax");
    }
    // macOS: `macos_python` と同じ指定（7-10）
    if let Some(stub) = std::env::var_os("DEP_ARROW_CORE_PY_DATA") {
        println!("cargo:rustc-link-arg=-Wl,-weak_library,{}", stub.to_string_lossy());
    }
}
