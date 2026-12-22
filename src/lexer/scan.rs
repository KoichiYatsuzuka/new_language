use std::sync::Arc;

use crate::token::{Span, Spanned, Token};

use super::chars::Cursor;
use super::keyword::lex_word;
use super::math::render_math_str;
use super::symbol::lex_symbol;

/// 字句解析器（Lexer）。
///
/// ソーステキストを受け取り、`tokenize()` でトークン列（`Vec<Spanned>`）に変換する。
/// Python スタイルのインデントブロック（`INDENT` / `DEDENT` トークン）と
/// 括弧内での改行無視をサポートする。
///
/// # フィールド
/// - `cur`           — ソースの文字の列と読み取り位置
/// - `filename`      — エラーメッセージ・`Span` に埋め込むファイル名
/// - `indent_stack`  — インデントレベルのスタック。先頭は常に 0
/// - `pending`       — 先読みで生成した `INDENT` / `DEDENT` トークンのバッファ
/// - `at_line_start` — 次に読み取るのが行頭かどうかを示すフラグ
/// - `bracket_depth` — `(` / `[` / `{` の入れ子深さ。0 より大きい間は改行を無視する
pub struct Lexer {
    pub(super) cur: Cursor,
    filename: Arc<str>,
    indent_stack: Vec<usize>,
    pending: Vec<Spanned>, // INDENT/DEDENT などのバッファ
    at_line_start: bool,
    bracket_depth: usize, // (), [], {} の深さ
    /// コメントの範囲（`editor` feature 専用・1 始まりの (行, 列)、`end` は終端の次）。
    ///
    /// ⚠ コメントは `skip_comment()` が読み飛ばすだけで**トークンにならない**ので、
    ///    `tokenize()` の外からは観測できない。エディタは文字列と同じくコメントを
    ///    マスクする必要があるため、ここで別枠に控える。
    ///    詳細は [`super::editor_tokens`]。
    #[cfg(feature = "editor")]
    comment_spans: Vec<((usize, usize), (usize, usize))>,
}

impl Lexer {
    /// 新しい `Lexer` を生成する。
    ///
    /// ソーステキストと対応するファイル名を受け取り、解析に必要な状態を初期化する。
    /// `tokenize()` を呼び出す前に使用する。
    ///
    /// # 引数
    /// - `source`   — 字句解析するソーステキスト
    /// - `filename` — `Span` に埋め込むファイル名（`Arc<str>` に変換可能な型）
    ///
    /// # 戻り値
    /// 初期状態の `Lexer`
    pub fn new(source: &str, filename: impl Into<Arc<str>>) -> Self {
        // 先頭の UTF-8 の BOM（U+FEFF）は読み飛ばす（ffi_value_exchange_plan.md 7-5。PowerShell 5.1 の
        // `Set-Content -Encoding UTF8` などが付ける。以前は `unexpected token` の ParseError になった）。
        // ⚠ 読み飛ばしてから位置を数えるので、1 行目の列は BOM を見せないエディタと同じになる
        let source = source.strip_prefix('\u{feff}').unwrap_or(source);
        // 改行（`\r\n` と単独の `\r`）を `\n` にそろえる（CPython がソースを読むときと同じ・open_bugs.md の #2）。
        // 以前はトークンの区切りでは 3 つとも改行として扱う一方、文字列の中には `\r` をそのまま入れ（CRLF のファイルの
        // `"""a<改行>b"""` が `'a\r\nb'`）、位置の表は `\n` だけで行を数えていた（単独の `\r` のファイルは全部が 1 行目）。
        // ⚠ `\r` は行末にあるので、そろえてもほかの文字の (行, 列) は変わらない（エディタの位置もそのまま）。
        //    これより後の字句解析は `\r` を見ない（文字列の `\r` のエスケープは値に入るだけで、ここは通らない）。
        let normalized;
        let source = if source.contains('\r') {
            normalized = source.replace("\r\n", "\n").replace('\r', "\n");
            normalized.as_str()
        } else {
            source
        };
        Self {
            cur: Cursor::new(source),
            filename: filename.into(),
            indent_stack: vec![0], // インデントスタックは常に 0 から始める
            pending: Vec::new(),
            at_line_start: true, // ファイル先頭は行頭扱い
            bracket_depth: 0,
            #[cfg(feature = "editor")]
            comment_spans: Vec::new(),
        }
    }

    /// `chars` のインデックスに対応する 1 始まりの (行, 列)。
    /// `editor` 用にトークンの**終端**を取るために公開している。
    #[cfg(feature = "editor")]
    pub(super) fn pos_of(&self, char_pos: usize) -> (usize, usize) {
        self.cur.line_col(char_pos)
    }

