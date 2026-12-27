// exec/vars.rs — 変数宣言・代入の実行: let / タプル束縛 / static / 複合代入 / loop_yield とスロットキャッシュ。

use {
    std::cell::RefCell,
    std::rc::Rc,
    crate::ast::{
        BinOp, Expr, TupleTarget,
    },
    crate::token::Span,
    crate::interpreter::{
        ExecResult,
        GlobalStore, Interpreter, Value, Var,
    },
};

/// 宣言の型注釈が `float` で値が `Int` のとき `Float` へ昇格する（案 B・2026-09-08）。
///
/// # なぜ要るのか
///
/// 注釈が `float` でも値が `Int` のまま束縛されるため、**注釈が嘘をつく**状態が実在した:
/// ```text
/// let b: float = 3   → 3    （昇格しない）
/// k.x = 7（x: float） → 7.0  （昇格する）
/// ```
/// 後者だけ昇格しているのは型検査の結果ではなく、`store_field` の raw レイアウト経路に
/// `int → float フィールドの自動昇格` アームがあるという**メモリレイアウトの副作用**。
/// 受理側は `type_matches` の `(Int, Float)` アームで広げたので、値の側もここで揃える。
///
/// ⚠⚠ **副作用として VM の型特化が正しくなる。** [`crate::vm`] のコンパイラの `SlotTable::prim` は
/// スロットの型注釈（AST に書かれた注釈）を見て int/float 特化 op を選ぶが、昇格前は
/// `let b: float = 3` が「注釈は float・実値は Int」だったため、選ばれた float 特化 op が
/// 毎回汎用へフォールバックしていた。
///
/// ⚠ **スカラの `float` 注釈だけを対象にする。** `list[float] = [1, 2]` のような
/// 要素単位の昇格は行わない（要素ごとの走査になり、`let` の複製規則とも絡む）。
/// 拡大は `int` → `float` の一方向のみで、逆（`float` → `int`）は情報を落とすので行わない。
pub(crate) fn coerce_binding(type_ann: Option<&str>, value: Value) -> Value {
    // 昇格するのは `int` の値だけなので、注釈の文字列は `int` のときだけ比べる（copy_alloc_speed_plan.md 7-10。以前は
    // どの値でも先に注釈を C ABI の別名の表と比べていた。束縛のたびに通る）
    let Value::Int(n) = value else { return value };
    let Some(ann) = type_ann else { return value };
    // C ABI 別名（`float32` / `float64`）も基底型で判定する。
    match crate::ast::c_abi_base_type(ann).unwrap_or(ann) {
        "float" => Value::Float(n as f64),
        _ => value,
    }
}

/// 宣言の束縛で値をどう複製するか（native_object_access_plan.md 1-6）。
///
/// 束縛の複製の**唯一の実装** [`Interpreter::bind_copy`] を選ぶタグ。消費者はツリーウォークの
/// `exec_let` / `Stmt::Mut`、VM の `StoreLocal*` / `StoreCellDeepCopy` / `DeclareGlobal`、
/// ネイティブの `ar_bind_value`（生成コードが `i32` の符号で渡す・[`BindCopy::from_code`]）。
/// ⚠ 以前は同じ複製が 6 箇所に書かれており、L2（式からの `let` は常に複製）を直したとき
///   VM の `StoreLocalFreezeInstance` だけが `Instance` しか複製しないまま残った（関数の中の
///   `let it = ys[0]` が `ys[0]` と共有された・§0.3 ⑦）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BindCopy {
    /// `mut x = e`: 常に深いコピー
    DeepCopy = 0,
    /// `let x = <mut の名前>` / `let x = <識別子以外の式>`: 深いコピーしてフリーズ（L2）
    CopyFreeze = 1,
}

impl BindCopy {
    /// 生成コードが符号に足す bit: 束縛する値は、コールバックが作りたての値を積んだばかりのスロット
    /// （`ar_bind_value`・生成コードの `fresh_regs`・12-1）。[`Self::from_code`] には外してから渡す。
    pub(crate) const FRESH_BIT: i32 = 2;

    /// 生成コードが渡す符号（`as i32` の逆）。表に無い符号は `None`（呼ぶ側がエラーにする）。
    pub(crate) fn from_code(code: i32) -> Option<Self> {
        match code {
            0 => Some(Self::DeepCopy),
            1 => Some(Self::CopyFreeze),
            _ => None,
        }
    }
}

