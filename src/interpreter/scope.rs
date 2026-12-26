// scope.rs — スコープ管理 (push_scope / switch_globals / get_var / declare_var / assign_var)
//
// `Interpreter` のスコープスタック（`Vec<HashMap<String, Var>>`）を操作するメソッド群。
// インデックス 0 がグローバルスコープ、末尾がローカルスコープ（最内部）。
// 変数の検索は末尾（最内部）から先頭（グローバル）へ向かって行われる（レキシカルスコープ規則）。


use super::global_block::GlobalLayout;
use super::{Interpreter, Value, Var};
use std::sync::Arc;

/// 束縛 `v` が組み込み `name` の登録そのもの（同じ名前の `Value::Type`）でないか。
fn shadows(v: &Var, name: &str) -> bool {
    v.with_value(|v| !matches!(v, Value::Type(t) if t == name))
}

impl Interpreter {
    /// 組み込みだけを入れた大域（メインの大域と、各モジュールの大域の雛形）。
    ///
    /// ⚠ 組み込みの並びは**ここ 1 か所**。メインとモジュールで食い違うと、モジュールの中でだけ
    ///   組み込みが見えなくなる。
    pub(super) fn builtin_global_scope(event_loop: &Value) -> super::ScopeMap {
        let mut global = super::ScopeMap::default();
        super::built_in_types::register_builtin_globals(&mut global);
        // Signal: テンプレート型コンストラクタ。Signal[T]() で Value::Signal を生成する。
        global.insert(
            "Signal".to_string(),
            Var::new(Value::Type("Signal".to_string()), false),
        );
        // EventLoop は単一の値（どの大域からも同じものが見える）。
        global.insert("EventLoop".to_string(), Var::new(event_loop.clone(), false));
        global
    }

    /// 今の大域（`scopes[0]`）を `to` の大域へ差し替え、差し替える前の添字を返す
    /// （名前空間の分離・2026-09-26）。
    ///
    /// ⚠ 呼び出し側は**必ず戻す**（`let prev = self.switch_globals(g); …; self.switch_globals(prev);`）。
    ///   失敗（`Err`）で抜けるときも戻すこと。
    /// ⚠ slot キャッシュ（`slot_epoch` で焼いた大域の slot 番号）は進めない。コードは常に自分を
    ///   定義したモジュールの大域で走る（関数値が大域を持ち、呼び出しで差し替える）ので、
    ///   あるコードのキャッシュが別の大域に当たることは無い。
    #[inline]
    pub(crate) fn switch_globals(&mut self, to: u32) -> u32 {
        let prev = self.cur_globals;
        if to != prev {
            self.switch_globals_slow(to);
        }
        prev
    }

    /// コンパイル済みモジュールのコード（DLL の `_tl` / ネイティブのメソッド）を呼ぶ間だけ、そのモジュールの大域に
    /// 差し替える（native_object_access_plan.md 1-7）。`None`（C / C++ の関数）は差し替えない。
    /// 戻り値は [`Self::leave_native_globals`] に渡す。
    /// ⚠ 差し替えるのは DLL を呼ぶ間だけ。引数の評価と書き戻しは呼び出し側の大域で行う。
    pub(crate) fn enter_native_globals(&mut self, globals: Option<u32>) -> Option<u32> {
        globals.map(|g| self.switch_globals(g))
    }

    /// [`Self::enter_native_globals`] の後始末（差し替えた大域を戻す）。
    pub(crate) fn leave_native_globals(&mut self, prev: Option<u32>) {
        if let Some(p) = prev {
            self.switch_globals(p);
        }
    }

    /// ネイティブのメソッド（DLL の `_tl`）を呼ぶ間の文脈: クラスを定義したモジュールの大域（1-7）と、
    /// 入口のクラスの文脈をレシーバのクラスにする（1-9・インタープリタの `run_vm_method` と同じ・`enter_class`）。
    /// 文脈を読むのは `Self`・入れ子の関数とタスクが覚える文脈（`class_context`）。⚠ private / protected の実行時の検査は
    ///   もう文脈を見ない（`getattr` などは public のメンバーだけを見る・object_memory_plan.md 3-26・D-26）。
    /// ⚠ 以前は設定しなかったので、コンパイル済みのメソッドが自分のクラスの private のフィールドを読み書きすると
    ///   `AccessError` になった（自動生成の `__init__` が private のフィールドを設定するだけでも）。
    /// 戻り値は [`Self::leave_native_method`] に渡す。
    pub(crate) fn enter_native_method(
        &mut self,
        globals: u32,
        receiver_class: std::rc::Rc<crate::interpreter::ClassValue>,
    ) -> (Option<u32>, crate::interpreter::vm_toplevel::EntryClass) {
        let g = self.enter_native_globals(Some(globals));
        (g, self.enter_class(Some(receiver_class)))
    }

