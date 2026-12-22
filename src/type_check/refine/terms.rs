// type_check/refine/terms.rs — 整数の値を表す記号と、記号そのものが持つ性質（dependent_types_plan.md の 2-1）。
//
// 判定器（`linear.rs`）は記号を番号としか見ない。ここは「その番号が何か」（値 `n`・長さ `len(xs)`・`a // 8` の商 …）を覚え、
// 記号だけから言える性質（長さは 0 以上・余りは割る数より小さい …）を、判定のたびに事実へ足す。
//
// 値の番号（[`ValueId`]）は、変わらない値 1 つに 1 つ（`flow.rs` が割り当てる）。`mut` の変数は、書き換えるたびに新しい番号の値を
// 指すので、古い値について分かった事実は残ったままで、新しい値とは混ざらない（D-3）。

use std::collections::{BTreeSet, HashMap};

use super::linear::{self, Atom, Cond, Poly, Verdict};
use crate::ast::{BinOp, Expr, UnaryOp};

/// 変わらない値の番号。
pub(crate) type ValueId = u32;

/// 記号が表すもの。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Term {
    /// 整数の値そのもの
    Int(ValueId),
    /// `len(値)`
    Len(ValueId),
    /// 0 以上の整数の値（`uint`・ループの回数）
    Count(ValueId),
    /// `a // b`（切り捨て）
    Div(Poly, Poly),
    /// `a % b`（符号は `b` に合わせる）
    Mod(Poly, Poly),
    Min(Poly, Poly),
    Max(Poly, Poly),
    /// 値の引数（`<|N|>`）
    Param(String),
}

/// 記号の表。
#[derive(Default)]
pub(crate) struct Terms {
    terms: Vec<Term>,
    ids: HashMap<Term, Atom>,
    /// 値の書き方（エラーの文面用）
    labels: HashMap<ValueId, String>,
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

    // ── 名前だけの式 ──────────────────────────────────────────────────────────
    // 型の `<|N + 1|>` と前提条件 `{..}` は、値の引数と仮引数だけを使う式なので、文脈（変数の表・分岐）なしに読める。
    // `leaf` が、名前・`len(..)`・`x.N` などの葉を多項式にする。関数の本体の式は `flow.rs` が読む（呼び出しの検査が要る）。

    /// 整数の式を多項式に直す。
    pub(crate) fn poly_of(&mut self, e: &Expr, leaf: &mut dyn FnMut(&mut Terms, &Expr) -> Option<Poly>) -> Option<Poly> {
        match e {
            Expr::Int(k) => Some(Poly::constant(i128::from(*k))),
            Expr::UnaryOp { op: UnaryOp::Neg, operand } => self.poly_of(operand, leaf)?.neg(),
            Expr::BinOp { op, left, right, .. } => {
                let a = self.poly_of(left, leaf)?;
                let b = self.poly_of(right, leaf)?;
                self.arith(op, &a, &b)
            }
            _ => leaf(self, e),
        }
    }

    /// 条件の式を条件に直す。整数の条件でないところは `leaf` の答え（`Cond::Opaque` でよい）。
    pub(crate) fn cond_of(
        &mut self,
        e: &Expr,
        leaf: &mut dyn FnMut(&mut Terms, &Expr) -> Option<Poly>,
        opaque: &mut dyn FnMut(&mut Terms, &Expr) -> Cond,
    ) -> Cond {
        match e {
            Expr::Bool(true) => Cond::True,
            Expr::Bool(false) => Cond::False,
            Expr::UnaryOp { op: UnaryOp::Not, operand } => self.cond_of(operand, leaf, opaque).negate(),
            Expr::BinOp { op: BinOp::And, left, right, .. } => {
                Cond::And(vec![self.cond_of(left, leaf, opaque), self.cond_of(right, leaf, opaque)])
            }
            Expr::BinOp { op: BinOp::Or, left, right, .. } => {
                Cond::Or(vec![self.cond_of(left, leaf, opaque), self.cond_of(right, leaf, opaque)])
            }
            Expr::BinOp { op, left, right, .. } => {
                match (self.poly_of(left, leaf), self.poly_of(right, leaf)) {
                    (Some(a), Some(b)) => compare(op, &a, &b),
                    _ => opaque(self, e),
                }
            }
            _ => opaque(self, e),
        }
    }

    // ── 判定 ──────────────────────────────────────────────────────────────────

    /// 記号 `a` だけから言える性質。
    fn lemma(&self, a: Atom) -> Option<Cond> {
        let me = Poly::atom(a);
        Some(match self.term(a) {
            Term::Int(_) | Term::Param(_) => return None,
            Term::Len(_) | Term::Count(_) => Cond::Ge(me),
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
        linear::judge(&self.with_lemmas(facts, goal), goal)
    }

    pub(crate) fn holds(&self, facts: &[Cond], goal: &Cond) -> bool {
        linear::holds(&self.with_lemmas(facts, goal), goal)
    }

    /// 事実に、使っている記号の性質を足したもの。
    fn with_lemmas(&self, facts: &[Cond], goal: &Cond) -> Vec<Cond> {
        let mut out = facts.to_vec();
        let mut todo = BTreeSet::new();
        goal.collect_atoms(&mut todo);
        facts.iter().for_each(|c| c.collect_atoms(&mut todo));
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

    /// 記号の書き方（エラーの文面用）。
    pub(crate) fn show_atom(&self, a: Atom) -> String {
        let name = |v: &ValueId| self.label_of(*v).unwrap_or("?").to_string();
        match self.term(a) {
            Term::Int(v) | Term::Count(v) => name(v),
            Term::Len(v) => format!("len({})", name(v)),
            Term::Div(x, y) => format!("({}) // ({})", self.show(x), self.show(y)),
            Term::Mod(x, y) => format!("({}) % ({})", self.show(x), self.show(y)),
            Term::Min(x, y) => format!("min({}, {})", self.show(x), self.show(y)),
            Term::Max(x, y) => format!("max({}, {})", self.show(x), self.show(y)),
            Term::Param(n) => n.clone(),
        }
    }

    pub(crate) fn show(&self, p: &Poly) -> String {
        p.show(&|a| self.show_atom(a))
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
