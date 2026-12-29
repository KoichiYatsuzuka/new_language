// parser — recursive-descent parser for the Arrow.
// Organized into submodules by role:
//   stmts   — statement parsing (let/mut/const/fn/class/if/for/while/match/...)
//   imports — import/from-import statement parsing and module loading
//   classes — class/trait definition parsing
//   types   — type annotation, template, and parameter parsing
//   exprs   — expression parsing (precedence chain, literals, subscript, ...)

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;

use crate::ast::{Expr, FieldKind, Stmt};
use crate::token::{Span, Spanned, Token};

/// `alias Name: rhs` で導入される別名の実体（コンパイル時 AST 置換のペイロード）。
///
/// 別名は純粋な構文置換として振る舞う。使用箇所ごとに右辺の AST/トークンを
/// そのまま挿入するため、`let` と違い評価は毎回行われ、代入対象（lvalue）にもなれる。
///
/// # フィールド
/// - `expr`   : 右辺を式としてパースした AST。式コンテキストでの展開に使う（毎回 clone して差し込む）。
/// - `tokens` : 右辺の生トークン列（末尾に `Eof` 番兵付き）。型注釈コンテキストで
///              `parse_type_expr` により型文字列へ再パースするために使う。
#[derive(Clone)]
pub(crate) struct AliasEntry {
    /// 右辺の式 AST。式位置での置換に用いる。
    pub expr: Rc<Expr>,
    /// 右辺の生トークン列（`Eof` 終端）。型位置での置換（型文字列への再パース）に用いる。
    /// ⚠ `Arc`（パーサのトークン列と同じ型・`SrcRange::tokens` の doc・7-21）。
    pub tokens: std::sync::Arc<Vec<Spanned>>,
}

mod stmts;
pub(crate) use stmts::meta_def_at;
// import の解析とモジュールの読み込み（パース時に import 先を探して読み、`Stmt::Import::body` に持たせる）。
// ⚠ VS Code 拡張（`editor`・wasm）も**同じもの**を使う（editor_import_resolution_plan.md 3-2）。違うのは
//   ファイルの読み方（`crate::import_fs`）と、実行時のためだけの処理（`rs` の `cargo build`・`.arc` の DLL の
//   登録）をしないことだけ。以前は拡張だけ構文しか読まない別実装（`imports_editor.rs`）に差し替わっていた。
pub mod imports;
// モジュール指定（`..a.b`）の構文。
mod import_syntax;
pub(crate) mod classes;
mod types;
// 型の文字列を型注釈と同じ綴りに揃える（展開時の型の値・D23 / タスク 4-2）。
pub(crate) use types::canonical_type_text;
mod exprs;
mod reflect;
mod subscript_call;
mod dependent;
pub(crate) mod fragment;
pub(crate) use dependent::member_names;
// Python ソースからの行ベース型スタブ抽出（`imports/` の py の読み込みが使う）。
pub(crate) mod py_stub_extract;
pub(crate) mod py_import_links;
// エディタ用の位置情報テーブル（`editor` feature 専用）。AST は変更せず、
// パースの途中で「どの名前がどこにあるか」を控えるだけの副次構造。
#[cfg(feature = "editor")]
pub mod editor_index;
mod editor_hooks;
// .NET アセンブリの読み取り（`import[cs-dll]` / `import[cs-proc]` の型の出所）。
// ⚠ ファイルへのアクセスは `crate::import_fs` を通すので、拡張（wasm）でも同じものを使う
//   （editor_import_resolution_plan.md 2-2。以前は `editor` で外していた）。
// ⚠ `--compile-cs`（`.ars` の生成・XML ドキュメント）の部分は CLI だけが使うので、拡張では未使用になる。
#[cfg_attr(feature = "editor", allow(dead_code))]
pub(crate) mod cs_assembly;

pub(crate) use crate::trait_info::TraitInfo;

