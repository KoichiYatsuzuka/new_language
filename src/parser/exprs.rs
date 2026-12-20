// exprs.rs — expression parsing (precedence chain, literals, subscript, f-strings).

use super::Parser;
use crate::ast::{BinOp, CallArg, DictEntry, Expr, SeqEntry, UnaryOp, Resolution};
use crate::token::{FStrPart, Span, Token};
use crate::lexer;
use crate::shared_text::SharedText;

impl Parser {
    // --- 式のパース（優先順位昇順）---

    /// 式をパースする（演算子優先順位の最低レベル）。
    ///
    /// 内部的には `parse_or()` に委譲し、`or` 演算子から始まる優先順位の連鎖を経て
    /// 最終的に `parse_primary()` まで到達する。
    ///
    /// # 戻り値
    /// パースした式（`Expr`）
    ///
    /// # エラー
    /// 式のパースに失敗した場合
    pub fn parse_expr(&mut self) -> Result<Expr, String> {
        self.parse_or()
    }

    /// `or` 二項演算子（短絡評価）を左結合でパースする。
    ///
    /// 優先順位: `or` < `and` の関係。
    /// `parse_and()` を下位に委譲する。
    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_and()?;
        while *self.current() == Token::Or {
            let span = self.current_span();
            self.advance();
            let right = self.parse_and()?;
            left = Expr::BinOp {
                op: BinOp::Or,
                left: Box::new(left),
                right: Box::new(right),
                span,
                node_id: self.next_node_id(),
            };
        }
        Ok(left)
    }

    /// `and` 二項演算子（短絡評価）を左結合でパースする。
    ///
    /// 優先順位: `and` < `not`。
    /// `parse_not()` を下位に委譲する。
    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_not()?;
        while *self.current() == Token::And {
            let span = self.current_span();
            self.advance();
            let right = self.parse_not()?;
            left = Expr::BinOp {
                op: BinOp::And,
                left: Box::new(left),
                right: Box::new(right),
                span,
                node_id: self.next_node_id(),
            };
        }
        Ok(left)
    }

    /// `not` 単項演算子（論理否定）を右結合でパースする。
    ///
    /// `not not x` のように連鎖する場合も再帰で処理する。
    /// `not` でない場合は `parse_comparison()` に委譲する。
    fn parse_not(&mut self) -> Result<Expr, String> {
        if *self.current() == Token::Not {
            self.advance();
            // 再帰で右結合を実現
            let operand = self.parse_not()?;
            return Ok(Expr::UnaryOp {
                op: UnaryOp::Not,
                operand: Box::new(operand),
            });
        }
        self.parse_comparison()
    }

    /// 比較演算子（`==`, `!=`, `<`, `>`, `<=`, `>=`）をパースする。
    ///
    /// 連鎖比較（`a < b < c` 等）は非対応。1つの比較式のみを生成する。
    /// 比較演算子がない場合は `parse_bitor()` に委譲する。
    fn parse_comparison(&mut self) -> Result<Expr, String> {
        let left = self.parse_bitor()?;
        let span = self.current_span();
        // `is` / `is not` 型ガード: 右辺は型名（識別子または None キーワード）のみ受け付ける
        if *self.current() == Token::Is {
            self.advance();
            let type_name = self.expect_guard_type_name()?;
            return Ok(Expr::IsType {
                expr: Box::new(left),
                negated: false,
                type_name,
                span,
                node_id: self.next_node_id(),
            });
        }
        if *self.current() == Token::IsNot {
            self.advance();
            let type_name = self.expect_guard_type_name()?;
            return Ok(Expr::IsType {
                expr: Box::new(left),
                negated: true,
                type_name,
                span,
                node_id: self.next_node_id(),
            });
        }
        if *self.current() == Token::MustBe {
            self.advance();
            let guard_type = self.parse_mustbe_type()?;
            let node_id = self.next_node_id();
            return Ok(Expr::MustBe {
                expr: Box::new(left),
                guard_type,
                span,
                node_id,
            });
        }
        if *self.current() == Token::In {
            self.advance();
            let right = self.parse_bitor()?;
            return Ok(Expr::BinOp {
                op: BinOp::In,
                left: Box::new(left),
                right: Box::new(right),
                span,
                node_id: self.next_node_id(),
            });
        }
        if *self.current() == Token::NotIn {
            self.advance();
            let right = self.parse_bitor()?;
            return Ok(Expr::BinOp {
                op: BinOp::NotIn,
                left: Box::new(left),
                right: Box::new(right),
                span,
                node_id: self.next_node_id(),
            });
        }
        let op = match self.current() {
            Token::EqEq => Some(BinOp::Eq),
            Token::EqEqEq => Some(BinOp::RefEq),
            Token::NotEq => Some(BinOp::NotEq),
            Token::Lt => Some(BinOp::Lt),
            Token::Gt => Some(BinOp::Gt),
            Token::LtEq => Some(BinOp::LtEq),
            Token::GtEq => Some(BinOp::GtEq),
            _ => None,
        };
        if let Some(op) = op {
            self.advance();
            let right = self.parse_bitor()?;
            return Ok(Expr::BinOp {
                op,
                left: Box::new(left),
                right: Box::new(right),
                span,
                node_id: self.next_node_id(),
            });
        }
        Ok(left)
    }

    /// ビット OR 演算子（`|`）を左結合でパースする。
    ///
    /// 優先順位: `|` < `^` < `&`。
    /// `parse_bitxor()` を下位に委譲する。
    fn parse_bitor(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_bitxor()?;
        while *self.current() == Token::Pipe {
            let span = self.current_span();
            self.advance();
            let right = self.parse_bitxor()?;
            left = Expr::BinOp {
                op: BinOp::BitOr,
                left: Box::new(left),
                right: Box::new(right),
                span,
                node_id: self.next_node_id(),
            };
        }
        Ok(left)
    }

    /// ビット XOR 演算子（`^`）を左結合でパースする。
    ///
    /// `parse_bitand()` を下位に委譲する。
    fn parse_bitxor(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_bitand()?;
        while *self.current() == Token::Caret {
            let span = self.current_span();
            self.advance();
            let right = self.parse_bitand()?;
            left = Expr::BinOp {
                op: BinOp::BitXor,
                left: Box::new(left),
                right: Box::new(right),
                span,
                node_id: self.next_node_id(),
            };
        }
        Ok(left)
    }

    /// ビット AND 演算子（`&`）を左結合でパースする。
    ///
    /// `parse_shift()` を下位に委譲する。
    fn parse_bitand(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_shift()?;
        while *self.current() == Token::Amp {
            let span = self.current_span();
            self.advance();
            let right = self.parse_shift()?;
            left = Expr::BinOp {
                op: BinOp::BitAnd,
                left: Box::new(left),
                right: Box::new(right),
                span,
                node_id: self.next_node_id(),
            };
        }
        Ok(left)
    }

    /// シフト演算子（`<<`, `>>`）を左結合でパースする。
    ///
    /// `parse_additive()` を下位に委譲する。
    fn parse_shift(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_additive()?;
        loop {
            let span = self.current_span();
            let op = match self.current() {
                Token::LtLt => Some(BinOp::LShift),
                Token::GtGt => Some(BinOp::RShift),
                _ => None,
            };
            if let Some(op) = op {
                self.advance();
                let right = self.parse_additive()?;
                left = Expr::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                    span,
                    node_id: self.next_node_id(),
                };
            } else {
                break;
            }
        }
        Ok(left)
    }

    /// 加算・減算演算子（`+`, `-`）を左結合でパースする。
    ///
    /// 文字列の `+` 連結もここで処理される。
    /// `parse_multiplicative()` を下位に委譲する。
    fn parse_additive(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let span = self.current_span();
            let op = match self.current() {
                Token::Plus => Some(BinOp::Add),
                Token::Minus => Some(BinOp::Sub),
                _ => None,
            };
            if let Some(op) = op {
                self.advance();
                let right = self.parse_multiplicative()?;
                left = Expr::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                    span,
                    node_id: self.next_node_id(),
                };
            } else {
                break;
            }
        }
        Ok(left)
    }

    /// 乗算・除算・剰余演算子（`*`, `/`, `//`, `%`）を左結合でパースする。
    ///
    /// `parse_unary()` を下位に委譲する。
    fn parse_multiplicative(&mut self) -> Result<Expr, String> {
        let mut left = self.parse_unary()?;
        loop {
            let span = self.current_span();
            let op = match self.current() {
                Token::Star => Some(BinOp::Mul),
                Token::Slash => Some(BinOp::Div),
                Token::SlashSlash => Some(BinOp::FloorDiv),
                Token::Percent => Some(BinOp::Mod),
                _ => None,
            };
            if let Some(op) = op {
                self.advance();
                let right = self.parse_unary()?;
                left = Expr::BinOp {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                    span,
                    node_id: self.next_node_id(),
                };
            } else {
                break;
            }
        }
        Ok(left)
    }

    /// 単項演算子（`-`, `~`, 単項 `+`）をパースする。
    ///
    /// 再帰構造により `--x` のような連鎖も正しく処理する。
    /// 単項演算子でない場合は `parse_power()` に委譲する。
    fn parse_unary(&mut self) -> Result<Expr, String> {
        match self.current() {
            // 単項マイナス（算術否定）
            Token::Minus => {
                // `-9223372036854775808`（`i64::MIN`）は `-` の後の整数が `int` に入らないが、全体は入る。⚠ `-x ** 2` は
                // `-(x ** 2)` なので、後に `**` が続くときは読まない
                if let Token::InvalidInt(s) = self.peek1() {
                    if int_literal_value(s) == Some(1u128 << 63) && *self.peek_at(2) != Token::StarStar {
                        self.advance();
                        self.advance();
                        return Ok(Expr::Int(i64::MIN));
                    }
                }
                self.advance();
                Ok(Expr::UnaryOp {
                    op: UnaryOp::Neg,
                    operand: Box::new(self.parse_unary()?),
                })
            }
            // ビット NOT（`~`）
            Token::Tilde => {
                self.advance();
                Ok(Expr::UnaryOp {
                    op: UnaryOp::BitNot,
                    operand: Box::new(self.parse_unary()?),
                })
            }
            // 単項プラス（`+x` は `x` と同義）
            Token::Plus => {
                self.advance();
                self.parse_unary()
            }
            _ => self.parse_power(),
        }
    }

    /// 冪乗演算子（`**`）を右結合でパースする。
    ///
    /// 右結合のため右辺は `parse_unary()` で再帰する（`parse_power()` でなく）。
    /// `**` がない場合は `parse_call()` の結果をそのまま返す。
    fn parse_power(&mut self) -> Result<Expr, String> {
        let base = self.parse_call()?;
        if *self.current() == Token::StarStar {
            let span = self.current_span();
            self.advance();
            // 右結合: 右辺は unary レベルから再帰する
            let exp = self.parse_unary()?;
            Ok(Expr::BinOp {
                op: BinOp::Pow,
                left: Box::new(base),
                right: Box::new(exp),
                span,
                node_id: self.next_node_id(),
            })
        } else {
            Ok(base)
        }
    }

    /// 後置演算子（関数呼び出し・属性アクセス・subscript・テンプレート呼び出し）をパースする。
    ///
    /// `parse_primary()` で基本式をパースした後、後続するトークンに応じてループする:
    /// - `(` → 関数呼び出し（位置引数・キーワード引数）
    /// - `.` → 属性アクセス（`Expr::Attr`）
    /// - `::` → トレイトアクセス（`Expr::TraitAccess`）
    /// - `[` → `parse_bracket_suffix()` に委譲（template or subscript）
    fn parse_call(&mut self) -> Result<Expr, String> {
        // `^対象` は `.` より強く束縛する（設計書 §1.5）。⇒ primary の位置で受け、
        // 後置チェーン（`.射影` / `(...)`）はそのまま上に積む。
        let mut expr = if *self.current() == Token::Caret {
            self.parse_meta_info()?
        } else {
            self.parse_primary()?
        };
        loop {
            match self.current() {
                Token::LParen => {
                    let call_span = self.current_span();
                    self.advance(); // `(` を消費
                    // ⚠ 実引数の中では `^` を書ける（設計書 §1.5）。
                    self.call_arg_depth += 1;
                    let mut args = Vec::new();
                    // 引数リストをパース。キーワード引数（`name=expr`）と位置引数を区別する
                    while *self.current() != Token::RParen && *self.current() != Token::Eof {
                        // 可変長引数: `... = A, B, C` — 最後の引数としてのみ使用可能
                        if *self.current() == Token::Ellipsis && *self.peek1() == Token::Eq {
                            self.advance(); // consume `...`
                            self.advance(); // consume `=`
                            let mut variadic_exprs = Vec::new();
                            while *self.current() != Token::RParen && *self.current() != Token::Eof {
                                variadic_exprs.push(self.parse_expr()?);
                                if *self.current() == Token::Comma {
                                    self.advance();
                                } else {
                                    break;
                                }
                            }
                            if variadic_exprs.is_empty() {
                                return Err("ParseError: variadic argument `... = ...` requires at least one expression".to_string());
                            }
                            args.push(CallArg::Variadic(variadic_exprs));
                            break; // variadic は最後の引数
                        }
                        // ★ 引数の展開: `f(*xs)` / `f(**d)`。
                        //   ⚠ 展開後の個数は実行時に決まるので、静的な個数検査は降りる
                        //     （`check_call_args` / `check_fn_type_call`）。
                        //   ⚠ `**` を先に見ること（`*` の判定に食われないように）。
                        if *self.current() == Token::StarStar {
                            self.advance();
                            args.push(CallArg::KwSpread(self.parse_expr()?));
                            if *self.current() == Token::Comma {
                                self.advance();
                                continue;
                            }
                            break;
                        }
                        if *self.current() == Token::Star {
                            self.advance();
                            args.push(CallArg::Spread(self.parse_expr()?));
                            if *self.current() == Token::Comma {
                                self.advance();
                                continue;
                            }
                            break;
                        }
                        // キーワード引数の判定: `Ident =`（`==` ではない）
                        let arg_start = self.pos;
                        let arg = if let Token::Ident(name) = self.current().clone() {
                            if *self.peek1() == Token::Eq {
                                let name = name.clone();
                                self.advance(); // Ident を消費
                                self.advance(); // `=` を消費
                                CallArg::Keyword {
                                    name,
                                    value: self.parse_expr()?,
                                }
                            } else {
                                // `==` 等の場合は位置引数として処理
                                CallArg::Positional(self.parse_expr()?)
                            }
                        } else {
                            CallArg::Positional(self.parse_expr()?)
                        };
                        // 名前つき引数（`**d` も）の後の位置引数は書けない（Python と同じ・open_bugs.md #38・2026-12-13 の利用者の決定
                        // 「①」）。以前は型検査・VM の近道・実行時の束縛で当て方が違い、名前つき引数が黙って捨てられることがあった。
                        // ⚠ `*xs` は名前つき引数の後にも書ける（Python と同じ。ぶつかれば実行時の `given twice`）
                        if matches!(arg, CallArg::Positional(_))
                            && args.iter().any(|a| matches!(a, CallArg::Keyword { .. } | CallArg::KwSpread(_)))
                        {
                            self.pos = arg_start; // エラーは位置引数の先頭を指す
                            return Err("positional argument follows keyword argument".to_string());
                        }
                        args.push(arg);
                        if *self.current() == Token::Comma {
                            self.advance();
                        } else {
                            break;
                        }
                    }
                    self.call_arg_depth -= 1;
                    self.eat(&Token::RParen)?;
                    expr = Expr::Call {
                        func: Box::new(expr),
                        args,
                        span: call_span,
                        cache: Default::default(),
                        node_id: self.next_node_id(),
                    };
                }
                Token::Dot => {
                    let dot_span = self.current_span();
                    self.advance(); // `.` を消費
                    let attr_span = self.current_span();
                    let attr = self.expect_attr_name()?;
                    expr = Expr::Attr {
                        object: Box::new(expr),
                        attr,
                        span: dot_span,
                        attr_span,
                        cache: Default::default(),
                        node_id: self.next_node_id(),
                    };
                }
                // `obj::TraitName.attr` 形式のトレイトアクセス。⚠ 名前と `.` が続くときだけ（`xs[1::2]` / `xs[i::2]` の
                //   `::` はスライスの区切り・pandas_import_plan.md 2-3 で見つけた。以前は `expected identifier` だった）
                Token::ColonColon
                    if matches!(self.peek1(), Token::Ident(_))
                        && matches!(self.tokens.get(self.pos + 2).map(|s| &s.token), Some(Token::Dot)) =>
                {
                    self.advance(); // `::` を消費
                    let trait_name = self.expect_ident()?;
                    self.eat(&Token::Dot)?;
                    let attr = self.expect_attr_name()?;
                    expr = Expr::TraitAccess {
                        object: Box::new(expr),
                        trait_name,
                        attr,
                    };
                }
                Token::LBracket => {
                    // `[` の後がテンプレート呼び出しか subscript かを判定して処理
                    expr = self.parse_bracket_suffix(expr)?;
                }
                Token::FatArrow => {
                    // `expr => Type` — キャスト式。`=>` を消費して型名をパースする。
                    let span = self.current_span();
                    self.advance(); // consume `=>`
                    let type_name = self.parse_type_expr()?;
                    expr = Expr::Cast {
                        object: Box::new(expr),
                        type_name,
                        span,
                        node_id: self.next_node_id(),
                    };
                    // ループを継続して `.method()` などをチェーン可能にする
                }
                _ => break,
            }
        }
        Ok(expr)
    }

    /// `^対象` — メタ情報演算子（設計書 §1.5 / タスク 1-3）。`^` の位置で呼ぶ。
    ///
    /// ## 束縛の強さ
    ///
    /// **`.` より強い。** `^T.fields` は `(^T).fields`（メタ情報への射影）であって
    /// `^(T.fields)` ではない。設計書 参考B の射影一覧（`^f.params` / `^T.methods` /
    /// `^x.declared_at` …）がすべてこの形で書かれている。
    ///
    /// ⇒ 対象に取り込むのは **primary と `[...]` まで**。`^Box[int].fields` を
    /// 「`Box[int]` のメタ情報の `fields`」と読ませるために `[...]` は対象側に含める。
    /// `.射影` と `(...)` は呼び出し元の後置チェーンがメタ情報オブジェクトに積む。
    ///
    /// ## 書ける位置
    ///
    /// メタ関数の中か、呼び出しの実引数の中だけ（§1.5）。
    /// ⚠ 本来の規則は「**メタ関数**呼び出しの実引数位置」だが、呼び先がメタ関数かは
    /// パース時には分からない。⇒ **正しいコードを決して弾かない**側に倒して緩く受け、
    /// 呼び先の検査は展開器（Phase 2）に任せる。
    fn parse_meta_info(&mut self) -> Result<Expr, String> {
        if self.metafn_depth == 0 && self.call_arg_depth == 0 {
            return Err(
                "`^` (the meta-info operator) can only be written inside a metafunction \
                 or as an argument to one"
                    .to_string(),
            );
        }
        self.advance(); // `^` を消費
        // ⚠ `^^` は D10 で廃止。素通しすると `^(^x)` として通ってしまうので明示的に弾く。
        if *self.current() == Token::Caret {
            return Err(
                "`^^` was removed; write `^` once and follow it with a projection \
                 (for example `^T.fields`)"
                    .to_string(),
            );
        }
        let mut target = self.parse_primary()?;
        // `^Box[int]` — テンプレート実体化は**対象側**に含める。
        // ⚠⚠ `^` の対象は**宣言**なので、`[...]` は常に**型引数**として読む（タスク 2-8）。
        //   `parse_bracket_suffix` は「`]` の直後に `(` があるか」で型引数と添字を振り分けるので、
        //   呼び出しの付かない `^Box[str]` が添字（`Box` の `str` 番目）になっていた（実測）。
        while *self.current() == Token::LBracket {
            target = self.parse_type_arg_suffix(target)?;
        }
        Ok(Expr::MetaInfo(Box::new(target)))
    }

    /// `expr[型, ...]` を**必ず** `Expr::TemplateInstantiate` として読む（`^Box[int]` 用・タスク 2-8）。
    fn parse_type_arg_suffix(&mut self, expr: Expr) -> Result<Expr, String> {
        self.advance(); // `[` を消費
        let mut type_args = Vec::new();
        while *self.current() != Token::RBracket && *self.current() != Token::Eof {
            type_args.push(self.parse_type_expr()?);
            if *self.current() == Token::Comma {
                self.advance();
            } else {
                break;
            }
        }
        self.eat(&Token::RBracket)?;
        Ok(Expr::TemplateInstantiate { base: Box::new(expr), type_args })
    }

    /// `expr[...]` を `Expr::TemplateInstantiate` または `Expr::Subscript` としてパースする。
    ///
    /// `is_template_instantiation()` の先読み結果に基づいて分岐する:
    /// - `]` の直後に `(` がある → テンプレート呼び出し（`f[T](args)` 形式）
    /// - それ以外 → サブスクリプト（`obj[index]` 形式）
    ///
    /// # 引数
    /// - `expr`: `[...]` の左側にある式
    ///
    /// # 戻り値
    /// `Expr::TemplateInstantiate` または `Expr::Subscript`
    ///
    /// # エラー
    /// 型引数・インデックス式・`]` のパースに失敗した場合
    fn parse_bracket_suffix(&mut self, expr: Expr) -> Result<Expr, String> {
        // ⚠ このファイルのテンプレートの名前に付いた `[..]` は、呼び出しでなくても具体化として読む
        //   （フェーズ10 10-9）。`Stack[int].empty()` / `Counter[T].n += 1` が添字（`Stack` の `int` 番目）に
        //   なり、実行時に `'template' object is not subscriptable` で落ちていた。テンプレートの値は
        //   添字を取れないので、この読み替えで意味の変わる正しいプログラムは無い。
        // ⚠ import 先のテンプレート（`m.Stack[int].empty()`）はパーサには分からないので従来どおり。
        let base_is_template =
            matches!(&expr, Expr::Ident { name, .. } if self.known_templates.contains(name));
        // ⚠ `]` の後が `(` でも、中が型として読めないか、左が変数なら添字の呼び出し（`fs[0]()`・`fs[i]()`・open_bugs.md #84・
        //   `subscript_call.rs`）。
        if base_is_template
            || (self.is_template_instantiation() && !self.bracket_holds_non_type() && !self.base_is_variable(&expr))
        {
            // テンプレート呼び出し: 型引数リストをパース
            self.advance(); // `[` を消費
            let mut type_args = Vec::new();
            while *self.current() != Token::RBracket && *self.current() != Token::Eof {
                type_args.push(self.parse_type_expr()?);
                if *self.current() == Token::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
            self.eat(&Token::RBracket)?;
            Ok(Expr::TemplateInstantiate {
                base: Box::new(expr),
                type_args,
            })
        } else {
            self.advance(); // `[` を消費

            // `a[x, y]` は `a[(x, y)]`（Python と同じ・D23・タスク 4-2）。各項はスライスでも `...` でもよい
            // （`a[1:, 0]`・`a[..., 0]`・`df.loc[:, "a"]`・Python と同じ・pandas_import_plan.md 2-3）。
            // ⚠ 型の合成（`dict[k, v]` / `tuple[a, b]`）を展開時に書くために足した。
            //   以前は `,` で `expected ']'` の構文エラーで、スライスを含む項は 2-3 まで書けなかった。
            let first = self.parse_subscript_item()?;
            let index = if *self.current() == Token::Comma {
                let mut items = vec![crate::ast::SeqEntry::Item(first)];
                while *self.current() == Token::Comma {
                    self.advance();
                    if *self.current() == Token::RBracket {
                        break;
                    }
                    items.push(crate::ast::SeqEntry::Item(self.parse_subscript_item()?));
                }
                Expr::Tuple(items)
            } else {
                first
            };

            self.eat(&Token::RBracket)?;
            Ok(Expr::Subscript {
                object: Box::new(expr),
                index: Box::new(index),
                node_id: self.next_node_id(),
            })
        }
    }

    /// 添字の 1 項: スライス（`[:]`, `[:end]`, `[begin:]`, `[begin:end]`, `[::step]` 等）・`...`・式。
    /// 注意: `::` は lexer が Token::ColonColon として 1 トークンにまとめる。
    ///
    /// `...` は唯一の値 `Ellipsis`（CPython と同じ・タスク 6-11）。
    /// ⚠ `...` を値として書けるのは添字の項だけ（numpy の `a[..., 0]`）。ほかの場所では `Ellipsis` と書く。
    fn parse_subscript_item(&mut self) -> Result<Expr, String> {
        if *self.current() == Token::ColonColon {
            // `[::step]` または `[::]`
            self.advance(); // `::` を消費
            let step = self.parse_slice_part()?;
            return Ok(Expr::Slice { begin: None, end: None, step });
        }
        if *self.current() == Token::Colon {
            // `[:...]` — begin なし
            self.advance(); // `:` を消費
            let end = self.parse_slice_part()?;
            let step = self.parse_slice_step()?;
            return Ok(Expr::Slice { begin: None, end, step });
        }
        if *self.current() == Token::Ellipsis && matches!(*self.peek1(), Token::Comma | Token::RBracket) {
            let span = self.current_span();
            self.advance(); // `...` を消費
            return Ok(Expr::Ident {
                name: "Ellipsis".to_string(),
                node_id: self.next_node_id(),
                konst: Default::default(), res: Resolution::Unresolved,
                span,
            });
        }
        // 先に式を1つ読む。その後 `:` / `::` が来ればスライス、なければ通常添字。
        let first = self.parse_expr()?;
        if *self.current() == Token::ColonColon {
            // `[begin::step]` または `[begin::]`
            self.advance(); // `::` を消費
            let step = self.parse_slice_part()?;
            return Ok(Expr::Slice { begin: Some(Box::new(first)), end: None, step });
        }
        if *self.current() == Token::Colon {
            self.advance(); // `:` を消費
            let end = self.parse_slice_part()?;
            let step = self.parse_slice_step()?;
            return Ok(Expr::Slice { begin: Some(Box::new(first)), end, step });
        }
        Ok(first) // 通常添字（スライスなし）
    }

    /// スライスの begin/end/step 部分（省略可能な式）をパースする。
    /// `]`, `,`, `:`, `::` または EOF が来た場合は `None` を返す（`,` は `a[1:, 0]` の項の区切り）。
    fn parse_slice_part(&mut self) -> Result<Option<Box<Expr>>, String> {
        if matches!(
            *self.current(),
            Token::RBracket | Token::Comma | Token::Colon | Token::ColonColon | Token::Eof
        ) {
            Ok(None)
        } else {
            Ok(Some(Box::new(self.parse_expr()?)))
        }
    }

    /// end の後の step 部分をパースする（`:step` または `::step` に対応）。
    fn parse_slice_step(&mut self) -> Result<Option<Box<Expr>>, String> {
        if *self.current() == Token::Colon {
            self.advance(); // `:` を消費
            self.parse_slice_part()
        } else if *self.current() == Token::ColonColon {
            // `end::step` — end の直後に `::` (ありえないが念のため対応)
            self.advance();
            self.parse_slice_part()
        } else {
            Ok(None)
        }
    }

    /// f-string パーツ列を文字列連結式（`BinOp::Add`）にデシュガーする。
    ///
    /// `f"Hello {name}!"` → `"Hello " + format(name) + "!"`（`format(x)` は `__format__` の無い値なら `str(x)` と同じ）。置換フィールドは Python と同じ
    /// `{式[=][!変換][:書式指定]}`（python_builtins_plan.md のタスク 3-4）:
    /// - `{x:.2f}` → `format(x, ".2f")`（書式指定の中の `{w}` は文字列の連結にする: `{x:>{w}}` → `format(x, ">" + str(w))`）
    /// - `{x!r}` / `{x!s}` / `{x!a}` → `repr(x)` / `str(x)` / `ascii(x)`（書式指定があればその後で `format`）
    /// - `{x=}` → `"x=" + repr(x)`（書式指定があれば `format`・式の文字と空白はそのまま出す）
    ///
    /// ⚠ 以前は `:` / `!` から後ろを**黙って捨てていた**（`f"{x:.2f}"` が `3.14159`）。式の後ろに
    ///   読めない字句が残ればエラーにする。
    ///
    /// `at` は f-string のトークンの位置。置換フィールドの式はこの位置を持つ（[`Self::parse_fstring_expr`]）。
    fn desugar_fstring(&mut self, parts: Vec<FStrPart>, at: &Span) -> Result<Expr, String> {
        if parts.is_empty() {
            return Ok(Expr::Str(SharedText::from("")));
        }
        let span = Span::unknown();
        let mut exprs: Vec<Expr> = Vec::new();
        for part in parts {
            match part {
                FStrPart::Lit(s) => exprs.push(Expr::Str(SharedText::from(s.as_str()))),
                FStrPart::Expr(src) => {
                    let field = split_fstring_field(&src)?;
                    let expr = self.parse_fstring_expr(field.expr, at)?;
                    if let Some(text) = field.debug_text {
                        exprs.push(Expr::Str(SharedText::from(text)));
                    }
                    // `{x=}` は書式指定も変換も無ければ `repr`（CPython と同じ）。
                    let conversion = match (field.conversion, field.debug_text.is_some() && field.spec.is_none()) {
                        (Some(c), _) => Some(c),
                        (None, true) => Some('r'),
                        (None, false) => None,
                    };
                    let value = match conversion {
                        None => expr,
                        Some(c) => {
                            let func = match c {
                                'r' => "repr",
                                's' => "str",
                                'a' => "ascii",
                                other => {
                                    return Err(format!(
                                        "f-string: invalid conversion character '{other}': expected 's', 'r', or 'a'"
                                    ))
                                }
                            };
                            self.fstring_call(func, vec![expr], &span)
                        }
                    };
                    let piece = match field.spec {
                        Some(spec) => {
                            let spec_expr = self.desugar_fstring_spec(spec, at)?;
                            self.fstring_call("format", vec![value, spec_expr], &span)
                        }
                        None if conversion.is_some() => value,
                        // 書式指定の無い `{x}` も CPython と同じ `format(x, '')`（`__format__` を持つクラスはそれが効く。
                        // ほかの値は `str(x)` と同じ）。
                        None => self.fstring_call("format", vec![value], &span),
                    };
                    exprs.push(piece);
                }
            }
        }
        // Fold into left-associative BinOp::Add chain
        let mut iter = exprs.into_iter();
        let first = iter.next().unwrap();
        let result = iter.fold(first, |acc, e| Expr::BinOp {
            op: BinOp::Add,
            left: Box::new(acc),
            right: Box::new(e),
            span: span.clone(),
            // クロージャ内で self 不可＝node-id 未採番（合成連結。#16 注釈対象外で可）。
            node_id: 0,
        });
        Ok(result)
    }

    /// f-string の置換フィールドの式を読む。式の後ろに字句が残ればエラー（以前は黙って捨てていた）。
    ///
    /// ⚠ 式は別に字句解析するので、トークンの位置は `<fstring>` という名前の別のファイルの 1 行目になる。
    ///   **全部を f-string のトークンの位置 `at` に置き換える**（diagnostic_position_plan.md の 2-5）。字句は
    ///   置換フィールドの文字列上の位置を持たない（`{{` や逃がし文字で列がずれる）ので、フィールドの中の
    ///   列までは指せない。置き換えないと、型検査のエラーは文の位置に戻り（錨のファイルが違う）、
    ///   実行時のエラーは `<fstring>:1:2` を指していた。
    fn parse_fstring_expr(&mut self, src: &str, at: &Span) -> Result<Expr, String> {
        let mut tokens = lexer::Lexer::new(src, "<fstring>").tokenize();
        if at.line != 0 {
            for t in &mut tokens {
                t.span = at.clone();
            }
        }
        let mut sub_parser = Parser::new(tokens, None);
        // ⚠ 式の番号（node-id）は親と共有する。以前は 1 から振り直していて、プログラムの先頭の式と番号が衝突し、型検査の
        //   注釈（型・「不変の経路」のフラグなど）を取り違えていた（known_bugs.md #49）。
        sub_parser.node_counter = self.node_counter.clone();
        let expr = sub_parser.parse_expr()?;
        while *sub_parser.current() == Token::Newline {
            sub_parser.advance();
        }
        if *sub_parser.current() != Token::Eof {
            return Err(format!("f-string: invalid expression '{}'", src.trim()));
        }
        Ok(expr)
    }

    /// f-string の脱糖が作る組み込みの呼び出し（`str(x)` / `format(x, spec)` / `repr(x)` …）。
    fn fstring_call(&mut self, func: &str, args: Vec<Expr>, span: &Span) -> Expr {
        Expr::Call {
            // 名前は f-string が書いたものではないので、f-string の位置を付ける。
            func: Box::new(Expr::Ident {
                name: func.to_string(),
                node_id: self.next_node_id(),
                konst: Default::default(), res: Resolution::Unresolved,
                span: span.clone(),
            }),
            args: args.into_iter().map(crate::ast::CallArg::Positional).collect(),
            span: span.clone(),
            cache: Default::default(),
            node_id: self.next_node_id(),
        }
    }

    /// 書式指定（`:` の後ろ）を式にする。中の置換フィールド（`{w}`）は f-string と同じに脱糖して連結する。
    fn desugar_fstring_spec(&mut self, spec: &str, at: &Span) -> Result<Expr, String> {
        if !spec.contains('{') {
            return Ok(Expr::Str(SharedText::from(spec)));
        }
        let mut parts = Vec::new();
        let mut lit = String::new();
        let mut chars = spec.chars();
        while let Some(c) = chars.next() {
            if c != '{' {
                lit.push(c);
                continue;
            }
            if !lit.is_empty() {
                parts.push(FStrPart::Lit(std::mem::take(&mut lit)));
            }
            let mut depth = 1;
            let mut inner = String::new();
            for d in chars.by_ref() {
                match d {
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                inner.push(d);
            }
            if depth != 0 {
                return Err("f-string: expecting '}'".to_string());
            }
            parts.push(FStrPart::Expr(inner));
        }
        if !lit.is_empty() {
            parts.push(FStrPart::Lit(lit));
        }
        self.desugar_fstring(parts, at)
    }

    /// 基本式（リテラル・識別子・括弧式・リスト・辞書）をパースする。
    ///
    /// 先頭トークンに応じて以下を生成する:
    /// - 整数・浮動小数点数・文字列・真偽値リテラル
    /// - `None`, `Any`, `Union`, `Option` 識別子
    /// - 一般識別子（`Expr::Ident`）
    /// - `Self`（クラス・トレイト内のみ有効）
    /// - `(...)` → `parse_paren_expr()`（グループ式またはタプル）
    /// - `[...]` → `parse_list_literal()`
    /// - `{...}` → `parse_dict_or_set_literal()`
    ///
    /// # エラー
    /// 未対応トークンが現れた場合、または `Self` をクラス外で使用した場合
    fn parse_primary(&mut self) -> Result<Expr, String> {
        match self.current().clone() {
            Token::Int(n) => {
                self.advance();
                Ok(Expr::Int(n))
            }
            // ⚠ 以前は黙って `0` だった（known_bugs.md の #16）
            Token::InvalidInt(s) => {
                let digits = s.replace('_', "");
                let prefix_only = digits.len() == 2 && matches!(digits.as_str(), "0x" | "0X" | "0o" | "0O" | "0b" | "0B");
                Err(if prefix_only {
                    format!("invalid integer literal '{s}' (no digits after the prefix)")
                } else {
                    format!("integer literal {s} does not fit in `int` (64-bit: -9223372036854775808 to 9223372036854775807)")
                })
            }
            Token::Float(f) => {
                self.advance();
                Ok(Expr::Float(f))
            }
            Token::ImaginaryFloat(f) => {
                self.advance();
                Ok(Expr::ImaginaryLit(f))
            }
            Token::Str(s) => {
                self.advance();
                Ok(Expr::Str(SharedText::from(s.as_str())))
            }
            // 不正なエスケープ（open_bugs.md の #26）。進めずに止まるので、エラーの位置は文字列の始まり（文面はエスケープの行と列を持つ）
            Token::InvalidStr(e) => Err(e),
            // `b"..."` は組み込みの `bytes([..])` の呼び出し（f-string の脱糖と同じ形・known_bugs.md の #18）
            Token::Bytes(bytes) => {
                // エラーは進める前に返す（位置がリテラルの始まりになる・文字列の `InvalidStr` と同じ）
                let bytes = bytes.map_err(|e| format!("invalid bytes literal: {e}"))?;
                self.advance();
                let items = bytes.into_iter().map(|b| crate::ast::SeqEntry::Item(Expr::Int(i64::from(b)))).collect();
                Ok(self.fstring_call("bytes", vec![Expr::List(items, Default::default())], &Span::unknown()))
            }
            Token::FStr(parts) => {
                let at = self.current_span();
                self.advance();
                Ok(self.desugar_fstring(parts, &at)?)
            }
            Token::True => {
                self.advance();
                Ok(Expr::Bool(true))
            }
            Token::False => {
                self.advance();
                Ok(Expr::Bool(false))
            }
            Token::None => {
                self.advance();
                Ok(Expr::None)
            }
            Token::Undefined => {
                self.advance();
                Ok(Expr::Undefined)
            }
            Token::Any => {
                let span = self.current_span();
                self.advance();
                Ok(Expr::Ident { name: "Any".to_string(), node_id: self.next_node_id(), konst: Default::default(), res: Resolution::Unresolved, span })
            }
            Token::Union => {
                let span = self.current_span();
                self.advance();
                Ok(Expr::Ident { name: "Union".to_string(), node_id: self.next_node_id(), konst: Default::default(), res: Resolution::Unresolved, span })
            }
            Token::Option => {
                let span = self.current_span();
                self.advance();
                Ok(Expr::Ident { name: "Option".to_string(), node_id: self.next_node_id(), konst: Default::default(), res: Resolution::Unresolved, span })
            }
            Token::Ident(name) if name == "dbg" => {
                self.advance();
                if *self.current() == Token::ColonColon {
                    self.advance(); // consume ::
                    let dbg_name = self.expect_ident()?;
                    Ok(Expr::DebugVar(dbg_name))
                } else {
                    Err("ParseError: 'dbg' is a reserved name for the debugger namespace (use dbg::varname)".to_string())
                }
            }
            Token::Ident(name) if name == "local" => {
                self.advance();
                if *self.current() == Token::ColonColon {
                    self.advance(); // consume ::
                    let var_name = self.expect_ident()?;
                    Ok(Expr::LocalVar(var_name))
                } else {
                    Err("ParseError: 'local' is reserved for the local namespace (use local::args)".to_string())
                }
            }
            Token::Ident(name) => {
                let span = self.current_span();
                self.advance();
                // 別名（alias）は式位置では保存済みの右辺 AST に置換する（純粋な構文置換）。
                // 後続の postfix（`(...)` / `[...]` / `.attr`）は展開後の式に適用される。
                match self.aliases.get(&name).map(|e| (*e.expr).clone()) {
                    Some(expanded) => Ok(expanded),
                    None => Ok(Expr::Ident { name, node_id: self.next_node_id(), konst: Default::default(), res: Resolution::Unresolved, span }),
                }
            }
            Token::SelfType => {
                if self.class_or_trait_depth == 0 {
                    return Err(
                        "ParseError: 'Self' can only be used inside class or trait definitions"
                            .to_string(),
                    );
                }
                let span = self.current_span();
                self.advance();
                Ok(Expr::Ident { name: "Self".to_string(), node_id: self.next_node_id(), konst: Default::default(), res: Resolution::Unresolved, span })
            }
            // `code:` — 中身を**パースせず**トークン列で持つ `Code` 値（メタ関数 1-1）。
            Token::Code => Ok(crate::ast::Expr::CodeBlock(self.parse_code_block()?)),
            Token::LParen => self.parse_paren_expr(),
            Token::LBracket => self.parse_list_literal(),
            Token::LBrace => self.parse_dict_or_set_literal(),
            // `if cond [->Type]: body [elif/else]` — if 式
            Token::If => {
                self.advance();
                let (branches, else_body, return_type) = self.parse_if_components()?;
                Ok(Expr::IfExpr {
                    branches,
                    else_body,
                    return_type,
                })
            }
            // `for target in iter [->Type]: body` — for 式
            Token::For => {
                self.advance();
                // ⚠ `for k, v in d.items() -> list[T]:` のように**多ターゲット**を許す
                //   （`Stmt::For` は元から対応していた。式側だけが単一名だった）。
                let mut_targets = self.eat_mut_marker();
                let first_tok = self.pos;
                let mut targets = vec![self.expect_ident()?];
                while *self.current() == Token::Comma {
                    self.advance();
                    targets.push(self.expect_ident()?);
                }
                self.eat(&Token::In)?;
                let iter = self.parse_expr()?;
                let return_type = self.parse_opt_return_type()?;
                self.eat(&Token::Colon)?;
                // ループ変数は本体のスコープの変数（本体を読む直前に控える・`note_loop_targets`）。
                self.note_loop_targets(first_tok, &targets);
                Ok(Expr::ForExpr {
                    targets,
                    mut_targets,
                    iter: Box::new(iter),
                    body: self.parse_block()?,
                    return_type,
                    comprehension: false,
                    elem_kind: Default::default(),
                })
            }
            // `while cond [->Type]: body` — while 式
            Token::While => {
                self.advance();
                let cond = self.parse_expr()?;
                let return_type = self.parse_opt_return_type()?;
                self.eat(&Token::Colon)?;
                Ok(Expr::WhileExpr {
                    cond: Box::new(cond),
                    body: self.parse_block()?,
                    return_type,
                })
            }
            // `match subject [->Type]: arms` — match 式
            Token::Match => {
                self.advance();
                let subject = self.parse_expr()?;
                let return_type = self.parse_opt_return_type()?;
                self.eat(&Token::Colon)?;
                self.eat(&Token::Newline)?;
                self.eat(&Token::Indent)?;
                let arms = self.parse_match_arms()?;
                Ok(Expr::MatchExpr {
                    subject: Box::new(subject),
                    arms,
                    return_type,
                })
            }
            // `block [->Type]: body` — ブロック式。block_return/block_yield で値を返す。
            Token::Block => {
                self.advance(); // `block` を消費
                let return_type = self.parse_opt_return_type()?;
                self.eat(&Token::Colon)?;
                Ok(Expr::Block {
                    stmts: self.parse_block()?,
                    return_type,
                })
            }
            // `<! !>` は `code:` ブロックの中でしか書けない（設計書 §1.4）。
            // ⚠ ここへ来たということは `code:` の外。`unexpected token: `<!`` だけだと
            // 「どこでなら書けるのか」が分からないので、置ける場所を名指しする。
            Token::SpliceOpen | Token::SpliceClose => Err(format!(
                "`{}` can only appear inside a `code:` block",
                self.current()
            )),
            // 行の継続の `\` の後に改行以外が来た（行末の空白・コメント・open_bugs.md の #28）。字句解析は直後が改行の `\` だけを読み飛ばす
            Token::Unknown('\\') => Err(
                "a `\\` continues the line only as the last character of the line (nothing may follow it, not even a space or a comment)"
                    .to_string(),
            ),
            tok => Err(format!("unexpected token: `{tok}`")),
        }
    }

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
    fn parse_seq_entry(&mut self) -> Result<SeqEntry, String> {
        if *self.current() == Token::Star {
            self.advance();
            return Ok(SeqEntry::Spread(self.parse_expr()?));
        }
        Ok(SeqEntry::Item(self.parse_expr()?))
    }

    fn parse_paren_expr(&mut self) -> Result<Expr, String> {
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
    fn parse_list_literal(&mut self) -> Result<Expr, String> {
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

    fn parse_dict_or_set_literal(&mut self) -> Result<Expr, String> {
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


/// f-string の置換フィールドの中身（`{` と `}` の間）を分けたもの（python_builtins_plan.md のタスク 3-4）。
struct FStringField<'a> {
    /// 式の文字（`=` / `!` / `:` の手前）。
    expr: &'a str,
    /// `{x = }` のとき出す文字（式・`=`・その後の空白。CPython の自己記述の式）。
    debug_text: Option<&'a str>,
    /// `!r` / `!s` / `!a` の文字。
    conversion: Option<char>,
    /// `:` の後ろ（書式指定。空もありうる）。
    spec: Option<&'a str>,
}

/// `b[at..]` が（空白を飛ばして）名前と `.` で始まるか（f-string の置換フィールドの `::` が trait 修飾アクセスか・#74）。
fn trait_access_follows(b: &[(usize, char)], at: usize) -> bool {
    let mut m = at;
    while m < b.len() && b[m].1.is_whitespace() {
        m += 1;
    }
    if !b.get(m).is_some_and(|&(_, c)| c.is_alphabetic() || c == '_') {
        return false;
    }
    while m < b.len() && (b[m].1.is_alphanumeric() || b[m].1 == '_') {
        m += 1;
    }
    while m < b.len() && b[m].1.is_whitespace() {
        m += 1;
    }
    b.get(m).is_some_and(|&(_, c)| c == '.')
}

/// 置換フィールドを `式[=][!変換][:書式指定]` に分ける。括弧の中と文字列の中の `!` / `:` / `=` は式の一部
/// （`d["a:b"]` / `x[1:2]` / `f(a=1)`）。`!=` / `==` / `<=` / `>=` は演算子。
fn split_fstring_field(src: &str) -> Result<FStringField<'_>, String> {
    let b: Vec<(usize, char)> = src.char_indices().collect();
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut k = 0;
    // 式の終わり（`!` / `:` / `=` の位置か末尾）と、後ろの部分の始まり。
    let mut expr_end = src.len();
    let mut debug_end = None;
    let mut tail = b.len();
    while k < b.len() {
        let (pos, c) = b[k];
        if let Some(q) = quote {
            if c == '\\' {
                k += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            k += 1;
            continue;
        }
        let next = b.get(k + 1).map(|x| x.1);
        match c {
            '\'' | '"' => quote = Some(c),
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '=' if depth == 0 && next == Some('=') => {
                k += 2;
                continue;
            }
            '=' if depth == 0 && !matches!(k.checked_sub(1).map(|p| b[p].1), Some('=' | '!' | '<' | '>')) => {
                // 自己記述の `=`: 後ろが空白だけで終わるか `!` / `:` が続くときだけ。
                let mut m = k + 1;
                while m < b.len() && b[m].1.is_whitespace() {
                    m += 1;
                }
                if m == b.len() || matches!(b[m].1, '!' | ':') {
                    expr_end = pos;
                    debug_end = Some(if m == b.len() { src.len() } else { b[m].0 });
                    tail = m;
                    break;
                }
            }
            '!' if depth == 0 && next != Some('=') => {
                expr_end = pos;
                tail = k;
                break;
            }
            // `x::T.n`（trait 修飾アクセス）の `::` は式の一部（open_bugs.md #74）。式の構文解析と同じく、`::` の後ろに
            // 名前と `.` が続くときだけ（空白は字句の間なので飛ばす）。書式指定は名前と `.` で始まれない（埋め字の後ろは
            // 揃えの字 `<` / `>` / `=` / `^`）ので、`{x::>10}`（埋め字 `:`）などとはぶつからない
            ':' if depth == 0 && next == Some(':') && trait_access_follows(&b, k + 2) => {
                k += 2;
                continue;
            }
            ':' if depth == 0 => {
                expr_end = pos;
                tail = k;
                break;
            }
            _ => {}
        }
        k += 1;
    }
    let mut conversion = None;
    let mut spec = None;
    let mut t = tail;
    if t < b.len() && b[t].1 == '!' {
        let Some(&(_, c)) = b.get(t + 1) else {
            return Err("f-string: missing conversion character".to_string());
        };
        conversion = Some(c);
        t += 2;
        if t < b.len() && b[t].1 != ':' {
            return Err("f-string: expecting '}'".to_string());
        }
    }
    if t < b.len() && b[t].1 == ':' {
        spec = Some(&src[b[t].0 + 1..]);
    }
    Ok(FStringField {
        expr: &src[..expr_end],
        debug_text: debug_end.map(|e| &src[..e]),
        conversion,
        spec,
    })
}

/// `int` に入らなかった整数リテラル（`Token::InvalidInt` の綴り）の値。`0x` / `0o` / `0b` も読む。読めなければ `None`。
fn int_literal_value(text: &str) -> Option<u128> {
    let digits = text.replace('_', "");
    let (radix, body) = match digits.get(..2) {
        Some("0x" | "0X") => (16, &digits[2..]),
        Some("0o" | "0O") => (8, &digits[2..]),
        Some("0b" | "0B") => (2, &digits[2..]),
        _ => (10, &digits[..]),
    };
    u128::from_str_radix(body, radix).ok()
}
