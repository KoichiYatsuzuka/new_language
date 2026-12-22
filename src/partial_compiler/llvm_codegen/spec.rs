// llvm_codegen/spec.rs — trait / protocol の仮引数の具体化（object_memory_plan.md 3-4 の ⅰ・D-6・D-10）。
//
// 自由関数の `let` 仮引数の注釈がこのモジュールの trait / protocol のとき、モジュールの中の呼び出しのうち、その位置の引数の静的な型が
// このモジュールのクラスと分かるものについて、仮引数の注釈をそのクラスに書き換えた内部の関数 `{シンボル}$as.{クラス}`（仮引数が
// 複数なら `$as.C1.C2`）を作り、その呼び出しから直接呼ぶ。本体は元の関数と同じ（AST を共有する）で、仮引数の注釈だけが違うので、
// 具象のクラスの仮引数の経路（ポインタで受け取る仮引数・`param_classes` によるガードなしの直接読み・メソッドの直接呼び出し）がそのまま効く。
//
// - 変種は `.arc` の公開の表に載らず（`internal`）、VM との境界の入口（`_tl`）も作らない。VM から呼ばれるのは元の関数（今までどおり
//   コンパイルした、ハンドルで受け取る形）
// - 具体化は関数ごとに 16 個まで（D-10）。超えた分の呼び出しは元の関数を呼ぶ
// - 引数の型は型検査の静的な型だけで決める（D-6: 型は静的に決まる。クラスは trait しか継承できないので、静的な型がクラスなら実行時の値は
//   そのクラスのインスタンス）。`Any`・trait・Union・ほかのモジュールのクラス・`new_type` は具体化しない
// - 実行時に関数の名前で引くもの（`let` の仮引数のコピーを省けるか・`GenCtx::callee_fn_name`）は元の名前で引く
// - `mut` の仮引数は、本体（入れ子の関数・`async` の本体を含む）が名前を束縛し直さないものだけ具体化する（3-4 の ⅳ）。中身を書き換えても
//   クラスは変わらない
// - 変種の本体が具体化した仮引数をそのまま渡す呼び出し（`g(s)`）は、変種のシンボルで引く表に、仮引数のクラスで具体化した変種を載せる
//   （3-4 の ⅳ・変種から作った変種もさらに歩く）
// - メソッド（3-4 の ⅳ の ③）: レシーバのクラスが静的に分かる呼び出し `x.m(..)`（`self`・静的な型がこのモジュールのクラスの式・変種の
//   具体化した仮引数）を、仮引数を具体化したメソッドの変種 `C__m$as.X` へ向ける。表は呼び出しの引数の配列（`args` のポインタ）で引く
//   （自由関数は `func` の式のポインタ）。特殊メソッド（`__init__`・演算子）は呼び出しの形が違うので具体化しない
// - Union / `Optional`（3-4 の ⅴ）: 仮引数の注釈が Union で、呼び出しの引数の静的な型がその要素の `int` / `float` / このモジュールの
//   クラスなら、注釈をその要素にした変種を作る（`f$as.int`）。数は生の値で受け取り、クラスは具象のクラスの仮引数の経路を通る。引数の静的な
//   型が Union のままの呼び出しは元の関数（ハンドル）
// - 呼ぶ側でタグを分ける（object_memory_plan.md 3-27 の ⅸ）: 引数の静的な型が Union の自由関数の呼び出しは、その要素のうち仮引数が受け付ける
//   `int` / `float` / このモジュールのクラスごとに変種を作り（`SpecPlan::dispatch`）、生成コードが実行時のタグで分けて変種を呼ぶ。ほかのタグ
//   （`None`・`str` など）は元の関数

use std::collections::{HashMap, HashSet};

use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::{AstAnnotations, InferredType};

use super::{annotatable_node_id, ident_name, len_variant, lift, EligibleFn};

