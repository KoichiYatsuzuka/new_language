// llvm_codegen.rs — LLVM IR text generator for Arrow native compilation.
//
// Replaces codegen.rs. Emits LLVM IR (.ll) instead of Rust source (.rs).
// The .ll file is compiled to a shared library by module_compiler using clang.
//
// The handle-based ABI (all values as i64 tags) and ArCallbacks struct layout
// are preserved exactly from the old codegen, so exec.rs/native_api.rs are
// unchanged.
//
// Eligibility rules are identical to the old codegen.

use std::collections::{HashMap, HashSet};
use crate::ast::{BinOp, CallArg, Expr, MatchPattern, Param, Resolution, Stmt, TupleTarget};
use crate::type_check::AstAnnotations;

// ── Public types ──────────────────────────────────────────────────────────────

/// ネイティブコンパイルされた関数の公開情報。`.arc` ファイルへ埋め込まれる。
#[derive(Debug, Clone)]
pub struct FnExport {
    /// エクスポートされた関数名（LLVM IR および DLL のシンボル名と一致する）。
    pub name:       String,
    /// 関数が受け取るパラメータ数（`self` を含む）。
    pub n_params:   usize,
}

// ── Internal type system ──────────────────────────────────────────────────────

/// コードジェネレータ内部で使用する型区分。
/// LLVM IR の型と handle ABI の間のマッピングに使用する。
#[derive(Clone, Copy, PartialEq, Debug)]
enum Ty {
    /// `i64` ネイティブ整数として扱う。
    Int,
    /// `double` ネイティブ浮動小数点として扱う。
    Float,
    /// `i1` の真偽値（比較などの結果）。ストア時はハンドルの定数（`TL_TRUE` = 1 / `TL_FALSE` = 2）に昇格（[`GenCtx::to_handle`]）。
    /// リテラルの `True` / `False` は始めからハンドルの定数（`Ty::Handle`）。
    Bool,
    /// `i64` ハンドル（アリーナ参照）として扱う。
    Handle,
}

/// コードジェネレータ内部の関数シグネチャ情報。
struct FnSig {
    /// 戻り値の型区分。
    ret: Ty,
    /// パラメータごとの可変フラグリスト。`true` は `mut` パラメータ。
    param_mutabilities: Vec<bool>,
    /// 仮引数ごとの `_impl` / `_fast` の内部 ABI（native_object_access_plan.md 4-1・D-3）: `int` / `float` 注釈は
    /// 生値（`i64` / `double`）、ほか（`self`・クラス・`str` …）はハンドル。ジェネレータは全部ハンドル。
    /// ボックス化はインタープリタとの境界（`_tl`）だけで行う。
    param_tys: Vec<Ty>,
    /// `_fast` 版がパラメータごとに**フィールドをスカラーへ展開するか**と、そのクラス
    /// （`fast_flat_class`。`None` は展開しない＝ハンドルで受ける）。
    /// ⚠ 呼ぶ側（`build_fast_call_args`）はこの表に従って引数を並べる。呼ぶ側が自分の都合
    /// （手元に先読みがあるか）で展開を決めると、呼ばれる側の仮引数の配列と食い違う。
    fast_flat: Vec<Option<String>>,
}

/// フラット配列の末端プリミティブフィールド情報。ネストしたクラスは再帰的に展開される。
#[derive(Clone)]
struct FlatLeaf {
    /// ループ変数からのドット区切りパス。例: `"v"`, `"start.x"`。
    path: String,
    /// 要素先頭からのバイトオフセット。
    byte_offset: usize,
    /// 型（Int または Float のみ）。
    ty: Ty,
}

/// `let fixed_list[ClassName]` パラメータの平坦レイアウト情報。
/// クラスの数値フィールドを連続メモリに展開した flat-array 形式でネイティブコードに渡す。
#[derive(Clone)]
struct FlatListInfo {
    /// 全末端プリミティブフィールドのリスト（深さ優先アルファベット順）。
    leaves: Vec<FlatLeaf>,
    /// 要素あたりのバイト数 = `leaves.len() * 8`。
    stride: usize,
}

/// クラス `class_name` の全 SWD 末端フィールドを収集する（再帰的）。
/// テンプレートを持つクラスや非 SWD フィールドが含まれる場合は空 Vec を返す。
fn collect_flat_leaves(
    all_class_fields: &std::collections::HashMap<String, Vec<(String, String)>>,
    class_name: &str,
    path_prefix: &str,
    byte_base: usize,
) -> Vec<FlatLeaf> {
    // フィールドは宣言順（C ABI 準拠 — .claude/skills/c-abi-interop/SKILL.md P0c）
    let raw_fields = match all_class_fields.get(class_name) {
        Some(f) if !f.is_empty() => f.clone(),
        _ => return vec![],
    };

    let mut leaves = Vec::new();
    let mut byte_offset = byte_base;

    for (fname, ftype) in raw_fields {
        let full_path = if path_prefix.is_empty() {
            fname.clone()
        } else {
            format!("{path_prefix}.{fname}")
        };
        match ftype.as_str() {
            "int" => {
                leaves.push(FlatLeaf { path: full_path, byte_offset, ty: Ty::Int });
                byte_offset += 8;
            }
            "float" => {
                leaves.push(FlatLeaf { path: full_path, byte_offset, ty: Ty::Float });
                byte_offset += 8;
            }
            nested => {
                let sub = collect_flat_leaves(all_class_fields, nested, &full_path, byte_offset);
                if sub.is_empty() { return vec![]; } // not SWD
                byte_offset += sub.len() * 8;
                leaves.extend(sub);
            }
        }
    }
    leaves
}

/// 関数本体に現れる `Resolution::Local` から「名前 → slot」を収穫する（#11 R2-a′）。
///
/// **codegen は slot を採番しない**。Phase R/R1 のリゾルバが AST に書き込んだ割り当てを
/// そのまま読み取るだけなので、VM・ツリーウォークと同一の slot 同一性を共有できる。
/// リゾルバが解決を諦めた関数では収穫結果が空になり、従来の名前引きにフォールバックする。
fn harvest_local_slots(body: &[Stmt]) -> HashMap<String, u16> {
    fn walk_expr(e: &Expr, out: &mut HashMap<String, u16>) {
        match e {
            Expr::Ident { name, res: Resolution::Local(slot), .. } => {
                if let Ok(s) = u16::try_from(*slot) {
                    out.insert(name.clone(), s);
                }
            }
            Expr::BinOp { left, right, .. } => {
                walk_expr(left, out);
                walk_expr(right, out);
            }
            Expr::UnaryOp { operand, .. } => walk_expr(operand, out),
            Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => walk_expr(object, out),
            Expr::Cast { object, .. } => walk_expr(object, out),
            Expr::MustBe { expr, .. } | Expr::IsType { expr, .. } => walk_expr(expr, out),
            Expr::Subscript { object, index, .. } => {
                walk_expr(object, out);
                walk_expr(index, out);
            }
            Expr::Call { func, args, .. } => {
                walk_expr(func, out);
                for a in args {
                    match a {
                        // ⚠ `*xs` / `**d` を含む呼び出しはネイティブ非適格
                        //   （`expr_eligible` が `Positional` だけを許している）。
                        CallArg::Positional(x)
                        | CallArg::Keyword { value: x, .. }
                        | CallArg::Spread(x)
                        | CallArg::KwSpread(x) => walk_expr(x, out),
                        CallArg::Variadic(xs) => {
                            for x in xs {
                                walk_expr(x, out);
                            }
                        }
                    }
                }
            }
            Expr::List(items, _) | Expr::Tuple(items) | Expr::Set(items) => {
                for x in items {
                    walk_expr(x.expr(), out);
                }
            }
            Expr::Dict(entries, _) => {
                for e in entries {
                    match e {
                        crate::ast::DictEntry::Pair(k, v) => {
                            walk_expr(k, out);
                            walk_expr(v, out);
                        }
                        crate::ast::DictEntry::Spread(src) => walk_expr(src, out),
                    }
                }
            }
            Expr::Block { stmts, .. } => walk_stmts(stmts, out),
            Expr::IfExpr { branches, else_body, .. } => {
                for (c, b) in branches {
                    walk_expr(c, out);
                    walk_stmts(b, out);
                }
                if let Some(b) = else_body {
                    walk_stmts(b, out);
                }
            }
            Expr::ForExpr { iter, body, .. } => {
                walk_expr(iter, out);
                walk_stmts(body, out);
            }
            Expr::WhileExpr { cond, body, .. } => {
                walk_expr(cond, out);
                walk_stmts(body, out);
            }
            Expr::MatchExpr { subject, arms, .. } => {
                walk_expr(subject, out);
                for a in arms {
                    walk_stmts(&a.body, out);
                }
            }
            _ => {}
        }
    }

    fn walk_stmts(body: &[Stmt], out: &mut HashMap<String, u16>) {
        for stmt in body {
            match stmt {
                Stmt::Let(_, _, e, _)
                | Stmt::Const(_, _, e, _)
                | Stmt::Mut(_, _, e, _)
                | Stmt::Static(_, e, _)
                | Stmt::Expr(e, ..)
                | Stmt::LoopYield(e, _)
                | Stmt::Yield(e, _)
                | Stmt::BlockReturn(e, _)
                | Stmt::Return(Some(e), _) => walk_expr(e, out),
                Stmt::LetTuple { value, .. } => walk_expr(value, out),
                Stmt::Assign { value, .. } | Stmt::CompoundAssign { value, .. } => {
                    walk_expr(value, out)
                }
                Stmt::AttrAssign { target, value, span: _ }
                | Stmt::AttrCompoundAssign { target, value, .. } => {
                    walk_expr(target, out);
                    walk_expr(value, out);
                }
                Stmt::If { branches, else_body, span: _ } => {
                    for (c, b) in branches {
                        walk_expr(c, out);
                        walk_stmts(b, out);
                    }
                    if let Some(b) = else_body {
                        walk_stmts(b, out);
                    }
                }
                Stmt::While { cond, body, span: _ } => {
                    walk_expr(cond, out);
                    walk_stmts(body, out);
                }
                Stmt::For { iter, body, .. } => {
                    walk_expr(iter, out);
                    walk_stmts(body, out);
                }
                Stmt::Block(b) => walk_stmts(b, out),
                Stmt::Match { subject, arms, .. } => {
                    walk_expr(subject, out);
                    for a in arms {
                        walk_stmts(&a.body, out);
                    }
                }
                Stmt::Try { body, handlers, finally_body, span: _ } => {
                    walk_stmts(body, out);
                    for h in handlers {
                        walk_stmts(&h.body, out);
                    }
                    if let Some(f) = finally_body {
                        walk_stmts(f, out);
                    }
                }
                _ => {}
            }
        }
    }

    let mut out = HashMap::new();
    walk_stmts(body, &mut out);
    out
}

/// 変数参照式から名前を取り出す（#11 R2-a）。
///
/// 解決状態（`res`）に関わらず名前を返す。`Resolution::Local` は「確実にローカル」という
/// リゾルバの判定を意味するが、リゾルバは関数単位で解決を諦める（可変長引数・未対応の宣言文・
/// メソッド/入れ子/テンプレート）ので、**`Unresolved` だからローカルでない、とは言えない**。
/// 分類は従来どおり `locals` 表も併用する。
/// `__freeze__` を持ちうるこのモジュールのクラス（[`GenCtx::freeze_hook_classes`]）: 本体が定義するか、基のどれかがこのモジュールの
/// トレイトで `__freeze__` を定義するか、このモジュールのトレイトでない（分からないので持ちうるとする）。
fn freeze_hook_classes(stmts: &[Stmt]) -> HashSet<String> {
    let defines = |body: &[Stmt]| body.iter().any(|m| matches!(m, Stmt::FnDef { name, .. } if name == "__freeze__"));
    let traits: HashMap<&str, bool> = stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::TraitDef { name, body, .. } => Some((name.as_str(), defines(body))),
            _ => None,
        })
        .collect();
    stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::ClassDef { name, bases, body, .. }
                if defines(body) || bases.iter().any(|b| traits.get(b.as_str()).copied().unwrap_or(true)) =>
            {
                Some(name.clone())
            }
            _ => None,
        })
        .collect()
}

pub(super) fn ident_name(e: &Expr) -> Option<&str> {
    match e {
        Expr::Ident { name, .. } => Some(name.as_str()),
        _ => None,
    }
}

/// ネストした属性アクセス式をドット区切りパス文字列に変換する。
/// 例: `item.start.x` → `"item.start.x"`。変換できない場合は `None`。
fn preread_path(expr: &Expr) -> Option<String> {
    if let Some(n) = ident_name(expr) {
        return Some(n.to_string());
    }
    match expr {
        Expr::Attr { object, attr, .. } => {
            let base = preread_path(object)?;
            Some(format!("{base}.{attr}"))
        }
        _ => None,
    }
}

/// 型アノテーション文字列を内部型区分 `Ty` に変換する。
/// `"int"` → `Ty::Int`、`"float"` → `Ty::Float`、その他は `Ty::Handle`。
/// C ABI 型（int32 等）は基底型（int/float）として扱う（Arrow 内部は幅変換しない）。
fn ann_ty(s: Option<&str>) -> Ty {
    let s = s.map(|a| crate::ast::c_abi_base_type(a).unwrap_or(a));
    match s {
        Some("int")   => Ty::Int,
        Some("float") => Ty::Float,
        _             => Ty::Handle,
    }
}

/// モジュールのクラスのうち、スロットのレイアウトを静的に決められるもの（object_memory_plan.md 3-1 の ⅰ・[`GenCtx::slot_classes`]）。
/// フィールドの型の名前が Arrow の利用者のクラスかは、実行時の `classify_field`（定義の時点の束縛を引く）に合わせて、
/// **そのクラスより前に**定義したこのモジュールのクラスかで決める（後のクラスはまだ束縛されていないので `Value` のスロット）。
/// import した名前は分からないので Arrow のクラスでないとみなす（外れても、実行時の照合がその表を通さないだけ）。
/// 基はこのモジュールの trait と組み込みの `Error`（`static_trait_fields`・フィールドは先頭・object_memory_plan.md 3-25 の ⅱ）だけ。
fn static_slot_classes(stmts: &[Stmt]) -> HashMap<String, crate::interpreter::value::StaticSlotClass> {
    use crate::interpreter::value::{static_slot_layout, static_trait_fields, FieldTypeName};
    let mut defined: HashSet<&str> = HashSet::new();
    let trait_fields = static_trait_fields(stmts);
    let mut out = HashMap::new();
    for s in stmts {
        let Stmt::ClassDef { name, bases, body, template_params, .. } = s else { continue };
        if template_params.is_empty() {
            let layout = static_slot_layout(bases, body, &trait_fields, |n| {
                if defined.contains(n) { FieldTypeName::ArrowClass } else { FieldTypeName::Other }
            });
            if let Some(l) = layout {
                out.insert(name.clone(), l);
            }
            defined.insert(name.as_str());
        }
    }
    out
}

/// クラス → フィールド → 数の型（`int` / `float`）の表（`GenCtx::class_fields`）: 宣言の順の `class_fields_ord` に、基の trait（このモジュールの
/// trait と組み込みの `Error`・`value::static_trait_fields`）の数のフィールドを足す（object_memory_plan.md 3-25 の ⅱ・`obj.f` の型は型検査が
/// 決めるので、修飾しない名前で引く）。自分の宣言が先（`_fast` の順序は `class_fields_ord` のまま・trait のフィールドは入れない）。
///
/// 例: `trait HasId: mut id: int` と `class T(HasId): mut w: float` → `{"T": {"w": Float, "id": Int}}`
fn class_fields_with_traits(
    stmts: &[Stmt],
    class_fields_ord: &HashMap<String, Vec<(String, Ty)>>,
) -> HashMap<String, HashMap<String, Ty>> {
    let trait_fields = crate::interpreter::value::static_trait_fields(stmts);
    let mut out: HashMap<String, HashMap<String, Ty>> = class_fields_ord
        .iter()
        .map(|(cls, fields)| (cls.clone(), fields.iter().cloned().collect()))
        .collect();
    for s in stmts {
        let Stmt::ClassDef { name, bases, template_params, .. } = s else { continue };
        if !template_params.is_empty() {
            continue;
        }
        for (fname, _, type_ann) in bases.iter().filter_map(|b| trait_fields.get(b)).flatten() {
            let ty = ann_ty(Some(type_ann.as_str()));
            if ty != Ty::Handle {
                out.entry(name.clone()).or_default().entry(fname.clone()).or_insert(ty);
            }
        }
    }
    out
}

/// このモジュールで宣言した、インスタンスのフィールドを持たない trait（object_memory_plan.md 3-4 の ⅱ）: 同じ名前の宣言がどれも型引数を
/// 持たず、本体に `Field` が無いもの。例外のクラスの型記述子（`class_descs`・`value::static_exception_desc`）が基を確かめるのに使う（スロットのレイアウトは
/// `value::static_trait_fields` で求める・3-25 の ⅱ）。
///
/// 例: `trait Shape: fn area(let self) -> float: ...` の `Shape` は入り、`trait HasId: mut id: int` の `HasId` は入らない
fn field_less_traits(stmts: &[Stmt]) -> HashSet<&str> {
    let mut with_fields: HashSet<&str> = HashSet::new();
    let mut traits: HashSet<&str> = HashSet::new();
    for s in stmts {
        if let Stmt::TraitDef { name, template_params, body, .. } = s {
            traits.insert(name);
            if !template_params.is_empty() || body.iter().any(|m| matches!(m, Stmt::Field { .. })) {
                with_fields.insert(name);
            }
        }
    }
    traits.retain(|t| !with_fields.contains(t));
    traits
}

/// スロットのポインタを覚えてよいフィールド（[`GenCtx::slot_fields`]）。`int8` などの幅のある型は、格納のときに切り詰める規則があるので
/// 入れない。基底（trait）のフィールドも入れない（修飾名で引く）。
fn slot_fields_of(
    stmts: &[Stmt],
    raw_classes: &HashMap<String, crate::interpreter::value::StaticRawClass>,
) -> HashMap<(String, String), (Ty, bool)> {
    use crate::ast::{Accessibility, FieldKind};
    let mut out = HashMap::new();
    for s in stmts {
        let Stmt::ClassDef { name: class, body, template_params, .. } = s else { continue };
        if !template_params.is_empty() || raw_classes.contains_key(class) {
            continue;
        }
        for f in body {
            let Stmt::Field { name, kind, type_ann, access: Accessibility::Public, .. } = f else { continue };
            let ty = match type_ann.as_str() {
                "int" => Ty::Int,
                "float" => Ty::Float,
                _ => continue,
            };
            let mutable = match kind {
                FieldKind::Mut => true,
                FieldKind::Let => false,
                FieldKind::Const | FieldKind::StaticMut => continue,
            };
            out.insert((class.clone(), name.clone()), (ty, mutable));
        }
    }
    out
}

/// `Bool` 型を `Handle` に昇格させる（ストア時に使用）。
/// Bool 値はネイティブ i64 ではなく Handle (TL_TRUE/TL_FALSE) として格納する必要があるため。
/// `_fast` 変種の本体が例外を出しうるかを `failing_fns` / `fn_fails` に入れるときの名前（known_bugs.md #28）。
/// `#` は識別子に現れないので、モジュールの関数の名前とぶつからない。
fn fast_fail_key(sym: &str) -> String {
    format!("{sym}#fast")
}

/// 直接の呼び出しをたどって自分に戻る関数のうち、エラーを積みうるもの（known_bugs.md #53）。
fn recursive_fns(calls: &HashMap<String, HashSet<String>>, has_cb: &HashSet<String>) -> HashSet<String> {
    let reaches_itself = |f: &String| {
        let mut seen: HashSet<&String> = HashSet::new();
        let mut todo: Vec<&String> = calls.get(f).into_iter().flatten().collect();
        while let Some(g) = todo.pop() {
            if g == f {
                return true;
            }
            if seen.insert(g) {
                todo.extend(calls.get(g).into_iter().flatten());
            }
        }
        false
    };
    calls.keys().filter(|f| has_cb.contains(*f) && reaches_itself(f)).cloned().collect()
}

/// 実行時の表（`ArRuntime`・object_memory_plan.md D-18・3-18）のエントリの通し番号の基。生成コードのエントリの番号は 1 つの番号の配列で、
/// `RT_BASE` 未満はインタープリターの表（`%ArCallbacks`・`@CB`）のエントリ、`RT_BASE + k` は実行時の表（`%ArRuntime`・`@RT`）のエントリ k。
/// 表を選んでポインタを引くのは [`cb_gep`]、IR の行から番号へ戻すのは [`cb_field_of_gep`]。
pub(crate) const RT_BASE: usize = crate::arc_format::CALLBACK_TABLE_LEN as usize;

/// テスト用: 実行時の表のエントリを引く行（`getelementptr inbounds %ArRuntime, ptr X, i32 0, i32 k`）を、通し番号の
/// `getelementptr inbounds %ArCallbacks, ptr X, i32 0, i32 {RT_BASE + k}` に読み替えた IR（テストはエントリを通し番号の定数 `CB_*` で照らす・3-18）。
/// ⚠ 実際の形（`%ArRuntime`）は `cb_census` と `module_compiler` のテストが照らす。
#[cfg(test)]
pub(super) fn flat_cb_ir(ir: &str) -> String {
    let mut out = String::with_capacity(ir.len());
    for line in ir.split_inclusive('\n') {
        match cb_field_of_gep(line) {
            Some((_, Some(n))) if n >= RT_BASE => {
                let at = line.find("getelementptr inbounds %ArRuntime, ptr ").expect("runtime lookup");
                let head = &line[..at];
                let rest = &line[at + "getelementptr inbounds %ArRuntime, ptr ".len()..];
                let base = rest.split(',').next().unwrap_or("");
                let nl = if line.ends_with('\n') { "\n" } else { "" };
                out.push_str(&format!("{head}getelementptr inbounds %ArCallbacks, ptr {base}, i32 0, i32 {n}{nl}"));
            }
            _ => out.push_str(line),
        }
    }
    out
}

/// スロットの通し番号の数（両方の表のエントリの数の和）。`AR_CB_COUNT` の回数の表の長さ（`cb_census::cb_count_instrument` / `crate::cb_count`）。
pub(crate) const CB_COUNT_LEN: usize = RT_BASE + crate::arc_format::RUNTIME_TABLE_LEN as usize;

/// 実行時の表のデータのエントリと、`ar_init_runtime` がそのポインタを写しておくモジュールの大域（`module_header`・3-22 の ⅱ）。
/// ⚠ スロットを足すときは `module_header` の `ar_init_runtime` にも写す行を足す（`data_fields_are_copied_at_init` が照らす）。
pub(super) const RT_DATA_GLOBALS: [(usize, &str); 5] = [
    (CB_LIVE_TASKS, "@_rt_live_tasks"),
    (CB_COPY_HOOKS, "@_rt_copy_hooks"),
    (CB_RESTRICTED_MEMBERS, "@_rt_restricted"),
    (CB_OBJ_MALLOC, "@_rt_malloc"),
    (CB_OBJ_FREE, "@_rt_free"),
];

/// スロット `field` を引く `getelementptr` の (表の型, 表のポインタの大域, 表の中の位置)。
pub(super) fn cb_gep(field: usize) -> (&'static str, &'static str, usize) {
    if field >= RT_BASE {
        ("%ArRuntime", "@RT", field - RT_BASE)
    } else {
        ("%ArCallbacks", "@CB", field)
    }
}

/// IR の行がエントリのポインタの `getelementptr inbounds %ArCallbacks, ptr .., i32 0, i32 N`（実行時の表は `%ArRuntime`）なら、
/// その行の (`=` の左のレジスタか空, スロットの通し番号)。番号を読めなければ `Some((.., None))`、スロットを引く行でなければ `None`。
pub(crate) fn cb_field_of_gep(line: &str) -> Option<(&str, Option<usize>)> {
    for (ty, base) in [("%ArCallbacks", 0), ("%ArRuntime", RT_BASE)] {
        let pat = format!("getelementptr inbounds {ty}, ptr ");
        let Some(at) = line.find(&pat) else { continue };
        let dst = line[..at].trim().strip_suffix('=').map(str::trim).unwrap_or("");
        let n = line[at + pat.len()..].rsplit_once(", i32 ").and_then(|(_, n)| n.trim().parse::<usize>().ok());
        return Some((dst, n.map(|n| n + base)));
    }
    None
}

/// ループの反復・再帰の入口で、エラーが積まれていないかを見る間隔（known_bugs.md #53・2 の累乗）。
const PENDING_CHECK_EVERY: u32 = 256;

/// エラーを積みうるコールバックか（known_bugs.md #53）。ボックスを作る・保存点・ポインタ・確かめるだけのものは積まない。
/// ⚠ `CB_INT_OVERFLOW`（open_bugs.md の #22）はエラーを積むが、生成コードは呼んだらすぐ戻る（`raise` と同じく `note_fail_site` で
///   呼ぶ側に確かめさせる）ので、ここでは数えない。数えると int の演算を持つループ・再帰の全部に確かめが足された（区間 k1 が 1.1 倍）。
fn cb_can_fail(field: usize) -> bool {
    !matches!(
        field,
        CB_INT_OVERFLOW |
        CB_MAKE_INT | CB_MAKE_FLOAT | CB_MAKE_STR | CB_MAKE_STR_IC | CB_MAKE_LIST | CB_MAKE_TUPLE | CB_ARENA_SAVE | CB_ARENA_COMPACT
            | CB_COMPACT_MANY | CB_MAKE_CELL | CB_GET_CELL | CB_SET_CELL | CB_ENTER_METHOD_CTX | CB_LEAVE_METHOD_CTX | CB_METHOD_GUARD
            | CB_SET_FRESH | CB_INST_BLOCK | CB_ATTR_BLOCK | CB_ATTR_BLOCKS | CB_NUM_FIELD_PTR | CB_NUM_FIELD_READ_PTR | CB_NEW_INSTANCE
            | CB_ELEM_NUM_PTR | CB_ITER_DROP | CB_EXC_PENDING | CB_CATCH_EXCEPTION | CB_EXC_MATCH | CB_CATCH_PENDING | CB_HANDLED_IS | CB_HANDLED_ADDR | CB_END_HANDLING | CB_PENDING_FLAG | CB_STR_OF_INT | CB_STR_OF_FLOAT | CB_FN_TYPED_PTR | CB_LIST_APPEND
            | CB_OBJ_RC_SLOW | CB_OBJ_TO_HANDLE | CB_TAGGED_HANDLE | CB_HANDLE_TAGGED | CB_HANDLE_OBJ | CB_ALLOC_INSTANCE | CB_ALLOC_INSTANCE_DESC | CB_OBJ_GIVE_HANDLE
            // 部分が定数・数・`str` のスロットや領域だけの連結（3-13 の ⅰ・文字列でない値が来ない）
            | CB_STR_CONCAT_INTO
            // 前の値を捨てるだけ（3-21 の ⅷ）
            | CB_DROP_TAGGED
            // 積まれたエラーへ枠を足すだけ（4-2 の ⅰ）
            | CB_PUSH_FRAME
            // 文字列のリテラルを領域へ書くだけ（3-21 の ⅹ）
            | CB_STR_LIT_INTO
            // 空のボックスを作るだけ（3-22 の ⅰ）
            | CB_TEXT_ALLOC
            // ポインタで持つ `list` へ文字列を足す・長さを読むだけ（3-24 の ⅹⅳ・足せなければ呼ぶ側が従来の経路へ回る）
            | CB_LIST_PUSH_TEXT | CB_LIST_LEN
            // `set` へ数・文字列を足すだけ（3-24 の ⅹⅴ・足せなければ呼ぶ側が従来の経路へ回る）
            | CB_SET_ADD_NUM_AT | CB_SET_ADD_TEXT_AT
            // ポインタで持つ `dict` / `set` を作る・引くだけ（3-27 の ⅴ）
            | CB_ALLOC_COLL | CB_COLL_FIND_AT
    )
}

