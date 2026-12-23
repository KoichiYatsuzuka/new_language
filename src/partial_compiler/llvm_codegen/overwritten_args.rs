// llvm_codegen/overwritten_args.rs — `head = Node(i, head)` の `head` を写さずに生成へ渡す（open_bugs.md の #6・2026-12-23）。
//
// 生成の引数が、その文が書き換える変数の今の値なら、文を終えると変数の参照は無くなる。生成のコールバックへそう知らせ
// （`ArgOrigins::overwritten`）、入れ子の値をたどらずに格納させる。知らせないと、変数と共有しているとみなして、つなぐたびに連なり全体を写した。
//
// 知らせ方: 生成のコールバックのフラグ `built`（bit i = 引数 i が生成の結果）を、作りたてのフラグ `fresh` 無しで立てる（[`GenCtx::overwritten_mask`]）。
// 生成の結果はいつも `fresh` も立つので、組み合わせで見分けられる。⚠ この組み合わせを知らない exe は「生成の結果で、参照カウントが 1」を確かめて外れ、
// 今までどおり写す（結果は同じ・`OBJECT_LAYOUT` は変えなくてよい）。
//
// ⚠ コンパイル済みコードの変数はアリーナのスロットのハンドルで、同じスロットのハンドルをほかの所が持っていても参照カウントに出ない。そこで、変数の
// ハンドルがほかの所に残らないと分かる変数（[`overwritten_candidates`]）だけを対象にする:
// - 関数の中で 1 度だけ `mut` で宣言した変数（仮引数は、呼んだ側の変数のハンドルそのものなので外す）
// - 文をまたいで値を持ち続ける所に現れない: `for` の対象・`match` の対象・`const` の初期化式・`let a, let b = ..`・`yield` など・
//   ブロック式の中・`finally` の中・`finally` を持つ `try` の中の `return`・入れ子の関数や `async` の本体

use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;
use std::collections::{HashMap, HashSet};

use super::*;

/// 本体を走査して集めたもの（[`overwritten_candidates`] の材料）。
///
/// - `decls`: 名前ごとの宣言の数（仮引数・`for` の変数・入れ子の関数の中も数える）
/// - `muts`: 関数の中の `mut` の宣言の名前
/// - `held`: 値のハンドルが文をまたいで残りうる所に現れた名前
/// - `finally_depth`: いま中にいる、`finally` を持つ `try` の数（`return` の値を持ったまま `finally` の本体が走る）
#[derive(Default)]
struct Scan {
    decls: HashMap<String, usize>,
    muts: HashSet<String>,
    held: HashSet<String>,
    finally_depth: usize,
}

impl Scan {
    fn declare(&mut self, name: &str) {
        *self.decls.entry(name.to_string()).or_default() += 1;
    }

    /// 文の配列を走査する。`held` は、ここに現れた名前を全部外すか。
    fn stmts(&mut self, body: &[Stmt], held: bool) {
        for st in body {
            self.stmt(st, held);
        }
    }

    fn stmt(&mut self, stmt: &Stmt, held: bool) {
        crate::decl_names::each_declared_name(stmt, &mut |n, _, _| self.declare(n));
        // この文の式の値が、文の本体を実行している間や、文の後まで残りうるか
        let keeps = match stmt {
            Stmt::Mut(name, ..) => {
                self.muts.insert(name.clone());
                false
            }
            Stmt::Let(..) | Stmt::Assign { .. } | Stmt::CompoundAssign { .. } | Stmt::AttrAssign { .. } | Stmt::AttrCompoundAssign { .. } => false,
            Stmt::Expr(..) | Stmt::If { .. } | Stmt::While { .. } => false,
            Stmt::Return(..) => self.finally_depth > 0,
            // ⚠ ほかの文（`for`・`match`・`const`・`return`・`raise` など）は全部「残りうる」とする（外すだけなら今までどおり写すので安全）
            _ => true,
        };
        let finally = match stmt {
            Stmt::Try { finally_body: Some(b), .. } => Some(b.as_ptr()),
            _ => None,
        };
        self.finally_depth += usize::from(finally.is_some());
        crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.expr(e, held || keeps),
            StmtPart::Control(b) => self.stmts(b, held || finally == Some(b.as_ptr())),
            StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) => self.declare(n),
            StmtPart::TargetName(n) => {
                if held || keeps {
                    self.held.insert(n.to_string());
                }
            }
            StmtPart::FnBody { params, body } => {
                for p in params {
                    self.declare(&p.name);
                }
                self.stmts(body, true);
            }
            StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => self.stmts(b, true),
            // 別のモジュールの本体（このフレームの名前とは無関係）
            StmtPart::ModuleBody(_) => {}
        });
        self.finally_depth -= usize::from(finally.is_some());
    }

    fn expr(&mut self, expr: &Expr, held: bool) {
        if held {
            if let Some(n) = ident_name(expr) {
                self.held.insert(n.to_string());
            }
        }
        crate::expr_walk::each_subpart(expr, &mut |part| match part {
            SubPart::Plain(e) => self.expr(e, held),
            // ブロック式の条件・対象・本体（外の式の途中の値が残っている間に走る）
            SubPart::Control(e) | SubPart::MatchPattern(e) => self.expr(e, true),
            SubPart::Body(b) => self.stmts(b, true),
            SubPart::ForTarget(n) => self.declare(n),
        });
    }
}

