// type_check/refine/flow.rs — 文を順に歩き、事実を集めながら条件を照らす（dependent_types_plan.md の D-2・D-3）。
//
// 1 つの関数の本体を上から歩く。変数は値の番号を指し（`state.rs`）、`if` の条件は枝の中の事実になる。枝が合流したら、枝ごとに違う
// 値を新しい番号の値にして「どちらかの枝の値と同じ」という事実を足す。`return` / `raise` で終わる枝は合流しないので、その後の文では
// 条件の否定が事実として残る。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use super::linear::{Cond, Poly, Verdict};
use super::decl::Place;
use super::reach::{Reach, Unsettled};
use super::sigs::{ClassInfo, FnInfo, Parts, Tables};
use super::state::{Facts, Open, Owner, Slot, State, VarDecl};
use super::terms::{Term, Terms, ValueId};
use super::ty::{Shape, Touch, Ty};
use super::value::Info;
use crate::ast::{BinOp, Expr, FieldKind, Param, Stmt, TupleTarget};
use crate::decl_names::DeclOrigin;
use crate::token::Span;
use crate::type_check::annotations::AstAnnotations;
use crate::type_check::errors::TypeErrorKind;
use crate::type_check::registry::TypeRegistry;
use crate::type_check::types::InferredType;

/// 見つけた問題（静的エラーになる）。
#[derive(Debug, Clone)]
pub(crate) enum ProblemKind {
    /// 条件が決して成り立たない（「合わない」）。`what` は求めたもの、`got` は分かっていること。
    Fails { what: String, got: String },
    /// 条件が成り立つと示せない（「不明」）。
    Unproven { what: String, got: String },
    /// 値の引数が決まらない。
    Undetermined { value: String, func: String, hint: String },
    /// 長さを固定したリストの長さを変える操作。
    Resize { place: String, op: String },
    /// 前提条件・値の引数に書けない式。
    BadExpr { what: String, why: String },
    /// `<| |>` を書けない場所・合わない個数。
    BadPlace { ty: String, why: String },
    /// 型検査と同じ種類のエラー（隠れた引数のせいで、型検査が見逃す呼び出しなど）。
    Core(Box<TypeErrorKind>),
    /// 条件が消える使い方。
    Lost { func: String, why: String },
    /// タグの、書けない使い方・使えない宣言。
    BadTag { tag: String, why: String },
}

#[derive(Debug, Clone)]
pub(crate) struct Problem {
    pub(crate) kind: ProblemKind,
    pub(crate) span: Option<Span>,
}

/// `block_return` / `loop_yield` / `break` などの行き先。
pub(super) enum Frame {
    /// 関数の本体。戻り値の型の形。
    Fn { ret: Option<Rc<Shape>> },
    Loop {
        depth: usize,
        breaks: Vec<State>,
        continues: Vec<State>,
        /// `loop_yield` の値（値を集めるループの式だけ）
        yields: Option<Vec<ValueId>>,
    },
    /// 値を返すブロックの式。
    Value { depth: usize, outs: Vec<(State, ValueId)> },
}

/// 宣言の式（型の `<| |>`・前提条件）の名前を引く表。
#[derive(Default, Clone)]
pub(super) struct Env {
    /// 仮引数と `self`
    pub(super) names: HashMap<Rc<str>, ValueId>,
    /// 値の引数
    pub(super) values: HashMap<String, Poly>,
    pub(super) module: Rc<str>,
}

pub(super) struct Flow<'a> {
    pub(super) reg: &'a TypeRegistry,
    pub(super) ann: &'a AstAnnotations,
    pub(super) tables: &'a Tables,
    pub(super) terms: Terms,
    pub(super) vals: Vec<Info>,
    /// 同じ数の値のうち、タグの事実を付ける 1 つ（`is_even(n + 1)` の `n + 1` と、後の `n + 1` は別の番号になる）
    pub(super) same_int: HashMap<Poly, ValueId>,
    pub(super) problems: Vec<Problem>,
    /// 1 以上なら、条件を照らさない（ループの間も成り立つ条件を探す試し歩き）
    pub(super) quiet: u32,
    /// ループの入れ子の深さ
    pub(super) depth: u32,
    pub(super) frames: Vec<Frame>,
    /// 試し歩きに使ってよい残りの文の数（尽きたら、ループの条件を探さない）
    pub(super) fuel: u32,
    pub(super) module: Rc<str>,
    /// 今の関数（とその外側の関数・クラス）の値の引数。関数の中に書いた `<| |>` から見える
    pub(super) values: HashMap<String, Poly>,
    /// 今歩いているメソッドのクラス（`Self(..)`）
    pub(super) self_class: Option<Rc<ClassInfo>>,
    /// 呼び出しが何に届くか
    pub(super) reach: Rc<Reach<'a>>,
    /// 歩いている関数ごとの、見えない所で書き換わりうる名前（[`Reach::unsettled`]）
    unsettled: Vec<Unsettled>,
    /// 今のモジュールの最上位で宣言する名前と、その型（書いた注釈・初期値の型）
    toplevel: Rc<HashMap<String, (DeclOrigin, Option<String>, Option<InferredType>)>>,
    /// 最上位の関数の定義と、表の中のシグネチャ
    top_fns: HashMap<*const Stmt, Rc<FnInfo>>,
    /// 歩き終えたモジュール
    modules_done: HashSet<String>,
    /// 今の文の位置（位置を持たない式の問題はここを指す）
    stmt_pos: Option<Span>,
    /// 今照らしている引数: タグが足りないときに出す、型の合わない引数のエラー
    pub(super) passing: Option<TypeErrorKind>,
}

/// 1 つの関数の試し歩きで歩いてよい文の数。
const FUEL: u32 = 20_000;

impl<'a> Flow<'a> {
    pub(super) fn new(reg: &'a TypeRegistry, ann: &'a AstAnnotations, tables: &'a Tables, stmts: &[Stmt]) -> Self {
        Flow {
            reach: Rc::new(Reach::new(stmts, reg, tables, ann)),
            reg,
            ann,
            tables,
            terms: Terms::default(),
            vals: Vec::new(),
            same_int: HashMap::new(),
            problems: Vec::new(),
            quiet: 0,
            depth: 0,
            frames: Vec::new(),
            fuel: FUEL,
            module: Rc::from(""),
            values: HashMap::new(),
            self_class: None,
            unsettled: Vec::new(),
            toplevel: Rc::default(),
            top_fns: HashMap::new(),
            modules_done: HashSet::new(),
            stmt_pos: None,
            passing: None,
        }
    }

    // ── 問題の報告と判定 ──────────────────────────────────────────────────────

    pub(super) fn report(&mut self, at: Option<&Span>, kind: ProblemKind) {
        if self.quiet > 0 {
            return;
        }
        let span = at.or(self.stmt_pos.as_ref()).cloned();
        self.problems.push(Problem { kind, span });
    }

    pub(super) fn holds(&self, st: &State, c: &Cond) -> bool {
        self.terms.holds(&st.facts.to_vec(), c)
    }

    /// 条件 `c` を照らす。`what` は求めたこと、`got` は分かっていることの説明。
    pub(super) fn demand(&mut self, st: &State, c: &Cond, at: Option<&Span>, what: impl FnOnce(&Self) -> (String, String)) {
        if self.quiet > 0 {
            return;
        }
        match self.terms.judge(&st.facts.to_vec(), c) {
            Verdict::Holds => {}
            Verdict::Fails => {
                let (what, got) = what(self);
                self.report(at, ProblemKind::Fails { what, got });
            }
            Verdict::Unknown => {
                let (what, got) = what(self);
                self.report(at, ProblemKind::Unproven { what, got: format!("{got} (check it with `if` first)") });
            }
        }
    }

