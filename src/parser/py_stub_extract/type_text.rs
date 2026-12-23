// parser/py_stub_extract/type_text.rs — Python の型の綴り（注釈の文字列）を読み、Arrow の綴りにする。

use crate::parser::types::split_top_level;
use super::{py_line_indent, py_strip_comment, py_unquote};

/// 型スタブの型の別名（`ArrayLike = _DualArrayLike[dtype[Any], Union[bool, int]]`・pandas_import_plan.md の 6-10）。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct PyTypeAlias {
    /// 型変数（中身に現れた順・`NDArray[float64]` の `float64` が入る所）。
    pub(crate) params: Vec<String>,
    /// 中身（Arrow の型の綴り・`py_type_to_arrow` で読んだもの。よその名前を `Any` にする前）。
    pub(crate) body: String,
}

/// モジュールの型変数（`_T = TypeVar("_T")`・`T = typing.TypeVar(..)`）の名前。
fn py_type_vars(source: &str) -> std::collections::HashSet<String> {
    source
        .lines()
        .filter(|l| py_line_indent(l) == 0)
        .filter_map(|l| {
            let (name, rhs) = py_strip_comment(l).split_once('=')?;
            let rhs = rhs.trim();
            let call = rhs.strip_prefix("typing.").unwrap_or(rhs);
            let name = name.trim();
            (call.starts_with("TypeVar(") && name.chars().all(|c| c.is_alphanumeric() || c == '_'))
                .then(|| name.to_string())
        })
        .collect()
}

/// モジュールの型の別名（最上位の `X = 型の式` / `X: TypeAlias = 型の式`。複数行の `Union[...]` も読む・6-10）。
///
/// 型の式と見なすのは、識別子で始まり、括弧の外に呼び出し（`(`）・代入の順序（`,`）が無いもの。値の代入（`MAX = 10` /
/// `x = f()` / `__all__ = [..]`）は拾わない。型変数（[`py_type_vars`]）を中身に現れた順に別名の型引数にする（PEP 484）。
pub(crate) fn py_type_aliases(source: &str) -> std::collections::HashMap<String, PyTypeAlias> {
    let type_vars = py_type_vars(source);
    let lines: Vec<&str> = source.lines().collect();
    let mut out = std::collections::HashMap::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if py_line_indent(line) != 0 {
            continue;
        }
        let text = py_strip_comment(line).trim_end();
        let Some((lhs, rhs)) = text.split_once('=') else { continue };
        if rhs.starts_with('=') || lhs.ends_with(['!', '<', '>']) {
            continue;
        }
        // Python 3.12 の `type X = T` / `type X[T] = ...`（型引数は書いたもの）
        let mut declared_params: Option<Vec<String>> = None;
        let (name, explicit) = if let Some(rest) = lhs.trim().strip_prefix("type ") {
            let rest = rest.trim();
            match rest.split_once('[') {
                Some((n, ps)) => {
                    declared_params = Some(
                        ps.trim_end_matches(']')
                            .split(',')
                            .map(|p| p.split(':').next().unwrap_or("").trim().to_string())
                            .filter(|p| !p.is_empty())
                            .collect(),
                    );
                    (n.trim(), true)
                }
                None => (rest, true),
            }
        } else {
            match lhs.split_once(':') {
            Some((n, ann)) => {
                let ann = ann.trim();
                if !matches!(ann, "TypeAlias" | "typing.TypeAlias" | "typing_extensions.TypeAlias") {
                    continue;
                }
                (n.trim(), true)
            }
            None => (lhs.trim(), false),
            }
        };
        if name.is_empty() || name.starts_with("__") || !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
            continue;
        }
        // 括弧が閉じるまで続きの行を足す
        let mut rhs = rhs.trim().to_string();
        let depth = |s: &str| s.chars().fold(0i32, |d, c| d + i32::from(matches!(c, '[' | '(')) - i32::from(matches!(c, ']' | ')')));
        while depth(&rhs) > 0 && i < lines.len() {
            rhs.push(' ');
            rhs.push_str(py_strip_comment(lines[i]).trim());
            i += 1;
        }
        let rhs = py_unquote(rhs.trim()).trim().to_string();
        if !explicit && !py_looks_like_type(&rhs) {
            continue;
        }
        let body = py_type_to_arrow(&rhs);
        let params = declared_params.unwrap_or_else(|| {
            let mut params: Vec<String> = Vec::new();
            for w in body.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                if type_vars.contains(w) && !params.iter().any(|p| p == w) {
                    params.push(w.to_string());
                }
            }
            params
        });
        out.insert(name.to_string(), PyTypeAlias { params, body });
    }
    out
}

