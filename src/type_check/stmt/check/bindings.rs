// stmt/check/bindings.rs — 変数の束縛の検査: 変数宣言・組の分解・Python のオブジェクトの `mut`。

use super::*;
use crate::ast::{BinOp, ConstLit, UnaryOp};

/// `const` の右辺が数・真偽値のリテラルか、それだけの式（単項の `-`・`+` `-` `*` `/`・前の `const` の読み）なら、その値
/// （speed_plan.md 2-14）。計算は実行時（`apply_binop`）と同じ。あふれ・0 での割り算は値にしない（実行時に任せる）。
/// ⚠ 右辺を推論した後に呼ぶ（前の `const` の読みの値は、推論が読みのノードに書く）。
pub(crate) fn const_lit(e: &Expr) -> Option<ConstLit> {
    use ConstLit::{Bool, Float, Int};
    match e {
        Expr::Int(n) => Some(Int(*n)),
        Expr::Float(f) => Some(Float(*f)),
        Expr::Bool(b) => Some(Bool(*b)),
        Expr::Ident { konst, .. } => konst.get(),
        Expr::UnaryOp { op: UnaryOp::Neg, operand } => match const_lit(operand)? {
            Int(n) => n.checked_neg().map(Int),
            Float(f) => Some(Float(-f)),
            Bool(_) => None,
        },
        Expr::BinOp { op, left, right, .. } => {
            let as_f64 = |l: ConstLit| match l {
                Int(n) => Some(n as f64),
                Float(f) => Some(f),
                Bool(_) => None,
            };
            match (const_lit(left)?, const_lit(right)?) {
                (Int(a), Int(b)) => match op {
                    BinOp::Add => a.checked_add(b).map(Int),
                    BinOp::Sub => a.checked_sub(b).map(Int),
                    BinOp::Mul => a.checked_mul(b).map(Int),
                    BinOp::Div if b != 0 => Some(Float(a as f64 / b as f64)),
                    _ => None,
                },
                (a, b) => {
                    let (a, b) = (as_f64(a)?, as_f64(b)?);
                    match op {
                        BinOp::Add => Some(Float(a + b)),
                        BinOp::Sub => Some(Float(a - b)),
                        BinOp::Mul => Some(Float(a * b)),
                        BinOp::Div if b != 0.0 => Some(Float(a / b)),
                        _ => None,
                    }
                }
            }
        }
        _ => None,
    }
}