    /// [`Self::enter_native_method`] の後始末。
    pub(crate) fn leave_native_method(&mut self, prev: (Option<u32>, crate::interpreter::vm_toplevel::EntryClass)) {
        self.leave_class(prev.1);
        self.leave_native_globals(prev.0);
    }

    #[inline(never)]
    fn switch_globals_slow(&mut self, to: u32) {
        // ⚠ 知らない添字（非同期のワーカーへ大域を渡しそこねた等）は差し替えない。
        if to as usize >= self.global_scopes.len() {
            return;
        }
        let cur = self.cur_globals as usize;
        // 今の大域を領域へ戻し、行き先の大域を `scopes[0]` へ持ってくる。
        std::mem::swap(&mut self.scopes[0], &mut self.global_scopes[cur]);
        std::mem::swap(&mut self.scopes[0], &mut self.global_scopes[to as usize]);
        self.cur_globals = to;
    }

    /// 大域 `globals` にある `name` の値（今の大域なら `scopes[0]`、ほかは領域から読む）。無ければ `None`。
    /// 大域を差し替えずに読む（コンパイル済みの関数の宣言を、そのモジュールの大域から引く・1-11）。
    pub(crate) fn global_value_in(&self, globals: u32, name: &str) -> Option<Value> {
        let scope = if globals == self.cur_globals {
            self.scopes.first()?
        } else {
            self.global_scopes.get(globals as usize)?
        };
        scope.get(name).map(|v| v.get_value())
    }

    /// どれかのモジュールの大域にある `name` の値。プログラムの中で 1 つの物しか指さない名前（`cpp_bridge` の構造体のクラスの名前）だけを引く。
    pub(crate) fn global_value_anywhere(&self, name: &str) -> Option<Value> {
        (0..self.global_scopes.len() as u32).find_map(|g| self.global_value_in(g, name))
    }

    /// 組み込みの名前 `name` の、どの大域の宣言にも隠されない値（`__mod__.__builtins__.KeyError`・open_bugs.md の #160）。
    pub(crate) fn builtin_type_value(&self, name: &str) -> Option<Value> {
        let builtins = self.builtin_scope.get_or_init(|| Self::builtin_global_scope(&self.event_loop_value));
        builtins.get(name).map(|v| v.get_value())
    }

    /// モジュールの本体を走らせる枠に入る（名前空間の分離・2026-09-26）。
    ///
    /// 新しい大域（組み込みだけ）を作って `scopes[0]` に据え、**呼び出し側のローカルを隠す**
    /// （関数やブロックの中の `import` でも、モジュールの本体は呼び出し側の名前を見ない）。
    /// 戻り値は [`Self::leave_module_frame`] に渡す。
    pub(super) fn enter_module_frame(&mut self, module: &[String]) -> (u32, Vec<super::ScopeMap>, usize) {
        let fresh = Self::builtin_global_scope(&self.event_loop_value);
        self.global_scopes.push(fresh);
        // このモジュールで定義するクラスの `module_name`（10-8）。
        self.global_module_names
            .push((!module.is_empty()).then(|| std::rc::Rc::from(module.join(".").as_str())));
        let id = (self.global_scopes.len() - 1) as u32;
        let locals = self.scopes.split_off(1);
        let floor = std::mem::replace(&mut self.frame_floor, 1);
        let prev = self.switch_globals(id);
        (prev, locals, floor)
    }

    /// 今の大域（モジュールの大域）から、名前空間に出す名前と値を取り出す。
    ///
    /// ⚠ 組み込み（`int` / `EventLoop` …）は出さない（大域には雛形として入っているだけ）。
    ///   モジュールが同じ名前を宣言し直したもの（`declared` にあるもの）は出す。
    pub(crate) fn module_members(
        &self,
        declared: &std::collections::HashMap<String, bool>,
    ) -> std::collections::HashMap<String, Value> {
        let builtins = Self::builtin_global_scope(&self.event_loop_value);
        self.scopes[0]
            .iter()
            .filter(|(n, _)| !builtins.contains_key(n.as_str()) || declared.contains_key(n.as_str()))
            .map(|(k, v)| (k.clone(), v.get_value()))
            .collect()
    }

