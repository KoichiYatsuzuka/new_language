// native_api/arena_store.rs — ハンドルの値の表（アリーナ）と、ループ変数のピン留めのスロット（object_memory_plan.md 3-1 の ⅱ の ⑤）。
//
// ハンドル `h` の値:
//   - `0 <= h < PINNED_BASE` … アリーナのスロット `vals[h]`（`Vec` の位置。巻き戻し・詰め直しで消える・動く）
//   - `PINNED_BASE <= h < PINNED_BASE + PINNED_SLOTS` … ピン留めのスロット `pinned[h - PINNED_BASE]`
//
// ピン留めのスロットは `for x in <list[クラス]>` のループ変数のためのスロット（`iter_begin_pinned`）。スロットの値は要素を
// **参照カウントを数えずに**指す `Value::Instance`（`InstRef::alias_unowned`）で、生成コードが反復ごとにスロットの `InstRef` へ要素のブロックの
// ポインタを書く。要素は入口で取ったコピーの配列（`NativeIter::Pinned`）が生かす。スロットは巻き戻し・詰め直しで消えず動かないので、
// 反復ごとに要素をアリーナへ積まずに、ハンドル（スロットの番号）を従来の経路（コールバック）へそのまま渡せる。
// ⚠ スロットは捨てない（`ManuallyDrop`）。ループが終わった後のスロットの値は解放済みのインスタンスを指しうるので、生成コードはループ変数の
//   ハンドルをループの外へ出さない形でだけ使う（`llvm_codegen` の `pinned_loop_class`・`pinned.rs`）。

use std::mem::ManuallyDrop;

use super::Value;

/// ピン留めのスロットの最初のハンドル。アリーナのスロット（`Vec` の位置）とは重ならない。
pub(crate) const PINNED_BASE: i64 = 1 << 40;
/// ピン留めのスロットの数（同時に回っている、スロットを使うループの数の上限。超えたループは従来の経路で回る）。
pub(crate) const PINNED_SLOTS: usize = 64;

/// `h` がピン留めのスロットのハンドルか。
///
/// 例: `if is_pinned(h) { return h; }`（詰め直しで動かさない）
#[inline(always)]
pub(crate) fn is_pinned(h: i64) -> bool {
    (PINNED_BASE..PINNED_BASE + PINNED_SLOTS as i64).contains(&h)
}

/// ハンドルの値の表。`Vec<Value>`（アリーナのスロット）として読み書きでき（`Deref`）、ハンドルで引く `get` / `get_mut` / 添字は
/// ピン留めのスロットも引く。
///
/// メンバー:
/// - `vals`（`Vec<Value>`）: アリーナのスロット（ハンドル = 位置）
/// - `pinned`（`Box<[ManuallyDrop<Value>]>`・`PINNED_SLOTS` 個。初めて使うまで空）: ピン留めのスロット（ハンドル = `PINNED_BASE` + 位置）。捨てない
///
/// 関数:
/// - [`Self::with_capacity`]: 空の表
/// - [`Self::with_fixed_values`]: 決まったハンドルの値（`None`・真偽値・小さい整数）を入れた表
/// - [`Self::get`] / [`Self::get_mut`]: ハンドルで引く（`get_mut` はピン留めのスロットを返さない）
/// - [`Self::pin_alias`]: ピン留めのスロットに要素を指す値を書き、生成コードが書き換える `InstRef` のスロットのポインタを返す
///
/// 例:
/// ```ignore
/// let mut a = Arena::with_capacity(8);
/// a.push(Value::Int(300));
/// assert!(matches!(a.get(0), Some(Value::Int(300))));
/// ```
pub(crate) struct Arena {
    vals: Vec<Value>,
    pinned: Box<[ManuallyDrop<Value>]>,
}

impl Arena {
    /// `n` 個分のスロットを確保した空の表。
    pub(crate) fn with_capacity(n: usize) -> Arena {
        Arena { vals: Vec::with_capacity(n), pinned: Box::default() }
    }

