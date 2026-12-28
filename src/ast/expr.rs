// ast/expr.rs — 式の AST。

use super::*;
use crate::shared_text::SharedText;

/// 関数呼び出しの1引数。位置引数・キーワード引数・可変長引数のいずれかを表す。
///
/// # バリアント
/// - `Positional(Expr)`                     : 位置引数。式の値をそのまま渡す。
/// - `Keyword { name: String, value: Expr }`: キーワード引数。`name=value` の形式で渡す。
/// - `Variadic(Vec<Expr>)`                  : 可変長引数。`... = A, B, C` の形式で渡す。
/// - `VariadicSpread(Expr)`                 : 列をそのまま可変長引数にする。`... = *xs` の形式で渡す。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum CallArg {
    /// 位置引数: `f(expr)` の `expr` 部分。
    Positional(Expr),
    /// キーワード引数: `f(name=expr)` の形式。
    Keyword { name: String, value: Expr },
    /// 可変長引数: `f(... = A, B, C)` の形式。呼び出し引数の最後にのみ使用可能。
    Variadic(Vec<Expr>),
    /// 列の要素を全部、可変長引数として渡す: `f(... = *xs)`（metafn_env_plan.md 6-3）。`Variadic` と同じく最後にのみ書ける。
    ///
    /// `xs` が `None` か空なら、可変長引数を渡さないのと同じ（呼び先の `local::args` は `None`）。⇒ 受けたものをそのまま渡す中継の関数は
    /// `f(... = *local::args)` と書ける。
    VariadicSpread(Expr),
    /// 位置引数の展開: `f(*xs)`。`xs` の各要素を**その位置に**位置引数として並べる。
    ///
    /// ⚠ 展開後の個数は実行時に決まるので、静的な引数個数検査は**降りる**
    /// （`check_fn_type_call` / `check_call_args`）。
    Spread(Expr),
    /// キーワード引数の展開: `f(**d)`。`d` の各エントリを**その位置に**キーワード引数として並べる。
    ///
    /// ⚠ キーは `str` でなければ実行時エラー。
    KwSpread(Expr),
}

impl CallArg {
    /// 引数の種類を問わず、内包する式への参照を返す。
    /// `Variadic` の場合は最初の要素への参照を返す（要素が1つ以上あることを前提とする）。
    pub fn expr(&self) -> &Expr {
        match self {
            Self::Positional(e)
            | Self::Keyword { value: e, .. }
            | Self::VariadicSpread(e)
            | Self::Spread(e)
            | Self::KwSpread(e) => e,
            Self::Variadic(exprs) => exprs.first().expect("variadic must have at least one expression"),
        }
    }

    /// 展開する引数（`*xs` / `**d` / `... = *xs`）なら、VM と生成コードが値を運ぶときの番兵キー。
    pub fn spread_key(&self) -> Option<&'static str> {
        match self {
            Self::Spread(_) => Some(super::SPREAD_ARG_KEY),
            Self::KwSpread(_) => Some(super::KW_SPREAD_ARG_KEY),
            Self::VariadicSpread(_) => Some(super::VARIADIC_SPREAD_ARG_KEY),
            Self::Positional(_) | Self::Keyword { .. } | Self::Variadic(_) => None,
        }
    }
}

/// 列リテラル（`list` / `set` / `tuple`）の 1 要素。
///
/// - `Item(e)`   … 普通の要素
/// - `Spread(e)` … `*other`（`other` の中身をその位置に展開する）
///
/// ⚠ `DictEntry` と同じ考え方。`*other` を**別の `Expr` 変種にしない**のは
/// 「同じ木を歩く walker が 2 つあると必ずずれる」ため（`language-dev-principles`）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum SeqEntry {
    /// 普通の要素。
    Item(Expr),
    /// `*other` — 展開元の全要素をその位置に挿入する。
    Spread(Expr),
}

impl SeqEntry {
    /// 内包する式への参照（種類を問わない）。
    pub fn expr(&self) -> &Expr {
        match self {
            Self::Item(e) | Self::Spread(e) => e,
        }
    }
    /// 展開要素なら `true`。
    pub fn is_spread(&self) -> bool {
        matches!(self, Self::Spread(_))
    }
}

