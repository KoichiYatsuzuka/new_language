// type_check/refine/sigs.rs — 依存型の検査が使う、関数・クラスのシグネチャの表。
//
// 鍵は型レジストリと同じ修飾名（メインのプログラムは素の名前、モジュール `a.b` の `f` は `a.b.f`）。レジストリのシグネチャ
// （`FnSig`）は `<| |>` を消した型しか持たないので、構文木から別に集める。

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

mod names;
mod plan;
mod traits;
mod values;

pub(crate) use names::qualify;
pub(crate) use traits::{field_name, trait_key, Derived, Fields, Iface};
pub(crate) use values::{ValueTy, Values};
use names::{NameTable, Scope};
use traits::{settle, write_out, TraitDecl};
pub(super) use plan::{Def, Each, Hidden};
pub(super) use values::Same;
use values::written_values;

use super::build::At;
use super::ty::{strip_values, TagRef, Ty, TyCache};
use crate::ast::{BinOp, DepSig, Expr, FieldKind, Param, Stmt, UnaryOp, ValueParam};
use crate::module_path::type_module_name;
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
    /// 値テンプレート（`<|N: int|>`）
    pub(crate) values: Values,
    /// 前提条件（`{..}`）
    pub(crate) conds: Vec<Expr>,
    /// 利用者が書いた `__init__` の `self.N = 式`（クラスの値テンプレート `N` と、呼ぶ側が計算できる式）
    pub(crate) sets: Vec<(String, Expr)>,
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
    /// 関数の中で定義した
    pub(crate) nested: bool,
    /// 値テンプレートのうち、本体が実行時に読むもの
    pub(crate) reads: HashSet<String>,
    /// trait・protocol の宣言（走るのは、値のクラスの同じ名前のメソッド）
    pub(crate) open: bool,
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
    /// 宣言のうち、型引数に依らないもの（型と値テンプレートは空にする）。
    fn outline(&self) -> FnInfo {
        FnInfo {
            shown: self.shown.clone(),
            name: self.name.clone(),
            params: Vec::new(),
            values: Values::default(),
            conds: self.conds.clone(),
            sets: Vec::new(),
            ret: None,
            ret_ann: None,
            class: self.class.clone(),
            is_static: self.is_static,
            is_class_method: self.is_class_method,
            module: Rc::clone(&self.module),
            stores: None,
            generated: self.generated,
            generic: self.generic,
            decorated: self.decorated,
            nested: self.nested,
            reads: self.reads.clone(),
            open: self.open,
        }
    }

    /// 計算できない値テンプレートの値を、呼ぶ側から隠れた引数で受け取れるか。
    pub(super) fn receives(&self) -> bool {
        self.class.is_none() && !self.nested && !self.params.iter().any(|p| p.variadic)
    }

    /// 値テンプレート `n` の、型検査が見る型注釈。
    pub(super) fn value_type(&self, n: &str) -> &str {
        self.values.ty(n).map_or("int", |t| &t.core)
    }

    /// 呼び出しで照らすもの・結果に付けるものを持つか（値テンプレート・前提条件・型の `<| |>` とタグ）。
    pub(crate) fn refined(&self) -> bool {
        !self.values.is_empty()
            || !self.conds.is_empty()
            || self.ret.as_deref().is_some_and(Ty::refined)
            || self.params.iter().any(|p| p.ty.as_deref().is_some_and(Ty::refined))
    }

    /// 呼ぶ側が示すもの（前提条件・値テンプレート・仮引数の型の `<| |>` とタグ）を持つか。結果の型だけのものは含まない。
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

