// classes/instantiate.rs — クラスのインスタンス化: instantiate / instantiate_evaled。

use crate::interpreter::value::CsObjectData;
use crate::interpreter::InstRef;
use {
    std::rc::Rc,
    crate::interpreter::{
        value::InitCalc, ClassValue, InstanceData,
        Interpreter, Value,
    },
};

impl Interpreter {
    /// `OSError(errno, strerror, ..)` が作るクラス（CPython の `OSError.__new__`・known_bugs.md の #9）。組み込みの
    /// `OSError`（と別名の `IOError` …）を位置引数 2〜5 個で呼び、最初が errno の表（`os_error_subclass_of`）にある
    /// 整数なら、その派生（`OSError(2, "..")` は `FileNotFoundError`）。ほかはそのまま。
    /// ⚠ 派生を呼んだとき（`PermissionError(2, "..")`）・Python のクラスは呼んだクラスのまま（CPython と同じ）。
    fn os_error_subclass_for(
        &self,
        class: Rc<ClassValue>,
        evaled: &[(Option<String>, Value, bool)],
    ) -> Rc<ClassValue> {
        let is_builtin_os_error = Self::in_exception_hierarchy(&class)
            && matches!(class.name.as_str(), "OSError" | "IOError" | "EnvironmentError" | "WindowsError");
        if !is_builtin_os_error {
            return class;
        }
        let positional: Vec<&Value> = evaled.iter().filter(|(k, _, _)| k.is_none()).map(|(_, v, _)| v).collect();
        let sub = match positional.as_slice() {
            [Value::Int(n), _, ..] if positional.len() <= 5 => crate::interpreter::built_in_types::os_error_subclass_of(*n),
            _ => None,
        };
        match sub.and_then(|name| self.get_val(name)) {
            Some(Value::Class(c)) => c.rc().clone(),
            _ => class,
        }
    }

    /// オブジェクトのメソッドを呼び出して結果を返す。
    ///
    /// 各値型に対してディスパッチを行う:
    /// - `List`: `__iter__()` のみ対応（組み込みジェネレータを返す）
    /// - `Str`: `__iter__()` のみ対応（文字ごとのジェネレータを返す）
    /// - `Instance`: `gen_methods`（ジェネレータメソッド）を優先し、次に通常メソッドを検索
    ///   - 不変インスタンスは `mut self` メソッドを呼べない
    ///   - オーバーロードがある場合は `dispatch_overload` で解決する
    /// - `Dict`: `key()` / `item()` のみ対応
    /// - `Generator`: `next()` のみ対応（枯渇時は `EndOfIteration` エラー）
    ///
    /// - `obj`: メソッドを呼び出す対象の値
    /// - `method_name`: 呼び出すメソッド名
    /// - `args`: 呼び出し引数リスト
    ///
    /// 戻り値: `Ok(Value)` — メソッドの返り値。`Err(message)` — AttributeError 等
    /// 評価済み引数リストでクラスをインスタンス化する（デコレータ適用などに使用）。
    pub(crate) fn instantiate_evaled(
        &mut self,
        class: Rc<ClassValue>,
        evaled: Vec<(Option<String>, Value, bool)>,
    ) -> Result<Value, String> {
        self.instantiate_evaled_from(class, evaled, ArgOrigins::default())
    }

