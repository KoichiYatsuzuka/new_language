// build.rs — Linux のリンクの指定。ルートの `build.rs` の `keep_python_slots` と同じ（full_compile_plan.md 7-3）。

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "linux") {
        println!("cargo:rustc-link-arg=-Wl,--no-relax");
    }
}
