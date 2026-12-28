// llvm_codegen/call_args.rs — 名前つき引数・既定値を省いた呼び出しを、位置引数の呼び出しに直す（speed_plan.md 2-12）。
//
// 呼び先が静的に 1 つに決まる呼び出し（モジュールの最上位の関数・クラスの分かったメソッド）だけを、宣言の順の位置引数にそろえる。
// そろえた後は今までの直接呼び出し（`@X_impl`）に載る。以前は、既定値を省いた呼び出しは名前で引いて VM で走らせ、名前つき引数を
// 書いた関数は丸ごとコンパイルの対象外だった。
//
// - 評価の順を変えない: 書かれた引数の順が宣言の順と違うときは、並べ替えても観測できない引数（リテラル・名前・その演算）だけ
// - 省いた引数は、既定値が定数（数・文字列・真偽値・`None`・`const` の読み）のときだけ埋める。ほかの既定値（関数の呼び出し・大域の
//   読み・リスト）は、呼び出しのたびに関数の大域で評価する決まりなので、今までの束縛に任せる
// - 可変長・展開（`*xs`）・多重定義・デコレータつき・テンプレートは対象外。そろえられない呼び出しは `forms.rs` が書いたままの形で
//   コールバックへ渡す（full_compile_plan.md 5-6）

use super::*;
use crate::ast::{CallArg, Expr, Param, Stmt};

/// 名前つき引数・既定値をそろえられる、モジュールの最上位の関数の仮引数（名前 → 仮引数）。
pub(super) fn plain_functions(stmts: &[Stmt]) -> HashMap<String, &[Param]> {
    let mut count: HashMap<String, usize> = HashMap::new();
    for s in stmts {
        crate::decl_names::each_declared_name(s, &mut |n, _, _| *count.entry(n.to_string()).or_default() += 1);
    }
    let mut out = HashMap::new();
    for s in stmts {
        if let Stmt::FnDef { name, template_params, params, is_abstract, decorators, .. } = s {
            if template_params.is_empty() && !is_abstract && decorators.is_empty() && count.get(name.as_str()) == Some(&1) {
                out.insert(name.clone(), params.as_slice());
            }
        }
    }
    out
}

/// クラスのメソッドの仮引数（記号 → `self` を除いた仮引数）。多重定義・static・デコレータつきは入れない。
pub(super) fn plain_methods(stmts: &[Stmt]) -> HashMap<String, &[Param]> {
    let mut out = HashMap::new();
    for s in stmts {
        let Stmt::ClassDef { name: class, body, template_params, .. } = s else { continue };
        if !template_params.is_empty() {
            continue;
        }
        let overloads = overloaded_names(body);
        for m in body {
            if let Stmt::FnDef { name, template_params, params, is_abstract, is_static, is_class_method, decorators, .. } = m {
                let plain = template_params.is_empty() && !is_abstract && !is_static && !is_class_method && decorators.is_empty();
                if plain && !overloads.contains(name.as_str()) && params.first().is_some_and(|p| p.name == "self") {
                    out.insert(method_symbol(class, name), &params[1..]);
                }
            }
        }
    }
    out
}

/// 呼び出しの引数を、宣言 `params` の順の位置引数にそろえる。そろえる必要が無い（位置引数だけで個数が合う）・そろえられないなら
/// `None`。
pub(super) fn positional_args(params: &[Param], args: &[CallArg]) -> Option<Vec<CallArg>> {
    positional_args_with(params, args, constant_default)
}

/// [`positional_args`] の、省いた引数へ写してよい既定値を `fills` が決める版。
pub(super) fn positional_args_with(params: &[Param], args: &[CallArg], fills: impl Fn(&Expr) -> bool) -> Option<Vec<CallArg>> {
    if params.iter().any(|p| p.variadic) || (args.len() == params.len() && args.iter().all(is_positional)) {
        return None;
    }
    // 仮引数の番号 → 書かれた引数
    let mut given: Vec<Option<&Expr>> = vec![None; params.len()];
    let mut order: Vec<usize> = Vec::with_capacity(args.len());
    for (i, a) in args.iter().enumerate() {
        let (at, e) = match a {
            CallArg::Positional(e) => (i, e),
            CallArg::Keyword { name, value } => (params.iter().position(|p| distinct_names::shown_name(&p.name) == name)?, value),
            CallArg::Variadic(_) | CallArg::Spread(_) | CallArg::KwSpread(_) | CallArg::VariadicSpread(_) => return None,
        };
        let slot = given.get_mut(at)?;
        if slot.is_some() {
            return None;
        }
        *slot = Some(e);
        order.push(at);
    }
    let in_order = order.windows(2).all(|w| w[0] < w[1]);
    if !in_order && !args.iter().all(|a| order_free(a.expr())) {
        return None;
    }
    given
        .into_iter()
        .zip(params)
        .map(|(g, p)| match (g, &p.default) {
            (Some(e), _) => Some(CallArg::Positional(e.clone())),
            (None, Some(d)) if fills(d) => Some(CallArg::Positional(d.clone())),
            _ => None,
        })
        .collect()
}

fn is_positional(a: &CallArg) -> bool {
    matches!(a, CallArg::Positional(_))
}

/// 評価の順を入れ替えても観測できない式: リテラル・名前・その演算（名前の値どうしの演算は、演算子のメソッドを持つ値なら何かを
/// 起こしうるので、数のリテラルとの単項だけ）。
fn order_free(e: &Expr) -> bool {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::Str(_) | Expr::None | Expr::Ident { .. } => true,
        Expr::UnaryOp { operand, .. } => matches!(**operand, Expr::Int(_) | Expr::Float(_)),
        _ => false,
    }
}

/// 呼び出しの箇所で評価しても同じ値になる既定値。
fn constant_default(e: &Expr) -> bool {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::Str(_) | Expr::None => true,
        Expr::Ident { konst, .. } => konst.get().is_some(),
        Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand } => matches!(**operand, Expr::Int(_) | Expr::Float(_)),
        _ => false,
    }
}

impl<'a> GenCtx<'a> {
    /// `func(args)` を位置引数の呼び出しに直せるなら、直した引数（[`positional_args`]）。
    pub(super) fn normalized_args(&self, func: &Expr, args: &[CallArg]) -> Option<Vec<CallArg>> {
        let params = match func {
            Expr::Ident { name, .. } if !self.is_local(name) => *self.plain_fns.get(name)?,
            Expr::Attr { object, attr, .. } => {
                if let Some((_, f)) = class_fns::class_fn(&self.globals.class_fns, func, |c| self.is_local(c)) {
                    return positional_args(&f.params, args);
                }
                // 名前つきの引数のあるメソッドの呼び出しは適格でないので、ここで足すのは後ろの既定値だけ。名前による呼び出し
                // （ガードが外れた・コンパイルしていないメソッド）には足した分を渡さない（`CallSite::written`）
                let r = self.receiver_class(object)?;
                *self.plain_methods.get(&method_symbol(&r.class, attr))?
            }
            _ => return None,
        };
        positional_args(params, args)
    }
}