/// 具体化した変種のシンボルのフラグ（`total$as.Square`）。クラスの名前は識別子なので `.` を含まず、`$len` の変種の接尾辞とも重ならない。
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
/// - `calls`: (呼ぶ関数のシンボル, 呼び出しの `func` の式のポインタ（メソッドの呼び出しは引数の配列のポインタ）) → 呼ぶ変種のシンボル。呼ぶ関数が変種なら、元の関数のシンボルの行は
///   本体の引数の静的な型で決めたもの、変種のシンボルの行は具体化した仮引数を渡す呼び出し（先に変種のシンボルで引く・
///   `GenCtx::spec_callee_at`）
/// - `dispatch`: (呼ぶ関数のシンボル, `func` の式のポインタ) → (引数の位置, [(要素の型, その型で具体化した変種のシンボル)])。引数の静的な型が Union
///   の呼び出しを、生成コードが実行時のタグで分けて変種を呼ぶ（3-27 の ⅸ）。表は元の関数の本体の呼び出しだけ（変種の本体は元の関数のシンボルで引く）
#[derive(Default)]
pub(super) struct SpecPlan {
    pub(super) variants: Vec<(usize, String, Vec<Param>)>,
    pub(super) calls: HashMap<(String, usize), String>,
    pub(super) dispatch: HashMap<(String, usize), Dispatch>,
}

/// タグで分ける呼び出し 1 つ（[`SpecPlan::dispatch`] の値）: 分ける引数の位置と、(要素の型, 変種のシンボル) の並び（判定の順）。
pub(super) type Dispatch = (usize, Vec<(String, String)>);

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
                    class_name: base.class_name.clone(),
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

/// 具体化する関数 1 つ: `eligible` の添字と、具体化する仮引数の位置（メソッドは `self` を 0 番に数える）と、位置ごとに受け付ける型
/// （`None` は trait / protocol: このモジュールのクラスならどれも・`Some` は Union の要素のうち具体化できるもの）。
struct Callee {
    index: usize,
    positions: Vec<usize>,
    accepts: Vec<Option<Vec<String>>>,
    n_params: usize,
}

