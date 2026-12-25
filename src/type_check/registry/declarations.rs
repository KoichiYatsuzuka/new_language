// type_check/registry/declarations.rs — 宣言の本体（クラス・trait・protocol）を読んで、登録する表の中身を作る。
//
// 収集パスの状態は使わない（本体の AST だけで決まる）。登録するのは `TypeRegistryBuilder`。

use std::collections::{HashMap, HashSet};

use super::signature::sig_from;
use crate::ast::{Accessibility, FieldKind, Param, Stmt};
use crate::type_check::types::{FnSig, InferredType, ProtocolField, ProtocolInfo, ProtocolMethod};

/// クラスの本体のメンバー（メソッドのシグネチャは [`class_methods`]）。
#[derive(Default)]
pub(super) struct ClassMembers {
    /// フィールド名 → 可変か。
    pub(super) fields: HashMap<String, bool>,
    /// フィールド名 → 種別と型。
    pub(super) field_details: HashMap<String, (FieldKind, InferredType)>,
    /// `public` でないメンバーのアクセス指定。
    pub(super) access: HashMap<String, Accessibility>,
    /// `static` のメソッド名。
    pub(super) static_methods: HashSet<String>,
    pub(super) class_method_names: HashSet<String>,
}

/// trait の本体のメンバー。
#[derive(Default)]
pub(super) struct TraitMembers {
    pub(super) methods: HashMap<String, Vec<FnSig>>,
    pub(super) fields: HashMap<String, (FieldKind, InferredType)>,
    /// `public` でないフィールドのアクセス指定。
    pub(super) access: HashMap<String, Accessibility>,
}

/// クラスのメソッドのシグネチャ。最上位の関数（`TypeRegistryBuilder::sig_of`）と違い、注釈を protocol の型へ読み替えず、既定値の値も
/// 持たない（呼ぶ側に焼き入れない・call_speed_plan.md 5-1）。
fn method_sig(params: &[Param], ret: Option<InferredType>, arrow_source: bool) -> FnSig {
    FnSig { literal_defaults: Vec::new(), ..sig_from(params, ret, &|t| t, arrow_source) }
}

/// `gen` の呼び出しの型（`generator[T]`・産出型を書いていなければ素の `generator`）。
fn generator_type(yield_type: Option<&str>) -> InferredType {
    yield_type
        .and_then(InferredType::from_ann)
        .map(|t| InferredType::IteratorOf(Box::new(t)))
        .unwrap_or_else(|| InferredType::NamedInstance("generator".to_string()))
}

/// クラスの本体のメソッドのシグネチャ。`arrow_source` は `TypeRegistryBuilder::arrow_source`。
pub(super) fn class_methods(body: &[Stmt], arrow_source: bool) -> HashMap<String, Vec<FnSig>> {
    let mut cls_methods: HashMap<String, Vec<FnSig>> = HashMap::new();
    for s in body.iter() {
        if let Stmt::FnDef {
            name: mname,
            template_params,
            params,
            return_type,
            ..
        } = s
        {
            let storage_name = if mname == "__cast__" && !template_params.is_empty() {
                format!("__cast__[{}]", template_params[0].name)
            } else {
                mname.clone()
            };
            let sig = method_sig(params, return_type.as_deref().and_then(InferredType::from_ann), arrow_source);
            cls_methods.entry(storage_name).or_default().push(sig);
        }
        // ⚠⚠ **`gen` メソッドがここに登録されていなかった**（既存のドリフト）。
        //    `Stmt::GenDef` はクラス本体に置けるのに、この収集が `Stmt::FnDef` しか
        //    見ていなかったため、`b.each()` が `'Bag' has no member 'each'` になる。
        //    ⚠ **純 Arrow の `gen` メソッドでも再現**する（`import[py]` 固有ではない）。
        //    ⚠ 呼び出しの戻り値は**産出型ではなくジェネレータ**。産出型が書いてあれば
        //      `generator[T]`（`IteratorOf`・フェーズ10 10-7）、無ければ素の `generator`。
        //      以前は常に素の `generator` で、`for x in b.each():` の `x` に型が付かなかった。
        if let Stmt::GenDef {
            name: mname,
            params,
            yield_type,
            ..
        } = s
        {
            let sig = method_sig(params, Some(generator_type(yield_type.as_deref())), arrow_source);
            cls_methods.entry(mname.clone()).or_default().push(sig);
        }
    }
    cls_methods
}

