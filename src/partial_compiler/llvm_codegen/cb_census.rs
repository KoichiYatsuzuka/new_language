// llvm_codegen/cb_census.rs — 生成コードがインタープリターのどこに頼っているかの診断（object_memory_plan.md 3-15）。
//
// 目標（利用者の方針 2026-12-07）: コンパイル済みのコードをインタープリターなしで動く形にする（ゆくゆくは CPython から使えるコンパイル済みの
// ライブラリをビルドの対象にする）。その残り具合を、生成 IR のコールバックの呼び出し箇所を種類ごとに数えて測る。
//
// - [`CB_TABLE`]: 生成コードが使うコールバック全部の (スロットの番号, 名前, 頼り方)。スロットを足したらここにも足す（数えるときに表に無いエントリは
//   `UNCLASSIFIED` と出し、`scripts/handle_census.ps1` が落ちる）
// - [`cb_census_tsv`]: 生成 IR の関数ごとに、呼んだコールバックの箇所の数を TSV にする。`AR_DUMP_LL` で IR を保存するとき、隣に
//   `<保存先>.cb.tsv` として書く（`module_compiler.rs`）
//
// 頼り方（[`CbUse`]）:
// - `Handle`: アリーナのハンドルを受け取るか返す（値をインタープリターの表で受け渡す）
// - `Arena`: アリーナの保存点・巻き戻し（ハンドルを使うから要る）
// - `Bridge`: ポインタとハンドルの変換（ポインタで持つ値をハンドルの経路へ渡す所）
// - `Interp`: ハンドルは使わないが、インタープリターの状態（大域・クラスの名前の表・タスク）を引く
// - `Runtime`: ポインタ・数・エラーのフラグだけを使う（インタープリターなしの実行時の部品として残る見込みのもの）

use std::collections::BTreeMap;
use super::*;

/// コールバックの頼り方（このファイルの先頭）。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum CbUse {
    Handle,
    Arena,
    Bridge,
    Interp,
    Runtime,
}

impl CbUse {
    pub(super) fn name(self) -> &'static str {
        match self {
            CbUse::Handle => "Handle",
            CbUse::Arena => "Arena",
            CbUse::Bridge => "Bridge",
            CbUse::Interp => "Interp",
            CbUse::Runtime => "Runtime",
        }
    }
}

use CbUse::{Arena, Bridge, Handle, Interp, Runtime};

