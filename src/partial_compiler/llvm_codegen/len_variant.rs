// llvm_codegen/len_variant.rs — `str` を返す関数・メソッドの `$len` の変種（object_memory_plan.md 3-1 の ⅴ の ⑤）。
//
// `len(f(..))` / `len(x.m(..))` と書かれた関数・メソッド `f` / `m` が `str` を返すなら、同じ本体で `return e` が `len(e)`（`int`）を
// 返す内部の関数 `{シンボル}$len` も作る。呼ぶ側の `len(..)` はそれを直接呼ぶ（`expr/len_of.rs`）ので、`return self.name + "#" +
// str(self.n)` のような文字列を作らずに文字数だけを数える（`GenCtx::gen_len_of`）。
//
// - 変種は `.arc` の公開の表に載らない（`internal`）。`_fast` / ポインタで呼ぶ変種 / typed 変種は作らない
// - 実行時に関数の名前で引くもの（`let` の仮引数のコピーを省けるか・`GenCtx::callee_fn_name`）は元の名前で引く

use std::collections::HashSet;

use crate::ast::{CallArg, Expr, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;

use super::{ident_name, lift, EligibleFn};

/// `$len` の変種のシンボルの接尾辞（`Item__label$len`・`name$len`）。
pub(super) const LEN_SUFFIX: &str = "$len";

/// `sym` が `$len` の変種のシンボルか。
pub(super) fn is_len_variant(sym: &str) -> bool {
    sym.ends_with(LEN_SUFFIX)
}

/// `eligible` のうち `$len` の変種を作る関数・メソッドの変種（[`EligibleFn`]）を返す。作るのは次の全部に当てはまるもの:
///
/// - どれかの本体に `len(f(..))` / `len(x.f(..))` と書かれた名前 `f`（呼ぶ先が本当にそれかは呼ぶ側が確かめる）
/// - `gen` でも持ち上げた入れ子の関数でもなく、戻り値の注釈が `str`、入れ子の `fn` を持ち上げていない（`lifted_calls` に無い）
/// - 本体の最後の文が `return <式>` で、値の無い `return` が無い（変種の終わりへ落ちない）
///
/// 例: `fn label(let self) -> str: return self.name + "#" + str(self.n)` を `len(it.label())` と呼ぶなら `Item__label$len`。
pub(super) fn len_variants<'a>(eligible: &[EligibleFn<'a>], lifted_calls: &lift::LiftedCalls) -> Vec<EligibleFn<'a>> {
    let mut names: HashSet<String> = HashSet::new();
    for f in eligible {
        len_callees_in(f.body, &mut names);
    }
    eligible
        .iter()
        .filter(|f| {
            !f.is_gen
                && !f.internal
                && f.return_type == Some("str")
                && names.contains(f.orig_name)
                && !lifted_calls.contains_key(&f.symbol)
                && matches!(f.body.last(), Some(Stmt::Return(Some(_), _)))
                && !has_bare_return(f.body)
        })
        .map(|f| EligibleFn {
            symbol: format!("{}{LEN_SUFFIX}", f.symbol),
            orig_name: f.orig_name,
            class_name: f.class_name.clone(),
            params: f.params,
            return_type: Some("int"),
            body: f.body,
            is_gen: false,
            internal: true,
        })
        .collect()
}

/// `stmts` の中（同じフレームの制御の本体と式の中のブロック）の `len(f(..))` / `len(x.f(..))` の `f` を `out` へ集める。
fn len_callees_in(stmts: &[Stmt], out: &mut HashSet<String>) {
    for s in stmts {
        crate::stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => len_callees_in_expr(e, out),
            StmtPart::Control(body) => len_callees_in(body, out),
            // 別フレーム（入れ子の関数は持ち上げた関数として別に歩く）・束縛・名前
            StmtPart::FnBody { .. }
            | StmtPart::GenBody(_)
            | StmtPart::TypeBody(_)
            | StmtPart::ProtocolBody(_)
            | StmtPart::ModuleBody(_)
            | StmtPart::AsyncBody(_)
            | StmtPart::ForTarget(_)
            | StmtPart::ExceptAlias(_)
            | StmtPart::TargetName(_) => {}
        });
    }
}

/// [`len_callees_in`] の式の版。
fn len_callees_in_expr(e: &Expr, out: &mut HashSet<String>) {
    if let Expr::Call { func, args, .. } = e {
        if let (Some("len"), [CallArg::Positional(Expr::Call { func: inner, .. })]) = (ident_name(func), args.as_slice()) {
            match &**inner {
                Expr::Attr { attr, .. } => {
                    out.insert(attr.clone());
                }
                inner => {
                    if let Some(n) = ident_name(inner) {
                        out.insert(n.to_string());
                    }
                }
            }
        }
    }
    crate::expr_walk::each_subpart(e, &mut |p| match p {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => len_callees_in_expr(x, out),
        SubPart::Body(body) => len_callees_in(body, out),
        SubPart::ForTarget(_) => {}
    });
}

