// parser/editor_index.rs — `editor` feature 専用: エディタが必要とする位置情報の副次テーブル。
//
// # なぜ AST を変更しないのか
//
// hover / inlay / go-to-definition / semantic tokens は「カーソル位置 → その名前は何か」
// の逆引きを必要とする。AST に span を足せば済むが、`Stmt::Let` のようなタプルバリアントに
// フィールドを 1 つ足すだけで **237 箇所以上**（インタプリタ・VM コンパイラ・LLVM codegen・
// テンプレート置換・AST リフレクション）に波及する。実行経路を巻き込む変更は
// 「エディタを直す」という目的に対して代償が大きすぎる。
//
// 代わりに、**パーサが宣言を読んだその場で位置を控える**副次テーブルを持つ。AST は 1 バイトも
// 変わらないので、インタプリタ・VM・codegen への影響はゼロ。通常ビルドではこのモジュールごと
// 存在しない（`#[cfg(feature = "editor")]`）。
//
// # スコープ
//
// `parse_block` / `parse_class_body` が唯一のブロック境界なので、そこで open/close する。
// 関数の仮引数は本体ブロックが開く**前**に読まれるため、`pending` に溜めて次に開いた
// スコープへ流し込む（そうしないと引数が呼び出し側のスコープに見えてしまう）。

use std::collections::HashMap;

/// ソース位置（1 始まりの行・列）。`Span` を使わないのは `Arc<str>` の
/// クローンを避けるため — ファイル名はパース単位で一定なので索引には要らない。
pub type Pos = (usize, usize);

/// 宣言の種別。VS Code の CompletionItemKind / SymbolKind へ拡張側で対応付ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclKind {
    Variable,
    Param,
    Field,
    Function,
    Generator,
    Class,
    Trait,
    Protocol,
    Enum,
    EnumMember,
    NewType,
    /// `tag Sorted by is_sorted`
    Tag,
    Alias,
    Module,
    /// `from X import Y` の `Y` で、正体が分からないもの（import が読めなかった・`X` に `Y` が無い）。
    ///
    /// ⚠ 以前は `from X import Y` の `Y` を一律に `Module` にしていた（関数もクラスもモジュール色・
    ///   VSIX_update_plan.md B）。分からないものを別の種類に見せない。エラーは診断が別に出している。
    Unresolved,
}

impl DeclKind {
    /// JSON へ出すときの名前。拡張側の `DeclKind` 文字列と一致させること。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Variable => "variable",
            Self::Param => "param",
            Self::Field => "field",
            Self::Function => "function",
            Self::Generator => "generator",
            Self::Class => "class",
            Self::Trait => "trait",
            Self::Protocol => "protocol",
            Self::Enum => "enum",
            Self::EnumMember => "enum_member",
            Self::NewType => "new_type",
            Self::Tag => "tag",
            Self::Alias => "alias",
            Self::Module => "module",
            Self::Unresolved => "unresolved",
        }
    }
}

/// 宣言の**定義がある場所**（別のファイルでもよい）。行・列は 1 始まりで、列は**文字単位**
/// （`Span` と同じ）。ファイルは wasm ではホストの形ではなく wasm の形（`/D:/a/b.ar`・`src/import_fs.rs`）。
///
/// `Decl::pos` が「このファイルで名前を書いた位置」なのに対し、こちらは定義へのジャンプの行き先。
/// import で束縛した名前は `pos` が import 文を指すので、ジャンプには `def` を使う（VSIX_update_plan.md D）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefLoc {
    pub file: String,
    pub line: usize,
    pub col: usize,
}

impl DefLoc {
    /// `span` の位置。パーサが合成した文（`<stub>` など、実在しないファイル名）は `None`。
    pub fn of_span(span: &crate::token::Span) -> Option<Self> {
        let file: &str = &span.file;
        if span.line == 0 || file.is_empty() || file.starts_with('<') {
            return None;
        }
        Some(DefLoc { file: file.to_string(), line: span.line, col: span.col })
    }

