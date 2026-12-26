// type_check/refine/mod.rs — 制限付き依存型の検査（dependent_types_plan.md）。
//
// 型検査（`TypeChecker`）の**後に**走る別のパス。依存型の構文（値テンプレート `<|N|>`・前提条件 `{..}`・`tag`）を使うプログラムのときだけ
// 動くので、使わないコードのエラー・バイトコード・検査の時間は変わらない（目標 2・3）。
//
// - `linear`: 整数の条件の判定器（一次式・Fourier–Motzkin）。
// - `terms`: 記号の表と、記号そのものの性質（長さは 0 以上 …）。`codes`: 整数のほかの値を、整数の番号で表す。
// - `ty`: 型注釈の `<| |>` の構造。`sigs`: 関数・クラスのシグネチャの表。
// - `value` / `state`: 値ごとに分かっていることと、実行のある時点で成り立つ条件。`coded`: 値の番号と型・大域の値。
// - `decl`: 宣言に書いた条件・値テンプレートが、検査できる形か。`asked`: 条件の中の呼び出し・`in`・`is`。
// - `checked`: 条件を実行時に確かめる式と `!checked`（メタ関数の展開から呼ばれる）。
// - `flow`: 文を順に歩く（`eval`: 式・`calls`: 呼び出し・`effects`: 書き換え・`loops`: ループ）。

mod asked;
mod breaks;
mod build;
mod calls;
pub(crate) mod checked;
mod coded;
mod codes;
mod decl;
mod effects;
mod eval;
mod flow;
pub(crate) mod linear;
pub(crate) mod lower;
mod loops;
mod reach;
pub(super) use reach::each_expr;
mod shapes;
mod sigs;
mod state;
pub(crate) mod terms;
pub(crate) mod ty;
mod value;

use super::annotations::Conforming;
use super::errors::{DefinitionError, DependentError, MutabilityError, StaticTypeError, TypeErrorKind};
use super::temp_writes::TempWrite;
use super::TypeChecker;
use crate::ast::Stmt;

/// 依存型を検査する元。
pub(crate) struct Surface<'a> {
    /// 依存型の構文を消す前の構文木
    stmts: &'a [Stmt],
    tables: sigs::Tables,
    problems: Vec<flow::Problem>,
}

impl lower::Lowered {
    /// 消した後の構文木と、検査する元（`stmts` は消す前の構文木）に分ける。
    pub(crate) fn split(self, stmts: &[Stmt]) -> (Vec<Stmt>, Surface<'_>) {
        (self.core, Surface { stmts, tables: self.tables, problems: self.problems })
    }
}

/// 依存型を検査する。`tc` は、依存型の構文を消した後の構文木を検査し終えた型検査。
///
/// `Err` は、型だけを見て protocol を満たすとした組のうち、条件まで照らすと満たさないものと、その理由（`Promises::broken` に足す）。
pub(super) fn check(surface: &Surface, tc: &TypeChecker) -> Result<(Vec<StaticTypeError>, Conforming), Vec<(String, String)>> {
    let mut flow = flow::Flow::new(tc, &surface.tables, surface.stmts);
    flow.run_module(surface.stmts);
    let broken = flow.broken_promises();
    if !broken.is_empty() {
        return Err(broken);
    }
    let conforming = flow.conforming();
    let problems = surface.problems.iter().cloned().chain(flow.problems);
    Ok((problems.map(|p| StaticTypeError { kind: kind_of(p.kind), span: p.span }).collect(), conforming))
}

fn kind_of(k: flow::ProblemKind) -> TypeErrorKind {
    use flow::ProblemKind as P;
    match k {
        P::Fails { what, got } => TypeErrorKind::Dependent(DependentError::ConditionFalse { what, got }),
        P::Unproven { what, got } => TypeErrorKind::Dependent(DependentError::ConditionUnproven { what, got }),
        P::Undetermined { value, func, hint } => TypeErrorKind::Dependent(DependentError::ValueArgUndetermined { value, func, hint }),
        P::Resize { place, op } => TypeErrorKind::Dependent(DependentError::SizedListResize { place, op }),
        P::BadExpr { what, why } => TypeErrorKind::Dependent(DependentError::UnsupportedCondition { what, why }),
        P::BadPlace { ty, why } => TypeErrorKind::Dependent(DependentError::MisplacedValueArgs { ty, why }),
        P::Core(k) => *k,
        P::BadTag { tag, why } => TypeErrorKind::Dependent(DependentError::MisplacedTag { tag, why }),
        P::Lost { func, why } => TypeErrorKind::Dependent(DependentError::ConditionLost { func, why }),
    }
}

