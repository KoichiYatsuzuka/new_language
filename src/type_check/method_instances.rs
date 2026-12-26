// type_check/method_instances.rs — テンプレートのメソッドと、その具体化（`conv[int]`）の検査（open_bugs.md #36・利用者の決定 2026-12-26）。
//
// 展開器は、`c.conv[int](1)` の `c` のクラスを知らずに、テンプレートのメソッド `conv` を持つ全部のクラスに具体化 `conv[int]` を置く
// （`meta_expand/method_templates.rs`）。`conv[int]` として使わないクラスの本体のエラーは、書いた人のエラーではない:
//
//   class C:                                   class D:
//       fn conv[T](self, let x: T) -> T:           fn conv[T](self, let x: T) -> int:
//           return x                                   return x + 1        # `T` が `str` ならエラー
//   C().conv[str]("a")                         D().conv[int](1)            # `D` の `conv[str]` はどこからも使わない
//
// 具体化の本体で見つけた診断は別に控え（[`TypeChecker::hold_method_instance`]）、`conv[int]` を読んだ式のレシーバの型から、使うものを
// 全部の検査が済んでから決める（[`TypeChecker::settle_method_instances`]）。使わない具体化は、エラーがあれば走らせる前に消す（[`drop_unused`]）。

use std::collections::{HashMap, HashSet};

use super::diagnostics::Diagnostics;
use super::errors::{CallError, StaticTypeError, TypeErrorKind};
use super::types::InferredType;
use super::TypeChecker;
use crate::ast::{Expr, Stmt, TemplateParam};
use crate::nested_templates::{bare_method, class_like, method_instance_name};
use crate::template_imports::arrow_import;
use crate::token::Span;

/// クラスに置いた具体化。
#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) struct MethodId {
    /// クラスを宣言したモジュール（入口は空）と、そこでのクラスの名前
    module: String,
    class: String,
    /// `conv[int]` / `Named::conv[int]`
    method: String,
}

/// `x.conv[int]` を読んだ記録。
struct Use {
    /// 書いてある具体化（ほかの場所なら `None`）
    from: Option<MethodId>,
    /// レシーバのクラス・trait（型が 1 つに決まらなければ `None`: どのクラスでもありうる）
    receiver: Option<String>,
    /// `conv[int]`（trait の名前は付けない）
    name: String,
}

/// テンプレートのメソッドの具体化についての、検査の途中の記録。
#[derive(Default)]
pub(super) struct MethodInstances {
    /// 今検査している具体化
    current: Option<MethodId>,
    uses: Vec<Use>,
    /// 具体化の本体で見つけた診断
    held: Vec<(MethodId, Diagnostics)>,
    /// 具体化のクラスの、型の名前（[`super::registry::TypeRegistry::resolve`]）
    classes: HashMap<MethodId, String>,
    /// 今推論している `x.conv` が、型変数のままの `x.conv[T]` の一部
    naming: bool,
}

/// 使わない具体化のうち、本体にエラーがあるもの。
#[derive(Default)]
pub(super) struct Unused(HashSet<MethodId>);

impl TypeChecker {
    /// クラス・trait の本体のメソッド `name` の検査 `f` を走らせる。具体化なら、見つけた診断を控える。
    pub(super) fn hold_method_instance(&mut self, name: &str, f: impl FnOnce(&mut Self)) {
        let class = self.state.current_class().filter(|_| self.state.in_class_body() && name.ends_with(']'));
        let Some(class) = class.map(str::to_string) else { return f(self) };
        let module = self.registry.scopes.current_module().to_string();
        let resolved = self.registry.resolve(&class).into_owned();
        let id = MethodId { module, class, method: name.to_string() };
        self.method_instances.classes.insert(id.clone(), resolved);
        let mark = self.diags.mark();
        let outer = self.method_instances.current.replace(id.clone());
        f(self);
        self.method_instances.current = outer;
        let found = self.diags.split_off(mark);
        if !found.is_empty() {
            self.method_instances.held.push((id, found));
        }
    }

