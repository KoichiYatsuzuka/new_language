// type_check/refine/linear.rs — 制限付き依存型の判定器（dependent_types_plan.md の 2-1）。
//
// 整数の条件（一次式の不等式・等式・否定・`and` / `or`）が、分かっている事実から**いつも成り立つ**か・**決して成り立たない**かを判定する。
// どちらも示せなければ「不明」（D-1）。
//
// 仕組み:
//   - 式は**多項式**（記号の積 → 係数）に正規化する。`N * M` と `M * N`、`n + m` と `m + n` は同じ形になる。
//     記号の積は 1 つの不透明な変数として扱う（非線形の証明はしない）。ただし等式で分かった記号は、積の中まで置き換える
//     （`R == 2`・`C == 3` なら `R * C` は 6）。
//   - 判定は「事実と、示したい条件の否定が両立しない」ことを示す形（背理法）にそろえる。両立しないことは
//     Fourier–Motzkin の消去（変数を 1 つずつ消す）と、整数の丸め（係数の最大公約数で割って定数を切り捨てる）で示す。
//   - ⚠ **健全だが完全ではない**: 「合う」「合わない」と答えたときはいつも正しい。示せない正しい条件はある（「不明」になる）。
//     式の数・場合分けの数に上限を置き、超えたら「不明」にする（事実が絡むと式が指数的に増える・3 節の測定）。
//   - 係数は `i128`。計算があふれたら「不明」にする（黙って回り込まない）。Arrow の `int` は回り込まない（`OverflowError`）ので、
//     計算できた値については数学の整数と同じに扱ってよい。

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// 整数の値を表す記号（`super::terms` が割り当てる番号）。
pub(crate) type Atom = u32;

/// 記号の積（昇順・同じ記号が並んでよい）。空は定数項。
pub(crate) type Mono = Vec<Atom>;

/// 判定の結果（D-1）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// いつも成り立つ。
    Holds,
    /// 決して成り立たない。
    Fails,
    /// どちらとも示せない。
    Unknown,
}

/// 整数の多項式（係数が 0 の項は持たない）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub(crate) struct Poly(BTreeMap<Mono, i128>);

impl Poly {
    pub(crate) fn constant(k: i128) -> Self {
        let mut p = Poly::default();
        if k != 0 {
            p.0.insert(Vec::new(), k);
        }
        p
    }

    pub(crate) fn atom(a: Atom) -> Self {
        Poly(BTreeMap::from([(vec![a], 1)]))
    }

    /// 定数なら、その値。
    pub(crate) fn as_const(&self) -> Option<i128> {
        match self.0.len() {
            0 => Some(0),
            1 => self.0.get(&Vec::new() as &Mono).copied(),
            _ => None,
        }
    }

    /// 1 つの記号そのものなら、その記号。
    pub(crate) fn as_atom(&self) -> Option<Atom> {
        match (self.0.len(), self.0.iter().next()) {
            (1, Some((m, 1))) if m.len() == 1 => Some(m[0]),
            _ => None,
        }
    }

    /// 項（記号の積と係数）。
    pub(crate) fn terms(&self) -> impl Iterator<Item = (&Mono, i128)> {
        self.0.iter().map(|(m, c)| (m, *c))
    }

