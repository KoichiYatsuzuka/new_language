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
use super::reach::OUTER;
use super::state::{Open, Owner, State, VarDecl};
use super::terms::{Term, ValueId};
use super::ty::{Shape, Touch, Ty};
use super::value::{Info, Kind};
use crate::ast::{DepExpr, Expr, FieldKind};
use crate::type_check::types::InferredType;

/// `loop_yield` が増やす、隠れた変数（集めた値の数）。
pub(super) const YIELDS: &str = "<yield>";

/// 引数の中身を書き換える組み込みの関数（ほかの組み込みは書き換えない）。
pub(super) const MUTATING_BUILTINS: &[&str] = &["next", "setattr", "delattr", "flat_set_int"];

/// 場所の指すものに起きたこと。
#[derive(Debug, Clone, Copy)]
pub(super) enum Change {
    /// ほかの値に付け替えた
    Replaced,
    /// 要素を足した・外した・並べ替えた（要素の中身は変わらない）
    Own(Touch),
    /// 呼び先へ渡した（要素の中身も変わりうる）
    Passed(Touch),
}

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
        Expr::Dep(d) => match &**d {
            DepExpr::Assume { value, .. } => root_name(value),
            DepExpr::ValueArgs { .. } => None,
        },
        _ => None,
    }
}

pub(super) fn is_builtin_method(name: &str) -> bool {
    crate::type_check::names::BUILTIN_VALUE_METHODS.iter().any(|(_, ms)| ms.contains(&name))
}

/// 組み込みの関数の名前か。
pub(super) fn is_builtin(name: &str) -> bool {
    crate::type_check::builtins::is_declared(name)
}

// ── 書き換えた後の値 ────────────────────────────────────────────────────────

