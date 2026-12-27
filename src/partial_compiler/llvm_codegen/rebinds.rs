// llvm_codegen/rebinds.rs — 引数の中の呼び出しが、レシーバの変数・フィールドに別の値を入れうるか（open_bugs.md の #167）。
//
// メソッドの呼び出しは、レシーバを読んでから引数を評価する（VM・CPython と同じ順）。生成コードの経路は引数 → レシーバの順に読むので、引数の呼び出しが
// レシーバに別の値を入れると、入れた後の値のメソッドを呼んでしまう。例:
//
//     fn next(mut self) -> int:
//         self.xs = []
//         return 5
//     self.xs.append(self.next())      # 足す先は、入れ直す前のリスト
//
// いつもレシーバを先に読むと、スロットのリストへ直接足す経路（`emit_slot_list_append`）が使えず遅くなる。そこで、引数の呼び出しからたどれる関数の本体が
// その名前に代入するときだけ先に読む（`expr/callee_first.rs`）。
//
// 判定は名前で閉じる（`readonly_fns.rs` と同じ考え方）: 本体に現れた名前（変数・属性）がこのモジュールの関数・メソッド・クラスの名前なら、呼ぶとみなす。
// 知らない関数（ほかのモジュールの関数・関数の値）の呼び出しは、このモジュールのどの関数も呼びうるとみなす。
// ⚠ 特殊メソッド（`a + b` の `__add__` など）の中の代入は見ない（`callee_first.rs` の `calls` も、演算子は呼び出しと数えない）。

use std::collections::{HashMap, HashSet};

use crate::ast::{Expr, Param, Stmt};
use crate::expr_walk::SubPart;
use crate::stmt_walk::StmtPart;
use crate::type_check::{names::BUILTIN_VALUE_METHODS, InferredType, TypeChecker};

use super::*;

/// 1 つの名前の関数（同じ名前の定義は全部合わせる）の本体に現れるもの。
#[derive(Default)]
struct Body {
    /// 代入する変数（本体が自分で宣言した変数は除く）
    vars: HashSet<String>,
    /// 代入する属性
    attrs: HashSet<String>,
    /// `self` の属性への代入（クラスの生成の `__init__` では、新しいインスタンスのもの）
    self_attrs: HashSet<String>,
    /// 読む名前（変数と属性）
    names: HashSet<String>,
    /// 宣言する変数
    declared: HashSet<String>,
    /// 要素を入れ替えるか（`x[i] = ..`・`pop` など、組み込みの入れ物を書き換えるメソッド）
    elements: bool,
    /// 知らない関数を呼ぶか
    unknown: bool,
}

/// モジュールの関数・クラスの名前 → 本体に現れるもの（クラスは `__init__` の本体）。
#[derive(Default)]
pub(super) struct Rebinds {
    fns: HashMap<String, Body>,
}

/// `n` が、組み込み関数か、組み込みの値のメソッドの名前か。
fn is_builtin_callee(n: &str) -> bool {
    use crate::vm::compiler::{VM_BUILTIN_KW_NAMES, VM_BUILTIN_NAMES};
    VM_BUILTIN_NAMES.contains(&n)
        || VM_BUILTIN_KW_NAMES.contains(&n)
        || BUILTIN_VALUE_METHODS.iter().any(|(_, ms)| ms.contains(&n))
        || crate::builtin_names::is_builtin_exception(n)
}

/// 呼び先 `callee` の本体が分からないか。
fn is_unknown(callee: Option<&str>, known: &HashSet<String>) -> bool {
    !callee.is_some_and(|n| known.contains(n) || is_builtin_callee(n))
}

/// 呼び先の名前（`f(..)` の `f`・`x.m(..)` の `m`）。
fn callee_name(func: &Expr) -> Option<&str> {
    match func {
        Expr::Ident { name, .. } => Some(name),
        Expr::Attr { attr, .. } => Some(attr),
        _ => None,
    }
}

