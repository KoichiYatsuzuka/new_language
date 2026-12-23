// type_check/builtin_method_sigs.rs — 組み込みの値（str / list / dict / set / bytes / Result …）のメソッドのシグネチャの表。
//
// 型検査（メソッドの戻り値の型・`builtin_calls.rs` の `table_method_return`）と VS Code 拡張（`.` の補完とホバー・
// `arrow-frontend` の `ar_builtin_methods`）が**同じ表**を読む（open_bugs.md の #66・利用者の決定 ②「引数と戻り値の型まで出す」）。
// 以前は戻り値の型が型検査のコードの分岐にしか無く、拡張には組み込みの値のメソッドが 1 つも出なかった。
//
// 書き方: `(名前, "(仮引数, ..) -> 戻り値の型")`。仮引数は `名前: 型`（既定値があれば `= 既定値`）、可変長は `...: 型`。
// 型変数は種類ごとの `params`（`list` は `T`、`dict` は `K` / `V`、`Result` は `T` / `E`）で、レシーバの型の引数に置き換える。
// ⚠ 名前は実行時のメソッドのアームと同じにする（`names::BUILTIN_VALUE_METHODS`・テスト `every_builtin_value_method_has_a_signature`）。
// ⚠ 仮引数の型は表示用（引数の検査は今までどおり `check_builtin_collection_method_args` の範囲だけ）。戻り値の型は型検査が使う。

/// 組み込みの値の種類 1 つ分の表。`kind` は実行時の型の名前（`runtime_type_name`）と同じ。
pub(crate) struct BuiltinMethodTable {
    pub(crate) kind: &'static str,
    /// 型変数（レシーバの型の引数の順）
    pub(crate) params: &'static [&'static str],
    pub(crate) methods: &'static [(&'static str, &'static str)],
}

/// 探すメソッド（`find` / `count` …）のシグネチャ: `(sub: 型, start, end) -> 戻り値`。
macro_rules! search_sig {
    ($sub:literal, $ret:literal) => {
        concat!("(sub: ", $sub, ", start: Option[int] = None, end: Option[int] = None) -> ", $ret)
    };
}