/// クラス（か trait・protocol）のメンバーの表。
#[derive(Debug)]
pub(crate) struct ClassInfo {
    /// 修飾名
    pub(crate) name: Rc<str>,
    /// 宣言の名前（モジュールの名前を付けない。具体化なら `Box[__main__.Tag]`）
    pub(crate) written: Rc<str>,
    pub(crate) values: Values,
    /// 自身のものと、trait から継いだもの
    pub(crate) fields: Fields,
    pub(crate) methods: HashMap<String, Vec<Rc<FnInfo>>>,
    pub(crate) module: Rc<str>,
    /// `@装飾子` が付いている
    pub(crate) decorated: bool,
    /// trait・protocol なら、どちらか
    pub(crate) iface: Option<Iface>,
    /// 実装する trait の修飾名
    pub(crate) bases: Vec<Rc<str>>,
    /// 基底に書いて決めた、trait の値テンプレート
    pub(crate) derived: Vec<Derived>,
}

impl ClassInfo {
    /// 値テンプレート `name`（自身のものか、trait のもの）の型。
    pub(crate) fn value_ty(&self, name: &str) -> Option<&ValueTy> {
        self.values.ty(name).or_else(|| self.derived.iter().find(|d| d.name == name).map(|d| &d.ty))
    }

    /// 修飾名 `name` のものか、それを実装するクラスか。
    pub(crate) fn is_a(&self, name: &str) -> bool {
        *self.name == *name || self.bases.iter().any(|b| **b == *name)
    }

    /// 値テンプレートのうち、長さがちょうどその値のリストがフィールドの型にあるもの（`let xs: list[int]<|N|>`・
    /// `let rows: list[list[float]<|C|>]<|R|>`）。どのインスタンスでも 0 以上。
    pub(super) fn sizes(&self) -> impl Iterator<Item = &String> {
        fn sized(t: &Ty, n: &str) -> bool {
            match t {
                Ty::Named { name, args, values } => {
                    let exact = |vs: &Vec<Expr>| matches!(&vs[..], [Expr::Ident { name, .. }] if name == n);
                    (name == "list" && values.as_ref().is_some_and(exact)) || args.iter().any(|t| sized(t, n))
                }
                Ty::Union(ts) | Ty::Intersection(ts) => ts.iter().any(|t| sized(t, n)),
                Ty::Tagged(t, _) => sized(t, n),
                Ty::Plain(_) => false,
            }
        }
        self.values.iter().filter(move |n| self.fields.values().any(|f| sized(&f.ty, n)))
    }

    /// `C(..)` で照らすものを持つか。
    pub(crate) fn construction_refined(&self) -> bool {
        !self.values.is_empty() || self.methods.get("__init__").is_some_and(|fs| fs.iter().any(|f| f.demanding()))
    }

    /// 値テンプレート・前提条件・型の `<| |>` とタグを、どこかに書いたか。
    pub(super) fn refined(&self) -> bool {
        let values = !self.values.is_empty() || !self.derived.is_empty();
        values || self.methods.values().flatten().any(|f| f.refined()) || self.fields.values().any(|f| f.ty.refined())
    }
}

#[derive(Default)]
pub(crate) struct Tables {
    /// 最上位の関数（オーバーロードは並べて持つ）
    pub(crate) fns: HashMap<String, Vec<Rc<FnInfo>>>,
    pub(crate) classes: HashMap<String, Rc<ClassInfo>>,
    /// 整数の定数（`let K = 8`・`const K = 8`・クラスの `const`）
    pub(crate) consts: HashMap<String, i128>,
    /// 整数のリテラルのほかの、変わらない大域（最上位の `let` / `const`・クラスの `const`）
    pub(crate) fixed: HashMap<String, Fixed>,
    /// 最上位の enum のメンバーの値
    pub(crate) enums: HashMap<String, HashMap<String, i128>>,
    /// 型に `<| |>` を書いた最上位の変数（修飾名 → 宣言したモジュールと型）
    pub(crate) globals: HashMap<String, (Rc<str>, Rc<Ty>)>,
    /// モジュールごとの、最上位の名前の引き方
    names: NameTable,
    /// タグ（修飾名）
    pub(crate) tags: HashMap<String, TagInfo>,
    /// 型引数を取るクラス（テンプレートの定義。具体化 `Box[int]` は含まない）・trait・protocol と、その型引数の名前
    templates: HashMap<String, Vec<String>>,
    /// trait（修飾名）
    traits: HashMap<String, TraitDecl>,
    /// trait・protocol（修飾名）の、その型の値のメンバー
    pub(crate) ifaces: HashMap<String, Rc<ClassInfo>>,
    /// 型引数を入れた trait・protocol（`Picker[int]`）
    instances: RefCell<HashMap<String, Rc<ClassInfo>>>,
    /// 型の文字列を読んだ結果
    tys: RefCell<TyCache>,
    /// 外部言語のモジュールを取り込んでいる。そのオブジェクトのメソッドは、名前だけでは見分けられない
    pub(crate) foreign: bool,
}

