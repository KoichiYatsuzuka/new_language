// llvm_codegen/lift.rs — 関数の中の `fn` / `gen` の定義と、それが捕まえる変数の解析（speed_plan.md 2-24・full_compile_plan.md 5-5・D-12）。
//
// 外の関数の本体にある `fn f(..)` を `{外のシンボル}${f}` という内部関数（仮引数 = `f` の仮引数 + 捕まえた名前）としてコンパイルする。呼び方は 2 つ:
// - 直接（[`Nested::direct`]）: `f(args)` を `{外}${f}(args, 捕まえた名前..)` の直接呼び出しにする（`GenCtx::lifted_call`）
// - 値（[`Nested::value`]）: 値として渡す・返す・束縛する・ほかの入れ子の関数が使う `f` は、定義の文で関数の値を作り（`cells.rs` の
//   `gen_nested_def`）、値として呼ぶ。呼ばれた側（exe）が捕まえた値を引数の後ろに足して、同じ内部関数を呼ぶ
// 両方に使う関数は、直接の呼び出しは直接のまま、値も作る。
//
// 捕まえ方（[`CapKind`]）は VM の `nested_fn_captures` / `make_fn` と同じ: 書き換えられない名前は定義した時点の値、`for` の変数はその写し、`mut` の変数と
// `static mut` はセルの共有、自分の名前と続けて定義した組の相手は呼び出すときに決まる値。
//
// 入れ子の `gen` は値としてだけ使う（呼ぶとジェネレータができる・`gens.rs`）。
//
// ⚠ 本体を機械語にできない入れ子の関数は、本体だけを VM が走らせる関数の値になる（[`Nested::why`]）。外の関数まで VM に残すのは、
//   定義そのものを生成できない形（テンプレート・`finally` の中。装飾子つきは `nested_decorators` が定義と呼び出しに分けてから来る）と、名前がどの束縛を指すか決められない形だけ。

use std::collections::{HashMap, HashSet};

use crate::ast::{CallArg, Expr, Param, Stmt, TupleTarget};
use crate::expr_walk::SubPart;
use crate::nested_defs::def_name;
use crate::stmt_walk::StmtPart;
use crate::type_check::{AstAnnotations, InferredType};

use super::module_globals::{declared_num, ModuleGlobals};
use super::tasks::Task;
use super::{ann_ty, Elig, Ty};

/// 入れ子の関数が名前を捕まえる形。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CapKind {
    /// 定義した時点の値（書き換えられない名前）
    Value,
    /// 定義した時点の値の写し（`for` の変数は要素を共有しているので・open_bugs.md #56）
    Copy,
    /// セルの共有（`mut` の変数・`static mut`）
    Cell,
    /// 自分の名前
    SelfFn,
    /// 続けて定義した組の何番目か
    Sibling(usize),
}

impl CapKind {
    /// 定義の行に書く種類（`arc_format` の `CAPTURE_*`）。
    pub(super) fn code(self) -> i64 {
        use crate::arc_format as a;
        match self {
            CapKind::Value => a::CAPTURE_VALUE,
            CapKind::Copy => a::CAPTURE_COPY,
            CapKind::Cell => a::CAPTURE_CELL,
            CapKind::SelfFn => a::CAPTURE_SELF,
            CapKind::Sibling(k) => a::CAPTURE_SIBLING + ((k as i64) << 8),
        }
    }
}

/// 入れ子の関数 1 つ。
pub(super) struct Nested<'a> {
    pub(super) stmt: &'a Stmt,
    /// 外の本体での呼び名
    pub(super) name: &'a str,
    /// 構文木の定義の番号（[`crate::nested_defs`]）
    pub(super) index: usize,
    /// 内部関数のシンボル
    pub(super) symbol: String,
    /// 本体を機械語にしない理由（`None` なら機械語にする）
    pub(super) why: Option<String>,
    /// 仮引数に、捕まえた名前の仮引数（値は `let`・静的な型が数なら注釈つき、セルは [`cell_ann`]）を足したもの
    pub(super) params: Vec<Param>,
    /// 捕まえる名前・種類・`params` に足したか
    pub(super) captures: Vec<(String, CapKind, bool)>,
    pub(super) return_type: Option<&'a str>,
    pub(super) body: &'a [Stmt],
    /// この関数の中の解析
    pub(super) frame: Option<Box<Frame<'a>>>,
    /// 直接の呼び出しにできるか
    pub(super) direct: bool,
    /// 本体の中の自分の名前の呼び出しも直接にできるか（本体が同じ名前を宣言し直していない）
    pub(super) recursion: bool,
    /// 関数の値を作るか
    pub(super) value: bool,
    /// 同じブロックで先に書いた同名の `fn` とまとめるか（多重定義）
    pub(super) merge: bool,
    /// 組の最後のメンバーなら、組のメンバーの名前
    pub(super) link: Option<Vec<String>>,
}

