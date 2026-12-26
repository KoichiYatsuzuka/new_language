// ops/mod.rs — 演算・比較・真偽値・表示サブシステムのモジュール束ね。
//
// `Value` に対する演算・表示・型名取得などの基本操作を実装する。頻繁に呼ばれる共通ユーティリティ群。
// 共有の自由ヘルパー(format_fn_params)を保持し、役割別サブモジュール
// (typecheck/display/operators/equality/hash)を宣言する。

use crate::ast::Param;

/// 関数パラメータリストを `(name: Type, name2)` 形式の文字列に変換する。
/// `self` パラメータは除外する。
fn format_fn_params(params: &[Param]) -> String {
    params
        .iter()
        .filter(|p| p.name != "self")
        .map(|p| {
            if let Some(t) = &p.type_ann {
                format!("{}: {}", p.name, t)
            } else {
                p.name.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// 整数の `//`。CPython と同じく商を**負の無限大の方向へ**丸める。
///
/// ⚠ `div_euclid` ではない。ユークリッド除算は余りを常に非負にするので、割る数が負のとき
///   CPython と食い違う（`-7 // -2` が `4`。CPython は `3`）。ネイティブ codegen の `@_tl_idiv` と同じ式。
/// ⚠ ゼロ除算は呼び出し側で弾くこと（エラーの文言を `apply_binop` の 1 か所に保つため）。
/// 64 bit に入らない `i64::MIN // -1` は `None`（呼び出し側が `OverflowError`・open_bugs.md の #22。以前は折り返した）。
#[inline]
pub(crate) fn py_floor_div(a: i64, b: i64) -> Option<i64> {
    let q = a.checked_div(b)?;
    let r = a.wrapping_rem(b);
    Some(if r != 0 && ((r < 0) != (b < 0)) { q - 1 } else { q })
}

/// 計算できない数の演算の例外と文言。int の演算の結果が 64 bit に入らなかったとき（open_bugs.md の #22）と `float` のべき乗。番号はコンパイル済みコードの
/// `int_overflow` にも焼き込まれるので、**足すときは末尾へ**（並べ替えない）。
/// 8 番は `float` のべき乗のあふれ（[`float_pow`]）で、CPython の `str(e)` と同じ文面（⚠ `e.args` は CPython の 2 つ組でなく文面 1 つ）。
/// 9 番は負の数の小数乗: CPython は複素数を返すが、`float` の型のままでは返せない（利用者の決定 2026-12-26・#68）。
/// 以前は黙って折り返した（`10 ** 30` が `5076944270305263616`）。CPython の int は大きさに上限が無いので、64 bit の Arrow では
/// Python から届く大きな整数（open_bugs.md の #21）と同じく `OverflowError` にする。
pub(crate) const ARITH_ERRORS: [(&str, &str); 10] = [
    ("OverflowError", "the result of `+` does not fit in `int` (64-bit)"),
    ("OverflowError", "the result of `-` does not fit in `int` (64-bit)"),
    ("OverflowError", "the result of `*` does not fit in `int` (64-bit)"),
    ("OverflowError", "the result of `**` does not fit in `int` (64-bit)"),
    ("OverflowError", "the result of `<<` does not fit in `int` (64-bit)"),
    ("OverflowError", "the result of `//` does not fit in `int` (64-bit)"),
    ("OverflowError", "the result of unary `-` does not fit in `int` (64-bit)"),
    ("OverflowError", "the result of abs() does not fit in `int` (64-bit)"),
    ("OverflowError", "(34, 'Result too large')"),
    ("ValueError", "negative number cannot be raised to a fractional power"),
];

/// [`ARITH_ERRORS`] の `kind` 番のエラー。
#[cold]
pub(crate) fn int_overflow(kind: usize) -> String {
    let (class, msg) = ARITH_ERRORS[kind];
    format!("{class}: {msg}")
}

/// 負のシフト量のエラー（CPython と同じ文言）。
#[cold]
pub(crate) fn negative_shift() -> String {
    "ValueError: negative shift count".to_string()
}

/// 整数の `**`（指数は非負）。64 bit に入らなければ `None`。指数が大きくても底が 0 / 1 / -1 なら入る。
#[inline]
pub(crate) fn int_pow(x: i64, e: i64) -> Option<i64> {
    match x {
        0 => Some((e == 0) as i64),
        1 => Some(1),
        -1 => Some(if e % 2 == 0 { 1 } else { -1 }),
        _ => x.checked_pow(u32::try_from(e).ok()?),
    }
}

/// `float` のべき乗（CPython の `float_pow`・`int ** 負の int` と `int ** float` も float へ寄せてから。open_bugs.md の #68）。
/// 有限の数どうしの結果が無限大か `nan` になれば `None`（エラーは [`float_pow_error`]）。
///
/// ⚠ 整数の指数も `powi` でなく `powf`（C の `pow`）: 掛け算の繰り返しの `powi` は最後の桁が CPython と違い（`x ** 3` の約 1/4・`x ** 10` の
///   約 8 割）、`i32` に入らない指数を黙って切り詰めた。2 乗だけは `a * a`（正しく丸めた値で、clang が `pow(x, 2.0)` を変えた形と同じ）。
/// ⚠ 生成コードの `GenCtx::emit_float_pow` と同じ決まり。片方だけ直さないこと。
#[inline]
pub(crate) fn float_pow(a: f64, b: f64) -> Option<f64> {
    let r = if b == 2.0 { a * a } else { a.powf(b) };
    (r.is_finite() || !a.is_finite() || !b.is_finite()).then_some(r)
}

/// [`float_pow`] が `None` のときのエラー: 0 の負の数乗か、負の数の小数乗か、あふれ。小数乗のほかの文面は CPython 3.12 と同じ。
#[cold]
pub(crate) fn float_pow_error(a: f64, b: f64) -> String {
    if a == 0.0 {
        return format!("ZeroDivisionError: {}", ZERO_DIV_MESSAGES[6]);
    }
    int_overflow(if a.powf(b).is_nan() { 9 } else { 8 })
}

/// 整数の `<<`（量は非負）。64 bit に入らなければ（上の桁が落ちるなら）`None`。CPython と同じく値で決める（`0 << 100` は 0）。
#[inline]
pub(crate) fn int_shl(x: i64, s: i64) -> Option<i64> {
    if x == 0 {
        return Some(0);
    }
    if s >= 64 {
        return None;
    }
    let r = x << s;
    (r >> s == x).then_some(r)
}

/// 整数の `>>`（量は非負）。CPython と同じく 64 以上の量は符号だけが残る（以前は量の下位 6 bit を使った）。
#[inline]
pub(crate) fn int_shr(x: i64, s: i64) -> i64 {
    if s >= 64 { x >> 63 } else { x >> s }
}

/// 整数の `%`。CPython と同じく余りは**割る数と同じ符号**になる（`7 % -2` は `-1`）。
///
/// ⚠ `rem_euclid` ではない（常に非負になり、割る数が負のとき CPython と食い違う）。
///   ネイティブ codegen の `@_tl_imod` と同じ式。ゼロ除算は呼び出し側で弾くこと。
#[inline]
pub(crate) fn py_mod(a: i64, b: i64) -> i64 {
    let r = a.wrapping_rem(b);
    if r != 0 && ((r < 0) != (b < 0)) { r + b } else { r }
}

/// float の表示（`str` / `repr` / `print`）。CPython 3.12 の `float_repr`
/// （`PyOS_double_to_string(x, 'r', 0, Py_DTSF_ADD_DOT_0)`）と同じ（python_builtins_plan.md のタスク 1-5）。
///
/// 最短の往復表現の数字列（Rust の `{:e}` が出すものと同じ）を、10 進の小数点の位置 `decpt` で並べ直す:
///   - `decpt <= -4` か `decpt > 16` なら指数表記（`1e+16` / `1e-05`・指数は 2 桁以上・符号つき）
///   - それ以外は小数表記で、整数の値には `.0` を付ける（`100.0` / `0.0001`）
/// ⚠ 以前は指数表記を使わず、`1e20` が `100000000000000000000`（`.0` も無し）、`0.1 % 0.01` が
///   `0.000000000000000003469446951953614` と出ていた。`nan` も `NaN` だった。
pub(crate) fn py_float_repr(f: f64) -> String {
    py_float_fmt(f, true)
}

/// [`py_float_repr`] の本体。`add_dot_0` は整数の値に `.0` を付けるか（float は付ける・complex の成分は付けない）。
pub(crate) fn py_float_fmt(f: f64, add_dot_0: bool) -> String {
    write_py_float(f, add_dot_0, &mut FloatBuf::new()).to_string()
}

/// 小数の文字列を組み立てる領域（[`write_py_float`]）。ASCII だけを書く。
/// 最も長い形は指数表記の `-d.(16 桁)e-308` の 24 バイト、小数表記の `-0.000` ＋ 17 桁の 23 バイト。
pub(crate) struct FloatBuf {
    bytes: [u8; 32],
    len: usize,
}

impl FloatBuf {
    pub(crate) fn new() -> FloatBuf {
        FloatBuf { bytes: [0; 32], len: 0 }
    }

    fn push(&mut self, b: &[u8]) {
        self.bytes[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
    }

    fn push_zeros(&mut self, n: usize) {
        self.bytes[self.len..self.len + n].fill(b'0');
        self.len += n;
    }

    fn as_str(&self) -> &str {
        // SAFETY: 書くのは ASCII のバイト（`push`）と `&str` 全体（`write_str`）だけ。
        unsafe { std::str::from_utf8_unchecked(&self.bytes[..self.len]) }
    }
}

impl std::fmt::Write for FloatBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.push(s.as_bytes());
        Ok(())
    }
}

/// [`py_float_fmt`] の文字列を `out`（空のもの）に書いて返す。
/// ⚠ 以前は途中の `String` を 3 つ作って並べ直していて、`str(float)` の時間の多くが確保だった（speed_plan.md 2-13）。
pub(crate) fn write_py_float(f: f64, add_dot_0: bool, out: &mut FloatBuf) -> &str {
    use std::fmt::Write;
    if f.is_nan() {
        out.push(b"nan");
        return out.as_str();
    }
    if f.is_infinite() {
        out.push(if f > 0.0 { b"inf" } else { b"-inf" });
        return out.as_str();
    }
    let mut sci = FloatBuf::new();
    write!(sci, "{:e}", f.abs()).expect("the buffer holds every f64");
    let (mant, exp) = sci.as_str().split_once('e').expect("LowerExp always writes an exponent");
    let exp: i32 = exp.parse().expect("LowerExp exponent is an integer");
    // 仮数の `.` を除いた数字の並び
    let mut digits = FloatBuf::new();
    for part in mant.split('.') {
        digits.push(part.as_bytes());
    }
    let digits = &digits.bytes[..digits.len];
    let decpt = exp + 1;
    if f.is_sign_negative() {
        out.push(b"-");
    }
    if decpt <= -4 || decpt > 16 {
        out.push(&digits[..1]);
        if digits.len() > 1 {
            out.push(b".");
            out.push(&digits[1..]);
        }
        write!(out, "e{}{:02}", if exp < 0 { '-' } else { '+' }, exp.abs()).expect("the buffer holds every f64");
    } else if decpt <= 0 {
        out.push(b"0.");
        out.push_zeros((-decpt) as usize);
        out.push(digits);
    } else if (decpt as usize) < digits.len() {
        out.push(&digits[..decpt as usize]);
        out.push(b".");
        out.push(&digits[decpt as usize..]);
    } else {
        out.push(digits);
        out.push_zeros(decpt as usize - digits.len());
        if add_dot_0 {
            out.push(b".0");
        }
    }
    out.as_str()
}

/// ゼロ除算の文言（`ZeroDivisionError: ` の後ろ）。`int / int`・`int // int`・`int % int`・`float // float`・`float % float`・
/// `float / float`・0 の負の数乗（[`float_pow`]）の順（⚠ 番号は `.arc` の生成コードに焼き込まれる。末尾に足すだけにすること）。
///
/// インタープリタ（`apply_binop`）と、コンパイル済みコード（コールバック `zero_div` の種類の番号・typed 変種の `ErrSlot`）が
/// 共有する（known_bugs.md #43）。
pub(crate) const ZERO_DIV_MESSAGES: [&str; 7] = [
    "division by zero",
    "integer division by zero",
    "modulo by zero",
    "float floor division by zero",
    "float modulo",
    "float division by zero",
    "0.0 cannot be raised to a negative power",
];

/// float の `//` と `%`（`(商, 余り)`）。CPython 3.12 の `_float_div_mod`（`Objects/floatobject.c`）を写したもの。
///
/// - 余りは `fmod`（Rust の `f64 % f64`）で出す。`a - floor(a/b)*b` は `a/b` の丸めを拾って端でずれる
///   （`0.1 % 0.01` が `0.0`、CPython は `3.469446951953614e-18`・`-1.0 % inf` が `nan`、CPython は `inf`）。
/// - 余りの符号を割る数に合わせる（`7.5 % -2.0` は `-0.5`）。余りが 0 なら割る数の符号つきの 0（`6.0 % -3.0` は `-0.0`）。
/// - 商は整数へ寄せる（`(a - mod) / b` は丸めで整数から少しずれることがある）。商が 0 なら真の商の符号つきの 0。
/// ⚠ ゼロ除算は呼び出し側で弾くこと（CPython の文言 `float floor division by zero` / `float modulo` を `apply_binop` に置く）。
/// ⚠ ネイティブ codegen の `@_tl_fdivmod`（`partial_compiler/llvm_codegen/mod.rs`）と同じ手順。片方だけ直さないこと。
#[inline]
pub(crate) fn py_float_div_mod(a: f64, b: f64) -> (f64, f64) {
    let mut m = a % b;
    let mut div = (a - m) / b;
    if m != 0.0 {
        if (b < 0.0) != (m < 0.0) {
            m += b;
            div -= 1.0;
        }
    } else {
        m = 0.0f64.copysign(b);
    }
    let q = if div != 0.0 {
        let fl = div.floor();
        if div - fl > 0.5 { fl + 1.0 } else { fl }
    } else {
        0.0f64.copysign(a / b)
    };
    (q, m)
}

/// 文字列の `repr`（CPython 3.12 の `unicode_repr`・python_builtins_plan.md のタスク 1-13）。
///
/// - 引用符は `'`。ただし `'` を含み `"` を含まなければ `"`（`"it's"`）
/// - `\` と使った引用符は `\` を前に付ける。`\t` / `\n` / `\r` はその形
/// - 表示できない文字（[`unicode_printable::is_printable`] が偽）は `\xhh` / `\uhhhh` / `\Uhhhhhhhh`
///   （ASCII の制御文字・`\x7f` も同じ）。表示できる非 ASCII の文字はそのまま
///
/// ⚠ 以前は `'` で囲むだけで、`'it's'` / 改行がそのまま / `\` が 1 つのまま、と出ていた（6-1 の作業中に見つけた）。
/// ⚠ `ascii(x)` はこの結果の非 ASCII をさらに変える（`py_ascii`）。
pub(crate) fn py_str_repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if unicode_printable::is_printable(c) => out.push(c),
            c => {
                let cp = c as u32;
                if cp <= 0xFF {
                    out.push_str(&format!("\\x{cp:02x}"));
                } else if cp <= 0xFFFF {
                    out.push_str(&format!("\\u{cp:04x}"));
                } else {
                    out.push_str(&format!("\\U{cp:08x}"));
                }
            }
        }
    }
    out.push(quote);
    out
}

pub(crate) mod text;
pub(crate) mod typecheck;
pub(crate) mod type_test;
mod display;
mod operators;
mod scalar_binop;
mod container_binop;
pub(crate) use operators::OPERATOR_METHODS;
mod equality;
pub(crate) mod hash;
pub(crate) mod key_hash;
pub(crate) mod item_fast;
pub(crate) mod unicode_printable;
pub(crate) mod codecs;
pub(crate) mod format_spec;
