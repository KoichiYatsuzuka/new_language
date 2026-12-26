// llvm_codegen/owned_locals.rs — ポインタで持つローカル（object_memory_plan.md 3-10 の ⅱ）。
//
// `let p = C(..)` / `mut p = C(..)` の `p` を、アリーナに積まずに作ったインスタンスの持っているポインタで持つ:
// - 生成は 3-10 の ⅰ の経路（`CB_ALLOC_INSTANCE`・`owned_built`）。結果のポインタを `p` の名前の領域（`owned.rs` の `%_owN`）へ移す。
//   領域は文の配列の終わりと、そこを抜ける全部の経路で手放す（3-9 の骨組み）
// - 変数の領域（`alloca i64`）には、高速パスなら 0（`None`）、従来の経路を通ったら（ポインタが null）そのハンドルを入れる
// - `p.f`（数のフィールド）の読み書きは領域のポインタから直接（`BlockSrc::Owned`）。外れたときの経路（未初期化・ポインタが null）だけハンドルを使う
//   （ポインタが null でなければ `CB_OBJ_TO_HANDLE` でアリーナへ積む）
// - ほかの形で `p` を読む所（安全網）は、同じくハンドルにしてから従来の経路を使う（[`GenCtx::addr_local_handle`]）
//
// 当てはまる変数（[`GenCtx::addr_local_candidates`]）: 関数の中で宣言が 1 つだけ（仮引数・`for` の変数・`except` の別名・入れ子の
// 関数の中の宣言も数える）で、初期化式が位置引数だけのこのモジュールのクラスの生成で、ほかに現れるのが全部 `p.f` / `p.f = v` /
// `p.f op= v`（`f` はポインタから読める数のフィールド）・`p is T`・`p.g is T`（`g` はタグ付きのスロット・3-27 の ⅱ・`type_tests.rs`）のもの。
// 入れ子の関数・`gen`・`async` の本体に現れたら外す（捕まえる）。
// 代入（`p = ..`・`p += ..`）・`freeze p` も外す。ただし `mut` の変数の、宣言と同じクラスの作りたての値（`p = C(..)`・持っている
// ポインタで返す関数やメソッドの呼び出し）での束縛し直しは外さない（3-17・[`GenCtx::gen_addr_local_rebind`]: 新しいポインタを領域へ移し、
// 前のポインタを手放す）。`let` は束縛でインスタンスを凍らせる（`bind_fresh_in_place`）が、数のフィールドを
// 読むだけ（`let` のフィールドへの書き込みは静的なエラー）なので見分けられず、凍らせない。⚠ `__freeze__` を持ちうるクラスは `let` では
// 外す（フックが動くのは見える）。
//
// ポインタで受け取る `let` 仮引数（3-10 の ⅲ・[`GenCtx::addr_param_class`]）: 本体が `p.f`（ポインタから読める数のフィールド）の読みでしか使わない
// クラスの `let` 仮引数は、`_pre` の追加の仮引数 `ptr %_bpa{i}` でも受け取る（入口の先読みが、空でなければそのポインタから読み、空なら今までどおり
// `CB_INST_BLOCK` で取る。外れたときの経路は `BlockSrc::Owned`）。呼ぶ側（[`GenCtx::gen_module_fn_args`]・自由関数の直接呼び出し）は、引数が
// 生成 `C(..)` ならアリーナに積まずに作ってポインタを渡し（呼んだ後で放す）、`let` のポインタで持つローカルなら領域のポインタを渡す（変数の
// ハンドルは高速パスなら 0）。どちらも束縛のコピー（`copy_for_let`）をしない: 作りたての値・`let` の値は写さずに束縛し、凍らせるのは数の
// フィールドを読むだけの本体からは見分けられない。ポインタで持つローカルを引数に渡すのは、この形の呼び出しの `let` 仮引数へ渡すときだけ
// （走査の `args`）と、`mut` の変数をポインタで受け取る `mut` 仮引数へ渡すとき（共有・3-10 の ⅶ）。
//
// ポインタで受け取る `mut` 仮引数（3-10 の ⅶ・[`GenCtx::addr_param_class`]）: 本体が `p.f` / `p.c.f` の読み書きでしか使わない `mut` 仮引数。
// 入口でブロックを取り（渡されたポインタか `CB_INST_BLOCK`）、読み書きに使う（[`BlockSrc::Gated`]）。呼び出しが失敗したらすぐ抜けるので、エラーの
// 後に呼ぶ側と共有するオブジェクトへ書くことは無い（object_memory_plan.md 4-3 の ⅰ）。子のポインタは入れ子のレシーバの領域（`ap_vars`）に覚え、ほかの呼び出しの後で捨てる。
//
// メソッドのレシーバ（3-10 の ⅷ）: `p.m(..)` は、`m` がポインタで呼ぶ変種（`_blk`）を持ちレシーバをポインタか平たい読みで受けるなら
// （[`GenCtx::blk_receiver_ok`]）、上の候補の条件を満たす使い方として数える。`_blk` の呼び出しはレシーバのブロックをそのまま渡す
// （[`GenCtx::owned_receiver_block`]）。
//
// 作りたての子の格納（3-10 の ⅸ・`owned_stores.rs`）: `mut` の変数・`mut` 仮引数の `p.c = C(..)` も、上の候補の条件を満たす使い方として
// 数える（子をスロットへポインタのまま移す）。`p.c = q`（3-10 の ⅺ）も同じく数え、右辺の `q` は外さない（コピーをポインタで作る）。
//
// 戻り値を持っているポインタで返す関数（3-10 の ⅳ・`owned_returns.rs`）の呼び出し `f(..)` も、生成と同じに扱う: `let p = f(..)` / `mut p = f(..)` は
// ポインタで持つローカルの候補（クラスは `f` の戻り値のクラス）、ポインタで受け取る仮引数への引数 `f(..)` はポインタを渡す。どちらも `@f_own` を呼ぶ
// （[`GenCtx::gen_module_fn_call_owned`]）。`f` の戻り値はどれも作りたてなので、写さずに持ってよい。

use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use std::collections::{HashMap, HashSet};
use super::*;
use super::blk::BlkOp;

/// ポインタで持つローカル 1 つ（[`GenCtx::addr_locals`] の値）。
///
/// - `al`: 持っているポインタの領域（`%_owN`・`alloca ptr`。従来の経路を通ったら null）
/// - `var`: 変数の領域（`alloca i64`。高速パスなら 0、従来の経路ならそのハンドル）
/// - `class`: インスタンスのクラス（生成したクラスそのもの）
/// - `is_let`: `let` で宣言したか（ポインタで受け取る仮引数へ写さずに渡せる）
/// - `cursor`: カーソル（`cursor_locals.rs`・3-24 の ⅻ）なら、宣言で写したブロックのクラスの 8 バイトの領域（`%_cwN`・`alloca i64`）
/// - `nullable`: `None` でありうるか（カーソルとフィールドの値の束縛・`field_views.rs`・3-24 の ⅹⅲ）。ポインタが空で `var` が 0 なら `None`
#[derive(Clone, Debug)]
pub(super) struct AddrLocal {
    pub(super) al: String,
    pub(super) var: String,
    pub(super) class: String,
    pub(super) is_let: bool,
    pub(super) cursor: Option<String>,
    pub(super) nullable: bool,
}

