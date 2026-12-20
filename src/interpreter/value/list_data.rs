// value/list_data.rs — Arrow の `list` の中身 `ListData`（object_memory_plan.md 2-4 の ②・D-16）。
//
// 要素の並びは静的な型で決める（D-16）: `list[float]` は `f64` の並び、`list[int]` は `i64` の並び、要素の型がクラス・trait などの
// `list` はインスタンスのブロックのポインタの並び（D-5・3-1 の ⅲ）、ほかは `Value` の並び。
// 作る所（リテラル・内包・型の付いた空の `[]`）で型検査が書いた種類（`ast::ElemKindCell`）を見て [`ListData::pack`] する。
// 連結・繰り返し・切り出し・コピーは元の並びの種類を保つ。
// ⚠ 中身の並び（`Vec<Value>` など）はこの型の外へ出さない。要素はこの型のメソッド越しに読み書きする（並びを替えても
//   呼ぶ側を変えずに済むように・2-2 の `InstanceData` と同じ考え）。
//   - 読む: `get` / `iter` は [`ElemRef`]（`Value` の参照か、数から作った `Value`。`Deref` で `&Value` として使える）
//   - 書く: `push` / `set` / `insert` / `extend` / `splice` / `replace_all`。数の並びに入らない値を書くと、並びを `Value` の並びに
//     広げてから書く（[`ListData::widen`]）。
//
// ⚠ 広げるのは値を置き換えることではない（要素の値はそのまま・並びの表現だけが変わる）ので、regulations.md の「黙って置き換えない」
//   には当たらない。広がるのは、静的な型が広いコピー（`let a: list[float]` を `mut e: list[Any] = a` で写すと、コピーは `list[Any]` に
//   なり `str` を入れてよい・D-16 の共変）に、その型の値を入れたときだけ。共有する `mut` 仮引数へは要素の型が同じ容器しか渡せない
//   （2-4 の ①）ので、`list[float]` として共有している並びが広がることは無い。

use super::{InstRef, Value};
pub use crate::ast::ListElemKind;

#[path = "list_data/obj_run.rs"]
mod obj_run;
use obj_run::ObjRun;
pub use obj_run::ObjShare;
pub(crate) use obj_run::{OBJ_BUF_CAP_OFFSET, OBJ_BUF_LEN_OFFSET, OBJ_BUF_PTR_OFFSET, OBJ_BUF_SHARES_OFFSET};

#[path = "list_data/num_vec.rs"]
mod num_vec;
pub(crate) use num_vec::NumVec;
pub(crate) use num_vec::{NUM_VEC_CAP_OFFSET, NUM_VEC_LEN_OFFSET, NUM_VEC_PTR_OFFSET};

/// field 92 `iter_begin_num` / 136 `iter_begin_num_at`（`for` の入口）の種類: 要素の文字列のボックスのポインタを並べる（`int` は 0・`float` は 1・
/// object_memory_plan.md 3-21 の ⅳ）。
pub(crate) const ITER_KIND_STR: i32 = 2;

/// 並びの種類のタグ（[`ListData`] の先頭の 8 バイト・object_memory_plan.md 3-3 の ⅰ）: `list[float]` の数の並び。生成コードが読んで比べる。
pub(crate) const LIST_TAG_F64: u64 = 1;
/// 並びの種類のタグ: `list[int]` の数の並び。
pub(crate) const LIST_TAG_I64: u64 = 2;
/// 並びの種類のタグ: インスタンスのポインタの並び（`list[クラス]`・タグの次の 8 バイトが [`ObjShare`] と同じ頭のポインタ・3-11 の ⅴ）。
pub(crate) const LIST_TAG_OBJ: u64 = 3;
/// [`ListData`] の中の、並びの種類のタグの位置（バイト・`Store` は `repr(u64)` なので先頭）。
pub(crate) const LIST_TAG_OFFSET: usize = 0;
/// [`ListData`] の中の、数の並び（[`NumVec`]）の位置（バイト）。`repr(u64)` の enum の変種は「タグ・スロット」の `repr(C)` の構造体と
/// 同じ並びなので、タグの次の 8 バイト（[`NumLayout`] で求める）。
pub(crate) const LIST_NUMS_OFFSET: usize = std::mem::offset_of!(NumLayout, nums);