    /// 宣言文 `stmt` の中で `name` を書いた位置（無ければ文の先頭）。
    ///
    /// 宣言の範囲（`SrcRange`）を持つ文は、その中で最初に現れる識別子 `name`（`fn f` の `f`）を指す。
    pub fn of_decl(stmt: &crate::ast::Stmt, name: &str) -> Option<Self> {
        use crate::ast::Stmt;
        let src = match stmt {
            Stmt::FnDef { src, .. }
            | Stmt::GenDef { src, .. }
            | Stmt::ClassDef { src, .. }
            | Stmt::TraitDef { src, .. }
            | Stmt::EnumDef { src, .. } => src.as_ref(),
            // 範囲を持たない文（`protocol` / `let` / 合成した文など）は文の位置だけ。
            _ => None,
        };
        if let Some(src) = src {
            let hit = src.tokens.get(src.start..src.end.min(src.tokens.len())).and_then(|toks| {
                toks.iter().find(|t| matches!(&t.token, crate::token::Token::Ident(n) if n == name))
            });
            if let Some(t) = hit {
                return Self::of_span(&t.span);
            }
        }
        stmt.position().and_then(Self::of_span)
    }

    /// モジュールの本体 `body` が書かれたファイルの先頭。位置を持つ文が 1 つも無ければ `None`。
    pub fn of_module(body: &[crate::ast::Stmt]) -> Option<Self> {
        body.iter()
            .find_map(|s| s.position().and_then(Self::of_span))
            .map(|l| DefLoc { line: 1, col: 1, ..l })
    }
}

/// 1 つの宣言。`span` は**名前トークン**の位置（キーワードではなく）。
#[derive(Debug, Clone)]
pub struct Decl {
    pub name: String,
    pub kind: DeclKind,
    pub pos: Pos,
    /// `let` / `mut` / `const` / `static mut` / `freeze`。宣言でないものは `None`。
    pub mutability: Option<&'static str>,
    /// ソースに書かれた型注釈。推論結果ではない（推論型は型検査器の注釈から取る）。
    pub type_ann: Option<String>,
    /// 関数なら `fn name(a: int) -> str` 形式の完全シグネチャ。
    pub signature: Option<String>,
    /// docstring（本体先頭の文字列リテラル）。
    pub doc: Option<String>,
    /// `public` / `private` / `protected`。クラス本体の外では `None`。
    pub access: Option<&'static str>,
    /// このメンバを保持するクラス/トレイト名。トップレベル宣言は `None`。
    pub container: Option<String>,
    /// クラスの継承元トレイト、または関数の仮引数名リスト。
    pub bases: Vec<String>,
    /// この宣言が**見えるようになる**スコープ。
    pub scope: usize,
    /// 関数・クラスの本体スコープ（`None` は本体を持たない宣言）。
    pub body_scope: Option<usize>,
    /// 変数を**束縛した順の通し番号**（[`EditorIndex::bind_anchors`] の添字）。束縛でない宣言は `None`。
    ///
    /// 型注釈が無いときの型は、型検査器が束縛した瞬間に記録した型（`type_check::BindingRecord`）から
    /// 引く。鍵は「束縛を含む文の位置＋名前」で、同じ鍵の中はこの番号の順に突き合わせる。
    pub binding: Option<usize>,
    /// 定義の場所が**このファイルの `pos` ではない**とき、その場所（import で束縛した名前）。
    pub def: Option<DefLoc>,
    /// import で束縛した名前か（`import m` の `m`・`from X import Y` の `Y`）。`pos` は import 文を指すので、
    /// 拡張は `def` が無くても `pos` へは飛ばない（import 文に飛んで終わる・VSIX_update_plan.md D）。
    pub imported: bool,
}

/// 字句的スコープ。`end_line` は閉じるまで `usize::MAX`。
#[derive(Debug, Clone)]
pub struct Scope {
    pub parent: Option<usize>,
    pub start_line: usize,
    pub end_line: usize,
}

