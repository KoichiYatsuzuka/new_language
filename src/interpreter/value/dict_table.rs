// value/dict_table.rs — 辞書のキーの表（object_memory_plan.md 3-3 の ⅲ）。
//
// 以前は `IndexMap<HKey, ()>`（中は hashbrown）で、生成コードからは引けなかった。ここではキーを挿入順のエントリの配列（`repr(C)` の
// [`DictEntry`]: 保存したハッシュ・タグ付きの 16 バイトのキー〔D-13・`tagged_slot.rs`〕）に置き、要素が [`SMALL`] 個を超えたら開ポインタ法の
// 索引（位置 + 1 の `u32`・0 は空き・大きさは 2 のべきで要素の数の 2 倍以上・線形に探す）を持つ。整数のキーはタグの中身が数そのもの、文字列
// のキーはボックスのポインタなので、生成コードが決まった位置から読んで比べられる（3-3 の ⅳ）。値は `DictData::vals`（同じ位置）。
//
// ⚠ キーの参照（文字列のボックス・インスタンスなど）は表が持ち、取り除く・空にする・捨てるときに手で捨てる（エントリは `Copy`）。
// ⚠ 生成コードが読む位置は [`DICT_ENTRIES_OFFSET`] などの定数。レイアウトを変えたら `arc_format::OBJECT_LAYOUT` を上げること。

use super::list_data::NumVec;
use super::tagged_slot;
use super::*;

/// この数までの表は索引を作らず前から探す（整数・文字列のキーはハッシュも取らない）。
pub(crate) const SMALL: usize = 8;

/// エントリ 1 つ（24 バイト）: 保存したハッシュと、タグ付きのキー（バイト 0〜7 がタグ・バイト 8〜15 が中身）。
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct DictEntry {
    pub(crate) hash: u64,
    key: [u64; 2],
}

/// [`DictEntry`] の中のキーのタグの位置（バイト）。中身は次の 8 バイト。
#[allow(dead_code)] // VS Code 拡張の解析器はネイティブ codegen を持たない
pub(crate) const DICT_ENTRY_KEY_OFFSET: usize = std::mem::offset_of!(DictEntry, key);
/// [`DictEntry`] の大きさ（バイト）。
#[allow(dead_code)]
pub(crate) const DICT_ENTRY_SIZE: usize = std::mem::size_of::<DictEntry>();

/// キーの表（このファイルの先頭）。
///
/// メンバー:
/// - `entries`（`NumVec<DictEntry>`）: 挿入順のエントリ
/// - `index`（`NumVec<u32>`）: 開ポインタ法の索引（要素が [`SMALL`] 個以下なら空）
#[repr(C)]
pub(crate) struct DictTable {
    entries: NumVec<DictEntry>,
    index: NumVec<u32>,
}

/// [`DictTable`] の中の、エントリの配列（`NumVec`）の位置（バイト）。
#[allow(dead_code)]
pub(crate) const DICT_ENTRIES_OFFSET: usize = std::mem::offset_of!(DictTable, entries);
/// [`DictTable`] の中の、索引（`NumVec<u32>`）の位置（バイト）。
#[allow(dead_code)]
pub(crate) const DICT_INDEX_OFFSET: usize = std::mem::offset_of!(DictTable, index);

impl std::fmt::Debug for DictTable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries((0..self.len()).map(|i| (self.hash_at(i), self.key_at(i).to_value()))).finish()
    }
}

impl Default for DictTable {
    fn default() -> Self {
        Self::with_capacity(0)
    }
}

impl DictTable {
    /// 空の表（エントリ `n` 個分の領域を先に取る）。
    pub(crate) fn with_capacity(n: usize) -> Self {
        DictTable { entries: NumVec::with_capacity(n), index: NumVec::with_capacity(0) }
    }

    /// エントリの数。
    #[inline(always)]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// 位置 `i`（範囲の内）の保存したハッシュ。
    #[inline(always)]
    pub(crate) fn hash_at(&self, i: usize) -> u64 {
        self.entries[i].hash
    }

