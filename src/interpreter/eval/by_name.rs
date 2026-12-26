// eval/by_name.rs — 名前を文字列で渡して属性を読み書きする `getattr` / `hasattr` / `setattr`（python_builtins_plan.md のタスク 2-3）。
//
// 名前が実行時に決まるので、型検査はメンバーがあるか・値が宣言の型に合うかを確かめられない。ここで確かめる。

use crate::interpreter::ffi_boundary::{python_verdict, Verdict};
use crate::interpreter::value::{DeclaredType, FieldCheck, NsLive};
use crate::interpreter::{ClassValue, Interpreter, Value};
use crate::vm::op::TypeTag;

impl Interpreter {
    /// `getattr(o, name[, default])`（タスク 2-3）。読みは `o.name` と**同じ経路**（`get_attr_val`）。Arrow のインスタンス・クラスの
    /// private / protected のメンバーはクラスの中からでも `AttributeError`（[`Self::by_name_access`]・D-26）。既定値があれば
    /// `AttributeError` のときだけそれを返す（CPython と同じ）。
    pub(crate) fn py_getattr(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let n = args.len();
        if !(2..=3).contains(&n) {
            return Err(if n < 2 {
                format!("TypeError: getattr expected at least 2 arguments, got {n}")
            } else {
                format!("TypeError: getattr expected at most 3 arguments, got {n}")
            });
        }
        let mut it = args.into_iter();
        let (obj, name, default) = (it.next().expect("n >= 2"), it.next().expect("n >= 2"), it.next());
        let mut name = self.attr_name_arg(&name)?;
        let access = self.by_name_access(&obj, &name);
        // 呼ぶ側が示す条件を持つメソッドは、条件を確かめる入口を読む（dependent_types_plan.md の 3-4）
        let checked = match &obj {
            Value::Instance(i) => i.borrow().class().checked_entry(&name),
            Value::Class(c) => c.checked_entry(&name),
            _ => None,
        };
        name = checked.unwrap_or(name);
        match (access.and_then(|()| self.get_attr_val(obj, &name, None)), default) {
            (Err(e), Some(d)) if self.is_attribute_error(&e) => Ok(d),
            (r, _) => r,
        }
    }

    /// `hasattr(o, name)`（タスク 2-3）。読めれば真、`AttributeError` なら偽、ほかのエラーはそのまま上げる
    /// （CPython も `AttributeError` だけを飲み込む）。private / protected のメンバーは偽（[`Self::by_name_access`]）。
    pub(crate) fn py_hasattr(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [obj, name]: [Value; 2] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: hasattr expected 2 arguments, got {}", a.len()))?;
        let name = self.attr_name_arg(&name)?;
        match self.by_name_access(&obj, &name).and_then(|()| self.get_attr_val(obj, &name, None)) {
            Ok(_) => Ok(Value::Bool(true)),
            Err(e) if self.is_attribute_error(&e) => Ok(Value::Bool(false)),
            Err(e) => Err(e),
        }
    }

    /// `setattr(o, name, v)`（タスク 2-3）。書きは `o.name = v` と同じ経路（`attr_assign_ic`）なので、`static mut`・CPython の
    /// オブジェクトも書け、クラス変数（`const`）への代入の禁止・値の複製の規則がそのまま効く。private / protected のメンバーは `AttributeError`
    /// （[`Self::by_name_access`]）。
    /// ⚠ Arrow のクラスはフィールドを本体で宣言するので、宣言していない名前は作れない（`o.name = v` と同じエラー）。
    pub(crate) fn py_setattr(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [obj, name, val]: [Value; 3] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: setattr expected 3 arguments, got {}", a.len()))?;
        let name = self.attr_name_arg(&name)?;
        self.by_name_access(&obj, &name)?;
        self.set_attr_checked(obj, &name, val)?;
        Ok(Value::None)
    }

