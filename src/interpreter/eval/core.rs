// eval/core.rs — 式評価のコア: eval 本体のディスパッチと、トレイトアクセス・属性・スライス・二項演算・match 式の評価。

use crate::ast::Resolution;
use {
    crate::ast::{BinOp, Expr},
    crate::interpreter::{
        DictData,
        Interpreter, SliceValue, TupleData, Value,
        RAISE_SENTINEL,
    },
};
use super::*;

impl Interpreter {
    /// `expr mustbe T` の動的型検査本体（#16 段階(b)(ii)）。
    ///
    /// 一致すれば値をそのまま返し、不一致なら位置付きの TypeError を送出する。数だけは、静的な型どおりの値に変えて返す
    /// （[`Self::mustbe_num`]）。
    /// **ツリーウォーク（`Expr::MustBe` アーム）と VM（`Op::MustBe`）が共有する**ので、
    /// 両経路の意味論が構造的に一致する（コピーではなく同一コード）。
    pub(crate) fn mustbe_check(
        &mut self,
        val: Value,
        guard_type: &str,
        span: &dyn std::fmt::Display,
    ) -> Result<Value, String> {
        if let Some(n) = self.mustbe_num(&val, guard_type) {
            return n;
        }
        // ⚠ 以前は `[` より前の名前だけで照らしたので、`Box[int]` の値が `mustbe Box[str]` を通り、`1 mustbe Option[int]` は必ず
        //   失敗した（open_bugs.md の #106）
        if self.value_matches_type_ann(&val, guard_type) {
            return Ok(val);
        }
        // `new_type` の値は元の型でもある（open_bugs.md の #91）。元が組み込みの型なら値の部分を、クラスならそのまま返す
        // （クラスの値は呼び出し元と共有しているので写さない。親の型の所へ入れるときは型検査のフラグが値の部分にする）。`Self` はメソッドの
        // クラスちょうどを指す（`new_type` に写したメソッドでは新しい型）ので、値の部分にする
        if let Value::Instance(inst) = &val {
            if inst.borrow().class().is_user_new_type() {
                match self.new_type_steps_into(inst, guard_type) {
                    Some(n) if n == 0 || guard_type == "Self" => return self.new_type_value(val, n),
                    Some(_) => return Ok(val),
                    None => {}
                }
            }
        }
        let actual = self.type_name_of(&val);
        let guard_type = &*crate::module_path::shown_type(guard_type);
        // 名前が同じ別のクラス（モジュールの `V` と本体の `V`・known_bugs.md #30）。クラスの名前は修飾しない（利用者の決定）
        // ので、`expected `V`, got `V`` だけでは分からない。どこで定義したクラスかを添える。
        let same_name_note = match &val {
            Value::Instance(inst) if [actual.as_str(), &inst.borrow().class().name].contains(&guard_type) => match inst.borrow().class().module_name.as_deref() {
                Some(m) => format!(" (another class of the same name, defined in module `{m}`)"),
                None => " (another class of the same name, defined in the main program)".to_string(),
            },
            _ => String::new(),
        };
        let msg = format!(
            "TypeError: mustbe assertion failed at {}: expected `{}`, got `{}`{}",
            span, guard_type, actual, same_name_note
        );
        if let Some(raised) = self.make_internal_raised_error(&msg) {
            self.current_exception = Some(raised);
            Err(RAISE_SENTINEL.to_string())
        } else {
            Err(msg)
        }
    }

    /// `mustbe` の数の変換（open_bugs.md #138・2026-12-23 の利用者の決定）: `int` を求めた所の `uint` は `int` に、`float` を求めた所の
    /// `int` / `uint` は `float` にする。変換しない組は `None`（型の照合へ）。C の幅つきの型（`int32` / `float64` …）は基底の型と同じ。
    ///
    /// `uint` を求めた所の `int` は `uint` にし、負の数は `uint(n)` と同じ `OverflowError`（open_bugs.md #140・以前は負の数をそのまま通した）。
    ///
    /// 例: `uint(5) mustbe int` → `5`（`int`）・`3 mustbe float` → `3.0`・`True mustbe float` → `None`（`bool` は数とみなさず `TypeError`）
    /// ⚠ `int` に収まらない `uint` は `OverflowError`（[`Self::uint_to_int`]）。`float` は組み込みの `float(n)` と同じ丸め。
    /// ⚠ `is` は変換しない（`3 is float` は偽のまま）。
    fn mustbe_num(&self, val: &Value, guard_type: &str) -> Option<Result<Value, String>> {
        match (val, crate::ast::c_abi_base_type(guard_type).unwrap_or(guard_type)) {
            (Value::UInt(_), "int") => Some(self.uint_to_int(val.clone())),
            (Value::Int(n), "float") => Some(Ok(Value::Float(*n as f64))),
            (Value::UInt(n), "float") => Some(Ok(Value::Float(*n as f64))),
            (Value::Int(n), "uint") => Some(Self::int_to_uint(*n)),
            _ => None,
        }
    }

