// type_check/registry/signature.rs — 仮引数の宣言から [`FnSig`] を作る（収集パスとレジストリで同じ規則）。

use crate::ast::Param;
use crate::type_check::types::{FnSig, InferredType};

/// `FnSig` に載せる**通常パラメータ**か（可変長・`**kwargs` は除く）。
///
/// ⚠⚠ `params` / `param_mutable` / `required_count` は**すべてこの述語で絞る**こと（B11）。
/// 別々に書くと並びがずれ、`mut` パラメータの検査が**別の引数を見る**。
/// 以前は同じクロージャを 4 箇所に書いていた。
fn is_normal_param(p: &Param) -> bool {
    !p.variadic && !is_py_kwargs_param(p)
}

/// ★ Python の `**kwargs` 番兵パラメータかどうか。
///
/// Python の関数のスタブ（`py_stub_extract`）は `**kwargs` を Arrow の識別子にできない名前のパラメータとして出す。
/// これは「任意のキーワード引数を受ける」フラグであって**位置引数のスロットではない**ので、
/// シグネチャの引数列からも必要数からも外す。
fn is_py_kwargs_param(p: &Param) -> bool {
    p.name == crate::ast::PY_KWARGS_PARAM
}

/// ★ 引数の個数が**開いている**シグネチャか（`*args` か `**kwargs` を持つ）。
///
/// `FnSig` は個数固定の引数列しか表せないので、開いている場合は
/// `variadic_type` を立てて**上限なし**として扱わせる（`call_check.rs` の個数照合）。
/// これをしないと `f(1, 2, 3)` が `takes 1 argument(s) but 3 were given` という
/// **嘘のエラー**になる。
fn has_open_arity(params: &[Param]) -> bool {
    params.iter().any(|p| p.variadic || is_py_kwargs_param(p))
}

/// `fn` / `gen` の仮引数からシグネチャを作る。`resolve` は注釈の型を protocol の型へ読み替える（ビルダーとレジストリで同じ規則）。
/// `arrow_source` は `TypeRegistryBuilder::arrow_source`（検査器が作る入れ子の関数は Arrow のソース）。
/// ⚠ 入れ子の関数のシグネチャは検査器が `TypeRegistry::sig_of` で作る（1-7）。ここと**同じ関数**を通すこと。
pub(super) fn sig_from(
    params: &[Param],
    ret: Option<InferredType>,
    resolve: &dyn Fn(InferredType) -> InferredType,
    arrow_source: bool,
) -> FnSig {
    let variadic_param = params.iter().find(|p| p.variadic);
    let open_arity = has_open_arity(params);
    FnSig {
        // ⚠ `params` と**同じ絞り込み**で並べること（B11）。
        param_mutable: params
            .iter()
            .filter(|p| is_normal_param(p))
            .map(|p| p.mutable)
            .collect(),
        params: params
            .iter()
            .filter(|p| is_normal_param(p))
            .map(|p| {
                let ty = p
                    .type_ann
                    .as_deref()
                    .and_then(InferredType::from_ann)
                    .map(resolve);
                (p.name.clone(), ty)
            })
            .collect(),
        required_count: params
            .iter()
            .filter(|p| is_normal_param(p) && p.default.is_none())
            .count(),
        return_type: ret,
        // ⚠ `**kwargs` しか無い場合も**上限なし**にしたいので、
        //   型が取れなくても `Any` を入れて `Some` にする。
        variadic_type: variadic_param
            .and_then(|p| p.type_ann.as_deref().and_then(InferredType::from_ann))
            .or(if open_arity { Some(InferredType::Any) } else { None }),
        variadic_keyword_only: arrow_source,
        mut_receiver: false,
        decorated: false,
        literal_defaults: params
            .iter()
            .filter(|p| is_normal_param(p))
            .map(|p| match p.default.as_ref() {
                Some(crate::ast::Expr::Int(n)) => Some(crate::ast::ConstLit::Int(*n)),
                Some(crate::ast::Expr::Float(f)) => Some(crate::ast::ConstLit::Float(*f)),
                Some(crate::ast::Expr::Bool(b)) => Some(crate::ast::ConstLit::Bool(*b)),
                _ => None,
            })
            .collect(),
    }
}