    /// [`Self::instantiate_evaled`] の本体。`origins` は引数の出どころ（分からなければ既定）。
    pub(crate) fn instantiate_evaled_from(
        &mut self,
        class: Rc<ClassValue>,
        mut evaled: Vec<(Option<String>, Value, bool)>,
        origins: ArgOrigins,
    ) -> Result<Value, String> {
        // 組み込みの例外（メソッドもクラス変数も無い・`OSError` の系統を除く）は、引数を `args` と `message` にするだけ（speed_plan.md 2-28。
        // 下の経路と同じ結果: `__init__` もブリッジも無い。キーワード引数は下の経路が `TypeError` にする）
        let slots = class.slots();
        if slots.plain_exception && evaled.iter().all(|(k, _, _)| k.is_none()) {
            // 既定値は覚えたスロットの番号へ（組み込みの例外の既定値はスロットの型そのもの・`defaults_trusted`）
            let mut inst = InstanceData::new_empty(class.clone(), 0);
            for ((_, default_val, mutable), idx) in class.field_defaults.iter().zip(&slots.defaults) {
                match *idx {
                    Some(idx) if slots.defaults_trusted => inst.store_field_trusted(idx, default_val.clone(), *mutable),
                    Some(idx) => {
                        inst.store_field(idx, default_val.clone(), *mutable);
                    }
                    None => {}
                }
            }
            let inst_rc = InstRef::new(inst);
            let args: Vec<Value> = evaled.drain(..).map(|(_, v, _)| v).collect();
            self.recycle_evaled(evaled);
            self.exc_set_args(&inst_rc, args)?;
            return Ok(Value::Instance(inst_rc));
        }
        // パーサが合成した `__init__`（本体が `self.f = f` だけ）は呼ばずに、VM と同じ規則で格納する（10-3・D-11・U-4）。
        // ふつうのクラスなら、インスタンスを包む前に格納する（speed_plan.md 2-6。以前はフィールドごとに `RefCell` を借りていた）
        if let Some(plan) = Self::auto_init_plan(&class).filter(|p| p.direct && Self::auto_init_accepts(p, &evaled)) {
            let mut inst = Self::new_instance_data(&class);
            let r = self.store_auto_init(plan, &mut inst, |i| take_arg(&mut evaled, i), origins, 0);
            self.recycle_evaled(evaled);
            return r.map(|()| Value::Instance(InstRef::new(inst)));
        }
        match class.builtin {
            // `enum`（とそのメンバーのクラス）は呼べない（open_bugs.md #43）。型の分かる呼び出しは静的な `EnumCalled` で、ここに
            // 来るのは値になった `enum` の呼び出し（`fn mk(let c: Any): c(1)`・`map(Mode, xs)`）
            crate::interpreter::BuiltinClass::Ordinary if class.is_enum || class.enum_of.is_some() => {
                return Err(format!("TypeError: enum '{}' cannot be called; name a member instead", class.name))
            }
            crate::interpreter::BuiltinClass::Ordinary => {}
            // `object()` は Arrow のコードからは作れない（タスク 6-10 の決定・Python のコードの `object()` は CPython が作る）。
            // ここに来るのはクラスの値を呼ぶ Arrow のコード（`let c = object; c()`）。
            crate::interpreter::BuiltinClass::Object => {
                return Err("TypeError: object() cannot be called from Arrow code; it is available only in Python \
                            modules (import[py])"
                    .to_string())
            }
            // 唯一の値のクラス（`type(...)()` / `type(NotImplemented)()`・タスク 6-11 / 6-12）は CPython と同じく
            // その値を返す。
            kind @ (crate::interpreter::BuiltinClass::Ellipsis | crate::interpreter::BuiltinClass::NotImplemented) => {
                if !evaled.is_empty() {
                    let shown = if kind == crate::interpreter::BuiltinClass::Ellipsis { "EllipsisType" } else { "NotImplementedType" };
                    return Err(format!("TypeError: {shown} takes no arguments"));
                }
                return Ok(self.builtin_singleton(kind));
            }
        }
        let class = self.os_error_subclass_for(class, &evaled);
        let inst_rc = InstRef::new(Self::new_instance_data(&class));
        // 組み込みの例外の階層は `__init__` より先に `args` と `str(e)` を入れる（CPython の
        // `BaseException.__new__` と同じ・python_builtins_plan.md のタスク 4-2）。`__init__` を書かない
        // Python のクラスも、`super().__init__` を呼ばない `__init__` も、`args` は作るときの位置引数になる。
        // ⚠ キーワード引数を拒むのは `__init__` を持たない（組み込みのまま）ときだけ（CPython と同じ）。
        if Self::in_exception_hierarchy(&class) {
            let args = if self.lookup_method_in_class(&class, "__init__").is_some() {
                evaled.iter().filter(|(k, _, _)| k.is_none()).map(|(_, v, _)| v.clone()).collect()
            } else {
                Self::exc_positional_args(&class, &evaled)?
            };
            self.exc_set_args(&inst_rc, args)?;
        }
        let inst_val = Value::Instance(inst_rc);

        // ── cs-dll / cs-proc ブリッジ経由のコンストラクタ（#22-c で移植）──
        // 以前は `instantiate`（CallArg 版）にしか無く、`instantiate_evaled` は
        // ツリーウォークの `Class` アームからしか呼ばれていなかったため露見していなかった。
        // 22-c で `Namespace` アームを C 軸へ委譲した際に `cs_interop_test.ar` が
        // `TypeError: function takes 0 argument(s), got 1` で落ちて発覚した
        // （ブリッジ分岐が無く、引数無しの Arrow 側 stub `__init__` へ流れていた）。
        // C# のブリッジのクラスはクラス変数に経路を持つ。クラス変数の無いクラス（大半）は引かない（10-1）
        let bridge_var = |key: &str| (!class.class_vars.is_empty()).then(|| class.class_vars.get(key)).flatten();
        if let Some(Value::Str(bp)) = bridge_var("__cs_bridge_path__") {
            let class_name = class.name.clone();
            let bp_path = std::path::PathBuf::from(&**bp);
            let arg_vals: Vec<Value> = evaled.iter().map(|(_, v, _)| v.clone()).collect();
            // ⚠ ブリッジが無ければエラー（6-2。以前は Arrow のスタブの `__init__` へ落ちて、C# のオブジェクトでない
            //   インスタンスを黙って作った）
            let Some(bridge) = crate::interpreter::cs_dll_runtime::get_bridge(&bp_path) else {
                return Err(format!("RuntimeError: the C# bridge DLL is not loaded for '{class_name}'"));
            };
            {
                let handle = crate::interpreter::cs_values::ctor_types(&class, arg_vals.len())
                    .and_then(|types| {
                        crate::interpreter::cs_dll_runtime::call_constructor(&bridge, &class_name, &arg_vals, &types)
                    })
                    .map_err(|e| crate::interpreter::cs_values::tag_error(
                        &format!("CsDll: constructor for '{class_name}' failed"), e))?;
                return Ok(Value::CsObject(crate::interpreter::value::ShRc::new(CsObjectData {
                    class_name: class_name.clone(),
                    handle,
                    bridge_path: bp_path,
                    class: crate::interpreter::PtRef::new(class.clone()),
                    is_proc: false,
                })));
            }
        }
        if let Some(Value::Str(pp)) = bridge_var("__cs_proc_path__") {
            let class_name = class.name.clone();
            let pp_path = std::path::PathBuf::from(&**pp);
            let arg_vals: Vec<Value> = evaled.iter().map(|(_, v, _)| v.clone()).collect();
            let handle =
                crate::interpreter::cs_proc_runtime::call_constructor(&pp_path, &class_name, &arg_vals)
                    .map_err(|e| crate::interpreter::cs_values::tag_error(
                        &format!("CsProc: constructor for '{class_name}' failed"), e))?;
            return Ok(Value::CsObject(crate::interpreter::value::ShRc::new(CsObjectData {
                class_name: class_name.clone(),
                handle,
                bridge_path: pp_path,
                class: crate::interpreter::PtRef::new(class.clone()),
                is_proc: true,
            })));
        }

        // ⚠ 引数の配列は使い終えたら領域へ戻す（copy_alloc_speed_plan.md 7-10。VM の `Call` も `ar_construct_ic` も
        //   領域から取った並びを渡すので、戻さないと生成のたびに並びを 1 つ確保していた）
        // 合成した `__init__` の例外クラス（ふつうのクラスは入口で済ませた）
        if let (Some(plan), Value::Instance(rc)) = (Self::auto_init_plan(&class), &inst_val) {
            if Self::auto_init_accepts(plan, &evaled) {
                // ⚠ 束縛は利用者の `__copy__` を呼びうる。インスタンスは作ったばかりで、利用者のコードからは届かないので、
                //   書くために借りたまま回してよい（以前は `RefCell::replace` で中身を取り出していた。2-2 で中身は確保の中に
                //   置いたので取り出せない。万一届けば、借用のエラーになる〔黙って壊れない〕）
                let r = {
                    let mut inst = rc.borrow_mut();
                    self.store_auto_init(plan, &mut inst, |i| take_arg(&mut evaled, i), origins, 0)
                };
                self.recycle_evaled(evaled);
                return r.map(|()| inst_val);
            }
        }

        // `mut` の仮引数へ行く `let` の値（`let` / `const` の名前）は、写してから渡す（open_bugs.md #70・利用者の決定 2026-12-14）。
        // 型検査は生成の呼び出しで「`mut` の仮引数は `mut` の実引数」を求めないので、写さないと `__init__` の中の書き換えが
        // 呼ぶ側の `let` の値に届き、`let` の不変のフラグのまま入ったフィールドは書けなかった。
        self.copy_let_args_for_mut_init(&class, &mut evaled)?;
        // `head = Node(i, head)` の `head` は、束縛でも `self.next = next` の格納でも写さない（open_bugs.md の #58・`init_moves.rs`）
        let _moved = Self::move_into_init(&class, &mut evaled, origins);

        // Native __init__ dispatch
        // 引数は宣言どおりに束縛し、`let` 仮引数は VM と同じ規則で複製する（6-3）。レシーバは作ったばかりの値。
        // 表に無ければ `None`（表を引くのは 1 回だけ）。
        if let Some(result) = crate::interpreter::native_api::try_dispatch_native_method_evaled(
            self, inst_val.clone(), "__init__", &mut evaled, true,
        ) {
            self.recycle_evaled(evaled);
            result?;
            return Ok(inst_val);
        }
        // 候補は借りて、1 つなら関数の値だけを写して呼ぶ（`lookup_method_in_class` は候補の `Vec` を写す・6-3 と同じ）
        match class.methods.get("__init__").map(Vec::as_slice) {
            Some([init]) => {
                let r = self.exec_fn_evaled(init.clone(), &mut evaled, Some(inst_val.clone()), None);
                self.recycle_evaled(evaled);
                r?;
            }
            Some(init_overloads) => {
                self.dispatch_overload_evaled(
                    init_overloads,
                    evaled,
                    Some(inst_val.clone()),
                    true,
                    None,
                )?;
            }
            None => {}
        }
        Ok(inst_val)
    }

}

