// parser/reflect.rs — 宣言のメタ情報を作る式 `reflect(宣言)` の構文（metafn_syntax_plan.md D-8）。
//
// `reflect` は予約語ではない。メタ関数の中ではいつも組み込みとして読み、外では、同じ名前を利用者が束縛している所（[`own_ranges`]）だけ
// 利用者のものとして読む。
//
// 旧い書き方の `^対象` も、書き換えが済むまで読む（同じ計画のフェーズ 4 で外す）。

use std::ops::Range;

use super::{meta_def_at, Parser};
use crate::ast::Expr;
use crate::token::{Spanned, Token, REFLECT};

/// 今の位置が、メタ情報の式（組み込みの `reflect(..)` か、旧い `^対象`）の始まりか。
pub(super) fn at_meta_info(p: &Parser) -> bool {
    *p.current() == Token::Caret || p.current().is_name(REFLECT) && *p.peek1() == Token::LParen && (p.metafn_depth > 0 || !owns_reflect(p))
}

/// 今の位置で `reflect` が利用者の名前か（メタ関数の外で見る）。
pub(super) fn owns_reflect(p: &Parser) -> bool {
    p.own_reflect.iter().any(|r| r.contains(&p.pos))
}

/// メタ情報の式 `reflect(宣言)` を読む。旧い `^対象` もここで受ける。
///
/// 書けるのは、メタ関数の中か、呼び出しの実引数の中だけ。本来の規則は「**メタ関数**の呼び出しの実引数」だが、呼び先がメタ関数かは
/// 構文解析では分からないので、正しいコードを弾かない側に緩く受け、展開器が呼び先を確かめる。
pub(super) fn parse_meta_info(p: &mut Parser) -> Result<Expr, String> {
    if *p.current() == Token::Caret {
        return parse_caret(p);
    }
    if p.metafn_depth == 0 && p.call_arg_depth == 0 {
        return Err("`reflect(..)` can only be written inside a metafunction or as an argument to one".to_string());
    }
    p.advance(); // `reflect` を消費
    p.advance(); // `(` を消費
    if !matches!(p.current(), Token::Ident(_)) {
        return Err(not_a_declaration(p));
    }
    let mut target = p.parse_primary()?;
    while *p.current() == Token::Dot {
        target = p.parse_attr_suffix(target)?;
    }
    // 対象は宣言なので、`[..]` は添字でなく型引数（`reflect(Box[int])`）
    while *p.current() == Token::LBracket {
        target = p.parse_type_arg_suffix(target)?;
    }
    let info = parse_given_values(p, Expr::MetaInfo(Box::new(target)))?;
    if *p.current() != Token::RParen {
        return Err(not_a_declaration(p));
    }
    p.advance();
    Ok(info)
}

fn not_a_declaration(p: &Parser) -> String {
    format!("`reflect(..)` takes one declaration, written by its name (as in `reflect(Box[int])`), got `{}`", p.current())
}

/// `^対象` — 旧い書き方。`.` より強く束縛し、対象に取り込むのは名前と `[..]`・`<|..|>` まで（`^Box[int].fields` は
/// `reflect(Box[int]).fields`）。
fn parse_caret(p: &mut Parser) -> Result<Expr, String> {
    if p.metafn_depth == 0 && p.call_arg_depth == 0 {
        return Err("`^` (the meta-info operator) can only be written inside a metafunction or as an argument to one".to_string());
    }
    p.advance(); // `^` を消費
    // ⚠ `^^` は D10 で廃止。素通しすると `^(^x)` として通ってしまうので明示的に弾く。
    if *p.current() == Token::Caret {
        return Err("`^^` was removed; write `^` once and follow it with a projection (for example `^T.fields`)".to_string());
    }
    let mut target = p.parse_primary()?;
    // `^p.Engine.fields` — `p` が `import` したモジュールなら、`p.Engine` のメタ情報の `fields`（metafn_env_plan.md D-14）
    while *p.current() == Token::Dot && target.dotted_path().is_some_and(|path| p.meta_modules.is_module(&path) || super::dependent::values_follow(p)) {
        target = p.parse_attr_suffix(target)?;
    }
    while *p.current() == Token::LBracket {
        target = p.parse_type_arg_suffix(target)?;
    }
    parse_given_values(p, Expr::MetaInfo(Box::new(target)))
}

