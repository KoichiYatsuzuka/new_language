// ops/operators.rs — 単項・二項演算子の適用と真偽値/文字列評価: apply_unary(_dyn) / apply_binop(_dyn) / eval_truthy / display_str。

use {
    std::rc::Rc,
    super::scalar_binop::scalar_binop,
    crate::ast::{BinOp, UnaryOp},
    crate::interpreter::str_methods::{percent_format, PercentText},
    crate::interpreter::{Interpreter, Value},
};

/// 二項演算子の演算子メソッドの名前（左に呼ぶもの・右に呼ぶもの・python_builtins_plan.md のタスク 6-12）。
///
/// CPython の `binary_op1` / `do_richcompare` と同じ組: 算術は `__add__` / `__radd__`、比較は向きを入れ替えた名前
/// （`a < b` の右は `b.__gt__(a)`）、`==` / `!=` は同じ名前。演算子メソッドで解かない演算子は `None`。
/// ⚠ 左の名前は型検査の `check_dunder_operand` / `binop_result_type` と一致させること。
pub(crate) fn dunder_pair(op: &BinOp) -> Option<(&'static str, &'static str)> {
    Some(match op {
        BinOp::Add => ("__add__", "__radd__"),
        BinOp::Sub => ("__sub__", "__rsub__"),
        BinOp::Mul => ("__mul__", "__rmul__"),
        BinOp::Div => ("__truediv__", "__rtruediv__"),
        BinOp::FloorDiv => ("__floordiv__", "__rfloordiv__"),
        BinOp::Mod => ("__mod__", "__rmod__"),
        BinOp::Pow => ("__pow__", "__rpow__"),
        BinOp::BitAnd => ("__and__", "__rand__"),
        BinOp::BitOr => ("__or__", "__ror__"),
        BinOp::BitXor => ("__xor__", "__rxor__"),
        BinOp::LShift => ("__lshift__", "__rlshift__"),
        BinOp::RShift => ("__rshift__", "__rrshift__"),
        BinOp::Eq => ("__eq__", "__eq__"),
        BinOp::NotEq => ("__ne__", "__ne__"),
        BinOp::Lt => ("__lt__", "__gt__"),
        BinOp::Gt => ("__gt__", "__lt__"),
        BinOp::LtEq => ("__le__", "__ge__"),
        BinOp::GtEq => ("__ge__", "__le__"),
        BinOp::RefEq | BinOp::And | BinOp::Or | BinOp::In | BinOp::NotIn => return None,
    })
}

/// [`dunder_pair`] の名前の全部（`ClassValue::has_operator_method`）。
pub(crate) const OPERATOR_METHODS: [&str; 30] = [
    "__add__", "__radd__", "__sub__", "__rsub__", "__mul__", "__rmul__", "__truediv__", "__rtruediv__", "__floordiv__",
    "__rfloordiv__", "__mod__", "__rmod__", "__pow__", "__rpow__", "__and__", "__rand__", "__or__", "__ror__", "__xor__",
    "__rxor__", "__lshift__", "__rlshift__", "__rshift__", "__rrshift__", "__eq__", "__ne__", "__lt__", "__gt__",
    "__le__", "__ge__",
];

impl Interpreter {
    /// 単項演算子を適用した結果の値を返す。
    ///
    /// - `op`: 適用する単項演算子（`Neg`=`-`, `Not`=`not`, `BitNot`=`~`）
    /// - `val`: オペランドの値
    ///
    /// 戻り値: `Ok(Value)` — 演算結果。`Err(message)` — 型エラー（例: `~str`）
    pub(crate) fn apply_unary(&self, op: &UnaryOp, val: Value) -> Result<Value, String> {
        match op {
            UnaryOp::Neg => match val {
                // `-i64::MIN` は 64 bit に入らない（open_bugs.md の #22）
                Value::Int(n) => n.checked_neg().map(Value::Int).ok_or_else(|| super::int_overflow(6)),
                Value::Float(f) => Ok(Value::Float(-f)),
                Value::Complex(re, im) => Ok(Value::Complex(-re, -im)),
                _ => Err(format!(
                    "TypeError: bad operand type for unary `-`: {}",
                    self.type_name(&val)
                )),
            },
            UnaryOp::Not => Ok(Value::Bool(!self.is_truthy(&val))),
            UnaryOp::BitNot => match val {
                Value::Int(n) => Ok(Value::Int(!n)),
                Value::UInt(n) => Ok(Value::UInt(!n)),
                _ => Err(format!(
                    "TypeError: bad operand type for unary `~`: {}",
                    self.type_name(&val)
                )),
            },
        }
    }

