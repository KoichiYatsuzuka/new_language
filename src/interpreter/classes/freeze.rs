// classes/freeze.rs — インスタンスの freeze とフラットレイアウト化: try_flat_freeze、build_flat_layout_from_instance、write_flat_instance、freeze_instance、apply_freeze_to_value。

use {
    std::rc::Rc,
    crate::interpreter::{
        ClassValue, InstanceData,
        Interpreter, Value,
    },
};

impl Interpreter {
    /// インスタンスを不変化する: `immutable = true` にセットし、すべての `mut` フィールドを不変にする。
    ///
    /// `let` バインドされたインスタンスに適用される。以降は `mut self` メソッド呼び出しが禁止される。
    ///
    /// - `inst_rc`: 不変化するインスタンスへの共有参照
    /// 同一クラス・全フィールドが SWD 型（int/float または別の SWD クラス）の
    /// `Value::List` を平坦バイト配列に変換する。
    /// 変換できない場合は `None` を返す。フィールドはアルファベット順で格納される。
    pub(crate) fn try_flat_freeze(items: &[Value]) -> Option<Value> {
        if items.is_empty() {
            return None;
        }
        let first_rc = match &items[0] {
            Value::Instance(rc) => rc.clone(),
            _ => return None,
        };
        let class = first_rc.borrow().class().clone();
        let class_name = class.name.clone();

        let layout = {
            let inst = first_rc.borrow();
            Self::build_flat_layout_from_instance(&inst, class.clone())?
        };

        let mut data: Vec<u8> = Vec::with_capacity(items.len() * layout.stride);
        for item in items {
            let inst_rc = match item {
                Value::Instance(rc) => rc.clone(),
                _ => return None,
            };
            let inst = inst_rc.borrow();
            if inst.class().name != class_name { return None; }
            Self::write_flat_instance(&inst, &layout.fields, &mut data)?;
        }

        let len = items.len();
        Some(Value::FrozenList {
            state: crate::interpreter::value::SharedColl::from_data(crate::interpreter::value::FlatListData {
                data,
                len,
                allocated_size: len,
            }),
            layout: crate::interpreter::value::ShRc::new(layout),
        })
    }

    /// インスタンスの fields から `FlatLayout` を再帰的に構築する。
    pub(crate) fn build_flat_layout_from_instance(
        inst: &InstanceData,
        class: Rc<ClassValue>,
    ) -> Option<crate::interpreter::value::FlatLayout> {
        // スロットごとに 1 つの名前（無修飾の名前があればそれ、無ければ trait の修飾名）を選ぶ。2 つの trait が持つ同名の
        // フィールドは修飾名だけを持つ別々のスロット（open_bugs.md #43）なので、無修飾の名前だけを数えるとスロットを落とす
        let mut names: Vec<Option<&String>> = vec![None; inst.class().field_count];
        for (name, &idx) in inst.class().field_index.iter() {
            let Some(slot) = names.get_mut(idx) else { continue };
            if slot.is_none() || (slot.is_some_and(|n| n.contains("::")) && !name.contains("::")) {
                *slot = Some(name);
            }
        }
        let mut flds_idx: Vec<(usize, String, crate::interpreter::value::FlatFieldTy)> = Vec::new();
        for (idx, name) in names.iter().enumerate() {
            let name = (*name)?;
            let val = inst.field_value(idx)?;
            let fty = Self::val_to_flat_field_ty(&val)?;
            flds_idx.push((idx, name.clone(), fty));
        }
        if flds_idx.is_empty() { return None; }
        // 宣言順 = スロットインデックス順（C ABI 準拠 — .claude/skills/c-abi-interop/SKILL.md P0c）
        flds_idx.sort_by_key(|(idx, _, _)| *idx);
        let flds: Vec<(String, crate::interpreter::value::FlatFieldTy)> =
            flds_idx.into_iter().map(|(_, n, t)| (n, t)).collect();
        let stride: usize = flds.iter().map(|(_, ft)| ft.stride()).sum();
        Some(crate::interpreter::value::FlatLayout {
            class_name: class.name.clone(),
            fields: flds,
            stride,
            class: crate::interpreter::PtRef::new(class),
        })
    }

    /// 単一の `Value` から `FlatFieldTy` を導出する（再帰的）。
    pub(crate) fn val_to_flat_field_ty(val: &Value) -> Option<crate::interpreter::value::FlatFieldTy> {
        match val {
            Value::Int(_)   => Some(crate::interpreter::value::FlatFieldTy::Int),
            Value::Float(_) => Some(crate::interpreter::value::FlatFieldTy::Float),
            Value::Instance(rc) => {
                let inst = rc.borrow();
                let sub = Self::build_flat_layout_from_instance(&inst, inst.class().clone())?;
                Some(crate::interpreter::value::FlatFieldTy::Struct(crate::interpreter::value::ShRc::new(sub)))
            }
            _ => None,
        }
    }

    /// インスタンスのフィールド値を `layout_fields` の順序に従って `data` に書き出す（再帰的）。
    pub(crate) fn write_flat_instance(
        inst: &InstanceData,
        layout_fields: &[(String, crate::interpreter::value::FlatFieldTy)],
        data: &mut Vec<u8>,
    ) -> Option<()> {
        for (field_name, field_ty) in layout_fields {
            let &idx = inst.class().field_index.get(field_name.as_str())?;
            let val = inst.field_value(idx)?;
            match (field_ty, &val) {
                (crate::interpreter::value::FlatFieldTy::Int, Value::Int(n)) => {
                    data.extend_from_slice(&n.to_le_bytes());
                }
                (crate::interpreter::value::FlatFieldTy::Float, Value::Float(f)) => {
                    data.extend_from_slice(&f.to_le_bytes());
                }
                (crate::interpreter::value::FlatFieldTy::Struct(sub_layout), Value::Instance(rc)) => {
                    let sub = rc.borrow();
                    if sub.class().name != sub_layout.class_name { return None; }
                    Self::write_flat_instance(&sub, &sub_layout.fields, data)?;
                }
                _ => return None,
            }
        }
        Some(())
    }

