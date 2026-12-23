// type_check/refine/sigs.rs — 依存型の検査が使う、関数・クラスのシグネチャの表。
//
// 鍵は型レジストリと同じ修飾名（メインのプログラムは素の名前、モジュール `a.b` の `f` は `a.b.f`）。レジストリのシグネチャ
// （`FnSig`）は `<| |>` を消した型しか持たないので、構文木から別に集める。

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::build::{mentions, solve_for, At};
use super::ty::{strip_values, TagRef, Ty, TyCache};
use crate::ast::{BinOp, Expr, FieldKind, Param, Stmt, UnaryOp};
use crate::dep_syntax::DepSig;
use crate::type_check::types::InferredType;

/// 仮引数。
#[derive(Debug, Clone)]
pub(crate) struct ParamInfo {
    pub(crate) name: Rc<str>,
    pub(crate) mutable: bool,
    pub(crate) variadic: bool,
    /// 型注釈（書いたまま）
    pub(crate) ann: Option<String>,
    pub(crate) ty: Option<Rc<Ty>>,
    pub(crate) default: Option<Expr>,
}

/// 関数・メソッドのシグネチャ。
#[derive(Debug)]
pub(crate) struct FnInfo {
    /// エラーの文面での呼び名（`dot`・`Mat.row`）
    pub(crate) shown: String,
    pub(crate) name: String,
    pub(crate) params: Vec<ParamInfo>,
    /// 値の引数（`<|N: int|>`）
    pub(crate) values: Vec<String>,
    /// 前提条件（`{..}`）
    pub(crate) conds: Vec<Expr>,
    pub(crate) ret: Option<Rc<Ty>>,
    /// 結果の型の書き方
    pub(crate) ret_ann: Option<String>,
    /// メソッドなら、クラスの修飾名
    pub(crate) class: Option<String>,
    /// `self` を受けない（`static fn`）
    pub(crate) is_static: bool,
    /// 最初の仮引数でクラスを受ける（`class_method fn`）
    pub(crate) is_class_method: bool,
    /// 定義したモジュール（定数を引くのに使う）
    pub(crate) module: Rc<str>,
    /// 本体が `self.x = x` だけの `__init__` なら、（フィールド, 仮引数）の並び。フィールドから自動で作ったものはこの形
    pub(crate) stores: Option<Vec<(String, String)>>,
    /// パーサがフィールドから自動で作った `__init__`
    pub(crate) generated: bool,
    /// 型引数を取る（テンプレート）
    pub(crate) generic: bool,
    /// `@装飾子` が付いている（呼ぶと、この定義ではなく装飾子の返した関数が走る）
    pub(crate) decorated: bool,
}

/// タグの宣言 `tag Sorted by is_sorted`。
#[derive(Debug)]
pub(crate) struct TagInfo {
    /// 書いた名前（モジュールの名前は付けない）
    pub(crate) name: String,
    /// 確かめる関数の、書いた名前
    pub(crate) by: String,
    pub(crate) module: Rc<str>,
}

impl FnInfo {
    /// 呼び出しで照らすもの・結果に付けるものを持つか（値の引数・前提条件・型の `<| |>` とタグ）。
    pub(crate) fn refined(&self) -> bool {
        !self.values.is_empty()
            || !self.conds.is_empty()
            || self.ret.as_deref().is_some_and(Ty::refined)
            || self.params.iter().any(|p| p.ty.as_deref().is_some_and(Ty::refined))
    }

    /// 呼ぶ側が示すもの（前提条件・値の引数・仮引数の型の `<| |>` とタグ）を持つか。結果の型だけのものは含まない。
    pub(crate) fn demanding(&self) -> bool {
        !self.values.is_empty() || !self.conds.is_empty() || self.params.iter().any(|p| p.ty.as_deref().is_some_and(Ty::refined))
    }

    /// 書いた呼び出しでしか使えないか（関数の値・`@装飾子`・オーバーロードにできない・2 節の後半）。結果のタグだけなら、値を通して
    /// 呼んでもタグが付かないだけなので、値にしてよい。
    pub(crate) fn pinned(&self) -> bool {
        self.demanding() || self.ret.as_deref().is_some_and(Ty::has_values)
    }
}

/// クラスのフィールド。
#[derive(Debug)]
pub(crate) struct FieldInfo {
    pub(crate) kind: FieldKind,
    pub(crate) ann: String,
    pub(crate) ty: Rc<Ty>,
}