/// `Store::F64` / `Store::I64` の並び（`repr(u64)` の enum の変種の並びの定義どおり）。位置を求めるためだけの型（作らない）。
#[allow(dead_code)]
#[repr(C)]
struct NumLayout {
    tag: u64,
    nums: NumVec<f64>,
}

/// `list` の中身（要素の並び）。
///
/// メンバー:
/// - `store`（[`Store`]・private）: 要素の並び（種類ごと）
///
/// 例:
/// ```ignore
/// let mut xs = ListData::from(vec![Value::Float(1.0)]);
/// xs.pack(ListElemKind::F64);
/// xs.push(Value::Float(2.0));
/// assert_eq!(xs.len(), 2);
/// assert!(matches!(*xs.get(1).unwrap(), Value::Float(f) if f == 2.0));
/// ```
///
/// ⚠ 並びは決めてある（`repr(C)`・3-3 の ⅰ）: 先頭の 8 バイトが種類のタグ（[`LIST_TAG_OFFSET`]）、数の並びなら続いて [`NumVec`]
///   （[`LIST_NUMS_OFFSET`]）。生成コードが `list[float]` / `list[int]` のスロットへ容量の内で追加するときに読み書きする。
#[derive(Default, Clone)]
#[repr(C)]
pub struct ListData {
    store: Store,
}

/// 要素の並びの種類（D-16）。⚠ `repr(u64)`（タグの値は決めてある・[`LIST_TAG_F64`] / [`LIST_TAG_I64`]）。生成コードがタグを読む。
#[derive(Clone)]
#[repr(u64)]
enum Store {
    /// どの値も入る並び（要素の型が `Any` / trait / Union / Protocol・クラス・`str` など）
    Val(Vec<Value>) = 0,
    /// `list[float]` の並び
    F64(NumVec<f64>) = LIST_TAG_F64,
    /// `list[int]` の並び
    I64(NumVec<i64>) = LIST_TAG_I64,
    /// インスタンスのブロックのポインタの並び（要素の型がクラス・trait などの `list`・D-5・object_memory_plan.md 3-1 の ⅲ）。`InstRef` は
    /// `repr(transparent)` なので、中身はブロックのポインタの並び。クラスは揃えない（trait の `list` は別のクラスが混ざる）。並びは `for` の
    /// 入口と共有できる（[`ObjRun`]・3-1 の ⅲ の ④）
    Obj(ObjRun) = LIST_TAG_OBJ,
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
    /// 並びの中の数から作った値（`int` / `float`・[`ElemRef::num`]）か、スロットの値を参照の数を足さずに見せる値（インスタンスの型ごとの
    /// スロット・[`ElemRef::view`]・object_memory_plan.md 2-6 の ⅲ）。⚠ どちらも捨てない（`ManuallyDrop`）: 数は何も持たず、見せる値の参照は
    /// スロットが持っている。`ElemRef` を捨てるたびに `Value` を捨てる呼び出しが残ると、辞書・リストの速い道の 1 割を食った。
    Own(std::mem::ManuallyDrop<Value>),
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

impl<'a> ElemRef<'a> {
    /// 数の並びから作った値の `ElemRef`（`v` は `int` か `float`）。
    #[inline(always)]
    pub(crate) fn num(v: Value) -> Self {
        debug_assert!(matches!(v, Value::Int(_) | Value::Float(_)));
        ElemRef::Own(std::mem::ManuallyDrop::new(v))
    }

    /// スロットが持つ値を、参照の数を足さずに見せる `ElemRef`（捨てない）。
    ///
    /// # Safety
    /// `v` の中の参照（ポインタ）は、`ElemRef` を使い終わるまでスロットが持ち続けること（`v` はそのスロットの値をビットのまま写したもの）。
    #[inline(always)]
    pub(crate) unsafe fn view(v: Value) -> Self {
        ElemRef::Own(std::mem::ManuallyDrop::new(v))
    }

    /// 写した値。
    #[inline]
    pub fn to_value(&self) -> Value {
        (**self).clone()
    }

    /// ポインタの並びの要素を、参照の数を足さずに `Value::Instance` として見せる（捨てない）。
    #[inline(always)]
    fn obj(r: &'a InstRef) -> Self {
        // SAFETY: `r` は並びが持ち、`ElemRef` の寿命（並びの借用）の間は捨てられない
        unsafe { ElemRef::view(Value::Instance(std::mem::ManuallyDrop::into_inner(r.alias_unowned()))) }
    }
}

impl std::borrow::Borrow<Value> for ElemRef<'_> {
    #[inline(always)]
    fn borrow(&self) -> &Value {
        self
    }
}

