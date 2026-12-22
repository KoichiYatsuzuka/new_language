// eval/sorting.rs — 組み込みの `sorted`（`list.sort` と共有）と、数・文字列だけの並べ替えの高速パス。

use super::py_builtins::{reject_extra_kw, take_kw};
use crate::interpreter::{Interpreter, ListData, ListElems, Value};

impl Interpreter {
    /// 値を**安定に**並べ替える（`sorted` / `list.sort` の唯一の実装・タスク 3-2）。比較は `<` だけ（CPython と同じ）。
    /// `reverse=True` は CPython と同じく「逆にして並べ、また逆にする」ので、等しいものの順は保たれる。
    /// ⚠ 並べ方はボトムアップのマージソート（CPython は timsort）。全順序なら結果は同じ。比べられない値に
    ///   当たったら、その比較の `TypeError` で止まる。比べる値が全部同じ組み込みの型なら [`sort_plain`]。
    pub(crate) fn py_sort_values(&mut self, items: Vec<Value>, key: Option<Value>, reverse: bool) -> Result<Vec<Value>, String> {
        if key.is_none() {
            if let Some(out) = sort_plain_copy(&items, reverse) {
                return Ok(out);
            }
        }
        let mut pairs: Vec<(Value, Value)> = Vec::with_capacity(items.len());
        for item in items {
            let k = self.py_key_of(&key, &item)?;
            pairs.push((k, item));
        }
        if key.is_some() && sort_plain(&mut pairs, |(k, _)| k, reverse) {
            return Ok(pairs.into_iter().map(|(_, v)| v).collect());
        }
        if reverse {
            pairs.reverse();
        }
        let n = pairs.len();
        let mut width = 1;
        while width < n {
            let mut dst: Vec<(Value, Value)> = Vec::with_capacity(n);
            let mut lo = 0;
            while lo < n {
                let mid = (lo + width).min(n);
                let hi = (lo + 2 * width).min(n);
                let (mut a, mut b) = (lo, mid);
                while a < mid && b < hi {
                    // 右が左より**真に小さい**ときだけ右を先に出す（安定）。
                    if self.py_less(crate::ast::BinOp::Lt, &pairs[b].0, &pairs[a].0)? {
                        dst.push(pairs[b].clone());
                        b += 1;
                    } else {
                        dst.push(pairs[a].clone());
                        a += 1;
                    }
                }
                dst.extend_from_slice(&pairs[a..mid]);
                dst.extend_from_slice(&pairs[b..hi]);
                lo = hi;
            }
            pairs = dst;
            width *= 2;
        }
        if reverse {
            pairs.reverse();
        }
        Ok(pairs.into_iter().map(|(_, v)| v).collect())
    }

    /// `sorted(it, key=None, reverse=False)`。
    pub(crate) fn py_sorted(&mut self, args: Vec<Value>, mut kw: Vec<(String, Value)>) -> Result<Value, String> {
        let [it]: [Value; 1] = args
            .try_into()
            .map_err(|a: Vec<Value>| format!("TypeError: sorted expected 1 argument, got {}", a.len()))?;
        let key = take_kw(&mut kw, "key").filter(|k| !matches!(k, Value::None));
        let reverse = match take_kw(&mut kw, "reverse") {
            Some(r) => self.eval_truthy(&r)?,
            None => false,
        };
        reject_extra_kw("sorted", &kw)?;
        // 数だけ・文字列だけの列は、配列を写さずに鍵だけを並べる（`builtin_fast` の `sorted` と同じ）
        if key.is_none() {
            let fast = match &it {
                Value::List(l) => sort_plain_list(&l.borrow(), reverse),
                Value::Tuple(t) => sort_plain_copy(t.all_values(), reverse).map(ListData::from),
                _ => None,
            };
            if let Some(out) = fast {
                return Ok(Value::List(crate::interpreter::ListRef::from_data(out)));
            }
        }
        // 並べた `list` は元の配列の種類を保つ（2-4 の ②）
        let kind = list_kind(&it);
        // 組み込みの列は、要素の配列をそのまま写す（イテレータで 1 つずつ取り出さない）
        let items = match it {
            Value::List(l) => l.borrow().to_vec(),
            Value::Tuple(t) => t.all_values().to_vec(),
            it => self.drain_iterable(it)?,
        };
        let out = self.py_sort_values(items, key, reverse)?;
        Ok(Value::List(packed_list(out, kind)))
    }
}

