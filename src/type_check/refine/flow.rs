// type_check/refine/flow.rs — 文を順に歩き、事実を集めながら条件を照らす（dependent_types_plan.md の D-2・D-3）。
//
// 1 つの関数の本体を上から歩く。変数は値の番号を指し（`state.rs`）、`if` の条件は枝の中の事実になる。枝が合流したら、枝ごとに違う
// 値を新しい番号の値にして「どちらかの枝の値と同じ」という事実を足す。`return` / `raise` で終わる枝は合流しないので、その後の文では
// 条件の否定が事実として残る。

mod fits;
mod ifaces;
mod scopes;
mod stmts;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use super::linear::{Cond, Poly, Verdict};
use super::reach::{Reach, Unsettled};
use super::sigs::{ClassInfo, FnInfo, Tables};
use super::state::{Facts, Open, Slot, State, VarDecl};
use super::terms::{Term, Terms, ValueId};
use super::ty::Shape;
use super::value::Info;
use crate::ast::Stmt;
use crate::decl_names::DeclOrigin;
use crate::token::Span;
use crate::type_check::annotations::AstAnnotations;
use crate::type_check::errors::TypeErrorKind;
use crate::type_check::registry::TypeRegistry;
use crate::type_check::types::InferredType;
use crate::type_check::TypeChecker;
use stmts::{branch_facts, has_decorators};

/// 見つけた問題（静的エラーになる）。
#[derive(Debug, Clone)]
pub(crate) enum ProblemKind {
    /// 条件が決して成り立たない（「合わない」）。`what` は求めたもの、`got` は分かっていること。
    Fails { what: String, got: String },
    /// 条件が成り立つと示せない（「不明」）。
    Unproven { what: String, got: String },
    /// 値テンプレートが決まらない。
    Undetermined { value: String, func: String, hint: String },
    /// 長さを固定したリストの長さを変える操作。
    Resize { place: String, op: String },
    /// 前提条件・値テンプレートに書けない式。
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
    /// 値テンプレート
    pub(super) values: HashMap<String, ValueId>,
    pub(super) module: Rc<str>,
}

pub(super) struct Flow<'a> {
    pub(super) tc: &'a TypeChecker,
    pub(super) reg: &'a TypeRegistry,
    pub(super) ann: &'a AstAnnotations,
    pub(super) tables: &'a Tables,
    pub(super) terms: Terms,
    pub(super) vals: Vec<Info>,
    /// 同じ数の値のうち、タグの事実を付ける 1 つ（`is_even(n + 1)` の `n + 1` と、後の `n + 1` は別の番号になる）
    pub(super) same_int: HashMap<Poly, ValueId>,
    /// 番号（`codes.rs`）から作った値
    pub(super) coded: HashMap<Poly, ValueId>,
    /// 読んだ型注釈（モジュールごと）
    pub(super) types: HashMap<String, HashMap<String, Option<Rc<InferredType>>>>,
    /// 型検査が式に付けた型の写し（同じ型を何度も写さない）
    pub(super) seen_types: HashMap<*const InferredType, Rc<InferredType>>,
    /// 変わらない大域の値（修飾名）
    pub(super) globals: HashMap<String, ValueId>,
    /// 今のモジュールの最上位に書いた `let` / `const` / `enum` の文と、その修飾名
    top_decls: HashMap<*const Stmt, String>,
    pub(super) problems: Vec<Problem>,
    /// 1 以上なら、条件を照らさない（ループの間も成り立つ条件を探す試し歩き）
    pub(super) quiet: u32,
    /// ループの入れ子の深さ
    pub(super) depth: u32,
    pub(super) frames: Vec<Frame>,
    /// 試し歩きに使ってよい残りの文の数（尽きたら、ループの条件を探さない）
    pub(super) fuel: u32,
    pub(super) module: Rc<str>,
    /// 今の関数（とその外側の関数・クラス）の値テンプレート。関数の中に書いた `<| |>` から見える
    pub(super) values: HashMap<String, ValueId>,
    /// 今歩いているメソッドのクラス（`Self(..)`）
    pub(super) self_class: Option<Rc<ClassInfo>>,
    /// 呼び出しが何に届くか
    pub(super) reach: Rc<Reach<'a>>,
    /// 歩いている関数ごとの、見えない所で書き換わりうる名前（[`Reach::unsettled`]）
    unsettled: Vec<Unsettled>,
    /// 今のモジュールの最上位で宣言する名前と、その型（書いた注釈・初期値の型）
    pub(super) toplevel: Rc<HashMap<String, (DeclOrigin, Option<String>, Option<InferredType>)>>,
    /// 最上位の関数の定義と、表の中のシグネチャ
    top_fns: HashMap<*const Stmt, Rc<FnInfo>>,
    /// 歩き終えたモジュール
    modules_done: HashSet<String>,
    /// 今の文の位置（位置を持たない式の問題はここを指す）
    stmt_pos: Option<Span>,
    /// 今照らしている引数: タグが足りないときに出す、型の合わない引数のエラー
    pub(super) passing: Option<TypeErrorKind>,
    /// 前提条件の式を走らせている深さ（`asked.rs`）
    pub(super) asking: u32,
    /// 前提条件に書いた呼び出しの結果を、引数だけでは決められなかった理由
    pub(super) unkeyed: Option<String>,
    /// 替えた見え方（[`Self::aside`] が戻す）
    pub(super) swapped: Vec<(ValueId, super::value::Seen)>,
}

