// stmts/decorators.rs — 宣言に付ける装飾子 `@deco` / `@[a, b]` の構文。
//
// メタ関数の装飾子も実行時の装飾子も同じ `@` で書く。名前がどちらを指すかは import の先まで見ないと決まらないので、両方が書ける
// `fn` と `class` では `decorators` に読んでおき、展開器が分ける（metafn_syntax_plan.md 2-4）。ほかの宣言とメンバーに付けられるのは
// メタ関数だけなので、初めから [`Stmt::MetaDecorated`] で包む。
//
// 旧い書き方の `!deco` も、書き換えが済むまで読む（metafn_syntax_plan.md のフェーズ 4 で外す）。

use {
    super::metafn::reject_nested_fn,
    crate::ast::{Expr, SeqEntry, Stmt},
    crate::parser::Parser,
    crate::token::{Spanned, Token},
};

/// `tokens[at..]` に並ぶ `@` の行の始まりと、その最後に、装飾される宣言の始まり。
///
/// ⚠ 行の終わりは最初の `NEWLINE`。字句解析は括弧の中で改行を出さないので、何行にも渡る引数も 1 行になる。
pub(crate) fn decorator_lines(tokens: &[Spanned], at: usize) -> Vec<usize> {
    let mut starts = vec![at];
    let mut line = at;
    while tokens.get(line).is_some_and(|t| t.token == Token::At) {
        let end = tokens[line..].iter().position(|t| t.token == Token::Newline).map_or(tokens.len(), |n| line + n);
        line = tokens[end..].iter().position(|t| t.token != Token::Newline).map_or(tokens.len(), |n| end + n);
        starts.push(line);
    }
    starts
}

/// 装飾子の行と、それに続く宣言を読む。`in_class`: クラスか trait の本体の中か。
pub(crate) fn parse_decorated(p: &mut Parser, in_class: bool) -> Result<Stmt, String> {
    let mark = p.current().clone();
    let count = meta_line_count(p, in_class);
    if count == 0 {
        return parse_function_or_class(p);
    }
    let (mut decorators, mut spans) = (Vec::new(), Vec::new());
    while *p.current() == mark && decorators.len() < count {
        spans.push(p.current_span());
        decorators.push(parse_line(p, &mark)?);
    }
    let target = if in_class { p.parse_class_stmt()? } else { p.parse_stmt()? };
    if !is_decoratable(&target) {
        return Err(format!(
            "`{mark}` decorators can only be applied to a class, enum, new_type, function, field or \
             variable binding, got `{}`",
            crate::stmt_walk::stmt_kind_of(&target)
        ));
    }
    Ok(Stmt::MetaDecorated { decorators, spans, target: Box::new(target), section: None })
}

/// 今の行からいくつの装飾子を [`Stmt::MetaDecorated`] に入れるか。0 なら、全部を宣言の `decorators` に入れる。
///
/// `fn` と `class` の前では、同時適用の行（`@[..]`・メタ関数だけが書ける）まで。
fn meta_line_count(p: &Parser, in_class: bool) -> usize {
    if *p.current() != Token::At {
        return usize::MAX;
    }
    let lines = decorator_lines(&p.tokens, p.pos);
    let token = |i: usize| p.tokens.get(i).map(|t| &t.token);
    let (decl, lines) = lines.split_last().expect("at least the start");
    if in_class || !matches!(token(*decl), Some(Token::Fn | Token::Class)) {
        return lines.len();
    }
    lines.iter().rposition(|at| token(at + 1) == Some(&Token::LBracket)).map_or(0, |i| i + 1)
}

/// `@` の行と `fn` / `class` を読み、装飾子を宣言の `decorators` に入れる。
fn parse_function_or_class(p: &mut Parser) -> Result<Stmt, String> {
    let mut decorators = Vec::new();
    while *p.current() == Token::At {
        decorators.push(parse_line(p, &Token::At)?);
    }
    reject_nested_fn(p)?;
    match p.current() {
        Token::Fn => p.parse_fn_def_decorated(decorators),
        Token::Class if p.block_depth > 0 && p.metafn_depth == 0 => Err(p.nested_definition_error()),
        _ => p.parse_class_def_decorated(decorators),
    }
}

/// 装飾子 1 行を、後ろの空行まで読む。
fn parse_line(p: &mut Parser, mark: &Token) -> Result<Expr, String> {
    p.advance(); // `@` を消費
    let together = *p.current() == Token::LBracket;
    let deco = p.parse_expr()?;
    if together {
        check_together(&deco, mark)?;
    }
    while *p.current() == Token::Newline {
        p.advance();
    }
    Ok(deco)
}

/// 同時適用 `@[a, b]` の並びの形を確かめる。
fn check_together(deco: &Expr, mark: &Token) -> Result<(), String> {
    let plain = |e: &SeqEntry| matches!(e, SeqEntry::Item(e) if !matches!(e, Expr::List(..)));
    match deco {
        Expr::List(items, _) if items.is_empty() => Err(format!("`{mark}[]` applies no decorator; write at least one, as in `{mark}[a, b]`")),
        Expr::List(items, _) if items.iter().all(plain) => Ok(()),
        _ => Err(format!("`{mark}[..]` takes the decorators to apply together, one by one, as in `{mark}[a, b(1)]`")),
    }
}

/// メタ関数の装飾子を付けられる宣言か。
///
/// ⚠ `Stmt` はほとんどの種類が対象外なので、受け付けるものを並べる（網羅の match にしない）。
fn is_decoratable(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::ClassDef { .. }
            | Stmt::FnDef { .. }
            | Stmt::GenDef { .. }
            | Stmt::EnumDef { .. }
            | Stmt::NewTypeDef { .. }
            | Stmt::Field { .. }
            | Stmt::Let(..)
            | Stmt::Mut(..)
            | Stmt::Const(..)
            | Stmt::Static { .. }
            // 旧い `!a` の行の下に `@b` の行を書いた形
            | Stmt::MetaDecorated { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::decorator_lines;

    #[test]
    fn decorator_lines_start_at_each_mark_and_end_at_the_declaration() {
        let src = "let a = 1\n@one\n\n# note\n@two(1,\n     2)\nfn f() -> int:\n    return 1\n";
        let tokens = crate::lexer::Lexer::new(src, "t.ar").tokenize();
        let at = tokens.iter().position(|t| t.token == crate::token::Token::At).unwrap();
        let lines: Vec<_> = decorator_lines(&tokens, at).iter().map(|i| tokens[*i].span.line).collect();
        assert_eq!(lines, vec![2, 5, 7]);
        // 装飾子の無い所では、始まりだけ
        assert_eq!(decorator_lines(&tokens, 0), vec![0]);
    }
}
