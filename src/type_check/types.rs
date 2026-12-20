use std::collections::HashMap;

// ---------------------------------------------------------------------------
// Built-in type names (for the editor's completion)
// ---------------------------------------------------------------------------

/// 型注釈に書ける組み込みの型名 1 つ。
// ルートの bin は使わない（使うのは `arrow-frontend` の `ar_builtin_types` とテスト）
#[allow(dead_code)]
pub struct BuiltinTypeName {
    /// 書く名前（`list`）
    pub name: &'static str,
    /// 型引数まで含めた書き方（`list[T]`）。型引数を取らなければ `name` と同じ
    pub form: &'static str,
    /// 型引数の数（`dict[K, V]` は 2・可変長の `Union` などは最小の数）。0 は `[..]` を取らない
    /// （`function` は書き方が違うので 0）。テストが `name[int, ..]` を組んで解決できるか確かめる
    pub arity: usize,
    /// 書き方の説明（補完の detail に出す）
    pub doc: &'static str,
}

/// **型注釈に書ける組み込みの型名の一覧**（VS Code 拡張の補完が wasm 経由で受け取る・`ar_builtin_types`）。
///
/// `builtins.ars` では `int` / `str` / `float` … が**変換関数**（`fn int(..)`）として宣言されているので、
/// 宣言表から補完を作ると型の位置に型名が出なかった。拡張に一覧を持たせると型検査器と食い違うので、
/// [`InferredType::from_ann`] の表の隣に置く。
///
/// ⚠ `from_ann` に名前を足したらここにも足すこと。逆向き（ここにあって `from_ann` が知らない名前）は
///   テスト `builtin_type_names_resolve` が落とす。C ABI の型は [`crate::ast::C_ABI_TYPES`] から足す。
/// ⚠ `builtins.ars` で宣言している型（プロトコル・`FileObject`・列挙）はここに書かない（宣言表から出る）。
// ルートの bin は使わない（使うのは `arrow-frontend` の `ar_builtin_types` とテスト）
#[allow(dead_code)]
pub const BUILTIN_TYPE_NAMES: &[BuiltinTypeName] = &[
    BuiltinTypeName { name: "int", form: "int", arity: 0, doc: "整数（i64）" },
    BuiltinTypeName { name: "uint", form: "uint", arity: 0, doc: "符号なし整数（int の所へは int にして入る）" },
    BuiltinTypeName { name: "float", form: "float", arity: 0, doc: "浮動小数点数（f64）" },
    BuiltinTypeName { name: "complex", form: "complex", arity: 0, doc: "複素数" },
    BuiltinTypeName { name: "str", form: "str", arity: 0, doc: "文字列" },
    BuiltinTypeName { name: "bytes", form: "bytes", arity: 0, doc: "バイト列" },
    BuiltinTypeName { name: "bool", form: "bool", arity: 0, doc: "真偽値" },
    BuiltinTypeName { name: "None", form: "None", arity: 0, doc: "値が無いこと" },
    BuiltinTypeName { name: "Undefined", form: "Undefined", arity: 0, doc: "未定義の値" },
    BuiltinTypeName { name: "Any", form: "Any", arity: 0, doc: "任意の型（使う前に型を確かめる）" },
    BuiltinTypeName { name: "object", form: "object", arity: 0, doc: "すべての値の基底（静的には Any と同じ）" },
    BuiltinTypeName { name: "Self", form: "Self", arity: 0, doc: "このクラス自身の型" },
    BuiltinTypeName { name: "list", form: "list[T]", arity: 1, doc: "リスト" },
    BuiltinTypeName { name: "dict", form: "dict[K, V]", arity: 2, doc: "辞書" },
    BuiltinTypeName { name: "set", form: "set[T]", arity: 1, doc: "集合" },
    BuiltinTypeName { name: "frozenset", form: "frozenset[T]", arity: 1, doc: "変更できない集合" },
    BuiltinTypeName { name: "tuple", form: "tuple[T, ...]", arity: 1, doc: "タプル" },
    BuiltinTypeName { name: "fixed_list", form: "fixed_list[T]", arity: 1, doc: "長さを変えないリスト" },
    BuiltinTypeName { name: "list_like", form: "list_like[T]", arity: 1, doc: "list / fixed_list のどちらも受ける" },
    BuiltinTypeName { name: "py_list", form: "py_list[T]", arity: 1, doc: "CPython の list（`=>` で変換）" },
    BuiltinTypeName { name: "py_dict", form: "py_dict[K, V]", arity: 2, doc: "CPython の dict（`=>` で変換）" },
    BuiltinTypeName { name: "py_set", form: "py_set[T]", arity: 1, doc: "CPython の set（`=>` で変換）" },
    BuiltinTypeName { name: "Option", form: "Option[T]", arity: 1, doc: "T か None" },
    BuiltinTypeName { name: "Result", form: "Result[T, E]", arity: 2, doc: "成功の値かエラー" },
    BuiltinTypeName { name: "Union", form: "Union[A, B, ...]", arity: 2, doc: "いずれかの型" },
    BuiltinTypeName { name: "Intersection", form: "Intersection[A, B, ...]", arity: 2, doc: "すべての型を満たす" },
    BuiltinTypeName { name: "type", form: "type[T]", arity: 1, doc: "型そのもの" },
    BuiltinTypeName { name: "generator", form: "generator[T]", arity: 1, doc: "gen 関数が返すジェネレータ" },
    BuiltinTypeName { name: "function", form: "function[params] -> R", arity: 0, doc: "関数" },
    BuiltinTypeName { name: "Ptr", form: "Ptr[T]", arity: 1, doc: "C のポインタ" },
    BuiltinTypeName { name: "Code", form: "Code", arity: 0, doc: "コード片（メタプログラミング）" },
    BuiltinTypeName { name: "meta_instance", form: "meta_instance", arity: 0, doc: "インスタンスのメタ情報" },
    BuiltinTypeName { name: "meta_function", form: "meta_function", arity: 0, doc: "関数のメタ情報" },
    BuiltinTypeName { name: "meta_class", form: "meta_class", arity: 0, doc: "クラスのメタ情報" },
    BuiltinTypeName { name: "meta_member", form: "meta_member", arity: 0, doc: "メンバのメタ情報" },
];

// ---------------------------------------------------------------------------
// Inferred type
// ---------------------------------------------------------------------------

/// 文字列 `s` をブラケット深さ 0 のカンマで分割する。
fn split_top_level_commas(s: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
            }
            ',' if depth == 0 => {
                result.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    result.push(&s[start..]);
    result
}

/// `split_top_level_commas` と同様だが `[` / `]` と `{` / `}` の両方を深さに数える。
fn split_top_level_commas_fn(s: &str) -> Vec<&str> {
    let mut result = Vec::new();
    let mut depth = 0usize;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '[' | '{' => depth += 1,
            ']' | '}' => {
                depth = depth.saturating_sub(1);
            }
            ',' if depth == 0 => {
                result.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    result.push(&s[start..]);
    result
}

/// 関数型アノテーションの 1 パラメータ。
///
/// - `name`        : パラメータ名（位置引数の場合は `"param1"` などの自動生成名になる場合もある）
/// - `mutable`     : `mut` 修飾子の有無。`true` なら可変引数として扱う
/// - `ty`          : パラメータの推論済み型
/// - `has_default` : デフォルト値を持つか（＝呼び出しで省略可能か）
#[derive(Debug, Clone, PartialEq)]
pub struct FnTypeParam {
    /// パラメータ名。
    pub name: String,
    /// `mut` 修飾子の有無。
    pub mutable: bool,
    /// パラメータの推論済み型。
    pub ty: InferredType,
    /// デフォルト値を持つか。`true` なら呼び出し時に省略できる。
    ///
    /// ⚠ **型注釈（`fn(int, str)->int`）にはデフォルトを書けない**ので、注釈由来の
    /// `FnTypeParam` は常に `false`。`true` になるのは `Stmt::FnDef` から組み立てる
    /// 経路（`collect_module_types`＝`import` したモジュールのメンバ）だけ。
    pub has_default: bool,
}

/// メタ情報型の種別（設計書 §1.5 / タスク 1-5）。
///
/// ⚠ **フィールドとメソッドは別の型に分ける**（`meta_member` と `meta_function`）。
/// 射影の一覧（D12・タスク 4-1）はこの種別ごとに決まる。
///
/// ⚠⚠ 種別を足すときは、**種別で分岐している箇所をすべて網羅 match にしておくこと**
/// （`language-dev-principles` §2）。今はまだ分岐が無いので、最初の分岐を書く人が
/// この約束を引き受ける。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetaKind {
    /// `meta_instance` — 値（インスタンス）のメタ情報。
    Instance,
    /// `meta_function` — 関数・メソッドのメタ情報。
    Function,
    /// `meta_class` — クラス・トレイト・enum のメタ情報。
    Class,
    /// `meta_member` — クラスのフィールドのメタ情報。
    Member,
}

