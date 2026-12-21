// llvm_codegen/class_descs.rs — モジュールのクラスと trait の型記述子を DLL の定数として出す（object_memory_plan.md D-19・3-19 の ⅲ・3-20 の ⅳ）。
//
// `.arc` の DLL は、モジュールのクラスのうち並びを静的に決められるもの（raw レイアウトのクラス・スロットのレイアウトのクラス・`GenCtx::raw_classes` /
// `GenCtx::slot_classes`）ごとに、実行時の `ClassDesc`（`interpreter::value::class_ptr`）と同じレイアウトの定数を出し、そのポインタの配列を
// `ar_class_descs`（`{ i64 数, [数 x ptr] }`）として外へ出す。読み込み（`try_load_native_module` → `dll_class_descs`）がこれを読み、
// モジュールの本体の `class` の定義が、レイアウトの同じ型記述子をそのクラスの型記述子に使う（`value::module_desc_for`）。⇒ 生成コードは型記述子のポインタで
// クラスを指せる（型記述子だけでインスタンスを作る 3-19 の ⅳ の前提）。
// モジュールの trait と protocol（テンプレートでないもの）の型記述子も出し、`trait` / `protocol` の定義が使う（`value::module_trait_desc_for`・
// 3-20 の ⅳ）。クラスの型記述子の先祖の配列（D-22）は、モジュールの trait をその型記述子のポインタで、組み込み（`Error`・組み込みの例外・`object`・
// 組み込みの protocol）を組み込みの型記述子の表の番号で指す（D-23・`value::ancestor_entry` と同じ形）。
// 組み込みの `Error` を実装する例外のクラス（基は `Error` とフィールドの無いこのモジュールの trait だけ）にも型記述子を出す（3-20 の ⅵ・
// `value::static_exception_desc`）。例外のクラスのフィールドはポインタで読み書きする（`GenCtx::slot_classes` に入る・3-25 の ⅱ）が、型記述子だけでは
// 作らない（`DllDesc::Class` の `constructible` が偽・`GenCtx::class_desc_global` は返さない・`Error` のフィールドは送出のときに書く）。
//
// ⚠ 中身は `value::static_class_desc` と、実行時の `Interpreter::class_ancestors` と同じ規則で作る。実行時のクラスと 1 つでも違えば、その
//   定義は DLL の型記述子を使わない（照らすのは `ClassDesc::agrees_with`）。
// ⚠ 基に、DLL が型記述子で指せない名前（別のモジュールから import した trait・モジュールのクラス・組み込みでない名前）があるクラスは型記述子を
//   出さない（実行時が自分で作る）。
// ⚠ 並び: `ClassDesc` は `{ ptr 名前, i64 名前の長さ, i64 flags, i64 inst_flags, i64 words, i64 slots, i64 ext, ptr スロットのレイアウト,
//   ptr 先祖の配列, i64 先祖の数, i64 組み込みの番号 }`（88 バイト・64 バイト境界）、`SlotDesc` は `{ i32 word, i8 kind, i8 elem }`
//   （8 バイト）、先祖は `i64` の配列。Rust 側を変えたらここも合わせ、`arc_format::OBJECT_LAYOUT` を上げる。

use std::collections::{HashMap, HashSet};

use crate::ast::Stmt;
use crate::interpreter::value::{FieldTypeName, StaticClassDesc};

use super::GenCtx;

/// DLL に出す型記述子 1 つ。
pub(super) enum DllDesc {
    /// クラス（並びと先祖の配列）。`constructible` は生成コードが型記述子だけで作ってよいクラスか（例外のクラスは照らすためだけ・3-20 の ⅵ）
    Class { desc: StaticClassDesc, ancestors: Vec<Ancestor>, constructible: bool },
    /// trait（`protocol` なら protocol）
    Trait { protocol: bool },
}

/// 先祖の配列の 1 つ（`value::ancestor_entry` の形になる）。
#[derive(Clone, PartialEq)]
pub(super) enum Ancestor {
    /// このモジュールの trait / protocol（DLL に型記述子を出したもの・その名前）
    Local(String),
    /// 組み込みの型記述子の表の番号（`value::builtin_desc_names`）
    Builtin(usize),
}

