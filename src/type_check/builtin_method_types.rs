// type_check/builtin_method_types.rs — 組み込みの値のメソッドと属性の型（型だけで決まり、検査の状態を見ない）。

use super::types::InferredType;

/// 組み込みコレクションのメソッドの**戻り値型**（分かるものだけ）。
///
/// ⚠⚠ **以前は何も返していなかった**ので `d.keys()` が `Unresolved` になり、
/// `let s: str = d.keys()` が**黙って通って**いた（実測）。`Unresolved` は下流で
/// 万能受容体として振る舞うため、検査がそこで消える。
///
/// ⚠ とくに `d.items()` に型が付くと `for k, v in d.items():` のループ変数へ
/// **キー型・値型がそのまま届く**（`Tuple([K, V])` の位置対応）。付いていないと
/// `Any` 止まりになり、`k + str(v)` のような普通の式が明示ダウンキャストを要求される。
///
/// ⚠ 判らないものは `None`（従来どおり）。ここで嘘の型を返さないこと。
pub(crate) fn builtin_collection_method_return(
    recv_ty: &InferredType,
    method: &str,
    args: &[(Option<String>, InferredType)],
) -> Option<InferredType> {
    use InferredType as T;
    match (recv_ty, method) {
        (T::Bytes, "decode") => return Some(T::Str),
        // `Ptr[T]`（3-3）。できない組み合わせは `check_ptr_method` が報告する
        (T::Ptr(_), "release") => return Some(T::None),
        (T::Ptr(e), "to_list") => return e.list_elem().map(|t| T::ListOf(Box::new(t))),
        (T::Ptr(e), "to_bytes") if e.is_char() => return Some(T::Bytes),
        _ => {}
    }
    if let Some(r) = py_collection_method_return(recv_ty, method, args) {
        return r;
    }
    // 表（`builtin_method_sigs`）では書けない形（引数で結果が変わる・レシーバの型そのもの・嘘の型になる）を先に決める。
    match (recv_ty, method) {
        // 結果がレシーバの部分集合になるもの（`copy` / `intersection` / `difference`）はレシーバと同じ型（素の `set` / `dict` も）
        (T::SetOf(_) | T::FrozenSetOf(_) | T::Set | T::FrozenSet, "copy" | "intersection" | "difference")
        | (T::DictOf(..) | T::Dict | T::ListOf(_) | T::List, "copy") => return Some(recv_ty.clone()),
        // ⚠ `union` / `symmetric_difference` は引数の要素が混ざる（引数は任意のイテラブル・個数も可変）ので
        //   返さない（嘘の型を返さない）。表の型は表示用
        (T::SetOf(_) | T::FrozenSetOf(_) | T::Set | T::FrozenSet, "union" | "symmetric_difference") => return None,
        // 要素の型が分からない空のリスト（`list[⊥]`）の `pop` は今までどおり
        (T::ListOf(e), "pop") if matches!(**e, T::Never | T::Unresolved) => return None,
        // 既定値で結果が変わる `get` / `pop` / `setdefault` は下（引数を見る）
        (T::DictOf(..) | T::Dict, "get" | "pop" | "setdefault") => {}
        _ => {
            if let Some(t) = table_method_return(recv_ty, method) {
                return Some(t);
            }
        }
    }
    // `list_like` のメソッド（表に無い種類）: `append` と反復だけ
    if let T::ListLikeOf(elem) = recv_ty {
        return match method {
            "append" => Some(T::None),
            "__iter__" => Some(T::IteratorOf(elem.clone())),
            _ => None,
        };
    }
    // 既定値で結果が変わる dict の `get` / `pop` / `setdefault`（ほかの dict のメソッドは表・上の `table_method_return`）
    let v = match recv_ty {
        T::DictOf(_, v) => (**v).clone(),
        // 要素型を持たない素の `dict`。容器の形だけは判るので `Any` を入れる。
        T::Dict => T::Any,
        _ => return None,
    };
    // 既定値つきの `get` / `pop` / `setdefault`（タスク 3-6）: 既定値が値の型と同じならその型、`None` なら `Option[V]`、
    // 違えば両方の `Union`。
    let or_default = |d: &T| -> T {
        match d {
            _ if *d == v || matches!(d, T::Never) || matches!(v, T::Any) => v.clone(),
            T::None => T::Union(vec![v.clone(), T::None]),
            other => T::Union(vec![v.clone(), other.clone()]),
        }
    };
    let positional: Vec<&T> = args.iter().filter(|(k, _)| k.is_none()).map(|(_, t)| t).collect();
    match method {
        // 無ければ `None` を返す（`d.get(k)` は `Option[V]`）。
        "get" | "setdefault" => match positional.as_slice() {
            [_] => Some(or_default(&T::None)),
            [_, d] => Some(or_default(d)),
            _ => None,
        },
        // 無ければ `KeyError`（既定値が無いとき）。
        "pop" => match positional.as_slice() {
            [_] => Some(v),
            [_, d] => Some(or_default(d)),
            _ => None,
        },
        _ => None,
    }
}

