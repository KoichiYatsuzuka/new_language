// ops/scalar_binop.rs — 数・文字列・バイト列どうしの二項演算（インタープリターを使わない自由関数）: scalar_binop。
//
// 等値（`==` / `!=` / `===`）と `in` は扱わない（呼び出し側の `Interpreter::apply_binop` が先に決める）。

use {
    std::cmp::Ordering,
    crate::ast::BinOp,
    crate::interpreter::Value,
};

/// 演算の結果。`None` はこの型の組に無い演算（呼び出し側が次の候補へ進むか、型エラーにする）。
type Computed = Option<Result<Value, String>>;

/// 数・文字列・バイト列・`Code` の二項演算。
pub(super) fn scalar_binop(op: &BinOp, l: &Value, r: &Value) -> Computed {
    match (l, r) {
        (Value::Int(a), Value::Int(b)) => int_binop(op, *a, *b),
        (Value::Float(a), Value::Float(b)) => float_binop(op, *a, *b),
        (Value::Int(a), Value::Float(b)) => float_binop(op, *a as f64, *b),
        // 整数の指数は `powi`（`powf` と最後の桁が違うことがある）
        (Value::Float(a), Value::Int(b)) if matches!(op, BinOp::Pow) => Some(Ok(Value::Float(a.powi(*b as i32)))),
        (Value::Float(a), Value::Int(b)) => float_binop(op, *a, *b as f64),
        (Value::UInt(a), Value::UInt(b)) => uint_binop(op, *a, *b),
        (Value::Complex(r1, i1), Value::Complex(r2, i2)) => complex_binop(op, (*r1, *i1), (*r2, *i2)),
        (Value::Complex(re, im), Value::Float(s)) => complex_by_real(op, (*re, *im), *s),
        (Value::Complex(re, im), Value::Int(n)) => complex_by_real(op, (*re, *im), *n as f64),
        (Value::Float(s), Value::Complex(re, im)) => real_by_complex(op, *s, (*re, *im)),
        (Value::Int(n), Value::Complex(re, im)) => real_by_complex(op, *n as f64, (*re, *im)),
        // 文字列どうしの順序比較は辞書順
        (Value::Str(a), Value::Str(b)) => match op {
            BinOp::Add => Some(Ok(Value::Str(super::text::concat2(a, b)))),
            _ => ordered(op, a, b),
        },
        // bytes（タスク 3-1）: 連結・繰り返し・大小（辞書順）
        (Value::Bytes(a), Value::Bytes(b)) => match op {
            BinOp::Add => Some(Ok(Value::Bytes([&a[..], &b[..]].concat().into()))),
            _ => ordered(op, a, b),
        },
        (Value::Str(s), Value::Int(n)) | (Value::Int(n), Value::Str(s)) if matches!(op, BinOp::Mul) => {
            Some(Ok(Value::str(s.repeat((*n).max(0) as usize))))
        }
        (Value::Bytes(b), Value::Int(n)) | (Value::Int(n), Value::Bytes(b)) if matches!(op, BinOp::Mul) => {
            Some(Ok(Value::Bytes(b.repeat((*n).max(0) as usize).into())))
        }
        // `Code + Code` — 行の連結（設計書 §1.2 / タスク 2-10）。
        // ⚠ 新しい `Code` を作る（左辺を壊さない）。`str` / `list` の連結と同じ。
        (Value::Code(a), Value::Code(b)) if matches!(op, BinOp::Add) => {
            Some(Ok(Value::Code(crate::interpreter::value::ShRc::new(crate::meta_expand::code_concat(a, b)))))
        }
        _ => None,
    }
}

/// 大小比較（`<` / `>` / `<=` / `>=`）。ほかの演算子なら `None`。順序が付かない組（NaN）はどれも偽。
fn ordered<T: PartialOrd + ?Sized>(op: &BinOp, a: &T, b: &T) -> Computed {
    let ord = a.partial_cmp(b);
    let yes = match op {
        BinOp::Lt => ord == Some(Ordering::Less),
        BinOp::Gt => ord == Some(Ordering::Greater),
        BinOp::LtEq => matches!(ord, Some(Ordering::Less | Ordering::Equal)),
        BinOp::GtEq => matches!(ord, Some(Ordering::Greater | Ordering::Equal)),
        _ => return None,
    };
    Some(Ok(Value::Bool(yes)))
}