    /// 使っている記号。
    pub(crate) fn atoms(&self) -> impl Iterator<Item = Atom> + '_ {
        self.0.keys().flatten().copied()
    }

    fn has_atom(&self, a: Atom) -> bool {
        self.atoms().any(|b| b == a)
    }

    /// `self + k * other`。係数があふれたら `None`。
    pub(crate) fn add_scaled(&self, other: &Poly, k: i128) -> Option<Poly> {
        let mut out = self.0.clone();
        for (m, c) in &other.0 {
            let add = c.checked_mul(k)?;
            let slot = out.entry(m.clone()).or_insert(0);
            *slot = slot.checked_add(add)?;
            if *slot == 0 {
                out.remove(m);
            }
        }
        Some(Poly(out))
    }

    pub(crate) fn add(&self, other: &Poly) -> Option<Poly> {
        self.add_scaled(other, 1)
    }

    pub(crate) fn sub(&self, other: &Poly) -> Option<Poly> {
        self.add_scaled(other, -1)
    }

    pub(crate) fn add_const(&self, k: i128) -> Option<Poly> {
        self.add_scaled(&Poly::constant(1), k)
    }

    pub(crate) fn neg(&self) -> Option<Poly> {
        Poly::default().sub(self)
    }

    /// 積。項が [`MAX_TERMS`] を超える・係数があふれるなら `None`。
    pub(crate) fn mul(&self, other: &Poly) -> Option<Poly> {
        let mut out: BTreeMap<Mono, i128> = BTreeMap::new();
        for (a, c) in &self.0 {
            for (b, d) in &other.0 {
                let mut m: Mono = a.iter().chain(b).copied().collect();
                if m.len() > MAX_DEGREE {
                    return None;
                }
                m.sort_unstable();
                let prod = c.checked_mul(*d)?;
                let slot = out.entry(m).or_insert(0);
                *slot = slot.checked_add(prod)?;
            }
        }
        out.retain(|_, c| *c != 0);
        (out.len() <= MAX_TERMS).then_some(Poly(out))
    }

    /// `self == 0` を記号 `a` について解いた式（`a` の係数が ±1 で、ほかに `a` が無いとき）。
    pub(crate) fn solve(&self, a: Atom) -> Option<Poly> {
        let k = self.0.get(&vec![a]).copied().filter(|k| k.abs() == 1)?;
        let rest = self.add_scaled(&Poly::atom(a), -k)?;
        if rest.atoms().any(|b| b == a) {
            return None;
        }
        rest.mul(&Poly::constant(-k))
    }

    /// 記号 `a` を多項式 `by` で置き換える（積の中の `a` も）。
    pub(crate) fn subst(&self, a: Atom, by: &Poly) -> Option<Poly> {
        if !self.0.keys().any(|m| m.contains(&a)) {
            return Some(self.clone());
        }
        let mut out = Poly::default();
        for (m, c) in &self.0 {
            let mut term = Poly::constant(*c);
            for x in m {
                term = if *x == a { term.mul(by)? } else { term.mul(&Poly::atom(*x))? };
            }
            out = out.add(&term)?;
        }
        Some(out)
    }

    /// いくつもの記号を**同時に**置き換える（置き換えた後の式に、置き換える記号が出てきてよい）。
    pub(crate) fn subst_all(&self, map: &BTreeMap<Atom, Poly>) -> Option<Poly> {
        if !self.atoms().any(|a| map.contains_key(&a)) {
            return Some(self.clone());
        }
        let mut out = Poly::default();
        for (m, c) in &self.0 {
            let mut term = Poly::constant(*c);
            for x in m {
                term = match map.get(x) {
                    Some(by) => term.mul(by)?,
                    None => term.mul(&Poly::atom(*x))?,
                };
            }
            out = out.add(&term)?;
        }
        Some(out)
    }

    /// 表示（`name` は記号の書き方）。エラーの文面が使う。
    pub(crate) fn show(&self, name: &dyn Fn(Atom) -> String) -> String {
        if self.0.is_empty() {
            return "0".to_string();
        }
        let mut out = String::new();
        // 定数項は最後に書く（`n + 1`）。
        let (consts, rest): (Vec<_>, Vec<_>) = self.0.iter().partition(|(m, _)| m.is_empty());
        for (m, c) in rest.into_iter().chain(consts) {
            let neg = *c < 0;
            let abs = c.unsigned_abs();
            match (out.is_empty(), neg) {
                (true, true) => out.push('-'),
                (true, false) => {}
                (false, true) => out.push_str(" - "),
                (false, false) => out.push_str(" + "),
            }
            let names: Vec<String> = m.iter().map(|a| name(*a)).collect();
            match (m.is_empty(), abs) {
                (true, k) => out.push_str(&k.to_string()),
                (false, 1) => out.push_str(&names.join(" * ")),
                (false, k) => out.push_str(&format!("{k} * {}", names.join(" * "))),
            }
        }
        out
    }
}

/// 整数の条件。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Cond {
    True,
    False,
    /// `p >= 0`
    Ge(Poly),
    /// `p == 0`
    Eq(Poly),
    /// `p != 0`
    Ne(Poly),
    And(Vec<Cond>),
    Or(Vec<Cond>),
    /// 判定できない条件（文字列の比較・関数の呼び出し…）。事実としては何も言わず、示したい条件としては「不明」。
    Opaque,
}

