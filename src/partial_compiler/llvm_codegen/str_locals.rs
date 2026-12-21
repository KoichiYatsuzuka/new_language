// llvm_codegen/str_locals.rs — ポインタで持つ `str` のローカル（object_memory_plan.md 3-13 の ⅰ）。
//
// `str` のローカル `s` を、インスタンスの `str` のスロットと同じレイアウト（`SharedText`: ボックスのポインタだけの 8 バイト・長さはボックス・3-6）の領域 `%_osN` に持つ
// （3-9 の後始末に載せる）。値は領域が持つ参照 1 つで、アリーナに積まない:
// - 束縛・束縛し直し（`mut s = <str の式>`・`s = <str の式>`）と `s += <str の式>`: 式を連結の部分（`ArTextPart`）に分けて、
//   `str_concat_into` / `str_concat_into_h` `str_concat_into` が結果を領域へ書く（前の値は手放す・`s += ..` / `s = s + ..` は先頭の部分が領域そのもので、ボックスに
//   余白があれば書き足す）。部分にハンドルが無ければインタープリターの状態を使わない（149・3-15 の Runtime）
// - 連結の葉（`a + s + b`）: 領域をスロットのポインタとして渡す（部分の種類 4・ローカルは後ろの葉の評価で変わらない）
// - `len(s)`: `@_ar_text_len`（スロットのポインタと同じ）
// - リテラルとの比べ・`int(s)`: 中身で行う（3-13 の ⅳ・`str_views.rs`）
// - `obj.f = s`（`str` のスロット・`str` を受けるタグ付きのスロット）: ボックスの参照を足してスロットへ置く（3-24 の ⅸ・`str_fields.rs`）。`xs.append(s)` /
//   `st.add(s)`（`list[str]` / `set[str]` の名前）: ボックスを一時領域へ写して `push_text`（足すだけの名前は外す・`prune_pushed`）
// - `return s`・`for c in s`（ほかの形で読む所・安全網）: `str_slot_handle` でアリーナへ積んだハンドル
// ボックスのポインタが空の領域（束縛でエラーが積まれていた）は値を持たない。読む経路は空なら従来の経路（エラーが積まれているので何もしない）。
//
// ポインタで受け取る `str` の仮引数（3-13 の ⅱ・[`GenCtx::bind_str_params`]）: 注釈が `str` で書き換えない仮引数（`let` も `mut` も）は、入口で
// `str_borrow` が仮引数のハンドルの文字列を参照カウントを足さずに領域へコピー（借りた値・手放さない）、上と同じ経路で読む。自由関数の
// その仮引数は `GenCtx::addr_params` に `str` として載り、`_pre` の `ptr %_bpa{i}` で呼ぶ側の領域のポインタも受け取る（空でなければボックスのポインタを
// 写すだけでコールバックを呼ばない）。呼ぶ側（`gen_addr_call_args`）はポインタで持つ `str` のローカル・仮引数をハンドル 0 と領域のポインタで渡す
// （文字列は書き換わらないので共有してよい）。
//
// 当てはまるローカル（[`GenCtx::str_local_candidates`]）: 関数の中で宣言が 1 つだけ（仮引数とも重ならない）の `let` / `mut` で、型が `str`、
// ほかに現れるのが上の形だけの名前。入れ子の関数・`gen`・`async` の本体に現れたら外す（写して捕まえるので領域を共有できない）。
// 比べ・呼び出しの引数・ほかの変数への束縛などに現れる名前は今までどおり（領域から毎回ハンドルを作ると遅くなる）。ループの中で連結でない値
// （呼び出しの結果など・ハンドル）を束縛する名前も今までどおり（ハンドルをそのまま持てば何も呼ばないが、領域へ写すと反復ごとに 1 回呼ぶ）。

use std::collections::HashSet;

