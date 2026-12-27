// type_check/call_check/arg_names.rs — 名前つき引数と仮引数の対応: 無い名前・二重の指定・抜けた必須の引数（open_bugs.md #194）。

use super::*;

/// 呼び出しの引数を仮引数に割り当てられない理由（最初に見つけた 1 つ）。
pub(super) enum ArgNameFault {
    /// `.0` 番目の引数の名前 `.1` の仮引数が無い
    Unknown(usize, String),
    /// `.0` 番目の引数が、もう値を渡した仮引数 `.1` を指す
    Twice(usize, String),
    /// 必須の仮引数 `.0` に値が無い
    Missing(String),
}

/// 引数の名前 `keys`（位置引数は `None`）を、仮引数 `params`（名前と、必須か）に割り当てる。
///
/// 例: `params = [("x", true), ("y", false)]` のとき、`[None, Some("x")]` は `Twice(1, "x")`、`[Some("y")]` は `Missing("x")`、
/// `[Some("z")]` は `Unknown(0, "z")`
pub(super) fn arg_name_fault<'k>(params: &[(&str, bool)], keys: impl Iterator<Item = Option<&'k str>>) -> Option<ArgNameFault> {
    let mut given = vec![false; params.len()];
    let mut positional = 0usize;
    for (i, key) in keys.enumerate() {
        let at = match key {
            Some(k) => match params.iter().position(|(n, _)| *n == k) {
                Some(at) => at,
                None => return Some(ArgNameFault::Unknown(i, k.to_string())),
            },
            None => {
                positional += 1;
                positional - 1
            }
        };
        // 余分な位置引数は個数の検査が見る
        if let Some(slot) = given.get_mut(at) {
            if std::mem::replace(slot, true) {
                return Some(ArgNameFault::Twice(i, params[at].0.to_string()));
            }
        }
    }
    let missing = params.iter().zip(&given).find(|((_, required), given)| *required && !**given);
    missing.map(|((n, _), _)| ArgNameFault::Missing(n.to_string()))
}

impl FnSig {
    /// 引数の名前 `keys` を、このシグネチャの仮引数（先頭の `implicit` 個 = 暗黙の `self` / `cls` を除く）に割り当てられない理由。
    /// 名前つき引数が無ければ見ない（個数の検査で足りる）。
    ///
    /// ⚠ 外部言語・組み込みの可変長（`**kwargs`）は、知らない名前も受けるので見ない。Arrow のソースでないシグネチャ（Python の
    ///   `def f(a=1, *, b)`）は、どの仮引数が必須かを個数でしか持たないので、抜けは見ない（呼び先がエラーにする）。
    pub(super) fn arg_name_fault<'k>(&self, implicit: usize, keys: impl Iterator<Item = Option<&'k str>> + Clone) -> Option<ArgNameFault> {
        if self.accepts_extra_positional() || !keys.clone().any(|k| k.is_some()) {
            return None;
        }
        let params: Vec<(&str, bool)> = self
            .params
            .iter()
            .enumerate()
            .skip(implicit)
            .map(|(i, (n, _))| (n.as_str(), self.variadic_keyword_only && i < self.required_count))
            .collect();
        arg_name_fault(&params, keys)
    }
}

impl TypeChecker {
    /// [`ArgNameFault`] をエラーにする。`exprs` は引数の式（`keys` と同じ順）。
    pub(super) fn report_arg_name_fault(&mut self, func_name: &str, fault: ArgNameFault, exprs: &[Option<&Expr>]) {
        let func_name = func_name.to_string();
        let (at, kind) = match fault {
            ArgNameFault::Unknown(i, arg_name) => (Some(i), CallError::UnknownKeywordArg { func_name, arg_name }),
            ArgNameFault::Twice(i, param_name) => (Some(i), CallError::ArgGivenTwice { func_name, param_name }),
            ArgNameFault::Missing(param_name) => (None, CallError::MissingArg { func_name, param_name }),
        };
        let expr = at.and_then(|i| exprs.get(i).copied().flatten());
        self.report_error_at_opt(expr, StaticTypeError { kind: TypeErrorKind::Call(kind), span: None });
    }

    /// 個数の合う候補 `sigs` のうち、引数の名前も合うもの。1 つも無ければ、最初の候補の理由をエラーにして空を返す。
    pub(super) fn sigs_with_arg_names(
        &mut self,
        func_name: &str,
        sigs: Vec<FnSig>,
        implicit: usize,
        keys: &[Option<&str>],
        exprs: &[Option<&Expr>],
    ) -> Vec<FnSig> {
        let mut first = None;
        let fits: Vec<FnSig> = sigs
            .into_iter()
            .filter(|s| match s.arg_name_fault(implicit, keys.iter().copied()) {
                None => true,
                Some(fault) => {
                    first.get_or_insert(fault);
                    false
                }
            })
            .collect();
        if let (true, Some(fault)) = (fits.is_empty(), first) {
            self.report_arg_name_fault(func_name, fault, exprs);
        }
        fits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_first_fault() {
        let params = [("x", true), ("y", false)];
        let fault = |keys: &[Option<&str>]| match arg_name_fault(&params, keys.iter().copied()) {
            None => "ok".to_string(),
            Some(ArgNameFault::Unknown(i, n)) => format!("unknown {i} {n}"),
            Some(ArgNameFault::Twice(i, n)) => format!("twice {i} {n}"),
            Some(ArgNameFault::Missing(n)) => format!("missing {n}"),
        };
        assert_eq!(fault(&[None]), "ok");
        assert_eq!(fault(&[Some("y"), Some("x")]), "ok");
        assert_eq!(fault(&[Some("z")]), "unknown 0 z");
        assert_eq!(fault(&[None, Some("x")]), "twice 1 x");
        assert_eq!(fault(&[Some("x"), Some("x")]), "twice 1 x");
        assert_eq!(fault(&[Some("y")]), "missing x");
        assert_eq!(fault(&[None, None, None]), "ok", "extra positional arguments are the count check's");
    }
}