/// Python のオブジェクトを不変の束縛にしたときのエラー（pandas_import_plan.md の D-3・1-2・静的な `ImmutablePythonObject` と対）。
pub(crate) const IMMUTABLE_PYTHON_OBJECT: &str = "TypeError: a Python object cannot be bound with `let` / `const` / `freeze` \
     or to a parameter that is not `mut` — Python code can change it through other references; bind it with `mut`";

impl Interpreter {
    /// `mut` と書かない暗黙の束縛（`binding` は `for:x` / `except:e`）が Python のオブジェクト `value` を受けたときのエラーの文言
    /// （pandas_import_plan.md の D-11・2-10・静的な `ImmutablePythonObject` と対。型が分からない値のときに実行時に止める）。
    /// エラーでなければ `None`。
    /// ⚠ `except` の文言には元の例外を含める（このエラーが捕まえた例外に取って代わるので、元のエラーが分かるように）。
    pub(crate) fn implicit_py_binding_error(&self, binding: &str, value: &Value) -> Option<String> {
        let Value::PyObject(h) = value else { return None };
        let (kind, name) = binding.split_once(':').unwrap_or(("for", binding));
        Some(match kind {
            "except" => format!(
                "TypeError: '{name}' receives a Python exception ({}), so it must be bound with `as mut {name}` \
                 — Python code can change it through other references",
                super::super::py_interop::py_exception_line(h)
            ),
            _ => format!(
                "TypeError: loop variable '{name}' receives a Python object ({}), so it must be declared \
                 `for mut {name} in ...` — Python code can change it through other references",
                super::super::py_interop::py_type_name(h)
            ),
        })
    }

    /// `mut` でない仮引数 `name` が Python のオブジェクトを受けたらエラー（D-3・1-2・静的な `ImmutablePythonObject` と対）。
    ///
    /// ⚠ 値そのものだけを見る（コレクションの中は見ない）。呼び出しのたびに要素の数だけ走ると遅くなるため。中に
    ///   Python のオブジェクトを持つ Arrow の list などは、型が分かれば型検査が止める。
    pub(crate) fn check_param_binding(param_mutable: bool, name: &str, value: &Value) -> Result<(), String> {
        if !param_mutable && name != "self" && matches!(value, Value::PyObject(_)) {
            return Err(format!(
                "TypeError: parameter '{name}' receives a Python object, so it must be declared `mut` \
                 (Python code can change it through other references)"
            ));
        }
        Ok(())
    }

    /// Python のオブジェクトを含むか（D-3）。Arrow のコレクション（list / tuple / dict / set / frozenset）の中も見る。
    ///
    /// ⚠ Arrow のインスタンスのスロットの中は見ない（スロットは宣言の型で決まり、Python の型のスロットは型検査が止める）。
    pub(crate) fn contains_python_object(value: &Value) -> bool {
        // 要素は、中を持つ種類だけ呼び直す（数・文字列はその場で偽。⚠ 要素ごとに呼び直すと、`let ys = [1, 2, 3]` の束縛の
        // 1 割がここだった・speed_plan.md 2-33）
        let any = |v: &Value| match v {
            Value::PyObject(_) => true,
            Value::List(_) | Value::Set(_) | Value::FrozenSet(_) | Value::Tuple(_) | Value::Dict(_) => {
                if crate::thread_stack::nearly_full() {
                    Self::contains_python_object_flat(v)
                } else {
                    Self::contains_python_object(v)
                }
            }
            _ => false,
        };
        match value {
            Value::PyObject(_) => true,
            Value::List(items) => items.borrow().iter().any(|v| any(&v)),
            Value::Set(items) => items.borrow().iter().any(any),
            Value::FrozenSet(items) => items.iter().any(any),
            Value::Tuple(t) => t.all_values().iter().any(any),
            Value::Dict(d) => d.borrow().iter().any(|(k, v)| any(&k.key) || any(&v)),
            _ => false,
        }
    }