fn store_ty(t: Ty) -> Ty { if t == Ty::Bool { Ty::Handle } else { t } }

/// 型区分に対応する LLVM IR 型文字列を返す。
/// `Float` → `"double"`、それ以外 → `"i64"`。
fn llvm_ty(ty: Ty) -> &'static str {
    if ty == Ty::Float { "double" } else { "i64" }
}

// ── ArCallbacks field indices (must match native_api.rs) ─────────────────────

const CB_MAKE_INT:      usize = 0;
const CB_MAKE_FLOAT:    usize = 1;
const CB_MAKE_STR:      usize = 3;
const CB_MAKE_LIST:     usize = 4;
const CB_MAKE_TUPLE:    usize = 5;
const CB_MAKE_DICT:     usize = 6;
const CB_IS_TRUTHY:     usize = 8;
const CB_BINOP:         usize = 9;
const CB_UNOP:          usize = 10;
const CB_CALL_FN:       usize = 11;
// 12 / 33 / 34 は IC の無い読み出し（以前の生成コード・中継コードが使う）。今の生成コードは 58-60（2-2）。
const CB_GET_ATTR:      usize = 12;
const CB_SET_ATTR:      usize = 13;
const CB_SUBSCRIPT:     usize = 14;
const CB_ITER_FROM:     usize = 16;
const CB_ITER_NEXT:     usize = 17;
const CB_IS_TYPE:       usize = 18;
const CB_ARENA_SAVE:    usize = 19;
const CB_ARENA_COMPACT: usize = 20;
const CB_COMPACT_MANY:  usize = 21;
const CB_TO_INT:        usize = 22;
const CB_TO_FLOAT:      usize = 23;
const CB_DEEP_COPY:     usize = 24;
const CB_LIST_APPEND:   usize = 27;
const CB_RAISE:         usize = 28;
const CB_MAKE_CELL:       usize = 29;
const CB_GET_CELL:        usize = 30;
const CB_SET_CELL:        usize = 31;
const CB_CALL_METHOD:     usize = 32;
const CB_GET_FLOAT_FIELD: usize = 33;
const CB_GET_INT_FIELD:   usize = 34;
const CB_FLAT_DATA_PTR:   usize = 35;
const CB_FLAT_LEN:        usize = 36;
const CB_FN_TRAMPOLINE:   usize = 37;
/// 組み込み関数を名前で呼ぶ（native_api `ArCallbacks::call_builtin`・native_object_access_plan.md 1-3）。
/// ⚠ 38〜49 は中継コード（cpp / rs）用。LLVM の生成コードが引く添字は `module_header` の型の長さ（56）未満であること。
const CB_CALL_BUILTIN:    usize = 50;
/// コンパイル済み Arrow コードの `obj.attr = v`（VM の `SetAttr` と同じ `attr_assign_evaled`・1-4）。
/// ⚠ `CB_SET_ATTR`（13）は `import[rs]` の中継コードがコピーを更新する経路なので、生成コードは使わない。
const CB_ASSIGN_ATTR:     usize = 51;
/// `obj::Trait.attr` の読み書き（VM の `GetTraitAttr` / `SetTraitAttr` と同じ `trait_access_evaled` /
/// `trait_assign_evaled`・1-4）。
const CB_GET_TRAIT_ATTR:    usize = 52;
const CB_ASSIGN_TRAIT_ATTR: usize = 53;
/// 値渡し（D-8・1-5）: `let` 仮引数 ← `mut` の値の複製（`copy_value`）と、レシーバ・引数の可変性つきの名前による
/// メソッド呼び出し（呼ばれた側の `let self` / `let` 仮引数の分を複製する）。
const CB_COPY_ARG:          usize = 54;
const CB_CALL_METHOD_M:     usize = 55;
const CB_BIND_VALUE:        usize = 56;
const CB_LET_FROM_NAME:     usize = 57;
const CB_GET_ATTR_IC:       usize = 58;
const CB_GET_FLOAT_FIELD_IC: usize = 59;
const CB_GET_INT_FIELD_IC:  usize = 60;
const CB_ASSIGN_ATTR_IC:    usize = 61;
const CB_ENTER_METHOD_CTX:  usize = 62;
const CB_LEAVE_METHOD_CTX:  usize = 63;
const CB_METHOD_GUARD:      usize = 64;
const CB_ASSIGN_INT_FIELD_IC:   usize = 65;
const CB_ASSIGN_FLOAT_FIELD_IC: usize = 66;
const CB_CONSTRUCT:         usize = 67;
const CB_LEN:               usize = 68;
const CB_STR_OF_INT:        usize = 69;
const CB_CONSTRUCT_IC:      usize = 70;
const CB_ITER_DROP:         usize = 71;
const CB_MAKE_STR_IC:       usize = 72;
const CB_CALL_METHOD_IC:    usize = 73;
const CB_ASSIGN_PATH_IC:    usize = 74;
/// 作りたての一時値（copy_alloc_speed_plan.md 2-4）: 直後の生成・名前によるメソッド呼び出しの引数のフラグ（field 75）と、
/// 直接呼び出しの `let self` / `let` 仮引数へ渡す作りたての値の複製（field 76）。
const CB_SET_FRESH:         usize = 75;
const CB_COPY_FRESH:        usize = 76;
/// 読むだけの関数へ渡す `mut` の値（copy_alloc_speed_plan.md 4-4）: 直接呼び出しの複製を、呼ぶ関数が読むだけなら省く。
const CB_BORROW_OR_COPY:    usize = 77;
/// ハンドルの指すインスタンスの先頭のブロックのポインタ（copy_alloc_speed_plan.md 8-2・8-3）: (ハンドル, クラスの表, セル) → ポインタか空。
const CB_INST_BLOCK:        usize = 78;
/// 入れ子のレシーバ（`a.b.x` の `a.b`）の先頭のブロックのポインタ（8-7）: (親, 属性名, 長さ, IC のセル, クラスの表, セル) → ポインタか空。積まない。
const CB_ATTR_BLOCK:        usize = 79;
/// 宣言の型どおりの戻り値を開ける（7-5）: (ハンドル, 0 = int / 1 = float, 表示名, 長さ) → 値（float はビット列）。違えば TypeError。
const CB_EXPECT_RET:        usize = 80;
/// データのポインタ（関数ではない・7-7）: 走っているタスクの数・`__copy__` を持つクラスのフラグ（実行時の表・3-18）。
const CB_LIVE_TASKS:        usize = RT_BASE + 13; // 実行時の表（もとは field 81）
const CB_COPY_HOOKS:        usize = RT_BASE + 14; // 実行時の表（もとは field 82）
/// 合成した `__init__` で作るインスタンスを、引数を格納する前の状態で作る（copy_alloc_speed_plan.md 7-11）:
/// (セル, 照合のセル, クラスの名前, 長さ, クラスの表, 格納の順, 長さ, ポインタの書き込み先) → ハンドルか 0。
const CB_NEW_INSTANCE:      usize = 83;
/// `for` の見出しで、保存点まで巻き戻してから次の要素（copy_alloc_speed_plan.md 7-15・`iter_next_at`）
const CB_ITER_NEXT_AT:      usize = 84;
/// 数値のフィールドの複合代入を 1 回で: フィールドの値のポインタ（copy_alloc_speed_plan.md 7-16・`num_field_ptr`）
const CB_NUM_FIELD_PTR:     usize = 85;
/// 同じ親の入れ子のレシーバのポインタをまとめて（copy_alloc_speed_plan.md 7-18・`attr_blocks`）
const CB_ATTR_BLOCKS:       usize = 86;
/// `for` の入口で要素を全部積み、ハンドルの配列のポインタと個数を返す（copy_alloc_speed_plan.md 7-20・`iter_begin`）
const CB_ITER_BEGIN:        usize = 87;
/// エラーか `raise` した例外が積まれているか（known_bugs.md #28・`exc_pending`）。例外を出しうる関数を直接呼んだ後に見る
const CB_EXC_PENDING:       usize = RT_BASE + 1; // 実行時の表（もとは field 88）
/// 割る数が 0 だったときの `ZeroDivisionError` を積む（known_bugs.md #43・`zero_div`）
const CB_ZERO_DIV:          usize = RT_BASE + 2; // 実行時の表（もとは field 89）
/// 静的な型が数の値のハンドルを取り出す（speed_plan.md 2-10・`expect_num`）
const CB_EXPECT_NUM:        usize = 90;
/// 要素が数と分かっている添字（speed_plan.md 2-10・`subscript_num`）
const CB_SUBSCRIPT_NUM:     usize = 91;
/// `for x in <list[int] / list[float]>` の入口で、要素の数を並べる（speed_plan.md 2-10・`iter_begin_num`）
const CB_ITER_BEGIN_NUM:    usize = 92;
/// 比較・`in`・`===` の結果を 0 / 1 で返す（speed_plan.md 2-11・`cond_binop`）
const CB_COND_BINOP:        usize = 93;
/// `x is T` を 0 / 1 で返す（クラスごとの答えを箇所のセルに覚える・speed_plan.md 2-11・`is_type_ic`）
const CB_IS_TYPE_IC:        usize = 94;
/// 番号で呼ぶ組み込み（speed_plan.md 2-13・`call_fast_builtin`）
const CB_CALL_FAST_BUILTIN: usize = 95;
/// `int(x)` / `float(x)` / `ord(x)` の数をボックスなしで（speed_plan.md 2-13・`num_of`）
const CB_NUM_OF:            usize = 96;
/// `str(<float>)`（speed_plan.md 2-13・`str_of_float`）
const CB_STR_OF_FLOAT:      usize = 97;
/// モジュールの大域の読み（箇所のセルにスロットの番号を覚える・speed_plan.md 2-14・`get_global_ic`）
const CB_GET_GLOBAL_IC:     usize = 98;
/// 静的な型が数の大域の読み（speed_plan.md 2-14・`get_global_num`）
const CB_GET_GLOBAL_NUM:    usize = 99;
/// 番号で呼ぶ組み込みの値のメソッド（speed_plan.md 2-4・`call_method_fast`）
const CB_CALL_METHOD_FAST:  usize = 100;
/// `xs.append(v)`（値を積まない・speed_plan.md 2-4・`list_push`）
const CB_LIST_PUSH:         usize = 101;
/// `xs.append(<数>)`（ボックスなし・speed_plan.md 2-4・`list_push_num`）
const CB_LIST_PUSH_NUM:     usize = 102;
/// 文字列の連結を 1 回で（speed_plan.md 2-2・`str_concat`）
const CB_STR_CONCAT:        usize = 103;
/// 関数の値の typed 変種のポインタ（speed_plan.md 2-12・`fn_typed_ptr`）
const CB_FN_TYPED_PTR:      usize = 104;
/// typed 変種の例外を積む（speed_plan.md 2-12・`typed_error`）
const CB_TYPED_ERROR:       usize = RT_BASE + 4; // 実行時の表（もとは field 105）
/// `d["name"]` の数（ボックスなし・speed_plan.md 2-15・`subscript_lit_num`）
const CB_SUBSCRIPT_LIT_NUM: usize = 106;
/// ボックスなしのキーの添字（speed_plan.md 2-15・`subscript_key`）
const CB_SUBSCRIPT_KEY:     usize = 107;
/// ボックスなしのキーの `in`（speed_plan.md 2-15・`contains_key`）
const CB_CONTAINS_KEY:      usize = 108;
/// enum のメンバーの読み（speed_plan.md 2-16・`enum_member_ic`）
const CB_ENUM_MEMBER_IC:    usize = 109;
/// enum のメンバーとの `==`（speed_plan.md 2-16・`eq_enum_member`）
const CB_EQ_ENUM_MEMBER:    usize = 110;
/// 数値のフィールドのスロットのポインタ（読み出し・speed_plan.md 2-5・`num_field_read_ptr`）
const CB_NUM_FIELD_READ_PTR: usize = 111;
/// 数の引数をボックスに入れない生成（speed_plan.md 2-6・`construct_args`）
const CB_CONSTRUCT_ARGS:    usize = 112;
/// 作りたての値の `obj.attr = v`（speed_plan.md 2-6・`assign_attr_fresh`）
const CB_ASSIGN_ATTR_FRESH: usize = 113;
/// `obj[key] = v`（speed_plan.md 2-7・`set_item`）
const CB_SET_ITEM:          usize = 114;
/// 数の要素のポインタ（speed_plan.md 2-7・`elem_num_ptr`）
const CB_ELEM_NUM_PTR:      usize = 115;
/// タプルの分解（speed_plan.md 2-20・`unpack`）
const CB_UNPACK:            usize = 116;
/// `for k, v in d.items()` の入口（speed_plan.md 2-20・`iter_begin_items`）
const CB_ITER_BEGIN_ITEMS:  usize = 117;
/// `obj[b:e:s]`（speed_plan.md 2-21・`subscript_slice`）
const CB_SUBSCRIPT_SLICE:   usize = 118;
/// `obj[b:e:s] = v`（speed_plan.md 2-21・`set_slice`）
const CB_SET_SLICE:         usize = 119;
/// リスト・タプル・set のリテラル（speed_plan.md 2-26・`make_seq`）
const CB_MAKE_SEQ:          usize = 120;
/// インスタンスでない値の `raise <値>`（known_bugs.md #62・`raise_value`）。⚠ 裸の `raise` は実行時の表の [`CB_RERAISE`]（3-20 の ⅸ）。⚠ インスタンスの `raise <値>` は
/// 実行時の表の [`CB_RAISE_AT`]（3-20 の ⅷ）
const CB_RAISE_VALUE:       usize = 121;
/// インスタンスの `raise <値>`: 借りたポインタから、送出した場で例外を組んで積む（`raise_at`・送出の箇所は DLL の定数 `ArRaiseSite`）
const CB_RAISE_AT:          usize = RT_BASE + 17; // 実行時の表（もとは field 121・object_memory_plan.md 3-20 の ⅷ）
/// 積まれたエラーを例外の値にして取り出す（speed_plan.md 2-23・`catch_exception`）
const CB_CATCH_EXCEPTION:   usize = 122;
/// `except E as e`（speed_plan.md 2-23・`exc_match`）
const CB_EXC_MATCH:         usize = 123;
/// 例外の処理を抜ける（speed_plan.md 2-23・`end_handling`）
const CB_END_HANDLING:      usize = RT_BASE + 16; // 実行時の表（もとは field 124・object_memory_plan.md 3-20 の ⅶ）
/// 「エラーが積まれている」フラグのポインタ（speed_plan.md 2-23・`pending_flag`）
const CB_PENDING_FLAG:      usize = RT_BASE; // 実行時の表（もとは field 125）
/// 文字列のリテラルを引数に持つ番号で呼ぶメソッド（speed_plan.md 2-29・`call_method_fast_lit`）
const CB_CALL_METHOD_FAST_LIT: usize = 126;
/// CPython のオブジェクトから読んだ属性の値の照合（open_bugs.md の #21・`check_py_attr`）
const CB_CHECK_PY_ATTR:     usize = 127;
/// int の演算の結果が 64 bit に入らなかったときの `OverflowError` を積む（open_bugs.md の #22・`int_overflow`）
const CB_INT_OVERFLOW:      usize = RT_BASE + 3; // 実行時の表（もとは field 128）
/// データのポインタ（関数ではない・speed_plan.md 5-2）: private / protected のメンバーを持つクラスが定義されたかのフラグ
const CB_RESTRICTED_MEMBERS: usize = RT_BASE + 22; // 実行時の表（もとは field 129・3-21 の ⅵ）
const CB_DROP_TAGGED: usize = RT_BASE + 23; // 実行時の表（タグ付きのエントリの前の値を捨てる・3-21 の ⅷ）
/// 文字列のリテラルを `str` の領域へ書く（ボックスは箇所ごとに使い回す・3-21 の ⅹ）
const CB_STR_LIT_INTO: usize = RT_BASE + 24; // 実行時の表
/// 数・真偽値・`None`・リテラルの `str` から `list` / タプル / `dict` を作ってタグ付きの 16 バイトへ置く（3-21 の ⅻ）
const CB_TAGGED_OF: usize = RT_BASE + 25; // 実行時の表
/// 空の `str` のボックスを作る（生成コードの連結 `@_ar_concat_into` の確保・3-22 の ⅰ）
const CB_TEXT_ALLOC: usize = RT_BASE + 26; // 実行時の表
/// データのスロット（関数のポインタ・3-23 の ⅰ）: ボックスを確保する関数（exe の mimalloc の `mi_malloc`）か空。`ar_init_runtime` が `@_rt_malloc` へ写す
const CB_OBJ_MALLOC: usize = RT_BASE + 27; // 実行時の表
/// データのスロット（関数のポインタ・3-23 の ⅰ）: ボックスを放す関数（`mi_free`）か空。`ar_init_runtime` が `@_rt_free` へ写す
const CB_OBJ_FREE: usize = RT_BASE + 28; // 実行時の表
/// () → 組み込みの `list` の型記述子のポインタ（3-23 の ⅴ）。`ar_init_runtime` が 1 度だけ呼んで `@_rt_list_desc` へ書く
const CB_LIST_DESC: usize = RT_BASE + 29; // 実行時の表
/// (インスタンスのポインタ) → `let self` のレシーバのコピーの持っているポインタか空（3-24 の ⅱ・[`GenCtx::copy_for_let`] のポインタの経路）
const CB_COPY_LET_SELF: usize = RT_BASE + 30; // 実行時の表
/// (ポインタで持つ `list[str]` の領域, `str` の領域) → 足したか（3-24 の ⅹⅳ・[`GenCtx::gen_addr_text_list_append`]）
const CB_LIST_PUSH_TEXT: usize = RT_BASE + 31; // 実行時の表
/// (ポインタで持つ `list` の領域) → 長さか -1（3-24 の ⅹⅳ）
const CB_LIST_LEN: usize = RT_BASE + 32; // 実行時の表
/// (`set[int]` のブロックの借りたポインタを持つ領域, 整数) → 足したか（3-24 の ⅹⅴ・`dict_inline.rs` の [`GenCtx::set_addr_slot`]）
const CB_SET_ADD_NUM_AT: usize = RT_BASE + 33; // 実行時の表
/// (`set[str]` のブロックの借りたポインタを持つ領域, `str` の領域) → 足したか（3-24 の ⅹⅴ）
const CB_SET_ADD_TEXT_AT: usize = RT_BASE + 34; // 実行時の表
/// (種類 0 = `dict`・1 = `set`, 値の配列の種類) → 空のブロックの持っているポインタ（3-27 の ⅴ・`owned_dicts.rs`）
const CB_ALLOC_COLL: usize = RT_BASE + 35; // 実行時の表
/// (ポインタで持つ `dict` の領域, 生のキー, 値の種類, ビット) → 書く（無いキーは足す・3-27 の ⅴ）
const CB_DICT_PUT_AT: usize = RT_BASE + 36; // 実行時の表
/// (ポインタで持つ `dict` / `set` の領域, `set` か, 生のキー) → 位置・-1・-2（3-27 の ⅴ）
const CB_COLL_FIND_AT: usize = RT_BASE + 37; // 実行時の表
/// (ポインタで持つ `set` の領域, 生のキー) → 足す（3-27 の ⅴ）
const CB_SET_ADD_AT: usize = RT_BASE + 38; // 実行時の表
/// (ポインタで持つ `dict` / `set` の領域, `set` か) → 要素の数（3-27 の ⅴ）
const CB_COLL_LEN_AT: usize = RT_BASE + 39; // 実行時の表
/// (枠の箇所 `ArRaiseSite`) → 積まれたエラーのエラースタックへ枠を足す（object_memory_plan.md 4-2 の ⅰ・[`GenCtx::push_frame_at`]）
const CB_PUSH_FRAME: usize = RT_BASE + 40; // 実行時の表
/// `for x in <list[クラス]>` を要素を積まずに回る入口（object_memory_plan.md 3-1 の ⅱ の ⑤・`iter_begin_pinned`）
const CB_ITER_BEGIN_PINNED: usize = 130;
const CB_MAKE_SEQ_OF:       usize = 131;
/// 生成の結果を引数にした生成（object_memory_plan.md 3-1 の ⅳ の ①・`construct_args_built`）
const CB_CONSTRUCT_ARGS_BUILT: usize = 132;
/// 生成コードがポインタへ書かない引数の格納（3-1 の ⅳ の ②・`init_slots`）
const CB_INIT_SLOTS: usize = 133;
/// スロットのポインタで受け渡す `list` / `str`（object_memory_plan.md 3-1 の ⅴ の ①）: `<obj>.<f>.append(<数>)`
const CB_LIST_PUSH_NUM_AT: usize = 134;
/// 写さずに回った数のリストの `for`（object_memory_plan.md 3-3 の ⅱ）がイテレータの領域に置く値。本当のイテレータのハンドル
/// （-2 以下）とも、作れなかったときの `TL_NONE`（0）とも違う。
const VIEW_ITER: i64 = -1;
/// `<obj>.<f>.append(<値>)`
const CB_LIST_PUSH_AT: usize = 135;
/// `for x in <obj>.<f>`（数の配列）の入口
const CB_ITER_BEGIN_NUM_AT: usize = 136;
/// 部分の種類 4（`str` のスロットのポインタ）を使う連結（field 103 と同じ関数）
const CB_STR_CONCAT_AT: usize = 137;
/// スロットのポインタで入る `for`（object_memory_plan.md 3-1 の ⅴ の ②）: ピン留めのスロットで回る入口（field 130 の版）
const CB_ITER_BEGIN_PINNED_AT: usize = 138;
/// 要素を積む入口（field 87 の版）
const CB_ITER_BEGIN_AT: usize = 139;
/// 参照カウントの低速パス（ポインタ, 種類, 増減）・ポインタからハンドル・ハンドルから借りたポインタ（object_memory_plan.md 3-9・`owned.rs`）
const CB_OBJ_RC_SLOW: usize = RT_BASE + 5; // 実行時の表（もとは field 140）
const CB_OBJ_TO_HANDLE: usize = 141;
const CB_HANDLE_OBJ: usize = 142;
/// 生成をアリーナに積まない（object_memory_plan.md 3-10 の ⅰ・`expr/calls.rs` の `emit_slot_construct`）: 持っているポインタで作る
/// （field 83 の版）・ポインタの版の残りの格納（field 133 の版）・持っているポインタの参照をアリーナへ移す
const CB_ALLOC_INSTANCE: usize = 143;
/// 型記述子だけでインスタンスを作る（object_memory_plan.md 3-19 の ⅳ・`expr/calls.rs` の `emit_alloc_instance`）: 照合のセルが型記述子を覚えて
/// いなければ null（[`CB_ALLOC_INSTANCE`] へ回る）
const CB_ALLOC_INSTANCE_DESC: usize = RT_BASE + 15;
const CB_INIT_SLOTS_AT: usize = 144;
const CB_OBJ_GIVE_HANDLE: usize = 145;
/// 作りたてのインスタンスをポインタのままリストへ移す（object_memory_plan.md 3-10 の ⅴ・`expr/methods.rs` の `emit_list_push_owned`）
const CB_LIST_PUSH_OWNED: usize = 146;
/// 格納のコピーをポインタで作る（object_memory_plan.md 3-10 の ⅺ・`owned_stores.rs`）
const CB_COPY_FOR_STORE: usize = RT_BASE + 7; // 実行時の表（もとは field 147）
/// 空の `list` を持っているポインタで作る（object_memory_plan.md 3-11・`owned_lists.rs`）
const CB_ALLOC_LIST: usize = RT_BASE + 6; // 実行時の表（もとは field 148）
/// 連結を `str` の領域へ書く（object_memory_plan.md 3-13・`str_locals.rs`）。150 は部分にハンドルを含むとき（同じ関数）
const CB_STR_CONCAT_INTO: usize = RT_BASE + 9; // 実行時の表（もとは field 149）
const CB_STR_CONCAT_INTO_H: usize = 150;
/// `str` の領域の値のハンドル（同上）
const CB_STR_SLOT_HANDLE: usize = 151;
/// 文字列の中身の `int(..)`（3-13 の ⅳ・`str_views.rs`）
const CB_INT_OF_TEXT: usize = RT_BASE + 11; // 実行時の表（もとは field 152）
/// 文字列を借りて `str` の領域へ写す（3-13 の ⅱ・`str_locals.rs` の仮引数）
const CB_STR_BORROW: usize = 153;
/// `str` の領域の値をアリーナへ移す（3-13 の ⅲ・`str_returns.rs` の包み）
const CB_STR_SLOT_GIVE: usize = 154;
/// 辞書のキーのハッシュの種のポインタ（3-3 の ⅳ・`coll_inline.rs` の `@_ar_dict_find`）
const CB_KEY_SEEDS: usize = RT_BASE + 12; // 実行時の表（もとは field 155）
/// 値の配列を詰めて作る辞書のリテラル（3-3 の ⅳ）
const CB_MAKE_DICT_OF: usize = 156;
/// `str` の添字（3-3 の ⅵ・`str_locals.rs`）: 領域から領域へ・ハンドルから領域へ・領域からハンドルへ
const CB_STR_CHAR_INTO: usize = RT_BASE + 10; // 実行時の表（もとは field 157）
const CB_STR_CHAR_INTO_H: usize = 158;
const CB_STR_CHAR_AT: usize = 159;
/// `s.add(<int>)`（数をボックスに入れず何も積まない・object_memory_plan.md 3-14 の ⅸ・`set_add_num`）
const CB_SET_ADD_NUM: usize = 162;
/// 一時の `str` の領域の文字列を `set[str]` / `list[str]` へ足す（積まない・object_memory_plan.md 3-14 の ⅹ・`push_text`）
const CB_PUSH_TEXT: usize = 163;
/// 再代入のコピー（新しい値・代入先の今の値 → 束縛するハンドル・open_bugs.md #75・`reassign_value`）
const CB_REASSIGN_VALUE: usize = 164;
/// タグ付きの 16 バイトの値をアリーナへ積む（ハンドル・object_memory_plan.md 3-27 の ⅳ・`tagged_handle`）
const CB_TAGGED_HANDLE: usize = 165;
/// ハンドルの値のタグと中身を 16 バイトへ書く（借りる・object_memory_plan.md 3-27 の ⅸ・`handle_tagged`）
const CB_HANDLE_TAGGED: usize = 166;
/// 生成の引数の数の `list` のローカルのコピーをポインタで作る（3-14 の ⅲ・`expr/calls.rs` の `emit_slot_construct`）
const CB_COPY_NUM_LIST: usize = RT_BASE + 8; // 実行時の表（もとは field 160）
/// `except` の入口: 積まれたエラーを今処理している例外にする（0）か、インタープリターの経路（field 122）へ回す（1）（`catch_pending`）
const CB_CATCH_PENDING: usize = RT_BASE + 18; // 実行時の表（object_memory_plan.md 3-20 の ⅸ）
/// `except E` を、コンパイル時に決めた型記述子と今処理している例外で照らす（`handled_is`・3-20 の ⅴ / ⅸ・`stmt.rs` の `gen_try_except`）
const CB_HANDLED_IS: usize = RT_BASE + 19; // 実行時の表（もとは field 161〔ハンドルを受け取る形〕）
/// 今処理している例外のインスタンスの借りたポインタ（`handled_addr`・`as e` と名前での照合のハンドルを作る）
const CB_HANDLED_ADDR: usize = RT_BASE + 20; // 実行時の表（3-20 の ⅸ）
/// 裸の `raise`: 今処理している例外を積み直す（`reraise`）
const CB_RERAISE: usize = RT_BASE + 21; // 実行時の表（もとは field 121 の行 0・3-20 の ⅸ）