/// 生成コードが使うコールバック全部の (スロットの番号, 名前, 頼り方)。
pub(super) const CB_TABLE: &[(usize, &str, CbUse)] = &[
    (CB_MAKE_INT, "MAKE_INT", Handle),
    (CB_MAKE_FLOAT, "MAKE_FLOAT", Handle),
    (CB_MAKE_STR, "MAKE_STR", Handle),
    (CB_MAKE_LIST, "MAKE_LIST", Handle),
    (CB_MAKE_TUPLE, "MAKE_TUPLE", Handle),
    (CB_MAKE_DICT, "MAKE_DICT", Handle),
    (CB_IS_TRUTHY, "IS_TRUTHY", Handle),
    (CB_BINOP, "BINOP", Handle),
    (CB_UNOP, "UNOP", Handle),
    (CB_CALL_FN, "CALL_FN", Handle),
    (CB_CALL_FN_LET, "CALL_FN_LET", Handle),
    (CB_CALL_FN_CHECKED, "CALL_FN_CHECKED", Handle),
    (CB_SUBSCRIPT, "SUBSCRIPT", Handle),
    (CB_ARENA_SAVE, "ARENA_SAVE", Arena),
    (CB_ARENA_COMPACT, "ARENA_COMPACT", Arena),
    (CB_COMPACT_MANY, "COMPACT_MANY", Arena),
    (CB_DROP_SLOT, "DROP_SLOT", Arena),
    (CB_TO_INT, "TO_INT", Handle),
    (CB_TO_FLOAT, "TO_FLOAT", Handle),
    (CB_LIST_APPEND, "LIST_APPEND", Handle),
    (CB_MAKE_CELL, "MAKE_CELL", Handle),
    (CB_GET_CELL, "GET_CELL", Handle),
    (CB_SET_CELL, "SET_CELL", Handle),
    (CB_FLAT_DATA_PTR, "FLAT_DATA_PTR", Handle),
    (CB_FLAT_LEN, "FLAT_LEN", Handle),
    (CB_CALL_BUILTIN, "CALL_BUILTIN", Handle),
    (CB_GET_TRAIT_ATTR, "GET_TRAIT_ATTR", Handle),
    (CB_ASSIGN_TRAIT_ATTR, "ASSIGN_TRAIT_ATTR", Handle),
    (CB_BIND_VALUE, "BIND_VALUE", Handle),
    (CB_LET_FROM_NAME, "LET_FROM_NAME", Handle),
    (CB_GET_ATTR_IC, "GET_ATTR_IC", Handle),
    (CB_GET_FLOAT_FIELD_IC, "GET_FLOAT_FIELD_IC", Handle),
    (CB_GET_INT_FIELD_IC, "GET_INT_FIELD_IC", Handle),
    (CB_ASSIGN_ATTR_IC, "ASSIGN_ATTR_IC", Handle),
    (CB_METHOD_GUARD, "METHOD_GUARD", Handle),
    (CB_ASSIGN_INT_FIELD_IC, "ASSIGN_INT_FIELD_IC", Handle),
    (CB_ASSIGN_FLOAT_FIELD_IC, "ASSIGN_FLOAT_FIELD_IC", Handle),
    (CB_CONSTRUCT, "CONSTRUCT", Handle),
    (CB_LEN, "LEN", Handle),
    (CB_STR_OF_INT, "STR_OF_INT", Handle),
    (CB_CONSTRUCT_IC, "CONSTRUCT_IC", Handle),
    (CB_ITER_DROP, "ITER_DROP", Handle),
    (CB_MAKE_STR_IC, "MAKE_STR_IC", Handle),
    (CB_CALL_METHOD_IC, "CALL_METHOD_IC", Handle),
    (CB_ASSIGN_PATH_IC, "ASSIGN_PATH_IC", Handle),
    (CB_SET_FRESH, "SET_FRESH", Handle),
    (CB_COPY_FRESH, "COPY_FRESH", Handle),
    (CB_BORROW_OR_COPY, "BORROW_OR_COPY", Handle),
    (CB_INST_BLOCK, "INST_BLOCK", Handle),
    (CB_ATTR_BLOCK, "ATTR_BLOCK", Handle),
    (CB_EXPECT_RET, "EXPECT_RET", Handle),
    (CB_LIVE_TASKS, "LIVE_TASKS", Runtime),
    (CB_COPY_HOOKS, "COPY_HOOKS", Runtime),
    (CB_NEW_INSTANCE, "NEW_INSTANCE", Handle),
    (CB_ITER_NEXT_AT, "ITER_NEXT_AT", Handle),
    (CB_NUM_FIELD_PTR, "NUM_FIELD_PTR", Handle),
    (CB_ATTR_BLOCKS, "ATTR_BLOCKS", Handle),
    (CB_ITER_BEGIN, "ITER_BEGIN", Handle),
    (CB_EXC_PENDING, "EXC_PENDING", Runtime),
    (CB_ZERO_DIV, "ZERO_DIV", Runtime),
    (CB_EXPECT_NUM, "EXPECT_NUM", Handle),
    (CB_SUBSCRIPT_NUM, "SUBSCRIPT_NUM", Handle),
    (CB_ITER_BEGIN_NUM, "ITER_BEGIN_NUM", Handle),
    (CB_COND_BINOP, "COND_BINOP", Handle),
    (CB_IS_TYPE_IC, "IS_TYPE_IC", Handle),
    (CB_CALL_FAST_BUILTIN, "CALL_FAST_BUILTIN", Handle),
    (CB_NUM_OF, "NUM_OF", Handle),
    (CB_STR_OF_FLOAT, "STR_OF_FLOAT", Handle),
    (CB_GET_GLOBAL_IC, "GET_GLOBAL_IC", Handle),
    (CB_GET_GLOBAL_NUM, "GET_GLOBAL_NUM", Interp),
    (CB_GLOBALS_BLOCK, "GLOBALS_BLOCK", Interp),
    (CB_STORE_GLOBAL, "STORE_GLOBAL", Handle),
    (CB_FREEZE_GLOBAL, "FREEZE_GLOBAL", Interp),
    (CB_CELL_NEW, "CELL_NEW", Handle),
    (CB_CELL_HANDLE, "CELL_HANDLE", Bridge),
    (CB_STORE_CELL, "STORE_CELL", Handle),
    (CB_STATIC_CELL, "STATIC_CELL", Interp),
    (CB_STATIC_CREATE, "STATIC_CREATE", Interp),
    (CB_MAKE_FN, "MAKE_FN", Interp),
    (CB_LINK_FNS, "LINK_FNS", Handle),
    (CB_VALUE_FORM, "VALUE_FORM", Interp),
    (CB_CALL_FORM, "CALL_FORM", Interp),
    (CB_ASYNC_SUBMIT, "ASYNC_SUBMIT", Interp),
    (CB_EXTERN_TYPED, "EXTERN_TYPED", Interp),
    (CB_CALL_EXTERN, "CALL_EXTERN", Handle),
    (CB_MODULE_STMT, "MODULE_STMT", Interp),
    (CB_CALL_METHOD_FAST, "CALL_METHOD_FAST", Handle),
    (CB_LIST_PUSH, "LIST_PUSH", Handle),
    (CB_LIST_PUSH_NUM, "LIST_PUSH_NUM", Handle),
    (CB_STR_CONCAT, "STR_CONCAT", Handle),
    (CB_FN_TYPED_PTR, "FN_TYPED_PTR", Handle),
    (CB_TYPED_ERROR, "TYPED_ERROR", Runtime),
    (CB_SUBSCRIPT_LIT_NUM, "SUBSCRIPT_LIT_NUM", Handle),
    (CB_SUBSCRIPT_KEY, "SUBSCRIPT_KEY", Handle),
    (CB_CONTAINS_KEY, "CONTAINS_KEY", Handle),
    (CB_ENUM_MEMBER_IC, "ENUM_MEMBER_IC", Handle),
    (CB_EQ_ENUM_MEMBER, "EQ_ENUM_MEMBER", Handle),
    (CB_NUM_FIELD_READ_PTR, "NUM_FIELD_READ_PTR", Handle),
    (CB_CONSTRUCT_ARGS, "CONSTRUCT_ARGS", Handle),
    (CB_ASSIGN_ATTR_FRESH, "ASSIGN_ATTR_FRESH", Handle),
    (CB_SET_ITEM, "SET_ITEM", Handle),
    (CB_ELEM_NUM_PTR, "ELEM_NUM_PTR", Handle),
    (CB_UNPACK, "UNPACK", Handle),
    (CB_ITER_BEGIN_ITEMS, "ITER_BEGIN_ITEMS", Handle),
    (CB_SUBSCRIPT_SLICE, "SUBSCRIPT_SLICE", Handle),
    (CB_SET_SLICE, "SET_SLICE", Handle),
    (CB_MAKE_SEQ, "MAKE_SEQ", Handle),
    (CB_RAISE_VALUE, "RAISE_VALUE", Handle),
    // インスタンスの `raise <値>`: 借りたポインタを受け取り、例外を組むのにインタープリターを引かない（3-20 の ⅷ）
    (CB_RAISE_AT, "RAISE_AT", Runtime),
    (CB_CATCH_EXCEPTION, "CATCH_EXCEPTION", Handle),
    (CB_EXC_MATCH, "EXC_MATCH", Handle),
    // `except` の入口・照合・`as e` のポインタ・裸の `raise`（3-20 の ⅸ）: 処理している例外の積みとエラーのスロットだけを使う。インタープリターの
    // 経路のエラー（文字列・CPython の例外）は入口が積んだまま返し、生成コードが CATCH_EXCEPTION へ回る
    (CB_CATCH_PENDING, "CATCH_PENDING", Runtime),
    (CB_HANDLED_IS, "HANDLED_IS", Runtime),
    (CB_HANDLED_ADDR, "HANDLED_ADDR", Runtime),
    (CB_RERAISE, "RERAISE", Runtime),
    // 処理している例外の積みを戻す（3-16 の調べで Runtime から Interp に直し、3-20 の ⅶ で積みをスレッドの状態へ移して Runtime に戻した）
    (CB_END_HANDLING, "END_HANDLING", Runtime),
    (CB_CALL_METHOD_FAST_LIT, "CALL_METHOD_FAST_LIT", Handle),
    (CB_CHECK_PY_ATTR, "CHECK_PY_ATTR", Handle),
    (CB_CHECK_PARAM, "CHECK_PARAM", Handle),
    (CB_INT_OVERFLOW, "INT_OVERFLOW", Runtime),
    (CB_DROP_TAGGED, "DROP_TAGGED", Runtime),
    (CB_STR_LIT_INTO, "STR_LIT_INTO", Runtime),
    (CB_TAGGED_OF, "TAGGED_OF", Runtime),
    (CB_TEXT_ALLOC, "TEXT_ALLOC", Runtime),
    (CB_OBJ_MALLOC, "OBJ_MALLOC", Runtime),
    (CB_OBJ_FREE, "OBJ_FREE", Runtime),
    (CB_COPY_LET_SELF, "COPY_LET_SELF", Runtime),
    (CB_LIST_PUSH_TEXT, "LIST_PUSH_TEXT", Runtime),
    (CB_LIST_LEN, "LIST_LEN", Runtime),
    (CB_SET_ADD_NUM_AT, "SET_ADD_NUM_AT", Runtime),
    (CB_SET_ADD_TEXT_AT, "SET_ADD_TEXT_AT", Runtime),
    (CB_ALLOC_COLL, "ALLOC_COLL", Runtime),
    (CB_DICT_PUT_AT, "DICT_PUT_AT", Runtime),
    (CB_COLL_FIND_AT, "COLL_FIND_AT", Runtime),
    (CB_SET_ADD_AT, "SET_ADD_AT", Runtime),
    (CB_COLL_LEN_AT, "COLL_LEN_AT", Runtime),
    (CB_PUSH_FRAME, "PUSH_FRAME", Runtime),
    (CB_CELL_DROP, "CELL_DROP", Runtime),
    (CB_CBRT, "CBRT", Runtime),
    (CB_ITER_BEGIN_PINNED, "ITER_BEGIN_PINNED", Handle),
    (CB_MAKE_SEQ_OF, "MAKE_SEQ_OF", Handle),
    (CB_CONSTRUCT_ARGS_BUILT, "CONSTRUCT_ARGS_BUILT", Handle),
    (CB_INIT_SLOTS, "INIT_SLOTS", Handle),
    (CB_LIST_PUSH_NUM_AT, "LIST_PUSH_NUM_AT", Handle),
    (CB_LIST_PUSH_AT, "LIST_PUSH_AT", Handle),
    (CB_ITER_BEGIN_NUM_AT, "ITER_BEGIN_NUM_AT", Handle),
    (CB_STR_CONCAT_AT, "STR_CONCAT_AT", Handle),
    (CB_ITER_BEGIN_PINNED_AT, "ITER_BEGIN_PINNED_AT", Handle),
    (CB_ITER_BEGIN_AT, "ITER_BEGIN_AT", Handle),
    (CB_OBJ_RC_SLOW, "OBJ_RC_SLOW", Runtime),
    (CB_OBJ_TO_HANDLE, "OBJ_TO_HANDLE", Bridge),
    (CB_HANDLE_OBJ, "HANDLE_OBJ", Bridge),
    // クラスを名前でインタープリターの大域から引く（`site_class`）
    (CB_ALLOC_INSTANCE, "ALLOC_INSTANCE", Interp),
    (CB_ALLOC_INSTANCE_DESC, "ALLOC_INSTANCE_DESC", Runtime),
    // 残りの引数はハンドルの配列
    (CB_INIT_SLOTS_AT, "INIT_SLOTS_AT", Handle),
    (CB_OBJ_GIVE_HANDLE, "OBJ_GIVE_HANDLE", Bridge),
    // リストはハンドル
    (CB_LIST_PUSH_OWNED, "LIST_PUSH_OWNED", Handle),
    // インタープリターの状態を使わないコピー
    (CB_COPY_FOR_STORE, "COPY_FOR_STORE", Runtime),
    // インタープリターの状態を使わない確保
    (CB_ALLOC_LIST, "ALLOC_LIST", Runtime),
    // `str` の領域へ連結を書く: 部分が定数・数・スロットや領域のポインタだけならインタープリターなしで動く（149）、ハンドルを含めばハンドル（150）
    (CB_STR_CONCAT_INTO, "STR_CONCAT_INTO", Runtime),
    (CB_STR_CONCAT_INTO_H, "STR_CONCAT_INTO_H", Handle),
    // 領域の値をハンドルにする
    (CB_STR_SLOT_HANDLE, "STR_SLOT_HANDLE", Bridge),
    // 文字列の中身（ポインタ・長さ）を数にする
    (CB_INT_OF_TEXT, "INT_OF_TEXT", Runtime),
    // ハンドルから文字列を借りる
    (CB_STR_BORROW, "STR_BORROW", Bridge),
    // 領域の値をアリーナへ移す
    (CB_STR_SLOT_GIVE, "STR_SLOT_GIVE", Bridge),
    (CB_KEY_SEEDS, "KEY_SEEDS", Runtime),
    (CB_MAKE_DICT_OF, "MAKE_DICT_OF", Handle),
    (CB_STR_CHAR_INTO, "STR_CHAR_INTO", Runtime),
    (CB_STR_CHAR_INTO_H, "STR_CHAR_INTO_H", Handle),
    (CB_STR_CHAR_AT, "STR_CHAR_AT", Handle),
    (CB_SET_ADD_NUM, "SET_ADD_NUM", Handle),
    (CB_PUSH_TEXT, "PUSH_TEXT", Handle),
    (CB_REASSIGN_VALUE, "REASSIGN_VALUE", Handle),
    (CB_TAGGED_HANDLE, "TAGGED_HANDLE", Bridge),
    (CB_HANDLE_TAGGED, "HANDLE_TAGGED", Bridge),
    (CB_COPY_NUM_LIST, "COPY_NUM_LIST", Runtime),
    // 初期化（`ar_init_runtime`）で 1 度だけ呼ぶ
    (CB_LIST_DESC, "LIST_DESC", Runtime),
];