    /// [`Self::enter_module_frame`] で入った枠を出る。モジュールの大域は領域に残る
    /// （そのモジュールの関数が後で呼ばれたときに使う）。
    pub(super) fn leave_module_frame(&mut self, saved: (u32, Vec<super::ScopeMap>, usize)) {
        let (prev, locals, floor) = saved;
        // ⚠ 本体の途中で失敗して積んだスコープが残っていれば捨てる。
        self.scopes.truncate(1);
        self.switch_globals(prev);
        self.scopes.extend(locals);
        self.frame_floor = floor;
    }

    /// 非同期タスクへ送る各モジュールの大域の複製と、今の大域の添字と、各大域のモジュールの名前（`async_mgr::TaskEnv`）。
    #[allow(clippy::type_complexity)]
    pub(crate) fn snapshot_globals_for_task(&self) -> (Vec<Vec<(String, Value, bool)>>, u32, Vec<Option<String>>) {
        let globals = (0..self.global_scopes.len())
            .map(|i| {
                self.globals_scope(i)
                    .iter()
                    .map(|(n, v)| (n.clone(), super::async_mgr::clone_for_task(v), v.is_mutable()))
                    .collect()
            })
            .collect();
        // ⚠ `SharedText` はスレッドを越えられないので `String` で送る
        let module_names = self.global_module_names.iter().map(|n| n.as_deref().map(str::to_string)).collect();
        (globals, self.cur_globals, module_names)
    }

    /// 添字 `i` の大域。⚠ 今の大域は `scopes[0]` にある（領域のその添字は空の置きオブジェクト）。
    fn globals_scope(&self, i: usize) -> &super::ScopeMap {
        if i == self.cur_globals as usize { &self.scopes[0] } else { &self.global_scopes[i] }
    }

    /// 非同期タスクへ送る、各モジュールの最上位の変数の置き場の並び（full_compile_plan.md 5-2）。値は
    /// [`Self::snapshot_globals_for_task`] が送り、ワーカーは同じ並びの自分の置き場に入れる。
    pub(crate) fn global_layouts_for_task(&self) -> Vec<Option<Arc<GlobalLayout>>> {
        (0..self.global_scopes.len()).map(|i| self.globals_scope(i).block().map(|b| b.layout().clone())).collect()
    }

    /// 表 `table` のモジュールの最上位の変数の置き場の先頭（生成コードに渡す・`ar_globals_block`）。ふつうは今の大域が持つ。
    /// どの大域も持たなければ `None`。
    pub(crate) fn global_block_of(&self, table: usize) -> Option<*mut u64> {
        let base = |s: &super::ScopeMap| s.block().and_then(|b| b.base_of(table));
        base(&self.scopes[0]).or_else(|| self.global_scopes.iter().find_map(base))
    }

    /// 非同期タスクのワーカーに、送られてきた各モジュールの大域を**同じ添字で**置き、
    /// タスクを出したコードの大域へ切り替える（`async_mgr::TaskEnv`）。
    pub(crate) fn install_task_globals(
        &mut self,
        globals: Vec<Vec<(String, Value, bool)>>,
        cur: u32,
        module_names: Vec<Option<String>>,
        layouts: Vec<Option<Arc<GlobalLayout>>>,
    ) {
        debug_assert_eq!(self.cur_globals, 0, "a fresh worker starts in its main globals");
        for ((i, entries), layout) in globals.into_iter().enumerate().zip(layouts) {
            if i == 0 {
                if let Some(l) = layout {
                    self.scopes[0].attach_block(l);
                }
                for (n, v, m) in entries {
                    self.scopes[0].insert(n, Var::new(v, m));
                }
            } else {
                let mut g = Self::builtin_global_scope(&self.event_loop_value);
                if let Some(l) = layout {
                    g.attach_block(l);
                }
                for (n, v, m) in entries {
                    g.insert(n, Var::new(v, m));
                }
                self.global_scopes.push(g);
                // ⚠ ワーカーでクラスを定義することは無い（送られてきたクラスは `module_name` を自分で持っている）が、
                //   型の照合が今の大域のモジュールの名前を見る（known_bugs.md #30・`type_answer`）ので送られてきた
                //   名前を置く。以前は `None` で埋めていた。
                self.global_module_names.push(module_names.get(i).cloned().flatten().map(|n| std::rc::Rc::from(n.as_str())));
            }
        }
        // ⚠ 具体化のキャッシュを組み直す（D36・タスク 2-16）。具体化のクラス・関数もワーカーへの複製なので、親の登録は使えない。
        //   各大域の具体化（`Box[int]`）を、同じ大域のテンプレートの番号（`TemplateId`・複製しても同じ）に結び付け直す。
        for g in 0..self.global_scopes.len() as u32 {
            self.switch_globals(g);
            let instances: Vec<(String, Value)> = self.scopes[0]
                .iter()
                .filter(|(n, _)| n.ends_with(']'))
                .map(|(n, v)| (n.clone(), v.get_value()))
                .collect();
            for (name, value) in instances {
                self.register_mono_instance(&name, &value);
            }
        }
        self.switch_globals(cur);
    }

