// type_check/errors/dependent.rs — 依存型（`type_check/refine/`・dependent_types_plan.md）のエラーの種類と文面。

use super::hl_q;

/// 依存型のエラー: 前提条件 `{..}`・値テンプレート `<|N|>`。
#[derive(Debug, Clone)]
pub enum DependentError {
    /// 前提条件 `{..}`・値テンプレート `<|N|>` の条件が決して成り立たない（「合わない」・D-1）。
    /// `what` は求めたこと、`got` はここで分かっていること。
    ConditionFalse {
        what: String,
        got: String,
    },
    /// 条件が成り立つと示せない（「不明」・D-1）。
    ConditionUnproven {
        what: String,
        got: String,
    },
    /// 値テンプレートが引数から決まらない（`Quantity(3.0)` の `L`・D-7）。
    ValueArgUndetermined {
        value: String,
        func: String,
        hint: String,
    },
    /// 長さを書いたリスト（`mut x: list[float]<|N|>`）の長さを変える操作（D-9）。
    SizedListResize {
        place: String,
        op: String,
    },
    /// 前提条件・値テンプレートに書けない式（関数の呼び出し・`Option` の値の `==` …）。
    UnsupportedCondition {
        what: String,
        why: String,
    },
    /// `<|..|>` を書けない場所（関数型の中 …）・合わない個数。
    MisplacedValueArgs {
        ty: String,
        why: String,
    },
    /// タグ（`tag Sorted by is_sorted`）を書けない場所・値としての使用・使えない述語。
    MisplacedTag {
        tag: String,
        why: String,
    },
    /// 値テンプレート・前提条件を持つ関数やクラスを、条件が消える形で使った（関数の値・`@装飾子`・オーバーロード …）。
    ConditionLost {
        func: String,
        why: String,
    },
}

impl DependentError {
    /// 種類の名前（列挙子の名前そのもの・`TypeErrorKind::name` と同じ）。
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::ConditionFalse { .. } => "ConditionFalse",
            Self::ConditionUnproven { .. } => "ConditionUnproven",
            Self::ValueArgUndetermined { .. } => "ValueArgUndetermined",
            Self::SizedListResize { .. } => "SizedListResize",
            Self::UnsupportedCondition { .. } => "UnsupportedCondition",
            Self::MisplacedValueArgs { .. } => "MisplacedValueArgs",
            Self::MisplacedTag { .. } => "MisplacedTag",
            Self::ConditionLost { .. } => "ConditionLost",
        }
    }

    /// 詳細メッセージ（ANSI の装飾つき）。
    pub(super) fn detail(&self) -> String {
        match self {
            Self::ConditionFalse { what, got } => format!("condition not satisfied: {what}, but {got}"),
            Self::ConditionUnproven { what, got } => {
                format!("cannot prove the condition: {what}, and {got}")
            }
            Self::ValueArgUndetermined { value, func, hint } => {
                format!("cannot determine the value argument {} of {} from the arguments; {hint}", hl_q(value), hl_q(func))
            }
            Self::UnsupportedCondition { what, why } => {
                format!("{} cannot be used in a precondition or a value argument: {why}", hl_q(what))
            }
            Self::MisplacedValueArgs { ty, why } => format!("value arguments `<|..|>` cannot be written on {}: {why}", hl_q(ty)),
            Self::MisplacedTag { tag, why } => format!("the tag {} cannot be used here: {why}", hl_q(tag)),
            Self::ConditionLost { func, why } => {
                format!("{} has value arguments, tags or a precondition, so it {why}", hl_q(func))
            }
            Self::SizedListResize { place, op } => {
                format!("{op} may change the length of {}, whose length is fixed by `<|..|>`", hl_q(place))
            }
        }
    }
}
