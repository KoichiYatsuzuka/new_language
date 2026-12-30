// type_check/errors/definition.rs — 定義そのもの: クラス・trait・protocol・enum・デコレータ・`static mut` の書き方。

use super::{hl_bt, hl_q};

/// 定義そのもの: クラス・trait・protocol・enum・デコレータ・`static mut` の書き方。[`super::TypeErrorKind::Definition`] の中身。
#[derive(Debug, Clone)]
pub enum DefinitionError {
    /// デコレータの型シグネチャが無効（引数型や戻り値型が不一致など）。
    InvalidDecorator {
        reason: String,
    },
    /// `mut` / `let` フィールドにデフォルト値が指定された（`const` フィールドのみデフォルト値を持てる）。
    FieldDefaultNotAllowed {
        field_name: String,
        /// フィールドの種別文字列（`"mut"` または `"let"`）。
        kind: String,
    },
    /// 型がプロトコルを満たさない（フィールドまたはメソッドが存在しない・型が不一致）。
    ProtocolConformanceFailed {
        type_name: String,
        protocol_name: String,
        reason: String,
    },
    /// クラス本体に**仮想メソッド**（本体が `...`）を書いた。
    ///
    /// ⚠ 仮想メソッドは **trait 専用の機能**。クラスに置くと「実装を強制する相手」が
    /// 居ないので、以前は**黙って `None` を返す no-op** になっていた（`-> int` と
    /// 宣言しているのに `None` が返る）。
    ///
    /// ⚠⚠ 外部言語のスタブクラス（`import[cs-dll]` 等）は `...` 本体のメソッドを持つが、
    /// あれは「本体が向こう側にある」宣言であって仮想メソッドではない。
    /// ⇒ 検査対象は **Arrow ソースで宣言されたクラス**だけ（`arrow_class_names`・#27-a）。
    VirtualMethodInClass {
        class_name: String,
        method_name: String,
    },
    /// クラスか trait に `copy` という名前のメソッドを書いた（open_bugs.md #15・2026-12-29・利用者の決定）。
    ///
    /// ⚠ どのインスタンスも組み込みの `copy()` を持ち、`x.copy()` はそれを呼ぶ。以前は宣言が通り、書いたメソッドは黙って呼ばれなかった。
    /// 写し方を変えるのは `__copy__`。
    CopyMethodDeclared {
        /// `"class"` か `"trait"`。
        kind: &'static str,
        type_name: String,
    },
    /// クラスのフィールドが**値として自分自身のクラス**を持っている。
    ///
    /// ⚠ 無限階層構造になるので禁止する（C の `struct S { S s; }` が禁止なのと同じ）。
    /// **`Option[C]` / `list[C]` は許可**（インスタンスは実行時ポインタなので無限にならず、
    /// 連結リストや木が書ける）。メタ関数設計書の D37 / タスク 0-6。
    SelfReferentialField {
        class_name: String,
        field_name: String,
    },
    /// `__init__` が、フィールドに代入しないまま終わる経路を持つ（open_bugs.md の #21・利用者の決定 2026-12-23）。以前は静的に通り、
    /// 読んだときの `AttributeError` だった。
    FieldsNotInitialized {
        class_name: String,
        /// 代入しない経路のあるフィールド（trait のものは `Trait.f`）。
        fields: Vec<String>,
        /// 代入しないまま終わるのが `return` なら、その行（本体の終わりなら `None`）。
        return_line: Option<usize>,
    },
    /// `__init__` の中で、代入が済んでいない（済まない経路のある）フィールドを `self.f` で読んだ（open_bugs.md の #67・利用者の決定
    /// 2026-12-26）。以前は実行時の `AttributeError` だった。
    FieldReadBeforeAssigned {
        class_name: String,
        field: String,
    },
    /// 型／トレイト本体のメンバーに `@装飾子` が付いたまま残っている（タスク 1-4）。
    ///
    /// ⚠⚠ **黙って無視してはいけない。** 本体の文は実行時に 1 文ずつ `exec` を通らないので、
    /// 見逃すと「装飾子を書いたのに何も起きない」という最悪の失敗形になる。
    /// ⚠ 型検査は展開器より**後**に走る設計（§1.7）なので、ここへ来たのは展開が走っていない証拠。
    UnexpandedMemberDecorator {
        type_name: String,
        decorator: String,
    },
    /// 基底 trait の要求（フィールド型・メソッドシグネチャ）をクラスが満たさない。
    ///
    /// ⚠ protocol（構造的適合）と違い trait は**基底に書く**ので「実装し忘れ」は
    /// パーサが検出する（`must override virtual method`）。ここが見るのは
    /// **同名で宣言はあるが中身が食い違う**場合。
    TraitConformanceFailed {
        class_name: String,
        trait_name: String,
        reason: String,
    },
    /// プロトコルを継承しようとした（`class Foo(MyProtocol):` はエラー）。
    // TODO(reserved): 未発火の診断（Protocol 継承チェック未配線）。実装時に allow を外す。
    #[allow(dead_code)]
    ProtocolInheritance {
        class_name: String,
        protocol_name: String,
    },
    /// 関数の外（モジュールの最上位・最上位のブロックの中）の `static mut`（open_bugs.md #49）。以前は静的に通り、実行時の
    /// `VmForceError` だった。最上位の変数はもともと 1 つしかないので `static` の意味が無い（`mut` と書く）。
    /// ⚠ 関数・メソッドの本体（呼び出しをまたいで共有する変数）とクラスの本体（クラスの変数）では書ける。
    StaticOutsideFunction { name: String },
    /// 関数・`gen`・メソッドの本体の**入れ子のブロック**（`if` / `for` / `while` / `match` / `block:` / `try` の本体・制御構文の式の
    /// 本体）の `static mut`（open_bugs.md #59・利用者の決定 2026-12-14「本体の直下にしか書けない」）。以前は静的に通り、関数を
    /// 呼ぶと `VmForceError` だった（VM は本体の直下の `static` だけを前もって控える）。
    StaticInNestedBlock { name: String },
    /// `enum` のバリアント値が `int` でない。
    ///
    /// ⚠ 実行時の `build_enum_classes` も同じ検査をするが、**定義が実行されない経路**
    /// （呼ばれない関数の中の `enum`）では見逃していた（検体 N2）。
    EnumVariantNotInt {
        enum_name: String,
        variant: String,
        got: String,
    },
    /// 関数・ブロックの中の `enum` が、外側の型と同じ名前（open_bugs.md #166・利用者の決定 2026-12-26）。
    ///
    /// ⚠ 型は名前で区別するので、許すと外側の `Shade` の値が内側の `Shade` の変数に入る。
    EnumHidesType { name: String },
}

