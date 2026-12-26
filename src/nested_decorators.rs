// nested_decorators.rs — 関数やブロックの中の、デコレータの付いた `fn` を、定義とデコレータの呼び出しに分ける（open_bugs.md #151）。
//
//   fn outer() -> int:                 fn outer() -> int:
//       @a                                 fn f$0(let x: int) -> int: ..
//       @b(1)                     →        let f = a(b(1)(f$0))
//       fn f(let x: int) -> int: ..
//       return f(2)                        return f(2)
//
// 入れ子の関数は、VM も機械語も「定義の文が関数の値を枠に置く」形で作り、デコレータを掛ける所を持たない（以前はどちらも `outer` を作れず、
// 型検査を通ったあとで `VmForceError` になった）。最上位の `fn` は `exec_fn_def` がデコレータを掛けるので、そのままにする。
//
// - 型検査の後・名前の解決の前に 1 回だけ書き直す（`interpreter::resolver::resolve_program`・`default_fns.rs` と同じ所）。
// - 評価の順は CPython と同じ: デコレータの式を上から順に評価し、下から順に掛ける。
// - `$0` は利用者の名前に使えない。関数の値の名前（`__name__`・トレースバック）は [`shown_name`]。機械語の生成が付ける番号は `$1` から
//   （`llvm_codegen/distinct_names.rs`）なので重ならない。
// - 本体から自分の名前は読めない（束縛するのは定義の後。型検査が先に「定義されていない」にする）。CPython では、デコレータを掛けた値を指す
//   外側の変数を共有して読むが、Arrow の入れ子の関数は定義した時点の値を捕まえる（name_scope_plan.md の D-1）。
// - 具体化していないテンプレートの `fn` は、デコレータがあってもそのままにする（入れ子のテンプレートは走らせられない・open_bugs.md #36）。

use crate::ast::{CallArg, Expr, Resolution, Stmt};
use crate::ast_rewrite::{self, Rewriter};
use crate::token::Span;

/// 書き直す前の名前（後ろに付けた `$番号` を外す）。
///
/// 例: `shown_name("len$1")` → `"len"`・`shown_name("f$0$2")` → `"f"`・`shown_name("x")` → `"x"`
pub(crate) fn shown_name(name: &str) -> &str {
    match name.rsplit_once('$') {
        Some((base, k)) if !base.is_empty() && !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()) => shown_name(base),
        _ => name,
    }
}

/// `stmts`（モジュールの最上位の文）の中の、関数・ブロックの中のデコレータの付いた `fn` を全部書き直す。
pub(crate) fn split(stmts: &mut Vec<Stmt>) {
    ast_rewrite::in_stmts(&mut Split::default(), stmts);
}

#[derive(Default)]
struct Split {
    /// 今いるブロックが、クラス・trait・protocol の本体か（先頭は最上位）
    blocks: Vec<bool>,
    /// 次に入るブロックが型の本体か
    next_type: bool,
    /// 次に文の前へ置く定義
    def: Option<Stmt>,
}

impl Rewriter for Split {
    fn block_in(&mut self) {
        self.blocks.push(std::mem::take(&mut self.next_type));
    }

    fn block_out(&mut self) {
        self.blocks.pop();
    }

    fn enter_type(&mut self, _def: &Stmt) {
        self.next_type = true;
    }

    fn stmt(&mut self, stmt: &mut Stmt) {
        if let Stmt::Import { lang, body, .. } | Stmt::FromImport { lang, body, .. } = stmt {
            if crate::module_path::is_arrow_source_lang(lang) {
                split(body);
            }
            return;
        }
        let nested = self.blocks.len() > 1 && self.blocks.last() == Some(&false);
        let Stmt::FnDef { name, template_params, decorators, .. } = stmt else { return };
        if !nested || decorators.is_empty() || !template_params.is_empty() {
            return;
        }
        let bound = name.clone();
        name.push_str("$0");
        let inner = ident(name, Span::unknown());
        let decorated = std::mem::take(decorators).into_iter().rev().fold(inner, |value, dec| {
            let span = dec.own_span().cloned().or_else(|| crate::toplevel_code::leading_span(&dec)).unwrap_or_else(Span::unknown);
            Expr::Call {
                func: Box::new(dec),
                args: vec![CallArg::Positional(value)],
                span,
                cache: Default::default(),
                node_id: 0, // 型検査の後に作った式（注釈の対象外）
            }
        });
        let span = stmt.position().cloned().unwrap_or_else(Span::unknown);
        self.def = Some(std::mem::replace(stmt, Stmt::Let(bound, None, decorated, span)));
    }

    fn before(&mut self) -> Vec<Stmt> {
        self.def.take().into_iter().collect()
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
                && matches!(&b[1], Stmt::Let(name, None, Expr::Call { .. }, _) if name == n)
        };
        assert!(matches!(&stmts[0], Stmt::FnDef { name, decorators, body, .. } if name == "top" && decorators.len() == 1 && is_pair(body, "f")));
        assert!(matches!(&stmts[1], Stmt::ClassDef { body, .. }
            if body.iter().any(|m| matches!(m, Stmt::FnDef { name, body, .. } if name == "m" && is_pair(body, "h")))));
        assert!(matches!(&stmts[2], Stmt::If { branches, .. } if is_pair(&branches[0].1, "g")));
    }

    #[test]
    fn numbers_are_taken_off_the_shown_name() {
        assert_eq!(shown_name("f$0"), "f");
        assert_eq!(shown_name("f$0$2"), "f");
        assert_eq!(shown_name("f$default0"), "f$default0");
        assert_eq!(shown_name("x"), "x");
    }
}
