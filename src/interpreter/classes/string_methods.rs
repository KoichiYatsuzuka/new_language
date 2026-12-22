// classes/string_methods.rs — 文字列(str)メソッドのディスパッチ（eval_str_method）と、メソッドごとの処理。
//
// `format`（書式の `__format__` / `__str__`）・`encode`・`join`（要素の表示）だけがインタープリターを使う。ほかは文字列と
// 引数（[`StrArgs`]）だけで決まる自由関数。

use {
    crate::interpreter::ops::{codecs, text, typecheck::runtime_type_name, unicode_printable::is_printable},
    crate::interpreter::str_methods::{
        regex_findall, regex_match, regex_search, regex_split, regex_sub,
    },
    crate::interpreter::{
        GeneratorState,
        Interpreter, Value,
    },
};

/// `split` / `rsplit` / `partition` / `rpartition` に空の区切りを渡したときのエラー（CPython と同じ文面・`bytes.split` も同じ）。
pub(super) const EMPTY_SEPARATOR: &str = "ValueError: empty separator";

/// 評価済みの引数の値と、エラーに出すメソッドの名前。
struct StrArgs<'a> {
    method: &'a str,
    vals: &'a [Value],
}

impl StrArgs<'_> {
    /// 必須の文字列の引数。
    fn text(&self, idx: usize, name: &str) -> Result<&str, String> {
        match self.vals.get(idx) {
            Some(Value::Str(s)) => Ok(s),
            Some(other) => Err(format!(
                "TypeError: {}.{name}() argument {} must be str, not '{}'",
                self.method,
                idx + 1,
                runtime_type_name(other)
            )),
            None => Err(format!("TypeError: {}() missing argument '{name}'", self.method)),
        }
    }

    /// 省略か `None` でもよい文字列の引数。
    fn opt_text(&self, idx: usize) -> Result<Option<&str>, String> {
        match self.vals.get(idx) {
            Some(Value::Str(s)) => Ok(Some(s)),
            Some(Value::None) | None => Ok(None),
            Some(other) => Err(format!(
                "TypeError: {}() argument must be str or None, not '{}'",
                self.method,
                runtime_type_name(other)
            )),
        }
    }

    /// 整数の引数（省略なら `default`）。
    fn int(&self, idx: usize, default: i64) -> Result<i64, String> {
        match self.vals.get(idx) {
            Some(Value::Int(n)) => Ok(*n),
            None => Ok(default),
            Some(other) => {
                Err(format!("TypeError: {}() argument must be int, not '{}'", self.method, runtime_type_name(other)))
            }
        }
    }

    /// 正規表現のメソッドのフラグ（省略なら空）。
    fn flags(&self, idx: usize) -> Result<&str, String> {
        match self.vals.get(idx) {
            Some(Value::Str(f)) => Ok(f),
            None => Ok(""),
            Some(other) => {
                Err(format!("TypeError: {}() flags must be str, not '{}'", self.method, runtime_type_name(other)))
            }
        }
    }

    /// `start` / `end`（`idx` 番目と次）が指す範囲（[`str_char_range`]）。
    fn range(&self, s: &str, idx: usize) -> Result<Option<(usize, usize, usize)>, String> {
        let start = str_index_arg(self.vals.get(idx))?;
        let end = str_index_arg(self.vals.get(idx + 1))?;
        Ok(str_char_range(s, start, end))
    }
}

impl Interpreter {
    /// 文字列値のメソッド（`split` / `strip` / `replace` / `startswith` 等）を評価して結果を返す。
    ///
    /// `str` のメソッドを評価済み引数で呼ぶ（#27-b で CallArg 版から変換）。
    /// 呼び出し元は `eval_method_call_full` のみ。
    pub(crate) fn eval_str_method(
        &mut self,
        s: crate::shared_text::SharedText,
        method_name: &str,
        evaled: Vec<(Option<String>, Value, bool)>,
    ) -> Result<Value, String> {
        // ⚠ `format` と `encode` だけがキーワード引数を使う（#27-b）。値だけに落とす前に処理すること。
        // ここで `vals` を先に作ると `k=v` の名前が失われ、他メソッドの arity 検査の
        // 見え方も変わってしまう（従来は名前つきの値も `vals` に入っていた）。
        match method_name {
            "format" => return self.str_format(&s, evaled),
            "encode" => return self.str_encode(&s, evaled),
            _ => {}
        }
        let vals: Vec<Value> = evaled.into_iter().map(|(_, v, _)| v).collect();
        let args = StrArgs { method: method_name, vals: &vals };
        match method_name {
            "__iter__" => {
                if !vals.is_empty() {
                    return Err("TypeError: str.__iter__() takes no arguments".to_string());
                }
                let chars: Vec<Value> = s.chars().map(|c| Value::char_str(c)).collect();
                Ok(Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(chars))))
            }

