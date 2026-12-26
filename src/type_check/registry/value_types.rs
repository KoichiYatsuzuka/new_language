// type_check/registry/value_types.rs — `enum` と `new_type` の宣言をレジストリに登録する（収集パスが呼ぶ）。

use std::collections::HashMap;

use super::TypeRegistry;
use crate::ast::{Expr, FieldKind};
use crate::type_check::types::InferredType;

/// `enum` の宣言を登録する。
pub(super) fn register_enum(reg: &mut TypeRegistry, name: &str, variants: &[(String, Option<Expr>)]) {
    reg.known_class_names.insert(name.to_string());
    // ⚠⚠ **メンバーと `.value` の型を登録する**（タスク 2.3）。
    //    以前は名前を `known_class_names` に入れるだけだったので
    //    `Color.Red` も `Color.Red.value` も `Unresolved` になり、
    //    `Unresolved` は `type_matches_exact` の万能受容体なので
    //      let s: str = Color.Red.value   # 1 を表示していた
    //      let s: int = Color.Red         # enum オブジェクトを表示していた
    //      let v: A = B.Y                 # 別 enum のメンバーが入っていた
    //    が黙って通っていた。`.value` は言語規則として `int`
    //    （実行時 `build_enum_classes` が「must be int」で強制している）。
    // `Color` 型の値（インスタンス）のフィールドは `value` だけ。
    // ⚠ `value` はメンバーごとの**不変のフィールド**（`let`）で、クラスの `const` ではない
    //   （`const` はクラスで共有される値・`is_const_member`）。
    let mut enum_fields = HashMap::new();
    enum_fields.insert("value".to_string(), (FieldKind::Let, InferredType::Int));
    reg.class_field_details.insert(name.to_string(), enum_fields);
    // ⚠⚠ **メンバーは値なので `value` は書き換えられない**（`field_is_mutable` が引く表）。
    //    以前はこの表に無く、`Color.BLUE.value = 5` が型検査を通って**共有のメンバー
    //    そのものを書き換えていた**（実行時もフィールドが可変だった・`build_enum_classes`）。
    reg.class_fields.insert(name.to_string(), HashMap::from([("value".to_string(), false)]));
    // バリアント名 → そのバリアントの型。**型は enum 型そのもの**で、`Color.Red` は
    // `NamedInstance("Color")` になる（タスク 2-2・`implementation_plans/enum_member_type_plan.md`）。
    // ⚠⚠ 以前は別の型 `enum_item_Color` で、`Color` 型の値が存在しなかった
    //    （`c == Color.Red`（`c: Color`）が「決して真にならない」と弾かれていた）。
    //    実行時もメンバーのクラス名は enum 名（`build_enum_classes`）。
    // ⚠⚠ **フィールドの表とは別の表に入れる**（タスク 2-1）。メンバーは型の値
    //    （`Color.Red`）からだけ引け、インスタンス（`m.Red`）からは引けない。
    reg.enum_members.insert(name.to_string(), enum_member_types(name, variants));
}

/// `enum` の `name` のメンバー名 → 型（`name` の値）。
pub(in crate::type_check) fn enum_member_types(name: &str, variants: &[(String, Option<Expr>)]) -> HashMap<String, InferredType> {
    variants.iter().map(|(v, _)| (v.clone(), InferredType::NamedInstance(name.to_string()))).collect()
}

/// クラス `original` のメンバーの表を `name` へ写す（クラスから作った `new_type`・`original` がクラスでなければ何もしない）。
///
/// ⚠ 実行時の `exec_new_type_def` は、メソッドのほかにフィールド・アクセス指定・基底・`static` の名前も写す。以前はここで
///   メソッドのシグネチャだけを写していたので、`new_type D: C` の `D(2).v` が「`D` は `v` を持たない」という偽のエラーになり、
///   `private` のメンバーは外から読めた（open_bugs.md の #85・2026-12-23）。
fn copy_class_members(reg: &mut TypeRegistry, name: &str, original: &str) {
    fn copy<V: Clone>(table: &mut HashMap<String, V>, name: &str, original: &str) {
        if let Some(v) = table.get(original).cloned() {
            table.insert(name.to_string(), v);
        }
    }
    if !reg.class_method_sigs.contains_key(original) {
        return;
    }
    copy(&mut reg.class_method_sigs, name, original);
    copy(&mut reg.class_fields, name, original);
    copy(&mut reg.class_field_details, name, original);
    copy(&mut reg.class_member_access, name, original);
    copy(&mut reg.class_static_methods, name, original);
    copy(&mut reg.class_class_methods, name, original);
    copy(&mut reg.class_bases, name, original);
    copy(&mut reg.class_base_args, name, original);
}

/// `new_type` の宣言を登録する（元の型を全部集めた後に呼ぶ）。`original` は宣言の名前へ引き直した綴り（`m.C`）。
pub(super) fn register_new_type(reg: &mut TypeRegistry, name: &str, original: &str) {
    reg.known_class_names.insert(name.to_string());
    reg
        .new_type_originals
        .insert(name.to_string(), original.to_string());
    copy_class_members(reg, name, original);
    // ⚠⚠ **`value` フィールドを登録する**（タスク 7.5）。実行時の
    //    `make_primitive_wrapper_class`（`interpreter/built_in_types.rs`）は
    //    `__init__` で `self.value = value` を代入する**宣言済みフィールド**を
    //    合成しているのに、静的側は `class_method_sigs` しか引き継いでいなかった。
    //    ⇒ `Celsius(1.0).value` が `Unresolved` になり、型検査が素通りしていた。
    // ⚠ 基底の連鎖を根まで辿る（`Kg: Meters: float` なら `float`）。
    //   根がクラスのときは包まず**継承**なので登録しない（タスク 5.6 と同じ判断）。
    let mut root = original.to_string();
    let mut seen = std::collections::HashSet::new();
    while let Some(next) = reg.new_type_originals.get(&root).cloned() {
        if !seen.insert(next.clone()) {
            break;
        }
        root = next;
    }
    if let Some(ty) = InferredType::from_ann(&root) {
        if !matches!(
            ty,
            InferredType::NamedInstance(_)
                | InferredType::GenericInstance { .. }
                | InferredType::Unresolved
        ) {
            let mut f = HashMap::new();
            f.insert("value".to_string(), (FieldKind::Let, ty));
            reg.class_field_details.insert(name.to_string(), f);
        }
    }
}
