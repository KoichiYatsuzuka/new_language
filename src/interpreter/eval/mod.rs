// eval/mod.rs — 式評価サブシステムのモジュール束ね。
//
// `Interpreter::eval` が式(`Expr`)を再帰的にツリーウォークして `Value` を返す。
// このファイルは共有の自由ヘルパー関数(スライス計算・パス/enum抽出など)を保持し、
// 役割別サブモジュール(core/calls/native/attrs/subscript)を宣言する。

use super::{Interpreter, Value};

/// ヘルパー: セットに要素を重複なしで追加する。
///
/// ⚠ `Result` を返すのは `values_eq` が循環参照で `RecursionError` を返しうるため（B2-a）。
fn set_insert(set: &mut crate::interpreter::SetData, item: Value, interp: &Interpreter) -> Result<(), String> {
    if !interp.set_contains(set, &item)? {
        set.push_new(item);
    }
    Ok(())
}

/// `mustbe` 用: ガード型文字列から外側の型名（型パラメータを除いた部分）を返す。
/// 例: `"list[int]"` → `"list"`,  `"function[int]->str"` → `"function"`, `"int"` → `"int"`
///
/// ツリーウォーク（`eval`）と VM（`Op::MustBe`）の双方が使うので crate 公開。
pub(crate) fn mustbe_outer_type(guard_type: &str) -> String {
    // `[` または `{` より前の部分を取り出す
    let end = guard_type.find(['[', '{']).unwrap_or(guard_type.len());
    // `->` より前の部分も考慮（function->R の形式）
    let end = end.min(guard_type.find("->").unwrap_or(guard_type.len()));
    guard_type[..end].trim().to_string()
}

// ---------------------------------------------------------------------------
// スライス計算ヘルパー
// ---------------------------------------------------------------------------

/// step=1 スライス代入用: begin 境界を `[0, len]` にクランプして `usize` で返す。
fn normalize_slice_bound_start(begin: Option<i64>, len: i64) -> usize {
    match begin {
        None => 0,
        Some(i) if i < 0 => (i + len).max(0) as usize,
        Some(i) => i.min(len) as usize,
    }
}

/// step=1 スライス代入用: end 境界を `[0, len]` にクランプして `usize` で返す。
fn normalize_slice_bound_stop(end: Option<i64>, len: i64) -> usize {
    match end {
        None => len as usize,
        Some(i) if i < 0 => (i + len).max(0) as usize,
        Some(i) => i.min(len) as usize,
    }
}

/// step=1 のスライスの位置の範囲（Python と同じ切り詰め・空なら長さ 0）。
pub(crate) fn contiguous_slice(len: usize, begin: Option<i64>, end: Option<i64>) -> std::ops::Range<usize> {
    let start = normalize_slice_bound_start(begin, len as i64);
    let stop = normalize_slice_bound_stop(end, len as i64);
    start..stop.max(start)
}

/// Arrow の list・str・bytes・tuple を切り出すときのスライスの境界（省略は `None`）。int・`Index` でなければ CPython と
/// 同じ `TypeError`（pandas_import_plan.md 2-3）。
/// ⚠ スライスは境界に何でも持てる（`slice_from_values`・Python へ `"a":"c"` を渡すため）ので、ここで確かめる。以前は
///   作るときに確かめていた。
fn slice_bound(val: &Option<Value>) -> Result<Option<i64>, String> {
    match val {
        None | Some(Value::None) => Ok(None),
        Some(v) => value_as_index(v).map(Some).ok_or_else(|| {
            "TypeError: slice indices must be integers or None or have an __index__ method".to_string()
        }),
    }
}

