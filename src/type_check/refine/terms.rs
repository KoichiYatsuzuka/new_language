// type_check/refine/terms.rs — 値を表す記号と、記号そのものが持つ性質（dependent_types_plan.md の 2-1）。整数のほかの値の番号は
// `codes.rs`。
//
// 判定器（`linear.rs`）は記号を番号としか見ない。ここは「その番号が何か」（値 `n`・長さ `len(xs)`・`a // 8` の商 …）を覚え、
// 記号だけから言える性質（長さは 0 以上・余りは割る数より小さい …）を、判定のたびに事実へ足す。
//
// 値の番号（[`ValueId`]）は、変わらない値 1 つに 1 つ（`flow.rs` が割り当てる）。`mut` の変数は、書き換えるたびに新しい番号の値を
// 指すので、古い値について分かった事実は残ったままで、新しい値とは混ざらない（D-3）。

use std::cell::Cell;
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use super::codes::{nested, Group, Lit};
use super::linear::{self, Atom, Cond, Poly, Verdict};
use super::ty::Shape;
use crate::ast::BinOp;

/// 変わらない値の番号。
pub(crate) type ValueId = u32;

/// 記号が表すもの。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Term {
    /// 値そのもの（`int` ならその数・ほかの型の値ならその番号）
    Int(ValueId),
    /// `len(値)`
    Len(ValueId),
    /// 組み込みの型 `list` / `dict` … の値として見た時の `len(値)`（[`super::flow::Flow::own_len`]）
    LenAs(ValueId, &'static str),
    /// 0 以上の整数の値（`uint`・ループの回数）
    Count(ValueId),
    /// インスタンスの値テンプレート（`q.N`）
    Field(ValueId, String),
    /// インスタンスの `bool` の値テンプレート（真が 1、偽が 0）
    Flag(ValueId, String),
    /// 真偽の値（真が 1、偽が 0）
    Bool(ValueId),
    /// 型テスト `v is T` の答え
    Is(ValueId, String),
    /// 値にタグ（修飾名）の性質があるか（あるなら 1）。値の番号は、中身が同じ元の値（`Flow::root_of`）
    Tag(ValueId, String),
    /// 容器の要素（`dict` なら値）の全部が、形 `Terms::shapes[i]` のものか（そうなら 1）。値の番号は [`Term::Tag`] と同じ
    Elems(ValueId, usize),
    /// `a // b`（切り捨て）
    Div(Poly, Poly),
    /// `a % b`（符号は `b` に合わせる）
    Mod(Poly, Poly),
    Min(Poly, Poly),
    Max(Poly, Poly),
    /// 条件の真偽（真が 1、偽が 0）
    Truth(Cond),
    /// `float` が `NaN` でないか（でなければ 1）
    Num(Poly),
    /// `a == b` の答え（真が 1、偽が 0）。`float` を含む値・関数の値など、真なら同じ値だが、偽でも違う値とは言えないもの
    Same(Poly, Poly),
    /// 文字列（bytes）の `a < b`（真が 1、偽が 0）
    Less(Poly, Poly),
    /// 中身の番号が決まっていない容器のリテラル
    Items(Group, Vec<Poly>),
    /// タプルの `i` 番目
    Item(Poly, usize),
    /// 整数のほかの値の演算の結果。演算子が空のものは、つないだ文字列（bytes）
    App(&'static str, Vec<Poly>),
    /// 前提条件に書いた呼び出し（関数・メソッドの名前と、引数）の結果。結果が引数だけで決まるものだけ（`asked.rs`）
    Call(Rc<str>, Vec<Poly>, Answer),
    /// 前提条件に書いた `a in b` の答え（真が 1、偽が 0）
    In(Poly, Poly),
}

/// [`Term::Call`] の結果の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Answer {
    /// 真偽（真が 1、偽が 0）
    Bit,
    /// 0 以上の整数
    Count,
    Other,
}

/// 記号の表。
#[derive(Default)]
pub(crate) struct Terms {
    terms: Vec<Term>,
    ids: HashMap<Term, Atom>,
    /// 値の書き方（エラーの文面用）
    labels: HashMap<ValueId, String>,
    /// 番号を割り当てた値と、その書き方（`codes.rs`）
    pub(super) lits: Vec<(Lit, String)>,
    pub(super) lit_ids: HashMap<Lit, i128>,
    /// 記号ごとに足す性質（`v is None` の答えと、`v` の番号を結ぶ式）
    links: HashMap<Atom, Cond>,
    /// 型テスト（`x is list[list[int]<|m|>]`）で確かめる、要素の形
    shapes: Vec<Shape>,
    /// 番号が等しい（多項式が 0）なら成り立つこと（長さも等しい）
    implied: HashMap<Poly, Cond>,
    /// `-0.0` を使うプログラムか（番号は `0.0` と同じだが、`str` などの結果は違う）
    pub(super) signed_zero: Cell<bool>,
}

