// llvm_codegen/overloads.rs — オーバーロード（同じ名前の `fn` が 2 つ以上）の呼び出しのうち、引数の静的な型で 1 つに決まるものを、その定義の
// 記号で直接呼ぶ（open_bugs.md の #3・2026-12-23）。
//
// 記号は定義ごとに別（[`super::detached_symbol`]・full_compile_plan.md 5-6）。どの定義を呼ぶか:
// - 生成コードの中の呼び出しで、引数の静的な型がどれも 1 つの定義の仮引数の型そのものなら、その定義を直接呼ぶ（[`GenCtx::static_overload`]）
// - ほかは、インタープリターが実行時の値で選び（`Interpreter::dispatch_overload_evaled`）、選んだ関数の値（`FnValue::native`）を呼ぶ

use std::collections::HashMap;

use super::{detached_symbol, ident_name, method_symbol, GenCtx};
use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::type_check::InferredType;

/// 記号 `sym` から、[`detached_symbol`] の番号を除いた元の記号（番号が無ければそのまま）。後ろに変種のフラグ（`$len` など）が続くときは、
/// それを除いてから渡すこと。
///
/// 例: `base_symbol("Box____init__$d1")` は `"Box____init__"`、`base_symbol("Box__area")` は `"Box__area"`
pub(super) fn base_symbol(sym: &str) -> &str {
    match sym.rsplit_once("$d") {
        Some((base, nth)) if !nth.is_empty() && nth.bytes().all(|b| b.is_ascii_digit()) => base,
        _ => sym,
    }
}

/// オーバーロードの定義 1 つ。
struct OverloadDef<'a> {
    symbol: String,
    /// `self` を除いた仮引数。
    params: &'a [Param],
    /// `mut self` のメソッドか（自由関数・`let self` は偽）。
    self_mut: bool,
}

/// モジュールの、直接呼びうるオーバーロード: 元の記号（`C__m` / `f`）→ 定義（書いた順）。
#[derive(Default)]
pub(super) struct OverloadTable<'a>(HashMap<String, Vec<OverloadDef<'a>>>);

impl<'a> OverloadTable<'a> {
    pub(super) fn new(stmts: &'a [Stmt]) -> OverloadTable<'a> {
        let mut table = OverloadTable::default();
        table.add(stmts, None);
        for s in stmts {
            if let Stmt::ClassDef { name, body, template_params, .. } = s {
                if template_params.is_empty() {
                    table.add(body, Some(name));
                }
            }
        }
        table
    }

    /// 本体 `body`（クラス `class` か、`None` なら最上位）のオーバーロードを足す。
    ///
    /// 載せるのは、同じ名前の定義が全部 `fn` で、テンプレート・抽象でなく、デコレータと可変長の仮引数が無く、メソッドなら `self` を取る名前だけ
    /// （ほかは関数の値を通して呼ぶ）。
    fn add(&mut self, body: &'a [Stmt], class: Option<&str>) {
        let mut by_name: HashMap<&str, Vec<&'a Stmt>> = HashMap::new();
        for s in body {
            if let Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } = s {
                by_name.entry(name).or_default().push(s);
            }
        }
        for (name, defs) in by_name {
            if defs.len() < 2 {
                continue;
            }
            let base = class.map_or_else(|| name.to_string(), |c| method_symbol(c, name));
            let found: Option<Vec<OverloadDef>> = defs
                .iter()
                .enumerate()
                .map(|(i, s)| {
                    let Stmt::FnDef { params, template_params, is_abstract, decorators, is_static, is_class_method, .. } = s else { return None };
                    let plain = template_params.is_empty()
                        && !is_abstract
                        && decorators.is_empty()
                        && !is_static
                        && !is_class_method
                        && params.iter().all(|p| !p.variadic);
                    let (this, rest) = match (class, params.split_first()) {
                        (None, _) => (None, params.as_slice()),
                        (Some(_), Some((p, rest))) if p.name == "self" => (Some(p), rest),
                        _ => return None,
                    };
                    plain.then(|| OverloadDef { symbol: detached_symbol(&base, i), params: rest, self_mut: this.is_some_and(|p| p.mutable) })
                })
                .collect();
            if let Some(found) = found {
                self.0.insert(base, found);
            }
        }
    }

