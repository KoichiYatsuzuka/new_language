// nested_templates.rs — 関数・ブロックの中のテンプレートの `fn` / `gen` と、テンプレートのメソッド（open_bugs.md #36）の、宣言の見分け方。
//
// 具体化は、展開器が普通の宣言として置く: 入れ子の関数は宣言のすぐ後ろ（`meta_expand/local_templates.rs`）、メソッドは同じクラスの本体
// （`conv[int]` という名前・`meta_expand/method_templates.rs`）。宣言そのものは値を持たないので、型検査の後・名前の解決の前に消す
// （[`drop_declarations`]・`interpreter::resolver::resolve_program`・`nested_decorators.rs` と同じ所）。VM も機械語も具体化だけを見る。
// メソッドの宣言だけは、`x is P` が名前と型引数の数を見られるように、呼ばれないメソッド `conv[_]` を跡に残す（[`mark_methods`]）。
//
// ⚠ `fn __cast__[int](self) -> int` の `[..]` は変換先の型で、テンプレートではない。

use std::borrow::Cow;
use std::collections::HashSet;

use crate::ast::Stmt;
use crate::ast_rewrite::{in_stmt, Rewriter};
use crate::template_imports::{arrow_import, instance_decl_name};
pub(crate) use crate::template_subst::template_fn_name;

/// クラスの本体の文 `st` が、展開器が置いたテンプレートのメソッドの具体化（`conv[int]`）なら、その名前。
pub(crate) fn method_instance_name(st: &Stmt) -> Option<&str> {
    match st {
        Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } if name.ends_with(']') && !is_marker(st) => Some(name),
        _ => None,
    }
}

/// クラスの本体の文 `st` が、テンプレートのメソッドの宣言の跡（`conv[_]`・[`mark_methods`]）か。
pub(crate) fn is_marker(st: &Stmt) -> bool {
    matches!(st, Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } if name.ends_with("[_]") || name.ends_with(", _]"))
}

/// 最上位の文 `st` が、メソッドの具体化のために置いた関数か: 具体化の既定値（`C$default0$conv[int]`・`default_fns.rs`）か、trait の具体化
/// （`Named$class$conv[int]`・`trait_class_fns.rs`）。
///
/// 具体化は取り込む側も足すので、これがあるかも取り込む側で変わる。1 つのモジュールだけをコンパイルした `.arc` の生成コードは、これを
/// 最上位の文に数えない（`llvm_codegen::module_init`・`exec/native_body.rs`・[`crate::nested_defs`]）。
pub(crate) fn is_instance_helper(st: &Stmt) -> bool {
    matches!(st, Stmt::FnDef { name, .. } if name.contains('$') && name.ends_with(']'))
}

/// クラス・trait・protocol の宣言なら、その名前と本体。
pub(crate) fn class_like(st: &Stmt) -> Option<(&str, &[Stmt])> {
    match st {
        Stmt::ClassDef { name, body, .. } | Stmt::TraitDef { name, body, .. } | Stmt::ProtocolDef { name, body, .. } => Some((name, body)),
        _ => None,
    }
}

/// `C::m` の形の名前（trait の既定のメソッドの写し）の、`::` の後ろ。ほかの名前はそのまま。
pub(crate) fn bare_method(name: &str) -> &str {
    name.rsplit_once("::").map_or(name, |(_, n)| n)
}

/// 最上位の文の並び `stmts`（と取り込んだモジュール）の、テンプレートのメソッドの名前を `out` に足す。
pub(crate) fn note_method_names(stmts: &[Stmt], out: &mut HashSet<String>) {
    for mut st in stmts {
        while let Stmt::MetaDecorated { target, .. } = st {
            st = target;
        }
        if let Some((_, _, body)) = arrow_import(st) {
            note_method_names(body, out);
        } else if let Some((_, body)) = class_like(st) {
            for mut member in body {
                while let Stmt::MetaDecorated { target, .. } = member {
                    member = target;
                }
                out.extend(template_fn_name(member).map(|n| bare_method(n).to_string()));
            }
        }
    }
}

struct Drop;

impl Rewriter for Drop {
    fn block_end(&mut self, stmts: &mut Vec<Stmt>) {
        let n = stmts.len();
        stmts.retain(|s| template_fn_name(s).is_none());
        if stmts.is_empty() && n > 0 {
            stmts.push(Stmt::Pass);
        }
    }
}

