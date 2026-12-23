// obj_census.rs — 診断 `AR_OBJ_CENSUS=1`: オブジェクトを作った数と放した数を種類ごとに数える（object_memory_plan.md 3-8）。
//
// D-8（生成コードがポインタを持ち、参照カウントをその場で増減する）の安全網。生成コードが参照カウントを数え違えると、VM だけで走らせたときと
// コンパイル済みで走らせたときで、終わったときに生きているオブジェクトの数が食い違う（多ければ漏れ、少なければ二重の解放か
// 早すぎる解放）。`scripts/obj_census.ps1` が `gate/` の全部のテストを両方で走らせて、この数を突き合わせる。
//
// 数えるもの（[`ObjKind`]）: インスタンスのブロック（`InstRef`）・`list` / `dict` / `set` のブロック（`SharedColl`）・文字列のボックス（`SharedText`）。
// 数えるのは確保と解放の 1 か所ずつ（`InstRef::alloc` / `free`・`SharedColl::from_data` / `free`・`SharedText::build` / `release`）。
//
// **既定ではコンパイルされない**（`cfg!(feature = "obj_census")` が定数 `false` になり、呼ぶ側ごと消える）。
// `cargo build --release --features obj_census` で作り（`scripts/obj_census.ps1` が `target/objcensus` に作る）、`AR_OBJ_CENSUS=1` で
// 終わったときに標準エラーへ 1 行を出す:
//   `OBJ-CENSUS inst=<作った数>/<放した数> list=.. dict=.. set=.. str=..`
// 出すのは**インタープリタのスレッドが終わった後**（スレッドごとの表〔アリーナ・キャッシュ〕も捨てた後・`main`）。
//
// 放したブロックのフラグ（[`POISON_ON`]）: debug ビルドと feature のビルドでは、放したブロックの管理用の 8 バイトにフラグを書き、参照カウントの増減が
// 放したブロック（参照カウント 0）に触れたら止める（[`freed_touched`]）。⚠ debug ビルドは確保を返すので、返した領域をアロケータが
// 使い直すと見逃す（`list` / `dict` / `set` / 文字列は管理用の 8 バイトがブロックの先頭にあり、アロケータが空きの鎖を書く）。feature の
// ビルドは確保を返さない（[`QUARANTINE`]・中身だけ捨てる）ので、フラグが必ず残る。

use std::sync::atomic::{AtomicU64, Ordering};

/// 数えるオブジェクトの種類。
///
/// - `Instance`: インスタンスのブロック（`InstRef`）
/// - `List` / `Dict` / `Set`: コンテナのブロック（`SharedColl<ListData>` など）
/// - `Str`: 文字列のボックス（`SharedText`。AST の文字列リテラルも含む）
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ObjKind {
    Instance,
    List,
    Dict,
    Set,
    Str,
}

/// 種類の名前（出力の順）。
const KIND_NAMES: [&str; 5] = ["inst", "list", "dict", "set", "str"];

#[allow(clippy::declare_interior_mutable_const)]
const ZERO: AtomicU64 = AtomicU64::new(0);
/// 種類ごとの作った数。非同期タスクのワーカースレッドも作るので、プロセスに 1 つ。
static MADE: [AtomicU64; 5] = [ZERO; 5];
/// 種類ごとの放した数。
static FREED: [AtomicU64; 5] = [ZERO; 5];

/// 数えるか（feature のビルドだけ真・定数）。
pub(crate) const COUNTING: bool = cfg!(feature = "obj_census");

/// 放したブロックにフラグを書き、参照カウントの増減で確かめるか（debug ビルドと feature のビルドで真・定数）。
pub(crate) const POISON_ON: bool = cfg!(debug_assertions) || cfg!(feature = "obj_census");

/// 放したブロックの確保を返さずに残すか（feature のビルドだけ真）。返さなければ、放したブロックのフラグをアロケータが上書きしない。
/// ⚠ 走らせる間に作ったブロックの分だけメモリが増える（`gate/` のテストは小さいので構わない）。
pub(crate) const QUARANTINE: bool = cfg!(feature = "obj_census");

/// `kind` のオブジェクトを 1 つ作った。
///
/// 例: `crate::obj_census::made(crate::obj_census::ObjKind::List);`
#[inline(always)]
pub(crate) fn made(kind: ObjKind) {
    if COUNTING {
        MADE[kind as usize].fetch_add(1, Ordering::Relaxed);
    }
}

/// `kind` のオブジェクトを 1 つ放した。
#[inline(always)]
pub(crate) fn freed(kind: ObjKind) {
    if COUNTING {
        FREED[kind as usize].fetch_add(1, Ordering::Relaxed);
    }
}

/// 参照カウントの増減が、放したブロック（参照カウント 0）に触れた。止める（続けると、使い直した領域を壊す）。
///
/// - `what`: どの種類のブロックか（`"instance"` / `"collection"` / `"str"`）
#[cold]
#[inline(never)]
pub(crate) fn freed_touched(what: &str) -> ! {
    eprintln!("internal error: a reference count of a freed {what} block was changed (object_memory_plan.md 3-8)");
    std::process::abort();
}

/// `AR_OBJ_CENSUS` が空でない値で設定されているか（feature の無いビルドでは常に偽）。
// ⚠ 拡張の wasm（`crates/arrow-frontend`）は呼ばない（exe だけが使う）
#[allow(dead_code)]
pub(crate) fn enabled() -> bool {
    COUNTING && std::env::var("AR_OBJ_CENSUS").is_ok_and(|v| !v.is_empty())
}

/// `.arc` の機械語を使わずに VM だけで走らせるか（`AR_OBJ_CENSUS_VM_ONLY` が空でない・feature の無いビルドでは常に偽）。
/// `scripts/obj_census.ps1` が、同じテストを VM だけとコンパイル済みで走らせて比べるのに使う（`partial_compiler::load_tlc`）。
// ⚠ 拡張の wasm（`crates/arrow-frontend`）は呼ばない（exe だけが使う）
#[allow(dead_code)]
pub(crate) fn vm_only() -> bool {
    COUNTING && std::env::var("AR_OBJ_CENSUS_VM_ONLY").is_ok_and(|v| !v.is_empty())
}

/// 作った数と放した数を 1 行で標準エラーへ出す（`OBJ-CENSUS inst=3/3 list=..`）。
// ⚠ 拡張の wasm は呼ばない（exe だけが使う）
#[allow(dead_code)]
pub(crate) fn dump() {
    // コンパイル済みの入れ子の関数の構文木の写しは、DLL と同じくプロセスの終わりまで持つ（文字列のリテラルを含む）。数える前に捨てる
    #[cfg(feature = "native")]
    crate::interpreter::forget_definitions();
    let mut line = String::from("OBJ-CENSUS");
    for (i, name) in KIND_NAMES.iter().enumerate() {
        let made = MADE[i].load(Ordering::Relaxed);
        let freed = FREED[i].load(Ordering::Relaxed);
        line.push_str(&format!(" {name}={made}/{freed}"));
    }
    eprintln!("{line}");
}