/// 生成の引数 `C(a, b, ..)` の出どころのうち、値を写さずに格納してよいと分かるもの（[`Interpreter::store_auto_init`]）。どちらも bit i（i < 32）が
/// 引数 i。
#[derive(Clone, Copy, Default)]
pub(crate) struct ArgOrigins {
    /// 生成の式の結果（object_memory_plan.md 3-1 の ⅳ の ①）。[`Interpreter::is_fresh_construct_unshared`] が真なら、誰とも共有していない。
    pub(crate) built: u32,
    /// この文が書き換える変数の今の値（`head = Node(i, head)` の `head`・open_bugs.md の #6・2026-12-23）。参照カウントが 2（変数と引数）なら、
    /// 文を終えると変数の参照は無くなり、新しいインスタンスだけが持つ。[`Interpreter::reassign_keeps`] の (b) と同じ理由で、中はたどらない。
    /// ⚠ 立てる側は、この引数を読んだ後に変数が書き換えられず、ほかの引数の評価と束縛が利用者のコードを走らせて変数の値に触れないことを
    ///   確かめる（VM は `overwritten_args`・コンパイル済みコードは `GenCtx::mark_overwritten_args`）。
    /// ⚠ 途中で失敗したら、作りかけのインスタンスが参照を放し、変数は元の値のまま。
    pub(crate) overwritten: u32,
    /// 代入先の変数の今の値を中に持ち、その値のほかは誰とも共有していないと、VM が確かめた引数（`x = T(Wrap(x), 1)`・open_bugs.md の #79）。
    pub(crate) proven: u32,
    /// `overwritten` の所に、利用者のほかのコードから届くか（局所変数でない: 大域の変数・フィールド・open_bugs.md の #58）。真なら、手で書いた
    /// `__init__` がほかのコードを走らせうるときは写す（[`Interpreter::move_into_init`]）。
    pub(crate) reachable: bool,
}

impl ArgOrigins {
    /// 引数 `i` の値 `v` が、入れ子の値まで誰とも共有していないと出どころから分かるか（生成の結果か、VM が確かめたもの）。
    pub(super) fn is_built_unshared(self, i: usize, v: &Value) -> bool {
        let built = |v| Interpreter::is_fresh_construct_unshared(v) || Interpreter::is_literal_of_overwritten(v);
        i < 32 && (self.proven & (1 << i) != 0 || self.built & (1 << i) != 0 && built(v))
    }

    /// 引数 `i` の値 `v` を、書き換える変数から新しいインスタンスへ渡してよいか（ほかの持ち主がいない）。
    /// ⚠ `mut` の変数の値は凍っていない（束縛と格納が解く）。凍っていたら偽（今までの経路が解く）。
    pub(super) fn is_overwritten_alone(self, i: usize, v: &Value) -> bool {
        i < 32 && self.overwritten & (1 << i) != 0 && Interpreter::heap_count(v) == Some(2) && !Interpreter::is_frozen_instance(v)
    }
}