    /// `obj.name = val` を、型検査を通らない所（`setattr`・Python）から行う。型に `<| |>` を持つフィールドは、長さを確かめる入口を通す
    /// （dependent_types_plan.md の 3-4）。
    pub(crate) fn set_attr_checked(&mut self, obj: Value, name: &str, val: Value) -> Result<(), String> {
        let setter = match &obj {
            Value::Instance(i) => i.borrow().class().checked_setter(name),
            _ => None,
        };
        if let Some(m) = setter {
            return self.call_instance_method_evaled(obj, &m, vec![(None, val, true)], None, None, true).map(|_| ());
        }
        match &obj {
            Value::Instance(i) => {
                let inst = i.borrow();
                let field = !inst.class().static_vars.contains_key(name) && inst.class().field_index.contains_key(name);
                if field && inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
                    return Err(format!("TypeError: cannot assign to immutable field '{name}'"));
                }
            }
            // Arrow のモジュールの大域は、実行時に宣言の型を持たないので照らせない。型の合わない値を入れるより止める
            Value::Namespace(ns) if matches!(ns.live, Some(NsLive::Globals(..))) => {
                return Err(format!(
                    "TypeError: setattr() cannot assign to a variable of the Arrow module '{0}': write `{0}.{name} = ..`",
                    ns.name
                ));
            }
            _ => {}
        }
        let val = self.admit_by_name(&obj, name, val)?;
        self.attr_assign_ic(obj, name, val, None)
    }

    /// 名前の文字列で書く値を、フィールド・`static mut` の宣言の型と照らす（`float` に入れる `int` は `float` にする）。合わなければ
    /// `TypeError`。宣言の型を知らない名前（CPython のオブジェクトの属性など）はそのまま返す。
    ///
    /// 書いた代入（`o.xs = v`）は型検査が確かめているが、`setattr(o, "xs", v)` は名前が分からないので確かめられない。以前は
    /// `list[int]` のフィールドに `["a"]` が入り、`let n: int = o.xs[0]` が文字列になった（open_bugs.md の #40）。
    fn admit_by_name(&mut self, obj: &Value, name: &str, val: Value) -> Result<Value, String> {
        let declared = match obj {
            Value::Instance(i) => Self::declared_member(i.borrow().class(), name),
            Value::Class(c) => c.static_types.get(name).cloned(),
            Value::Trait(t) => self.trait_static_type(*t, name).cloned(),
            _ => None,
        };
        match declared {
            None => Ok(val),
            Some(t) => {
                self.admit_declared(val, &t).ok_or_else(|| format!("TypeError: value does not match declared type of field '{name}'"))
            }
        }
    }

    /// クラスのインスタンスの、`static mut` かフィールドの宣言の型。
    pub(crate) fn declared_member(class: &ClassValue, name: &str) -> Option<DeclaredType> {
        if let Some(t) = class.static_types.get(name) {
            return Some(t.clone());
        }
        let idx = *class.field_index.get(name)?;
        Some(DeclaredType { tag: *class.field_tags.get(idx)?, check: class.field_checks.get(idx)?.clone() })
    }

    /// 値 `val` が宣言の型 `declared` に入るなら、入れる値（`int` を `float` へ入れるなら `float`）。入らなければ `None`。
    /// 判定できない型（型変数・後から定義するクラス）は通す（`FieldCheck::None`）。
    pub(crate) fn admit_declared(&self, val: Value, declared: &DeclaredType) -> Option<Value> {
        let is_instance_of = |v: &Value, ok: &dyn Fn(&ClassValue) -> bool| matches!(v, Value::Instance(i) if ok(i.borrow().class()));
        let fits = match (declared.tag, &declared.check, &val) {
            (TypeTag::Float, _, Value::Int(n)) => return Some(Value::Float(*n as f64)),
            (TypeTag::Other, FieldCheck::None, _) => true,
            (TypeTag::Other, FieldCheck::Class { name, arrow }, v) => {
                // 組み込みのクラス・外部の言語のクラスのスロットには、インスタンスでない値も入る
                let fits = is_instance_of(v, &|c| FieldCheck::class_fits(c, name, *arrow)) || (arrow.is_none() && !matches!(v, Value::Instance(_)));
                if !fits {
                    // `new_type` の値は、親の型の値にして入れる
                    return self.new_type_as_parent(v, &|c| FieldCheck::class_fits(c, name, *arrow));
                }
                true
            }
            (TypeTag::Other, FieldCheck::Trait(t), v) => is_instance_of(v, &|c| c.desc.is_or_descends(*t)),
            (TypeTag::Other, FieldCheck::Protocol(p), v) => self.has_protocol_members(v, p),
            (TypeTag::Other, FieldCheck::Typed(t), v) => match python_verdict(v, t) {
                Verdict::Ok | Verdict::Unverifiable => true,
                Verdict::Coerce(v) => return Some(v),
                Verdict::Mismatch { .. } | Verdict::Overflow { .. } => false,
            },
            // `new_type` の値は、元の組み込みの型の値にして入れる
            (tag, _, Value::Instance(i)) if i.borrow().class().is_user_new_type() => {
                return self.new_type_value(val.clone(), 0).ok().filter(|v| tag.matches(v));
            }
            (tag, _, v) => tag.matches(v),
        };
        fits.then_some(val)
    }

    /// 名前が文字列の属性の読み書き（`getattr` / `hasattr` / `setattr`）は、Arrow のインスタンス・クラスの public のメンバーだけを
    /// 見る（object_memory_plan.md 3-26・D-26・利用者 2026-12-16）。private / protected なら `AttributeError`。
    /// ⚠ 呼び出しの文脈（クラスのメソッドの中か）は見ない（型検査は名前が分からないので確かめられず、実行時の文脈は生成コードに
    ///   切り替えを強いていた）。Python から見るのと同じ規則（`non_public_member`）。
    /// ⚠ 検査は読み書きの**前**に 1 度だけ: 読み書きが呼ぶ利用者のコード（ディスクリプタの `__get__` など）の中の `self.x` は
    ///   型検査が確かめた形なので止めない（以前の `access_dynamic` はその間も続いていた）。
    /// 例: `hasattr(v, "secret")`（private）は偽、`getattr(v, "secret", 0)` は 0。
    fn by_name_access(&self, obj: &Value, name: &str) -> Result<(), String> {
        let hidden = match obj {
            // trait の値の `const` / `static mut`（`getattr(T, "K")`・open_bugs.md #32）
            Value::Trait(desc) => self.trait_var_hidden(*desc, name).map(|kind| (kind, desc.name().to_string())),
            _ => Self::non_public_member(obj, name),
        };
        match hidden {
            None => Ok(()),
            Some((kind, class)) => Err(format!(
                "AttributeError: '{name}' is {kind} in the Arrow class '{class}'; getattr / hasattr / setattr see only public members"
            )),
        }
    }

    /// 属性の名前の引数（`getattr` / `hasattr` / `setattr`）。文字列でなければ CPython と同じ `TypeError`。
    fn attr_name_arg(&self, v: &Value) -> Result<String, String> {
        match v {
            Value::Str(s) => Ok(s.to_string()),
            other => Err(format!("TypeError: attribute name must be string, not '{}'", self.type_name(other))),
        }
    }
}
