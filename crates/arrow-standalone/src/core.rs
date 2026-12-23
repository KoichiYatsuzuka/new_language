//! VM の無い出来合いの exe（full_compile_plan.md 6-3）。`main.rs` と同じことを、VM を持つ `arrow` でなく `crates/arrow-core` で行う。
//!
//! 目標 3（VM なしで動く）までの進み具合を測る試作で、配らない。ビルドは `cargo build --release -p arrow-standalone --features core`。
//! `arrow.exe` の写しと、この exe の写し（名前を `arrow_standalone.exe` に変える）を 1 つのフォルダに置き、
//! `standalone_gate.ps1 -Goal 2 -Exe <そのフォルダ>\arrow.exe` で動くプログラムを数える（`scripts/standalone_core.ps1`）。

fn main() {
    std::process::exit(arrow_core::run_bundled_exe());
}
