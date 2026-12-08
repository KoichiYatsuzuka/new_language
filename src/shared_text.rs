// shared_text.rs — 文字列の値（`Value::Str`・`Expr::Str`）の中身（speed_plan.md 2-32）。
//
// `Rc<str>` と同じく、16 バイトの頭（参照の数など）の後ろに中身を置く、書き換えられない文字列。違うのは**中身の後ろに余白を
// 持てる**こと。`s + x`（[`SharedText::append`]）は、`s` がちょうど書いた所の終わりで終わっていて余白が足りれば、余白へ書き足し、
// 同じ箱を長い長さで指す値を返す（確保も写しも無い）。箱の中の書いた部分は二度と変わらず、値は自分の長さまでしか見ないので、
// 同じ箱を指す古い値の中身は変わらない。
//
// ⚠ 「参照が 1 つなら元の領域を伸ばす」（CPython の形・object_memory_plan.md D-11）にするのは 3-6。その前提（3-13 の ⅴ）: 伸ばしてよいのは、
//   持ち主が自分の値を結果で置き換える連結（[`SharedText::join_replacing`]: VM の `s += ..` / `s = s + ..`〔`Op::StrAppendLocal` /
//   `Op::StrAppendGlobal`〕・生成コードの `str` の置き場の `s += ..` / `s = s + ..`〔field 149 / 150 の先頭の部分が書く置き場そのもの〕）
//   だけ。ほかの連結（[`SharedText::join`]）は `head` の持ち主が古い値を持ち続ける。参照の数に入らない写しは、生成コードがアリーナの同じ欄を
//   ハンドルで共有する形（`let t = s`・引数・`sound_plain`）と、仮引数の置き場が借りる形（field 153・`%_bpa`）だけで、どちらも
//   持ち主の置き換えの連結の先頭にならない（ハンドルの欄・借りた置き場は書き換えない）。試作（2-5）では、ハンドルを共有したまま
//   参照の数で伸ばしたので `s += "d"` で `t` まで変わった。
//
// ⚠ 参照の数も書いた長さも原子的でない。スレッドへ送る値は必ず作り直す（`Value::deep_clone`・`template_subst::unshare_stmts`）。
//   `mut` の変数の値は共有したままタスクへ送るので（ffi_value_exchange_plan.md 7-20）、**タスクが 1 つでも走っている間は余白へ
//   書き足さない**（`no_live_tasks`・copy_alloc_speed_plan.md D-8 と同じ条件）。書き足すと、2 つのタスクが同じ文字列に別々の
//   文字列を足しただけで（どちらも読むだけ）、同じ余白へ書き合って結果が壊れる。

use std::alloc::{alloc, dealloc, handle_alloc_error, Layout};
use std::cell::Cell;
use std::mem::MaybeUninit;
use std::ptr::NonNull;

/// 組み立て先（[`SharedText::build`]・[`SharedText::join`]）。書いた長さを数える。
///
/// - `buf`（`&mut [MaybeUninit<u8>]`）: 書き込む領域（長さは確保したときの長さ）
/// - `len`（`usize`）: 書いた長さ
/// - 関数: `fill_exact`・`push`・`push_ascii`
pub(crate) struct TextWriter<'a> {
    buf: &'a mut [MaybeUninit<u8>],
    len: usize,
}