/// クラス。
#[derive(Debug)]
pub(crate) struct ClassInfo {
    /// 修飾名
    pub(crate) name: Rc<str>,
    /// 値の引数
    pub(crate) values: Vec<String>,
    pub(crate) fields: HashMap<String, FieldInfo>,
    pub(crate) methods: HashMap<String, Vec<Rc<FnInfo>>>,
    pub(crate) module: Rc<str>,
    /// `@装飾子` が付いている
    pub(crate) decorated: bool,
}

impl ClassInfo {
    /// 値の引数のうち、長さがちょうどその値のリストのフィールド（`let xs: list[int]<|N|>`）があるもの。どのインスタンスでも 0 以上。
    pub(super) fn sizes(&self) -> impl Iterator<Item = &String> {
        let is_size = |n: &str| {
            self.fields.values().any(|f| {
                let ty = match &*f.ty {
                    Ty::Tagged(t, _) => t,
                    t => t,
                };
                matches!(ty, Ty::Named { name, values: Some(vs), .. } if name == "list" && matches!(&vs[..], [Expr::Ident { name, .. }] if name == n))
            })
        };
        self.values.iter().filter(move |n| is_size(n))
    }

    /// `C(..)` で照らすものを持つか。
    pub(crate) fn construction_refined(&self) -> bool {
        !self.values.is_empty() || self.methods.get("__init__").is_some_and(|fs| fs.iter().any(|f| f.demanding()))
    }

    /// 値の引数・前提条件・型の `<| |>` とタグを、どこかに書いたか。
    pub(super) fn refined(&self) -> bool {
        !self.values.is_empty() || self.methods.values().flatten().any(|f| f.refined()) || self.fields.values().any(|f| f.ty.refined())
    }
}

/// コンストラクタの、値の引数の決め方。
pub(super) struct Constructor {
    /// 引数から計算するもの（自動の `__init__`）
    pub(super) defs: Vec<(String, Expr)>,
    /// 隠れた引数で受け取るもの
    pub(super) hidden: Vec<String>,
    /// 自動の `__init__` が無い（利用者が書いた `__init__` が `self.N = ..` を代入する）
    pub(super) written: bool,
}

#[derive(Default)]
pub(crate) struct Tables {
    /// 最上位の関数（オーバーロードは並べて持つ）
    pub(crate) fns: HashMap<String, Vec<Rc<FnInfo>>>,
    pub(crate) classes: HashMap<String, Rc<ClassInfo>>,
    /// 整数の定数（`let K = 8`・`const K = 8`・クラスの `const`）
    pub(crate) consts: HashMap<String, i128>,
    /// 型に `<| |>` を書いた最上位の変数（修飾名 → 宣言したモジュールと型）
    pub(crate) globals: HashMap<String, (Rc<str>, Rc<Ty>)>,
    /// モジュールごとの、最上位の名前の引き方
    scopes: HashMap<String, Scope>,
    /// タグ（修飾名）
    pub(crate) tags: HashMap<String, TagInfo>,
    /// 型の文字列を読んだ結果
    tys: RefCell<TyCache>,
    /// 外部言語のモジュールを取り込んでいる。そのオブジェクトのメソッドは、名前だけでは見分けられない
    pub(crate) foreign: bool,
}

/// 実行時に確かめるもの（[`Tables::runtime_checks`]）。
pub(super) struct Checks {
    /// 実行時に読める値（`len(a)`・`q.L`）と、それが等しいはずの式
    pub(super) values: Vec<(Expr, Expr)>,
    /// 値と、付いているはずのタグ
    pub(super) tags: Vec<(Expr, TagRef)>,
    /// 全部読めたか（要素の型・`Option` の中は読めない）
    pub(super) all: bool,
}

/// 値から届く、書き換えられるものの種類（`list` / `dict` / `set` / クラスの名前）。
pub(crate) type Parts = std::collections::BTreeSet<String>;

/// 1 つのモジュールの、最上位の名前の引き方。
///
/// 型レジストリの `NameScope` と同じことを、型検査の前の構文木だけから引く（依存型を消す処理は、型レジストリを作る前に走る）。
#[derive(Default)]
struct Scope {
    /// 宣言した名前・`from m import x` した名前 → 修飾名
    names: HashMap<String, String>,
    /// モジュールの別名 → モジュールの名前
    modules: HashMap<String, String>,
}

/// 修飾名（`module` が空ならメインのプログラム）。
pub(crate) fn qualify(module: &str, name: &str) -> String {
    if module.is_empty() { name.to_string() } else { format!("{module}.{name}") }
}

/// 値の引数の名前。
fn value_names(dep: &Option<Box<DepSig>>) -> Vec<String> {
    dep.iter().flat_map(|d| &d.values).map(|v| v.name.clone()).collect()
}

