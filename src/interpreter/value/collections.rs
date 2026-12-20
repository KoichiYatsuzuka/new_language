// value/collections.rs — コレクション値型: SliceValue / TupleData / DictData / DictKey。

use super::*;


// ---------------------------------------------------------------------------
// Value storage types
// ---------------------------------------------------------------------------

/// タプル値の内部ストレージ。
/// 内部表現はプライベートであり、公開 API（`get` / `len` / `all_values` など）のみが安定。
/// 内部フィールドは将来自由に変更できる。
///
/// スライス値: `begin:end:step` の内部表現。
/// `tuple[Optional[Index], Optional[Index], Optional[int]]` に相当する。
/// begin/end は `Index` インスタンスまたは `None`、step は `int` または `None`。
#[derive(Debug, Clone)]
pub struct SliceValue {
    pub begin: Option<Value>,
    pub end: Option<Value>,
    pub step: Option<Value>,
}


/// - `values`: 実値の順序付きリスト（実行時は任意の型）
///
/// ⚠ 以前は各要素の型の名前（`Vec<String>`）も持っていたが、読むのはテストだけで、タプルを作るたび・写すたびに要素の数だけ
///   文字列を作っていた（pandas_import_plan.md の 4-1 で外した）。要素の型は値から分かる。
#[derive(Debug)]
#[allow(dead_code)]
pub struct TupleData {
    /// 要素値の順序付きリスト（実行時は任意の型）。
    pub values: Vec<Value>,
}


#[allow(dead_code)]
impl TupleData {
    /// 要素値のリストから新しい `TupleData` を構築する。
    pub fn new(values: Vec<Value>) -> Self {
        Self { values }
    }

    /// タプルの要素数を返す。
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// タプルが空（要素数0）なら `true` を返す。
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// 指定インデックスの要素値を返す。インデックスが範囲外なら `None`。
    pub fn get(&self, index: usize) -> Option<&Value> {
        self.values.get(index)
    }

    /// すべての要素値をスライスとして返す。
    pub fn all_values(&self) -> &[Value] {
        &self.values
    }
}


/// 辞書値の内部ストレージ。キーは自前の表（[`super::dict_table::DictTable`]・挿入順のエントリと開ポインタ法の索引・3-3 の ⅲ）に置く。
///
/// ## なぜハッシュと等値判定を外から渡すのか（B1-c）
///
/// 以前は `IndexMap<DictKey, Value>` で、`DictKey` は `Int` / `Str` / `Bool` / `None` の
/// 4 種しか持たない **`Value` のプリミティブ射影**だった。Rust の `Hash` / `Eq` トレイトが
/// 要求されるので `Value` をそのまま入れられず、変換できないキーは**黙って捨てられていた**。
///
/// ⚠⚠ **`Hash` / `Eq` トレイト経由では、ユーザー定義の `__hash__` / `__eq__` を
/// 呼ぶことが原理的にできない**（トレイトのメソッドはインタプリタ文脈を受け取れない）。
/// ⇒ ハッシュ値を自分で渡し、等値判定は**クロージャ**で渡す（[`Self::get_with`]）ので、そこが `&mut Interpreter` を掴める。
/// （B1-c から 3-3 の ⅱ までは `indexmap` の `raw_entry_v1` を使っていた〔削除済み〕。3-3 の ⅲ で、生成コードが引ける自前の表にした）
///
/// - `key_type`: 有効なキーの型名。型なし辞書は `"Any"`
/// - `item_type`: 有効な値の型名。型なし辞書は `"Any"`
///
/// ## 値の配列（object_memory_plan.md D-5・D-16・2-4 の ③）
///
/// キー（と保存したハッシュ）は `table`、値は挿入順に並べた別の配列 `vals`（[`ListData`]）に置く。`table` の位置 `i` の
/// キーの値は `vals` の位置 `i`。値の配列は `list` と同じく静的な型で決め（`dict[str, float]` は
/// `f64` の配列）、入らない値を書くと `Value` の配列に広げる（`ListData` の頭の説明）。⚠ 値は [`ElemRef`] で読む（数の配列は
/// 作った値）。⚠ `table` と `vals` を別々に書き換えない（位置がずれる）: 足す・取り除く・空にするはこの型のメソッドだけが行う。
#[derive(Debug)]
pub struct DictData {
    /// 有効なキーの型名。型なし辞書は `"Any"`。
    pub key_type: String,
    /// 有効な値の型名。型なし辞書は `"Any"`。
    pub item_type: String,
    /// キーの表（挿入順・object_memory_plan.md 3-3 の ⅲ・`dict_table.rs`）
    table: super::dict_table::DictTable,
    vals: ListData,
}


