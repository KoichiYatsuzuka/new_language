// type_check/refine/sigs.rs — 依存型の検査が使う、関数・クラスのシグネチャの表。
//
// 鍵は型レジストリと同じ修飾名（メインのプログラムは素の名前、モジュール `a.b` の `f` は `a.b.f`）。レジストリのシグネチャ
// （`FnSig`）は `<| |>` を消した型しか持たないので、構文木から別に集める。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::build::{mentions, solve_for, At};
use super::ty::{strip_values, Ty, TyCache};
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
    /// 定義したモジュール（定数を引くのに使う）
    pub(crate) module: Rc<str>,
    /// 本体が `self.x = x` だけの `__init__` なら、（フィールド, 仮引数）の並び。フィールドから自動で作ったものはこの形
    pub(crate) stores: Option<Vec<(String, String)>>,
    /// パーサがフィールドから自動で作った `__init__`
    pub(crate) generated: bool,
}

impl FnInfo {
    /// 呼ぶ側が照らすものを持つか（値の引数・前提条件・型の `<| |>`）。
    pub(crate) fn refined(&self) -> bool {
        !self.values.is_empty()
            || !self.conds.is_empty()
            || self.ret.as_deref().is_some_and(Ty::has_values)
            || self.params.iter().any(|p| p.ty.as_deref().is_some_and(Ty::has_values))
    }

