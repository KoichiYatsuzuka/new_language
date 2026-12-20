// value/thread_values.rs — 関数・クラスの値を、共有中はスレッドごとのコピーで使う参照 `PtRef<T>`（object_memory_plan.md 2-10 の ⅲ）。
//
// 関数（`FnValue`）・ジェネレータ関数・関数の多重定義・クラス・テンプレートの値は `Rc` で持たれ、中にメソッドや本体の AST（IC の
// セル）・VM のコードのキャッシュ・捕捉の表・`static mut` のセルを持つ。どれも 1 つのスレッドだけが触る前提なので、非同期タスクと
// `mut` で共有した容器の中にこれらの値があると、参照カウントとキャッシュを 2 つのスレッドが同時に書いた（`mut fs: list[function..]`
// をタスクと呼び出し元が呼び続けると 10 回とも落ちた）。
//
// ⇒ `Value::Function` などの中身を `PtRef<T>` にする（利用者の決定 2026-12-05: 関数とクラスの値は写し、ジェネレータは誤り）:
//
// ```text
// PtRef<T> = ShRc<PtHolder<T>>    ブロックのバイト 0〜7 は管理用の 8 バイト（共有中は原子的に数える・D-2）
// PtHolder { owner: Rc<T>, key }  owner はフラグを立てる前の持ち主のスレッドのもの
// ```
//
// - 共有中でなければ `owner` をそのまま使う（今までと同じ。持つスレッドは 1 つだけ）
// - フラグを立てるとき（その値を持つ唯一のスレッドで・[`PerThread::share`]）: 関数は番号（`key`）を振り、`owner` をこのスレッドの表へ
//   移し、ほかのスレッドのためにディープコピーを予備（プロセスの表・錠つき）に置く。クラスは `thread_classes`（型記述子で引く表）へ置く
// - 共有中は、どのスレッドも自分の表のコピーを使う（[`PtRef::rc`]）。表に無いスレッドは錠を持ったまま予備を深く写して表に入れる
//
// ⚠ コピーは「`let` でタスクへ送った関数」と同じ: 捕捉した値・可変の捕捉（セル）・`static mut` はスレッドごとに別になる。束縛メソッドの
//   レシーバは写さず、同じ値（共有中のフラグを立てる）を指す。
// ⚠ 同一性（`id()`・`==`・`===`・ハッシュ）は `owner` のポインタ（数として読むだけで、ほかのスレッドは中身を読まない）。
// ⚠ 関数の値を捨てたとき（どのスレッドでも）: 共有中なら予備を捨て、捨てたスレッドの表のコピーを捨てる。フラグを立てたスレッドの表へ
//   移した `owner` は、そのスレッドで捨てるか、そのスレッドが終わるまで残る。ほかのスレッドの表のコピーはそのスレッドが終わるまで残る。
//   クラスは捨てない（D-12）。

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::class_ptr::ClassPtr;
use super::sh_rc::{ShKind, ShRc};

/// 共有中はスレッドごとのコピーで使う値の種類（関数・クラス……）。
pub trait PerThread: Sized + 'static {
    /// 組み込みの型記述子（D-13・`ClassPtr::builtin`・種類ごとに 1 つ）。
    fn kind_desc() -> ClassPtr;
    /// フラグを立てるとき（`owner` を持つ唯一のスレッドで）に、どのスレッドからも [`PerThread::lookup`] で引けるようにし、鍵を返す
    /// （0 は使わない）。
    fn share(owner: &Rc<Self>) -> u64;
    /// このスレッドのコピーのポインタ（表の項目・スレッドが終わるまで動かない）。
    fn lookup(key: u64) -> *const Rc<Self>;
    /// 共有中の値の最後の参照を捨てるとき（どのスレッドでも）。⚠ `owner` は捨てない（関数は `share` で表へ移した・クラスは残す）。
    fn release(key: u64);
}

/// [`PtRef`] のブロックの中身。
pub struct PtHolder<T: PerThread> {
    /// フラグを立てる前の持ち主のスレッドの値。⚠ 共有中（`key != 0`）は中身を読まない（ポインタを同一性に使うだけ）・捨てない
    owner: ManuallyDrop<Rc<T>>,
    /// 0 = 共有していない。共有中は [`PerThread::share`] が返した鍵（フラグを立てたスレッドで書き、以後は読むだけ）
    key: Cell<u64>,
}

