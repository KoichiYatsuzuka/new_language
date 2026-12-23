// classes/list_methods.rs — リスト(list)メソッドのディスパッチ: eval_list_method。

use crate::interpreter::{GeneratorState, Interpreter, ListElems, ListRef, Value};

impl Interpreter {
    /// `list` のメソッドを評価済み引数で呼ぶ。呼び出し元は `eval_method_call_full` のみ（`count` / `index` などの組み込みの表の
    /// メソッドは `call_builtin_member` が先に受ける）。
    pub(super) fn eval_list_method(
        &mut self,
        items: &crate::interpreter::ListRef,
        method_name: &str,
        evaled: Vec<(Option<String>, Value, bool)>,
    ) -> Result<Value, String> {
        match method_name {
            "__iter__" => {
                Self::expect_no_args_evaled(&evaled, "list", "__iter__")?;
                Ok(Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(items.borrow().to_vec()))))
            }
            "append" => {
                let item = Self::one_arg_evaled(evaled, "list", "append")?;
                // ⚠⚠ **格納する値は複製する**（L4）。「共有するのは `let → let` の
                //    ときだけ」という規則をコンテナへの格納にも通す。共有したままだと
                //    `let a = [1]; mut lst = []; lst.append(a)` のあと
                //    `lst[0].append(9)` で **`let` の `a` が変わる**（実測）。
                // ⚠⚠ **複製は借用の外で行う。** `borrow_mut()` を握ったまま
                //    `deep_copy_value` を呼ぶと、`a.append(a)` のように自分自身を
                //    渡された瞬間に `RefCell already mutably borrowed` でパニックする
                //    （set の `add` で踏んだのと同型）。
                let copied = self.copy_for_store(item);
                items.borrow_mut().push(copied);
                Ok(Value::None)
            }
            // `xs.sort(key=None, reverse=False)`（python_builtins_plan.md のタスク 3-2）。
            // 並べ方は `sorted` と同じ実装（`py_sort_values`・安定）。キーワード引数だけを受ける（CPython と同じ）。
            // ⚠ 並べ替えの途中で比較が失敗したら、リストは元のまま（並べ終えてから書き戻す）。
            "sort" => {
                let mut key = None;
                let mut reverse = false;
                for (k, v, _) in evaled {
                    match k.as_deref() {
                        Some("key") => key = Some(v).filter(|f| !matches!(f, Value::None)),
                        Some("reverse") => reverse = self.eval_truthy(&v)?,
                        Some(other) => {
                            return Err(format!(
                                "TypeError: '{other}' is an invalid keyword argument for sort()"
                            ))
                        }
                        None => return Err("TypeError: sort() takes no positional arguments".to_string()),
                    }
                }
                // 数だけ・文字列だけの `list` は、要素を値に直さずに並べる（`sorted` と同じ・object_memory_plan.md 4-5）
                if key.is_none() {
                    let sorted = crate::interpreter::eval::sort_plain_list(&items.borrow(), reverse);
                    if let Some(sorted) = sorted {
                        *items.borrow_mut() = sorted;
                        return Ok(Value::None);
                    }
                }
                let current = items.borrow().to_vec();
                let sorted = self.py_sort_values(current, key, reverse)?;
                items.borrow_mut().replace_all(sorted);
                Ok(Value::None)
            }
            // `xs.pop([i])`（位置 `i` は負なら後ろから・open_bugs.md の #7・2026-12-23）
            "pop" => {
                if let Some((Some(k), _, _)) = evaled.iter().find(|(k, _, _)| k.is_some()) {
                    return Err(format!("TypeError: list.pop() takes no keyword arguments ('{k}' given)"));
                }
                let at = match evaled.as_slice() {
                    [] => None,
                    [(_, i, _)] => Some(self.py_index_int(i)?),
                    more => return Err(format!("TypeError: pop expected at most 1 argument, got {}", more.len())),
                };
                let mut v = items.borrow_mut();
                if v.is_empty() {
                    return Err("IndexError: pop from empty list".to_string());
                }
                match at {
                    None => Ok(v.pop().expect("not empty")),
                    Some(i) => {
                        let i = v.index_of(i).ok_or("IndexError: pop index out of range")?;
                        Ok(v.remove(i))
                    }
                }
            }
            // `xs.insert(i, x)`。範囲の外の位置は端に寄せる（CPython と同じ）。格納する値は `append` と同じく写す（借用の外で）。
            "insert" => {
                let [at, item] = Self::two_args_evaled(evaled, "insert")?;
                let at = self.py_index_int(&at)?;
                let copied = self.copy_for_store(item);
                let mut v = items.borrow_mut();
                let len = v.len() as i64;
                let at = if at < 0 { (at + len).max(0) } else { at.min(len) } as usize;
                v.splice(at..at, vec![copied]);
                Ok(Value::None)
            }
            // `xs.extend(it)`。`for` で回せるものなら何でも受け、要素は `append` と同じく 1 つずつ写す。
            // ⚠ 回し終えてから足す（`xs.extend(xs)` は 2 倍になる）。途中で例外が出たら `xs` は元のまま（CPython は途中まで足す）。
            "extend" => {
                let it = Self::one_arg_evaled(evaled, "list", "extend")?;
                let new: Vec<Value> = self.drain_iterable(it)?.into_iter().map(|v| self.copy_for_store(v)).collect();
                items.borrow_mut().extend(new);
                Ok(Value::None)
            }
            // `xs.remove(x)`: 最初に `==` で等しい要素を 1 つ除く。⚠ `__eq__` は借用の外で呼ぶ（set の `add` と同じ理由）ので、
            // その間に並びが縮んでいたら除かない（CPython も今の長さで切る）。
            "remove" => {
                let item = Self::one_arg_evaled(evaled, "list", "remove")?;
                let Some(at) = self.list_position(items, &item)? else {
                    return Err("ValueError: list.remove(x): x not in list".to_string());
                };
                let mut v = items.borrow_mut();
                let removed = (at < v.len()).then(|| v.remove(at));
                drop(v);
                drop(removed);
                Ok(Value::None)
            }
            "reverse" => {
                Self::expect_no_args_evaled(&evaled, "list", "reverse")?;
                let mut v = items.borrow_mut();
                // 配列の種類（数の配列など）は `select` が保つ
                let reversed = v.select((0..v.len()).rev());
                let old = std::mem::replace(&mut *v, reversed);
                drop(v);
                drop(old);
                Ok(Value::None)
            }
            "clear" => {
                Self::expect_no_args_evaled(&evaled, "list", "clear")?;
                // 要素を捨てるのは借用を返してから（捨てる処理が同じ並びに触れても二重の借用にしない）
                let empty = items.borrow().empty_like(0);
                let old = std::mem::replace(&mut *items.borrow_mut(), empty);
                drop(old);
                Ok(Value::None)
            }
            // `xs.copy()`: ⚠ 要素も写す（`dict` / `set` の `copy()`・`mut ys = xs` と同じ。CPython は並びだけ写して要素を共有する）
            "copy" => {
                Self::expect_no_args_evaled(&evaled, "list", "copy")?;
                Ok(Self::explicit_copy(Value::List(items.clone())))
            }
            _ => Err(format!("AttributeError: 'list' object has no method '{method_name}'")),
        }
    }

    /// `item` と `==` で等しい最初の要素の位置（`list.remove`）。数の配列は数のまま比べ、ほかは写した要素を 1 つずつ比べる
    /// （`__eq__` を尊重する・`in` と同じ規則）。
    fn list_position(&mut self, items: &ListRef, item: &Value) -> Result<Option<usize>, String> {
        if let (ListElems::I64(ns), Value::Int(n)) = (items.borrow().elems(), item) {
            return Ok(ns.iter().position(|x| x == n));
        }
        let current = items.borrow().to_vec();
        for (i, v) in current.iter().enumerate() {
            if self.values_eq_dyn(item, v)? {
                return Ok(Some(i));
            }
        }
        Ok(None)
    }

    /// 位置引数がちょうど 2 個であることを確かめて取り出す（`list.insert`）。
    fn two_args_evaled(evaled: Vec<(Option<String>, Value, bool)>, method: &str) -> Result<[Value; 2], String> {
        if let Some((Some(k), _, _)) = evaled.iter().find(|(k, _, _)| k.is_some()) {
            return Err(format!("TypeError: list.{method}() takes no keyword arguments ('{k}' given)"));
        }
        let n = evaled.len();
        <[Value; 2]>::try_from(evaled.into_iter().map(|(_, v, _)| v).collect::<Vec<_>>())
            .map_err(|_| format!("TypeError: {method} expected 2 arguments, got {n}"))
    }
}
