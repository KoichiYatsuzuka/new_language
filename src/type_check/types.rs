use std::collections::HashMap;

mod annotation;
pub(crate) use annotation::split_top_level_commas;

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

// ルートの bin は使わない（[`BuiltinTypeName`] と同じ）
#[allow(dead_code)]
const fn builtin_type(name: &'static str, form: &'static str, arity: usize, doc: &'static str) -> BuiltinTypeName {
    BuiltinTypeName { name, form, arity, doc }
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
    builtin_type("int", "int", 0, "整数（i64）"),
    builtin_type("uint", "uint", 0, "符号なし整数（int の所へは int にして入る）"),
    builtin_type("float", "float", 0, "浮動小数点数（f64）"),
    builtin_type("complex", "complex", 0, "複素数"),
    builtin_type("str", "str", 0, "文字列"),
    builtin_type("bytes", "bytes", 0, "バイト列"),
    builtin_type("bool", "bool", 0, "真偽値"),
    builtin_type("None", "None", 0, "値が無いこと"),
    builtin_type("Undefined", "Undefined", 0, "未定義の値"),
    builtin_type("Any", "Any", 0, "任意の型（使う前に型を確かめる）"),
    builtin_type("object", "object", 0, "すべての値の基底（静的には Any と同じ）"),
    builtin_type("Self", "Self", 0, "このクラス自身の型"),
    builtin_type("list", "list[T]", 1, "リスト"),
    builtin_type("dict", "dict[K, V]", 2, "辞書"),
    builtin_type("set", "set[T]", 1, "集合"),
    builtin_type("frozenset", "frozenset[T]", 1, "変更できない集合"),
    builtin_type("tuple", "tuple[T, ...]", 1, "タプル"),
    builtin_type("fixed_list", "fixed_list[T]", 1, "長さを変えないリスト"),
    builtin_type("list_like", "list_like[T]", 1, "list / fixed_list のどちらも受ける"),
    builtin_type("py_list", "py_list[T]", 1, "CPython の list（`=>` で変換）"),
    builtin_type("py_dict", "py_dict[K, V]", 2, "CPython の dict（`=>` で変換）"),
    builtin_type("py_set", "py_set[T]", 1, "CPython の set（`=>` で変換）"),
    builtin_type("Option", "Option[T]", 1, "T か None"),
    builtin_type("Result", "Result[T, E]", 2, "成功の値かエラー"),
    builtin_type("Union", "Union[A, B, ...]", 2, "いずれかの型"),
    builtin_type("Intersection", "Intersection[A, B, ...]", 2, "すべての型を満たす"),
    builtin_type("type", "type[T]", 1, "型そのもの"),
    builtin_type("generator", "generator[T]", 1, "gen 関数が返すジェネレータ"),
    builtin_type("function", "function[params] -> R", 0, "関数"),
    builtin_type("Ptr", "Ptr[T]", 1, "C のポインタ"),
    builtin_type("Code", "Code", 0, "コード片（メタプログラミング）"),
    builtin_type("meta_instance", "meta_instance", 0, "インスタンスのメタ情報"),
    builtin_type("meta_function", "meta_function", 0, "関数のメタ情報"),
    builtin_type("meta_class", "meta_class", 0, "クラスのメタ情報"),
    builtin_type("meta_member", "meta_member", 0, "メンバのメタ情報"),
    builtin_type("meta_param", "meta_param", 0, "仮引数の情報（`.params` の要素）"),
    builtin_type("meta_condition", "meta_condition", 0, "条件の情報（`.conditions` の要素）"),
    builtin_type("meta_template_param", "meta_template_param", 0, "型パラメータの情報（`.template_params` の要素）"),
    builtin_type("meta_location", "meta_location", 0, "宣言の位置（`.declared_at`）"),
];

// ---------------------------------------------------------------------------
// Inferred type
// ---------------------------------------------------------------------------

/// 関数型アノテーションの 1 パラメータ。
///
/// - `name`        : パラメータ名（位置引数の場合は `"param1"` などの自動生成名になる場合もある）
/// - `mutable`     : `mut` 修飾子の有無。`true` なら可変引数として扱う
/// - `ty`          : パラメータの推論済み型
/// - `has_default` : デフォルト値を持つか（＝呼び出しで省略可能か）
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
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
/// 種別ごとの射影の一覧は [`super::meta_members::META_MEMBERS`]。
///
/// ⚠ 種別を足すときは [`MetaKind::ALL`] にも足す（名前から引くのも補完もこれを読む）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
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
    /// `meta_new_type` — `new_type` のメタ情報。
    NewType,
    // ── `reflect(..)` では作れず、射影の値としてだけ現れるもの（metafn_env_plan.md 2-1）。補助の関数の仮引数に型を書けるように名前を持つ ──
    /// `meta_param` — 仮引数 1 つ（`.params` の要素）。
    Param,
    /// `meta_condition` — 呼ぶ側が示す条件 1 つ（`.conditions` の要素）。
    Condition,
    /// `meta_template_param` — テンプレートの型パラメータ 1 つ（`.template_params` の要素）。
    TemplateParam,
    /// `meta_value_param` — 値テンプレートの仮引数 1 つ（`.value_params` の要素）。
    ValueParam,
    /// `meta_location` — 宣言の位置（`.declared_at`）。
    Location,
}

