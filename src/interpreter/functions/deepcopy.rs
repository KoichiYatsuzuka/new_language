// functions/deepcopy.rs — 値のディープコピー: deep_copy_value / deep_copy_unfrozen。

use crate::thread_stack;
use crate::interpreter::value::{copy_flat, CopyRules};
use crate::interpreter::{copy_stats, InstRef, ShRc};
use {
    crate::interpreter::{
        InstanceData,
        Interpreter, Value,
    },
};

impl Interpreter {
    /// 格納する値（フィールド・辞書・`append`・`xs[i] = v`・集合の `add`・`mut` の宣言。クロージャの取り込みは [`Self::capture_copy`]）。
    ///
    /// Arrow のコードは写す（L4・`let` の値を共有先から書き換えさせない）。⚠ Python のコードは CPython が実行する
    /// （そこでは参照を共有する）。CPython のオブジェクト（`Value::PyObject`）は写しても同じオブジェクトを指す（`deep_copy_value`）。
    ///
    /// 誰とも共有していない値（[`Self::is_unshared`]・作りたての `Vec3(...)` など）は写さずにそのまま格納する
    /// （copy_alloc_speed_plan.md 2-1）。元を指す者がいないので、写しても違いは観測できない（`deep_copy_value` は
    /// フリーズのフラグも写すので、フラグも同じ）。
    /// ⚠ **値を渡し切って呼ぶこと**（`val` のほかに呼ぶ側がコピーを持たない）。持ったまま呼ぶと参照が 2 個になり、
    ///   共有とみなして写す（遅いだけで結果は同じ）。逆に、持ち主がいる値を「共有していない」と誤ることは無い。
    /// ⚠ コンパイル済みコードのコールバックから来る値は、アリーナのスロットが 1 個持つので必ず写す（2-4 で扱う）。
    pub(crate) fn copy_for_store(&self, val: Value) -> Value {
        Self::store_copy(val)
    }

    /// [`Self::copy_for_store`] の本体（インタープリターの状態を使わない・生成コードがポインタで写すコールバック `copy_for_store` も呼ぶ・
    /// object_memory_plan.md 3-10 の ⅺ）。
    ///
    /// 格納した値は、元が `let` / 凍らせた値でも書ける（不変のフラグを外す・`mut` の束縛〔#51〕・`copy()` と同じ。open_bugs.md #73）。
    /// フラグを外すのは凍らせたインスタンスを見たときだけ（フラグは共有の判定と 1 回の走査で取る）。⚠ それでも格納だけを回すループは
    /// 2〜3.5% 遅くなった（1 回の格納あたり 3〜6 ns・#73 の測定）。
    pub(crate) fn store_copy(val: Value) -> Value {
        Self::store_copy_over(val, || None)
    }

    /// [`Self::store_copy`] で、共有している値でも、格納先の古い値 `old`（呼ばれたら読む）を放せば誰とも共有しないものは写さない（再代入
    /// 〔[`Self::reassign_keeps`]〕と同じ規則・open_bugs.md の #58。`self.head = Node(v, self.head)`・`self.head = self.head.next`）。
    pub(crate) fn store_copy_over(val: Value, old: impl FnOnce() -> Option<Value>) -> Value {
        let mut has_frozen = false;
        let unshared = Self::walk_unshared::<false>(&val, 1, &mut false, &mut has_frozen);
        copy_stats::record(copy_stats::CopyKind::Store, &val, unshared);
        if unshared {
            // 誰とも共有していない凍らせた値（`let` のローカルを返した関数の結果など）はその場で解く。
            // ⚠ 外す経路は cold の別関数に出す（ここに書くと、フラグの無い値の格納まで 5〜14% 遅くなった・#73 の測定）
            if has_frozen {
                Self::unfreeze_stored(&val);
            }
            val
        } else {
            Self::copy_shared_for_store(val, old())
        }
    }

