//! 出来合いの exe（full_compile_plan.md 4-1）。`arrow --bundle <フォルダ> -o <exe>` がこの exe の写しの後ろにモジュールの束を付ける。
//!
//! 起動すると自分の末尾の束を、自分のフォルダの `modules` に置いたものとして読み、その入口を実行する（処理は全部 `arrow_core::run_bundled_exe`。VM は入っていない・6-5）。
//! 引数は全部利用者の引数。束の付いていない exe は `--arrow-runtime-version` で版を答える。

fn main() {
    std::process::exit(arrow_core::run_bundled_exe());
}