    /// `Value::Instance` に対してダンダーメソッドを経由して単項演算子を適用する。
    /// `__neg__`（`-`）/ `__invert__`（`~`）が定義されていれば呼び出し、なければ `apply_unary` へフォールバック。
    /// `not` 演算子は `__bool__` を持つインスタンスに対応するため `eval_truthy` 経由で処理する。
    pub(crate) fn apply_unary_dyn(&mut self, op: &UnaryOp, val: Value) -> Result<Value, String> {
        // CPython のオブジェクトは 3 つとも CPython の演算（`-df` / `~mask` / `not arr`・2-2）。
        if let Value::PyObject(ref h) = val {
            return crate::interpreter::py_interop::py_unary(h, op);
        }
        if let Value::Instance(ref inst_rc) = val {
            let method_name = match op {
                UnaryOp::Neg => Some("__neg__"),
                UnaryOp::BitNot => Some("__invert__"),
                UnaryOp::Not => None,
            };
            if let Some(m) = method_name {
                if inst_rc.borrow().class().methods.contains_key(m) {
                    return self.eval_method_call_evaled(val, m, vec![]);
                }
            }
            if let UnaryOp::Not = op {
                let b = self.eval_truthy(&val)?;
                return Ok(Value::Bool(!b));
            }
        }
        self.apply_unary(op, val)
    }