impl TextWriter<'_> {
    /// `fill` に `buf` をちょうど埋めさせる。⚠ 書いた長さが合わなければパニックする（壊れた文字列を作らない）。
    #[inline(always)]
    fn fill_exact(buf: &mut [MaybeUninit<u8>], fill: impl FnOnce(&mut TextWriter<'_>)) {
        let len = buf.len();
        let mut w = TextWriter { buf, len: 0 };
        fill(&mut w);
        assert_eq!(w.len, len, "the text must have the length it was allocated with");
    }

    /// 文字列 `s` を書く。例: `w.push("ab")`。
    #[inline]
    pub(crate) fn push(&mut self, s: &str) {
        // ⚠ 確保した長さを超える書き込みはここで止まる（スライスの範囲外）
        let dst = &mut self.buf[self.len..self.len + s.len()];
        // SAFETY: 長さの同じ重ならない領域。`dst` は確保したばかりの領域か余白で、どの値からも見えない
        // （`s` が同じ箱の文字列でも、書いた部分の中だけを指す）。
        unsafe { std::ptr::copy_nonoverlapping(s.as_ptr(), dst.as_mut_ptr().cast::<u8>(), s.len()) };
        self.len += s.len();
    }

    /// ASCII だけの文字列 `s` を、1 バイトずつ `map` で変えて書く。⚠ どちらも ASCII でなければパニックする。
    /// 例: `w.push_ascii("ab", u8::to_ascii_uppercase)`。
    #[inline]
    pub(crate) fn push_ascii(&mut self, s: &str, map: impl Fn(&u8) -> u8) {
        let dst = &mut self.buf[self.len..self.len + s.len()];
        let mut seen = 0u8;
        for (d, b) in dst.iter_mut().zip(s.as_bytes()) {
            let mapped = map(b);
            seen |= b | mapped;
            d.write(mapped);
        }
        assert!(seen.is_ascii(), "push_ascii takes and makes only ASCII");
        self.len += s.len();
    }
}

/// 箱の頭。後ろに `capacity` バイトの中身が続く。
///
/// - `refs`（`Cell<usize>`）: この箱を指す [`SharedText`] の数
/// - `used`（`Cell<u32>`）: 書いた長さ。ここまでの中身は変わらない
/// - `capacity`（`u32`）: 入る長さ
#[repr(C)]
struct TextHead {
    refs: Cell<usize>,
    used: Cell<u32>,
    capacity: u32,
}

const HEAD_BYTES: usize = std::mem::size_of::<TextHead>();

/// 生成コード（ネイティブ codegen の `@_ar_text_len`）が `str` の欄（`SharedText` の番地）から文字数を数えるための並び
/// （object_memory_plan.md 3-1 の ⅴ の ⑤）: 箱の番地の位置・長さの位置（どちらも `SharedText` の先頭から）と、箱の先頭から中身までの
/// 位置。⚠ 並びを変えたら、古い `.arc` は作り直すこと（数を埋め込んでいる）。
#[allow(dead_code)] // VS Code 拡張の解析器（`crates/arrow-frontend`）はネイティブ codegen を持たない
pub(crate) const TEXT_HEAD_OFFSET: usize = std::mem::offset_of!(SharedText, head);
#[allow(dead_code)]
pub(crate) const TEXT_LEN_OFFSET: usize = std::mem::offset_of!(SharedText, len);
#[allow(dead_code)]
pub(crate) const TEXT_DATA_OFFSET: usize = HEAD_BYTES;

/// 中身の長さの上限。64 ビットでは u32 に収まる長さ（4 GiB 未満）、32 ビット（wasm）では箱の大きさが溢れない長さ。
const MAX_CAPACITY: usize = if usize::BITS == 64 { u32::MAX as usize } else { (1 << 30) - 1 };

/// 書き換えられない、参照を数える文字列（このファイルの先頭）。`&str` として読む（`Deref`）。複製は参照の数を足すだけ。
///
/// - `head`（`NonNull<TextHead>`）: 中身を持つ箱
/// - `len`（`usize`）: この値の長さ（いつも `head.used` 以下）
/// - 関数: `build`・`append`・`join`・`identity_ptr`・（テスト用）`ptr_eq`・`ref_count`。`&str` / `String` などからは `From`（必ず作り直す）
///
/// ⚠ 並びは決めてある（`repr(C)`・箱の番地が先頭・object_memory_plan.md 3-13）: 生成コードは `str` のローカルの置き場をこの並びで持ち、
///   持っている番地の後始末（`owned.rs`）が先頭の語を箱の番地として読んで参照の数を引く。箱の番地が空の置き場は値を持たない
///   （`Option<SharedText>` の `None` と同じ並び）。
#[repr(C)]
pub struct SharedText {
    head: NonNull<TextHead>,
    len: usize,
}