    /// `int` を `uint` にする（`uint(n)` と `mustbe uint`）。負の数は `uint` に入らない（open_bugs.md #62・以前の `uint(n)` は黙って `2**64 + n` に
    /// 折り返した。定数なら静的なエラー）。
    pub(crate) fn int_to_uint(n: i64) -> Result<Value, String> {
        u64::try_from(n).map(Value::UInt).map_err(|_| format!("OverflowError: can't convert negative int to uint ({n})"))
    }

    /// VM: リテラルから List を構築する（`Expr::List` と同一意味論）。
    pub(crate) fn vm_build_list(&self, vals: Vec<Value>) -> Value {
        Value::List(crate::interpreter::ListRef::new(vals))
    }

    /// VM: リテラルから Tuple を構築する（`Expr::Tuple` と同一）。
    pub(crate) fn vm_build_tuple(&self, vals: Vec<Value>) -> Value {
        Value::Tuple(crate::interpreter::ShRc::new(TupleData::new(vals)))
    }

    /// VM: リテラルから Set を構築する（`Expr::Set` と同一・`set_insert` で重複排除）。
    ///
    /// ⚠ `Result` を返すのは `set_insert` が `values_eq` を通るため（B2-a）。
    pub(crate) fn vm_build_set(&self, vals: Vec<Value>) -> Result<Value, String> {
        let mut out: crate::interpreter::SetData = Default::default();
        for v in vals {
            set_insert(&mut out, v, self)?;
        }
        Ok(Value::Set(crate::interpreter::SetRef::new(out.into())))
    }

    /// VM: リテラルから Dict を構築する（`Expr::Dict` と同一）。`flat` は `[k0,v0,k1,v1,..]`。
    ///
    /// ⚠ `Result` を返すのは、**キーにできない値を黙って捨てないため**（B1-a）。
    /// ツリーウォーク側（`Expr::Dict`）と同じエラーになる必要がある。
    pub(crate) fn vm_build_dict(&mut self, flat: Vec<Value>) -> Result<Value, String> {
        self.vm_build_dict_keeping(flat, None)
    }

    /// [`Self::vm_build_dict`] で、`keep` 番目の値は写さずに入れる（ほかに持ち主がいないと分かっている値・`Op::BuildDictOver`）。
    pub(crate) fn vm_build_dict_keeping(&mut self, flat: Vec<Value>, keep: Option<usize>) -> Result<Value, String> {
        // ⚠ `&mut self` なのは `dict_set` が `__hash__` / `__eq__` を回すため（B1-c）。
        let d = crate::interpreter::DictRef::new(DictData::new("Any".to_string(), "Any".to_string()));
        let mut it = flat.into_iter();
        let mut at = 0;
        while let (Some(k), Some(v)) = (it.next(), it.next()) {
            self.dict_put(&d, k, v, keep == Some(at))?;
            at += 1;
        }
        Ok(Value::Dict(d))
    }

    /// 列リテラル（`list` / `set` / `tuple`）の要素を評価して並べる。
    ///
    /// `*other` は**展開元の全要素をその位置に**挿入する。
    /// ⚠ 展開の規則は呼び出し引数の `*` と同じ（`drain_iterable` を通す）ので、
    /// list / tuple / set / str / range / ジェネレータのどれでも展開できる。
    /// ⚠ ツリーウォークと VM（`Op::SeqExtend` → `vm_seq_extend`）で**同じ `drain_iterable`** を通す。
    pub(crate) fn eval_seq_entries(
        &mut self,
        entries: &[crate::ast::SeqEntry],
    ) -> Result<Vec<Value>, String> {
        let mut out = Vec::with_capacity(entries.len());
        for e in entries {
            match e {
                crate::ast::SeqEntry::Item(x) => out.push(self.eval(x)?),
                crate::ast::SeqEntry::Spread(x) => {
                    let v = self.eval(x)?;
                    out.extend(self.drain_iterable(v)?);
                }
            }
        }
        Ok(out)
    }

