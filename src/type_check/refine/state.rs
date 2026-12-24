// type_check/refine/state.rs — 実行のある時点で分かっていること（変数が指す値と、成り立つ条件）。
//
// 事実（[`Cond`]）は**値の番号**についての条件なので、`mut` の変数を書き換えても消さなくてよい。変数が新しい番号の値を指すように
// なるだけで、古い値について分かったことは今も正しい（D-3 の「書き換えで捨てる」は、これで実現する）。

use std::rc::Rc;

use super::linear::Cond;
use super::terms::{Terms, ValueId};
use super::ty::Shape;
use super::sigs::{FnInfo, Parts};
use crate::type_check::types::InferredType;

/// 自分の文のほかに、変数の何が変わりうるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Open {
    Never,
    /// 指しているものの中身
    Contents,
    /// 変数そのものも付け替えられうる
    Rebound,
}

/// 変数が指すものを、ほかのどの変数が指しうるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Owner {
    /// この関数が作ったもの（格納のたびに写すので、ほかの変数とは別のもの）
    Here,
    /// 外側の関数・モジュールの変数
    Outer,
    /// どこかの変数と同じもの（`mut` の仮引数・取り込んだモジュールの変数）
    Shared,
}

/// 変数の、書き換えても変わらない性質。
#[derive(Debug, Clone)]
pub(super) struct VarDecl {
    pub(super) name: Rc<str>,
    pub(super) mutable: bool,
    /// 引数に無いものを書き換えうる関数（`Reach::outer_call`）を呼んだら、何が変わりうるか。
    pub(super) open: Open,
    /// 呼び出しでなくても変わりうる（`static mut`・Python が持ち続けるもの）ので、読むたびに別の値とみなす。
    pub(super) always: bool,
    pub(super) owner: Owner,
    /// 値から届く、書き換えられるものの種類（分からなければ `None`）。重ならない 2 つの変数は、同じものを指さない。
    pub(super) parts: Option<Rc<Parts>>,
    /// 取り込んだモジュールの変数 `m.x` なら、根の名前（`m`）。
    pub(super) via: Option<Rc<Vec<String>>>,
    /// 宣言した型（書いていなければ、初期値の型）
    pub(super) ty: Option<Rc<InferredType>>,
    /// 宣言した型の `<| |>`。書き換えた後も成り立っていなければならない（D-9）。
    pub(super) shape: Option<Rc<Shape>>,
    /// 関数の定義が作った名前なら、そのシグネチャ。
    pub(super) func: Option<Rc<FnInfo>>,
    /// `for v in xs` の `v` なら `xs`: `v` は `xs` の要素そのものなので、どちらかの中身を書き換えたらもう片方も変わる。
    pub(super) alias_of: Option<Rc<Vec<Rc<str>>>>,
    /// `for i, v in enumerate(xs)` の `v` のように、要素の型に書いた条件（値テンプレート・タグ・長さ）があるのに、どれが `v` のものか
    /// 分からない。`v` を通した書き換えは照らせないので、エラーにする。
    pub(super) loose: bool,
    /// 取り込んだモジュールの名前（値ではない）。
    pub(super) module: bool,
}

