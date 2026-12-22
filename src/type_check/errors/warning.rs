// type_check/errors/warning.rs — 静的型検査の警告の種類と文面。

use super::hl_q;
use crate::token::Span;

/// 静的型検査で収集される警告の種別。
#[derive(Debug, Clone)]
pub enum TypeWarningKind {
    /// 関数の戻り値型にプロトコルを使用した（使い勝手が悪いため推奨しない）。
    ProtocolReturnType {
        func_name: String,
        protocol_name: String,
    },
    /// Protocol 型変数を含む関数が部分コンパイル対象になったが、スキップされた。
    // TODO(reserved): 未発火の診断（部分コンパイルスキップ警告未配線）。実装時に allow を外す。
    #[allow(dead_code)]
    ProtocolSkippedCompile {
        func_name: String,
        protocol_name: String,
    },
    /// 交差型の構成型間に同名の同一メンバーが存在する（重複）。
    IntersectionMemberDuplicate {
        member_name: String,
        type_a: String,
        type_b: String,
    },
    /// 交差型を含む関数が部分コンパイル対象になったが、スキップされた。
    IntersectionSkippedCompile {
        func_name: String,
    },
    /// `mustbe コレクション[T]` の要素型は実行時にチェックされない。
    MustBeElemTypeUnchecked {
        guard_type: String,
        outer_type: String,
    },
    /// `mustbe function[...]->R` のシグネチャは実行時にチェックされない。
    MustBeFunctionSignatureUnchecked {
        guard_type: String,
    },
}

/// 静的型検査で収集される警告情報。
#[derive(Debug, Clone)]
pub struct StaticTypeWarning {
    pub kind: TypeWarningKind,
    pub span: Option<Span>,
}

impl StaticTypeWarning {
    pub fn detail_str(&self) -> String {
        match &self.kind {
            TypeWarningKind::ProtocolReturnType { func_name, protocol_name } => format!(
                "function {} returns protocol type {}; consider returning a concrete type instead",
                hl_q(func_name), hl_q(protocol_name)
            ),
            TypeWarningKind::ProtocolSkippedCompile { func_name, protocol_name } => format!(
                "function {} uses protocol type {} and cannot be compiled to native code",
                hl_q(func_name), hl_q(protocol_name)
            ),
            TypeWarningKind::IntersectionMemberDuplicate { member_name, type_a, type_b } => format!(
                "intersection has duplicate member {} defined in both {} and {}; only one will be used",
                hl_q(member_name), hl_q(type_a), hl_q(type_b)
            ),
            TypeWarningKind::IntersectionSkippedCompile { func_name } => format!(
                "function {} uses Intersection type and cannot be compiled to native code",
                hl_q(func_name)
            ),
            TypeWarningKind::MustBeElemTypeUnchecked { guard_type, outer_type } => format!(
                "`mustbe {}` only checks that the value is a `{}` at runtime; element type is not verified",
                hl_q(guard_type), hl_q(outer_type)
            ),
            TypeWarningKind::MustBeFunctionSignatureUnchecked { guard_type } => format!(
                "`mustbe {}` only checks that the value is callable at runtime; signature is not verified",
                hl_q(guard_type)
            ),
        }
    }
}

impl std::fmt::Display for StaticTypeWarning {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        const Y: &str = "\x1b[33m";
        const X: &str = "\x1b[0m";
        let loc = match &self.span {
            Some(span) => format!("{span}"),
            None => "\x1b[33m<unknown>\x1b[0m".to_string(),
        };
        write!(f, "{loc}: {Y}Warning{X}: {}", self.detail_str())
    }
}

impl TypeWarningKind {
    /// 種類の名前（列挙子の名前そのもの・`TypeErrorKind::name` と同じ）。
    pub fn name(&self) -> &'static str {
        match self {
            Self::ProtocolReturnType { .. } => "ProtocolReturnType",
            Self::ProtocolSkippedCompile { .. } => "ProtocolSkippedCompile",
            Self::IntersectionMemberDuplicate { .. } => "IntersectionMemberDuplicate",
            Self::IntersectionSkippedCompile { .. } => "IntersectionSkippedCompile",
            Self::MustBeElemTypeUnchecked { .. } => "MustBeElemTypeUnchecked",
            Self::MustBeFunctionSignatureUnchecked { .. } => "MustBeFunctionSignatureUnchecked",
        }
    }
}