/// `a and b and c` を分ける（条件ごとに照らすと、外れた条件だけを文面に出せる）。
fn conjuncts(e: &Expr) -> Vec<Expr> {
    match e {
        Expr::BinOp { op: BinOp::And, left, right, .. } => [conjuncts(left), conjuncts(right)].concat(),
        e => vec![e.clone()],
    }
}

fn int_literal(e: &Expr) -> Option<i128> {
    match e {
        Expr::Int(k) => Some(i128::from(*k)),
        Expr::UnaryOp { op: UnaryOp::Neg, operand } => int_literal(operand).map(|k| -k),
        _ => None,
    }
}

/// 本体が `self.x = 仮引数` だけなら、その並び。
fn field_stores(body: &[Stmt]) -> Option<Vec<(String, String)>> {
    let is_self = |e: &Expr| matches!(e, Expr::Ident { name, .. } if name == "self");
    body.iter()
        .filter(|s| !matches!(s, Stmt::Pass))
        .map(|s| match s {
            Stmt::AttrAssign { target: Expr::Attr { object, attr, .. } | Expr::TraitAccess { object, attr, .. }, value: Expr::Ident { name, .. }, .. }
                if is_self(object) =>
            {
                Some((attr.clone(), name.clone()))
            }
            _ => None,
        })
        .collect()
}

/// 利用者が書いた `__init__` の `self.N = 式` のうち、呼ぶ側が計算できるもの（`let` の仮引数と長さの式）を、`N == 式` の条件として
/// 返す。呼び出し `M(2, 3)` から `N` が決まる（本体の代入と合うかは `flow` が照らす）。
fn written_values(values: &[String], params: &[ParamInfo], body: &[Stmt]) -> Vec<Expr> {
    let known = |n: &str| params.iter().any(|p| !p.mutable && !p.variadic && *p.name == *n);
    let at = At(crate::token::Span::unknown());
    body.iter()
        .filter_map(|s| match s {
            Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value, .. } if values.contains(attr) => {
                let to_self = matches!(object.as_ref(), Expr::Ident { name, .. } if name == "self");
                (to_self && computable(value, &known)).then(|| at.bin(BinOp::Eq, at.ident(attr), value.clone()))
            }
            _ => None,
        })
        .collect()
}

/// 整数リテラル・`known` の名前・その長さと、その四則だけの式か。
fn computable(e: &Expr, known: &dyn Fn(&str) -> bool) -> bool {
    let name = |e: &Expr| matches!(e, Expr::Ident { name, .. } if known(name));
    match e {
        Expr::Int(_) => true,
        Expr::Ident { .. } => name(e),
        Expr::UnaryOp { op: UnaryOp::Neg, operand } => computable(operand, known),
        Expr::BinOp { op: BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::FloorDiv | BinOp::Mod, left, right, .. } => {
            computable(left, known) && computable(right, known)
        }
        Expr::Call { func, args, .. } => {
            matches!((func.as_ref(), &args[..]), (Expr::Ident { name: f, .. }, [crate::ast::CallArg::Positional(x)]) if f == "len" && name(x))
        }
        _ => false,
    }
}

/// 取り込む Arrow のモジュールの名前と本体を、1 度ずつ `f` に渡す。
fn for_each_module(stmts: &[Stmt], seen: &mut HashSet<String>, f: &mut dyn FnMut(&str, &[Stmt], &mut HashSet<String>)) {
    for st in stmts {
        if let Stmt::Import { module: path, body, lang, .. } | Stmt::FromImport { module: path, body, lang, .. } = st {
            let key = path.join(".");
            if crate::module_path::is_arrow_source_lang(lang) && !key.is_empty() && seen.insert(key.clone()) {
                f(&key, body, seen);
            }
        }
    }
}

impl Tables {
    /// プログラム（とそこから取り込むモジュール）の最上位の宣言を集める。
    pub(crate) fn collect(stmts: &[Stmt]) -> Self {
        let mut t = Tables::default();
        // 型の中の名前がタグかどうかは、全部のモジュールのタグを集めてから分かる
        t.collect_names("", stmts, &mut HashSet::new());
        t.collect_module("", stmts, &mut HashSet::new());
        t.drop_unusable_inits();
        t
    }

