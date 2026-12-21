// ops/item_fast.rs — 添字の読み書きと `in` の高速パス（speed_plan.md 2-15）。VM の命令とコンパイル済みコードのコールバックが使う。
//
// 入口（`eval_subscript` / `eval_setitem` / `apply_binop_dyn`）は、容器とキーの値を写して（参照カウントを増減して）から種類ごとに
// 分かれる。ここは**借りたまま**、結果が決まる形だけを計算する。
//
// - どれも**結果が決まるときだけ** `Some` を返す。範囲外・無いキー・別の種類のキー・演算子のメソッドを持つ値・CPython のオブジェクトは
//   `None` で、呼ぶ側が今までの入口へ進む（エラーの文言と特別な規則は 1 か所に保つ）
// - 比べ方は入口と同じ: 辞書のキーは型厳密（`values_eq_key`）、`in` の要素は式としての比較（`values_eq_expr`・`1 in [1.0]` は真）


use crate::shared_text::SharedText;
use crate::interpreter::{ClassValue, InstanceData, Interpreter, KeyRef, ListElems, Value};

/// `obj[key]` の値を借りて `f` に渡す。
#[inline]
pub(crate) fn item_fast<R>(obj: &Value, key: KeyRef<'_>, f: impl FnOnce(&Value) -> R) -> Option<R> {
    match (obj, key) {
        (Value::List(items), KeyRef::Int(i)) => {
            let items = items.try_borrow().ok()?;
            let at = items.index_of(i)?;
            items.get(at).map(|v| f(&v))
        }
        (Value::Dict(d), key) => {
            let d = d.try_borrow().ok()?;
            let i = d.find_simple(key)??;
            // `Value` の配列は参照のまま渡す（数の配列は作った値・2-4 の ③）
            match d.value_list().values() {
                Some(vals) => vals.get(i).map(f),
                None => d.value_at(i).map(|v| f(&v)),
            }
        }
        (Value::Tuple(t), KeyRef::Int(i)) => at(t.all_values(), i).map(f),
        _ => None,
    }
}

/// 文字列の `i` 番目（負なら後ろから）の文字の文字列。範囲外なら `None`。
///
/// ASCII の 1 文字は作り置き（CPython と同じ）。⚠ 以前は文字を全部 `Vec<char>` に並べてから取り出していた（文字列の長さに比例する
/// 確保）。`i` までが ASCII なら番号とバイトの位置が同じなので、そこまでを見るだけでよい。
pub(crate) fn char_at(s: &str, i: i64) -> Option<SharedText> {
    let of = Value::char_rc;
    let b = s.as_bytes();
    if i >= 0 {
        let i = usize::try_from(i).ok()?;
        if b.get(..=i).is_some_and(<[u8]>::is_ascii) {
            return Some(of(b[i] as char));
        }
        return s.chars().nth(i).map(of);
    }
    s.chars().rev().nth(usize::try_from(i.unsigned_abs() - 1).ok()?).map(of)
}

/// 位置 `i`（負なら後ろから）の要素。
#[inline]
fn at(items: &[Value], i: i64) -> Option<&Value> {
    let i = if i < 0 { i + items.len() as i64 } else { i };
    usize::try_from(i).ok().and_then(|i| items.get(i))
}

/// スライスの境界（VM のスタックの値・コンパイル済みコードのハンドル）。整数か省略（`None`）でなければ空（今までの入口が `Index` とエラーを扱う）。
#[inline]
pub(crate) fn slice_bound_fast(v: &Value) -> Option<Option<i64>> {
    match v {
        Value::Int(n) => Some(Some(*n)),
        Value::None => Some(None),
        _ => None,
    }
}