pub(crate) const BUILTIN_METHOD_TABLES: &[BuiltinMethodTable] = &[
    BuiltinMethodTable {
        kind: "str",
        params: &[],
        methods: &[
            ("__iter__", "() -> generator[str]"),
            ("capitalize", "() -> str"),
            ("center", "(width: int, fillchar: str = \" \") -> str"),
            ("chars", "() -> list[str]"),
            ("contains", "(sub: str) -> bool"),
            ("count", search_sig!("str", "int")),
            ("encode", "(encoding: str = \"utf-8\", errors: str = \"strict\") -> bytes"),
            ("endswith", "(suffix: Union[str, tuple[str]], start: Option[int] = None, end: Option[int] = None) -> bool"),
            ("expandtabs", "(tabsize: int = 8) -> str"),
            ("find", search_sig!("str", "int")),
            ("findall", "(pattern: str, flags: str = \"\") -> list[str]"),
            ("format", "(...: Any) -> str"),
            ("index", search_sig!("str", "int")),
            ("isalnum", "() -> bool"),
            ("isalpha", "() -> bool"),
            ("isascii", "() -> bool"),
            ("isdigit", "() -> bool"),
            ("islower", "() -> bool"),
            ("isnumeric", "() -> bool"),
            ("isprintable", "() -> bool"),
            ("isspace", "() -> bool"),
            ("isupper", "() -> bool"),
            ("join", "(iterable: Iterable[Any]) -> str"),
            ("ljust", "(width: int, fillchar: str = \" \") -> str"),
            ("lower", "() -> str"),
            ("lstrip", "(chars: Option[str] = None) -> str"),
            ("match", "(pattern: str, flags: str = \"\") -> Option[str]"),
            ("ord", "() -> int"),
            ("partition", "(sep: str) -> tuple[str, str, str]"),
            ("regex_split", "(pattern: str, maxsplit: int = 0, flags: str = \"\") -> list[str]"),
            ("removeprefix", "(prefix: str) -> str"),
            ("removesuffix", "(suffix: str) -> str"),
            ("replace", "(old: str, new: str, count: int = -1) -> str"),
            ("rfind", search_sig!("str", "int")),
            ("rindex", search_sig!("str", "int")),
            ("rjust", "(width: int, fillchar: str = \" \") -> str"),
            ("rpartition", "(sep: str) -> tuple[str, str, str]"),
            ("rsplit", "(sep: Option[str] = None, maxsplit: int = -1) -> list[str]"),
            ("rstrip", "(chars: Option[str] = None) -> str"),
            ("search", "(pattern: str, flags: str = \"\") -> Option[str]"),
            ("split", "(sep: Option[str] = None, maxsplit: int = -1) -> list[str]"),
            ("splitlines", "(keepends: bool = False) -> list[str]"),
            ("startswith", "(prefix: Union[str, tuple[str]], start: Option[int] = None, end: Option[int] = None) -> bool"),
            ("strip", "(chars: Option[str] = None) -> str"),
            ("sub", "(pattern: str, repl: str, count: int = 0, flags: str = \"\") -> str"),
            ("swapcase", "() -> str"),
            ("title", "() -> str"),
            ("upper", "() -> str"),
            ("zfill", "(width: int) -> str"),
        ],
    },
    BuiltinMethodTable {
        kind: "list",
        params: &["T"],
        methods: &[
            ("__iter__", "() -> generator[T]"),
            ("append", "(x: T) -> None"),
            ("clear", "() -> None"),
            ("copy", "() -> list[T]"),
            ("count", "(x: T) -> int"),
            ("extend", "(iterable: Iterable[T]) -> None"),
            ("index", "(x: T) -> int"),
            ("insert", "(index: int, x: T) -> None"),
            ("pop", "(index: int = -1) -> T"),
            ("remove", "(x: T) -> None"),
            ("reverse", "() -> None"),
            ("sort", "(key: Any = None, reverse: bool = False) -> None"),
        ],
    },
    BuiltinMethodTable {
        kind: "dict",
        params: &["K", "V"],
        methods: &[
            ("__iter__", "() -> generator[K]"),
            ("clear", "() -> None"),
            ("copy", "() -> dict[K, V]"),
            ("get", "(key: K, default: Any = None) -> Option[V]"),
            ("item", "() -> list[V]"),
            ("items", "() -> list[tuple[K, V]]"),
            ("key", "() -> list[K]"),
            ("keys", "() -> list[K]"),
            ("pop", "(key: K, default: Any = ..) -> V"),
            ("popitem", "() -> tuple[K, V]"),
            ("setdefault", "(key: K, default: Any = None) -> Option[V]"),
            ("update", "(other: Any = (), ...: Any) -> None"),
            ("values", "() -> list[V]"),
        ],
    },
    BuiltinMethodTable {
        kind: "set",
        params: &["T"],
        methods: &[
            ("__iter__", "() -> generator[T]"),
            ("add", "(x: T) -> None"),
            ("clear", "() -> None"),
            ("copy", "() -> set[T]"),
            ("difference", "(...: Iterable[Any]) -> set[T]"),
            ("discard", "(x: T) -> None"),
            ("intersection", "(...: Iterable[Any]) -> set[T]"),
            ("isdisjoint", "(other: Iterable[Any]) -> bool"),
            ("issubset", "(other: Iterable[Any]) -> bool"),
            ("issuperset", "(other: Iterable[Any]) -> bool"),
            ("pop", "() -> T"),
            ("remove", "(x: T) -> None"),
            ("symmetric_difference", "(other: Iterable[Any]) -> set[Any]"),
            ("union", "(...: Iterable[Any]) -> set[Any]"),
        ],
    },
    BuiltinMethodTable {
        kind: "frozenset",
        params: &["T"],
        methods: &[
            ("__iter__", "() -> generator[T]"),
            ("copy", "() -> frozenset[T]"),
            ("difference", "(...: Iterable[Any]) -> frozenset[T]"),
            ("intersection", "(...: Iterable[Any]) -> frozenset[T]"),
            ("isdisjoint", "(other: Iterable[Any]) -> bool"),
            ("issubset", "(other: Iterable[Any]) -> bool"),
            ("issuperset", "(other: Iterable[Any]) -> bool"),
            ("symmetric_difference", "(other: Iterable[Any]) -> frozenset[Any]"),
            ("union", "(...: Iterable[Any]) -> frozenset[Any]"),
        ],
    },
    BuiltinMethodTable {
        kind: "bytes",
        params: &[],
        methods: &[
            ("__iter__", "() -> generator[int]"),
            ("count", search_sig!("Union[bytes, int]", "int")),
            ("decode", "(encoding: str = \"utf-8\", errors: str = \"strict\") -> str"),
            ("endswith", "(suffix: Union[bytes, tuple[bytes]], start: Option[int] = None, end: Option[int] = None) -> bool"),
            ("find", search_sig!("Union[bytes, int]", "int")),
            ("hex", "(sep: Option[str] = None, bytes_per_sep: int = 1) -> str"),
            ("index", search_sig!("Union[bytes, int]", "int")),
            ("isalnum", "() -> bool"),
            ("isalpha", "() -> bool"),
            ("isascii", "() -> bool"),
            ("isdigit", "() -> bool"),
            ("islower", "() -> bool"),
            ("isspace", "() -> bool"),
            ("isupper", "() -> bool"),
            ("join", "(iterable: Iterable[bytes]) -> bytes"),
            ("lower", "() -> bytes"),
            ("lstrip", "(bytes: Option[bytes] = None) -> bytes"),
            ("replace", "(old: bytes, new: bytes, count: int = -1) -> bytes"),
            ("rfind", search_sig!("Union[bytes, int]", "int")),
            ("rindex", search_sig!("Union[bytes, int]", "int")),
            ("rstrip", "(bytes: Option[bytes] = None) -> bytes"),
            ("split", "(sep: Option[bytes] = None, maxsplit: int = -1) -> list[bytes]"),
            ("startswith", "(prefix: Union[bytes, tuple[bytes]], start: Option[int] = None, end: Option[int] = None) -> bool"),
            ("strip", "(bytes: Option[bytes] = None) -> bytes"),
            ("upper", "() -> bytes"),
        ],
    },
    BuiltinMethodTable {
        kind: "fixed_list",
        params: &["T"],
        methods: &[
            ("__contains__", "(x: T) -> bool"),
            ("__iter__", "() -> generator[T]"),
            ("allocated_size", "() -> int"),
            ("append", "(x: T) -> None"),
        ],
    },
    BuiltinMethodTable {
        kind: "generator",
        params: &["T"],
        methods: &[("__iter__", "() -> generator[T]"), ("close", "() -> None"), ("next", "() -> T")],
    },
    // `Result[T, E]` は `is_OK()` / `is_ERR()` だけ（ほかの読みは `OperationOnUnion`・`call_check.rs`）
    BuiltinMethodTable { kind: "Result", params: &["T", "E"], methods: &[("is_OK", "() -> bool"), ("is_ERR", "() -> bool")] },
];

