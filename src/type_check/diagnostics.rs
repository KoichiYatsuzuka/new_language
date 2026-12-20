// type_check/diagnostics.rs — 収集された静的型エラー・警告の保持。
//
// Phase 5A で `TypeChecker` から切り出したサブ構造体のひとつ。
// 依存グラフ上は**葉**であり、`TypeRegistry` / `CheckState` を一切参照しない。
// この性質を保つため、ここに検査ロジック（「条件を調べてエラーを積む」処理）を
// 置いてはならない。積むかどうかの判断は呼び出し側（TypeChecker）の責務。

use super::errors::{StaticTypeError, StaticTypeWarning};
use crate::token::Span;

/// 型検査中に収集された診断。`TypeChecker::check*` の最終段で取り出される。
#[derive(Default)]
pub(super) struct Diagnostics {
    errors: Vec<StaticTypeError>,
    /// `errors` と同じ長さ。そのエラーが**単相化した具体化の本体**で見つかったか（タスク 2-8 段階 2）。
    ///
    /// ⚠ 重複をまとめる対象はこちらが真のものだけ。テンプレートと関係の無い本物の重複
    /// （別々の箇所の同じ文面）まで消さないように。
    from_instance: Vec<bool>,
    /// `errors` と同じ長さ。そのエラーを報告したときに検査していた**文の位置**（diagnostic_position_plan.md の 2-3）。
    ///
    /// エラーの位置（`span`）は式の錨を指すので、「同じ文で同じエラーを出したか」はエラーの位置では引けない。
    /// `rollback` でエラーと一緒に捨てるので、ここに持つ。
    stmt_at: Vec<Option<Span>>,
    warnings: Vec<StaticTypeWarning>,
}

impl Diagnostics {
    /// 静的型エラーを追加する。`stmt_at` は報告したときに検査していた文の位置。
    pub(super) fn report_error(&mut self, err: StaticTypeError, from_instance: bool, stmt_at: Option<Span>) {
        self.errors.push(err);
        self.from_instance.push(from_instance);
        self.stmt_at.push(stmt_at);
    }

    /// これまでに積んだエラーと、それを報告したときの文の位置（読むだけ。重複を避ける判断は呼び出し側）。
    pub(super) fn errors_with_stmt(&self) -> impl Iterator<Item = (&StaticTypeError, Option<&Span>)> {
        self.errors.iter().zip(self.stmt_at.iter().map(Option::as_ref))
    }

    /// 静的型警告を追加する。
    pub(super) fn report_warning(&mut self, w: StaticTypeWarning) {
        self.warnings.push(w);
    }

    /// 今の診断の数（[`Diagnostics::rollback`] で戻す位置）。
    pub(super) fn mark(&self) -> (usize, usize) {
        (self.errors.len(), self.warnings.len())
    }

    /// [`Diagnostics::mark`] の後に積んだ診断を捨てる（型だけが欲しい推論のため）。
    pub(super) fn rollback(&mut self, mark: (usize, usize)) {
        self.errors.truncate(mark.0);
        self.from_instance.truncate(mark.0);
        self.stmt_at.truncate(mark.0);
        self.warnings.truncate(mark.1);
    }

    /// 収集結果を `(エラー, 警告)` として取り出す。
    pub(super) fn into_parts(self) -> (Vec<StaticTypeError>, Vec<StaticTypeWarning>) {
        (self.errors, self.warnings)
    }

    /// [`Diagnostics::into_parts`] と同じだが、エラーごとの「具体化の本体で見つかったか」も返す。
    pub(super) fn into_parts_tagged(
        self,
    ) -> (Vec<(StaticTypeError, bool)>, Vec<StaticTypeWarning>) {
        (self.errors.into_iter().zip(self.from_instance).collect(), self.warnings)
    }
}
