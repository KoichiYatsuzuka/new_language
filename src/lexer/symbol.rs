// lexer/symbol.rs — 演算子・区切り記号のトークン。

use super::chars::Cursor;
use crate::token::Token;

/// 記号文字から演算子・区切り記号のトークンを作る。
///
/// 先頭の文字を消費し、複数の文字から成るトークン（`==`, `->`, `**=` など）は 1 文字先を見て決める。
///
/// # 戻り値
/// 対応する `Token`。知らない文字なら `Token::Unknown(char)`
pub(super) fn lex_symbol(cur: &mut Cursor) -> Token {
    // 次が `=` なら消費して複合代入などの形、そうでなければ単独の形
    let with_eq = |cur: &mut Cursor, eq: Token, plain: Token| if cur.eat('=') { eq } else { plain };
    match cur.bump().unwrap() {
        '(' => Token::LParen,
        ')' => Token::RParen,
        '[' => Token::LBracket,
        ']' => Token::RBracket,
        '{' => Token::LBrace,
        '}' => Token::RBrace,
        '+' => with_eq(cur, Token::PlusEq, Token::Plus),
        // `-` / `-=` / `->`
        '-' if cur.eat('>') => Token::Arrow,
        '-' => with_eq(cur, Token::MinusEq, Token::Minus),
        // `*` / `*=` / `**` / `**=`
        '*' if cur.eat('*') => with_eq(cur, Token::StarStarEq, Token::StarStar),
        '*' => with_eq(cur, Token::StarEq, Token::Star),
        // `/` / `/=` / `//` / `//=`
        '/' if cur.eat('/') => with_eq(cur, Token::SlashSlashEq, Token::SlashSlash),
        '/' => with_eq(cur, Token::SlashEq, Token::Slash),
        '%' => with_eq(cur, Token::PercentEq, Token::Percent),
        '@' => with_eq(cur, Token::AtEq, Token::At),
        // `=` / `==` / `===` / `=>`
        '=' if cur.eat('=') => with_eq(cur, Token::EqEqEq, Token::EqEq),
        '=' if cur.eat('>') => Token::FatArrow,
        '=' => Token::Eq,
        // `!=` / `!>`（スプライス終了）/ `!` 単独（メタ関数の旧い書き方）
        // ⚠ `!>` を 2 文字で取らないと `>` が後続の `=` / `>` を貪欲に食い、`<!name!>= 3` が `>=` になって壊れる
        //   （comptime_metafn_design.md 参考E）。
        '!' if cur.eat('>') => Token::SpliceClose,
        '!' => with_eq(cur, Token::NotEq, Token::Bang),
        // `<` / `<=` / `<<` / `<<=` / `<-` / `<!`（スプライス開始）/ `<|`（値テンプレートの開始）
        // ⚠ `<` は `<` / `=` / `-` としか結合しないので、`<!` を足しても既存の並びを奪わない（同上）。
        '<' if cur.eat('!') => Token::SpliceOpen,
        // ⚠ `|` は前置の演算子ではないので、`<|` を足しても既存の並びを奪わない
        '<' if cur.eat('|') => Token::ValueOpen,
        '<' if cur.eat('<') => with_eq(cur, Token::LtLtEq, Token::LtLt),
        '<' if cur.eat('-') => Token::LeftArrow,
        '<' => with_eq(cur, Token::LtEq, Token::Lt),
        // `>` / `>=` / `>>` / `>>=`
        '>' if cur.eat('>') => with_eq(cur, Token::GtGtEq, Token::GtGt),
        '>' => with_eq(cur, Token::GtEq, Token::Gt),
        '&' => with_eq(cur, Token::AmpEq, Token::Amp),
        // `|` / `|=` / `|>`（値テンプレートの終了）
        '|' if cur.eat('>') => Token::ValueClose,
        '|' => with_eq(cur, Token::PipeEq, Token::Pipe),
        '^' => with_eq(cur, Token::CaretEq, Token::Caret),
        '~' => Token::Tilde,
        // `:` / `::` / `:=`
        ':' if cur.eat(':') => Token::ColonColon,
        ':' => with_eq(cur, Token::ColonEq, Token::Colon),
        ',' => Token::Comma,
        ';' => Token::Semicolon,
        // `.` / `...`（`..` は無い）
        '.' if cur.ch() == Some('.') && cur.ch1() == Some('.') => {
            cur.pos += 2;
            Token::Ellipsis
        }
        '.' => Token::Dot,
        other => Token::Unknown(other),
    }
}