/// 種類 `kind` の表。
pub(crate) fn table_of(kind: &str) -> Option<&'static BuiltinMethodTable> {
    BUILTIN_METHOD_TABLES.iter().find(|t| t.kind == kind)
}

/// 種類 `kind` のメソッド `method` のシグネチャ（`"(..) -> R"`）。
pub(crate) fn method_sig(kind: &str, method: &str) -> Option<&'static str> {
    table_of(kind)?.methods.iter().find(|(n, _)| *n == method).map(|(_, s)| *s)
}

/// 仮引数 1 つ（表示用に分けたもの）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SigParam {
    pub(crate) name: String,
    /// 書いたままの 1 項（`width: int` / `fillchar: str = " "`）
    pub(crate) label: String,
    pub(crate) ty: String,
    pub(crate) optional: bool,
    pub(crate) variadic: bool,
}

/// シグネチャ `"(a: int, b: str = \"x\") -> R"` を（仮引数の配列, 戻り値の型の綴り）に分ける。
pub(crate) fn split_sig(sig: &str) -> (Vec<SigParam>, &str) {
    let (params, ret) = sig.rsplit_once(" -> ").unwrap_or((sig, "None"));
    let inner = params.trim().trim_start_matches('(').trim_end_matches(')');
    let mut out = Vec::new();
    for item in split_top_level(inner) {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let (head, default) = match item.split_once(" = ") {
            Some((h, d)) => (h, Some(d)),
            None => (item, None),
        };
        let (name, ty) = head.split_once(':').map(|(n, t)| (n.trim(), t.trim())).unwrap_or((head.trim(), "Any"));
        out.push(SigParam {
            name: name.to_string(),
            label: item.to_string(),
            ty: ty.to_string(),
            optional: default.is_some(),
            variadic: name == "...",
        });
    }
    (out, ret.trim())
}

/// 括弧の外の `,` で分ける（`Union[str, tuple[str]]` の中の `,` では分けない）。
fn split_top_level(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0usize);
    let mut in_str = false;
    for (i, c) in s.char_indices() {
        match c {
            '"' => in_str = !in_str,
            '[' | '(' if !in_str => depth += 1,
            ']' | ')' if !in_str => depth -= 1,
            ',' if depth == 0 && !in_str => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 実行時に読めるメソッド（`BUILTIN_VALUE_METHODS`）は全部表にある（`FileObject` は `builtins.ars` のクラス）。
    #[test]
    fn every_builtin_value_method_has_a_signature() {
        for (kind, methods) in super::super::names::BUILTIN_VALUE_METHODS {
            if *kind == "FileObject" {
                continue;
            }
            for m in *methods {
                assert!(method_sig(kind, m).is_some(), "{kind}.{m} has no signature in BUILTIN_METHOD_TABLES");
            }
        }
    }

    /// 表の戻り値の型と仮引数の型は、型検査の注釈として読める（読めない綴りは表示も型も壊れる）。
    #[test]
    fn signatures_parse_as_annotations() {
        for t in BUILTIN_METHOD_TABLES {
            for (name, sig) in t.methods {
                let (params, ret) = split_sig(sig);
                assert!(
                    super::super::types::InferredType::from_ann(ret).is_some(),
                    "{}.{name}: return type {ret:?} does not parse",
                    t.kind
                );
                for p in params {
                    assert!(
                        super::super::types::InferredType::from_ann(&p.ty).is_some(),
                        "{}.{name}: parameter {:?} does not parse",
                        t.kind,
                        p.ty
                    );
                }
            }
        }
    }

    #[test]
    fn split_sig_keeps_nested_commas() {
        let (ps, ret) = split_sig("(suffix: Union[str, tuple[str]], start: Option[int] = None) -> bool");
        assert_eq!(ret, "bool");
        assert_eq!(ps.len(), 2);
        assert_eq!(ps[0].ty, "Union[str, tuple[str]]");
        assert!(ps[1].optional);
        let (ps, _) = split_sig("(...: Any) -> str");
        assert!(ps[0].variadic);
    }
}
