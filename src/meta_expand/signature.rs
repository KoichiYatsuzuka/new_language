// meta_expand/signature.rs — `@装飾子` が置いたコードが、付けた関数・クラスの代わりになるか（open_bugs.md #72・利用者の決定 2026-12-26）。
//
//   !logged                         置いたコードに `double` の `fn` があれば、仮引数の型と戻り値の型が同じでなければならない。
//   fn double(x: int) -> int: ..    ほかの名前の宣言（`double_impl` など）はいくつ足してもよい。
//
// - 名前が残らないコード（空の `Code`・別の名前だけのコード）は、宣言を消す・改名する書き方なので調べない（使う側が静的なエラーになる）。
// - 同じ名前の `fn` を複数置いた（多重定義を足した）ときは、元と同じシグネチャのものが 1 つあればよい。
// - 展開の段階には型の表が無いので、型は注釈の形で比べる（`@` のデコレータのように、広い型の仮引数を受けることはしない）。
// - 前提条件 `{..}` は比べない（呼び出しごとに、展開した後の宣言で検査される）。

use crate::ast::{Param, Stmt};
use crate::type_check::InferredType;

/// `placed`（置いた文の列）の中の `original` と同じ名前の宣言が、`original` の代わりにならないなら、その理由。
pub(super) fn cannot_stand_for(original: &Stmt, placed: &[Stmt]) -> Option<String> {
    let name = name_of(original)?;
    let same_name: Vec<&Stmt> = placed.iter().map(undecorated).filter(|s| declares(s, name)).collect();
    if same_name.is_empty() || same_name.iter().any(|s| fits(original, s)) {
        return None;
    }
    let (was, now) = (shown(original), shown(same_name[0]));
    Some(format!("it replaces `{was}` with `{now}` (the parameter types and the return type must stay the same; use another name for a different signature)"))
}

/// 調べる宣言（関数・クラス）の名前。
fn name_of(decl: &Stmt) -> Option<&str> {
    match decl {
        Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } | Stmt::ClassDef { name, .. } => Some(name),
        _ => None,
    }
}

fn undecorated(stmt: &Stmt) -> &Stmt {
    match stmt {
        Stmt::MetaDecorated { target, .. } => undecorated(target),
        s => s,
    }
}

fn declares(stmt: &Stmt, name: &str) -> bool {
    let mut found = false;
    crate::decl_names::each_declared_name(stmt, &mut |n, _, _| found |= n == name);
    found || name_of(stmt) == Some(name)
}

fn fits(was: &Stmt, now: &Stmt) -> bool {
    match (was, now) {
        // クラスの顔ぶれ（フィールド・メソッド）を変えるのは、クラスへの装飾子の役目
        (Stmt::ClassDef { .. }, Stmt::ClassDef { .. }) => true,
        (
            Stmt::FnDef { template_params: t0, params: p0, return_type: r0, is_static: s0, is_class_method: c0, .. },
            Stmt::FnDef { template_params: t1, params: p1, return_type: r1, is_static: s1, is_class_method: c1, .. },
        ) => (s0, c0, t0.len()) == (s1, c1, t1.len()) && params_fit(p0, p1) && same_type(r0.as_deref(), r1.as_deref()),
        (
            Stmt::GenDef { template_params: t0, params: p0, yield_type: r0, .. },
            Stmt::GenDef { template_params: t1, params: p1, yield_type: r1, .. },
        ) => t0.len() == t1.len() && params_fit(p0, p1) && same_type(r0.as_deref(), r1.as_deref()),
        _ => false,
    }
}

/// `was` に渡せる引数の並びが、どれも `now` に渡せるか。
///
/// `mut` の仮引数の代わりに `let` の仮引数を置くのはよい（呼ぶ側の値を書き換えないだけ）。逆は `let` の値が書き換わる（#47 と同じ規則）。
fn params_fit(was: &[Param], now: &[Param]) -> bool {
    was.len() == now.len()
        && was.iter().zip(now).all(|(a, b)| {
            a.variadic == b.variadic
                && (a.mutable || !b.mutable)
                && (a.default.is_none() || b.default.is_some())
                && same_type(a.type_ann.as_deref(), b.type_ann.as_deref())
        })
}

fn same_type(a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) if a != b => matches!((InferredType::from_ann(a), InferredType::from_ann(b)), (Some(a), Some(b)) if a == b),
        (a, b) => a.is_some() == b.is_some(),
    }
}

/// エラーに出す宣言の頭（`fn double(x: int) -> int`）。
fn shown(decl: &Stmt) -> String {
    let head = |word: &str, name: &str, params: &[Param], result: Option<&str>| {
        let params: Vec<String> = params
            .iter()
            .map(|p| {
                let word = if p.mutable { "mut" } else { "let" };
                format!("{word} {}{}", p.name, p.type_ann.as_ref().map_or(String::new(), |t| format!(": {t}")))
            })
            .collect();
        format!("{word} {name}({}){}", params.join(", "), result.map_or(String::new(), |r| format!(" -> {r}")))
    };
    match decl {
        Stmt::FnDef { name, params, return_type, .. } => head("fn", name, params, return_type.as_deref()),
        Stmt::GenDef { name, params, yield_type, .. } => head("gen", name, params, yield_type.as_deref()),
        Stmt::ClassDef { name, .. } => format!("class {name}"),
        Stmt::Let(name, ..) => format!("let {name}"),
        Stmt::Mut(name, ..) => format!("mut {name}"),
        Stmt::Const(name, ..) => format!("const {name}"),
        _ => "a declaration of another kind".to_string(),
    }
}
