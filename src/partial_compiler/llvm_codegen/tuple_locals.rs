// llvm_codegen/tuple_locals.rs — 要素が数の `tuple` のローカルと仮引数を、要素ごとの変数で持つ（object_memory_plan.md 3-27 の ⅵ）。
//
// `tuple` は作った後に変わらないので、要素が全部 `int` / `float` の組は、ブロックを持たずに要素の数だけの変数（`%_al_<名前>.t<i>`）で持てる:
// - `let t = (a, b)`（リテラル）: 要素を評価して変数へ入れる。組もハンドルも作らない
// - `let t = f(..)` などほかの式: 値を 1 回だけ分解して（`CB_UNPACK`）変数へ入れる。束縛（`CB_BIND_VALUE`）はしない
// - `let` の仮引数 `t: tuple[int, float]`: 入口で 1 回だけ分解する（仮引数の変数はそのまま残すので、ほかの形の読みは今までどおり）
// - 読む形: `t[c]`（`c` は範囲の中の整数のリテラル・負も）は変数・`len(t)` は定数・`let a, let b = t` は変数を写す
// - ローカルを上のほかの形で読む所（安全網・走査が外すので通らないはず）: 変数から組を作る（`make_seq`）
//
// 当てはまるローカル（[`GenCtx::tuple_local_candidates`]）: 関数の中で宣言が 1 つだけの `let` で、ほかに現れるのが全部上の読む形（入れ子の関数・
// `gen`・`async` の本体の外）のもの。静的な型が要素の数の `tuple[..]` で、注釈があれば同じ型。仮引数は、`let` で注釈が同じ形、名前を
// 宣言し直さず、上の読む形が少なくとも 1 つあるもの（入口で分解する手間が読みで返る）。

use crate::ast::{CallArg, Expr, Param, Stmt, TupleTarget, UnaryOp};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;
use std::collections::{HashMap, HashSet};
use super::*;

/// 要素ごとの変数で持つ `tuple` 1 つ（[`GenCtx::tuple_locals`] の値）。
///
/// - `elems`: 要素ごとの (変数の領域, 型区分 `Ty::Int` / `Ty::Float`)
/// - `param`: 仮引数か（変数そのものも残っているので、安全網は要らない）
#[derive(Clone, Debug)]
pub(super) struct TupleLocal {
    elems: Vec<(String, Ty)>,
    param: bool,
}

/// 要素の型区分（要素が全部 `int` / `float` の 1 つ以上の組だけ）。
fn elem_tys(t: &T) -> Option<Vec<Ty>> {
    match t {
        T::Tuple(ts) if !ts.is_empty() => ts.iter().map(super::num::num_ty).collect(),
        _ => None,
    }
}

/// 整数のリテラル（`-c` も）の値。
fn int_lit(e: &Expr) -> Option<i64> {
    match e {
        Expr::Int(c) => Some(*c),
        Expr::UnaryOp { op: UnaryOp::Neg, operand } => match &**operand {
            Expr::Int(c) => c.checked_neg(),
            _ => None,
        },
        _ => None,
    }
}

/// 添字 `c` の要素の位置（`n` 要素の組・範囲の外は `None`）。
fn elem_pos(c: i64, n: usize) -> Option<usize> {
    let n = n as i64;
    let p = if c < 0 { c + n } else { c };
    (0..n).contains(&p).then_some(p as usize)
}

/// 分解の左辺が `n` 要素の組に合うか（`_` を最後に置くと残りを捨てる）。
fn targets_fit(targets: &[TupleTarget], n: usize) -> bool {
    match targets.last() {
        Some(TupleTarget::Wildcard) => targets.len() - 1 <= n,
        Some(_) => targets.len() == n,
        None => false,
    }
}

/// 本体の走査。式はポインタで覚える（走査の間も後も、関数の本体〔AST〕は動かない）。
#[derive(Default)]
struct TScan {
    decls: HashMap<String, usize>,
    /// 候補の宣言 → (初期化式, 注釈)
    cands: HashMap<String, (*const Expr, Option<String>)>,
    /// 上の読む形のほかに現れた名前
    bad: HashSet<String>,
    /// (名前, 添字の式)（`t[c]`）
    idx: Vec<(String, *const Expr)>,
    /// (名前, 左辺の数・最後が `_` か)（`let a, let b = t`）
    unpacks: Vec<(String, usize, bool)>,
    /// 要素を読んだ名前（`t[c]`・分解）
    reads: HashSet<String>,
}

