// llvm_codegen/fn_aliases.rs — 関数・クラス・バインドメソッドの値の `let` のローカルを、呼び先へ直接呼ぶ（object_memory_plan.md 3-27 の ⅶ）。
//
// 関数の値の呼び出し `f(x)` は、値のハンドルから typed 変種のポインタを取る（`CB_FN_TYPED_PTR`）か、名前で呼ぶ（`CB_CALL_FN`）。値が何かが
// コンパイル時に決まる `let` は、値を作らずに呼び先を直接呼べる:
// - `let f = g`（`g` はこのモジュールのコンパイルする関数）: `f(..)` は `g(..)`（`@g_impl` の直接呼び出し）
// - `let C = K`（`K` はこのモジュールのテンプレートでないクラス）: `C(..)` は `K(..)`（生成の IC）
// - `let m = p.<メソッドの名前>`（`p` は宣言が 1 つで束縛し直さないローカルか仮引数・静的な型がこのモジュールのクラス・そのクラスのふつうの
//   メソッド）: `m(..)` は `p.<メソッドの名前>(..)`。Arrow のクラスはクラスを継承せず、メソッドは変えられないので、バインドメソッドの呼び出しと同じ
// 関数とクラスは束縛し直せない（静的なエラー）ので、名前が指すものは関数の間ずっと同じ。当てはまる名前（[`GenCtx::fn_alias_candidates`]）は、
// 関数の中で宣言が 1 つだけの `let` で、ほかに現れるのが全部呼び出しの呼び先（入れ子の関数・`gen`・`async` の本体の外）のもの。束縛は何も出さない。
// ⚠ `new_type` の値でありうる引数を渡す名前は外す（open_bugs.md #44）。
// ⚠ 名前がこのモジュールの関数・クラスと同じものは外す（名前で呼び先を決める所が、ローカルの無い名前をモジュールのものと読む）。
//
// ほかの関数の値（呼び出しの結果・リストの要素など）を束縛した、関数の本体の直下（ループ・分岐の外）の `let` は、`let` の関数の仮引数
// （3-21 の ⅱ）と同じく、typed 変種のポインタを初めの呼び出しで取って覚える（直下の宣言は 1 回の呼び出しで 1 回しか動かない）。

use crate::ast::{Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;
use std::collections::{HashMap, HashSet};
use super::*;

#[derive(Default)]
struct FScan {
    decls: HashMap<String, usize>,
    /// 束縛し直した名前（代入の左辺）
    assigned: HashSet<String>,
    /// `let` の宣言 → 右辺
    lets: HashMap<String, *const Expr>,
    /// 本体の直下の `let` の名前
    top_lets: HashSet<String>,
    /// 呼び先のほかに現れた名前
    bad: HashSet<String>,
    /// 名前で呼ぶ呼び出しの、名前と引数の式
    calls: Vec<(String, Vec<*const Expr>)>,
}

fn fscan_stmts(body: &[Stmt], nested: bool, top: bool, s: &mut FScan) {
    for st in body {
        crate::decl_names::each_declared_name(st, &mut |n, _, _| *s.decls.entry(n.to_string()).or_default() += 1);
        if let (false, Stmt::Let(name, _, e, _)) = (nested, st) {
            s.lets.insert(name.clone(), e as *const Expr);
            if top {
                s.top_lets.insert(name.clone());
            }
        }
        crate::stmt_walk::each_subpart(st, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => fscan_expr(e, nested, s),
            StmtPart::Control(b) => fscan_stmts(b, nested, false, s),
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) => {}
            StmtPart::TargetName(n) => {
                s.assigned.insert(n.to_string());
                s.bad.insert(n.to_string());
            }
            StmtPart::FnBody { params, body } => {
                for p in params {
                    *s.decls.entry(p.name.clone()).or_default() += 1;
                }
                fscan_stmts(body, true, false, s);
            }
            StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => fscan_stmts(b, true, false, s),
            StmtPart::ModuleBody(_) => {}
        });
    }
}

fn fscan_expr(expr: &Expr, nested: bool, s: &mut FScan) {
    if let (false, Expr::Call { func, args, .. }) = (nested, expr) {
        if let Some(n) = ident_name(func) {
            s.calls.push((n.to_string(), args.iter().map(|a| a.expr() as *const Expr).collect()));
            for a in args {
                fscan_expr(a.expr(), nested, s);
            }
            return;
        }
    }
    if let Some(n) = ident_name(expr) {
        s.bad.insert(n.to_string());
        return;
    }
    crate::expr_walk::each_subpart(expr, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => fscan_expr(e, nested, s),
        SubPart::Body(b) => fscan_stmts(b, nested, false, s),
        SubPart::ForTarget(n) => *s.decls.entry(n.to_string()).or_default() += 1,
    });
}