impl Cond {
    /// `a <= b`（あふれたら `Opaque`）。
    pub(crate) fn le(a: &Poly, b: &Poly) -> Cond {
        b.sub(a).map_or(Cond::Opaque, Cond::Ge)
    }

    /// `a < b`。
    pub(crate) fn lt(a: &Poly, b: &Poly) -> Cond {
        b.sub(a).and_then(|d| d.add_const(-1)).map_or(Cond::Opaque, Cond::Ge)
    }

    pub(crate) fn eq(a: &Poly, b: &Poly) -> Cond {
        a.sub(b).map_or(Cond::Opaque, Cond::Eq)
    }

    pub(crate) fn ne(a: &Poly, b: &Poly) -> Cond {
        a.sub(b).map_or(Cond::Opaque, Cond::Ne)
    }

    /// 否定。`Opaque` の否定は `Opaque`（真とも偽とも言えないまま）。
    pub(crate) fn negate(&self) -> Cond {
        match self {
            Cond::True => Cond::False,
            Cond::False => Cond::True,
            // not (p >= 0)  ⇔  -p - 1 >= 0
            Cond::Ge(p) => p.neg().and_then(|n| n.add_const(-1)).map_or(Cond::Opaque, Cond::Ge),
            Cond::Eq(p) => Cond::Ne(p.clone()),
            Cond::Ne(p) => Cond::Eq(p.clone()),
            Cond::And(cs) => Cond::Or(cs.iter().map(Cond::negate).collect()),
            Cond::Or(cs) => Cond::And(cs.iter().map(Cond::negate).collect()),
            Cond::Opaque => Cond::Opaque,
        }
    }

    pub(crate) fn has_opaque(&self) -> bool {
        match self {
            Cond::Opaque => true,
            Cond::And(cs) | Cond::Or(cs) => cs.iter().any(Cond::has_opaque),
            _ => false,
        }
    }

    /// 条件が使う記号を `out` に足す。
    pub(crate) fn collect_atoms(&self, out: &mut BTreeSet<Atom>) {
        match self {
            Cond::Ge(p) | Cond::Eq(p) | Cond::Ne(p) => out.extend(p.atoms()),
            Cond::And(cs) | Cond::Or(cs) => cs.iter().for_each(|c| c.collect_atoms(out)),
            Cond::True | Cond::False | Cond::Opaque => {}
        }
    }

    fn has_atom(&self, a: Atom) -> bool {
        match self {
            Cond::Ge(p) | Cond::Eq(p) | Cond::Ne(p) => p.has_atom(a),
            Cond::And(cs) | Cond::Or(cs) => cs.iter().any(|c| c.has_atom(a)),
            Cond::True | Cond::False | Cond::Opaque => false,
        }
    }

    /// 条件の中の多項式を全部 `f` で写す（`f` が `None` を返したら `Opaque`）。
    pub(crate) fn map_polys(&self, f: &dyn Fn(&Poly) -> Option<Poly>) -> Cond {
        match self {
            Cond::Ge(p) => f(p).map_or(Cond::Opaque, Cond::Ge),
            Cond::Eq(p) => f(p).map_or(Cond::Opaque, Cond::Eq),
            Cond::Ne(p) => f(p).map_or(Cond::Opaque, Cond::Ne),
            Cond::And(cs) => Cond::And(cs.iter().map(|c| c.map_polys(f)).collect()),
            Cond::Or(cs) => Cond::Or(cs.iter().map(|c| c.map_polys(f)).collect()),
            Cond::True | Cond::False | Cond::Opaque => self.clone(),
        }
    }
}

/// 1 つの多項式の項の数の上限。
const MAX_TERMS: usize = 64;
/// 記号の積の次数の上限。
const MAX_DEGREE: usize = 6;
/// 消去の途中で持つ式の数の上限。超えたら「不明」。
const MAX_ROWS: usize = 600;
/// 1 回の判定で試す場合分け（`or`・`!=`）の葉の上限。
const MAX_LEAVES: usize = 64;
/// 積の補題（2 つの不等式を掛ける）を試すときの、不等式の数の上限。
const MAX_PRODUCT_ROWS: usize = 14;