fn tscan_stmts(body: &[Stmt], nested: bool, s: &mut TScan) {
    for st in body {
        tscan_stmt(st, nested, s);
    }
}

fn tscan_stmt(stmt: &Stmt, nested: bool, s: &mut TScan) {
    crate::decl_names::each_declared_name(stmt, &mut |n, _, _| *s.decls.entry(n.to_string()).or_default() += 1);
    if !nested {
        match stmt {
            Stmt::Let(name, ann, e, _) => {
                s.cands.insert(name.clone(), (e as *const Expr, ann.clone()));
                tscan_expr(e, nested, s);
                return;
            }
            Stmt::LetTuple { targets, value, .. } if ident_name(value).is_some() => {
                let n = ident_name(value).unwrap_or_default().to_string();
                let wild = matches!(targets.last(), Some(TupleTarget::Wildcard));
                s.unpacks.push((n.clone(), targets.len(), wild));
                s.reads.insert(n);
                return;
            }
            _ => {}
        }
    }
    crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
        StmtPart::Expr(e) | StmtPart::MatchPattern(e) => tscan_expr(e, nested, s),
        StmtPart::Control(b) => tscan_stmts(b, nested, s),
        StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) => {}
        StmtPart::TargetName(n) => {
            s.bad.insert(n.to_string());
        }
        StmtPart::FnBody { params, body } => {
            for p in params {
                *s.decls.entry(p.name.clone()).or_default() += 1;
            }
            tscan_stmts(body, true, s);
        }
        StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => tscan_stmts(b, true, s),
        StmtPart::ModuleBody(_) => {}
    });
}

fn tscan_expr(expr: &Expr, nested: bool, s: &mut TScan) {
    if !nested {
        match expr {
            // `t[c]`
            Expr::Subscript { object, index, .. } if ident_name(object).is_some() && !matches!(**index, Expr::Slice { .. }) => {
                let n = ident_name(object).unwrap_or_default().to_string();
                s.idx.push((n.clone(), &**index as *const Expr));
                s.reads.insert(n);
                tscan_expr(index, nested, s);
                return;
            }
            // `len(t)`（仮引数を分解する理由にはしない）
            Expr::Call { func, args, .. } if ident_name(func) == Some("len") => {
                if let [CallArg::Positional(a)] = args.as_slice() {
                    if ident_name(a).is_some() {
                        return;
                    }
                }
            }
            _ => {}
        }
    }
    if let Some(n) = ident_name(expr) {
        s.bad.insert(n.to_string());
        return;
    }
    crate::expr_walk::each_subpart(expr, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => tscan_expr(e, nested, s),
        SubPart::Body(b) => tscan_stmts(b, nested, s),
        SubPart::ForTarget(n) => *s.decls.entry(n.to_string()).or_default() += 1,
    });
}

