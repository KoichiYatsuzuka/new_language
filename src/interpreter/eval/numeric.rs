// eval/numeric.rs — 数の組み込み（`abs` / `sqrt` / `exp` / `log` / `round` / `divmod` / `pow` …）の本体。

use super::py_builtins::{reject_extra_kw, take_kw};
use crate::interpreter::{Interpreter, Value};

impl Interpreter {
    /// `int(x)` / `float(x)` / `complex(x)`（`to`）の、組み込みの数・文字列でない `x`。変えられるのは、その特殊メソッドを持つクラスの
    /// インスタンスだけ。
    pub(super) fn number_of_instance(&mut self, to: &str, x: &Value) -> Result<Value, String> {
        match to {
            "int" => match self.number_method(x, &["__int__", "__index__"])? {
                Some(v @ Value::Int(_)) => Ok(v),
                Some(other) => Err(format!("TypeError: __int__ returned non-int (type {})", self.type_name(&other))),
                None => Err(format!("TypeError: int() argument must be a string or a number, not '{}'", self.type_name(x))),
            },
            "float" => match self.number_method(x, &["__float__", "__index__"])? {
                Some(v @ Value::Float(_)) => Ok(v),
                Some(Value::Int(n)) if !self.has_method(x, "__float__") => Ok(Value::Float(n as f64)),
                Some(other) => Err(format!("TypeError: __float__ returned non-float (type {})", self.type_name(&other))),
                None => Err(format!("TypeError: float() argument must be a string or a number, not '{}'", self.type_name(x))),
            },
            _ => match self.number_method(x, &["__complex__", "__float__", "__index__"])? {
                Some(v @ Value::Complex(..)) => Ok(v),
                Some(Value::Float(f)) if !self.has_method(x, "__complex__") => Ok(Value::Complex(f, 0.0)),
                Some(Value::Int(n)) if !self.has_method(x, "__complex__") && !self.has_method(x, "__float__") => Ok(Value::Complex(n as f64, 0.0)),
                Some(other) => Err(format!("TypeError: __complex__ returned non-complex (type {})", self.type_name(&other))),
                None => Err(format!("TypeError: complex() argument must be a number, not '{}'", self.type_name(x))),
            },
        }
    }

    /// クラスのインスタンス `x` が、数に変えるメソッド `names`（先のものが勝つ）のどれかを持てば、呼んだ結果（CPython の `float(x)` が
    /// `__float__`、無ければ `__index__` を呼ぶのと同じ）。
    fn number_method(&mut self, x: &Value, names: &[&str]) -> Result<Option<Value>, String> {
        match names.iter().find(|m| self.has_method(x, m)) {
            Some(m) => self.eval_method_call_evaled(x.clone(), m, vec![]).map(Some),
            None => Ok(None),
        }
    }

    /// `x` が、メソッド `name` を持つクラスのインスタンスか。
    fn has_method(&self, x: &Value, name: &str) -> bool {
        matches!(x, Value::Instance(inst) if inst.borrow().class().methods.contains_key(name))
    }

    /// `abs(x)`。int / float / bool・complex は大きさ（`hypot`）・`__abs__` を持つインスタンス。
    pub(crate) fn py_abs(&mut self, args: Vec<Value>) -> Result<Value, String> {
        if let Some(r) = self.builtin_fast(super::FastBuiltin::Abs, &args) {
            return Ok(r);
        }
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: abs() takes exactly one argument ({} given)", a.len()))?;
        match &x {
            // 高速パスに乗らなかった int は `abs(i64::MIN)`（open_bugs.md の #22）
            Value::Int(n) => n.checked_abs().map(Value::Int).ok_or_else(|| crate::interpreter::ops::int_overflow(7)),
            Value::UInt(n) => Ok(Value::UInt(*n)),
            Value::Bool(b) => Ok(Value::Int(*b as i64)),
            Value::Complex(re, im) => Ok(Value::Float(re.hypot(*im))),
            Value::Instance(inst) if inst.borrow().class().methods.contains_key("__abs__") => {
                self.eval_method_call_evaled(x.clone(), "__abs__", vec![])
            }
            other => Err(format!("TypeError: bad operand type for abs(): '{}'", self.type_name(other))),
        }
    }