/// 関数 1 つの解析の結果。
#[derive(Default)]
pub(super) struct Frame<'a> {
    /// セルに置く変数（捕まえられる `mut` の変数）→ 宣言で決まる数の型区分
    pub(super) cells: HashMap<String, Option<Ty>>,
    /// 本体の直下の `static mut` の宣言（ブロックの中のものは VM も扱わない）
    statics: Vec<&'a Stmt>,
    pub(super) defs: Vec<Nested<'a>>,
    /// `async` のタスク（`tasks.rs`）
    pub(super) tasks: Vec<Task<'a>>,
}

impl Frame<'_> {
    /// セルか関数の値かタスクを持つか（持たなければ、生成は入れ子の関数の無い関数と同じ）。
    pub(super) fn framed(&self) -> bool {
        !self.cells.is_empty() || !self.statics.is_empty() || !self.tasks.is_empty() || self.defs.iter().any(|d| d.value)
    }

    /// 生成できる定義・`static mut`・`async` の文か（`stmt_eligible`）。
    pub(super) fn admits(&self, s: &Stmt) -> bool {
        self.defs.iter().any(|d| std::ptr::eq(d.stmt, s)) || self.statics.iter().any(|x| std::ptr::eq(*x, s)) || self.tasks.iter().any(|t| std::ptr::eq(t.stmt, s))
    }

    /// セルに置く名前か（`static mut` を含む）。
    pub(super) fn holds(&self, name: &str) -> bool {
        self.cells.contains_key(name) || self.statics.iter().any(|s| matches!(s, Stmt::Static(n, ..) if n == name))
    }

    /// 直接呼べる入れ子の関数の呼び名 → (シンボル, 引数の後ろに足す名前)。
    pub(super) fn direct_calls(&self) -> HashMap<String, (String, Vec<String>)> {
        self.defs.iter().filter(|d| d.direct).map(|d| (d.name.to_string(), (d.symbol.clone(), d.extra_args()))).collect()
    }
}

impl Nested<'_> {
    pub(super) fn is_gen(&self) -> bool {
        matches!(self.stmt, Stmt::GenDef { .. })
    }

    /// 直接の呼び出しで引数の後ろに足す名前（セルは `&x`・[`capture_ident`]）。
    pub(super) fn extra_args(&self) -> Vec<String> {
        self.captures
            .iter()
            .filter(|c| c.2)
            .map(|(n, kind, _)| if *kind == CapKind::Cell { format!("&{n}") } else { n.clone() })
            .collect()
    }
}

/// 解析が使うモジュールの情報と判定。
pub(super) struct Env<'e> {
    pub(super) annotations: &'e AstAnnotations,
    /// 定義の文（ポインタ）→ 番号
    pub(super) index: &'e HashMap<*const Stmt, usize>,
    pub(super) globals: &'e ModuleGlobals,
    /// 仮引数・本体・その中の解析から、機械語にできるかを決める
    #[allow(clippy::type_complexity)]
    pub(super) check: &'e dyn Fn(&[Param], &[Stmt], Option<&Frame>) -> Elig,
}

/// 捕まえたセルを受け取る仮引数の注釈（利用者の型の名前には使えない `$` で始める）。
pub(super) fn cell_ann(num: Option<Ty>) -> String {
    match num {
        Some(Ty::Int) => "$cell:int",
        Some(Ty::Float) => "$cell:float",
        _ => "$cell",
    }
    .to_string()
}

/// [`cell_ann`] の仮引数なら、変数の宣言で決まる数の型区分。
pub(super) fn cell_param_num(p: &Param) -> Option<Option<Ty>> {
    let rest = p.type_ann.as_deref()?.strip_prefix("$cell")?;
    Some(match rest {
        ":int" => Some(Ty::Int),
        ":float" => Some(Ty::Float),
        _ => None,
    })
}