/// クラスなどの本体 `members` のテンプレートのメソッドを、`conv[_]`（型引数の数だけ `_`）という名前の、呼ばれないメソッドに替える。
/// `x is P`（protocol の型テスト）は、クラスのメンバーの名前と、仮引数の `mut` を見る（`interpreter/protocols.rs`）。
fn mark_methods(members: &mut [Stmt]) {
    for m in members {
        if template_fn_name(m).is_none() {
            continue;
        }
        let (Stmt::FnDef { name, template_params, params, return_type: result, body, .. }
        | Stmt::GenDef { name, template_params, params, yield_type: result, body, .. }) = m
        else {
            unreachable!("a template method is a fn or a gen")
        };
        *name = format!("{name}[{}]", vec!["_"; template_params.len()].join(", "));
        template_params.clear();
        *result = None;
        *body = vec![Stmt::Pass];
        for p in params {
            (p.type_ann, p.default) = (None, None);
        }
    }
}

/// `body`（モジュールの最上位の文）のクラスのどれかに、テンプレートのメソッドの具体化が置いてあるか。
pub(crate) fn holds_method_instances(body: &[Stmt]) -> bool {
    body.iter().filter_map(class_like).any(|(_, members)| members.iter().any(|m| method_instance_name(m).is_some()))
}

/// モジュールの本体 `body` が `import` した Arrow のモジュールのうち、本体（とその先の `import`）に具体化（テンプレートのメソッドのものも）を持つものの文。
///
/// 具体化はテンプレートを宣言したモジュールの本体に置く。`from wrapper import Box`（wrapper が core から取り込んだ `Box`）の
/// `Box[int]` は、wrapper の本体の中の `from core import Box` の本体にある。同じモジュールの 2 回目以降の `import` は本体を
/// 走らせないので、実行時・型レジストリ・型検査はここから具体化だけを拾う。
pub(crate) fn imports_holding_instances(body: &[Stmt]) -> Vec<&Stmt> {
    fn holds(body: &[Stmt]) -> bool {
        holds_method_instances(body)
            || body.iter().any(|st| instance_decl_name(st).is_some() || arrow_import(st).is_some_and(|(_, _, b)| holds(b)))
    }
    body.iter().filter(|st| arrow_import(st).is_some_and(|(_, _, b)| holds(b))).collect()
}

/// 最上位の文の並び `stmts`（と取り込んだモジュール）の中の、入れ子のテンプレートの宣言を全部消し、テンプレートのメソッドの宣言は名前だけ
/// 残す（[`mark_methods`]）。
pub(crate) fn drop_declarations(stmts: &mut [Stmt]) {
    for st in stmts {
        if !any_in(st) {
            continue;
        }
        match st {
            Stmt::Import { body, .. } | Stmt::FromImport { body, .. } => drop_declarations(body),
            Stmt::ClassDef { body, .. } | Stmt::TraitDef { body, .. } | Stmt::ProtocolDef { body, .. } => {
                mark_methods(body);
                in_stmt(&mut Drop, st);
            }
            _ => in_stmt(&mut Drop, st),
        }
    }
}

/// 最上位の文 `st` から、[`drop_declarations`] が消す宣言を除いたもの。
pub(crate) fn without_declarations(st: &Stmt) -> Cow<'_, Stmt> {
    if !any_in(st) {
        return Cow::Borrowed(st);
    }
    let mut st = st.clone();
    drop_declarations(std::slice::from_mut(&mut st));
    Cow::Owned(st)
}

/// 最上位の文 `st` の中（関数・ブロック・クラスの本体・取り込んだモジュール）に、入れ子のテンプレートかテンプレートのメソッドの宣言があるか。
pub(crate) fn any_in(st: &Stmt) -> bool {
    let mut found = false;
    // 外部言語のスタブの宣言は、Arrow が具体化しない
    if !matches!(st, Stmt::Import { .. } | Stmt::FromImport { .. }) || arrow_import(st).is_some() {
        in_parts(st, &mut found);
    }
    found
}

fn in_block(body: &[Stmt], found: &mut bool) {
    for s in body {
        *found = *found || template_fn_name(s).is_some();
        in_parts(s, found);
    }
}

fn in_parts(st: &Stmt, found: &mut bool) {
    use crate::stmt_walk::StmtPart as P;
    crate::stmt_walk::each_subpart(st, &mut |part| match part {
        _ if *found => {}
        P::Expr(e) | P::MatchPattern(e) => in_expr(e, found),
        P::Control(b) | P::GenBody(b) | P::AsyncBody(b) | P::FnBody { body: b, .. } | P::TypeBody(b) | P::ProtocolBody(b) => in_block(b, found),
        // 別のモジュールの最上位の文は、入れ子の宣言ではない
        P::ModuleBody(b) => *found = b.iter().any(any_in),
        P::ForTarget(_) | P::ExceptAlias(_) | P::TargetName(_) => {}
    });
}

fn in_expr(e: &crate::ast::Expr, found: &mut bool) {
    use crate::expr_walk::SubPart as P;
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        _ if *found => {}
        P::Plain(x) | P::Control(x) | P::MatchPattern(x) => in_expr(x, found),
        P::Body(b) => in_block(b, found),
        P::ForTarget(_) => {}
    });
}
