// type_check/temp_writes.rs — その場で作った値（変数でない式）への書き込み（open_bugs.md #104）。
//
// 書き込み先のパスの根が変数なら、書き換えてよいかはその場で決まる（`path_is_mutable`）。根が呼び出しや入れ物のリテラル
// （`ident(ns).append(9)`・`touch([ns])`）なら、値が `let` の変数と同じものを指しうるかは、呼び先の本体を見ないと分からない。ここで
// 控えておき、全部の検査が済んでから確かめる（`refine/reach/results.rs`）。控えるものが無いプログラムでは、その検査は走らない。
//
// イテレータと関数の値は、変数で受けても写さない。それを受けた変数には値を作った式を覚えておき（[`Origin`]）、変数を通した書き込みは、変数をその式に
// 置き換えて確かめる（open_bugs.md の #182）。例: `mut g = each_of(nn)` の後の `next(g).append(9)` は `next(each_of(nn)).append(9)`、
// `mut push = c.get().append` の後の `push(3)` は `c.get().append(3)`、`let f = make()` の後の `f().append(9)` は `make()().append(9)`。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use super::errors::{MutabilityError, StaticTypeError, TypeErrorKind};
use super::types::InferredType;
use super::TypeChecker;
use crate::ast::{CallArg, Expr, Stmt};
use crate::expr_walk::{self, SubPart};
use crate::token::Span;
use crate::walk_mut::{each_expr_part_mut, PartMut};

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

/// 写さずに受けた変数の、値を作った式（`VarInfo::origins`）。
#[derive(Debug, Clone)]
pub(crate) struct Origin {
    expr: Expr,
    /// 式を書いた所で、中身を書き換えられない変数とパス（[`TempWrite::names`] / [`TempWrite::paths`]）
    names: BTreeSet<String>,
    paths: HashMap<u32, String>,
    /// レシーバを書き換えるメソッドを値として取り出した式（`c.get().append`）なら、そのレシーバ・メソッドの名前・中身まで書き換えうるか
    writes: Option<(Expr, String, bool)>,
}

/// これより大きい式は覚えない（`g = wrap(g)` を重ねると、置き換えるたびに大きくなる）。
const MAX_ORIGIN_NODES: usize = 400;

/// 式の大きさ（部分式の数）。
fn nodes(e: &Expr) -> usize {
    let mut n = 1;
    expr_walk::each_subpart(e, &mut |p| match p {
        SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => n += nodes(e),
        SubPart::Body(b) => super::refine::each_expr(b, &mut |_| n += 1),
        SubPart::ForTarget(_) => {}
    });
    n
}

/// `e` の中の変数の読みを `with` の答えに置き換える（`None` はそのまま。式の中の文の本体は見ない）。
fn replace_vars(e: &mut Expr, with: &mut dyn FnMut(&str) -> Option<Expr>) {
    if let Expr::Ident { name, .. } = e {
        if let Some(x) = with(name) {
            *e = x;
        }
        return;
    }
    each_expr_part_mut(e, &mut |p| match p {
        PartMut::Expr(x) => replace_vars(x, with),
        PartMut::Body(_) => {}
    });
}

/// 控えた書き込みのエラーを足す。同じ文を何度も検査した（テンプレートの具体化ごと・trait の既定のメソッドの写しごと）分は 1 つにする。
pub(super) fn add_shared(errors: &mut Vec<StaticTypeError>, shared: Vec<StaticTypeError>) {
    let mut seen = HashSet::new();
    errors.extend(shared.into_iter().filter(|e| seen.insert(e.to_string())));
}

impl TypeChecker {
    /// `expr`（根が変数でない式）への書き込みを控える。`deep`: 要素やフィールドの中身まで書き換えうるか。
    pub(super) fn note_temp_write(&mut self, expr: &Expr, deep: bool, what: impl FnOnce() -> String, span: Option<Span>) {
        // 根が書き換えられない変数なら、もうエラーにしてある
        let by_var = Self::path_root_ident(expr).is_some();
        if by_var && self.path_is_mutable(expr) == Some(false) || self.surely_new(expr) {
            return;
        }
        let made = self.expand(expr, None);
        if by_var && made.is_empty() {
            return;
        }
        // 入れ子の関数の結果は、式に出てこない変数（捕まえたもの）と同じものでもありうる
        let (mut names, mut paths) = (self.state.fixed_locals(), HashMap::new());
        self.fixed_in(expr, &mut names, &mut paths);
        let anchor = expr.anchor_span().cloned();
        let span = span.or_else(|| self.with_anchor(anchor, |c| c.fallback_span()));
        let module = self.registry.scopes.current_module().to_string();
        let what = what();
        let note = |c: &mut Self, expr: Expr, names: BTreeSet<String>, paths: HashMap<u32, String>| {
            c.diags.note_temp_write(TempWrite { expr, names, paths, deep, what: what.clone(), module: module.clone(), span: span.clone() });
        };
        if made.is_empty() {
            return note(self, expr.clone(), names, paths);
        }
        for o in made {
            let (names, paths) = (names.union(&o.names).cloned().collect(), paths.clone().into_iter().chain(o.paths).collect());
            note(self, o.expr, names, paths);
        }
    }

    // ── 写さずに受けた変数 ──────────────────────────────────────────────────────

