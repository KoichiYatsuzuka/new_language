// parser/subscript_call.rs — `x[..](..)` をテンプレートの呼び出しと添字の呼び出しのどちらで読むか（open_bugs.md #84）。
//
// `f[T](..)` はテンプレートの具体化の呼び出し、`fs[0](..)` はリストの要素の呼び出し（CPython と同じ）。どちらも `]` の直後が
// `(` なので、先読み（`is_template_instantiation`）だけでは分からない。以前は全部テンプレートの呼び出しとして読み、`fs[0]()` は
// `ParseError: expected type name`、`fs[i]()` は実行時に `TemplateError: expression is not a template` で止まっていた。
//
// ⇒ 次のどちらかなら添字として読む:
//   1. `[..]` の中が型として読めない（数・文字列の値・演算子・`(`・スライスの `:` がある）: `fs[0]()` / `fs[i + 1]()` / `d["k"]()`
//   2. `[` の左が変数（このファイルで `let` / `mut` / `const` / `for` / `except .. as` / 仮引数として束縛する名前）か、変数から
//      始まる属性（`self.handlers[k]()`）か、クラスのメンバー（`C.reg[k]()`・`m.C.reg[k]()`）か、名前でない式
//      （`make()[i]()`）: `fs[i]()`。`import` したモジュールの変数（`m.table[k]()`）と外部言語のモジュールの名前も変数とみる
//   3. `[..]` の中の項が、変数の名前から始まる（`C.reg[k]()`。型の綴りは変数から始まらない）
// ⚠ テンプレートは名前で書く（`Box[int]` / `m.Box[int]`・`template_base_name`）。変数・`self`・クラスのメンバー・呼び出しの結果が
//   テンプレートのことは、次の 2 つのほかには無い（大域の名前を内側で同じ名前の変数で隠すのは静的なエラー）ので、2 と 3 で意味の変わる
//   正しいプログラムは無い。どちらも 1 と 3 に当たらないときだけ、具体化と読む（open_bugs.md #36）:
//   - テンプレートのメソッド（`c.conv[int](1)`・[`Parser::base_is_template_method`]）
//   - 関数の中のテンプレートの `fn`（別の関数の中の変数と同じ名前でありうる・[`Parser::base_is_template`]）
// ⚠ 以前は 2 のクラスのメンバーとモジュールの変数、3 を見ておらず、`C.reg[k](3)` が型検査を通って実行時に
//   `TemplateError: expression is not a template` で止まっていた（open_bugs.md #149）。
// ⚠ 変数の名前はトークンの走査で集める（[`Parser::scan_variable_names`]・`scan_template_names` と同じ考え）。宣言より前に書いた
//   使い方（関数の本体から後の大域を読む）も見える。テンプレート・関数・クラス・import が束縛する名前は除く（迷ったら従来どおり
//   テンプレートの呼び出し）。REPL は前のブロックの変数を足す（[`Parser::add_known_variables`]）。

use std::collections::HashSet;

use crate::ast::{Expr, Stmt};
use crate::decl_names::{each_declared_name, DeclOrigin};
use crate::token::{Spanned, Token};

use super::Parser;