/// クラスの本体のフィールド・アクセス指定・`static` のメソッド。
pub(super) fn class_members(body: &[Stmt]) -> ClassMembers {
    let mut out = ClassMembers::default();
    for s in body.iter() {
        match s {
            Stmt::Field {
                name: fname,
                kind,
                type_ann,
                access,
                ..
            } => {
                // ⚠⚠ **`StaticMut` も可変**（タスク 1.2）。`static mut name: T` の仕様は
                //    「全インスタンスで共有される**可変**セル。インスタンス経由・
                //    クラス名経由どちらでもアクセス・**代入可能**」（`ast.rs` の
                //    `FieldKind::StaticMut` の doc）。
                //    ここで `Mut` だけを可変と数えていたため、インスタンス経由の代入
                //    `c.n = 5` が `cannot assign to immutable field 'n'` で塞がれていた。
                //    ⚠ **実行時は実装済み**（`attrs.rs` が `inst_class.static_vars` を
                //    更新する）＝静的検査だけが塞いでいる層の食い違いだった。
                //    露見しなかったのは、例題が `Registry.entry_count`（クラス名経由）
                //    でしか代入しておらず、インスタンス経由を書いた例題が 1 本も
                //    無かったため。
                let mutable = matches!(kind, FieldKind::Mut | FieldKind::StaticMut);
                out.fields.insert(fname.clone(), mutable);
                let fty = InferredType::from_ann(type_ann)
                    .unwrap_or(InferredType::Unresolved);
                out.field_details.insert(fname.clone(), (kind.clone(), fty));
                if *access != Accessibility::Public {
                    out.access.insert(fname.clone(), access.clone());
                }
            }
            Stmt::FnDef {
                name: mname,
                is_static,
                is_class_method,
                access,
                ..
            } => {
                if *access != Accessibility::Public {
                    out.access.insert(mname.clone(), access.clone());
                }
                if *is_static {
                    out.static_methods.insert(mname.clone());
                }
                if *is_class_method {
                    out.class_method_names.insert(mname.clone());
                }
            }
            // ⚠ `gen` メソッドのアクセス指定。`Stmt::GenDef` に `is_static` は
            //   無い（Arrow の `gen` に `static` 形が無い）ので access だけ拾う。
            Stmt::GenDef {
                name: mname,
                access,
                ..
            } => {
                if *access != Accessibility::Public {
                    out.access.insert(mname.clone(), access.clone());
                }
            }
            _ => {}
        }
    }
    out
}

/// trait の本体のメソッドのシグネチャとフィールド（Intersection の適合の検査に使う）。
pub(super) fn trait_members(body: &[Stmt], arrow_source: bool) -> TraitMembers {
    let mut out = TraitMembers::default();
    for s in body.iter() {
        match s {
            Stmt::FnDef { name: mname, params, return_type, .. } => {
                let variadic_param = params.iter().find(|p| p.variadic);
                let sig = FnSig {
                    // 既定値の値は持たない（呼ぶ側に焼き入れない・call_speed_plan.md 5-1）
                    literal_defaults: Vec::new(),
                    // ⚠ `params` と**同じ絞り込み**で並べること（B11）。
                    param_mutable: params.iter().filter(|p| !p.variadic).map(|p| p.mutable).collect(),
                    params: params
                        .iter()
                        .filter(|p| !p.variadic)
                        .map(|p| (p.name.clone(), p.type_ann.as_deref().and_then(InferredType::from_ann)))
                        .collect(),
                    required_count: params.iter().filter(|p| !p.variadic && p.default.is_none()).count(),
                    return_type: return_type.as_deref().and_then(InferredType::from_ann),
                    variadic_type: variadic_param.and_then(|p| p.type_ann.as_deref().and_then(InferredType::from_ann)),
                    variadic_keyword_only: arrow_source,
                    mut_receiver: false,
                    decorated: false,
                };
                out.methods.entry(mname.clone()).or_default().push(sig);
            }
            // `gen` の既定のメソッド（open_bugs.md の #37）
            Stmt::GenDef { name: mname, params, yield_type, .. } => {
                let sig = method_sig(params, Some(generator_type(yield_type.as_deref())), arrow_source);
                out.methods.entry(mname.clone()).or_default().push(sig);
            }
            Stmt::Field { name: fname, kind, type_ann, access, .. } => {
                let ty = InferredType::from_ann(type_ann).unwrap_or(InferredType::Unresolved);
                out.fields.insert(fname.clone(), (kind.clone(), ty));
                if *access != Accessibility::Public {
                    out.access.insert(fname.clone(), access.clone());
                }
            }
            _ => {}
        }
    }
    out
}

/// protocol の本体のフィールドとメソッドの要求。`positional_only` は引数の名前を比べない組み込みの protocol（6-7）。
pub(super) fn protocol_info(body: &[Stmt], positional_only: bool) -> ProtocolInfo {
    let mut fields = Vec::new();
    let mut methods = Vec::new();
    for s in body.iter() {
        match s {
            Stmt::Field { name: fname, kind, type_ann, .. } => {
                let ty = InferredType::from_ann(type_ann)
                    .unwrap_or(InferredType::Unresolved);
                fields.push(ProtocolField {
                    name: fname.clone(),
                    kind: kind.clone(),
                    ty,
                });
            }
            Stmt::FnDef { name: mname, params, return_type, .. } => {
                let ret = return_type
                    .as_deref()
                    .and_then(InferredType::from_ann)
                    .unwrap_or(InferredType::Unresolved);
                let method_params: Vec<(String, bool, InferredType)> = params
                    .iter()
                    .filter(|p| p.name != "self")
                    .map(|p| {
                        let ty = p
                            .type_ann
                            .as_deref()
                            .and_then(InferredType::from_ann)
                            .unwrap_or(InferredType::Unresolved);
                        // 組み込みの protocol の引数は位置だけで渡す（名前は空・照合で比べない・6-7）
                        let pname = if positional_only { String::new() } else { p.name.clone() };
                        (pname, p.mutable, ty)
                    })
                    .collect();
                methods.push(ProtocolMethod {
                    name: mname.clone(),
                    params: method_params,
                    mut_receiver: params.first().is_some_and(|p| p.name == "self" && p.mutable),
                    return_type: ret,
                });
            }
            _ => {}
        }
    }
    ProtocolInfo { fields, methods }
}