/// 組み込みの値のメソッドの戻り値の型を表（`builtin_method_sigs`・VS Code 拡張と同じ表・open_bugs.md #66）から引く。
/// 表の型変数（`list` の `T`・`dict` の `K` / `V`・`Result` の `T` / `E`）はレシーバの型の引数に置き換える。
/// 表に無い種類・名前は `None`。
pub(crate) fn table_method_return(recv_ty: &InferredType, method: &str) -> Option<InferredType> {
    use InferredType as T;
    let (kind, args): (&str, Vec<InferredType>) = match recv_ty {
        T::Str => ("str", vec![]),
        T::Bytes => ("bytes", vec![]),
        T::ListOf(e) => ("list", vec![(**e).clone()]),
        T::FixedListOf(e) => ("fixed_list", vec![(**e).clone()]),
        T::SetOf(e) => ("set", vec![(**e).clone()]),
        T::Set => ("set", vec![T::Any]),
        T::FrozenSetOf(e) => ("frozenset", vec![(**e).clone()]),
        T::FrozenSet => ("frozenset", vec![T::Any]),
        T::DictOf(k, v) => ("dict", vec![(**k).clone(), (**v).clone()]),
        T::Dict => ("dict", vec![T::Any, T::Any]),
        T::IteratorOf(e) => ("generator", vec![(**e).clone()]),
        T::Result(ok, err) => ("Result", vec![(**ok).clone(), (**err).clone()]),
        _ => return None,
    };
    let table = super::builtin_method_sigs::table_of(kind)?;
    let sig = super::builtin_method_sigs::method_sig(kind, method)?;
    let (_, ret) = super::builtin_method_sigs::split_sig(sig);
    let ret = InferredType::from_ann(ret)?;
    let map: std::collections::HashMap<String, InferredType> =
        table.params.iter().map(|p| p.to_string()).zip(args).collect();
    Some(crate::type_check::type_subst::subst_type_params(&ret, &map))
}

/// `str` のメソッドの戻り値の型（`classes/string_methods.rs`・speed_plan.md の U-2）。表は `builtin_method_sigs`（拡張と同じ・
/// open_bugs.md #66）。テスト `str_methods_have_result_types` が、`names::BUILTIN_VALUE_METHODS` の全部の名前に型があることを確かめる。
///
/// ⚠ 以前は `encode` のほかに型が無く、`let q: int = s.split(",")` が黙って通っていた。`match` / `search` は当たらなければ
///   `None` なので `Option[str]`。
/// ⚠ 型検査は `table_method_return` を直接呼ぶ（これはテストの入口）。
#[cfg(test)]
pub(crate) fn str_method_return(method: &str) -> Option<InferredType> {
    table_method_return(&InferredType::Str, method)
}

