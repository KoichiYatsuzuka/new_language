// type_check/refine/sigs/traits.rs — trait・protocol の表と、クラスが trait から継ぐもの。

use std::collections::HashMap;
use std::rc::Rc;

use super::values::{ValueTy, Values};
use super::{qualify, ClassInfo, FieldInfo, FnInfo, Tables};
use crate::ast::{DepSig, Expr, FieldKind, Stmt, ValueParam};
use crate::template_subst::{map_type_names, split_instance_name, subst_type};
use crate::type_check::refine::lower::replace_names;
use crate::type_check::refine::ty::Ty;

/// trait の宣言のうち、継ぐクラスの表を作るのに使うもの。
#[derive(Debug)]
pub(super) struct TraitDecl {
    /// 宣言したモジュール
    module: Rc<str>,
    /// 型引数の名前
    params: Vec<String>,
    fields: Vec<TraitField>,
    /// 値テンプレートの宣言
    values: Vec<ValueParam>,
}

/// [`ClassInfo`] が表すもののうち、クラスでないもの。その型の値のクラスは決まっていない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Iface {
    Trait,
    Protocol,
}

/// クラスが基底に書いて決めた、trait の値テンプレート（`class V3(Vector<|3|>)` の `N` は `3`）。
#[derive(Debug)]
pub(crate) struct Derived {
    /// trait の修飾名
    pub(crate) of: Rc<str>,
    pub(crate) name: String,
    /// クラスの値テンプレートと定数で書いた式
    pub(crate) expr: Expr,
    pub(crate) ty: ValueTy,
}

/// 型 `t` の `<| |>` の中の、継いだ値の名前を、基底に書いた式に直す。
pub(super) fn settle(t: Rc<Ty>, derived: &[Derived]) -> Rc<Ty> {
    if derived.is_empty() || !t.has_values() {
        return t;
    }
    Rc::new(t.with_values(&|e| {
        let mut e = e.clone();
        write_out(&mut e, derived);
        e
    }))
}

/// 式 `e` の中の、継いだ値の名前を、基底に書いた式に直す。
pub(super) fn write_out(e: &mut Expr, derived: &[Derived]) {
    if !derived.is_empty() {
        replace_names(e, &|n| derived.iter().find(|d| d.name == n).map(|d| d.expr.clone()));
    }
}

#[derive(Debug)]
struct TraitField {
    name: String,
    kind: FieldKind,
    ann: String,
    default: Option<Expr>,
}

/// クラスのフィールドの表。
#[derive(Debug, Default)]
pub(crate) struct Fields {
    /// 鍵は、クラス自身のものは名前、trait から継いだものは `trait の修飾名::名前`（2 つの trait が同じ名前を持ってよい）
    all: HashMap<String, FieldInfo>,
    /// 継いだフィールドの名前 → 鍵。どの trait のものか決まらない名前は `None`
    inherited: HashMap<String, Option<String>>,
}

impl Fields {
    /// 書いた名前（`n`・`A::n`）のフィールドの鍵と宣言。
    pub(crate) fn find(&self, written: &str) -> Option<(&String, &FieldInfo)> {
        let key = match self.inherited.get(written) {
            Some(k) => k.as_deref()?,
            None => written,
        };
        self.all.get_key_value(key)
    }

    /// 書いた名前のフィールドの宣言。
    pub(crate) fn get(&self, written: &str) -> Option<&FieldInfo> {
        self.find(written).map(|(_, f)| f)
    }