/// 代入の右辺が型の式に見えるか（[`py_type_aliases`]）。識別子で始まり、括弧の外に呼び出し・並びが無い。
fn py_looks_like_type(rhs: &str) -> bool {
    if !rhs.starts_with(|c: char| c.is_alphabetic() || c == '_') {
        return false;
    }
    let mut depth = 0i32;
    for c in rhs.chars() {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            '(' | '{' | '=' => return false,
            ',' if depth == 0 => return false,
            _ => {}
        }
    }
    depth == 0
}

/// 型の綴りの `chars[*i]` から、名前でない字を `out` へ写しながら進み、次の名前（`.` を含む）を返す。終わりなら `None`。
pub(super) fn next_type_word(chars: &[char], i: &mut usize, out: &mut String) -> Option<String> {
    let is_word = |c: &&char| c.is_alphanumeric() || matches!(c, '_' | '.');
    while let Some(c) = chars.get(*i).filter(|c| !is_word(c)) {
        out.push(*c);
        *i += 1;
    }
    let word: String = chars[*i..].iter().take_while(is_word).collect();
    *i += word.chars().count();
    (!word.is_empty()).then_some(word)
}

/// `chars[i]` が `[` なら、対応する `]` の次の位置（閉じていなければ末尾）。`[` でなければ `i`。
pub(super) fn py_bracket_end(chars: &[char], i: usize) -> usize {
    if chars.get(i) != Some(&'[') {
        return i;
    }
    let mut depth = 0;
    for (k, c) in chars.iter().enumerate().skip(i) {
        match c {
            '[' => depth += 1,
            ']' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return k + 1;
        }
    }
    chars.len()
}

/// 型の綴り `ty` の中の別名を展開する（型引数は別名の型変数へ当てはめる・型引数を書かない別名の型変数は `Any`・6-10）。
/// 別名の中の別名も展開する（深すぎれば `Any`）。
pub(crate) fn py_expand_aliases(
    ty: &str,
    aliases: &std::collections::HashMap<String, PyTypeAlias>,
    depth: u32,
) -> String {
    if aliases.is_empty() {
        return ty.to_string();
    }
    let chars: Vec<char> = ty.chars().collect();
    let mut out = String::with_capacity(ty.len());
    let mut i = 0;
    while let Some(word) = next_type_word(&chars, &mut i, &mut out) {
        let Some(alias) = aliases.get(&word) else {
            out.push_str(&word);
            continue;
        };
        // 型引数（`[...]`）
        let mut args: Vec<String> = Vec::new();
        if chars.get(i) == Some(&'[') {
            let open = i;
            i = py_bracket_end(&chars, i);
            let inner: String = chars[open + 1..i.saturating_sub(1)].iter().collect();
            args = split_top_level(&inner, ',').into_iter().map(|a| py_expand_aliases(a, aliases, depth + 1)).collect();
        }
        if depth > 8 {
            out.push_str("Any");
            continue;
        }
        let mut body = alias.body.clone();
        for (k, p) in alias.params.iter().enumerate() {
            let arg = args.get(k).cloned().unwrap_or_else(|| "Any".to_string());
            body = py_replace_type_word(&body, p, &arg);
        }
        out.push_str(&py_expand_aliases(&body, aliases, depth + 1));
    }
    out
}

