// classes/fast_methods.rs — 番号で呼ぶ組み込みの値のメソッド（speed_plan.md 2-4）。
//
// `xs.append(v)` / `s.split("-")` などの本体は軽いのに、名前の入口（`eval_method_call_full`）は、レシーバの複製・引数の `Vec`・
// レシーバの種類ごとの名前の配列（`str` は 48 個）・途中の `String` を経る。ここは**よく使うメソッドだけ**に番号を付け、
// コンパイル時に決めた番号で、レシーバと引数を借りたまま計算する（組み込み関数の `builtin_fast` と同じ作り）。
//
// - [`Interpreter::method_fast`] は**結果が決まるときだけ** `Some` を返す。エラー・別の種類のレシーバ（同じ名前のメソッドを持つ
//   クラスなど）・珍しい引数は `None` で、呼ぶ側が名前の入口へ進む（エラーの文言は 1 か所に保つ）
// - 名前の入口のアームも同じ部品（`ops/text.rs`・`copy_for_store`）を呼ぶので、結果が割れない
// - ⚠ 番号はコンパイル済みモジュール（`.arc`）の生成コードに焼き込まれる。**並べ替えず、末尾に足すだけ**にすること
//   （`method_numbers_are_stable` が固定している）



use crate::interpreter::ops::text;
use crate::interpreter::{DictData, Interpreter, KeyRef, Value};

/// 番号で呼ぶメソッド。`Other` は番号を持たない名前（名前の入口で呼ぶ）。
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FastMethod {
    Other = 0,
    Append = 1,
    Pop = 2,
    Upper = 3,
    Lower = 4,
    Strip = 5,
    LStrip = 6,
    RStrip = 7,
    Split = 8,
    Join = 9,
    Replace = 10,
    StartsWith = 11,
    EndsWith = 12,
    Find = 13,
    Get = 14,
    Add = 15,
}

impl FastMethod {
    /// 番号を持つもの全部（番号の順）。
    pub(crate) const ALL: [FastMethod; 15] = [
        FastMethod::Append,
        FastMethod::Pop,
        FastMethod::Upper,
        FastMethod::Lower,
        FastMethod::Strip,
        FastMethod::LStrip,
        FastMethod::RStrip,
        FastMethod::Split,
        FastMethod::Join,
        FastMethod::Replace,
        FastMethod::StartsWith,
        FastMethod::EndsWith,
        FastMethod::Find,
        FastMethod::Get,
        FastMethod::Add,
    ];

    /// 名前の番号（無ければ `Other`）。
    pub(crate) fn from_name(name: &str) -> FastMethod {
        FastMethod::ALL.into_iter().find(|m| m.name() == name).unwrap_or(FastMethod::Other)
    }

    /// 名前（`Other` は空）。
    pub(crate) fn name(self) -> &'static str {
        match self {
            FastMethod::Other => "",
            FastMethod::Append => "append",
            FastMethod::Pop => "pop",
            FastMethod::Upper => "upper",
            FastMethod::Lower => "lower",
            FastMethod::Strip => "strip",
            FastMethod::LStrip => "lstrip",
            FastMethod::RStrip => "rstrip",
            FastMethod::Split => "split",
            FastMethod::Join => "join",
            FastMethod::Replace => "replace",
            FastMethod::StartsWith => "startswith",
            FastMethod::EndsWith => "endswith",
            FastMethod::Find => "find",
            FastMethod::Get => "get",
            FastMethod::Add => "add",
        }
    }

    /// 生成コードが渡す番号から（知らない番号は `None`）。
    pub(crate) fn from_code(code: i32) -> Option<FastMethod> {
        FastMethod::ALL.into_iter().find(|m| *m as i32 == code)
    }
}

impl Interpreter {
    /// 組み込みの値 `obj` のメソッド `id` を、評価済みの位置引数で呼ぶ。結果が決まらないとき（エラー・別の種類のレシーバ・珍しい
    /// 引数）は `None` で、引数はそのまま。
    /// ⚠ `append` は引数の値を取り出す（並びには `None` が残る）。持ち手を増やさないので、格納の複製の要否の判定（`copy_for_store`
    ///   の「誰とも共有していない値」）が、値を渡し切る名前の入口と同じになる。
    pub(crate) fn method_fast(&self, id: FastMethod, obj: &Value, args: &mut [Value]) -> Option<Value> {
        match (obj, id, args) {
            (Value::List(items), FastMethod::Append, [slot]) => {
                // ⚠ 格納する値は複製する（L4）。複製は借用の外で行う（`xs.append(xs)` で二重の借用にしない）
                let item = std::mem::replace(slot, Value::None);
                // 配列に入らない値（型の穴）は名前の入口へ（そちらがエラーにする）。引数は元に戻す
                if !items.borrow().fits(&item) {
                    *slot = item;
                    return None;
                }
                let copied = self.copy_for_store(item);
                items.borrow_mut().try_push(copied).ok()?;
                Some(Value::None)
            }
            (_, _, []) => method_fast_borrowed(id, obj, &[]),
            (_, _, [a]) => method_fast_borrowed(id, obj, &[a]),
            (_, _, [a, b]) => method_fast_borrowed(id, obj, &[a, b]),
            _ => None,
        }
    }
}

