// ops/text.rs — 文字列の値（`SharedText`）を作る部品（speed_plan.md 2-4・2-2・2-32）。
//
// `Value::str(String)` は、`String` を作ってから `SharedText` へ写すので、確保を 2 回・写しを 1 回する。短い文字列を作る操作では
// それが時間の大半になる。ここは長さを先に決めて 1 回の確保で作る。

use crate::shared_text::{SharedText, TextWriter};

/// 長さ `len` バイトの文字列を、1 回の確保で作る（余白なし）。`fill` は UTF-8 の文字列の並びをちょうど `len` バイト書くこと。
/// ⚠ 書いた長さが合わなければパニックする（壊れた文字列を作らない）。
pub(crate) fn build_text(len: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
    SharedText::build(len, len, fill)
}

/// 文字列をつなぐ。`a` の箱に余白があれば書き足す（[`SharedText::append`]。`a` は変わらない）。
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

/// `s.split(None, maxsplit)` / `s.rsplit(None, maxsplit)` の部分（`from_right` が `rsplit`）。CPython の `split_whitespace` /
/// `rsplit_whitespace` と同じ手順: 空白の並びを 1 つの区切りとし、両端の空白は部分に入れない。`maxsplit` 回（負は無制限）
/// 切ったら、残りは切り始めた側の空白だけを除いて最後の部分にする（反対の端の空白は残る: `" a  b ".split(None, 1)` は
/// `['a', 'b ']`・`rsplit` は `[' a', 'b']`）。`rsplit` の部分も前から並べる。
/// ⚠ 以前は空白 1 文字ずつで `splitn` / `rsplitn` し、連続した空白と両端の空白を区切りとして数えていた（open_bugs.md の #25）。
/// ⚠ 空白は `char::is_whitespace`（`split()` の `split_whitespace` と同じ）。
pub(crate) fn split_whitespace_limit(s: &str, maxsplit: i64, from_right: bool) -> Vec<&str> {
    let mut left = usize::try_from(maxsplit).unwrap_or(usize::MAX);
    let mut parts = Vec::new();
    let mut rest = s;
    loop {
        rest = if from_right { rest.trim_end() } else { rest.trim_start() };
        if rest.is_empty() {
            break;
        }
        if left == 0 {
            parts.push(rest);
            break;
        }
        left -= 1;
        if from_right {
            match rest.char_indices().rev().find(|&(_, c)| c.is_whitespace()) {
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
            match rest.find(char::is_whitespace) {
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
