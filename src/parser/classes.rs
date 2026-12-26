// classes.rs — class and trait definition parsing for the tl parser.

use super::Parser;
use crate::ast::{Accessibility, DepSig, Expr, FieldKind, Stmt};
use crate::token::Token;

mod annotations;
mod finalize;

pub(crate) use finalize::{
    body_has_expansions, check_trait_method_annotations, class_finalize_deferred, finalize_class_body, trait_info_from_body,
};

impl Parser {
    /// `trait` 定義をパースして `Stmt::TraitDef` を返す。
    ///
    /// パース完了後に trait 名・テンプレートパラメータ・フィールド情報・
    /// 仮想メソッド名を `known_traits` に登録する。
    /// これにより、クラス定義時に継承チェックと auto-init 生成が行える。
    ///
    /// トレイトは他のトレイトを継承できない（`trait Foo(Bar):` はエラー）。
    /// 全てのメソッド（仮想・非仮想を問わず）に型アノテーションが必要。
    ///
    /// # 戻り値
    /// `Stmt::TraitDef { name, template_params, body }`
    ///
    /// # エラー
    /// トレイトが基底型を持つ場合、メソッドの型アノテーションが欠如している場合、
    /// または本体のパースに失敗した場合
    pub(super) fn parse_trait_def(&mut self) -> Result<Stmt, String> {
        self.advance(); // `trait` を消費
        let name = self.expect_ident()?;
        let decl_h = self.note_def(&name, crate::parser::editor_hooks::EditorKind::Trait);
        // テンプレートパラメータをパース（`[T: Trait, ...]` 形式）
        let template_params = self.parse_template_params()?;
        // 値テンプレートの宣言 `<|N: int|>`（依存型）
        let values = self.parse_value_params()?;
        // トレイトは継承不可
        if *self.current() == Token::LParen {
            return Err(format!(
                "StaticTypeError: trait `{name}` cannot inherit from another type"
            ));
        }
        self.eat(&Token::Colon)?;
        self.note_signature(decl_h, &format!("{name}{}", crate::dep_syntax::values_decl(&values)));
        // Self 型が有効なスコープに入る
        self.class_or_trait_depth += 1;
        let body_scope = self.next_editor_scope_id();
        self.set_editor_container(&name);
        let body = self.parse_class_body(true)?;
        self.clear_editor_container();
        self.note_body_scope(decl_h, body_scope);
        if let Some(doc) = crate::parser::editor_hooks::docstring_of(&body) {
            self.note_doc(decl_h, doc);
        }
        self.class_or_trait_depth -= 1;
        self.reject_member_names(&values, &template_params, &body)?;

        // 非仮想・仮想メソッドどちらも型アノテーションを必須とする
        check_trait_method_annotations(&body)?;
        // 後続のクラス定義が参照できるよう known_traits に登録。⚠ 本体に展開で増えるメンバーがあれば、展開器が展開の後に
        //   作り直す（open_bugs.md #60）
        let deferred = body_has_expansions(&body);
        self.known_traits.insert(name.clone(), trait_info_from_body(&template_params, &body, deferred));
        self.imported_traits.hide(&name);

        Ok(Stmt::TraitDef { src: None,
            name,
            template_params,
            body,
            dep: DepSig { values, ..DepSig::default() }.boxed(),
        })
    }

    /// `class` 定義をパースして `Stmt::ClassDef` を返す。
    ///
    /// テンプレートパラメータ・基底トレイトリスト・クラス本体を順番にパースする。
    /// 基底クラスには他のクラスを指定できず、`known_traits` に登録済みのトレイトのみ許可される。
    ///
    /// パース後:
    /// 1. `collect_trait_fields_and_check_virtuals()` で仮想メソッドのオーバーライドを検証し、
    ///    トレイトの必須フィールドを収集する
    /// 2. `generate_auto_init_if_needed()` で必要に応じて `__init__` を自動生成する
    ///
    /// # 戻り値
    /// `Stmt::ClassDef { name, template_params, bases, body }`
    ///
    /// # エラー
    /// 非トレイト型を基底に指定した場合、仮想メソッドを未オーバーライドの場合、
    /// または本体のパースに失敗した場合
    pub(super) fn parse_class_def(&mut self) -> Result<Stmt, String> {
        self.parse_class_def_decorated(vec![])
    }