impl Body {
    /// 式の中の名前と、知らない関数の呼び出しを集める。`known` は、このモジュールの関数・クラスの名前。
    fn expr(&mut self, e: &Expr, known: &HashSet<String>) {
        match e {
            Expr::Ident { name, .. } => {
                self.names.insert(name.clone());
            }
            Expr::Attr { attr, .. } | Expr::TraitAccess { attr, .. } => {
                self.names.insert(attr.clone());
            }
            Expr::Call { func, .. } => {
                let callee = callee_name(func);
                self.unknown |= is_unknown(callee, known);
                self.elements |= callee.is_some_and(|n| TypeChecker::MUTATING_COLLECTION_METHODS.contains(&n));
            }
            _ => {}
        }
        crate::expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => self.expr(x, known),
            SubPart::Body(b) => self.stmts(b, known),
            SubPart::ForTarget(n) => {
                self.declared.insert(n.to_string());
            }
        });
    }

    fn stmts(&mut self, body: &[Stmt], known: &HashSet<String>) {
        for st in body {
            if let Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, .. } | Stmt::AttrCompoundAssign { target: Expr::Attr { object, attr, .. }, .. } = st {
                let set = if ident_name(object) == Some("self") { &mut self.self_attrs } else { &mut self.attrs };
                set.insert(attr.clone());
            }
            // `x[i] = ..` / `x[i] += ..`
            self.elements |= matches!(st, Stmt::AttrAssign { target: Expr::Subscript { .. }, .. } | Stmt::AttrCompoundAssign { target: Expr::Subscript { .. }, .. });
            crate::decl_names::each_declared_name(st, &mut |n, _, _| {
                self.declared.insert(n.to_string());
            });
            crate::stmt_walk::each_subpart(st, &mut |p| match p {
                StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.expr(e, known),
                StmtPart::Control(b) | StmtPart::AsyncBody(b) => self.stmts(b, known),
                // `x = ..` / `x += ..` / `freeze x`
                StmtPart::TargetName(n) => {
                    self.vars.insert(n.to_string());
                }
                StmtPart::ForTarget(n) | StmtPart::ExceptAlias(n) => {
                    self.declared.insert(n.to_string());
                }
                // 入れ子の関数は、名前を呼んだときに別にたどる（`Rebinds::add`）。別のモジュールの本体は見えない
                StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::TypeBody(_) | StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
            });
        }
    }
}

/// `stmts` の中の関数・メソッド・クラスの定義（入れ子を含む）を `f`（名前・仮引数・本体・クラスの生成か）に渡す。
fn each_def<'a>(stmts: &'a [Stmt], f: &mut dyn FnMut(&'a str, &'a [Param], &'a [Stmt], bool)) {
    for st in stmts {
        match st {
            Stmt::FnDef { name, params, body, .. } | Stmt::GenDef { name, params, body, .. } => f(name, params, body, false),
            Stmt::ClassDef { name, body, .. } => {
                let mut has_init = false;
                for m in body {
                    if let Stmt::FnDef { name: m, params, body, .. } = m {
                        if m == "__init__" {
                            has_init = true;
                            f(name, params, body, true);
                        }
                    }
                }
                if !has_init {
                    f(name, &[], &[], true);
                }
            }
            _ => {}
        }
        crate::stmt_walk::each_subpart(st, &mut |p| match p {
            StmtPart::Control(b) | StmtPart::AsyncBody(b) | StmtPart::GenBody(b) | StmtPart::TypeBody(b) | StmtPart::FnBody { body: b, .. } => {
                each_def(b, f)
            }
            // 式の中の本体（ブロック式）に関数の定義があれば、その名前は知らない関数として扱う
            StmtPart::Expr(_) | StmtPart::MatchPattern(_) => {}
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
            StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
        });
    }
}

impl Rebinds {
    /// モジュールの本体 `stmts` の関数を調べる。
    pub(super) fn of_module(stmts: &[Stmt]) -> Self {
        let mut known = HashSet::new();
        each_def(stmts, &mut |n, _, _, _| {
            known.insert(n.to_string());
        });
        let mut fns: HashMap<String, Body> = HashMap::new();
        each_def(stmts, &mut |name, params, body, constructs| {
            let mut b = Body::default();
            b.stmts(body, &known);
            b.declared.extend(params.iter().map(|p| p.name.clone()));
            let all = fns.entry(name.to_string()).or_default();
            all.vars.extend(b.vars.into_iter().filter(|n| !b.declared.contains(n)));
            all.attrs.extend(b.attrs);
            if !constructs {
                all.attrs.extend(b.self_attrs);
            }
            all.names.extend(b.names);
            all.elements |= b.elements;
            all.unknown |= b.unknown;
        });
        Self { fns }
    }

