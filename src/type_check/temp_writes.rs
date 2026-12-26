// type_check/temp_writes.rs — その場で作った値（変数でない式）への書き込み（open_bugs.md #104）。
//
// 書き込み先のパスの根が変数なら、書き換えてよいかはその場で決まる（`path_is_mutable`）。根が呼び出しや入れ物のリテラル
// （`ident(ns).append(9)`・`touch([ns])`）なら、値が `let` の変数と同じものを指しうるかは、呼び先の本体を見ないと分からない。ここで
// 控えておき、全部の検査が済んでから確かめる（`refine/reach/results.rs`）。控えるものが無いプログラムでは、その検査は走らない。

use std::collections::{BTreeSet, HashMap, HashSet};

use super::errors::{MutabilityError, StaticTypeError, TypeErrorKind};
use super::types::InferredType;
use super::TypeChecker;
use crate::ast::{Expr, Stmt};
use crate::expr_walk::{self, SubPart};
use crate::token::Span;

/// その場で作った値への書き込み。
#[derive(Debug, Clone)]
pub(crate) struct TempWrite {
    pub(crate) expr: Expr,
    /// 中身を書き換えられない変数（見えるローカル変数と、式の中の大域の変数）
    pub(crate) names: BTreeSet<String>,
    /// 式の中の、書き換えられないものを通るパス（`p.items` の `items` が `let` のフィールド）の番号と書き方
    pub(crate) paths: HashMap<u32, String>,
    /// 要素やフィールドの中身まで書き換えうるか（`mut` の仮引数・`mut self`）。偽なら、値そのものだけ
    pub(crate) deep: bool,
    /// 書き込み方（エラーの文面）
    pub(crate) what: String,
    /// 書いたモジュール（入口は空）
    pub(crate) module: String,
    pub(crate) span: Option<Span>,
}

/// 控えた書き込みのエラーを足す。同じ文を何度も検査した（テンプレートの具体化ごと・trait の既定のメソッドの写しごと）分は 1 つにする。
pub(super) fn add_shared(errors: &mut Vec<StaticTypeError>, shared: Vec<StaticTypeError>) {
    let mut seen = HashSet::new();
    errors.extend(shared.into_iter().filter(|e| seen.insert(e.to_string())));
}

impl TypeChecker {
    /// `expr`（根が変数でない式）への書き込みを控える。`deep`: 要素やフィールドの中身まで書き換えうるか。
    pub(super) fn note_temp_write(&mut self, expr: &Expr, deep: bool, what: impl FnOnce() -> String, span: Option<Span>) {
        if Self::path_root_ident(expr).is_some() || self.surely_new(expr) {
            return;
        }
        // 入れ子の関数の結果は、式に出てこない変数（捕まえたもの）と同じものでもありうる
        let (mut names, mut paths) = (self.state.fixed_locals(), HashMap::new());
        self.fixed_in(expr, &mut names, &mut paths);
        let anchor = expr.anchor_span().cloned();
        let span = span.or_else(|| self.with_anchor(anchor, |c| c.fallback_span()));
        let module = self.registry.scopes.current_module().to_string();
        self.diags.note_temp_write(TempWrite { expr: expr.clone(), names, paths, deep, what: what(), module, span });
    }

    /// 根が変数でない式を、関数 `func` の `mut` の仮引数 `param` へ渡した。
    pub(super) fn note_mut_arg(&mut self, arg: &Expr, func: &str, param: &str) {
        self.note_temp_write(arg, true, || format!("passing it to the `mut` parameter '{param}' of '{func}'"), None);
    }

    /// 誰とも共有していないことが、呼び先を見なくても分かる式か（リテラル・コンストラクタ）。
    fn surely_new(&mut self, e: &Expr) -> bool {
        match e {
            Expr::Int(_) | Expr::Float(_) | Expr::ImaginaryLit(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None | Expr::Undefined => true,
            Expr::List(items, _) | Expr::Tuple(items) | Expr::Set(items) => items.iter().all(|i| self.surely_new(i.expr())),
            Expr::Dict(..) => true,
            Expr::Call { func, .. } => matches!(self.infer_quietly(func), InferredType::TypeValOf(_)),
            _ => false,
        }
    }

    /// 式の中の、中身を書き換えられない変数とパス。
    fn fixed_in(&mut self, e: &Expr, names: &mut BTreeSet<String>, paths: &mut HashMap<u32, String>) {
        match e {
            Expr::Ident { name, .. } => {
                if self.path_is_mutable(e) == Some(false) {
                    names.insert(name.clone());
                }
            }
            Expr::Attr { node_id, .. } if *node_id != 0 => {
                if let Some(ro) = self.readonly_on_path(e) {
                    paths.insert(*node_id, ro.shown());
                }
            }
            _ => {}
        }
        let (mut inner, mut bodies) = (Vec::new(), Vec::new());
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => inner.push(e),
            SubPart::Body(b) => bodies.push(b),
            SubPart::ForTarget(_) => {}
        });
        inner.into_iter().for_each(|e| self.fixed_in(e, names, paths));
        // 中で宣言した名前は、値を求めるときに中の宣言を先に引く
        for b in bodies {
            super::refine::each_expr(b, &mut |e| {
                if let Expr::Ident { .. } | Expr::Attr { .. } = e {
                    self.fixed_in(e, names, paths);
                }
            });
        }
    }

    /// 控えた書き込みのうち、`let` の値（かその中身）を書き換えうるもの。`stmts` は検査したプログラム。
    pub(super) fn shared_writes(&mut self, stmts: &[Stmt]) -> Vec<StaticTypeError> {
        let writes = self.diags.take_temp_writes();
        if writes.is_empty() {
            return Vec::new();
        }
        let found = super::refine::shared_sources(self, stmts, &writes);
        writes
            .into_iter()
            .zip(found)
            .filter_map(|(w, source)| {
                let kind = TypeErrorKind::Mutability(MutabilityError::WriteToSharedLet { what: w.what, source: source? });
                Some(StaticTypeError { kind, span: w.span })
            })
            .collect()
    }

    /// モジュール `module`（入口は空）の大域の変数 `name` の、中身を書き換えられるか。知らない名前・変数でない名前は `None`。
    pub(super) fn global_writable(&self, module: &str, name: &str) -> Option<bool> {
        match module {
            "" => self.lookup(name).map(|i| i.contents_mutable),
            m => self.module_attr_cache.get(m)?.get(name).map(|a| a.contents_mutable()),
        }
    }
}