/// 辞書のキー（[`DictData::iter`] が見せる）。**計算済みのハッシュを一緒に持ち回る**。
///
/// ⚠ ハッシュを保存しておくのが要点。キーにした後で中身が変わっても、
/// 保存済みハッシュと索引は一致したままなので**表の不変条件は壊れない**
/// （構造的に等しいプローブで引けなくなるだけ）。さらに `set` がキーを**複製**するので、
/// 外から書き換えられる経路そのものが無い。
pub(crate) struct HKey<'a> {
    /// 挿入時に計算したハッシュ。
    pub(crate) hash: u64,
    /// キーの値そのもの（表のタグ付きのスロットを写さずに見せる・`&Value` として読む）。⚠ `set` が複製したものなので、外部と共有していない。
    pub(crate) key: ElemRef<'a>,
}


/// [`DictData`] の中の、キーの表（`DictTable`）の位置（バイト・生成コードが読む・3-3 の ⅳ）。
#[allow(dead_code)]
pub(crate) const DICT_TABLE_OFFSET: usize = std::mem::offset_of!(DictData, table);
/// [`DictData`] の中の、値の配列（`ListData`）の位置（バイト）。
#[allow(dead_code)]
pub(crate) const DICT_VALS_OFFSET: usize = std::mem::offset_of!(DictData, vals);

