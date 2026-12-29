// type_check/refine/value.rs — 値ごとに分かっていること（整数の式・長さ・条件・値テンプレート・フィールド・要素）。値の番号は `coded.rs`。
//
// 値は**変わらないもの**として番号（[`ValueId`]）で持つ。`mut` の変数の中身を書き換えると、変数は「書き換えた後の値」の新しい番号を
// 指す。型が何かは、使っている場所の注釈（型検査の結果）から分かった時点で足す（[`Flow::typed`]）。

use std::collections::BTreeMap;
use std::rc::Rc;

use super::codes::Lit;
use super::coded::elem_type;
use super::flow::{Env, Flow};
use super::linear::{Cond, Poly};
use super::sigs::{field_name, trait_key, ClassInfo, Derived, Iface};
use super::state::State;
use super::terms::{Term, ValueId};
use super::ty::Shape;
use crate::ast::{BinOp, Expr, FieldKind};
use crate::type_check::types::InferredType;

/// 回す値の、取り出し方。
#[derive(Debug, Clone)]
pub(super) enum Seq {
    /// `range(start, stop, step)`（`step` は 0 でない定数）
    Range { start: Poly, stop: Poly, step: i128 },
    /// `enumerate(inner, start)`
    Enumerate { inner: ValueId, start: Poly },
    Zip(Vec<ValueId>),
    /// `d.keys()`
    Keys(ValueId),
    /// `d.items()`
    Items(ValueId),
}

/// 長さを持つ値の種類。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Kind {
    /// 長さを持たない・分からない
    #[default]
    Unknown,
    List,
    Tuple,
    /// `str` / `bytes`（書き換えられない）
    Text,
    /// `set` / `dict`（添字で順に引けない）
    Bag,
}

/// 型検査が式に付けた型。`if s is list:` で絞り込んだ `s` の型は、`list` という名前の型になっているので、組み込みの型に直す。
pub(super) fn recorded(t: &InferredType) -> &InferredType {
    use InferredType as T;
    match t {
        T::NamedInstance(n) => match n.as_str() {
            "list" => &T::List,
            "dict" => &T::Dict,
            "set" => &T::Set,
            "frozenset" => &T::FrozenSet,
            "tuple" => &T::TupleAny,
            _ => t,
        },
        t => t,
    }
}

/// 長さを持つ組み込みの型の種類。`mut` の Python のオブジェクトの長さは、いつ変わるか分からないので数えない。
pub(super) fn kind_of(t: &InferredType) -> Kind {
    kind_named(container_of(t))
}

fn kind_named(container: Option<&str>) -> Kind {
    match container {
        Some("list") => Kind::List,
        Some("tuple") => Kind::Tuple,
        Some("str" | "bytes") => Kind::Text,
        Some(_) => Kind::Bag,
        None => Kind::Unknown,
    }
}

/// 要素を持つ、組み込みの型の名前か。
fn is_builtin(name: &str) -> bool {
    matches!(name, "list" | "tuple" | "set" | "frozenset" | "dict")
}

/// 長さを持つ組み込みの型の名前。
fn container_of(t: &InferredType) -> Option<&'static str> {
    use InferredType as T;
    Some(match t {
        T::List | T::ListOf(_) => "list",
        T::Tuple(_) | T::TupleAny => "tuple",
        T::Str => "str",
        T::Bytes => "bytes",
        T::Set | T::SetOf(_) => "set",
        T::FrozenSet | T::FrozenSetOf(_) => "frozenset",
        T::Dict | T::DictOf(..) => "dict",
        _ => return None,
    })
}

#[derive(Debug, Clone, Default)]
pub(super) struct Info {
    pub(super) int: Option<Poly>,
    pub(super) len: Option<Poly>,
    pub(super) cond: Option<Cond>,
    /// 値の番号（[`Flow::code_of`]）。求めたら変えない
    pub(super) code: Option<Poly>,
    /// 作った時・宣言で分かっている型（使う所で絞り込んだ型は入れない）。分からないと分かっているなら `Unresolved`
    pub(super) ty: Option<Rc<InferredType>>,
    /// 2 つの値の演算の結果なら、その演算（番号はここから作る）
    pub(super) app: Option<(BinOp, ValueId, ValueId)>,
    pub(super) class: Option<Rc<ClassInfo>>,
    /// クラスの値テンプレート（`q.N`）
    pub(super) args: BTreeMap<String, Poly>,
    /// 宣言から分かっている型の形
    pub(super) shape: Option<Rc<Shape>>,
    /// リテラルの要素（タプル・リスト）
    pub(super) items: Option<Rc<Vec<ValueId>>>,
    pub(super) seq: Option<Seq>,
    /// 読んだフィールド（鍵は [`Flow::field_key`]）
    pub(super) fields: BTreeMap<String, ValueId>,
    /// クラスの決まらない型（`Union`・trait・`Any` …）の値。`class` は、読む所の型（trait・protocol か、絞り込んだクラス）のもの
    /// （[`Flow::view_as`]）
    pub(super) wide: bool,
    /// `wide` の値を、ほかの枝で別のクラスのものとして見た時に分かったこと
    pub(super) views: Vec<View>,
    /// 読んだ要素（添字ごと）
    pub(super) elems: Vec<(Poly, ValueId)>,
    pub(super) kind: Kind,
    /// `len` と `elems` が、どの組み込みの型の値として見た時のものか（[`Flow::container_as`]）。`None` は、どれか分からないまま
    pub(super) head: Option<&'static str>,
    /// ほかの枝で、別の組み込みの型の値として見た時の `len` と `elems`
    pub(super) held: Vec<Held>,
    /// `None` のリテラル
    pub(super) is_none: bool,
    /// 型検査が型を決められなかった式の値（[`Flow::check_untyped`]）
    pub(super) untyped: bool,
    /// 型は分かっていて、ここで追うもの（整数・長さ・クラス）ではない
    pub(super) other: bool,
    /// 中身が同じ（写しなどの）元の値。タグは中身の性質なので、元の値に付けて共有する
    pub(super) content: Option<ValueId>,
    /// 作った所のループの深さ（外側のループから見て、回るたびに変わる値かを見分ける）
    pub(super) depth: u32,
}

