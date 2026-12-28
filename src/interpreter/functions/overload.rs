// functions/overload.rs — オーバーロードのディスパッチと型照合: dispatch_overload(_evaled) / overload_types_match / overload_param_matches。

use {
    std::rc::Rc,
    crate::ast::{CallArg, Param},
    crate::token::Span,
    crate::interpreter::{
        FnValue,
        Interpreter, Value,
    },
};

/// `f` の仮引数（メソッドの呼び出しなら `self` を除く）。
fn overload_params(f: &FnValue, has_self: bool) -> &[Param] {
    match f.params.split_first() {
        Some((p, rest)) if has_self && p.name == "self" => rest,
        _ => &f.params,
    }
}

/// `f` が受け取る引数の数の範囲（必須の数, 最大の数）。`self` と可変長パラメータを除く。
fn overload_param_range(f: &FnValue, has_self: bool) -> (usize, usize) {
    let params = overload_params(f, has_self).iter().filter(|p| !p.variadic);
    params.fold((0, 0), |(req, max), p| (req + usize::from(p.default.is_none()), max + 1))
}

/// 引数の個数 `count`（可変長引数を除く）を `f` が受けるか。可変長引数を渡す呼び出し（`variadic`）なら、`...` を持つものだけ。
fn takes_args(f: &FnValue, has_self: bool, count: usize, variadic: bool) -> bool {
    let (req, max) = overload_param_range(f, has_self);
    (req..=max).contains(&count) && (!variadic || f.params.iter().any(|p| p.variadic))
}

/// オーバーロードの候補の仮引数へ、実引数の値をどう渡すか（[`Interpreter::overload_arg_fit`]）。
enum ArgFit {
    /// そのまま合う（束縛の決まり以外は何もしない）。
    Same,
    /// 整数を `float` にする（Python からの呼び出し・`Any` の値。束縛の昇格 `coerce_binding` と同じ）。
    Float,
    /// `new_type` の値の部分を渡す（`Interpreter::new_type_value` の段数）。
    Base(u8),
    /// `__cast__[T]` の結果を渡す（呼ぶメソッド）。
    Cast(Vec<Rc<FnValue>>),
}

impl Interpreter {
    /// 呼び出し引数を評価してからオーバーロード候補を解決して実行する。
    /// 引数の評価は一度だけ行い、`dispatch_overload_evaled` に委譲する。
    ///
    /// - `candidates`: オーバーロード候補の関数リスト
    /// - `args`: 呼び出し引数リスト（評価前）
    /// - `self_val`: レシーバインスタンス（メソッド用）
    ///
    /// 戻り値: 選択されたオーバーロードの実行結果
    pub(crate) fn dispatch_overload(
        &mut self,
        candidates: Vec<Rc<FnValue>>,
        args: &[CallArg],
        self_val: Option<Value>,
        call_span: Option<Span>,
    ) -> Result<Value, String> {
        let evaled = self.eval_call_args(args)?;
        // レシーバの可変性が分からない呼び出し: `let self` は保守的に複製する（`exec_fn_evaled` と同じ・6-1）
        self.dispatch_overload_evaled(&candidates, evaled, self_val, true, call_span)
    }

    /// 選んだ候補 `f` を呼ぶ（機械語の本体を持つ定義はそれを走らせる・`exec_fn_evaled_recv`）。
    fn call_overload(
        &mut self,
        f: Rc<FnValue>,
        mut evaled: Vec<(Option<String>, Value, bool)>,
        self_val: Option<Value>,
        recv_mut: bool,
        call_span: Option<Span>,
    ) -> Result<Value, String> {
        let r = self.exec_fn_evaled_recv(f, &mut evaled, self_val, recv_mut, call_span);
        self.recycle_evaled(evaled);
        r
    }

