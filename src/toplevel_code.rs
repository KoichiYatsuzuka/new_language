// toplevel_code.rs — 最上位の文 1 つのうち、`.arc` の機械語にする部分の一覧（full_compile_plan.md 5-3・5-4・D-10・D-11）。
//
// `.arc` の生成コード（`llvm_codegen::module_init`）は、この一覧の順に部分ごとの関数を作り、文ごとにその入口の並びを渡す。走らせる側
// （`exec/native_body.rs`）は、同じ一覧で「どの部分がどの入口か」を決める。⇒ 数え方はここの 1 つだけ。
//
// ⚠ 定義文が評価する式でここに無いものは、誤りにはならず VM で走るだけになる。一覧にある式を定義文が評価しなければ、走らせる側が
//   エラーにする（`native_body.rs`）。評価する式を足したら（`Interpreter::eval_definition_expr` の呼び出し）、ここにも足す。

use crate::ast::{Expr, FieldKind, Stmt, TupleTarget};
use crate::expr_walk::SubPart;
use crate::token::Span;

/// 最上位の文 1 つの、機械語にする部分。
pub enum ToplevelCode<'a> {
    /// 定義文が評価する式（書いた順）。値やクラスの組み立てはインタープリターが行う。import のように式の無い文は空
    Definition(Vec<&'a Expr>),
    /// 最上位の変数の宣言（`let` / `mut` / `const` / 組の分解）の右辺。値を束縛するのはインタープリター（`declare_toplevel`）
    Declaration(&'a Expr),
    /// ほかの文: 文の全体
    Statement,
}

impl ToplevelCode<'_> {
    /// 機械語の入口の数。
    pub fn entries(&self) -> usize {
        match self {
            ToplevelCode::Definition(v) => v.len(),
            ToplevelCode::Declaration(_) | ToplevelCode::Statement => 1,
        }
    }
}

/// `stmt` の機械語にする部分。テンプレートの定義（具体化した宣言が別にある）は式を持たない。
///
/// 定義文の式:
/// - `fn`: 装飾子
/// - `class`: フィールドの既定値・`const` / `static mut` の値・メソッドの装飾子（本体の順）、クラスの装飾子
/// - `trait`: `const` / `static mut` の値（型引数を持つ trait も、定義のときに 1 度だけ評価する・`exec/trait_vars.rs`）
/// - `enum`: 値を書いたメンバーの値
pub fn toplevel_code(stmt: &Stmt) -> ToplevelCode<'_> {
    use ToplevelCode::{Declaration, Definition, Statement};
    match stmt {
        Stmt::FnDef { template_params, decorators, .. } => {
            Definition(if template_params.is_empty() { decorators.iter().collect() } else { Vec::new() })
        }
        Stmt::ClassDef { template_params, .. } if !template_params.is_empty() => Definition(Vec::new()),
        Stmt::ClassDef { body, decorators, .. } => {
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
            Definition(out)
        }
        Stmt::TraitDef { body, .. } => Definition(
            body.iter()
                .filter_map(|member| match member {
                    Stmt::Field { kind: FieldKind::Const | FieldKind::StaticMut, default, .. } => default.as_ref(),
                    _ => None,
                })
                .collect(),
        ),
        Stmt::EnumDef { variants, .. } => Definition(variants.iter().filter_map(|(_, e)| e.as_ref()).collect()),
        // 式を評価しない定義と import。メタ関数の文・`Field`・`tag`（型検査がクラスにする）は最上位の実行まで来ない（来たら VM の側が
        // エラーにする）
        Stmt::GenDef { .. }
        | Stmt::ProtocolDef { .. }
        | Stmt::NewTypeDef { .. }
        | Stmt::Import { .. }
        | Stmt::FromImport { .. }
        | Stmt::Field { .. }
        | Stmt::MetaFnDef { .. }
        | Stmt::Quote(..)
        | Stmt::MetaDecorated { .. }
        | Stmt::TagDef { .. } => Definition(Vec::new()),
        Stmt::Let(_, _, e, _) | Stmt::Mut(_, _, e, _) | Stmt::Const(_, _, e, _) => Declaration(e),
        Stmt::LetTuple { value, .. } => Declaration(value),
        Stmt::Expr(..)
        | Stmt::Assign { .. }
        | Stmt::CompoundAssign { .. }
        | Stmt::AttrAssign { .. }
        | Stmt::AttrCompoundAssign { .. }
        | Stmt::Freeze(..)
        | Stmt::Static(..)
        | Stmt::If { .. }
        | Stmt::While { .. }
        | Stmt::For { .. }
        | Stmt::Match { .. }
        | Stmt::Try { .. }
        | Stmt::Raise { .. }
        | Stmt::Block(_)
        | Stmt::Pass
        | Stmt::Return(..)
        | Stmt::Break(_)
        | Stmt::Continue(_)
        | Stmt::BlockReturn(..)
        | Stmt::LoopYield(..)
        | Stmt::Yield(..)
        | Stmt::AsyncAssign { .. }
        | Stmt::EventSubscribe { .. }
        | Stmt::EventUnsubscribe { .. }
        | Stmt::BreakPoint { .. }
        | Stmt::DebugLet(..) => Statement,
    }
}

