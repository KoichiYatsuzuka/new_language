// meta_expand/local_templates.rs — 関数・ブロックの中のテンプレートの `fn` / `gen` の具体化（open_bugs.md #36・利用者の決定 2026-12-26）。
//
//   fn outer(let k: int) -> int:             fn outer(let k: int) -> int:
//       fn add[T](let x: T) -> T:                fn add[T](let x: T) -> T: ..
//           return x + k                 →       fn add[int](let x: int) -> int: ..
//       return add[int](1)                       return add[int](1)            # 名前 `add[int]` の関数の呼び出し
//
// 具体化は、宣言のすぐ後ろに置く普通の入れ子の関数。値は外の関数が走るたびに作られ、外の変数を普通の入れ子の関数と同じく捕まえる。具体化を使う式は、
// その名前の読みに書き直す。
//
// - 具体化した文だけを歩く。最上位のテンプレートの中のものは、外側を具体化した写しの中で具体化する（`T` が決まってから）。
// - テンプレートの宣言は残す: 型検査が本体と、型引数を書かない使い方を見る。走らせる前に [`crate::nested_templates`] が消す。
// - 最上位のテンプレート（`monomorph.rs`）との違い: 宣言より前に書いた具体化を待たない（同じブロックの文なので、いつも宣言が見えている）。

use std::collections::HashMap;

use super::monomorph::{endless_instantiation, made_key, Mono, INSTANCE_DEPTH};
use crate::ast::{Expr, Param, Stmt};
use crate::ast_rewrite::{in_stmt, Rewriter};

/// 文 `st` の中の、関数・ブロックの中のテンプレートを具体化する。1 つでも作ったら真。
pub(super) fn instantiate_locals(m: &mut Mono, st: &mut Stmt) -> Result<bool, String> {
    if !m.has_locals {
        return Ok(false);
    }
    let mut pass = Locals { m, scopes: Vec::new(), members: false, chain: Vec::new(), made: false, failed: None };
    in_stmt(&mut pass, st);
    let made = pass.made;
    pass.failed.map_or(Ok(made), Err)
}

/// `stmts` のどこかに、関数・ブロックの中のテンプレートの `fn` / `gen` があるか（取り込んだモジュールの本体も見る）。
pub(super) fn declared_in(stmts: &[Stmt]) -> bool {
    stmts.iter().any(|s| crate::nested_templates::any_in(s))
}

/// 名前の見える範囲。
#[derive(Default)]
struct Scope {
    /// ここで束縛した名前。テンプレートなら [`Self::templates`] の添字
    names: HashMap<String, Option<usize>>,
    templates: Vec<Local>,
    /// ブロックの文から、束縛する名前を集めた
    scanned: bool,
    /// クラス・trait・protocol の本体（メンバーは名前だけでは見えない）
    members: bool,
}

/// ブロックで宣言したテンプレート。
struct Local {
    decl: Stmt,
    /// ブロックの何番目の文か
    at: usize,
    /// 作った（か、これから作る）具体化の [`made_key`] と名前
    made: HashMap<String, String>,
    /// これから作る具体化
    wanted: Vec<Wanted>,
}

struct Wanted {
    name: String,
    args: Vec<String>,
    /// この具体化を使った具体化の連鎖（外側から）
    chain: Vec<String>,
}

struct Locals<'m> {
    m: &'m mut Mono,
    scopes: Vec<Scope>,
    /// 次に入るブロックがクラスなどの本体
    members: bool,
    chain: Vec<String>,
    made: bool,
    failed: Option<String>,
}

