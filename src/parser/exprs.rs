// exprs.rs — expression parsing (precedence chain, literals, subscript, f-strings).

use super::Parser;
use crate::ast::{BinOp, CallArg, Expr, UnaryOp, Resolution};
use crate::token::{Span, Token};
use crate::shared_text::SharedText;

mod fstring;
mod literals;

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
        let left = self.parse_assume_suffix(left)?;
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
                    let trait_name = self.parse_trait_path()?;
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
                // `dot<|3|>(..)`: 値テンプレート（依存型）
                Token::ValueOpen => expr = self.parse_value_args_suffix(expr)?,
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
        let info = Expr::MetaInfo(Box::new(target));
        if *self.current() != Token::ValueOpen {
            return Ok(info);
        }
        let span = self.current_span();
        let values = self.parse_value_args()?;
        Ok(super::dependent::given_values(info, values, span, || self.next_node_id()))
    }

    /// `expr[型, ...]` を**必ず** `Expr::TemplateInstantiate` として読む（`^Box[int]` 用・タスク 2-8）。
    fn parse_type_arg_suffix(&mut self, expr: Expr) -> Result<Expr, String> {
        let type_args = self.parse_type_args()?;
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
        // import したモジュールのテンプレート（`m.Stack[int].empty()`・`from m import Stack`）も同じ（open_bugs.md の #81）。
        // テンプレートのメソッド（`c.conv[int](1)`・open_bugs.md #36）も同じ。
        let base_is_template = self.base_is_template(&expr) || self.base_is_template_method(&expr);
        // ⚠ `]` の後が `(` でも、中が型として読めないか、左が変数なら添字の呼び出し（`fs[0]()`・`fs[i]()`・open_bugs.md #84・
        //   `subscript_call.rs`）。
        if base_is_template
            || (self.is_template_instantiation()
                && !self.bracket_holds_non_type()
                && !self.bracket_starts_with_variable()
                && !self.base_is_variable(&expr))
        {
            // テンプレート呼び出し: 型引数リストをパース
            self.parse_type_arg_suffix(expr)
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

    /// 型のキーワード・`Self` を名前の式として読む。
    fn keyword_name_expr(&mut self, name: &str) -> Expr {
        let span = self.current_span();
        self.advance();
        Expr::Ident {
            name: name.to_string(),
            node_id: self.next_node_id(),
            konst: Default::default(),
            res: Resolution::Unresolved,
            span,
        }
    }

    /// 本体を持つ式（`if` / `for` / `while` / `match` / `block`）を読む。[`Self::parse_primary`] がそのトークンで呼ぶ。
    fn parse_compound_expr(&mut self) -> Result<Expr, String> {
        match self.current() {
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
                let head = self.parse_for_head()?;
                Ok(Expr::ForExpr {
                    targets: head.targets,
                    mut_targets: head.mut_targets,
                    iter: Box::new(head.iter),
                    body: self.parse_block()?,
                    return_type: head.return_type,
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
            other => unreachable!("parse_primary passes only if / for / while / match / block here: {other:?}"),
        }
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
            Token::InvalidFloat(s) => Err(format!("invalid float literal '{s}' (no digits in the exponent)")),
            Token::ImaginaryFloat(f) => {
                self.advance();
                Ok(Expr::ImaginaryLit(f))
            }
            Token::Str(s) => {
                self.advance();
                Ok(Expr::Str(SharedText::from(s.as_str())))
            }
            // 閉じていない文字列（open_bugs.md の #19・2026-12-23）か、不正なエスケープ（open_bugs.md の #26・2026-12-04）。進めずに止まるので、エラーの位置は
            // 文字列の始まり（エスケープの文面はその行と列を持つ）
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
            Token::Any => Ok(self.keyword_name_expr("Any")),
            Token::Union => Ok(self.keyword_name_expr("Union")),
            Token::Option => Ok(self.keyword_name_expr("Option")),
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
                if !self.self_value {
                    return Err("'Self' can be used as a value only in the body of a method; \
                         write the class name here"
                        .to_string());
                }
                Ok(self.keyword_name_expr("Self"))
            }
            // `code:` — 中身を**パースせず**トークン列で持つ `Code` 値（メタ関数 1-1）。
            Token::Code => Ok(crate::ast::Expr::CodeBlock(self.parse_code_block()?)),
            Token::LParen => self.parse_paren_expr(),
            Token::LBracket => self.parse_list_literal(),
            Token::LBrace => self.parse_dict_or_set_literal(),
            Token::If | Token::For | Token::While | Token::Match | Token::Block => self.parse_compound_expr(),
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
