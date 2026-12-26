// nested_decorators.rs — デコレータの付いた `fn` を、定義とデコレータの呼び出しに分ける（関数やブロックの中・多重定義の組の中）。
//
// 1. 関数やブロックの中（open_bugs.md #151）
//
//   fn outer() -> int:                 fn outer() -> int:
//       @a                                 fn f$0(let x: int) -> int: ..
//       @b(1)                     →        mut f = a(b(1)(f$0))
//       fn f(let x: int) -> int: ..
//       return f(2)                        return f(2)
//
// 入れ子の関数は、VM も機械語も「定義の文が関数の値を枠に置く」形で作り、デコレータを掛ける所を持たない（以前はどちらも `outer` を作れず、
// 型検査を通ったあとで `VmForceError` になった）。最上位の `fn` は `exec_fn_def` がデコレータを掛けるので、そのままにする。
//
// - 型検査の後・名前の解決の前に 1 回だけ書き直す（`interpreter::resolver::resolve_program`・`default_fns.rs` と同じ所）。
// - 束縛は `mut`: デコレータがクラス（`@Memo`）なら名前はインスタンスで、`let` は凍結するので `__call__(mut self, ..)` を呼べない。
//   最上位の `fn`（凍結しない）と同じ。書いた名前への代入は、型検査が先に止める。
// - 評価の順は CPython と同じ: デコレータの式を上から順に評価し、下から順に掛ける。
// - `$0` は利用者の名前に使えない。関数の値の名前（`__name__`・トレースバック）は [`shown_name`]。機械語の生成が付ける番号は `$1` から
//   （`llvm_codegen/distinct_names.rs`）なので重ならない。
// - 本体から自分の名前は読めない（束縛するのは定義の後。型検査が先に「定義されていない」にする）。CPython では、デコレータを掛けた値を指す
//   外側の変数を共有して読むが、Arrow の入れ子の関数は定義した時点の値を捕まえる（name_scope_plan.md の D-1）。
// 2. 同じブロックに同じ名前の `fn` が複数ある（多重定義の組・#168・利用者の決定 2026-12-26）。最上位も書き直す
//
//   @a                                 fn f$0$0$1(let x: int) -> int: ..
//   fn f(let x: int) -> int: ..   →    mut f$0$0$1$0 = a(f$0$0$1)
//                                      fn f(let x: int) -> int:
//                                          return f$0$0$1$0(x)
//
//   それぞれにデコレータを掛けてから、元のシグネチャの関数を組に入れる。どれを呼ぶかは元の仮引数で決まる（掛けた後の型が元の代わりになり、
//   掛けた後も実引数で見分けられることは、型検査が確かめてある）。以前は、最上位では後の定義が前の定義を置き換えた。
//
// - 具体化していないテンプレートの `fn` は、デコレータがあってもそのままにする（入れ子のテンプレートは走らせられない・open_bugs.md #36）。

use std::collections::HashMap;

use crate::ast::{CallArg, Expr, Resolution, Stmt};
use crate::ast_rewrite::{self, Rewriter};
use crate::token::Span;

/// 書き直す前の名前（後ろに付けた `$番号` を外す）。
///
/// 例: `shown_name("len$1")` → `"len"`・`shown_name("f$0$2")` → `"f"`・`shown_name("x")` → `"x"`
pub(crate) fn shown_name(name: &str) -> &str {
    // trait の `class_method` を出した関数（`Named$class$mk`）は、メソッドの名前
    let name = crate::trait_class_fns::method_of(name).unwrap_or(name);
    match name.rsplit_once('$') {
        Some((base, k)) if !base.is_empty() && !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) => shown_name(base),
        _ => name,
    }
}

/// `stmts`（モジュールの最上位の文）の中の、関数・ブロックの中と多重定義の組の中の、デコレータの付いた `fn` を全部書き直す。
pub(crate) fn split(stmts: &mut Vec<Stmt>) {
    ast_rewrite::in_stmts(&mut Split::default(), stmts);
}

#[derive(Default)]
struct Split {
    /// 今いるブロック（先頭は最上位）
    blocks: Vec<Block>,
    /// 次に入るブロックが型の本体か
    next_type: bool,
    /// 次に文の前へ置く文
    put: Vec<Stmt>,
    /// 多重定義の組の中で書き直した定義の数
    overloads: usize,
}

struct Block {
    /// クラス・trait・protocol の本体か
    is_type: bool,
    /// このブロックの `fn` の名前ごとの定義の数（最初の文を歩く前に数える）
    defs: Option<HashMap<String, usize>>,
}

/// 値 `value` に、デコレータを下から順に掛ける式。
fn decorated(decorators: Vec<Expr>, value: Expr) -> Expr {
    decorators.into_iter().rev().fold(value, |value, dec| {
        let span = dec.own_span().cloned().or_else(|| crate::toplevel_code::leading_span(&dec)).unwrap_or_else(Span::unknown);
        call(dec, vec![value], span)
    })
}

/// 位置引数だけの呼び出し（型検査の後に作った式。注釈の対象外）。
fn call(func: Expr, args: Vec<Expr>, span: Span) -> Expr {
    let args = args.into_iter().map(CallArg::Positional).collect();
    Expr::Call { func: Box::new(func), args, span, cache: Default::default(), node_id: 0 }
}

impl Rewriter for Split {
    fn block_in(&mut self) {
        self.blocks.push(Block { is_type: std::mem::take(&mut self.next_type), defs: None });
    }

    fn block_out(&mut self) {
        self.blocks.pop();
    }

