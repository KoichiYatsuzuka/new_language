// exprs/variadic.rs — 呼び出しの可変長引数 `... = a, b` / `... = *xs` を読む。

use super::Parser;
use crate::ast::CallArg;
use crate::token::Token;

/// 可変長引数 `... = A, B, C` か `... = *xs`（metafn_env_plan.md 6-3）。`...` の位置から読む。
/// `*xs` はほかの値と並べては書けない（混ぜたいときは `... = *[1, *xs]`）。
pub(super) fn variadic_arg(p: &mut Parser) -> Result<CallArg, String> {
    p.advance(); // `...`
    p.advance(); // `=`
    let mut items = Vec::new();
    let mut spread = false;
    while !matches!(p.current(), Token::RParen | Token::Eof) {
        let star = *p.current() == Token::Star;
        if spread || (star && !items.is_empty()) {
            return Err("`*` after `... =` must be the only value (write `... = *[a, *xs]` to pass more)".to_string());
        }
        if star {
            p.advance();
            spread = true;
        }
        items.push(p.parse_expr()?);
        if *p.current() != Token::Comma {
            break;
        }
        p.advance();
    }
    match items.pop() {
        None => Err("ParseError: variadic argument `... = ...` requires at least one expression".to_string()),
        Some(xs) if spread => Ok(CallArg::VariadicSpread(xs)),
        Some(last) => {
            items.push(last);
            Ok(CallArg::Variadic(items))
        }
    }
}
