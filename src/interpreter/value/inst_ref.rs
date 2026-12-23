// value/inst_ref.rs — インスタンスを指す型 `InstRef`（object_memory_plan.md 1-1・2-2）。
//
// インスタンスは 1 回の確保に置く（2-2・D-14）:
//
// ```text
// [プレフィックス InstanceData（インタープリタだけが使う: Rc<ClassValue>・ブロックのポインタ・8 バイト単位の数・スロットの数）]
// [ブロック: バイト 0〜7 = 管理用の 8 バイト（D-1）・バイト 8〜15 = クラスの型記述子のポインタ・バイト 16〜23 = flags・バイト 24〜 = フィールド（instance::block）]
//
// フィールドは、raw レイアウトのクラスなら C のレイアウトの数、ほかのクラスならスロット（`FieldSlot` = `Option<(Value, bool)>`・40 バイト）の
// 並び（2-3。型ごとに縮めるのは 2-6）。
// ```
//
// `InstRef` はブロックの先頭へのポインタを持つ。参照カウントと借用のフラグはバイト 0〜7（D-1）:
//
// ```text
// bit 63      書くために借りている
// bit 62      共有中（D-2・2-7 で使う。今は立てず、定数も置いていない）
// bit 48〜61  読むために借りている数（14 bit）
// bit 0〜47   参照カウント
// ```
//
// ⚠ 以前（1-1〜2-1）は `Rc<RefCell<InstanceData>>` で、確保が 2 回（`Rc` のボックスとブロック）だった。弱い参照は無い（D-3）。
// ⚠ 参照カウント・借用の増減は原子的でない命令（`Rc` / `RefCell` と同じ）。非同期タスクと `mut` の値を共有すると競合しうるのは
//   以前からの不具合で、共有中の bit（2-7）で直す。⇒ `InstRef` は `Send` / `Sync` でない（中の生のポインタ）。
// ⚠ バイト 0〜7 は**この型だけが読み書きする**。`InstanceData` のメソッドはバイト 8 から先しか触らない（バイト 0〜7 を覆う参照を作らない:
//   借用のフラグの書き換えと重なる）。

use std::marker::PhantomData;
use std::ptr::NonNull;

use super::InstanceData;
use crate::thread_stack;

/// 管理用の 8 バイトの bit と、この 8 バイトを増減する手続き（D-1・D-2・インスタンス・`list` / `dict` で共通）。
///
/// 共有中の bit（D-2・object_memory_plan.md 2-7）が立った管理用の 8 バイトは、非同期タスクのスレッドと呼び出し元のスレッドが同時に増減しうるので、
/// 原子的な命令で増減する。立っていないものは 1 つのスレッドしか触らないので、ふつうの命令で増減する。⚠ どちらの場合もこの 8 バイトは
/// `AtomicU64` として読み書きする（x86 では `Relaxed` の読み書きはふつうの命令と同じ）: 立っているかを見る読みが、別のスレッドの
/// 原子的な書き込みと重なりうるため。⚠ bit は一度立てたら下ろさない（[`mark`]）。
pub(crate) mod mgmt {
    use std::sync::atomic::{fence, AtomicU64, Ordering};

    /// 書くために借りている。
    pub const WRITE: u64 = 1 << 63;
    /// 共有中（非同期タスクへ渡した値・そこから届く値・D-2）。
    pub const SHARED: u64 = 1 << 62;
    /// 読むために借りている数の 1。
    pub const READ1: u64 = 1 << 48;
    /// 読むために借りている数の bit。
    pub const READ_MASK: u64 = 0x3FFF << 48;
    /// 参照カウントの bit。
    pub const COUNT: u64 = (1 << 48) - 1;
    /// 放したブロックの管理用の 8 バイトに書くフラグ（object_memory_plan.md 3-8・`crate::obj_census::POISON_ON` のビルドだけ）。参照カウントが 0 なので、
    /// 生きているブロックの 8 バイトとは重ならない（[`inc`] / [`dec_is_last`] が参照カウント 0 を見たら止める）。
    pub const POISON: u64 = 0x0BAD << 48;
    const _: () = assert!(POISON & COUNT == 0 && POISON & (WRITE | SHARED) == 0, "the poison word has no count and no flag");

    /// 参照カウントの増減の前に、管理用の 8 バイト `w` が放したブロック（参照カウント 0）のものでないかを確かめる（`POISON_ON` のビルドだけ・定数で消える）。
    #[inline(always)]
    fn check_live(w: u64) {
        if crate::obj_census::POISON_ON && w & COUNT == 0 {
            crate::obj_census::freed_touched("instance or collection");
        }
    }

    #[inline(always)]
    fn atom<'a>(p: *mut u64) -> &'a AtomicU64 {
        // SAFETY: 呼ぶ側が生きている管理用の 8 バイト（8 バイト境界）を渡す。`AtomicU64` は `u64` と同じレイアウト
        unsafe { AtomicU64::from_ptr(p) }
    }

    /// 管理用の 8 バイトを読む。
    #[inline(always)]
    pub fn load(p: *mut u64) -> u64 {
        atom(p).load(Ordering::Relaxed)
    }

