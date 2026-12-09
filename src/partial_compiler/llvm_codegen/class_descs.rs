// llvm_codegen/class_descs.rs — モジュールのクラスの記述を DLL の定数として出す（object_memory_plan.md D-19・3-19 の ⅲ）。
//
// `.arc` の DLL は、モジュールのクラスのうち並びを静的に決められるもの（raw レイアウトのクラス・欄の並びのクラス・`GenCtx::raw_classes` /
// `GenCtx::slot_classes`）ごとに、実行時の `ClassDesc`（`interpreter::value::class_ptr`）と同じ並びの定数を出し、その番地の並びを
// `ar_class_descs`（`{ i64 数, [数 x ptr] }`）として外へ出す。読み込み（`try_load_native_module` → `dll_class_descs`）がこれを読み、
// モジュールの本体の `class` の定義が、並びの同じ記述をそのクラスの記述に使う（`value::module_desc_for`）。⇒ 生成コードは記述の番地で
// クラスを指せる（記述だけでインスタンスを作る 3-19 の ⅳ の前提）。
//
// ⚠ 中身は `value::static_class_desc` の 1 つの定義から作る。実行時のクラスと 1 つでも違えば、その定義は DLL の記述を使わない（照らすのは
//   `ClassDesc::agrees_with`）。
// ⚠ 並び: `ClassDesc` は `{ ptr 名前, i64 名前の長さ, i64 flags, i64 inst_flags, i64 words, i64 slots, i64 ext, ptr 欄の並び }`
//   （64 バイト・64 バイト境界）、`SlotDesc` は `{ i32 word, i8 kind, i8 elem }`（8 バイト）。Rust 側を変えたらここも合わせる。

use std::collections::HashMap;

use crate::ast::Stmt;
use crate::interpreter::value::StaticClassDesc;

use super::GenCtx;

/// モジュール `stmts` のクラスのうち、DLL に記述を出すもの（宣言の順・`@_cdN` の N は並びの位置）。並びを静的に決められるクラス
/// （`raw` / `slot`）で、テンプレートでも装飾子つきでもないもの（装飾子は束縛する値を取り替えうる: 生成コードが記述の番地で指す
/// クラスが、名前に束縛した値と違ってはいけない）。
pub(super) fn module_class_descs(
    stmts: &[Stmt],
    raw: &HashMap<String, crate::interpreter::value::StaticRawClass>,
    slot: &HashMap<String, crate::interpreter::value::StaticSlotClass>,
) -> Vec<(String, StaticClassDesc)> {
    let mut out = Vec::new();
    for s in stmts {
        let Stmt::ClassDef { name, body, template_params, decorators, .. } = s else { continue };
        if !template_params.is_empty() || !decorators.is_empty() {
            continue;
        }
        if let Some(d) = crate::interpreter::value::static_class_desc(raw.get(name), slot.get(name), body) {
            out.push((name.clone(), d));
        }
    }
    out
}

impl GenCtx<'_> {
    /// クラス `class` の記述を DLL に出すなら、その大域の名前（`_cdN`）と記述。
    pub(super) fn class_desc_global(&self, class: &str) -> Option<(String, &StaticClassDesc)> {
        let i = self.class_descs.iter().position(|(n, _)| n == class)?;
        Some((format!("_cd{i}"), &self.class_descs[i].1))
    }
}

/// [`GenCtx::class_descs`] の記述と `ar_class_descs` の IR（大域の定義だけ）。出すクラスが無ければ空。`windows` なら
/// `ar_class_descs` に `dllexport` を付ける。文字列は `ctx` の定数（`str_const`）を使う。
pub(super) fn class_descs_ir(ctx: &mut GenCtx, windows: bool) -> String {
    let mut out = String::new();
    let mut entries: Vec<String> = Vec::new();
    let descs = ctx.class_descs.clone();
    for (name, d) in descs.iter() {
        let i = entries.len();
        let slots = if d.slots.is_empty() {
            "ptr null".to_string()
        } else {
            let items: Vec<String> = d
                .slots
                .iter()
                .map(|sd| format!("{{ i32, i8, i8 }} {{ i32 {}, i8 {}, i8 {} }}", sd.word, sd.kind as u8, sd.elem as u8))
                .collect();
            out.push_str(&format!(
                "@_cds{i} = private constant [{n} x {{ i32, i8, i8 }}] [{}], align 4\n",
                items.join(", "),
                n = d.slots.len()
            ));
            format!("ptr @_cds{i}")
        };
        let cname = ctx.str_const(name.as_bytes());
        out.push_str(&format!(
            "@_cd{i} = private constant {{ ptr, i64, i64, i64, i64, i64, i64, ptr }} {{ {cname}, i64 {}, i64 {}, i64 {}, i64 {}, i64 {}, i64 {}, {slots} }}, align 64\n",
            name.len(),
            d.flags,
            d.shape.inst_flags,
            d.shape.words,
            d.shape.slots,
            d.shape.ext,
        ));
        entries.push(format!("ptr @_cd{i}"));
    }
    if entries.is_empty() {
        return out;
    }
    let n = entries.len();
    out.push_str(&format!(
        "@ar_class_descs = {}constant {{ i64, [{n} x ptr] }} {{ i64 {n}, [{n} x ptr] [{}] }}, align 8\n",
        if windows { "dllexport " } else { "" },
        entries.join(", ")
    ));
    out
}