    /// 位置 `i`（範囲の内）のキーを写さずに見せる。
    #[inline(always)]
    pub(crate) fn key_at(&self, i: usize) -> ElemRef<'_> {
        let p = self.entries[i].key.as_ptr() as *mut u64;
        // SAFETY: 書いたキーのタグ付きのスロット。`&self` の間は書き換わらない
        unsafe { tagged_slot::view(p) }
    }

    /// 整数のキー `n` の位置（型厳密: 整数のキーとだけ等しい）。
    #[inline(always)]
    pub(crate) fn find_int(&self, n: i64) -> Option<usize> {
        let same = |e: &DictEntry| e.key[0] == tagged_slot::tag::INT && e.key[1] == n as u64;
        if self.index.is_empty() {
            return self.entries.iter().position(same);
        }
        self.probe(crate::interpreter::ops::key_hash::hash_int(n), same)
    }

    /// 文字列のキー `s` の位置（型厳密）。
    #[inline(always)]
    pub(crate) fn find_str(&self, s: &str) -> Option<usize> {
        let same = |e: &DictEntry| {
            e.key[0] == tagged_slot::tag::STR && {
                // SAFETY: タグが `str` の中身は `SharedText` のビット（表が参照を持つ）
                let t = unsafe { &*(e.key.as_ptr().add(1) as *const crate::shared_text::SharedText) };
                std::ptr::eq(t.as_ptr(), s.as_ptr()) && t.len() == s.len() || crate::interpreter::ops::item_fast::text_eq(t, s)
            }
        };
        if self.index.is_empty() {
            return self.entries.iter().position(same);
        }
        self.probe(crate::interpreter::ops::key_hash::hash_str(s), same)
    }

    /// ハッシュが `hash` で `eq` が真になるキーの位置（`eq` は保存したハッシュが同じキーにだけ呼ぶ・ユーザーの `__eq__` を呼びうる）。
    pub(crate) fn find_hashed(&self, hash: u64, mut eq: impl FnMut(&Value) -> bool) -> Option<usize> {
        let mut same = |e: &DictEntry| {
            // SAFETY: 書いたキーのタグ付きのスロット
            e.hash == hash && eq(&*unsafe { tagged_slot::view(e.key.as_ptr() as *mut u64) })
        };
        if self.index.is_empty() {
            return self.entries.iter().position(|e| same(e));
        }
        self.probe(hash, same)
    }

    /// 索引を線形に探す（`same` は保存したハッシュが同じエントリにだけ呼ぶ）。
    #[inline(always)]
    fn probe(&self, hash: u64, mut same: impl FnMut(&DictEntry) -> bool) -> Option<usize> {
        let mask = self.index.len() - 1;
        let mut i = hash as usize & mask;
        loop {
            let s = self.index[i];
            if s == 0 {
                return None;
            }
            let pos = s as usize - 1;
            let e = &self.entries[pos];
            if e.hash == hash && same(e) {
                return Some(pos);
            }
            i = (i + 1) & mask;
        }
    }

    /// 末尾にキーを足す（呼ぶ側がまだ無いキーだと確かめた・表が参照を持つ）。
    pub(crate) fn push(&mut self, hash: u64, key: Value) {
        let mut e = DictEntry { hash, key: [0, 0] };
        // SAFETY: 空のタグ付きのスロットに書く
        unsafe { tagged_slot::write(e.key.as_mut_ptr(), key) };
        self.entries.push(e);
        let n = self.entries.len();
        if n <= SMALL {
            return;
        }
        if self.index.len() < 2 * n {
            self.rebuild_index();
        } else {
            self.index_insert(hash, n - 1);
        }
    }

    /// 位置 `i`（範囲の内）のエントリを取り除いてキーを返す（残りの順は保つ・位置がずれるので索引は作り直す）。
    pub(crate) fn remove(&mut self, i: usize) -> Value {
        let e = self.entries.remove(i);
        if self.entries.len() <= SMALL {
            self.index = NumVec::with_capacity(0);
        } else {
            self.rebuild_index();
        }
        Self::take_key(e)
    }

    /// 最後のエントリを取り除いてキーを返す（ほかの位置は変わらないので、索引からその 1 つだけを抜く）。
    pub(crate) fn pop(&mut self) -> Option<Value> {
        let n = self.entries.len();
        let e = *self.entries.last()?;
        if !self.index.is_empty() {
            if n - 1 <= SMALL {
                self.index = NumVec::with_capacity(0);
            } else {
                self.index_remove(e.hash, n - 1);
            }
        }
        self.entries.pop();
        Some(Self::take_key(e))
    }

    /// 全部のエントリを取り除く（キーを捨てる）。
    pub(crate) fn clear(&mut self) {
        let old = std::mem::replace(&mut self.entries, NumVec::with_capacity(0));
        self.index = NumVec::with_capacity(0);
        for e in old.iter() {
            drop(Self::take_key(*e));
        }
    }

    /// エントリのキーを `Value` として引き取る（タグ付きのスロットから取り出す・エントリは以後使わない）。
    fn take_key(e: DictEntry) -> Value {
        // SAFETY: 書いたキーのタグ付きのスロットの値を写して返し、スロットは捨てない（参照は返した値へ移る）
        unsafe {
            let v = tagged_slot::view(e.key.as_ptr() as *mut u64).to_value();
            let mut k = e.key;
            tagged_slot::drop_at(k.as_mut_ptr());
            v
        }
    }

    /// 索引を作り直す（大きさは要素の数の 2 倍以上の 2 のべき・16 以上）。
    fn rebuild_index(&mut self) {
        let n = self.entries.len();
        let size = (2 * n).next_power_of_two().max(16);
        self.index = NumVec::from_vec(vec![0u32; size]);
        for pos in 0..n {
            let h = self.entries[pos].hash;
            self.index_insert(h, pos);
        }
    }

    /// 索引の空きに位置 `pos` を入れる。
    fn index_insert(&mut self, hash: u64, pos: usize) {
        let mask = self.index.len() - 1;
        let mut i = hash as usize & mask;
        while self.index[i] != 0 {
            i = (i + 1) & mask;
        }
        self.index[i] = pos as u32 + 1;
    }

    /// 索引から位置 `pos` を抜き、続くブロックを詰める（線形に探す表の、墓標を残さない消し方）。
    fn index_remove(&mut self, hash: u64, pos: usize) {
        let mask = self.index.len() - 1;
        let mut i = hash as usize & mask;
        while self.index[i] as usize != pos + 1 {
            i = (i + 1) & mask;
        }
        self.index[i] = 0;
        let mut j = i;
        loop {
            j = (j + 1) & mask;
            let s = self.index[j];
            if s == 0 {
                return;
            }
            // `j` のエントリの本来の位置 `k` が、空けた `i` から `j` までの間（循環して）に無ければ、`i` へ詰める
            let k = self.entries[s as usize - 1].hash as usize & mask;
            let between = if i <= j { i < k && k <= j } else { i < k || k <= j };
            if !between {
                self.index[i] = s;
                self.index[j] = 0;
                i = j;
            }
        }
    }
}

impl Drop for DictTable {
    fn drop(&mut self) {
        for e in self.entries.iter() {
            let mut k = e.key;
            // SAFETY: 書いたキーのタグ付きのスロット。表を捨てるので以後読まない
            unsafe { tagged_slot::drop_at(k.as_mut_ptr()) };
        }
    }
}

#[cfg(test)]
#[path = "dict_table/tests.rs"]
mod tests;