    /// 評価済み引数リストを用いてオーバーロード候補から適合する関数を選択して実行する。
    ///
    /// 解決アルゴリズム:
    /// 1. `self` を除いた有効引数数でフィルタリング
    /// 2. 引数数が一致する候補が1つなら即実行
    /// 3. 複数一致する場合は型アノテーションと引数型を照合（`overload_types_match`）
    /// 4. そのまま合う候補が無ければ、値を変えれば合う候補（[`Self::overload_arg_fit`]）のうち書いた順で最初のものへ、変えて渡す
    /// 5. それも無ければ `TypeError`
    ///
    /// 型検査の選び方（`TypeChecker::narrow_overloads_by_arg_types`）と同じ 2 段。静的に決まる呼び出しは型検査が変える式にフラグを付ける
    /// ので 3 で決まり、4 に来るのは型の分からない値（`Any`・Python からの呼び出し）と `==` の相手だけ。
    /// ⚠ 以前は合う候補が無いと個数の合う先頭の候補を呼んだので、型の違う定義が黙って走った（open_bugs.md の #63 / #64・2026-12-23）。
    ///
    /// - `candidates`: オーバーロード候補リスト
    /// - `evaled`: 評価済み引数リスト
    /// - `self_val`: レシーバインスタンス（メソッド用）
    /// - `recv_mut`: レシーバが `mut` の値か（`let self` はそのときだけ複製する。分からなければ `true`・6-1）
    ///
    /// 戻り値: 選択されたオーバーロードの実行結果。`Err` — 引数数不一致など
    pub(crate) fn dispatch_overload_evaled(
        &mut self,
        candidates: &[Rc<FnValue>],
        evaled: Vec<(Option<String>, Value, bool)>,
        self_val: Option<Value>,
        recv_mut: bool,
        call_span: Option<Span>,
    ) -> Result<Value, String> {
        let (f, evaled) = self.select_overload(candidates, evaled, self_val.is_some())?;
        self.call_overload(f, evaled, self_val, recv_mut, call_span)
    }

    /// インスタンス `obj` のメソッドの [`Self::dispatch_overload_evaled`]。引数で選んだ定義が `mut self` で、`obj` が不変なら `TypeError`
    /// （静的に分かる形は型検査が先にエラーにする・open_bugs.md の #64）。
    /// ⚠ 不変のレシーバで `mut self` の候補を選ぶ前に外さない: 残りに合う定義が無いとき、型の合わない定義が走った。
    pub(crate) fn dispatch_method_overload(
        &mut self,
        candidates: &[Rc<FnValue>],
        evaled: Vec<(Option<String>, Value, bool)>,
        obj: Value,
        recv_mut: bool,
        call_span: Option<Span>,
    ) -> Result<Value, String> {
        let (f, evaled) = self.select_overload(candidates, evaled, true)?;
        if let Value::Instance(inst) = &obj {
            let immutable = inst.borrow().flags() & crate::interpreter::value::INST_IMMUTABLE != 0;
            if immutable && f.params.first().is_some_and(|p| p.name == "self" && p.mutable) {
                return Err(format!(
                    "TypeError: cannot call mutable method '{}' on immutable instance of '{}'",
                    f.name,
                    inst.borrow().class().name
                ));
            }
        }
        self.call_overload(f, evaled, Some(obj), recv_mut, call_span)
    }

    /// 引数に合う候補を選ぶ（[`Self::dispatch_overload_evaled`] の 1〜5）。戻り値の引数は、選んだ候補に合わせて変えた後のもの。
    #[allow(clippy::type_complexity)]
    fn select_overload(
        &mut self,
        candidates: &[Rc<FnValue>],
        mut evaled: Vec<(Option<String>, Value, bool)>,
        has_self: bool,
    ) -> Result<(Rc<FnValue>, Vec<(Option<String>, Value, bool)>), String> {
        // 可変長引数を除いた通常引数の数
        let call_count = evaled.iter().filter(|(k, _, _)| k.as_deref() != Some("...")).count();
        let variadic = call_count != evaled.len();
        // 呼び出し引数数が有効範囲に収まる候補（⚠ `Vec` を作らない: 呼び出しのたびに通る）
        let takes_count = |f: &&Rc<FnValue>| takes_args(f, has_self, call_count, variadic);
        let mut by_count = candidates.iter().filter(takes_count);
        let Some(first) = by_count.next() else {
            let available: Vec<String> = candidates
                .iter()
                .map(|f| match overload_param_range(f, has_self) {
                    (req, max) if req == max => req.to_string(),
                    (req, max) => format!("{req}-{max}"),
                })
                .collect();
            return Err(format!(
                "TypeError: no overload takes {} argument(s) (overloads take: {})",
                call_count,
                available.join(", ")
            ));
        };
        let Some(second) = by_count.next() else {
            return Ok((first.clone(), evaled));
        };
        // 引数数が複数一致: 型アノテーションと引数型を照合して候補を絞り込む
        let matched = [first, second].into_iter().chain(by_count).find(|f| self.overload_types_match(f, &evaled, has_self));
        if let Some(f) = matched {
            return Ok((f.clone(), evaled));
        }
        // 値を変えれば合う候補
        let converted = candidates.iter().filter(takes_count).find_map(|f| Some((f, self.overload_fits(f, &evaled, has_self)?)));
        let Some((f, fits)) = converted else {
            let got: Vec<String> = evaled.iter().map(|(_, v, _)| self.type_name_of(v)).collect();
            return Err(format!("TypeError: no overload of '{}' accepts argument types ({})", first.name, got.join(", ")));
        };
        for ((_, v, _), fit) in evaled.iter_mut().zip(fits) {
            let old = std::mem::replace(v, Value::None);
            *v = match fit {
                ArgFit::Same => old,
                ArgFit::Float => crate::interpreter::exec::vars::coerce_binding(Some("float"), old),
                ArgFit::Base(steps) => self.new_type_value(old, steps)?,
                ArgFit::Cast(method) => self.call_cast(method, old)?,
            };
        }
        Ok((f.clone(), evaled))
    }