/// パース中に集める位置情報一式。
#[derive(Debug, Default)]
pub struct EditorIndex {
    pub decls: Vec<Decl>,
    pub scopes: Vec<Scope>,
    /// `Expr` の node-id → その式の位置。型検査器の `AstAnnotations`（node-id → 推論型）と
    /// 突き合わせると「カーソル下の式の型」が引ける。
    pub node_spans: HashMap<u32, Pos>,
    /// **型注釈位置に現れた型名**とその位置（`let x: int` の `int`）。
    ///
    /// これが無いと、拡張は識別子を**名前だけ**で宣言表に引くことになり、`int` のように
    /// 型名と組み込み関数を兼ねる 9 個の名前
    /// （`bool` / `float` / `int` / `path` / `set` / `slice` / `str` / `type` / `uint`）が
    /// すべて関数として着色・hover される。型位置を知っているのは
    /// [`Parser::parse_type_expr`](crate::parser::Parser) だけなので、そこで控えるしかない。
    pub type_refs: Vec<(Pos, String)>,
    /// alias 展開の入れ子深さ。0 より大きいあいだは型参照を記録しない（[`Self::push_type_ref`]）。
    alias_depth: usize,
    /// 構文エラーで停止したトークンの位置（1 始まりの (行, 列)）。
    ///
    /// # なぜ索引に持つのか
    ///
    /// `parse_program` は `Result<_, String>` を返す ＝ **位置を人間向けの文字列に埋めて捨てて**
    /// いる。拡張はそれを正規表現で読み直して波線の位置を決めていた。
    /// エラーの型を変えれば根治するが、66 箇所の `Err(format!(…))` と全呼び出し元、
    /// そして端末出力（`compare_outputs.ps1` の比較対象）に波及する。
    ///
    /// 位置だけが要るのだから、宣言や型参照と同じく**副次テーブルに控える**のが釣り合う。
    /// パーサが止まった時点の `self.pos` がそのまま失敗位置なので、推測は一切要らない。
    pub parse_error_pos: Option<Pos>,
    /// 構文エラーで止まったときの、**いちばん内側の読みかけの文の先頭の行**（1 始まり）と、そのときのトークンの添字。
    ///
    /// 拡張の立ち直り（`crates/arrow-frontend` の `analyze` の `recover_parse`・open_bugs.md #68）が、どの行を
    /// 差し替えて読み直すかを決めるのに使う。エラーが外側の文へ伝わる間は、同じトークンで止まったエラーなので上書きしない
    /// （`Parser::note_failed_stmt`）。
    pub failed_stmt: Option<(usize, usize)>,
    /// 読み込めなかった import（位置とエラーの文面）。
    ///
    /// CLI は import 先を読めなければ構文解析を止める（`ParseError`）。拡張は止めずに、その文のエラーとして
    /// 控えて**空の body で続ける**（ファイルの残りの解析を生かす・`Parser::try_import`）。
    /// 位置は CLI が止まる位置（そのときのトークン・[`Self::parse_error_pos`] と同じ規則）。
    pub import_errors: Vec<(Pos, String)>,
    /// 現在のスコープ id。
    current: usize,
    /// 次に開くスコープへ入れる宣言（関数の仮引数・クラスのフィールド）。
    pending: Vec<Decl>,
    /// いまパース中のクラス/トレイト/プロトコル名。メンバ宣言の `container` に入れる。
    pub container: Option<String>,
    /// 束縛の目印ごとの**束縛を含む文の位置**（添字 = [`Decl::binding`]）。
    ///
    /// ⚠⚠ 型検査器の束縛の記録（`type_check::BindingRecord`）と**同じ規則**で決める。
    ///   文の位置は `Stmt::position` の値で、位置を持たない文（式文など）の中の束縛は
    ///   外側の文の位置に付け替える（[`Self::leave_stmt`]）。型検査器の `bind_pos` と規則が
    ///   ずれると、型が出なくなるか別の束縛の型が出る。
    pub bind_anchors: Vec<Pos>,
    /// いまパース中の文の**仮の**位置（先頭のトークン）。`(0, 0)` はどの文の中でもない。
    anchor: Pos,
}