/// 1 つの関数の試し歩きで歩いてよい文の数。
const FUEL: u32 = 20_000;

impl<'a> Flow<'a> {
    pub(super) fn new(tc: &'a TypeChecker, tables: &'a Tables, stmts: &'a [Stmt]) -> Self {
        let (reg, ann) = (&tc.registry, &tc.annotations);
        Flow {
            reach: Rc::new(Reach::new(stmts, reg, tables, ann)),
            tc,
            reg,
            ann,
            tables,
            terms: Terms::default(),
            vals: Vec::new(),
            same_int: HashMap::new(),
            coded: HashMap::new(),
            types: HashMap::new(),
            seen_types: HashMap::new(),
            globals: HashMap::new(),
            top_decls: HashMap::new(),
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
            asking: 0,
            unkeyed: None,
            swapped: Vec::new(),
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
    pub(super) fn demand(&mut self, st: &State, c: &Cond, at: Option<&Span>, what: impl FnOnce(&mut Self, bool) -> (String, String)) {
        if self.quiet > 0 {
            return;
        }
        match self.terms.judge(&st.facts.to_vec(), c) {
            Verdict::Holds => {}
            Verdict::Fails => {
                let (what, got) = what(self, true);
                self.report(at, ProblemKind::Fails { what, got });
            }
            Verdict::Unknown => {
                let (what, got) = what(self, false);
                self.report(at, ProblemKind::Unproven { what, got: format!("{got} (check it with `if` first)") });
            }
        }
    }

    // ── 宣言の式 ──────────────────────────────────────────────────────────────
    // 型の `<|N + 1|>` と前提条件 `{..}` は、値テンプレート・仮引数・定数だけを使う式（ほかの式は `decl.rs` が静的エラーにする）。

    // ── 値が型の形に合うか ────────────────────────────────────────────────────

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
                false => {
                    let ty = decl.ty.clone();
                    let alike = self.seen_alike(x.val, y.val, ty.map(|t| move |f: &mut Self, v: ValueId| f.typed(v, &t)));
                    self.merge_values((x.val, y.val, alike), 2, &mut eq_a, &mut eq_b, &mut done)
                }
            };
            self.terms.label(val, || decl.name.to_string());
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

    /// 合流する 2 つの値の見え方が違えば、宣言の型のものとして見直す（`read`）。見え方がどちらの枝でも正しいなら真。
    ///
    /// 片方の枝で `x is A` と確かめた値を代入した変数は、その枝では `A` のものに見える（[`Self::view_as`]）が、もう片方の枝では違う。
    fn seen_alike(&mut self, a: ValueId, b: ValueId, read: Option<impl Fn(&mut Self, ValueId)>) -> bool {
        let name = |f: &Self, v: ValueId| f.info(v).class.as_ref().map(|c| Rc::clone(&c.name));
        let wide: Vec<ValueId> = [a, b].into_iter().filter(|v| self.info(*v).wide).collect();
        if wide.is_empty() || (name(self, a) == name(self, b) && name(self, a).is_some()) {
            return true;
        }
        let Some(read) = read else { return false };
        wide.into_iter().for_each(|v| read(self, v));
        true
    }

    /// 枝ごとに違う値を 1 つの新しい値にする。`alike`: フィールドも合わせてよい（[`Self::seen_alike`]）。`eq_a` / `eq_b` に、それぞれの枝で成り立つ等式を足す。
    fn merge_values(
        &mut self,
        (a, b, alike): (ValueId, ValueId, bool),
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
        let codes = self.known_code(a).zip(self.known_code(b));
        let ty = self.common_type(a, b);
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
        let int = poly(self, x.int.clone(), y.int.clone(), Term::Int(v));
        // 違う型の値として見た時の長さは、合わせられない
        let apart = x.head != y.head && (self.differs_by_type(a) || self.differs_by_type(b));
        let shape = self.merged_shape(a, b);
        let info = self.info_mut(v);
        (info.ty, info.shape) = (ty, shape);
        if x.head == y.head && x.kind == y.kind {
            (info.head, info.kind) = (x.head, x.kind);
        }
        let own = self.own_len(v);
        let len = poly(self, x.len.clone().filter(|_| !apart), y.len.clone(), own);
        let class = x.class.clone().filter(|c| y.class.as_ref().is_some_and(|d| d.name == c.name));
        self.info_mut(v).wide = x.wide || y.wide || class.is_none();
        let mut args = BTreeMap::new();
        if let Some(c) = &class {
            // trait の値テンプレートは、クラスのものから計算し直す（下の `derive_args`）
            for (n, p) in x.args.iter().filter(|(n, _)| c.values.contains(n)) {
                let Some(q) = y.args.get(n) else { continue };
                if p == q {
                    args.insert(n.clone(), p.clone());
                    continue;
                }
                let t = c.values.ty(n).and_then(|t| self.template_type(c, t));
                let me = self.own_arg(v, c, n);
                eq_a.push(self.terms.same(&me, p, t.as_deref()));
                eq_b.push(self.terms.same(&me, q, t.as_deref()));
                args.insert(n.clone(), me);
            }
        }
        // 絞り込んで真偽になった値（`Union[bool, str]`）は、番号で合流する
        let sure = |i: &Info| i.surely(&InferredType::Bool);
        let cond = match (x.cond.clone().filter(|_| sure(&x)), y.cond.clone().filter(|_| sure(&y))) {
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
        if nest > 0 && alike {
            for (n, p) in x.fields {
                let Some(&q) = y.fields.get(&n) else { continue };
                let ann = class.as_ref().and_then(|c| Some((c, c.fields.get(&n)?)));
                let alike = self.seen_alike(p, q, ann.map(|(c, d)| move |f: &mut Self, v: ValueId| f.typed_by_ann(v, &d.ann, &c.module)));
                let f = self.merge_values((p, q, alike), nest - 1, eq_a, eq_b, done);
                fields.insert(n, f);
            }
        }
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
        let known = int.is_some() || cond.is_some() || content.is_some() || is_none;
        let info = self.info_mut(v);
        (info.int, info.len, info.cond, info.class) = (int, len, cond, class);
        (info.args, info.fields, info.is_none, info.content) = (args, fields, is_none, content);
        self.derive_args(v);
        if let Some((p, q)) = codes.filter(|_| !known) {
            match p == q {
                true => self.info_mut(v).code = Some(p),
                false => {
                    let me = self.code_of(v);
                    let t = self.info(v).ty.clone();
                    eq_a.push(self.terms.same(&me, &p, t.as_deref()));
                    eq_b.push(self.terms.same(&me, &q, t.as_deref()));
                }
            }
        }
        v
    }

    /// 2 つの値に共通の型。違うか、分からなければ `Unresolved`。
    fn common_type(&self, a: ValueId, b: ValueId) -> Option<Rc<InferredType>> {
        let (x, y) = (self.info(a), self.info(b));
        let plain = |i: &Info| i.ty.is_none() && i.int.is_some();
        if plain(x) && plain(y) {
            return None;
        }
        let same = self.type_of_value(a).zip(self.type_of_value(b)).filter(|(p, q)| p == q).map(|(p, _)| p);
        Some(same.unwrap_or_else(|| Rc::new(InferredType::Unresolved)))
    }

    // ── 定義 ──────────────────────────────────────────────────────────────────

    /// 今のモジュールの最上位で宣言する変数（関数・クラスではないもの）か。
    pub(super) fn is_toplevel_var(&self, name: &str) -> bool {
        use DeclOrigin as D;
        self.toplevel.get(name).is_some_and(|(o, ..)| matches!(o, D::Mut | D::Let | D::TupleMut | D::TupleLet))
    }

    /// 今の関数の中で宣言する変数。
    pub(super) fn var(&self, name: &str, mutable: bool) -> VarDecl {
        let mut d = VarDecl::new(name, mutable);
        if let (true, Some(names)) = (mutable, self.unsettled.last()) {
            d.open = names.open(name);
            d.always = names.always.contains(name) || (d.open > Open::Never && self.reach.outer_implicit());
        }
        d
    }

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

/// 名前の集まり。
pub(super) type Names = HashSet<String>;
