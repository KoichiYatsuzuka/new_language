// stmts/assignment.rs — 識別子始まりの文・代入・イベント文・複合代入の解析。

use {
    crate::parser::Parser,
    crate::ast::{BinOp, Expr, Stmt},
    crate::token::{Span, Token},
};
use super::*;

impl Parser {
    /// 識別子で始まる文をパースする。
    ///
    /// 先読み1トークンによって以下の4パターンに分岐する:
    /// - `name =`  → 変数への代入（`Stmt::Assign`）
    /// - `name +=` 等 → 変数への複合代入（`Stmt::CompoundAssign`）
    /// - `expr =`（属性アクセス等） → 属性代入（`Stmt::AttrAssign`）
    /// - `expr +=` 等（属性アクセス等） → 属性複合代入（`Stmt::AttrCompoundAssign`）
    /// - それ以外 → 式文（`Stmt::Expr`）
    ///
    /// # エラー
    /// `new_type` で宣言された名前への代入・複合代入はパースエラーとなる。
    /// 式または右辺のパースに失敗した場合もエラーを返す。
    pub(crate) fn parse_ident_stmt(&mut self) -> Result<Stmt, String> {
        // 先頭の識別子が別名（alias）なら、式として展開してから代入等を判定する。
        // これにより lvalue 透過性が保たれる（例: `item = 5` → `data_dict["k"] = 5`）。
        // ただし `name <- async` の非同期代入は別名対象にしない。
        let leading_alias = matches!(self.current(), Token::Ident(n) if self.aliases.contains_key(n))
            && *self.peek1() != Token::LeftArrow;
        if leading_alias {
            let span = self.current_span();
            let expr = self.parse_expr()?;
            return self.finish_expr_stmt(expr, span);
        }
        match self.peek1().clone() {
            // `target <- async [->Type]: body` — 非同期タスクを AsyncManager に追加する
            Token::LeftArrow => {
                let target = self.expect_ident()?;
                self.advance(); // `<-` を消費
                self.eat(&Token::Async)?;
                let return_type = self.parse_opt_return_type()?;
                self.eat(&Token::Colon)?;
                let stmts = self.parse_block()?;
                Ok(Stmt::AsyncAssign {
                    target,
                    return_type,
                    stmts,
                })
            }
            // 次のトークンが `=` なら変数への単純代入
            Token::Eq => {
                let span = self.current_span();
                let name = self.expect_ident()?;
                // new_type 名への再代入はパースエラー
                if self.known_new_types.contains(&name) {
                    return Err(format!(
                        "ParseError: cannot reassign new_type `{name}` — new_type bindings are const"
                    ));
                }
                self.advance(); // `=` を消費
                Ok(Stmt::Assign {
                    name,
                    value: self.parse_expr()?,
                    span,
                    slot: Default::default(),
                })
            }
            tok => {
                if let Some(op) = token_to_compound_op(&tok) {
                    // 次のトークンが複合代入演算子なら変数への複合代入
                    self.parse_compound(op)
                } else {
                    // 式文・属性代入・属性複合代入の判定
                    // まず式全体をパースしてから後続トークンで分岐する
                    let expr = self.parse_expr()?;
                    self.finish_expr_stmt(expr, Span::unknown())
                }
            }
        }
    }

    /// `Self` で始まる文: `Self.total += 1` / `Self.items[0] = v` / `Self.log(..)`。`Self` そのものへの代入はエラー。
    ///
    /// ⚠ 以前は `Self` で始まる代入が「文の後ろに改行が要る」という見当違いのエラーだった（open_bugs.md の #80）
    pub(crate) fn parse_self_type_stmt(&mut self) -> Result<Stmt, String> {
        let expr = self.parse_expr()?;
        if matches!(expr, Expr::Ident { .. }) && (*self.current() == Token::Eq || token_to_compound_op(self.current()).is_some()) {
            return Err("cannot assign to 'Self'".to_string());
        }
        self.finish_expr_stmt(expr, Span::unknown())
    }

