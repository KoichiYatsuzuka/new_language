// llvm_codegen/lift.rs — 入れ子の `fn` を、捕まえた値を引数に足したモジュールの内部関数へ持ち上げる（speed_plan.md 2-24）。
//
// 外の関数の本体にある `fn f(..)` が次の全部を満たすなら、`f` を `{外のシンボル}${f}` という内部関数（仮引数 = `f` の仮引数 +
// 捕まえた名前）としてコンパイルし、`f(args)` を `{外}${f}(args, 捕まえた名前..)` の直接呼び出しにする（`GenCtx::lifted_call`）。
// - 捕まえる外の名前が全部、書き換えられない束縛（`let` / `const` / `mut` でない仮引数）で、`for` / `except` の変数でない。書き換え
//   られないので、定義した時点の値（VM のクロージャが写す値）と呼ぶ時点の値は同じ
// - `f` を、位置引数だけで仮引数と同じ数の直接の呼び出し（`f(..)`）にしか使わない（値として渡す・返す・束縛し直す形は無い）。
//   `f` 自身の中の再帰も同じ。ほかの入れ子の `fn` の中からは使わない
// - `f` はテンプレート・抽象・静的でなく、既定値・可変長の仮引数を持たない。外の関数の中で `f` と同じ名前を、ほかに束縛しない
// どれか 1 つでも満たさない入れ子の `fn` があれば、外の関数は今までどおり（丸ごと VM）。⚠ VM と型検査は何も変わらない。
// 持ち上げた関数は `.arc` の公開の表に載せない（VM からは呼べない）。

use std::collections::{HashMap, HashSet};

use crate::ast::{CallArg, Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::{AstAnnotations, InferredType};

/// 持ち上げた入れ子の `fn` 1 つ。
pub(super) struct Lifted<'a> {
    /// 入れ子の `fn` の名前（外の本体での呼び名）
    pub(super) name: &'a str,
    /// 内部関数のシンボル（`{外}${name}`）
    pub(super) symbol: String,
    /// `f` の仮引数に、捕まえた名前の仮引数（`let`・静的な型が数なら注釈つき）を足したもの
    pub(super) params: Vec<Param>,
    /// 捕まえた名前（仮引数の後ろの並び）
    pub(super) captures: Vec<String>,
    pub(super) return_type: Option<&'a str>,
    pub(super) body: &'a [Stmt],
}

/// 外の関数（シンボル `outer`・仮引数 `params`・本体 `body`）の入れ子の `fn` を全部持ち上げられるなら、その並び。入れ子の `fn` が
/// 無いなら `Ok(None)`、1 つでも持ち上げられないなら、その理由（`--compile` が出す・full_compile_plan.md 5-1）。
pub(super) fn lift_nested_fns<'a>(
    outer: &str,
    params: &[Param],
    body: &'a [Stmt],
    annotations: &AstAnnotations,
) -> Result<Option<Vec<Lifted<'a>>>, String> {
    let mut defs: Vec<&'a Stmt> = Vec::new();
    collect_defs(body, &mut defs);
    // ブロック式の中の定義など、上で辿らない所にある定義（と `gen`）があれば持ち上げない
    if defs.is_empty() && count_defs(body) == 0 {
        return Ok(None);
    }
    if count_defs(body) != defs.len() {
        return Err("a nested `fn` / `gen` inside an expression or a nested `gen`".to_string());
    }
    let names: Vec<&str> = defs.iter().filter_map(|d| match d {
        Stmt::FnDef { name, .. } => Some(name.as_str()),
        _ => None,
    }).collect();
    let unique: HashSet<&str> = names.iter().copied().collect();
    if names.len() != defs.len() || unique.len() != names.len() {
        return Err("a nested `gen`, or two nested `fn` of the same name".to_string());
    }
    let outer_names = crate::interpreter::fn_own_names(params, body);
    let mutability = crate::vm::compiler::binding_mutability(params, body);
    let mut loop_names: HashSet<String> = HashSet::new();
    frame_bound_loop_names(body, &mut loop_names);
    let mut out = Vec::new();
    for d in &defs {
        let Stmt::FnDef { name, template_params, params: fparams, return_type, body: fbody, is_abstract, is_static, is_class_method, decorators, .. } = d else {
            return Err("a nested `gen`".to_string());
        };
        if !template_params.is_empty() || *is_abstract || *is_static || *is_class_method || !decorators.is_empty()
            || fparams.iter().any(|p| p.variadic || p.default.is_some())
        {
            return Err(format!("'{name}' is a template / static / decorated, or has a default or variadic parameter"));
        }
        // 同じ名前の外の変数・仮引数があれば、どちらを指すかを読み分けない
        if params.iter().any(|p| p.name == *name) || mutability.contains_key(name.as_str()) && !is_only_def(body, name) {
            return Err(format!("'{name}' is also the name of a parameter or another variable"));
        }
        let own = crate::interpreter::fn_own_names(fparams, fbody);
        if own.contains(name.as_str()) {
            return Err(format!("'{name}' binds its own name inside"));
        }
        // 定義が見えない所（定義のブロックの外・定義より前）で同じ名前を使えば、それは外側の束縛（組み込み・大域）
        if used_where_hidden(body, d, name) {
            return Err(format!("'{name}' is used where its definition is not visible"));
        }
        let mut referenced: HashSet<String> = HashSet::new();
        crate::interpreter::collect_referenced_names(fbody, &mut referenced);
        let mut captures: Vec<String> = referenced
            .into_iter()
            .filter(|n| !own.contains(n) && n != name && outer_names.contains(n))
            .collect();
        captures.sort();
        // ほかの入れ子の `fn` を呼ぶ・捕まえる形は持ち上げない（その関数の捕まえた値が要る）
        if captures.iter().any(|c| unique.contains(c.as_str())) {
            return Err(format!("'{name}' calls or captures another nested `fn`"));
        }
        // 捕まえるのは書き換えられない束縛だけ（表に無い名前は VM と同じく `mut` とみなす）
        if let Some(c) = captures.iter().find(|c| mutability.get(*c).copied().unwrap_or(true) || loop_names.contains(*c)) {
            return Err(format!("'{name}' captures '{c}', which can change (a `mut` variable or a loop / except variable)"));
        }
        let n = fparams.len();
        // `f` の使い方: 外の本体と自分の本体では直接の呼び出しだけ、ほかの入れ子の `fn` では使わない
        if !uses_ok(body, name, n, name) || !uses_ok(fbody, name, n, name) {
            return Err(format!("'{name}' is used as a value (not only called directly)"));
        }
        let mut lifted_params = fparams.clone();
        for c in &captures {
            lifted_params.push(Param {
                name: c.clone(),
                mutable: false,
                type_ann: capture_ann(fbody, c, annotations),
                default: None,
                variadic: false,
            });
        }
        out.push(Lifted {
            name: name.as_str(),
            symbol: format!("{outer}${name}"),
            params: lifted_params,
            captures,
            return_type: return_type.as_deref(),
            body: fbody,
        });
    }
    Ok(Some(out))
}

