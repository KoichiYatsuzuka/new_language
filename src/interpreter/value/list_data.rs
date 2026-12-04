// value/list_data.rs — Arrow の `list` の中身 `ListData`（object_memory_plan.md 2-4 の ②・D-16）。
//
// 要素の並びは静的な型で決める（D-16）: `list[float]` は `f64` の並び、`list[int]` は `i64` の並び、ほかは `Value` の並び。
// ⚠ 中身の並び（`Vec<Value>` など）はこの型の外へ出さない。要素はこの型のメソッド越しに読み書きする（並びを替えても
//   呼ぶ側を変えずに済むように・2-2 の `InstanceData` と同じ考え）。
//   - 読む: `get` / `iter` は [`ElemRef`]（`Value` の参照か、数から作った `Value`。`Deref` で `&Value` として使える）
//   - 書く: `push` / `set` / `insert` / `extend` / `splice` は並びの型に合わない値を誤り（`TypeError`）にする（静的な型が
//     入れさせないので、来るのは型の穴だけ・regulations.md「黙って置き換えない」）

use super::Value;

/// `list` の中身（要素の並び）。
///
/// メンバー:
/// - `store`（[`Store`]・private）: 要素の並び（種類ごと）
///
/// 例:
/// ```ignore
/// let mut xs = ListData::from(vec![Value::Int(1)]);
/// xs.push(Value::Int(2)).unwrap();
/// assert_eq!(xs.len(), 2);
/// assert!(matches!(*xs.get(1).unwrap(), Value::Int(2)));
/// ```
#[derive(Default, Clone)]
pub struct ListData {
    store: Store,
}

/// 要素の並びの種類（D-16）。
#[derive(Clone)]
enum Store {
    /// どの値も入る並び（要素の型が `Any` / trait / Union / Protocol・クラス・`str` など）
    Val(Vec<Value>),
}

impl Default for Store {
    fn default() -> Self {
        Store::Val(Vec::new())
    }
}

/// 要素 1 つの読み出し: 並びの中の `Value` の参照か、数の並びから作った `Value`。`&Value` として使う（`Deref`）。
///
/// 例: `if let Some(v) = xs.get(0) { print(&*v) }`
pub enum ElemRef<'a> {
    Ref(&'a Value),
    /// 数の並び（2-4 の ② の後段）から作った値
    #[allow(dead_code)]
    Own(Value),
}

impl std::ops::Deref for ElemRef<'_> {
    type Target = Value;
    #[inline(always)]
    fn deref(&self) -> &Value {
        match self {
            ElemRef::Ref(v) => v,
            ElemRef::Own(v) => v,
        }
    }
}

impl ElemRef<'_> {
    /// 写した値。
    #[inline]
    pub fn to_value(&self) -> Value {
        (**self).clone()
    }
}

impl std::fmt::Debug for ElemRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

/// [`ListData::iter`] の反復子（要素を前から [`ElemRef`] で）。
pub struct ListIter<'a> {
    inner: std::slice::Iter<'a, Value>,
}

impl<'a> Iterator for ListIter<'a> {
    type Item = ElemRef<'a>;
    #[inline]
    fn next(&mut self) -> Option<ElemRef<'a>> {
        self.inner.next().map(ElemRef::Ref)
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

impl DoubleEndedIterator for ListIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        self.inner.next_back().map(ElemRef::Ref)
    }
}

impl ExactSizeIterator for ListIter<'_> {}

impl From<Vec<Value>> for ListData {
    fn from(items: Vec<Value>) -> Self {
        ListData { store: Store::Val(items) }
    }
}

impl FromIterator<Value> for ListData {
    fn from_iter<I: IntoIterator<Item = Value>>(iter: I) -> Self {
        ListData::from(iter.into_iter().collect::<Vec<Value>>())
    }
}