    /// `e` の中の、値を作った式を覚えている変数（[`Origin`]）を、その式に置き換えたもの。変数が複数の式から来うるなら、その数だけ。
    /// 置き換えるものが無ければ空。`skip` は置き換えない変数。
    fn expand(&self, e: &Expr, skip: Option<&str>) -> Vec<Origin> {
        let mut out = Vec::new();
        let mut most = 1;
        let mut k = 0;
        while k < most {
            let (mut expr, mut names, mut paths) = (e.clone(), BTreeSet::new(), HashMap::new());
            let mut found = false;
            replace_vars(&mut expr, &mut |name| {
                let from = &self.lookup(name)?.origins;
                let o = from.get(k).or(from.last()).filter(|_| Some(name) != skip)?;
                most = most.max(from.len());
                found = true;
                names.extend(o.names.iter().cloned());
                paths.extend(o.paths.iter().map(|(k, v)| (*k, v.clone())));
                Some(o.expr.clone())
            });
            if !found {
                return Vec::new();
            }
            out.push(Origin { expr, names, paths, writes: None });
            k += 1;
        }
        out
    }

    /// 変数を根とする式で、その変数が値を作った式を覚えているか（書き換えられる変数でも、書き込みを控える）。
    pub(super) fn held(&self, e: &Expr) -> bool {
        Self::path_root_ident(e).and_then(|n| self.lookup(n)).is_some_and(|i| !i.origins.is_empty())
    }

    /// `name` に `value`（型 `ty`）を入れるとき、変数に覚えさせる式。写す値・その場で決まる値なら空。
    pub(super) fn origins_of(&mut self, name: &str, value: &Expr, ty: &InferredType) -> Vec<Rc<Origin>> {
        match ty {
            InferredType::IteratorOf(_) => self.made_by(value, name, None),
            InferredType::Function { .. } => {
                // 関数の名前そのものは、書いた所で呼び先が分かる
                let writes = match value {
                    Expr::Attr { object, attr, .. } => self.mutator_of(object, attr).map(|deep| ((**object).clone(), attr.clone(), deep)),
                    _ => None,
                };
                self.made_by(value, name, writes)
            }
            _ => Vec::new(),
        }
    }

    fn made_by(&mut self, value: &Expr, name: &str, writes: Option<(Expr, String, bool)>) -> Vec<Rc<Origin>> {
        let (mut names, mut paths) = (BTreeSet::new(), HashMap::new());
        self.fixed_in(value, &mut names, &mut paths);
        let mut made = self.expand(value, Some(name));
        if made.is_empty() {
            made.push(Origin { expr: value.clone(), names: BTreeSet::new(), paths: HashMap::new(), writes: None });
        }
        made.into_iter()
            .filter(|o| nodes(&o.expr) <= MAX_ORIGIN_NODES)
            .map(|mut o| {
                o.names.extend(names.iter().cloned());
                o.paths.extend(paths.iter().map(|(k, v)| (*k, v.clone())));
                if let (Some((_, method, deep)), Expr::Attr { object, .. }) = (&writes, &o.expr) {
                    o.writes = Some(((**object).clone(), method.clone(), *deep));
                }
                Rc::new(o)
            })
            .collect()
    }

    /// `iter`（型 `ty`）が要素を写さずに渡すイテレータなら、要素を取り出す式（`next(iter)`）。
    pub(super) fn iterated_origins(&mut self, iter: &Expr, ty: &InferredType) -> Vec<Rc<Origin>> {
        if !matches!(ty, InferredType::IteratorOf(_)) {
            return Vec::new();
        }
        let next = Expr::Ident { name: "next".to_string(), span: Span::unknown(), res: Default::default(), node_id: 0, konst: Default::default() };
        let item = Expr::Call { func: Box::new(next), args: vec![CallArg::Positional(iter.clone())], span: Span::unknown(), cache: Default::default(), node_id: 0 };
        self.made_by(&item, "", None)
    }

    /// `object.attr` が、レシーバの中身を書き換えるメソッドなら、要素やフィールドの中身まで書き換えうるか。
    fn mutator_of(&mut self, object: &Expr, attr: &str) -> Option<bool> {
        let ty = self.infer_quietly(object);
        if Self::is_mutable_collection(&ty) {
            return Self::MUTATING_COLLECTION_METHODS.contains(&attr).then_some(false);
        }
        let InferredType::NamedInstance(class) = ty else { return None };
        self.method_mutates_self(&class, attr).then_some(true)
    }

    /// 変数 `name` に入れた、レシーバを書き換えるメソッド（`mut push = c.get().append`）を呼んだ。
    pub(super) fn note_held_method_call(&mut self, name: &str, span: &Span) {
        let origins = self.lookup(name).map(|i| i.origins.clone()).unwrap_or_default();
        for o in origins {
            let Some((object, method, deep)) = &o.writes else { continue };
            // 根が変数なら、関数の型の `mutates_immutable` が見る
            if Self::path_root_ident(object).is_some() || self.surely_new(object) {
                continue;
            }
            let mut names = self.state.fixed_locals();
            names.extend(o.names.iter().cloned());
            let module = self.registry.scopes.current_module().to_string();
            let what = format!("calling '{method}' on it (through '{name}')");
            self.diags.note_temp_write(TempWrite {
                expr: object.clone(),
                names,
                paths: o.paths.clone(),
                deep: *deep,
                what,
                module,
                span: Some(span.clone()),
            });
        }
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
                let function = matches!(self.lookup(name).map(|i| &i.ty), Some(InferredType::Function { .. }));
                if !function && self.path_is_mutable(e) == Some(false) {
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
