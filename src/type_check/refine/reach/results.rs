// type_check/refine/reach/results.rs — 式の値が、`let` の値（かその中身）と同じものを指しうるか（open_bugs.md #104）。
//
// `fn ident(let x: list[int]) -> list[int]: return x` の結果は、渡した `let` の値そのもの。その場で書き換えると（`ident(ns).append(9)`）
// `ns` が変わるので、静的エラーにする（利用者の決定 2026-12-26）。変数で受ければ写すので、`mut ys = ident(ns)` の後の書き換えはよい。
//
// 書き換えは型検査が見つけて控える（[`TempWrite`]）。ここは、その式がどの `let` の値から来うるかを、呼び先の本体をたどって求める。
// 関数 1 つにつき、結果がどの仮引数（か外側の `let`）と同じものを指しうるかを 1 度だけまとめる（[`Origins`]・再帰は増えなくなるまで繰り返す）。
//
// - 写すもの: コンストラクタ・`mut` の束縛・格納・内包表記・`.copy()`・辞書のリテラル
// - 写さないもの: `return` / `yield`・リストとタプルのリテラル・要素やフィールドの読み・組み込みの関数の多く
// - 本体の分からない呼び先（関数の値・`@装飾子` の付いた関数）は、引数の型の中に結果の型がありうれば、同じものを指しうるとみなす

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use super::{arg_exprs, builtin_value, callee_expr, flat, inert, inert_ann, receiver, Reach, Target};
use crate::ast::{BinOp, CallArg, DepExpr, Expr, FieldKind, Param, Stmt, TupleTarget};
use crate::decl_names::{each_declared_name, DeclOrigin};
use crate::expr_walk::{self, SubPart};
use crate::stmt_walk::{self, StmtPart};
use crate::type_check::refine::effects::root_name;
use crate::type_check::refine::sigs::{qualify, ClassInfo, FnInfo};
use crate::type_check::temp_writes::TempWrite;
use crate::type_check::types::InferredType as T;

/// 値の出どころ。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Src {
    /// 関数の、書き換えられない仮引数（番号）。`true` なら、その要素
    Param(usize, bool),
    /// 入れ子の関数が捕まえた、書き換えられない変数。`true` なら、その要素
    Captured(String, bool),
    /// 書き換えられない変数・メンバー（エラーに出す書き方）
    Fixed(String),
}

impl Src {
    fn element(self) -> Src {
        match self {
            Src::Param(i, _) => Src::Param(i, true),
            Src::Captured(n, _) => Src::Captured(n, true),
            Src::Fixed(n) => Src::Fixed(n),
        }
    }
}

/// 式の値が何と同じものを指しうるか。
#[derive(Debug, Clone, Default, PartialEq)]
struct Origins {
    /// 値そのもの（かそれを含むもの）
    whole: BTreeSet<Src>,
    /// 値は新しいが、その要素
    inner: BTreeSet<Src>,
}

impl Origins {
    fn of(s: Src) -> Origins {
        Origins { whole: BTreeSet::from([s]), inner: BTreeSet::new() }
    }

    fn is_empty(&self) -> bool {
        self.whole.is_empty() && self.inner.is_empty()
    }

    fn add(&mut self, other: Origins) {
        self.whole.extend(other.whole);
        self.inner.extend(other.inner);
    }

    fn and(mut self, other: Origins) -> Origins {
        self.add(other);
        self
    }

    /// 要素（かフィールド）を取り出した値。
    fn element(self) -> Origins {
        Origins { whole: self.whole.into_iter().map(Src::element).chain(self.inner.iter().cloned()).collect(), inner: self.inner }
    }

    /// 値を要素に持つ、新しい入れ物。
    fn contents(self) -> Origins {
        Origins { whole: BTreeSet::new(), inner: self.whole.into_iter().chain(self.inner).collect() }
    }

    /// 値そのものとも、その要素とも同じでありうる。
    fn any(self) -> Origins {
        let all: BTreeSet<Src> = self.whole.into_iter().chain(self.inner).collect();
        Origins { whole: all.clone(), inner: all }
    }
}

/// 見えている変数。
struct Var {
    name: String,
    flow: Origins,
    /// 呼び出しが戻った後も残るもの（`mut` の仮引数）か、その要素か。その `let` のフィールドは、呼んだ側からも書き換えられない
    outlives: bool,
}

/// 式を読む所。
struct Scope<'s> {
    module: &'s str,
    vars: Vec<Var>,
    /// 外側の関数の変数 → 書き換えられないか
    captured: Rc<HashMap<String, bool>>,
    /// 書き換えの式なら、それ
    site: Option<&'s TempWrite>,
}

impl Scope<'_> {
    fn push(&mut self, name: &str, flow: Origins, outlives: bool) {
        self.vars.push(Var { name: name.to_string(), flow, outlives });
    }

    fn var(&self, name: &str) -> Option<&Var> {
        self.vars.iter().rev().find(|v| v.name == name)
    }
}

/// 引数の渡し方。
enum Slot {
    Pos,
    Named(String),
    /// `... = a, b`
    Tail,
    /// `*xs` / `**d`（どの仮引数に入るかは分からない）
    Spread,
}

struct Arg {
    slot: Slot,
    flow: Origins,
    ty: Option<T>,
}