    /// 新しいローカルスコープをスタックに積む。
    /// ブロック・関数・if/while/for の実行開始時に呼ぶ。
    pub(super) fn push_scope(&mut self) {
        self.scopes.push(Default::default());
    }


    /// 今の大域（`scopes[0]`）だけから引く。コンパイル済みのコードが名前で引く値（クラス・大域の変数）はどれもそのモジュールの大域に
    /// あり（ローカルはレジスタにある）、呼ぶ間は大域をそのモジュールのものに差し替えている（`enter_native_globals`）。
    /// ⚠ [`Self::get_var`] はローカルの枠を先に見るので、非同期タスクの本体が捕まえた入口の同じ名前（`class P`）を引いた
    ///   （open_bugs.md #55: タスクの中でコンパイル済みの関数の `P(..)` が入口の `P` を作った）。
    pub(super) fn global_var(&self, name: &str) -> Option<&Var> {
        self.scopes[0].get(name)
    }

    /// 指定名の変数エントリ（`Var`）を内側スコープから外側スコープへ向けて検索する。
    ///
    /// - `name`: 検索する変数名
    ///
    /// 戻り値: 見つかった `Var` への参照、存在しない場合は `None`
    pub(super) fn get_var(&self, name: &str) -> Option<&Var> {
        // 現関数のローカル（frame_floor..）を最内部から外側へ検索し、なければグローバル（0）を見る。
        // 呼び出し元のローカル（1..frame_floor）はレキシカル隔離のため走査しない。
        for scope in self.scopes[self.frame_floor..].iter().rev() {
            if let Some(v) = scope.get(name) {
                return Some(v);
            }
        }
        self.scopes[0].get(name)
    }

    /// 組み込み名がユーザーの束縛でシャドウされているか（#15d）。
    ///
    /// 呼び先の振り分けが「名前が組み込みと一致するか」だけを見ていると、
    /// `let repr = my_fn` としても組み込みが横取りする。`Resolution` は使えない —
    /// リゾルバが処理するのはトップレベル関数の本体だけで、**モジュール最上位・
    /// テンプレート本体・合成 AST は常に `Unresolved`** だからである
    /// （`Unresolved` は「シャドウが無い」を意味しない）。よって実際の束縛を見る。
    ///
    /// ⚠ `Value::Type(name)` は**組み込み登録そのもの**なのでシャドウとみなさない。
    /// `register_builtin_globals` が `len` を型値としてグローバルに置いており
    /// （ネイティブの `cb_get_global("len")` 用）、これを除かないと `len()` が
    /// 組み込み経路から `call_type_by_name_evaled` へ逸れる。そちらには
    /// `Value::PyObject` のアームが無いので **`len(py_obj)` が壊れ**、
    /// 組み込み経路を保つ VM 側とも食い違う。
    pub(crate) fn builtin_is_shadowed(&self, name: &str) -> bool {
        match self.get_var(name) {
            None => false,
            Some(v) => shadows(v, name),
        }
    }

    /// グローバルスコープ側だけを見た同判定（VM 用・#15d）。
    /// VM はローカルのシャドウをコンパイル時に `slots.contains_key` で除外済みなので、
    /// 実行時に見る必要があるのはグローバルだけ。
    pub(crate) fn builtin_is_shadowed_global(&self, name: &str) -> bool {
        match self.scopes[0].get(name) {
            None => false,
            Some(v) => shadows(v, name),
        }
    }

    /// 指定名の変数の値だけをクローンして返す。
    /// セル（クロージャキャプチャ）がある場合はセルの値を返す。
    /// 変数が存在しない場合は `None`。
    pub(crate) fn get_val(&self, name: &str) -> Option<Value> {
        self.get_var(name).map(|v| v.get_value())
    }