/// 借りたままのキー・添字・包含検査の左辺（speed_plan.md 2-15）。整数と文字列は値のボックスを作らずに渡せる（コンパイル済みコードの
/// `d["name"]` / `xs[i]`）。
#[derive(Debug, Clone, Copy)]
pub(crate) enum KeyRef<'a> {
    Int(i64),
    Str(&'a str),
    Val(&'a Value),
}

impl<'a> KeyRef<'a> {
    /// 値の借用から（整数・文字列は中身を取り出す）。
    #[inline]
    pub(crate) fn of(v: &'a Value) -> Self {
        match v {
            Value::Int(n) => KeyRef::Int(*n),
            Value::Str(s) => KeyRef::Str(s),
            v => KeyRef::Val(v),
        }
    }
}


impl DictData {
    /// 整数・文字列のキーの位置。ほかのキーは `None`（`__eq__` / `__hash__` を呼びうるので、呼ぶ側が汎用の経路で引く）。
    ///
    /// ⚠ 照合は**型厳密**（`Interpreter::values_eq_key` と同じ）: 整数のキーは整数とだけ、文字列は文字列とだけ等しい。ハッシュの
    ///   手がかりが偶然一致した別の種類のキー（`3.0`・`__eq__` を持つインスタンス）と等しいとは言わない。
    /// ⚠ 文字列のキーは展開しない [`Self::find_str`]（speed_plan.md 2-35: 短い文字列を 8 バイトずつ比べる照合をその場に置くと、整数のキーで
    ///   引く呼ぶ側〔`d[k]` のコールバック〕の枠まで大きくなり 1 ns 遅くなった）。`in` は全部を展開する [`Self::find_simple_inline`]。
    #[inline]
    pub(crate) fn find_simple(&self, key: KeyRef<'_>) -> Option<Option<usize>> {
        match key {
            KeyRef::Int(n) => Some(self.find_int(n)),
            KeyRef::Str(s) => Some(self.find_str(s)),
            KeyRef::Val(_) => None,
        }
    }

    /// [`Self::find_simple`] と同じ答えを、文字列のキーも呼ぶ側に展開する形（`k in d`・`contains_fast`）。
    #[inline(always)]
    pub(crate) fn find_simple_inline(&self, key: KeyRef<'_>) -> Option<Option<usize>> {
        match key {
            KeyRef::Int(n) => Some(self.find_int(n)),
            KeyRef::Str(s) => Some(self.find_str_inline(s)),
            KeyRef::Val(_) => None,
        }
    }

    #[inline(always)]
    fn find_int(&self, n: i64) -> Option<usize> {
        self.table.find_int(n)
    }

    #[inline(never)]
    fn find_str(&self, s: &str) -> Option<usize> {
        self.find_str_inline(s)
    }

    #[inline(always)]
    fn find_str_inline(&self, s: &str) -> Option<usize> {
        self.table.find_str(s)
    }

    /// 空の型付き辞書を生成する。
    pub fn new(key_type: String, item_type: String) -> Self {
        Self {
            key_type,
            item_type,
            table: super::dict_table::DictTable::default(),
            vals: ListData::default(),
        }
    }

    /// `src` と同じ型名・同じ値の配列の種類の、空の辞書（写す経路が使う・2-4 の ③）。
    pub fn empty_like(src: &DictData) -> Self {
        Self {
            key_type: src.key_type.clone(),
            item_type: src.item_type.clone(),
            table: super::dict_table::DictTable::with_capacity(src.len()),
            vals: src.vals.empty_like(src.len()),
        }
    }

    /// キー検査の再帰の深さ上限。超えたらエラーにする。
    ///
    /// ⚠ 深く潜りすぎるキーを通すと、この先の `deep_copy_value`（深さ制限なし）で
    /// スタックが溢れる。ここで止めるのが最も浅い防波堤。
    /// ⚠ 元は「循環の疑い」だったが、格納時にディープコピーする規則（L4）が入って
    /// **循環は作れなくなった**。今ここに来るのは素直に深い入れ子だけ。
    const KEY_MAX_DEPTH: u32 = 64;

    /// `key` を辞書のキーとして**使えない理由**を返す。使えるなら `None`。
    ///
    /// ⚠ ここは**仕様上の禁止**だけを見る。「ハッシュできるか」は
    /// [`Interpreter::default_hash`] が全 `Value` に答えるので、型による制限は無い
    /// （B1-c で tuple / list / instance / 関数 / クラス等がすべてキーになった）。
    ///
    /// 禁止しているもの:
    /// - `None` / `Undefined` … 「存在しないことを示す値」はキーにしない（仕様）
    /// - `NaN` … 自分自身と等値にならないので、入れても引けない
    /// - `__eq__` を持つのに `__hash__` を持たないクラスのインスタンス（下記）
    /// - 極端に深い値（⚠ 循環は L4 の格納時複製で作れなくなったので、ここには来ない）
    ///
    /// ⚠ **入れ子も走査する**。`(1, NaN)` をキーにすると、等値にならない要素を含むので
    /// 同じく引けなくなる。黙って引けないキーを作らせない。
    pub fn reject_key(key: &Value) -> Option<String> {
        Self::reject_key_at(key, 0)
    }

    fn reject_key_at(key: &Value, depth: u32) -> Option<String> {
        if depth > Self::KEY_MAX_DEPTH {
            return Some(
                "TypeError: too deeply nested value cannot be used as a dict key"
                    .to_string(),
            );
        }
        let d = depth + 1;
        match key {
            Value::None => Some("TypeError: None cannot be used as a dict key".to_string()),
            Value::Undefined => {
                Some("TypeError: Undefined cannot be used as a dict key".to_string())
            }
            Value::Float(f) if f.is_nan() => {
                Some("TypeError: NaN cannot be used as a dict key".to_string())
            }
            Value::Complex(re, im) if re.is_nan() || im.is_nan() => {
                Some("TypeError: NaN cannot be used as a dict key".to_string())
            }
            // ⚠⚠ `__eq__` を定義していて `__hash__` を定義していないクラスは、
            //    **等値の規則とハッシュの規則が食い違う**。辞書はハッシュで束ねてから
            //    等値で確かめるので、`__eq__` が「等しい」と言う 2 つが別バケットに落ちて
            //    **黙って別のキーとして入る**（実測: len が 2 になり、引くと見つからない）。
            //    Python は `__eq__` を定義したクラスの `__hash__` を `None` にして
            //    unhashable にすることで防いでいる。Arrow は `__eq__` を `==` や
            //    リストの `in` でも使うのでクラス定義自体は禁止せず、**辞書のキーに
            //    した時点で**弾く。
            Value::Instance(rc) => {
                let inst = rc.borrow();
                let has_eq = inst.class().methods.contains_key("__eq__");
                let has_hash = inst.class().methods.contains_key("__hash__");
                if has_eq && !has_hash {
                    return Some(format!(
                        "TypeError: class '{}' defines __eq__ without __hash__, so it cannot be a dict key",
                        inst.class().name
                    ));
                }
                // `__hash__` を持つならユーザーの規則に従うので、中身は覗かない。
                if has_hash {
                    return None;
                }
                (0..inst.field_count())
                    .filter_map(|i| inst.field_value(i))
                    .find_map(|v| Self::reject_key_at(&v, d))
            }
            Value::Tuple(t) => t.all_values().iter().find_map(|v| Self::reject_key_at(v, d)),
            Value::List(rc) => rc.borrow().iter().find_map(|v| Self::reject_key_at(&v, d)),
            Value::Set(rc) => rc.borrow().iter().find_map(|v| Self::reject_key_at(v, d)),
            Value::FrozenSet(items) => items.iter().find_map(|v| Self::reject_key_at(v, d)),
            Value::Dict(rc) => {
                let b = rc.borrow();
                b.all_keys()
                    .iter()
                    .chain(b.all_items().iter())
                    .find_map(|v| Self::reject_key_at(v, d))
            }
            _ => None,
        }
    }

    /// 挿入済みのキーと値を**そのまま**追加する（ハッシュを再計算しない）。
    ///
    /// ⚠ 既存の辞書を複製する経路（`deep_copy_value` / `Value::deep_clone`）専用。
    /// 複製元でキーは既に一意なので突き合わせは不要で、**保存済みハッシュをそのまま使える**。
    /// これが成り立つのは [`Interpreter::default_hash`] が
    /// **インスタンスを構造ハッシュにしている**から（ポインタだと複製で変わってしまう）。
    pub(crate) fn push_prehashed(&mut self, hash: u64, key: Value, value: Value) {
        self.table.push(hash, key);
        self.vals.push(value);
    }

    /// キー・値のペアを挿入順で走査するイテレータ（キーも値も [`ElemRef`]）。
    pub(crate) fn iter(&self) -> impl Iterator<Item = (HKey<'_>, ElemRef<'_>)> {
        (0..self.table.len()).map(|i| HKey { hash: self.table.hash_at(i), key: self.table.key_at(i) }).zip(self.vals.iter())
    }

    /// 値の配列（読むだけ・2-4 の ③）。
    pub(crate) fn value_list(&self) -> &ListData {
        &self.vals
    }

    /// すべてのキーを `Value` リストとして返す（挿入順）。
    pub fn all_keys(&self) -> Vec<Value> {
        (0..self.table.len()).map(|i| self.table.key_at(i).to_value()).collect()
    }

    /// すべての値をクローンしてリストとして返す（挿入順）。
    pub fn all_items(&self) -> Vec<Value> {
        self.vals.to_vec()
    }

    /// すべての `(キー, 値)` を**組**にして返す（挿入順）。
    ///
    /// `d.items()` の素材。タプル化（`TupleData` の型名リストが要る）は呼び出し側で行う
    /// —— 要素のランタイム型名は `Interpreter::type_name` でしか取れないため、
    /// `zip` / `enumerate` と同じく**ディスパッチ側**で組む。
    pub fn all_pairs(&self) -> Vec<(Value, Value)> {
        self.iter().map(|(k, v)| (k.key.clone(), v.to_value())).collect()
    }

    /// エントリ数を返す。
    pub fn len(&self) -> usize {
        self.table.len()
    }

    /// 辞書が空なら `true`。
    pub fn is_empty(&self) -> bool {
        self.table.len() == 0
    }

    /// ハッシュと等値判定を**外から与えて**引く。
    ///
    /// ⚠ 等値判定がクロージャなのがこの設計の要点。呼び出し側が `&mut Interpreter` を
    /// 掴んだクロージャを渡せるので、ユーザー定義の `__eq__` を呼べる。
    /// ⚠ **共有借用**で呼ぶこと（`index_of_with` の警告と同じ理由）。
    pub(crate) fn get_with(
        &self,
        hash: u64,
        mut eq: impl FnMut(&Value) -> Result<bool, String>,
    ) -> Result<Option<Value>, String> {
        // ⚠ クロージャの中で `?` が使えないので、エラーを外に持ち出して後で返す。
        let mut err: Option<String> = None;
        let found = self.table.find_hashed(hash, |k| match eq(k) {
            Ok(b) => b,
            Err(e) => {
                if err.is_none() {
                    err = Some(e);
                }
                false
            }
        });
        if let Some(e) = err {
            return Err(e);
        }
        Ok(found.map(|i| self.vals.value_at(i)))
    }

    /// ハッシュと等値判定を**外から与えて**、一致するエントリの索引を返す。
    ///
    /// ⚠ **共有借用**で呼ぶこと。等値判定（＝ユーザーの `__eq__`）が同じ辞書を
    /// 読み返しても共有借用どうしなら安全だが、可変借用を握っていると `RefCell` が
    /// パニックする。⇒ 書き込みは「引く」と「書く」を分ける（`Interpreter::dict_set`）。
    pub(crate) fn index_of_with(
        &self,
        hash: u64,
        mut eq: impl FnMut(&Value) -> Result<bool, String>,
    ) -> Result<Option<usize>, String> {
        // ⚠ クロージャの中で `?` が使えないので、エラーを外へ持ち出して後で返す。
        let mut err: Option<String> = None;
        let idx = self.table.find_hashed(hash, |k| match eq(k) {
            Ok(b) => b,
            Err(e) => {
                if err.is_none() {
                    err = Some(e);
                }
                false
            }
        });
        match err {
            Some(e) => Err(e),
            None => Ok(idx),
        }
    }

    /// 索引で値を読む（`index_of_with` が見つけた位置）。
    pub(crate) fn value_at(&self, idx: usize) -> Option<ElemRef<'_>> {
        self.vals.get(idx)
    }

    /// 索引で値を差し替える（`index_of_with` が見つけた位置に書く・値の配列に入らなければ広げてから）。範囲の外は何もしない。
    pub(crate) fn set_at(&mut self, idx: usize, value: Value) {
        if idx < self.vals.len() {
            self.vals.set(idx, value);
        }
    }

    /// 索引（範囲の内）の値を `value` に替え、前の値を返す。値の配列に入らなければ替えずに `value` を返す（高速パスが今までの入口へ
    /// 回す・[`ListData::replace_at`]）。範囲の外も `value` を返す。
    #[inline]
    pub(crate) fn replace_at(&mut self, idx: usize, value: Value) -> Result<Value, Value> {
        self.vals.try_replace_at(idx, value)
    }

    /// 索引の値が種類どおりの数（`float` なら `float`・偽なら `int`）で、値の型名（`item_type`）の確かめを通るなら、その数のポインタ
    /// （[`ListData::num_slot_ptr`]・⚠ ポインタは次に辞書に触るまで）。同じ種類の数を書くなら型名の確かめも同じ答えなので、今の値で確かめる。
    #[inline]
    pub(crate) fn num_slot_ptr(&mut self, idx: usize, float: bool) -> Option<*mut u64> {
        let item_type = &self.item_type;
        let p = self.vals.num_slot_ptr(idx, float)?;
        // SAFETY: `num_slot_ptr` は種類どおりの数のポインタを返す（`float` なら f64・偽なら i64）
        // ⚠ 数の値は何も持たないので捨てない（`Value` を捨てる呼び出しが残ると、この高速パスの 1 割を食った）
        let now = std::mem::ManuallyDrop::new(unsafe {
            if float { Value::Float(*(p as *const f64)) } else { Value::Int(*(p as *const i64)) }
        });
        crate::interpreter::Interpreter::value_matches_type(&now, item_type).then_some(p)
    }

    /// 索引のエントリを取り除いて `(キー, 値)` を返す（`d.pop(k)`・python_builtins_plan.md のタスク 3-6）。
    /// ⚠ 残りの挿入順を保つ（CPython の dict と同じ）ので、後ろを詰めて索引を作り直す（O(n)）。
    pub(crate) fn remove_at(&mut self, idx: usize) -> Option<(Value, Value)> {
        if idx >= self.table.len() {
            return None;
        }
        let k = self.table.remove(idx);
        Some((k, self.vals.remove(idx)))
    }

    /// 最後に入れたエントリを取り除いて返す（`d.popitem()`・CPython と同じ LIFO・タスク 3-6）。
    pub(crate) fn pop_last(&mut self) -> Option<(Value, Value)> {
        let k = self.table.pop()?;
        let v = self.vals.pop().expect("dict keys and values have the same length");
        Some((k, v))
    }

    /// 値の配列を種類 `kind` に詰め直す（作る所が、型検査の書いた種類で呼ぶ・2-4 の ③・[`ListData::pack`]）。
    pub(crate) fn pack_values(&mut self, kind: crate::ast::ListElemKind) {
        self.vals.pack(kind);
    }

    /// すべてのエントリを取り除く（`d.clear()`・タスク 3-6・値の配列の種類は保つ）。
    pub(crate) fn clear(&mut self) {
        self.table.clear();
        self.vals = self.vals.empty_like(0);
    }
}


