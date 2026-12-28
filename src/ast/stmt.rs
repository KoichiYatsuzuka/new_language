// ast/stmt.rs — 文の AST。

use super::*;

/// タプルアンパック宣言 (`let x, mut y, _ = expr`) における1バインディングスロット。
///
/// パーサーが生成し、型検査器が各スロットの可変性を検証する。
/// `Wildcard` は末尾にのみ配置できる（残余要素をすべて破棄する）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum TupleTarget {
    /// `let name` — immutable binding
    Let(String),
    /// `mut name` — mutable binding
    Mut(String),
    /// `_` — discard all remaining elements (must be last)
    Wildcard,
    /// `name` with no qualifier — accepted by the parser, rejected by the type checker
    Bare(String),
}

/// 文（Statement）の AST ノード。
///
/// import 文の**探索の起点**（相対 import・2026-10-02）。
///
/// 規則は [`crate::module_path`] が唯一の定義。パーサ（CLI）が埋め、実行時の探索
/// （`import[py]` の `sys.path`・C# のブリッジ・js-proc の設定）もこれを使う。
/// ⚠ 実行時がエントリのディレクトリで探すと、サブディレクトリのファイルが書いた
///   import だけ別の場所を探すことになる（以前の不具合）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct ImportOrigin {
    /// 先頭のドットの数（`import ..a` なら 2）。0 は相対指定なし。
    /// ⚠ 読むのは実行時の外部言語の探索（`import_search_dirs` / js-proc・`native` 限定）だけ。評価コアでは使わない
    ///   （以前は Python のモジュールの中の import を構文解析が読んでいた・pandas_import_plan.md 3-2 で消した）。
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    pub level: u32,
    /// 探索の起点ディレクトリ（`level` を適用済み）。
    /// `None` はファイルから読まれていない文（エディタの解析・合成した文）。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::base_dir"))]
    pub base_dir: Option<std::path::PathBuf>,
    /// import 文の位置（`Stmt::position`・10-17）。パーサが `parse_stmt` の入口で埋める。
    ///
    /// ⚠ 以前は import 文が位置を持たず、`from m import x` のエラー（`CannotImportName`）が
    ///   位置なし（`<unknown>`）で出ていた。
    pub span: Span,
    /// **拡張（`editor`）で読めなかった** import（`Parser::try_import`・editor_import_resolution_plan.md 3-3）。
    ///
    /// エラーは拡張が診断として出している。型検査はこの文の束縛を `Unresolved`（型は分からないがエラーでもない）
    /// にして、そのモジュールの使い方のエラーを重ねない。⚠ 空の body で見分けない（名前空間パッケージなど、
    /// 読めたうえで空のモジュールと区別がつかない）。CLI では常に `false`（読めなければ構文解析が止まる）。
    pub unresolved: bool,
}

/// import 文が束縛する名前と、そこへ入るモジュール（CPython 準拠・2026-10-02）。
///
/// - `import a.b.c`       → `a` に**パッケージ `a`**（`a.b.c` は属性でたどる）
/// - `import a.b.c as m`  → `m` に `a.b.c`
/// - 外部言語（cpp / cs / js / rs）は従来どおり別名か末尾（cpp はヘッダの stem）
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct ImportBind {
    /// 束縛する名前。
    pub name: String,
    /// そこへ入るモジュールの名前（`Stmt::Import::module` と同じく、パーサが付けたファイルごとの名前）。
    pub module: Vec<String>,
}

impl Default for ImportOrigin {
    fn default() -> Self {
        ImportOrigin { level: 0, base_dir: None, span: Span::unknown(), unresolved: false }
    }
}