    /// デコレータ付きクラス定義をパースして `Stmt::ClassDef` を返す。
    /// `parse_class_def` から呼ばれるほか、デコレータ構文のパス（`@decorator class ...`）でも使われる。
    pub(super) fn parse_class_def_decorated(
        &mut self,
        decorators: Vec<Expr>,
    ) -> Result<Stmt, String> {
        let class_at = self.pos;
        self.advance(); // `class` を消費
        let name = self.expect_ident()?;
        let decl_h = self.note_def(&name, crate::parser::editor_hooks::EditorKind::Class);
        // テンプレートパラメータをパース（`[T: Trait, ...]` 形式）
        let template_params = self.parse_template_params()?;
        // テンプレートクラスは alias RHS の `Base[Args]` をテンプレート具体化として解釈するため記録する。
        if !template_params.is_empty() {
            self.known_templates.insert(name.clone());
        }
        // 値テンプレートの宣言 `<|N: int|>`（依存型）は基底の前
        let values = self.parse_value_params()?;
        // 基底トレイトリストとそれぞれの型引数を収集する
        // bases_with_args: (トレイト名, 具体型引数リスト)
        let mut bases_with_args: Vec<(String, Vec<String>)> = Vec::new();
        let mut bases = Vec::new();
        // ソースに書いた綴り（`tm.Named`）。`bases` と同じ並び
        let mut written = Vec::new();
        // 基底の値テンプレート（`Vector<|3|>` の `3`）。`bases` と同じ並び
        let mut base_values: Vec<Vec<Expr>> = Vec::new();
        if *self.current() == Token::LParen {
            self.advance();
            while *self.current() != Token::RParen && *self.current() != Token::Eof {
                let spelled = self.parse_base_name()?;
                // 別のモジュールの trait（open_bugs.md #38）は、どのモジュールから書いても同じ綴りにする
                let base_name = self.imported_traits.inherit(&spelled, &mut self.known_traits)?.unwrap_or_else(|| spelled.clone());
                written.push(spelled);
                // テンプレートトレイトを具体化する型引数（例: `Container[int]`）
                let type_args = self.parse_type_args()?;
                base_values.push(self.parse_base_values()?);
                bases_with_args.push((base_name.clone(), type_args));
                bases.push(base_name);
                if *self.current() == Token::Comma {
                    self.advance();
                } else {
                    break;
                }
            }
            self.eat(&Token::RParen)?;
        }
        // 基底にトレイト以外（クラス等）を指定するとエラー
        for base in &bases {
            if !self.known_traits.contains_key(base.as_str()) {
                return Err(format!(
                    "ParseError: class `{name}` cannot inherit from `{base}` (only traits are allowed as bases)"
                ));
            }
        }
        if let Some((a, b)) = crate::trait_home::repeated_base(&bases) {
            let shown = crate::module_path::shown_type;
            return Err(format!(
                "StaticTypeError: class `{name}` cannot inherit from both `{}` and `{}`: their members would share the name `{}::..`",
                shown(a),
                shown(b),
                crate::trait_home::bare_name(b)
            ));
        }
        self.eat(&Token::Colon)?;
        self.note_bases(decl_h, &written);
        self.note_signature(decl_h, &format!("{name}{}", crate::dep_syntax::values_decl(&values)));
        // Self 型が有効なスコープに入る
        self.class_or_trait_depth += 1;
        let body_scope = self.next_editor_scope_id();
        self.set_editor_container(&name);
        let mut body = self.parse_class_body(false)?;
        self.clear_editor_container();
        self.note_body_scope(decl_h, body_scope);
        if let Some(doc) = crate::parser::editor_hooks::docstring_of(&body) {
            self.note_doc(decl_h, doc);
        }
        self.class_or_trait_depth -= 1;
        self.reject_member_names(&values, &template_params, &body)?;
        if base_values.iter().all(Vec::is_empty) {
            base_values.clear();
        }

        // ⚠⚠ **メンバーに装飾子が残っていたらここでは仕上げない**（タスク 2-4）。
        //   自動 `__init__` 生成も trait デフォルト実装の注入も**メンバーの顔ぶれ**から
        //   決まるので、展開で増える前に走らせると**展開で足したフィールド／メソッドが
        //   反映されない**（`Page(title, hits)` が作れない、という形で実測した）。
        //   ⇒ 展開器が本体を展開し終えてから `finalize_class_body` を呼ぶ。
        //   ⚠ 装飾子が無いクラスは**従来どおりここで仕上げる**（挙動は一切変わらない）。
        // ⚠ 配置メタ関数の呼び出し（`Stmt::Expr`・open_bugs.md #29）もメンバーを足すので同じく保留する。
        // ⚠ 展開で増えるメンバーを持つ trait（`TraitInfo::deferred`）を継ぐクラスも保留する（trait の顔ぶれが展開の後に決まる・#60）。
        if !class_finalize_deferred(&self.known_traits, &bases, &body) {
            finalize_class_body(&self.known_traits, &name, &bases_with_args, &mut body, &self.node_counter)?;
            // 入れた写しが trait のモジュールの名前を引く `import` 文（`trait_home.rs`）。保留したクラスのものは展開器が置く
            self.pending_stmts.extend(self.imported_traits.finished(&name, class_at, &bases));
        }

        Ok(Stmt::ClassDef { src: None,
            name,
            template_params,
            // ⚠ `bases` と**同じ順序**で型引数を載せる（タスク 9.9）。以前はこの情報を
            //   自動 `__init__` の引数型に使うだけで捨てており、型検査へ届いていなかった。
            base_args: bases_with_args.iter().map(|(_, args)| args.clone()).collect(),
            bases,
            body,
            decorators,
            dep: DepSig { values, cond: None, bases: base_values }.boxed(),
        })
    }