// ---------------------------------------------------------------------------
// set / frozenset の要素（speed_plan.md 2-19）
// ---------------------------------------------------------------------------

/// set / frozenset の要素。配列は挿入順の `Vec` のまま（表示・反復の順は変わらない）。
///
/// 全部が数か文字列なら、初めて引いたときに要素のキーのコピー（[`SetKeys`]: 要素ごとのハッシュ・タグ・中身と、要素が [`SET_INDEX_MIN`] 個を
/// 超えたら開ポインタ法の索引）を作り、`in` / `add` を要素の数に比例させない。ハッシュは set の比べ方（式としての `==`: `1` と `1.0` は同じ
/// 要素）と同じ規則（[`set_hash`]）。生成コードもコピーを読む（object_memory_plan.md 3-3 の ⅴ・`llvm_codegen/dict_inline.rs` の `@_ar_set_find`）。
/// ⚠ `Vec` として書き換える（`DerefMut`: `remove` / `retain` / `clear` …）とコピーを捨てる（次に引くとき作り直す）。コピーを保ったまま
///   足すのは [`SetData::push_new`] だけ。⚠ 以前は 1 万個の set の `in` が 1 万回の比較、`set(xs)` が 2 乗だった。
/// ⚠ コピーの文字列の中身はボックスのポインタをビットのまま写したもの（参照カウントに入らない・`items` が持つ）。`items` を書き換えたら必ず捨てる。
#[derive(Default)]
pub struct SetData {
    items: Vec<Value>,
    /// 要素のキーのコピー（共有借用の間に作るので `UnsafeCell`・作る・捨てる所はこの型のメソッドだけ）
    keys: std::cell::UnsafeCell<SetKeys>,
}

