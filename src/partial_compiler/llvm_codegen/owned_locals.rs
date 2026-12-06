// llvm_codegen/owned_locals.rs — 番地で持つローカル（object_memory_plan.md 3-10 の ⅱ）。
//
// `let p = C(..)` / `mut p = C(..)` の `p` を、アリーナに積まずに作ったインスタンスの持っている番地で持つ:
// - 生成は 3-10 の ⅰ の道（`CB_ALLOC_INSTANCE`・`owned_built`）。結果の番地を `p` の名前の置き場（`owned.rs` の `%_owN`）へ移す。
//   置き場は文の並びの終わりと、そこを抜ける全部の道で手放す（3-9 の骨組み）
// - 変数の置き場（`alloca i64`）には、速い道なら 0（`None`）、今までの道を通ったら（番地が null）そのハンドルを入れる
// - `p.f`（数のフィールド）の読み書きは置き場の番地から直接（`BlockSrc::Owned`）。外れた道（未初期化・番地が null）だけハンドルを使う
//   （番地が null でなければ `CB_OBJ_TO_HANDLE` でアリーナへ積む）
// - ほかの形で `p` を読む所（安全網）は、同じくハンドルにしてから今までの道を使う（[`GenCtx::addr_local_handle`]）
//
// 当てはまる変数（[`GenCtx::addr_local_candidates`]）: 関数の中で宣言が 1 つだけ（仮引数・`for` の変数・`except` の別名・入れ子の
// 関数の中の宣言も数える）で、初期化式が位置引数だけのこのモジュールのクラスの生成で、ほかに現れるのが全部 `p.f` / `p.f = v` /
// `p.f op= v`（`f` は番地から読める数のフィールド）のもの。入れ子の関数・`gen`・`async` の本体に現れたら外す（捕まえる）。
// 代入（`p = ..`・`p += ..`）・`freeze p` も外す。`let` は束縛でインスタンスを凍らせる（`bind_fresh_in_place`）が、数のフィールドを
// 読むだけ（`let` のフィールドへの書き込みは静的な誤り）なので見分けられず、凍らせない。⚠ `__freeze__` を持ちうるクラスは `let` では
// 外す（フックが動くのは見える）。
//
// 番地で受け取る `let` 仮引数（3-10 の ⅲ・[`GenCtx::addr_param_class`]）: 本体が `p.f`（番地から読める数のフィールド）の読みでしか使わない
// クラスの `let` 仮引数は、`_pre` の追加の仮引数 `ptr %_bpa{i}` でも受け取る（入口の先読みが、空でなければその番地から読み、空なら今までどおり
// `CB_INST_BLOCK` で取る。外れた道は `BlockSrc::Owned`）。呼ぶ側（[`GenCtx::gen_module_fn_args`]・自由関数の直接呼び出し）は、引数が
// 生成 `C(..)` ならアリーナに積まずに作って番地を渡し（呼んだ後で放す）、`let` の番地で持つローカルなら置き場の番地を渡す（変数の
// ハンドルは速い道なら 0）。どちらも束縛の写し（`copy_for_let`）をしない: 作りたての値・`let` の値は写さずに束縛し、凍らせるのは数の
// フィールドを読むだけの本体からは見分けられない。番地で持つローカルを引数に渡すのは、この形の呼び出しの `let` 仮引数へ渡すときだけ
// （走査の `args`）。
//
// 戻り値を持っている番地で返す関数（3-10 の ⅳ・`owned_returns.rs`）の呼び出し `f(..)` も、生成と同じに扱う: `let p = f(..)` / `mut p = f(..)` は
// 番地で持つローカルの候補（クラスは `f` の戻り値のクラス）、番地で受け取る仮引数への引数 `f(..)` は番地を渡す。どちらも `@f_own` を呼ぶ
// （[`GenCtx::gen_module_fn_call_owned`]）。`f` の戻り値はどれも作りたてなので、写さずに持ってよい。