/// パーサが合成した `__init__` の直接格納の計画の 1 項目（native_object_access_plan.md 10-3）: 仮引数（`self` を除く）と、
/// 格納するフィールドの番号・可変性（`attr_assign_ic` の外れたときの経路と同じく名前の表 `field_mutability` から取る）。
#[derive(Debug)]
pub(crate) struct AutoInitSlot {
    param: crate::ast::Param,
    idx: usize,
    is_mutable: bool,
    /// 仮引数の注釈が `float`（`int` の値を昇格する・`coerce_binding`）。
    to_float: bool,
    /// フィールドの実行時の型のフラグ（`ClassValue::field_tags`）。
    tag: crate::vm::op::TypeTag,
}

/// [`AutoInitPlan::computed`] の 1 項目（いつも `let` の `int`）。
#[derive(Debug)]
struct ComputedSlot {
    name: String,
    idx: usize,
    value: InitCalc,
}

/// `calc` の値: 引数を格納し終えた `inst` から計算する。64 ビットを超えたら、VM と同じ `OverflowError`。
fn eval_calc(calc: &InitCalc, inst: &InstanceData) -> Result<i64, String> {
    use crate::interpreter::ops::int_overflow;
    let read = |idx: usize, pick: fn(&Value) -> Option<i64>| {
        inst.with_field(idx, pick).flatten().ok_or_else(|| "InternalError: a value template reads a field of another type".to_string())
    };
    match calc {
        InitCalc::Int(n) => Ok(*n),
        InitCalc::Slot(i) => read(*i, |v| if let Value::Int(n) = v { Some(*n) } else { None }),
        InitCalc::Len(i) => read(*i, |v| if let Value::List(l) = v { i64::try_from(l.borrow().len()).ok() } else { None }),
        InitCalc::Neg(e) => eval_calc(e, inst)?.checked_neg().ok_or_else(|| int_overflow(6)),
        InitCalc::Sum(l, minus, r) => {
            let (l, r) = (eval_calc(l, inst)?, eval_calc(r, inst)?);
            if *minus { l.checked_sub(r) } else { l.checked_add(r) }.ok_or_else(|| int_overflow(usize::from(*minus)))
        }
    }
}

/// 生成が `__init__` を呼ぶだけの、ふつうのクラスか（例外の階層でも C# のブリッジでもない）。
pub(super) fn is_ordinary_class(class: &ClassValue) -> bool {
    class.builtin == crate::interpreter::BuiltinClass::Ordinary
        && !Interpreter::in_exception_hierarchy(class)
        && !class.class_vars.contains_key("__cs_bridge_path__")
        && !class.class_vars.contains_key("__cs_proc_path__")
}

/// 合成した `__init__` の直接格納の計画（クラスごとに 1 回作る・クラスの [`crate::interpreter::value::ClassSlots`] が持つ）。
#[derive(Debug)]
pub(crate) struct AutoInitPlan {
    slots: Vec<AutoInitSlot>,
    /// 引数を格納した後に計算して格納するフィールド（クラスの値テンプレート `N`・dependent_types_plan.md の D-7）。
    computed: Box<[ComputedSlot]>,
    /// `computed` の印（[`crate::interpreter::value::init_calc_mark`]）。生成コードが同じ計算をするかを照らす
    calc_mark: i64,
    /// ふつうのクラス（[`Interpreter::instantiate_evaled`] が `new_instance_data` の後で格納だけを行う。例外の階層でも C# の
    /// ブリッジでもない）。
    direct: bool,
    /// 作ったばかりのインスタンスが、入れ子の値まで誰とも共有していないと言えるクラスか（3-1 の ⅳ の ①・
    /// [`Interpreter::is_fresh_construct_unshared`]）: `direct` で、フィールドの既定値がどれも数・文字列などの写さない値
    /// （既定値の `list` などはクラスの既定値と共有して入る・`new_instance_data`）。合成した `__init__` の格納は、どの経路
    /// （直接格納・VM の `self.f = f`・`__cast__` の後）でも「共有していなければ写さない、共有していれば写す」なので、
    /// 作り終えた時点でフィールドの値を持つのはこのインスタンスだけ。
    fresh_unshared: bool,
    /// スロットを持つクラスの可変のフラグの8 バイトごとの `(計画のスロットの bit, そのうち可変のスロットの bit)`（object_memory_plan.md 3-7・
    /// [`Interpreter::new_direct_instance`] がまとめて書く）。raw レイアウトのクラスは空。
    mut_words: Box<[(u64, u64)]>,
}

impl Interpreter {
    /// `class` の `__init__` がパーサの合成したもの（`classes.rs` の `self.f = f` の列・位置を持たない）で、どのフィールドも
    /// ふつうのインスタンスのフィールドなら、その直接格納の計画（クラスの番号ごとに 1 回だけ作る）。
    /// ⚠ 合成したものに限る（U-4 案 1）: 利用者が書いた同じ形の `__init__` は今までどおり呼ぶ（トレースバック・デバッガに出る）。
    ///   目印は文の位置: 合成した文はすべて `Span::unknown()`（行 0）で、パーサが読んだ文は必ず位置を持つ。
    /// ⚠ 計画はクラスの [`crate::interpreter::value::ClassSlots`] に覚える（初めて聞かれたときに作る・speed_plan.md 3-5。以前は
    ///   インタープリタの表をクラスの番号で引いていた・VM の生成の 4%）。
    #[inline]
    fn auto_init_plan(class: &ClassValue) -> Option<&AutoInitPlan> {
        class.slots().auto_init.as_deref()
    }

