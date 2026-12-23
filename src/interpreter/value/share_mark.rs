// value/share_mark.rs — 共有中のフラグ（object_memory_plan.md D-2・2-7・2-10）。
//
// 非同期タスクへ `mut` のまま渡す値（`async_mgr::clone_for_task`）と、そこから届く値すべてに共有中の bit を立てる。立った値の
// 参照カウント・借用の増減は原子的な命令で行う（`inst_ref::mgmt`・`SharedText`）。一度立てたら下ろさない。
//
// フラグを立てる所:
// - タスクへ渡すとき: [`Value::mark_shared`] が値から届く値を全部たどる
// - 共有中の容器・インスタンスへ値を入れたとき: 書く借用を返すときに中を走査する（`CollWriteGuard` / `InstWriteGuard` の
//   `Drop`）か、格納のメソッドが入れる値に立てる（`CollWriteGuard::push` など）
//
// ⚠ フラグを立てるのは、その値を持つスレッドが 1 つだけのとき（まだ共有していない値・書く借用を持つ容器の中の値）。
// ⚠ フラグを持つ値: `str`・`list`・`dict`・インスタンス（2-7）、タプル・`set` / `frozenset`・`bytes`・スライス（2-10・`ShRc` /
//   `SharedColl`）。インスタンスにフラグを立てるときは、そのクラスをほかのスレッドがコピーで引けるようにする（`InstRef::mark_shared`・
//   `thread_classes`）。関数・クラス・テンプレートの値（`PtRef`）は、フラグを立てるとほかのスレッドが自分のコピーを使う
//   （`thread_values`・2-10 の ⅲ）。
// ⚠ ジェネレータ・ファイル・`AsyncManager`・`Signal`・`EventLoop` は、フラグを立てたスレッドが持ち主になり、ほかのスレッドが
//   使うとエラー（中はたどらない）。`FrozenList`・名前空間・C# のオブジェクト・`Code`・`Meta` はどのスレッドでも読める
//   （`thread_owned`・2-10 の ⅳ）。タスクへ `mut` で直に渡したジェネレータとスレッドに縛られる値は、今までどおり切り離した
//   コピーを送る（`async_mgr::clone_for_task`）。
// ⚠ フラグを持たない値: 中に何も持たない値と、`Arc` で数える値（`Ptr`・ネイティブの関数）・CPython のオブジェクト（GIL の下で数える）。
//
// 関数:
// - [`Value::mark_shared`]: 値と、そこから届く値にフラグを立てる
// - [`mark_value_cold`]: 同じ（格納の高速パスから呼ぶ・呼ぶ所に展開させない）
// - [`mark_list_contents`] / [`mark_dict_contents`] / [`mark_inst_contents`] / [`mark_set_contents`]: 容器・インスタンスの中の
//   値にフラグを立てる

use std::sync::OnceLock;

use super::class_ptr::ClassPtr;
use super::coll_ref::CollKind;
use super::sh_rc::ShKind;
use super::thread_owned::mark_owned;
use crate::thread_stack;
use super::{DictData, InstanceData, ListData, SetData, SliceValue, TupleData, Value};

impl Value {
    /// この値と、ここから届く値すべてに共有中のフラグを立てる（D-2・2-7）。もう立っている容器・インスタンスの中はたどらない
    /// （立てたときにたどった。以後に入った値は格納の側が立てる）。
    ///
    /// 例: `let v = var.get_value(); v.mark_shared();`（タスクへ `mut` のまま渡す前）
    pub(crate) fn mark_shared(&self) {
        // 深くつながった値は再帰せずにたどる（open_bugs.md の #59）
        if thread_stack::nearly_full() { self.clone().mark_shared_flat() } else { self.mark_shared_now() }
    }

    #[cold]
    #[inline(never)]
    fn mark_shared_flat(self) {
        thread_stack::flat(move || self.mark_shared_now());
    }