/// リスト・文字列・バイト列・タプルの切り出し `obj[begin:end:step]`（speed_plan.md 2-21・`eval_subscript_slice` も使う）。ほかの値・
/// `step` が 0 なら空。
/// ⚠ 以前はスライスの値（`Value::Slice`）を作ってから、位置の配列（`Vec`）を作って 1 つずつ取り出していた。文字列は全部の文字を
///   `Vec<char>` に並べていた（文字列の長さに比例する確保）。
pub(crate) fn slice_fast(obj: &Value, begin: Option<i64>, end: Option<i64>, step: i64) -> Option<Value> {
    use crate::interpreter::eval::{compute_slice_indices, contiguous_slice};
    if step == 0 {
        return None;
    }
    let pick = |len: usize| compute_slice_indices(len as i64, begin, end, step);
    Some(match obj {
        Value::List(items) => Value::List(list_slice_fast(items, begin, end, step)?),
        Value::Str(s) if s.is_ascii() => match step {
            1 => {
                let r = contiguous_slice(s.len(), begin, end);
                match r.len() {
                    1 => Value::Str(char_at(s, r.start as i64)?),
                    _ => Value::str(&s[r]),
                }
            }
            _ => Value::str(pick(s.len()).into_iter().map(|i| s.as_bytes()[i] as char).collect::<String>()),
        },
        Value::Str(s) => {
            let chars: Vec<char> = s.chars().collect();
            Value::str(pick(chars.len()).into_iter().map(|i| chars[i]).collect::<String>())
        }
        Value::Bytes(b) => Value::bytes(match step {
            1 => b[contiguous_slice(b.len(), begin, end)].to_vec(),
            _ => pick(b.len()).into_iter().map(|i| b[i]).collect(),
        }),
        Value::Tuple(t) => {
            let vals = t.all_values();
            Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(match step {
                1 => vals[contiguous_slice(vals.len(), begin, end)].to_vec(),
                _ => pick(vals.len()).into_iter().map(|i| vals[i].clone()).collect(),
            })))
        }
        _ => return None,
    })
}

/// リストの切り出し（[`slice_fast`] のリストのアーム）。結果のボックスをレジスタで返すので、呼ぶ側がスロットへ直接書ける（speed_plan.md 2-33:
/// `Value` で返すと、値を書いた直後に 16 バイトずつ読み直して待つ）。`step` が 0・借りられない（書き込み中）なら `None`。
#[inline]
pub(crate) fn list_slice_fast(items: &crate::interpreter::ListRef, begin: Option<i64>, end: Option<i64>, step: i64) -> Option<crate::interpreter::ListRef> {
    use crate::interpreter::eval::{compute_slice_indices, contiguous_slice};
    if step == 0 {
        return None;
    }
    let items = items.try_borrow().ok()?;
    // 結果の配列の種類は元と同じ（D-16）
    let out = match step {
        1 => items.slice_range(contiguous_slice(items.len(), begin, end)),
        _ => items.select(compute_slice_indices(items.len() as i64, begin, end, step)),
    };
    Some(crate::interpreter::ListRef::from_data(out))
}

/// リスト・辞書の今ある要素を、写す必要のない値（[`Interpreter::is_plain_scalar`]）に差し替え、元の値を返す（捨てるのは呼ぶ側 ＝
/// 借用の外）。無いキー・範囲外・型の合わない値などは何もせず、値を返す。
#[inline]
pub(crate) fn replace_item_fast(obj: &Value, key: KeyRef<'_>, value: Value) -> Result<Value, Value> {
    debug_assert!(Interpreter::is_plain_scalar(&value));
    let stored = match (obj, key) {
        (Value::List(items), KeyRef::Int(i)) => match items.try_borrow_mut() {
            Ok(mut items) => match items.index_of(i) {
                Some(at) => items.replace_at(at, value),
                None => Err(value),
            },
            Err(_) => Err(value),
        },
        (Value::Dict(d), key) => match d.try_borrow_mut() {
            Ok(mut d) => match d.find_simple(key) {
                Some(Some(i)) if Interpreter::value_matches_type(&value, &d.item_type) => d.replace_at(i, value),
                _ => Err(value),
            },
            Err(_) => Err(value),
        },
        _ => Err(value),
    };
    if stored.is_ok() {
        // 数・文字列は写さずに入る（`copy_for_store` と同じ数え方）
        crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Store, &Value::None, true);
    }
    stored
}