use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use std::collections::{HashMap, HashSet};
use super::*;

/// 番地で持つローカル 1 つ（[`GenCtx::addr_locals`] の値）。
///
/// - `al`: 持っている番地の置き場（`%_owN`・`alloca ptr`。今までの道を通ったら null）
/// - `var`: 変数の置き場（`alloca i64`。速い道なら 0、今までの道ならそのハンドル）
/// - `class`: インスタンスのクラス（生成したクラスそのもの）
/// - `is_let`: `let` で宣言したか（番地で受け取る仮引数へ写さずに渡せる）
#[derive(Clone, Debug)]
pub(super) struct AddrLocal {
    pub(super) al: String,
    pub(super) var: String,
    pub(super) class: String,
    pub(super) is_let: bool,
}

/// 本体を走査して集めたもの（[`GenCtx::addr_local_candidates`] の材料）。
///
/// - `decls`: 名前ごとの宣言の数（入れ子の関数の中も・仮引数・`for` の変数・`except` の別名を含む）
/// - `ctors`: 初期化式がクラスの生成の `let` / `mut` → (クラス, 呼び出しの `func` の式の番地, `let` か)
/// - `uses`: `名前.属性` の形の出現（読み・代入先・複合代入の先）
/// - `args`: 名前の呼び出し `f(.., x, ..)` の位置引数に素で現れた名前 → (呼ぶ名前, 位置)。番地で受け取る仮引数への引数なら外さない
/// - `bad`: ほかの形で現れた名前（素の読み・代入・`freeze`・入れ子の本体の中の出現）
#[derive(Default)]
struct Scan {
    decls: HashMap<String, usize>,
    ctors: HashMap<String, (String, usize, bool)>,
    uses: Vec<(String, String)>,
    args: Vec<(String, String, usize)>,
    bad: HashSet<String>,
}

impl Scan {
    fn declare(&mut self, name: &str) {
        *self.decls.entry(name.to_string()).or_default() += 1;
    }
}

/// `expr` が位置引数だけの `C(..)`（`C` は名前）なら (`C`, `func` の式の番地)。`C` はクラスの名前か、戻り値を持っている番地で返す
/// 関数の名前（3-10 の ⅳ・呼ぶ側が [`GenCtx::owned_ret_fns`] で引く）。
pub(super) fn ctor_call(expr: &Expr) -> Option<(String, usize)> {
    let Expr::Call { func, args, .. } = expr else { return None };
    let class = ident_name(func)?;
    if !args.iter().all(|a| matches!(a, CallArg::Positional(_))) {
        return None;
    }
    Some((class.to_string(), &**func as *const Expr as usize))
}

/// 文の並びを走査する。`nested` は入れ子の関数（別のフレーム）の中か（そこでの出現は全部 `bad`）。
fn scan_stmts(body: &[Stmt], nested: bool, s: &mut Scan) {
    for st in body {
        scan_stmt(st, nested, s);
    }
}

fn scan_stmt(stmt: &Stmt, nested: bool, s: &mut Scan) {
    crate::decl_names::each_declared_name(stmt, &mut |n, _, _| s.declare(n));
    match stmt {
        Stmt::Let(name, _, expr, _) | Stmt::Mut(name, _, expr, _) if !nested => {
            if let Some((class, key)) = ctor_call(expr) {
                s.ctors.insert(name.clone(), (class, key, matches!(stmt, Stmt::Let(..))));
            }
        }
        Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. }
        | Stmt::AttrCompoundAssign { target: Expr::Attr { object, attr, .. }, value, .. }
            if !nested && ident_name(object).is_some() =>
        {
            s.uses.push((ident_name(object).unwrap_or_default().to_string(), attr.clone()));
            scan_expr(value, nested, s);
            return;
        }
        _ => {}
    }
    crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
        StmtPart::Expr(e) | StmtPart::MatchPattern(e) => scan_expr(e, nested, s),
        StmtPart::Control(b) => scan_stmts(b, nested, s),
        StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) => s.declare(n),
        StmtPart::TargetName(n) => {
            s.bad.insert(n.to_string());
        }
        StmtPart::FnBody { params, body } => {
            for p in params {
                s.declare(&p.name);
            }
            scan_stmts(body, true, s);
        }
        StmtPart::GenBody(b) | StmtPart::AsyncBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) => {
            scan_stmts(b, true, s)
        }
        // 別のモジュールの本体（このフレームの名前とは無関係）
        StmtPart::ModuleBody(_) => {}
    });
}