fn zero_division(kind: usize) -> String {
    format!("ZeroDivisionError: {}", super::ZERO_DIV_MESSAGES[kind])
}

/// int どうし。加減乗冪とシフトは 64 bit に入らなければ `OverflowError`（open_bugs.md の #22・以前は折り返した）。
fn int_binop(op: &BinOp, a: i64, b: i64) -> Computed {
    let fits = |r: Option<i64>, kind: usize| r.map(Value::Int).ok_or_else(|| super::int_overflow(kind));
    Some(match op {
        BinOp::Add => fits(a.checked_add(b), 0),
        BinOp::Sub => fits(a.checked_sub(b), 1),
        BinOp::Mul => fits(a.checked_mul(b), 2),
        BinOp::Div | BinOp::FloorDiv | BinOp::Mod if b == 0 => Err(zero_division(match op {
            BinOp::Div => 0,
            BinOp::FloorDiv => 1,
            _ => 2,
        })),
        BinOp::Div => Ok(Value::Float(a as f64 / b as f64)),
        BinOp::FloorDiv => fits(super::py_floor_div(a, b), 5),
        BinOp::Mod => Ok(Value::Int(super::py_mod(a, b))),
        BinOp::Pow if b >= 0 => fits(super::int_pow(a, b), 3),
        BinOp::Pow => Ok(Value::Float((a as f64).powi(b as i32))),
        BinOp::BitAnd => Ok(Value::Int(a & b)),
        BinOp::BitOr => Ok(Value::Int(a | b)),
        BinOp::BitXor => Ok(Value::Int(a ^ b)),
        BinOp::LShift | BinOp::RShift if b < 0 => Err(super::negative_shift()),
        BinOp::LShift => fits(super::int_shl(a, b), 4),
        BinOp::RShift => Ok(Value::Int(super::int_shr(a, b))),
        _ => return ordered(op, &a, &b),
    })
}

/// float どうし（int との混在は、呼び出し側が float へ寄せる・CPython の `CONVERT_TO_DOUBLE`）。
/// `//` と `%` の計算は `ops::py_float_div_mod`（CPython の `_float_div_mod`）。文言も CPython 3.12 に合わせる。
fn float_binop(op: &BinOp, a: f64, b: f64) -> Computed {
    Some(Ok(Value::Float(match op {
        BinOp::Add => a + b,
        BinOp::Sub => a - b,
        BinOp::Mul => a * b,
        // 以前は `inf` / `nan` になった（open_bugs.md の #22・2026-12-23 の決定で CPython に合わせた）
        BinOp::Div if b == 0.0 => return Some(Err(zero_division(5))),
        BinOp::Div => a / b,
        BinOp::FloorDiv if b == 0.0 => return Some(Err(zero_division(3))),
        BinOp::Mod if b == 0.0 => return Some(Err(zero_division(4))),
        BinOp::FloorDiv => super::py_float_div_mod(a, b).0,
        BinOp::Mod => super::py_float_div_mod(a, b).1,
        BinOp::Pow => a.powf(b),
        _ => return ordered(op, &a, &b),
    })))
}