            // ── 大文字・小文字変換 ──────────────────────────────────────────
            "upper" => Ok(Value::Str(text::upper(&s))),
            "lower" => Ok(Value::Str(text::lower(&s))),
            "swapcase" => Ok(Value::str(swapcase(&s))),
            "capitalize" => Ok(Value::str(capitalize(&s))),
            "title" => Ok(Value::str(title(&s))),

            // ── 空白除去・分割・結合 ────────────────────────────────────────
            "strip" | "lstrip" | "rstrip" => strip(&s, &args),
            "split" | "rsplit" => split(&s, &args),
            "splitlines" => splitlines(&s, &args),
            "partition" | "rpartition" => partition(&s, &args),
            "join" => self.str_join(&s, &args),

            // ── 検索・置換 ──────────────────────────────────────────────────
            "find" | "rfind" | "index" | "rindex" => find(&s, &args),
            "count" => count(&s, &args),
            "contains" => Ok(Value::Bool(s.contains(args.text(0, "sub")?))),
            "startswith" | "endswith" => starts_or_ends_with(&s, &args),
            "replace" => replace(&s, &args),
            "removeprefix" => {
                let prefix = args.text(0, "prefix")?;
                Ok(Value::str(s.strip_prefix(prefix).unwrap_or(&s).to_string()))
            }
            "removesuffix" => {
                let suffix = args.text(0, "suffix")?;
                Ok(Value::str(s.strip_suffix(suffix).unwrap_or(&s).to_string()))
            }

            // ── 文字判定 ────────────────────────────────────────────────────
            "isdigit" | "isnumeric" | "isalpha" | "isalnum" | "isspace" | "isupper" | "islower" | "isascii"
            | "isprintable" => Ok(Value::Bool(is_kind(&s, method_name))),

            // ── 幅揃え・ゼロ埋め ────────────────────────────────────────────
            "zfill" => zfill(&s, &args),
            "ljust" | "rjust" | "center" => justify(&s, &args),
            "expandtabs" => Ok(Value::str(expandtabs(&s, args.int(0, 8)?.max(0) as usize))),

            // ── その他変換 ───────────────────────────────────────────────────
            "chars" => {
                // 文字リストを返す
                let chars: Vec<Value> = s.chars().map(|c| Value::char_str(c)).collect();
                Ok(Value::List(crate::interpreter::ListRef::new(chars)))
            }
            "ord" => {
                // 1 文字の文字列を ord 値 (int) に変換
                let mut cs = s.chars();
                match (cs.next(), cs.next()) {
                    (Some(c), None) => Ok(Value::Int(c as i64)),
                    _ => Err(
                        "TypeError: ord() expected a character, but found a string of length != 1"
                            .to_string(),
                    ),
                }
            }

            // ── 正規表現メソッド ─────────────────────────────────────────────
            "match" | "search" | "findall" | "sub" | "regex_split" => regex_method(&s, &args),