fn scan_expr(expr: &Expr, nested: bool, s: &mut Scan) {
    match expr {
        Expr::Attr { object, attr, .. } if !nested && ident_name(object).is_some() => {
            s.uses.push((ident_name(object).unwrap_or_default().to_string(), attr.clone()));
            return;
        }
        e if ident_name(e).is_some() => {
            s.bad.insert(ident_name(e).unwrap_or_default().to_string());
            return;
        }
        // `f(.., x, ..)`（位置引数だけ）の素の名前の引数は覚えておき、外すかは後で呼ぶ先の仮引数で決める
        Expr::Call { func, args, .. }
            if !nested && ident_name(func).is_some() && args.iter().all(|a| matches!(a, CallArg::Positional(_))) =>
        {
            let callee = ident_name(func).unwrap_or_default().to_string();
            s.bad.insert(callee.clone());
            for (i, a) in args.iter().enumerate() {
                match ident_name(a.expr()) {
                    Some(n) => s.args.push((n.to_string(), callee.clone(), i)),
                    None => scan_expr(a.expr(), nested, s),
                }
            }
            return;
        }
        _ => {}
    }
    crate::expr_walk::each_subpart(expr, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => scan_expr(e, nested, s),
        SubPart::Body(b) => scan_stmts(b, nested, s),
        SubPart::ForTarget(n) => s.declare(n),
    });
}

impl<'a> GenCtx<'a> {
    /// 関数（仮引数 `params`・本体 `body`）の中で番地で持てるローカル → 初期化式の呼び出しの `func` の式の番地（このファイルの先頭の
    /// 条件）。関数を出し始める所が呼び、[`Self::addr_local_cands`] に入れる。
    ///
    /// 例: `fn f(n: int) -> float: let p = P(1.0, 2.0); return p.x * p.y` なら `{"p": (<P の式の番地>, true)}`（2 つ目は `let` か）
    pub(super) fn addr_local_candidates(&self, params: &[Param], body: &[Stmt]) -> HashMap<String, (usize, bool)> {
        let mut s = Scan::default();
        for p in params {
            s.declare(&p.name);
        }
        scan_stmts(body, false, &mut s);
        let mut out = HashMap::new();
        for (name, (ctor, key, is_let)) in &s.ctors {
            // 戻り値を持っている番地で返す関数の呼び出しなら、その戻り値のクラス（同名のローカルがあれば外れる）
            let class = match self.owned_ret_fns.get(ctor) {
                Some(c) if !s.decls.contains_key(ctor) => c,
                _ => ctor,
            };
            if s.decls.get(name) != Some(&1) || s.bad.contains(name) || !self.block_readable_class(class) {
                continue;
            }
            if *is_let && self.freeze_hook_classes.contains(class) {
                continue;
            }
            let fields_ok = s.uses.iter().filter(|(n, _)| n == name).all(|(_, attr)| {
                self.class_fields
                    .get(class)
                    .and_then(|m| m.get(attr))
                    .is_some_and(|&t| matches!(t, Ty::Int | Ty::Float) && self.direct_read_plan(class, attr, t).is_some())
            });
            // 引数に渡すのは、`let` の変数を、同じクラスを番地で受け取る仮引数へ渡すときだけ（呼ぶ先がローカルの名前なら外す）
            let args_ok = s.args.iter().filter(|(n, _, _)| n == name).all(|(_, callee, i)| {
                *is_let
                    && !s.decls.contains_key(callee)
                    && self.addr_params.get(callee).and_then(|v| v.get(*i)).is_some_and(|c| c.as_deref() == Some(class.as_str()))
            });
            if fields_ok && args_ok {
                out.insert(name.clone(), (*key, *is_let));
            }
        }
        out
    }