    /// [`Self::store_copy_over`] の、共有している値の経路。`old` は呼ぶ側が読んだ格納先の古い値（参照を 1 つ持つ）。
    #[inline(never)]
    fn copy_shared_for_store(val: Value, old: Option<Value>) -> Value {
        if Self::take_moved_arg(&val) || old.is_some_and(|old| Self::heap_count(&old).is_some() && Self::reassign_keeps(&val, 0, &old, 1)) {
            return val;
        }
        Self::deep_copy_unfrozen(val)
    }

    /// 再代入（`x = e` / `x <op>= e`）のコピー（open_bugs.md #75・利用者の決定 2026-12-15）: `mut x = e` と同じく、共有している値は写す
    /// （コピーは不変のフラグを外す）。`old` は代入先の今の値で、次のどちらかなら写さない（[`Self::reassign_keeps`]）。
    /// - 新しい値が古い値の中にある（`cur = cur.next`）
    /// - 新しい値が古い値を中に持つ（`head = Node(i, head)`）
    /// `new_held` / `old_held` は、呼ぶ側が `new` / `old` のほかに持っていて数えない参照カウント（`old` は代入先の 1 つを除いて数える）。
    pub(crate) fn reassign_copy(&mut self, new: Value, new_held: usize, old: &Value, old_held: usize) -> Result<Value, String> {
        if Self::is_plain_scalar(&new) || Self::reassign_keeps(&new, new_held, old, old_held) {
            return Ok(new);
        }
        // 共有している（`reassign_keeps` の走査は `bind_copy` の走査より緩いだけなので、走査し直さずに写す）
        self.bind_copy_held(crate::interpreter::BindCopy::DeepCopy, new, None)
    }

    /// [`Self::reassign_copy`] が写さずに入れてよいか。代入先だけが持つ古い値の中身は、もともとその変数のものなので:
    /// - (a) 新しい値が古い値の中（インスタンスのスロットを 4 段まで・途中のスロットは親だけが持つ）にあり、ほかに持ち主がいなければ、古い値を
    ///   放すと誰とも共有しない（`cur = cur.next`・`node = node.left`）。
    /// - (b) 共有の判定（[`Self::walk_unshared`] と同じ）で古い値に出会ったら、古い値を持つのが代入先と新しい値の 1 か所だけなら中を
    ///   たどらない（`head = Node(i, head)`）。たどると、つなぐたびに全体を見て O(n²) になる。
    /// 凍らせたフラグを見たら、その場で外す（格納・`mut` の束縛と同じ）。
    /// ⚠ 古い値を先に放してから判定する形は、放した後の判定が残り全体をたどる（`cur = cur.next` で O(n²)・#75 で測った）ので使わない。
    pub(crate) fn reassign_keeps(new: &Value, new_held: usize, old: &Value, old_held: usize) -> bool {
        let old_count = Self::heap_count(old);
        // (a)。古い値のスロットにあるなら、新しい値の参照カウントはちょうど 2 + new_held（値そのもの・持ち主・スロット）。作りたての値（数が
        // 1 + new_held）はスロットを探さない
        if Self::heap_count(new) == Some(2 + new_held)
            && old_count.is_some_and(|c| c <= 1 + old_held)
            && Self::owned_field_path(old, new, 4)
        {
            return true;
        }
        let mut has_frozen = false;
        let exempt = old_count.map(|_| (old, 2 + old_held));
        if Self::walk_unshared_except(new, 1 + new_held, exempt, &mut has_frozen) {
            copy_stats::record(copy_stats::CopyKind::Bind, new, true);
            if has_frozen {
                Self::unfreeze_stored(new);
            }
            return true;
        }
        false
    }

    /// 写し直す種類（[`Self::deep_copy_value`] が作り直すもの）の参照カウント。ほかは `None`。
    pub(crate) fn heap_count(v: &Value) -> Option<usize> {
        match v {
            Value::Instance(rc) => Some(rc.strong_count()),
            Value::List(rc) => Some(rc.strong_count()),
            Value::Set(rc) => Some(rc.strong_count()),
            Value::Dict(rc) => Some(rc.strong_count()),
            Value::Tuple(t) => Some(ShRc::strong_count(t)),
            Value::FrozenSet(t) => Some(ShRc::strong_count(t)),
            Value::FrozenList { state, .. } => Some(state.strong_count()),
            _ => None,
        }
    }

