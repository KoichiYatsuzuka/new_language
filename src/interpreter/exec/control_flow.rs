// exec/control_flow.rs — VM が使う反復ヘルパのみ（#33 で制御フロー実装は削除）。
//
// ⚠ 以前はここに `if`/`match`/`while`/`for`/`block:` 文のツリーウォーク実装があったが、
// 制御フローは**すべてバイトコード VM が実行する**ようになったので削除した（#33）。
// 残しているのは `Op::GetIter` が呼ぶ反復子生成だけ。

use {
    std::rc::Rc,
    crate::interpreter::{GeneratorState, Interpreter, Value},
};

impl Interpreter {
    /// イテラブルな値を `for` 反復用のイテレータ（多くは `Value::Generator`）へ変換する。
    /// 消費者は VM の `Op::GetIter` **だけ**（ツリーウォークの `exec_for_stmt` は #33 で削除）。
    /// [`Self::make_for_iterator`] に、CPython のオブジェクトから取り出す要素の宣言の型（型検査が回す式に載せた注釈 `py_iters`）を付ける
    /// （`for x in pl` で読むたびに照合する・pandas_import_plan.md の 2-12）。注釈が無ければ付けない。
    pub(crate) fn make_for_iterator_checked(&mut self, iter_val: Value, node_id: Option<u32>) -> Result<Value, String> {
        let check = node_id.and_then(|n| self.annotations.py_iter(n).cloned());
        let it = self.make_for_iterator(iter_val)?;
        if let (Some(ty), Value::Generator(state)) = (check, &it) {
            // 共有中のジェネレータは持ち主のスレッドだけが触る（object_memory_plan.md 2-10 の ⅳ）
            crate::interpreter::value::check_owner(state, "generator")?;
            let mut s = state.borrow_mut();
            if s.py_iter.is_some() {
                s.py_check = Some(Rc::new(ty));
            }
        }
        Ok(it)
    }

