// llvm_codegen/pinned.rs — `for x in <list[クラス]>` のループ変数をピン留めのスロットで持ってよいかの判定
// （object_memory_plan.md 3-1 の ⅱ の ⑤）。
//
// ピン留めの経路（field 130 `iter_begin_pinned`・`native_api/arena_store.rs`）は、要素をアリーナへ積まずに回り、ループ変数の
// ハンドルを 1 つのピン留めのスロット（反復ごとに要素を指し替える・参照カウントを数えない）にする。スロットの値はループが終わると解放済みの
// インスタンスを指しうるので、ループ変数の**ハンドルそのもの**がループの外へ出る形では使えない。そこで、本体がループ変数を
// 次の形でしか使わないループだけをピン留めの経路にする:
// - 属性の読み書き（`x.f`・`x.f = v`・`x.f.g(..)` など）: コールバックはスロットの値を読むか写す（コピーは参照を数える）
// - メソッドのレシーバ（`x.m(..)`）: 呼ばれる側がこのモジュールのコンパイル済みのメソッドなら、ハンドルがそのまま `self` になるので、
//   そのメソッドも `self` を同じ形でしか使わないこと（[`pinned_safe_methods`]）。コンパイルしないメソッドはコールバック越しに
//   呼ぶ（インタープリタが値を写す）ので構わない
// ほかの使い方（値として束縛・渡す・返す・格納・演算・型の検査）・束縛し直し・入れ子の定義の中での参照があれば従来の経路。

use std::collections::HashSet;

use crate::ast::{Expr, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;

/// 本体 `stmts` が名前 `name` を、属性の読み書き（`name.f`）と、`ok_method` が真のメソッドのレシーバ（`name.m(..)`）にしか使わず、
/// 束縛し直さず、入れ子の定義（`fn` / `gen` / クラス…）の中で使わないか。
///
/// - `stmts`: ループの本体（メソッドの本体）
/// - `name`: ループ変数（`self`）
/// - `ok_method`: レシーバにしてよいメソッドの名前か
///
/// 例: `uses_only_members(body, "b", &|m| m != "leak")`
pub(super) fn uses_only_members(stmts: &[Stmt], name: &str, ok_method: &dyn Fn(&str) -> bool) -> bool {
    let mut ok = true;
    for s in stmts {
        if !ok {
            break;
        }
        crate::decl_names::each_declared_name(s, &mut |d, _, _| ok &= d != name);
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => ok &= expr_ok(e, name, ok_method),
            StmtPart::Control(b) => ok &= uses_only_members(b, name, ok_method),
            StmtPart::ForTarget(t) | StmtPart::ExceptAlias(t) | StmtPart::TargetName(t) => ok &= t != name,
            StmtPart::FnBody { params, body } => {
                ok &= params.iter().all(|p| p.default.as_ref().is_none_or(|e| !super::lift::mentions(e, name)))
                    && !super::lift::body_mentions(body, name);
            }
            StmtPart::GenBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) | StmtPart::ModuleBody(b) | StmtPart::AsyncBody(b) => {
                ok &= !super::lift::body_mentions(b, name);
            }
        });
    }
    ok
}

/// 式 `e` の中の `name` の使い方が [`uses_only_members`] の形だけか。
fn expr_ok(e: &Expr, name: &str, ok_method: &dyn Fn(&str) -> bool) -> bool {
    let is_name = |x: &Expr| matches!(x, Expr::Ident { name: n, .. } if n == name);
    match e {
        Expr::Ident { name: x, .. } if x == name => false,
        Expr::Attr { object, .. } if is_name(object) => true,
        Expr::Call { func, args, .. } if matches!(func.as_ref(), Expr::Attr { object, .. } if is_name(object)) => {
            let Expr::Attr { attr, .. } = func.as_ref() else { unreachable!("matched above") };
            ok_method(attr) && args.iter().all(|a| expr_ok(a.expr(), name, ok_method))
        }
        _ => {
            let mut ok = true;
            crate::expr_walk::each_subpart(e, &mut |part| match part {
                SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => ok &= expr_ok(x, name, ok_method),
                SubPart::Body(b) => ok &= uses_only_members(b, name, ok_method),
                SubPart::ForTarget(t) => ok &= t != name,
            });
            ok
        }
    }
}

/// コンパイルするメソッドのうち、`self` を [`uses_only_members`] の形でしか使わないもの（シンボルの集合）。`self.m2(..)` で呼ぶ
/// 同じクラスのコンパイル済みのメソッドも同じであること（不動点: 全部を候補にして、外れたものを除き、変わらなくなるまで）。
///
/// - `methods`: (シンボル, クラス, 本体)。コンパイルする関数のうち `self` を受けるもの
/// - `method_symbol`: (クラス, メソッドの名前) → シンボル
///
/// 例: `pinned_safe_methods(&[("P__push".into(), "P".into(), body)], &|c, m| format!("{c}__{m}"))`
pub(super) fn pinned_safe_methods(methods: &[(String, String, &[Stmt])], method_symbol: &dyn Fn(&str, &str) -> String) -> HashSet<String> {
    let compiled: HashSet<&str> = methods.iter().map(|(s, _, _)| s.as_str()).collect();
    let mut safe: HashSet<String> = methods.iter().map(|(s, _, _)| s.clone()).collect();
    loop {
        let mut dropped: Vec<String> = Vec::new();
        for (sym, class, body) in methods {
            if !safe.contains(sym) {
                continue;
            }
            let ok_method = |m: &str| {
                let callee = method_symbol(class, m);
                !compiled.contains(callee.as_str()) || safe.contains(&callee)
            };
            if !uses_only_members(body, "self", &ok_method) {
                dropped.push(sym.clone());
            }
        }
        if dropped.is_empty() {
            return safe;
        }
        for s in &dropped {
            safe.remove(s);
        }
    }
}