    /// 基底に書いた名前（`Named`・`tm.Named`・`pkg.sub.Named`）。
    fn parse_base_name(&mut self) -> Result<String, String> {
        let mut out = self.expect_ident()?;
        while *self.current() == Token::Dot {
            self.advance();
            out = format!("{out}.{}", self.expect_ident()?);
        }
        Ok(out)
    }

    /// `obj::` の後の trait の名前（`Named.x`・`tm.Named.x`・別名）を読み、`.` の手前で止まる。`import` した trait なら、どのモジュールから
    /// 書いても同じ綴りを返す。どの trait の名前でもなければ、名前 1 つ（型検査がエラーにする）。
    pub(super) fn parse_trait_path(&mut self) -> Result<String, String> {
        let mut path = self.expect_ident()?;
        if self.known_traits.contains_key(&path) && self.imported_traits.absolute(&path).is_none() {
            return Ok(path);
        }
        let start = (self.pos, path.clone());
        loop {
            if let Some(absolute) = self.imported_traits.absolute(&path) {
                return Ok(absolute);
            }
            let (Token::Dot, Token::Ident(next)) = (self.current().clone(), self.peek1().clone()) else { break };
            self.advance();
            self.advance();
            path = format!("{path}.{next}");
        }
        self.pos = start.0;
        Ok(start.1)
    }

}

impl Parser {
    /// クラス定義のインデントブロックをパースして文のリストを返す。
    ///
    /// `parse_block()` と同様に `NEWLINE INDENT stmt* DEDENT` を処理するが、
    /// 内部では `parse_class_stmt()` を呼ぶ点が異なる。
    /// フィールド宣言には型アノテーションが必須。
    ///
    /// # 戻り値
    /// クラス本体の文リスト
    ///
    /// # エラー
    /// `NEWLINE` / `INDENT` が欠如している場合、または `parse_class_stmt()` がエラーを返した場合
    /// 型の宣言（`class` / `trait` / `protocol` / `enum`）の本体の**先頭**にある docstring（文字列リテラルだけの行）を読む
    /// （open_bugs.md #87）。あれば `Stmt::Expr(Expr::Str(..))` を返す。関数の docstring と同じ形で本体の先頭に置くので、
    /// エディタの索引（`docstring_of`）と import 先の宣言（`editor_kinds`）がそのまま読む。
    ///
    /// ⚠ 先頭だけ。2 つ目以降の文字列の文は、これまでどおり本体のエラー（`unexpected statement in class body`）にする
    ///   （docstring でない式の文は型の本体に書けない）。f-string・bytes は docstring にならない（CPython と同じ）。
    /// ⚠ 本体の後段（型検査・実行・コンパイル）は、メンバーでない文として読み飛ばす（`Stmt::Pass` と同じ）。
    pub(crate) fn parse_type_docstring(&mut self) -> Option<Stmt> {
        while *self.current() == Token::Newline {
            self.advance();
        }
        let Token::Str(s) = self.current().clone() else { return None };
        if !matches!(self.peek1(), Token::Newline | Token::Semicolon | Token::Dedent | Token::Eof) {
            return None;
        }
        let span = self.current_span();
        self.advance();
        Some(Stmt::Expr(crate::ast::Expr::Str(crate::shared_text::SharedText::from(s.as_str())), span))
    }

