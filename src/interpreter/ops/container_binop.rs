// ops/container_binop.rs — 包含（`in`）と、list / tuple / 集合の二項演算: contains_value / container_binop。
//
// ⚠ どちらも `&self` で、`__eq__` / `__hash__` / `__str__` を呼ばない。呼ぶ必要がある形は `apply_binop_dyn` が先に処理する。

use {
    crate::ast::BinOp,
    crate::interpreter::str_methods::{percent_format, PercentText},
    crate::interpreter::{Interpreter, Value},
};

/// `set` / `frozenset` の要素（どちらでもなければ `None`）。集合の演算子・比較・メソッドの引数が使う（タスク 3-1）。
fn set_like_items(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Set(s) => Some(s.borrow().to_vec()),
        Value::FrozenSet(s) => Some(s.to_vec()),
        _ => None,
    }
}

impl Interpreter {
    /// `item in container`（`not in` は呼び出し側が反転する）。
    pub(super) fn contains_value(&self, item: &Value, container: &Value) -> Result<bool, String> {
        match (item, container) {
            (_, Value::List(lst)) => self.contains_eq_iter(lst.borrow().iter(), item),
            (_, Value::FrozenList { state, layout }) => {
                let st = state.borrow();
                let items: Vec<Value> = (0..st.len).map(|i| layout.reconstruct_item(&st.data, i)).collect();
                self.contains_eq(&items, item)
            }
            (_, Value::Set(s)) => self.set_contains(&s.borrow(), item),
            (_, Value::FrozenSet(s)) => self.set_contains(s, item),
            // ⚠ キーにできない値の包含検査は `false` ではなく**エラー**（B1-a）。
            (_, Value::Dict(d)) => Ok(Self::dict_get_pure(&d.borrow(), item)?.is_some()),
            (_, Value::Tuple(t)) => self.contains_eq(t.all_values(), item),
            (Value::Str(sub), Value::Str(s)) => Ok(s.contains(&**sub)),
            // バイト列（3-1・Python と同じ）: 部分列か、0〜255 の整数がバイトとして含まれるか
            (Value::Bytes(sub), Value::Bytes(s)) => Ok(bytes_contains(s, sub)),
            (Value::Int(n), Value::Bytes(s)) => Ok(s.contains(&byte_of(*n)?)),
            (other, Value::Bytes(_)) => {
                Err(format!("TypeError: a bytes-like object is required, not '{}'", self.type_name(other)))
            }
            (_, other) => Err(format!("TypeError: argument of type '{}' is not iterable", self.type_name(other))),
        }
    }

