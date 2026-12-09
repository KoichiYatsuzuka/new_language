// llvm_codegen/spec.rs — trait / protocol の仮引数の具体化（object_memory_plan.md 3-4 の ⅰ・D-6・D-10）。
//
// 自由関数の `let` 仮引数の注釈がこのモジュールの trait / protocol のとき、モジュールの中の呼び出しのうち、その位置の引数の静的な型が
// このモジュールのクラスと分かるものについて、仮引数の注釈をそのクラスに書き換えた内部の関数 `{シンボル}$as.{クラス}`（仮引数が
// 複数なら `$as.C1.C2`）を作り、その呼び出しから直接呼ぶ。本体は元の関数と同じ（AST を共有する）で、仮引数の注釈だけが違うので、
// 具象のクラスの仮引数の道（番地で受け取る仮引数・`param_classes` によるガードなしの直接読み・メソッドの直接呼び出し）がそのまま効く。
//
// - 変種は `.arc` の公開の表に載らず（`internal`）、VM との境界の入口（`_tl`）も作らない。VM から呼ばれるのは元の関数（今までどおり
//   コンパイルした、ハンドルで受け取る形）
// - 具体化は関数ごとに 16 個まで（D-10）。超えた分の呼び出しは元の関数を呼ぶ
// - 引数の型は型検査の静的な型だけで決める（D-6: 型は静的に決まる。クラスは trait しか継承できないので、静的な型がクラスなら実行時の値は
//   そのクラスのインスタンス）。`Any`・trait・Union・ほかのモジュールのクラス・`new_type` は具体化しない
// - 実行時に関数の名前で引くもの（`let` の仮引数の写しを省けるか・`GenCtx::callee_fn_name`）は元の名前で引く
// - `mut` の仮引数は、本体（入れ子の関数・`async` の本体を含む）が名前を束縛し直さないものだけ具体化する（3-4 の ⅳ）。中身を書き換えても
//   クラスは変わらない
// - 変種の本体が具体化した仮引数をそのまま渡す呼び出し（`g(s)`）は、変種のシンボルで引く表に、仮引数のクラスで具体化した変種を載せる
//   （3-4 の ⅳ・変種から作った変種もさらに歩く）

use std::collections::{HashMap, HashSet};

use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::{AstAnnotations, InferredType};

use super::{annotatable_node_id, ident_name, len_variant, lift, EligibleFn};

/// 具体化した変種のシンボルの印（`total$as.Square`）。クラスの名前は識別子なので `.` を含まず、`$len` の変種の接尾辞とも重ならない。
pub(super) const SPEC_MARK: &str = "$as.";

/// 関数ごとの具体化の上限（D-10）。
const MAX_SPECS: usize = 16;

/// `sym` が具体化した変種のシンボルか。
pub(super) fn is_spec_variant(sym: &str) -> bool {
    sym.contains(SPEC_MARK)
}

/// 具体化した変種のシンボルから元の関数のシンボルを取り出す（変種でなければそのまま）。
///
/// 例: `base_symbol("total$as.Square")` は `"total"`
pub(super) fn base_symbol(sym: &str) -> &str {
    sym.split_once(SPEC_MARK).map_or(sym, |(b, _)| b)
}

/// 具体化の計画（[`plan`] の結果）。
///
/// - `variants`: 作る変種 (元の関数の `eligible` の添字, 変種のシンボル, 注釈を書き換えた仮引数)
/// - `calls`: (呼ぶ関数のシンボル, 呼び出しの `func` の式の番地) → 呼ぶ変種のシンボル。呼ぶ関数が変種なら、元の関数のシンボルの行は
///   本体の引数の静的な型で決めたもの、変種のシンボルの行は具体化した仮引数を渡す呼び出し（先に変種のシンボルで引く・
///   `GenCtx::spec_callee_at`）
#[derive(Default)]
pub(super) struct SpecPlan {
    pub(super) variants: Vec<(usize, String, Vec<Param>)>,
    pub(super) calls: HashMap<(String, usize), String>,
}