impl VarDecl {
    /// この変数の値 `v` に、変数の名前を付ける。取り込んだモジュールの変数の名前は内部のものなので付けない（読んだ所の書き方
    /// `m.x` が名前になる）。
    pub(super) fn label(&self, terms: &mut Terms, v: ValueId) {
        if self.via.is_none() {
            terms.label(v, || self.name.to_string());
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Slot {
    pub(super) decl: Rc<VarDecl>,
    pub(super) val: ValueId,
}

/// 成り立つ条件の列（末尾に足すだけ。写しは尾を共有する）。
#[derive(Clone, Default)]
pub(super) struct Facts {
    head: Option<Rc<FactNode>>,
    len: usize,
}

struct FactNode {
    cond: Cond,
    next: Option<Rc<FactNode>>,
}

impl Drop for FactNode {
    /// 長い列を再帰で捨てない（スタックがあふれる）。
    fn drop(&mut self) {
        let mut next = self.next.take();
        while let Some(rc) = next {
            match Rc::try_unwrap(rc) {
                Ok(mut n) => next = n.next.take(),
                Err(_) => break,
            }
        }
    }
}

impl Facts {
    pub(super) fn push(&mut self, c: Cond) {
        match c {
            Cond::True | Cond::Opaque => {}
            Cond::And(cs) => cs.into_iter().for_each(|c| self.push(c)),
            // 同じ条件を続けて足さない（`a[i]` を何度も読むループの本体など）
            c if self.iter().take(16).any(|x| *x == c) => {}
            c => {
                self.head = Some(Rc::new(FactNode { cond: c, next: self.head.take() }));
                self.len += 1;
            }
        }
    }

    /// 新しいものから順に。
    pub(super) fn iter(&self) -> impl Iterator<Item = &Cond> {
        let mut cur = self.head.as_deref();
        std::iter::from_fn(move || {
            let n = cur?;
            cur = n.next.as_deref();
            Some(&n.cond)
        })
    }

    /// 古いものから順に写したもの。
    pub(super) fn to_vec(&self) -> Vec<Cond> {
        let mut v: Vec<Cond> = self.iter().cloned().collect();
        v.reverse();
        v
    }

    /// 2 つの列の、共通の部分（枝に分かれる前）と、それぞれが足した条件。
    pub(super) fn split(a: &Facts, b: &Facts) -> (Facts, Vec<Cond>, Vec<Cond>) {
        let (mut x, mut y) = (a.head.clone(), b.head.clone());
        let (mut n, mut m) = (a.len, b.len);
        let (mut only_a, mut only_b) = (Vec::new(), Vec::new());
        let pop = |h: &mut Option<Rc<FactNode>>, n: &mut usize, out: &mut Vec<Cond>| {
            let node = h.take().expect("length counts the nodes");
            out.push(node.cond.clone());
            *h = node.next.clone();
            *n -= 1;
        };
        while n > m {
            pop(&mut x, &mut n, &mut only_a);
        }
        while m > n {
            pop(&mut y, &mut m, &mut only_b);
        }
        while let (Some(p), Some(q)) = (&x, &y) {
            if Rc::ptr_eq(p, q) {
                break;
            }
            pop(&mut x, &mut n, &mut only_a);
            pop(&mut y, &mut m, &mut only_b);
        }
        only_a.reverse();
        only_b.reverse();
        (Facts { head: x, len: n }, only_a, only_b)
    }
}

/// ある時点の状態。
#[derive(Clone, Default)]
pub(super) struct State {
    pub(super) slots: Vec<Slot>,
    pub(super) facts: Facts,
    /// ここへ来ることがない（`return` / `raise` の後など）。
    pub(super) dead: bool,
}

impl State {
    pub(super) fn find(&self, name: &str) -> Option<usize> {
        self.slots.iter().rposition(|s| &*s.decl.name == name)
    }

    pub(super) fn declare(&mut self, decl: VarDecl, val: ValueId) {
        self.slots.push(Slot { decl: Rc::new(decl), val });
    }

    /// ブロックを出る: 中で宣言した名前を捨てる。
    pub(super) fn leave(&mut self, depth: usize) {
        self.slots.truncate(depth);
    }

    pub(super) fn assume(&mut self, c: Cond) {
        match &c {
            Cond::False => self.dead = true,
            Cond::Ge(p) if p.as_const().is_some_and(|k| k < 0) => self.dead = true,
            Cond::Eq(p) if p.as_const().is_some_and(|k| k != 0) => self.dead = true,
            Cond::Ne(p) if p.as_const() == Some(0) => self.dead = true,
            Cond::And(cs) => cs.iter().for_each(|c| self.assume(c.clone())),
            _ => self.facts.push(c),
        }
    }
}

impl VarDecl {
    pub(super) fn new(name: &str, mutable: bool) -> Self {
        VarDecl {
            name: Rc::from(name),
            mutable,
            open: Open::Never,
            always: false,
            owner: Owner::Here,
            parts: None,
            via: None,
            ty: None,
            shape: None,
            func: None,
            alias_of: None,
            loose: false,
            module: false,
        }
    }
}