impl std::fmt::Display for MetaKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Instance => write!(f, "meta_instance"),
            Self::Function => write!(f, "meta_function"),
            Self::Class => write!(f, "meta_class"),
            Self::Member => write!(f, "meta_member"),
        }
    }
}

/// **メンバーが確定している** Arrow のモジュール（[`InferredType::Namespace`] の 2 つ目）。
///
/// ⚠ メンバーは、モジュールの最上位で束縛される名前すべて（宣言・import の束縛＝再エクスポート）と、
///   プログラムのどこかで import されるサブモジュール（`TypeChecker::module_children`）。
#[derive(Debug, Clone, PartialEq)]
pub struct ClosedModule {
    /// モジュールの名前（`lib.deep`・エラーの表示用）。
    pub name: String,
}

/// 変数の**属性**（宣言のキーワード）。**書き換えられるかは型ではなくこれで決まる**。
///
/// | 属性 | 付け替え（`x = ..`） | 中身の書き換え（`x[0] = ..` / `x.f = ..` / `x.append(..)`） |
/// |---|---|---|
/// | `Const` / `Let` | できない | できない |
/// | `Mut` | できる | できる |
/// | `Imported` | できない | 元の宣言の属性に従う（`from m import X` で取り込んだ名前） |
///
/// ⚠ import したモジュールのグローバル変数も、この属性を**名前空間ごと持ち出す**（[`ModuleVars`]）。
///   import した後も、型と同じく属性が分かっていなければならない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VarAttr {
    Const,
    Let,
    Mut,
    /// `from m import X` で取り込んだ名前。`contents_mutable` は元の宣言が `mut` か。
    Imported { contents_mutable: bool },
}

impl VarAttr {
    /// 中身を書き換えられるか。
    pub fn contents_mutable(self) -> bool {
        match self {
            VarAttr::Mut => true,
            VarAttr::Imported { contents_mutable } => contents_mutable,
            VarAttr::Const | VarAttr::Let => false,
        }
    }
}

/// import したモジュールの**グローバル変数の属性**（[`InferredType::Namespace`] の 3 つ目）。
///
/// メンバーの型は名前空間の 1 つ目にある。ここには変数（`const` / `let` / `mut` と、取り込んだ名前）
/// だけが載る（関数・クラスは載らない）。⚠ エディタでもスタブにグローバル変数が書かれていれば載る
/// （メンバーが確定しているかどうか＝[`ClosedModule`] とは別）。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModuleVars {
    /// モジュールの名前（`a.b`・エラーの表示用）。
    pub name: String,
    /// 名前 → 属性。
    pub attrs: HashMap<String, VarAttr>,
}

/// `Ptr[T]` の要素（ffi_value_exchange_plan.md 3-3・D-3・D-12）。
///
/// ⚠ `InferredType` とは別に持つ。C の幅が要るから（`Ptr[int32]` と `Ptr[int64]` は指す先の並びが違う別の型だが、
///   `InferredType` では `int32` も `int64` も `Int` になる）。
#[derive(Debug, Clone, PartialEq)]
pub enum PtrElem {
    /// 要素型を書いていない `Ptr`（型テストの `x is Ptr` だけ。注釈では書けない・`is_bare_container`）。
    Unknown,
    /// `Ptr[void]`。どの `Ptr` もここへ暗黙に変換できる（`void*` の引数はどの `Ptr` でも受ける）。展開はできない
    Void,
    /// C の幅つきの数値（`int8` … `uint64` / `float32` / `float64`）。名前は `ast::c_abi_base_type` が知っている綴り
    Num(&'static str),
    /// 構造体・クラス（`NamedInstance` など）。`Ptr[Db]` と `Ptr[FILE]` は別の型
    Type(InferredType),
}

impl PtrElem {
    /// 注釈の要素（`Ptr[...]` の中身）から作る。
    pub fn from_ann(inner: &str) -> Self {
        const NUMS: [&str; 10] =
            ["int8", "int16", "int32", "int64", "uint8", "uint16", "uint32", "uint64", "float32", "float64"];
        if inner == "void" {
            return Self::Void;
        }
        if let Some(n) = NUMS.iter().find(|n| **n == inner) {
            return Self::Num(n);
        }
        Self::Type(InferredType::from_ann(inner).unwrap_or_else(|| InferredType::NamedInstance(inner.to_string())))
    }

    /// `to_list()` の要素の型。展開できない（`void` / 要素型不明）なら `None`。
    pub fn list_elem(&self) -> Option<InferredType> {
        match self {
            Self::Num(n) => InferredType::from_ann(crate::ast::c_abi_base_type(n)?),
            Self::Type(t) => Some(t.clone()),
            Self::Void | Self::Unknown => None,
        }
    }

    /// `to_bytes()` ができる文字型か（`char` = `int8` / `uint8`、`wchar_t` / char16_t = `uint16`）。
    pub fn is_char(&self) -> bool {
        matches!(self, Self::Num("int8" | "uint8" | "uint16"))
    }

    /// `Ptr[self]` を期待する場所へ `Ptr[arg]` を渡せるか。同じ要素型どうしと、どの `Ptr` から `Ptr[void]` へ
    /// （逆向きの `Ptr[void]` → `Ptr[T]` は `mustbe Ptr[T]` で検査して変換する）。
    pub fn accepts(&self, arg: &PtrElem) -> bool {
        matches!(self, Self::Void | Self::Unknown) || self == arg
    }
}

impl std::fmt::Display for PtrElem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unknown => Ok(()),
            Self::Void => write!(f, "void"),
            Self::Num(n) => write!(f, "{n}"),
            Self::Type(t) => write!(f, "{t}"),
        }
    }
}

