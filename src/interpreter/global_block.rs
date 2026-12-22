// global_block.rs — コンパイル済みモジュールの最上位の変数の置き場（full_compile_plan.md 5-2・D-9）。
//
// 変数の並び（名前と番号）はモジュールの DLL が決める（生成コードが出す定数 `ar_globals`・`llvm_codegen::module_globals`）。メモリは
// インタープリターごと・モジュールごとに 1 つ確保し、生成コードは番号から計算した位置を直接読み書きする。インタープリター（最上位の文・
// 名前空間の `m.X`・コンパイルの対象外の関数）も同じセルを読み書きする（`Var::Global`）ので、値は 1 か所にしか無い。
//
// 1 つの変数は 24 バイトのセル:
// - バイト 0〜7  … 状態（[`UNBOUND`] / [`LET`] / [`MUT`]）
// - バイト 8〜23 … 値。タグ付きの 16 バイト（`value/tagged_slot.rs`）。まだ束縛していないセルは `None` のタグ
//
// ⚠ 置き場を DLL の静的な領域にしない: 非同期のタスクはスレッドごとに大域の複製を持ち（`async_mgr::TaskEnv`）、同じ DLL を複数の
//   インタープリターが使うことがある。メモリから読み込む DLL（`mem_dll`）はスレッドごとの領域（TLS）も持てない。
// ⚠ 状態の番号・セルの大きさ・並びは `.arc` の生成コードに焼き込まれるので、変えたら `arc_format::OBJECT_LAYOUT` を上げる。

use super::value::{drop_tagged_parts, tagged_tag, view_tagged, write_light_tagged, write_tagged};
use super::{NameMap, Value};
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::sync::Arc;

/// まだ束縛していない（生成コードは名前で引く経路に回り、`NameError` か同じ名前の組み込みになる）。
pub(crate) const UNBOUND: u64 = 0;
/// 書き換えられない束縛（`let` / `const` / `freeze` の後）。
pub(crate) const LET: u64 = 1;
/// 書き換えられる束縛（`mut`）。
pub(crate) const MUT: u64 = 2;

/// 1 つの変数のセル。
#[repr(C)]
struct Cell {
    state: u64,
    slot: [u64; 2],
}

// 生成コードが番号 × 24 バイトで位置を計算する
const _: () = assert!(std::mem::size_of::<Cell>() == 24);

/// モジュールの最上位の変数の並び。
pub(crate) struct GlobalLayout {
    /// DLL の表 `ar_globals` のアドレス（どのモジュールの並びかを、生成コードが渡すこのアドレスで見分ける）。
    table: usize,
    /// 名前 → セルの番号。
    index: NameMap<usize>,
}

impl GlobalLayout {
    /// `names` をこの順に並べる。
    pub(crate) fn new(table: usize, names: impl IntoIterator<Item = String>) -> Arc<GlobalLayout> {
        Arc::new(GlobalLayout { table, index: names.into_iter().enumerate().map(|(i, n)| (n, i)).collect() })
    }
}

/// 1 つのモジュールの変数の置き場。持ち主は大域（`Scope`）で、大域を捨てるまで動かない。
pub(crate) struct GlobalBlock {
    layout: Arc<GlobalLayout>,
    cells: NonNull<Cell>,
}

impl GlobalBlock {
    /// どの変数も束縛していない置き場を作る。
    pub(crate) fn new(layout: Arc<GlobalLayout>) -> GlobalBlock {
        let cells: Box<[Cell]> = (0..layout.index.len()).map(|_| Cell { state: UNBOUND, slot: [tagged_tag::NONE, 0] }).collect();
        // 以後は生のポインタだけで触る（生成コードも同じセルを読み書きするので、`&mut` を作らない）
        let cells = NonNull::new(Box::into_raw(cells) as *mut Cell).expect("a box is not null");
        GlobalBlock { layout, cells }
    }

    /// 並び（非同期のタスクが同じ並びの置き場を作るため）。
    pub(crate) fn layout(&self) -> &Arc<GlobalLayout> {
        &self.layout
    }

    /// 並びが DLL の表 `table` のものなら、先頭のセルのポインタ（生成コードに渡す）。
    #[inline]
    pub(crate) fn base_of(&self, table: usize) -> Option<*mut u64> {
        (self.layout.table == table).then_some(self.cells.as_ptr() as *mut u64)
    }

    /// `name` のセル。並びに無ければ `None`。
    pub(crate) fn cell(&self, name: &str) -> Option<GlobalRef> {
        // SAFETY: 番号は並びの長さより小さい
        self.layout.index.get(name).map(|&i| GlobalRef(unsafe { self.cells.add(i) }))
    }
}