/// 事実 `facts` のもとで、条件 `goal` を判定する。
pub(crate) fn judge(facts: &[Cond], goal: &Cond) -> Verdict {
    if holds(facts, goal) {
        return Verdict::Holds;
    }
    // 事実と条件が両立しなければ、決して成り立たない。
    // ⚠ `Opaque` を含む条件でも、ほかの部分が事実と矛盾すれば「合わない」と言ってよい（`Opaque` は何も言わないだけ）。
    if contradicts(facts, std::slice::from_ref(goal)) {
        return Verdict::Fails;
    }
    Verdict::Unknown
}

/// 事実から条件がいつも成り立つと示せるか。
pub(crate) fn holds(facts: &[Cond], goal: &Cond) -> bool {
    match goal {
        Cond::True => true,
        Cond::Opaque => contradicts(facts, &[]),
        // `and` は 1 つずつ示す（場合分けを増やさない）。
        Cond::And(cs) => cs.iter().all(|c| holds(facts, c)),
        // ⚠ `Opaque` を含む `or` は、`Opaque` でない側だけで示せれば成り立つ。
        Cond::Or(cs) if goal.has_opaque() => {
            let known: Vec<Cond> = cs.iter().filter(|c| !c.has_opaque()).cloned().collect();
            holds(facts, &Cond::Or(known))
        }
        _ => contradicts(facts, &[goal.negate()]),
    }
}

/// `facts` と `extra` が両立しないと示せるか。
pub(crate) fn contradicts(facts: &[Cond], extra: &[Cond]) -> bool {
    let mut sys = System::default();
    for c in relevant(facts, extra).into_iter().chain(extra) {
        if !sys.assume(c) {
            return true;
        }
    }
    let mut leaves = 0;
    sys.unsat(None, &mut leaves)
}

/// `extra` の記号と（事実を伝って）つながる事実だけを選ぶ。`extra` に記号が無ければ全部。
fn relevant<'a>(facts: &'a [Cond], extra: &[Cond]) -> Vec<&'a Cond> {
    let mut seen = BTreeSet::new();
    extra.iter().for_each(|c| c.collect_atoms(&mut seen));
    if seen.is_empty() {
        return facts.iter().collect();
    }
    let atoms: Vec<BTreeSet<Atom>> = facts
        .iter()
        .map(|c| {
            let mut s = BTreeSet::new();
            c.collect_atoms(&mut s);
            s
        })
        .collect();
    let mut used = vec![false; facts.len()];
    loop {
        let mut grew = false;
        for (i, set) in atoms.iter().enumerate() {
            if !used[i] && (set.is_empty() || set.iter().any(|a| seen.contains(a))) {
                used[i] = true;
                grew = true;
                seen.extend(set.iter().copied());
            }
        }
        if !grew {
            break;
        }
    }
    facts.iter().zip(used).filter_map(|(c, u)| u.then_some(c)).collect()
}

/// 両立するかを調べる条件の集まり。
#[derive(Clone, Default)]
struct System {
    // 場合分けの枝ごとに写すので、式は共有する
    /// `p >= 0`
    ge: Vec<Rc<Poly>>,
    /// `p == 0`
    eq: Vec<Poly>,
    /// `p != 0`
    ne: Vec<Rc<Poly>>,
    /// `or`（それぞれの枝）
    or: Vec<Rc<Vec<Cond>>>,
}

impl System {
    /// 条件を足す。それだけで矛盾すると分かれば `false`。
    fn assume(&mut self, c: &Cond) -> bool {
        match c {
            Cond::True | Cond::Opaque => true,
            Cond::False => false,
            Cond::Ge(p) => match p.as_const() {
                Some(k) => k >= 0,
                None => {
                    self.ge.push(Rc::new(p.clone()));
                    true
                }
            },
            Cond::Eq(p) => match p.as_const() {
                Some(k) => k == 0,
                None => {
                    self.eq.push(p.clone());
                    true
                }
            },
            Cond::Ne(p) => match p.as_const() {
                Some(k) => k != 0,
                None => {
                    self.ne.push(Rc::new(p.clone()));
                    true
                }
            },
            Cond::And(cs) => cs.iter().all(|c| self.assume(c)),
            Cond::Or(cs) => match cs.as_slice() {
                [] => false,
                [one] => self.assume(one),
                // `Opaque` の枝を持つ `or` は何も言わない
                many if many.contains(&Cond::Opaque) => true,
                many => {
                    self.or.push(Rc::new(many.to_vec()));
                    true
                }
            },
        }
    }

