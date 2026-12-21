// shared_text.rs — 文字列の値（`Value::Str`・`Expr::Str`）の中身（speed_plan.md 2-32・object_memory_plan.md D-11 / 3-6）。
//
// `Rc<str>` と同じく、16 バイトの頭（参照カウント・書いた長さ・入る長さ）の後ろに中身を置く、参照を数える文字列。値はボックスのポインタだけ
// （8 バイト）で、長さはボックスの頭の書いた長さ（`used`）。違うのは**中身の後ろに余白を持てる**こと: 持ち主が自分の値を結果で置き換える
// 連結（`s += x` / `s = s + x`・[`SharedText::push_replacing`]・[`SharedText::join_as`]）は、ボックスを指す値がその持ち主の 1 つだけ（参照カウントが 1）で余白が足りれば、
// 余白へ書き足してボックスの長さを伸ばす（確保もコピーも無い・CPython の形）。ほかの連結（[`SharedText::join`]）はいつも新しいボックスに作る
// （`head` の持ち主が古い値を持ち続けるので、ボックスの長さを伸ばせない）。
//
// ⚠ 参照カウントに入らないコピーがボックスを見ている間は、そのボックスを伸ばしてはいけない（見る値の長さまで変わる）。参照カウントに入らないコピーは、生成コードが
//   アリーナの同じスロットをハンドルで共有する形（`let t = s`・引数・`sound_plain`）、仮引数の領域が借りる形（`str_borrow`・`%_bpa`）、
//   `ElemRef::view`、連結の部分の種類 4（スロット・領域のポインタ）だけで、どれも置き換える連結の先頭（伸ばすボックス）にならない
//   （object_memory_plan.md 3-13 の ⅴ）。2-5 の試作は、ハンドルを共有したまま参照カウントで伸ばしたので `s += "d"` で `t` まで変わった。
//
// ⚠ 参照カウントは、共有中の bit（[`TEXT_SHARED`]）が立ったボックスだけ原子的。フラグの無い値はスレッドへ送るとき作り直す（`Value::deep_clone`・
//   `template_subst::unshare_stmts`）。`mut` の変数の値は共有したままタスクへ送るので（ffi_value_exchange_plan.md 7-20）、**タスクが 1 つでも
//   走っている間は余白へ書き足さない**（`no_live_tasks`・copy_alloc_speed_plan.md D-8 と同じ条件）。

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
        // （`s` が同じボックスの文字列でも、書いた部分の中だけを指す）。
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

/// ボックスの頭。後ろに `capacity` バイトの中身が続く。
///
/// - `refs`（`Cell<usize>`）: このボックスを指す [`SharedText`] の数（最上位の bit は共有中のフラグ [`TEXT_SHARED`]）
/// - `used`（`Cell<u32>`）: 書いた長さ = 値の長さ（D-11）。伸ばすのは参照カウントが 1 の持ち主の置き換えだけ（このファイルの先頭）
/// - `capacity`（`u32`）: 入る長さ
#[repr(C)]
struct TextHead {
    refs: Cell<usize>,
    used: Cell<u32>,
    capacity: u32,
}

const HEAD_BYTES: usize = std::mem::size_of::<TextHead>();

/// 生成コード（ネイティブ codegen の `@_ar_text_len` など）が `str` のスロット・領域（`SharedText` のポインタ）から長さと中身を読むための配列
/// （object_memory_plan.md 3-1 の ⅴ の ⑤・3-6）: ボックスのポインタの位置（`SharedText` の先頭から）、書いた長さ（`u32`）の位置と中身の位置
/// （どちらもボックスの先頭から）。⚠ レイアウトを変えたら `arc_format::OBJECT_LAYOUT` を上げること（古い `.arc` は数を埋め込んでいる）。
#[allow(dead_code)] // VS Code 拡張の解析器（`crates/arrow-frontend`）はネイティブ codegen を持たない
pub(crate) const TEXT_HEAD_OFFSET: usize = std::mem::offset_of!(SharedText, head);
#[allow(dead_code)]
pub(crate) const TEXT_USED_OFFSET: usize = std::mem::offset_of!(TextHead, used);
#[allow(dead_code)]
pub(crate) const TEXT_DATA_OFFSET: usize = HEAD_BYTES;
/// ボックスの入る長さ（`u32`）の位置（ボックスの先頭から・生成コードの `@_ar_concat_into` が余白を見る・object_memory_plan.md 3-22 の ⅰ）。
#[allow(dead_code)]
pub(crate) const TEXT_CAPACITY_OFFSET: usize = std::mem::offset_of!(TextHead, capacity);

