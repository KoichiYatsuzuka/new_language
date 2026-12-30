// parser/old_meta.rs — メタ関数の旧い書き方を、新しい書き方を示すエラーにする（metafn_syntax_plan.md D-4）。
//
//   exprconst !fn f(..)  → meta f(..)          !deco(..)  → @deco(..)
//   exprconst fn f(..)   → pre f(..)           ^Box[int]  → reflect(Box[int])
//
// どれも、ほかの意味では使えない並びだけを見る（中置の `^` は排他的論理和・`!=` は別のトークン）。

use super::Parser;
use crate::token::Token;

/// 今の文が、旧い書き方の定義（`exprconst fn` / `exprconst !fn`）か装飾子（`!名前`）ならエラーにする。
pub(super) fn reject_old_stmt(p: &Parser) -> Result<(), String> {
    match p.current() {
        word if word.is_name("exprconst") && matches!(token(p, 1), Token::Fn | Token::Bang) => Err(old_definition(p)),
        Token::Bang => old_decorator(p).map_or(Ok(()), Err),
        _ => Ok(()),
    }
}

/// 今の位置から `ahead` 個先のトークン。
fn token(p: &Parser, ahead: usize) -> &Token {
    p.tokens.get(p.pos + ahead).map_or(&Token::Eof, |t| &t.token)
}

fn old_definition(p: &Parser) -> String {
    let placing = *token(p, 1) == Token::Bang;
    let (old, new, what) = if placing { ("exprconst !fn", "meta", "places code") } else { ("exprconst fn", "pre", "returns a value") };
    let name = match token(p, if placing { 3 } else { 2 }) {
        Token::Ident(name) => name,
        _ => "f",
    };
    format!("`{old}` is the old way to define a metafunction that {what}; write `{new} {name}(..)`")
}

/// `!` の後が装飾子の形でなければ `None`（ふつうの構文エラーになる）。
fn old_decorator(p: &Parser) -> Option<String> {
    let mut deco = match token(p, 1) {
        Token::LBracket => "[..]".to_string(),
        Token::Ident(name) => name.clone(),
        _ => return None,
    };
    let mut at = 2;
    while let (Token::Dot, Token::Ident(name)) = (token(p, at), token(p, at + 1)) {
        deco = format!("{deco}.{name}");
        at += 2;
    }
    if *token(p, at) == Token::LParen {
        deco += "(..)";
    }
    Some(format!("`!{deco}` is the old way to write a decorator; write `@{deco}`"))
}

/// 前置の `^` のエラー。`^p.Engine.fields` は、どこまでが宣言の名前か字句だけでは決まらないので、名前だけのときに書き換えた形を示す。
pub(super) fn old_meta_info(p: &Parser) -> String {
    match (token(p, 1), token(p, 2)) {
        (Token::Ident(name), next) if !matches!(next, Token::Dot | Token::LBracket | Token::ValueOpen) => {
            format!("`^{name}` is the old way to read the meta information of a declaration; write `reflect({name})`")
        }
        _ => "a prefix `^` is the old way to read the meta information of a declaration; write `reflect(..)` around its name, as in \
              `reflect(Box[int]).fields`"
            .to_string(),
    }
}
