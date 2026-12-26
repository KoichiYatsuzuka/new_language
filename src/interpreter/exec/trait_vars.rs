// exec/trait_vars.rs — trait の本体に書いた `const` / `static mut`（open_bugs.md #32）。
//
// trait の `const K: int = 4` と `static mut c: int = 0` は、trait の定義を実行したときに 1 度だけ評価し、trait（型記述子）ごとに 1 つ持つ。
// 実装するクラスは、同じ値・同じセルを自分の `class_vars` / `static_vars` に入れる（`K` と、修飾した名前 `T::K` の 2 つの名前で）ので、
// `c.K` / `C.K` / `c::T.K` / `T.K` はどれも同じものを読み、`static mut` は実装するクラスの全部で共有する。
//
// ⚠ 以前は、どちらもインスタンスのスロットとして積み、既定値をどこにも入れなかったので、読むと `AttributeError` になり、`static mut` は
//   インスタンスごとの別の値になった。
//
// 本体を持つメソッドも、trait の名前から呼べるように同じ表に入れる（open_bugs.md #94・[`TraitMethod`]）。
//
// ⚠ 型引数を持つ trait（`trait Pool[T]: static mut items: list[T] = []`）は、型引数ごとに別の値を持つ（`Pool[int]` を継ぐクラスと
//   `Pool[str]` を継ぐクラスが同じリストを共有すると、要素の型が壊れる）。評価した値を、型引数ごとに写して使う。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::{Accessibility, FieldKind, Stmt};
use crate::interpreter::value::{ClassPtr, DeclaredType};
use crate::interpreter::{Interpreter, NameIndexMap, NameMap, Value};

/// trait の `const` / `static mut` の値。
#[derive(Clone)]
pub(crate) enum TraitVar {
    Const(Value),
    Static(Rc<RefCell<Value>>),
    /// trait の名前から呼ぶメソッド（`T.m(..)`・open_bugs.md #94）
    Method(TraitMethod),
}

/// 本体を持つ trait のメソッド。
#[derive(Clone)]
pub(crate) enum TraitMethod {
    /// `class_method`（最上位に出した関数・`trait_class_fns.rs`）。第 1 引数に trait 自身が入る
    Class(Value),
    /// `static fn`（同じ）。trait の名前からは呼べない（型検査）が、`class_method` の本体の `cls.s(..)` が呼ぶ
    Static(Value),
    /// ふつうの既定の実装。第 1 引数のインスタンスのクラスが持つ写し（`T::m`）を呼ぶ
    Instance,
}

/// trait の `const` / `static mut`・メソッドの 1 つ（`name`: 宣言の名前・`access`: `private:` などの区分）。
#[derive(Clone)]
pub(crate) struct TraitVarDecl {
    name: String,
    access: Accessibility,
    var: TraitVar,
    /// 宣言の型（`static mut` への `setattr` が照らす）
    declared: DeclaredType,
}

/// （trait の型記述子のポインタ, 型引数を `,` でつないだもの）→ `const` / `static mut`（宣言の順）。型引数の部分が空のものは、trait の
/// 定義で評価した値（型引数の無い trait と、`T.K` の読み書き）。
pub(crate) type TraitVars = HashMap<(usize, String), Rc<Vec<TraitVarDecl>>>;

/// trait の本体に書いたインスタンスのフィールドと、public でないメンバー（`Interpreter::trait_members`）。
///
/// - `fields`: (名前, `mut` か, 型注釈) を宣言の順に。クラスのスロットの並びと実行時の型の確かめ（`build_field_index`）が使う
/// - `access`: public でないメンバー（フィールド・メソッド）の名前 → アクセス可能性
#[derive(Debug, Default)]
pub(crate) struct TraitMembers {
    pub(crate) fields: Vec<(String, bool, String)>,
    pub(crate) access: HashMap<String, Accessibility>,
    /// trait を定義したモジュールの大域
    pub(crate) globals: u32,
}