/// [`Interpreter::method_fast`] のうち、引数を**借りたまま**計算できるもの（`append` 以外の全部・speed_plan.md 2-29）。
/// コンパイル済みのコードはアリーナの値を写さずにここへ渡す（`ar_call_method_fast`）。結果が決まらなければ `None`。
/// ⚠ 本体はここだけ（VM も `method_fast` からここへ来る）。⚠ 呼ばれている間はコンパイル済みのコードの状態を借りている
///   ので、ここから Arrow のコード・`__eq__` などを呼ばないこと（比べるのは数・文字列・真偽値だけ）。
#[inline]
pub(crate) fn method_fast_borrowed(id: FastMethod, obj: &Value, args: &[&Value]) -> Option<Value> {
    match obj {
        Value::Str(s) => str_method_fast(id, s, args),
        Value::List(items) if id == FastMethod::Pop => match args {
            [] => items.borrow_mut().pop(),
            // `xs.pop(i)`（open_bugs.md の #7・2026-12-23）。範囲の外は名前の入口がエラーにする
            [Value::Int(i)] => {
                let mut v = items.borrow_mut();
                let at = v.index_of(*i)?;
                Some(v.remove(at))
            }
            _ => None,
        },
        Value::Dict(d) if id == FastMethod::Get => dict_get_fast(&d.borrow(), args),
        Value::Set(items) if id == FastMethod::Add => set_add_fast(items, args),
        _ => None,
    }
}

/// `d.get(k[, default])`（整数・文字列のキー）。
#[inline(never)]
fn dict_get_fast(d: &DictData, args: &[&Value]) -> Option<Value> {
    let (key, default) = match *args {
        [key] => (key, None),
        [key, default] => (key, Some(default)),
        _ => return None,
    };
    match d.find_simple(KeyRef::of(key))? {
        Some(i) => d.value_at(i).map(|v| v.to_value()),
        None => Some(default.map_or(Value::None, Value::clone)),
    }
}

/// `s.add(v)`（`items` は `set` の中身・`v` は数・文字列・真偽値）を借りたまま足したか（[`method_fast_borrowed`] の `set` の `add` と
/// 同じ経路）。決まらなければ偽（呼ぶ側が名前の呼び出しへ回る）。生成コードが `set` のブロックのポインタで足す実行時の表の `set_add_num_at` / `set_add_text_at` が使う
/// （object_memory_plan.md 3-24 の ⅹⅴ）。
pub(crate) fn set_add_borrowed(items: &crate::interpreter::SetRef, v: &Value) -> bool {
    set_add_fast(items, &[v]).is_some()
}

/// `s.add(v)`（数・文字列・真偽値）。
#[inline(never)]
fn set_add_fast(items: &crate::interpreter::SetRef, args: &[&Value]) -> Option<Value> {
    let [slot] = *args else { return None };
    // 借用のフラグを立てずに読む: 比べるのは数・文字列・真偽値だけで、読んでいる間に誰も書かない（Arrow のコードを呼ばない）。
    // ⚠ 読みの借用（管理用の 8 バイトを 2 回書く）を取ると、コンパイル済みの `s.add(v)` が 19 → 27 ns になった（object_memory_plan.md 2-10）
    // SAFETY: 上のとおり、返した参照を使い終わるまで誰も書くために借りない
    let Ok(set) = (unsafe { items.try_borrow_unguarded() }) else { return None };
    if !crate::interpreter::ops::item_fast::set_any_equal(set, KeyRef::of(slot))? {
        // 借りたまま比べられる値（数・文字列・真偽値）は、複製しても同じ値（索引を保って足す・2-19）
        items.borrow_mut().push_new(slot.clone());
    }
    Some(Value::None)
}

fn str_method_fast(id: FastMethod, s: &str, args: &[&Value]) -> Option<Value> {
    let text = |t: &str| Some(Value::str(t));
    match (id, args) {
        (FastMethod::Upper, []) => Some(Value::Str(text::upper(s))),
        (FastMethod::Lower, []) => Some(Value::Str(text::lower(s))),
        // 空白は CPython と同じ（`text::is_py_space`・名前の経路と同じ・open_bugs.md の #27）
        (FastMethod::Strip, []) => text(text::py_strip(s)),
        (FastMethod::LStrip, []) => text(text::py_lstrip(s)),
        (FastMethod::RStrip, []) => text(text::py_rstrip(s)),
        (FastMethod::Split, []) => Some(text_list(text::py_split_whitespace(s).map(text_value).collect())),
        (FastMethod::Split, [Value::Str(sep)]) if !sep.is_empty() => Some(text_list(text::split_parts(s, sep, text_value))),
        (FastMethod::Join, [Value::List(items)]) => items.borrow().with_slice(|xs| join_texts(s, xs)),
        (FastMethod::Join, [Value::Tuple(t)]) => join_texts(s, t.all_values()),
        (FastMethod::Replace, [Value::Str(old), Value::Str(new)]) => Some(Value::Str(text::replace(s, old, new))),
        (FastMethod::StartsWith, [Value::Str(p)]) => Some(Value::Bool(s.starts_with(&**p))),
        (FastMethod::EndsWith, [Value::Str(p)]) => Some(Value::Bool(s.ends_with(&**p))),
        // 位置は文字の番号（添字・切り出し・`len` と同じ単位）
        (FastMethod::Find, [Value::Str(sub)]) => {
            Some(Value::Int(text::find(s, sub).map_or(-1, |at| s[..at].chars().count() as i64)))
        }
        _ => None,
    }
}

fn text_value(t: &str) -> Value {
    Value::str(t)
}

fn text_list(items: Vec<Value>) -> Value {
    Value::List(crate::interpreter::ListRef::new(items))
}

/// 要素が全部文字列の `sep.join(items)`。ほかの要素があれば `None`（名前の入口が表示の文字列にする）。
fn join_texts(sep: &str, items: &[Value]) -> Option<Value> {
    if !items.iter().all(|v| matches!(v, Value::Str(_))) {
        return None;
    }
    let parts = items.iter().map(|v| match v {
        Value::Str(t) => &**t,
        _ => unreachable!("checked above"),
    });
    Some(Value::Str(text::join(sep, parts)))
}

#[cfg(test)]
#[path = "fast_methods/tests.rs"]
mod tests;