    /// クラス `class` の生成が、合成した `__init__` で引数を格納するだけで、値の束縛でも利用者のコード（`__copy__` / `__cast__`）が走らないか。
    pub(crate) fn construction_only_stores(class: &ClassValue) -> bool {
        Self::auto_init_plan(class).is_some_and(|p| p.direct) && !class.has_copy_method() && !class.has_cast_method()
    }

    /// [`Self::auto_init_plan`] の計画を作る（`ClassValue::slots` が 1 回だけ呼ぶ）。
    pub(crate) fn build_auto_init_plan(class: &ClassValue) -> Option<Box<AutoInitPlan>> {
        let ov = class.methods.get("__init__")?;
        let [f] = ov.as_slice() else { return None };
        // `import[rs]` の構造体のフィールドは setter を通す（`attr_assign_ic` の外れたときの経路）
        if class.field_index.contains_key("__rs_handle__") {
            return None;
        }
        // 合成したものかの判定はコンパイル済みコードの直接の生成と同じ関数（copy_alloc_speed_plan.md 7-11）
        let (names, values) = crate::ast::synthesized_init(&f.params, &f.body)?;
        let mut slots = Vec::with_capacity(names.len());
        for (attr, p) in names.into_iter().zip(&f.params[1..]) {
            // `static mut`・クラス変数への代入は格納ではない（外れたときの経路が扱う）
            if class.static_vars.contains_key(attr) || class.class_vars.contains_key(attr) {
                return None;
            }
            let idx = *class.field_index.get(attr)?;
            let is_mutable = class.field_mutability.get(attr).copied().unwrap_or(true);
            let to_float = p.type_ann.as_deref().map(|a| crate::ast::c_abi_base_type(a).unwrap_or(a)) == Some("float");
            let tag = class.field_tags.get(idx).copied().unwrap_or(crate::vm::op::TypeTag::Other);
            slots.push(AutoInitSlot { param: p.clone(), idx, is_mutable, to_float, tag });
        }
        let computed = values
            .iter()
            .map(|(n, e)| {
                let slot = |n: &str| class.field_index.get(n).copied();
                Some(ComputedSlot { name: n.to_string(), idx: slot(n)?, value: InitCalc::new(e, &slot)? })
            })
            .collect::<Option<Box<[ComputedSlot]>>>()?;
        let calc_mark = crate::interpreter::value::init_calc_mark(computed.iter().map(|c| (c.idx, &c.value)));
        let direct = is_ordinary_class(class);
        let fresh_unshared = direct && class.field_defaults.iter().all(|(_, v, _)| Self::is_plain_scalar(v));
        let mut mut_words = vec![(0u64, 0u64); if class.raw_layout.is_some() { 0 } else { class.field_count.div_ceil(64) }];
        for s in &slots {
            if let Some((mask, bits)) = mut_words.get_mut(s.idx / 64) {
                *mask |= 1 << (s.idx % 64);
                if s.is_mutable {
                    *bits |= 1 << (s.idx % 64);
                }
            }
        }
        Some(Box::new(AutoInitPlan { slots, computed, calc_mark, direct, fresh_unshared, mut_words: mut_words.into_boxed_slice() }))
    }

    /// `v` が、生成の式の結果をそのまま受け取ったインスタンスとして、入れ子の値まで誰とも共有していないか（3-1 の ⅳ の ①）。
    /// 呼ぶ側（コンパイル済みコードの `xs.append(C(..))`・`C(.., D(..), ..)`）は、値が生成の結果だと生成コードから知らされて
    /// いるときだけ呼ぶ。ここでは、いちばん外の参照がその 1 つだけで、クラスが合成した `__init__` の直接格納で作るもの
    /// （[`AutoInitPlan::fresh_unshared`]）か、手で書いた `__init__` が何も分け合わないもの（`init_moves::is_closed`）かを確かめる。真なら [`Self::is_unshared`] の入れ子の走査を省いてよい（同じ答え）。
    /// ⚠ 生成の結果でない値（関数の戻り値など）に使わないこと（外の参照が 1 つでも、入れ子の値を共有しうる）。
    pub(crate) fn is_fresh_construct_unshared(v: &Value) -> bool {
        match v {
            Value::Instance(rc) => {
                rc.strong_count() == 1
                    && rc.try_borrow().is_ok_and(|inst| {
                        Self::auto_init_plan(inst.class()).is_some_and(|p| p.fresh_unshared) || super::init_moves::is_closed(inst.class())
                    })
            }
            _ => false,
        }
    }

    /// `v` が、代入先の今の値を中に持つリテラル（`b = Box([b])` の `[b]`・open_bugs.md の #79）で、その値のほかは誰とも共有していないか。
    /// 呼ぶ側（コンパイル済みコード）は、リテラルのほかの部分がどれも数・文字列だと分かっているときだけ知らせる。だから、参照が 2 つ（代入先と
    /// リテラル）の要素が代入先の値で、その中はたどらない。生成の結果の要素は [`Self::is_fresh_construct_unshared`]。
    fn is_literal_of_overwritten(v: &Value) -> bool {
        let part = |v: &Value| {
            Self::is_plain_scalar(v)
                || Self::is_fresh_construct_unshared(v)
                || match v {
                    Value::Instance(_) => Self::heap_count(v) == Some(2) && !Self::is_frozen_instance(v),
                    Value::List(_) | Value::Dict(_) | Value::Set(_) | Value::Tuple(_) if Self::heap_count(v) == Some(2) => true,
                    v => Self::is_literal_of_overwritten(v),
                }
        };
        if Self::heap_count(v) != Some(1) {
            return false;
        }
        match v {
            Value::List(l) => l.try_borrow().is_ok_and(|l| l.iter().all(|v| part(&v))),
            Value::Tuple(t) => t.all_values().iter().all(part),
            Value::Dict(d) => d.try_borrow().is_ok_and(|d| d.iter().all(|(_, v)| part(&v))),
            _ => false,
        }
    }

