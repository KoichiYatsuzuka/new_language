// ast/mod.rs — 抽象構文木（AST）の定義。
//
// - `auto_init` — 合成した `__init__` の判定
// - `cells` — ノードが持つ実行時のキャッシュと、解析の結果を焼き込むセル
// - `dependent` — 依存型の宣言と式
// - `expr`  — 式
// - `stmt`  — 文
// - ここ    — 式と文の両方が使うもの（仮引数・演算子・コードの断片・C ABI の型の名前）

mod auto_init;
mod cells;
mod dependent;
mod expr;
mod stmt;

pub use auto_init::*;
pub use cells::*;
pub use dependent::*;
pub use expr::*;
pub use stmt::*;

use crate::token::Span;

/// テンプレート型パラメータ（型変数とそのトレイト制約）。
///
/// 関数・クラス・trait の定義時に宣言する型変数を表す。
/// 構文: `T: Trait1 and Trait2`
///
/// # フィールド
/// - `name`        : 型変数の名前（例: `T`, `T1`）。
/// - `constraints` : この型変数が満たすべきトレイト名のリスト（`and` で結合された複数制約）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct TemplateParam {
    /// 型変数の名前（例: `T`, `T1`）。
    pub name: String,
    /// 型変数が満たすべきトレイト名のリスト（`and` で複数結合可能）。
    pub constraints: Vec<String>,
}

/// C ABI 準拠のプリミティブ型注釈を Arrow の基底型名に解決する。
///
/// C ABI 型は独立した実行時値型ではなく **storage 型**（クラスフィールドの格納幅・
/// 外部言語境界での変換幅を規定する注釈）。Arrow 内部の実行時値は常に
/// `int`(i64) / `float`(f64) のままで、型検査・codegen 上は基底型の別名として扱う。
/// 詳細は .claude/skills/c-abi-interop/SKILL.md を参照。
///
/// 戻り値: 基底型名（`"int"` / `"float"`）。C ABI 型でなければ `None`。
///
/// ⚠ 実行時の注釈検査が束縛のたびに呼ぶので `match` のまま（表の線形探索にしない）。
///   名前を足したら [`C_ABI_TYPES`] にも足すこと（一致はテスト `c_abi_types_match_base_type` が確かめる）。
pub fn c_abi_base_type(ann: &str) -> Option<&'static str> {
    match ann {
        "int8" | "int16" | "int32" | "int64" | "uint8" | "uint16" | "uint32" | "uint64" => {
            Some("int")
        }
        "float32" | "float64" => Some("float"),
        _ => None,
    }
}

/// C ABI 型の名前と基底型名の表（[`c_abi_base_type`] と同じ中身）。
/// VS Code 拡張の補完がこの表を受け取る（`type_check::types::BUILTIN_TYPE_NAMES` と並べて `ar_builtin_types`）。
// ルートの bin は使わない（使うのは `arrow-frontend` の `ar_builtin_types` とテスト）
#[allow(dead_code)]
pub const C_ABI_TYPES: &[(&str, &str)] = &[
    ("int8", "int"),
    ("int16", "int"),
    ("int32", "int"),
    ("int64", "int"),
    ("uint8", "int"),
    ("uint16", "int"),
    ("uint32", "int"),
    ("uint64", "int"),
    ("float32", "float"),
    ("float64", "float"),
];

/// 宣言が**元のソースのどのトークン列から作られたか**（設計書 §1.5 / タスク 4-7）。
///
/// `reflect(x).code()` と `reflect(x).declared_at` はここから引く。
///
/// ⚠⚠ **トークン列そのものは `Rc` で 1 ファイル 1 本を共有する。** 宣言ごとに写すと、
/// クラスとそのメソッドで同じトークンを二重に抱えることになる。
/// ⚠ ファイルごとに別の `Rc` なので、import 先の宣言が本体のトークンを指すことはない
/// （本体の位置で import 先を切り出すと**黙って別のコードが出る**）。
/// ⚠ パーサが作った宣言にだけ付く。合成された宣言（自動 `__init__`・外部言語スタブ・
/// Python 変換の出力など）は `None` で、`.code()` はそう言ってエラーにする。
#[derive(Clone)]
pub struct SrcRange {
    /// そのファイル全体のトークン列。
    ///
    /// ⚠ `Arc`（ffi_value_exchange_plan.md 7-21）。宣言を含む AST は非同期タスクへ送られる（関数の本体・タスクの本体）。
    ///   以前は `Rc` で、ワーカーがコピーを捨てるときに別のスレッドから同じ参照カウントを減らしていた。中身は読むだけ
    ///   （`Spanned` は `Rc` を持たない）なので共有してよい。
    pub tokens: std::sync::Arc<Vec<crate::token::Spanned>>,
    /// 宣言の先頭トークンの位置（含む）。
    pub start: usize,
    /// 宣言の直後の位置（含まない）。
    pub end: usize,
}