/// リスト・辞書の今ある要素が、種類どおりの数（`int` / `float`）なら、その値のポインタ。書けるのは同じ種類の数だけ（辞書の値の型の検査は、
/// 今の値と同じ種類なら通る）。⚠ ポインタは、次に容器に触るまで。
pub(crate) fn num_item_ptr(obj: &Value, key: KeyRef<'_>, float: bool) -> Option<*mut u64> {
    // 格納の入口の数え方は従来の経路と同じ（数は写さない・ポインタを返すときだけ数える）
    // ⚠ 計測の無いビルドでは値を作らない（作った `Value` を捨てる呼び出しが残る）
    #[inline(always)]
    fn record(float: bool) {
        if cfg!(feature = "copy_stats") {
            let v = if float { Value::Float(0.0) } else { Value::Int(0) };
            crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Store, &v, true);
        }
    }
    match (obj, key) {
        (Value::List(items), KeyRef::Int(i)) => {
            let mut items = items.try_borrow_mut().ok()?;
            let at = items.index_of(i)?;
            // 数の配列（2-4 の ②）でも `Value` の配列でも、種類どおりの数のポインタ
            let p = items.num_slot_ptr(at, float)?;
            record(float);
            Some(p)
        }
        (Value::Dict(d), key) => {
            let mut d = d.try_borrow_mut().ok()?;
            let i = d.find_simple(key)??;
            // 値の配列（2-4 の ③）の種類どおりの数のポインタ（今の値で値の型名を確かめる）
            let p = d.num_slot_ptr(i, float)?;
            record(float);
            Some(p)
        }
        _ => None,
    }
}

impl Interpreter {
    /// `obj[key] = value`。行ったら `Ok`、行わなかったら値を返す（呼ぶ側が `eval_setitem` へ渡す）。
    /// ⚠ 格納する値は入口と同じく複製してから（借用の外で）入れる。
    #[inline]
    pub(crate) fn set_item_fast(&self, obj: &Value, key: &Value, value: Value) -> Result<(), Value> {
        // 写す必要のない値（数・文字列）は、そのまま差し替える
        if Self::is_plain_scalar(&value) {
            return replace_item_fast(obj, KeyRef::of(key), value).map(drop);
        }
        match (obj, KeyRef::of(key)) {
            (Value::List(items), KeyRef::Int(i)) => {
                let len = items.try_borrow().map_or(0, |v| v.len());
                let at = if i < 0 { i + len as i64 } else { i };
                if at < 0 || at >= len as i64 {
                    return Err(value);
                }
                let value = self.copy_for_store(value);
                // 配列に入らない値（型の穴）は今までの入口へ（そちらがエラーにする）。前の値は借用の外で捨てる
                let old = items.borrow_mut().replace_at(at as usize, value)?;
                drop(old);
                Ok(())
            }
            (Value::Dict(d), key) => {
                let Ok(dict) = d.try_borrow() else { return Err(value) };
                let Some(Some(i)) = dict.find_simple(key) else { return Err(value) };
                if !Self::value_matches_type(&value, &dict.item_type) {
                    return Err(value);
                }
                drop(dict);
                let value = self.copy_for_store(value);
                d.borrow_mut().set_at(i, value);
                Ok(())
            }
            _ => Err(value),
        }
    }
}

/// enum のメンバーどうしの `==`（`values_eq_at` と同じ規則: 同じ enum なら `value` を比べる）。演算子のメソッドを持つ enum・違う enum・
/// `value` が整数でも文字列でもないものは `None`（今までの入口が比べる）。
pub(crate) fn enum_eq_fast(a: &crate::interpreter::InstRef, b: &crate::interpreter::InstRef) -> Option<bool> {
    // タスクと共有中のインスタンスは、ほかのスレッドが書かないよう読みの数を足して借りる
    if a.is_shared() || b.is_shared() {
        let (x, y) = (a.try_borrow().ok()?, b.try_borrow().ok()?);
        return enum_members_eq(&x, &y);
    }
    // SAFETY: 共有中でないのでこのスレッドだけが触り、[`enum_members_eq`] は利用者のコードを呼ばないので、参照を使い終わるまで
    //   誰も書くために借りない（object_memory_plan.md 4-5: 比べるたびに両方の読みの数を足して引いていた）
    let (x, y) = unsafe { (a.try_borrow_unguarded().ok()?, b.try_borrow_unguarded().ok()?) };
    enum_members_eq(x, y)
}

