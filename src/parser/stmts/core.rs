// stmts/core.rs — 文パースの中核: parse_program / parse_block / parse_tuple_unpack / parse_stmt。

use {
    crate::parser::Parser,
    crate::ast::{Stmt, TupleTarget},
    crate::token::Token,
};

impl Parser {
    /// プログラム全体をパースして文のリストを返す。
    ///
    /// EOF に達するまで `parse_stmt()` を繰り返し呼び出す。
    ///
    /// # 戻り値
    /// パースに成功した場合は `Vec<Stmt>`、失敗した場合はエラー文字列
    ///
    /// # エラー
    /// いずれかの文のパースに失敗した場合にエラーを返す。
    ///
    /// ⚠ エラー時、`editor` feature では**失敗位置を索引に控える**
    /// （[`Parser::note_parse_error`]）。エラーの型は `String` のままなので
    /// 呼び出し元・66 箇所の `Err(format!(…))`・端末出力のいずれも変わらない。
    pub fn parse_program(&mut self) -> Result<Vec<Stmt>, String> {
        let result = self.parse_program_inner();
        if result.is_err() {
            self.note_parse_error();
        }
        result
    }

    /// 構文のエラーが起きた位置（` at file:line:col`）。CLI がエラーの文面に添える（フェーズ10 10-17）。
    ///
    /// ⚠ 以前は `ParseError: unexpected token: `NEWLINE`` のように**位置が無く**、どこで止まったか
    ///   分からなかった。止まったトークンの位置を返す（EOF で止まったら直前のトークン）。
    /// ⚠ 文面がすでに位置で終わっていれば（import 先のファイルのエラー・`ar_modules`）空を返す。
    /// ⚠ エディタは位置を別に持つ（`note_parse_error`）ので、文面には足さない（呼ぶのは CLI だけ）。
    pub(crate) fn error_location(&self, msg: &str) -> String {
        if Self::ends_with_location(msg) {
            return String::new();
        }
        let upto = self.pos.min(self.tokens.len());
        let tok = self
            .tokens
            .get(self.pos)
            .filter(|t| t.span.line != 0)
            .or_else(|| self.tokens[..upto].iter().rev().find(|t| t.span.line != 0));
        match tok {
            Some(t) => format!(" at {}:{}:{}", t.span.file, t.span.line, t.span.col),
            None => String::new(),
        }
    }

    /// 文面が ` at <file>:<line>:<col>` で終わっているか。
    pub(crate) fn ends_with_location(msg: &str) -> bool {
        let Some((_, tail)) = msg.rsplit_once(" at ") else {
            return false;
        };
        let mut parts = tail.rsplitn(3, ':');
        let col = parts.next().unwrap_or("");
        let line = parts.next().unwrap_or("");
        let file = parts.next().unwrap_or("");
        !file.is_empty()
            && !col.is_empty()
            && !line.is_empty()
            && col.bytes().all(|b| b.is_ascii_digit())
            && line.bytes().all(|b| b.is_ascii_digit())
    }

    fn parse_program_inner(&mut self) -> Result<Vec<Stmt>, String> {
        let mut stmts = Vec::new();
        // 先頭の空白行やインデントをスキップ
        self.skip_newlines();
        while *self.current() != Token::Eof {
            let st = self.parse_stmt()?;
            // import が足した「先に読み込む文」（パッケージの連鎖）を前に置く（`Parser::pending_stmts`）。
            stmts.append(&mut self.pending_stmts);
            stmts.push(st);
            // 文と文の間の空白行をスキップ
            self.skip_newlines();
        }
        Ok(stmts)
    }