    /// `Value::Instance` に対してダンダーメソッドを経由して二項演算子を適用する。
    /// 演算子メソッドは CPython と同じ手順で探す（[`Self::binop_by_dunders`]・タスク 6-12）。どちらの側にも無ければ
    /// `apply_binop` へフォールバック。
    pub(crate) fn apply_binop_dyn(&mut self, op: &BinOp, lv: Value, rv: Value) -> Result<Value, String> {
        // enum のメンバーどうしの等値（speed_plan.md 2-16）
        if let (BinOp::Eq | BinOp::NotEq, Value::Instance(a), Value::Instance(b)) = (op, &lv, &rv) {
            if let Some(eq) = super::item_fast::enum_eq_fast(a, b) {
                return Ok(Value::Bool(eq == matches!(op, BinOp::Eq)));
            }
        }
        // `in`: 借りたまま探せる形（speed_plan.md 2-15）
        if let BinOp::In | BinOp::NotIn = op {
            if let Some(found) = super::item_fast::contains_fast(&rv, crate::interpreter::KeyRef::of(&lv)) {
                return Ok(Value::Bool(found == matches!(op, BinOp::In)));
            }
        }
        // `x in c`（`c` がインスタンス）: CPython と同じく `__contains__(x)` の真偽、無ければ `__iter__` で回して `==` で
        // 探す（open_bugs.md の #45）。⚠ 以前は組み込みの容器のアームしか無く、`TypeError: argument of type 'object' is not
        // iterable` だった。どちらも無いクラスは下の `apply_binop` の同じエラー。
        if let (BinOp::In | BinOp::NotIn, Value::Instance(inst)) = (op, &rv) {
            let (has_contains, has_iter) = {
                let i = inst.borrow();
                let cls = i.class();
                (
                    cls.methods.contains_key("__contains__"),
                    // `gen __iter__` は `gen_methods` の側にある
                    cls.methods.contains_key("__iter__") || cls.gen_methods.contains_key("__iter__"),
                )
            };
            let found = if has_contains {
                let r = self.eval_method_call_evaled(rv.clone(), "__contains__", vec![(None, lv.clone(), true)])?;
                Some(self.eval_truthy(&r)?)
            } else if has_iter {
                Some(self.iter_contains(rv.clone(), &lv)?)
            } else {
                None
            };
            if let Some(found) = found {
                return Ok(Value::Bool(found == matches!(op, BinOp::In)));
            }
        }
        if let Some(r) = self.binop_by_dunders(op, &lv, &rv)? {
            return Ok(r);
        }
        // `str % 値` の `%s` / `%r` は CPython と同じく `str()` / `repr()`（`__str__` / `__repr__` を呼ぶ・コンテナの中も・
        // known_bugs.md の #4）。⚠ `apply_binop` の同じアームは呼べない経路用（既定の表示）。
        if let (BinOp::Mod, Value::Str(fmt)) = (op, &lv) {
            let fmt = fmt.clone();
            let args = Self::percent_args(&rv);
            let mapping = Self::percent_rhs_is_mapping(&rv);
            let mut text_of = |v: &Value, how: PercentText| match how {
                PercentText::Str => self.display_str(v),
                PercentText::Repr => self.repr_val(v),
            };
            return percent_format(&fmt, &args, mapping, &mut text_of).map(Value::str);
        }
        // ⚠⚠ `in` / `not in` の**左辺**が `__eq__` を持つインスタンスなら、要素ごとに
        //    `__eq__` を呼ぶ（B2-b）。以前は `apply_binop` が `values_eq`（構造比較）を
        //    直接呼んでいたため、**`a == b` は真なのに `a in [b]` は偽**という食い違いが
        //    起きていた（実測）。`==` だけが `__eq__` を見ていたのが原因。
        // ⚠ 対象は要素を列挙できるコンテナだけ。`str` の部分文字列検索と `dict`（ハッシュで
        //    引くので `values_eq` を通らない）は `None` が返り、下の `apply_binop` に落ちる。
        //    dict で `__eq__` が効くようになるのは B1-c（辞書コンテナの差し替え）から。
        if matches!(op, BinOp::In | BinOp::NotIn) {
            // ⚠ 辞書の包含検査は**常に**ここで処理する（B1-c）。`dict_get` は
            //    ハッシュで引きつつ `__hash__` / `__eq__` を尊重するが、`&mut self` が要る。
            //    `apply_binop`（`&self`）側にも純粋な経路が残っているが、そちらは
            //    ディスパッチできないので、通常の実行はここを通す。
            if let Value::Dict(ref rc) = rv {
                let rc = rc.clone();
                let found = self.dict_get(&rc, &lv)?.is_some();
                return Ok(Value::Bool(found == matches!(op, BinOp::In)));
            }
            if let Value::Instance(ref inst_rc) = lv {
                let has_eq = inst_rc.borrow().class().methods.contains_key("__eq__");
                if has_eq {
                    if let Some(items) = self.membership_items(&rv) {
                        let found = self.contains_eq_dyn(&items, &lv)?;
                        let yes = matches!(op, BinOp::In);
                        return Ok(Value::Bool(found == yes));
                    }
                }
            }
        }
        // list 同士・tuple 同士の大小比較（python_builtins_plan.md のタスク 1-3）。
        // ⚠ 要素の比較に演算子メソッド（`__eq__` / `__lt__`）が要るので `&mut self` のここに置く。
        if matches!(op, BinOp::Lt | BinOp::Gt | BinOp::LtEq | BinOp::GtEq) {
            let seqs = match (&lv, &rv) {
                (Value::List(a), Value::List(b)) => Some((a.borrow().to_vec(), b.borrow().to_vec())),
                (Value::Tuple(a), Value::Tuple(b)) => Some((a.all_values().to_vec(), b.all_values().to_vec())),
                _ => None,
            };
            if let Some((a, b)) = seqs {
                return self.seq_ordered_cmp(op, &a, &b);
            }
        }
        self.apply_binop(op, lv, rv)
    }

    /// `str % 値` の値の配列（組なら要素、ほかは値 1 つ）。
    pub(super) fn percent_args(rv: &Value) -> Vec<Value> {
        match rv {
            Value::Tuple(t) => t.all_values().to_vec(),
            other => vec![other.clone()],
        }
    }

    /// `%` の右辺が写像か（CPython の `PyMapping_Check`: `__getitem__` を持つ。tuple と str は除く）。写像なら余った引数を
    /// エラーにしない（CPython の `"x" % [1]` は `'x'`・`percent_format` の `mapping`）。
    pub(super) fn percent_rhs_is_mapping(rv: &Value) -> bool {
        match rv {
            Value::List(_) | Value::FrozenList { .. } | Value::Dict(_) | Value::Bytes(_) => true,
            Value::Instance(inst) => inst.borrow().class().methods.contains_key("__getitem__"),
            Value::PyObject(h) => crate::interpreter::py_interop::py_getattr(h, "__getitem__").is_ok(),
            _ => false,
        }
    }

