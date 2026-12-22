// frontend_tests/lexer_tests.rs — 字句解析器(Lexer)の単体テスト。

    use crate::lexer::Lexer;
    use crate::token::Token;

    /// テスト用ヘルパー: ソース文字列を字句解析してトークン種別のみを返す。
    fn lex(source: &str) -> Vec<Token> {
        Lexer::new(source, "")
            .tokenize()
            .into_iter()
            .map(|spanned| spanned.token)
            .collect()
    }

    /// variable_keywords のテスト。
    #[test]
    fn test_variable_keywords() {
        assert_eq!(
            lex("let const mut freeze"),
            vec![
                Token::Let,
                Token::Const,
                Token::Mut,
                Token::Freeze,
                Token::Eof,
            ]
        );
    }

    /// value_literals のテスト。
    #[test]
    fn test_value_literals() {
        assert_eq!(
            lex("True False None"),
            vec![Token::True, Token::False, Token::None, Token::Eof,]
        );
    }

    /// two_word_keywords のテスト。
    #[test]
    fn test_two_word_keywords() {
        assert_eq!(lex("not in"), vec![Token::NotIn, Token::Eof]);
        assert_eq!(lex("is not"), vec![Token::IsNot, Token::Eof]);
        assert_eq!(lex("yield from"), vec![Token::YieldFrom, Token::Eof]);
        assert_eq!(lex("mustbe"), vec![Token::MustBe, Token::Eof]);
    }

    /// not_followed_by_other_word のテスト。
    #[test]
    fn test_not_followed_by_other_word() {
        let tokens = lex("not insert");
        assert_eq!(tokens[0], Token::Not);
        assert_eq!(tokens[1], Token::Ident("insert".to_string()));
    }

    /// arithmetic_operators のテスト。
    #[test]
    fn test_arithmetic_operators() {
        assert_eq!(
            lex("+ - * / // % ** @"),
            vec![
                Token::Plus,
                Token::Minus,
                Token::Star,
                Token::Slash,
                Token::SlashSlash,
                Token::Percent,
                Token::StarStar,
                Token::At,
                Token::Eof,
            ]
        );
    }

    /// compound_assignment のテスト。
    #[test]
    fn test_compound_assignment() {
        assert_eq!(
            lex("+= -= *= /= //= %= **= @="),
            vec![
                Token::PlusEq,
                Token::MinusEq,
                Token::StarEq,
                Token::SlashEq,
                Token::SlashSlashEq,
                Token::PercentEq,
                Token::StarStarEq,
                Token::AtEq,
                Token::Eof,
            ]
        );
    }

    /// comparison_operators のテスト。
    #[test]
    fn test_comparison_operators() {
        assert_eq!(
            lex("== != < > <= >="),
            vec![
                Token::EqEq,
                Token::NotEq,
                Token::Lt,
                Token::Gt,
                Token::LtEq,
                Token::GtEq,
                Token::Eof,
            ]
        );
    }

    /// bitwise_operators のテスト。
    #[test]
    fn test_bitwise_operators() {
        assert_eq!(
            lex("& | ^ ~ << >>"),
            vec![
                Token::Amp,
                Token::Pipe,
                Token::Caret,
                Token::Tilde,
                Token::LtLt,
                Token::GtGt,
                Token::Eof,
            ]
        );
    }

    /// shift_assign のテスト。
    #[test]
    fn test_shift_assign() {
        assert_eq!(
            lex("<<= >>="),
            vec![Token::LtLtEq, Token::GtGtEq, Token::Eof]
        );
    }

    /// integer_literals のテスト。
    #[test]
    fn test_integer_literals() {
        let tokens = lex("42 0 1_000_000 0xFF 0o17 0b1010");
        assert_eq!(tokens[0], Token::Int(42));
        assert_eq!(tokens[1], Token::Int(0));
        assert_eq!(tokens[2], Token::Int(1_000_000));
        assert_eq!(tokens[3], Token::Int(255));
        assert_eq!(tokens[4], Token::Int(15));
        assert_eq!(tokens[5], Token::Int(10));
    }

    /// `int`（i64）に入らない整数リテラルと桁の無い `0x` は `InvalidInt`（綴りのまま・known_bugs.md の #16）。以前は黙って `0`。
    /// `b"..."` はバイト列のリテラル（Python と同じエスケープ・`rb"..."` は生）。ASCII でない字と壊れた `\x` はエラーの文
    /// （known_bugs.md の #18。以前は `b` を読み捨てて `str` だった）。
    #[test]
    fn test_bytes_literals() {
        let tokens = lex(r#"b"a\x89\n" rb"\x41" br'q' b"\101\0" b"caf" b"\xZZ""#);
        assert_eq!(tokens[0], Token::Bytes(Ok(vec![b'a', 0x89, b'\n'])));
        assert_eq!(tokens[1], Token::Bytes(Ok(br"\x41".to_vec())));
        assert_eq!(tokens[2], Token::Bytes(Ok(b"q".to_vec())));
        assert_eq!(tokens[3], Token::Bytes(Ok(vec![b'A', 0])));
        assert_eq!(tokens[4], Token::Bytes(Ok(b"caf".to_vec())));
        assert!(matches!(&tokens[5], Token::Bytes(Err(e)) if e.contains("invalid \\x escape")));
        let tokens = lex("b\"caf\u{e9}\"");
        assert!(matches!(&tokens[0], Token::Bytes(Err(e)) if e.contains("ASCII")));
    }

    #[test]
    fn test_integer_literals_out_of_range() {
        let tokens = lex("9223372036854775807 9223372036854775808 0xFFFF_FFFF_FFFF_FFFF 0x 99999999999999999999j");
        assert_eq!(tokens[0], Token::Int(i64::MAX));
        assert_eq!(tokens[1], Token::InvalidInt("9223372036854775808".to_string()));
        assert_eq!(tokens[2], Token::InvalidInt("0xFFFF_FFFF_FFFF_FFFF".to_string()));
        assert_eq!(tokens[3], Token::InvalidInt("0x".to_string()));
        assert_eq!(tokens[4], Token::ImaginaryFloat(1e20));
    }

    /// float_literals のテスト。
    #[test]
    #[allow(clippy::approx_constant)] // 3.14 は円周率ではなく float リテラル字句解析の検証値
    fn test_float_literals() {
        let tokens = lex("3.14 1.0e10 2.5E-3");
        assert_eq!(tokens[0], Token::Float(3.14));
        assert_eq!(tokens[1], Token::Float(1.0e10));
        assert_eq!(tokens[2], Token::Float(2.5e-3));
    }

    /// string_literals のテスト。
    #[test]
    fn test_string_literals() {
        let tokens = lex(r#""hello" 'world'"#);
        assert_eq!(tokens[0], Token::Str("hello".to_string()));
        assert_eq!(tokens[1], Token::Str("world".to_string()));
    }

    /// string_escape のテスト。
    #[test]
    fn test_string_escape() {
        let tokens = lex(r#""\n\t\\""#);
        assert_eq!(tokens[0], Token::Str("\n\t\\".to_string()));
    }

    /// triple_quoted_string のテスト。
    #[test]
    fn test_triple_quoted_string() {
        let tokens = lex(r#""""hello world""""#);
        assert_eq!(tokens[0], Token::Str("hello world".to_string()));
    }

    /// indentation のテスト。
    #[test]
    fn test_indentation() {
        let src = "if True:\n    pass\n";
        let tokens = lex(src);
        assert!(tokens.contains(&Token::If));
        assert!(tokens.contains(&Token::Indent));
        assert!(tokens.contains(&Token::Pass));
        assert!(tokens.contains(&Token::Dedent));
    }

    /// nested_indentation のテスト。
    #[test]
    fn test_nested_indentation() {
        let src = "if True:\n    if False:\n        pass\nx\n";
        let tokens = lex(src);
        let dedent_count = tokens.iter().filter(|tok| **tok == Token::Dedent).count();
        assert_eq!(dedent_count, 2);
    }

    /// blank_lines_skipped のテスト。
    #[test]
    fn test_blank_lines_skipped() {
        let src = "x\n\ny\n";
        let tokens = lex(src);
        assert_eq!(tokens[0], Token::Ident("x".to_string()));
        assert_eq!(tokens[1], Token::Newline);
        assert_eq!(tokens[2], Token::Ident("y".to_string()));
    }

    /// comment_skipped のテスト。
    #[test]
    fn test_comment_skipped() {
        let src = "x # comment\ny\n";
        let tokens = lex(src);
        assert_eq!(tokens[0], Token::Ident("x".to_string()));
        assert_eq!(tokens[1], Token::Newline);
        assert_eq!(tokens[2], Token::Ident("y".to_string()));
    }

    /// newline_inside_brackets_ignored のテスト。
    #[test]
    fn test_newline_inside_brackets_ignored() {
        let src = "(\n    1,\n    2\n)\n";
        let tokens = lex(src);
        assert!(!tokens.contains(&Token::Indent));
        assert!(!tokens.contains(&Token::Dedent));
        let newline_count = tokens.iter().filter(|tok| **tok == Token::Newline).count();
        assert_eq!(newline_count, 1);
    }

    /// arrow_ellipsis_walrus のテスト。
    #[test]
    fn test_arrow_ellipsis_walrus() {
        assert_eq!(
            lex("-> ... :="),
            vec![Token::Arrow, Token::Ellipsis, Token::ColonEq, Token::Eof,]
        );
    }

    /// delimiters のテスト。
    #[test]
    fn test_delimiters() {
        assert_eq!(
            lex("()[]{}"),
            vec![
                Token::LParen,
                Token::RParen,
                Token::LBracket,
                Token::RBracket,
                Token::LBrace,
                Token::RBrace,
                Token::Eof,
            ]
        );
    }

    /// span_line_col のテスト。
    #[test]
    fn test_span_line_col() {
        let src = "let x = 1\nmut y = 2\n";
        let spanned = Lexer::new(src, "test.ar").tokenize();
        // `let` は行1・列1
        assert_eq!(spanned[0].span.line, 1);
        assert_eq!(spanned[0].span.col, 1);
        // `mut` は行2・列1
        let mut_tok = spanned
            .iter()
            .find(|spanned_tok| spanned_tok.token == Token::Mut)
            .unwrap();
        assert_eq!(mut_tok.span.line, 2);
        assert_eq!(mut_tok.span.col, 1);
    }

    /// span_filename のテスト。
    #[test]
    fn test_span_filename() {
        let spanned = Lexer::new("x\n", "foo.ar").tokenize();
        assert_eq!(&*spanned[0].span.file, "foo.ar");
    }

    // --- trait / :: ---

    /// trait_keyword のテスト。
    #[test]
    fn test_trait_keyword() {
        assert_eq!(lex("trait"), vec![Token::Trait, Token::Eof]);
    }

    /// colon_colon_token のテスト。
    #[test]
    fn test_colon_colon_token() {
        assert_eq!(lex("::"), vec![Token::ColonColon, Token::Eof]);
    }

    /// colon_vs_colon_colon_vs_colon_eq のテスト。
    #[test]
    fn test_colon_vs_colon_colon_vs_colon_eq() {
        assert_eq!(
            lex(": :: :="),
            vec![Token::Colon, Token::ColonColon, Token::ColonEq, Token::Eof,]
        );
    }

    /// trait_access_syntax_tokens のテスト。
    #[test]
    fn test_trait_access_syntax_tokens() {
        // self::MyTrait.field — 括弧なし形式
        let tokens = lex("self::MyTrait.field");
        assert_eq!(tokens[0], Token::Ident("self".to_string()));
        assert_eq!(tokens[1], Token::ColonColon);
        assert_eq!(tokens[2], Token::Ident("MyTrait".to_string()));
        assert_eq!(tokens[3], Token::Dot);
        assert_eq!(tokens[4], Token::Ident("field".to_string()));
    }

    /// 先頭の UTF-8 の BOM は読み飛ばす（ffi_value_exchange_plan.md 7-5）。位置は BOM を数えない（1 行目 1 列）。
    /// ⚠ 以前は BOM が知らない文字として `unexpected token` の ParseError になった。
    #[test]
    fn test_leading_bom_is_skipped() {
        let spanned = Lexer::new("\u{feff}let x = 1\n", "").tokenize();
        assert_eq!(spanned[0].token, Token::Let);
        assert_eq!((spanned[0].span.line, spanned[0].span.col), (1, 1));
        assert_eq!(lex("\u{feff}let x = 1\n"), lex("let x = 1\n"));
        // 先頭以外の U+FEFF は読み飛ばさない（ファイルの BOM ではない）
        assert_ne!(lex("let x = 1\n\u{feff}let y = 2\n"), lex("let x = 1\nlet y = 2\n"));
    }

    /// 文字列の外の `\` の直後の改行と、次の行の行頭の空白は読み飛ばす（行の継続・open_bugs.md の #28）。改行・インデントの
    /// トークンは出ず、続きの行のトークンは本当の位置（行と列）を持つ。`\` の後に改行以外があれば `Unknown('\\')` のまま。
    #[test]
    fn test_backslash_continues_the_line() {
        assert_eq!(lex("if a:\n    x = 1 + \\\n2\n    y = 3\n"), lex("if a:\n    x = 1 + 2\n    y = 3\n"));
        assert_eq!(lex("x = [1, \\\n        2]\n"), lex("x = [1, 2]\n"));
        assert_eq!(lex("x = \\\n\\\n   1\n"), lex("x = 1\n"));
        let spanned = Lexer::new("x = 1 + \\\n      2\n", "").tokenize();
        assert_eq!(spanned[4].token, Token::Int(2));
        assert_eq!((spanned[4].span.line, spanned[4].span.col), (2, 7));
        // CRLF のソースも同じ（改行は先に `\n` にそろえる・#2）
        assert_eq!(lex("x = 1 + \\\r\n  2\r\n"), lex("x = 1 + 2\n"));
        // 後に空白・コメントがあれば続けない
        assert!(lex("x = 1 + \\ \n2\n").contains(&Token::Unknown('\\')));
        assert!(lex("x = 1 + \\# c\n2\n").contains(&Token::Unknown('\\')));
    }

    /// 指数の桁が無い小数・虚数は `Token::InvalidFloat`（綴りのまま・open_bugs.md の #28・2026-12-23）。以前は黙って `0.0`。
    #[test]
    fn test_float_literals_without_exponent_digits() {
        let tokens = lex("1e 1e+ 2.5E- 1ej 1e3 1e-2j");
        for (i, s) in ["1e", "1e+", "2.5E-", "1ej"].iter().enumerate() {
            assert_eq!(tokens[i], Token::InvalidFloat(s.to_string()));
        }
        assert_eq!(tokens[4], Token::Float(1000.0));
        assert_eq!(tokens[5], Token::ImaginaryFloat(0.01));
    }

    /// 閉じないままファイルの終わりに達した文字列は `Token::InvalidStr`（パーサがエラーにする・open_bugs.md の #19・2026-12-23）。文面は
    /// 足りない引用符を言い、トークンの位置は開く引用符。
    #[test]
    fn test_unterminated_strings_are_errors() {
        for (src, closing) in [
            ("\"abc\nx = 1\n", "\""),
            ("'abc", "'"),
            ("\"\"\"abc\"\" ", "\"\"\""),
            ("r\"abc", "\""),
            ("f\"abc {x}", "\""),
            ("f\"abc {x", "\""),
            ("f'''abc {x}''", "'''"),
            ("m\"abc", "\""),
            ("$ abc", "$"),
            ("\"abc\\", "\""),
        ] {
            let spanned = Lexer::new(&format!("let s = {src}"), "").tokenize();
            let Token::InvalidStr(e) = &spanned[3].token else { panic!("{src:?}: {:?}", spanned[3].token) };
            assert!(e.starts_with(&format!("unterminated string literal: the closing {closing} is missing")), "{src:?}: {e}");
            assert_eq!((spanned[3].span.line, spanned[3].span.col), (1, 9), "{src:?}");
            assert_eq!(spanned.last().map(|t| &t.token), Some(&Token::Eof), "{src:?}");
        }
        assert!(matches!(&lex("b\"abc")[0], Token::Bytes(Err(e)) if e.starts_with("unterminated string literal")));
        // 閉じた文字列はファイルの終わりでもよい
        assert_eq!(lex("\"\"")[0], Token::Str(String::new()));
        assert_eq!(lex("\"\"\"a\"\"\"")[0], Token::Str("a".to_string()));
    }

    /// 文字列・f-string の読めないエスケープは `Token::InvalidStr`（パーサがエラーにする・open_bugs.md の #26）。文面はエスケープの行と列、
    /// トークンの位置は文字列の始まり。文字列は閉じる引用符まで読むので、後ろのトークンは壊れない。生の文字列は読まない。
    #[test]
    fn test_invalid_escapes_are_errors() {
        let spanned = Lexer::new("let s = \"\"\"a\nb \\q\"\"\" + x\n", "").tokenize();
        let Token::InvalidStr(e) = &spanned[3].token else { panic!("{:?}", spanned[3].token) };
        assert!(e.starts_with("invalid escape sequence '\\q' (line 2, column 3)"), "{e}");
        assert_eq!((spanned[3].span.line, spanned[3].span.col), (1, 9));
        assert_eq!(spanned[4].token, Token::Plus);
        assert_eq!(spanned[5].token, Token::Ident("x".to_string()));
        // f-string・最初の 1 つだけ
        let Token::InvalidStr(e) = &lex("f\"{a}\\d\\w\"")[0] else { panic!() };
        assert!(e.starts_with("invalid escape sequence '\\d' (line 1, column 6)") && e.contains("\\{ \\}"), "{e}");
        // `\x` / `\u` / 行末の `\` も
        assert!(matches!(&lex("\"\\x41\"")[0], Token::InvalidStr(e) if e.contains("'\\x'")));
        assert!(matches!(&lex("\"a\\\nb\"")[0], Token::InvalidStr(e) if e.contains("\\ at the end of a line")));
        // 読むもの・生の文字列
        assert_eq!(lex("\"\\n\\t\\r\\\\\\'\\\"\\0\"")[0], Token::Str("\n\t\r\\'\"\0".to_string()));
        assert_eq!(lex("r\"\\d\\q\"")[0], Token::Str("\\d\\q".to_string()));
        assert_eq!(lex("f\"\\{x\\}\"")[0], Token::FStr(vec![crate::token::FStrPart::Lit("{x}".to_string())]));
        // バイト列は CPython のエスケープを読み、ほかはエラー
        assert_eq!(lex("b\"\\x41\\101\"")[0], Token::Bytes(Ok(vec![65, 65])));
        assert!(matches!(&lex("b\"\\q\"")[0], Token::Bytes(Err(e)) if e.contains("'\\q'")));
    }

    /// ソースの改行（`\r\n` と単独の `\r`）は `\n` にそろえる（CPython と同じ・open_bugs.md の #2）。トークン・文字列の中身・
    /// 位置（行と列）が LF のソースと同じになる。
    /// ⚠ 以前は三重引用符の中に `\r` が残り（CRLF の `"""a<改行>b"""` が `'a\r\nb'`）、単独の `\r` のファイルは位置が全部 1 行目だった。
    #[test]
    fn test_line_endings_are_normalized() {
        let lf = "let s = \"\"\"a\nb\"\"\"\nlet r = r'''c\n\nd'''\nlet f = f\"\"\"x{n}\ny\"\"\"\nif s:  # c\n    let t = (1 +\n        2)\n";
        let spans = |src: &str| -> Vec<(Token, usize, usize)> {
            Lexer::new(src, "").tokenize().into_iter().map(|s| (s.token, s.span.line, s.span.col)).collect()
        };
        let want = spans(lf);
        assert!(want.contains(&(Token::Str("a\nb".to_string()), 1, 9)), "{want:?}");
        assert!(want.contains(&(Token::Str("c\n\nd".to_string()), 3, 9)), "{want:?}");
        assert_eq!(spans(&lf.replace('\n', "\r\n")), want, "CRLF");
        assert_eq!(spans(&lf.replace('\n', "\r")), want, "CR");
        // 改行のエスケープ（`\r` の 2 文字）は値に入る（そろえるのはソースの改行だけ）
        assert_eq!(lex("\"a\\r\\nb\"\r\n"), vec![Token::Str("a\r\nb".to_string()), Token::Newline, Token::Eof]);
    }

    /// 予約語の一覧（`lexer::KEYWORDS`・拡張の補完に出す・open_bugs.md #86）が、`lex_word` の表と過不足なく同じこと。
    /// 一覧の各語は 1 つの予約語のトークンになり（`keyword_str` がその語を返す）、`lex_word` の表の語（`"let" => ..`）は
    /// 全部一覧にある。⚠ 表に語を足して一覧に足し忘れると、拡張の補完にだけその語が出ない。
    #[test]
    fn keyword_list_matches_lex_word() {
        use crate::lexer::KEYWORDS;
        for &word in KEYWORDS {
            let toks = lex(word);
            assert_eq!(toks.len(), 2, "{word}: {toks:?}");
            assert_eq!(toks[0].keyword_str(), Some(word), "{word} is not read as its keyword token: {toks:?}");
        }
        // `lex_word` の表の語: `"word" => Token::..` / `"word" => self.maybe_two_word(..)` の行。
        let table: Vec<&str> = include_str!("../lexer/keyword.rs")
            .lines()
            .filter_map(|l| {
                let l = l.trim_start();
                let rest = l.strip_prefix('"')?;
                let (word, after) = rest.split_once('"')?;
                after.trim_start().starts_with("=>").then_some(word)
            })
            .collect();
        assert!(table.len() > 60, "lex_word's table was not found ({} words)", table.len());
        let missing: Vec<&&str> = table.iter().filter(|w| !KEYWORDS.contains(w)).collect();
        assert!(missing.is_empty(), "words lex_word reserves but KEYWORDS lacks: {missing:?}");
        assert_eq!(table.len(), KEYWORDS.len(), "KEYWORDS has words lex_word does not reserve, or duplicates");
    }
