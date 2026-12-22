// type_check/refine/sigs.rs — 依存型の検査が使う、関数・クラスのシグネチャの表。
//
// 鍵は型レジストリと同じ修飾名（メインのプログラムは素の名前、モジュール `a.b` の `f` は `a.b.f`）。レジストリのシグネチャ
// （`FnSig`）は `<| |>` を消した型しか持たないので、構文木から別に集める。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use super::ty::{Ty, TyCache};
use crate::ast::{Expr, FieldKind, Param, Stmt, UnaryOp};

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
    /// メソッドなら、クラスの修飾名
    pub(crate) class: Option<String>,
    /// `self` を受けない（`static fn`）
    pub(crate) is_static: bool,
    /// 定義したモジュール（定数を引くのに使う）
    pub(crate) module: Rc<str>,
    /// 本体が `self.x = x` だけの `__init__` なら、（フィールド, 仮引数）の並び。フィールドから自動で作ったものはこの形
    pub(crate) stores: Option<Vec<(String, String)>>,
}

impl FnInfo {
    /// 呼ぶ側が照らすものを持つか（値の引数・前提条件・型の `<| |>`）。
    pub(crate) fn refined(&self) -> bool {
        !self.values.is_empty()
            || !self.conds.is_empty()
            || self.ret.as_deref().is_some_and(Ty::has_values)
            || self.params.iter().any(|p| p.ty.as_deref().is_some_and(Ty::has_values))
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

#[derive(Default)]
pub(crate) struct Tables {
    /// 最上位の関数（オーバーロードは並べて持つ）
    pub(crate) fns: HashMap<String, Vec<Rc<FnInfo>>>,
    pub(crate) classes: HashMap<String, Rc<ClassInfo>>,
    /// 整数の定数（`let K = 8`・`const K = 8`・クラスの `const`）
    pub(crate) consts: HashMap<String, i128>,
    /// モジュールごとの、最上位で束縛する名前
    pub(crate) names: HashMap<String, HashSet<String>>,
    modules_seen: HashSet<String>,
    pub(crate) tys: TyCache,
    /// メソッドの名前ごとの、書き換えうるもの（同じ名前のメソッドを全部合わせたもの）
    pub(crate) method_writes: HashMap<String, MethodWrites>,
    /// 外部言語のモジュールを取り込んでいる。そのオブジェクトのメソッドは名前だけでは見分けられないので、`method_writes` を使わない
    pub(crate) foreign: bool,
}

/// 同じ名前のメソッドのどれかが書き換えうるもの。
#[derive(Debug, Default)]
pub(crate) struct MethodWrites {
    pub(crate) receiver: bool,
    /// 仮引数（`self` を除く）が `mut` か
    pub(crate) params: Vec<bool>,
}

/// 修飾名（`module` が空ならメインのプログラム）。
pub(crate) fn qualify(module: &str, name: &str) -> String {
    if module.is_empty() { name.to_string() } else { format!("{module}.{name}") }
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

impl Tables {
    /// プログラム（とそこから取り込むモジュール）の最上位の宣言を集める。
    pub(crate) fn collect(stmts: &[Stmt]) -> Self {
        let mut t = Tables::default();
        t.collect_module("", stmts);
        t.collect_method_writes();
        t
    }

    fn collect_method_writes(&mut self) {
        for f in self.classes.values().flat_map(|c| c.methods.values().flatten()) {
            let w = self.method_writes.entry(f.name.clone()).or_default();
            let params = if f.is_static { &f.params[..] } else { f.params.get(1..).unwrap_or_default() };
            w.receiver |= !f.is_static && f.params.first().is_some_and(|p| p.mutable);
            for (i, p) in params.iter().enumerate() {
                match w.params.get_mut(i) {
                    Some(m) => *m |= p.mutable,
                    None => w.params.push(p.mutable),
                }
            }
        }
    }

    fn collect_module(&mut self, module: &str, stmts: &[Stmt]) {
        let exports = crate::decl_names::module_exports(stmts);
        let names = self.names.entry(module.to_string()).or_default();
        names.extend(exports.defined);
        names.extend(exports.imported);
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
                Stmt::Let(name, _, e, _) | Stmt::Const(name, _, e, _) => {
                    if let Some(k) = int_literal(e) {
                        self.consts.insert(qualify(&module, name), k);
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

    /// 関数の定義（[`Stmt::FnDef`]）のシグネチャ。
    pub(crate) fn fn_info(&mut self, def: &Stmt, module: &Rc<str>, class: Option<&str>) -> FnInfo {
        let Stmt::FnDef { name, params, return_type, is_static, body, .. } = def else {
            unreachable!("fn_info is called with a function definition");
        };
        let short = class.map(|c| c.rsplit('.').next().unwrap_or(c));
        FnInfo {
            shown: short.map_or_else(|| name.clone(), |c| format!("{c}.{name}")),
            name: name.clone(),
            params: params.iter().map(|p| self.param_info(p)).collect(),
            values: Vec::new(),
            conds: Vec::new(),
            ret: return_type.as_ref().map(|t| self.tys.get(t)),
            class: class.map(str::to_string),
            is_static: *is_static,
            module: Rc::clone(module),
            stores: if name == "__init__" { field_stores(body) } else { None },
        }
    }

    fn param_info(&mut self, p: &Param) -> ParamInfo {
        ParamInfo {
            name: Rc::from(p.name.as_str()),
            mutable: p.mutable,
            variadic: p.variadic,
            ann: p.type_ann.clone(),
            ty: p.type_ann.as_ref().map(|t| self.tys.get(t)),
            default: p.default.clone(),
        }
    }

    fn class_info(&mut self, _def: &Stmt, name: &str, body: &[Stmt], module: &Rc<str>) -> ClassInfo {
        let qualified = qualify(module, name);
        let mut fields = HashMap::new();
        let mut methods: HashMap<String, Vec<Rc<FnInfo>>> = HashMap::new();
        for st in body {
            match st {
                Stmt::Field { name, kind, type_ann, default, .. } => {
                    if let (FieldKind::Const, Some(k)) = (kind, default.as_ref().and_then(int_literal)) {
                        self.consts.insert(format!("{qualified}.{name}"), k);
                    }
                    let ty = self.tys.get(type_ann);
                    fields.insert(name.clone(), FieldInfo { kind: kind.clone(), ann: type_ann.clone(), ty });
                }
                Stmt::FnDef { name, .. } => {
                    let info = Rc::new(self.fn_info(st, module, Some(&qualified)));
                    methods.entry(name.clone()).or_default().push(info);
                }
                _ => {}
            }
        }
        ClassInfo { name: Rc::from(qualified.as_str()), values: Vec::new(), fields, methods, module: Rc::clone(module) }
    }
}