/// `py_list` / `py_dict` / `py_set`（中身は CPython のオブジェクト・pandas_import_plan.md の D-12・2-7）のメソッドの戻り値の型。レシーバが
/// それらでなければ `None`、それらで型が決まらなければ `Some(None)`。CPython 3.12 の `list` / `dict` / `set` と同じ。
/// ⚠ `keys()` / `values()` / `items()` は CPython のビュー（Python の dict_keys など）なので、反復の要素の型だけを付ける（`generator[K]`）。
pub(crate) fn py_collection_method_return(
    recv_ty: &InferredType,
    method: &str,
    args: &[(Option<String>, InferredType)],
) -> Option<Option<InferredType>> {
    use InferredType as T;
    let positional: Vec<&T> = args.iter().filter(|(k, _)| k.is_none()).map(|(_, t)| t).collect();
    let iter_of = |t: &T| Some(T::IteratorOf(Box::new(t.clone())));
    let r = match recv_ty {
        T::PyList(e) => match method {
            "append" | "extend" | "insert" | "remove" | "reverse" | "sort" | "clear" => Some(T::None),
            "pop" => Some((**e).clone()),
            "index" | "count" => Some(T::Int),
            "copy" => Some(recv_ty.clone()),
            "__iter__" => iter_of(e),
            _ => None,
        },
        T::PySet(e) => match method {
            "add" | "discard" | "remove" | "clear" | "update" | "difference_update" | "intersection_update"
            | "symmetric_difference_update" => Some(T::None),
            "pop" => Some((**e).clone()),
            "isdisjoint" | "issubset" | "issuperset" => Some(T::Bool),
            // 結果がレシーバの部分集合になるもの。⚠ `union` / `symmetric_difference` は引数の要素が混ざる（引数は任意の
            //   イテラブル）ので、引数がすべて同じ型の `py_set` のときだけ型を付ける
            "copy" | "intersection" | "difference" => Some(recv_ty.clone()),
            "union" | "symmetric_difference" if args.iter().all(|(k, t)| k.is_none() && t == recv_ty) => {
                Some(recv_ty.clone())
            }
            "__iter__" => iter_of(e),
            _ => None,
        },
        T::PyDict(k, v) => {
            let or_default = |d: &T| -> T {
                match d {
                    _ if *d == **v || matches!(d, T::Never) || matches!(**v, T::Any) => (**v).clone(),
                    T::None => T::Union(vec![(**v).clone(), T::None]),
                    other => T::Union(vec![(**v).clone(), other.clone()]),
                }
            };
            match method {
                "keys" | "__iter__" => iter_of(k),
                "values" => iter_of(v),
                "items" => iter_of(&T::Tuple(vec![(**k).clone(), (**v).clone()])),
                "get" | "setdefault" => match positional.as_slice() {
                    [_] => Some(or_default(&T::None)),
                    [_, d] => Some(or_default(d)),
                    _ => None,
                },
                "pop" => match positional.as_slice() {
                    [_] => Some((**v).clone()),
                    [_, d] => Some(or_default(d)),
                    _ => None,
                },
                "popitem" => Some(T::Tuple(vec![(**k).clone(), (**v).clone()])),
                "copy" => Some(recv_ty.clone()),
                "update" | "clear" => Some(T::None),
                _ => None,
            }
        }
        _ => return None,
    };
    Some(r)
}

/// 型 `ty` が Arrow の list / dict / set を含むなら、写す先の Python の型（`list[int]` → `py_list[int]`・`tuple[list[int], int]`
/// → `tuple[py_list[int], int]`）。含まなければ `None`。
pub(crate) fn arrow_collection_as_python(ty: &InferredType) -> Option<InferredType> {
    use InferredType as T;
    fn conv(t: &T, changed: &mut bool) -> T {
        let mut rec = |t: &T| Box::new(conv(t, changed));
        let r = match t {
            T::ListOf(e) | T::FixedListOf(e) | T::ListLikeOf(e) => T::PyList(rec(e)),
            T::SetOf(e) => T::PySet(rec(e)),
            T::DictOf(k, v) => {
                let k = rec(k);
                T::PyDict(k, Box::new(conv(v, changed)))
            }
            T::List | T::FixedList | T::ListLike => T::PyList(Box::new(T::Any)),
            T::Set => T::PySet(Box::new(T::Any)),
            T::Dict => T::PyDict(Box::new(T::Any), Box::new(T::Any)),
            T::Tuple(ts) => return T::Tuple(ts.iter().map(|t| conv(t, changed)).collect()),
            T::Union(ts) => return T::Union(ts.iter().map(|t| conv(t, changed)).collect()),
            // 空のリテラル（`[]`）の要素は書いた人が決める
            T::Never => return T::Any,
            other => return other.clone(),
        };
        *changed = true;
        r
    }
    let mut changed = false;
    let out = conv(ty, &mut changed);
    changed.then_some(out)
}