impl SrcRange {
    /// 同じファイルの同じ宣言か（写した宣言は、元の宣言と同じ範囲を持つ）。
    pub(crate) fn same_place(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.tokens, &other.tokens) && self.start == other.start
    }
}

/// 宣言の最初の位置だけを書く（[`Stmt::position`]）。トークンを使うのは、ビルドのときに終わるメタ関数だけ（full_compile_plan.md 6-2）。
#[cfg(feature = "native")]
impl serde::Serialize for SrcRange {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(&self.tokens.get(self.start).map(|t| &t.span), s)
    }
}

#[cfg(feature = "native")]
impl<'de> serde::Deserialize<'de> for SrcRange {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let span: Option<Span> = serde::Deserialize::deserialize(d)?;
        let tokens: Vec<_> = span.into_iter().map(|span| crate::token::Spanned { token: crate::token::Token::Eof, span }).collect();
        Ok(SrcRange { end: tokens.len(), tokens: std::sync::Arc::new(tokens), start: 0 })
    }
}

impl std::fmt::Debug for SrcRange {
    /// ⚠ **範囲だけを出す。** 既定の `Debug` だとファイル全体のトークン列を
    /// 宣言ごとに吐き、AST のダンプが読めない大きさになる。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SrcRange({}..{})", self.start, self.end)
    }
}

/// `code:` ブロックの 1 行を構成する要素（設計書 §1.2 / §1.4）。
///
/// ⚠⚠ **`code:` の中身はパースしない**ので、地の文は[`CodePiece::Token`]の列のまま持つ。
/// 例外が`<! ... !>`で、囲まれた中身は**展開時に評価される普通の式**なので、
/// ここだけは 1-2 でパースして[`CodePiece::Splice`]として持つ。
///
/// ⚠ スプライスを「ただのトークン列」として素通しすると、展開器が組み立て後の
/// 文字列を再走査して`<!`を探すことになる。**どこからどこまでが式か**は
/// パーサにしか正しく決められない（`!>`が文字列リテラルの中にも書ける）ので、
/// ここで切り出しておく。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum CodePiece {
    /// 地の文のトークン 1 個。**意味は見ていない**（未完の断片でよい）。
    Token(crate::token::Spanned),
    /// `<! 式 !>`。展開時に評価し、値をトークン列へ変換してこの位置へ差し込む。
    Splice(Expr),
}

/// `code:` ブロックの 1 行。
///
/// ⚠ **トークン列のまま持つ**（パースしない）。`code:` は未完の断片を許すので、
/// 行の時点では構文として成立していなくてよい。組み立て後に `quote` が一度だけパースする。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct CodeLine {
    /// その行の構成要素（`Newline` / `Indent` / `Dedent` は含めない）。
    pub pieces: Vec<CodePiece>,
    /// 断片先頭からの**相対**インデント段数（設計書 §1.2 の B-1）。
    pub indent: i32,
    /// この行が**元のソースのどこに書かれていたか**（タスク 2-3）。
    ///
    /// ⚠⚠ **展開で置いたコードの診断はここだけが頼り。** 地の文のトークンは自分の
    /// `Span` を持っているが、`code:` を文へ戻すときに作り直す `Indent` / `Dedent` /
    /// `Newline` と、スプライスで差し込むトークンには**元の位置が無い**。
    /// 位置不明のまま出すと「どこで間違えたのか分からない」診断になるので、
    /// 行の位置を代わりに使う。
    pub span: crate::token::Span,
}

