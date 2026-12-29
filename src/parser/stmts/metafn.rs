// stmts/metafn.rs — メタ関数（コンパイル時展開）の構文解析。
//
// 設計は implementation_logs/comptime_metafn_design.md §1、語の選び方は implementation_plans/metafn_syntax_plan.md。
//
//   pre  名前(仮引数...) -> 型:     … 純粋メタ関数（`return` で値を返す。`Code` のほかの型でもよい）
//   meta 名前(仮引数...) -> None:   … 配置メタ関数（`quote` で配置する）
//   code:                           … `Code` 値を作るブロック
//   quote <Code 型の式>             … `Code` を AST にして呼び出し位置へ配置
//
// 旧い語の `exprconst fn` / `exprconst !fn` も、書き換えが済むまで読む（metafn_syntax_plan.md のフェーズ 4 で外す）。
//
// ⚠⚠ **`code:` の中身はパースしない。** `code: if cond:` のように**本体の無い `if`** を
// 書けることが要件（未完の断片を組み立てて最後に一度だけパースする）。
// ⇒ 字句だけして行に切り、`CodeLine { pieces, indent }` として持つ。
// パースは `quote` の 1 回だけ（Phase 2 の展開器が行う）。
//
// ⚠ **例外が `<! ... !>`**（タスク 1-2 / 設計書 §1.4）。中身は地の文ではなく
// **展開時に評価される普通の式**なので、ここだけはその場でパースする。
// 素通しにすると展開器が組み立て後に `<!` を探すことになるが、`!>` は文字列
// リテラルの中にも書けるので、**境界を正しく決められるのはパーサだけ**。

use {
    crate::ast::{CodeLine, CodePiece, Expr, SeqEntry, Stmt},
    crate::parser::Parser,
    crate::token::{Spanned, Token},
};

/// `tokens[at]` から、メタ関数の定義（`meta f(` / `pre f(`）が始まるか。
///
/// `meta` も `pre` も予約語ではなく、文の先頭で名前と `(` が続くときだけ定義の語になる（`tag` と同じ・metafn_syntax_plan.md D-7）。
/// `[` と `<|` は、テンプレート引数を取れないことを知らせるために読む。どれも、以前は構文エラーだった並び。
pub(crate) fn meta_def_at(tokens: &[Spanned], at: usize) -> bool {
    let token = |i: usize| tokens.get(i).map(|t| &t.token);
    let starts = at == 0 || matches!(token(at - 1), Some(Token::Newline | Token::Indent | Token::Dedent));
    starts
        && matches!(token(at), Some(Token::Ident(word)) if word == "meta" || word == "pre")
        && matches!(token(at + 1), Some(Token::Ident(_)))
        && matches!(token(at + 2), Some(Token::LParen | Token::LBracket | Token::ValueOpen))
}

/// `exprconst` の後の `fn` / `!fn` を読み、配置メタ関数（`!fn`）かを返す。
///
/// ⚠ `!fn` の `!` は [`Token::Bang`]。字句側で `!=` / `!>` を先に判定しているので、
/// ここへ来る `Bang` は単独の `!` だけ（設計書 §1.9）。
fn parse_exprconst_head(p: &mut Parser) -> Result<bool, String> {
    let is_placing = *p.current() == Token::Bang;
    if is_placing {
        p.advance(); // `!` を消費
    }
    if *p.current() != Token::Fn {
        return Err(format!("`exprconst` must be followed by `fn` or `!fn`, got `{}`", p.current()));
    }
    p.advance(); // `fn` を消費
    Ok(is_placing)
}

/// 今の文が、メタ関数の中に書いた関数の定義ならエラーにする（metafn_syntax_plan.md D-2）。
///
/// `code:` の中の `fn` は置くコードで、文としては読まないのでここへ来ない。旧い語のメタ関数では今までどおり書ける。
pub(super) fn reject_nested_fn(p: &Parser) -> Result<(), String> {
    let defines = matches!(p.current(), Token::Fn | Token::Gen | Token::ExprConst) || meta_def_at(&p.tokens, p.pos);
    if p.metafn_placing.is_none() || !defines {
        return Ok(());
    }
    Err("a function cannot be defined inside a metafunction; define it at the top level of the module (with `pre` if \
         metafunctions call it)"
        .to_string())
}