    /// 決まったハンドルの値を入れた表。その後ろに `n` 個分のスロットを確保しておく。
    pub(crate) fn with_fixed_values(n: usize) -> Arena {
        let mut arena = Arena::with_capacity(super::INT_CACHE_BASE + n);
        arena.push(Value::None); // TL_NONE
        arena.push(Value::Bool(true)); // TL_TRUE
        arena.push(Value::Bool(false)); // TL_FALSE
        arena.extend((0..super::INT_CACHE_END).map(Value::Int));
        arena
    }

    /// ハンドル `i` の値（アリーナのスロットかピン留めのスロット）。どちらでもなければ `None`。
    ///
    /// 例: `st.arena.get(h as usize)`
    #[inline(always)]
    pub(crate) fn get(&self, i: usize) -> Option<&Value> {
        match self.vals.get(i) {
            Some(v) => Some(v),
            None => self.get_pinned(i),
        }
    }

    /// [`Self::get`] の外れたときの経路（ピン留めのスロット）。
    #[cold]
    #[inline(never)]
    fn get_pinned(&self, i: usize) -> Option<&Value> {
        let k = i.checked_sub(PINNED_BASE as usize)?;
        self.pinned.get(k).map(|v| &**v)
    }

    /// アリーナのスロット `i` を書き換えるための参照。⚠ ピン留めのスロットは返さない（スロットは要素を指すコピーで、書き換えると要素の参照カウントが
    /// 合わなくなる）。書き換える経路（作りたての値を取り出す・C の書き戻し）へピン留めのスロットが来るのは生成コードのエラー。
    ///
    /// 例: `if let Some(slot) = st.arena.get_mut(h as usize) { *slot = v; }`
    #[inline]
    pub(crate) fn get_mut(&mut self, i: usize) -> Option<&mut Value> {
        debug_assert!(!is_pinned(i as i64), "a pinned loop-variable slot reached a writing path (handle {i})");
        self.vals.get_mut(i)
    }

    /// ピン留めのスロット `slot` に `first` を指す値（参照カウントを数えないコピー）を書き、その値の中の `InstRef` のスロットのポインタを返す。
    /// 生成コードはそのポインタへ要素のブロックのポインタを書いて、スロットの値を反復ごとの要素に替える（`InstRef` はブロックのポインタ 8 バイト・`repr(transparent)`）。
    ///
    /// # Safety
    /// スロットの値を読む間、スロットが指すインスタンス（`first` と、後でポインタに書かれる要素）をほかの参照が生かしていること。
    ///
    /// 例: `let addr = unsafe { st.arena.pin_alias(k, &refs[0]) };`
    pub(crate) unsafe fn pin_alias(&mut self, slot: usize, first: &crate::interpreter::value::InstRef) -> *mut *mut u64 {
        if self.pinned.is_empty() {
            self.pinned = (0..PINNED_SLOTS).map(|_| ManuallyDrop::new(Value::None)).collect();
        }
        // 前の値は捨てない（参照カウントを数えない写しか `None`）
        // SAFETY: 関数の契約
        let alias = ManuallyDrop::into_inner(unsafe { first.alias_unowned() });
        self.pinned[slot] = ManuallyDrop::new(Value::Instance(alias));
        match &mut *self.pinned[slot] {
            Value::Instance(r) => r as *mut crate::interpreter::value::InstRef as *mut *mut u64,
            _ => unreachable!("the slot was just written with an instance"),
        }
    }
}

impl std::ops::Deref for Arena {
    type Target = Vec<Value>;
    #[inline(always)]
    fn deref(&self) -> &Vec<Value> {
        &self.vals
    }
}

impl std::ops::DerefMut for Arena {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Vec<Value> {
        &mut self.vals
    }
}

impl std::ops::Index<usize> for Arena {
    type Output = Value;
    #[inline]
    fn index(&self, i: usize) -> &Value {
        match self.get(i) {
            Some(v) => v,
            None => panic!("invalid native handle {i} (arena length {})", self.vals.len()),
        }
    }
}
