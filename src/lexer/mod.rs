/// 字句解析器モジュール。
///
/// ソーステキストをトークン列（`Vec<Spanned>`）に変換する `Lexer` と、
/// それを支援するサブモジュール群で構成される。
///
/// ## サブモジュール
/// - `scan`    — `Lexer` 本体（インデント処理・トークン生成ループ）
/// - `chars`   — `Cursor`: ソースの文字の列と読み取り位置（`ch()` / `ch1()` / `bump()` 等）
/// - `keyword` — 識別子・キーワード・複合キーワードの解析
/// - `literal` — 文字列・数値リテラルの解析（f-string・raw 文字列・基数表現を含む）
/// - `fstring_scan` — f-string の置換フィールドの終わりを探す（構文解析の書式指定の分割と共有する）
/// - `symbol`  — 演算子・区切り記号トークンの解析
/// - `math`    — `m"..."` / `$...$` 数学文字列の LaTeX-like 表記を Unicode に変換するユーティリティ
/// - `editor_tokens` — （`editor` feature 専用）トークンの**範囲**をエディタへ渡す層。
///   VS Code 拡張から自前の字句解析（正規表現 + `maskLine`）を消すために存在する。
mod chars;
#[cfg(feature = "editor")]
pub mod editor_tokens;
mod fstring_scan;
mod keyword;
mod literal;
mod math;
mod scan;
mod symbol;

#[cfg(any(test, feature = "editor"))]
pub use keyword::KEYWORDS;
pub(crate) use fstring_scan::{field_end, string_end, trait_access_follows};
pub use scan::Lexer;
