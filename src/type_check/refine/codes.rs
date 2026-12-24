// type_check/refine/codes.rs — どの型の値も、等しさを整数の式の等しさで比べるための番号。
//
// 値テンプレート（`Quantity<|"m"|>`・`Mat<|(r, c)|>`）は型の一部なので、判定器（`linear.rs`・整数だけを知っている）が「同じ値か」を
// 言えなければならない。値を番号に写し、**中身が同じ値は同じ番号・違う値は違う番号**にする:
//
//   - `int` はその数そのもの。`bool` は `BOOL + 0 / 1`。
//   - 文字列・bytes・`None`・enum のメンバー・関数とクラスの名前と、そういう値だけの容器は、値ごとに 1 つの番号（[`Lit`]）。
//   - `float` は大小の順に並ぶ番号（`0.0` と `-0.0` は同じ・`NaN` は 1 つ）。
//   - 分からない値は記号（[`Term::Int`] …）。記号を含む容器と演算の結果は、中身の番号の組（[`Term::Items`] / [`Term::App`]）。
//
// `int` の値は 64 ビットに収まるので、ほかの型の番号（2 の 70 乗から上）とは重ならない。`1` と `True` と `1.0` は違う番号になる（Arrow の
// 容器の要素の比べ方と同じ）。

use std::collections::BTreeSet;
use std::rc::Rc;

use super::linear::{Atom, Cond, Poly};
use super::terms::{compare, Answer, Term, Terms};
use crate::ast::BinOp;
use crate::type_check::types::InferredType;

const BOOL: i128 = 1 << 70;
const NONE: i128 = (1 << 71) - 1;
const LIT: i128 = 1 << 71;
const FLOAT: i128 = 1 << 80;
const NAN: i128 = 1 << 81;