/// 本体にある定義 1 つの場所。
struct Site<'a> {
    stmt: &'a Stmt,
    /// 定義を直接含むブロックの番号
    block: usize,
    /// 続けて定義した組（2 つ以上）の、最初のメンバーの番号と大きさ
    group: Option<(usize, usize)>,
    in_finally: bool,
}

/// 外の関数（シンボル `outer`・仮引数 `params`・本体 `body`）の入れ子の関数・捕まえられる変数・`async` のタスクを求める。どれも（`static mut` も）無ければ `Ok(None)`。
/// 外の関数ごと VM に残すなら、その理由（`--compile` が出す・full_compile_plan.md 5-1）。
pub(super) fn analyze<'a>(outer: &str, params: &[Param], body: &'a [Stmt], env: &Env) -> Result<Option<Frame<'a>>, String> {
    let mut sites: Vec<Site<'a>> = Vec::new();
    let mut blocks = 0;
    collect_sites(body, false, &mut blocks, &mut sites);
    let statics: Vec<&'a Stmt> = body.iter().filter(|s| matches!(s, Stmt::Static(..))).collect();
    let tasks = super::tasks::sites(body);
    if sites.is_empty() && statics.is_empty() && tasks.is_empty() {
        return Ok(None);
    }
    let static_nums: HashMap<&str, Option<Ty>> = statics
        .iter()
        .filter_map(|s| match s {
            Stmt::Static(n, ..) => Some((n.as_str(), declared_num(s, env.annotations))),
            _ => None,
        })
        .collect();
    // セル（`static mut`）は、名前の見える範囲を外れた使い方を最上位の変数の読み書きと見分けられない（仮引数はどこでも見える）
    let clash = |n: &str| match env.globals.names().iter().any(|g| g == n) && !params.iter().any(|p| p.name == n) {
        true => Err(format!("the captured or `static mut` variable '{n}' has the name of a variable of the module")),
        false => Ok(()),
    };
    for n in static_nums.keys() {
        clash(n)?;
    }

    let outer_names = crate::interpreter::fn_own_names(params, body);
    let mutability = crate::vm::compiler::binding_mutability(params, body);
    let mut loop_names: HashSet<String> = HashSet::new();
    frame_loop_names(body, &mut loop_names);
    let mut muts: HashMap<String, Option<Ty>> = HashMap::new();
    for p in params.iter().filter(|p| p.mutable && cell_param_num(p).is_none()) {
        note_mut(&mut muts, &p.name, Some(ann_ty(p.type_ann.as_deref())).filter(|t| matches!(t, Ty::Int | Ty::Float)));
    }
    frame_muts(body, env.annotations, &mut muts);
    let cell_params: HashMap<&str, Option<Ty>> = params.iter().filter_map(|p| Some((p.name.as_str(), cell_param_num(p)?))).collect();

    let names: Vec<&str> = sites.iter().filter_map(|s| def_name(s.stmt)).collect();
    let count = |n: &str| names.iter().filter(|x| **x == n).count();
    for n in &names {
        // 同じ名前の外の変数・仮引数があれば、どちらを指すかを読み分けない（`distinct_names.rs` が別の名前にしてある）
        let mut bound = 0;
        count_bindings(body, n, &mut bound);
        if params.iter().any(|p| p.name == *n) || bound != count(n) {
            return Err(format!("'{n}' is also the name of a parameter or another variable"));
        }
    }

    // 1 度目: 捕まえる名前と種類
    let mut frame = Frame { statics, ..Frame::default() };
    let mut captured: Vec<Vec<(String, CapKind)>> = Vec::new();
    for (i, site) in sites.iter().enumerate() {
        let name = names[i];
        let (fparams, fbody) = signature(site)?;
        let mut free: Vec<String> = crate::interpreter::fn_free_names(fparams, fbody).into_iter().filter(|n| outer_names.contains(n)).collect();
        free.sort();
        let mut caps = Vec::new();
        for n in free {
            let kind = if n == name {
                CapKind::SelfFn
            } else if let Some(k) = site.group.and_then(|(first, len)| names[first..first + len].iter().position(|m| *m == n)) {
                CapKind::Sibling(k)
            } else if static_nums.contains_key(n.as_str()) || cell_params.contains_key(n.as_str()) {
                CapKind::Cell
            } else if loop_names.contains(&n) {
                if muts.contains_key(&n) {
                    return Err(format!("'{name}' captures '{n}', which is both a loop variable and a `mut` variable"));
                }
                CapKind::Copy
            } else if mutability.get(&n).copied().unwrap_or(true) {
                clash(&n)?;
                frame.cells.insert(n.clone(), muts.get(&n).copied().flatten());
                CapKind::Cell
            } else {
                CapKind::Value
            };
            caps.push((n, kind));
        }
        captured.push(caps);
    }
    check_visible(params, body, &sites, &captured, &frame)?;

    let cell_num = |n: &str| {
        let of = |m: &HashMap<&str, Option<Ty>>| m.get(n).copied();
        of(&static_nums).or_else(|| of(&cell_params)).or_else(|| frame.cells.get(n).copied()).flatten()
    };
    let linked = |group: Option<(usize, usize)>| {
        group.is_some_and(|(first, len)| captured[first..first + len].iter().flatten().any(|(_, k)| matches!(k, CapKind::Sibling(_))))
    };
    // 2 度目: 呼び方と本体
    let mut defs: Vec<Nested<'a>> = Vec::new();
    for (i, site) in sites.iter().enumerate() {
        let name = names[i];
        let (fparams, fbody) = signature(site)?;
        let is_gen = matches!(site.stmt, Stmt::GenDef { .. });
        let return_type = match site.stmt {
            Stmt::FnDef { return_type, .. } => return_type.as_deref(),
            _ => None,
        };
        let same = count(name);
        let own = crate::interpreter::fn_own_names(fparams, fbody);
        let plain = !fparams.iter().any(|p| p.variadic || p.default.is_some());
        let n = fparams.len();
        // `f` を値として使うか: 位置引数だけで仮引数と同じ数の直接の呼び出し（`f(..)`）のほかに現れるか
        let recursion_direct = uses_ok(fbody, name, n, "");
        let scalar = |c: &str| capture_type(fbody, c, env.annotations).is_some_and(|t| matches!(t, InferredType::Int | InferredType::Float | InferredType::Bool | InferredType::Str));
        let mut direct = same == 1 && !is_gen && plain && captured[i].iter().all(|(c, k)| *k != CapKind::Copy || scalar(c));
        let mut caps: Vec<(String, CapKind, bool)> = Vec::new();
        for (c, kind) in &captured[i] {
            // 自分の名前は、直接の再帰だけなら値が要らない
            if *kind == CapKind::SelfFn && direct && recursion_direct {
                continue;
            }
            caps.push((c.clone(), *kind, !own.contains(c)));
        }
        let mut nparams = fparams.to_vec();
        for (c, kind, _) in caps.iter().filter(|c| c.2) {
            nparams.push(Param {
                name: c.clone(),
                mutable: *kind == CapKind::Cell,
                type_ann: match kind {
                    CapKind::Cell => Some(cell_ann(cell_num(c))),
                    CapKind::Value | CapKind::Copy => capture_ann(fbody, c, env.annotations),
                    CapKind::SelfFn | CapKind::Sibling(_) => None,
                },
                default: None,
                variadic: false,
            });
        }
        // `$len` で終わるシンボルは長さの変種（`len_variant.rs`）なので避ける
        let earlier = names[..i].iter().filter(|x| **x == name).count();
        let symbol = if same > 1 || name == "len" { format!("{outer}${name}.{earlier}") } else { format!("{outer}${name}") };
        let refers = |d: &str| count(d) > 1;
        let (inner, why) = if caps.iter().any(|(c, k, _)| matches!(k, CapKind::SelfFn | CapKind::Sibling(_)) && refers(c)) {
            (None, Some("it refers to an overloaded nested `fn` defined next to it".to_string()))
        } else {
            match analyze(&symbol, &nparams, fbody, env).and_then(|f| (env.check)(&nparams, fbody, f.as_ref()).map(|()| f)) {
                Ok(f) => (f, None),
                Err(why) => (None, Some(why)),
            }
        };
        direct &= why.is_none();
        let linked = linked(site.group);
        let value = !direct || linked || caps.iter().any(|c| c.1 == CapKind::SelfFn) || !uses_ok(body, name, n, name);
        defs.push(Nested {
            stmt: site.stmt,
            name,
            index: *env.index.get(&(site.stmt as *const Stmt)).ok_or_else(|| format!("the definition of '{name}' is not in the module's list"))?,
            symbol,
            why,
            params: nparams,
            captures: caps,
            return_type,
            body: fbody,
            frame: inner.map(Box::new),
            direct,
            recursion: direct && !own.contains(name),
            value,
            merge: !is_gen
                && sites[..i].iter().zip(&names).any(|(s, m)| s.block == site.block && *m == name && matches!(s.stmt, Stmt::FnDef { .. })),
            link: site
                .group
                .filter(|(first, len)| linked && first + len == i + 1)
                .map(|(first, len)| names[first..first + len].iter().map(|n| n.to_string()).collect()),
        });
    }
    frame.defs = defs;
    for (k, stmt) in tasks.into_iter().enumerate() {
        frame.tasks.push(super::tasks::analyze(outer, k, stmt, &outer_names, &mutability, env)?);
    }
    Ok(Some(frame))
}

