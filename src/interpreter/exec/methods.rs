// exec/methods.rs — クラスのメソッドの組み立てと、定義し終えたクラス・trait にメソッドを足す処理（REPL・open_bugs.md #36）。
//
// テンプレートのメソッドの具体化（`conv[int]`）は、展開器がクラスの本体に置く（`meta_expand/method_templates.rs`）。REPL では、前のブロックで
// 定義し終えたクラスの新しい具体化を、後のブロックが求めることがある。そのときは、クラスを定義し直さずにメソッドだけを足す
// （[`Interpreter::define_missing_methods`]）: インスタンス・`static mut`・フィールドの既定値はそのまま。
//
// - 足すのは無かった名前だけなので、メソッドを引く IC も、クラスの覚え（`ClassValue::hook_bits` など）も変わらない。
// - クラスの値は定義したスレッドだけが使う（ほかのスレッドは写しを引く・`value/thread_classes.rs`）。写しの元の予備は作り直す。
// - そのクラスから作った `new_type` は、メソッドの表の写しを持つので、そちらにも足す。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use crate::ast::{Accessibility, Stmt};
use crate::interpreter::value::{ClassPtr, ClassValue};
use crate::interpreter::{FnValue, GeneratorFnValue, Interpreter, NameMap, NameSet, Value, Var};
use crate::nested_templates::{class_like, method_instance_name};
use crate::template_subst::instance_of_entry_type;

/// クラスの本体の `fn` / `gen` から作った、`ClassValue` のメソッドの部分。
#[derive(Default)]
pub(super) struct MethodTable {
    pub(super) methods: NameMap<Vec<Rc<FnValue>>>,
    pub(super) gen_methods: NameMap<Rc<GeneratorFnValue>>,
    pub(super) method_access: NameMap<Accessibility>,
    pub(super) static_method_names: NameSet,
    pub(super) self_static_names: NameSet,
    pub(super) class_method_names: NameSet,
    /// 同じ名前のメソッドを今までに見た数（機械語の本体の記号を決める・full_compile_plan.md 5-6）
    seen: HashMap<String, usize>,
}

impl MethodTable {
    /// クラス `class` の本体の `fn` / `gen` 1 つを足す。
    pub(super) fn define(&mut self, interp: &mut Interpreter, class: &str, member: &Stmt) -> Result<(), String> {
        match member {
            Stmt::FnDef {
                name: mname,
                template_params,
                params,
                body: mbody,
                decorators: mdecs,
                access: macc,
                is_static,
                is_class_method,
                return_type: mret,
                ..
            } => {
                let nth = self.seen.entry(mname.clone()).or_default();
                let closure = interp.native_method_body(class, mname, *nth, false);
                *nth += 1;
                let fn_val = Rc::new(FnValue {
                    native: Default::default(),
                    capture_plan: Default::default(),
                    closure,
                    globals: interp.cur_globals,
                    owner_class: None,
                    name: crate::template_subst::display_name(mname).to_string(),
                    params: params.clone(),
                    body: std::rc::Rc::from(&mbody[..]),
                    captured_env: HashMap::new(),
                    return_type: mret.clone(),
                    // メソッドも値ごとの領域を持つ（`exec_fn_def` と同じ理由・6-3）
                    vm_chunk: Some(Default::default()),
                    bound: None,
                    qualname: Some(interp.method_qualname(class, mname)),
                    group: None,
                });
                // `__cast__[TypeName]` メソッドはキャスト専用のキー名で格納する。
                // テンプレートパラメータの名前（具体型名）をキーとして使用する。
                let storage_name = if mname == "__cast__" && !template_params.is_empty() {
                    crate::interpreter::functions::note_cast_method();
                    format!("__cast__[{}]", template_params[0].name)
                } else {
                    mname.clone()
                };
                if *is_static {
                    self.static_method_names.insert(storage_name.clone());
                    if crate::self_reads::reads_self(mbody, false) {
                        self.self_static_names.insert(storage_name.clone());
                    }
                }
                if *is_class_method {
                    self.class_method_names.insert(storage_name.clone());
                }
                if *macc != Accessibility::Public {
                    self.method_access.insert(storage_name.clone(), macc.clone());
                }
                if mdecs.is_empty() {
                    self.methods.entry(storage_name).or_default().push(fn_val);
                } else {
                    let mut value = Value::Function(crate::interpreter::PtRef::new(fn_val));
                    for dec_expr in mdecs.iter().rev() {
                        let dec = interp.eval_definition_expr(dec_expr)?;
                        value = interp.apply_value_call(dec, value)?;
                    }
                    match value {
                        Value::Function(f) => {
                            self.methods.entry(storage_name).or_default().push(f.rc().clone())
                        }
                        other => return Err(format!(
                            "TypeError: method decorator on '{}' must return a function, got '{}'",
                            mname,
                            interp.type_name(&other)
                        )),
                    }
                }
            }
            Stmt::GenDef {
                name: mname,
                params,
                body: mbody,
                access: macc,
                ..
            } => {
                if *macc != Accessibility::Public {
                    self.method_access.insert(mname.clone(), macc.clone());
                }
                let nth = self.seen.entry(mname.clone()).or_default();
                let closure = interp.native_method_body(class, mname, *nth, true);
                *nth += 1;
                self.gen_methods.insert(
                    mname.clone(),
                    Rc::new(GeneratorFnValue {
                        globals: interp.cur_globals,
                        owner_class: None,
                        name: crate::template_subst::display_name(mname).to_string(),
                        params: params.clone(),
                        body: mbody.clone(),
                        captured_env: HashMap::new(),
                        qualname: Some(interp.method_qualname(class, mname)),
                        group: None,
                        closure,
                    }),
                );
            }
            _ => {}
        }
        Ok(())
    }