/// 本体を走査して集めたもの（[`GenCtx::addr_local_candidates`] の材料）。
///
/// - `decls`: 名前ごとの宣言の数（入れ子の関数の中も・仮引数・`for` の変数・`except` の別名を含む）
/// - `ctors`: 初期化式がクラスの生成の `let` / `mut` → (クラス, 呼び出しの `func` の式のポインタ, `let` か)
/// - `uses`: `名前.属性` / `名前.属性.属性` の形の出現（読み・代入先・複合代入の先）→ (名前, 属性, 入れ子の属性)
/// - `args`: 名前の呼び出し `f(.., x, ..)` の位置引数に素で現れた名前 → (呼ぶ名前, 位置)。ポインタで受け取る仮引数への引数なら外さない
/// - `bad`: ほかの形で現れた名前（素の読み・代入・`freeze`・入れ子の本体の中の出現）
#[derive(Default)]
struct Scan {
    decls: HashMap<String, usize>,
    /// そのうち、デコレータの無い `fn` / `gen` の定義の数
    fn_defs: HashMap<String, usize>,
    ctors: HashMap<String, (String, usize, bool)>,
    /// 初期化式がレシーバの名前のメソッドの呼び出し `x.m(..)`（位置引数だけ）の `let` / `mut` → (レシーバの名前, メソッド, `func` の式のポインタ,
    /// `let` か)。レシーバが `self` か注釈の仮引数で、`m` が持っているポインタで返すなら候補（3-10 の ⅻ）
    method_ctors: HashMap<String, (String, String, usize, bool)>,
    uses: Vec<(String, String, Option<String>)>,
    /// `名前.メソッド(..)`（位置引数だけ）の呼び出し → (名前, メソッド, 引数の数, 引数が全部数の項の形か)。レシーバをポインタのまま `_blk` へ
    /// 渡せるか（3-10 の ⅷ・`_blk` の呼び出しは引数が数の項であることを求める〔`numeric_leaf`〕）
    calls: Vec<(String, String, usize, bool)>,
    /// `名前.属性 = C(..)`（位置引数だけの生成か関数の呼び出し）→ (名前, 属性, `C`)。作りたての子をスロットへ移す格納（3-10 の ⅸ・
    /// `owned_stores.rs`）
    stores: Vec<(String, String, String)>,
    /// `名前.属性 = 変数`（右辺が素の名前）→ (名前, 属性, 変数)。変数の値のコピーをポインタで作ってスロットへ移す格納（3-10 の ⅺ）。右辺の変数は
    /// この形では外さない（ポインタで持たないなら安全網がハンドルにする）
    var_stores: Vec<(String, String, String)>,
    /// `名前.属性 = x.m(..)`（位置引数だけ・レシーバは名前）→ (名前, 属性, レシーバ, メソッド, 引数の数)（3-10 の ⅻ）
    mstores: Vec<(String, String, String, String, usize)>,
    /// 仮引数を宣言として数えたか（[`GenCtx::addr_local_candidates`] は数え、仮引数の判定の走査は数えない）
    params_declared: bool,
    /// 名前の呼び出し `f(.., x, ..)` の素の名前の引数 → (名前, 呼ぶ名前, 位置, `func` の式のポインタ)。式のポインタは、呼び出しが trait の仮引数を
    /// 具体化した変種を呼ぶか（`GenCtx::spec_callee_at`・3-4 の ⅱ）を引くのに使う
    args: Vec<(String, String, usize, usize)>,
    /// メソッドの呼び出し `x.m(.., w, ..)`（位置引数だけ）の素の名前の引数 → (名前, レシーバの名前, メソッド, 位置)。ポインタで受け取る仮引数への
    /// 引数なら外さない（3-10 の ⅻ）
    margs: Vec<(String, String, String, usize)>,
    /// 束縛し直しを候補の使い方として数えるか（[`GenCtx::addr_local_candidates`] だけ。仮引数の判定の走査は、今までどおり代入された名前を
    /// `bad` にする）
    allow_rebinds: bool,
    /// `名前 = C(..)` / `名前 = x.m(..)`（位置引数だけ）の束縛し直し → (名前, 生成か関数の名前, (レシーバ, メソッド))（3-17）
    #[allow(clippy::type_complexity)]
    rebinds: Vec<(String, Option<String>, Option<(String, String)>)>,
    bad: HashSet<String>,
    /// 代入の先になった名前（`x = ..`・`x op= ..`・入れ子の本体の中も・3-24 の ⅹⅹⅳ）。演算子のレシーバ（`-x` の `x`・素の読みなので `bad`）の
    /// クラスが注釈のままかを見るのに使う
    assigned: HashSet<String>,
    /// `x is T` を候補の使い方として数えるか（[`GenCtx::addr_local_candidates`] だけ・3-27 の ⅱ。ポインタで持つローカルの判定は `type_tests.rs`）
    allow_tests: bool,
    /// `名前.属性 is T`（`not` も）→ (名前, 属性)。属性がタグ付きのスロットなら外さない（3-27 の ⅱ・[`GenCtx::tagged_test_ok`]）
    tag_tests: Vec<(String, String)>,
}

impl Scan {
    fn declare(&mut self, name: &str) {
        *self.decls.entry(name.to_string()).or_default() += 1;
    }

    /// レシーバの名前 `recv` のメソッド `m` の呼び出しの引数の数（全部の呼び出しで同じときだけ）。
    /// 名前 `r` を本体で束縛し直していないか（仮引数の宣言の分を除いて 0 回）。
    fn not_rebound(&self, r: &str) -> bool {
        self.decls.get(r).copied().unwrap_or(0) == usize::from(self.params_declared) && !self.rebinds.iter().any(|(n, ..)| n == r)
    }

    fn calls_nargs(&self, recv: &str, m: &str) -> Option<usize> {
        let mut ns = self.calls.iter().filter(|(n, mm, _, _)| n == recv && mm == m).map(|(_, _, k, _)| *k);
        let first = ns.next()?;
        ns.all(|k| k == first).then_some(first)
    }
}

/// `expr` が位置引数だけの `C(..)`（`C` は名前）なら (`C`, `func` の式のポインタ)。`C` はクラスの名前か、戻り値を持っているポインタで返す
/// 関数の名前（3-10 の ⅳ・呼ぶ側が [`GenCtx::owned_ret_fns`] で引く）。
pub(super) fn ctor_call(expr: &Expr) -> Option<(String, usize)> {
    let Expr::Call { func, args, .. } = expr else { return None };
    let class = ident_name(func)?;
    if !args.iter().all(|a| matches!(a, CallArg::Positional(_))) {
        return None;
    }
    Some((class.to_string(), &**func as *const Expr as usize))
}

/// `expr` が位置引数だけの `x.m(..)`（`x` は名前）なら (`x`, `m`, `func` の式のポインタ)（3-10 の ⅻ）。
/// クラスの演算子のメソッドを呼ぶ形（3-24 の ⅹⅹⅳ）も同じに数える: `-x` / `~x` は (`x`, `__neg__` / `__invert__`, 式のポインタ)、`x op y` は
/// (`x`, 左のメソッド, 式のポインタ)、`2 * x`（左が数・文字列・真偽値のリテラル）は (`x`, 反対側のメソッド, 式のポインタ)。当てはまるか（レシーバの
/// クラス・右の型）は生成のとき [`GenCtx::owned_call_of`] が決め、外れれば今までどおり。
fn method_ctor_call(expr: &Expr) -> Option<(String, String, usize)> {
    let key = expr as *const Expr as usize;
    match expr {
        Expr::UnaryOp { op, operand, .. } => {
            let m = match op {
                crate::ast::UnaryOp::Neg => "__neg__",
                crate::ast::UnaryOp::BitNot => "__invert__",
                crate::ast::UnaryOp::Not => return None,
            };
            return Some((ident_name(operand)?.to_string(), m.to_string(), key));
        }
        Expr::BinOp { op, left, right, .. } => {
            let (fwd, refl) = op.dunder_pair()?;
            return match (ident_name(left), &**left) {
                (Some(l), _) => Some((l.to_string(), fwd.to_string(), key)),
                (None, Expr::Int(_) | Expr::Float(_) | Expr::Bool(_) | Expr::Str(_)) => {
                    Some((ident_name(right)?.to_string(), refl.to_string(), key))
                }
                _ => None,
            };
        }
        _ => {}
    }
    let Expr::Call { func, args, .. } = expr else { return None };
    let Expr::Attr { object, attr, .. } = &**func else { return None };
    let recv = ident_name(object)?;
    if !args.iter().all(|a| matches!(a, CallArg::Positional(_))) {
        return None;
    }
    Some((recv.to_string(), attr.clone(), &**func as *const Expr as usize))
}

/// `e` が `x.属性` なら `x`。
fn attr_parent(e: &Expr) -> Option<&Expr> {
    match e {
        Expr::Attr { object, .. } => Some(object),
        _ => None,
    }
}

/// `e` が数の項の形か（数のリテラル・名前・`-x`・`+` / `-` / `*`）。名前の型は生成のときに `numeric_leaf` が決める（3-10 の ⅷ）。
fn numeric_shape(e: &Expr) -> bool {
    match e {
        Expr::Int(_) | Expr::Float(_) | Expr::Ident { .. } => true,
        Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand, .. } => numeric_shape(operand),
        Expr::BinOp { op: crate::ast::BinOp::Add | crate::ast::BinOp::Sub | crate::ast::BinOp::Mul, left, right, .. } => {
            numeric_shape(left) && numeric_shape(right)
        }
        _ => false,
    }
}

/// `e` が `名前.属性` なら (名前, 属性)。
fn child_of_name(e: &Expr) -> Option<(&str, &str)> {
    let Expr::Attr { object, attr, .. } = e else { return None };
    Some((ident_name(object)?, attr.as_str()))
}

/// 文の配列を走査する。`nested` は入れ子の関数（別のフレーム）の中か（そこでの出現は全部 `bad`）。
fn scan_stmts(body: &[Stmt], nested: bool, s: &mut Scan) {
    for st in body {
        scan_stmt(st, nested, s);
    }
}

