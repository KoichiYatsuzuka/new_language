// src/interpreter/exec/cpp_struct_class.rs — C / C++ のヘッダの構造体を表す Arrow のクラス（`load_cpp_wrapper_dll` が作る）。
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use crate::ast::{Expr, Param, Resolution, Stmt};
use crate::interpreter::cpp_bridge::CStructDef;
use crate::interpreter::value::{ClassPtr, NativeLibWrapper, RawLayout};
use crate::interpreter::{ClassValue, FnValue, NameMap, Value};
use crate::token::Span;

/// 中継 DLL が、値で返す構造体のクラスを引く名前の頭（`cpp_bridge::STRUCT_KEY_MARK`）。返す関数が無ければ記号も無い。
pub(super) fn struct_key_prefix(lib: &NativeLibWrapper) -> Option<String> {
    let f = unsafe { lib.symbol::<unsafe extern "C" fn(*mut usize) -> *const u8>("ar_struct_prefix") }.ok()?;
    let mut len = 0usize;
    // SAFETY: 中継コードが `'static` の文字列の先頭と長さを返す（`codegen.rs`）
    let bytes = unsafe {
        let p = f(&mut len);
        std::slice::from_raw_parts(p, len)
    };
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// 構造体 `sdef` のクラス。インスタンスを作れ、フィールドを読み書きできる（`__init__` は全フィールドを宣言順に受ける）。
pub(super) fn class_of(
    sdef: &CStructDef,
    struct_defs: &[CStructDef],
    raw_layout: Option<&Arc<RawLayout>>,
    module_name: &str,
    globals: u32,
) -> Value {
    let mut field_mutability: NameMap<bool> = Default::default();
    let mut field_index: NameMap<usize> = Default::default();
    let mut field_mutability_vec: Vec<bool> = Vec::new();
    for (i, (fname, _)) in sdef.fields.iter().enumerate() {
        field_mutability.insert(fname.clone(), true);
        field_index.insert(fname.clone(), i);
        field_mutability_vec.push(true);
    }
    let param = |name: &str, mutable| Param { name: name.to_string(), mutable, type_ann: None, default: None, variadic: false };
    let init_params: Vec<Param> = std::iter::once(param("self", true)).chain(sdef.fields.iter().map(|(f, _)| param(f, false))).collect();
    let field_count = sdef.fields.len();

    // __init__ body: `self.field = field` for each field
    let ident = |name: &str| Expr::Ident { name: name.to_string(), node_id: 0, konst: Default::default(), res: Resolution::Unresolved, span: Span::unknown() };
    let init_body: Vec<Stmt> = sdef
        .fields
        .iter()
        .map(|(fname, _)| Stmt::AttrAssign {
            target: Expr::Attr {
                object: Box::new(ident("self")),
                attr: fname.clone(),
                span: Span::unknown(),
                attr_span: Span::unknown(),
                cache: Default::default(),
                node_id: 0, // #16: 合成/変換コード（注釈対象外）
            },
            value: ident(fname),
            span: Span::unknown(),
        })
        .collect();

    let init_fn = Rc::new(FnValue {
        native: Default::default(),
        capture_plan: Default::default(),
        closure: None,
        globals,
        owner_class: None,
        name: "__init__".to_string(),
        params: init_params,
        body: Rc::from(init_body),
        captured_env: HashMap::new(),
        return_type: None,
        vm_chunk: None,
        bound: None,
        qualname: None,
        group: None,
    });

    let mut methods: NameMap<Vec<Rc<FnValue>>> = Default::default();
    methods.insert("__init__".to_string(), vec![init_fn]);

    // C/C++ 構造体のレイアウトが完全に判明している場合、インスタンスを
    // C ABI 準拠の raw ブロックで生成する（フィールド幅・オフセットが C と一致
    // するため、フィールドの領域〔`raw_bytes()`・`block::FIELDS_OFFSET` から〕をそのまま構造体ポインタとして渡せる）。
    // `ClassValue.raw_layout` は `Rc`（スレッド境界を越えない）なので複製する。
    let raw_layout = raw_layout.map(|l| Rc::new((**l).clone()));
    // ポインタのフィールドを持つ構造体は、配列の要素ごとにフィールドを変換するための C のレイアウト（7-14）
    let c_struct = match raw_layout {
        Some(_) => None,
        None => Some(Arc::new(sdef.c_struct_layout(struct_defs))),
    };
    let cls = ClassValue {
        methods,
        field_mutability,
        field_index,
        field_count,
        field_mutability_vec,
        static_method_names: Default::default(),
        class_method_names: Default::default(),
        raw_layout,
        c_struct,
        // 取り込んだファイルの同じ名前のクラスと取り違えない（`Interpreter::defined_here`・open_bugs.md の #108）
        module_name: Some(crate::module_path::type_module_name(&[module_name.to_string()]).into()),
        ..ClassValue::synthetic(sdef.name.clone(), ClassPtr::new_user(&sdef.name))
    };
    Value::Class(crate::interpreter::PtRef::new(Rc::new(cls)))
}