impl EditorIndex {
    /// ルートスコープ 1 つを持った状態で作る。
    pub fn new() -> Self {
        Self {
            decls: Vec::new(),
            scopes: vec![Scope { parent: None, start_line: 0, end_line: usize::MAX }],
            node_spans: HashMap::new(),
            type_refs: Vec::new(),
            alias_depth: 0,
            parse_error_pos: None,
            failed_stmt: None,
            import_errors: Vec::new(),
            current: 0,
            pending: Vec::new(),
            container: None,
            bind_anchors: Vec::new(),
            anchor: (0, 0),
        }
    }

    /// 文のパースに入る。`start` は文の先頭のトークンの位置。戻り値は [`Self::leave_stmt`] に渡す。
    pub fn enter_stmt(&mut self, start: Pos) -> (Pos, usize) {
        let saved = (self.anchor, self.bind_anchors.len());
        self.anchor = start;
        saved
    }

    /// 文のパースを終える。`position` はその文の `Stmt::position`（位置を持たない文は `None`）。
    ///
    /// この文の中で直接行われた束縛の位置を、仮の「先頭のトークン」から**文の位置**へ付け替える
    /// （入れ子の文の束縛は、その文を抜けるときに付け替え済み）。位置を持たない文なら外側の文の位置へ。
    /// ⚠ 先頭のトークンのままにできないのは、文の位置が先頭とは限らないから
    ///   （`LetTuple` は最初の `,`、定義文は `src` の先頭）。
    pub fn leave_stmt(&mut self, saved: (Pos, usize), position: Option<Pos>) {
        let provisional = self.anchor;
        let fin = position.unwrap_or(saved.0);
        for a in &mut self.bind_anchors[saved.1..] {
            if *a == provisional {
                *a = fin;
            }
        }
        self.anchor = saved.0;
    }

    /// 束縛の目印を 1 つ発行する（位置は今の文の仮の位置）。**束縛した順に**呼ぶこと。
    pub fn new_binding(&mut self) -> usize {
        self.bind_anchors.push(self.anchor);
        self.bind_anchors.len() - 1
    }

    /// 現在のスコープ id。
    pub fn current_scope(&self) -> usize {
        self.current
    }

    /// 新しい子スコープを開き、その id を返す。`pending` の宣言はここへ流し込む。
    pub fn open_scope(&mut self, start_line: usize) -> usize {
        let id = self.scopes.len();
        self.scopes.push(Scope {
            parent: Some(self.current),
            start_line,
            end_line: usize::MAX,
        });
        self.current = id;
        for mut d in std::mem::take(&mut self.pending) {
            d.scope = id;
            self.decls.push(d);
        }
        id
    }

    /// 現在のスコープを閉じて親へ戻る。
    pub fn close_scope(&mut self, end_line: usize) {
        self.scopes[self.current].end_line = end_line;
        if let Some(parent) = self.scopes[self.current].parent {
            self.current = parent;
        }
        // 本体が無かった等で流し込まれなかった pending は捨てる（漏らすと誤ったスコープに出る）。
        self.pending.clear();
    }

    /// 型注釈位置に現れた型名を控える。位置不明（`line == 0`）と重複は捨てる。
    ///
    /// alias 展開中（[`Self::enter_alias`]）は**何もしない**。展開中に見える位置は
    /// alias の**定義側**トークンのものなので、そのまま記録すると使用箇所と無関係な行に
    /// 型色が付く（import 経由の alias なら他ファイルの行番号が紛れ込む）。
    pub fn push_type_ref(&mut self, pos: Pos, name: &str) {
        if self.alias_depth > 0 || pos.0 == 0 {
            return;
        }
        if self.type_refs.iter().any(|(p, _)| *p == pos) {
            return;
        }
        self.type_refs.push((pos, name.to_string()));
    }