    /// 具体化 `attr`（`conv[int]`）を、型 `receiver` の値（`None` はどの型でもありうる）から読むことを控える。
    pub(super) fn note_method_use(&mut self, receiver: Option<&InferredType>, attr: &str) {
        if !attr.ends_with(']') {
            return;
        }
        let mut ty = receiver;
        if let Some(InferredType::TypeValOf(inner)) = ty {
            ty = Some(inner);
        }
        let receiver = match ty {
            Some(InferredType::NamedInstance(n)) => Some(self.registry.resolve(n).into_owned()),
            Some(t @ InferredType::GenericInstance { .. }) => self.registry.instance_class(&t.to_string()).cloned(),
            _ => None,
        };
        let from = self.method_instances.current.clone();
        self.method_instances.uses.push(Use { from, receiver, name: bare_method(attr).to_string() });
    }

    /// 使う具体化の診断を戻し、使わないものを返す。
    pub(super) fn settle_method_instances(&mut self) -> Unused {
        let MethodInstances { mut uses, held, classes, .. } = std::mem::take(&mut self.method_instances);
        let mut unused = Unused::default();
        if held.is_empty() {
            return unused;
        }
        // エラーの無い具体化も、別の具体化を使う。使うと分かったものから順にたどる
        let mut reached: Vec<Use> = Vec::new();
        let mut i = 0;
        loop {
            let live;
            (live, uses) = uses.into_iter().partition(|u| match &u.from {
                None => true,
                Some(id) => reached.iter().any(|r| self.may_call(r, &classes[id], &id.method)),
            });
            reached.extend(live);
            if reached.len() == i {
                break;
            }
            i = reached.len();
        }
        for (id, found) in held {
            if reached.iter().any(|u| self.may_call(u, &classes[&id], &id.method)) {
                self.diags.append(found);
            } else if found.has_errors() {
                unused.0.insert(id);
            }
        }
        unused
    }

    /// `used` が、クラス `class` の具体化 `method` を呼びうるか。
    fn may_call(&self, used: &Use, class: &str, method: &str) -> bool {
        used.name == bare_method(method)
            && used.receiver.as_ref().is_none_or(|r| {
                r == class
                    // protocol の型の値は、どのクラスのものでもありうる
                    || self.registry.is_protocol(r)
                    || self.class_implements_trait(class, r)
                    || self.class_implements_trait(r, class)
            })
    }

    /// `class` のメンバー `attr` を、型引数を書かずに読むか呼ぶなら、テンプレートのメソッドでないことを確かめる。
    /// エラーを出したら真（続きの検査は意味が無い）。
    pub(super) fn check_template_method_named(&mut self, class: &str, attr: &str, span: &Span) -> bool {
        if self.template_method(class, attr).is_none() {
            return false;
        }
        let name = format!("{}.{attr}", crate::module_path::shown_type(class));
        let kind = TypeErrorKind::Call(CallError::TemplateMissingTypeArgs { name });
        self.report_error(StaticTypeError { kind, span: Some(span.clone()) });
        true
    }

    /// クラス・trait・protocol `class` のテンプレートのメソッド `name` の型引数の宣言（基底の trait のものも）。
    pub(super) fn template_method(&self, class: &str, name: &str) -> Option<&[TemplateParam]> {
        let own = self.registry.template_method(class, name);
        own.or_else(|| self.registry.class_bases(class)?.iter().find_map(|b| self.registry.template_method(b, name)))
    }

    /// `class` に無いメンバー `attr` を読んだエラー。`conv[int]` の形なら、具体化を置けなかった理由を言う。
    pub(super) fn no_such_member(&self, class: &str, attr: &str) -> TypeErrorKind {
        self.unfit_type_args(class, attr).unwrap_or_else(|| {
            let member = attr.find('[').map_or(attr, |i| &attr[..i]);
            TypeErrorKind::NoSuchMember { class_name: class.to_string(), member: member.to_string() }
        })
    }

    fn unfit_type_args(&self, class: &str, attr: &str) -> Option<TypeErrorKind> {
        let (name, args) = crate::template_subst::split_instance_name(attr).filter(|_| attr.ends_with(']'))?;
        let (params, constraints) = match self.template_method(class, name) {
            Some(ps) => (ps.len(), ps.iter().flat_map(|p| p.constraints.clone()).collect()),
            None if self.member_exists(class, name) => (0, Vec::new()),
            None => return None,
        };
        Some(TypeErrorKind::Call(CallError::MethodTypeArgs {
            method: format!("{}.{name}", crate::module_path::shown_type(class)),
            args,
            params,
            constraints,
        }))
    }

