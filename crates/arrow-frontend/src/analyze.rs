//! ソース 1 本を lex → parse → type_check して、エディタが必要とする情報を JSON で返す。
//!
//! ここは**判断をしない**層である。型が何か・その名前がどのスコープに属するかは、
//! すべて `parser` / `type_check` の答えをそのまま転記する。エディタ固有の推測を
//! ここに足すと、「拡張だけ解釈がずれる」という元の問題が再発する。
//!
//! # 出力に含まれるもの
//!
//! | キー | 供給元 | 拡張側の用途 |
//! |---|---|---|
//! | `diagnostics` | `TypeChecker` のエラー・警告 | Diagnostics |
//! | `symbols`     | `parser::editor_index` の宣言表（型は型検査器の束縛の記録 `BindingRecord`） | Hover / Inlay / Go-to-def / Semantic tokens |
//! | `scopes`      | 同上のスコープ木 | Completion（可視名の絞り込み） |
//! | `exprTypes`   | `editor_index.node_spans` × `AstAnnotations` | Hover（式の推論型）/ Inlay |
//! | `uses`        | `editor_index.node_spans` × 型検査器の `NameUse`（使っている位置 → 束縛） | Hover / Go-to-def（name_scope_plan.md の 2-2） |
//! | `typeRefs`    | `editor_index.type_refs`（`parse_type_expr` が控えた型位置） | Semantic tokens / Hover（型名を関数と誤認させない） |
//! | `tokens`      | `lexer::editor_tokens`（トークンの範囲＋コメント） | Semantic tokens / 語の特定 / レシーバ判定 / 呼び出し文脈 |
//! | `metaFns`     | 字句の列 | メタ関数の中だけの補完・ホバー |
//! | `members`     | AST のクラス/トレイト/列挙本体 ＋ **import した名前空間** | `.` 補完 |
//!
//! ⚠ 構文エラーがあっても、エラーの文の行を差し替えて読み直せたら（`recover_parse`・open_bugs.md #68）宣言・型・スコープも
//!   今のテキストのものを返す（`recovered: true`）。
//!
//! ⚠ `tokens` だけは **`ok: false` のときも現在のテキストのもの**を返す。
//!   `Lexer::tokenize()` は失敗しないので構文エラー中でも正しく、拡張が
//!   lastGood（古いテキスト）の位置を今のバッファに当てずに済む。
//!
//! ⚠ 位置はすべて **0 始まり・列は UTF-16 コードユニット**（VS Code の `Position` と同じ）。
//!   `Span` は 1 始まり・文字単位なので、変換は [`Utf16Cols`] が 1 箇所で行う。

mod diagnostics;
mod members;
mod recover;
mod tables;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;

use serde_json::{json, Map, Value};

use crate::ast::Stmt;
use crate::lexer::editor_tokens::tokenize_with_spans;
use crate::parser::Parser;
use crate::token::{Span, Spanned};
use crate::type_check::TypeChecker;

use diagnostics::has_unloaded_import;
use members::{add_meta_members, collect_members, collect_module_members};
use recover::recover_parse;

/// import 先のモジュール（パースした AST）。鍵は `Parser` のキャッシュと同じ `(言語, 絶対パス)`。
type Modules = HashMap<(String, PathBuf), Vec<Stmt>>;

/// 前回までの解析で読み込んだ import 先のモジュール（editor_import_resolution_plan.md D-2）。
///
/// 打鍵ごとに解析し直すのは**編集中のドキュメントだけ**で、import 先は一度読んだら保持する（一般的な
/// コード解析器と同じ）。ホストが import 先になりうるファイルの変更を知らせたら（[`invalidate_modules`]）
/// すべて捨てる。
struct ModuleStore {
    /// エントリのディレクトリ（解析するドキュメントのディレクトリ）ごと。モジュールの名前はエントリの
    /// ディレクトリで決まる（`pkg.util`・`crate::module_path`）ので、別のディレクトリの解析と AST を共有しない。
    by_root: HashMap<PathBuf, Modules>,
    /// 保持しているモジュールの AST が使った node-id の最大値。次の解析はその次から振る
    /// （`Parser::reuse_modules`）。
    last_node_id: u32,
}

