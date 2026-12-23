// ops/type_test.rs — `x is T` の答えを書いた場所ごとに覚える（speed_plan.md 3-14）。VM の `Op::IsType` が使う。
//
// 判定の規則は `type_answer`（typecheck.rs）だけが持つ。ここは、その答えを**次も同じになると分かるときだけ**覚える:
//
// - 組み込みの型の値（数・文字列・リストなど）は値の種類ごと、Arrow のインスタンスはクラスごとに覚える
// - 種類・クラスと名前だけで決まる答え（`TypeAnswer::Fixed`）はそのまま使う。名前を今の大域で引いて決めた答え（`TypeAnswer::Bound`・
//   trait・protocol・別のモジュールから import したクラスや `t.Tag`）は、その名前（`t.Tag` なら `t`）が同じものに束縛されている
//   間だけ使う（[`Binding`]。import をもう一度書けば、同じ名前が別のクラスを指すようになる）
// - 名前が何にも束縛されていないとき（まだ定義していない protocol など）・値が関数・クラス・CPython のオブジェクト・C# のオブジェクトなどの
//   ときは覚えない
//
// ⚠ 覚えた答えは、書いた場所のモジュールの大域で走るときにしか使わない（コードはいつも自分を定義したモジュールの大域で走る・
//   `switch_globals`）。

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use crate::interpreter::value::NsLive;
use crate::interpreter::{ClassPtr, ClassValue, Interpreter, TemplateId, Value, Var};

use super::typecheck::TypeAnswer;

/// `x is T` を書いた場所 1 つ分（`Chunk::type_tests`）。
///
/// - `name`: T の名前（`Chunk::names` の番号）
/// - `negated`: `x is not T` か
/// - `known` / `yes`: 組み込みの型の値の種類（[`kind_bit`]）ごとの、答えを覚えたか・答え。`known` の [`Self::KINDS_BOUND`] は、その答えが
///   `binding` が今も同じときだけ使えるか
/// - `classes`: インスタンスのクラスごとの答え。上位 32 bit がクラスの番号（1 から・0 は空）、下位が答え（[`Self::YES`]）と、
///   `binding` が今も同じときだけ使えるか（[`Self::BOUND`]）
/// - `binding`: `BOUND` の答えを出したときの、名前（`t.Tag` なら `t`）の大域のスロットの番号と束縛
pub struct TypeTest {
    pub name: u32,
    pub negated: bool,
    known: Cell<u32>,
    yes: Cell<u32>,
    classes: [Cell<u64>; Self::WAYS],
    binding: RefCell<Option<(usize, Binding)>>,
}

/// 型の名前の束縛（弱い参照: ポインタの使い回しを防ぎ、クラス → メソッド → チャンクの循環を作らない）。
enum Binding {
    Class(Weak<ClassValue>),
    Template(TemplateId),
    /// trait・protocol の型記述子（解放しない）
    Trait(ClassPtr),
    /// 名前空間の番号（`NamespaceData::id`・使い回さない・object_memory_plan.md 2-10 の ⅳ）
    Module(u64),
}

impl Binding {
    /// `v` が、覚えたときと同じものか。
    #[inline]
    fn is(&self, v: &Value) -> bool {
        match (self, v) {
            (Binding::Class(w), Value::Class(c)) => std::ptr::eq(w.as_ptr(), Rc::as_ptr(c.rc())),
            (Binding::Template(id), Value::TemplateClass(t)) => *id == t.id,
            (Binding::Trait(p), Value::Trait(t) | Value::Protocol(t)) => p == t,
            (Binding::Module(id), Value::Namespace(n)) => *id == n.id.get(),
            _ => false,
        }
    }
}

impl TypeTest {
    /// 覚えるクラスの数。
    const WAYS: usize = 4;
    const YES: u32 = 1;
    const BOUND: u32 = 2;
    /// 覚えた値のうち答えの bit（型記述子のポインタの下位 6 bit・いつも 0）。
    const CODE_MASK: u64 = 63;
    /// `known` のうち、種類の bit（[`kind_bit`]）でない bit: 種類ごとの答えは `binding` が今も同じときだけ使える。
    const KINDS_BOUND: u32 = 1 << 31;

