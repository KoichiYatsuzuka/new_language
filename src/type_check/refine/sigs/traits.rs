// type_check/refine/sigs/traits.rs — クラスが trait から継ぐもの。

use std::collections::HashMap;
use std::rc::Rc;

use super::{qualify, FieldInfo, Tables};
use crate::ast::{Expr, FieldKind, Stmt};
use crate::template_subst::subst_type;

/// trait の宣言のうち、継ぐクラスの表を作るのに使うもの。
#[derive(Debug)]
pub(super) struct TraitDecl {
    /// 型引数の名前
    params: Vec<String>,
    fields: Vec<TraitField>,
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
        let Stmt::TraitDef { name, template_params, body, .. } = def else { return };
        let fields = body.iter().filter_map(|s| match s {
            Stmt::Field { name, kind, type_ann, default, .. } => {
                Some(TraitField { name: name.clone(), kind: kind.clone(), ann: type_ann.clone(), default: default.clone() })
            }
            _ => None,
        });
        let decl = TraitDecl { params: template_params.iter().map(|p| p.name.clone()).collect(), fields: fields.collect() };
        self.traits.insert(qualify(module, name), decl);
    }

    /// クラス `class`（モジュール `module`）が trait `bases` から継ぐフィールドを足す。trait は、同じモジュールのものしか継げない。
    pub(super) fn inherit_fields(&mut self, class: &str, bases: &[String], base_args: &[Vec<String>], module: &Rc<str>, out: &mut Fields) {
        let mut consts = Vec::new();
        for (i, base) in bases.iter().enumerate() {
            let of = qualify(module, base);
            let Some(t) = self.traits.get(&of) else { continue };
            let args = base_args.get(i).into_iter().flatten().cloned();
            let types: HashMap<String, String> = t.params.iter().cloned().zip(args).collect();
            for f in &t.fields {
                let ann = subst_type(&f.ann, &types);
                if let (FieldKind::Const, Some(e)) = (&f.kind, &f.default) {
                    consts.push((qualify(&qualify(module, class), &f.name), ann.clone(), e.clone()));
                }
                let ty = self.ty_in(&ann, module, Some(class));
                out.inherit(&of, &f.name, FieldInfo { kind: f.kind.clone(), ann, ty });
            }
        }
        for (q, ann, e) in consts {
            self.add_fixed(q, module, Some(ann), &e);
        }
    }
}