thread_local! {
    static MODULES: RefCell<ModuleStore> =
        RefCell::new(ModuleStore { by_root: HashMap::new(), last_node_id: 0 });
}

/// 保持している import 先のモジュールをすべて捨てる（ホストが import 先になりうるファイルの変更を
/// 知らせたとき・`wasm::ar_invalidate_modules`）。
pub fn invalidate_modules() {
    MODULES.with(|m| {
        let mut m = m.borrow_mut();
        m.by_root.clear();
        // ⚠ 0 に戻してよいのは、node-id を使っている AST が 1 つも残らないから。
        m.last_node_id = 0;
    });
}

/// トークン列を構文解析する。import 先のモジュールは前回までの解析のものを使い（`ModuleStore`・`Parser::reuse_modules`）、
/// 読めなかった import では止まらない。
///
/// 新しく読み込んだモジュールは、解析が通ったときに保持する。`keep_always` なら構文のエラーで止まったときも保持する。
fn parse_with_modules(
    tokens: Vec<Spanned>,
    source_dir: &Option<PathBuf>,
    root: &PathBuf,
    keep_always: bool,
) -> (Parser, Result<Vec<Stmt>, String>) {
    let mut parser = Parser::new(tokens, source_dir.clone());
    reuse_modules(&mut parser, root);
    let parsed = parser.parse_program();
    if keep_always || parsed.is_ok() {
        let last_node_id = parser.node_counter().get();
        keep_modules(&mut parser, root.clone(), last_node_id);
    }
    (parser, parsed)
}

/// 解析の前: `root` の解析で保持しているモジュールを `parser` に引き継ぐ。
fn reuse_modules(parser: &mut Parser, root: &PathBuf) {
    MODULES.with(|m| {
        let m = m.borrow();
        let modules = m.by_root.get(root).cloned().unwrap_or_default();
        parser.reuse_modules(modules, m.last_node_id);
    });
}

/// 解析の後: この解析で新しく読み込んだモジュールを保持する。
///
/// ⚠ 新しいものが無ければ node-id の最大値は**進めない**。進めると、打鍵ごとにドキュメントの node-id の
///   分だけ増え続ける（u32 を使い切る）。
fn keep_modules(parser: &mut Parser, root: PathBuf, node_counter: u32) {
    let modules = parser.take_module_cache();
    MODULES.with(|m| {
        let mut m = m.borrow_mut();
        let known = m.by_root.get(&root);
        let added = modules.keys().any(|k| !known.is_some_and(|known| known.contains_key(k)));
        if added {
            m.by_root.insert(root, modules);
            m.last_node_id = m.last_node_id.max(node_counter);
        }
    });
}

/// ANSI エスケープシーケンス（`ESC [ … m`）を取り除く。
///
/// `StaticTypeError::detail_str()` は端末表示用に色を埋め込んで返す。エディタでは
/// そのまま出すと制御文字が見えてしまうので、**出力側で落とす**。
/// 検査器の側を変えないのは、端末出力がゲート（`compare_outputs.ps1` 等）の比較対象
/// だからで、色を消すと既存の基準がすべてずれる。
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        // `ESC [` に続く終端文字（`m` 等、0x40..=0x7E）までを読み捨てる。
        if chars.next() != Some('[') {
            continue;
        }
        for c in chars.by_ref() {
            if ('\u{40}'..='\u{7e}').contains(&c) {
                break;
            }
        }
    }
    out
}