    /// 参照カウントを 1 足す（あふれたら止める・`Rc` と同じ）。
    #[inline(always)]
    pub fn inc(p: *mut u64) {
        let w = load(p);
        check_live(w);
        if w & SHARED != 0 {
            if atom(p).fetch_add(1, Ordering::Relaxed) & COUNT == COUNT {
                std::process::abort();
            }
            return;
        }
        if w & COUNT == COUNT {
            std::process::abort();
        }
        atom(p).store(w + 1, Ordering::Relaxed);
    }

    /// 参照カウントを 1 減らし、最後の参照だったら真（呼ぶ側が解放する）。
    #[inline(always)]
    pub fn dec_is_last(p: *mut u64) -> bool {
        let w = load(p);
        check_live(w);
        if w & SHARED != 0 {
            return dec_shared(p);
        }
        if w & COUNT != 1 {
            atom(p).store(w - 1, Ordering::Relaxed);
            return false;
        }
        true
    }

    #[cold]
    #[inline(never)]
    fn dec_shared(p: *mut u64) -> bool {
        if atom(p).fetch_sub(1, Ordering::Release) & COUNT != 1 {
            return false;
        }
        // 解放の前に、ほかのスレッドがこの値に行った書き込みを見る（`Arc` と同じ）
        fence(Ordering::Acquire);
        true
    }

    /// 読むために借りる（書くために借りている者がいれば偽）。読みの数があふれたら止める。
    /// 共有中の値は、ほかのスレッドが書いている間は待つ（[`wait_while`]）。
    #[inline(always)]
    pub fn try_read(p: *mut u64) -> bool {
        let w = load(p);
        if w & SHARED != 0 {
            return try_read_shared(p);
        }
        if w & WRITE != 0 {
            return false;
        }
        if w & READ_MASK == READ_MASK {
            super::borrow_failed("too many simultaneous reads");
        }
        atom(p).store(w + READ1, Ordering::Relaxed);
        true
    }

    /// 共有中の値の借用がぶつかったとき、借りている者が返すのを待つ上限。
    ///
    /// 借用はどれも 1 つの操作の間だけなので（利用者のコードを呼ぶ間は持たない）、ほかのスレッドの借用はすぐ返る。上限まで待つのは、このスレッド
    /// 自身が借りているとき（インタープリターの不具合）だけで、そのときは今までどおり借りられなかったことにする。短くしすぎないこと: 借りたまま
    /// OS に止められたスレッドが動き出すまで（込んだ機械で数百ミリ秒）は待つ。
    const CONFLICT_WAIT: std::time::Duration = std::time::Duration::from_secs(if cfg!(test) { 1 } else { 5 });

    /// 共有中の値の `busy` の bit が全部倒れるまで待つ。倒れたら真、[`CONFLICT_WAIT`] を過ぎたら偽。
    ///
    /// ⚠ 以前は待たずに借りられなかったことにしたので、タスクが書いている間に本体が読むとパニックした（open_bugs.md の #9・2026-12-23）。
    #[cold]
    #[inline(never)]
    fn wait_while(p: *mut u64, busy: u64) -> bool {
        for _ in 0..64 {
            std::hint::spin_loop();
            if load(p) & busy == 0 {
                return true;
            }
        }
        let start = std::time::Instant::now();
        while load(p) & busy != 0 {
            let waited = start.elapsed();
            if waited >= CONFLICT_WAIT {
                return false;
            }
            if waited < std::time::Duration::from_millis(1) {
                std::thread::yield_now();
            } else {
                std::thread::sleep(std::time::Duration::from_micros(200));
            }
        }
        true
    }

    /// 書くために借りている者がいないか。共有中の値なら、ほかのスレッドの書く借用が返るのを待つ（借用のフラグを立てずに読む前に見る）。
    #[inline(always)]
    pub fn unwritten(p: *mut u64) -> bool {
        let w = load(p);
        w & WRITE == 0 || (w & SHARED != 0 && wait_while(p, WRITE))
    }

    /// [`try_read`] と同じ。ただし共有中の値でも待たない（このスレッドが書くために借りている間に来うる所が使う）。
    pub fn try_read_now(p: *mut u64) -> bool {
        load(p) & WRITE == 0 && try_read(p)
    }

    /// 共有中の値を読むために借りる。ほかのスレッドが書いている間は待つ。
    #[cold]
    #[inline(never)]
    fn try_read_shared(p: *mut u64) -> bool {
        let mut w = load(p);
        loop {
            if w & WRITE != 0 {
                if !wait_while(p, WRITE) {
                    return false;
                }
                w = load(p);
                continue;
            }
            if w & READ_MASK == READ_MASK {
                super::borrow_failed("too many simultaneous reads");
            }
            match atom(p).compare_exchange_weak(w, w + READ1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(now) => w = now,
            }
        }
    }

    /// 書くために借りる（誰かが借りていれば偽）。共有中の値は、ほかのスレッドが借りている間は待つ（[`wait_while`]）。
    #[inline(always)]
    pub fn try_write(p: *mut u64) -> bool {
        let w = load(p);
        if w & (WRITE | READ_MASK) != 0 {
            return w & SHARED != 0 && try_write_shared(p);
        }
        if w & SHARED != 0 {
            return atom(p).compare_exchange(w, w | WRITE, Ordering::Acquire, Ordering::Relaxed).is_ok()
                || try_write_shared(p);
        }
        atom(p).store(w | WRITE, Ordering::Relaxed);
        true
    }

