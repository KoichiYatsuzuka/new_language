//! wasm32 向けの ABI。
//!
//! `wasm-bindgen` は**使わない**。追加のツールチェーン（`wasm-bindgen-cli` / `wasm-pack`）を
//! ビルド手順に持ち込まずに済ませたいので、素の `extern "C"` と線形メモリだけで
//! やり取りする。ホスト（VS Code 拡張）側は Node 標準の `WebAssembly` API だけで動く。
//!
//! # 呼び出し手順（ホスト側）
//! ```js
//! const ptr = ar_alloc(bytes.length);
//! new Uint8Array(memory.buffer, ptr, bytes.length).set(bytes);
//! ar_analyze(ptr, bytes.length);
//! const out = new Uint8Array(memory.buffer, ar_result_ptr(), ar_result_len());
//! const json = new TextDecoder().decode(out);
//! ar_free(ptr, bytes.length);
//! ```
//! `ar_analyze` の結果は次の `ar_analyze` まで有効。
//!
//! # ホスト関数（`arrow_host`）
//!
//! import 先を読むため、wasm はホストの関数（`vscode-extension/src/wasm_host.ts` の `hostImports`）を
//! `arrow_host` モジュールとして要求する。呼ぶのは `src/import_fs.rs` の wasm 版だけ。
//! ⚠ インスタンスを作るときに渡さないと読み込みに失敗する（`WebAssembly.Instance` の LinkError）。

use std::cell::RefCell;