// ---------------------------------------------------------------------------
// 並べ替えの高速パス（speed_plan.md 2-15）
// ---------------------------------------------------------------------------

/// `vals` を配列の種類 `kind` に詰めた `list`（元の `list` の種類を保つ結果・object_memory_plan.md 2-4 の ②）。
///
/// 例: `packed_list(vec![Value::Float(1.0)], ListElemKind::F64)`
pub(crate) fn packed_list(vals: Vec<Value>, kind: crate::ast::ListElemKind) -> crate::interpreter::ListRef {
    crate::interpreter::ListRef::from_data(crate::interpreter::ListData::packed(vals, kind))
}

/// `v` が `list` ならその配列の種類（ほかは `Val`）。
fn list_kind(v: &Value) -> crate::ast::ListElemKind {
    match v {
        Value::List(l) => l.borrow().kind(),
        _ => crate::ast::ListElemKind::Val,
    }
}

/// `list` を並べた、同じ種類の配列の新しい `list`（[`sort_plain_copy`] と同じ対象・同じ順）。数の配列は数のまま写して並べる
/// （object_memory_plan.md 4-5: 全部の要素を `Value` に直してから鍵を取り出し、結果をまた数の配列へ詰めていた）。
///
/// 例: `sort_plain_list(&xs.borrow(), false)`
pub(crate) fn sort_plain_list(items: &ListData, reverse: bool) -> Option<ListData> {
    match items.elems() {
        ListElems::Val(xs) => sort_plain_copy(xs, reverse).map(ListData::from),
        ListElems::I64(ns) => {
            let mut ns = ns.to_vec();
            sort_ints(&mut ns, reverse);
            Some(ns.into())
        }
        ListElems::F64(fs) if fs.iter().any(|f| f.is_nan()) => None,
        ListElems::F64(fs) => {
            let mut fs = fs.to_vec();
            sort_floats(&mut fs, reverse);
            Some(fs.into())
        }
        // インスタンスは比べるメソッドを呼ぶ。空なら比べない
        ListElems::Obj(rs) => rs.is_empty().then(|| items.empty_like(0)),
    }
}

/// `int` を並べる（等しい値どうしを区別できないので、安定でない並べ替え）。
fn sort_ints(ks: &mut [i64], reverse: bool) {
    if reverse {
        ks.sort_unstable_by(|a, b| b.cmp(a));
    } else {
        ks.sort_unstable();
    }
}

/// NaN の無い `float` を並べる（`0.0` と `-0.0` の順を保つ安定な並べ替え）。
fn sort_floats(ks: &mut [f64], reverse: bool) {
    let cmp = |a: &f64, b: &f64| a.partial_cmp(b).expect("no NaN");
    if reverse {
        ks.sort_by(|a, b| cmp(b, a));
    } else {
        ks.sort_by(cmp);
    }
}

/// 数だけ・文字列だけの並び（`key` なし）を並べた新しい順序。ほかの順序（混ざった型・NaN・容器）は `None`（[`sort_plain`] と同じ対象・
/// 同じ結果）。
///
/// 値の配列を写して 32 バイトの値ごと並べ替えず、鍵（`i64` / `f64` / 文字列への参照）だけを取り出して並べ、値を作り直す
/// （speed_plan.md 2-33）。⚠ 以前は `sorted(xs)` が配列を写してから値ごと並べていた（16 個の `int` で、コピーと並べ替えの本体が 4 割）。
/// `int` は等しい値どうしを区別できないので安定でない並べ替え、`float`（`0.0` と `-0.0`）と文字列は安定な並べ替え（`reverse` も
/// 等しいものの順を保つ: `sort_plain` と同じ）。
pub(crate) fn sort_plain_copy(items: &[Value], reverse: bool) -> Option<Vec<Value>> {
    match items.first() {
        None => Some(Vec::new()),
        Some(Value::Int(_)) => {
            let mut ks = Vec::with_capacity(items.len());
            for v in items {
                let Value::Int(k) = v else { return None };
                ks.push(*k);
            }
            sort_ints(&mut ks, reverse);
            Some(ks.into_iter().map(Value::Int).collect())
        }
        Some(Value::Float(_)) => {
            let mut ks = Vec::with_capacity(items.len());
            for v in items {
                match v {
                    Value::Float(f) if !f.is_nan() => ks.push(*f),
                    _ => return None,
                }
            }
            sort_floats(&mut ks, reverse);
            Some(ks.into_iter().map(Value::Float).collect())
        }
        Some(Value::Str(_)) => {
            let mut ks: Vec<&crate::shared_text::SharedText> = Vec::with_capacity(items.len());
            for v in items {
                let Value::Str(s) = v else { return None };
                ks.push(s);
            }
            if reverse {
                ks.sort_by(|a, b| b.cmp(a));
            } else {
                ks.sort();
            }
            Some(ks.into_iter().map(|s| Value::Str(s.clone())).collect())
        }
        Some(_) => None,
    }
}