impl<T: PerThread> ShKind for PtHolder<T> {
    #[inline]
    fn desc() -> ClassPtr {
        T::kind_desc()
    }

    /// フラグを新しく立てたとき（その値を持つ唯一のスレッドで）: ほかのスレッドがコピーを引けるようにする。
    fn mark_contents(&self) {
        self.key.set(T::share(&self.owner));
    }
}

impl<T: PerThread> Drop for PtHolder<T> {
    fn drop(&mut self) {
        let key = self.key.get();
        if key == 0 {
            // SAFETY: 共有していないので、持つのはこのスレッドだけ。これより後に読まない
            unsafe { ManuallyDrop::drop(&mut self.owner) };
        } else {
            T::release(key);
        }
    }
}

/// 関数・クラスなどの値への参照。共有中（D-2）は、使うスレッドのコピーを返す（[`Self::rc`]）。
///
/// メンバー:
/// - `0`（`ShRc<PtHolder<T>>`・private）: ブロック（バイト 0〜7 が管理用の 8 バイト・中身は持ち主の値と鍵）
///
/// 関数:
/// - [`Self::new`] / `From<Rc<T>>`: 包む　`clone`: 参照を 1 つ増やす
/// - [`Self::rc`]: このスレッドの値（`Rc<T>`）　`Deref`: その中身
/// - [`Self::ptr_eq`] / [`Self::addr`]: 同一性（持ち主の値のポインタ）
/// - [`Self::mark_shared`]: 共有中のフラグ（D-2）
///
/// 例:
/// ```ignore
/// let f = PtRef::new(Rc::new(fn_value));
/// let g = f.clone();
/// assert!(PtRef::ptr_eq(&f, &g) && f.name == g.name);
/// ```
pub struct PtRef<T: PerThread>(ShRc<PtHolder<T>>);

impl<T: PerThread> PtRef<T> {
    /// `owner` を包む（共有していない参照）。
    #[inline]
    pub fn new(owner: Rc<T>) -> Self {
        PtRef(ShRc::new(PtHolder { owner: ManuallyDrop::new(owner), key: Cell::new(0) }))
    }

    /// このスレッドの値。共有していなければ持ち主の値、共有中ならこのスレッドの写し。
    ///
    /// 例: `let f: Rc<FnValue> = fv.rc().clone();`
    #[inline(always)]
    pub fn rc(&self) -> &Rc<T> {
        let key = self.0.key.get();
        if key == 0 {
            return &self.0.owner;
        }
        // SAFETY: 表の項目はスレッドが終わるまで動かず、このブロック（鍵）が生きている間は消さない（`release` が消すのは最後の参照を
        //   捨てるときだけ）。返す参照は `&self` より長く生きない
        unsafe { &*T::lookup(key) }
    }

    /// 同じ値か（持ち主の値のポインタ）。⚠ 共有中もポインタを比べるだけで、中身は読まない。
    #[inline]
    pub fn ptr_eq(a: &Self, b: &Self) -> bool {
        a.addr() == b.addr()
    }

    /// 同一性の鍵（持ち主の値のポインタ）。
    #[inline]
    pub fn addr(&self) -> usize {
        Rc::as_ptr(&self.0.owner) as *const () as usize
    }

    /// 共有中のフラグを立てる（D-2）。新しく立てたら、ほかのスレッドがコピーを引けるようにする（[`PerThread::share`]）。
    #[inline]
    pub(crate) fn mark_shared(&self) {
        self.0.mark_shared()
    }

    /// 共有中なら鍵（[`PerThread::share`] が返したもの）。テストが見る。
    #[cfg(test)]
    pub(crate) fn shared_key(&self) -> Option<u64> {
        Some(self.0.key.get()).filter(|&k| k != 0)
    }

    /// ほかに持ち主がいない（参照カウント 1・共有していない・中の `Rc` も 1 つ）なら中身への `&mut`（`Rc::get_mut` と同じ）。
    ///
    /// 例: `if let Some(f) = PtRef::get_mut(&mut fv) { f.captured_env.extend(markers) }`
    pub fn get_mut(this: &mut Self) -> Option<&mut T> {
        let holder = ShRc::get_mut(&mut this.0)?;
        Rc::get_mut(&mut holder.owner)
    }