/// ポインタから直接読み書きするレシーバ（copy_alloc_speed_plan.md 8-3・8-7）。
#[derive(Clone, Copy)]
enum BlockSrc<'s> {
    /// 評価済みのハンドル（`CB_INST_BLOCK`。ローカル変数から読んだ値ならポインタを使い回す・8-5）
    Handle(&'s str),
    /// 親のハンドルと属性名（`a.b.x` の `a` と `b`）。子をアリーナに積まずにポインタだけ取る（`CB_ATTR_BLOCK`・8-7）。
    /// 親のクラス `pclass` がスロットを持つクラス（`GenCtx::slot_classes`）なら、親のブロックのスロットから子のポインタを読む（object_memory_plan.md 3-1 の ⅰ）
    Field { parent_h: &'s str, attr: &'s str, pclass: Option<&'s str> },
    /// もう取ってあるポインタ `p`（空のことがある）と、そのハンドル `h`。同じレシーバのフィールドを続けて読むとき
    /// （関数の入口の先読み・8-9）に、ポインタを 1 回だけ取って使い回す。
    Block { p: &'s str, h: &'s str },
    /// ポインタで持つローカル（object_memory_plan.md 3-10 の ⅱ・`owned_locals.rs`）の持っているポインタ `p`（従来の経路で作ったら null）と、
    /// 変数のハンドル `h`（`p` が null のときの値）。外れたときの経路は `p` が null でなければアリーナへ積んだハンドルを使う。
    Owned { p: &'s str, h: &'s str },
    /// 親がポインタで持つローカル・ポインタで受け取る仮引数（3-10 の ⅵ）の入れ子のレシーバ `p.attr`: 親のブロックのポインタ `p`（空のことがある）と親の
    /// ハンドル `h`（`p` が空でなければ 0 でありうる）、親のクラス `pclass`（スロットを持つクラス）。子のポインタは親のブロックのスロットから読み、外れたときの経路だけ
    /// 親をハンドルにして `CB_ATTR_BLOCK` / `CB_GET_ATTR_IC`。
    /// `cache` は子のポインタを覚える領域（空で始め、空なら読んで入れる。子は関数の中で差し替えられない）。`real` は外れたときの経路で親の
    /// ハンドルを作るポインタ（`p` はエラーが積まれていれば空にしたポインタでありうる・[`BlockSrc::Gated`]。ほかは `p` と同じ）。
    OwnedField { p: &'s str, real: &'s str, h: &'s str, attr: &'s str, pclass: &'s str, cache: Option<&'s str> },
    /// ポインタで受け取る `mut` 仮引数（3-10 の ⅶ）: 高速パスのポインタ `p`（入口で得たブロック。このスレッドにエラーが積まれていれば空）と、外れたときの経路で
    /// ハンドルを作る本当のブロック `real`（空なら `h`）、仮引数のハンドル `h`（呼ぶ側がポインタを渡したら 0）。エラーの後に呼ぶ側と共有するオブジェクトへ
    /// 書かない（従来の経路が何もしない・known_bugs.md #26）。
    Gated { p: &'s str, real: &'s str, h: &'s str },
}

/// ポインタを並べて取るレシーバ 1 つ（[`GenCtx::emit_block_srcs`]）: (クラス, 親か変数のハンドル, 入れ子なら親の属性, 入れ子なら親のクラス)。
type BlockItem = (String, String, Option<String>, Option<String>);

/// Symbol name for a class method export: `{ClassName}__{method_name}`.
pub fn method_symbol(class_name: &str, method_name: &str) -> String {
    format!("{class_name}__{method_name}")
}

/// Returns (return_type_str, param_types_str) for a callback field.
fn cb_sig(field: usize) -> (&'static str, &'static str) {
    match field {
        CB_MAKE_INT      => ("i64",    "i64"),
        CB_MAKE_FLOAT    => ("i64",    "double"),
        CB_MAKE_STR      => ("i64",    "ptr, i32"),
        CB_MAKE_LIST     => ("i64",    "ptr, i32"),
        CB_MAKE_TUPLE    => ("i64",    "ptr, i32"),
        CB_MAKE_DICT     => ("i64",    "ptr, ptr, i32"),
        CB_IS_TRUTHY     => ("i32",    "i64"),
        CB_BINOP         => ("i64",    "i32, i64, i64"),
        CB_UNOP          => ("i64",    "i32, i64"),
        CB_CALL_FN       => ("i64",    "i64, ptr, i32"),
        CB_GET_ATTR      => ("i64",    "i64, ptr, i32"),
        CB_SET_ATTR      => ("void",   "i64, ptr, i32, i64"),
        CB_SUBSCRIPT     => ("i64",    "i64, i64"),
        CB_ITER_FROM     => ("i64",    "i64"),
        CB_ITER_NEXT     => ("i64",    "i64"),
        CB_IS_TYPE       => ("i64",    "i64, ptr, i32"),
        CB_ARENA_SAVE    => ("i64",    ""),
        CB_ARENA_COMPACT => ("i64",    "i64, i64"),
        CB_COMPACT_MANY  => ("void",   "ptr, i32, i64, ptr"),
        CB_TO_INT        => ("i64",    "i64"),
        CB_TO_FLOAT      => ("double", "i64"),
        CB_DEEP_COPY     => ("i64",    "i64"),
        CB_LIST_APPEND   => ("i64",    "i64, i64"),
        CB_RAISE         => ("i64",    "i64, i64"),
        CB_MAKE_CELL     => ("i64",    "i64"),
        CB_GET_CELL      => ("i64",    "i64"),
        CB_SET_CELL      => ("void",   "i64, i64"),
        CB_CALL_METHOD      => ("i64",    "i64, ptr, i32, ptr, i32"),
        CB_GET_FLOAT_FIELD  => ("double", "i64, ptr, i32"),
        CB_GET_INT_FIELD    => ("i64",    "i64, ptr, i32"),
        CB_FLAT_DATA_PTR    => ("i64",    "i64"),
        CB_FLAT_LEN         => ("i64",    "i64"),
        CB_FN_TRAMPOLINE    => ("ptr",    "i64"),
        CB_CALL_BUILTIN     => ("i64",    "ptr, i32, ptr, i32"),
        CB_ASSIGN_ATTR      => ("void",   "i64, ptr, i32, i64"),
        CB_GET_TRAIT_ATTR   => ("i64",    "i64, ptr, i32, ptr, i32"),
        CB_ASSIGN_TRAIT_ATTR => ("void",  "i64, ptr, i32, ptr, i32, i64"),
        CB_COPY_ARG         => ("i64",    "i64"),
        CB_CALL_METHOD_M    => ("i64",    "i64, ptr, i32, ptr, i32, i32"),
        CB_BIND_VALUE       => ("i64",    "i32, i64"),
        CB_LET_FROM_NAME    => ("i64",    "ptr, i32, i64"),
        CB_GET_ATTR_IC      => ("i64",    "i64, ptr, i32, ptr"),
        CB_GET_FLOAT_FIELD_IC => ("double", "i64, ptr, i32, ptr"),
        CB_GET_INT_FIELD_IC => ("i64",    "i64, ptr, i32, ptr"),
        CB_ASSIGN_ATTR_IC   => ("void",   "i64, ptr, i32, i64, ptr"),
        CB_ENTER_METHOD_CTX => ("i64",    "i64"),
        CB_LEAVE_METHOD_CTX => ("void",   "i64"),
        CB_METHOD_GUARD     => ("i32",    "i64, ptr, i32, ptr, i32"),
        CB_ASSIGN_INT_FIELD_IC   => ("void", "i64, ptr, i32, i64, ptr"),
        CB_ASSIGN_FLOAT_FIELD_IC => ("void", "i64, ptr, i32, double, ptr"),
        CB_CONSTRUCT        => ("i64",    "ptr, i32, ptr, i32, i32"),
        CB_LEN              => ("i64",    "i64"),
        CB_STR_OF_INT       => ("i64",    "i64"),
        CB_CONSTRUCT_IC     => ("i64",    "ptr, ptr, i32, ptr, i32, i32"),
        CB_ITER_DROP        => ("void",   "i64"),
        CB_MAKE_STR_IC      => ("i64",    "ptr, ptr, i32"),
        CB_CALL_METHOD_IC   => ("i64",    "ptr, i64, ptr, i32, ptr, i32, i32, ptr, i32"),
        CB_ASSIGN_PATH_IC   => ("void",   "i64, ptr, i32, i32, i64"),
        CB_SET_FRESH        => ("void",   "i32"),
        CB_COPY_FRESH       => ("i64",    "i64, i32"),
        CB_BORROW_OR_COPY   => ("i64",    "i64, i32, ptr, i32, ptr"),
        CB_INST_BLOCK       => ("ptr",    "i64, ptr, ptr"),
        CB_ATTR_BLOCK       => ("ptr",    "i64, ptr, i32, ptr, ptr, ptr"),
        CB_EXPECT_RET       => ("i64",    "i64, i32, ptr, i32"),
        CB_NEW_INSTANCE     => ("i64",    "ptr, ptr, ptr, i32, ptr, ptr, i32, ptr"),
        CB_ITER_NEXT_AT     => ("i64",    "i64, i64"),
        CB_NUM_FIELD_PTR    => ("ptr",    "i64, ptr, i32, ptr, i32"),
        CB_ATTR_BLOCKS      => ("void",   "i64, i32, ptr, ptr"),
        CB_ITER_BEGIN       => ("i64",    "i64, ptr"),
        CB_ITER_BEGIN_PINNED => ("i64",   "i64, ptr, ptr, ptr"),
        CB_MAKE_SEQ_OF      => ("i64",    "i32, ptr, i32, i32, i32"),
        CB_CONSTRUCT_ARGS_BUILT => ("i64", "ptr, ptr, i32, ptr, i32, i32, i32, i32"),
        CB_INIT_SLOTS       => ("i32",    "i64, ptr, i32, i32, i32, i32, i32"),
        CB_LIST_PUSH_NUM_AT => ("void",   "ptr, i64, i64, i32"),
        CB_LIST_PUSH_AT     => ("void",   "ptr, i64, i64, i32"),
        CB_ITER_BEGIN_NUM_AT => ("i64",   "ptr, i64, i32, ptr"),
        CB_STR_CONCAT_AT    => ("i64",    "i64, ptr, i32"),
        CB_ITER_BEGIN_PINNED_AT => ("i64", "ptr, i64, ptr, ptr, ptr"),
        CB_ITER_BEGIN_AT    => ("i64",    "ptr, i64, ptr"),
        CB_OBJ_RC_SLOW      => ("void",   "ptr, i32, i32"),
        CB_OBJ_TO_HANDLE    => ("i64",    "ptr, i32"),
        CB_HANDLE_OBJ       => ("ptr",    "i64, i32"),
        CB_ALLOC_INSTANCE   => ("ptr",    "ptr, ptr, ptr, i32, ptr, ptr, i32"),
        CB_ALLOC_INSTANCE_DESC => ("ptr", "ptr, ptr, i64"),
        CB_INIT_SLOTS_AT    => ("i32",    "ptr, ptr, i32, i32, i32, i32, i32"),
        CB_OBJ_GIVE_HANDLE  => ("i64",    "ptr, i32"),
        CB_LIST_PUSH_OWNED  => ("void",   "ptr, i64, ptr"),
        CB_COPY_FOR_STORE   => ("ptr",    "ptr"),
        CB_ALLOC_LIST       => ("ptr",    "i32, i64"),
        CB_STR_CONCAT_INTO | CB_STR_CONCAT_INTO_H => ("void", "ptr, ptr, i32"),
        CB_STR_SLOT_HANDLE  => ("i64",    "ptr"),
        CB_INT_OF_TEXT      => ("i64",    "ptr, i64"),
        CB_STR_BORROW       => ("void",   "ptr, i64"),
        CB_STR_SLOT_GIVE    => ("i64",    "ptr"),
        CB_KEY_SEEDS        => ("ptr",    ""),
        CB_MAKE_DICT_OF     => ("i64",    "ptr, ptr, i32, i32"),
        CB_STR_CHAR_INTO    => ("void",   "ptr, ptr, i64"),
        CB_STR_CHAR_INTO_H  => ("void",   "ptr, i64, i64"),
        CB_STR_CHAR_AT      => ("i64",    "ptr, i64"),
        CB_SET_ADD_NUM      => ("void",   "i64, i64"),
        CB_PUSH_TEXT        => ("void",   "i64, ptr, i32"),
        CB_REASSIGN_VALUE   => ("i64",    "i64, i64"),
        CB_TAGGED_HANDLE    => ("i64",    "ptr"),
        CB_HANDLE_TAGGED    => ("void",   "i64, ptr"),
        CB_COPY_NUM_LIST    => ("ptr",    "ptr"),
        CB_EXC_PENDING      => ("i32",    ""),
        CB_ZERO_DIV         => ("void",   "i32"),
        CB_EXPECT_NUM       => ("i64",    "i64, i32"),
        CB_SUBSCRIPT_NUM    => ("i64",    "i64, i64, i32, i32"),
        CB_ITER_BEGIN_NUM   => ("i64",    "i64, i32, ptr"),
        CB_COND_BINOP       => ("i32",    "i32, i64, i64"),
        CB_IS_TYPE_IC       => ("i32",    "ptr, i64, ptr, i32"),
        CB_CALL_FAST_BUILTIN => ("i64",   "i32, ptr, i32"),
        CB_NUM_OF           => ("i64",    "i64, i32"),
        CB_STR_OF_FLOAT     => ("i64",    "double"),
        CB_GET_GLOBAL_IC    => ("i64",    "ptr, ptr, i32"),
        CB_GET_GLOBAL_NUM   => ("i64",    "ptr, ptr, i32, i32"),
        CB_CALL_METHOD_FAST => ("i64",    "i32, i64, ptr, i32, i32"),
        CB_LIST_PUSH        => ("void",   "i64, i64, i32"),
        CB_LIST_PUSH_NUM    => ("void",   "i64, i64, i32"),
        CB_STR_CONCAT       => ("i64",    "i64, ptr, i32"),
        CB_FN_TYPED_PTR     => ("ptr",    "i64, i64"),
        CB_TYPED_ERROR      => ("void",   "ptr"),
        CB_SUBSCRIPT_LIT_NUM => ("i64",   "i64, ptr, i32, i32"),
        CB_SUBSCRIPT_KEY    => ("i64",    "i64, i32, i64, i64"),
        CB_CONTAINS_KEY     => ("i32",    "i64, i32, i64, i64"),
        CB_ENUM_MEMBER_IC   => ("i64",    "ptr, ptr, i32, ptr, i32"),
        CB_EQ_ENUM_MEMBER   => ("i32",    "i64, ptr, ptr, i32, ptr, i32"),
        CB_NUM_FIELD_READ_PTR => ("ptr",  "i64, ptr, i32, ptr, i32"),
        CB_CONSTRUCT_ARGS   => ("i64",    "ptr, ptr, i32, ptr, i32, i32, i32"),
        CB_ASSIGN_ATTR_FRESH => ("void",  "i64, ptr, i32, i64, ptr"),
        CB_SET_ITEM         => ("void",   "i64, i32, i64, i64, i32, i64"),
        CB_ELEM_NUM_PTR     => ("ptr",    "i64, i32, i64, i64, i32"),
        CB_UNPACK           => ("i32",    "i64, ptr, i32, ptr, i32, ptr"),
        CB_ITER_BEGIN_ITEMS => ("i64",    "i64, i32, i32, ptr"),
        CB_SUBSCRIPT_SLICE  => ("i64",    "i64, i32, i64, i64, i64"),
        CB_SET_SLICE        => ("void",   "i64, i32, i64, i64, i64, i64"),
        CB_MAKE_SEQ         => ("i64",    "i32, ptr, i32, i32"),
        CB_RAISE_VALUE      => ("void",   "i64, ptr, i32, i32, i32"),
        CB_RAISE_AT         => ("void",   "ptr, ptr"),
        CB_CATCH_EXCEPTION  => ("i64",    ""),
        CB_EXC_MATCH        => ("i32",    "i64, ptr, i32, ptr, i32"),
        CB_CATCH_PENDING    => ("i32",    ""),
        CB_HANDLED_IS       => ("i32",    "i64"),
        CB_HANDLED_ADDR     => ("ptr",    ""),
        CB_RERAISE          => ("void",   ""),
        CB_DROP_TAGGED      => ("void",   "i64, i64"),
        CB_STR_LIT_INTO     => ("void",   "ptr, ptr, ptr, i32"),
        CB_TAGGED_OF        => ("i32",    "ptr, i32, ptr, i32, i32"),
        CB_TEXT_ALLOC       => ("ptr",    "i64"),
        CB_LIST_DESC        => ("i64",    ""),
        CB_COPY_LET_SELF    => ("ptr",    "ptr"),
        CB_LIST_PUSH_TEXT   => ("i32",    "ptr, ptr"),
        CB_LIST_LEN         => ("i64",    "ptr"),
        CB_SET_ADD_NUM_AT   => ("i32",    "ptr, i64"),
        CB_SET_ADD_TEXT_AT  => ("i32",    "ptr, ptr"),
        CB_ALLOC_COLL       => ("ptr",    "i32, i32"),
        CB_DICT_PUT_AT      => ("void",   "ptr, i32, i64, i64, i32, i64"),
        CB_COLL_FIND_AT     => ("i64",    "ptr, i32, i32, i64, i64"),
        CB_SET_ADD_AT       => ("void",   "ptr, i32, i64, i64"),
        CB_COLL_LEN_AT      => ("i64",    "ptr, i32"),
        CB_PUSH_FRAME       => ("void",   "ptr"),
        CB_END_HANDLING     => ("void",   ""),
        CB_PENDING_FLAG     => ("ptr",    ""),
        CB_CALL_METHOD_FAST_LIT => ("i64", "i32, i64, ptr, i32, i32, i32"),
        CB_CHECK_PY_ATTR    => ("i64",    "i64, ptr, i32"),
        CB_INT_OVERFLOW     => ("void",   "i32"),
        _                   => ("i64",    "i64"),
    }
}

// ── Module-level header (constant) ────────────────────────────────────────────

fn module_header() -> &'static str {
    r#"; Auto-generated by Arrow compiler — do not edit.

; ArCallbacks: 164 fields (the interpreter table: function pointers; field 129 is a data pointer; fields moved to ArRuntime are
; empty; opaque ptr, LLVM 15+)
%ArCallbacks = type { ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr }

@CB = internal global ptr null

; ArRuntime: 27 fields (the runtime table, object_memory_plan.md D-18 / 3-18: what can be served without the interpreter;
; fields 13, 14 and 22 are data pointers)
%ArRuntime = type { ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr, ptr }

@RT = internal global ptr null

; 自分に戻りうる関数の入口でエラーを確かめる回数（known_bugs.md #53）
@_rec_chk = internal global i32 0, align 4

; このスレッドの「エラーが積まれている」フラグのポインタ（実行時の表のエントリ 0・もとは field 125）。スレッドごとに最初の 1 回だけ聞く（object_memory_plan.md 3-1 の ⅱ）。
; 関数は入口で 1 度 `@_pf_get` を呼んで `%_pfv` に置き、確かめはポインタから読む（`GenCtx::pending_flag_ptr`）
@_pf = internal thread_local global ptr null, align 8

define internal ptr @_pf_get() alwaysinline {
  %t = load ptr, ptr @_pf, align 8
  %z = icmp eq ptr %t, null
  br i1 %z, label %fetch, label %have
fetch:
  %rt = load ptr, ptr @RT
  %fp = getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 0
  %f = load ptr, ptr %fp
  %n = call ptr () %f()
  store ptr %n, ptr @_pf, align 8
  ret ptr %n
have:
  ret ptr %t
}

define void @ar_init(ptr %cb) {
  store ptr %cb, ptr @CB
  ret void
}

; 実行時の表のデータのエントリ（13 タスクの数・14 `__copy__` のフラグ・22 private / protected のフラグ）のポインタ。どれもプロセスで 1 つの大域なので、
; `ar_init_runtime` が 1 度だけ表から写し、本体は表を引かずに読む（`GenCtx::load_cb_data`・object_memory_plan.md 3-22 の ⅱ）
@_rt_live_tasks = internal global ptr null, align 8
@_rt_copy_hooks = internal global ptr null, align 8
@_rt_restricted = internal global ptr null, align 8
; ボックスの確保と解放の関数（実行時のエントリ 27・28・exe の mimalloc の入口か空・object_memory_plan.md D-25・3-23 の ⅰ）。生成コードは表を通さずに
; 直接呼ぶ（`text_ops` の `@_ar_text_new` / `@_ar_text_drop`）。空なら表のエントリで作り・放す
@_rt_malloc = internal global ptr null, align 8
@_rt_free = internal global ptr null, align 8
; 組み込みの `list` の型記述子のポインタ（実行時のエントリ 29 を 1 度だけ呼んだ結果・object_memory_plan.md 3-23 の ⅴ）。生成コードが数の `list` の
; ブロックを作るときにバイト 8〜15 へ書く（`heap_ops` の `@_ar_list_new`）
@_rt_list_desc = internal global i64 0, align 8

define void @ar_init_runtime(ptr %rt) {
  store ptr %rt, ptr @RT
  %lta = getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 13
  %lt = load ptr, ptr %lta
  store ptr %lt, ptr @_rt_live_tasks, align 8
  %cha = getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 14
  %ch = load ptr, ptr %cha
  store ptr %ch, ptr @_rt_copy_hooks, align 8
  %rma = getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 22
  %rm = load ptr, ptr %rma
  store ptr %rm, ptr @_rt_restricted, align 8
  %oma = getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 27
  %om = load ptr, ptr %oma
  store ptr %om, ptr @_rt_malloc, align 8
  %ofa = getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 28
  %of = load ptr, ptr %ofa
  store ptr %of, ptr @_rt_free, align 8
  %lda = getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 29
  %ldf = load ptr, ptr %lda
  %ld = call i64 %ldf()
  store i64 %ld, ptr @_rt_list_desc, align 8
  ret void
}

; Python-compatible floor division for i64
; (the divisor is checked for 0 by the caller; -1 is handled apart because `sdiv` traps on i64::MIN / -1)
define internal i64 @_tl_idiv(i64 %a, i64 %b) {
  %m1   = icmp eq i64 %b, -1
  %bs   = select i1 %m1, i64 1, i64 %b
  %d    = sdiv i64 %a, %bs
  %r    = srem i64 %a, %bs
  %rnz  = icmp ne i64 %r, 0
  %rneg = icmp slt i64 %r, 0
  %bneg = icmp slt i64 %b, 0
  %diff = xor i1 %rneg, %bneg
  %need = and i1 %rnz, %diff
  %dadj = sub i64 %d, 1
  %q    = select i1 %need, i64 %dadj, i64 %d
  %neg  = sub i64 0, %a
  %res  = select i1 %m1, i64 %neg, i64 %q
  ret i64 %res
}

; Python-compatible modulo for i64
define internal i64 @_tl_imod(i64 %a, i64 %b) {
  %m1   = icmp eq i64 %b, -1
  %bs   = select i1 %m1, i64 1, i64 %b
  %r    = srem i64 %a, %bs
  %rnz  = icmp ne i64 %r, 0
  %rneg = icmp slt i64 %r, 0
  %bneg = icmp slt i64 %b, 0
  %diff = xor i1 %rneg, %bneg
  %need = and i1 %rnz, %diff
  %radj = add i64 %r, %b
  %res  = select i1 %need, i64 %radj, i64 %r
  ret i64 %res
}

; Python-compatible float modulo (CPython float_rem / ops::py_float_div_mod)
define internal double @_tl_fmod(double %a, double %b) {
  %m    = frem double %a, %b
  %mnz  = fcmp une double %m, 0.0
  %mneg = fcmp olt double %m, 0.0
  %bneg = fcmp olt double %b, 0.0
  %diff = xor i1 %mneg, %bneg
  %need = and i1 %mnz, %diff
  %madj = fadd double %m, %b
  %m1   = select i1 %need, double %madj, double %m
  %bb   = bitcast double %b to i64
  %bsg  = icmp slt i64 %bb, 0
  %bz   = select i1 %bsg, double 0x8000000000000000, double 0.0
  %res  = select i1 %mnz, double %m1, double %bz
  ret double %res
}

; Python-compatible float floor division (CPython _float_div_mod / ops::py_float_div_mod)
define internal double @_tl_ffloordiv(double %a, double %b) {
  %m    = frem double %a, %b
  %am   = fsub double %a, %m
  %div  = fdiv double %am, %b
  %mnz  = fcmp une double %m, 0.0
  %mneg = fcmp olt double %m, 0.0
  %bneg = fcmp olt double %b, 0.0
  %diff = xor i1 %mneg, %bneg
  %need = and i1 %mnz, %diff
  %dadj = fsub double %div, 1.0
  %d1   = select i1 %need, double %dadj, double %div
  %fl   = call double @llvm.floor.f64(double %d1)
  %frac = fsub double %d1, %fl
  %up   = fcmp ogt double %frac, 0.5
  %fl1  = fadd double %fl, 1.0
  %q1   = select i1 %up, double %fl1, double %fl
  %dnz  = fcmp une double %d1, 0.0
  %tq   = fdiv double %a, %b
  %tqb  = bitcast double %tq to i64
  %tqs  = icmp slt i64 %tqb, 0
  %qz   = select i1 %tqs, double 0x8000000000000000, double 0.0
  %res  = select i1 %dnz, double %q1, double %qz
  ret double %res
}

declare double @llvm.pow.f64(double, double)
; int の加減乗（あふれを確かめる・open_bugs.md の #22）
declare { i64, i1 } @llvm.sadd.with.overflow.i64(i64, i64)
declare { i64, i1 } @llvm.ssub.with.overflow.i64(i64, i64)
declare { i64, i1 } @llvm.smul.with.overflow.i64(i64, i64)
declare double @llvm.floor.f64(double)

; 数学の組み込み関数（`gen_math_builtin`）。CPU の命令（sqrt / fabs）か libm の呼び出しに落ちる。
; `cbrt` には intrinsic が無いので libm を直接宣言する（インタープリタの `f64::cbrt` も同じ CRT の関数）。
declare double @llvm.sqrt.f64(double)
declare double @llvm.fabs.f64(double)
declare i64 @llvm.abs.i64(i64, i1)
declare i64 @llvm.fptosi.sat.i64.f64(double)
declare double @llvm.exp.f64(double)
declare double @llvm.exp2.f64(double)
declare double @llvm.log.f64(double)
declare double @llvm.log2.f64(double)
declare double @llvm.log10.f64(double)
declare double @cbrt(double)

"#
}

/// dllexport attribute on Windows, empty on other platforms.
/// 公開の入口が状態を返す形（object_memory_plan.md 4-1 の ⅱ）の DLL が出す記号の名前（`i32` の定数 1）。exe の読み込み（`exec/modules.rs`）が
/// これの有無で `_tl` の呼び方を決める。
pub const ENTRY_STATUS_SYMBOL: &str = "ar_entry_status";

fn export_attr() -> &'static str {
    if cfg!(target_os = "windows") { "dllexport " } else { "" }
}