    /// VM デバッガ: 停止スコープから名前引きで値を取る（`LoadName` op）。
    /// 束縛が無ければ組み込みの値（名前の探索の最後の段・タスク 1-7）。
    pub(crate) fn vm_load_name(&mut self, name: &str) -> Option<Value> {
        self.get_val(name).or_else(|| self.builtin_value(name))
    }

    /// VM デバッガ: `let dbg::name = expr` を停止スコープへ宣言する（`DeclareName` op）。
    /// 非識別子ソースの `let` 意味論に合わせ、常に deep_copy + freeze する（L2・`bind_copy`）。
    /// ⚠ 以前は `Instance` のときだけ複製していた（L2 の直し漏れ・native_object_access_plan.md 1-6）。
    pub(crate) fn vm_declare_debug(&mut self, name: &str, value: Value) -> Result<(), String> {
        let v = self.bind_copy(super::BindCopy::CopyFreeze, value)?;
        self.declare_var(name.to_string(), Var::new(v, false));
        Ok(())
    }

    /// 最内部スコープに新しい変数を宣言する。
    /// 同名の変数が同スコープ内に既に存在する場合は上書きされる。
    ///
    /// - `name`: 変数名
    /// - `var`: 値と可変フラグを含む `Var`
    ///
    /// パニック: スコープスタックが空のとき（`new()` 後は発生しない）
    pub(super) fn declare_var(&mut self, name: String, var: Var) {
        self.scopes.last_mut().unwrap().insert(name, var);
    }

    /// 既存の変数に新しい値を代入する。内側スコープから外側スコープへ向けて変数を検索する。
    ///
    /// - `name`: 代入先の変数名
    /// - `value`: 新しい値
    ///
    /// 戻り値: `Ok(())` — 成功。`Err(message)` — 変数未定義 (`NameError`) または不変変数 (`TypeError`)
    pub(super) fn assign_var(&mut self, name: &str, value: Value) -> Result<(), String> {
        // 現関数のローカル（frame_floor..）を内側から検索し、なければグローバル（0）。
        let floor = self.frame_floor;
        for scope in self.scopes[floor..].iter_mut().rev() {
            if let Some(v) = scope.get_mut(name) {
                if !v.is_mutable() {
                    return Err(format!(
                        "TypeError: cannot assign to immutable variable '{name}'"
                    ));
                }
                v.set_value(value);
                return Ok(());
            }
        }
        if let Some(v) = self.scopes[0].get_mut(name) {
            if !v.is_mutable() {
                return Err(format!(
                    "TypeError: cannot assign to immutable variable '{name}'"
                ));
            }
            v.set_value(value);
            return Ok(());
        }
        Err(format!("NameError: '{name}' is not defined"))
    }

    /// 変数を不変（`Immutable`）に変更する（`freeze` 文で使用）。
    /// `Cell` 変数（クロージャにキャプチャ済み）は freeze できない。
    /// `SlotCell`（スロットキャッシュ昇格済み）は値スナップショットで `Immutable` に戻し、`Global` は置き場のセルの状態を変え、
    /// `slot_epoch` を進めて全 AST スロットキャッシュを無効化する。
    pub(super) fn make_var_immutable(&mut self, name: &str) {
        // 対象スコープの index を先に確定する（現関数のローカル frame_floor.. を内側から、なければグローバル 0）。
        let floor = self.frame_floor;
        let mut idx: Option<usize> = None;
        for i in (floor..self.scopes.len()).rev() {
            if self.scopes[i].contains_key(name) {
                idx = Some(i);
                break;
            }
        }
        let idx = match idx {
            Some(i) => i,
            None if self.scopes[0].contains_key(name) => 0,
            None => return,
        };
        self.make_immutable_in(idx, name);
    }

    /// スコープ `idx` の変数を不変にする（[`Self::make_var_immutable`]）。
    pub(super) fn make_immutable_in(&mut self, idx: usize, name: &str) {
        let mut freeze_slot = false;
        if let Some(v) = self.scopes[idx].get_mut(name) {
            match v {
                Var::Mutable(val) => {
                    *v = Var::Immutable(std::mem::replace(val, Value::None));
                }
                Var::SlotCell(rc) => {
                    let snapshot = rc.borrow().clone();
                    *v = Var::Immutable(snapshot);
                    freeze_slot = true;
                }
                Var::Global(g) if g.is_mutable() => {
                    g.freeze();
                    freeze_slot = true;
                }
                Var::Immutable(_) | Var::Cell(_) | Var::Global(_) => {}
            }
        }
        if freeze_slot {
            self.slot_epoch += 1;
        }
    }
}