    /// `sqrt(x)`。int / uint / bool / float を受け、常に float を返す（CPU の平方根命令 = `f64::sqrt`・IEEE 754 で正確に丸める）。
    /// - 負の数は `ValueError: math domain error`（CPython の `math.sqrt` と同じ。Rust の `NaN` で黙って返さない）。
    /// - `NaN` は `NaN`、`+inf` は `+inf`、`-0.0` は `-0.0`（`-0.0 < 0.0` は偽なのでエラーにならない）。
    /// - int は f64 へ丸めてから取る（`i64` / `u64` の範囲は f64 に必ず収まるので溢れない）。
    pub(crate) fn py_sqrt(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: sqrt() takes exactly one argument ({} given)", a.len()))?;
        let f = self.real_arg(&x)?;
        if f < 0.0 {
            return Err("ValueError: math domain error".to_string());
        }
        Ok(Value::Float(f.sqrt()))
    }

    /// `cbrt(x)`。int / uint / bool / float を受け、常に float を返す（`f64::cbrt`）。
    /// 立方根は負の数にも実数で定まるので、`sqrt` と違い定義域のエラーはない（`cbrt(-8)` は `-2.0`・CPython の `math.cbrt` と同じ）。
    /// `NaN` / 無限大 / `-0.0` はそのまま返す。
    pub(crate) fn py_cbrt(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: cbrt() takes exactly one argument ({} given)", a.len()))?;
        Ok(Value::Float(self.real_arg(&x)?.cbrt()))
    }

    /// `exp(x, base=e)` / `log(x, base=e)`（任意の底の指数・対数の**汎用関数**）。
    /// - `exp(x, base)` は `base ** x`、`log(x, base)` は底 `base` の対数。底を省くと自然対数の底 e。
    /// - `x` / `base` は int / uint / bool / float（位置でもキーワードでも渡せる）。戻り値は常に float。
    /// - エラーは CPython の `math` と同じ文言: `ValueError: math domain error`（`log` の `x <= 0`・底が 0 以下）、
    ///   `ZeroDivisionError`（`log` の底が 1）、`OverflowError: math range error`（有限の入力で結果が溢れた）。
    /// - 本体は [`exp_with_base`] / [`log_with_base`]（`exp2` / `exp10` / `log2` / `log10` も同じ関数を通る）。
    pub(crate) fn py_exp_log(
        &mut self,
        name: &str,
        args: Vec<Value>,
        mut kw: Vec<(String, Value)>,
    ) -> Result<Value, String> {
        let n = args.len();
        let mut it = args.into_iter();
        let x = it
            .next()
            .or_else(|| take_kw(&mut kw, "x"))
            .ok_or_else(|| format!("TypeError: {name}() missing required argument 'x' (pos 1)"))?;
        let base = match (it.next(), take_kw(&mut kw, "base")) {
            (Some(_), Some(_)) => return Err(format!("TypeError: {name}() got multiple values for argument 'base'")),
            (a, b) => a.or(b),
        };
        if it.next().is_some() {
            return Err(format!("TypeError: {name}() takes at most 2 arguments ({n} given)"));
        }
        reject_extra_kw(name, &kw)?;
        let x = self.real_arg(&x)?;
        let base = base.map(|b| self.real_arg(&b)).transpose()?;
        let r = if name == "exp" { exp_with_base(x, base)? } else { log_with_base(x, base)? };
        Ok(Value::Float(r))
    }

    /// `exp2(x)` / `exp10(x)` / `log2(x)` / `log10(x)`（底を 2 / 10 に決めた版。汎用関数と同じ本体を通る）。
    pub(crate) fn py_fixed_base_fn(&mut self, name: &str, args: Vec<Value>) -> Result<Value, String> {
        let [x]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: {name}() takes exactly one argument ({} given)", a.len()))?;
        let x = self.real_arg(&x)?;
        let r = match name {
            "exp2" => exp_with_base(x, Some(2.0))?,
            "exp10" => exp_with_base(x, Some(10.0))?,
            "log2" => log_with_base(x, Some(2.0))?,
            "log10" => log_with_base(x, Some(10.0))?,
            other => return Err(format!("NameError: '{other}' is not a fixed-base math function")),
        };
        Ok(Value::Float(r))
    }

    /// 数学関数の引数（int / uint / bool / float）を f64 にする。それ以外は CPython と同じ `TypeError`。
    fn real_arg(&self, v: &Value) -> Result<f64, String> {
        match v {
            Value::Int(n) => Ok(*n as f64),
            Value::UInt(n) => Ok(*n as f64),
            Value::Bool(b) => Ok(*b as i64 as f64),
            Value::Float(f) => Ok(*f),
            other => Err(format!("TypeError: must be real number, not {}", self.type_name(other))),
        }
    }

