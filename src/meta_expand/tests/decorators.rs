// meta_expand/tests/decorators.rs — `fn` / `class` の `@` を、メタ関数の装飾子と実行時の装飾子に分ける（`split.rs`）。

use super::*;

const PARTS: &str = concat!(
    "fn wrap(let f: function[int]->int) -> function[int]->int:\n",
    "    return f\n",
    "meta keep(m: meta_function) -> None:\n",
    "    quote m.code()\n",
    "meta twice(m: meta_function) -> None:\n",
    "    let copy = code:\n",
    "        <! m.name + \"_2\" !>\n",
    "    quote m.code() + m.code().replace_name(m.name, copy)\n",
    "pre text_of(m: meta_function) -> Code:\n",
    "    return m.code()\n",
);

/// `src` を [`PARTS`] の後で展開し、名前が `f` で始まる関数と、残った装飾子の名前を並べる。
fn left(src: &str) -> Vec<(String, Vec<String>)> {
    let out = expand(&format!("{PARTS}{src}")).expect("expand");
    let of = |st: &Stmt| match st {
        Stmt::FnDef { name, decorators, .. } if name.starts_with('f') => {
            Some((name.clone(), decorators.iter().map(decorator_label).collect()))
        }
        _ => None,
    };
    out.iter().filter_map(of).collect()
}

const DECL: &str = "fn f(let x: int) -> int:\n    return x\n";

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

/// メタ関数のものは適用されて消え、実行時のものは宣言に残る。
#[test]
fn the_metafunctions_are_applied_and_the_run_time_ones_stay() {
    for (above, kept) in [
        ("", &[][..]),
        ("@wrap\n", &["wrap"]),
        ("@keep\n", &[]),
        ("@keep\n@wrap\n", &["wrap"]),
        ("@keep\n@keep\n@wrap\n@wrap\n", &["wrap", "wrap"]),
        ("@[keep, keep]\n@wrap\n", &["wrap"]),
        ("@keep\n@[keep]\n@keep\n@wrap\n", &["wrap"]),
    ] {
        assert_eq!(left(&format!("{above}{DECL}")), vec![("f".to_string(), names(kept))], "{above:?}");
    }
}

/// `m.code()` は、分けたメタ関数の行を含まない。含むと、置いたコードにまた同じものが付いて展開が終わらない。
/// 実行時の装飾子の行は含むので、写した関数にも付く。
#[test]
fn the_code_of_a_declaration_has_the_run_time_decorators_only() {
    let wrapped = names(&["wrap"]);
    let both = vec![("f".to_string(), wrapped.clone()), ("f_2".to_string(), wrapped)];
    assert_eq!(left(&format!("@twice\n@wrap\n{DECL}")), both);
    assert_eq!(left(&format!("@keep\n@twice\n\n# note\n@wrap\n{DECL}")), both);
}

/// 書けない並びは、直す行の位置を付けて断る。
#[test]
fn wrong_decorators_are_rejected_at_their_line() {
    let first = PARTS.lines().count() + 1;
    for (above, line, want) in [
        ("@wrap\n@keep\n", 0, "`@wrap` is not a metafunction, so it cannot be written above the metafunction `@keep`"),
        ("@keep\n@wrap\n@keep\n", 1, "`@wrap` is not a metafunction"),
        ("@keep\n@wrap\n@[keep]\n", 1, "`@wrap` is not a metafunction, so it cannot be written above the metafunction `@[keep]`"),
        ("@keep\n@text_of\n", 1, "`@text_of` cannot be used as a decorator"),
        ("@wrap\n@text_of\n", 1, "`@text_of` cannot be used as a decorator"),
        ("@later\n", 0, "`@later` is used before the metafunction 'later' is declared"),
    ] {
        let err = expand(&format!("{PARTS}{above}{DECL}meta later(m: meta_function) -> None:\n    quote m.code()\n")).expect_err(above);
        assert!(err.contains(want), "{above:?}: {err}");
        assert!(err.contains(&format!("line {}, col 1", first + line)), "{above:?}: {err}");
    }
}

/// どちらとも決まらない名前は、黙って片方を選ばない。使わなければ、同じ名前があってもよい。
#[test]
fn a_name_of_both_kinds_cannot_decorate() {
    let both = "meta wrap(m: meta_function) -> None:\n    quote m.code()\n";
    let err = expand(&format!("{PARTS}{both}@wrap\n{DECL}")).expect_err("ambiguous");
    assert!(err.contains("`@wrap` could mean two things"), "{err}");
    expand(&format!("{PARTS}{both}@keep\n{DECL}")).expect("not used as a decorator");
}

/// 前口上の関数（`gensym` など）は、利用者のメタ関数ではない。名前が見つからないことは、型検査が言う。
#[test]
fn the_functions_of_the_prelude_are_not_decorators() {
    assert_eq!(left(&format!("@gensym\n{DECL}")), vec![("f".to_string(), names(&["gensym"]))]);
}
