// type_check/errors/operation.rs — 値への操作: 演算・比較・添字・反復・キャスト・Python への受け渡し。

use super::{hl_bt, hl_q};
use crate::type_check::types::InferredType;

/// 値への操作: 演算・比較・添字・反復・キャスト・Python への受け渡し。[`super::TypeErrorKind::Operation`] の中身。
#[derive(Debug, Clone)]
pub enum OperationError {
    /// 互換性のない型同士の比較演算（例: `int == str`）。
    IncompatibleComparison {
        lhs: InferredType,
        rhs: InferredType,
        op: &'static str,
    },
    /// `Any` 型の値に対して演算子を適用した（明示的ダウンキャストが必要）。
    OperationOnAny {
        op: String,
    },
    /// `Union` 型の値に対して演算子を適用した（明示的ダウンキャストが必要）。
    OperationOnUnion {
        union_type: String,
        op: String,
    },
    /// `is not` 型ガードを非 Union 型に適用した（Union/Optional 型にのみ有効）。
    IsNotOnNonUnion {
        var_name: String,
        var_type: InferredType,
    },
    /// `uint` を負の定数で初期化した（`uint(-1)`・`let u: uint = -2`・`uint` の仮引数へ `-3`・open_bugs.md #62・2026-12-14 の
    /// 利用者の決定「0 未満の数での初期化を静的なエラーに」）。以前は `uint(-1)` が黙って `18446744073709551615` に折り返し、
    /// `let u: uint = -2` は負の `int` のまま入った。定数でない負の値は `uint()` が実行時の `OverflowError`。
    NegativeUInt {
        value: i64,
    },
    /// 算術・ビット演算の被演算子の型が演算できない組み合わせ（Kind 3・タスク 4.4）。
    ///
    /// ⚠ 以前は順序比較（`<` `>` `<=` `>=`）だけを検査しており、`1 + "s"` のような
    /// **最も頻出の型エラー**が実行時まで判らなかった。
    IncompatibleBinOp {
        op: String,
        left: InferredType,
        right: InferredType,
    },
    /// 複合代入 `x <op>= v` の**演算結果**が左辺の宣言型へ代入できない（D-8・タスク 5.1）。
    ///
    /// ⚠⚠ 右辺 `v` を左辺型と直接照合してはいけない。格納されるのは `v` ではなく
    /// `x <op> v` の**結果**なので、両方向にずれる:
    ///   - `mut s: str = "a"; s += "b"` は右辺も `str` で通るが、
    ///     `mut t: str = "a"; t *= 3` は右辺が `int` でも**正しい**（`str * int` は `str`）
    ///   - 逆に `__add__` が左辺と違う型を返すクラスは、右辺が正しくても**結果が壊れる**
    /// ⇒ 検査 1（Kind 3: `x <op> v` が可能か）→ 結果型 `R` → 検査 2（`R` → `typeof(x)`）。
    CompoundAssignResultMismatch {
        target: String,
        op: String,
        result: InferredType,
        expected: InferredType,
    },
    /// 添字まわりの型不一致（タスク 5.2b）。添字の型・スライス境界・添字代入の値を
    /// **1 つの種類**で表す。
    ///
    /// ⚠ `context` に「どこの型か」を入れる（index of ... ／ begin of slice ／
    /// element of ...）。地点ごとに種類を分けると、文言だけ違う枝が 3 本できて
    /// 片方だけ直す形になる。
    SubscriptTypeMismatch {
        context: String,
        expected: InferredType,
        got: InferredType,
    },
    /// 添字アクセスできない型への `obj[i]`（タスク 5.2b）。
    ///
    /// ⚠ 実測: `set` は `'set' object is not subscriptable` で**必ず**実行時エラーになる。
    /// 型検査側は `SetOf(T)` の添字に `T` を返していたので、**嘘の型**が下流へ流れていた。
    NotSubscriptable { container: InferredType },
    /// `match` の `case` パターンが subject と**決して一致しない**型（タスク 5.4）。
    ///
    /// ⚠⚠ これは「型が違う」ではなく「**アームが永久に死ぬ**」という妥当性の指摘。
    /// `UnknownGuardType` と同じ系統で、`==` の異型比較（`False` を返すのが**仕様**）とは
    /// 別物: 比較は「偽」という意味のある答えを返すが、`case` は**到達不能な分岐**になる。
    ///
    /// ⚠ 判定は `==` と同じ昇格ラティス（`uint → int → float`・`bool` は対象外）に従う。
    /// 実測: `match (a: int): case 1.0:` は**一致する**、`case True:` は一致しない。
    CasePatternNeverMatches {
        subject: InferredType,
        pattern: InferredType,
    },
    /// `case` に型を書いた（`case int:`・`case Box[int]:`）。`case` は `==` の比較なので、型の値でない対象には当たらない。型のテストは
    /// `is 型:`（open_bugs.md #155・2026-12-26 の利用者の決定）。対象の型が型の値（`type`）のときだけ書ける。
    CaseTypePattern {
        /// 書いた型の名前（型の値の変数なら `None`）。
        pattern: Option<String>,
        subject: InferredType,
    },
    /// 単項演算子の被演算子が演算できない型（タスク 7.1・検体 `O6`）。
    ///
    /// ⚠ 実測: `-` は `int` / `float` / `complex` のみ（**`bool` も不可**）、
    /// `~` は `int` のみ。`not` は何にでも使える（`eval_truthy` を通る）。
    IncompatibleUnaryOp { op: String, operand: InferredType },
    /// `new_type` の値の演算（open_bugs.md #181・利用者の決定 2026-12-26「静的なエラーにし、アップキャストを必要とさせる」）。
    ///
    /// `new_type Meter: float` の `m + 0.5`・`m < k`・`-m`。元の型 `base` の演算子は継がない（以前は実行時の `TypeError`）。
    NewTypeOperand { new_type: InferredType, op: String, base: String },
    /// 組み込み関数の呼ぶメソッドを、引数のクラスが持たない（`abs(a)` の `__abs__`・`max(a, b)` の `__lt__`・open_bugs.md #184）。
    MissingOperatorMethod { ty: InferredType, op: String, method: String },
    /// 反復できない型の `for`（タスク 7.1・検体 `K3`）。
    ///
    /// ⚠ 静的に出すのは、確実に反復できない型（`int` / `float` / `complex` / `bool` / `None` と、`__iter__` も
    /// `__getitem__` も要求しない protocol）だけ。`dict` は反復できる（キーが出る・Python と同じ）。
    /// 規則の表は `TypeChecker::check_iterable`（`infer/containers.rs`）。
    NotIterable { ty: InferredType },
    /// `=>` キャストが**成功しうる組み合わせを 1 つも持たない**（タスク 7.3・検体 `T1`）。
    CastCanNeverSucceed { from: InferredType, to: String, reason: String },
    /// `mustbe` が**成功しうる値を 1 つも持たない**（タスク 7.3・検体 `T2`）。
    MustBeCanNeverSucceed { from: InferredType, to: InferredType },
    /// 異型の等値比較（`==` / `!=` / `in`）（決定 D-15・タスク 7.6）。
    ///
    /// ⚠⚠ **タスク 4.4 では「仕様だから」と撤回した検査。** 7.6 で実測し直したところ、
    /// その仕様を主張しているのは**例題 1 ファイル**（`equality_numeric_promotion.ar`）だけで、
    /// 全比較地点 237 のうち移行が要るのは **10 箇所（4.2%）**だと判った。
    /// ⇒ コスト見積もりが過大だったので決定を覆した。
    ///
    /// ⚠ 数値族（`int`/`float`/`complex`）は相互に許す（実行時が昇格ラティスで比べるため）。
    /// ⚠ クラスは `__eq__` の**宣言された引数型**で判定する（変種 C）。
    CrossTypeEquality { op: String, left: InferredType, right: InferredType },
    /// Arrow の list / dict / set（とそれを持つ tuple）をキャストせずに Python へ渡した（pandas_import_plan.md の D-12・2-11）。
    /// コピーになるので Python の書き換えが戻らない。`=> py_list[int]` などで写す（リテラルも同じ）。
    ArrowCollectionToPython {
        /// 渡した値の型（`list[int]`）。
        got: InferredType,
        /// 写す先の型（`py_list[int]`）。
        convert_to: InferredType,
        /// どこへ渡したか（`argument 1 of np.array` など）。
        context: String,
    },
    /// `Ptr` に無いメソッド、またはその要素型ではできない操作（`Ptr[void].to_list()` / `Ptr[int32].to_bytes()`・3-3）。
    /// ⚠ アドレスを取り出す手段は無い（D-3）。
    PtrMethodUnavailable {
        /// レシーバの型（`Ptr[int32]`）。
        ptr_ty: InferredType,
        method: String,
        /// できない理由と、代わりに書けるもの。
        reason: String,
    },
}