// ── Block context stack (for block_return / loop_yield) ───────────────────────

/// 囲んでいる `try`（speed_plan.md 2-23・VM の `TryEntry` と同じ）。
#[derive(Clone)]
struct TryCtx {
    kind: TryKind,
    /// 入ったときの `iter_scopes` / `loop_stack` / `block_stack` の長さ。エラーで抜けるときは、`try` の中で開いた反復を
    /// 閉じる。複製した `finally` の中の `break` / `block_return` は、ここより内側のループ・式を見ない（known_bugs.md #64）
    iters: usize,
    loops: usize,
    blocks: usize,
    /// 入ったときの `owned_scopes` の長さ（エラーで `except` / `finally` へ飛ぶときは、`try` の中で宣言した持っているポインタを手放す・3-9）
    owned: usize,
}

#[derive(Clone)]
enum TryKind {
    /// `try` の本体: エラーが起きたら `handler`（`except` の照合・`finally` の例外の経路）へ飛ぶ。`finally` の本体は、`return` / `break` /
    /// `continue` / `block_return` で抜けるときにも出す。
    Body { handler: String, finally: Option<std::rc::Rc<Vec<Stmt>>> },
    /// 例外の処理の中（`except` の照合と本体・`finally` の例外の経路）: 抜けるときに `CB_END_HANDLING`（known_bugs.md #63）
    Handling,
}

#[derive(Clone)]
struct BlockCtx {
    /// `try_stack` の長さ（この式を開いたとき）。`block_return` はこれより内側の `finally` を走らせる（2-23）。
    try_depth: usize,
    /// alloca holding the block's result value.
    result_al: String,
    /// 結果の領域の型区分（`->int` / `->float` でどの経路も `block_return` するなら数・ほかはハンドル・speed_plan.md 2-10）
    result_ty: Ty,
    /// label to branch to when block_return is executed.
    exit_label: String,
    /// `iter_scopes` の長さ（この式を開いたとき）。`block_return` はこれより内側の `for` のイテレータを捨てる（11-1）。
    iter_depth: usize,
    /// alloca holding the accumulated list for loop_yield (only for for/while expressions).
    list_al: Option<String>,    /// `owned_scopes` の長さ（この式を開いたとき）。`block_return` はこれより内側の持っているポインタを手放す（object_memory_plan.md 3-9）。
    owned_depth: usize,
}

/// `str` のスロットが空だったときに、スロットの値を読む前に取ったアリーナの保存点（`GenCtx::slot_miss_save`・object_memory_plan.md 3-1 の ⅴ の ⑤）。
///
/// - `save`（`String`）: 保存点のレジスタ（スロットがあった経路では 0・使うのはスロットが空だった経路だけ）
/// - `pushes`（`usize`）: 読み（`CB_GET_ATTR_IC`）で数えた積む箇所の数。保存点まで巻き戻したら数えなかったことにする
struct SlotMiss {
    save: String,
    pushes: usize,
}

/// 組み立て中の直接呼び出しの、アリーナの保存点（`GenCtx::pending_save`・native_object_access_plan.md 1-15・
/// copy_alloc_speed_plan.md 7-12）。
#[derive(Clone)]
enum CallSave {
    /// 呼び出しの前に取った保存点のレジスタ。呼んだ後は必ずここまで巻き戻す。
    Taken(String),
    /// 値を積まない関数（`pushing_fns` に無い）の呼び出しで、`let` で受ける値を実際に複製しうる経路（読むだけと分かって
    /// いない・作りたての値）の中でだけ取る保存点の領域（`alloca i64`・呼び出しごとに -1 に戻し、取ったら最小の長さ）。
    /// 呼んだ後は、取ったときだけ巻き戻す。⚠ 7-12 より前は複製しうる呼び出しで必ず取っていたので、読むだけと分かって
    /// 複製しない呼び出し（k1 の、フィールドの値を `let` で受けるメソッドへ渡す呼び出し）も毎回 `ar_arena_save` /
    /// `ar_arena_compact` を払った。
    Lazy(String),
    /// 保存点を取らない: 囲んでいるループが反復ごとに巻き戻すので、複製も呼ばれた側が積んだ値も、その反復の終わり（か次の反復の頭）で
    /// 捨てられる（`GenCtx::loop_rewinds_calls`・object_memory_plan.md 3-1 の ⅴ の ③）。複製はループの積む箇所に数える。
    Loop,
}

// ── Code generation context ───────────────────────────────────────────────────

/// 反復ごとに巻き戻すループのフラグ（[`GenCtx::loop_dirty`]）。
///
/// - `dirty`: 反復で積んだかの `i8` の領域（3-14 の ⅳ）
/// - `lazy`: 保存点を遅らせて取るループの `i64` の領域（3-14 の ⅶ）。ループに入るたびに -1 にし、本体の積む箇所の前で -1 なら保存点を
///   取って書き（`@_ar_lazy_save`）、本体で取ったほかの保存点も -1 なら書く。戻り口（見出し）はここまで巻き戻す。`None` はループに入る所で
///   保存点を取るループ（見出しが積む `CB_ITER_NEXT_AT` の `for`・条件が積む `while`）
/// - `tag`: 本体に出したフラグと領域の行の行末（` ; lmN`）。反復ごとに巻き戻さずに終わったループ（本体が積まなかった）は、
///   これらの行を消す（[`GenCtx::gen_loop_body`]）。⚠ 消さないと、-1 にしていない領域を `@_ar_lazy_save` が読む
#[derive(Clone)]
struct LoopMark {
    dirty: String,
    lazy: Option<String>,
    tag: String,
}