    pub(crate) fn make_for_iterator(&mut self, iter_val: Value) -> Result<Value, String> {
        let generator = match iter_val {
            Value::List(items) => Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(items.borrow().to_vec()))),
            Value::FrozenList { ref state, ref layout } => {
                let st = state.borrow();
                let values = (0..st.len).map(|i| layout.reconstruct_item(&st.data, i)).collect();
                Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(values)))
            }
            Value::Str(s) => {
                let chars: Vec<Value> = s.chars().map(|c| Value::char_str(c)).collect();
                Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(chars)))
            }
            // バイト列は 0〜255 の整数（3-1・列への展開 `drain_iterable` もこの関数を通る）
            Value::Bytes(b) => Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(
                b.iter().map(|&c| Value::Int(c as i64)).collect(),
            ))),
            Value::Set(items) => Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(items.borrow().to_vec()))),
            Value::FrozenSet(items) => Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(items.to_vec()))),
            Value::Tuple(td) => Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(td.all_values().to_vec()))),
            // ★ 辞書の反復は**キー**を返す（Python と同じ既定）。
            //   ⚠ `values()` / `items()` は明示のメソッド。ここは `for k in d:` の形。
            Value::Dict(ref d) => {
                let keys = d.borrow().all_keys();
                Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::materialized(keys)))
            }
            // `Code` は 1 行ずつ（設計書 §1.2 / タスク 2-10）。各要素は 1 行だけの `Code`。
            // ⚠ 列への展開（`drain_iterable`）もこの関数を通るので規則は 1 か所。
            Value::Code(ref lines) => Value::Generator(crate::interpreter::value::SharedColl::from_data(
                GeneratorState::materialized(crate::meta_expand::code_lines_as_values(lines)),
            )),
            Value::Generator(_) => iter_val,
            // ファイルは行（`readline()` を取り出すたびに呼ぶ遅延のイテレータ・python_builtins_plan.md のタスク 5-4）。
            Value::FileObject(_) => self.py_file_lines(iter_val)?,
            // `__iter__` が `__next__` を持つインスタンス（CPython の反復子の形・`return self`）を返したら、`__next__` で 1 つずつ
            // 取り出すジェネレータに包む（open_bugs.md の #46。以前は VM の `for` が `next()` を探して `AttributeError`、
            // コンパイル済みのコードは `iterator protocol returned 'object'` だった）。`gen __iter__` はジェネレータを返す
            Value::Instance(_) => match self.eval_method_call(iter_val, "__iter__", &[], None)? {
                it @ Value::Instance(_) if Self::has_next_dunder(&it) => Value::Generator(
                    crate::interpreter::value::SharedColl::from_data(GeneratorState::arrow_iterator(it)),
                ),
                other => other,
            },
            // CPython のオブジェクトは CPython の反復子から取り出すたびに 1 つ取る（`iter(obj)` と `PyIter_Next`・
            // pandas_import_plan.md 2-4）。⚠ 以前は先に全部を取り出していた。
            Value::PyObject(ref handle) => {
                let it = crate::interpreter::py_interop::py_get_iter(handle)?;
                Value::Generator(crate::interpreter::value::SharedColl::from_data(GeneratorState::python(it)))
            }
            _ => return Err("TypeError: object is not iterable".to_string()),
        };
        Ok(generator)
    }

    /// イテラブルを**最後まで回して**要素を集める（列への展開の**唯一の**入口・タスク 1-7 / 3-3）。
    ///
    /// `for` と同じ規則（[`Self::make_for_iterator`]）でイテレータにしてから `gen_next` で尽きるまで進める。
    /// 使い手は `list(it)` / `tuple(it)` / `set(it)` / `zip` / `enumerate` / `*` の展開（呼び出し引数・列の表示）/
    /// スライス代入など。
    /// ⚠ 以前の `collect_iterable`（削除済み）はジェネレータの実体化済みの値しか見なかったので、遅延のジェネレータ
    ///   （`gen` 関数）を渡すと**黙って空**になった（`zip(g(), xs)` が `[]`・実測）。進めもしなかった。
    pub(crate) fn drain_iterable(&mut self, val: Value) -> Result<Vec<Value>, String> {
        let type_name = self.type_name(&val).to_string();
        let it = self
            .make_for_iterator(val)
            .map_err(|_| format!("TypeError: '{type_name}' object is not iterable"))?;
        let Value::Generator(state) = it else {
            return Err(format!("TypeError: iter() returned non-iterator of type '{}'", self.type_name(&it)));
        };
        let mut out = Vec::new();
        while let Some(v) = self.gen_next(&state)? {
            out.push(v);
        }
        Ok(out)
    }

    /// `__next__` を持つインスタンスか（`__iter__` の結果を反復子として包むか・[`Self::make_for_iterator`]・#46）。
    fn has_next_dunder(v: &Value) -> bool {
        matches!(v, Value::Instance(i) if i.borrow().class().methods.contains_key("__next__"))
    }

    /// イテラブル `val` を `for` と同じ規則で回し、`needle` と `==`（`__eq__` を尊重する）で等しい要素があるか（見つけたら
    /// そこで止める）。`__contains__` の無いインスタンスの `in`（CPython の `__iter__` へ落ちる形・open_bugs.md の #45）。
    pub(crate) fn iter_contains(&mut self, val: Value, needle: &Value) -> Result<bool, String> {
        let type_name = self.type_name(&val).to_string();
        let it = self
            .make_for_iterator(val)
            .map_err(|_| format!("TypeError: argument of type '{type_name}' is not iterable"))?;
        let Value::Generator(state) = it else {
            return Err(format!("TypeError: iter() returned non-iterator of type '{}'", self.type_name(&it)));
        };
        while let Some(v) = self.gen_next(&state)? {
            if self.values_eq_dyn(needle, &v)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
