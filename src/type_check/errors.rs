use super::types::InferredType;
use crate::token::Span;

mod annotation;
mod call;
mod definition;
mod dependent;
mod mutability;
mod operation;
mod warning;

pub use annotation::AnnotationError;
pub use call::{CallError, NotThroughTrait};
pub use definition::DefinitionError;
pub use dependent::DependentError;
pub use mutability::MutabilityError;
pub use operation::OperationError;
pub use warning::{StaticTypeWarning, TypeWarningKind};

// ---------------------------------------------------------------------------
// Error kind
// ---------------------------------------------------------------------------

/// 静的型エラーの種別を表す列挙型。各バリアントに診断に必要な情報を保持する。
///
/// 主題でまとまる種類は、主題ごとの列挙型（`errors/` の下）に分けてある。種類の名前と文面もそこに置く。
#[derive(Debug, Clone)]
pub enum TypeErrorKind {
    /// 呼び出し: 引数の数と型・オーバーロード・呼べない値。
    Call(CallError),
    /// 可変性: 変えられない束縛・フィールド・`const` への書き込み。
    Mutability(MutabilityError),
    /// 型の注釈と型ガードに書いた型: 注釈の抜け・無い型・書けない形。
    Annotation(AnnotationError),
    /// 定義そのもの: クラス・trait・protocol・enum・デコレータ・`static mut` の書き方。
    Definition(DefinitionError),
    /// 値への操作: 演算・比較・添字・反復・キャスト・Python への受け渡し。
    Operation(OperationError),
    /// 依存型: 前提条件 `{..}`・値テンプレート `<|N|>`。
    Dependent(DependentError),
    /// 戻り値の型（`None` を許さない）を宣言した関数の本体が、`return` に届かずに終わりうる（open_bugs.md #35・mypy の
    /// `Missing return statement`）。終わりに届くと `None` を返し、宣言した型と食い違う。
    MissingReturn {
        func_name: String,
        expected: InferredType,
    },
    /// タプルアンパック宣言の変数に `let` / `mut` 修飾子がない。
    TupleUnpackMissingQualifier {
        name: String,
    },
    /// タプルアンパックのターゲット数と右辺タプルの要素数が一致しない。
    TupleUnpackArityMismatch {
        /// 右辺タプルの要素数。
        tuple_len: usize,
        /// タプルアンパックで宣言されたターゲット数（ワイルドカードを除く）。
        target_count: usize,
        /// ワイルドカード `_` が含まれているかどうか。
        has_wildcard: bool,
    },
    /// `let`/`mut`/`const` の型注釈と初期化子の型が食い違う（0-1）。
    VarTypeMismatch {
        name: String,
        expected: InferredType,
        got: InferredType,
    },
    /// `return` の値の型が宣言された戻り値型と食い違う（0-3）。
    ReturnTypeMismatch {
        func_name: String,
        expected: InferredType,
        got: InferredType,
    },
    /// フィールドの宣言型と代入値の型が食い違う（`o.f = v` / `self.f = v`）。
    ///
    /// ⚠ 以前は**静的にはまったく検査されず**、実行時に捕まるかどうかは
    /// クラスが raw レイアウトを持つか（＝全フィールドが int/float 系プリミティブか）
    /// という**メモリレイアウトの都合**で決まっていた。`str` フィールドが 1 つ混ざるか
    /// trait を 1 つ実装するだけで検査が消えていた。
    FieldTypeMismatch {
        field_name: String,
        class_name: String,
        expected: InferredType,
        got: InferredType,
    },
    /// `private` メンバーにクラス外からアクセスした。
    PrivateAccessError {
        member_name: String,
        class_name: String,
    },
    /// `protected` メンバーに継承クラス外からアクセスした。
    ProtectedAccessError {
        member_name: String,
        class_name: String,
    },
    /// `for`/`while` 式の直下に `block_return` が使われた（`loop_yield` か内側のブロック式に移す必要がある）。
    BlockReturnInLoopExpr,
    /// `->T` を付けた制御構文の式（`block` / `if` / `match` / `loop_yield` の無い `for` / `while`）が、値を渡さずに終わりうる
    /// （`else` の無い `if`・網羅しない `match`・`block_return` に届かない経路・要素の無い反復）のに、`T` が `None` を受けない
    /// （open_bugs.md #32・2026-12-13 の利用者の決定「②」）。終わると式の値は `None` になる。
    ExprMayEndWithoutValue {
        keyword: String,
        expected: InferredType,
    },
    /// `block_return` / `loop_yield` / `return` / `break` / `continue` を置けない場所に書いた（open_bugs.md #34・2026-12-13 の
    /// 利用者の決定「静的なエラー」）。`place` は置ける場所の説明。以前は実行時の `VmForceError` / `SyntaxError` か、黙って
    /// 捨てる・無視する（ループの式の無いブロック式の `loop_yield`・最上位の `return`）だった。
    MisplacedJump {
        keyword: &'static str,
        place: &'static str,
    },
    /// `raise` の対象が例外インスタンスでない。
    InvalidRaiseType {
        got: InferredType,
    },
    /// 仮引数の**既定値**の型が、その仮引数の宣言型と食い違う（0-12）。
    ///
    /// ⚠⚠ 既定値の式は**推論すらされていなかった**。`check_fn_def` は
    /// 注釈の有無しか見ず `param.default` に触れず、`declare_param` も無視していたため、
    /// `fn f(let n: int = "wrong")` が静的にも実行時にも通っていた（実測）。
    ParamDefaultTypeMismatch {
        func_name: String,
        param_name: String,
        expected: InferredType,
        got: InferredType,
    },
    /// `Code` 値をメタ関数の外へ持ち出そうとしている（設計書 §1.2 / タスク 1-5）。
    ///
    /// ⚠⚠ `Code` は**展開時にしか存在しない値**。通常の変数に束縛できてしまうと、
    /// 実行時に評価できない値が普通の型検査をすり抜けて実行まで届く。
    /// ⇒ **束縛点で弾く**（`code:` を書けるのはメタ関数の中だけなので、
    /// 型検査がここで `Code` を見たということは、それ自体が持ち出しである）。
    CodeEscapesMetafunction {
        name: String,
    },
    /// `Undefined` リテラルを変数に代入しようとした。
    /// 条件判定・型アノテーション・引数としての使用は許可される。
    AssignUndefined,
    /// `gen` 本体の直下以外で `yield` を書いた（bug_fix.md B13）。
    ///
    /// ⚠⚠ 体裁の問題ではなく、**コルーチン化の前提**。`yield` が自分のフレーム以外に
    /// 現れうると、中断が「`vm::run` を 1 回抜けるだけ」で済まなくなる。
    /// ⚠ 以前はどちらも素通りしていた —— 非 `gen` の `fn` の `yield` は値を捨てて
    ///   `None` を返し、`gen` の中の入れ子 `fn` は呼ばれなければ露見しなかった（実測）。
    YieldOutsideGenerator,
    /// 既にアクセス可能なスコープに同名の変数が存在する状態で再宣言しようとした。
    VariableRedeclaration {
        name: String,
    },
    /// `block_return` / `loop_yield` / `yield` の値が囲み構文の宣言型と合わない
    /// （タスク 5.2）。
    ///
    /// ⚠ `keyword` はどの構文かを文言に出すため（3 つとも同じ検査を通る）。
    BlockExprValueMismatch {
        keyword: String,
        expected: InferredType,
        got: InferredType,
    },
    /// `if` / `while` の条件が `bool` でない（決定 D-12・タスク 5.5）。
    ///
    /// ⚠⚠ Arrow は**真偽性を使わない**。`if 0:` / `if xs:` / `if some_func:` はすべて
    /// 静的エラーで、`if n != 0:` / `if len(xs) > 0:` / `if some_func():` と書く。
    /// 実利は「**常に真になる条件の書き間違い**」（`()` を忘れた `if some_func:` など）を
    /// 静的に捕まえられること。
    ///
    /// ⚠ 実行時の `is_truthy` は**撤去していない**。`not` / `and` / `or` の評価と、
    /// ネイティブ ABI の関数表 export（C ABI なので削除・改名すると FFI が壊れる）で要る。
    ConditionNotBool { keyword: String, got: InferredType },
    /// `except` の型が例外クラスでない（タスク 7.1・検体 `E2`）。
    ///
    /// ⚠ 「アームが永久に死ぬ」系統（3.4 の `UnknownGuardType` と同じ）。
    ExceptNotError { type_name: String, reason: &'static str },
    /// `except Error`（フェーズ10 10-19）。`Error` は例外が実装する trait で、`except` には書かない。
    /// すべての例外を捕まえるのは `except Exception`（`Exception` はすべての例外の基底）。
    ExceptOnErrorTrait,
    /// 存在しないメンバーへのアクセス（タスク 7.5・検体 `M1` / `M2`）。
    ///
    /// ⚠⚠ Arrow は「**すべてのフィールドはクラス本体で宣言しなければならない**」
    /// （実行時の文言）ので、クラスのメンバー集合は**静的に確定する**。
    /// ⚠ メンバー情報を 1 つも持たないクラス（組み込みの `slice`・関数内で宣言した `enum`・
    /// テンプレート型変数）は「開いている」とみなして素通しする。
    NoSuchMember { class_name: String, member: String },
    /// 2 つ以上の trait から継いだ同じ名前のフィールドを、無修飾（`obj.hp`）で読み書きした（open_bugs.md #43・2026-12-15 の
    /// 利用者の決定「①」）。フィールドは trait ごとに別々のスロットで、`obj::Creature.hp` / `obj::Item.hp` で書き分ける。
    AmbiguousTraitField { class_name: String, field: String, traits: Vec<String> },
    /// **どこにも無い名前**を読んでいる（フェーズ10 10-12）。以前は静的に通り、実行時の `NameError` だった。
    ///
    /// ⚠ 判定は保守的（`type_check::names` の doc）。プログラムのどこかで束縛される名前・組み込みの名前・
    ///   クラスや関数の名前は通す。
    UndefinedName { name: String },
    /// メタ関数の本体で、実行時の宣言（最上位の `let` / `fn` / `class` など）を読んでいる（metafn_env_plan.md 2-2）。
    RuntimeNameInMetafunction { name: String },
    /// `quote` に `Code` でない値を渡している（metafn_env_plan.md 2-3）。
    QuoteNotCode { got: InferredType },
    /// `<! !>` に、字句に変えられない値を渡している。
    NotSpliceable { got: InferredType },
    /// `code:` の行が、どう続けても正しいコードにならない（metafn_env_plan.md 2-6）。
    InvalidCodeLine { message: String },
    /// 複数の種別のどれかであるメタ情報から、持たない種別もある名前を読んだ（metafn_env_plan.md 2-5）。
    MetaMemberNotInAll { union: InferredType, member: String, missing: InferredType },
    /// `!装飾子` の 1 つ目の仮引数が、付けた宣言の種別を受け取らない（metafn_env_plan.md 2-4）。
    MetaDecoratorTarget { decorator: String, expected: InferredType, target: String, got: InferredType },
    /// `!装飾子` が、宣言 1 つだけを渡しては呼べない。
    MetaDecoratorArity { decorator: String, takes: usize },
    /// クラスのメンバー（フィールド・`const`・`static mut`・メソッド）を**裸の名前で**読んでいる
    /// （name_scope_plan.md の 1-3）。実行時は `NameError`。メンバーは `self.x` / `C.K` で読む。
    BareClassMember {
        name: String,
        class_name: String,
        /// 書くべき形（`self.font` / `C.K`）。
        spelled: String,
    },
    /// **Arrow のモジュールに無いメンバー**の属性（`deep.nothing`・2026-10-02）。実行時は `AttributeError`。
    ///
    /// ⚠ メンバーは宣言・import の束縛（再エクスポート・CPython 準拠）・どこかで import される
    ///   サブモジュール。そのどれでもない名前だけがエラー。
    /// ⚠ 外部言語のスタブ・エディタ（import 先を読めていない）では出さない
    ///   （`InferredType::Namespace` の 2 つ目が `None`）。
    ModuleHasNoMember {
        /// モジュールの名前（`lib.deep`）。
        module: String,
        /// 見つからなかったメンバー。
        member: String,
    },
    /// **Arrow のモジュールに無い名前**の `from … import`（2026-10-02）。
    /// [`TypeErrorKind::ModuleHasNoMember`] の `from` 版。実行時は `ImportError`。
    CannotImportName {
        /// モジュールの名前（`lib.deep`）。
        module: String,
        /// 見つからなかった名前（モジュールの名前にも、サブモジュールにも無い）。
        name: String,
    },
}

impl TypeErrorKind {
    /// 種類の名前（列挙子の名前そのもの）。`gate/` のテストの期待（`# expect: static <名前>`）と照らす
    /// （機械向けの診断 `AR_DIAG_OUT`・gate_speed_plan.md 3-1）。
    /// ⚠ 網羅の `match`（`_ =>` を書かない）: 種類を足すとここでコンパイルが止まり、名前の付け忘れが起きない。
    pub fn name(&self) -> &'static str {
        match self {
            Self::Call(e) => e.name(),
            Self::Mutability(e) => e.name(),
            Self::Annotation(e) => e.name(),
            Self::Definition(e) => e.name(),
            Self::Operation(e) => e.name(),
            Self::Dependent(e) => e.name(),
            Self::MissingReturn { .. } => "MissingReturn",
            Self::TupleUnpackMissingQualifier { .. } => "TupleUnpackMissingQualifier",
            Self::TupleUnpackArityMismatch { .. } => "TupleUnpackArityMismatch",
            Self::VarTypeMismatch { .. } => "VarTypeMismatch",
            Self::ReturnTypeMismatch { .. } => "ReturnTypeMismatch",
            Self::FieldTypeMismatch { .. } => "FieldTypeMismatch",
            Self::PrivateAccessError { .. } => "PrivateAccessError",
            Self::ProtectedAccessError { .. } => "ProtectedAccessError",
            Self::BlockReturnInLoopExpr => "BlockReturnInLoopExpr",
            Self::ExprMayEndWithoutValue { .. } => "ExprMayEndWithoutValue",
            Self::MisplacedJump { .. } => "MisplacedJump",
            Self::InvalidRaiseType { .. } => "InvalidRaiseType",
            Self::ParamDefaultTypeMismatch { .. } => "ParamDefaultTypeMismatch",
            Self::CodeEscapesMetafunction { .. } => "CodeEscapesMetafunction",
            Self::AssignUndefined => "AssignUndefined",
            Self::YieldOutsideGenerator => "YieldOutsideGenerator",
            Self::VariableRedeclaration { .. } => "VariableRedeclaration",
            Self::BlockExprValueMismatch { .. } => "BlockExprValueMismatch",
            Self::ConditionNotBool { .. } => "ConditionNotBool",
            Self::ExceptNotError { .. } => "ExceptNotError",
            Self::ExceptOnErrorTrait => "ExceptOnErrorTrait",
            Self::NoSuchMember { .. } => "NoSuchMember",
            Self::AmbiguousTraitField { .. } => "AmbiguousTraitField",
            Self::UndefinedName { .. } => "UndefinedName",
            Self::RuntimeNameInMetafunction { .. } => "RuntimeNameInMetafunction",
            Self::QuoteNotCode { .. } => "QuoteNotCode",
            Self::NotSpliceable { .. } => "NotSpliceable",
            Self::InvalidCodeLine { .. } => "InvalidCodeLine",
            Self::MetaMemberNotInAll { .. } => "MetaMemberNotInAll",
            Self::MetaDecoratorTarget { .. } => "MetaDecoratorTarget",
            Self::MetaDecoratorArity { .. } => "MetaDecoratorArity",
            Self::BareClassMember { .. } => "BareClassMember",
            Self::ModuleHasNoMember { .. } => "ModuleHasNoMember",
            Self::CannotImportName { .. } => "CannotImportName",
        }
    }