impl MetaKind {
    /// 全部の種別。
    pub const ALL: &'static [MetaKind] = &[
        Self::Instance, Self::Function, Self::Class, Self::Member, Self::NewType, Self::Param, Self::Condition, Self::TemplateParam, Self::ValueParam,
        Self::Location,
    ];

    /// 種別の名前（型注釈に書く名前・実行時の型の名前・`.kind` の値）。
    pub fn name(self) -> &'static str {
        match self {
            Self::Instance => "meta_instance",
            Self::Function => "meta_function",
            Self::Class => "meta_class",
            Self::Member => "meta_member",
            Self::NewType => "meta_new_type",
            Self::Param => "meta_param",
            Self::Condition => "meta_condition",
            Self::TemplateParam => "meta_template_param",
            Self::ValueParam => "meta_value_param",
            Self::Location => "meta_location",
        }
    }

    /// 名前から引く。
    pub fn from_name(name: &str) -> Option<MetaKind> {
        Self::ALL.iter().copied().find(|k| k.name() == name)
    }
}

impl std::fmt::Display for MetaKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// **メンバーが確定している** Arrow のモジュール（[`InferredType::Namespace`] の 2 つ目）。
///
/// ⚠ メンバーは、モジュールの最上位で束縛される名前すべて（宣言・import の束縛＝再エクスポート）と、
///   プログラムのどこかで import されるサブモジュール（`TypeChecker::module_children`）。
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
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
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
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
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModuleVars {
    /// モジュールの名前（`a.b`・エラーの表示用）。
    pub name: String,
    /// 名前 → 属性。
    #[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))]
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

/// [`PtrElem`] の読み書きの形（`crate::program_image`）。[`PtrElem::Num`] の名前は決まった一覧の文字列を指すので、読むときに引き直す。
#[cfg(feature = "native")]
#[derive(serde::Serialize, serde::Deserialize)]
enum PtrElemImage {
    Unknown,
    Void,
    Num(String),
    Type(InferredType),
}

// ⚠ derive しないのは、`&'static str` を持つ型の `Deserialize` が `'static` のデータにしか付かないため
#[cfg(feature = "native")]
impl serde::Serialize for PtrElem {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        let image = match self {
            Self::Unknown => PtrElemImage::Unknown,
            Self::Void => PtrElemImage::Void,
            Self::Num(n) => PtrElemImage::Num(n.to_string()),
            Self::Type(t) => PtrElemImage::Type(t.clone()),
        };
        image.serialize(s)
    }
}