/// モジュール `stmts` の、DLL に型記述子を出すクラスと trait（宣言の順・`@_cdN` の N は並びの位置）。
///
/// クラスは並びを静的に決められるもの（`raw` / `slot`・組み込みの `Error` を実装する例外のクラス〔3-20 の ⅵ〕）で、テンプレートでも装飾子つきでもなく（装飾子は束縛する値を取り替えうる: 生成
/// コードが型記述子のポインタで指すクラスが、名前に束縛した値と違ってはいけない）、先祖を全部指せるもの。trait / protocol はテンプレートでないもの。
pub(super) fn module_class_descs(
    stmts: &[Stmt],
    raw: &HashMap<String, crate::interpreter::value::StaticRawClass>,
    slot: &HashMap<String, crate::interpreter::value::StaticSlotClass>,
    bound: &HashSet<String>,
) -> Vec<(String, DllDesc)> {
    let mut out = Vec::new();
    let mut local_traits: HashSet<&str> = HashSet::new();
    for s in stmts {
        match s {
            Stmt::TraitDef { name, template_params, .. } if template_params.is_empty() => {
                local_traits.insert(name);
                out.push((name.clone(), DllDesc::Trait { protocol: false }));
            }
            Stmt::ProtocolDef { name, template_params, .. } if template_params.is_empty() => {
                local_traits.insert(name);
                out.push((name.clone(), DllDesc::Trait { protocol: true }));
            }
            _ => {}
        }
    }
    // `bound`: モジュールが束縛する名前（組み込みの名前を定義し直したもの・import した名前は組み込みの番号で指さない）
    // 例外のクラスのスロットの種類は `static_slot_classes`（`super`）と同じく、前に定義したこのモジュールのクラスの名前をポインタのスロットとみなす
    let field_less = super::field_less_traits(stmts);
    let mut defined: HashSet<&str> = HashSet::new();
    for s in stmts {
        let Stmt::ClassDef { name, body, template_params, decorators, bases, .. } = s else { continue };
        if !template_params.is_empty() {
            continue;
        }
        let earlier = defined.clone();
        defined.insert(name);
        if !decorators.is_empty() {
            continue;
        }
        // 例外のクラスを先に見る: スロットのレイアウトのクラス（`slot`）にも入る（3-25 の ⅱ）が、型記述子だけでは作らない
        let name_of = |n: &str| {
            if earlier.contains(n) { FieldTypeName::ArrowClass } else { FieldTypeName::Other }
        };
        let field_less_base = |b: &str| field_less.contains(b);
        let (d, constructible) = match crate::interpreter::value::static_exception_desc(bases, body, field_less_base, name_of) {
            Some(d) => (d, false),
            None => match crate::interpreter::value::static_class_desc(raw.get(name), slot.get(name), body) {
                Some(d) if !bases.iter().any(|b| b == "Error") => (d, true),
                _ => continue,
            },
        };
        let Some(ancestors) = class_ancestors(bases, &local_traits, bound) else { continue };
        out.push((name.clone(), DllDesc::Class { desc: d, ancestors, constructible }));
    }
    out
}

/// 基の名前 `bases` から先祖の順序（実行時の `Interpreter::class_ancestors` と同じ規則・同じ順）。DLL が指せない基があれば `None`。
fn class_ancestors(bases: &[String], local_traits: &HashSet<&str>, bound: &HashSet<String>) -> Option<Vec<Ancestor>> {
    let builtin = |n: &str| crate::interpreter::value::builtin_desc_index(n).map(Ancestor::Builtin);
    let mut out = Vec::new();
    // ⚠ テンプレートの具体化の名前（`Holder[int]`）は載せない（実行時と同じ）
    for b in bases.iter().filter(|b| !b.contains('[')) {
        let a = if local_traits.contains(b.as_str()) {
            Ancestor::Local(b.clone())
        } else if bound.contains(b) {
            return None;
        } else {
            builtin(b)?
        };
        out.push(a);
    }
    if bases.iter().any(|b| b == "Error" || b == "Exception") {
        out.extend(["Exception", "BaseException"].into_iter().filter_map(builtin));
    }
    out.extend(builtin("object"));
    let mut uniq: Vec<Ancestor> = Vec::new();
    for a in out {
        if !uniq.contains(&a) {
            uniq.push(a);
        }
    }
    Some(uniq)
}

