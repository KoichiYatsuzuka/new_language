// type_check/refine/reach.rs — 呼び出しが何に届くか（dependent_types_plan.md の D-3）。
//
// `mut` の仮引数に渡したものは、呼び先が書き換える。それだけでなく、次の 2 つでも、書いた場所からは見えない書き換えが起きる:
//   - 呼び先が**戻った後も持ち続ける**（入れ子の関数・非同期のタスクが捕まえる、Python へ渡す）。後の呼び出しが書き換えうる
//   - 呼び先が**引数に無いもの**（大域・捕まえた変数・持ち続けているもの）を書き換える
//
// 見えない所から届く変数（`VarDecl::open`: 入れ子の本体が書き換えるもの・渡した先が持ち続けるもの・`mut` の仮引数・外側の変数）に
// ついて分かっていたことは、引数に無いものを書き換えうる関数を呼ぶたびに捨てる（[`Reach::outer_call`]）。呼び先の影響は関数ごとに
// 1 度だけ求め、呼び出しをたどって広げる。呼び先の分からないもの（関数の値・Python）は、両方をするとみなす。
//
// 書かなくても走るコードが 2 つある:
//   - 特殊メソッドとジェネレータの本体。引数に無いものを書き換えるものがプログラムにあれば（まれ）、上の変数は読むたびに別の値と
//     みなす（[`Reach::outer_implicit`]）
//   - Python のものへの演算（[`Reach::runs_python`]）は、Python の関数の呼び出しと同じに扱う。Python が持ち続けるものは、いつ
//     書き換わるか分からない（後始末のメソッドなど）ので、読むたびに別の値とみなす
//
// 一時値も元の変数の中身を指しうる（`touch(same(ys))`・`max(xss).append(1)`）。写しになるのは `let` の仮引数とコンストラクタだけ
// なので、一時値を書き換えたら、式に出てくる変数（[`Reach::roots`]）を書き換えたとみなす。
//
// ⚠ 別のスレッドが同時に書き換えること（`mut` を共有したタスクを待たずに読む）は、データ競合なので扱わない。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::effects::{is_builtin, root_name, Breaks, MUTATING_BUILTINS, YIELDS};
use super::eval::{dotted, template_spelling};
use super::flow::Names;
use super::sigs::{qualify, ClassInfo, FnInfo, Tables};
use super::state::Open;
use super::ty::{strip_values, Ty};
use crate::ast::{CallArg, Expr, FieldKind, Param, SeqEntry, Stmt, UnaryOp};
use crate::decl_names::{each_declared_name, DeclOrigin};
use crate::dep_syntax::DepExpr;
use crate::expr_walk::{self, SubPart};
use crate::stmt_walk::{self, StmtPart};
use crate::type_check::annotations::AstAnnotations;
use crate::type_check::names;
use crate::type_check::registry::TypeRegistry;
use crate::type_check::types::InferredType as T;
use crate::type_check::TypeChecker;

/// 見えない所から届く変数のどれか、を表す隠れた名前。
pub(super) const OUTER: &str = "<outer>";

/// 引数に渡した関数を呼ぶ組み込みの関数・メソッド。
const CALLERS: &[&str] = &["map", "filter", "iter", "sorted", "min", "max", "sort", "sub"];

/// そのうち、結果を回したときに呼ぶもの。
const LAZY_CALLERS: &[&str] = &["map", "filter", "iter"];

/// 影響をまとめる単位。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    /// 表にある関数・メソッド
    Fn(*const FnInfo),
    /// 入れ子の関数（同じ名前のものは合わせる）
    Nested(String),
    /// 書かなくても呼ばれるもの: 特殊メソッドとジェネレータの本体
    Implicit,
}

#[derive(Debug, Clone)]
struct Par {
    name: String,
    mutable: bool,
    variadic: bool,
}

/// 関数 1 つの影響。
#[derive(Debug, Default)]
struct Effect {
    params: Vec<Par>,
    /// 仮引数ごとに、戻った後も持ち続けうるか
    keeps: Vec<bool>,
    /// 引数に無いものを書き換えうるか
    outer: bool,
    /// 引数に無いもの（の中身）を、写さずに返しうるか
    gives: bool,
    /// 書き換えで崩れうる条件（リストの長さ・要素の値の引数やタグ）を宣言した、引数に無いもの（の中身）を返しうるなら、その名前
    breaks: Option<(Breaks, String)>,
    /// 仮引数 → 呼び先の仮引数（どれか分からなければ `None`）
    hands: Vec<(usize, Key, Option<usize>)>,
    calls: Vec<Key>,
}

/// 呼び先。
enum Target {
    /// 関数・メソッドの候補。`true` なら先頭の仮引数はレシーバ
    Fns(Vec<Rc<FnInfo>>, bool),
    Nested(String),
    Class(Rc<ClassInfo>),
    Builtin(String),
    /// 組み込みの値のメソッド
    Method(String),
    /// 関数の値。型に書いた `let` は当てにならない（`mut` の仮引数を持つ関数も入る・open_bugs.md #47）ので、渡したものはどれも
    /// 書き換え、持ち続けうるとみなす
    Value,
}

/// `mut` で渡したものを、呼び先がどう使うか。
enum Use {
    /// 呼んでいる間だけ書き換える
    Write,
    /// 仮引数に入る（どれか分からなければ `None`）
    Param(Key, Option<usize>),
    /// 戻った後も持ち続けうる
    Keep,
}

enum Event<'e> {
    /// `e` を書き換えうる所へ渡す
    Use(&'e Expr, Use),
    Call(Target, &'e Expr, &'e [CallArg]),
    /// 見えないコードが走る（Python のものへの演算）
    Python,
    /// 使う側の文が走る（`yield`）
    Pause,
    /// 名前そのものを付け替える（`name = ..`・`freeze name`）・`loop_yield` で数が増える
    Assign(&'e str),
    /// `x.y = ..`・`x[i] = ..`
    Store(&'e Expr),
    /// `for targets in iter` の本体の後
    LoopEnd(&'e [String], &'e Expr),
}

#[derive(Clone, Copy)]
enum FrameKind<'e> {
    Fn(&'e str),
    Gen,
    /// 非同期のタスク（書いた所で走り始めるので、影響は外側の関数に数える）
    Task,
}

/// 自分の変数を持つ本体。
struct Frame<'e> {
    kind: FrameKind<'e>,
    params: &'e [Param],
    body: &'e [Stmt],
    /// 書き換えられるものを返す・産出する
    alias: bool,
}

/// 見えない所で書き換わりうる変数の名前。
#[derive(Default)]
pub(super) struct Unsettled {
    all: Names,
    /// そのうち、変数そのものが付け替えられうるもの（ほかは中身だけが変わる）
    pub(super) rebound: Names,
    /// Python が持ち続けうるもの
    pub(super) always: Names,
}

impl Unsettled {
    pub(super) fn open(&self, name: &str) -> Open {
        match self.rebound.contains(name) {
            true => Open::Rebound,
            false if self.all.contains(name) => Open::Contents,
            false => Open::Never,
        }
    }

    fn extend(&mut self, other: Unsettled) {
        self.all.extend(other.all);
        self.rebound.extend(other.rebound);
        self.always.extend(other.always);
    }
}

pub(super) struct Reach<'a> {
    reg: &'a TypeRegistry,
    tables: &'a Tables,
    ann: &'a AstAnnotations,
    effects: HashMap<Key, Effect>,
    /// 書き換えで崩れうる条件を型に書いた変数・仮引数の名前
    breakable_names: HashMap<String, Breaks>,
    /// Python のものが入りうる変数の名前
    python_names: Names,
    /// 関数の値が入りうる変数・仮引数（モジュールと名前）。関数や組み込みと同じ名前かもしれない
    fn_vars: HashSet<(String, String)>,
    /// 入れ子の関数（モジュールと名前）
    nested: HashSet<(String, String)>,
    /// `@装飾子` を付けた関数・クラス（修飾名）。呼ぶと、装飾子の返したものが走る
    decorated: Names,
    /// `Effect::gives` を求め終えたか
    given: bool,
}