/// 型推論システムが扱う型を表す列挙型。プリミティブ型・コレクション型・Union 型・関数型などを網羅する。
#[derive(Debug, Clone, PartialEq)]
pub enum InferredType {
    /// `int` プリミティブ型。
    Int,
    /// `uint` — 符号なし 64 ビットの整数（`uint()`・`id(x).value`・`AsyncManager.num_thread`）。`int` を期待する所へは暗黙に
    /// 入る（型検査が式に `int` へのキャストのフラグを焼き入れる・`AstAnnotations::set_uint_to_int`・open_bugs.md #1）。
    UInt,
    /// `float` プリミティブ型。
    Float,
    /// `complex` プリミティブ型（実部・虚部それぞれ f64）。
    Complex,
    /// `str` プリミティブ型。
    Str,
    /// `bytes` — 不変のバイト列（ffi_value_exchange_plan.md 3-1・D-9）。`str` とは別の型で、変換は
    /// `bytes.decode(encoding)` / `str.encode(encoding)` で明示的に行う。添字は `int`、スライス・`+` / `*` は `bytes`、
    /// 反復は `int`（python_builtins_plan.md のタスク 3-1）。
    Bytes,
    /// `bool` プリミティブ型。
    Bool,
    /// `None` 型（値が存在しないことを表す）。
    None,
    /// `Undefined` 型（外部ライブラリのメンバが未定義の状態を表す）。
    /// 変数への代入は禁止。条件判定・型アノテーション・引数としてのみ使用可能。
    Undefined,
    /// `Code` — `code:` ブロックが作る AST 断片（設計書 §1.2 / タスク 1-5）。
    ///
    /// ⚠⚠ **メタ関数の外へ持ち出せない。** 実行時には存在しない値なので、
    /// 通常の変数に束縛できてしまうと「実行時に評価できない値」が普通の型検査を
    /// すり抜ける。⇒ 束縛点で弾く（`TypeErrorKind::CodeEscapesMetafunction`）。
    Code,
    /// メタ情報型（`^` が返す。設計書 §1.5 / タスク 1-5）。
    ///
    /// ⚠ どの種別が返るかは**対象によって変わる**。対象の解決は展開器の仕事なので、
    /// `^x` の推論は今はまだ [`InferredType::Unresolved`]（4-1 で射影ごと入れる）。
    /// ここで足しているのは**注釈として書けるようにする**ため（メタ関数の仮引数は
    /// 注釈必須なので、これが無いとメタ関数そのものが書けない）。
    Meta(MetaKind),
    /// 要素型未知のリスト型 `list`。
    List,
    /// 要素型既知のリスト型 `list[T]`。
    ListOf(Box<InferredType>),
    /// 要素型未知の固定長リスト型 `fixed_list`（型検査で変更禁止）。
    FixedList,
    /// 要素型既知の固定長リスト型 `fixed_list[T]`。
    FixedListOf(Box<InferredType>),
    /// `list` と `fixed_list` の両方を受け入れる抽象リスト型 `list_like`。
    ListLike,
    /// 要素型既知の抽象リスト型 `list_like[T]`。
    ListLikeOf(Box<InferredType>),
    /// 外部のメモリを指す `Ptr[T]`（ffi_value_exchange_plan.md 3-3・D-3）。コンストラクタは無く、外部の関数だけが返す。
    /// できるのは比較・C へ渡し返す・`release()`・`to_list()` / `to_bytes()`。アドレスは見せない。
    Ptr(Box<PtrElem>),
    /// **要素型既知のイテレータ**（`enumerate` / `zip` の戻り値、`gen` の産出列）。
    ///
    /// ⚠⚠ `ListOf` / `ListLikeOf` で代用してはいけない。実行時の値は
    /// `Value::Generator` で、添字も `len()` も効かない。「反復すると `T` が出る」
    /// という**それだけ**を表す型。
    /// ⚠ 反復以外の操作は `NamedInstance("generator")` と同じく素通し（メンバー情報を
    /// 持たないので存在検査は効かない）。
    IteratorOf(Box<InferredType>),
    /// 型値（クラス自体）を表す `type` 型。型引数なし。
    TypeVal,
    /// 具体的な内部型を持つ型値 `type[T]`（例: `type[int]`, `type[MyClass]`）。
    TypeValOf(Box<InferredType>),
    /// クラス・トレイト本体内でのみ有効な自己参照型 `Self`。
    SelfType,
    /// ユーザー定義クラスのインスタンス型。内部文字列はクラス名。
    NamedInstance(String),
    /// **具体化済みのユーザ定義ジェネリクス**（`Box[int]` / `Pair[int, str]`）。
    ///
    /// ⚠⚠ これが無いと `let x: Box[int]` の型引数が型検査へ届かない。`NamedInstance("Box")`
    /// に落ちると、フィールド型を `class_field_details("Box")` から引いて**置換前の `T`**
    /// を得てしまい、`T` は使用箇所では見えない型変数なので 0-2/0-3 の照合が
    /// `field 'v' of class 'Box' is declared 'T'` という**偽陽性**を出す（実測）。
    ///
    /// ⚠ 等値は**名前と引数の両方**で決まる（`Box[int]` ≠ `Box[str]`）。これは
    /// 実体化ごとに別クラスを作る実行時の扱い（Phase T のメモ化）と整合する。
    GenericInstance {
        /// テンプレートの名前（`Box`）。
        name: String,
        /// 具体化された型引数（宣言順）。
        args: Vec<InferredType>,
    },
    /// プロトコル型。1 つ目はプロトコル名、2 つ目は型引数（`Holder[int]` の `int`・総称でなければ空・
    /// pandas_import_plan.md の 6-5）。静的型検査のみで使用。
    /// 変数がこの型の場合、代入時にプロトコル適合チェックが行われる（型引数を置き換えた要求と構造で照合する）。
    Protocol(String, Vec<InferredType>),
    /// 動的型エスケープ `Any`。演算子の型検査を抑制するため明示的なダウンキャストが必要。
    Any,
    /// `Union[T1, T2, ...]` 型。`Option[T]` は `Union[T, None]` の糖衣構文。
    Union(Vec<InferredType>),
    /// `Result[T, E]` 型。成功時の Ok 型 T と失敗時の Err 型 E を保持する特殊な Union 型。
    /// T と E は異なる型でなければならない。ガード節 (`x.is_OK()` / `x.is_ERR()`) なしでは直接使用不可。
    Result(Box<InferredType>, Box<InferredType>),
    /// `Intersection[T1, T2, ...]` 型。すべての構成型のサブクラスであるかプロトコルを満たすことを表す。
    /// 構成型のすべてのメンバーにダウンキャストなしでアクセスできる。
    Intersection(Vec<InferredType>),
    /// 要素型未知の辞書型 `dict`。
    Dict,
    /// キー型・値型既知の辞書型 `dict[K, V]`。
    DictOf(Box<InferredType>, Box<InferredType>),
    /// 要素型未知の集合型 `set`。
    Set,
    /// 要素型既知の集合型 `set[T]`。
    SetOf(Box<InferredType>),
    /// 要素型未知の不変集合型 `frozenset`（python_builtins_plan.md のタスク 3-1）。`Set` と同じく注釈には書けない
    /// （素の容器・タスク 8.1）。型テスト位置（`x is frozenset`）と Python 由来の値のためにある。
    FrozenSet,
    /// 要素型既知の不変集合型 `frozenset[T]`（タスク 3-1）。`set[T]` とは互いに代入できない（別の型）。
    FrozenSetOf(Box<InferredType>),
    /// `py_list[T]` — **中身が CPython の list** の組み込みの型（pandas_import_plan.md の D-12・2-7）。実行時の値は
    /// `Value::PyObject` で、操作は Python の意味（CPython を呼ぶ）。Arrow の `list[T]` とは互いに代入できず、キャスト `=>` で写す。
    ///
    /// ⚠ 要素型が `Unresolved` のものは型引数を書かない `py_list`（型テストの `x is py_list` だけ。注釈では素の容器と同じく弾く・
    ///   [`Self::is_bare_container`]）。
    PyList(Box<InferredType>),
    /// `py_dict[K, V]` — 中身が CPython の dict（D-12・2-7）。`PyList` と同じ規則（要素型が `Unresolved` なら素の `py_dict`）。
    PyDict(Box<InferredType>, Box<InferredType>),
    /// `py_set[T]` — 中身が CPython の set（D-12・2-7）。`PyList` と同じ規則。
    PySet(Box<InferredType>),
    /// タプル型 `tuple[T1, T2, ...]`。各要素に独立した型を持つ。
    Tuple(Vec<InferredType>),
    /// **要素型も要素数も未知**のタプル型 `tuple`（タスク 8.3）。
    ///
    /// ⚠⚠ `Tuple(Vec<_>)` は**要素数が固定**なので、素の `tuple` 注釈を表せない。
    /// `List` / `Dict` / `Set` と同じ「型引数を書かなかった容器」の位置づけで、
    /// `ListOf` に対する `List` に相当する。名前が `TupleOf` / `Tuple` にならないのは
    /// **既存の `Tuple` が「型引数つき」側**だから（改名は影響が大きいので見送った）。
    ///
    /// ⚠ 適合は **`Tuple(_)` → `TupleAny` の一方向だけ**（D-3）。
    /// 逆を許すと「要素数も型も判らない値」が `tuple[int, str]` として通ってしまう。
    ///
    /// ⚠ 8.1（素の容器型注釈を禁止するか）の判断対象に**これも含まれる**。
    /// `tuple` だけ特別扱いすると `list` / `dict` / `set` と規則が割れるので、
    /// 禁止するなら 4 つまとめて禁止すること。
    TupleAny,
    /// モジュールやパッケージを表す名前空間型。メンバー名 → 推論済み型のマップ。
    ///
    /// 2 つ目は **メンバーが確定している** Arrow のモジュールの情報（[`ClosedModule`]）。
    /// `Some` のとき、マップに無い名前の属性・`from … import` は静的エラー（2026-10-02）。
    /// 外部言語（cpp / cs / js / rs）のスタブと、import 先を読めていないエディタでは `None`（開いている）。
    Namespace(HashMap<String, InferredType>, Option<Box<ClosedModule>>, Box<ModuleVars>),
    /// Python モジュール (`import[py]`・CPython で実行する) を表す名前空間型。
    /// `Namespace` と異なり、未知のメンバーアクセスは `Unresolved` ではなく `Any` を返す。
    /// ⚠ 以前は 2 つ目に「CPython で実行するか」を持っていた（変換して Arrow が実行するモジュールと分けるため・3-3 で外した）。
    PyNamespace(HashMap<String, InferredType>),
    /// 推論に失敗した・または未解決の型（エラーの伝播抑制のため使用する）。
    Unresolved,
    /// **下端型（⊥ / Never）**。決定 D-11・タスク 4.1。
    ///
    /// 「値が 1 つも無い型」で、**あらゆる型へアップキャストできる**。
    /// 空のコレクションリテラル（`[]` / `{}` / `()`）の要素型に使う。
    ///
    /// ⚠⚠ **`Any`（上端）では駄目。方向が逆になる。** `Any` は要素型の上端なので
    /// `list[Any]` は `list[int]` の**スーパータイプ**で、`list[Any]` → `list[int]` は
    /// ダウンキャスト。D-3（アップキャストのみ）のもとでは
    /// `mut xs: list[int] = []` が落ちてしまう（実測）。
    ///
    /// ⚠ **注釈としては書けない**（`from_ann` は解釈しない）。推論の内部表現専用。
    /// ⚠ 注釈なしの束縛（`let xs = []`）は `list[Any]` を既定値にする（D-11 / U-6）。
    /// `Never` のまま束縛すると「要素を足せない空リスト」になってしまう。
    Never,
    /// 関数型 `function[params]->R` または `function{params}->R`。
    /// - `params`: `None` は型引数なし（シグネチャ未確定）、`Some(vec)` は型付きパラメータリスト
    /// - `return_type`: 戻り値の型
    Function {
        /// `None` はシグネチャ未確定（`function` のみ）、`Some(vec)` は型付きパラメータリスト。
        params: Option<Vec<FnTypeParam>>,
        /// 戻り値の型。
        return_type: Box<InferredType>,
        /// 束縛メソッド（`c.add` を値として読んだもの）が**不変のレシーバを書き換える**とき
        /// `(メソッドの名前, レシーバの根の名前)`（python_builtins_plan.md のタスク 1-11）。
        ///
        /// 呼ぶと `MutatingMethodOnImmutable`（`c.add(1)` を直接書いたのと同じエラー）。束縛すること
        /// 自体はエラーにしない（関数の値が不変であることと、その関数がレシーバを書き換えることは別の話）。
        /// それ以外の関数型は `None`。
        mutates_immutable: Option<Box<(String, String)>>,
    },
}