    /// [`Self::select_overload`] が選ぶ候補（値は変えない）。合う候補が無ければ `None`。
    pub(super) fn overload_for<'a>(
        &self,
        candidates: &'a [Rc<FnValue>],
        evaled: &[(Option<String>, Value, bool)],
        has_self: bool,
    ) -> Option<&'a Rc<FnValue>> {
        let call_count = evaled.iter().filter(|(k, _, _)| k.as_deref() != Some("...")).count();
        let by_count: Vec<&Rc<FnValue>> = candidates
            .iter()
            .filter(|f| takes_args(f, has_self, call_count, call_count != evaled.len()))
            .collect();
        match by_count.as_slice() {
            [only] => Some(*only),
            many => many
                .iter()
                .find(|f| self.overload_types_match(f, evaled, has_self))
                .or_else(|| many.iter().find(|f| self.overload_fits(f, evaled, has_self).is_some()))
                .copied(),
        }
    }

    /// 候補 `fn_val` へ実引数を渡す形（引数ごと・`evaled` の順）。どれか 1 つでも、変えても合わなければ `None`。
    fn overload_fits(&self, fn_val: &FnValue, evaled: &[(Option<String>, Value, bool)], has_self: bool) -> Option<Vec<ArgFit>> {
        let params = || overload_params(fn_val, has_self).iter().filter(|p| !p.variadic);
        let mut positional = params();
        evaled
            .iter()
            .map(|(key, val, _)| {
                let param = match key.as_deref() {
                    Some("...") => return Some(ArgFit::Same),
                    Some(name) => params().find(|p| p.name == name),
                    None => positional.next(),
                }?;
                self.overload_arg_fit(val, param, fn_val.globals)
            })
            .collect()
    }

    /// 値 `val` を仮引数 `param` へ渡す形。`new_type` の値の部分と `__cast__` は `let` 仮引数だけ（`mut` は呼び出し元と値を共有する）。
    fn overload_arg_fit(&self, val: &Value, param: &Param, globals: u32) -> Option<ArgFit> {
        let Some(ann) = param.type_ann.as_deref() else { return Some(ArgFit::Same) };
        if self.overload_param_matches(val, ann) {
            return Some(ArgFit::Same);
        }
        match val {
            Value::Int(_) | Value::UInt(_) if ann == "float" => Some(ArgFit::Float),
            Value::Instance(inst) if !param.mutable => {
                if let Some(steps) = self.new_type_steps_into(inst, ann) {
                    return Some(ArgFit::Base(steps));
                }
                let class = inst.borrow().class().clone();
                self.cast_method(&class, ann, globals).map(ArgFit::Cast)
            }
            _ => None,
        }
    }

    /// `new_type` の値 `inst` の連鎖を上って、注釈 `ann` に合う祖先までの段数（型検査の `new_type_steps_to` の実行時の形・`0` は根の
    /// 組み込みの型の値）。`new_type` でない・どの祖先も合わないなら `None`。
    pub(crate) fn new_type_steps_into(&self, inst: &crate::interpreter::InstRef, ann: &str) -> Option<u8> {
        let val = Value::Instance(inst.clone());
        let mut class = inst.borrow().class().clone();
        // `Self` は、いま動いているメソッドのクラスで照らす（`overload_param_matches` は、どのインスタンスも通す）
        let matches = |v: Value| if ann == "Self" { self.value_matches_type_ann(&v, ann) } else { self.overload_param_matches(&v, ann) };
        let fits = |steps: u8| self.new_type_value(val.clone(), steps).is_ok_and(matches);
        if class.new_type_base.is_some() && fits(0) {
            return Some(0);
        }
        let mut steps = 0u8;
        while let Some(parent) = class.new_type_parent.clone() {
            steps = steps.checked_add(1)?;
            class = self.new_type_parent_class(&parent)?;
            if fits(steps) {
                return Some(steps);
            }
        }
        None
    }

    /// 関数のすべてのアノテーション付きパラメータが対応する引数値と型一致するか判定する。
    ///
    /// アノテーションのないパラメータは型チェックをスキップする。
    /// 型一致の判定には `overload_param_matches` を使用する。
    ///
    /// - `fn_val`: 型チェック対象の関数定義
    /// - `evaled`: 評価済み引数リスト
    /// - `has_self`: メソッドの呼び出しか（`self` パラメータをスキップ）
    ///
    /// 戻り値: `true` — すべてのアノテーション付きパラメータが一致
    fn overload_types_match(&self, fn_val: &FnValue, evaled: &[(Option<String>, Value, bool)], has_self: bool) -> bool {
        // 可変長パラメータを除いた通常パラメータのみを対象にする
        let params = || overload_params(fn_val, has_self).iter().filter(|p| !p.variadic);
        // 各引数をパラメータに割り当てる（bind_args と同様のロジック）。可変長引数のエントリは見ない
        let mut positional = params();
        evaled.iter().filter(|(k, _, _)| k.as_deref() != Some("...")).all(|(key, val, _)| {
            let param = match key {
                None => positional.next(),
                Some(name) => params().find(|p| p.name == *name),
            };
            // アノテーション付きパラメータについてのみ型一致を確認する
            param.is_some_and(|p| p.type_ann.as_deref().is_none_or(|ann| self.overload_param_matches(val, ann)))
        })
    }

    /// 値が仮引数の型の注釈に合うか（オーバーロードの候補を選ぶ・known_bugs.md #73）。
    ///
    /// 照合は実行時の型の照合（[`Self::value_matches_type_ann`]）: 組み込みの型・クラス・trait・protocol・`Union` / `Optional`。
    /// 容器は外側の種類だけを見る（要素の型は値に無い。空の容器はどの要素型にも合う）。型検査は、1 つの実引数が 2 つの候補に
    /// 合いうる組を静的なエラーにする（#67・`TypeChecker::check_overload_groups`）ので、ここで合う候補はふつう 1 つ。
    /// ⚠ 以前は注釈の文字列を組み込みの型の名前とだけ突き合わせていた（`list[int]` もクラスの名前も合わない）ので、どの候補も
    ///   合わずに先頭の候補に落ち、`f(Cat())` が `fn f(let x: Dog)` を呼んでいた。
    pub(crate) fn overload_param_matches(&self, val: &Value, ann: &str) -> bool {
        // `type[X]`: 型値がアノテーション内の型名と一致するか。`type[Self]` は `class_method` の `cls`（渡すのは呼び出し側・`eval_class_method`）
        if let Some(inner) = ann.strip_prefix("type[").and_then(|s| s.strip_suffix(']')) {
            return match val {
                Value::Type(name) => name == inner,
                Value::Class(c) => {
                    inner == "Self" || c.name == inner || matches!(self.get_val(inner), Some(Value::Trait(t)) if c.desc.is_or_descends(t))
                }
                // trait の名前から呼んだ `class_method` の `cls`（`type[Named]`・open_bugs.md #94）
                Value::Trait(t) => t.name() == inner,
                _ => false,
            };
        }
        // `Self` はメソッドのクラスのインスタンス（呼べる候補は同じクラスのメソッドだけ）
        if ann == "Self" {
            return matches!(val, Value::Instance(_));
        }
        self.value_matches_type_ann(val, ann)
    }

}
