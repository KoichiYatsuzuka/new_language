// parser/classes/annotations.rs — 型の注釈の綴りの比べ方（合成した `__init__` と見分けられるか）。

use crate::parser::types::split_top_level;

/// 仮引数の型 `param`（注釈が無ければ `None`）とフィールドの型 `field` が、オーバーロードの選び方で確かに見分けられないか
/// （型検査の `param_types_overlap` が必ず重なりと判定する組の一部）: 同じ型（[`canonical_ann`]）・注釈が無いか `Any`・
/// 容器の外側の種類が同じ（`list[A]` と `list[B]`。`list_like` は `list` / `fixed_list` と）・`Union` のどれかの型がそうなる。
/// 違うクラスどうし・trait / protocol は、型の表が無いと決められないので数えない（呼ぶ側の doc）。
pub(super) fn ann_indistinguishable(param: Option<&str>, field: &str) -> bool {
    let Some(param) = param else { return true };
    certainly_overlap(&canonical_ann(param), &canonical_ann(field))
}

/// [`ann_indistinguishable`] の本体（[`canonical_ann`] で揃えた綴りどうし）。
fn certainly_overlap(a: &str, b: &str) -> bool {
    if a == b || a == "Any" || b == "Any" {
        return true;
    }
    if let Some(xs) = union_members(a) {
        return xs.iter().any(|x| certainly_overlap(x, b));
    }
    if let Some(ys) = union_members(b) {
        return ys.iter().any(|y| certainly_overlap(a, y));
    }
    match (container_kind(a), container_kind(b)) {
        (Some(ka), Some(kb)) => ka & kb != 0,
        _ => false,
    }
}

/// `Union[..]`（揃えた綴り）の型の並び。
fn union_members(s: &str) -> Option<Vec<&str>> {
    let inner = s.strip_prefix("Union[")?.strip_suffix(']')?;
    Some(split_top_level(inner, ','))
}

/// 実行時のオーバーロードの選び方が外側の種類だけで見る容器の、種類の集まり（ビット・`type_check/overload_groups.rs` の
/// `runtime_kinds` の容器の部分と同じ）。容器でなければ `None`。
fn container_kind(s: &str) -> Option<u32> {
    const LIST: u32 = 1;
    const FIXED_LIST: u32 = 1 << 1;
    const DICT: u32 = 1 << 2;
    const SET: u32 = 1 << 3;
    const FROZENSET: u32 = 1 << 4;
    const TUPLE: u32 = 1 << 5;
    const PY_LIST: u32 = 1 << 6;
    const PY_DICT: u32 = 1 << 7;
    const PY_SET: u32 = 1 << 8;
    let head = s.split('[').next().unwrap_or(s);
    Some(match head {
        "list" => LIST,
        "fixed_list" => FIXED_LIST,
        "list_like" => LIST | FIXED_LIST,
        "dict" => DICT,
        "set" => SET,
        "frozenset" => FROZENSET,
        "tuple" => TUPLE,
        "py_list" => PY_LIST,
        "py_dict" => PY_DICT,
        "py_set" => PY_SET,
        _ => return None,
    })
}

/// 型の注釈を、同じ型なら同じ文字列になる形にする（[`super::finalize::init_sig_matches`] の比べ方）: 空白を除き、`Union` / `Intersection` の
/// 型の並びを並べ替えて重なりを除き、`Option[X]` を `Union[X, None]` にする（`InferredType::from_ann` と同じ読み方）。入れ子の型の
/// 引数（`list[Union[str, int]]`）にも同じことをする。ほかの綴り（関数型 `function[..]->T` など）は空白を除くだけ。
fn canonical_ann(ann: &str) -> String {
    let compact: String = ann.chars().filter(|c| !c.is_whitespace()).collect();
    canonical_compact(&compact)
}

/// [`canonical_ann`] の本体（空白を除いた綴り）。`名前[引数, ..]` の形で、最初の `[` と最後の `]` が対になるときだけ引数を見る。
fn canonical_compact(s: &str) -> String {
    let Some(open) = s.find('[') else { return s.to_string() };
    if !s.ends_with(']') || matching_bracket(s, open) != Some(s.len() - 1) {
        return s.to_string();
    }
    let head = &s[..open];
    let mut args: Vec<String> = split_top_level(&s[open + 1..s.len() - 1], ',').into_iter().map(canonical_compact).collect();
    let head = match head {
        "Option" => {
            args.push("None".to_string());
            "Union"
        }
        h => h,
    };
    if matches!(head, "Union" | "Intersection") {
        args.sort();
        args.dedup();
    }
    format!("{head}[{}]", args.join(","))
}

/// `s` の `open` の位置の `[` と対になる `]` の位置。
fn matching_bracket(s: &str, open: usize) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in s.char_indices().skip_while(|&(i, _)| i < open) {
        match c {
            '[' | '(' => depth += 1,
            ']' | ')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod init_sig_tests {
    use super::{ann_indistinguishable, canonical_ann};

    /// 見分けられない組（合成しない）と、見分けられる・ここでは決められない組（合成する）。
    #[test]
    fn indistinguishable_params_stop_the_default_constructor() {
        let stop = [
            (Some("list[PeakSet]"), "list[list[float]]"),
            (Some("dict[str, int]"), "dict[int, str]"),
            (Some("tuple[int]"), "tuple[str, str]"),
            (Some("list_like[int]"), "fixed_list[int]"),
            (Some("Union[int, list[V]]"), "list[W]"),
            (Some("Any"), "V"),
            (None, "int"),
            (Some("Union[str, int]"), "Union[int, str]"),
        ];
        for (p, f) in stop {
            assert!(ann_indistinguishable(p, f), "{p:?} / {f}");
        }
        let keep = [
            (Some("int"), "float"),
            (Some("list[int]"), "set[int]"),
            (Some("str"), "list[str]"),
            (Some("V"), "W"),
            (Some("py_list[int]"), "list[int]"),
        ];
        for (p, f) in keep {
            assert!(!ann_indistinguishable(p, f), "{p:?} / {f}");
        }
    }

    /// 同じ型の別の綴りは同じ形になり、違う型は違う形のまま。
    #[test]
    fn canonical_ann_compares_types_not_spellings() {
        let same = [
            ("Union[int, str]", "Union[str, int]"),
            ("Union[int, None]", "Option[int]"),
            ("Union[int, int, str]", "Union[str,int]"),
            ("list[Union[str, int]]", "list[ Union[int,str] ]"),
            ("dict[str, Union[V, None]]", "dict[str, Option[V]]"),
            ("Intersection[A, B]", "Intersection[B, A]"),
            ("function[let int] -> int", "function[let int]->int"),
        ];
        for (a, b) in same {
            assert_eq!(canonical_ann(a), canonical_ann(b), "{a} / {b}");
        }
        let different = [
            ("Union[int, str]", "Union[int, float]"),
            ("list[int]", "list[str]"),
            ("tuple[int, str]", "tuple[str, int]"),
            ("dict[str, int]", "dict[int, str]"),
            ("int", "float"),
        ];
        for (a, b) in different {
            assert_ne!(canonical_ann(a), canonical_ann(b), "{a} / {b}");
        }
    }
}