    /// [`Self::contains_python_object`] の、再帰しない版（深くつながった値・open_bugs.md の #59）。
    #[cold]
    #[inline(never)]
    fn contains_python_object_flat(value: &Value) -> bool {
        let mut rest = vec![value.clone()];
        while let Some(v) = rest.pop() {
            match v {
                Value::PyObject(_) => return true,
                Value::List(items) => rest.extend(items.borrow().iter().map(|v| v.to_value())),
                Value::Set(items) => rest.extend(items.borrow().iter().cloned()),
                Value::FrozenSet(items) => rest.extend(items.iter().cloned()),
                Value::Tuple(t) => rest.extend(t.all_values().iter().cloned()),
                Value::Dict(d) => d.borrow().iter().for_each(|(k, v)| rest.extend([k.key.clone(), v.to_value()])),
                _ => {}
            }
        }
        false
    }

    /// 今のスコープで `name` を宣言するとエラーになるなら、その文言（`already declared` の**唯一の判定**）。
    ///
    /// 呼び出し元は宣言の 4 か所（`exec_let` / `Const` / `Mut` / 最上位の VM の `vm_declare_global`）と
    /// タプル分解の宣言（`exec_let_tuple_evaled`）。
    /// ⚠ Arrow のソースの最上位では組み込みの名前もエラー（`let len = 3`・規則として残すかは別に要判断）。以前は Python から
    ///   変換したモジュールの本体だけ組み込みの名前を束縛し直せた（python_builtins_plan.md のタスク 1-6・変換器は
    ///   pandas_import_plan.md の 3-3 で消した。Python のモジュールは CPython が走らせる）。
    pub(crate) fn redeclaration_error(&self, name: &str) -> Option<String> {
        if name == "_" || self.get_var(name).is_none() {
            return None;
        }
        Some(format!("NameError: variable '{name}' is already declared"))
    }

    /// 束縛の複製（[`BindCopy`]）。`CopyFreeze` のフリーズは `__freeze__` を呼びうるので失敗する。
    /// 誰とも共有していない値（[`Interpreter::is_unshared`]・作りたての `Vec3(...)` など）は複製しない（12-1・D-13）。
    /// コピーを作っても、元を指す者がいないので違いは観測できない（`deep_copy_value` はフリーズのフラグも写す）。
    /// ⚠ 数えるのは `Rc` の参照なので、値を持つ者が全員参照を数える場所（VM のスタック・スロット・ツリーウォーク）だけで使う。
    ///   ネイティブのアリーナはローカル変数が番号で同じスロットを指すので数えられない（`bind_copy_held`）。
    pub(crate) fn bind_copy(&mut self, mode: BindCopy, value: Value) -> Result<Value, String> {
        self.bind_copy_held(mode, value, Some(0))
    }

