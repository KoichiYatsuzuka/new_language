// type_check/refine/decl.rs — 宣言に書いた条件・値テンプレートが、検査できる形か（dependent_types_plan.md の 3-3・3-4）。
//
// 検査できない形（自作の述語の呼び出し・`Any` の値の比較 …）を黙って「不明」にすると、呼び出しのたびに直しようのないエラーが出る。
// 宣言の所で 1 度だけ、何が書けないかを言う。
//
// 条件が消える使い方（関数の値・`@装飾子`・trait の上書き・オーバーロード）も、ここで静的エラーにする: 関数の値の型は条件を
// 持たないので、値を通して呼ぶと照らす所が無い。

use std::rc::Rc;

use super::asked::{is_asked, NOT_SETTLED};
use super::coded::Equality;
use super::flow::{Env, Flow, ProblemKind};
use super::sigs::{ClassInfo, FnInfo, ParamInfo, ValueTy};
use super::state::State;
use super::ty::Ty;
use super::terms::ValueId;
use super::value::Kind;
use crate::type_check::errors::{AnnotationError, MutabilityError, TypeErrorKind};
use crate::type_check::types::InferredType;
use crate::ast::{BinOp, Expr, FieldKind, Stmt, UnaryOp};
use crate::dep_syntax::shown;
use crate::token::Span;

/// 条件・値テンプレートの式の、書けない部分。
struct Bad {
    what: String,
    why: String,
    at: Option<Span>,
}

fn bad(e: &Expr, why: impl Into<String>) -> Bad {
    Bad { what: shown(e), why: why.into(), at: e.anchor_span().cloned() }
}

/// 式を書いた所。
pub(super) struct Place<'x> {
    pub(super) env: &'x Env,
    pub(super) params: &'x [ParamInfo],
    /// 型の `<| |>` の中（前提条件 `{..}` なら偽）。型は後の文でも成り立たなければならないので、書き換えられる値は使えない。
    pub(super) in_type: bool,
    /// 関数の中で書いたもの（型・明示した値）なら、そこで成り立つこと
    pub(super) st: Option<&'x State>,
}

const NOT_FIXED: &str = "its value is not known here (use a parameter, a value parameter, a `let` / `const` variable or an enum member)";

/// 値テンプレート・前提条件を持てる特殊メソッド。ほかの特殊メソッドは、書いた呼び出しが無い所（`sorted` の中の `__lt__` …）から呼ばれる。
const REFINABLE_DUNDERS: &[&str] = &[
    "__init__", "__call__", "__getitem__", "__setitem__", "__add__", "__sub__", "__mul__", "__truediv__", "__floordiv__", "__mod__",
    "__pow__", "__and__", "__or__", "__xor__", "__lshift__", "__rshift__",
];