    /// 共有中の値を書くために借りる。ほかのスレッドが読み書きしている間は待つ。
    #[cold]
    #[inline(never)]
    fn try_write_shared(p: *mut u64) -> bool {
        let mut w = load(p);
        loop {
            if w & (WRITE | READ_MASK) != 0 {
                if !wait_while(p, WRITE | READ_MASK) {
                    return false;
                }
                w = load(p);
                continue;
            }
            match atom(p).compare_exchange_weak(w, w | WRITE, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return true,
                Err(now) => w = now,
            }
        }
    }

    /// 読む借用を返す。
    #[inline(always)]
    pub fn end_read(p: *mut u64) {
        let w = load(p);
        if w & SHARED != 0 {
            atom(p).fetch_sub(READ1, Ordering::Release);
        } else {
            atom(p).store(w - READ1, Ordering::Relaxed);
        }
    }

    /// 書く借用を返す。
    #[inline(always)]
    pub fn end_write(p: *mut u64) {
        let w = load(p);
        if w & SHARED != 0 {
            atom(p).fetch_and(!WRITE, Ordering::Release);
        } else {
            atom(p).store(w & !WRITE, Ordering::Relaxed);
        }
    }

    /// 共有中でない管理用の 8 バイト `w`（[`load`] で読んだもの）の書く借用を返す（読み直さない）。
    #[inline(always)]
    pub fn end_write_unshared(p: *mut u64, w: u64) {
        debug_assert_eq!(w & SHARED, 0);
        atom(p).store(w & !WRITE, Ordering::Relaxed);
    }

    /// 共有中の bit を立てる。新しく立てたら真（中の値もたどる）、もう立っていたら偽。
    #[inline]
    pub fn mark(p: *mut u64) -> bool {
        load(p) & SHARED == 0 && atom(p).fetch_or(SHARED, Ordering::AcqRel) & SHARED == 0
    }
}

/// プレフィックスの大きさ（ブロックはこの直後・8 バイト境界）。
const PREFIX: usize = std::mem::size_of::<InstanceData>();
const _: () = assert!(PREFIX % 8 == 0 && std::mem::align_of::<InstanceData>() <= 8);

/// プレフィックスのクラスを空にして作る試験（object_memory_plan.md 3-19 の ⅱ）。クラスの型記述子だけで作るインスタンス（3-19 の ⅳ）の前に、
/// 空のプレフィックスからクラスを引く経路（`InstanceData::class` が型記述子でこのスレッドの表を引く）を、全部のインスタンスで通す。
/// debug ビルドで `AR_EMPTY_PREFIX_TEST=1` のとき（とテストが [`empty_prefix_test::force`] で頼んだとき）だけ。release では常に偽。
pub(crate) mod empty_prefix_test {
    use std::rc::Rc;

    use super::super::ClassValue;

    #[cfg(debug_assertions)]
    thread_local! {
        static FORCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// このスレッドで、以後作るインスタンスのプレフィックスのクラスを空にするか（テスト用）。
    #[cfg(all(test, debug_assertions))]
    pub(crate) fn force(on: bool) {
        FORCE.with(|f| f.set(on));
    }

    /// `class` のインスタンスのプレフィックスのクラスを空にするか。空にするなら、`class` をこのスレッドの表に入れる（同じ型記述子の別の
    /// クラスが既に入っていれば空にしない: 引いたクラスが作ったクラスと違ってはいけない）。
    #[cfg(debug_assertions)]
    pub(crate) fn wanted(class: &Rc<ClassValue>) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let on = *ON.get_or_init(|| std::env::var_os("AR_EMPTY_PREFIX_TEST").is_some_and(|v| v == "1")) || FORCE.with(|f| f.get());
        on && class.desc.desc().flags & super::super::DESC_LAYOUT != 0 && super::super::thread_classes::hold(class)
    }

    #[cfg(not(debug_assertions))]
    #[inline(always)]
    pub(crate) fn wanted(_class: &Rc<ClassValue>) -> bool {
        false
    }
}

/// 借りられないときのパニック（呼ぶ所に展開させない・`RefCell` の `panic_already_borrowed` と同じ）。
#[cold]
#[inline(never)]
#[track_caller]
pub(crate) fn borrow_failed(what: &str) -> ! {
    panic!("{what}")
}

/// 共有中の値を借りられなかったとき、ほかのスレッドが返すのを待って借り直す（open_bugs.md #9）。`word` は管理用の 8 バイト。
/// 借りるのは中身を読み書きする短い間だけなので、タスクと重なっただけならすぐに借りられる。同じスレッドが重ねて借りた誤りは待っても
/// 借りられないので、1 秒で `None`（呼ぶ側がパニックにする）。
/// ⚠ 値の途中の状態を読まないようにするだけで、タスクと本体の書き込みの順は決めない（同期ではない）。
#[cold]
#[inline(never)]
pub(crate) fn wait_shared<G>(word: *mut u64, try_borrow: impl Fn() -> Option<G>) -> Option<G> {
    if mgmt::load(word) & mgmt::SHARED == 0 {
        return None;
    }
    let end = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while std::time::Instant::now() < end {
        std::thread::yield_now();
        if let Some(g) = try_borrow() {
            return Some(g);
        }
    }
    None
}