impl std::fmt::Debug for ListData {
    /// 要素の並び（`Vec<Value>` の `Debug` と同じ形）。
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl ListData {
    /// 同じ種類の並びの、空の `list`（要素 `n` 個分の領域を先に取る）。連結・繰り返しの結果が元の並びの種類を保つ（D-16）。
    pub fn empty_like(&self, n: usize) -> Self {
        match &self.store {
            Store::Val(_) => ListData { store: Store::Val(Vec::with_capacity(n)) },
        }
    }

    /// 要素の数。
    #[inline]
    pub fn len(&self) -> usize {
        match &self.store {
            Store::Val(v) => v.len(),
        }
    }

    /// 要素が無いか。
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 要素 `i`（範囲の外は `None`）。
    #[inline]
    pub fn get(&self, i: usize) -> Option<ElemRef<'_>> {
        match &self.store {
            Store::Val(v) => v.get(i).map(ElemRef::Ref),
        }
    }

    /// 最初の要素。
    #[inline]
    pub fn first(&self) -> Option<ElemRef<'_>> {
        self.get(0)
    }

    /// 要素を前から。
    #[inline]
    pub fn iter(&self) -> ListIter<'_> {
        match &self.store {
            Store::Val(v) => ListIter { inner: v.iter() },
        }
    }

    /// 要素を写しながら前から（`iter().map(|v| v.to_value())` と同じ）。
    #[inline]
    pub fn iter_values(&self) -> impl DoubleEndedIterator<Item = Value> + ExactSizeIterator + '_ {
        self.iter().map(|v| v.to_value())
    }

    /// 要素 `i` を写した値（範囲の外ならパニック・添字と同じ。呼ぶ側が範囲を確かめる）。
    #[inline]
    #[track_caller]
    pub fn value_at(&self, i: usize) -> Value {
        match self.get(i) {
            Some(v) => v.to_value(),
            None => panic!("list index {i} out of range (len {})", self.len()),
        }
    }

    /// 要素の並びを `&[Value]` として `f` に渡す。`Value` の並びはそのまま、数の並びは写した並びを渡す（読むだけの関数へ渡す道。
    /// 速さが要る道は [`Self::iter`] / [`Self::get`] で読むこと）。
    ///
    /// 例: `let n = xs.with_slice(|s| count_plain(s));`
    pub fn with_slice<R>(&self, f: impl FnOnce(&[Value]) -> R) -> R {
        match &self.store {
            Store::Val(items) => f(items),
        }
    }

    /// 要素を全部 `vals` に替える（並びの種類は保つ）。並びの型に合わない値があれば `TypeError`（替えない）。
    /// 並べ替えた結果を戻す道（`sort`）が使う。
    pub fn replace_all(&mut self, vals: Vec<Value>) -> Result<(), String> {
        for v in &vals {
            self.accepts(v)?;
        }
        match &mut self.store {
            Store::Val(items) => *items = vals,
        }
        Ok(())
    }

    /// 位置 `i`（負なら後ろから）を、範囲の内なら添字にする。
    ///
    /// 例: `xs.index_of(-1) == Some(xs.len() - 1)`
    #[inline]
    pub fn index_of(&self, i: i64) -> Option<usize> {
        let i = if i < 0 { i + self.len() as i64 } else { i };
        usize::try_from(i).ok().filter(|&i| i < self.len())
    }

    /// 範囲 `range` の要素を写した、同じ種類の並びの `list`（切り出し・範囲は呼ぶ側が確かめる・D-16）。
    pub fn slice_range(&self, range: std::ops::Range<usize>) -> ListData {
        match &self.store {
            Store::Val(v) => ListData { store: Store::Val(v[range].to_vec()) },
        }
    }

    /// 添字の並び `idx` の要素を写した、同じ種類の並びの `list`（飛び飛びの切り出し・添字は呼ぶ側が確かめる・D-16）。
    pub fn select(&self, idx: impl IntoIterator<Item = usize>) -> ListData {
        match &self.store {
            Store::Val(v) => ListData { store: Store::Val(idx.into_iter().map(|i| v[i].clone()).collect()) },
        }
    }

    /// 値 `v` がこの並びに入るか。
    #[inline]
    pub fn fits(&self, v: &Value) -> bool {
        self.accepts(v).is_ok()
    }

    /// 要素 `i`（範囲の内）を `v` に替え、前の値を返す。並びに入らない値なら替えずに `v` を返す（速い道が今までの入口へ回す）。
    #[inline]
    pub fn replace_at(&mut self, i: usize, v: Value) -> Result<Value, Value> {
        if !self.fits(&v) {
            return Err(v);
        }
        match &mut self.store {
            Store::Val(items) => Ok(std::mem::replace(&mut items[i], v)),
        }
    }

    /// 要素を写した `Vec`。
    pub fn to_vec(&self) -> Vec<Value> {
        match &self.store {
            Store::Val(v) => v.clone(),
        }
    }

    /// 値 `v` がこの並びに入るか（入らなければ誤りの文面）。
    #[inline(always)]
    fn accepts(&self, _v: &Value) -> Result<(), String> {
        match &self.store {
            Store::Val(_) => Ok(()),
        }
    }

    /// 末尾に足す。並びの型に合わなければ `TypeError`。
    #[inline]
    pub fn push(&mut self, v: Value) -> Result<(), String> {
        self.accepts(&v)?;
        match &mut self.store {
            Store::Val(items) => items.push(v),
        }
        Ok(())
    }

    /// 末尾に足す。並びに入らない値なら足さずに `v` を返す（速い道が今までの入口へ回す・入口が誤りにする）。
    #[inline]
    pub fn try_push(&mut self, v: Value) -> Result<(), Value> {
        if !self.fits(&v) {
            return Err(v);
        }
        match &mut self.store {
            Store::Val(items) => items.push(v),
        }
        Ok(())
    }

    /// 要素 `i`（範囲の内）を `v` に替え、前の値を返す。並びの型に合わなければ `TypeError`（替えない）。
    pub fn set(&mut self, i: usize, v: Value) -> Result<Value, String> {
        self.accepts(&v)?;
        match &mut self.store {
            Store::Val(items) => Ok(std::mem::replace(&mut items[i], v)),
        }
    }

    /// 末尾に並べて足す。並びの型に合わない値があれば `TypeError`（それまでの値は足したまま）。
    pub fn extend(&mut self, vals: impl IntoIterator<Item = Value>) -> Result<(), String> {
        for v in vals {
            self.push(v)?;
        }
        Ok(())
    }

    /// 範囲 `range` を `vals` に置き換える（範囲は呼ぶ側が確かめる）。並びの型に合わない値があれば `TypeError`（置き換えない）。
    pub fn splice(&mut self, range: std::ops::Range<usize>, vals: Vec<Value>) -> Result<(), String> {
        for v in &vals {
            self.accepts(v)?;
        }
        match &mut self.store {
            Store::Val(items) => {
                items.splice(range, vals);
            }
        }
        Ok(())
    }

    /// 末尾を取り出す。
    #[inline]
    pub fn pop(&mut self) -> Option<Value> {
        match &mut self.store {
            Store::Val(items) => items.pop(),
        }
    }

    /// `Value` の並びなら、その要素の並び（数の並びは `None`）。番地で要素を読む速い道（VM の `for`）が使う。
    #[inline]
    pub fn values(&self) -> Option<&[Value]> {
        match &self.store {
            Store::Val(items) => Some(items),
        }
    }

    /// `Value` の並びなら、その要素の並びを書くために（数の並びは `None`）。⚠ 並びの型に合わない値を書かないこと。
    #[inline]
    pub fn values_mut(&mut self) -> Option<&mut [Value]> {
        match &mut self.store {
            Store::Val(items) => Some(items),
        }
    }
}
