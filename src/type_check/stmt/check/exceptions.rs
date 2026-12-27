// stmt/check/exceptions.rs — 例外の文の検査: `try` / `raise`。

use super::*;
use crate::ast::ExceptHandler;

impl TypeChecker {
    /// `try` 文を検査する。捕捉した例外の名前には `except` の型を付ける。
    pub(super) fn check_try(&mut self, body: &[Stmt], handlers: &[ExceptHandler], finally_body: Option<&[Stmt]>) {
        self.push_scope();
        self.check_stmts(body);
        self.pop_scope();
        for handler in handlers {
            self.push_scope();
            if let Some(name) = &handler.name {
                // ⚠⚠ **捕捉した例外の型を付ける**（タスク 2.8）。以前は
                //    `Unresolved` で宣言していたため、`Unresolved` が
                //    `type_matches_exact` の万能受容体であることから
                //      except ValueError as e:
                //          let s: int = e.message   # str を int へ入れて通っていた
                //    のように**束縛経由の全義務が無効化**されていた。
                //    型は `exc_type` に書いてある（`None` は bare `except:`）。
                // ⚠ bare `except:` は捕捉する型が判らないので `Unresolved` のまま
                //    （取りこぼす方へ倒す）。
                // ⚠ 修飾名（`except m.Err as e:`・タスク 4-3）はモジュールの修飾名へ引き直す
                //   （`t.Tag` の注釈と同じ・10-8）。
                let exc_ty = handler
                    .exc_type
                    .as_deref()
                    .map(|t| InferredType::NamedInstance(self.registry.resolve(t).into_owned()))
                    .unwrap_or(InferredType::Unresolved);
                // Python で定義した例外（CPython のオブジェクト）を受けるなら `except E as mut e` と書く（D-11・2-10）
                if !handler.name_mut {
                    self.require_mut_for_python_object(name, "except", &exc_ty);
                }
                self.note_binding(name, &exc_ty);
                let hidden = !self.new_types_under(&exc_ty).is_empty();
                self.declare(name.clone(), exc_ty, true);
                // 捕まえた型から作った `new_type` の例外かもしれない（open_bugs.md の #91）
                if hidden {
                    self.state.set_may_be_new_type(name);
                }
            }
            // ⚠ 例外クラスでない型は**アームが永久に死ぬ**（タスク 7.1・検体 `E2`）。
            //    `name` の有無に関係なく検査する。
            if let Some(t) = handler.exc_type.as_deref() {
                self.check_except_type(t);
            }
            self.check_stmts(&handler.body);
            self.pop_scope();
        }
        if let Some(fb) = finally_body {
            self.push_scope();
            self.check_stmts(fb);
            self.pop_scope();
        }
    }

    /// `raise` の値が例外のインスタンスかを検査する。
    pub(super) fn check_raise(&mut self, exc: Option<&Expr>, span: &Span) {
        if let Some(e) = exc {
            let ty = self.infer(e);
            if !self.is_error_instance_type(&ty) {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::InvalidRaiseType { got: ty },
                    span: Some(span.clone()),
                });
            }
        }
    }
}