#[cfg(feature = "native")]
impl<'de> serde::Deserialize<'de> for PtrElem {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        Ok(match PtrElemImage::deserialize(d)? {
            PtrElemImage::Unknown => Self::Unknown,
            PtrElemImage::Void => Self::Void,
            PtrElemImage::Num(n) => Self::from_ann(&n),
            PtrElemImage::Type(t) => Self::Type(t),
        })
    }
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
#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]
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
    /// メタ情報型（`reflect(..)` が返す。設計書 §1.5 / タスク 1-5）。
    ///
    /// ⚠ どの種別が返るかは**対象によって変わる**。対象の解決は展開器の仕事なので、
    /// `reflect(x)` の推論は今はまだ [`InferredType::Unresolved`]（4-1 で射影ごと入れる）。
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
    Namespace(#[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))] HashMap<String, InferredType>, Option<Box<ClosedModule>>, Box<ModuleVars>),
    /// Python モジュール (`import[py]`・CPython で実行する) を表す名前空間型。
    /// `Namespace` と異なり、未知のメンバーアクセスは `Unresolved` ではなく `Any` を返す。
    /// ⚠ 以前は 2 つ目に「CPython で実行するか」を持っていた（変換して Arrow が実行するモジュールと分けるため・3-3 で外した）。
    PyNamespace(#[cfg_attr(feature = "native", serde(with = "crate::image_codec::sorted"))] HashMap<String, InferredType>),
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
    /// 型と、その中に現れる名前つきの型の名前を、すべて `f` で書き換える。
    ///
    /// ⚠ `_ => {}` は [`Self::for_each_type`] と同じ（子を持つ変種を足したら、両方に足すこと）。
    pub(super) fn for_each_name_mut(&mut self, f: &mut dyn FnMut(&mut String)) {
        match self {
            Self::NamedInstance(name) => f(name),
            Self::GenericInstance { name, args } | Self::Protocol(name, args) => {
                f(name);
                args.iter_mut().for_each(|t| t.for_each_name_mut(f));
            }
            Self::ListOf(t)
            | Self::FixedListOf(t)
            | Self::ListLikeOf(t)
            | Self::SetOf(t)
            | Self::FrozenSetOf(t)
            | Self::IteratorOf(t)
            | Self::PyList(t)
            | Self::PySet(t)
            | Self::TypeValOf(t) => t.for_each_name_mut(f),
            Self::PyDict(k, v) | Self::DictOf(k, v) | Self::Result(k, v) => {
                k.for_each_name_mut(f);
                v.for_each_name_mut(f);
            }
            Self::Ptr(e) => {
                if let PtrElem::Type(t) = &mut **e {
                    t.for_each_name_mut(f);
                }
            }
            Self::Union(ts) | Self::Intersection(ts) | Self::Tuple(ts) => ts.iter_mut().for_each(|t| t.for_each_name_mut(f)),
            Self::Function { params, return_type, .. } => {
                params.iter_mut().flatten().for_each(|p| p.ty.for_each_name_mut(f));
                return_type.for_each_name_mut(f);
            }
            _ => {}
        }
    }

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

    /// `Ptr[T]` の要素のうち、C の幅つきの数値でも `void` でもないもの（`Ptr[Db]` / `Ptr[int]` / `Ptr[list[int]]` …）を訪ねる（3-3）。
    /// ⚠ Arrow の `int` は C の幅を持たないので、指す先を読めない。`int32` / `int64` などと書く。
    pub(super) fn collect_ptr_elems(&self, f: &mut dyn FnMut(&InferredType)) {
        self.for_each_type(&mut |t| {
            if let Self::Ptr(e) = t {
                if let PtrElem::Type(inner) = &**e {
                    f(inner);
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

    /// 型アノテーション文字列を [`InferredType`] に変換する（[`annotation`]）。解析できない場合は `None` を返す。
    pub fn from_ann(ann: &str) -> Option<Self> {
        annotation::parse(ann)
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
    /// `mut self` で宣言しているか。
    pub(crate) mut_receiver: bool,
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
    /// `params` に `self` を含まない protocol の要求が `mut self` か（[`Self::takes_mut_self`] で読む）。ほかのシグネチャは偽。
    pub(crate) mut_receiver: bool,
    /// デコレータ付きの定義か。実行時の値はデコレータが返した関数で、仮引数の名前・既定値・`let` / `mut` がこのシグネチャと違いうるので、
    /// 呼ぶ側に焼き入れない（`bake_literal_defaults` など）。
    pub(crate) decorated: bool,
}

impl FnSig {
    /// レシーバを書き換える（`mut self` の）メソッドか。
    pub(crate) fn takes_mut_self(&self) -> bool {
        self.mut_receiver || (self.params.first().is_some_and(|(n, _)| n == "self") && self.param_mutable.first() == Some(&true))
    }

    /// 型の中の名前（型変数・`Self`）を表 `map` で置き換えたシグネチャ。
    pub(crate) fn subst(&self, map: &HashMap<String, InferredType>) -> FnSig {
        let sub = |t: &InferredType| crate::type_check::type_subst::subst_type_params(t, map);
        FnSig {
            params: self.params.iter().map(|(n, t)| (n.clone(), t.as_ref().map(sub))).collect(),
            return_type: self.return_type.as_ref().map(sub),
            variadic_type: self.variadic_type.as_ref().map(sub),
            ..self.clone()
        }
    }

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
    /// 型は `ty` だが、値は `ty` から作った利用者の `new_type` かもしれない変数か（open_bugs.md の #91）。型の分からない値を `x is T` で
    /// 絞り込んだ変数・それを注釈なしで受けた変数・`except T as e` の `e`。`T` を期待する所へ入れるときに値の部分にする
    /// （`TypeChecker::note_maybe_base`）。`T` が組み込みの型なら、読むたびに値の部分にする（`TypeChecker::infer_ident`）。
    pub(crate) may_be_new_type: bool,
    /// 写さずに受けた値（イテレータ・関数の値・`mut` のイテレータを回すループの変数の要素）を作った式。その値を通した書き込みが `let` の値に
    /// 届くかを、式の側で確かめる（`temp_writes.rs`・open_bugs.md の #182）。代入のたびに足す。
    pub(crate) origins: Vec<std::rc::Rc<super::temp_writes::Origin>>,
}

#[cfg(test)]
mod builtin_type_names_tests;