thread_local! {
    /// 直近の `ar_analyze` が生成した JSON。ホストが読み終わるまで生かしておく。
    static RESULT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// ホストがソースを書き込むためのバッファを確保する。
///
/// # Safety
/// 戻り値は `ar_free` に**同じ `len`** を添えて返すこと。
#[no_mangle]
pub extern "C" fn ar_alloc(len: usize) -> *mut u8 {
    let mut buf = Vec::<u8>::with_capacity(len);
    let ptr = buf.as_mut_ptr();
    std::mem::forget(buf);
    ptr
}

/// `ar_alloc` で確保したバッファを解放する。
///
/// # Safety
/// `ptr` は `ar_alloc(len)` の戻り値でなければならない。
#[no_mangle]
pub unsafe extern "C" fn ar_free(ptr: *mut u8, len: usize) {
    if ptr.is_null() {
        return;
    }
    drop(Vec::from_raw_parts(ptr, 0, len));
}

/// `ptr[..len]` を UTF-8 の Arrow ソースとして解析し、結果 JSON を内部に保持する。
/// 戻り値は JSON のバイト長（`ar_result_len` と同じ）。
///
/// # Safety
/// `ptr[..len]` が有効な UTF-8 でなければならない（ホストは `TextEncoder` を使うこと）。
#[no_mangle]
pub unsafe extern "C" fn ar_analyze(ptr: *const u8, len: usize) -> usize {
    let bytes = std::slice::from_raw_parts(ptr, len);
    // 不正な UTF-8 が来ても落とさない。エディタのバッファは常に途中状態でありうる。
    let source = String::from_utf8_lossy(bytes);
    let json = crate::analyze::analyze_json(&source, "<buffer>");
    RESULT.with(|r| {
        let mut r = r.borrow_mut();
        *r = json.into_bytes();
        r.len()
    })
}

/// `src[..src_len]` を**ファイル `path` のソース**として解析する（[`ar_analyze`] と同じ結果の形）。
///
/// import は CLI と同じ規則で `path` から探す（`analyze::analyze_file_json`）。`path` は
/// `/D:/a/b.ar` の形（ホストの `toWasmPath`）。
///
/// # Safety
/// `path[..path_len]` / `src[..src_len]` が有効な UTF-8 でなければならない。
#[no_mangle]
pub unsafe extern "C" fn ar_analyze_at(
    path: *const u8,
    path_len: usize,
    src: *const u8,
    src_len: usize,
) -> usize {
    let path = String::from_utf8_lossy(std::slice::from_raw_parts(path, path_len)).into_owned();
    let source = String::from_utf8_lossy(std::slice::from_raw_parts(src, src_len));
    let json = crate::analyze::analyze_file_json(&source, &path);
    RESULT.with(|r| {
        let mut r = r.borrow_mut();
        *r = json.into_bytes();
        r.len()
    })
}

/// 保持している import 先のモジュールを捨てる（`analyze::invalidate_modules`）。
///
/// ホストは import 先になりうるファイル（`.ar` / `.py` / `.h` / `ar_config.json` …）の変更を見張り、
/// 変わったら呼ぶ。次の解析で読み直す（打鍵ごとには読み直さない・editor_import_resolution_plan.md D-2）。
#[no_mangle]
pub extern "C" fn ar_invalidate_modules() {
    crate::analyze::invalidate_modules();
}

/// 組み込み関数の宣言（`src/built_in_stab/builtins.ars`）の本文を結果バッファに置く。
/// 戻り値はバイト長（`ar_result_ptr` / `ar_result_len` で読む。次の `ar_analyze` まで有効）。
///
/// 型検査器が埋め込んでいる本文（`type_check::builtins::SOURCE`）と**同じもの**を渡すので、
/// 拡張の hover・補完・シグネチャヘルプと型検査が別々の宣言を見ることはない
/// （以前は拡張が自前の `builtins.ars` を読んでいた）。
#[no_mangle]
pub extern "C" fn ar_builtins() -> usize {
    RESULT.with(|r| {
        let mut r = r.borrow_mut();
        *r = crate::type_check::builtins::SOURCE.as_bytes().to_vec();
        r.len()
    })
}

/// 型注釈に書ける組み込みの型名の一覧（JSON）を結果バッファに置く。戻り値はバイト長（[`ar_builtins`] と同じ読み方）。
///
/// `int` / `str` / `float` … は `builtins.ars` では変換関数（`fn int(..)`）として宣言されているので、宣言表からは
/// 型として補完に出せない。型検査器の表（`type_check::types::BUILTIN_TYPE_NAMES` と `ast::C_ABI_TYPES`）を渡す。
#[no_mangle]
pub extern "C" fn ar_builtin_types() -> usize {
    let json = crate::analyze::builtin_types_json();
    RESULT.with(|r| {
        let mut r = r.borrow_mut();
        *r = json.into_bytes();
        r.len()
    })
}

/// 補完に出す予約語の一覧（JSON）を結果バッファに置く（open_bugs.md #86）。戻り値はバイト長（[`ar_builtins`] と同じ読み方）。
/// 一覧は字句解析器のもの（`lexer::KEYWORDS`）で、文の先頭に来るか・文の途中に来るかのフラグが付く（`analyze::keywords_json`）。
#[no_mangle]
pub extern "C" fn ar_keywords() -> usize {
    let json = crate::analyze::keywords_json();
    RESULT.with(|r| {
        let mut r = r.borrow_mut();
        *r = json.into_bytes();
        r.len()
    })
}

/// メタ関数の中だけで使える関数と組み込みの装飾子（JSON・`analyze::meta_builtins_json`）を結果バッファに置く（metafn_env_plan.md 7-2）。
/// 戻り値はバイト長（[`ar_builtins`] と同じ読み方）。
#[no_mangle]
pub extern "C" fn ar_meta_builtins() -> usize {
    let json = crate::analyze::meta_builtins_json();
    RESULT.with(|r| {
        let mut r = r.borrow_mut();
        *r = json.into_bytes();
        r.len()
    })
}

/// 組み込みの値のメソッドの表（JSON）を結果バッファに置く（`.` の補完・ホバー・open_bugs.md #66）。戻り値はバイト長
/// （[`ar_builtins`] と同じ読み方）。型検査器が戻り値の型に使う表（`type_check::builtin_method_sigs`）と同じ。
#[no_mangle]
pub extern "C" fn ar_builtin_methods() -> usize {
    let json = crate::analyze::builtin_methods_json();
    RESULT.with(|r| {
        let mut r = r.borrow_mut();
        *r = json.into_bytes();
        r.len()
    })
}

/// 直近の解析結果 JSON の先頭ポインタ。
#[no_mangle]
pub extern "C" fn ar_result_ptr() -> *const u8 {
    RESULT.with(|r| r.borrow().as_ptr())
}

/// 直近の解析結果 JSON のバイト長。
#[no_mangle]
pub extern "C" fn ar_result_len() -> usize {
    RESULT.with(|r| r.borrow().len())
}
