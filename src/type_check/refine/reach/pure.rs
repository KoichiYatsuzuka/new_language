// type_check/refine/reach/pure.rs — 関数の結果が、引数だけで決まるか（dependent_types_plan.md の 9-3）。
//
// 前提条件 `{is_even(n)}` は、呼ぶ前に `if is_even(n):` で確かめた答えが、呼ばれた側でも同じであることに頼る。同じ引数で違う答えを
// 返しうる関数（書き換わる大域・時刻・ファイルを読む …）では、そう言えない。
//
// 本体の文と式を全部見て、許すと決めた形だけでできているかを調べる（知らない形は許さない）。呼び先もたどる。
//   - 読むもの: 仮引数・自分の変数・変わらない大域（`let` / `const`・enum）。
//   - 書くもの: 自分の変数と、呼ばれた側の補助関数なら `mut` の仮引数（渡すのは自分の変数だけなので、外からは見えない）。
//   - 呼ぶもの: 同じように調べた関数・メソッド・コンストラクタと、下の表の組み込みの関数。関数の値は、何が走るか分からない。
//   - 書かなくても走る特殊メソッドは、式の型に出てくるクラスのもの全部を、呼ぶとみなす。

use std::collections::HashSet;
use std::rc::Rc;

use super::{Frame, FrameKind, Reach, Target, arg_exprs, callee_expr, receiver, written_inits};
use super::super::eval::dotted;
use super::super::flow::Names;
use super::super::sigs::{ClassInfo, FnInfo, Iface, qualify};
use crate::ast::{BinOp, CallArg, DepExpr, Expr, FieldKind, Stmt};
use crate::dep_syntax::shown;
use crate::expr_walk::{self, SubPart};
use crate::module_path::shown_type;
use crate::stmt_walk::{self, StmtPart};
use crate::type_check::names;
use crate::type_check::types::InferredType as T;

/// 結果が引数だけで決まる組み込みの関数。
const PLAIN_BUILTINS: &[&str] = &[
    "len", "range", "enumerate", "zip", "repr", "isinstance", "issubclass", "type", "all", "any", "min", "max", "sum", "sorted", "reversed",
    "abs", "sqrt", "cbrt", "exp", "log", "exp2", "exp10", "log2", "log10", "round", "divmod", "pow", "ord", "chr", "hex", "oct", "bin",
    "ascii", "format", "str", "int", "uint", "float", "complex", "bool", "list", "set", "tuple", "bytes", "frozenset", "slice", "dict",
];

/// そのうち、値の書き方を作るもの（`__str__` も `__repr__` も無いクラスの値は、アドレスが出る）。
const TEXT_BUILTINS: &[&str] = &["repr", "ascii", "format", "str"];

/// これらを捕まえると、スタックやメモリが足りないことまで答えに出る（呼ぶ深さで答えが変わる）。
const TOO_WIDE: &[&str] = &["Exception", "BaseException", "RuntimeError", "RecursionError", "MemoryError", "Error"];

/// 組み込みの関数 `name` の結果が、引数だけで決まるか。
pub(in crate::type_check::refine) fn is_plain_builtin(name: &str) -> bool {
    PLAIN_BUILTINS.contains(&name)
}

/// 関数 1 つの本体を調べた結果。
#[derive(Default)]
pub(super) struct Local {
    /// 引数だけでは決まらない理由
    why: Option<String>,
    /// 走りうる関数
    calls: Vec<Rc<FnInfo>>,
}

impl<'a> Reach<'a> {
    /// 関数 `f` の結果が、引数だけでは決まらない理由。決まるなら `None`。
    pub(in crate::type_check::refine) fn unsteady(&self, f: &Rc<FnInfo>) -> Option<String> {
        let mut seen: HashSet<*const FnInfo> = HashSet::from([Rc::as_ptr(f)]);
        let mut todo = vec![Rc::clone(f)];
        while let Some(g) = todo.pop() {
            let local = self.local(&g);
            if let Some(why) = &local.why {
                return Some(if Rc::ptr_eq(f, &g) { why.clone() } else { format!("it calls `{}`, and {why}", g.shown) });
            }
            todo.extend(local.calls.iter().filter(|h| seen.insert(Rc::as_ptr(h))).cloned());
        }
        None
    }