    /// `round(x, ndigits=None)`。CPython と同じく**偶数への丸め**:
    /// - 桁が無ければ int（float は `round_ties_even`・NaN / 無限大は CPython と同じエラー）
    /// - 桁があれば同じ型。float は**正確な 10 進の値**で丸める（CPython の `_Py_dg_dtoa` の mode 3 と同じ）ので、
    ///   `round(2.675, 2)` は `2.67`（2.675 の実際の値は 2.67499999…）
    /// - `__round__` を持つインスタンスはそれを呼ぶ
    pub(crate) fn py_round(&mut self, args: Vec<Value>, mut kw: Vec<(String, Value)>) -> Result<Value, String> {
        let n = args.len();
        let mut it = args.into_iter();
        let x = it
            .next()
            .or_else(|| take_kw(&mut kw, "number"))
            .ok_or_else(|| "TypeError: round() missing required argument 'number' (pos 1)".to_string())?;
        let nd = match (it.next(), take_kw(&mut kw, "ndigits")) {
            (Some(_), Some(_)) => return Err("TypeError: round() got multiple values for argument 'ndigits'".to_string()),
            (a, b) => a.or(b),
        };
        if it.next().is_some() {
            return Err(format!("TypeError: round() takes at most 2 arguments ({n} given)"));
        }
        reject_extra_kw("round", &kw)?;
        if let Value::Instance(inst) = &x {
            if inst.borrow().class().methods.contains_key("__round__") {
                let mut a = Vec::new();
                if let Some(d) = nd {
                    a.push((None, d, false));
                }
                return self.eval_method_call_evaled(x.clone(), "__round__", a);
            }
        }
        let nd: Option<i64> = match nd {
            None | Some(Value::None) => None,
            Some(Value::Int(i)) => Some(i),
            Some(Value::Bool(b)) => Some(b as i64),
            Some(other) => {
                return Err(format!(
                    "TypeError: '{}' object cannot be interpreted as an integer",
                    self.type_name(&other)
                ))
            }
        };
        match x {
            Value::Int(v) => Ok(Value::Int(match nd {
                Some(d) if d < 0 => round_int_half_even(v, -d),
                _ => v,
            })),
            Value::Bool(b) => Ok(Value::Int(b as i64)),
            Value::Float(f) => match nd {
                None => {
                    if f.is_nan() {
                        Err("ValueError: cannot convert float NaN to integer".to_string())
                    } else if f.is_infinite() {
                        Err("OverflowError: cannot convert float infinity to integer".to_string())
                    } else {
                        Ok(Value::Int(f.round_ties_even() as i64))
                    }
                }
                Some(d) => Ok(Value::Float(round_float_digits(f, d))),
            },
            other => Err(format!("TypeError: type {} doesn't define __round__ method", self.type_name(&other))),
        }
    }

    /// `divmod(a, b)`。int は `(a // b, a % b)`（`ops::py_floor_div` / `py_mod`）、float は CPython の `_float_div_mod`。
    pub(crate) fn py_divmod(&mut self, args: Vec<Value>) -> Result<Value, String> {
        let [a, b]: [Value; 2] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: divmod expected 2 arguments, got {}", a.len()))?;
        let as_int = |v: &Value| match v {
            Value::Int(i) => Some(*i),
            Value::Bool(x) => Some(*x as i64),
            _ => None,
        };
        let as_float = |v: &Value| match v {
            Value::Float(f) => Some(*f),
            Value::Int(i) => Some(*i as f64),
            Value::Bool(x) => Some(*x as i64 as f64),
            _ => None,
        };
        if let (Some(x), Some(y)) = (as_int(&a), as_int(&b)) {
            if y == 0 {
                return Err("ZeroDivisionError: integer division or modulo by zero".to_string());
            }
            let q = crate::interpreter::ops::py_floor_div(x, y).ok_or_else(|| crate::interpreter::ops::int_overflow(5))?;
            let r = crate::interpreter::ops::py_mod(x, y);
            return Ok(self.vm_build_tuple(vec![Value::Int(q), Value::Int(r)]));
        }
        if let (Some(x), Some(y)) = (as_float(&a), as_float(&b)) {
            if y == 0.0 {
                return Err("ZeroDivisionError: float divmod()".to_string());
            }
            let (q, r) = crate::interpreter::ops::py_float_div_mod(x, y);
            return Ok(self.vm_build_tuple(vec![Value::Float(q), Value::Float(r)]));
        }
        if let Value::Instance(inst) = &a {
            if inst.borrow().class().methods.contains_key("__divmod__") {
                return self.eval_method_call_evaled(a.clone(), "__divmod__", vec![(None, b, false)]);
            }
        }
        Err(format!(
            "TypeError: unsupported operand type(s) for divmod(): '{}' and '{}'",
            self.type_name(&a),
            self.type_name(&b)
        ))
    }

