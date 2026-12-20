/// 文字列リテラル・数値リテラルの字句解析メソッド群。
///
/// `Lexer` の実装を機能単位に分割した補助ファイル。
/// すべてのメソッドは `scan.rs` で定義された `Lexer` に対する `impl` ブロックとして提供する。
use crate::token::{FStrPart, Token};

use super::scan::Lexer;

/// 文字列のリテラルが読むエスケープ（`docs/grammar/01_lexer.md` の表）。f-string はさらに `\{` / `\}`。
const STR_ESCAPES: &str = r#"\n \t \r \\ \' \" \0"#;

impl Lexer {
    // --- 文字列リテラル ---

    /// 不正なエスケープ `\` + `esc` のエラーの文面（open_bugs.md の #26）。`at` は `\` の位置（`chars` のインデックス）。
    /// 文字列の始まりではなくエスケープの行と列を書く（三重引用符の文字列は何行にもわたる）。
    fn bad_escape(&self, at: usize, esc: char, fstring: bool) -> String {
        let (line, col) = self.line_col(at);
        let shown = match esc {
            '\n' => "\\ at the end of a line".to_string(),
            c => format!("'\\{c}'"),
        };
        let allowed = if fstring { format!(r"{STR_ESCAPES} \{{ \}}") } else { STR_ESCAPES.to_string() };
        format!(
            "invalid escape sequence {shown} (line {line}, column {col}): a string literal reads only {allowed} \
             (write \\\\ for a backslash, or use a raw string r\"...\")"
        )
    }

    /// 生の文字列（`r"..."` / `m"..."` / バイト列の下読み）の内容。エスケープを読まないのでエラーは無い。
    pub(super) fn lex_raw_string_inner(&mut self) -> String {
        match self.lex_string_inner(true) {
            Ok(s) => s,
            Err(e) => unreachable!("a raw string reads no escapes: {e}"),
        }
    }

    /// 文字列の内容を読み取って `String` として返す共通ルーティン。
    ///
    /// `raw=true` のときはバックスラッシュエスケープを処理せずそのまま保持する。
    /// 呼び出し前に文字列プレフィックス（`r`, `f`, `m` など）は消費済みであること。
    ///
    /// # 引数
    /// - `raw` — `true` のときエスケープ処理をスキップする（raw 文字列モード）
    ///
    /// # 戻り値
    /// 解析した文字列の内容。読めないエスケープ（[`STR_ESCAPES`] の外）があれば、最初の 1 つのエラーの文面を `Err` で返す。
    /// ⚠ エラーがあっても閉じる引用符まで読み進める（後ろのトークンを壊さない・エディタの色付けも同じ範囲）。
    /// ⚠ 以前は知らないエスケープを黙って `\` と文字のまま残した（`len("\x41")` が 4・open_bugs.md の #26。利用者の決定
    ///   2026-12-04: 今の 7 つのまま、ほかはエラーにする）。
    pub(super) fn lex_string_inner(&mut self, raw: bool) -> Result<String, String> {
        let quote = self.bump().unwrap();
        let triple = self.ch() == Some(quote) && self.ch1() == Some(quote);
        if triple {
            self.pos += 2;
        }
        let mut s = String::new();
        let mut bad: Option<String> = None;
        loop {
            match self.ch() {
                None => break,
                Some('\\') if !raw => {
                    let at = self.pos;
                    self.pos += 1;
                    match self.bump() {
                        Some('n') => s.push('\n'),
                        Some('t') => s.push('\t'),
                        Some('r') => s.push('\r'),
                        Some('\\') => s.push('\\'),
                        Some('\'') => s.push('\''),
                        Some('"') => s.push('"'),
                        Some('0') => s.push('\0'),
                        Some(ch) => {
                            if bad.is_none() {
                                bad = Some(self.bad_escape(at, ch, false));
                            }
                        }
                        None => break,
                    }
                }
                Some('\\') => {
                    // raw モード: バックスラッシュをそのまま保持する
                    s.push('\\');
                    self.pos += 1;
                    if let Some(ch) = self.ch() {
                        s.push(ch);
                        self.pos += 1;
                    }
                }
                Some(ch) if ch == quote => {
                    if triple {
                        if self.ch1() == Some(quote) && self.ch2() == Some(quote) {
                            self.pos += 3;
                            break;
                        } else {
                            s.push(ch);
                            self.pos += 1;
                        }
                    } else {
                        self.pos += 1;
                        break;
                    }
                }
                Some(ch) => {
                    s.push(ch);
                    self.pos += 1;
                }
            }
        }
        match bad {
            Some(e) => Err(e),
            None => Ok(s),
        }
    }