struct GenCtx<'a> {
    // Module-level accumulators
    str_globals: String,     // @_sN string constant definitions and @_icN inline-cache cells
    fn_defs:     String,     // all generated function bodies

    // Per-function buffers
    alloca_buf: String,      // alloca instructions (entry block only)
    code_buf:   String,      // rest of the function body
    reg:        usize,
    blk:        usize,
    terminated: bool,        // current basic block already has a terminator

    // Variable table: name → (alloca_reg, storage_Ty)
    locals: HashMap<String, (String, Ty)>,

    /// 囲んでいるループ（外側から）: `(反復の戻り口, 出口, 反復ごとに巻き戻すか)`。3 つ目は、本体が積めば戻り口（か次の反復の頭）で
    /// ループに入る前の保存点まで巻き戻すループか（`gen_loop_body`: ループの前が到達し、typed 変種でない）。直接呼び出しの
    /// 後の巻き戻しをループに任せてよいかの判定に使う（`call_impl`・object_memory_plan.md 3-1 の ⅴ の ③）。
    loop_stack: Vec<(String, String, bool)>,
    /// `loop_stack` と同じ順序の、ループの反復で積んだかのフラグの領域 `%_ldN`（`i8`・object_memory_plan.md 3-14 の ⅳ・`gen_loop_body`）と、
    /// 保存点を遅らせて取るループの場所（3-14 の ⅶ・[`LoopMark`]）。積む箇所（`note_push`）が囲んでいるループの全部のフラグを立て、
    /// 戻り口はフラグが立った反復だけ巻き戻す。巻き戻さないループは `None`。
    loop_dirty: Vec<Option<LoopMark>>,
    /// 次の `gen_loop_body` のループは、見出し（条件・取り出し）がアリーナへ積まないので保存点を遅らせて取ってよい（3-14 の ⅶ）。
    /// 呼ぶ側が立て、`gen_loop_body` が下ろす。
    loop_lazy: bool,
    /// 次の `call_cb` の積む箇所は、ループの「この反復で積んだ」のフラグを立てずに数える（3-14 の ⅷ・`call_copy_cb`）。フラグは呼ぶ側が
    /// 結果を見て立てる（[`GenCtx::note_pushed_if`]）。`call_cb` が下ろす。
    unmarked_push: bool,
    /// 囲んでいる `try`（外側から・2-23）と、`loop_stack` の各ループに入ったときの長さ。
    try_stack: Vec<TryCtx>,
    loop_try_depth: Vec<usize>,
    /// これまでに出した、文の配列の途中から抜ける経路（`return` / `break` / `continue` / `block_return`・エラーで抜ける経路）の数
    /// （例外の処理の経路の巻き戻しが使えるかを決める・[`GenCtx::begin_handler_region`]）。
    escape_sites: usize,
    /// エラーで関数から抜ける経路の行き先（いちばん外の `for` の反復の領域 → その反復を捨てて戻る区画・2-23）。経路ごとに捨てる命令を
    /// 出すと、ループの多い関数で clang の生成が変わり、k6_boundary が 4〜6% 遅くなった（同じ領域の経路は 1 つの区画に集める）。
    err_exits: Vec<(String, String)>,
    /// 今の関数が「エラーが積まれている」フラグのポインタ（`%_pfv`・入口で `@_pf_get` が返す・2-23 / object_memory_plan.md 3-1 の ⅱ）を
    /// 使うか。使うなら [`GenCtx::finish_block_cache`] / `emit_fn_blk` が本体の先頭に `%_pfv` を取る命令を置く。
    pf_used: bool,
    /// 今出しているブロックの名前（`phi` の入り口。確かめで区切ると変わる・2-23）。
    cur_blk: String,
    // Block context stack for block_return / loop_yield
    block_stack: Vec<BlockCtx>,
    /// 囲んでいる `for` のイテレータの alloca（外側から順）。ループを飛び出す `return` / `block_return` が、出ていく
    /// いちばん外のイテレータから先を捨てる（`CB_ITER_DROP`・11-1・D-12）
    iter_scopes: Vec<String>,
    /// 数のリストを写さずに直接回る（`@_ar_list_view_num`・object_memory_plan.md 3-3 の ⅱ）ことがある `for` のイテレータの alloca。
    /// 直接回ったときは [`VIEW_ITER`] を置くので、捨てる所はそれを見て `CB_ITER_DROP` を呼ばない
    view_iters: HashSet<String>,

    // Module function metadata
    module_fns: &'a HashSet<String>,
    fn_sigs:    &'a HashMap<String, FnSig>,

    // String constant deduplication
    str_consts: HashMap<Vec<u8>, String>,
    str_ctr:    usize,
    /// 属性を読む箇所ごとの IC のセル（`@_icN`）の採番（2-2）。
    ic_ctr:     usize,
    /// 組み立て中の直接呼び出しで、`let` で受ける値の複製（`copy_for_let`）の前に取ったアリーナの保存点
    /// （native_object_access_plan.md 1-15・[`CallSave`]）。呼び出しの後でここまで巻き戻し、複製を呼び出しごとに捨てる。
    /// 入れ子の呼び出しは [`Self::take_call_save`] / [`Self::finish_call_save`] で積む。
    pending_save: Option<CallSave>,
    /// `str` のスロットの読み（[`Self::emit_ref_slot_addr`]）で、スロットが空だったら読む前に保存点を取るか（`Some`）と、取った保存点
    /// （`Some(Some(..))`・[`SlotMiss`]）。`len(..)` を文字列を作らずに数える経路が立てる（object_memory_plan.md 3-1 の ⅴ の ⑤・
    /// `expr/len_of.rs`）。
    slot_miss_save: Option<Option<SlotMiss>>,
    /// 今の関数が `$len` の変種（`len_variant.rs`）で、`return e` が `len(e)` を `int` で返すか。
    len_ret: bool,
    /// 今の関数で、アリーナへ値を積みうる箇所（ハンドルを返すコールバック・`float` を返す直接呼び出し）を出した数
    /// （native_object_access_plan.md 9-1）。ループの本体の前後で比べ、増えたループだけを反復ごとに巻き戻す。
    push_sites: usize,
    /// 今の関数の本体が自分で巻き戻すか（object_memory_plan.md 3-14 の ⅱ・`self_rewind.rs`）: `int` / `float` / `bool` / `None` を返す関数は、
    /// 積む箇所の前で初めの 1 回だけ保存点を取り（領域 `%_fsr`・取っていなければ -1）、戻る前に取っていればそこまで巻き戻す。
    /// 呼ぶ側は前後で保存点を取らない（`pushing_fns` に入れない）。どの経路でも積む本体は本体を出し終えたときにやめる
    /// （`GenCtx::finish_self_rewind`）。
    self_rewind: bool,
    /// [`Self::self_rewind`] の本体で領域 `%_fsr` を使ったか（使わなければ本体を変えない）。
    sr_used: bool,
    /// 今の関数でハンドルを書き込んだローカル変数の場所（`%_al_*`・`loop_yield` の溜め先）を書いた順に記録する（9-1）。
    /// ループの本体の間に増えた分が、反復の終わりに巻き戻すときに残す値（ほかのハンドルは反復の中でしか使わない）。
    handle_store_log: Vec<String>,
    /// 今の関数で宣言したローカル変数（`let` / `mut` / `const`・`for` の変数・`loop_yield` の溜め先）の場所を、宣言した順に
    /// 記録する（speed_plan.md 2-1）。ループの本体の間に増えた分は、反復の終わりに残さない（[`Self::gen_loop_body`]）。
    declared_log: Vec<String>,
    /// ハンドルを作りうる（アリーナへ値を積みうる）モジュールの関数（native_object_access_plan.md 9-2）。`float` を返す
    /// 直接呼び出し・`_fast` は、呼ばれる側がここにあれば前後で巻き戻す（無ければ数値だけの関数で、何もしない）。
    /// `generate_llvm_module` が不動点で決めて渡す。
    pushing_fns: HashSet<String>,
    /// 生成した関数のうち、`_impl` の本体（入口の先読みを含む）でアリーナへ積む箇所を出したもの（9-2・不動点の出力）。
    fn_pushes: HashSet<String>,
    /// 戻り値を持っているポインタで返す関数（`@f_own`）のうち、本体が自分で巻き戻すもの（object_memory_plan.md 3-14 の ⅴ・不動点の入力）。
    /// ポインタで返す経路は何も残さず、ハンドルで返す経路は結果のスロットだけを残す。呼ぶ側は前後で保存点を取らず、ポインタが null のときだけ積んだと数える。
    own_rewinding_fns: HashSet<String>,
    /// この反復で [`Self::own_rewinding_fns`] と分かった関数（不動点の出力）。
    fn_own_rewinds: HashSet<String>,
    /// `raise` しうるモジュールの関数（known_bugs.md #28）。本体に `raise` があるか、ここにある関数を直接呼ぶもの。直接
    /// 呼び出しの後で、呼ばれる側がここにあれば例外が積まれているか（`CB_EXC_PENDING`）を見て、積まれていればすぐ戻る
    /// （`check_exc_after_call`）。`raise` の無い関数の呼び出しには何も足さない。`generate_llvm_module` が不動点で決めて渡す。
    /// ⚠ コールバックが積んだエラー（`raise` でないもの: 属性が無い・呼んだインタープリタの関数の例外など）はここで数えない:
    ///   以前からの決まりのとおり、積まれた後のコールバックは何もせず、入口（`eval/native.rs`）が取り出す。どのコールバックも
    ///   エラーを積みうるので、それも数えるとほとんどの関数の呼び出しに確かめが付き、コンパイル済みの区間が 8〜12% 遅くなった
    ///   （`scripts/speed_modes.ps1` の k1_step / k2_energy・2026-11-24）。
    failing_fns: HashSet<String>,
    /// 結果が必ず作りたての値（`return` が全部、積んだばかりのスロットを返す）のモジュールの関数（speed_plan.md 2-6・不動点の入力）。
    fresh_fns: HashSet<String>,
    /// この反復で `fresh_fns` と分かった関数（不動点の出力）。
    fn_returns_fresh: HashSet<String>,
    /// 今の関数の `return <値>` の数と、そのうち作りたての値を返す数。
    ret_counts: (usize, usize),
    /// 生成した関数のうち、`_impl` の本体が `raise` するか、`failing_fns` の関数を直接呼んだもの（#28・不動点の出力）。
    fn_fails: HashSet<String>,
    /// これまでに出した `raise` と直接呼び出しの後の確かめの数（`fn_fails` を決める）。
    fail_sites: usize,
    /// エラーで戻るのが **int のあふれ（`OverflowError`）だけ**のモジュールの関数（speed_plan.md 3-15・不動点の入力。`failing_fns` に
    /// あるものは除いて読む）。あふれの外れ側は必ずエラーのフラグ（`-2` / `float` は `0.0`・[`GenCtx::emit_exception_return`]）を返して
    /// すぐ戻るので、直接呼んだ側は戻り値がフラグのときだけ `CB_EXC_PENDING` で確かめる（`check_exc_after_call`）。
    /// ⚠ 以前（open_bugs.md の #22 から）はあふれうる関数も `failing_fns` に入れ、呼ぶたびにコールバックで確かめていた（コンパイル済みの
    ///   k1 が 1.10〜1.13 倍）。#22 より前は確かめていなかったので、呼ばれた側のコールバックが積んだエラー（戻り値はフラグでない）を
    ///   見つける時は #22 より前と同じ（`failing_fns` の注意のとおり、入口が取り出す）。
    overflow_fns: HashSet<String>,
    /// この反復で `overflow_fns` と分かった関数（不動点の出力）と、あふれの外れ側・フラグを見る確かめの数（`fn_overflows` を決める）。
    fn_overflows: HashSet<String>,
    overflow_sites: usize,
    /// 作りたての、数・文字列・真偽値だけのリスト・タプルのハンドル（列のリテラル・speed_plan.md 2-26）: 束縛しても写さず、フリーズするオブジェクトも
    /// 無いので、束縛のコールバックを呼ばない。
    plain_seqs: HashSet<String>,
    /// これまでに出した、エラーを積みうる呼び出し（コールバックと、`cb_fns` の関数の直接呼び出し）の数（known_bugs.md #53）。
    cb_sites: usize,
    /// 今のループの条件を出す前の `cb_sites`（`while` が `gen_loop_body` へ渡す）。
    loop_cb_from: Option<usize>,
    /// エラーを積みうるコールバックを（呼んだ先も含めて）持つモジュールの関数（#53・不動点の入力）と、この反復で分かったもの（出力）。
    cb_fns: HashSet<String>,
    fn_has_cb: HashSet<String>,
    /// 直接の呼び出しで自分に戻りうる `cb_fns` の関数（#53・不動点の入力）: 入口でエラーが積まれていないかを見る。
    rec_fns: HashSet<String>,
    /// 今の反復で出した直接の呼び出し（呼ぶ側 → 呼ばれる側）と、今の関数の名前（`_fast` は [`fast_fail_key`]）。
    fn_calls: HashMap<String, HashSet<String>>,
    cur_fn: String,
    /// 今の関数の、ソースの名前（メソッドならメソッドの名前・持ち上げた入れ子の `fn` ならその名前）。`raise` の箇所の関数の名前
    /// （VM の枠と同じ・object_memory_plan.md 3-20 の ⅷ）。
    cur_src_fn: String,
    /// 今の文の位置（`Stmt::position`）と、いちばん内側の呼び出しの位置（`Expr::Call` の `span`）。例外がこのフレームを伝わるとき、
    /// エラースタックへ足す枠の位置（[`GenCtx::push_frame_at`]・object_memory_plan.md 4-2 の ⅰ）。演算のエラーは文の位置、呼んだ関数の
    /// 失敗は呼び出しの位置（VM の枠と同じ）。
    cur_stmt_span: Option<crate::token::Span>,
    cur_call_span: Option<crate::token::Span>,
    /// 枠の箇所の定数（`(関数の名前, 行, 列)` → `@_fsN`・同じ箇所は 1 つ）。
    frame_sites: HashMap<(String, usize, usize), String>,
    /// モジュールの最上位で束縛される名前（関数・クラス・変数・import・5-2）。組み込み関数を隠しうるのは
    /// これとローカルだけ（1-7 以降、生成コードはモジュール自身の大域で走る）。
    top_names: HashSet<String>,
    /// モジュールの最上位の変数（`let` / `const` / `mut`）の名前（数の大域をボックスなしで読む・speed_plan.md 2-14）。
    top_vars: HashSet<String>,
    /// 名前つき引数・既定値をそろえられる関数・メソッドの仮引数（2-12・`call_args`）。
    plain_fns: HashMap<String, &'a [Param]>,
    plain_methods: HashMap<String, &'a [Param]>,
    /// trait の実装と演算子のメソッドの表（2-16）。
    dispatch: std::rc::Rc<expr::dispatch::DispatchTables>,
    /// 関数ごとの、持ち上げた入れ子の `fn` の呼び出し（2-24・`lift.rs`）。
    lifted_calls: std::rc::Rc<lift::LiftedCalls>,
    /// 今出している関数のシンボル（どの変種でも・`lifted_calls` を引く鍵）。
    lift_fn: String,
    /// trait / protocol の仮引数を具体化した変種を呼ぶ呼び出し（object_memory_plan.md 3-4 の ⅰ・`spec.rs`）:
    /// (呼ぶ関数のシンボル, `func` の式のポインタ) → 変種のシンボル。
    spec_calls: std::rc::Rc<HashMap<(String, usize), String>>,
    /// 呼ぶ側でタグを分けて具体化した変種を呼ぶ呼び出し（object_memory_plan.md 3-27 の ⅸ・`spec.rs` の `SpecPlan::dispatch`）
    spec_dispatch: std::rc::Rc<HashMap<(String, usize), spec::Dispatch>>,
    /// 引数の評価（`gen_addr_call_args`）が評価せずに `0` を置く引数の式のポインタ（0 は無し・タグで分ける呼び出しのタグ付きのローカル・3-27 の ⅸ）
    deferred_arg: usize,
    /// タグで分けた呼び出し（3-27 の ⅸ）が、クラスの変種のブロックも受け取る仮引数へ渡すブロック: (引数の位置, 型記述子で確かめたブロックのポインタ)。
    /// [`GenCtx::arg_blk_operands`] が、変数を読んだばかりの値の代わりに使う
    dispatch_blk: Option<(usize, String)>,

    // Class field type information for type-specialised field reads.
    // class_name → field_name → Ty (Int | Float only; Handle fields are excluded)
    class_fields: &'a HashMap<String, HashMap<String, Ty>>,
    // Ordered typed field list per class (declaration order, same slice used for _fast ABI).
    class_fields_ord: &'a HashMap<String, Vec<(String, Ty)>>,
    // All instance fields for every non-template class: class_name → [(field_name, type_ann)].
    // Used by collect_flat_leaves for recursive SWD class detection.
    all_class_fields: &'a HashMap<String, Vec<(String, String)>>,
    // Owning class of the method currently being compiled (None for top-level fns).
    current_class: Option<String>,
    // param_name → class_name for parameters whose types are known class instances.
    param_classes: HashMap<String, String>,
    // 注釈が `int` / `float` の仮引数の名前 → 注釈（`x is T` を畳む・object_memory_plan.md 3-4 の ⅴ・[`GenCtx::set_param_types`]）
    param_scalars: HashMap<String, &'static str>,
    // Return type of the function currently being compiled.
    // Float-returning _impl functions use "double" ABI (no boxing/unboxing).
    current_fn_ret: Ty,
    // Functions that have a _fast variant (pure class params → scalar ABI).
    fast_fns: &'a HashSet<String>,
    // Pre-read field locals: dotted path (e.g. "item.v", "item.start.x") → (alloca_ptr, Ty).
    // Populated at flat-list loop body entry; gen_expr uses this for zero-callback field reads.
    preread_fields: HashMap<String, (String, Ty)>,
    // 名前ごとの可変性（VM の `arg_is_mutable` と同じ表・`vm::compiler::binding_mutability`）。
    // 値渡しの複製の要否（D-8・1-5）を決める。関数を出力するたびに作り直す。
    binding_mut: HashMap<String, bool>,
    /// 作りたての値を新しいスロットに積んで返すコールバック（生成・演算・リスト / タプル / 辞書の生成）の結果のレジスタ。
    /// `let` / `mut` の束縛がこれなら `ar_bind_value` に `BindCopy::FRESH_BIT` を付ける（共有していなければ複製しない・12-1）。
    /// ⚠ メソッド・関数の呼び出しの結果は入れない（ネイティブの呼ばれた側が引数のハンドルをそのまま返しうる）
    fresh_regs: HashSet<String>,
    /// `fresh_regs` のうち、クラスの生成（`C(..)`）の結果のレジスタ（object_memory_plan.md 3-1 の ⅳ の ①）。`xs.append(..)`・
    /// 生成の引数に渡すとき、コールバックへ「生成の結果」と知らせる（入れ子の値まで共有していなければ格納の走査を省く）。
    built_regs: HashSet<String>,
    /// `built_regs` のうち、生成コードがポインタへ書いて作った結果のレジスタ → (ブロックのポインタのレジスタ〔従来の経路を通ったら null〕, クラス)
    /// （3-1 の ⅳ の ②）。外の生成のポインタのスロットへ、子のブロックをコールバックなしで移すのに使う。
    built_blocks: HashMap<String, (String, String)>,
    /// アリーナに積まずに作った生成の結果（object_memory_plan.md 3-10 の ⅰ・`owned.rs` の [`GenCtx::settle_owned`]）: 結果のレジスタ →
    /// (ブロックのポインタのレジスタ〔従来の経路を通ったら null〕, ポインタを持つ一時領域 `%_owN`)。ポインタが null でなければ値はポインタだけが持ち、
    /// 結果のレジスタは 0（ハンドルではない）。外の生成がスロットへ移すか、`settle_owned` でアリーナへ移してから使う。
    owned_built: HashMap<String, (String, String)>,
    /// 生成の引数の `str` を領域へ作った値（object_memory_plan.md 3-14 の ⅲ・`expr/calls.rs` の [`GenCtx::str_construct_arg`]）: 引数のレジスタ
    /// （ボックスのポインタを整数にしたもの・ハンドルではない）→ 一時の `str` の領域 `%_osN`。生成がスロットへ移すか、`settle_owned` でアリーナへ移してから使う。
    str_built: HashMap<String, String>,
    /// 外の生成が、スロットへ移すつもりで評価する子の生成の呼び出し（呼び出しの `func` の式のポインタ・3-10 の ⅰ）。子の `gen_call` が取り出し、
    /// 当てはまればアリーナに積まずに作る。
    owned_build_for: HashSet<usize>,
    /// この関数でポインタで持てるローカル → 初期化式の呼び出しの `func` の式のポインタ（object_memory_plan.md 3-10 の ⅱ・
    /// `owned_locals.rs` の [`GenCtx::addr_local_candidates`]。関数を出し始める所で決める）。
    addr_local_cands: HashMap<String, (usize, bool)>,
    /// この関数でカーソルとしてポインタで持つ `mut` のローカル → クラス（object_memory_plan.md 3-24 の ⅻ・`cursor_locals.rs` の
    /// [`GenCtx::cursor_local_candidates`]。関数を出し始める所で決める）。
    cursor_cands: HashMap<String, String>,
    /// この関数でフィールドの値をポインタで持つ `let` のローカル → 候補（object_memory_plan.md 3-24 の ⅹⅲ・`field_views.rs` の
    /// [`GenCtx::field_view_candidates`]。関数を出し始める所で決める）。
    view_cands: HashMap<String, field_views::ViewCand>,
    /// ポインタで持つことにした `str` の束縛（`let lb = b.label`・宣言を出した所で入れる・`field_views::StrView`）。
    str_views: HashMap<String, field_views::StrView>,
    /// タグ付きのスロットの値を 16 バイトで持つ `let` のローカル（宣言の後・3-27 の ⅲ・`tagged_views.rs`）
    tagged_views: HashMap<String, tagged_views::TaggedView>,
    /// ポインタで持つことにしたローカル（宣言を出した所で入れる・`owned_locals::AddrLocal`）。
    addr_locals: HashMap<String, owned_locals::AddrLocal>,
    /// この関数でポインタで持てる数の `list` のローカル → (初期化式のポインタ, 要素の型)（object_memory_plan.md 3-11 の ⅰ・`owned_lists.rs`）。
    addr_list_cands: HashMap<String, (usize, Ty, Option<String>)>,
    /// この関数でポインタで持てる `dict` / `set` のローカル → 初期化式のポインタと、作った名前（3-27 の ⅴ・`owned_dicts.rs`）
    owned_dict_cands: HashMap<String, (usize, bool)>,
    owned_dicts: HashMap<String, owned_dicts::OwnedDict>,
    /// この関数で要素ごとの変数で持てる数の `tuple` → (ローカルなら初期化式のポインタ・仮引数なら 0, 要素の型区分) と、持った名前（3-27 の ⅵ・`tuple_locals.rs`）
    tuple_local_cands: HashMap<String, (usize, Vec<Ty>)>,
    tuple_locals: HashMap<String, tuple_locals::TupleLocal>,
    /// この関数で中身をポインタで読む `bytes` の `let` の名前と、写した名前（3-27 の ⅵ・`bytes_views.rs`）
    bytes_view_cands: HashSet<String>,
    bytes_views: HashMap<String, bytes_views::BytesView>,
    /// この関数で呼び先へ直接呼ぶ関数・クラス・バインドメソッドの `let` → 右辺のポインタ、typed 変種のポインタを覚える関数の値の `let`、
    /// 束縛した名前 → 呼び先の式（3-27 の ⅶ・`fn_aliases.rs`）。呼び先の式はモジュールを出し終えるまで `fn_alias_keep` が持つ
    fn_alias_cands: HashMap<String, usize>,
    fn_cached_lets: HashSet<String>,
    fn_aliases: HashMap<String, std::rc::Rc<Expr>>,
    fn_alias_keep: Vec<std::rc::Rc<Expr>>,
    /// ポインタで持つ `str` のローカルの候補（3-13 の ⅰ・`str_locals.rs`）と、作った領域（名前 → `%_osN`）
    str_local_cands: HashSet<String>,
    str_slots: HashMap<String, String>,
    /// ブロックのポインタを持てる `dict` の名前の候補と、ポインタを持った名前（3-3 の ⅳ・`dict_inline.rs`）
    dict_addr_cands: HashSet<String>,
    dict_addr_uses: HashMap<String, (bool, bool)>,
    dict_addrs: HashMap<String, dict_inline::DictAddr>,
    /// 文字を回るループの変数（3-13 の ⅳ・`str_views.rs`）: 名前 → (文字の先頭のポインタの領域, バイトの長さの領域)
    char_views: HashMap<String, (String, String)>,
    /// `str` を呼ぶ側の領域へ書く自由関数（3-13 の ⅲ・`str_returns.rs`）・今の本体がその `@f_str` か・次の直接呼び出しに渡す領域
    str_ret_fns: HashSet<String>,
    str_ret: bool,
    str_call_slot: Option<(String, String)>,
    /// 数の `tuple` を呼ぶ側の領域へ書く自由関数 → 要素の型区分（3-27 の ⅹ・`tup_returns.rs`）・今の本体がその `@f_tup` なら要素の型区分・
    /// 次の直接呼び出しに渡す領域（シンボル, 領域）
    tup_ret_fns: HashMap<String, Vec<Ty>>,
    tup_ret: Option<Vec<Ty>>,
    tup_call_out: Option<(String, String)>,
    /// ポインタで持つことにした数の `list`（宣言を出した所で入れる）。
    addr_lists: HashMap<String, owned_lists::AddrList>,
    /// 生成の引数へポインタで渡す、ポインタで持つ `list` のローカルのブロックのポインタのレジスタ（3-7 の ③・`GenCtx::spill_args_by_addr`）→ その `list`。
    /// `ptr` のレジスタなので、ハンドルとして使う所（`spill_args`）はハンドルへ直す。
    addr_list_vals: HashMap<String, owned_lists::AddrList>,
    /// ポインタで受け取る仮引数のうち、本体が `p.c.f` を読むもの（3-10 の ⅵ）→ (入口で得たブロックのポインタ〔空のことがある〕, 仮引数のハンドル
    /// `%_h{i}`〔ポインタがあれば 0 でありうる〕, クラス)。入れ子の読みは親のブロックのスロットから子のポインタを読み、ほかの形で `p` を読む所はハンドルにする。
    /// ⚠ クラスは `param_classes` から引かない（数のフィールドを持たないクラスの仮引数は載らない）。
    addr_param_blocks: HashMap<String, (String, String, String)>,
    /// `addr_param_blocks` のうち `mut` の仮引数（3-10 の ⅶ・読み書きのたびにエラーのフラグを見る・子のポインタを覚えない）。
    mut_param_blocks: HashSet<String>,
    /// ポインタで受け取る `mut` 仮引数（3-10 の ⅶ）: (関数のシンボル, 位置)。呼ぶ側は `mut` のポインタで持つローカルを写さずに渡す。
    mut_addr_params: HashSet<(String, usize)>,
    /// ポインタで持つローカルの、本体が `p.c.f` で読む子のスロット `c` の配列（3-10 の ⅵ・宣言の所で子のポインタの領域を空にする）。
    addr_local_children: HashMap<String, Vec<String>>,
    /// 子のポインタの領域（3-10 の ⅵ）: (ポインタで持つローカルか仮引数の名前, 子のスロット) → `alloca ptr`（入口で空）。
    child_block_slots: HashMap<(String, String), String>,
    /// `__freeze__` を持ちうるこのモジュールのクラス（本体か、基のトレイトが持つ。基がこのモジュールのトレイトでなければ持ちうるとする）。
    /// `let` の束縛はフックを呼ぶので、ポインタで持たない（3-10 の ⅱ）。
    freeze_hook_classes: HashSet<String>,
    /// ポインタで受け取る `let` 仮引数（object_memory_plan.md 3-10 の ⅲ・`owned_locals.rs` の [`GenCtx::addr_param_class`]）: 関数のシンボル →
    /// 仮引数ごとに、ポインタで受け取るならそのクラス。どれかをポインタで受け取る関数は `_pre` を持ち、追加の仮引数の最後に、ポインタで受け取る
    /// 仮引数ごとの `ptr %_bpa{i}`（呼ぶ側の持っているポインタ・借りたポインタ。無ければ空）を並べる。
    addr_params: HashMap<String, Vec<Option<String>>>,
    /// 戻り値を持っているポインタで返す自由関数とメソッド（object_memory_plan.md 3-10 の ⅳ・ⅻ・`owned_returns.rs`）: シンボル →
    /// 戻り値のクラス。本体は `@{f}_own`（`{ ptr, i64 }` を返す）で、`_impl` / `_pre` はハンドルにする包み。
    owned_ret_fns: HashMap<String, String>,
    /// 今出している本体が `@{f}_own` なら、その戻り値のクラス（`ret_handle` が (null, ハンドル) を返し、`return C(..)` がポインタを返す）。
    own_ret: Option<String>,
    /// 次の直接呼び出し `call_impl` がこのシンボルなら `@{sym}_own` を呼び、結果を生成と同じ形（`owned_built`）で返す（フラグを付けたメソッドの
    /// 呼び出し・3-10 の ⅻ）。
    own_call: Option<String>,
    /// 次の `emit_direct_method_call_typed` がポインタで受け取る仮引数へ渡すポインタ（引数の位置ごと・3-10 の ⅻ・`gen_addr_method_call`）。渡す引数は
    /// 写さない（`let` の変数・作りたての値）。
    method_arg_blocks: Option<Vec<Option<String>>>,
    /// `__copy__` を持つこのモジュールのクラス（3-1 の ⅳ の ②: その値は束縛で `__copy__` を呼びうるので、ポインタのスロットへ移さない）。
    copy_hook_classes: HashSet<String>,
    /// 書くために借りている者がいないと確かめ済みのブロックのポインタのレジスタ（`@_ar_list_get_obj` が取った要素・3-12）。読みの確かめを省く。
    read_checked_blocks: HashSet<String>,
    /// 作りたてのインスタンスが誰とも何も共有していないと言えるこのモジュールのクラス（3-11 の ⅵ）: 継承が無く、フィールドの既定値が
    /// どれも数・文字列などのリテラル（実行時の `AutoInitPlan::fresh_unshared` と同じ答え・ポインタで作る生成は合成した `__init__` の直接格納の
    /// クラスだけ）。その作りたての値は写さずに `list[C]` の配列へ書いてよい（`@_ar_list_push_obj`）。
    fresh_unshared_classes: HashSet<String>,
    /// 数と言える出どころのハンドルのレジスタ → 型区分（speed_plan.md 2-10・`num.rs`）。
    known_num: HashMap<String, Ty>,
    /// 必ず数を持つハンドルのローカル変数（`for` の変数など）→ 型区分（同上）。
    sound_locals: HashMap<String, Ty>,
    // `let fixed_list[ClassName]` params that can use the flat GEP iteration path.
    flat_list_params: HashMap<String, FlatListInfo>,
    // `function[...]->R` typed params: param_name → alloca ptr holding the trampoline fn ptr.
    // Populated at function entry; used by gen_call to avoid the ArCallbacks GEP chain.
    fn_param_trampolines: HashMap<String, String>,
    // そのうち `let` の仮引数（束縛し直せない・object_memory_plan.md 3-21 の ⅱ）。関数の値の typed 変種のポインタを呼び出しの間覚えてよい
    let_fn_params: HashSet<String>,
    // (`let` の関数の仮引数, 形) → (取ったかのフラグ `i8` の領域, ポインタの領域)（入口の alloca・`gen_fn_value_call` が初めの呼び出しで取る）
    fn_typed_ptr_cache: HashMap<(String, i64), (String, String)>,

    // ── Typed ABI (`{name}_typed`) emission mode ──────────────────────────────
    // typed_mode: emitting a typed entry (raw-value ABI, ErrSlot error path, no CB).
    // typed_failed: set when the body needed any ArCallbacks call (→ discard variant).
    typed_mode: bool,
    typed_failed: bool,
    // Symbols currently assumed to have a _typed variant (fixpoint set).
    typed_ok: HashSet<String>,
    // symbol → (param Tys, ret Ty) for typed candidates (Int/Float only).
    typed_sigs: HashMap<String, (Vec<Ty>, Ty)>,

    // ── AST 型解決層の注釈（#16 段階(c)） ─────────────────────────────────────
    // 型検査が node-id 索引で焼いた解決型テーブル。`field_ty` などの自前型再導出を
    // これに置き換えていく。
    annotations: &'a AstAnnotations,
    // ── ローカルの slot 索引（#11 R2-a′） ────────────────────────────────────
    // `Resolution::Local(slot)` から**リゾルバの割り当てを収穫**した表。
    // codegen が自前で採番し直すことはせず、AST に書かれた slot をそのまま権威とする。
    // `locals`（名前引き）は残す: リゾルバが解決を諦めた関数と、codegen が作る
    // 合成ローカル（preread の `%_prf_*`・flat-list 反復の一時変数など）は slot を持たない。
    name_to_slot: HashMap<String, u16>,
    locals_by_slot: Vec<Option<(String, Ty)>>,
    /// slot 索引で解決したローカル読みの件数（診断用・`AR_ANNOT_DIFF=1`）。
    slot_reads: usize,
    // ── `_fast` 変種の生成状態（#11 R2-c の調査で見つかった不具合の対策）──
    // `_fast` ABI はクラス型パラメータを**フィールド単位のスカラ**へ平坦化するので、
    // 本体がそのパラメータを**値そのもの**として要求すると表現できない。
    // 事前判定は誤って正当なケース（呼び先も `_fast` なので平坦なまま転送できる
    // `a.potential(b)` など）まで潰してしまったため、`typed_failed` と同じく
    // **生成中に検出して変種を破棄する**方式にした。
    /// `_fast` 変種を生成中か。
    fast_mode: bool,
    /// `_fast` 生成中に平坦化済みパラメータの値そのものが要求された（＝変種を破棄する）。
    fast_failed: bool,
    /// このパラメータ名は `_fast` で平坦化されている（値としての読みは表現不能）。
    fast_flattened: HashSet<String>,
    /// 破棄した `_fast` 変種のシンボル（呼び出し側が選ばないようにする）。
    discarded_fast: HashSet<String>,
    // 属性アクセスの型解決について、自前導出と注釈の一致状況（段階 c-2 の検証用）。
    attr_stats: AttrResolutionStats,
    // `Ty::Handle` へ落ちた式のうち注釈が具象型を持つものの内訳（段階 c-2 の検証用）。
    expr_stats: HandleFallbackStats,
    // 識別子読みが型を落としている件数の内訳（#15b の消費者判定用）。
    ident_stats: IdentHandleStats,
    /// モジュールのクラスのうち raw レイアウトを持つもの（宣言から静的に求めたレイアウト・copy_alloc_speed_plan.md 8-3・D-13 ②）。
    /// 数値のフィールドをポインタから直接読むときの位置と幅はここから取る。
    raw_classes: HashMap<String, crate::interpreter::value::StaticRawClass>,
    /// モジュールのクラスのうちスロットのレイアウトを静的に決めたもの（raw レイアウトを持たないクラス・object_memory_plan.md 3-1 の ⅰ）。
    /// 数・子のインスタンスのスロットをポインタから直接読み書きする位置はここから取る。
    slot_classes: HashMap<String, crate::interpreter::value::StaticSlotClass>,
    /// クラスごとの表（`DirectClassDesc`）を出した大域の名前。最初に使う所で 1 回だけ出す。
    direct_descs: HashMap<String, String>,
    /// DLL に型記述子（`ClassDesc` と同じレイアウト・`@_cdN` の N は並びの位置）を出すモジュールのクラス（object_memory_plan.md 3-19 の ⅲ・
    /// [`class_descs::module_class_descs`]）。
    class_descs: std::rc::Rc<Vec<(String, class_descs::DllDesc)>>,
    /// モジュールの最上位の文が束縛する名前（`type_check::names::collect_toplevel_bindings`）。`except E` の `E` を組み込みの型記述子で
    /// 指してよいか（モジュールが定義し直していないか）を決める（object_memory_plan.md 3-20 の ⅴ・[`GenCtx::except_entry`]）。
    toplevel_names: std::rc::Rc<HashSet<String>>,
    /// ポインタを覚えているローカル変数（copy_alloc_speed_plan.md 8-5）: 変数の領域（`%_al_x`）→（ポインタの領域 `%_ip_x`・
    /// 確かめたクラス）。関数ごとに作り直し、関数を出力するときに「変数へ書いたらポインタを捨てる」命令を差し込む
    /// （[`GenCtx::finish_block_cache`]）。
    ip_vars: HashMap<String, (String, String)>,
    /// ポインタを覚えている入れ子のレシーバ（copy_alloc_speed_plan.md 7-13）:（親の変数の領域 `%_al_x`, 属性）→（ポインタの領域
    /// `%_apN`・確かめた子のクラス）。`a.b.x` の `a.b` のポインタを `CB_ATTR_BLOCK` で 1 回だけ取る。捨てる規則は `ip_vars` と
    /// 同じ（変数へ書いたとき・ポインタを取るコールバックのほかの呼び出しの後・[`GenCtx::finish_block_cache`]）。
    ap_vars: HashMap<(String, String), (String, String)>,
    /// raw レイアウトでないクラスの数値のフィールドのスロットのポインタを覚えた領域（speed_plan.md 2-5・(変数の領域, フィールド, 書き込みか)
    /// → `%_fpN`）。捨てる規則は `ap_vars` と同じ（[`GenCtx::finish_block_cache`]）。
    fp_vars: HashMap<(String, String, bool), String>,
    /// raw レイアウトでないクラスの、public の数値（`int` / `float`）のフィールド（(クラス, フィールド) → (種類, `mut` か)）。
    slot_fields: std::rc::Rc<HashMap<(String, String), (Ty, bool)>>,
    /// 今の関数が `__init__`（`self` の数値のフィールドはまだ無いので、スロットのポインタを取らない）。
    in_init: bool,
    /// trait で宣言したフィールドを修飾した名前 `x::T.f` でポインタへ書いている間の `T`（object_memory_plan.md 3-24 の ⅹ・
    /// [`GenCtx::gen_trait_field_store`]）。直接の経路から外れた書き込み（[`GenCtx::emit_attr_assign`]）が、修飾しない名前の IC の
    /// 代わりに今までの `CB_ASSIGN_TRAIT_ATTR` を呼ぶ（エラーの文面を保つ）。
    trait_fallback: Option<String>,
    /// ポインタで呼ぶ変種（`@X_blk`）の候補の配列（copy_alloc_speed_plan.md 7-14・[`blk_sig_of`]）。
    blk_sigs: HashMap<String, BlkSig>,
    /// ポインタで呼ぶ変種があると見込んでいる関数（呼ぶ側はこれを見て `@X_blk` を呼ぶ）。生成してみて作れなかった関数は
    /// `blk_evicted` に入れ、`generate_llvm_module` が外して作り直す（集合は減る一方なので止まる）。
    blk_ok: HashSet<String>,
    blk_evicted: HashSet<String>,
    /// ポインタで呼ぶ変種を生成中か（コールバックを使ったら `blk_failed`）・`mut self` のポインタを受けた仮引数のレジスタ。
    blk_mode: bool,
    blk_failed: bool,
    blk_self: Option<String>,
    /// `blk_self` が書けるポインタか（`mut self` の [`BlkOp::Ptr`]。スロットを持つクラスの `let self`〔[`BlkOp::Ref`]〕は読むだけ）
    blk_self_mut: bool,
    /// ポインタで呼ぶ変種ごとの、呼ぶ側が確かめておく子（前の反復で見つけたもの・[`BlkChildReq`]・3-1 の ⅵ の ④）。
    /// `generate_llvm_module` の不動点で増やす（増える一方なので止まる）
    blk_reqs: HashMap<String, Vec<BlkChildReq>>,
    /// この反復で作れたポインタで呼ぶ変種の、本体がたどった子（[`Self::blk_reqs`] の次の値）
    blk_reqs_found: HashMap<String, Vec<BlkChildReq>>,
    /// 生成中のポインタで呼ぶ変種の本体がたどった子
    blk_cur_reqs: Vec<BlkChildReq>,
    /// 次の `gen_loop_body` のループの見出しが `CB_ITER_NEXT_AT` で読む保存点の場所（copy_alloc_speed_plan.md 7-15）。
    /// `for` の見出しを出す側が入れ、`gen_loop_body` が取り出す。反復の終わりに残す値が無ければ、巻き戻しは見出しへまとめる。
    loop_fuse_slot: Option<String>,
    /// 値を使わない呼び出し（式の文）の `func` の式（copy_alloc_speed_plan.md 7-17）。その呼び出しの低速パスは、結果を残さずに
    /// 巻き戻せる（`begin_fallback_region`）。式の文を出す間だけ入れる。⚠ ポインタはノードの同一性にだけ使い、読まない。
    discarded_func: Option<*const Expr>,
    /// 試験用のフラグ（object_memory_plan.md 3-9・`owned::owned_test_from_env`）: `let` / `mut` のオブジェクトを持っているポインタでも持つ。
    owned_test: bool,
    /// 持っているポインタを入れたローカルの領域（宣言の順・文の配列の終わりで外す・`owned.rs`）。
    owned_scopes: Vec<owned::OwnedSlot>,
    /// `loop_stack` の各ループの本体に入ったときの `owned_scopes` の長さ（`break` / `continue` はそれより内側を手放す）。
    loop_owned_depth: Vec<usize>,
    /// ポインタを受け取る変種（`@X_pre`）の並び（copy_alloc_speed_plan.md 7-19）: `mut self` のメソッド →（属性, 子のクラス）の
    /// 並び。前の反復の生成で、本体が `self.属性` のポインタを覚えた領域（`ap_vars`）から決める（`pre_found`）。呼ぶ側
    /// （同じクラスの `self.m(..)`）は覚えているポインタをこの配列で渡し、呼ばれる側は領域をその値で始める。
    pre_lists: HashMap<String, Vec<(String, String)>>,
    /// この反復の生成で見つけた並び（[`Self::pre_lists`] の次の反復の値）。
    pre_found: HashMap<String, Vec<(String, String)>>,
    /// ブロックも受け取る仮引数（object_memory_plan.md 3-24 の ⅲ）: 関数のシンボル → 仮引数ごとに、受け取るならそのクラス。レシーバ（`self`）と
    /// ポインタで受け取る仮引数（[`Self::addr_params`]）を除く、このモジュールのブロックを読めるクラスの仮引数のうち、前の反復の生成で本体が
    /// 変数のブロックの領域（`%_ip_x`）を持ったもの（[`Self::arg_blk_found`]）。`_pre` の追加の仮引数の最後に `ptr %_bpb{i}`（呼ぶ側が表で
    /// 確かめた、渡したハンドルのブロック・無ければ空）を並べ、本体は領域をそれで始める（入口で `CB_INST_BLOCK` を呼ばない）。
    /// ハンドルは今までどおり渡す（[`Self::addr_params`] と違い 0 にならない）。
    arg_blk_params: HashMap<String, Vec<Option<String>>>,
    /// この反復の生成で見つけた、ブロックも受け取る仮引数（[`Self::arg_blk_params`] の次の反復の値）。
    arg_blk_found: HashMap<String, Vec<Option<String>>>,
    /// レシーバ（`self`）のブロックを受け取る変種（`@X_pre(.., ptr %_bps, ..)`）を持つメソッド（object_memory_plan.md 3-1 の ⅱ）:
    /// クラスのブロックを読める（[`GenCtx::block_readable_class`]）メソッドで、ジェネレータでないもの。呼ぶ側は確かめたレシーバのブロック
    /// （無ければ空）を渡し、呼ばれる側は入口で取り直さない。
    self_block_fns: HashSet<String>,
    /// `self` をフィールドの読み書きとレシーバにしか使わないメソッド（`pinned::pinned_safe_methods`・3-1 の ⅱ の ⑤）。ループ変数を
    /// ピン留めのスロットで持つループ（`stmt.rs` の `pinned_loop_class`）は、レシーバにするコンパイル済みのメソッドがここにあること。
    pinned_safe: std::rc::Rc<HashSet<String>>,
    /// `self` のハンドルが 0 でありうる `let self` のメソッド（object_memory_plan.md 3-24 の ⅹⅵ・`self_zero.rs`）: 呼ぶ側は `mut` のレシーバを
    /// ポインタのまま写した（`CB_COPY_LET_SELF`）とき、コピーをアリーナへ移さずに、ハンドル 0 とコピーのブロック（`%_bps`）を渡し、呼んだ後でコピーを
    /// 放す。呼ばれる側の外れたときの経路は、ハンドルが 0 ならブロックからハンドルを作る。候補から始め、本体が `self` のハンドルをコールバックの
    /// 引数のほかに使ったもの（[`Self::zero_self_evicted`]）を外して作り直す（集合は減る一方なので止まる）。
    zero_self_fns: HashSet<String>,
    /// この反復の生成で [`Self::zero_self_fns`] から外すと分かったメソッド。
    zero_self_evicted: HashSet<String>,
    /// 生成中の本体が [`Self::zero_self_fns`] のメソッドの `_pre` か（`self` のハンドルが 0 ならブロックは `%_bps`）。
    self_zero: bool,
    /// [`Self::self_zero`] の本体で `self` のハンドルを持つレジスタ（`%_h0` と、変数 `self` から読んだ値）。コールバックの引数に来たら
    /// 0 のときだけブロックからハンドルを作って渡す（`self_zero.rs`）。
    self_h_regs: HashSet<String>,
    /// 直前の `let self` のコピーを 0 のハンドルで渡したときの、コピーを持つ一時領域（呼んだ後で放す・3-24 の ⅹⅵ）。
    self_copy_tmp: Option<String>,
    /// 入口で要素の配列を作った `let list[str]` の仮引数（名前 → 並びの領域・3-24 の ⅹⅶ・`text_runs.rs`）。
    hoisted_texts: HashMap<String, num::NumForLoop>,
}

