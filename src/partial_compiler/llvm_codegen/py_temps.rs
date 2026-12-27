// llvm_codegen/py_temps.rs — 文の途中で読んだ Python のオブジェクトを、文の終わりに手放す（open_bugs.md の #130）。
//
// 生成コードが読んだ値はアリーナのスロットに積まれ、関数を抜けるかループの反復が終わるまで残る。Arrow の値なら結果は変わらないが、
// Python のオブジェクトは CPython の参照を 1 つ持ち続けるので、後の文で `sys.getrefcount(self)` が CPython・VM より多くなり
// （numpy の `resize` は「ほかから参照されている」エラーになる）、Python のデストラクタの呼ばれる時も遅れた。
//
// 例: `if d["a"] is m.Node:` の後の `d["a"]["k"] = 1`、`let n = len(d["a"])` の後の同じ文
//
// 読んだ値がスロットに残りうる文と、`if` / `while` の条件・`match` の対象だけを、保存点と巻き戻しで挟む。文が書いたローカル変数の
// ハンドルは残す（ループの反復の終わりと同じ `CB_COMPACT_MANY`）。
// 変数に入れ直す前の値（`mut v = d["a"]` の後の `v = m.node()`）は、変数のスロットに残る。新しい値を書いた後に `CB_DROP_SLOT` で手放す
// （[`GenCtx::drop_rebound`]・open_bugs.md の #171）。

use super::py_params::may_hold_python;
use super::*;
use crate::ast::TupleTarget;
use crate::expr_walk::{each_subpart, SubPart};

/// 巻き戻す区切り（[`GenCtx::begin_py_temps`]）。
pub(super) struct PyTemps {
    /// 始まりの保存点（`CB_ARENA_SAVE` の結果のレジスタ）
    save: String,
    /// 始まりまでに数えた積む箇所の数
    pushes: usize,
    /// 始まりの `handle_store_log` の長さ
    log_len: usize,
}

impl<'a> GenCtx<'a> {
    /// 式 `e` の値が、読んだスロットに残る Python のオブジェクトか（Python のモジュールの名前・ローカル変数は除く）。
    fn is_python_temp(&self, e: &Expr) -> bool {
        match e {
            Expr::Ident { name, .. } => !self.is_local(name) && self.static_type(e).is_some() && self.python_global(e),
            Expr::Call { .. } | Expr::Attr { .. } | Expr::Subscript { .. } => {
                self.python_value(e)
                    || (self.python_result(e) || self.read_from_any(e)) && self.static_type(e).is_none_or(|t| may_hold_python(t, &self.arrow_classes))
            }
            _ => false,
        }
    }

    /// `e` が、型が `Any` の値（Python のオブジェクトでありうる）の読み・呼び出しか（`x: Any` の `x["a"]`・`x.f`・`x.m()`）。
    fn read_from_any(&self, e: &Expr) -> bool {
        let source = match e {
            Expr::Call { func, .. } => match &**func {
                Expr::Attr { object, .. } => object,
                _ => func,
            },
            Expr::Attr { object, .. } | Expr::Subscript { object, .. } => object,
            _ => return false,
        };
        matches!(self.static_type(source), Some(crate::type_check::InferredType::Any))
    }

    /// 式 `e` を評価すると Python のオブジェクトがスロットに残るか。`taken` は `e` の値を使う側がスロットから取り出すか（Python の
    /// 呼び出しのレシーバと引数・`fresh_regs`）。中に文の本体・束縛を持つ式は、巻き戻してよいか決められないので `None`。
    fn leaves_python(&self, e: &Expr, taken: bool) -> Option<bool> {
        let mut found = !taken && self.is_python_temp(e);
        // 取り出される部分式: メソッドのレシーバと、Python の関数・メソッドの引数
        let (receiver, args_taken) = match e {
            Expr::Call { func, .. } => match &**func {
                Expr::Attr { object, .. } => (Some((&**func, &**object)), self.python_value(object)),
                f => (None, self.python_callee(f)),
            },
            _ => (None, false),
        };
        let mut known = true;
        each_subpart(e, &mut |part| match part {
            SubPart::Plain(sub) => {
                let sub = match receiver {
                    // `o.m(..)` は `o.m` を値として読まない
                    Some((func, object)) if std::ptr::eq(func, sub) => self.leaves_python(object, true),
                    _ => self.leaves_python(sub, args_taken),
                };
                known &= sub.is_some();
                found |= sub == Some(true);
            }
            SubPart::Control(_) | SubPart::Body(_) | SubPart::ForTarget(_) | SubPart::MatchPattern(_) => known = false,
        });
        known.then_some(found)
    }