    /// 演算子メソッドで二項演算子を解く（CPython の `binary_op1` / `do_richcompare` と同じ手順・
    /// python_builtins_plan.md のタスク 6-12）。
    ///
    /// 1. 右が左の真の派生（Python のクラスの継承）で反対側のメソッドを持てば、右を先に試す
    /// 2. 左の演算子メソッド（`a + b` なら `a.__add__(b)`）
    /// 3. 右の反対側のメソッド（`b.__radd__(a)`。比較は向きを入れ替えた名前・[`dunder_pair`]）。左と同じクラスなら呼ばない
    ///
    /// どれかが `NotImplemented` 以外を返せばそれが答え。全部が `NotImplemented`（か、メソッドが無い）なら
    /// [`Self::binop_declined`]（`==` / `!=` は同一性、ほかは CPython と同じ文言の `TypeError`）。
    /// `!=` は `__ne__` が無ければ `__eq__` の結果の反対（CPython の `object.__ne__`・[`Self::call_op_dunder`]）。
    ///
    /// 戻り値 `None`: インスタンスが絡まない・演算子メソッドで解かない演算子・どちらの側にもメソッドが無い `==` / `!=`
    /// （組み込みの演算 `apply_binop` が答える。`__eq__` の無いクラスの `==` は従来どおり中身で比べる）。
    /// ⚠ 左が組み込みの値（`2 * v`）なら、組み込みの演算が右のインスタンスを知らない（CPython の `int.__mul__` が
    ///   `NotImplemented` を返す）のと同じに扱って右を試す。例外は `str % x`（書式・CPython も `str.__mod__` が答える）。
    fn binop_by_dunders(&mut self, op: &BinOp, lv: &Value, rv: &Value) -> Result<Option<Value>, String> {
        // 等値は、どちらのクラスも演算子のメソッドを持たなければ、今までの規則（中身・同一性）へ（名前の表を引かない・2-16）
        if let BinOp::Eq | BinOp::NotEq = op {
            let has = |v: &Value| matches!(v, Value::Instance(i) if i.borrow().class().has_operator_method());
            if !has(lv) && !has(rv) {
                return Ok(None);
            }
        }
        let class_of = |v: &Value| match v {
            Value::Instance(i) => Some(i.borrow().class().clone()),
            _ => None,
        };
        let (lcls, rcls) = (class_of(lv), class_of(rv));
        if lcls.is_none() && rcls.is_none() {
            return Ok(None);
        }
        let Some((fwd, refl)) = dunder_pair(op) else {
            return Ok(None);
        };
        if matches!(op, BinOp::Mod) && matches!(lv, Value::Str(_)) {
            return Ok(None);
        }
        let ne = matches!(op, BinOp::NotEq);
        // `!=` は `__eq__` だけでも答えられる（その反対）。
        let can = |c: &Option<Rc<crate::interpreter::ClassValue>>, m: &str| {
            c.as_ref().is_some_and(|c| c.methods.contains_key(m) || (ne && c.methods.contains_key("__eq__")))
        };
        let same = matches!((&lcls, &rcls), (Some(a), Some(b)) if a.desc == b.desc);
        let l_has = can(&lcls, fwd);
        let r_has = !same && can(&rcls, refl);
        if !l_has && !r_has {
            // 等値は Arrow の従来の規則（`__eq__` が無ければ中身で比べる）。ほかは CPython と同じ文言のエラー。
            return match op {
                BinOp::Eq | BinOp::NotEq => Ok(None),
                _ => self.binop_declined(op, lv, rv).map(Some),
            };
        }
        let right_first = r_has
            && matches!((&lcls, &rcls), (Some(a), Some(b)) if crate::interpreter::Interpreter::class_is_subclass(b, a));
        if right_first {
            let r = self.call_op_dunder(rv, refl, lv, ne)?;
            if !Self::is_not_implemented(&r) {
                return Ok(Some(r));
            }
        }
        if l_has {
            let r = self.call_op_dunder(lv, fwd, rv, ne)?;
            if !Self::is_not_implemented(&r) {
                return Ok(Some(r));
            }
        }
        if r_has && !right_first {
            let r = self.call_op_dunder(rv, refl, lv, ne)?;
            if !Self::is_not_implemented(&r) {
                return Ok(Some(r));
            }
        }
        self.binop_declined(op, lv, rv).map(Some)
    }

