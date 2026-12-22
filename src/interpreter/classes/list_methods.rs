// classes/list_methods.rs — リスト(list)メソッドのディスパッチ: eval_list_method。

use crate::interpreter::{GeneratorState, Interpreter, Value};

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
            "pop" => {
                Self::expect_no_args_evaled(&evaled, "list", "pop")?;
                let mut v = items.borrow_mut();
                if v.is_empty() {
                    return Err("IndexError: pop from empty list".to_string());
                }
                Ok(v.pop().unwrap())
            }
            _ => Err(format!("AttributeError: 'list' object has no method '{method_name}'")),
        }
    }
}