    /// インデントブロック（`NEWLINE INDENT stmt* DEDENT`）をパースして文のリストを返す。
    ///
    /// # 戻り値
    /// ブロック内の文のリスト
    ///
    /// # エラー
    /// `NEWLINE` または `INDENT` が欠如している場合、もしくは内部の文のパースに失敗した場合
    pub(crate) fn parse_block(&mut self) -> Result<Vec<Stmt>, String> {
        self.eat(&Token::Newline)?;
        self.eat(&Token::Indent)?;
        // ブロックはエイリアスのスコープ境界。開始時にスナップショットを取り、
        // 終了時に復元することで、ブロック内で宣言した alias をブロック外に漏らさない。
        let saved_aliases = self.aliases.clone();
        // 同じ境界がエディタ索引のスコープ境界でもある（[parser::editor_index] 参照）。
        // 直前に控えた関数の仮引数はここで本体スコープへ配属される。
        let _editor_scope = self.open_editor_scope();
        let mut stmts = Vec::new();
        self.block_depth += 1;
        let parsed: Result<(), String> = loop {
            while matches!(self.current(), Token::Newline | Token::Semicolon) {
                self.advance();
            }
            if matches!(self.current(), Token::Dedent | Token::Eof) {
                break Ok(());
            }
            match self.parse_stmt() {
                Ok(st) => stmts.push(st),
                Err(e) => break Err(e),
            }
        };
        self.block_depth -= 1;
        parsed?;
        if *self.current() == Token::Dedent {
            self.advance();
        }
        self.aliases = saved_aliases;
        self.close_editor_scope();
        Ok(stmts)
    }

    /// `let x, mut y, _ = expr` 形式のタプルアンパック宣言をパースする。
    /// `first` は既にパースされた先頭ターゲット。現在位置は最初のカンマを指している。
    pub(crate) fn parse_tuple_unpack(&mut self, first: TupleTarget) -> Result<Stmt, String> {
        let span = self.current_span();
        // エディタ索引: 左辺の `let` / `mut` の名前を控える（直前のトークンが先頭の名前）。
        // 束縛の番号は右辺を読んだ後に振る（`note_bound_range`）。
        let first_decl = self.editor_decl_count();
        match &first {
            TupleTarget::Let(n) if n != "_" => {
                self.note_var(n, "let");
            }
            TupleTarget::Mut(n) if n != "_" => {
                self.note_var(n, "mut");
            }
            _ => {}
        }
        let mut targets = vec![first];
        while *self.current() == Token::Comma {
            self.advance();
            match self.current().clone() {
                Token::Let => {
                    self.advance();
                    let name = self.expect_ident()?;
                    if name != "_" {
                        self.note_var(&name, "let");
                    }
                    targets.push(TupleTarget::Let(name));
                }
                Token::Mut => {
                    self.advance();
                    let name = self.expect_ident()?;
                    if name != "_" {
                        self.note_var(&name, "mut");
                    }
                    targets.push(TupleTarget::Mut(name));
                }
                Token::Ident(n) if n == "_" => {
                    self.advance();
                    targets.push(TupleTarget::Wildcard);
                    break; // _ absorbs the rest — nothing can follow
                }
                Token::Ident(n) => {
                    let name = n.clone();
                    self.advance();
                    targets.push(TupleTarget::Bare(name));
                }
                other => {
                    return Err(format!(
                        "expected `let`, `mut`, or `_` in tuple unpack, got `{other}`"
                    ))
                }
            }
        }
        self.eat(&Token::Eq)?;
        let targets_end = self.editor_decl_count();
        let value = self.parse_expr()?;
        self.note_bound_range(first_decl, targets_end);
        Ok(Stmt::LetTuple {
            targets,
            value,
            span,
        })
    }