    /// 利用者が `__init__` を書いたクラスの自動の `__init__` は、値の引数を引数から計算できるときだけ残す（計算できないと、呼ぶ側が
    /// 値を渡す隠れた引数が要り、書いた `__init__` と見分けられない）。
    fn drop_unusable_inits(&mut self) {
        let at = At(crate::token::Span::unknown());
        let drop: Vec<String> = self
            .classes
            .iter()
            .filter(|(_, c)| !c.values.is_empty() && c.methods.get("__init__").is_some_and(|fs| fs.iter().any(|f| !f.generated)))
            .filter(|(_, c)| !self.constructor(c, &at).hidden.is_empty())
            .map(|(n, _)| n.clone())
            .collect();
        for n in drop {
            if let Some(c) = self.classes.get_mut(&n).and_then(Rc::get_mut) {
                c.methods.entry("__init__".to_string()).or_default().retain(|f| !f.generated);
            }
        }
    }

    fn collect_names(&mut self, module: &str, stmts: &[Stmt], seen: &mut HashSet<String>) {
        let mut scope = Scope::default();
        for st in stmts {
            match st {
                Stmt::Import { bind: Some(b), .. } => {
                    scope.modules.insert(b.name.clone(), b.module.join("."));
                }
                Stmt::FromImport { module: path, names, .. } => {
                    for (orig, alias) in names {
                        scope.names.insert(alias.as_ref().unwrap_or(orig).clone(), format!("{}.{orig}", path.join(".")));
                    }
                }
                Stmt::FnDef { name, .. } | Stmt::ClassDef { name, .. } => {
                    scope.names.insert(name.clone(), qualify(module, name));
                }
                Stmt::TagDef { name, by, .. } => {
                    scope.names.insert(name.clone(), qualify(module, name));
                    self.tags.insert(qualify(module, name), TagInfo { name: name.clone(), by: by.clone(), module: Rc::from(module) });
                }
                _ => {}
            }
        }
        self.scopes.insert(module.to_string(), scope);
        for_each_module(stmts, seen, &mut |key, body, seen| self.collect_names(key, body, seen));
    }

    fn collect_module(&mut self, module: &str, stmts: &[Stmt], seen: &mut HashSet<String>) {
        let module: Rc<str> = Rc::from(module);
        for st in stmts {
            match st {
                Stmt::FnDef { name, .. } => {
                    let info = Rc::new(self.fn_info(st, &module, None));
                    self.fns.entry(qualify(&module, name)).or_default().push(info);
                }
                Stmt::ClassDef { name, body, .. } => {
                    let info = Rc::new(self.class_info(st, name, body, &module));
                    self.classes.insert(qualify(&module, name), info);
                }
                Stmt::Let(name, ann, e, _) | Stmt::Const(name, ann, e, _) | Stmt::Mut(name, ann, e, _) => {
                    if let Some(k) = int_literal(e).filter(|_| !matches!(st, Stmt::Mut(..))) {
                        self.consts.insert(qualify(&module, name), k);
                    }
                    if let Some(ty) = ann.as_ref().and_then(|a| self.refined_ty(&module, a)) {
                        self.globals.insert(qualify(&module, name), (Rc::clone(&module), ty));
                    }
                }
                // 外部言語のモジュールの宣言（型スタブ）は見ない。中のオブジェクトは、Arrow の知らない所で書き換わる
                Stmt::Import { lang, .. } | Stmt::FromImport { lang, .. } if !crate::module_path::is_arrow_source_lang(lang) => {
                    self.foreign = true;
                }
                _ => {}
            }
        }
        for_each_module(stmts, seen, &mut |key, body, seen| self.collect_module(key, body, seen));
    }

    /// クラスの宣言 `def` を足す（メタ関数の展開の途中で、まだ前の文に入っていないクラス）。クラスでなければ `None`。
    pub(super) fn add_class(&mut self, def: &Stmt) -> Option<Rc<ClassInfo>> {
        let Stmt::ClassDef { name, body, .. } = def else { return None };
        self.scopes.entry(String::new()).or_default().names.insert(name.clone(), name.clone());
        let info = Rc::new(self.class_info(def, name, body, &Rc::from("")));
        self.classes.insert(name.clone(), Rc::clone(&info));
        Some(info)
    }

    /// 修飾名 `q` のものを、モジュール `module` の中で指す名前（`from m import is_sorted as ok` なら `ok`）。
    pub(super) fn name_for(&self, module: &str, q: &str) -> Option<String> {
        let scope = self.scopes.get(module)?;
        scope.names.keys().filter(|n| self.resolve_in(module, n) == q).min().cloned()
    }

    // ── 型の文字列 ──────────────────────────────────────────────────────────────