impl Terms {
    pub(crate) fn atom(&mut self, t: Term) -> Atom {
        if let Some(a) = self.ids.get(&t) {
            return *a;
        }
        let a = self.terms.len() as Atom;
        self.terms.push(t.clone());
        self.ids.insert(t, a);
        a
    }

    pub(crate) fn poly(&mut self, t: Term) -> Poly {
        Poly::atom(self.atom(t))
    }

    /// もう作ってある記号。
    pub(crate) fn known(&self, t: &Term) -> Option<Poly> {
        self.ids.get(t).copied().map(Poly::atom)
    }

    /// もう作ってある記号の全部。
    pub(crate) fn all(&self) -> impl Iterator<Item = (Atom, &Term)> {
        self.terms.iter().enumerate().map(|(a, t)| (a as Atom, t))
    }

    /// 記号の中に出てくる値のうち、いちばん新しいもの。
    pub(crate) fn newest(&self, a: Atom) -> Option<ValueId> {
        let (v, inner) = self.parts(a);
        inner.into_iter().filter_map(|b| self.newest(b)).chain(v).max()
    }

    /// 値 `v` の要素（`dict` なら値）が全部、形 `s` のものか。
    pub(crate) fn elems(&mut self, v: ValueId, s: &Shape) -> Poly {
        let i = self.shapes.iter().position(|t| t == s).unwrap_or_else(|| {
            self.shapes.push(s.clone());
            self.shapes.len() - 1
        });
        self.poly(Term::Elems(v, i))
    }

    /// 値 `v` の要素について確かめたことのある形と、その答えの記号。
    pub(crate) fn elems_of(&self, v: ValueId) -> impl Iterator<Item = (Poly, &Shape)> {
        self.shapes.iter().enumerate().filter_map(move |(i, s)| Some((self.known(&Term::Elems(v, i))?, s)))
    }

    /// 記号の中に出てくる値と、入れ子の式の記号を渡す。
    pub(crate) fn parts(&self, a: Atom) -> (Option<ValueId>, Vec<Atom>) {
        match self.term(a) {
            Term::Int(v) | Term::Len(v) | Term::LenAs(v, _) | Term::Count(v) | Term::Field(v, _) | Term::Flag(v, _) | Term::Bool(v) | Term::Is(v, _) | Term::Tag(v, _) => {
                (Some(*v), Vec::new())
            }
            Term::Div(x, y) | Term::Mod(x, y) | Term::Min(x, y) | Term::Max(x, y) => (None, x.atoms().chain(y.atoms()).collect()),
            Term::Elems(v, i) => {
                let mut atoms = Vec::new();
                self.shapes[*i].atoms(&mut atoms);
                (Some(*v), atoms)
            }
            t => (None, nested(t)),
        }
    }

    /// 記号 `t` を使う判定に、条件 `c` を足す。
    pub(crate) fn link(&mut self, t: Term, c: Cond) {
        let a = self.atom(t);
        let all = match self.links.remove(&a) {
            None => c,
            Some(known) if known == c => c,
            Some(Cond::And(cs)) if cs.contains(&c) => Cond::And(cs),
            Some(known) => Cond::And(vec![known, c]),
        };
        self.links.insert(a, all);
    }

    /// `eq`（番号が等しい、という条件）が成り立てば、`c` も成り立つ。
    pub(crate) fn imply(&mut self, eq: &Cond, c: &Cond) {
        let Cond::Eq(p) = eq else { return };
        if let Some(n) = p.neg() {
            self.implied.insert(n, c.clone());
        }
        self.implied.insert(p.clone(), c.clone());
    }

    /// `c` の中の等式に、そこから言えること（[`Self::imply`]）を足したもの。`c` と同じ意味で、判定器の知らないことが増える。
    fn spelled_out(&self, c: &Cond) -> Cond {
        match c {
            Cond::Eq(p) => match self.implied.get(p) {
                Some(more) => Cond::And(vec![c.clone(), more.clone()]),
                None => c.clone(),
            },
            Cond::And(cs) => Cond::And(cs.iter().map(|c| self.spelled_out(c)).collect()),
            Cond::Or(cs) => Cond::Or(cs.iter().map(|c| self.spelled_out(c)).collect()),
            c => c.clone(),
        }
    }

    pub(crate) fn term(&self, a: Atom) -> &Term {
        &self.terms[a as usize]
    }

    /// 値の書き方を覚える（最初に付けた名前を残す）。
    pub(crate) fn label(&mut self, v: ValueId, text: impl FnOnce() -> String) {
        self.labels.entry(v).or_insert_with(text);
    }