/// tl 言語の再帰降下パーサ。
///
/// トークン列（`Vec<Spanned>`）を受け取り、プログラム全体の AST（`Vec<Stmt>`）を生成する。
/// import 文の解決・モジュールキャッシュ・循環 import 検出なども担当する。
pub struct Parser {
    /// ⚠ `Rc` で持つ（タスク 4-7）。宣言の `SrcRange` がファイル 1 本を**共有**するため。
    /// 別名展開（`expand_alias_as_type`）は一時的に差し替えるので、宣言の範囲は
    /// こちらではなく [`Parser::main_tokens`] を指す。
    tokens: std::sync::Arc<Vec<Spanned>>,
    /// このパーサが読んでいる**ファイル本体の**トークン列（タスク 4-7）。差し替えない。
    ///
    /// ⚠ 別名展開中は `tokens` が別名の右辺へ差し替わる。宣言の範囲をそちらで取ると
    /// **別のトークン列を切り出す**ので、必ずこちらを使う。
    main_tokens: std::sync::Arc<Vec<Spanned>>,
    pos: usize,
    /// trait 名 → その trait の宣言情報（[`TraitInfo`]）。
    known_traits: HashMap<String, TraitInfo>,
    /// Incremented when entering a class/trait body; `Self` is only valid when this is > 0.
    class_or_trait_depth: usize,
    /// いま読んでいる式で `Self` を値として読めるか（`Self(1)` / `Self.K`）。クラス・trait のメソッドの本体の中だけ真で、クラスの本体の直下
    /// （まだクラスが無い）と仮引数の既定値（呼んだクラスの文脈の外で評価する）では偽（open_bugs.md の #80）。
    self_value: bool,
    /// メタ関数の本体に入ると増える。`^`（メタ情報演算子）が書ける文脈の片方
    /// （設計書 §1.5 / タスク 1-3）。
    pub(crate) metafn_depth: usize,
    /// `meta` / `pre` で書いたメタ関数の本体の中なら、`meta`（真）か `pre`（偽）か。関数の定義は書けず、`quote` は `meta` にだけ書ける
    /// （metafn_syntax_plan.md D-2・D-3）。
    metafn_placing: Option<bool>,
    /// 入れ子のブロック（関数・`if` / `for` などの本体・クラス本体）の深さ（フェーズ10 10-16）。
    /// 0 のときだけ `class` / `trait` / `protocol` / `new_type` / `import` を書ける。
    pub(crate) block_depth: usize,
    /// 呼び出しの実引数リストをパース中なら増える。`^` が書ける文脈のもう片方。
    ///
    /// ⚠ **これは近似**。本来の規則は「**メタ関数**呼び出しの実引数位置」だが、
    /// パース時には呼び先がメタ関数かどうか分からない（解決は展開器の仕事）。
    /// ⇒ ここでは「呼び出しの実引数の中」まで緩めて受け、**正しいコードを決して弾かない**
    /// 側に倒す。呼び先がメタ関数かの検査は展開器（Phase 2）が行う。
    pub(crate) call_arg_depth: usize,
    /// Names declared with `new_type` — any reassignment to these is a parse error.
    known_new_types: HashSet<String>,
    /// Names declared with `alias` → substitution payload. Resolved at parse time.
    /// Block-scoped: `parse_block` snapshots and restores this map so an alias declared
    /// inside a block is not visible after the block ends (see `parse_block`).
    aliases: HashMap<String, AliasEntry>,
    /// Names of classes / functions declared with template parameters (`Foo[T: ...]`).
    /// Used to interpret a standalone `Base[Args]` alias RHS as a template instantiation
    /// (rather than a subscript), so `alias X: Base[Arg]` then `X(...)` constructs correctly.
    /// `import` したモジュールのテンプレートは、束縛した綴り（`Box`・`c.Box`・`pkg.sub.Box`）で入る
    /// （[`Self::note_imported_templates`]・open_bugs.md の #81）。
    known_templates: HashSet<String>,
    /// テンプレートのメソッド（`class C: fn conv[T](..)`）の名前。このファイルのクラスと、import した Arrow のモジュールのもの
    /// （`c.conv[int](1)` を具体化と読む・open_bugs.md #36）。
    template_methods: HashSet<String>,
    /// 最上位の `import` 文が読み込んだモジュールごとの、テンプレートを指す名前（[`crate::template_imports`]）。
    imported_templates: crate::template_imports::ModuleExports,
    /// 最上位の `import` 文が束縛した trait（`class D(tm.Named)`・open_bugs.md #38）。
    imported_traits: crate::trait_home::ImportedTraits,
    /// このファイルで変数として束縛する名前（`x[..](..)` を添字の呼び出しと読むか・open_bugs.md #84・`subscript_call.rs`）。
    known_variables: HashSet<String>,
    /// `reflect` が利用者の名前である範囲（`tokens` の番号・`parser/reflect.rs`）。
    own_reflect: Vec<std::ops::Range<usize>>,
    /// 変数としても、関数・クラスなどとしても束縛する名前。
    ambiguous_names: HashSet<String>,
    /// クラス・trait・`enum` などの名前（`C`・import した `m.C`）。メンバーの `C.reg[k]()` は添字の呼び出し（open_bugs.md #149）。
    known_classes: HashSet<String>,
    /// `import` したモジュールの名前（`^p.Engine` の `p.` を宣言の名前と読む）
    meta_modules: crate::module_names::ModuleNames,
    /// Names declared with `protocol` — instantiation of these is a parse-time error.
    known_protocols: HashSet<String>,
    /// 現在パース中のファイルのディレクトリ（相対 import の起点・[`crate::module_path`]）。
    source_dir: PathBuf,
    /// `source_dir` が**ファイルのディレクトリとして与えられたか**（`Parser::new` の `Some`）。
    ///
    /// ⚠ 与えられなかった（テスト・メタ関数の部分ソース）ときは、import 文に
    ///   探索の起点を**載せない**（`ImportOrigin::base_dir` が `None`）。実行時はそのとき
    ///   登録済みの探索先（`Interpreter::python_search_dirs`）を使う。`.`（CWD）を起点として
    ///   載せると、テストが登録した探索先が使われなくなる。
    has_source_dir: bool,
    /// メインエントリーファイルのディレクトリ。サブパーサにも変更せず引き継がれる。
    ///
    /// **ドット無しの import の探索先**（CPython の `sys.path[0]`・[`crate::module_path`]）で、
    /// **モジュールの名前の基準**（`pkg.util`・[`crate::module_path::root_relative_name`]）でもある。
    /// ⚠ 2026-10-02 午前の版（フェーズ 1）では探索先から外していたが、CPython 準拠（フェーズ 4）で
    ///   ドット無しの import の唯一の探索先（言語ごとの外部の探索先を除く）になった。
    root_dir: PathBuf,
    /// モジュールキャッシュ: (lang, 解決済みパス) → 変換済み tl AST。
    /// パース時に同じモジュールを複数回読み込まないために使用する。
    module_cache: HashMap<(String, PathBuf), Vec<Stmt>>,
    /// `import[py]` の型スタブの元（絶対のモジュール名 `a.b` → 宣言と import の表・見つからなければ `None`）。再エクスポートを
    /// たどるときに、同じモジュールを探し直したり読み直したりしないための領域（pandas_import_plan.md の 1-3）。
    /// ⚠ モジュールの名前で引く: ファイルの場所で引くと、引く前に毎回探索先を探す（pandas で 1 秒近くかかった）。ドット無しの
    ///   名前の探索先はエントリのディレクトリと外部の探索先で、どのサブパーサからでも同じ。
    /// **サブパーサと共有する**（`module_names` と同じ扱い）。
    py_raw_stubs: std::rc::Rc<std::cell::RefCell<HashMap<String, Option<std::rc::Rc<crate::parser::py_import_links::PyRawStub>>>>>,
    /// 循環 import 検出用: 現在読み込み中のモジュールパスのセット。
    loading: HashSet<PathBuf>,
    /// ファイル ↔ モジュール名の対応表（[`crate::module_path::ModuleNames`]）。
    /// **サブパーサと共有する**（プログラム全体で 1 つ。`node_counter` と同じ扱い）。
    module_names: std::rc::Rc<std::cell::RefCell<crate::module_path::ModuleNames>>,
    /// 入口が `.arc` か（サブパーサにも引き継ぐ）。真なら `import[ar]` も、`.ar` が無ければ `.arc` を読む: 単独で動くプログラムの
    /// フォルダには `.ar` を置かない（full_compile_plan.md 2-3）。
    pub(crate) compiled_entry: bool,
    /// エラーに出すファイル名の基準（絶対パスのディレクトリ・サブパーサにも引き継ぐ）。`Some` なら、import したモジュールの名前を
    /// ここからの相対にする（作業ディレクトリによらない）。`None` なら探索したパスのまま（`arrow x.ar`）。付属 DLL が入口の
    /// ディレクトリを入れる（full_compile_plan.md 3-3）。
    pub(crate) shown_root: Option<PathBuf>,
    /// 単独で動くプログラムのビルドの間だけ `Some`: 読んだモジュールの記録（[`imports::StandaloneScan`]・サブパーサと共有する）。
    #[cfg(not(feature = "editor"))]
    pub(crate) standalone: Option<std::rc::Rc<std::cell::RefCell<imports::StandaloneScan>>>,
    /// 今の文の**前に**置く文（CPython 準拠・2026-10-02）。`import a.b.c` は先にパッケージ `a` と
    /// `a.b` を読み込む（束縛しない `Stmt::Import` を足す）。`parse_program` が最上位の文の前へ並べる。
    /// ⚠ import は最上位にしか書けない（10-16）ので、溜めるのも出すのも最上位だけ。
    pending_stmts: Vec<Stmt>,
    /// AST 型解決層の node-id 採番カウンタ（タスク #16・段階(a)）。annotatable な Expr を
    /// 構築するたびに `next_node_id()` で採番する。
    ///
    /// **サブパーサと共有してプログラム全体で一意にする**（設計判断 C1「グローバル採番」）。
    /// per-module 採番だと import 先モジュールの node-id がメインと衝突し、
    /// 消費側が**別モジュールの注釈を読んでしまう**。VM の型特化のように実行時フォールバックが
    /// ある消費者は結果が変わらないが、FFI 境界検査のように注釈を信頼する消費者では
    /// **誤検知（正しい値を型不一致と報告）**になる。実際に再現したため共有へ変更した。
    node_counter: std::rc::Rc<std::cell::Cell<u32>>,
    /// エディタ用の位置情報テーブル（`editor` feature 専用・[editor_index] 参照）。
    /// 通常ビルドではフィールドごと存在しない。
    #[cfg(feature = "editor")]
    editor: editor_index::EditorIndex,
    /// 読み込めなかった import で止まらず、その文のエラーとして控えて続けるか（`editor` 専用・
    /// [`Self::try_import`]）。**解析するドキュメント自身のパーサだけ**が立てる（[`Self::reuse_modules`]）。
    ///
    /// ⚠ import 先のモジュールを読む子パーサは立てない。立てると、import 先の中の未解決の import が
    ///   その子パーサの中で控えられたまま捨てられ、**黙って型情報が落ちる**（D-4 の禁止事項）。
    ///   子はエラーを返し、ドキュメントの import 文のエラーとして控えられる。
    #[cfg(feature = "editor")]
    recover_imports: bool,
}