/// `stmts`（同じフレームの制御の本体と式の中のブロックを含む）に値の無い `return` があるか。
fn has_bare_return(stmts: &[Stmt]) -> bool {
    let mut found = false;
    for s in stmts {
        if matches!(s, Stmt::Return(None, _)) {
            return true;
        }
        crate::stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => found |= expr_has_bare_return(e),
            StmtPart::Control(body) => found |= has_bare_return(body),
            StmtPart::FnBody { .. }
            | StmtPart::GenBody(_)
            | StmtPart::TypeBody(_)
            | StmtPart::ProtocolBody(_)
            | StmtPart::ModuleBody(_)
            | StmtPart::AsyncBody(_)
            | StmtPart::ForTarget(_)
            | StmtPart::ExceptAlias(_)
            | StmtPart::TargetName(_) => {}
        });
        if found {
            return true;
        }
    }
    false
}

/// [`has_bare_return`] の式の版（式の中のブロック）。
fn expr_has_bare_return(e: &Expr) -> bool {
    let mut found = false;
    crate::expr_walk::each_subpart(e, &mut |p| match p {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => found |= expr_has_bare_return(x),
        SubPart::Body(body) => found |= has_bare_return(body),
        SubPart::ForTarget(_) => {}
    });
    found
}

/// 生成コードが文字数を数える関数（`fn_defs` が使うものだけ）。`@_ar_int_len(i64)` は `str(n)` の文字数（符号と桁）、
/// `@_ar_text_len(ptr)` は `str` のスロット・領域（`SharedText` のポインタ・ボックスのポインタが空なら 0）の文字数（UTF-8 の続きのバイトでないバイトの数）、
/// `@_ar_text_box_len(ptr, i64)` はボックス（空なら第 2 引数）のバイトの長さ（D-11: 長さはボックスの頭の書いた長さ・object_memory_plan.md 3-6）。
pub(super) fn len_helpers(fn_defs: &str) -> String {
    use crate::shared_text::{TEXT_DATA_OFFSET, TEXT_HEAD_OFFSET, TEXT_USED_OFFSET};
    let mut out = String::new();
    if fn_defs.contains("@_ar_int_len(") {
        // 絶対値を符号なしで数える（`i64::MIN` の `0 - n` は 2^63 として正しい）
        out.push_str(
            "\ndefine internal i64 @_ar_int_len(i64 %n) {
entry:
  %neg = icmp slt i64 %n, 0
  %m = sub i64 0, %n
  %u = select i1 %neg, i64 %m, i64 %n
  %s = zext i1 %neg to i64
  br label %loop
loop:
  %v = phi i64 [ %u, %entry ], [ %q, %loop ]
  %c = phi i64 [ 1, %entry ], [ %c1, %loop ]
  %q = udiv i64 %v, 10
  %c1 = add i64 %c, 1
  %more = icmp uge i64 %v, 10
  br i1 %more, label %loop, label %done
done:
  %r = add i64 %c, %s
  ret i64 %r
}
",
        );
    }
    if fn_defs.contains("@_ar_text_box_len(") || fn_defs.contains("@_ar_text_len(") {
        out.push_str(&format!(
            "\ndefine internal i64 @_ar_text_box_len(ptr %h, i64 %none) alwaysinline {{
entry:
  %null = icmp eq ptr %h, null
  br i1 %null, label %done, label %read
read:
  %up = getelementptr inbounds i8, ptr %h, i64 {TEXT_USED_OFFSET}
  %u = load i32, ptr %up, align 4
  %n = zext i32 %u to i64
  br label %done
done:
  %r = phi i64 [ %none, %entry ], [ %n, %read ]
  ret i64 %r
}}
"
        ));
    }
    if fn_defs.contains("@_ar_text_len(") {
        out.push_str(&format!(
            "\ndefine internal i64 @_ar_text_len(ptr %t) {{
entry:
  %hp = getelementptr inbounds i8, ptr %t, i64 {TEXT_HEAD_OFFSET}
  %head = load ptr, ptr %hp, align 8
  %len = call i64 @_ar_text_box_len(ptr %head, i64 0)
  %data = getelementptr inbounds i8, ptr %head, i64 {TEXT_DATA_OFFSET}
  %empty = icmp eq i64 %len, 0
  br i1 %empty, label %done, label %loop
loop:
  %i = phi i64 [ 0, %entry ], [ %i1, %loop ]
  %c = phi i64 [ 0, %entry ], [ %c1, %loop ]
  %p = getelementptr inbounds i8, ptr %data, i64 %i
  %b = load i8, ptr %p, align 1
  %top = and i8 %b, -64
  %cont = icmp eq i8 %top, -128
  %one = select i1 %cont, i64 0, i64 1
  %c1 = add i64 %c, %one
  %i1 = add i64 %i, 1
  %more = icmp ult i64 %i1, %len
  br i1 %more, label %loop, label %done
done:
  %r = phi i64 [ 0, %entry ], [ %c1, %loop ]
  ret i64 %r
}}
"
        ));
    }
    out
}