/// 行ごとの「文字インデックス → UTF-16 オフセット」変換表。
///
/// # なぜ要るのか
///
/// `Span.col` は**文字（Unicode スカラ値）単位**だが、VS Code の `Position.character` は
/// **UTF-16 コードユニット単位**。BMP 内の文字しかない行では一致するので今まで表面化して
/// いなかったが、絵文字などサロゲートペアが 1 つでも行にあると以降の列が 1 ずつずれる。
///
/// 拡張が自前の走査（TypeScript は最初から UTF-16 で動く）をやめて**この JSON の位置だけ**を
/// 信じるようになると、ここが唯一の真実源になる。だから変換をこの 1 箇所に置く。
struct Utf16Cols {
    /// `lines[line][char_idx]` = その行頭からの UTF-16 オフセット。
    /// 末尾に行全体の長さを 1 つ余分に持つので、終端位置の変換にも使える。
    lines: Vec<Vec<usize>>,
}

impl Utf16Cols {
    fn new(source: &str) -> Self {
        let mut lines = Vec::new();
        for line in source.split('\n') {
            let mut offsets = Vec::with_capacity(line.chars().count() + 1);
            let mut acc = 0usize;
            for ch in line.chars() {
                offsets.push(acc);
                acc += ch.len_utf16();
            }
            offsets.push(acc);
            lines.push(offsets);
        }
        Self { lines }
    }

    /// 1 始まりの (行, 文字列) を、0 始まりの (行, UTF-16 列) へ直す。
    fn to_vscode(&self, line: usize, col: usize) -> (usize, usize) {
        let l = line.saturating_sub(1);
        let c = col.saturating_sub(1);
        let utf16 = self
            .lines
            .get(l)
            .and_then(|offsets| offsets.get(c).copied())
            // 表の外（行末より後ろ）は行の全長に丸める。位置不明で落とすよりまし。
            .or_else(|| self.lines.get(l).and_then(|o| o.last().copied()))
            .unwrap_or(c);
        (l, utf16)
    }
}

/// 1 始まりの行・列を VS Code の 0 始まり・UTF-16 列へ直す。変換はここ 1 箇所だけで行う。
fn pos_json(cols: &Utf16Cols, line: usize, col: usize) -> Value {
    let (l, c) = cols.to_vscode(line, col);
    json!({ "line": l, "col": c })
}

/// `Span` を JSON に落とす。`line == 0` は「位置不明」なので `null`。
fn span_json(cols: &Utf16Cols, span: &Span) -> Value {
    if span.line == 0 {
        return Value::Null;
    }
    pos_json(cols, span.line, span.col)
}

/// 型注釈に書ける組み込みの型名の一覧（`wasm::ar_builtin_types`）。
///
/// `[{ "name": "list", "form": "list[T]", "doc": "リスト", "cAbi": null }, …]`。C ABI の型は `cAbi` に基底型名
/// （`"int"` / `"float"`）が入る。
pub fn builtin_types_json() -> String {
    let mut items: Vec<Value> = crate::type_check::BUILTIN_TYPE_NAMES
        .iter()
        .map(|t| json!({ "name": t.name, "form": t.form, "doc": t.doc, "cAbi": Value::Null }))
        .collect();
    items.extend(crate::ast::C_ABI_TYPES.iter().map(|(name, base)| {
        json!({ "name": name, "form": name, "doc": format!("C ABI の型（値は {base}）"), "cAbi": base })
    }));
    Value::Array(items).to_string()
}

/// 予約語だが構文が受け付けない語（書くと構文のエラー）。補完に出さない（[`keywords_json`]）。
const KEYWORDS_UNUSABLE: &[&str] = &["lambda", "template", "del", "global", "nonlocal", "with", "await", "assert"];

/// 文の先頭には来ない予約語（2 つの値の間・`for x in` / `import m as` の途中に来るもの）。[`keywords_json`] の `stmt`。
const KEYWORDS_NOT_STMT_START: &[&str] = &["and", "or", "in", "is", "as", "mustbe", "on", "off", "once"];

