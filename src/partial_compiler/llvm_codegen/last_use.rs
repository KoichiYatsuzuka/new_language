//! `mut` のローカル変数を最後に読む所で、変数が持つ値をクラスの生成へ「移す」読みを探す（object_memory_plan.md 3-7）。
//!
//! `C(.., xs, ..)` の `xs` が `mut` の変数なら、合成した `__init__` の `let` の仮引数は値を写す（言語の規則）。ただし変数がこの
//! 読みの後に二度と読まれないなら、変数の持つ参照はこの読みで最後なので、その参照を生成に手放しても見え方は変わらない
//! （生成は「誰とも共有していない値は写さない」・copy_alloc_speed_plan.md 2-2 の規則で、ほかに持ち主がいれば今までどおり写す）。
//! ⇒ 生成コードは、その読みのレジスタを「作りたての値を積んだ欄」（`GenCtx::fresh_regs`）と同じ印で渡す（コールバックは欄から
//! 値を取り出す）。
//!
//! ⚠ 生成コードの変数はハンドル（アリーナの欄の番号）を持ち、`x = y`（`Stmt::Assign`）と `const c = y` は**同じ欄の番号**を写す。
//!   取り出すと別の名前から見える値まで消えるので、移してよいのは次の全部を満たす読みだけにする（足りなければ移さない＝今までどおり写す）:
//!   - 変数は同じ文の並び（ブロック）の `mut x = ..` で宣言した（`mut` の宣言は値を写すか作りたての欄を受け取るので、欄はこの変数だけのもの）
//!   - 宣言より後の文全部（入れ子の本体も）で、`x` の出現がその 1 つだけ（代入の左辺・同じ名前の宣言・`for` の変数・`except .. as` も
//!     出現と数える。入れ子の `fn` の本体に名前があれば移さない）
//!   - その出現が、その並びの文（式文・`let` / `mut` / `const` の初期化式・代入の右辺・`return`）の式から、呼び出しの引数と
//!     メソッドの受け手だけをたどって届く**呼び出しの位置引数そのもの**（ループ・条件・ブロック式の中にない。並びの文は、並びが
//!     走るたびに 1 回だけ走る）
//!
//! 使う側（`gen_call` のクラスの生成）は、その引数がハンドル（`Ty::Handle`）のときだけ印を付ける。

use std::collections::HashSet;

use crate::ast::{CallArg, Expr, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;

/// 数えた出現が「移してはいけない」ことを表す大きな数（代入の左辺・同じ名前の宣言など）。
const DISQUALIFIED: usize = 1 << 20;

/// 関数の本体 `body` で、`mut` で宣言したローカル変数を最後に読む、呼び出しの位置引数の `Expr::Ident` の `node_id` の集合。
/// 入れ子の `fn` / `gen` の本体には降りない（持ち上げた入れ子の `fn` は自分の本体で同じことをする）。
///
/// 例: `while i < n: mut tr: list[float] = []; xs.append(Body(.., tr, ..))` の `tr` の `node_id` を返す。
pub(super) fn moved_call_args(body: &[Stmt]) -> HashSet<u32> {
    let mut out = HashSet::new();
    walk_block(body, &mut out);
    out
}

/// 文の並び `stmts` の `mut` の宣言ごとに移せる読みを探し、入れ子の並びにも降りる。
fn walk_block(stmts: &[Stmt], out: &mut HashSet<u32>) {
    for (k, s) in stmts.iter().enumerate() {
        if let Stmt::Mut(name, _, _, _) = s {
            if let Some(id) = single_moved_arg(&stmts[k + 1..], name) {
                out.insert(id);
            }
        }
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) => walk_expr_bodies(e, out),
            StmtPart::Control(b) => walk_block(b, out),
            // 別フレーム・パターン・束縛の名前には移す読みを探さない
            StmtPart::MatchPattern(_)
            | StmtPart::ForTarget(_)
            | StmtPart::ExceptAlias(_)
            | StmtPart::TargetName(_)
            | StmtPart::FnBody { .. }
            | StmtPart::GenBody(_)
            | StmtPart::TypeBody(_)
            | StmtPart::ProtocolBody(_)
            | StmtPart::ModuleBody(_)
            | StmtPart::AsyncBody(_) => {}
        });
    }
}

