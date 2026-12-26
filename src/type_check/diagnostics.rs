// type_check/diagnostics.rs — 収集された静的型エラー・警告の保持。
//
// Phase 5A で `TypeChecker` から切り出したサブ構造体のひとつ。
// 依存グラフ上は**葉**であり、`TypeRegistry` / `CheckState` を一切参照しない。
// この性質を保つため、ここに検査ロジック（「条件を調べてエラーを積む」処理）を
// 置いてはならない。積むかどうかの判断は呼び出し側（TypeChecker）の責務。

use super::errors::{StaticTypeError, StaticTypeWarning};
use super::temp_writes::TempWrite;
use crate::token::Span;

/// trait の既定のメソッドの本体で報告した診断の印（種類の名前・位置）の集まり（open_bugs.md #33）。
#[derive(Default)]
pub(super) struct TraitBodyReported(std::collections::HashSet<(&'static str, String, usize, usize)>);

impl TraitBodyReported {
    /// 位置の無い診断は印を作れない（`None`・まとめない）。
    fn key(name: &'static str, span: Option<&Span>) -> Option<(&'static str, String, usize, usize)> {
        let s = span.filter(|s| s.line > 0)?;
        Some((name, s.file.to_string(), s.line as usize, s.col as usize))
    }
}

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
    /// その場で作った値への書き込み。エラーかどうかは、全部の検査が済んでから決まる（`temp_writes.rs`）。
    temp_writes: Vec<TempWrite>,
}

/// [`Diagnostics::mark`] の位置（エラー・警告・控えた書き込みの数）。
pub(super) type Mark = (usize, usize, usize);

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

    pub(super) fn note_temp_write(&mut self, w: TempWrite) {
        self.temp_writes.push(w);
    }

    pub(super) fn take_temp_writes(&mut self) -> Vec<TempWrite> {
        std::mem::take(&mut self.temp_writes)
    }

    /// 今の診断の数（[`Diagnostics::rollback`] で戻す位置）。
    pub(super) fn mark(&self) -> Mark {
        (self.errors.len(), self.warnings.len(), self.temp_writes.len())
    }

    /// [`Diagnostics::mark`] の後に積んだエラー。
    pub(super) fn errors_since(&self, mark: Mark) -> impl Iterator<Item = &StaticTypeError> {
        self.errors.iter().skip(mark.0)
    }

    /// [`Diagnostics::mark`] の後に積んだ診断を取り出す（[`Self::append`] で戻せる）。
    pub(super) fn split_off(&mut self, mark: Mark) -> Diagnostics {
        Diagnostics {
            errors: self.errors.split_off(mark.0),
            from_instance: self.from_instance.split_off(mark.0),
            stmt_at: self.stmt_at.split_off(mark.0),
            warnings: self.warnings.split_off(mark.1),
            temp_writes: self.temp_writes.split_off(mark.2),
        }
    }

    pub(super) fn append(&mut self, mut other: Diagnostics) {
        self.errors.append(&mut other.errors);
        self.from_instance.append(&mut other.from_instance);
        self.stmt_at.append(&mut other.stmt_at);
        self.warnings.append(&mut other.warnings);
        self.temp_writes.append(&mut other.temp_writes);
    }

    pub(super) fn is_empty(&self) -> bool {
        self.mark() == (0, 0, 0)
    }

    pub(super) fn has_errors(&self) -> bool {
        !self.errors.is_empty()
    }

    /// [`Diagnostics::mark`] の後に積んだ診断を捨てる（型だけが欲しい推論のため）。
    pub(super) fn rollback(&mut self, mark: Mark) {
        self.errors.truncate(mark.0);
        self.from_instance.truncate(mark.0);
        self.stmt_at.truncate(mark.0);
        self.warnings.truncate(mark.1);
        self.temp_writes.truncate(mark.2);
    }

    /// [`Diagnostics::mark`] の後に積んだ診断のうち、`seen`（trait の既定のメソッドの本体で報告済み）にあるものを捨てる。`add` なら、
    /// 残したものを `seen` に足す（trait の本体と、クラスへ `Trait::name` の名前で入れた写し）。
    pub(super) fn merge_trait_body(&mut self, mark: Mark, seen: &mut TraitBodyReported, add: bool) {
        let mut added = Vec::new();
        let mut i = mark.0;
        while i < self.errors.len() {
            let e = &self.errors[i];
            let key = TraitBodyReported::key(e.kind.name(), e.span.as_ref());
            if key.as_ref().is_some_and(|k| seen.0.contains(k)) {
                self.errors.remove(i);
                self.from_instance.remove(i);
                self.stmt_at.remove(i);
                continue;
            }
            added.extend(key);
            i += 1;
        }
        let mut i = mark.1;
        while i < self.warnings.len() {
            let w = &self.warnings[i];
            let key = TraitBodyReported::key(w.kind.name(), w.span.as_ref());
            if key.as_ref().is_some_and(|k| seen.0.contains(k)) {
                self.warnings.remove(i);
                continue;
            }
            added.extend(key);
            i += 1;
        }
        if add {
            seen.0.extend(added);
        }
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