#[derive(Clone, Copy, PartialEq)]
enum Exit {
    Return,
    Yield,
    Block,
}

/// 関数の定義のある所。
struct Place<'a> {
    module: &'a str,
    captured: Rc<HashMap<String, bool>>,
}

/// モジュールの大域の変数の中身を書き換えられるか（知らない名前は `None`）。
pub(in crate::type_check) type Writable<'r> = &'r dyn Fn(&str, &str) -> Option<bool>;

pub(in crate::type_check) struct Results<'r, 'a> {
    reach: &'r Reach<'a>,
    writable: Writable<'r>,
    places: HashMap<*const Stmt, Place<'a>>,
    /// 最上位の `gen`（修飾名）と、クラスの `gen` メソッド（`クラス::名前`）
    gens: HashMap<String, Vec<&'a Stmt>>,
    /// 入れ子の `fn` / `gen`（モジュールと名前）
    nested: HashMap<(&'a str, &'a str), Vec<&'a Stmt>>,
    /// 求めた関数（求める順と、いま分かっている結果）
    asked: RefCell<Vec<&'a Stmt>>,
    known: RefCell<HashMap<*const Stmt, Origins>>,
    grew: Cell<bool>,
}

impl<'r, 'a> Results<'r, 'a> {
    pub(in crate::type_check) fn new(reach: &'r Reach<'a>, modules: &'a [(String, &'a [Stmt])], writable: Writable<'r>) -> Self {
        let mut r = Results {
            reach,
            writable,
            places: HashMap::new(),
            gens: HashMap::new(),
            nested: HashMap::new(),
            asked: RefCell::default(),
            known: RefCell::default(),
            grew: Cell::new(false),
        };
        for (module, body) in modules {
            r.collect(module, body, None, &Rc::default(), 0);
        }
        r
    }

    /// `body` の中の関数の定義を集める。`class`: クラスの本体なら、その修飾名。
    fn collect(&mut self, module: &'a str, body: &'a [Stmt], class: Option<&str>, outer: &Rc<HashMap<String, bool>>, depth: u32) {
        let mut defs = Vec::new();
        defs_in(body, &mut |s| defs.push(s));
        for s in defs {
            let (name, params, inner) = match s {
                Stmt::FnDef { name, params, body, .. } => (name, params, body),
                Stmt::GenDef { name, params, body, .. } => (name, params, body),
                Stmt::ClassDef { name, body, .. } => {
                    let q = self.reach.tables.declared_name(module, name);
                    self.collect(module, body, Some(&q), outer, depth);
                    continue;
                }
                _ => continue,
            };
            self.places.insert(s, Place { module, captured: Rc::clone(outer) });
            match (s, class) {
                _ if depth > 0 => self.nested.entry((module, name)).or_default().push(s),
                (Stmt::GenDef { .. }, Some(c)) => self.gens.entry(format!("{c}::{name}")).or_default().push(s),
                (Stmt::GenDef { .. }, None) => self.gens.entry(qualify(module, name)).or_default().push(s),
                _ => {}
            }
            let mut seen = (**outer).clone();
            seen.extend(params.iter().map(|p| (p.name.clone(), !p.mutable)));
            fixed_names(inner, &mut seen);
            self.collect(module, inner, None, &Rc::new(seen), depth + 1);
        }
    }

    // ── 答え ────────────────────────────────────────────────────────────────

    /// 書き換え `w` が書き換えうる、書き換えられないもの。
    pub(in crate::type_check) fn fixed_by(&self, w: &TempWrite) -> Option<String> {
        self.settle(|r| r.at_site(w))
    }

    fn at_site(&self, w: &TempWrite) -> Option<String> {
        let mut sc = Scope { module: &w.module, vars: Vec::new(), captured: Rc::default(), site: Some(w) };
        let flow = self.eval(&mut sc, &w.expr);
        let hit = |ss: &BTreeSet<Src>| ss.iter().find_map(|s| if let Src::Fixed(n) = s { Some(n.clone()) } else { None });
        hit(&flow.whole).or_else(|| hit(&flow.inner).filter(|_| w.deep))
    }

    /// `ask` の答えを、呼び先のまとめが増えなくなるまで繰り返して求める。
    fn settle<R>(&self, ask: impl Fn(&Self) -> R) -> R {
        loop {
            self.grew.set(false);
            let out = ask(self);
            if !self.grew.get() {
                return out;
            }
            while self.grew.replace(false) {
                self.compute_all();
            }
        }
    }

    fn compute_all(&self) {
        let mut i = 0;
        loop {
            // 計算の途中で、呼び先が後ろに増える
            let Some(def) = self.asked.borrow().get(i).copied() else { return };
            let new = self.compute(def);
            let old = self.known.borrow_mut().insert(def, new.clone());
            if old.as_ref() != Some(&new) {
                self.grew.set(true);
            }
            i += 1;
        }
    }

    // ── 関数のまとめ ──────────────────────────────────────────────────────────

    /// 関数・ジェネレータ `def` の結果。
    fn summary(&self, def: &'a Stmt) -> Origins {
        if let Some(f) = self.known.borrow().get(&(def as *const Stmt)) {
            return f.clone();
        }
        self.known.borrow_mut().insert(def, Origins::default());
        self.asked.borrow_mut().push(def);
        self.grew.set(true);
        Origins::default()
    }

    fn compute(&self, def: &Stmt) -> Origins {
        let (Stmt::FnDef { params, body, return_type: ret, .. } | Stmt::GenDef { params, body, yield_type: ret, .. }) = def else {
            return Origins::default();
        };
        if ret.as_ref().is_some_and(|r| inert_ann(Some(r)) && !returns_function(r)) {
            return Origins::default();
        }
        let Some(place) = self.places.get(&(def as *const Stmt)) else { return Origins::default() };
        let mut sc = Scope { module: place.module, vars: Vec::new(), captured: Rc::clone(&place.captured), site: None };
        for (i, p) in params.iter().enumerate() {
            let flow = match p.mutable {
                true => Origins::default(),
                false => Origins::of(Src::Param(i, false)),
            };
            match p.variadic {
                true => sc.push("local::args", flow.contents(), false),
                false => sc.push(&p.name, flow, p.mutable),
            }
        }
        let mut out = Origins::default();
        self.walk(&mut sc, body, &mut |exit, flow| match exit {
            Exit::Return => out.add(flow),
            Exit::Yield => out.add(flow.contents()),
            Exit::Block => {}
        });
        out
    }

    // ── 文 ──────────────────────────────────────────────────────────────────

    /// 本体を歩き、`return` / `yield` / `block_return` の値を `out` に渡す（入れ子の関数の本体は含まない）。
    fn walk(&self, sc: &mut Scope, body: &[Stmt], out: &mut dyn FnMut(Exit, Origins)) {
        let mark = sc.vars.len();
        body.iter().for_each(|s| self.step(sc, s, out));
        sc.vars.truncate(mark);
    }

    fn step(&self, sc: &mut Scope, s: &Stmt, out: &mut dyn FnMut(Exit, Origins)) {
        if let Stmt::For { targets, mut_targets, iter, body, .. } = s {
            self.exits_in(sc, iter, out);
            return self.looped(sc, targets, *mut_targets, iter, |r, sc| r.walk(sc, body, out));
        }
        let mut alias = None;
        stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.exits_in(sc, e, out),
            StmtPart::Control(b) => {
                let mark = sc.vars.len();
                if let Some(n) = alias.take() {
                    sc.push(n, Origins::default(), false);
                }
                self.walk(sc, b, out);
                sc.vars.truncate(mark);
            }
            StmtPart::ExceptAlias(n) => alias = Some(n),
            // 別のフレーム・型の宣言・別のモジュール
            StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::AsyncBody(_) => {}
            StmtPart::TypeBody(_) | StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
            // `for` は上で見た。`target <- async` は名前を作らない
            StmtPart::ForTarget(_) | StmtPart::TargetName(_) => {}
        });
        match s {
            Stmt::Return(Some(e), _) => out(Exit::Return, self.eval(sc, e)),
            Stmt::Yield(e, _) => out(Exit::Yield, self.eval(sc, e)),
            Stmt::BlockReturn(e, _) => out(Exit::Block, self.eval(sc, e)),
            Stmt::Let(n, _, e, _) | Stmt::Const(n, _, e, _) => {
                let flow = self.eval(sc, e);
                sc.push(n, flow, false);
            }
            Stmt::LetTuple { targets, value, .. } => {
                let flow = self.eval(sc, value).element();
                for t in targets {
                    match t {
                        TupleTarget::Let(n) | TupleTarget::Bare(n) => sc.push(n, flow.clone(), false),
                        TupleTarget::Mut(n) => sc.push(n, Origins::default(), false),
                        TupleTarget::Wildcard => {}
                    }
                }
            }
            // 深い写しに付け替える
            Stmt::Freeze(n, _) => sc.push(n, Origins::default(), false),
            // `mut` は写す。関数・型・取り込んだ名前は、書き換えられるものを指さない
            s => each_declared_name(s, &mut |n, _, _| sc.push(n, Origins::default(), false)),
        }
    }

    /// `for targets in iter` の変数の見える所で `f` を走らせる。
    fn looped<'s>(&self, sc: &mut Scope<'s>, targets: &[String], copies: bool, iter: &Expr, f: impl FnOnce(&Self, &mut Scope<'s>)) {
        let mark = sc.vars.len();
        // `for mut x in xs` は要素を写す
        let flow = if copies { Origins::default() } else { self.eval(sc, iter).element() };
        let outlives = !copies && self.outlives(sc, iter);
        targets.iter().for_each(|n| sc.push(n, flow.clone(), outlives));
        f(self, sc);
        sc.vars.truncate(mark);
    }

    /// 式の中の文から、`return` / `yield` を渡す（`block_return` は、その式の値になる）。
    fn exits_in(&self, sc: &mut Scope, e: &Expr, out: &mut dyn FnMut(Exit, Origins)) {
        if let Expr::ForExpr { targets, mut_targets, iter, body, .. } = e {
            self.exits_in(sc, iter, out);
            return self.looped(sc, targets, *mut_targets, iter, |r, sc| {
                r.walk(sc, body, &mut |exit, flow| if exit != Exit::Block { out(exit, flow) });
            });
        }
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => self.exits_in(sc, e, out),
            SubPart::Body(b) => self.walk(sc, b, &mut |exit, flow| if exit != Exit::Block { out(exit, flow) }),
            SubPart::ForTarget(_) => {}
        });
    }

    // ── 式 ──────────────────────────────────────────────────────────────────

    fn eval(&self, sc: &mut Scope, e: &Expr) -> Origins {
        let ty = self.reach.type_at(e);
        if matches!(ty, Some(T::Function { .. })) {
            return self.result_of(sc, e);
        }
        if ty.is_some_and(|t| self.fixed_type(t)) {
            return Origins::default();
        }
        let mut flow = self.value_of(sc, e);
        // 要素が書き換えられない入れ物は、要素が同じでも変わらない
        if ty.is_some_and(flat) {
            flow.inner.clear();
        }
        flow
    }

    /// 関数の値 `f` を呼んだ結果。関数の値は書き換えられないので、[`Origins`] には呼んだ結果の出どころを入れる（引数から来る分は除く:
    /// 呼ぶ所で、渡した引数から求める）。例: `ns` を返す入れ子の関数を返す `make()` の値は、`ns`（open_bugs.md の #182）。
    fn result_of(&self, sc: &mut Scope, f: &Expr) -> Origins {
        let recv = match callee_expr(f) {
            Expr::Attr { .. } | Expr::TraitAccess { .. } => Some(self.arg(sc, Slot::Pos, receiver(f))),
            _ => None,
        };
        match self.reach.target(sc.module, f) {
            Target::Value => match f {
                Expr::Ident { name, .. } if sc.var(name).is_none() && !sc.captured.contains_key(name) => Origins::default(),
                _ => self.value_of(sc, f),
            },
            t => self.run(sc, t, f, recv, Vec::new(), None),
        }
    }

    /// 書き換えられない値の型か（`enum` のメンバーも）。
    fn fixed_type(&self, t: &T) -> bool {
        inert(t) || matches!(t, T::NamedInstance(n) if self.reach.reg.enum_members(n).is_some())
    }

    fn all<'e>(&self, sc: &mut Scope, es: impl Iterator<Item = &'e Expr>) -> Origins {
        es.fold(Origins::default(), |acc, e| acc.and(self.eval(sc, e)))
    }

    fn value_of(&self, sc: &mut Scope, e: &Expr) -> Origins {
        match e {
            Expr::Ident { name, .. } => self.name(sc, name),
            Expr::LocalVar(n) if n == "args" => self.name(sc, "local::args"),
            Expr::Attr { object, attr, .. } | Expr::TraitAccess { object, attr, .. } => {
                let written = match e {
                    Expr::TraitAccess { trait_name, .. } => format!("{}::{attr}", self.reach.tables.resolve_in(sc.module, trait_name)),
                    _ => attr.clone(),
                };
                let frozen = sc.site.and_then(|w| w.paths.get(&e.node_id()?));
                if let Some(shown) = frozen {
                    return Origins::of(Src::Fixed(shown.clone()));
                }
                let flow = self.eval(sc, object).element();
                match self.fixed_member(sc, object, &written, flow.is_empty()) {
                    Some(shown) => flow.and(Origins::of(Src::Fixed(shown))),
                    None => flow,
                }
            }
            Expr::Subscript { object, index, .. } => {
                let recv = self.reach.type_at(object);
                if let Some(c) = recv.and_then(|t| self.reach.class_of(t)) {
                    return self.method(sc, c, "__getitem__", object, &[index], e);
                }
                let flow = self.eval(sc, object);
                match &**index {
                    // 要素は同じものの、新しいリスト
                    Expr::Slice { .. } => flow.contents(),
                    _ => flow.element(),
                }
            }
            Expr::List(items, _) | Expr::Tuple(items) | Expr::Set(items) => self.all(sc, items.iter().map(|i| i.expr())).contents(),
            Expr::BinOp { op, left, right, .. } => self.operator(sc, op, left, right, e),
            Expr::MustBe { expr, .. } => self.eval(sc, expr),
            Expr::Dep(d) => match &**d {
                DepExpr::Assume { value, .. } => self.eval(sc, value),
                DepExpr::ValueArgs { .. } => Origins::default(),
            },
            // `__cast__` の返すもの。Arrow の入れ物と `new_type` の値は `=>` で別のものにできない（実行時の `TypeError`）
            Expr::Cast { object, .. } => match self.reach.type_at(object).is_some_and(builtin_value) {
                true => Origins::default(),
                false => {
                    let arg = self.arg(sc, Slot::Pos, object);
                    self.by_type(&[arg], self.reach.type_at(e))
                }
            },
            Expr::UnaryOp { operand, .. } => match self.reach.type_at(operand).and_then(|t| self.reach.class_of(t)) {
                Some(_) => {
                    let arg = self.arg(sc, Slot::Pos, operand);
                    self.by_type(&[arg], self.reach.type_at(e))
                }
                None => Origins::default(),
            },
            Expr::Call { func, args, .. } => self.call(sc, func, args, e),
            // `loop_yield` で積む値は写す
            Expr::ForExpr { targets, mut_targets, iter, body, .. } => {
                let mut flow = Origins::default();
                self.looped(sc, targets, *mut_targets, iter, |r, sc| r.walk(sc, body, &mut |exit, f| if exit == Exit::Block { flow.add(f) }));
                flow
            }
            Expr::Block { .. } | Expr::IfExpr { .. } | Expr::MatchExpr { .. } | Expr::WhileExpr { .. } => {
                let mut flow = Origins::default();
                expr_walk::each_subpart(e, &mut |p| {
                    if let SubPart::Body(b) = p {
                        self.walk(sc, b, &mut |exit, f| if exit == Exit::Block { flow.add(f) });
                    }
                });
                flow
            }
            // 辞書のリテラルは値を写す
            Expr::Dict(..) => Origins::default(),
            // 数・文字列・型・関数などの、書き換えられない値
            Expr::Int(_) | Expr::Float(_) | Expr::ImaginaryLit(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None | Expr::Undefined => Origins::default(),
            Expr::IsType { .. } | Expr::Slice { .. } | Expr::TemplateInstantiate { .. } | Expr::LocalVar(_) => Origins::default(),
            // メタ関数の中だけの式（展開すると無くなる）
            Expr::CodeBlock(_) | Expr::MetaInfo(_) => Origins::default(),
            _ => Origins::default(),
        }
    }

    /// 変数の値。
    fn name(&self, sc: &Scope, name: &str) -> Origins {
        if let Some(v) = sc.var(name) {
            return v.flow.clone();
        }
        let fixed = || Origins::of(Src::Fixed(name.to_string()));
        if let Some(w) = sc.site {
            return if w.names.contains(name) { fixed() } else { Origins::default() };
        }
        match sc.captured.get(name) {
            Some(true) => Origins::of(Src::Captured(name.to_string(), false)),
            Some(false) => Origins::default(),
            None if (self.writable)(sc.module, name) == Some(false) => match sc.module {
                "" => fixed(),
                m => Origins::of(Src::Fixed(format!("{m}.{name}"))),
            },
            None => Origins::default(),
        }
    }

    /// `object.attr` が書き換えられないメンバーなら、その書き方。`fresh`: `object` は `let` の値と同じものではない。
    fn fixed_member(&self, sc: &Scope, object: &Expr, attr: &str, fresh: bool) -> Option<String> {
        let ty = self.reach.type_at(object)?;
        if let T::Namespace(_, _, vars) = ty {
            return vars.attrs.get(attr).filter(|a| !a.contents_mutable()).map(|_| format!("{}.{attr}", vars.name));
        }
        let ty = if let T::TypeValOf(t) = ty { t } else { ty };
        let of_trait = || self.reach.tables.ifaces.get(&*crate::module_path::shown_type(&ty.to_string()));
        let class = self.reach.class_of(ty).or_else(of_trait)?;
        let field = class.fields.get(attr)?;
        let fixed = match field.kind {
            FieldKind::Const => true,
            // 呼び出しが戻ると残らないもののフィールドは、だれも読まない
            FieldKind::Let => fresh && self.outlives(sc, object),
            FieldKind::Mut | FieldKind::StaticMut => false,
        };
        fixed.then(|| format!("{}.{attr}", class.name))
    }

    /// 値が、呼び出しの戻った後も残るものか（`mut` の仮引数・外側の変数と、その中身）。
    fn outlives(&self, sc: &Scope, e: &Expr) -> bool {
        root_name(e).is_some_and(|n| sc.var(n).is_none_or(|v| v.outlives))
    }

    // ── 呼び出し ──────────────────────────────────────────────────────────────

    fn arg(&self, sc: &mut Scope, slot: Slot, e: &Expr) -> Arg {
        Arg { slot, flow: self.eval(sc, e), ty: self.reach.type_of(e) }
    }

    fn call(&self, sc: &mut Scope, func: &Expr, args: &[CallArg], e: &Expr) -> Origins {
        let rt = self.reach.type_at(e);
        let target = self.reach.target(sc.module, func);
        // 作るときに引数を写す
        if matches!(target, Target::Class(_)) {
            return Origins::default();
        }
        let mut given: Vec<Arg> = Vec::new();
        for a in args {
            for x in arg_exprs(a) {
                let slot = match a {
                    CallArg::Positional(_) => Slot::Pos,
                    CallArg::Keyword { name, .. } => Slot::Named(name.clone()),
                    CallArg::Variadic(_) => Slot::Tail,
                    CallArg::Spread(_) | CallArg::KwSpread(_) | CallArg::VariadicSpread(_) => Slot::Spread,
                };
                given.push(self.arg(sc, slot, x));
            }
        }
        // `x.m(..)` のレシーバ
        let recv = match callee_expr(func) {
            Expr::Attr { .. } | Expr::TraitAccess { .. } => Some(self.arg(sc, Slot::Pos, receiver(func))),
            _ => None,
        };
        let gens = self.gens_of(sc.module, func);
        if !gens.is_empty() {
            return self.each(sc, gens.iter().map(|(g, bound)| (*g, *bound)), recv.as_ref(), &given);
        }
        match target {
            Target::Builtin(n) if n == "map" => {
                let mapped = args.first().and_then(|a| arg_exprs(a).first());
                let items: Vec<Arg> = given.drain(..).skip(1).map(|a| Arg { slot: Slot::Pos, flow: a.flow.element(), ty: None }).collect();
                match mapped {
                    Some(f) => {
                        let t = self.reach.target(sc.module, f);
                        self.run(sc, t, f, None, items, None).contents()
                    }
                    None => Origins::default(),
                }
            }
            t => self.run(sc, t, func, recv, given, rt),
        }
    }

    fn run(&self, sc: &mut Scope, target: Target, func: &Expr, recv: Option<Arg>, args: Vec<Arg>, rt: Option<&T>) -> Origins {
        match target {
            Target::Fns(fs, bound) => fs.iter().fold(Origins::default(), |acc, f| acc.and(self.run_fn(sc, f, bound, recv.as_ref(), &args, rt))),
            Target::Class(_) => Origins::default(),
            Target::Nested(n) => match self.nested.get(&(sc.module, n.as_str())) {
                Some(defs) => self.each(sc, defs.iter().map(|d| (*d, false)), None, &args),
                None => self.by_type(&args, rt),
            },
            Target::Builtin(n) => self.builtin(&n, args, rt),
            Target::Method(m) => self.builtin_method(&m, recv.into_iter().chain(args).collect(), rt),
            Target::Value => {
                // 渡していない値（捕まえた変数・束縛したレシーバ）を返す関数の値は、型からは分からない
                let recv = recv.filter(|_| !matches!(callee_expr(func), Expr::Ident { .. }));
                let all: Vec<Arg> = recv.into_iter().chain(args).collect();
                let held = if matches!(func, Expr::Attr { .. } | Expr::TraitAccess { .. }) { Origins::default() } else { self.result_of(sc, func) };
                self.by_type(&all, rt).and(held)
            }
        }
    }

    fn run_fn(&self, sc: &mut Scope, f: &Rc<FnInfo>, bound: bool, recv: Option<&Arg>, args: &[Arg], rt: Option<&T>) -> Origins {
        if f.open {
            if let Some(fs) = self.reach.tables.implementers(f) {
                return fs.iter().fold(Origins::default(), |acc, g| acc.and(self.run_fn(sc, g, bound, recv, args, rt)));
            }
        }
        match self.reach.defs.get(&Rc::as_ptr(f)) {
            Some(def) if !f.open => self.each(sc, std::iter::once((*def, bound && !f.is_static)), recv, args),
            // 本体が無い
            _ => {
                let all: Vec<&Arg> = recv.into_iter().chain(args).collect();
                self.by_type(&all, rt)
            }
        }
    }

    /// 本体のある関数 `defs`（`true` なら、先頭の仮引数はレシーバ）のどれかを呼んだ結果。
    fn each(&self, sc: &mut Scope, defs: impl Iterator<Item = (&'a Stmt, bool)>, recv: Option<&Arg>, args: &[Arg]) -> Origins {
        defs.fold(Origins::default(), |acc, (def, bound)| {
            let flow = self.summary(def);
            if flow.is_empty() {
                return acc;
            }
            let given = self.bind(def, recv.filter(|_| bound), usize::from(bound), args);
            let part = |f: Origins, item: bool| if item { f.element() } else { f };
            let of = |s: &Src| match s {
                Src::Param(i, item) => part(given.get(*i).cloned().unwrap_or_default(), *item),
                // 捕まえた変数を、宣言した関数の中から見る
                Src::Captured(n, item) => part(self.name(sc, n), *item),
                Src::Fixed(_) => Origins::of(s.clone()),
            };
            let whole = flow.whole.iter().fold(Origins::default(), |acc, s| acc.and(of(s)));
            let inner = flow.inner.iter().fold(Origins::default(), |acc, s| acc.and(of(s)));
            acc.and(whole).and(inner.contents())
        })
    }

    /// 仮引数ごとに、渡したもの。
    fn bind(&self, def: &Stmt, recv: Option<&Arg>, skip: usize, args: &[Arg]) -> Vec<Origins> {
        let (Stmt::FnDef { params, .. } | Stmt::GenDef { params, .. }) = def else { return Vec::new() };
        let mut out: Vec<Option<Origins>> = vec![None; params.len()];
        if let (Some(r), Some(first)) = (recv, out.first_mut()) {
            *first = Some(r.flow.clone());
        }
        let tail = params.iter().position(|p| p.variadic);
        let mut spread = Origins::default();
        let mut next = skip;
        for a in args {
            let at = match &a.slot {
                Slot::Pos => {
                    next += 1;
                    Some(next - 1).filter(|i| *i < params.len()).or(tail)
                }
                Slot::Named(n) => params.iter().position(|p| p.name == *n),
                Slot::Tail => tail,
                Slot::Spread => {
                    spread.add(a.flow.clone().element());
                    None
                }
            };
            if let Some(i) = at {
                out[i].get_or_insert_default().add(a.flow.clone());
            }
        }
        let default = |p: &Param| match (&p.default, self.places.get(&(def as *const Stmt))) {
            (Some(e), Some(at)) => self.eval(&mut Scope { module: at.module, vars: Vec::new(), captured: Rc::clone(&at.captured), site: None }, e),
            _ => Origins::default(),
        };
        out.into_iter().zip(params).map(|(f, p)| f.unwrap_or_else(|| default(p).and(spread.clone()))).collect()
    }

    /// 呼び先が `gen` なら、その定義（`true` なら、先頭の仮引数はレシーバ）。
    fn gens_of(&self, module: &str, func: &Expr) -> Vec<(&'a Stmt, bool)> {
        let list = |defs: Option<&Vec<&'a Stmt>>, bound: bool| -> Vec<(&'a Stmt, bool)> {
            defs.into_iter().flatten().filter(|d| matches!(d, Stmt::GenDef { .. })).map(|d| (*d, bound)).collect()
        };
        let tables = self.reach.tables;
        match callee_expr(func) {
            Expr::Ident { name, .. } => {
                let found = list(self.nested.get(&(module, name.as_str())), false);
                if found.is_empty() { list(self.gens.get(&tables.resolve_in(module, name)), false) } else { found }
            }
            Expr::Attr { object, attr, .. } | Expr::TraitAccess { object, attr, .. } => {
                if let Some(path) = super::super::eval::dotted(object) {
                    let found = list(self.gens.get(&tables.resolve_in(module, &format!("{path}.{attr}"))), false);
                    if !found.is_empty() {
                        return found;
                    }
                }
                let ty = self.reach.type_at(object);
                if let Some(c) = ty.and_then(|t| self.reach.class_of(t)) {
                    return list(self.gens.get(&format!("{}::{attr}", c.name)), true);
                }
                // trait・protocol の値: それを実装しうるクラスのどれか
                if ty.is_none_or(|t| builtin_value(t) || self.fixed_type(t)) {
                    return Vec::new();
                }
                let suffix = format!("::{attr}");
                self.gens.iter().filter(|(q, _)| q.ends_with(&suffix)).flat_map(|(_, ds)| list(Some(ds), true)).collect()
            }
            Expr::TemplateInstantiate { base, type_args } => {
                let written = super::super::eval::template_spelling(base, type_args);
                list(self.gens.get(&tables.resolve_in(module, &written)), false)
            }
            _ => Vec::new(),
        }
    }

    /// 特殊メソッド `name` を呼んだ結果。
    fn method(&self, sc: &mut Scope, class: &Rc<ClassInfo>, name: &str, object: &Expr, args: &[&Expr], e: &Expr) -> Origins {
        let recv = self.arg(sc, Slot::Pos, object);
        let args: Vec<Arg> = args.iter().map(|a| self.arg(sc, Slot::Pos, a)).collect();
        let fs = class.methods.get(name).into_iter().flatten();
        fs.fold(Origins::default(), |acc, f| acc.and(self.run_fn(sc, f, true, Some(&recv), &args, self.reach.type_at(e))))
    }

    fn operator(&self, sc: &mut Scope, op: &BinOp, left: &Expr, right: &Expr, e: &Expr) -> Origins {
        if matches!(op, BinOp::And | BinOp::Or) {
            return self.eval(sc, left).and(self.eval(sc, right));
        }
        let class = |x: &Expr| self.reach.type_at(x).and_then(|t| self.reach.class_of(t)).cloned();
        let Some((forward, reflected)) = op.dunder_pair() else {
            // 比較の結果は真偽値（特殊メソッドの返すものも、型が分からなければ書き換えられない）
            return Origins::default();
        };
        let has = |c: &Option<Rc<ClassInfo>>, m: &str| c.clone().filter(|c| c.methods.contains_key(m));
        if let Some(c) = has(&class(left), forward) {
            return self.method(sc, &c, forward, left, &[right], e);
        }
        if let Some(c) = has(&class(right), reflected) {
            return self.method(sc, &c, reflected, right, &[left], e);
        }
        // `xs + ys` は、要素が同じものの新しいリスト
        self.eval(sc, left).and(self.eval(sc, right)).contents()
    }

    /// 組み込みの関数 `name` の結果。
    fn builtin(&self, name: &str, args: Vec<Arg>, rt: Option<&T>) -> Origins {
        let named = |a: &Arg, n: &str| matches!(&a.slot, Slot::Named(k) if k == n);
        let default = |args: &[Arg]| args.iter().filter(|a| named(a, "default")).fold(Origins::default(), |acc, a| acc.and(a.flow.clone()));
        let items = |args: &[Arg], from: usize| -> Vec<Origins> {
            let value = |a: &Arg| match a.slot {
                Slot::Pos | Slot::Tail => Some(a.flow.clone()),
                Slot::Spread => Some(a.flow.clone().element()),
                Slot::Named(_) => None,
            };
            args.iter().filter_map(value).skip(from).collect()
        };
        let sum = |fs: Vec<Origins>| fs.into_iter().fold(Origins::default(), Origins::and);
        match name {
            // 要素は同じものの、新しい入れ物
            "list" | "tuple" | "sorted" | "reversed" | "iter" | "set" | "frozenset" | "enumerate" | "zip" => sum(items(&args, 0)).contents(),
            "filter" => sum(items(&args, 1)).contents(),
            "next" | "getattr" => {
                let mut fs = items(&args, 0).into_iter();
                let first = fs.next().unwrap_or_default().element();
                sum(fs.collect()).and(first).and(default(&args))
            }
            "max" | "min" => {
                let fs = items(&args, 0);
                let one = fs.len() == 1 && !args.iter().any(|a| matches!(a.slot, Slot::Spread));
                (if one { sum(fs).element() } else { sum(fs) }).and(default(&args))
            }
            // 足した結果は新しい。足すものが無ければ `start` そのもの
            "sum" => sum(items(&args, 1)).and(args.iter().filter(|a| named(a, "start")).fold(Origins::default(), |acc, a| acc.and(a.flow.clone()))),
            // 値を写す
            "dict" => Origins::default(),
            "Ok" | "Err" => sum(items(&args, 0)).contents(),
            _ => self.by_type(&args, rt),
        }
    }

    /// 組み込みの値のメソッド `m` の結果（`args` の先頭はレシーバ）。
    fn builtin_method(&self, m: &str, args: Vec<Arg>, rt: Option<&T>) -> Origins {
        let mut flows = args.iter().map(|a| a.flow.clone());
        match m {
            // 要素も写す
            "copy" => Origins::default(),
            "get" | "pop" | "setdefault" | "item" => {
                let recv = flows.next().unwrap_or_default().element();
                flows.fold(recv, Origins::and)
            }
            "values" | "items" | "keys" | "popitem" | "__iter__" => flows.fold(Origins::default(), Origins::and).contents(),
            _ => self.by_type(&args, rt),
        }
    }

    /// 本体の分からない呼び先の結果: 型 `rt` の値を、中に持ちうる引数と同じものを指しうる。
    fn by_type<A: std::borrow::Borrow<Arg>>(&self, args: &[A], rt: Option<&T>) -> Origins {
        let mut out = Origins::default();
        for a in args.iter().map(|a| a.borrow()) {
            if match (&a.ty, rt) {
                (Some(t), Some(r)) => self.may_hold(t, r),
                _ => true,
            } {
                out.add(a.flow.clone().any());
            }
        }
        out
    }

    /// 型 `t` の値が、型 `r` の値（かその中身）を中に持ちうるか。
    fn may_hold(&self, t: &T, r: &T) -> bool {
        match (kinds(t), kinds(r)) {
            (Some(a), Some(b)) => !a.is_disjoint(&b),
            // 作るときに写すので、クラスのインスタンスは、渡した入れ物と同じものを持たない
            (Some(_), None) => self.reach.class_of(r).is_none(),
            // クラスのインスタンスは何でも持ちうる
            (None, _) => true,
        }
    }
}

