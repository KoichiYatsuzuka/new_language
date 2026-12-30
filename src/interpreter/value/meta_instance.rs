// value/meta_instance.rs — 値テンプレートに値を与えたメタ情報（`reflect(V<|3|>)`・metafn_env_plan.md 4-3）。
//
// `reflect(V<|3|>)` は、`reflect(V)` の写しで、値テンプレート `N` を読む所（フィールド・仮引数・戻り値の型と、メソッドの条件）を `3` に置き換えたもの。
// 型変数を置き換えた具体化（`reflect(Box[int])`）と同じ形で読める。

use std::collections::HashMap;
use std::rc::Rc;

use super::core::Value;
use super::meta::MetaValue;
use crate::ast::{DepSig, Expr, SeqEntry, Stmt, UnaryOp};
use crate::ast_rewrite::{in_expr, Rewriter};

/// `m` の値テンプレートに `values` を与えたメタ情報。
pub(super) fn with_values(m: &MetaValue, values: &[Value]) -> Result<Value, String> {
    let mut decl = (*m.decl).clone();
    let wanted = take_values(&mut decl);
    if wanted.is_empty() {
        return Err(format!("MetaError: '{}' has no value templates, so `reflect({}<|..|>)` cannot give them values", m.name, m.name));
    }
    if wanted.len() != values.len() {
        return Err(format!("MetaError: '{}' takes {} value template(s), but `reflect({}<|..|>)` gives {}", m.name, wanted.len(), m.name, values.len()));
    }
    let mut given = Vec::with_capacity(values.len());
    for (p, v) in wanted.iter().zip(values) {
        let Some((value, got)) = literal(v) else {
            return Err(format!(
                "MetaError: `reflect({}<|..|>)` takes int / float / bool / str values, `None` and tuples of them, and the value for `{}` is none of these",
                m.name, p.name
            ));
        };
        // ほかの型（`Option[int]` など）は、差し込んだ後の型検査が見る
        let known = matches!(p.ty.as_str(), "int" | "float" | "bool" | "str") || p.ty.starts_with("tuple[");
        if known && p.ty.split('[').next() != Some(got) && (p.ty.as_str(), got) != ("float", "int") {
            return Err(format!("MetaError: the value template `{}` of '{}' is '{}', but `reflect({}<|..|>)` gives a '{got}'", p.name, m.name, p.ty, m.name));
        }
        given.push((p.name.clone(), value));
    }
    given_to(m, decl, given)
}

/// 型 `t` がクラス・trait・enum なら、そのメタ情報（`f.type.class_info`・metafn_env_plan.md D-13）。`V<|3|>` は、値を与えたもの。
/// `import` したクラスも同じ（使う側が `import` していなくてもよい・D-14）。ほかの型・まだ宣言していないものは `None`。
///
/// ⚠ `reflect(V<|3|>)` と違い、値は書いたままの式で入れる: `class Holder<|N: int|>` の `let v: V<|N|>` なら、`V` の条件の中に `Holder` の `N` が出る。
pub(crate) fn class_info(interp: &crate::interpreter::Interpreter, t: &str) -> Result<Value, String> {
    // 型の全体に付いた値テンプレート（`Box[list[int]<|2|>]<|3|>` の `<|3|>`）の始まり
    let (mut at, mut depth, mut brackets) = (None, 0usize, 0usize);
    crate::dep_syntax::each_char(t, &mut |i, c, quoted| match crate::dep_syntax::delimiter(t, i, quoted) {
        Some(true) => {
            if depth == 0 && brackets == 0 {
                at = Some(i);
            }
            depth += 1;
        }
        Some(false) => depth = depth.saturating_sub(1),
        None if depth == 0 && c == '[' => brackets += 1,
        None if depth == 0 && c == ']' => brackets = brackets.saturating_sub(1),
        None => {}
    });
    let (base, values) = t.split_at(at.unwrap_or(t.len()));
    let Some(Value::Meta(m)) = interp.meta_lookup(base).filter(|v| matches!(v, Value::Meta(m) if matches!(&*m.decl, Stmt::ClassDef { .. } | Stmt::TraitDef { .. } | Stmt::EnumDef { .. }))) else {
        return Ok(Value::None);
    };
    let Some(values) = values.strip_prefix("<|").and_then(|v| v.strip_suffix("|>")) else { return Ok(Value::Meta(m)) };
    let values = crate::meta_expand::exprs_of(values)?;
    let mut decl = (*m.decl).clone();
    let wanted = take_values(&mut decl);
    if wanted.len() != values.len() {
        return Err(format!("MetaError: '{}' takes {} value template(s), but its type '{t}' gives {}", m.name, wanted.len(), values.len()));
    }
    given_to(&m, decl, wanted.into_iter().map(|p| p.name).zip(values).collect())
}