impl OperationError {
    /// 種類の名前（列挙子の名前そのもの・`TypeErrorKind::name` と同じ）。
    pub(super) fn name(&self) -> &'static str {
        match self {
            Self::IncompatibleComparison { .. } => "IncompatibleComparison",
            Self::OperationOnAny { .. } => "OperationOnAny",
            Self::OperationOnUnion { .. } => "OperationOnUnion",
            Self::IsNotOnNonUnion { .. } => "IsNotOnNonUnion",
            Self::NegativeUInt { .. } => "NegativeUInt",
            Self::IncompatibleBinOp { .. } => "IncompatibleBinOp",
            Self::CompoundAssignResultMismatch { .. } => "CompoundAssignResultMismatch",
            Self::SubscriptTypeMismatch { .. } => "SubscriptTypeMismatch",
            Self::NotSubscriptable { .. } => "NotSubscriptable",
            Self::CasePatternNeverMatches { .. } => "CasePatternNeverMatches",
            Self::CaseTypePattern { .. } => "CaseTypePattern",
            Self::IncompatibleUnaryOp { .. } => "IncompatibleUnaryOp",
            Self::NewTypeOperand { .. } => "NewTypeOperand",
            Self::MissingOperatorMethod { .. } => "MissingOperatorMethod",
            Self::NotIterable { .. } => "NotIterable",
            Self::CastCanNeverSucceed { .. } => "CastCanNeverSucceed",
            Self::MustBeCanNeverSucceed { .. } => "MustBeCanNeverSucceed",
            Self::CrossTypeEquality { .. } => "CrossTypeEquality",
            Self::ArrowCollectionToPython { .. } => "ArrowCollectionToPython",
            Self::PtrMethodUnavailable { .. } => "PtrMethodUnavailable",
        }
    }

    /// 詳細メッセージ（ANSI の装飾つき）。
    pub(super) fn detail(&self) -> String {
        match self {
            Self::IncompatibleComparison { lhs, rhs, op } => format!(
                "cannot compare {} and {} with {}", hl_q(lhs), hl_q(rhs), hl_bt(op)
            ),
            Self::OperationOnAny { op } => format!(
                "cannot apply {} to {} — explicit downcast required", hl_bt(op), hl_q("Any")
            ),
            Self::OperationOnUnion { union_type, op } => format!(
                "cannot apply {} to {} — explicit downcast required", hl_bt(op), hl_q(union_type)
            ),
            Self::IsNotOnNonUnion { var_name, var_type } => format!(
                "{} type guard on {} requires a Union or Optional type, but got {}",
                hl_q("is not"), hl_q(var_name), hl_q(var_type)
            ),
            Self::NegativeUInt { value } => format!(
                "a {} cannot hold a negative value ({value})",
                hl_bt("uint")
            ),
            Self::IncompatibleBinOp { op, left, right } => format!(
                "unsupported operand types for {}: {} and {}",
                hl_q(op), hl_q(&left.to_string()), hl_q(&right.to_string())
            ),
            Self::CompoundAssignResultMismatch { target, op, result, expected } => format!(
                "{} on {} produces {} but {} is declared {}",
                hl_q(op), hl_q(target), hl_q(&result.to_string()),
                hl_q(target), hl_q(&expected.to_string())
            ),
            Self::SubscriptTypeMismatch { context, expected, got } => format!(
                "{} expects {} but got {}",
                context, hl_q(&expected.to_string()), hl_q(&got.to_string())
            ),
            Self::NotSubscriptable { container } => format!(
                "{} is not subscriptable",
                hl_q(&container.to_string())
            ),
            Self::CasePatternNeverMatches { subject, pattern } => format!(
                "case pattern of type {} can never match a subject of type {}; the branch is dead",
                hl_q(&pattern.to_string()), hl_q(&subject.to_string())
            ),
            Self::CaseTypePattern { pattern, subject } => {
                let hint = pattern.as_ref().map(|p| format!("; use {} to test the type", hl_bt(&format!("is {p}:")))).unwrap_or_default();
                format!(
                    "{} compares the subject with a type using {}, but the subject is {}{hint}",
                    hl_bt("case"),
                    hl_bt("=="),
                    hl_q(&subject.to_string())
                )
            }
            Self::IncompatibleUnaryOp { op, operand } => format!(
                "bad operand type for unary {}: {}",
                hl_q(op), hl_q(&operand.to_string())
            ),
            Self::NewTypeOperand { new_type, op, base } => format!(
                "{} is a new_type of {}, which does not have the operator {}; upcast the value first ({} or {})",
                hl_q(&new_type.to_string()), hl_q(base), hl_q(op), hl_bt(&format!("x => {base}")), hl_bt(&format!("let v: {base} = x"))
            ),
            Self::MissingOperatorMethod { ty, op, method } => {
                format!("{} cannot be used with {}: the class does not define {}", hl_q(&ty.to_string()), hl_bt(op), hl_bt(method))
            }
            Self::NotIterable { ty } => {
                format!("{} is not iterable", hl_q(&ty.to_string()))
            }
            Self::CastCanNeverSucceed { from, to, reason } => format!(
                "cannot cast {} to {}: {}",
                hl_q(&from.to_string()), hl_q(to), reason
            ),
            Self::MustBeCanNeverSucceed { from, to } => format!(
                "{} can never be {}; the assertion always fails",
                hl_q(&from.to_string()), hl_q(&to.to_string())
            ),
            Self::CrossTypeEquality { op, left, right } => format!(
                "{} between {} and {} can never be true",
                hl_q(op), hl_q(&left.to_string()), hl_q(&right.to_string())
            ),
            Self::ArrowCollectionToPython { got, convert_to, context } => format!(
                "{context}: an Arrow {} cannot be passed to Python as is; convert it with `=> {convert_to}` (Python works on a Python collection; changes to a copy would not come back)",
                hl_q(&got.to_string()),
            ),
            Self::PtrMethodUnavailable { ptr_ty, method, reason } => format!(
                "{} has no usable method {}: {reason}",
                hl_q(&ptr_ty.to_string()),
                hl_q(method),
            ),
        }
    }
}