    /// クラス `class` のメソッド `name` が、trait・protocol `base`（`what`）の宣言と同じ数の型引数を取り、宣言より厳しい制約を持たない
    /// ことを確かめる（宣言のとおりに書いた `x.conv[int]` は、どのクラスの `x` でも呼べる）。戻り値は、クラスの型引数の名前を宣言の名前に
    /// 替える表。
    pub(super) fn same_type_params(&self, class: &str, base: &str, name: &str, what: &str) -> Result<HashMap<String, InferredType>, String> {
        let own = self.registry.template_method(class, name).unwrap_or(&[]);
        let declared = self.registry.template_method(base, name).unwrap_or(&[]);
        if own.len() != declared.len() {
            let (got, want) = (own.len(), declared.len());
            return Err(format!("method `{name}` takes {got} type parameter(s) but the {what} declares {want}"));
        }
        for (o, d) in own.iter().zip(declared) {
            let allowed = self.constraints_of(base, d);
            let stricter = |c: &&String| !allowed.contains(&self.constraint_in(class, c));
            if let Some(c) = o.constraints.iter().find(stricter) {
                return Err(format!("type parameter `{}` of method `{name}` requires `{c}`, which the {what} does not", o.name));
            }
        }
        let name_of = |p: &TemplateParam| InferredType::NamedInstance(p.name.clone());
        Ok(own.iter().zip(declared).filter(|(o, d)| o.name != d.name).map(|(o, d)| (o.name.clone(), name_of(d))).collect())
    }

    fn constraints_of(&self, class: &str, p: &TemplateParam) -> Vec<String> {
        p.constraints.iter().map(|c| self.constraint_in(class, c)).collect()
    }

    /// クラス・trait `class` の宣言に書いた制約の名前 `c` が指す trait。
    fn constraint_in(&self, class: &str, c: &str) -> String {
        let home = self.registry.resolve(class);
        let scopes = &self.registry.scopes;
        let Some((module, _)) = scopes.split_module_prefix(&home) else { return self.registry.resolve(c).into_owned() };
        let outer = scopes.enter(module);
        let found = self.registry.resolve(c).into_owned();
        scopes.leave(outer);
        found
    }

    /// 具体化 `f[int]` / `x.conv[T]` の `f` / `x.conv` を推論する（テンプレートを、型引数を書かずに読む形ではない）。
    pub(super) fn walk_template_base(&mut self, base: &Expr) {
        self.method_instances.naming = matches!(base, Expr::Ident { .. } | Expr::Attr { .. } | Expr::TraitAccess { .. });
        self.walk(base);
        self.method_instances.naming = false;
    }

    /// 今推論する `f` / `x.conv` が、[`Self::walk_template_base`] の渡したものか（レシーバの推論には持ち込まない）。
    pub(super) fn take_template_base(&mut self) -> bool {
        std::mem::take(&mut self.method_instances.naming)
    }
}

/// 使わない具体化を、最上位の文の並び `stmts`（と取り込んだモジュール）から消す。本体にエラーがあり、機械語にも VM の命令にもできない。
pub(super) fn drop_unused(stmts: &mut [Stmt], unused: &Unused) {
    if !unused.0.is_empty() {
        drop_in(stmts, "", &unused.0);
    }
}

fn drop_in(stmts: &mut [Stmt], module: &str, unused: &HashSet<MethodId>) {
    for st in stmts {
        if let Some((_, path, _)) = arrow_import(st) {
            let module = crate::module_path::type_module_name(path);
            let (Stmt::Import { body, .. } | Stmt::FromImport { body, .. }) = st else { unreachable!("checked above") };
            drop_in(body, &module, unused);
            continue;
        }
        let Some((name, body)) = class_like(st) else { continue };
        let id = |m: &str| MethodId { module: module.to_string(), class: name.to_string(), method: m.to_string() };
        let gone: HashSet<String> = body.iter().filter_map(method_instance_name).filter(|n| unused.contains(&id(n))).map(str::to_string).collect();
        if gone.is_empty() {
            continue;
        }
        let (Stmt::ClassDef { body, .. } | Stmt::TraitDef { body, .. } | Stmt::ProtocolDef { body, .. }) = st else {
            unreachable!("checked above")
        };
        body.retain(|m| method_instance_name(m).is_none_or(|n| !gone.contains(n)));
    }
}
