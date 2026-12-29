// meta_expand/split.rs — `fn` と `class` に付けた `@` を、メタ関数の装飾子と実行時の装飾子に分ける（metafn_syntax_plan.md 2-4）。
//
// 書き方はどちらも `@名前` で、名前の指すものは、そこまでの import と展開が済むまで決まらない。そこで、文を展開する直前に分ける。メタ関数のものは
// 宣言を包む [`Stmt::MetaDecorated`] に移し、実行時のものは宣言の `decorators` に残す。
//
// 上に書くのがメタ関数、下が実行時の装飾子（D-5）。メタ関数が宣言のコードを書き換え、できた関数を実行時の装飾子が包むため。

use super::{decorator_label, ordinary, Expander, Value, CHECKED, PRELUDE_NAMES};
use crate::ast::{Expr, SrcRange, Stmt};
use crate::token::{decorator_lines, Span};

/// 装飾子の名前の指すもの。
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Role {
    /// 配置メタ関数（`meta`）か、組み込みの [`CHECKED`]
    Meta,
    /// 純粋メタ関数（`pre`）
    Pre,
    /// まだ宣言していないメタ関数
    Later,
    /// ほかの全部。無い名前もここに入り、型検査が止める
    Runtime,
}

/// 装飾子の式から引数を除いた、呼び先。
pub(super) fn callee_of(deco: &Expr) -> &Expr {
    if let Expr::Call { func, .. } = deco { callee_of(func) } else { deco }
}

pub(super) fn role_of(ex: &mut Expander, deco: &Expr) -> Role {
    // `@[..]` に書けるのはメタ関数だけ
    if matches!(deco, Expr::List(..)) {
        return Role::Meta;
    }
    let callee = callee_of(deco);
    let name = if let Expr::Ident { name, .. } = callee { name.as_str() } else { "" };
    let placing = match value_of(ex, callee) {
        _ if PRELUDE_NAMES.contains(&name) => None,
        Some(Value::Function(f)) => Some(ex.is_placing(f.rc())),
        Some(Value::OverloadedFn(fns)) => Some(fns.iter().any(|f| ex.is_placing(f))),
        _ => None,
    };
    if let Some(placing) = placing {
        return if placing { Role::Meta } else { Role::Pre };
    }
    if ex.declared.contains_key(&decorator_label(callee)) {
        Role::Later
    } else if name == CHECKED && !ex.runtime_names.contains(CHECKED) {
        Role::Meta
    } else {
        Role::Runtime
    }
}

/// 名前（`deco` / `m.deco`）の、展開のときの値。
fn value_of(ex: &mut Expander, name: &Expr) -> Option<Value> {
    match name {
        Expr::Ident { name, .. } => ex.interp.vm_load_name(name),
        Expr::Attr { object, attr, .. } => match value_of(ex, object)? {
            Value::Namespace(ns) => ns.members.get(attr).cloned(),
            _ => None,
        },
        _ => None,
    }
}

/// 文 `stmt` の装飾子を分ける。装飾子の無い文と、`fn` / `class` でない宣言は、そのまま返す。
pub(super) fn split(ex: &mut Expander, stmt: Stmt) -> Result<Stmt, String> {
    let (mut metafns, mut spans, section, mut decl) = match stmt {
        Stmt::MetaDecorated { decorators, spans, target, section } => (decorators, spans, section, *target),
        other => (Vec::new(), Vec::new(), None, other),
    };
    if let Stmt::FnDef { decorators, src, .. } | Stmt::ClassDef { decorators, src, .. } = &mut decl {
        // 構文解析は、`@[..]` の行までをまとめて包む。その上に書いた実行時の装飾子
        if let Some(together) = metafns.iter().rfind(|d| matches!(d, Expr::List(..))).cloned() {
            if let Some(i) = metafns.iter().position(|d| role_of(ex, d) == Role::Runtime) {
                return Err(wrong_order(&metafns[i], &together, spans.get(i)));
            }
        }
        let at = spans_of(src.as_ref(), decorators.len());
        let count = check_order(ex, decorators, &at)?;
        metafns.extend(decorators.drain(..count));
        spans.extend(at.into_iter().take(count));
        if let Some(src) = src.as_mut().filter(|_| count > 0) {
            // 残すと、`m.code()` を置いたところで同じメタ関数がまた付く
            src.start = decorator_lines(&src.tokens, src.start)[count];
        }
    }
    // 区切りを持つ包み（`section`）は、中に装飾子が無くても外さない
    if metafns.is_empty() && section.is_none() {
        return Ok(decl);
    }
    Ok(Stmt::MetaDecorated { decorators: metafns, spans, target: Box::new(decl), section })
}

/// 並んだ装飾子のうち、上のいくつがメタ関数か。書けない並びと、まだ使えないメタ関数はエラー。
fn check_order(ex: &mut Expander, decorators: &[Expr], spans: &[Span]) -> Result<usize, String> {
    let roles: Vec<Role> = decorators.iter().map(|d| role_of(ex, d)).collect();
    let count = roles.iter().position(|r| *r == Role::Runtime).unwrap_or(roles.len());
    for (i, (deco, role)) in decorators.iter().zip(&roles).enumerate() {
        let (label, name) = (decorator_label(deco), decorator_label(callee_of(deco)));
        let why = match role {
            _ if ex.declared.get(&name) == Some(&true) => format!(
                "`@{label}` could mean two things — this file declares '{name}' both as a metafunction and as an ordinary name; rename \
                 one of them"
            ),
            Role::Pre => format!(
                "`@{label}` cannot be used as a decorator — '{name}' is a `pre` metafunction, which only returns a value; \
                 define it with `meta` and place the code with `quote`"
            ),
            Role::Later => format!("`@{label}` is used before the metafunction '{name}' is declared — write the declaration above it"),
            Role::Meta if i > count => return Err(wrong_order(&decorators[count], deco, spans.get(count))),
            Role::Meta | Role::Runtime => continue,
        };
        return Err(format!("MetaError: {why}{}", ordinary::at(spans.get(i))));
    }
    Ok(count)
}

/// 実行時の装飾子 `runtime`（位置 `span`）を、メタ関数の装飾子 `metafn` の上に書いたエラー。
fn wrong_order(runtime: &Expr, metafn: &Expr, span: Option<&Span>) -> String {
    format!(
        "MetaError: `@{}` is not a metafunction, so it cannot be written above the metafunction `@{}` — a metafunction rewrites the \
         declaration first, and a run-time decorator wraps the result; write metafunctions above run-time decorators{}",
        decorator_label(runtime),
        decorator_label(metafn),
        ordinary::at(span)
    )
}

/// `src` の始まりに並ぶ、装飾子 `count` 個の `@` の位置。
pub(super) fn spans_of(src: Option<&SrcRange>, count: usize) -> Vec<Span> {
    let Some(src) = src.filter(|_| count > 0) else { return vec![Span::unknown(); count] };
    let lines = decorator_lines(&src.tokens, src.start);
    (0..count).map(|i| src.tokens.get(lines[i]).map_or_else(Span::unknown, |t| t.span.clone())).collect()
}