    /// まだ何も覚えていない 1 つ。
    pub fn new(name: u32, negated: bool) -> Self {
        TypeTest {
            name,
            negated,
            known: Cell::new(0),
            yes: Cell::new(0),
            classes: Default::default(),
            binding: RefCell::new(None),
        }
    }

    /// クラス `desc` の答え（`YES` / `BOUND` の組）。覚えていなければ `None`。
    /// 覚えた値は「型記述子のポインタ | 答え」（型記述子は 64 バイト境界なので、下位 6 bit に答えを詰められる・object_memory_plan.md 2-1）。
    #[inline(always)]
    fn class_code(&self, desc: crate::interpreter::ClassPtr) -> Option<u32> {
        let addr = desc.addr() as u64;
        self.classes.iter().map(Cell::get).find(|c| c & !Self::CODE_MASK == addr).map(|c| (c & Self::CODE_MASK) as u32)
    }

    /// クラス `desc` の答えを覚える（同じクラス → 空き → ポインタで決まる 1 つ、の順に場所を選ぶ）。
    fn remember_class(&self, desc: crate::interpreter::ClassPtr, code: u32) {
        let addr = desc.addr() as u64;
        let holder = |a: u64| self.classes.iter().find(|c| c.get() & !Self::CODE_MASK == a);
        let place = holder(addr).or_else(|| holder(0)).unwrap_or(&self.classes[(addr >> 6) as usize % Self::WAYS]);
        place.set(addr | code as u64);
    }

    /// 全部忘れる。
    fn forget(&self) {
        self.known.set(0);
        self.yes.set(0);
        self.classes.iter().for_each(|c| c.set(0));
        self.binding.replace(None);
    }
}

/// 答えが値の種類と名前だけで決まる種類のビット。ほかの値（インスタンス・関数・クラス・CPython のオブジェクトなど）は `None`。
#[inline(always)]
fn kind_bit(v: &Value) -> Option<u32> {
    let kind = match v {
        Value::Int(_) => 0,
        Value::UInt(_) => 1,
        Value::Float(_) => 2,
        Value::Complex(..) => 3,
        Value::Str(_) => 4,
        Value::Bytes(_) => 5,
        Value::Bool(_) => 6,
        Value::None => 7,
        Value::List(_) => 8,
        Value::FrozenList { .. } => 9,
        Value::Dict(_) => 10,
        Value::Tuple(_) => 11,
        Value::Set(_) => 12,
        Value::FrozenSet(_) => 13,
        Value::Generator(_) => 14,
        // ほかは、中身（クラス・CPython の型・`Ptr` の要素の型など）でも決まるので覚えない
        _ => return None,
    };
    Some(1 << kind)
}

impl Interpreter {
    /// `v is name`（`value_is_type` と同じ答え・`negated` は見ない）。覚えた答えがあれば使う。
    ///
    /// - `t`: 書いた場所（中の覚えを書き換える）
    /// - `name`: `t.name` の名前
    #[inline]
    pub(crate) fn test_type(&self, t: &TypeTest, v: &Value, name: &str) -> bool {
        if let Some(answer) = self.known_answer(t, v) {
            debug_assert_eq!(answer, self.value_is_type(v, name), "a remembered answer of `is {name}` changed");
            return answer;
        }
        self.test_type_slow(t, v, name)
    }

    /// 覚えた答え（無ければ `None`）。
    #[inline(always)]
    fn known_answer(&self, t: &TypeTest, v: &Value) -> Option<bool> {
        if let Value::Instance(inst) = v {
            let code = t.class_code(inst.try_borrow().ok()?.class_desc())?;
            if code & TypeTest::BOUND != 0 && !self.binding_holds(t) {
                return None;
            }
            return Some(code & TypeTest::YES != 0);
        }
        let (bit, known) = (kind_bit(v)?, t.known.get());
        if known & bit == 0 || (known & TypeTest::KINDS_BOUND != 0 && !self.binding_holds(t)) {
            return None;
        }
        Some(t.yes.get() & bit != 0)
    }