/// 書き換えられない値の型か（中身について分かったことが、後から変わらない）。Python の値の中身については、もともと何も覚えない。
fn inert(t: &T) -> bool {
    match t {
        T::Int | T::UInt | T::Float | T::Complex | T::Str | T::Bytes | T::Bool | T::None | T::Undefined => true,
        T::Function { .. } | T::TypeVal | T::TypeValOf(_) | T::Ptr(_) | T::Namespace(..) => true,
        T::PyList(_) | T::PyDict(..) | T::PySet(_) => true,
        T::Tuple(ts) | T::Union(ts) => ts.iter().all(inert),
        // タグの付いた数（`Intersection[int, Even]`）
        T::Intersection(ts) => ts.iter().any(inert),
        _ => false,
    }
}

/// 中身がどれも書き換えられない、組み込みの容器か（`xs + ys` は `xs` の何も指さない）。
fn flat(t: &T) -> bool {
    match t {
        T::ListOf(e) | T::FixedListOf(e) | T::ListLikeOf(e) | T::SetOf(e) | T::FrozenSetOf(e) => inert(e),
        T::DictOf(k, v) => inert(k) && inert(v),
        t => inert(t),
    }
}

/// 組み込みの値の型か（メソッドは組み込みのものだけ）。
fn builtin_value(t: &T) -> bool {
    let collection = matches!(
        t,
        T::List | T::ListOf(_) | T::FixedList | T::FixedListOf(_) | T::ListLike | T::ListLikeOf(_)
            | T::Set | T::SetOf(_) | T::FrozenSet | T::FrozenSetOf(_) | T::Dict | T::DictOf(..) | T::Tuple(_) | T::TupleAny
    );
    let file = matches!(t, T::NamedInstance(n) if n == "FileObject");
    collection || file || matches!(t, T::Int | T::UInt | T::Float | T::Complex | T::Str | T::Bytes | T::Bool | T::None | T::Result(..))
}

/// 関数の値（と `__call__` を持つもの）が入っていない、組み込みの値か。
fn fn_free(t: &T) -> bool {
    match t {
        T::ListOf(e) | T::FixedListOf(e) | T::ListLikeOf(e) | T::SetOf(e) | T::FrozenSetOf(e) | T::IteratorOf(e) => fn_free(e),
        T::DictOf(k, v) => fn_free(k) && fn_free(v),
        T::Tuple(ts) => ts.iter().all(fn_free),
        T::Int | T::UInt | T::Float | T::Complex | T::Str | T::Bytes | T::Bool | T::None => true,
        _ => false,
    }
}

/// 型注釈が、書き換えられないものだけの型か。
fn inert_ann(ann: Option<&str>) -> bool {
    ann.is_none_or(|a| T::from_ann(&strip_values(a)).as_ref().is_some_and(inert))
}

fn mutating(method: &str) -> bool {
    TypeChecker::MUTATING_COLLECTION_METHODS.contains(&method)
}

fn arg_exprs(a: &CallArg) -> &[Expr] {
    match a {
        CallArg::Positional(e) | CallArg::Spread(e) | CallArg::KwSpread(e) | CallArg::Keyword { value: e, .. } => std::slice::from_ref(e),
        CallArg::Variadic(es) => es,
    }
}

/// `f<|3|>` の `f`。
fn callee_expr(func: &Expr) -> &Expr {
    match func {
        Expr::Dep(d) => match &**d {
            DepExpr::ValueArgs { base, .. } => base,
            DepExpr::Assume { value, .. } => value,
        },
        f => f,
    }
}

/// `x.m(..)` の `x`。値を呼ぶ形（`f(..)`）なら、その値。
fn receiver(func: &Expr) -> &Expr {
    match callee_expr(func) {
        Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => object,
        f => f,
    }
}

fn pars(f: &FnInfo) -> Vec<Par> {
    f.params.iter().map(|p| Par { name: p.name.to_string(), mutable: p.mutable, variadic: p.variadic }).collect()
}

/// 引数のうち `mut` の仮引数に入るものを、仮引数の番号（分からなければ `None`）と一緒に渡す。
fn into_mut(args: &[CallArg], params: &[Par], skip: usize, f: &mut dyn FnMut(&Expr, Option<usize>)) {
    let any = params.iter().skip(skip).any(|p| p.mutable);
    let tail = params.iter().position(|p| p.variadic);
    let mut spread = false;
    for (i, a) in args.iter().enumerate() {
        let at = match a {
            CallArg::Positional(_) if !spread => Some(i + skip).filter(|i| *i < params.len()).or(tail),
            CallArg::Keyword { name, .. } => params.iter().position(|p| p.name == *name),
            CallArg::Variadic(_) => tail,
            CallArg::Positional(_) | CallArg::Spread(_) | CallArg::KwSpread(_) => {
                spread = true;
                None
            }
        };
        if at.map_or(any, |i| params[i].mutable) {
            arg_exprs(a).iter().for_each(|e| f(e, at));
        }
    }
}

// ── 構文木の歩き方 ──────────────────────────────────────────────────────────

/// 1 つのフレームの文と式を全部渡す（入れ子の本体には降りない）。
///
/// 定義の文では、定義した所で計算する式（`@装飾子` と、クラス・trait の本体の初期値）だけを渡す。
struct InFrame<'f> {
    stmt: &'f mut dyn FnMut(&Stmt),
    expr: &'f mut dyn FnMut(&Expr),
}

impl InFrame<'_> {
    fn body(&mut self, body: &[Stmt]) {
        body.iter().for_each(|s| self.one(s));
    }

    fn one(&mut self, s: &Stmt) {
        (self.stmt)(s);
        decorators(s).iter().for_each(|d| self.value(d));
        stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.value(e),
            StmtPart::Control(b) => self.body(b),
            StmtPart::TypeBody(b) => field_inits(b).for_each(|e| self.value(e)),
            // 別のフレーム（[`frames`]）・別のモジュール・宣言だけの本体
            StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::AsyncBody(_) => {}
            StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
        });
    }

    fn value(&mut self, e: &Expr) {
        (self.expr)(e);
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => self.value(e),
            SubPart::Body(b) => self.body(b),
            SubPart::ForTarget(_) => {}
        });
    }
}

/// 定義に付けた `@装飾子` の式。
pub(super) fn decorators(s: &Stmt) -> &[Expr] {
    match s {
        Stmt::FnDef { decorators, .. } | Stmt::ClassDef { decorators, .. } => decorators,
        _ => &[],
    }
}

/// クラス・trait の本体の `const` / `static mut` の初期値。
pub(super) fn field_inits(body: &[Stmt]) -> impl Iterator<Item = &Expr> {
    body.iter().filter_map(|m| match m {
        Stmt::Field { default, .. } => default.as_ref(),
        _ => None,
    })
}