    /// 詳細メッセージ（ANSI の装飾つき）。
    pub(crate) fn detail(&self) -> String {
        match self {
            Self::Call(e) => e.detail(),
            Self::Mutability(e) => e.detail(),
            Self::Annotation(e) => e.detail(),
            Self::Definition(e) => e.detail(),
            Self::Operation(e) => e.detail(),
            Self::Dependent(e) => e.detail(),
            Self::MissingReturn { func_name, expected } => format!(
                "missing return statement: {} is declared to return {} but can reach the end of its body, where it would return None",
                hl_q(func_name),
                hl_q(&expected.to_string())
            ),
            Self::TupleUnpackMissingQualifier { name } => format!(
                "variable {} in tuple unpack requires {} or {} qualifier",
                hl_q(name), hl_bt("let"), hl_bt("mut")
            ),
            Self::TupleUnpackArityMismatch { tuple_len, target_count, has_wildcard } => {
                if *has_wildcard {
                    format!("tuple unpack has \x1b[1;35m{target_count}\x1b[0m variable(s) but tuple has only \x1b[1;35m{tuple_len}\x1b[0m element(s)")
                } else {
                    format!("tuple unpack expects \x1b[1;35m{target_count}\x1b[0m element(s) but tuple has \x1b[1;35m{tuple_len}\x1b[0m")
                }
            }
            Self::VarTypeMismatch { name, expected, got } => format!(
                "{} is declared {} but initialized with {}",
                hl_q(name),
                hl_q(&expected.to_string()),
                hl_q(&got.to_string())
            ),
            Self::ReturnTypeMismatch { func_name, expected, got } => format!(
                "{} is declared to return {} but returns {}",
                hl_q(func_name),
                hl_q(&expected.to_string()),
                hl_q(&got.to_string())
            ),
            Self::FieldTypeMismatch { field_name, class_name, expected, got } => format!(
                "field {} of class {} is declared {} but got {}",
                hl_q(field_name),
                hl_q(class_name),
                hl_q(&expected.to_string()),
                hl_q(&got.to_string())
            ),
            Self::PrivateAccessError { member_name, class_name } => format!(
                "{} is private and cannot be accessed outside {}", hl_q(member_name), hl_q(class_name)
            ),
            Self::ProtectedAccessError { member_name, class_name } => format!(
                "{} is protected and cannot be accessed outside {} or its subclasses",
                hl_q(member_name), hl_q(class_name)
            ),
            Self::ExprMayEndWithoutValue { keyword, expected } => format!(
                "the {} expression is declared {} but can end without a value (where it would be None): give every path a {} \
                 (and an {} / a {} arm for {} / {}), or declare {}",
                hl_bt(keyword),
                hl_q(&format!("->{expected}")),
                hl_bt("block_return"),
                hl_bt("else"),
                hl_bt("case _"),
                hl_bt("if"),
                hl_bt("match"),
                hl_q(&format!("->Option[{expected}]"))
            ),
            Self::MisplacedJump { keyword, place } => {
                format!("{} cannot be used here: {}", hl_bt(keyword), place)
            }
            Self::BlockReturnInLoopExpr => format!(
                "{} cannot be used directly in a {} or {} expression body; use {} to accumulate values or nest inside an {} / {} / {} expression",
                hl_bt("block_return"), hl_bt("for"), hl_bt("while"),
                hl_bt("loop_yield"), hl_bt("if"), hl_bt("match"), hl_bt("block:")
            ),
            Self::InvalidRaiseType { got } => format!(
                "{} expects an instance implementing trait {}, but got {}",
                hl_bt("raise"), hl_q("Error"), hl_q(got)
            ),
            Self::ParamDefaultTypeMismatch { func_name, param_name, expected, got } => format!(
                "default value of parameter {} of {} is declared {} but got {}",
                hl_q(param_name),
                hl_q(func_name),
                hl_q(&expected.to_string()),
                hl_q(&got.to_string())
            ),
            Self::CodeEscapesMetafunction { name } => format!(
                "{} cannot hold a {} value — `code:` fragments exist only while the compile-time expander runs, so they cannot be bound outside a metafunction",
                hl_q(name), hl_q("Code")
            ),
            Self::YieldOutsideGenerator => format!(
                "{} is only allowed directly inside a {} function",
                hl_bt("yield"), hl_bt("gen")
            ),
            Self::AssignUndefined => format!(
                "cannot assign {} to a variable; {} can only be used in conditions and type annotations",
                hl_bt("Undefined"), hl_bt("Undefined")
            ),
            Self::VariableRedeclaration { name } => format!(
                "variable {} is already declared in an accessible scope",
                hl_q(name)
            ),
            Self::BlockExprValueMismatch { keyword, expected, got } => format!(
                "{} expects {} but got {}",
                hl_q(keyword), hl_q(&expected.to_string()), hl_q(&got.to_string())
            ),
            Self::ConditionNotBool { keyword, got } => format!(
                "the condition of {} must be {}, got {}",
                hl_q(keyword), hl_q("bool"), hl_q(&got.to_string())
            ),
            Self::ExceptOnErrorTrait => format!(
                "{} in {} is the trait that exceptions implement, not an exception class; write {} to catch every exception",
                hl_q("Error"), hl_bt("except"), hl_bt("except Exception")
            ),
            Self::ExceptNotError { type_name, reason } => format!(
                "{} in {} is {}; the handler can never match",
                hl_q(type_name), hl_bt("except"), reason
            ),
            Self::NoSuchMember { class_name, member } => format!(
                "{} has no member {}",
                hl_q(class_name), hl_q(member)
            ),
            Self::AmbiguousTraitField { class_name, field, traits } => format!(
                "unqualified access to field {} of {} is ambiguous: it is inherited from {}; write {}",
                hl_q(field),
                hl_q(class_name),
                traits.iter().map(|t| hl_bt(t)).collect::<Vec<_>>().join(" and "),
                traits.iter().map(|t| hl_bt(&format!("obj::{t}.{field}"))).collect::<Vec<_>>().join(" or ")
            ),
            // `local::` の名前空間にあるのは可変長パラメータの `local::args` だけ（known_bugs.md #22）
            Self::UndefinedName { name } if name.starts_with("local::") => format!(
                "name {} is not defined (`local::` holds only the variadic parameter `local::args`, inside a function \
                 with a `...` parameter)",
                hl_q(name)
            ),
            Self::UndefinedName { name } => format!("name {} is not defined", hl_q(name)),
            Self::RuntimeNameInMetafunction { name } => format!(
                "{} is declared at run time, so a metafunction cannot read it (it can use literals, its own parameters, \
                 results of other metafunctions, and `const`s)",
                hl_q(name)
            ),
            Self::QuoteNotCode { got } => format!("`quote` places a `Code`, but this is {}", hl_q(got)),
            Self::InvalidCodeLine { message } => format!("this line of `code:` cannot become valid code: {message}"),
            Self::MetaMemberNotInAll { union, member, missing } => format!(
                "{} has no member {}: {missing} does not have it (test the kind first, as in `if m.kind == \"meta_class\":`)",
                hl_q(union),
                hl_q(member)
            ),
            Self::MetaDecoratorTarget { decorator, expected, target, got } => format!(
                "decorator {} takes {}, but {} is {}",
                hl_q(format!("!{decorator}")),
                hl_q(expected),
                hl_q(target),
                hl_q(got)
            ),
            Self::MetaDecoratorArity { decorator, takes } => format!(
                "decorator {} is called with the declaration as its only argument, but it takes {takes} (to pass more, write a \
                 metafunction that returns the decorator and use `!name(..)`)",
                hl_q(format!("!{decorator}"))
            ),
            Self::NotSpliceable { got } => format!(
                "`<! !>` cannot splice {} (str, int, float, bool, types and one-line `Code` can be spliced)",
                hl_q(got)
            ),
            Self::BareClassMember { name, class_name, spelled } => format!(
                "name {} is not defined ({} is a member of {}; write `{}`)",
                hl_q(name),
                hl_q(name),
                hl_q(class_name),
                spelled
            ),
            Self::ModuleHasNoMember { module, member } => {
                format!("module {} has no member {}", hl_q(module), hl_q(member))
            }
            Self::CannotImportName { module, name } => {
                format!("cannot import {} from {}", hl_q(name), hl_q(module))
            }
        }
    }
}

