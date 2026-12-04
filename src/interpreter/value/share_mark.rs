// value/share_mark.rs — 共有中の印（object_memory_plan.md D-2・2-7）。
//
// 非同期タスクへ `mut` のまま渡す値（`async_mgr::clone_for_task`）と、そこから届く値すべてに共有中の bit を立てる。立った値の
// 参照の数・借用の増減は原子的な命令で行う（`inst_ref::mgmt`・`SharedText`）。一度立てたら下ろさない。
//
// 印を立てる所:
// - タスクへ渡すとき: [`Value::mark_shared`] が値から届く値を全部たどる
// - 共有中の容器・インスタンスへ値を入れたとき: 書く借用を返すときに中を走査する（`CollWriteGuard` / `InstWriteGuard` の
//   `Drop`）か、格納のメソッドが入れる値に立てる（`CollWriteGuard::push` など）
//
// ⚠ 印を立てるのは、その値を持つスレッドが 1 つだけのとき（まだ共有していない値・書く借用を持つ容器の中の値）。
// ⚠ 印を持たない値（`Rc` で数える: タプル・`set`・関数・クラス・ジェネレータ……）は印を立てられない（中の値はたどる）。
//   ⇒ それらを 2 つのスレッドから増減する競合は残る（open_bugs.md）。
//
// 関数:
// - [`Value::mark_shared`]: 値と、そこから届く値に印を立てる
// - [`mark_value_cold`]: 同じ（格納の速い道から呼ぶ・呼ぶ所に展開させない）
// - [`mark_list_contents`] / [`mark_dict_contents`] / [`mark_inst_contents`]: 容器・インスタンスの中の値に印を立てる

use super::{DictData, InstanceData, ListData, Value};

impl Value {
    /// この値と、ここから届く値すべてに共有中の印を立てる（D-2・2-7）。もう立っている容器・インスタンスの中はたどらない
    /// （立てたときにたどった。以後に入った値は格納の側が立てる）。
    ///
    /// 例: `let v = var.get_value(); v.mark_shared();`（タスクへ `mut` のまま渡す前）
    pub(crate) fn mark_shared(&self) {
        match self {
            Value::Str(s) => s.mark_shared(),
            Value::List(r) => {
                if r.mark_shared() {
                    // ⚠ 借りられないのは、このスレッドが書くために借りているとき（共有していない値なので）。その借用を返すときに
                    //   中を走査する（`CollWriteGuard` の `scan`: 借りた時点で共有中でなかった）
                    if let Ok(d) = r.try_borrow() {
                        mark_list_contents(&d);
                    }
                }
            }
            Value::Dict(r) => {
                if r.mark_shared() {
                    // 借りられないときは上と同じ
                    if let Ok(d) = r.try_borrow() {
                        mark_dict_contents(&d);
                    }
                }
            }
            Value::Instance(r) => {
                if r.mark_shared() {
                    // 借りられないときは、その書く借用を返すときに中を走査する（`InstWriteGuard` は共有中なら毎回走査する）
                    if let Ok(inst) = r.try_borrow() {
                        mark_inst_contents(&inst);
                    }
                }
            }
            // 印を持たない（`Rc` で数える）が、中の値はたどる
            Value::Tuple(t) => t.all_values().iter().for_each(Value::mark_shared),
            Value::FrozenSet(s) => s.iter().for_each(Value::mark_shared),
            Value::Set(s) => {
                if let Ok(items) = s.try_borrow() {
                    items.iter().for_each(Value::mark_shared);
                }
            }
            // 数・真偽値・None など中に何も持たない値と、印を持たない値（関数・クラス・ジェネレータ……。モジュールの先頭を参照）
            _ => {}
        }
    }
}

/// [`Value::mark_shared`]（格納の速い道から呼ぶ・呼ぶ所に展開させない）。
#[cold]
#[inline(never)]
pub(crate) fn mark_value_cold(v: &Value) {
    v.mark_shared();
}

/// list の要素すべてに印を立てる（数の並びは中に何も持たない）。
pub(crate) fn mark_list_contents(d: &ListData) {
    if d.is_numeric() {
        return;
    }
    for v in d.iter() {
        v.mark_shared();
    }
}

/// dict のキーと値すべてに印を立てる。
pub(crate) fn mark_dict_contents(d: &DictData) {
    for (k, v) in d.iter() {
        k.key.mark_shared();
        v.mark_shared();
    }
}

/// インスタンスのフィールドの値すべてに印を立てる（raw の数のフィールドは何も持たない）。
pub(crate) fn mark_inst_contents(inst: &InstanceData) {
    for v in inst.held_values() {
        v.mark_shared();
    }
}