/// 文の途中（式の中・仮引数・`for` の対象・`from m import`）に来る予約語。[`keywords_json`] の `expr`。
const KEYWORDS_IN_EXPR: &[&str] = &[
    "True", "False", "None", "Undefined", "and", "or", "not", "in", "is", "if", "else", "for", "while", "match", "block",
    "mustbe", "async", "yield", "let", "mut", "const", "as", "from", "import", "code", "on", "off", "once", "Self", "Any",
    "Union", "Option", "Intersection",
];

/// メタ関数の語 1 つ（metafn_env_plan.md 7-3・metafn_syntax_plan.md 5-1）。
struct MetaWord {
    name: &'static str,
    /// ホバーに出す説明
    doc: &'static str,
    /// 補完に出す所: `inside`（メタ関数の中）・`argument`（その外の、呼び出しの実引数の中）・`top`（最上位の文の先頭）
    places: &'static [&'static str],
    /// 予約語でない語の、`stmt` と `expr`（[`keywords_json`]）
    soft: Option<(bool, bool)>,
}

const META_WORDS: &[MetaWord] = &[
    MetaWord {
        name: "meta",
        doc: "配置メタ関数を定義する。コンパイルのときに動き、`quote` したコードを、呼び出した所に置く。`@名前` と書いて宣言に付けられる",
        places: &["top"],
        soft: Some((true, false)),
    },
    MetaWord {
        name: "pre",
        doc: "純粋メタ関数を定義する。コンパイルのときに動き、`return` で値（`Code` のほかの型でもよい）を返す",
        places: &["top"],
        soft: Some((true, false)),
    },
    MetaWord {
        name: "reflect",
        doc: "`reflect(宣言)` は、前に宣言したクラス・関数などのメタ情報を作る。メタ関数の中か、メタ関数へ渡す実引数の中に書く",
        places: &["inside", "argument"],
        soft: Some((false, true)),
    },
    MetaWord {
        name: "code",
        doc: "`code:` の下に書いたコードを、実行せずに `Code` の値にする。中の `<! 式 !>` は、式の値を差し込む",
        places: &["inside"],
        soft: None,
    },
    MetaWord {
        name: "quote",
        doc: "`Code` を、メタ関数を呼び出した所（装飾子なら、付けた宣言の所）に置いて終わる。`quote code:` か `quote <Code の式>` と書く",
        places: &["inside"],
        soft: None,
    },
];

/// メタ関数の中だけで使える関数の宣言と、`@` の後に書ける組み込みの装飾子（`wasm::ar_meta_builtins`）。
///
/// `{ "source": "fn gensym(..) ..", "decorators": [{ "name": "checked", "doc": ".." }] }`。`source` は拡張が `ar_builtins` の本文と
/// 同じように解析する。
pub fn meta_builtins_json() -> String {
    let (source, decorators) = crate::meta_expand::builtins_for_editor();
    let decorators: Vec<Value> = decorators.iter().map(|(name, doc)| json!({ "name": name, "doc": doc })).collect();
    json!({ "source": source, "decorators": decorators }).to_string()
}

/// 補完に出す予約語の一覧（`wasm::ar_keywords`・open_bugs.md #86）。
///
/// `[{ "name": "let", "stmt": true, "expr": true }, …]`。一覧は字句解析器のもの（`lexer::KEYWORDS`）から構文が受け付けない語
/// （[`KEYWORDS_UNUSABLE`]）を除いたものと、予約語でない構文の語（[`META_WORDS`] の `soft`）。`stmt` は文の先頭に来るか、`expr` は
/// 文の途中に来るか。拡張は文の先頭では `stmt`、それ以外では `expr` の語を出す（型の位置では予約語を出さない。`None` / `Self` /
/// `Any` … は組み込みの型として出る）。`places` は出す所（[`MetaWord::places`]。どこでも出す語は `null`）、`doc` は説明。
pub fn keywords_json() -> String {
    let item = |name: &str, stmt: bool, expr: bool| {
        let about = META_WORDS.iter().find(|w| w.name == name);
        json!({ "name": name, "stmt": stmt, "expr": expr, "places": about.map(|w| w.places), "doc": about.map(|w| w.doc) })
    };
    let reserved = crate::lexer::KEYWORDS.iter().filter(|w| !KEYWORDS_UNUSABLE.contains(w));
    let reserved = reserved.map(|w| item(w, !KEYWORDS_NOT_STMT_START.contains(w), KEYWORDS_IN_EXPR.contains(w)));
    let soft = META_WORDS.iter().filter_map(|w| w.soft.map(|(stmt, expr)| item(w.name, stmt, expr)));
    Value::Array(reserved.chain(soft).collect()).to_string()
}