/// `body` の中で、入れ子の定義 `def`（名前 `name`）が見えない所に `name` が現れるか。見えるのは、`def` と同じブロックの `def` から後ろだけ。
/// ⚠ 以前は確かめず、`if c: fn float(..)` の後の `float(1)` が、組み込みでなく入れ子の `float` を呼んでいた（full_compile_plan.md 2-2）。
fn used_where_hidden(body: &[Stmt], def: &Stmt, name: &str) -> bool {
    count_visible(body, def, name) != Some(count_names(body, name))
}

/// 定義 `def` が見える文（`def` を直接含むブロックの、`def` から後ろ）に `name` が現れる数。`def` が無ければ `None`。
fn count_visible(body: &[Stmt], def: &Stmt, name: &str) -> Option<usize> {
    if let Some(i) = body.iter().position(|s| std::ptr::eq(s, def)) {
        return Some(count_names(&body[i..], name));
    }
    body.iter().find_map(|s| {
        let mut found = None;
        crate::stmt_walk::each_subpart(s, &mut |part| {
            if let (None, StmtPart::Control(b)) = (found, part) {
                found = count_visible(b, def, name);
            }
        });
        found
    })
}

/// 文の並びの中に、識別子の式 `name` が現れる数（入れ子の `fn` の本体を含む）。
fn count_names(stmts: &[Stmt], name: &str) -> usize {
    fn in_expr(e: &Expr, name: &str) -> usize {
        let mut n = usize::from(matches!(e, Expr::Ident { name: x, .. } if x == name));
        crate::expr_walk::each_subpart(e, &mut |part| match part {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => n += in_expr(x, name),
            SubPart::Body(b) => n += count_names(b, name),
            SubPart::ForTarget(_) => {}
        });
        n
    }
    let mut n = 0;
    for s in stmts {
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => n += in_expr(e, name),
            StmtPart::Control(b) | StmtPart::FnBody { body: b, .. } | StmtPart::GenBody(b) | StmtPart::TypeBody(b)
            | StmtPart::ProtocolBody(b) | StmtPart::ModuleBody(b) | StmtPart::AsyncBody(b) => n += count_names(b, name),
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
        });
    }
    n
}

/// 外の本体の、同じフレームの入れ子の定義（`fn` / `gen`）。制御構文の本体へは降り、式の中と定義の本体へは降りない。
fn collect_defs<'a>(stmts: &'a [Stmt], out: &mut Vec<&'a Stmt>) {
    for s in stmts {
        match s {
            Stmt::FnDef { .. } | Stmt::GenDef { .. } => out.push(s),
            Stmt::If { branches, else_body, .. } => {
                for (_, b) in branches {
                    collect_defs(b, out);
                }
                if let Some(b) = else_body {
                    collect_defs(b, out);
                }
            }
            Stmt::While { body, .. } | Stmt::For { body, .. } => collect_defs(body, out),
            Stmt::Block(b) => collect_defs(b, out),
            Stmt::Match { arms, .. } => {
                for a in arms {
                    collect_defs(&a.body, out);
                }
            }
            Stmt::Try { body, handlers, finally_body, .. } => {
                collect_defs(body, out);
                for h in handlers {
                    collect_defs(&h.body, out);
                }
                if let Some(b) = finally_body {
                    collect_defs(b, out);
                }
            }
            _ => {}
        }
    }
}

