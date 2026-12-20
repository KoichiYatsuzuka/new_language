// llvm_codegen/owned_returns.rs — 持っているポインタで返す戻り値（object_memory_plan.md 3-10 の ⅳ）。
//
// 戻り値の注釈がブロックを読めるクラス `C`（[`GenCtx::block_readable_class`]）の自由関数で、`return` が全部 `return C(..)`（位置引数だけ）の
// ものは、本体を `@f_own` として出し、`{ ptr, i64 }`（持っているポインタ, ハンドル）を返す:
// - `return C(..)` は 3-10 の ⅰ の経路（`CB_ALLOC_INSTANCE`・`owned_built`）で作り、一時領域から呼ぶ側へ移す（足さない）。高速パスなら
//   (ポインタ, 0)、従来の経路を通ったら (null, ハンドル)
// - ほかの戻り方（関数の終わり・例外で抜ける経路〔`TL_EXCEPTION`〕）は (null, ハンドル)。[`GenCtx::ret_handle`] が組む
// - `@f_impl`（`_tl`・VM・フラグの無い呼び出し）と `@f_pre`（ポインタで受け取る仮引数を持つとき）は `@f_own` を呼んで、ポインタが null でなければ
//   `CB_OBJ_GIVE_HANDLE` でアリーナへ移したハンドルを返す包み（[`own_settle_wrapper`]）
//
// 呼ぶ側（[`GenCtx::call_own`]）: フラグを付けた呼び出し（`owned_build_for`・ⅱ の `let p = f(..)` / ⅲ のポインタで受け取る仮引数への引数）は
// `@f_own` を呼び、ポインタを一時領域に持ち、結果を生成と同じ形（`owned_built` / `built_blocks`）で返す。フラグを付けた側が受け取る。
//
// 条件: `return` が全部この形（どの戻り値も作りたての `C`。共有の値を返しうる関数の結果を `mut p` へ写さずに持つと誤る）・少なくとも 1 つ。
// `try` を含む関数は外す（値を決めた後で `finally` がエラーを出すと、移したポインタを放す者がいない）。メソッド・`gen` も外す。
// `return g(..)`（位置引数だけ・`g` も同じクラスを持っているポインタで返す自由関数）も作りたての `C` を返す形に数える（3-10 の ⅹ）。どの関数が
// 当てはまるかは、候補（`return` が全部 `C(..)` か名前の呼び出し）から始め、呼ぶ先が当てはまらない関数を外していく（最大の不動点・
// 再帰も残る: どの戻り値も、作りたての `C` か、作りたての `C` を返す関数の結果）。本体で宣言する名前（仮引数・ローカル）を呼ぶ `return` は
// 外す（関数の値は共有の値を返しうる）。`return g(..)` の本体は `@g_own` を呼び、受け取ったポインタをそのまま呼ぶ側へ移す。