/// [`keywords_json`] の分類の表に書いた語が、どれも字句解析器の予約語であること（予約語を消したら表からも消す）。
#[cfg(test)]
mod keyword_class_tests {
    #[test]
    fn keyword_class_tables_name_lexer_keywords() {
        for table in [super::KEYWORDS_UNUSABLE, super::KEYWORDS_NOT_STMT_START, super::KEYWORDS_IN_EXPR] {
            for w in table {
                assert!(crate::lexer::KEYWORDS.contains(w), "`{w}` is not a lexer keyword");
            }
        }
        for w in super::META_WORDS {
            assert_eq!(crate::lexer::KEYWORDS.contains(&w.name), w.soft.is_none(), "`{}` is listed the wrong way", w.name);
        }
    }
}

#[cfg(test)]
mod imported_docstring_tests {
    /// import 先の型の宣言の docstring が、宣言表（`from .. import`）と名前空間のメンバー表（`import .. as tm`）に、字下げを
    /// 除いて入る（open_bugs.md #87 / #88 / #89）。enum は本体の文を持たないので `Stmt::EnumDef` の `doc` から読む。
    #[test]
    fn imported_type_docstrings_reach_symbols_and_members() {
        let dir = std::env::temp_dir().join(format!("arrow_imported_doc_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let module = "trait Named:\n    \"Named doc.\"\n    fn name(self) -> str:\n        ...\n\n\
                      enum Level:\n    \"\"\"Level doc.\n\n    Second.\"\"\"\n    Low\n\n\
                      protocol Sized2:\n    \"Sized doc.\"\n    fn size(self) -> int:\n        ...\n\n\
                      class Tag:\n    \"Tag doc.\"\n    let label: str\n";
        std::fs::write(dir.join("tdm.ar"), module).unwrap();
        let main = dir.join("main.ar");
        let text = super::analyze_file_json("from tdm import Level, Named\nimport tdm as tm\n", main.to_str().unwrap());
        std::fs::remove_dir_all(&dir).ok();
        let out: serde_json::Value = serde_json::from_str(&text).unwrap();
        let sym = |n: &str| out["symbols"].as_array().unwrap().iter().find(|s| s["name"] == n).cloned();
        assert_eq!(sym("Level").map(|s| s["doc"].clone()), Some("Level doc.\n\nSecond.".into()), "{text}");
        assert_eq!(sym("Named").map(|s| s["doc"].clone()), Some("Named doc.".into()), "{text}");
        let mem = |n: &str| out["members"]["tm"]["members"].as_array().unwrap().iter().find(|m| m["name"] == n).cloned();
        for (name, doc) in [("Level", "Level doc.\n\nSecond."), ("Named", "Named doc."), ("Sized2", "Sized doc."), ("Tag", "Tag doc.")] {
            assert_eq!(mem(name).map(|m| m["doc"].clone()), Some(doc.into()), "tm.{name}: {text}");
        }
    }
}

/// 組み込みの値（`str` / `list` / `dict` / `Result` …）のメソッドの表（`wasm::ar_builtin_methods`・open_bugs.md #66）。
///
/// `{ "str": { "params": [], "members": [Member, …] }, "list": { "params": ["T"], … }, … }`。`members` の形は解析結果の
/// `members` の表（`members_of_body`）と同じ。型変数（`params`）は拡張がレシーバの型の引数で置き換える。
/// 表は型検査器がメソッドの戻り値の型に使うもの（`type_check::builtin_method_sigs`）と同じ。
pub fn builtin_methods_json() -> String {
    use crate::type_check::builtin_method_sigs::{split_sig, BUILTIN_METHOD_TABLES};
    let mut out = Map::new();
    for t in BUILTIN_METHOD_TABLES {
        let members: Vec<Value> = t
            .methods
            .iter()
            .map(|(name, sig)| {
                let (params, ret) = split_sig(sig);
                let mut ps = vec![json!({ "name": "self", "label": "self", "type": Value::Null, "optional": false, "variadic": false })];
                ps.extend(params.into_iter().map(|p| {
                    json!({ "name": p.name, "label": p.label, "type": p.ty, "optional": p.optional, "variadic": p.variadic })
                }));
                json!({ "name": name, "kind": "method", "type": ret, "access": "public", "params": ps })
            })
            .collect();
        out.insert(t.kind.to_string(), json!({ "params": t.params, "members": members }));
    }
    Value::Object(out).to_string()
}

/// 解析結果を JSON 文字列で返す（ファイルに無いソース。import の探索の起点を持たない）。
///
/// `ok` が false のときは構文エラーがある（`parseError` / `parseErrorAt` は CLI と同じ最初のエラー）。
/// エラーの文を差し替えて読み直せたら（[`recover_parse`]・open_bugs.md #68）`recovered: true` で、`symbols` などは
/// **今のテキストの**ものが入る（型のエラーは出さない）。読み直せなければ `symbols` などは空配列で、拡張側は
/// **前回の結果を保持**して使う（入力途中は常に構文不正なので、そこで情報を全部消すと使いオブジェクトにならない）。
pub fn analyze_json(source: &str, filename: &str) -> String {
    analyze_impl(source, filename, None)
}

/// ファイル `path` のソースとして解析する（`analyze_json` と同じ JSON）。
///
/// CLI（`arrow <path>`・`src/lib.rs`）と同じく、`path` をファイル名に、その親を import の探索の起点
/// （`Parser::new` の `source_dir`）にする。⚠ wasm ではパスは `/D:/a/b.ar` の形
/// （`src/import_fs.rs` の「wasm 版のパスの形」）。
pub fn analyze_file_json(source: &str, path: &str) -> String {
    let source_dir = std::path::Path::new(path).parent().map(|p| p.to_path_buf());
    analyze_impl(source, path, source_dir)
}

fn analyze_impl(source: &str, filename: &str, source_dir: Option<PathBuf>) -> String {
    let cols = Utf16Cols::new(source);

    // 字句解析はトークン列と**その範囲**の両方を返す。範囲は拡張の着色・語の特定・
    // レシーバ判定に使う（そこから自前の正規表現走査を消すため）。
    let (tokens, token_spans) = tokenize_with_spans(source, filename);
    let meta_words = crate::parser::words_of_syntax(&tokens);
    let tokens_json = tables::tokens_json(&cols, &token_spans, &tokens, &meta_words);
    let meta_fns = tables::meta_fns_json(&cols, &tokens);

    let root = source_dir.clone().unwrap_or_else(|| PathBuf::from("."));
    let (mut parser, parsed) = parse_with_modules(tokens, &source_dir, &root, true);
    // 構文のエラーがあっても、エラーの文を差し替えて読み直せたら（`recover_parse`）その AST で解析を続ける
    // （open_bugs.md #68）。`parse_failure` はそのときの最初のエラー（CLI と同じ文面・位置）。
    let mut parse_failure: Option<(String, Value)> = None;
    let stmts = match parsed {
        Ok(stmts) => stmts,
        Err(e) => {
            // ⚠ `tokens` だけは**現在のテキストのもの**を返す。`Lexer::tokenize()` は
            //    失敗しないので、構文エラー中でも必ず正しい。ここを空にすると拡張は
            //    lastGood（古いテキスト）の位置を今のバッファに当てることになり、
            //    打っている最中ずっと色がずれる。
            // 失敗位置は**パーサが止まったトークン**。以前は拡張がエラー文字列を
            // 正規表現で読み直して波線を置いていた（`parse_program` が位置を人間向けの
            // 文章に埋めて捨てるため）。索引から取れば推測が消える。
            // ⚠ 読み込めなかった import を控えていたら、そちらを返す（open_bugs.md #72）。CLI は import の文で構文解析を止める
            //   ので、それより後ろの構文のエラーには届かない（控えた import は必ず構文のエラーより前）。以前は控えたエラーを捨て、
            //   後ろの構文のエラーだけを返していた（同じファイルで CLI と違うエラー）。
            let (message, pos) = match parser.editor_index().import_errors.first() {
                Some(((line, col), message)) => (message.clone(), (*line != 0).then_some((*line, *col))),
                None => (e, parser.editor_index().parse_error_pos),
            };
            let at = pos.map(|(l, c)| pos_json(&cols, l, c)).unwrap_or(Value::Null);
            if let Some((recovered, stmts)) = recover_parse(source, filename, &source_dir, &root, &parser) {
                parser = recovered;
                parse_failure = Some((strip_ansi(&message), at));
                stmts
            } else {
                return json!({
                    "ok": false,
                    "parseError": strip_ansi(&message),
                    "parseErrorAt": at,
                    "diagnostics": [],
                    "symbols": [],
                    "scopes": [],
                    "exprTypes": [],
                    "uses": [],
                    "typeRefs": [],
                    "tokens": tokens_json,
                    "metaFns": meta_fns,
                    "members": {},
                })
                .to_string();
            }
        }
    };

    // ⚠⚠ **メタ関数を展開してから型検査する**（設計書 D5・タスク 5-0）。CLI と同じ AST を検査しないと、
    //   展開で生えた宣言・装飾子が足したメンバー・置いたコードのエラーが**エディタにだけ見えず**、
    //   CLI と診断が食い違う（`compare_wasm_frontend` が守る不変条件）。
    //   メタ関数の構文を含まないプログラムは単相化だけ（展開の結果は同じで、展開用インタプリタを
    //   作る分だけ無駄）。単相化もしないと、具体化した本体のエラーがエディタにだけ出ない（2-8）。
    // ⚠ メタ関数が終わらない（`while True:`）と打つたびに解析が固まるので、展開中の VM は命令数に
    //   上限がある（`META_OPS_BUDGET`・CLI と同じ値）。
    // ⚠ 展開に失敗したら、CLI と同じく**型エラーは出さず** `MetaError` だけを出す（CLI は展開の失敗で
    //   止まり、型検査へ進まない。展開前の AST の型エラーは当てにならない）。ホバーなどの情報は
    //   展開前の AST（単相化だけしたもの）の型検査から取る。
    let counter = parser.node_counter();
    // ⚠ 読めなかった import（`ImportOrigin::unresolved`）があると、そのモジュールのメタ関数・`const` を
    //   使う展開は失敗する。CLI はその import で止まる（展開まで進まない）ので、展開の失敗は報告しない
    //   （import のエラーは出している）。
    let unloaded_import = has_unloaded_import(&stmts);
    // メタ関数の本体は、CLI と同じく展開の前に検査する。エラーがあれば CLI はそこで止まるので、展開の失敗も型のエラーも出さない
    // （metafn_env_plan.md 2-2）。
    // 本体の型は、ここで控えたものを使う（展開するとメタ関数は消える）。展開に失敗しても、構文のエラーから立ち直った解析でも出る（7-1）。
    let (mut body_errors, bodies) = crate::meta_expand::check_bodies_for_editor(&stmts);
    if unloaded_import {
        body_errors.clear();
    }
    let has_meta = crate::meta_expand::mentions_meta(&stmts);
    let (stmts, meta_error) = if has_meta {
        match crate::meta_expand::expand_program(
            stmts.clone(),
            std::rc::Rc::clone(&counter),
            parser.known_traits(),
        ) {
            Ok(out) => (out, None),
            Err(e) => (crate::meta_expand::monomorphize(stmts, counter).0, Some(e)),
        }
    } else {
        // ⚠ 単相化の失敗（具体化が終わらない・2-9）も CLI と同じく `MetaError`（3-3）。
        crate::meta_expand::monomorphize(stmts, counter)
    };
    let (errors, warnings, annotations, mut records) = TypeChecker::check_program_for_editor(&stmts);
    let first = records.bindings.len();
    records.bindings.extend(bodies.records.bindings);
    records.uses.extend(bodies.records.uses.into_iter().map(|mut u| {
        u.binding = u.binding.map(|b| b + first);
        u
    }));

    // 立ち直った解析（`parse_failure`）では型のエラーを出さない。CLI は構文のエラーで止まり型検査まで進まないので、出すと
    // CLI に無いエラーになる。差し替えた文が束縛した名前も無い（「定義されていない」が的外れに出る）。構文のエラーは
    // `parseError` で返す。
    let mut diagnostics: Vec<Value> = Vec::new();
    if parse_failure.is_none() {
        diagnostics = diagnostics::import_errors(&cols, filename, &parser.editor_index().import_errors);
        match &meta_error {
            // 読めなかった import による展開の失敗は報告しない（上の注意）。型エラーも出さない（展開前の AST のエラーは当てにならない）。
            Some(_) if unloaded_import => {}
            _ if !body_errors.is_empty() => {
                diagnostics.extend(diagnostics::type_errors(&cols, filename, &stmts, &body_errors, &[]));
            }
            Some(e) => diagnostics.push(diagnostics::meta_error(&cols, filename, e)),
            None => diagnostics.extend(diagnostics::type_errors(&cols, filename, &stmts, &errors, &warnings)),
        }
    }

    let index = parser.editor_index();
    let (bound, record_decls) = tables::bound_types(index, &records.bindings, filename);
    let mut members = Map::new();
    collect_members(&stmts, &mut members);
    // ⚠ **順番が効く**。名前空間は「空いている鍵」にだけ入るので、型名を先に確定させる
    //   （`collect_module_members` の doc）。
    collect_module_members(&stmts, &mut members);
    // 書きかけの文（`print(reflect(X).)`）は木に残らないので、字句も見る
    if has_meta || !meta_words.is_empty() {
        add_meta_members(&mut members);
    }

    let (parse_error, parse_error_at) = match parse_failure {
        Some((message, at)) => (Value::String(message), at),
        None => (Value::Null, Value::Null),
    };
    json!({
        // ⚠ 立ち直った解析も `ok: false`（構文のエラーがある）。`recovered: true` のときは宣言・型などが今のテキストの
        //   もの（エラーの文を差し替えて読み直したもの）で、拡張は `lastGood` の代わりにそれを使う（`getAnalysis`）。
        "ok": parse_error.is_null(),
        "recovered": !parse_error.is_null(),
        "parseError": parse_error,
        "diagnostics": diagnostics,
        "symbols": tables::symbols_json(&cols, index, &bound),
        "scopes": tables::scopes_json(index),
        "exprTypes": tables::expr_types_json(&cols, index, &annotations, &bodies.annotations),
        "uses": tables::uses_json(&cols, index, &records.uses, &record_decls),
        "typeRefs": tables::type_refs_json(&cols, index),
        "tokens": tokens_json,
        "metaFns": meta_fns,
        "parseErrorAt": parse_error_at,
        "members": Value::Object(members),
        "stmtCount": stmts.len(),
    })
    .to_string()
}