    /// 既にパース済みの先頭式 `expr` の後続トークンを見て、代入・複合代入・
    /// イベント文・式文のいずれかへ確定する。
    ///
    /// 属性アクセス・添字・別名展開後の式など、単純変数名でない代入対象を
    /// `AttrAssign` / `AttrCompoundAssign` として扱うための共通処理。
    ///
    /// # 引数
    /// - `expr` — 文の先頭でパース済みの式（代入対象になり得る）
    /// - `span` — イベント文で用いる位置情報
    fn finish_expr_stmt(&mut self, expr: Expr, span: Span) -> Result<Stmt, String> {
        let cur = self.current().clone();
        if cur == Token::Eq {
            // `expr = 値` — 属性/添字代入（self.x = v, d["k"] = v など）
            self.advance();
            Ok(Stmt::AttrAssign {
                target: expr,
                value: self.parse_expr()?,
                span: span.clone(),
            })
        } else if let Some(op) = token_to_compound_op(&cur) {
            // `expr += 値` など — 属性/添字複合代入
            self.advance();
            Ok(Stmt::AttrCompoundAssign {
                target: expr,
                op,
                value: self.parse_expr()?,
                span: span.clone(),
            })
        } else if matches!(self.current(), Token::On | Token::Once | Token::Off) {
            // イベントハンドラ文（on/once/off）
            self.try_parse_event_stmt(expr, span)?
                .ok_or_else(|| "internal: expected event stmt".to_string())
        } else {
            // 代入でなければ式文として返す
            Ok(Stmt::Expr(expr, crate::token::Span::unknown())) // 位置は `attach_position` が埋める
        }
    }

    /// 式 `lhs` の後に `on`/`once`/`off` キーワードが続く場合、イベントハンドラ文を返す。
    /// 続かない場合は `None` を返す（呼び出し元が通常の式文として処理する）。
    ///
    /// 構文:
    /// - `source on [async] handler`   → `Stmt::EventSubscribe { is_once: false, is_async: ? }`
    /// - `source once [async] handler` → `Stmt::EventSubscribe { is_once: true,  is_async: ? }`
    /// - `source off handler`          → `Stmt::EventUnsubscribe`
    pub(crate) fn try_parse_event_stmt(
        &mut self,
        source: Expr,
        span: Span,
    ) -> Result<Option<Stmt>, String> {
        match self.current().clone() {
            Token::On | Token::Once => {
                let is_once = *self.current() == Token::Once;
                self.advance(); // consume `on` or `once`
                let is_async = if *self.current() == Token::Async {
                    self.advance(); // consume `async`
                    true
                } else {
                    false
                };
                let handler = self.parse_expr()?;
                Ok(Some(Stmt::EventSubscribe {
                    source,
                    handler,
                    is_once,
                    is_async,
                    span,
                }))
            }
            Token::Off => {
                self.advance(); // consume `off`
                let handler = self.parse_expr()?;
                Ok(Some(Stmt::EventUnsubscribe {
                    source,
                    handler,
                    span,
                }))
            }
            _ => Ok(None),
        }
    }

    /// 変数への複合代入文（`x += expr` 等）をパースして `Stmt::CompoundAssign` を返す。
    ///
    /// # 引数
    /// - `op`: 複合代入に対応する二項演算子（`token_to_compound_op` で変換済み）
    ///
    /// # 戻り値
    /// `Stmt::CompoundAssign { name, op, value, span }`
    ///
    /// # エラー
    /// `new_type` で宣言された名前への複合代入はパースエラー。
    /// 右辺の式のパースに失敗した場合もエラーを返す。
    pub(crate) fn parse_compound(&mut self, op: BinOp) -> Result<Stmt, String> {
        let span = self.current_span(); // 変数識別子の位置情報
        let name = self.expect_ident()?;
        // new_type 名への再代入はパースエラー
        if self.known_new_types.contains(&name) {
            return Err(format!(
                "ParseError: cannot reassign new_type `{name}` — new_type bindings are const"
            ));
        }
        self.advance(); // 複合代入演算子トークンを消費
        let node_id = self.next_node_id();
        Ok(Stmt::CompoundAssign {
            name,
            op,
            value: self.parse_expr()?,
            span,
            slot: Default::default(),
            node_id,
        })
    }

}