    /// 等式を使って記号を消す。矛盾が分かれば `None`。`fresh` に、書き換えた不等式の記号を足す。
    fn eliminate_equalities(mut self, fresh: &mut BTreeSet<Atom>) -> Option<System> {
        let mut stuck: Vec<Poly> = Vec::new();
        while let Some(p) = self.eq.pop() {
            if let Some(k) = p.as_const() {
                if k != 0 {
                    return None;
                }
                continue;
            }
            // 係数の最大公約数で割り切れない定数項を持つ等式は、整数では成り立たない
            let (g, k) = content(&p);
            if g > 1 && k % g != 0 {
                return None;
            }
            // 係数 ±1 の、ほかの項の積に出てこない記号を選んで、残りの式で置き換える
            let pick = p.terms().find_map(|(m, c)| {
                let [a] = m.as_slice() else { return None };
                (c.abs() == 1 && !p.terms().any(|(o, _)| o != m && o.contains(a))).then_some((*a, c))
            });
            let by = pick.and_then(|(a, c)| {
                // c * a + rest == 0  ⇒  a == -c * rest
                let rest = p.add_scaled(&Poly::atom(a), -c)?;
                Some((a, Poly::default().add_scaled(&rest, -c)?))
            });
            let Some((a, by)) = by else {
                stuck.push(p);
                continue;
            };
            let map = |q: &Poly| q.subst(a, &by);
            // ⚠ 置き換えで式が大きくなりすぎたものは捨てる（事実が減るだけなので健全）
            let old = std::mem::take(&mut self);
            self.eq = old.eq.iter().chain(&stuck).filter_map(map).collect();
            stuck.clear();
            for p in old.ge {
                if !p.has_atom(a) {
                    self.ge.push(p);
                    continue;
                }
                let Some(q) = map(&p) else { continue };
                fresh.extend(q.atoms());
                if !self.assume(&Cond::Ge(q)) {
                    return None;
                }
            }
            for p in old.ne {
                if !p.has_atom(a) {
                    self.ne.push(p);
                    continue;
                }
                let Some(q) = map(&p) else { continue };
                fresh.extend(q.atoms());
                if !self.assume(&Cond::Ne(q)) {
                    return None;
                }
            }
            for branches in old.or {
                if !branches.iter().any(|c| c.has_atom(a)) {
                    self.or.push(branches);
                    continue;
                }
                let cs: Vec<Cond> = branches.iter().map(|c| c.map_polys(&|q| q.subst(a, &by))).collect();
                if !self.assume(&Cond::Or(cs)) {
                    return None;
                }
            }
        }
        // 置き換えに使えなかった等式は、両向きの不等式として残す
        for p in stuck {
            fresh.extend(p.atoms());
            if let Some(n) = p.neg() {
                self.ge.push(Rc::new(n));
            }
            self.ge.push(Rc::new(p));
        }
        Some(self)
    }

    /// 両立しないと示せるか。`leaves` は、ここまでに調べた場合の数。`fresh` は、場合分けで足した条件の記号（最初は `None`）: 足す前の
    /// 不等式からは矛盾が出なかったので、足した条件とつながる不等式だけを見ればよい。
    ///
    /// 場合分けは 1 つ（`or` か `!=`）を選んで枝ごとに進む。残りの場合分けは枝の中で調べるので、選び直して試す必要は無い。
    fn unsat(self, fresh: Option<BTreeSet<Atom>>, leaves: &mut usize) -> bool {
        let split = fresh.is_some();
        let mut fresh = fresh.unwrap_or_default();
        let Some(mut sys) = self.eliminate_equalities(&mut fresh) else { return true };
        *leaves += 1;
        if *leaves > MAX_LEAVES {
            return false;
        }
        let refuted = match split {
            true => rows_unsat(connected(&sys.ge, &mut fresh)),
            false => rows_unsat(sys.ge.iter().map(|p| &**p)),
        };
        if refuted {
            return true;
        }
        // `!=`: 片側（正・負）だけが両立しないなら、反対側に決まる。両側とも両立しなければ矛盾
        let mut i = 0;
        while i < sys.ne.len() {
            if (split && !sys.ne[i].atoms().any(|a| fresh.contains(&a))) || sys.is_free(&sys.ne[i]) {
                i += 1;
                continue;
            }
            let sides = sides_of(&sys.ne[i]);
            let dead = sides.each_ref().map(|s| s.as_ref().is_some_and(|q| rows_unsat_with(&sys.ge, q)));
            match (dead, sides) {
                ([true, true], _) => return true,
                ([true, false], [_, Some(q)]) | ([false, true], [Some(q), _]) => {
                    sys.ne.swap_remove(i);
                    fresh.extend(q.atoms());
                    sys.ge.push(Rc::new(q));
                    connected(&sys.ge, &mut fresh);
                    i = 0;
                }
                _ => i += 1,
            }
        }
        if let Some(branches) = sys.or.pop() {
            return branches.iter().all(|b| {
                let mut s = sys.clone();
                let mut fresh = BTreeSet::new();
                b.collect_atoms(&mut fresh);
                !s.assume(b) || s.unsat(Some(fresh), leaves)
            });
        }
        if sys.products_unsat() {
            return true;
        }
        let ne = std::mem::take(&mut sys.ne);
        sys.ne = ne.into_iter().filter(|p| !sys.is_free(p)).collect();
        let Some(p) = sys.ne.pop() else { return false };
        sides_of(&p).into_iter().all(|side| {
            let Some(q) = side else { return false };
            let mut s = sys.clone();
            let fresh = q.atoms().collect();
            s.ge.push(Rc::new(q));
            s.unsat(Some(fresh), leaves)
        })
    }