impl GenCtx<'_> {
    /// `except E` の `E`（修飾のない名前）を、コンパイル時に先祖の配列の 1 つ（`value::ancestor_entry` の形・IR の `i64` の値）に決める
    /// （object_memory_plan.md 3-20 の ⅴ・D-23）: DLL に型記述子を出したモジュールのクラス・trait・protocol なら `ptrtoint (ptr @_cdN to i64)`、
    /// モジュールが束縛しない組み込みの名前（組み込みの例外・`object`・組み込みの protocol）なら `(番号 << 1) | 1`。
    /// 決められないもの（修飾名・import した名前・型記述子を出さないクラス〔例外のクラスなど〕・モジュールの大域の値）は `None`
    /// （名前で照らす `exc_match` の経路）。
    /// ⚠ 実行時の `Interpreter::except_target`（名前をモジュールの大域で引く）と同じものを指すこと。DLL の型記述子を定義が使わなかった
    ///   ときは、照らすコールバック（`handled_is`）が「決めない」を返す。
    pub(super) fn except_entry(&self, name: &str) -> Option<String> {
        if let Some(i) = self.class_descs.iter().position(|(n, _)| n == name) {
            return Some(format!("ptrtoint (ptr @_cd{i} to i64)"));
        }
        if name.contains('.') || self.toplevel_names.contains(name) {
            return None;
        }
        let i = crate::interpreter::value::builtin_desc_index(name)?;
        Some((((i as u64) << 1) | crate::interpreter::value::ANCESTOR_BUILTIN).to_string())
    }

    /// クラス `class` の型記述子を DLL に出し、生成コードが型記述子だけで作ってよいなら、その大域の名前（`_cdN`）と型記述子（例外のクラスは
    /// 照らすためだけの型記述子なので返さない・3-20 の ⅵ）。
    pub(super) fn class_desc_global(&self, class: &str) -> Option<(String, &StaticClassDesc)> {
        self.class_descs.iter().enumerate().find_map(|(i, (n, d))| match d {
            DllDesc::Class { desc, constructible: true, .. } if n == class => Some((format!("_cd{i}"), desc)),
            _ => None,
        })
    }
}

/// [`GenCtx::class_descs`] の型記述子と `ar_class_descs` の IR（大域の定義だけ）。出す型記述子が無ければ空。`windows` なら
/// `ar_class_descs` に `dllexport` を付ける。文字列は `ctx` の定数（`str_const`）を使う。
pub(super) fn class_descs_ir(ctx: &mut GenCtx, windows: bool) -> String {
    use crate::interpreter::value::{ANCESTOR_BUILTIN, DESC_PROTOCOL, DESC_TRAIT};
    let mut out = String::new();
    let descs = ctx.class_descs.clone();
    let index_of = |name: &str| descs.iter().position(|(n, d)| n == name && matches!(d, DllDesc::Trait { .. }));
    for (i, (name, d)) in descs.iter().enumerate() {
        let cname = ctx.str_const(name.as_bytes());
        let (flags, inst_flags, words, nslots, ext, slots, ancestors, n_anc) = match d {
            DllDesc::Trait { protocol } => {
                let flags = if *protocol { DESC_PROTOCOL } else { DESC_TRAIT };
                (flags, 0, 0, 0, 0, "ptr null".to_string(), "ptr null".to_string(), 0)
            }
            DllDesc::Class { desc: d, ancestors, .. } => {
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
                let items: Vec<String> = ancestors
                    .iter()
                    .map(|a| match a {
                        Ancestor::Builtin(b) => format!("i64 {}", ((*b as u64) << 1) | ANCESTOR_BUILTIN),
                        Ancestor::Local(t) => {
                            let k = index_of(t).expect("a local trait ancestor has a descriptor in the DLL");
                            format!("i64 ptrtoint (ptr @_cd{k} to i64)")
                        }
                    })
                    .collect();
                let anc = if items.is_empty() {
                    "ptr null".to_string()
                } else {
                    out.push_str(&format!(
                        "@_cda{i} = private constant [{n} x i64] [{}], align 8\n",
                        items.join(", "),
                        n = items.len()
                    ));
                    format!("ptr @_cda{i}")
                };
                (d.flags, d.shape.inst_flags as u64, d.shape.words as u64, d.shape.slots as u64, d.shape.ext as u64, slots, anc, items.len())
            }
        };
        out.push_str(&format!(
            "@_cd{i} = private constant {{ ptr, i64, i64, i64, i64, i64, i64, ptr, ptr, i64, i64 }} {{ {cname}, i64 {}, i64 {flags}, i64 {inst_flags}, i64 {words}, i64 {nslots}, i64 {ext}, {slots}, {ancestors}, i64 {n_anc}, i64 0 }}, align 64\n",
            name.len(),
        ));
    }
    if descs.is_empty() {
        return out;
    }
    let n = descs.len();
    let entries: Vec<String> = (0..n).map(|i| format!("ptr @_cd{i}")).collect();
    out.push_str(&format!(
        "@ar_class_descs = {}constant {{ i64, [{n} x ptr] }} {{ i64 {n}, [{n} x ptr] [{}] }}, align 8\n",
        if windows { "dllexport " } else { "" },
        entries.join(", ")
    ));
    out
}