/// 型の字句 `ty` の中の名前 `from`（語として一致するものだけ）を `to` にする。
pub(super) fn py_replace_type_word(ty: &str, from: &str, to: &str) -> String {
    let mut out = String::with_capacity(ty.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        out.push_str(if word == from { to } else { word.as_str() });
        word.clear();
    };
    for c in ty.chars() {
        if c.is_alphanumeric() || c == '_' || c == '.' {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

/// 引数の注釈の型（Arrow の綴り）を、Python の型の規則で受けられる型にする（7-30）: PEP 484 の数の塔で、`float` と注釈した
/// 引数は `int` も受ける（`math.sqrt(2)` は Python では正しい）。⚠ 戻り値には使わない（`-> float` は `float` を返す）。
///
/// 要素を読むだけの型（`Union` / `Option` / `tuple` / `Sequence` / `Mapping` の値 …）の中の `float` も同じ（open_bugs.md の #60。以前は
/// `tuple[float, float]` に `(1, 2)`、`Optional[float]` に `1` を渡すと静的なエラーだった）。⚠ 書き換えられる型（`py_list` / `py_dict` /
/// `py_set`）の要素は広げない（PEP 484 でも `list[int]` は `list[float]` ではない）。
pub(super) fn py_param_type(arrow_ty: &str) -> String {
    if arrow_ty == "float" {
        return "Union[int, float]".to_string();
    }
    let Some((base, inner)) = arrow_ty.strip_suffix(']').and_then(|s| s.split_once('[')) else {
        return arrow_ty.to_string();
    };
    let mut args: Vec<String> = split_top_level(inner, ',').iter().map(|a| a.trim().to_string()).collect();
    let widened = match base {
        "Union" | "Option" | "tuple" => 0..args.len(),
        // 値だけが読むだけの型引数（鍵は変えない）
        "Mapping" => args.len().saturating_sub(1)..args.len(),
        "Iterable" | "Iterator" | "Sequence" | "Collection" | "Container" | "Reversible" => 0..args.len(),
        _ => return arrow_ty.to_string(),
    };
    for a in &mut args[widened] {
        *a = py_param_type(a);
    }
    if base == "Union" {
        // 中の `Union` をほどき、同じ型は 1 つにする（`Union[float, int, str]` は `Union[int, float, str]`）
        let mut flat: Vec<String> = Vec::new();
        for a in &args {
            let inner = a.strip_prefix("Union[").and_then(|s| s.strip_suffix(']'));
            for t in inner.map_or_else(|| vec![a.as_str()], |s| split_top_level(s, ',')) {
                if !flat.iter().any(|f| f == t.trim()) {
                    flat.push(t.trim().to_string());
                }
            }
        }
        args = flat;
    }
    format!("{base}[{}]", args.join(", "))
}

/// Python 型アノテーション文字列を Arrow の `from_ann` が解釈できる文字列に変換する。
///
/// ⚠ 角括弧の中は入れ子を数えて区切る（ffi_value_exchange_plan.md 7-8）。以前は前方一致で処理していて、`dict[K, V]` /
///   `tuple[...]` は要素型を捨て（`set[tuple[int, int]]` → `set[tuple]`）、`frozenset[T]` は `Any`、`Union[...]` は中を変換
///   しないまま、角括弧を含む `X | None` は `Any` になっていた。要素型が落ちると境界の照合（`ffi_boundary`）が要素を見ない。
/// ⚠ Arrow が表せない型（`Sequence[T]` / `Callable[...]` / `Literal[...]` / 可変長の `tuple[int, ...]` の要素など）は
///   検査しない側（`Any` / 素の `tuple`）に倒す（Python の注釈は強制されないので、狭く読むと正しい値を拒む）。
pub(super) fn py_type_to_arrow(ann: &str) -> String {
    let a = ann.trim();
    // PEP 604: 最上位（角括弧の外）の `|`
    let alternatives = split_top_level(a, '|');
    if alternatives.len() > 1 {
        return union_of(alternatives.iter().map(|t| py_type_to_arrow(t)).collect());
    }
    // ジェネリクス `Base[args]`（`typing.List[int]` の `typing.` は落とす）
    if let Some((base, inner)) = a.strip_suffix(']').and_then(|s| s.split_once('[')) {
        let base_text = base.trim();
        let base = base_text.rsplit('.').next().unwrap_or("").trim();
        // ⚠ 最後のカンマ（複数行に書いた `Union[int, str,]`）の後の空の型引数は数えない
        let raw_args: Vec<&str> = split_top_level(inner, ',').into_iter().filter(|t| !t.trim().is_empty()).collect();
        // 型引数の中の前方参照（`_SupportsArray["dtype[_ScalarType]"]`）も読む
        let args: Vec<String> = raw_args.iter().map(|t| py_type_to_arrow(py_unquote(t.trim()))).collect();
        return match (base, args.as_slice()) {
            ("Optional", [t]) => union_of(vec![t.clone(), "None".to_string()]),
            // 大域変数・クラスの属性のフラグ（PEP 591 / PEP 526）: 型は中身
            ("Final" | "ClassVar", [t]) => t.clone(),
            ("Union", ts) if !ts.is_empty() => union_of(ts.to_vec()),
            // list / dict / set は写さずに CPython のオブジェクトのまま届く（`py_to_tl`・pandas_import_plan.md の D-8・D-12・2-7）
            ("List" | "list", [t]) => format!("py_list[{t}]"),
            ("Set" | "set", [t]) => format!("py_set[{t}]"),
            ("Dict" | "dict", [k, v]) => format!("py_dict[{k}, {v}]"),
            // frozenset は不変なので、実行時は Arrow の set に写して届く（`py_to_tl`・2-6）
            ("FrozenSet" | "frozenset", [t]) => format!("set[{t}]"),
            // 可変長（`tuple[int, ...]`）と空（`tuple[()]`）は要素の配列を Arrow で書けないので素の `tuple`（形だけ照合）
            ("Tuple" | "tuple", _) if raw_args.iter().any(|t| matches!(t.trim(), "..." | "()")) => "tuple".to_string(),
            ("Tuple" | "tuple", ts) if !ts.is_empty() => format!("tuple[{}]", ts.join(", ")),
            // `typing` / `collections.abc` の `Sequence[int]` などは組み込みの protocol（構造で照合する・
            // pandas_import_plan.md の 6-8）。⚠ 型引数の個数が宣言と違えば検査しない（`Any`）
            (b, ts) if crate::builtin_names::protocol_arity(b).is_some_and(|n| n == ts.len() && n > 0) => {
                format!("{b}[{}]", ts.join(", "))
            }
            (b, _) if crate::builtin_names::protocol_arity(b).is_some() => "Any".to_string(),
            // クラス・protocol らしい名前（`_NestedSequence[T]` / `Box[int]` / `a.B[int]`）は型引数ごと残し、このモジュールが
            // 宣言した名前かを `py_unknown_types_to_any` が決める（知らなければ丸ごと `Any`・6-9）。
            // ⚠ 知らないジェネリクス（`Callable[...]` / `Literal[...]`）もここを通り、そこで `Any` になる
            _ if py_class_like_name(base_text) => format!("{base_text}[{}]", args.join(", ")),
            // ⚠ Arrow の型の名前の総称で上で扱わないもの（`type[X]` など）は今までどおり検査しない
            _ => "Any".to_string(),
        };
    }
    match a {
        "str" | "int" | "float" | "bool" | "None" | "Any" | "bytes" | "tuple" => a.to_string(),
        // 要素の型を書かない list / dict / set（D-12・2-7）
        "list" | "List" => "py_list[Any]".to_string(),
        "dict" | "Dict" => "py_dict[Any, Any]".to_string(),
        "set" | "Set" => "py_set[Any]".to_string(),
        "frozenset" => "set".to_string(),
        // `typing.LiteralString`（PEP 675）は文字列（typeshed の `sys.platform: LiteralString`・pandas_import_plan.md の 1-6）
        "LiteralString" | "typing.LiteralString" | "typing_extensions.LiteralString" => "str".to_string(),
        // Python のバイト列はどれも Arrow の bytes として受け取る（ffi_value_exchange_plan.md 5-3）。要素が 1 バイトでない
        // memoryview は Python のオブジェクトのまま届き、境界の照合で FfiTypeError になる
        "bytearray" | "memoryview" => "bytes".to_string(),
        // 型引数を書かない組み込みの protocol（`Sequence` / `typing.Sized` / `collections.abc.Iterable`・6-8）。型引数を取るものは
        // `Any` で埋める（Python の素の `Sequence` は `Sequence[Any]`）
        _ if py_builtin_protocol_name(a).is_some() => {
            let name = py_builtin_protocol_name(a).expect("checked");
            match crate::builtin_names::protocol_arity(name).unwrap_or(0) {
                0 => name.to_string(),
                n => format!("{name}[{}]", vec!["Any"; n].join(", ")),
            }
        }
        // クラス・protocol らしい名前（大文字・`_` で始まる・`a.B`）はそのまま。このモジュールが宣言した名前かを
        // `py_unknown_types_to_any` が決める（知らなければ `Any`・6-9）
        _ if py_class_like_name(a) => a.to_string(),
        // 不明・複雑な型 → Any
        _ => "Any".to_string(),
    }
}

/// クラス・protocol らしい名前か（大文字・`_` で始まる名前・修飾した名前 `a.B`・小文字のクラス `ndarray` / `dtype`・
/// pandas_import_plan.md の 6-11）。⚠ 小文字の Arrow の型の名前（`int` / `py_list` / `tuple` …・
/// [`crate::builtin_names::is_lowercase_type_name`]）は含めない。大文字の名前（`Self` / `Any`）はクラスらしい名前のまま（`Self` は
/// クラスの名前に置き換え、`Any` などは `py_type_names_to_any` が残す）。
pub(super) fn py_class_like_name(a: &str) -> bool {
    !a.is_empty()
        && a.starts_with(|c: char| c.is_alphabetic() || c == '_')
        && a.split('.').all(|part| !part.is_empty() && part.chars().all(|c| c.is_alphanumeric() || c == '_'))
        && (a.contains('.')
            || a.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
            || !crate::builtin_names::is_lowercase_type_name(a))
}

/// 注釈の名前 `a`（`Sequence` / `typing.Sized` / `collections.abc.Iterable` / `abc.Mapping`）が組み込みの protocol なら、その名前
/// （pandas_import_plan.md の 6-8）。修飾は `typing` / `typing_extensions` / `collections.abc` / `abc` だけ（ほかのモジュールの
/// 同じ名前のクラスは違う型）。
fn py_builtin_protocol_name(a: &str) -> Option<&str> {
    let (prefix, name) = match a.rsplit_once('.') {
        Some((p, n)) => (Some(p), n),
        None => (None, a),
    };
    if !matches!(prefix, None | Some("typing" | "typing_extensions" | "collections.abc" | "abc")) {
        return None;
    }
    crate::builtin_names::is_builtin_protocol(name).then_some(name)
}

/// 型の選択肢を Arrow の型にする: `None` との 2 択は `Option[T]`、`Any` を含めば `Any`（どの値も入る）。
pub(super) fn union_of(types: Vec<String>) -> String {
    if types.iter().any(|t| t == "Any") {
        return "Any".to_string();
    }
    let others: Vec<&String> = types.iter().filter(|t| *t != "None").collect();
    if types.len() == 2 && others.len() == 1 {
        return format!("Option[{}]", others[0]);
    }
    format!("Union[{}]", types.join(", "))
}