impl Locals<'_> {
    /// `base[args]` が見えている範囲のテンプレートの具体化なら、作ることにして、その名前を返す。
    fn want(&mut self, base: &str, args: &[String]) -> Result<Option<String>, String> {
        let found = self.scopes.iter_mut().rev().find_map(|s| s.names.get(base).copied().map(|t| (s, t)));
        // 最上位のテンプレートか、同じ名前の別のもの（テンプレートの宣言を隠した変数）
        let Some((scope, Some(at))) = found else { return Ok(None) };
        let key = made_key(&self.m.names, base, args, &self.m.templates.module);
        let local = &mut scope.templates[at];
        if let Some(name) = local.made.get(&key) {
            return Ok(Some(name.clone()));
        }
        let name = crate::template_subst::instance_name(base, args);
        if self.chain.len() >= INSTANCE_DEPTH {
            return Err(endless_instantiation(&self.chain, &name));
        }
        local.made.insert(key, name.clone());
        local.wanted.push(Wanted { name: name.clone(), args: args.to_vec(), chain: self.chain.clone() });
        Ok(Some(name))
    }

    /// 式 `e` がテンプレートの具体化なら、その名前の読みにする。
    fn rewrite(&mut self, e: &mut Expr) {
        let Expr::TemplateInstantiate { base, type_args } = e else { return };
        let Expr::Ident { name, .. } = &**base else { return };
        if self.failed.is_some() {
            return;
        }
        match self.want(&name.clone(), &type_args.clone()) {
            Ok(None) => {}
            Ok(Some(inst)) => match &mut **base {
                Expr::Ident { name, .. } => {
                    *name = inst;
                    *e = std::mem::replace(&mut **base, Expr::None);
                }
                _ => unreachable!("checked above"),
            },
            Err(err) => self.failed = Some(err),
        }
    }

    /// 今のブロックのテンプレート `t` の具体化 `w` を作る。
    fn make(&mut self, t: usize, w: Wanted) -> Result<Stmt, String> {
        let decl = self.scopes.last().expect("called at the end of a block").templates[t].decl.clone();
        let mut inst = self.m.make_instance(&decl, &w.name, &w.args)?;
        crate::template_subst::mark_nested_statics(&mut inst, &w.args);
        self.made = true;
        let outer = std::mem::replace(&mut self.chain, w.chain);
        self.chain.push(w.name);
        in_stmt(self, &mut inst);
        self.chain = outer;
        Ok(inst)
    }
}

impl Rewriter for Locals<'_> {
    fn skips(&mut self, st: &Stmt) -> bool {
        self.failed.is_some() || matches!(st, Stmt::MetaDecorated { .. } | Stmt::MetaFnDef { .. }) || super::monomorph::has_type_params(st)
    }

    fn enter_type(&mut self, _def: &Stmt) {
        self.members = true;
    }

    fn block_in(&mut self) {
        let members = std::mem::take(&mut self.members);
        self.scopes.push(Scope { members, ..Scope::default() });
    }

    fn block_out(&mut self) {
        self.scopes.pop();
    }

    fn enter_fn(&mut self, params: &mut [Param], _body: &[Stmt]) {
        let names = params.iter().map(|p| (p.name.clone(), None)).collect();
        self.scopes.push(Scope { names, scanned: true, ..Scope::default() });
    }

    fn leave_fn(&mut self) {
        self.scopes.pop();
    }

    fn bind(&mut self, name: &mut String) {
        self.scopes.last_mut().expect("bind is called inside a block").names.insert(name.clone(), None);
    }

    fn before_stmt(&mut self, rest: &[Stmt]) {
        let scope = self.scopes.last_mut().expect("called inside a block");
        if std::mem::replace(&mut scope.scanned, true) || scope.members {
            return;
        }
        for (at, st) in rest.iter().enumerate() {
            if let Some(name) = crate::nested_templates::template_fn_name(st) {
                scope.names.insert(name.to_string(), Some(scope.templates.len()));
                scope.templates.push(Local { decl: st.clone(), at, made: HashMap::new(), wanted: Vec::new() });
            } else {
                crate::decl_names::each_declared_name(st, &mut |n, _, _| {
                    scope.names.entry(n.to_string()).or_insert(None);
                });
            }
        }
    }

    fn expr(&mut self, e: &mut Expr) {
        match e {
            Expr::Call { func, .. } => self.rewrite(func),
            e => self.rewrite(e),
        }
    }

    fn block_end(&mut self, stmts: &mut Vec<Stmt>) {
        let mut placed: Vec<Vec<Stmt>> = Vec::new();
        // 作った具体化の本体が、同じブロックの別の具体化を求めうる
        while self.failed.is_none() {
            let scope = self.scopes.last_mut().expect("called at the end of a block");
            placed.resize_with(scope.templates.len(), Vec::new);
            let Some((t, w)) = scope.templates.iter_mut().enumerate().find_map(|(t, l)| (!l.wanted.is_empty()).then(|| (t, l.wanted.remove(0))))
            else {
                break;
            };
            match self.make(t, w) {
                Ok(inst) => placed[t].push(inst),
                Err(e) => self.failed = Some(e),
            }
        }
        let scope = self.scopes.last().expect("called at the end of a block");
        for (l, insts) in scope.templates.iter().zip(placed).rev() {
            stmts.splice(l.at + 1..l.at + 1, insts);
        }
    }
}