/// `Value` を整数インデックスとして解釈する。
/// `Value::Int(n)` または `Index` インスタンス（`.value` フィールドが `int`）を受け入れる。
fn value_as_index(val: &Value) -> Option<i64> {
    match val {
        Value::Int(n) => Some(*n),
        Value::Instance(inst) => {
            let b = inst.borrow();
            if b.class().name == "Index" {
                if let Some(&idx) = b.class().field_index.get("value") {
                    if let Some(Value::Int(n)) = b.field_value(idx) {
                        return Some(n);
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// Python 互換のスライスインデックスリストを返す（`obj[begin:end:step]`）。
pub(crate) fn compute_slice_indices(len: i64, begin: Option<i64>, end: Option<i64>, step: i64) -> Vec<usize> {
    let (start, stop) = if step > 0 {
        let s = match begin {
            None => 0,
            Some(i) if i < 0 => (i + len).max(0),
            Some(i) => i.min(len),
        };
        let e = match end {
            None => len,
            Some(i) if i < 0 => (i + len).max(0),
            Some(i) => i.min(len),
        };
        (s, e)
    } else {
        let s = match begin {
            None => len - 1,
            Some(i) if i < 0 => (i + len).max(-1),
            Some(i) => i.min(len - 1),
        };
        let e = match end {
            None => -(len + 1),
            Some(i) if i < 0 => (i + len).max(-1),
            Some(i) => i.min(len - 1),
        };
        (s, e)
    };

    let mut result = Vec::new();
    let mut i = start;
    loop {
        if step > 0 {
            if i >= stop {
                break;
            }
        } else {
            if i <= stop || i < 0 {
                break;
            }
        }
        if i >= 0 && i < len {
            result.push(i as usize);
        }
        i += step;
    }
    result
}

// ---------------------------------------------------------------------------
// open() / close() ヘルパー
// ---------------------------------------------------------------------------

/// str または `Path` インスタンスからファイルパス文字列を取り出す。
fn extract_path_str(val: &Value) -> Result<String, String> {
    match val {
        Value::Str(s) => Ok(s.to_string()),
        Value::Instance(inst_rc) => {
            let inst = inst_rc.borrow();
            if inst.class().name == "Path" {
                if let Some(&idx) = inst.class().field_index.get("value") {
                    if let Some(Value::Str(s)) = inst.field_value(idx) {
                        return Ok(s.to_string());
                    }
                }
            }
            Err(format!(
                "TypeError: open() 'file_path' must be str or Path, got instance of '{}'",
                inst.class().name
            ))
        }
        other => Err(format!(
            "TypeError: open() 'file_path' must be str or path, got '{}'",
            match other {
                Value::Int(_) => "int",
                Value::Float(_) => "float",
                Value::Bool(_) => "bool",
                Value::None => "NoneType",
                _ => "other",
            }
        )),
    }
}

/// enum `expected_enum` のメンバーの整数値を取り出す。そのメンバーでなければエラー。
/// ⚠ メンバーかどうかは `ClassValue::enum_of` で見る（クラス名では見ない）。
fn extract_enum_int(val: &Value, expected_enum: &str) -> Result<i64, String> {
    if let Value::Instance(inst_rc) = val {
        let inst = inst_rc.borrow();
        if inst.class().enum_of.as_deref() == Some(expected_enum) {
            if let Some(&idx) = inst.class().field_index.get("value") {
                if let Some(Value::Int(n)) = inst.field_value(idx) {
                    return Ok(n);
                }
            }
        }
        return Err(format!(
            "TypeError: expected {expected_enum} instance, got instance of '{}'",
            inst.class().name
        ));
    }
    Err(format!("TypeError: expected {expected_enum} instance"))
}

/// 位置引数とキーワード引数のどちらからでも値を取り出すヘルパー。
fn get_arg<'a>(
    pos: &'a [Value],
    kw: &'a std::collections::HashMap<String, Value>,
    idx: usize,
    name: &str,
) -> Option<&'a Value> {
    kw.get(name).or_else(|| pos.get(idx))
}

mod core;
mod calls;
mod builtins;
// 番号で呼ぶ組み込み（speed_plan.md 2-13）
mod builtin_fast;
pub(crate) use builtin_fast::FastBuiltin;
pub(crate) use builtin_fast::{fast_float, fast_int, fast_len, fast_ord, float_text, int_digits, int_text};
mod py_builtins;
pub(crate) use py_builtins::sort_plain_list;
// 値として使える組み込みの名前（タスク 1-7）。表示（`ops/display.rs`）・型検査の名前の表の突き合わせが使う。
pub(crate) use builtins::is_builtin_function_name;
// `range` の数の配列の規則（VM の `for t in range(..)` が共有する・speed_plan.md 3-8）
pub(crate) use builtins::{range_bounds, range_has};
#[cfg(test)]
pub(crate) use builtins::BUILTIN_VALUE_NAMES;
// ⚠ 評価コアビルド（`native` 無効）では同名スタブへ差し替える（評価コア切り出し #2）。
// **呼び出し側は `#[cfg]` を持たない。**
#[cfg(feature = "native")]
mod native;
#[cfg(not(feature = "native"))]
#[path = "native_stub.rs"]
mod native;
mod attrs;
mod subscript;