/// 戻り値の注釈 `ann` が関数の型か。
fn returns_function(ann: &str) -> bool {
    matches!(T::from_ann(ann), Some(T::Function { .. }))
}

/// 型 `t` の値の中にある、書き換えられるものの種類。クラスのインスタンスや、型の分からないものが入りうれば `None`。
fn kinds(t: &T) -> Option<BTreeSet<&'static str>> {
    let with = |k: &'static str, ts: &[&T]| -> Option<BTreeSet<&'static str>> {
        let mut out = BTreeSet::from([k]);
        for t in ts {
            out.extend(kinds(t)?);
        }
        Some(out)
    };
    match t {
        t if inert(t) => Some(BTreeSet::new()),
        T::ListOf(e) | T::FixedListOf(e) | T::ListLikeOf(e) => with("list", &[e]),
        T::SetOf(e) | T::FrozenSetOf(e) => with("set", &[e]),
        T::DictOf(k, v) => with("dict", &[k, v]),
        T::IteratorOf(e) => with("iterator", &[e]),
        T::Tuple(ts) | T::Union(ts) => {
            let mut out = BTreeSet::new();
            for t in ts {
                out.extend(kinds(t)?);
            }
            Some(out)
        }
        _ => None,
    }
}

/// `body` のフレームの、関数とクラスの定義を渡す（式の中の文にあるものも）。
fn defs_in<'a>(body: &'a [Stmt], f: &mut dyn FnMut(&'a Stmt)) {
    fn in_expr<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a Stmt)) {
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => in_expr(e, f),
            SubPart::Body(b) => defs_in(b, f),
            SubPart::ForTarget(_) => {}
        });
    }
    for s in body {
        match s {
            Stmt::FnDef { .. } | Stmt::GenDef { .. } | Stmt::ClassDef { .. } => f(s),
            s => stmt_walk::each_subpart(s, &mut |p| match p {
                StmtPart::Expr(e) | StmtPart::MatchPattern(e) => in_expr(e, f),
                StmtPart::Control(b) | StmtPart::AsyncBody(b) => defs_in(b, f),
                StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::TypeBody(_) => {}
                StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
                StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
            }),
        }
    }
}