/// 関数定義の仮引数（パラメータ）。
///
/// # フィールド
/// - `name`     : パラメータ名（例: `x`, `self`）。可変長パラメータは `"..."`。
/// - `mutable`  : `mut` 修飾子が付いているかどうか。`true` なら呼び出し先で変更可能。
/// - `type_ann` : 型アノテーション文字列（例: `"int"`, `"str"`）。`self` は省略可能。
/// - `default`  : デフォルト値の式。省略時は `None`（必須パラメータ）。
/// - `variadic` : `true` のとき可変長パラメータ（`let ...: T`）。`local::args` に格納される。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct Param {
    /// パラメータ名（例: `x`, `self`）。可変長パラメータは `"..."`。
    pub name: String,
    /// `mut` 修飾子の有無。可変パラメータなら `true`。
    pub mutable: bool,
    /// 型アノテーション文字列（`self` は `None` 可）。
    pub type_ann: Option<String>,
    /// デフォルト値の式。`None` は必須パラメータ。
    pub default: Option<Expr>,
    /// `true` のとき可変長パラメータ (`let ...: T`)。関数内で `local::args` として参照する。
    pub variadic: bool,
}

impl Param {
    /// 外部言語ブリッジ（`import[cpp-*]` / `import[cs-*]` / `import[rs]`）の
    /// 型検査スタブ用パラメータを構築する共通コンストラクタ。
    ///
    /// `writable_ref` は外部言語側の「書き込み可能参照」を表す:
    /// - C/C++ : 非 const ポインタ（`T*` / `VECTOR*`）
    /// - C#    : `ref` / `out`（ELEMENT_TYPE_BYREF）
    /// - Rust  : `&mut self`（`&mut T` 値引数は ABI 非対応で関数ごと除外される）
    ///
    /// `true` のとき Arrow の `mut` パラメータとして扱われ、型チェッカーの
    /// `CallMutParamWithImmutableArg` 検査（Arrow ネイティブ関数と同一規則）が
    /// 「不変（`let`）変数を書き込み参照へ渡す」エラーを全ブリッジで一様に
    /// 静的検出する（.claude/skills/c-abi-interop/SKILL.md P5 参照）。
    pub fn bridge(name: impl Into<String>, type_ann: Option<String>, writable_ref: bool) -> Param {
        Param {
            name: name.into(),
            mutable: writable_ref,
            type_ann,
            default: None,
            variadic: false,
        }
    }
}

/// 二項演算子の種別。
///
/// 算術・比較・論理・ビット演算の全演算子を網羅する。
/// 優先順位はパーサー側で制御される。
///
/// # バリアント
/// - `Add`, `Sub`, `Mul`, `Div`, `FloorDiv`, `Mod`, `Pow` : 算術演算子
/// - `Eq`, `NotEq`, `Lt`, `Gt`, `LtEq`, `GtEq`           : 比較演算子
/// - `And`, `Or`                                           : 論理演算子（短絡評価）
/// - `BitAnd`, `BitOr`, `BitXor`, `LShift`, `RShift`      : ビット演算子
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq)]
pub enum BinOp {
    /// 加算 `+`
    Add,
    /// 減算 `-`
    Sub,
    /// 乗算 `*`
    Mul,
    /// 除算 `/`（浮動小数点）
    Div,
    /// 整数除算 `//`
    FloorDiv,
    /// 剰余 `%`
    Mod,
    /// べき乗 `**`（右結合）
    Pow,
    /// 等値比較 `==`（値またはフィールドの構造的等値）
    Eq,
    /// 参照等値比較 `===`（参照先が同一のときのみ真）
    RefEq,
    /// 非等値比較 `!=`
    NotEq,
    /// 未満比較 `<`
    Lt,
    /// 超過比較 `>`
    Gt,
    /// 以下比較 `<=`
    LtEq,
    /// 以上比較 `>=`
    GtEq,
    /// 論理積 `and`（短絡評価）
    And,
    /// 論理和 `or`（短絡評価）
    Or,
    /// ビット積 `&`
    BitAnd,
    /// ビット和 `|`
    BitOr,
    /// ビット排他的論理和 `^`
    BitXor,
    /// 左シフト `<<`
    LShift,
    /// 右シフト `>>`
    RShift,
    /// 包含検査 `in`
    In,
    /// 非包含検査 `not in`
    NotIn,
}