/// `Expr` が annotatable（パーサが node-id を採番する変種）なら node-id を返す。
/// 0（未採番＝合成 AST・テンプレート置換由来）も含めてそのまま返す。
fn annotatable_node_id(expr: &Expr) -> Option<u32> {
    match expr {
        Expr::Attr { node_id, .. }
        | Expr::Subscript { node_id, .. }
        | Expr::Call { node_id, .. }
        | Expr::BinOp { node_id, .. }
        | Expr::Cast { node_id, .. }
        | Expr::MustBe { node_id, .. }
        | Expr::IsType { node_id, .. } => Some(*node_id),
        // 識別子も #15b で node-id を持つ。参照サイトごとに型検査の答えが焼かれている。
        Expr::Ident { node_id, .. } => Some(*node_id),
        _ => None,
    }
}

/// 属性アクセスの型解決における「自前導出 vs 注釈」の一致状況（#16 段階 c-2）。
/// `AR_ANNOT_DIFF=1` で内訳を出力し、注釈へ完全移行（c-3）してよいかを判断するために使う。
#[derive(Default)]
pub(super) struct AttrResolutionStats {
    /// 双方が同じ `Ty` を返した。
    pub agree: usize,
    /// 双方が `Some` だが型が食い違った（**要調査**・0 であるべき）。
    pub conflict: usize,
    /// 自前導出のみ解決できた（注釈がレシーバのクラスを解決できていない）。
    pub legacy_only: usize,
    /// 注釈のみ解決できた（＝注釈へ移行すると**新たに型特化できる**箇所）。
    pub annot_only: usize,
    /// どちらも解決できなかった（ハンドルで読む `CB_GET_ATTR_IC` 経路）。
    pub neither: usize,
}

/// ノード種別ごとの int/float 件数（`HandleFallbackStats` の要素）。
#[derive(Default)]
pub(super) struct IntFloatCount {
    pub int: usize,
    pub float: usize,
}

/// codegen が `Ty::Handle`（ボックス化ハンドル）へ落としたが、AST 型解決層の注釈は
/// 具象プリミティブ型を持っていた式の内訳（#16 段階 c-2 の実測用）。
/// これが 段階 c-3 で「注釈消費により型特化できる」上限を表す。
#[derive(Default)]
pub(super) struct HandleFallbackStats {
    pub attr: IntFloatCount,
    pub subscript: IntFloatCount,
    pub call: IntFloatCount,
    pub other: IntFloatCount,
}

/// 識別子読み（`Expr::Ident`）が `Ty::Handle` へ落ちた件数の内訳（#15b の実測用）。
///
/// `HandleFallbackStats` はこれを数えられない — 集計が `annotatable_node_id` でゲートされており、
/// 同関数は識別子系に `None` を返すため**構造上ゼロになる**。「#15b（Ident への node-id 付与）に
/// 消費者が居るか」は、識別子読みが実際に型を落としている件数でしか判定できないので別途数える。
///
/// `slot_typed` / `name_typed` が大きいほど「codegen は自前導出で型を得られている」＝
/// 注釈を足しても新規に特化できる余地は無い、と読む。
#[derive(Default)]
pub(super) struct IdentHandleStats {
    /// slot 表に載っており具象型で読めた（＝自前導出が成功・#15b の余地なし）。
    pub slot_typed: usize,
    /// slot 表に載っているが `Ty::Handle`（＝型が判っていない・**#15b の候補**）。
    pub slot_handle: usize,
    /// 名前引きで具象型が取れた（自前導出が成功）。
    pub name_typed: usize,
    /// 名前引きしたが `Ty::Handle`（**#15b の候補**）。
    pub name_handle: usize,
    /// モジュール内関数参照・グローバル参照（本質的にハンドル。#15b では解消しない）。
    pub global_ref: usize,
    /// `Ty::Handle` へ落ちた識別子読みのうち、**注釈は具象プリミティブ型を持っていた**件数。
    /// これが #15b で新たに型特化できる箇所の実測上限（`AttrResolutionStats::annot_only` の識別子版）。
    pub annot_only: usize,
    /// 注釈が具象だが**ハンドル表現が正しい**型だった件数（class/list/str 等）。取りこぼしではない。
    pub annot_boxed: usize,
    /// 注釈が無い or `Unresolved`/`Any` だった件数。
    /// 大きければ律速は表現ではなく**型検査の解像度**（→ スタブ整備などの別タスク）。
    pub annot_none: usize,
}


// ── Eligibility (identical to old codegen) ────────────────────────────────────

/// 適格判定の文脈（known_bugs.md #23）: 代入（`x = ..` / `x += ..`）の代入先が、生成コードのローカルの表
/// （`GenCtx::locals`）で引ける名前か（仮引数か、それより前で宣言した名前か）を見るため、本体を前から順に歩いて
/// 宣言した名前（仮引数・`let` / `mut` / `const`・`for` の変数）を覚える。
///
/// 生成側（`stmt.rs`）は代入先をローカルの表でしか引かない（大域へ書くコードを持たない）。以前は代入先を見ずに
/// 適格にしていて、大域への `x = ..` は**何も出さず**（黙って書き込みが消える）、`x += ..` は未定義の値（`%_UNDEF`）を
/// 読む IR になって clang が落ち、モジュール全体の DLL が作られなかった。⇒ 代入先がローカルでない関数は適格にしない
/// （VM が動かす）。
/// ⚠ ローカルの表は関数に 1 つでブロックのスコープを持たない（ブロックを抜けても消えない）が、見えている名前と同じ名前の
///   ローカルは宣言できない（型検査の `variable '..' is already declared in an accessible scope`。ブロックの中・`for` の
///   変数も同じ）ので、関数の中で宣言した名前が大域を指すことは無い。
struct EligScope<'s> {
    /// これまでに宣言した名前（仮引数を含む・ブロックを抜けても残す＝ローカルの表と同じ）。
    declared: HashSet<&'s str>,
    /// 名前つき引数の呼び出しを位置引数にそろえられるモジュールの関数（2-12・`call_args::plain_functions`）。
    fns: &'s HashMap<String, &'s [Param]>,
    /// 今見ている `finally` の入れ子の深さ（2-23）。
    finally_nest: usize,
    /// 持ち上げる入れ子の `fn` の名前（speed_plan.md 2-24・`lift.rs`）。その定義の文は何も出さない。
    lifted: HashSet<&'s str>,
}

impl<'s> EligScope<'s> {
    fn new(params: &'s [Param], fns: &'s HashMap<String, &'s [Param]>) -> Self {
        EligScope { declared: params.iter().map(|p| p.name.as_str()).collect(), fns, finally_nest: 0, lifted: HashSet::new() }
    }

    /// 名前つき引数を含む呼び出しが、位置引数の呼び出しに直せるか（生成側 `GenCtx::normalized_args` と同じ判定）。
    fn keyword_call_ok(&self, func: &Expr, args: &[CallArg]) -> bool {
        let Expr::Ident { name, .. } = func else { return false };
        !self.declared.contains(name.as_str())
            && self.fns.get(name).is_some_and(|params| call_args::positional_args(params, args).is_some())
    }

    fn declare(&mut self, name: &'s str) {
        self.declared.insert(name);
    }

    /// 代入先 `name` をローカルの表で引けるか。
    fn assign_target_ok(&self, name: &str) -> bool {
        self.declared.contains(name)
    }
}

fn body_eligible<'s>(stmts: &'s [Stmt], sc: &mut EligScope<'s>) -> bool { stmts.iter().all(|s| stmt_eligible(s, sc)) }

/// `for` の変数を宣言してから本体を見る。
fn for_body_eligible<'s>(targets: &'s [String], body: &'s [Stmt], sc: &mut EligScope<'s>) -> bool {
    for t in targets {
        sc.declare(t);
    }
    body_eligible(body, sc)
}

// `for` / `while` 式の本体が `loop_yield` を持つかは `crate::ast::body_has_loop_yield`（VM と同じ判定・open_bugs.md #32）。
// ⚠ 以前はここに入れ子の `for` 文と `match` へ降りない判定があり、`[x for xs in xss for x in xs]` が `None` になった
//   （`loop_yield` は入れ子の `for` 文を透過して外側の `for` 式へ積まれる）。
use crate::ast::body_has_loop_yield;

fn stmt_eligible<'s>(stmt: &'s Stmt, sc: &mut EligScope<'s>) -> bool {
    match stmt {
        Stmt::Let(name, _, e, _) | Stmt::Mut(name, _, e, _) | Stmt::Const(name, _, e, _) => {
            let ok = expr_eligible(e, sc);
            sc.declare(name);
            ok
        }
        // 代入先は生成コードのローカルの表で引ける名前だけ（known_bugs.md #23・`EligScope`）
        Stmt::Assign { name, value, .. } | Stmt::CompoundAssign { name, value, .. } =>
            expr_eligible(value, sc) && sc.assign_target_ok(name),
        // ⚠ 代入先は `obj.attr` か `obj::T.attr` か `obj[key]`（speed_plan.md 2-7）だけ（生成側 `stmt.rs` はこの形しか書けない。
        //   以前はほかの形でも適格で、生成コードが代入を黙って出さなかった・native_object_access_plan.md 1-4）。スライスへの複合代入は
        //   VM が動かす（2-21）。
        Stmt::AttrAssign { target, value, span: _ } =>
            matches!(target, Expr::Attr { .. } | Expr::TraitAccess { .. } | Expr::Subscript { .. })
                && expr_eligible(target, sc)
                && expr_eligible(value, sc),
        Stmt::AttrCompoundAssign { target, value, .. } => {
            let shape_ok = match target {
                Expr::Attr { .. } | Expr::TraitAccess { .. } => true,
                Expr::Subscript { index, .. } => !matches!(**index, Expr::Slice { .. }),
                _ => false,
            };
            shape_ok && expr_eligible(target, sc) && expr_eligible(value, sc)
        }
        Stmt::Return(Some(e), _) => expr_eligible(e, sc),
        Stmt::Return(None, _) | Stmt::Pass | Stmt::Break(_) | Stmt::Continue(_) => true,
        Stmt::Expr(e, ..)    => expr_eligible(e, sc),
        // 凍らせる名前もローカルの表で引ける名前だけ（生成側は束縛し直してローカルへ書く・known_bugs.md #24）。
        // 大域・`static` の `freeze` は VM が動かす（`FreezeVar` / エラー）
        Stmt::Freeze(name, _) => sc.assign_target_ok(name),
        Stmt::Block(ss)  => body_eligible(ss, sc),
        Stmt::BlockReturn(e, _) => expr_eligible(e, sc),
        Stmt::LoopYield(e, _)      => expr_eligible(e, sc),
        Stmt::Yield(e, _)          => expr_eligible(e, sc),
        Stmt::Raise { exc: Some(e), .. } => expr_eligible(e, sc),
        Stmt::Raise { exc: None, .. } => true,
        // `try` / `except` / `finally`（speed_plan.md 2-23）
        Stmt::Try { body, handlers, finally_body, span: _ } =>
            body_eligible(body, sc)
                && handlers.iter().all(|h| {
                    if let Some(n) = &h.name {
                        sc.declare(n);
                    }
                    body_eligible(&h.body, sc)
                })
                && finally_body.as_ref().is_none_or(|b| {
                    // 複製は入れ子の深さで増えるので、VM と同じ所で止める（`MAX_FINALLY_NEST`）
                    sc.finally_nest += 1;
                    let ok = sc.finally_nest <= crate::vm::compiler::MAX_FINALLY_NEST && body_eligible(b, sc);
                    sc.finally_nest -= 1;
                    ok
                }),
        Stmt::If { branches, else_body, span: _ } =>
            branches.iter().all(|(c, b)| expr_eligible(c, sc) && body_eligible(b, sc))
            && else_body.as_ref().is_none_or(|b| body_eligible(b, sc)),
        Stmt::While { cond, body, span: _ } => expr_eligible(cond, sc) && body_eligible(body, sc),
        // `for mut x in ..`（D-11）は要素を写す束縛なので、ネイティブには載せない（VM が写す）
        Stmt::For { targets, mut_targets, iter, body, span: _ } =>
            !*mut_targets && expr_eligible(iter, sc) && for_body_eligible(targets, body, sc),
        // `let a, mut b = t`（speed_plan.md 2-20）
        Stmt::LetTuple { targets, value, .. } => {
            let ok = expr_eligible(value, sc);
            for t in targets {
                if let TupleTarget::Let(n) | TupleTarget::Mut(n) | TupleTarget::Bare(n) = t {
                    sc.declare(n);
                }
            }
            ok
        }
        Stmt::Match { subject, arms, .. } =>
            expr_eligible(subject, sc) && arms.iter().all(|a| {
                (match &a.pattern {
                    MatchPattern::Case(e) => expr_eligible(e, sc),
                    MatchPattern::IsType(_) => true,
                }) && body_eligible(&a.body, sc)
            }),
        // 持ち上げる入れ子の `fn`（2-24）: 本体は別の関数としてコンパイルし、呼び出しは直接の呼び出しにする
        Stmt::FnDef { name, .. } => sc.lifted.contains(name.as_str()),
        _ => false,
    }
}

fn expr_eligible<'s>(expr: &'s Expr, sc: &mut EligScope<'s>) -> bool {
    match expr {
        Expr::Int(_) | Expr::Float(_) | Expr::ImaginaryLit(_)
        | Expr::Str(_) | Expr::Bool(_) | Expr::None | Expr::Undefined => true,
        Expr::Ident { .. } => true,
        Expr::BinOp { left, right, .. } => expr_eligible(left, sc) && expr_eligible(right, sc),
        Expr::UnaryOp { operand, .. } => expr_eligible(operand, sc),
        // ⚠ `*other` を含む列リテラルは**ネイティブ非適格**（展開後の長さが実行時決定で、
        //   「N 要素を alloca して渡す」形に載らない）。`Dict` の `**` と同じ判断。
        Expr::List(items, _) | Expr::Tuple(items) | Expr::Set(items) => items
            .iter()
            .all(|e| !e.is_spread() && expr_eligible(e.expr(), sc)),
        // ⚠ `**other` を含む辞書リテラルは**ネイティブ非適格**にする（合成は実行時の
        //   辞書操作で、`gen_expr` の「キー配列 / 値配列を alloca して渡す」形に載らない）。
        Expr::Dict(entries, _) => entries.iter().all(|e| match e {
            crate::ast::DictEntry::Pair(k, v) => expr_eligible(k, sc) && expr_eligible(v, sc),
            crate::ast::DictEntry::Spread(_) => false,
        }),
        Expr::Call { func, args, .. } => {
            let shape_ok = args.iter().all(|a| matches!(a, CallArg::Positional(_))) || sc.keyword_call_ok(func, args);
            shape_ok && expr_eligible(func, sc) && args.iter().all(|a| expr_eligible(a.expr(), sc))
        }
        Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => expr_eligible(object, sc),
        // `obj[b:e:s]`（2-21）。添字の直下のスライスだけ（`a[1:, 0]` の組の中は VM が動かす）
        Expr::Subscript { object, index, .. } => {
            expr_eligible(object, sc)
                && match &**index {
                    Expr::Slice { begin, end, step } => [begin, end, step].into_iter().flatten().all(|e| expr_eligible(e, sc)),
                    index => expr_eligible(index, sc),
                }
        }
        Expr::IsType { expr, .. } => expr_eligible(expr, sc),
        // `Name[T, ..]` だけ（展開が宣言した名前を読む・[`template_instance_ident`]）。ほかの形は VM が動かす
        Expr::TemplateInstantiate { .. } => template_instance_ident(expr).is_some(),
        // Control-flow expressions (block_return / loop_yield inside these is also handled)
        Expr::Block { stmts, .. } => body_eligible(stmts, sc),
        Expr::IfExpr { branches, else_body, .. } =>
            branches.iter().all(|(c, b)| expr_eligible(c, sc) && body_eligible(b, sc))
            && else_body.as_ref().is_none_or(|b| body_eligible(b, sc)),
        // ⚠ `for mut x in ..` は要素を写す束縛なので載せない（文の `for` と同じ・VM が写す）
        Expr::ForExpr { targets, mut_targets, iter, body, .. } => {
            !*mut_targets && expr_eligible(iter, sc) && for_body_eligible(targets, body, sc)
        }
        Expr::WhileExpr { cond, body, .. } => expr_eligible(cond, sc) && body_eligible(body, sc),
        Expr::MatchExpr { subject, arms, .. } =>
            expr_eligible(subject, sc) && arms.iter().all(|a| {
                (match &a.pattern {
                    MatchPattern::Case(e) => expr_eligible(e, sc),
                    MatchPattern::IsType(_) => true,
                }) && body_eligible(&a.body, sc)
            }),
        _ => false,
    }
}

// ── Purity analysis for approach-1 pre-reads ─────────────────────────────────

/// クラス型の仮引数（`self` を含む）のフィールドを**入口で 1 回だけ読んでよいか**
/// （先読み・`_fast` 版の平坦化）。⚠ 判定はここ 1 か所（`emit_fn` / `emit_fn_fast` の 2 箇所・
/// `fast_fns` の算出が同じ条件を使う。ずれると `_fast` を呼ぶ側と作る側が食い違う）。
///
/// ⚠⚠ **`let` のレシーバだけ**（native_object_access_plan.md 1-1・D-7）。`mut` のレシーバは本体の
/// `p.attr = ..` を見るだけでは足りない: `self.inc()` や `bump(c)` のようにメソッド・関数経由で
/// 書き換わり、先読みした値が古くなる（以前は `after_inc` が非コンパイル 1・コンパイル済み 0 だった）。
/// `let` のレシーバなら、非コンパイルも入口で複製する（`mut` の値の場合）か、もともと書き換わらない
/// （`let` の値の場合）ので、入口の値を使って結果が一致する。
fn param_prereadable(p: &Param, body: &[Stmt]) -> bool {
    !p.mutable && !body_writes_param(body, &p.name)
}

/// `_fast` 版でこの仮引数を**フィールドのスカラーへ展開するなら、そのクラス名**。クラス型
/// （`self` は `self_class`）で、先読みしてよい（`param_prereadable`）こと。
/// `FnSig::fast_flat` はこれで作る（`emit_fn_fast` は同じ `param_prereadable` とクラスの判定を使う）。
fn fast_flat_class(
    p: &Param,
    self_class: Option<&str>,
    body: &[Stmt],
    class_fields_ord: &HashMap<String, Vec<(String, Ty)>>,
) -> Option<String> {
    let cls = p.type_ann.as_deref().or(if p.name == "self" { self_class } else { None })?;
    (class_fields_ord.contains_key(cls) && param_prereadable(p, body)).then(|| cls.to_string())
}

/// Returns true if any statement in `stmts` directly writes a field of `param`
/// (via AttrAssign or AttrCompoundAssign where the object is `Expr::Ident(param)`).
/// 仮引数 `p` を本体がどう使うか（native_object_access_plan.md 4-4: 先読みするフィールドを絞るため）。
///
/// `p.f` の読み（と書き）だけなら参照するフィールドの名前の集合、`p` をほかに使うなら `None`（全部を先読みする）。
/// 「ほか」は: `p` を値として使う（渡す・束縛する）・`p` のメソッドを呼ぶ（呼んだ先の `_fast` は全フィールドを
/// 要る・`build_fast_call_args`）・`p` へ代入する・`for` / `except` で同名を束縛する・入れ子の `fn` / `gen` / クラス
/// （捕捉しうる）。⚠ 判定を誤っても「読んでいないフィールドの先読みが無い」だけで、`p.f` の読みは先読みが
/// 無ければ IC で読む（2-2）ので結果は変わらない。走査は `stmt_walk` / `expr_walk`（exhaustive）に任せる。
fn param_field_uses(body: &[Stmt], p: &str) -> Option<HashSet<String>> {
    struct Uses<'p> {
        p: &'p str,
        fields: HashSet<String>,
        other: bool,
    }
    fn walk_expr(u: &mut Uses<'_>, e: &Expr) {
        use crate::expr_walk::SubPart;
        if u.other {
            return;
        }
        match e {
            Expr::Call { func, .. }
                if matches!(func.as_ref(), Expr::Attr { object, .. } if ident_name(object) == Some(u.p)) =>
            {
                u.other = true;
            }
            Expr::Attr { object, attr, .. } if ident_name(object) == Some(u.p) => {
                u.fields.insert(attr.clone());
            }
            Expr::Ident { name, .. } if name == u.p => u.other = true,
            _ => crate::expr_walk::each_subpart(e, &mut |part| match part {
                SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => walk_expr(u, x),
                SubPart::Body(b) => walk_body(u, b),
                SubPart::ForTarget(n) => u.other |= n == u.p,
            }),
        }
    }
    fn walk_body(u: &mut Uses<'_>, stmts: &[Stmt]) {
        use crate::stmt_walk::StmtPart;
        for s in stmts {
            crate::stmt_walk::each_subpart(s, &mut |part| match part {
                StmtPart::Expr(x) | StmtPart::MatchPattern(x) => walk_expr(u, x),
                StmtPart::Control(b) => walk_body(u, b),
                StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) | StmtPart::TargetName(n) => u.other |= n == u.p,
                // 別フレーム（入れ子の関数・クラス・モジュール・async の本体）は捕捉しうるので「ほか」とみなす
                StmtPart::FnBody { .. }
                | StmtPart::GenBody(_)
                | StmtPart::TypeBody(_)
                | StmtPart::ProtocolBody(_)
                | StmtPart::ModuleBody(_)
                | StmtPart::AsyncBody(_) => u.other = true,
            });
        }
    }
    let mut u = Uses { p, fields: HashSet::new(), other: false };
    walk_body(&mut u, body);
    (!u.other).then_some(u.fields)
}

fn body_writes_param(stmts: &[Stmt], param: &str) -> bool {
    stmts.iter().any(|s| stmt_writes_param(s, param))
}

fn stmt_writes_param(stmt: &Stmt, param: &str) -> bool {
    match stmt {
        Stmt::AttrAssign { target, .. } | Stmt::AttrCompoundAssign { target, .. } => {
            if let Expr::Attr { object, .. } = target {
                ident_name(object.as_ref()) == Some(param)
            } else { false }
        }
        Stmt::If { branches, else_body, span: _ } =>
            branches.iter().any(|(_, b)| body_writes_param(b, param))
            || else_body.as_ref().is_some_and(|b| body_writes_param(b, param)),
        Stmt::While { body, .. } | Stmt::For { body, .. } => body_writes_param(body, param),
        Stmt::Block(ss) => body_writes_param(ss, param),
        Stmt::Match { arms, .. } => arms.iter().any(|a| body_writes_param(&a.body, param)),
        Stmt::Try { body, handlers, finally_body, span: _ } =>
            body_writes_param(body, param)
            || handlers.iter().any(|h| body_writes_param(&h.body, param))
            || finally_body.as_ref().is_some_and(|b| body_writes_param(b, param)),
        _ => false,
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// 生成コードがコールバックへ渡す演算の番号（`native_api` の `OP_*` と同じ順序・読み戻しの検査は `native_api` のテスト）。
pub(crate) fn binop_code(op: &BinOp) -> i32 {
    match op {
        BinOp::Add => 0, BinOp::Sub => 1, BinOp::Mul => 2, BinOp::Div => 3,
        BinOp::FloorDiv => 4, BinOp::Mod => 5, BinOp::Pow => 6,
        BinOp::Eq => 7, BinOp::NotEq => 8, BinOp::Lt => 9, BinOp::LtEq => 10,
        BinOp::Gt => 11, BinOp::GtEq => 12, BinOp::BitAnd => 13,
        BinOp::BitOr => 14, BinOp::BitXor => 15, BinOp::LShift => 16,
        BinOp::RShift => 17, BinOp::In => 18, BinOp::NotIn => 19,
        BinOp::RefEq => 20,
        BinOp::And | BinOp::Or => unreachable!("and/or handled separately"),
    }
}

/// Format an f64 as a valid LLVM IR float constant.
/// Rust's `Display` omits the decimal point for whole-number floats (e.g. `0.0` → `"0"`),
/// which LLVM rejects as an integer constant.  Append `.0` when needed.
fn fmt_float(f: f64) -> String {
    let s = format!("{f}");
    if s.contains('.') || s.contains('e') || s.contains('E') { s } else { format!("{s}.0") }
}

fn escape_for_llvm(bytes: &[u8]) -> String {
    let mut out = String::new();
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'"'  => out.push_str("\\22"),
            0x20..=0x7e => out.push(b as char),
            _ => out.push_str(&format!("\\{b:02X}")),
        }
    }
    out
}

// ── Public entry point ────────────────────────────────────────────────────────

/// Generator body is eligible if it uses only yield, not block_return/loop_yield
fn body_eligible_gen<'s>(stmts: &'s [Stmt], sc: &mut EligScope<'s>) -> bool {
    stmts.iter().all(|s| stmt_eligible_gen(s, sc))
}