            _ => Err(format!(
                "AttributeError: 'str' object has no method '{method_name}'"
            )),
        }
    }

    /// `s.format(*args, **kwargs)`。書式は `format()` / f-string と同じ `format_value`（タスク 3-4）。
    fn str_format(&mut self, s: &str, evaled: Vec<(Option<String>, Value, bool)>) -> Result<Value, String> {
        let mut pos_args: Vec<Value> = Vec::new();
        let mut kw_args: Vec<(String, Value)> = Vec::new();
        for (kw, v, _) in evaled {
            match kw {
                Some(k) => kw_args.push((k, v)),
                None => pos_args.push(v),
            }
        }
        Ok(Value::str(self.py_str_format(s, &pos_args, &kw_args)?))
    }

    /// `encode(encoding="utf-8", errors="strict")` は bytes を返す（python_builtins_plan.md のタスク 3-1・`ops::codecs`）。
    /// 変換できない文字は ValueError（黙って置き換えない）。
    /// ⚠ 以前は UTF-8 のバイトを int の list で返していた（`"Hi".encode()` が `[72, 105]`。CPython は `b'Hi'`）。
    fn str_encode(&self, s: &str, evaled: Vec<(Option<String>, Value, bool)>) -> Result<Value, String> {
        let (mut encoding, mut errors) = (None, None);
        for (i, (kw, v, _)) in evaled.into_iter().enumerate() {
            match (kw.as_deref(), i) {
                (Some("encoding"), _) | (None, 0) => encoding = Some(v),
                (Some("errors"), _) | (None, 1) => errors = Some(v),
                (Some(other), _) => {
                    return Err(format!("TypeError: encode() got an unexpected keyword argument '{other}'"))
                }
                (None, n) => return Err(format!("TypeError: encode() takes at most 2 arguments ({} given)", n + 1)),
            }
        }
        let encoding = self.str_arg(encoding.as_ref(), "utf-8", "encode", "encoding")?;
        let errors = self.str_arg(errors.as_ref(), "strict", "encode", "errors")?;
        let codec = codecs::Codec::lookup(&encoding)?;
        Ok(Value::Bytes(codecs::encode(s, codec, &errors)?.into()))
    }

    /// `sep.join(iterable)`。文字列でない要素は表示の文字列にする。
    fn str_join(&self, s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
        let iterable = args
            .vals
            .first()
            .ok_or_else(|| "TypeError: join() missing argument 'iterable'".to_string())?;
        let items = match iterable {
            Value::List(lst) => lst.borrow().to_vec(),
            Value::Tuple(t) => t.all_values().to_vec(),
            Value::Generator(g) => {
                // 共有中のジェネレータは持ち主のスレッドだけが読む（object_memory_plan.md 2-10 の ⅳ）
                crate::interpreter::value::check_owner(g, "generator")?;
                let s = g.borrow();
                s.values[s.index..].to_vec()
            }
            other => {
                return Err(format!(
                    "TypeError: join() argument must be iterable, not '{}'",
                    self.type_name(other)
                ))
            }
        };
        let parts: Vec<String> = items.iter().map(|v| self.display(v)).collect();
        Ok(Value::Str(text::join(s, parts.iter().map(String::as_str))))
    }
}

fn swapcase(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_uppercase() {
                c.to_lowercase().next().unwrap_or(c)
            } else {
                c.to_uppercase().next().unwrap_or(c)
            }
        })
        .collect()
}

fn capitalize(s: &str) -> String {
    let mut cs = s.chars();
    match cs.next() {
        None => String::new(),
        Some(c) => c.to_uppercase().collect::<String>() + &cs.as_str().to_lowercase(),
    }
}

fn title(s: &str) -> String {
    let mut result = String::new();
    let mut capitalize_next = true;
    for c in s.chars() {
        if c.is_whitespace() || !c.is_alphanumeric() {
            capitalize_next = true;
            result.push(c);
        } else if capitalize_next {
            result.extend(c.to_uppercase());
            capitalize_next = false;
        } else {
            result.extend(c.to_lowercase());
        }
    }
    result
}

/// 文字列の list の値。
fn text_list<T: AsRef<str>>(parts: impl IntoIterator<Item = T>) -> Value {
    Value::List(crate::interpreter::ListRef::new(parts.into_iter().map(|p| Value::str(p.as_ref())).collect()))
}

/// `strip` / `lstrip` / `rstrip`。空白は CPython と同じ（`text::is_py_space`・open_bugs.md の #27）。
fn strip(s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
    let chars = args.opt_text(0)?;
    let listed = |c: char| chars.is_some_and(|ch| ch.contains(c));
    Ok(Value::str(match (args.method, chars) {
        ("strip", None) => text::py_strip(s),
        ("lstrip", None) => text::py_lstrip(s),
        (_, None) => text::py_rstrip(s),
        ("strip", _) => s.trim_matches(listed),
        ("lstrip", _) => s.trim_start_matches(listed),
        _ => s.trim_end_matches(listed),
    }))
}

