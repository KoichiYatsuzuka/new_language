// parser/dependent.rs — 制限付き依存型の構文（dependent_types_plan.md の D-4・D-5・D-11・D-12）。
//
//   値テンプレートの宣言  fn dot<|N: int|>(..) / class Quantity<|unit: str|>(Base): / trait Vector<|N: int|>:
//   値テンプレート        list[float]<|N + 1|> / Mat<|2, 3|> / dot<|3|>(a, b) / class V(Vector<|3|>):
//   前提条件              fn get(let i: int) {0 <= i} -> int:
//   タグ                  tag Sorted by is_sorted / sorted(xs) assume Sorted

use super::Parser;
use crate::ast::{CallArg, DepExpr, DepSig, Expr, Stmt, TemplateParam, ValueParam};
use crate::dep_syntax;
use crate::token::{Span, Token};

/// `^p.V<|3|>` の `.` の位置から、`<|` まで名前と型引数だけが続くか。値を与えられるのは宣言だけなので、`p` がモジュールだと分からない所
/// （`code:` の行の検査・`parser/fragment.rs`）でも、`p.V` は宣言の名前と読める。
pub(super) fn values_follow(p: &Parser) -> bool {
    let mut i = 0;
    while *p.peek_at(i) == Token::Dot && matches!(p.peek_at(i + 1), Token::Ident(_)) {
        i += 2;
    }
    let mut depth = 0usize;
    loop {
        match p.peek_at(i) {
            Token::LBracket => depth += 1,
            Token::RBracket if depth > 0 => depth -= 1,
            Token::ValueOpen if depth == 0 => return true,
            Token::Newline | Token::Eof => return false,
            _ if depth == 0 => return false,
            _ => {}
        }
        i += 1;
    }
}

/// `^V<|3|>`: メタ情報 `info`（`^V`）に、値テンプレートの値を与える式。値は展開のときに計算し、メタ情報の型と条件に入れる
/// （`interpreter/value/meta_instance.rs`）。`id`: ノードの番号を振る。
pub(super) fn given_values(info: Expr, values: Vec<Expr>, span: Span, mut id: impl FnMut() -> u32) -> Expr {
    let func = Expr::Attr {
        object: Box::new(info),
        attr: dep_syntax::GIVEN_VALUES.to_string(),
        span: span.clone(),
        attr_span: span.clone(),
        cache: Default::default(),
        node_id: id(),
    };
    let args = values.into_iter().map(CallArg::Positional).collect();
    Expr::Call { func: Box::new(func), args, span, cache: Default::default(), node_id: id() }
}

impl Parser {
    /// 値テンプレートの宣言 `<|N: int, unit: str|>`。無ければ空。
    pub(super) fn parse_value_params(&mut self) -> Result<Vec<ValueParam>, String> {
        if *self.current() != Token::ValueOpen {
            return Ok(Vec::new());
        }
        dep_syntax::note();
        self.advance();
        let mut out: Vec<ValueParam> = Vec::new();
        while *self.current() != Token::ValueClose {
            let span = self.current_span();
            let name = self.expect_ident()?;
            if out.iter().any(|p| p.name == name) {
                return Err(format!("the value template `{name}` is declared twice"));
            }
            if *self.current() != Token::Colon {
                return Err(format!("the value template `{name}` needs a type: write `<|{name}: int|>`"));
            }
            self.advance();
            let ty = self.parse_type_expr()?;
            out.push(ValueParam { name, ty, span });
            if *self.current() != Token::Comma {
                break;
            }
            self.advance();
        }
        self.eat(&Token::ValueClose)?;
        if out.is_empty() {
            return Err("`<||>` declares no value template".to_string());
        }
        Ok(out)
    }