/// 中身が `capacity` バイトの箱の大きさと境界。
#[inline(always)]
fn layout_of(capacity: usize) -> Layout {
    // SAFETY: `capacity` は `MAX_CAPACITY` まで（`SharedText::build` が確かめる）なので、境界に揃えた和が `isize::MAX` を超えない
    unsafe { Layout::from_size_align_unchecked(HEAD_BYTES + capacity, std::mem::align_of::<TextHead>()) }
}

/// 書き足して作る長さ `len` の文字列の、箱に入れる長さ。アロケータの大きさの区分（2 倍の間を 4 つに分ける・mimalloc と同じ）の
/// 残りを余白にするので、確保する大きさは変わらない。区分は等比なので、1 つずつ足しても写す長さの合計は長さに比例する。
/// 例: `roomy_capacity(100)` は 112（箱は 128 バイト）。
#[inline(always)]
fn roomy_capacity(len: usize) -> usize {
    let total = HEAD_BYTES + len;
    // 2 のべき
    let step = ((1usize << total.ilog2()) / 4).max(16);
    ((total + step - 1) & !(step - 1)) - HEAD_BYTES
}

impl SharedText {
    /// 長さ `len` バイトの文字列を、`capacity` バイト入る箱に作る。`fill` は UTF-8 の文字列の並びをちょうど `len` バイト書くこと
    /// （合わなければパニックする）。例: `SharedText::build(2, 2, |w| w.push("ab"))`。
    ///
    /// ⚠ 4 GiB 以上の文字列はパニックする（利用者の決定 2026-12-01・speed_plan.md D-13。長さを 4 バイトで持つ）。
    #[inline(always)]
    pub(crate) fn build(len: usize, capacity: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
        if capacity > MAX_CAPACITY {
            too_long(len);
        }
        assert!(len <= capacity);
        let layout = layout_of(capacity);
        // SAFETY: 確保した箱に頭と `capacity` バイトが入る。`fill_exact` は `[0, len)` を全部書くか、パニックする
        // （パニックしたら `text` が箱を放す。中身は読まない）。
        unsafe {
            let Some(head) = NonNull::new(alloc(layout).cast::<TextHead>()) else { handle_alloc_error(layout) };
            head.as_ptr().write(TextHead { refs: Cell::new(1), used: Cell::new(len as u32), capacity: capacity as u32 });
            crate::obj_census::made(crate::obj_census::ObjKind::Str);
            let text = SharedText { head, len };
            TextWriter::fill_exact(std::slice::from_raw_parts_mut(text.start().cast::<MaybeUninit<u8>>(), len), fill);
            text
        }
    }

    /// この文字列の後ろに、`fill` が書く `add` バイトを足した文字列。`self` は変わらない。
    /// 例: `text.append(1, |w| w.push("x"))`。
    #[inline(always)]
    pub(crate) fn append(&self, add: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
        Self::join(Some(self), add, fill)
    }

    /// `head`（無ければ空）の後ろに、`fill` が書く `add` バイトを足した文字列。`head` が無ければ余白を作らない。
    /// 例: `SharedText::join(None, 2, |w| w.push("ab"))`。
    #[inline(always)]
    pub(crate) fn join(head: Option<&SharedText>, add: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
        Self::join_as(head, false, add, fill)
    }

    /// 持ち主（VM の局所変数・大域の欄・生成コードの `str` の置き場）が、自分の値 `head` を `head + fill` に置き換えるときの連結（`s += ..` /
    /// `s = s + ..`・object_memory_plan.md 3-13 の ⅴ）。呼んだ側は返した値で `head` の持ち主を書き換え、古い値を捨てる（ほかの持ち主は
    /// 参照の数に入っている）。今は [`Self::join`] と同じ（余白へ書き足すかは長さで決める）。3-6 で長さを箱に持つ形（D-11）にするとき、
    /// 余白へ書き足すのはこの入口から参照の数が 1 のときだけにする。例: `SharedText::join_replacing(&s, 1, |w| w.push("x"))`。
    #[inline(always)]
    pub(crate) fn join_replacing(head: &SharedText, add: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
        Self::join_as(Some(head), true, add, fill)
    }