    /// 1文をパースして `Stmt` を返す。
    ///
    /// 先頭トークンの種別によって適切なサブパーサにディスパッチする。
    ///
    /// # 戻り値
    /// パースに成功した場合は `Stmt`、失敗した場合はエラー文字列
    ///
    /// # エラー
    /// 未対応のトークンが先頭に現れた場合、またはサブパーサがエラーを返した場合
    pub(crate) fn parse_stmt(&mut self) -> Result<Stmt, String> {
        // ⚠ 宣言には元のソースの範囲を付ける（タスク 4-7・`^x.code()` / `^x.declared_at`）。
        //   **ここ（入口）で付ける**ので、`@` 行や `static` のような前置きも範囲に入る。
        let start = self.pos;
        // エディタ索引: この文の中の束縛に「文の位置」を付けるための目印（`leave_editor_stmt`）。
        let mark = self.enter_editor_stmt(start);
        let mut stmt = match self.parse_stmt_inner() {
            Ok(stmt) => stmt,
            Err(e) => {
                self.note_failed_stmt(start);
                self.leave_editor_stmt(mark, None);
                return Err(e);
            }
        };
        self.attach_src(&mut stmt, start);
        self.attach_position(&mut stmt, start);
        self.leave_editor_stmt(mark, Some(&stmt));
        Ok(stmt)
    }