    /// `class` のインスタンスを、コンパイル済みコードが [`Self::new_instance_data`] で作ってから数値の引数をポインタへ直接書いて
    /// よいか（copy_alloc_speed_plan.md 7-11・`new_instance` の `ar_new_instance`）。よいのは、[`Self::instantiate_evaled`] が
    /// `new_instance_data` の後で合成した `__init__` の直接格納だけを行うクラス（ふつうのクラスで、例外の階層でも C# の
    /// ブリッジでもない）で、その格納の順（フィールドの番号）が `slots`（生成コードが宣言から静的に求めた順）と同じとき。
    /// ⚠ 答えはクラスと `slots` だけで決まる（コールバックは箇所ごとのセルに覚えて 2 回目から引かない）。
    pub(crate) fn auto_init_direct_ok(&mut self, class: &Rc<ClassValue>, slots: &[i64]) -> bool {
        Self::auto_init_plan(class).is_some_and(|plan| {
            // 先頭の項目の上の 32 ビットは、続けて計算するフィールドの印
            let mark = |i: usize| if i == 0 { plan.calc_mark } else { 0 };
            plan.direct
                && plan.slots.len() == slots.len()
                && plan.slots.iter().zip(slots).enumerate().all(|(i, (s, &want))| s.idx as i64 | mark(i) == want)
        })
    }

    /// クラスの空のインスタンス（フィールドの既定値は格納済み）。[`Self::instantiate_evaled`] と、合成した `__init__` の
    /// 直接の生成（`ar_new_instance`・7-11）が共有する。
    /// ⚠ 既定値のスロットは覚えた番号（`ClassSlots::defaults`）へ。既定値がどれもスロットの型そのものなら確かめずに入れる（組み込みの例外の生成と
    ///   同じ・speed_plan.md 3-5。以前は既定値ごとに名前の表を引いていた）。
    pub(crate) fn new_instance_data(class: &Rc<ClassValue>) -> crate::interpreter::NewInstance {
        let mut inst = InstanceData::new_empty(class.clone(), 0);
        if class.field_defaults.is_empty() {
            return inst;
        }
        let slots = class.slots();
        for ((_, default_val, mutable), idx) in class.field_defaults.iter().zip(&slots.defaults) {
            match *idx {
                Some(idx) if slots.defaults_trusted => inst.store_field_trusted(idx, default_val.clone(), *mutable),
                Some(idx) => {
                    inst.store_field(idx, default_val.clone(), *mutable);
                }
                None => {}
            }
        }
        inst
    }

    /// コンパイル済みコードの生成（`construct_args`・speed_plan.md 2-6）: ふつうのクラスを合成した `__init__` の直接格納で作れるなら作る。
    /// 引数の配列を組み立てない（`take` が 1 つずつ取り出す。値の種類を先に見る `casts` は、`__cast__` が起きうるか）。作れないなら
    /// 何も取り出さずに `None`。
    /// `origins` は、生成コードが知らせた引数の出どころ（[`ArgOrigins`]）。
    pub(crate) fn construct_direct(
        &mut self,
        class: &Rc<ClassValue>,
        n_args: usize,
        casts: impl Fn(usize, &crate::ast::Param) -> bool,
        take: impl FnMut(usize) -> (Value, bool),
        origins: ArgOrigins,
    ) -> Option<Result<Value, String>> {
        let plan = Self::auto_init_plan(class)?;
        if !plan.direct || plan.slots.len() != n_args || plan.slots.iter().enumerate().any(|(i, s)| casts(i, &s.param)) {
            return None;
        }
        let mut inst = Self::new_instance_data(class);
        Some(self.store_auto_init(plan, &mut inst, take, origins, 0).map(|()| Value::Instance(InstRef::new(inst))))
    }

    /// コンパイル済みコードが合成した `__init__` の格納を自分で行うインスタンス（`ar_new_instance`・copy_alloc_speed_plan.md 7-11・
    /// object_memory_plan.md 3-1 の ⅳ の ②）: [`Self::new_instance_data`] に加えて、スロットを持つクラスなら計画のスロットの可変のフラグを立てておく
    /// （生成コードはポインタへ値を書いて初期化のフラグを立てるが、可変のフラグはプレフィックスの前にあって書かない。`store_auto_init` がスロットごとに書くフラグと同じ）。
    /// ⚠ フラグは計画が8 バイトごとにまとめた bit（[`AutoInitPlan::mut_words`]）で書く（3-7。以前は計画のスロットを 1 つずつ書き、k5 の 3〜4% だった:
    ///   スロットの計画は仮引数を写して持つので大きく、スロットごとに別のキャッシュの行を読む）。
    pub(crate) fn new_direct_instance(class: &Rc<ClassValue>) -> crate::interpreter::NewInstance {
        let mut inst = Self::new_instance_data(class);
        if !inst.has_raw_layout() {
            if let Some(plan) = Self::auto_init_plan(class) {
                inst.apply_mut_words(&plan.mut_words);
            }
        }
        inst
    }