impl Parser {
    /// パーサを初期化する。
    ///
    /// 組み込みの `Error` トレイトを `known_traits` に事前登録し、
    /// ユーザー定義クラスが `Error` を継承できるようにする。
    ///
    /// # 引数
    /// - `tokens`: レキサが生成したトークン列（`Spanned` の `Vec`）
    /// - `source_dir`: .ar ファイルのディレクトリ（import の第一検索先）
    ///
    /// # 戻り値
    /// 初期化済みの `Parser` インスタンス
    pub fn new(tokens: Vec<Spanned>, source_dir: Option<PathBuf>) -> Self {
        // 組み込み `Error` トレイトを事前登録する。
        // フィールド: message（let・必須）、code_context/file（mut・デフォルトあり）、line/col（mut・デフォルトあり）
        let mut known_traits: HashMap<String, TraitInfo> = HashMap::new();
        known_traits.insert(
            "Error".to_string(),
            TraitInfo {
                template_params: vec![],
                virtual_methods: vec![],
                default_methods: vec![],
                deferred: false,
                fields: vec![
                    (
                        "message".to_string(),
                        FieldKind::Let,
                        "str".to_string(),
                        false,
                    ),
                    (
                        "code_context".to_string(),
                        FieldKind::Mut,
                        "str".to_string(),
                        true,
                    ),
                    ("file".to_string(), FieldKind::Mut, "str".to_string(), true),
                    ("line".to_string(), FieldKind::Mut, "int".to_string(), true),
                    ("col".to_string(), FieldKind::Mut, "int".to_string(), true),
                ],
            },
        );
        let has_source_dir = source_dir.is_some();
        let resolved = source_dir.unwrap_or_else(|| PathBuf::from("."));
        // ⚠⚠ **テンプレート名はパースを始める前に全部集める**（タスク 9.7）。
        //    以前は `parse_class_def` が到達した時点で 1 つずつ登録していたので、
        //    **宣言より前に書いた注釈では型引数が黙って捨てられていた**（実測）:
        //      fn use_it(b: Box[int]) -> int:   # ← `[int]` が消え `Box` になる
        //      class Box[T]: ...                #   （宣言はこの後）
        //    さらに `trait X[T]` は**登録すらされていなかった**（class だけ登録していた）。
        let known_templates = Self::scan_template_names(&tokens);
        let template_methods = Self::scan_template_methods(&tokens);
        let (known_variables, ambiguous_names) = Self::scan_variable_names(&tokens);
        let known_classes = Self::scan_class_names(&tokens);
        let own_reflect = reflect::own_ranges(&tokens);
        let tokens_rc = std::sync::Arc::new(tokens);
        Self {
            tokens: std::sync::Arc::clone(&tokens_rc),
            main_tokens: tokens_rc,
            pos: 0,
            known_traits,
            class_or_trait_depth: 0,
            self_value: false,
            metafn_depth: 0,
            metafn_placing: None,
            block_depth: 0,
            call_arg_depth: 0,
            known_new_types: HashSet::new(),
            aliases: HashMap::new(),
            known_templates,
            template_methods,
            imported_templates: Default::default(),
            imported_traits: Default::default(),
            known_variables,
            own_reflect,
            ambiguous_names,
            known_classes,
            meta_modules: Default::default(),
            known_protocols: HashSet::new(),
            source_dir: resolved.clone(),
            has_source_dir,
            root_dir: resolved,
            module_cache: HashMap::new(),
            py_raw_stubs: std::rc::Rc::default(),
            loading: HashSet::new(),
            module_names: std::rc::Rc::default(),
            compiled_entry: false,
            shown_root: None,
            #[cfg(not(feature = "editor"))]
            standalone: None,
            pending_stmts: Vec::new(),
            node_counter: std::rc::Rc::new(std::cell::Cell::new(0)),
            #[cfg(feature = "editor")]
            editor: editor_index::EditorIndex::new(),
            #[cfg(feature = "editor")]
            recover_imports: false,
        }
    }