    /// 元の記号 `base` の呼び出しが直接呼びうる記号（オーバーロードなら全部の定義・ほかは `base` だけ）。
    pub(super) fn symbols_of(&self, base: String) -> Vec<String> {
        match self.0.get(&base) {
            Some(defs) => defs.iter().map(|d| d.symbol.clone()).collect(),
            None => vec![base],
        }
    }
}

impl<'a> GenCtx<'a> {
    /// `base`（`C__m` / `f`）のオーバーロードを位置引数 `args` で呼ぶとき、静的に 1 つに決まる定義の記号。オーバーロードでない・決まらない
    /// なら `None`（名前で呼び、実行時の値で選ぶ）。
    ///
    /// 決まるのは、どの引数の静的な型も仮引数の注釈そのもので、引数の数も同じ定義があるとき。1 つの値が 2 つの候補に合う組は型検査がエラーに
    /// する（`OverloadNotDistinguishable`）ので、実行時の選び方（値の型と照らす）も同じ定義になる。
    /// ⚠ `mut self` と `let self` の定義が混ざる名前は決めない: 不変のレシーバでは、実行時は `mut self` の定義を候補から外す。
    ///
    /// 例: `fn top(let a: int)` と `fn top(let a: float)` があるとき、`top(i)`（`i: int`）は `"top$d0"`
    pub(super) fn static_overload(&self, base: &str, args: &[CallArg]) -> Option<String> {
        let defs = self.overloads.0.get(base)?;
        if defs.iter().any(|d| d.self_mut != defs[0].self_mut) {
            return None;
        }
        let types = args
            .iter()
            .map(|a| match a {
                CallArg::Positional(e) => self.exact_type_name(e),
                _ => None,
            })
            .collect::<Option<Vec<String>>>()?;
        let exact = |d: &&OverloadDef| {
            d.params.len() == types.len()
                && d.params.iter().zip(&types).all(|(p, t)| !p.variadic && p.type_ann.as_deref().is_some_and(|ann| ann.trim() == t))
        };
        let mut found = defs.iter().filter(exact);
        let chosen = found.next()?;
        found.next().is_none().then(|| chosen.symbol.clone())
    }

    /// 自由関数の呼び出し `func(args)` が静的に 1 つに決まるオーバーロードなら、その定義を呼ぶ名前の式。
    pub(super) fn static_overload_fn(&self, func: &Expr, args: &[CallArg]) -> Option<Expr> {
        let name = ident_name(func).filter(|n| !self.locals.contains_key(*n))?;
        self.static_overload(name, args).map(|s| super::lift::capture_ident(&s))
    }

    /// 式 `e` の静的な型の名前（数・文字列・真偽のリテラルは型検査の注釈を持たない）。分からない・`Any` なら `None`。
    fn exact_type_name(&self, e: &Expr) -> Option<String> {
        match e {
            Expr::Int(_) => Some("int".to_string()),
            Expr::Float(_) => Some("float".to_string()),
            Expr::Str(_) => Some("str".to_string()),
            Expr::Bool(_) => Some("bool".to_string()),
            _ => match self.static_type(e)? {
                InferredType::Any | InferredType::Unresolved => None,
                t => Some(t.to_string()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn symbols_round_trip_to_the_base() {
        assert_eq!(base_symbol(&detached_symbol("Box____init__", 1)), "Box____init__");
        assert_eq!(base_symbol("Box__area"), "Box__area");
        assert_eq!(base_symbol("Box__$dx"), "Box__$dx");
    }

    /// 番号は同じ名前の定義の書いた順。直接呼べない定義（`gen`）が混ざる名前は載せない。
    #[test]
    fn overloads_are_numbered_in_order() {
        let src = "\
fn f(let x: int) -> int:
    return x

fn g() -> int:
    return 1

fn f(let x: str) -> str:
    return x

fn h(let x: int) -> int:
    return x

gen h(let x: str) -> str:
    yield x
";
        let stmts = crate::parser::Parser::new(crate::lexer::Lexer::new(src, "").tokenize(), None).parse_program().expect("parse error");
        let table = OverloadTable::new(&stmts);
        assert_eq!(table.symbols_of("f".to_string()), ["f$d0", "f$d1"]);
        assert_eq!(table.symbols_of("g".to_string()), ["g"]);
        assert_eq!(table.symbols_of("h".to_string()), ["h"]);
    }
}