/// 定義の仮引数と本体。生成できない定義なら、その理由。
fn signature<'a>(site: &Site<'a>) -> Result<(&'a [Param], &'a [Stmt]), String> {
    let refuse = |name: &str, bad: bool| match bad {
        true => Err(format!("the nested function '{name}' is a template, static or decorated")),
        false if site.in_finally => Err(format!("the nested function '{name}' is defined inside a `finally` block")),
        false => Ok(()),
    };
    match site.stmt {
        Stmt::FnDef { name, template_params, params, body, is_abstract, is_static, is_class_method, decorators, .. } => {
            refuse(name, !template_params.is_empty() || *is_abstract || *is_static || *is_class_method || !decorators.is_empty())?;
            Ok((params, body))
        }
        Stmt::GenDef { name, template_params, params, body, .. } => {
            refuse(name, !template_params.is_empty())?;
            Ok((params, body))
        }
        _ => unreachable!("only `fn` / `gen` definitions are collected"),
    }
}

/// 同じフレームの定義を、ブロック式の中も含めて出現の順に集める（定義の本体の中へは降りない）。
fn collect_sites<'a>(stmts: &'a [Stmt], in_finally: bool, blocks: &mut usize, out: &mut Vec<Site<'a>>) {
    let block = *blocks;
    *blocks += 1;
    let mut group = (0, 0);
    let mut rest = 0;
    for (i, s) in stmts.iter().enumerate() {
        if rest == 0 {
            rest = crate::decl_names::fn_group_len(&stmts[i..]).max(1);
            group = (out.len(), rest);
        }
        rest -= 1;
        if def_name(s).is_some() {
            out.push(Site { stmt: s, block, group: Some(group).filter(|g| g.1 >= 2), in_finally });
            continue;
        }
        if let Stmt::Try { body, handlers, finally_body, .. } = s {
            collect_sites(body, in_finally, blocks, out);
            for h in handlers {
                collect_sites(&h.body, in_finally, blocks, out);
            }
            if let Some(b) = finally_body {
                collect_sites(b, true, blocks, out);
            }
            continue;
        }
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => sites_in_expr(e, in_finally, blocks, out),
            StmtPart::Control(b) => collect_sites(b, in_finally, blocks, out),
            // 関数の中のクラスなどは、外の関数ごと対象にならない（`stmt_eligible`）
            StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::TypeBody(_) | StmtPart::ProtocolBody(_)
            | StmtPart::ModuleBody(_) | StmtPart::AsyncBody(_) => {}
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
        });
    }
}