/// 辞書リテラルの 1 要素。
///
/// - `Pair(k, v)` … `key: value`
/// - `Spread(e)`  … `**other`（`other` の中身をその位置に展開する）
///
/// ⚠ **後から来たキーが勝つ**（Python と同じ）。`{**a, "x": 1}` で `a` が `"x"` を
/// 持っていても `1` になる。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum DictEntry {
    /// `key: value`
    Pair(Expr, Expr),
    /// `**other` — 展開元の全エントリをその位置に挿入する。
    Spread(Expr),
}

/// 式（Expression）の AST ノード。
///
/// インタープリタが評価すると `Value` を返す構文要素を表す。
///
/// # バリアント
/// - `Int(i64)`       : 整数リテラル。
/// - `Float(f64)`     : 浮動小数点リテラル。
/// - `Str(SharedText)`: 文字列リテラル。
/// - `Bool(bool)`     : 真偽値リテラル (`True` / `False`)。
/// - `None`           : `None` リテラル。
/// - `Ident(String)`  : 変数名・識別子。スコープから値をルックアップする。
/// - `List(Vec<Expr>)`: リストリテラル `[a, b, c]`。
/// - `Attr`           : 属性アクセス `obj.attr`。
/// - `TraitAccess`    : トレイト修飾アクセス `obj::Trait.attr`。
/// - `BinOp`          : 二項演算 `left op right`。位置情報 `span` を含む。
/// - `UnaryOp`        : 単項演算 `op operand`。
/// - `Call`           : 関数呼び出し `func(args)`。
/// - `TemplateInstantiate` : テンプレート型引数適用 `expr[T1, T2]`。`Call` の `func` として使用する。
/// - `Subscript`      : 添字アクセス `expr[index]`。辞書のキールックアップなどに使用する。
/// - `Dict`           : 辞書リテラル `{key: value, ...}`。評価結果は `dict[Any, Any]` 型。
/// - `Tuple`          : タプルリテラル `(val, val, ...)`。評価結果は `tuple[T1, T2, ...]` 型。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum Expr {
    /// 整数リテラル（10進・16進・8進・2進対応）。
    Int(i64),
    /// 浮動小数点リテラル。
    Float(f64),
    /// 虚数リテラル（例: `2j` → 係数 `2.0`）。評価結果は `Value::Complex(0.0, coeff)`。
    ImaginaryLit(f64),
    /// 文字列リテラル（シングル・ダブル・トリプルクォート対応）。
    ///
    /// `SharedText` なのは、ツリーウォークが評価のたびに `Value::Str(s.clone())` で
    /// ヒープ確保するのを避けるため（#15 / §7.4-1）。リテラルのバッファは AST に 1 本だけ持ち、
    /// 評価は参照カウント加算で済む。
    Str(SharedText),
    /// 真偽値リテラル (`True` / `False`)。
    Bool(bool),
    /// `None` リテラル。
    None,
    /// `Undefined` リテラル。外部ライブラリのメンバが未定義の場合に用いる特殊型。
    /// 変数への代入は静的型エラー。条件判定・型アノテーション・引数としてのみ使用可能。
    Undefined,
    /// 変数参照。スコープチェーンからこの名前の値をルックアップする。
    ///
    /// `node_id` は AST 型解決層のキー（タスク #15b）。パーサが per-program 採番し、
    /// **0 = 未採番**（実行時に合成した AST・テンプレート置換由来）を意味する。
    /// 型検査は参照サイトごとの型をここへ焼く。参照サイト単位なのが要点で、
    /// 型ガード絞り込み（`if x is int:` は分岐スコープで再 `declare` する実装）により
    /// **同じ変数でも参照位置で型が変わる**ため、変数単位の表では表現できない。
    /// `res` は Phase R のリゾルバが書き込む**記憶域の解決結果**（[`Resolution`]）。
    /// 以前は `Ident` / `LocalRef` / `GlobalRef` の 3 変種に分かれていたが、
    /// 「1 つの概念（識別子参照）に 3 変種」は各パスに同じ 3 アームを書かせるだけだったので
    /// 1 変種＋解決フィールドへ統合した。
    /// `span` は**名前のトークンの位置**（diagnostic_position_plan.md の 1-1）。型検査のエラーが原因の名前を
    /// 指すために持つ。合成した識別子（`self` の補完・テンプレート置換・Python からの変換…）は元になった
    /// 位置か、無ければ `Span::unknown()`（行 0 ＝位置なし）。
    /// `konst` は、この名前がモジュールの最上位の `const` の数・真偽値を指すときの値（型検査が書く・[`ConstCell`]）。
    Ident { name: String, node_id: u32, konst: ConstCell, res: Resolution, span: Span },
    /// `code:` ブロック — 中身を **AST リテラル**として保持する `Code` 値。
    ///
    /// ⚠ **中身はパースしない。** 未完の断片（`if cond:` だけ等）を許すため、
    /// 字句だけして行に切って持つ。パースは `quote` の 1 回だけ
    /// （設計書 §1.2）。⇒ 各行は「トークン列 + 断片先頭からの相対インデント」。
    ///
    /// ⚠ 入れ子は禁止（`code:` の中に `code:` は書けない）。
    CodeBlock(Vec<CodeLine>),
    /// メタ情報演算子 `^対象`（設計書 §1.5 / タスク 1-3）。
    ///
    /// 対象のメタ情報（`meta_instance` / `meta_function` / `meta_class` / `meta_member`）を返す。
    /// **返る型は対象によって変わる**。
    ///
    /// ⚠ **`.` より強く束縛する。** `^T.fields` は `(^T).fields`、つまり
    /// 「メタ情報オブジェクトへの射影」であって「フィールド `T.fields` のメタ情報」ではない
    /// （設計書 参考B の射影一覧がこの形で書かれている）。
    /// ⇒ 対象に取り込むのは primary と `[...]` まで（`^Box[int].fields` が書けるように）。
    ///
    /// ⚠ **`^^` は廃止**（D10）。記号の個数で意味を分けるのをやめ、射影で辿る。
    MetaInfo(Box<Expr>),
    /// リストリテラル `[a, b, c]`。要素の式を順に評価して `Value::List` を生成する。
    /// 2 つ目は作る `list` の配列の種類（型検査が書く・[`ElemKindCell`]・object_memory_plan.md 2-4 の ②）。
    List(Vec<SeqEntry>, ElemKindCell),
    /// 属性アクセス `object.attr`。インスタンスフィールドやクラス変数の読み取りに使用する。
    /// `cache` はインスタンスフィールド解決のインラインキャッシュ（R3・初回解決時に焼き込み）。
    Attr {
        object: Box<Expr>,
        attr: String,
        /// `.` の位置。実行時のエラーの表示はこちらを使う。
        span: Span,
        /// **属性名**のトークンの位置（diagnostic_position_plan.md の 1-3）。型検査のエラーの錨
        /// （[`Expr::anchor_span`]）に使う。合成した属性参照は `Span::unknown()`。
        attr_span: Span,
        #[cfg_attr(feature = "native", serde(skip))]
        cache: AttrCache,
        /// AST 型解決層の node-id（タスク #16）。パーサが per-module 採番。0 = 未採番。
        node_id: u32,
    },
    /// トレイト修飾アクセス `object::Trait.attr`。特定のトレイト実装のメソッドを明示的に呼び出す。
    TraitAccess {
        object: Box<Expr>,
        trait_name: String,
        attr: String,
    },
    /// 二項演算 `left op right`。`span` はエラー報告に使用する位置情報。
    BinOp {
        op: BinOp,
        left: Box<Expr>,
        right: Box<Expr>,
        span: Span,
        /// AST 型解決層の node-id（タスク #16）。パーサが per-module 採番。0 = 未採番。
        node_id: u32,
    },
    /// 単項演算 `op operand`（例: `-x`, `not x`, `~x`）。
    UnaryOp { op: UnaryOp, operand: Box<Expr> },
    /// 関数呼び出し `func(args)`。`func` が `TemplateInstantiate` の場合はテンプレート呼び出しになる。
    /// `cache` は typed ネイティブ呼び出しのインラインキャッシュ（初回解決時に焼き込み）。
    Call {
        func: Box<Expr>,
        args: Vec<CallArg>,
        span: Span,
        #[cfg_attr(feature = "native", serde(skip))]
        cache: NativeCallCache,
        /// AST 型解決層の node-id（タスク #16）。0 = 未採番。
        node_id: u32,
    },
    /// テンプレート型引数適用: `expr[T1, T2]` — テンプレート値に具体的な型引数を与える。
    /// `Call` 式の `func` として使用する。単独の値としては無効。
    TemplateInstantiate {
        base: Box<Expr>,
        type_args: Vec<String>,
    },
    /// 添字アクセス: `expr[index]` — 辞書やリストなどのインデックスルックアップ。
    Subscript { object: Box<Expr>, index: Box<Expr>, node_id: u32 },
    /// スライス式: `begin:end` または `begin:end:step`。
    /// 添字 `expr[begin:end:step]` の中でのみ生成される。
    /// begin/end は Optional[Index]、step は Optional[int]。
    Slice {
        begin: Option<Box<Expr>>,
        end: Option<Box<Expr>>,
        step: Option<Box<Expr>>,
    },
    /// 辞書リテラル: `{key: value, **other, ...}`。
    ///
    /// ⚠ 要素は `DictEntry`（ペア or 展開）。`**other` を**別の `Expr` 変種**にせず
    /// ここに畳んだのは、「同じ木を歩く walker が 2 つあると必ずずれる」ため
    /// （`language-dev-principles`）。網羅 `match` が全消費者を止める。
    /// 2 つ目は作る `dict` の値の配列の種類（型検査が書く・[`ElemKindCell`]・object_memory_plan.md 2-4 の ③）。
    Dict(Vec<DictEntry>, ElemKindCell),
    /// タプルリテラル: `(val, val, ...)` — 評価結果は `tuple[T1, T2, ...]` 型の値になる。
    /// 空タプル `()` や単要素タプル `(val,)` も含む。`(expr)` はタプルではなくグループ式。
    Tuple(Vec<SeqEntry>),
    /// セットリテラル: `{val, val, ...}` — 評価結果は `set` 型の値になる。
    /// 空セットは `set()` コンストラクタで生成する（`{}` は空辞書）。
    Set(Vec<SeqEntry>),
    /// ブロック式: `block [->Type]: body`。
    ///
    /// `block_return value` で即座に終了してその値を返す。
    /// `block_yield value` は値を積みながら実行を継続し、ブロック終了時にリストを返す。
    /// どちらも使わない場合は `None` を返す。
    /// `return_type` が `Some` の場合は静的型検査で `block_return`/`loop_yield` の型を照合する。
    Block {
        stmts: Vec<Stmt>,
        return_type: Option<String>,
    },
    /// if 式: `if cond [->Type]: body [elif cond: body]* [else: body]`。
    ///
    /// `->Type` アノテーション付きで式として使用する。各分岐の `block_return` が値を返す。
    IfExpr {
        branches: Vec<(Expr, Vec<Stmt>)>,
        else_body: Option<Vec<Stmt>>,
        return_type: Option<String>,
    },
    /// for 式: `for target in iter [->Type]: body`。
    ///
    /// `->list[T]` アノテーションと `loop_yield` でリストを構築する。
    /// `->T` アノテーションと `block_return` で単一値を返す。
    ForExpr {
        /// ループ変数名のリスト。単一変数なら `vec!["x"]`、タプルアンパックなら
        /// `vec!["k", "v"]`（`Stmt::For.targets` と同じ形）。
        ///
        /// ⚠ 以前は単一 `String` だったため、内包表記の**先頭の節**だけが
        /// `for k, v in d.items()` を書けなかった（2 つ目以降は `Stmt::For` に
        /// なるので通っていた）という非対称があった。
        targets: Vec<String>,
        /// `for mut x in ..`（[`Stmt::For`] の `mut_targets` と同じ・D-11）。
        mut_targets: bool,
        iter: Box<Expr>,
        body: Vec<Stmt>,
        return_type: Option<String>,
        /// 内包表記を脱糖したもの（[`build_list_comprehension`]）か。型検査は `loop_yield` の値の型から要素の型を出す
        /// （`[v * 2 for v in xs]` は `list[int]`）。⚠ `return_type` は `list[Any]` のまま（`->list[T]` を付けると実行時に
        /// 要素を照合してしまう）。以前は型も `list[Any]` で、`let ys: list[int] = [v for v in xs]` がエラーだった
        /// （known_bugs.md の #15）。
        comprehension: bool,
        /// 作る `list` の配列の種類（型検査が書く・[`ElemKindCell`]・2-4 の ②）。
        elem_kind: ElemKindCell,
    },
    /// while 式: `while cond [->Type]: body`。
    ///
    /// ForExpr と同様に `loop_yield` または `block_return` で値を返す。
    WhileExpr {
        cond: Box<Expr>,
        body: Vec<Stmt>,
        return_type: Option<String>,
    },
    /// match 式: `match subject [->Type]: arms`。
    ///
    /// 各アームの `block_return` が値を返す。
    MatchExpr {
        subject: Box<Expr>,
        arms: Vec<MatchArm>,
        return_type: Option<String>,
    },
    /// キャスト式: `expr => TypeName`。
    ///
    /// インスタンスが `__cast__[TypeName]` 特殊メソッドを持つ場合に呼び出す。
    /// `new_type` へのキャストはコンストラクタ呼び出しに自動変換される。
    /// `let` パラメータへの代入時に型が合わない場合も自動的に適用される。
    Cast {
        /// キャスト対象の式。
        object: Box<Expr>,
        /// キャスト先の型名文字列（例: `"int"`, `"dict[str, int]"`）。
        type_name: String,
        /// エラー報告に使用する位置情報。
        span: Span,
        /// AST 型解決層の node-id（タスク #16）。0 = 未採番。
        node_id: u32,
    },
    /// 型ガード式: `expr is TypeName` または `expr is not TypeName`。
    /// ランタイムでは `Bool` を返す。型検査器は直後の `if` 分岐内でオペランドの型を絞り込む。
    /// - `negated: false` → `is`  （真なら型が一致）
    /// - `negated: true`  → `is not`（真なら型が不一致）
    IsType {
        /// 型を検査する対象の式（通常は変数名 `Ident`）。
        expr: Box<Expr>,
        /// `true` なら `is not`、`false` なら `is`。
        negated: bool,
        /// 比較先の型名（`"int"`, `"MyClass"` など）。
        type_name: String,
        /// エラー報告に使用する位置情報。
        span: Span,
        /// AST 型解決層の node-id（タスク #16）。0 = 未採番。
        node_id: u32,
    },
    /// 動的型アサーション: `expr mustbe Type`。
    /// 実行時に型チェックを行い、一致しなければ `TypeError` を raise する。
    /// 静的型検査では式の型を `Type` として確定する。
    MustBe {
        /// アサーション対象の式。実行時に一度だけ評価される。
        expr: Box<Expr>,
        /// ガード型の完全な文字列（例: `"int"`, `"list[int]"`, `"function[int]->str"`）。
        guard_type: String,
        /// エラー報告に使用する位置情報。
        span: Span,
        /// AST 型解決層の node-id（タスク #16）。パーサが per-module 採番。0 = 未採番。
        /// 型検査が `annotations` へ型・検査指示を焼く際のキー。
        node_id: u32,
    },
    /// デバッガ名前空間アクセス: `dbg::name`。デバッガ REPL 内でのみ有効。
    DebugVar(String),
    /// ローカル名前空間アクセス: `local::name`。可変長引数を持つ関数内で `local::args` として有効。
    LocalVar(String),
    /// 依存型の式（値テンプレートを付けた呼び先・`assume`）。型検査の前に消える（`type_check::refine::lower`）ので、VM・ネイティブ
    /// コンパイルには届かない。
    Dep(Box<super::DepExpr>),
}