/// 借りられなかった（書くために借りている者がいる・読み書きを重ねて借りようとした）。
///
/// 例: `let Ok(inst) = r.try_borrow() else { return None };`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstBorrowError;

impl std::fmt::Display for InstBorrowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the instance is already borrowed")
    }
}

/// インスタンスへの参照（共有・可変）。`Value::Instance` の中身。
///
/// メンバー:
/// - `block`（`NonNull<u64>`・private）: ブロックのバイト 0〜7（管理用の 8 バイト）のポインタ。プレフィックス [`InstanceData`] はその直前
///
/// 関数:
/// - [`Self::new`]: 作りたてのインスタンス（[`NewInstance`]）を共有できる参照にする
/// - `borrow` / `borrow_mut` / `try_borrow` / `try_borrow_mut` / `try_borrow_unguarded`: 中身を読む・書くために借りる
/// - `ptr_eq` / `addr`: 同一性（同じインスタンスか・同一性の鍵）
/// - `strong_count`: 参照カウント（コピーを省けるかの判定 `is_unshared` が使う）
/// - [`Self::block_ptr`]: ブロックのポインタ（生成コードへ渡す）
/// - `clone`（`Clone`）: 参照を 1 つ増やす（インスタンスは写さない）
///
/// 例:
/// ```ignore
/// let r = InstRef::new(InstanceData::new_empty(class, 0));
/// let r2 = r.clone();               // 同じインスタンスを指す
/// assert!(InstRef::ptr_eq(&r, &r2));
/// r.borrow_mut().set_flags(0);
/// ```
///
/// ⚠ `repr(transparent)`: 並びはブロックのポインタ 8 バイト（`*mut u64`）と同じ。`Vec<InstRef>` の中身はブロックのポインタの配列として生成コードへ
/// 渡し、`Value::Instance` の中の `InstRef` のスロットへ生成コードがブロックのポインタを書く（ループ変数のピン留めのスロット・object_memory_plan.md
/// 3-1 の ⅱ の ⑤）。
#[repr(transparent)]
pub struct InstRef {
    block: NonNull<u64>,
    _not_send: PhantomData<*mut InstanceData>,
}

/// 作りたてのインスタンス（誰とも共有していない）。`InstanceData` として読み書きでき（借用のフラグを立てない）、
/// [`InstRef::new`] で共有できる参照になる。`InstanceData::new_empty` / `from_c_bytes` / `copy_of` が作る。
///
/// メンバー:
/// - `0`（`InstRef`・private）: 参照カウント 1 の参照（ほかに参照も借用も無い）
///
/// 例:
/// ```ignore
/// let mut inst = InstanceData::new_empty(class, 0);
/// inst.store_field(0, Value::Int(1), true);
/// let r = InstRef::new(inst);
/// ```
pub struct NewInstance(InstRef);

impl InstRef {
    /// プレフィックスとブロックを 1 回で確保して、参照カウント 1 の参照を作る（`instance.rs` の作る関数が使う）。
    ///
    /// - `class`: プレフィックスのクラス
    /// - `words`: ブロックの8 バイト単位の数（`block::HEAD_WORDS` 以上）
    /// - `slots`: ブロックの中のスロット（`Value`）の数（raw レイアウトのクラスは 0）
    /// - `ext`: プレフィックスの前に置くビット列の 8 バイト単位の数（可変のフラグ・48 番目から先の初期化のフラグ・2-6 の ⅱ。0 で埋めてある）
    /// - `init`: ブロックの先頭へのポインタを受け取り、バイト 8 から先を書く。先頭の 8 バイト（と、スロットの無いクラスの raw フィールド）は 0 で埋めてある。
    ///   ⚠ スロットの 8 バイトは埋めない（object_memory_plan.md 3-7）: 初期化のフラグの無いスロットは誰も読まない（捨てる・写す・読むのはどれもフラグのあるスロット
    ///   だけ）。値を置いたスロットは、初期化のフラグも立てること
    pub(super) fn alloc(
        class: Option<std::rc::Rc<super::ClassValue>>,
        desc: super::ClassPtr,
        words: usize,
        slots: usize,
        ext: usize,
        init: impl FnOnce(*mut u64),
    ) -> NewInstance {
        assert!(words >= super::block::HEAD_WORDS, "an instance block has at least the head words");
        let layout = Self::layout(ext, words);
        // SAFETY: 大きさは 0 でない（プレフィックスがある）
        // ⚠ 0 で埋める確保（`alloc_zeroed`）にしない: スロットの 8 バイトまで埋めると、k5（インスタンスを作るだけの区間）が 3% 遅い（3-7）
        let base = unsafe { std::alloc::alloc(layout) };
        if base.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        // SAFETY: 確保した領域の中（ビット列・プレフィックスの直後・8 バイト境界）
        let block = unsafe { NonNull::new_unchecked(base.add(ext * 8 + PREFIX).cast::<u64>()) };
        // ビット列と先頭の 8 バイトは 0 から。スロットの無いクラス（raw レイアウト）は raw フィールドも 0 から（C の構造体の読まれていない
        // フィールドも 0 で渡す）。スロットの 8 バイトは埋めない（上の doc）
        let zeroed_words = if slots > 0 { super::block::HEAD_WORDS } else { words };
        // SAFETY: どちらも確保した領域の中
        unsafe {
            std::ptr::write_bytes(base, 0, ext * 8);
            std::ptr::write_bytes(block.as_ptr(), 0, zeroed_words);
        }
        // SAFETY: ブロックは 8 × `words` バイト。バイト 0〜7 は参照カウント 1、バイト 8 から先は呼ぶ側が書く
        unsafe {
            block.as_ptr().write(1);
            init(block.as_ptr());
            let prefix = match class {
                Some(c) if empty_prefix_test::wanted(&c) => None,
                c => c,
            };
            base.add(ext * 8).cast::<InstanceData>().write(InstanceData::from_parts(prefix, desc, block, words, slots, ext));
        }
        crate::obj_census::made(crate::obj_census::ObjKind::Instance);
        NewInstance(InstRef { block, _not_send: PhantomData })
    }