fn sites_in_expr<'a>(e: &'a Expr, in_finally: bool, blocks: &mut usize, out: &mut Vec<Site<'a>>) {
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => sites_in_expr(x, in_finally, blocks, out),
        SubPart::Body(b) => collect_sites(b, in_finally, blocks, out),
        SubPart::ForTarget(_) => {}
    });
}

/// `mut` の宣言の型区分を足す（同じ名前の宣言どうしで違えば、数とは決めない）。
fn note_mut(muts: &mut HashMap<String, Option<Ty>>, name: &str, num: Option<Ty>) {
    muts.entry(name.to_string()).and_modify(|t| *t = t.filter(|t| Some(*t) == num)).or_insert(num);
}

/// 同じフレームの `mut` の宣言（ブロック式の中も）。
fn frame_muts(stmts: &[Stmt], annotations: &AstAnnotations, out: &mut HashMap<String, Option<Ty>>) {
    fn in_expr(e: &Expr, annotations: &AstAnnotations, out: &mut HashMap<String, Option<Ty>>) {
        crate::expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => in_expr(x, annotations, out),
            SubPart::Body(b) => frame_muts(b, annotations, out),
            SubPart::ForTarget(_) => {}
        });
    }
    for s in stmts {
        match s {
            Stmt::Mut(n, ..) => note_mut(out, n, declared_num(s, annotations)),
            Stmt::LetTuple { targets, .. } => {
                for t in targets {
                    if let TupleTarget::Mut(n) = t {
                        note_mut(out, n, None);
                    }
                }
            }
            _ => {}
        }
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => in_expr(e, annotations, out),
            StmtPart::Control(b) => frame_muts(b, annotations, out),
            _ => {}
        });
    }
}