impl std::fmt::Debug for SetData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetData").field("items", &self.items).finish()
    }
}

/// 索引を作る要素の数の下限（これ以下は前から比べる方が速い）。
pub(crate) const SET_INDEX_MIN: usize = 8;

/// [`SetKeys::state`] の値: まだ作っていない・作った（要素が全部数か文字列）・数と文字列でない要素がある（コピーを使わない）。
pub(crate) const SET_KEYS_NONE: u64 = 0;
pub(crate) const SET_KEYS_READY: u64 = 1;
pub(crate) const SET_KEYS_OTHER: u64 = 2;

/// 要素 1 つのキーのコピー（24 バイト）: [`set_hash`]・タグ（`tagged_slot::tag` の `INT` / `FLOAT` / `STR`）・中身（整数・`f64` のビット・ボックスのポインタ）。
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct SetEntry {
    hash: u64,
    tag: u64,
    bits: u64,
}

/// 要素のキーのコピー（生成コードが決まった位置から読む・`value::set_block`）。
///
/// メンバー:
/// - `state`（`u64`）: [`SET_KEYS_NONE`] / [`SET_KEYS_READY`] / [`SET_KEYS_OTHER`]
/// - `entries`（`NumVec<SetEntry>`）: 要素と同じ順序（`READY` のときだけ）
/// - `index`（`NumVec<u32>`）: 開ポインタ法の表（位置 + 1・0 は空き・大きさは 2 のべきで要素の数の 2 倍以上。要素が `SET_INDEX_MIN` 個以下なら空）
#[repr(C)]
pub(crate) struct SetKeys {
    state: u64,
    entries: super::list_data::NumVec<SetEntry>,
    index: super::list_data::NumVec<u32>,
}