    /// 最後の参照を捨てるときの、プレフィックスの中身（クラス・スロットの値〔`InstanceData` の `Drop`〕）を捨てて確保を返す経路。
    /// ⚠ 呼ぶ所に展開させない（`Rc` の `drop_slow` と同じ）。展開すると `Value` を捨てる所すべてに値の解放が入り、VM の
    ///   実行の環が太る（2-2 の初めの形で、VM の k1・k3 が 5〜8% 遅くなった）。
    ///
    /// # Safety
    /// `self` が最後の参照であること（参照カウント 1）。
    #[cold]
    #[inline(never)]
    unsafe fn free(&mut self) {
        // 深くつながった値は再帰せずに捨てる（open_bugs.md の #59）。スロットを持たないインスタンスは中に何も持たない
        // SAFETY: 最後の参照なので、プレフィックスは生きている
        if thread_stack::nearly_full() && unsafe { (*self.prefix()).slots() } > 0 {
            // SAFETY: 最後の参照を渡す（`self` はこの後使われない）
            return unsafe { Self::free_flat(self.block) };
        }
        // SAFETY: 呼ぶ側の約束
        unsafe { self.free_now() }
    }

    /// 最後の参照 `block` を、再帰せずに捨てる。⚠ `free` に書くと、普通の解放が遅くなる（退避するレジスタが増える）。
    ///
    /// # Safety
    /// [`Self::free`] と同じ。
    #[cold]
    #[inline(never)]
    unsafe fn free_flat(block: NonNull<u64>) {
        let mut last = std::mem::ManuallyDrop::new(InstRef { block, _not_send: PhantomData });
        // SAFETY: 呼ぶ側の約束（最後の参照）
        thread_stack::flat(move || unsafe { last.free_now() });
    }

    /// [`Self::free`] の本体（スタックの残りを見ない）。
    ///
    /// # Safety
    /// [`Self::free`] と同じ。
    #[inline(always)]
    unsafe fn free_now(&mut self) {
        debug_assert_eq!(self.word() & (mgmt::WRITE | mgmt::READ_MASK), 0, "an instance freed while borrowed");
        let prefix = self.prefix();
        // SAFETY: 最後の参照。プレフィックスは `alloc` が書いた `InstanceData`、確保は同じ大きさで返す
        unsafe {
            let (words, ext) = ((*prefix).words(), (*prefix).ext_words());
            std::ptr::drop_in_place(prefix);
            crate::obj_census::freed(crate::obj_census::ObjKind::Instance);
            // 放したブロックのフラグ（3-8）。feature のビルドは確保を返さない（フラグをアロケータに上書きさせない・`QUARANTINE`）
            if crate::obj_census::POISON_ON {
                self.block.as_ptr().write(mgmt::POISON);
            }
            if crate::obj_census::QUARANTINE {
                return;
            }
            std::alloc::dealloc(prefix.cast::<u8>().sub(ext * 8), Self::layout(ext, words));
        }
    }

    fn layout(ext: usize, words: usize) -> std::alloc::Layout {
        std::alloc::Layout::from_size_align(ext * 8 + PREFIX + words * 8, 8).expect("instance layout")
    }

    /// 作りたてのインスタンスを共有できる参照にする（写さない）。
    ///
    /// 例: `InstRef::new(InstanceData::new_empty(class, 0))`
    #[inline]
    pub fn new(inst: NewInstance) -> InstRef {
        inst.0
    }

    #[inline(always)]
    fn word(&self) -> u64 {
        mgmt::load(self.block.as_ptr())
    }

    /// 共有中の bit を立てる（D-2・2-7）。新しく立てたら真。
    /// 立てる前に、クラスをほかのスレッドが引けるようにする（object_memory_plan.md 2-10・`thread_classes`: 共有中のインスタンスの
    /// クラスは、使うスレッドのコピーを引く）。
    #[inline]
    pub(crate) fn mark_shared(&self) -> bool {
        if self.word() & mgmt::SHARED != 0 {
            return false;
        }
        // SAFETY: まだ共有中でないので、このスレッドだけが持つ。クラスのスロットは作った後に書かない
        let class = unsafe { InstanceData::own_class_of(self.prefix()) };
        super::thread_classes::prepare_for_sharing(class);
        mgmt::mark(self.block.as_ptr())
    }