/// 中身の長さの上限。64 ビットでは u32 に収まる長さ（4 GiB 未満）、32 ビット（wasm）ではボックスの大きさが溢れない長さ。
const MAX_CAPACITY: usize = if usize::BITS == 64 { u32::MAX as usize } else { (1 << 30) - 1 };

/// 参照を数える文字列（このファイルの先頭）。`&str` として読む（`Deref`）。複製は参照カウントを足すだけ。
///
/// - `head`（`NonNull<TextHead>`）: 中身と長さを持つボックス（値はボックスのポインタだけの 8 バイト・object_memory_plan.md D-11）
/// - 関数: `build`・`append`・`join`・`join_as`・`push_replacing`・`identity_ptr`・（テスト用）`ptr_eq`・`ref_count`。`&str` / `String` などからは `From`
///   （必ず作り直す）
///
/// ⚠ レイアウトは決めてある（`repr(C)`・ボックスのポインタだけ・object_memory_plan.md 3-13・3-6）: 生成コードは `str` のローカルの領域・インスタンスの
///   `str` のスロットをこのレイアウトで持ち、持っているポインタの後始末（`owned.rs`）がその 8 バイトをボックスのポインタとして読んで参照カウントを引く。ボックスのポインタが空の領域は
///   値を持たない（`Option<SharedText>` の `None` と同じレイアウト）。
#[repr(C)]
pub struct SharedText {
    head: NonNull<TextHead>,
}

/// 中身が `capacity` バイトのボックスの大きさと境界。
#[inline(always)]
fn layout_of(capacity: usize) -> Layout {
    // SAFETY: `capacity` は `MAX_CAPACITY` まで（`SharedText::build` が確かめる）なので、境界に揃えた和が `isize::MAX` を超えない
    unsafe { Layout::from_size_align_unchecked(HEAD_BYTES + capacity, std::mem::align_of::<TextHead>()) }
}

/// 書き足して作る長さ `len` の文字列の、ボックスに入れる長さ。アロケータの大きさの区分（2 倍の間を 4 つに分ける・mimalloc と同じ）の
/// 残りを余白にするので、確保する大きさは変わらない。区分は等比なので、1 つずつ足しても写す長さの合計は長さに比例する。
/// 例: `roomy_capacity(100)` は 112（ボックスは 128 バイト）。
#[inline(always)]
fn roomy_capacity(len: usize) -> usize {
    let total = HEAD_BYTES + len;
    // 2 のべき
    let step = ((1usize << total.ilog2()) / 4).max(16);
    ((total + step - 1) & !(step - 1)) - HEAD_BYTES
}

