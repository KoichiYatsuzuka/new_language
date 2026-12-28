// type_check/decorator.rs — `@` のデコレータ: 掛けた後の型が、元の宣言の型と合うか。

use crate::ast::{CallArg, Expr};
use crate::token::Span;

use super::errors::{DefinitionError, StaticTypeError, TypeErrorKind};
use super::type_utils::Site;
use super::types::InferredType;
use super::TypeChecker;

const FUNCTION: &str = "function";
const CLASS: &str = "class";

/// デコレータを付けた宣言。
pub(super) struct DecoratorTarget<'a> {
    kind: &'static str,
    name: &'a str,
    /// 宣言の値としての型
    original: InferredType,
    /// 可変長の仮引数を持つ関数か
    variadic: bool,
}

impl<'a> DecoratorTarget<'a> {
    pub(super) fn function(name: &'a str, sig: &super::types::FnSig) -> Self {
        let original = TypeChecker::fn_type_of_sig(sig, 0).unwrap_or_else(|| InferredType::Function {
            params: None,
            return_type: Box::new(sig.return_type.clone().unwrap_or(InferredType::Any)),
            mutates_immutable: None,
        });
        Self { kind: FUNCTION, name, original, variadic: sig.variadic_type.is_some() }
    }

    pub(super) fn class(name: &'a str) -> Self {
        let original = InferredType::TypeValOf(Box::new(InferredType::NamedInstance(name.to_string())));
        Self { kind: CLASS, name, original, variadic: false }
    }
}

/// デコレータを 1 つ掛けた結果。
enum Applied {
    Type(InferredType),
    /// 型が分からない（`function` / `type` とだけ書いた戻り値など）
    Unknown,
}

/// 戻り値の型を書いていない（ただの `function`）か。
fn is_open(return_type: &InferredType) -> bool {
    matches!(return_type, InferredType::Any | InferredType::Unresolved)
}

/// エラーに出すデコレータの呼び名（`@repeat(3)` なら `repeat(...)`）。
fn decorator_name(dec: &Expr) -> String {
    match dec {
        Expr::Ident { name, .. } => name.clone(),
        Expr::Call { func, .. } => format!("{}(...)", decorator_name(func)),
        Expr::Attr { object, attr, .. } => format!("{}.{attr}", decorator_name(object)),
        _ => "<expression>".to_string(),
    }
}

/// 色のエスケープ（`ESC[1;35m`）を除いた文面。
fn plain(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once("\x1b[") {
        out.push_str(before);
        rest = after.split_once('m').map_or("", |(_, r)| r);
    }
    out + rest
}

impl TypeChecker {
    /// `@` のデコレータを、下（宣言に近い方）から順に掛けた後の型を検査する。
    ///
    /// 掛けた後の型は、元の関数・クラスの型と合わなければならない（合わなければ `InvalidDecorator`・open_bugs.md #72・利用者の決定
    /// 2026-12-26）。呼び出しは元のシグネチャで検査するので、違う型の関数に差し替わると、型検査を通った後で違う型の値が出る。
    ///
    /// - 途中のデコレータは型を変えてよい。見るのは全部を掛けた後の型だけ
    /// - 結果の型が分からないデコレータ（ただの `function` / `type` を返すもの）は、型を変えないものとして扱う
    pub(super) fn check_decorators(&mut self, decorators: &[Expr], target: DecoratorTarget) {
        let DecoratorTarget { kind, name, original, variadic } = target;
        let mut current = original.clone();
        let mut changed_by: Option<&Expr> = None;
        for dec in decorators.iter().rev() {
            // 装飾子のエラーは装飾子の式を指す（diagnostic_position_plan.md の 3-4）。
            let Some(applied) = self.with_anchor_at(dec, |c| c.apply_decorator(dec, kind, name, &current)) else { return };
            match applied {
                Applied::Unknown => {}
                Applied::Type(ty) => {
                    changed_by = Some(dec);
                    current = ty;
                }
            }
        }
        let Some(dec) = changed_by else { return };
        let fits = match (&current, &original) {
            // 個数の決まった仮引数の関数は、可変長の関数の代わりにならない（関数の型は可変長の仮引数を表せない）
            (InferredType::Function { params: Some(_), .. }, _) if variadic => false,
            _ => self.types_compatible(&current, &original, Site::Other),
        };
        if !fits {
            let reason = format!(
                "decorator '{}' gives '{current}', which cannot stand for {kind} '{name}' of type '{original}'",
                decorator_name(dec)
            );
            self.with_anchor_at(dec, |c| c.report_invalid_decorator(reason));
        } else if let Some(at) = self.stmt_pos.clone() {
            self.decorated_types.push((at, current));
        }
    }