    // ── 宣言の式 ──────────────────────────────────────────────────────────────
    // 型の `<|N + 1|>` と前提条件 `{..}` は、値の引数・仮引数・定数だけを使う式（ほかの式は `decl.rs` が静的エラーにする）。

    pub(super) fn decl_poly(&mut self, e: &Expr, env: &Env) -> Option<Poly> {
        match e {
            Expr::Int(k) => Some(Poly::constant(i128::from(*k))),
            Expr::UnaryOp { op: crate::ast::UnaryOp::Neg, operand } => self.decl_poly(operand, env)?.neg(),
            Expr::BinOp { op, left, right, .. } => {
                let a = self.decl_poly(left, env)?;
                let b = self.decl_poly(right, env)?;
                self.terms.arith(op, &a, &b)
            }
            Expr::Ident { name, .. } => match env.values.get(name) {
                Some(p) => Some(p.clone()),
                None => match env.names.get(name.as_str()) {
                    Some(v) => self.info(*v).int.clone(),
                    None => self.const_named(&env.module, name),
                },
            },
            Expr::Call { func, args, .. } => {
                let Expr::Ident { name, .. } = func.as_ref() else { return None };
                match (name.as_str(), args.as_slice()) {
                    ("len", [x]) => {
                        let v = self.decl_value(x.expr(), env)?;
                        self.need_len(v);
                        self.info(v).len.clone()
                    }
                    ("min" | "max", [a, b]) => {
                        let a = self.decl_poly(a.expr(), env)?;
                        let b = self.decl_poly(b.expr(), env)?;
                        Some(if name == "min" { self.terms.min(a, b) } else { self.terms.max(a, b) })
                    }
                    _ => None,
                }
            }
            Expr::Attr { object, attr, .. } => {
                if let Expr::Ident { name, .. } = object.as_ref() {
                    if !env.names.contains_key(name.as_str()) {
                        return self.const_named(&env.module, &format!("{name}.{attr}"));
                    }
                }
                let v = self.decl_value(e, env)?;
                self.info(v).int.clone()
            }
            _ => None,
        }
    }

    /// 宣言の式の中の、名前とフィールドの値。
    pub(super) fn decl_value(&mut self, e: &Expr, env: &Env) -> Option<ValueId> {
        match e {
            Expr::Ident { name, .. } => env.names.get(name.as_str()).copied(),
            Expr::Attr { object, attr, .. } => {
                let v = self.decl_value(object, env)?;
                self.field_of(v, attr)
            }
            _ => None,
        }
    }

    pub(super) fn decl_cond(&mut self, e: &Expr, env: &Env) -> Cond {
        match e {
            Expr::Bool(true) => Cond::True,
            Expr::Bool(false) => Cond::False,
            Expr::UnaryOp { op: crate::ast::UnaryOp::Not, operand } => self.decl_cond(operand, env).negate(),
            Expr::BinOp { op: BinOp::And, left, right, .. } => {
                Cond::And(vec![self.decl_cond(left, env), self.decl_cond(right, env)])
            }
            Expr::BinOp { op: BinOp::Or, left, right, .. } => {
                Cond::Or(vec![self.decl_cond(left, env), self.decl_cond(right, env)])
            }
            Expr::BinOp { op, left, right, .. } => match (self.decl_poly(left, env), self.decl_poly(right, env)) {
                (Some(a), Some(b)) => super::terms::compare(op, &a, &b),
                _ => Cond::Opaque,
            },
            e => match self.decl_value(e, env) {
                Some(v) => self.info(v).cond.clone().unwrap_or(Cond::Opaque),
                None => Cond::Opaque,
            },
        }
    }

    /// 整数の定数（モジュール `module` から見た名前）。
    pub(super) fn const_named(&self, module: &str, name: &str) -> Option<Poly> {
        let q = super::sigs::qualify(module, name);
        let hit = self.tables.consts.get(&q).or_else(|| self.tables.consts.get(&*self.reg.resolve(name)));
        hit.copied().map(Poly::constant)
    }

    /// 型注釈の形を計算する。
    pub(super) fn shape_of(&mut self, t: &Ty, env: &Env) -> Shape {
        match t {
            Ty::Plain(_) => Shape::Any,
            Ty::Union(ts) => Shape::Union(ts.iter().map(|t| self.shape_of(t, env)).collect()),
            Ty::Tagged(t, tags) => self.shape_of(t, env).with_tags(tags),
            Ty::Intersection(ts) => ts.first().map_or(Shape::Any, |t| self.shape_of(t, env)),
            Ty::Named { name, args, values } => {
                let values: Option<Vec<Option<Poly>>> =
                    values.as_ref().map(|vs| vs.iter().map(|e| self.decl_poly(e, env)).collect());
                // テンプレートの型引数（`Mat[float]`）は、クラスの名前のうち
                let class = if name == "list" { None } else { self.class_in(&t.head(), &env.module) };
                let (name, args) = match class {
                    Some(c) => (c.name.to_string(), Vec::new()),
                    None => (name.clone(), args.iter().map(|t| self.shape_of(t, env)).collect()),
                };
                Shape::Named { name, args, values, tags: Vec::new() }
            }
        }
    }

    pub(super) fn class_in(&self, name: &str, module: &str) -> Option<Rc<ClassInfo>> {
        self.tables.class_in(module, name).cloned().or_else(|| self.class_named(name))
    }

    /// クラスの宣言の中の型（フィールドの型）を、インスタンス `v` の値の引数で計算する。
    pub(super) fn shape_in_instance(&mut self, t: &Ty, v: ValueId) -> Shape {
        let info = self.info(v);
        let module = info.class.as_ref().map(|c| Rc::clone(&c.module)).unwrap_or_default();
        if !t.has_values() {
            return self.shape_of(t, &Env { module, ..Env::default() });
        }
        let env = Env {
            names: HashMap::from([(Rc::from("self"), v)]),
            values: info.args.iter().map(|(k, p)| (k.clone(), p.clone())).collect(),
            module,
        };
        self.shape_of(t, &env)
    }

    /// 今の状態で見える名前の表（関数の中に書いた `<| |>` 用）。型注釈（`let ys: list[int]<|n|>`）は後の文でも成り立たなければ
    /// ならないので、書き換えられない変数だけ。`now`: 今の値だけを使うもの（`Mat<|r, c|>(..)`）なら `mut` の変数も使える。
    pub(super) fn local_env(&self, st: &State, now: bool) -> Env {
        let visible = |s: &&Slot| !s.decl.mutable || (now && !s.decl.always);
        Env {
            names: st.slots.iter().filter(visible).map(|s| (Rc::clone(&s.decl.name), s.val)).collect(),
            values: self.values.clone(),
            module: Rc::clone(&self.module),
        }
    }

    // ── 値が型の形に合うか ────────────────────────────────────────────────────