impl Default for SetKeys {
    fn default() -> Self {
        SetKeys { state: SET_KEYS_NONE, entries: super::list_data::NumVec::with_capacity(0), index: super::list_data::NumVec::with_capacity(0) }
    }
}

/// [`SetData`] の中のコピーの位置と、コピーの中のスロットの位置（バイト・生成コードが読む）。
#[allow(dead_code)]
pub(crate) const SET_KEYS_OFFSET: usize = std::mem::offset_of!(SetData, keys);
#[allow(dead_code)]
pub(crate) const SET_KEYS_STATE_OFFSET: usize = std::mem::offset_of!(SetKeys, state);
#[allow(dead_code)]
pub(crate) const SET_KEYS_ENTRIES_OFFSET: usize = std::mem::offset_of!(SetKeys, entries);
#[allow(dead_code)]
pub(crate) const SET_KEYS_INDEX_OFFSET: usize = std::mem::offset_of!(SetKeys, index);

impl Clone for SetData {
    fn clone(&self) -> Self {
        SetData::from(self.items.clone())
    }
}

impl std::ops::Deref for SetData {
    type Target = Vec<Value>;
    #[inline]
    fn deref(&self) -> &Vec<Value> {
        &self.items
    }
}

impl std::ops::DerefMut for SetData {
    /// 書き換えうるのでコピーを捨てる。
    #[inline]
    fn deref_mut(&mut self) -> &mut Vec<Value> {
        let k = self.keys.get_mut();
        if k.state != SET_KEYS_NONE {
            *k = SetKeys::default();
        }
        &mut self.items
    }
}