    /// `let` / `mut` の `name = expr` を番地で持つ形で出す（当てはまらなければ値を評価して返し、呼ぶ側が今までどおり束縛する）。
    /// 当てはまるのは、`name` が [`Self::addr_local_cands`] にあり、生成をアリーナに積まずに作れたとき（`owned_built`）。
    /// 番地で持ったなら `None`（束縛まで済んだ）。
    pub(super) fn gen_addr_local_decl(&mut self, name: &str, expr: &Expr) -> Option<(String, Ty)> {
        let cand = self.addr_local_cands.get(name).copied().filter(|_| !self.typed_mode && !self.blk_mode);
        let Some((key, is_let)) = cand else { return Some(self.gen_expr(expr)) };
        self.owned_build_for.insert(key);
        let (v, vt) = self.gen_expr(expr);
        self.owned_build_for.remove(&key);
        let Some((blk, tmp)) = self.owned_built.remove(&v) else { return Some((v, vt)) };
        let class = self.built_blocks.get(&v).map(|(_, c)| c.clone()).expect("an owned result is a built instance");
        // 一時の置き場から名前の置き場へ移す（足さない）。名前の置き場はこの宣言が初めに入れる（並びの終わりで空にしてある）
        self.forget_owned_slot(&tmp);
        let al = self.new_owned_slot(name, super::owned::ObjTy::Instance(class.clone()));
        self.ec(&format!("store ptr {blk}, ptr {al}"));
        self.ec(&format!("store ptr null, ptr {tmp}"));
        // 変数には、速い道なら 0、今までの道ならそのハンドル（番地は null）
        let var = self.alloca_var(name, Ty::Handle);
        self.store_val(Ty::Handle, &v, &var);
        self.addr_locals.insert(name.to_string(), AddrLocal { al, var, class, is_let });
        None
    }

    /// `e` が番地で持つローカルの名前なら、その表の値。
    pub(super) fn addr_local_of(&self, e: &Expr) -> Option<AddrLocal> {
        self.addr_locals.get(ident_name(e)?).cloned()
    }

    /// 番地で持つローカルの (番地, 変数のハンドル) を読むコードを出す（番地が null ならハンドルが値）。
    fn load_addr_local(&mut self, al: &AddrLocal) -> (String, String) {
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr {}", al.al));
        let h = self.fresh_reg();
        self.ec(&format!("{h} = load i64, ptr {}", al.var));
        (p, h)
    }

    /// 番地で持つローカルの値をハンドルにする（安全網: `p.f` のほかの形で読む所）。番地が null でなければアリーナへ積む。
    pub(super) fn addr_local_handle(&mut self, al: &AddrLocal) -> String {
        let (p, h) = self.load_addr_local(al);
        self.owned_inst_handle(&p, &h)
    }

    /// `x.attr`（`x` は番地で持つローカル・`known_ty` は数）を番地から読む。番地から読めない形なら何も出さずに `None`（呼ぶ側が
    /// `x` を評価して今までの道を使う。`x` の評価はハンドルにする）。
    pub(super) fn emit_addr_local_read(&mut self, object: &Expr, attr: &str, known_ty: Option<Ty>) -> Option<(String, Ty)> {
        let al = self.addr_local_of(object)?;
        let ty = known_ty.filter(|t| matches!(t, Ty::Int | Ty::Float))?;
        self.direct_read_plan(&al.class, attr, ty)?;
        let (p, h) = self.load_addr_local(&al);
        self.emit_direct_read(&al.class, BlockSrc::Owned { p: &p, h: &h }, attr, ty)
    }

