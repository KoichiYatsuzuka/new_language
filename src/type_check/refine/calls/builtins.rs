// type_check/refine/calls/builtins.rs — 組み込みの関数と、組み込みの値のメソッド。

use std::rc::Rc;

use super::Arg;
use super::super::breaks::Breaks;
use super::super::effects::{Change, MUTATING_BUILTINS, root_name};
use super::super::eval::dotted;
use super::super::flow::{Flow, ProblemKind};
use super::super::linear::{Cond, Poly};
use super::super::state::State;
use super::super::terms::{Term, ValueId};
use super::super::ty::{Shape, Touch};
use super::super::value::{Info, Kind, Seq};
use crate::ast::Expr;
use crate::dep_syntax::shown as text;
use crate::token::Span;

impl<'a> Flow<'a> {
    /// `getattr(m, "f")`: モジュールの関数・クラスを値として読む。名前が分からなければ、条件を持つものが 1 つでもあれば照らせない。
    fn check_getattr(&mut self, args: &[Arg]) {
        let Some(path) = args.first().and_then(|a| dotted(a.expr)) else { return };
        let name = match args.get(1).map(|a| a.expr) {
            Some(Expr::Str(s)) => Some(s.to_string()),
            _ => None,
        };
        let member = |q: &str| {
            let (_, n) = q.rsplit_once('.')?;
            let wanted = name.as_ref().is_none_or(|w| w == n);
            (wanted && self.member_at(&path, n).as_deref() == Some(q)).then(|| q.to_string())
        };
        let mut hits: Vec<String> = self.tables.fns.keys().chain(self.tables.classes.keys()).filter_map(|q| member(q)).collect();
        hits.sort_unstable();
        for q in hits {
            let fns = self.tables.fns.get(&q).cloned().unwrap_or_default();
            let class = self.tables.classes.get(&q).cloned();
            let before = self.problems.len();
            self.check_value_use(&fns, class.as_ref(), args[0].expr.anchor_span());
            if self.problems.len() > before {
                return;
            }
        }
    }