    /// 読み飛ばしたコメントの範囲（位置順）。
    #[cfg(feature = "editor")]
    pub(super) fn comment_spans(&self) -> &[((usize, usize), (usize, usize))] {
        &self.comment_spans
    }

    /// ソーステキスト全体をトークン列に変換して返す。
    ///
    /// `Token::Eof` が現れるまで `next_token()` を繰り返し呼び出す。
    /// 返すベクタの最後の要素は必ず `Token::Eof` になる。
    ///
    /// # 戻り値
    /// ソーステキスト全体に対応する `Vec<Spanned>`（末尾は `Token::Eof`）
    pub fn tokenize(&mut self) -> Vec<Spanned> {
        let mut tokens = Vec::new();
        loop {
            let tok = self.next_token();
            let done = tok.token == Token::Eof;
            tokens.push(tok);
            // EOF を受け取ったらループを終了する
            if done {
                break;
            }
        }
        tokens
    }

    /// 次のトークンを 1 つ読み取って返す。
    ///
    /// 処理の優先順位は以下の通り:
    /// 1. `pending` バッファに先行生成済みトークンがあればそれを返す
    /// 2. 行頭かつ括弧の外であればインデント処理を行う
    /// 3. 空白をスキップしてから現在文字の種類に応じてトークンを生成する
    ///
    /// # 戻り値
    /// 次のトークンとその位置情報を含む `Spanned`
    pub fn next_token(&mut self) -> Spanned {
        // 先行生成済みトークン（INDENT/DEDENT など）があれば先に返す
        if !self.pending.is_empty() {
            return self.pending.remove(0);
        }

        // 行頭かつ括弧の外の場合はインデント処理を優先する
        if self.at_line_start && self.bracket_depth == 0 {
            return self.handle_indent();
        }

        // 行中の空白（スペース・タブ）を読み飛ばす
        self.skip_spaces();
        // 行の継続（CPython の明示的な行の結合・open_bugs.md の #28・利用者の決定 2026-12-04）: 文字列の外の `\` の直後の改行を
        // 読み飛ばし、次の行の行頭の空白（インデント）は次の `skip_spaces` が読み飛ばす。改行のトークンもインデントの判定も
        // 起きないので、次の行は同じ論理行の続き。
        // ⚠ `\` の直後が改行でなければ（行末の空白・コメント）今までどおり `Token::Unknown('\\')`（パーサがエラーにする）。
        //   文字列の中の行末の `\` は不正なエスケープ（#26）。
        // ⚠ 以前は全部 `Token::Unknown('\\')` で、`x = 1 + \` の次の行に続けると `unexpected token` だった。
        if self.cur.ch() == Some('\\') && self.cur.ch1() == Some('\n') {
            self.cur.pos += 2;
            return self.next_token();
        }
        let start = self.cur.pos;

        match self.cur.ch() {
            // 入力終端に達したら EOF トークンを生成する
            None => self.emit_eof(),

            // 改行文字を処理する（`\r` は `new` が `\n` にそろえてある）
            Some('\n') => {
                self.consume_newline();
                if self.bracket_depth > 0 {
                    // 括弧内の改行は無視して次のトークンを読む
                    return self.next_token();
                }
                // 括弧の外の改行は論理的な行末（Newline トークン）を生成する
                self.at_line_start = true;
                self.spanned(Token::Newline, start)
            }

            // `#` で始まる行末コメントを読み飛ばして再帰する
            Some('#') => {
                self.skip_comment();
                self.next_token()
            }

            // 引用符で始まる文字列リテラルを解析する
            Some('"') | Some('\'') => {
                let tok = self.cur.lex_string(false);
                self.spanned(tok, start)
            }

            // f"" / r"" / m"" / b"" 単一プレフィックス文字列
            Some(ch)
                if (ch == 'f' || ch == 'r' || ch == 'm' || ch == 'b')
                    && matches!(self.cur.ch1(), Some('"') | Some('\'')) =>
            {
                self.cur.pos += 1;
                let tok = match ch {
                    'f' => self.cur.lex_fstring(false),
                    'r' => self.cur.lex_string(true),
                    // Math strings use raw mode so \alpha, \times etc. reach render_math_str intact
                    'm' => match self.cur.lex_string(true) {
                        Token::Str(s) => Token::Str(render_math_str(&s)),
                        invalid => invalid,
                    },
                    // ⚠ 以前は `b` を読み捨てて `str` にしていた（`type(b"ab")` が `str`・known_bugs.md の #18）
                    _ => Token::Bytes(self.cur.lex_bytes(false)),
                };
                self.spanned(tok, start)
            }

            // rb"" / br"" 生のバイト列（エスケープを読まない）
            Some(ch)
                if (ch == 'r' && self.cur.ch1() == Some('b') || ch == 'b' && self.cur.ch1() == Some('r'))
                    && matches!(self.cur.ch2(), Some('"') | Some('\'')) =>
            {
                self.cur.pos += 2;
                let tok = Token::Bytes(self.cur.lex_bytes(true));
                self.spanned(tok, start)
            }

            // fr"" / rf"" 二重プレフィックス（raw f-string）
            Some(ch)
                if (ch == 'f' || ch == 'r')
                    && (self.cur.ch1() == Some('f') || self.cur.ch1() == Some('r'))
                    && matches!(self.cur.ch2(), Some('"') | Some('\'')) =>
            {
                self.cur.pos += 2;
                let tok = self.cur.lex_fstring(true);
                self.spanned(tok, start)
            }

            // $...$ 数学文字列 (LaTeX インライン数式スタイル)
            Some('$') => {
                self.cur.pos += 1;
                let mut s = String::new();
                let tok = loop {
                    match self.cur.bump() {
                        Some('$') => break Token::Str(render_math_str(&s)),
                        Some(ch) => s.push(ch),
                        // 閉じる `$` が無い（open_bugs.md の #19・2026-12-23）
                        None => break Token::InvalidStr(Cursor::unterminated("$")),
                    }
                };
                self.spanned(tok, start)
            }

            // 数字で始まる数値リテラルを解析する
            Some(ch) if ch.is_ascii_digit() => {
                let tok = self.cur.lex_number();
                self.spanned(tok, start)
            }

            // アルファベットまたは `_` で始まる識別子・キーワードを解析する
            Some(ch) if ch.is_alphabetic() || ch == '_' => {
                let tok = lex_word(&mut self.cur);
                self.spanned(tok, start)
            }

            // その他の文字は記号トークンとして解析する。括弧なら入れ子の深さも変える（閉じ括弧が余っても 0 を下回らない）
            Some(_) => {
                let tok = lex_symbol(&mut self.cur);
                match tok {
                    Token::LParen | Token::LBracket | Token::LBrace => self.bracket_depth += 1,
                    Token::RParen | Token::RBracket | Token::RBrace => {
                        self.bracket_depth = self.bracket_depth.saturating_sub(1);
                    }
                    _ => {}
                }
                self.spanned(tok, start)
            }
        }
    }