    /// 番地で持つローカル `al` の `attr` を番地から読み書きできるか（数のフィールド。書けるかは値の型で [`Self::emit_addr_local_write`] が
    /// 決める）。
    pub(super) fn addr_local_writable(&self, al: &AddrLocal, attr: &str) -> bool {
        self.class_fields
            .get(&al.class)
            .and_then(|m| m.get(attr))
            .is_some_and(|&t| matches!(t, Ty::Int | Ty::Float) && self.direct_read_plan(&al.class, attr, t).is_some())
    }

    /// `x.attr = v`（`x` は番地で持つローカル・`v` は評価済み）を番地へ書く。書けない形なら何も出さずに `false`。
    pub(super) fn emit_addr_local_write(&mut self, al: &AddrLocal, attr: &str, v: &str, vt: Ty) -> bool {
        if !matches!(vt, Ty::Int | Ty::Float) || self.direct_write_plan(&al.class, attr, vt).is_none() {
            return false;
        }
        let (p, h) = self.load_addr_local(al);
        self.emit_direct_write(&al.class, BlockSrc::Owned { p: &p, h: &h }, attr, v, vt)
    }

    /// 仮引数 `p`（本体 `body`）を番地で受け取るなら、そのクラス（このファイルの先頭・3-10 の ⅲ）: `self` でない `let` の仮引数で、
    /// 注釈が塊を読めるクラス（[`Self::block_readable_class`]）で `__copy__` / `__freeze__` を持たない（名前でない式の引数は `__copy__` で写すので見える・
    /// `gate/ffi/native_let_param_copy.ar`）、本体が `p.f` の読みでしか使わず（`param_field_uses`）、どの `f` も番地から読める数のフィールド
    /// （[`Self::direct_read_plan`]）。
    ///
    /// 例: `fn use_p(let p: P) -> float: return p.x * p.y` の `p` は `Some("P")`
    pub(super) fn addr_param_class(&self, p: &Param, body: &[Stmt]) -> Option<String> {
        if p.mutable || p.name == "self" {
            return None;
        }
        let class = p
            .type_ann
            .as_deref()
            .filter(|c| self.block_readable_class(c) && !self.copy_hook_classes.contains(*c) && !self.freeze_hook_classes.contains(*c))?;
        if !super::param_prereadable(p, body) {
            return None;
        }
        let fields = super::param_field_uses(body, &p.name).filter(|f| !f.is_empty())?;
        let ok = fields.iter().all(|f| {
            self.class_fields
                .get(class)
                .and_then(|m| m.get(f))
                .is_some_and(|&t| matches!(t, Ty::Int | Ty::Float) && self.direct_read_plan(class, f, t).is_some())
        });
        ok.then(|| class.to_string())
    }

    /// 番地で受け取る仮引数 `%_h{i}`（クラス `class`）の入口の塊: 呼ぶ側が渡した番地 `pin` が空でなければそれ、空なら
    /// [`Self::emit_inst_block_once`] で取る（3-10 の ⅲ）。
    pub(super) fn emit_passed_param_block(&mut self, class: &str, h: &str, pin: &str) -> Option<String> {
        if self.terminated || !self.block_readable_class(class) {
            return None;
        }
        let nonnull = self.fresh_reg();
        self.ec(&format!("{nonnull} = icmp ne ptr {pin}, null"));
        let (b_have, b_fetch, b_join) = (self.fresh_blk(), self.fresh_blk(), self.fresh_blk());
        self.br_cond(&nonnull, &b_have, &b_fetch);
        self.start_block(&b_have);
        self.br(&b_join);
        self.start_block(&b_fetch);
        let fetched = self.emit_inst_block_once(class, h)?;
        let fetch_end = self.cur_blk.clone();
        self.br(&b_join);
        self.start_block(&b_join);
        let p = self.fresh_reg();
        self.ec(&format!("{p} = phi ptr [ {pin}, %{b_have} ], [ {fetched}, %{fetch_end} ]"));
        Some(p)
    }

