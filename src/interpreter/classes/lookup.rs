// classes/lookup.rs — 継承チェーン探索と値コピー: lookup_method_in_class / lookup_class_var / copy_value。

use {
    std::rc::Rc,
    crate::interpreter::{
        ClassValue, FnValue,
        Interpreter, Value,
    },
};

impl Interpreter {
    /// メソッドをクラスから検索する。クラス本体の `methods` マップのみを参照する。
    ///
    /// 注意: クラス間継承は無効化されており、trait ベースの継承のみパース時にサポートされる。
    ///
    /// - `class`: 検索対象のクラス定義
    /// - `method_name`: 検索するメソッド名
    ///
    /// 戻り値: `Some(Vec<Rc<FnValue>>)` — オーバーロード候補リスト。`None` — 見つからない
    pub(crate) fn lookup_method_in_class(
        &self,
        class: &Rc<ClassValue>,
        method_name: &str,
    ) -> Option<Vec<Rc<FnValue>>> {
        if let Some(overloads) = class.methods.get(method_name) {
            return Some(overloads.clone());
        }
        // クラス間継承は無効。trait ベースの継承はパース時にのみサポートされる。
        None
    }

    /// `class` が持つ、大域 `globals` で書いた型 `ty` への変換（`__cast__[T]`）。
    ///
    /// メソッドの名前の `T` は、クラスを宣言したモジュールで書いた綴りなので、クラスは綴りではなく指すクラスで比べる（`a.ar` の `__cast__[Dog]` は
    /// 入口から `x => a.Dog` と書いて呼べ、入口の別の `Dog` への変換ではない）。クラスでない型（`int`・`list[int]`・trait）は綴りで比べる。
    pub(crate) fn cast_method(&self, class: &Rc<ClassValue>, ty: &str, globals: u32) -> Option<Vec<Rc<FnValue>>> {
        if !class.has_cast_method() {
            return None;
        }
        let class_in = |globals: u32, name: &str| {
            let globals = if globals == crate::interpreter::value::GLOBALS_OF_CALLER { self.cur_globals } else { globals };
            match self.type_value_in(globals, name) {
                Some(Value::Class(c)) => Some(c),
                _ => None,
            }
        };
        let want = class_in(globals, ty);
        let mut casts = class.methods.iter().filter_map(|(key, fns)| Some((key.strip_prefix("__cast__[")?.strip_suffix(']')?, fns)));
        let found = casts.find(|(name, fns)| match (&want, fns.first().and_then(|f| class_in(f.globals, name))) {
            (Some(a), Some(b)) => a.desc == b.desc,
            (None, None) => *name == ty,
            _ => false,
        });
        found.map(|(_, fns)| fns.clone())
    }

    /// `const` クラス変数をクラスの `class_vars` から検索する。
    ///
    /// 現在はクラス変数の継承（基底クラスへの遡及検索）は未実装。
    ///
    /// - `class`: 検索対象のクラス定義
    /// - `name`: クラス変数名
    ///
    /// 戻り値: `Some(Value)` — クラス変数の値。`None` — 見つからない
    pub(crate) fn lookup_class_var(class: &Rc<ClassValue>, name: &str) -> Option<Value> {
        class.class_vars.get(name).cloned()
        // 注: 基底クラスへの遡及検索にはスコープへのアクセスが必要なため、現在は未実装
    }

    /// インスタンス値をコピーする。
    ///
    /// 優先順位:
    /// 1. インスタンスのクラスに `__copy__` メソッドが定義されており、引数なし（`self` のみ）で
    ///    呼び出せるオーバーロードがあれば、それを呼び出す。
    /// 2. `__copy__` が存在しないか引数なしで呼び出せるオーバーロードがなければ、
    ///    `deep_copy_unfrozen` によるデフォルトのディープコピーを実行する。
    ///    `let` バインドのフリーズを解除し、新鮮な可変インスタンスとして返す。
    ///
    /// インスタンス以外の値（List / Dict 等）は `deep_copy_unfrozen` を使用する。
    ///
    /// メモリ不足などでコピーがパニックした場合は `MemoryError` を返す。
    pub(crate) fn copy_value(&mut self, val: Value) -> Result<Value, String> {
        self.copy_value_held(val, 0)
    }