/// 番号を 1 つずつ割り当てる値。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Lit {
    Str(String),
    Bytes(Vec<u8>),
    /// `1.5j`（虚部のビット）
    Imaginary(u64),
    /// enum（修飾名）のメンバー。同じ値のメンバーは等しい
    Enum(String, i128),
    /// 関数・クラス・組み込みの型（修飾名）
    Named(String),
    /// 中身がどれも決まっている容器
    Items(Group, Vec<i128>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Group {
    List,
    Tuple,
    /// 要素の番号を昇順に並べる
    Set,
    /// 鍵と値を交互に、鍵の番号の順に並べる
    Dict,
}

impl Terms {
    // ── 番号を作る ──────────────────────────────────────────────────────────────

    pub(crate) fn none() -> Poly {
        Poly::constant(NONE)
    }

    /// 決まっている値の番号。`shown` はエラーの文面での書き方。
    pub(crate) fn lit(&mut self, l: Lit, shown: impl FnOnce() -> String) -> Poly {
        if let Some(k) = self.lit_ids.get(&l) {
            return Poly::constant(*k);
        }
        let k = LIT + self.lits.len() as i128;
        self.lits.push((l.clone(), shown()));
        self.lit_ids.insert(l, k);
        Poly::constant(k)
    }

    pub(crate) fn text(&mut self, s: &str) -> Poly {
        self.lit(Lit::Str(s.to_string()), || crate::dep_syntax::quoted(s))
    }

    pub(crate) fn float(&self, x: f64) -> Poly {
        if x == 0.0 && x.is_sign_negative() {
            self.signed_zero.set(true);
        }
        let b = x.to_bits() as i64;
        Poly::constant(match (x.is_nan(), b < 0) {
            (true, _) => NAN,
            (_, true) => FLOAT - i128::from(b & i64::MAX),
            (_, false) => FLOAT + i128::from(b),
        })
    }

    /// 決まっている値。
    pub(crate) fn lit_of(&self, p: &Poly) -> Option<&Lit> {
        let i = usize::try_from(p.as_const()? - LIT).ok()?;
        self.lits.get(i).map(|(l, _)| l)
    }

    pub(crate) fn float_of(p: &Poly) -> Option<f64> {
        match p.as_const()? {
            NAN => Some(f64::NAN),
            k => {
                let ord = i64::try_from(k - FLOAT).ok()?;
                let bits = ord.unsigned_abs() | if ord < 0 { 1 << 63 } else { 0 };
                Some(f64::from_bits(bits))
            }
        }
    }

    /// 決まっている値の型。
    pub(crate) fn type_of(&self, p: &Poly) -> Option<InferredType> {
        use InferredType as T;
        let k = p.as_const()?;
        let of = |ks: &[i128], step: usize, skip: usize| -> InferredType {
            let mut ts = ks.iter().skip(skip).step_by(step).map(|k| self.type_of(&Poly::constant(*k)).unwrap_or(T::Unresolved));
            let first = ts.next().unwrap_or(T::Never);
            ts.fold(first, |a, b| if a == b { a } else { T::Any })
        };
        Some(match self.lit_of(p) {
            Some(Lit::Str(_)) => T::Str,
            Some(Lit::Bytes(_)) => T::Bytes,
            Some(Lit::Imaginary(_)) => T::Complex,
            Some(Lit::Enum(n, _)) => T::NamedInstance(n.clone()),
            Some(Lit::Named(_)) => return None,
            Some(Lit::Items(g, ks)) => match g {
                Group::List => T::ListOf(Box::new(of(ks, 1, 0))),
                Group::Set => T::SetOf(Box::new(of(ks, 1, 0))),
                Group::Dict => T::DictOf(Box::new(of(ks, 2, 0)), Box::new(of(ks, 2, 1))),
                Group::Tuple => T::Tuple(ks.iter().map(|k| self.type_of(&Poly::constant(*k)).unwrap_or(T::Unresolved)).collect()),
            },
            None if k == NONE => T::None,
            None if (BOOL..=BOOL + 1).contains(&k) => T::Bool,
            None if Terms::float_of(p).is_some() => T::Float,
            None => T::Int,
        })
    }

    // ── 真偽 ────────────────────────────────────────────────────────────────────

    /// 真偽の値の番号。真偽が分からない条件（`Opaque` を含む）なら `None`。
    pub(crate) fn bool_code(&mut self, c: &Cond) -> Option<Poly> {
        let bit = match c {
            Cond::True => return Some(Poly::constant(BOOL + 1)),
            Cond::False => return Some(Poly::constant(BOOL)),
            // 0 / 1 の記号が 1（か 0）である、という条件なら、その記号
            Cond::Eq(p) => p.add_const(1).filter(|a| self.is_bit(a)),
            Cond::Ne(p) => p.add_const(1).filter(|a| self.is_bit(a)).and_then(|a| Poly::constant(1).sub(&a)),
            _ => None,
        };
        let bit = match bit {
            Some(b) => b,
            None if c.has_opaque() => return None,
            None => self.poly(Term::Truth(c.clone())),
        };
        bit.add_const(BOOL)
    }

    /// 呼び出し `name(ps..)` の結果の番号。
    pub(crate) fn called(&mut self, name: &str, ps: Vec<Poly>, kind: Answer) -> Poly {
        let p = self.poly(Term::Call(Rc::from(name), ps, kind));
        match kind {
            Answer::Bit => p.add_const(BOOL).unwrap_or(p),
            Answer::Count | Answer::Other => p,
        }
    }

    /// 0 か 1 の記号か。
    fn is_bit(&self, p: &Poly) -> bool {
        let bit = |t: &Term| {
            matches!(t, Term::Bool(_) | Term::Is(..) | Term::Tag(..) | Term::Elems(..) | Term::Flag(..) | Term::Num(_) | Term::Same(..) | Term::Less(..) | Term::Truth(_)
                | Term::In(..) | Term::Call(.., Answer::Bit))
        };
        p.as_atom().is_some_and(|a| bit(self.term(a)))
    }

    /// 番号 `p` の真偽の値が真である、という条件。
    pub(crate) fn truth(&self, p: &Poly) -> Cond {
        let one = Poly::constant(1);
        let Some(bit) = p.add_const(-BOOL) else { return Cond::Opaque };
        match bit.as_const() {
            Some(1) => return Cond::True,
            Some(0) => return Cond::False,
            _ => {}
        }
        if let Some(Term::Truth(c)) = bit.as_atom().map(|a| self.term(a)) {
            return c.clone();
        }
        match one.sub(&bit).filter(|a| self.is_bit(a)) {
            Some(a) => Cond::ne(&a, &one),
            None => Cond::eq(&bit, &one),
        }
    }

    /// インスタンス `v` の値テンプレート `n` の番号（`v` を作った所が見えないとき）。
    pub(crate) fn field(&mut self, v: super::terms::ValueId, n: &str, t: Option<&InferredType>) -> Poly {
        if matches!(t, Some(InferredType::Bool)) {
            let bit = self.poly(Term::Flag(v, n.to_string()));
            return bit.add_const(BOOL).unwrap_or(bit);
        }
        self.poly(Term::Field(v, n.to_string()))
    }

    // ── 容器と演算 ──────────────────────────────────────────────────────────────

    /// 中身の番号が `ps` の容器。
    pub(crate) fn items(&mut self, g: Group, ps: Vec<Poly>) -> Poly {
        match ps.iter().map(Poly::as_const).collect::<Option<Vec<i128>>>() {
            Some(ks) => {
                let shown = self.show_items(g, &ps);
                self.lit(Lit::Items(g, ks), || shown)
            }
            None => self.poly(Term::Items(g, ps)),
        }
    }

    /// 中身の番号が分かっている `list` / `tuple` の中身。
    pub(crate) fn items_of(&self, p: &Poly) -> Option<(Group, Vec<Poly>)> {
        let (g, ps) = match (self.lit_of(p), p.as_atom().map(|a| self.term(a))) {
            (Some(Lit::Items(g, ks)), _) => (*g, ks.iter().copied().map(Poly::constant).collect()),
            (_, Some(Term::Items(g, ps))) => (*g, ps.clone()),
            _ => return None,
        };
        matches!(g, Group::List | Group::Tuple).then_some((g, ps))
    }

    /// タプル `p` の `i` 番目。
    pub(crate) fn item(&mut self, p: &Poly, i: usize) -> Poly {
        match self.items_of(p) {
            Some((_, ps)) if i < ps.len() => ps[i].clone(),
            _ => self.poly(Term::Item(p.clone(), i)),
        }
    }

    /// `p op q`（同じ値から計算すれば、いつも同じ結果になる演算）。
    pub(crate) fn applied(&mut self, op: &BinOp, p: &Poly, q: &Poly) -> Poly {
        self.poly(Term::App(op.as_str(), vec![p.clone(), q.clone()]))
    }

    /// 結果が `float` になる演算。決まっている値どうしは計算する。
    pub(crate) fn applied_float(&mut self, op: &BinOp, p: &Poly, q: &Poly) -> Poly {
        if let (Some(x), Some(y)) = (self.number(p), self.number(q)) {
            // 0 で割る式は例外になるので、値が無い
            let r = match op {
                BinOp::Add => Some(x + y),
                BinOp::Sub => Some(x - y),
                BinOp::Mul => Some(x * y),
                BinOp::Div if y != 0.0 => Some(x / y),
                _ => None,
            };
            if let Some(r) = r {
                return self.float(r);
            }
        }
        // 和と積は、順序によらない
        match op {
            BinOp::Add | BinOp::Mul if q < p => self.applied(op, q, p),
            _ => self.applied(op, p, q),
        }
    }

    /// 決まっている文字列 `p` の `i` 文字目。
    pub(crate) fn char_at(&self, p: &Poly, i: &Poly) -> Option<char> {
        let (Lit::Str(s), k) = (self.lit_of(p)?, i.as_const()?) else { return None };
        let n = s.chars().count() as i128;
        s.chars().nth(usize::try_from(if k < 0 { k + n } else { k }).ok()?)
    }

    /// 2 つの文字列（か bytes）をつないだもの。つなぎ方の違い（`(a + b) + c` と `a + (b + c)`）はそろえる。
    pub(crate) fn concat(&mut self, p: &Poly, q: &Poly) -> Poly {
        let parts = [p, q].into_iter().flat_map(|p| self.joined(p)).collect();
        self.join_text(parts)
    }

    /// 決まっている文字列（か bytes）の、決まった回数の繰り返し（`"ab" * 2`・`2 * "ab"`）。
    pub(crate) fn repeated(&mut self, p: &Poly, q: &Poly) -> Option<Poly> {
        /// 繰り返した結果の長さの上限（注釈に書く名前には十分）。
        const MAX_REPEATED: usize = 4096;
        let (l, k) = match (self.lit_of(p), self.lit_of(q)) {
            (Some(l), None) => (l, q.as_const()?),
            (None, Some(l)) => (l, p.as_const()?),
            _ => return None,
        };
        let k = usize::try_from(k.max(0)).ok()?;
        let fits = |len: usize| len.checked_mul(k).is_some_and(|n| n <= MAX_REPEATED);
        let l = match l {
            Lit::Str(s) if fits(s.len()) => Lit::Str(s.repeat(k)),
            Lit::Bytes(b) if fits(b.len()) => Lit::Bytes(b.repeat(k)),
            _ => return None,
        };
        let shown = shown_lit(&l);
        Some(self.lit(l, || shown))
    }

    /// つないだ文字列の、部品（つないだものでなければ、それ自身）。
    fn joined(&self, p: &Poly) -> Vec<Poly> {
        match p.as_atom().map(|a| self.term(a)) {
            Some(Term::App("", ps)) => ps.clone(),
            _ => vec![p.clone()],
        }
    }

    fn join_text(&mut self, parts: Vec<Poly>) -> Poly {
        let mut out: Vec<Poly> = Vec::with_capacity(parts.len());
        for p in parts {
            let both = match (out.last().and_then(|l| self.lit_of(l)), self.lit_of(&p)) {
                (Some(Lit::Str(a)), Some(Lit::Str(b))) => Some(Lit::Str(format!("{a}{b}"))),
                (Some(Lit::Bytes(a)), Some(Lit::Bytes(b))) => Some(Lit::Bytes([&a[..], &b[..]].concat())),
                _ => None,
            };
            match both {
                Some(l) => {
                    out.pop();
                    let shown = shown_lit(&l);
                    out.push(self.lit(l, || shown));
                }
                None => out.push(p),
            }
        }
        // 空の文字列は、ほかに部品があれば要らない
        let empty = |t: &Terms, p: &Poly| match t.lit_of(p) {
            Some(Lit::Str(s)) => s.is_empty(),
            Some(Lit::Bytes(b)) => b.is_empty(),
            _ => false,
        };
        if out.len() > 1 {
            out.retain(|p| !empty(self, p));
        }
        match &out[..] {
            [one] => one.clone(),
            _ => self.poly(Term::App("", out)),
        }
    }

    /// 決まっている `float`（正確に `float` にできる整数も）。両方が整数のものは `int` の演算なので、来ない。
    fn number(&self, p: &Poly) -> Option<f64> {
        let small = |k: &i128| k.unsigned_abs() <= 1 << 53;
        Terms::float_of(p).or_else(|| p.as_const().filter(small).map(|k| k as f64))
    }

    // ── 比べる ──────────────────────────────────────────────────────────────────

    /// 型 `t` の 2 つの値の番号が同じ、という条件。タプルは要素ごとに比べる（`(r, c)` と `shape` から `r == shape[0]` が分かる）。
    pub(crate) fn same(&mut self, p: &Poly, q: &Poly, t: Option<&InferredType>) -> Cond {
        if p == q {
            return Cond::True;
        }
        if let Some(InferredType::Tuple(ts)) = t {
            let each = ts.iter().enumerate().map(|(i, t)| {
                let (a, b) = (self.item(p, i), self.item(q, i));
                self.same(&a, &b, Some(t))
            });
            return Cond::And(each.collect());
        }
        let elem = match t {
            Some(InferredType::ListOf(e)) => Some(&**e),
            _ => None,
        };
        match (self.items_of(p), self.items_of(q)) {
            (Some((g, ps)), Some((h, qs))) if g == h && ps.len() == qs.len() => {
                Cond::And(ps.iter().zip(&qs).map(|(a, b)| self.same(a, b, elem)).collect())
            }
            (Some(_), Some(_)) => Cond::False,
            _ => Cond::eq(p, q),
        }
    }

    /// `float` どうしの比較。`NaN` は何とも等しくなく、大小も言えない。
    pub(crate) fn compare_floats(&mut self, op: &BinOp, p: &Poly, q: &Poly) -> Cond {
        let as_float = |t: &Terms, p: &Poly| match p.as_const() {
            Some(_) => t.number(p).map(|x| t.float(x)),
            None => Some(p.clone()),
        };
        let (Some(p), Some(q)) = (as_float(self, p), as_float(self, q)) else { return Cond::Opaque };
        if *op == BinOp::NotEq {
            return self.compare_floats(&BinOp::Eq, &p, &q).negate();
        }
        let both = [&p, &q].map(|p| match p.as_const() {
            Some(NAN) => Cond::False,
            Some(_) => Cond::True,
            None => {
                let bit = self.poly(Term::Num(p.clone()));
                Cond::eq(&bit, &Poly::constant(1))
            }
        });
        Cond::And(both.into_iter().chain([compare(op, &p, &q)]).collect())
    }

    /// 文字列どうし（bytes どうし）の比較。
    pub(crate) fn compare_text(&mut self, op: &BinOp, p: &Poly, q: &Poly) -> Cond {
        match op {
            BinOp::Lt => self.less(p, q),
            BinOp::Gt => self.less(q, p),
            BinOp::LtEq => self.less(q, p).negate(),
            BinOp::GtEq => self.less(p, q).negate(),
            op => compare(op, p, q),
        }
    }

    fn less(&mut self, p: &Poly, q: &Poly) -> Cond {
        let known = match (self.lit_of(p), self.lit_of(q)) {
            _ if p == q => Some(false),
            (Some(Lit::Str(a)), Some(Lit::Str(b))) => Some(a < b),
            (Some(Lit::Bytes(a)), Some(Lit::Bytes(b))) => Some(a < b),
            _ => None,
        };
        match known {
            Some(true) => Cond::True,
            Some(false) => Cond::False,
            None => {
                let bit = self.poly(Term::Less(p.clone(), q.clone()));
                Cond::eq(&bit, &Poly::constant(1))
            }
        }
    }

    /// `==` の答え（同じ 2 つを比べれば同じ答え）。真なら番号も同じ。
    pub(crate) fn equal_flag(&mut self, p: &Poly, q: &Poly) -> Cond {
        let (a, b) = if p <= q { (p, q) } else { (q, p) };
        let bit = self.poly(Term::Same(a.clone(), b.clone()));
        Cond::eq(&bit, &Poly::constant(1))
    }

    /// 決まっている、自分と等しい値（中に `NaN` が無い）か。
    pub(crate) fn equals_itself(&self, p: &Poly) -> bool {
        p.as_const().is_some_and(|k| !self.has_nan(k))
    }

    /// 番号 `p` が同じでも、違いの見える値がありうるか: `0.0` と `-0.0`・要素の順序だけが違う `set` / `dict`。記号の値は、どこにあっても
    /// 同じ 1 つの値（かその写し）なので、違いは無い。
    pub(crate) fn blurred(&self, p: &Poly) -> bool {
        if let Some(k) = p.as_const() {
            return match self.lit_of(p) {
                Some(Lit::Items(g, ks)) => {
                    let unordered = match g {
                        Group::Set => ks.len() > 1,
                        Group::Dict => ks.len() > 2,
                        Group::List | Group::Tuple => false,
                    };
                    unordered || ks.iter().any(|k| self.blurred(&Poly::constant(*k)))
                }
                _ => k == FLOAT && self.signed_zero.get(),
            };
        }
        p.atoms().any(|a| match self.term(a) {
            Term::Item(p, _) | Term::Num(p) => self.blurred(p),
            Term::Items(_, ps) | Term::App(_, ps) | Term::Call(_, ps, _) => ps.iter().any(|p| self.blurred(p)),
            _ => false,
        })
    }

    /// 決まっている値 `k` の中に `NaN` があるか。
    fn has_nan(&self, k: i128) -> bool {
        match self.lit_of(&Poly::constant(k)) {
            Some(Lit::Items(_, ks)) => ks.iter().any(|k| self.has_nan(*k)),
            Some(Lit::Imaginary(b)) => f64::from_bits(*b).is_nan(),
            _ => k == NAN,
        }
    }

    // ── エラーの文面 ────────────────────────────────────────────────────────────

    pub(crate) fn show(&self, p: &Poly) -> String {
        if let Some(k) = p.as_const() {
            return match (self.lit_of(p), Terms::float_of(p)) {
                (Some(_), _) => self.lits[(k - LIT) as usize].1.clone(),
                (_, Some(x)) => format!("{x:?}"),
                _ if k == NONE => "None".to_string(),
                _ if k == BOOL => "False".to_string(),
                _ if k == BOOL + 1 => "True".to_string(),
                _ => k.to_string(),
            };
        }
        // 真偽の記号
        let bit = p.add_const(-BOOL).filter(|b| self.is_bit(b));
        if let Some(a) = bit.and_then(|b| b.as_atom()) {
            return self.show_atom(a);
        }
        let not = Poly::constant(BOOL + 1).sub(p).filter(|b| self.is_bit(b));
        if let Some(a) = not.and_then(|b| b.as_atom()) {
            return format!("not {}", self.show_atom(a));
        }
        p.show(&|a| self.show_atom(a))
    }

    fn show_items(&self, g: Group, ps: &[Poly]) -> String {
        let all: Vec<String> = ps.iter().map(|p| self.show(p)).collect();
        match (g, &all[..]) {
            (Group::List, _) => format!("[{}]", all.join(", ")),
            (Group::Tuple, [one]) => format!("({one},)"),
            (Group::Tuple, _) => format!("({})", all.join(", ")),
            (Group::Set, []) => "set()".to_string(),
            (Group::Set, _) => format!("{{{}}}", all.join(", ")),
            (Group::Dict, _) => format!("{{{}}}", all.chunks(2).map(|kv| kv.join(": ")).collect::<Vec<_>>().join(", ")),
        }
    }

    /// 記号の書き方。
    pub(crate) fn show_atom(&self, a: Atom) -> String {
        let name = |v: &u32| self.label_of(*v).unwrap_or("?").to_string();
        let two = |p: &Poly, op: &str, q: &Poly| format!("{} {op} {}", self.show(p), self.show(q));
        match self.term(a) {
            Term::Int(v) | Term::Count(v) | Term::Bool(v) => name(v),
            Term::Len(v) | Term::LenAs(v, _) => format!("len({})", name(v)),
            // クラスの名前（[`super::flow::Flow::own_arg`]）は書かない
            Term::Field(v, n) | Term::Flag(v, n) => format!("{}.{}", name(v), n.rsplit("::").next().unwrap_or(n)),
            Term::Is(v, t) | Term::Tag(v, t) => format!("{} is {t}", name(v)),
            Term::Elems(v, _) => format!("the elements of {} are checked", name(v)),
            Term::Div(x, y) => format!("({}) // ({})", self.show(x), self.show(y)),
            Term::Mod(x, y) => format!("({}) % ({})", self.show(x), self.show(y)),
            Term::Min(x, y) => format!("min({}, {})", self.show(x), self.show(y)),
            Term::Max(x, y) => format!("max({}, {})", self.show(x), self.show(y)),
            Term::Num(p) => two(p, "==", p),
            Term::Same(p, q) => two(p, "==", q),
            Term::Less(p, q) => two(p, "<", q),
            Term::In(p, q) => two(p, "in", q),
            Term::Call(f, ps, _) => format!("{f}({})", ps.iter().map(|p| self.show(p)).collect::<Vec<_>>().join(", ")),
            Term::Items(g, ps) => self.show_items(*g, ps),
            Term::Item(p, i) => format!("{}[{i}]", self.show(p)),
            Term::App(op, ps) if ps.len() == 1 => format!("{op}{}", self.show(&ps[0])),
            Term::App(op, ps) => {
                let op = if op.is_empty() { " + ".to_string() } else { format!(" {op} ") };
                ps.iter().map(|p| self.show(p)).collect::<Vec<_>>().join(&op)
            }
            Term::Truth(c) => self.show_cond(c),
        }
    }

    fn show_cond(&self, c: &Cond) -> String {
        let all = |cs: &[Cond], op: &str| cs.iter().map(|c| self.show_cond(c)).collect::<Vec<_>>().join(op);
        match c {
            Cond::True => "True".to_string(),
            Cond::False => "False".to_string(),
            Cond::Ge(p) => format!("{} >= 0", self.show(p)),
            Cond::Eq(p) => format!("{} == 0", self.show(p)),
            Cond::Ne(p) => format!("{} != 0", self.show(p)),
            Cond::And(cs) => all(cs, " and "),
            Cond::Or(cs) => format!("({})", all(cs, " or ")),
            Cond::Opaque => "..".to_string(),
        }
    }
}

/// 記号の中に入れ子になっている記号。
pub(super) fn nested(t: &Term) -> Vec<Atom> {
    match t {
        Term::Num(p) | Term::Item(p, _) => p.atoms().collect(),
        Term::Same(p, q) | Term::Less(p, q) | Term::In(p, q) => p.atoms().chain(q.atoms()).collect(),
        Term::Items(_, ps) | Term::App(_, ps) | Term::Call(_, ps, _) => ps.iter().flat_map(Poly::atoms).collect(),
        Term::Truth(c) => {
            let mut out = BTreeSet::new();
            c.collect_atoms(&mut out);
            out.into_iter().collect()
        }
        _ => Vec::new(),
    }
}

pub(super) fn shown_lit(l: &Lit) -> String {
    match l {
        Lit::Str(s) => crate::dep_syntax::quoted(s),
        Lit::Bytes(bs) => crate::dep_syntax::quoted_bytes(bs),
        Lit::Imaginary(b) => format!("{:?}j", f64::from_bits(*b)),
        Lit::Enum(n, k) => format!("{n}({k})"),
        Lit::Named(n) => n.clone(),
        Lit::Items(..) => "..".to_string(),
    }
}