    fn local(&self, f: &Rc<FnInfo>) -> Rc<Local> {
        if let Some(l) = self.locals.borrow().get(&Rc::as_ptr(f)) {
            return Rc::clone(l);
        }
        let l = Rc::new(self.scan(f));
        self.locals.borrow_mut().insert(Rc::as_ptr(f), Rc::clone(&l));
        l
    }

    fn scan(&self, f: &Rc<FnInfo>) -> Local {
        let no = |why: &str| Local { why: Some(why.to_string()), calls: Vec::new() };
        // 走るのは、実装するクラスのどれかのもの
        if f.open {
            let changes = |k: &&str| names::is_builtin_value_method(k, &f.name);
            if (f.name == "__next__" || ["FileObject", "generator"].iter().any(changes)) && self.of_protocol(f) {
                return no("a file or a generator may implement it");
            }
            return match self.tables.implementers(f) {
                Some(calls) => Local { why: None, calls },
                None => no("an object of another language may implement it"),
            };
        }
        if f.decorated {
            return no("it is decorated with `@`");
        }
        // 自動の `__init__` は、引数をフィールドに入れるだけ
        if f.generated {
            return Local::default();
        }
        let Some(Stmt::FnDef { params, body, is_abstract, .. }) = self.defs.get(&Rc::as_ptr(f)).copied() else {
            return no("its definition cannot be seen from here");
        };
        if *is_abstract {
            // 型スタブ（コンパイル済みのモジュール）: 条件に書いてある関数は、そのモジュールをコンパイルしたときに調べてある
            return match self.asked.of_module.contains(&(f.module.to_string(), f.name.clone())) {
                true => Local::default(),
                false => no("its body cannot be seen from here"),
            };
        }
        let frame = Frame { kind: FrameKind::Fn(&f.name), params, body, alias: false };
        let mut scan = Scan { reach: self, module: &f.module, own: self.globals.own(&f.module, &frame), out: Local::default(), classes: HashSet::new() };
        scan.body(body);
        // 既定値は、関数の外側の名前で計算する
        scan.own = Names::new();
        params.iter().filter_map(|p| p.default.as_ref()).for_each(|e| scan.expr(e));
        scan.out
    }

    /// 型 `t` の値が、番号（`codes.rs`）と型だけでは決まらない理由。`t` は、仮引数・フィールド・大域の変数の型。
    pub(in crate::type_check::refine) fn unclear(&self, t: &T) -> Option<String> {
        let no = |why: &str| Some(format!("a value of type `{t}` {why}"));
        match t {
            T::Int | T::UInt | T::Float | T::Complex | T::Str | T::Bytes | T::Bool | T::None | T::Never => None,
            T::ListOf(e) | T::FixedListOf(e) | T::SetOf(e) | T::FrozenSetOf(e) => self.unclear(e),
            T::DictOf(k, v) | T::Result(k, v) => self.unclear(k).or_else(|| self.unclear(v)),
            T::Tuple(ts) => ts.iter().find_map(|t| self.unclear(t)),
            T::Union(ts) => {
                // `Union[Meter, float]` の `Meter(1.0)` と `1.0` は、同じ番号になる
                if ts.iter().any(|t| matches!(t, T::UInt) || self.new_type(t)) {
                    return no("may be of two types that hold the same contents");
                }
                ts.iter().find_map(|t| self.unclear(t))
            }
            T::Intersection(ts) => ts.iter().find_map(|t| self.unclear(t)),
            T::NamedInstance(n) if self.reg.enum_members(n).is_some() => {
                let mut values: Vec<i128> = self.tables.enums.get(&*shown_type(n)).into_iter().flat_map(|m| m.values().copied()).collect();
                let all = values.len();
                values.sort_unstable();
                values.dedup();
                if values.len() < all { no("may be one of two members with the same value") } else { None }
            }
            // どのクラスのものかは、番号で見分けられる
            T::NamedInstance(n) if self.reg.is_known_trait(n) || self.only_classes(n) => match self.reg.has_class_new_types() {
                true => no("may be of two types that hold the same contents"),
                false => None,
            },
            T::Protocol(n, _) if self.only_classes(n) => self.unclear(&T::NamedInstance(n.clone())),
            T::NamedInstance(n) if names::is_builtin_exception(n) => None,
            T::NamedInstance(n) if self.new_type(t) => self.reg.new_type_original(n).and_then(T::from_ann).and_then(|t| self.unclear(&t)),
            t if self.class_of(t).is_some() => None,
            T::Any | T::Unresolved | T::Protocol(..) => no("may be anything"),
            T::NamedInstance(n) if self.reg.is_protocol(n) => no("may be anything"),
            T::Function { .. } => no("is a function, and what it does is not known"),
            T::IteratorOf(_) => no("gives its elements only once"),
            _ => no("may change at any time"),
        }
    }