    /// import の探索の起点（ドット無し）とモジュールの名前の基準を、入口のディレクトリ `dir` にする。入口でないモジュールを、入口から
    /// import したときと同じ名前・同じ探索で読むとき（単独で動くプログラムのビルド・full_compile_plan.md 2-3）。
    pub fn set_root_dir(&mut self, dir: PathBuf) {
        self.root_dir = dir;
    }

    /// トークン列を 1 度走査して `class X[...]` / `trait X[...]` の **X** を集める
    /// （タスク 9.7）。
    ///
    /// ⚠ **パース順に依存しないことがこの関数の存在理由。** 型注釈は宣言より前に
    /// 現れうるので、逐次登録では「そのときまだ知らない」テンプレートが出る。
    /// ⚠ 走査するのは自分のトークン列だけ。import 先のテンプレートは含まれない
    /// （別ファイルは別 `Parser` が読む）。それらの `Base[Args]` は
    /// [`Self::parse_type_expr`] が「型引数を取らない型」として弾く。
    fn scan_template_names(tokens: &[Spanned]) -> HashSet<String> {
        let mut set = HashSet::new();
        for w in tokens.windows(3) {
            if matches!(w[0].token, Token::Class | Token::Trait)
                && matches!(w[2].token, Token::LBracket)
            {
                if let Token::Ident(n) = &w[1].token {
                    set.insert(n.clone());
                }
            }
        }
        set
    }