/// スロットの番号の (名前, 頼り方の名前)（実行時の回数の報告 `crate::cb_count` が使う）。表に無ければ `None`。
pub(crate) fn cb_name_kind(field: usize) -> Option<(&'static str, &'static str)> {
    cb_entry(field).map(|(n, u)| (n, u.name()))
}

/// 実行時の回数を数える版（3-15 の残り・`AR_CB_COUNT` を付けてコンパイルしたときだけ・`module_compiler.rs`）: 生成 IR のコールバックを
/// 引く行（`getelementptr inbounds %ArCallbacks, .., i32 N`・実行時の表 `%ArRuntime` も）の直後に、DLL の大域の表 `@_cb_counts`
/// （スロットの通し番号ごとの `i64`・公開の印 `export`・長さ [`CB_COUNT_LEN`]）のスロット N へ 1 を足す命令を差し込み、表の定義を足す。表は実行の終わりに `crate::cb_count` が読む。付けないときの IR は変わらない。
/// 引く行ごと（箇所ごと）の回数も `@_cb_sites`（箇所ごとの `i64`）へ足し、箇所 k の `関数\tスロットの番号` を k 行目に書いた表
/// `@_cb_site_map`（0 で終わる文字列）を足す（関数ごとの実行時の回数・object_memory_plan.md 3-14 の ⅰ）。
///
/// 例: `%_r5 = getelementptr inbounds %ArCallbacks, ptr %_r4, i32 0, i32 11` の後に
/// `%_cbk0 = getelementptr inbounds [<表の長さ> x i64], ptr @_cb_counts, i64 0, i64 11` と `atomicrmw add` の 2 行、箇所の 2 行
pub(crate) fn cb_count_instrument(ir: &str, export: &str) -> String {
    let len = CB_COUNT_LEN;
    let mut out = String::with_capacity(ir.len() + ir.len() / 4);
    let mut k = 0usize;
    let mut func = String::from("<module>");
    let mut site_map = String::new();
    for line in ir.lines() {
        out.push_str(line);
        out.push('\n');
        if let Some(name) = line.strip_prefix("define ").and_then(|r| r.split('@').nth(1)).and_then(|s| s.split('(').next()) {
            func = name.to_string();
            continue;
        }
        let Some((_, Some(n))) = cb_field_of_gep(line) else { continue };
        out.push_str(&format!("  %_cbk{k} = getelementptr inbounds [{len} x i64], ptr @_cb_counts, i64 0, i64 {n}\n"));
        out.push_str(&format!("  %_cbv{k} = atomicrmw add ptr %_cbk{k}, i64 1 monotonic\n"));
        out.push_str(&format!("  %_cbs{k} = getelementptr inbounds i64, ptr @_cb_sites, i64 {k}\n"));
        out.push_str(&format!("  %_cbw{k} = atomicrmw add ptr %_cbs{k}, i64 1 monotonic\n"));
        site_map.push_str(&format!("{func}\t{n}\n"));
        k += 1;
    }
    out.push_str(&format!("\n@_cb_counts = {export}global [{len} x i64] zeroinitializer, align 8\n"));
    out.push_str(&format!("@_cb_sites = {export}global [{} x i64] zeroinitializer, align 8\n", k.max(1)));
    // LLVM の文字列の定数: 英数字と `_` のほかは `\XX`（16 進）で逃がす
    let bytes = site_map.as_bytes();
    let escaped: String = bytes
        .iter()
        .map(|&b| if b.is_ascii_alphanumeric() || b == b'_' { (b as char).to_string() } else { format!("\\{b:02X}") })
        .collect();
    out.push_str(&format!("@_cb_site_map = {export}constant [{} x i8] c\"{escaped}\\00\", align 1\n", bytes.len() + 1));
    out
}

