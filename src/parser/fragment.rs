// fragment.rs — メタ関数の `code:` に書いた行が、置けるプログラムの一部になりうるかを確かめる（metafn_env_plan.md 2-6）。
//
// `code:` の中身は、組み立て終わって置くときに 1 度だけ読む（`meta_expand::code::code_to_stmts`）。本体の無い `if` の行や仮引数の並びの
// ような途中までの断片を書けるようにするためで、書いた所では字句を控えるだけにしている。ここでは、どう続けても正しくならない行だけを
// 先に見つける。
//
// 判定は本物のパーサで行う（文法の規則を書き直さない）。行を [`LINES`] / [`PARTS`] の書き出しの後に置いて読み、行の字句の途中で止まれば、
// その書き出しの後では誤り。行の終わりまで読めれば、続きを足して正しくなりうる。どの書き出しの後でも誤りなら、その行は誤り。

use super::types::tokens_of;
use super::Parser;
use crate::token::{Span, Spanned, Token};

/// 1 行が書ける所。それぞれの書き出しの直後にその行を置く。
const LINES: [&str; 12] = [
    "fn f():\n    for i in x:\n        ",
    "class C:\n    fn m(self):\n        for i in x:\n            ",
    "protocol P:\n    fn m(self) -> int:\n        ",
    "meta f():\n    ",
    "",
    "class C:\n    ",
    "trait T:\n    ",
    "protocol P:\n    ",
    "enum E:\n    ",
    "match x:\n    ",
    "if x:\n    pass\n",
    "try:\n    pass\n",
];

/// 行の途中に差し込める所（末尾の空白は、目印の名前とつながらないように置く。`<! 1 行の Code !>`・仮引数や実引数の並び、式の続き、型など）。
const PARTS: [&str; 13] = [
    "f(x ",
    "f( ",
    "fn f(a: int ",
    "fn f( ",
    "fn f() ",
    "fn f ",
    "let x ",
    "let x: ",
    "x ",
    "[x ",
    "[x for x ",
    "{x ",
    "f(x is ",
];

/// 途中までの行の続き。止まった所が、続きが無いために手前まで戻った所（`x is m.`・`f(a=1, b`・`zeros<|3|>`）でないかを、続けてみて確かめる。
const TAILS: [&str; 6] = ["", "after", "= after", "after.member", ".member", "(after)"];

/// 確かめる 1 行。
pub(crate) struct FragmentLine {
    /// 行の字句。差し込みは、差し込まれる字句の代わりに置き換えてある
    pub(crate) tokens: Vec<Spanned>,
    /// 何が差し込まれるか分からない所（1 行の `Code` など）で切ってあるか。`tokens` はその手前まで
    pub(crate) cut: bool,
    /// 行のまま置かれるか（`quote` に直接渡した `code:`）。偽なら、ほかの行の途中に差し込まれるかもしれない
    pub(crate) whole: bool,
}

impl FragmentLine {
    /// 行がどう続けても正しくならなければ、誤っている字句の位置と、いちばん先まで読めた読み方のエラー。
    pub(crate) fn error(&self) -> Option<(Span, String)> {
        let tokens = without_bases(&self.tokens);
        let first = &tokens.first()?.token;
        // `import` は読むだけで先のモジュールを探しに行くので、置いたときに見る。`alias` は右辺を型として読み直すために行の先頭へ戻るので、
        // 止まった位置からは分からない
        if matches!(first, Token::Import | Token::From | Token::Alias) {
            return None;
        }
        let parts: &[&str] = if self.whole { &[] } else { &PARTS };
        let mut furthest: Option<(usize, String)> = None;
        for before in LINES.iter().chain(parts) {
            let (at, message) = stopped_at(before, &tokens, self)?;
            if furthest.as_ref().is_none_or(|(best, _)| at > *best) {
                furthest = Some((at, message));
            }
        }
        let (at, message) = furthest?;
        let span = tokens.get(at).or(tokens.last())?.span.clone();
        Some((span, message))
    }
}

/// `before` の後に `tokens` を置いて読み、`tokens` の途中で止まれば、その字句の番号とエラー。
fn stopped_at(before: &str, tokens: &[Spanned], line: &FragmentLine) -> Option<(usize, String)> {
    // 書き出しの後の字下げまで字句にするために、目印の名前を付けて読み、目印から後ろを捨てる
    let mut all = tokens_of(&format!("{before}after_here\n"), "<code>");
    let start = all.iter().position(|t| matches!(&t.token, Token::Ident(n) if n == "after_here"))?;
    all.truncate(start);
    all.extend_from_slice(tokens);
    let end = all.len();
    let last = tokens.last()?.span.clone();
    // 行のまま置かれるなら、行の終わりで止まるのも誤り（`let x =` の続きは次の行に書けない）
    let complete = line.whole && !line.cut;
    let tails: &[&str] = if complete { &[""] } else { &TAILS };
    let mut first = None;
    for tail in tails {
        let mut read = all.clone();
        read.extend(tokens_of(tail, "<code>").into_iter().filter(|t| !matches!(t.token, Token::Newline | Token::Eof)));
        read.push(Spanned { token: Token::Newline, span: last.clone() });
        read.push(Spanned { token: Token::Eof, span: last.clone() });
        let mut parser = Parser::new(read, None);
        // 置く所の `reflect` が利用者のものかは、行だけでは分からない（組み込みの方は `meta f():` の後で読む）
        parser.set_own_reflect();
        let message = parser.parse_program().err()?;
        let stopped = if complete { parser.pos <= end } else { parser.pos < end };
        // 書き出しの方へ戻って止まったエラーは、行の誤りとは言えない
        if !stopped || parser.pos < start {
            return None;
        }
        first.get_or_insert((parser.pos - start, message));
    }
    first
}

/// `class C(Base):` の基底を除いた字句。基底に書けるのは宣言の見えている trait だけで、見えるものは置く所で決まる。
fn without_bases(tokens: &[Spanned]) -> Vec<Spanned> {
    let mut out = tokens.to_vec();
    if matches!(out.first().map(|t| &t.token), Some(Token::Class)) {
        let find = |t: &Token| out.iter().position(|s| s.token == *t);
        if let (Some(open), Some(close)) = (find(&Token::LParen), find(&Token::RParen)) {
            out.drain(open..=close);
        }
    }
    out
}

#[cfg(test)]
mod tests;