impl Parser {
    /// メタ関数の定義（`meta f(..):` / `pre f(..):`・旧い `exprconst fn` / `exprconst !fn`）を [`Stmt::MetaFnDef`] に読む。
    pub(crate) fn parse_meta_fn_def(&mut self) -> Result<Stmt, String> {
        let word = match self.current() {
            Token::Ident(word) => Some(word.clone()),
            _ => None,
        };
        self.advance(); // `meta` / `pre` / `exprconst` を消費
        let is_placing = match &word {
            Some(word) => word == "meta",
            None => parse_exprconst_head(self)?,
        };

        let name = self.expect_ident()?;
        // ⚠ `note_def` は `expect_ident` の直後に呼ぶ（位置は `prev_pos()` 由来なので、
        //   型注釈を先に読むとシンボルが別のトークンを指す）。
        let decl_h = self.note_def(&name, crate::parser::editor_hooks::EditorKind::Function);

        // ⚠ メタ関数にテンプレート型パラメータは持たせない。展開はテンプレート実体化より
        //   前に走る（設計書 §1.7）ので、型変数を置く意味が無い。
        if *self.current() == Token::LBracket {
            return Err(format!(
                "metafunction `{name}` cannot have template parameters \
                 (expansion runs before template instantiation)"
            ));
        }

        // 値テンプレートと前提条件も持たせない（展開のときに動くだけで、照らす呼び出しが無い。値は普通の引数で渡す）
        let what = format!("metafunction `{name}`");
        self.reject_dep_sig(&what)?;
        let params = self.parse_param_list()?;
        self.reject_dep_sig(&what)?;
        let return_type = if *self.current() == Token::Arrow {
            self.advance();
            Some(self.parse_type_expr()?)
        } else {
            None
        };
        self.note_type_ann(decl_h, return_type.as_deref());
        #[cfg(feature = "editor")]
        {
            let keyword = word.as_deref().unwrap_or(if is_placing { "exprconst !fn" } else { "exprconst fn" });
            let rendered = crate::parser::editor_hooks::render_fn_signature(keyword, &name, &params, None, return_type.as_deref());
            self.note_signature(decl_h, &rendered);
            // 仮引数の名前（引数の表示が、今の引数を強調するのに使う）
            let names: Vec<String> = params.iter().map(|p| p.name.clone()).collect();
            self.note_bases(decl_h, &names);
        }

        self.eat(&Token::Colon)?;
        // ⚠ 本体の中では `^`（メタ情報演算子）を書ける（設計書 §1.5）。
        self.metafn_depth += 1;
        let outer = std::mem::replace(&mut self.metafn_placing, word.map(|_| is_placing));
        let body = self.parse_block();
        self.metafn_placing = outer;
        self.metafn_depth -= 1;
        let body = body?;
        reject_unreachable_after_quote(&name, &body)?;

        Ok(Stmt::MetaFnDef { name, params, return_type, body, is_placing, src: None })
    }

    /// `quote <Code 型の式>` をパースして [`Stmt::Quote`] を返す。
    ///
    /// ⚠ メタ関数の外では書けない。`quote` は `Op::Return` に落ちるので、素通しすると**囲む関数を黙って抜ける**（最上位なら
    /// プログラムがその場で exit 0 で終わる）。
    pub(crate) fn parse_quote(&mut self) -> Result<Stmt, String> {
        if self.metafn_depth == 0 {
            return Err(
                "`quote` can only be written inside a metafunction (`exprconst fn` / \
                 `exprconst !fn`); outside one there is nowhere to place the code"
                    .to_string(),
            );
        }
        if self.metafn_placing == Some(false) {
            return Err("`quote` can only be written in `meta`; a `pre` metafunction gives its value with `return`".to_string());
        }
        self.advance(); // `quote` を消費
        if matches!(
            self.current(),
            Token::Newline | Token::Eof | Token::Semicolon | Token::Dedent
        ) {
            return Err("`quote` requires a `Code` value to place".to_string());
        }
        Ok(Stmt::Quote(self.parse_expr()?, crate::token::Span::unknown()))
    }