    /// `recv.m(arg)`（演算子メソッドの呼び出し・タスク 6-12）。`!=` で `__ne__` が無ければ `__eq__` の結果の反対
    /// （`NotImplemented` ならそのまま）。メソッドが無ければ `NotImplemented`。
    fn call_op_dunder(&mut self, recv: &Value, m: &str, arg: &Value, ne: bool) -> Result<Value, String> {
        let (has_m, has_eq) = match recv {
            Value::Instance(i) => {
                let inst = i.borrow();
                let methods = &inst.class().methods;
                (methods.contains_key(m), methods.contains_key("__eq__"))
            }
            _ => (false, false),
        };
        if has_m {
            return self.eval_method_call_evaled(recv.clone(), m, vec![(None, arg.clone(), true)]);
        }
        if ne && has_eq {
            let r = self.eval_method_call_evaled(recv.clone(), "__eq__", vec![(None, arg.clone(), true)])?;
            if Self::is_not_implemented(&r) {
                return Ok(r);
            }
            return Ok(Value::Bool(!self.eval_truthy(&r)?));
        }
        Ok(self.builtin_singleton(crate::interpreter::BuiltinClass::NotImplemented))
    }

    /// どちらの側の演算子メソッドも答えなかった（`NotImplemented`・メソッドが無い）ときの答え（CPython と同じ・タスク 6-12）。
    /// `==` / `!=` は同一性、大小比較は `'<' not supported between instances of ..`、算術は
    /// `unsupported operand type(s) for +: ..`（左が str / list / tuple の `+` / `*` は列の文言）。
    fn binop_declined(&self, op: &BinOp, lv: &Value, rv: &Value) -> Result<Value, String> {
        let name = |v: &Value| match v {
            Value::Instance(i) => i.borrow().class().name.clone(),
            other => self.type_name(other).to_string(),
        };
        let seq = |v: &Value| match v {
            Value::Str(_) => Some("str"),
            Value::List(_) => Some("list"),
            Value::Tuple(_) => Some("tuple"),
            _ => None,
        };
        let msg = match op {
            BinOp::Eq => return Ok(Value::Bool(self.values_ref_eq(lv, rv)?)),
            BinOp::NotEq => return Ok(Value::Bool(!self.values_ref_eq(lv, rv)?)),
            BinOp::Lt | BinOp::Gt | BinOp::LtEq | BinOp::GtEq => format!(
                "'{}' not supported between instances of '{}' and '{}'",
                op.as_str(),
                name(lv),
                name(rv)
            ),
            BinOp::Add if seq(lv).is_some() => {
                let k = seq(lv).expect("checked");
                format!("can only concatenate {k} (not \"{}\") to {k}", name(rv))
            }
            BinOp::Mul if seq(lv).is_some() => format!("can't multiply sequence by non-int of type '{}'", name(rv)),
            BinOp::Mul if seq(rv).is_some() => format!("can't multiply sequence by non-int of type '{}'", name(lv)),
            BinOp::Pow => format!("unsupported operand type(s) for ** or pow(): '{}' and '{}'", name(lv), name(rv)),
            _ => format!("unsupported operand type(s) for {}: '{}' and '{}'", op.as_str(), name(lv), name(rv)),
        };
        Err(format!("TypeError: {msg}"))
    }