/// uint どうし。⚠ 型検査は `uint` の被演算子を `int` にする（#1）ので、ここへ来るのはフラグを付けられない形だけ。
/// 0 未満・64 ビットを超える結果は黙って折り返さず `OverflowError`（open_bugs.md #62）。
fn uint_binop(op: &BinOp, a: u64, b: u64) -> Computed {
    let fits = |r: Option<u64>, op: &str| r.map(Value::UInt).ok_or_else(|| uint_overflow(op));
    Some(match op {
        BinOp::Add => fits(a.checked_add(b), "+"),
        BinOp::Sub => fits(a.checked_sub(b), "-"),
        BinOp::Mul => fits(a.checked_mul(b), "*"),
        BinOp::Div | BinOp::FloorDiv | BinOp::Mod if b == 0 => Err(zero_division(match op {
            BinOp::Div => 0,
            BinOp::FloorDiv => 1,
            _ => 2,
        })),
        BinOp::Div | BinOp::FloorDiv => Ok(Value::UInt(a / b)),
        BinOp::Mod => Ok(Value::UInt(a % b)),
        BinOp::BitAnd => Ok(Value::UInt(a & b)),
        BinOp::BitOr => Ok(Value::UInt(a | b)),
        BinOp::BitXor => Ok(Value::UInt(a ^ b)),
        BinOp::LShift => match u32::try_from(b) {
            Ok(s) if s < 64 && (a << s) >> s == a => Ok(Value::UInt(a << s)),
            _ if a == 0 => Ok(Value::UInt(0)),
            _ => Err(uint_overflow("<<")),
        },
        BinOp::RShift => Ok(Value::UInt(if b >= 64 { 0 } else { a >> b })),
        _ => return ordered(op, &a, &b),
    })
}

fn complex_zero_division() -> String {
    "ZeroDivisionError: complex division by zero".to_string()
}

/// complex どうし（加減乗除だけ）。
fn complex_binop(op: &BinOp, (r1, i1): (f64, f64), (r2, i2): (f64, f64)) -> Computed {
    let (re, im) = match op {
        BinOp::Add => (r1 + r2, i1 + i2),
        BinOp::Sub => (r1 - r2, i1 - i2),
        BinOp::Mul => (r1 * r2 - i1 * i2, r1 * i2 + i1 * r2),
        BinOp::Div => {
            let denom = r2 * r2 + i2 * i2;
            if denom == 0.0 {
                return Some(Err(complex_zero_division()));
            }
            ((r1 * r2 + i1 * i2) / denom, (i1 * r2 - r1 * i2) / denom)
        }
        _ => return None,
    };
    Some(Ok(Value::Complex(re, im)))
}

/// `complex op 実数`（int は float へ寄せてから渡す）。
fn complex_by_real(op: &BinOp, (re, im): (f64, f64), s: f64) -> Computed {
    let (re, im) = match op {
        BinOp::Add => (re + s, im),
        BinOp::Sub => (re - s, im),
        BinOp::Mul => (re * s, im * s),
        BinOp::Div if s == 0.0 => return Some(Err(complex_zero_division())),
        BinOp::Div => (re / s, im / s),
        _ => return None,
    };
    Some(Ok(Value::Complex(re, im)))
}

/// `実数 op complex`（int は float へ寄せてから渡す）。
fn real_by_complex(op: &BinOp, s: f64, (re, im): (f64, f64)) -> Computed {
    let (re, im) = match op {
        BinOp::Add => (s + re, im),
        // ⚠ 虚部は `0.0 - im`（`-im` ではない）。CPython は実数を `complex(s, 0.0)` にして成分ごとに引くので、
        //   `1.5 - 0j` の虚部は `0.0 - 0.0` = `+0.0`（`-im` だと `-0.0` になり `(1.5-0j)` と出る・タスク 1-5 で実測）。
        BinOp::Sub => (s - re, 0.0 - im),
        BinOp::Mul => (s * re, s * im),
        BinOp::Div => {
            let denom = re * re + im * im;
            if denom == 0.0 {
                return Some(Err(complex_zero_division()));
            }
            (s * re / denom, -s * im / denom)
        }
        _ => return None,
    };
    Some(Ok(Value::Complex(re, im)))
}

/// `uint` どうしの演算の結果が `uint`（0 以上 2^64 未満）に入らない（open_bugs.md #62・黙って折り返さない）。
#[cold]
fn uint_overflow(op: &str) -> String {
    format!("OverflowError: the result of `{op}` does not fit in `uint` (0 to 2^64-1)")
}