/// 替える前の、値の見え方（[`Flow::aside`]）。
pub(super) enum Seen {
    Class(Option<Rc<ClassInfo>>),
    Container(Option<&'static str>, Kind),
}

/// 絞り込んだクラスと、そのクラスのものとして読んだメンバー（[`Info`] の同じ名前のもの）。
#[derive(Debug, Clone)]
pub(super) struct View {
    pub(super) class: Rc<ClassInfo>,
    args: BTreeMap<String, Poly>,
    fields: BTreeMap<String, ValueId>,
}

/// 組み込みの型 `head` の値として見た時に分かったこと（[`Info`] の同じ名前のもの）。
#[derive(Debug, Clone)]
pub(super) struct Held {
    head: Option<&'static str>,
    len: Option<Poly>,
    elems: Vec<(Poly, ValueId)>,
}

impl Info {
    /// フィールド `key` に値を入れる。同じ名前を別の書き方で覚えたものは、同じフィールドかもしれないので捨てる。
    pub(super) fn put_field(&mut self, key: String, v: ValueId) {
        let declared = |k: &str| self.class.as_ref().is_some_and(|c| c.fields.declares(k));
        let apart = declared(&key);
        self.fields.retain(|k, _| field_name(k) != field_name(&key) || (apart && declared(k)));
        self.fields.insert(key, v);
    }
}

impl Flow<'_> {
    pub(super) fn info(&self, v: ValueId) -> &Info {
        &self.vals[v as usize]
    }

    pub(super) fn info_mut(&mut self, v: ValueId) -> &mut Info {
        &mut self.vals[v as usize]
    }

    pub(super) fn new_value(&mut self, mut info: Info) -> ValueId {
        info.depth = self.depth;
        self.push_value(info)
    }

    fn push_value(&mut self, info: Info) -> ValueId {
        let id = self.vals.len() as ValueId;
        self.vals.push(info);
        id
    }

    /// 何も分からない値。
    pub(super) fn unknown(&mut self) -> ValueId {
        self.new_value(Info::default())
    }

    pub(super) fn int_value(&mut self, p: Option<Poly>) -> ValueId {
        let v = self.new_value(Info { int: p.clone(), ..Info::default() });
        if p.is_none() {
            self.info_mut(v).int = Some(Poly::default());
            let atom = self.terms.poly(Term::Int(v));
            self.info_mut(v).int = Some(atom);
        }
        v
    }

    pub(super) fn bool_value(&mut self, c: Cond) -> ValueId {
        self.new_value(Info { cond: Some(c), ..Info::default() })
    }

    /// 真偽の分からない条件（同じ値を 2 回見れば同じ答えになる）。
    pub(super) fn opaque_bool(&mut self) -> ValueId {
        let v = self.unknown();
        self.info_mut(v).cond = Some(self.flag(Term::Bool(v)));
        v
    }

    /// 0 か 1 の記号が 1 である、という条件。
    pub(super) fn flag(&mut self, t: Term) -> Cond {
        let a = self.terms.poly(t);
        Cond::eq(&a, &Poly::constant(1))
    }

    /// 長さ `len` の容器。
    pub(super) fn sized_value(&mut self, kind: Kind, len: Option<Poly>) -> ValueId {
        let v = self.new_value(Info { kind, len: len.clone(), ..Info::default() });
        if len.is_none() {
            let atom = self.terms.poly(Term::Len(v));
            self.info_mut(v).len = Some(atom);
        }
        v
    }

    /// 値 `v` の型が `t` だと分かったので、その型の値が持つものを足す（もうあるものは変えない）。
    ///
    /// 型は使っている場所の注釈から来るので、`if x is not None:` の中の `x` のように、絞り込んだ後の型も同じ値に足される。
    pub(super) fn typed(&mut self, v: ValueId, t: &InferredType) {
        let instance = matches!(t, InferredType::NamedInstance(_) | InferredType::GenericInstance { .. } | InferredType::Protocol(..));
        if self.info(v).wide && !instance {
            self.view_as(v, None);
        }
        let container = container_of(t);
        let items = if let InferredType::Tuple(items) = t { Some(items.len()) } else { None };
        self.container_as(v, container, items);
        match t {
            InferredType::Int | InferredType::UInt if self.info(v).int.is_none() => {
                let p = self.int_symbol(v, *t == InferredType::UInt);
                self.info_mut(v).int = Some(p);
            }
            InferredType::Bool if self.info(v).cond.is_none() => {
                let i = self.info(v);
                let c = match i.code.is_none() && i.content.is_none() && i.surely(t) {
                    true => self.flag(Term::Bool(v)),
                    // ほかの型でもありうる値: 番号が `True` のものか
                    false => {
                        let p = self.code_of(v);
                        self.terms.truth(&p)
                    }
                };
                self.info_mut(v).cond = Some(c);
            }
            _ if container.is_some() => {}
            _ if instance && (self.info(v).class.is_none() || self.info(v).wide) => {
                // ⚠ 今の見え方が、この trait を実装するクラスでも替える（別の枝で絞り込んだものかもしれない）
                let ci = self.info_of(t);
                self.view_as(v, ci.as_ref());
                self.fill_args(v);
                // 表に無いクラス・組み込みの protocol・`new_type`
                self.info_mut(v).other = self.info(v).class.is_none() && !matches!(t, InferredType::Protocol(..));
                self.name_head(v, t);
            }
            InferredType::Union(ts) if self.info(v).shape.is_none() => {
                let shape = ts.iter().map(|t| self.shape_of_type(t)).collect::<Option<Vec<_>>>();
                self.info_mut(v).shape = shape.map(|s| Rc::new(Shape::Union(s)));
                self.view_as(v, None);
            }
            // クラスの決まっている値を、protocol の型で読んだ
            InferredType::Protocol(..) => {}
            InferredType::Any | InferredType::Unresolved | InferredType::Union(_) | InferredType::Intersection(_) => {
                self.view_as(v, None);
            }
            t => {
                self.info_mut(v).other = true;
                self.name_head(v, t);
            }
        }
    }