    /// 前提条件 `{条件}`。無ければ `None`。
    fn parse_precondition(&mut self) -> Result<Option<Expr>, String> {
        if *self.current() != Token::LBrace {
            return Ok(None);
        }
        dep_syntax::note();
        self.advance();
        if *self.current() == Token::RBrace {
            return Err("the precondition `{}` is empty".to_string());
        }
        let cond = self.parse_expr()?;
        self.eat(&Token::RBrace)?;
        Ok(Some(cond))
    }

    /// 関数の値テンプレートの宣言と前提条件をまとめる。`values` は名前の後で読んだもの、前提条件は `)` の後の今の位置で読む。
    pub(super) fn parse_dep_sig(&mut self, values: Vec<ValueParam>) -> Result<Option<Box<DepSig>>, String> {
        let cond = self.parse_precondition()?;
        Ok(DepSig { values, cond, bases: Vec::new() }.boxed())
    }

    /// クラス・trait の値テンプレートと同じ名前の、型引数・メンバー・メソッドの仮引数を拒む。
    pub(super) fn reject_member_names(&mut self, values: &[ValueParam], types: &[TemplateParam], body: &[Stmt]) -> Result<(), String> {
        self.reject_same_names(values, types.iter().map(|t| ("a type parameter", t.name.as_str())))?;
        self.reject_same_names(values, body.iter().flat_map(member_names))
    }