impl TypeChecker {
    /// タプル分割束縛 `let a, b = expr` を型検査する。
    pub(super) fn check_let_tuple(&mut self, targets: &[TupleTarget], value: &Expr, span: &Span) {
        let rhs_ty = self.infer(value);

        for target in targets.iter() {
            if let TupleTarget::Bare(name) = target {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::TupleUnpackMissingQualifier { name: name.clone() },
                    span: Some(span.clone()),
                });
            }
        }

        if let InferredType::Tuple(ref elem_types) = rhs_ty {
            let has_wildcard = targets.iter().any(|t| matches!(t, TupleTarget::Wildcard));
            let named = targets
                .iter()
                .filter(|t| !matches!(t, TupleTarget::Wildcard))
                .count();
            let tlen = elem_types.len();
            let bad = if has_wildcard { named > tlen } else { named != tlen };
            if bad {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::TupleUnpackArityMismatch {
                        tuple_len: tlen,
                        target_count: named,
                        has_wildcard,
                    },
                    span: Some(span.clone()),
                });
            }
        }

        let elem_types = if let InferredType::Tuple(ref v) = rhs_ty {
            v.clone()
        } else {
            vec![]
        };
        for (i, target) in targets.iter().enumerate() {
            let ty = elem_types.get(i).cloned().unwrap_or(InferredType::Any);
            let (name, mutable) = match target {
                TupleTarget::Let(name) | TupleTarget::Bare(name) => (name, false),
                TupleTarget::Mut(name) => (name, true),
                TupleTarget::Wildcard => continue,
            };
            if name != "_" && self.already_declared(name) {
                self.report_error(StaticTypeError {
                    kind: TypeErrorKind::VariableRedeclaration { name: name.clone() },
                    span: Some(span.clone()),
                });
            }
            if !mutable {
                self.require_mut_for_python_object(name, "let", &ty);
            }
            self.note_binding(name, &ty);
            self.declare(name.clone(), ty, mutable);
        }
    }

    /// `let` / `const` / `mut` 宣言の共通処理。`mutable` だけが3者で異なる。
    pub(super) fn check_var_decl(
        &mut self,
        name: &str,
        type_ann: Option<&str>,
        expr: &Expr,
        stmt: &Stmt,
        mutable: bool,
    ) {
        let rhs_ty = self.infer(expr);
        // 値のエラーは**右辺**を指す（diagnostic_position_plan.md の 3-3）。錨が無ければ文の位置。
        if rhs_ty == InferredType::Undefined {
            self.report_error_at(expr, StaticTypeError {
                kind: TypeErrorKind::AssignUndefined,
                span: None,
            });
        }
        // ⚠⚠ `Code` の持ち出し禁止（設計書 §1.2 / タスク 1-5）。
        //   ⚠ **メタ関数の中かどうかを見る必要はない。** `check_stmt` の `MetaFnDef` は
        //     本体へ降りない（本体は展開時に走るので通常の型検査の対象外）ので、
        //     ここで `Code` が見えたということ自体が「外へ出た」ことを意味する。
        //   ⚠ 本体を検査するようにしたら**ここに深さの条件を足すこと**。
        if rhs_ty == InferredType::Code {
            self.report_error_at(expr, StaticTypeError {
                kind: TypeErrorKind::CodeEscapesMetafunction { name: name.to_string() },
                span: None,
            });
        }
        if name != "_" && self.already_declared(name) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::VariableRedeclaration { name: name.to_string() },
                span: None,
            });
        }
        // 注釈なしで受けた変数も、値は元のクラスから作った `new_type` かもしれない（open_bugs.md の #91）
        let hidden = type_ann.is_none() && matches!(rhs_ty, InferredType::NamedInstance(_) | InferredType::GenericInstance { .. }) && self.hides_new_type(expr);
        let ty = self.resolve_declared_type(type_ann, rhs_ty, name, stmt, expr);
        if !mutable {
            let binding = if matches!(stmt, Stmt::Const(..)) { "const" } else { "let" };
            self.require_mut_for_python_object(name, binding, &ty);
        }
        self.note_binding(name, &ty);
        // モジュールの最上位の `const` の数・真偽値（speed_plan.md 2-14）。宣言した型と値の型が同じときだけ
        let konst = (matches!(stmt, Stmt::Const(..)) && self.state.scope_depth() == 0 && !self.state.in_deferred_body())
            .then(|| const_lit(expr))
            .flatten()
            .filter(|lit| {
                matches!(
                    (lit, &ty),
                    (ConstLit::Int(_), InferredType::Int)
                        | (ConstLit::Float(_), InferredType::Float)
                        | (ConstLit::Bool(_), InferredType::Bool)
                )
            });
        let origins = self.origins_of(name, expr, &ty);
        self.declare(name.to_string(), ty, mutable);
        self.state.add_origins(name, origins);
        if hidden {
            self.state.set_may_be_new_type(name);
        }
        if let Some(lit) = konst {
            self.state.set_konst(name, lit);
        }
    }

    /// Python のオブジェクトを持ちうる型か（pandas_import_plan.md の D-3・1-2）。コンテナの要素も見る（`list[pd.DataFrame]`）。
    ///
    /// ⚠ 静的に分かるのは、CPython で実行するモジュールのクラスのインスタンスだけ。Python の関数を値として読んだもの
    ///   （型は関数）や `Any` の値は、実行時の検査（`Interpreter::bind_copy_held` / 引数の束縛）が止める。
    pub(crate) fn holds_cpython_object(&self, ty: &InferredType) -> bool {
        match ty {
            InferredType::NamedInstance(n) => self.registry.is_cpython_class(n),
            InferredType::GenericInstance { name, args } => {
                self.registry.is_cpython_class(name) || args.iter().any(|a| self.holds_cpython_object(a))
            }
            InferredType::ListOf(e)
            | InferredType::FixedListOf(e)
            | InferredType::ListLikeOf(e)
            | InferredType::SetOf(e)
            | InferredType::FrozenSetOf(e)
            | InferredType::IteratorOf(e) => self.holds_cpython_object(e),
            InferredType::DictOf(k, v) => self.holds_cpython_object(k) || self.holds_cpython_object(v),
            // 中身が CPython のオブジェクト（D-12・2-7）
            InferredType::PyList(_) | InferredType::PyDict(..) | InferredType::PySet(_) => true,
            InferredType::Tuple(items) | InferredType::Union(items) => {
                items.iter().any(|t| self.holds_cpython_object(t))
            }
            _ => false,
        }
    }

    /// 不変の束縛（`binding`）が Python のオブジェクトを受けるならエラー（D-3・1-2）。
    pub(crate) fn require_mut_for_python_object(&mut self, name: &str, binding: &'static str, ty: &InferredType) {
        if self.holds_cpython_object(ty) {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Mutability(MutabilityError::ImmutablePythonObject { name: name.to_string(), binding }),
                span: None,
            });
        }
    }

    /// `static mut x = v` を書ける場所か（関数の本体の直下とクラスの本体だけ）。値と注釈は [`Self::check_var_decl`]（open_bugs.md の #57）。
    pub(super) fn check_static_place(&mut self, name: &str, span: &Span) {
        // 関数の外の `static mut` はエラー（open_bugs.md #49・以前は実行時の `VmForceError`）。クラスの本体は書ける。
        if !self.state.in_deferred_body() && !self.state.in_class_body() {
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Definition(DefinitionError::StaticOutsideFunction { name: name.to_string() }),
                span: Some(span.clone()),
            });
        } else if self.state.in_deferred_body() && !self.state.in_fn_body_top() && !self.state.in_class_body() {
            // 本体の入れ子のブロックの `static mut` はエラー（open_bugs.md #59・本体の直下にしか書けない）
            self.report_error(StaticTypeError {
                kind: TypeErrorKind::Definition(DefinitionError::StaticInNestedBlock { name: name.to_string() }),
                span: Some(span.clone()),
            });
        }
    }
}

#[cfg(test)]
#[path = "bindings/tests.rs"]
mod tests;