    /// `args` を評価すると、レシーバの経路 `path` を読んだ値が変わりうるか。`shares(e)` は、知らない関数に渡す式 `e` から、ほかのモジュールの関数が
    /// インスタンスに届くか（届けば、そのフィールドに代入できる）。
    fn may_change(&self, path: &Path, args: &[CallArg], shares: &dyn Fn(&Expr) -> bool) -> bool {
        let known: HashSet<String> = self.fns.keys().cloned().collect();
        let mut start = Body::default();
        args.iter().for_each(|a| start.expr(a.expr(), &known));
        let changes = |b: &Body| {
            path.var.is_some_and(|v| b.vars.contains(v)) || path.attrs.iter().any(|a| b.attrs.contains(*a)) || path.element && b.elements
        };
        if start.unknown {
            let handed = || args.iter().any(|a| unknown_call_gets(a.expr(), &known, shares));
            return self.fns.values().any(changes) || (!path.attrs.is_empty() || path.element) && handed();
        }
        let mut seen: HashSet<&str> = HashSet::new();
        let mut todo: Vec<&str> = start.names.iter().map(String::as_str).collect();
        while let Some(n) = todo.pop() {
            let Some((n, b)) = self.fns.get_key_value(n) else { continue };
            if !seen.insert(n) {
                continue;
            }
            // 本体の中の知らない関数は、何を渡したかまでは見ない
            if changes(b) || b.unknown && (!path.attrs.is_empty() || path.element || self.fns.values().any(changes)) {
                return true;
            }
            todo.extend(b.names.iter().map(String::as_str));
        }
        false
    }
}

/// `e` の中の、知らない関数の呼び出しのどれかが、`shares` に当てはまる引数かレシーバを受け取るか。
fn unknown_call_gets(e: &Expr, known: &HashSet<String>, shares: &dyn Fn(&Expr) -> bool) -> bool {
    if let Expr::Call { func, args, .. } = e {
        if is_unknown(callee_name(func), known) {
            let on = match &**func {
                Expr::Attr { object, .. } => shares(object),
                Expr::Ident { .. } => false,
                _ => true,
            };
            if on || args.iter().any(|a| shares(a.expr())) {
                return true;
            }
        }
    }
    let mut found = false;
    crate::expr_walk::each_subpart(e, &mut |p| match p {
        SubPart::Plain(x) | SubPart::Control(x) | SubPart::MatchPattern(x) => found |= unknown_call_gets(x, known, shares),
        SubPart::Body(_) => found = true,
        SubPart::ForTarget(_) => {}
    });
    found
}

/// レシーバの式 `x.f[i].g` を分けたもの。
#[derive(Default)]
struct Path<'e> {
    /// 根の変数（関数の外からも代入できるものだけ）
    var: Option<&'e str>,
    attrs: Vec<&'e str>,
    /// 添字があるか
    element: bool,
}

impl GenCtx<'_> {
    /// 引数 `args` の中の呼び出しが、レシーバ（か呼び先の変数）`e` に別の値を入れうるか。
    pub(super) fn args_may_rebind(&self, e: &Expr, args: &[CallArg]) -> bool {
        let mut path = Path::default();
        let mut at = e;
        loop {
            match at {
                Expr::Attr { object, attr, .. } => {
                    path.attrs.push(attr);
                    at = object;
                }
                Expr::Subscript { object, .. } => {
                    path.element = true;
                    at = object;
                }
                // 関数のローカル（捕まえられていない変数）には、ほかの関数から代入できない
                Expr::Ident { name, .. } => {
                    path.var = Some(name.as_str()).filter(|n| self.place_of(n).is_some());
                    break;
                }
                _ => return false,
            }
        }
        if path.var.is_none() && path.attrs.is_empty() && !path.element {
            return false;
        }
        let shares = |x: &Expr| {
            use InferredType as T;
            !matches!(x, Expr::Int(_) | Expr::Float(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None)
                && !matches!(
                    self.static_type(x),
                    Some(T::Int | T::UInt | T::Float | T::Bool | T::Str | T::Complex | T::Bytes | T::None | T::Namespace(..) | T::PyNamespace(..))
                )
        };
        self.rebinds.may_change(&path, args, &shares)
    }
}
