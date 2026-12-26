// type_check/registry/builtin_entries.rs — 組み込みの型だけを載せたレジストリ（収集パスの出発点）。

use std::collections::{HashMap, HashSet};

use super::TypeRegistry;
use crate::ast::FieldKind;
use crate::type_check::types::InferredType;

/// 組み込みで登録される new_type（型名 → 元のプリミティブ型名）。
///
/// ⚠ 実行時の登録（`interpreter/built_in_types.rs`）と揃えること。`pointer` は実行時に
///   「`new_type pointer: uint` 相当のラッパークラス」として登録されているのに、ここに無かったので
///   `let p: pointer = id(x)` や `p is pointer` が「知らない型」になっていた（`id` の戻り値の型）。
const BUILTIN_NEW_TYPES: [(&str, &str); 4] =
    [("Path", "str"), ("Index", "int"), ("Size", "int"), ("pointer", "uint")];

/// 組み込みクラス（例外クラス・`path`/`Index`/`Size`・`slice`）を登録したレジストリを作る。
pub(super) fn builtin_registry() -> TypeRegistry {
    let mut known_class_names: HashSet<String> = HashSet::new();
    let mut new_type_originals: HashMap<String, String> = HashMap::new();
    for (cls_name, prim_type) in BUILTIN_NEW_TYPES {
        known_class_names.insert(cls_name.to_string());
        new_type_originals.insert(cls_name.to_string(), prim_type.to_string());
    }
    known_class_names.insert("slice".to_string());
    // ⚠ `open()` が返す `FileObject` と、`FileOpenMode` などの組み込みの列挙は
    //   `builtins.ars` の宣言から登録する（`collect_builtin_types`）。

    let mut class_bases: HashMap<String, Vec<String>> = HashMap::new();
    // ⚠⚠ **組み込み例外のフィールド型も登録する**（タスク 2.8）。名前だけ登録していたため
    //    `except ValueError as e:` の `e.message` が `Unresolved` になり、
    //    `Unresolved` が `type_matches_exact` の万能受容体であることから
    //      let s: int = e.message    # str を int へ入れて通っていた
    //    のように束縛経由の義務が無効化されていた。
    // ⚠ 内容は実行時の `Error` trait の登録（`TraitMembers::error_trait`）と
    //    **揃えること**。片方だけ変えると静的と実行時がずれる。
    let mut exc_fields: HashMap<String, (FieldKind, InferredType)> = HashMap::new();
    for (fname, fty) in [
        ("message", InferredType::Str),
        ("code_context", InferredType::Str),
        ("file", InferredType::Str),
        ("line", InferredType::Int),
        ("col", InferredType::Int),
    ] {
        // ⚠ 実行時は `let`（不変）で登録されている（`TraitMembers::error_trait`）。
        exc_fields.insert(fname.to_string(), (FieldKind::Let, fty));
    }
    let mut class_field_details: HashMap<String, HashMap<String, (FieldKind, InferredType)>> =
        HashMap::new();
    // 組み込みの例外クラスは実行時と同じ表から登録する（`names::BUILTIN_EXCEPTIONS`・タスク 4-1）。
    // 基底は祖先を平らに並べる（`let e: LookupError = KeyError(..)`）。⚠ `OSError` の別名は
    // 循環させない（`builtin_exception_bases` の doc）。
    for (class_name, _) in crate::type_check::names::BUILTIN_EXCEPTIONS {
        known_class_names.insert(class_name.to_string());
        let bases = crate::type_check::names::builtin_exception_bases(class_name, false);
        // `args`（作るときの引数の組・タスク 4-2）は組み込みの例外だけが持つ（`Error` trait には無い）。
        let mut fields = exc_fields.clone();
        fields.insert("args".to_string(), (FieldKind::Let, InferredType::TupleAny));
        // `OSError` の系統の `errno` / `strerror` / `filename` / `filename2`（実行時の `make_error_class` の
        // `OS_ERROR_FIELDS` と揃える・known_bugs.md の #9）。無ければ `None`。`filename` はパスの文字列のほか
        // バイト列・ファイル記述子もありうるので `Any`。
        if *class_name == "OSError" || bases.iter().any(|b| b == "OSError") {
            let optional = |t| InferredType::Union(vec![t, InferredType::None]);
            for (fname, fty) in [
                ("errno", optional(InferredType::Int)),
                ("strerror", optional(InferredType::Str)),
                ("filename", InferredType::Any),
                ("filename2", InferredType::Any),
            ] {
                fields.insert(fname.to_string(), (FieldKind::Let, fty));
            }
        }
        class_bases.insert(class_name.to_string(), bases);
        class_field_details.insert(class_name.to_string(), fields);
    }
    // ⚠⚠ **基底の `Error` 自身にも登録する**（タスク 7.5）。組み込み例外だけに入れていたので、
    //    利用者が `class MyErr(Error)` と書いたときに `e.message` が引けなかった
    //    （`collect_class_field_details` は基底を辿るが、`Error` に何も無かった）。
    known_class_names.insert("Error".to_string());
    class_field_details.insert("Error".to_string(), exc_fields.clone());
    // `id(x)` が返す `pointer` の `value` は `uint`（実行時は `Value::UInt`・open_bugs.md #1）。⚠ ほかの組み込みの `new_type`
    // （`Path` / `Index` / `Size`）は組み込み関数が包まずに返すことがあるので載せない（`new_type_steps_to` と同じ判断）。
    class_field_details.insert(
        "pointer".to_string(),
        HashMap::from([("value".to_string(), (FieldKind::Let, InferredType::UInt))]),
    );

    TypeRegistry {
        fn_sigs: HashMap::new(),
        class_method_sigs: HashMap::new(),
        class_method_ffi_unsupported: HashMap::new(),
        trait_method_sigs: HashMap::new(),
        trait_field_details: HashMap::new(),
        known_class_names,
        instance_classes: HashMap::new(),
        instance_names: HashSet::new(),
        instance_spelling: HashMap::new(),
        classes_with_unexpanded_decorators: HashSet::new(),
        arrow_class_names: HashSet::new(),
        new_type_originals,
        class_bases,
        class_base_args: HashMap::new(),
        class_fields: HashMap::new(),
        class_field_details,
        enum_members: HashMap::new(),
        class_member_access: HashMap::new(),
        trait_field_access: HashMap::new(),
        class_static_methods: HashMap::new(),
        class_class_methods: HashMap::new(),
        cpython_class_names: HashSet::new(),
        known_protocols: HashMap::new(),
        builtin_protocols: HashSet::new(),
        py_class_home: HashMap::new(),
        py_class_rep: HashMap::new(),
        template_params: HashMap::new(),
        scopes: Default::default(),
        passed_builtins: HashMap::new(),
        main_fn_names: HashSet::new(),
    }
}