    /// 共有中の bit（D-2）が立っているか。
    #[inline]
    pub(crate) fn is_shared(&self) -> bool {
        self.word() & mgmt::SHARED != 0
    }

    #[inline(always)]
    fn prefix_nn(&self) -> NonNull<InstanceData> {
        // SAFETY: プレフィックスはブロックの直前（`alloc`）で、null でない
        unsafe { NonNull::new_unchecked(self.prefix()) }
    }

    #[inline(always)]
    fn prefix(&self) -> *mut InstanceData {
        // SAFETY: プレフィックスはブロックの直前（`alloc`）
        unsafe { self.block.as_ptr().cast::<u8>().sub(PREFIX).cast::<InstanceData>() }
    }

    /// 読むために借りる。書くために借りている者がいればパニックする（`RefCell::borrow` と同じ。共有中なら、返すのを待つ・[`wait_shared`]）。
    ///
    /// 例: `let n = r.borrow().boxed_fields().len();`
    #[inline]
    #[track_caller]
    pub fn borrow(&self) -> InstReadGuard<'_> {
        match self.try_borrow() {
            Ok(g) => g,
            Err(_) => wait_shared(self.block.as_ptr(), || self.try_borrow().ok())
                .unwrap_or_else(|| borrow_failed("already mutably borrowed: the instance is being written")),
        }
    }

    /// 書くために借りる。誰かが借りていればパニックする（`RefCell::borrow_mut` と同じ。共有中なら、返すのを待つ・[`wait_shared`]）。
    ///
    /// 例: `r.borrow_mut().flags_or(INST_IMMUTABLE);`
    #[inline]
    #[track_caller]
    pub fn borrow_mut(&self) -> InstWriteGuard<'_> {
        match self.try_borrow_mut() {
            Ok(g) => g,
            Err(_) => wait_shared(self.block.as_ptr(), || self.try_borrow_mut().ok())
                .unwrap_or_else(|| borrow_failed("already borrowed: the instance is being read or written")),
        }
    }

    /// 読むために借りる。書くために借りている者がいれば `Err`（パニックしない）。読みの数が 14 bit を超えるならパニックする
    /// （`RefCell` の数があふれたときと同じ扱い）。
    ///
    /// 例: `let Ok(inst) = r.try_borrow() else { return None };`
    #[inline]
    pub fn try_borrow(&self) -> Result<InstReadGuard<'_>, InstBorrowError> {
        if !mgmt::try_read(self.block.as_ptr()) {
            return Err(InstBorrowError);
        }
        Ok(InstReadGuard { data: self.prefix_nn(), block: self.block, _life: PhantomData })
    }

    /// [`Self::try_borrow`] と同じ。ただし共有中でも、書くために借りている者を待たない。
    /// このスレッド自身が書くために借りている間に来うる所が使う（待つと返る者がいない）。
    pub(crate) fn try_borrow_now(&self) -> Result<InstReadGuard<'_>, InstBorrowError> {
        if !mgmt::try_read_now(self.block.as_ptr()) {
            return Err(InstBorrowError);
        }
        Ok(InstReadGuard { data: self.prefix_nn(), block: self.block, _life: PhantomData })
    }

    /// 書くために借りる。誰かが借りていれば `Err`（パニックしない）。
    ///
    /// 例: `let Ok(mut inst) = r.try_borrow_mut() else { return false };`
    #[inline]
    pub fn try_borrow_mut(&self) -> Result<InstWriteGuard<'_>, InstBorrowError> {
        if !mgmt::try_write(self.block.as_ptr()) {
            return Err(InstBorrowError);
        }
        Ok(InstWriteGuard { data: self.prefix_nn(), block: self.block, _life: PhantomData })
    }

    /// 借用のフラグを立てずに読む（`RefCell::try_borrow_unguarded` と同じ）。書くために借りている者がいれば `Err`。
    ///
    /// # Safety
    /// 返した参照を使い終わるまで、誰もこのインスタンスを書くために借りないこと。
    // 使うのはネイティブのコールバックだけ（評価コアのビルドでは使わない・instance.rs の先頭と同じ）
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    #[inline]
    pub unsafe fn try_borrow_unguarded(&self) -> Result<&InstanceData, InstBorrowError> {
        if !mgmt::unwritten(self.block.as_ptr()) {
            return Err(InstBorrowError);
        }
        // SAFETY: 呼ぶ側が上の条件を守る
        Ok(unsafe { &*self.prefix() })
    }

    /// ブロックのバイト 0〜7（管理用の 8 バイト）のポインタ。生成コードはここから決まった位置（`block`）を読み書きする。
    ///
    /// ポインタを作るだけなら安全だが、読み書きするときは、その間に誰もこのインスタンスを借りないことを呼ぶ側が保証する
    /// （生成コードへブロックのポインタを渡す経路・copy_alloc_speed_plan.md D-13 ④）。⚠ バイト 0〜7 は書かないこと。
    ///
    /// 例: `let block = rc.block_ptr();`
    // 使うのはネイティブのコールバックだけ（評価コアのビルドでは使わない）
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    #[inline]
    pub fn block_ptr(&self) -> *mut u64 {
        self.block.as_ptr()
    }

    /// 参照カウントを 1 足す。`InstRef` は作らない（呼ぶ側が値をビット単位で写して作る）。
    /// `Value::clone` を通さずに `Value::Instance` を写す高速パス（call_speed_plan.md 5-1）が使う。
    ///
    /// # Safety
    /// 足した 1 つ分の参照を、`std::ptr::read` などで `InstRef`（を含む `Value`）を 1 つ作って持つこと。
    /// 作らなければリークし、2 つ作れば解放済みのメモリを使う。
    ///
    /// 例: `unsafe { r.increment_strong_count(); std::ptr::read(v) }`（`v: &Value` が `r` を持つ）
    #[inline(always)]
    pub unsafe fn increment_strong_count(&self) {
        mgmt::inc(self.block.as_ptr());
    }

    /// ブロックの先頭へのポインタ `p` のインスタンスの参照カウントを 1 足す（生成コードの持っているポインタ・object_memory_plan.md 3-9・
    /// `owned_addr::retain`）。
    ///
    /// # Safety
    /// `p` は生きているインスタンスの [`Self::block_ptr`]。
    pub(crate) unsafe fn retain_block(p: *mut u64) {
        mgmt::inc(p);
    }

    /// ブロックの先頭へのポインタ `p` のインスタンスの参照を 1 つ手放す（0 になったら放す・`owned_addr::release`）。
    ///
    /// # Safety
    /// `p` は生きているインスタンスの [`Self::block_ptr`] で、呼ぶ側が参照を 1 つ持っていること。
    pub(crate) unsafe fn release_block(p: *mut u64) {
        // SAFETY: 呼ぶ側が持つ 1 つの参照をここで作って捨てる
        drop(InstRef { block: unsafe { NonNull::new_unchecked(p) }, _not_send: PhantomData });
    }

    /// ブロックの先頭へのポインタ `p` のインスタンスを指す参照を 1 つ作る（参照カウントを 1 足す・`owned_addr::to_value`）。
    ///
    /// # Safety
    /// `p` は生きているインスタンスの [`Self::block_ptr`]。
    pub(crate) unsafe fn clone_from_block(p: *mut u64) -> InstRef {
        mgmt::inc(p);
        // SAFETY: 上で 1 つ足した。null でない
        InstRef { block: unsafe { NonNull::new_unchecked(p) }, _not_send: PhantomData }
    }

    /// ブロックの先頭へのポインタ `p` のインスタンスの参照を、呼ぶ側の持つ 1 つから受け取って作る（参照カウントは変えない・生成コードの持っている
    /// ポインタをアリーナへ移す `owned_addr::take_value`・object_memory_plan.md 3-10）。[`Self::into_block`] の逆。
    ///
    /// # Safety
    /// `p` は生きているインスタンスの [`Self::block_ptr`] で、呼ぶ側が参照を 1 つ持っていること（その参照は返す値が持つ）。
    pub(crate) unsafe fn adopt_block(p: *mut u64) -> InstRef {
        // SAFETY: 呼ぶ側が守る
        InstRef { block: unsafe { NonNull::new_unchecked(p) }, _not_send: PhantomData }
    }

    /// 参照を 1 つ持ったまま、ブロックの先頭へのポインタにする（参照カウントは変えない・生成コードの持っているポインタになる・3-10）。
    /// [`Self::adopt_block`] か `owned_addr::release` で戻すこと（戻さなければリーク）。
    ///
    /// 例: `let p = InstRef::new(data).into_block();`
    pub(crate) fn into_block(self) -> *mut u64 {
        let p = self.block.as_ptr();
        std::mem::forget(self);
        p
    }

    /// 参照カウントを数えないコピー（同じブロックを指す）。捨てても参照カウントを減らさない（`ManuallyDrop`）。
    /// ネイティブのループ変数のピン留めのスロット（`native_api::arena_store`・object_memory_plan.md 3-1 の ⅱ の ⑤）が、要素を
    /// 持つ並びに生かしてもらいながら要素を指すのに使う。
    ///
    /// # Safety
    /// コピーを使う間、`self` の指すインスタンスをほかの参照が生かしていること。コピーを `ManuallyDrop` から出して捨てないこと。
    ///
    /// 例: `let a = unsafe { r.alias_unowned() };`
    // 使うのはネイティブのコールバックだけ（評価コアのビルドでは使わない）
    #[cfg_attr(not(feature = "native"), allow(dead_code))]
    #[inline]
    pub unsafe fn alias_unowned(&self) -> std::mem::ManuallyDrop<InstRef> {
        std::mem::ManuallyDrop::new(InstRef { block: self.block, _not_send: PhantomData })
    }

    /// `a` と `b` が同じインスタンスを指すか（`===`・コピーの判定）。
    ///
    /// 例: `if InstRef::ptr_eq(&a, &b) { .. }`
    #[inline]
    pub fn ptr_eq(a: &InstRef, b: &InstRef) -> bool {
        a.block == b.block
    }

    /// 同一性の鍵（インスタンスのブロックのポインタ）。同じインスタンスを指す参照は同じ値を返し、生きている別のインスタンスとは
    /// 違う値になる。⚠ 解放した後は別のインスタンスが同じ値を使いうるので、生かしている間だけ鍵にすること。
    ///
    /// 例: `seen.insert(r.addr())`
    #[inline]
    pub fn addr(&self) -> usize {
        self.block.as_ptr() as usize
    }

    /// 参照カウント（このインスタンスを指す `InstRef` の数）。
    ///
    /// 例: `r.strong_count() <= 1`
    #[inline]
    pub fn strong_count(&self) -> usize {
        (self.word() & mgmt::COUNT) as usize
    }
}

