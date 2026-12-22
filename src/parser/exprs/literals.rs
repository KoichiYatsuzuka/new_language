// parser/exprs/literals.rs — 括弧の式・list / dict / set のリテラルと内包表記。

use crate::ast::{DictEntry, Expr, SeqEntry};
use crate::parser::Parser;
use crate::token::{Span, Token};

impl Parser {
    /// `(...)` をパースし、グループ式またはタプルを返す。
    ///
    /// 判定ルール:
    /// - `()` → 空タプル（`Expr::Tuple([])`）
    /// - `(expr)` → グループ式（タプルではない。`expr` をそのまま返す）
    /// - `(expr,)` → 単要素タプル（末尾カンマ必須）
    /// - `(expr, expr, ...)` → 多要素タプル
    ///
    /// 括弧内では改行がスキップされるため、多行タプルリテラルも有効。
    ///
    /// # 戻り値
    /// グループ式の場合はその式、タプルの場合は `Expr::Tuple(items)`
    ///
    /// # エラー
    /// 内部式または `)` のパースに失敗した場合
    /// 列リテラルの 1 要素（`expr` または `*expr`）を読む。
    ///
    /// ⚠ `*other` は**展開元の全要素をその位置に**挿入する。要素型は展開元から持ち込む
    /// （`seq_entry_elem_types`）ので、型検査は要素ごとに見たときと同じ厳しさになる。
    pub(super) fn parse_seq_entry(&mut self) -> Result<SeqEntry, String> {
        if *self.current() == Token::Star {
            self.advance();
            return Ok(SeqEntry::Spread(self.parse_expr()?));
        }
        Ok(SeqEntry::Item(self.parse_expr()?))
    }