    /// `pow(base, exp, mod=None)`。2 引数は `**` と同じ。3 引数は整数の冪剰余（負の指数は逆元・CPython 3.8+）、
    /// 結果の符号は法と同じ（CPython の `%` と同じ）。
    pub(crate) fn py_pow(&mut self, args: Vec<Value>, mut kw: Vec<(String, Value)>) -> Result<Value, String> {
        let n = args.len();
        let mut it = args.into_iter();
        let base = it.next().or_else(|| take_kw(&mut kw, "base"));
        let exp = it.next().or_else(|| take_kw(&mut kw, "exp"));
        let modulus = it.next().or_else(|| take_kw(&mut kw, "mod"));
        if it.next().is_some() {
            return Err(format!("TypeError: pow() takes at most 3 arguments ({n} given)"));
        }
        reject_extra_kw("pow", &kw)?;
        let (Some(base), Some(exp)) = (base, exp) else {
            return Err(format!("TypeError: pow() missing required argument (pos {})", n + 1));
        };
        let modulus = match modulus {
            None | Some(Value::None) => return self.apply_binop_dyn(&crate::ast::BinOp::Pow, base, exp),
            Some(m) => m,
        };
        let as_int = |v: &Value| match v {
            Value::Int(i) => Some(*i),
            Value::Bool(x) => Some(*x as i64),
            _ => None,
        };
        let (Some(b), Some(e), Some(m)) = (as_int(&base), as_int(&exp), as_int(&modulus)) else {
            return Err("TypeError: pow() 3rd argument not allowed unless all arguments are integers".to_string());
        };
        if m == 0 {
            return Err("ValueError: pow() 3rd argument cannot be 0".to_string());
        }
        let am = (m as i128).abs();
        let mut b = (b as i128).rem_euclid(am);
        let mut e = e as i128;
        if e < 0 {
            b = mod_inverse(b, am).ok_or_else(|| "ValueError: base is not invertible for the given modulus".to_string())?;
            e = -e;
        }
        let mut r: i128 = 1 % am;
        while e > 0 {
            if e & 1 == 1 {
                r = r * b % am;
            }
            b = b * b % am;
            e >>= 1;
        }
        if m < 0 && r != 0 {
            r -= am;
        }
        Ok(Value::Int(r as i64))
    }
}

/// `base ** x`（`base` が `None` なら e の `x` 乗）。
/// - 底は正でなければならない（0 以下・NaN は `ValueError: math domain error`）。
/// - 底が e / 2 / 10 のときは専用の命令・関数（`exp` / `exp2`）か `powf` を通す（`exp10(3)` は `1000.0` ちょうど）。
/// - 有限の入力で結果が溢れたら `OverflowError: math range error`（`inf` を黙って返さない）。
///   底や `x` が元から無限大・NaN のときは IEEE 754 の結果をそのまま返す。0 への下溢れは `0.0`（CPython と同じ）。
fn exp_with_base(x: f64, base: Option<f64>) -> Result<f64, String> {
    let r = match base {
        None => x.exp(),
        Some(b) if !(b > 0.0) => return Err("ValueError: math domain error".to_string()),
        Some(b) if b == 2.0 => x.exp2(),
        Some(b) => b.powf(x),
    };
    if r.is_infinite() && x.is_finite() && base.is_none_or(f64::is_finite) {
        return Err("OverflowError: math range error".to_string());
    }
    Ok(r)
}