impl Flow<'_> {
    /// `names` を書き換えると変わりうる変数の番号（同じものを指しうる変数も含む）。
    pub(super) fn touched(&self, st: &State, names: &Names) -> Vec<usize> {
        let outer = names.contains(OUTER);
        let hits = |d: &VarDecl| {
            names.contains(&*d.name) || (outer && d.open > Open::Never) || d.via.as_ref().is_some_and(|v| v.iter().any(|n| names.contains(n)))
        };
        self.aliases(st, (0..st.slots.len()).filter(|i| hits(&st.slots[*i].decl)).collect())
    }

    /// 変数 `of` と、そのどれかと同じもの（かその中身）を指しうる変数。
    fn aliases(&self, st: &State, of: Vec<usize>) -> Vec<usize> {
        // `for v in f():` の `v` は、`f` が返した、外側のどれかの要素かもしれない
        let element = |v: &VarDecl, of: &VarDecl| {
            v.alias_of.as_ref().is_some_and(|r| r.iter().any(|n| *n == of.name || (&**n == OUTER && of.open > Open::Never)))
        };
        let meets = |a: &VarDecl, b: &VarDecl| match (&a.parts, &b.parts) {
            (Some(a), Some(b)) => !a.is_disjoint(b),
            _ => true,
        };
        let same = |a: &VarDecl, b: &VarDecl| a.owner == Owner::Shared && b.owner != Owner::Here && meets(a, b);
        let mut hit = vec![false; st.slots.len()];
        of.iter().for_each(|i| hit[*i] = true);
        // 同じものを指すことは 1 段で足りる（`a` と `b`、`b` と `c` が同じなら、`a` と `c` を直接比べている）。要素の関係はたどる
        let grow = |hit: &mut Vec<bool>, link: &dyn Fn(&VarDecl, &VarDecl) -> bool, deep: bool| {
            let mut todo: Vec<usize> = (0..hit.len()).filter(|i| hit[*i]).collect();
            while let Some(i) = todo.pop() {
                let d = &st.slots[i].decl;
                for (j, s) in st.slots.iter().enumerate() {
                    if !hit[j] && (link(d, &s.decl) || link(&s.decl, d)) {
                        hit[j] = true;
                        if deep {
                            todo.push(j);
                        }
                    }
                }
            }
        };
        grow(&mut hit, &element, true);
        grow(&mut hit, &same, false);
        grow(&mut hit, &element, true);
        (0..hit.len()).filter(|i| hit[*i]).collect()
    }

    /// 変数を「何が入っているか分からない」にする（型は宣言から分かる）。
    pub(super) fn forget(&mut self, st: &mut State, slots: &[usize]) {
        for &i in slots {
            let v = self.fresh_like(st.slots[i].val, st.slots[i].decl.ty.clone());
            self.apply_declared(st, i, v);
            st.slots[i].val = v;
        }
    }

    /// 宣言した型の形を、変数の新しい値に付ける。
    pub(super) fn apply_declared(&mut self, st: &State, slot: usize, v: ValueId) {
        if let Some(shape) = st.slots[slot].decl.shape.clone() {
            self.declare_shape(v, &shape);
        }
        if let (Some(t), false) = (&st.slots[slot].decl.ty, self.info(v).typed()) {
            self.info_mut(v).ty = Some(Rc::clone(t));
        }
        self.terms.label(v, || st.slots[slot].decl.name.to_string());
    }

    /// 値 `v` が、宣言した形 `declared` のものだと分かった。
    pub(super) fn declare_shape(&mut self, v: ValueId, declared: &Shape) {
        let shape = match self.info(v).shape.as_deref() {
            Some(s) => declared.meet(s),
            None => declared.clone(),
        };
        self.info_mut(v).shape = Some(Rc::new(shape));
    }

    /// `v` と同じ種類の、中身の分からない値（付け替えられた変数。`ty` は変数の型）。
    fn fresh_like(&mut self, v: ValueId, ty: Option<Rc<InferredType>>) -> ValueId {
        let old = self.info(v).clone();
        let ty = ty.or_else(|| Some(Rc::new(InferredType::Unresolved)).filter(|_| old.ty.is_some()));
        let new = self.new_value(Info { kind: old.kind, head: old.head, ty, ..Info::default() });
        if old.int.is_some() {
            self.info_mut(new).int = Some(self.terms.poly(Term::Int(new)));
        }
        if old.len.is_some() {
            self.info_mut(new).len = Some(self.terms.poly(Term::Len(new)));
        }
        if old.cond.is_some() && self.info(new).surely(&InferredType::Bool) {
            let c = self.flag(Term::Bool(new));
            self.info_mut(new).cond = Some(c);
        }
        if let Some(c) = &old.class {
            // 次に入る値も同じクラスだと言えるのは、変数の型がそのクラスの時だけ
            let own = self.info(new).ty.clone().and_then(|t| self.class_named(&t.to_string()));
            self.info_mut(new).wide = own.is_none_or(|d| d.name != c.name);
            self.instance_of(new, &c.name);
        }
        new
    }

    /// 中身を書き換えられたかもしれない値。数・文字列・`None` は書き換えられないので、そのまま。
    pub(super) fn havoc(&mut self, v: ValueId, how: Touch) -> ValueId {
        let old = self.info(v).clone();
        // ⚠ 数や文字列だと分かっていても、別の枝で `list` やクラスに絞り込んだ値（`Union[int, list[int]]`）なら書き換わる
        let scalar = (old.is_none || old.int.is_some() || old.cond.is_some()) && old.head.is_none() && old.class.is_none() && old.views.is_empty();
        if old.ty.as_deref().is_some_and(|t| self.is_frozen(t)) {
            return v;
        }
        if scalar || (old.kind == Kind::Text && old.ty.is_none()) {
            return v;
        }
        let new = self.unknown();
        let mut fields = std::collections::BTreeMap::new();
        if let Some(c) = &old.class {
            for (n, f) in &old.fields {
                // `let` / `const` のフィールドは中身も変わらない。値テンプレート（`p.N`）も変わらない
                if old.args.contains_key(n) || c.fields.get(n).is_some_and(|f| matches!(f.kind, FieldKind::Let | FieldKind::Const)) {
                    fields.insert(n.clone(), *f);
                }
            }
        }
        let shape = old.shape.map(|s| Rc::new(s.after(how)));
        let label = self.terms.label_of(v).map(str::to_string);
        if let Some(l) = label {
            self.terms.label(new, || l);
        }
        let resized = how.resizes() && old.kind != Kind::Tuple;
        let len = old.len.map(|l| if resized { self.terms.poly(Term::Len(new)) } else { l });
        let i = self.info_mut(new);
        (i.class, i.args, i.shape, i.fields, i.len, i.kind) = (old.class, old.args, shape, fields, len, old.kind);
        (i.ty, i.wide, i.head) = (old.ty, old.wide, old.head);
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
            Expr::Attr { object, attr, .. } if self.module_slot(st, object, attr).is_some() => Some((self.module_slot(st, object, attr)?, Vec::new())),
            Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } => {
                let (root, mut steps) = self.place(st, object)?;
                steps.push(Step::Field(self.written_field(e)));
                Some((root, steps))
            }
            Expr::Subscript { object, index, .. } => {
                let (root, mut steps) = self.place(st, object)?;
                let i = self.pure_int(st, index);
                steps.push(Step::Index(i));
                Some((root, steps))
            }
            Expr::MustBe { expr, .. } => self.place(st, expr),
            Expr::Dep(d) => match &**d {
                DepExpr::Assume { value, .. } => self.place(st, value),
                DepExpr::ValueArgs { .. } => None,
            },
            _ => None,
        }
    }

    /// 名前・定数・その加減算だけの添字の値。
    fn pure_int(&mut self, st: &State, e: &Expr) -> Option<Poly> {
        match e {
            Expr::Int(k) => Some(Poly::constant(i128::from(*k))),
            Expr::Ident { name, .. } => {
                let s = &st.slots[st.find(name)?];
                if s.decl.always { None } else { self.info(s.val).int.clone() }
            }
            Expr::BinOp { op, left, right, .. } => {
                let (a, b) = (self.pure_int(st, left)?, self.pure_int(st, right)?);
                self.terms.arith(op, &a, &b)
            }
            _ => None,
        }
    }

    /// `e` の指す場所を値 `new` に替える。`change` は、そこで起きたこと（別名の側に何を残せるか）。
    pub(super) fn set_at(&mut self, st: &mut State, e: &Expr, new: ValueId, change: Change) {
        // 呼び先は、要素の中身も書き換えうる
        let deep = matches!(change, Change::Passed(_)) && !self.type_at(e).is_some_and(super::reach::flat);
        let own = match change {
            Change::Replaced => Touch::SAME_LEN,
            Change::Own(t) | Change::Passed(t) => t,
        };
        // `e` と同じもの・`e` の中のもの・`e` を含むもののどれか分からない変数
        let other = if deep { Touch::ALL } else { own };
        let Some((root, steps)) = self.place(st, e) else {
            if root_name(e).is_none() {
                self.clobber_roots(st, e, own, other);
            }
            return;
        };
        st.slots[root].val = self.rebuild(st, st.slots[root].val, &steps, new);
        self.apply_declared(st, root, st.slots[root].val);
        // `v` は `xs` の要素なので、`v` の長さが変わっても `xs` の長さは変わらない
        let up = match change {
            Change::Replaced => own.from_above(steps.len().max(1)),
            _ => own.from_above(steps.len() + 1),
        };
        let mut above = vec![root];
        let mut i = 0;
        while let Some(&k) = above.get(i) {
            let up = st.slots[k].decl.alias_of.clone();
            above.extend(up.iter().flat_map(|r| r.iter()).filter_map(|n| st.find(n)).filter(|j| !above.contains(j)).collect::<Vec<_>>());
            i += 1;
        }
        for j in self.aliases(st, vec![root]).into_iter().filter(|j| *j != root) {
            self.touch_slot(st, j, if above.contains(&j) { up } else { other });
        }
    }

    /// 変数 `i` の指すものの中身が書き換わった。
    fn touch_slot(&mut self, st: &mut State, i: usize, how: Touch) {
        let v = self.havoc(st.slots[i].val, how);
        if v != st.slots[i].val {
            self.apply_declared(st, i, v);
            st.slots[i].val = v;
        }
    }

    fn rebuild(&mut self, st: &State, v: ValueId, steps: &[Step], new: ValueId) -> ValueId {
        let Some((step, rest)) = steps.split_first() else { return new };
        let mut info = Info { seq: None, content: None, code: None, app: None, views: Vec::new(), held: Vec::new(), ..self.info(v).clone() };
        match step {
            Step::Field(n) => {
                let n = self.field_key(v, n);
                let old = self.field_of(v, &n);
                let inner = match (old, rest.is_empty()) {
                    (_, true) => new,
                    (Some(old), false) => self.rebuild(st, old, rest, new),
                    (None, false) => self.unknown(),
                };
                // クラスの宣言は、書き込むたびに照らしている
                if let Some(ty) = info.class.as_ref().and_then(|c| c.fields.get(&n)).map(|f| Rc::clone(&f.ty)).filter(|t| t.refined()) {
                    let declared = self.shape_in_instance(&ty, v);
                    self.declare_shape(inner, &declared);
                }
                info.shape = info.shape.map(|s| Rc::new(s.after(Touch::SAME_LEN.from_above(rest.len()))));
                info.put_field(n, inner);
            }
            Step::Index(i) => {
                let i = i.clone().map(|i| self.index_from_front(v, i));
                let inner = match (&i, rest.is_empty()) {
                    (_, true) => new,
                    (Some(i), false) => {
                        let old = self.elem_of(v, i);
                        self.rebuild(st, old, rest, new)
                    }
                    // どの要素か分からない: どれも、書き換わったものかもしれない
                    (None, false) => self.altered_elem(st, v, rest, new),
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
                info.shape = self.shape_with(st, v, at, inner, info.items.as_deref());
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

    /// 容器 `v` の、どれか分からない要素の `rest` の先を `new` に替えたもの。
    fn altered_elem(&mut self, st: &State, v: ValueId, rest: &[Step], new: ValueId) -> ValueId {
        let shape = self.common_elem(st, v).filter(Shape::refined).map(Rc::new);
        let old = self.new_value(Info { shape, ..Info::default() });
        if self.info(v).kind == Kind::List {
            if let Some(t) = self.info(v).ty.as_deref().and_then(|t| super::coded::elem_type(t, None)) {
                self.typed(old, &t);
            }
        }
        self.rebuild(st, old, rest, new)
    }

    /// `mut` の仮引数に渡した引数: 呼び先が中身を書き換えたかもしれない。`kept` は、呼び先が宣言した、書き換えた後も成り立つ形。
    pub(super) fn clobber(&mut self, st: &mut State, e: &Expr, v: ValueId, how: Touch, kept: Option<&Shape>) {
        if root_name(e).is_none() {
            return self.set_at(st, e, v, Change::Passed(how));
        }
        // `let` の中身は、渡した先からも書き換えられない（ループ変数は、書き換えられる要素そのものかもしれない）
        let fixed = |d: &VarDecl| !d.mutable && d.alias_of.is_none() && d.open == Open::Never;
        if self.place(st, e).is_some_and(|(i, _)| fixed(&st.slots[i].decl)) {
            return;
        }
        let new = self.havoc(v, how);
        if new != v {
            if let Some(kept) = kept {
                self.declare_shape(new, kept);
            }
            self.set_at(st, e, new, Change::Passed(how));
        }
    }

    /// 一時値 `e` の中身を書き換えた: 指しうる変数の、どの部分かは分からない。`how` は `e` そのものの、`other` はほかの変数の。
    fn clobber_roots(&mut self, st: &mut State, e: &Expr, how: Touch, other: Touch) {
        let mut names = Names::new();
        self.reach.roots(&self.module, e, &mut names);
        for i in self.touched(st, &names) {
            let named = names.contains(&*st.slots[i].decl.name);
            self.touch_slot(st, i, if named { how } else { other });
        }
    }

    /// 引数に無いものを書き換えうる関数を呼んだ: 呼び出しで変わりうる変数（[`VarDecl::open`]）は、変わったかもしれない。
    pub(super) fn outer_call(&mut self, st: &mut State) {
        for i in self.touched(st, &Names::from([OUTER.to_string()])) {
            self.moved(st, i);
        }
    }

    /// 変数 `i` が、見えない所で書き換わったかもしれない。
    pub(super) fn moved(&mut self, st: &mut State, i: usize) {
        let old = st.slots[i].val;
        let v = if st.slots[i].decl.open == Open::Rebound { self.unknown() } else { self.havoc(old, Touch::ALL) };
        if v != old {
            self.apply_declared(st, i, v);
            st.slots[i].val = v;
        }
    }

    /// `names` の中身が書き換わった（どの部分かは分からない）。
    pub(super) fn scramble(&mut self, st: &mut State, names: &Names) {
        for i in self.touched(st, names) {
            self.touch_slot(st, i, Touch::ALL);
        }
    }

    /// 一時値 `e` を通した書き換えで崩れうる条件（[`super::ty::Ty::breakable`]）を宣言した変数。
    pub(super) fn breakable_root(&mut self, st: &State, e: &Expr) -> Option<Broken> {
        // インスタンスを通した書き換えは、クラスの宣言と照らしている
        if root_name(e).is_some() || self.type_at(e).is_some_and(|t| matches!(t, InferredType::NamedInstance(_) | InferredType::GenericInstance { .. })) {
            return None;
        }
        let mut names = Names::new();
        self.reach.roots(&self.module, e, &mut names);
        let mut names: Vec<String> = names.into_iter().collect();
        names.sort_unstable();
        let breaks = |s: &super::state::Slot| {
            let class = self.info(s.val).class.as_ref();
            s.decl.shape.as_deref().and_then(Breaks::of).or_else(|| class.and_then(|c| self.reach.class_breaks(c, &mut Vec::new())))
        };
        let hit = names.into_iter().find_map(|n| Some((breaks(&st.slots[st.find(&n)?])?, n)));
        hit.or_else(|| self.reach.breakable_result(&self.module, e)).map(|(breaks, place)| Broken { place, breaks })
    }

    /// 変数 `names` のどれかの、要素の型の中に、書き換えると崩れる条件があるか。
    pub(super) fn breaks_inside(&self, st: &State, names: &Names) -> bool {
        fn inside(s: &Shape) -> bool {
            match s {
                Shape::Any => false,
                Shape::Named { args, .. } => args.iter().any(Shape::breakable),
                Shape::Union(ts) => ts.iter().any(inside),
            }
        }
        names.iter().filter_map(|n| st.find(n)).map(|i| &st.slots[i]).any(|s| {
            let class = self.info(s.val).class.as_ref();
            s.decl.loose || s.decl.shape.as_deref().is_some_and(inside) || class.is_some_and(|c| self.reach.class_breaks(c, &mut Vec::new()).is_some())
        })
    }

    /// `e` が、どの宣言のものか分からない要素（[`VarDecl::loose`]）か、その要素か。
    pub(super) fn loose_place(&mut self, st: &mut State, e: &Expr) -> bool {
        self.place(st, e).is_some_and(|(i, steps)| st.slots[i].decl.loose && steps.iter().all(|s| matches!(s, Step::Index(_))))
    }

    /// 場所 `e` を通した書き換えで崩れうる条件を宣言した場所（変数・フィールドか、一時値の元の変数）。
    pub(super) fn breakable_place(&mut self, st: &mut State, e: &Expr) -> Option<Broken> {
        if root_name(e).is_none() {
            return self.breakable_root(st, e);
        }
        if self.loose_place(st, e) {
            return Some(Broken { place: crate::dep_syntax::shown(e), breaks: Breaks::Both });
        }
        let breaks = Breaks::of(&self.place_shape(st, e)?)?;
        Some(Broken { place: crate::dep_syntax::shown(e), breaks })
    }

    /// 取り込んだモジュールの変数 `object.attr` の番号（[`Flow::declare_outside`] が宣言している）。
    pub(super) fn module_slot(&self, st: &State, object: &Expr, attr: &str) -> Option<usize> {
        st.find(&self.module_member(object, attr)?)
    }

    /// `object.attr` がモジュールのメンバー（`m.x`・`import a.b` した `a.b.x`）なら、その修飾名。
    pub(super) fn module_member(&self, object: &Expr, attr: &str) -> Option<String> {
        self.names_module(object).then(|| self.member_at(&super::eval::dotted(object)?, attr)).flatten()
    }

    /// [`Self::module_member`] の、式の代わりに名前 `path`（`a.b`）で引くもの。
    pub(super) fn member_at(&self, path: &str, attr: &str) -> Option<String> {
        let scopes = &self.reg.scopes;
        scopes.module_member(path, attr).or_else(|| {
            let (root, rest) = path.split_once('.')?;
            let m = format!("{}.{rest}", scopes.module_of_alias(root)?);
            scopes.is_module(&m).then(|| format!("{m}.{attr}"))
        })
    }

    /// 式がモジュールを指すか（同じ名前の変数に隠されていないか）。
    pub(super) fn names_module(&self, e: &Expr) -> bool {
        matches!(self.type_at(e), None | Some(InferredType::Unresolved | InferredType::Namespace(..)))
    }

    /// 場所の**宣言した**型の形（`p.x` のフィールドの型・`mut xs: list[int]<|3|>` の `xs`）。
    pub(super) fn place_shape(&mut self, st: &mut State, e: &Expr) -> Option<Shape> {
        match e {
            Expr::Ident { name, .. } => st.slots[st.find(name)?].decl.shape.as_deref().cloned(),
            Expr::MustBe { expr, .. } => self.place_shape(st, expr),
            Expr::Dep(d) => match &**d {
                DepExpr::Assume { value, .. } => self.place_shape(st, value),
                DepExpr::ValueArgs { .. } => None,
            },
            Expr::Attr { object, attr, .. } | Expr::TraitAccess { object, attr, .. } => {
                // `m.X`（モジュールの変数）
                if let Some(q) = self.module_member(object, attr) {
                    return self.global_shape(&q);
                }
                let written = self.written_field(e);
                let o = self.owner(st, object, &written)?;
                let ci = self.info(o).class.clone()?;
                let ty = Rc::clone(&ci.fields.get(&written)?.ty);
                ty.refined().then(|| self.shape_in_instance(&ty, o))
            }
            Expr::Subscript { object, index, .. } => match self.container_shape(st, object)? {
                Shape::Named { name, args, .. } if name == "tuple" => {
                    let k = self.pure_int(st, index)?.as_const()?;
                    let k = if k < 0 { k + args.len() as i128 } else { k };
                    args.into_iter().nth(usize::try_from(k).ok()?)
                }
                Shape::Named { name, args, .. } => args.into_iter().nth(usize::from(name == "dict")),
                _ => None,
            },
            _ => None,
        }
    }

    /// 容器の場所の、宣言した型の形。`Union` なら、絞り込んだ後の型のもの（`if a is list:` の中の `a`）。
    pub(super) fn container_shape(&mut self, st: &mut State, e: &Expr) -> Option<Shape> {
        let Shape::Union(ts) = self.place_shape(st, e)? else { return self.place_shape(st, e) };
        let now = self.type_at(e).map(InferredType::to_string).unwrap_or_default();
        let head = now.split('[').next().unwrap_or_default();
        let named = |t: &&Shape| matches!(t, Shape::Named { name, .. } if name == head);
        let container = |t: &&Shape| matches!(t, Shape::Named { name, .. } if matches!(name.as_str(), "list" | "dict" | "tuple"));
        let hit = ts.iter().filter(named).max_by_key(|t| t.refined());
        hit.or_else(|| ts.iter().filter(container).max_by_key(|t| t.refined())).cloned()
    }

    /// フィールド `attr` を持つ `e` の値。変数から辿れない式（`p.inner().x`）は、同じクラスの知らない値とみなす（値テンプレートは記号の
    /// ままなので、宣言した長さは示せない）。型検査が型を決められなかった式は、`<| |>` のある `attr` を持つクラスのどれかとみなす。
    fn owner(&mut self, st: &mut State, e: &Expr, attr: &str) -> Option<ValueId> {
        let known = self.peek(st, e);
        if let Some(v) = known.filter(|v| self.info(*v).class.is_some()) {
            return Some(v);
        }
        // `if v is not None:` の中の `v` は、ここで初めてクラスが分かる
        let v = known.unwrap_or_else(|| {
            let v = self.unknown();
            self.terms.label(v, || crate::dep_syntax::shown(e));
            v
        });
        match self.type_at(e) {
            Some(InferredType::Unresolved) | None => {
                let sized = |c: &&Rc<super::sigs::ClassInfo>| c.fields.get(attr).is_some_and(|f| f.ty.refined());
                let class = self.tables.classes.values().filter(sized).map(|c| c.name.to_string()).min()?;
                self.instance_of(v, &class);
            }
            Some(t) => self.typed(v, t),
        }
        Some(v)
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

/// 書き換えで崩れうる条件の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Breaks {
    /// 宣言したリストの長さ
    Length,
    /// 要素の値テンプレート・タグ
    Elements,
    /// 両方（`list[C<|3|>]<|N|>`）
    Both,
}

impl Breaks {
    pub(super) fn of_ty(t: &Ty) -> Option<Breaks> {
        fn inside(t: &Ty) -> bool {
            match t {
                Ty::Named { args, .. } => args.iter().any(Ty::refined),
                Ty::Tagged(t, _) => inside(t),
                Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().any(inside),
                Ty::Plain(_) => false,
            }
        }
        let inside = inside(t);
        t.breakable().then(|| Breaks::new(super::calls::sized_list(t), inside))
    }

    pub(super) fn of(s: &Shape) -> Option<Breaks> {
        let any = |s: &Shape| matches!(s, Shape::Named { args, .. } if args.iter().any(Shape::refined));
        let inside = any(s) || matches!(s, Shape::Union(ts) if ts.iter().any(any));
        s.breakable().then(|| Breaks::new(super::flow::is_sized_list(s), inside))
    }

    fn new(length: bool, elements: bool) -> Breaks {
        match (length, elements) {
            (true, true) => Breaks::Both,
            (true, false) => Breaks::Length,
            (false, _) => Breaks::Elements,
        }
    }
}

/// 書き換えで崩れうる条件を宣言した場所。
pub(super) struct Broken {
    pub(super) place: String,
    pub(super) breaks: Breaks,
}

impl Broken {
    /// 操作 `op` で崩れうる、というエラー。
    pub(super) fn problem(self, op: String) -> super::flow::ProblemKind {
        use super::flow::ProblemKind as P;
        match self.breaks {
            Breaks::Length => P::Resize { place: self.place, op },
            Breaks::Elements | Breaks::Both => {
                let what = format!("`{}` must keep the declared value arguments and tags of its elements", self.place);
                P::Unproven { what, got: format!("{op} may put other elements in it") }
            }
        }
    }
}

