// eval/builtin_fast.rs — 番号で呼ぶ組み込み（speed_plan.md 2-13）。
//
// 名前で引く入口（`eval_builtin_evaled` / `call_type_by_name_evaled`）は、呼び出しのたびに大域の索引・約 60 個の名前の配列・
// 引数の `Vec` の確保を通る。数の変換や `len` のような 1 回が数十 ns の操作では、そちらのほうが本体より重い。ここは
// **よく使う組み込みだけ**に番号を付け、コンパイル時に決めた番号で、評価済みの引数の配列を借りたまま計算する。
//
// - [`Interpreter::builtin_fast`] は**結果が決まるときだけ** `Some` を返す。エラー・クラスのインスタンス（`__len__` / `__str__` …）・
//   CPython のオブジェクト・珍しい型は `None` で、呼ぶ側が名前の入口へ進む（エラーの文言は 1 か所に保つ）。名前の入口も最初に
//   ここを呼ぶので、高速パスと低速パスで結果が割れることは無い
// - 利用者が同じ名前を束縛していれば番号では呼ばない。大域の束縛は `Scope` が番号ごとのビットで覚え、局所の束縛は
//   コンパイラが見る（コンパイル済みコードは `plain_builtin`・モジュールの最上位の名前も見る）
// - ⚠ 番号はコンパイル済みモジュール（`.arc`）の生成コードに焼き込まれる。**並べ替えず、末尾に足すだけ**にすること
//   （`builtin_numbers_are_stable` が固定している）


use crate::interpreter::{Interpreter, ListData, ListElems, ListRef, Value};
use crate::shared_text::SharedText;

/// 番号で呼ぶ組み込み。`Other` は番号を持たない名前（名前の入口で呼ぶ）。
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FastBuiltin {
    Other = 0,
    Int = 1,
    Float = 2,
    Str = 3,
    Bool = 4,
    Len = 5,
    Abs = 6,
    Min = 7,
    Max = 8,
    Ord = 9,
    Chr = 10,
    /// 引数 1 つの `format(x)`（f-string の `{x}`）。書式つきは名前の入口
    Format = 11,
    Sqrt = 12,
    /// 引数 1 つの `sorted(xs)`（数だけ・文字列だけのリスト・組。speed_plan.md 2-33）。`key=` / `reverse=` は名前の入口
    Sorted = 13,
}

impl FastBuiltin {
    /// 番号を持つもの全部（番号の順）。
    pub(crate) const ALL: [FastBuiltin; 13] = [
        FastBuiltin::Int,
        FastBuiltin::Float,
        FastBuiltin::Str,
        FastBuiltin::Bool,
        FastBuiltin::Len,
        FastBuiltin::Abs,
        FastBuiltin::Min,
        FastBuiltin::Max,
        FastBuiltin::Ord,
        FastBuiltin::Chr,
        FastBuiltin::Format,
        FastBuiltin::Sqrt,
        FastBuiltin::Sorted,
    ];

    /// 名前の番号（無ければ `Other`）。
    pub(crate) fn from_name(name: &str) -> FastBuiltin {
        match name {
            "int" => FastBuiltin::Int,
            "float" => FastBuiltin::Float,
            "str" => FastBuiltin::Str,
            "bool" => FastBuiltin::Bool,
            "len" => FastBuiltin::Len,
            "abs" => FastBuiltin::Abs,
            "min" => FastBuiltin::Min,
            "max" => FastBuiltin::Max,
            "ord" => FastBuiltin::Ord,
            "chr" => FastBuiltin::Chr,
            "format" => FastBuiltin::Format,
            "sqrt" => FastBuiltin::Sqrt,
            "sorted" => FastBuiltin::Sorted,
            _ => FastBuiltin::Other,
        }
    }

    /// 名前（`Other` は空）。
    pub(crate) fn name(self) -> &'static str {
        match self {
            FastBuiltin::Other => "",
            FastBuiltin::Int => "int",
            FastBuiltin::Float => "float",
            FastBuiltin::Str => "str",
            FastBuiltin::Bool => "bool",
            FastBuiltin::Len => "len",
            FastBuiltin::Abs => "abs",
            FastBuiltin::Min => "min",
            FastBuiltin::Max => "max",
            FastBuiltin::Ord => "ord",
            FastBuiltin::Chr => "chr",
            FastBuiltin::Format => "format",
            FastBuiltin::Sqrt => "sqrt",
            FastBuiltin::Sorted => "sorted",
        }
    }

    /// 生成コードが渡す番号から（知らない番号は `None`）。
    pub(crate) fn from_code(code: i32) -> Option<FastBuiltin> {
        FastBuiltin::ALL.into_iter().find(|b| *b as i32 == code)
    }

    /// 型の名前か（呼ぶと変換する。ほかは関数）。
    pub(crate) fn is_type(self) -> bool {
        matches!(self, FastBuiltin::Int | FastBuiltin::Float | FastBuiltin::Str | FastBuiltin::Bool)
    }

    /// 大域の束縛のビット（`Scope::shadowed_builtins`）。
    #[inline(always)]
    pub(crate) fn bit(self) -> u32 {
        1 << self as u32
    }
}