impl InferredType {
    /// 型と、その中に現れる型を**前順で**すべて訪ねる（`collect_type_names` と `Ptr` の要素の検査が共有する唯一の歩き方）。
    ///
    /// ⚠ `_ => {}` は子を持たない型（プリミティブ・素の容器・`Namespace` など）。子を持つ変種を足したら、ここに足すこと。
    pub fn for_each_type(&self, f: &mut dyn FnMut(&InferredType)) {
        f(self);
        match self {
            Self::GenericInstance { args, .. } | Self::Protocol(_, args) => {
                for a in args {
                    a.for_each_type(f);
                }
            }
            Self::ListOf(t)
            | Self::FixedListOf(t)
            | Self::ListLikeOf(t)
            | Self::SetOf(t)
            | Self::FrozenSetOf(t)
            | Self::IteratorOf(t)
            | Self::PyList(t)
            | Self::PySet(t)
            | Self::TypeValOf(t) => t.for_each_type(f),
            Self::PyDict(k, v) => {
                k.for_each_type(f);
                v.for_each_type(f);
            }
            // 構造体の要素（`Ptr[Db]`）も訪ねる（名前の存在検査の対象）
            Self::Ptr(e) => {
                if let PtrElem::Type(t) = &**e {
                    t.for_each_type(f);
                }
            }
            Self::DictOf(k, v) | Self::Result(k, v) => {
                k.for_each_type(f);
                v.for_each_type(f);
            }
            Self::Union(ts) | Self::Intersection(ts) | Self::Tuple(ts) => {
                for t in ts {
                    t.for_each_type(f);
                }
            }
            Self::Function { params, return_type, .. } => {
                for p in params.iter().flatten() {
                    p.ty.for_each_type(f);
                }
                return_type.for_each_type(f);
            }
            _ => {}
        }
    }

    /// 型の中に現れる**クラス名らしき名前**をすべて集める（タスク 8.5）。
    pub fn collect_type_names(&self, out: &mut Vec<String>) {
        self.for_each_type(&mut |t| match t {
            Self::NamedInstance(n) | Self::Protocol(n, _) => out.push(n.clone()),
            Self::GenericInstance { name, .. } => out.push(name.clone()),
            _ => {}
        });
    }

    /// `Ptr[T]` の要素に書けない型（C の型でも構造体でもないもの: `Ptr[int]` / `Ptr[str]` / `Ptr[list[int]]` …）を集める（3-3）。
    /// ⚠ Arrow の `int` は C の幅を持たないので、指す先を読めない。`int32` / `int64` などと書く。
    pub fn collect_bad_ptr_elems(&self, out: &mut Vec<InferredType>) {
        self.for_each_type(&mut |t| {
            if let Self::Ptr(e) = t {
                if let PtrElem::Type(inner) = &**e {
                    if !matches!(inner, Self::NamedInstance(_) | Self::GenericInstance { .. }) {
                        out.push(inner.clone());
                    }
                }
            }
        });
    }

    /// **要素型を知らない容器型**か（タスク 8.1・案 A）。
    ///
    /// ⚠ 注釈位置では弾く（`TypeChecker::check_ann_not_bare`）。
    /// **型テスト位置（`is` / `mustbe` / `case`）では弾かない** —— そこでは
    /// 「list かどうか」を問う正しい用法だから。
    /// ⚠ `Tuple(Vec<_>)`（型引数つき）は**含まない**。含むのは `TupleAny` だけ。
    pub fn is_bare_container(&self) -> bool {
        matches!(
            self,
            Self::List
                | Self::FixedList
                | Self::ListLike
                | Self::Dict
                | Self::Set
                | Self::FrozenSet
                | Self::TupleAny
        ) || matches!(self, Self::Ptr(e) if **e == PtrElem::Unknown)
            || matches!(self, Self::PyList(e) | Self::PySet(e) | Self::PyDict(e, _) if **e == Self::Unresolved)
    }

    /// CPython のオブジェクトから読んだ値を照合するときの型（pandas_import_plan.md の 2-12）。中の `py_list` などは外側の種類だけ見る
    /// （要素は読むときに照合するので、`d["k"]` を読むたびに中の list を全部見ない）。照合しても何も分からない型（`Any` など）は
    /// `None`。
    pub fn python_read_check(&self) -> Option<InferredType> {
        fn shallow(t: &InferredType) -> InferredType {
            use InferredType as T;
            match t {
                T::PyList(_) => T::PyList(Box::new(T::Unresolved)),
                T::PySet(_) => T::PySet(Box::new(T::Unresolved)),
                T::PyDict(..) => T::PyDict(Box::new(T::Unresolved), Box::new(T::Unresolved)),
                T::Tuple(ts) => T::Tuple(ts.iter().map(shallow).collect()),
                T::Union(ts) => T::Union(ts.iter().map(shallow).collect()),
                other => other.clone(),
            }
        }
        (!matches!(self, Self::Any | Self::Unresolved | Self::Never)).then(|| shallow(self))
    }

    /// 外側が Arrow の list / dict / set（`Optional` / `Union` の選択肢を含む）か。CPython のオブジェクトの照合のエラーに書き方を添えるのに使う
    /// （`Interpreter::check_python_value`・open_bugs.md の #21）。
    pub fn arrow_collection_in_python_place(&self) -> bool {
        match self {
            Self::List | Self::ListOf(_) | Self::FixedList | Self::FixedListOf(_) | Self::ListLike | Self::ListLikeOf(_)
            | Self::Dict | Self::DictOf(..) | Self::Set | Self::SetOf(_) => true,
            Self::Union(ts) => ts.iter().any(Self::arrow_collection_in_python_place),
            _ => false,
        }
    }