    /// 宣言に元のソースの範囲を付ける（タスク 4-7）。`start` は宣言の先頭位置。
    ///
    /// ⚠ 付けるのは**まだ付いていない**ものだけ。`!装飾子` の中の宣言は内側の
    /// 呼び出しで既に付いていて、外側（装飾子行を含む範囲）で上書きしてはいけない
    /// ——`.code()` が装飾子行ごと返すと、置き直したときに装飾子が二重にかかる。
    /// 文に**文の位置**（先頭のトークンの位置）を付ける（フェーズ10 10-17・[`crate::ast::Stmt::position`]）。
    ///
    /// ⚠ `parse_stmt` の入口の 1 箇所で付ける（各文の構文解析は位置を空で作る）。
    pub(crate) fn attach_position(&self, stmt: &mut crate::ast::Stmt, start: usize) {
        if let Some(t) = self.tokens.get(start) {
            stmt.fill_position(&t.span);
        }
    }

    pub(crate) fn attach_src(&self, stmt: &mut crate::ast::Stmt, start: usize) {
        use crate::ast::{SrcRange, Stmt};
        let range = || {
            Some(SrcRange { tokens: std::sync::Arc::clone(&self.main_tokens), start, end: self.pos })
        };
        match stmt {
            Stmt::FnDef { src, .. }
            | Stmt::GenDef { src, .. }
            | Stmt::ClassDef { src, .. }
            | Stmt::TraitDef { src, .. }
            | Stmt::EnumDef { src, .. }
            | Stmt::NewTypeDef { src, .. }
            | Stmt::MetaFnDef { src, .. }
            | Stmt::Field { src, .. } => {
                if src.is_none() {
                    *src = range();
                }
            }
            _ => {}
        }
    }