impl Flow<'_> {
    // ── 式 ────────────────────────────────────────────────────────────────────

    /// 前提条件の式 `e` を確かめる。書けない部分があれば報告する。
    pub(super) fn check_cond_decl(&mut self, e: &Expr, p: &Place) {
        if self.quiet > 0 {
            return;
        }
        if let Err(b) = self.cond_decl(e, p) {
            self.report(b.at.as_ref().or(e.anchor_span()), ProblemKind::BadExpr { what: b.what, why: b.why });
        }
    }

    fn cond_decl(&mut self, e: &Expr, p: &Place) -> Result<(), Bad> {
        match e {
            // 前提条件なら、呼び出し・`in`・`is` も書ける
            e if is_asked(e) && !p.in_type && p.st.is_none() => {
                self.settles(e, p.env).map_err(|why| bad(e, why.unwrap_or_else(|| NOT_SETTLED.to_string())))
            }
            Expr::Bool(_) => Ok(()),
            Expr::UnaryOp { op: UnaryOp::Not, operand } => self.cond_decl(operand, p),
            Expr::BinOp { op: BinOp::And | BinOp::Or, left, right, .. } => {
                self.cond_decl(left, p)?;
                self.cond_decl(right, p)
            }
            // 計算できないもの（クラスの演算子・`xs[i]`）も、答えが仮引数だけで決まれば書ける
            e => self.leaf_decl(e, p).or_else(|why| match !p.in_type && p.st.is_none() {
                true => self.settles(e, p.env).map_err(|more| more.map_or(why, |more| bad(e, more))),
                false => Err(why),
            }),
        }
    }

    /// `and` / `or` / `not` でつないだものの 1 つ。
    fn leaf_decl(&mut self, e: &Expr, p: &Place) -> Result<(), Bad> {
        match e {
            Expr::BinOp { op: op @ (BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq | BinOp::Eq | BinOp::NotEq), left, right, .. } => {
                let a = self.value_decl(left, p)?;
                let b = self.value_decl(right, p)?;
                self.comparable(e, op, a, b)
            }
            Expr::Ident { .. } | Expr::Attr { .. } | Expr::Subscript { .. } => {
                let v = self.value_decl(e, p)?;
                match self.info(v).cond.is_some() {
                    true => Ok(()),
                    false => Err(bad(e, "it is not a condition (compare values, or use a `bool` value)")),
                }
            }
            e => Err(bad(e, "it is not a condition (use comparisons, `and`, `or`, `not`)")),
        }
    }

    /// 比較 `e`（`a op b`）から、何かが言えるか。
    fn comparable(&mut self, e: &Expr, op: &BinOp, a: ValueId, b: ValueId) -> Result<(), Bad> {
        let known = self.compared(op, a, b, None, None).is_some_and(|c| !c.has_opaque());
        let types = [a, b].map(|v| self.type_of_value(v));
        // 前もって比べた答えが、呼ばれた側で比べた答えと同じとは限らない型
        let unsure = types.iter().flatten().find(|t| self.equality(t, 0) == Equality::Implies).cloned();
        if let (true, Some(t), BinOp::Eq | BinOp::NotEq) = (known, unsure, op) {
            return Err(bad(e, format!("`==` of two `{t}` values may be false even for the same value (`NaN`, or a copied function), so a test cannot show it")));
        }
        if known {
            return Ok(());
        }
        // 型引数の値は、具体化した所で見る
        if types.iter().flatten().any(|t| self.is_type_param(t)) {
            return Ok(());
        }
        let [x, y] = types.map(|t| t.map_or("an unknown type".to_string(), |t| format!("`{t}`")));
        let both = if x == y { format!("two {x} values") } else { format!("{x} and {y}") };
        let why = match op {
            BinOp::Eq | BinOp::NotEq => format!("the checker does not know what `==` tells about {both}"),
            _ => format!("the checker cannot order {both}"),
        };
        Err(bad(e, why))
    }

    /// 型引数（`T`）か、それを含む型か。型検査を終えた後なので、知らない名前は型引数。
    pub(super) fn is_type_param(&self, t: &InferredType) -> bool {
        use InferredType as T;
        match t {
            T::NamedInstance(n) => !self.tc.type_name_exists(n),
            T::ListOf(t) | T::SetOf(t) | T::FrozenSetOf(t) => self.is_type_param(t),
            T::DictOf(k, v) => self.is_type_param(k) || self.is_type_param(v),
            T::Tuple(ts) | T::Union(ts) => ts.iter().any(|t| self.is_type_param(t)),
            _ => false,
        }
    }

    /// 値テンプレート `name` の型が、書ける型か。型検査が見るのは、本体が読むもの（`let` になったもの）だけなので、ここで見る。
    pub(super) fn check_template_type(&mut self, name: &str, t: &ValueTy, module: &str) {
        if self.quiet > 0 || t.generic {
            return;
        }
        let (what, ann) = (format!("value parameter `{name}`"), t.core.clone());
        let Some(ty) = self.type_in(&t.core, module) else { return };
        if self.tc.holds_cpython_object(&ty) {
            let kind = MutabilityError::ImmutablePythonObject { name: name.to_string(), binding: super::VALUE_PARAMETER };
            return self.report(Some(&t.span), ProblemKind::Core(Box::new(TypeErrorKind::Mutability(kind))));
        }
        let mut names = Vec::new();
        ty.collect_type_names(&mut names);
        let kind = match names.into_iter().find(|n| !self.tc.type_name_exists(n)) {
            Some(name) => AnnotationError::UnknownTypeName { name, ann, what },
            None if ty.is_bare_container() => AnnotationError::BareContainerAnnotation { ann, what },
            None => return,
        };
        self.report(Some(&t.span), ProblemKind::Core(Box::new(TypeErrorKind::Annotation(kind))));
    }

    /// 明示した値テンプレートの式 `e` を確かめる。
    pub(super) fn check_value_decl(&mut self, e: &Expr, p: &Place) {
        if self.quiet > 0 {
            return;
        }
        if let Err(b) = self.value_decl(e, p) {
            self.report(b.at.as_ref().or(e.anchor_span()), ProblemKind::BadExpr { what: b.what, why: b.why });
        }
    }

    /// 値テンプレートの式 `e` の値。書けない式なら、その理由。
    fn value_decl(&mut self, e: &Expr, p: &Place) -> Result<ValueId, Bad> {
        self.value_parts(e, p)?;
        // 形は書けるが計算できないもの（指数が定数でない `**`・大きすぎる定数）
        self.decl_value(e, p.env).ok_or_else(|| {
            let why = match e {
                Expr::Ident { .. } | Expr::Attr { .. } => NOT_FIXED,
                Expr::Set(_) | Expr::Dict(..) => "a set or a dict can hold literals of one type only here",
                Expr::Subscript { .. } => "it is not an element of a tuple or a list, at a constant index",
                _ => "the checker cannot compute it (the exponent of `**` and a shift count must be constants, divisors must not be 0, and the types must fit)",
            };
            bad(e, why)
        })
    }

    /// 値テンプレートの式 `e` が、型 `want` の値か。`of` は、どこの型か。
    fn typed_decl(&mut self, e: &Expr, p: &Place, want: &InferredType, of: &str) -> Result<(), Bad> {
        let v = self.value_decl(e, p)?;
        match self.misfit(p.st, v, want) {
            Some(have) => Err(bad(e, format!("{of} must be `{want}`, and this is `{have}`"))),
            None => Ok(()),
        }
    }

    fn value_parts(&mut self, e: &Expr, p: &Place) -> Result<(), Bad> {
        match e {
            Expr::Int(_) | Expr::Float(_) | Expr::ImaginaryLit(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None => Ok(()),
            Expr::Tuple(xs) | Expr::List(xs, _) | Expr::Set(xs) => xs.iter().try_for_each(|x| match x.is_spread() {
                true => Err(bad(x.expr(), "`*` cannot be used here")),
                false => self.value_parts(x.expr(), p),
            }),
            Expr::Dict(xs, _) => xs.iter().try_for_each(|d| match d {
                crate::ast::DictEntry::Pair(k, v) => self.value_parts(k, p).and_then(|()| self.value_parts(v, p)),
                crate::ast::DictEntry::Spread(e) => Err(bad(e, "`**` cannot be used here")),
            }),
            Expr::UnaryOp { op: UnaryOp::Neg | UnaryOp::Not, operand } => self.value_parts(operand, p),
            Expr::BinOp { op: BinOp::In | BinOp::NotIn | BinOp::RefEq, .. } => Err(bad(e, "only `==` `!=` `<` `<=` `>` `>=` `and` `or` `not` give a condition here")),
            Expr::BinOp { left, right, .. } => {
                self.value_parts(left, p)?;
                self.value_parts(right, p)
            }
            Expr::Ident { name, .. } if p.env.values.contains_key(name) => Ok(()),
            Expr::Attr { object, .. } if !matches!(object.as_ref(), Expr::Ident { .. } | Expr::Attr { .. }) => self.value_parts(object, p),
            Expr::Ident { .. } | Expr::Attr { .. } => self.fixed_root(e, p),
            Expr::Subscript { object, index, .. } => {
                self.value_parts(object, p)?;
                self.value_parts(index, p)
            }
            Expr::TemplateInstantiate { .. } => Ok(()),
            Expr::Call { .. } if self.constant_code(e).is_some() => Ok(()),
            Expr::Call { func, args, .. } => {
                let name = match func.as_ref() {
                    Expr::Ident { name, .. } if !self.shadowed(name, p) => name.as_str(),
                    _ => "",
                };
                match (name, args.as_slice()) {
                    ("len", [crate::ast::CallArg::Positional(x)]) => self.len_decl(x, p),
                    ("min" | "max", [crate::ast::CallArg::Positional(a), crate::ast::CallArg::Positional(b)]) => {
                        self.typed_decl(a, p, &InferredType::Int, "an argument of `min` / `max`")?;
                        self.typed_decl(b, p, &InferredType::Int, "an argument of `min` / `max`")
                    }
                    _ => Err(bad(e, "only `len(x)`, `min(a, b)` and `max(a, b)` can be called here; bind the result with `let` first")),
                }
            }
            e => Err(bad(e, "only names, literals, fields, elements, `len(x)`, `min` / `max` and operators can be used here")),
        }
    }

    /// 組み込みの関数の名前を、利用者が別のものに使っているか。
    fn shadowed(&self, name: &str, p: &Place) -> bool {
        p.env.names.contains_key(name) || self.tables.fns.contains_key(&*self.reg.resolve(name))
    }

    fn len_decl(&mut self, x: &Expr, p: &Place) -> Result<(), Bad> {
        self.fixed_root(x, p)?;
        match self.decl_value(x, p.env) {
            Some(v) if self.info(v).kind != Kind::Unknown => Ok(()),
            Some(v) if self.info(v).class.is_some() => {
                Err(bad(x, "`len` of a class instance runs its `__len__`, which the checker does not know; use an `int` field"))
            }
            _ => Err(bad(x, "`len` can only be used on a list / str / tuple / dict / set parameter or field here")),
        }
    }

    /// 型の中で使う名前は、書き換えられないものだけ。
    fn fixed_root(&self, e: &Expr, p: &Place) -> Result<(), Bad> {
        if !p.in_type {
            return Ok(());
        }
        let Some(root) = super::effects::root_name(e) else { return Ok(()) };
        if !p.params.iter().any(|q| q.mutable && &*q.name == root) || self.fixed_field(e, p) {
            return Ok(());
        }
        Err(bad(e, format!("`{root}` is a `mut` parameter, so the value may change while the type stays")))
    }

    /// `mut` の値の、変わらないフィールド（値テンプレート・`let` / `const`）か。
    fn fixed_field(&self, e: &Expr, p: &Place) -> bool {
        let Expr::Attr { object, attr, .. } = e else { return false };
        let Expr::Ident { name, .. } = object.as_ref() else { return false };
        let class = p.env.names.get(name.as_str()).and_then(|v| self.info(*v).class.as_ref());
        class.is_some_and(|c| {
            c.values.contains(attr) || c.fields.get(attr).is_some_and(|f| matches!(f.kind, FieldKind::Let | FieldKind::Const))
        })
    }

    // ── 型の中の `<| |>` ────────────────────────────────────────────────────────

    /// 型注釈の `<| |>` とタグが、書ける場所にあって個数が合い、中の式が書けるものか。`mutable`: 中身を書き換えられる所の型。
    pub(super) fn check_ann(&mut self, t: &Ty, at: Option<&Span>, p: &Place, mutable: bool) {
        if self.quiet > 0 || !t.refined() {
            return;
        }
        if let Err((tag, why)) = self.tag_place(t, p.env, mutable) {
            self.report(at, ProblemKind::BadTag { tag, why });
            return;
        }
        if let Err((ty, why)) = self.ann_place(t, &p.env.module) {
            self.report(at, ProblemKind::BadPlace { ty, why });
            return;
        }
        let mut values = Vec::new();
        self.written_in(t, &p.env.module, &mut values);
        for (e, of) in values {
            let ok = match &of {
                None => self.typed_decl(&e, p, &InferredType::Int, "the length of a list"),
                Some((c, i)) => match c.values.ty(&c.values[*i]).filter(|t| !t.generic).and_then(|t| self.template_type(c, t)) {
                    Some(want) => self.typed_decl(&e, p, &want, &format!("`{}` of `{}`", c.values[*i], crate::template_subst::display_name(&c.name))),
                    None => self.value_decl(&e, p).map(|_| ()),
                },
            };
            if let Err(b) = ok {
                self.report(at, ProblemKind::BadExpr { what: b.what, why: b.why });
                return;
            }
        }
    }

    /// タグが、付けられる型に付いているか。
    fn tag_place(&mut self, t: &Ty, env: &Env, mutable: bool) -> Result<(), (String, String)> {
        match t {
            Ty::Plain(_) => Ok(()),
            Ty::Named { args: ts, .. } | Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().try_for_each(|t| self.tag_place(t, env, mutable)),
            Ty::Tagged(base, tags) => {
                let first = &tags[0];
                let no = |g: &super::ty::TagRef, why: String| Err((g.written.clone(), why));
                match &**base {
                    Ty::Plain(s) if s.is_empty() => {
                        return no(first, format!("write the type it belongs to: `Intersection[.., {}]`", first.written));
                    }
                    Ty::Plain(_) => return no(first, "a function type cannot carry tags (a call through the value would not check them)".to_string()),
                    Ty::Union(_) => {
                        return no(first, format!("put the tag on the member it belongs to: `Option[Intersection[.., {}]]`", first.written));
                    }
                    Ty::Intersection(_) => return no(first, "a tag can be added to one type only".to_string()),
                    Ty::Named { .. } | Ty::Tagged(..) => {}
                }
                self.tag_place(base, env, mutable)?;
                let base = self.shape_of(base, env);
                let tables = self.tables;
                for g in tags {
                    let Some(info) = tables.tags.get(&g.name) else { continue };
                    let Ok(f) = tables.tag_test(info) else { continue };
                    let of = self.shape_of_param(f);
                    if !self.may_fit(&base, &of) {
                        return no(g, format!("`{}` tests a value of another type", info.by));
                    }
                }
                if mutable && base.fragile() {
                    return no(first, "the contents can be changed through a `mut` binding, which would lose the tag; bind it with `let`".to_string());
                }
                Ok(())
            }
        }
    }

    fn ann_place(&self, t: &Ty, module: &str) -> Result<(), (String, String)> {
        let no = |ty: &str, why: String| Err((ty.to_string(), why));
        match t {
            Ty::Plain(s) if s.contains("<|") => no(s, "a function type cannot carry value arguments".to_string()),
            Ty::Plain(_) => Ok(()),
            Ty::Tagged(t, _) => self.ann_place(t, module),
            Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().try_for_each(|t| self.ann_place(t, module)),
            Ty::Named { name, args, values } => {
                if let Some(vs) = values {
                    let class = self.class_in(&t.head(), module);
                    let want = match &class {
                        _ if name == "list" => 1,
                        Some(c) => c.values.len(),
                        None => 0,
                    };
                    if want == 0 {
                        return no(name, "it takes no value arguments (only `list` and a class declared with `<|..|>` do)".to_string());
                    }
                    if vs.len() != want {
                        return no(name, format!("it takes {want} value argument(s), got {}", vs.len()));
                    }
                }
                if !args.iter().any(Ty::refined) {
                    return Ok(());
                }
                match name.as_str() {
                    "tuple" | "list" => args.iter().try_for_each(|t| self.ann_place(t, module)),
                    "dict" if !args[0].refined() => args.iter().try_for_each(|t| self.ann_place(t, module)),
                    _ => no(name, "value arguments and tags cannot be written inside its type arguments (only inside `list`, `tuple` and the values of `dict`)".to_string()),
                }
            }
        }
    }

    // ── 関数・クラスの宣言 ──────────────────────────────────────────────────────

    /// 関数・メソッドの宣言（型の `<| |>` と前提条件）。`env` は仮引数の値の表。
    pub(super) fn check_fn_decl(&mut self, info: &FnInfo, env: &Env, at: Option<&Span>) {
        let anns = info.params.iter().filter_map(|p| Some((p.ty.clone()?, p.mutable))).chain(info.ret.clone().map(|t| (t, false)));
        // 自動の `__init__` の仮引数はフィールドの型なので、フィールドの宣言で見ている
        for (t, mutable) in anns.filter(|_| !info.generated).collect::<Vec<(Rc<Ty>, bool)>>() {
            self.check_ann(&t, at, &Place { env, params: &info.params, in_type: true, st: None }, mutable);
        }
        for p in info.params.iter().filter(|p| p.variadic && p.ty.as_deref().is_some_and(Ty::refined)) {
            let ty = p.ann.clone().unwrap_or_default();
            self.report(at, ProblemKind::BadPlace { ty, why: "a variadic parameter cannot have value arguments or tags in its type".to_string() });
        }
        let before = self.problems.len();
        for c in &info.conds {
            self.check_cond_decl(c, &Place { env, params: &info.params, in_type: false, st: None });
        }
        if self.problems.len() == before {
            self.check_calls_in(&info.conds, env);
        }
    }

    /// 条件が消える宣言: オーバーロードと `@装飾子`。
    pub(super) fn check_fn_uses(&mut self, info: &FnInfo, overloads: usize, decorated: bool, at: Option<&Span>) {
        if !info.refined() {
            return;
        }
        // 値テンプレートを持つクラスには、自動の `__init__` も並ぶ（呼び出しのほうで、どれが呼ばれるか決まらなければ静的エラー）
        if overloads > 1 && info.name != "__init__" && info.pinned() {
            self.lost(&info.shown, "cannot be overloaded (which overload runs is decided without looking at them)", at);
        }
        if decorated {
            self.lost(&info.shown, "cannot be decorated with `@` (the decorator receives it as a plain function)", at);
        }
    }

    /// クラスのメソッド `info` が、条件を見ない呼び出し（特殊メソッドの暗黙の呼び出し・trait の型を通した呼び出し）で走りうるか。
    pub(super) fn check_method_uses(&mut self, c: &ClassInfo, info: &FnInfo, at: Option<&Span>) {
        if !info.demanding() {
            return;
        }
        if info.name.starts_with("__") && info.name.ends_with("__") && !REFINABLE_DUNDERS.contains(&info.name.as_str()) {
            self.lost(&info.shown, "cannot be a special method that the language calls implicitly", at);
        }
        if let Some(t) = self.trait_declaring(&c.name, &info.name, 0) {
            self.lost(&info.shown, &format!("cannot implement `{t}.{}` (a call through `{t}` would not check them)", info.name), at);
        }
    }

    /// 利用者が書いた `__init__`（本体 `body`）は、クラスの値テンプレートを 1 度ずつ、本体の一番外側で代入する。
    pub(super) fn check_value_inits(&mut self, c: &ClassInfo, info: &FnInfo, body: &[Stmt], at: Option<&Span>) {
        if info.name != "__init__" || info.generated {
            return;
        }
        for n in c.values.iter() {
            let stores = |s: &Stmt| {
                matches!(s, Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, .. }
                    if attr == n && matches!(object.as_ref(), Expr::Ident { name, .. } if name == "self"))
            };
            if body.iter().filter(|s| stores(s)).count() != 1 || nested_store(body, &stores, 0) {
                let hint = format!("assign it exactly once at the top level of `__init__`: `self.{n} = ..`");
                self.report(at, ProblemKind::Undetermined { value: n.clone(), func: info.shown.clone(), hint });
                return;
            }
        }
    }

    /// `class` の基底の trait のうち、メソッド `method` を宣言しているもの。
    pub(super) fn trait_declaring(&self, class: &str, method: &str, depth: u32) -> Option<String> {
        if depth > 32 {
            return None;
        }
        for b in self.reg.class_bases(class)? {
            let head = b.split('[').next().unwrap_or(b);
            if self.reg.trait_methods(head).is_some_and(|m| m.contains_key(method)) {
                return Some(head.to_string());
            }
            if let Some(t) = self.trait_declaring(head, method, depth + 1) {
                return Some(t);
            }
        }
        None
    }

    /// 条件を持つ関数・クラスの、条件が消える使い方。
    pub(super) fn lost(&mut self, func: &str, why: &str, at: Option<&Span>) {
        self.report(at, ProblemKind::Lost { func: func.to_string(), why: why.to_string() });
    }

    /// 関数・クラスを**値として**読む（呼ばずに渡す・束縛する）。値の型は条件を持たない。
    pub(super) fn check_value_use(&mut self, fns: &[Rc<FnInfo>], class: Option<&Rc<ClassInfo>>, at: Option<&Span>) {
        if self.quiet > 0 {
            return;
        }
        let f = fns.iter().find(|f| f.pinned()).map(|f| f.shown.clone());
        let c = class.filter(|c| c.construction_refined()).map(|c| c.name.to_string());
        if let Some(name) = f.or(c) {
            self.lost(&name, "cannot be used as a value (a call through the value would not check them); call it directly", at);
        }
    }
}

/// 本体の入れ子（`if`・ループなど）の中に `stores` の文があるか。
fn nested_store(body: &[Stmt], stores: &dyn Fn(&Stmt) -> bool, depth: u32) -> bool {
    let mut hit = false;
    for s in body {
        hit |= depth > 0 && stores(s);
        crate::stmt_walk::each_subpart(s, &mut |p| {
            if let crate::stmt_walk::StmtPart::Control(b) = p {
                hit |= nested_store(b, stores, depth + 1);
            }
        });
    }
    hit
}