impl Clone for InstRef {
    /// 参照を 1 つ増やす（インスタンスは写さない）。数があふれたら止める（`Rc` と同じ）。
    #[inline]
    fn clone(&self) -> InstRef {
        // SAFETY: すぐ下で 1 つ作る
        unsafe { self.increment_strong_count() };
        InstRef { block: self.block, _not_send: PhantomData }
    }
}

impl Drop for InstRef {
    /// 参照を 1 つ減らし、0 になったらプレフィックスの中身（クラス・フィールドの値）を捨てて確保を返す（[`InstRef::free`]）。
    #[inline]
    fn drop(&mut self) {
        if !mgmt::dec_is_last(self.block.as_ptr()) {
            return;
        }
        // SAFETY: 最後の参照
        unsafe { self.free() }
    }
}

impl std::fmt::Debug for InstRef {
    /// 包む前（`Rc<RefCell<InstanceData>>` の `Debug`）と同じ形に出す。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.try_borrow_now() {
            Ok(inst) => f.debug_struct("RefCell").field("value", &*inst).finish(),
            Err(_) => f.write_str("RefCell { value: <borrowed> }"),
        }
    }
}

impl std::ops::Deref for NewInstance {
    type Target = InstanceData;
    #[inline]
    fn deref(&self) -> &InstanceData {
        // SAFETY: 作りたてで、ほかに参照も借用も無い
        unsafe { &*self.0.prefix() }
    }
}