    /// この `Parser` が使っている node-id カウンタ（設計書 §0.3 / タスク 2-1）。
    ///
    /// ⚠⚠ **node-id はプログラム全体で一意**でなければならない。per-module 採番にしたら
    /// **別モジュールの注釈を読んでしまい、FFI 境界検査で誤検知が実際に再現した**
    /// （`node_counter` の doc）。⇒ 展開器が置いたコードも**同じカウンタから採番する**。
    pub(crate) fn node_counter(&self) -> std::rc::Rc<std::cell::Cell<u32>> {
        std::rc::Rc::clone(&self.node_counter)
    }

    /// 拡張（`editor`）: 前回までの解析で読み込んだ import 先のモジュールを引き継いで解析する
    /// （editor_import_resolution_plan.md D-2）。読み込めなかった import では止まらない（[`Self::try_import`]）。
    ///
    /// - `modules` … [`Self::take_module_cache`] で取り出したもの（**同じエントリのディレクトリ**の解析の
    ///   もの。モジュールの名前はエントリのディレクトリで決まる・[`crate::module_path`]）
    /// - `last_node_id` … `modules` の AST が使った node-id の最大値。このファイルの node-id はその次から振る
    ///   （衝突すると、型検査の注釈を別のモジュールの式のものと取り違える・`ar_modules.rs` の
    ///   `node_counter` の注意と同じ理由）
    #[cfg(feature = "editor")]
    pub fn reuse_modules(&mut self, modules: HashMap<(String, PathBuf), Vec<Stmt>>, last_node_id: u32) {
        self.module_cache = modules;
        self.node_counter.set(last_node_id);
        self.recover_imports = true;
    }