    // --- 位置情報ヘルパー ---

    /// 指定位置 `pos` に対応する `Span` を生成する。
    ///
    /// # 引数
    /// - `char_pos` — `chars` 配列のインデックス
    ///
    /// # 戻り値
    /// `char_pos` に対応するファイル名・行番号・列番号を持つ `Span`
    fn span_at(&self, char_pos: usize) -> Span {
        let (line, col) = self.cur.line_col(char_pos);
        Span {
            file: self.filename.clone(),
            line,
            col,
        }
    }

    /// トークンと開始位置から `Spanned` を生成する。
    ///
    /// # 引数
    /// - `token`     — トークン種別と値
    /// - `start_pos` — `chars` 配列上のトークン開始インデックス
    ///
    /// # 戻り値
    /// `token` と `start_pos` の位置情報を持つ `Spanned`
    fn spanned(&self, token: Token, start_pos: usize) -> Spanned {
        Spanned {
            token,
            span: self.span_at(start_pos),
        }
    }

    // --- EOF 処理 ---

    /// EOF トークンを生成する。
    ///
    /// EOF に達した時点でインデントスタックに残っているレベルを
    /// すべて `DEDENT` トークンとして `pending` バッファに積む。
    /// これにより、ファイル末尾でのブロック閉じを確実に処理する。
    ///
    /// # 戻り値
    /// `pending` バッファが空になった後に `Token::Eof` を返す。
    /// バッファに残りがある場合は先に `DEDENT` を返す。
    fn emit_eof(&mut self) -> Spanned {
        let span = self.span_at(self.cur.pos);

        // インデントスタックが残っていれば DEDENT を生成して pending に積む
        while self.indent_stack.len() > 1 {
            self.indent_stack.pop();
            self.pending.push(Spanned {
                token: Token::Dedent,
                span: span.clone(),
            });
        }

        // pending があれば先に返す（再帰は使わず先頭を直接取り出す）
        if !self.pending.is_empty() {
            return self.pending.remove(0);
        }

        Spanned {
            token: Token::Eof,
            span,
        }
    }

    // --- インデント処理 ---

