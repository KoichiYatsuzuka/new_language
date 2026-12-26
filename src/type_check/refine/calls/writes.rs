// type_check/refine/calls/writes.rs — 呼び出しと代入が書き換えるもの。

use std::rc::Rc;

use super::{Arg, loses, sized_list};
use super::super::breaks::{Breaks, Broken};
use super::super::effects::{Change, root_name};
use super::super::flow::{Env, Flow, ProblemKind, is_sized_list};
use super::super::sigs::FnInfo;
use super::super::state::{Open, State};
use super::super::terms::ValueId;
use super::super::ty::{Shape, Touch};
use super::super::value::Kind;
use crate::ast::Expr;
use crate::dep_syntax::shown as text;
use crate::token::Span;
use crate::type_check::types::InferredType;

impl<'a> Flow<'a> {
    /// `mut` の仮引数: 呼び先が書き換えた後も、渡した変数の宣言が成り立たなければならない（D-9）。
    /// 長さを書いていない仮引数に、長さを書いた変数を渡すと、呼び先が長さを変えうる。
    fn check_mut_place(&mut self, st: &mut State, a: &Arg, ty: Option<&Shape>, what: &str) {
        if self.quiet > 0 {
            return;
        }
        let broken = match self.place_shape(st, a.expr) {
            Some(declared) => loses(&declared, ty, true).map(|breaks| Broken { place: text(a.expr), breaks }),
            None if root_name(a.expr).is_some() => {
                let instance = matches!(self.type_at(a.expr), Some(InferredType::NamedInstance(_) | InferredType::GenericInstance { .. }));
                self.breakable_place(st, a.expr).filter(|_| !instance)
            }
            None if ty.is_some_and(Shape::breakable) => None,
            None => self.breakable_root(st, a.expr),
        };
        if let Some(b) = broken {
            self.report(a.expr.anchor_span(), b.problem(format!("passing it to {what}")));
        }
    }

    /// 仮引数の宣言した型の形。値テンプレートの値は、ここでは分からない（書いてあるかどうかだけを見る）。
    pub(super) fn param_shape(&mut self, f: &FnInfo, i: usize) -> Option<Shape> {
        let t = f.params[i].ty.clone().filter(|t| t.refined())?;
        Some(self.shape_of(&t, &Env { module: Rc::clone(&f.module), ..Env::default() }))
    }