/// インタープリタが実行するすべての構文要素を表す。式文・変数宣言・制御構文・
/// 関数/クラス/トレイト定義・インポート・非同期タスクなどすべての文種を含む。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub enum Stmt {
    /// 式文: 副作用のために式を評価する（例: `print(x)`）。
    /// 2 つ目は**文の位置**（先頭のトークン・[`Stmt::position`]）。合成した式文は行 0（`Span::unknown`）。
    /// ⚠ 以前は位置を持たず、式文で起きた実行時のエラーの列が 1 になっていた（open_bugs.md #78）。
    Expr(Expr, Span),
    /// 不変変数宣言: `let x [: Type] = expr`。宣言後の再代入はエラー。型アノテーションは省略可能。
    /// 4 つ目は**文の位置**（先頭のトークン・フェーズ10 10-17・[`Stmt::position`]）。
    Let(String, Option<String>, Expr, Span),
    /// 不変定数宣言: `const X [: Type] = expr`。`let` と同様に不変だが定数であることを明示する。
    /// 4 つ目は文の位置（`Let` と同じ）。
    Const(String, Option<String>, Expr, Span),
    /// 可変変数宣言: `mut x [: Type] = expr`。宣言後に再代入可能。
    /// 4 つ目は文の位置（`Let` と同じ）。
    Mut(String, Option<String>, Expr, Span),
    /// タプルアンパック宣言: `let x, mut y, _ = expr`。
    /// `_` は末尾に置いて残余要素をすべて破棄する。
    LetTuple {
        targets: Vec<TupleTarget>,
        value: Expr,
        span: Span,
    },
    /// 静的可変変数宣言: `static mut x [: Type] = expr`。外側関数の全呼び出しでセルを共有する。
    /// `span` はセルの一意キー（初回評価判定）として使用する。5 つ目は、テンプレートの具体化の写しなら型引数の綴り
    /// （`remember[int]` の写しなら `["int"]`）で、キーに足す（[`static_key`]）。写しでなければ `None`。
    Static(String, Option<String>, Expr, Span, Option<Vec<String>>),
    /// 変数への代入: `x = expr`。`span` は型検査・エラー報告に使用する位置情報。
    /// `slot` はグローバル可変変数への直接アクセス用スロットキャッシュ（初回解決時に焼き込み）。
    Assign {
        name: String,
        value: Expr,
        span: Span,
        #[cfg_attr(feature = "native", serde(skip))]
        slot: SlotCache,
    },
    /// 属性（フィールド）への代入: `obj.attr = expr`。`span` は文の位置（フェーズ10 10-17）。
    AttrAssign { target: Expr, value: Expr, span: Span },
    /// 属性への複合代入: `obj.attr += expr` など。`op` は複合代入の演算子。`span` は文の位置（10-17）。
    AttrCompoundAssign {
        target: Expr,
        op: BinOp,
        value: Expr,
        span: Span,
    },
    /// 変数への複合代入: `x += expr` など。`span` は型検査・エラー報告に使用する位置情報。
    /// `slot` はグローバル可変変数への直接アクセス用スロットキャッシュ（初回解決時に焼き込み）。
    /// `node_id` は AST 型解決層（#16）の注釈キー。`x <op>= e` は `x <op> e` と同じ二項演算なので、
    /// 型検査が `Expr::BinOp` と同様に `binop_kind`（両オペランドの種別）を焼き、VM が型特化 op を
    /// 選ぶのに使う（#2b）。0 = 未採番（合成 AST など）。
    CompoundAssign {
        name: String,
        op: BinOp,
        value: Expr,
        span: Span,
        #[cfg_attr(feature = "native", serde(skip))]
        slot: SlotCache,
        node_id: u32,
    },
    /// `if` / `elif` / `else` 条件分岐。
    If {
        /// `if` および `elif` の各節。`(条件式, ボディ文リスト)` の順に格納される。
        branches: Vec<(Expr, Vec<Stmt>)>,
        /// `else` 節のボディ文リスト。`else` がない場合は `None`。
        else_body: Option<Vec<Stmt>>,
        /// 文の位置（`if` のトークン・フェーズ10 10-17）。
        span: Span,
    },
    /// `match (expr):` パターンマッチ文。
    ///
    /// `case` アームは `==` で値を比較し、`is` アームは型を検査する。
    /// `case _:` はワイルドカード（常にマッチ）として扱われる。
    /// 1つの `match` 文内で `case` と `is` を混在させるとパースエラー（`is` のアームの最後の `case _:` だけは書ける）。
    Match {
        /// 検査対象の式（`match (x):` の `x`）。
        subject: Expr,
        /// マッチアームのリスト（`case` または `is` のいずれか一種類のみ）。
        arms: Vec<MatchArm>,
        /// エラー報告に使用する位置情報。
        span: Span,
    },
    /// `while cond:` ループ。`break` / `continue` をサポートする。
    While {
        /// ループ継続条件式。偽になるとループを終了する。
        cond: Expr,
        /// ループ本体の文リスト。
        body: Vec<Stmt>,
        /// 文の位置（フェーズ10 10-17）。
        span: Span,
    },
    /// `for target in iter:` イテレータループ。
    ///
    /// `iter` 式を評価してイテレータを取得し、`target` に各要素を束縛しながらループする。
    /// `break` / `continue` をサポートする。
    For {
        /// ループ変数名のリスト。単一変数なら `vec!["x"]`、タプルアンパックなら `vec!["x", "y"]`。
        targets: Vec<String>,
        /// `for mut x in ..`（`for mut k, v in ..` はすべての変数）: ループ変数を可変の束縛にする
        /// （pandas_import_plan.md の D-11・2-10）。要素は `mut` の宣言と同じく写す（Arrow の値）。Python のオブジェクトを受けるループ変数は
        /// これが要る（無ければ型で分かれば静的なエラー、分からなければ実行時の `TypeError`）。
        mut_targets: bool,
        /// イテラブルを返す式（リスト・ジェネレータなど）。
        iter: Expr,
        /// ループ本体の文リスト。
        body: Vec<Stmt>,
        /// 文の位置（フェーズ10 10-17）。
        span: Span,
    },
    /// `block:` 無名スコープ。ブロック内の変数はブロック外に漏れない。
    Block(Vec<Stmt>),
    /// `return [expr]` — 関数からの返却。`None` の場合は `return None` と等価。
    /// 2 つ目は文の位置（フェーズ10 10-17）。
    Return(Option<Expr>, Span),
    /// `break` — 最も内側のループを脱出する。スロットは文の位置（静的なエラーが指す・open_bugs.md #63）。
    Break(Span),
    /// `continue` — 最も内側のループの次のイテレーションへ進む。スロットは文の位置（#63）。
    Continue(Span),
    /// `pass` — 何もしない空文。構文上ボディが必要な箇所に使用する。
    Pass,
    /// `block_return expr` — `block:` スコープから値を返却して即座に抜ける。
    BlockReturn(Expr, Span),
    /// `loop_yield expr` — `for`/`while` 式内から値を産出してリストに蓄積する。for/while 式の外では実行時エラー。
    /// 2 つ目は文の位置（フェーズ10 10-17）。
    LoopYield(Expr, Span),
    /// `yield expr` — ジェネレータ関数内での値産出。
    /// ジェネレータ関数（`gen` キーワードで定義）の本体内でのみ有効。
    /// 2 つ目は文の位置（フェーズ10 10-17）。
    Yield(Expr, Span),
    /// `freeze x` — `mut` 変数を `let`（不変）に降格する。
    /// 値に `__freeze__` メソッドがあれば、降格前に呼び出す。
    Freeze(String, Span),
    /// `fn` 関数定義。
    FnDef {
        /// 関数名。
        name: String,
        /// テンプレート型パラメータのリスト（非テンプレート関数は空リスト）。
        template_params: Vec<TemplateParam>,
        /// 仮引数リスト（`self` を含む場合はリストの先頭に位置する）。
        params: Vec<Param>,
        /// 戻り値の型アノテーション文字列（`None` の場合は型検査で `MissingReturnTypeAnn` エラー）。
        return_type: Option<String>,
        /// 関数本体の文リスト。
        body: Vec<Stmt>,
        /// `true` の場合、trait 内の抽象メソッド宣言（本体が `pass` のみ）。
        is_abstract: bool,
        /// `true` の場合、`static` キーワードで修飾されたスタティックメソッド。`self` を受け取らない。
        is_static: bool,
        /// `true` の場合、`class_method` キーワードで修飾されたクラスメソッド。第1引数は `cls: type[Self]`。
        is_class_method: bool,
        /// `@decorator` 構文で付与されたデコレータ式のリスト（上から順、適用は逆順）。
        decorators: Vec<Expr>,
        /// クラス本体内でのアクセス可能性（デフォルトは `Public`）。クラス外の関数定義では無視される。
        access: Accessibility,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
        /// 値テンプレート `<|N: int|>` と前提条件 `{..}`（依存型）。型検査より後では、前提条件の型を調べるためだけに残る（実行しない）
        dep: Option<Box<super::DepSig>>,
    },
    /// ジェネレータ関数定義: `gen name[T: Trait](params) -> YieldType:`。
    ///
    /// `yield` 文を含む関数を定義する。呼び出し時に `Value::Generator` を返す。
    GenDef {
        /// ジェネレータ関数名。
        name: String,
        /// テンプレート型パラメータのリスト（非テンプレートは空リスト）。
        template_params: Vec<TemplateParam>,
        /// 仮引数リスト。
        params: Vec<Param>,
        /// 各 `yield` で産出される値の型（`Generator[T]` の `T`）。省略可能。
        yield_type: Option<String>,
        /// ジェネレータ本体の文リスト。
        body: Vec<Stmt>,
        /// クラス本体内でのアクセス可能性（デフォルトは `Public`）。
        access: Accessibility,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
    },
    /// `class` クラス定義。
    ClassDef {
        /// クラス名。
        name: String,
        /// テンプレート型パラメータのリスト（非テンプレートクラスは空リスト）。
        template_params: Vec<TemplateParam>,
        /// 継承する基底クラス・トレイト名のリスト。
        bases: Vec<String>,
        /// 基底トレイトごとの**具体型引数**（`class C(Holder[int])` なら `[["int"]]`）。
        ///
        /// ⚠⚠ **`bases` と同じ順序・同じ長さ**で入る。`bases` は名前だけの射影で、
        /// 継承関係の判定・実行時のフィールド索引はそちらを見る。
        ///
        /// ⚠ ここを捨てると `trait Holder[T]` の `T` を具体型へ置換できず、
        /// クラスが継承したフィールドの型が **`T` のまま**になる（タスク 9.9）。
        /// パーサは以前からこの情報を持っていた（自動 `__init__` の引数型に使っていた）
        /// が、AST へ載せずに捨てていたので型検査へ届いていなかった。
        base_args: Vec<Vec<String>>,
        /// `@decorator` 構文で付与されたデコレータ式のリスト（上から順、適用は逆順）。
        decorators: Vec<Expr>,
        /// クラス本体の文リスト（`Field` / `FnDef` / `GenDef` などを含む）。
        body: Vec<Stmt>,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
        /// 値テンプレート `<|N: int|>`（依存型）。型検査の前に消えて `None` になる
        dep: Option<Box<super::DepSig>>,
    },
    /// `trait` トレイト定義。
    TraitDef {
        /// トレイト名。
        name: String,
        /// テンプレート型パラメータのリスト（非テンプレートは空リスト）。
        template_params: Vec<TemplateParam>,
        /// トレイト本体の文リスト（抽象メソッドやデフォルト実装を含む）。
        body: Vec<Stmt>,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
        /// 値テンプレート `<|N: int|>`（依存型）。型検査の前に消えて `None` になる
        dep: Option<Box<super::DepSig>>,
    },
    /// `protocol` プロトコル定義。静的型検査のみに使用され、インスタンス化・継承は不可。
    ///
    /// フィールドとメソッドシグネチャ（`...` 本体）のみを宣言する。
    /// 型がプロトコルを満たすかは構造的型付けで検査される。
    ProtocolDef {
        /// プロトコル名。
        name: String,
        /// 型引数（`protocol Holder[T]:` の `T`・6-5）。制約（`T: Trait`）は書けない。
        template_params: Vec<TemplateParam>,
        /// プロトコル本体（フィールド宣言と抽象メソッドシグネチャ）。
        body: Vec<Stmt>,
    },
    /// クラス本体内の型付きフィールド宣言。
    ///
    /// 構文: `[mut|let|const|static mut] name: Type [= default]`
    ///
    /// `= default` は `const` / `static mut` のみ許可。`mut` / `let` への初期値指定は静的型エラー。
    Field {
        /// フィールド名。
        name: String,
        /// フィールドの種別（可変インスタンス変数・不変インスタンス変数・クラス変数）。
        kind: FieldKind,
        /// 型アノテーション文字列（例: `"int"`, `"str"`）。クラスフィールドでは必須。
        type_ann: String,
        /// デフォルト値の式。`const` フィールドは必須、`mut` / `let` は `None` のみ許可（値があれば静的型エラー）。
        default: Option<Expr>,
        /// アクセス可能性（デフォルトは `Public`）。
        access: Accessibility,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
    },
    /// `new_type NewName: OriginalType` — 既存の型と構造的に同一だが名前が異なる新しい型を定義する。
    ///
    /// バインドは常に `const`（再代入はパースエラー）。元の型がクラスの場合はクラス定義をコピー、プリミティブの場合はラッパークラスを自動生成する。
    NewTypeDef {
        name: String,
        /// 元の型の名前（クラス名またはプリミティブ型名）。
        original: String,
        src: Option<SrcRange>,
    },
    /// `exprconst fn` / `exprconst !fn` — **メタ関数**の定義（コンパイル時に展開される）。
    ///
    /// 設計は implementation_logs/comptime_metafn_design.md §1.1。
    /// ⚠ `Stmt::FnDef` と**別の variant にしてある**。同じ variant にフラグを足すと
    /// 36 箇所の構築・照合を書き換えることになるうえ、「メタ関数をどう扱うか」を
    /// 各 walker に決めさせる強制（`language-dev-principles` §2）が働かない。
    MetaFnDef {
        name: String,
        params: Vec<Param>,
        return_type: Option<String>,
        /// 本体の文リスト。展開時に実行される。
        body: Vec<Stmt>,
        /// `true` なら配置メタ関数（`exprconst !fn`）。`quote` で配置し `return` を使えない。
        is_placing: bool,
        /// 元のソースの範囲（診断の位置に使う）。
        src: Option<SrcRange>,
    },
    /// `tag Sorted by is_sorted` — 式で判定できない性質の名前（依存型・dependent_types_plan.md の D-11）。型検査の前に
    /// `pass` になる。
    TagDef { name: String, by: String, span: Span },
    /// `quote <Code 型の式>` — `Code` を AST に変換して**呼び出し位置へ配置**する。
    /// ⚠ **`quote` は関数を抜ける**（設計書 §1.3）。以降の文は到達不能。
    /// メタ関数（`exprconst !fn`）の中でのみ書ける。
    Quote(Expr, Span),
    /// `!装飾子名` / `!装飾子名(引数...)` を宣言の直前行に置いた形（設計書 §1.6 / タスク 1-4）。
    ///
    /// 対象は**クラス宣言・関数宣言・クラスフィールド宣言・変数束縛**。
    /// 展開時に装飾子（メタ関数またはメタ関数を束縛したクロージャ）が呼ばれ、
    /// **対象が第一引数として渡る**。
    ///
    /// ⚠⚠ **対象の文を包む形にしてある**（各文に装飾子用のスロットを足す案は採らなかった）。
    /// 対象が 8 種類以上あるのでスロットを足すと構築箇所が一斉に増えるうえ、
    /// 「装飾子付きの宣言をどう扱うか」を各 walker に決めさせる強制
    /// （`language-dev-principles` §2）が働かなくなる。
    ///
    /// ⚠ `@`（[`Stmt::FnDef`] の `decorators`）とは**別物**。あちらは実行時クロージャ装飾子で、
    /// 据え置きと決まっている（設計書 §1.6）。
    MetaDecorated {
        /// 上から順に並んだ装飾子式。識別子・属性アクセス・呼び出しが書ける。
        decorators: Vec<Expr>,
        /// 各装飾子の `!` の位置（`decorators` と**同じ長さ・同じ順**・タスク 3-9）。
        ///
        /// ⚠ 展開時の診断の「どこで」に使う（これが無いと、装飾子の失敗がどの宣言のものか分からない）。
        spans: Vec<crate::token::Span>,
        /// 装飾される宣言。
        target: Box<Stmt>,
        /// `private:` / `protected:` の中の、配置メタ関数の呼び出しの文（`target`・`decorators` は空）の区切り（`put_in_section`）。
        section: Option<Accessibility>,
    },
    /// `enum Name: variant [= expr] ...` — 整数値に対応する名前付き定数の列挙型定義。
    ///
    /// 各バリアントは**型 `Name` の値**（`value: int` を 1 つ持つインスタンス）として
    /// クラス `Name` の const メンバーに格納される。値は 0 から始まる自動採番、または明示的に指定可能。
    EnumDef {
        name: String,
        /// バリアントのリスト（名前と省略可能な値式のペア）。
        variants: Vec<(String, Option<Expr>)>,
        /// 本体の先頭の docstring（open_bugs.md #87 / #89）。エディタだけが読む（import 先の enum のホバー・`editor_kinds`）。
        /// ⚠ クラス・trait・protocol は本体の先頭の文として持つが、enum は本体の文の列を持たないのでここに置く。
        doc: Option<String>,
        /// 元のソースの範囲（タスク 4-7）。合成された宣言は `None`。
        src: Option<SrcRange>,
    },
    /// `try: ... except Type as name: ... finally: ...` 例外処理構文。
    Try {
        /// `try` 節の本体文リスト。例外が発生するとハンドラに制御が移る。
        body: Vec<Stmt>,
        /// `except` 節のリスト。順に評価され、最初にマッチしたハンドラが実行される。
        handlers: Vec<ExceptHandler>,
        /// `finally` 節の本体文リスト。例外の有無に関わらず常に実行される。
        finally_body: Option<Vec<Stmt>>,
        /// 文の位置（フェーズ10 10-17）。
        span: Span,
    },
    /// `raise [expr]` — 例外の送出または再送出。
    Raise {
        /// 送出する例外式。`None` の場合は bare `raise`（現在の例外を再送出）。
        exc: Option<Expr>,
        /// エラー報告・スタックトレースに使用する位置情報。
        span: Span,
    },
    /// `import[lang] module.submod as alias` — 外部モジュールのインポート。
    ///
    /// パース時に対象ファイルを読み込み変換した tl AST を `body` に格納する。
    /// 型検査器と実行エンジンはどちらも `body` を参照する。
    ///
    /// # フィールド
    /// - `lang`   : 言語識別子（`"py"` など）
    /// - `module` : モジュールパスの各セグメント（`["os", "path"]` for `os.path`）。
    ///   ⚠ Arrow / py のモジュールでは**パーサがファイルごとに一意な名前へ書き換える**
    ///   （[`crate::module_path`]）。実行時のキャッシュ・型レジストリはこれで区別する。
    /// - `alias`  : `as alias` で与えたバインド名。`None` の場合は最後のセグメント名を使用
    /// - `body`   : パース済みの tl AST（モジュールの内容）
    Import {
        lang: String,
        module: Vec<String>,
        /// **ソースに書かれたモジュール表記**（`import[cpp-dll] A.B` の `"A.B"`）。
        ///
        /// ⚠ cpp 系では `module` が**解決済みヘッダパス**（`{source_dir}/A/B.h`）になる。
        /// 実行時にヘッダを読み直すのがそのパスなので変えられないが、その代わり
        /// 「利用者が何と書いたか」が AST から消える（実行時の cpp の読み込みが使う）。
        /// ⇒ `module` が原文と違うときだけ埋める。cpp 系（解決済みヘッダパス）と、
        /// パーサがモジュール名を書き換えた Arrow / py（相対 import の `..util`、
        /// サブディレクトリのファイルが書いた `util` → `pkg.util`・[`crate::module_path`]）。
        source_module: Option<String>,
        alias: Option<String>,
        body: Vec<Stmt>,
        /// 探索の起点（相対 import・[`ImportOrigin`]）。
        origin: ImportOrigin,
        /// この文が**束縛する名前と、そこへ入るモジュール**（[`ImportBind`]）。`None` は束縛しない
        /// （パッケージの連鎖を読み込むためにパーサが足した文）。
        ///
        /// ⚠ 束縛名は**ここでだけ決める**（実行時・型検査・型レジストリ・展開器が読む）。
        ///   以前は各所が「`alias` か `module` の末尾」を自分で計算していた。
        bind: Option<ImportBind>,
    },
    /// `from module import[lang] Name1, Name2 as N2` — 名前を直接スコープに導入するインポート。
    ///
    /// モジュール全体の `body` を保持する点は `Import` と同じ（型検査・キャッシュのため）。
    ///
    /// # フィールド
    /// - `lang`   : 言語識別子（`"py"` など）
    /// - `module` : モジュールパスの各セグメント
    /// - `names`  : `(元の名前, as エイリアス)` のリスト。エイリアスなしは `None`
    /// - `body`   : パース済みの tl AST（モジュールの内容）
    FromImport {
        lang: String,
        module: Vec<String>,
        /// ソースに書かれたモジュール表記（[`Stmt::Import`] の同じ名前のものと同じ）。
        source_module: Option<String>,
        names: Vec<(String, Option<String>)>,
        body: Vec<Stmt>,
        /// 探索の起点（相対 import・[`ImportOrigin`]）。
        origin: ImportOrigin,
    },
    /// `target <- async [->Type]: body` — 非同期タスクを AsyncManager に追加する。
    ///
    /// `target` は `AsyncManager` インスタンスを保持する変数名。
    /// `body` はスレッド上で実行されるブロック本体（`block_return` で値を返す）。
    /// 呼び出し時点でのスコープ変数をディープコピーしてスレッドに渡す。
    AsyncAssign {
        /// AsyncManager を保持する変数名。
        target: String,
        /// 戻り値の型アノテーション（省略可能）。
        return_type: Option<String>,
        /// スレッドで実行される文リスト。
        stmts: Vec<Stmt>,
    },
    /// `break_point` — 実行を一時停止してデバッガ REPL を起動する。
    BreakPoint { span: Span },
    /// `let dbg::name = expr` — デバッガ REPL 内限定の一時変数宣言。再開時に削除される。
    DebugLet(String, Expr),
    /// `source on handler` または `source once handler` — イベントハンドラを購読する。
    ///
    /// - `source`   : `Signal[T]`・`EventSource[T]`・`GoChannel[T]` を返す式。
    /// - `handler`  : ハンドラ関数式（`fn(x): body` または変数名）。
    /// - `is_once`  : `true` の場合 `once` 演算子。呼び出し後に自動解除される。
    /// - `is_async` : `true` の場合、EventLoop 内で別スレッドで実行される非同期ハンドラ。
    /// - `span`     : エラー報告に使用する位置情報。
    EventSubscribe {
        source: Expr,
        handler: Expr,
        is_once: bool,
        is_async: bool,
        span: Span,
    },
    /// `source off handler` — イベントハンドラの購読を解除する（スロットは [`Stmt::EventSubscribe`] の同じ名前のものと同じ）。
    EventUnsubscribe {
        source: Expr,
        handler: Expr,
        span: Span,
    },
}