impl SpecPlan {
    /// 変種を [`EligibleFn`] にする（`eligible` の後ろに足す）。本体・戻り値の注釈は元の関数のもの。
    pub(super) fn eligible_fns<'a>(&'a self, eligible: &[EligibleFn<'a>]) -> Vec<EligibleFn<'a>> {
        self.variants
            .iter()
            .map(|(i, sym, params)| {
                let base = &eligible[*i];
                EligibleFn {
                    symbol: sym.clone(),
                    orig_name: base.orig_name,
                    class_name: None,
                    params,
                    return_type: base.return_type,
                    body: base.body,
                    is_gen: false,
                    internal: true,
                }
            })
            .collect()
    }
}

/// 具体化する関数 1 つ: `eligible` の添字と、具体化する仮引数の位置。
struct Callee {
    index: usize,
    positions: Vec<usize>,
    n_params: usize,
}

/// `eligible` の関数を具体化する計画を立てる。
///
/// 具体化する関数（呼ばれる側）: 自由関数（`gen`・持ち上げた入れ子の関数・`$len` の変種・入れ子の `fn` を持ち上げた関数は除く）で、
/// 既定値・可変長を持たず、仮引数のどれかの注釈が、このモジュールの最上位で 1 回だけ宣言した型引数なしの trait / protocol のもの
/// （`let` の仮引数と、本体が束縛し直さない `mut` の仮引数）。
/// 呼び出し: `eligible` のどれかの本体（同じフレーム）の `f(a, b, ..)`（位置引数だけ・数が仮引数と同じ）で、具体化する位置の引数が
/// どれも静的な型がこのモジュールの最上位で 1 回だけ宣言した型引数なしのクラスのもの（変種の本体では、具体化した仮引数の名前はその
/// クラス）。呼び出しを見つけた順に組を並べ、16 個まで。
///
/// 例: `fn loop(let s: Shape, let n: int)` を `loop(sq, 3)`（`sq: Square`）と呼ぶなら、変種 `loop$as.Square`（`let s: Square`）を作り、
/// その呼び出しは `loop$as.Square` を呼ぶ
pub(super) fn plan(
    eligible: &[EligibleFn],
    stmts: &[Stmt],
    annotations: &AstAnnotations,
    lifted_calls: &lift::LiftedCalls,
) -> SpecPlan {
    let mut count: HashMap<String, usize> = HashMap::new();
    for s in stmts {
        crate::decl_names::each_declared_name(s, &mut |n, _, _| *count.entry(n.to_string()).or_default() += 1);
    }
    let once = |n: &str| count.get(n) == Some(&1);
    let mut abstracts: HashSet<&str> = HashSet::new();
    let mut classes: HashSet<&str> = HashSet::new();
    for s in stmts {
        match s {
            Stmt::TraitDef { name, template_params, .. } | Stmt::ProtocolDef { name, template_params, .. }
                if template_params.is_empty() && once(name) =>
            {
                abstracts.insert(name);
            }
            Stmt::ClassDef { name, template_params, .. } if template_params.is_empty() && once(name) => {
                classes.insert(name);
            }
            _ => {}
        }
    }
    if abstracts.is_empty() || classes.is_empty() {
        return SpecPlan::default();
    }

    let mut callees: HashMap<&str, Callee> = HashMap::new();
    for (index, f) in eligible.iter().enumerate() {
        if f.is_gen
            || f.internal
            || f.class_name.is_some()
            || len_variant::is_len_variant(&f.symbol)
            || lifted_calls.contains_key(&f.symbol)
            || f.params.iter().any(|p| p.default.is_some() || p.variadic)
        {
            continue;
        }
        let positions: Vec<usize> = f
            .params
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.type_ann.as_deref().is_some_and(|a| abstracts.contains(a.trim())) && (!p.mutable || !rebinds(f.body, &p.name))
            })
            .map(|(i, _)| i)
            .collect();
        if !positions.is_empty() {
            callees.insert(f.orig_name, Callee { index, positions, n_params: f.params.len() });
        }
    }
    if callees.is_empty() {
        return SpecPlan::default();
    }

    // 元の関数の本体の呼び出し: (呼ぶ関数のシンボル, `func` の式の番地, 呼ばれる関数, 具体化する位置の引数のクラス)（見つけた順）
    let no_params = HashMap::new();
    let mut sites: Vec<(String, usize, usize, Vec<String>)> = Vec::new();
    for caller in eligible {
        sites.extend(sites_in(caller.symbol.clone(), caller.body, &no_params, &callees, &classes, annotations));
    }

    let mut plan = SpecPlan::default();
    // 関数ごとに見つけた組（順）
    let mut combos: HashMap<usize, Vec<Vec<String>>> = HashMap::new();
    // 作った変種の本体をさらに歩く（具体化した仮引数を渡す呼び出し）。変種は関数ごとに 16 個までなので終わる
    let mut walked = 0;
    loop {
        for (caller, addr, index, combo) in std::mem::take(&mut sites) {
            let found = combos.entry(index).or_default();
            if !found.contains(&combo) {
                if found.len() >= MAX_SPECS {
                    continue;
                }
                found.push(combo.clone());
                let base = &eligible[index];
                let mut params = base.params.to_vec();
                let positions = &callees[base.orig_name].positions;
                for (&i, c) in positions.iter().zip(&combo) {
                    params[i].type_ann = Some(c.clone());
                }
                plan.variants.push((index, spec_symbol(&base.symbol, &combo), params));
            }
            plan.calls.insert((caller, addr), spec_symbol(&eligible[index].symbol, &combo));
        }
        if walked == plan.variants.len() {
            break;
        }
        for (index, sym, params) in &plan.variants[walked..] {
            let known: HashMap<&str, String> = callees[eligible[*index].orig_name]
                .positions
                .iter()
                .filter_map(|&i| Some((params[i].name.as_str(), params[i].type_ann.clone()?)))
                .collect();
            sites.extend(sites_in(sym.clone(), eligible[*index].body, &known, &callees, &classes, annotations));
        }
        walked = plan.variants.len();
    }
    plan
}