/// 仮引数の既定値のうち、計算するもの（呼び出しのたびに、関数の外側の名前で計算する）。
pub(super) fn defaults(params: &[Param]) -> impl Iterator<Item = (&Param, &Expr)> {
    let literal = |e: &Expr| matches!(e, Expr::Int(_) | Expr::Float(_) | Expr::ImaginaryLit(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None);
    params.iter().filter_map(|p| Some((p, p.default.as_ref()?))).filter(move |(_, e)| !literal(e))
}

/// 既定値の計算を、仮引数の見えない本体として渡す。
fn default_frame(kind: FrameKind, params: &[Param], f: &mut dyn FnMut(&Frame)) {
    let at = crate::token::Span::unknown;
    let body: Vec<Stmt> = defaults(params)
        .map(|(p, e)| match p.mutable {
            // 写さずに束縛するので、本体が書き換え、持ち続けうる
            true => Stmt::Yield(e.clone(), at()),
            false => Stmt::Expr(e.clone(), at()),
        })
        .collect();
    if !body.is_empty() {
        f(&Frame { kind, params: &[], body: &body, alias: false });
    }
}

/// `body` の直下のフレーム（クラスのメソッドも）。既定値の計算は、同じ関数のもう 1 つのフレームにする。
fn frames(body: &[Stmt], f: &mut dyn FnMut(&Frame)) {
    let mut on = |s: &Stmt| match s {
        Stmt::FnDef { name, params, body, return_type, .. } => {
            default_frame(FrameKind::Fn(name), params, f);
            f(&Frame { kind: FrameKind::Fn(name), params, body, alias: !inert_ann(return_type.as_deref()) });
        }
        Stmt::GenDef { params, body, yield_type, .. } => {
            default_frame(FrameKind::Gen, params, f);
            f(&Frame { kind: FrameKind::Gen, params, body, alias: !inert_ann(yield_type.as_deref()) });
        }
        Stmt::AsyncAssign { stmts, .. } => f(&Frame { kind: FrameKind::Task, params: &[], body: stmts, alias: false }),
        Stmt::ClassDef { body, .. } => frames(body, f),
        _ => {}
    };
    InFrame { stmt: &mut on, expr: &mut |_| {} }.body(body);
}

/// フレームが束縛する名前。
fn declared(frame: &Frame) -> Names {
    let mut out: Names = frame.params.iter().map(|p| p.name.clone()).collect();
    out.insert("local::args".to_string());
    let mut more = Names::new();
    InFrame {
        stmt: &mut |s| {
            each_declared_name(s, &mut |n, _, _| {
                out.insert(n.to_string());
            });
            match s {
                Stmt::For { targets, .. } => out.extend(targets.iter().cloned()),
                Stmt::Try { handlers, .. } => out.extend(handlers.iter().filter_map(|h| h.name.clone())),
                _ => {}
            }
        },
        expr: &mut |e| {
            if let Expr::ForExpr { targets, .. } = e {
                more.extend(targets.iter().cloned());
            }
        },
    }
    .body(frame.body);
    out.extend(more);
    out
}

/// `body` の中の式を、入れ子の本体の中も含めて全部渡す。
pub(super) fn each_expr(body: &[Stmt], f: &mut dyn FnMut(&Expr)) {
    InFrame { stmt: &mut |_| {}, expr: f }.body(body);
    frames(body, &mut |inner| each_expr(inner.body, f));
}

impl<'a> Reach<'a> {
    /// プログラム（と、そこから取り込む Arrow のモジュール）の関数の影響を求める。
    pub(super) fn new(stmts: &[Stmt], reg: &'a TypeRegistry, tables: &'a Tables, ann: &'a AstAnnotations) -> Self {
        let mut r = Reach { reg, tables, ann, effects: HashMap::new(), breakable_names: HashMap::new(), python_names: Names::new(), fn_vars: HashSet::new(), nested: HashSet::new(), decorated: Names::new(), given: false };
        r.effects.insert(Key::Implicit, Effect::default());
        let mut modules: Vec<(String, &[Stmt])> = vec![(String::new(), stmts)];
        let mut i = 0;
        while let Some((_, body)) = modules.get(i).cloned() {
            for s in body {
                if let Stmt::Import { lang, module, body, .. } | Stmt::FromImport { lang, module, body, .. } = s {
                    let key = module.join(".");
                    // 外部言語のモジュールの本体は型スタブ（中で何をするかは書いていない）
                    let arrow = crate::module_path::is_arrow_source_lang(lang);
                    if arrow && !body.is_empty() && modules.iter().all(|(k, _)| *k != key) {
                        modules.push((key, body));
                    }
                }
            }
            i += 1;
        }
        // 呼び先を見分けるのに、入れ子の関数の名前と仮引数が先に要る
        for (module, body) in &modules {
            r.names_in(module, body, 0);
        }
        for given in [false, true] {
            r.given = given;
            for (module, body) in &modules {
                r.top_level(module, body);
            }
        }
        r.spread();
        r
    }

    fn names_in(&mut self, module: &str, body: &[Stmt], depth: u32) {
        let mut breakable: HashMap<String, Breaks> = HashMap::new();
        let tables = self.tables;
        let breaks = |ann: Option<&str>| ann.and_then(|a| tables.refined_ty(module, a)).and_then(|t| Breaks::of_ty(&t));
        let mut python = Names::new();
        // 関数の値が入りうる変数
        let holds_fn = |ann: &str| T::from_ann(&tables.core_ann(module, ann)).is_none_or(|t| !builtin_value(&t));
        let mut vars: Vec<String> = Vec::new();
        let mut decorated = Names::new();
        let mut loop_vars: Vec<String> = Vec::new();
        InFrame {
            stmt: &mut |s| {
                let known = match s {
                    Stmt::Let(_, _, e, _) | Stmt::Mut(_, _, e, _) | Stmt::Const(_, _, e, _) | Stmt::Static(_, e, _) => self.type_of(e).is_some_and(|t| builtin_value(&t)),
                    _ => false,
                };
                if !decorators(s).is_empty() {
                    each_declared_name(s, &mut |n, _, _| {
                        decorated.insert(qualify(module, n));
                    });
                }
                match s {
                    Stmt::For { targets, iter, .. } if !self.type_of(iter).is_some_and(|t| fn_free(&t)) => vars.extend(targets.iter().cloned()),
                    Stmt::Try { handlers, .. } => vars.extend(handlers.iter().filter_map(|h| h.name.clone())),
                    _ => {}
                }
                each_declared_name(s, &mut |n, origin, t| match origin {
                    DeclOrigin::Let | DeclOrigin::Mut | DeclOrigin::Static | DeclOrigin::TupleLet | DeclOrigin::TupleMut => {
                        if t.map_or(!known, |t| holds_fn(t)) {
                            vars.push(n.to_string());
                        }
                    }
                    // 関数は表と `nested` にある。型と取り込んだ名前は、変数ではない
                    DeclOrigin::Fn | DeclOrigin::Gen | DeclOrigin::Class | DeclOrigin::Trait | DeclOrigin::Protocol => {}
                    DeclOrigin::Enum | DeclOrigin::NewType | DeclOrigin::Import | DeclOrigin::FromImport => {}
                });
                let from = match s {
                    Stmt::Let(_, _, e, _) | Stmt::Mut(_, _, e, _) | Stmt::Const(_, _, e, _) | Stmt::Static(_, e, _) => self.maybe_python(e),
                    Stmt::LetTuple { value, .. } => self.maybe_python(value),
                    Stmt::For { targets, iter, .. } if self.maybe_python(iter) => {
                        python.extend(targets.iter().cloned());
                        false
                    }
                    Stmt::FromImport { lang, .. } => !crate::module_path::is_arrow_source_lang(lang),
                    _ => false,
                };
                each_declared_name(s, &mut |n, _, t| {
                    breakable.extend(breaks(t.map(String::as_str)).map(|b| (n.to_string(), b)));
                    if from {
                        python.insert(n.to_string());
                    }
                });
            },
            expr: &mut |e| {
                if let Expr::ForExpr { targets, iter, .. } = e {
                    if !self.type_of(iter).is_some_and(|t| fn_free(&t)) {
                        loop_vars.extend(targets.iter().cloned());
                    }
                }
            },
        }
        .body(body);
        self.python_names.extend(python);
        self.decorated.extend(decorated);
        self.fn_vars.extend(vars.into_iter().chain(loop_vars).map(|n| (module.to_string(), n)));
        frames(body, &mut |f| {
            let params = f.params.iter().filter(|p| p.type_ann.as_deref().is_none_or(holds_fn));
            self.fn_vars.extend(params.map(|p| (module.to_string(), p.name.clone())));
            let from = |p: &&Param| self.tables.foreign && p.type_ann.as_deref().is_some_and(|t| T::from_ann(&self.tables.core_ann(module, t)).is_none_or(|t| self.python_type(&t)));
            let params: Vec<String> = f.params.iter().filter(from).map(|p| p.name.clone()).collect();
            self.python_names.extend(params);
            breakable.extend(f.params.iter().filter_map(|p| Some((p.name.clone(), breaks(p.type_ann.as_deref())?))));
            if let (FrameKind::Fn(name), true) = (f.kind, depth > 0) {
                self.nested.insert((module.to_string(), name.to_string()));
                let e = self.effects.entry(Key::Nested(name.to_string())).or_default();
                for (i, p) in f.params.iter().enumerate() {
                    match e.params.get_mut(i) {
                        // 同じ名前の別の関数: どちらでもありうるものにする
                        Some(q) => {
                            q.mutable |= p.mutable;
                            q.variadic |= p.variadic;
                            if q.name != p.name {
                                q.name.clear();
                            }
                        }
                        None => e.params.push(Par { name: p.name.clone(), mutable: p.mutable, variadic: p.variadic }),
                    }
                }
                e.keeps.resize(e.params.len(), false);
            }
            self.names_in(module, f.body, depth + 1);
        });
        self.breakable_names.extend(breakable);
    }

    /// モジュールの最上位の関数とメソッドを、表のシグネチャと並べて調べる。
    fn top_level(&mut self, module: &str, body: &[Stmt]) {
        let tables = self.tables;
        let mut nth: HashMap<String, usize> = HashMap::new();
        for s in body {
            match s {
                Stmt::FnDef { name, .. } => {
                    let q = qualify(module, name);
                    let k = nth.entry(q.clone()).or_default();
                    let info = tables.fns.get(&q).and_then(|fs| fs.get(*k));
                    *k += 1;
                    self.function(module, s, info);
                }
                Stmt::ClassDef { name, body, .. } => {
                    let class = tables.classes.get(&qualify(module, name));
                    for m in body {
                        if let Stmt::FnDef { name: method, .. } = m {
                            let k = nth.entry(format!("{name}::{method}")).or_default();
                            let info = class.and_then(|c| c.methods.get(method)).and_then(|fs| fs.get(*k));
                            *k += 1;
                            self.function(module, m, info);
                            if let (Some(f), true) = (info, method.starts_with("__") && !matches!(method.as_str(), "__init__" | "__call__")) {
                                self.effect(Key::Implicit).calls.push(Key::Fn(Rc::as_ptr(f)));
                            }
                        } else {
                            self.inner_frames(module, std::slice::from_ref(m));
                        }
                    }
                }
                s => self.inner_frames(module, std::slice::from_ref(s)),
            }
        }
    }

    fn effect(&mut self, k: Key) -> &mut Effect {
        self.effects.entry(k).or_default()
    }

    /// 表にある関数（表に無ければ、入れ子の関数と同じ扱い）。
    fn function(&mut self, module: &str, def: &Stmt, info: Option<&Rc<FnInfo>>) {
        let Some(info) = info else { return self.inner_frames(module, std::slice::from_ref(def)) };
        let key = Key::Fn(Rc::as_ptr(info));
        let e = self.effect(key.clone());
        e.params = pars(info);
        e.keeps = vec![false; info.params.len()];
        frames(std::slice::from_ref(def), &mut |f| self.visit(module, &key, f));
    }

    /// `body` の中の、表に無い関数とジェネレータ。
    fn inner_frames(&mut self, module: &str, body: &[Stmt]) {
        frames(body, &mut |f| {
            match f.kind {
                FrameKind::Fn(n) => self.visit(module, &Key::Nested(n.to_string()), f),
                FrameKind::Gen => self.visit(module, &Key::Implicit, f),
                FrameKind::Task => self.inner_frames(module, f.body),
            }
        });
    }

    /// 関数 1 つの本体から、影響とほかの関数への渡し方を集める。入れ子の本体も、走ったとみなして足す。
    fn visit(&mut self, module: &str, key: &Key, frame: &Frame) {
        if !self.given {
            let local = declared(frame);
            let mut gives = false;
            if frame.alias {
                self.returned(module, frame, &mut |n, _| gives |= !local.contains(n));
            }
            self.effect(key.clone()).gives |= gives;
            return self.inner_frames(module, frame.body);
        }
        let mut own = Effect { outer: !self.writes_outside(module, frame).is_empty(), ..Effect::default() };
        let mut lazy = Effect::default();
        let mut kept = Names::new();
        frames(frame.body, &mut |f| kept.extend(self.free(module, f).all));
        let params: Vec<&str> = frame.params.iter().map(|p| p.name.as_str()).collect();
        let index = |n: &str| params.iter().position(|p| *p == n);
        self.events_deep(module, frame.body, &mut |ev| match ev {
            Event::Use(e, u) => {
                let mut roots = Names::new();
                self.roots(module, e, &mut roots);
                match u {
                    Use::Write => {}
                    Use::Keep => kept.extend(roots),
                    Use::Param(k, i) => own.hands.extend(roots.iter().filter_map(|n| index(n)).map(|p| (p, k.clone(), i))),
                }
            }
            Event::Call(t, func, args) => {
                self.calls_of(module, &t, func, args, &mut own);
                if matches!(&t, Target::Builtin(n) if LAZY_CALLERS.contains(&n.as_str())) {
                    self.calls_of(module, &t, func, args, &mut lazy);
                }
            }
            // 書き換えは `writes_outside` が見る
            Event::Python | Event::Pause | Event::Assign(_) | Event::Store(_) | Event::LoopEnd(..) => {}
        });
        if frame.alias {
            let local = declared(frame);
            self.returned(module, frame, &mut |n, ty| {
                if !local.contains(n) {
                    let breaks = self.breakable_names.get(n).copied().or_else(|| self.type_breaks(ty?));
                    own.breaks = own.breaks.take().or(breaks.map(|b| (b, n.to_string())));
                }
            });
        }
        let e = self.effect(key.clone());
        for (i, p) in frame.params.iter().enumerate() {
            if p.mutable && kept.contains(&p.name) {
                if let Some(k) = e.keeps.get_mut(i) {
                    *k = true;
                }
            }
        }
        e.outer |= own.outer;
        e.breaks = e.breaks.take().or(own.breaks);
        e.hands.extend(own.hands);
        e.calls.extend(own.calls);
        let i = self.effect(Key::Implicit);
        i.outer |= lazy.outer;
        i.calls.extend(lazy.calls);
        self.inner_frames(module, frame.body);
    }

    /// 本体（と、その中の本体）が書き換えうる、自分のものでない変数（見えない所から届く変数なら [`OUTER`]）。
    fn writes_outside(&self, module: &str, frame: &Frame) -> Names {
        // `yield` の間に外で書き換わるものは、この本体が書き換えるのではない
        let mut out = self.writes_with(module, frame.body, None, false);
        frames(frame.body, &mut |f| out.extend(self.writes_outside(module, f)));
        out.remove(YIELDS);
        let local = declared(frame);
        out.retain(|n| !local.contains(n));
        out
    }

    /// 呼び先の影響を `e` に足す。組み込みの関数・メソッドは、引数に渡した関数を呼びうる。
    fn calls_of(&self, module: &str, t: &Target, func: &Expr, args: &[CallArg], e: &mut Effect) {
        match t {
            Target::Fns(fs, _) => e.calls.extend(fs.iter().map(|f| Key::Fn(Rc::as_ptr(f)))),
            Target::Nested(n) => e.calls.push(Key::Nested(n.clone())),
            Target::Class(c) => e.calls.extend(written_inits(c).map(|f| Key::Fn(Rc::as_ptr(f)))),
            Target::Value => e.outer = true,
            Target::Builtin(n) | Target::Method(n) => {
                for a in args.iter().flat_map(arg_exprs) {
                    e.outer |= self.maybe_python(a);
                    let called = match self.type_at(a) {
                        Some(T::Function { .. } | T::TypeVal | T::TypeValOf(_)) => true,
                        Some(t) if !matches!(t, T::Any) => CALLERS.contains(&n.as_str()) && self.class_of(t).is_some_and(|c| c.methods.contains_key("__call__")),
                        _ => CALLERS.contains(&n.as_str()) && a.node_id().is_some(),
                    };
                    if called {
                        match self.target(module, a) {
                            Target::Builtin(_) | Target::Method(_) => {}
                            t => self.calls_of(module, &t, a, &[], e),
                        }
                    }
                }
                e.outer |= matches!(t, Target::Method(_)) && self.maybe_python(receiver(func));
            }
        }
    }

    /// 呼び出しをたどって広げる。
    fn spread(&mut self) {
        loop {
            let mut found: Vec<(Key, Option<usize>)> = Vec::new();
            for (key, e) in &self.effects {
                for (i, k, j) in &e.hands {
                    if !e.keeps.get(*i).copied().unwrap_or(true) && self.keeps(k, *j) {
                        found.push((key.clone(), Some(*i)));
                    }
                }
                if !e.outer && e.calls.iter().any(|k| self.effects.get(k).is_none_or(|e| e.outer)) {
                    found.push((key.clone(), None));
                }
            }
            if found.is_empty() {
                return;
            }
            for (key, what) in found {
                let e = self.effect(key);
                match what {
                    Some(i) => e.keeps[i] = true,
                    None => e.outer = true,
                }
            }
        }
    }

    fn keeps(&self, k: &Key, param: Option<usize>) -> bool {
        self.effects.get(k).is_none_or(|e| match param {
            Some(i) => e.keeps.get(i).copied().unwrap_or(true),
            None => e.keeps.contains(&true),
        })
    }

    // ── 使う側 ──────────────────────────────────────────────────────────────────

    /// 呼び出し `func(args)` が、引数に無いものを書き換えうるか。
    pub(super) fn outer_call(&self, module: &str, func: &Expr, args: &[CallArg]) -> bool {
        self.outer(module, &self.target(module, func), func, args)
    }

    /// 関数 `f` が、引数に無いものを書き換えうるか。
    pub(super) fn outer_fn(&self, f: &FnInfo) -> bool {
        let e = self.effects.get(&Key::Fn(f)).or_else(|| self.effects.get(&Key::Nested(f.name.clone())));
        e.is_none_or(|e| e.outer)
    }

    /// 特殊メソッド・ジェネレータの本体のどれかが、引数に無いものを書き換えうるか。
    pub(super) fn outer_implicit(&self) -> bool {
        self.effects[&Key::Implicit].outer
    }

    fn outer(&self, module: &str, t: &Target, func: &Expr, args: &[CallArg]) -> bool {
        let mut e = Effect::default();
        self.calls_of(module, t, func, args, &mut e);
        e.outer || e.calls.iter().any(|k| self.effects.get(k).is_none_or(|e| e.outer))
    }

    // ── Python のもの ───────────────────────────────────────────────────────────

    /// 型 `t` の値（かその中身）が Python のオブジェクトでありうるか。
    fn python_type(&self, t: &T) -> bool {
        match t {
            T::Any | T::Unresolved | T::Protocol(..) | T::PyList(_) | T::PyDict(..) | T::PySet(_) => true,
            T::NamedInstance(n) => {
                let arrow = self.tables.classes.contains_key(n) || self.reg.is_known_trait(n) || self.reg.enum_members(n).is_some();
                !arrow && !names::is_runtime_global_name(n) && n != "FileObject"
            }
            t @ T::GenericInstance { .. } => !self.tables.classes.contains_key(&t.to_string()),
            T::ListOf(e) | T::FixedListOf(e) | T::ListLikeOf(e) | T::SetOf(e) | T::FrozenSetOf(e) | T::IteratorOf(e) => self.python_type(e),
            T::DictOf(k, v) | T::Result(k, v) => self.python_type(k) || self.python_type(v),
            T::Tuple(ts) | T::Union(ts) | T::Intersection(ts) => ts.iter().any(|t| self.python_type(t)),
            _ => false,
        }
    }

    /// 式の値（かその中身）が Python のオブジェクトでありうるか。
    pub(super) fn maybe_python(&self, e: &Expr) -> bool {
        if !self.tables.foreign {
            return false;
        }
        let typed = |e: &Expr| self.type_at(e).map(|t| self.python_type(t));
        match e {
            Expr::Int(_) | Expr::Float(_) | Expr::ImaginaryLit(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None | Expr::Undefined => false,
            Expr::IsType { .. } => false,
            Expr::List(items, _) | Expr::Tuple(items) | Expr::Set(items) => items.iter().any(|i| self.maybe_python(i.expr())),
            Expr::UnaryOp { operand, .. } => self.maybe_python(operand),
            Expr::BinOp { left, right, .. } => typed(e).unwrap_or_else(|| self.maybe_python(left) || self.maybe_python(right)),
            Expr::Slice { begin, end, step } => [begin, end, step].into_iter().flatten().any(|e| self.maybe_python(e)),
            // 自動の `__init__` の `self` には型検査の印が無い
            Expr::Ident { name, .. } if name == "self" => typed(e).unwrap_or(false),
            e => typed(e).unwrap_or(true),
        }
    }

    /// 式 `e` の演算そのもの（呼び出しと部分式は除く）が、Python のコードを走らせうるか。
    pub(super) fn runs_python(&self, e: &Expr) -> bool {
        self.tables.foreign
            && match e {
                Expr::BinOp { left, right, .. } => self.maybe_python(left) || self.maybe_python(right),
                Expr::UnaryOp { operand: e, .. } | Expr::Attr { object: e, .. } | Expr::Cast { object: e, .. } => self.maybe_python(e),
                Expr::Subscript { object, index, .. } => self.maybe_python(object) || self.maybe_python(index),
                Expr::ForExpr { iter: e, .. } | Expr::MatchExpr { subject: e, .. } => self.maybe_python(e),
                _ => false,
            }
    }

    /// 文 `s` そのもの（式と中の文は除く）が、Python のコードを走らせうるか。
    pub(super) fn stmt_runs_python(&self, s: &Stmt) -> bool {
        self.tables.foreign
            && match s {
                Stmt::AttrAssign { target, .. } => self.runs_python(target),
                Stmt::AttrCompoundAssign { target, value, .. } => self.runs_python(target) || self.maybe_python(target) || self.maybe_python(value),
                Stmt::CompoundAssign { name, value, .. } => self.python_names.contains(name) || self.maybe_python(value),
                Stmt::LetTuple { value: e, .. } | Stmt::For { iter: e, .. } | Stmt::Match { subject: e, .. } => self.maybe_python(e),
                _ => false,
            }
    }

    /// `body`（と式 `also`）が書き換えうる変数の名前。引数に無いものを書き換えうる関数を呼ぶなら、[`OUTER`] も。
    /// 入れ子の本体が書き換えるものは含まない（それは [`Self::unsettled`]）。
    pub(super) fn writes(&self, module: &str, body: &[Stmt], also: Option<&Expr>) -> Names {
        self.writes_with(module, body, also, true)
    }

    /// `pauses`: `yield` で止まっている間に、外で書き換わるものも数えるか。
    fn writes_with(&self, module: &str, body: &[Stmt], also: Option<&Expr>, pauses: bool) -> Names {
        let mut out = Names::new();
        let mut on = |ev: Event| match ev {
            Event::Use(e, _) | Event::Store(e) => self.roots(module, e, &mut out),
            Event::Call(t, func, args) => {
                if self.outer(module, &t, func, args) {
                    out.insert(OUTER.to_string());
                }
            }
            Event::Pause if !pauses => {}
            Event::Python | Event::Pause => {
                out.insert(OUTER.to_string());
            }
            Event::Assign(n) => {
                out.insert(n.to_string());
            }
            // `for v in xs` の `v` の中身を書き換えると、`xs` の要素も変わる
            Event::LoopEnd(targets, iter) => {
                if targets.iter().any(|t| out.contains(t)) {
                    self.roots(module, iter, &mut out);
                }
            }
        };
        self.events(module, body, &mut on);
        if let Some(e) = also {
            self.events_of(module, e, &mut on);
        }
        out
    }

    /// 別のスレッドで走る本体が書き換えうる変数の名前（付け替えは、外側には見えない）。
    pub(super) fn task_writes(&self, module: &str, body: &[Stmt]) -> Names {
        self.free(module, &Frame { kind: FrameKind::Task, params: &[], body, alias: false }).all
    }

    /// 渡した先が、戻った後も持ち続けうるか。
    fn stays(&self, u: &Use) -> bool {
        match u {
            Use::Write => false,
            Use::Keep => true,
            Use::Param(k, i) => self.keeps(k, *i),
        }
    }

    /// 本体が捕まえた（自分の束縛でない）変数のうち、書き換えうるもの。
    fn free(&self, module: &str, frame: &Frame) -> Unsettled {
        let mut out = Unsettled { all: self.writes(module, frame.body, None), ..Unsettled::default() };
        self.events(module, frame.body, &mut |ev| match ev {
            Event::Assign(n) => {
                out.rebound.insert(n.to_string());
            }
            Event::Use(e, u) if self.tables.foreign && self.stays(&u) => self.roots(module, e, &mut out.always),
            _ => {}
        });
        if frame.alias {
            // 書き換えられるものを返すと、呼んだ側が書き換えうる
            self.returned(module, frame, &mut |n, _| {
                out.all.insert(n.to_string());
            });
        }
        frames(frame.body, &mut |f| out.extend(self.free(module, f)));
        let local = declared(frame);
        let outside = |n: &String| !local.contains(n) && n != OUTER && n != YIELDS;
        out.all.retain(outside);
        out.rebound.retain(outside);
        out.always.retain(outside);
        out
    }

    /// 返す・産出する式が指しうる変数の名前と、その型。
    fn returned(&self, module: &str, frame: &Frame, f: &mut dyn FnMut(&str, Option<&T>)) {
        let mut on = |s: &Stmt| {
            let (Stmt::Return(Some(e), _) | Stmt::Yield(e, _)) = s else { return };
            let mut names = Names::new();
            self.roots(module, e, &mut names);
            let ty = root_expr(e).and_then(|r| self.type_at(r));
            names.iter().for_each(|n| f(n, ty));
        };
        InFrame { stmt: &mut on, expr: &mut |_| {} }.body(frame.body);
    }

    /// `body` を 1 つのフレームとして歩く間、見えない所で書き換わりうる変数の名前: 入れ子の本体が書き換えるものと、渡した先が
    /// 持ち続けうるもの。
    pub(super) fn unsettled(&self, module: &str, body: &[Stmt]) -> Unsettled {
        let mut out = Unsettled::default();
        frames(body, &mut |f| out.extend(self.free(module, f)));
        self.events(module, body, &mut |ev| {
            let Event::Use(e, u) = ev else { return };
            if self.stays(&u) {
                let mut names = Names::new();
                self.roots(module, e, &mut names);
                if self.tables.foreign {
                    out.always.extend(names.iter().cloned());
                }
                out.all.extend(names);
            }
        });
        out
    }

    /// 式 `e` の値（かその中身）を指しうる変数の名前。見えない所から届く変数のどれかかもしれなければ [`OUTER`] も。
    pub(super) fn roots(&self, module: &str, e: &Expr, out: &mut Names) {
        if let Some(n) = root_name(e) {
            out.insert(n.to_string());
            return;
        }
        if self.type_at(e).is_some_and(inert) {
            return;
        }
        match e {
            Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } | Expr::Subscript { object, .. } => self.roots(module, object, out),
            Expr::MustBe { expr, .. } => self.roots(module, expr, out),
            Expr::Call { func, args, .. } => match self.target(module, func) {
                Target::Class(_) => {}
                t if self.gives(&t) && !out.contains(OUTER) => {
                    out.insert(OUTER.to_string());
                    self.roots(module, e, out);
                }
                Target::Builtin(_) | Target::Method(_) | Target::Value => {
                    if !matches!(callee_expr(func), Expr::Ident { .. }) {
                        self.roots(module, receiver(func), out);
                    }
                    args.iter().flat_map(arg_exprs).for_each(|a| self.roots(module, a, out));
                }
                t => self.uses(&t, func, args, &mut |e, _| self.roots(module, e, out)),
            },
            Expr::BinOp { .. } if self.type_at(e).is_some_and(flat) => {}
            e => expr_walk::each_subpart(e, &mut |p| match p {
                SubPart::Plain(e) | SubPart::Control(e) => self.roots(module, e, out),
                SubPart::Body(b) => InFrame {
                    stmt: &mut |_| {},
                    expr: &mut |e| out.extend(root_name(e).map(str::to_string)),
                }
                .body(b),
                SubPart::MatchPattern(_) | SubPart::ForTarget(_) => {}
            }),
        }
    }

    /// 呼び先が、引数に無いものを写さずに返しうるか。
    fn gives(&self, t: &Target) -> bool {
        let gives = |k: &Key| self.effects.get(k).is_none_or(|e| e.gives);
        match t {
            Target::Class(_) | Target::Builtin(_) | Target::Method(_) => false,
            _ if !self.given => true,
            Target::Fns(fs, _) => fs.iter().any(|f| gives(&Key::Fn(Rc::as_ptr(f)))),
            Target::Nested(n) => gives(&Key::Nested(n.clone())),
            Target::Value => true,
        }
    }

    /// 呼び出し `func(args)` で、呼び先が書き換えうる引数・レシーバを渡す。
    pub(super) fn written_args(&self, module: &str, func: &Expr, args: &[CallArg], f: &mut dyn FnMut(&Expr)) {
        self.uses(&self.target(module, func), func, args, &mut |e, _| f(e));
    }

    /// 式の中に、書き換えで崩れうる条件を宣言した変数（の中身）を返しうる関数の呼び出しがあれば、その変数の名前。
    pub(super) fn breakable_result(&self, module: &str, e: &Expr) -> Option<(Breaks, String)> {
        let mut out = None;
        InFrame {
            stmt: &mut |_| {},
            expr: &mut |e| {
                let Expr::Call { func, .. } = e else { return };
                let mut calls = Effect::default();
                self.calls_of(module, &self.target(module, func), func, &[], &mut calls);
                let hit = calls.calls.iter().find_map(|k| self.effects.get(k)?.breaks.clone());
                out = out.take().or(hit);
            },
        }
        .value(e);
        out
    }

    /// 型 `t` のインスタンスが、書き換えで崩れうる条件を宣言した `mut` のフィールドを持つか。
    fn type_breaks(&self, t: &T) -> Option<Breaks> {
        let name = match t {
            T::NamedInstance(n) => n.clone(),
            t @ T::GenericInstance { .. } => t.to_string(),
            _ => return None,
        };
        self.tables.classes.get(&name).and_then(|c| self.class_breaks(c, &mut Vec::new()))
    }

    pub(super) fn class_breaks(&self, c: &ClassInfo, seen: &mut Vec<Rc<str>>) -> Option<Breaks> {
        if seen.contains(&c.name) {
            return None;
        }
        seen.push(Rc::clone(&c.name));
        c.fields.values().filter(|f| matches!(f.kind, FieldKind::Mut)).find_map(|f| {
            let inner = || self.tables.class_in(&c.module, &f.ty.head()).filter(|_| matches!(&*f.ty, Ty::Named { .. }));
            Breaks::of_ty(&f.ty).or_else(|| self.class_breaks(inner()?, seen))
        })
    }

    // ── 呼び先 ──────────────────────────────────────────────────────────────────

    /// 式の型。リテラルには型検査の印が無いので、書き方から決める。
    pub(super) fn type_of(&self, e: &Expr) -> Option<T> {
        match e {
            Expr::Int(_) => Some(T::Int),
            Expr::Float(_) => Some(T::Float),
            Expr::Str(_) => Some(T::Str),
            Expr::Bool(_) => Some(T::Bool),
            Expr::None => Some(T::None),
            Expr::List(items, _) if items.iter().all(|i| matches!(i, SeqEntry::Item(_))) => {
                let mut types = items.iter().map(|i| self.type_of(i.expr()));
                let first = types.next()??;
                types.all(|t| t.as_ref() == Some(&first)).then(|| T::ListOf(Box::new(first)))
            }
            Expr::UnaryOp { operand, op: UnaryOp::Neg } => self.type_of(operand),
            e => self.type_at(e).cloned(),
        }
    }

    fn type_at(&self, e: &Expr) -> Option<&'a T> {
        self.ann.resolved_type(e.node_id().filter(|id| *id != 0)?).map(super::value::recorded).filter(|t| !matches!(t, T::Unresolved))
    }

    fn target(&self, module: &str, func: &Expr) -> Target {
        match callee_expr(func) {
            f @ Expr::Ident { name, .. } => {
                let q = self.tables.resolve_in(module, name);
                if self.decorated.contains(&q) || self.decorated.contains(&qualify(module, name)) {
                    return Target::Value;
                }
                // 同じ名前の変数や入れ子の関数があると、どれを呼ぶのか決まらない
                let here = (module.to_string(), name.clone());
                let listed = self.tables.fns.contains_key(&q) || self.tables.classes.contains_key(&q);
                if self.fn_vars.contains(&here) || (listed && self.nested.contains(&here)) {
                    return self.value(f);
                }
                if let Some(fs) = self.tables.fns.get(&q) {
                    return Target::Fns(fs.clone(), false);
                }
                if let Some(c) = self.tables.classes.get(&q) {
                    return Target::Class(Rc::clone(c));
                }
                if self.builtin_class(&q) {
                    return Target::Builtin(name.clone());
                }
                match name {
                    n if self.effects.contains_key(&Key::Nested(n.clone())) => Target::Nested(n.clone()),
                    _ if self.tables.is_foreign(&q) => Target::Value,
                    n if is_builtin(n) => Target::Builtin(n.clone()),
                    _ => self.value(f),
                }
            }
            f @ (Expr::Attr { object, attr, .. } | Expr::TraitAccess { object, attr, .. }) => {
                if let Some(path) = dotted(object) {
                    let q = self.tables.resolve_in(module, &format!("{path}.{attr}"));
                    if self.decorated.contains(&q) {
                        return Target::Value;
                    }
                    if let Some(fs) = self.tables.fns.get(&q) {
                        return Target::Fns(fs.clone(), false);
                    }
                    if let Some(c) = self.tables.classes.get(&q) {
                        return Target::Class(Rc::clone(c));
                    }
                    if self.builtin_class(&q) {
                        return Target::Builtin(attr.clone());
                    }
                    if let Some(fs) = self.tables.class_in(module, &path).and_then(|c| c.methods.get(attr)) {
                        return Target::Fns(fs.clone(), false);
                    }
                    if matches!(self.type_at(object), Some(T::Namespace(..))) {
                        // モジュールの変数が持つ関数の値か、外部言語の関数
                        return if self.tables.is_foreign(&q) { Target::Value } else { self.value(f) };
                    }
                }
                let ty = self.type_at(object);
                if let Some(c) = ty.and_then(|t| self.class_of(t)) {
                    return c.methods.get(attr).map_or_else(|| self.value(f), |fs| Target::Fns(fs.clone(), true));
                }
                if ty.is_some_and(builtin_value) {
                    return Target::Method(attr.clone());
                }
                // 登録した関数を呼ぶ
                if matches!(ty, Some(T::NamedInstance(n)) if matches!(n.as_str(), "Signal" | "EventLoop" | "AsyncManager")) {
                    return Target::Value;
                }
                // 外部言語のオブジェクトかもしれない（trait は Arrow のクラスだけが実装する）。スタブの仮引数の `mut` は当てにならない
                if self.tables.foreign && !matches!(ty, Some(T::NamedInstance(n)) if self.reg.is_known_trait(n)) {
                    return Target::Value;
                }
                // trait・protocol・型の分からない受け手: 同じ名前のメソッドのどれか
                let fs: Vec<_> = self.tables.classes.values().filter_map(|c| c.methods.get(attr)).flatten().cloned().collect();
                match fs.is_empty() {
                    false => Target::Fns(fs, true),
                    true if super::effects::is_builtin_method(attr) => Target::Method(attr.clone()),
                    true => self.value(f),
                }
            }
            f @ Expr::TemplateInstantiate { base, type_args } => {
                let written = template_spelling(base, type_args);
                match (self.tables.fns_in(module, &written), self.tables.class_in(module, &written)) {
                    (Some(fs), _) => Target::Fns(fs.clone(), false),
                    (None, Some(c)) => Target::Class(Rc::clone(c)),
                    (None, None) => self.value(f),
                }
            }
            f => self.value(f),
        }
    }

    /// 作るときに利用者のコードが走らない型の名前か: 組み込みの例外・`dict`・`Ok` / `Err`・`enum`・組み込みの値の `new_type`。
    fn builtin_class(&self, q: &str) -> bool {
        let mut root = q;
        while let Some(o) = self.reg.new_type_original(root).filter(|o| *o != root) {
            root = o;
        }
        let value = || T::from_ann(root).as_ref().is_some_and(builtin_value);
        names::is_builtin_exception(q) || matches!(q, "dict" | "Ok" | "Err") || self.reg.enum_members(q).is_some() || (root != q && value())
    }

    fn class_of(&self, t: &T) -> Option<&'a Rc<ClassInfo>> {
        match t {
            T::NamedInstance(n) => self.tables.classes.get(n),
            t @ T::GenericInstance { .. } => self.tables.classes.get(&t.to_string()),
            _ => None,
        }
    }

    /// 関数の値。`__call__` を持つインスタンスも。
    fn value(&self, func: &Expr) -> Target {
        let call = self.type_at(func).and_then(|t| self.class_of(t)).and_then(|c| c.methods.get("__call__"));
        call.map_or(Target::Value, |fs| Target::Fns(fs.clone(), true))
    }

    fn uses(&self, t: &Target, func: &Expr, args: &[CallArg], f: &mut dyn FnMut(&Expr, Use)) {
        let recv = receiver(func);
        let mut f = |e: &Expr, u: Use| {
            if !self.type_at(e).is_some_and(inert) {
                f(e, u);
            }
        };
        match t {
            Target::Fns(fs, bound) => {
                for g in fs {
                    let key = Key::Fn(Rc::as_ptr(g));
                    let skip = usize::from(*bound && !g.is_static);
                    if skip == 1 && g.params.first().is_some_and(|p| p.mutable) {
                        f(recv, Use::Param(key.clone(), Some(0)));
                    }
                    into_mut(args, &pars(g), skip, &mut |e, i| f(e, Use::Param(key.clone(), i)));
                }
                // 型の分からない受け手は、組み込みの値かもしれない
                if let (true, Expr::Attr { attr, .. }, None) = (bound, callee_expr(func), self.type_at(recv)) {
                    if mutating(attr) {
                        f(recv, Use::Write);
                    }
                }
            }
            Target::Class(c) => {
                for g in written_inits(c) {
                    let key = Key::Fn(Rc::as_ptr(g));
                    into_mut(args, &pars(g), 1, &mut |e, i| f(e, Use::Param(key.clone(), i)));
                }
            }
            Target::Nested(n) => {
                let key = Key::Nested(n.clone());
                into_mut(args, &self.effects[&key].params, 0, &mut |e, i| f(e, Use::Param(key.clone(), i)));
            }
            Target::Builtin(n) if MUTATING_BUILTINS.contains(&n.as_str()) => {
                args.iter().flat_map(arg_exprs).for_each(|e| f(e, Use::Write));
            }
            Target::Builtin(_) => {}
            Target::Method(m) => {
                if mutating(m) {
                    f(recv, Use::Write);
                }
            }
            Target::Value => {
                if !matches!(callee_expr(func), Expr::Ident { .. }) {
                    f(recv, Use::Keep);
                }
                args.iter().flat_map(arg_exprs).for_each(|e| f(e, Use::Keep));
            }
        }
    }

    // ── 出来事 ──────────────────────────────────────────────────────────────────

    /// 1 つのフレームで起きることを、書いた順に渡す（入れ子の本体は含まない）。
    fn events(&self, module: &str, body: &[Stmt], f: &mut dyn FnMut(Event)) {
        for s in body {
            match s {
                Stmt::Assign { name, .. } | Stmt::CompoundAssign { name, .. } | Stmt::Freeze(name, _) => f(Event::Assign(name)),
                Stmt::AttrAssign { target, .. } | Stmt::AttrCompoundAssign { target, .. } => f(Event::Store(target)),
                Stmt::LoopYield(..) => f(Event::Assign(YIELDS)),
                Stmt::Yield(e, _) => {
                    if !self.type_at(e).is_some_and(inert) {
                        f(Event::Use(e, Use::Keep));
                    }
                    f(Event::Pause);
                }
                Stmt::AsyncAssign { stmts, .. } => self.task_writes(module, stmts).iter().for_each(|n| f(Event::Assign(n))),
                _ => {}
            }
            for d in decorators(s) {
                self.events_of(module, d, f);
                f(Event::Call(self.target(module, d), d, &[]));
            }
            if self.stmt_runs_python(s) {
                f(Event::Python);
            }
            stmt_walk::each_subpart(s, &mut |p| match p {
                StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.events_of(module, e, f),
                StmtPart::Control(b) => self.events(module, b, f),
                StmtPart::TypeBody(b) => field_inits(b).for_each(|e| self.events_of(module, e, f)),
                StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::AsyncBody(_) => {}
                StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
                StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) => {}
            });
            if let Stmt::For { targets, iter, .. } = s {
                f(Event::LoopEnd(targets, iter));
            }
        }
    }

    fn events_of(&self, module: &str, e: &Expr, f: &mut dyn FnMut(Event)) {
        if self.runs_python(e) {
            f(Event::Python);
        }
        match e {
            Expr::Call { func, args, .. } => {
                let t = self.target(module, func);
                self.uses(&t, func, args, &mut |e, u| f(Event::Use(e, u)));
                f(Event::Call(t, func, args));
                // 呼ぶだけの `x.m` は、値として読むのではない
                self.events_of(module, receiver(func), f);
                args.iter().flat_map(arg_exprs).for_each(|e| self.events_of(module, e, f));
                return;
            }
            Expr::Attr { object, attr, .. } if self.binds(object, attr) => f(Event::Use(object, Use::Keep)),
            _ => {}
        }
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => self.events_of(module, e, f),
            SubPart::Body(b) => self.events(module, b, f),
            SubPart::ForTarget(_) => {}
        });
        if let Expr::ForExpr { targets, iter, .. } = e {
            f(Event::LoopEnd(targets, iter));
        }
    }

    /// 入れ子の本体で起きることも含めたもの。
    fn events_deep(&self, module: &str, body: &[Stmt], f: &mut dyn FnMut(Event)) {
        self.events(module, body, f);
        frames(body, &mut |inner| self.events_deep(module, inner.body, f));
    }

    /// `x.m` が、`x` を書き換えるメソッドを束縛した値か（呼ぶたびに `x` が変わる）。
    fn binds(&self, object: &Expr, attr: &str) -> bool {
        let writes = |c: &Rc<ClassInfo>| {
            c.methods.get(attr).is_some_and(|fs| fs.iter().any(|f| !f.is_static && f.params.first().is_some_and(|p| p.mutable)))
        };
        match self.type_at(object) {
            Some(t) if self.class_of(t).is_some() => self.class_of(t).is_some_and(writes),
            Some(t) if builtin_value(t) => mutating(attr),
            Some(t) if inert(t) => false,
            _ => mutating(attr) || self.tables.classes.values().any(writes),
        }
    }
}

/// 利用者が書いた `__init__`（自動のものは、引数を写して持つだけ）。
fn written_inits(c: &ClassInfo) -> impl Iterator<Item = &Rc<FnInfo>> {
    c.methods.get("__init__").into_iter().flatten().filter(|f| f.stores.is_none())
}

/// `x.y[0]` の `x`。
fn root_expr(e: &Expr) -> Option<&Expr> {
    match e {
        Expr::Ident { .. } => Some(e),
        Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } | Expr::Subscript { object, .. } => root_expr(object),
        Expr::MustBe { expr, .. } => root_expr(expr),
        _ => None,
    }
}