/// クラス・trait のメンバー（フィールド・`fn`・`gen`）の区切り（`private:` など）。`!装飾子` の包みは中の宣言を見る。メンバーでない文は `None`。
pub fn member_access_mut(stmt: &mut Stmt) -> Option<&mut Accessibility> {
    match stmt {
        Stmt::MetaDecorated { target, .. } => member_access_mut(target),
        Stmt::Field { access, .. } | Stmt::FnDef { access, .. } | Stmt::GenDef { access, .. } => Some(access),
        _ => None,
    }
}

/// クラス・trait の本体の文 `stmt` を、区切り `access` の中に入れる。
///
/// メンバーを足す呼び出し（`Stmt::Expr`）は区切りを持つ場所が無いので、`Stmt::MetaDecorated` の `section` で包む。
pub fn put_in_section(stmt: &mut Stmt, access: &Accessibility) {
    if let Some(slot) = member_access_mut(stmt) {
        slot.clone_from(access);
    } else if let Stmt::MetaDecorated { section, .. } = stmt {
        *section = Some(access.clone());
    } else if matches!(stmt, Stmt::Expr(Expr::Call { .. }, _)) && *access != Accessibility::Public {
        let target = Box::new(std::mem::replace(stmt, Stmt::Pass));
        *stmt = Stmt::MetaDecorated { decorators: Vec::new(), spans: Vec::new(), target, section: Some(access.clone()) };
    }
}