impl DefinitionError {
    /// 種類の名前（列挙子の名前そのもの・`TypeErrorKind::name` と同じ）。
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::InvalidDecorator { .. } => "InvalidDecorator",
            Self::FieldDefaultNotAllowed { .. } => "FieldDefaultNotAllowed",
            Self::ProtocolConformanceFailed { .. } => "ProtocolConformanceFailed",
            Self::VirtualMethodInClass { .. } => "VirtualMethodInClass",
            Self::CopyMethodDeclared { .. } => "CopyMethodDeclared",
            Self::SelfReferentialField { .. } => "SelfReferentialField",
            Self::FieldsNotInitialized { .. } => "FieldsNotInitialized",
            Self::FieldReadBeforeAssigned { .. } => "FieldReadBeforeAssigned",
            Self::UnexpandedMemberDecorator { .. } => "UnexpandedMemberDecorator",
            Self::TraitConformanceFailed { .. } => "TraitConformanceFailed",
            Self::ProtocolInheritance { .. } => "ProtocolInheritance",
            Self::StaticOutsideFunction { .. } => "StaticOutsideFunction",
            Self::StaticInNestedBlock { .. } => "StaticInNestedBlock",
            Self::EnumVariantNotInt { .. } => "EnumVariantNotInt",
            Self::EnumHidesType { .. } => "EnumHidesType",
        }
    }

    /// 詳細メッセージ（ANSI の装飾つき）。
    pub(super) fn detail(&self) -> String {
        match self {
            Self::EnumHidesType { name } => format!(
                "the enum {} has the same name as a type declared outside this function or block; give it another name",
                hl_q(name)
            ),
            Self::InvalidDecorator { reason } => format!(
                "invalid decorator: \x1b[1;35m{reason}\x1b[0m"
            ),
            Self::FieldDefaultNotAllowed { field_name, kind } => format!(
                "{} field {} cannot have a default value in the class declaration; only {} or {} fields may have defaults",
                hl_bt(kind), hl_q(field_name), hl_bt("const"), hl_bt("static mut")
            ),
            Self::ProtocolConformanceFailed { type_name, protocol_name, reason } => format!(
                "type {} does not satisfy protocol {}: {}",
                hl_q(type_name), hl_q(protocol_name), reason
            ),
            Self::CopyMethodDeclared { kind, type_name } => format!(
                "{kind} {} cannot declare a method named {}: every instance already has the built-in {}; define {} to change how it copies, or give the method another name",
                hl_q(type_name), hl_q("copy"), hl_bt("copy()"), hl_bt("fn __copy__(self)")
            ),
            Self::SelfReferentialField { class_name, field_name } => format!(
                "field {} of class {} cannot hold {} by value (the structure would be infinitely nested); wrap it — {} or {} — so the nesting can terminate",
                hl_q(field_name), hl_q(class_name), hl_q(class_name),
                hl_q(&format!("Option[{class_name}]")), hl_q(&format!("list[{class_name}]"))
            ),
            Self::FieldsNotInitialized { class_name, fields, return_line } => format!(
                "{} of class {} can finish{} without assigning {}; assign every field on every path (assignments in a method it calls do not count; declare a value that is set later as {})",
                hl_bt("__init__"), hl_q(class_name),
                return_line.map_or(String::new(), |l| format!(" (at the {} on line {l})", hl_bt("return"))),
                fields.iter().map(|f| hl_q(f)).collect::<Vec<_>>().join(", "),
                hl_bt("Option[T]")
            ),
            Self::FieldReadBeforeAssigned { class_name, field } => format!(
                "field {} of class {} is read in {} before it has been assigned on every path; assign it first",
                hl_q(field), hl_q(class_name), hl_bt("__init__")
            ),
            Self::UnexpandedMemberDecorator { type_name, decorator } => format!(
                "decorator {} on a member of {} was not expanded (the compile-time expander does not run in the REPL or the debugger, and a module that uses metafunctions must be imported at the top level)",
                hl_q(decorator), hl_q(type_name)
            ),
            Self::VirtualMethodInClass { class_name, method_name } => format!(
                "class {} cannot declare virtual method {} (a `...` body); virtual methods belong to traits — give it a real body, or move the declaration into a trait that {} implements",
                hl_q(class_name), hl_q(method_name), hl_q(class_name)
            ),
            Self::TraitConformanceFailed { class_name, trait_name, reason } => format!(
                "class {} does not satisfy trait {}: {}",
                hl_q(class_name), hl_q(trait_name), reason
            ),
            Self::ProtocolInheritance { class_name, protocol_name } => format!(
                "class {} cannot inherit from protocol {}; use protocol type annotations instead",
                hl_q(class_name), hl_q(protocol_name)
            ),
            Self::StaticOutsideFunction { name } => format!(
                "`static mut` can only be written in a function or a class body; at the top level of a module write `mut {}`",
                name
            ),
            Self::StaticInNestedBlock { name } => format!(
                "`static mut {}` must be written directly in the function body, not inside a nested block; move it to the top of the body",
                name
            ),
            Self::EnumVariantNotInt { enum_name, variant, got } => format!(
                "enum variant {} of {} must be int, got {}",
                hl_q(variant), hl_q(enum_name), hl_q(got)
            ),
        }
    }
}