    /// `exprs` のどれかを評価すると Python のオブジェクトがスロットに残るなら、保存点を取る。コールバックを使えない変種
    /// （typed / ポインタで呼ぶ）・到達しない位置では何もしない。
    pub(super) fn begin_py_temps(&mut self, exprs: &[&Expr]) -> Option<PyTemps> {
        if self.py_names.is_empty() || self.terminated || self.typed_mode || self.blk_mode {
            return None;
        }
        let mut found = false;
        for e in exprs {
            found |= self.leaves_python(e, false)?;
        }
        if !found {
            return None;
        }
        let (pushes, log_len) = (self.push_sites, self.handle_store_log.len());
        let save = self.call_cb(CB_ARENA_SAVE, &[]);
        Some(PyTemps { save, pushes, log_len })
    }

    /// 文 `stmt` の [`Self::begin_py_temps`]。値を計算して書くだけの文（本体を持たず、抜けない文）だけを見る。
    pub(super) fn begin_stmt_py_temps(&mut self, stmt: &Stmt) -> Option<PyTemps> {
        match stmt {
            Stmt::Expr(e, ..) | Stmt::Let(_, _, e, _) | Stmt::Mut(_, _, e, _) | Stmt::Const(_, _, e, _) => self.begin_py_temps(&[e]),
            Stmt::LetTuple { value, .. } | Stmt::Assign { value, .. } | Stmt::CompoundAssign { value, .. } => self.begin_py_temps(&[value]),
            Stmt::AttrAssign { target, value, .. } | Stmt::AttrCompoundAssign { target, value, .. } => {
                // `o.f = v` / `o[k] = v` は `o` をスロットから取り出し、`o.f` を値として読まない
                match target {
                    Expr::Subscript { object, index, .. } => self.begin_assign_py_temps(object, &[index, value]),
                    Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => self.begin_assign_py_temps(object, &[value]),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// `object` への代入の [`Self::begin_py_temps`]: `object` の値はスロットから取り出されるので、その中と `rest` だけを見る。
    fn begin_assign_py_temps(&mut self, object: &Expr, rest: &[&Expr]) -> Option<PyTemps> {
        match self.leaves_python(object, true)? {
            true => self.begin_py_temps(&[&[object], rest].concat()),
            false => self.begin_py_temps(rest),
        }
    }

    /// 文の終わり: 文が書いたローカル変数のハンドルだけを残して巻き戻す。
    ///
    /// `stmt` が変数の宣言で、変数がハンドルか数の領域でない（アリーナの値を借りるポインタで持つ形）なら、借りた値が消えるので巻き戻さない。
    pub(super) fn end_stmt_py_temps(&mut self, stmt: &Stmt, t: Option<PyTemps>) {
        let Some(t) = t else { return };
        if self.terminated {
            return;
        }
        let names: Vec<&str> = match stmt {
            Stmt::Let(n, ..) | Stmt::Mut(n, ..) | Stmt::Const(n, ..) => vec![n],
            Stmt::LetTuple { targets, .. } => targets
                .iter()
                .filter_map(|t| match t {
                    TupleTarget::Let(n) | TupleTarget::Mut(n) | TupleTarget::Bare(n) => Some(n.as_str()),
                    TupleTarget::Wildcard => None,
                })
                .collect(),
            Stmt::Assign { name, .. } | Stmt::CompoundAssign { name, .. } => vec![name],
            _ => Vec::new(),
        };
        let mut live: Vec<String> = Vec::new();
        for p in &self.handle_store_log[t.log_len..] {
            if !live.contains(p) {
                live.push(p.clone());
            }
        }
        for name in names.into_iter().filter(|n| *n != "_") {
            let kept = match self.locals.get(name) {
                Some((_, Ty::Int | Ty::Float | Ty::Bool)) => true,
                Some((p, Ty::Handle)) => live.contains(p),
                // 大域変数・セルへ書いた値と、`str` のローカルの領域の値（参照を 1 つ持つ・`str_locals.rs`）は、そちらが持つ
                None => self.place_of(name).is_some() || self.str_slots.contains_key(name),
            };
            if !kept {
                return;
            }
        }
        self.compact_live(&live, &t.save);
        if live.is_empty() {
            self.push_sites = t.pushes;
        }
    }

    /// 条件の終わり（結果は `i1`・残すハンドルは無い）: 巻き戻し、条件の中で積む箇所を数えなかったことにする。
    pub(super) fn end_cond_py_temps(&mut self, t: Option<PyTemps>) {
        let pushes = t.as_ref().map(|t| t.pushes);
        if self.rewind_py_temps(&t) {
            self.push_sites = pushes.expect("a rewound region has its push count");
        }
    }

    /// 残すハンドルの無い経路で巻き戻す（`match` のアームの本体の前は、アームごとに呼ぶ）。戻り値は巻き戻したか。
    pub(super) fn rewind_py_temps(&mut self, t: &Option<PyTemps>) -> bool {
        match t {
            Some(t) if !self.terminated && self.handle_store_log.len() == t.log_len => {
                self.call_cb(CB_ARENA_COMPACT, &["i64 0".to_string(), format!("i64 {}", t.save)]);
                true
            }
            _ => false,
        }
    }

    /// ローカル変数（領域 `ptr`・種類 `ty`）に `value` を入れ直す前のハンドル。入れ直した後で [`Self::drop_rebound`] に渡す。Python の
    /// オブジェクトを持ちえない所と、式の中の本体（評価の途中の値が同じハンドルを持ちうる）では `None`。
    pub(super) fn handle_to_rebind(&mut self, ptr: &str, ty: Ty, value: &Expr) -> Option<String> {
        use crate::type_check::InferredType as T;
        let no_python = self.py_names.is_empty() || self.typed_mode || self.blk_mode || ty != Ty::Handle || !self.block_stack.is_empty();
        if no_python || self.static_type(value).is_some_and(|t| *t != T::None && !may_hold_python(t, &self.arrow_classes)) {
            return None;
        }
        let old = self.fresh_reg();
        self.ec(&format!("{old} = load i64, ptr {ptr}"));
        Some(old)
    }

    /// 入れ直した変数の前のハンドル `old` の値を手放す（`CB_DROP_SLOT`）。入れ直した後の変数を含むローカル変数と、呼び出し元が渡した
    /// 仮引数のハンドルのどれかと同じスロットなら、実行時に何もしない。
    pub(super) fn drop_rebound(&mut self, old: Option<String>) {
        let Some(old) = old else { return };
        if self.terminated {
            return;
        }
        let mut kept: Vec<String> = self.locals.values().filter(|(_, t)| *t == Ty::Handle).map(|(p, _)| p.clone()).collect();
        kept.sort();
        kept.dedup();
        let mut regs: Vec<String> = self.py_param_regs.clone();
        for p in kept {
            let r = self.fresh_reg();
            self.ec(&format!("{r} = load i64, ptr {p}"));
            regs.push(r);
        }
        let n = regs.len();
        let arr = format!("%_keep{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{arr} = alloca [{n} x i64], align 8"));
        for (i, r) in regs.iter().enumerate() {
            let slot = self.fresh_reg();
            self.ec(&format!("{slot} = getelementptr inbounds [{n} x i64], ptr {arr}, i32 0, i32 {i}"));
            self.ec(&format!("store i64 {r}, ptr {slot}"));
        }
        self.call_cb(CB_DROP_SLOT, &[format!("i64 {old}"), format!("ptr {arr}"), format!("i32 {n}")]);
    }

    /// `if` / `while` の条件を評価する（[`Self::gen_cond`]）。条件が読んだ Python のオブジェクトは、分岐の前に手放す。
    pub(super) fn gen_branch_cond(&mut self, cond: &Expr) -> String {
        let t = self.begin_py_temps(&[cond]);
        let c = self.gen_cond(cond);
        self.end_cond_py_temps(t);
        c
    }
}