impl Stmt {
    /// **文の位置**（先頭のトークン・フェーズ10 10-17）。位置を持たない文・合成した文（行 0）は `None`。
    ///
    /// 使い道は 3 つ: 型検査のエラーの位置（式が位置を持たないときの代わり）・VM の行テーブル
    /// （traceback の最も内側のフレーム）・デバッガの停止位置の表示。
    ///
    /// ⚠ 文の位置を持たせたのは、以前は**位置が 1 つも無い文があった**から（`let z: str = s` は
    ///   右辺の識別子もリテラルも位置を持たない）。パーサは `parse_stmt` の入口で埋める
    ///   （`Parser::attach_position`）。
    /// ⚠ 位置を持たない種類: `pass` / `block:` など。式文は位置を持つ（open_bugs.md #78）が、型検査は式の側の位置を先に使う。
    ///   定義文（`fn` / `class` …）は `src`（元のソースの範囲）の先頭のトークンの位置。
    pub fn position(&self) -> Option<&Span> {
        let span = match self {
            Stmt::Expr(_, span)
            | Stmt::Let(.., span)
            | Stmt::Const(.., span)
            | Stmt::Mut(.., span)
            | Stmt::Return(_, span)
            | Stmt::Break(span)
            | Stmt::Continue(span)
            | Stmt::LoopYield(_, span)
            | Stmt::Yield(_, span)
            | Stmt::BlockReturn(_, span)
            | Stmt::Freeze(_, span)
            | Stmt::Static(.., span, _)
            | Stmt::LetTuple { span, .. }
            | Stmt::Assign { span, .. }
            | Stmt::CompoundAssign { span, .. }
            | Stmt::AttrAssign { span, .. }
            | Stmt::AttrCompoundAssign { span, .. }
            | Stmt::If { span, .. }
            | Stmt::While { span, .. }
            | Stmt::For { span, .. }
            | Stmt::Match { span, .. }
            | Stmt::Try { span, .. }
            | Stmt::Raise { span, .. }
            | Stmt::Quote(_, span)
            | Stmt::BreakPoint { span }
            | Stmt::EventSubscribe { span, .. }
            | Stmt::EventUnsubscribe { span, .. } => span,
            Stmt::Import { origin, .. } | Stmt::FromImport { origin, .. } => &origin.span,
            Stmt::FnDef { src: Some(src), .. }
            | Stmt::GenDef { src: Some(src), .. }
            | Stmt::ClassDef { src: Some(src), .. }
            | Stmt::TraitDef { src: Some(src), .. }
            | Stmt::EnumDef { src: Some(src), .. }
            | Stmt::NewTypeDef { src: Some(src), .. }
            | Stmt::MetaFnDef { src: Some(src), .. }
            | Stmt::Field { src: Some(src), .. } => &src.tokens.get(src.start)?.span,
            _ => return None,
        };
        (span.line != 0).then_some(span)
    }