use crate::ast::{Expr, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use super::*;

/// 本体の `return` を集めた結果（[`GenCtx::owned_ret_shape`] の材料）。
///
/// - `rets`: 同じフレームの `return` ごとに、式が位置引数だけの `C(..)` ならその名前 `C`（ほかの式・`return` だけなら `None`）
/// - `has_try`: 同じフレームに `try` があるか
#[derive(Default)]
struct RetScan {
    rets: Vec<Option<String>>,
    has_try: bool,
}

fn scan_ret_stmts(body: &[Stmt], s: &mut RetScan) {
    for st in body {
        scan_ret_stmt(st, s);
    }
}

fn scan_ret_stmt(stmt: &Stmt, s: &mut RetScan) {
    match stmt {
        Stmt::Return(e, _) => s.rets.push(e.as_ref().and_then(|e| super::owned_locals::ctor_call(e).map(|(c, _)| c).or_else(|| self_method_call(e)))),
        Stmt::Try { .. } => s.has_try = true,
        _ => {}
    }
    crate::stmt_walk::each_subpart(stmt, &mut |part| match part {
        StmtPart::Expr(e) | StmtPart::MatchPattern(e) => scan_ret_expr(e, s),
        StmtPart::Control(b) => scan_ret_stmts(b, s),
        // 束縛・名指し（`return` を含まない）
        StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
        // 別のフレーム（そこの `return` はこの関数から戻らない）
        StmtPart::FnBody { .. }
        | StmtPart::GenBody(_)
        | StmtPart::AsyncBody(_)
        | StmtPart::TypeBody(_)
        | StmtPart::ProtocolBody(_)
        | StmtPart::ModuleBody(_) => {}
    });
}

/// `e` が位置引数だけの `self.m(..)` なら `"self.m"`（メソッドの本体の `return self.m(..)`・3-10 の ⅻ）。
fn self_method_call(e: &Expr) -> Option<String> {
    let Expr::Call { func, args, .. } = e else { return None };
    let Expr::Attr { object, attr, .. } = &**func else { return None };
    (ident_name(object) == Some("self") && args.iter().all(|a| matches!(a, crate::ast::CallArg::Positional(_))))
        .then(|| format!("self.{attr}"))
}

fn scan_ret_expr(expr: &Expr, s: &mut RetScan) {
    crate::expr_walk::each_subpart(expr, &mut |part| match part {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => scan_ret_expr(e, s),
        SubPart::Body(b) => scan_ret_stmts(b, s),
        SubPart::ForTarget(_) => {}
    });
}

impl<'a> GenCtx<'a> {
    /// `e` が作りたての値を作る呼び出しなら (作る値のクラス, 呼び出しの `func` の式のポインタ)（フラグを付ける所が共通に使う・3-10 の ⅻ）:
    /// 位置引数だけの `C(..)`（クラス `C`。クラスかは呼ぶ側が自分の欲しいクラスと比べて決める）・持っているポインタで返す自由関数 `f(..)`・
    /// レシーバのクラスが確かな（ガードの要らない: `self`・注釈の仮引数）`x.m(..)` で `m` が持っているポインタで返すメソッド。
    /// ⚠ ガードつきのレシーバは外す: 外れたときの経路（名前による呼び出し）の結果は作りたてとは限らず、写さずに持つと誤る。
    pub(super) fn owned_call_of(&self, e: &Expr) -> Option<(String, usize)> {
        if let Some(sym) = self.owned_operator_of(e) {
            return Some((self.owned_ret_fns[&sym].clone(), e as *const Expr as usize));
        }
        let Expr::Call { func, args, .. } = e else { return None };
        if !args.iter().all(|a| matches!(a, crate::ast::CallArg::Positional(_))) {
            return None;
        }
        let key = &**func as *const Expr as usize;
        if let Some(n) = ident_name(func) {
            return Some((self.owned_ret_fns.get(n).cloned().unwrap_or_else(|| n.to_string()), key));
        }
        let Expr::Attr { object, attr, .. } = &**func else { return None };
        let r = self.receiver_class(object).filter(|r| !r.guarded)?;
        let sym = self.method_callee(&r.class, attr, args);
        if !self.direct_callee(&sym, args.len(), true) {
            return None;
        }
        self.owned_ret_fns.get(&sym).map(|rc| (rc.clone(), key))
    }

    /// `e` が、レシーバのクラスが確かな（ガードの要らない）クラスの演算子のメソッドの直接呼び出しになる `-x` / `~x` / `x op y` / `2 * x` で、
    /// そのメソッドが持っているポインタで返すなら、メソッドの記号（3-24 の ⅹⅹⅳ・[`GenCtx::emit_operator_call`] /
    /// [`GenCtx::emit_unary_operator_call`] と同じ決め方）。フラグの鍵は式そのもののポインタ。
    pub(in crate::partial_compiler::llvm_codegen) fn owned_operator_of(&self, e: &Expr) -> Option<String> {
        let (sym, recv) = match e {
            Expr::UnaryOp { op, operand, .. } => (self.unary_operator_callee(op, operand)?.0, &**operand),
            Expr::BinOp { op, left, right, .. } => {
                let (sym, reflected) = self.binary_operator_callee(op, left, right)?;
                (sym, if reflected { &**right } else { &**left })
            }
            _ => return None,
        };
        (self.receiver_class(recv).is_some_and(|r| !r.guarded) && self.owned_ret_fns.contains_key(&sym)).then_some(sym)
    }

    /// `x.m(..)`（位置引数だけ・レシーバのクラスが確かな直接呼び出し）で `m` がポインタで受け取る仮引数を持つなら、引数を自由関数と同じく
    /// 評価して（[`GenCtx::gen_addr_call_args`]・ポインタで持つローカル・作りたての値のポインタを集める）`_pre` へポインタを渡す（3-10 の ⅻ）。結果は
    /// ハンドル（フラグを付けた呼び出しで `m` が持っているポインタで返すなら生成の形）。当てはまらなければ何も出さずに `None`。
    pub(in crate::partial_compiler::llvm_codegen) fn gen_addr_method_call(&mut self, func: &Expr, args: &[crate::ast::CallArg]) -> Option<String> {
        if self.typed_mode || self.blk_mode || self.terminated {
            return None;
        }
        let Expr::Attr { object, attr, .. } = func else { return None };
        if !args.iter().all(|a| matches!(a, crate::ast::CallArg::Positional(_))) {
            return None;
        }
        let r = self.receiver_class(object).filter(|r| !r.guarded)?;
        let sym = self.method_callee(&r.class, attr, args);
        if !self.direct_callee(&sym, args.len(), true) || self.fn_sigs[&sym].ret != Ty::Handle {
            return None;
        }
        if !self.addr_params.get(&sym).is_some_and(|v| v.iter().skip(1).any(Option::is_some)) {
            return None;
        }
        let own = self.owned_build_for.remove(&(func as *const Expr as usize)) && self.owned_ret_fns.contains_key(&sym);
        let passed = self.passed_mut_locals(args);
        // 引数 → レシーバ（`gen_call` と同じ順）
        let (vals, blocks, temps) = self.gen_addr_call_args(&sym, args, 1);
        let (ov, ot) = self.gen_expr(object);
        let oh = self.to_handle(&ov, ot);
        if own {
            self.own_call = Some(sym.clone());
        }
        self.method_arg_blocks = Some(blocks);
        let out = self.emit_direct_method_call(&sym, &r.class, object, &oh, ot, args, &vals, None);
        self.method_arg_blocks = None;
        self.own_call = None;
        for t in temps {
            self.release_temp_owned(&t);
        }
        self.forget_passed_children(&passed);
        Some(out)
    }
}

/// 候補（関数の名前 → (クラス, `return` が呼ぶ名前)・[`GenCtx::owned_ret_shape`]）から、`return` の呼ぶ先がクラスそのものでも同じクラスの
/// 候補でもない関数を外していき、残った関数 → クラスを返す（最大の不動点）。
///
/// 例: `{"mk": ("P", ["P"]), "wrap": ("P", ["mk"]), "bad": ("P", ["other"])}` なら `{"mk": "P", "wrap": "P"}`
pub(super) fn owned_ret_fixpoint(
    mut cands: std::collections::HashMap<String, (String, Vec<String>)>,
) -> std::collections::HashMap<String, String> {
    loop {
        let drop: Vec<String> = cands
            .iter()
            .filter(|(_, (c, names))| !names.iter().all(|n| n == c || cands.get(n).is_some_and(|(c2, _)| c2 == c)))
            .map(|(k, _)| k.clone())
            .collect();
        if drop.is_empty() {
            break;
        }
        for k in drop {
            cands.remove(&k);
        }
    }
    cands.into_iter().map(|(k, (c, _))| (k, c)).collect()
}

/// `@{name}_{wrap}({sig})`（状態と `i64` の組を返す・4-1 の ⅰ）: `@{name}_own` を同じ引数で呼び、ポインタが null でなければ `CB_OBJ_GIVE_HANDLE` でアリーナへ移した
/// ハンドル、null ならハンドルを返す。`sig` は仮引数の配列（`i64 %_h0, ptr %_bpa0` など。呼び出しの引数にもそのまま使う）。
///
/// 例: `own_settle_wrapper("mk", "impl", "i64 %_h0")` は `define internal { i64, i64 } @mk_impl(i64 %_h0)` を返す。
pub(super) fn own_settle_wrapper(name: &str, wrap: &str, sig: &str) -> String {
    use crate::interpreter::value::owned_addr::HeapKind;
    format!(
        "\ndefine internal {{ i64, i64 }} @{name}_{wrap}({sig}) {{\nentry:\n\
         \x20 %_os2 = call {{ i64, {{ ptr, i64 }} }} @{name}_own({sig})\n\
         \x20 %_os = extractvalue {{ i64, {{ ptr, i64 }} }} %_os2, 0\n\
         \x20 %_o = extractvalue {{ i64, {{ ptr, i64 }} }} %_os2, 1\n\
         \x20 %_ob = extractvalue {{ ptr, i64 }} %_o, 0\n\
         \x20 %_oh = extractvalue {{ ptr, i64 }} %_o, 1\n\
         \x20 %_on = icmp eq ptr %_ob, null\n\
         \x20 br i1 %_on, label %done, label %give\n\
         \ngive:\n\
         \x20 %_cb = load ptr, ptr @CB\n\
         \x20 %_fp = getelementptr inbounds %ArCallbacks, ptr %_cb, i32 0, i32 {CB_OBJ_GIVE_HANDLE}\n\
         \x20 %_f = load ptr, ptr %_fp\n\
         \x20 %_g = call i64 (ptr, i32) %_f(ptr %_ob, i32 {})\n\
         \x20 br label %done\n\
         \ndone:\n\
         \x20 %_r = phi i64 [ %_oh, %entry ], [ %_g, %give ]\n\
         {}}}\n",
        HeapKind::Instance.code(),
        super::status_ret::status_ret_lines("%_os", "i64", "%_r")
    )
}

impl<'a> GenCtx<'a> {
    /// 自由関数（戻り値の注釈 `ret_ann`・仮引数 `params`・本体 `body`）が戻り値を持っているポインタで返す候補なら、(クラス, `return` が呼ぶ
    /// 名前の配列)（このファイルの先頭の条件。名前がクラスそのものでない呼び出しは、呼ぶ先も当てはまるかを [`owned_ret_fixpoint`] が見る）。
    ///
    /// 例: `fn mk(let i: int) -> P: return P(float(i), 2.0)` なら `Some(("P", ["P"]))`。`return G`（グローバル）を含めば `None`。
    /// `cls` はメソッドのクラス（自由関数なら `None`）: `return self.m(..)` の名前を `m` のシンボルにする（3-10 の ⅻ）。
    pub(super) fn owned_ret_shape(
        &self,
        ret_ann: Option<&str>,
        params: &[crate::ast::Param],
        body: &[Stmt],
        cls: Option<&str>,
    ) -> Option<(String, Vec<String>)> {
        let class = ret_ann.filter(|c| self.block_readable_class(c))?;
        let mut s = RetScan::default();
        scan_ret_stmts(body, &mut s);
        if s.has_try || s.rets.is_empty() {
            return None;
        }
        let names: Option<Vec<String>> = s.rets.into_iter().collect();
        let names = names?;
        let locals = super::owned_locals::declared_names(params, body);
        // 本体の中で `self` を束縛し直さない（仮引数の `self` だけ）
        let self_fixed = cls.is_some()
            && params.first().is_some_and(|p| p.name == "self")
            && !super::owned_locals::declared_names(&[], body).contains("self");
        let mut out = Vec::with_capacity(names.len());
        for n in names {
            match n.strip_prefix("self.") {
                // `self.m` はメソッドのシンボルへ
                Some(m) if self_fixed => out.push(super::method_symbol(cls.unwrap_or_default(), m)),
                Some(_) => return None,
                // 本体で宣言する名前（関数の値）を呼ぶ `return` は外す
                None if n != class && locals.contains(&n) => return None,
                None => out.push(n),
            }
        }
        Some((class.to_string(), out))
    }

    /// `@{name}_own` の本体の戻り: (ポインタ, ハンドル) の組を返す。
    pub(super) fn ret_pair(&mut self, blk: &str, h: &str) {
        if self.terminated {
            return;
        }
        let a = self.fresh_reg();
        self.ec(&format!("{a} = insertvalue {{ ptr, i64 }} undef, ptr {blk}, 0"));
        let b = self.fresh_reg();
        self.ec(&format!("{b} = insertvalue {{ ptr, i64 }} {a}, i64 {h}, 1"));
        self.ec(&format!("ret {{ ptr, i64 }} {b}"));
        self.terminated = true;
    }

    /// `@{name}_own` の本体の `return expr`（[`Self::own_ret`] がある間）: `expr` が `C(..)` ならアリーナに積まずに作り、ポインタを一時領域から
    /// 呼ぶ側へ移して返す（ほかの値・作れなかった生成は (null, ハンドル)）。
    pub(super) fn gen_owned_return(&mut self, class: &str, expr: &Expr) {
        // `C(..)` か、同じクラスを持っているポインタで返す関数・メソッドの呼び出し（3-10 の ⅹ・ⅻ）
        let key = self.owned_call_of(expr).filter(|(c, _)| c == class).map(|(_, k)| k);
        if let Some(k) = key {
            self.owned_build_for.insert(k);
        }
        let (v, vt) = self.gen_expr(expr);
        if let Some(k) = key {
            self.owned_build_for.remove(&k);
        }
        let (blk, h, fresh) = match self.owned_built.remove(&v) {
            Some((blk, tmp)) => {
                // 一時領域から呼ぶ側へ移す（足さない）。領域は空にして表から外す（後の経路で放さない）
                self.forget_owned_slot(&tmp);
                self.ec(&format!("store ptr null, ptr {tmp}"));
                (blk, v, true)
            }
            None => {
                let h = self.to_handle(&v, vt);
                let fresh = self.fresh_regs.contains(&h);
                ("null".to_string(), h, fresh)
            }
        };
        self.ret_counts.0 += 1;
        self.ret_counts.1 += usize::from(fresh);
        // 囲む `for` のイテレータと、ほかの持っているポインタを放してから戻る（`try` は無い）
        self.emit_finallys(0, 0, 0);
        self.ret_pair(&blk, &h);
    }

    /// 戻り値を持っているポインタで返す関数 `sym`（クラス `class`）を `@{sym}_own` で呼ぶ（[`Self::call_impl`] のハンドルを返す経路と同じ巻き戻しと
    /// 例外の確かめ）。`params` は内部 ABI の引数、`blocks` はポインタで受け取る仮引数へ渡すポインタ（3-10 の ⅲ）、`arg_blocks` はブロックも受け取る
    /// 仮引数へ渡すブロック（3-24 の ⅲ・どちらも仮引数の位置ごと）。結果は生成と同じ形で返す:
    /// ハンドル（高速パスなら 0）を返し、`owned_built` に (ポインタ, 一時領域)、`built_blocks` に (ポインタ, クラス) を入れる。受け取る側が
    /// `owned_built` から外して持つ。
    pub(in crate::partial_compiler::llvm_codegen) fn call_own(
        &mut self,
        sym: &str,
        params: &str,
        save: Option<CallSave>,
        blocks: &[Option<String>],
        arg_blocks: &[Option<String>],
        class: &str,
    ) -> (String, Ty) {
        let deferred = match &save {
            Some(CallSave::Loop) => true,
            None => self.loop_rewinds_calls(sym),
            Some(_) => false,
        };
        // 呼ばれた側が自分で巻き戻すなら（3-14 の ⅴ）、残すのはハンドルで返した経路の結果のスロットだけ: 保存点を取らず、ポインタが null の
        // ときだけ積んだと数える（引数の複製の保存点 `save` はそのまま巻き戻す）
        let rewinds_itself = self.own_rewinding_fns.contains(sym);
        let save = if deferred {
            None
        } else if rewinds_itself {
            save
        } else {
            self.save_before_call(sym, save)
        };
        if rewinds_itself {
            self.note_own_call_before();
        } else if deferred && self.pushing_fns.contains(sym) {
            self.note_push();
        }
        let mut ps: Vec<String> = if params.is_empty() { Vec::new() } else { vec![params.to_string()] };
        for (i, c) in self.addr_params.get(sym).cloned().unwrap_or_default().iter().enumerate() {
            if c.is_some() {
                let b = blocks.get(i).cloned().flatten().unwrap_or_else(|| "null".to_string());
                ps.push(format!("ptr {b}"));
            }
        }
        // ブロックも受け取る仮引数のブロック（3-24 の ⅲ）
        ps.extend(self.arg_blk_tail(sym, arg_blocks));
        let (st, pair) = self.call_status("{ ptr, i64 }", &format!("@{sym}_own({})", ps.join(", ")));
        let blk = self.fresh_reg();
        self.ec(&format!("{blk} = extractvalue {{ ptr, i64 }} {pair}, 0"));
        let raw = self.fresh_reg();
        self.ec(&format!("{raw} = extractvalue {{ ptr, i64 }} {pair}, 1"));
        if rewinds_itself {
            self.note_own_call_after(&blk);
        }
        let h = self.rewind_after_call(save, Some(&raw));
        // 例外ならポインタは null（呼ばれた側が放した）
        self.check_exc_after_call(sym, &st);
        let al = self.new_temp_owned_slot(super::owned::ObjTy::Instance(class.to_string()));
        self.ec(&format!("store ptr {blk}, ptr {al}"));
        self.built_blocks.insert(h.clone(), (blk.clone(), class.to_string()));
        self.owned_built.insert(h.clone(), (blk, al));
        (h, Ty::Handle)
    }

    /// 式の文 `e`（値を使わない）を出す。`e` が作りたての値を作る呼び出し（[`Self::owned_call_of`]・名前の呼び出しはこのモジュールの
    /// クラスの生成か持っているポインタで返す自由関数）なら、フラグを付けてアリーナに積まずに作り（当てはまれば `owned_built`）、文の終わりで
    /// 手放す（object_memory_plan.md 3-21 の ⅰ）。外れたときの経路（今までの生成・名前による呼び出し）の結果はハンドルのまま（今までどおり）。
    ///
    /// 例: ループの中の `Item(i)`（作って捨てる）は `CB_NEW_INSTANCE` でなく実行時の表の生成を呼び、反復ごとの巻き戻しも要らない
    pub(super) fn gen_discarded_expr(&mut self, e: &Expr) {
        let key = self.discarded_owned_key(e);
        if let Some(k) = key {
            self.owned_build_for.insert(k);
        }
        let (v, _) = self.gen_expr(e);
        let Some(k) = key else { return };
        self.owned_build_for.remove(&k);
        if let Some((_, tmp)) = self.owned_built.remove(&v) {
            self.built_blocks.remove(&v);
            self.release_temp_owned(&tmp);
        }
    }

    /// 式の文 `e` を作りたての値として作れるなら、そのフラグの鍵（[`Self::gen_discarded_expr`]）。
    fn discarded_owned_key(&self, e: &Expr) -> Option<usize> {
        if self.typed_mode || self.blk_mode || self.terminated {
            return None;
        }
        // クラスの演算子のメソッドを呼ぶ演算（`-v` / `a + b`・3-24 の ⅹⅹⅳ）
        if matches!(e, Expr::UnaryOp { .. } | Expr::BinOp { .. }) {
            return self.owned_call_of(e).map(|(_, k)| k);
        }
        let Expr::Call { func, .. } = e else { return None };
        if let Some(callee) = ident_name(func) {
            let class = self.all_class_fields.contains_key(callee);
            if self.locals.contains_key(callee) || !(class || self.owned_ret_fns.contains_key(callee)) {
                return None;
            }
        }
        self.owned_call_of(e).map(|(_, k)| k)
    }
}