    /// 値 `v` が形 `want` に合うことを照らす。`what` は「何の」か（`argument `b` of `dot``）。
    pub(super) fn check_fits(&mut self, st: &State, v: ValueId, want: &Shape, at: Option<&Span>, what: &str) {
        if self.quiet > 0 || !want.refined() {
            return;
        }
        match want {
            Shape::Any => {}
            Shape::Union(ts) => {
                // 値がなりうるもの全部と照らす（`Option[list[int]<|N|>]` にリストを渡す）。どれでもないもの（`None` など）は、
                // 型検査が見ている
                for t in ts.iter().filter(|t| t.refined()) {
                    if self.may_be(v, t) {
                        self.check_fits(st, v, t, at, what);
                    }
                }
            }
            Shape::Named { name, args, values, tags } => {
                if let Some(vs) = values {
                    if name == "list" {
                        self.need_len(v);
                        let have = self.info(v).len.clone();
                        self.check_value(st, have.as_ref(), vs.first().and_then(|p| p.as_ref()), at, what, "length");
                    } else {
                        self.instance_of(v, name);
                        let names = self.class_named(name).map(|c| c.values.clone()).unwrap_or_default();
                        for (n, p) in names.iter().zip(vs) {
                            let have = self.info(v).args.get(n).cloned();
                            self.check_value(st, have.as_ref(), p.as_ref(), at, what, &format!("`{n}`"));
                        }
                    }
                }
                if args.iter().any(Shape::refined) {
                    // 要素: リテラルなら 1 つずつ、そうでなければ分かっている形と比べる
                    match self.info(v).items.clone() {
                        Some(items) if args.len() == 1 => {
                            for e in items.iter() {
                                self.check_fits(st, *e, &args[0], at, &format!("an element of {what}"));
                            }
                        }
                        Some(items) if args.len() == items.len() => {
                            for (e, t) in items.iter().zip(args) {
                                self.check_fits(st, *e, t, at, &format!("an element of {what}"));
                            }
                        }
                        // タプルの要素は、`if len(p[0]) == 2:` で確かめたことも使う
                        _ if name == "tuple" => {
                            for (i, t) in args.iter().enumerate().filter(|(_, t)| t.refined()) {
                                let e = self.elem_of(v, &Poly::constant(i as i128));
                                self.check_fits(st, e, t, at, &format!("an element of {what}"));
                            }
                        }
                        _ => {
                            let have = self.info(v).shape.as_deref().cloned().unwrap_or(Shape::Any);
                            for (i, t) in args.iter().enumerate().filter(|(_, t)| t.refined()) {
                                let h = have.arg(i).cloned().unwrap_or(Shape::Any);
                                self.check_shape(st, &h, t, at, &format!("an element of {what}"));
                            }
                        }
                    }
                }
                // `Union` の値は、`want` に入りうるもの（`Union[Intersection[int, Even], str]` の `int`）だけを見る
                let fits = |f: &Self, t: &str| match f.info(v).shape.as_deref() {
                    Some(Shape::Union(hs)) => {
                        let mut hs = hs.iter().filter(|h| f.may_fit(h, want)).peekable();
                        hs.peek().is_some() && hs.all(|h| super::value::tagged(h, t))
                    }
                    _ => false,
                };
                let rest: Vec<&String> = tags.iter().filter(|t| !fits(self, t)).collect();
                for t in rest {
                    let c = self.tag_cond(v, t);
                    self.demand_tag(st, &c, t, at, what);
                }
            }
        }
    }

    /// タグ `tag` を照らす。関数の引数なら、型の合わない引数と同じエラーにする。
    fn demand_tag(&mut self, st: &State, c: &Cond, tag: &str, at: Option<&Span>, what: &str) {
        if self.holds(st, c) {
            return;
        }
        if let Some(k) = self.passing.clone() {
            return self.report(at, ProblemKind::Core(Box::new(k)));
        }
        let (name, by) = self.tables.tags.get(tag).map_or((tag, ".."), |t| (&t.name, &t.by));
        let what = format!("{what} must be `{name}`");
        let got = format!("nothing here shows it (test it with `if {by}(x):`, or write `assume {name}`)");
        self.report(at, ProblemKind::Unproven { what, got });
    }

    /// 形 `have` の値が `want` に合うか（値そのものが無いとき: 要素の型・`Option` の中身）。
    fn check_shape(&mut self, st: &State, have: &Shape, want: &Shape, at: Option<&Span>, what: &str) {
        let (name, args, values, tags) = match (have, want) {
            (_, Shape::Any) => return,
            // なりうるもの全部と照らす
            (Shape::Union(hs), _) => {
                let hs: Vec<&Shape> = hs.iter().filter(|h| self.may_fit(h, want)).collect();
                for h in hs {
                    self.check_shape(st, h, want, at, what);
                }
                return;
            }
            (_, Shape::Union(ts)) => {
                let ts: Vec<&Shape> = ts.iter().filter(|t| t.refined() && self.may_fit(have, t)).collect();
                for t in ts {
                    self.check_shape(st, have, t, at, what);
                }
                return;
            }
            (_, Shape::Named { name, args, values, tags }) => (name, args, values, tags),
        };
        let (h_args, h_values, h_tags) = match have {
            Shape::Named { name: h, args, values, tags } if h == name => (args.clone(), values.clone(), &tags[..]),
            // 違う名前でも、タグは値そのものの性質
            Shape::Named { tags, .. } => (Vec::new(), None, &tags[..]),
            _ => (Vec::new(), None, &[][..]),
        };
        for t in tags.iter().filter(|t| !h_tags.contains(t)) {
            self.demand_tag(st, &Cond::Opaque, t, at, what);
        }
        if let Some(vs) = values {
            let names = match name == "list" {
                true => vec!["length".to_string()],
                false => self.class_named(name).map(|c| c.values.iter().map(|n| format!("`{n}`")).collect()).unwrap_or_default(),
            };
            for (i, (n, p)) in names.iter().zip(vs).enumerate() {
                let h = h_values.as_ref().and_then(|h| h.get(i).cloned().flatten());
                self.check_value(st, h.as_ref(), p.as_ref(), at, what, n);
            }
        }
        for (i, t) in args.iter().enumerate().filter(|(_, t)| t.refined()) {
            let h = h_args.get(i).cloned().unwrap_or(Shape::Any);
            self.check_shape(st, &h, t, at, &format!("an element of {what}"));
        }
    }