impl GenCtx<'_> {
    /// 関数（仮引数 `params`・本体 `body`）の中で要素ごとの変数で持てる `tuple` → (ローカルなら初期化式のポインタ・仮引数なら 0, 要素の型区分)
    /// （このファイルの先頭の条件）。
    pub(super) fn tuple_local_candidates(&self, params: &[Param], body: &[Stmt]) -> HashMap<String, (usize, Vec<Ty>)> {
        let mut s = TScan::default();
        for p in params {
            *s.decls.entry(p.name.clone()).or_default() += 1;
        }
        tscan_stmts(body, false, &mut s);
        // SAFETY: 走査が覚えた式は `body` の中（この関数の間は動かない）
        let at = |p: *const Expr| -> &Expr { unsafe { &*p } };
        // 読む形が全部この組に合うか（添字は範囲の中のリテラル・分解は数が合う）
        let uses_fit = |n: &str, k: usize| {
            s.idx.iter().filter(|(m, _)| m == n).all(|(_, i)| int_lit(at(*i)).and_then(|c| elem_pos(c, k)).is_some())
                && s.unpacks.iter().filter(|(m, ..)| m == n).all(|(_, len, wild)| if *wild { len - 1 <= k } else { *len == k })
        };
        let mut out = HashMap::new();
        for p in params {
            if p.mutable || p.variadic || p.name == "self" || s.decls.get(&p.name) != Some(&1) || !s.reads.contains(&p.name) {
                continue;
            }
            let Some(tys) = p.type_ann.as_deref().and_then(|a| T::from_ann(a.trim())).as_ref().and_then(elem_tys) else { continue };
            if uses_fit(&p.name, tys.len()) {
                out.insert(p.name.clone(), (0, tys));
            }
        }
        // 静的な型（数のリテラルは注釈を持たないので種類から・リテラルの組は要素ごと）
        let ty = |e: &Expr| -> Option<T> {
            let one = |e: &Expr| match e {
                Expr::Int(_) => Some(T::Int),
                Expr::Float(_) => Some(T::Float),
                e => self.value_ty(e),
            };
            match e {
                Expr::Tuple(items) if items.iter().all(|i| !i.is_spread()) => {
                    Some(T::Tuple(items.iter().map(|i| one(i.expr())).collect::<Option<Vec<_>>>()?))
                }
                e => one(e),
            }
        };
        for (n, (init, ann)) in &s.cands {
            let init = at(*init);
            let Some(t) = ty(init) else { continue };
            let Some(tys) = elem_tys(&t) else { continue };
            if ann.as_deref().is_some_and(|a| T::from_ann(a.trim()).as_ref() != Some(&t)) {
                continue;
            }
            if s.decls.get(n) == Some(&1) && !s.bad.contains(n) && uses_fit(n, tys.len()) {
                out.insert(n.clone(), (init as *const Expr as usize, tys));
            }
        }
        out
    }

    /// `e` が要素ごとの変数で持つ `tuple` の名前なら、その記録。
    fn tuple_local_of(&self, e: &Expr) -> Option<&TupleLocal> {
        if self.typed_mode || self.blk_mode {
            return None;
        }
        self.tuple_locals.get(ident_name(e)?)
    }

    /// 要素の変数を取って記録する。
    fn tuple_elem_vars(&mut self, name: &str, tys: &[Ty]) -> Vec<(String, Ty)> {
        tys.iter().enumerate().map(|(i, &t)| (self.alloca_var(&format!("{name}.t{i}"), t), t)).collect()
    }

    /// 値のハンドル `h` を 1 回だけ分解して、要素の変数 `name.t<i>` に入れる（`CB_UNPACK`）。
    fn unpack_tuple_elems(&mut self, h: &str, name: &str, tys: &[Ty]) -> Vec<(String, Ty)> {
        let names: Vec<String> = (0..tys.len()).map(|i| format!("{name}.t{i}")).collect();
        let spec: Vec<(Option<&str>, u8)> = names.iter().zip(tys).map(|(n, &t)| (Some(n.as_str()), if t == Ty::Float { b'd' } else { b'i' })).collect();
        self.emit_unpack(h, b'L', &spec, None);
        names.iter().zip(tys).map(|(n, &t)| (self.locals[n].0.clone(), t)).collect()
    }

    /// `let name = expr` を要素ごとの変数で持つ `tuple` として出す（当てはまらなければ `false`・何も出さない）。
    pub(super) fn gen_tuple_local_decl(&mut self, name: &str, expr: &Expr) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated {
            return false;
        }
        let Some((at, tys)) = self.tuple_local_cands.get(name).cloned() else { return false };
        if at != expr as *const Expr as usize {
            return false;
        }
        let elems = match expr {
            // リテラル: 要素を左から評価してから変数へ入れる（組を作らない）
            Expr::Tuple(items) => {
                let vals: Vec<String> = items
                    .iter()
                    .zip(&tys)
                    .map(|(i, &t)| {
                        let (v, vt) = self.gen_expr(i.expr());
                        let (v, vt) = self.unbox_num(&v, vt);
                        if t == Ty::Float { self.to_f64(&v, vt) } else { self.to_i64(&v, vt) }
                    })
                    .collect();
                let elems = self.tuple_elem_vars(name, &tys);
                for ((al, t), v) in elems.iter().zip(&vals) {
                    self.store_val(*t, v, al);
                }
                elems
            }
            _ => match self.gen_tup_call(expr) {
                // 数の `tuple` を領域へ書く関数の呼び出し（3-27 の ⅹ）: 組を作らずに要素を読む
                Some(vals) => {
                    let elems = self.tuple_elem_vars(name, &tys);
                    for ((al, t), (v, vt)) in elems.iter().zip(&vals) {
                        let v = if *t == Ty::Float { self.to_f64(v, *vt) } else { self.to_i64(v, *vt) };
                        self.store_val(*t, &v, al);
                    }
                    elems
                }
                None => {
                    let (v, vt) = self.gen_expr(expr);
                    let h = self.to_handle(&v, vt);
                    self.unpack_tuple_elems(&h, name, &tys)
                }
            },
        };
        self.tuple_locals.insert(name.to_string(), TupleLocal { elems, param: false });
        true
    }

    /// 関数の入口（仮引数を変数に入れた後）: 候補の `let` 仮引数を 1 回だけ分解する。
    pub(super) fn bind_tuple_params(&mut self, params: &[Param]) {
        self.tuple_locals.clear();
        if self.typed_mode || self.blk_mode || self.terminated {
            return;
        }
        for (i, p) in params.iter().enumerate() {
            let Some((0, tys)) = self.tuple_local_cands.get(&p.name).cloned() else { continue };
            let elems = self.unpack_tuple_elems(&format!("%_h{i}"), &p.name, &tys);
            self.tuple_locals.insert(p.name.clone(), TupleLocal { elems, param: true });
        }
    }

    /// 要素 `i` の変数を読む。
    fn load_tuple_elem(&mut self, t: &TupleLocal, i: usize) -> (String, Ty) {
        let (al, ty) = t.elems[i].clone();
        let r = self.fresh_reg();
        self.ec(&format!("{r} = load {}, ptr {al}, align 8", llvm_ty(ty)));
        (r, ty)
    }

    /// `t[c]`（要素ごとの変数で持つ `tuple`）: 要素の変数。
    pub(super) fn gen_tuple_local_get(&mut self, expr: &Expr) -> Option<(String, Ty)> {
        let Expr::Subscript { object, index, .. } = expr else { return None };
        let t = self.tuple_local_of(object)?.clone();
        let pos = int_lit(index).and_then(|c| elem_pos(c, t.elems.len()))?;
        Some(self.load_tuple_elem(&t, pos))
    }

    /// `len(t)`: 要素の数（定数）。
    pub(super) fn gen_tuple_local_len(&self, a: &Expr) -> Option<String> {
        Some(self.tuple_local_of(a)?.elems.len().to_string())
    }

    /// `let a, mut b = t`: 要素の変数を写す（当てはまらなければ `false`）。
    pub(super) fn gen_tuple_local_unpack(&mut self, targets: &[TupleTarget], value: &Expr) -> bool {
        let Some(t) = self.tuple_local_of(value).cloned() else { return false };
        if !targets_fit(targets, t.elems.len()) {
            return false;
        }
        for (i, tg) in targets.iter().enumerate() {
            let (TupleTarget::Let(n) | TupleTarget::Bare(n) | TupleTarget::Mut(n)) = tg else { continue };
            if n == "_" {
                continue;
            }
            let (v, ty) = self.load_tuple_elem(&t, i);
            let al = self.alloca_var(n, ty);
            self.store_val(ty, &v, &al);
        }
        true
    }

    /// 要素ごとの変数で持つ `tuple` のローカルを、上の形のほかで値として読む（安全網）: 要素の変数から組を作る。仮引数は変数が残っているので `None`。
    pub(super) fn tuple_local_handle(&mut self, e: &Expr) -> Option<String> {
        let t = self.tuple_local_of(e).filter(|t| !t.param)?.clone();
        let vals: Vec<(String, Ty)> = (0..t.elems.len()).map(|i| self.load_tuple_elem(&t, i)).collect();
        Some(self.make_seq(1, crate::ast::ListElemKind::Val, &vals))
    }
}