/// メタ情報 `info` の後の値 `<|3|>`（`reflect(V<|3|>)`）。無ければそのまま。
fn parse_given_values(p: &mut Parser, info: Expr) -> Result<Expr, String> {
    if *p.current() != Token::ValueOpen {
        return Ok(info);
    }
    let span = p.current_span();
    let values = p.parse_value_args()?;
    Ok(super::dependent::given_values(info, values, span, || p.next_node_id()))
}

/// トークン列から、`reflect` という名前を利用者が束縛している範囲を集める。
///
/// 最上位の束縛（宣言・`import`・`for` など）はファイルの全部、関数の仮引数と中の束縛はその関数。クラスのメンバーは裸の名前では
/// 読めず、メタ関数の中ではいつも組み込みなので、どちらも数えない。
pub(super) fn own_ranges(tokens: &[Spanned]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if !tokens.iter().any(|t| t.token.is_name(REFLECT)) {
        return out;
    }
    // 今いるブロック（外側から）。`if` や `for` の本体は `None` で、囲むブロックの範囲に束縛する
    let mut blocks = vec![Some(Scope::Module)];
    let mut header = None;
    let mut at = 0;
    while at < tokens.len() {
        match tokens[at].token {
            Token::Indent => blocks.push(header.take()),
            Token::Dedent => {
                if let Some(Some(Scope::Fn { start, owns: true })) = blocks.pop() {
                    out.push(start..at);
                }
            }
            Token::Newline | Token::Eof => {}
            _ => {
                let ends = |t: &Spanned| matches!(t.token, Token::Newline | Token::Indent | Token::Dedent | Token::Eof);
                let end = tokens[at..].iter().position(ends).map_or(tokens.len(), |n| at + n);
                header = Scope::of_header(tokens, at);
                let bound = Bound::in_line(tokens, at..end, matches!(header, Some(Scope::Fn { .. })));
                if let (true, Some(Scope::Fn { owns, .. })) = (bound.as_param, &mut header) {
                    *owns = true;
                }
                if bound.here {
                    match blocks.iter_mut().rev().flatten().next() {
                        Some(Scope::Module) => return vec![0..usize::MAX],
                        Some(Scope::Fn { owns, .. }) => *owns = true,
                        Some(Scope::Type | Scope::MetaFn) | None => {}
                    }
                }
                at = end;
                continue;
            }
        }
        at += 1;
    }
    out
}

/// 束縛した名前の見える範囲を作るブロック。
enum Scope {
    Module,
    /// クラス・trait などの本体
    Type,
    /// 関数。`start` は定義の行の始まり、`owns` は仮引数か本体が `reflect` を束縛するか
    Fn { start: usize, owns: bool },
    MetaFn,
}

impl Scope {
    /// `tokens[at]` から始まる行が、次のブロックの範囲を作る見出しなら、その範囲。
    fn of_header(tokens: &[Spanned], at: usize) -> Option<Scope> {
        if tokens[at].token == Token::ExprConst || meta_def_at(tokens, at) {
            return Some(Scope::MetaFn);
        }
        match tokens[at..].iter().map(|t| &t.token).find(|t| !matches!(t, Token::Static | Token::ClassMethod))? {
            Token::Fn | Token::Gen => Some(Scope::Fn { start: at, owns: false }),
            Token::Class | Token::Trait | Token::Protocol | Token::Enum | Token::NewType => Some(Scope::Type),
            _ => None,
        }
    }
}

/// 1 行が `reflect` を束縛するか。
struct Bound {
    /// 行のあるブロックに
    here: bool,
    /// 行が定義する関数の仮引数に
    as_param: bool,
}

