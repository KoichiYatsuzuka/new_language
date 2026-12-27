// type_check/call_check/builtin_templates.rs — テンプレートの組み込み関数（`builtins.ars` の `fn sum[T](iterable: Iterable[T], start: T = 0) -> T`
// など）の呼び出しの結果の型（open_bugs.md の #201・利用者の決定 2026-12-27）。
//
// 利用者のテンプレートと違って型引数は書かず、呼び出しの引数の型から決める。宣言の仮引数の型は次の意味で読む:
// - `Iterable[T]` / `Reversible[T]`: 引数を回して出る要素が `T`（`list[T]`・`dict[T, V]`・`str`・`__iter__` を持つクラスなど）
// - `Iterator[T]`: `next` で出る値が `T`
// - 素の `T`: 渡した値の型。ほかからも `T` が出るなら合わせる（`max(xs, default = None)`）
//
// `sum` の結果の型が `float` / `complex` なら、値もそうなるように、呼ぶ関数を具体化したもの（`sum[float]`）にする。

use super::*;
use crate::type_check::binop_types::infer_binop_result;
use crate::type_check::builtins::BuiltinTemplate;

/// `T` が `Any` でも、`Any` の結果を返す関数。ほかの関数の結果は、型を付けない（`Any` の値は使う前に絞り込みが要るので、
/// `sorted(raw)` の結果を使う式が全部エラーになってしまう）。
const KEEPS_ANY: [&str; 5] = ["enumerate", "list", "set", "frozenset", "next"];

/// 要素が `elem` の `sum(xs, start)` の `T`。数どうしは広い方（`bool` は `int`）、`start` のある足し算は、足しても型が変わらないものだけ。
///
/// 例: `sum([1.5], 1)` は `float`、`sum([[1], [2]], [])` は `list[int]`、`sum(["a"], 1)` は `None`
fn sum_type(elem: &InferredType, start: Option<&InferredType>) -> Option<InferredType> {
    use InferredType as T;
    let rank = |t: &T| match t {
        T::Bool | T::Int => Some(0),
        T::Float => Some(1),
        T::Complex => Some(2),
        _ => None,
    };
    if let (Some(e), Some(s)) = (rank(elem), rank(start.unwrap_or(&T::Int))) {
        return Some([T::Int, T::Float, T::Complex][e.max(s)].clone());
    }
    match (elem, start?) {
        // 空の `[]` から始める
        (T::ListOf(_), T::ListOf(s)) if **s == T::Never => Some(elem.clone()),
        (e, s) if e == s && infer_binop_result(&BinOp::Add, s, e) == *s => Some(e.clone()),
        _ => None,
    }
}

impl TypeChecker {
    /// テンプレートの組み込み関数 `name` の呼び出しの結果の型。`T` が決まらなければ `None`。
    pub(super) fn builtin_template_return(
        &self,
        name: &str,
        decl: &BuiltinTemplate,
        arg_data: &[(Option<String>, InferredType)],
    ) -> Option<InferredType> {
        use InferredType as T;
        // 今の宣言は型引数が 1 つ（`map` は型検査器が組み立てる）
        let [type_param] = decl.type_params.as_slice() else { unreachable!("`{name}` declares one type parameter") };
        let ret = decl.ret.as_ref()?;
        let several = arg_data.iter().filter(|(k, _)| k.is_none()).count() > 1;
        let mut found = Vec::new();
        let mut positional = decl.params.iter();
        for (key, given) in arg_data {
            let shape = match (key, &decl.variadic) {
                (Some(k), _) => decl.params.iter().find(|(n, _)| n == k).map(|(_, t)| t)?,
                (None, Some(each)) => each,
                (None, None) => positional.next().map(|(_, t)| t)?,
            };
            found.extend(self.type_arg_from(shape, given, type_param, several));
        }
        let solved = match found.as_slice() {
            // `list()` など: 省いた引数の既定値は空の `[]`
            [] if arg_data.is_empty() && decl.variadic.is_none() => T::Never,
            [elem] if name == "sum" => sum_type(elem, None)?,
            [elem, start] if name == "sum" => sum_type(elem, Some(start))?,
            [T::Unresolved] if name == "enumerate" => T::Any,
            [T::Unresolved] => return None,
            [T::Any] if !KEEPS_ANY.contains(&name) => return None,
            [one] => one.clone(),
            many => self.joined(many.to_vec())?,
        };
        Some(crate::type_check::type_subst::subst_type_params(ret, &std::collections::HashMap::from([(type_param.clone(), solved)])))
    }

    /// 型 `given` の引数を、型引数 `type_param` を含む型 `shape` の仮引数に渡したときの型引数。`shape` が型引数を決めなければ `None`、
    /// 決めるはずなのに分からなければ `Unresolved`。`several` は、位置引数が 2 つ以上あるか（`min(a, b)`）。
    fn type_arg_from(&self, shape: &InferredType, given: &InferredType, type_param: &str, several: bool) -> Option<InferredType> {
        use InferredType as T;
        let is_param = |t: &T| matches!(t, T::NamedInstance(n) if n == type_param);
        match shape {
            t if is_param(t) => Some(given.clone()),
            T::GenericInstance { name, args } if args.iter().any(is_param) => Some(match name.as_str() {
                "Iterable" | "Reversible" => self.iter_element_type(given),
                "Iterator" => self.next_type(given).unwrap_or(T::Unresolved),
                other => unreachable!("builtins.ars declares a parameter of type `{other}[{type_param}]`"),
            }),
            // `min(xs)` は `Iterable[T]`、`min(a, b)` は `T`
            T::Union(ts) => {
                let member = ts.iter().find(|t| is_param(t)).filter(|_| several).or_else(|| ts.iter().find(|t| matches!(t, T::GenericInstance { .. })))?;
                self.type_arg_from(member, given, type_param, several)
            }
            _ => None,
        }
    }

    /// 組み込み関数 `name` を呼ぶ式 `func`（結果の型 `ret`）が、結果の型ごとの具体化を持つ関数なら、呼ぶ関数を具体化したものと記録する。
    /// `map(sum, xss)` のように関数の値として渡した名前も見る。
    ///
    /// 例: `let xs: list[float] = []` の `sum(xs)` は `sum[float]`（足すものが無くても `0.0`）
    pub(super) fn note_builtin_instance(&mut self, func: &Expr, args: &[CallArg], ret: &InferredType) {
        let Expr::Ident { name, node_id, .. } = func else { return };
        match name.as_str() {
            "sum" => {
                let instance = match ret {
                    InferredType::Float => Some(crate::builtin_names::FLOAT_SUM),
                    InferredType::Complex => Some(crate::builtin_names::COMPLEX_SUM),
                    _ => None,
                };
                self.annotations.set_builtin_instance(*node_id, instance);
            }
            "map" => {
                if let (Some(f), InferredType::IteratorOf(made)) = (Self::arg_expr(args, 0), ret) {
                    if matches!(f, Expr::Ident { name, .. } if name == "sum" && self.lookup(name).is_none() && self.visible_fn_sigs(name).is_none()) {
                        self.note_builtin_instance(f, &[], made);
                    }
                }
            }
            _ => {}
        }
    }
}