impl TraitMembers {
    /// 組み込みの `Error`。並びは `value::ERROR_TRAIT_FIELDS`（生成コードが例外のクラスの型記述子を静的に求めるのと同じ・
    /// object_memory_plan.md 3-20 の ⅵ）。
    pub(crate) fn error_trait() -> (ClassPtr, Self) {
        let fields = crate::interpreter::value::ERROR_TRAIT_FIELDS.iter().map(|(n, t)| (n.to_string(), false, t.to_string()));
        (ClassPtr::builtin_trait("Error", false), TraitMembers { fields: fields.collect(), ..Default::default() })
    }
}

impl Interpreter {
    /// trait の定義の `const` / `static mut` を評価して覚える（`exec_trait_def` から）。
    pub(super) fn define_trait_vars(&mut self, desc: ClassPtr, body: &[Stmt]) -> Result<(), String> {
        let mut vars = Vec::new();
        for stmt in body {
            let Stmt::Field { name, kind: kind @ (FieldKind::Const | FieldKind::StaticMut), type_ann, default, access, .. } = stmt
            else {
                continue;
            };
            // `const` に初期値が無い形はパーサが止める。`static mut` は `None`（クラスの `static mut` と同じ）
            let value = match default {
                Some(init) => self.class_var_init(init, type_ann, *kind == FieldKind::Const)?,
                None => Value::None,
            };
            let var = Self::new_trait_var(kind, value);
            vars.push(TraitVarDecl { name: name.clone(), access: access.clone(), var, declared: self.declared_type(type_ann) });
        }
        self.define_trait_methods(desc, body, &mut vars)?;
        if !vars.is_empty() {
            self.trait_vars.insert((desc.addr(), String::new()), Rc::new(vars));
        }
        Ok(())
    }

    /// 定義し終えた trait に、メソッド `members` を足す（REPL・`exec/methods.rs`）。
    pub(super) fn add_trait_methods(&mut self, desc: ClassPtr, members: &[Stmt]) -> Result<(), String> {
        let mut added = Vec::new();
        self.define_trait_methods(desc, members, &mut added)?;
        if !added.is_empty() {
            let vars = self.trait_vars.entry((desc.addr(), String::new())).or_default();
            Rc::make_mut(vars).append(&mut added);
        }
        Ok(())
    }

    /// 本体を持つメソッドを、trait の名前から呼べるように `vars` に足す。
    fn define_trait_methods(&mut self, desc: ClassPtr, body: &[Stmt], vars: &mut Vec<TraitVarDecl>) -> Result<(), String> {
        for stmt in body {
            let (name, access, method) = match stmt {
                Stmt::FnDef { is_abstract: true, .. } => continue,
                Stmt::FnDef { name, access, is_static, is_class_method, .. } if *is_static || *is_class_method => {
                    // 型引数を持つ trait の関数は出していない（名前からは呼べない・型検査）
                    let Some(f) = self.get_val(&crate::trait_class_fns::hoisted_name(desc.name(), name)) else { continue };
                    if !matches!(f, Value::Function(_) | Value::OverloadedFn(_)) {
                        return Err(format!("TypeError: method decorator on '{name}' must return a function, got '{}'", self.type_name(&f)));
                    }
                    (name, access, if *is_static { TraitMethod::Static(f) } else { TraitMethod::Class(f) })
                }
                Stmt::FnDef { name, access, .. } | Stmt::GenDef { name, access, .. } => (name, access, TraitMethod::Instance),
                _ => continue,
            };
            if vars.iter().any(|d| d.name == *name) {
                continue; // 多重定義の 2 つ目から
            }
            vars.push(TraitVarDecl { name: name.clone(), access: access.clone(), var: TraitVar::Method(method), declared: self.declared_type("function") });
        }
        Ok(())
    }