    /// 値 `v` を、組み込みの型 `name` の値として見る。`None` は、どれか分からない値として見る。`items`: タプルの型の要素の数。
    ///
    /// `Union[list[int]<|3|>, dict[str, int]]` の値は、絞り込んだ枝ごとに替わる（[`Self::view_as`] と同じ）。宣言した長さと要素の形は、
    /// 別の型の値として見た時には使わない。
    pub(super) fn container_as(&mut self, v: ValueId, name: Option<&'static str>, items: Option<usize>) {
        let kind = kind_named(name);
        let i = self.info(v);
        if i.head != name || i.kind != kind {
            match self.own_container(v) {
                Some(own) if name != Some(own) => return,
                None if i.head != name && (i.head == Some("tuple") || self.differs_by_type(v)) => {
                    self.swapped.push((v, Seen::Container(i.head, i.kind)));
                    self.swap_held(v, name);
                }
                _ => {}
            }
            let i = self.info_mut(v);
            (i.head, i.kind) = (name, kind);
        }
        if name.is_some() && self.info(v).len.is_none() {
            match items {
                Some(n) => self.info_mut(v).len = Some(Poly::constant(n as i128)),
                None => self.need_len(v),
            }
        }
    }

    /// 長さと要素を、組み込みの型 `name` の値として見た時のものに替える。
    fn swap_held(&mut self, v: ValueId, name: Option<&'static str>) {
        let i = self.info_mut(v);
        let old = Held { head: i.head, len: i.len.take(), elems: std::mem::take(&mut i.elems) };
        if let Some(k) = i.held.iter().position(|h| h.head == name) {
            let h = i.held.swap_remove(k);
            (i.len, i.elems) = (h.len, h.elems);
        }
        i.held.push(old);
    }

    /// 長さか要素の形が、どの組み込みの型の値かで違うか。
    pub(super) fn differs_by_type(&self, v: ValueId) -> bool {
        let i = self.info(v);
        let differs = match i.shape.as_deref() {
            Some(Shape::Union(ts)) => ts.iter().any(|t| matches!(t, Shape::Named { name, .. } if name == "tuple" || (is_builtin(name) && t.refined()))),
            Some(_) => false,
            None => i.head.is_some() || i.kind == Kind::Unknown,
        };
        differs && self.own_container(v).is_none()
    }

    /// `list` / `str` … のどれかの値か（どれかは分からない）。
    pub(super) fn is_container_union(&self, v: ValueId) -> bool {
        let sized = |t: &Shape| matches!(t, Shape::Named { name, .. } if is_builtin(name) || matches!(name.as_str(), "str" | "bytes"));
        matches!(self.info(v).shape.as_deref(), Some(Shape::Union(ts)) if ts.iter().all(sized))
    }

    /// 値 `v` の長さの記号。型によって長さの違う値なら、見ている型ごとに別の記号にする（別の型の値として見た時の長さには、その型だけで
    /// 成り立つ事実が付いているかもしれない）。
    pub(super) fn own_len(&self, v: ValueId) -> Term {
        match self.info(v).head {
            Some(name) if self.differs_by_type(v) => Term::LenAs(v, name),
            _ => Term::Len(v),
        }
    }