    /// コンパイル済みコードの生成の残り（`ar_init_slots`・3-1 の ⅳ の ②）: [`Self::new_direct_instance`] で作ったインスタンス
    /// `inst` に、生成コードがポインタへ書かなかった引数（`skip` の bit が 0 の引数）を、合成した `__init__` と同じ規則で格納する
    /// （[`Self::store_auto_init`]）。直接格納で作れないクラス・引数の数の違い・`__cast__` が起きうる引数（`casts`）があれば、何も取り出さず
    /// 何も書かずに `None`（呼ぶ側は今までの生成の経路へ回る）。`origins` は [`Self::construct_direct`] と同じ。
    /// ⚠ 値テンプレートの計算（[`AutoInitPlan::computed`]）はしない。生成コードが、自分の書くフィールドも書き終えてから行う。
    pub(crate) fn store_auto_rest(
        &mut self,
        inst: &mut InstanceData,
        n_args: usize,
        casts: impl Fn(usize, &crate::ast::Param) -> bool,
        take: impl FnMut(usize) -> (Value, bool),
        origins: ArgOrigins,
        skip: u32,
    ) -> Option<Result<(), String>> {
        let class = inst.class().clone();
        let plan = Self::auto_init_plan(&class)?;
        let stored = |i: usize| i < 32 && skip & (1 << i) != 0;
        if !plan.direct
            || plan.slots.len() != n_args
            || plan.slots.iter().enumerate().any(|(i, s)| !stored(i) && casts(i, &s.param))
        {
            return None;
        }
        Some(self.store_auto_params(plan, inst, take, origins, skip))
    }

    /// VM の呼び出し（呼ぶオブジェクトがクラス・位置引数だけ・speed_plan.md 3-5）: 合成した `__init__` の直接格納で作れるなら、積み場の引数 `args`
    /// から 1 つずつ取り出して作る（引数の配列 `evaled` を組み立てない。取り出したスロットには `None` が残る）。`mut_mask` の bit i は引数 i が
    /// `mut` の値か（VM の `Call` のレイアウトと同じ）。`origins` は引数の出どころ。作れないなら何も取り出さずに `None`。
    /// ⚠ [`Self::instantiate_evaled`] の入口の経路（`call_value_evaled` から来る）と同じ計画・同じ [`Self::store_auto_init`] なので、同じ値・
    ///   同じエラー。
    pub(crate) fn construct_from_stack(
        &mut self,
        class: &Rc<ClassValue>,
        args: &mut [Value],
        mut_mask: u32,
        origins: ArgOrigins,
    ) -> Option<Result<Value, String>> {
        let plan = Self::auto_init_plan(class)?;
        if !plan.direct || plan.slots.len() != args.len() || plan.slots.iter().zip(args.iter()).any(|(s, v)| Self::may_cast_on_bind(&s.param, v)) {
            return None;
        }
        let mut inst = Self::new_instance_data(class);
        let take = |i: usize| (std::mem::replace(&mut args[i], Value::None), crate::vm::op::arg_is_mut(mut_mask, i));
        Some(self.store_auto_init(plan, &mut inst, take, origins, 0).map(|()| Value::Instance(InstRef::new(inst))))
    }

    /// 合成した `__init__` の直接格納で作れる引数か。偽は `__init__` を呼ぶ経路へ回す: 名前つき引数・個数の違い・`__cast__` が
    /// 起きうる引数（`may_cast_on_bind`）。
    fn auto_init_accepts(plan: &AutoInitPlan, evaled: &[(Option<String>, Value, bool)]) -> bool {
        evaled.len() == plan.slots.len()
            && plan.slots.iter().zip(evaled).all(|(s, (k, v, _))| k.is_none() && !Self::may_cast_on_bind(&s.param, v))
    }

    /// 合成した `__init__` の格納の全部: 引数（[`Self::store_auto_params`]）と、続けて計算するフィールド（クラスの値テンプレート）。
    fn store_auto_init(
        &mut self,
        plan: &AutoInitPlan,
        inst: &mut InstanceData,
        take: impl FnMut(usize) -> (Value, bool),
        origins: ArgOrigins,
        skip: u32,
    ) -> Result<(), String> {
        self.store_auto_params(plan, inst, take, origins, skip)?;
        for c in &plan.computed {
            let n = Value::Int(eval_calc(&c.value, inst)?);
            if let Err(n) = inst.fill_empty_field(c.idx, n, false) {
                Self::store_field_checked(inst, c.idx, &c.name, n, false)?;
            }
        }
        Ok(())
    }