    /// trait の値のメソッドを呼ぶ `T.m(..)`（open_bugs.md #94）。`const` / `static mut` に入った関数も呼べる。
    pub(crate) fn call_trait_method(&mut self, desc: ClassPtr, name: &str, mut evaled: Vec<(Option<String>, Value, bool)>) -> Result<Value, String> {
        let owner = desc.name();
        match self.trait_var(desc, name).cloned() {
            Some(TraitVar::Const(f)) => self.call_value_evaled(f, evaled, name, None, 0),
            Some(TraitVar::Static(cell)) => {
                let f = cell.borrow().clone();
                self.call_value_evaled(f, evaled, name, None, 0)
            }
            Some(TraitVar::Method(TraitMethod::Static(f))) => self.call_value_evaled(f, evaled, name, None, 0),
            Some(TraitVar::Method(TraitMethod::Class(f))) => {
                evaled.insert(0, (None, Value::Trait(desc), true));
                self.call_value_evaled(f, evaled, name, None, 0)
            }
            Some(TraitVar::Method(TraitMethod::Instance)) => {
                let class = match evaled.first() {
                    Some((None, Value::Instance(inst), _)) if inst.borrow().class_desc().is_or_descends(desc) => inst.borrow().class().clone(),
                    Some((_, v, _)) => {
                        return Err(format!("TypeError: '{owner}.{name}' needs an instance of a class that implements '{owner}', got '{}'", self.type_name(v)))
                    }
                    None => return Err(format!("TypeError: '{owner}.{name}' needs an instance of a class that implements '{owner}'")),
                };
                self.eval_class_method(class, &format!("{owner}::{name}"), evaled)
            }
            None => Err(format!("AttributeError: trait '{owner}' has no method '{name}' with a body")),
        }
    }

    fn new_trait_var(kind: &FieldKind, value: Value) -> TraitVar {
        if *kind == FieldKind::Const {
            return TraitVar::Const(value);
        }
        let cell = Rc::new(RefCell::new(value));
        // クラスの `static mut` と同じく、終わるときに中身を捨てる（open_bugs.md #53 ①）
        crate::interpreter::value::register_class_static_cell(&cell);
        TraitVar::Static(cell)
    }

    /// クラスの基底 `bases`（それぞれの型引数 `base_args`）の trait の `const` / `static mut` を、クラスの表 `class_vars` / `static_vars` に
    /// 入れる（`exec_class_def` から）。
    ///
    /// 2 つの trait が同じ名前を持つとき（インスタンスのフィールドも数える）は、修飾した名前だけを入れる（修飾しない名前は型検査の
    /// `AmbiguousTraitField`）。クラスが自分で同じ名前を宣言する形はパーサが止める。
    pub(super) fn inherit_trait_vars(
        &mut self,
        bases: &[String],
        base_args: &[Vec<String>],
        class_vars: &mut NameIndexMap<Value>,
        static_vars: &mut NameMap<Rc<RefCell<Value>>>,
        static_types: &mut NameMap<DeclaredType>,
    ) {
        if self.trait_vars.is_empty() {
            return;
        }
        for (i, base) in bases.iter().enumerate() {
            let Some(Value::Trait(desc)) = self.base_value(base) else { continue };
            let args = base_args.get(i).map_or(&[][..], Vec::as_slice);
            let Some(vars) = self.trait_vars_of(desc, args) else { continue };
            for decl in vars.iter() {
                let elsewhere = bases.iter().any(|b| b != base && self.trait_declares(b, &decl.name));
                let plain = (!elsewhere).then(|| decl.name.clone());
                for name in std::iter::once(crate::trait_home::member_key(base, &decl.name)).chain(plain) {
                    match &decl.var {
                        // メソッドは、写しがクラスの本体に入っている
                        TraitVar::Method(_) => {}
                        TraitVar::Const(v) => {
                            class_vars.insert(name, v.clone());
                        }
                        TraitVar::Static(cell) => {
                            static_types.insert(name.clone(), decl.declared.clone());
                            static_vars.insert(name, cell.clone());
                        }
                    }
                }
            }
        }
    }

    /// クラスの基かフィールドの型に書いた名前 `name`（`Named`・`m.Tag`・別のモジュールの trait の `__mod__.m.tm.Named`）が指す値。
    pub(crate) fn base_value(&self, name: &str) -> Option<Value> {
        if name.contains('.') { self.dotted_value(name) } else { self.get_val(name) }
    }