    /// `target` が `parent` のインスタンスのスロット（`depth` 段まで）にあるか。途中のスロットの値は親だけが持つこと（参照カウント 1）。
    /// ⚠ 容器（リスト・辞書）の要素は見ない（大きな配列を代入のたびに走査しない）。
    fn owned_field_path(parent: &Value, target: &Value, depth: u32) -> bool {
        let Value::Instance(rc) = parent else { return false };
        let Ok(inst) = rc.try_borrow() else { return false };
        let found = inst.held_values().any(|v| {
            Self::same_heap_value(&v, target)
                || (depth > 1
                    && matches!(&*v, Value::Instance(c) if c.strong_count() == 1)
                    && Self::owned_field_path(&v, target, depth - 1))
        });
        found
    }

    /// [`Self::walk_unshared`]（`NO_PYTHON` は偽）に、たどらない値 `exempt`（値・許す参照カウント）を足したもの（[`Self::reassign_keeps`] の (b)）。
    /// `exempt` に出会ったら、参照カウントが許す数以下なら中をたどらずに真、超えれば偽。
    fn walk_unshared_except(val: &Value, outer: usize, exempt: Option<(&Value, usize)>, has_frozen: &mut bool) -> bool {
        // 深くつながった値は「共有している」とみなす（[`Self::is_unshared`] と同じ・open_bugs.md の #59）
        if thread_stack::nearly_full() {
            return false;
        }
        if let Some((ex, max)) = exempt {
            if Self::same_heap_value(val, ex) {
                return Self::heap_count(val).is_some_and(|c| c <= max);
            }
        }
        if let Value::Instance(rc) = val {
            let Ok(inst) = rc.try_borrow() else { return false };
            if rc.strong_count() > outer {
                return false;
            }
            if inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
                *has_frozen = true;
            }
            let all = inst.held_values().all(|v| Self::is_plain_scalar(&v) || Self::walk_unshared_except(&v, 1, exempt, has_frozen));
            return all;
        }
        let mut elem = |v: &Value| Self::is_plain_scalar(v) || Self::walk_unshared_except(v, 1, exempt, has_frozen);
        match val {
            Value::Instance(_) => unreachable!("handled above"),
            Value::List(rc) => {
                rc.strong_count() <= outer
                    && rc.try_borrow().is_ok_and(|xs| xs.is_numeric() || xs.iter().all(|v| elem(&v)))
            }
            Value::Set(rc) => rc.strong_count() <= outer && rc.try_borrow().is_ok_and(|xs| xs.iter().all(|v| elem(v))),
            Value::FrozenSet(items) => ShRc::strong_count(items) <= outer && items.iter().all(|v| elem(v)),
            Value::Tuple(t) => ShRc::strong_count(t) <= outer && t.all_values().iter().all(|v| elem(v)),
            Value::Dict(rc) => {
                rc.strong_count() <= outer && rc.try_borrow().is_ok_and(|d| d.iter().all(|(k, v)| elem(&k.key) && elem(&v)))
            }
            Value::FrozenList { state, .. } => state.strong_count() <= outer,
            _ => true,
        }
    }

    /// クロージャが `let` の変数を取り込む写し。格納（[`Self::store_copy`]）と違い、不変のフラグを**保つ**（取り込んだ名前は
    /// `let` のままなので、中身も元と同じく書けない・open_bugs.md #73 で格納だけフラグを外した）。共有していない値は写さない。
    pub(crate) fn capture_copy(val: Value) -> Value {
        let unshared = Self::is_unshared(&val, 1);
        copy_stats::record(copy_stats::CopyKind::Store, &val, unshared);
        if unshared {
            val
        } else {
            Self::deep_copy_value(val)
        }
    }

    /// 参照型の値を再帰的にディープコピーして返す。
    ///
    /// `let` パラメータへのバインド時に呼ばれ、元の可変変数（`mut`）が
    /// 関数内部から変更されることを防ぐ。
    ///
    /// 変換規則:
    /// - `Instance`: フィールドを再帰コピーして新しい `InstanceData` を生成する
    /// - `Dict`: キー・値を再帰コピーして新しい `DictData` を生成する
    /// - `List`: 各要素を再帰コピーする
    /// - その他: プリミティブ・不変型はそのまま返す（Rust の clone でコピー済み）
    pub(crate) fn deep_copy_value(val: Value) -> Value {
        match val {
            Value::Instance(inst_rc) if Self::shares_instance(&inst_rc) => Value::Instance(inst_rc),
            Value::Instance(inst_rc) => {
                let inst = inst_rc.borrow();
                // raw ブロックは POD なので写すだけ（flags・raw フィールドすべて保持）。スロットは写しながら新しいブロックへ置く
                Value::Instance(InstRef::new(InstanceData::copy_mapped(&inst, inst.class().clone(), Self::deep_copy_elem)))
            }
            Value::Dict(d) => {
                let new_dict = Self::dict_copy_with(&d.borrow(), Self::deep_copy_elem, Self::deep_copy_elem);
                Value::Dict(crate::interpreter::DictRef::new(new_dict))
            }
            // 配列の種類を保つ（数の配列は数を写すだけ・2-4 の ②）
            Value::List(items) => {
                Value::List(crate::interpreter::ListRef::from_data(items.borrow().map_copy(|v| Self::deep_copy_elem(&v))))
            }
            // ⚠⚠ **`Set` と `Tuple` のアームが無く、共有されていた**（bug_fix.md B9）。
            //
            // `Tuple` については「`TupleData` は不変なので共有で問題なし」と書かれていたが、
            // **不変なのは容れ物だけで要素は可変**。実測で
            // `mut t = (xs,); mut u = t; u[0].append(9)` が `t` と `xs` の両方を変えた。
            // `Set` は容れ物そのものが可変なので、共有すると
            // `let s = {1}; mut t = s; t.add(9)` で **`let` の `s` が変わる**（実測）。
            // ⇒ どちらも**要素を再帰コピーして新しい実体**にする。
            Value::Set(items) => Value::Set(crate::interpreter::SetRef::new(
                items.borrow().iter().map(Self::deep_copy_elem).collect(),
            )),
            // frozenset も `Tuple` と同じ（容れ物は不変でも要素のインスタンスは可変・タスク 3-1）。
            Value::FrozenSet(items) => {
                Value::FrozenSet(crate::interpreter::ShRc::new(items.iter().map(Self::deep_copy_elem).collect()))
            }
            Value::Tuple(t) => {
                let vals: Vec<Value> = t.all_values().iter().map(Self::deep_copy_elem).collect();
                Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(vals)))
            }
            Value::FrozenList { state, layout } => Self::copy_fixed_list(&state, layout),
            // プリミティブ・関数・クラス等はそのまま返す
            other => other,
        }
    }

    /// `fixed_list` の写し: 中身（数を詰めたバイト列・`FlatListData`）を写し、並び（`FlatLayout`・不変）は共有する。
    /// 要素は数だけなので、入れ子の値を写す必要は無い（フリーズのフラグも無い）。
    /// ⚠ 以前は写さず `state` の参照を共有したので、`let b = a`（`a` は `mut`）の後の `a.append(..)` で `let` の `b` も
    ///   伸び、`let` の仮引数へ渡した `mut` の値を関数が伸ばすと呼んだ側の `let` の写しまで変わった（open_bugs.md の #20）。
    fn copy_fixed_list(
        state: &crate::interpreter::value::FlatListRef,
        layout: ShRc<crate::interpreter::value::FlatLayout>,
    ) -> Value {
        let data: crate::interpreter::value::FlatListData = (*state.borrow()).clone();
        Value::FrozenList { state: crate::interpreter::value::FlatListRef::from_data(data), layout }
    }

    /// 容器の要素の [`Self::deep_copy_value`]。数・文字列はその場で写す（要素ごとに関数を呼ばない・speed_plan.md 3-3）。
    /// スタックの残りが少なければ、再帰せずに写す（`copy_flat`・open_bugs.md の #59）。
    #[inline]
    fn deep_copy_elem(v: &Value) -> Value {
        static RULES: CopyRules = CopyRules {
            child: Interpreter::deep_copy_elem,
            whole: |v| Interpreter::deep_copy_value(v.clone()),
            shares: Interpreter::shares_instance,
            class: |inst| inst.class().clone(),
            unfreeze: false,
        };
        if Self::is_plain_scalar(v) {
            v.clone()
        } else if thread_stack::nearly_full() {
            copy_flat(v, &RULES)
        } else {
            Self::deep_copy_value(v.clone())
        }
    }

    /// コピーも束縛の検査も要らない値か: 数値・真偽値・`None`・文字列（copy_alloc_speed_plan.md 7-10）。どれも
    /// [`Self::deep_copy_value`] が同じ値を返し（[`Self::is_unshared`] は真）、`__copy__` を持たず、Python のオブジェクトでもない。
    /// 束縛（`bind_param_value`）と合成した `__init__` の格納（`store_auto_init`）が、この値の重い経路を飛ばすのに使う。
    #[inline]
    pub(crate) fn is_plain_scalar(val: &Value) -> bool {
        matches!(val, Value::Int(_) | Value::Float(_) | Value::Bool(_) | Value::None | Value::Str(_))
    }

    /// `val` を（入れ子の値も含めて）誰とも共有していないか（12-1・D-13）。いちばん外の参照は `outer` 個まで、
    /// 入れ子の値は 1 個（容れ物の中の 1 つ）まで。[`Self::deep_copy_value`] が新しく作り直すもの（インスタンス・
    /// 辞書〔キーと値〕・リスト・集合・frozenset・タプル）だけを数え、作り直さずに共有するもの（数値・文字列・関数など）は見ない。
    /// ⚠ 借りられない値（`RefCell` が書き込み中）と、スタックの残りが少なくなるまで深い値（open_bugs.md の #59）は「共有している」と
    ///   みなす（写すだけで、結果は同じ）。
    pub(crate) fn is_unshared(val: &Value, outer: usize) -> bool {
        Self::walk_unshared::<false>(val, outer, &mut false, &mut false)
    }

    /// [`Self::is_unshared`] の本体。1 度の走査で、束縛（`bind_copy_held`）が要る 3 つを一緒に決める（speed_plan.md 3-3）:
    /// 共有していないか（戻り値）・インスタンスを含むか（`has_instance` に真を書く。含まなければフリーズは何もしない）・
    /// `NO_PYTHON` なら、CPython のオブジェクトがあれば偽（どこまで見るかは `contains_python_object` と同じ: コレクションの中は見るが、
    /// インスタンスのスロットの中は見ない）。
    /// 凍らせたインスタンス（不変のフラグ）を見たら `has_frozen` に真を書く（`mut` の束縛がフラグを外すかを決める・open_bugs.md #51）。
    /// ⚠ 偽を返したとき、`has_instance` / `has_frozen` は途中までの値（使わない）。
    pub(crate) fn walk_unshared<const NO_PYTHON: bool>(
        val: &Value,
        outer: usize,
        has_instance: &mut bool,
        has_frozen: &mut bool,
    ) -> bool {
        // 要素は、下のアームのある種類だけ呼び直す（ほかは下のアームと同じ。⚠ 要素ごとに呼び直すと、`let ys = xs[2:6]` の
        // 束縛の 1 割近くがここだった・speed_plan.md 2-33）
        let mut elem = |v: &Value| match v {
            v if Self::is_plain_scalar(v) => true,
            Value::Instance(_) | Value::List(_) | Value::Set(_) | Value::FrozenSet(_) | Value::Tuple(_) | Value::Dict(_)
            | Value::FrozenList { .. } => {
                !thread_stack::nearly_full() && Self::walk_unshared::<NO_PYTHON>(v, 1, has_instance, has_frozen)
            }
            Value::PyObject(_) => !NO_PYTHON,
            _ => true,
        };
        match val {
            Value::Instance(rc) => {
                *has_instance = true;
                rc.strong_count() <= outer
                    && rc.try_borrow().is_ok_and(|inst| {
                        if inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
                            *has_frozen = true;
                        }
                        inst.held_values().all(|v| {
                            Self::is_plain_scalar(&v)
                                || (!thread_stack::nearly_full() && Self::walk_unshared::<false>(&v, 1, &mut false, has_frozen))
                        })
                    })
            }
            // 数の配列（2-4 の ②）の要素は数なので見ない
            Value::List(rc) => {
                rc.strong_count() <= outer
                    && rc.try_borrow().is_ok_and(|xs| xs.is_numeric() || xs.iter().all(|v| elem(&v)))
            }
            Value::Set(rc) => rc.strong_count() <= outer && rc.try_borrow().is_ok_and(|xs| xs.iter().all(elem)),
            // ⚠ 以前は frozenset のアームが無く、いつも「共有していない」とみなした（open_bugs.md の #19: 写さずにフリーズしたので、
            //   `let g = fs` が `mut` の元の要素まで不変にした）
            Value::FrozenSet(items) => ShRc::strong_count(items) <= outer && items.iter().all(elem),
            Value::Tuple(t) => ShRc::strong_count(t) <= outer && t.all_values().iter().all(elem),
            Value::Dict(rc) => {
                rc.strong_count() <= outer && rc.try_borrow().is_ok_and(|d| d.iter().all(|(k, v)| elem(&k.key) && elem(&v)))
            }
            // 中身は数だけなので、容れ物の参照だけを数える。⚠ 以前はアームが無く、いつも「共有していない」とみなした（open_bugs.md の
            //   #20: `let b = a` が写さず、`freeze_value_in_place` が `mut` の `a` と共有している確保まで切り詰めた）
            Value::FrozenList { state, .. } => state.strong_count() <= outer,
            Value::PyObject(_) => !NO_PYTHON,
            // `deep_copy_value` が作り直さないもの（そのまま共有する）
            _ => true,
        }
    }

    /// `list` / `dict` の `copy()`: 数えて（`copy_stats`）写す。
    pub(crate) fn explicit_copy(val: Value) -> Value {
        copy_stats::record(copy_stats::CopyKind::Explicit, &val, false);
        Self::deep_copy_unfrozen(val)
    }

    /// `copy()` メソッド用のディープコピー。フリーズ状態をリセットして新鮮な可変インスタンスを返す。
    ///
    /// `deep_copy_value` との違い:
    /// - `Instance`: `immutable = false` に設定し、フィールドの可変性をクラス定義から復元する
    ///   （`let` バインドによるフリーズを解除した独立したコピーを生成する）
    /// - `Dict` / `List`: `deep_copy_value` と同様に再帰コピーする
    /// - その他: `deep_copy_value` と同様にそのまま返す
    pub(crate) fn deep_copy_unfrozen(val: Value) -> Value {
        match val {
            Value::Instance(inst_rc) if Self::shares_instance(&inst_rc) => Value::Instance(inst_rc),
            Value::Instance(inst_rc) => {
                let inst = inst_rc.borrow();
                let class = inst.class().clone();
                // フリーズを解除した新鮮なコピー: INST_IMMUTABLE を除いた既存フラグを継承し、フィールドの可変のフラグをクラスの
                // 宣言から戻す（raw クラスの可変性は field_mutability_vec + フラグで表すので、フラグを下ろすだけで戻る）
                let mut new_inst = InstanceData::copy_mapped(&inst, class, Self::deep_copy_unfrozen_elem);
                // 凍らせていない値のスロットの可変のフラグはクラスの宣言どおり（凍らせると必ず不変のフラグが立つ・`freeze_fields`）なので、
                // 戻すのは凍らせた値だけ（`mut w = <mut の値>` のコピーを重くしない・open_bugs.md #51）
                if inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0 {
                    new_inst.unfreeze_fields();
                }
                Value::Instance(InstRef::new(new_inst))
            }
            Value::Dict(d) => {
                let new_dict = Self::dict_copy_with(&d.borrow(), Self::deep_copy_unfrozen_elem, Self::deep_copy_unfrozen_elem);
                Value::Dict(crate::interpreter::DictRef::new(new_dict))
            }
            Value::List(items) => {
                Value::List(crate::interpreter::ListRef::from_data(items.borrow().map_copy(|v| Self::deep_copy_unfrozen_elem(&v))))
            }
            // ⚠ `deep_copy_value` と**同じ理由**で `Set` / `Tuple` も複製する（B9）。
            //   片方だけ直すと「`copy()` では独立するのに `let` 束縛では共有される」
            //   という食い違いになる。
            Value::Set(items) => Value::Set(crate::interpreter::SetRef::new(
                items.borrow().iter().map(Self::deep_copy_unfrozen_elem).collect(),
            )),
            Value::FrozenSet(items) => {
                Value::FrozenSet(crate::interpreter::ShRc::new(items.iter().map(Self::deep_copy_unfrozen_elem).collect()))
            }
            Value::Tuple(t) => {
                let vals: Vec<Value> = t.all_values().iter().map(Self::deep_copy_unfrozen_elem).collect();
                Value::Tuple(crate::interpreter::ShRc::new(crate::interpreter::TupleData::new(vals)))
            }
            // `deep_copy_value` と同じ（open_bugs.md の #20）
            Value::FrozenList { state, layout } => Self::copy_fixed_list(&state, layout),
            other => other,
        }
    }

    /// 容器の要素の [`Self::deep_copy_unfrozen`]。数・文字列はその場で写す（[`Self::deep_copy_elem`] と同じ近道。`mut x = <let の値>`
    /// のコピーが通る・open_bugs.md #51）。
    #[inline]
    fn deep_copy_unfrozen_elem(v: &Value) -> Value {
        static RULES: CopyRules = CopyRules {
            child: Interpreter::deep_copy_unfrozen_elem,
            whole: |v| Interpreter::deep_copy_unfrozen(v.clone()),
            shares: Interpreter::shares_instance,
            class: |inst| inst.class().clone(),
            unfreeze: true,
        };
        if Self::is_plain_scalar(v) {
            v.clone()
        } else if thread_stack::nearly_full() {
            copy_flat(v, &RULES)
        } else {
            Self::deep_copy_unfrozen(v.clone())
        }
    }

    /// 写し直す種類（[`Self::heap_count`]）の値の、同一性の鍵（ブロックのポインタ）。ほかは `None`。
    /// ⚠ 解放した後は別の値が同じ値を使いうるので、生かしている間だけ鍵にすること。
    pub(crate) fn heap_addr(v: &Value) -> Option<usize> {
        match v {
            Value::Instance(rc) => Some(rc.addr()),
            Value::List(rc) => Some(rc.addr()),
            Value::Set(rc) => Some(rc.addr()),
            Value::Dict(rc) => Some(rc.addr()),
            Value::Tuple(t) => Some(t.addr()),
            Value::FrozenSet(t) => Some(t.addr()),
            Value::FrozenList { state, .. } => Some(state.addr()),
            _ => None,
        }
    }

    /// 2 つの値が同じ実体（同じ `Rc`）か。[`Self::deep_copy_value`] が作り直す種類（インスタンス・リスト・集合・辞書・
    /// タプル）だけを見る。ほかは `false`（数値・文字列などは実体を数える意味が無い）。
    pub(crate) fn same_heap_value(a: &Value, b: &Value) -> bool {
        match (a, b) {
            (Value::Instance(x), Value::Instance(y)) => InstRef::ptr_eq(x, y),
            (Value::List(x), Value::List(y)) => crate::interpreter::ListRef::ptr_eq(x, y),
            (Value::Set(x), Value::Set(y)) => crate::interpreter::SetRef::ptr_eq(x, y),
            (Value::Dict(x), Value::Dict(y)) => crate::interpreter::DictRef::ptr_eq(x, y),
            (Value::Tuple(x), Value::Tuple(y)) => crate::interpreter::ShRc::ptr_eq(x, y),
            (Value::FrozenSet(x), Value::FrozenSet(y)) => crate::interpreter::ShRc::ptr_eq(x, y),
            (Value::FrozenList { state: x, .. }, Value::FrozenList { state: y, .. }) => {
                crate::interpreter::value::FlatListRef::ptr_eq(x, y)
            }
            _ => false,
        }
    }

    /// [`Self::store_copy`] の、誰とも共有していない凍らせた値のフラグを外す経路（まれ）。
    #[cold]
    #[inline(never)]
    fn unfreeze_stored(val: &Value) {
        Self::unfreeze_in_place(val);
    }

    /// 誰とも共有していない値のフリーズを**その場で**解く（[`Self::deep_copy_unfrozen`] が作るコピーと同じフラグにする・
    /// copy_alloc_speed_plan.md 2-2）。インスタンスは不変のフラグを落とし、フィールドの可変性をクラスの定義に戻す。
    /// ⚠ 呼ぶのは [`Self::is_unshared`] が真の値だけ（ほかに持ち主がいる値に呼ぶと、相手の値まで解ける）。
    ///   辞書もキーと値の両方を見る（`deep_copy_unfrozen` は両方を写す・speed_plan.md 3-3）。
    pub(crate) fn unfreeze_in_place(val: &Value) {
        match val {
            Value::Instance(rc) if Self::shares_instance(rc) => {}
            Value::Instance(rc) => {
                let Ok(mut inst) = rc.try_borrow_mut() else { return };
                inst.unfreeze_fields();
                for v in inst.held_values() {
                    Self::unfreeze_child(&v);
                }
            }
            Value::List(rc) => {
                // 数の配列（2-4 の ②）は中に凍らせたものを持たない
                if let Ok(xs) = rc.try_borrow() {
                    if !xs.is_numeric() {
                        xs.iter().for_each(|v| Self::unfreeze_child(&v));
                    }
                }
            }
            Value::Set(rc) => {
                if let Ok(xs) = rc.try_borrow() {
                    xs.iter().for_each(|v| Self::unfreeze_child(&v));
                }
            }
            Value::Dict(rc) => {
                if let Ok(d) = rc.try_borrow() {
                    d.iter().for_each(|(k, v)| {
                        Self::unfreeze_child(&k.key);
                        Self::unfreeze_child(&v);
                    });
                }
            }
            Value::Tuple(t) => t.all_values().iter().for_each(Self::unfreeze_child),
            Value::FrozenSet(items) => items.iter().for_each(Self::unfreeze_child),
            _ => {}
        }
    }

    /// [`Self::unfreeze_in_place`] の、中の値 1 つ。スタックの残りが少なければ再帰せずにたどる（open_bugs.md の #59）。
    fn unfreeze_child(val: &Value) {
        if Self::is_plain_scalar(val) {
            return;
        }
        if thread_stack::nearly_full() {
            Self::unfreeze_flat(val.clone());
        } else {
            Self::unfreeze_in_place(val);
        }
    }

    #[cold]
    #[inline(never)]
    fn unfreeze_flat(val: Value) {
        thread_stack::flat(move || Self::unfreeze_in_place(&val));
    }

    /// `v` が凍らせたインスタンスか（いちばん外の値のフラグだけを見る）。
    pub(crate) fn is_frozen_instance(v: &Value) -> bool {
        matches!(v, Value::Instance(rc) if rc.try_borrow().is_ok_and(|inst| inst.flags() & crate::interpreter::value::INST_IMMUTABLE != 0))
    }

    /// 写さずに共有するインスタンスか（`object()`・タスク 6-10）。フィールドを持たないので、共有しても同一性のほかに
    /// 違いは見えない。写すと別のオブジェクトになり、番兵として働かない（フィールドに入れた `object()` が `is` で偽になる）。
    /// ⚠ スレッドへ送る複製（`Value::deep_clone`）は `Rc` を共有できないので、ここを通らず作り直す。
    fn shares_instance(inst: &InstRef) -> bool {
        match inst.borrow().class().builtin {
            crate::interpreter::BuiltinClass::Ordinary => false,
            crate::interpreter::BuiltinClass::Object
            | crate::interpreter::BuiltinClass::Ellipsis
            | crate::interpreter::BuiltinClass::NotImplemented => true,
        }
    }
}

#[cfg(test)]
#[path = "deepcopy/tests.rs"]
mod tests;