    /// [`Self::join`]（`replacing` が偽）と [`Self::join_replacing`]（真）の入口を 1 つにしたもの（呼ぶ側が実行時に選ぶとき、本体を 1 か所に
    /// 展開する: 2 か所に展開すると、生成コードの連結のコールバックが 4〜8% 遅くなった）。⚠ `replacing` は今は使わない（3-6 で使う）。
    #[inline(always)]
    pub(crate) fn join_as(head: Option<&SharedText>, replacing: bool, add: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
        let _ = replacing;
        Self::join_sharing(crate::interpreter::async_mgr::no_live_tasks(), head, add, fill)
    }

    /// [`Self::join`] の本体。`may_share` は、`head` の箱を見るスレッドが 1 つだけか（偽なら余白へ書き足さない）。
    ///
    /// 書き込む先（`head` の箱の余白か、新しい箱）を先に決め、`fill` は 1 か所で呼ぶ。⚠ 先ごとに呼ぶと `fill` がその場に展開されず、
    /// `name + "#" + str(i)` が 1 割遅くなった（2-32）。
    #[inline(always)]
    fn join_sharing(may_share: bool, head: Option<&SharedText>, add: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
        let mut text = match head {
            Some(head) if may_share && head.has_room(add) => head.clone(),
            Some(head) => head.copy_with_room(add),
            None => Self::build(0, add, |_| {}),
        };
        let new_len = text.len + add;
        // SAFETY: どの場合も、`text` は箱の書いた所の終わりで終わり、後ろに `add` バイト入る。そこはどの値からも見えない（どの値も
        // `len <= used`）。`fill` がパニックしても `used` は元のままなので、書きかけの中身は見えない。
        // ⚠ `fill` の中でこの箱へ書き足すことは無い（渡すのは文字列を並べるだけの閉包）
        unsafe {
            let spare = std::slice::from_raw_parts_mut(text.start().add(text.len).cast::<MaybeUninit<u8>>(), add);
            TextWriter::fill_exact(spare, fill);
            text.head.as_ref().used.set(new_len as u32);
        }
        text.len = new_len;
        text
    }

    /// 後ろの余白へ `add` バイト書き足せるか（この値が、箱の書いた所の終わりで終わっているか）。
    #[inline(always)]
    fn has_room(&self, add: usize) -> bool {
        // SAFETY: `self` が箱を生かしている
        let head = unsafe { self.head.as_ref() };
        self.len == head.used.get() as usize && add <= head.capacity as usize - self.len
    }

    /// 後ろに `add` バイト以上書き足せる、新しい箱への写し。
    #[inline(never)]
    fn copy_with_room(&self, add: usize) -> SharedText {
        Self::build(self.len, roomy_capacity(self.len + add), |w| w.push(self))
    }

    /// 値の同一性の番地（束縛メソッドの受け手の比較）。⚠ 長さの違う値が同じ箱を指すので、箱の番地だけでは足りない。
    pub(crate) fn identity_ptr(&self) -> *const () {
        // SAFETY: `len <= capacity` なので、箱の中か、箱のちょうど終わり
        unsafe { self.start().add(self.len) as *const () }
    }

    /// 同じ箱・同じ長さか。
    #[cfg(test)]
    pub(crate) fn ptr_eq(a: &SharedText, b: &SharedText) -> bool {
        a.head == b.head && a.len == b.len
    }

    /// 箱を指す値の数。
    #[cfg(test)]
    pub(crate) fn ref_count(this: &SharedText) -> usize {
        // SAFETY: `this` が箱を生かしている
        unsafe { this.head.as_ref() }.refs.get() & !TEXT_SHARED
    }

    /// 共有中の bit が立っているか（テスト用）。
    #[cfg(test)]
    pub(crate) fn is_shared(this: &SharedText) -> bool {
        // SAFETY: `this` が箱を生かしている
        unsafe { this.head.as_ref() }.refs.get() & TEXT_SHARED != 0
    }