    /// 中身への `&mut`。ほかに持ち主がいれば中身を写した新しい値にしてから返す（`Rc::make_mut` と同じ）。
    ///
    /// 例: `PtRef::make_mut(&mut fv).group = Some(group)`
    pub fn make_mut(this: &mut Self) -> &mut T
    where
        T: Clone,
    {
        if ShRc::get_mut(&mut this.0).is_none() {
            *this = PtRef::new(Rc::new((**this).clone()));
        }
        let holder = ShRc::get_mut(&mut this.0).expect("a fresh reference has no other holder");
        Rc::make_mut(&mut holder.owner)
    }

    /// ブロックのバイト 0〜7（管理用の 8 バイト）のポインタ（[`ShRc::block_ptr`]・object_memory_plan.md 3-27 の ⅰ）。
    #[inline]
    pub(crate) fn block_ptr(&self) -> *mut u64 {
        self.0.block_ptr()
    }

    /// ポインタが持つ参照を受け取る（[`ShRc::adopt_block`]）。
    ///
    /// # Safety
    /// [`ShRc::adopt_block`] と同じ（`p` はこの `T` の値の [`Self::block_ptr`]）。
    #[inline]
    pub(crate) unsafe fn adopt_block(p: *mut u64) -> Self {
        // SAFETY: 呼ぶ側の約束
        PtRef(unsafe { ShRc::adopt_block(p) })
    }
}

impl PtRef<super::FnValue> {
    /// 関数の値の同一性（等値・ハッシュ・表示）: 束縛メソッドは呼び先（とレシーバ）、ほかは持ち主の値のポインタ（[`Self::addr`]）。
    ///
    /// 例: `ptr_hash(h, f.identity_ptr())`
    pub(crate) fn identity_ptr(&self) -> *const () {
        if self.bound.is_some() {
            return self.rc().identity_ptr();
        }
        self.addr() as *const ()
    }
}

impl<T: PerThread> Clone for PtRef<T> {
    #[inline]
    fn clone(&self) -> Self {
        PtRef(self.0.clone())
    }
}

impl<T: PerThread> std::ops::Deref for PtRef<T> {
    type Target = T;
    #[inline(always)]
    fn deref(&self) -> &T {
        self.rc()
    }
}

impl<T: PerThread> From<Rc<T>> for PtRef<T> {
    #[inline]
    fn from(owner: Rc<T>) -> Self {
        PtRef::new(owner)
    }
}

impl<T: PerThread + std::fmt::Debug> std::fmt::Debug for PtRef<T> {
    /// 包む前（`Rc` の `Debug`）と同じく中身を出す。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

// ---------------------------------------------------------------------------
// 番号で引く表（関数など: 鍵はフラグを立てるたびに振る番号）
// ---------------------------------------------------------------------------

/// ディープコピーを作れる値（[`by_key`] の表で使う）。
pub trait ThreadCopy: Sized + 'static {
    /// ほかの値と `Rc` / `Cell` を共有しないディープコピー（共有中の値は写さずに指してよい: 原子的に数える）。
    fn thread_copy(&self) -> Self;
    /// コピーが写さずに指す値（束縛メソッドのレシーバなど）に共有中のフラグを立てる。フラグを立てるときに 1 回呼ぶ。
    fn mark_kept(&self) {}
}

/// 番号で引く表の実装（関数・ジェネレータ関数・多重定義・テンプレート）。
pub mod by_key {
    use super::*;

    thread_local! {
        /// このスレッドのコピー（鍵 → `Box<Rc<T>>`）。`Box` なので項目のポインタは表が伸びても動かない。
        static COPIES: RefCell<HashMap<u64, Box<dyn Any>>> = RefCell::new(HashMap::new());
    }

    /// 予備（ディープコピー・錠を持ったまま写すだけで、誰も使わない）。
    struct Spare(Box<dyn Any>);
    // SAFETY: 中の `Rc` / `Cell` は予備だけのもの（`ThreadCopy::thread_copy` の写し。共有中の値は原子的に数える）で、`SPARES` の
    //   錠を持つスレッドだけが触る
    unsafe impl Send for Spare {}

    static SPARES: OnceLock<Mutex<HashMap<u64, Spare>>> = OnceLock::new();
    static NEXT_KEY: AtomicU64 = AtomicU64::new(1);