/// 関数（仮引数 `params`・本体 `body`）の、今の値を生成へ写さずに渡してよいローカル変数。
pub(super) fn overwritten_candidates(params: &[Param], body: &[Stmt]) -> HashSet<String> {
    let mut s = Scan::default();
    for p in params {
        s.declare(&p.name);
    }
    s.stmts(body, false);
    let Scan { decls, muts, held, .. } = s;
    muts.into_iter().filter(|n| decls.get(n) == Some(&1) && !held.contains(n)).collect()
}

impl GenCtx<'_> {
    /// `name = value` の値を出す。`value` がクラスの生成で `name` が候補（[`overwritten_candidates`]）なら、引数の `name` を控えさせる
    /// （[`Self::mark_overwritten_args`]）。
    pub(super) fn gen_assigned_value(&mut self, name: &str, value: &Expr) -> (String, Ty) {
        if let Expr::Call { args, .. } = value {
            if !args.is_empty() && self.overwritten_cands.contains(name) && !self.typed_mode && !self.blk_mode {
                self.overwriting = Some((args.as_ptr() as usize, name.to_string()));
            }
        }
        let r = self.gen_expr(value);
        self.overwriting = None;
        r
    }

    /// クラスの生成（書いた引数 `args`・評価済みの `vals`）が代入 `x = C(..)` の右辺そのものなら、`x` の今の値を渡す引数のレジスタを控える。
    /// 型がこのモジュールの外のクラスでもよいが、インスタンスか `None` と分かるものだけ（`list` などはポインタを覚える経路が別にある）。
    pub(super) fn mark_overwritten_args(&mut self, args: &[CallArg], vals: &[(String, Ty)]) {
        // 引数の配列のポインタで、右辺そのものの呼び出しと照らす（右辺の引数の中の生成と取り違えない）
        let Some((_, name)) = self.overwriting.take_if(|(at, _)| *at == args.as_ptr() as usize) else { return };
        for (a, (v, vt)) in args.iter().zip(vals) {
            let CallArg::Positional(e) = a else { return };
            if ident_name(e) == Some(name.as_str()) && *vt == Ty::Handle && self.static_type(e).is_some_and(is_instance_or_none) {
                self.overwritten_regs.insert(v.clone());
            }
        }
    }

    /// 生成の引数の配列（種類とレジスタ）のうち、書き換える変数の今の値（bit i = 引数 i）。
    pub(super) fn overwritten_mask(&self, words: &[(i64, String)]) -> u32 {
        words
            .iter()
            .enumerate()
            .take(31)
            .filter(|(_, (kind, v))| *kind == 0 && self.overwritten_regs.contains(v))
            .fold(0, |m, (i, _)| m | 1 << i)
    }
}

/// `t` が、クラスのインスタンスか `None` だけの型か（`Node`・`Option[Node]`・絞り込んだ `None`）。
fn is_instance_or_none(t: &T) -> bool {
    match t {
        T::NamedInstance(_) | T::None => true,
        T::Union(ts) => ts.iter().all(is_instance_or_none),
        _ => false,
    }
}
