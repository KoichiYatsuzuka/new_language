//! 実行に使う Python の版（`3.12`）を、`arrow` のビルド（ルートの `build.rs`）と同じ Python に尋ねて `ARROW_PY_VERSION` に書く。
//!
//! 拡張のホスト（`wasm_host.ts`）は、この版の Python から標準ライブラリと site-packages の型を読む（open_bugs.md の #177）。
//! Python が無い機械でもこのクレートはビルドできる（リンクしない）ので、尋ねられなければ書かない（ホストははじめに答えた Python を使う）。

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=PYO3_PYTHON");
    let python = std::env::var("PYO3_PYTHON").unwrap_or_else(|_| if cfg!(windows) { "python" } else { "python3" }.to_string());
    let out = Command::new(&python).args(["-c", "import sys; print('%d.%d' % sys.version_info[:2])"]).output();
    match out.ok().filter(|o| o.status.success()) {
        Some(o) => println!("cargo:rustc-env=ARROW_PY_VERSION={}", String::from_utf8_lossy(&o.stdout).trim()),
        None => println!("cargo:warning=cannot run '{python}'; the extension will read the types of the first Python it finds"),
    }
}
