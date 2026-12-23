// vm/run_report.rs — 診断 `AR_VM_RUNS=1`: VM が走った所を標準エラーへ出す（full_compile_plan.md 6-1）。
//
// 目標 3（付属 DLL と exe に VM を含めない）までの残りを測る。単独で動くプログラムが VM を使った所を、
// `VM-RUN<TAB><段階><TAB><種類><TAB><ファイル>:<行>` の行で出す（同じ行は 1 度だけ）。
// - 段階: `expand` はメタ関数の展開（起動時に走る・6-2 で無くす）、`run` はプログラムの実行
// - 種類: `call` は関数・最上位の文など、`resume` はジェネレータの再開
// - 位置: 走らせたバイトコードの最初の文の位置（無ければ `?`）
// `scripts/standalone_gate.ps1` が読んで、VM を使ったプログラムを数える。

use crate::interpreter::Interpreter;
use crate::vm::Chunk;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// `AR_VM_RUNS` が空でない値で設定されていれば、`chunk` を走らせることを出す（VM の入口 `vm::run` / `resume_frame` が呼ぶ）。
#[inline]
pub(super) fn note(interp: &Interpreter, chunk: &Chunk, kind: &str) {
    static ON: OnceLock<bool> = OnceLock::new();
    if *ON.get_or_init(|| std::env::var("AR_VM_RUNS").is_ok_and(|v| !v.is_empty())) {
        report(interp, chunk, kind);
    }
}

#[cold]
fn report(interp: &Interpreter, chunk: &Chunk, kind: &str) {
    static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    let stage = if interp.is_meta_expanding() { "expand" } else { "run" };
    let at = chunk.spans.first().map_or_else(|| "?".to_string(), |s| format!("{}:{}", s.file, s.line));
    let line = format!("VM-RUN\t{stage}\t{kind}\t{at}");
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.get_or_insert_with(HashSet::new).insert(line.clone()) {
        eprintln!("{line}");
    }
}
