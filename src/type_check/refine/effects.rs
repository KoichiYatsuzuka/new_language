// type_check/refine/effects.rs — 書き換え: 何が書き換わるか・書き換えた後の値をどう表すか（dependent_types_plan.md の D-3）。
//
// 値は変わらないものとして番号で持つので、「書き換え」は**変数が指す値を新しい番号の値に替える**こと。`p.x[0] = 1.0` は、根の
// 変数 `p` の値を「`x` の 0 番目だけが違う写し」に替える。
//
// 同じものを 2 つの変数が指しうるのは、`mut` の仮引数どうし（`f(ys, ys)`）と、`for v in xs` の `v` だけ（Arrow は格納のたびに写す）。
// 片方の中身を書き換えたら、もう片方について分かっていたことも捨てる。

use std::rc::Rc;

use super::flow::{Flow, Names};
use super::linear::Poly;
use super::sigs::Tables;
use super::state::State;
use super::terms::{Term, ValueId};
use super::ty::Shape;
use super::value::{Info, Kind};
use crate::ast::{CallArg, Expr, FieldKind, Stmt};
use crate::expr_walk::{self, SubPart};
use crate::stmt_walk::{self, StmtPart};
use crate::type_check::registry::TypeRegistry;
use crate::type_check::TypeChecker;

/// `loop_yield` が増やす、隠れた変数（集めた値の数）。
pub(super) const YIELDS: &str = "<yield>";

/// 引数の中身を書き換える組み込みの関数（ほかの組み込みは書き換えない）。
pub(super) const MUTATING_BUILTINS: &[&str] = &["next", "setattr", "delattr", "flat_set_int"];

/// 書き換えのパスの 1 段。
#[derive(Debug, Clone)]
pub(super) enum Step {
    Field(String),
    /// 添字（整数でなければ `None`）
    Index(Option<Poly>),
}

/// 代入・書き換えの根の変数の名前（`p.x[0]` の `p`）。
pub(super) fn root_name(e: &Expr) -> Option<&str> {
    match e {
        Expr::Ident { name, .. } => Some(name),
        Expr::LocalVar(name) if name == "args" => Some("local::args"),
        Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } | Expr::Subscript { object, .. } => root_name(object),
        Expr::MustBe { expr, .. } => root_name(expr),
        _ => None,
    }
}

// ── 書き換わりうる名前（構文だけから・多めに数える） ─────────────────────────────

/// 本体が書き換えうる変数の名前を集める。
pub(super) struct Writes<'t> {
    pub(super) tables: &'t Tables,
    pub(super) reg: &'t TypeRegistry,
    pub(super) out: Names,
}