impl BinOp {
    /// 演算子メソッドの名前（左に呼ぶもの・右に呼ぶもの・python_builtins_plan.md のタスク 6-12）。
    ///
    /// CPython の `binary_op1` / `do_richcompare` と同じ組: 算術は `__add__` / `__radd__`、比較は向きを入れ替えた名前
    /// （`a < b` の右は `b.__gt__(a)`）、`==` / `!=` は同じ名前。演算子メソッドで解かない演算子は `None`。
    /// 実行時（`binop_by_dunders`）と型検査（右辺の照合・結果の型）が同じ表を読む。
    pub fn dunder_pair(&self) -> Option<(&'static str, &'static str)> {
        Some(match self {
            BinOp::Add => ("__add__", "__radd__"),
            BinOp::Sub => ("__sub__", "__rsub__"),
            BinOp::Mul => ("__mul__", "__rmul__"),
            BinOp::Div => ("__truediv__", "__rtruediv__"),
            BinOp::FloorDiv => ("__floordiv__", "__rfloordiv__"),
            BinOp::Mod => ("__mod__", "__rmod__"),
            BinOp::Pow => ("__pow__", "__rpow__"),
            BinOp::BitAnd => ("__and__", "__rand__"),
            BinOp::BitOr => ("__or__", "__ror__"),
            BinOp::BitXor => ("__xor__", "__rxor__"),
            BinOp::LShift => ("__lshift__", "__rlshift__"),
            BinOp::RShift => ("__rshift__", "__rrshift__"),
            BinOp::Eq => ("__eq__", "__eq__"),
            BinOp::NotEq => ("__ne__", "__ne__"),
            BinOp::Lt => ("__lt__", "__gt__"),
            BinOp::Gt => ("__gt__", "__lt__"),
            BinOp::LtEq => ("__le__", "__ge__"),
            BinOp::GtEq => ("__ge__", "__le__"),
            BinOp::RefEq | BinOp::And | BinOp::Or | BinOp::In | BinOp::NotIn => return None,
        })
    }

    /// この演算子に対応するソースコード上の記号文字列を返す。
    ///
    /// エラーメッセージや型検査の診断メッセージ生成に使用する。
    ///
    /// # 戻り値
    /// 演算子の文字列表現（例: `"+"`, `"=="`, `"and"` など）。
    pub fn as_str(&self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::FloorDiv => "//",
            BinOp::Mod => "%",
            BinOp::Pow => "**",
            BinOp::Eq => "==",
            BinOp::RefEq => "===",
            BinOp::NotEq => "!=",
            BinOp::Lt => "<",
            BinOp::Gt => ">",
            BinOp::LtEq => "<=",
            BinOp::GtEq => ">=",
            BinOp::And => "and",
            BinOp::Or => "or",
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::LShift => "<<",
            BinOp::RShift => ">>",
            BinOp::In => "in",
            BinOp::NotIn => "not in",
        }
    }
}

/// 単項演算子の種別。
///
/// # バリアント
/// - `Neg`    : 算術符号反転 `-x`
/// - `Not`    : 論理否定 `not x`
/// - `BitNot` : ビット反転 `~x`
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq)]
pub enum UnaryOp {
    /// 算術符号反転 `-x`
    Neg,
    /// 論理否定 `not x`
    Not,
    /// ビット反転 `~x`
    BitNot,
}