impl SharedText {
    /// 長さ `len` バイトの文字列を、`capacity` バイト入るボックスに作る。`fill` は UTF-8 の文字列の配列をちょうど `len` バイト書くこと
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
        // SAFETY: 確保したボックスに頭と `capacity` バイトが入る。`fill_exact` は `[0, len)` を全部書くか、パニックする
        // （パニックしたら `text` がボックスを放す。中身は読まない）。
        unsafe {
            let Some(head) = NonNull::new(alloc(layout).cast::<TextHead>()) else { handle_alloc_error(layout) };
            head.as_ptr().write(TextHead { refs: Cell::new(1), used: Cell::new(len as u32), capacity: capacity as u32 });
            crate::obj_census::made(crate::obj_census::ObjKind::Str);
            let text = SharedText { head };
            TextWriter::fill_exact(std::slice::from_raw_parts_mut(text.start().cast::<MaybeUninit<u8>>(), len), fill);
            text
        }
    }

    /// この文字列の後ろに、`fill` が書く `add` バイトを足した新しい文字列（新しいボックス・`self` は変わらない）。
    /// 例: `text.append(1, |w| w.push("x"))`。
    #[inline(always)]
    pub(crate) fn append(&self, add: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
        Self::join(Some(self), add, fill)
    }

    /// `head`（無ければ空）の後ろに、`fill` が書く `add` バイトを足した新しい文字列。`head` があれば後の書き足しのための余白を持つボックスに作り、
    /// 無ければ余白を作らない。`head` のボックスは伸ばさない（持ち主が古い値を持ち続ける）。例: `SharedText::join(None, 2, |w| w.push("ab"))`。
    #[inline(always)]
    pub(crate) fn join(head: Option<&SharedText>, add: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
        Self::join_as(head, false, add, fill)
    }

    /// 持ち主（VM の局所変数・大域のセル）が自分の値 `self` を `self + fill` に置き換える連結（`s += ..` / `s = s + ..`・object_memory_plan.md
    /// 3-13 の ⅴ・3-6）を、その場で行う: ボックスを指す値が `self` だけ（参照カウントが 1）で余白が足りればボックスを伸ばし（D-11）、ほかは余白を持つ新しい
    /// ボックスに替える。結果を作って入れ替えない（参照カウントを 1 往復増減しない）。⚠ `fill` は `self` を読まないこと（読む値は参照カウントに入った
    /// 別の値）。例: `s.push_replacing(1, |w| w.push("x"))`。
    #[inline(always)]
    pub(crate) fn push_replacing(&mut self, add: usize, fill: impl FnOnce(&mut TextWriter<'_>)) {
        if !(crate::interpreter::async_mgr::no_live_tasks() && self.can_grow(add)) {
            *self = self.copy_with_room(add);
        }
        // SAFETY: ボックスを指す値は `self` だけ（伸ばす場合）か新しいボックスで、書いた所の後ろに `add` バイト入る。`fill` がパニックしても `used` は
        // 元のまま
        unsafe {
            let h = self.head.as_ref();
            let len = h.used.get() as usize;
            let spare = std::slice::from_raw_parts_mut(self.start().add(len).cast::<MaybeUninit<u8>>(), add);
            TextWriter::fill_exact(spare, fill);
            h.used.set((len + add) as u32);
        }
    }

    /// `head` の後ろに `fill` が書く `add` バイトを足した文字列。`replacing` は、呼んだ側が結果で `head` の持ち主を書き換え、古い値を捨てるか
    /// （生成コードの `str` の領域の `s += ..` / `s = s + ..`・3-13 の ⅴ）: 真で、ボックスを指す値が `head` だけ（参照カウントが 1）で余白が足りれば、
    /// ボックスを伸ばして `head` の複製を返す（D-11）。偽なら [`Self::join`]。`replacing` を実行時に選ぶ呼ぶ側のために入口を 1 つにしてある（本体を
    /// 1 か所に展開する: 2 か所に展開すると、生成コードの連結のコールバックが 4〜8% 遅くなった）。
    #[inline(always)]
    pub(crate) fn join_as(head: Option<&SharedText>, replacing: bool, add: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
        let grow = replacing && crate::interpreter::async_mgr::no_live_tasks();
        Self::join_sharing(grow, head, add, fill)
    }

    /// [`Self::join_as`] の本体。`grow` は、`head` のボックスを伸ばしてよい連結か（持ち主が値を置き換える・ほかのスレッドが見ない）。
    ///
    /// 書き込む先（`head` のボックスの余白か、新しいボックス）を先に決め、`fill` は 1 か所で呼ぶ。⚠ 先ごとに呼ぶと `fill` がその場に展開されず、
    /// `name + "#" + str(i)` が 1 割遅くなった（2-32）。
    #[inline(always)]
    fn join_sharing(grow: bool, head: Option<&SharedText>, add: usize, fill: impl FnOnce(&mut TextWriter<'_>)) -> SharedText {
        let text = match head {
            Some(head) if grow && head.can_grow(add) => head.clone(),
            Some(head) => head.copy_with_room(add),
            None => Self::build(0, add, |_| {}),
        };
        // SAFETY: どの場合も、`text` のボックスは書いた所の後ろに `add` バイト入る。そこはどの値からも見えない（値の長さはボックスの書いた長さ）。
        // 伸ばすボックスを指す値は `head` だけ（参照カウントが 1・`text` はその複製）で、`head` の持ち主は結果で置き換える。`fill` が同じボックスの
        // 中身を読んでも（`s = s + "x" + s` の部分の種類 4）、書いた長さは `fill` の後で変えるので前の中身だけを読む。`fill` がパニック
        // しても `used` は元のままなので、書きかけの中身は見えない。
        unsafe {
            let h = text.head.as_ref();
            let len = h.used.get() as usize;
            let spare = std::slice::from_raw_parts_mut(text.start().add(len).cast::<MaybeUninit<u8>>(), add);
            TextWriter::fill_exact(spare, fill);
            h.used.set((len + add) as u32);
        }
        text
    }

    /// ボックスを伸ばして後ろへ `add` バイト書き足せるか: ボックスを指す値がこの値だけ（参照カウントが 1・共有中のフラグも無い）で、余白が足りる。
    #[inline(always)]
    fn can_grow(&self, add: usize) -> bool {
        // SAFETY: `self` がボックスを生かしている
        let head = unsafe { self.head.as_ref() };
        head.refs.get() == 1 && add <= (head.capacity - head.used.get()) as usize
    }

    /// 後ろに `add` バイト以上書き足せる、新しいボックスへの写し。
    #[inline(never)]
    fn copy_with_room(&self, add: usize) -> SharedText {
        Self::build(self.len(), roomy_capacity(self.len() + add), |w| w.push(self))
    }

    /// 値の同一性のポインタ（束縛メソッドのレシーバの比較）: ボックスのポインタ（D-11 では 1 つのボックスは 1 つの値）。
    pub(crate) fn identity_ptr(&self) -> *const () {
        self.head.as_ptr() as *const ()
    }

    /// 同じボックスか。
    #[cfg(test)]
    pub(crate) fn ptr_eq(a: &SharedText, b: &SharedText) -> bool {
        a.head == b.head
    }

    /// ボックスを指す値の数。
    #[cfg(test)]
    pub(crate) fn ref_count(this: &SharedText) -> usize {
        // SAFETY: `this` がボックスを生かしている
        unsafe { this.head.as_ref() }.refs.get() & !TEXT_SHARED
    }

    /// 共有中の bit が立っているか（テスト用）。
    #[cfg(test)]
    pub(crate) fn is_shared(this: &SharedText) -> bool {
        // SAFETY: `this` がボックスを生かしている
        unsafe { this.head.as_ref() }.refs.get() & TEXT_SHARED != 0
    }

    /// 中身の先頭。
    #[inline(always)]
    fn start(&self) -> *mut u8 {
        // SAFETY: 中身は同じボックスの頭の後ろに続く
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

/// どの値も指さなくなったボックスを放す。
#[inline(never)]
fn release(head: NonNull<TextHead>) {
    crate::obj_census::freed(crate::obj_census::ObjKind::Str);
    // 放したボックスのフラグは参照カウント 0（`Clone` / `Drop` が確かめる）。feature のビルドは確保を返さない（フラグをアロケータに上書きさせない・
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

/// 参照カウントの 8 バイトの、共有中の bit（非同期タスクへ渡した文字列・object_memory_plan.md D-2・2-7）。立っていれば数を原子的な命令で
/// 増減する（`interpreter::value::inst_ref::mgmt` と同じ考え）。一度立てたら下ろさない。
pub(crate) const TEXT_SHARED: usize = 1 << (usize::BITS - 1);

/// 参照カウントの増減の前に、参照カウントの 8 バイト `w` が放したボックス（参照カウント 0）のものでないかを確かめる（object_memory_plan.md 3-8・
/// `crate::obj_census::POISON_ON` のビルドだけ・定数で消える）。
#[inline(always)]
fn check_live(w: usize) {
    if crate::obj_census::POISON_ON && w & !TEXT_SHARED == 0 {
        crate::obj_census::freed_touched("str");
    }
}

impl SharedText {
    /// 参照カウントの 8 バイト（`AtomicUsize` として読み書きする: 共有中の文字列は別のスレッドが同時に増減しうる）。
    #[inline(always)]
    fn refs(&self) -> &std::sync::atomic::AtomicUsize {
        // SAFETY: `self` がボックスを生かしている。`AtomicUsize` は `usize` と同じレイアウト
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
    /// 中身が `capacity` バイト入る空のボックス（参照カウント 1・書いた長さ 0）を作り、頭のポインタを返す（生成コードが中身と書いた長さを書く・
    /// 実行時の表の `text_alloc`・object_memory_plan.md 3-22 の ⅰ）。返したポインタは呼ぶ側の持つ 1 つの参照。例: `SharedText::alloc_box(16)`。
    pub(crate) fn alloc_box(capacity: usize) -> *mut u8 {
        let text = Self::build(0, capacity, |_| {});
        let p = text.head_ptr();
        std::mem::forget(text);
        p
    }

    /// ボックスの頭（参照カウントの 8 バイト `refs`）のポインタ（生成コードの持つポインタ・object_memory_plan.md 3-9・`owned_addr`）。
    pub(crate) fn head_ptr(&self) -> *mut u8 {
        self.head.as_ptr().cast()
    }

    /// ボックスの頭のポインタ `p` の参照カウントを 1 足す（`owned_addr::retain`・[`Clone`] と同じ確かめ）。
    ///
    /// # Safety
    /// `p` は生きているボックスの [`Self::head_ptr`]。
    pub(crate) unsafe fn retain_head(p: *mut u8) {
        // SAFETY: 呼ぶ側がボックスの生存を守る
        let t = std::mem::ManuallyDrop::new(SharedText { head: unsafe { NonNull::new_unchecked(p.cast()) } });
        std::mem::forget((*t).clone());
    }

    /// ボックスの頭のポインタ `p` の参照を 1 つ手放す（0 になったら放す・`owned_addr::release`・[`Drop`] と同じ）。
    ///
    /// # Safety
    /// `p` は生きているボックスの [`Self::head_ptr`] で、呼ぶ側が参照を 1 つ持っていること。
    pub(crate) unsafe fn release_head(p: *mut u8) {
        // SAFETY: 呼ぶ側が持つ 1 つの参照をここで作って捨てる
        drop(SharedText { head: unsafe { NonNull::new_unchecked(p.cast()) } });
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
        // 溢れたら止める（`Rc` と同じ。使っているボックスを放さないため）
        if count == 0 {
            std::process::abort();
        }
        SharedText { head: self.head }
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
        // SAFETY: `[0, used)` には `TextWriter` が UTF-8 の文字列だけを書き、その後は変わらない。`used` が伸びるのは、このボックスを指す値が
        // 1 つだけの持ち主が値を置き換えるときで、その間この `&str` は借りられない（借りている間は持ち主を書き換えられない）
        unsafe {
            let len = self.head.as_ref().used.get() as usize;
            std::str::from_utf8_unchecked(std::slice::from_raw_parts(self.start(), len))
        }
    }
}

/// ⚠ 必ず新しいボックスに写す（`Value::deep_clone` などがスレッドへ送る値を作り直すのに使う）。共有するなら `clone`。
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
