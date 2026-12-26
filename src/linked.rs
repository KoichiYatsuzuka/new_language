// linked.rs — 機械語を exe に直接リンクしたプログラム（`arrow --standalone-exe`・full_compile_plan.md 6-7・D-23）の、実行時の側。
//
// exe は 3 つをリンクしたもの: モジュールごとのオブジェクト・実行時の静的ライブラリ（`crates/arrow-standalone`・VM は無い）・記号の表と `main`
// （`partial_compiler::linker` が作る）。`main` は [`arrow_linked_main_<ビルドの識別子>`](main_symbol) に表を渡すだけ。
//
// 表は、全モジュールの公開の記号（`ar$pkg.util$f_tl`・`llvm_codegen::public_names`）の名前と番地を、名前のバイトの順に並べたもの。DLL の
// `GetProcAddress` の代わりに [`symbol`] が引く（`NativeLibWrapper::symbol`）。
//
// 機械語でないもの（写し `program.image`・`standalone.json`・Python のモジュール）は、今までどおり exe の後ろに付けた束から読む（`crate::bundle`）。

use crate::build_target::Target;
use std::ffi::c_void;
use std::sync::OnceLock;

/// `target` 向けの、生成した `main` が呼ぶ関数の名前（定義は静的ライブラリの `crates/arrow-standalone/src/lib.rs`・中身は [`run`]）。ビルドの識別子
/// （`build.rs`）が入るので、違うソースから作った静的ライブラリとはリンクできない（リンカーが「記号が無い」と言う・`partial_compiler::linker`）。
pub fn main_symbol(target: Target) -> String {
    format!("arrow_linked_main_{}", crate::build_id::of_target(target))
}

/// 記号 1 つ。`partial_compiler::linker` が作る表の要素 `{ ptr, i64, ptr }` と同じ並び。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LinkedSymbol {
    name: *const u8,
    name_len: usize,
    addr: *const c_void,
}

// SAFETY: exe の中の定数だけを指す（書き換わらない）
unsafe impl Send for LinkedSymbol {}
// SAFETY: 同上
unsafe impl Sync for LinkedSymbol {}

impl LinkedSymbol {
    fn name(&self) -> &'static [u8] {
        // SAFETY: 名前はリンカーに渡した定数（`name_len` バイト）で、プロセスの終わりまで在る
        unsafe { std::slice::from_raw_parts(self.name, self.name_len) }
    }
}

static TABLE: OnceLock<&'static [LinkedSymbol]> = OnceLock::new();

/// 記号 `name`（頭を含む）の番地。無ければ `None`。
pub fn symbol(name: &str) -> Option<*const c_void> {
    find(TABLE.get()?, name)
}

/// 記号の頭が `head` のモジュール（`ar$pkg.util$`）をリンクしたか。
pub fn has_module(head: &str) -> bool {
    TABLE.get().is_some_and(|t| starts_with(t, head))
}

fn find(table: &[LinkedSymbol], name: &str) -> Option<*const c_void> {
    let at = table.binary_search_by(|s| s.name().cmp(name.as_bytes())).ok()?;
    Some(table[at].addr)
}

fn starts_with(table: &[LinkedSymbol], head: &str) -> bool {
    let at = table.partition_point(|s| s.name() < head.as_bytes());
    table.get(at).is_some_and(|s| s.name().starts_with(head.as_bytes()))
}

/// 生成した `main` から（[`main_symbol`] を通って）呼ばれる: 表を覚えて、プログラムを走らせ、プロセスを終える。
///
/// # Safety
/// `table` は `count` 個の [`LinkedSymbol`]（exe の中の定数・名前の順）。
// ⚠ VM のある lib（`arrow.exe`）には要らない。
// ⚠ ここに `#[export_name]` を付けない: 同じ lib から作る付属 DLL（cdylib）が公開してしまう（3-3）。
#[cfg(all(feature = "native", not(feature = "vm")))]
pub unsafe fn run(table: *const LinkedSymbol, count: usize) -> ! {
    // SAFETY: 呼ぶ側の約束
    let table = unsafe { std::slice::from_raw_parts(table, count) };
    // ⚠ `main` から 1 回だけ呼ばれるので、2 度目の代入は無い
    let _ = TABLE.set(table);
    // Rust の `main` から始まる exe なら、標準ライブラリが始めにすること
    #[cfg(windows)]
    crate::stack_overflow::report();
    // 閉じたパイプへの書き込みは、プロセスを終わらせずにエラーにする（Unix のスタックの尽きた表示は `run_loaded` が付ける）
    // SAFETY: シグナルの動作を変えるだけ
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_IGN)
    };
    std::process::exit(crate::run_linked_exe())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbols_are_found_by_their_whole_name() {
        let names = ["ar$a$f_tl", "ar$a.b$f_tl", "ar$a:2$f_tl", "ar$b$ar_init"];
        let mut table: Vec<LinkedSymbol> = names
            .iter()
            .enumerate()
            .map(|(i, n)| LinkedSymbol { name: n.as_ptr(), name_len: n.len(), addr: (i + 1) as *const c_void })
            .collect();
        table.sort_by(|a, b| a.name().cmp(b.name()));
        for (i, n) in names.iter().enumerate() {
            assert_eq!(find(&table, n), Some((i + 1) as *const c_void), "{n}");
        }
        assert_eq!(find(&table, "ar$a$f"), None);
        assert_eq!(find(&table, "ar$c$f_tl"), None);
        assert!(starts_with(&table, "ar$a$") && starts_with(&table, "ar$b$"));
        assert!(!starts_with(&table, "ar$a.c$") && !starts_with(&table, "ar$z$"));
    }
}