/// 同じフレームの入れ子の定義（`fn` / `gen`・クラスなど）の数を、式の中も含めて数える（[`collect_defs`] が取りこぼした所を見つける）。
fn count_defs(stmts: &[Stmt]) -> usize {
    let mut n = 0;
    for s in stmts {
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => n += count_defs_expr(e),
            StmtPart::Control(b) => n += count_defs(b),
            StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::TypeBody(_) | StmtPart::ProtocolBody(_)
            | StmtPart::ModuleBody(_) | StmtPart::AsyncBody(_) => n += 1,
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
        });
    }
    n
}

fn count_defs_expr(e: &Expr) -> usize {
    let mut n = 0;
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => n += count_defs_expr(x),
        SubPart::Body(b) => n += count_defs(b),
        SubPart::ForTarget(_) => {}
    });
    n
}

/// 外の本体の `for` の変数と `except .. as` の別名（同じフレーム）。
fn frame_bound_loop_names(stmts: &[Stmt], out: &mut HashSet<String>) {
    for s in stmts {
        crate::stmt_walk::each_subpart(s, &mut |part| match part {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => expr_loop_names(e, out),
            StmtPart::Control(b) => frame_bound_loop_names(b, out),
            StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) => {
                out.insert(n.to_string());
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

fn expr_loop_names(e: &Expr, out: &mut HashSet<String>) {
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => expr_loop_names(x, out),
        SubPart::Body(b) => frame_bound_loop_names(b, out),
        SubPart::ForTarget(n) => {
            out.insert(n.to_string());
        }
    });
}

/// `name` を束縛するのが、`name` の `fn` の定義 1 つだけか（`binding_mutability` の表に定義の名前が載るので、ほかの束縛と見分ける）。
fn is_only_def(body: &[Stmt], name: &str) -> bool {
    let mut n = 0;
    count_bindings(body, name, &mut n);
    n == 1
}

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
                if expr_binds(e, name) {
                    *n += 2;
                }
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

/// 式の中（ブロック式の本体・内包の変数）で `name` を束縛するか。
fn expr_binds(e: &Expr, name: &str) -> bool {
    let mut found = false;
    crate::expr_walk::each_subpart(e, &mut |part| match part {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => found |= expr_binds(x, name),
        SubPart::Body(b) => {
            let mut k = 0;
            count_bindings(b, name, &mut k);
            found |= k > 0;
        }
        SubPart::ForTarget(t) => found |= t == name,
    });
    found
}

/// 本体 `stmts` が `name` を使うのは、位置引数だけで `n` 個の直接の呼び出し（`name(..)`）だけか。入れ子の定義の本体の中では、
/// その定義が `own`（持ち上げる `fn` 自身）なら同じ規則、ほかの定義なら使わないこと。
fn uses_ok(stmts: &[Stmt], name: &str, n: usize, own: &str) -> bool {
    let mut ok = true;
    for s in stmts {
        if !ok {
            break;
        }
        // 自分の定義の本体は `lift_nested_fns` が別に見る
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
fn capture_ann(body: &[Stmt], c: &str, annotations: &AstAnnotations) -> Option<String> {
    let mut found: Option<u32> = None;
    find_ident(body, c, &mut found);
    let ty = annotations.resolved_type(found?)?;
    match ty {
        InferredType::Int => Some("int".to_string()),
        InferredType::Float => Some("float".to_string()),
        InferredType::Bool => Some("bool".to_string()),
        _ => None,
    }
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

/// 持ち上げた関数の呼び出し `f(args)` を、`{外}${f}(args, 捕まえた名前..)` の形にする（呼び先の名前と引数）。
pub(super) fn lifted_call_parts(symbol: &str, captures: &[String], args: &[CallArg]) -> (Expr, Vec<CallArg>) {
    let ident = |name: &str| Expr::Ident {
        name: name.to_string(),
        node_id: 0,
        konst: Default::default(),
        res: crate::ast::Resolution::Unresolved,
        span: crate::token::Span::unknown(),
    };
    let mut all = args.to_vec();
    all.extend(captures.iter().map(|c| CallArg::Positional(ident(c))));
    (ident(symbol), all)
}

/// 関数ごとの、持ち上げた入れ子の `fn` の呼び名 → (シンボル, 捕まえた名前)。持ち上げた関数自身の表も持つ（再帰）。
pub(super) type LiftedCalls = HashMap<String, HashMap<String, (String, Vec<String>)>>;