    /// 中身の先頭。
    #[inline(always)]
    fn start(&self) -> *mut u8 {
        // SAFETY: 中身は同じ箱の頭の後ろに続く
        unsafe { self.head.as_ptr().cast::<u8>().add(HEAD_BYTES) }
    }
}

/// 長すぎる文字列を作ろうとした（[`SharedText::build`]）。
#[cold]
#[inline(never)]
fn too_long(len: usize) -> ! {
    let limit = if usize::BITS == 64 { "4 GiB" } else { "1 GiB" };
    panic!("a string must be shorter than {limit} (tried to make one of {len} bytes)");
}

/// どの値も指さなくなった箱を放す。
#[inline(never)]
fn release(head: NonNull<TextHead>) {
    crate::obj_census::freed(crate::obj_census::ObjKind::Str);
    // 放した箱の印は参照の数 0（`Clone` / `Drop` が確かめる）。feature のビルドは確保を返さない（印をアロケータに上書きさせない・
    // object_memory_plan.md 3-8 の `QUARANTINE`）
    if crate::obj_census::QUARANTINE {
        return;
    }
    // SAFETY: 最後の値が消えた。大きさは `build` が確保したときと同じ（`capacity` は変わらない）
    unsafe {
        let capacity = head.as_ref().capacity as usize;
        dealloc(head.as_ptr().cast(), layout_of(capacity));
    }
}

/// 参照の数の語の、共有中の bit（非同期タスクへ渡した文字列・object_memory_plan.md D-2・2-7）。立っていれば数を原子的な命令で
/// 増減する（`interpreter::value::inst_ref::mgmt` と同じ考え）。一度立てたら下ろさない。
pub(crate) const TEXT_SHARED: usize = 1 << (usize::BITS - 1);

/// 参照の数の増減の前に、語 `w` が放した箱（参照の数 0）のものでないかを確かめる（object_memory_plan.md 3-8・
/// `crate::obj_census::POISON_ON` のビルドだけ・定数で消える）。
#[inline(always)]
fn check_live(w: usize) {
    if crate::obj_census::POISON_ON && w & !TEXT_SHARED == 0 {
        crate::obj_census::freed_touched("str");
    }
}

impl SharedText {
    /// 参照の数の語（`AtomicUsize` として読み書きする: 共有中の文字列は別のスレッドが同時に増減しうる）。
    #[inline(always)]
    fn refs(&self) -> &std::sync::atomic::AtomicUsize {
        // SAFETY: `self` が箱を生かしている。`AtomicUsize` は `usize` と同じ並び
        unsafe { std::sync::atomic::AtomicUsize::from_ptr(self.head.as_ref().refs.as_ptr()) }
    }

    /// 共有中の bit を立てる（D-2・2-7）。
    #[inline]
    pub(crate) fn mark_shared(&self) {
        let refs = self.refs();
        if refs.load(std::sync::atomic::Ordering::Relaxed) & TEXT_SHARED == 0 {
            refs.fetch_or(TEXT_SHARED, std::sync::atomic::Ordering::AcqRel);
        }
    }
}

// ⚠ 拡張の wasm（`crates/arrow-frontend`）は使わない（exe のインタープリタの `value::owned_addr` だけが使う）
#[allow(dead_code)]
impl SharedText {
    /// 箱の頭（参照の数の語 `refs`）の番地（生成コードの持つ番地・object_memory_plan.md 3-9・`owned_addr`）。
    pub(crate) fn head_ptr(&self) -> *mut u8 {
        self.head.as_ptr().cast()
    }

    /// 箱の頭の番地 `p` の参照の数を 1 足す（`owned_addr::retain`・[`Clone`] と同じ確かめ）。
    ///
    /// # Safety
    /// `p` は生きている箱の [`Self::head_ptr`]。
    pub(crate) unsafe fn retain_head(p: *mut u8) {
        // SAFETY: 呼ぶ側が箱の生存を守る。長さは数の増減に使わない
        let t = std::mem::ManuallyDrop::new(SharedText { head: unsafe { NonNull::new_unchecked(p.cast()) }, len: 0 });
        std::mem::forget((*t).clone());
    }