impl Expr {
    /// 式の node-id（AST 型解決層の注釈を引くキー）。持たない式は `None`、0 は未採番（合成 AST）。
    /// 絞り込んだ `Result` の変数の読み（[`ConstCell::result_inner`]・open_bugs.md #31）なら、取り出す側（`true` は `Ok`）。
    pub fn result_inner(&self) -> Option<bool> {
        match self {
            Expr::Ident { konst, .. } => konst.result_inner(),
            _ => None,
        }
    }

    pub fn node_id(&self) -> Option<u32> {
        match self {
            Expr::Ident { node_id, .. }
            | Expr::Attr { node_id, .. }
            | Expr::BinOp { node_id, .. }
            | Expr::Call { node_id, .. }
            | Expr::Subscript { node_id, .. }
            | Expr::Cast { node_id, .. }
            | Expr::IsType { node_id, .. }
            | Expr::MustBe { node_id, .. } => Some(*node_id),
            _ => None,
        }
    }

    /// この式についてのエラーを**どのトークンで示すか**（錨・diagnostic_position_plan.md の 1-3・§2.1）。
    ///
    /// 型検査が位置を持たないエラーを報告するとき、推論中の一番内側の式の錨を使う（エディタは錨のトークン
    /// 1 個に波線を引く）。[`Self::own_span`] は式が持つ位置そのもので、呼び出しなら `(`、属性なら `.` を
    /// 指す。それでは波線が 1 文字になるので、錨は「エラーの主語」を選ぶ:
    ///
    /// | 式 | 錨 |
    /// |---|---|
    /// | 識別子 | 名前 |
    /// | 属性 `o.a` | 属性名 `a` |
    /// | 呼び出し `f(..)` | 呼ばれる側の錨（`f` / `o.m(..)` の `m`）。無ければ `(` |
    /// | 添字 `xs[i]` / 型引数 `Box[int]` | 対象の錨 |
    /// | 二項演算・`=>`・`is`・`mustbe` | 演算子・キーワード（`own_span`） |
    /// | それ以外（リテラル・単項演算・コンテナ・制御構文の式…） | なし（外側の錨を使う） |
    ///
    /// ⚠ 行 0（`Span::unknown()`・合成した式）は位置なしとして扱う。合成した識別子を呼ぶ式は
    ///   呼び出し自身の位置に戻る。
    pub fn anchor_span(&self) -> Option<&Span> {
        fn known(s: &Span) -> Option<&Span> {
            (s.line != 0).then_some(s)
        }
        match self {
            Expr::Ident { span, .. } => known(span),
            Expr::Attr { span, attr_span, .. } => known(attr_span).or_else(|| known(span)),
            Expr::Call { func, span, .. } => func.anchor_span().or_else(|| known(span)),
            Expr::Subscript { object, .. } => object.anchor_span(),
            Expr::TemplateInstantiate { base, .. } => base.anchor_span(),
            _ => self.own_span(),
        }
    }