    /// 呼び先が書き換えうるもの。`env` は、決まった値テンプレートと引数の値。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn effects(&mut self, st: &mut State, f: &FnInfo, skip: usize, to: &[Option<usize>], args: &[Arg], recv: Option<&Expr>, this: Option<ValueId>, env: Option<&Env>) {
        let writes = self.written_params(f);
        if self.quiet == 0 {
            self.check_steady(st, f, &writes, to, args, recv.filter(|_| skip == 1));
        }
        for (k, (p, a)) in f.params.iter().zip(to).enumerate() {
            if let (true, Some(i)) = (writes[k], a) {
                let a = &args[*i];
                let how = if p.ty.as_deref().is_some_and(sized_list) { Touch::SAME_LEN } else { Touch::ALL };
                let shape = self.param_shape(f, k);
                self.check_mut_place(st, a, shape.as_ref(), &format!("argument `{}` of `{}`", p.name, f.shown));
                // 呼び先は、宣言した形を守って書き換える
                let kept = p.ty.as_deref().filter(|t| t.refined()).zip(env).map(|(t, env)| self.shape_of(t, env));
                self.clobber(st, a.expr, a.val, how, kept.as_ref());
            }
        }
        // 仮引数に割り当てられなかった引数（`*xs` など）
        for (i, a) in args.iter().enumerate() {
            if !to.contains(&Some(i)) {
                self.clobber(st, a.expr, a.val, Touch::ALL, None);
            }
        }
        if let (1, Some(o), Some(v), Some(true)) = (skip, recv, this, writes.first()) {
            self.clobber(st, o, v, Touch::ALL, None);
        }
    }

    /// 仮引数ごとに、呼び先が書き換えうるか。
    ///
    /// trait・protocol のメソッドは、走りうるメソッドの全部を見る。宣言が `let` の仮引数は `mut` で実装できない（open_bugs.md #48・
    /// 2026-12-25）ので宣言だけでも決まるが、実装の分からない呼び先は、今も全部を書き換えうるとみなす。
    fn written_params(&self, f: &FnInfo) -> Vec<bool> {
        let mut out: Vec<bool> = f.params.iter().map(|p| p.mutable).collect();
        if f.open {
            match self.tables.implementers(f) {
                Some(fs) => {
                    for g in fs {
                        out.iter_mut().zip(&g.params).for_each(|(w, p)| *w |= p.mutable);
                    }
                }
                None => out.fill(true),
            }
        }
        out
    }

    /// 崩れうる条件を書いた `mut` の仮引数（`mut xs: list[int]<|N|>`・`mut cs: list[C<|3|>]`）に、同じ条件を宣言していない変数を
    /// 渡すなら、呼んでいる間にほかの所から書き換えられてはいけない（呼び先は、宣言した条件を信じて本体を照らしている）。
    fn check_steady(&mut self, st: &mut State, f: &FnInfo, writes: &[bool], to: &[Option<usize>], args: &[Arg], recv: Option<&Expr>) {
        for (k, (p, a)) in f.params.iter().zip(to).enumerate() {
            let (true, Some(i)) = (writes[k], a) else { continue };
            let Some(needs) = self.param_shape(f, k).filter(Shape::breakable) else { continue };
            let a = &args[*i];
            let declared = self.place_shape(st, a.expr);
            if loses(&needs, declared.as_ref(), true).is_none() {
                continue;
            }
            let mine = self.roots_of(st, a.expr);
            let outside = mine.iter().any(|i| st.slots[*i].decl.open > Open::Never);
            let mut got = (outside && self.reach.outer_fn(f)).then(|| format!("`{}` may also be changed by other code that `{}` runs", text(a.expr), f.shown));
            for (j, (q, b)) in f.params.iter().zip(to).enumerate() {
                let (true, Some(b)) = (j != k && writes[j], b) else { continue };
                // 同じ条件を書いた仮引数は、書き換えのたびに照らしている
                let kept = self.param_shape(f, j);
                if loses(&needs, kept.as_ref(), true).is_none() {
                    continue;
                }
                if self.roots_of(st, args[*b].expr).iter().any(|i| mine.contains(i)) {
                    got = Some(format!("`{}` is also passed to argument `{}`", text(a.expr), q.name));
                }
            }
            if let (Some(o), Some(true)) = (recv, writes.first()) {
                if self.roots_of(st, o).iter().any(|i| mine.contains(i)) {
                    got = Some(format!("`{}` belongs to `{}`, which the method may change", text(a.expr), text(o)));
                }
            }
            if let Some(got) = got {
                let keep = if is_sized_list(&needs) { "its length" } else { "the value templates and tags of its elements" };
                let what = format!("argument `{}` of `{}` must keep {keep} during the call", p.name, f.shown);
                self.report(a.expr.anchor_span(), ProblemKind::Unproven { what, got });
                return;
            }
        }
    }

    /// 式の値を指しうる変数の番号（`for v in xs` の `v` なら `xs` も）。
    fn roots_of(&mut self, st: &State, e: &Expr) -> Vec<usize> {
        let mut names = super::super::flow::Names::new();
        self.reach.roots(&self.module, e, &mut names);
        let mut out: Vec<usize> = names.iter().filter_map(|n| st.find(n)).collect();
        let mut i = 0;
        while let Some(&k) = out.get(i) {
            let up = st.slots[k].decl.alias_of.iter().flat_map(|r| r.iter()).filter_map(|n| st.find(n)).filter(|j| !out.contains(j));
            out.extend(up.collect::<Vec<_>>());
            i += 1;
        }
        out
    }

    /// 代入先を評価し、宣言した型と照らして書き込む（`obj.x = v`・`xs[i] = v`）。
    pub(in crate::type_check::refine) fn write_place(&mut self, st: &mut State, target: &Expr, v: ValueId, at: Option<&Span>) {
        let shape = self.place_shape(st, target);
        match target {
            Expr::Attr { object, attr, .. } | Expr::TraitAccess { object, attr, .. } => {
                // `C.made = ..`（`static mut`）の `C` は、値として渡してはいない（open_bugs.md の #188）
                let o = self.eval_class_operand(st, object);
                // 書いた `__init__` の `self.N = ..`
                if let Some(n) = self.info(o).args.get(attr).cloned() {
                    let have = self.code_of(v);
                    let class = self.info(o).class.clone();
                    if class.as_ref().is_some_and(|c| c.iface.is_some() || !c.values.contains(attr)) {
                        let why = "a class gives it after its base, so it cannot be assigned".to_string();
                        self.report(at, ProblemKind::BadPlace { ty: text(target), why });
                        return;
                    }
                    let t = class.and_then(|c| c.values.ty(attr).and_then(|t| self.template_type(&c, t)));
                    self.check_value(st, Some(&have), Some(&n), t.as_deref(), at, &format!("`{}`", text(target)), "the value");
                    return;
                }
            }
            Expr::Subscript { object, index, .. } => {
                let o = self.eval(st, object);
                let i = self.eval(st, index);
                if let Some(fs) = self.info(o).class.as_ref().and_then(|c| c.methods.get("__setitem__")).cloned() {
                    let none = Expr::None;
                    self.call_known(st, &fs, Some(o), Some(object), &[], &[Arg::plain(index, i), Arg::plain(&none, v)], at);
                    return;
                }
                let kind = self.info(o).kind;
                // 一時値を通した書き込みは、どの宣言と照らすか分からない
                if root_name(object).is_none() || self.loose_place(st, object) {
                    if let Some(b) = self.breakable_place(st, object).filter(|b| b.breaks != Breaks::Length || matches!(index.as_ref(), Expr::Slice { .. })) {
                        self.report(at, b.problem(format!("an assignment to `{}`", text(target))));
                        return;
                    }
                }
                if matches!(index.as_ref(), Expr::Slice { .. }) || matches!(kind, Kind::Bag | Kind::Unknown) {
                    // スライスへの代入は長さを変えうる。`dict` は鍵が増えうる
                    if !matches!(kind, Kind::Bag | Kind::Unknown) && self.place_shape(st, object).as_ref().is_some_and(is_sized_list) {
                        self.report(at, ProblemKind::Resize { place: text(object), op: "slice assignment".to_string() });
                    }
                    if !matches!(index.as_ref(), Expr::Slice { .. }) {
                        if let Some(want) = &shape {
                            self.check_fits(st, v, want, at, &format!("`{}`", text(target)));
                        }
                    } else if let Some(Shape::Named { args, .. }) = self.container_shape(st, object).filter(Shape::refined) {
                        // 入れる要素の 1 つ 1 つが、宣言した要素の型に合うか
                        let whole = Shape::Named { name: "list".to_string(), args, values: None, tags: Vec::new() };
                        self.check_fits(st, v, &whole, at, &format!("`{}`", text(target)));
                    }
                    let slice = matches!(index.as_ref(), Expr::Slice { .. });
                    let more = if slice { self.common_elem(st, v) } else { Some(self.describe(st, v)) };
                    let elem = self.grown_elem(st, o, more);
                    let new = self.havoc(o, Touch::ALL);
                    if new != o && kind != Kind::Unknown {
                        self.info_mut(new).shape = Some(Rc::new(self.container_of(if slice { "list" } else { "dict" }, elem)));
                    }
                    if !slice && kind == Kind::Bag {
                        self.note_member(st, i, new, self.type_at(object));
                        self.note_grown(st, o, new);
                    }
                    self.set_at(st, object, new, Change::Own(Touch::ALL));
                    return;
                }
            }
            _ => {}
        }
        if let Some(want) = &shape {
            self.check_fits(st, v, want, at, &format!("`{}`", text(target)));
        }
        let new = self.copy_of(v);
        if let Some(s) = shape {
            self.declare_shape(new, &s);
        }
        self.terms.label(new, || text(target));
        self.set_at(st, target, new, Change::Replaced);
    }
}