    /// 自由関数 `name` の直接呼び出しの引数を評価する（3-10 の ⅲ）。戻り値は (引数の値, 番地で受け取る仮引数へ渡す番地〔引数ごと・
    /// 無ければ `None`〕, 呼んだ後で放す一時の置き場)。番地で受け取る仮引数への引数が、そのクラスの生成ならアリーナに積まずに作り
    /// （作れたら番地とその一時の置き場）、`let` の番地で持つローカルなら置き場の番地と変数のハンドル（評価しない）。
    #[allow(clippy::type_complexity)]
    pub(super) fn gen_module_fn_args(
        &mut self,
        name: &str,
        args: &[CallArg],
    ) -> (Vec<(String, Ty)>, Vec<Option<String>>, Vec<String>) {
        let classes = match (self.typed_mode || self.blk_mode, self.addr_params.get(name)) {
            (false, Some(v)) => v.clone(),
            _ => Vec::new(),
        };
        let (mut vals, mut blocks, mut temps) = (Vec::new(), Vec::new(), Vec::new());
        for (i, a) in args.iter().enumerate() {
            let class = classes.get(i).cloned().flatten();
            let e = a.expr();
            if let (Some(c), Some(al)) = (&class, self.addr_local_of(e)) {
                if al.is_let && &al.class == c && matches!(a, CallArg::Positional(_)) {
                    let (p, h) = self.load_addr_local(&al);
                    vals.push((h, Ty::Handle));
                    blocks.push(Some(p));
                    continue;
                }
            }
            // そのクラスの生成か、そのクラスを持っている番地で返す関数の呼び出し（3-10 の ⅳ）
            let produces = |f: &Expr, c: &str| {
                ident_name(f).is_some_and(|n| n == c || self.owned_ret_fns.get(n).is_some_and(|rc| rc == c))
            };
            let key = match (&class, e) {
                (Some(c), Expr::Call { func, .. }) if produces(func, c) => {
                    let k = &**func as *const Expr as usize;
                    self.owned_build_for.insert(k);
                    Some(k)
                }
                _ => None,
            };
            let (v, vt) = self.gen_expr(e);
            if let Some(k) = key {
                self.owned_build_for.remove(&k);
            }
            match self.owned_built.remove(&v) {
                Some((blk, tmp)) => {
                    blocks.push(Some(blk));
                    temps.push(tmp);
                }
                None => blocks.push(None),
            }
            vals.push((v, vt));
        }
        (vals, blocks, temps)
    }

    /// 自由関数 `name` を直接呼ぶ（[`Self::gen_module_fn_args`] で評価し、[`Self::emit_module_fn_call_with`] で呼び、一時の置き場を放す）。
    pub(super) fn gen_module_fn_call(&mut self, name: &str, args: &[CallArg]) -> (String, Ty) {
        let (vals, blocks, temps) = self.gen_module_fn_args(name, args);
        let r = self.emit_module_fn_call_with(name, args, &vals, &blocks, None);
        for t in temps {
            self.release_temp_owned(&t);
        }
        r
    }

    /// 戻り値を持っている番地で返す自由関数 `name`（クラス `class`）を `@{name}_own` で呼ぶ（3-10 の ⅳ・印を付けた呼び出し）。結果は生成と
    /// 同じ形（`owned_built`）で、印を付けた側が受け取る。引数の一時の置き場は呼んだ後で放す（結果の置き場は別）。
    pub(super) fn gen_module_fn_call_owned(&mut self, name: &str, args: &[CallArg], class: &str) -> (String, Ty) {
        let (vals, blocks, temps) = self.gen_module_fn_args(name, args);
        let r = self.emit_module_fn_call_with(name, args, &vals, &blocks, Some(class));
        for t in temps {
            self.release_temp_owned(&t);
        }
        r
    }
}
