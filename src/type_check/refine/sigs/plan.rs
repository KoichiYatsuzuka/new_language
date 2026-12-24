// type_check/refine/sigs/plan.rs — 値テンプレートを、実行時にどう決めるか。
//
// 引数からいつも計算できるもの（`len(a)`）・最初の要素から計算するもの（`len(a[0])`。リストが空だと計算できない）・呼ぶ側しか知らない
// もの（`zeros<|3|>()`）に分かれる。後の 2 つは、本体が読むときだけ問題になる。

use std::collections::HashSet;

use super::super::build::{mentions, solve_for, At};
use super::super::effects::root_name;
use super::super::lower::{expr_names, names_in, replace_names};
use super::super::ty::Ty;
use super::{Checks, ClassInfo, FnInfo, Same, Tables, Values};
use crate::ast::{BinOp, Expr, Stmt};
use crate::token::Span;
use crate::type_check::types::InferredType;

/// 容器の要素 1 つずつについて確かめること。
pub(in crate::type_check::refine) struct Each {
    /// 容器
    pub(in crate::type_check::refine) path: Expr,
    /// 回すもの（`dict` なら `path.values()`）
    pub(in crate::type_check::refine) over: Expr,
    /// 要素を受ける変数の名前
    pub(in crate::type_check::refine) item: String,
    /// リストか（最初の要素を `path[0]` と読める）
    pub(super) list: bool,
    /// 容器の型（容器そのものの長さは除く）
    pub(in crate::type_check::refine) ty: Ty,
    pub(in crate::type_check::refine) checks: Checks,
}

impl Each {
    /// 要素の型の `<| |>` に、名前 `n` があるか。
    pub(in crate::type_check::refine) fn mentions(&self, n: &str) -> bool {
        let mut hit = false;
        self.ty.each_value(&mut |e| hit |= mentions(e, n));
        hit
    }

    /// 要素の中のリストの長さのうち、`len(..)` から求めた（だから 0 以上の）ものを除いた式。要素が無ければ、要素ごとに見ても
    /// 分からない。`value`: 値テンプレートを、引数から求める式に直す。
    pub(in crate::type_check::refine) fn free_lengths(&self, value: &dyn Fn(&Expr) -> Expr) -> Vec<Expr> {
        fn go(t: &Ty, value: &dyn Fn(&Expr) -> Expr, out: &mut Vec<Expr>) {
            match t {
                Ty::Named { name, args, values } => {
                    let own = values.iter().flatten().filter(|_| name == "list");
                    out.extend(own.filter(|e| !matches!(value(e), Expr::Int(0..) | Expr::Call { .. })).cloned());
                    args.iter().for_each(|t| go(t, value, out));
                }
                Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().for_each(|t| go(t, value, out)),
                Ty::Tagged(t, _) => go(t, value, out),
                Ty::Plain(_) => {}
            }
        }
        let mut out = Vec::new();
        go(&self.ty, value, &mut out);
        out
    }

    /// 容器 `path` の要素を受ける変数の名前。入れ子の内側ほど長いので、重ならない。
    pub(super) fn item_name(path: &Expr) -> String {
        const ITEM: &str = "__item";
        match root_name(path).filter(|n| n.starts_with(ITEM)) {
            Some(outer) => format!("{outer}_"),
            None => ITEM.to_string(),
        }
    }
}

/// 値テンプレートを、引数から実行時に計算する式。
pub(in crate::type_check::refine) struct Def {
    pub(in crate::type_check::refine) name: String,
    pub(in crate::type_check::refine) expr: Expr,
    /// 式が最初の要素を読むリスト（`len(a[0])` の `a`）。どれか 1 つでも空なら計算できない
    pub(in crate::type_check::refine) needs: Vec<Expr>,
}

/// 本体が読むのに、引数からはいつも計算できるとは限らない値テンプレート。
pub(in crate::type_check::refine) struct Hidden {
    pub(in crate::type_check::refine) name: String,
    /// [`Def::needs`]。空なら、呼ぶ側が書くしかない
    pub(in crate::type_check::refine) needs: Vec<Expr>,
}

/// コンストラクタの、値テンプレートの決め方。
pub(in crate::type_check::refine) struct Constructor {
    /// 引数から計算するもの（自動の `__init__`）
    pub(in crate::type_check::refine) defs: Vec<Def>,
    pub(in crate::type_check::refine) hidden: Vec<Hidden>,
    /// 自動の `__init__` が無い（利用者が書いた `__init__` が `self.N = ..` を代入する）
    pub(in crate::type_check::refine) written: bool,
}

/// 本体が実行時に読む名前。型テスト（`x is list[int]<|N|>`）と、入れ子の関数が値テンプレートを決めるのに使う型・前提条件の中も。
pub(super) fn names_read(body: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    names_in(body, &mut out);
    out
}

impl Tables {
    /// 型 `t` の値には、ほかの型の値も入りうるか（`Union`・`Any`・trait …）。
    fn is_wide(&self, module: &str, t: &InferredType) -> bool {
        match t {
            InferredType::Union(_) | InferredType::Any => true,
            InferredType::NamedInstance(n) => {
                self.class_in(module, n).is_none() && !self.enums.contains_key(&self.resolve_in(module, n))
            }
            _ => false,
        }
    }