    /// 拡張（`editor`）: この解析で読み込んだ（と引き継いだ）import 先のモジュール。
    #[cfg(feature = "editor")]
    pub fn take_module_cache(&mut self) -> HashMap<(String, PathBuf), Vec<Stmt>> {
        std::mem::take(&mut self.module_cache)
    }

    /// このパーサの node-id を、**どの注釈表にも載らない範囲**（2^31 から）で振る（known_bugs.md #50）。
    ///
    /// 処理系が内部で読む Arrow のコード（デバッガの式）は型検査を通らず、実行するプログラムの注釈表で
    /// コンパイルされる。番号が 1 からだと、プログラムの先頭の式の注釈（型・「不変の経路」のフラグなど）を取り違える。
    /// 展開も通らないので、`reflect` は利用者の名前と読む。
    /// ⚠ パースを始める前に呼ぶこと。
    pub(crate) fn use_detached_node_ids(&mut self) {
        self.node_counter.set(1 << 31);
        self.set_own_reflect();
    }

    /// パース中に集めた trait の宣言情報（タスク 2-4）。
    ///
    /// ⚠ 展開器がクラス本体の仕上げ（`finalize_class_body`）を走らせるのに要る。
    /// 装飾子でメンバーが増えたクラスは、**展開後に**自動 `__init__` 生成と
    /// trait デフォルト実装の注入をやり直す必要がある。
    pub(crate) fn known_traits(&self) -> std::collections::HashMap<String, TraitInfo> {
        self.known_traits.clone()
    }

    /// 展開器が置いたコードのクラスが継げる trait を渡す（置いた所で見えている宣言と `import`）。パースを始める前に呼ぶ。
    pub(crate) fn set_known_traits(&mut self, known: std::collections::HashMap<String, TraitInfo>, imported: crate::trait_home::ImportedTraits) {
        self.known_traits.extend(known);
        self.imported_traits = imported;
    }

    /// 展開器が置いたコードから見えるモジュールの名前を渡す。パースを始める前に呼ぶ。
    pub(crate) fn set_meta_modules(&mut self, names: crate::module_names::ModuleNames) {
        self.meta_modules = names;
    }

    /// `reflect` を、メタ関数の外のどこでも利用者の名前と読む。パースを始める前に呼ぶ。
    pub(crate) fn set_own_reflect(&mut self) {
        self.own_reflect = vec![0..usize::MAX];
    }

    /// 展開器が置いたコードから見えるテンプレートと、テンプレートのメソッドの名前を渡す。パースを始める前に呼ぶ。
    pub(crate) fn set_known_templates(&mut self, templates: Vec<String>, methods: &HashSet<String>) {
        self.known_templates.extend(templates);
        self.template_methods.extend(methods.iter().cloned());
    }

    /// node-id カウンタを差し替える（設計書 §0.3 / タスク 2-1）。
    ///
    /// ⚠ **パースを始める前に呼ぶこと。** 途中で差し替えると採番が飛ぶ。
    /// ⚠ import のサブパーサが `sub.node_counter = self.node_counter.clone()` としているのと
    /// 同じことを、`src/parser/` の外（展開器）からできるようにしたもの。
    pub(crate) fn set_node_counter(&mut self, counter: std::rc::Rc<std::cell::Cell<u32>>) {
        self.node_counter = counter;
    }

    /// AST 型解決層の node-id を1つ採番する（タスク #16）。1 始まり（0 = 未採番）。
    /// カウンタはサブパーサと共有しているので、プログラム全体で一意になる。
    fn next_node_id(&mut self) -> u32 {
        let next = self.node_counter.get() + 1;
        self.node_counter.set(next);
        // `editor` のときだけ、この node-id が指す式の位置を控える。採番は式を読み終えた
        // 直後に行われるので、直前に消費したトークンがその式の末尾を指す。
        // `Expr::Ident` では末尾＝識別子そのものなので、hover の主用途にはこれで足りる。
        self.note_node_span(next);
        next
    }