    /// 列（list / tuple）の大小比較。CPython の `list_richcompare` / `tuplerichcompare` と同じ 2 段構え:
    ///   1. `==` で**最初に違う要素**を探す
    ///   2. あればその要素だけを求められた演算子で比べ直す（比べられない要素ならそこで `TypeError`）
    ///   3. 無ければ（短い方が尽きたら）長さで決める（`(1, 2) < (1, 2, 0)` は真）
    /// ⚠ 違う要素より後ろは見ない（`(1, 'a') < (2, 3)` は 1 つ目で決まって真・CPython も同じ）。
    /// ⚠ list と tuple は比べない（呼び出し側が同じ種類の組だけを渡す・違えば `apply_binop` の `TypeError`）。
    fn seq_ordered_cmp(&mut self, op: &BinOp, a: &[Value], b: &[Value]) -> Result<Value, String> {
        for (x, y) in a.iter().zip(b) {
            let eq = self.apply_binop_dyn(&BinOp::Eq, x.clone(), y.clone())?;
            if !self.eval_truthy(&eq)? {
                return self.apply_binop_dyn(op, x.clone(), y.clone());
            }
        }
        let (la, lb) = (a.len(), b.len());
        Ok(Value::Bool(match op {
            BinOp::Lt => la < lb,
            BinOp::Gt => la > lb,
            BinOp::LtEq => la <= lb,
            _ => la >= lb,
        }))
    }

    /// `in` / `not in` の右辺から**要素の配列**を取り出す。
    /// 要素を列挙できない容れ物（`str` / `dict` / 非コンテナ）は `None`。
    pub(crate) fn membership_items(&self, container: &Value) -> Option<Vec<Value>> {
        match container {
            Value::List(rc) => Some(rc.borrow().to_vec()),
            Value::Set(rc) => Some(rc.borrow().to_vec()),
            Value::FrozenSet(s) => Some(s.to_vec()),
            Value::Tuple(t) => Some(t.all_values().to_vec()),
            Value::FrozenList { state, layout } => {
                let st = state.borrow();
                Some((0..st.len).map(|i| layout.reconstruct_item(&st.data, i)).collect())
            }
            _ => None,
        }
    }

    /// `__bool__` を持つ `Value::Instance` に対してそのメソッドを呼び出し真偽値を返す。
    /// 定義されていなければ `is_truthy` へフォールバック。
    /// CPython のオブジェクトは CPython に尋ねる（`__bool__` / `__len__`・投げた例外は Python の例外・pandas_import_plan.md 2-2）。
    pub(crate) fn eval_truthy(&mut self, val: &Value) -> Result<bool, String> {
        if let Value::PyObject(h) = val {
            return crate::interpreter::py_interop::py_truthy(h);
        }
        if let Value::Instance(inst_rc) = val {
            if inst_rc.borrow().class().methods.contains_key("__bool__") {
                let result = self.eval_method_call_evaled(val.clone(), "__bool__", vec![])?;
                return match result {
                    Value::Bool(b) => Ok(b),
                    other => Err(format!(
                        "TypeError: __bool__ should return bool, not '{}'",
                        self.type_name(&other)
                    )),
                };
            }
        }
        Ok(self.is_truthy(val))
    }

    /// 例外のインスタンスの `args`（組み込みの例外の階層だけが持つ・タスク 4-2）。
    pub(crate) fn exc_args_of(inst: &crate::interpreter::InstanceData) -> Option<Value> {
        inst.class().field_index.get("args").and_then(|&idx| inst.field_value(idx))
    }

    /// `str(x)` / `print(x)` の文字列（CPython の `str`）。
    ///
    /// インスタンスは `__str__` を呼び、無ければ `repr`（`__repr__`・CPython の `object.__str__`）。
    /// コンテナは要素を `repr` で出す（`print([t])` が要素の `__repr__` を呼ぶ・タスク 1-15）。
    /// ⚠ 例外（組み込みの例外の階層と、`Error` を実装した利用者の例外）は `__str__` が無くても `display`
    ///   （`message`・CPython の `BaseException.__str__`・ffi_value_exchange_plan.md 7-3）。
    pub(crate) fn display_str(&mut self, val: &Value) -> Result<String, String> {
        match val {
            Value::Instance(inst_rc) => {
                let (has_str, is_exc) = {
                    let inst = inst_rc.borrow();
                    let is_exc = Self::in_exception_hierarchy(&inst.class()) || inst.class().is_a("Exception");
                    (inst.class().methods.contains_key("__str__"), is_exc)
                };
                if has_str {
                    let result = self.eval_method_call_evaled(val.clone(), "__str__", vec![])?;
                    return match result {
                        Value::Str(s) => Ok(s.to_string()),
                        other => Ok(self.display(&other)),
                    };
                }
                if is_exc {
                    return Ok(self.display(val));
                }
                self.repr_val(val)
            }
            Value::List(_) | Value::Tuple(_) | Value::Dict(_) | Value::Set(_) | Value::FrozenSet(_) => {
                self.repr_val(val)
            }
            _ => Ok(self.display(val)),
        }
    }

