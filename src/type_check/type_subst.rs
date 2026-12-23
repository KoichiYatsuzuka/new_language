// type_check/type_subst.rs — 型の中の名前: 型引数の置き換え・名前を含むかの判定。

use super::types::{FnTypeParam, InferredType};

/// 型の中の `Self` を、クラスの型 `instance`（レシーバの型・いまのクラス）で読む置き換えの表（[`subst_type_params`] に渡す）。
pub(crate) fn self_subst(instance: InferredType) -> std::collections::HashMap<String, InferredType> {
    std::collections::HashMap::from([("Self".to_string(), instance)])
}

/// 型の中の**テンプレート型変数を具体型へ置換**する（`T` → `int`、`list[T]` → `list[int]`）。
///
/// 実体化呼び出し `Box[int]("s")` の引数を検査するには、シグネチャに書かれた `T` を
/// 呼び出し点の型引数へ写す必要がある。置換表に無い名前はそのまま残す。
pub(crate) fn subst_type_params(
    ty: &InferredType,
    map: &std::collections::HashMap<String, InferredType>,
) -> InferredType {
    use InferredType as T;
    let rec = |t: &T| Box::new(subst_type_params(t, map));
    match ty {
        T::NamedInstance(n) => map.get(n).cloned().unwrap_or_else(|| ty.clone()),
        // `Self` は表の "Self" で置き換える（メソッドの呼び出しの結果をレシーバのクラスで読む・open_bugs.md の #37）
        T::SelfType => map.get("Self").cloned().unwrap_or_else(|| ty.clone()),
        T::GenericInstance { name, args } => T::GenericInstance {
            name: name.clone(),
            args: args.iter().map(|a| subst_type_params(a, map)).collect(),
        },
        // 総称の protocol の型引数（`Holder[T]` の要求を `Holder[int]` で読む・6-5）
        T::Protocol(name, args) => {
            T::Protocol(name.clone(), args.iter().map(|a| subst_type_params(a, map)).collect())
        }
        T::PyList(t) => T::PyList(rec(t)),
        T::PySet(t) => T::PySet(rec(t)),
        T::PyDict(k, v) => T::PyDict(rec(k), rec(v)),
        T::ListOf(t) => T::ListOf(rec(t)),
        T::FixedListOf(t) => T::FixedListOf(rec(t)),
        T::ListLikeOf(t) => T::ListLikeOf(rec(t)),
        T::SetOf(t) => T::SetOf(rec(t)),
        T::FrozenSetOf(t) => T::FrozenSetOf(rec(t)),
        T::TypeValOf(t) => T::TypeValOf(rec(t)),
        T::DictOf(k, v) => T::DictOf(rec(k), rec(v)),
        T::Result(a, b) => T::Result(rec(a), rec(b)),
        T::Union(ts) => T::Union(ts.iter().map(|t| subst_type_params(t, map)).collect()),
        T::Intersection(ts) => {
            T::Intersection(ts.iter().map(|t| subst_type_params(t, map)).collect())
        }
        T::Tuple(ts) => T::Tuple(ts.iter().map(|t| subst_type_params(t, map)).collect()),
        // ⚠ 関数型・イテレータ型の内側も置換する（タスク 2-15）。抜けていたので
        //   `fn adder[T](..) -> function[T]->T` の `adder[int](1)` が `function[T]->T` のまま
        //   外へ出て、`f(2)` が「`T` を期待したのに `int`」という偽のエラーになっていた（実測）。
        T::IteratorOf(t) => T::IteratorOf(rec(t)),
        T::Function { params, return_type, mutates_immutable } => T::Function {
            mutates_immutable: mutates_immutable.clone(),
            params: params.as_ref().map(|ps| {
                ps.iter()
                    .map(|p| FnTypeParam {
                        ty: subst_type_params(&p.ty, map),
                        ..p.clone()
                    })
                    .collect()
            }),
            return_type: rec(return_type),
        },
        _ => ty.clone(),
    }
}

/// `ty` が `names` のいずれかを**クラス名の位置**に含むか（再帰）。
pub(crate) fn mentions_any_name(ty: &InferredType, names: &[String]) -> bool {
    match ty {
        InferredType::NamedInstance(n) => names.iter().any(|p| p == n),
        InferredType::GenericInstance { args, .. } => {
            args.iter().any(|a| mentions_any_name(a, names))
        }
        InferredType::ListOf(t)
        | InferredType::FixedListOf(t)
        | InferredType::ListLikeOf(t)
        | InferredType::SetOf(t)
        | InferredType::FrozenSetOf(t)
        | InferredType::IteratorOf(t)
        | InferredType::TypeValOf(t) => mentions_any_name(t, names),
        InferredType::DictOf(k, v) => {
            mentions_any_name(k, names) || mentions_any_name(v, names)
        }
        InferredType::Result(a, b) => {
            mentions_any_name(a, names) || mentions_any_name(b, names)
        }
        InferredType::Union(ts) | InferredType::Intersection(ts) | InferredType::Tuple(ts) => {
            ts.iter().any(|t| mentions_any_name(t, names))
        }
        _ => false,
    }
}

/// 型アノテーション付き変数宣言の型を解決する。
/// アノテーションがプロトコル名の場合、RHS 型の適合チェックを行い Protocol 型を返す。
/// 型の中の `Never`（⊥）を `Any` へ開く（D-11 / U-6・タスク 4.1）。
///
/// 空コレクションリテラルの要素型は `Never` だが、**注釈が無い束縛**ではそのまま
/// 残すと「要素を足せない空リスト」になる。既定値として上端 `Any` へ開く。
/// ⚠ 注釈がある場合は注釈が勝つので開く必要はない（`Never` は何へでもアップキャスト可）。
pub(crate) fn open_never_to_any(ty: InferredType) -> InferredType {
    use InferredType as T;
    let rec = |t: &T| Box::new(open_never_to_any(t.clone()));
    match &ty {
        T::Never => T::Any,
        T::ListOf(t) => T::ListOf(rec(t)),
        T::FixedListOf(t) => T::FixedListOf(rec(t)),
        T::ListLikeOf(t) => T::ListLikeOf(rec(t)),
        T::SetOf(t) => T::SetOf(rec(t)),
        T::FrozenSetOf(t) => T::FrozenSetOf(rec(t)),
        T::DictOf(k, v) => T::DictOf(rec(k), rec(v)),
        T::Tuple(ts) => T::Tuple(
            ts.iter().map(|t| open_never_to_any(t.clone())).collect(),
        ),
        // `Ok(x)` / `Err(x)` の片側（open_bugs.md の #44）は `Unresolved` へ開く（`Any` にすると、注釈の無い
        // `mut r = Ok(1)` のエラーの側の値を使う式が全部 `OperationOnAny` になる。以前は `Ok(..)` 全体が `Unresolved`）
        T::Result(a, b) => {
            let open = |t: &T| Box::new(if *t == T::Never { T::Unresolved } else { open_never_to_any(t.clone()) });
            T::Result(open(a), open(b))
        }
        _ => ty,
    }
}