fn stmt_eligible_gen<'s>(stmt: &'s Stmt, sc: &mut EligScope<'s>) -> bool {
    match stmt {
        Stmt::Yield(e, _) => expr_eligible(e, sc),
        Stmt::LoopYield(_, _) | Stmt::BlockReturn(..) => false, // only yield allowed in gen bodies
        other => stmt_eligible(other, sc),
    }
}

/// 外の関数 `e` と、その持ち上げた入れ子の `fn`（`list`・2-24）を対象に足す。持ち上げた `fn` が 1 つでも対象にならなければ、外の関数も
/// 対象にしない（外の本体の呼び出しが、無い関数を呼ぶことになる）。
fn push_with_lifted<'a>(
    eligible: &mut Vec<EligibleFn<'a>>,
    e: EligibleFn<'a>,
    list: Option<&'a Vec<lift::Lifted<'a>>>,
    fns: &HashMap<String, &[Param]>,
    lifted_calls: &mut lift::LiftedCalls,
) {
    let Some(list) = list else {
        eligible.push(e);
        return;
    };
    let mut inner = Vec::new();
    for l in list {
        if !body_eligible(l.body, &mut EligScope::new(&l.params, fns)) || ann_has_intersection(&l.params, l.return_type) {
            return;
        }
        inner.push(EligibleFn {
            symbol: l.symbol.clone(),
            orig_name: l.name,
            class_name: None,
            params: &l.params,
            return_type: l.return_type,
            body: l.body,
            is_gen: false,
            internal: true,
        });
    }
    let calls: HashMap<String, (String, Vec<String>)> =
        list.iter().map(|l| (l.name.to_string(), (l.symbol.clone(), l.captures.clone()))).collect();
    for l in list {
        // 持ち上げた `fn` の中の再帰
        let own = calls.get(l.name).cloned().into_iter().map(|c| (l.name.to_string(), c)).collect();
        lifted_calls.insert(l.symbol.clone(), own);
    }
    lifted_calls.insert(e.symbol.clone(), calls);
    eligible.push(e);
    eligible.extend(inner);
}

fn ann_has_intersection(params: &[crate::ast::Param], return_type: Option<&str>) -> bool {
    params.iter().any(|p| {
        p.type_ann.as_deref().is_some_and(|ann| ann.contains("Intersection["))
    }) || return_type.is_some_and(|ann| ann.contains("Intersection["))
}

/// モジュールの LLVM IR テキストとエクスポート関数一覧を生成する。
///
/// `annotations` は型検査が生成した AST 型解決層の注釈（#16 段階(c)）。node-id は
/// `stmts` を作ったパーサの採番であり、ここで扱うのも同じトップレベル定義のみ
/// （import 済みモジュール body は `Stmt::Import` に入れ子で対象外）＝ node-id 空間が一致する。
/// ネイティブ codegen の対象と決まった関数／メソッド 1 つ分。
struct EligibleFn<'a> {
    /// Symbol prefix used in the DLL (e.g. "dot" or "Vec2D__dot").
    symbol:      String,
    /// Original method/function name (used in FnExport).
    orig_name:   &'a str,
    /// Owning class name for methods; None for top-level functions.
    class_name:  Option<String>,
    params:      &'a [Param],
    return_type: Option<&'a str>,
    body:        &'a [Stmt],
    is_gen:      bool,
    /// 持ち上げた入れ子の `fn`（2-24）: `.arc` の公開の表に載せない（VM からは呼ばない）
    internal:    bool,
}

/// `Name[T, ..]`（`Expr::TemplateInstantiate` の `base` が識別子）なら、展開が具体化を宣言した名前（`template_subst::instance_name`・
/// `twice[int]` / `Box[int]`）の識別子。VM の `compile_expr` が具体化を値として読む形と同じ（open_bugs.md の #11）。
/// ⚠ 以前は `base`（テンプレートそのもの）を読んで型引数を捨てていたので、`twice[int](1)` が実行時に
///   `TemplateError: template must be called with explicit type arguments` になった（具体化した関数が `#11` でモジュールごと
///   コンパイルに失敗していた間は、この経路を通らなかった）。
pub(super) fn template_instance_ident(e: &Expr) -> Option<Expr> {
    let Expr::TemplateInstantiate { base, type_args } = e else { return None };
    let Expr::Ident { name, node_id, span, .. } = &**base else { return None };
    Some(Expr::Ident {
        name: crate::template_subst::instance_name(name, type_args),
        node_id: *node_id,
        konst: Default::default(),
        res: crate::ast::Resolution::Unresolved,
        span: span.clone(),
    })
}

/// 記号名 `symbol` を LLVM IR に引用符なしで書けるか（`[-a-zA-Z$._][-a-zA-Z$._0-9]*`）。
fn is_plain_llvm_symbol(symbol: &str) -> bool {
    let ok = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '$' | '.' | '_');
    symbol.chars().next().is_some_and(|c| ok(c) && !c.is_ascii_digit()) && symbol.chars().all(ok)
}

/// 関数の記号名 `symbol`（`twice[int]`・`Box[int]__get`・`三倍` など）を、DLL と LLVM IR に引用符なしで書く名前にする（**唯一の定義**・
/// object_memory_plan.md 3-25 の ⅲ）: 書けない文字（`[-a-zA-Z$._0-9]` でない文字・先頭の数字）の UTF-8 の各バイトを `.` と 2 桁の 16 進に
/// 置き換える。書ける名前はそのまま。読み込む側（`{記号}_tl` / `_tlb` / `_typed` を DLL から引くところ）もこれを通す。
/// ⚠ 置き換えは文字ごとなので、つないでから変えても変えてからつないでも同じ（`dll_symbol("Box[int]") + "__get"` ==
///   `dll_symbol("Box[int]__get")`）。利用者の名前は `.` と `$` を含まず、具体化した変種（`f$as.C`）は `$` を含むので、変えた名前は
///   ほかの記号とぶつからない。
/// ⚠ 以前は書けない名前の関数を対象外にしていた（VM で動く・open_bugs.md の #11）。
///
/// 例: `dll_symbol("Box[int]__get")` → `"Box.5bint.5d__get"`・`dll_symbol("twice[int, str]")` → `"twice.5bint.2c.20str.5d"`
pub fn dll_symbol(symbol: &str) -> String {
    if is_plain_llvm_symbol(symbol) {
        return symbol.to_string();
    }
    let mut out = String::with_capacity(symbol.len() * 2);
    for (i, c) in symbol.char_indices() {
        let ok = c.is_ascii_alphanumeric() || matches!(c, '-' | '$' | '.' | '_');
        if ok && !(i == 0 && c.is_ascii_digit()) {
            out.push(c);
        } else {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                out.push_str(&format!(".{b:02x}"));
            }
        }
    }
    out
}

/// 数を数のまま受け取るメソッドの入口 `@X_tlv`（object_memory_plan.md 3-24 の ⅳ）のフラグ `@X_tlk`（`i64`）が、仮引数 `i` ごとに
/// 2 bit（`(フラグ >> 2 * i) & 3`）で書く種類。0 はハンドル（`_tl` と同じ）、[`RAW_ARG_INT`] は `i64` そのもの、[`RAW_ARG_FLOAT`] は
/// `f64` の bit、[`RAW_ARG_STR`] は `str` のボックスのポインタ。**唯一の定義**: 生成コード（`function.rs` の `raw_arg_kinds`）と exe（`native_api::call_native_method_at`）が使う。
pub const RAW_ARG_INT: u64 = 1;
/// [`RAW_ARG_INT`] を見よ。
pub const RAW_ARG_FLOAT: u64 = 2;
/// `str` のボックスのポインタ（`SharedText` の 8 バイト・呼ぶ側が呼び出しの間生かす値から借りる）。生成コードは引数の配列のその 8 バイトを、ポインタで受け取る `str` の
/// 仮引数の領域（`%_bpa{i}`）として使う（3-24 の ⅸ・[`RAW_ARG_INT`] を見よ）。
pub const RAW_ARG_STR: u64 = 3;
/// `@X_tlk` が書ける仮引数の数（2 bit ずつ・`i64`）。
pub const RAW_ARG_MAX: usize = 32;

/// 生成した IR の、引用符なしで書けない記号名（`symbols` のうち [`is_plain_llvm_symbol`] でないもの）の `@記号` を全部
/// `@`[`dll_symbol`] に置き換える（3-25 の ⅲ）。IR を作る側は記号名をそのまま書き、ここで 1 度に直す。長い記号から置き換える
/// （`三倍` が `三倍二` の先頭を変えない）。`Box[int]` が `Box[int]__get` の先頭を変えても、置き換えは文字ごとなので結果は同じ。
fn mangle_ir_symbols<'s>(ir: String, symbols: impl Iterator<Item = &'s str>) -> String {
    let mut odd: Vec<&str> = symbols.filter(|s| !is_plain_llvm_symbol(s)).collect();
    if odd.is_empty() {
        return ir;
    }
    odd.sort_by_key(|s| std::cmp::Reverse(s.len()));
    odd.dedup();
    let mut ir = ir;
    for s in odd {
        ir = ir.replace(&format!("@{s}"), &format!("@{}", dll_symbol(s)));
    }
    ir
}

/// `FnDef` / `GenDef` がネイティブ codegen の対象かを判定し、対象なら [`EligibleFn`] を組む（#82）。
///
/// `class_name` が `Some` ならメソッド（シンボルを [`method_symbol`] でクラス修飾する）、
/// `None` なら最上位関数。`FnDef`/`GenDef` 以外は `None`。
///
/// ⚠⚠ **#82 以前はこの判定が 4 箇所に手書きされていた**
/// （最上位 × クラス本体 の 2 通り × `fn` / `gen` の 2 通り）。
/// **4 つで違うのはシンボルをクラス修飾するかだけ**なので、判定はここに集約する。
///
/// ⚠ `fn` と `gen` で本当に違うのは 3 点だけ:
/// ① 適格判定（`body_eligible` / `body_eligible_gen`）
/// ② `is_abstract` は `fn` にしか無い
/// ③ `gen` は戻り値注釈を見ない（`return_type: None` で交差型検査も `None`）。
fn eligible_fn<'a>(
    stmt: &'a Stmt,
    class_name: Option<&str>,
    fns: &HashMap<String, &[Param]>,
    lifted: &HashSet<&'a str>,
) -> Option<EligibleFn<'a>> {
    let symbolize = |name: &str| match class_name {
        Some(c) => method_symbol(c, name),
        None => name.to_string(),
    };
    match stmt {
        Stmt::FnDef { name, template_params, params, body, is_abstract, return_type, .. } => {
            let mut sc = EligScope::new(params, fns);
            sc.lifted = lifted.clone();
            if !template_params.is_empty() || *is_abstract || !body_eligible(body, &mut sc) {
                return None;
            }
            if ann_has_intersection(params, return_type.as_deref()) {
                return None;
            }
            Some(EligibleFn {
                symbol: symbolize(name),
                orig_name: name,
                class_name: class_name.map(str::to_string),
                params,
                return_type: return_type.as_deref(),
                body,
                is_gen: false,
                internal: false,
            })
        }
        Stmt::GenDef { name, template_params, params, body, .. } => {
            if !template_params.is_empty() || !body_eligible_gen(body, &mut EligScope::new(params, fns)) {
                return None;
            }
            if ann_has_intersection(params, None) {
                return None;
            }
            Some(EligibleFn {
                symbol: symbolize(name),
                orig_name: name,
                class_name: class_name.map(str::to_string),
                params,
                return_type: None,
                body,
                is_gen: true,
                internal: false,
            })
        }
        _ => None,
    }
}

/// 同じ名前の `fn` / `gen` が 2 つ以上ある（オーバーロード）名前（native_object_access_plan.md 1-8・§0.3 ⑨）。
///
/// DLL のシンボル（[`method_symbol`]）とネイティブのメソッドの表（`(クラス, 名前)` → 1 つ）は名前だけで決まるので、
/// オーバーロードは表せない。**どれもコンパイルせず**、全部をインタープリタの振り分けに任せる。
/// ⚠ 以前は全部をコンパイルしようとして同じシンボルが 2 つでき、clang が `invalid redefinition` で落ちて
///   **モジュール全体が**ネイティブにならなかった（`--compile` は「skipped」と出して DLL の無い `.arc` を書く）。
///   明示の `__init__` の引数がフィールドと違うと、パーサが自動生成する `__init__` と並ぶのでこれに当たる。
fn overloaded_names(body: &[Stmt]) -> HashSet<&str> {
    let mut seen: HashSet<&str> = HashSet::new();
    let mut dup: HashSet<&str> = HashSet::new();
    for s in body {
        if let Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } = s {
            if !seen.insert(name.as_str()) {
                dup.insert(name.as_str());
            }
        }
    }
    dup
}

/// 名前によるメソッド呼び出しの FFI の検査の情報（`表示名 \x1f 宣言型 \x1f 位置`・`ar_call_method_ic`・11-3）。
/// 型検査がこの呼び出しに戻り値の型を付けていなければ `None`（VM の `check_ffi_return` も照合しない）。宣言型が
/// `Any` / `Unresolved` のときも `None`（VM の照合は `check_common` で必ず通す・[`ffi_type_needs_check`]）。
/// 表示名は VM の `record_ffi_call_info` と同じ規則（`obj.attr` の `obj` が名前なら `obj.attr`、ほかは `attr`）。
pub(super) fn ffi_call_info(
    annotations: &AstAnnotations,
    node_id: u32,
    span: &crate::token::Span,
    object: &Expr,
    attr: &str,
) -> Option<String> {
    if node_id == 0 {
        return None;
    }
    let declared = annotations.resolved_type(node_id).filter(|d| ffi_type_needs_check(d))?;
    let display = match object {
        Expr::Ident { name, .. } => format!("{name}.{attr}"),
        _ => attr.to_string(),
    };
    Some(format!("{display}\x1f{declared}\x1f{span}"))
}

/// 外部言語の戻り値の照合で、照合が起きうる宣言型か。`Any` / `Unresolved` は `check_common` が必ず通し（言語ごとの
/// 検査器はその上に緩和を足すだけ）、VM でも照合しないので、生成コードに情報を埋め込まない（11-3）。
fn ffi_type_needs_check(declared: &crate::type_check::InferredType) -> bool {
    !matches!(declared, crate::type_check::InferredType::Any | crate::type_check::InferredType::Unresolved)
}

/// 名前によるメソッド呼び出しの宣言型を、実行時に `InferredType::from_ann` で読み戻せない呼び出しを探す（11-3）。
/// そういう呼び出しを含む関数はコンパイルしない（FFI の検査の宣言型を生成コードに埋め込めないので、黙って検査を
/// 省く代わりにインタープリタで動かす）。見つけたら、その型の表示を返す。`new_type` の値を親の型の値として入れる式
/// （型検査の `as_base` のフラグ・2-9）を見つけたら [`NEW_TYPE_AS_BASE`] を返す（生成コードは値の部分を取り出さない）。
fn unembeddable_ffi_type(body: &[Stmt], annotations: &AstAnnotations) -> Option<String> {
    fn walk_expr(e: &Expr, a: &AstAnnotations, out: &mut Option<String>) {
        use crate::expr_walk::SubPart;
        if out.is_some() {
            return;
        }
        // 親の型を期待する所へ入れる `new_type` の値（型検査の `as_base` のフラグ・2-9）は、生成コードが値の部分を
        // 取り出さないので、その関数はコンパイルしない（VM で動かす）
        if e.node_id().is_some_and(|id| a.is_as_base(id)) {
            *out = Some(NEW_TYPE_AS_BASE.to_string());
            return;
        }
        // `if r.is_OK():` で絞り込んだ `Result` の読み（open_bugs.md #31）も、生成コードが中の値を取り出さないので VM で動かす
        if e.result_inner().is_some() {
            *out = Some(RESULT_INNER.to_string());
            return;
        }
        // `uint` を `int` にしてから使う式（open_bugs.md #1）も、生成コードが変換しないので VM で動かす
        if e.node_id().is_some_and(|id| a.is_uint_to_int(id)) {
            *out = Some(UINT_TO_INT.to_string());
            return;
        }
        // CPython のオブジェクトから読む属性の照合（open_bugs.md の #21）も宣言型を埋め込む
        if let Expr::Attr { node_id, .. } = e {
            if let Some(d) = a.py_read(*node_id) {
                let shown = d.to_string();
                if crate::type_check::InferredType::from_ann(&shown).as_ref() != Some(d) {
                    *out = Some(shown);
                    return;
                }
            }
        }
        if let Expr::Call { func, node_id, .. } = e {
            if matches!(func.as_ref(), Expr::Attr { .. }) && *node_id != 0 {
                if let Some(d) = a.resolved_type(*node_id).filter(|d| ffi_type_needs_check(d)) {
                    let shown = d.to_string();
                    if crate::type_check::InferredType::from_ann(&shown).as_ref() != Some(d) {
                        *out = Some(shown);
                        return;
                    }
                }
            }
        }
        crate::expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => walk_expr(x, a, out),
            SubPart::Body(b) => walk_body(b, a, out),
            SubPart::ForTarget(_) => {}
        });
    }
    fn walk_body(stmts: &[Stmt], a: &AstAnnotations, out: &mut Option<String>) {
        use crate::stmt_walk::StmtPart;
        for s in stmts {
            // `uint` の変数への複合代入（`u += 1`・文のフラグ・open_bugs.md #1）も、生成コードが読んだ値を変換しないので VM で動かす
            if let Stmt::CompoundAssign { node_id, .. } = s {
                if a.is_uint_to_int(*node_id) && out.is_none() {
                    *out = Some(UINT_TO_INT.to_string());
                }
            }
            crate::stmt_walk::each_subpart(s, &mut |part| match part {
                StmtPart::Expr(x) | StmtPart::MatchPattern(x) => walk_expr(x, a, out),
                StmtPart::Control(b) => walk_body(b, a, out),
                StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
                // 別の関数・クラス・モジュール・async の本体はこの関数の生成コードではない（コンパイルの対象外）
                StmtPart::FnBody { .. }
                | StmtPart::GenBody(_)
                | StmtPart::TypeBody(_)
                | StmtPart::ProtocolBody(_)
                | StmtPart::ModuleBody(_)
                | StmtPart::AsyncBody(_) => {}
            });
        }
    }
    let mut out = None;
    walk_body(body, annotations, &mut out);
    out
}

/// [`unembeddable_ffi_type`] が、`new_type` の値を親の型の値として入れる式（2-9）を見つけたときに返すフラグ。
const NEW_TYPE_AS_BASE: &str = "<new_type stored as its base>";

/// [`unembeddable_ffi_type`] が、`if r.is_OK():` で絞り込んだ `Result` の読み（open_bugs.md #31）を見つけたときに返すフラグ。
const RESULT_INNER: &str = "<narrowed Result read>";

/// [`unembeddable_ffi_type`] が、`uint` を `int` にしてから使う式（open_bugs.md #1）を見つけたときに返すフラグ。
const UINT_TO_INT: &str = "<uint used as int>";

/// [`unembeddable_ffi_type`] が見つけた関数を外し、外したことを出す（黙って外さない）。
fn ffi_embeddable(e: &EligibleFn<'_>, annotations: &AstAnnotations) -> bool {
    match unembeddable_ffi_type(e.body, annotations) {
        None => true,
        Some(t) if t == NEW_TYPE_AS_BASE => {
            eprintln!(
                "NativeLib: `{}` stays interpreted: it stores a new_type value into a list of its base type",
                e.symbol
            );
            false
        }
        Some(t) if t == UINT_TO_INT => {
            eprintln!("NativeLib: `{}` stays interpreted: it uses a uint value as an int", e.symbol);
            false
        }
        Some(t) if t == RESULT_INNER => {
            eprintln!(
                "NativeLib: `{}` stays interpreted: it reads the value inside a Result narrowed by is_OK() / is_ERR()",
                e.symbol
            );
            false
        }
        Some(t) => {
            eprintln!(
                "NativeLib: `{}` stays interpreted: the declared type `{t}` of a method call cannot be passed to compiled code \
                 (FFI boundary check)",
                e.symbol
            );
            false
        }
    }
}

/// 生成した IR が前提にするコールバックの表の大きさ（使うエントリの最大の番号 + 1・エントリを使わなければ 0）を、(インタープリターの表,
/// 実行時の表) の対で。`.arc` の version 5 に書き、読み取りが exe の表（`arc_format::CALLBACK_TABLE_LEN` /
/// `RUNTIME_TABLE_LEN`）と照らす（known_bugs.md #29・object_memory_plan.md 3-18）。
/// 生成コードは表を `getelementptr inbounds %ArCallbacks, ptr .., i32 0, i32 N`（実行時の表は `%ArRuntime`）でしか引かない
/// （`call_cb` と同じ形を出す所すべて）ので、その行の `N` を数える。⚠ 読めない `N` はエラーにする（照らせない `.arc` を書かない）。
pub fn callbacks_required(ir: &str) -> Result<(u32, u32), String> {
    let (mut need, mut need_rt) = (0u32, 0u32);
    for line in ir.lines() {
        let Some((_, n)) = cb_field_of_gep(line) else { continue };
        let n = n.ok_or_else(|| format!("cannot read the callback field of generated IR line `{}`", line.trim()))?;
        if n >= RT_BASE {
            need_rt = need_rt.max((n - RT_BASE) as u32 + 1);
        } else {
            need = need.max(n as u32 + 1);
        }
    }
    Ok((need, need_rt))
}

pub fn generate_llvm_module(
    stmts: &[Stmt],
    annotations: &AstAnnotations,
) -> Option<(String, Vec<FnExport>)> {
    generate_llvm_module_with(stmts, annotations, owned::owned_test_from_env())
}