    /// protocol の宣言か。
    fn of_protocol(&self, f: &FnInfo) -> bool {
        f.class.as_ref().and_then(|c| self.tables.ifaces.get(c)).is_some_and(|c| c.iface == Some(Iface::Protocol))
    }

    /// protocol `n` の値が、いつも Arrow のクラスのインスタンスか（組み込みの値・ファイル・外部言語のオブジェクトが持たないメンバーがある）。
    fn only_classes(&self, n: &str) -> bool {
        let common = |m: &str| m.starts_with("__") || super::super::effects::is_builtin_method(m);
        !self.tables.foreign && self.reg.protocol(n).is_some_and(|p| !p.fields.is_empty() || !p.methods.iter().all(|m| common(&m.name)))
    }

    /// `new_type` の名前の型か。
    fn new_type(&self, t: &T) -> bool {
        matches!(t, T::NamedInstance(n) if self.reg.new_type_original(n).is_some())
    }

    /// 型の中のどこかに `new_type` があるか。
    pub(in crate::type_check::refine) fn names_new_type(&self, t: &T) -> bool {
        let mut all = Vec::new();
        t.collect_type_names(&mut all);
        all.iter().any(|n| self.reg.new_type_original(n).is_some())
    }

    /// 組み込みの関数・メソッド `name` に型 `t` の値を渡すと、利用者の特殊メソッドが引数だけでは決まらない答えを返しうるなら、その理由。
    pub(in crate::type_check::refine) fn unsteady_in(&self, name: &str, t: &T) -> Option<String> {
        let mut scan = Scan { reach: self, module: "", own: Names::new(), out: Local::default(), classes: HashSet::new() };
        scan.implied(t);
        if TEXT_BUILTINS.contains(&name) {
            scan.text(t);
        }
        scan.out.why.or_else(|| scan.out.calls.iter().find_map(|f| self.unsteady(f)))
    }
}

/// 関数 1 つの本体を歩く。
struct Scan<'r, 'a> {
    reach: &'r Reach<'a>,
    module: &'r str,
    /// 本体が束縛する名前
    own: Names,
    out: Local,
    /// 特殊メソッドを足したクラス
    classes: HashSet<Rc<str>>,
}

impl Scan<'_, '_> {
    fn no(&mut self, why: String) {
        self.out.why.get_or_insert(why);
    }

    fn body(&mut self, body: &[Stmt]) {
        body.iter().for_each(|s| self.stmt(s));
    }