use crate::ast::{BinOp, CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::InferredType as T;

use super::expr::PartLen;
use super::owned::ObjTy;
use super::*;

/// 本体の走査（[`GenCtx::str_local_candidates`] の材料）。
#[derive(Default)]
struct SScan {
    decls: HashMap<String, usize>,
    cands: HashSet<String>,
    bad: HashSet<String>,
    /// 今いるループの深さ（`while` / `for` の本体・式の本体）
    loops: usize,
    /// 束縛し直す名前（`s = ..`・`s += ..`）
    assigned: HashSet<String>,
    /// 名前の呼び出し `f(.., s, ..)`（位置引数だけ）の素の名前の引数を覚えるか（ローカルの走査だけ・3-13 の ⅱ）。覚えない走査では引数の
    /// 名前は `bad`
    allow_pass: bool,
    /// 上の引数 → (名前, 呼ぶ名前, 位置, 引数の数, 引数の式)。ポインタで受け取る `str` の仮引数への引数と、このモジュールのクラスの生成で
    /// `str` のスロットへ入る引数（3-24 の ⅹⅲ）なら外さない
    args: Vec<(String, String, usize, usize, Expr)>,
    /// 走査する関数のクラス（メソッドの `self.f = s` のレシーバ・[`GenCtx::str_slot_store_target`]・3-24 の ⅸ）
    cls: Option<String>,
    /// スロットへポインタで書く名前（`obj.f = s`・3-24 の ⅸ）
    stored: HashSet<String>,
    /// `xs.append(s)` / `st.add(s)` で足す名前（3-24 の ⅸ）。領域からでもハンドルからでもコールバック 1 回なので、領域で持つ得が
    /// ほかに無ければ外す（[`prune_pushed`]）
    pushed: HashSet<String>,
    /// 領域へ書くのにハンドルを作る値（[`GenCtx::str_slot_friendly`] でない値）で束縛する名前
    unfriendly: HashSet<String>,
    /// 領域からハンドルを作って読む名前（`return s`・文字の見るだけの値で回れない `for .. in s`）。仮引数はハンドルのままなら何も呼ばない
    /// ので外す（3-13 の ⅱ）
    as_value: HashSet<String>,
    /// 名前から名前への写し `t = s` / `let t = s`（写す先, 写す元, ループの中か）。両方を領域で持てるなら領域から領域へ写す（3-13 の ⅲ）
    copies: Vec<(String, String, bool)>,
    /// 文字列どうしの比べ・`in` の辺の名前（3-24 の ⅹⅹ・`text_cmp.rs`）→ 現れた重み（ループの中は 2・外は 1・容器の `in` のキーは 0）。[`prune_compared`] が見る
    compared: HashMap<String, usize>,
}

/// 文字列どうしの比べ・`in` の辺に現れる名前のうち、ループの外で 1 回だけ現れる名前を外す（3-24 の ⅹⅹ）: 領域で持つと入口・束縛で
/// 1 回呼ぶ（仮引数を借りる `str_borrow`・ハンドルの値を領域へ写す）ので、汎用の比べの 1 回と変わらない。ほかに得のある形（`len(s)` など）が
/// あっても、今までどおり外す（今まではこの形が名前を外していた）。
fn prune_compared(s: &mut SScan) {
    for (n, w) in &s.compared {
        if *w < 2 {
            s.bad.insert(n.clone());
        }
    }
}

/// `xs.append(s)` / `st.add(s)` だけでは領域で持つ得が無い（領域からの `CB_PUSH_TEXT` もハンドルからの `CB_LIST_PUSH` も 1 回）ので、
/// ほかに得の無い名前を外す（3-24 の ⅸ）: スロットへポインタで書かない名前のうち、仮引数（`params`・呼ぶ側がハンドルで渡せば入口で借りる 1 回が増える）と、
/// 領域へ書くのにハンドルを作る値で束縛するローカル（束縛の 1 回が増える）。
fn prune_pushed(s: &mut SScan, params: bool) {
    for n in s.pushed.iter().filter(|n| !s.stored.contains(*n)) {
        if params || s.unfriendly.contains(n) {
            s.bad.insert(n.clone());
        }
    }
}

impl GenCtx<'_> {
    /// 関数（仮引数 `params`・本体 `body`）の中でポインタで持てる `str` のローカル（このファイルの先頭の条件）。
    ///
    /// 例: `mut s = ""; while ..: s += "x"; return s` の `s`
    /// `cls` は関数のクラス（メソッドなら・`self.f = s` のレシーバ）。
    pub(super) fn str_local_candidates(&self, params: &[Param], body: &[Stmt], cls: Option<&str>) -> HashSet<String> {
        let mut s = SScan { allow_pass: true, cls: cls.map(str::to_string), ..SScan::default() };
        for p in params {
            *s.decls.entry(p.name.clone()).or_default() += 1;
        }
        self.sscan_stmts(body, false, &mut s);
        prune_pushed(&mut s, false);
        prune_compared(&mut s);
        let SScan { decls, cands, bad, args, copies, .. } = s;
        let mut out: HashSet<String> = cands
            .into_iter()
            .filter(|n| {
                decls.get(n) == Some(&1)
                    && !bad.contains(n)
                    // 引数に渡すのは、ポインタで受け取る `str` の仮引数へ（3-13 の ⅱ）と、生成の `str` のスロットへ（3-24 の ⅹⅲ・`str_construct_arg`
                    // がボックスを写す）だけ
                    && args.iter().filter(|(a, ..)| a == n).all(|(_, callee, i, k, e)| {
                        !decls.contains_key(callee)
                            && ((self.str_param_at(callee, *i) && self.direct_callee(callee, *k, false))
                                || (self.is_module_construct(callee) && self.str_construct_slot_fits(callee, *i, *k, e)))
                    })
            })
            .collect();
        // 名前から名前へのコピー（3-13 の ⅲ）: 写す先がハンドルなら写す元は値として読まれる（外す）。ループの中で写す元がハンドルなら、写す先へ
        // 反復ごとに写すことになる（外す）。決まるまで繰り返す
        loop {
            let mut changed = false;
            for (dst, src, in_loop) in &copies {
                let (d, s) = (out.contains(dst), out.contains(src));
                if !d && s {
                    out.remove(src);
                    changed = true;
                } else if d && !s && *in_loop {
                    out.remove(dst);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        out
    }

    /// ポインタで受け取る `str` の仮引数（3-13 の ⅱ）: 注釈が `str` で、`self` でなく、宣言が 1 つだけで、束縛し直さず、本体に現れるのが全部
    /// このファイルの先頭の形の仮引数（`let` も `mut` も）。
    ///
    /// メソッドの仮引数も（3-24 の ⅸ・`cls` は関数のクラス）。⚠ 呼ぶ側の形（`GenCtx::addr_params`・`generate_llvm_module`）と本体の入口
    /// （[`Self::bind_str_params`]）で同じ答えになるよう、関数の外の状態（仮引数のクラスの表など）を見ない。
    ///
    /// 例: `fn count(let s: str) -> int: for c in s: ..` の `s`・`fn __init__(mut self, let tag: str): self.tag = tag` の `tag`
    pub(super) fn str_param_candidates(&self, params: &[Param], body: &[Stmt], cls: Option<&str>) -> HashSet<String> {
        let mut s = SScan { cls: cls.map(str::to_string), ..SScan::default() };
        for p in params {
            *s.decls.entry(p.name.clone()).or_default() += 1;
        }
        self.sscan_stmts(body, false, &mut s);
        prune_pushed(&mut s, true);
        prune_compared(&mut s);
        params
            .iter()
            .filter(|p| p.name != "self" && p.type_ann.as_deref().map(str::trim) == Some("str"))
            .filter(|p| {
                s.decls.get(&p.name) == Some(&1)
                    && !s.bad.contains(&p.name)
                    && !s.assigned.contains(&p.name)
                    && !s.as_value.contains(&p.name)
                    // ほかの名前へ写す仮引数は外す（写す先がハンドルのことがある）
                    && !s.copies.iter().any(|(_, src, _)| *src == p.name)
            })
            .map(|p| p.name.clone())
            .collect()
    }

    /// 自由関数 `callee` の位置 `i` の仮引数が、ポインタで受け取る `str` の仮引数か（`GenCtx::addr_params` が `str`）。
    pub(super) fn str_param_at(&self, callee: &str, i: usize) -> bool {
        self.addr_params.get(callee).and_then(|v| v.get(i)).is_some_and(|c| c.as_deref() == Some("str"))
    }

    /// 関数の入口: ポインタで受け取る `str` の仮引数（[`Self::str_param_candidates`]）の文字列を領域へ写し、[`Self::str_slots`] に登録する
    /// （借りた値・手放さない）。`_pre` でポインタを受け取る仮引数は、呼ぶ側の領域（`%_bpa{i}`）が空でなければそのボックスのポインタを写し、空なら
    /// 仮引数のハンドルから借りる（`str_borrow`）。
    pub(super) fn bind_str_params(&mut self, params: &[Param], body: &[Stmt]) {
        if self.typed_mode || self.blk_mode || self.terminated {
            return;
        }
        let cls = self.current_class.clone();
        let cands = self.str_param_candidates(params, body, cls.as_deref());
        let fname = self.cur_fn.clone();
        for (i, p) in params.iter().enumerate() {
            if !cands.contains(&p.name) {
                continue;
            }
            let Some((var, Ty::Handle)) = self.locals.get(&p.name).cloned() else { continue };
            let slot = format!("%_sp{}", self.reg);
            self.reg += 1;
            self.ea(&format!("{slot} = alloca ptr, align 8"));
            let h = self.fresh_reg();
            self.ec(&format!("{h} = load i64, ptr {var}"));
            if self.str_param_at(&fname, i) {
                let bpa = format!("%_bpa{i}");
                let nul = self.fresh_reg();
                self.ec(&format!("{nul} = icmp eq ptr {bpa}, null"));
                let (b_borrow, b_copy, b_done) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
                self.br_cond(&nul, &b_borrow, &b_copy);
                self.start_block(&b_copy);
                let w0 = self.fresh_reg();
                self.ec(&format!("{w0} = load ptr, ptr {bpa}, align 8"));
                self.ec(&format!("store ptr {w0}, ptr {slot}, align 8"));
                self.br(&b_done);
                self.start_block(&b_borrow);
                self.call_cb(CB_STR_BORROW, &[format!("ptr {slot}"), format!("i64 {h}")]);
                self.br(&b_done);
                self.start_block(&b_done);
            } else {
                self.call_cb(CB_STR_BORROW, &[format!("ptr {slot}"), format!("i64 {h}")]);
            }
            self.str_slots.insert(p.name.clone(), slot);
        }
    }

    fn sscan_stmts(&self, body: &[Stmt], nested: bool, s: &mut SScan) {
        for st in body {
            self.sscan_stmt(st, nested, s);
        }
    }

    fn sscan_stmt(&self, stmt: &Stmt, nested: bool, s: &mut SScan) {
        crate::decl_names::each_declared_name(stmt, &mut |n, _, _| *s.decls.entry(n.to_string()).or_default() += 1);
        match stmt {
            Stmt::Let(name, ann, value, _) | Stmt::Mut(name, ann, value, _) if !nested => {
                let is_str = match ann.as_deref().map(str::trim) {
                    Some(a) => a == "str",
                    None => self.value_ty(value) == Some(T::Str),
                };
                if is_str {
                    s.cands.insert(name.clone());
                }
                if let Some(src) = ident_name(value).filter(|n| *n != name) {
                    s.copies.push((name.clone(), src.to_string(), s.loops > 0));
                    return;
                }
                if !self.str_slot_friendly(value) {
                    s.unfriendly.insert(name.clone());
                    if s.loops > 0 {
                        s.bad.insert(name.clone());
                    }
                }
                self.sscan_expr(value, nested, s);
                return;
            }
            Stmt::Assign { name, value, .. } if !nested => {
                s.assigned.insert(name.clone());
                if let Some(src) = ident_name(value).filter(|n| *n != name) {
                    s.copies.push((name.clone(), src.to_string(), s.loops > 0));
                    return;
                }
                if !self.str_slot_friendly(value) {
                    s.unfriendly.insert(name.clone());
                    if s.loops > 0 {
                        s.bad.insert(name.clone());
                    }
                }
                self.sscan_expr(value, nested, s);
                return;
            }
            Stmt::CompoundAssign { name, op, value, .. } if !nested => {
                s.assigned.insert(name.clone());
                if *op != BinOp::Add {
                    s.bad.insert(name.clone());
                }
                self.sscan_expr(value, nested, s);
                return;
            }
            // `obj.f = s`（`f` はスロットを持つクラスの `str` のスロット・3-24 の ⅸ）: 領域からスロットへポインタで書く（`str_fields.rs`）
            Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. }
                if !nested && ident_name(value).is_some() && self.str_slot_store_target(object, attr, s.cls.as_deref(), None).is_some() =>
            {
                s.stored.insert(ident_name(value).unwrap_or_default().to_string());
                self.sscan_expr(object, nested, s);
                return;
            }
            // `obj::T.f = s`（trait で宣言したフィールド・合成した `__init__` の `self::Error.message = message`・3-24 の ⅹ）
            Stmt::AttrAssign { target: Expr::TraitAccess { object, trait_name, attr }, value, .. }
                if !nested
                    && ident_name(value).is_some()
                    && self.str_slot_store_target(object, attr, s.cls.as_deref(), Some(trait_name)).is_some() =>
            {
                s.stored.insert(ident_name(value).unwrap_or_default().to_string());
                self.sscan_expr(object, nested, s);
                return;
            }
            Stmt::Return(Some(e), _) if !nested && ident_name(e).is_some() => {
                s.as_value.insert(ident_name(e).unwrap_or_default().to_string());
                return;
            }
            Stmt::For { targets, iter, body, .. } => {
                if nested || ident_name(iter).is_none() {
                    self.sscan_expr(iter, nested, s);
                } else if !matches!(targets.as_slice(), [t] if self.str_view_loop_ok(t, iter, body)) {
                    s.as_value.insert(ident_name(iter).unwrap_or_default().to_string());
                }
                s.loops += 1;
                self.sscan_stmts(body, nested, s);
                s.loops -= 1;
                return;
            }
            // 文字列のリテラルのアームだけの `match s:`（3-24 の ⅹⅹⅰ）: 対象の名前は中身を読む（アームごとに比べる・重みはリテラルのアームの数）
            Stmt::Match { subject, arms, .. } if !nested && ident_name(subject).is_some() && self.text_match_arms(subject, arms).is_some() => {
                let lits = self.text_match_arms(subject, arms).unwrap_or_default();
                let w = if s.loops > 0 { 2 * lits } else { lits };
                *s.compared.entry(ident_name(subject).unwrap_or_default().to_string()).or_default() += w;
                for a in arms {
                    self.sscan_stmts(&a.body, nested, s);
                }
                return;
            }
            Stmt::While { cond, body, .. } => {
                // 条件は反復ごとに評価する（ループの中として数える）
                s.loops += 1;
                self.sscan_expr(cond, nested, s);
                self.sscan_stmts(body, nested, s);
                s.loops -= 1;
                return;
            }
            _ => {}
        }
        crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.sscan_expr(e, nested, s),
            StmtPart::Control(b) => self.sscan_stmts(b, nested, s),
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) => {}
            StmtPart::TargetName(n) => {
                s.bad.insert(n.to_string());
            }
            StmtPart::FnBody { params, body } => {
                for p in params {
                    *s.decls.entry(p.name.clone()).or_default() += 1;
                }
                self.sscan_stmts(body, true, s);
            }
            StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => {
                self.sscan_stmts(b, true, s)
            }
            StmtPart::ModuleBody(_) => {}
        });
    }

    fn sscan_expr(&self, expr: &Expr, nested: bool, s: &mut SScan) {
        match expr {
            // 連結の葉の名前（領域をスロットのポインタとして渡す）
            Expr::BinOp { op: BinOp::Add, left, right, .. } if !nested && self.is_concat(left, right) => {
                let mut leaves = Vec::new();
                self.concat_leaves(expr, &mut leaves);
                for leaf in leaves {
                    if ident_name(leaf).is_none() {
                        self.sscan_expr(leaf, nested, s);
                    }
                }
                return;
            }
            // `len(s)` / `int(s)`（3-13 の ⅳ）
            Expr::Call { func, args, .. }
                if !nested
                    && matches!(ident_name(func), Some("len" | "int"))
                    && matches!(args.as_slice(), [CallArg::Positional(a)] if ident_name(a).is_some()) =>
            {
                return;
            }
            // `f(.., s, ..)`（3-13 の ⅱ）: 素の名前の引数は覚えておき、外すかは後で呼ぶ先の仮引数で決める
            Expr::Call { func, args, .. }
                if !nested && s.allow_pass && ident_name(func).is_some() && args.iter().all(|a| matches!(a, CallArg::Positional(_))) =>
            {
                let callee = ident_name(func).unwrap_or_default().to_string();
                for (i, a) in args.iter().enumerate() {
                    match ident_name(a.expr()) {
                        Some(n) => s.args.push((n.to_string(), callee.clone(), i, args.len(), a.expr().clone())),
                        None => self.sscan_expr(a.expr(), nested, s),
                    }
                }
                return;
            }
            // `xs.append(s)`（`list[str]`）・`st.add(s)`（`set[str]`）の名前のレシーバ（3-24 の ⅸ・`gen_push_text` が領域のボックスを写して足す）
            Expr::Call { func, args, .. }
                if !nested
                    && matches!(args.as_slice(), [CallArg::Positional(a)] if ident_name(a).is_some())
                    && self.str_push_target(func) =>
            {
                s.pushed.insert(ident_name(args[0].expr()).unwrap_or_default().to_string());
                return;
            }
            // リテラルとの比べ（3-13 の ⅳ・中身で比べる）
            Expr::BinOp { op: BinOp::Eq | BinOp::NotEq, left, right, .. }
                if !nested
                    && ((ident_name(left).is_some() && matches!(**right, Expr::Str(_)))
                        || (ident_name(right).is_some() && matches!(**left, Expr::Str(_)))) =>
            {
                return;
            }
            // 文字列どうしの比べ・`in`（3-24 の ⅹⅹ・`text_cmp.rs`）: 辺の名前は中身を読む。重みは [`prune_compared`] が見る。容器の `in` の
            // キーは領域で持っても `CB_CONTAINS_KEY` の 1 回が残るので重みを足さない（ほかの比べで領域になった名前なら中身で渡す）
            Expr::BinOp { op, left, right, .. } if !nested && self.text_binop_shape(op, left, right).is_some() => {
                let container = self.text_binop_shape(op, left, right) == Some(super::text_cmp::TextBin::Container);
                for (i, side) in [left, right].into_iter().enumerate() {
                    match ident_name(side) {
                        Some(n) if !(container && i == 1) => {
                            let w = if container { 0 } else if s.loops > 0 { 2 } else { 1 };
                            *s.compared.entry(n.to_string()).or_default() += w;
                        }
                        _ => self.sscan_expr(side, nested, s),
                    }
                }
                return;
            }
            // 文字列のリテラルのアームだけの `match s ->T:`（3-24 の ⅹⅹⅰ）: 上の文の形と同じ。本体は今までどおりループとして数える
            Expr::MatchExpr { subject, arms, .. } if !nested && ident_name(subject).is_some() && self.text_match_arms(subject, arms).is_some() => {
                let lits = self.text_match_arms(subject, arms).unwrap_or_default();
                let w = if s.loops > 0 { 2 * lits } else { lits };
                *s.compared.entry(ident_name(subject).unwrap_or_default().to_string()).or_default() += w;
                s.loops += 1;
                for a in arms {
                    self.sscan_stmts(&a.body, nested, s);
                }
                s.loops -= 1;
                return;
            }
            // `s[i]`（整数の添字・3-3 の ⅵ）: 領域から 1 文字を読む（値として・領域へ・リテラルとの比べ）
            e if !nested && self.str_index_of(e).is_some() => {
                let (_, index) = self.str_index_of(e).expect("checked");
                self.sscan_expr(index, nested, s);
                return;
            }
            e if ident_name(e).is_some() => {
                s.bad.insert(ident_name(e).unwrap_or_default().to_string());
                return;
            }
            _ => {}
        }
        crate::expr_walk::each_subpart(expr, &mut |part| match part {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => self.sscan_expr(e, nested, s),
            // 式の本体（`for` / `while` 式もある）はループとして数える（迷ったら従来の経路）
            SubPart::Body(b) => {
                s.loops += 1;
                self.sscan_stmts(b, nested, s);
                s.loops -= 1;
            }
            SubPart::ForTarget(n) => *s.decls.entry(n.to_string()).or_default() += 1,
        });
    }

    /// `func` が `xs.append` / `st.add`（レシーバは名前で、静的な型が `list[str]` / `set[str]`）か（[`Self::sscan_expr`]・3-24 の ⅸ）。
    fn str_push_target(&self, func: &Expr) -> bool {
        let Expr::Attr { object, attr, .. } = func else { return false };
        if ident_name(object).is_none() {
            return false;
        }
        match (attr.as_str(), self.value_ty(object)) {
            ("append", Some(T::ListOf(t))) | ("add", Some(T::SetOf(t))) => *t == T::Str,
            _ => false,
        }
    }

    /// 領域へ書くのにハンドルを作らない値か: 文字列のリテラル・連結・数の `str(..)` / `format(..)`（ほかの値はハンドルで、領域へ写すと
    /// 書くたびにコールバックが 1 回増える）。
    pub(super) fn str_slot_friendly(&self, e: &Expr) -> bool {
        match e {
            Expr::Str(_) => true,
            // `s[i]`（3-3 の ⅵ・`str_char_into` / `str_char_into_h` が領域へ書く）
            e if self.str_index_of(e).is_some() => true,
            // `str` を呼ぶ側の領域へ書く関数の呼び出し（3-13 の ⅲ）
            e if self.str_ret_call(e).is_some() => true,
            Expr::BinOp { op: BinOp::Add, left, right, .. } => self.is_concat(left, right),
            e => self.text_call_arg(e).is_some_and(|(_, a)| matches!(self.value_ty(a), Some(T::Int | T::Float))),
        }
    }

    /// `e` が `s[i]`（`s` は静的に `str` の名前・添字は整数の式で切り出しでない）なら (`s` の式, 添字の式)（3-3 の ⅵ）。
    pub(super) fn str_index_of<'e>(&self, e: &'e Expr) -> Option<(&'e Expr, &'e Expr)> {
        let Expr::Subscript { object, index, .. } = e else { return None };
        if self.typed_mode || self.blk_mode || ident_name(object).is_none() || matches!(**index, Expr::Slice { .. }) {
            return None;
        }
        // 整数のリテラル（負の数 `-1` も: 型検査のフラグが付かない）か、型が `int` の式
        let int_index = match &**index {
            Expr::Int(_) => true,
            Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand } if matches!(**operand, Expr::Int(_)) => true,
            i => self.value_ty(i) == Some(T::Int),
        };
        (int_index && self.value_ty(object) == Some(T::Str)).then_some((&**object, &**index))
    }

    /// `s[i]`（`s` はポインタで持つ `str` のローカル）を値として読む: `str_char_at` で 1 文字のハンドル（今までの添字と同じ 1 回のコールバック）。
    pub(super) fn gen_str_slot_index(&mut self, e: &Expr) -> Option<(String, Ty)> {
        let (object, index) = self.str_index_of(e)?;
        let slot = self.str_slot_of(object)?;
        let (iv, it) = self.gen_expr(index);
        let i = self.to_i64(&iv, it);
        let h = self.call_cb(CB_STR_CHAR_AT, &[format!("ptr {slot}"), format!("i64 {i}")]);
        Some((h, Ty::Handle))
    }

    /// `e` がポインタで持つ `str` のローカルの名前なら、その領域。
    pub(super) fn str_slot_of(&self, e: &Expr) -> Option<String> {
        self.str_slots.get(ident_name(e)?).cloned()
    }

    /// 領域 `slot` の (スロットのポインタ, ボックスのポインタが空かの `i1`)（連結の部分・長さの [`PartLen::Slot`] の形）。
    pub(super) fn str_slot_addr(&mut self, slot: &str) -> (String, String) {
        let b = self.fresh_reg();
        self.ec(&format!("{b} = load ptr, ptr {slot}"));
        let isnull = self.fresh_reg();
        self.ec(&format!("{isnull} = icmp eq ptr {b}, null"));
        (slot.to_string(), isnull)
    }

    /// `let s = e` / `mut s = e`（`s` はポインタで持つ `str` のローカルの候補）なら、領域を作って `e` を書く。当てはまらなければ `false`
    /// （何も出さない）。
    pub(super) fn gen_str_local_decl(&mut self, name: &str, expr: &Expr) -> bool {
        if self.typed_mode || self.blk_mode || self.terminated || !self.str_local_cands.contains(name) {
            return false;
        }
        let slot = self.new_owned_slot(name, ObjTy::Str);
        // 式は名前を領域に結ぶ前に評価する（式の中の同じ名前は外の束縛ではない・宣言は 1 つだけ）
        self.emit_str_into(&slot, None, expr);
        self.str_slots.insert(name.to_string(), slot);
        true
    }

    /// `s = e`（`s` はポインタで持つ `str` のローカル）なら領域へ書く。当てはまらなければ `false`。
    pub(super) fn gen_str_local_assign(&mut self, name: &str, value: &Expr) -> bool {
        let Some(slot) = self.str_slots.get(name).cloned() else { return false };
        self.emit_str_into(&slot, None, value);
        true
    }

    /// `s += e`（`s` はポインタで持つ `str` のローカル）なら領域の値に足して書く。当てはまらなければ `false`。
    pub(super) fn gen_str_local_augassign(&mut self, name: &str, op: &BinOp, value: &Expr) -> bool {
        if *op != BinOp::Add {
            return false;
        }
        let Some(slot) = self.str_slots.get(name).cloned() else { return false };
        self.emit_str_into(&slot, Some(&slot), value);
        true
    }

    /// `len(s)`（`s` はポインタで持つ `str` のローカル）なら文字数（`i64`）。
    pub(super) fn gen_str_local_len(&mut self, a: &Expr) -> Option<String> {
        let slot = self.str_slot_of(a)?;
        let (addr, isnull) = self.str_slot_addr(&slot);
        Some(self.emit_slot_text_len(&PartLen::Slot { addr, isnull, handle: "0".to_string(), miss: None }))
    }

    /// ポインタで持つ `str` のローカル `e` を値として読む所（安全網）: 領域の値をアリーナへ積んだハンドル（`str_slot_handle`）。
    pub(super) fn str_local_handle(&mut self, e: &Expr) -> Option<String> {
        let slot = self.str_slot_of(e)?;
        Some(self.call_cb(CB_STR_SLOT_HANDLE, &[format!("ptr {slot}")]))
    }

    /// 領域 `slot` へ `prefix + e`（`prefix` は領域そのもの・`s += e`）か `e` を書く: `e` を連結の部分に分け（連結でない式は 1 つの部分）、
    /// `str_concat_into` / `str_concat_into_h` が結果を領域へ書く。部分は左から評価し、領域の値（`prefix`）はコールバックが最後に読む（ローカルは部分の評価で
    /// 変わらない）。
    /// 文字列のリテラル（中身 `bytes`）を `str` の領域 `slot` へ書く（前の値は手放す・object_memory_plan.md 3-21 の ⅹ）。生成コードの
    /// `@_ar_str_lit_into`（`heap_ops.rs`・3-22 の ⅴ）が exe の確保の関数でボックスを作って中身を写す。確保の関数が空のビルドは実行時の表の
    /// `CB_STR_LIT_INTO`（箇所 `cell` ごと・スレッドごとに 1 つ作って使い回す）。アリーナにもインタープリターの状態にも触らない。
    ///
    /// 例: `mut s = "idle"` の領域・`obj.state = "idle"` のスロット（`str_fields.rs`）
    pub(super) fn emit_str_lit_into(&mut self, slot: &str, bytes: &[u8]) {
        let ptr = self.str_const(bytes);
        let cell = self.ic_cell();
        self.note_cb_use(CB_STR_LIT_INTO);
        self.ec(&format!("call void @_ar_str_lit_into(ptr {slot}, {cell}, {ptr}, i32 {})", bytes.len()));
    }

    pub(super) fn emit_str_into(&mut self, slot: &str, prefix: Option<&str>, e: &Expr) {
        // `str` を呼ぶ側の領域へ書く関数の呼び出しなら、領域を渡して書かせる（3-13 の ⅲ・`str_returns.rs`）
        if prefix.is_none() && self.emit_str_call_into(slot, e) {
            return;
        }
        // `s[i]`（3-3 の ⅵ）: 1 文字を領域へ書く（`s` が領域なら `str_char_into`・ハンドルなら 158。容器 → 添字の順に評価する）
        if let Some((object, index)) = prefix.is_none().then(|| self.str_index_of(e)).flatten() {
            match self.str_slot_of(object) {
                Some(src) => {
                    let (iv, it) = self.gen_expr(index);
                    let i = self.to_i64(&iv, it);
                    self.call_cb(CB_STR_CHAR_INTO, &[format!("ptr {slot}"), format!("ptr {src}"), format!("i64 {i}")]);
                }
                None => {
                    let (ov, ot) = self.gen_expr(object);
                    let h = self.to_handle(&ov, ot);
                    let (iv, it) = self.gen_expr(index);
                    let i = self.to_i64(&iv, it);
                    self.call_cb(CB_STR_CHAR_INTO_H, &[format!("ptr {slot}"), format!("i64 {h}"), format!("i64 {i}")]);
                }
            }
            return;
        }
        // リテラルは箇所ごとのボックスを使い回す（3-21 の ⅹ・毎回作らない）
        if let (None, Expr::Str(t)) = (prefix, e) {
            self.emit_str_lit_into(slot, t.as_bytes());
            return;
        }
        let mut cp = self.concat_parts_ir_with(e, false);
        if let Some(p) = prefix {
            let (a, isnull) = self.str_slot_addr(p);
            let k = self.fresh_reg();
            self.ec(&format!("{k} = select i1 {isnull}, i64 0, i64 4"));
            let ai = self.fresh_reg();
            self.ec(&format!("{ai} = ptrtoint ptr {a} to i64"));
            cp.parts.insert(0, [format!("i64 {k}"), format!("i64 {ai}"), "i64 0".to_string()]);
            cp.slot_parts = true;
        }
        let arr = self.spill_text_parts(&cp);
        self.call_concat_into(slot, &arr, cp.parts.len(), cp.has_handles);
        self.release_concat_temps(&cp);
    }
}