    fn spares() -> std::sync::MutexGuard<'static, HashMap<u64, Spare>> {
        SPARES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`PerThread::share`]: 番号を振り、`owner` をこのスレッドの表へ移し（`owner` の参照を表が持つ）、予備を置く。
    pub fn share<T: ThreadCopy>(owner: &Rc<T>) -> u64 {
        owner.mark_kept();
        let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
        // SAFETY: 持ち主の参照を表へ移す（`PtHolder` は共有中の `owner` を捨てない・読まない）
        let moved: Rc<T> = unsafe { std::ptr::read(owner) };
        let spare = Spare(Box::new(owner.thread_copy()));
        spares().insert(key, spare);
        COPIES.with(|c| c.borrow_mut().insert(key, Box::new(moved)));
        key
    }

    /// [`PerThread::lookup`]。
    pub fn lookup<T: ThreadCopy>(key: u64) -> *const Rc<T> {
        let found = COPIES.with(|c| c.borrow().get(&key).map(|b| b.downcast_ref::<Rc<T>>().map(|r| r as *const Rc<T>)));
        match found {
            Some(Some(p)) => p,
            Some(None) => panic!("internal error: a shared value's copy has another type"),
            None => adopt::<T>(key),
        }
    }

    /// 予備をこのスレッドで深く写して表に入れる。
    #[cold]
    #[inline(never)]
    fn adopt<T: ThreadCopy>(key: u64) -> *const Rc<T> {
        let copy: Rc<T> = {
            let spares = spares();
            let spare = spares
                .get(&key)
                .and_then(|s| s.0.downcast_ref::<T>())
                .unwrap_or_else(|| panic!("internal error: a shared value was not prepared for other threads"));
            Rc::new(spare.thread_copy())
        };
        COPIES.with(|c| {
            let mut c = c.borrow_mut();
            let entry = c.entry(key).or_insert_with(|| Box::new(copy));
            entry.downcast_ref::<Rc<T>>().expect("same key, same type") as *const Rc<T>
        })
    }

    /// 鍵 `key` の予備があるか（テストが見る）。
    #[cfg(test)]
    pub fn has_spare(key: u64) -> bool {
        spares().contains_key(&key)
    }

    /// [`PerThread::release`]: 予備と、このスレッドのコピーを捨てる。
    pub fn release(key: u64) {
        let spare = spares().remove(&key);
        drop(spare);
        // ⚠ 表を借りたままコピーを捨てない（コピーを捨てると中の値の `Drop` が表を引きうる）
        let mine = COPIES.try_with(|c| c.borrow_mut().remove(&key)).ok().flatten();
        drop(mine);
    }
}

// ---------------------------------------------------------------------------
// 種類ごとの実装
// ---------------------------------------------------------------------------

macro_rules! per_thread_by_key {
    ($ty:ty, $kind:literal) => {
        impl PerThread for $ty {
            #[inline]
            fn kind_desc() -> ClassPtr {
                static DESC: OnceLock<ClassPtr> = OnceLock::new();
                *DESC.get_or_init(|| ClassPtr::builtin($kind))
            }
            fn share(owner: &Rc<Self>) -> u64 {
                by_key::share(owner)
            }
            fn lookup(key: u64) -> *const Rc<Self> {
                by_key::lookup::<Self>(key)
            }
            fn release(key: u64) {
                by_key::release(key)
            }
        }
    };
}

per_thread_by_key!(super::FnValue, "function");
per_thread_by_key!(super::GeneratorFnValue, "generator function");
per_thread_by_key!(super::OverloadSet, "function overloads");
per_thread_by_key!(super::TemplateFnValue, "template function");
per_thread_by_key!(super::TemplateClassValue, "template class");
per_thread_by_key!(super::TemplateGenFnValue, "template generator function");

/// クラスは型記述子で引く（`thread_classes`: 共有中のインスタンスのクラスと同じコピーを使う）。クラスは捨てない（D-12）。
impl PerThread for super::ClassValue {
    #[inline]
    fn kind_desc() -> ClassPtr {
        static DESC: OnceLock<ClassPtr> = OnceLock::new();
        *DESC.get_or_init(|| ClassPtr::builtin("class"))
    }
    fn share(owner: &Rc<Self>) -> u64 {
        super::thread_classes::prepare_for_sharing(owner);
        owner.desc.addr() as u64
    }
    fn lookup(key: u64) -> *const Rc<Self> {
        super::thread_classes::class_ptr_for_desc(key as usize)
    }
    /// 持ち主のクラスは捨てない（ほかのスレッドが型記述子を読みうる・D-12 と同じくクラスは残る）。
    fn release(_key: u64) {}
}

#[cfg(test)]
#[path = "thread_values/tests.rs"]
mod tests;