    /// VM: `Op::SeqExtend` の本体 — `src` の全要素を `dest`（リスト）へ追加する。
    ///
    /// ⚠ ツリーウォーク側（`eval_seq_entries`）と**同じ `drain_iterable`** を通すこと。
    /// 片方だけ広さを変えると VM と解釈で展開できる型がずれる。
    pub(crate) fn vm_seq_extend(&mut self, dest: &Value, src: Value) -> Result<(), String> {
        let Value::List(dl) = dest else {
            return Err(format!(
                "TypeError: internal: SeqExtend target must be a list, not '{}'",
                self.type_name(dest)
            ));
        };
        let items = self.drain_iterable(src)?;
        dl.borrow_mut().extend(items);
        Ok(())
    }

    /// VM: `Op::SeqFinish` の本体 — 蓄積したリストを目的の容器へ変換する。
    ///
    /// ⚠ `set` の重複排除は**展開したあと**に行う（`{*a, *b}` で重なっても 1 つになる）。
    /// ツリーウォーク側（`Expr::Set`）と同じ順序にすること。
    pub(crate) fn vm_seq_finish(&mut self, acc: Value, kind: u8) -> Result<Value, String> {
        let Value::List(l) = acc else {
            return Err("TypeError: internal: SeqFinish expects the accumulator list".to_string());
        };
        match kind {
            0 => Ok(Value::List(l)),
            1 => {
                let values = l.borrow().to_vec();
                Ok(Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(values))))
            }
            _ => {
                let raw = l.borrow().to_vec();
                let mut vals: crate::interpreter::SetData = Default::default();
                for v in raw {
                    set_insert(&mut vals, v, self)?;
                }
                Ok(Value::Set(crate::interpreter::SetRef::new(vals.into())))
            }
        }
    }

    /// VM: `Op::DictMerge` の本体 — `src` の全エントリを `dest` へ挿入する。
    ///
    /// `{a: 1, **b}` の `**b`。**後から来たキーが勝つ**（Python と同じ）。
    /// ⚠ ツリーウォーク側（`Expr::Dict` の `DictEntry::Spread`）と**同じエラー文言**に
    /// すること。片方だけ直すと VM と解釈で意味がずれる。
    pub(crate) fn vm_dict_merge(&mut self, dest: &Value, src: Value) -> Result<(), String> {
        let Value::Dict(dd) = dest else {
            return Err(format!(
                "TypeError: `**` in a dict literal expects a dict, not '{}'",
                self.type_name(dest)
            ));
        };
        let Value::Dict(sd) = src else {
            return Err(format!(
                "TypeError: `**` in a dict literal expects a dict, not '{}'",
                self.type_name(&src)
            ));
        };
        // ⚠ 借用を握ったまま `dict_set`（`__hash__`/`__eq__` を回す）を呼ぶと再入で落ちる。
        let pairs = sd.borrow().all_pairs();
        let dd = dd.clone();
        for (k, v) in pairs {
            self.dict_set(&dd, k, v)?;
        }
        Ok(())
    }

    /// 式（`Expr`）を評価して `Value` を返す。各バリアントを専用メソッドに委譲する薄いディスパッチャ。
    pub fn eval(&mut self, expr: &Expr) -> Result<Value, String> {
        // 親の型を期待する所へ入れる `new_type` の値は、値の部分を入れる（型検査の `as_base` のフラグ・VM の `NewTypeValue` と同じ・
        // object_memory_plan.md 2-9）
        if self.annotations.has_as_base() {
            if let Some(steps) = expr.node_id().and_then(|id| self.annotations.as_base_steps(id)) {
                let v = self.eval_read(expr)?;
                return self.new_type_value(v, steps);
            }
        }
        // 親の型を期待する所の、`new_type` の値かもしれない式（型検査の `maybe_base` のフラグ・VM の `NewTypeAsBase` と同じ・open_bugs.md #44）
        if let Some(list) = expr.node_id().and_then(|id| self.annotations.maybe_base(id)).map(str::to_string) {
            let v = self.eval_read(expr)?;
            return self.new_type_as_base(v, &list);
        }
        // `int` を期待する所に置いた `uint` の式・算術の `uint` の被演算子は `int` にする（型検査の `uint_to_int` のフラグ・VM の
        // `UIntToInt` と同じ・open_bugs.md #1）
        if expr.node_id().is_some_and(|id| self.annotations.is_uint_to_int(id)) {
            let v = self.eval_read(expr)?;
            return self.uint_to_int(v);
        }
        // `__cast__[T]` で変えてから渡す引数（型検査の `arg_casts` のフラグ・open_bugs.md #65 / #66）
        if let Some(method) = expr.node_id().and_then(|id| self.annotations.arg_cast(id)).map(str::to_string) {
            let v = self.eval_read(expr)?;
            return self.eval_method_call_evaled(v, &method, Vec::new());
        }
        self.eval_read(expr)
    }

    /// 型検査が `int` へのキャストのフラグを付けた `uint` の式の値を `int` にする（open_bugs.md #1・2026-12-13 の利用者の決定）。
    /// `int` の値はそのまま（`let u: uint = 5` は `int` の値を束縛する）。`i64` に収まらない `uint` は `OverflowError`
    /// （黙って負の数にしない）。⚠ 型検査が `uint` と見た式なので、ほかの種類の値は来ない。来たら `TypeError`。
    pub(crate) fn uint_to_int(&self, v: Value) -> Result<Value, String> {
        match v {
            Value::UInt(n) => i64::try_from(n)
                .map(Value::Int)
                .map_err(|_| format!("OverflowError: uint value {n} does not fit in int (64-bit)")),
            Value::Int(_) => Ok(v),
            other => Err(format!("TypeError: expected a uint value to use as int, got '{}'", self.type_name_of(&other))),
        }
    }

    /// [`Self::eval_plain`] に、絞り込んだ `Result` の読みの取り出し（open_bugs.md #31・VM の `Op::ResultInner` と同じ）を足したもの。
    fn eval_read(&mut self, expr: &Expr) -> Result<Value, String> {
        let v = self.eval_plain(expr)?;
        match expr.result_inner() {
            Some(ok) => self.result_inner(v, ok),
            None => Ok(v),
        }
    }

    /// `if r.is_OK():` / `if r.is_ERR():` の分岐で読んだ `r` の中の値（`ok` は取り出す側・open_bugs.md #31）。
    /// ⚠ 分岐に入った後で `r` が付け替えられた（`mut r` を捕まえた関数を呼んだ）など、取り出す側でない値は `TypeError`
    ///   （黙って `Ok(..)` のまま渡さない）。
    pub(crate) fn result_inner(&self, v: Value, ok: bool) -> Result<Value, String> {
        match v {
            Value::ResultVal { ok: got, inner } if got == ok => Ok(*inner),
            other => Err(format!(
                "TypeError: the value checked by {} is no longer {}: got {}",
                if ok { "is_OK()" } else { "is_ERR()" },
                if ok { "an Ok" } else { "an Err" },
                match &other {
                    Value::ResultVal { ok: true, .. } => "an Ok".to_string(),
                    Value::ResultVal { ok: false, .. } => "an Err".to_string(),
                    v => format!("'{}'", self.type_name_of(v)),
                }
            )),
        }
    }

    /// [`Self::eval`] の本体（`new_type` の値の部分を取り出すフラグを見ない）。
    fn eval_plain(&mut self, expr: &Expr) -> Result<Value, String> {
        // 式評価がツリーウォークで走っているかの計測（#55）。既定ビルドでは消える。
        crate::interpreter::tw_stats::record_eval();
        match expr {
            // ⚠ メタ関数の外の `code:` はパースで弾く（1-6）ので、ここへ来るのは
            //   展開されなかったメタ関数の中身だけ。黙って無視せず明示エラーにする。
            //   ⚠ 以前の文面は行継続が壊れて改行と空白の連続が混ざっていた（3-9）。
            Expr::Dep(_) => Err(crate::dep_syntax::not_lowered()),
            Expr::CodeBlock(_) => Err(
                "MetaError: a `code:` block reached run time (it is only valid inside a \
                 metafunction, which the expander removes before the program runs)"
                    .to_string(),
            ),
            // `^対象`（設計書 §1.5 / タスク 4-0）。展開器が埋めた宣言表から引く。
            // ⚠ 通常実行では表が空なので、必ず「宣言されていない」と言って落ちる。
            //   1-3 の位置制限で通常コードには書けないので、ここへ来るのは展開漏れだけ。
            Expr::MetaInfo(target) => match &**target {
                Expr::Ident { name, .. } => self
                    .meta_lookup(name)
                    .ok_or_else(|| self.meta_lookup_error(name)),
                // `^Box[int]` — 展開時の単相化（タスク 2-8）が置いた宣言 `Box[int]` を引く。
                Expr::TemplateInstantiate { base, type_args }
                    if matches!(**base, Expr::Ident { .. }) =>
                {
                    let Expr::Ident { name, .. } = &**base else {
                        unreachable!("checked by the guard")
                    };
                    let n = crate::template_subst::instance_name(name, type_args);
                    self.meta_lookup(&n).ok_or_else(|| self.meta_lookup_error(&n))
                }
                // ⚠ それ以外の式は対象にできない。黙って別のものを返すより、扱えないと言う。
                _ => Err(
                    "MetaError: `^` takes a declared name or a template instantiation \
                     (such as `^Point` or `^Box[int]`)"
                        .to_string(),
                ),
            },
            Expr::Int(n) => Ok(Value::Int(*n)),
            Expr::Float(f) => Ok(Value::Float(*f)),
            Expr::ImaginaryLit(f) => Ok(Value::Complex(0.0, *f)),
            Expr::Str(s) => Ok(Value::Str(s.clone())),
            Expr::Bool(b) => Ok(Value::Bool(*b)),
            Expr::None => Ok(Value::None),
            Expr::Undefined => Ok(Value::Undefined),
            Expr::Ident { name, res, .. } => match res {
                Resolution::Local(slot) => self.eval_local_ref(name, *slot),
                Resolution::Global(cache) => self.eval_global_ref(name, cache),
                // ⚠ 束縛が無ければ組み込みの値（名前の探索の最後の段・タスク 1-7）。
                Resolution::Unresolved => self
                    .get_val(name)
                    .or_else(|| self.builtin_value(name))
                    .ok_or_else(|| format!("NameError: '{name}' is not defined")),
            },
            Expr::DebugVar(name) => self
                .dbg
                .vars
                .get(name)
                .map(|v| v.get_value())
                .ok_or_else(|| format!("NameError: 'dbg::{name}' is not defined")),
            Expr::LocalVar(name) => {
                let key = format!("local::{name}");
                self.get_val(&key).ok_or_else(|| {
                    format!(
                        "NameError: 'local::{name}' is not defined \
                         (only valid inside a function with variadic parameter `...`)"
                    )
                })
            }
            Expr::TraitAccess { object, trait_name, attr } => {
                self.eval_trait_access(object, trait_name, attr)
            }
            Expr::Attr { object, attr, cache, node_id, .. } => {
                let v = self.eval_attr(object, attr, cache)?;
                // CPython のオブジェクトから読んだ値は宣言の型と照合する（型検査が載せた注釈・open_bugs.md の #21）
                self.check_python_attr_at(v, *node_id, attr)
            }
            Expr::List(items, elem_kind) => {
                let vals = self.eval_seq_entries(items)?;
                // 型検査が決めた配列の種類（`list[float]` は `f64` の配列・VM の `PackElems` と同じ・2-4 の ②）
                let mut data = crate::interpreter::ListData::from(vals);
                data.pack(elem_kind.get());
                Ok(Value::List(crate::interpreter::ListRef::from_data(data)))
            }
            Expr::Tuple(exprs) => {
                let values = self.eval_seq_entries(exprs)?;
                Ok(Value::Tuple(crate::interpreter::ShRc::new(TupleData::new(values))))
            }
            Expr::Dict(entries, elem_kind) => {
                // 値の配列の種類は型検査が決めた種類（`dict[str, float]` は `f64` の配列・VM の `PackElems` と同じ・2-4 の ③）
                let mut data = DictData::new("Any".to_string(), "Any".to_string());
                data.pack_values(elem_kind.get());
                let d = crate::interpreter::DictRef::new(data);
                for entry in entries {
                    match entry {
                        crate::ast::DictEntry::Pair(key_expr, val_expr) => {
                            let k = self.eval(key_expr)?;
                            let v = self.eval(val_expr)?;
                            self.dict_set(&d, k, v)?;
                        }
                        // `**other` — 展開元の全エントリをその位置に挿入する。
                        // ⚠ **後から来たキーが勝つ**（Python と同じ）。挿入順に上書きする。
                        crate::ast::DictEntry::Spread(src_expr) => {
                            let src = self.eval(src_expr)?;
                            let Value::Dict(sd) = src else {
                                return Err(format!(
                                    "TypeError: `**` in a dict literal expects a dict, not '{}'",
                                    self.type_name(&src)
                                ));
                            };
                            // ⚠ 借用を握ったまま `dict_set`（`__hash__`/`__eq__` を回す）を
                            //   呼ぶと再入で落ちるので、先に取り出す。
                            let pairs = sd.borrow().all_pairs();
                            for (k, v) in pairs {
                                self.dict_set(&d, k, v)?;
                            }
                        }
                    }
                }
                Ok(Value::Dict(d))
            }
            Expr::Set(items) => {
                // ⚠ 重複排除は展開したあとに行う（`{*a, *b}` で重なっても 1 つになる）。
                let raw = self.eval_seq_entries(items)?;
                let mut vals: crate::interpreter::SetData = Default::default();
                for v in raw {
                    set_insert(&mut vals, v, self)?;
                }
                Ok(Value::Set(crate::interpreter::SetRef::new(vals.into())))
            }
            Expr::Subscript { object, index, node_id } => {
                let obj = self.eval(object)?;
                let key = self.eval(index)?;
                let v = self.eval_subscript(obj, key)?;
                // `py_list` / `py_dict` から読んだ要素は宣言の型と照合する（型検査が載せた注釈・pandas_import_plan.md の 2-12）
                self.check_python_read_at(v, *node_id)
            }
            Expr::Slice { begin, end, step } => self.eval_slice_expr(begin, end, step),
            Expr::UnaryOp { op, operand } => {
                let val = self.eval(operand)?;
                self.apply_unary_dyn(op, val)
            }
            Expr::BinOp { op, left, right, .. } => self.eval_binop_expr(op, left, right),
            // 具体化を値として使う形（フェーズ10 10-9）: 単相化した具体クラスの名前を引く
            // （VM の `compile_expr` の同じアームと同じ）。
            Expr::TemplateInstantiate { base, type_args } => match crate::template_subst::instance_expr(base, type_args) {
                Some(instance) => self.eval(&instance),
                None => Err(
                    "TemplateError: template expression must be immediately called (e.g. `Func[T](args)`)".to_string()
                ),
            },
            // #33: 制御フロー式は**必ずバイトコード VM が評価する**（ツリーウォークの実装は削除した）。
            //
            // 到達しうる入口はすべて VM 経路になっている:
            // - 最上位・モジュール本体の文 … `try_run_toplevel_stmt` / `try_run_module_stmt`（#42）
            // - 関数・ジェネレータ・async の本体 … Chunk（載らなければ `VmForceError`）
            // - 定義文脈の式（フィールド既定値・`enum` 値・デコレータ）… `eval_definition_expr`（#41）
            // - デバッガ REPL … **1 行ずつ読む**ので制御フロー式は構文上入力できない（実測）
            //
            // ⚠ ここへ来たら配線の穴なので、黙って動かず落とす。
            Expr::Block { .. }
            | Expr::IfExpr { .. }
            | Expr::ForExpr { .. }
            | Expr::WhileExpr { .. }
            | Expr::MatchExpr { .. } => Err(format!(
                "VmForceError: control-flow expression `{}` reached the tree-walk evaluator",
                crate::vm::compiler::expr_kind(expr)
            )),
            Expr::IsType { expr, negated, type_name, .. } => {
                let val = self.eval(expr)?;
                let result = self.value_is_type(&val, type_name);
                Ok(Value::Bool(if *negated { !result } else { result }))
            }
            Expr::MustBe { expr, guard_type, span, .. } => {
                let val = self.eval(expr)?;
                self.mustbe_check(val, guard_type, span)
            }
            // node_id は FFI 境界検査（`ffi_boundary`）が宣言型を引くために要る。
            Expr::Call { func, args, span, cache, node_id } => {
                self.eval_call(func, args, span, cache, *node_id)
            }
            Expr::Cast { object, type_name, .. } => self.eval_cast(object, type_name),
        }
    }

    /// 解決済みローカル参照（`Resolution::Local`）の高速読み取り（Phase R / R1）。
    ///
    /// リゾルバは、トップレベル関数の base スコープに確実に解決できる読み取りだけを書き換える。
    /// base スコープは実行時 `scopes[frame_floor]`（関数フレームの底）に来るので、
    /// `scopes[frame_floor].slot(slot)` を index 1回で読める（スコープ遡り・文字列ハッシュなし）。
    /// デバッグビルドでは slot と名前の一致を検証し、リゾルバのずれを即座に露見させる。
    /// 想定外（境界外など）の場合のみ名前引きへフォールバックして正しさを保つ。
    #[inline]
    pub(crate) fn eval_local_ref(&self, name: &str, slot: u32) -> Result<Value, String> {
        let s = slot as usize;
        if let Some(scope) = self.scopes.get(self.frame_floor) {
            if let Some(var) = scope.slot(s) {
                debug_assert_eq!(
                    scope.slot_of(name),
                    Some(s),
                    "Resolution::Local slot mismatch for '{name}': resolver said slot {s}, \
                     runtime index says {:?}",
                    scope.slot_of(name)
                );
                return Ok(var.get_value());
            }
        }
        self.get_val(name)
            .ok_or_else(|| format!("NameError: '{name}' is not defined"))
    }

    /// 解決済みグローバル参照（`Resolution::Global`）の読み取り（Phase R / R2-b）。
    ///
    /// リゾルバが「プログラム最上位で宣言され、この関数内でシャドウされない名前」と
    /// 確定したノードにだけ付く。`scopes[0]` の slot index を AST ノードのキャッシュへ
    /// `(slot_epoch, index)` で焼き、以後はスコープ鎖の名前走査を配列 1 回に置き換える。
    ///
    /// **解決結果を AST に置く**のが要点で、VM は同じノードを見て `LoadGlobal` を出す。
    /// `slot_epoch` は `freeze` による降格などで進むので、失効時は名前引きへ戻る。
    pub(crate) fn eval_global_ref(
        &self,
        name: &str,
        cache: &crate::ast::SlotCache,
    ) -> Result<Value, String> {
        if let Some(idx) = cache.get(self.slot_epoch) {
            if let Some(var) = self.scopes[0].slot(idx) {
                debug_assert_eq!(
                    self.scopes[0].slot_of(name),
                    Some(idx),
                    "Resolution::Global slot mismatch for '{name}'"
                );
                return Ok(var.get_value());
            }
        }
        // 未充填・失効時は名前で引き直してキャッシュを更新する。
        if let Some(idx) = self.scopes[0].slot_of(name) {
            // ローカル側にシャドウが無いことはリゾルバが保証しているが、
            // 保証が崩れた場合に誤読しないよう、デバッグビルドで通常解決と突き合わせる。
            debug_assert!(
                self.scopes[self.frame_floor..].iter().all(|sc| !sc.contains_key(name)),
                "Resolution::Global '{name}' is shadowed by a local at runtime"
            );
            if let Some(var) = self.scopes[0].slot(idx) {
                cache.fill(self.slot_epoch, idx as u32);
                return Ok(var.get_value());
            }
        }
        self.get_val(name)
            .ok_or_else(|| format!("NameError: '{name}' is not defined"))
    }

    // --- eval() から抽出したメソッド群 ---

    /// トレイトアクセス式 `obj:TraitName::attr` を評価する。
    /// インスタンスのフィールドマップから名前空間付きキー `TraitName::attr` を検索して返す。
    pub(crate) fn eval_trait_access(
        &mut self,
        object: &Expr,
        trait_name: &str,
        attr: &str,
    ) -> Result<Value, String> {
        let obj_val = self.eval(object)?;
        self.trait_access_evaled(obj_val, trait_name, attr)
    }

    /// `obj::Trait.attr` の読み出し（評価済みレシーバ版・#27）。
    ///
    /// VM の `Op::GetTraitAttr` とツリーウォークの `eval_trait_access` の**唯一の実装**。
    /// 違うのはレシーバの評価だけなので、そこから先をここに集約する
    /// （`*_evaled` 版とずれた実装を作らない — #22 系列）。
    /// ⚠ `#[inline(never)]`: トレイト修飾アクセスは稀な構文なので、`eval` のような
    /// ホット関数へ展開させない（#10-b で確立した「稀な経路は外へ出す」）。
    #[inline(never)]
    pub(crate) fn trait_access_evaled(
        &mut self,
        obj_val: Value,
        trait_name: &str,
        attr: &str,
    ) -> Result<Value, String> {
        match obj_val {
            Value::Instance(inst_rc) => {
                let inst = inst_rc.borrow();
                let key = crate::trait_home::member_key(trait_name, attr);
                if let Some(&idx) = inst.class().field_index.get(&key) {
                    if let Some(v) = inst.field_value(idx) {
                        return Ok(v);
                    }
                }
                // trait の `const` / `static mut`（修飾した名前でもクラスの表に入っている・open_bugs.md #32）
                if let Some(v) = Self::class_level_value(inst.class(), &key) {
                    let cls = inst.class().clone();
                    drop(inst);
                    if Self::descriptor_kind(&v).is_some() {
                        return self.descriptor_get(v, Value::Instance(inst_rc), Value::Class(crate::interpreter::PtRef::new(cls)));
                    }
                    return Ok(v);
                }
                // trait の既定の実装（`Trait::name` の名前でクラスに入っている・open_bugs.md #40）。束縛メソッドを返す（`obj.m` と同じ）。
                // アクセス制御は修飾しない名前で見る（クラスに入った同名のメソッドと同じ）
                let cls = inst.class().clone();
                if let Some(overloads) = cls.methods.get(&key).cloned() {
                    drop(inst);
                    return Ok(crate::interpreter::FnValue::bind(Value::Instance(inst_rc.clone()), crate::interpreter::value::BoundTarget::Methods(overloads)));
                }
                if let Some(gen_fn) = cls.gen_methods.get(&key).cloned() {
                    drop(inst);
                    return Ok(crate::interpreter::FnValue::bind(Value::Instance(inst_rc.clone()), crate::interpreter::value::BoundTarget::Gen(gen_fn)));
                }
                Err(format!(
                    "AttributeError: trait field '{key}' not found on '{}'",
                    inst.class().name
                ))
            }
            _ => Err("AttributeError: cannot access trait field on non-instance".to_string()),
        }
    }

    /// 属性アクセス式 `obj.attr` を評価する。
    ///
    /// R3 インラインキャッシュ: インスタンスの own/unqualified フィールドでクラスの鍵が
    /// キャッシュと一致すれば、`field_index` の辞書引き・アクセスキー走査・`format!` 確保を
    /// 飛ばして slot を直接読む。ミス時は `get_attr_val` で解決してキャッシュを更新する。
    pub(crate) fn eval_attr(
        &mut self,
        object: &Expr,
        attr: &str,
        cache: &crate::ast::AttrCache,
    ) -> Result<Value, String> {
        let obj_val = self.eval(object)?;
        if let Value::Instance(inst_rc) = &obj_val {
            // 命中判定は `InstanceData::ic_slot`（VM・ネイティブと共有・2-1）。未初期化 slot 等は通常経路へ。
            let inst = inst_rc.borrow();
            // ⚠ IC に焼いたアクセスレベルは見ない（private / protected は型検査が確かめた・名前が文字列の形は
            //   `getattr` などが先に止める・object_memory_plan.md 3-26・D-26）
            if let Some(v) = inst.ic_slot(cache.0.get(), || attr).and_then(|(idx, _)| inst.field_value(idx)) {
                return Ok(v);
            }
        }
        self.get_attr_val(obj_val, attr, Some(cache))
    }

    /// スライス式 `begin:end:step` を評価して `Value::Slice` を生成する。
    /// 各境界は int・Index インスタンス・None のいずれかでなければならない。
    pub(crate) fn eval_slice_expr(
        &mut self,
        begin: &Option<Box<Expr>>,
        end: &Option<Box<Expr>>,
        step: &Option<Box<Expr>>,
    ) -> Result<Value, String> {
        // 省略された要素は `Value::None` として扱う（`slice_from_values` が「無し」に畳む）。
        let b = match begin {
            None => Value::None,
            Some(e) => self.eval(e)?,
        };
        let en = match end {
            None => Value::None,
            Some(e) => self.eval(e)?,
        };
        let st = match step {
            None => Value::None,
            Some(e) => self.eval(e)?,
        };
        self.slice_from_values(b, en, st)
    }

    /// 評価済みの 3 要素から `Value::Slice` を作る（#27-c）。
    ///
    /// ツリーウォーク（`eval_slice_expr`）・VM（`Op::BuildSlice`）・組み込みの `slice(..)` の**唯一の実装**。
    ///
    /// 境界は**何でも持てる**（CPython の `slice` と同じ・pandas_import_plan.md 2-3）。pandas の `df.loc["a":"c"]` の
    /// ように、添字の相手が決める。Arrow の list・str・bytes・tuple を切り出すときに、境界が int・`Index`・`None` かを
    /// CPython と同じ文言で確かめる（`eval/mod.rs` の `slice_bound`）。
    /// ⚠ 以前はここで int・`Index`・`None` だけにしていたので、Python へ文字列の境界を渡せなかった。
    pub(crate) fn slice_from_values(
        &mut self,
        begin: Value,
        end: Value,
        step: Value,
    ) -> Result<Value, String> {
        let part = |v: Value| if matches!(v, Value::None) { None } else { Some(v) };
        Ok(Value::Slice(crate::interpreter::ShRc::new(SliceValue { begin: part(begin), end: part(end), step: part(step) })))
    }

    /// 二項演算式を評価する。`And` / `Or` は短絡評価、それ以外は両辺を評価して `apply_binop` に渡す。
    pub(crate) fn eval_binop_expr(&mut self, op: &BinOp, left: &Expr, right: &Expr) -> Result<Value, String> {
        match op {
            BinOp::And => {
                let lv = self.eval(left)?;
                if !self.eval_truthy(&lv)? {
                    Ok(lv)
                } else {
                    self.eval(right)
                }
            }
            BinOp::Or => {
                let lv = self.eval(left)?;
                if self.eval_truthy(&lv)? {
                    Ok(lv)
                } else {
                    self.eval(right)
                }
            }
            _ => {
                let lv = self.eval(left)?;
                let rv = self.eval(right)?;
                self.apply_binop_dyn(op, lv, rv)
            }
        }
    }


}