/// 注釈 `ann` が Union（`Union[A, B]`・`Optional[A]`・`A | B`）なら要素の注釈。
///
/// 例: `union_members("Union[int, str]")` は `Some(["int", "str"])`、`union_members("Optional[Square]")` は `Some(["Square", "None"])`
pub(super) fn union_members(ann: &str) -> Option<Vec<String>> {
    let ann = ann.trim();
    let inner = |p: &str| ann.strip_prefix(p).and_then(|r| r.strip_suffix(']'));
    let (body, sep, extra) = if let Some(b) = inner("Union[") {
        (b, ',', None)
    } else if let Some(b) = inner("Optional[") {
        (b, ',', Some("None"))
    } else if ann.contains('|') {
        (ann, '|', None)
    } else {
        return None;
    };
    // 入れ子の括弧の中の区切りでは切らない
    let mut out = Vec::new();
    let (mut depth, mut start) = (0i32, 0);
    for (i, ch) in body.char_indices() {
        match ch {
            '[' | '{' => depth += 1,
            ']' | '}' => depth -= 1,
            c if c == sep && depth == 0 => {
                out.push(body[start..i].trim().to_string());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(body[start..].trim().to_string());
    out.extend(extra.map(str::to_string));
    (out.len() > 1 && depth == 0).then_some(out)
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
    // Union の要素のうち具体化できるもの: 生の値で受け取る数と、このモジュールのクラス
    let specializable = |m: &str| m == "int" || m == "float" || classes.contains(m);
    // 仮引数の注釈から、具体化する位置なら受け付ける型（`Callee::accepts`）
    let accept_of = |ann: &str| -> Option<Option<Vec<String>>> {
        if abstracts.contains(ann.trim()) {
            return Some(None);
        }
        let members: Vec<String> = union_members(ann)?.into_iter().filter(|m| specializable(m)).collect();
        (!members.is_empty()).then_some(Some(members))
    };

    // 自由関数は名前で、メソッドはシンボル（`C__m`）で引く
    let mut callees: HashMap<String, Callee> = HashMap::new();
    for (index, f) in eligible.iter().enumerate() {
        let method_ok = |c: &str| {
            classes.contains(c) && !f.orig_name.starts_with("__") && f.params.first().is_some_and(|p| p.name == "self")
        };
        if f.is_gen
            || f.internal
            || !f.class_name.as_deref().is_none_or(method_ok)
            || len_variant::is_len_variant(&f.symbol)
            || lifted_calls.contains_key(&f.symbol)
            || f.params.iter().any(|p| p.default.is_some() || p.variadic)
        {
            continue;
        }
        let (positions, accepts): (Vec<usize>, Vec<Option<Vec<String>>>) = f
            .params
            .iter()
            .enumerate()
            .filter(|(_, p)| !p.mutable || !rebinds(f.body, &p.name))
            .filter_map(|(i, p)| Some((i, accept_of(p.type_ann.as_deref()?)?)))
            .unzip();
        if !positions.is_empty() {
            let key = if f.class_name.is_some() { f.symbol.clone() } else { f.orig_name.to_string() };
            callees.insert(key, Callee { index, positions, accepts, n_params: f.params.len() });
        }
    }
    if callees.is_empty() {
        return SpecPlan::default();
    }

    // 元の関数の本体の呼び出し: (呼ぶ関数のシンボル, `func` の式のポインタ, 呼ばれる関数, 具体化する位置の引数のクラス)（見つけた順）
    let no_params = HashMap::new();
    let mut sites: Vec<(String, usize, usize, Vec<String>)> = Vec::new();
    // タグで分ける呼び出し（3-27 の ⅸ）: (呼ぶ関数のシンボル, `func` の式のポインタ, 呼ばれる関数, 引数の位置, 要素の型)
    let mut tag_sites: Vec<(String, usize, usize, usize, Vec<String>)> = Vec::new();
    for caller in eligible {
        let ctx = Caller { symbol: caller.symbol.clone(), class: caller.class_name.as_deref(), known: &no_params };
        sites.extend(sites_in(&ctx, caller.body, &callees, &classes, annotations));
        tag_sites.extend(tag_sites_in(&caller.symbol, caller.body, &callees, &classes, annotations));
    }

    let mut plan = SpecPlan::default();
    // 関数ごとに見つけた組（順）
    let mut combos: HashMap<usize, Vec<Vec<String>>> = HashMap::new();
    for (caller, addr, index, pos, members) in tag_sites {
        let arms: Vec<(String, String)> = members
            .into_iter()
            .filter(|m| add_variant(&mut plan, &mut combos, eligible, &callees, index, vec![m.clone()]))
            .map(|m| {
                let sym = spec_symbol(&eligible[index].symbol, std::slice::from_ref(&m));
                (m, sym)
            })
            .collect();
        if !arms.is_empty() {
            plan.dispatch.insert((caller, addr), (pos, arms));
        }
    }
    // 作った変種の本体をさらに歩く（具体化した仮引数を渡す呼び出し）。変種は関数ごとに 16 個までなので終わる
    let mut walked = 0;
    loop {
        for (caller, addr, index, combo) in std::mem::take(&mut sites) {
            if add_variant(&mut plan, &mut combos, eligible, &callees, index, combo.clone()) {
                plan.calls.insert((caller, addr), spec_symbol(&eligible[index].symbol, &combo));
            }
        }
        if walked == plan.variants.len() {
            break;
        }
        for (index, sym, params) in &plan.variants[walked..] {
            let known: HashMap<&str, String> = callees[&callee_key(&eligible[*index])]
                .positions
                .iter()
                .filter_map(|&i| Some((params[i].name.as_str(), params[i].type_ann.clone()?)))
                .collect();
            let ctx = Caller { symbol: sym.clone(), class: eligible[*index].class_name.as_deref(), known: &known };
            sites.extend(sites_in(&ctx, eligible[*index].body, &callees, &classes, annotations));
        }
        walked = plan.variants.len();
    }
    plan
}

/// 関数 `index` を組 `combo` で具体化した変種が計画にあるようにする（無ければ足す）。関数ごとの上限（[`MAX_SPECS`]）を超えるなら足さずに偽。
fn add_variant(
    plan: &mut SpecPlan,
    combos: &mut HashMap<usize, Vec<Vec<String>>>,
    eligible: &[EligibleFn],
    callees: &HashMap<String, Callee>,
    index: usize,
    combo: Vec<String>,
) -> bool {
    let found = combos.entry(index).or_default();
    if found.contains(&combo) {
        return true;
    }
    if found.len() >= MAX_SPECS {
        return false;
    }
    let base = &eligible[index];
    let mut params = base.params.to_vec();
    let positions = &callees[&callee_key(base)].positions;
    for (&i, c) in positions.iter().zip(&combo) {
        params[i].type_ann = Some(c.clone());
    }
    plan.variants.push((index, spec_symbol(&base.symbol, &combo), params));
    found.push(combo);
    true
}

/// `body`（`caller` の本体）の中の、タグで分ける自由関数の呼び出し（3-27 の ⅸ）: 具体化する位置が 1 つの関数を位置引数だけで呼び、その位置の引数の
/// 静的な型が Union で、要素のうち仮引数が受け付ける `int` / `float` / このモジュールのクラスがあるもの（`Any` の値は Union の仮引数へ渡せない・静的なエラー）。
/// 戻り値は (呼ぶ関数のシンボル, `func` の式のポインタ, 呼ばれる関数, 引数の位置, 要素の型)。
///
/// 例: `for x in xs: acc += inc(x)`（`xs: list[Union[int, None]]`・`inc(let v: Union[int, None])`）は要素の型 `["int"]`
fn tag_sites_in(
    caller: &str,
    body: &[Stmt],
    callees: &HashMap<String, Callee>,
    classes: &HashSet<&str>,
    annotations: &AstAnnotations,
) -> Vec<(String, usize, usize, usize, Vec<String>)> {
    let mut out = Vec::new();
    calls_in(body, &mut |func, args| {
        let Some(callee) = ident_name(func).and_then(|n| callees.get(n)) else { return };
        let ([pos], [accept]) = (callee.positions.as_slice(), callee.accepts.as_slice()) else { return };
        if args.len() != callee.n_params || !args.iter().all(|a| matches!(a, CallArg::Positional(_))) {
            return;
        }
        let arg = args[*pos].expr();
        let ty = annotatable_node_id(arg).filter(|n| *n != 0).and_then(|n| annotations.resolved_type(n));
        let takes = |m: &str| match accept {
            None => classes.contains(m),
            Some(ms) => ms.iter().any(|x| x == m),
        };
        let members: Vec<String> = match ty {
            Some(InferredType::Union(ms)) => ms
                .iter()
                .filter_map(|m| match m {
                    InferredType::Int => Some("int".to_string()),
                    InferredType::Float => Some("float".to_string()),
                    InferredType::NamedInstance(c) => Some(c.clone()),
                    _ => None,
                })
                .filter(|m| takes(m))
                .collect(),
            _ => return,
        };
        if !members.is_empty() {
            out.push((caller.to_string(), func as *const Expr as usize, callee.index, *pos, members));
        }
    });
    out
}

/// [`plan`] の表で関数を引く名前: 自由関数は名前、メソッドはシンボル。
fn callee_key(f: &EligibleFn) -> String {
    if f.class_name.is_some() { f.symbol.clone() } else { f.orig_name.to_string() }
}

/// 呼び出しを集める関数: シンボル・メソッドならクラス（`self` のクラス）・変種なら具体化した仮引数の名前 → クラス（元の関数は空）。
struct Caller<'k> {
    symbol: String,
    class: Option<&'k str>,
    known: &'k HashMap<&'k str, String>,
}

/// `body`（`caller` の本体）の中の、具体化する関数・メソッドの呼び出しのうち、具体化する位置の引数の型がどれも分かり、その位置が受け付ける
/// もの（[`Callee::accepts`]）。引数・レシーバの型は、`known` の名前ならその型、`self` ならメソッドのクラス、ほかは静的な型が `int` /
/// `float` / このモジュールのクラスのもの。
/// `known` が空でなければ、`known` の名前を 1 つも使わない呼び出しは返さない（元の関数の本体の行と同じになるため）。
fn sites_in(
    caller: &Caller,
    body: &[Stmt],
    callees: &HashMap<String, Callee>,
    classes: &HashSet<&str>,
    annotations: &AstAnnotations,
) -> Vec<(String, usize, usize, Vec<String>)> {
    let mut out = Vec::new();
    calls_in(body, &mut |func, args| {
        let mut uses_known = false;
        let mut class_of = |e: &Expr| -> Option<String> {
            if let Some(c) = ident_name(e).and_then(|n| caller.known.get(n)) {
                uses_known = true;
                return Some(c.clone());
            }
            if ident_name(e) == Some("self") {
                return caller.class.map(str::to_string);
            }
            // 数のリテラルは型検査の注釈を持たない
            match e {
                Expr::Int(_) => return Some("int".to_string()),
                Expr::Float(_) => return Some("float".to_string()),
                _ => {}
            }
            match annotatable_node_id(e).filter(|n| *n != 0).and_then(|n| annotations.resolved_type(n)) {
                Some(InferredType::NamedInstance(c)) if classes.contains(c.as_str()) => Some(c.clone()),
                Some(InferredType::Int) => Some("int".to_string()),
                Some(InferredType::Float) => Some("float".to_string()),
                _ => None,
            }
        };
        // (呼ばれる関数, 引数の前に数える仮引数の数, 表のキー)
        let (callee, skip, key) = match func {
            Expr::Attr { object, attr, .. } if !args.is_empty() => {
                let Some(c) = class_of(object).filter(|c| classes.contains(c.as_str())) else { return };
                let Some(callee) = callees.get(&super::method_symbol(&c, attr)) else { return };
                (callee, 1, args.as_ptr() as usize)
            }
            _ => match ident_name(func).and_then(|n| callees.get(n)) {
                Some(callee) => (callee, 0, func as *const Expr as usize),
                None => return,
            },
        };
        if args.len() + skip != callee.n_params || !args.iter().all(|a| matches!(a, CallArg::Positional(_))) {
            return;
        }
        let combo: Option<Vec<String>> = callee
            .positions
            .iter()
            .zip(&callee.accepts)
            .map(|(&i, accept)| {
                let t = class_of(args[i - skip].expr())?;
                let ok = match accept {
                    None => classes.contains(t.as_str()),
                    Some(members) => members.contains(&t),
                };
                ok.then_some(t)
            })
            .collect();
        if let Some(combo) = combo.filter(|_| caller.known.is_empty() || uses_known) {
            out.push((caller.symbol.clone(), key, callee.index, combo));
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
            // 新しい名前の束縛（外側の名前と同じ名前は静的なエラー）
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

/// `stmts` の中（同じフレームの制御の本体と式の中のブロック）の、名前を呼ぶ呼び出し `f(..)` とメソッドの呼び出し `x.m(..)` ごとに
/// `out(func, 引数)` を呼ぶ。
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
        if ident_name(func).is_some() || matches!(**func, Expr::Attr { .. }) {
            out(func, args);
        }
    }
    crate::expr_walk::each_subpart(e, &mut |p| match p {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => calls_in_expr(x, out),
        SubPart::Body(body) => calls_in(body, out),
        SubPart::ForTarget(_) => {}
    });
}