impl From<Vec<Value>> for SetData {
    fn from(items: Vec<Value>) -> Self {
        SetData { items, keys: std::cell::UnsafeCell::new(SetKeys::default()) }
    }
}

impl FromIterator<Value> for SetData {
    fn from_iter<I: IntoIterator<Item = Value>>(iter: I) -> Self {
        SetData::from(iter.into_iter().collect::<Vec<_>>())
    }
}

/// set の比べ方（式としての `==`）と同じ規則のハッシュ。数は `f64` にした大きさ（`n as f64 == f` なら等しい・`-0.0` は `0.0`）、
/// 文字列は中身。ほかの種類は `None`（索引を作らない）。
pub(crate) fn set_hash(v: &Value) -> Option<u64> {
    match v {
        Value::Int(n) => Some(num_hash(*n as f64)),
        Value::Float(f) => Some(num_hash(*f)),
        Value::Str(s) => Some(str_hash(s)),
        _ => None,
    }
}

/// [`set_hash`] の、借りたままの値の版（`KeyRef`）。
pub(crate) fn set_key_hash(k: KeyRef<'_>) -> Option<u64> {
    match k {
        KeyRef::Int(n) => Some(num_hash(n as f64)),
        KeyRef::Str(s) => Some(str_hash(s)),
        KeyRef::Val(v) => set_hash(v),
    }
}

fn num_hash(f: f64) -> u64 {
    let f = if f == 0.0 { 0.0 } else { f };
    mix64(f.to_bits() ^ 0x9e37_79b9_7f4a_7c15)
}

fn str_hash(s: &str) -> u64 {
    // FNV-1a（短い文字列で十分速い）。数のハッシュと混ざらないよう最後に混ぜる
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    mix64(h ^ 0x51_7cc1_b727_220a)
}

fn mix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

/// 要素 `v` のキーのコピー（数か文字列でなければ `None`）。
fn set_entry(v: &Value) -> Option<SetEntry> {
    use super::tagged_slot::tag;
    let hash = set_hash(v)?;
    let (tag, bits) = match v {
        Value::Int(n) => (tag::INT, *n as u64),
        Value::Float(f) => (tag::FLOAT, f.to_bits()),
        Value::Str(t) => (tag::STR, t.identity_ptr() as u64),
        _ => return None,
    };
    Some(SetEntry { hash, tag, bits })
}

impl SetKeys {
    /// `items` から作る。
    fn build(items: &[Value]) -> SetKeys {
        let entries: Option<Vec<SetEntry>> = items.iter().map(set_entry).collect();
        let Some(entries) = entries else {
            return SetKeys { state: SET_KEYS_OTHER, ..SetKeys::default() };
        };
        let mut k = SetKeys { state: SET_KEYS_READY, entries: super::list_data::NumVec::from_vec(entries), index: super::list_data::NumVec::with_capacity(0) };
        if k.entries.len() > SET_INDEX_MIN {
            k.rehash();
        }
        k
    }

    fn rehash(&mut self) {
        let size = (self.entries.len() * 2).next_power_of_two().max(16);
        self.index = super::list_data::NumVec::from_vec(vec![0u32; size]);
        for pos in 0..self.entries.len() {
            self.place(pos);
        }
    }

    fn place(&mut self, pos: usize) {
        let mask = self.index.len() - 1;
        let mut i = self.entries[pos].hash as usize & mask;
        while self.index[i] != 0 {
            i = (i + 1) & mask;
        }
        self.index[i] = pos as u32 + 1;
    }
}