    /// 定義し終えたクラスに足す。
    ///
    /// # Safety
    /// `class` の中を指す参照が無いこと（呼ぶのは、文と文の間で、足すメソッドの名前をまだ誰も引いていないとき）。
    unsafe fn add_to(&self, class: &Rc<ClassValue>) {
        {
            // SAFETY: 呼ぶ側の約束。クラスの値を触るのはこのスレッドだけ
            let c = unsafe { &mut *Rc::as_ptr(class).cast_mut() };
            c.methods.extend(self.methods.iter().map(|(n, f)| (n.clone(), f.clone())));
            c.gen_methods.extend(self.gen_methods.iter().map(|(n, f)| (n.clone(), f.clone())));
            c.method_access.extend(self.method_access.iter().map(|(n, a)| (n.clone(), a.clone())));
            c.static_method_names.extend(self.static_method_names.iter().cloned());
            c.self_static_names.extend(self.self_static_names.iter().cloned());
            c.class_method_names.extend(self.class_method_names.iter().cloned());
        }
        crate::interpreter::value::renew_spare(class);
    }
}

impl Interpreter {
    /// REPL の前のブロックで定義したクラス・trait に、`added`（足すメソッドだけを本体に持つ宣言と、それが呼ぶ関数）のメソッドを足す。
    pub(crate) fn define_late_methods(&mut self, added: &[Stmt]) -> Result<(), String> {
        for st in added.iter().filter(|st| crate::nested_templates::is_instance_helper(st)) {
            self.exec(st)?;
        }
        self.define_missing_methods(added)
    }

    /// REPL で入口のファイルの型 `types` を宣言し直した直後に、その型を型引数に持つ具体化（`Box[Mine]`・`conv[Mine]`）を定義し直す。
    /// 具体化の宣言は `stale`（前のブロック）と `done`（このブロックの、もう実行した文）にある。
    ///
    /// ⚠ 以前は前の具体化を使い続けたので、フィールドの型が宣言し直す前のクラスのままだった（open_bugs.md #191）。
    pub(crate) fn redefine_instances_of(&mut self, types: &HashSet<String>, stale: &[Stmt], done: &[Stmt]) -> Result<(), String> {
        if types.is_empty() {
            return Ok(());
        }
        self.forget_instances_of(types);
        self.define_missing_instances(self.cur_globals, stale)?;
        self.define_missing_instances(self.cur_globals, done)
    }