    /// 名前だけの連鎖（`a`・`a.b.c`）なら、`.` でつないだ綴り。ほかの式なら `None`。
    pub fn dotted_path(&self) -> Option<String> {
        match self {
            Expr::Ident { name, .. } => Some(name.clone()),
            Expr::Attr { object, attr, .. } => object.dotted_path().map(|p| format!("{p}.{attr}")),
            _ => None,
        }
    }

    /// 式そのものが持つ位置（呼び出し・属性・二項演算・`as` / `is` / `mustbe`）。無ければ `None`（フェーズ10 10-17）。
    ///
    /// ⚠ 呼び出しの位置は `(` のトークン（文の先頭ではない）。式文の位置の代わりに使う
    ///   （型検査の `check_stmt`。式文は文の位置を持たない）。
    pub fn own_span(&self) -> Option<&Span> {
        let span = match self {
            Expr::Call { span, .. }
            | Expr::Attr { span, .. }
            | Expr::BinOp { span, .. }
            | Expr::Cast { span, .. }
            | Expr::IsType { span, .. }
            | Expr::MustBe { span, .. } => span,
            _ => return None,
        };
        (span.line != 0).then_some(span)
    }
}

/// `match` 文の1アームのパターン部分。
///
/// `case` と `is` の2種類があり、1つの `match` 文内での混在はパースエラー（`is` のアームの最後の `case _:` だけは書ける）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum MatchPattern {
    /// `case <expr>:` — 値比較パターン。`Expr::Ident("_")` はワイルドカード（常にマッチ）。
    Case(Expr),
    /// `is <TypeName>:` — 型チェックパターン（instanceof 検査）。
    IsType(String),
}