    /// 値の引数 1 つ: `have == want` を照らす。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn check_value(&mut self, st: &State, have: Option<&Poly>, want: Option<&Poly>, at: Option<&Span>, what: &str, of: &str) {
        let c = match (have, want) {
            (Some(h), Some(w)) => Cond::eq(h, w),
            _ => Cond::Opaque,
        };
        self.demand(st, &c, at, |f| {
            let show = |p: Option<&Poly>| p.map_or("unknown".to_string(), |p| f.terms.show(p));
            (format!("{what} must have {of} {}", show(want)), format!("its {of} is {}", show(have)))
        });
    }

    /// `__init__` の `self.N = 式`: `N` がリストの長さなら 0 以上。ほかのメソッドは 0 以上だと思って照らしてあり、フィールドを
    /// 代入する前でも呼べるので、ここで照らす。
    fn check_size_init(&mut self, st: &State, target: &Expr, v: ValueId, at: Option<&Span>) {
        let Expr::Attr { object, attr, .. } = target else { return };
        if self.quiet > 0 || !matches!(object.as_ref(), Expr::Ident { name, .. } if name == "self") {
            return;
        }
        let class = st.find("self").and_then(|i| self.info(st.slots[i].val).class.clone());
        if !class.is_some_and(|c| c.sizes().any(|n| n == attr)) {
            return;
        }
        let have = self.info(v).int.clone();
        let c = have.clone().map_or(Cond::Opaque, Cond::Ge);
        self.demand(st, &c, at, |f| {
            let got = have.map_or("unknown".to_string(), |p| f.terms.show(&p));
            (format!("`self.{attr}` is the length of a field and must be at least 0"), format!("it is {got}"))
        });
    }

    // ── 枝の合流 ──────────────────────────────────────────────────────────────

    /// 枝を出た状態をまとめる。
    pub(super) fn join_all(&mut self, states: Vec<State>) -> State {
        let mut it = states.into_iter();
        let Some(mut acc) = it.next() else { return State { dead: true, ..State::default() } };
        for s in it {
            acc = self.join(acc, s);
        }
        acc
    }

    pub(super) fn join(&mut self, a: State, b: State) -> State {
        if a.dead {
            return b;
        }
        if b.dead {
            return a;
        }
        let (facts, mut only_a, mut only_b) = Facts::split(&a.facts, &b.facts);
        let mut slots = Vec::with_capacity(a.slots.len());
        let (mut eq_a, mut eq_b) = (Vec::new(), Vec::new());
        let mut done: BTreeMap<(ValueId, ValueId), ValueId> = BTreeMap::new();
        for (x, y) in a.slots.iter().zip(&b.slots) {
            // `freeze` した枝としない枝: どちらでも書き換えられるとは限らないので、不変とみなさない
            let decl = if x.decl.mutable { Rc::clone(&x.decl) } else { Rc::clone(&y.decl) };
            let val = match x.val == y.val {
                true => x.val,
                false => self.merge_values(x.val, y.val, 2, &mut eq_a, &mut eq_b, &mut done),
            };
            slots.push(Slot { decl, val });
        }
        let mut out = State { slots, facts, dead: false };
        // どちらの枝でも成り立つ条件
        only_a.retain(|c| {
            let both = only_b.contains(c);
            if both {
                out.facts.push(c.clone());
                only_b.retain(|d| d != c);
            }
            !both
        });
        if !eq_a.is_empty() || !eq_b.is_empty() {
            let (a, b) = (branch_facts(only_a, eq_a), branch_facts(only_b, eq_b));
            out.facts.push(Cond::Or(vec![a, b]));
        }
        out
    }

    /// 枝ごとに違う値を 1 つの新しい値にする。`eq_a` / `eq_b` に、それぞれの枝で成り立つ等式を足す。
    fn merge_values(
        &mut self,
        a: ValueId,
        b: ValueId,
        nest: u32,
        eq_a: &mut Vec<Cond>,
        eq_b: &mut Vec<Cond>,
        done: &mut BTreeMap<(ValueId, ValueId), ValueId>,
    ) -> ValueId {
        if a == b {
            return a;
        }
        if let Some(v) = done.get(&(a, b)) {
            return *v;
        }
        let v = self.unknown();
        done.insert((a, b), v);
        let (x, y) = (self.info(a).clone(), self.info(b).clone());
        let mut poly = |f: &mut Self, p: Option<Poly>, q: Option<Poly>, t: Term| -> Option<Poly> {
            let (p, q) = (p?, q?);
            if p == q {
                return Some(p);
            }
            let me = f.terms.poly(t);
            eq_a.push(Cond::eq(&me, &p));
            eq_b.push(Cond::eq(&me, &q));
            Some(me)
        };
        let int = poly(self, x.int, y.int, Term::Int(v));
        let len = poly(self, x.len, y.len, Term::Len(v));
        let class = x.class.filter(|c| y.class.as_ref().is_some_and(|d| d.name == c.name));
        let mut args = BTreeMap::new();
        if class.is_some() {
            for (n, p) in x.args {
                let q = y.args.get(&n).cloned();
                if let Some(p) = poly(self, Some(p), q, Term::Field(v, n.clone())) {
                    args.insert(n, p);
                }
            }
        }
        let cond = match (x.cond, y.cond) {
            (Some(p), Some(q)) if p == q => Some(p),
            (Some(p), Some(q)) => {
                let me = self.flag(Term::Bool(v));
                // 片方が定数なら（`ok = False` で始めて途中で書き換える旗）、枝と真偽の関係を残す
                if matches!(p, Cond::True | Cond::False) || matches!(q, Cond::True | Cond::False) {
                    eq_a.push(iff(&me, &p));
                    eq_b.push(iff(&me, &q));
                }
                Some(me)
            }
            _ => None,
        };
        let mut fields = BTreeMap::new();
        if nest > 0 {
            for (n, p) in x.fields {
                if let Some(q) = y.fields.get(&n) {
                    let f = self.merge_values(p, *q, nest - 1, eq_a, eq_b, done);
                    fields.insert(n, f);
                }
            }
        }
        let shape = x.shape.zip(y.shape).map(|(s, t)| if s == t { s } else { Rc::new(s.join(&t)) }).filter(|s| **s != Shape::Any);
        let is_none = x.is_none && y.is_none;
        let content = Some(self.root_of(a)).filter(|r| *r == self.root_of(b));
        if content.is_none() {
            // 片方の枝でだけ成り立つタグも、枝の条件と結び付けて残す
            for t in self.tables.tags.keys() {
                if let (Some(p), Some(q)) = (self.tag_poly(a, t), self.tag_poly(b, t)) {
                    let me = self.terms.poly(Term::Tag(v, t.clone()));
                    eq_a.push(Cond::eq(&me, &p));
                    eq_b.push(Cond::eq(&me, &q));
                }
            }
        }
        let info = self.info_mut(v);
        (info.int, info.len, info.cond, info.class) = (int, len, cond, class);
        (info.args, info.fields, info.shape, info.is_none, info.content) = (args, fields, shape, is_none, content);
        v
    }

    // ── 文 ────────────────────────────────────────────────────────────────────

    pub(super) fn exec_body(&mut self, st: &mut State, body: &[Stmt]) {
        for s in body {
            if st.dead {
                return;
            }
            self.exec(st, s);
        }
    }

    /// ブロックの本体（中で宣言した名前は、出たら消える）。
    pub(super) fn exec_block(&mut self, st: &mut State, body: &[Stmt]) {
        let depth = st.slots.len();
        self.exec_body(st, body);
        st.leave(depth);
    }

    fn exec(&mut self, st: &mut State, s: &Stmt) {
        if self.quiet > 0 {
            self.fuel = self.fuel.saturating_sub(1);
        }
        if let Some(p) = s.position() {
            self.stmt_pos = Some(p.clone());
        }
        for d in super::reach::decorators(s) {
            self.eval(st, d);
            if self.reach.outer_call(&self.module, d, &[]) {
                self.outer_call(st);
            }
        }
        match s {
            Stmt::Expr(e, _) => {
                self.eval(st, e);
            }
            Stmt::Let(name, ann, e, _) | Stmt::Const(name, ann, e, _) => {
                let v = self.eval(st, e);
                self.bind(st, name, ann.as_deref(), v, false, e);
            }
            Stmt::Mut(name, ann, e, _) => {
                let v = self.eval(st, e);
                self.bind(st, name, ann.as_deref(), v, true, e);
            }
            Stmt::LetTuple { targets, value, .. } => {
                let v = self.eval(st, value);
                for (i, t) in targets.iter().enumerate() {
                    let (name, mutable) = match t {
                        TupleTarget::Let(n) | TupleTarget::Bare(n) => (n, false),
                        TupleTarget::Mut(n) => (n, true),
                        TupleTarget::Wildcard => continue,
                    };
                    let e = self.elem_of(v, &Poly::constant(i as i128));
                    let e = if mutable { self.copy_of(e) } else { e };
                    self.terms.label(e, || name.clone());
                    st.declare(self.var(name, mutable), e);
                }
            }
            Stmt::Static(name, e, _) => {
                self.eval(st, e);
                let v = self.unknown();
                st.declare(VarDecl { open: Open::Rebound, always: true, owner: Owner::Outer, ..VarDecl::new(name, true) }, v);
            }
            Stmt::Assign { name, value, .. } => {
                let v = self.eval(st, value);
                self.assign_var(st, name, v, value.anchor_span(), None);
            }
            Stmt::CompoundAssign { name, op, value, .. } => {
                let cur = self.read_var(st, name);
                let v = self.eval(st, value);
                let r = self.binary(st, op, cur, v, None);
                let sized = st.find(name).is_some_and(|i| st.slots[i].decl.shape.as_deref().is_some_and(is_sized_list));
                match sized {
                    true => self.report(value.anchor_span(), ProblemKind::Resize { place: name.clone(), op: format!("{}=", op.as_str()) }),
                    false => self.assign_var(st, name, r, value.anchor_span(), Some(op)),
                }
            }
            Stmt::AttrAssign { target, value, .. } => {
                let v = self.eval(st, value);
                self.check_size_init(st, target, v, value.anchor_span().or(target.anchor_span()));
                self.write_place(st, target, v, value.anchor_span().or(target.anchor_span()));
            }
            Stmt::AttrCompoundAssign { target, op, value, .. } => {
                let cur = self.eval(st, target);
                let v = self.eval(st, value);
                let r = self.binary(st, op, cur, v, None);
                let sized = self.place_shape(st, target).as_ref().is_some_and(is_sized_list);
                match sized {
                    true => self.report(
                        target.anchor_span(),
                        ProblemKind::Resize { place: crate::dep_syntax::shown(target), op: format!("{}=", op.as_str()) },
                    ),
                    false => self.write_place(st, target, r, target.anchor_span()),
                }
            }
            Stmt::If { branches, else_body, .. } => self.exec_if(st, branches, else_body.as_deref()),
            Stmt::Match { subject, arms, .. } => self.exec_match(st, subject, arms),
            Stmt::While { cond, body, .. } => {
                self.exec_while(st, cond, body, false);
            }
            Stmt::For { targets, mut_targets, iter, body, .. } => {
                self.exec_for(st, targets, *mut_targets, iter, body, false);
            }
            Stmt::Block(body) => self.exec_block(st, body),
            Stmt::Return(e, _) => {
                let v = match e {
                    Some(e) => self.eval(st, e),
                    None => self.new_value(Info { is_none: true, ..Info::default() }),
                };
                let ret = self.frames.iter().rev().find_map(|f| match f {
                    Frame::Fn { ret } => Some(ret.clone()),
                    _ => None,
                });
                if let Some(Some(shape)) = ret {
                    let at = e.as_ref().and_then(Expr::anchor_span);
                    self.check_fits(st, v, &shape, at, "the return value");
                }
                st.dead = true;
            }
            Stmt::Raise { exc, .. } => {
                if let Some(e) = exc {
                    self.eval(st, e);
                }
                st.dead = true;
            }
            Stmt::Break(_) => self.jump(st, true),
            Stmt::Continue(_) => self.jump(st, false),
            Stmt::BlockReturn(e, _) => {
                let v = self.eval(st, e);
                let at = self.frames.iter().rposition(|f| matches!(f, Frame::Value { .. } | Frame::Fn { .. }));
                if let Some(Frame::Value { depth, outs }) = at.map(|i| &mut self.frames[i]) {
                    let mut out = st.clone();
                    out.leave(*depth);
                    outs.push((out, v));
                }
                st.dead = true;
            }
            Stmt::LoopYield(e, _) => {
                let v = self.eval(st, e);
                self.count_yield(st, v);
            }
            Stmt::Yield(e, _) => {
                self.eval(st, e);
                // 続きが走るまでの間に、使う側の文が走る
                self.outer_call(st);
            }
            Stmt::Freeze(name, _) => {
                if let Some(i) = st.find(name) {
                    let v = self.read_var(st, name);
                    let mut decl = (*st.slots[i].decl).clone();
                    (decl.mutable, decl.open, decl.always, decl.owner) = (false, Open::Never, false, Owner::Here);
                    st.slots[i] = Slot { decl: Rc::new(decl), val: v };
                }
            }
            // 最上位の関数は表にある（変数にしない。オーバーロードと、後ろで定義した関数の呼び出しも表で引く）
            Stmt::FnDef { .. } if self.top_fns.contains_key(&std::ptr::from_ref(s)) => {
                let info = Rc::clone(&self.top_fns[&std::ptr::from_ref(s)]);
                let same = self.tables.fns.get(&super::sigs::qualify(&self.module, &info.name)).map_or(1, Vec::len);
                self.check_fn_uses(&info, same, has_decorators(s), s.position());
                self.check_fn(st, s, &info, None);
            }
            Stmt::FnDef { name, .. } => {
                let info = Rc::new(self.tables.fn_info(s, &self.module.clone(), None));
                let same = st.find(name).is_some_and(|i| st.slots[i].decl.func.is_some());
                self.check_fn_uses(&info, 1 + usize::from(same), has_decorators(s), s.position());
                let v = self.unknown();
                st.declare(VarDecl { func: Some(Rc::clone(&info)), ..VarDecl::new(name, false) }, v);
                self.check_fn(st, s, &info, None);
            }
            Stmt::Try { body, handlers, finally_body, .. } => {
                // 本体の途中のどこからでも `except` へ来るので、本体が触る変数は何も分からないとみなす
                let mut at_raise = st.clone();
                let names = self.reach.writes(&self.module, body, None);
                let touched = self.touched(st, &names);
                self.forget(&mut at_raise, &touched);
                self.exec_block(st, body);
                let depth = at_raise.slots.len();
                let mut outs = vec![std::mem::take(st)];
                for h in handlers {
                    let mut s = at_raise.clone();
                    if let Some(name) = &h.name {
                        let v = self.unknown();
                        s.declare(VarDecl::new(name, h.name_mut), v);
                    }
                    self.exec_body(&mut s, &h.body);
                    s.leave(depth);
                    outs.push(s);
                }
                let mut out = self.join_all(outs);
                if let Some(f) = finally_body {
                    if out.dead {
                        // `return` / `raise` で出るときも `finally` は走る
                        self.exec_block(&mut at_raise, f);
                    } else {
                        self.exec_block(&mut out, f);
                    }
                }
                *st = out;
            }
            // 別のスレッドで走る本体。`mut` は共有され、`let` は写される
            Stmt::AsyncAssign { stmts, .. } => {
                let inner = self.enter_scope(st, true);
                self.nested_body(inner, stmts);
                let names = self.reach.task_writes(&self.module, stmts);
                self.scramble(st, &names, Touch::All);
            }
            Stmt::GenDef { body, params, .. } => self.check_gen(st, params, body, None),
            Stmt::ClassDef { name, body, .. } => {
                super::reach::field_inits(body).for_each(|e| {
                    self.eval(st, e);
                });
                self.check_class(st, s, name, body);
            }
            // 本体のメソッドは、クラスに入れた写しで見る
            Stmt::TraitDef { body, .. } => super::reach::field_inits(body).for_each(|e| {
                self.eval(st, e);
            }),
            Stmt::Import { module, body, bind, .. } => {
                self.check_module(&module.join("."), body);
                if let Some(b) = bind {
                    self.declare_unknown(st, &b.name);
                }
            }
            Stmt::FromImport { module, body, names, .. } => {
                self.check_module(&module.join("."), body);
                for (orig, alias) in names {
                    self.declare_imported(st, alias.as_ref().unwrap_or(orig));
                }
            }
            // 式だけを持つ文
            Stmt::EventSubscribe { source, handler, .. } | Stmt::EventUnsubscribe { source, handler, .. } => {
                self.eval(st, source);
                self.eval(st, handler);
            }
            Stmt::DebugLet(_, e) => {
                self.eval(st, e);
            }
            Stmt::ProtocolDef { .. } | Stmt::EnumDef { .. } | Stmt::NewTypeDef { .. } => {}
            // クラスの本体のフィールドは `check_class` が見る
            Stmt::Field { .. } | Stmt::Pass | Stmt::BreakPoint { .. } => {}
            // 展開の後には残らない
            Stmt::MetaFnDef { .. } | Stmt::Quote(_) | Stmt::MetaDecorated { .. } => {}
            Stmt::TagDef { name, span, .. } => {
                let bad = self.tables.tag_in(&self.module, name).and_then(|(_, t)| self.tables.tag_test(t).err());
                if let Some(why) = bad {
                    self.report(Some(span), ProblemKind::BadTag { tag: name.clone(), why });
                }
            }
        }
        if self.reach.stmt_runs_python(s) {
            self.outer_call(st);
        }
    }

    /// 型に `<| |>` を書いた、モジュールの最上位の変数 `q`（修飾名）の宣言の形。
    pub(super) fn global_shape(&mut self, q: &str) -> Option<Shape> {
        let (module, ty) = self.tables.globals.get(q).cloned()?;
        Some(self.shape_of(&ty, &Env { module, ..Env::default() }))
    }

    /// `from m import name` が束縛する変数。表に載っている関数・クラスは、表から引く（変数にすると見えなくなる）。
    fn declare_imported(&mut self, st: &mut State, name: &str) {
        let known = self.reg.resolve(name);
        if self.tables.fns.contains_key(&*known) || self.tables.classes.contains_key(&*known) || st.find(name).is_some() {
            return;
        }
        let q = self.tables.resolve_in(&self.module, name);
        let shape = self.global_shape(&q).map(Rc::new);
        let int = self.tables.consts.get(&q).copied().map(Poly::constant);
        // 中身は、取り込んだ先の関数が書き換えうる
        let open = if int.is_some() { Open::Never } else { Open::Contents };
        let always = open > Open::Never && self.reach.outer_implicit();
        let v = self.new_value(Info { int, shape: shape.clone(), ..Info::default() });
        self.terms.label(v, || name.to_string());
        st.declare(VarDecl { open, always, owner: Owner::Shared, shape, ..VarDecl::new(name, false) }, v);
    }

    /// 本体 `body` が読む、まだ宣言されていない外側の変数: 取り込んだモジュールの変数（`m.x`）と、`later` なら関数の定義より後ろで
    /// 宣言した大域。読むたびに別の値にしないために、本体の頭で宣言しておく。
    fn declare_outside(&mut self, st: &mut State, body: &[Stmt], later: bool) {
        let mut names: Vec<String> = Vec::new();
        let mut vars: Vec<(String, String)> = Vec::new();
        super::reach::each_expr(body, &mut |e| match e {
            Expr::Ident { name, .. } if later && self.toplevel.contains_key(name) && !names.contains(name) => names.push(name.clone()),
            Expr::Attr { object, attr, .. } => {
                let Some(path) = super::eval::dotted(object) else { return };
                let Some(q) = self.reg.scopes.module_member(&path, attr).filter(|_| self.names_module(object)) else { return };
                let t = self.tables;
                if !t.fns.contains_key(&q) && !t.classes.contains_key(&q) && !t.consts.contains_key(&q) {
                    let root = path.split('.').next().unwrap_or_default().to_string();
                    if !vars.contains(&(q.clone(), root.clone())) {
                        vars.push((q, root));
                    }
                }
            }
            _ => {}
        });
        for name in names {
            if st.find(&name).is_some() || self.const_named(&self.module, &name).is_some() {
                continue;
            }
            let (origin, ann, init) = self.toplevel[&name].clone();
            let mutable = match origin {
                DeclOrigin::Mut | DeclOrigin::TupleMut => true,
                DeclOrigin::Let | DeclOrigin::TupleLet => false,
                DeclOrigin::FromImport => {
                    self.declare_imported(st, &name);
                    continue;
                }
                _ => continue,
            };
            let shape = self.global_shape(&super::sigs::qualify(&self.module, &name)).map(Rc::new);
            let v = self.new_value(Info { shape: shape.clone(), ..Info::default() });
            self.terms.label(v, || name.clone());
            let parts = self.parts_of(ann.as_deref(), init.as_ref());
            let module = Rc::clone(&self.module);
            match (ann, init) {
                (Some(a), _) => self.typed_by_ann(v, &a, &module),
                (None, Some(t)) => self.typed(v, &t),
                (None, None) => {}
            }
            let mut decl = VarDecl { shape, parts, ..VarDecl::new(&name, mutable) };
            if mutable {
                (decl.open, decl.owner, decl.always) = (Open::Rebound, Owner::Outer, self.reach.outer_implicit());
            }
            st.declare(decl, v);
        }
        for (q, root) in vars {
            if let Some(i) = st.find(&q) {
                let mut decl = (*st.slots[i].decl).clone();
                let mut via = decl.via.as_deref().cloned().unwrap_or_default();
                if !via.contains(&root) {
                    via.push(root);
                    decl.via = Some(Rc::new(via));
                    st.slots[i].decl = Rc::new(decl);
                }
                continue;
            }
            let shape = self.global_shape(&q).map(Rc::new);
            let v = self.new_value(Info { shape: shape.clone(), ..Info::default() });
            self.terms.label(v, || q.clone());
            let (open, always, owner, via) = (Open::Rebound, self.reach.outer_implicit(), Owner::Shared, Some(Rc::new(vec![root])));
            st.declare(VarDecl { open, always, owner, via, shape, ..VarDecl::new(&q, true) }, v);
        }
    }

    fn declare_unknown(&mut self, st: &mut State, name: &str) {
        if st.find(name).is_none() {
            let v = self.unknown();
            st.declare(VarDecl::new(name, false), v);
        }
    }

    /// 注釈 `ann`（無ければ初期値の型）の値から届くものの種類。
    fn parts_of(&self, ann: Option<&str>, init: Option<&InferredType>) -> Option<Rc<Parts>> {
        match ann {
            Some(a) => self.tables.parts(&self.module, &InferredType::from_ann(&self.tables.core_ann(&self.module, a))?),
            None => self.tables.parts(&self.module, init?),
        }
    }

    /// `let` / `mut` / `const` の束縛。
    fn bind(&mut self, st: &mut State, name: &str, ann: Option<&str>, v: ValueId, mutable: bool, e: &Expr) {
        let mut decl = self.var(name, mutable);
        if mutable {
            decl.parts = self.parts_of(ann, self.reach.type_of(e).as_ref());
        }
        let module = Rc::clone(&self.module);
        if let Some(a) = ann {
            if let Some(ty) = self.tables.refined_ty(&module, a) {
                let env = self.local_env(st, false);
                self.check_ann(&ty, None, &Place { env: &env, params: &[], in_type: true }, mutable);
                let shape = self.shape_of(&ty, &env);
                self.check_fits(st, v, &shape, e.anchor_span(), &format!("`{name}`"));
                decl.shape = Some(Rc::new(shape));
            }
        }
        let v = if mutable { self.copy_of(v) } else { v };
        if let Some(a) = ann {
            if let Some(s) = decl.shape.clone() {
                self.declare_shape(v, &s);
            }
            self.typed_by_ann(v, a, &module);
        }
        self.terms.label(v, || name.to_string());
        st.declare(decl, v);
    }

    /// `name = v`（複合代入の結果も）。
    fn assign_var(&mut self, st: &mut State, name: &str, v: ValueId, at: Option<&Span>, _op: Option<&BinOp>) {
        let Some(i) = st.find(name) else { return };
        if let Some(shape) = st.slots[i].decl.shape.clone() {
            self.check_fits(st, v, &shape, at, &format!("`{name}`"));
        }
        let v = self.copy_of(v);
        self.apply_declared(st, i, v);
        st.slots[i].val = v;
    }

    pub(super) fn exec_if(&mut self, st: &mut State, branches: &[(Expr, Vec<Stmt>)], else_body: Option<&[Stmt]>) {
        let depth = st.slots.len();
        let mut cur = std::mem::take(st);
        let mut outs = Vec::with_capacity(branches.len() + 1);
        for (cond, body) in branches {
            let v = self.eval(&mut cur, cond);
            let c = self.info(v).cond.clone().unwrap_or(Cond::Opaque);
            let mut then = cur.clone();
            then.assume(c.clone());
            self.exec_body(&mut then, body);
            then.leave(depth);
            outs.push(then);
            cur.assume(c.negate());
        }
        if let Some(body) = else_body {
            self.exec_body(&mut cur, body);
            cur.leave(depth);
        }
        outs.push(cur);
        *st = self.join_all(outs);
    }

    pub(super) fn exec_match(&mut self, st: &mut State, subject: &Expr, arms: &[crate::ast::MatchArm]) {
        use crate::ast::MatchPattern;
        let depth = st.slots.len();
        let subj = self.eval(st, subject);
        // `case` の比較は、Python のものなら `__eq__` を呼ぶ
        let python = self.reach.maybe_python(subject);
        let mut cur = std::mem::take(st);
        let mut outs = Vec::with_capacity(arms.len() + 1);
        for arm in arms {
            let c = match &arm.pattern {
                // `case _:` は残り全部
                MatchPattern::Case(Expr::Ident { name, .. }) if name == "_" => Cond::True,
                MatchPattern::Case(p) => {
                    let v = self.eval(&mut cur, p);
                    if python {
                        self.outer_call(&mut cur);
                    }
                    match (&self.info(subj).int, &self.info(v).int) {
                        (Some(a), Some(b)) => Cond::eq(a, b),
                        _ => Cond::Opaque,
                    }
                }
                MatchPattern::IsType(t) => self.is_type(&cur, subj, t),
            };
            let mut then = cur.clone();
            then.assume(c.clone());
            self.exec_body(&mut then, &arm.body);
            then.leave(depth);
            outs.push(then);
            if matches!(c, Cond::True) {
                cur.dead = true;
                break;
            }
            cur.assume(c.negate());
        }
        outs.push(cur);
        *st = self.join_all(outs);
    }

    /// `break` / `continue`。
    fn jump(&mut self, st: &mut State, is_break: bool) {
        let at = self.frames.iter().rposition(|f| matches!(f, Frame::Loop { .. } | Frame::Fn { .. }));
        if let Some(Frame::Loop { depth, breaks, continues, .. }) = at.map(|i| &mut self.frames[i]) {
            let mut out = st.clone();
            out.leave(*depth);
            if is_break { breaks.push(out) } else { continues.push(out) }
        }
        st.dead = true;
    }

    // ── 定義 ──────────────────────────────────────────────────────────────────

    /// 今の関数の中で宣言する変数。
    pub(super) fn var(&self, name: &str, mutable: bool) -> VarDecl {
        let mut d = VarDecl::new(name, mutable);
        if let (true, Some(names)) = (mutable, self.unsettled.last()) {
            d.open = names.open(name);
            d.always = names.always.contains(name) || (d.open > Open::Never && self.reach.outer_implicit());
        }
        d
    }

    /// 入れ子の本体（関数・タスク）から見た外側の状態: `mut` は、本体が走る時には別の値になっているかもしれない。
    /// `interleaved`: 本体の途中で外側の文も走る（ジェネレータ・タスク）。
    fn enter_scope(&mut self, st: &State, interleaved: bool) -> State {
        let mut out = st.clone();
        for i in 0..out.slots.len() {
            let mut d = (*out.slots[i].decl).clone();
            if !d.mutable && d.open == Open::Never {
                continue;
            }
            let rebound = |s: &Unsettled| s.rebound.contains(&*d.name);
            // `self` は付け替えられない（値の引数はそのまま）
            let bound = !d.mutable || &*d.name == "self";
            let again = !bound && (interleaved || d.via.is_some() || self.unsettled.last().is_none_or(rebound));
            d.open = if again { Open::Rebound } else { Open::Contents.max(d.open) };
            d.owner = if d.owner == Owner::Here { Owner::Outer } else { d.owner };
            d.always |= self.reach.outer_implicit();
            out.slots[i].decl = Rc::new(d);
            let v = if bound { self.havoc(out.slots[i].val, Touch::All) } else { self.unknown() };
            self.apply_declared(&out, i, v);
            out.slots[i].val = v;
        }
        out
    }

    /// 別のフレームの本体を、値を返さない関数として歩く。
    fn nested_body(&mut self, mut st: State, body: &[Stmt]) {
        if self.quiet > 0 {
            return;
        }
        let names = self.reach.unsettled(&self.module, body);
        self.declare_outside(&mut st, body, true);
        self.run_frame(&mut st, body, None, names);
    }

    /// ジェネレータの本体。`this` はメソッドの `self` のクラスの修飾名。
    fn check_gen(&mut self, outer: &State, params: &[Param], body: &[Stmt], this: Option<&str>) {
        let mut st = self.enter_scope(outer, true);
        self.check_defaults(&st, params);
        for p in params {
            let v = self.unknown();
            self.terms.label(v, || p.name.clone());
            if let Some(c) = this.filter(|_| p.name == "self") {
                self.instance_of(v, c);
            }
            st.declare(VarDecl::new(&p.name, p.mutable), v);
        }
        self.nested_body(st, body);
    }

    /// 仮引数の既定値。呼び出しのたびに、関数の外側の名前で計算する（`st` は仮引数を宣言する前の状態）。
    fn check_defaults(&mut self, st: &State, params: &[Param]) {
        let body: Vec<Stmt> = super::reach::defaults(params).map(|(_, e)| Stmt::Expr(e.clone(), Span::unknown())).collect();
        if body.is_empty() || self.quiet > 0 {
            return;
        }
        self.nested_body(st.clone(), &body);
        // `mut` の仮引数は既定値を写さない
        let mut st = st.clone();
        self.declare_outside(&mut st, &body, true);
        for (p, e) in super::reach::defaults(params).filter(|(p, _)| p.mutable) {
            if let Some(b) = self.breakable_place(&mut st, e) {
                self.report(e.anchor_span(), b.problem(format!("binding it to the `mut` parameter `{}` as the default", p.name)));
            }
        }
    }

    /// 関数の本体を歩く（ループの深さ・行き先・試し歩きの残りを切り替える）。
    fn run_frame(&mut self, st: &mut State, body: &[Stmt], ret: Option<Rc<Shape>>, names: Unsettled) {
        let depth = std::mem::replace(&mut self.depth, 0);
        let fuel = std::mem::replace(&mut self.fuel, FUEL);
        let pos = self.stmt_pos.clone();
        let frames = std::mem::replace(&mut self.frames, vec![Frame::Fn { ret }]);
        self.unsettled.push(names);
        self.exec_body(st, body);
        self.unsettled.pop();
        (self.depth, self.fuel, self.stmt_pos, self.frames) = (depth, fuel, pos, frames);
    }

    /// 関数・メソッドの本体を照らす。`this` はメソッドの `self` のクラスの修飾名。
    pub(super) fn check_fn(&mut self, outer: &State, def: &Stmt, info: &Rc<FnInfo>, this: Option<&str>) {
        let Stmt::FnDef { body, params: written, .. } = def else { return };
        if self.quiet > 0 {
            return;
        }
        let mut st = self.enter_scope(outer, false);
        self.check_defaults(&st, written);
        let names = self.reach.unsettled(&info.module, body);
        let mut env = Env { module: Rc::clone(&info.module), ..Env::default() };
        for n in &info.values {
            let v = self.unknown();
            self.terms.label(v, || n.clone());
            let p = self.terms.poly(Term::Int(v));
            self.info_mut(v).int = Some(p.clone());
            env.values.insert(n.clone(), p);
            st.declare(VarDecl::new(n, false), v);
        }
        let mut params = Vec::with_capacity(info.params.len());
        for p in &info.params {
            let v = self.unknown();
            self.terms.label(v, || p.name.to_string());
            if &*p.name == "self" && !info.is_static {
                if let Some(c) = this {
                    self.instance_of(v, c);
                    let args = self.info(v).args.clone();
                    env.values.extend(args);
                }
            }
            env.names.insert(Rc::clone(&p.name), v);
            params.push(v);
        }
        // 値の式はほかの仮引数を見る（`list[float]<|n|>`）ので、整数の仮引数を先に決める
        for pass in 0..2 {
            for (p, v) in info.params.iter().zip(&params) {
                let sized = p.ty.as_deref().is_some_and(Ty::has_values);
                if (pass == 0) == sized || p.variadic {
                    continue;
                }
                if let Some(t) = &p.ty {
                    let shape = self.shape_of(t, &env);
                    if shape.refined() {
                        self.info_mut(*v).shape = Some(Rc::new(shape));
                    }
                }
                if let Some(a) = &p.ann {
                    self.typed_by_ann(*v, a, &info.module);
                }
            }
        }
        if info.refined() {
            self.check_fn_decl(info, &env, def.position());
        }
        for c in &info.conds {
            let c = self.decl_cond(c, &env);
            st.assume(c);
        }
        for (p, v) in info.params.iter().zip(&params) {
            // 長さは 0 以上（`<|N|>` の `N` は長さの記号そのものではないので、ここで足す）
            if let Some(len) = self.info(*v).len.clone() {
                st.assume(Cond::Ge(len));
            }
            // インスタンスの、リストの長さになっている値の引数も。`__init__` の `self` はまだ組み立てている途中（`check_size_init`）
            if let Some(c) = self.info(*v).class.clone().filter(|_| !(info.name == "__init__" && &*p.name == "self")) {
                for n in c.sizes() {
                    if let Some(p) = self.info(*v).args.get(n).cloned() {
                        st.assume(Cond::Ge(p));
                    }
                }
            }
            let mut shape = p.ty.as_deref().filter(|t| t.refined()).and(self.info(*v).shape.clone());
            let name = if p.variadic { "local::args" } else { &*p.name };
            if &*p.name == "self" && self.info(*v).class.as_ref().is_some_and(|c| !c.values.is_empty()) {
                // `self` は付け替えられないので、値の引数は変わらない
                shape = shape.or_else(|| Some(Rc::new(self.describe(&st, *v))));
            }
            let mut decl = VarDecl { shape, ..VarDecl::new(name, p.mutable) };
            if p.mutable {
                decl.open = names.open(name).max(Open::Contents);
                // 自動の `__init__` は引数を写すだけで、途中に利用者のコードは走らない
                decl.always = info.stores.is_none() && (names.always.contains(name) || self.reach.outer_implicit());
                decl.owner = Owner::Shared;
                decl.parts = match this {
                    Some(c) if name == "self" => self.tables.parts(&info.module, &InferredType::NamedInstance(c.to_string())),
                    _ => p.ann.as_deref().filter(|_| !p.variadic).and_then(|a| self.parts_of(Some(a), None)),
                };
            }
            st.declare(decl, *v);
        }
        self.declare_outside(&mut st, body, true);
        let ret = info.ret.as_deref().map(|t| self.shape_of(t, &env)).filter(Shape::refined).map(Rc::new);
        let outer_values = self.values.clone();
        self.values.extend(env.values);
        self.run_frame(&mut st, body, ret, names);
        self.values = outer_values;
    }

    fn check_class(&mut self, st: &State, def: &Stmt, name: &str, body: &[Stmt]) {
        if self.quiet > 0 {
            return;
        }
        let qualified = super::sigs::qualify(&self.module, name);
        let Some(ci) = self.tables.classes.get(&qualified).cloned() else { return };
        if ci.decorated && ci.refined() {
            self.lost(name, "cannot be decorated with `@` (the decorator receives it as a plain class)", def.position());
        }
        self.check_fields(&ci, body);
        let outer = self.self_class.replace(Rc::clone(&ci));
        let mut nth: HashMap<&str, usize> = HashMap::new();
        for m in body {
            if let Stmt::GenDef { params, body, .. } = m {
                self.check_gen(st, params, body, Some(&qualified));
            }
            let Stmt::FnDef { name, .. } = m else { continue };
            let k = nth.entry(name.as_str()).or_default();
            let info = ci.methods.get(name).and_then(|ms| ms.get(*k)).cloned();
            *k += 1;
            if let Some(info) = info {
                self.stmt_pos = m.position().cloned().or(self.stmt_pos.take());
                let same = ci.methods.get(name).map_or(1, Vec::len);
                self.check_fn_uses(&info, same, has_decorators(m), m.position());
                self.check_method_uses(&ci, &info, m.position());
                if let Stmt::FnDef { body, .. } = m {
                    self.check_value_inits(&ci, &info, body, m.position());
                }
                self.check_fn(st, m, &info, Some(&qualified));
            }
        }
        self.self_class = outer;
    }

    /// フィールドの型の `<| |>`: クラスの値の引数と定数だけを使える。
    fn check_fields(&mut self, ci: &Rc<ClassInfo>, body: &[Stmt]) {
        let mut env = Env { module: Rc::clone(&ci.module), ..Env::default() };
        for n in &ci.values {
            let v = self.unknown();
            self.terms.label(v, || n.clone());
            env.values.insert(n.clone(), self.terms.poly(Term::Int(v)));
        }
        for m in body {
            let Stmt::Field { name, .. } = m else { continue };
            if let Some(f) = ci.fields.get(name) {
                self.check_ann(&f.ty, m.position(), &Place { env: &env, params: &[], in_type: true }, matches!(f.kind, FieldKind::Mut));
            }
        }
    }

    /// 取り込んだモジュールの本体（1 回だけ）。モジュールの大域は、取り込む側から見えない。
    fn check_module(&mut self, key: &str, body: &[Stmt]) {
        if key.is_empty() || body.is_empty() || !self.modules_done.insert(key.to_string()) {
            return;
        }
        let prev = self.reg.scopes.enter(key);
        let module = std::mem::replace(&mut self.module, Rc::from(key));
        self.run_module(body);
        self.module = module;
        self.reg.scopes.leave(prev);
    }

    /// モジュール（かメインのプログラム）の最上位を歩く。
    pub(super) fn run_module(&mut self, body: &[Stmt]) {
        let mut nth: HashMap<&str, usize> = HashMap::new();
        for s in body {
            if let Stmt::FnDef { name, .. } = s {
                let k = nth.entry(name.as_str()).or_default();
                let info = self.tables.fns.get(&super::sigs::qualify(&self.module, name)).and_then(|fs| fs.get(*k));
                self.top_fns.extend(info.map(|i| (std::ptr::from_ref(s), Rc::clone(i))));
                *k += 1;
            }
        }
        let mut toplevel = HashMap::new();
        for s in body {
            let init = match s {
                Stmt::Let(_, _, e, _) | Stmt::Mut(_, _, e, _) => self.reach.type_of(e),
                _ => None,
            };
            crate::decl_names::each_declared_name(s, &mut |n, origin, ann| {
                toplevel.insert(n.to_string(), (origin, ann.cloned(), init.clone()));
            });
        }
        let outer = std::mem::replace(&mut self.toplevel, Rc::new(toplevel));
        let mut st = State::default();
        let names = self.reach.unsettled(&self.module, body);
        self.declare_outside(&mut st, body, false);
        self.run_frame(&mut st, body, None, names);
        self.toplevel = outer;
    }
}

/// 枝だけで成り立つ条件（多すぎれば、新しい値についての等式だけを残す）。
fn branch_facts(mut only: Vec<Cond>, eqs: Vec<Cond>) -> Cond {
    if only.len() > 12 {
        only.clear();
    }
    only.extend(eqs);
    Cond::And(only)
}

/// `a` と `b` の真偽が同じ。
fn iff(a: &Cond, b: &Cond) -> Cond {
    match b {
        Cond::True => a.clone(),
        Cond::False => a.negate(),
        b => Cond::Or(vec![Cond::And(vec![a.clone(), b.clone()]), Cond::And(vec![a.negate(), b.negate()])]),
    }
}

/// 長さを書いたリストの形か。
pub(super) fn is_sized_list(s: &Shape) -> bool {
    match s {
        Shape::Named { name, values: Some(_), .. } => name == "list",
        Shape::Union(ts) => ts.iter().any(is_sized_list),
        _ => false,
    }
}

/// 関数の定義に `@装飾子` が付いているか。
fn has_decorators(def: &Stmt) -> bool {
    matches!(def, Stmt::FnDef { decorators, .. } if !decorators.is_empty())
}

/// 名前の集まり。
pub(super) type Names = HashSet<String>;