/// `split` / `rsplit`。違うのは maxsplit を付けたときにどちらの端から数えるかだけ。
///
/// 区切りを省いた形（空白で分ける）は `text::split_whitespace_limit` が両方を CPython と同じ手順で行う
/// （⚠ 以前は空白 1 文字ずつの `splitn` / `rsplitn` で、`" a  b ".split(None, 1)` が `['a  b ']` だった・open_bugs.md の #25）。
/// 検査: `"a  b  c".split(" ",1)` → `['a', ' b  c']` ／ `.rsplit(" ",1)` → `['a  b ', 'c']`
///       `"x,,y".split(",",1)` → `['x', ',y']` ／ `.rsplit(",",1)` → `['x,', 'y']`（CPython 一致）
///       `" a  b ".split(None,1)` → `['a', 'b ']` ／ `.rsplit(None,1)` → `[' a', 'b']`（CPython 一致）
fn split(s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
    let sep = args.opt_text(0)?;
    let maxsplit = args.int(1, -1)?;
    let from_right = args.method == "rsplit";
    let Some(sep) = sep else {
        return Ok(if maxsplit < 0 {
            text_list(text::py_split_whitespace(s))
        } else {
            text_list(text::split_whitespace_limit(s, maxsplit, from_right))
        });
    };
    // 空の区切りは CPython と同じくエラー（Rust の `split("")` は文字ごとに切って両端に空を足す・open_bugs.md の #16）
    if sep.is_empty() {
        return Err(EMPTY_SEPARATOR.to_string());
    }
    Ok(if maxsplit < 0 {
        text_list(s.split(sep))
    } else if from_right {
        let mut parts: Vec<&str> = s.rsplitn(maxsplit as usize + 1, sep).collect();
        parts.reverse();
        text_list(parts)
    } else {
        text_list(s.splitn(maxsplit as usize + 1, sep))
    })
}

/// `splitlines(keepends=False)`。改行の表と `keepends` は CPython と同じ（`text::split_lines`・open_bugs.md の #27）。`keepends` は
/// 名前で渡しても位置の値に入る（このメソッドの名前つきの引数は `keepends` だけ）。
fn splitlines(s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
    let keepends = match args.vals {
        [] => false,
        [Value::Bool(b)] => *b,
        [Value::Int(n)] => *n != 0,
        [other] => {
            return Err(format!(
                "TypeError: '{}' object cannot be interpreted as an integer",
                runtime_type_name(other)
            ))
        }
        more => return Err(format!("TypeError: splitlines() takes at most 1 argument ({} given)", more.len())),
    };
    Ok(text_list(text::split_lines(s, keepends)))
}

/// `partition` / `rpartition`。
fn partition(s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
    let sep = args.text(0, "sep")?;
    // 空の区切りは CPython と同じくエラー（`find("")` は 0 を返すので、黙って `('', '', s)` になっていた）
    if sep.is_empty() {
        return Err(EMPTY_SEPARATOR.to_string());
    }
    let from_right = args.method == "rpartition";
    let at = if from_right { s.rfind(sep) } else { s.find(sep) };
    let parts = match at {
        Some(i) => [&s[..i], sep, &s[i + sep.len()..]],
        None if from_right => ["", "", s],
        None => [s, "", ""],
    };
    Ok(Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(
        parts.into_iter().map(Value::str).collect(),
    ))))
}

/// `find` / `rfind` / `index` / `rindex`。
///
/// 位置と範囲（`start` / `end`）は**文字の番号**（添字・切り出し・`len` と同じ単位・CPython と同じ。
/// 負は後ろから・範囲外は詰める・`None` は省略と同じ・python_builtins_plan.md のタスク 1-17・ffi_value_exchange_plan.md 7-2）。
/// ⚠ 以前はバイトの番号で、`"γάμμα".find("μ")` が 4（CPython は 2）、文字の途中の `start` を渡すと
///   Rust のパニックで**プロセスごと落ちていた**。負の `start` / `end` も 0 に詰めていた。
fn find(s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
    let sub = args.text(0, "sub")?;
    let found = args.range(s, 1)?.and_then(|(bs, be, first)| {
        let slice = &s[bs..be];
        let hit = if args.method.starts_with('r') { slice.rfind(sub) } else { slice.find(sub) };
        hit.map(|i| first + slice[..i].chars().count())
    });
    match (found, args.method) {
        (Some(i), _) => Ok(Value::Int(i as i64)),
        (None, "find" | "rfind") => Ok(Value::Int(-1)),
        (None, _) => Err("ValueError: substring not found".to_string()),
    }
}