    fn stmt(&mut self, s: &Stmt) {
        if self.out.why.is_some() {
            return;
        }
        match s {
            Stmt::Expr(..) | Stmt::Let(..) | Stmt::Const(..) | Stmt::Mut(..) | Stmt::LetTuple { .. } => {}
            Stmt::Assign { .. } | Stmt::CompoundAssign { .. } | Stmt::AttrAssign { .. } | Stmt::AttrCompoundAssign { .. } | Stmt::Freeze(..) => {}
            Stmt::If { .. } | Stmt::Match { .. } | Stmt::While { .. } | Stmt::For { .. } | Stmt::Block(_) => {}
            Stmt::Return(..) | Stmt::Raise { .. } | Stmt::Break(_) | Stmt::Continue(_) | Stmt::Pass | Stmt::BlockReturn(..) | Stmt::LoopYield(..) => {}
            Stmt::Try { handlers, .. } => {
                for h in handlers {
                    match &h.exc_type {
                        None => return self.no("it catches every exception, also running out of stack".to_string()),
                        Some(t) if TOO_WIDE.contains(&t.as_str()) => return self.no(format!("it catches `{t}`, also when it runs out of stack")),
                        Some(_) => {}
                    }
                }
            }
            Stmt::Static(name, ..) => return self.no(format!("it keeps `{name}` between calls (`static mut`)")),
            Stmt::FnDef { name, .. } | Stmt::GenDef { name, .. } => return self.no(format!("it defines the function `{name}` inside")),
            Stmt::AsyncAssign { .. } => return self.no("it starts an `async` task".to_string()),
            s => return self.no(format!("it uses a statement that is not allowed there ({})", stmt_walk::stmt_kind_of(s))),
        }
        stmt_walk::each_subpart(s, &mut |p| match p {
            StmtPart::Expr(e) | StmtPart::MatchPattern(e) => self.expr(e),
            StmtPart::Control(b) => self.body(b),
            StmtPart::TargetName(n) => {
                if !self.own.contains(n) {
                    self.no(format!("it changes `{n}`"));
                }
            }
            // 自分の束縛（`own`）
            StmtPart::ForTarget(_) | StmtPart::ExceptAlias(_) => {}
            // 上で断った文だけが持つ
            StmtPart::FnBody { .. } | StmtPart::GenBody(_) | StmtPart::AsyncBody(_) | StmtPart::TypeBody(_) => {}
            StmtPart::ProtocolBody(_) | StmtPart::ModuleBody(_) => {}
        });
    }

    fn expr(&mut self, e: &Expr) {
        if self.out.why.is_some() {
            return;
        }
        if self.reach.maybe_python(e) {
            return self.no(format!("it uses a value of Python (`{}`)", shown(e)));
        }
        match self.reach.type_at(e) {
            Some(t) => self.implied(t),
            None if e.node_id().is_some_and(|id| id != 0) => self.any_class(),
            None => {}
        }
        match e {
            Expr::Int(_) | Expr::Float(_) | Expr::ImaginaryLit(_) | Expr::Str(_) | Expr::Bool(_) | Expr::None => return,
            Expr::Ident { name, .. } => return self.name(name, e),
            Expr::LocalVar(name) if name == "args" => return,
            Expr::Call { func, args, .. } => return self.call(func, args),
            Expr::Attr { object, attr, .. } => return self.attr(object, attr, e),
            Expr::BinOp { op: BinOp::RefEq, .. } => return self.no("it compares identities with `===`".to_string()),
            Expr::List(..) | Expr::Tuple(_) | Expr::Set(_) | Expr::Dict(..) | Expr::BinOp { .. } | Expr::UnaryOp { .. } => {}
            Expr::Subscript { .. } | Expr::Slice { .. } | Expr::IsType { .. } | Expr::MustBe { .. } => {}
            Expr::Block { .. } | Expr::IfExpr { .. } | Expr::MatchExpr { .. } | Expr::ForExpr { .. } | Expr::WhileExpr { .. } => {}
            Expr::Cast { object, type_name, .. } => {
                if matches!(type_name.as_str(), "str" | "Any") {
                    match self.reach.type_of(object) {
                        Some(t) => self.text(&t),
                        None => return self.no(format!("the type of `{}` is not known", shown(object))),
                    }
                }
            }
            Expr::Dep(d) if matches!(&**d, DepExpr::Assume { .. }) => {}
            Expr::TemplateInstantiate { .. } | Expr::TraitAccess { .. } | Expr::Dep(_) | Expr::LocalVar(_) => {
                return self.no(format!("it uses `{}`, which is not allowed there", shown(e)));
            }
            Expr::Undefined | Expr::CodeBlock(_) | Expr::MetaInfo(_) | Expr::DebugVar(_) => {
                return self.no("it uses an expression that is not allowed there".to_string());
            }
        }
        expr_walk::each_subpart(e, &mut |p| match p {
            SubPart::Plain(e) | SubPart::Control(e) | SubPart::MatchPattern(e) => self.expr(e),
            SubPart::Body(b) => self.body(b),
            // 自分の束縛（`own`）
            SubPart::ForTarget(_) => {}
        });
    }