/// 比べる値（`key_of`）が全部 `int`・全部 `float`（NaN なし）・全部 `str` なら、並べて真。ほかは何もせずに偽。
///
/// 比べる型を 1 回だけ決めるので、比較のたびに `apply_binop_dyn`（値のコピー・演算子の振り分け）を通らない。安定な並べ替えで、
/// `reverse` でも等しいものの順は元のまま（CPython と同じ）。⚠ NaN は全順序でないので対象外（マージソートの比べる順で結果が決まる）。
fn sort_plain<T>(items: &mut [T], key_of: impl Fn(&T) -> &Value, reverse: bool) -> bool {
    use std::cmp::Ordering;
    fn by<T>(items: &mut [T], key_of: impl Fn(&T) -> &Value, reverse: bool, cmp: impl Fn(&Value, &Value) -> Ordering) {
        if reverse {
            items.sort_by(|a, b| cmp(key_of(b), key_of(a)));
        } else {
            items.sort_by(|a, b| cmp(key_of(a), key_of(b)));
        }
    }
    let Some(first) = items.first() else { return true };
    match key_of(first) {
        Value::Int(_) if items.iter().all(|x| matches!(key_of(x), Value::Int(_))) => by(items, key_of, reverse, |a, b| match (a, b) {
            (Value::Int(a), Value::Int(b)) => a.cmp(b),
            _ => unreachable!("checked above"),
        }),
        Value::Float(_) if items.iter().all(|x| matches!(key_of(x), Value::Float(f) if !f.is_nan())) => {
            by(items, key_of, reverse, |a, b| match (a, b) {
                (Value::Float(a), Value::Float(b)) => a.partial_cmp(b).expect("no NaN"),
                _ => unreachable!("checked above"),
            })
        }
        Value::Str(_) if items.iter().all(|x| matches!(key_of(x), Value::Str(_))) => by(items, key_of, reverse, |a, b| match (a, b) {
            (Value::Str(a), Value::Str(b)) => a.cmp(b),
            _ => unreachable!("checked above"),
        }),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod sort_tests {
    use super::*;

    /// 高速パスは、1 つずつ比べる安定な並べ替え（番号つきの参照実装）と同じ。混ざった型・NaN は対象外で、順序を変えない。
    #[test]
    fn plain_sort_is_stable_both_ways() {
        let mut seed = 12345u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as i64
        };
        for n in [0usize, 1, 2, 15, 16, 20, 21, 33, 64, 500] {
            for kind in 0..3 {
                let keys: Vec<Value> = (0..n)
                    .map(|_| match kind {
                        0 => Value::Int(next() % 10 - 5),
                        1 => Value::Float([0.0, -0.0, 1.5, -2.5, f64::INFINITY][(next() % 5) as usize]),
                        _ => Value::str(["", "a", "aa", "b", "é", "日"][(next() % 6) as usize]),
                    })
                    .collect();
                let less = |a: &Value, b: &Value| match (a, b) {
                    (Value::Int(a), Value::Int(b)) => a < b,
                    (Value::Float(a), Value::Float(b)) => a < b,
                    (Value::Str(a), Value::Str(b)) => a < b,
                    _ => unreachable!(),
                };
                for reverse in [false, true] {
                    let mut items: Vec<(Value, usize)> = keys.iter().cloned().zip(0..).collect();
                    assert!(sort_plain(&mut items, |(k, _)| k, reverse));
                    // 挿入法（等しいものは後ろへ）
                    let mut expected: Vec<(Value, usize)> = Vec::new();
                    for x in keys.iter().cloned().zip(0..) {
                        let at = expected
                            .iter()
                            .position(|(k, _)| if reverse { less(k, &x.0) } else { less(&x.0, k) })
                            .unwrap_or(expected.len());
                        expected.insert(at, x);
                    }
                    let order = |v: &[(Value, usize)]| v.iter().map(|(_, i)| *i).collect::<Vec<_>>();
                    assert_eq!(order(&items), order(&expected), "kind {kind} of {n}, reverse {reverse}");
                }
            }
        }
        for mixed in [
            vec![Value::Int(2), Value::Float(1.0)],
            vec![Value::Float(2.0), Value::Float(f64::NAN), Value::Float(1.0)],
            vec![Value::str("b"), Value::Int(1)],
            vec![Value::Bool(true), Value::Bool(false)],
            vec![Value::None, Value::None],
        ] {
            let mut items = mixed.clone();
            assert!(!sort_plain(&mut items, |v| v, false));
            assert_eq!(format!("{items:?}"), format!("{mixed:?}"));
        }
    }

    /// 鍵だけを並べる経路（speed_plan.md 2-33）は、安定な挿入法と同じレイアウト（`float` は `0.0` / `-0.0` の順まで・ビットで比べる）。
    /// 混ざった型・NaN・ほかの種類は `None`。
    #[test]
    fn plain_sort_copy_agrees_with_the_stable_order() {
        use crate::ast::ListElemKind;
        let mut seed = 777u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as i64
        };
        let bits = |v: &Value| match v {
            Value::Int(n) => format!("i{n}"),
            Value::Float(f) => format!("f{:x}", f.to_bits()),
            Value::Str(s) => format!("s{s}"),
            other => panic!("{other:?}"),
        };
        for n in [0usize, 1, 2, 15, 16, 20, 21, 33, 64, 500] {
            for kind in 0..3 {
                let keys: Vec<Value> = (0..n)
                    .map(|_| match kind {
                        0 => Value::Int(next() % 10 - 5),
                        1 => Value::Float([0.0, -0.0, 1.5, -2.5, f64::INFINITY, f64::NEG_INFINITY][(next() % 6) as usize]),
                        _ => Value::str(["", "a", "aa", "b", "é", "日"][(next() % 6) as usize]),
                    })
                    .collect();
                let less = |a: &Value, b: &Value| match (a, b) {
                    (Value::Int(a), Value::Int(b)) => a < b,
                    (Value::Float(a), Value::Float(b)) => a < b,
                    (Value::Str(a), Value::Str(b)) => a < b,
                    _ => unreachable!(),
                };
                for reverse in [false, true] {
                    let got = sort_plain_copy(&keys, reverse).expect("plain values");
                    let mut expected: Vec<Value> = Vec::new();
                    for x in keys.iter().cloned() {
                        let at = expected.iter().position(|k| if reverse { less(k, &x) } else { less(&x, k) }).unwrap_or(expected.len());
                        expected.insert(at, x);
                    }
                    let shown = |v: &[Value]| v.iter().map(bits).collect::<Vec<_>>();
                    assert_eq!(shown(&got), shown(&expected), "kind {kind} of {n}, reverse {reverse}");
                    // 数の配列の `list` も同じ順で、配列の種類を保つ（object_memory_plan.md 4-5）
                    let elem = [ListElemKind::I64, ListElemKind::F64, ListElemKind::Val][kind];
                    let sorted = sort_plain_list(&ListData::packed(keys.clone(), elem), reverse).expect("plain values");
                    assert_eq!((sorted.kind(), shown(&sorted.to_vec())), (elem, shown(&expected)), "kind {kind} of {n}, reverse {reverse}");
                }
            }
        }
        for mixed in [
            vec![Value::Int(2), Value::Float(1.0)],
            vec![Value::Float(1.0), Value::Int(2)],
            vec![Value::Float(2.0), Value::Float(f64::NAN), Value::Float(1.0)],
            vec![Value::Float(f64::NAN)],
            vec![Value::str("b"), Value::Int(1)],
            vec![Value::Int(1), Value::Bool(true)],
            vec![Value::Bool(true), Value::Bool(false)],
            vec![Value::None, Value::None],
        ] {
            assert!(sort_plain_copy(&mixed, false).is_none(), "{mixed:?}");
            assert!(sort_plain_copy(&mixed, true).is_none(), "{mixed:?}");
            assert!(sort_plain_list(&ListData::packed(mixed.clone(), ListElemKind::F64), false).is_none(), "{mixed:?}");
        }
    }
}