    /// alias 展開に入る（型参照の記録を止める）。
    pub fn enter_alias(&mut self) {
        self.alias_depth += 1;
    }

    /// alias 展開から抜ける。
    pub fn leave_alias(&mut self) {
        self.alias_depth = self.alias_depth.saturating_sub(1);
    }

    /// 宣言を現在のスコープに追加し、そのインデックスを返す。
    pub fn push(&mut self, decl: Decl) -> usize {
        let idx = self.decls.len();
        self.decls.push(decl);
        idx
    }

    /// 宣言を「次に開くスコープ」へ予約する（関数の仮引数など）。
    /// インデックスは確定しないので返さない。
    pub fn push_pending(&mut self, decl: Decl) {
        self.pending.push(decl);
    }

    /// `push` で得たインデックスの宣言を書き換える。存在しなければ何もしない。
    pub fn with_decl(&mut self, idx: usize, f: impl FnOnce(&mut Decl)) {
        if let Some(d) = self.decls.get_mut(idx) {
            f(d);
        }
    }

    /// 空の `Decl` を作る補助。呼び出し側は必要なフィールドだけ埋める。
    pub fn decl(name: String, kind: DeclKind, pos: Pos, scope: usize) -> Decl {
        Decl {
            name,
            kind,
            pos,
            mutability: None,
            type_ann: None,
            signature: None,
            doc: None,
            access: None,
            container: None,
            bases: Vec::new(),
            scope,
            body_scope: None,
            binding: None,
            def: None,
            imported: false,
        }
    }
}

/// docstring を表示の形に整える（CPython の `inspect.cleandoc` と同じ・open_bugs.md #88）。1 行目の先頭の空白と、
/// 2 行目以降に共通する字下げ（本体の字下げ）を除き、前後の空行を落とす。
///
/// ⚠ 拡張は docstring を Markdown として見せるので、字下げを残すと空行の後の行が 4 文字の字下げでコードの枠になる。
/// ⚠ 字下げは半角の空白とタブだけを 1 文字ずつ数える（`inspect.cleandoc` はタブを 8 桁に広げる。Arrow のソースの字下げは
///   空白）。全角の空白などは字下げに数えない（数えるとバイトの位置で字の途中を切る）。
pub fn clean_docstring(doc: &str) -> String {
    let mut lines: Vec<&str> = doc.lines().collect();
    let margin = lines
        .iter()
        .skip(1)
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    let mut out: Vec<String> = Vec::with_capacity(lines.len());
    for (i, l) in lines.drain(..).enumerate() {
        let l = if i == 0 {
            l.trim_start()
        } else if l.trim().is_empty() {
            ""
        } else {
            &l[margin..]
        };
        out.push(l.trim_end().to_string());
    }
    while out.last().is_some_and(|l| l.is_empty()) {
        out.pop();
    }
    let first = out.iter().position(|l| !l.is_empty()).unwrap_or(out.len());
    out[first..].join("\n")
}

#[cfg(test)]
mod clean_docstring_tests {
    use super::clean_docstring;

    #[test]
    fn removes_the_body_indent_and_blank_ends() {
        assert_eq!(clean_docstring("Add two ints.\n\n    Returns the sum."), "Add two ints.\n\nReturns the sum.");
        assert_eq!(clean_docstring("\n    Title.\n\n      nested\n    tail\n    "), "Title.\n\n  nested\ntail");
        assert_eq!(clean_docstring("  one line  "), "one line");
        assert_eq!(clean_docstring(""), "");
        // 全角の空白は字下げに数えない（字の途中で切らない）
        assert_eq!(clean_docstring("a\n  b\n\u{3000}c"), "a\n  b\n\u{3000}c");
    }
}