    /// 型の中に、CPython の list / dict / set（`py_list` など）の要素に**置けない** Arrow のコレクション
    /// （`list` / `dict` / `set` / `fixed_list`）があれば、その型（D-12・2-7）。`py_list[list[int]]` は `py_list[py_list[int]]` と書く。
    /// ⚠ 置けるかは Python のオブジェクトの要素の位置だけで見る（`list[py_list[int]]` の外側は Arrow の list なのでよい）。
    pub fn arrow_collection_in_python(&self) -> Option<InferredType> {
        fn arrow_collection(t: &InferredType) -> Option<InferredType> {
            use InferredType as T;
            match t {
                T::List | T::ListOf(_) | T::FixedList | T::FixedListOf(_) | T::ListLike | T::ListLikeOf(_) | T::Dict
                | T::DictOf(..) | T::Set | T::SetOf(_) => Some(t.clone()),
                T::Tuple(ts) | T::Union(ts) => ts.iter().find_map(arrow_collection),
                _ => None,
            }
        }
        let mut found = None;
        self.for_each_type(&mut |t| {
            if found.is_some() {
                return;
            }
            found = match t {
                Self::PyList(e) | Self::PySet(e) => arrow_collection(e),
                Self::PyDict(k, v) => arrow_collection(k).or_else(|| arrow_collection(v)),
                _ => None,
            };
        });
        found
    }