    /// [`Self::bind_copy`] の本体。`held` は、呼ぶ側が `value` のほかに持っていて数えない参照カウント（ネイティブの
    /// アリーナの、作りたての値を積んだスロット 1 つなど）。`None` なら共有かどうかを見ずに必ず複製する。
    ///
    /// `CopyFreeze` は `let x = <mut 変数>` / `let x = <式>`（ツリーウォーク・最上位・関数の中の slot・ネイティブ）と
    /// `freeze x` の**唯一の実装**で、`freeze x` は `let x = x` と同じ結果になる（同じ値・同じ実行時のフラグ・
    /// python_builtins_plan.md のタスク 1-9）。フリーズは [`Self::freeze_value_in_place`]（コレクションの中の
    /// インスタンスも 1 段不変にする）。
    /// ⚠ 以前は 4 通りあった: `freeze` は**コピーせずその場で**不変にし（同じオブジェクトを持つ相手まで
    ///   不変になる）、`let` はコピーしたがコレクションの中のインスタンスは不変にせず、関数の中の
    ///   `let x = <式>` はインスタンスのときしかコピーしなかった（`let item = xs[0]` が `xs[0]` と共有）。
    pub(crate) fn bind_copy_held(&mut self, mode: BindCopy, value: Value, held: Option<usize>) -> Result<Value, String> {
        // 共有していない値（作りたてのリテラル・スライス・関数の結果など）は写さない。Python のオブジェクト・共有・フリーズするインスタンスの
        // 有無を 1 度の走査で決める（speed_plan.md 3-3）。数・文字列だけのリストは、もっと短い走査で先に決める（2-33。下の走査
        // だけにすると `let ys = [1, 2, 3]` が 60 → 67 ns になった）
        if let (Some(h), Value::List(rc)) = (held, &value) {
            if Self::plain_list_alone(rc, h) {
                crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Bind, &value, true);
                return Ok(value);
            }
        }
        if let Some(h) = held {
            let (mut has_instance, mut has_frozen) = (false, false);
            let unshared = match mode {
                BindCopy::CopyFreeze => Self::walk_unshared::<true>(&value, 1 + h, &mut has_instance, &mut has_frozen),
                BindCopy::DeepCopy => Self::walk_unshared::<false>(&value, 1 + h, &mut has_instance, &mut has_frozen),
            };
            if unshared {
                crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Bind, &value, true);
                // `fixed_list` のフリーズは、インスタンスを含まなくても使っていない確保を切り詰める
                if mode == BindCopy::CopyFreeze && (has_instance || matches!(value, Value::FrozenList { .. })) {
                    self.freeze_value_in_place(&value)?;
                }
                // `mut` は不変のフラグを外す（open_bugs.md #51・利用者の決定 2026-12-15: `copy()` と同じ）。`let` の関数が返した
                // 凍らせた値（`return p`）は誰とも共有していなくてもフラグを持つ。凍らせたものを見たときだけ（作りたての
                // `mut v = V(..)` の経路を重くしない）
                if mode == BindCopy::DeepCopy && has_frozen {
                    Self::unfreeze_in_place(&value);
                }
                return Ok(value);
            }
        }
        // Python のオブジェクトは不変の束縛にできない（pandas_import_plan.md の D-3・1-2）。CPython のオブジェクトは写せず、ほかの
        // 参照から書き換えられるので、`let` / `const` / `freeze` の「変わらない」が成り立たない。静的に分かるもの
        // （CPython のクラスのインスタンス）は型検査が止めるので、ここに来るのは型が `Any` / 関数などの値。
        if mode == BindCopy::CopyFreeze && Self::contains_python_object(&value) {
            return Err(IMMUTABLE_PYTHON_OBJECT.to_string());
        }
        crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Bind, &value, false);
        // `mut x = e` のコピーは書ける（不変のフラグを外す・`copy()` と同じ `deep_copy_unfrozen`・open_bugs.md #51・利用者の決定
        // 2026-12-15）。以前は `deep_copy_value` が `let` の値のフラグまで写し、`mut r = q` の `r.x = ..` が `cannot assign to
        // immutable field` になった
        let copied = match mode {
            BindCopy::DeepCopy => Self::deep_copy_unfrozen(value),
            BindCopy::CopyFreeze => Self::deep_copy_value(value),
        };
        if mode == BindCopy::CopyFreeze {
            self.freeze_value_in_place(&copied)?;
        }
        Ok(copied)
    }

    /// [`Self::bind_copy_held`] の最初の経路: `rc` が `held` 個のほかに参照されず、要素が数・文字列だけか。
    #[inline(never)]
    fn plain_list_alone(rc: &crate::interpreter::ListRef, held: usize) -> bool {
        // ⚠ `list` に弱い参照は無い（D-3・2-4 の ② ⅳ）
        rc.strong_count() <= 1 + held
            && rc.try_borrow().is_ok_and(|xs| xs.iter().all(|v| Self::is_plain_scalar(&v)))
    }

    /// 作りたての値（持ち手が 1 つ）を、写さずにその場で束縛できるなら行って真（[`Self::bind_copy_held`] と同じ結果・speed_plan.md 2-6）。
    /// 偽なら何もしない。対象は、中に共有された値が無いインスタンス（`let` は `__freeze__` の無いクラスだけ・その場でフリーズする）と、
    /// 数・文字列だけのリスト。Python のオブジェクト・Python のオブジェクトを含みうる容器・フックを呼ぶものは対象外。
    pub(crate) fn bind_fresh_in_place(mode: BindCopy, value: &Value) -> bool {
        let freezes = mode == BindCopy::CopyFreeze;
        match value {
            Value::Instance(rc) => {
                if !Self::is_unshared(value, 1) || (freezes && rc.borrow().class().has_freeze_method()) {
                    return false;
                }
                if freezes {
                    Self::freeze_instance(rc);
                } else if rc.borrow().flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
                    // `mut` は不変のフラグを外す（`bind_copy_held` と同じ・open_bugs.md #51）。作りたての値（生成の結果）はフラグを
                    // 持たないので、フラグのあるとき（`let` の値を返した関数の結果）だけ外す（`mut v = V(..)` の経路を重くしない）
                    Self::unfreeze_in_place(value);
                }
            }
            Value::List(rc) => {
                let alone = rc.strong_count() == 1;
                let plain = alone && rc.try_borrow().is_ok_and(|xs| xs.iter().all(|v| Self::is_plain_scalar(&v)));
                if !plain {
                    return false;
                }
            }
            _ => return false,
        }
        crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::Bind, value, true);
        true
    }

    /// `let` 宣言を実行する。
    pub(crate) fn exec_let(
        &mut self,
        name: &str,
        type_ann: Option<&str>,
        expr: &Expr,
    ) -> Result<ExecResult, String> {
        if let Some(e) = self.redeclaration_error(name) {
            return Err(e);
        }
        // mut → let: deep copy してからフリーズする。
        // let → let: そのまま代入（コピー不要・再フリーズ不要）。
        // 式 → let: Instance の場合は deep copy してからフリーズする。
        //   可変コレクション (list[i] など) から取り出した Instance を直接フリーズすると
        //   共有 Rc を通じて元のオブジェクトまで不変化されてしまうため、コピーが必要。
        let source_mutable = if let Expr::Ident { name: src, .. } = expr {
            self.get_var(src).map(|v| v.is_mutable())
        } else {
            None
        };
        let value = self.eval(expr)?;
        // mut の名前 → 複製してフリーズ・let の名前 → そのまま・識別子以外の式（`xs[0]` / `o.f` / `f()` /
        // リテラル）→ 複製してフリーズ。VM の `StoreLocalFromIdent` / `DeclareGlobal` と同じ実装を呼ぶ。
        //
        // ⚠⚠ 識別子以外の式は**常に複製する**（L2）。以前は `Instance` のときだけ複製しており、
        //    コレクションは共有されていた。実測での実害:
        //      mut xs = [[1]]; let item = xs[0]; xs[0].append(9)
        //      → **`let` の `item` が `[1, 9]` に変わる**
        //    リテラルも同じで、`let L = [p]` は `p` を共有していた。
        // ⚠ 式には引き継ぐべき属性が無いので `let → let` の共有には当たらない。
        //    ⇒ 「共有するのは `let → let` のときだけ」の規則どおり複製する。
        let value = self.vm_let_value_from_ident(source_mutable, value)?;
        // 案 B: `float` 注釈なら昇格する（VM の `Op::CoerceFloat` と同じ位置・同じ判断）。
        // ⚠ 複製・フリーズの**後**に置く。昇格後の `Float` はプリミティブなので順序に
        //    意味は無いが、`coerce_binding` を「ストア直前」に固定しておくと VM 側と
        //    位置が揃い、片方だけ動かしたときに差が出にくい。
        let value = coerce_binding(type_ann, value);
        self.declare_var(name.to_string(), Var::new(value, false));
        Ok(ExecResult::Normal)
    }

    /// タプル分解を伴う `let (a, b, ...) = expr` 宣言を実行する。
    pub(crate) fn exec_let_tuple(
        &mut self,
        targets: &[TupleTarget],
        value: &Expr,
    ) -> Result<ExecResult, String> {
        let val = self.eval(value)?;
        let share = self.shares_tuple_source(value);
        self.exec_let_tuple_evaled(targets, val, share)
    }

    /// 最上位の変数の宣言 `stmt`（`let` / `mut` / `const` / 組の分解）を、機械語が計算した右辺の値 `value` で束縛する
    /// （full_compile_plan.md 5-4・D-11）。写し方と再宣言の確かめは VM の `DeclareGlobal` / `LetTuple` と同じ実装を使う。
    #[cfg(feature = "native")]
    pub(crate) fn declare_toplevel(&mut self, stmt: &crate::ast::Stmt, value: Value) -> Result<(), String> {
        use crate::ast::Stmt;
        use crate::vm::compiler::{let_bind, LetBind};
        use crate::vm::op::DeclKind;
        let mut sources: Vec<String> = Vec::new();
        let done = match stmt {
            Stmt::Let(name, ty, e, _) | Stmt::Mut(name, ty, e, _) | Stmt::Const(name, ty, e, _) => {
                let kind = match stmt {
                    Stmt::Mut(..) => DeclKind::Mut,
                    _ => match let_bind(e, |_| None) {
                        LetBind::Share => DeclKind::LetPlain,
                        LetBind::FromName(n) => {
                            sources.push(n.to_string());
                            DeclKind::LetFromIdent(0)
                        }
                        LetBind::CopyFreezeName | LetBind::CopyFreezeExpr => DeclKind::LetFreezeInstance,
                    },
                };
                self.vm_declare_global(name, kind, &sources, coerce_binding(ty.as_deref(), value))
            }
            Stmt::LetTuple { targets, value: e, .. } => {
                let share = self.shares_tuple_source(e);
                self.exec_let_tuple_evaled(targets, value, share).map(|_| ())
            }
            other => unreachable!("not a declaration: {}", crate::toplevel_code::stmt_label(other)),
        };
        // 束縛のエラー（再宣言・組の数の違い）の位置は文（VM の `note_error_site` と同じ）
        done.inspect_err(|e| {
            let Some(span) = stmt.position() else { return };
            if e == crate::interpreter::RAISE_SENTINEL {
                self.add_site_frame_if_bare(span.clone());
            } else {
                self.error_site = Some(span.clone());
            }
        })
    }

    /// `let a, b = <e>` の要素を写さずに共有してよいか（書き換えられない名前・リテラルの組・known_bugs.md #59 の ②）。
    fn shares_tuple_source(&self, e: &Expr) -> bool {
        match crate::vm::compiler::let_bind(e, |_| None) {
            crate::vm::compiler::LetBind::Share => true,
            crate::vm::compiler::LetBind::FromName(n) => self.vm_global_is_mutable(n) == Some(false),
            _ => false,
        }
    }

    /// 評価済みの値でタプル分解宣言を行う（最上位 VM の `Op::LetTuple` 用・#27-c）。
    /// 束縛先が現スコープ（＝グローバル）の場合。
    pub(crate) fn exec_let_tuple_evaled(
        &mut self,
        targets: &[TupleTarget],
        val: Value,
        share: bool,
    ) -> Result<ExecResult, String> {
        for target in targets.iter() {
            match target {
                TupleTarget::Let(n) | TupleTarget::Bare(n) | TupleTarget::Mut(n) => {
                    if let Some(e) = self.redeclaration_error(n) {
                        return Err(e);
                    }
                }
                TupleTarget::Wildcard => {}
            }
        }
        for (i, v) in self.let_tuple_values(targets, val, share)? {
            let mutable = matches!(targets[i], TupleTarget::Mut(_));
            let name = match &targets[i] {
                TupleTarget::Let(n) | TupleTarget::Bare(n) | TupleTarget::Mut(n) => n.clone(),
                TupleTarget::Wildcard => continue,
            };
            self.declare_var(name, Var::new(v, mutable));
        }
        Ok(ExecResult::Normal)
    }

    /// タプル分解の**検査と値の取り出し**（#27-c）。
    ///
    /// ツリーウォーク（`exec_let_tuple`）と VM（`Op::LetTuple` の両経路）の**唯一の実装**。
    /// 型検査・要素数検査・エラー文言・`let` の freeze / `mut` の deep_copy がここに集約されている。
    /// 戻り値は `(targets の index, 束縛する値)` を宣言順に並べたもの（`Wildcard` 以降は打ち切り）。
    ///
    /// ⚠ 「既に宣言済み」検査は**ここに入れない**。最上位はスコープに宣言するので必要だが、
    /// VM のフラット slot には宣言集合が無く、ツリーウォークも反復ごとにスコープを push し直す
    /// ため入れ子では発生しない。束縛先を知っている呼び出し側の責務。
    /// `share` が偽なら、`let` の要素は写して凍らせる（`let x = <書き換えられうる右辺>` と同じ・known_bugs.md #59 の ②）。真なら共有する
    /// （右辺が書き換えられない名前・リテラルの組）。⚠ 以前は `mut` の要素だけ写し、`let p, let q = (v, 1)` の `p` が `mut v` と共有された。
    pub(crate) fn let_tuple_values(
        &mut self,
        targets: &[TupleTarget],
        val: Value,
        share: bool,
    ) -> Result<Vec<(usize, Value)>, String> {
        // 数・文字列だけの組は写しても同じ値で、凍らせるオブジェクトも無い（`is_plain_scalar`）ので、共有する経路を通す。
        // ⚠ 写す経路と共有する経路は別の関数にしておく（`COPY`）: 1 つの関数に両方あると、写す経路を一度も通らない数の組の分解
        //   `let p, let q = (i, 1)` まで 107 → 131 ns になった（known_bugs.md #59 で写すようにしたとき）
        let share = share || matches!(&val, Value::Tuple(t) if t.all_values().iter().all(Self::is_plain_scalar));
        match share {
            true => self.let_tuple_values_with::<false>(targets, val),
            false => self.let_tuple_values_with::<true>(targets, val),
        }
    }

    /// [`Self::let_tuple_values`] の本体。`COPY` なら `let` の要素を写して凍らせ、偽なら共有する（凍らせるだけ）。
    #[inline(never)]
    fn let_tuple_values_with<const COPY: bool>(
        &mut self,
        targets: &[TupleTarget],
        val: Value,
    ) -> Result<Vec<(usize, Value)>, String> {
        let tuple_rc = match val {
            Value::Tuple(rc) => rc,
            _ => {
                return Err(
                    "TypeError: cannot unpack non-tuple value in tuple assignment".to_string(),
                )
            }
        };
        let has_wildcard = targets.iter().any(|t| matches!(t, TupleTarget::Wildcard));
        let named = targets
            .iter()
            .filter(|t| !matches!(t, TupleTarget::Wildcard))
            .count();
        let tlen = tuple_rc.len();
        if has_wildcard {
            if named > tlen {
                return Err(format!(
                    "TypeError: not enough values to unpack (need at least {named}, got {tlen})"
                ));
            }
        } else if named != tlen {
            return Err(format!(
                "TypeError: not enough values to unpack (expected {named}, got {tlen})"
            ));
        }
        let mut out = Vec::with_capacity(named);
        let mut idx = 0usize;
        for (i, target) in targets.iter().enumerate() {
            match target {
                TupleTarget::Wildcard => break,
                TupleTarget::Let(_) | TupleTarget::Bare(_) => {
                    let v = tuple_rc.get(idx).unwrap().clone();
                    let v = match COPY {
                        true => self.bind_copy(crate::interpreter::BindCopy::CopyFreeze, v)?,
                        false => {
                            self.apply_freeze_to_value(&v, false)?;
                            v
                        }
                    };
                    out.push((i, v));
                    idx += 1;
                }
                TupleTarget::Mut(_) => {
                    let v = self.copy_for_store(tuple_rc.get(idx).unwrap().clone());
                    out.push((i, v));
                    idx += 1;
                }
            }
        }
        Ok(out)
    }

    /// `static mut` 変数宣言を実行する。ソース位置をキーに静的セルを確保し、呼び出し間で値を共有する。
    /// 初期値は `mut x = e` と同じに写し、注釈が `float` なら昇格する（open_bugs.md の #57 / #73）。
    pub(crate) fn exec_static_var(
        &mut self,
        name: &str,
        type_ann: Option<&str>,
        expr: &Expr,
        span: &Span,
    ) -> Result<ExecResult, String> {
        let key = (span.file.to_string(), span.line, span.col);
        let cell = if let Some(existing) = self.static_cells.get(&key) {
            existing.clone()
        } else {
            let value = self.eval(expr)?;
            let value = self.bind_copy(crate::interpreter::BindCopy::DeepCopy, value)?;
            let new_cell = Rc::new(RefCell::new(coerce_binding(type_ann, value)));
            self.static_cells.insert(key, new_cell.clone());
            new_cell
        };
        self.declare_var(name.to_string(), Var::new_cell(cell));
        Ok(ExecResult::Normal)
    }

    /// 再代入（`x = e` / `x <op>= e`）のコピー（open_bugs.md #75・利用者の決定 2026-12-15・[`Self::reassign_copy`]）: `mut x = e` と同じく
    /// 共有している値は写す（コピーは不変のフラグを外す）。数・文字列はそのまま。VM は `StoreLocalDeepCopy` / `StoreCellDeepCopy` / `CopyForAssign`。
    pub(crate) fn assign_copy_var(&mut self, name: &str, value: Value) -> Result<Value, String> {
        if Self::is_plain_scalar(&value) {
            return Ok(value);
        }
        let old = self.get_var(name).map(|v| v.get_value()).unwrap_or(Value::None);
        self.reassign_copy(value, 0, &old, 1)
    }

    /// [`Self::assign_copy_var`] のセル版（スロットキャッシュに当たった代入）。
    pub(crate) fn assign_copy_cell(&mut self, cell: &GlobalStore, value: Value) -> Result<Value, String> {
        if Self::is_plain_scalar(&value) {
            return Ok(value);
        }
        let old = cell.get();
        self.reassign_copy(value, 0, &old, 1)
    }

    /// `+=` / `-=` などの複合代入文を実行する。変数の可変性を確認してから演算結果を書き戻す。
    pub(crate) fn exec_compound_assign(
        &mut self,
        name: &str,
        op: &BinOp,
        value: &Expr,
        slot: &crate::ast::SlotCache,
        node_id: u32,
    ) -> Result<ExecResult, String> {
        // `uint` の変数への複合代入（`u += 1`）は読んだ値を `int` にしてから演算する（型検査の `uint_to_int` のフラグ・VM の
        // `compile_compound_assign` と同じ・open_bugs.md #1）
        let to_int = self.annotations.is_uint_to_int(node_id);
        // 絞り込んだ変数の値が `new_type` かもしれないとき（`if x is float: x += 1.0`・open_bugs.md #91）は、値の部分にする
        let as_base = self.annotations.maybe_base(node_id).map(str::to_string);
        let read = |this: &Self, lhs: Value| match &as_base {
            Some(list) => this.new_type_as_base(lhs, list),
            None if to_int => this.uint_to_int(lhs),
            None => Ok(lhs),
        };
        // スロットキャッシュ命中: 読み・書きともスコープ検索なしの直接セルアクセス
        if let Some(idx) = slot.get(self.slot_epoch) {
            let rhs = self.eval(value)?;
            let cell = self.global_slot_cells[idx].clone();
            let lhs = read(self, cell.get())?;
            let result = self.apply_binop_dyn(op, lhs, rhs)?;
            let result = self.assign_copy_cell(&cell, result)?;
            cell.set(result);
            return Ok(ExecResult::Normal);
        }
        let rhs = self.eval(value)?;
        let lhs = match self.get_var(name) {
            Some(v) if !v.is_mutable() => {
                return Err(format!(
                    "TypeError: cannot assign to immutable variable '{name}'"
                ));
            }
            Some(v) => v.get_value(),
            None => return Err(format!("NameError: '{name}' is not defined")),
        };
        let lhs = read(self, lhs)?;
        let value = self.apply_binop_dyn(op, lhs, rhs)?;
        let value = self.assign_copy_var(name, value)?;
        self.assign_var(name, value)?;
        self.try_fill_slot(name, slot);
        Ok(ExecResult::Normal)
    }

    /// 代入文のスロットキャッシュ充填を試みる（変数のスロット化）。
    ///
    /// 条件: `name` がローカルスコープ（1..）に存在せず、グローバルスコープ（0）の
    /// 可変変数として解決されること。`Var::Mutable` は `Var::SlotCell` に昇格し、
    /// セルを `global_slot_cells` レジストリに登録してインデックスを AST に焼き込む。
    ///
    /// 健全性: グローバルは再宣言禁止のためバインディングは固定。`freeze` は
    /// `make_var_immutable` が `SlotCell` を `Immutable` に降格させ `slot_epoch` を
    /// 進めるので、全キャッシュが自動失効する。
    pub(crate) fn try_fill_slot(&mut self, name: &str, slot: &crate::ast::SlotCache) {
        // 現関数のローカル（frame_floor..）に同名があればグローバル解決ではない
        if self.scopes[self.frame_floor..].iter().any(|s| s.contains_key(name)) {
            return;
        }
        let Some(var) = self.scopes[0].get_mut(name) else {
            return;
        };
        let cell = match var {
            Var::SlotCell(rc) | Var::Cell(rc) => GlobalStore::Shared(rc.clone()),
            Var::Global(g) if g.is_mutable() => GlobalStore::Block(*g),
            Var::Mutable(v) => {
                let rc = Rc::new(RefCell::new(std::mem::replace(v, Value::None)));
                *var = Var::SlotCell(rc.clone());
                GlobalStore::Shared(rc)
            }
            Var::Immutable(_) | Var::Global(_) => return,
        };
        let idx = self.global_slot_cells.len();
        if idx >= (u32::MAX - 1) as usize {
            return;
        }
        self.global_slot_cells.push(cell);
        slot.fill(self.slot_epoch, idx as u32);
    }

    // ---------------------------------------------------------------------------
    // Control flow signals
    // ---------------------------------------------------------------------------


    // ---------------------------------------------------------------------------
    // Control flow structures
    // ---------------------------------------------------------------------------

}