    pub(crate) fn label_of(&self, v: ValueId) -> Option<&str> {
        self.labels.get(&v).map(String::as_str)
    }

    // ── 式 ────────────────────────────────────────────────────────────────────

    /// `a // b`。割る数が定数でなくても記号にする（割る数が 0 より大きいと分かれば性質が使える）。
    pub(crate) fn floor_div(&mut self, a: Poly, b: Poly) -> Option<Poly> {
        match (a.as_const(), b.as_const()) {
            (_, Some(0)) => None,
            (Some(x), Some(k)) => x.checked_sub(floor_mod(x, k)?)?.checked_div(k).map(Poly::constant),
            (_, Some(1)) => Some(a),
            _ => Some(self.poly(Term::Div(a, b))),
        }
    }

    pub(crate) fn floor_mod(&mut self, a: Poly, b: Poly) -> Option<Poly> {
        match (a.as_const(), b.as_const()) {
            (_, Some(0)) => None,
            (Some(x), Some(k)) => floor_mod(x, k).map(Poly::constant),
            // 定数で割った余りは商で表す（`a % k == a - k * (a // k)`・記号が 1 つで済む）
            (None, Some(_)) => {
                let q = self.floor_div(a.clone(), b.clone())?;
                a.sub(&q.mul(&b)?)
            }
            _ => Some(self.poly(Term::Mod(a, b))),
        }
    }

    pub(crate) fn min(&mut self, a: Poly, b: Poly) -> Poly {
        match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => Poly::constant(x.min(y)),
            _ if a == b => a,
            _ if a <= b => self.poly(Term::Min(a, b)),
            _ => self.poly(Term::Min(b, a)),
        }
    }

    pub(crate) fn max(&mut self, a: Poly, b: Poly) -> Poly {
        match (a.as_const(), b.as_const()) {
            (Some(x), Some(y)) => Poly::constant(x.max(y)),
            _ if a == b => a,
            _ if a <= b => self.poly(Term::Max(a, b)),
            _ => self.poly(Term::Max(b, a)),
        }
    }

    /// 整数どうしの演算の結果。整数にならない演算・一次式に直せない演算は `None`。
    pub(crate) fn arith(&mut self, op: &BinOp, a: &Poly, b: &Poly) -> Option<Poly> {
        match op {
            BinOp::Add => a.add(b),
            BinOp::Sub => a.sub(b),
            BinOp::Mul => a.mul(b),
            BinOp::FloorDiv => self.floor_div(a.clone(), b.clone()),
            BinOp::Mod => self.floor_mod(a.clone(), b.clone()),
            // 指数が 0 以上の定数のときだけ整数（`b ** 2`）
            BinOp::Pow => {
                let n = u32::try_from(b.as_const()?).ok().filter(|n| *n <= 16)?;
                (0..n).try_fold(Poly::constant(1), |acc, _| acc.mul(a))
            }
            BinOp::LShift => a.mul(&power_of_two(b)?),
            BinOp::RShift => {
                let k = power_of_two(b)?;
                self.floor_div(a.clone(), k)
            }
            _ => None,
        }
    }

    // ── 判定 ──────────────────────────────────────────────────────────────────

    /// 記号 `a` だけから言える性質。
    fn lemma(&self, a: Atom) -> Option<Cond> {
        let me = Poly::atom(a);
        Some(match self.term(a) {
            Term::Int(_) | Term::Field(..) | Term::Items(..) | Term::Item(..) | Term::App(..) | Term::Call(.., Answer::Other) => return None,
            Term::Len(_) | Term::LenAs(..) | Term::Count(_) | Term::Call(.., Answer::Count) => Cond::Ge(me),
            Term::Bool(_) | Term::Is(..) | Term::Tag(..) | Term::Elems(..) | Term::Flag(..) | Term::Num(_) | Term::Same(..) | Term::Less(..)
            | Term::In(..) | Term::Call(.., Answer::Bit) => {
                let bit = Cond::And(vec![Cond::Ge(me.clone()), Cond::le(&me, &Poly::constant(1))]);
                match self.links.get(&a) {
                    Some(c) => Cond::And(vec![bit, c.clone()]),
                    None => bit,
                }
            }
            Term::Truth(c) => Cond::Or(vec![
                Cond::And(vec![Cond::eq(&me, &Poly::constant(1)), c.clone()]),
                Cond::And(vec![Cond::eq(&me, &Poly::default()), c.negate()]),
            ]),
            Term::Min(x, y) => Cond::And(vec![
                Cond::le(&me, x),
                Cond::le(&me, y),
                Cond::Or(vec![Cond::eq(&me, x), Cond::eq(&me, y)]),
            ]),
            Term::Max(x, y) => Cond::And(vec![
                Cond::le(x, &me),
                Cond::le(y, &me),
                Cond::Or(vec![Cond::eq(&me, x), Cond::eq(&me, y)]),
            ]),
            // x == y * q + r, 0 <= r < y（y < 0 なら y < r <= 0）
            Term::Div(x, y) => {
                let r = x.sub(&me.mul(y)?)?;
                remainder_range(&r, y)
            }
            Term::Mod(x, y) => {
                let q = Poly::atom(*self.ids.get(&Term::Div(x.clone(), y.clone())).unwrap_or(&a));
                let range = remainder_range(&me, y);
                // 商の記号も使っているときだけ、2 つを結ぶ
                if q == me { range } else { Cond::And(vec![range, Cond::eq(x, &q.mul(y)?.add(&me)?)]) }
            }
        })
    }

    /// 事実 `facts` のもとで `goal` を判定する。
    pub(crate) fn judge(&self, facts: &[Cond], goal: &Cond) -> Verdict {
        if self.implied.is_empty() {
            return linear::judge(&self.with_lemmas(facts, goal), goal);
        }
        if self.holds(facts, goal) {
            return Verdict::Holds;
        }
        let goal = self.spelled_out(goal);
        match linear::contradicts(&self.with_lemmas(facts, &goal), std::slice::from_ref(&goal)) {
            true => Verdict::Fails,
            false => Verdict::Unknown,
        }
    }

    pub(crate) fn holds(&self, facts: &[Cond], goal: &Cond) -> bool {
        if self.implied.is_empty() {
            return linear::holds(&self.with_lemmas(facts, goal), goal);
        }
        // 示すのは「否定が事実と両立しない」ことなので、否定の側に足す
        let goal = self.spelled_out(&goal.negate()).negate();
        linear::holds(&self.with_lemmas(facts, &goal), &goal)
    }

    /// 事実に、使っている記号の性質を足したもの。
    fn with_lemmas(&self, facts: &[Cond], goal: &Cond) -> Vec<Cond> {
        let mut out: Vec<Cond> = match self.implied.is_empty() {
            true => facts.to_vec(),
            false => facts.iter().map(|c| self.spelled_out(c)).collect(),
        };
        let mut todo = BTreeSet::new();
        goal.collect_atoms(&mut todo);
        out.iter().for_each(|c| c.collect_atoms(&mut todo));
        let mut done = BTreeSet::new();
        while let Some(a) = todo.pop_first() {
            if !done.insert(a) {
                continue;
            }
            if let Some(c) = self.lemma(a) {
                let mut more = BTreeSet::new();
                c.collect_atoms(&mut more);
                todo.extend(more.difference(&done));
                out.push(c);
            }
        }
        out
    }

}