    /// 現在位置のトークンへの参照を返す。
    /// トークン列を超えた場合は `Token::Eof` を返す。
    fn current(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .map(|s| &s.token)
            .unwrap_or(&Token::Eof)
    }

    /// 現在位置の `n` 個先のトークン。トークン列を超えた場合は `Token::Eof` を返す。
    fn peek_at(&self, n: usize) -> &Token {
        self.tokens.get(self.pos + n).map(|s| &s.token).unwrap_or(&Token::Eof)
    }

    /// 現在位置の1つ先（先読み1トークン）への参照を返す。
    /// トークン列を超えた場合は `Token::Eof` を返す。
    fn peek1(&self) -> &Token {
        self.tokens
            .get(self.pos + 1)
            .map(|s| &s.token)
            .unwrap_or(&Token::Eof)
    }

    /// 現在位置のトークンの `Span`（ファイル名・行・列）を返す。
    /// トークン列を超えた場合は `Span::unknown()` を返す。
    /// 現在位置の `Spanned` トークンを複製して返す（`code:` ブロックが
    /// 中身を**パースせずトークン列のまま**保持するために使う・メタ関数 1-1）。
    pub(crate) fn spanned_at_pos(&self) -> crate::token::Spanned {
        self.tokens[self.pos].clone()
    }

    pub(crate) fn current_span(&self) -> Span {
        self.tokens
            .get(self.pos)
            .map(|s| s.span.clone())
            .unwrap_or_else(Span::unknown)
    }

    /// 現在位置を1つ進める。トークン列の末尾では何もしない。
    fn advance(&mut self) {
        if self.pos < self.tokens.len() {
            self.pos += 1;
        }
    }

    /// 現在のトークンが `expected` と一致すれば消費して `Ok(())` を返す。
    ///
    /// # エラー
    /// 一致しない場合は「expected `X`, got `Y`」形式のエラー文字列を返す。
    fn eat(&mut self, expected: &Token) -> Result<(), String> {
        if self.current() == expected {
            self.advance();
            Ok(())
        } else {
            Err(format!("expected `{}`, got `{}`", expected, self.current()))
        }
    }

    /// 暗黙の束縛の前の `mut`（`for mut x in ..`・`except E as mut e`・pandas_import_plan.md の D-11・2-10）があれば消費して
    /// `true` を返す。
    fn eat_mut_marker(&mut self) -> bool {
        if *self.current() == Token::Mut {
            self.advance();
            true
        } else {
            false
        }
    }

    /// 改行・インデント・デデントをまとめてスキップする。
    /// ブロック境界をまたぐ前後のクリーンアップに使用する。
    fn skip_newlines(&mut self) {
        while matches!(self.current(), Token::Newline | Token::Indent | Token::Dedent) {
            self.advance();
        }
    }

    /// 文（クラスのメンバー・列挙のメンバーも）を読み終えた位置が、文の終わりか: 改行・ブロックの終わり・ファイルの終わり。
    /// 違えばエラー（1 行に文を並べて書けない・open_bugs.md の #20・2026-12-23 の決定）。
    ///
    /// ⚠ ブロックを持つ文（`if` / `fn` / `let x = block: ..`）は自分の `Dedent` まで読むので、直前のトークンを見る。
    /// ⚠ 括弧を開いている間の改行は lexer がトークンにしないので、括弧の中で何行に分けて書いても 1 つの文のまま。
    /// ⚠ `;` は区切りではない（以前は黙って読み飛ばした。`let x = 1 let y = 2` も 2 つの文として通った）。
    fn expect_stmt_end(&self) -> Result<(), String> {
        let ends = |t: &Token| matches!(t, Token::Newline | Token::Dedent | Token::Eof);
        if ends(self.current()) || self.tokens[..self.pos.min(self.tokens.len())].last().is_some_and(|t| ends(&t.token)) {
            return Ok(());
        }
        Err(match self.current() {
            Token::Semicolon => "`;` does not separate statements; write each statement on its own line".to_string(),
            tok => format!("expected a newline after the statement, got `{tok}`; write each statement on its own line"),
        })
    }
}