    /// 作った時か宣言で決まっている、組み込みの型の名前。
    fn own_container(&self, v: ValueId) -> Option<&'static str> {
        self.type_of_value(v).and_then(|t| container_of(&t))
    }

    /// 追わない型の値の、型の名前を覚える。
    fn name_head(&mut self, v: ValueId, t: &InferredType) {
        if self.info(v).other && self.info(v).shape.is_none() {
            self.info_mut(v).shape = self.shape_of_type(t).map(Rc::new);
        }
    }

    /// 型検査の型の形（値テンプレートは分からない）。何の値か決まらない型は `None`。
    fn shape_of_type(&self, t: &InferredType) -> Option<Shape> {
        let named = |name: String, args: Vec<Shape>| Some(Shape::Named { name, args, values: None, tags: Vec::new() });
        match t {
            InferredType::Any | InferredType::Unresolved | InferredType::Protocol(..) => None,
            InferredType::NamedInstance(_) | InferredType::GenericInstance { .. } => {
                let name = t.to_string();
                let class = self.info_named(&name).map(|c| c.name.to_string());
                named(class.unwrap_or(name), Vec::new())
            }
            InferredType::List => named("list".to_string(), Vec::new()),
            InferredType::ListOf(e) => named("list".to_string(), vec![self.shape_of_type(e).unwrap_or(Shape::Any)]),
            InferredType::Tuple(ts) => named("tuple".to_string(), ts.iter().map(|t| self.shape_of_type(t).unwrap_or(Shape::Any)).collect()),
            InferredType::DictOf(k, e) => {
                named("dict".to_string(), [k, e].iter().map(|t| self.shape_of_type(t).unwrap_or(Shape::Any)).collect())
            }
            // 頭の名前だけ
            t => {
                let written = t.to_string();
                let head = written.split(['[', '-', '{']).next().unwrap_or_default();
                named(head.to_string(), Vec::new())
            }
        }
    }

    /// 値の型の頭（`list`・クラスの名前 …）でありうるもの。分からなければ `None`。
    fn heads(&self, v: ValueId) -> Option<Vec<Shape>> {
        let i = self.info(v);
        let named = |n: &str| Shape::Named { name: n.to_string(), args: Vec::new(), values: None, tags: Vec::new() };
        match i.shape.as_deref() {
            // 広い型の変数に入れても、作った値の型は分かっている
            Some(Shape::Union(ts)) => {
                let made = i.class.as_ref().filter(|_| !i.wide).map(|c| &*c.name).or_else(|| self.own_container(v)).or(i.is_none.then_some("None"));
                return Some(made.map_or_else(|| ts.clone(), |n| vec![named(n)]));
            }
            Some(s @ Shape::Named { .. }) => return Some(vec![s.clone()]),
            _ => {}
        }
        let names: &[&str] = match (&i.class, i.kind) {
            (Some(c), _) => &[&c.name],
            (_, Kind::List) => &["list"],
            (_, Kind::Tuple) => &["tuple"],
            (_, Kind::Text) => &["str", "bytes"],
            (_, Kind::Bag) => &["set", "frozenset", "dict"],
            _ if i.is_none => &["None"],
            _ if i.int.is_some() => &["int"],
            _ if i.cond.is_some() => &["bool"],
            _ => return None,
        };
        Some(names.iter().copied().map(named).collect())
    }

    /// 値 `v` の型が、形 `t` でありうるか。
    pub(super) fn may_be(&self, v: ValueId, t: &Shape) -> bool {
        self.heads(v).is_none_or(|hs| hs.iter().any(|h| self.may_fit(h, t)))
    }

    /// 形 `have` の値が、形 `want` の所に入りうるか（頭の名前だけで見る。型が合うかは型検査が見ている）。
    pub(super) fn may_fit(&self, have: &Shape, want: &Shape) -> bool {
        const BUILTIN: &[&str] =
            &["bool", "str", "bytes", "None", "list", "dict", "set", "frozenset", "tuple", "fixed_list", "list_like", "function", "type", "py_list", "py_dict", "py_set"];
        const NUMBERS: &[&str] = &["int", "uint", "float", "complex"];
        let (h, w) = match (have, want) {
            (Shape::Union(ts), w) => return ts.iter().any(|t| self.may_fit(t, w)),
            (h, Shape::Union(ts)) => return ts.iter().any(|t| self.may_fit(h, t)),
            (Shape::Named { name: h, .. }, Shape::Named { name: w, .. }) => (h.as_str(), w.as_str()),
            _ => return true,
        };
        // `new_type` の値は、元の型の所にも入る
        if let Some(o) = self.reg.new_type_original(h).filter(|_| h != w) {
            return self.may_fit(&Shape::Named { name: o.to_string(), args: Vec::new(), values: None, tags: Vec::new() }, want);
        }
        let class = |n: &str| self.tables.classes.contains_key(n);
        let number = |n: &str| NUMBERS.contains(&n);
        match (h, w) {
            _ if h == w || (number(h) && number(w)) => true,
            // クラスの値は、実装する trait の所にだけ入る
            _ if class(h) && self.tables.iface(w).is_some_and(|t| t.iface == Some(Iface::Trait)) => self.tables.classes[h].is_a(w),
            _ if number(h) || BUILTIN.contains(&h) || class(h) => !(number(w) || BUILTIN.contains(&w) || class(w)),
            // trait の値はクラスのインスタンスでありうるが、組み込みの値ではない
            _ if self.reg.is_known_trait(h) => !(number(w) || BUILTIN.contains(&w)),
            _ if self.reg.enum_members(h).is_some() => false,
            _ => true,
        }
    }

    /// 長さを持つ値として扱う（宣言した長さがあればそれ、無ければ記号）。
    pub(super) fn need_len(&mut self, v: ValueId) {
        if self.info(v).len.is_some() {
            return;
        }
        let own = self.own_len(v);
        let p = self.declared_len(v).unwrap_or_else(|| self.terms.poly(own));
        self.info_mut(v).len = Some(p);
    }

    /// 宣言した長さ。
    fn declared_len(&self, v: ValueId) -> Option<Poly> {
        self.shape_member(v, |s| match s {
            Shape::Named { name, values: Some(vs), .. } if name == "list" => vs.first().cloned().flatten(),
            _ => None,
        })
    }

    /// クラス `ci` の `i` 番目の値テンプレートの、宣言した値。
    fn declared_arg(&self, v: ValueId, ci: &ClassInfo, i: usize) -> Option<Poly> {
        self.shape_member(v, |s| match s {
            Shape::Named { name, values: Some(vs), .. } if **name == *ci.name => vs.get(i).cloned().flatten(),
            _ => None,
        })
    }

    /// 読んだ所の宣言の形 `declared` を付け、記号のままの長さと値テンプレートを、宣言した値にする。
    ///
    /// ⚠ 変数の新しい値（[`Self::declare_shape`] だけ）では、宣言した値にしない: 長さを書いた `mut` の仮引数も、呼んだ関数が別の名前で
    /// 書き換えるかもしれない（gate の `resize_error.ar`）。
    fn declare_read(&mut self, v: ValueId, declared: &Shape) {
        self.declare_shape(v, declared);
        if self.info(v).len.is_some() && self.info(v).len == self.terms.known(&self.own_len(v)) {
            if let Some(n) = self.declared_len(v) {
                self.info_mut(v).len = Some(n);
            }
        }
        let Some(ci) = self.info(v).class.clone() else { return };
        let mut changed = false;
        for (i, n) in ci.values.iter().enumerate() {
            let Some(p) = self.declared_arg(v, &ci, i) else { continue };
            let own = self.own_arg(v, &ci, n);
            if self.info(v).args.get(n) == Some(&own) {
                self.put_arg(v, n, p);
                changed = true;
            }
        }
        if changed {
            self.derive_args(v);
        }
    }

    /// 値テンプレート `n` の値を `p` にする。それから計算したもの（読んだ値・trait の値テンプレート）は捨てる。
    pub(super) fn put_arg(&mut self, v: ValueId, n: &str, p: Poly) {
        let derived: Vec<String> = match &self.info(v).class {
            Some(c) => c.derived.iter().map(|d| d.name.clone()).filter(|d| !c.values.contains(d)).collect(),
            None => Vec::new(),
        };
        let i = self.info_mut(v);
        i.fields.remove(n);
        for d in &derived {
            i.fields.remove(d);
            i.args.remove(d);
        }
        i.args.insert(n.to_string(), p);
    }

    /// 宣言の形のうち `pick` に合うもの（`Union` は中の、今見ている組み込みの型のものを探す）。
    fn shape_member<T>(&self, v: ValueId, pick: impl Fn(&Shape) -> Option<T>) -> Option<T> {
        fn go<T>(s: &Shape, inside: bool, head: Option<&str>, pick: &dyn Fn(&Shape) -> Option<T>) -> Option<T> {
            match s {
                Shape::Union(ts) => ts.iter().find_map(|t| go(t, true, head, pick)),
                Shape::Named { name, .. } if inside && is_builtin(name) && head != Some(name) => None,
                s => pick(s),
            }
        }
        let i = self.info(v);
        go(i.shape.as_deref()?, false, i.head, &pick)
    }

    /// 値 `v` を、クラス（か trait・protocol）`class` のものとして見る。`None` は、クラスの決まらない型の値として見る。
    ///
    /// 作った時か宣言でクラスが決まっている値は、広い型で読んでも（`let s: Store = Ints(..)`）そのクラスのまま。決まっていない値は、
    /// 絞り込んだ枝ごとに見え方が替わる（`if x is A:` の中で分かったことを、`x` が `B` の枝で使わない）。
    pub(super) fn view_as(&mut self, v: ValueId, class: Option<&Rc<ClassInfo>>) {
        let i = self.info_mut(v);
        if i.class.is_some() && !i.wide {
            return;
        }
        i.wide |= class.is_none_or(|c| c.iface.is_some());
        if i.class.as_ref().map(|c| &c.name) == class.map(|c| &c.name) {
            return;
        }
        let old = i.class.clone();
        self.swapped.push((v, Seen::Class(old)));
        self.swap_view(v, class);
    }

    /// `eval` の間だけ、値の見え方を替える。
    ///
    /// 見え方は、読む所の型で決まる。`if x is A:` の中の `x` は `A` のものに見えるので、枝を出たら元へ戻す（戻さないと、`x` を読まずに
    /// 使う所——枝の合流・ループの頭・`x` を入れたタプル——が、`A` と分からない `x` のものとして使ってしまう）。
    pub(super) fn aside<R>(&mut self, eval: impl FnOnce(&mut Self) -> R) -> R {
        let (mark, made) = (self.swapped.len(), self.vals.len());
        let out = eval(self);
        while self.swapped.len() > mark {
            let Some((v, seen)) = self.swapped.pop() else { break };
            // この間に作った値は、作った所で決まった見え方のまま
            match seen {
                Seen::Class(None) if v as usize >= made => {}
                Seen::Class(class) => self.swap_view(v, class.as_ref()),
                Seen::Container(None, _) if v as usize >= made => {}
                Seen::Container(head, kind) => {
                    self.swap_held(v, head);
                    let i = self.info_mut(v);
                    (i.head, i.kind) = (head, kind);
                }
            }
        }
        out
    }

    fn swap_view(&mut self, v: ValueId, class: Option<&Rc<ClassInfo>>) {
        let i = self.info_mut(v);
        if let Some(class) = i.class.take() {
            let (args, fields) = (std::mem::take(&mut i.args), std::mem::take(&mut i.fields));
            i.views.push(View { class, args, fields });
        }
        let Some(class) = class else { return };
        match i.views.iter().position(|w| w.class.name == class.name) {
            Some(k) => {
                let w = i.views.swap_remove(k);
                (i.class, i.args, i.fields) = (Some(w.class), w.args, w.fields);
            }
            None => i.class = Some(Rc::clone(class)),
        }
    }

    /// クラスか trait・protocol `name` の値として扱う（[`Self::instance_as`]）。
    pub(super) fn instance_of(&mut self, v: ValueId, name: &str) {
        if let Some(ci) = self.info_named(name) {
            self.instance_as(v, &ci);
        }
    }

    /// クラスか trait・protocol `ci` の値として扱う（[`Self::view_as`]）。もう、それを実装するクラスのものとして見ているなら、そのまま。
    pub(super) fn instance_as(&mut self, v: ValueId, ci: &Rc<ClassInfo>) {
        if !self.info(v).class.as_ref().is_some_and(|c| c.is_a(&ci.name)) {
            self.view_as(v, Some(ci));
        }
        self.fill_args(v);
    }

    /// 今見ているクラスの、値テンプレートの値を足す（もうあるものは変えない）。
    pub(super) fn fill_args(&mut self, v: ValueId) {
        let Some(ci) = self.info(v).class.clone() else { return };
        for (i, n) in ci.values.iter().enumerate() {
            if self.info(v).args.contains_key(n) {
                continue;
            }
            let p = self.declared_arg(v, &ci, i).unwrap_or_else(|| self.own_arg(v, &ci, n));
            self.info_mut(v).args.insert(n.clone(), p);
        }
        self.derive_args(v);
    }

    /// クラスが基底に書いて決めた、trait の値テンプレートの値を足す（`class V3(Vector<|3|>)` の値の `N` は `3`）。
    pub(super) fn derive_args(&mut self, v: ValueId) {
        let Some(ci) = self.info(v).class.clone().filter(|c| !c.derived.is_empty()) else { return };
        let missing: Vec<&Derived> = ci.derived.iter().filter(|d| !self.info(v).args.contains_key(&d.name)).collect();
        if missing.is_empty() {
            return;
        }
        let mut env = Env { module: Rc::clone(&ci.module), ..Env::default() };
        for n in ci.values.iter() {
            env.values.extend(self.field_of(v, n).map(|f| (n.clone(), f)));
        }
        for d in missing {
            let p = match self.decl_value(&d.expr, &env) {
                Some(x) => self.code_of(x),
                None => self.own_arg(v, &ci, &d.name),
            };
            self.info_mut(v).args.insert(d.name.clone(), p);
        }
    }

    /// 値 `v` を `class` のものとして見た時の、値テンプレートの値（今の見え方は変えない）。
    /// ⚠ 使えるのは、クラスの決まっていない値（`Info::wide`）だけ。
    pub(super) fn args_as(&mut self, v: ValueId, class: &Rc<ClassInfo>) -> BTreeMap<String, Poly> {
        let now = self.info(v).class.clone();
        self.view_as(v, Some(class));
        self.fill_args(v);
        let args = self.info(v).args.clone();
        self.view_as(v, now.as_ref());
        args
    }

    /// 値 `v` の、クラス `ci` の値テンプレート `n` の記号。絞り込んで見ている値なら、クラスごとに別の記号にする（別のクラスの同じ名前の
    /// ものには、そのクラスだけで成り立つ事実が付いているかもしれない）。
    pub(super) fn own_arg(&mut self, v: ValueId, ci: &ClassInfo, n: &str) -> Poly {
        let name = if self.info(v).wide { format!("{}::{n}", ci.name) } else { n.to_string() };
        self.terms.field(v, &name, ci.value_ty(n).and_then(|t| t.parsed.as_ref()))
    }

    /// `v` の写し（`mut` への束縛・格納）。中身は同じなので、分かっていることは次に書き換えるまで成り立つ。注釈の無い `mut` に長さの
    /// 決まりは引き継がない（D-6。長さそのものは分かったまま）。
    pub(super) fn copy_of(&mut self, v: ValueId) -> ValueId {
        let mut info = self.info(v).clone();
        info.seq = None;
        info.content = Some(self.root_of(v));
        self.new_value(info)
    }

    // ── タグ（D-11）─────────────────────────────────────────────────────────────

    /// 中身が同じ、元の値。
    pub(super) fn root_of(&self, v: ValueId) -> ValueId {
        let i = self.info(v);
        i.int.as_ref().and_then(|p| self.same_int.get(p).copied()).or(i.content).unwrap_or(v)
    }

    /// 値 `v` がタグ `tag` の性質を持つ、という条件の 0 / 1 の式。`None` は、確かめたことが無い。
    pub(super) fn tag_poly(&self, v: ValueId, tag: &str) -> Option<Poly> {
        if self.info(v).shape.as_deref().is_some_and(|s| tagged(s, tag)) {
            return Some(Poly::constant(1));
        }
        self.terms.known(&Term::Tag(self.root_of(v), tag.to_string()))
    }

    /// 値 `v` がタグ `tag` の性質を持つ、という条件。
    pub(super) fn tag_cond(&mut self, v: ValueId, tag: &str) -> Cond {
        match self.info(v).shape.as_deref().is_some_and(|s| tagged(s, tag)) {
            true => Cond::True,
            false => {
                let root = self.root_of(v);
                if let Some(p) = self.info(v).int.clone() {
                    self.same_int.entry(p).or_insert(root);
                }
                self.flag(Term::Tag(root, tag.to_string()))
            }
        }
    }

    /// 形 `s` にタグ `tag` を付けたもの。付けられない形（`Union` など）ならそのまま。
    pub(super) fn add_tag(s: Shape, tag: &str) -> Shape {
        s.with_tags(&[super::ty::TagRef { name: tag.to_string(), written: String::new() }])
    }

    /// フィールドを読む式 `o.x` / `o::A.x` の、フィールドの書いた名前（`x`・`A::x`。`A` は修飾名）。
    pub(super) fn written_field(&self, e: &Expr) -> String {
        match e {
            Expr::TraitAccess { trait_name, attr, .. } => trait_key(&self.tables.resolve_in(&self.module, trait_name), attr),
            Expr::Attr { attr, .. } => attr.clone(),
            _ => unreachable!("a field is written as `o.x` or `o::A.x`"),
        }
    }

    /// 値 `v` のフィールドの鍵。`written`: 書いた名前。
    pub(super) fn field_key(&self, v: ValueId, written: &str) -> String {
        let (i, name) = (self.info(v), field_name(written));
        if i.args.contains_key(name) {
            return name.to_string();
        }
        i.class.as_ref().and_then(|c| c.fields.find(written)).map_or(written, |(k, _)| k).to_string()
    }

    /// `v` のフィールドを読んだ値。`None` は、読むたびに同じとは言えないもの（ディスクリプタ・`static mut`・知らないクラス）。
    pub(super) fn field_of(&mut self, v: ValueId, written: &str) -> Option<ValueId> {
        let name = &*self.field_key(v, written);
        if let Some(f) = self.info(v).fields.get(name) {
            return Some(*f);
        }
        // enum のメンバーの値
        if let (None, "value", Some(Lit::Enum(_, k))) = (&self.info(v).class, name, self.info(v).code.as_ref().and_then(|p| self.terms.lit_of(p))) {
            let k = Poly::constant(*k);
            return Some(self.int_value(Some(k)));
        }
        let ci = self.info(v).class.clone()?;
        let f = if let Some(p) = self.info(v).args.get(name).cloned() {
            let t = ci.value_ty(name).and_then(|t| self.template_type(&ci, t));
            let f = self.value_of_code(&p, t.as_ref());
            // 型に書いた値テンプレートとタグ（`<|q: Quantity<|"m"|>|>`）
            if let Some(ty) = ci.value_ty(name).map(|t| Rc::clone(&t.ty)).filter(|t| t.refined()) {
                self.info_mut(v).fields.insert(name.to_string(), f);
                let shape = self.shape_in_instance(&ty, v);
                self.declare_read(f, &shape);
            }
            f
        } else {
            let field = ci.fields.get(name)?;
            match field.kind {
                FieldKind::StaticMut => return None,
                // ディスクリプタなら `None`（読むと `__get__` が走る）
                FieldKind::Const => self.global_value(&format!("{}.{}", ci.name, field_name(name)))?,
                FieldKind::Let | FieldKind::Mut => {
                    let shape = self.shape_in_instance(&field.ty, v);
                    let f = self.push_value(Info { depth: self.info(v).depth, shape: Some(Rc::new(shape)), ..Info::default() });
                    self.typed_by_ann(f, &field.ann, &ci.module);
                    f
                }
            }
        };
        if let Some(label) = self.terms.label_of(v).map(str::to_string) {
            self.terms.label(f, || match name.rsplit_once("::") {
                Some((t, n)) if ci.fields.get(n).is_none() => format!("{label}::{t}.{n}"),
                _ => format!("{label}.{}", field_name(name)),
            });
        }
        self.info_mut(v).put_field(name.to_string(), f);
        Some(f)
    }

    /// `v` の `i` 番目（0 から数える）の要素。
    pub(super) fn elem_of(&mut self, v: ValueId, i: &Poly) -> ValueId {
        if let Some((_, e)) = self.info(v).elems.iter().find(|(p, _)| p == i) {
            return *e;
        }
        if let (Some(items), Some(k)) = (&self.info(v).items, i.as_const()) {
            if let Some(e) = usize::try_from(k).ok().and_then(|k| items.get(k)) {
                return *e;
            }
        }
        let shape = self.elem_shape(v).or_else(|| self.tuple_item_shape(v, i));
        let depth = i.atoms().map(|a| self.atom_depth(a)).fold(self.info(v).depth, u32::max);
        let own = self.info(v).ty.clone();
        let at = i.as_const().and_then(|k| usize::try_from(k).ok());
        // 容器の型が決まっていなければ、要素の型も決めない（読む所で絞り込んだ型から決めると、別の枝と食い違う）
        let ty = own.as_deref().map(|t| Rc::new(elem_type(t, at).unwrap_or(InferredType::Unresolved)));
        let e = match (own.as_deref(), at, &ty) {
            // タプルの要素は、値そのもの（`shape` とその要素を、番号で行き来できる）
            (Some(InferredType::Tuple(ts)), Some(k), Some(_)) if k < ts.len() => {
                let p = self.code_of(v);
                let p = self.terms.item(&p, k);
                let e = self.value_of_code(&p, ty.as_ref());
                if let Some(s) = &shape {
                    self.declare_read(e, s);
                }
                e
            }
            _ => self.push_value(Info { shape, depth, ty: ty.clone(), ..Info::default() }),
        };
        if let Some(t) = &ty {
            self.typed(e, t);
        }
        self.info_mut(v).elems.push((i.clone(), e));
        e
    }

    /// 要素の型の形（`list[C<|3|>]` なら `C<|3|>`）。
    pub(super) fn elem_shape(&self, v: ValueId) -> Option<Rc<Shape>> {
        self.shape_member(v, |s| match s {
            Shape::Named { name, args, .. } if matches!(name.as_str(), "list" | "set" | "frozenset" | "fixed_list") => {
                args.first().filter(|a| a.refined()).cloned()
            }
            _ => None,
        })
        .map(Rc::new)
    }

    /// タプルの `i` 番目の型の形。
    fn tuple_item_shape(&self, v: ValueId, i: &Poly) -> Option<Rc<Shape>> {
        let k = usize::try_from(i.as_const()?).ok()?;
        self.shape_member(v, |s| match s {
            Shape::Named { name, args, .. } if name == "tuple" => args.get(k).filter(|a| a.refined()).cloned(),
            _ => None,
        })
        .map(Rc::new)
    }

    /// `dict` の値の型の形。
    pub(super) fn dict_value_shape(&self, v: ValueId) -> Option<Rc<Shape>> {
        self.shape_member(v, |s| match s {
            Shape::Named { name, args, .. } if name == "dict" => args.get(1).filter(|a| a.refined()).cloned(),
            _ => None,
        })
        .map(Rc::new)
    }

    /// 型注釈の文字列から分かる型を足す。
    pub(super) fn typed_by_ann(&mut self, v: ValueId, ann: &str, module: &str) {
        let Some(t) = self.type_in(ann, module) else { return };
        if self.info(v).ty.is_none() {
            self.info_mut(v).ty = Some(Rc::clone(&t));
        }
        self.typed(v, &t);
    }

    /// クラスを名前（型検査の綴り）で引く。⚠ ソースに書いた名前は [`Self::class_in`] で引く（ここでは、入口のファイルの同じ名前のクラスになりうる）。
    /// ⚠ 型レジストリは、取り込んだモジュールと名前がぶつかる入口のファイルの型を `__entry__.Tag` と書くが、この表は `Tag` と書く。
    pub(super) fn class_named(&self, name: &str) -> Option<Rc<ClassInfo>> {
        let name = &*crate::module_path::shown_type(name);
        if let Some(c) = self.tables.classes.get(name) {
            return Some(Rc::clone(c));
        }
        self.tables.classes.get(&*crate::module_path::shown_type(&self.reg.resolve(name))).cloned()
    }

    /// クラスか、trait・protocol の表を、名前（型検査の綴り）で引く。
    pub(super) fn info_named(&self, name: &str) -> Option<Rc<ClassInfo>> {
        let (base, args) = name.split_at(name.find('[').unwrap_or(name.len()));
        let iface = || self.tables.iface(name).or_else(|| self.tables.iface(&format!("{}{args}", self.reg.resolve(base))));
        self.class_named(name).or_else(iface)
    }

    /// 型 `t` の値の、クラスか trait・protocol の表。
    pub(super) fn info_of(&self, t: &InferredType) -> Option<Rc<ClassInfo>> {
        let written = match t {
            // 表示は `protocol P`
            InferredType::Protocol(..) => t.to_string().replace("protocol ", ""),
            t => t.to_string(),
        };
        self.info_named(&written)
    }

    /// 値の形を、分かっている値テンプレートと、状態 `st` で成り立つタグから作る（要素の型・結果の型に使う）。
    pub(super) fn describe(&self, st: &State, v: ValueId) -> Shape {
        let info = self.info(v);
        let mut out = match (info.class.as_ref().filter(|c| !c.values.is_empty()), info.shape.as_deref()) {
            (Some(ci), shape) => Shape::Named {
                name: ci.name.to_string(),
                args: Vec::new(),
                values: Some(ci.values.iter().map(|n| info.args.get(n).cloned()).collect()),
                tags: match shape {
                    Some(Shape::Named { tags, .. }) => tags.clone(),
                    _ => Vec::new(),
                },
            },
            (None, Some(s)) => s.clone(),
            (None, None) => match self.heads(v) {
                Some(mut hs) if hs.len() == 1 => hs.remove(0),
                _ => Shape::Any,
            },
        };
        if let Shape::Named { name, args, values, .. } = &mut out {
            match name.as_str() {
                "list" => {
                    // 今の長さ（宣言した長さと同じか、それより詳しい）
                    if let Some(n) = &info.len {
                        *values = Some(vec![Some(n.clone())]);
                    }
                    if let Some(e) = self.common_elem(st, v).filter(Shape::refined) {
                        *args = vec![e];
                    }
                }
                "dict" => {
                    if let Some(e) = self.common_elem(st, v).filter(Shape::refined) {
                        *args = vec![Shape::Any, e];
                    }
                }
                "tuple" if args.is_empty() => {
                    let items = info.items.iter().flat_map(|i| i.iter()).map(|e| self.describe(st, *e)).collect::<Vec<_>>();
                    if items.iter().any(Shape::refined) {
                        *args = items;
                    }
                }
                _ => {}
            }
        }
        for t in self.tables.tags.keys() {
            if let Some(p) = self.terms.known(&Term::Tag(self.root_of(v), t.clone())) {
                if self.holds(st, &Cond::eq(&p, &Poly::constant(1))) {
                    out = Self::add_tag(out, t);
                }
            }
        }
        out
    }

    /// 記号の値を作った所の、ループの深さ。
    pub(super) fn atom_depth(&self, a: super::linear::Atom) -> u32 {
        let (v, inner) = self.terms.parts(a);
        inner.into_iter().map(|x| self.atom_depth(x)).fold(v.map_or(0, |v| self.info(v).depth), u32::max)
    }

    /// 記号が、ループ `depth` の中で回るたびに変わりうるか。
    pub(super) fn varies(&self, a: super::linear::Atom, depth: u32) -> bool {
        self.atom_depth(a) >= depth
    }
}

/// 形 `s` の値が、どれもタグ `tag` を持つか。
pub(super) fn tagged(s: &Shape, tag: &str) -> bool {
    match s {
        Shape::Any => false,
        Shape::Named { tags, .. } => tags.iter().any(|t| t == tag),
        // `None` の側には、もともとタグが付かない。値が `None` でない所でだけ照らす（`Flow::check_fits`）
        Shape::Union(ts) => {
            let mut rest = ts.iter().filter(|t| !matches!(t, Shape::Named { name, .. } if name == "None")).peekable();
            rest.peek().is_some() && rest.all(|t| tagged(t, tag))
        }
    }
}