    /// 名前が、`BOUND` の答えを出したときと同じものに束縛されているか。
    #[inline]
    fn binding_holds(&self, t: &TypeTest) -> bool {
        match &*t.binding.borrow() {
            Some((slot, binding)) => matches!(self.scopes[0].slot(*slot), Some(Var::Immutable(v)) if binding.is(v)),
            None => false,
        }
    }

    /// 型の名前の今の束縛（大域のスロットの番号と束縛）。`Bound` の答えが、この束縛だけで決まるときだけ返す: `T` がクラス・テンプレート・
    /// trait・protocol に束縛されているか、`t.T` の `t` がモジュールで、`T` がその（import が終わったときから変わらない）クラスなど。
    /// 取り込んだテンプレートの具体化 `Box[int]` は、テンプレート `Box` の束縛で決まる（具体化は import のときに全部できている）。
    fn type_binding(&self, name: &str) -> Option<(usize, Binding)> {
        let (first, member) = match self.scopes[0].slot_of(name) {
            Some(_) => (name, None),
            None => {
                let template = crate::template_subst::display_name(name);
                if template.len() != name.len() && self.type_target(name).is_none() {
                    return None;
                }
                match template.split_once('.') {
                    Some((first, member)) => (first, Some(member)),
                    None => (template, None),
                }
            }
        };
        let slot = self.scopes[0].slot_of(first)?;
        let Some(Var::Immutable(value)) = self.scopes[0].slot(slot) else { return None };
        let binding = match (value, member) {
            (Value::Class(c), None) => Binding::Class(Rc::downgrade(c.rc())),
            (Value::TemplateClass(t), None) => Binding::Template(t.id),
            (Value::Trait(t) | Value::Protocol(t), None) => Binding::Trait(*t),
            (Value::Namespace(ns), Some(member)) => {
                // 読むたびに元から引く名前（`Interpreter::namespace_member`）は変わりうる
                let live = match &ns.live {
                    Some(NsLive::Globals(_, names)) => names.contains(member),
                    Some(NsLive::Python(_)) => true,
                    None => false,
                };
                // `a.b.T` は `members` に無いので覚えない（`b` は後から増えるサブモジュールでもありうる）
                match ns.members.get(member) {
                    Some(Value::Class(_) | Value::TemplateClass(_) | Value::Trait(_) | Value::Protocol(_)) if !live => {
                        Binding::Module(ns.id.get())
                    }
                    _ => return None,
                }
            }
            _ => return None,
        };
        Some((slot, binding))
    }

    /// [`Self::test_type`] の覚えていないとき: 判定して、次も同じになる答えなら覚える。
    #[inline(never)]
    fn test_type_slow(&self, t: &TypeTest, v: &Value, name: &str) -> bool {
        let answer = self.type_answer(v, name);
        let yes = answer.answer();
        let desc = match v {
            Value::Instance(inst) => Some(inst.borrow().class_desc()),
            _ => None,
        };
        let kind = kind_bit(v);
        if desc.is_none() && kind.is_none() {
            return yes;
        }
        let bound = matches!(answer, TypeAnswer::Bound(_));
        if bound && !self.binding_holds(t) {
            // 前の束縛で出した答えは使えない
            t.forget();
            let Some(binding) = self.type_binding(name) else { return yes };
            t.binding.replace(Some(binding));
        }
        if let Some(desc) = desc {
            t.remember_class(desc, if bound { TypeTest::BOUND } else { 0 } | if yes { TypeTest::YES } else { 0 });
        } else if let Some(bit) = kind {
            // 種類ごとの答えは、どの種類でも同じ決まり方（組み込みの型の名前なら `Fixed`、ほかの名前なら `Bound`）
            t.known.set(t.known.get() | bit | if bound { TypeTest::KINDS_BOUND } else { 0 });
            t.yes.set(if yes { t.yes.get() | bit } else { t.yes.get() & !bit });
        }
        yes
    }
}

#[cfg(test)]
#[path = "type_test/tests.rs"]
mod tests;