    /// `p != 0` が、いつでも成り立たせられるか: 不等式に出てこない記号を（1 次の項だけに）持つので、その記号の値を選べばよい。そういう
    /// `!=` はいくつあっても、両立しない理由にならない（値の番号どうしの `!=` は、ほとんどがこれ）。
    fn is_free(&self, p: &Poly) -> bool {
        p.terms().any(|(m, _)| match m.as_slice() {
            [a] => !p.terms().any(|(o, _)| o != m && o.contains(a)) && !self.ge.iter().any(|q| q.has_atom(*a)),
            _ => false,
        })
    }

    /// 積の補題: 不等式どうしを掛けた式（`a >= 0`・`b >= 0` なら `a * b >= 0`）も足して、もう一度調べる。
    /// 平らに並べた行列の添字（`i * M + j < N * M`）に要る。積の項を持つ式があり、不等式が少ないときだけ。
    fn products_unsat(&self) -> bool {
        let nonlinear = self.ge.iter().any(|p| p.terms().any(|(m, _)| m.len() > 1));
        if !nonlinear || self.ge.len() > MAX_PRODUCT_ROWS {
            return false;
        }
        let mut rows: Vec<Poly> = self.ge.iter().map(|p| (**p).clone()).collect();
        for (i, a) in self.ge.iter().enumerate() {
            for b in &self.ge[i..] {
                rows.extend(a.mul(b));
            }
        }
        rows_unsat(&rows)
    }
}

/// `p != 0` の 2 つの側: `p >= 1` と `p <= -1`（どちらも `q >= 0` の形の `q`）。
fn sides_of(p: &Poly) -> [Option<Poly>; 2] {
    [p.add_const(-1), p.neg().and_then(|n| n.add_const(-1))]
}

/// `rows`（それだけでは矛盾が出なかったもの）に `extra >= 0` を足すと両立しないか。
fn rows_unsat_with(rows: &[Rc<Poly>], extra: &Poly) -> bool {
    rows_unsat(connected(rows, &mut extra.atoms().collect()).into_iter().chain([extra]))
}

/// `rows` のうち、記号 `seen` と（ほかの式を伝って）つながるもの。その記号を `seen` に足す。
fn connected<'p>(rows: &'p [Rc<Poly>], seen: &mut BTreeSet<Atom>) -> Vec<&'p Poly> {
    let mut rest: Vec<&Poly> = rows.iter().map(|p| &**p).collect();
    let mut out = Vec::new();
    loop {
        let known = out.len();
        rest.retain(|p| {
            let hit = p.atoms().any(|a| seen.contains(&a));
            if hit {
                seen.extend(p.atoms());
                out.push(*p);
            }
            !hit
        });
        if out.len() == known {
            return out;
        }
    }
}

/// 多項式の、記号を持つ項の係数の最大公約数と、定数項。
fn content(p: &Poly) -> (i128, i128) {
    let (mut g, mut k) = (0i128, 0i128);
    for (m, c) in p.terms() {
        if m.is_empty() {
            k = c;
        } else {
            g = gcd(g, c.abs());
        }
    }
    (g, k)
}