/// 整数どうしの比較を条件にする。比較でない演算子は `Opaque`。
pub(crate) fn compare(op: &BinOp, a: &Poly, b: &Poly) -> Cond {
    match op {
        BinOp::Lt => Cond::lt(a, b),
        BinOp::LtEq => Cond::le(a, b),
        BinOp::Gt => Cond::lt(b, a),
        BinOp::GtEq => Cond::le(b, a),
        BinOp::Eq => Cond::eq(a, b),
        BinOp::NotEq => Cond::ne(a, b),
        _ => Cond::Opaque,
    }
}

/// `2 ** k`（`k` が 0 以上 62 以下の定数のとき）。
fn power_of_two(k: &Poly) -> Option<Poly> {
    let k = u32::try_from(k.as_const()?).ok().filter(|k| *k <= 62)?;
    Some(Poly::constant(1i128 << k))
}

/// Python / Arrow の `%`（符号は割る数に合わせる）。
fn floor_mod(x: i128, k: i128) -> Option<i128> {
    let r = x.checked_rem(k)?;
    Some(if r != 0 && (r < 0) != (k < 0) { r + k } else { r })
}

/// 余り `r` の範囲（割る数 `y`）: `y > 0` なら `0 <= r < y`、`y < 0` なら `y < r <= 0`。どちらか分からなければ場合分け。
fn remainder_range(r: &Poly, y: &Poly) -> Cond {
    let zero = Poly::default();
    let pos = Cond::And(vec![Cond::lt(&zero, y), Cond::le(&zero, r), Cond::lt(r, y)]);
    let neg = Cond::And(vec![Cond::lt(y, &zero), Cond::lt(y, r), Cond::le(r, &zero)]);
    match y.as_const() {
        Some(k) if k > 0 => pos,
        Some(_) => neg,
        None => Cond::Or(vec![pos, neg]),
    }
}