    fn enter_type(&mut self, _def: &Stmt) {
        self.next_type = true;
    }

    fn before_stmt(&mut self, rest: &[Stmt]) {
        let Some(block) = self.blocks.last_mut() else { return };
        if block.defs.is_none() {
            let mut defs = HashMap::new();
            for s in rest {
                if let Stmt::FnDef { name, template_params, .. } = s {
                    if template_params.is_empty() {
                        *defs.entry(name.clone()).or_default() += 1;
                    }
                }
            }
            block.defs = Some(defs);
        }
    }

    fn stmt(&mut self, stmt: &mut Stmt) {
        if let Stmt::Import { lang, body, .. } | Stmt::FromImport { lang, body, .. } = stmt {
            if crate::module_path::is_arrow_source_lang(lang) {
                split(body);
            }
            return;
        }
        let nested = self.blocks.len() > 1;
        let Some(block) = self.blocks.last().filter(|b| !b.is_type) else { return };
        let span = stmt.position().cloned().unwrap_or_else(Span::unknown);
        let Stmt::FnDef { name, template_params, decorators, params, return_type, body, .. } = stmt else { return };
        if decorators.is_empty() || !template_params.is_empty() {
            return;
        }
        if block.defs.as_ref().and_then(|d| d.get(name)).is_some_and(|n| *n > 1) {
            self.overloads += 1;
            let inner = format!("{name}$0$0${}", self.overloads);
            let value = format!("{inner}$0");
            let args = params.iter().map(|p| ident(&p.name, Span::unknown())).collect();
            let result = call(ident(&value, span.clone()), args, span.clone());
            let forward = match return_type.as_deref() {
                Some("None") => Stmt::Expr(result, span.clone()),
                _ => Stmt::Return(Some(result), span.clone()),
            };
            let decorators = std::mem::take(decorators);
            let own_body = std::mem::replace(body, vec![forward]);
            let mut def = stmt.clone();
            if let Stmt::FnDef { name, body, .. } = &mut def {
                *name = inner.clone();
                *body = own_body;
            }
            let bound = Stmt::Mut(value, None, decorated(decorators, ident(&inner, Span::unknown())), span);
            self.put = vec![def, bound];
            return;
        }
        if !nested {
            return;
        }
        let bound = name.clone();
        name.push_str("$0");
        let inner = ident(name, Span::unknown());
        let value = decorated(std::mem::take(decorators), inner);
        self.put = vec![std::mem::replace(stmt, Stmt::Mut(bound, None, value, span))];
    }

    fn before(&mut self) -> Vec<Stmt> {
        std::mem::take(&mut self.put)
    }
}

fn ident(name: &str, span: Span) -> Expr {
    Expr::Ident { name: name.to_string(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_nested_functions_are_split() {
        let source = "\
@a
fn top() -> int:
    @a
    @b(1)
    fn f() -> int:
        return 1
    return f()
class C:
    fn m(let self) -> int:
        @a
        fn h() -> int:
            return 1
        return h()
if True:
    @a
    fn g() -> int:
        return 1
";
        let tokens = crate::lexer::Lexer::new(source, "t.ar").tokenize();
        let mut stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("parse");
        split(&mut stmts);
        let is_pair = |b: &[Stmt], n: &str| {
            matches!(&b[0], Stmt::FnDef { name, decorators, .. } if *name == format!("{n}$0") && decorators.is_empty())
                && matches!(&b[1], Stmt::Mut(name, None, Expr::Call { .. }, _) if name == n)
        };
        assert!(matches!(&stmts[0], Stmt::FnDef { name, decorators, body, .. } if name == "top" && decorators.len() == 1 && is_pair(body, "f")));
        assert!(matches!(&stmts[1], Stmt::ClassDef { body, .. }
            if body.iter().any(|m| matches!(m, Stmt::FnDef { name, body, .. } if name == "m" && is_pair(body, "h")))));
        assert!(matches!(&stmts[2], Stmt::If { branches, .. } if is_pair(&branches[0].1, "g")));
    }

    #[test]
    fn overloads_are_forwarded() {
        let source = "\
@a
fn f(let x: int, let y: int = 1) -> int:
    return x
fn f(let s: str) -> None:
    pass
@a
fn g() -> int:
    return 1
";
        let tokens = crate::lexer::Lexer::new(source, "t.ar").tokenize();
        let mut stmts = crate::parser::Parser::new(tokens, None).parse_program().expect("parse");
        split(&mut stmts);
        let name = |s: &Stmt| match s {
            Stmt::FnDef { name, decorators, .. } => format!("fn {name} @{}", decorators.len()),
            Stmt::Mut(name, ..) => format!("mut {name}"),
            _ => String::new(),
        };
        let names: Vec<String> = stmts.iter().map(name).collect();
        assert_eq!(names, ["fn f$0$0$1 @0", "mut f$0$0$1$0", "fn f @0", "fn f @0", "fn g @1"]);
        assert!(matches!(&stmts[2], Stmt::FnDef { body, params, .. }
            if params.len() == 2 && matches!(&body[..], [Stmt::Return(Some(Expr::Call { args, .. }), _)] if args.len() == 2)));
    }

    #[test]
    fn numbers_are_taken_off_the_shown_name() {
        assert_eq!(shown_name("f$0"), "f");
        assert_eq!(shown_name("f$0$2"), "f");
        assert_eq!(shown_name("f$default0"), "f$default0");
        assert_eq!(shown_name("x"), "x");
    }
}