/// 式 `e` の中のブロック式などの文の並びに降りる。
fn walk_expr_bodies(e: &Expr, out: &mut HashSet<u32>) {
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) => walk_expr_bodies(x, out),
        SubPart::Body(b) => walk_block(b, out),
        SubPart::ForTarget(_) | SubPart::MatchPattern(_) => {}
    });
}

/// 宣言の後の文 `rest` で `name` の出現がちょうど 1 つで、それが移せる位置引数なら、その `node_id`。
fn single_moved_arg(rest: &[Stmt], name: &str) -> Option<u32> {
    if count_block(rest, name) != 1 {
        return None;
    }
    rest.iter().find_map(|s| moved_arg_of_stmt(s, name))
}

/// 並びの文 `s` の式から、呼び出しの引数と受け手だけをたどって届く `name` の位置引数の `node_id`。
fn moved_arg_of_stmt(s: &Stmt, name: &str) -> Option<u32> {
    match s {
        Stmt::Expr(e) | Stmt::Let(_, _, e, _) | Stmt::Mut(_, _, e, _) | Stmt::Const(_, _, e, _) | Stmt::Assign { value: e, .. } => {
            moved_arg_of_expr(e, name)
        }
        Stmt::Return(Some(e), _) => moved_arg_of_expr(e, name),
        _ => None,
    }
}

/// 呼び出しの連なり `e`（位置引数・メソッドの受け手）の中の `name` の位置引数の `node_id`（0 でないもの）。
fn moved_arg_of_expr(e: &Expr, name: &str) -> Option<u32> {
    let Expr::Call { func, args, .. } = e else { return None };
    for a in args {
        let CallArg::Positional(x) = a else { continue };
        if let Expr::Ident { name: n, node_id, .. } = x {
            if n == name && *node_id != 0 {
                return Some(*node_id);
            }
        }
        if let Some(id) = moved_arg_of_expr(x, name) {
            return Some(id);
        }
    }
    match func.as_ref() {
        Expr::Attr { object, .. } => moved_arg_of_expr(object, name),
        _ => None,
    }
}

/// 文の並び `stmts` の `name` の出現の数（移してはいけない形は [`DISQUALIFIED`] を足す）。
fn count_block(stmts: &[Stmt], name: &str) -> usize {
    stmts.iter().map(|s| count_stmt(s, name)).sum()
}

/// 文 `s` の `name` の出現の数。同じ名前の宣言・代入の左辺・`for` の変数・`except .. as` の別名・入れ子の本体での出現は
/// [`DISQUALIFIED`]。
fn count_stmt(s: &Stmt, name: &str) -> usize {
    let mut n = 0;
    crate::decl_names::each_declared_name(s, &mut |d, _, _| {
        if d == name {
            n += DISQUALIFIED;
        }
    });
    crate::stmt_walk::each_subpart(s, &mut |part| match part {
        StmtPart::Expr(e) | StmtPart::MatchPattern(e) => n += count_expr(e, name),
        StmtPart::Control(b) => n += count_block(b, name),
        StmtPart::ForTarget(t) | StmtPart::ExceptAlias(t) | StmtPart::TargetName(t) => {
            if t == name {
                n += DISQUALIFIED;
            }
        }
        StmtPart::FnBody { body, .. } | StmtPart::GenBody(body) | StmtPart::AsyncBody(body) => {
            if super::lift::body_mentions(body, name) {
                n += DISQUALIFIED;
            }
        }
        // 型・プロトコルの本体と別モジュールは関数の中に書けない（書けても変数を読めない）
        StmtPart::TypeBody(_) | StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
    });
    n
}

/// 式 `e` の `name` の出現の数。
fn count_expr(e: &Expr, name: &str) -> usize {
    if let Expr::Ident { name: x, .. } = e {
        return usize::from(x == name);
    }
    let mut n = 0;
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => n += count_expr(x, name),
        SubPart::Body(b) => n += count_block(b, name),
        SubPart::ForTarget(t) => {
            if t == name {
                n += DISQUALIFIED;
            }
        }
    });
    n
}
