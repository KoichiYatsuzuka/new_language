// trait_class_fns.rs — trait の `class_method` / `static fn` の既定の実装を、最上位の関数にも出す（open_bugs.md #94）。
//
//   trait Named:                                         fn Named$class$mk(let cls: type[Named], let n: int) -> int:
//       class_method fn mk(let cls: type[Self],              return n + 1
//                          let n: int) -> int:       →   trait Named: ..（元のまま）
//           return n + 1
//
// trait の既定の実装は、実装するクラスへの写しだけが走っていた（`inject_trait_default_methods`）ので、trait の名前から呼ぶ `Named.mk(1)` には
// 走らせる本体が無かった。最上位の関数にすれば、VM でも機械語でもほかの関数と同じに作れる。trait の定義を実行したときに
// （`Interpreter::define_trait_methods`）、この関数を trait の `mk` として覚える。
//
// - 型検査の後・名前の解決の前に 1 回だけ足す（`interpreter::resolver::resolve_program`・`default_fns.rs` と同じ所）。式の番号は trait の本体と
//   同じなので、`self` / `cls` を trait の型として検査したときの注釈をそのまま使う。
// - `Self` は trait 自身。
// - `static fn` は trait の名前からは呼べない（型検査が止める・利用者の決定 2026-12-26）が、`Named.mk(..)` の本体の `cls.s(..)` は trait の
//   `s` を呼ぶので、これも出す。
// - 型引数を持つ trait は、名前からメソッドを呼べない（型検査が止める）ので出さない。

use crate::ast::{Expr, Stmt};
use crate::ast_rewrite::{self, Rewriter};

const MARK: &str = "$class$";

/// trait `owner` の `method` を出した関数の名前。`$` は利用者の名前に使えない。
pub(crate) fn hoisted_name(owner: &str, method: &str) -> String {
    format!("{owner}{MARK}{method}")
}

/// 出した関数 `name` のメソッドの名前（出した関数でなければ `None`）。
///
/// 例: `method_of("Named$class$mk")` → `Some("mk")`・`method_of("mk")` → `None`
pub(crate) fn method_of(name: &str) -> Option<&str> {
    name.split_once(MARK).map(|(_, method)| method)
}

/// `stmts`（モジュールの最上位の文。取り込んだ Arrow のモジュールの本体も）の trait の前に、出した関数を置く。
pub(crate) fn hoist(stmts: &mut Vec<Stmt>) {
    let mut i = 0;
    while i < stmts.len() {
        let put = match &mut stmts[i] {
            Stmt::TraitDef { name, template_params, body, .. } if template_params.is_empty() => {
                body.iter().filter_map(|m| hoisted(name, m)).collect()
            }
            Stmt::Import { lang, body, .. } | Stmt::FromImport { lang, body, .. } if crate::module_path::is_arrow_source_lang(lang) => {
                hoist(body);
                Vec::new()
            }
            _ => Vec::new(),
        };
        let n = put.len();
        stmts.splice(i..i, put);
        i += n + 1;
    }
}

/// trait `owner` のメンバー `member` を最上位の関数にしたもの。本体を持つ `class_method` / `static fn` でなければ `None`。
fn hoisted(owner: &str, member: &Stmt) -> Option<Stmt> {
    let Stmt::FnDef { is_abstract: false, is_static, is_class_method, .. } = member else { return None };
    if !is_static && !is_class_method {
        return None;
    }
    let map = std::collections::HashMap::from([("Self".to_string(), owner.to_string())]);
    let mut copy = crate::template_subst::subst_stmt(member, &map);
    ast_rewrite::in_stmt(&mut SelfValue(owner), &mut copy);
    if let Stmt::FnDef { name, is_static, is_class_method, access, .. } = &mut copy {
        *name = hoisted_name(owner, name);
        (*is_static, *is_class_method) = (false, false);
        *access = Default::default();
    }
    Some(copy)
}

/// 値としての `Self` を、trait の名前に置き換える。
struct SelfValue<'a>(&'a str);

impl Rewriter for SelfValue<'_> {
    fn expr(&mut self, expr: &mut Expr) {
        if let Expr::Ident { name, .. } = expr {
            if name == "Self" {
                *name = self.0.to_string();
            }
        }
    }
}