    pub(super) fn builtin(&mut self, st: &mut State, name: &str, args: &[Arg]) -> ValueId {
        if MUTATING_BUILTINS.contains(&name) {
            self.clobber_args(st, args);
            return self.unknown();
        }
        if name == "getattr" {
            self.check_getattr(args);
        }
        let plain = args.iter().all(|a| a.name.is_none() && !a.loose);
        let pos: Vec<ValueId> = args.iter().filter(|a| a.name.is_none() && !a.loose).map(|a| a.val).collect();
        let ints: Option<Vec<Poly>> = pos.iter().map(|v| self.info(*v).int.clone()).collect();
        match (name, &pos[..]) {
            ("len", [x]) if plain => {
                if self.is_container_union(*x) {
                    self.need_len(*x);
                }
                if let (Kind::Unknown, None) = (self.info(*x).kind, &self.info(*x).len) {
                    // 自作の `__len__` など: 負にはならない（CPython と同じく実行時に例外）
                    let v = self.unknown();
                    self.info_mut(v).int = Some(self.terms.poly(Term::Count(v)));
                    return v;
                }
                let n = self.info(*x).len.clone();
                self.int_value(n)
            }
            ("range", _) if plain => self.range(st, ints),
            ("min" | "max", [_, _, ..]) if plain && ints.is_some() => {
                let mut ps = ints.unwrap_or_default().into_iter();
                let first = ps.next().unwrap_or_default();
                let p = ps.fold(first, |a, b| self.pick(st, a, b, name == "min"));
                self.int_value(Some(p))
            }
            ("abs", [_]) if plain && ints.is_some() => {
                let p = ints.unwrap_or_default().remove(0);
                let n = p.neg();
                let r = n.map(|n| self.pick(st, p, n, false));
                self.int_value(r)
            }
            ("int", [_]) if plain && ints.is_some() => self.int_value(ints.unwrap_or_default().pop()),
            ("sorted" | "list" | "tuple" | "reversed", [x]) => {
                let kind = if name == "tuple" { Kind::Tuple } else { Kind::List };
                let len = self.info(*x).len.clone();
                if len.is_none() && self.info(*x).kind == Kind::Unknown {
                    // 回して初めて数が分かる
                    return if name == "reversed" { self.unknown() } else { self.sized_value(kind, None) };
                }
                let v = self.sized_value(kind, len);
                self.keep_elem_shape(st, v, &[*x]);
                if name == "list" || name == "tuple" {
                    let items = self.info(*x).items.clone();
                    self.info_mut(v).items = items;
                }
                v
            }
            ("list" | "str" | "tuple", []) if plain => {
                let kind = match name {
                    "str" => Kind::Text,
                    "tuple" => Kind::Tuple,
                    _ => Kind::List,
                };
                self.sized_value(kind, Some(Poly::default()))
            }
            ("set" | "frozenset" | "dict", []) if plain => self.sized_value(Kind::Bag, Some(Poly::default())),
            ("set" | "frozenset", [x]) if plain => {
                // 同じ要素は 1 つになる
                let n = self.info(*x).len.clone();
                let v = self.sized_value(Kind::Bag, None);
                if let (Some(l), Some(n)) = (self.info(v).len.clone(), n) {
                    st.assume(Cond::le(&l, &n));
                }
                v
            }
            ("enumerate", [x, rest @ ..]) => {
                let start = match (rest, args.iter().find(|a| a.name == Some("start"))) {
                    ([], None) => Some(Poly::default()),
                    ([s], None) => self.info(*s).int.clone(),
                    (_, Some(a)) => self.info(a.val).int.clone(),
                    _ => None,
                };
                let len = self.info(*x).len.clone();
                let seq = start.map(|start| Seq::Enumerate { inner: *x, start });
                self.new_value(Info { len, seq, ..Info::default() })
            }
            ("zip", [first, rest @ ..]) if plain => {
                // 短いほうに合わせる
                let mut len = self.info(*first).len.clone();
                for v in rest {
                    len = match (len, self.info(*v).len.clone()) {
                        (Some(a), Some(b)) => Some(self.pick(st, a, b, true)),
                        _ => None,
                    };
                }
                self.new_value(Info { len, seq: Some(Seq::Zip(pos.clone())), ..Info::default() })
            }
            ("divmod", [_, _]) if plain && ints.is_some() => {
                let ps = ints.unwrap_or_default();
                let (q, r) = (self.terms.floor_div(ps[0].clone(), ps[1].clone()), self.terms.floor_mod(ps[0].clone(), ps[1].clone()));
                let items = vec![self.int_value(q), self.int_value(r)];
                let v = self.sized_value(Kind::Tuple, Some(Poly::constant(2)));
                self.info_mut(v).items = Some(Rc::new(items));
                v
            }
            ("ord", [_]) => {
                let v = self.unknown();
                self.info_mut(v).int = Some(self.terms.poly(Term::Count(v)));
                v
            }
            _ => self.unknown(),
        }
    }

    /// `min(a, b)` / `max(a, b)`。どちらが小さいか示せるなら、簡単にする。
    fn pick(&mut self, st: &State, a: Poly, b: Poly, min: bool) -> Poly {
        let (small, large) = if self.holds(st, &Cond::le(&a, &b)) {
            (a, b)
        } else if self.holds(st, &Cond::le(&b, &a)) {
            (b, a)
        } else if min {
            return self.terms.min(a, b);
        } else {
            return self.terms.max(a, b);
        };
        if min { small } else { large }
    }

    fn range(&mut self, st: &mut State, ints: Option<Vec<Poly>>) -> ValueId {
        let (start, stop, step) = match ints.as_deref() {
            Some([stop]) => (Poly::default(), stop.clone(), 1),
            Some([start, stop]) => (start.clone(), stop.clone(), 1),
            Some([start, stop, step]) => match step.as_const().filter(|k| *k != 0) {
                Some(k) => (start.clone(), stop.clone(), k),
                None => return self.sized_value(Kind::List, None),
            },
            _ => return self.sized_value(Kind::List, None),
        };
        let len = self.range_len(st, &start, &stop, step);
        let v = self.sized_value(Kind::List, len);
        self.info_mut(v).seq = Some(Seq::Range { start, stop, step });
        v
    }

    /// `range(start, stop, step)` が回る数。
    fn range_len(&mut self, st: &State, start: &Poly, stop: &Poly, step: i128) -> Option<Poly> {
        let span = if step > 0 { stop.sub(start)? } else { start.sub(stop)? };
        let span = self.at_least_zero(st, span);
        let k = step.checked_abs()?;
        self.terms.floor_div(span.add_const(k - 1)?, Poly::constant(k))
    }