    /// 名前を、値として読む。
    fn name(&mut self, name: &str, e: &Expr) {
        if self.own.contains(name) {
            return;
        }
        let tables = self.reach.tables;
        let q = tables.resolve_in(self.module, name);
        if tables.consts.contains_key(&q) || self.is_type(&q) {
            return;
        }
        if tables.fixed.contains_key(&q) {
            return self.brought(e);
        }
        if tables.fns.contains_key(&q) || self.reach.nested.contains(&(self.module.to_string(), name.to_string())) {
            return self.no(format!("it uses the function `{name}` as a value"));
        }
        // 組み込みの型の名前（`isinstance(x, int)`）
        if q == qualify(self.module, name) && T::from_ann(name).is_some_and(|t| !matches!(t, T::NamedInstance(_))) {
            return;
        }
        self.no(format!("it reads `{name}`, which may change"));
    }

    /// クラス・enum・例外の修飾名か。
    fn is_type(&self, q: &str) -> bool {
        self.reach.tables.classes.contains_key(q) || self.reach.reg.enum_members(q).is_some() || names::is_builtin_exception(q)
    }

    /// 本体の外から持ってきた値（大域・フィールド）。
    fn brought(&mut self, e: &Expr) {
        let why = match self.reach.type_of(e) {
            Some(t) => self.reach.unclear(&t),
            None => Some("its type is not known".to_string()),
        };
        if let Some(why) = why {
            self.no(format!("it reads `{}`: {why}", shown(e)));
        }
    }

    fn attr(&mut self, object: &Expr, attr: &str, e: &Expr) {
        let tables = self.reach.tables;
        if let Some(path) = dotted(object).filter(|p| !self.own.contains(p.split('.').next().unwrap_or_default())) {
            // `m.K`
            let q = tables.resolve_in(self.module, &format!("{path}.{attr}"));
            if tables.consts.contains_key(&q) || self.is_type(&q) {
                return;
            }
            if tables.fixed.contains_key(&q) {
                return self.brought(e);
            }
            // `C.K`・`Color.Red`
            if let Some(c) = tables.class_in(self.module, &path) {
                return self.member(c, attr, e);
            }
            if self.is_type(&tables.resolve_in(self.module, &path)) {
                return;
            }
            if matches!(self.reach.type_at(object), Some(T::Namespace(..))) {
                return self.no(format!("it reads `{path}.{attr}`, which may change"));
            }
        }
        self.expr(object);
        match self.reach.type_at(object).and_then(|t| self.reach.class_of(t)) {
            Some(c) => self.member(c, attr, e),
            None => self.brought(e),
        }
    }

    /// クラス `c`（かそのインスタンス）のメンバーを読む。
    fn member(&mut self, c: &ClassInfo, attr: &str, e: &Expr) {
        let Some(f) = c.fields.get(attr) else {
            return self.no(format!("it reads `{}`, which is not a field", shown(e)));
        };
        if matches!(f.kind, FieldKind::StaticMut) {
            return self.no(format!("it reads `{}`, which may change (`static mut`)", shown(e)));
        }
        if self.reach.tables.class_in(&c.module, &f.ty.head()).is_some_and(|d| d.methods.contains_key("__get__")) {
            return self.no(format!("it reads `{}` through a descriptor", shown(e)));
        }
        self.brought(e);
    }

    fn call(&mut self, func: &Expr, args: &[CallArg]) {
        let target = self.reach.target(self.module, func);
        // 呼ぶだけの名前は、値として読むのではない
        if let Expr::Attr { object, .. } | Expr::TraitAccess { object, .. } = callee_expr(func) {
            let path = dotted(object).filter(|p| !self.own.contains(p.split('.').next().unwrap_or_default()));
            let of_name = path.is_some_and(|p| {
                self.reach.tables.class_in(self.module, &p).is_some() || matches!(self.reach.type_at(object), Some(T::Namespace(..)))
            });
            if !of_name {
                self.expr(object);
            }
        }
        args.iter().flat_map(arg_exprs).for_each(|e| self.expr(e));
        match target {
            Target::Fns(fs, bound) => {
                if bound && self.reach.type_at(receiver(func)).is_none() {
                    self.unknown_receiver(func);
                }
                self.out.calls.extend(fs);
            }
            Target::Class(c) => self.out.calls.extend(written_inits(&c).cloned()),
            Target::Builtin(n) if self.reach.builtin_class(&self.reach.tables.resolve_in(self.module, &n)) => {}
            Target::Builtin(n) if n == "print" || is_plain_builtin(&n) => {
                if TEXT_BUILTINS.contains(&n.as_str()) {
                    self.texts(args);
                }
            }
            Target::Method(m) => {
                if m == "format" {
                    self.texts(args);
                }
                if self.reach.type_at(receiver(func)).is_none_or(|t| matches!(t, T::NamedInstance(_))) {
                    self.unknown_receiver(func);
                }
            }
            Target::Builtin(n) => self.no(format!("it calls `{n}`, whose result is not decided by its arguments")),
            Target::Nested(n) => self.no(format!("it calls `{n}`, which is defined inside a function")),
            Target::Value => self.no(format!("it calls `{}`, and which function runs is not known", shown(callee_expr(func)))),
        }
    }

