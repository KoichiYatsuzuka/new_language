// vm/run_report.rs — 診断 `AR_VM_RUNS=1`: VM と解析器が走った所を標準エラーへ出す（full_compile_plan.md 6-1・6-2）。
//
// 目標 3（付属 DLL と exe に VM を含めない）までの残りを測る。単独で動くプログラムが VM を使った所を、
// `VM-RUN<TAB><段階><TAB><種類><TAB><ファイル>:<行>` の行で出す（同じ行は 1 度だけ）。
// - 段階: `expand` はメタ関数の展開（単独で動くプログラムではビルドのときに済んでいる・6-2）、`run` はプログラムの実行
// - 種類: `call` は関数・最上位の文など、`resume` はジェネレータの再開
// - 位置: 走らせたバイトコードの最初の文の位置（無ければ `?`）
//
// 解析器（構文解析・メタ関数の展開・型検査）は `FRONT-RUN<TAB><段階><TAB><種類><TAB><ファイル>` の行で出す。
// - 段階: `start` はプログラムの最初の文を走らせる前、`run` は後（`parse_ar` など、プログラムが頼んだもの）
// - 種類: `parse` / `expand` / `check`
// `scripts/standalone_gate.ps1` が読んで、VM を使ったプログラムと、起動時に解析器を使ったプログラムを数える。

use crate::interpreter::Interpreter;
use crate::vm::Chunk;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// プログラムの最初の文を走らせ始めたか。
static STARTED: AtomicBool = AtomicBool::new(false);

#[inline]
fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("AR_VM_RUNS").is_ok_and(|v| !v.is_empty()))
}

/// `AR_VM_RUNS` が空でない値で設定されていれば、`chunk` を走らせることを出す（VM の入口 `vm::run` / `resume_frame` が呼ぶ）。
#[inline]
pub(super) fn note(interp: &Interpreter, chunk: &Chunk, kind: &str) {
    if on() {
        report(interp, chunk, kind);
    }
}

/// プログラムの最初の文を走らせる前に呼ぶ。
#[allow(dead_code)] // VS Code 拡張の解析器はプログラムを走らせない
pub(crate) fn program_starts() {
    STARTED.store(true, Ordering::Relaxed);
}

/// 解析器の入口（構文解析・展開・型検査）が呼ぶ。`file` は分からなければ空。
#[inline]
pub(crate) fn note_front(kind: &str, file: &str) {
    if on() {
        let stage = if STARTED.load(Ordering::Relaxed) { "run" } else { "start" };
        print_once(format!("FRONT-RUN\t{stage}\t{kind}\t{file}"));
    }
}

#[cold]
fn report(interp: &Interpreter, chunk: &Chunk, kind: &str) {
    let stage = if interp.is_meta_expanding() { "expand" } else { "run" };
    let at = chunk.spans.first().map_or_else(|| "?".to_string(), |s| format!("{}:{}", s.file, s.line));
    print_once(format!("VM-RUN\t{stage}\t{kind}\t{at}"));
}

fn print_once(line: String) {
    static SEEN: Mutex<Option<HashSet<String>>> = Mutex::new(None);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.get_or_insert_with(HashSet::new).insert(line.clone()) {
        eprintln!("{line}");
    }
}