    /// 位置のスロットがまだ空（行 0）なら `span` で埋める（パーサの `parse_stmt` の入口・10-17）。
    ///
    /// ⚠ 既に位置を持つ文（`x = ..` の `Assign` など、パーサが個別に付けたもの）は変えない。
    pub(crate) fn fill_position(&mut self, span: &Span) {
        let slot = match self {
            Stmt::Expr(_, s)
            | Stmt::Let(.., s)
            | Stmt::Const(.., s)
            | Stmt::Mut(.., s)
            | Stmt::Return(_, s)
            | Stmt::Break(s)
            | Stmt::Continue(s)
            | Stmt::LoopYield(_, s)
            | Stmt::Yield(_, s)
            | Stmt::Quote(_, s)
            | Stmt::AttrAssign { span: s, .. }
            | Stmt::AttrCompoundAssign { span: s, .. }
            | Stmt::If { span: s, .. }
            | Stmt::While { span: s, .. }
            | Stmt::For { span: s, .. }
            | Stmt::Try { span: s, .. } => s,
            Stmt::Import { origin, .. } | Stmt::FromImport { origin, .. } => &mut origin.span,
            _ => return,
        };
        if slot.line == 0 {
            *slot = span.clone();
        }
    }
}

/// `try` 文内の単一の `except` 節を表す。
///
/// # フィールド
/// - `exc_type` : キャッチする例外型の名前（例: `"ValueError"`）。`None` は bare `except:`（全捕捉）。
/// - `name`     : 捕捉した例外を束縛する変数名（`as e` の `e`）。省略可能。
/// - `body`     : このハンドラの本体文リスト。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
pub struct ExceptHandler {
    /// キャッチする例外型名（例: `"ValueError"`）。`None` は bare `except:`（すべての例外を捕捉）。
    pub exc_type: Option<String>,
    /// 捕捉した例外を束縛する変数名（`as e` の `e`）。省略した場合は `None`。
    pub name: Option<String>,
    /// `except E as mut e`: 可変の束縛にする（D-11・2-10）。Python で定義した例外（CPython のオブジェクト）を受けるならこれが要る。
    pub name_mut: bool,
    /// このハンドラの本体文リスト。
    pub body: Vec<Stmt>,
}

