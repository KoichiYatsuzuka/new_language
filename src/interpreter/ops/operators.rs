// ops/operators.rs — 単項・二項演算子の適用と真偽値/文字列評価: apply_unary(_dyn) / apply_binop(_dyn) / eval_truthy / display_str。

use {
    std::rc::Rc,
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

/// `set` / `frozenset` の要素（どちらでもなければ `None`）。集合の演算子・比較・メソッドの引数が使う（タスク 3-1）。
pub(crate) fn set_like_items(v: &Value) -> Option<Vec<Value>> {
    match v {
        Value::Set(s) => Some(s.borrow().to_vec()),
        Value::FrozenSet(s) => Some(s.to_vec()),
        _ => None,
    }
}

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
    fn percent_args(rv: &Value) -> Vec<Value> {
        match rv {
            Value::Tuple(t) => t.all_values().to_vec(),
            other => vec![other.clone()],
        }
    }

    /// `%` の右辺が写像か（CPython の `PyMapping_Check`: `__getitem__` を持つ。tuple と str は除く）。写像なら余った引数を
    /// エラーにしない（CPython の `"x" % [1]` は `'x'`・`percent_format` の `mapping`）。
    fn percent_rhs_is_mapping(rv: &Value) -> bool {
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
    /// - 文字列連結: `+`（str + str）
    /// - 比較: `==`, `!=`, `<`, `>`, `<=`, `>=`
    /// - ビット演算: `&`, `|`, `^`, `<<`, `>>`（int のみ）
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
        match (op, &lv, &rv) {
            // セット演算（算術演算より先にチェック）。`set` と `frozenset` はどう組んでもよく、結果は**左の種類**
            // （`frozenset | set` は frozenset・CPython と同じ・タスク 3-1）。
            (BinOp::BitOr | BinOp::BitAnd | BinOp::Sub | BinOp::BitXor, l, r)
                if set_like_items(l).is_some() && set_like_items(r).is_some() =>
            {
                let a = set_like_items(l).expect("guarded");
                let b = set_like_items(r).expect("guarded");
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
                    _ => {
                        let mut out = self.filter_by_membership(&a, &b, false)?;
                        for v in &b {
                            if !self.contains_eq(&a, v)? {
                                out.push(v.clone());
                            }
                        }
                        out
                    }
                };
                Ok(if matches!(l, Value::FrozenSet(_)) {
                    Value::FrozenSet(crate::interpreter::ShRc::new(result.into()))
                } else {
                    Value::Set(crate::interpreter::SetRef::new(result.into()))
                })
            }
            // 集合の大小比較は包含関係（`a <= b` は部分集合・`a < b` は真部分集合・CPython と同じ・タスク 3-1）。
            (BinOp::Lt | BinOp::LtEq | BinOp::Gt | BinOp::GtEq, l, r)
                if set_like_items(l).is_some() && set_like_items(r).is_some() =>
            {
                let a = set_like_items(l).expect("guarded");
                let b = set_like_items(r).expect("guarded");
                Ok(Value::Bool(match op {
                    BinOp::LtEq => self.all_contained(&a, &b)?,
                    BinOp::Lt => a.len() < b.len() && self.all_contained(&a, &b)?,
                    BinOp::GtEq => self.all_contained(&b, &a)?,
                    _ => a.len() > b.len() && self.all_contained(&b, &a)?,
                }))
            }
            // 包含検査 `in` / `not in`
            (BinOp::In, item, Value::List(lst)) => {
                Ok(Value::Bool(lst.borrow().with_slice(|xs| self.contains_eq(xs, item))?))
            }
            (BinOp::In, item, Value::FrozenList { state, layout }) => {
                let st = state.borrow();
                let items: Vec<Value> =
                    (0..st.len).map(|i| layout.reconstruct_item(&st.data, i)).collect();
                Ok(Value::Bool(self.contains_eq(&items, item)?))
            }
            (BinOp::In, item, Value::Set(s)) => {
                Ok(Value::Bool(self.set_contains(&s.borrow(), item)?))
            }
            (BinOp::In, item, Value::FrozenSet(s)) => Ok(Value::Bool(self.set_contains(s, item)?)),
            (BinOp::In, Value::Str(sub), Value::Str(s)) => {
                Ok(Value::Bool(s.contains(&**sub)))
            }
            // バイト列（3-1・Python と同じ）: 部分列か、0〜255 の整数がバイトとして含まれるか
            (BinOp::In, Value::Bytes(sub), Value::Bytes(s)) => Ok(Value::Bool(bytes_contains(s, sub))),
            (BinOp::In, Value::Int(n), Value::Bytes(s)) => Ok(Value::Bool(s.contains(&byte_of(*n)?))),
            // ⚠ キーにできない値の包含検査は `false` ではなく**エラー**（B1-a）。
            // ⚠ `apply_binop` は `&self` なので `__hash__` / `__eq__` を回せない。
            //    ⇒ 純粋な経路で引く。ディスパッチが要る形は `apply_binop_dyn` が先に処理する。
            (BinOp::In, item, Value::Dict(d)) => {
                Ok(Value::Bool(Self::dict_get_pure(&d.borrow(), item)?.is_some()))
            }
            (BinOp::In, item, Value::Tuple(t)) => {
                Ok(Value::Bool(self.contains_eq(t.all_values(), item)?))
            }
            (BinOp::NotIn, item, Value::List(lst)) => {
                Ok(Value::Bool(!lst.borrow().with_slice(|xs| self.contains_eq(xs, item))?))
            }
            (BinOp::NotIn, item, Value::FrozenList { state, layout }) => {
                let st = state.borrow();
                let items: Vec<Value> =
                    (0..st.len).map(|i| layout.reconstruct_item(&st.data, i)).collect();
                Ok(Value::Bool(!self.contains_eq(&items, item)?))
            }
            (BinOp::NotIn, item, Value::Set(s)) => {
                Ok(Value::Bool(!self.set_contains(&s.borrow(), item)?))
            }
            (BinOp::NotIn, item, Value::FrozenSet(s)) => Ok(Value::Bool(!self.set_contains(s, item)?)),
            (BinOp::NotIn, Value::Str(sub), Value::Str(s)) => {
                Ok(Value::Bool(!s.contains(&**sub)))
            }
            (BinOp::NotIn, Value::Bytes(sub), Value::Bytes(s)) => Ok(Value::Bool(!bytes_contains(s, sub))),
            (BinOp::NotIn, Value::Int(n), Value::Bytes(s)) => Ok(Value::Bool(!s.contains(&byte_of(*n)?))),
            (BinOp::NotIn, item, Value::Dict(d)) => {
                Ok(Value::Bool(Self::dict_get_pure(&d.borrow(), item)?.is_none()))
            }
            (BinOp::NotIn, item, Value::Tuple(t)) => {
                Ok(Value::Bool(!self.contains_eq(t.all_values(), item)?))
            }
            // bytes の包含（タスク 3-1）: 0〜255 の int か、部分列の bytes。文言は CPython と同じ。
            (BinOp::In | BinOp::NotIn, item, Value::Bytes(hay)) => {
                let found = match item {
                    Value::Int(n) => {
                        if !(0..=255).contains(n) {
                            return Err("ValueError: byte must be in range(0, 256)".to_string());
                        }
                        hay.contains(&(*n as u8))
                    }
                    Value::Bytes(needle) => {
                        needle.is_empty() || hay.windows(needle.len()).any(|w| w == &needle[..])
                    }
                    other => {
                        return Err(format!(
                            "TypeError: a bytes-like object is required, not '{}'",
                            self.type_name(other)
                        ))
                    }
                };
                Ok(Value::Bool(found == matches!(op, BinOp::In)))
            }
            (BinOp::In, _, rv) => Err(format!(
                "TypeError: argument of type '{}' is not iterable",
                self.type_name(rv)
            )),
            (BinOp::NotIn, _, rv) => Err(format!(
                "TypeError: argument of type '{}' is not iterable",
                self.type_name(rv)
            )),
            // 算術演算
            // int の加減乗冪とシフトは 64 bit に入らなければ `OverflowError`（open_bugs.md の #22・以前は折り返した）
            (BinOp::Add, Value::Int(a), Value::Int(b)) => a.checked_add(*b).map(Value::Int).ok_or_else(|| super::int_overflow(0)),
            (BinOp::Add, Value::Float(a), Value::Float(b)) => Ok(Value::Float(*a + *b)),
            (BinOp::Add, Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 + *b)),
            (BinOp::Add, Value::Float(a), Value::Int(b)) => Ok(Value::Float(*a + *b as f64)),
            (BinOp::Add, Value::Str(a), Value::Str(b)) => Ok(Value::Str(super::text::concat2(a, b))),
            // ── bytes（タスク 3-1）: 連結・繰り返し・包含・大小（辞書順）。文言は CPython と同じ ──
            (BinOp::Add, Value::Bytes(a), Value::Bytes(b)) => Ok(Value::Bytes([&a[..], &b[..]].concat().into())),
            (BinOp::Add, Value::Bytes(_), other) => {
                Err(format!("TypeError: can't concat {} to bytes", self.type_name(other)))
            }
            (BinOp::Mul, Value::Bytes(b), Value::Int(n)) | (BinOp::Mul, Value::Int(n), Value::Bytes(b)) => {
                Ok(Value::Bytes(b.repeat((*n).max(0) as usize).into()))
            }
            (BinOp::Lt, Value::Bytes(a), Value::Bytes(b)) => Ok(Value::Bool(a < b)),
            (BinOp::Gt, Value::Bytes(a), Value::Bytes(b)) => Ok(Value::Bool(a > b)),
            (BinOp::LtEq, Value::Bytes(a), Value::Bytes(b)) => Ok(Value::Bool(a <= b)),
            (BinOp::GtEq, Value::Bytes(a), Value::Bytes(b)) => Ok(Value::Bool(a >= b)),
            // `Code + Code` — 行の連結（設計書 §1.2 / タスク 2-10）。
            // ⚠ 新しい `Code` を作る（左辺を壊さない）。`str` / `list` の連結と同じ。
            (BinOp::Add, Value::Code(a), Value::Code(b)) => {
                Ok(Value::Code(crate::interpreter::value::ShRc::new(crate::meta_expand::code_concat(a, b))))
            }
            // str * int / int * str → repeat
            (BinOp::Mul, Value::Str(s), Value::Int(n)) => {
                Ok(Value::str(s.repeat((*n).max(0) as usize)))
            }
            (BinOp::Mul, Value::Int(n), Value::Str(s)) => {
                Ok(Value::str(s.repeat((*n).max(0) as usize)))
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
                Ok(Value::List(crate::interpreter::ListRef::from_data(out)))
            }
            (BinOp::Add, Value::Tuple(a), Value::Tuple(b)) => {
                let mut vals = a.all_values().to_vec();
                vals.extend(b.all_values().iter().cloned());
                Ok(self.vm_build_tuple(vals))
            }
            // ⚠ 繰り返し回数の**負数・0 は空**（`str` の `.max(0)` と同じ・Python も同じ）。
            (BinOp::Mul, Value::List(l), Value::Int(n))
            | (BinOp::Mul, Value::Int(n), Value::List(l)) => {
                let src = l.borrow();
                let times = (*n).max(0) as usize;
                // ⚠ 結果の配列の種類は元と同じ（D-16）
                let mut out = src.empty_like(src.len() * times);
                for _ in 0..times {
                    out.extend(src.iter_values());
                }
                Ok(Value::List(crate::interpreter::ListRef::from_data(out)))
            }
            (BinOp::Mul, Value::Tuple(t), Value::Int(n))
            | (BinOp::Mul, Value::Int(n), Value::Tuple(t)) => {
                let src = t.all_values();
                let times = (*n).max(0) as usize;
                let mut vals: Vec<Value> = Vec::with_capacity(src.len() * times);
                for _ in 0..times {
                    vals.extend(src.iter().cloned());
                }
                Ok(self.vm_build_tuple(vals))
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
                let result = percent_format(fmt, &Self::percent_args(rv), mapping, &mut text_of)?;
                Ok(Value::str(result))
            }
            (BinOp::Sub, Value::Int(a), Value::Int(b)) => a.checked_sub(*b).map(Value::Int).ok_or_else(|| super::int_overflow(1)),
            (BinOp::Sub, Value::Float(a), Value::Float(b)) => Ok(Value::Float(*a - *b)),
            (BinOp::Sub, Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 - *b)),
            (BinOp::Sub, Value::Float(a), Value::Int(b)) => Ok(Value::Float(*a - *b as f64)),
            (BinOp::Mul, Value::Int(a), Value::Int(b)) => a.checked_mul(*b).map(Value::Int).ok_or_else(|| super::int_overflow(2)),
            (BinOp::Mul, Value::Float(a), Value::Float(b)) => Ok(Value::Float(*a * *b)),
            (BinOp::Mul, Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 * *b)),
            (BinOp::Mul, Value::Float(a), Value::Int(b)) => Ok(Value::Float(*a * *b as f64)),
            (BinOp::Div, Value::Int(a), Value::Int(b)) => {
                if *b == 0 {
                    return Err(format!("ZeroDivisionError: {}", super::ZERO_DIV_MESSAGES[0]));
                }
                Ok(Value::Float(*a as f64 / *b as f64))
            }
            (BinOp::Div, Value::Float(a), Value::Float(b)) => Ok(Value::Float(*a / *b)),
            (BinOp::Div, Value::Int(a), Value::Float(b)) => Ok(Value::Float(*a as f64 / *b)),
            (BinOp::Div, Value::Float(a), Value::Int(b)) => Ok(Value::Float(*a / *b as f64)),
            (BinOp::FloorDiv, Value::Int(a), Value::Int(b)) => {
                if *b == 0 {
                    return Err(format!("ZeroDivisionError: {}", super::ZERO_DIV_MESSAGES[1]));
                }
                super::py_floor_div(*a, *b).map(Value::Int).ok_or_else(|| super::int_overflow(5))
            }
            (BinOp::Mod, Value::Int(a), Value::Int(b)) => {
                if *b == 0 {
                    return Err(format!("ZeroDivisionError: {}", super::ZERO_DIV_MESSAGES[2]));
                }
                Ok(Value::Int(super::py_mod(*a, *b)))
            }
            // float の `//` / `%`（int との混在は float へ寄せる・CPython の `CONVERT_TO_DOUBLE`）。
            // 計算は `ops::py_float_div_mod`（CPython の `_float_div_mod`）。文言も CPython 3.12 に合わせる。
            (BinOp::FloorDiv | BinOp::Mod, Value::Float(_) | Value::Int(_), Value::Float(_) | Value::Int(_))
                if matches!(lv, Value::Float(_)) || matches!(rv, Value::Float(_)) =>
            {
                let as_f = |v: &Value| match v {
                    Value::Float(f) => *f,
                    Value::Int(i) => *i as f64,
                    _ => unreachable!("guarded by the pattern"),
                };
                let (a, b) = (as_f(&lv), as_f(&rv));
                if b == 0.0 {
                    let kind = if matches!(op, BinOp::FloorDiv) { 3 } else { 4 };
                    return Err(format!("ZeroDivisionError: {}", super::ZERO_DIV_MESSAGES[kind]));
                }
                let (q, m) = super::py_float_div_mod(a, b);
                Ok(Value::Float(if matches!(op, BinOp::FloorDiv) { q } else { m }))
            }
            (BinOp::Pow, Value::Int(a), Value::Int(b)) => {
                if *b >= 0 {
                    super::int_pow(*a, *b).map(Value::Int).ok_or_else(|| super::int_overflow(3))
                } else {
                    Ok(Value::Float((*a as f64).powi(*b as i32)))
                }
            }
            (BinOp::Pow, Value::Float(a), Value::Float(b)) => Ok(Value::Float(a.powf(*b))),
            (BinOp::Pow, Value::Int(a), Value::Float(b)) => Ok(Value::Float((*a as f64).powf(*b))),
            (BinOp::Pow, Value::Float(a), Value::Int(b)) => Ok(Value::Float(a.powi(*b as i32))),
            // 比較演算
            // ⚠ `==` / `!=` は**数値の昇格ラティスを先に通す**（B2-b）。`values_eq` 自体は
            //    型厳密なので、ここで昇格しないと `1 == 1.0` が False になる。
            //    昇格は算術・大小比較が既に `(Int, Float)` のアームで行っているのと同じ規則で、
            //    「式としての演算子はキャストする／値の等値は厳密」という二層に分けてある。
            (BinOp::Eq, _, _) => Ok(Value::Bool(self.values_eq_expr(&lv, &rv)?)),
            (BinOp::RefEq, _, _) => Ok(Value::Bool(self.values_ref_eq(&lv, &rv)?)),
            (BinOp::NotEq, _, _) => Ok(Value::Bool(!self.values_eq_expr(&lv, &rv)?)),
            (BinOp::Lt, Value::Int(a), Value::Int(b)) => Ok(Value::Bool(*a < *b)),
            (BinOp::Lt, Value::Float(a), Value::Float(b)) => Ok(Value::Bool(*a < *b)),
            (BinOp::Lt, Value::Int(a), Value::Float(b)) => Ok(Value::Bool((*a as f64) < *b)),
            (BinOp::Lt, Value::Float(a), Value::Int(b)) => Ok(Value::Bool(*a < (*b as f64))),
            (BinOp::Gt, Value::Int(a), Value::Int(b)) => Ok(Value::Bool(*a > *b)),
            (BinOp::Gt, Value::Float(a), Value::Float(b)) => Ok(Value::Bool(*a > *b)),
            (BinOp::Gt, Value::Int(a), Value::Float(b)) => Ok(Value::Bool((*a as f64) > *b)),
            (BinOp::Gt, Value::Float(a), Value::Int(b)) => Ok(Value::Bool(*a > (*b as f64))),
            (BinOp::LtEq, Value::Int(a), Value::Int(b)) => Ok(Value::Bool(*a <= *b)),
            (BinOp::LtEq, Value::Float(a), Value::Float(b)) => Ok(Value::Bool(*a <= *b)),
            (BinOp::GtEq, Value::Int(a), Value::Int(b)) => Ok(Value::Bool(*a >= *b)),
            (BinOp::GtEq, Value::Float(a), Value::Float(b)) => Ok(Value::Bool(*a >= *b)),
            // ── タスク #18: 静的型検査と実行時の食い違いを解消する ──
            // 型検査の `ordered_comparable`（[type_check/binop.rs]）は `<` `>` `<=` `>=` の
            // **すべて**について `(Int,Float)` / `(Float,Int)` / `(Str,Str)` を許可している。
            // ところが実行時は `<` `>` の混在アームと int/float 同士しか実装しておらず、
            // `i <= f` や `"a" < "b"` が「検査は通るのに実行時 TypeError」になっていた。
            // 検査器側の許可リストを仕様とみなし、実行時をそれに合わせる。
            (BinOp::LtEq, Value::Int(a), Value::Float(b)) => Ok(Value::Bool((*a as f64) <= *b)),
            (BinOp::LtEq, Value::Float(a), Value::Int(b)) => Ok(Value::Bool(*a <= (*b as f64))),
            (BinOp::GtEq, Value::Int(a), Value::Float(b)) => Ok(Value::Bool((*a as f64) >= *b)),
            (BinOp::GtEq, Value::Float(a), Value::Int(b)) => Ok(Value::Bool(*a >= (*b as f64))),
            // 文字列同士の順序比較（辞書順）。
            (BinOp::Lt, Value::Str(a), Value::Str(b)) => Ok(Value::Bool(a < b)),
            (BinOp::Gt, Value::Str(a), Value::Str(b)) => Ok(Value::Bool(a > b)),
            (BinOp::LtEq, Value::Str(a), Value::Str(b)) => Ok(Value::Bool(a <= b)),
            (BinOp::GtEq, Value::Str(a), Value::Str(b)) => Ok(Value::Bool(a >= b)),
            // uint 算術・比較。⚠ 型検査は `uint` の被演算子を `int` にする（#1）ので、ここへ来るのはフラグを付けられない形だけ。
            // 0 未満・64 ビットを超える結果は黙って折り返さず `OverflowError`（open_bugs.md #62）。
            (BinOp::Add, Value::UInt(a), Value::UInt(b)) => a.checked_add(*b).map(Value::UInt).ok_or_else(|| uint_overflow("+")),
            (BinOp::Sub, Value::UInt(a), Value::UInt(b)) => a.checked_sub(*b).map(Value::UInt).ok_or_else(|| uint_overflow("-")),
            (BinOp::Mul, Value::UInt(a), Value::UInt(b)) => a.checked_mul(*b).map(Value::UInt).ok_or_else(|| uint_overflow("*")),
            (BinOp::Div, Value::UInt(a), Value::UInt(b)) => {
                if *b == 0 {
                    return Err("ZeroDivisionError: division by zero".to_string());
                }
                Ok(Value::UInt(*a / *b))
            }
            (BinOp::FloorDiv, Value::UInt(a), Value::UInt(b)) => {
                if *b == 0 {
                    return Err("ZeroDivisionError: integer division by zero".to_string());
                }
                Ok(Value::UInt(*a / *b))
            }
            (BinOp::Mod, Value::UInt(a), Value::UInt(b)) => {
                if *b == 0 {
                    return Err("ZeroDivisionError: modulo by zero".to_string());
                }
                Ok(Value::UInt(*a % *b))
            }
            (BinOp::Lt, Value::UInt(a), Value::UInt(b)) => Ok(Value::Bool(*a < *b)),
            (BinOp::LtEq, Value::UInt(a), Value::UInt(b)) => Ok(Value::Bool(*a <= *b)),
            (BinOp::Gt, Value::UInt(a), Value::UInt(b)) => Ok(Value::Bool(*a > *b)),
            (BinOp::GtEq, Value::UInt(a), Value::UInt(b)) => Ok(Value::Bool(*a >= *b)),
            (BinOp::BitAnd, Value::UInt(a), Value::UInt(b)) => Ok(Value::UInt(*a & *b)),
            (BinOp::BitOr, Value::UInt(a), Value::UInt(b)) => Ok(Value::UInt(*a | *b)),
            (BinOp::BitXor, Value::UInt(a), Value::UInt(b)) => Ok(Value::UInt(*a ^ *b)),
            (BinOp::LShift, Value::UInt(a), Value::UInt(b)) => match u32::try_from(*b) {
                Ok(s) if s < 64 && (*a << s) >> s == *a => Ok(Value::UInt(*a << s)),
                _ if *a == 0 => Ok(Value::UInt(0)),
                _ => Err(uint_overflow("<<")),
            },
            (BinOp::RShift, Value::UInt(a), Value::UInt(b)) => Ok(Value::UInt(if *b >= 64 { 0 } else { *a >> *b })),
            // ビット演算（int のみ対応）
            (BinOp::BitAnd, Value::Int(a), Value::Int(b)) => Ok(Value::Int(*a & *b)),
            (BinOp::BitOr, Value::Int(a), Value::Int(b)) => Ok(Value::Int(*a | *b)),
            (BinOp::BitXor, Value::Int(a), Value::Int(b)) => Ok(Value::Int(*a ^ *b)),
            (BinOp::LShift | BinOp::RShift, Value::Int(_), Value::Int(b)) if *b < 0 => Err(super::negative_shift()),
            (BinOp::LShift, Value::Int(a), Value::Int(b)) => super::int_shl(*a, *b).map(Value::Int).ok_or_else(|| super::int_overflow(4)),
            (BinOp::RShift, Value::Int(a), Value::Int(b)) => Ok(Value::Int(super::int_shr(*a, *b))),
            // 複素数算術（complex との加減乗除）
            (BinOp::Add, Value::Complex(r1, i1), Value::Complex(r2, i2)) => {
                Ok(Value::Complex(r1 + r2, i1 + i2))
            }
            (BinOp::Sub, Value::Complex(r1, i1), Value::Complex(r2, i2)) => {
                Ok(Value::Complex(r1 - r2, i1 - i2))
            }
            (BinOp::Mul, Value::Complex(r1, i1), Value::Complex(r2, i2)) => {
                Ok(Value::Complex(r1 * r2 - i1 * i2, r1 * i2 + i1 * r2))
            }
            (BinOp::Div, Value::Complex(r1, i1), Value::Complex(r2, i2)) => {
                let denom = r2 * r2 + i2 * i2;
                if denom == 0.0 {
                    return Err("ZeroDivisionError: complex division by zero".to_string());
                }
                Ok(Value::Complex(
                    (r1 * r2 + i1 * i2) / denom,
                    (i1 * r2 - r1 * i2) / denom,
                ))
            }
            // complex と scalar の混合
            (BinOp::Add, Value::Complex(re, im), Value::Float(s)) => {
                Ok(Value::Complex(re + s, *im))
            }
            (BinOp::Add, Value::Float(s), Value::Complex(re, im)) => {
                Ok(Value::Complex(s + re, *im))
            }
            (BinOp::Add, Value::Complex(re, im), Value::Int(n)) => {
                Ok(Value::Complex(re + *n as f64, *im))
            }
            (BinOp::Add, Value::Int(n), Value::Complex(re, im)) => {
                Ok(Value::Complex(*n as f64 + re, *im))
            }
            (BinOp::Sub, Value::Complex(re, im), Value::Float(s)) => {
                Ok(Value::Complex(re - s, *im))
            }
            // ⚠ 虚部は `0.0 - im`（`-im` ではない）。CPython は実数を `complex(s, 0.0)` にして成分ごとに引くので、
            //   `1.5 - 0j` の虚部は `0.0 - 0.0` = `+0.0`（`-im` だと `-0.0` になり `(1.5-0j)` と出る・タスク 1-5 で実測）。
            (BinOp::Sub, Value::Float(s), Value::Complex(re, im)) => {
                Ok(Value::Complex(s - re, 0.0 - im))
            }
            (BinOp::Sub, Value::Complex(re, im), Value::Int(n)) => {
                Ok(Value::Complex(re - *n as f64, *im))
            }
            (BinOp::Sub, Value::Int(n), Value::Complex(re, im)) => {
                Ok(Value::Complex(*n as f64 - re, 0.0 - im))
            }
            (BinOp::Mul, Value::Complex(re, im), Value::Float(s)) => {
                Ok(Value::Complex(re * s, im * s))
            }
            (BinOp::Mul, Value::Float(s), Value::Complex(re, im)) => {
                Ok(Value::Complex(s * re, s * im))
            }
            (BinOp::Mul, Value::Complex(re, im), Value::Int(n)) => {
                let ns = *n as f64;
                Ok(Value::Complex(re * ns, im * ns))
            }
            (BinOp::Mul, Value::Int(n), Value::Complex(re, im)) => {
                let ns = *n as f64;
                Ok(Value::Complex(ns * re, ns * im))
            }
            (BinOp::Div, Value::Complex(re, im), Value::Float(s)) => {
                if *s == 0.0 {
                    return Err("ZeroDivisionError: complex division by zero".to_string());
                }
                Ok(Value::Complex(re / s, im / s))
            }
            (BinOp::Div, Value::Float(s), Value::Complex(re, im)) => {
                let denom = re * re + im * im;
                if denom == 0.0 {
                    return Err("ZeroDivisionError: complex division by zero".to_string());
                }
                Ok(Value::Complex(s * re / denom, -s * im / denom))
            }
            (BinOp::Div, Value::Complex(re, im), Value::Int(n)) => {
                let ns = *n as f64;
                if ns == 0.0 {
                    return Err("ZeroDivisionError: complex division by zero".to_string());
                }
                Ok(Value::Complex(re / ns, im / ns))
            }
            (BinOp::Div, Value::Int(n), Value::Complex(re, im)) => {
                let ns = *n as f64;
                let denom = re * re + im * im;
                if denom == 0.0 {
                    return Err("ZeroDivisionError: complex division by zero".to_string());
                }
                Ok(Value::Complex(ns * re / denom, -ns * im / denom))
            }
            _ => Err(format!(
                "TypeError: unsupported operand types for `{op:?}`: {} and {}",
                self.type_name(&lv),
                self.type_name(&rv)
            )),
        }
    }

}

/// `sub` が `s` の部分列か（`b"bc" in b"abc"`・3-1）。空の列はどこにでも含まれる（Python と同じ）。
fn bytes_contains(s: &[u8], sub: &[u8]) -> bool {
    sub.is_empty() || s.windows(sub.len()).any(|w| w == sub)
}

/// バイトとして扱う整数（0〜255。範囲外は Python と同じく ValueError・3-1）。
pub(crate) fn byte_of(n: i64) -> Result<u8, String> {
    u8::try_from(n).map_err(|_| format!("ValueError: byte must be in range(0, 256), not {n}"))
}

/// `uint` どうしの演算の結果が `uint`（0 以上 2^64 未満）に入らない（open_bugs.md #62・黙って折り返さない）。
#[cold]
fn uint_overflow(op: &str) -> String {
    format!("OverflowError: the result of `{op}` does not fit in `uint` (0 to 2^64-1)")
}
