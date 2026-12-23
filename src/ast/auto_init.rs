// ast/auto_init.rs — パーサが合成した `__init__` かの判定と、その格納の読み取り。

use super::{BinOp, CallArg, Expr, Param, Stmt, UnaryOp};

/// 合成した `__init__` が、仮引数をそのまま格納した後に計算して格納するフィールド: クラスの値テンプレート `N`（`self.N = len(xs)`・
/// dependent_types_plan.md の D-7）。中で読むのは、格納し終えたフィールドだけ。
#[derive(Debug)]
pub enum InitExpr<'p> {
    Int(i64),
    /// `int` のフィールド（`self.M` か、同じ名前のフィールドへ格納した仮引数）
    Field(&'p str),
    /// `list` のフィールドの長さ
    Len(&'p str),
    Neg(Box<InitExpr<'p>>),
    /// `l + r`（真なら `l - r`）
    Sum(Box<InitExpr<'p>>, bool, Box<InitExpr<'p>>),
}

/// [`synthesized_init`] の結果: 仮引数の順に格納するフィールドと、その後に計算して格納するフィールド。
pub type SynthesizedInit<'p> = (Vec<&'p str>, Vec<(&'p str, InitExpr<'p>)>);

/// `__init__`（仮引数 `params`・本体 `body`）がパーサの合成したもの（`parser::classes::generate_auto_init_if_needed`）なら、
/// 仮引数（`self` を除く）の順に、格納するフィールドの名前（`self.f = f` の `f`）。合成したものでなければ `None`。
/// 実行時の直接格納の計画（`Interpreter::build_auto_init_plan`）と、コンパイル済みコードの直接の生成（copy_alloc_speed_plan.md
/// 7-11・`static_class_layout`）が同じ判定を使う。
/// ⚠ 合成したものに限る（native_object_access_plan.md U-4 案 1）: 利用者が書いた同じ形の `__init__` は今までどおり呼ぶ
///   （トレースバック・デバッガに出る）。目印は文の位置: 合成した文はすべて `Span::unknown()`（行 0）で、パーサが読んだ文は
///   必ず位置を持つ。トレイトのフィールドへの格納（`self::T.f = f`）を含むものは `None`。
/// 仮引数の格納に続けて、値テンプレートを計算して格納する文（`self.N = len(xs)`）があってもよい。計算の形が [`InitExpr`] に無ければ `None`。
pub fn synthesized_init<'p>(params: &'p [Param], body: &'p [Stmt]) -> Option<SynthesizedInit<'p>> {
    if !params.first().is_some_and(|p| p.name == "self") {
        return None;
    }
    let params = &params[1..];
    // 既定値を持つのは、合成したものでは隠れた引数（`N: int = 0`・`unit: str = [][0]`）だけ。省いた呼び出しは、個数が合わないので
    // 直接格納の対象外
    let hidden = |p: &Param| match &p.default {
        None | Some(Expr::Int(0)) => true,
        Some(Expr::Subscript { object, .. }) => matches!(object.as_ref(), Expr::List(xs, _) if xs.is_empty()),
        _ => false,
    };
    if params.iter().any(|p| p.variadic || !hidden(p)) || body.len() < params.len() {
        return None;
    }
    fn stored(st: &Stmt) -> Option<(&str, &Expr)> {
        let Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, span } = st else { return None };
        let self_obj = matches!(object.as_ref(), Expr::Ident { name: s, .. } if s == "self");
        (self_obj && span.line == 0).then_some((attr.as_str(), value))
    }
    fn computed<'p>(e: &'p Expr, params: &[Param]) -> Option<InitExpr<'p>> {
        let of = |name: &str, list: bool| {
            params.iter().any(|p| p.name == name && p.type_ann.as_deref().is_some_and(|t| if list { t.starts_with("list[") } else { t == "int" }))
        };
        Some(match e {
            Expr::Int(n) => InitExpr::Int(*n),
            Expr::Ident { name, .. } if of(name, false) => InitExpr::Field(name),
            Expr::Attr { object, attr, .. } if matches!(object.as_ref(), Expr::Ident { name, .. } if name == "self") => InitExpr::Field(attr),
            Expr::Call { func, args, .. } => match (func.as_ref(), args.as_slice()) {
                (Expr::Ident { name: f, .. }, [CallArg::Positional(Expr::Ident { name, .. })]) if f == "len" && of(name, true) => InitExpr::Len(name),
                _ => return None,
            },
            Expr::UnaryOp { op: UnaryOp::Neg, operand } => InitExpr::Neg(Box::new(computed(operand, params)?)),
            Expr::BinOp { op: op @ (BinOp::Add | BinOp::Sub), left, right, .. } => {
                InitExpr::Sum(Box::new(computed(left, params)?), *op == BinOp::Sub, Box::new(computed(right, params)?))
            }
            _ => return None,
        })
    }
    let (plain, rest) = body.split_at(params.len());
    let fields = plain.iter().zip(params).map(|(st, p)| {
        let (attr, value) = stored(st)?;
        (attr == p.name && matches!(value, Expr::Ident { name, .. } if *name == p.name)).then_some(p.name.as_str())
    });
    let values = rest.iter().map(|st| {
        let (attr, value) = stored(st)?;
        Some((attr, computed(value, params)?))
    });
    Some((fields.collect::<Option<_>>()?, values.collect::<Option<_>>()?))
}