impl Parser {
    /// トークン列から、変数として束縛する名前を集める（テンプレート・関数・クラス・import が束縛する名前は除く）。
    ///
    /// 拾う形: `let` / `mut` / `const` の直後の名前（宣言・組の宣言・`let` / `mut` の仮引数・`for mut`・`except .. as mut`）、
    /// `for` と `in` の間の名前、`except .. as` の名前、関数の仮引数（`(` の直下の `名前:` / `self`）、`名前 :=`。
    /// 2 つ目は、変数としても、除くものとしても束縛する名前（関数の中の `fn at[T]` と、別の関数の変数 `at` など）。
    pub(super) fn scan_variable_names(tokens: &[Spanned]) -> (HashSet<String>, HashSet<String>) {
        let tok = |i: usize| tokens.get(i).map(|t| &t.token);
        let mut vars: HashSet<String> = HashSet::new();
        let mut not_vars: HashSet<String> = HashSet::new();
        vars.insert("self".to_string());
        let mut i = 0;
        while i < tokens.len() {
            match &tokens[i].token {
                Token::Let | Token::Mut | Token::Const => {
                    if let Some(Token::Ident(n)) = tok(i + 1) {
                        vars.insert(n.clone());
                    }
                }
                Token::Ident(n) if matches!(tok(i + 1), Some(Token::ColonEq)) => {
                    vars.insert(n.clone());
                }
                // `for a, (b, c) in ..`（文・式・内包表記）
                Token::For => {
                    let mut j = i + 1;
                    while let Some(t) = tok(j) {
                        match t {
                            Token::Ident(n) => {
                                vars.insert(n.clone());
                            }
                            Token::Mut | Token::Let | Token::Comma | Token::LParen | Token::RParen => {}
                            _ => break,
                        }
                        j += 1;
                    }
                }
                // `except E as e:` / `except E as mut e:`
                Token::Except => {
                    let mut j = i + 1;
                    while let Some(t) = tok(j) {
                        match t {
                            Token::As => {
                                let k = if matches!(tok(j + 1), Some(Token::Mut)) { j + 2 } else { j + 1 };
                                if let Some(Token::Ident(n)) = tok(k) {
                                    vars.insert(n.clone());
                                }
                                break;
                            }
                            Token::Colon | Token::Newline | Token::Eof => break,
                            _ => {}
                        }
                        j += 1;
                    }
                }
                // `fn name[..](params)`・`meta name(params)`: 名前は変数でない。`(` の直下の `名前:` / `名前,` / `名前)` は仮引数
                word if matches!(word, Token::Fn | Token::Gen) || super::meta_def_at(tokens, i) => {
                    if let Some(Token::Ident(n)) = tok(i + 1) {
                        not_vars.insert(n.clone());
                    }
                    let mut j = i + 2;
                    if matches!(tok(j), Some(Token::LBracket)) {
                        let mut depth = 0usize;
                        while let Some(t) = tok(j) {
                            match t {
                                Token::LBracket => depth += 1,
                                Token::RBracket => {
                                    depth -= 1;
                                    if depth == 0 {
                                        j += 1;
                                        break;
                                    }
                                }
                                Token::Eof => break,
                                _ => {}
                            }
                            j += 1;
                        }
                    }
                    if matches!(tok(j), Some(Token::LParen)) {
                        let mut depth = 0usize;
                        let mut at_param_start = true;
                        while let Some(t) = tok(j) {
                            match t {
                                Token::LParen | Token::LBracket | Token::LBrace => {
                                    depth += 1;
                                    if depth == 1 {
                                        at_param_start = true;
                                    }
                                }
                                Token::RParen | Token::RBracket | Token::RBrace => {
                                    depth = depth.saturating_sub(1);
                                    if depth == 0 {
                                        break;
                                    }
                                }
                                Token::Comma if depth == 1 => at_param_start = true,
                                Token::Let | Token::Mut | Token::Star | Token::StarStar if depth == 1 => {}
                                Token::Ident(n) if depth == 1 && at_param_start => {
                                    vars.insert(n.clone());
                                    at_param_start = false;
                                }
                                Token::Eof => break,
                                _ if depth == 1 => at_param_start = false,
                                _ => {}
                            }
                            j += 1;
                        }
                    }
                }
                Token::Class | Token::Trait | Token::Protocol | Token::Enum | Token::NewType | Token::Alias => {
                    if let Some(Token::Ident(n)) = tok(i + 1) {
                        not_vars.insert(n.clone());
                    }
                }
                // `import ..` / `from .. import ..` の行の名前は全部除く（束縛名・別名・モジュールの経路）
                Token::Import | Token::From => {
                    let mut j = i + 1;
                    while let Some(t) = tok(j) {
                        match t {
                            Token::Ident(n) => {
                                not_vars.insert(n.clone());
                            }
                            Token::Newline | Token::Eof => break,
                            _ => {}
                        }
                        j += 1;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        vars.into_iter().partition(|n| !not_vars.contains(n))
    }

    /// トークン列から、クラス・trait・protocol の本体のテンプレートのメソッド（`fn conv[T](..)`）の名前を集める。
    pub(super) fn scan_template_methods(tokens: &[Spanned]) -> HashSet<String> {
        let mut out = HashSet::new();
        // 今いるブロックが、クラスなどの本体か（外側から）と、次のブロックがそうか。`quote code:` の本体はクラスの本体に置きうる
        let mut blocks: Vec<bool> = Vec::new();
        let mut next = false;
        for (i, t) in tokens.iter().enumerate() {
            match &t.token {
                Token::Class | Token::Trait | Token::Protocol | Token::Quote => next = true,
                Token::Indent => blocks.push(std::mem::take(&mut next)),
                Token::Dedent => {
                    blocks.pop();
                }
                Token::Fn | Token::Gen if blocks.last() == Some(&true) => {
                    // `fn __cast__[int](self)` の `[..]` は変換先の型
                    if let (Some(Token::Ident(n)), Some(Token::LBracket)) = (tokens.get(i + 1).map(|t| &t.token), tokens.get(i + 2).map(|t| &t.token)) {
                        if n != "__cast__" {
                            out.insert(n.clone());
                        }
                    }
                }
                _ => {}
            }
        }
        out
    }

    /// トークン列から、宣言するクラス・trait・`enum` などの名前を集める（`C.reg[k]()` の `C`・メンバーはテンプレートでない）。
    pub(super) fn scan_class_names(tokens: &[Spanned]) -> HashSet<String> {
        let mut out = HashSet::new();
        for w in tokens.windows(2) {
            if let (
                Token::Class | Token::Trait | Token::Protocol | Token::Enum | Token::NewType,
                Token::Ident(n),
            ) = (&w[0].token, &w[1].token)
            {
                out.insert(n.clone());
            }
        }
        out
    }

    /// 最上位の `import` 文 `st` が束縛した名前を控える: テンプレート・変数・クラス。
    pub(crate) fn note_imported_names(&mut self, st: &Stmt) {
        self.note_imported_templates(st);
        let (lang, body) = match st {
            Stmt::Import { lang, body, .. } | Stmt::FromImport { lang, body, .. } => (lang, body),
            _ => return,
        };
        if !crate::module_path::is_arrow_source_lang(lang) {
            // 外部言語のモジュールにテンプレートは無い（`template_imports::arrow_import`）。束縛した名前から始まる式は全部値
            each_declared_name(st, &mut |n, _, _| {
                self.known_variables.insert(n.to_string());
            });
            return;
        }
        // 値はどのモジュールのクラスのものでもありうるので、読み込んだモジュールの全部
        crate::nested_templates::note_method_names(std::slice::from_ref(st), &mut self.template_methods);
        // モジュールの名前 → このファイルでの綴り（束縛しなければ空）
        let prefix = match st {
            Stmt::Import { module, bind: Some(b), .. } => {
                // `import a.b` は `a` を束縛し、モジュールの名前は `a.b.x`
                let below = module.iter().skip(b.module.len()).map(String::as_str);
                Some(std::iter::once(b.name.as_str()).chain(below).collect::<Vec<_>>().join("."))
            }
            _ => None,
        };
        let spellings = |n: &str| -> Vec<String> {
            match (st, &prefix) {
                (Stmt::FromImport { names, .. }, _) => names
                    .iter()
                    .filter(|(orig, _)| orig == n)
                    .map(|(orig, alias)| alias.as_ref().unwrap_or(orig).clone())
                    .collect(),
                (_, Some(p)) => vec![format!("{p}.{n}")],
                (_, None) => Vec::new(),
            }
        };
        for d in body {
            each_declared_name(d, &mut |n, origin, _| {
                use DeclOrigin::*;
                match origin {
                    Let | Mut | Static | TupleLet | TupleMut => self.known_variables.extend(spellings(n)),
                    Class | Trait | Protocol | Enum | NewType => self.known_classes.extend(spellings(n)),
                    // 関数は添字を取れない。再エクスポートは、宣言の種類がここでは分からない（モジュールの doc の 3 で読む）
                    Fn | Gen | Import | FromImport => {}
                }
            });
        }
    }

    /// `import` 文 `st`（と、パーサがその前に置く連鎖の `import` 文）が束縛したテンプレートの名前を控える。
    ///
    /// `import core as c` なら `c.Box`、`from core import Box as B` なら `B`。以前はこのファイルの宣言だけを控えていたので、
    /// `c.Box[int].of(3)` / `B[int].of(3)` が添字になり、実行時に `'template' object is not subscriptable` で落ちていた
    /// （open_bugs.md の #81）。
    pub(crate) fn note_imported_templates(&mut self, st: &Stmt) {
        for st in self.pending_stmts.iter().chain(std::iter::once(st)) {
            self.meta_modules.note(st);
            for b in self.imported_templates.note(st) {
                match b.home {
                    Some(home) => self.imported_traits.note(b.spelled, home),
                    None => {
                        self.known_templates.insert(b.spelled);
                    }
                }
            }
        }
    }

    /// REPL の前のブロックの文が宣言・`import` したテンプレートとクラス、利用者の `reflect` を足す（このブロックのトークンには無い）。
    #[allow(dead_code)] // エディタ用 wasm は REPL を持たない
    pub fn add_known_templates(&mut self, previous: &[Stmt]) {
        crate::nested_templates::note_method_names(previous, &mut self.template_methods);
        for st in previous {
            self.known_templates.extend(crate::template_imports::template_decl_name(st).map(str::to_string));
            self.note_imported_names(st);
            // 前のブロックの trait を継げるように（本体は展開した後のもの）
            if let Stmt::TraitDef { name, template_params, body, .. } = st {
                self.known_traits.insert(name.clone(), super::classes::trait_info_from_body(template_params, body, false));
            }
            each_declared_name(st, &mut |n, origin, _| {
                use DeclOrigin::*;
                if n == crate::token::REFLECT {
                    self.set_own_reflect();
                }
                match origin {
                    Class | Trait | Protocol | Enum | NewType => {
                        self.known_classes.insert(n.to_string());
                        self.imported_traits.hide(n);
                    }
                    // 変数は [`Self::add_known_variables`]、`import` はすぐ上
                    Let | Mut | Static | TupleLet | TupleMut | Fn | Gen | Import | FromImport => {}
                }
            });
        }
    }

    /// `[` の左の式 `base` が、テンプレートの名前（`Box`・`c.Box`・`pkg.sub.Box`）か。
    pub(super) fn base_is_template(&self, base: &Expr) -> bool {
        match base {
            Expr::Ident { name, .. } => {
                self.known_templates.contains(name)
                    // 関数の中のテンプレートの名前は、別の関数の中の変数の名前でもありうる
                    && (!self.ambiguous_names.contains(name) || self.bracket_reads_as_types())
            }
            Expr::Attr { .. } => base.dotted_path().is_some_and(|p| self.known_templates.contains(&p)),
            _ => false,
        }
    }

    /// `[` の左の式 `base` がテンプレートのメソッド（`c.conv`・`self::Named.conv`）で、`[..]` が型引数と読めるか。
    pub(super) fn base_is_template_method(&self, base: &Expr) -> bool {
        matches!(base, Expr::Attr { attr, .. } | Expr::TraitAccess { attr, .. } if self.template_methods.contains(attr)) && self.bracket_reads_as_types()
    }

    /// 今の `[` の中が型引数と読めるか（モジュールの doc の 1 と 3 のどちらでもない）。
    fn bracket_reads_as_types(&self) -> bool {
        !self.bracket_holds_non_type() && !self.bracket_starts_with_variable()
    }

    /// REPL の前のブロックが束縛した変数の名前を足す（このブロックのトークンには無い・[`Self::scan_variable_names`]）。
    pub fn add_known_variables(&mut self, names: impl IntoIterator<Item = String>) {
        for n in names {
            if !self.known_templates.contains(&n) {
                self.known_variables.insert(n);
            }
        }
    }

    /// 今の `[`（`self.pos`）から対の `]` までに、型には書けないトークンがあるか（あれば添字・モジュールの doc の 1）。
    ///
    /// 型に書けるのは名前・型のキーワード・`[ ] , . -> ...`・`function{let x: T}` の `{ } :`・`let` / `mut` だけ。
    pub(super) fn bracket_holds_non_type(&self) -> bool {
        let mut i = self.pos + 1;
        let mut depth = 1usize;
        let mut braces = 0usize;
        while let Some(t) = self.tokens.get(i).map(|s| &s.token) {
            match t {
                Token::LBracket => depth += 1,
                Token::RBracket => {
                    depth -= 1;
                    if depth == 0 {
                        return false;
                    }
                }
                Token::LBrace => braces += 1,
                Token::RBrace => braces = braces.saturating_sub(1),
                Token::Colon if braces > 0 => {}
                Token::Int(_)
                | Token::Float(_)
                | Token::ImaginaryFloat(_)
                | Token::Str(_)
                | Token::Bytes(_)
                | Token::FStr(_)
                | Token::True
                | Token::False
                | Token::Plus
                | Token::Minus
                | Token::Star
                | Token::Slash
                | Token::SlashSlash
                | Token::Percent
                | Token::StarStar
                | Token::At
                | Token::EqEq
                | Token::EqEqEq
                | Token::NotEq
                | Token::Lt
                | Token::Gt
                | Token::LtEq
                | Token::GtEq
                | Token::Amp
                | Token::Pipe
                | Token::Caret
                | Token::Tilde
                | Token::LtLt
                | Token::GtGt
                | Token::And
                | Token::Or
                | Token::Not
                | Token::In
                | Token::NotIn
                | Token::Is
                | Token::IsNot
                | Token::If
                | Token::Lambda
                | Token::Await
                | Token::FatArrow
                | Token::ColonEq
                | Token::Colon
                | Token::ColonColon
                | Token::LParen => return true,
                Token::Newline | Token::Eof => return false,
                _ => {}
            }
            i += 1;
        }
        false
    }

    /// 今の `[`（`self.pos`）の中の項のどれかが、変数の名前から始まるか（あれば添字・モジュールの doc の 3）。
    pub(super) fn bracket_starts_with_variable(&self) -> bool {
        let mut i = self.pos + 1;
        let mut depth = 1usize;
        let mut at_item_start = true;
        while let Some(t) = self.tokens.get(i).map(|s| &s.token) {
            match t {
                Token::LBracket => depth += 1,
                Token::RBracket => {
                    depth -= 1;
                    if depth == 0 {
                        return false;
                    }
                }
                Token::Ident(n) if depth == 1 && at_item_start && self.is_known_variable(n) => return true,
                Token::Newline | Token::Eof => return false,
                _ => {}
            }
            at_item_start = depth == 1 && *t == Token::Comma;
            i += 1;
        }
        false
    }

    /// `name`（綴り。`m.table` のように `.` を含んでもよい）が変数の名前か。
    fn is_known_variable(&self, name: &str) -> bool {
        self.known_variables.contains(name) && !self.known_templates.contains(name)
    }

    /// `[` の左の式 `base` が変数（から始まる式）かクラスのメンバーか（あれば添字・モジュールの doc の 2）。
    pub(super) fn base_is_variable(&self, base: &Expr) -> bool {
        match base {
            Expr::Ident { name, .. } => self.is_known_variable(name),
            Expr::Attr { object, .. } => {
                let path = base.dotted_path();
                path.is_some_and(|p| self.is_known_variable(&p))
                    || object.dotted_path().is_some_and(|p| self.known_classes.contains(&p))
                    // テンプレートの具体化のメンバー（`Box[int].reg[k]()`）
                    || matches!(object.as_ref(), Expr::TemplateInstantiate { .. })
                    || self.base_is_variable(object)
            }
            // テンプレートの具体化そのもの（`Box[int][..]`）は従来どおり
            Expr::TemplateInstantiate { .. } => false,
            // 名前でない式（呼び出しの結果・添字・括弧の式など）はテンプレートでない
            _ => true,
        }
    }
}