    /// クラスが基 `base` から継ぐフィールドの型 `ann` を、クラスのモジュールで読める綴りにする。別のモジュールの trait なら、そのモジュールの
    /// 名前を、モジュールの名前から書いた綴り（`Tag` → `__mod__.m.tm.Tag`）に直す。
    pub(crate) fn inherited_type<'a>(&self, base: &str, members: &TraitMembers, ann: &'a str) -> std::borrow::Cow<'a, str> {
        let Some((module, _)) = base.rsplit_once('.').filter(|_| crate::trait_home::is_foreign(base)) else { return ann.into() };
        let heads = ann.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.'))).map(|w| w.split('.').next().unwrap_or(w));
        let own = heads.filter(|n| self.builtin_type_value(n).is_none() && self.global_value_in(members.globals, n).is_some());
        let map: HashMap<String, String> = own.map(|n| (n.to_string(), format!("{module}.{n}"))).collect();
        crate::template_subst::subst_type(ann, &map).into()
    }

    /// クラスの基に書いた名前 `base` が指す trait の、フィールドとアクセス可能性。trait でなければ `None`。
    pub(crate) fn trait_members_of(&self, base: &str) -> Option<&TraitMembers> {
        match self.base_value(base)? {
            Value::Trait(desc) => self.trait_members.get(&desc),
            _ => None,
        }
    }

    /// trait `base` がフィールド・`const` / `static mut` の `name` を宣言しているか。
    fn trait_declares(&self, base: &str, name: &str) -> bool {
        self.trait_members_of(base).is_some_and(|m| m.fields.iter().any(|(n, _, _)| n == name))
            || matches!(self.base_value(base), Some(Value::Trait(desc)) if matches!(self.trait_var(desc, name), Some(TraitVar::Const(_) | TraitVar::Static(_))))
    }

    /// trait `desc` の、型引数 `args` の `const` / `static mut`。型引数があって初めて使う組なら、定義の値を写して作る。
    fn trait_vars_of(&mut self, desc: ClassPtr, args: &[String]) -> Option<Rc<Vec<TraitVarDecl>>> {
        // 型引数の名前は、指すクラスで見分ける（2 つのモジュールの違う `Tag`・`Tag` と `t.Tag`）
        let spelled = |a: &String| {
            crate::template_subst::map_type_names(a, |w| match self.dotted_value(w) {
                Some(Value::Class(c)) => format!("#{}", c.desc.addr()),
                Some(Value::Trait(t) | Value::Protocol(t)) => format!("#{}", t.addr()),
                _ => w.to_string(),
            })
        };
        let key = (desc.addr(), args.iter().map(spelled).collect::<Vec<_>>().join(","));
        if let Some(v) = self.trait_vars.get(&key) {
            return Some(v.clone());
        }
        let defined = self.trait_vars.get(&(desc.addr(), String::new()))?.clone();
        let made: Vec<TraitVarDecl> = defined
            .iter()
            .filter_map(|d| {
                let (kind, value) = match &d.var {
                    TraitVar::Const(v) => (FieldKind::Const, v.clone()),
                    TraitVar::Static(cell) => (FieldKind::StaticMut, cell.borrow().clone()),
                    TraitVar::Method(_) => return None,
                };
                let value = self.copy_for_store(value);
                let var = Self::new_trait_var(&kind, value);
                Some(TraitVarDecl { name: d.name.clone(), access: d.access.clone(), var, declared: d.declared.clone() })
            })
            .collect();
        let made = Rc::new(made);
        self.trait_vars.insert(key, made.clone());
        Some(made)
    }

    /// trait の値から読む `T.K` / `T.c`（無ければ `None`）。
    pub(crate) fn trait_var(&self, desc: ClassPtr, name: &str) -> Option<&TraitVar> {
        self.trait_var_decl(desc, name).map(|d| &d.var)
    }

    /// trait の `static mut` の `name` の宣言の型。
    pub(crate) fn trait_static_type(&self, desc: ClassPtr, name: &str) -> Option<&DeclaredType> {
        self.trait_var_decl(desc, name).map(|d| &d.declared)
    }

    /// trait の値から名前の文字列で読めない（public でない）`const` / `static mut` なら、その種類（`"private"` / `"protected"`）。
    pub(crate) fn trait_var_hidden(&self, desc: ClassPtr, name: &str) -> Option<&'static str> {
        Self::non_public_kind(&self.trait_var_decl(desc, name)?.access)
    }

    fn trait_var_decl(&self, desc: ClassPtr, name: &str) -> Option<&TraitVarDecl> {
        self.trait_vars.get(&(desc.addr(), String::new()))?.iter().find(|d| d.name == name)
    }

    /// 非同期タスクへ送るコピー。クラスのコピーと同じセッション（`class_copy_session`）の中で呼ぶ（`static mut` のセルは、写したクラスが持つ
    /// ものと同じになる）。
    pub(crate) fn trait_vars_for_task(&self) -> TraitVars {
        let copy_var = |v: &TraitVar| match v {
            TraitVar::Const(v) => TraitVar::Const(v.deep_clone()),
            TraitVar::Static(cell) => TraitVar::Static(crate::interpreter::value::copy_static_cell(cell)),
            TraitVar::Method(TraitMethod::Class(f)) => TraitVar::Method(TraitMethod::Class(f.deep_clone())),
            TraitVar::Method(TraitMethod::Static(f)) => TraitVar::Method(TraitMethod::Static(f.deep_clone())),
            TraitVar::Method(TraitMethod::Instance) => TraitVar::Method(TraitMethod::Instance),
        };
        self.trait_vars
            .iter()
            .map(|(k, vars)| {
                let vars = vars
                    .iter()
                    .map(|d| TraitVarDecl {
                        name: d.name.clone(),
                        access: d.access.clone(),
                        var: copy_var(&d.var),
                        declared: d.declared.unshared(),
                    })
                    .collect();
                (k.clone(), Rc::new(vars))
            })
            .collect()
    }

    /// `obj::Trait.attr = value` の代入（評価済みレシーバ版・#27）。
    ///
    /// VM の `Op::SetTraitAttr` とツリーウォークの `attr_assign` の**唯一の実装**。
    /// 可変性検査・不変インスタンス検査・宣言型検査はすべてここに集約する
    /// （`*_evaled` 版とずれた実装を作らない — #22 系列）。
    /// ⚠ `#[inline(never)]`: トレイトフィールド代入は稀なので `attr_assign` へ展開させない。
    #[inline(never)]
    /// ⚠ 格納する値は**入口で**複製する（L4。`set_attr_val` の doc と同じ理由・同じ罠）。
    pub(crate) fn trait_assign_evaled(
        &mut self,
        obj_val: Value,
        trait_name: &str,
        attr: &str,
        rhs: Value,
    ) -> Result<(), String> {
        // ⚠ 借用を取る前に複製する（doc の警告を参照）。
        let rhs = self.copy_for_store(rhs);
        match obj_val {
                Value::Instance(inst_rc) => {
                    // Trait fields are stored with a namespaced key "TraitName::field"
                    let key = crate::trait_home::member_key(trait_name, attr);
                    let inst_class = inst_rc.borrow().class().clone();
                    // アクセス制御チェック（トレイトフィールドのキーで検索）
                    let Some(&idx) = inst_class.field_index.get(&key) else {
                        // trait の `static mut`: 実装するクラスの全部で共有するセルを書き換える（open_bugs.md #32）
                        if let Some(cell) = inst_class.static_vars.get(&key) {
                            *cell.borrow_mut() = rhs;
                            return Ok(());
                        }
                        if inst_class.class_vars.contains_key(&key) {
                            return Err(format!("TypeError: cannot assign to class variable '{attr}' (declared const)"));
                        }
                        return Err(format!(
                            "AttributeError: trait field '{key}' not found on '{}'",
                            inst_class.name
                        ));
                    };
                    let mut inst = inst_rc.borrow_mut();
                    if inst.field_mutable(idx) == Some(false) {
                        return Err(format!(
                            "TypeError: cannot assign to immutable trait field '{attr}'"
                        ));
                    }
                    if inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
                        return Err(format!(
                            "TypeError: cannot assign field '{attr}' on immutable instance"
                        ));
                    }
                    let is_mutable = inst_class.field_mutability.get(&key).copied().unwrap_or(true);
                    if !inst.store_field(idx, rhs, is_mutable) {
                        return Err(format!(
                            "TypeError: value does not match declared type of field '{attr}'"
                        ));
                    }
                    Ok(())
                }
                _ => Err("AttributeError: cannot set trait field on non-instance".to_string()),
            }
    }
}