/// クラス・トレイトメンバーのアクセス可能性。
///
/// クラス本体内で `public:` / `private:` / `protected:` セクションで指定する。
/// 指定がない場合のデフォルトは `Public`。
///
/// # バリアント
/// - `Public`    : どこからでもアクセス可能（デフォルト）。
/// - `Private`   : 同じクラスのメソッド内からのみアクセス可能。
/// - `Protected` : 同じクラスまたは継承クラス（トレイト）のメソッド内からアクセス可能。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq)]
pub enum Accessibility {
    /// どこからでもアクセス可能（デフォルト）。
    Public,
    /// 同じクラスのメソッド内からのみアクセス可能。
    Private,
    /// 同じクラスまたは継承クラスのメソッド内からアクセス可能。
    Protected,
}

impl Default for Accessibility {
    /// デフォルト値として `Public` を返す。
    ///
    /// クラス/トレイト本体でアクセス修飾子が指定されていない場合に使用される。
    fn default() -> Self {
        Self::Public
    }
}

/// クラスフィールド宣言の種別。
///
/// クラス本体での変数宣言は `mut` / `let` / `const` / `static mut` の4種類。
/// `mut` / `let` は初期値不可（静的型エラー）。`const` は初期値必須。`static mut` は初期値任意。
///
/// # バリアント
/// - `Mut`       : 可変インスタンス変数 (`mut name: Type`)。コンストラクタで初期化必須。
/// - `Let`       : 不変インスタンス変数 (`let name: Type`)。`__init__` 内の初回代入のみ許可。
/// - `Const`     : クラス変数 (`const name: Type = default`)。全インスタンスで共有。代入不可。
/// - `StaticMut` : 共有可変クラス変数 (`static mut name: Type [= default]`)。全インスタンスで共有。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    /// 可変インスタンス変数 (`mut name: Type`)。初期値は持てない（静的型エラー）。
    /// コンストラクタ（`__init__`）で必ず初期化する。以降も `self.name = value` で再代入可能。
    Mut,
    /// 不変インスタンス変数 (`let name: Type`)。初期値は持てない（静的型エラー）。
    /// `__init__` 内での初回代入のみ許可。それ以降の代入は実行時 `TypeError`。
    Let,
    /// クラス変数 (`const name: Type = default`)。必ず初期値が必要。
    /// すべてのインスタンスで共有される。インスタンス経由・クラス名経由どちらでもアクセス可能。
    /// 代入は実行時 `TypeError`。
    Const,
    /// 静的可変クラス変数 (`static mut name: Type [= default]`)。
    /// すべてのインスタンスで共有される可変セル。インスタンス経由・クラス名経由どちらでもアクセス・代入可能。
    StaticMut,
}

