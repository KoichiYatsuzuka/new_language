// cb_count.rs — 診断 `AR_CB_COUNT=1`: コンパイル済みのコードがコールバックを呼んだ回数を欄ごとに数える（object_memory_plan.md 3-15）。
//
// 目標（利用者の方針 2026-12-07）はコンパイル済みのコードをインタープリターなしで動く形にすること。静的な呼び出し箇所の数
// （`scripts/handle_census.ps1`）は外れた道の箇所も数えるので、実行時に本当に呼んだ回数をここで数える:
// - `AR_CB_COUNT` を付けて `--compile` すると、生成 IR のコールバックを引くたびに DLL の表 `_cb_counts`（欄ごとの `u64`）へ 1 を足す
//   （`llvm_codegen::cb_count_instrument`）
// - `AR_CB_COUNT` を付けて走らせると、`.arc` を読み込んだときにその表を覚え（[`register`]）、終わったときに全部の表を足して標準エラーへ
//   `CB-COUNT\t<欄>\t<名前>\t<頼り方>\t<回数>` を出す（[`dump`]・回数が 0 の欄は出さない）
// ⚠ 表を読むのはインタープリターのスレッドが終わった後なので、DLL を読み込み直して参照を残し（`forget`）、解放されないようにする。
// ⚠ 誤りで `process::exit` した実行は出さない（`obj_census` と同じ）。

use std::sync::Mutex;

/// 覚えた表の (`.arc` の番地〔表示用〕, 表の先頭の番地)。
static TABLES: Mutex<Vec<(String, usize)>> = Mutex::new(Vec::new());

/// `AR_CB_COUNT` が空でない値で設定されているか。
pub(crate) fn enabled() -> bool {
    std::env::var("AR_CB_COUNT").is_ok_and(|v| !v.is_empty())
}

/// 読み込んだ `.arc`（`lib_path`）に回数の表があれば覚える（無ければ何もしない: `AR_CB_COUNT` を付けずにコンパイルしたもの）。
#[cfg(feature = "native")]
pub(crate) fn register(lib_path: &std::path::Path) {
    if !enabled() {
        return;
    }
    // 終わりまで解放させない参照（読み込み直すと参照の数が増えるだけ・同じ番地に載る）
    // SAFETY: 既に読み込んだ DLL をもう一度読み込むだけ（初期化は走り終えている）
    let Ok(lib) = (unsafe { libloading::Library::new(lib_path) }) else { return };
    // SAFETY: 表は生成コードが `[N x i64]` の大域として出す。番地だけを覚える
    let table = unsafe { lib.get::<*mut u64>(b"_cb_counts\0") }.ok().map(|s| *s as usize);
    if let Some(t) = table {
        TABLES.lock().unwrap_or_else(|e| e.into_inner()).push((lib_path.display().to_string(), t));
        std::mem::forget(lib);
    }
}

/// 全部の表を欄ごとに足して標準エラーへ出す（[`enabled`] のときだけ main が呼ぶ）。
pub(crate) fn dump() {
    let n = crate::arc_format::CALLBACK_TABLE_LEN as usize;
    let mut sum = vec![0u64; n];
    let tables = TABLES.lock().unwrap_or_else(|e| e.into_inner());
    for (_, t) in tables.iter() {
        for (i, s) in sum.iter_mut().enumerate() {
            // SAFETY: 表は DLL の大域（`n` 個の `u64`）で、DLL は `register` が解放させない。加算は原子的な命令なので、読むのはスレッドが
            //   全部終わった後
            *s += unsafe { std::ptr::read_volatile((*t as *const u64).add(i)) };
        }
    }
    eprintln!("CB-COUNT-TABLES\t{}", tables.len());
    for (i, c) in sum.iter().enumerate() {
        if *c == 0 {
            continue;
        }
        let (name, kind) = crate::partial_compiler::llvm_codegen::cb_name_kind(i).unwrap_or(("?", "UNCLASSIFIED"));
        eprintln!("CB-COUNT\t{i}\t{name}\t{kind}\t{c}");
    }
}