fn gcd(a: i128, b: i128) -> i128 {
    if b == 0 { a } else { gcd(b, a % b) }
}

/// 不等式 `p >= 0` を、係数の最大公約数で割って定数を切り捨てた形にする（整数の丸め）。
fn tighten(p: Poly) -> Poly {
    let (g, k) = content(&p);
    if g <= 1 {
        return p;
    }
    let mut out = BTreeMap::new();
    for (m, c) in p.0 {
        if !m.is_empty() {
            out.insert(m, c / g);
        }
    }
    let k = k.div_euclid(g);
    if k != 0 {
        out.insert(Vec::new(), k);
    }
    Poly(out)
}

/// `p >= 0` の集まりが両立しないと示せるか（Fourier–Motzkin）。
fn rows_unsat<'p>(input: impl IntoIterator<Item = &'p Poly>) -> bool {
    // 同じ係数の式は、定数が小さい（強い）ほうだけを残す。鍵は記号を持つ項、値は定数項。
    type Rows = BTreeMap<Vec<(Mono, i128)>, i128>;
    fn insert(rows: &mut Rows, p: Poly) -> bool {
        let p = tighten(p);
        if let Some(k) = p.as_const() {
            return k >= 0;
        }
        let mut k = 0;
        let mut key = Vec::with_capacity(p.0.len());
        for (m, c) in p.0 {
            if m.is_empty() {
                k = c;
            } else {
                key.push((m, c));
            }
        }
        rows.entry(key).and_modify(|old| *old = (*old).min(k)).or_insert(k);
        true
    }
    let mut rows: Rows = BTreeMap::new();
    for p in input {
        if !insert(&mut rows, p.clone()) {
            return true;
        }
    }
    // ほかの記号と結び付いていない記号（`0 <= b <= 1` だけの旗など）は、範囲が空かどうかだけを見て外す
    let linked: BTreeSet<Mono> = rows.keys().filter(|k| k.len() > 1).flatten().map(|(m, _)| m.clone()).collect();
    let alone = |key: &[(Mono, i128)]| matches!(key, [(m, _)] if !linked.contains(m));
    let empty = |(key, k): (&Vec<(Mono, i128)>, &i128)| match &key[..] {
        // `m + k >= 0` と `-m + j >= 0`（係数は `tighten` で ±1 になっている）
        [(m, 1)] if alone(key) => rows.get(&vec![(m.clone(), -1)]).is_some_and(|j| k.checked_add(*j).is_some_and(|r| r < 0)),
        _ => false,
    };
    if rows.iter().any(empty) {
        return true;
    }
    rows.retain(|key, _| !alone(key));
    loop {
        // 消す変数: 新しくできる式がいちばん少ないもの
        let mut counts: BTreeMap<&Mono, (usize, usize)> = BTreeMap::new();
        for key in rows.keys() {
            for (m, c) in key {
                let e = counts.entry(m).or_default();
                if *c > 0 { e.0 += 1 } else { e.1 += 1 }
            }
        }
        let Some((var, _)) = counts.iter().min_by_key(|(_, (lo, hi))| (lo * hi) as i64 - (*lo + *hi) as i64) else {
            return false;
        };
        let var: Mono = (*var).clone();
        let (mut lo, mut hi, mut next): (Vec<(Poly, i128)>, Vec<(Poly, i128)>, Rows) = Default::default();
        for (key, k) in rows {
            match key.iter().find(|(m, _)| *m == var).map(|(_, c)| *c) {
                None => {
                    next.insert(key, k);
                }
                Some(c) => {
                    let mut p: BTreeMap<Mono, i128> = key.into_iter().collect();
                    if k != 0 {
                        p.insert(Vec::new(), k);
                    }
                    if c > 0 { lo.push((Poly(p), c)) } else { hi.push((Poly(p), -c)) }
                }
            }
        }
        if next.len() + lo.len() * hi.len() > MAX_ROWS {
            return false;
        }
        for (a, ca) in &lo {
            for (b, cb) in &hi {
                // cb * a + ca * b で変数が消える
                let Some(p) = Poly::default().add_scaled(a, *cb).and_then(|p| p.add_scaled(b, *ca)) else { continue };
                if !insert(&mut next, p) {
                    return true;
                }
            }
        }
        rows = next;
    }
}