fn scan_stmt(stmt: &Stmt, nested: bool, s: &mut Scan) {
    crate::decl_names::each_declared_name(stmt, &mut |n, _, _| s.declare(n));
    match stmt {
        Stmt::FnDef { decorators, .. } if !decorators.is_empty() => {}
        Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } => *s.fn_defs.entry(name.clone()).or_default() += 1,
        _ => {}
    }
    match stmt {
        Stmt::Let(name, _, expr, _) | Stmt::Mut(name, _, expr, _) if !nested => {
            if let Some((class, key)) = ctor_call(expr) {
                s.ctors.insert(name.clone(), (class, key, matches!(stmt, Stmt::Let(..))));
            } else if let Some((recv, m, key)) = method_ctor_call(expr) {
                s.method_ctors.insert(name.clone(), (recv, m, key, matches!(stmt, Stmt::Let(..))));
            }
        }
        // `p = C(..)` / `p = f(..)` / `p = x.m(..)`（3-17）: 束縛し直しとして覚え（名前は外さない）、値は宣言の初期化式と同じに走査する
        Stmt::Assign { name, value, .. }
            if !nested && s.allow_rebinds && (ctor_call(value).is_some() || method_ctor_call(value).is_some()) =>
        {
            let ctor = ctor_call(value).map(|(c, _)| c);
            let mc = method_ctor_call(value).map(|(r, m, _)| (r, m));
            s.rebinds.push((name.clone(), ctor, mc));
            scan_expr(value, nested, s);
            return;
        }
        // `p.c = C(..)`（3-10 の ⅸ）: 格納として覚え、値の生成（の引数）は走査する
        Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. }
            if !nested && ident_name(object).is_some() && ctor_call(value).is_some() =>
        {
            let (ctor, _) = ctor_call(value).unwrap_or_default();
            s.stores.push((ident_name(object).unwrap_or_default().to_string(), attr.clone(), ctor));
            scan_expr(value, nested, s);
            return;
        }
        // `p.c = x.m(..)`（3-10 の ⅻ）: 格納として覚え、値（レシーバと引数）は走査する
        Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. }
            if !nested && ident_name(object).is_some_and(|n| n != "self") && method_ctor_call(value).is_some() =>
        {
            let (recv, m, _) = method_ctor_call(value).unwrap_or_default();
            // 引数の数（`x op y` は 1・`-x` は 0）
            let k = match value {
                Expr::Call { args, .. } => args.len(),
                Expr::BinOp { .. } => 1,
                _ => 0,
            };
            s.mstores.push((ident_name(object).unwrap_or_default().to_string(), attr.clone(), recv, m, k));
            scan_expr(value, nested, s);
            return;
        }
        // `p.c = q`（3-10 の ⅺ）。レシーバが `self`（ポインタで持たない）なら、`q` をポインタで持っても安全網がハンドルへ戻すだけなので、今までどおり
        // 値として使う形（下の経路で `q` を外す）
        Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. }
            if !nested && ident_name(object).is_some_and(|n| n != "self") && ident_name(value).is_some() =>
        {
            let (n, q) = (ident_name(object).unwrap_or_default(), ident_name(value).unwrap_or_default());
            s.var_stores.push((n.to_string(), attr.clone(), q.to_string()));
            return;
        }
        Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. }
        | Stmt::AttrCompoundAssign { target: Expr::Attr { object, attr, .. }, value, .. }
            if !nested && ident_name(object).is_some() =>
        {
            s.uses.push((ident_name(object).unwrap_or_default().to_string(), attr.clone(), None));
            scan_expr(value, nested, s);
            return;
        }
        // `p.c.f = v` / `p.c.f op= v`（3-10 の ⅵ）
        Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. }
        | Stmt::AttrCompoundAssign { target: Expr::Attr { object, attr, .. }, value, .. }
            if !nested && child_of_name(object).is_some() =>
        {
            let (n, c) = child_of_name(object).unwrap_or_default();
            s.uses.push((n.to_string(), c.to_string(), Some(attr.clone())));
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
            s.assigned.insert(n.to_string());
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
        // `x is T`（3-27 の ⅱ）: ポインタが空でなければ型記述子で答える
        Expr::IsType { expr: e, .. } if !nested && s.allow_tests && ident_name(e).is_some() => return,
        // `x.f is T`（3-27 の ⅱ）: `f` がタグ付きのスロットならタグと中身で答える
        Expr::IsType { expr: e, .. }
            if !nested && s.allow_tests && matches!(&**e, Expr::Attr { object, .. } if ident_name(object).is_some()) =>
        {
            if let Expr::Attr { object, attr, .. } = &**e {
                s.tag_tests.push((ident_name(object).unwrap_or_default().to_string(), attr.clone()));
            }
            return;
        }
        Expr::Attr { object, attr, .. } if !nested && ident_name(object).is_some() => {
            s.uses.push((ident_name(object).unwrap_or_default().to_string(), attr.clone(), None));
            return;
        }
        // `p.m(..)`（位置引数だけ・3-10 の ⅷ）: レシーバは記録し、引数は走査する
        Expr::Call { func, args, .. }
            if !nested
                && child_of_name(func).is_some()
                && args.iter().all(|a| matches!(a, CallArg::Positional(_))) =>
        {
            let (n, m) = child_of_name(func).unwrap_or_default();
            let leaves = args.iter().all(|a| numeric_shape(a.expr()));
            s.calls.push((n.to_string(), m.to_string(), args.len(), leaves));
            for (i, a) in args.iter().enumerate() {
                match ident_name(a.expr()) {
                    Some(w) => s.margs.push((w.to_string(), n.to_string(), m.to_string(), i)),
                    None => scan_expr(a.expr(), nested, s),
                }
            }
            return;
        }
        // `p.c.f`（3-10 の ⅵ）
        Expr::Attr { object, attr, .. } if !nested && child_of_name(object).is_some() => {
            let (n, c) = child_of_name(object).unwrap_or_default();
            s.uses.push((n.to_string(), c.to_string(), Some(attr.clone())));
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
            let addr = &**func as *const Expr as usize;
            for (i, a) in args.iter().enumerate() {
                match ident_name(a.expr()) {
                    Some(n) => s.args.push((n.to_string(), callee.clone(), i, addr)),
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

/// 関数（仮引数 `params`・本体 `body`）の中で宣言する名前（仮引数・ローカル・`for` の変数・`except` の別名・入れ子の関数の中も）。
pub(super) fn declared_names(params: &[Param], body: &[Stmt]) -> HashSet<String> {
    scan_names(params, body).decls.into_keys().collect()
}

/// [`declared_names`] のうち、デコレータの無い `fn` / `gen` の定義だけが束縛する名前（多重定義を含む）。
pub(super) fn arrow_fn_names(params: &[Param], body: &[Stmt]) -> HashSet<String> {
    let Scan { decls, fn_defs, .. } = scan_names(params, body);
    fn_defs.into_iter().filter(|(n, k)| decls.get(n) == Some(k)).map(|(n, _)| n).collect()
}

fn scan_names(params: &[Param], body: &[Stmt]) -> Scan {
    let mut s = Scan::default();
    for p in params {
        s.declare(&p.name);
    }
    scan_stmts(body, false, &mut s);
    s
}

impl<'a> GenCtx<'a> {
    /// 関数を出し始める所: ポインタで持つローカルの候補（[`Self::addr_local_candidates`]）と、その子のスロット（`p.c.f` の `c`）を入れ、子のポインタの
    /// 領域の表を空にする（3-10 の ⅵ）。
    pub(super) fn set_addr_local_cands(&mut self, params: &[Param], body: &[Stmt]) {
        let (cands, children) = self.addr_local_candidates(params, body);
        self.addr_local_cands = cands;
        self.overwritten.cands = super::overwritten_args::overwritten_candidates(params, body);
        // カーソルとしてポインタで持つ `mut` のローカル（3-24 の ⅻ）
        self.cursor_cands = self.cursor_local_candidates(params, body);
        // フィールドの値をポインタで持つ `let` のローカル（3-24 の ⅹⅲ）
        self.view_cands = self.field_view_candidates(params, body);
        self.str_views.clear();
        self.tagged_views.clear();
        // ポインタで持つ数の `list`（3-11 の ⅰ）
        self.addr_list_cands = self.addr_list_candidates(params, body);
        // ポインタで持つ `dict` / `set`（3-27 の ⅴ）
        self.owned_dict_cands = self.owned_dict_candidates(params, body);
        self.owned_dicts.clear();
        // 要素ごとの変数で持つ数の `tuple`（3-27 の ⅵ）
        self.tuple_local_cands = self.tuple_local_candidates(params, body);
        self.tuple_locals.clear();
        // 中身をポインタで読む `bytes`（3-27 の ⅵ）
        self.bytes_view_cands = self.bytes_view_candidates(params, body);
        self.bytes_views.clear();
        // 呼び先へ直接呼ぶ関数・クラス・バインドメソッドの `let`（3-27 の ⅶ）。前の関数の印は外す（仮引数の印はこの後で付く）
        for n in std::mem::take(&mut self.fn_cached_lets) {
            self.let_fn_params.remove(&n);
        }
        (self.fn_alias_cands, self.fn_cached_lets) = self.fn_alias_candidates(params, body);
        self.fn_aliases.clear();
        // ポインタで持つ `str` のローカル（3-13 の ⅰ）
        let cls = self.current_class.clone();
        self.str_local_cands = self.str_local_candidates(params, body, cls.as_deref());
        self.str_slots.clear();
        self.char_views.clear();
        self.addr_local_children = children;
        self.child_block_slots.clear();
    }

    /// 関数（仮引数 `params`・本体 `body`）の中でポインタで持てるローカル → 初期化式の呼び出しの `func` の式のポインタ（このファイルの先頭の
    /// 条件）と、候補ごとの子のスロット（`p.c.f` の `c`・重なりなし・3-10 の ⅵ）。関数を出し始める所（[`Self::set_addr_local_cands`]）が呼ぶ。
    ///
    /// 例: `fn f(n: int) -> float: let p = P(1.0, 2.0); return p.x * p.y` なら `({"p": (<P の式のポインタ>, true)}, {})`（`true` は `let` か）
    #[allow(clippy::type_complexity)]
    pub(super) fn addr_local_candidates(&self, params: &[Param], body: &[Stmt]) -> (HashMap<String, (usize, bool)>, HashMap<String, Vec<String>>) {
        let mut s = Scan { params_declared: true, allow_rebinds: true, allow_tests: true, ..Scan::default() };
        for p in params {
            s.declare(&p.name);
        }
        scan_stmts(body, false, &mut s);
        let mut out = HashMap::new();
        let mut children = HashMap::new();
        // 生成・関数の呼び出し `ctor(..)` の結果のクラス: 戻り値を持っているポインタで返す関数の呼び出しなら、その戻り値のクラス（同名のローカルが
        // あれば外れる）
        let ctor_class = |ctor: &String| match self.owned_ret_fns.get(ctor) {
            Some(c) if !s.decls.contains_key(ctor) => c.clone(),
            _ => ctor.clone(),
        };
        // 持っているポインタで返すメソッドの呼び出し `recv.m(..)` の結果のクラス（3-10 の ⅻ）: レシーバのクラスが確かなもの（ガードの要らない
        // `self`・注釈の仮引数で、本体で束縛し直さない）
        let method_class = |recv: &String, m: &String| -> Option<String> {
            let rc = match recv.as_str() {
                "self" => self.current_class.clone(),
                r => params.iter().find(|p| p.name == r).and_then(|p| p.type_ann.clone()),
            };
            // 演算子の形（`-x` / `x + y`・メソッドの名前が `__..__`・3-24 の ⅹⅹⅳ）のレシーバは素の読みなので `bad` に入る。代入の先でなければよい
            let op_form = m.starts_with("__") && m.ends_with("__");
            let unassigned = if op_form { !s.assigned.contains(recv) } else { !s.bad.contains(recv) };
            let rc = rc.filter(|_| recv == "self" || s.decls.get(recv) == Some(&1) && unassigned && s.not_rebound(recv))?;
            self.owned_ret_fns.get(&super::method_symbol(&rc, m)).cloned()
        };
        // 生成・関数の呼び出しの宣言と、持っているポインタで返すメソッドの呼び出しの宣言（3-10 の ⅻ）を、(名前, クラス, 式のポインタ, `let` か) に
        let mut decls_of: Vec<(&String, String, usize, bool)> = Vec::new();
        for (name, (ctor, key, is_let)) in &s.ctors {
            decls_of.push((name, ctor_class(ctor), *key, *is_let));
        }
        for (name, (recv, m, key, is_let)) in &s.method_ctors {
            if let Some(c) = method_class(recv, m) {
                decls_of.push((name, c, *key, *is_let));
            }
        }
        // 束縛し直していない名前と、どの束縛し直しも同じクラスの作りたての値を入れる `mut` の名前（3-17）
        let rebinds_ok = |name: &String, class: &String, is_let: bool| {
            s.rebinds.iter().filter(|(n, ..)| n == name).all(|(_, ctor, mc)| {
                !is_let
                    && match (ctor, mc) {
                        (Some(c), _) => ctor_class(c) == *class,
                        (None, Some((r, m))) => method_class(r, m).as_ref() == Some(class),
                        (None, None) => false,
                    }
            })
        };
        // 束縛し直す名前で、宣言が候補の形でないもの（`mut p = q` の後の `p = C(..)` など）は、今までどおり外れる（宣言の表に無い）
        for (name, class, key, is_let) in decls_of {
            if !rebinds_ok(name, &class, is_let) {
                continue;
            }
            let (class, key, is_let) = (&class, &key, &is_let);
            if s.decls.get(name) != Some(&1) || s.bad.contains(name) || !self.block_readable_class(class) {
                continue;
            }
            if *is_let && self.freeze_hook_classes.contains(class) {
                continue;
            }
            let fields_ok = s.uses.iter().filter(|(n, _, _)| n == name).all(|(_, attr, sub)| match sub {
                None => self.num_field_readable(class, attr),
                // `p.c.f`: `c` は子のインスタンスのスロット、`f` はその子のクラスのポインタから読める数のフィールド（3-10 の ⅵ）
                Some(f) => self.child_field_class(class, attr).is_some_and(|cc| self.num_field_readable(&cc, f)),
            });
            // 引数に渡すのは、`let` の変数を、同じクラスをポインタで受け取る仮引数へ渡すときだけ（呼ぶ先がローカルの名前なら外す）
            // `mut` の変数は、ポインタで受け取る `mut` 仮引数へ写さずに渡す（共有・3-10 の ⅶ）
            // 呼ぶ先は、trait の仮引数を具体化した変種を呼ぶ呼び出しならその変種（3-4 の ⅱ・同じ呼び出しを生成でも変種へ向ける）
            let args_ok = s.args.iter().filter(|(n, ..)| n == name).all(|(_, callee, i, addr)| {
                let sym = self.spec_callee_at(*addr).unwrap_or_else(|| callee.clone());
                *is_let != self.mut_addr_params.contains(&(sym.clone(), *i))
                    && !s.decls.contains_key(callee)
                    && self.addr_params.get(&sym).and_then(|v| v.get(*i)).is_some_and(|c| c.as_deref() == Some(class.as_str()))
            });
            // メソッドの引数は、レシーバのクラスが確かな呼び出しの、同じクラスをポインタで受け取る仮引数（同じ種類）へ渡すときだけ（3-10 の ⅻ）
            let margs_ok = s.margs.iter().filter(|(w, _, _, _)| w == name).all(|(_, recv, m, i)| {
                self.method_arg_class(recv, m, *i, params, &s).is_some_and(|(c, mutable)| c == *class && mutable != *is_let)
            });
            // `p.m(..)` は、レシーバをポインタのまま `_blk` へ渡せるメソッドだけ（3-10 の ⅷ）
            let calls_ok = s
                .calls
                .iter()
                .filter(|(n, _, _, _)| n == name)
                .all(|(_, m, k, leaves)| *leaves && self.blk_receiver_ok(class, m, *k, *is_let));
            // `p.c = C(..)` は `mut` の変数の、作りたての子をスロットへ移せる格納か、数のフィールドへの書き込み（3-10 の ⅸ）
            let stores_ok = s
                .stores
                .iter()
                .filter(|(n, _, _)| n == name)
                .all(|(_, c, ctor)| self.store_use_ok(class, c, ctor, &s.decls, !*is_let));
            let var_ok = s.var_stores.iter().filter(|(n, _, _)| n == name).all(|(_, c, _)| self.var_store_ok(class, c, !*is_let))
                // `let` の値を格納の右辺に使うなら外す: VM のコピーは凍ったフラグも写すが、ポインタで持つ `let` は凍らせていない（3-10 の ⅺ）
                && (!*is_let || !s.var_stores.iter().any(|(_, _, q)| q == name));
            let cur = self.current_class.clone();
            let mstores_ok = s.mstores.iter().filter(|(n, ..)| n == name).all(|(_, c, recv, m, k)| {
                // 数のフィールドへメソッドの結果を書く形（`p.x = v.dot(w)`）は今までどおり
                self.num_field_readable(class, c) || (!*is_let && self.method_store_ok(class, c, recv, m, *k, params, cur.as_deref(), &s))
            });
            // `p.f is T` は `f` がタグ付きのスロットのときだけ（3-27 の ⅱ）
            let tests_ok = s.tag_tests.iter().filter(|(n, _)| n == name).all(|(_, f)| self.tagged_test_ok(class, f));
            if fields_ok && args_ok && calls_ok && stores_ok && var_ok && margs_ok && mstores_ok && tests_ok {
                out.insert(name.clone(), (*key, *is_let));
                let mut cs: Vec<String> = Vec::new();
                for (_, c, _) in s.uses.iter().filter(|(n, _, sub)| n == name && sub.is_some()) {
                    if !cs.contains(c) {
                        cs.push(c.clone());
                    }
                }
                if !cs.is_empty() {
                    children.insert(name.clone(), cs);
                }
            }
        }
        (out, children)
    }

    /// 走査の格納 `p.c = recv.m(..)`（`p` のクラス `class`・引数 `k` 個）が、作りたての子を移せる格納か（3-10 の ⅻ）: `c` が子のスロットで、`recv` の
    /// クラスが確かで（`self` はメソッドのクラス `cls`・注釈の仮引数）、`m` が `c` のクラスを持っているポインタで返す。
    #[allow(clippy::too_many_arguments)]
    fn method_store_ok(&self, class: &str, c: &str, recv: &str, m: &str, k: usize, params: &[Param], cls: Option<&str>, s: &Scan) -> bool {
        let Some(cc) = self.child_field_class(class, c) else { return false };
        let rc = match recv {
            "self" => cls.map(str::to_string),
            r if s.not_rebound(r) => params.iter().find(|p| p.name == r).and_then(|p| p.type_ann.clone()),
            _ => None,
        };
        let Some(rc) = rc else { return false };
        let sym = super::method_symbol(&rc, m);
        self.child_store_ok_class(class, c, &cc)
            && self.direct_callee(&sym, k, true)
            && self.owned_ret_fns.get(&sym).is_some_and(|r| *r == cc)
    }

    /// メソッドの呼び出し `recv.m(.., 引数 i, ..)` の引数 `i` をポインタで受け取る仮引数の (クラス, `mut` か)（3-10 の ⅻ）。レシーバのクラスが確かな
    /// （`self`・本体で束縛し直さない注釈の仮引数）呼び出しで、`m` がハンドルを返し（数を返すメソッドは `_fast` などの別の経路）、その位置の
    /// 仮引数をポインタで受け取るときだけ。
    fn method_arg_class(&self, recv: &str, m: &str, i: usize, params: &[Param], s: &Scan) -> Option<(String, bool)> {
        let rc = match recv {
            "self" => self.current_class.clone()?,
            r if s.not_rebound(r) => params.iter().find(|p| p.name == r)?.type_ann.clone()?,
            _ => return None,
        };
        let sym = super::method_symbol(&rc, m);
        if self.fn_sigs.get(&sym).map(|sig| sig.ret) != Some(Ty::Handle) || !self.direct_callee(&sym, s.calls_nargs(recv, m)?, true) {
            return None;
        }
        let c = self.addr_params.get(&sym)?.get(i + 1)?.clone()?;
        Some((c, self.mut_addr_params.contains(&(sym, i + 1))))
    }

    /// (名前, 子のスロット) の子のポインタの領域（無ければ作る・入口で空）。
    pub(super) fn child_block_slot(&mut self, name: &str, c: &str) -> String {
        if let Some(slot) = self.child_block_slots.get(&(name.to_string(), c.to_string())) {
            return slot.clone();
        }
        let slot = format!("%_cb{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca ptr, align 8"));
        self.ea(&format!("store ptr null, ptr {slot}"));
        self.child_block_slots.insert((name.to_string(), c.to_string()), slot.clone());
        slot
    }

    /// `let` / `mut` の `name = expr` をポインタで持つ形で出す（当てはまらなければ値を評価して返し、呼ぶ側が今までどおり束縛する）。
    /// 当てはまるのは、`name` が [`Self::addr_local_cands`] にあり、生成をアリーナに積まずに作れたとき（`owned_built`）。
    /// ポインタで持ったなら `None`（束縛まで済んだ）。
    pub(super) fn gen_addr_local_decl(&mut self, name: &str, expr: &Expr) -> Option<(String, Ty)> {
        // カーソル（3-24 の ⅻ・`cursor_locals.rs`）
        if let Some(class) = self.cursor_cands.get(name).cloned().filter(|_| !self.typed_mode && !self.blk_mode) {
            return self.gen_cursor_decl(name, &class, expr);
        }
        let cand = self.addr_local_cands.get(name).copied().filter(|_| !self.typed_mode && !self.blk_mode);
        let Some((key, is_let)) = cand else { return Some(self.gen_expr(expr)) };
        self.owned_build_for.insert(key);
        let (v, vt) = self.gen_expr(expr);
        self.owned_build_for.remove(&key);
        let Some((blk, tmp)) = self.owned_built.remove(&v) else { return Some((v, vt)) };
        let class = self.built_blocks.get(&v).map(|(_, c)| c.clone()).expect("an owned result is a built instance");
        // 一時領域から名前の領域へ移す（足さない）。名前の領域はこの宣言が初めに入れる（順序の終わりで空にしてある）
        self.forget_owned_slot(&tmp);
        let al = self.new_owned_slot(name, super::owned::ObjTy::Instance(class.clone()));
        self.ec(&format!("store ptr {blk}, ptr {al}"));
        self.ec(&format!("store ptr null, ptr {tmp}"));
        // 変数には、高速パスなら 0、従来の経路ならそのハンドル（ポインタは null）
        let var = self.alloca_var(name, Ty::Handle);
        self.store_val(Ty::Handle, &v, &var);
        // 子のポインタの領域を空にする（ループの中の宣言は反復ごとに別のインスタンス・3-10 の ⅵ）
        for c in self.addr_local_children.get(name).cloned().unwrap_or_default() {
            let slot = self.child_block_slot(name, &c);
            self.ec(&format!("store ptr null, ptr {slot}"));
        }
        self.addr_locals.insert(name.to_string(), AddrLocal { al, var, class, is_let, cursor: None, nullable: false });
        None
    }

    /// ポインタで持つローカル `name` の束縛し直し `name = value`（3-17・`value` は候補の走査が認めた作りたての値の形）を出す。当てはまらなければ
    /// 何も出さずに `false`（呼ぶ側が今までどおり代入する）。
    ///
    /// 値を先に評価し（値が `name` を読んでもよい）、アリーナに積まずに作れたら、そのポインタを名前の領域へ移して前のポインタを手放す（変数は 0）。
    /// 従来の経路を通ったら（ポインタが null）、領域を空にして前のポインタを手放し、変数にそのハンドルを入れる。子のポインタの領域も空にする
    /// （別のインスタンス・3-10 の ⅵ）。
    pub(super) fn gen_addr_local_rebind(&mut self, name: &str, value: &Expr) -> bool {
        let Some(al) = self.addr_locals.get(name).cloned() else { return false };
        let Some(key) = ctor_call(value).map(|(_, k)| k).or_else(|| method_ctor_call(value).map(|(_, _, k)| k)) else { return false };
        self.owned_build_for.insert(key);
        let (v, vt) = self.gen_expr(value);
        self.owned_build_for.remove(&key);
        let new = match self.owned_built.remove(&v) {
            Some((blk, tmp)) => {
                debug_assert_eq!(
                    self.built_blocks.get(&v).map(|(_, c)| c.as_str()),
                    Some(al.class.as_str()),
                    "a rebinding builds the declared class"
                );
                self.forget_owned_slot(&tmp);
                self.ec(&format!("store ptr null, ptr {tmp}"));
                blk
            }
            // ポインタで作らなかった（呼ぶ先の形が変わった・生成の経路が当てはまらない）: ハンドルで持つ
            None => "null".to_string(),
        };
        let h = self.to_handle(&v, vt);
        let old = self.fresh_reg();
        self.ec(&format!("{old} = load ptr, ptr {}", al.al));
        self.ec(&format!("store ptr {new}, ptr {}", al.al));
        self.store_val(Ty::Handle, &h, &al.var);
        let obj = super::owned::ObjTy::Instance(al.class.clone());
        self.release(super::owned::Addr { reg: old, own: super::owned::Own::Owned, obj, nullable: true });
        for c in self.addr_local_children.get(name).cloned().unwrap_or_default() {
            let slot = self.child_block_slot(name, &c);
            self.ec(&format!("store ptr null, ptr {slot}"));
        }
        true
    }

    /// `class.attr` がポインタから読める数のフィールドか。
    pub(super) fn num_field_readable(&self, class: &str, attr: &str) -> bool {
        self.class_fields
            .get(class)
            .and_then(|m| m.get(attr))
            .is_some_and(|&t| matches!(t, Ty::Int | Ty::Float) && self.direct_read_plan(class, attr, t).is_some())
    }

    /// スロットを持つクラス `class` の子のインスタンスのスロット `attr` の宣言のクラス（親のブロックのスロットから子のポインタを読めるとき・3-10 の ⅵ）。
    ///
    /// 例: `class Body: mut pos: Vec3 ..` の `child_field_class("Body", "pos")` は `Some("Vec3")`
    pub(super) fn child_field_class(&self, class: &str, attr: &str) -> Option<String> {
        let sc = self.slot_classes.get(class)?;
        let idx = sc.fields.iter().position(|(n, _)| n == attr)?;
        let cc = sc.inst_types.get(idx)?.clone()?;
        (self.block_readable_class(&cc) && self.inst_slot_of(class, attr, &cc).is_some()).then_some(cc)
    }

    /// `e` が `p.c`（`p` はポインタで持つローカル・`c` は子のインスタンスのスロット）なら (表の値, `c`, 子のクラス)（3-10 の ⅵ）。
    pub(super) fn addr_local_child(&self, e: &Expr) -> Option<(AddrLocal, String, String)> {
        let Expr::Attr { object, attr, .. } = e else { return None };
        let al = self.addr_local_of(object)?;
        let cc = self.child_field_class(&al.class, attr)?;
        Some((al, attr.clone(), cc))
    }

    /// `p.c.attr`（`object` は `p.c`・[`Self::addr_local_child`]・`known_ty` は数）を、`p` のブロックのスロットから子のポインタを読んで読む（3-10 の ⅵ）。
    /// ポインタから読めない形なら何も出さずに `None`（呼ぶ側が従来の経路を使う。`p` の評価はハンドルにする）。
    pub(super) fn emit_addr_local_child_read(&mut self, object: &Expr, attr: &str, known_ty: Option<Ty>) -> Option<(String, Ty)> {
        let ty = known_ty.filter(|t| matches!(t, Ty::Int | Ty::Float))?;
        let (al, c, cc) = self.addr_local_child(object)?;
        self.direct_read_plan(&cc, attr, ty)?;
        let name = ident_name(attr_parent(object)?)?.to_string();
        let slot = self.child_block_slot(&name, &c);
        let (p, h) = self.load_addr_local(&al);
        self.emit_direct_read(&cc, BlockSrc::OwnedField { p: &p, real: &p, h: &h, attr: &c, pclass: &al.class, cache: Some(&slot) }, attr, ty)
    }

    /// `p.c.attr = v`（[`Self::emit_addr_local_child_read`] と同じ形・`v` は評価済み）をポインタへ書く。書けない形なら何も出さずに `false`。
    pub(super) fn emit_addr_local_child_write(&mut self, object: &Expr, attr: &str, v: &str, vt: Ty) -> bool {
        let Some((al, c, cc)) = self.addr_local_child(object) else { return false };
        if !matches!(vt, Ty::Int | Ty::Float) || self.direct_write_plan(&cc, attr, vt).is_none() {
            return false;
        }
        let Some(name) = attr_parent(object).and_then(ident_name).map(str::to_string) else { return false };
        let slot = self.child_block_slot(&name, &c);
        let (p, h) = self.load_addr_local(&al);
        self.emit_direct_write(&cc, BlockSrc::OwnedField { p: &p, real: &p, h: &h, attr: &c, pclass: &al.class, cache: Some(&slot) }, attr, v, vt)
    }

    /// `e` がポインタで持つローカルの名前なら、その表の値。
    pub(super) fn addr_local_of(&self, e: &Expr) -> Option<AddrLocal> {
        self.addr_locals.get(ident_name(e)?).cloned()
    }

    /// ポインタで持つローカルの (ポインタ, 変数のハンドル) を読むコードを出す（ポインタが null ならハンドルが値）。
    pub(super) fn load_addr_local(&mut self, al: &AddrLocal) -> (String, String) {
        let p = self.fresh_reg();
        self.ec(&format!("{p} = load ptr, ptr {}", al.al));
        let h = self.fresh_reg();
        self.ec(&format!("{h} = load i64, ptr {}", al.var));
        (p, h)
    }

    /// ポインタで持つローカルの値をハンドルにする（安全網: `p.f` のほかの形で読む所）。ポインタが null でなければアリーナへ積む。
    pub(super) fn addr_local_handle(&mut self, al: &AddrLocal) -> String {
        let (p, h) = self.load_addr_local(al);
        self.owned_inst_handle(&p, &h)
    }

    /// `x.attr`（`x` はポインタで持つローカル・`known_ty` は数）をポインタから読む。ポインタから読めない形なら何も出さずに `None`（呼ぶ側が
    /// `x` を評価して従来の経路を使う。`x` の評価はハンドルにする）。
    pub(super) fn emit_addr_local_read(&mut self, object: &Expr, attr: &str, known_ty: Option<Ty>) -> Option<(String, Ty)> {
        let al = self.addr_local_of(object)?;
        let ty = self.addr_local_field_ty(&al, attr, known_ty).filter(|t| matches!(t, Ty::Int | Ty::Float))?;
        self.direct_read_plan(&al.class, attr, ty)?;
        let (p, h) = self.load_addr_local(&al);
        self.emit_direct_read(&al.class, BlockSrc::Owned { p: &p, h: &h }, attr, ty)
    }

    /// ポインタで持つローカル `al` のフィールド `attr` の型: 注釈の型（`known`）、無ければ `al` のクラスの宣言の型（3-24 の ⅹⅹⅳ）。ポインタのブロックは
    /// 必ず `al.class` のインスタンス（作りたての値）なので、宣言の型で読んでよい。型検査がクラスの演算の結果（`let n = -v`）の型を
    /// 決めない（open_bugs.md の #8）ので、注釈が無くても読めるようにする。
    pub(super) fn addr_local_field_ty(&self, al: &AddrLocal, attr: &str, known: Option<Ty>) -> Option<Ty> {
        known.or_else(|| self.class_fields.get(&al.class)?.get(attr).copied())
    }

    /// ポインタで持つローカル `al` の `attr` をポインタから読み書きできるか（数のフィールド。書けるかは値の型で [`Self::emit_addr_local_write`] が
    /// 決める）。
    pub(super) fn addr_local_writable(&self, al: &AddrLocal, attr: &str) -> bool {
        self.class_fields
            .get(&al.class)
            .and_then(|m| m.get(attr))
            .is_some_and(|&t| matches!(t, Ty::Int | Ty::Float) && self.direct_read_plan(&al.class, attr, t).is_some())
    }

    /// `x.attr = v`（`x` はポインタで持つローカル・`v` は評価済み）をポインタへ書く。書けない形なら何も出さずに `false`。
    pub(super) fn emit_addr_local_write(&mut self, al: &AddrLocal, attr: &str, v: &str, vt: Ty) -> bool {
        if !matches!(vt, Ty::Int | Ty::Float) || self.direct_write_plan(&al.class, attr, vt).is_none() {
            return false;
        }
        let (p, h) = self.load_addr_local(al);
        self.emit_direct_write(&al.class, BlockSrc::Owned { p: &p, h: &h }, attr, v, vt)
    }

    /// 仮引数 `p`（本体 `body`）をポインタで受け取るなら、そのクラス（このファイルの先頭・3-10 の ⅲ）: `self` でない `let` の仮引数で、
    /// 注釈がブロックを読めるクラス（[`Self::block_readable_class`]）で `__copy__` / `__freeze__` を持たない（名前でない式の引数は `__copy__` で写すので見える・
    /// `gate/ffi/native_let_param_copy.ar`）、本体が `p.f` の読みでしか使わず（`param_field_uses`）、どの `f` もポインタから読める数のフィールド
    /// （[`Self::direct_read_plan`]）。
    ///
    /// 例: `fn use_p(let p: P) -> float: return p.x * p.y` の `p` は `Some("P")`
    /// `params` は関数の仮引数の配列、`cls` はメソッドのクラス（スロットへの格納の右辺のメソッドのレシーバのクラスを決める・3-10 の ⅻ）。
    pub(super) fn addr_param_class(&self, p: &Param, params: &[Param], body: &[Stmt], cls: Option<&str>) -> Option<String> {
        if p.name == "self" {
            return None;
        }
        if p.mutable {
            return self.mut_addr_param_class(p, params, body, cls);
        }
        let class = p
            .type_ann
            .as_deref()
            .filter(|c| self.block_readable_class(c) && !self.copy_hook_classes.contains(*c) && !self.freeze_hook_classes.contains(*c))?;
        if !super::param_prereadable(p, body) {
            return None;
        }
        // `p.f` の読みだけの本体。ほかの使い方（レシーバ `p.m(..)` など）があれば下の `param_paths_readable` で見る（3-4 の ⅱ: 以前は
        // ここで諦め、レシーバにしか使わない仮引数〔trait の仮引数を具体化した変種の `s.area()`〕をポインタで受け取らなかった）
        let ok = super::param_field_uses(body, &p.name).filter(|f| !f.is_empty()).is_some_and(|fields| {
            fields.iter().all(|f| {
                self.class_fields
                    .get(class)
                    .and_then(|m| m.get(f))
                    .is_some_and(|&t| matches!(t, Ty::Int | Ty::Float) && self.direct_read_plan(class, f, t).is_some())
            })
        });
        // 子の数のフィールド `p.c.f` も読む本体（3-10 の ⅵ）: 出現を経路ごとに見る（`param_field_uses` は `p.c` の `c` しか返さない）
        (ok || self.param_paths_readable(class, &p.name, body, false, params, cls)).then(|| class.to_string())
    }

    /// `mut` の仮引数 `p` をポインタで受け取るなら、そのクラス（3-10 の ⅶ）: 注釈がブロックを読めるクラスで `__copy__` を持たず、本体が `p.f` の読み書き・
    /// `p.c.f` の読み書きでしか使わない（[`Self::param_paths_readable`]・`f` はポインタから読める数のフィールド）。呼ぶ側と共有する（写さない）。
    ///
    /// 例: `fn bump(mut p: P, let d: float) -> None: p.x += d` の `p` は `Some("P")`
    fn mut_addr_param_class(&self, p: &Param, params: &[Param], body: &[Stmt], cls: Option<&str>) -> Option<String> {
        let class = p.type_ann.as_deref().filter(|c| self.block_readable_class(c) && !self.copy_hook_classes.contains(*c))?;
        let mut s = Scan::default();
        scan_stmts(body, false, &mut s);
        let used = s.uses.iter().any(|(n, _, _)| n == &p.name)
            || s.calls.iter().any(|(n, _, _, _)| n == &p.name)
            || s.stores.iter().any(|(n, _, _)| n == &p.name)
            || s.var_stores.iter().any(|(n, _, q)| n == &p.name || q == &p.name)
            || s.mstores.iter().any(|(n, ..)| n == &p.name);
        (used && self.param_paths_readable(class, &p.name, body, true, params, cls)).then(|| class.to_string())
    }

    /// 仮引数 `name`（クラス `class`）の本体の出現 `name.f` / `name.c.f` が、どれもポインタから読める数のフィールドか（3-10 の ⅵ）。
    fn param_paths_readable(&self, class: &str, name: &str, body: &[Stmt], mutable: bool, params: &[Param], cls: Option<&str>) -> bool {
        let mut s = Scan::default();
        scan_stmts(body, false, &mut s);
        // 本体の中で同じ名前を束縛しない（`for p in ..`・入れ子の関数の仮引数など）
        !s.decls.contains_key(name)
            && !s.bad.contains(name)
            && !s.args.iter().any(|(n, ..)| n == name)
            // メソッドの引数に使う仮引数は今までどおり（レシーバのクラスを決めるのに仮引数の配列が要る）
            && !s.margs.iter().any(|(w, _, _, _)| w == name)
            && s.uses.iter().filter(|(n, _, _)| n == name).all(|(_, attr, sub)| match sub {
                None => self.num_field_readable(class, attr),
                Some(f) => self.child_field_class(class, attr).is_some_and(|cc| self.num_field_readable(&cc, f)),
            })
            && s.calls.iter().filter(|(n, _, _, _)| n == name).all(|(_, m, k, leaves)| *leaves && self.blk_receiver_ok(class, m, *k, !mutable))
            && s.stores.iter().filter(|(n, _, _)| n == name).all(|(_, c, ctor)| self.store_use_ok(class, c, ctor, &s.decls, mutable))
            && s.var_stores.iter().filter(|(n, _, _)| n == name).all(|(_, c, _)| self.var_store_ok(class, c, mutable))
            && s.mstores.iter().filter(|(n, ..)| n == name).all(|(_, c, recv, m, k)| {
                self.num_field_readable(class, c) || (mutable && self.method_store_ok(class, c, recv, m, *k, params, cls, &s))
            })
            && (mutable || !s.var_stores.iter().any(|(_, _, q)| q == name))
    }

    /// `class` のレシーバ `x.method(..)`（引数 `nargs` 個）を、レシーバのポインタのまま `@X_blk` へ渡せるか（3-10 の ⅷ）: ポインタで呼ぶ変種を
    /// 持ち（この反復の `blk_ok`）、レシーバの受け方がそのクラスのポインタか平たい読み（`let` のレシーバは `mut self` のメソッドを呼べない）、
    /// ほかの仮引数が数だけ。
    ///
    /// 例: `class V: fn dot(let self, let k: float) -> float` の `blk_receiver_ok("V", "dot", 1, true)` は（`_blk` があれば）真
    pub(super) fn blk_receiver_ok(&self, class: &str, method: &str, nargs: usize, is_let: bool) -> bool {
        let sym = super::method_symbol(class, method);
        let Some(sig) = self.blk_sigs.get(&sym).filter(|_| self.blk_ok.contains(&sym)) else { return false };
        if sig.params.len() != nargs + 1 || !sig.params[1..].iter().all(|p| matches!(p, BlkOp::Num(_))) {
            return false;
        }
        match &sig.params[0] {
            BlkOp::Ptr(c) => !is_let && c == class,
            BlkOp::Ref(c) => c == class,
            BlkOp::Flat(c) => {
                c == class
                    && self
                        .class_fields_ord
                        .get(c)
                        .is_some_and(|fs| fs.iter().all(|(f, t)| self.direct_read_plan(c, f, *t).is_some()))
            }
            BlkOp::Num(_) => false,
        }
    }

    /// 本体が `name.c.f` の形かレシーバ `name.m(..)` で仮引数 `name` を使うか（入口でブロックを取って [`Self::addr_param_blocks`] に覚えるか・
    /// 3-10 の ⅵ・ⅷ）。
    pub(super) fn param_has_child_uses(name: &str, body: &[Stmt]) -> bool {
        let mut s = Scan::default();
        scan_stmts(body, false, &mut s);
        s.uses.iter().any(|(n, _, sub)| n == name && sub.is_some())
            || s.calls.iter().any(|(n, _, _, _)| n == name)
            || s.stores.iter().any(|(n, _, _)| n == name)
            || s.var_stores.iter().any(|(n, _, q)| n == name || q == name)
    }

    /// `e` がポインタで持つローカルか、ブロックを覚えたポインタで受け取る仮引数の名前なら、(高速パスのブロック〔従来の経路で作った・エラーが積まれた後なら空〕,
    /// ハンドルを作る本当のブロック, ハンドル) を読むコードを出す（3-10 の ⅷ: `_blk` へレシーバをポインタのまま渡す。外れたときの経路は
    /// `owned_inst_handle(本当のブロック, ハンドル)` でハンドルにする）。
    pub(super) fn owned_receiver_block(&mut self, e: &Expr) -> Option<(String, String, String)> {
        if let Some(al) = self.addr_local_of(e) {
            let (p, h) = self.load_addr_local(&al);
            return Some((p.clone(), p, h));
        }
        let name = ident_name(e)?;
        self.addr_param_src(name)
    }

    /// `e` が `p.c`（`p` はブロックを覚えたポインタで受け取る仮引数・`c` は子のインスタンスのスロット）なら (`p` の名前, `p` のクラス, `c`, 子のクラス)。
    fn addr_param_child(&self, e: &Expr) -> Option<(String, String, String, String)> {
        let Expr::Attr { object, attr, .. } = e else { return None };
        let name = ident_name(object)?;
        let class = self.addr_param_blocks.get(name)?.2.clone();
        let cc = self.child_field_class(&class, attr)?;
        Some((name.to_string(), class, attr.clone(), cc))
    }

    /// ポインタで受け取る仮引数 `name` の (高速パスのポインタ, 本当のブロック, ハンドル) を出す（[`BlockSrc::Gated`]）。`mut` の仮引数（3-10 の ⅶ）は、
    /// 変数のブロックの領域（`%_ip_p`・入口でブロックを入れる）から読む。`let` の仮引数は入口のブロックのまま。
    pub(super) fn addr_param_src(&mut self, name: &str) -> Option<(String, String, String)> {
        let (blk, h, class) = self.addr_param_blocks.get(name)?.clone();
        if !self.mut_param_blocks.contains(name) {
            return Some((blk.clone(), blk, h));
        }
        let ip = match self.ip_vars.get(&var_reg(name)) {
            Some((ip, c)) if *c == class => ip.clone(),
            _ => return Some(("null".to_string(), blk, h)),
        };
        let g = self.fresh_reg();
        self.ec(&format!("{g} = load ptr, ptr {ip}"));
        Some((g, blk, h))
    }

    /// `mut` の仮引数 `name` の子 `c`（クラス `cc`）のポインタを覚える領域（入れ子のレシーバの領域 `ap_vars`・3-10 の ⅶ）。ほかの呼び出しの
    /// 後で捨てる（呼び出しが親のフィールドを差し替えうる）。同じ（変数, スロット）を別のクラスとして覚えていれば `None`（覚えない）。
    pub(super) fn mut_param_child_slot(&mut self, name: &str, c: &str, cc: &str) -> Option<String> {
        let key = (var_reg(name), c.to_string());
        if let Some((slot, k)) = self.ap_vars.get(&key) {
            return (k == cc).then(|| slot.clone());
        }
        let slot = format!("%_ap{}", self.reg);
        self.reg += 1;
        self.ea(&format!("{slot} = alloca ptr, align 8"));
        self.ea(&format!("store ptr null, ptr {slot}"));
        self.ap_vars.insert(key, (slot.clone(), cc.to_string()));
        Some(slot)
    }

    /// `p.c.attr`（`p` はポインタで受け取る仮引数・[`Self::addr_param_child`]）を、入口で得た `p` のブロックのスロットから子のポインタを読んで読む（3-10 の ⅵ）。
    pub(super) fn emit_addr_param_child_read(&mut self, object: &Expr, attr: &str, known_ty: Option<Ty>) -> Option<(String, Ty)> {
        let ty = known_ty.filter(|t| matches!(t, Ty::Int | Ty::Float))?;
        let (name, class, c, cc) = self.addr_param_child(object)?;
        self.direct_read_plan(&cc, attr, ty)?;
        // `let` の仮引数は束縛し直さず子も差し替わらない: 入口で空の領域に一度だけ読む。`mut` の仮引数は呼び出しが子を差し替え
        // うるので、ほかの呼び出しの後で捨てる領域（3-10 の ⅶ）
        let slot = match self.mut_param_blocks.contains(&name) {
            false => Some(self.child_block_slot(&name, &c)),
            true => self.mut_param_child_slot(&name, &c, &cc),
        };
        let (p, real, h) = self.addr_param_src(&name)?;
        let src = BlockSrc::OwnedField { p: &p, real: &real, h: &h, attr: &c, pclass: &class, cache: slot.as_deref() };
        self.emit_direct_read(&cc, src, attr, ty)
    }

    /// `p.c.attr = v`（`p` はポインタで受け取る `mut` 仮引数・`v` は評価済み）をポインタへ書く（3-10 の ⅶ）。書けない形なら何も出さずに `false`。
    pub(super) fn emit_addr_param_child_write(&mut self, object: &Expr, attr: &str, v: &str, vt: Ty) -> bool {
        let Some((name, class, c, cc)) = self.addr_param_child(object) else { return false };
        if !matches!(vt, Ty::Int | Ty::Float) || self.direct_write_plan(&cc, attr, vt).is_none() {
            return false;
        }
        let slot = self.mut_param_child_slot(&name, &c, &cc);
        let Some((p, real, h)) = self.addr_param_src(&name) else { return false };
        let src = BlockSrc::OwnedField { p: &p, real: &real, h: &h, attr: &c, pclass: &class, cache: slot.as_deref() };
        self.emit_direct_write(&cc, src, attr, v, vt)
    }

    /// `p.c` がポインタで受け取る仮引数の子（[`Self::addr_param_child`]）なら、子のクラス（書き込みの経路の判定）。
    pub(super) fn addr_param_child_class(&self, object: &Expr) -> Option<String> {
        self.addr_param_child(object).map(|(_, _, _, cc)| cc)
    }

    /// `p.c`（[`Self::addr_param_child`]）のハンドル（書けない値を従来の経路で書くため）。
    pub(super) fn addr_param_child_handle(&mut self, object: &Expr) -> Option<String> {
        let (name, _, c, _) = self.addr_param_child(object)?;
        let h = self.addr_param_handle(&name)?;
        Some(self.emit_attr_read(&h, &c, None).0)
    }

    /// `p.attr`（`p` はポインタで受け取る `mut` 仮引数・`known_ty` は数）を入口で得たブロックから読む（3-10 の ⅶ）。`let` の仮引数は入口で先読み
    /// するのでここへ来ない。当てはまらなければ何も出さずに `None`。
    pub(super) fn emit_addr_param_read(&mut self, object: &Expr, attr: &str, known_ty: Option<Ty>) -> Option<(String, Ty)> {
        let ty = known_ty.filter(|t| matches!(t, Ty::Int | Ty::Float))?;
        let class = self.mut_addr_param_of(object)?;
        self.direct_read_plan(&class, attr, ty)?;
        let name = ident_name(object)?;
        let (p, real, h) = self.addr_param_src(name)?;
        self.emit_direct_read(&class, BlockSrc::Gated { p: &p, real: &real, h: &h }, attr, ty)
    }

    /// `p` がポインタで受け取る `mut` 仮引数なら、そのクラス（読み書きの経路の判定）。
    pub(super) fn mut_addr_param_of(&self, object: &Expr) -> Option<String> {
        let name = ident_name(object)?;
        self.mut_param_blocks.contains(name).then(|| self.addr_param_blocks.get(name).map(|e| e.2.clone())).flatten()
    }

    /// `p.attr = v`（`p` はポインタで受け取る `mut` 仮引数・`v` は評価済み）をブロックへ書く（3-10 の ⅶ）。書けない形なら何も出さずに `false`。
    pub(super) fn emit_addr_param_write(&mut self, object: &Expr, attr: &str, v: &str, vt: Ty) -> bool {
        let Some(class) = self.mut_addr_param_of(object) else { return false };
        if !matches!(vt, Ty::Int | Ty::Float) || self.direct_write_plan(&class, attr, vt).is_none() {
            return false;
        }
        let Some(name) = ident_name(object) else { return false };
        let Some((p, real, h)) = self.addr_param_src(name) else { return false };
        self.emit_direct_write(&class, BlockSrc::Gated { p: &p, real: &real, h: &h }, attr, v, vt)
    }

    /// ポインタで受け取る仮引数 `name` を `p.c.f` のほかの形で読む所（安全網）: 入口で得たブロックからハンドルを作る（ブロックが空ならそのハンドル）。
    pub(super) fn addr_param_handle(&mut self, name: &str) -> Option<String> {
        let (blk, h, _) = self.addr_param_blocks.get(name)?.clone();
        Some(self.owned_inst_handle(&blk, &h))
    }

    /// ポインタで受け取る仮引数 `%_h{i}`（クラス `class`）の入口のブロック: 呼ぶ側が渡したポインタ `pin` が空でなければそれ、空なら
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

    /// 自由関数 `name` の直接呼び出しの引数を評価する（3-10 の ⅲ）。戻り値は (引数の値, ポインタで受け取る仮引数へ渡すポインタ〔引数ごと・
    /// 無ければ `None`〕, 呼んだ後で放す一時領域)。ポインタで受け取る仮引数への引数が、そのクラスの生成ならアリーナに積まずに作り
    /// （作れたらポインタとその一時領域）、`let` のポインタで持つローカルなら領域のポインタと変数のハンドル（評価しない）。
    #[allow(clippy::type_complexity)]
    pub(super) fn gen_module_fn_args(
        &mut self,
        name: &str,
        args: &[CallArg],
    ) -> (Vec<(String, Ty)>, Vec<Option<String>>, Vec<String>) {
        self.gen_addr_call_args(name, args, 0)
    }

    /// [`Self::gen_module_fn_args`] の本体。`offset` は引数の位置から仮引数の位置へのずれ（メソッドは `self` の分の 1・3-10 の ⅻ）。
    /// 返すポインタの配列は引数の位置ごと。
    #[allow(clippy::type_complexity)]
    pub(super) fn gen_addr_call_args(
        &mut self,
        name: &str,
        args: &[CallArg],
        offset: usize,
    ) -> (Vec<(String, Ty)>, Vec<Option<String>>, Vec<String>) {
        let classes = match (self.typed_mode || self.blk_mode, self.addr_params.get(name)) {
            (false, Some(v)) => v.clone(),
            _ => Vec::new(),
        };
        let (mut vals, mut blocks, mut temps) = (Vec::new(), Vec::new(), Vec::new());
        for (i, a) in args.iter().enumerate() {
            let class = classes.get(i + offset).cloned().flatten();
            let e = a.expr();
            // 呼ぶ側が後で埋める引数（タグで分ける呼び出しのタグ付きのローカル・3-27 の ⅸ）
            if self.deferred_arg != 0 && e as *const Expr as usize == self.deferred_arg {
                vals.push(("0".to_string(), Ty::Handle));
                blocks.push(None);
                continue;
            }
            // ポインタで持つ `str` のローカル・仮引数を、ポインタで受け取る `str` の仮引数へ（3-13 の ⅱ）: 領域のポインタとハンドル 0
            if classes.get(i + offset).cloned().flatten().as_deref() == Some("str") && matches!(a, CallArg::Positional(_)) {
                if let Some(slot) = self.str_slot_of(e) {
                    vals.push(("0".to_string(), Ty::Handle));
                    blocks.push(Some(slot));
                    continue;
                }
            }
            // ポインタで持つ数の `list` を、ポインタで受け取る `mut` の `list` の仮引数へ（共有・3-11 の ⅲ）: ブロックのポインタと、ローカルならハンドル 0・仮引数なら
            // そのハンドル
            if let Some(l) = self.addr_list_of(e) {
                if self.list_param_at(name, i + offset) == Some((l.elem, l.obj.clone())) && matches!(a, CallArg::Positional(_)) {
                    let b = self.fresh_reg();
                    self.ec(&format!("{b} = load ptr, ptr {}", l.al));
                    let h = match &l.param {
                        Some(var) => {
                            let h = self.fresh_reg();
                            self.ec(&format!("{h} = load i64, ptr {var}"));
                            h
                        }
                        None => "0".to_string(),
                    };
                    vals.push((h, Ty::Handle));
                    blocks.push(Some(b));
                    continue;
                }
            }
            if let (Some(c), Some(al)) = (&class, self.addr_local_of(e)) {
                // `let` の変数は `let` の仮引数へ、`mut` の変数は `mut` の仮引数へ（共有・3-10 の ⅶ）
                let same_kind = al.is_let != self.mut_addr_params.contains(&(name.to_string(), i + offset));
                if same_kind && &al.class == c && matches!(a, CallArg::Positional(_)) {
                    let (p, h) = self.load_addr_local(&al);
                    vals.push((h, Ty::Handle));
                    blocks.push(Some(p));
                    continue;
                }
            }
            // そのクラスの生成か、そのクラスを持っているポインタで返す関数・メソッドの呼び出し（3-10 の ⅳ・ⅻ）
            let key = match &class {
                Some(c) => self.owned_call_of(e).filter(|(made, _)| made == c).map(|(_, k)| k),
                None => None,
            };
            if let Some(k) = key {
                self.owned_build_for.insert(k);
            }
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

    /// 自由関数 `name` を直接呼ぶ（[`Self::gen_module_fn_args`] で評価し、[`Self::emit_module_fn_call_with`] で呼び、一時領域を放す）。
    pub(super) fn gen_module_fn_call(&mut self, name: &str, args: &[CallArg]) -> (String, Ty) {
        let passed = self.passed_mut_locals(args);
        let (vals, blocks, temps) = self.gen_module_fn_args(name, args);
        let r = self.emit_module_fn_call_with(name, args, &vals, &blocks, None);
        for t in temps {
            self.release_temp_owned(&t);
        }
        self.forget_passed_children(&passed);
        r
    }

    /// 戻り値を持っているポインタで返す自由関数 `name`（クラス `class`）を `@{name}_own` で呼ぶ（3-10 の ⅳ・フラグを付けた呼び出し）。結果は生成と
    /// 同じ形（`owned_built`）で、フラグを付けた側が受け取る。引数の一時領域は呼んだ後で放す（結果の領域は別）。
    pub(super) fn gen_module_fn_call_owned(&mut self, name: &str, args: &[CallArg], class: &str) -> (String, Ty) {
        let passed = self.passed_mut_locals(args);
        let (vals, blocks, temps) = self.gen_module_fn_args(name, args);
        let r = self.emit_module_fn_call_with(name, args, &vals, &blocks, Some(class));
        for t in temps {
            self.release_temp_owned(&t);
        }
        self.forget_passed_children(&passed);
        r
    }
}