    /// 型アノテーション文字列を [`InferredType`] に変換する。解析できない場合は `None` を返す。
    pub fn from_ann(ann: &str) -> Option<Self> {
        if let Some(inner) = ann.strip_prefix("Intersection[").and_then(|s| s.strip_suffix(']')) {
            let parts = split_top_level_commas(inner);
            let types: Vec<InferredType> = parts
                .iter()
                .filter_map(|t| InferredType::from_ann(t.trim()))
                .collect();
            return if types.len() >= 2 {
                Some(Self::Intersection(types))
            } else {
                None
            };
        }
        if let Some(inner) = ann.strip_prefix("Result[").and_then(|s| s.strip_suffix(']')) {
            let parts = split_top_level_commas(inner);
            if parts.len() >= 2 {
                if let (Some(ok), Some(err)) = (
                    InferredType::from_ann(parts[0].trim()),
                    InferredType::from_ann(parts[1].trim()),
                ) {
                    return Some(Self::Result(Box::new(ok), Box::new(err)));
                }
            }
            return None;
        }
        if let Some(inner) = ann.strip_prefix("Union[").and_then(|s| s.strip_suffix(']')) {
            let parts = split_top_level_commas(inner);
            let types: Vec<InferredType> = parts
                .iter()
                .filter_map(|t| InferredType::from_ann(t.trim()))
                .collect();
            return if types.len() >= 2 {
                Some(Self::Union(types))
            } else {
                None
            };
        }
        if let Some(inner) = ann
            .strip_prefix("Option[")
            .and_then(|s| s.strip_suffix(']'))
        {
            return InferredType::from_ann(inner.trim()).map(|t| Self::Union(vec![t, Self::None]));
        }
        // ⚠⚠⚠ **以下の容器の「内側が解決できなかったときのフォールバック」を
        //    『到達しない死枝』として消さないこと**（タスク 8.4 の棚卸し結果）。
        //
        //    実測: Arrow のソースからは**どの形でも到達しない**。`parse_type_expr`
        //    （`parser/types.rs`）が先に弾くため:
        //      list[a.b] / set[a.b]        → ParseError: expected `]`, got `.`
        //      dict[str] / list[Result[int]] → ParseError: expected type name, got `]`
        //      Union[int] / Intersection[A]  → ParseError: requires at least 2 type arguments
        //    未知の名前は 8.2 以降 `NamedInstance` になるので、ここへは落ちてこない。
        //
        //    ⚠ **`from_ann` の入力は Arrow のソースだけではない。** `.pyi` スタブ・
        //    `--compile-cs` の `.ars`・py 相互運用の型名変換（`py_type_to_arrow`）は
        //    **パーサを通らない文字列**を渡してくる。スタブによる型検査（タスク 7 の ⑥A）が
        //    入る余地を残すために、この経路は**形を保ったまま残してある**。
        //
        //    ⚠ そのとき「素の容器へ落とす」＝**万能受容体にする**ことの是非は
        //    改めて決めること（8.2 で潰したのと同じ性質の穴になる）。ここを触るなら
        //    実装計画書 §10 の 8.4 と 8.5 を読むこと。
        if let Some(inner) = ann.strip_prefix("list[").and_then(|s| s.strip_suffix(']')) {
            return Some(match InferredType::from_ann(inner.trim()) {
                Some(t) => Self::ListOf(Box::new(t)),
                None => Self::List,
            });
        }
        // `Ptr[T]`（3-3）。要素の C の幅を保つ（`PtrElem` の doc）
        if let Some(inner) = ann.strip_prefix("Ptr[").and_then(|s| s.strip_suffix(']')) {
            return Some(Self::Ptr(Box::new(PtrElem::from_ann(inner.trim()))));
        }
        // `generator[T]`（`IteratorOf` の表示形・フェーズ10 10-7）。`gen` の呼び出しの結果に
        // 要素型が付いたので、それを受ける関数の戻り値・仮引数にも書けるようにした。
        if let Some(inner) = ann.strip_prefix("generator[").and_then(|s| s.strip_suffix(']')) {
            return Some(match InferredType::from_ann(inner.trim()) {
                Some(t) => Self::IteratorOf(Box::new(t)),
                None => Self::NamedInstance("generator".to_string()),
            });
        }
        if let Some(inner) = ann.strip_prefix("fixed_list[").and_then(|s| s.strip_suffix(']')) {
            return Some(match InferredType::from_ann(inner.trim()) {
                Some(t) => Self::FixedListOf(Box::new(t)),
                None => Self::FixedList,
            });
        }
        if let Some(inner) = ann.strip_prefix("list_like[").and_then(|s| s.strip_suffix(']')) {
            return Some(match InferredType::from_ann(inner.trim()) {
                Some(t) => Self::ListLikeOf(Box::new(t)),
                None => Self::ListLike,
            });
        }
        if let Some(inner) = ann.strip_prefix("set[").and_then(|s| s.strip_suffix(']')) {
            return Some(match InferredType::from_ann(inner.trim()) {
                Some(t) => Self::SetOf(Box::new(t)),
                None => Self::Set,
            });
        }
        if let Some(inner) = ann.strip_prefix("frozenset[").and_then(|s| s.strip_suffix(']')) {
            return Some(match InferredType::from_ann(inner.trim()) {
                Some(t) => Self::FrozenSetOf(Box::new(t)),
                None => Self::FrozenSet,
            });
        }
        // 中身が CPython のオブジェクトのコレクション（D-12・2-7）。内側が読めなければ素の `py_list` など（`list[..]` と同じ）。
        if let Some(inner) = ann.strip_prefix("py_list[").and_then(|s| s.strip_suffix(']')) {
            return Some(Self::PyList(Box::new(InferredType::from_ann(inner.trim()).unwrap_or(Self::Unresolved))));
        }
        if let Some(inner) = ann.strip_prefix("py_set[").and_then(|s| s.strip_suffix(']')) {
            return Some(Self::PySet(Box::new(InferredType::from_ann(inner.trim()).unwrap_or(Self::Unresolved))));
        }
        if let Some(inner) = ann.strip_prefix("py_dict[").and_then(|s| s.strip_suffix(']')) {
            let parts = split_top_level_commas(inner);
            if let [k, v] = parts.as_slice() {
                if let (Some(k), Some(v)) = (InferredType::from_ann(k.trim()), InferredType::from_ann(v.trim())) {
                    return Some(Self::PyDict(Box::new(k), Box::new(v)));
                }
            }
            return Some(Self::PyDict(Box::new(Self::Unresolved), Box::new(Self::Unresolved)));
        }
        if let Some(inner) = ann.strip_prefix("dict[").and_then(|s| s.strip_suffix(']')) {
            let parts = split_top_level_commas(inner);
            if parts.len() >= 2 {
                if let (Some(k), Some(v)) = (
                    InferredType::from_ann(parts[0].trim()),
                    InferredType::from_ann(parts[1].trim()),
                ) {
                    return Some(Self::DictOf(Box::new(k), Box::new(v)));
                }
            }
            return Some(Self::Dict);
        }
        if let Some(inner) = ann.strip_prefix("tuple[").and_then(|s| s.strip_suffix(']')) {
            let parts = split_top_level_commas(inner);
            let types: Vec<InferredType> = parts
                .iter()
                .filter_map(|t| InferredType::from_ann(t.trim()))
                .collect();
            return Some(Self::Tuple(types));
        }
        if let Some(inner) = ann.strip_prefix("type[").and_then(|s| s.strip_suffix(']')) {
            let inner = inner.trim();
            let inner_ty = Self::from_ann(inner).or_else(|| {
                if inner
                    .chars()
                    .next()
                    .map(|c| c.is_alphabetic() || c == '_')
                    .unwrap_or(false)
                    && inner.chars().all(|c| c.is_alphanumeric() || c == '_')
                {
                    Some(Self::NamedInstance(inner.to_string()))
                } else {
                    None
                }
            });
            return inner_ty.map(|t| Self::TypeValOf(Box::new(t)));
        }
        if let Some(rest) = ann.strip_prefix("function") {
            return Self::parse_fn_type_ann(rest);
        }
        // C ABI 型（int32 等）は基底型（int/float）の別名として扱う
        let ann = crate::ast::c_abi_base_type(ann).unwrap_or(ann);
        match ann {
            // ⚠⚠ **`uint` は `int` と別の型**（open_bugs.md #1・2026-12-13）。タスク 6.1 では `Int` に寄せていたが、
            //    それでは `id(x).value`（実行時は `Value::UInt`）と `int` の演算が静的に通って実行時に `TypeError` になった。
            //    `int` は `uint` の所へ入り（実行時は `int` の値のまま・相互許容は `primitive_ann_matches`）、`uint` は
            //    `int` の所へ入れる式に `int` へのキャストのフラグが付く（`uint_into_int` / `uint_operand`）。
            //    ⚠ C ABI の `uint8` 〜 `uint64` は上の `c_abi_base_type` で `int` のまま。
            "int" => Some(Self::Int),
            "uint" => Some(Self::UInt),
            "float" => Some(Self::Float),
            "complex" => Some(Self::Complex),
            "str" => Some(Self::Str),
            "bytes" => Some(Self::Bytes),
            "bool" => Some(Self::Bool),
            "None" => Some(Self::None),
            "Undefined" => Some(Self::Undefined),
            // 要素型を書かない `Ptr`（型テストの `x is Ptr` だけ。注釈では素の容器と同じく弾く）
            "Ptr" => Some(Self::Ptr(Box::new(PtrElem::Unknown))),
            // メタプログラミングの型（設計書 §1.2 / §1.5）。
            "Code" => Some(Self::Code),
            "meta_instance" => Some(Self::Meta(MetaKind::Instance)),
            "meta_function" => Some(Self::Meta(MetaKind::Function)),
            "meta_class" => Some(Self::Meta(MetaKind::Class)),
            "meta_member" => Some(Self::Meta(MetaKind::Member)),
            // ⚠⚠⚠ **ここが「素の容器型」を生む唯一の到達可能な地点**（タスク 8.1・案 A）。
            //
            //    ⚠⚠ **純 Arrow コードからは、この結果が注釈として採用されることはない。**
            //    型検査側の注釈入口（`TypeChecker::check_ann_not_bare`）が
            //    `list` / `dict` / `set` / `fixed_list` / `list_like` / `tuple` を
            //    **注釈位置で弾く**ので、`let xs: list = [1]` のような
            //    「要素型を知らない容器」は **Arrow のソースからは作れない**。
            //
            //    ⚠⚠⚠ **それでもこの表を消さないこと。Python 翻訳のために残してある。**
            //    Python の `list` / `dict` / `set` には要素型が無く、翻訳時には
            //    「要素型を知らない容器」を素直に表す型が要る。`from_ann` の入力は
            //    Arrow のソースだけではなく、`.pyi` スタブ・`--compile-cs` の `.ars`・
            //    `py_type_to_arrow` という**パーサを通らない文字列**も来る
            //    （タスク 8.4 の棚卸し ② と同じ経路）。
            //    ⇒ **生成経路は純 Arrow の経路から隔離してある。** Python 翻訳機能を
            //      実装するとき、その経路からここへ繋ぐこと。
            //
            //    ⚠ 型テスト位置（`x is list` / `x mustbe list` / `case list:`）は
            //    **注釈ではない**ので従来どおり通る。そこでの素の容器名は
            //    「list かどうか」を問う正しい用法
            //    （`examples/typing/runtime_type_predicates.ar`）。
            "list" => Some(Self::List),
            "fixed_list" => Some(Self::FixedList),
            "list_like" => Some(Self::ListLike),
            "dict" => Some(Self::Dict),
            "set" => Some(Self::Set),
            "frozenset" => Some(Self::FrozenSet),
            // 型引数を書かない `py_list` など（型テストの `x is py_list` だけ・D-12）
            "py_list" => Some(Self::PyList(Box::new(Self::Unresolved))),
            "py_set" => Some(Self::PySet(Box::new(Self::Unresolved))),
            "py_dict" => Some(Self::PyDict(Box::new(Self::Unresolved), Box::new(Self::Unresolved))),
            // ⚠⚠ **`tuple` は静的側の表に無かった**（タスク 8.3）。`from_ann` が `None` を
            //    返すため注釈が `Unresolved`（＝万能受容体）に化け、
            //      let t: tuple = 1          # 通っていた
            //      let b: tuple = [1, 2]     # list でも通っていた
            //    のように**注釈が完全に無視**されていた（実測）。
            //    ⚠ 8.2 で未知の小文字名を `NamedInstance` 扱いにした結果、この行が無いと
            //      `tuple` が `NamedInstance("tuple")` に化けて**正しい tuple まで弾く**。
            //      ⇒ 8.2 と 8.3 は**同時でなければならない**。
            "tuple" => Some(Self::TupleAny),
            "type" => Some(Self::TypeVal),
            // ⚠⚠ **実行時の型名なのに静的側の表に無かった**（フェーズ 8 で実測）。
            //    `fn counter_from(let n: int) -> generator:` のように**例題が実際に
            //    注釈として使っている**（9 箇所）のに `from_ann` が `None` を返し、
            //    注釈が `Unresolved`（＝万能受容体）に化けていた。
            //    ⚠ `InferredType` に専用の変種は作らず、実行時の型名
            //      （`runtime_type_name` の `Value::Generator(_) => "generator"`）に合わせて
            //      クラス名として扱う。メンバー情報を持たないので存在検査は素通しになる
            //      （タスク 7.5 の `member_set_is_closed`）。
            "generator" => Some(Self::NamedInstance("generator".to_string())),
            "Self" => Some(Self::SelfType),
            "Any" => Some(Self::Any),
            // `object`（すべての値の基底・タスク 6-10）は静的には `Any` と同じ: 何でも受け、使う前に型を確かめる
            // （CPython の型検査でも `object` の値には `object` のメソッドしか呼べない）。実行時の検査は
            // `primitive_ann_matches` の `"object"`（全部の値で真）。
            "object" => Some(Self::Any),
            // Unknown identifier that looks like a class name → treat as instance type.
            // This allows `a: Vec2D` parameters to have method calls type-checked correctly.
            //
            // ⚠⚠ **大文字だけでなく小文字始まりの名前もここで受ける**（タスク 8.2）。
            //    以前は小文字の未知名だけが `None`（→ 呼び出し側で `Unresolved` ＝
            //    **万能受容体**）に落ちており、それが
            //      `list[foo]` / `set[foo]` / `dict[str, foo]` / `tuple[int, foo]` /
            //      `Union[int, foo]` / `Intersection[A, foo]`
            //    の **8 箇所すべてで「要素型を黙って捨てる」原因**だった
            //    （`list[foo]` が素の `list` になり、以降の要素検査が全部消える）。
            //    大文字と同じくクラス名扱いにすれば、存在しない型は
            //    **整合性検査が正直な診断で弾く**（`declared 'list[foo]' but … 'list[int]'`）。
            //    ⇒ 脱落地点を 8 か所塗るのではなく、**非対称そのものを消す**。
            // ⚠⚠ **`.` で区切った名前もクラス名**（フェーズ10 10-8）。モジュールの型は `tags.Tag` の名前で
            //    扱う（メインや別のモジュールの同名クラスと混ざらないように）。以前は `np.ndarray` のような
            //    名前を `None`（→ `Unresolved`）にしていた。各部分は英数と `_` だけ。
            other if other.split('.').all(|seg| {
                seg.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && seg.chars().all(|c| c.is_alphanumeric() || c == '_')
            }) =>
                Some(Self::NamedInstance(other.to_string())),
            // **型引数つきの名前**（`Box[int]` / `Pair[int,str]` / `str[int]`）。
            //
            // ⚠ 組み込みの括弧つき型（`list[...]`・`dict[...]` 等）は上で個別に処理済みなので、
            //   ここへ来るのは「利用者が名前に `[...]` を付けたもの」だけ。
            //
            // ⚠⚠ **テンプレートかどうかはここで判定しない**（9.7 の退行修正・2026-09-20）。
            //    `parse_type_expr` が `known_templates` で絞っていた頃はここへ来るのが
            //    テンプレートだけだったが、**パーサには判定材料が無い**（import 先の
            //    テンプレートを知らない）ので絞り込みをやめた。
            //    ⇒ `str[int]` のような「型引数を取らない型に付いた `[...]`」も
            //      `GenericInstance` として**素直に作り**、レジストリを持つ型検査側
            //      （`check_ann_takes_no_type_args`）が弾く。
            //
            // ⚠ 大文字制限も外した（タスク 8.2 で素の識別子を対称にしたのと同じ理由）。
            //   `str[int]` を `None` に倒すと `Unresolved`（万能受容体）になり、
            //   **誤った注釈が黙って通る**（9.7 が塞ごうとした穴そのもの）。
            other if other.ends_with(']') => {
                let open = other.find('[')?;
                let name = &other[..open];
                // ⚠ モジュールのテンプレート（`tags.Box[int]`・フェーズ10 10-8）も読む。各部分は英数と `_`。
                if name.is_empty()
                    || !name.split('.').all(|seg| {
                        seg.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                            && seg.chars().all(|c| c.is_alphanumeric() || c == '_')
                    })
                {
                    return None;
                }
                let inner = &other[open + 1..other.len() - 1];
                let mut args = Vec::new();
                for part in split_top_level_commas(inner) {
                    // ⚠ 引数が 1 つでも解釈できなければ**型全体を未解決にする**。
                    //   一部だけ解決した型を作ると、置換で嘘の対応付けが生まれる。
                    args.push(Self::from_ann(part.trim())?);
                }
                if args.is_empty() {
                    return None;
                }
                Some(Self::GenericInstance { name: name.to_string(), args })
            }
            _ => None,
        }
    }

