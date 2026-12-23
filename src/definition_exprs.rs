// definition_exprs.rs — 最上位の定義文（`fn` / `class` / `trait` / `enum`）が、定義するときに評価する式の一覧（full_compile_plan.md 5-3・D-10）。
//
// `.arc` の生成コード（`llvm_codegen::module_init`）は、この一覧の順に式ごとの関数を作り、定義文ごとにその入口の並びを渡す。走らせる側
// （`exec/native_body.rs`）は、同じ一覧で「どの式がどの入口か」を決める。⇒ 数え方はここの 1 つだけ。
//
// ⚠ ここに無い式を定義文が評価しても誤りにはならず、その式が VM で走るだけになる。一覧にある式を定義文が評価しなければ、走らせる側が
//   エラーにする（`native_body.rs`）。評価する式を足したら（`Interpreter::eval_definition_expr` の呼び出し）、ここにも足す。

use crate::ast::{Expr, FieldKind, Stmt};
use crate::expr_walk::SubPart;
use crate::token::Span;

/// `stmt` が定義するときに評価する式を、書いた順に返す。定義文でない文・テンプレートの定義（具体化した宣言が別にある）は空。
///
/// - `fn`: 装飾子
/// - `class`: フィールドの既定値・`const` / `static mut` の値・メソッドの装飾子（本体の順）、クラスの装飾子
/// - `trait`: `const` / `static mut` の値（型引数を持つ trait も、定義のときに 1 度だけ評価する・`exec/trait_vars.rs`）
/// - `enum`: 値を書いたメンバーの値
pub fn definition_exprs(stmt: &Stmt) -> Vec<&Expr> {
    match stmt {
        Stmt::FnDef { template_params, decorators, .. } if template_params.is_empty() => decorators.iter().collect(),
        Stmt::ClassDef { template_params, body, decorators, .. } if template_params.is_empty() => {
            let mut out: Vec<&Expr> = Vec::new();
            for member in body {
                match member {
                    Stmt::Field { default: Some(e), .. } => out.push(e),
                    // テンプレートのメソッド（`__cast__[T]`）の装飾子も評価する
                    Stmt::FnDef { decorators, .. } => out.extend(decorators),
                    // クラスの本体のほかの文は式を持たない（`exec_class_def` は読み飛ばす）
                    _ => {}
                }
            }
            out.extend(decorators);
            out
        }
        Stmt::TraitDef { body, .. } => body
            .iter()
            .filter_map(|member| match member {
                Stmt::Field { kind: FieldKind::Const | FieldKind::StaticMut, default, .. } => default.as_ref(),
                _ => None,
            })
            .collect(),
        Stmt::EnumDef { variants, .. } => variants.iter().filter_map(|(_, e)| e.as_ref()).collect(),
        // ほかの定義（`gen` / `protocol` / `new_type`）と import は式を評価しない。残りは定義文でない
        _ => Vec::new(),
    }
}

/// 最上位の文 `stmt` を見分ける名前（`class Point`・`from .. import Item`）。生成コードが書いた並びと、走らせる側が読んだ本体が同じことを
/// 確かめるのに使う。定義文と import のほかは `statement`。
/// ⚠ import したモジュールの名前は入れない: 入口のファイルのディレクトリからの名前なので、同じ `.arc` でも入口によって違う。
pub fn stmt_label(stmt: &Stmt) -> String {
    match stmt {
        Stmt::FnDef { name, .. } => format!("fn {name}"),
        Stmt::GenDef { name, .. } => format!("gen {name}"),
        Stmt::ClassDef { name, .. } => format!("class {name}"),
        Stmt::TraitDef { name, .. } => format!("trait {name}"),
        Stmt::ProtocolDef { name, .. } => format!("protocol {name}"),
        Stmt::NewTypeDef { name, .. } => format!("new_type {name}"),
        Stmt::EnumDef { name, .. } => format!("enum {name}"),
        Stmt::Import { .. } => "import".to_string(),
        Stmt::FromImport { names, .. } => {
            let names: Vec<&str> = names.iter().map(|(n, _)| n.as_str()).collect();
            format!("from .. import {}", names.join(", "))
        }
        // 定義文でも import でもない文は、並びの中の位置だけで対応づける
        _ => "statement".to_string(),
    }
}

/// `stmt` が定義文か import か（モジュールの初期化で、VM の文でなくインタープリターの定義の処理が走るもの）。
pub fn is_definition(stmt: &Stmt) -> bool {
    matches!(
        stmt,
        Stmt::FnDef { .. }
            | Stmt::GenDef { .. }
            | Stmt::ClassDef { .. }
            | Stmt::TraitDef { .. }
            | Stmt::ProtocolDef { .. }
            | Stmt::NewTypeDef { .. }
            | Stmt::EnumDef { .. }
            | Stmt::Import { .. }
            | Stmt::FromImport { .. }
    )
}

/// 式 `e` の始まりの位置（いちばん左の、位置を持つ部分式）。定義の中の式のエラーの位置に使う（VM と生成コードで同じ）。
/// 位置を持つ部分が無ければ（リテラルだけ）`None`。
pub fn leading_span(e: &Expr) -> Option<Span> {
    // 式の直下のうち、最初に位置の分かったもの。文の本体を持つ式（`block:` / `if` 式など）は、中の文が自分の位置を持つので降りない
    let mut found: Option<Span> = None;
    crate::expr_walk::each_subpart(e, &mut |part| {
        if found.is_some() {
            return;
        }
        found = match part {
            SubPart::Plain(x) | SubPart::Control(x) => leading_span(x),
            SubPart::Body(_) | SubPart::ForTarget(_) | SubPart::MatchPattern(_) => None,
        };
    });
    found.or_else(|| e.anchor_span().cloned())
}