// ---------------------------------------------------------------------------
// StaticTypeError
// ---------------------------------------------------------------------------

/// 静的型検査で収集されるエラー情報。エラー種別とソース位置を保持する。
#[derive(Debug, Clone)]
pub struct StaticTypeError {
    pub kind: TypeErrorKind,
    pub span: Option<Span>,
}

impl StaticTypeError {
    /// 互換性のない型同士の比較エラーを生成するファクトリ関数。
    pub(super) fn incompatible_cmp(
        lhs: InferredType,
        rhs: InferredType,
        op: &'static str,
        span: Span,
    ) -> Self {
        Self {
            kind: TypeErrorKind::Operation(OperationError::IncompatibleComparison { lhs, rhs, op }),
            span: Some(span),
        }
    }

    /// イミュータブル変数への代入エラーを生成するファクトリ関数。
    pub(super) fn assign_immutable(name: &str, span: Span) -> Self {
        Self {
            kind: TypeErrorKind::Mutability(MutabilityError::AssignToImmutable {
                name: name.to_string(),
            }),
            span: Some(span),
        }
    }

    /// エラーが発生したファイル名を返す。スパン情報がない場合は `"<unknown>"` を返す。
    pub fn file_str(&self) -> String {
        match &self.span {
            Some(span) if span.line != 0 && !span.file.is_empty() => span.file.to_string(),
            _ => "<unknown>".to_string(),
        }
    }