    /// 合成した `__init__` を呼ぶ代わりに、VM と同じ規則で引数をフィールドへ格納する（[`Self::auto_init_accepts`] の後）。引数は
    /// 1 回ずつ `take` で取り出す（呼ぶ側は手放す）。
    /// - 束縛は `try_fast_bind` と同じ規則（`let` で受ける `mut` の値の複製・`float` への昇格・Python のオブジェクトの検査）
    /// - 格納は VM の `self.f = f` と同じ（`attr_assign_ic`: 深いコピー＋`store_field_checked`）。合成した `__init__` は
    ///   自分のクラスの中で走るのでアクセスの検査は常に通る
    /// - ⚠ 束縛で複製した値も格納でもう一度深いコピーをする（VM と同じ手順）。2 度目を省くと、束縛の複製
    ///   （`deep_copy_unfrozen`）でできた値を書き換えた後の深いコピーが重くなった（調査のベンチの k1 の後の k2 が 0.73x）。
    ///   省いても生成は 1.3% しか速くならない
    /// - `origins`: 引数の出どころ（[`ArgOrigins`]）。束縛と格納の「共有していないか」の入れ子の走査を省けるもの（`__copy__` とフリーズの
    ///   解除は今までどおり）
    /// - `skip` の bit i（i < 32）: 引数 i は生成コードがポインタへ書いた（3-1 の ⅳ の ②・[`Self::store_auto_rest`]）。取り出さず、格納もしない
    fn store_auto_params(
        &mut self,
        plan: &AutoInitPlan,
        inst: &mut InstanceData,
        mut take: impl FnMut(usize) -> (Value, bool),
        origins: ArgOrigins,
        skip: u32,
    ) -> Result<(), String> {
        use crate::interpreter::copy_stats::{record, CopyKind};
        use crate::vm::op::TypeTag;
        let boxed = !inst.has_raw_layout();
        for (i, s) in plan.slots.iter().enumerate() {
            if i < 32 && skip & (1 << i) != 0 {
                continue;
            }
            let (v, arg_mut) = take(i);
            // `let` 仮引数 ← `mut` の値、と、`mut` 仮引数 ← `let` の値（写してから渡す・open_bugs.md #70）は写す。
            // `mut` 仮引数 ← `mut` の値・式は写さない（格納が、共有している値だけを写す）
            let copies = s.param.mutable != arg_mut;
            // 作り直さない値（数・文字列）: 昇格だけ（`bind_param_value` と同じ）
            if Self::is_plain_scalar(&v) {
                if copies {
                    record(CopyKind::LetParam, &v, true);
                }
                record(CopyKind::AutoInitStore, &v, true);
                let v = match v {
                    Value::Int(n) if s.to_float => Value::Float(n as f64),
                    v => v,
                };
                // フラグの種類どおりの値を、まだ空のスロットへ（`store_field_checked` と同じ結果）。ほかは検査つきで
                let fits = matches!(
                    (s.tag, &v),
                    (TypeTag::Int, Value::Int(_))
                        | (TypeTag::Float, Value::Float(_))
                        | (TypeTag::Str, Value::Str(_))
                        | (TypeTag::Bool, Value::Bool(_))
                        | (TypeTag::Any | TypeTag::Other, _)
                );
                // raw レイアウトのまだ空のスロット（作りたてで不変でない）: `store_field_checked` の 2 つの確かめは必ず通るので、格納の
                // 型の確かめだけ（同じエラー・speed_plan.md 3-5）
                if !boxed && !inst.slot_initialized(s.idx) && inst.flags() & crate::interpreter::value::INST_IMMUTABLE == 0 {
                    if !inst.store_field(s.idx, v, s.is_mutable) {
                        return Err(format!("TypeError: value does not match declared type of field '{}'", s.param.name));
                    }
                    continue;
                }
                let v = if boxed && fits {
                    match inst.fill_empty_field(s.idx, v, s.is_mutable) {
                        Ok(()) => continue,
                        Err(v) => v,
                    }
                } else {
                    v
                };
                Self::store_field_checked(inst, s.idx, &s.param.name, v, s.is_mutable)?;
                continue;
            }
            Self::check_param_binding(s.param.mutable, &s.param.name, &v)?;
            let moved = origins.is_overwritten_alone(i, &v);
            let hooked = copies && self.has_copy_hook(&v);
            // `__copy__` が返した値は、出どころからは分からない（大域の値を返しうる）
            let known = !hooked && (moved || origins.is_built_unshared(i, &v));
            // 書き換える変数の値は、凍結を解く走査もしない（連なりをたどると、つなぐたびに全体を見る）
            let v = if copies && (hooked || !moved) { self.copy_value_held_known(v, 0, known)? } else { v };
            let v = crate::interpreter::exec::vars::coerce_binding(s.param.type_ann.as_deref(), v);
            // 格納の複製。誰とも共有していない値は写さない（copy_alloc_speed_plan.md 2-3）: 束縛が写した値と、並びから取り出した
            // 作りたての値。出どころから分かる値（`known`）は、たどらずに写さない
            let unshared = known || Self::is_unshared(&v, 1);
            record(CopyKind::AutoInitStore, &v, unshared);
            let v = if unshared { v } else { Self::deep_copy_value(v) };
            Self::store_field_checked(inst, s.idx, &s.param.name, v, s.is_mutable)?;
        }
        Ok(())
    }
}

impl Interpreter {
    /// 手で書いた `__init__` を呼ぶ前に、`mut` の仮引数へ行く `let` の値（`arg_mut` が偽・作り直す値）を写す（open_bugs.md #70）。
    /// コピーは `let` 仮引数へ `mut` の値を渡すときと同じ（`__copy__` を呼び、不変のフラグを外す）。写した値は誰とも共有していないので、
    /// `arg_mut` は偽のまま（`let` 仮引数で受けても、もう一度は写さない）。
    /// ⚠ オーバーロードは呼ぶ前に選べないので、どれかの候補がその位置（名前つき引数は名前）で `mut` の仮引数なら写す。
    fn copy_let_args_for_mut_init(
        &mut self,
        class: &Rc<ClassValue>,
        evaled: &mut [(Option<String>, Value, bool)],
    ) -> Result<(), String> {
        if evaled.iter().all(|(_, v, arg_mut)| *arg_mut || Self::is_plain_scalar(v)) {
            return Ok(());
        }
        let Some(inits) = self.lookup_method_in_class(class, "__init__") else { return Ok(()) };
        let mut positional = 0usize;
        for (key, v, arg_mut) in evaled.iter_mut() {
            let pos = positional;
            if key.is_none() {
                positional += 1;
            }
            if *arg_mut || Self::is_plain_scalar(v) {
                continue;
            }
            let to_mut = inits.iter().any(|f| {
                let params = f.params.iter().filter(|p| p.name != "self");
                match key {
                    Some(k) => params.filter(|p| !p.variadic).any(|p| &p.name == k && p.mutable),
                    None => params.take_while(|p| !p.variadic).nth(pos).is_some_and(|p| p.mutable),
                }
            });
            if to_mut {
                let taken = std::mem::replace(v, Value::None);
                *v = self.copy_value_held(taken, 0)?;
            }
        }
        Ok(())
    }
}

/// 評価済みの引数の配列から `i` 番目を取り出す（`None` が残る）。
fn take_arg(evaled: &mut [(Option<String>, Value, bool)], i: usize) -> (Value, bool) {
    let (_, v, arg_mut) = &mut evaled[i];
    (std::mem::replace(v, Value::None), *arg_mut)
}