/// 束縛する名前の無い `import` 文の名前。⚠ open_bugs.md #195 より前の `.arc` は、どの `import` 文にもこの名前を書いている。
pub const UNNAMED_IMPORT: &str = "import";

/// パッケージを先に読み込むために置いた、束縛しない `import` 文か（`parser::imports::packages`）。
///
/// これがあるかは読み込む順で変わる: パッケージの `__init__` を読み込んでいる間に読んだモジュールには、そのパッケージのものを置かない
/// （モジュールだけをコンパイルしたときには置く）。だから `.arc` の生成コードは最上位の文に数えず、走らせる側が、次の文の前に走らせる
/// （`exec/native_body.rs`・open_bugs.md #195）。
pub fn is_package_import(stmt: &Stmt) -> bool {
    matches!(stmt, Stmt::Import { bind: None, .. })
}

/// 最上位の文 `stmt` を見分ける名前（`class Point`・`let x`・`statement at line 12`）。生成コードが書いた並びと、走らせる側が読んだ本体が
/// 同じことを確かめるのと、`--compile` の表示に使う。
/// ⚠ import したモジュールの名前は入れない（束縛する名前だけ）: 入口のファイルのディレクトリからの名前なので、同じ `.arc` でも入口によって違う。
pub fn stmt_label(stmt: &Stmt) -> String {
    match stmt {
        Stmt::FnDef { name, .. } => format!("fn {name}"),
        Stmt::GenDef { name, .. } => format!("gen {name}"),
        Stmt::ClassDef { name, .. } => format!("class {name}"),
        Stmt::TraitDef { name, .. } => format!("trait {name}"),
        Stmt::ProtocolDef { name, .. } => format!("protocol {name}"),
        Stmt::NewTypeDef { name, .. } => format!("new_type {name}"),
        Stmt::EnumDef { name, .. } => format!("enum {name}"),
        Stmt::Import { bind: Some(b), .. } => format!("{UNNAMED_IMPORT} {}", b.name),
        Stmt::Import { bind: None, .. } => UNNAMED_IMPORT.to_string(),
        Stmt::FromImport { names, .. } => {
            let names: Vec<&str> = names.iter().map(|(n, _)| n.as_str()).collect();
            format!("from .. import {}", names.join(", "))
        }
        Stmt::Let(name, ..) => format!("let {name}"),
        Stmt::Mut(name, ..) => format!("mut {name}"),
        Stmt::Const(name, ..) => format!("const {name}"),
        Stmt::LetTuple { targets, .. } => {
            let names: Vec<String> = targets
                .iter()
                .map(|t| match t {
                    TupleTarget::Let(n) => format!("let {n}"),
                    TupleTarget::Mut(n) => format!("mut {n}"),
                    TupleTarget::Bare(n) => n.clone(),
                    TupleTarget::Wildcard => "...".to_string(),
                })
                .collect();
            names.join(", ")
        }
        // ほかの文は行で見分ける
        other => match other.position() {
            Some(s) => format!("statement at line {}", s.line),
            None => "statement".to_string(),
        },
    }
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