/// 宣言から値テンプレートを取り外す。
fn take_values(decl: &mut Stmt) -> Vec<crate::ast::ValueParam> {
    match dep_of(decl) {
        Some(Some(dep)) => std::mem::take(&mut dep.values),
        _ => Vec::new(),
    }
}

/// 値テンプレートを取り外した宣言 `decl`（`m` の写し）に、値を入れたメタ情報。
fn given_to(m: &MetaValue, mut decl: Stmt, values: Vec<(String, Expr)>) -> Result<Value, String> {
    let home = m.home.as_ref().map(|home| home.with_values(values.iter().map(|(_, e)| e))).transpose()?.map(Rc::new);
    let mut give = Give { values, class: None };
    let shown = give.values.iter().map(|(_, e)| crate::dep_syntax::text(e)).collect::<Option<Vec<_>>>().unwrap_or_default().join(", ");
    give.in_header(&mut decl);
    if matches!(decl, Stmt::ClassDef { .. }) {
        give.class = Some(HashMap::from([("Self".to_string(), format!("{}<|{shown}|>", m.name))]));
    }
    if let Stmt::ClassDef { body, .. } | Stmt::TraitDef { body, .. } = &mut decl {
        for mut st in body {
            while let Stmt::MetaDecorated { target, .. } = st {
                st = target;
            }
            give.in_header(st);
        }
    }
    Ok(Value::Meta(super::ShRc::new(MetaValue { name: format!("{}<|{shown}|>", m.name), decl: Rc::new(decl), home, ..m.clone() })))
}

/// 値テンプレートと条件を持てる宣言の `dep`。
fn dep_of(st: &mut Stmt) -> Option<&mut Option<Box<DepSig>>> {
    match st {
        Stmt::ClassDef { dep, .. } | Stmt::TraitDef { dep, .. } | Stmt::FnDef { dep, .. } => Some(dep),
        _ => None,
    }
}

/// 値を、同じ値になる式と、その型の名前にする。型と条件の中に式として書けない値は `None`。
fn literal(v: &Value) -> Option<(Expr, &'static str)> {
    let negative = |e: Expr| Expr::UnaryOp { op: UnaryOp::Neg, operand: Box::new(e) };
    Some(match v {
        Value::Int(n) if *n >= 0 => (Expr::Int(*n), "int"),
        // 最小の整数は、符号を外すと書けない
        Value::Int(n) => (negative(Expr::Int(n.checked_neg()?)), "int"),
        Value::Float(x) if x.is_nan() => return None,
        Value::Float(x) if x.is_sign_negative() => (negative(Expr::Float(-x)), "float"),
        Value::Float(x) => (Expr::Float(*x), "float"),
        Value::Bool(b) => (Expr::Bool(*b), "bool"),
        Value::Str(s) => (Expr::Str((&**s).into()), "str"),
        Value::None => (Expr::None, "None"),
        Value::Tuple(t) => (Expr::Tuple(t.all_values().iter().map(|x| literal(x).map(|(e, _)| SeqEntry::Item(e))).collect::<Option<_>>()?), "tuple"),
        _ => return None,
    })
}

/// 値テンプレートの名前（`N` と `self.N`）を、与えた値に置き換える。
struct Give {
    values: Vec<(String, Expr)>,
    /// クラスなら、メンバーの型の `Self` を置き換える、値を与えたクラスの型
    class: Option<HashMap<String, String>>,
}

impl Give {
    fn value(&self, name: &str) -> Option<&Expr> {
        self.values.iter().find(|(n, _)| n == name).map(|(_, e)| e)
    }

    fn in_type(&self, t: &mut String) {
        *t = crate::dep_syntax::map_names(t, &mut |name, _| self.value(name).and_then(crate::dep_syntax::enclosed));
        if let Some(class) = &self.class {
            *t = crate::template_subst::subst_type(t, class);
        }
    }

    /// メタ情報が読む部分: 宣言の型と条件。本体の文は射影に出ない。
    fn in_header(&mut self, st: &mut Stmt) {
        if let Some(Some(dep)) = dep_of(st) {
            dep.values.iter_mut().for_each(|p| self.in_type(&mut p.ty));
            dep.cond.iter_mut().chain(dep.bases.iter_mut().flatten()).for_each(|e| in_expr(self, e));
        }
        match st {
            Stmt::FnDef { params, return_type: result, .. } | Stmt::GenDef { params, yield_type: result, .. } => {
                params.iter_mut().filter_map(|p| p.type_ann.as_mut()).chain(result).for_each(|t| self.in_type(t));
            }
            Stmt::Field { type_ann, .. } => self.in_type(type_ann),
            _ => {}
        }
    }
}

impl Rewriter for Give {
    fn expr(&mut self, e: &mut Expr) {
        let name = match e {
            Expr::Ident { name, .. } => name,
            Expr::Attr { object, attr, .. } if matches!(&**object, Expr::Ident { name, .. } if name == "self") => attr,
            _ => return,
        };
        if let Some(value) = self.value(name).cloned() {
            *e = value;
        }
    }
}