/// 底 `base` の `x` の対数（`base` が `None` なら自然対数）。
/// - `x <= 0` は `ValueError: math domain error`（NaN は NaN のまま返す）。底が 0 以下・NaN も同じ。
/// - 底が 1 は `ZeroDivisionError: float division by zero`（CPython の `math.log(x, 1)` と同じ）。
/// - 底が 2 / 10 のときは `log2` / `log10` を直接使う（`ln x / ln b` だと `log(1000, 10)` が `2.9999999999999996` になる。
///   CPython の `math.log(x, b)` はそう割るので、ここだけ CPython より正確）。
fn log_with_base(x: f64, base: Option<f64>) -> Result<f64, String> {
    if x <= 0.0 {
        return Err("ValueError: math domain error".to_string());
    }
    Ok(match base {
        None => x.ln(),
        Some(b) if !(b > 0.0) => return Err("ValueError: math domain error".to_string()),
        Some(b) if b == 1.0 => return Err("ZeroDivisionError: float division by zero".to_string()),
        Some(b) if b == 2.0 => x.log2(),
        Some(b) if b == 10.0 => x.log10(),
        Some(b) => x.ln() / b.ln(),
    })
}

/// 整数を `10^k` の倍数へ**偶数への丸め**で寄せる（`round(1250, -2)` は `1200`・CPython と同じ）。
fn round_int_half_even(v: i64, k: i64) -> i64 {
    if k > 18 {
        return 0;
    }
    let p = 10i128.pow(k as u32);
    let a = (v as i128).abs();
    let (q, r) = (a / p, a % p);
    let q = if 2 * r > p || (2 * r == p && q % 2 == 1) { q + 1 } else { q };
    let out = q * p;
    (if v < 0 { -out } else { out }) as i64
}

/// float を小数点以下 `nd` 桁（負なら 10 の `-nd` 乗の位）へ、**正確な 10 進の値**で偶数への丸め（CPython の `double_round`）。
///
/// f64 の値は有限の 10 進の小数で表せる（小数部は最大 1074 桁）ので、まず全桁を出してから文字列の上で丸め、
/// 最後に読み直す（読み直しは正しく丸められる）。
fn round_float_digits(f: f64, nd: i64) -> f64 {
    if !f.is_finite() || f == 0.0 {
        return f;
    }
    // ⚠ 桁が多すぎれば値は変わらない（CPython も同じ）。少なすぎれば 0。
    if nd > 400 {
        return f;
    }
    let s = format!("{:.1100}", f.abs());
    let (int_part, frac_part) = s.split_once('.').unwrap_or((s.as_str(), ""));
    let digits: Vec<u8> = int_part.bytes().chain(frac_part.bytes()).map(|b| b - b'0').collect();
    let point = int_part.len() as i64;
    let keep = point + nd;
    let sign = if f < 0.0 { -1.0 } else { 1.0 };
    if keep < 0 {
        return 0.0 * sign;
    }
    let keep = keep as usize;
    if keep >= digits.len() {
        return f;
    }
    let mut kept: Vec<u8> = digits[..keep].to_vec();
    let first = digits[keep];
    let rest_nonzero = digits[keep + 1..].iter().any(|&d| d != 0);
    let last_odd = kept.last().is_some_and(|d| d % 2 == 1);
    let round_up = first > 5 || (first == 5 && (rest_nonzero || last_odd));
    let mut point = point;
    if round_up {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, 1);
                point += 1;
                break;
            }
            i -= 1;
            if kept[i] == 9 {
                kept[i] = 0;
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    // 小数点の位置へ戻す（`keep` 桁より先は 0）。
    let mut text = String::new();
    let digits_str: String = kept.iter().map(|d| (b'0' + d) as char).collect();
    if point <= 0 {
        text.push_str("0.");
        text.push_str(&"0".repeat((-point) as usize));
        text.push_str(&digits_str);
    } else if (point as usize) >= digits_str.len() {
        text.push_str(&digits_str);
        text.push_str(&"0".repeat(point as usize - digits_str.len()));
    } else {
        text.push_str(&digits_str[..point as usize]);
        text.push('.');
        text.push_str(&digits_str[point as usize..]);
    }
    if text.is_empty() {
        return 0.0 * sign;
    }
    sign * text.parse::<f64>().unwrap_or(0.0)
}

/// `a` の法 `m` での逆元（`pow(a, -e, m)`・拡張ユークリッドの互除法）。互いに素でなければ `None`。
fn mod_inverse(a: i128, m: i128) -> Option<i128> {
    let (mut old_r, mut r) = (a, m);
    let (mut old_s, mut s) = (1i128, 0i128);
    while r != 0 {
        let q = old_r / r;
        (old_r, r) = (r, old_r - q * r);
        (old_s, s) = (s, old_s - q * s);
    }
    (old_r == 1).then(|| old_s.rem_euclid(m))
}
