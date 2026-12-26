// trait_info.rs — `trait` の宣言のうち、継ぐクラスの仕上げが使うもの。
//
// パーサ・展開器・別のモジュールの trait の書き直し（`trait_home.rs`）が使う。

use crate::ast::{FieldKind, Stmt, TemplateParam};

/// `trait` 宣言のうち、**後続のクラス定義が必要とする情報**だけを抜き出したもの。
///
/// ⚠ 元は 3 要素タプルだったが、デフォルト実装（`default_methods`）を運ぶ必要が出たので
/// 名前付きにした。要素が増えたときタプルの位置で覚える必要がなくなる。
#[derive(Clone)]
pub(crate) struct TraitInfo {
    pub(crate) template_params: Vec<TemplateParam>,
    /// `(name, kind, type_ann, has_default)`
    pub(crate) fields: Vec<(String, FieldKind, String, bool)>,
    /// **本体が `...` の仮想メソッド**名。クラスは必ず override しなければならない
    /// （`collect_trait_fields_and_check_virtuals` が検査する）。
    pub(crate) virtual_methods: Vec<String>,
    /// **本体を持つメソッド（デフォルト実装）。** クラスが同名を定義していなければ
    /// クラス本体へ注入する（`inject_trait_default_methods`）。
    ///
    /// ⚠ 注入は**パース時**に行う。`exec_trait_def` は trait のメソッド本体を保持しないので
    /// 実行時に引き継ぐ先が無く、これが無いと「宣言はできるが呼べない」状態になっていた。
    pub(crate) default_methods: Vec<Stmt>,
    /// 本体に展開で増えるメンバー（`!装飾子`・配置メタ関数の呼び出し）があるか（open_bugs.md #60）。立っていれば、上の 3 つは
    /// 展開器が trait の本体を展開した後に作り直し（`meta_expand` の `Stmt::TraitDef` のアーム）、この trait を継ぐクラスの仕上げも
    /// 展開の後へ回す（[`crate::parser::classes::class_finalize_deferred`]）。
    pub(crate) deferred: bool,
}

/// 本体に展開で増えるメンバー（`!装飾子` の付いたメンバー・配置メタ関数の呼び出し）があるか。
pub(crate) fn body_has_expansions(body: &[Stmt]) -> bool {
    body.iter().any(|s| matches!(s, Stmt::MetaDecorated { .. } | Stmt::Expr(_, ..)))
}

/// trait の本体から、クラスの仕上げが使う情報（フィールド・仮想メソッド・本体を持つメソッド）を集める。
///
/// **本体を持つメソッド（デフォルト実装）**は、クラスが同名を定義していなければクラス本体へ注入する（`inject_trait_default_methods`）。
/// ⚠ `exec_trait_def` は trait のメソッド本体を保持しないので、実行時に引き継ぐ先が無い。
///   これが無いと「trait にデフォルト実装を書けるが呼べない」状態になる（実バグ）。
pub(crate) fn trait_info_from_body(
    template_params: &[TemplateParam],
    body: &[Stmt],
    deferred: bool,
) -> TraitInfo {
    // フィールド情報（名前・種別・型・デフォルト有無）
    let fields: Vec<(String, FieldKind, String, bool)> = body
        .iter()
        .filter_map(|s| match s {
            Stmt::Field { name, kind, type_ann, default, .. } => {
                Some((name.clone(), kind.clone(), type_ann.clone(), default.is_some()))
            }
            _ => None,
        })
        .collect();
    // 仮想メソッド（is_abstract: true）の名前
    let virtual_methods: Vec<String> = body
        .iter()
        .filter_map(|s| match s {
            Stmt::FnDef { name, is_abstract: true, .. } => Some(name.clone()),
            _ => None,
        })
        .collect();
    // `gen` のメソッドはいつも本体を持つ（open_bugs.md の #37。以前は `fn` だけを集め、`gen` の既定のメソッドはクラスに入らなかった）
    let default_methods: Vec<Stmt> = body
        .iter()
        .filter(|s| matches!(s, Stmt::FnDef { is_abstract: false, .. } | Stmt::GenDef { .. }))
        .cloned()
        .collect();
    TraitInfo { template_params: template_params.to_vec(), fields, virtual_methods, default_methods, deferred }
}