fn count(s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
    let sub = args.text(0, "sub")?;
    let n = match args.range(s, 1)? {
        None => 0,
        Some((bs, be, _)) if sub.is_empty() => s[bs..be].chars().count() + 1,
        Some((bs, be, _)) => s[bs..be].matches(sub).count(),
    };
    Ok(Value::Int(n as i64))
}

/// `startswith(prefix, start, end)` / `endswith(..)`。`prefix` は文字列か文字列の組（どれかに当たれば真）。
/// ⚠ 以前は `start` / `end` を黙って捨て、組を受けなかった（タスク 1-17）。
fn starts_or_ends_with(s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
    let method = args.method;
    let candidates: Vec<&str> = match args.vals.first() {
        Some(Value::Str(p)) => vec![p],
        Some(Value::Tuple(t)) => t
            .all_values()
            .iter()
            .map(|v| match v {
                Value::Str(p) => Ok(&**p),
                other => Err(format!(
                    "TypeError: tuple for {method} must only contain str, not {}",
                    runtime_type_name(other)
                )),
            })
            .collect::<Result<_, _>>()?,
        Some(other) => {
            return Err(format!(
                "TypeError: {method} first arg must be str or a tuple of str, not {}",
                runtime_type_name(other)
            ))
        }
        None => return Err(format!("TypeError: {method}() takes at least 1 argument (0 given)")),
    };
    Ok(Value::Bool(match args.range(s, 1)? {
        None => false,
        Some((bs, be, _)) => {
            let slice = &s[bs..be];
            candidates
                .into_iter()
                .any(|c| if method == "startswith" { slice.starts_with(c) } else { slice.ends_with(c) })
        }
    }))
}

fn replace(s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
    let old = args.text(0, "old")?;
    let new = args.text(1, "new")?;
    let count = args.int(2, -1)?;
    Ok(Value::Str(if count < 0 {
        text::replace(s, old, new)
    } else {
        s.replacen(old, new, count as usize).into()
    }))
}

/// `isdigit` などの文字の判定。`isascii` / `isprintable` は空でも真、ほかは空なら偽。
fn is_kind(s: &str, method: &str) -> bool {
    let all = |f: fn(char) -> bool| !s.is_empty() && s.chars().all(f);
    let has_letter = || s.chars().any(|c| c.is_alphabetic());
    match method {
        "isdigit" => all(|c| c.is_ascii_digit()),
        "isnumeric" => all(|c| c.is_numeric()),
        "isalpha" => all(|c| c.is_alphabetic()),
        "isalnum" => all(|c| c.is_alphanumeric()),
        "isspace" => all(text::is_py_space),
        "isupper" => has_letter() && s.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()),
        "islower" => has_letter() && s.chars().all(|c| !c.is_alphabetic() || c.is_lowercase()),
        "isascii" => s.is_ascii(),
        // CPython と同じ表（`repr` が `\x..` に変えるかと同じ判定・タスク 1-13）。以前は `!is_control()` で、
        // 書式文字（U+200B）・区切り（U+00A0 / U+2028）・未割り当ての符号位置を「表示できる」としていた。
        "isprintable" => s.chars().all(is_printable),
        _ => unreachable!("the caller passes only the names above"),
    }
}

/// `zfill(width)`。幅は文字の数。符号（`+` / `-`）は先頭に残して後ろへ 0 を詰める（CPython と同じ・`"-42".zfill(5)` は `-0042`）。
/// ⚠ 以前はバイトの数で比べ（非 ASCII は詰めなかった）、符号の前に 0 を置いていた（タスク 1-17）。
fn zfill(s: &crate::shared_text::SharedText, args: &StrArgs<'_>) -> Result<Value, String> {
    let width = args.int(0, 0)?.max(0) as usize;
    let n = s.chars().count();
    // 幅を満たしていればレシーバの Rc を使い回す（確保なし）
    if n >= width {
        return Ok(Value::Str(s.clone()));
    }
    let zeros = "0".repeat(width - n);
    Ok(Value::str(match s.strip_prefix(['+', '-']) {
        Some(rest) => format!("{}{zeros}{rest}", &s[..1]),
        None => format!("{zeros}{s}"),
    }))
}