    /// 呼ぶ側が示すもの（前提条件・値の引数・仮引数の型の `<| |>`）を持つか。結果の型だけの `<| |>` は含まない。
    pub(crate) fn demanding(&self) -> bool {
        !self.values.is_empty() || !self.conds.is_empty() || self.params.iter().any(|p| p.ty.as_deref().is_some_and(Ty::has_values))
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
}

impl ClassInfo {
    /// `C(..)` で照らすものを持つか。
    pub(crate) fn construction_refined(&self) -> bool {
        !self.values.is_empty() || self.methods.get("__init__").is_some_and(|fs| fs.iter().any(|f| f.demanding()))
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
    modules_seen: HashSet<String>,
    pub(crate) tys: TyCache,
    /// 外部言語のモジュールを取り込んでいる。そのオブジェクトのメソッドは、名前だけでは見分けられない
    pub(crate) foreign: bool,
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

impl Tables {
    /// プログラム（とそこから取り込むモジュール）の最上位の宣言を集める。
    pub(crate) fn collect(stmts: &[Stmt]) -> Self {
        let mut t = Tables::default();
        t.collect_module("", stmts);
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

    fn collect_module(&mut self, module: &str, stmts: &[Stmt]) {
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
                _ => {}
            }
        }
        self.scopes.insert(module.to_string(), scope);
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
                    if let Some(a) = ann.as_ref().filter(|a| a.contains("<|")) {
                        let ty = self.tys.get(a);
                        self.globals.insert(qualify(&module, name), (Rc::clone(&module), ty));
                    }
                }
                // 外部言語のモジュールの宣言（型スタブ）は見ない。中のオブジェクトは、Arrow の知らない所で書き換わる
                Stmt::Import { lang, .. } | Stmt::FromImport { lang, .. } if !crate::module_path::is_arrow_source_lang(lang) => {
                    self.foreign = true;
                }
                Stmt::Import { module: path, body, .. } | Stmt::FromImport { module: path, body, .. } => {
                    let key = path.join(".");
                    if !key.is_empty() && self.modules_seen.insert(key.clone()) {
                        self.collect_module(&key, body);
                    }
                }
                _ => {}
            }
        }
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
                        InferredType::from_ann(&strip_values(&f.ann)).is_some_and(|t| self.add_parts(&c.module, &t, out))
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
            let split = next.match_indices('.').map(|(i, _)| i).filter(|i| self.scopes.contains_key(&next[..*i])).last();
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
        self.classes.get(&self.resolve_in(module, written))
    }

    // ── 値の引数を実行時に求める式 ──────────────────────────────────────────────

    /// 仮引数の型と前提条件が言う「実行時に読める値（`len(a)`・`q.L`）= 書いた式」の組。
    /// 2 つ目は、読めない `<| |>`（要素の型・`Option` の中）があるか。
    pub(super) fn runtime_pairs(&self, f: &FnInfo, at: &At) -> (Vec<(Expr, Expr)>, bool) {
        let mut out = Vec::new();
        let mut hidden = false;
        for p in &f.params {
            if let Some(t) = p.ty.as_deref().filter(|t| t.has_values()) {
                if p.variadic || !self.pairs_of(t, at.ident(&p.name), &f.module, at, &mut out) {
                    hidden = true;
                }
            }
        }
        (out, hidden)
    }

    /// 値の式 `path` が型 `t` のものだと言うために確かめる組と、全部読めるか（[`Self::runtime_pairs`]）。
    pub(super) fn value_pairs(&self, t: &Ty, path: Expr, module: &str, at: &At) -> (Vec<(Expr, Expr)>, bool) {
        let mut out = Vec::new();
        let all = self.pairs_of(t, path, module, at, &mut out);
        (out, all)
    }

    /// 全部読めたら真。
    fn pairs_of(&self, t: &Ty, path: Expr, module: &str, at: &At, out: &mut Vec<(Expr, Expr)>) -> bool {
        match t {
            Ty::Plain(_) => !t.has_values(),
            Ty::Intersection(ts) => ts.iter().fold(true, |all, t| self.pairs_of(t, at.copy(&path), module, at, out) && all),
            Ty::Union(_) => !t.has_values(),
            Ty::Named { name, args, values } => {
                if let Some(vs) = values {
                    if name == "list" {
                        out.extend(vs.first().map(|e| (at.len(at.copy(&path)), e.clone())));
                    } else if let Some(c) = self.class_in(module, &t.head()) {
                        out.extend(c.values.iter().zip(vs).map(|(n, e)| (at.attr(at.copy(&path), n), e.clone())));
                    }
                }
                if name == "tuple" {
                    return args.iter().enumerate().fold(true, |all, (i, t)| {
                        !t.has_values() || (self.pairs_of(t, at.index(at.copy(&path), i), module, at, out) && all)
                    });
                }
                !args.iter().any(Ty::has_values)
            }
        }
    }

    /// 値の引数 `names` のうち、引数から計算できるものと、その式。後のものは前のものを使ってよい。
    pub(super) fn definitions(&self, f: &FnInfo, names: &[String], at: &At) -> Vec<(String, Expr)> {
        let mut pairs = self.runtime_pairs(f, at).0;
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
    pub(crate) fn fn_info(&mut self, def: &Stmt, module: &Rc<str>, class: Option<&str>) -> FnInfo {
        let Stmt::FnDef { name, params, return_type, is_static, body, dep, src, .. } = def else {
            unreachable!("fn_info is called with a function definition");
        };
        let short = class.map(|c| c.rsplit('.').next().unwrap_or(c));
        FnInfo {
            shown: short.map_or_else(|| name.clone(), |c| format!("{c}.{name}")),
            name: name.clone(),
            params: params.iter().map(|p| self.param_info(p, short)).collect(),
            values: value_names(dep),
            conds: dep.as_ref().and_then(|d| d.cond.as_ref()).map(conjuncts).unwrap_or_default(),
            ret: return_type.as_ref().map(|t| self.ty_in(t, short)),
            ret_ann: return_type.clone(),
            class: class.map(str::to_string),
            is_static: *is_static,
            module: Rc::clone(module),
            stores: if name == "__init__" { field_stores(body) } else { None },
            generated: name == "__init__" && src.is_none(),
        }
    }

    /// 型注釈。クラスの中なら、`Self` をクラスの名前（`class`）で読む。
    fn ty_in(&mut self, ann: &str, class: Option<&str>) -> Rc<Ty> {
        let t = self.tys.get(ann);
        match class.filter(|_| ann.contains("Self")) {
            Some(c) => Rc::new(t.with_self(c)),
            None => t,
        }
    }

    fn param_info(&mut self, p: &Param, class: Option<&str>) -> ParamInfo {
        ParamInfo {
            name: Rc::from(p.name.as_str()),
            mutable: p.mutable,
            variadic: p.variadic,
            ann: p.type_ann.clone(),
            ty: p.type_ann.as_ref().map(|t| self.ty_in(t, class)),
            default: p.default.clone(),
        }
    }

    fn class_info(&mut self, def: &Stmt, name: &str, body: &[Stmt], module: &Rc<str>) -> ClassInfo {
        let Stmt::ClassDef { dep, .. } = def else { unreachable!("class_info is called with a class definition") };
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
                    let ty = self.ty_in(type_ann, Some(name_of_class));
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
        ClassInfo { name: Rc::from(qualified.as_str()), values: value_names(dep), fields, methods, module: Rc::clone(module) }
    }
}