/// `static mut` のキーの型引数の中の「名前@ファイル|」（`meta_expand::trait_statics`）のファイルを `file` で置き換える。
pub fn map_key_files(args: &str, file: impl Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut rest = args;
    while let Some((before, after)) = rest.split_once('@') {
        let Some((path, tail)) = after.split_once('|') else { break };
        out += &format!("{before}@{}|", file(path));
        rest = tail;
    }
    out + rest
}

/// 位置 `span` に書いた `static mut` のセルのキー。`args` はテンプレートの具体化の写しの型引数（[`Stmt::Static`] の 5 つ目）、`file` は
/// ファイルの表し方（生成コードは、読み込む側が直す名前を書く・`llvm_codegen::src_names`）。
///
/// 具体化は同じ宣言の写しなので、位置だけでは `f[int]` と `f[str]` が 1 つのセルを使い、`list[str]` の変数に `int` が入った
/// （open_bugs.md #75・2026-12-26 の利用者の決定: C++ と同じく、具体化ごとに別の変数）。
///
/// 例: `a.ar` の 2 行目の `static mut` は、`remember[int]` の写しでは `a.ar[int]` の 2 行目
pub fn static_key(span: &Span, args: Option<&[String]>, file: impl Fn(&str) -> String) -> Span {
    let mut key = file(&span.file);
    if let Some(args) = args.filter(|a| !a.is_empty()) {
        key = format!("{key}[{}]", map_key_files(&args.join(", "), &file));
    }
    Span { file: key.into(), ..span.clone() }
}
