// ops/text.rs — 文字列の値（`SharedText`）を作る部品（speed_plan.md 2-4・2-2・2-32）。
//
// `Value::str(String)` は、`String` を作ってから `SharedText` へ写すので、確保を 2 回・コピーを 1 回する。短い文字列を作る操作では
// それが時間の大半になる。ここは長さを先に決めて 1 回の確保で作る。

use crate::shared_text::{SharedText, TextWriter};

/// 長さ `len` バイトの文字列を、1 回の確保で作る（余白なし）。`fill` は UTF-8 の文字列の配列をちょうど `len` バイト書くこと。
/// ⚠ 書いた長さが合わなければパニックする（壊れた文字列を作らない）。
pub(crate) fn build_text(len: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
    SharedText::build(len, len, fill)
}

/// 文字列をつなぐ。`a` のボックスに余白があれば書き足す（[`SharedText::append`]。`a` は変わらない）。
#[inline]
pub(crate) fn concat2(a: &SharedText, b: &str) -> SharedText {
    a.append(b.len(), |w| w.push(b))
}

/// 大文字・小文字にする（`str.upper` / `str.lower`）。ASCII だけの文字列は 1 バイトずつ、ほかは Unicode の規則。
pub(crate) fn upper(s: &str) -> SharedText {
    if !s.is_ascii() {
        return SharedText::from(s.to_uppercase());
    }
    build_text(s.len(), |w| w.push_ascii(s, u8::to_ascii_uppercase))
}

pub(crate) fn lower(s: &str) -> SharedText {
    if !s.is_ascii() {
        return SharedText::from(s.to_lowercase());
    }
    build_text(s.len(), |w| w.push_ascii(s, u8::to_ascii_lowercase))
}

/// 1 文字の文字列ならその文字（1 文字の検索は、文字で探すほうが速い: 文字列の検索は毎回の準備がある）。
#[inline]
fn single_char(s: &str) -> Option<char> {
    let mut cs = s.chars();
    match (cs.next(), cs.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

/// `s.split(sep)` の部分（区切りは空でない）。
pub(crate) fn split_parts<T>(s: &str, sep: &str, make: impl FnMut(&str) -> T) -> Vec<T> {
    match single_char(sep) {
        Some(c) => s.split(c).map(make).collect(),
        None => s.split(sep).map(make).collect(),
    }
}

/// CPython の `str.isspace()` と同じ空白か（open_bugs.md の #27）: Unicode の White_Space（`char::is_whitespace`）に、情報分離子
/// `\x1c`〜`\x1f`（CPython は双方向の種類が B / S の文字も空白とする）を足したもの。2 つの違いはこの 4 文字だけ（CPython 3.12 で
/// 全部の文字を突き合わせた）。`str` の `split()` / `rsplit()` / `strip()` 系 / `isspace()` が使う。
/// ⚠ 以前は `char::is_whitespace`（`split_whitespace` / `trim`）で、`("a" + chr(28) + "b").split()` が分けなかった。
/// ⚠ `int()` / `float()` の前後の空白は**これではない**: CPython も ASCII の範囲では `\x1c`〜`\x1f` を除かない（`int(" 7\x1c")` は
///   `ValueError`）ので、`trim()`（Rust の White_Space）のままでよい。`bytes` は ASCII の空白だけ（`bytes_methods.rs`）。
/// ⚠ 形は `char::is_whitespace` と同じ（ASCII を先に 1 つの `matches!` で見て、ASCII でなければ Unicode の表）。
#[inline]
pub(crate) fn is_py_space(c: char) -> bool {
    matches!(c, '\t'..='\r' | '\x1c'..=' ') || (c > '\x7f' && c.is_whitespace())
}

/// 引数なしの `s.strip()` / `lstrip()` / `rstrip()`（[`is_py_space`] を除く）。
pub(crate) fn py_strip(s: &str) -> &str {
    s.trim_matches(is_py_space)
}

pub(crate) fn py_lstrip(s: &str) -> &str {
    s.trim_start_matches(is_py_space)
}

pub(crate) fn py_rstrip(s: &str) -> &str {
    s.trim_end_matches(is_py_space)
}

/// 区切りを省いた `s.split()` の部分（[`is_py_space`] の並びで分け、空の部分は入れない）。
pub(crate) fn py_split_whitespace(s: &str) -> impl Iterator<Item = &str> {
    s.split(is_py_space).filter(|p| !p.is_empty())
}

/// `s.splitlines(keepends)`（CPython と同じ改行の表・open_bugs.md の #27）: `\n` / `\r` / `\r\n` / `\v` / `\f` / `\x1c` / `\x1d` /
/// `\x1e` / `\x85` / ` ` / ` `。最後の改行の後ろが空なら部分を足さない（`"a\n"` は `['a']`・`""` は `[]`）。
/// `keepends` なら部分に改行を残す。
/// ⚠ 以前は Rust の `lines()`（`\n` と `\r\n` だけ）で、`"a\rb"` を分けず、`keepends` の引数を黙って捨てていた。
/// ⚠ 改行の表は空白（[`is_py_space`]）と別: `\x1f` は空白だが改行ではない（CPython と同じ）。
pub(crate) fn split_lines(s: &str, keepends: bool) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if !matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}') {
            continue;
        }
        let mut end = i + c.len_utf8();
        if c == '\r' && chars.peek().is_some_and(|&(_, n)| n == '\n') {
            chars.next();
            end += 1;
        }
        parts.push(if keepends { &s[start..end] } else { &s[start..i] });
        start = end;
    }
    if start < s.len() {
        parts.push(&s[start..]);
    }
    parts
}