    /// 行頭のインデントを処理して `INDENT` / `DEDENT` / 通常トークンを返す。
    ///
    /// 空行・コメント行はスキップして次の実コンテンツ行まで進む。
    /// 実コンテンツ行のインデントレベルを現在のスタックトップと比較し、
    /// レベルが増えれば `INDENT`、減れば必要な数の `DEDENT`、
    /// 変化なければ次のトークンを読む。
    ///
    /// # 戻り値
    /// `INDENT` / `DEDENT` / 次の通常トークン
    fn handle_indent(&mut self) -> Spanned {
        // 行頭フラグをリセットする（この関数内で処理を完結させる）
        self.at_line_start = false;
        loop {
            let (level, char_count) = self.measure_indent();
            let after = self.cur.pos + char_count;

            match self.cur.chars.get(after).copied() {
                // 空行はスキップして次の行へ進む
                Some('\n') => {
                    self.cur.pos = after;
                    self.consume_newline();
                    continue;
                }
                // コメント行はスキップして次の行へ進む
                Some('#') => {
                    self.cur.pos = after;
                    self.skip_comment();
                    self.consume_newline();
                    continue;
                }
                // EOF に達したら EOF 処理に委譲する
                None => {
                    self.cur.pos = after;
                    return self.emit_eof();
                }
                // 実コンテンツ行：インデントレベルに応じて INDENT / DEDENT を生成する
                _ => {
                    let current = *self.indent_stack.last().unwrap();
                    self.cur.pos = after;
                    let span = self.span_at(after);
                    if level > current {
                        // インデント増加：スタックに積んで INDENT トークンを返す
                        self.indent_stack.push(level);
                        return Spanned {
                            token: Token::Indent,
                            span,
                        };
                    } else if level < current {
                        // インデント減少：スタックを巻き戻して必要な数の DEDENT を生成する
                        while *self.indent_stack.last().unwrap() > level {
                            self.indent_stack.pop();
                            self.pending.push(Spanned {
                                token: Token::Dedent,
                                span: span.clone(),
                            });
                        }
                        return self.pending.remove(0);
                    } else {
                        // インデントレベル変化なし：通常のトークン読み取りに進む
                        return self.next_token();
                    }
                }
            }
        }
    }

    /// 現在位置からスペース・タブを読み取り、インデントレベルと消費文字数を返す。
    ///
    /// タブは 8 の倍数へ切り上げて展開する（Python 互換）。
    /// `self.cur.pos` は変更しない（計測のみ）。
    ///
    /// # 戻り値
    /// `(level, count)` のタプル:
    /// - `level` — 空白文字を展開した後のインデントレベル（列数相当）
    /// - `count` — 消費したソース文字数（`self.cur.pos` へのオフセットに使う）
    fn measure_indent(&self) -> (usize, usize) {
        let mut level = 0usize;
        let mut count = 0usize;
        let mut i = self.cur.pos;

        while i < self.cur.chars.len() {
            match self.cur.chars[i] {
                // スペース 1 文字 = レベル 1 増加
                ' ' => {
                    level += 1;
                    count += 1;
                }
                // タブは 8 の倍数に切り上げて展開する
                '\t' => {
                    level = (level / 8 + 1) * 8;
                    count += 1;
                }
                // 空白以外が現れたら計測終了
                _ => break,
            }
            i += 1;
        }
        (level, count)
    }

    /// 現在位置の改行（`\n`。`\r\n` / `\r` は `new` が `\n` にそろえてある）を消費して `pos` を進める。
    fn consume_newline(&mut self) {
        if self.cur.pos < self.cur.chars.len() {
            self.cur.pos += 1;
        }
    }

    /// 現在位置のスペース・タブを読み飛ばす（行中の空白スキップ専用）。
    ///
    /// 改行文字には触れない。インデント計測とは別に、トークン間の空白を
    /// スキップする目的で `next_token()` の冒頭で呼ばれる。
    fn skip_spaces(&mut self) {
        while matches!(self.cur.ch(), Some(' ') | Some('\t')) {
            self.cur.pos += 1;
        }
    }

    /// `#` から行末までをコメントとして読み飛ばす。
    ///
    /// 改行文字自体は消費しない（`consume_newline()` に委ねる）。
    fn skip_comment(&mut self) {
        #[cfg(feature = "editor")]
        let start = self.cur.pos;
        while !matches!(self.cur.ch(), None | Some('\n')) {
            self.cur.pos += 1;
        }
        // トークンを作らずに捨てる区間なので、エディタ用にはここでしか記録できない。
        #[cfg(feature = "editor")]
        self.comment_spans.push((self.pos_of(start), self.pos_of(self.cur.pos)));
    }
}