impl std::ops::DerefMut for NewInstance {
    #[inline]
    fn deref_mut(&mut self) -> &mut InstanceData {
        // SAFETY: 同上
        unsafe { &mut *self.0.prefix() }
    }
}

impl std::fmt::Debug for NewInstance {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

/// 読むための借用（`std::cell::Ref` に当たる）。捨てると読みの数を 1 減らす。
/// ⚠ プレフィックスとブロックのポインタをそのまま持つ（`Ref` と同じ形）。`&InstRef` を持って毎回ポインタを求めると、読みが 1 段深くなる
///   （2-2 の初めの形で、VM の k2 が 7% 遅くなった）。
pub struct InstReadGuard<'a> {
    data: NonNull<InstanceData>,
    block: NonNull<u64>,
    _life: PhantomData<&'a InstRef>,
}

impl std::ops::Deref for InstReadGuard<'_> {
    type Target = InstanceData;
    #[inline(always)]
    fn deref(&self) -> &InstanceData {
        // SAFETY: 読みの数を足してあるので、誰も書くために借りない。参照は生きている（`'a`）
        unsafe { self.data.as_ref() }
    }
}

impl Drop for InstReadGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        mgmt::end_read(self.block.as_ptr());
    }
}

/// 書くための借用（`std::cell::RefMut` に当たる）。捨てると書きのフラグを下ろす。ポインタを持つ理由は [`InstReadGuard`] と同じ。
pub struct InstWriteGuard<'a> {
    data: NonNull<InstanceData>,
    block: NonNull<u64>,
    _life: PhantomData<&'a InstRef>,
}

impl std::ops::Deref for InstWriteGuard<'_> {
    type Target = InstanceData;
    #[inline(always)]
    fn deref(&self) -> &InstanceData {
        // SAFETY: 書きのフラグを立ててあるので、ほかに借りている者はいない
        unsafe { self.data.as_ref() }
    }
}

impl std::ops::DerefMut for InstWriteGuard<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut InstanceData {
        // SAFETY: 同上
        unsafe { self.data.as_mut() }
    }
}

impl InstWriteGuard<'_> {
    /// 共有中（D-2・2-7）のインスタンスの書く借用を返す: フィールドの値すべてに共有中のフラグを立ててから書きのフラグを下ろす（書いた
    /// 値が共有中の値から届くようになった）。フィールドの数だけなので、何を書いたかは覚えない。
    #[cold]
    #[inline(never)]
    fn end_write_shared(&mut self) {
        // SAFETY: まだ書きのフラグを立ててある
        super::share_mark::mark_inst_contents(unsafe { self.data.as_ref() });
        mgmt::end_write(self.block.as_ptr());
    }
}

impl Drop for InstWriteGuard<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        let w = mgmt::load(self.block.as_ptr());
        if w & mgmt::SHARED != 0 {
            self.end_write_shared();
        } else {
            mgmt::end_write_unshared(self.block.as_ptr(), w);
        }
    }
}

#[cfg(test)]
#[path = "inst_ref/tests.rs"]
mod tests;