    /// 鍵 `key` のフィールドがあるか（書いた名前では探さない）。
    pub(crate) fn declares(&self, key: &str) -> bool {
        self.all.contains_key(key)
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &String> {
        self.all.keys()
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &FieldInfo> {
        self.all.values()
    }

    /// クラス自身のフィールド。
    pub(super) fn insert(&mut self, name: String, f: FieldInfo) {
        self.all.insert(name, f);
    }

    /// trait `of` から継いだフィールド。
    fn inherit(&mut self, of: &str, name: &str, f: FieldInfo) {
        let key = trait_key(of, name);
        self.inherited.entry(name.to_string()).and_modify(|k| *k = None).or_insert_with(|| Some(key.clone()));
        self.all.insert(key, f);
    }
}

/// trait `of`（修飾名）のフィールド `name` の鍵。
pub(crate) fn trait_key(of: &str, name: &str) -> String {
    format!("{of}::{name}")
}

/// 鍵の、フィールドの名前だけ（`A::n` → `n`）。
pub(crate) fn field_name(key: &str) -> &str {
    key.rsplit_once("::").map_or(key, |(_, n)| n)
}

impl Tables {
    /// trait の宣言を足す。
    pub(super) fn add_trait(&mut self, def: &Stmt, module: &Rc<str>) {
        let Stmt::TraitDef { name, template_params, body, dep, .. } = def else { return };
        let fields = body.iter().filter_map(|s| match s {
            Stmt::Field { name, kind, type_ann, default, .. } => {
                Some(TraitField { name: name.clone(), kind: kind.clone(), ann: type_ann.clone(), default: default.clone() })
            }
            _ => None,
        });
        let params: Vec<String> = template_params.iter().map(|p| p.name.clone()).collect();
        let values = dep.iter().flat_map(|d| d.values.iter().cloned()).collect();
        let decl = TraitDecl { module: Rc::clone(module), params, fields: fields.collect(), values };
        self.traits.insert(qualify(module, name), decl);
        self.add_iface(def, module);
    }

    /// trait・protocol の型の値の、メンバーの表を足す。
    pub(super) fn add_iface(&mut self, def: &Stmt, module: &Rc<str>) {
        let (iface, name, template_params, body, dep) = match def {
            Stmt::TraitDef { name, template_params, body, dep, .. } => (Iface::Trait, name, template_params, body, dep),
            Stmt::ProtocolDef { name, template_params, body } => (Iface::Protocol, name, template_params, body, &None),
            _ => return,
        };
        let qualified = qualify(module, name);
        let type_params: Vec<String> = template_params.iter().map(|p| p.name.clone()).collect();
        let values = self.values_of(dep, module, None, &type_params);
        let generic = !type_params.is_empty();
        if generic {
            self.templates.insert(qualified.clone(), type_params);
        }
        let mut fields = Fields::default();
        let mut methods: HashMap<String, Vec<Rc<FnInfo>>> = HashMap::new();
        for s in body {
            match s {
                // protocol の値のフィールドは、読むたびに違う値かもしれない（外部言語のオブジェクトの属性）ので追わない
                Stmt::Field { name, kind, type_ann, default, .. } if iface == Iface::Trait => {
                    // クラスは宣言し直せないので、trait の値の `t.K` も同じ値
                    if let (FieldKind::Const, Some(e), false) = (kind, default, generic) {
                        self.add_fixed(format!("{qualified}.{name}"), module, Some(type_ann.clone()), e);
                    }
                    let ty = self.ty_in(type_ann, module, None);
                    fields.inherit(&qualified, name, FieldInfo { kind: kind.clone(), ann: type_ann.clone(), ty });
                }
                Stmt::FnDef { name: method, .. } => {
                    let info = FnInfo { open: true, ..self.fn_info(s, module, Some((&qualified, name))) };
                    methods.entry(method.clone()).or_default().push(Rc::new(info));
                }
                _ => {}
            }
        }
        let info = ClassInfo {
            name: Rc::from(qualified.as_str()),
            written: Rc::from(name.as_str()),
            values,
            fields,
            methods,
            module: Rc::clone(module),
            decorated: false,
            iface: Some(iface),
            bases: Vec::new(),
            derived: Vec::new(),
        };
        self.ifaces.insert(qualified, Rc::new(info));
    }

    /// trait・protocol `q`（修飾名。`Picker[int]` なら、型引数を入れたもの）の表。
    pub(crate) fn iface(&self, q: &str) -> Option<Rc<ClassInfo>> {
        // 型レジストリの綴りで引かれる（`class_named` と同じ）
        let q = &*crate::module_path::shown_type(q);
        let base = &q[..q.find('[').unwrap_or(q.len())];
        let c = self.ifaces.get(base)?;
        let Some((params, (_, args))) = self.templates.get(base).zip(split_instance_name(q)) else { return Some(Rc::clone(c)) };
        if let Some(c) = self.instances.borrow().get(q) {
            return Some(Rc::clone(c));
        }
        let types = params.iter().cloned().zip(args).collect();
        let c = Rc::new(self.instantiate(c, &types));
        self.instances.borrow_mut().insert(q.to_string(), Rc::clone(&c));
        Some(c)
    }

    /// 型引数を取るクラス・trait・protocol（修飾名）か。
    pub(crate) fn is_template(&self, q: &str) -> bool {
        self.templates.contains_key(q)
    }

    /// モジュール `module` の中で `written` と書いた trait・protocol。
    pub(crate) fn iface_in(&self, module: &str, written: &str) -> Option<Rc<ClassInfo>> {
        let (base, args) = written.split_at(written.find('[').unwrap_or(written.len()));
        self.iface(&format!("{}{args}", self.resolve_in(module, base)))
    }

    /// trait・protocol のメソッド `f` を呼ぶと走りうる、クラスのメソッド。`None` は、外部言語のオブジェクトのものかもしれない。
    pub(crate) fn implementers(&self, f: &FnInfo) -> Option<Vec<Rc<FnInfo>>> {
        let of = self.ifaces.get(f.class.as_deref()?)?;
        let any = of.iface == Some(Iface::Protocol);
        if any && self.foreign {
            return None;
        }
        let mut classes: Vec<&Rc<ClassInfo>> = self.classes.values().filter(|c| any || c.is_a(&of.name)).collect();
        classes.sort_unstable_by_key(|c| Rc::clone(&c.name));
        Some(classes.into_iter().filter_map(|c| c.methods.get(&f.name)).flatten().cloned().collect())
    }

    /// 型引数を取る trait・protocol `c` の宣言の型に、型引数を入れたもの。名前は変えない（クラスは 1 つの trait を 1 度しか継がない）。
    fn instantiate(&self, c: &ClassInfo, types: &HashMap<String, String>) -> ClassInfo {
        let ty = |ann: &str| {
            let ann = subst_type(ann, types);
            let ty = self.ty_in(&ann, &c.module, None);
            (ann, ty)
        };
        let method = |f: &Rc<FnInfo>| {
            let params = f.params.iter().map(|p| {
                let (ann, ty) = p.ann.as_deref().map(&ty).unzip();
                super::ParamInfo { ann, ty, ..p.clone() }
            });
            let (ret_ann, ret) = f.ret_ann.as_deref().map(&ty).unzip();
            Rc::new(FnInfo { params: params.collect(), ret, ret_ann, values: self.values_with(&f.values, &c.module, types), ..f.outline() })
        };
        let mut fields = Fields { all: HashMap::new(), inherited: c.fields.inherited.clone() };
        for (key, f) in &c.fields.all {
            let (ann, ty) = ty(&f.ann);
            fields.all.insert(key.clone(), FieldInfo { kind: f.kind.clone(), ann, ty });
        }
        ClassInfo {
            name: Rc::clone(&c.name),
            written: Rc::clone(&c.written),
            values: self.values_with(&c.values, &c.module, types),
            fields,
            methods: c.methods.iter().map(|(n, fs)| (n.clone(), fs.iter().map(method).collect())).collect(),
            module: Rc::clone(&c.module),
            decorated: false,
            iface: c.iface,
            bases: Vec::new(),
            derived: Vec::new(),
        }
    }

    /// 値テンプレートの宣言 `values` の型に、型引数を入れたもの。
    fn values_with(&self, values: &Values, module: &str, types: &HashMap<String, String>) -> Values {
        let mut out = Values::default();
        for (n, t) in values.with_tys() {
            let v = ValueParam { name: n.clone(), ty: subst_type(&t.ann, types), span: t.span.clone() };
            out.push(n.clone(), self.value_ty(&v, module, None, &[]));
        }
        out
    }

    /// モジュール `module` の中で書いた型 `ann` の中の、宣言した名前（`own` のほか）を、モジュール `to` で読める綴りにする。
    fn movable(&self, module: &str, to: &str, ann: &str, own: &[&str]) -> String {
        let home = crate::module_path::home_alias(to, module);
        let declared = |w: &str| {
            let q = qualify(module, w);
            self.names.declares(module, w) || self.consts.contains_key(&q) || self.fixed.contains_key(&q)
        };
        map_type_names(ann, |w| if declared(w) && !own.contains(&w) { format!("{home}.{w}") } else { w.to_string() })
    }

    /// クラス `class` が基底に書いて決めた、trait の値テンプレート。`type_params`: クラスの型引数。
    pub(super) fn derived_values(&self, class: &str, bases: &[String], base_args: &[Vec<String>], dep: Option<&DepSig>, module: &str, type_params: &[String]) -> Vec<Derived> {
        let mut out = Vec::new();
        for (i, base) in bases.iter().enumerate() {
            let of = qualify(module, base);
            let (Some(t), Some(given)) = (self.traits.get(&of), dep.and_then(|d| d.bases.get(i))) else { continue };
            let args = base_args.get(i).into_iter().flatten().cloned();
            let types: HashMap<String, String> = t.params.iter().cloned().zip(args).collect();
            for (v, e) in t.values.iter().zip(given) {
                let declared = if *t.module == *module { v.ty.clone() } else { self.movable(&t.module, module, &v.ty, &[]) };
                let v = ValueParam { ty: subst_type(&declared, &types), ..v.clone() };
                let ty = self.value_ty(&v, module, Some(class), type_params);
                out.push(Derived { of: Rc::from(of.as_str()), name: v.name, expr: e.clone(), ty });
            }
        }
        out
    }

    /// クラス `class`（モジュール `module`）が trait `bases` から継ぐフィールドを足す。別のモジュールの trait のフィールドの型は、
    /// trait のモジュールの名前で読む。
    /// `derived`: 基底に書いて決めた、trait の値テンプレート。
    pub(super) fn inherit_fields(&mut self, class: &str, bases: &[String], base_args: &[Vec<String>], module: &Rc<str>, derived: &[Derived], out: &mut Fields) {
        let mut consts = Vec::new();
        for (i, base) in bases.iter().enumerate() {
            let of = qualify(module, base);
            let Some(t) = self.traits.get(&of) else { continue };
            let args = base_args.get(i).into_iter().flatten().cloned();
            let types: HashMap<String, String> = t.params.iter().cloned().zip(args).collect();
            for f in &t.fields {
                let ann = if t.module == *module {
                    subst_type(&f.ann, &types)
                } else {
                    let own: Vec<&str> = t.params.iter().map(String::as_str).chain(t.values.iter().map(|v| v.name.as_str())).collect();
                    subst_type(&self.movable(&t.module, module, &f.ann, &own), &types)
                };
                if let (FieldKind::Const, Some(e)) = (&f.kind, &f.default) {
                    consts.push((qualify(&qualify(module, class), &f.name), Rc::clone(&t.module), ann.clone(), e.clone()));
                }
                let ty = settle(self.ty_in(&ann, module, Some(class)), derived);
                out.inherit(&of, &f.name, FieldInfo { kind: f.kind.clone(), ann, ty });
            }
        }
        for (q, home, ann, e) in consts {
            self.add_fixed(q, &home, Some(ann), &e);
        }
    }
}