    fn parse_class_body(&mut self, is_trait: bool) -> Result<Vec<Stmt>, String> {
        self.eat(&Token::Newline)?;
        self.eat(&Token::Indent)?;
        // クラス本体はスコープ境界。フィールドとメソッドはここに属する。
        let _editor_scope = self.open_editor_scope();
        let mut stmts: Vec<Stmt> = self.parse_type_docstring().into_iter().collect();
        let mut current_access = Accessibility::Public;
        loop {
            while *self.current() == Token::Newline {
                self.advance();
            }
            if matches!(self.current(), Token::Dedent | Token::Eof) {
                break;
            }
            // accessibility section header: `public:` / `private:` / `protected:`
            match self.current().clone() {
                Token::Public | Token::Private | Token::Protected => {
                    if *self.current() == Token::Protected && !is_trait {
                        return Err(
                            "ParseError: `protected:` sections are not allowed in class definitions; \
                             declare protected fields in a trait instead"
                                .to_string(),
                        );
                    }
                    current_access = match self.current() {
                        Token::Public => Accessibility::Public,
                        Token::Private => Accessibility::Private,
                        _ => Accessibility::Protected,
                    };
                    self.advance(); // consume public/private/protected
                    self.eat(&Token::Colon)?;
                    while *self.current() == Token::Newline {
                        self.advance();
                    }
                    continue;
                }
                _ => {}
            }
            // エディタ索引はこの文が積んだ宣言を後から書き換えたいので、直前の件数を控える。
            let decls_before = self.editor_decl_count();
            let mut stmt = self.parse_class_stmt()?;
            self.expect_stmt_end()?;
            // apply current accessibility to fields and method definitions
            // ⚠ `!装飾子` は対象の文を**包む**ので、ここで剥がしてから access を入れる。
            //   剥がさないと `private:` 節の中の装飾子付きフィールドが public のままになる。
            {
                let mut inner: &mut Stmt = &mut stmt;
                while let Stmt::MetaDecorated { target, .. } = inner {
                    inner = target;
                }
                match inner {
                    Stmt::Field { access, .. } => *access = current_access.clone(),
                    Stmt::FnDef { access, .. } => *access = current_access.clone(),
                    Stmt::GenDef { access, .. } => *access = current_access.clone(),
                    _ => {}
                }
            }
            // 同じ判断を索引側にも反映する（hover の "public mut x: int" 表示に使う）。
            self.note_access(decls_before, match current_access {
                Accessibility::Public => "public",
                Accessibility::Private => "private",
                Accessibility::Protected => "protected",
            });
            stmts.push(stmt);
        }
        if *self.current() == Token::Dedent {
            self.advance();
        }
        self.close_editor_scope();
        Ok(stmts)
    }

    /// クラス本体内の1文をパースする。
    ///
    /// 受け入れる文の種類:
    /// - `mut`/`let`/`const` + 識別子 + `: 型` + `[= デフォルト値]` → フィールド宣言
    /// - `fn` → メソッド定義
    /// - `gen` → ジェネレータメソッド定義
    /// - `pass` → 空文
    ///
    /// フィールド宣言では型アノテーション（`: 型`）が必須。
    /// `const` フィールドはデフォルト値が必須。
    ///
    /// # 戻り値
    /// `Stmt::Field` / `Stmt::FnDef` / `Stmt::GenDef` / `Stmt::Pass`
    ///
    /// # エラー
    /// 型アノテーション欠如・`const` のデフォルト値欠如・未対応トークン
    /// **クラス本体の断片**（トークン列全体）を文の列としてパースする（タスク 2-0）。
    ///
    /// ⚠ 展開器がクラス本体へ置く `Code` 用。最上位の `parse_program` で読むと
    /// `mut x: int` が「初期値の無い変数宣言」になって落ちるので、経路を分けている。
    /// ⚠ `Indent` / `Dedent` は展開器が組み立てた相対段差なので、
    /// ここでは**段差を無視して 1 文ずつ読む**（本体の入れ子は `parse_class_stmt` が見る）。
    pub(crate) fn parse_class_body_fragment(&mut self) -> Result<Vec<Stmt>, String> {
        let mut out = Vec::new();
        loop {
            self.skip_newlines();
            if *self.current() == Token::Eof {
                break;
            }
            out.push(self.parse_class_stmt()?);
            self.expect_stmt_end()?;
        }
        Ok(out)
    }

