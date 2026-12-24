// type_check/refine/sigs/values.rs — 値テンプレートの宣言（名前と型）と、それを決める式。

use std::ops::Deref;
use std::rc::Rc;

use super::super::ty::Ty;
use super::super::build::At;
use super::ParamInfo;
use crate::ast::{BinOp, CallArg, Expr, Stmt, UnaryOp};
use crate::token::Span;
use crate::type_check::types::InferredType;

/// 値テンプレート 1 つの型。
#[derive(Debug)]
pub(crate) struct ValueTy {
    /// 書いた型
    pub(crate) ann: String,
    /// 書いた型の構造（`<| |>` とタグも持つ）
    pub(crate) ty: Rc<Ty>,
    /// 型検査が見る型注釈
    pub(crate) core: String,
    /// `core` を読んだもの（名前は書いたまま）。読めない型は `None`
    pub(crate) parsed: Option<InferredType>,
    /// 型引数を含む（具体化する前のテンプレート）
    pub(crate) generic: bool,
    pub(crate) span: Span,
}

impl ValueTy {
    /// 整数か（一次式の移項ができる。ほかの型は、名前そのものを書いた所からだけ決まる）。
    pub(crate) fn is_int(&self) -> bool {
        matches!(self.parsed, Some(InferredType::Int | InferredType::UInt))
    }
}

/// 値テンプレートの宣言 `<|N: int, unit: str|>`。名前の列として読める。
#[derive(Debug, Default)]
pub(crate) struct Values {
    names: Vec<String>,
    tys: Vec<ValueTy>,
}

impl Deref for Values {
    type Target = [String];

    fn deref(&self) -> &[String] {
        &self.names
    }
}

impl Values {
    pub(super) fn push(&mut self, name: String, ty: ValueTy) {
        self.names.push(name);
        self.tys.push(ty);
    }

    pub(crate) fn ty(&self, name: &str) -> Option<&ValueTy> {
        self.names.iter().position(|n| n == name).map(|i| &self.tys[i])
    }

    pub(crate) fn with_tys(&self) -> impl Iterator<Item = (&String, &ValueTy)> {
        self.names.iter().zip(&self.tys)
    }

    /// 整数の値テンプレートか。
    pub(crate) fn is_int(&self, name: &str) -> bool {
        self.ty(name).is_some_and(ValueTy::is_int)
    }
}

/// 利用者が書いた `__init__` の `self.N = 式` のうち、呼ぶ側が計算できるもの。呼び出し `M(2, 3)` から `N` が決まる（本体の代入と合うかは
/// `flow` が照らす）。
pub(super) fn written_values(values: &Values, params: &[ParamInfo], body: &[Stmt]) -> Vec<(String, Expr)> {
    let mut local: Vec<String> = Vec::new();
    for s in body {
        crate::decl_names::each_declared_name(s, &mut |n, _, _| local.push(n.to_string()));
    }
    // `let` の仮引数と、本体の外の名前（定数・関数）
    let known = |n: &str| match params.iter().find(|p| *p.name == *n) {
        Some(p) => !p.mutable && !p.variadic,
        None => !local.iter().any(|l| l == n),
    };
    body.iter()
        .filter_map(|s| match s {
            Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. } if values.contains(attr) => {
                let to_self = matches!(object.as_ref(), Expr::Ident { name, .. } if name == "self");
                (to_self && computable(value, &known)).then(|| (attr.clone(), value.clone()))
            }
            _ => None,
        })
        .collect()
}

/// リテラル・`known` の名前とその長さ・フィールドと、その演算だけの式か（呼ぶ側が同じ値を計算できる）。
fn computable(e: &Expr, known: &dyn Fn(&str) -> bool) -> bool {
    let go = |e: &Expr| computable(e, known);
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::ImaginaryLit(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None => true,
        Expr::Ident { name, .. } => known(name),
        Expr::Attr { object, .. } => go(object),
        Expr::UnaryOp { op: UnaryOp::Neg | UnaryOp::Not, operand } => go(operand),
        Expr::BinOp { op, left, right, .. } => !matches!(op, BinOp::In | BinOp::NotIn | BinOp::RefEq) && go(left) && go(right),
        Expr::Tuple(xs) | Expr::List(xs, _) | Expr::Set(xs) => xs.iter().all(|x| !x.is_spread() && go(x.expr())),
        Expr::Call { func, args, .. } => {
            matches!((func.as_ref(), &args[..]), (Expr::Ident { name, .. }, [CallArg::Positional(x)]) if name == "len" && go(x))
        }
        _ => false,
    }
}

/// 等しいはずの 2 つ。
pub(in crate::type_check::refine) struct Same {
    /// 実行時に読める値（`len(a)`・`q.unit`）
    pub(crate) have: Expr,
    /// 書いた式
    pub(crate) want: Expr,
    /// `have` の型（クラスのモジュールでの書き方）。リストの長さは `int`
    pub(crate) ty: Option<InferredType>,
    /// `==` では中身を比べられない型か（`Union`・`Any`・自分の `__eq__` を持つクラスなど）
    pub(crate) by_content: bool,
}

impl Same {
    /// `have == want`。`want` は `Same::want` を実行時の式に直したもの。
    ///
    /// `==` で比べられない型は、容器の要素の比べ方（クラスの `__eq__` を呼ばず、`1` と `1.0` も区別して、中身を比べる）を使う:
    /// `[have] == [want]`。関数の型は仮引数の名前まで見るので、型を見ない `[have].count(want) == 1` にする。
    pub(in crate::type_check::refine) fn test(&self, at: &At, want: Expr) -> Expr {
        let have = at.copy(&self.have);
        if !self.by_content {
            return at.bin(BinOp::Eq, have, want);
        }
        let list = |e: Expr| Expr::List(vec![crate::ast::SeqEntry::Item(e)], Default::default());
        if !self.ty.as_ref().is_some_and(has_function) {
            return at.bin(BinOp::Eq, list(have), list(want));
        }
        let count = at.call(at.attr(list(have), "count"), vec![CallArg::Positional(want)]);
        at.bin(BinOp::Eq, count, Expr::Int(1))
    }
}

/// 型 `t` の値の中に、関数があるか。
fn has_function(t: &InferredType) -> bool {
    use InferredType as T;
    match t {
        T::Function { .. } => true,
        T::ListOf(e) | T::SetOf(e) | T::FrozenSetOf(e) => has_function(e),
        T::DictOf(k, v) => has_function(k) || has_function(v),
        T::Tuple(ts) | T::Union(ts) => ts.iter().any(has_function),
        _ => false,
    }
}