/// `match` 文の1アーム（パターン + ボディ）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct MatchArm {
    /// パターン部分（`case <expr>` または `is <TypeName>`）。
    pub pattern: MatchPattern,
    /// このアームが選択されたときに実行される文リスト。
    pub body: Vec<Stmt>,
}

/// 内包表記の 1 節（`for <target> in <iter> [if <cond>]...`）。
///
/// Arrow の構文（`src/parser/exprs.rs`）がこの形に落としてから [`build_list_comprehension`] を呼ぶ。
/// ⚠ 以前は Python からの変換器（pandas_import_plan.md の 3-3 で削除）も同じ関数を通し、生成される AST を揃えていた。
#[derive(Debug, Clone)]
pub struct ComprehensionClause {
    /// ループ変数名のリスト（`for k, v in d.items()` は 2 要素）。
    pub targets: Vec<String>,
    /// `for mut x in ..`（[`Stmt::For`] の `mut_targets` と同じ・D-11）。
    pub mut_targets: bool,
    /// 反復対象の式。
    pub iter: Expr,
    /// この節に付くフィルタ条件（`if` は複数書ける。すべて満たすときだけ産出する）。
    pub ifs: Vec<Expr>,
}

/// 内包表記を **`for` 式 + `loop_yield`** に脱糖する。
///
/// `[elt for a in xs if c1 for b in ys if c2]` は次の形になる:
///
/// ```text
/// ForExpr { target: "a", iter: xs, return_type: Some("list[Any]"), body: [
///     If c1: [
///         For b in ys: [
///             If c2: [ LoopYield(elt) ]
///         ]
///     ]
/// ]}
/// ```
///
/// - **先頭の節だけが `Expr::ForExpr`**（＝値を返す式）。2 つ目以降は本体の中の
///   ふつうの `Stmt::For` になる。
/// - `loop_yield` は入れ子の `for` 文 / `if` 文を**透過して最外の `for` 式へ積まれる**ので、
///   多重ループでも結果は 1 本の平坦なリストになる（実機確認済み）。
/// - 要素型は付けない（`list[Any]`）。Python の内包表記に型注釈は無く、
///   `->list[T]` を付けると `loop_yield` の実行時型検査（#35）が走ってしまうため。
///
/// ⚠ `clauses` は**空であってはならない**（内包表記は最低 1 つの `for` を持つ）。
///   空で呼ぶと `None` を返す。
pub fn build_list_comprehension(elt: Expr, clauses: Vec<ComprehensionClause>) -> Option<Expr> {
    if clauses.is_empty() {
        return None;
    }
    // 最深部は `loop_yield <elt>`。そこから節を**逆順**に包んでいく。
    let mut body: Vec<Stmt> = vec![Stmt::LoopYield(elt, crate::token::Span::unknown())];
    let mut clauses = clauses;
    while let Some(clause) = clauses.pop() {
        // フィルタは書かれた順に外→内で効くので、包むときは逆順。
        for cond in clause.ifs.into_iter().rev() {
            body = vec![Stmt::If {
                branches: vec![(cond, body)],
                else_body: None,
                span: crate::token::Span::unknown(),
            }];
        }
        if clauses.is_empty() {
            // 先頭の節だけが値を返す `for` 式になる。
            return Some(Expr::ForExpr {
                targets: clause.targets,
                mut_targets: clause.mut_targets,
                iter: Box::new(clause.iter),
                body,
                return_type: Some("list[Any]".to_string()),
                comprehension: true,
                elem_kind: ElemKindCell::default(),
            });
        }
        body = vec![Stmt::For {
            targets: clause.targets,
            mut_targets: clause.mut_targets,
            iter: clause.iter,
            body,
            span: crate::token::Span::unknown(),
        }];
    }
    unreachable!("clauses was non-empty, so the loop returns from the `clauses.is_empty()` arm")
}