impl Interpreter {
    /// 今の大域に、組み込み `id` と同じ名前の利用者の束縛があるか。
    #[inline(always)]
    pub(crate) fn fast_builtin_is_shadowed(&self, id: FastBuiltin) -> bool {
        self.scopes[0].shadowed_builtins() & id.bit() != 0
    }

    /// 組み込み `id` を、評価済みの位置引数で計算する。結果が決まらないとき（エラー・特殊メソッド・珍しい型）は `None`。
    /// ⚠ 利用者の束縛は見ない（呼ぶ側が [`Self::fast_builtin_is_shadowed`] などで確かめる）。
    pub(crate) fn builtin_fast(&self, id: FastBuiltin, args: &[Value]) -> Option<Value> {
        let x = match args {
            [x] => x,
            [] => return None,
            _ => return fast_min_max(id, args),
        };
        match id {
            FastBuiltin::Int => fast_int(x).map(Value::Int),
            FastBuiltin::Float => fast_float(x).map(Value::Float),
            // 書式の無い `format(x)` は `str(x)` と同じ
            FastBuiltin::Str | FastBuiltin::Format => fast_str(x).map(Value::Str),
            // 真偽の規則は `if x:` と同じ（`eval_truthy`）。`__bool__` と CPython のオブジェクトは低速パス
            FastBuiltin::Bool => match x {
                Value::Instance(_) | Value::PyObject(_) => None,
                x => Some(Value::Bool(self.is_truthy(x))),
            },
            FastBuiltin::Len => fast_len(x).map(Value::Int),
            FastBuiltin::Abs => match x {
                // `abs(i64::MIN)` は 64 bit に入らない: 低速パス（`py_abs`）が `OverflowError`（open_bugs.md の #22）
                Value::Int(n) => n.checked_abs().map(Value::Int),
                Value::Float(f) => Some(Value::Float(f.abs())),
                _ => None,
            },
            FastBuiltin::Ord => fast_ord(x).map(Value::Int),
            FastBuiltin::Chr => match x {
                Value::Int(n) => u32::try_from(*n).ok().and_then(char::from_u32).map(|c| {
                    let mut buf = [0u8; 4];
                    Value::Str(SharedText::from(&*c.encode_utf8(&mut buf)))
                }),
                _ => None,
            },
            // 負の数はエラー（名前の入口）。NaN は NaN
            FastBuiltin::Sqrt => match x {
                Value::Float(f) if f.is_nan() || *f >= 0.0 => Some(Value::Float(f.sqrt())),
                Value::Int(n) if *n >= 0 => Some(Value::Float((*n as f64).sqrt())),
                _ => None,
            },
            // 引数 1 つの `min` / `max` は並びを回す（`key=` などはここに来ない）
            FastBuiltin::Min | FastBuiltin::Max => match x {
                Value::List(items) => fast_min_max_list(id, &items.borrow()),
                _ => None,
            },
            // 混ざった型・NaN・容器・イテレータは名前の入口（`py_sorted`: 比べられない値のエラーもそちら）
            // 並べた `list` は元の配列の種類を保つ（`list[float]` は `f64` の配列・2-4 の ②）
            FastBuiltin::Sorted => match x {
                Value::List(items) => super::py_builtins::sort_plain_list(&items.borrow(), false),
                Value::Tuple(t) => super::py_builtins::sort_plain_copy(t.all_values(), false).map(ListData::from),
                _ => None,
            }
            .map(|out| Value::List(ListRef::from_data(out))),
            FastBuiltin::Other => None,
        }
    }
}

