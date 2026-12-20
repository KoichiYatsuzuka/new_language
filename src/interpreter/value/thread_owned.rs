// value/thread_owned.rs — フラグを持たなかった値の参照の型（object_memory_plan.md 2-10 の ⅳ・D-2）。
//
// 2-10 の ⅲ までは、ジェネレータ・ファイル・`AsyncManager`・`Signal`・`EventLoop`・`FrozenList`・名前空間・C# のオブジェクト・
// `Code`・`Meta` の値を普通の `Rc` で持っていた。共有中の容器（タスクへ `mut` で渡した `list` など）の中に入れると、2 つの
// スレッドが同じ `Rc` の数を原子的でない命令で増減して壊れた。ここでそれぞれをフラグを持てる参照の型にする。
//
// 値の種類ごとの扱い:
// - **持ち主のスレッドだけが使う値**（ジェネレータ・ファイル・`AsyncManager`・`Signal`・`EventLoop`）: `SharedColl` に置く
//   （参照カウントと借用のフラグが原子的になる）。フラグを立てたスレッドを持ち主として中身に書き（`ThreadOwned`・`mark_owned`）、ほかの
//   スレッドが使うとエラー（スレッドに縛られる値の規則・ffi_value_exchange_plan.md 7-19、ジェネレータは利用者の決定 2026-12-05）。
//   中身（止まっている本体・ハンドラ・結果など）は持ち主だけが触るので、中にフラグは立てない。最後の参照をほかのスレッドで
//   捨てたときは中身を捨てずに残す（`CollKind::may_drop_here`: 中身の参照カウントが持ち主のスレッドの値と競合するため）。
// - **どのスレッドでも読める値**: `FrozenList` の中身（平らなバイト列・`SharedColl`）とレイアウト記述子（`ShRc`・再構成用のクラスは
//   `PtRef`）、名前空間（`ShRc`・メンバーにフラグを立てる。`mut` の名前の集合は `Arc`）、C# のオブジェクト（`ShRc`・スタブの
//   クラスは `PtRef`）、`Code`（`ShRc`・中は AST だけ）、`Meta`（`ShRc`・宣言の AST の `Rc` をほかと共有するので、共有中なら
//   捨てない・`ShKind::KEEP_WHEN_SHARED`）。
//
// 型と関数:
// - [`GenRef`] / [`FileRef`] / [`AsyncMgrRef`] / [`SignalRef`] / [`EventLoopRef`] / [`FlatListRef`]: 参照の型
// - [`ThreadOwned`]: 持ち主のスレッドを書くスロット（中身の型ごと）
// - [`mark_owned`]: フラグを立て、新しく立てたら持ち主をこのスレッドにする（`share_mark` から呼ぶ）
// - [`owned_elsewhere`]: 持ち主がほかのスレッドか　[`thread_token`]: このスレッドの番号（0 でない）
// - [`foreign_use_error`]: ほかのスレッドが使ったときのエラーの文
//
// 例:
// ```ignore
// let g: GenRef = SharedColl::from_data(GeneratorState::materialized(vec![]));
// mark_owned(&g);                       // このスレッドが持ち主
// assert!(!owned_elsewhere(g.borrow().owner));
// ```

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

use super::class_ptr::ClassPtr;
use super::coll_ref::{CollKind, SharedColl};
use super::sh_rc::ShKind;
use super::{CsObjectData, FileData, FlatLayout, FlatListData, GeneratorState, MetaValue, NamespaceData, Value};
use crate::interpreter::async_mgr::AsyncManagerData;
use crate::interpreter::event_loop::{EventLoopData, SignalData};

/// ジェネレータ（`Value::Generator`）の状態への参照。持ち主のスレッドだけが使う。
pub type GenRef = SharedColl<GeneratorState>;
/// ファイル（`Value::FileObject`）への参照。持ち主のスレッドだけが使う。
pub type FileRef = SharedColl<FileData>;
/// `AsyncManager`（`Value::AsyncManager`）への参照。持ち主のスレッドだけが使う。
pub type AsyncMgrRef = SharedColl<AsyncManagerData>;
/// `Signal`（`Value::Signal`）への参照。持ち主のスレッドだけが使う。
pub type SignalRef = SharedColl<SignalData>;
/// `EventLoop`（`Value::EventLoop`）への参照。持ち主のスレッドだけが使う。
pub type EventLoopRef = SharedColl<EventLoopData>;
/// `FrozenList` の中身（平らなバイト列）への参照。どのスレッドでも読める。
pub type FlatListRef = SharedColl<FlatListData>;

/// このスレッドの番号（1 から振る・0 は「持ち主なし」に使う）。
pub(crate) fn thread_token() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    thread_local! {
        static TOKEN: u64 = NEXT.fetch_add(1, Ordering::Relaxed);
    }
    TOKEN.with(|t| *t)
}

/// 持ち主 `owner`（中身のスロット・0 は共有していない）がほかのスレッドか。
///
/// 例: `if owned_elsewhere(s.owner) { return Err(foreign_use_error("generator")) }`
#[inline]
pub(crate) fn owned_elsewhere(owner: u64) -> bool {
    owner != 0 && owner != thread_token()
}

/// ほかのスレッドが持ち主の値を使ったときのエラーの文（`kind` は値の種類の名前）。
pub(crate) fn foreign_use_error(kind: &str) -> String {
    format!(
        "RuntimeError: this {kind} belongs to the thread that put it into a shared value and cannot be used from another thread \
         (values shared with an async task through `mut` may hold it, but only that thread can use it)"
    )
}