/// 入れ子の関数の名前・セルに置く変数・捕まえる名前が、使う所で見えているかを、ブロックのスコープをたどって確かめる。
///
/// 見えない所で同じ名前を使えば、それは外側の束縛（組み込み・大域）で、ローカルの表では引けない。
/// ⚠ 以前は確かめず、`if c: fn float(..)` の後の `float(1)` が、組み込みでなく入れ子の `float` を呼んでいた（full_compile_plan.md 2-2）。
fn check_visible(params: &[Param], body: &[Stmt], sites: &[Site], captured: &[Vec<(String, CapKind)>], frame: &Frame) -> Result<(), String> {
    let mut watch: HashSet<&str> = sites.iter().filter_map(|s| def_name(s.stmt)).collect();
    watch.extend(frame.cells.keys().map(String::as_str));
    let needs: HashMap<*const Stmt, Vec<&str>> = sites
        .iter()
        .zip(captured)
        .map(|(s, c)| {
            let names = c.iter().filter(|(_, k)| !matches!(k, CapKind::SelfFn | CapKind::Sibling(_))).map(|(n, _)| n.as_str());
            (s.stmt as *const Stmt, names.collect())
        })
        .collect();
    let mut v = Visible { scopes: vec![params.iter().map(|p| p.name.clone()).collect()], watch, needs, bad: None };
    v.block(body, &[]);
    match v.bad {
        Some(n) => Err(format!("'{n}' is used where its definition is not visible")),
        None => Ok(()),
    }
}

struct Visible<'w> {
    scopes: Vec<HashSet<String>>,
    watch: HashSet<&'w str>,
    /// 定義の文 → その時点で見えていなければならない名前
    needs: HashMap<*const Stmt, Vec<&'w str>>,
    bad: Option<String>,
}

impl Visible<'_> {
    fn sees(&self, n: &str) -> bool {
        self.scopes.iter().any(|s| s.contains(n))
    }

    fn used(&mut self, n: &str) {
        if self.bad.is_none() && self.watch.contains(n) && !self.sees(n) {
            self.bad = Some(n.to_string());
        }
    }

    /// 1 つのブロック。`first` はブロックの頭で見えるようになる名前（`for` の変数・`except` の別名）。
    fn block(&mut self, stmts: &[Stmt], first: &[&str]) {
        self.scopes.push(first.iter().map(|n| n.to_string()).collect());
        for s in stmts {
            self.stmt(s);
            let scope = self.scopes.last_mut().expect("pushed above");
            crate::decl_names::each_declared_name(s, &mut |n, _, _| {
                scope.insert(n.to_string());
            });
        }
        self.scopes.pop();
    }

    fn stmt(&mut self, s: &Stmt) {
        if let Some(needs) = self.needs.get(&(s as *const Stmt)) {
            if let Some(n) = needs.iter().find(|n| !self.sees(n)) {
                self.bad.get_or_insert(n.to_string());
            }
        }
        let mut first: Vec<&str> = Vec::new();
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.expr(e),
            StmtPart::ForTarget(n) => first.push(n),
            // 別名は、その直後のブロック（ハンドラの本体）でだけ見える
            StmtPart::ExceptAlias(n) => first = vec![n],
            StmtPart::Control(b) => self.block(b, &std::mem::take(&mut first)),
            StmtPart::TargetName(n) => self.used(n),
            // 別のフレーム（その中の使い方は、捕まえる名前として `needs` で見る）
            StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::TypeBody(_) | StmtPart::ProtocolBody(_)
            | StmtPart::ModuleBody(_) | StmtPart::AsyncBody(_) => {}
        });
    }

    fn expr(&mut self, e: &Expr) {
        if let Expr::Ident { name, .. } = e {
            self.used(name);
            return;
        }
        let mut first: Vec<&str> = Vec::new();
        crate::expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => self.expr(x),
            SubPart::ForTarget(n) => first.push(n),
            SubPart::Body(b) => self.block(b, &std::mem::take(&mut first)),
        });
    }
}