    /// 二項演算子を適用した結果の値を返す。
    ///
    /// サポートする演算カテゴリ:
    /// - 算術: `+`, `-`, `*`, `/`, `//`, `%`, `**`（int/float 混在時は昇格）
    /// - 比較: `==`, `!=`, `<`, `>`, `<=`, `>=` と包含 `in` / `not in`（`contains_value`）
    /// - 数・文字列・bytes どうし（`scalar_binop`）と、list・tuple・集合の連結・繰り返し・集合演算（`container_binop`）
    ///
    /// - `op`: 適用する二項演算子
    /// - `lv`: 左オペランドの値（評価済み）
    /// - `rv`: 右オペランドの値（評価済み）
    ///
    /// 戻り値: `Ok(Value)` — 演算結果。`Err(message)` — 型エラーまたはゼロ除算エラー
    pub(crate) fn apply_binop(&self, op: &BinOp, lv: Value, rv: Value) -> Result<Value, String> {
        // `===`（Python の `is`）は CPython のオブジェクトでも同一性で、`__eq__` を呼ばない（D-4・5-1）。⚠ Python へ写す前に
        // 決める（片方が写せない Arrow のインスタンスでも偽）。
        if matches!(op, BinOp::RefEq) && (matches!(lv, Value::PyObject(_)) || matches!(rv, Value::PyObject(_))) {
            return Ok(Value::Bool(self.values_ref_eq(&lv, &rv)?));
        }
        // いずれかのオペランドが PyObject の場合は Python に委譲する
        // ⚠ `pyobj in xs`（右が Arrow のコレクション）は Arrow の側で要素と比べる（比べ方は要素の `==`＝CPython の `__eq__`）。
        //   Arrow のコレクションを Python へ渡さない（キャストが要る・pandas_import_plan.md の D-12・2-11）
        let arrow_container = matches!(
            rv,
            Value::List(_) | Value::FrozenList { .. } | Value::Set(_) | Value::FrozenSet(_) | Value::Dict(_) | Value::Tuple(_)
        );
        if let Value::PyObject(h) = &lv {
            if !(matches!(op, BinOp::In | BinOp::NotIn) && arrow_container) {
                return crate::interpreter::py_interop::py_binop(h, op, &rv);
            }
        }
        if let Value::PyObject(h) = &rv {
            return crate::interpreter::py_interop::py_rbinop(h, op, &lv);
        }
        match op {
            BinOp::RefEq => return Ok(Value::Bool(self.values_ref_eq(&lv, &rv)?)),
            // ⚠ `==` / `!=` は**数値の昇格ラティスを先に通す**（B2-b）。`values_eq` 自体は
            //    型厳密なので、ここで昇格しないと `1 == 1.0` が False になる。
            //    昇格は算術・大小比較（`scalar_binop`）が int と float の組で行っているのと同じ規則で、
            //    「式としての演算子はキャストする／値の等値は厳密」という二層に分けてある。
            BinOp::Eq => return Ok(Value::Bool(self.values_eq_expr(&lv, &rv)?)),
            BinOp::NotEq => return Ok(Value::Bool(!self.values_eq_expr(&lv, &rv)?)),
            // ⚠ `apply_binop` は `&self` なので `__hash__` / `__eq__` を回せない。
            //    ディスパッチが要る形は `apply_binop_dyn` が先に処理する。
            BinOp::In => return Ok(Value::Bool(self.contains_value(&lv, &rv)?)),
            BinOp::NotIn => return Ok(Value::Bool(!self.contains_value(&lv, &rv)?)),
            _ => {}
        }
        if let Some(r) = scalar_binop(op, &lv, &rv) {
            return r;
        }
        if let Some(v) = self.container_binop(op, &lv, &rv)? {
            return Ok(v);
        }
        Err(format!(
            "TypeError: unsupported operand types for `{op:?}`: {} and {}",
            self.type_name(&lv),
            self.type_name(&rv)
        ))
    }
}