    /// 型の分からない受け手のメソッド: ファイルかジェネレータのものかもしれない。
    fn unknown_receiver(&mut self, func: &Expr) {
        let Expr::Attr { object, attr, .. } = callee_expr(func) else { return };
        if ["FileObject", "generator"].iter().any(|k| names::is_builtin_value_method(k, attr)) && !matches!(self.reach.type_of(object), Some(T::Str)) {
            self.no(format!("it calls `{attr}`, and the type of `{}` is not known", shown(object)));
        }
    }

    fn texts(&mut self, args: &[CallArg]) {
        for a in args.iter().flat_map(arg_exprs) {
            match self.reach.type_of(a) {
                Some(t) => self.text(&t),
                None => self.no(format!("it writes `{}`, whose type is not known, as text", shown(a))),
            }
        }
    }

    /// 型 `t` の値の書き方（`str(x)`）が、中身だけで決まること。
    fn text(&mut self, t: &T) {
        let mut all = Vec::new();
        t.collect_type_names(&mut all);
        for n in all {
            let shows = |c: &Rc<ClassInfo>| c.methods.contains_key("__repr__") || (c.methods.contains_key("__str__") && matches!(t, T::NamedInstance(_)));
            let ok = self.reach.reg.enum_members(&n).is_some()
                || names::is_builtin_exception(&n)
                || self.reach.reg.new_type_original(&n).and_then(T::from_ann).is_some_and(|t| !matches!(t, T::NamedInstance(_)))
                || self.reach.tables.classes.get(&*shown_type(&n)).is_some_and(shows);
            if !ok {
                return self.no(format!("the text of a `{n}` shows its address (define `__repr__`)"));
            }
        }
        if matches!(t, T::Any | T::Unresolved | T::Function { .. } | T::IteratorOf(_) | T::Protocol(..)) {
            self.no(format!("the text of a value of type `{t}` is not known"));
        }
    }

    /// 型 `t` の値を使うと、書かなくても走りうるもの。
    fn implied(&mut self, t: &T) {
        let mut all = Vec::new();
        t.collect_type_names(&mut all);
        for n in all {
            if let Some(c) = self.reach.tables.classes.get(&*shown_type(&n)) {
                self.specials(c);
            } else if self.reach.reg.is_known_trait(&n) || self.reach.reg.is_protocol(&n) {
                self.any_class();
            } else if let Some(o) = self.reach.reg.new_type_original(&n).map(str::to_string) {
                if o != n {
                    self.implied(&T::NamedInstance(o));
                }
            }
        }
        if matches!(t, T::GenericInstance { .. }) {
            if let Some(c) = self.reach.class_of(t) {
                self.specials(c);
            }
        }
    }

    fn any_class(&mut self) {
        let tables = self.reach.tables;
        tables.classes.values().for_each(|c| self.specials(c));
    }

    fn specials(&mut self, c: &Rc<ClassInfo>) {
        if !self.classes.insert(Rc::clone(&c.name)) {
            return;
        }
        let special = |n: &str| n.starts_with("__") && n.ends_with("__") && n != "__init__";
        if self.reach.special_gens.contains(&*c.name) {
            return self.no(format!("`{}` has a special method that is a generator", c.name));
        }
        let mut names: Vec<&String> = c.methods.keys().filter(|n| special(n)).collect();
        names.sort_unstable();
        self.out.calls.extend(names.into_iter().flat_map(|n| c.methods[n].iter().cloned()));
    }
}