    /// 組み込みの値（`list` / `dict` / `str` …）のメソッド。
    pub(super) fn value_method(&mut self, st: &mut State, recv: Option<&Expr>, v: ValueId, name: &str, args: &[Arg], at: Option<&Span>) -> ValueId {
        let info = self.info(v).clone();
        let len = info.len.clone().unwrap_or_default();
        let changed = match (info.kind, name) {
            (Kind::List, "append") => len.add_const(1),
            (Kind::List, "pop") => {
                // 空なら実行時に例外になる
                st.assume(Cond::lt(&Poly::default(), &len));
                len.add_const(-1)
            }
            (Kind::Bag, "clear") => Some(Poly::default()),
            (_, "sort") => Some(len.clone()),
            _ if crate::type_check::TypeChecker::MUTATING_COLLECTION_METHODS.contains(&name) => None,
            _ => {
                return match (info.kind, name) {
                    (Kind::List | Kind::Bag, "copy") => self.copy_of(v),
                    (Kind::Bag, "keys" | "values" | "items") => {
                        let elem = self.common_elem(st, v).filter(|e| e.refined() && self.bag_name(v, name) == Some("dict"));
                        let elem = match name {
                            "values" => elem,
                            "items" => elem.map(|e| Shape::Named { name: "tuple".to_string(), args: vec![Shape::Any, e], values: None, tags: Vec::new() }),
                            _ => None,
                        };
                        let shape = elem.map(|e| Rc::new(self.container_of("list", Some(e))));
                        let seq = match name {
                            "keys" => Some(Seq::Keys(v)),
                            "items" => Some(Seq::Items(v)),
                            _ => None,
                        };
                        self.new_value(Info { len: info.len, shape, seq, ..Info::default() })
                    }
                    // 無ければ `None`（か、2 番目の引数）
                    (Kind::Bag, "get") => {
                        let none = match args {
                            [_] => Some(Shape::Named { name: "None".to_string(), args: Vec::new(), values: None, tags: Vec::new() }),
                            [_, d] => Some(self.describe(st, d.val)),
                            _ => None,
                        };
                        let shape = self.common_elem(st, v).filter(Shape::refined).zip(none);
                        let shape = shape.map(|(e, n)| if e == n { e } else { Shape::Union(vec![e, n]) });
                        self.new_value(Info { shape: shape.map(Rc::new), ..Info::default() })
                    }
                    (_, "__len__") => self.int_value(info.len),
                    _ => self.unknown(),
                };
            }
        };
        let result = match (info.kind, name) {
            (Kind::List, "pop") => match len.add_const(-1).filter(|_| args.is_empty()) {
                Some(last) => self.read_elem(st, v, &last),
                None => self.some_elem(st, v),
            },
            (Kind::Bag, "pop") if args.len() == 1 => self.some_elem(st, v),
            // もうある値か、2 番目の引数
            (Kind::Bag, "setdefault") if args.len() == 2 => {
                let shape = self.elem_after(st, v, name, args).map(Rc::new);
                let e = self.new_value(Info { shape, ..Info::default() });
                self.assume_lengths(st, e);
                e
            }
            _ => self.unknown(),
        };
        let Some(o) = recv else { return result };
        if name != "sort" {
            // 要素の条件は、場所が分かれば足す要素と照らす（`check_added`）。一時値を通した書き換えは照らせない
            let through = root_name(o).is_none();
            let adds = info.kind != Kind::Unknown && !matches!(name, "pop" | "remove" | "clear" | "reverse" | "popitem" | "discard");
            let broken = self.breakable_place(st, o).filter(|b| match b.breaks {
                Breaks::Length | Breaks::Both => info.kind == Kind::List,
                Breaks::Elements => through && adds,
            });
            if let Some(b) = broken {
                self.report(at, b.problem(format!("{name}()")));
                return result;
            }
        }
        self.check_added(st, o, info.kind, name, args, at);
        let elem = self.elem_after(st, v, name, args);
        let new = self.havoc(v, Touch::ALL);
        if new != v {
            let container = if info.kind == Kind::List { Some("list") } else { self.bag_name(v, name) };
            if let Some(n) = container {
                self.info_mut(new).shape = Some(Rc::new(self.container_of(n, elem)));
            }
            let len = changed.unwrap_or_else(|| self.terms.poly(Term::Len(new)));
            let mut items = info.items.map(|i| (*i).clone()).filter(|_| matches!(name, "append" | "pop") && args.len() == usize::from(name == "append"));
            if let Some(items) = &mut items {
                match args.first() {
                    Some(a) => items.push(a.val),
                    None => {
                        items.pop();
                    }
                }
            }
            let i = self.info_mut(new);
            i.len = Some(len);
            i.items = items.map(Rc::new);
            self.note_added(st, o, v, new, name, args);
        }
        self.set_at(st, o, new, Change::Own(if name == "sort" { Touch::SAME_LEN } else { Touch::ALL }));
        result
    }