/// 同じフレームの `for` の変数。
fn frame_loop_names(stmts: &[Stmt], out: &mut HashSet<String>) {
    fn in_expr(e: &Expr, out: &mut HashSet<String>) {
        crate::expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => in_expr(x, out),
            SubPart::Body(b) => frame_loop_names(b, out),
            SubPart::ForTarget(n) => {
                out.insert(n.to_string());
            }
        });
    }
    for s in stmts {
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => in_expr(e, out),
            StmtPart::Control(b) => frame_loop_names(b, out),
            StmtPart::ForTarget(n) => {
                out.insert(n.to_string());
            }
            StmtPart::ExceptAlias(_)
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

/// `name` を束縛する文の数（`for` の変数・`except` の別名は 2 と数える）。
fn count_bindings(stmts: &[Stmt], name: &str, n: &mut usize) {
    for s in stmts {
        crate::decl_names::each_declared_name(s, &mut |d, _, _| {
            if d == name {
                *n += 1;
            }
        });
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Control(b) => count_bindings(b, name, n),
            StmtPart::ForTarget(t) | StmtPart::ExceptAlias(t) => {
                if t == name {
                    *n += 2;
                }
            }
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => {
                count_in_expr(e, name, n);
            }
            StmtPart::TargetName(_)
            | StmtPart::FnBody { .. }
            | StmtPart::GenBody(_)
            | StmtPart::TypeBody(_)
            | StmtPart::ProtocolBody(_)
            | StmtPart::ModuleBody(_)
            | StmtPart::AsyncBody(_) => {}
        });
    }
}

/// 式の中（ブロック式の本体・内包の変数）の [`count_bindings`]。
fn count_in_expr(e: &Expr, name: &str, n: &mut usize) {
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => count_in_expr(x, name, n),
        SubPart::Body(b) => count_bindings(b, name, n),
        SubPart::ForTarget(t) => {
            if t == name {
                *n += 2;
            }
        }
    });
}

/// 本体 `stmts` が `name` を使うのは、位置引数だけで `n` 個の直接の呼び出し（`name(..)`）だけか。入れ子の定義の本体の中では、
/// その定義が `own`（持ち上げる `fn` 自身）なら同じ規則、ほかの定義なら使わないこと。
fn uses_ok(stmts: &[Stmt], name: &str, n: usize, own: &str) -> bool {
    let mut ok = true;
    for s in stmts {
        if !ok {
            break;
        }
        // 自分の定義の本体は `analyze` が別に見る
        if let Stmt::FnDef { name: d, .. } = s {
            if d == own {
                continue;
            }
        }
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => ok &= expr_uses_ok(e, name, n),
            StmtPart::Control(b) => ok &= uses_ok(b, name, n, own),
            StmtPart::ForTarget(t) | StmtPart::ExceptAlias(t) | StmtPart::TargetName(t) => ok &= t != name,
            // ほかの入れ子の定義（の既定値・本体）の中では使わない
            StmtPart::FnBody { params, body } => {
                ok &= params.iter().all(|p| p.default.as_ref().is_none_or(|e| !mentions(e, name))) && !body_mentions(body, name);
            }
            StmtPart::GenBody(b) | StmtPart::TypeBody(b) | StmtPart::ProtocolBody(b) | StmtPart::ModuleBody(b) | StmtPart::AsyncBody(b) => {
                ok &= !body_mentions(b, name);
            }
        });
    }
    ok
}