/// `int(x)`。文字列は前後の空白を除いた 10 進の整数。
pub(crate) fn fast_int(x: &Value) -> Option<i64> {
    match x {
        Value::Int(n) => Some(*n),
        // 0 へ向けて丸め、範囲の外は端、NaN は 0（Rust の `as`）
        Value::Float(f) => Some(*f as i64),
        Value::Bool(b) => Some(i64::from(*b)),
        Value::Str(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

/// `float(x)`。
pub(crate) fn fast_float(x: &Value) -> Option<f64> {
    match x {
        Value::Float(f) => Some(*f),
        Value::Int(n) => Some(*n as f64),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Str(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

/// `str(x)`（数・文字列・真偽値・`None`）。結果は `display` と同じ。
pub(crate) fn fast_str(x: &Value) -> Option<SharedText> {
    match x {
        Value::Str(s) => Some(s.clone()),
        Value::Int(n) => Some(int_text(*n)),
        Value::Float(f) => Some(float_text(*f)),
        Value::Bool(b) => Some(SharedText::from(if *b { "True" } else { "False" })),
        Value::None => Some(SharedText::from("None")),
        _ => None,
    }
}

/// `len(x)`。
pub(crate) fn fast_len(x: &Value) -> Option<i64> {
    let n = match x {
        Value::List(items) => items.borrow().len(),
        Value::FrozenList { state, .. } => state.borrow().len,
        // 文字数（ffi_value_exchange_plan.md 7-2。添字・反復と同じ単位。バイト数は `len(s.encode("utf-8"))`）
        Value::Str(s) => s.chars().count(),
        Value::Bytes(b) => b.len(),
        Value::Dict(d) => d.borrow().len(),
        Value::Set(s) => s.borrow().len(),
        Value::FrozenSet(s) => s.len(),
        Value::Tuple(t) => t.len(),
        _ => return None,
    };
    Some(n as i64)
}

/// `ord(s)`（1 文字の文字列）。
pub(crate) fn fast_ord(x: &Value) -> Option<i64> {
    let Value::Str(s) = x else { return None };
    let mut cs = s.chars();
    match (cs.next(), cs.next()) {
        (Some(c), None) => Some(c as i64),
        _ => None,
    }
}

/// `min(xs)` / `max(xs)` の `list`（[`fast_min_max`] と同じ答え）。数の配列は `Value` に直さずに読む（object_memory_plan.md 4-5）。
fn fast_min_max_list(id: FastBuiltin, items: &ListData) -> Option<Value> {
    /// 先頭から順に、後の値が真に小さい（大きい）ときだけ取り替えた値。
    fn best<T: PartialOrd + Copy>(xs: &[T], is_max: bool) -> Option<T> {
        let (first, rest) = xs.split_first()?;
        Some(rest.iter().fold(*first, |best, x| if if is_max { *x > best } else { *x < best } { *x } else { best }))
    }
    let is_max = match id {
        FastBuiltin::Min => false,
        FastBuiltin::Max => true,
        _ => return None,
    };
    match items.elems() {
        ListElems::Val(xs) => fast_min_max(id, xs),
        ListElems::I64(ns) => best(ns, is_max).map(Value::Int),
        ListElems::F64(fs) => best(fs, is_max).map(Value::Float),
        // インスタンスは名前の入口（`__lt__`）
        ListElems::Obj(_) => None,
    }
}

/// `min` / `max` の値の配列が全部 `int` か、全部 `float` のとき。規則は `py_min_max` と同じ: 先頭から順に、後の値が**真に**
/// 小さい（大きい）ときだけ取り替える（NaN は比較が偽なので先に来た値が残る）。
fn fast_min_max(id: FastBuiltin, items: &[Value]) -> Option<Value> {
    let is_max = match id {
        FastBuiltin::Min => false,
        FastBuiltin::Max => true,
        _ => return None,
    };
    let (first, rest) = items.split_first()?;
    match first {
        Value::Int(first) => {
            let mut best = *first;
            for v in rest {
                let Value::Int(n) = v else { return None };
                if if is_max { *n > best } else { *n < best } {
                    best = *n;
                }
            }
            Some(Value::Int(best))
        }
        Value::Float(first) => {
            let mut best = *first;
            for v in rest {
                let Value::Float(f) = v else { return None };
                if if is_max { *f > best } else { *f < best } {
                    best = *f;
                }
            }
            Some(Value::Float(best))
        }
        _ => None,
    }
}

/// 整数の 10 進の文字列（`i64::to_string` と同じ）。
pub(crate) fn int_text(n: i64) -> SharedText {
    SharedText::from(int_digits(n, &mut [0u8; 20]))
}

/// [`int_text`] の文字列を `buf` に書いて返す（連結の途中で文字列を作らない・speed_plan.md 2-2）。
pub(crate) fn int_digits(n: i64, buf: &mut [u8; 20]) -> &str {
    let mut at = buf.len();
    let mut rest = n.unsigned_abs();
    loop {
        at -= 1;
        buf[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if n < 0 {
        at -= 1;
        buf[at] = b'-';
    }
    // SAFETY: 上で書いた ASCII の数字と - だけ。
    unsafe { std::str::from_utf8_unchecked(&buf[at..]) }
}

/// 小数の文字列（`repr` と同じ・[`crate::interpreter::ops::py_float_repr`]）。
pub(crate) fn float_text(f: f64) -> SharedText {
    let mut buf = crate::interpreter::ops::FloatBuf::new();
    SharedText::from(crate::interpreter::ops::write_py_float(f, true, &mut buf))
}

#[cfg(test)]
#[path = "builtin_fast/tests.rs"]
mod tests;