impl Writes<'_> {
    fn add(&mut self, e: &Expr) {
        if let Some(n) = root_name(e) {
            self.out.insert(n.to_string());
        }
    }

    pub(super) fn body(&mut self, body: &[Stmt]) {
        for s in body {
            self.stmt(s);
        }
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Assign { name, .. } | Stmt::CompoundAssign { name, .. } | Stmt::Freeze(name, _) => {
                self.out.insert(name.clone());
            }
            Stmt::AttrAssign { target, .. } | Stmt::AttrCompoundAssign { target, .. } => self.add(target),
            Stmt::LoopYield(..) => {
                self.out.insert(YIELDS.to_string());
            }
            _ => {}
        }
        stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.expr(e),
            StmtPart::Control(b) | StmtPart::FnBody { body: b, .. } | StmtPart::GenBody(b) | StmtPart::TypeBody(b) | StmtPart::AsyncBody(b) => {
                self.body(b)
            }
            // 束縛・名指しだけ（書き換えは上で拾った）／別のモジュール・宣言だけの本体
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) | StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
        });
        if let Stmt::For { targets, iter, .. } = s {
            self.loop_alias(targets, iter);
        }
    }

    /// `for v in xs` の `v` の中身を書き換えると、`xs` の要素も変わる。
    fn loop_alias(&mut self, targets: &[String], iter: &Expr) {
        if targets.iter().any(|t| self.out.contains(t)) {
            self.expr_roots(iter);
        }
    }

    /// `xs`・`enumerate(xs)`・`zip(xs, ys)` の根を全部足す。
    fn expr_roots(&mut self, e: &Expr) {
        self.add(e);
        if let Expr::Call { args, .. } = e {
            args.iter().for_each(|a| self.expr_roots(a.expr()));
        }
    }

    pub(super) fn expr(&mut self, e: &Expr) {
        if let Expr::Call { func, args, .. } = e {
            self.call(func, args);
        }
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => self.expr(e),
            SubPart::Body(b) => self.body(b),
            SubPart::ForTarget(_) => {}
        });
        if let Expr::ForExpr { targets, iter, .. } = e {
            self.loop_alias(targets, iter);
        }
    }

    fn call(&mut self, func: &Expr, args: &[CallArg]) {
        // 仮引数の `i` 番目が `mut` か（分からなければ `true`）
        let writes: Box<dyn Fn(usize) -> bool> = match func {
            Expr::Ident { name, .. } => {
                let q = self.reg.resolve(name);
                if let Some(fs) = self.tables.fns.get(&*q) {
                    let fs = fs.clone();
                    Box::new(move |i| fs.iter().any(|f| f.params.get(i).is_none_or(|p| p.mutable)))
                } else if self.tables.classes.contains_key(&*q) {
                    // コンストラクタは引数を写して持つ（利用者の `__init__` の `mut` の仮引数は書き換えうる）
                    let inits = self.tables.classes[&*q].methods.get("__init__").cloned().unwrap_or_default();
                    Box::new(move |i| inits.iter().any(|f| f.stores.is_none() && f.params.get(i + 1).is_none_or(|p| p.mutable)))
                } else if is_builtin(name) {
                    let w = MUTATING_BUILTINS.contains(&name.as_str());
                    Box::new(move |_| w)
                } else {
                    Box::new(|_| true)
                }
            }
            Expr::Attr { object, attr, .. } => match self.tables.method_writes.get(attr) {
                Some(w) if !self.tables.foreign => {
                    if w.receiver || TypeChecker::MUTATING_COLLECTION_METHODS.contains(&attr.as_str()) {
                        self.add(object);
                    }
                    let params = w.params.clone();
                    Box::new(move |i| params.get(i).copied().unwrap_or(false))
                }
                None if !self.tables.foreign && is_builtin_method(attr) => {
                    if TypeChecker::MUTATING_COLLECTION_METHODS.contains(&attr.as_str()) {
                        self.add(object);
                    }
                    Box::new(|_| false)
                }
                _ => {
                    self.add(object);
                    Box::new(|_| true)
                }
            },
            _ => Box::new(|_| true),
        };
        for (i, a) in args.iter().enumerate() {
            match a {
                CallArg::Positional(e) if !writes(i) => {}
                // 名前つき・展開は、どの仮引数か数えない
                CallArg::Keyword { value: e, .. } | CallArg::Positional(e) | CallArg::Spread(e) | CallArg::KwSpread(e) => self.add(e),
                CallArg::Variadic(es) => es.iter().for_each(|e| self.add(e)),
            }
        }
    }
}

fn is_builtin_method(name: &str) -> bool {
    crate::type_check::names::BUILTIN_VALUE_METHODS.iter().any(|(_, ms)| ms.contains(&name))
}

/// 組み込みの関数の名前か。
pub(super) fn is_builtin(name: &str) -> bool {
    crate::type_check::builtins::is_declared(name)
}

// ── 書き換えた後の値 ────────────────────────────────────────────────────────