/// `ljust` / `rjust` / `center`。
///
/// ⚠⚠ #65 で**実バグを修正**した。以前の `ljust` は「空白で幅詰めしてから空白を埋め文字へ `replace`」していたので、
/// **元の文字列に含まれる空白まで置換**していた（`"a b".ljust(6, "*")` が CPython の `a b***` に対し `a*b***`）。
/// 同じ処理を 3 回書いた結果なので、3 つとも同じ所で詰める。
fn justify(s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
    let width = args.int(0, 0)?.max(0) as usize;
    let fill = match args.vals.get(1) {
        Some(Value::Str(f)) if f.chars().count() == 1 => &**f,
        None => " ",
        _ => return Err(format!("TypeError: {}() fillchar must be single char str", args.method)),
    };
    let pad = width.saturating_sub(s.chars().count());
    let left = match args.method {
        "ljust" => 0,
        "rjust" => pad,
        _ => pad / 2,
    };
    Ok(Value::str(format!("{}{s}{}", fill.repeat(left), fill.repeat(pad - left))))
}

/// タブを次のタブ位置まで空白で埋める（桁は文字の数・改行で 0 に戻る・`tabsize` が 0 ならタブを消す・CPython と同じ）。
/// ⚠ 以前はタブを `tabsize` 個の空白に置き換えるだけだった（`"ab\tc".expandtabs(4)` が `ab    c`。CPython は `ab  c`・タスク 1-17）。
fn expandtabs(s: &str, tabsize: usize) -> String {
    let mut out = String::with_capacity(s.len());
    let mut col = 0usize;
    for c in s.chars() {
        match c {
            '\t' => {
                if tabsize > 0 {
                    let n = tabsize - col % tabsize;
                    out.extend(std::iter::repeat(' ').take(n));
                    col += n;
                }
            }
            '\n' | '\r' => {
                out.push(c);
                col = 0;
            }
            _ => {
                out.push(c);
                col += 1;
            }
        }
    }
    out
}

/// 正規表現のメソッド（`match` / `search` / `findall` / `sub` / `regex_split`）。
fn regex_method(s: &str, args: &StrArgs<'_>) -> Result<Value, String> {
    let pattern = args.text(0, "pattern")?;
    let opt_text = |m: Option<String>| m.map_or(Value::None, Value::str);
    match args.method {
        "match" => Ok(opt_text(regex_match(s, pattern, args.flags(1)?)?)),
        "search" => Ok(opt_text(regex_search(s, pattern, args.flags(1)?)?)),
        "findall" => Ok(text_list(regex_findall(s, pattern, args.flags(1)?)?)),
        "sub" => {
            let repl = args.text(1, "repl")?;
            let count = args.int(2, 0)?.max(0) as usize;
            Ok(Value::str(regex_sub(s, pattern, repl, count, args.flags(3)?)?))
        }
        "regex_split" => {
            let maxsplit = args.int(1, 0)?.max(0) as usize;
            Ok(text_list(regex_split(s, pattern, maxsplit, args.flags(2)?)?))
        }
        _ => unreachable!("the caller passes only the names above"),
    }
}

/// `find` / `count` / `startswith` などの `start` / `end`（整数か `None`・省略は `None`）。
fn str_index_arg(v: Option<&Value>) -> Result<Option<i64>, String> {
    match v {
        None | Some(Value::None) => Ok(None),
        Some(Value::Int(n)) => Ok(Some(*n)),
        Some(Value::Bool(b)) => Ok(Some(i64::from(*b))),
        Some(other) => Err(format!(
            "TypeError: slice indices must be integers or None or have an __index__ method, not '{}'",
            runtime_type_name(other)
        )),
    }
}

/// `s[start:end]` の範囲を、**文字の番号**で解釈してバイトの範囲にする（CPython の `ADJUST_INDICES`・タスク 1-17）。
/// 負は後ろから数え、長さを超えた `end` は長さに詰める。返すのは（開始のバイト, 終わりのバイト, 開始の文字の番号）。
/// 開始が長さを超える・終わりが開始より前なら `None`（`find` は -1、`count` は 0、`startswith` は偽・CPython と同じ）。
fn str_char_range(s: &str, start: Option<i64>, end: Option<i64>) -> Option<(usize, usize, usize)> {
    let n = s.chars().count() as i64;
    let adjust = |v: i64| if v < 0 { (v + n).max(0) } else { v };
    let st = start.map_or(0, adjust);
    let en = end.map_or(n, |e| adjust(e).min(n));
    if st > n || en < st {
        return None;
    }
    let byte_of = |ci: i64| s.char_indices().nth(ci as usize).map_or(s.len(), |(b, _)| b);
    Some((byte_of(st), byte_of(en), st as usize))
}