impl std::fmt::Debug for ElemRef<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&**self, f)
    }
}

/// [`ListData::iter`] の反復子（要素を前から [`ElemRef`] で）。
#[derive(Clone)]
pub struct ListIter<'a> {
    inner: IterInner<'a>,
}

#[derive(Clone)]
enum IterInner<'a> {
    Val(std::slice::Iter<'a, Value>),
    F64(std::slice::Iter<'a, f64>),
    I64(std::slice::Iter<'a, i64>),
    Obj(std::slice::Iter<'a, InstRef>),
}

impl<'a> Iterator for ListIter<'a> {
    type Item = ElemRef<'a>;
    #[inline]
    fn next(&mut self) -> Option<ElemRef<'a>> {
        match &mut self.inner {
            IterInner::Val(it) => it.next().map(ElemRef::Ref),
            IterInner::F64(it) => it.next().map(|f| ElemRef::num(Value::Float(*f))),
            IterInner::I64(it) => it.next().map(|n| ElemRef::num(Value::Int(*n))),
            IterInner::Obj(it) => it.next().map(ElemRef::obj),
        }
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match &self.inner {
            IterInner::Val(it) => it.size_hint(),
            IterInner::F64(it) => it.size_hint(),
            IterInner::I64(it) => it.size_hint(),
            IterInner::Obj(it) => it.size_hint(),
        }
    }
}

impl DoubleEndedIterator for ListIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            IterInner::Val(it) => it.next_back().map(ElemRef::Ref),
            IterInner::F64(it) => it.next_back().map(|f| ElemRef::num(Value::Float(*f))),
            IterInner::I64(it) => it.next_back().map(|n| ElemRef::num(Value::Int(*n))),
            IterInner::Obj(it) => it.next_back().map(ElemRef::obj),
        }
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

/// 値 `v` が種類 `kind` の並びに入るか。
#[inline(always)]
fn fits_kind(store: &Store, v: &Value) -> bool {
    match store {
        Store::Val(_) => true,
        Store::F64(_) => matches!(v, Value::Float(_)),
        Store::I64(_) => matches!(v, Value::Int(_)),
        Store::Obj(_) => matches!(v, Value::Instance(_)),
    }
}

impl ListData {
    /// 種類 `kind` の空の並び（要素 `n` 個分の領域を先に取る）。
    ///
    /// 例: `let xs = ListData::with_kind(ListElemKind::F64, 4);`
    pub fn with_kind(kind: ListElemKind, n: usize) -> Self {
        let store = match kind {
            ListElemKind::Val => Store::Val(Vec::with_capacity(n)),
            ListElemKind::F64 => Store::F64(NumVec::with_capacity(n)),
            ListElemKind::I64 => Store::I64(NumVec::with_capacity(n)),
            ListElemKind::Obj => Store::Obj(ObjRun::with_capacity(n)),
        };
        ListData { store }
    }

    /// 値の列 `items` を種類 `kind` の並びにした `list`（入らない値があれば `Value` の並びのまま・[`Self::pack`]）。
    ///
    /// 例: `ListData::packed(vec![Value::Float(1.0)], ListElemKind::F64)`
    pub fn packed(items: Vec<Value>, kind: ListElemKind) -> Self {
        let mut data = ListData::from(items);
        data.pack(kind);
        data
    }

    /// 並びの種類。
    #[inline]
    pub fn kind(&self) -> ListElemKind {
        match &self.store {
            Store::Val(_) => ListElemKind::Val,
            Store::F64(_) => ListElemKind::F64,
            Store::I64(_) => ListElemKind::I64,
            Store::Obj(_) => ListElemKind::Obj,
        }
    }

    /// `Value` の並びを種類 `kind` の並びに詰め直す（作る所が、型検査の書いた種類で呼ぶ・D-16）。要素が全部その種類に入るときだけ
    /// 詰め、入らない要素があれば `Value` の並びのまま（静的な型が `list[float]` なら全部入る。入らないのは型検査を通らない合成した
    /// AST だけで、並びの種類は値の意味を変えないので、遅いだけで結果は同じ）。数の並びは何もしない。
    ///
    /// 例: `xs.pack(ListElemKind::F64)`
    pub fn pack(&mut self, kind: ListElemKind) {
        if kind == ListElemKind::Obj {
            self.pack_obj();
            return;
        }
        let Store::Val(items) = &self.store else { return };
        let packed = match kind {
            ListElemKind::Val | ListElemKind::Obj => return,
            ListElemKind::F64 => {
                let mut out = Vec::with_capacity(items.capacity());
                for v in items {
                    let Value::Float(f) = v else { return };
                    out.push(*f);
                }
                Store::F64(out.into())
            }
            ListElemKind::I64 => {
                let mut out = Vec::with_capacity(items.capacity());
                for v in items {
                    let Value::Int(n) = v else { return };
                    out.push(*n);
                }
                Store::I64(out.into())
            }
        };
        self.store = packed;
    }

    /// [`Self::pack`] のポインタの並び: 要素が全部インスタンスなら、参照を `Value` から移してポインタの並びにする（参照の数は変えない）。
    fn pack_obj(&mut self) {
        let Store::Val(items) = &self.store else { return };
        if !items.iter().all(|v| matches!(v, Value::Instance(_))) {
            return;
        }
        let Store::Val(items) = std::mem::take(&mut self.store) else { return };
        let refs = items
            .into_iter()
            .map(|v| match v {
                Value::Instance(r) => r,
                _ => unreachable!("every element is an instance (checked above)"),
            })
            .collect();
        self.store = Store::Obj(ObjRun::from_vec(refs));
    }

    /// 数・ポインタの並びを `Value` の並びに広げる（入らない値を書く前・モジュールの頭の説明）。
    #[cold]
    #[inline(never)]
    fn widen(&mut self) {
        let vals: Vec<Value> = match &mut self.store {
            Store::Val(_) => return,
            Store::F64(v) => v.iter().map(|f| Value::Float(*f)).collect(),
            Store::I64(v) => v.iter().map(|n| Value::Int(*n)).collect(),
            // 参照は移す（数を変えない）
            Store::Obj(v) => std::mem::replace(v, ObjRun::with_capacity(0)).into_vec().into_iter().map(Value::Instance).collect(),
        };
        self.store = Store::Val(vals);
    }

    /// 値 `v` を書く前に、入らなければ広げる。
    #[inline(always)]
    fn make_room_for(&mut self, v: &Value) {
        if !fits_kind(&self.store, v) {
            self.widen();
        }
    }

    /// 同じ種類の並びの、空の `list`（要素 `n` 個分の領域を先に取る）。連結・繰り返しの結果が元の並びの種類を保つ（D-16）。
    pub fn empty_like(&self, n: usize) -> Self {
        Self::with_kind(self.kind(), n)
    }

    /// 要素の数。
    #[inline]
    pub fn len(&self) -> usize {
        match &self.store {
            Store::Val(v) => v.len(),
            Store::F64(v) => v.len(),
            Store::I64(v) => v.len(),
            Store::Obj(v) => v.len(),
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
            Store::F64(v) => v.get(i).map(|f| ElemRef::num(Value::Float(*f))),
            Store::I64(v) => v.get(i).map(|n| ElemRef::num(Value::Int(*n))),
            Store::Obj(v) => v.get(i).map(ElemRef::obj),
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
        let inner = match &self.store {
            Store::Val(v) => IterInner::Val(v.iter()),
            Store::F64(v) => IterInner::F64(v.iter()),
            Store::I64(v) => IterInner::I64(v.iter()),
            Store::Obj(v) => IterInner::Obj(v.iter()),
        };
        ListIter { inner }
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

    /// 要素の並びを `&[Value]` として `f` に渡す。`Value` の並びはそのまま、数の並びは写した並び、ポインタの並びは参照の数を足さずに
    /// 見せる並びを渡す（読むだけの関数へ渡す道。
    /// 速さが要る道は [`Self::iter`] / [`Self::get`] で読むこと）。
    ///
    /// 例: `let n = xs.with_slice(|s| count_plain(s));`
    pub fn with_slice<R>(&self, f: impl FnOnce(&[Value]) -> R) -> R {
        match &self.store {
            Store::Val(items) => f(items),
            Store::F64(_) | Store::I64(_) => f(&self.to_vec()),
            Store::Obj(items) => {
                // 参照の数を足さずに見せる並び（`ManuallyDrop` なので、並びを捨てても要素の参照は減らない）
                let view: Vec<std::mem::ManuallyDrop<Value>> = items
                    .iter()
                    // SAFETY: 要素は `self`（この呼び出しの間は借りている）が持つ
                    .map(|r| std::mem::ManuallyDrop::new(Value::Instance(std::mem::ManuallyDrop::into_inner(unsafe { r.alias_unowned() }))))
                    .collect();
                // SAFETY: `ManuallyDrop<Value>` は `Value` と同じ並び（`repr(transparent)`）
                f(unsafe { std::slice::from_raw_parts(view.as_ptr().cast::<Value>(), view.len()) })
            }
        }
    }

    /// 要素ごとに `f` で写した、同じ種類の並びの `list`（ディープコピー）。数の並びは数をそのまま写す（数のコピーは同じ数なので `f` を
    /// 呼ばない）。
    ///
    /// 例: `let copy = xs.map_copy(Interpreter::deep_copy_value);`
    pub fn map_copy(&self, mut f: impl FnMut(Value) -> Value) -> ListData {
        match &self.store {
            Store::Val(items) => ListData { store: Store::Val(items.iter().cloned().map(f).collect()) },
            Store::F64(_) | Store::I64(_) => self.clone(),
            Store::Obj(items) => {
                let mut out = ListData::from(items.iter().map(|r| f(Value::Instance(r.clone()))).collect::<Vec<Value>>());
                out.pack(ListElemKind::Obj);
                out
            }
        }
    }

    /// 数だけの並びか（中にインスタンスなどを持たない・凍らせるときに中を見なくてよい）。
    #[inline]
    pub fn is_numeric(&self) -> bool {
        matches!(self.store, Store::F64(_) | Store::I64(_))
    }

    /// 要素を全部 `vals` に替える（並びの種類は保つ。入らない値があれば広げる）。並べ替えた結果を戻す道（`sort`）が使う。
    pub fn replace_all(&mut self, vals: Vec<Value>) {
        let kind = self.kind();
        self.store = Store::Val(vals);
        self.pack(kind);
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
        let store = match &self.store {
            Store::Val(v) => Store::Val(v[range].to_vec()),
            Store::F64(v) => Store::F64(v[range].to_vec().into()),
            Store::I64(v) => Store::I64(v[range].to_vec().into()),
            Store::Obj(v) => Store::Obj(ObjRun::from_vec(v[range].to_vec())),
        };
        ListData { store }
    }

    /// 添字の並び `idx` の要素を写した、同じ種類の並びの `list`（飛び飛びの切り出し・添字は呼ぶ側が確かめる・D-16）。
    pub fn select(&self, idx: impl IntoIterator<Item = usize>) -> ListData {
        let store = match &self.store {
            Store::Val(v) => Store::Val(idx.into_iter().map(|i| v[i].clone()).collect()),
            Store::F64(v) => Store::F64(idx.into_iter().map(|i| v[i]).collect()),
            Store::I64(v) => Store::I64(idx.into_iter().map(|i| v[i]).collect()),
            Store::Obj(v) => Store::Obj(ObjRun::from_vec(idx.into_iter().map(|i| v[i].clone()).collect())),
        };
        ListData { store }
    }

    /// 値 `v` が今の並びに（広げずに）入るか。
    #[inline]
    pub fn fits(&self, v: &Value) -> bool {
        fits_kind(&self.store, v)
    }

    /// 要素 `i`（範囲の内）を `v` に替え、前の値を返す。今の並びに入らない値なら替えずに `v` を返す（速い道が今までの入口へ回す・
    /// 入口が広げて書く）。
    #[inline]
    pub fn replace_at(&mut self, i: usize, v: Value) -> Result<Value, Value> {
        // ⚠ 並びの種類で先に分ける（値と組にして照らすと、`Value` の並びの道でも値を余計に動かす）
        match &mut self.store {
            Store::Val(items) => Ok(std::mem::replace(&mut items[i], v)),
            Store::F64(items) => match v {
                Value::Float(f) => Ok(Value::Float(std::mem::replace(&mut items[i], f))),
                v => Err(v),
            },
            Store::I64(items) => match v {
                Value::Int(n) => Ok(Value::Int(std::mem::replace(&mut items[i], n))),
                v => Err(v),
            },
            Store::Obj(items) => match v {
                Value::Instance(r) => Ok(Value::Instance(std::mem::replace(&mut items.slice_mut()[i], r))),
                v => Err(v),
            },
        }
    }

    /// [`Self::replace_at`] の、範囲の外も `v` を返す形（辞書の速い道が使う・範囲の確かめを 1 回で済ませる）。
    #[inline]
    pub fn try_replace_at(&mut self, i: usize, v: Value) -> Result<Value, Value> {
        match &mut self.store {
            Store::Val(items) => match items.get_mut(i) {
                Some(slot) => Ok(std::mem::replace(slot, v)),
                None => Err(v),
            },
            Store::F64(items) => match (items.get_mut(i), v) {
                (Some(slot), Value::Float(f)) => Ok(Value::Float(std::mem::replace(slot, f))),
                (_, v) => Err(v),
            },
            Store::I64(items) => match (items.get_mut(i), v) {
                (Some(slot), Value::Int(n)) => Ok(Value::Int(std::mem::replace(slot, n))),
                (_, v) => Err(v),
            },
            Store::Obj(items) => match (items.slice_mut().get_mut(i), v) {
                (Some(slot), Value::Instance(r)) => Ok(Value::Instance(std::mem::replace(slot, r))),
                (_, v) => Err(v),
            },
        }
    }

    /// 要素を写した `Vec`。
    pub fn to_vec(&self) -> Vec<Value> {
        match &self.store {
            Store::Val(v) => v.clone(),
            Store::F64(v) => v.iter().map(|f| Value::Float(*f)).collect(),
            Store::I64(v) => v.iter().map(|n| Value::Int(*n)).collect(),
            Store::Obj(v) => v.iter().cloned().map(Value::Instance).collect(),
        }
    }

    /// 末尾に足す（入らない値なら並びを広げてから）。
    #[inline]
    pub fn push(&mut self, v: Value) {
        if let Err(v) = self.try_push(v) {
            self.widen();
            self.try_push(v).unwrap_or_else(|_| unreachable!("a list of values takes any value"));
        }
    }

    /// 末尾に足す。今の並びに入らない値なら足さずに `v` を返す（速い道が今までの入口へ回す・入口が広げて足す）。
    #[inline]
    pub fn try_push(&mut self, v: Value) -> Result<(), Value> {
        // ⚠ 並びの種類で先に分ける（`replace_at` と同じ理由）
        match &mut self.store {
            Store::Val(items) => items.push(v),
            Store::F64(items) => match v {
                Value::Float(f) => items.push(f),
                v => return Err(v),
            },
            Store::I64(items) => match v {
                Value::Int(n) => items.push(n),
                v => return Err(v),
            },
            Store::Obj(items) => match v {
                Value::Instance(r) => items.push(r),
                v => return Err(v),
            },
        }
        Ok(())
    }

    /// 要素 `i`（範囲の内）を `v` に替え、前の値を返す（入らない値なら並びを広げてから）。
    pub fn set(&mut self, i: usize, v: Value) -> Value {
        self.make_room_for(&v);
        match self.replace_at(i, v) {
            Ok(old) => old,
            Err(_) => unreachable!("make_room_for widened the list"),
        }
    }

    /// 末尾に並べて足す（入らない値があれば並びを広げてから）。
    pub fn extend(&mut self, vals: impl IntoIterator<Item = Value>) {
        for v in vals {
            self.push(v);
        }
    }

    /// 範囲 `range` を `vals` に置き換える（範囲は呼ぶ側が確かめる・入らない値があれば並びを広げてから）。
    pub fn splice(&mut self, range: std::ops::Range<usize>, vals: Vec<Value>) {
        if vals.iter().any(|v| !self.fits(v)) {
            self.widen();
        }
        match &mut self.store {
            Store::Val(items) => {
                items.splice(range, vals);
            }
            Store::F64(items) => items.with_vec(|items| {
                items.splice(range, vals.into_iter().map(|v| match v {
                    Value::Float(f) => f,
                    _ => unreachable!("checked by fits"),
                }));
            }),
            Store::I64(items) => items.with_vec(|items| {
                items.splice(range, vals.into_iter().map(|v| match v {
                    Value::Int(n) => n,
                    _ => unreachable!("checked by fits"),
                }));
            }),
            Store::Obj(items) => items.with_vec(|items| {
                items.splice(range, vals.into_iter().map(|v| match v {
                    Value::Instance(r) => r,
                    _ => unreachable!("checked by fits"),
                }));
            }),
        }
    }

    /// 位置 `i`（範囲の内）の要素を取り除いて返す（残りの順は保つ・辞書の `pop(k)` が使う）。
    pub fn remove(&mut self, i: usize) -> Value {
        match &mut self.store {
            Store::Val(items) => items.remove(i),
            Store::F64(items) => Value::Float(items.remove(i)),
            Store::I64(items) => Value::Int(items.remove(i)),
            Store::Obj(items) => Value::Instance(items.with_vec(|v| v.remove(i))),
        }
    }

    /// 末尾を取り出す。
    #[inline]
    pub fn pop(&mut self) -> Option<Value> {
        match &mut self.store {
            Store::Val(items) => items.pop(),
            Store::F64(items) => items.pop().map(Value::Float),
            Store::I64(items) => items.pop().map(Value::Int),
            Store::Obj(items) => items.pop().map(Value::Instance),
        }
    }

    /// 要素 `i`（範囲の内）が種類どおりの数（`float` なら `float`・偽なら `int`）なら、その数のポインタ。⚠ ポインタは、次に並びに触るまで。
    /// 生成コードがその場で数を読み書きする道（`ops::item_fast::num_item_ptr`）が使う。
    #[inline]
    pub fn num_slot_ptr(&mut self, i: usize, float: bool) -> Option<*mut u64> {
        match &mut self.store {
            Store::Val(items) => match items.get_mut(i)? {
                Value::Int(n) if !float => Some((n as *mut i64).cast()),
                Value::Float(f) if float => Some((f as *mut f64).cast()),
                _ => None,
            },
            Store::F64(items) if float => items.get_mut(i).map(|f| (f as *mut f64).cast()),
            Store::I64(items) if !float => items.get_mut(i).map(|n| (n as *mut i64).cast()),
            _ => None,
        }
    }

    /// 数の並び（`f64` / `i64`）なら、要素の領域の先頭のポインタ（8 バイトの要素が `len()` 個続く）。`Value`・ポインタの並びは `None`。
    /// C の関数へ写さずに渡す道（`ArPtrProtocol`・object_memory_plan.md 2-8 の ⅱ）が使う。書くなら [`Self::num_data_ptr_mut`]。
    #[inline]
    pub fn num_data_ptr(&self) -> Option<*const u64> {
        match &self.store {
            Store::Val(_) | Store::Obj(_) => None,
            Store::F64(items) => Some(items.as_ptr().cast()),
            Store::I64(items) => Some(items.as_ptr().cast()),
        }
    }

    /// [`Self::num_data_ptr`] の、書くためのポインタ。
    #[inline]
    pub fn num_data_ptr_mut(&mut self) -> Option<*mut u64> {
        match &mut self.store {
            Store::Val(_) | Store::Obj(_) => None,
            Store::F64(items) => Some(items.as_mut_ptr().cast()),
            Store::I64(items) => Some(items.as_mut_ptr().cast()),
        }
    }

    /// `Value` の並びなら、その要素の並び（数の並びは `None`）。ポインタで要素を読む速い道（VM の `xs[i]`）が使う。
    #[inline]
    pub fn values(&self) -> Option<&[Value]> {
        match &self.store {
            Store::Val(items) => Some(items),
            _ => None,
        }
    }

    /// ポインタの並びなら、その並びを写さずに共有したもの（要素の参照の数は変えない・この `list` に書くと書く側が並びを写す）。
    /// 生成コードの `for` の入口（`iter_begin_pinned`・3-1 の ⅲ の ④）が使う。⚠ 共有した並びの要素を値として外へ出さないこと
    /// （参照の数が並び 1 つ分しか無い・`obj_run.rs` の頭）。
    #[inline]
    pub fn obj_run(&self) -> Option<ObjShare> {
        match &self.store {
            Store::Obj(items) => Some(items.share()),
            _ => None,
        }
    }

    /// `Value` の並びなら、その要素の並びを書くために（数の並びは `None`）。
    #[inline]
    pub fn values_mut(&mut self) -> Option<&mut [Value]> {
        match &mut self.store {
            Store::Val(items) => Some(items),
            _ => None,
        }
    }
}

#[cfg(test)]
#[path = "list_data/tests.rs"]
mod tests;