fn expr_uses_ok(e: &Expr, name: &str, n: usize) -> bool {
    match e {
        Expr::Ident { name: x, .. } if x == name => false,
        Expr::Call { func, args, .. } if matches!(func.as_ref(), Expr::Ident { name: x, .. } if x == name) => {
            args.len() == n
                && args.iter().all(|a| matches!(a, CallArg::Positional(_)))
                && args.iter().all(|a| expr_uses_ok(a.expr(), name, n))
        }
        _ => {
            let mut ok = true;
            crate::expr_walk::each_subpart(e, &mut |part| match part {
                SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => ok &= expr_uses_ok(x, name, n),
                SubPart::Body(b) => ok &= uses_ok(b, name, n, ""),
                SubPart::ForTarget(t) => ok &= t != name,
            });
            ok
        }
    }
}

/// 本体が `name` を参照するか（定義の本体の中まで）。
pub(super) fn body_mentions(stmts: &[Stmt], name: &str) -> bool {
    let mut referenced: HashSet<String> = HashSet::new();
    crate::interpreter::collect_referenced_names(stmts, &mut referenced);
    referenced.contains(name)
}

pub(super) fn mentions(e: &Expr, name: &str) -> bool {
    match e {
        Expr::Ident { name: x, .. } => x == name,
        _ => {
            let mut found = false;
            crate::expr_walk::each_subpart(e, &mut |part| match part {
                SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => found |= mentions(x, name),
                SubPart::Body(b) => found |= body_mentions(b, name),
                SubPart::ForTarget(_) => {}
            });
            found
        }
    }
}

/// 捕まえた名前 `c` の仮引数の注釈: 本体での読みの静的な型が `int` / `float` / `bool` ならそれ、ほかは注釈なし（ハンドル）。
pub(super) fn capture_ann(body: &[Stmt], c: &str, annotations: &AstAnnotations) -> Option<String> {
    match capture_type(body, c, annotations)? {
        InferredType::Int => Some("int".to_string()),
        InferredType::Float => Some("float".to_string()),
        InferredType::Bool => Some("bool".to_string()),
        _ => None,
    }
}

/// 捕まえた名前 `c` の、本体での最初の読みの静的な型。
fn capture_type<'t>(body: &[Stmt], c: &str, annotations: &'t AstAnnotations) -> Option<&'t InferredType> {
    let mut found: Option<u32> = None;
    find_ident(body, c, &mut found);
    annotations.resolved_type(found?)
}

fn find_ident(stmts: &[Stmt], c: &str, found: &mut Option<u32>) {
    for s in stmts {
        if found.is_some() {
            return;
        }
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => find_ident_expr(e, c, found),
            StmtPart::Control(b) => find_ident(b, c, found),
            _ => {}
        });
    }
}

fn find_ident_expr(e: &Expr, c: &str, found: &mut Option<u32>) {
    if found.is_some() {
        return;
    }
    if let Expr::Ident { name, node_id, .. } = e {
        if name == c && *node_id != 0 {
            *found = Some(*node_id);
        }
        return;
    }
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => find_ident_expr(x, c, found),
        SubPart::Body(b) => find_ident(b, c, found),
        SubPart::ForTarget(_) => {}
    });
}

/// 捕まえた名前を呼び出しの引数・定義の時点の値として読む式。セルのポインタは `&x` の名前で書く（`gen_expr` の `Expr::Ident` が読む）。
pub(super) fn capture_ident(name: &str) -> Expr {
    Expr::Ident {
        name: name.to_string(),
        node_id: 0,
        konst: Default::default(),
        res: crate::ast::Resolution::Unresolved,
        span: crate::token::Span::unknown(),
    }
}

/// 持ち上げた関数の呼び出し `f(args)` を、`{外}${f}(args, 捕まえた名前..)` の形にする（呼び先の名前と引数）。
pub(super) fn lifted_call_parts(symbol: &str, captures: &[String], args: &[CallArg]) -> (Expr, Vec<CallArg>) {
    let mut all = args.to_vec();
    all.extend(captures.iter().map(|c| CallArg::Positional(capture_ident(c))));
    (capture_ident(symbol), all)
}

/// 関数ごとの、直接呼べる入れ子の `fn` の呼び名 → (シンボル, 引数の後ろに足す名前)。入れ子の `fn` 自身の表も持つ（再帰）。
pub(super) type LiftedCalls = HashMap<String, HashMap<String, (String, Vec<String>)>>;