    /// `function[...]->R` または `function{...}->R` 形式の関数型アノテーションを解析する。
    fn parse_fn_type_ann(rest: &str) -> Option<Self> {
        let (params, after_params) = if rest.starts_with('[') {
            let close = Self::find_closing_bracket(rest, '[', ']')?;
            let inner = &rest[1..close];
            let after = &rest[close + 1..];
            let params = if inner.trim().is_empty() {
                vec![]
            } else {
                let parts = split_top_level_commas_fn(inner);
                let mut out = Vec::new();
                for (i, part) in parts.iter().enumerate() {
                    let p = part.trim();
                    let (mutable, type_str) = if let Some(t) = p.strip_prefix("mut ") {
                        (true, t.trim())
                    } else if let Some(t) = p.strip_prefix("let ") {
                        (false, t.trim())
                    } else {
                        (false, p)
                    };
                    let (name, ty_s) = if let Some(colon) = type_str.find(':') {
                        (
                            type_str[..colon].trim().to_string(),
                            type_str[colon + 1..].trim(),
                        )
                    } else {
                        (format!("param{}", i + 1), type_str)
                    };
                    let ty = Self::from_ann(ty_s).unwrap_or(Self::Any);
                    // 型注釈にデフォルト値は書けないので常に `has_default: false`。
                    out.push(FnTypeParam { name, mutable, ty, has_default: false });
                }
                out
            };
            (Some(params), after)
        } else if rest.starts_with('{') {
            let close = Self::find_closing_bracket(rest, '{', '}')?;
            let inner = &rest[1..close];
            let after = &rest[close + 1..];
            let params = if inner.trim().is_empty() {
                vec![]
            } else {
                let parts = split_top_level_commas_fn(inner);
                let mut out = Vec::new();
                for part in parts.iter() {
                    let p = part.trim();
                    let (mutable, rest_p) = if let Some(t) = p.strip_prefix("mut ") {
                        (true, t.trim())
                    } else if let Some(t) = p.strip_prefix("let ") {
                        (false, t.trim())
                    } else {
                        (false, p)
                    };
                    let colon = rest_p.find(':')?;
                    let name = rest_p[..colon].trim().to_string();
                    let ty_s = rest_p[colon + 1..].trim();
                    let ty = Self::from_ann(ty_s).unwrap_or(Self::Any);
                    // 型注釈にデフォルト値は書けないので常に `has_default: false`。
                    out.push(FnTypeParam { name, mutable, ty, has_default: false });
                }
                out
            };
            (Some(params), after)
        } else {
            (None, rest)
        };

        let return_type = if let Some(ret_s) = after_params.strip_prefix("->") {
            Self::from_ann(ret_s.trim()).unwrap_or(Self::Any)
        } else {
            Self::Any
        };

        Some(Self::Function {
            params,
            return_type: Box::new(return_type),
            mutates_immutable: None,
        })
    }