/// 持ち主のスレッドだけが使う値の中身の型。持ち主を書くスロットのポインタを返す。
pub trait ThreadOwned: CollKind {
    /// 中身 `data` の持ち主のスロット（0 なら共有していない）のポインタ。⚠ 参照を作らない（借用中の中身と重ならないように）。
    ///
    /// # Safety
    /// `data` は生きている中身を指すこと。
    unsafe fn owner_slot(data: *mut Self) -> *mut u64;
}

/// `r` に共有中のフラグを立て、新しく立てたら持ち主をこのスレッドにする。中身にはフラグを立てない（持ち主だけが触る）。
///
/// 例: `Value::Generator(g) => mark_owned(g),`
pub(crate) fn mark_owned<T: ThreadOwned>(r: &SharedColl<T>) {
    if r.mark_shared() {
        // SAFETY: フラグを立てるのは、その値を持つスレッドが 1 つだけのとき（`share_mark` の冒頭）。このスレッドが中身を借りて
        //   いても（本体を走らせている間は借りていない・`gen_next`）、スロットを参照を作らずに書くだけなので重ならない
        unsafe { T::owner_slot(r.data_ptr()).write(thread_token()) };
    }
}

/// `r` をこのスレッドで使ってよいか: 共有中で、持ち主がほかのスレッドならエラー（`kind` はエラーの文に使う値の種類の名前）。
/// ⚠ 中身を借りずに持ち主のスロットを読む（持ち主が書くために借りていても、ほかのスレッドを借用のエラーで落とさない）。
///
/// 例: `check_owner(state, "generator")?;`（`Interpreter::gen_next` の入口）
#[inline]
pub(crate) fn check_owner<T: ThreadOwned>(r: &SharedColl<T>, kind: &str) -> Result<(), String> {
    // SAFETY: スロットはフラグを立てるときに 1 度だけ書き（ほかのスレッドへ渡す前）、以後は書かない
    if r.is_shared() && owned_elsewhere(unsafe { T::owner_slot(r.data_ptr()).read() }) {
        return Err(foreign_use_error(kind));
    }
    Ok(())
}

/// 組み込みの型記述子を 1 度だけ作る（`ShKind::desc` / `CollKind::desc`）。
fn builtin_desc(cell: &'static OnceLock<ClassPtr>, key: &str) -> ClassPtr {
    *cell.get_or_init(|| ClassPtr::builtin(key))
}

/// 持ち主のスレッドだけが使う値の中身の型に `CollKind` と `ThreadOwned` を付ける（スロット `owner` を持つこと）。
macro_rules! thread_owned_kind {
    ($ty:ty, $key:literal) => {
        impl CollKind for $ty {
            #[inline]
            fn desc() -> ClassPtr {
                static DESC: OnceLock<ClassPtr> = OnceLock::new();
                builtin_desc(&DESC, $key)
            }
            /// 中身は持ち主だけが触るのでフラグを立てない。
            fn mark_contents(&self) {}
            /// ほかのスレッドでは中身を捨てない（中身の参照カウントが持ち主のスレッドの値と競合する）。
            fn may_drop_here(&self) -> bool {
                !owned_elsewhere(self.owner)
            }
        }
        impl ThreadOwned for $ty {
            unsafe fn owner_slot(data: *mut Self) -> *mut u64 {
                // SAFETY: 呼ぶ側が `data` の生存を守る。スロットのポインタを求めるだけ
                unsafe { std::ptr::addr_of_mut!((*data).owner) }
            }
        }
    };
}

thread_owned_kind!(GeneratorState, "generator");
thread_owned_kind!(FileData, "file");
thread_owned_kind!(AsyncManagerData, "AsyncManager");
thread_owned_kind!(SignalData, "Signal");
thread_owned_kind!(EventLoopData, "EventLoop");

/// `FrozenList` の中身（平らなバイト列・`Value` を持たない）。
impl CollKind for FlatListData {
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        builtin_desc(&DESC, "FrozenList")
    }
    fn mark_contents(&self) {}
}

/// `FrozenList` のレイアウト記述子（再構成用のクラスは `PtRef`）。
impl ShKind for FlatLayout {
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        builtin_desc(&DESC, "FrozenList layout")
    }
    fn mark_contents(&self) {
        self.class.mark_shared();
        // 入れ子の構造体のスロットのレイアウト
        for (_, ty) in &self.fields {
            if let super::FlatFieldTy::Struct(sub) = ty {
                sub.mark_shared();
            }
        }
    }
}

/// 名前空間（モジュール）。メンバーの値にフラグを立てる。
impl ShKind for NamespaceData {
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        builtin_desc(&DESC, "module")
    }
    fn mark_contents(&self) {
        self.members.values().for_each(Value::mark_shared);
    }
}

/// C# のオブジェクト（スタブのクラスは `PtRef`）。
impl ShKind for CsObjectData {
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        builtin_desc(&DESC, "CsObject")
    }
    fn mark_contents(&self) {
        self.class.mark_shared();
    }
}

/// `Code` の行の配列（AST だけで、`Value` も `Rc` も持たない）。
impl ShKind for Vec<crate::ast::CodeLine> {
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        builtin_desc(&DESC, "Code")
    }
    fn mark_contents(&self) {}
}

/// `Meta` の値。宣言の AST（`decl: Rc<Stmt>`）を展開の表と共有するので、共有中なら最後の参照を捨てても中身を捨てない。
impl ShKind for MetaValue {
    #[inline]
    fn desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        builtin_desc(&DESC, "Meta")
    }
    fn mark_contents(&self) {}
    const KEEP_WHEN_SHARED: bool = true;
}

#[cfg(test)]
mod tests;
