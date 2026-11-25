// ops/text.rs — 文字列の値（`Rc<str>`）を作る部品（speed_plan.md 2-4・2-2）。
//
// `Value::str(String)` は、`String` を作ってから `Rc<str>` へ写すので、確保を 2 回・写しを 1 回する。短い文字列を作る操作では
// それが時間の大半になる。ここは長さを先に決めて `Rc<str>` を 1 回の確保で作る。

use std::mem::MaybeUninit;
use std::rc::Rc;

/// 組み立て先（[`build_text`]）。書いた長さを数える。
pub(crate) struct TextWriter<'a> {
    buf: &'a mut [MaybeUninit<u8>],
    len: usize,
}

impl TextWriter<'_> {
    #[inline]
    pub(crate) fn push(&mut self, s: &str) {
        // ⚠ 確保した長さを超える書き込みはここで止まる（スライスの範囲外）
        let dst = &mut self.buf[self.len..self.len + s.len()];
        // SAFETY: 長さの同じ重ならない領域（`s` は呼び出し側の文字列、`dst` は確保したばかりの領域）。
        unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), dst.as_mut_ptr().cast::<u8>(), s.len()) };
        self.len += s.len();
    }
}

/// 長さ `len` バイトの文字列を、1 回の確保で作る。`fill` は UTF-8 の文字列の並びをちょうど `len` バイト書くこと。
/// ⚠ 書いた長さが合わなければパニックする（壊れた文字列を作らない）。
pub(crate) fn build_text(len: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> Rc<str> {
    let mut rc = Rc::<[u8]>::new_uninit_slice(len);
    let buf = Rc::get_mut(&mut rc).expect("just allocated");
    let mut w = TextWriter { buf, len: 0 };
    fill(&mut w);
    assert_eq!(w.len, len, "the text must have the length it was allocated with");
    // SAFETY: 全部のバイトを書いた（上の照合）。中身は `&str` を並べたものなので UTF-8。`Rc<[u8]>` と `Rc<str>` は同じ配置。
    unsafe {
        let bytes: Rc<[u8]> = rc.assume_init();
        Rc::from_raw(Rc::into_raw(bytes) as *const str)
    }
}

/// 文字列をつなぐ。
#[inline]
pub(crate) fn concat2(a: &str, b: &str) -> Rc<str> {
    build_text(a.len() + b.len(), |w| {
        w.push(a);
        w.push(b);
    })
}

/// 大文字・小文字にする（`str.upper` / `str.lower`）。ASCII だけの文字列は 1 バイトずつ、ほかは Unicode の規則。
pub(crate) fn upper(s: &str) -> Rc<str> {
    if !s.is_ascii() {
        return Rc::from(s.to_uppercase());
    }
    let mut r: Rc<str> = Rc::from(s);
    Rc::get_mut(&mut r).expect("just allocated").make_ascii_uppercase();
    r
}

pub(crate) fn lower(s: &str) -> Rc<str> {
    if !s.is_ascii() {
        return Rc::from(s.to_lowercase());
    }
    let mut r: Rc<str> = Rc::from(s);
    Rc::get_mut(&mut r).expect("just allocated").make_ascii_lowercase();
    r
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

/// `s.replace(old, new)`。
pub(crate) fn replace(s: &str, old: &str, new: &str) -> Rc<str> {
    let Some(c) = single_char(old) else { return Rc::from(s.replace(old, new)) };
    let hits = s.matches(c).count();
    if hits == 0 {
        return Rc::from(s);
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
pub(crate) fn join<'a>(sep: &str, parts: impl Iterator<Item = &'a str> + Clone) -> Rc<str> {
    let (n, bytes) = parts.clone().fold((0usize, 0usize), |(n, b), p| (n + 1, b + p.len()));
    if n == 0 {
        return Rc::from("");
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