    pub(super) fn parse_paren_expr(&mut self) -> Result<Expr, String> {
        self.advance(); // `(` を消費
                        // 空タプル `()` を処理
        if *self.current() == Token::RParen {
            self.advance();
            return Ok(Expr::Tuple(vec![]));
        }
        // ★ 先頭が `*expr` なら**必ずタプル**（グループ式にはなりえない）。
        if *self.current() == Token::Star {
            let mut items = vec![self.parse_seq_entry()?];
            while *self.current() == Token::Comma {
                self.advance();
                if *self.current() == Token::RParen {
                    break;
                }
                items.push(self.parse_seq_entry()?);
            }
            self.eat(&Token::RParen)?;
            return Ok(Expr::Tuple(items));
        }
        let first = self.parse_expr()?;
        // `)` が続けばグループ式（タプルではない）
        if *self.current() == Token::RParen {
            self.advance();
            return Ok(first);
        }
        // `,` が続けば単要素タプルまたは多要素タプル
        self.eat(&Token::Comma)?;
        let mut items = vec![SeqEntry::Item(first)];
        while *self.current() != Token::RParen && *self.current() != Token::Eof {
            items.push(self.parse_seq_entry()?);
            // 末尾カンマがあればスキップ
            if *self.current() == Token::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.eat(&Token::RParen)?;
        Ok(Expr::Tuple(items))
    }

    /// `[expr, ...]` リストリテラルをパースして `Expr::List` を返す。
    ///
    /// 空リスト `[]` も有効。
    ///
    /// # エラー
    /// 内部式または `]` のパースに失敗した場合
    pub(super) fn parse_list_literal(&mut self) -> Result<Expr, String> {
        self.advance(); // consume `[`
        let mut items = Vec::new();
        while *self.current() != Token::RBracket && *self.current() != Token::Eof {
            // ★ `*other` の展開。内包表記の判定より先に見る（`[*a for ...]` は無い）。
            if *self.current() == Token::Star {
                items.push(self.parse_seq_entry()?);
                if *self.current() == Token::Comma {
                    self.advance();
                    continue;
                }
                break;
            }
            let item = self.parse_expr()?;
            // ★ 最初の要素の直後が `for` なら**リスト内包表記**。
            //   `[elt for x in xs if c]` を `for` 式 + `loop_yield` に脱糖する
            //   （脱糖器は `ast::build_list_comprehension`。Python からの変換と**同じ関数**を通す）。
            if items.is_empty() && *self.current() == Token::For {
                let comp = self.parse_comprehension_tail(item, &Token::RBracket, "list")?;
                return Ok(comp);
            }
            items.push(SeqEntry::Item(item));
            if *self.current() == Token::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.eat(&Token::RBracket)?;
        Ok(Expr::List(items, Default::default()))
    }

    /// 内包表記の `for` 以降をパースして、`for` 式 + `loop_yield` へ脱糖した式を返す。
    ///
    /// 呼び出し時点で「要素式」は読み終わっていて、現在トークンが `for` であること。
    /// `close` は閉じ括弧（`]` か `}`）。`kind` は `"list"` / `"set"` でエラー文言と
    /// 最終的な包み方を切り替える。
    ///
    /// 文法: `<elt> for <name> in <expr> [if <expr>]... [for <name> in <expr> [if <expr>]...]... <close>`
    ///
    /// ⚠ `for x in <iter>` の `<iter>` を `parse_expr` で読んでも、続く `if` / `for` は
    ///   **中置演算子ではない**ので飲み込まれない（`if` は前置位置でのみ式になる）。
    /// ⚠ タプル展開（`for k, v in ...`）は未対応。`Stmt::For` 側と同じ制限。
    fn parse_comprehension_tail(
        &mut self,
        elt: Expr,
        close: &Token,
        kind: &str,
    ) -> Result<Expr, String> {
        let mut clauses: Vec<crate::ast::ComprehensionClause> = Vec::new();
        while *self.current() == Token::For {
            self.advance(); // consume `for`
            // ★ `[k for k, v in d.items()]` — 内包表記のターゲットも多ターゲット可。
            //   ⚠ 以前は**先頭の節だけ**が単一名に縛られていた（2 つ目以降は
            //     `Stmt::For` になるので通っていた）という非対称があった。
            let mut_targets = self.eat_mut_marker();
            let mut targets = vec![self.expect_ident()?];
            while *self.current() == Token::Comma {
                self.advance();
                targets.push(self.expect_ident()?);
            }
            self.eat(&Token::In)?;
            let iter = self.parse_expr()?;
            let mut ifs = Vec::new();
            while *self.current() == Token::If {
                self.advance(); // consume `if`
                ifs.push(self.parse_expr()?);
            }
            clauses.push(crate::ast::ComprehensionClause { targets, mut_targets, iter, ifs });
        }
        self.eat(close)?;
        let list_expr = crate::ast::build_list_comprehension(elt, clauses).ok_or_else(|| {
            format!("ParseError: {kind} comprehension needs at least one `for` clause")
        })?;
        if kind == "set" {
            // セット内包は「リスト内包の結果を `set(...)` に通す」形にする
            // （Arrow の `set()` はリストを受け取れる）。
            return Ok(Expr::Call {
                func: Box::new(Expr::Ident {
                    name: "set".to_string(),
                    node_id: self.next_node_id(),
                    konst: Default::default(), res: crate::ast::Resolution::Unresolved,
                    span: Span::unknown(), // 合成した呼び出し（呼び出しの側も位置を持たない）
                }),
                args: vec![crate::ast::CallArg::Positional(list_expr)],
                span: Span::unknown(),
                cache: Default::default(),
                node_id: self.next_node_id(),
            });
        }
        Ok(list_expr)
    }

    /// `{...}` をパースして辞書またはセットリテラルを返す。
    ///
    /// - `{}` → 空辞書 `Expr::Dict([])`
    /// - `{key: val, ...}` → 辞書 `Expr::Dict([...])`
    /// - `{val, val, ...}` → セット `Expr::Set([...])`
    ///
    /// 最初の式の後に `:` が続けば辞書、`,` または `}` が続けばセットとして扱う。
    /// 括弧内では改行がスキップされるため、多行リテラルも有効。
    ///
    /// # エラー
    /// 式または `}` のパースに失敗した場合
    /// 辞書リテラルの残りの要素を読み、`}` まで進めて `Expr::Dict` を返す。
    ///
    /// `first` は「既に読んだ 1 つ目」（先頭が `**` のときは `None`）。
    /// 各要素は `key: value` か `**expr`。
    ///
    /// ⚠ **後から来たキーが勝つ**（Python と同じ）。順序はそのまま AST に残し、
    /// 合成の意味は評価側（`DictEntry::Spread`）が決める。
    fn parse_dict_entries(&mut self, first: Option<DictEntry>) -> Result<Expr, String> {
        let mut entries: Vec<DictEntry> = first.into_iter().collect();
        // 先頭が `**` のときはまだ 1 つも読んでいないので、カンマを待たずに 1 つ読む。
        if entries.is_empty() {
            entries.push(self.parse_dict_entry()?);
        }
        while *self.current() == Token::Comma {
            self.advance();
            if *self.current() == Token::RBrace {
                break;
            }
            entries.push(self.parse_dict_entry()?);
        }
        self.eat(&Token::RBrace)?;
        Ok(Expr::Dict(entries, Default::default()))
    }

    /// 辞書リテラルの 1 要素（`key: value` または `**expr`）を読む。
    fn parse_dict_entry(&mut self) -> Result<DictEntry, String> {
        if *self.current() == Token::StarStar {
            self.advance();
            return Ok(DictEntry::Spread(self.parse_expr()?));
        }
        let key = self.parse_expr()?;
        self.eat(&Token::Colon)?;
        let val = self.parse_expr()?;
        Ok(DictEntry::Pair(key, val))
    }

    pub(super) fn parse_dict_or_set_literal(&mut self) -> Result<Expr, String> {
        self.advance(); // consume `{`
                        // Empty braces → empty dict
        if *self.current() == Token::RBrace {
            self.advance();
            return Ok(Expr::Dict(vec![], Default::default()));
        }
        // ★ 先頭が `**expr` なら**辞書の合成**（`{**a, "x": 1}`）。
        //   セットには `**` が無いので、これが来た時点で辞書と確定する。
        if *self.current() == Token::StarStar {
            return self.parse_dict_entries(None);
        }
        // ★ 先頭が `*expr` なら**セットの展開**（`{*a, 1}`）。
        //   辞書には `*`（1 個）が無いので、これが来た時点でセットと確定する。
        if *self.current() == Token::Star {
            let mut items = vec![self.parse_seq_entry()?];
            while *self.current() == Token::Comma {
                self.advance();
                if *self.current() == Token::RBrace {
                    break;
                }
                items.push(self.parse_seq_entry()?);
            }
            self.eat(&Token::RBrace)?;
            return Ok(Expr::Set(items));
        }
        // Parse first expression to determine dict vs set
        let first = self.parse_expr()?;
        // ★ 最初の要素の直後が `for` なら**セット内包表記**。
        if *self.current() == Token::For {
            return self.parse_comprehension_tail(first, &Token::RBrace, "set");
        }
        if *self.current() == Token::Colon {
            // Dict path
            self.advance(); // consume `:`
            let val = self.parse_expr()?;
            // ⚠ **辞書内包は未対応**（Arrow に「ペアのリストから dict を作る」手段が無い。
            //   `dict(pairs)` は呼べない）。黙って落とさず明示エラーにする。
            //   将来の方針は implementation_logs/FUTURE_FEATURE.md を参照。
            if *self.current() == Token::For {
                return Err(
                    "ParseError: dict comprehension is not supported (list and set comprehensions are)"
                        .to_string(),
                );
            }
            self.parse_dict_entries(Some(DictEntry::Pair(first, val)))
        } else {
            // Set path
            let mut items = vec![SeqEntry::Item(first)];
            while *self.current() == Token::Comma {
                self.advance();
                if *self.current() == Token::RBrace {
                    break;
                }
                items.push(self.parse_seq_entry()?);
            }
            self.eat(&Token::RBrace)?;
            Ok(Expr::Set(items))
        }
    }
}