    /// [`Self::mark_shared`] の本体（スタックの残りを見ない）。
    fn mark_shared_now(&self) {
        match self {
            Value::Str(s) => s.mark_shared(),
            Value::List(r) => {
                if r.mark_shared() {
                    // ⚠ 借りられないのは、このスレッドが書くために借りているとき（共有していない値なので）。その借用を返すときに
                    //   中を走査する（`CollWriteGuard` の `scan`: 借りた時点で共有中でなかった）
                    if let Ok(d) = r.try_borrow_now() {
                        mark_list_contents(&d);
                    }
                }
            }
            Value::Dict(r) => {
                if r.mark_shared() {
                    // 借りられないときは上と同じ
                    if let Ok(d) = r.try_borrow_now() {
                        mark_dict_contents(&d);
                    }
                }
            }
            Value::Set(r) => {
                if r.mark_shared() {
                    // 借りられないときは上と同じ
                    if let Ok(d) = r.try_borrow_now() {
                        mark_set_contents(&d);
                    }
                }
            }
            Value::Instance(r) => {
                if r.mark_shared() {
                    // 借りられないときは、その書く借用を返すときに中を走査する（`InstWriteGuard` は共有中なら毎回走査する）
                    if let Ok(inst) = r.try_borrow_now() {
                        mark_inst_contents(&inst);
                    }
                }
            }
            Value::Tuple(t) => t.mark_shared(),
            Value::FrozenSet(s) => s.mark_shared(),
            Value::Bytes(b) => b.mark_shared(),
            Value::Slice(s) => s.mark_shared(),
            // 関数・クラスの値は、ほかのスレッドが自分のコピーを使う（`thread_values`・2-10 の ⅲ）
            Value::Function(f) => f.mark_shared(),
            Value::OverloadedFn(f) => f.mark_shared(),
            Value::GeneratorFn(f) => f.mark_shared(),
            Value::Class(c) => c.mark_shared(),
            Value::TemplateFn(f) => f.mark_shared(),
            Value::TemplateClass(c) => c.mark_shared(),
            Value::TemplateGenFn(f) => f.mark_shared(),
            // 中の値をたどる（ボックスはコピーで共有しない）
            Value::ResultVal { inner, .. } => inner.mark_shared(),
            // 持ち主のスレッドだけが使う値: フラグを立てたスレッドが持ち主（中はたどらない・`thread_owned`・2-10 の ⅳ）
            Value::Generator(g) => mark_owned(g),
            Value::FileObject(f) => mark_owned(f),
            Value::AsyncManager(m) => mark_owned(m),
            Value::Signal(s) => mark_owned(s),
            Value::EventLoop(e) => mark_owned(e),
            // どのスレッドでも読める値（2-10 の ⅳ）
            Value::FrozenList { state, layout } => {
                state.mark_shared();
                layout.mark_shared();
            }
            Value::Namespace(n) => n.mark_shared(),
            Value::CsObject(o) => o.mark_shared(),
            Value::Code(c) => c.mark_shared(),
            Value::Meta(m) => m.mark_shared(),
            // 中に何も持たない値（数・真偽値・None・型の名前など）と、`Arc` で数える値（`Ptr`・ネイティブの関数）・CPython の
            // オブジェクト（GIL の下で数える）
            _ => {}
        }
    }
}

/// [`Value::mark_shared`]（格納の高速パスから呼ぶ・呼ぶ所に展開させない）。
#[cold]
#[inline(never)]
pub(crate) fn mark_value_cold(v: &Value) {
    v.mark_shared();
}

/// list の要素すべてにフラグを立てる（数の配列は中に何も持たない）。
pub(crate) fn mark_list_contents(d: &ListData) {
    if d.is_numeric() {
        return;
    }
    for v in d.iter() {
        v.mark_shared();
    }
}

/// dict のキーと値すべてにフラグを立てる。
pub(crate) fn mark_dict_contents(d: &DictData) {
    for (k, v) in d.iter() {
        k.key.mark_shared();
        v.mark_shared();
    }
}

/// インスタンスのフィールドの値すべてにフラグを立てる（raw の数のフィールドは何も持たない）。
pub(crate) fn mark_inst_contents(inst: &InstanceData) {
    for v in inst.held_values() {
        v.mark_shared();
    }
}

/// set / frozenset の要素すべてにフラグを立て、索引を作っておく（共有中は読みの途中で作らない・`SetData::prepare_shared_reads`）。
pub(crate) fn mark_set_contents(d: &SetData) {
    d.iter().for_each(Value::mark_shared);
    d.prepare_shared_reads();
}

/// 組み込みの型記述子を 1 度だけ作る（`ShKind::desc` / `CollKind::desc`）。
fn builtin_desc(cell: &'static OnceLock<ClassPtr>, key: &str) -> ClassPtr {
    *cell.get_or_init(|| ClassPtr::builtin(key))
}

impl ShKind for TupleData {
    const NESTS: bool = true;
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        builtin_desc(&DESC, "tuple")
    }
    fn mark_contents(&self) {
        self.all_values().iter().for_each(Value::mark_shared);
    }
}

/// `frozenset`（`Value::FrozenSet` の中身）。⚠ `set`（`Value::Set`・下の `CollKind`）とは型記述子が別。
impl ShKind for SetData {
    const NESTS: bool = true;
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        builtin_desc(&DESC, "frozenset")
    }
    fn mark_contents(&self) {
        mark_set_contents(self);
    }
}

impl ShKind for SliceValue {
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        builtin_desc(&DESC, "slice")
    }
    fn mark_contents(&self) {
        [&self.begin, &self.end, &self.step].into_iter().flatten().for_each(Value::mark_shared);
    }
}

/// `set`（`Value::Set` の中身・書ける）。
impl CollKind for SetData {
    const CENSUS: Option<crate::obj_census::ObjKind> = Some(crate::obj_census::ObjKind::Set);
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        builtin_desc(&DESC, "set")
    }
    fn mark_contents(&self) {
        mark_set_contents(self);
    }
}