/// [`generate_llvm_module`] の本体。`owned_test` は試験用のフラグ（object_memory_plan.md 3-9・`owned.rs`）: 真なら `let` / `mut` のオブジェクトを
/// 持っているポインタでも持ち、後始末の経路を通す（動作は変えない）。偽なら生成 IR はフラグを入れる前と同じ。
fn generate_llvm_module_with(
    stmts: &[Stmt],
    annotations: &AstAnnotations,
    owned_test: bool,
) -> Option<(String, Vec<FnExport>)> {
    let top_overloads = overloaded_names(stmts);

    // ⚠ 収集の**順序**が emit 順（＝生成 IR）を決める。最上位は `stmts` 順、
    //    メソッドはクラス本体順 — #82 で畳んだときもこの順序は変えていない。
    let plain_fns = call_args::plain_functions(stmts);
    let plain_methods = call_args::plain_methods(stmts);
    let dispatch = std::rc::Rc::new(expr::dispatch::DispatchTables::new(stmts));
    // 入れ子の `fn` の持ち上げ（2-24・`lift.rs`）: 先に全部求めておく（下の対象の並びが借りる）
    let mut lifts: HashMap<*const Stmt, Vec<lift::Lifted>> = HashMap::new();
    for s in stmts {
        let fns: Vec<(&Stmt, String)> = match s {
            Stmt::FnDef { name, .. } => vec![(s, name.clone())],
            Stmt::ClassDef { name: class_name, body: class_body, template_params, .. } if template_params.is_empty() => class_body
                .iter()
                .filter_map(|m| match m {
                    Stmt::FnDef { name, .. } => Some((m, method_symbol(class_name, name))),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        };
        for (f, symbol) in fns {
            if let Stmt::FnDef { params, body, .. } = f {
                if let Some(l) = lift::lift_nested_fns(&symbol, params, body, annotations) {
                    lifts.insert(f as *const Stmt, l);
                }
            }
        }
    }
    let mut lifted_calls: lift::LiftedCalls = HashMap::new();
    // trait / protocol の仮引数の具体化（3-4 の ⅰ）: 変種の仮引数を持つので `eligible` より先に置く
    let spec_plan: spec::SpecPlan;
    let mut eligible: Vec<EligibleFn> = Vec::new();
    let lifted_names = |s: &Stmt| -> HashSet<&str> {
        lifts.get(&(s as *const Stmt)).map(|l| l.iter().map(|x| x.name).collect()).unwrap_or_default()
    };
    for s in stmts {
        match s {
            Stmt::FnDef { .. } | Stmt::GenDef { .. } => {
                if let Some(e) = eligible_fn(s, None, &plain_fns, &lifted_names(s))
                    .filter(|e| !top_overloads.contains(e.orig_name) && ffi_embeddable(e, annotations))
                {
                    push_with_lifted(&mut eligible, e, lifts.get(&(s as *const Stmt)), &plain_fns, &mut lifted_calls);
                }
            }
            Stmt::ClassDef { name: class_name, body: class_body, template_params, .. } => {
                if !template_params.is_empty() { continue; }
                let overloads = overloaded_names(class_body);
                for method_stmt in class_body {
                    if let Some(e) = eligible_fn(method_stmt, Some(class_name), &plain_fns, &lifted_names(method_stmt))
                        .filter(|e| !overloads.contains(e.orig_name) && ffi_embeddable(e, annotations))
                    {
                        push_with_lifted(&mut eligible, e, lifts.get(&(method_stmt as *const Stmt)), &plain_fns, &mut lifted_calls);
                    }
                }
            }
            // ⚠ これは `Stmt` を歩く **5 本目の walker**（#59 の `decl_names` は
            //    「束縛する名前」だけを強制化しており、ここは対象外）。
            //    **関数を含みうる `Stmt` variant を足したらここも見ること** —
            //    `_ => {}` なので何も強制されない（既知の穴・#82 で明記した）。
            _ => {}
        }
    }

    if eligible.is_empty() { return None; }
    // `len(f(..))` と書かれた `str` を返す関数の `$len` の変種（object_memory_plan.md 3-1 の ⅴ の ⑤）
    let len_fns = len_variant::len_variants(&eligible, &lifted_calls);
    eligible.extend(len_fns);
    // trait / protocol の仮引数を具体化した変種（3-4 の ⅰ・`spec.rs`）
    spec_plan = spec::plan(&eligible, stmts, annotations, &lifted_calls);
    let spec_fns = spec_plan.eligible_fns(&eligible);
    eligible.extend(spec_fns);
    let spec_calls = std::rc::Rc::new(spec_plan.calls.clone());
    let spec_dispatch = std::rc::Rc::new(spec_plan.dispatch.clone());

    // Collect typed field information for all classes in the module.
    // class_fields_ord: declaration-order Vec (used for _fast ABI signatures)
    // class_fields:     HashMap for O(1) field-type lookup
    // all_class_fields: all instance fields (incl. class-typed) for flat SWD leaf collection
    let class_fields_ord: HashMap<String, Vec<(String, Ty)>> = stmts.iter()
        .filter_map(|s| {
            if let Stmt::ClassDef { name, body, .. } = s {
                let fields: Vec<(String, Ty)> = body.iter()
                    .filter_map(|stmt| {
                        if let Stmt::Field { name: fname, type_ann, .. } = stmt {
                            let ty = ann_ty(Some(type_ann.as_str()));
                            if ty != Ty::Handle { Some((fname.clone(), ty)) } else { None }
                        } else { None }
                    })
                    .collect();
                if fields.is_empty() { None } else { Some((name.clone(), fields)) }
            } else { None }
        })
        .collect();
    let class_fields: HashMap<String, HashMap<String, Ty>> = class_fields_with_traits(stmts, &class_fields_ord);
    // All instance fields (including class-typed) for every non-template class.
    let all_class_fields: HashMap<String, Vec<(String, String)>> = stmts.iter()
        .filter_map(|s| {
            if let Stmt::ClassDef { name, body, template_params, .. } = s {
                if !template_params.is_empty() { return None; }
                let fields: Vec<(String, String)> = body.iter()
                    .filter_map(|stmt| {
                        if let Stmt::Field { name: fname, type_ann, kind, .. } = stmt {
                            if matches!(kind, crate::ast::FieldKind::Mut | crate::ast::FieldKind::Let) {
                                Some((fname.clone(), type_ann.clone()))
                            } else { None }
                        } else { None }
                    })
                    .collect();
                Some((name.clone(), fields))
            } else { None }
        })
        .collect();

    // raw レイアウトを持つクラスの静的なレイアウト（8-3）。テンプレートのクラスは対象外（`all_class_fields` と同じ）
    let raw_classes: HashMap<String, crate::interpreter::value::StaticRawClass> = stmts.iter()
        .filter_map(|s| match s {
            Stmt::ClassDef { name, bases, body, template_params, .. } if template_params.is_empty() => {
                crate::interpreter::value::static_class_layout(bases, body).map(|l| (name.clone(), l))
            }
            _ => None,
        })
        .collect();
    let slot_classes = static_slot_classes(stmts);
    // DLL に出すクラスの型記述子（3-19 の ⅲ）。関数の生成が型記述子の名前を使う（3-19 の ⅳ）ので先に決める
    // モジュールの最上位の文が束縛する名前（組み込みの名前を定義し直したもの・import した名前は組み込みの型記述子で指さない・3-20 の ⅴ）
    let toplevel_names = std::rc::Rc::new(crate::type_check::names::collect_toplevel_bindings(stmts));
    let class_descs = std::rc::Rc::new(class_descs::module_class_descs(stmts, &raw_classes, &slot_classes, &toplevel_names));
    // `__copy__` を持つクラス（3-1 の ⅳ の ②・`GenCtx::copy_hook_classes`）
    let copy_hook_classes: HashSet<String> = stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::ClassDef { name, body, .. }
                if body.iter().any(|m| matches!(m, Stmt::FnDef { name: f, .. } if f == "__copy__")) =>
            {
                Some(name.clone())
            }
            _ => None,
        })
        .collect();

    // 作りたての値が何も共有しないクラス（3-11 の ⅵ・`GenCtx::fresh_unshared_classes`）
    let fresh_unshared_classes: HashSet<String> = stmts
        .iter()
        .filter_map(|s| match s {
            Stmt::ClassDef { name, bases, body, template_params, .. }
                if bases.is_empty()
                    && template_params.is_empty()
                    && body.iter().all(|m| match m {
                        Stmt::Field { default: Some(d), .. } => plain_literal(d),
                        _ => true,
                    }) =>
            {
                Some(name.clone())
            }
            _ => None,
        })
        .collect();

    // `__freeze__` を持ちうるクラス（3-10 の ⅱ・`GenCtx::freeze_hook_classes`）
    let freeze_hook_classes = freeze_hook_classes(stmts);

    let module_fns: HashSet<String> = eligible.iter().map(|f| f.symbol.clone()).collect();
    let fn_sigs: HashMap<String, FnSig> = eligible.iter().map(|f| {
        (f.symbol.clone(), FnSig {
            ret: if f.is_gen { Ty::Handle } else { ann_ty(f.return_type) },
            param_mutabilities: f.params.iter().map(|p| p.mutable).collect(),
            param_tys: f.params.iter()
                .map(|p| if f.is_gen { Ty::Handle } else { ann_ty(p.type_ann.as_deref()) })
                .collect(),
            fast_flat: f.params.iter()
                .map(|p| fast_flat_class(p, f.class_name.as_deref(), f.body, &class_fields_ord))
                .collect(),
        })
    }).collect();

    // fast_fns: symbols that will get a _fast variant (have at least one flattened class param).
    let fast_fns: HashSet<String> = eligible.iter()
        .filter(|f| !f.is_gen && !len_variant::is_len_variant(&f.symbol) && fn_sigs[&f.symbol].fast_flat.iter().any(Option::is_some))
        .map(|f| f.symbol.clone())
        .collect();

    // ハンドルを作りうる関数の集合を不動点で決める（9-2）。呼ぶ側を呼ばれる側より先に生成することもあるので、楽観的に
    // 空から始め、作りうると分かった関数を足して作り直す（集合は増える一方なので関数の数 + 1 回で止まる）。前の反復の
    // 生成は捨てる（文字列の定数・IC のセルの番号がずれない）。
    // ポインタで呼ぶ変種（7-14）も同じループで決める: 候補を全部あると見込んで生成し、本体がコールバックを要して作れなかった
    // 関数を外して作り直す（呼ぶ側が無い `@X_blk` を呼ばないように）。外すと呼ぶ側の高速パスが消えるだけで、積む箇所の
    // 数は変わらない（低速パスは今までの呼び出しそのもの）ので、`pushing` の不動点とぶつからない。
    let blk_sigs: HashMap<String, BlkSig> = eligible.iter()
        .filter(|f| !len_variant::is_len_variant(&f.symbol))
        .filter_map(|f| blk_sig_of(f, &raw_classes, &slot_classes).map(|s| (f.symbol.clone(), s)))
        .collect();
    let mut blk_ok: HashSet<String> = blk_sigs.keys().cloned().collect();
    // ポインタで呼ぶ変種の本体がたどる子（3-1 の ⅵ の ④）も同じ不動点で増やす: 空から始め、見つけた子を足す
    let mut blk_reqs: HashMap<String, Vec<BlkChildReq>> = HashMap::new();
    let mut pushing: HashSet<String> = HashSet::new();
    // `raise` しうる関数の集合（known_bugs.md #28）も同じ不動点で決める: 楽観的に空から始め、本体が `raise` する関数と、
    // その関数を直接呼んで確かめを出した関数を足して作り直す（集合は増える一方なので止まる）
    let mut failing: HashSet<String> = HashSet::new();
    // あふれだけでエラーになる関数（speed_plan.md 3-15）も同じ不動点で増やす
    let mut overflow: HashSet<String> = HashSet::new();
    // 作りたての値を返す関数（2-6）も空から始めて増やす
    let mut fresh_fns: HashSet<String> = HashSet::new();
    // 自分で巻き戻す `@f_own`（3-14 の ⅴ）も空から始める
    let mut own_rewinding: HashSet<String> = HashSet::new();
    // エラーを積みうる関数・その中で直接の呼び出しが自分に戻るもの（known_bugs.md #53）も同じ不動点で増やす
    let mut cb_fns: HashSet<String> = HashSet::new();
    let mut rec_fns: HashSet<String> = HashSet::new();
    let mut pre_lists: HashMap<String, Vec<(String, String)>> = HashMap::new();
    // ブロックも受け取る仮引数（3-24 の ⅲ）も空から始める
    let mut arg_blk_params: HashMap<String, Vec<Option<String>>> = HashMap::new();
    let slot_fields = std::rc::Rc::new(slot_fields_of(stmts, &raw_classes));
    // ループ変数をピン留めのスロットで持てるかの判定に使う、`self` を外へ出さないメソッド（3-1 の ⅱ の ⑤）
    let pinned_safe = {
        let methods: Vec<(String, String, &[Stmt])> = eligible
            .iter()
            .filter(|f| f.params.first().is_some_and(|p| p.name == "self"))
            .filter_map(|f| Some((f.symbol.clone(), f.class_name.clone()?, f.body)))
            .collect();
        std::rc::Rc::new(pinned::pinned_safe_methods(&methods, &method_symbol))
    };
    // `self` のハンドルが 0 でありうるメソッド（3-24 の ⅹⅵ・`self_zero.rs`）: 最初の反復で候補を決め、本体が外れたものを外す
    let mut zero_self: Option<HashSet<String>> = None;
    let mut ctx = loop {
        let mut ctx = GenCtx::new(&module_fns, &fn_sigs, &class_fields, &class_fields_ord, &all_class_fields, &fast_fns, annotations);
        ctx.owned_test = owned_test;
        ctx.pushing_fns = pushing.clone();
        ctx.own_rewinding_fns = own_rewinding.clone();
        ctx.failing_fns = failing.clone();
        ctx.overflow_fns = overflow.clone();
        ctx.fresh_fns = fresh_fns.clone();
        ctx.cb_fns = cb_fns.clone();
        ctx.rec_fns = rec_fns.clone();
        ctx.pre_lists = pre_lists.clone();
        ctx.arg_blk_params = arg_blk_params.clone();
        ctx.raw_classes = raw_classes.clone();
        ctx.slot_classes = slot_classes.clone();
        ctx.class_descs = class_descs.clone();
        ctx.toplevel_names = toplevel_names.clone();
        ctx.copy_hook_classes = copy_hook_classes.clone();
        ctx.fresh_unshared_classes = fresh_unshared_classes.clone();
        ctx.freeze_hook_classes = freeze_hook_classes.clone();
        ctx.slot_fields = slot_fields.clone();
        ctx.plain_fns = plain_fns.clone();
        ctx.plain_methods = plain_methods.clone();
        ctx.dispatch = dispatch.clone();
        ctx.lifted_calls = std::rc::Rc::new(lifted_calls.clone());
        ctx.spec_calls = spec_calls.clone();
        ctx.spec_dispatch = spec_dispatch.clone();
        ctx.blk_sigs = blk_sigs.clone();
        ctx.blk_ok = blk_ok.clone();
        ctx.blk_reqs = blk_reqs.clone();
        ctx.pinned_safe = pinned_safe.clone();
        ctx.self_block_fns = eligible
            .iter()
            .filter(|f| !f.is_gen && f.params.first().is_some_and(|p| p.name == "self"))
            .filter(|f| f.class_name.as_deref().is_some_and(|c| ctx.block_readable_class(c)))
            .map(|f| f.symbol.clone())
            .collect();
        ctx.zero_self_fns = zero_self
            .get_or_insert_with(|| {
                eligible
                    .iter()
                    .filter(|f| !f.is_gen && self_zero::zero_self_candidate(f.params, f.body, ctx.self_block_fns.contains(&f.symbol)))
                    .map(|f| f.symbol.clone())
                    .collect()
            })
            .clone();
        // 戻り値を持っているポインタで返す自由関数（3-10 の ⅳ）。ポインタで受け取る仮引数の判定（スロットへの格納の右辺のメソッド・3-10 の ⅻ）が使うので先に
        // `return g(..)` で同じ形の関数を返す関数も含める（3-10 の ⅹ・最大の不動点）
        let own_cands = eligible
            .iter()
            // メソッドも（3-10 の ⅻ・`__init__` は戻り値の注釈がクラスでないので外れる）
            .filter(|f| !f.is_gen && !len_variant::is_len_variant(&f.symbol))
            .filter_map(|f| {
                ctx.owned_ret_shape(f.return_type, f.params, f.body, f.class_name.as_deref()).map(|c| (f.symbol.clone(), c))
            })
            .collect();
        ctx.owned_ret_fns = owned_returns::owned_ret_fixpoint(own_cands);
        // ポインタで受け取る `let` 仮引数（3-10 の ⅲ）
        ctx.addr_params = eligible
            .iter()
            .filter(|f| !f.is_gen)
            .filter_map(|f| {
                let cls = f.class_name.as_deref();
                let v: Vec<Option<String>> = f.params.iter().map(|p| ctx.addr_param_class(p, f.params, f.body, cls)).collect();
                v.iter().any(Option::is_some).then(|| (f.symbol.clone(), v))
            })
            .collect();
        // ポインタで受け取る数の `list` の `mut` 仮引数（3-11 の ⅲ・自由関数だけ）: 値は注釈（`list[float]` / `list[int]`）。呼ぶ側は `mut` のポインタで持つ
        // 数の `list` のローカルを写さずに渡す（共有）
        for f in eligible.iter().filter(|f| !f.is_gen && f.class_name.is_none()) {
            let cands = ctx.addr_list_param_candidates(f.params, f.body);
            for (i, p) in f.params.iter().enumerate() {
                if !p.mutable || !cands.contains_key(&p.name) {
                    continue;
                }
                let v = ctx.addr_params.entry(f.symbol.clone()).or_insert_with(|| vec![None; f.params.len()]);
                v[i] = p.type_ann.clone();
            }
        }
        // ポインタで受け取る `str` の仮引数（3-13 の ⅱ）: 値は `str`。呼ぶ側はポインタで持つ `str` のローカル・仮引数の領域を渡す。メソッドも
        // （3-24 の ⅸ・VM から呼ぶ入口 `_tlv` は引数の配列のボックスのポインタを領域として渡す）
        for f in eligible.iter().filter(|f| !f.is_gen) {
            let cands = ctx.str_param_candidates(f.params, f.body, f.class_name.as_deref());
            for (i, p) in f.params.iter().enumerate() {
                if !cands.contains(&p.name) {
                    continue;
                }
                let v = ctx.addr_params.entry(f.symbol.clone()).or_insert_with(|| vec![None; f.params.len()]);
                v[i] = Some("str".to_string());
            }
        }
        // `str` を呼ぶ側の領域へ書く自由関数（3-13 の ⅲ）。ポインタで受け取る `str` の仮引数（ローカルの候補が使う）を決めた後で
        let str_fns: Vec<(String, &[crate::ast::Param], &[Stmt], Option<&str>)> = eligible
            .iter()
            .filter(|f| !f.is_gen && f.class_name.is_none() && !len_variant::is_len_variant(&f.symbol))
            .map(|f| (f.symbol.clone(), f.params, f.body, f.return_type))
            .collect();
        // 領域で持つローカルの候補は `str_ret_fns` に頼る（`k = word(i)` の `k`）ので、注釈が `str` の全部から始め、変わらなくなるまで縮める
        ctx.str_ret_fns = str_fns.iter().filter(|f| f.3.map(str::trim) == Some("str")).map(|f| f.0.clone()).collect();
        loop {
            let next: HashSet<String> = ctx.str_ret_fixpoint(&str_fns).intersection(&ctx.str_ret_fns).cloned().collect();
            if next.len() == ctx.str_ret_fns.len() {
                break;
            }
            ctx.str_ret_fns = next;
        }
        // 数の `tuple` を呼ぶ側の領域へ書く自由関数（3-27 の ⅹ）
        ctx.tup_ret_fns = ctx.tup_ret_candidates(&str_fns);
        // そのうち `mut` の仮引数（3-10 の ⅶ・呼ぶ側は `mut` のポインタで持つローカルを写さずに渡す）
        ctx.mut_addr_params = eligible
            .iter()
            .filter(|f| ctx.addr_params.contains_key(&f.symbol))
            .flat_map(|f| {
                let v = &ctx.addr_params[&f.symbol];
                f.params
                    .iter()
                    .enumerate()
                    .filter(|(i, p)| p.mutable && v.get(*i).is_some_and(Option::is_some))
                    .map(|(i, _)| (f.symbol.clone(), i))
                    .collect::<Vec<_>>()
            })
            .collect();

        // 組み込み関数を隠しうる最上位の名前（5-2）
        for s in stmts {
            crate::decl_names::each_declared_name(s, &mut |n, origin, _| {
                use crate::decl_names::DeclOrigin as D;
                ctx.top_names.insert(n.to_string());
                // 値の束縛（型検査が宣言の型と値を照合したもの）。import した名前・分解の束縛は入れない
                if matches!(origin, D::Let | D::Mut) {
                    ctx.top_vars.insert(n.to_string());
                }
            });
        }

        for f in &eligible {
            // Set current_class so field reads on 'self' are type-specialised.
            ctx.current_class = f.class_name.clone();
            ctx.cur_src_fn = f.orig_name.to_string();
            if f.is_gen {
                ctx.emit_gen_fn(&f.symbol, f.params, f.body);
            } else {
                ctx.emit_fn(&f.symbol, f.params, f.return_type, f.body);
            }
            ctx.current_class = None;
        }
        let rec_found = recursive_fns(&ctx.fn_calls, &ctx.fn_has_cb);
        let mut reqs_next = blk_reqs.clone();
        for (f, r) in &ctx.blk_reqs_found {
            merge_blk_reqs(reqs_next.entry(f.clone()).or_default(), r);
        }
        reqs_next.retain(|_, r| !r.is_empty());
        if ctx.fn_pushes == pushing
            && ctx.fn_own_rewinds == own_rewinding
            && ctx.fn_has_cb == cb_fns
            && rec_found == rec_fns
            && ctx.fn_fails == failing
            && ctx.fn_overflows == overflow
            && ctx.blk_evicted.is_empty()
            && ctx.zero_self_evicted.is_empty()
            && reqs_next == blk_reqs
            && ctx.pre_found == pre_lists
            && ctx.arg_blk_found == arg_blk_params
            && ctx.fn_returns_fresh == fresh_fns
        {
            break ctx;
        }
        pushing = ctx.fn_pushes.clone();
        own_rewinding = ctx.fn_own_rewinds.clone();
        failing = ctx.fn_fails.clone();
        overflow = ctx.fn_overflows.clone();
        fresh_fns = ctx.fn_returns_fresh.clone();
        cb_fns = ctx.fn_has_cb.clone();
        rec_fns = rec_found;
        // ポインタを受け取る変種の配列（7-19）: 本体の生成だけで決まる（呼ぶ側が `_pre` を呼ぶかに依らない）ので、次の反復で止まる
        pre_lists = ctx.pre_found.clone();
        // ブロックも受け取る仮引数（3-24 の ⅲ）: 本体が領域を持つかで決まる（呼ぶ側が渡すかに依らない）
        arg_blk_params = ctx.arg_blk_found.clone();
        blk_reqs = reqs_next;
        for s in &ctx.blk_evicted {
            blk_ok.remove(s);
        }
        if let Some(z) = zero_self.as_mut() {
            for s in &ctx.zero_self_evicted {
                z.remove(s);
            }
        }
    };

    // ── 統一 typed ABI 変種（{name}_typed）の生成 ──────────────────────────────
    // 候補: トップレベル関数で、全パラメータが `let` かつ int/float 注釈、
    //       戻り値も int/float のもの。
    // 本体がコールバックを要した場合は生成を破棄し、その関数を typed 集合から外して
    // 呼び出し元も含め再コンパイルする（fixpoint）。
    let typed_candidates: Vec<&EligibleFn> = eligible.iter()
        .filter(|f| {
            f.class_name.is_none()
                && !f.is_gen
                && !len_variant::is_len_variant(&f.symbol)
                && matches!(ann_ty(f.return_type), Ty::Int | Ty::Float)
                && f.params.iter().all(|p| {
                    !p.mutable && matches!(ann_ty(p.type_ann.as_deref()), Ty::Int | Ty::Float)
                })
        })
        .collect();

    ctx.typed_sigs = typed_candidates.iter()
        .map(|f| {
            (
                f.symbol.clone(),
                (
                    f.params.iter().map(|p| ann_ty(p.type_ann.as_deref())).collect::<Vec<Ty>>(),
                    ann_ty(f.return_type),
                ),
            )
        })
        .collect();
    ctx.typed_ok = typed_candidates.iter().map(|f| f.symbol.clone()).collect();

    let mut typed_defs: Vec<String> = Vec::new();
    loop {
        typed_defs.clear();
        let mut evicted: Vec<String> = Vec::new();
        for f in &typed_candidates {
            if !ctx.typed_ok.contains(&f.symbol) {
                continue;
            }
            ctx.cur_src_fn = f.orig_name.to_string();
            match ctx.emit_fn_typed(&f.symbol, f.params, f.return_type, f.body) {
                Some(def) => typed_defs.push(def),
                None => evicted.push(f.symbol.clone()),
            }
        }
        if evicted.is_empty() {
            break;
        }
        // 破棄されたシンボルを呼んでいた typed 関数も無効になるため再コンパイル
        for s in evicted {
            ctx.typed_ok.remove(&s);
        }
    }
    let typed_count = typed_defs.len();
    for def in &typed_defs {
        ctx.fn_defs.push_str(def);
    }
    if typed_count > 0 {
        eprintln!("NativeLib: {typed_count} typed entry point(s) (zero-TLS ABI)");
    }

    // 属性型解決の「自前導出 vs 注釈」内訳（#16 段階 c-2 の検証用・既定では無出力）。
    if std::env::var("AR_ANNOT_DIFF").is_ok_and(|v| !v.is_empty()) {
        eprintln!(
            "AnnotDiff(table): resolved={} interned={}",
            annotations.resolved_len(), annotations.intern_len()
        );
        let s = &ctx.attr_stats;
        eprintln!(
            "AnnotDiff(attr): agree={} conflict={} legacy_only={} annot_only={} neither={}",
            s.agree, s.conflict, s.legacy_only, s.annot_only, s.neither
        );
        eprintln!("AnnotLocals: slot_indexed_reads={}", ctx.slot_reads);
        let e = &ctx.expr_stats;
        eprintln!(
            "AnnotDiff(handle-fallback with concrete annotation): attr={}i/{}f subscript={}i/{}f call={}i/{}f other={}i/{}f",
            e.attr.int, e.attr.float,
            e.subscript.int, e.subscript.float,
            e.call.int, e.call.float,
            e.other.int, e.other.float
        );
        let i = &ctx.ident_stats;
        eprintln!(
            "AnnotIdent(handle-fallback of identifier reads): slot_typed={} slot_handle={} name_typed={} name_handle={} global_ref={} | annot_only={} annot_boxed={} annot_none={}",
            i.slot_typed, i.slot_handle, i.name_typed, i.name_handle, i.global_ref,
            i.annot_only, i.annot_boxed, i.annot_none
        );
    }

    let header = if cfg!(target_os = "windows") {
        module_header()
            .replace("define void @ar_init(", "define dllexport void @ar_init(")
            .replace("define void @ar_init_runtime(", "define dllexport void @ar_init_runtime(")
    } else {
        module_header().to_string()
    };

    // モジュールのクラスの型記述子（3-19 の ⅲ）。名前の文字列は `str_globals` に入るので、それより先に作る
    let class_descs = class_descs::class_descs_ir(&mut ctx, cfg!(target_os = "windows"));

    let mut module = String::new();
    module.push_str(&header);
    // 公開の入口が状態を返す形の印（object_memory_plan.md 4-1 の ⅱ）。exe はこの記号のある DLL の `_tl` / `_tlb` / `_tlv` を状態を返す形で呼ぶ
    // （C / C++ / Rust の中継の DLL は持たない・値を返す形のまま）
    module.push_str(&format!("\n@{ENTRY_STATUS_SYMBOL} = {}constant i32 1, align 4\n", export_attr()));
    module.push_str(&ctx.str_globals);
    module.push_str(&class_descs);
    module.push_str(&ctx.fn_defs);
    // 確保と解放の関数（3-23）は `str` のボックスを放す `@_ar_text_drop`（`text_ops`）を使うので、先に求める
    let heap_fns = heap_ops::heap_helpers(&ctx.fn_defs);
    // 文字列の操作の関数（3-22）は `@_ar_int_len` を使うので、数える関数の要否はそれも含めて決める
    let text_fns = text_ops::text_helpers(&format!("{}{heap_fns}", ctx.fn_defs));
    if text_fns.is_empty() {
        module.push_str(&len_variant::len_helpers(&ctx.fn_defs));
    } else {
        module.push_str(&len_variant::len_helpers(&format!("{}{text_fns}", ctx.fn_defs)));
        module.push_str(&text_fns);
    }
    module.push_str(&heap_fns);
    module.push_str(&coll_inline::coll_helpers(&ctx.fn_defs));
    module.push_str(&self_rewind::rewind_helpers(&ctx.fn_defs));

    let exports: Vec<FnExport> = eligible.iter()
        .filter(|f| !f.internal)
        .map(|f| FnExport {
            name:       f.orig_name.to_string(),
            n_params:   f.params.len(),
        })
        .collect();

    // 引用符なしで書けない記号名（具体化したテンプレート・ASCII でない名前）を直す（3-25 の ⅲ）
    let module = mangle_ir_symbols(module, eligible.iter().map(|f| f.symbol.as_str()));
    Some((module, exports))
}

mod blk;
mod class_descs;
use blk::{blk_sig_of, merge_blk_reqs, BlkChildReq, BlkSig};
mod call_args;
mod context;
mod lift;
mod len_variant;
mod text_ops;
mod heap_ops;
mod spec;
mod coll_inline;
mod dict_inline;
mod pinned;
mod num;
mod owned;
mod owned_locals;
mod cursor_locals;
mod field_views;
mod owned_returns;
mod owned_stores;
mod owned_dicts;
mod tag_dispatch;
mod tuple_locals;
mod bytes_views;
mod fn_aliases;
mod owned_lists;
mod str_locals;
mod str_views;
mod str_returns;
mod tup_returns;
mod status_ret;
mod str_fields;
mod tagged_stores;
mod tagged_views;
mod type_tests;
mod obj_lists;
mod self_rewind;
mod self_zero;
mod text_runs;
mod text_cmp;
mod text_repeat;
mod cb_census;
pub(crate) use cb_census::{cb_census_tsv, cb_count_instrument, cb_name_kind};
mod expr;
mod stmt;
mod function;

#[cfg(test)]
mod tests;
// 持っているポインタの後始末の経路（object_memory_plan.md 3-9・`owned.rs`）
#[cfg(test)]
mod owned_tests;
// trait / protocol の仮引数の具体化（object_memory_plan.md 3-4 の ⅰ・`spec.rs`）
#[cfg(test)]
mod spec_tests;

/// 写さない値のリテラル（数・文字列・真偽・`None`・数の符号反転）か（実行時の `Interpreter::is_plain_scalar` の静的なコピー・3-11 の ⅵ）。
fn plain_literal(e: &Expr) -> bool {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None => true,
        Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand, .. } => matches!(**operand, Expr::Int(_) | Expr::Float(_)),
        _ => false,
    }
}