/// 属性を読めない組み込みの値の型なら、その表示名（`int` / `list[int]` …・10-14）。
///
/// ⚠ `generator`（`NamedInstance`）・クラス・名前空間・`Any` / `Unresolved` などは対象外。
pub(crate) fn builtin_value_type(ty: &InferredType) -> Option<String> {
    use InferredType as T;
    match ty {
        T::Int
        | T::Float
        | T::Complex
        | T::Bool
        | T::Str
        | T::Bytes
        | T::None
        | T::List
        | T::ListOf(_)
        | T::FixedList
        | T::FixedListOf(_)
        | T::ListLike
        | T::ListLikeOf(_)
        | T::Dict
        | T::DictOf(_, _)
        | T::Set
        | T::SetOf(_)
        | T::FrozenSet
        | T::FrozenSetOf(_)
        | T::Tuple(_)
        | T::TupleAny
        | T::IteratorOf(_)
        | T::PyList(_)
        | T::PyDict(..)
        | T::PySet(_) => Some(ty.to_string()),
        _ => None,
    }
}

/// 組み込みの値のメソッドの表（`names::BUILTIN_VALUE_METHODS`）を引く種類の名前。`list_like` は
/// 実行時に list か fixed_list なので両方。メソッドを読めない型は空。
pub(crate) fn builtin_method_kinds(ty: &InferredType) -> &'static [&'static str] {
    use InferredType as T;
    match ty {
        T::Str => &["str"],
        T::Bytes => &["bytes"],
        T::List | T::ListOf(_) => &["list"],
        T::FixedList | T::FixedListOf(_) => &["fixed_list"],
        T::ListLike | T::ListLikeOf(_) => &["list", "fixed_list"],
        T::Dict | T::DictOf(_, _) => &["dict"],
        T::Set | T::SetOf(_) => &["set"],
        T::FrozenSet | T::FrozenSetOf(_) => &["frozenset"],
        T::IteratorOf(_) => &["generator"],
        _ => &[],
    }
}

/// 組み込みの値のメソッドとして**ありうるか**（10-14）。`false` は「実行時に必ず無い」（呼び出しは静的なエラー `NoSuchMember`）。
///
/// ⚠⚠ 以前は `str` / `list` / `dict` などの名前を「実行時に任せる」としていて、`xs.foo()`・`"a".foo()`・`(1, 2).append(3)` が
///   実行時の `AttributeError` まで通っていた（open_bugs.md の #7・2026-12-23 に静的なエラーにした）。名前の表
///   （`names::BUILTIN_VALUE_METHODS`）は値として読む形（`xs.append`）と同じ。実行時のアームを足して表に足し忘れると、
///   そのメソッドは呼べない（静的なエラーになるので、すぐに分かる）。
pub(crate) fn builtin_may_have_method(ty: &InferredType, method: &str) -> bool {
    use InferredType as T;
    // 組み込みの値の表のメンバー（`(5).__index__()` など・6-6）は呼べる（実行時は `call_builtin_member`）
    if crate::type_check::builtin_members::shape_of(ty)
        .is_some_and(|s| crate::type_check::builtin_members::has_member(s.kind, method))
    {
        return true;
    }
    match ty {
        // 実行時のメソッド呼び出し（`eval_method_call_full`）にアームが無い。
        T::Int | T::Float | T::Bool | T::None => false,
        T::Complex => matches!(method, "real" | "imag" | "angle"),
        // `list_like` は実行時に list か fixed_list なので、どちらかが持てばよい。`tuple` は表を持たない（`count` / `index` と
        // 特殊メソッドは上の `builtin_members`）。
        _ => builtin_method_kinds(ty).iter().any(|k| crate::type_check::names::is_builtin_value_method(k, method)),
    }
}

/// `py_list` / `py_dict` / `py_set` なら、メソッドの表（`names::PY_COLLECTION_METHODS`）を引く種類の名前（D-12・2-7）。
pub(crate) fn py_collection_kind(ty: &InferredType) -> Option<&'static str> {
    match ty {
        InferredType::PyList(_) => Some("py_list"),
        InferredType::PyDict(..) => Some("py_dict"),
        InferredType::PySet(_) => Some("py_set"),
        _ => None,
    }
}