/// 値テンプレートの宣言（`ImmutablePythonObject` の `binding`）。
const VALUE_TEMPLATE: &str = "value template";

/// 書き換え `writes` のそれぞれが書き換えうる `let` の値（open_bugs.md #104）。
pub(super) fn shared_sources(tc: &TypeChecker, stmts: &[Stmt], writes: &[TempWrite]) -> Vec<Option<String>> {
    let tables = sigs::Tables::collect(stmts);
    let reach = reach::Reach::new(stmts, &tc.registry, &tables, &tc.annotations);
    let modules = reach::arrow_modules(stmts);
    let writable = |module: &str, name: &str| tc.global_writable(module, name);
    let results = reach::Results::new(&reach, &modules, &writable);
    writes.iter().map(|w| results.fixed_by(w)).collect()
}

/// 依存型のエラーを型検査のエラーに足す。型検査がもうエラーを出した行と、テンプレートの具体化ごとに同じものは除く
/// （引数の数が違う呼び出しなどは、条件を照らしても的外れになる）。
pub(crate) fn add_problems(errors: &mut Vec<StaticTypeError>, problems: Vec<StaticTypeError>) {
    let line = |e: &StaticTypeError| e.span.as_ref().map(|s| (std::sync::Arc::clone(&s.file), s.line));
    // Python のオブジェクトの値テンプレート: 型検査は消した後の `let` を見て「`mut` で宣言する」と言うので、差し替える
    let python = |e: &StaticTypeError| match &e.kind {
        TypeErrorKind::Mutability(MutabilityError::ImmutablePythonObject { name, binding }) => Some((name.clone(), *binding)),
        _ => None,
    };
    let (templates, problems): (Vec<_>, Vec<_>) = problems.into_iter().partition(|p| python(p).is_some_and(|(_, b)| b == VALUE_TEMPLATE));
    for t in templates {
        let name = |e: &StaticTypeError| python(e).map(|(n, _)| n);
        match errors.iter_mut().find(|e| line(e) == line(&t) && name(e) == name(&t)) {
            Some(e) => *e = t,
            None => errors.push(t),
        }
    }
    let (uninit, problems): (Vec<_>, Vec<_>) = problems.into_iter().partition(|p| take_uninitialized(errors, p));
    let known: std::collections::HashSet<_> = errors.iter().filter_map(line).collect();
    let mut seen = std::collections::HashSet::new();
    for p in problems {
        if line(&p).is_none_or(|l| !known.contains(&l)) && seen.insert(p.to_string()) {
            errors.push(p);
        }
    }
    errors.extend(uninit);
}

/// `p` が「`__init__` が値テンプレートを代入しない」なら、型検査が同じ `__init__` に出した `FieldsNotInitialized` からその名前を外す（外したら真）。
///
/// ⚠ 値テンプレートは構文を消した後の `let` のフィールドなので、型検査も同じことを言う。直し方まで言えるのは依存型の検査のほう。
fn take_uninitialized(errors: &mut Vec<StaticTypeError>, p: &StaticTypeError) -> bool {
    let TypeErrorKind::Dependent(DependentError::ValueArgUndetermined { value, .. }) = &p.kind else { return false };
    let line = |e: &StaticTypeError| e.span.as_ref().map(|s| (std::sync::Arc::clone(&s.file), s.line));
    for i in 0..errors.len() {
        if line(&errors[i]) != line(p) {
            continue;
        }
        let TypeErrorKind::Definition(DefinitionError::FieldsNotInitialized { fields, .. }) = &mut errors[i].kind else { continue };
        let before = fields.len();
        fields.retain(|f| f != value);
        if fields.is_empty() {
            errors.remove(i);
            return true;
        }
        return fields.len() < before;
    }
    false
}

#[cfg(test)]
mod flow_tests;
#[cfg(test)]
mod tests;