    /// `code:` ブロックをパースして行のリストを返す。
    ///
    /// ⚠⚠ **中身をパースしない**のがこの関数の要点。`Indent` / `Dedent` / `Newline` で
    /// 行とインデント段数だけを取り出し、それ以外のトークンはそのまま行に積む。
    ///
    /// ⚠ **空ブロックを許す**（設計書 §1.2）。`code:` の直後にインデントが来なければ
    /// 「空の `Code`」になる。`parse_block` は `Indent` を必須にしているので流用できない。
    ///
    /// ⚠ **入れ子は禁止**（設計書 §1.2）。中に `code` が現れたらエラーにする。
    /// 素通しすると「中身は評価されない」規則と相まって、書いた人の意図と無関係に
    /// ただのテキストとして埋まる。
    ///
    /// ⚠⚠ **メタ関数の外では書けない**（設計書 §1.2・タスク 1-6）。`Code` は展開時にしか
    /// 存在しない値。1-5 の型検査は**束縛点**で弾くが、式文として書いた `code:` は
    /// 束縛点を通らないので、**中身が一度も走らずに黙って完走した**（実測）。
    pub(crate) fn parse_code_block(&mut self) -> Result<Vec<CodeLine>, String> {
        if self.metafn_depth == 0 {
            return Err(
                "`code:` blocks can only be written inside a metafunction \
                 (a `Code` value exists only while the compile-time expander runs)"
                    .to_string(),
            );
        }
        self.advance(); // `code` を消費
        self.eat(&Token::Colon)?;

        // 改行が無い（`code:` の後に同じ行で何か書いてある）のは受け付けない。
        if *self.current() != Token::Newline {
            return Err(format!(
                "`code:` must be followed by a newline, got `{}`",
                self.current()
            ));
        }
        self.advance(); // `Newline` を消費
        // 空行は読み飛ばす。ここで `Indent` が来なければ**空の Code**。
        while *self.current() == Token::Newline {
            self.advance();
        }
        if *self.current() != Token::Indent {
            return Ok(Vec::new());
        }
        self.advance(); // 最初の `Indent` を消費

        let mut lines: Vec<CodeLine> = Vec::new();
        let mut indent: i32 = 0;
        let mut current: Vec<CodePiece> = Vec::new();
        // 行の先頭要素を読んだ位置。⚠ 展開後の診断がここを指す（タスク 2-3）。
        let mut line_span: Option<crate::token::Span> = None;
        // ここより前のトークンは、括弧の対応を確かめてある。
        let mut brackets_ok_until = self.pos;

        loop {
            if self.pos >= brackets_ok_until {
                // エラーの位置は今のトークンなので、誤っている括弧まで動かす。
                brackets_ok_until = brackets_end(&self.tokens, self.pos).map_err(|(at, message)| {
                    self.pos = at;
                    message
                })?;
            }
            match self.current() {
                Token::Eof => return Err("unterminated `code:` block".to_string()),
                Token::Code => {
                    return Err(
                        "`code:` blocks cannot be nested (the inner block would \
                         be emitted as plain text, not evaluated)"
                            .to_string(),
                    );
                }
                // `<! 式 !>` — `code:` の中で唯一「中身をパースする」場所（設計書 §1.4）。
                Token::SpliceOpen => {
                    line_span.get_or_insert_with(|| self.current_span());
                    current.push(CodePiece::Splice(self.parse_splice()?));
                }
                Token::Indent => {
                    indent += 1;
                    self.advance();
                }
                Token::Dedent => {
                    // 末尾に改行の無いファイル（と対話 REPL のブロック）では、最後の行の後に `NEWLINE` が来ずに `Dedent` が来る。段を減らす前に
                    // 積む（以前は減らした後の段で積み、`if` の中の最後の行がその外へ出ていた・open_bugs.md #34）
                    if !current.is_empty() {
                        lines.push(CodeLine {
                            pieces: std::mem::take(&mut current),
                            indent,
                            span: line_span.take().unwrap_or_else(crate::token::Span::unknown),
                        });
                    }
                    if indent == 0 {
                        // 最初の `Indent` に対応する `Dedent` ＝ ブロックの終わり。
                        self.advance();
                        break;
                    }
                    indent -= 1;
                    self.advance();
                }
                // 展開したコードでも `;` は区切りにならない（[`Parser::expect_stmt_end`]・open_bugs.md の #20）
                Token::Semicolon => return Err("`;` does not separate statements; write each statement on its own line".to_string()),
                Token::Newline => {
                    if !current.is_empty() {
                        lines.push(CodeLine {
                            pieces: std::mem::take(&mut current),
                            indent,
                            span: line_span.take().unwrap_or_else(crate::token::Span::unknown),
                        });
                    }
                    line_span = None;
                    self.advance();
                }
                _ => {
                    let t = self.spanned_at_pos();
                    line_span.get_or_insert_with(|| t.span.clone());
                    current.push(CodePiece::Token(t));
                    self.advance();
                }
            }
        }
        Ok(lines)
    }