impl Bound {
    fn in_line(tokens: &[Spanned], line: Range<usize>, defines_fn: bool) -> Bound {
        let mut bound = Bound { here: false, as_param: false };
        if matches!(tokens[line.start].token, Token::Import | Token::From) {
            bound.here = import_binds(&tokens[line]);
            return bound;
        }
        let mut in_for_target = false;
        for i in line.clone() {
            match &tokens[i].token {
                Token::For => in_for_target = true,
                Token::In => in_for_target = false,
                token if token.is_name(REFLECT) => {
                    use Token::*;
                    let before = if i > line.start { &tokens[i - 1].token } else { &Newline };
                    let after = tokens.get(i + 1).map_or(&Newline, |t| &t.token);
                    let declared = matches!(before, Let | Mut | Const | Class | Trait | Protocol | Enum | NewType | Alias | As) || *after == ColonEq;
                    // `let` も `mut` も書かない仮引数
                    let bare_param = matches!(before, LParen | Comma | Star | StarStar) && matches!(after, Colon | Comma | RParen | Eq);
                    bound.as_param |= defines_fn && (declared || bare_param);
                    let names_fn = matches!(before, Fn | Gen) || i > line.start && meta_def_at(tokens, i - 1);
                    bound.here |= names_fn || in_for_target || declared && !defines_fn;
                }
                _ => {}
            }
        }
        bound
    }
}

/// `import` 文の行が `reflect` を束縛するか: `import reflect` / `import a as reflect` / `from m import reflect` / `from m import f as reflect`。
fn import_binds(line: &[Spanned]) -> bool {
    let from = line[0].token == Token::From;
    let names = line.iter().position(|t| t.token == Token::Import).map_or(&[][..], |i| &line[i + 1..]);
    // `import[py] m` の言語
    let names = match names.first().map(|t| &t.token) {
        Some(Token::LBracket) => names.iter().position(|t| t.token == Token::RBracket).map_or(names, |i| &names[i + 1..]),
        _ => names,
    };
    names.split(|t| t.token == Token::Comma).any(|item| {
        let mut words = item.iter().map(|t| &t.token).filter(|t| matches!(t, Token::Ident(_)));
        // `import a.b` が束縛するのは `a`
        let whole = from || item.iter().any(|t| t.token == Token::As);
        let name = if whole { words.next_back() } else { words.next() };
        name.is_some_and(|t| t.is_name(REFLECT))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owns(src: &str) -> bool {
        !own_ranges(&crate::lexer::Lexer::new(src, "t.ar").tokenize()).is_empty()
    }

    /// `import` が束縛する名前だけを数える（文法は読まないので、モジュールは無くてよい）。
    #[test]
    fn imports_bind_the_name_they_give() {
        for src in ["import reflect\n", "import reflect.b\n", "import a.b as reflect\n", "from m import reflect\n", "from m import f, g as reflect\n", "import[py] m as reflect\n", "from .m import[py] reflect\n"] {
            assert!(owns(src), "{src}");
        }
        for src in ["import a.reflect\n", "from reflect import f\n", "from m import reflect as r\n", "import[py] a.reflect as r\n", "import reflect_all\n"] {
            assert!(!owns(src), "{src}");
        }
    }

    /// 関数の中の束縛は、その関数の終わりまで（入れ子の関数の中を含む）。
    #[test]
    fn a_function_owns_the_name_up_to_its_end() {
        let src = "fn f(let reflect: int):\n    fn g():\n        pass\n    pass\nfn h():\n    pass\n";
        let tokens = crate::lexer::Lexer::new(src, "t.ar").tokenize();
        let ranges = own_ranges(&tokens);
        let at = |name: &str| tokens.iter().position(|t| t.token.is_name(name)).unwrap();
        assert_eq!(ranges.len(), 1);
        assert!(ranges[0].contains(&at("f")) && ranges[0].contains(&at("g")) && !ranges[0].contains(&at("h")), "{ranges:?}");
    }
}