/// 文（Statement）の AST ノード。
///
/// インタープリタが実行する構文要素を表す。式文・宣言・制御構文・定義などすべての文種を含む。
///
/// # バリアント（主要なもの）
/// - `Expr(Expr, Span)`       : 式文。副作用のために式を評価する（例: 関数呼び出し単体）。
/// - `Let` / `Const` / `Mut` : 変数宣言（それぞれ不変・不変定数・可変）。
/// - `Assign`                 : 変数への代入 `x = expr`。
/// - `AttrAssign`             : 属性への代入 `obj.attr = expr`。
/// - `AttrCompoundAssign`     : 属性への複合代入 `obj.attr += expr` など。
/// - `CompoundAssign`         : 変数への複合代入 `x += expr` など。
/// - `If`                     : `if` / `elif` / `else` 条件分岐。
/// - `While`                  : `while` ループ。
/// - `For`                    : `for target in iter:` イテレータループ。
/// - `Block`                  : `block:` 無名スコープ。
/// - `Return`                 : `return [expr]` 関数からの返却。
/// - `Break` / `Continue` / `Pass` : ループ制御・空文。
/// - `BlockReturn`            : `block_return expr` — `block:` スコープからの値返却。
/// - `LoopYield`              : `loop_yield expr` — `for`/`while` 式内での値産出（リスト蓄積）。
/// - `Yield`                  : `yield expr` — ジェネレータ関数内での値産出。
/// - `Freeze`                 : `freeze x` — `mut` 変数を `let`（不変）に降格する。
///   ⚠⚠ **降格であって「再束縛の禁止」ではない**（タスク 9.2 で仕様確定）。
///   以降 `x = ..` / `x.append(..)` / `x[0] = ..` / `x.f = ..` がすべて静的エラーになる。
///   静的側は `CheckState::freeze_var` が**宣言スコープの可変フラグを倒す**ことで
///   `let` 束縛用の既存の検査をそのまま効かせている（別の集合を持たない）。
///   ⚠ 降格はスコープを抜けても戻らない。実行時の `make_var_immutable` が変数そのものを
///   書き換えるのに合わせてある。
/// - `FnDef`                  : `fn` 関数定義。テンプレート対応。
/// - `GenDef`                 : `gen` ジェネレータ関数定義。
/// - `ClassDef`               : `class` クラス定義。テンプレート対応。
/// - `TraitDef`               : `trait` トレイト定義。
/// - `Field`                  : クラス本体内のフィールド宣言 `[mut|let|const] name: Type`。
/// - `NewTypeDef`             : `new_type NewName: OriginalType` — 新しい型エイリアスの定義。
/// - `Try`                    : `try` / `except` / `finally` 例外処理。
/// - `Raise`                  : `raise [expr]` 例外の送出（または再送出）。

/// `**kwargs` を表す**番兵パラメータ名**（Python の関数の型スタブだけが生成する）。
///
/// Arrow に `**kwargs` 相当の構文は無い。Python の関数の型スタブ（`py_stub_extract`）は「任意のキーワード引数を受ける」
/// フラグとしてこの名前のパラメータを 1 つ置き、型検査は引数の名前を検査しない（実行時の束縛は CPython が行う）。
///
/// ⚠ Arrow の識別子に `*` は使えないので、**実ユーザのパラメータ名と衝突しない**。
/// Arrow の可変長パラメータが `"..."` という番兵名を使うのと同じ考え方。
/// ⚠ ここ（`ast.rs`）に置くのは、スタブを作る `src/parser` と**型検査器の両方から参照する**ため。
pub const PY_KWARGS_PARAM: &str = "**kwargs";

/// `f(*xs)` を VM が「名前付き引数」として運ぶときの番兵キー。
///
/// ⚠ Arrow の識別子にできない名前なので、利用者のキーワード名と衝突しない
/// （可変長が `"..."` を使うのと同じ考え方）。`Interpreter::expand_spread_args` が
/// 束縛の**直前に**位置引数列へ展開して消す。
pub const SPREAD_ARG_KEY: &str = "*";
/// `f(**d)` を VM が「名前付き引数」として運ぶときの番兵キー。
pub const KW_SPREAD_ARG_KEY: &str = "**";
/// `f(... = *xs)` を「名前付き引数」として運ぶときの番兵キー。束縛の直前に可変長の `"..."` に変える（`None` か空なら捨てる）。
pub const VARIADIC_SPREAD_ARG_KEY: &str = "...*";

// ---------------------------------------------------------------------------
// 内包表記（comprehension）の脱糖
// ---------------------------------------------------------------------------