impl SetData {
    /// 要素のキーのコピー（まだなら作る）。
    #[inline]
    fn keys(&self) -> &SetKeys {
        // SAFETY: コピーを書くのは、作っていないときのこの 1 か所と `&mut self` のメソッドだけ。作っている間にコピーを借りている者は
        // いない（作る前は誰もコピーを読まない）。共有中の set は読みの前に作っておく（`prepare_shared_reads`）
        unsafe {
            if (*self.keys.get()).state == SET_KEYS_NONE {
                *self.keys.get() = SetKeys::build(&self.items);
            }
            &*self.keys.get()
        }
    }

    /// 索引（要素が多く、数と文字列だけなら作る）があれば、その写し。
    fn index(&self) -> Option<&SetKeys> {
        // SAFETY: 読むだけ（作るのは `keys`）
        if self.items.len() <= SET_INDEX_MIN && unsafe { (&*self.keys.get()).index.is_empty() } {
            return None;
        }
        Some(self.keys()).filter(|k| k.state == SET_KEYS_READY && !k.index.is_empty())
    }

    /// 生成コードが引けるよう、キーのコピーを作っておく（コールバックの `in` が呼ぶ・object_memory_plan.md 3-3 の ⅴ）。
    #[inline]
    pub(crate) fn ensure_keys(&self) {
        self.keys();
    }

    /// ハッシュが `h` の要素の位置を、索引があれば候補だけ、無ければ全部、順に `eq` に渡し、真になった位置を返す。`h` が `None`
    /// （数・文字列でない鍵）なら全部を見る。
    pub(crate) fn position_by<E>(&self, h: Option<u64>, mut eq: impl FnMut(&Value) -> Result<bool, E>) -> Result<Option<usize>, E> {
        if let (Some(h), Some(ix)) = (h, self.index()) {
            let mask = ix.index.len() - 1;
            let mut i = h as usize & mask;
            loop {
                let slot = ix.index[i];
                if slot == 0 {
                    return Ok(None);
                }
                let pos = slot as usize - 1;
                if ix.entries[pos].hash == h && eq(&self.items[pos])? {
                    return Ok(Some(pos));
                }
                i = (i + 1) & mask;
            }
        }
        for (pos, v) in self.items.iter().enumerate() {
            if eq(v)? {
                return Ok(Some(pos));
            }
        }
        Ok(None)
    }

    /// コピーを今のうちに作っておく（object_memory_plan.md 2-10）。共有中（D-2）の set は複数のスレッドが同時に読むので、読みの途中で
    /// コピーを作ると競合する。フラグを立てるとき（このスレッドだけが持つ）と、共有中の set の書く借用を返すとき（ほかに借りている者は
    /// いない）に呼ぶ。
    pub(crate) fn prepare_shared_reads(&self) {
        self.keys();
    }

    /// 索引を作ってあるか（テストだけ）。
    #[cfg(test)]
    pub(crate) fn has_index(&self) -> bool {
        // SAFETY: 読むだけ
        let k = unsafe { &*self.keys.get() };
        k.state == SET_KEYS_READY && !k.index.is_empty()
    }

    /// 索引を使いうる大きさか（小さい set は鍵のハッシュも計算しない）。
    #[inline]
    pub(crate) fn may_index(&self) -> bool {
        self.items.len() > SET_INDEX_MIN
    }

    /// 索引があれば（要素が多く、数と文字列だけ）、ハッシュが `h` の候補を `eq` で確かめた位置。索引が無ければ `None`（呼ぶ側が
    /// 全部を比べる。`__eq__` を持つ要素もありうる）。
    pub(crate) fn find_indexed<E>(&self, h: u64, eq: impl FnMut(&Value) -> Result<bool, E>) -> Option<Result<Option<usize>, E>> {
        self.index()?;
        Some(self.position_by(Some(h), eq))
    }

    /// 含まれていないと確かめた値を足す（コピーを保つ）。
    pub(crate) fn push_new(&mut self, v: Value) {
        let e = set_entry(&v);
        self.items.push(v);
        let k = self.keys.get_mut();
        match (k.state, e) {
            (SET_KEYS_READY, Some(e)) => {
                k.entries.push(e);
                let n = k.entries.len();
                if n > SET_INDEX_MIN {
                    if k.index.len() < 2 * n {
                        k.rehash();
                    } else {
                        k.place(n - 1);
                    }
                }
            }
            // 数・文字列でない要素が入った
            (SET_KEYS_READY, None) => *k = SetKeys { state: SET_KEYS_OTHER, ..SetKeys::default() },
            _ => {}
        }
    }
}