    /// 集合・list・tuple の二項演算と `str % 値`・bytes の連結の型エラー。無い組み合わせは `None`。
    pub(super) fn container_binop(&self, op: &BinOp, l: &Value, r: &Value) -> Result<Option<Value>, String> {
        if matches!(l, Value::Set(_) | Value::FrozenSet(_)) {
            if let (Some(a), Some(b)) = (set_like_items(l), set_like_items(r)) {
                return self.set_binop(op, a, b, matches!(l, Value::FrozenSet(_)));
            }
        }
        Ok(Some(match (op, l, r) {
            (BinOp::Add, Value::Bytes(_), other) => {
                return Err(format!("TypeError: can't concat {} to bytes", self.type_name(other)));
            }
            // ── list / tuple の連結・繰り返し（B5）────────────────────────────
            //
            // ⚠⚠ **必ず新しいコレクションを作る**（左辺を破壊しない）。
            //    `xs += ys` は複合代入で `xs = xs + ys` に落ちるので、破壊的に実装すると
            //    `xs` を共有している別名にまで波及する。
            // ⚠ 要素は `clone`（`Rc` の共有）で運ぶ。`str` の連結と同じで、
            //    連結そのものは要素を複製しない。
            // ⚠ 結果の配列の種類は左辺と同じ（同じ静的な型どうしの連結・D-16）
            (BinOp::Add, Value::List(a), Value::List(b)) => {
                let mut out = a.borrow().clone();
                out.extend(b.borrow().iter_values());
                Value::List(crate::interpreter::ListRef::from_data(out))
            }
            (BinOp::Add, Value::Tuple(a), Value::Tuple(b)) => {
                let mut vals = a.all_values().to_vec();
                vals.extend(b.all_values().iter().cloned());
                self.vm_build_tuple(vals)
            }
            // ⚠ 繰り返し回数の**負数・0 は空**（`str` の `.max(0)` と同じ・Python も同じ）。
            (BinOp::Mul, Value::List(l), Value::Int(n)) | (BinOp::Mul, Value::Int(n), Value::List(l)) => {
                let src = l.borrow();
                let times = (*n).max(0) as usize;
                // ⚠ 結果の配列の種類は元と同じ（D-16）
                let mut out = src.empty_like(src.len() * times);
                for _ in 0..times {
                    out.extend(src.iter_values());
                }
                Value::List(crate::interpreter::ListRef::from_data(out))
            }
            (BinOp::Mul, Value::Tuple(t), Value::Int(n)) | (BinOp::Mul, Value::Int(n), Value::Tuple(t)) => {
                let src = t.all_values();
                let times = (*n).max(0) as usize;
                let mut vals: Vec<Value> = Vec::with_capacity(src.len() * times);
                for _ in 0..times {
                    vals.extend(src.iter().cloned());
                }
                self.vm_build_tuple(vals)
            }
            // str % args → printf-style format
            // ⚠ インタプリタを回せない経路（ネイティブのコールバック）用。`__str__` / `__repr__` は呼ばない
            //   （既定の表示・repr）。普通の実行は `apply_binop_dyn` が先に受ける（呼ぶ・known_bugs.md の #4）。
            (BinOp::Mod, Value::Str(fmt), rv) => {
                let mut text_of = |v: &Value, how: PercentText| {
                    Ok(match how {
                        PercentText::Str => self.display(v),
                        PercentText::Repr => self.display_repr(v),
                    })
                };
                let mapping = Self::percent_rhs_is_mapping(rv);
                Value::str(percent_format(fmt, &Self::percent_args(rv), mapping, &mut text_of)?)
            }
            _ => return Ok(None),
        }))
    }

    /// 集合どうしの演算（`set` と `frozenset` はどう組んでもよい・タスク 3-1）。結果は**左の種類**
    /// （`frozenset | set` は frozenset・CPython と同じ）。大小比較は包含関係（`a <= b` は部分集合・`a < b` は真部分集合）。
    fn set_binop(&self, op: &BinOp, a: Vec<Value>, b: Vec<Value>, frozen: bool) -> Result<Option<Value>, String> {
        let result = match op {
            BinOp::BitOr => {
                let mut out = a;
                for v in b {
                    if !self.contains_eq(&out, &v)? {
                        out.push(v);
                    }
                }
                out
            }
            BinOp::BitAnd => self.filter_by_membership(&a, &b, true)?,
            BinOp::Sub => self.filter_by_membership(&a, &b, false)?,
            BinOp::BitXor => {
                let mut out = self.filter_by_membership(&a, &b, false)?;
                for v in &b {
                    if !self.contains_eq(&a, v)? {
                        out.push(v.clone());
                    }
                }
                out
            }
            BinOp::LtEq => return Ok(Some(Value::Bool(self.all_contained(&a, &b)?))),
            BinOp::Lt => return Ok(Some(Value::Bool(a.len() < b.len() && self.all_contained(&a, &b)?))),
            BinOp::GtEq => return Ok(Some(Value::Bool(self.all_contained(&b, &a)?))),
            BinOp::Gt => return Ok(Some(Value::Bool(a.len() > b.len() && self.all_contained(&b, &a)?))),
            _ => return Ok(None),
        };
        Ok(Some(if frozen {
            Value::FrozenSet(crate::interpreter::ShRc::new(result.into()))
        } else {
            Value::Set(crate::interpreter::SetRef::new(result.into()))
        }))
    }
}

/// `sub` が `s` の部分列か（`b"bc" in b"abc"`・3-1）。空の列はどこにでも含まれる（Python と同じ）。
fn bytes_contains(s: &[u8], sub: &[u8]) -> bool {
    sub.is_empty() || s.windows(sub.len()).any(|w| w == sub)
}

/// バイトとして扱う整数（0〜255。範囲外は Python と同じく ValueError・3-1）。
fn byte_of(n: i64) -> Result<u8, String> {
    u8::try_from(n).map_err(|_| format!("ValueError: byte must be in range(0, 256), not {n}"))
}