    /// `<! 式 !>` の中身をパースする（設計書 §1.4）。`<!` の位置で呼ぶ。
    ///
    /// ⚠ **空のスプライス `<!!>` は弾く。** 「何も差し込まない」を書きたいなら空文字列を
    /// 渡せばよく、空の `<! !>` は書き損じである方が圧倒的に多い。
    ///
    /// ⚠ 中身は**1 行に収まる値だけ**（`Code` は入れられない・§1.4）。
    /// その検査は型検査（1-5）の仕事で、ここでは構文だけを見る。
    fn parse_splice(&mut self) -> Result<crate::ast::Expr, String> {
        self.advance(); // `<!` を消費
        if *self.current() == Token::SpliceClose {
            return Err(
                "`<! !>` must contain an expression \
                 (it is spliced into the surrounding `code:` line)"
                    .to_string(),
            );
        }
        let expr = self.parse_expr()?;
        if *self.current() != Token::SpliceClose {
            return Err(format!(
                "expected `!>` to close the splice, got `{}`",
                self.current()
            ));
        }
        self.advance(); // `!>` を消費
        Ok(expr)
    }
}

impl Parser {
    /// `!装飾子名` の列 + 装飾される宣言をパースして [`Stmt::MetaDecorated`] を返す。
    /// `!` の位置で呼ぶ（設計書 §1.6 / タスク 1-4）。
    ///
    /// `in_class` が真ならクラス本体の中（対象はフィールド・メソッド）。
    ///
    /// ⚠ `@` の [`Parser::parse_decorators`] と**別実装にしてある**。`@` は実行時クロージャ
    /// 装飾子として据え置きと決まっており（§1.6）、受け付ける対象も `fn` / `class` だけで違う。
    ///
    /// ⚠ **対象の種類をここで検査する。** 通さないと `!deco import x` のような書き方が
    /// 黙って `MetaDecorated(Import)` になり、展開器が扱えない形が AST に入る。
    pub(crate) fn parse_meta_decorated(&mut self, in_class: bool) -> Result<Stmt, String> {
        let mut decorators = Vec::new();
        let mut spans = Vec::new();
        while *self.current() == Token::Bang {
            spans.push(self.current_span());
            self.advance(); // `!` を消費
            let together = *self.current() == Token::LBracket;
            decorators.push(check_together(self.parse_expr()?, together)?);
            while *self.current() == Token::Newline {
                self.advance();
            }
        }

        let target = if in_class { self.parse_class_stmt()? } else { self.parse_stmt()? };
        if !is_decoratable(&target) {
            return Err(format!(
                "`!` decorators can only be applied to a class, enum, new_type, function, field or \
                 variable binding, got `{}`",
                crate::stmt_walk::stmt_kind_of(&target)
            ));
        }
        Ok(Stmt::MetaDecorated { decorators, spans, target: Box::new(target), section: None })
    }
}

/// `[` で始まる装飾子（`together`）なら、同時適用 `![a, b]` の並びの形を確かめる。
fn check_together(deco: Expr, together: bool) -> Result<Expr, String> {
    let plain = |e: &SeqEntry| matches!(e, SeqEntry::Item(e) if !matches!(e, Expr::List(..)));
    match &deco {
        _ if !together => Ok(deco),
        Expr::List(items, _) if items.is_empty() => Err("`![]` applies no decorator; write at least one, as in `![a, b]`".to_string()),
        Expr::List(items, _) if items.iter().all(plain) => Ok(deco),
        _ => Err("`![..]` takes the decorators to apply together, one by one, as in `![a, b(1)]`".to_string()),
    }
}