    /// [`Self::copy_value`] の本体。`held` は、呼ぶ側が `val` のほかに持っていて、束縛が済むまで誰からも見えない
    /// 参照カウント（評価済みの引数の配列の 1 個など）。
    ///
    /// 誰とも共有していない値（[`Self::is_unshared`]・作りたての `Vec3(...)` など）は写さずにそのまま渡す
    /// （copy_alloc_speed_plan.md 2-2）。コピーと同じフラグになるよう、フリーズはその場で解く（[`Self::unfreeze_in_place`]）。
    /// ⚠ `__copy__` を持つクラスの値は今までどおり `__copy__` を呼ぶ（利用者のコードが走る）。
    /// ⚠⚠ `held` を多く数えると、持ち主のいる値を写さずに渡してしまう（`let` の仮引数が外から書き換わる）。
    ///   確かに数えられる分だけを渡すこと。少なく数えるのは安全（写すだけ）。
    pub(crate) fn copy_value_held(&mut self, val: Value, held: usize) -> Result<Value, String> {
        self.copy_value_held_known(val, held, false)
    }

    /// [`Self::copy_value_held`] で、`known_unshared` が真なら「共有していないか」の走査を省く（呼ぶ側が確かめた・
    /// `Interpreter::is_fresh_construct_unshared`・3-1 の ⅳ の ①）。`__copy__` とフリーズの解除は同じ。
    pub(crate) fn copy_value_held_known(&mut self, val: Value, held: usize, known_unshared: bool) -> Result<Value, String> {
        let fresh = (known_unshared || Self::is_unshared(&val, 1 + held)) && !self.has_copy_hook(&val);
        crate::interpreter::copy_stats::record(crate::interpreter::copy_stats::CopyKind::LetParam, &val, fresh);
        if fresh {
            Self::unfreeze_in_place(&val);
            return Ok(val);
        }
        self.copy_value_uncounted(val)
    }

    /// `val` がインスタンスで、そのクラスが `__copy__` を持つか（[`Self::copy_value_uncounted`] が呼ぶもの）。
    pub(crate) fn has_copy_hook(&self, val: &Value) -> bool {
        match val {
            Value::Instance(rc) => {
                // ⚠ 以前は `lookup_method_in_class` が候補の `Vec` を写していた（呼び出しのたびに確保・6-3）。
                //   その後も名前で引いていた（`contains_key`）のを、クラスごとのフラグにした（7-1）
                rc.borrow().class().has_copy_method()
            }
            _ => false,
        }
    }

    /// [`Self::copy_value`] の本体（診断 `copy_stats` に数えない。利用者が書いた `x.copy()` は別の種類として数える）。
    pub(crate) fn copy_value_uncounted(&mut self, val: Value) -> Result<Value, String> {
        // `__copy__` を持たないクラス（ほとんど）は名前で引かない（クラスごとのフラグ・7-1）
        let hooked = match &val {
            Value::Instance(inst_rc) => {
                let inst = inst_rc.borrow();
                inst.class().has_copy_method().then(|| inst.class().clone())
            }
            _ => None,
        };
        if let Some(class) = hooked {
            if let Some(overloads) = self.lookup_method_in_class(&class, "__copy__") {
                // 引数なし（self のみ）で呼び出せるオーバーロードを選別する
                let callable: Vec<Rc<FnValue>> = overloads
                    .into_iter()
                    .filter(|f| {
                        f.params
                            .iter()
                            .filter(|p| p.name != "self")
                            .all(|p| p.default.is_some() || p.variadic)
                    })
                    .collect();
                if !callable.is_empty() {
                    return if callable.len() == 1 {
                        self.exec_fn(callable[0].clone(), &[], Some(val), None)
                    } else {
                        self.dispatch_overload(callable, &[], Some(val), None)
                    };
                }
            }
        }
        // デフォルト: フリーズ解除ディープコピー（パニック=メモリ不足を RuntimeError に変換）
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Interpreter::deep_copy_unfrozen(val)
        }))
        .map_err(|_| "MemoryError: insufficient memory for copy".to_string())
    }
}