/// `s.split(None, maxsplit)` / `s.rsplit(None, maxsplit)` の部分（`from_right` が `rsplit`）。CPython の `split_whitespace` /
/// `rsplit_whitespace` と同じ手順: 空白の連続を 1 つの区切りとし、両端の空白は部分に入れない。`maxsplit` 回（負は無制限）
/// 切ったら、残りは切り始めた側の空白だけを除いて最後の部分にする（反対の端の空白は残る: `" a  b ".split(None, 1)` は
/// `['a', 'b ']`・`rsplit` は `[' a', 'b']`）。`rsplit` の部分も前から並べる。
/// ⚠ 以前は空白 1 文字ずつで `splitn` / `rsplitn` し、連続した空白と両端の空白を区切りとして数えていた（open_bugs.md の #25）。
/// ⚠ 空白は [`is_py_space`]（`split()` の [`py_split_whitespace`] と同じ）。
pub(crate) fn split_whitespace_limit(s: &str, maxsplit: i64, from_right: bool) -> Vec<&str> {
    let mut left = usize::try_from(maxsplit).unwrap_or(usize::MAX);
    let mut parts = Vec::new();
    let mut rest = s;
    loop {
        rest = if from_right { py_rstrip(rest) } else { py_lstrip(rest) };
        if rest.is_empty() {
            break;
        }
        if left == 0 {
            parts.push(rest);
            break;
        }
        left -= 1;
        if from_right {
            match rest.char_indices().rev().find(|&(_, c)| is_py_space(c)) {
                Some((i, c)) => {
                    parts.push(&rest[i + c.len_utf8()..]);
                    rest = &rest[..i];
                }
                None => {
                    parts.push(rest);
                    break;
                }
            }
        } else {
            match rest.find(is_py_space) {
                Some(i) => {
                    parts.push(&rest[..i]);
                    rest = &rest[i..];
                }
                None => {
                    parts.push(rest);
                    break;
                }
            }
        }
    }
    if from_right {
        parts.reverse();
    }
    parts
}

/// `s.replace(old, new)`。
pub(crate) fn replace(s: &str, old: &str, new: &str) -> SharedText {
    let Some(c) = single_char(old) else { return SharedText::from(s.replace(old, new)) };
    let hits = s.matches(c).count();
    if hits == 0 {
        return SharedText::from(s);
    }
    build_text(s.len() - hits * old.len() + hits * new.len(), |w| {
        let mut first = true;
        for part in s.split(c) {
            if !first {
                w.push(new);
            }
            first = false;
            w.push(part);
        }
    })
}

/// 部分列 `sub` の最初の位置（バイト）。
pub(crate) fn find(s: &str, sub: &str) -> Option<usize> {
    match single_char(sub) {
        Some(c) => s.find(c),
        None => s.find(sub),
    }
}

/// `sep.join(parts)`。
pub(crate) fn join<'a>(sep: &str, parts: impl Iterator<Item = &'a str> + Clone) -> SharedText {
    let (n, bytes) = parts.clone().fold((0usize, 0usize), |(n, b), p| (n + 1, b + p.len()));
    if n == 0 {
        return SharedText::from("");
    }
    build_text(bytes + sep.len() * (n - 1), |w| {
        for (i, p) in parts.enumerate() {
            if i > 0 {
                w.push(sep);
            }
            w.push(p);
        }
    })
}

#[cfg(test)]
#[path = "text/tests.rs"]
mod tests;