    /// 型 `current` の値にデコレータ `dec` を 1 つ掛けた結果の型。掛けられなければエラーを報告して `None`。
    fn apply_decorator(&mut self, dec: &Expr, kind: &'static str, name: &str, current: &InferredType) -> Option<Applied> {
        // デコレータの式そのもののエラーは、そのまま報告する。
        let mark = self.diags.mark();
        let dec_ty = self.infer(dec);
        if self.diags.mark().0 > mark.0 {
            return None;
        }
        match &dec_ty {
            InferredType::Unresolved if !matches!(dec, Expr::Ident { .. }) => return Some(Applied::Unknown),
            // ただの `function` を返すファクトリ（`@repeat(3)`）
            InferredType::Function { params: None, return_type, .. } if is_open(return_type) => return Some(Applied::Unknown),
            _ => {}
        }
        // `dec(値)` の呼び出しとして推論する（多重定義・クラス・`__call__` を持つインスタンスも、ふつうの呼び出しと同じ規則になる）。
        const VALUE: &str = "$decorated";
        self.push_scope();
        self.declare(VALUE.to_string(), current.clone(), true);
        let call = Expr::Call {
            func: Box::new(dec.clone()),
            args: vec![CallArg::Positional(Expr::Ident {
                name: VALUE.to_string(),
                node_id: 0,
                konst: Default::default(),
                res: crate::ast::Resolution::Unresolved,
                span: Span::unknown(),
            })],
            span: dec.anchor_span().cloned().unwrap_or_else(Span::unknown),
            cache: Default::default(),
            node_id: 0,
        };
        let mark = self.diags.mark();
        let result = self.infer(&call);
        self.pop_scope();
        let problem = self.diags.errors_since(mark).next().map(|e| plain(&e.detail_str()));
        self.diags.rollback(mark);
        if let Some(problem) = problem {
            self.report_invalid_decorator(format!("decorator '{}' cannot be applied to {kind} '{name}': {problem}", decorator_name(dec)));
            return None;
        }
        // `@Memo`（クラス）・`__call__` を持つインスタンスを返すデコレータ: 呼ぶと `__call__` が走る。
        let called = match &result {
            InferredType::NamedInstance(c) if kind == FUNCTION => match self.registry.class_methods(c).and_then(|m| m.get("__call__")) {
                Some(sigs) if sigs.len() == 1 => Self::fn_type_of_sig(&sigs[0], 1),
                _ => None,
            },
            _ => None,
        };
        match called.unwrap_or(result) {
            InferredType::Unresolved => Some(Applied::Unknown),
            InferredType::Function { params: None, return_type, .. }
                if kind == FUNCTION && is_open(&return_type) =>
            {
                Some(Applied::Unknown)
            }
            InferredType::TypeVal if kind == CLASS => Some(Applied::Unknown),
            ty => Some(Applied::Type(ty)),
        }
    }

    fn report_invalid_decorator(&mut self, reason: String) {
        self.report_error(StaticTypeError {
            kind: TypeErrorKind::Definition(DefinitionError::InvalidDecorator { reason }),
            span: None,
        });
    }

    /// 型ガード式の右辺に書かれた型名文字列を [`InferredType`] に変換する。
    pub(super) fn type_from_guard_name(name: &str) -> InferredType {
        match name {
            "int" => InferredType::Int,
            "float" => InferredType::Float,
            "str" => InferredType::Str,
            "bytes" => InferredType::Bytes,
            // 要素型を問わない `x is Ptr`（`Ptr[T]` は下の `[` のアーム・3-3）
            "Ptr" => InferredType::Ptr(Box::new(super::types::PtrElem::Unknown)),
            "bool" => InferredType::Bool,
            "None" => InferredType::None,
            "Undefined" => InferredType::Undefined,
            // テンプレートの具体化（`is Stack[int]`・フェーズ10 10-10）は注釈と同じ型にする。
            // 名前のまま `NamedInstance("Stack[int]")` にすると、`Stack[int](..)` の値の型
            // （`GenericInstance`）と別物になり、絞り込んだ先でメンバーが引けない。
            other if other.contains('[') => {
                InferredType::from_ann(other).unwrap_or_else(|| InferredType::NamedInstance(other.to_string()))
            }
            // 型の値と、展開のときの値（`Code`・`meta_*`・metafn_env_plan.md 2-5）も注釈と同じ型にする
            "type" | "Code" => InferredType::from_ann(name).expect("a built-in type"),
            other => match super::types::MetaKind::from_name(other) {
                Some(kind) => InferredType::Meta(kind),
                None => InferredType::NamedInstance(other.to_string()),
            },
        }
    }
}