/// `code:` の中の位置 `start` が開き括弧（`<!` を含む）なら、対応する閉じ括弧の次の位置を返す（括弧でなければ次の位置）。
/// 閉じていない・種類が違う・開き括弧の無い閉じ括弧は、その括弧の位置と文面のエラーにする。
///
/// ⚠ 中身はパースしないので、ここで見ないと誤りが消える。字句解析は括弧の中で改行も字下げも出さないため、閉じ忘れると
/// ファイルの残りが全部この行に入り、後ろのプログラムが走らずに exit 0 で終わった（open_bugs.md #5・2026-12-28）。
/// 同じ理由で、括弧は 1 つの `code:` の中で閉じるしかない（続きをほかの断片に書いてもつながらない）。
///
/// ⚠ 括弧を見つけたときに先まで調べる。1 つずつ進めると、飲み込んだ残りにある別の `code:` や `;` のエラーが先に出る。
fn brackets_end(tokens: &[crate::token::Spanned], start: usize) -> Result<usize, (usize, String)> {
    let mut open: Vec<(usize, &Token)> = Vec::new();
    for (at, spanned) in tokens.iter().enumerate().skip(start) {
        let token = &spanned.token;
        let opener = match token {
            Token::LParen | Token::LBracket | Token::LBrace | Token::SpliceOpen => {
                open.push((at, token));
                continue;
            }
            Token::RParen => Token::LParen,
            Token::RBracket => Token::LBracket,
            Token::RBrace => Token::LBrace,
            Token::SpliceClose => Token::SpliceOpen,
            _ if open.is_empty() => return Ok(at + 1),
            _ => continue,
        };
        match open.pop() {
            Some((_, o)) if *o == opener => {
                if open.is_empty() {
                    return Ok(at + 1);
                }
            }
            Some((open_at, o)) => {
                return Err((open_at, format!("`{o}` in this `code:` block is not closed (found `{token}` instead)")));
            }
            None => return Err((at, format!("`{token}` has no matching `{opener}` in this `code:` block"))),
        }
    }
    match open.pop() {
        Some((open_at, o)) => Err((open_at, format!("`{o}` in this `code:` block is never closed"))),
        None => Ok(tokens.len()),
    }
}

/// `quote` の後ろに書かれた**到達不能な文**を弾く（設計書 §1.3 / タスク 3-5）。
///
/// `quote` は関数を抜けるので、**同じブロックのそれ以降は決して走らない**。
/// 黙って捨てると「書いたのに動かない」——メタ関数で一番避けたい失敗形になる。
///
/// ⚠ **見るのは「同じブロックの後ろ」だけ。** `if` の枝の中の `quote` の後に、
/// その `if` より後ろの文が続くのは**正常**（枝を通らなければ走る）。
/// ⇒ ブロック単位で見て、入れ子のブロックへは別途降りる。
fn reject_unreachable_after_quote(fn_name: &str, body: &[Stmt]) -> Result<(), String> {
    for (i, st) in body.iter().enumerate() {
        if matches!(st, Stmt::Quote(..)) && i + 1 < body.len() {
            return Err(format!(
                "`quote` exits metafunction `{fn_name}`, so the statement after it never runs \
                 (move it before the `quote`, or put the `quote` inside an `if`)"
            ));
        }
        // 入れ子のブロックにも同じ規則が要る。
        let mut err: Option<String> = None;
        crate::stmt_walk::each_subpart(st, &mut |part| {
            use crate::stmt_walk::StmtPart as P;
            let nested: &[Stmt] = match part {
                P::Control(b) | P::GenBody(b) | P::TypeBody(b) | P::ProtocolBody(b)
                | P::ModuleBody(b) | P::AsyncBody(b) => b,
                P::FnBody { body: b, .. } => b,
                P::Expr(_) | P::MatchPattern(_) | P::ForTarget(_) | P::ExceptAlias(_)
                | P::TargetName(_) => return,
            };
            if err.is_none() {
                if let Err(e) = reject_unreachable_after_quote(fn_name, nested) {
                    err = Some(e);
                }
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
    }
    Ok(())
}

/// 装飾子を付けられる宣言かどうか（設計書 §1.6）。
///
/// ⚠ **網羅 match にしない**（`Stmt` は 40 種類以上あり、ほとんどが対象外）。
/// 代わりに**受け付けるものを列挙**する。増やすときはここ 1 箇所。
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
            // 入れ子の装飾子（`!a` の対象がさらに装飾された宣言）も通す。
            | Stmt::MetaDecorated { .. }
    )
}