/// 変わらない大域の宣言。
#[derive(Debug)]
pub(crate) struct Fixed {
    pub(crate) module: Rc<str>,
    pub(crate) ann: Option<String>,
    pub(crate) init: Expr,
}

/// 実行時に確かめるもの（[`Tables::runtime_checks`]）。
pub(super) struct Checks {
    /// 値テンプレートと長さ
    pub(super) values: Vec<Same>,
    /// 値と、付いているはずのタグ
    pub(super) tags: Vec<(Expr, TagRef)>,
    /// 要素を 1 つずつ見るもの
    pub(super) each: Vec<Each>,
    /// 全部読めたか（要素のタグ・`Option` の中は読めない）
    pub(super) all: bool,
}

/// 値から届く、書き換えられるものの種類（`list` / `dict` / `set` / クラスの名前）。
pub(crate) type Parts = std::collections::BTreeSet<String>;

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

/// 本体が `self.x = 仮引数` だけなら、その並び（フィールドは、trait `T` のものなら `T::x`）。
fn field_stores(body: &[Stmt], module: &str) -> Option<Vec<(String, String)>> {
    let is_self = |e: &Expr| matches!(e, Expr::Ident { name, .. } if name == "self");
    body.iter()
        .filter(|s| !matches!(s, Stmt::Pass))
        .map(|s| match s {
            Stmt::AttrAssign { target: Expr::Attr { object, attr, .. }, value: Expr::Ident { name, .. }, .. } if is_self(object) => {
                Some((attr.clone(), name.clone()))
            }
            Stmt::AttrAssign { target: Expr::TraitAccess { object, trait_name, attr }, value: Expr::Ident { name, .. }, .. } if is_self(object) => {
                Some((trait_key(&qualify(module, trait_name), attr), name.clone()))
            }
            _ => None,
        })
        .collect()
}