impl Flow<'_> {
    /// `body` が書き換えうる変数の名前。
    pub(super) fn writes(&self, body: &[Stmt], also: Option<&Expr>) -> Names {
        let mut w = Writes { tables: self.tables, reg: self.reg, out: Names::new() };
        w.body(body);
        if let Some(e) = also {
            w.expr(e);
        }
        w.out
    }

    /// 入れ子の関数・ジェネレータ・クラス・非同期のタスクの本体が書き換えうる名前。
    pub(super) fn written_by_nested(&self, body: &[Stmt]) -> Names {
        let mut w = Writes { tables: self.tables, reg: self.reg, out: Names::new() };
        nested(body, &mut w);
        w.out
    }

    /// `names` を書き換えると変わりうる変数の番号（同じものを指しうる変数も含む）。
    pub(super) fn touched(&self, st: &State, names: &Names) -> Vec<usize> {
        let mut hit: Vec<bool> = st.slots.iter().map(|s| names.contains(&*s.decl.name)).collect();
        loop {
            let mut grew = false;
            for i in 0..hit.len() {
                if hit[i] {
                    for j in self.aliases(st, i) {
                        grew |= !std::mem::replace(&mut hit[j], true);
                    }
                }
            }
            if !grew {
                break;
            }
        }
        (0..hit.len()).filter(|i| hit[*i]).collect()
    }

    /// 変数 `i` と同じもの（かその中身）を指しうる変数。
    fn aliases(&self, st: &State, i: usize) -> Vec<usize> {
        let d = &st.slots[i].decl;
        st.slots
            .iter()
            .enumerate()
            .filter(|(j, s)| {
                *j != i
                    && ((d.shared && s.decl.shared)
                        || d.alias_of.as_ref().is_some_and(|r| r.contains(&s.decl.name))
                        || s.decl.alias_of.as_ref().is_some_and(|r| r.contains(&d.name)))
            })
            .map(|(j, _)| j)
            .collect()
    }

    /// 変数を「何が入っているか分からない」にする（型は宣言から分かる）。
    pub(super) fn forget(&mut self, st: &mut State, slots: &[usize]) {
        for &i in slots {
            let v = self.fresh_like(st.slots[i].val);
            self.apply_declared(st, i, v);
            st.slots[i].val = v;
        }
    }

    /// 宣言した型の形を、変数の新しい値に付ける。
    pub(super) fn apply_declared(&mut self, st: &State, slot: usize, v: ValueId) {
        if let Some(shape) = st.slots[slot].decl.shape.clone() {
            self.info_mut(v).shape = Some(shape);
        }
        self.terms.label(v, || st.slots[slot].decl.name.to_string());
    }

    /// `v` と同じ種類の、中身の分からない値（付け替えられた変数）。
    pub(super) fn fresh_like(&mut self, v: ValueId) -> ValueId {
        let old = self.info(v).clone();
        let new = self.new_value(Info { kind: old.kind, ..Info::default() });
        if old.int.is_some() {
            self.info_mut(new).int = Some(self.terms.poly(Term::Int(new)));
        }
        if old.len.is_some() {
            self.info_mut(new).len = Some(self.terms.poly(Term::Len(new)));
        }
        if old.cond.is_some() {
            let c = self.flag(Term::Bool(new));
            self.info_mut(new).cond = Some(c);
        }
        if let Some(c) = &old.class {
            self.instance_of(new, &c.name.clone());
        }
        new
    }

    /// 中身を書き換えられたかもしれない値。`keep_len` は、長さを変えない書き換えだけのとき。
    /// 数・文字列・`None` は書き換えられないので、そのまま。
    pub(super) fn havoc(&mut self, v: ValueId, keep_len: bool) -> ValueId {
        let old = self.info(v).clone();
        // ⚠ 数だと分かっていても、別の枝で `list` に絞り込んだ値（`Union[int, list[int]]`）なら書き換わる
        let scalar = old.is_none || old.int.is_some() || old.cond.is_some();
        if old.kind == Kind::Text || (scalar && old.kind == Kind::Unknown && old.class.is_none()) {
            return v;
        }
        let keep_len = keep_len || old.kind == Kind::Tuple;
        let new = self.unknown();
        let mut fields = std::collections::BTreeMap::new();
        if let Some(c) = &old.class {
            for (n, f) in &old.fields {
                // `let` / `const` のフィールドは中身も変わらない。値の引数（`p.N`）も変わらない
                if old.args.contains_key(n) || c.fields.get(n).is_some_and(|f| matches!(f.kind, FieldKind::Let | FieldKind::Const)) {
                    fields.insert(n.clone(), *f);
                }
            }
        }
        let shape = match keep_len {
            true => old.shape,
            false => old.shape.map(|s| Rc::new(without_len(&s))),
        };
        let label = self.terms.label_of(v).map(str::to_string);
        if let Some(l) = label {
            self.terms.label(new, || l);
        }
        let len = old.len.map(|l| if keep_len { l } else { self.terms.poly(Term::Len(new)) });
        let i = self.info_mut(new);
        (i.class, i.args, i.shape, i.fields, i.len, i.kind) = (old.class, old.args, shape, fields, len, old.kind);
        new
    }

    // ── 書き換えのパス ──────────────────────────────────────────────────────────

    /// 代入先・書き換える引数の、根の変数とそこからの段。根が見えない（大域の別名・一時値）なら `None`。
    ///
    /// ⚠ 添字の式はもう評価してある（副作用のある式を 2 度数えないように、値だけを引く）。
    fn place(&mut self, st: &mut State, e: &Expr) -> Option<(usize, Vec<Step>)> {
        match e {
            Expr::Ident { name, .. } => Some((st.find(name)?, Vec::new())),
            Expr::LocalVar(name) if name == "args" => Some((st.find("local::args")?, Vec::new())),
            Expr::Attr { object, attr, .. } | Expr::TraitAccess { object, attr, .. } => {
                let (root, mut steps) = self.place(st, object)?;
                steps.push(Step::Field(attr.clone()));
                Some((root, steps))
            }
            Expr::Subscript { object, index, .. } => {
                let (root, mut steps) = self.place(st, object)?;
                let i = self.pure_int(st, index);
                steps.push(Step::Index(i));
                Some((root, steps))
            }
            Expr::MustBe { expr, .. } => self.place(st, expr),
            _ => None,
        }
    }

    /// 名前・定数・その加減算だけの添字の値。
    fn pure_int(&mut self, st: &State, e: &Expr) -> Option<Poly> {
        match e {
            Expr::Int(k) => Some(Poly::constant(i128::from(*k))),
            Expr::Ident { name, .. } => {
                let s = &st.slots[st.find(name)?];
                if s.decl.unstable { None } else { self.info(s.val).int.clone() }
            }
            Expr::BinOp { op, left, right, .. } => {
                let (a, b) = (self.pure_int(st, left)?, self.pure_int(st, right)?);
                self.terms.arith(op, &a, &b)
            }
            _ => None,
        }
    }

    /// `e` の指す場所を値 `new` に替える。`keep_len` は、`e` の指すものの長さが変わらないとき（別名の側で長さを残せる）。
    pub(super) fn set_at(&mut self, st: &mut State, e: &Expr, new: ValueId, keep_len: bool) {
        let Some((root, steps)) = self.place(st, e) else { return };
        // 変数そのものの付け替えは、ほかの変数に影響しない（中身の書き換えだけが別名に見える）
        st.slots[root].val = self.rebuild(st.slots[root].val, &steps, new);
        // `v` は `xs` の要素なので、`v` の長さが変わっても `xs` の長さは変わらない
        let mut above = vec![root];
        let mut i = 0;
        while let Some(&k) = above.get(i) {
            let up = st.slots[k].decl.alias_of.clone();
            above.extend(up.iter().flat_map(|r| r.iter()).filter_map(|n| st.find(n)).filter(|j| !above.contains(j)).collect::<Vec<_>>());
            i += 1;
        }
        let mut seen = vec![root];
        let mut todo = self.aliases(st, root);
        while let Some(j) = todo.pop() {
            if seen.contains(&j) {
                continue;
            }
            seen.push(j);
            let v = self.havoc(st.slots[j].val, keep_len || above.contains(&j));
            st.slots[j].val = v;
            todo.extend(self.aliases(st, j));
        }
    }

    fn rebuild(&mut self, v: ValueId, steps: &[Step], new: ValueId) -> ValueId {
        let Some((step, rest)) = steps.split_first() else { return new };
        let mut info = Info { seq: None, ..self.info(v).clone() };
        match step {
            Step::Field(n) => {
                let old = self.field_of(v, n);
                let inner = match (old, rest.is_empty()) {
                    (_, true) => new,
                    (Some(old), false) => self.rebuild(old, rest, new),
                    (None, false) => self.unknown(),
                };
                info.fields.insert(n.clone(), inner);
            }
            Step::Index(i) => {
                let i = i.clone().map(|i| self.index_from_front(v, i));
                let inner = match (&i, rest.is_empty()) {
                    (_, true) => new,
                    (Some(i), false) => {
                        let old = self.elem_of(v, i);
                        self.rebuild(old, rest, new)
                    }
                    (None, false) => self.unknown(),
                };
                info.elems.clear();
                let at = i.as_ref().and_then(Poly::as_const).and_then(|k| usize::try_from(k).ok());
                info.items = match (info.items, at) {
                    (Some(items), Some(k)) if k < items.len() => {
                        let mut items = (*items).clone();
                        items[k] = inner;
                        Some(Rc::new(items))
                    }
                    _ => None,
                };
                info.elems.extend(i.map(|i| (i, inner)));
            }
        }
        let label = self.terms.label_of(v).map(str::to_string);
        let out = self.new_value(info);
        if let Some(l) = label {
            self.terms.label(out, || l);
        }
        out
    }

    /// `mut` の仮引数に渡した引数: 呼び先が中身を書き換えたかもしれない。
    pub(super) fn clobber(&mut self, st: &mut State, e: &Expr, v: ValueId, keep_len: bool) {
        if root_name(e).is_none() {
            return;
        }
        let new = self.havoc(v, keep_len);
        if new != v {
            self.set_at(st, e, new, keep_len);
        }
    }

    /// 値が外から見えるようになった（`yield xs`）: `mut` の変数なら、いつ書き換えられるか分からない。
    pub(super) fn expose(&mut self, st: &mut State, e: &Expr, v: ValueId) {
        if root_name(e).and_then(|n| st.find(n)).is_some_and(|i| st.slots[i].decl.mutable) {
            self.clobber(st, e, v, false);
        }
    }

    /// 場所の**宣言した**型の形（`p.x` のフィールドの型・`mut xs: list[int]<|3|>` の `xs`）。
    pub(super) fn place_shape(&mut self, st: &mut State, e: &Expr) -> Option<Shape> {
        match e {
            Expr::Ident { name, .. } => st.slots[st.find(name)?].decl.shape.as_deref().cloned(),
            Expr::MustBe { expr, .. } => self.place_shape(st, expr),
            Expr::Attr { object, attr, .. } => {
                let o = self.peek(st, object)?;
                let ci = self.info(o).class.clone()?;
                let ty = Rc::clone(&ci.fields.get(attr)?.ty);
                ty.has_values().then(|| self.shape_in_instance(&ty, o))
            }
            Expr::Subscript { object, .. } => match self.place_shape(st, object)? {
                Shape::Named { name, args, .. } => args.into_iter().nth(usize::from(name == "dict")),
                _ => None,
            },
            _ => None,
        }
    }

    /// 後ろから数えた定数の添字（`xs[-1]`）を、前からの添字にする。
    pub(super) fn index_from_front(&self, v: ValueId, i: Poly) -> Poly {
        match (i.as_const(), &self.info(v).len) {
            (Some(k), Some(n)) if k < 0 => n.add(&i).unwrap_or(i),
            _ => i,
        }
    }

    /// 場所の今の値（評価し直さない）。
    pub(super) fn peek(&mut self, st: &mut State, e: &Expr) -> Option<ValueId> {
        let (root, steps) = self.place(st, e)?;
        steps.into_iter().try_fold(st.slots[root].val, |v, s| match s {
            Step::Field(n) => self.field_of(v, &n),
            Step::Index(i) => {
                let i = self.index_from_front(v, i?);
                Some(self.elem_of(v, &i))
            }
        })
    }
}

/// 入れ子の本体だけを `w` に渡す。
fn nested(body: &[Stmt], w: &mut Writes) {
    fn in_expr(e: &Expr, w: &mut Writes) {
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => in_expr(e, w),
            SubPart::Body(b) => nested(b, w),
            SubPart::ForTarget(_) => {}
        });
    }
    for s in body {
        stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::FnBody { body, .. } | StmtPart::GenBody(body) | StmtPart::TypeBody(body) | StmtPart::AsyncBody(body) => w.body(body),
            StmtPart::Control(b) => nested(b, w),
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => in_expr(e, w),
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) | StmtPart::TargetName(_) | StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
        });
    }
}

/// 一番外側の長さだけを忘れた形。
fn without_len(s: &Shape) -> Shape {
    match s {
        Shape::Named { name, args, tags: _, .. } if name == "list" => {
            Shape::Named { name: name.clone(), args: args.clone(), values: None, tags: Vec::new() }
        }
        Shape::Union(ts) => Shape::Union(ts.iter().map(without_len).collect()),
        s => s.clone(),
    }
}