    /// 入口のファイルの型 `types` を型引数に持つ具体化を忘れる（[`Self::define_missing_instances`] が、値の無い名前を定義する）。
    fn forget_instances_of(&mut self, types: &HashSet<String>) {
        let entry = self.cur_globals;
        for g in 0..self.global_scopes.len() as u32 {
            self.switch_globals(g);
            let scope = &mut self.scopes[0];
            let stale: Vec<String> =
                scope.iter().filter(|(n, _)| instance_of_entry_type(n, types, g == entry)).map(|(n, _)| n.to_string()).collect();
            for name in stale {
                scope.insert(name, Var::new(Value::None, false));
            }
        }
        self.switch_globals(entry);
        for class in crate::interpreter::value::own_classes() {
            let stale = |n: &String| instance_of_entry_type(n, types, false);
            if !class.methods.keys().any(stale) && !class.gen_methods.keys().any(stale) {
                continue;
            }
            {
                // SAFETY: ブロックとブロックの間なので、クラスの中を指す参照は無い。クラスの値を触るのはこのスレッドだけ
                let c = unsafe { &mut *Rc::as_ptr(&class).cast_mut() };
                c.methods.retain(|n, _| !stale(n));
                c.gen_methods.retain(|n, _| !stale(n));
            }
            crate::interpreter::value::renew_spare(&class);
        }
    }

    /// 今の大域のクラスと trait に、`body`（モジュールの最上位の文）の宣言にはあるがまだ無い、テンプレートのメソッドの具体化を足す。
    /// 具体化が呼ぶ、最上位に置いた関数（`nested_templates::is_instance_helper`）は、先に定義しておくこと。
    pub(crate) fn define_missing_methods(&mut self, body: &[Stmt]) -> Result<(), String> {
        for st in body {
            let Some((name, members)) = class_like(st) else { continue };
            if !members.iter().any(|m| method_instance_name(m).is_some()) {
                continue;
            }
            match self.scopes[0].get(name).map(|v| v.get_value()) {
                Some(Value::Class(c)) => self.add_missing_to_class(name, &c.rc().clone(), members)?,
                Some(Value::Trait(t)) => self.add_missing_to_trait(t, members)?,
                // protocol の値はメソッドを持たない（`x is P` は宣言の跡だけを見る）。まだ定義していないクラスは、定義するときに全部を持つ
                _ => {}
            }
        }
        Ok(())
    }

    fn add_missing_to_class(&mut self, name: &str, class: &Rc<ClassValue>, members: &[Stmt]) -> Result<(), String> {
        let missing = |m: &&Stmt| method_instance_name(m).is_some_and(|n| !class.methods.contains_key(n) && !class.gen_methods.contains_key(n));
        let mut table = MethodTable::default();
        for m in members.iter().filter(missing) {
            table.define(self, name, m)?;
        }
        if table.seen.is_empty() {
            return Ok(());
        }
        let mut all = vec![class.clone()];
        let mut i = 0;
        while i < all.len() {
            let children = crate::interpreter::value::own_new_types();
            let parent = all[i].clone();
            all.extend(children.into_iter().filter(|c| {
                let p = c.new_type_parent.as_ref().and_then(|p| self.new_type_parent_class(p));
                p.is_some_and(|p| Rc::ptr_eq(&p, &parent))
            }));
            i += 1;
        }
        for c in &all {
            // SAFETY: モジュールの最上位の文の間なので、このクラスの中を指す参照は無い。足すのは、上で無いことを確かめた名前だけ
            unsafe { table.add_to(c) };
        }
        Ok(())
    }

    fn add_missing_to_trait(&mut self, desc: ClassPtr, members: &[Stmt]) -> Result<(), String> {
        let missing: Vec<Stmt> =
            members.iter().filter(|m| method_instance_name(m).is_some_and(|n| self.trait_var(desc, n).is_none())).cloned().collect();
        self.add_trait_methods(desc, &missing)
    }
}