    /// 対応する閉じブラケットの位置を返す。見つからない場合は `None` を返す。
    fn find_closing_bracket(s: &str, open: char, close: char) -> Option<usize> {
        let mut depth = 0usize;
        for (i, c) in s.char_indices() {
            if c == open {
                depth += 1;
            } else if c == close {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
        }
        None
    }
}

impl std::fmt::Display for InferredType {
    /// [`InferredType`] を人間可読な型アノテーション文字列に変換して表示する。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Int => write!(f, "int"),
            Self::UInt => write!(f, "uint"),
            Self::Float => write!(f, "float"),
            Self::Complex => write!(f, "complex"),
            Self::Str => write!(f, "str"),
            Self::Bytes => write!(f, "bytes"),
            Self::Bool => write!(f, "bool"),
            Self::None => write!(f, "None"),
            Self::Undefined => write!(f, "Undefined"),
            Self::Code => write!(f, "Code"),
            Self::Meta(k) => write!(f, "{k}"),
            Self::List => write!(f, "list"),
            Self::ListOf(t) => write!(f, "list[{t}]"),
            // ⚠ 注釈として書ける形が無いので、実行時の型名（`generator`）に要素型を
            //   添えた表示にする。エラーメッセージで「何が出るのか」が判るように。
            Self::IteratorOf(t) => write!(f, "generator[{t}]"),
            // ⚠ 注釈として**読み直せる形**で出すこと（`Box[int]`）。エラーメッセージが
            //   そのまま直し方の提示になる。
            Self::GenericInstance { name, args } => write!(
                f,
                "{name}[{}]",
                args.iter().map(|a| a.to_string()).collect::<Vec<_>>().join(", ")
            ),
            Self::FixedList => write!(f, "fixed_list"),
            Self::FixedListOf(t) => write!(f, "fixed_list[{t}]"),
            Self::ListLike => write!(f, "list_like"),
            Self::ListLikeOf(t) => write!(f, "list_like[{t}]"),
            Self::Ptr(e) if **e == PtrElem::Unknown => write!(f, "Ptr"),
            Self::Ptr(e) => write!(f, "Ptr[{e}]"),
            Self::Dict => write!(f, "dict"),
            Self::DictOf(k, v) => write!(f, "dict[{k},{v}]"),
            Self::Set => write!(f, "set"),
            Self::SetOf(t) => write!(f, "set[{t}]"),
            Self::FrozenSet => write!(f, "frozenset"),
            Self::FrozenSetOf(t) => write!(f, "frozenset[{t}]"),
            Self::PyList(t) if **t == Self::Unresolved => write!(f, "py_list"),
            Self::PyList(t) => write!(f, "py_list[{t}]"),
            Self::PySet(t) if **t == Self::Unresolved => write!(f, "py_set"),
            Self::PySet(t) => write!(f, "py_set[{t}]"),
            Self::PyDict(k, _) if **k == Self::Unresolved => write!(f, "py_dict"),
            Self::PyDict(k, v) => write!(f, "py_dict[{k}, {v}]"),
            Self::TypeVal => write!(f, "type"),
            Self::TypeValOf(inner) => write!(f, "type[{inner}]"),
            Self::SelfType => write!(f, "Self"),
            Self::NamedInstance(name) => write!(f, "{name}"),
            Self::Protocol(name, args) if args.is_empty() => write!(f, "protocol {name}"),
            Self::Protocol(name, args) => {
                let parts: Vec<String> = args.iter().map(|t| t.to_string()).collect();
                write!(f, "protocol {name}[{}]", parts.join(", "))
            }
            Self::Any => write!(f, "Any"),
            Self::Union(types) => {
                if types.len() == 2 && types[1] == Self::None {
                    write!(f, "Option[{}]", types[0])
                } else {
                    let parts: Vec<String> = types.iter().map(|t| t.to_string()).collect();
                    write!(f, "Union[{}]", parts.join(", "))
                }
            }
            Self::Result(ok, err) => write!(f, "Result[{ok}, {err}]"),
            Self::Intersection(types) => {
                let parts: Vec<String> = types.iter().map(|t| t.to_string()).collect();
                write!(f, "Intersection[{}]", parts.join(", "))
            }
            Self::Tuple(types) => {
                let parts: Vec<String> = types.iter().map(|t| t.to_string()).collect();
                write!(f, "tuple[{}]", parts.join(", "))
            }
            Self::TupleAny => write!(f, "tuple"),
            Self::Namespace(members, _, _) => write!(f, "<module({} members)>", members.len()),
            Self::PyNamespace(members) => write!(f, "<py-module({} members)>", members.len()),
            Self::Unresolved => write!(f, "unknown"),
            // ⚠ 利用者が書ける綴りではない（推論の内部表現）。表示は空コレクション由来だと
            //    判るものにする。
            Self::Never => write!(f, "never"),
            Self::Function {
                params,
                return_type,
                ..
            } => {
                match params {
                    None => write!(f, "function")?,
                    Some(ps) => {
                        let parts: Vec<String> = ps
                            .iter()
                            .map(|p| {
                                let prefix = if p.mutable { "mut" } else { "let" };
                                format!("{prefix} {}:{}", p.name, p.ty)
                            })
                            .collect();
                        write!(f, "function{{{}}}", parts.join(","))?;
                    }
                }
                if **return_type != Self::Any {
                    write!(f, "->{return_type}")?;
                }
                Ok(())
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Protocol info
// ---------------------------------------------------------------------------

/// プロトコルのフィールド情報。
#[derive(Debug, Clone)]
pub(crate) struct ProtocolField {
    pub(crate) name: String,
    pub(crate) kind: crate::ast::FieldKind,
    pub(crate) ty: InferredType,
}

/// プロトコルのメソッド情報（シグネチャのみ）。
#[derive(Debug, Clone)]
pub(crate) struct ProtocolMethod {
    pub(crate) name: String,
    /// (param_name, is_mutable, type) ─ self を含まない
    pub(crate) params: Vec<(String, bool, InferredType)>,
    pub(crate) return_type: InferredType,
}

/// プロトコル定義の情報。型検査器が適合チェックに使用する。
#[derive(Debug, Clone)]
pub(crate) struct ProtocolInfo {
    pub(crate) fields: Vec<ProtocolField>,
    pub(crate) methods: Vec<ProtocolMethod>,
}

// ---------------------------------------------------------------------------
// Function signature
// ---------------------------------------------------------------------------

/// 関数シグネチャ情報。パラメータ名・型アノテーション・必須引数数・戻り値型を保持する。
#[derive(Clone, Debug)]
pub(crate) struct FnSig {
    pub(crate) params: Vec<(String, Option<InferredType>)>,
    /// 各パラメータが `mut` か（`params` と同じ順序・同じ長さ）。
    ///
    /// ⚠ 関数の `let` / `mut` は「**関数内で書き換えるか**」の宣言であって、
    /// 変数束縛の規則とは別。`mut` パラメータに `let` 変数を渡すのは
    /// **静的エラー**でなければならない（bug_fix.md B11）。
    pub(crate) param_mutable: Vec<bool>,
    pub(crate) required_count: usize,
    pub(crate) return_type: Option<InferredType>,
    /// 可変長パラメータの要素型。`None` は可変長パラメータなし。
    pub(crate) variadic_type: Option<InferredType>,
    /// 可変長の値を `... = a, b` でしか受けないか（Arrow のソースの関数・メソッド）。`false` は余分な位置引数も可変長に入る
    /// （外部言語のスタブの `*args` / `params` / 残余引数・組み込み）。⚠ Arrow の関数へ余分な位置引数を渡すと実行時の
    /// `TypeError` なので、静的な `CallArgCountMismatch` にする（open_bugs.md の #36）
    pub(crate) variadic_keyword_only: bool,
    /// 各パラメータの既定値が数・真偽値の文字どおりの値ならその値（`params` と同じ順序。空なら分からない）。呼び出しで省いた既定値を
    /// 呼ぶ側に焼き入れる（`AstAnnotations::baked_defaults`・call_speed_plan.md 5-1）。
    pub(crate) literal_defaults: Vec<Option<crate::ast::ConstLit>>,
}

impl FnSig {
    /// 宣言した仮引数より多い位置引数を受けるか（外部言語・組み込みの可変長）。
    pub(crate) fn accepts_extra_positional(&self) -> bool {
        self.variadic_type.is_some() && !self.variadic_keyword_only
    }

    /// 可変長を `... = a, b` でしか受けないか（Arrow の関数の可変長・個数のエラーの文面で書き方を案内する）。
    pub(crate) fn keyword_variadic(&self) -> bool {
        self.variadic_type.is_some() && self.variadic_keyword_only
    }
}

// ---------------------------------------------------------------------------
// Variable info (scope entry)
// ---------------------------------------------------------------------------

/// スコープ内の変数情報。推論済み型と可変性フラグを保持する。
#[derive(Clone)]
pub(crate) struct VarInfo {
    pub(crate) ty: InferredType,
    /// 付け替えられるか（`x = ..`）。
    pub(crate) mutable: bool,
    /// **中身を書き換えられるか**（`x[0] = ..` / `x.f = ..` / `x.append(..)`）。ふつうは `mutable` と同じ。
    /// 違うのは `from m import X` で取り込んだ名前だけ（付け替えはできないが、中身は元の宣言の属性に従う・
    /// [`VarAttr::Imported`]）。
    pub(crate) contents_mutable: bool,
    /// この変数を束縛した記録（`TypeChecker::bindings` の添字・エディタだけ・name_scope_plan.md の 2-2）。
    /// 識別子を使っている位置からその宣言を引くのに使う（`NameUse`）。記録しない束縛（引数・関数の名前など）は `None`。
    pub(crate) binding: Option<usize>,
    /// モジュールの最上位の `const` の数・真偽値（speed_plan.md 2-14）。読みの AST ノードへ写す（`ast::ConstCell`）。
    pub(crate) konst: Option<crate::ast::ConstLit>,
    /// `if r.is_OK():` / `if r.is_ERR():` で `Result` の中の値の型に絞り込んだ変数（`true` は `Ok` の中）。読みの AST ノードへ
    /// コピー（`ast::ConstCell::set_result_inner`）、実行時はその読みで中の値を取り出す（open_bugs.md #31）。
    pub(crate) result_inner: Option<bool>,
    /// 型ガードで絞り込んだ変数の、絞り込む前の型（`declare_narrowed`・open_bugs.md #33）。代入はこの型で照らし、照らした値の型が
    /// 絞り込んだ型と違えば絞り込みを外す（`CheckState::widen_narrowed`）。絞り込んでいない変数は `None`。
    pub(crate) narrowed_from: Option<InferredType>,
}

#[cfg(test)]
mod builtin_type_names_tests;