    /// 書き換えるメソッド `name` を呼んだ後の容器 `new` に、入っていると分かっているもの。
    fn note_added(&mut self, st: &mut State, o: &Expr, old: ValueId, new: ValueId, name: &str, args: &[Arg]) {
        if !matches!(name, "append" | "add" | "setdefault" | "update") {
            return;
        }
        if let Some(a) = args.first().filter(|a| name != "update" && !a.loose && a.name.is_none()) {
            self.note_member(st, a.val, new, self.type_at(o));
        }
        self.note_grown(st, old, new);
    }

    /// 書き換えるメソッド `name` を呼んだ後の、要素（`dict` なら値）に共通の形。
    fn elem_after(&self, st: &State, v: ValueId, name: &str, args: &[Arg]) -> Option<Shape> {
        let one = |i: usize| args.get(i).filter(|a| !a.loose && a.name.is_none()).map(|a| a.val);
        match name {
            "append" | "add" => self.grown_elem(st, v, one(0).map(|e| self.describe(st, e))),
            "setdefault" => self.grown_elem(st, v, one(1).map(|e| self.describe(st, e))),
            "update" => match args {
                [a] if self.is_empty(a.val) => self.common_elem(st, v),
                [a] if self.adds_dict(a) => self.grown_elem(st, v, self.common_elem(st, a.val)),
                _ => None,
            },
            // 要素を外す・並べ替えるだけ
            "pop" | "sort" | "remove" | "clear" | "popitem" | "discard" => self.common_elem(st, v),
            _ => None,
        }
    }

    /// `update` の引数 `a` が、`dict` 1 つか。
    fn adds_dict(&self, a: &Arg) -> bool {
        !a.loose && a.name.is_none() && (self.is_empty(a.val) || self.bag_name(a.val, "update") == Some("dict"))
    }

    /// `set` か `dict` か分からない値の、型の名前。メソッドの名前からも決まる。
    fn bag_name(&self, v: ValueId, method: &str) -> Option<&'static str> {
        match (self.info(v).shape.as_deref(), method) {
            (Some(Shape::Union(_)), _) => None,
            (Some(Shape::Named { name, .. }), _) if name == "dict" => Some("dict"),
            (Some(Shape::Named { name, .. }), _) if name == "set" => Some("set"),
            (_, "add" | "discard" | "remove") => Some("set"),
            (_, "setdefault" | "popitem" | "keys" | "values" | "items") => Some("dict"),
            _ => None,
        }
    }

    /// 足す要素が、宣言した要素の型に合うか（`mut cs: list[C<|3|>]` への `append`）。
    fn check_added(&mut self, st: &mut State, o: &Expr, kind: Kind, name: &str, args: &[Arg], at: Option<&Span>) {
        let Some(want) = self.container_shape(st, o).and_then(|s| s.elem().filter(|t| t.refined()).cloned()) else { return };
        let what = format!("an element of `{}`", text(o));
        if let ("update", [a]) = (name, args) {
            if self.adds_dict(a) {
                let whole = self.container_of("dict", Some(want));
                return self.check_fits(st, a.val, &whole, a.expr.anchor_span().or(at), &format!("the argument of `{}.update`", text(o)));
            }
        }
        // 足す要素を引数で 1 つ受けるもの・足さないもの。ほかは、まとめて足す（`update` …）
        let one = match (kind, name) {
            (Kind::List, "append") => 0,
            (Kind::Bag, "setdefault") => 1,
            (_, "pop" | "sort" | "remove" | "clear" | "reverse" | "popitem" | "discard") => return,
            _ => usize::MAX,
        };
        match args.get(one).filter(|a| !a.loose && a.name.is_none()) {
            Some(a) => self.check_fits(st, a.val, &want, a.expr.anchor_span().or(at), &what),
            None => self.report(at, ProblemKind::Unproven { what: format!("{what} must have the declared value templates and tags"), got: format!("`{name}` adds them all at once") }),
        }
    }
}