    pub(crate) fn parse_class_stmt(&mut self) -> Result<Stmt, String> {
        // ⚠ クラスのメンバーにも元のソースの範囲を付ける（タスク 4-7）。
        let start = self.pos;
        // エディタ索引: メンバーも文として束縛の位置を決める（`parse_stmt` と同じ・`leave_editor_stmt`）。
        // ⚠ 無いと、フィールドの初期値の中の束縛（`for` 式のループ変数）がクラス定義の文に付き、
        //   型検査器（フィールドの文の位置で記録する）と鍵が食い違う。
        let mark = self.enter_editor_stmt(start);
        let mut stmt = match self.parse_class_stmt_inner() {
            Ok(stmt) => stmt,
            Err(e) => {
                self.leave_editor_stmt(mark, None);
                return Err(e);
            }
        };
        self.attach_src(&mut stmt, start);
        self.leave_editor_stmt(mark, Some(&stmt));
        Ok(stmt)
    }

    fn parse_class_stmt_inner(&mut self) -> Result<Stmt, String> {
        match self.current().clone() {
            // `!装飾子` — 対象はフィールド宣言・メソッド定義（設計書 §1.6 / タスク 1-4）。
            Token::Bang => self.parse_meta_decorated(true),
            // フィールド宣言: mut/let/const キーワードで始まる
            Token::Mut | Token::Let | Token::Const => {
                let kind = match self.current() {
                    Token::Mut => FieldKind::Mut,
                    Token::Let => FieldKind::Let,
                    _ => FieldKind::Const,
                };
                // エラーメッセージ用にキーワード文字列を保持
                let keyword = match &kind {
                    FieldKind::Mut => "mut",
                    FieldKind::Let => "let",
                    FieldKind::Const => "const",
                    FieldKind::StaticMut => "static mut",
                };
                self.advance();
                let fname = self.expect_ident()?;
                let field_h = self.note_field(&fname, keyword);
                // 型アノテーションは必須
                if *self.current() != Token::Colon {
                    return Err(format!(
                        "class field `{fname}` must have a type annotation (e.g., `{keyword} {fname}: int = 0`)"
                    ));
                }
                self.advance(); // `:` を消費
                let type_ann = self.parse_type_expr()?;
                self.note_type_ann(field_h, Some(&type_ann));
                // `= デフォルト値` がある場合はパース
                let default = if *self.current() == Token::Eq {
                    self.advance();
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                // const フィールドはデフォルト値が必須
                if kind == FieldKind::Const && default.is_none() {
                    return Err(format!(
                        "class variable `{fname}` declared with `const` must have an initial value (e.g., `const {fname}: int = 0`)"
                    ));
                }
                Ok(Stmt::Field { src: None,
                    name: fname,
                    kind,
                    type_ann,
                    default,
                    access: Accessibility::Public,
                })
            }
            Token::Fn => {
                self.reject_special_method()?;
                self.parse_fn_def()
            }
            Token::Gen => {
                self.reject_special_method()?;
                self.parse_gen_def()
            }
            Token::Static => {
                self.advance(); // consume `static`
                match self.current().clone() {
                    Token::Fn => {
                        self.reject_special_method()?;
                        self.parse_fn_def_with_flags(vec![], true, false)
                    }
                    Token::Mut => {
                        self.advance(); // consume `mut`
                        let fname = self.expect_ident()?;
                        if *self.current() != Token::Colon {
                            return Err(format!(
                                "class static field `{fname}` must have a type annotation (e.g., `static mut {fname}: int = 0`)"
                            ));
                        }
                        self.advance(); // consume `:`
                        let type_ann = self.parse_type_expr()?;
                        let default = if *self.current() == Token::Eq {
                            self.advance();
                            Some(self.parse_expr()?)
                        } else {
                            None
                        };
                        Ok(Stmt::Field { src: None,
                            name: fname,
                            kind: FieldKind::StaticMut,
                            type_ann,
                            default,
                            access: Accessibility::Public,
                        })
                    }
                    tok => Err(format!(
                        "expected `fn` or `mut` after `static` in class body, got `{tok}`"
                    )),
                }
            }
            Token::ClassMethod => {
                self.advance(); // consume `class_method`
                if *self.current() != Token::Fn {
                    return Err(format!(
                        "expected `fn` after `class_method`, got `{}`",
                        self.current()
                    ));
                }
                self.reject_special_method()?;
                self.parse_fn_def_with_flags(vec![], false, true)
            }
            Token::Pass => {
                self.advance();
                Ok(Stmt::Pass)
            }
            // 配置メタ関数の呼び出し（名前か、モジュールの属性を呼ぶ式文・open_bugs.md #29）。展開器が置いたメンバーで
            // 置き換える。呼び出しの形だけをここで受け、メタ関数か（そうでなければエラー）は展開器が確かめる
            // （`meta_expand` の `Stmt::ClassDef` のアーム）。⚠ 以前はここで `unexpected statement in class body` だった。
            Token::Ident(ref name) => {
                let name = name.clone();
                let span = self.current_span();
                let e = self.parse_expr()?;
                if !matches!(e, crate::ast::Expr::Call { .. }) {
                    return Err(format!("unexpected statement in class body: `{name}`"));
                }
                Ok(Stmt::Expr(e, span))
            }
            tok => Err(format!("unexpected statement in class body: `{tok}`")),
        }
    }

    /// `fn __setattr__` / `fn __delattr__` / `fn __getattr__` / `fn __getattribute__`（属性の操作の上書き）は Python の
    /// モジュール（`import[py]`）のクラスだけが持てる（known_bugs.md の #10 / #11 / #12）。Arrow のクラスのフィールドは
    /// クラスの本体で決まり、代入はそのまま入り、無い名前の読みは静的なエラー。位置を `fn` に合わせるため、本体を読む前に
    /// 名前を見る（今の字句は `fn`）。
    /// ⚠ Python のクラスは CPython が走らせる（このパーサを通らない）。
    ///
    /// 特殊メソッドの型パラメータも断る。
    fn reject_special_method(&self) -> Result<(), String> {
        match self.peek1() {
            Token::Ident(name)
                if matches!(name.as_str(), "__setattr__" | "__delattr__" | "__getattr__" | "__getattribute__") =>
            {
                Err(format!(
                    "`{name}` can only be defined in a class of a Python module (import[py]); the members of an \
                     Arrow class are fixed by its class body"
                ))
            }
            // `C(1)`・`a + b`・`len(a)` は型引数を書けないので、特殊メソッドはテンプレートにできない（open_bugs.md #36）。
            // `fn __cast__[int]` の `[..]` は変換先の型
            Token::Ident(name)
                if name.starts_with("__")
                    && name.ends_with("__")
                    && name != "__cast__"
                    && *self.peek_at(2) == Token::LBracket =>
            {
                Err(format!("special method `{name}` cannot have type parameters: it is called without writing type arguments"))
            }
            _ => Ok(()),
        }
    }

    /// `protocol` 定義をパースして `Stmt::ProtocolDef` を返す。
    ///
    /// プロトコルはフィールド宣言と抽象メソッドシグネチャ（本体 `...`）のみを持つ。
    /// - 継承不可（基底クラス構文 `protocol Foo(Bar):` はエラー）
    /// - `private:` / `protected:` セクションはエラー
    /// - メソッド本体は必ず `...` でなければならない
    /// - 全メソッドとフィールドに型アノテーションが必須
    pub(super) fn parse_protocol_def(&mut self) -> Result<Stmt, String> {
        self.advance(); // `protocol` を消費
        let name = self.expect_ident()?;
        let decl_h = self.note_def(&name, crate::parser::editor_hooks::EditorKind::Protocol);
        // 型引数（`protocol Holder[T]:`・pandas_import_plan.md の 6-5）。適合は型引数を置き換えて構造で見る。
        // ⚠ 制約（`T: Trait`）は適合の照合で使わないので書けない（黙って捨てない）。
        let template_params = self.parse_template_params()?;
        if let Some(p) = template_params.iter().find(|p| !p.constraints.is_empty()) {
            return Err(format!(
                "ParseError: the type parameter `{}` of protocol `{name}` cannot have a constraint",
                p.name
            ));
        }
        self.reject_dep_sig(&format!("protocol `{name}`"))?;
        // プロトコルは継承不可
        if *self.current() == Token::LParen {
            return Err(format!(
                "ParseError: protocol `{name}` cannot inherit from another type"
            ));
        }
        self.eat(&Token::Colon)?;
        self.note_signature(decl_h, &name);
        self.class_or_trait_depth += 1;
        let body_scope = self.next_editor_scope_id();
        self.set_editor_container(&name);
        let body = self.parse_protocol_body(&name)?;
        self.clear_editor_container();
        self.note_body_scope(decl_h, body_scope);
        if let Some(doc) = crate::parser::editor_hooks::docstring_of(&body) {
            self.note_doc(decl_h, doc);
        }
        self.class_or_trait_depth -= 1;
        // プロトコル名を登録してインスタンス化エラー検出に使用
        self.known_protocols.insert(name.clone());
        Ok(Stmt::ProtocolDef { name, template_params, body })
    }

    /// プロトコル本体をパースする。
    ///
    /// `private:` / `protected:` セクションはエラー。
    /// メソッドは全て抽象（本体 `...`）でなければならない。
    fn parse_protocol_body(&mut self, proto_name: &str) -> Result<Vec<Stmt>, String> {
        self.eat(&Token::Newline)?;
        self.eat(&Token::Indent)?;
        // プロトコル本体もスコープ境界。開かないとメソッドがトップレベルに見え、さらに
        // 抽象メソッドの仮引数が**次に開いたスコープ**（＝直後のクラス本体）へ流れ込む。
        // examples/classes/protocol.ar で実際に起きた。
        let _editor_scope = self.open_editor_scope();
        let mut stmts: Vec<Stmt> = self.parse_type_docstring().into_iter().collect();
        loop {
            while *self.current() == Token::Newline {
                self.advance();
            }
            if matches!(self.current(), Token::Dedent | Token::Eof) {
                break;
            }
            match self.current().clone() {
                Token::Private | Token::Protected => {
                    return Err(format!(
                        "ParseError: `{}:` sections are not allowed in protocol `{proto_name}`; \
                         all protocol members are implicitly public",
                        self.current()
                    ));
                }
                Token::Public => {
                    self.advance();
                    self.eat(&Token::Colon)?;
                    while *self.current() == Token::Newline {
                        self.advance();
                    }
                    continue;
                }
                _ => {}
            }
            let stmt = self.parse_class_stmt()?;
            self.expect_stmt_end()?;
            // メソッドは抽象のみ許可、フィールドはデフォルト値不可
            match &stmt {
                Stmt::FnDef { name: mname, is_abstract, params, return_type, .. } => {
                    if !is_abstract {
                        return Err(format!(
                            "ParseError: protocol method `{mname}` must have an abstract body (`...`), not a concrete implementation"
                        ));
                    }
                    if return_type.is_none() {
                        return Err(format!(
                            "StaticTypeError: protocol method `{mname}` is missing a return type annotation"
                        ));
                    }
                    for p in params {
                        if p.name != "self" && p.type_ann.is_none() {
                            return Err(format!(
                                "StaticTypeError: parameter `{}` of protocol method `{mname}` is missing a type annotation",
                                p.name
                            ));
                        }
                    }
                }
                Stmt::Field { name: fname, default: Some(_), .. } => {
                    return Err(format!(
                        "ParseError: protocol field `{fname}` cannot have a default value"
                    ));
                }
                Stmt::Field { name: fname, .. } => {
                    let _ = fname; // valid
                }
                Stmt::Pass => {}
                other => {
                    return Err(format!(
                        "ParseError: unexpected statement in protocol body: `{other:?}`"
                    ));
                }
            }
            stmts.push(stmt);
        }
        if *self.current() == Token::Dedent {
            self.advance();
        }
        self.close_editor_scope();
        Ok(stmts)
    }
}