    /// 通常の文字列リテラル（プレフィックスなし）を解析して `Token::Str` を返す。
    /// バイト列のリテラル（`b"..."`・`raw` は `rb"..."`）を読む（known_bugs.md の #18）。Python と同じく、ASCII でない字は書けず、
    /// エスケープは `\n` `\t` `\r` `\\` `\'` `\"` `\0`〜`\377`（8 進）`\xNN` `\a` `\b` `\f` `\v` と行末の `\`（行を続ける）。ほかの
    /// `\c`（`\u` も）はエラー（open_bugs.md の #26）。`raw` はエスケープを読まない。
    pub(super) fn lex_bytes(&mut self, raw: bool) -> Result<Vec<u8>, String> {
        let s = self.lex_raw_string_inner();
        let chars: Vec<char> = s.chars().collect();
        if let Some(c) = chars.iter().find(|c| !c.is_ascii()) {
            return Err(format!("bytes can only contain ASCII literal characters (found {c:?})"));
        }
        let mut out = Vec::with_capacity(chars.len());
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            i += 1;
            if c != '\\' || raw {
                out.push(c as u8);
                continue;
            }
            let Some(&e) = chars.get(i) else {
                out.push(b'\\');
                break;
            };
            i += 1;
            match e {
                'n' => out.push(b'\n'),
                't' => out.push(b'\t'),
                'r' => out.push(b'\r'),
                'a' => out.push(0x07),
                'b' => out.push(0x08),
                'f' => out.push(0x0c),
                'v' => out.push(0x0b),
                '\\' | '\'' | '"' => out.push(e as u8),
                // 行末のバックスラッシュは行を続ける（Python と同じ）
                '\n' => {}
                'x' => {
                    let hex: String = chars.get(i..i + 2).map(|h| h.iter().collect()).unwrap_or_default();
                    match u8::from_str_radix(&hex, 16) {
                        Ok(b) if hex.len() == 2 => {
                            out.push(b);
                            i += 2;
                        }
                        _ => return Err(format!("invalid \\x escape in bytes literal ('\\x{hex}')")),
                    }
                }
                '0'..='7' => {
                    let mut v = e.to_digit(8).expect("octal digit");
                    for _ in 0..2 {
                        match chars.get(i).and_then(|d| d.to_digit(8)) {
                            Some(d) => {
                                v = v * 8 + d;
                                i += 1;
                            }
                            None => break,
                        }
                    }
                    // `\777` は 0o777 = 511 で、Python も下位 8 ビットではなくエラー（3.12 は警告して 0xff で切る）
                    if v > 0xff {
                        return Err(format!("octal escape value \\{v:o} is outside the range of a byte"));
                    }
                    out.push(v as u8);
                }
                // 読めないエスケープはエラー（文字列のリテラルと同じ決まり・open_bugs.md の #26）。⚠ 以前は `\` と文字のまま残した
                //   （CPython は残して `SyntaxWarning` を出す）
                other => {
                    return Err(format!(
                        "invalid escape sequence '\\{other}' (a bytes literal reads \\n \\t \\r \\a \\b \\f \\v \\\\ \\' \\\" \
                         \\xNN and octal \\0..\\377; write \\\\ for a backslash, or use rb\"...\")"
                    ))
                }
            }
        }
        Ok(out)
    }

    /// 文字列のリテラル。不正なエスケープがあれば `Token::InvalidStr`（パーサがエラーにする・open_bugs.md の #26）。
    pub(super) fn lex_string(&mut self) -> Token {
        match self.lex_string_inner(false) {
            Ok(s) => Token::Str(s),
            Err(e) => Token::InvalidStr(e),
        }
    }

    /// f-string を解析して `Token::FStr(Vec<FStrPart>)` を返す。
    ///
    /// `{expr}` をリテラル部分と式部分に分割する。
    /// `{{` / `}}` はエスケープされた `{` / `}` として処理する。
    ///
    /// # 引数
    /// - `raw` — `true` のときエスケープ処理をスキップする（`fr""` / `rf""` 用）
    ///
    /// # 戻り値
    /// `Token::FStr(Vec<FStrPart>)`
    pub(super) fn lex_fstring(&mut self, raw: bool) -> Token {
        let quote = self.bump().unwrap();
        let triple = self.ch() == Some(quote) && self.ch1() == Some(quote);
        if triple {
            self.pos += 2;
        }
        let mut parts: Vec<FStrPart> = Vec::new();
        let mut lit = String::new();
        // 最初の不正なエスケープ（`lex_string_inner` と同じ・open_bugs.md の #26）。`{式}` の中の文字列は式を読み直すときに見る
        let mut bad: Option<String> = None;
        loop {
            match self.ch() {
                None => break,
                Some('\\') if !raw => {
                    let at = self.pos;
                    self.pos += 1;
                    match self.bump() {
                        Some('n') => lit.push('\n'),
                        Some('t') => lit.push('\t'),
                        Some('r') => lit.push('\r'),
                        Some('\\') => lit.push('\\'),
                        Some('\'') => lit.push('\''),
                        Some('"') => lit.push('"'),
                        Some('0') => lit.push('\0'),
                        Some('{') => lit.push('{'),
                        Some('}') => lit.push('}'),
                        Some(ch) => {
                            if bad.is_none() {
                                bad = Some(self.bad_escape(at, ch, true));
                            }
                        }
                        None => break,
                    }
                }
                Some('\\') => {
                    lit.push('\\');
                    self.pos += 1;
                    if let Some(ch) = self.ch() {
                        lit.push(ch);
                        self.pos += 1;
                    }
                }
                Some('{') if self.ch1() == Some('{') => {
                    lit.push('{');
                    self.pos += 2;
                }
                Some('{') => {
                    if !lit.is_empty() {
                        parts.push(FStrPart::Lit(std::mem::take(&mut lit)));
                    }
                    self.pos += 1; // consume {
                    let mut expr_src = String::new();
                    let mut depth = 1usize;
                    while let Some(ch) = self.ch() {
                        match ch {
                            '{' => {
                                depth += 1;
                                expr_src.push(ch);
                                self.pos += 1;
                            }
                            '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    self.pos += 1;
                                    break;
                                }
                                expr_src.push(ch);
                                self.pos += 1;
                            }
                            _ => {
                                expr_src.push(ch);
                                self.pos += 1;
                            }
                        }
                    }
                    parts.push(FStrPart::Expr(expr_src));
                }
                Some('}') if self.ch1() == Some('}') => {
                    lit.push('}');
                    self.pos += 2;
                }
                Some(ch) if ch == quote => {
                    if triple {
                        if self.ch1() == Some(quote) && self.ch2() == Some(quote) {
                            self.pos += 3;
                            break;
                        } else {
                            lit.push(ch);
                            self.pos += 1;
                        }
                    } else {
                        self.pos += 1;
                        break;
                    }
                }
                Some(ch) => {
                    lit.push(ch);
                    self.pos += 1;
                }
            }
        }
        if let Some(e) = bad {
            return Token::InvalidStr(e);
        }
        if !lit.is_empty() {
            parts.push(FStrPart::Lit(lit));
        }
        Token::FStr(parts)
    }

    // --- 数値リテラル ---

    /// 数値リテラルのトップレベルエントリ。
    ///
    /// 先頭が `0x` / `0o` / `0b` で始まる場合は `lex_radix_int()` に委譲し、
    /// それ以外は `lex_decimal_number()` で 10 進数・浮動小数点数として解析する。
    ///
    /// # 戻り値
    /// `Token::Int(i64)` または `Token::Float(f64)`
    pub(super) fn lex_number(&mut self) -> Token {
        let start = self.pos;

        // 先頭が `0` の場合、次の文字でプレフィックスを判定する
        if self.ch() == Some('0') {
            match self.ch1() {
                // 16 進数: `0x` / `0X`
                Some('x') | Some('X') => {
                    return self.lex_radix_int(start, 16, |ch| ch.is_ascii_hexdigit())
                }
                // 8 進数: `0o` / `0O`
                Some('o') | Some('O') => {
                    return self.lex_radix_int(start, 8, |ch| matches!(ch, '0'..='7'))
                }
                // 2 進数: `0b` / `0B`
                Some('b') | Some('B') => {
                    return self.lex_radix_int(start, 2, |ch| matches!(ch, '0' | '1'))
                }
                _ => {}
            }
        }

        // プレフィックスなしの場合は 10 進数・浮動小数点として解析する
        self.lex_decimal_number(start)
    }

    /// プレフィックス付き整数リテラル（16 進 / 8 進 / 2 進）を解析する。
    ///
    /// `self.pos` は先頭の `0` を指している前提で呼ばれる。
    /// `0x` / `0o` / `0b` の 2 文字プレフィックスを自動的にスキップする。
    /// アンダースコア区切り（例: `0xFF_FF`）をサポートする。
    ///
    /// # 引数
    /// - `token_start` — トークン開始位置（`chars` のインデックス）
    /// - `base`        — 基数（2, 8, 16 のいずれか）
    /// - `is_digit`    — 対象の基数で有効な桁文字を判定するクロージャ
    ///
    /// # 戻り値
    /// 解析した整数値を持つ `Token::Int(i64)`。`i64` に入らない・桁が無いなら `Token::InvalidInt`（綴りのまま）
    fn lex_radix_int<F>(&mut self, token_start: usize, base: u32, is_digit: F) -> Token
    where
        F: Fn(char) -> bool,
    {
        // `0x` / `0o` / `0b` の 2 文字プレフィックスを読み飛ばす
        self.pos += 2;

        // 有効な桁文字とアンダースコアを消費する
        while matches!(self.ch(), Some(ch) if is_digit(ch) || ch == '_') {
            self.pos += 1;
        }

        // 生文字列を収集し、アンダースコアを除去してからパースする
        let raw: String = self.chars[token_start..self.pos].iter().collect();
        let clean = raw.replace('_', "");
        // clean[2..] でプレフィックス部分を除いた数字列を基数でパースする
        match i64::from_str_radix(&clean[2..], base) {
            Ok(n) => Token::Int(n),
            Err(_) => Token::InvalidInt(raw),
        }
    }

    /// 10 進整数または浮動小数点リテラルを解析する。
    ///
    /// 整数部のあとに `.` + 小数部、または `e` / `E` + 指数部が続く場合は
    /// 浮動小数点として扱う。アンダースコア区切りをサポートする。
    ///
    /// # 引数
    /// - `token_start` — トークン開始位置（`chars` のインデックス）
    ///
    /// # 戻り値
    /// - 浮動小数点部が含まれる場合: `Token::Float(f64)`（パース失敗時は `0.0`）
    /// - 整数のみの場合:             `Token::Int(i64)`（`i64` に入らなければ `Token::InvalidInt`）
    fn lex_decimal_number(&mut self, token_start: usize) -> Token {
        // 整数部を消費する
        while matches!(self.ch(), Some(ch) if ch.is_ascii_digit() || ch == '_') {
            self.pos += 1;
        }

        let mut is_float = false;

        // `.` に続けて数字がある場合は小数部として消費する
        if self.ch() == Some('.') && matches!(self.ch1(), Some(ch) if ch.is_ascii_digit()) {
            is_float = true;
            self.pos += 1; // `.` を消費する
            while matches!(self.ch(), Some(ch) if ch.is_ascii_digit() || ch == '_') {
                self.pos += 1;
            }
        }

        // `e` / `E` による指数部を処理する
        if matches!(self.ch(), Some('e') | Some('E')) {
            is_float = true;
            self.pos += 1; // `e` / `E` を消費する
                           // 符号（`+` / `-`）が続く場合は消費する
            if matches!(self.ch(), Some('+') | Some('-')) {
                self.pos += 1;
            }
            // 指数部の数字を消費する
            while matches!(self.ch(), Some(ch) if ch.is_ascii_digit()) {
                self.pos += 1;
            }
        }

        // 収集した文字列からアンダースコアを除去してパースする
        let raw: String = self.chars[token_start..self.pos].iter().collect();
        let clean = raw.replace('_', "");

        // `j` サフィックスが続く場合は虚数リテラルとして返す
        if self.ch() == Some('j') {
            // 'j' の次が英数字やアンダースコアなら識別子の一部なので消費しない
            let next_is_alnum =
                matches!(self.ch1(), Some(c) if c.is_alphanumeric() || c == '_');
            if !next_is_alnum {
                self.pos += 1; // `j` を消費する
                // 虚数は float なので、桁の多い整数も float として読む（⚠ 以前は `i64` に入らないと `0` だった）
                let imag: f64 = clean.parse().unwrap_or(0.0);
                return Token::ImaginaryFloat(imag);
            }
        }

        if is_float {
            Token::Float(clean.parse().unwrap_or(0.0))
        } else {
            match clean.parse() {
                Ok(n) => Token::Int(n),
                Err(_) => Token::InvalidInt(raw),
            }
        }
    }
}