/// スロットの番号の (名前, 頼り方)。表に無ければ `None`。
pub(super) fn cb_entry(field: usize) -> Option<(&'static str, CbUse)> {
    CB_TABLE.iter().find(|(n, _, _)| *n == field).map(|&(_, name, u)| (name, u))
}

/// 生成 IR `ir` の関数ごとに、呼んだコールバックの箇所の数を TSV（`関数\tスロットの番号\t名前\t頼り方\t箇所の数`・関数と番号の順）にする。
/// 表に無いエントリは名前 `?` と頼り方 `UNCLASSIFIED`。呼び出し箇所は [`GenCtx::call_cb`] が出す
/// `getelementptr inbounds %ArCallbacks, ptr %x, i32 0, i32 N` の行で数える（包みの関数が直に書く同じ形の行も数える）。
///
/// 例: `define i64 @f_impl(..) {` の中に `arena_save` の行が 1 つなら `f_impl\t19\tARENA_SAVE\tArena\t1`
pub(crate) fn cb_census_tsv(ir: &str) -> String {
    let mut counts: BTreeMap<(String, usize), usize> = BTreeMap::new();
    let mut func = String::from("<module>");
    for line in ir.lines() {
        if let Some(rest) = line.strip_prefix("define ") {
            if let Some(name) = rest.split('@').nth(1).and_then(|s| s.split('(').next()) {
                func = name.to_string();
            }
            continue;
        }
        let Some((_, Some(n))) = cb_field_of_gep(line) else { continue };
        *counts.entry((func.clone(), n)).or_default() += 1;
    }
    let mut out = String::new();
    for ((f, n), c) in counts {
        let (name, u) = match cb_entry(n) {
            Some((name, u)) => (name, u.name()),
            None => ("?", "UNCLASSIFIED"),
        };
        out.push_str(&format!("{f}\t{n}\t{name}\t{u}\t{c}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 表のエントリの番号は重ならず、コールバックの表の長さに収まり、名前も重ならない。
    #[test]
    fn callback_table_is_consistent() {
        let mut seen = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        for &(n, name, _) in CB_TABLE {
            assert!(seen.insert(n), "field {n} listed twice");
            assert!(names.insert(name), "name {name} listed twice");
            assert!(n < CB_COUNT_LEN, "field {n} is outside the tables");
        }
    }

    /// 実行時の表（3-18）のエントリと、頼り方が `Runtime` のエントリは同じ。
    /// 2 つの表のエントリは全部が載っている（生成コードの引かないエントリは無い・4-3 の ⅱ）。
    #[test]
    fn runtime_table_holds_exactly_the_runtime_fields() {
        for &(n, name, u) in CB_TABLE {
            assert_eq!(n >= RT_BASE, u == Runtime, "{name} (field {n}) is {} but in the {} table", u.name(),
                if n >= RT_BASE { "runtime" } else { "interpreter" });
        }
        for field in 0..CB_COUNT_LEN {
            assert!(cb_entry(field).is_some(), "entry {field} is not listed");
        }
    }

    /// 実行時の表のエントリも数える（通し番号 `RT_BASE + k`）。
    #[test]
    fn census_counts_runtime_table_lookups() {
        let ir = "define internal i64 @f_impl(i64 %_h0) {\n\
                  \x20 %_r1 = getelementptr inbounds %ArRuntime, ptr %_r0, i32 0, i32 {EXC}\n\
                  }\n"
            .replace("{EXC}", &(CB_EXC_PENDING - RT_BASE).to_string());
        let t = cb_census_tsv(&ir);
        assert_eq!(t, format!("f_impl\t{CB_EXC_PENDING}\tEXC_PENDING\tRuntime\t1\n"));
        let c = cb_count_instrument(&ir, "dllexport ");
        assert!(c.contains(&format!("ptr @_cb_counts, i64 0, i64 {CB_EXC_PENDING}\n")), "{c}");
    }

    /// 回数を数える版は、コールバックを引く行ごとに加算を 1 つ差し込み、表の定義を足す。
    #[test]
    fn count_instrument_adds_one_increment_per_lookup() {
        let ir = "define internal i64 @f_impl(i64 %_h0) {\n\
                  entry:\n\
                  \x20 %_r1 = getelementptr inbounds %ArCallbacks, ptr %_r0, i32 0, i32 {SAVE}\n\
                  \x20 ret i64 0\n\
                  }\n"
            .replace("{SAVE}", &CB_ARENA_SAVE.to_string());
        let t = cb_count_instrument(&ir, "dllexport ");
        let len = CB_COUNT_LEN;
        assert!(t.contains(&format!("%_cbk0 = getelementptr inbounds [{len} x i64], ptr @_cb_counts, i64 0, i64 {CB_ARENA_SAVE}\n")), "{t}");
        assert!(t.contains("%_cbv0 = atomicrmw add ptr %_cbk0, i64 1 monotonic\n"), "{t}");
        assert_eq!(t.matches("atomicrmw").count(), 2);
        assert!(t.contains("%_cbw0 = atomicrmw add ptr %_cbs0, i64 1 monotonic\n"), "{t}");
        assert!(t.contains(&format!("\n@_cb_counts = dllexport global [{len} x i64] zeroinitializer, align 8\n")), "{t}");
        assert!(t.contains("@_cb_sites = dllexport global [1 x i64] zeroinitializer, align 8\n"), "{t}");
        // 箇所の表: `f_impl\t11\n`（英数字と `_` のほかは 16 進で逃がす）と終わりの 0
        let site = format!("f_impl\t{CB_ARENA_SAVE}\n");
        assert!(
            t.ends_with(&format!("@_cb_site_map = dllexport constant [{} x i8] c\"f_impl\\09{CB_ARENA_SAVE}\\0A\\00\", align 1\n", site.len() + 1)),
            "{t}"
        );
        // 数えるのは引く行だけ（差し込んだ行は %ArCallbacks を含まない）
        assert_eq!(cb_census_tsv(&t), cb_census_tsv(&ir));
    }

    /// 生成 IR の関数ごとに数え、表に無いエントリは `UNCLASSIFIED` と出す。
    #[test]
    fn census_counts_calls_per_function() {
        let ir = "define internal i64 @f_impl(i64 %_h0) {\n\
                  \x20 %_r1 = getelementptr inbounds %ArCallbacks, ptr %_r0, i32 0, i32 {SAVE}\n\
                  \x20 %_r3 = getelementptr inbounds %ArCallbacks, ptr %_r2, i32 0, i32 {SAVE}\n\
                  }\n\
                  define dllexport i64 @g_tl(ptr %args, i32 %_n) {\n\
                  \x20 %_fp = getelementptr inbounds %ArCallbacks, ptr %_cb, i32 0, i32 {GIVE}\n\
                  \x20 %_x = getelementptr inbounds %ArCallbacks, ptr %_cb, i32 0, i32 {UNKNOWN}\n\
                  }\n"
            .replace("{SAVE}", &CB_ARENA_SAVE.to_string())
            .replace("{GIVE}", &CB_OBJ_GIVE_HANDLE.to_string())
            .replace("{UNKNOWN}", "99999");
        let t = cb_census_tsv(&ir);
        assert_eq!(
            t,
            format!(
                "f_impl\t{CB_ARENA_SAVE}\tARENA_SAVE\tArena\t2\n\
                 g_tl\t{CB_OBJ_GIVE_HANDLE}\tOBJ_GIVE_HANDLE\tBridge\t1\n\
                 g_tl\t99999\t?\tUNCLASSIFIED\t1\n"
            )
        );
    }
}

/// 生成コードが戻り値で失敗を確かめるコールバック（[`cb_fail`]）の (表の項目の名前, 失敗の伝え方)。実行時の側の約束
/// （`interpreter/native_api/callbacks/status.rs` の `STATUS_KINDS`）と合うかの試験に使う。
///
/// 例: `("binop", "Handle")`
#[cfg(test)]
pub(crate) fn cb_failure_kinds() -> Vec<(String, String)> {
    CB_TABLE
        .iter()
        // データのエントリ（関数でないもの）は呼ばない
        .filter(|(field, _, _)| RT_DATA_GLOBALS.iter().all(|(data, _)| data != field))
        .map(|(field, name, _)| (name.to_lowercase(), cb_fail(*field)))
        .filter(|(_, kind)| !matches!(kind, CbFail::Never | CbFail::Always))
        .map(|(name, kind)| (name, format!("{kind:?}")))
        .collect()
}