    pub(crate) fn freeze_instance(inst_rc: &crate::interpreter::InstRef) {
        inst_rc.borrow_mut().freeze_fields();
    }

    /// 容器の要素のインスタンスを、容器を借りたままその場で不変にする。`__freeze__` を持つクラスのインスタンスがあれば、何もせずに
    /// 偽（フックは利用者のコードで、同じ容器に触りうるので、呼ぶ側が中身を写してから回す）。
    fn freeze_elements<'v>(items: impl Iterator<Item = &'v Value> + Clone) -> bool {
        let hooked = |v: &Value| matches!(v, Value::Instance(i) if i.borrow().class().has_freeze_method());
        if items.clone().any(hooked) {
            return false;
        }
        for v in items {
            if let Value::Instance(i) = v {
                Self::freeze_instance(i);
            }
        }
        true
    }

    /// 値を**その場で**不変にする（`let` / `freeze` の束縛 [`Self::bind_copy`] の `CopyFreeze` が複製のあとで呼ぶ）。
    ///
    /// - インスタンス: `__freeze__` を呼び、フィールドをすべて不変にする
    /// - list / set / dict の値 / tuple: 中のインスタンスに同じことをする（1 段）
    /// - fixed_list: 使っていない確保分を切り詰める（`allocated_size()` が `len` になる）
    pub(crate) fn freeze_value_in_place(&mut self, val: &Value) -> Result<(), String> {
        match val {
            Value::Instance(_) => self.apply_freeze_to_value(val, true),
            // 中身を写すのは、`__freeze__` を呼ぶときだけ（`freeze_elements`・speed_plan.md 3-3。以前はインスタンスがあれば写した）
            Value::List(rc) => {
                // 数の並びは中に凍らせるものを持たない（2-4 の ②）
                if rc.borrow().is_numeric() || rc.borrow().with_slice(|xs| Self::freeze_elements(xs.iter())) {
                    return Ok(());
                }
                let items = rc.borrow().to_vec();
                items.iter().try_for_each(|item| self.apply_freeze_to_value(item, true))
            }
            Value::Set(rc) => {
                if Self::freeze_elements(rc.borrow().iter()) {
                    return Ok(());
                }
                let items = rc.borrow().clone();
                items.iter().try_for_each(|item| self.apply_freeze_to_value(item, true))
            }
            Value::Dict(rc) => {
                // 値の並び（2-4 の ③）: 数の並びは中に凍らせるものを持たない
                let vals_done = {
                    let d = rc.borrow();
                    let vals = d.value_list();
                    vals.is_numeric() || vals.with_slice(|xs| Self::freeze_elements(xs.iter()))
                };
                if vals_done {
                    return Ok(());
                }
                let vals = rc.borrow().all_items();
                vals.iter().try_for_each(|v| self.apply_freeze_to_value(v, true))
            }
            Value::Tuple(td) => td.all_values().iter().try_for_each(|item| self.apply_freeze_to_value(item, true)),
            Value::FrozenSet(items) => items.iter().try_for_each(|item| self.apply_freeze_to_value(item, true)),
            Value::FrozenList { state, layout } => {
                // ⚠ 共有中（ほかのスレッドが読みうる）なら余りを返さない（余りを返すのは見えない最適化で、ほかのスレッドが読んで
                //   いる領域を作り直すことになる・object_memory_plan.md 2-10 の ⅳ。以前は `RefCell` の借用のフラグが原子的でなく、
                //   黙って競合していた）
                if state.is_shared() {
                    return Ok(());
                }
                let mut st = state.borrow_mut();
                let exact = st.len * layout.stride;
                st.data.truncate(exact);
                st.data.shrink_to_fit();
                st.allocated_size = st.len;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// フリーズプロトコル。
    ///
    /// `freeze_fields=true` のとき: `__freeze__` フックを呼び出し、インスタンスのフィールドを不変化する。
    ///   `freeze` 文でコレクションを再帰的にフリーズする際に使用する。
    ///
    /// `freeze_fields=false` のとき: `__freeze__` フックのみ呼び出し、フィールドは不変化しない。
    ///   `let` バインドではインスタンスの Rc 参照は共有されるため、フィールドを凍結すると
    ///   他のすべての参照にも影響してしまう。`let` バインドは変数の再バインドを禁止するのみで、
    ///   オブジェクトのフィールドの可変性には影響しない。
    pub(crate) fn apply_freeze_to_value(&mut self, val: &Value, freeze_fields: bool) -> Result<(), String> {
        if let Value::Instance(ref inst_rc) = val {
            // `__freeze__` を持たないクラス（ほとんど）は名前で引かない（クラスごとのフラグ・7-1）
            let hooked = {
                let inst = inst_rc.borrow();
                inst.class().has_freeze_method().then(|| inst.class().clone())
            };
            if let Some(overloads) = hooked.and_then(|class| self.lookup_method_in_class(&class, "__freeze__")) {
                if overloads.len() == 1 {
                    self.exec_fn(overloads[0].clone(), &[], Some(val.clone()), "__freeze__", None)?;
                } else {
                    self.dispatch_overload(overloads, &[], Some(val.clone()), None)?;
                }
            }
            if freeze_fields {
                Self::freeze_instance(inst_rc);
            }
        }
        Ok(())
    }

    // --- クラスのインスタンス化 ---

}