impl GenCtx<'_> {
    /// 関数（仮引数 `params`・本体 `body`）の中で、呼び先へ直接呼ぶ `let` → 右辺のポインタ（このファイルの先頭の条件）と、typed 変種のポインタを
    /// 覚える関数の値の `let`。
    pub(super) fn fn_alias_candidates(&self, params: &[Param], body: &[Stmt]) -> (HashMap<String, usize>, HashSet<String>) {
        let mut s = FScan::default();
        for p in params {
            *s.decls.entry(p.name.clone()).or_default() += 1;
        }
        fscan_stmts(body, false, true, &mut s);
        // `new_type` の値でありうる引数は、束縛で親の型の値に替わりうる（呼ぶ値の型は `function` だけのことがあり、型検査は替えるフラグを
        // 付けられない・open_bugs.md #44）ので、宣言どおりに束縛する呼び出し（`CB_CALL_FN`）を使う
        // SAFETY: 走査が覚えた式は `body` の中（この関数の間は動かない）
        let converts = |e: &*const Expr| {
            let e = unsafe { &**e };
            self.num_expr_ty(e).is_none() && self.annotations.may_be_new_type(self.value_ty(e).as_ref())
        };
        let converting: Vec<String> = s.calls.iter().filter(|(_, args)| args.iter().any(converts)).map(|(n, _)| n.clone()).collect();
        s.bad.extend(converting);
        let module_name = |n: &str| self.module_fns.contains(n) || self.all_class_fields.contains_key(n) || self.fn_sigs.contains_key(n);
        // 宣言が 1 つで束縛し直さない名前（ローカルか仮引数）
        let fixed = |n: &str| s.decls.get(n) == Some(&1) && !s.assigned.contains(n);
        let mut aliases = HashMap::new();
        let mut cached = HashSet::new();
        for (n, e) in &s.lets {
            if s.decls.get(n) != Some(&1) || module_name(n) {
                continue;
            }
            // SAFETY: 走査が覚えた式は `body` の中（この関数の間は動かない）
            let e = unsafe { &**e };
            let target_ok = match e {
                // このモジュールの関数・クラス（この関数の中で同じ名前を宣言していない）
                Expr::Ident { name: g, .. } => {
                    !s.decls.contains_key(g.as_str())
                        && (self.module_fns.contains(g.as_str()) || self.all_class_fields.contains_key(g.as_str()))
                }
                // 束縛し直さないインスタンスのふつうのメソッド
                Expr::Attr { object, attr, .. } => ident_name(object).is_some_and(|p| {
                    fixed(p)
                        && match self.value_ty(object) {
                            Some(T::NamedInstance(c)) => {
                                self.plain_methods.contains_key(&method_symbol(&c, attr))
                                    && self.all_class_fields.get(&c).is_some_and(|fs| fs.iter().all(|(f, _)| f != attr))
                            }
                            _ => false,
                        }
                }),
                _ => false,
            };
            if target_ok && !s.bad.contains(n) {
                aliases.insert(n.clone(), e as *const Expr as usize);
            } else if s.top_lets.contains(n) && matches!(self.value_ty(e), Some(T::Function { .. })) {
                cached.insert(n.clone());
            }
        }
        (aliases, cached)
    }

    /// `let name = expr` が呼び先へ直接呼ぶ名前なら、右辺を覚えて何も出さない（`true`）。typed 変種のポインタを覚える名前なら印を付ける
    /// （束縛は今までどおり・`false`）。
    pub(super) fn gen_fn_alias_decl(&mut self, name: &str, expr: &Expr) -> bool {
        if self.fn_alias_cands.get(name) == Some(&(expr as *const Expr as usize)) {
            // 呼び先の式はモジュールを出し終えるまで残す（呼び出しの箇所ごとに同じポインタ・ポインタを鍵にする表が、捨てた式の跡を引かない）
            let e = std::rc::Rc::new(expr.clone());
            self.fn_alias_keep.push(e.clone());
            self.fn_aliases.insert(name.to_string(), e);
            return true;
        }
        if self.fn_cached_lets.contains(name) {
            self.let_fn_params.insert(name.to_string());
        }
        false
    }

    /// `f(..)` の `f` が呼び先へ直接呼ぶ名前なら、呼び先の式（呼ぶ側が呼び先の呼び出しとして出す）。
    pub(super) fn fn_alias_target(&self, func: &Expr) -> Option<std::rc::Rc<Expr>> {
        self.fn_aliases.get(ident_name(func)?).cloned()
    }
}
