// nested_defs.rs — モジュールの構文木にある `fn` / `gen` の定義の番号づけ（full_compile_plan.md 5-5・D-12）。
//
// 値として持つ入れ子の関数は、名前・仮引数・既定値・本体の構文木を持つ関数の値（`FnValue`）になる。生成コードは定義を番号で指し、読み込む側
// （`exec/native_module.rs`）が `.arc` の構文木を同じ順にたどって、その番号の定義を引く。両方がこの [`nested_defs`] を使う。
//
// ⚠ 生成コードの側は `for mut` を書き直した写しをたどる（`llvm_codegen::for_mut`）。書き直しは定義の数も順も変えない。読み込む側は名前も照らす。

use crate::ast::{Expr, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::template_subst::display_name;

/// 見つけた定義 1 つ。
pub struct NestedDef<'a> {
    pub stmt: &'a Stmt,
    /// 関数の中の定義の `__qualname__`（`outer.<locals>.inner`）。最上位の文・クラスの本体の直下なら `None`（名前と同じ）
    pub qualname: Option<String>,
}

/// 定義の名前（`fn` / `gen` でなければ `None`）。
pub fn def_name(s: &Stmt) -> Option<&str> {
    match s {
        Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } => Some(name),
        _ => None,
    }
}

/// `stmts` のどこか（式・関数・クラスの本体の中を含む）にある `fn` / `gen` の定義の全部を、出現の順に返す。import した別のモジュールの本体と
/// 仮引数の既定値・装飾子の式の中は見ない（[`crate::stmt_walk::each_subpart`] が渡さない）。
///
/// テンプレートのメソッドの具体化（`conv[int]`・そのために置いた関数も）とその中の定義は、ほかの全部の後に並べる: 具体化は取り込む側も足すので、間に入れると、
/// `.arc` をコンパイルしたときと読み込むときで、ほかの定義の番号が変わる。具体化どうしの順は取り込む側で変わるので、`.arc` の生成コードは
/// 具体化の中の定義を指さない（`llvm_codegen::eligible_fn`）。
///
/// 例: `fn f(): fn g(): ..` と `class C: fn m(self): fn h(): ..` なら、`f`・`g`（`f.<locals>.g`）・`m`・`h`（`C.m.<locals>.h`）
pub fn nested_defs(stmts: &[Stmt]) -> Vec<NestedDef<'_>> {
    let mut out = Found::default();
    in_stmts(stmts, &Place::default(), &mut out);
    out.finish()
}

/// 式の中の定義（[`nested_defs`] の式の版・最上位の宣言の右辺）。
pub fn nested_defs_in_expr(e: &Expr) -> Vec<NestedDef<'_>> {
    let mut out = Found::default();
    in_expr(e, &Place::default(), &mut out);
    out.finish()
}

/// 見つけた定義。
#[derive(Default)]
struct Found<'a> {
    defs: Vec<NestedDef<'a>>,
    /// 後に回した、テンプレートのメソッドの具体化とその場所
    later: Vec<(&'a Stmt, Place)>,
}

impl<'a> Found<'a> {
    fn finish(mut self) -> Vec<NestedDef<'a>> {
        for (s, at) in std::mem::take(&mut self.later) {
            in_stmt(s, &at, &mut self);
        }
        self.defs
    }
}

/// たどっている場所。
#[derive(Clone, Default)]
struct Place {
    /// 外側の関数の `__qualname__`
    outer: Option<String>,
    /// 直接の持ち主のクラスの名前（メソッドの `__qualname__` の頭）
    class: Option<String>,
}

fn in_stmts<'a>(stmts: &'a [Stmt], at: &Place, out: &mut Found<'a>) {
    for s in stmts {
        let instance = match (&at.class, &at.outer) {
            (Some(_), _) => crate::nested_templates::method_instance_name(s).is_some(),
            (None, None) => crate::nested_templates::is_instance_helper(s),
            _ => false,
        };
        if instance {
            out.later.push((s, at.clone()));
        } else {
            in_stmt(s, at, out);
        }
    }
}

fn in_stmt<'a>(s: &'a Stmt, at: &Place, out: &mut Found<'a>) {
    let mut inner = None;
    // デコレータの付いた入れ子の `fn` は `f$0` に書き直してある（`nested_decorators`）。見せる名前は `f`。
    // テンプレートの具体化 `f[int]` の見せる名前も `f`
    if let Some(name) = def_name(s).map(|n| crate::nested_decorators::shown_name(display_name(n))) {
        let qualname = at.outer.as_ref().map(|o| format!("{o}.<locals>.{name}"));
        let shown = match (&qualname, &at.class) {
            (Some(q), _) => q.clone(),
            (None, Some(c)) => format!("{c}.{name}"),
            (None, None) => name.to_string(),
        };
        out.defs.push(NestedDef { stmt: s, qualname });
        inner = Some(Place { outer: Some(shown), class: None });
    } else if let Stmt::ClassDef { name, .. } | Stmt::TraitDef { name, .. } = s {
        inner = Some(Place { outer: None, class: Some(display_name(name).to_string()) });
    }
    let at = inner.as_ref().unwrap_or(at);
    crate::stmt_walk::each_subpart(s, &mut |part| match part {
        StmtPart::Expr(e) | StmtPart::MatchPattern(e) => in_expr(e, at, out),
        StmtPart::Control(b)
        | StmtPart::FnBody { body: b, .. }
        | StmtPart::GenBody(b)
        | StmtPart::TypeBody(b)
        | StmtPart::ProtocolBody(b)
        | StmtPart::AsyncBody(b) => in_stmts(b, at, out),
        StmtPart::ModuleBody(_) | StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
    });
}

fn in_expr<'a>(e: &'a Expr, at: &Place, out: &mut Found<'a>) {
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => in_expr(x, at, out),
        SubPart::Body(b) => in_stmts(b, at, out),
        SubPart::ForTarget(_) => {}
    });
}