/// enum のメンバーの値。書かなければ、前のメンバーの次の数（`Interpreter::build_enum_classes` と同じ）。
fn enum_values(variants: &[(String, Option<Expr>)]) -> HashMap<String, i128> {
    let mut next = Some(0);
    let mut out = HashMap::new();
    for (name, e) in variants {
        let value = match e {
            Some(e) => int_literal(e),
            None => next,
        };
        next = value.map(|k| k + 1);
        out.extend(value.map(|k| (name.clone(), k)));
    }
    out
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

    /// 利用者が `__init__` を書いたクラスの自動の `__init__` は、値テンプレートを引数から計算できるときだけ残す（計算できないと、呼ぶ側が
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
                    scope.modules.insert(b.name.clone(), type_module_name(&b.module));
                }
                Stmt::FromImport { module: path, names, .. } => {
                    for (orig, alias) in names {
                        scope.names.insert(alias.as_ref().unwrap_or(orig).clone(), format!("{}.{orig}", type_module_name(path)));
                    }
                }
                Stmt::FnDef { name, .. }
                | Stmt::ClassDef { name, .. }
                | Stmt::TraitDef { name, .. }
                | Stmt::ProtocolDef { name, .. }
                | Stmt::EnumDef { name, .. }
                | Stmt::NewTypeDef { name, .. } => {
                    scope.names.insert(name.clone(), qualify(module, name));
                }
                Stmt::TagDef { name, by, .. } => {
                    scope.names.insert(name.clone(), qualify(module, name));
                    self.tags.insert(qualify(module, name), TagInfo { name: name.clone(), by: by.clone(), module: Rc::from(module) });
                }
                _ => {}
            }
        }
        self.names.0.insert(module.to_string(), scope);
        for_each_module(stmts, seen, &mut |key, body, seen| self.collect_names(key, body, seen));
    }

    fn collect_module(&mut self, module: &str, stmts: &[Stmt], seen: &mut HashSet<String>) {
        // クラスの表は、継ぐ trait の宣言から作る（別のモジュールの trait も・open_bugs.md #38）
        for_each_module(stmts, seen, &mut |key, body, seen| self.collect_module(key, body, seen));
        let module: Rc<str> = Rc::from(module);
        for st in stmts {
            match st {
                Stmt::FnDef { name, .. } => {
                    let info = Rc::new(self.fn_info(st, &module, None));
                    self.fns.entry(self.names.declared_name(&module, name)).or_default().push(info);
                }
                Stmt::ClassDef { name, body, .. } => {
                    let info = Rc::new(self.class_info(st, name, body, &module));
                    self.classes.insert(info.name.to_string(), info);
                }
                Stmt::TraitDef { .. } => self.add_trait(st, &module),
                Stmt::ProtocolDef { .. } => self.add_iface(st, &module),
                Stmt::Let(name, ann, e, _) | Stmt::Const(name, ann, e, _) | Stmt::Mut(name, ann, e, _) => {
                    if !matches!(st, Stmt::Mut(..)) {
                        self.add_fixed(qualify(&module, name), &module, ann.clone(), e);
                    }
                    if let Some(ty) = ann.as_ref().and_then(|a| self.refined_ty(&module, a)) {
                        self.globals.insert(qualify(&module, name), (Rc::clone(&module), ty));
                    }
                }
                Stmt::EnumDef { name, variants, .. } => {
                    self.enums.insert(qualify(&module, name), enum_values(variants));
                }
                // 外部言語のモジュールの宣言（型スタブ）は見ない。中のオブジェクトは、Arrow の知らない所で書き換わる
                Stmt::Import { lang, .. } | Stmt::FromImport { lang, .. } if !crate::module_path::is_arrow_source_lang(lang) => {
                    self.foreign = true;
                }
                _ => {}
            }
        }
    }

    fn add_fixed(&mut self, q: String, module: &Rc<str>, ann: Option<String>, init: &Expr) {
        match int_literal(init) {
            Some(k) => {
                self.consts.insert(q, k);
            }
            None => {
                self.fixed.insert(q, Fixed { module: Rc::clone(module), ann, init: init.clone() });
            }
        }
    }

    /// クラスか trait の宣言 `def` を足す（メタ関数の展開の途中で、まだ前の文に入っていないもの）。どちらでもなければ `None`。
    pub(super) fn add_owner(&mut self, def: &Stmt) -> Option<Rc<ClassInfo>> {
        let (Stmt::ClassDef { name, body, .. } | Stmt::TraitDef { name, body, .. }) = def else { return None };
        self.names.0.entry(String::new()).or_default().names.insert(name.clone(), name.clone());
        let module = Rc::from("");
        if matches!(def, Stmt::TraitDef { .. }) {
            self.add_trait(def, &module);
            return self.ifaces.get(name).cloned();
        }
        let info = Rc::new(self.class_info(def, name, body, &module));
        self.classes.insert(name.clone(), Rc::clone(&info));
        Some(info)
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

    /// 照らすもの（値テンプレート・タグ）を持つ型注釈なら、その構造。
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
            return Err(format!("`{by}` must be a plain function (no type parameters, value templates, precondition or tags)"));
        }
        // 確認用の入口（`super::lower`）は、タグのモジュールの中で同じ型を書く
        let of = f.params[0].ann.as_deref().unwrap_or_default();
        if let Some(n) = self.names.other_type_names(of, &f.module, &t.module) {
            return Err(format!("`{by}` takes `{of}`, but `{n}` is not the same type in this module; import it, or declare the tag next to `{by}`"));
        }
        Ok(f)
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
        self.foreign && q.rsplit_once('.').is_some_and(|(m, _)| !self.names.0.contains_key(m))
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
                let written = t.to_string();
                let Some(c) = self.class_in(module, &written) else {
                    // trait の値は、それを実装するクラスのもの
                    let Some(i) = self.iface_in(module, &written).filter(|i| i.iface == Some(Iface::Trait)) else { return false };
                    let class = |n: &Rc<str>| InferredType::NamedInstance(n.to_string());
                    return self.classes.values().filter(|c| c.is_a(&i.name)).all(|c| self.add_parts(&c.module, &class(&c.name), out));
                };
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

    /// [`NameTable::name_for`]。
    pub(super) fn name_for(&self, module: &str, q: &str) -> Option<String> {
        self.names.name_for(module, q)
    }

    /// [`NameTable::declared_name`]。
    pub(crate) fn declared_name(&self, module: &str, name: &str) -> String {
        self.names.declared_name(module, name)
    }

    /// [`NameTable::resolve_in`]。
    pub(crate) fn resolve_in(&self, module: &str, written: &str) -> String {
        self.names.resolve_in(module, written)
    }

    /// モジュール `module` の中で `written` と書いたクラス。
    pub(crate) fn class_in(&self, module: &str, written: &str) -> Option<&Rc<ClassInfo>> {
        self.instance(&self.classes, module, written)
    }

    /// モジュール `module` の中で `written`（`last`・`m.last`・`last[int]`）と書いた最上位の関数。
    pub(crate) fn fns_in(&self, module: &str, written: &str) -> Option<&Vec<Rc<FnInfo>>> {
        self.instance(&self.fns, module, written)
    }

    /// テンプレートの定義の中の `last[T]` は具体化されないので、テンプレートそのもの（照らすことは同じ）。
    fn instance<'t, T>(&self, all: &'t HashMap<String, T>, module: &str, written: &str) -> Option<&'t T> {
        let q = self.resolve_in(module, written);
        all.get(&q).or_else(|| all.get(&q[..q.find('[')?]))
    }

    // ── 値テンプレートを実行時に求める式 ────────────────────────────────────────

    /// 仮引数の型が求めること。
    pub(super) fn runtime_checks(&self, f: &FnInfo, at: &At) -> Checks {
        let mut out = Checks { values: Vec::new(), tags: Vec::new(), each: Vec::new(), all: true };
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
        let mut out = Checks { values: Vec::new(), tags: Vec::new(), each: Vec::new(), all: true };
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
                        let len = |e: &Expr| Same { have: at.len(at.copy(&path)), want: e.clone(), ty: Some(InferredType::Int), by_content: false };
                        out.values.extend(vs.first().map(len));
                    } else if let Some(c) = self.class_in(module, &t.head()).cloned().or_else(|| self.iface_in(module, &t.head())) {
                        for ((n, t), e) in c.values.with_tys().zip(vs) {
                            self.add_same(at.attr(at.copy(&path), n), e, t.parsed.as_ref(), &c.module, at, &mut out.values);
                        }
                    }
                }
                if name != "tuple" {
                    match &args[..] {
                        _ if !args.iter().any(Ty::refined) => {}
                        // タグの述語は、利用者の関数を要素の数だけ呼ぶので、要素については確かめない
                        _ if args.iter().any(|t| t.first_tag().is_some()) => out.all = false,
                        [t] if name == "list" => self.add_each(path, t, name, args, module, at, out),
                        [k, t] if name == "dict" && !k.refined() => self.add_each(path, t, name, args, module, at, out),
                        _ => out.all = false,
                    }
                    return;
                }
                for (i, t) in args.iter().enumerate().filter(|(_, t)| t.refined()) {
                    self.add_checks(t, at.index(at.copy(&path), i), module, at, out);
                }
            }
        }
    }

    /// 容器 `path`（型は `name[args]`）の要素（`dict` なら値）が、どれも型 `t` のものであること。
    #[allow(clippy::too_many_arguments)]
    fn add_each(&self, path: Expr, t: &Ty, name: &str, args: &[Ty], module: &str, at: &At, out: &mut Checks) {
        let list = name == "list";
        let item = Each::item_name(&path);
        let checks = self.value_checks(t, at.ident(&item), module, at);
        out.all &= checks.all;
        let over = if list { at.copy(&path) } else { at.call(at.attr(at.copy(&path), "values"), Vec::new()) };
        let ty = Ty::Named { name: name.to_string(), args: args.to_vec(), values: None };
        out.each.push(Each { path, over, item, list, ty, checks });
    }

    /// 型 `t`（モジュール `module` での書き方）の値 `have` が `want` に等しいこと。タプルの式 `(r, c)` は要素ごとに分ける
    /// （`Mat<|(r, c)|>` から `r` と `c` が決まる）。
    fn add_same(&self, have: Expr, want: &Expr, t: Option<&InferredType>, module: &str, at: &At, out: &mut Vec<Same>) {
        if let (Expr::Tuple(es), Some(InferredType::Tuple(ts))) = (want, t) {
            if es.len() == ts.len() && !es.iter().any(|e| e.is_spread()) {
                for (i, (e, t)) in es.iter().zip(ts).enumerate() {
                    self.add_same(at.index(at.copy(&have), i), e.expr(), Some(t), module, at, out);
                }
                return;
            }
        }
        let by_content = !t.is_some_and(|t| self.compares(module, t));
        out.push(Same { have, want: want.clone(), ty: t.cloned(), by_content });
    }

    /// 型 `t` の値どうしの `==` が、中身を比べるものか。
    fn compares(&self, module: &str, t: &InferredType) -> bool {
        use InferredType as T;
        match t {
            T::Int | T::UInt | T::Float | T::Complex | T::Str | T::Bytes | T::Bool | T::None => true,
            T::ListOf(e) | T::SetOf(e) | T::FrozenSetOf(e) => self.compares(module, e),
            T::DictOf(k, v) => self.compares(module, k) && self.compares(module, v),
            T::Tuple(ts) => ts.iter().all(|t| self.compares(module, t)),
            T::NamedInstance(n) => self.enums.contains_key(&self.resolve_in(module, n)),
            _ => false,
        }
    }

    /// 関数の定義（[`Stmt::FnDef`]）のシグネチャ。`class`: メソッドなら、クラスの修飾名と、宣言の名前（[`ClassInfo::written`]）。
    pub(crate) fn fn_info(&self, def: &Stmt, module: &Rc<str>, class: Option<(&str, &str)>) -> FnInfo {
        let Stmt::FnDef { name, params, return_type, is_static, is_class_method, body, dep, src, template_params, decorators, .. } = def else {
            unreachable!("fn_info is called with a function definition");
        };
        let (class, short) = class.unzip();
        // 文面では、具体化もテンプレートの名前で出す（定義と具体化で同じエラーを 1 つにまとめるため）
        let shown = match short {
            Some(c) => format!("{}.{name}", crate::template_subst::display_name(c)),
            None => crate::template_subst::display_name(name).to_string(),
        };
        let of_class = class.and_then(|c| self.templates.get(c)).into_iter().flatten().cloned();
        let type_params: Vec<String> = template_params.iter().map(|p| p.name.clone()).chain(of_class).collect();
        FnInfo {
            shown,
            name: name.clone(),
            params: params.iter().map(|p| self.param_info(p, module, short)).collect(),
            values: self.values_of(dep, module, short, &type_params),
            sets: Vec::new(),
            conds: dep.as_ref().and_then(|d| d.cond.as_ref()).map(conjuncts).unwrap_or_default(),
            ret: return_type.as_ref().map(|t| self.ty_in(t, module, short)),
            ret_ann: return_type.clone(),
            class: class.map(str::to_string),
            is_static: *is_static,
            is_class_method: *is_class_method,
            module: Rc::clone(module),
            stores: if name == "__init__" { field_stores(body, module) } else { None },
            generated: name == "__init__" && src.is_none(),
            generic: !template_params.is_empty(),
            decorated: !decorators.is_empty(),
            nested: false,
            reads: match dep {
                Some(d) if !d.values.is_empty() => plan::names_read(body),
                _ => HashSet::new(),
            },
            open: false,
        }
    }

    /// 値テンプレートの宣言。`type_params`: 見えている型引数の名前。
    fn values_of(&self, dep: &Option<Box<DepSig>>, module: &str, class: Option<&str>, type_params: &[String]) -> Values {
        let mut out = Values::default();
        for v in dep.iter().flat_map(|d| &d.values) {
            out.push(v.name.clone(), self.value_ty(v, module, class, type_params));
        }
        out
    }

    /// 値テンプレートの宣言 1 つの型。
    fn value_ty(&self, v: &ValueParam, module: &str, class: Option<&str>, type_params: &[String]) -> ValueTy {
        let core = self.core_ann(module, &v.ty).into_owned();
        let parsed = InferredType::from_ann(&core);
        let mut names = Vec::new();
        parsed.iter().for_each(|t| t.collect_type_names(&mut names));
        ValueTy {
            ann: v.ty.clone(),
            ty: self.ty_in(&v.ty, module, class),
            parsed,
            core,
            generic: names.iter().any(|n| type_params.contains(n)),
            span: v.span.clone(),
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
        let Stmt::ClassDef { dep, decorators, template_params, bases, base_args, .. } = def else { unreachable!("class_info is called with a class definition") };
        let qualified = self.names.declared_name(module, name);
        let name_of_class = name;
        let type_params: Vec<String> = template_params.iter().map(|p| p.name.clone()).collect();
        let values = self.values_of(dep, module, Some(name), &type_params);
        let derived = self.derived_values(name, bases, base_args, dep.as_deref(), module, &type_params);
        if !type_params.is_empty() {
            self.templates.insert(qualified.clone(), type_params);
        }
        let mut fields = Fields::default();
        self.inherit_fields(name, bases, base_args, module, &derived, &mut fields);
        let mut methods: HashMap<String, Vec<Rc<FnInfo>>> = HashMap::new();
        for st in body {
            match st {
                Stmt::Field { name, kind, type_ann, default, .. } => {
                    if let (FieldKind::Const, Some(e)) = (kind, default) {
                        self.add_fixed(format!("{qualified}.{name}"), module, Some(type_ann.clone()), e);
                    }
                    let ty = self.ty_in(type_ann, module, Some(name_of_class));
                    fields.insert(name.clone(), FieldInfo { kind: kind.clone(), ann: type_ann.clone(), ty });
                }
                Stmt::FnDef { name, body, .. } => {
                    let mut info = self.fn_info(st, module, Some((&qualified, name_of_class)));
                    if name == "__init__" {
                        // クラスの値テンプレートは、ここの仮引数の型から決める
                        for p in &mut info.params {
                            p.ty = p.ty.take().map(|t| settle(t, &derived));
                        }
                        info.conds.iter_mut().for_each(|c| write_out(c, &derived));
                        if !info.generated {
                            info.sets = written_values(&values, &info.params, body);
                        }
                    }
                    let info = Rc::new(info);
                    methods.entry(name.clone()).or_default().push(info);
                }
                _ => {}
            }
        }
        let (name, decorated) = (Rc::from(qualified.as_str()), !decorators.is_empty());
        let bases = bases.iter().map(|b| Rc::from(qualify(module, b))).collect();
        let written = Rc::from(name_of_class);
        ClassInfo { name, written, values, fields, methods, module: Rc::clone(module), decorated, iface: None, bases, derived }
    }
}