impl Drop for GlobalBlock {
    fn drop(&mut self) {
        let n = self.layout.index.len();
        for i in 0..n {
            // SAFETY: `new` が作った `n` 個のセル。置き場を捨てるときには、読む相手（大域の `Var`・生成コード）はもういない
            GlobalRef(unsafe { self.cells.add(i) }).unbind();
        }
        // SAFETY: `new` の `Box::into_raw` と同じ大きさ
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.cells.as_ptr(), n)) });
    }
}

/// 置き場の 1 つのセルを指す（大域の `Var::Global` と、VM の代入のキャッシュが持つ）。
///
/// ⚠ 置き場（[`GlobalBlock`]）より長く使わない。大域（`Scope`）は束縛と置き場を一緒に持ち、束縛を消す操作は無い。
#[derive(Clone, Copy)]
pub(crate) struct GlobalRef(NonNull<Cell>);

impl GlobalRef {
    /// 生成コードが渡したセルのポインタから作る。
    ///
    /// # Safety
    /// `p` は [`GlobalBlock::base_of`] の先頭から番号 × 24 バイトの位置で、その置き場がまだあること。
    pub(crate) unsafe fn from_raw(p: *mut u64) -> GlobalRef {
        // SAFETY: 呼ぶ側の約束（置き場の中のポインタは空でない）
        GlobalRef(unsafe { NonNull::new_unchecked(p as *mut Cell) })
    }

    /// 値のタグ付きの 16 バイト。
    #[inline(always)]
    fn slot(self) -> *mut u64 {
        // SAFETY: セルは置き場の中（型の doc の約束）
        unsafe { std::ptr::addr_of_mut!((*self.0.as_ptr()).slot) as *mut u64 }
    }

    #[inline(always)]
    fn state(self) -> u64 {
        // SAFETY: 同上
        unsafe { (*self.0.as_ptr()).state }
    }

    /// 書き換えられる束縛か。
    #[inline(always)]
    pub(crate) fn is_mutable(self) -> bool {
        self.state() == MUT
    }

    /// 今の値（参照を 1 つ足す）。
    #[inline]
    pub(crate) fn get(self) -> Value {
        let mut out = MaybeUninit::<Value>::uninit();
        // SAFETY: セルは初期化済み。`write_light` が真なら `out` に値を置いた
        unsafe {
            if write_light_tagged(self.slot(), out.as_mut_ptr()) {
                return out.assume_init();
            }
            (*view_tagged(self.slot())).clone()
        }
    }

    /// 値を写さずに `f` に見せる。⚠ `f` は利用者のコードを走らせない（このセルを書き換えると、見ている値が消える）。
    #[inline]
    pub(crate) fn with<R>(self, f: impl FnOnce(&Value) -> R) -> R {
        // SAFETY: セルは初期化済みで、`f` の間は書き換えない（呼ぶ側の約束）
        f(unsafe { &view_tagged(self.slot()) })
    }

    /// 値を差し替える。新しい値を置いてから古い値を捨てる（捨てることで動くコードがこの変数を読んでも、新しい値が見える）。
    #[inline]
    pub(crate) fn set(self, v: Value) {
        let p = self.slot();
        // SAFETY: セルは初期化済み。古い値の参照は読み出した 2 語へ移してから捨てる
        unsafe {
            let (t, body) = (*p, *p.add(1));
            write_tagged(p, v);
            drop_tagged_parts(t, body);
        }
    }

    /// 束縛する（宣言）。前の束縛があれば、その値と、書き換えられたかを返す。
    pub(crate) fn declare(self, v: Value, mutable: bool) -> Option<(Value, bool)> {
        let old = (self.state() != UNBOUND).then(|| (self.get(), self.is_mutable()));
        self.set(v);
        // SAFETY: `slot` と同じ
        unsafe { (*self.0.as_ptr()).state = if mutable { MUT } else { LET } };
        old
    }

    /// 書き換えられない束縛にする（`freeze`）。
    pub(crate) fn freeze(self) {
        debug_assert!(self.is_mutable());
        // SAFETY: `slot` と同じ
        unsafe { (*self.0.as_ptr()).state = LET };
    }

    /// 値を取り出して `f` で書き換え、戻す（持ち手を増やさないので、文字列はその場で伸ばせる）。
    /// ⚠ `f` は利用者のコードを走らせない（その間、変数は `None` に見える）。
    pub(crate) fn with_mut<R>(self, f: impl FnOnce(&mut Value) -> R) -> R {
        let mut v = self.get();
        self.set(Value::None);
        let r = f(&mut v);
        self.set(v);
        r
    }

    /// 束縛していないセルに戻す（置き場を捨てるとき）。
    fn unbind(self) {
        // SAFETY: `slot` と同じ
        unsafe { (*self.0.as_ptr()).state = UNBOUND };
        self.set(Value::None);
    }
}

#[cfg(test)]
#[path = "global_block/tests.rs"]
mod tests;