/// フレームが束縛する変数 → 書き換えられないか。
fn fixed_names(body: &[Stmt], out: &mut HashMap<String, bool>) {
    let on = RefCell::new(out);
    super::frames::InFrame {
        stmt: &mut |s| {
            let mut out = on.borrow_mut();
            each_declared_name(s, &mut |n, origin, _| {
                let fixed = match origin {
                    DeclOrigin::Let | DeclOrigin::TupleLet => true,
                    DeclOrigin::Mut | DeclOrigin::TupleMut | DeclOrigin::Static => false,
                    // 関数・型は書き換えられるものを指さない。取り込む文は最上位にしか書けない
                    DeclOrigin::Fn | DeclOrigin::Gen | DeclOrigin::Class | DeclOrigin::Trait | DeclOrigin::Protocol => false,
                    DeclOrigin::Enum | DeclOrigin::NewType | DeclOrigin::Import | DeclOrigin::FromImport => false,
                };
                out.insert(n.to_string(), fixed);
            });
            if let Stmt::For { targets, mut_targets, .. } = s {
                out.extend(targets.iter().map(|n| (n.clone(), !mut_targets)));
            }
        },
        expr: &mut |e| {
            if let Expr::ForExpr { targets, mut_targets, .. } = e {
                on.borrow_mut().extend(targets.iter().map(|n| (n.clone(), !mut_targets)));
            }
        },
    }
    .body(body);
}