    fn parse_stmt_inner(&mut self) -> Result<Stmt, String> {
        match self.current().clone() {
            // `let 変数名 [: 型] = 式` — イミュータブル変数宣言
            // `let x, mut y, _ = expr` — タプルアンパック宣言
            // `let dbg::name = expr` — デバッガ REPL 内一時変数宣言
            Token::Let => {
                self.advance();
                let name = self.expect_ident()?;
                // `let dbg::varname = expr` — debug namespace declaration
                if name == "dbg" && *self.current() == Token::ColonColon {
                    self.advance(); // consume ::
                    let dbg_name = self.expect_ident()?;
                    self.eat(&Token::Eq)?;
                    return Ok(Stmt::DebugLet(dbg_name, self.parse_expr()?));
                }
                if *self.current() == Token::Comma {
                    return self.parse_tuple_unpack(TupleTarget::Let(name));
                }
                // エディタ索引は名前トークンの直後に控える（位置がずれるため）。
                let h = self.note_var(&name, "let");
                // 型アノテーションを保存する（Protocol 型検査で使用）
                let type_ann = if *self.current() == Token::Colon {
                    self.advance();
                    Some(self.parse_type_expr()?)
                } else {
                    None
                };
                self.note_type_ann(h, type_ann.as_deref());
                self.eat(&Token::Eq)?;
                let init = self.parse_expr()?;
                self.note_bound(h);
                Ok(Stmt::Let(name, type_ann, init, crate::token::Span::unknown()))
            }
            // `const 変数名 [: 型] = 式` — 定数宣言
            Token::Const => {
                self.advance();
                let name = self.expect_ident()?;
                let h = self.note_var(&name, "const");
                let type_ann = if *self.current() == Token::Colon {
                    self.advance();
                    Some(self.parse_type_expr()?)
                } else {
                    None
                };
                self.note_type_ann(h, type_ann.as_deref());
                self.eat(&Token::Eq)?;
                let init = self.parse_expr()?;
                self.note_bound(h);
                Ok(Stmt::Const(name, type_ann, init, crate::token::Span::unknown()))
            }
            // `mut 変数名 [: 型] = 式` — ミュータブル変数宣言
            // `mut x, let y, _ = expr` — タプルアンパック宣言
            Token::Mut => {
                self.advance();
                let name = self.expect_ident()?;
                if *self.current() == Token::Comma {
                    return self.parse_tuple_unpack(TupleTarget::Mut(name));
                }
                let h = self.note_var(&name, "mut");
                let type_ann = if *self.current() == Token::Colon {
                    self.advance();
                    Some(self.parse_type_expr()?)
                } else {
                    None
                };
                self.note_type_ann(h, type_ann.as_deref());
                self.eat(&Token::Eq)?;
                let init = self.parse_expr()?;
                self.note_bound(h);
                Ok(Stmt::Mut(name, type_ann, init, crate::token::Span::unknown()))
            }
            // `static mut 変数名 [: 型] = 式` — 静的可変変数宣言（全呼び出しでセル共有）
            Token::Static => {
                let span = self.current_span();
                self.advance();
                self.eat(&Token::Mut)?;
                let name = self.expect_ident()?;
                let h = self.note_var(&name, "static mut");
                if *self.current() == Token::Colon {
                    self.advance();
                    let t = self.parse_type_expr()?;
                    self.note_type_ann(h, Some(&t));
                }
                self.eat(&Token::Eq)?;
                let init = self.parse_expr()?;
                self.note_bound(h);
                Ok(Stmt::Static(name, init, span))
            }
            // `freeze 変数名` — 変数をイミュータブルに凍結
            Token::Freeze => {
                let span = self.current_span();
                self.advance();
                let name = self.expect_ident()?;
                self.note_var(&name, "freeze");
                Ok(Stmt::Freeze(name, span))
            }
            // ジャンプ文・単純文
            Token::Pass => {
                self.advance();
                Ok(Stmt::Pass)
            }
            Token::Break => {
                self.advance();
                Ok(Stmt::Break(crate::token::Span::unknown()))
            }
            Token::Continue => {
                self.advance();
                Ok(Stmt::Continue(crate::token::Span::unknown()))
            }
            // `return [式]` — 値なし return と値あり return を区別
            Token::Return => {
                self.advance();
                if matches!(
                    self.current(),
                    Token::Newline | Token::Eof | Token::Semicolon | Token::Dedent
                ) {
                    // 値なし return
                    Ok(Stmt::Return(None, crate::token::Span::unknown()))
                } else {
                    // 値あり return
                    Ok(Stmt::Return(Some(self.parse_expr()?), crate::token::Span::unknown()))
                }
            }
            // `block_return 式` / `loop_yield 式` — block/loop スコープからの脱出
            Token::BlockReturn => {
                let span = self.current_span();
                self.advance();
                Ok(Stmt::BlockReturn(self.parse_expr()?, span))
            }
            Token::LoopYield => {
                self.advance();
                Ok(Stmt::LoopYield(self.parse_expr()?, crate::token::Span::unknown()))
            }
            // `break_point` — デバッガ REPL を起動して実行を一時停止する
            Token::BreakPoint => {
                let span = self.current_span();
                self.advance();
                Ok(Stmt::BreakPoint { span })
            }
            // 制御構文
            Token::If => self.parse_if_stmt(),
            Token::Match => self.parse_match_stmt(),
            Token::While => {
                self.advance();
                let cond = self.parse_expr()?;
                let _ = self.parse_opt_return_type()?; // stmt level: parse and discard
                self.eat(&Token::Colon)?;
                Ok(Stmt::While {
                    cond,
                    body: self.parse_block()?,
                    span: crate::token::Span::unknown(),
                })
            }
            Token::For => {
                self.advance();
                // `for mut x in ..`（D-11・2-10）: ループ変数を可変の束縛にする（`for mut k, v` はすべて）
                let mut_targets = self.eat_mut_marker();
                let first_tok = self.pos;
                let first = self.expect_ident()?;
                let mut targets = vec![first];
                while *self.current() == Token::Comma {
                    self.advance();
                    targets.push(self.expect_ident()?);
                }
                self.eat(&Token::In)?;
                let iter = self.parse_expr()?;
                let _ = self.parse_opt_return_type()?; // stmt level: parse and discard
                self.eat(&Token::Colon)?;
                // ループ変数は本体のスコープの変数（本体を読む直前に控える・`note_loop_targets`）。
                self.note_loop_targets(first_tok, &targets);
                Ok(Stmt::For {
                    targets,
                    mut_targets,
                    iter,
                    body: self.parse_block()?,
                    span: crate::token::Span::unknown(),
                })
            }
            // `block [->Type]:` — 値を返せるスコープブロック
            Token::Block => {
                self.advance();
                let _ = self.parse_opt_return_type()?; // stmt level: parse and discard
                self.eat(&Token::Colon)?;
                Ok(Stmt::Block(self.parse_block()?))
            }
            // `yield 式` — ジェネレータ関数内で値を yield する
            Token::Yield => {
                self.advance();
                Ok(Stmt::Yield(self.parse_expr()?, crate::token::Span::unknown()))
            }
            Token::Try => self.parse_try_stmt(),
            // `raise [式]` — 例外を送出する
            Token::Raise => {
                let span = self.current_span();
                self.advance();
                // 送出する例外式がなければ None（再 raise 相当）
                let exc = if matches!(
                    self.current(),
                    Token::Newline | Token::Eof | Token::Semicolon | Token::Dedent
                ) {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                Ok(Stmt::Raise { exc, span })
            }
            Token::At => {
                let decorators = self.parse_decorators()?;
                match self.current().clone() {
                    Token::Fn => self.parse_fn_def_decorated(decorators),
                    Token::Class if self.block_depth > 0 && self.metafn_depth == 0 => Err(
                        "a `class` must be defined at the top level of a module; it cannot be defined \
                         inside a function or a block (only code translated from Python may define \
                         classes inside functions)"
                            .to_string(),
                    ),
                    Token::Class => self.parse_class_def_decorated(decorators),
                    tok => Err(format!(
                        "ParseError: '@' decorator must be followed by 'fn' or 'class', got `{tok}`"
                    )),
                }
            }
            // ── メタ関数（コンパイル時展開）─────────────────────────
            Token::ExprConst => self.parse_meta_fn_def(),
            // `!装飾子` — `@` と違い、対象はクラス・関数・フィールド・変数束縛まで広い（§1.6）。
            Token::Bang => self.parse_meta_decorated(false),
            Token::Quote => self.parse_quote(),
            // ⚠⚠ **型の定義と `import` はモジュールの最上位だけ**（フェーズ10 10-16）。関数・ブロックの中に
            //    書くと、以前は実行時に内部エラー（`VmForceError`）になっていた。関数の中でクラスを作るのは
            //    Python のコード（CPython が走らせる・このパーサを通らない）だけ。⚠ メタ関数の本体は展開時に走る
            //    コードなので対象外。`enum` は関数の中でも書ける（#68）。
            Token::Class | Token::Trait | Token::Protocol | Token::NewType | Token::Import | Token::From
                if self.block_depth > 0 && self.metafn_depth == 0 =>
            {
                let what = match self.current() {
                    Token::Import | Token::From => {
                        return Err(
                            "`import` must be at the top level of a module; it cannot be written \
                             inside a function or a block"
                                .to_string(),
                        )
                    }
                    Token::Class => "class",
                    Token::Trait => "trait",
                    Token::Protocol => "protocol",
                    _ => "new_type",
                };
                Err(format!(
                    "a `{what}` must be defined at the top level of a module; it cannot be defined \
                     inside a function or a block (only code translated from Python may define \
                     classes inside functions)"
                ))
            }
            Token::Fn => self.parse_fn_def(),
            Token::Gen => self.parse_gen_def(),
            Token::Class => self.parse_class_def(),
            Token::Enum => self.parse_enum_def(),
            Token::Trait => self.parse_trait_def(),
            Token::Protocol => self.parse_protocol_def(),
            Token::NewType => self.parse_new_type_def(),
            Token::Alias => self.parse_alias_def(),
            Token::Import => self.parse_import_stmt(),
            Token::From => self.parse_from_import_stmt(),
            Token::Ident(_) => self.parse_ident_stmt(),
            _ => {
                let span = self.current_span();
                let expr = self.parse_expr()?;
                if let Some(event_stmt) = self.try_parse_event_stmt(expr.clone(), span)? {
                    Ok(event_stmt)
                } else {
                    Ok(Stmt::Expr(expr, crate::token::Span::unknown())) // 位置は `attach_position` が埋める
                }
            }
        }
    }

}