/// `body`（シンボル `caller` の関数の本体）の中の、具体化する関数の呼び出しのうち、具体化する位置の引数のクラスがどれも分かるもの。
/// 引数のクラスは、`known`（変種の具体化した仮引数の名前 → クラス）の名前ならそのクラス、ほかは静的な型がこのモジュールのクラスのもの。
/// `known` が空でなければ、`known` の名前を 1 つも渡さない呼び出しは返さない（元の関数の本体の行と同じになるため）。
fn sites_in(
    caller: String,
    body: &[Stmt],
    known: &HashMap<&str, String>,
    callees: &HashMap<&str, Callee>,
    classes: &HashSet<&str>,
    annotations: &AstAnnotations,
) -> Vec<(String, usize, usize, Vec<String>)> {
    let mut out = Vec::new();
    calls_in(body, &mut |func, args| {
        let Some(callee) = ident_name(func).and_then(|n| callees.get(n)) else { return };
        if args.len() != callee.n_params || !args.iter().all(|a| matches!(a, CallArg::Positional(_))) {
            return;
        }
        let mut uses_known = false;
        let combo: Option<Vec<String>> = callee
            .positions
            .iter()
            .map(|&i| {
                let arg = args[i].expr();
                if let Some(c) = ident_name(arg).and_then(|n| known.get(n)) {
                    uses_known = true;
                    return Some(c.clone());
                }
                match annotatable_node_id(arg).filter(|n| *n != 0).and_then(|n| annotations.resolved_type(n)) {
                    Some(InferredType::NamedInstance(c)) if classes.contains(c.as_str()) => Some(c.clone()),
                    _ => None,
                }
            })
            .collect();
        if let Some(combo) = combo.filter(|_| known.is_empty() || uses_known) {
            out.push((caller.clone(), func as *const Expr as usize, callee.index, combo));
        }
    });
    out
}

/// `body`（入れ子の関数・`gen`・`async` の本体と式の中のブロックを含む）が名前 `name` を束縛し直しうるか（`name = ..`・`name += ..`・
/// `freeze name`・`mng <- async` の左辺）。入れ子の関数は `mut` の外側の変数を書き換えられるので、別フレームも歩く。
///
/// 例: `fn grow(mut s: Shape): s = Circle(1.0)` は `rebinds(body, "s")` が真
fn rebinds(body: &[Stmt], name: &str) -> bool {
    let mut found = false;
    rebinds_in(body, name, &mut found);
    found
}

/// [`rebinds`] の本体（見つけたら `found` を立てる）。
fn rebinds_in(stmts: &[Stmt], name: &str, found: &mut bool) {
    for s in stmts {
        crate::stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::TargetName(n) => *found |= n == name,
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => rebinds_in_expr(e, name, found),
            StmtPart::Control(body)
            | StmtPart::FnBody { body, .. }
            | StmtPart::GenBody(body)
            | StmtPart::AsyncBody(body)
            | StmtPart::TypeBody(body)
            | StmtPart::ProtocolBody(body)
            | StmtPart::ModuleBody(body) => rebinds_in(body, name, found),
            // 新しい名前の束縛（外側の名前と同じ名前は静的な誤り）
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) => {}
        });
    }
}

/// [`rebinds_in`] の式の版。
fn rebinds_in_expr(e: &Expr, name: &str, found: &mut bool) {
    crate::expr_walk::each_subpart(e, &mut |p| match p {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => rebinds_in_expr(x, name, found),
        SubPart::Body(body) => rebinds_in(body, name, found),
        SubPart::ForTarget(_) => {}
    });
}

/// 変種のシンボル（`total$as.Square` / `pair$as.Square.Circle`）。
fn spec_symbol(base: &str, combo: &[String]) -> String {
    format!("{base}{SPEC_MARK}{}", combo.join("."))
}

/// `stmts` の中（同じフレームの制御の本体と式の中のブロック）の、名前を呼ぶ呼び出し `f(..)` ごとに `out(func, 引数)` を呼ぶ。
fn calls_in(stmts: &[Stmt], out: &mut dyn FnMut(&Expr, &[CallArg])) {
    for s in stmts {
        crate::stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => calls_in_expr(e, out),
            StmtPart::Control(body) => calls_in(body, out),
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

/// [`calls_in`] の式の版。
fn calls_in_expr(e: &Expr, out: &mut dyn FnMut(&Expr, &[CallArg])) {
    if let Expr::Call { func, args, .. } = e {
        if ident_name(func).is_some() {
            out(func, args);
        }
    }
    crate::expr_walk::each_subpart(e, &mut |p| match p {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => calls_in_expr(x, out),
        SubPart::Body(body) => calls_in(body, out),
        SubPart::ForTarget(_) => {}
    });
}