    /// 値テンプレート `names`（`f` のものか、`f` を `__init__` に持つクラスのもの）のうち、引数から計算できるものと、その式。後のものは
    /// 前のものを使ってよい。
    pub(in crate::type_check::refine) fn definitions(&self, f: &FnInfo, names: &Values, at: &At) -> Vec<Def> {
        let checks = self.runtime_checks(f, at);
        let mut pairs: Vec<(Same, Vec<Expr>)> = checks.values.into_iter().map(|s| (s, Vec::new())).collect();
        // `{n == N}`: 前提条件が値テンプレートを決める
        for c in &f.conds {
            if let Expr::BinOp { op: BinOp::Eq, left, right, .. } = c {
                for (have, want) in [(left, right), (right, left)] {
                    pairs.push((Same { have: at.copy(have), want: (**want).clone(), ty: None, by_content: false }, Vec::new()));
                }
            }
        }
        // 要素を読むものは、ほかから決まらないときだけ使う
        checks.each.into_iter().for_each(|e| first_items(at, e, &[], &mut pairs));
        // `Cell<|n|>`（`v: Union[int, str]`）から決まる `n: int` は、絞り込んで読む
        let narrowed = |n: &str, s: &Same, e: Expr| match (names.ty(n), &s.ty) {
            (Some(want), Some(have)) if matches!(s.want, Expr::Ident { .. }) && want.parsed.as_ref() != Some(have) && self.is_wide(&f.module, have) => {
                at.must_be(e, &want.core)
            }
            _ => e,
        };
        let mut out: Vec<Def> = Vec::new();
        let open = |out: &[Def], e: &Expr| -> Vec<&String> {
            names.iter().filter(|n| !out.iter().any(|d| d.name == **n) && mentions(e, n)).collect()
        };
        loop {
            let next = pairs.iter().find_map(|(s, needs)| match open(&out, &s.want)[..] {
                // 移項できるのは整数だけ
                [n] if open(&out, &s.have).is_empty() && (names.is_int(n) || matches!(s.want, Expr::Ident { .. })) => {
                    let e = solve_for(at, n, &s.want, at.copy(&s.have))?;
                    Some(Def { name: n.clone(), expr: narrowed(n, s, e), needs: needs.iter().map(|x| at.copy(x)).collect() })
                }
                _ => None,
            });
            match next {
                Some(d) => out.push(d),
                None => return out,
            }
        }
    }

    /// クラス `c` のコンストラクタが、値テンプレートをどう決めるか。
    pub(in crate::type_check::refine) fn constructor(&self, c: &ClassInfo, at: &At) -> Constructor {
        let inits = c.methods.get("__init__").map_or(&[][..], |fs| &fs[..]);
        // どの値テンプレートも、フィールドに入れるので読む
        let all: HashSet<String> = c.values.iter().cloned().collect();
        match inits.iter().find(|f| f.generated) {
            Some(f) => {
                let defs = self.definitions(f, &c.values, at);
                let hidden = hidden(&c.values, &defs, &all, at);
                Constructor { defs, hidden, written: false }
            }
            None if inits.is_empty() => Constructor { defs: Vec::new(), hidden: hidden(&c.values, &[], &all, at), written: false },
            None => Constructor { defs: Vec::new(), hidden: Vec::new(), written: true },
        }
    }

    /// 関数 `f` の値テンプレートのうち、本体が読むのに、引数からいつも計算できるとは限らないもの。
    pub(in crate::type_check::refine) fn hidden_values(&self, f: &FnInfo) -> Vec<Hidden> {
        let at = At(Span::unknown());
        let defs = self.definitions(f, &f.values, &at);
        // 後の定義が前の定義を使うので、後ろから見る
        let mut read = f.reads.clone();
        for d in defs.iter().rev() {
            if read.contains(&d.name) {
                expr_names(&d.expr, &mut read);
            }
        }
        hidden(&f.values, &defs, &read, &at)
    }
}

fn hidden(values: &Values, defs: &[Def], read: &HashSet<String>, at: &At) -> Vec<Hidden> {
    let one = |n: &String| {
        let needs = match defs.iter().find(|d| d.name == *n) {
            Some(d) if d.needs.is_empty() => return None,
            Some(d) => d.needs.iter().map(|x| at.copy(x)).collect(),
            None => Vec::new(),
        };
        Some(Hidden { name: n.clone(), needs })
    };
    values.iter().filter(|n| read.contains(*n)).filter_map(one).collect()
}

/// 要素の全部で確かめること `e` を、最初の要素 `path[0]` について書いた等式にする。`needs`: 先に空でないことが要るリスト。
fn first_items(at: &At, e: Each, needs: &[Expr], out: &mut Vec<(Same, Vec<Expr>)>) {
    if !e.list {
        return;
    }
    let first = |x: &Expr| {
        let mut x = at.copy(x);
        replace_names(&mut x, &|n| (n == e.item).then(|| at.index(at.copy(&e.path), 0)));
        x
    };
    let mut needs: Vec<Expr> = needs.iter().map(|x| at.copy(x)).collect();
    needs.push(at.copy(&e.path));
    for s in e.checks.values {
        out.push((Same { have: first(&s.have), ..s }, needs.iter().map(|x| at.copy(x)).collect()));
    }
    for mut inner in e.checks.each {
        inner.path = first(&inner.path);
        first_items(at, inner, &needs, out);
    }
}
