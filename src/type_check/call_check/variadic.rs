// type_check/call_check/variadic.rs — 可変長引数（`... = a, b` / `... = *xs`）の検査: 受ける候補・要素の型。

use super::arg_names::ArgNameFault;
use super::*;

/// 可変長引数（`... = a, b` / `... = *xs`）を渡す呼び出し（`given`）なら、候補 `sigs` のうち `...` を持つもの。1 つも無ければエラーにして
/// 空を返す。⚠ 以前は見なかったので、`...` の無い関数へ渡した値が黙って捨てられた（open_bugs.md #12・2026-12-29）。
pub(super) fn sigs_taking_variadic(tc: &mut TypeChecker, func_name: &str, sigs: Vec<FnSig>, given: bool, args: &[CallArg]) -> Vec<FnSig> {
    if !given || sigs.is_empty() {
        return sigs;
    }
    let taking: Vec<FnSig> = sigs.into_iter().filter(|s| s.variadic_type.is_some()).collect();
    if taking.is_empty() {
        tc.report_arg_name_fault(func_name, ArgNameFault::Unknown(0, "...".to_string()), &[TypeChecker::variadic_arg_expr(args)]);
    }
    taking
}

/// 可変長引数の要素の型（`entry` は引数の表の `"..."` の項）が、`...` の仮引数の型に合うか。
pub(super) fn check_variadic_elems(tc: &mut TypeChecker, func_name: &str, sig: &FnSig, entry: Option<&(Option<String>, InferredType)>, args: &[CallArg]) {
    let (Some((_, InferredType::ListOf(got))), Some(expected)) = (entry, &sig.variadic_type) else { return };
    // ⚠ これは**要素型同士**の比較で、仮引数への束縛ではない（実行時に `__cast__` は挟まらない）ので `Site::Other`。
    if !tc.types_compatible(got, expected, Site::Other) {
        tc.report_error_at_opt(TypeChecker::variadic_arg_expr(args), StaticTypeError {
            kind: TypeErrorKind::Call(CallError::CallArgTypeMismatch {
                func_name: func_name.to_string(),
                param_index: usize::MAX, // 可変長引数を示す特殊値
                expected: expected.clone(),
                got: (**got).clone(),
            }),
            span: None,
        });
    }
}

/// `f(... = *xs)` で渡る要素の型（`ty` は `xs` の型）。`Option[..]` の `None` は「渡さない」なので外して見る。
pub(super) fn variadic_spread_elem(tc: &mut TypeChecker, ty: &InferredType, at: &Expr) -> InferredType {
    use InferredType as IT;
    let lists: Vec<IT> = match ty {
        IT::None => Vec::new(),
        IT::Union(ms) if ms.contains(&IT::None) => ms.iter().filter(|m| **m != IT::None).cloned().collect(),
        t => vec![t.clone()],
    };
    let mut elems = Vec::with_capacity(lists.len());
    for t in &lists {
        tc.check_spread_arg(t, false, at);
        elems.push(tc.spread_elem_type(t).unwrap_or(IT::Unresolved));
    }
    match elems.is_empty() {
        true => IT::Never,
        false => tc.join_elem_types(elems),
    }
}
