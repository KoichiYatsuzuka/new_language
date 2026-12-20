// cb_count.rs — 診断 `AR_CB_COUNT=1`: コンパイル済みのコードがコールバックを呼んだ回数をスロットごとに数える（object_memory_plan.md 3-15）。
//
// 目標（利用者の方針 2026-12-07）はコンパイル済みのコードをインタープリターなしで動く形にすること。静的な呼び出し箇所の数
// （`scripts/handle_census.ps1`）は外れたときの経路の箇所も数えるので、実行時に本当に呼んだ回数をここで数える:
// - `AR_CB_COUNT` を付けて `--compile` すると、生成 IR のコールバックを引くたびに DLL の表 `_cb_counts`（スロットごとの `u64`）へ 1 を足す
//   （`llvm_codegen::cb_count_instrument`）
// - `AR_CB_COUNT` を付けて走らせると、`.arc` を読み込んだときにその表を覚え（[`register`]）、終わったときに全部の表を足して標準エラーへ
//   `CB-COUNT\t<スロット>\t<名前>\t<頼り方>\t<回数>` を出す（[`dump`]・回数が 0 のスロットは出さない）
// - 関数ごとの回数も出す（object_memory_plan.md 3-14 の ⅰ）: 箇所ごとの表 `_cb_sites` と、箇所の `関数\tスロット` の表 `_cb_site_map` を読み、
//   `CB-SITE\t<.arc の名前>\t<関数>\t<スロット>\t<名前>\t<頼り方>\t<回数>` を出す（.arc・関数・スロットごとに足す・回数が 0 のものは出さない）
// ⚠ 表を読むのはインタープリターのスレッドが終わった後なので、DLL を読み込み直して参照を残し（`forget`）、解放されないようにする。
// ⚠ エラーで `process::exit` した実行は出さない（`obj_census` と同じ）。

use std::collections::BTreeMap;
use std::sync::Mutex;

/// 覚えた表の (`.arc` のポインタ〔表示用〕, スロットごとの表の先頭のポインタ, 箇所ごとの表〔古い `.arc` には無い〕)。
static TABLES: Mutex<Vec<(String, usize, Option<SiteTable>)>> = Mutex::new(Vec::new());

/// 箇所ごとの回数の表。
/// - `counts`: `_cb_sites`（箇所の数の `u64`）の先頭のポインタ
/// - `sites`: 箇所 k の (関数, スロットの番号)（`_cb_site_map` の k 行目）
struct SiteTable {
    counts: usize,
    sites: Vec<(String, usize)>,
}

/// `_cb_site_map` の文字列（`関数<TAB>スロット<改行>` の行）を (関数, スロット) のレイアウトにする。読めない行も捨てずにスロット `usize::MAX` にする
/// （箇所の番号をずらさない）。例: `"f_impl\t19\n"` → `[("f_impl", 19)]`
fn parse_site_map(text: &str) -> Vec<(String, usize)> {
    text.lines()
        .map(|l| match l.split_once('\t') {
            Some((f, n)) => (f.to_string(), n.parse().unwrap_or(usize::MAX)),
            None => (l.to_string(), usize::MAX),
        })
        .collect()
}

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
    // 終わりまで解放させない参照（読み込み直すと参照カウントが増えるだけ・同じポインタに載る）
    // SAFETY: 既に読み込んだ DLL をもう一度読み込むだけ（初期化は走り終えている）
    let Ok(lib) = (unsafe { libloading::Library::new(lib_path) }) else { return };
    // SAFETY: 表は生成コードが `[N x i64]` の大域として出す。ポインタだけを覚える
    let table = unsafe { lib.get::<*mut u64>(b"_cb_counts\0") }.ok().map(|s| *s as usize);
    // SAFETY: 箇所の表は `[K x i64]` の大域、箇所の対応は 0 で終わる `[L x i8]` の定数（`cb_count_instrument`）
    let sites = unsafe {
        let counts = lib.get::<*mut u64>(b"_cb_sites\0").ok().map(|s| *s as usize);
        let map = lib.get::<*const std::ffi::c_char>(b"_cb_site_map\0").ok().map(|s| *s);
        match (counts, map) {
            (Some(counts), Some(map)) => {
                let text = std::ffi::CStr::from_ptr(map).to_string_lossy();
                Some(SiteTable { counts, sites: parse_site_map(&text) })
            }
            _ => None,
        }
    };
    if let Some(t) = table {
        TABLES.lock().unwrap_or_else(|e| e.into_inner()).push((lib_path.display().to_string(), t, sites));
        std::mem::forget(lib);
    }
}

/// 全部の表をスロットごとに足して標準エラーへ出し、関数ごとの回数も出す（[`enabled`] のときだけ main が呼ぶ）。
pub(crate) fn dump() {
    // エントリの通し番号（実行時の表のエントリも・object_memory_plan.md 3-18）
    let n = crate::partial_compiler::llvm_codegen::CB_COUNT_LEN;
    let mut sum = vec![0u64; n];
    let tables = TABLES.lock().unwrap_or_else(|e| e.into_inner());
    for (_, t, _) in tables.iter() {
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
    dump_sites(&tables);
}

/// 関数ごとの回数を出す: .arc（ファイルの名前）・関数・スロットごとに足して `CB-SITE` の行にする（[`dump`] の続き）。
fn dump_sites(tables: &[(String, usize, Option<SiteTable>)]) {
    let mut sum: BTreeMap<(String, String, usize), u64> = BTreeMap::new();
    for (path, _, sites) in tables.iter() {
        let Some(st) = sites else { continue };
        let module = std::path::Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        for (k, (func, field)) in st.sites.iter().enumerate() {
            // SAFETY: 表は DLL の大域（箇所の数の `u64`）で、DLL は `register` が解放させない
            let c = unsafe { std::ptr::read_volatile((st.counts as *const u64).add(k)) };
            if c > 0 {
                *sum.entry((module.clone(), func.clone(), *field)).or_default() += c;
            }
        }
    }
    for ((module, func, field), c) in sum {
        let (name, kind) = crate::partial_compiler::llvm_codegen::cb_name_kind(field).unwrap_or(("?", "UNCLASSIFIED"));
        eprintln!("CB-SITE\t{module}\t{func}\t{field}\t{name}\t{kind}\t{c}");
    }
}

#[cfg(test)]
mod tests {
    /// 箇所の対応の表は 1 行が 1 箇所（読めない行も箇所の番号をずらさない）。
    #[test]
    fn site_map_keeps_one_entry_per_line() {
        let m = super::parse_site_map("f_impl\t19\ng$len_pre\t20\nbad\n");
        assert_eq!(m, vec![("f_impl".to_string(), 19), ("g$len_pre".to_string(), 20), ("bad".to_string(), usize::MAX)]);
    }
}