    /// 値テンプレートと同じ名前の宣言を拒む（条件の中の `N` がどちらを指すか分からなくなる）。`others`: 種類と名前。エラーの位置は値テンプレートの宣言。
    pub(super) fn reject_same_names<'n>(&mut self, values: &[ValueParam], others: impl Iterator<Item = (&'static str, &'n str)>) -> Result<(), String> {
        if values.is_empty() {
            return Ok(());
        }
        for (what, name) in others {
            if let Some(v) = values.iter().find(|v| v.name == name) {
                let declared = |t: &crate::token::Spanned| (t.span.line, t.span.col) == (v.span.line, v.span.col);
                self.pos = self.tokens[..self.pos].iter().rposition(declared).unwrap_or(self.pos);
                return Err(format!("the value template `{name}` has the same name as {what}"));
            }
        }
        Ok(())
    }

    /// `gen` は値テンプレートも前提条件も取れない（呼び出しの時点では本体が走らず、本体が前提にできることが決まっていない）。
    pub(super) fn reject_dep_sig(&self, what: &str) -> Result<(), String> {
        match self.current() {
            Token::ValueOpen => Err(format!("{what} cannot take value templates `<|..|>`")),
            Token::LBrace => Err(format!("{what} cannot have a precondition `{{..}}`")),
            _ => Ok(()),
        }
    }

    /// 値テンプレート `<|N + 1, 3|>`（`<|` の位置で呼ぶ）。
    pub(super) fn parse_value_args(&mut self) -> Result<Vec<Expr>, String> {
        dep_syntax::note();
        self.eat(&Token::ValueOpen)?;
        let mut out = Vec::new();
        while *self.current() != Token::ValueClose {
            out.push(self.parse_expr()?);
            if *self.current() != Token::Comma {
                break;
            }
            self.advance();
        }
        self.eat(&Token::ValueClose)?;
        if out.is_empty() {
            return Err("`<||>` has no value template".to_string());
        }
        Ok(out)
    }

    /// 型の後の値テンプレートを型の文字列に足す（`list[float]` → `list[float]<|N + 1|>`）。
    pub(super) fn with_value_args(&mut self, ty: String) -> Result<String, String> {
        if *self.current() != Token::ValueOpen {
            return Ok(ty);
        }
        let head = ty.split('[').next().unwrap_or_default();
        if matches!(head, "Union" | "Option" | "Intersection" | "function" | "None" | "Any" | "type") {
            return Err(format!("`{ty}` cannot take value templates `<|..|>` (only a list type or a class can)"));
        }
        let (_, text) = self.parse_named_values()?;
        Ok(format!("{ty}<|{text}|>"))
    }

    /// 型の値テンプレートの式と、その綴り。綴れない式（ラムダ式など）はエラー。
    fn parse_named_values(&mut self) -> Result<(Vec<Expr>, String), String> {
        let values = self.parse_value_args()?;
        let text = dep_syntax::values_text(&values, false)
            .ok_or("this expression cannot be written as a value template; bind it with `let` first and write the name")?;
        Ok((values, text))
    }

    /// 基底の値テンプレート `class V(Vector<|3|>)`。無ければ空。
    pub(super) fn parse_base_values(&mut self) -> Result<Vec<Expr>, String> {
        match self.current() {
            Token::ValueOpen => Ok(self.parse_named_values()?.0),
            _ => Ok(Vec::new()),
        }
    }

    /// 呼び先の値テンプレート: `dot<|3|>(..)`。
    pub(super) fn parse_value_args_suffix(&mut self, base: Expr) -> Result<Expr, String> {
        let values = self.parse_value_args()?;
        if *self.current() != Token::LParen {
            return Err("value templates `<|..|>` on an expression must be followed by a call `(..)`".to_string());
        }
        Ok(Expr::Dep(Box::new(DepExpr::ValueArgs { base, values })))
    }

    /// `x assume Sorted`。`assume` は予約語ではない（続きが名前のときだけ。以前は構文エラーだった並び）。
    pub(super) fn parse_assume_suffix(&mut self, mut value: Expr) -> Result<Expr, String> {
        while matches!(self.current(), Token::Ident(n) if n == "assume") && matches!(self.peek1(), Token::Ident(_)) {
            dep_syntax::note();
            let span = self.current_span();
            self.advance();
            let tag = self.parse_type_expr()?;
            value = Expr::Dep(Box::new(DepExpr::Assume { value, tag, span }));
        }
        Ok(value)
    }

    /// `tag 名前 by 述語` の始まりか。`tag` も `by` も予約語ではない（以前は構文エラーだった並び）。
    pub(super) fn at_tag_def(&self) -> bool {
        matches!(self.current(), Token::Ident(n) if n == "tag") && matches!(self.peek1(), Token::Ident(_))
    }

    /// `tag Sorted by is_sorted`
    pub(super) fn parse_tag_def(&mut self) -> Result<Stmt, String> {
        dep_syntax::note();
        let span = self.current_span();
        self.advance();
        if self.block_depth > 0 {
            return Err("a `tag` must be defined at the top level of a module".to_string());
        }
        let name = self.expect_ident()?;
        let decl_h = self.note_def(&name, crate::parser::editor_hooks::EditorKind::Tag);
        if !matches!(self.current(), Token::Ident(n) if n == "by") {
            return Err(format!("`tag {name}` needs the function that tests it: write `tag {name} by is_valid`"));
        }
        self.advance();
        let by = self.expect_ident()?;
        self.note_signature(decl_h, &format!("tag {name} by {by}"));
        Ok(Stmt::TagDef { name, by, span })
    }
}

/// クラスの本体の 1 文が宣言する名前（フィールド・メソッドと、メソッドの値テンプレート・仮引数）。
pub(crate) fn member_names(s: &Stmt) -> Vec<(&'static str, &str)> {
    match s {
        Stmt::Field { name, .. } => vec![("a field", name.as_str())],
        Stmt::FnDef { name, params, dep, .. } => {
            let mut out = vec![("a method", name.as_str())];
            out.extend(dep.iter().flat_map(|d| &d.values).map(|v| ("a value template of a method", v.name.as_str())));
            out.extend(params.iter().map(|p| ("a parameter of a method", p.name.as_str())));
            out
        }
        Stmt::GenDef { name, params, .. } => {
            let mut out = vec![("a method", name.as_str())];
            out.extend(params.iter().map(|p| ("a parameter of a method", p.name.as_str())));
            out
        }
        _ => Vec::new(),
    }
}