    /// エラー発生位置の行番号と列番号を `"行:列"` 形式で返す。不明な場合は `"-"` を返す。
    pub fn line_col_str(&self) -> String {
        match &self.span {
            Some(span) if span.line != 0 => format!("{}:{}", span.line, span.col),
            _ => "-".to_string(),
        }
    }

    /// エラー種別の固定文字列 `"StaticTypeError"` を返す。
    pub fn error_type_str(&self) -> &'static str {
        "StaticTypeError"
    }

    /// エラーの詳細メッセージ文字列を ANSI エスケープシーケンス付きで返す。
    pub fn detail_str(&self) -> String {
        crate::module_path::shown_type(&self.kind.detail()).into_owned()
    }
}

/// 値をシングルクォートで囲み、マゼンタ太字の ANSI 装飾を付けた文字列を返す。
fn hl_q(s: impl std::fmt::Display) -> String {
    format!("'\x1b[1;35m{s}\x1b[0m'")
}

/// 値をバッククォートで囲み、マゼンタ太字の ANSI 装飾を付けた文字列を返す。
fn hl_bt(s: impl std::fmt::Display) -> String {
    format!("`\x1b[1;35m{s}\x1b[0m`")
}

impl std::fmt::Display for StaticTypeError {
    /// エラーを `"位置: StaticTypeError: 詳細"` 形式の ANSI 色付き文字列として出力する。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const R: &str = "\x1b[31m";
        const X: &str = "\x1b[0m";
        let loc = match &self.span {
            Some(span) => format!("{span}"),
            None => "\x1b[33m<unknown>\x1b[0m".to_string(),
        };
        write!(f, "{loc}: {R}StaticTypeError{X}: {}", self.detail_str())
    }
}