/// [`enum_eq_fast`] の本体。利用者のコードを呼ばない。
#[inline(always)]
fn enum_members_eq(x: &InstanceData, y: &InstanceData) -> Option<bool> {
    let class = x.class();
    if class.enum_of.is_none() || class.has_operator_method() {
        return None;
    }
    if std::ptr::eq(x, y) {
        return Some(true);
    }
    // メンバーのクラスはスロットが 1 つ（`value`）で、raw レイアウトではない
    if x.class_desc() != y.class_desc() || class.field_count != 1 || x.has_raw_layout() {
        return None;
    }
    if let (Some(a), Some(b)) = (x.slot_int(0), y.slot_int(0)) {
        return Some(a == b);
    }
    let (Some(a), Some(b)) = (x.field_ref(0), y.field_ref(0)) else { return None };
    match (&*a, &*b) {
        (Value::Int(a), Value::Int(b)) => Some(a == b),
        (Value::Str(a), Value::Str(b)) => Some(a == b),
        _ => None,
    }
}

/// `a == b`（`apply_binop_dyn` と同じ答え: 式としての等値 `values_eq_expr`・enum のメンバー）。演算子のメソッドを持つインスタンス・
/// CPython のオブジェクト・中身を比べる値（容器・enum でないインスタンスどうし）は `None`（今までの入口が比べる・speed_plan.md 3-14）。
#[inline]
pub(crate) fn eq_fast(a: &Value, b: &Value) -> Option<bool> {
    Some(match (a, b) {
        (Value::Str(x), Value::Str(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x == y,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Float(y)) | (Value::Float(y), Value::Int(x)) => *x as f64 == *y,
        (Value::Instance(x), Value::Instance(y)) => return enum_eq_fast(x, y),
        (Value::None, Value::None) => true,
        // `x == None`: 演算子のメソッドが無ければ、`None` と等しいのは `None` だけ
        (Value::None, v) | (v, Value::None) => match v {
            Value::Instance(x) if x.try_borrow().ok()?.class().has_operator_method() => return None,
            Value::Instance(_) | Value::List(_) | Value::Dict(_) | Value::Set(_) | Value::Tuple(_) => false,
            v if plain(v) => false,
            _ => return None,
        },
        _ => return None,
    })
}

/// クラスから読む `const` のクラス変数・enum のメンバー（`get_attr_val` の `Value::Class` のアームと同じ値）。特別な名前
/// （`__name__` など）とディスクリプタは `None`。
#[inline(never)]
pub(crate) fn class_member_fast(cls: &ClassValue, name: &str) -> Option<Value> {
    if name.starts_with("__") {
        return None;
    }
    let v = cls.class_vars.get(name)?;
    match v {
        Value::Instance(i) if i.borrow().class().methods.contains_key("__get__") => None,
        v => Some(v.clone()),
    }
}

/// `needle in hay`。
#[inline(never)]
pub(crate) fn contains_fast(hay: &Value, needle: KeyRef<'_>) -> Option<bool> {
    match hay {
        Value::Str(s) => match needle {
            KeyRef::Str(t) => Some(str_contains(s, t)),
            _ => None,
        },
        _ => contains_in_container(hay, needle),
    }
}

/// [`contains_fast`] と同じ答えを、呼ぶ側に展開する形（コンパイル済みのコールバック `ar_cond_binop`・`ar_contains_key` だけが使う）。
/// ⚠ speed_plan.md 2-35: コールバック → `contains_fast` → `any_equal` の 3 段の呼び出しと入口の退避が、`4 in s`（5 個の set）・
///   `"gamma" in d` の半分ほどだった。容器（dict・list・set・タプル）だけを展開し、文字列の部分列は今までどおり [`contains_fast`]
///   （探索をその場に置くと、呼ぶ側の枠が大きくなり、文字列の `in` が 2 ns 遅くなった）。
#[inline(always)]
pub(crate) fn contains_fast_inline(hay: &Value, needle: KeyRef<'_>) -> Option<bool> {
    match hay {
        Value::Str(_) => contains_fast(hay, needle),
        _ => contains_in_container(hay, needle),
    }
}

#[inline(always)]
fn contains_in_container(hay: &Value, needle: KeyRef<'_>) -> Option<bool> {
    match hay {
        Value::Dict(d) => d.try_borrow().ok()?.find_simple_inline(needle).map(|i| i.is_some()),
        Value::List(items) => {
            let items = items.try_borrow().ok()?;
            list_any_equal(&items, needle)
        }
        // 小さい set は前から比べる（索引の経路を通らない・2-19）
        Value::Set(items) => {
            let items = items.try_borrow().ok()?;
            if items.may_index() { set_any_equal(&items, needle) } else { any_equal(&items, needle) }
        }
        Value::FrozenSet(items) if items.may_index() => set_any_equal(items, needle),
        Value::FrozenSet(items) => any_equal(items, needle),
        Value::Tuple(t) => any_equal(t.all_values(), needle),
        _ => None,
    }
}

/// `needle in hay`（文字列の部分列・`str.__contains__`）。
///
/// 短い文字列は、先頭と末尾のバイトで当たりを付けてから間を比べる（speed_plan.md 2-31）。⚠ `str::contains` は、針が 2 バイト以上で
/// 文字列が針より 16 バイトほど長くないと、呼ぶたびに探索器（Two-Way）を作り、`"brown" in "the quick brown fox"` の 6 割がそこだった。
/// 長い文字列は今までどおり `str::contains`（SIMD）。UTF-8 は文字の区切りがバイトから分かるので、バイトで一致すれば文字で一致する。
#[inline]
pub(crate) fn str_contains(hay: &str, needle: &str) -> bool {
    /// これより長い文字列は `str::contains` が速い（比べる回数が `hay.len() × needle.len()` で増えない）
    const SHORT: usize = 64;
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    match n.len() {
        0 => true,
        1 => h.contains(&n[0]),
        m if m > h.len() => false,
        m if h.len() <= SHORT => {
            let (first, last, mid) = (n[0], n[m - 1], &n[1..m - 1]);
            (0..=h.len() - m).any(|i| h[i] == first && h[i + m - 1] == last && h[i + 1..i + m - 1] == *mid)
        }
        _ => hay.contains(needle),
    }
}

/// `items` に、式として `needle` と等しい要素があるか（`Interpreter::contains_eq` と同じ答え）。比べ方が決まらない要素
/// （インスタンス・CPython のオブジェクト・容器など）に当たったら `None`。
/// set に `needle` と等しい要素があるか（[`any_equal`] と同じ答え）。数と文字列だけの大きな set は索引で引く（speed_plan.md 2-19）。
#[inline(never)]
pub(crate) fn set_any_equal(set: &crate::interpreter::SetData, needle: KeyRef<'_>) -> Option<bool> {
    if let Some(h) = set.may_index().then(|| crate::interpreter::value::set_key_hash(needle)).flatten() {
        // 索引のある set の要素は数と文字列だけなので、比べた答えは必ずある
        if let Some(r) = set.find_indexed(h, |v| any_equal(std::slice::from_ref(v), needle).ok_or(())) {
            return r.ok().map(|p| p.is_some());
        }
    }
    any_equal(set, needle)
}

/// `list` に `needle` と等しい要素があるか（[`any_equal`] と同じ答え）。数の配列は `Value` に直さずに数のまま比べる
/// （object_memory_plan.md 4-5）。
#[inline(always)]
fn list_any_equal(items: &crate::interpreter::ListData, needle: KeyRef<'_>) -> Option<bool> {
    match (items.elems(), needle) {
        (ListElems::Val(xs), _) => any_equal(xs, needle),
        (ListElems::I64(ns), KeyRef::Int(n)) => Some(ns.contains(&n)),
        (ListElems::F64(fs), KeyRef::Int(n)) => Some(fs.contains(&(n as f64))),
        (ListElems::I64(ns), KeyRef::Val(Value::Float(x))) => Some(ns.iter().any(|n| *n as f64 == *x)),
        (ListElems::F64(fs), KeyRef::Val(Value::Float(x))) => Some(fs.contains(x)),
        // 数は文字列・真偽値と等しくならない
        (ListElems::I64(_) | ListElems::F64(_), KeyRef::Str(_) | KeyRef::Val(Value::Bool(_))) => Some(false),
        // 残りのキー（`uint`・容器・インスタンスなど）は、`Value` の配列でも今までの入口が比べる
        (ListElems::I64(_) | ListElems::F64(_), KeyRef::Val(_)) => None,
        // インスタンスは `__eq__` を呼びうるので、要素があれば今までの入口が比べる
        (ListElems::Obj(rs), _) if rs.is_empty() => any_equal(&[], needle),
        (ListElems::Obj(_), _) => None,
    }
}

/// ⚠ 整数のキーの走査だけを呼ぶ側に展開する（speed_plan.md 2-35・`4 in s`）。ほかのキーは [`any_equal_other`]。
#[inline(always)]
pub(crate) fn any_equal(items: &[Value], needle: KeyRef<'_>) -> Option<bool> {
    match needle {
        KeyRef::Int(n) => scan(items, |v| match v {
            Value::Int(m) => Some(*m == n),
            Value::Float(f) => Some(n as f64 == *f),
            Value::UInt(u) => Some(n >= 0 && n as u64 == *u),
            v => plain(v).then_some(false),
        }),
        _ => any_equal_other(items, needle),
    }
}

#[inline(never)]
fn any_equal_other(items: &[Value], needle: KeyRef<'_>) -> Option<bool> {
    match needle {
        KeyRef::Int(_) => any_equal(items, needle),
        KeyRef::Str(s) => scan(items, |v| match v {
            Value::Str(t) => Some(text_eq(t, s)),
            v => plain(v).then_some(false),
        }),
        KeyRef::Val(Value::Float(x)) => scan(items, |v| match v {
            Value::Float(f) => Some(f == x),
            Value::Int(n) => Some(*n as f64 == *x),
            Value::UInt(n) => Some(*n as f64 == *x),
            v => plain(v).then_some(false),
        }),
        KeyRef::Val(Value::Bool(x)) => scan(items, |v| match v {
            Value::Bool(b) => Some(b == x),
            v => plain(v).then_some(false),
        }),
        KeyRef::Val(_) => None,
    }
}

#[inline]
fn scan(items: &[Value], eq: impl Fn(&Value) -> Option<bool>) -> Option<bool> {
    for v in items {
        if eq(v)? {
            return Some(true);
        }
    }
    Some(false)
}

/// 文字列の等しさ（`a == b` と同じ答え）。16 バイトまでは C の memcmp を呼ばずに、先頭と末尾の 8 バイト（重なってよい）を比べる
/// （speed_plan.md 2-35: 小さい辞書のキーの照合と `in` の走査で、長さの同じキーごとに C の memcmp の呼び出しが 2〜3 ns かかっていた）。
#[inline(always)]
pub(crate) fn text_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    let n = a.len();
    if n != b.len() {
        return false;
    }
    match n {
        0 => true,
        // 3 バイトまでは先頭・真ん中・末尾で全部の位置を覆う
        1..=3 => a[0] == b[0] && a[n / 2] == b[n / 2] && a[n - 1] == b[n - 1],
        4..=7 => {
            let w = |s: &[u8], i: usize| u32::from_ne_bytes(s[i..i + 4].try_into().expect("4 bytes"));
            w(a, 0) == w(b, 0) && w(a, n - 4) == w(b, n - 4)
        }
        8..=16 => {
            let w = |s: &[u8], i: usize| u64::from_ne_bytes(s[i..i + 8].try_into().expect("8 bytes"));
            w(a, 0) == w(b, 0) && w(a, n - 8) == w(b, n - 8)
        }
        _ => a == b,
    }
}

/// 種類が違えば必ず等しくない値（数・文字列・真偽値・`None`・バイト列）。
#[inline]
fn plain(v: &Value) -> bool {
    matches!(
        v,
        Value::Int(_) | Value::UInt(_) | Value::Float(_) | Value::Str(_) | Value::Bool(_) | Value::None | Value::Bytes(_)
    )
}

#[cfg(test)]
#[path = "item_fast/tests.rs"]
mod tests;