    /// モジュール `module` に書いた型注釈の構造。
    pub(crate) fn ty(&self, module: &str, ann: &str) -> Rc<Ty> {
        if self.tags.is_empty() {
            return self.tys.borrow_mut().get(ann);
        }
        // 同じ綴りでも、モジュールが違えば別のタグでありうる
        let written = self.tys.borrow_mut().get(ann);
        let key = format!("{module}\n{ann}");
        if let Some(t) = self.tys.borrow().known(&key) {
            return t;
        }
        let t = written.with_tags(&|n| Some(self.resolve_in(module, n)).filter(|q| self.tags.contains_key(q)));
        self.tys.borrow_mut().put(key, t)
    }

    /// 照らすもの（値の引数・タグ）を持つ型注釈なら、その構造。
    pub(crate) fn refined_ty(&self, module: &str, ann: &str) -> Option<Rc<Ty>> {
        (ann.contains("<|") || !self.tags.is_empty()).then(|| self.ty(module, ann)).filter(|t| t.refined())
    }

    /// 型検査が見る型注釈（`<| |>` とタグを消したもの）。
    pub(crate) fn core_ann<'s>(&self, module: &str, ann: &'s str) -> Cow<'s, str> {
        match self.tags.is_empty() {
            true => strip_values(ann),
            false => match self.ty(module, ann) {
                t if t.first_tag().is_some() => Cow::Owned(t.head()),
                _ => strip_values(ann),
            },
        }
    }

    // ── タグ ────────────────────────────────────────────────────────────────────

    /// モジュール `module` の中で `written` と書いたタグ（修飾名と宣言）。
    pub(crate) fn tag_in(&self, module: &str, written: &str) -> Option<(String, &TagInfo)> {
        if self.tags.is_empty() {
            return None;
        }
        let q = self.resolve_in(module, written);
        self.tags.get(&q).map(|t| (q, t))
    }

    /// タグを確かめる関数。使えないものなら、その理由。
    pub(crate) fn tag_test(&self, t: &TagInfo) -> Result<&Rc<FnInfo>, String> {
        let by = &t.by;
        let q = self.resolve_in(&t.module, by);
        let f = match self.fns.get(&q).map(|fs| &fs[..]) {
            Some([f]) => f,
            Some(_) => return Err(format!("`{by}` is overloaded; the test of a tag must be a single function")),
            None => return Err(format!("`{by}` is not a top-level `fn` of an Arrow module")),
        };
        let one = matches!(&f.params[..], [p] if !p.mutable && !p.variadic);
        if !one || f.ret_ann.as_deref() != Some("bool") {
            return Err(format!("`{by}` must take one `let` parameter and return `bool`"));
        }
        if f.generic || f.refined() {
            return Err(format!("`{by}` must be a plain function (no type parameters, value parameters, precondition or tags)"));
        }
        // 確認用の入口（`super::lower`）は、タグのモジュールの中で同じ型を書く
        let of = f.params[0].ann.as_deref().unwrap_or_default();
        if let Some(n) = self.other_type_names(of, &f.module, &t.module) {
            return Err(format!("`{by}` takes `{of}`, but `{n}` is not the same type in this module; import it, or declare the tag next to `{by}`"));
        }
        Ok(f)
    }

    /// 型 `ann` の中の名前のうち、モジュール `from` と `to` で違うものを指すもの。
    fn other_type_names(&self, ann: &str, from: &str, to: &str) -> Option<String> {
        let words = ann.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).filter(|w| !w.is_empty());
        let declared = |m: &str, w: &str| {
            let head = w.split('.').next().unwrap_or(w);
            self.scopes.get(m).is_some_and(|s| s.names.contains_key(head) || s.modules.contains_key(head))
        };
        words
            .filter(|_| from != to)
            .filter(|w| declared(from, w) || declared(to, w))
            .find(|w| self.resolve_in(from, w) != self.resolve_in(to, w))
            .map(str::to_string)
    }

    /// 関数 `f` が確かめるタグの修飾名。
    pub(crate) fn tested_by(&self, f: &Rc<FnInfo>) -> Vec<&str> {
        let tests = |t: &TagInfo| self.tag_test(t).is_ok_and(|g| Rc::ptr_eq(f, g));
        let mut out: Vec<&str> = self.tags.iter().filter(|(_, t)| tests(t)).map(|(q, _)| q.as_str()).collect();
        out.sort_unstable();
        out
    }

    /// 修飾名 `q` が、Arrow のモジュールのものでないか（外部言語のモジュールの宣言は、表に載せない）。
    pub(super) fn is_foreign(&self, q: &str) -> bool {
        self.foreign && q.rsplit_once('.').is_some_and(|(m, _)| !self.scopes.contains_key(m))
    }

    /// モジュール `module` で書いた型 `t` の値から届く、書き換えられるものの種類。
    pub(super) fn parts(&self, module: &str, t: &InferredType) -> Option<Rc<Parts>> {
        let mut out = Parts::new();
        self.add_parts(module, t, &mut out).then(|| Rc::new(out))
    }

    fn add_parts(&self, module: &str, t: &InferredType, out: &mut Parts) -> bool {
        use InferredType as T;
        match t {
            T::Int | T::UInt | T::Float | T::Complex | T::Str | T::Bytes | T::Bool | T::None => true,
            T::ListOf(e) | T::FixedListOf(e) | T::ListLikeOf(e) => {
                out.insert("list".to_string());
                self.add_parts(module, e, out)
            }
            T::SetOf(e) | T::FrozenSetOf(e) => {
                out.insert("set".to_string());
                self.add_parts(module, e, out)
            }
            T::DictOf(k, v) => {
                out.insert("dict".to_string());
                self.add_parts(module, k, out) && self.add_parts(module, v, out)
            }
            T::Tuple(ts) | T::Union(ts) => ts.iter().all(|t| self.add_parts(module, t, out)),
            T::NamedInstance(_) | T::GenericInstance { .. } => {
                let Some(c) = self.class_in(module, &t.to_string()) else { return false };
                // `let` / `const` のフィールドの中身は書き換えられない
                let mutable = |f: &&FieldInfo| !matches!(f.kind, FieldKind::Let | FieldKind::Const);
                !out.insert(c.name.to_string())
                    || c.fields.values().filter(mutable).all(|f| {
                        InferredType::from_ann(&self.core_ann(&c.module, &f.ann)).is_some_and(|t| self.add_parts(&c.module, &t, out))
                    })
            }
            _ => false,
        }
    }

    // ── 名前 ──────────────────────────────────────────────────────────────────

    /// モジュール `module` の中で `written`（`Mat`・`m.Mat`・`Mat[m.Tag]`）と書いた名前の修飾名。
    pub(crate) fn resolve_in(&self, module: &str, written: &str) -> String {
        let mut out = String::with_capacity(written.len());
        let mut rest = written;
        while !rest.is_empty() {
            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.')).unwrap_or(rest.len());
            if end > 0 {
                out.push_str(&self.resolve_word(module, &rest[..end]));
            }
            let next = rest[end..].chars().next().map_or(0, char::len_utf8);
            out.push_str(&rest[end..end + next]);
            rest = &rest[end + next..];
        }
        out
    }

    fn resolve_word(&self, module: &str, word: &str) -> String {
        let (mut module, mut word) = (module.to_string(), word.to_string());
        // 再エクスポート（`from core import x` した名前を、さらに取り込む）をたどる
        for _ in 0..16 {
            let Some(scope) = self.scopes.get(&module) else { break };
            let (head, tail) = word.split_once('.').map_or((word.as_str(), None), |(h, t)| (h, Some(t)));
            let next = match (scope.names.get(head), scope.modules.get(head), tail) {
                (Some(q), _, None) => q.clone(),
                (_, Some(m), Some(t)) => format!("{m}.{t}"),
                // `from pkg import sub` した `sub.x`
                (Some(q), None, Some(t)) => format!("{q}.{t}"),
                _ => return qualify(&module, &word),
            };
            // いちばん長いモジュールの名前で、続きを引く
            let split = next.match_indices('.').map(|(i, _)| i).filter(|i| self.scopes.contains_key(&next[..*i])).next_back();
            let Some(i) = split else { return next };
            let (m, w) = (next[..i].to_string(), next[i + 1..].to_string());
            if m == module && w == word {
                return next;
            }
            (module, word) = (m, w);
        }
        qualify(&module, &word)
    }

    /// モジュール `module` の中で `written` と書いたクラス。
    pub(crate) fn class_in(&self, module: &str, written: &str) -> Option<&Rc<ClassInfo>> {
        self.instance(&self.classes, module, written)
    }

    /// モジュール `module` の中で `written`（`last`・`m.last`・`last[int]`）と書いた最上位の関数。
    pub(crate) fn fns_in(&self, module: &str, written: &str) -> Option<&Vec<Rc<FnInfo>>> {
        self.instance(&self.fns, module, written)
    }

    /// 具体化（`last[Tag]`）は、テンプレートのあるモジュールに、書いたままの型引数の名前で置かれる（`meta_expand` の `monomorph`）。
    /// テンプレートの定義の中の `last[T]` は具体化されないので、テンプレートそのもの（照らすことは同じ）。
    fn instance<'t, T>(&self, all: &'t HashMap<String, T>, module: &str, written: &str) -> Option<&'t T> {
        all.get(&self.resolve_in(module, written)).or_else(|| {
            let (base, args) = written.split_at(written.find('[')?);
            let base = self.resolve_in(module, base);
            all.get(&format!("{base}{args}")).or_else(|| all.get(&*base))
        })
    }

    // ── 値の引数を実行時に求める式 ──────────────────────────────────────────────

    /// 仮引数の型が求めること。
    pub(super) fn runtime_checks(&self, f: &FnInfo, at: &At) -> Checks {
        let mut out = Checks { values: Vec::new(), tags: Vec::new(), all: true };
        for p in &f.params {
            if let Some(t) = p.ty.as_deref().filter(|t| t.refined()) {
                match p.variadic {
                    true => out.all = false,
                    false => self.add_checks(t, at.ident(&p.name), &f.module, at, &mut out),
                }
            }
        }
        out
    }

    /// 値の式 `path` が型 `t` のものだと言うために確かめること（[`Self::runtime_checks`]）。
    pub(super) fn value_checks(&self, t: &Ty, path: Expr, module: &str, at: &At) -> Checks {
        let mut out = Checks { values: Vec::new(), tags: Vec::new(), all: true };
        self.add_checks(t, path, module, at, &mut out);
        out
    }

    fn add_checks(&self, t: &Ty, path: Expr, module: &str, at: &At, out: &mut Checks) {
        match t {
            Ty::Plain(_) | Ty::Union(_) => out.all &= !t.refined(),
            Ty::Intersection(ts) => ts.iter().for_each(|t| self.add_checks(t, at.copy(&path), module, at, out)),
            Ty::Tagged(t, tags) => {
                // 長さなどを先に確かめる
                self.add_checks(t, at.copy(&path), module, at, out);
                out.tags.extend(tags.iter().map(|g| (at.copy(&path), g.clone())));
            }
            Ty::Named { name, args, values } => {
                if let Some(vs) = values {
                    if name == "list" {
                        out.values.extend(vs.first().map(|e| (at.len(at.copy(&path)), e.clone())));
                    } else if let Some(c) = self.class_in(module, &t.head()) {
                        out.values.extend(c.values.iter().zip(vs).map(|(n, e)| (at.attr(at.copy(&path), n), e.clone())));
                    }
                }
                if name != "tuple" {
                    out.all &= !args.iter().any(Ty::refined);
                    return;
                }
                for (i, t) in args.iter().enumerate().filter(|(_, t)| t.refined()) {
                    self.add_checks(t, at.index(at.copy(&path), i), module, at, out);
                }
            }
        }
    }

    /// 値の引数 `names` のうち、引数から計算できるものと、その式。後のものは前のものを使ってよい。
    pub(super) fn definitions(&self, f: &FnInfo, names: &[String], at: &At) -> Vec<(String, Expr)> {
        let mut pairs = self.runtime_checks(f, at).values;
        // `{n == N}`: 前提条件が値の引数を決める
        for c in &f.conds {
            if let Expr::BinOp { op: BinOp::Eq, left, right, .. } = c {
                pairs.push((at.copy(left), (**right).clone()));
                pairs.push((at.copy(right), (**left).clone()));
            }
        }
        let mut out: Vec<(String, Expr)> = Vec::new();
        let open = |out: &[(String, Expr)], e: &Expr| -> Vec<&String> {
            names.iter().filter(|n| !out.iter().any(|(m, _)| m == *n) && mentions(e, n)).collect()
        };
        loop {
            let next = pairs.iter().find_map(|(path, e)| match open(&out, e)[..] {
                [n] if open(&out, path).is_empty() => solve_for(at, n, e, at.copy(path)).map(|d| (n.clone(), d)),
                _ => None,
            });
            match next {
                Some(d) => out.push(d),
                None => return out,
            }
        }
    }

    /// クラス `c` のコンストラクタが、値の引数をどう決めるか。
    pub(super) fn constructor(&self, c: &ClassInfo, at: &At) -> Constructor {
        let inits = c.methods.get("__init__").map_or(&[][..], |fs| &fs[..]);
        match inits.iter().find(|f| f.generated) {
            Some(f) => {
                let defs = self.definitions(f, &c.values, at);
                let hidden = c.values.iter().filter(|n| !defs.iter().any(|(m, _)| m == *n)).cloned().collect();
                Constructor { defs, hidden, written: false }
            }
            None if inits.is_empty() => Constructor { defs: Vec::new(), hidden: c.values.clone(), written: false },
            None => Constructor { defs: Vec::new(), hidden: Vec::new(), written: true },
        }
    }

    /// 関数 `f` の値の引数のうち、引数から計算できないもの（最上位の関数は、呼ぶ側から隠れた引数で受け取る）。
    pub(super) fn hidden_values(&self, f: &FnInfo) -> Vec<String> {
        let defs = self.definitions(f, &f.values, &At(crate::token::Span::unknown()));
        f.values.iter().filter(|n| !defs.iter().any(|(m, _)| m == *n)).cloned().collect()
    }

    /// 関数の定義（[`Stmt::FnDef`]）のシグネチャ。
    pub(crate) fn fn_info(&self, def: &Stmt, module: &Rc<str>, class: Option<&str>) -> FnInfo {
        let Stmt::FnDef { name, params, return_type, is_static, is_class_method, body, dep, src, template_params, decorators, .. } = def else {
            unreachable!("fn_info is called with a function definition");
        };
        // `m.Box[a.Tag]` → `Box[a.Tag]`
        let short = class.map(|c| &c[c[..c.find('[').unwrap_or(c.len())].rfind('.').map_or(0, |i| i + 1)..]);
        // 文面では、具体化もテンプレートの名前で出す（定義と具体化で同じエラーを 1 つにまとめるため）
        let shown = match short {
            Some(c) => format!("{}.{name}", crate::template_subst::display_name(c)),
            None => crate::template_subst::display_name(name).to_string(),
        };
        FnInfo {
            shown,
            name: name.clone(),
            params: params.iter().map(|p| self.param_info(p, module, short)).collect(),
            values: value_names(dep),
            conds: dep.as_ref().and_then(|d| d.cond.as_ref()).map(conjuncts).unwrap_or_default(),
            ret: return_type.as_ref().map(|t| self.ty_in(t, module, short)),
            ret_ann: return_type.clone(),
            class: class.map(str::to_string),
            is_static: *is_static,
            is_class_method: *is_class_method,
            module: Rc::clone(module),
            stores: if name == "__init__" { field_stores(body) } else { None },
            generated: name == "__init__" && src.is_none(),
            generic: !template_params.is_empty(),
            decorated: !decorators.is_empty(),
        }
    }

    /// 型注釈。クラスの中なら、`Self` をクラスの名前（`class`）で読む。
    fn ty_in(&self, ann: &str, module: &str, class: Option<&str>) -> Rc<Ty> {
        let t = self.ty(module, ann);
        match class.filter(|_| ann.contains("Self")) {
            Some(c) => Rc::new(t.with_self(c)),
            None => t,
        }
    }

    fn param_info(&self, p: &Param, module: &str, class: Option<&str>) -> ParamInfo {
        ParamInfo {
            name: Rc::from(p.name.as_str()),
            mutable: p.mutable,
            variadic: p.variadic,
            ann: p.type_ann.clone(),
            ty: p.type_ann.as_ref().map(|t| self.ty_in(t, module, class)),
            default: p.default.clone(),
        }
    }

    fn class_info(&mut self, def: &Stmt, name: &str, body: &[Stmt], module: &Rc<str>) -> ClassInfo {
        let Stmt::ClassDef { dep, decorators, .. } = def else { unreachable!("class_info is called with a class definition") };
        let qualified = qualify(module, name);
        let name_of_class = name;
        let mut fields = HashMap::new();
        let mut methods: HashMap<String, Vec<Rc<FnInfo>>> = HashMap::new();
        for st in body {
            match st {
                Stmt::Field { name, kind, type_ann, default, .. } => {
                    if let (FieldKind::Const, Some(k)) = (kind, default.as_ref().and_then(int_literal)) {
                        self.consts.insert(format!("{qualified}.{name}"), k);
                    }
                    let ty = self.ty_in(type_ann, module, Some(name_of_class));
                    fields.insert(name.clone(), FieldInfo { kind: kind.clone(), ann: type_ann.clone(), ty });
                }
                Stmt::FnDef { name, body, .. } => {
                    let mut info = self.fn_info(st, module, Some(&qualified));
                    if name == "__init__" && !info.generated {
                        info.conds.extend(written_values(&value_names(dep), &info.params, body));
                    }
                    let info = Rc::new(info);
                    methods.entry(name.clone()).or_default().push(info);
                }
                _ => {}
            }
        }
        let (name, values, decorated) = (Rc::from(qualified.as_str()), value_names(dep), !decorators.is_empty());
        ClassInfo { name, values, fields, methods, module: Rc::clone(module), decorated }
    }
}