    /// 箱の頭の番地 `p` の参照を 1 つ手放す（0 になったら放す・`owned_addr::release`・[`Drop`] と同じ）。
    ///
    /// # Safety
    /// `p` は生きている箱の [`Self::head_ptr`] で、呼ぶ側が参照を 1 つ持っていること。
    pub(crate) unsafe fn release_head(p: *mut u8) {
        // SAFETY: 呼ぶ側が持つ 1 つの参照をここで作って捨てる。長さは放すのに使わない
        drop(SharedText { head: unsafe { NonNull::new_unchecked(p.cast()) }, len: 0 });
    }
}

impl Clone for SharedText {
    #[inline(always)]
    fn clone(&self) -> SharedText {
        use std::sync::atomic::Ordering;
        let refs = self.refs();
        let w = refs.load(Ordering::Relaxed);
        check_live(w);
        let count = if w & TEXT_SHARED != 0 {
            refs.fetch_add(1, Ordering::Relaxed).wrapping_add(1) & !TEXT_SHARED
        } else {
            let n = w.wrapping_add(1);
            refs.store(n, Ordering::Relaxed);
            n
        };
        // 溢れたら止める（`Rc` と同じ。使っている箱を放さないため）
        if count == 0 {
            std::process::abort();
        }
        SharedText { head: self.head, len: self.len }
    }
}

impl Drop for SharedText {
    #[inline(always)]
    fn drop(&mut self) {
        use std::sync::atomic::Ordering;
        let refs = self.refs();
        let w = refs.load(Ordering::Relaxed);
        check_live(w);
        if w & TEXT_SHARED != 0 {
            if refs.fetch_sub(1, Ordering::Release) & !TEXT_SHARED == 1 {
                std::sync::atomic::fence(Ordering::Acquire);
                release(self.head);
            }
            return;
        }
        refs.store(w - 1, Ordering::Relaxed);
        if w == 1 {
            release(self.head);
        }
    }
}

impl std::ops::Deref for SharedText {
    type Target = str;

    #[inline(always)]
    fn deref(&self) -> &str {
        // SAFETY: `[0, len)` には `TextWriter` が UTF-8 の文字列だけを書き、その後は変わらない
        unsafe { std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.start(), self.len)) }
    }
}

/// ⚠ 必ず新しい箱に写す（`Value::deep_clone` などがスレッドへ送る値を作り直すのに使う）。共有するなら `clone`。
impl From<&str> for SharedText {
    #[inline]
    fn from(s: &str) -> SharedText {
        Self::build(s.len(), s.len(), |w| w.push(s))
    }
}

impl From<String> for SharedText {
    #[inline]
    fn from(s: String) -> SharedText {
        SharedText::from(s.as_str())
    }
}

impl From<&String> for SharedText {
    #[inline]
    fn from(s: &String) -> SharedText {
        SharedText::from(s.as_str())
    }
}

impl std::fmt::Debug for SharedText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

impl std::fmt::Display for SharedText {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(&**self, f)
    }
}

impl PartialEq for SharedText {
    #[inline]
    fn eq(&self, other: &SharedText) -> bool {
        **self == **other
    }
}

impl Eq for SharedText {}

impl PartialOrd for SharedText {
    #[inline]
    fn partial_cmp(&self, other: &SharedText) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SharedText {
    #[inline]
    fn cmp(&self, other: &SharedText) -> std::cmp::Ordering {
        (**self).cmp(&**other)
    }
}

/// `&str` と同じハッシュ（`id("a")` は中身のハッシュ）。
impl std::hash::Hash for SharedText {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}

impl AsRef<str> for SharedText {
    fn as_ref(&self) -> &str {
        self
    }
}

#[cfg(test)]
#[path = "shared_text/tests.rs"]
mod tests;
