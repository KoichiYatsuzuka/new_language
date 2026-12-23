// vm/type_tag.rs — 型注釈と宣言の種別。VM の命令が持つほか、値の束縛と検査（`interpreter/`）が使うので、VM の無いビルド
// （full_compile_plan.md 6-3）にも入る。

/// 実行時型検査の高速判定用の種別（#43）。**アノテーション文字列から**コンパイル時に決める。
///
/// ⚠ 型推論の結果を使ってはいけない（注釈は最適化ヒントであって意味論の根拠ではない・#15e）。
/// ここが見ているのは「ソースに書かれた型注釈そのもの」なので、判定内容は
/// `value_matches_type_ann` と同一で、**文字列比較を列挙比較に置き換えているだけ**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeTag {
    /// `Any` — 常に真。⚠ この場合コンパイラは **op 自体を出さない**。
    Any,
    Int,
    UInt,
    Float,
    Str,
    Bool,
    /// 上記以外（`list[T]`・クラス名・`Union[...]` 等）。一般判定へ落とす。
    Other,
}

impl TypeTag {
    /// 型注釈の文字列から種別を決める（#43）。⚠ C ABI 別名（`int32` 等）は
    /// `value_matches_type_ann` と**同じ前処理**で基底型へ寄せる。
    pub fn of(ann: &str) -> TypeTag {
        let ann = crate::ast::c_abi_base_type(ann).unwrap_or(ann);
        match ann {
            "Any" => TypeTag::Any,
            "int" => TypeTag::Int,
            "uint" => TypeTag::UInt,
            "float" => TypeTag::Float,
            "str" => TypeTag::Str,
            "bool" => TypeTag::Bool,
            _ => TypeTag::Other,
        }
    }

    /// 値がこの種別に合うか（`Other` は呼び出し側が一般判定へ落とす）。
    ///
    /// ⚠⚠ **`primitive_ann_matches` と同じ答えを返さなければならない**（タスク 6.1）。
    /// こちらは VM のホットパスなので表を引かず `match` で直書きしてあるが、
    /// **規則が 2 つあるという意味ではない**。ずれていないことは
    /// `tag_agrees_with_runtime_table` が全組み合わせで検証する。
    ///
    /// ⚠ `Int` / `UInt` は**整数族として相互に許容する**。`Value::UInt` が生まれるのは
    /// ハンドル値と `uint()` 変換だけで、`let x: uint = 5` も `f(v: uint)` も
    /// `Value::Int` を束縛するため（A-3 が `store_field` で先に踏んだ規則）。
    #[inline(always)]
    pub fn matches(self, v: &crate::interpreter::Value) -> bool {
        use crate::interpreter::Value;
        match self {
            TypeTag::Any => true,
            TypeTag::Int | TypeTag::UInt => matches!(v, Value::Int(_) | Value::UInt(_)),
            TypeTag::Float => matches!(v, Value::Float(_)),
            TypeTag::Str => matches!(v, Value::Str(_)),
            TypeTag::Bool => matches!(v, Value::Bool(_)),
            TypeTag::Other => false,
        }
    }
}

/// 最上位宣言の種類（#10-c・`Op::DeclareGlobal` のオペランド）。
///
/// ツリーウォーク側の対応:
/// - `Const`            … `exec` の `Stmt::Const` アーム（コピーもフリーズもしない）
/// - `Mut`              … `exec` の `Stmt::Mut` アーム（**常に** `deep_copy_value`）
/// - `LetPlain`         … `exec_let` の「不変ソース／リテラル」分岐（そのまま束縛）
/// - `LetFreezeInstance`… `exec_let` の「非識別子式」分岐（常に copy+freeze・L2。名前は歴史的）
///
/// - `LetFromIdent`     … `exec_let` の「識別子ソース」分岐（#27-c）
///
/// ⚠ `LetFromIdent` だけ**コンパイル時に結論を出さない**。`exec_let` はソース変数の
/// 可変性を実行時の `get_var` で見て分岐するので、VM も同じ実行時判断を行う
/// （ソース名の index を持ち回るだけ）。予測して op を選ぶと再宣言や再束縛で
/// ずれる。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeclKind {
    /// `const x = e`
    Const,
    /// `mut x = e`
    Mut,
    /// `let x = e`（ソースが不変と分かっている／リテラル）
    LetPlain,
    /// `let x = e`（非識別子式。常に deep_copy + freeze・L2）
    LetFreezeInstance,
    /// `let x = <識別子>`（#27-c）。フィールドは**ソース名**の index。
    /// 実行時に `get_var(src)` を引き、可変なら copy+freeze・不変ならそのまま・
    /// 変数でなければ `LetFreezeInstance` と同じ扱い（＝`exec_let` と同一の分岐）。
    LetFromIdent(u32),
}
