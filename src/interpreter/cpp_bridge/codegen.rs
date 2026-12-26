// codegen.rs — Generate the standalone Rust wrapper source that bridges
// tl handles to a C/C++ DLL or static library.
//
// Public API:
//   gen_dll_wrapper — emit the complete Rust source for a dynamic-DLL wrapper

use std::collections::HashMap;

use super::super::native_api::{relay_entry, relay_source, TL_EXCEPTION, TL_FALSE, TL_NONE, TL_TRUE};
use crate::cpp_header::types::{CStructDef, CFnSig, CType};

// ── Generated Rust source header ─────────────────────────────────────────────

/// 中継コードの先頭（表の宣言〔`native_api/callbacks/relay.rs` の `relay_source`〕 + `WRAPPER_HEAD` + `wchar_t` の補助 + `WRAPPER_TAIL`）。`wchar_t` の補助だけが
/// OS で変わる（7-32）。⚠ ここの出力を変えると、コミット済みの cpp-lib の中継 DLL（`gate/ffi/test_modules/ar_*` など）は作り直しになる（ソースのハッシュで照らす）。
pub(crate) fn wrapper_header() -> String {
    format!("{WRAPPER_ATTRIBUTES}{}{WRAPPER_HEAD}{}{WRAPPER_TAIL}", relay_source(), wchar_helper())
}

/// `wchar_t*` を `bytes` にする補助（`_wstr_to_handle`）。D-9: どの OS でも UTF-16LE で受け取る。Windows の `wchar_t` は
/// UTF-16 なのでそのまま写し、Linux / macOS は UTF-32 なので UTF-16 に符号化し直す（文字でない値は ValueError）。
fn wchar_helper() -> &'static str {
    if crate::cpp_header::target_os().is_windows() {
        WCHAR_HELPER_UTF16
    } else {
        WCHAR_HELPER_UTF32
    }
}

const WCHAR_HELPER_UTF16: &str = r#"unsafe fn _wstr_to_handle(p: *const u16) -> i64 {
    if p.is_null() { return 0; }
    let mut n = 0usize;
    while *p.add(n) != 0 { n += 1; }
    ((*CB).make_bytes)(p as *const u8, (n * 2) as i64)
}
"#;

const WCHAR_HELPER_UTF32: &str = r#"unsafe fn _wstr_to_handle(p: *const u32) -> i64 {
    if p.is_null() { return 0; }
    let mut out: Vec<u8> = Vec::new();
    let mut n = 0usize;
    while *p.add(n) != 0 {
        let c = *p.add(n);
        match char::from_u32(c) {
            Some(ch) => {
                let mut buf = [0u16; 2];
                for u in ch.encode_utf16(&mut buf) { out.extend_from_slice(&u.to_le_bytes()); }
            }
            None => {
                let t: &[u8] = b"ValueError";
                let m = format!("a wchar_t string holds 0x{c:X}, which is not a Unicode character");
                return ((*CB).raise_exc)(
                    ((*CB).make_str)(t.as_ptr(), t.len() as i32),
                    ((*CB).make_str)(m.as_ptr(), m.len() as i32),
                );
            }
        }
        n += 1;
    }
    ((*CB).make_bytes)(out.as_ptr(), out.len() as i64)
}
"#;

const WRAPPER_ATTRIBUTES: &str = r#"// Auto-generated cpp bridge — do not edit.
#![allow(dead_code, unused_variables, non_snake_case, unused_unsafe, static_mut_refs)]
"#;

const WRAPPER_HEAD: &str = r#"
// ArPtrProtocol (bridge/ptr_protocol/ar_ptr_protocol.h, 4-1). Same layout as Arrow's PtrProtocolRaw; only passed through.
#[repr(C)]
#[derive(Clone, Copy)]
struct _ArPtrProtocol {
    address: u64,
    elem_type: *const u8,
    flags: u32,
    _reserved: u32,
    length: i64,
    release: usize,
    release_ctx: usize,
}

// `char*` / `wchar_t*` return values become bytes (NUL not included; wchar_t as UTF-16LE). NULL is None (4-3).
unsafe fn _cstr_to_handle(p: *const u8) -> i64 {
    if p.is_null() { return 0; }
    let n = std::ffi::CStr::from_ptr(p as *const std::ffi::c_char).to_bytes().len();
    ((*CB).make_bytes)(p, n as i64)
}
"#;

const WRAPPER_TAIL: &str = r#"
// A C unsigned 64-bit value of 2^63 or more does not fit in Arrow's int (ffi_value_exchange_plan.md 1-6).
const _U64_TYPE: &[u8] = b"OverflowError";
const _U64_MSG: &[u8] = b"a C unsigned 64-bit value of 2^63 or more does not fit in int";
unsafe fn _overflow_u64() -> i64 {
    ((*CB).raise_exc)(
        ((*CB).make_str)(_U64_TYPE.as_ptr(), _U64_TYPE.len() as i32),
        ((*CB).make_str)(_U64_MSG.as_ptr(), _U64_MSG.len() as i32),
    )
}
// The typed ABI reports it through the error slot (same layout as native_api::ErrSlot).
#[repr(C)]
struct _ErrSlot { type_ptr: *const u8, type_len: u64, msg_ptr: *const u8, msg_len: u64 }
unsafe fn _typed_overflow_u64(err: *mut u8) -> u32 {
    let e = err as *mut _ErrSlot;
    (*e).type_ptr = _U64_TYPE.as_ptr();
    (*e).type_len = _U64_TYPE.len() as u64;
    (*e).msg_ptr = _U64_MSG.as_ptr();
    (*e).msg_len = _U64_MSG.len() as u64;
    1
}
"#;

/// 中継コードの、ライブラリを読み込む部分。OS で変わる。
fn platform_loader() -> &'static str {
    if crate::cpp_header::target_os().is_windows() { PLATFORM_LOADER } else { PLATFORM_LOADER_POSIX }
}

// Windows の分。⚠ `#[cfg(not(windows))]` の部分は使われないが、消すとコミット済みの中継 DLL（ソースのハッシュで照らす）が全部作り直しになるので残す。
// 中継の生成コードを次に変えるときに、一緒に消すこと。
pub(crate) const PLATFORM_LOADER: &str = r#"
#[cfg(windows)]
mod _loader {
    extern "system" {
        fn LoadLibraryA(name: *const u8) -> usize;
        fn GetProcAddress(module: usize, name: *const u8) -> usize;
        fn GetModuleHandleExA(flags: u32, addr: *const u8, module: *mut usize) -> i32;
        fn GetModuleFileNameA(module: usize, buf: *mut u8, size: u32) -> u32;
    }
    static ANCHOR: u8 = 0;
    // A relative path is taken from this wrapper DLL's own directory, so the generated
    // files keep working when the directory is moved (cpp-lib's shim sits next to us).
    unsafe fn resolve(path: &str) -> String {
        if std::path::Path::new(path).is_absolute() { return path.to_string(); }
        let mut m: usize = 0;
        // GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS (4) | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT (2)
        if GetModuleHandleExA(6, &ANCHOR as *const u8, &mut m) == 0 { return path.to_string(); }
        let mut buf = [0u8; 1024];
        let n = GetModuleFileNameA(m, buf.as_mut_ptr(), buf.len() as u32) as usize;
        if n == 0 || n >= buf.len() { return path.to_string(); }
        let me = String::from_utf8_lossy(&buf[..n]).into_owned();
        match std::path::Path::new(&me).parent() {
            Some(dir) => dir.join(path).to_string_lossy().into_owned(),
            None => path.to_string(),
        }
    }
    pub unsafe fn load(path: &str) -> usize {
        let p = format!("{}\0", resolve(path));
        LoadLibraryA(p.as_ptr())
    }
    pub unsafe fn sym(lib: usize, name: &str) -> usize {
        let n = format!("{name}\0");
        GetProcAddress(lib, n.as_ptr())
    }
}
#[cfg(not(windows))]
mod _loader {
    extern "C" {
        fn dlopen(name: *const u8, flags: i32) -> usize;
        fn dlsym(handle: usize, name: *const u8) -> usize;
    }
    pub unsafe fn load(path: &str) -> usize {
        let p = format!("{path}\0");
        dlopen(p.as_ptr(), 1) // RTLD_LAZY
    }
    pub unsafe fn sym(lib: usize, name: &str) -> usize {
        let n = format!("{name}\0");
        dlsym(lib, n.as_ptr())
    }
}
static mut _DLL_HANDLE: usize = 0;
unsafe fn _dll() -> usize {
    if _DLL_HANDLE == 0 { panic!("cpp bridge DLL not loaded"); }
    _DLL_HANDLE
}
"#;

// Linux / macOS の分（full_compile_plan.md 7-7）。RTLD_LAZY はどちらも 1。
const PLATFORM_LOADER_POSIX: &str = r#"
mod _loader {
    #[repr(C)]
    struct DlInfo { file: *const std::ffi::c_char, base: usize, symbol: *const std::ffi::c_char, address: usize }
    extern "C" {
        fn dlopen(name: *const u8, flags: i32) -> usize;
        fn dlsym(handle: usize, name: *const u8) -> usize;
        fn dladdr(addr: *const u8, info: *mut DlInfo) -> i32;
    }
    static ANCHOR: u8 = 0;
    // A relative path is taken from this wrapper library's own directory (cpp-lib's shim sits next to us).
    unsafe fn resolve(path: &str) -> String {
        if std::path::Path::new(path).is_absolute() { return path.to_string(); }
        let mut info = DlInfo { file: std::ptr::null(), base: 0, symbol: std::ptr::null(), address: 0 };
        if dladdr(&ANCHOR as *const u8, &mut info) == 0 || info.file.is_null() { return path.to_string(); }
        let me = std::ffi::CStr::from_ptr(info.file).to_string_lossy().into_owned();
        match std::path::Path::new(&me).parent() {
            Some(dir) => dir.join(path).to_string_lossy().into_owned(),
            None => path.to_string(),
        }
    }
    pub unsafe fn load(path: &str) -> usize {
        let p = format!("{}\0", resolve(path));
        dlopen(p.as_ptr(), 1) // RTLD_LAZY
    }
    // The shim of a C function `f` is `ar_shim_f` (`f` itself belongs to the library the shim is linked with).
    pub unsafe fn sym(lib: usize, name: &str) -> usize {
        let shim = format!("ar_shim_{name}\0");
        match dlsym(lib, shim.as_ptr()) {
            0 => dlsym(lib, format!("{name}\0").as_ptr()),
            found => found,
        }
    }
}
static mut _DLL_HANDLE: usize = 0;
unsafe fn _dll() -> usize {
    if _DLL_HANDLE == 0 { panic!("cpp bridge library not loaded"); }
    _DLL_HANDLE
}
"#;

// ── Struct bridge helpers ─────────────────────────────────────────────────────

/// `CType` を `#[repr(C)]` 構造体フィールドで使用する Rust プリミティブ型文字列にマップする。
/// `ByValueStruct` など単純な Rust フィールドで表現できない型は `None` を返す。
pub(crate) fn ctype_to_rust_field(ct: &CType) -> Option<&'static str> {
    match ct {
        // 幅と符号どおり（1-6。以前は int / bool を i32、long を i64 にまとめていた）
        CType::Int { width, signed } => Some(super::types::int_rust_type(*width, *signed)),
        CType::Bool => Some("u8"),
        CType::Float => Some("f32"),
        CType::Double => Some("f64"),
        CType::VoidPtr
        | CType::CharPtr { .. }
        | CType::OpaqueStructPtr { .. }
        | CType::Ptr { .. } => Some("*mut i8"),
        // Nested struct-by-value or function pointer → not representable
        CType::ByValueStruct { .. } | CType::FnPtr => None,
        // `ArPtrProtocol` のフィールド（4-6）はコピーをそのまま持つ。ポインタで持つものは渡せない（`unsupported_reason`）
        CType::PtrProtocol { by_pointer: false, .. } => Some("_ArPtrProtocol"),
        CType::PtrProtocol { by_pointer: true, .. } => Some("*mut i8"),
        CType::Void => None,
    }
}

/// 構造体の全フィールドが Rust プリミティブにマップできる場合（ネスト構造体なし）に `true` を返す。
pub(crate) fn struct_is_bridgeable(def: &CStructDef) -> bool {
    !def.fields.is_empty() && def.fields.iter().all(|(_, ct)| ctype_to_rust_field(ct).is_some())
}

/// アリーナからハンドルを読み取り、構造体フィールドの Rust 型に変換する Rust 式を生成する。
/// 数値のフィールドは引数・戻り値と同じ変換（`CType::from_handle`）を使う（1-6）。ポインタのフィールドは D-7 の規則
/// （4-6）: `const char*` は `bytes` か `None`、`void*`・構造体・数値へのポインタは `Ptr` か `None`。
/// ⚠ 以前はポインタのフィールドに Arrow 内部のハンドル番号をそのまま入れるコードを生成していた（値渡しの構造体は
///   `has_exact_layout` で止めていたので実際には生成されなかった）。
/// ⚠ `ArPtrProtocol` のフィールドは文になるので `gen_dll_fn` が直接書く。ほかは `CStructDef::by_value_reason` が止める。
fn field_from_handle(ct: &CType, handle: &str) -> String {
    match ct {
        CType::Int { .. } | CType::Float | CType::Double | CType::Bool => ct.from_handle(handle),
        CType::CharPtr { wide: false, mutable: false } => format!("((*CB).bytes_arg)({handle}) as *mut i8"),
        CType::VoidPtr | CType::OpaqueStructPtr { .. } | CType::Ptr { .. } => {
            let elem = ct.ptr_elem_name().expect("a pointer type has an element name");
            format!("((*CB).ptr_arg)({handle}, b\"{elem}\".as_ptr(), {}) as usize as *mut i8", elem.len())
        }
        other => panic!("struct field {other:?} cannot be passed by value (CStructDef::by_value_reason)"),
    }
}

/// 構造体フィールドの値を tl ハンドルにラップする Rust 式を生成する（戻り値と同じ変換・1-6）。ポインタのフィールドは
/// D-7 の規則（4-6）: `char*` / `wchar_t*` は `bytes`、ほかのポインタは借用の `Ptr`、`ArPtrProtocol` は所有の `Ptr`
/// （要素の型名を `structs`（`,` 区切りの構造体名）と照合する）。NULL は `None`。
fn field_to_handle(ct: &CType, val: &str, structs: &str) -> String {
    match ct {
        CType::Int { .. } | CType::Float | CType::Double | CType::Bool => ct.to_handle(val),
        CType::CharPtr { wide: false, .. } => format!("_cstr_to_handle({val} as *const u8)"),
        CType::CharPtr { wide: true, .. } => {
            format!("_wstr_to_handle({val} as *const {})", super::types::wchar_rust_unit())
        }
        CType::VoidPtr | CType::OpaqueStructPtr { .. } | CType::Ptr { .. } => {
            let elem = ct.ptr_elem_name().expect("a pointer type has an element name");
            format!("((*CB).make_ptr)({val} as usize as u64, b\"{elem}\".as_ptr(), {})", elem.len())
        }
        CType::PtrProtocol { by_pointer: false, .. } => format!(
            "((*CB).protocol_ret)(&{val} as *const _ArPtrProtocol as *const u8, b\"{structs}\".as_ptr(), {})",
            structs.len()
        ),
        other => panic!("struct field {other:?} cannot be returned by value (CStructDef::by_value_reason)"),
    }
}

// ── Dynamic DLL wrapper generator ────────────────────────────────────────────

/// **動的** DLL 用のスタンドアロン Rust ラッパーを生成する。
/// ラッパーは `ar_init_cpp` で `LoadLibraryA`/`dlopen` により DLL をロードし、各呼び出しで
/// `GetProcAddress`/`dlsym` を使ってシンボルを解決する。
/// すべての関数は `{name}_tl(argv, argc, out) -> i32` の規約（`.arc` の公開の入口と同じ・`relay_entry`）に従う。
pub fn gen_dll_wrapper(
    dll_path: &str,
    sigs: &[CFnSig],
    struct_defs: &[CStructDef],
) -> String {
    let mut src = String::new();
    src.push_str(&wrapper_header());

    // Emit #[repr(C)] struct definitions for every bridgeable C struct.
    for def in struct_defs {
        if !struct_is_bridgeable(def) {
            continue;
        }
        let name = &def.name;
        src.push_str(&format!("#[repr(C)] #[derive(Copy, Clone)] struct _Struct_{name} {{ "));
        for (fname, ftype) in &def.fields {
            src.push_str(&format!("{fname}: {}, ", ctype_to_rust_field(ftype).unwrap()));
        }
        src.push_str("}\n");
    }

    src.push_str(platform_loader());

    // Called by the interpreter after ar_init_relay: load the original DLL
    let escaped = dll_path.replace('\\', "\\\\");
    src.push_str(&format!(
        r#"
const _DLL_PATH: &str = "{escaped}";

#[no_mangle]
pub unsafe extern "C" fn ar_init_cpp() {{
    _DLL_HANDLE = _loader::load(_DLL_PATH);
    if _DLL_HANDLE == 0 {{ panic!("cpp bridge: cannot load DLL: {{}}", _DLL_PATH); }}
}}
"#
    ));

    // Build a name→def map for O(1) lookup inside gen_dll_fn.
    let struct_map: HashMap<String, &CStructDef> =
        struct_defs.iter().filter(|d| struct_is_bridgeable(d)).map(|d| (d.name.clone(), d)).collect();

    let fns: String = sigs.iter().map(|sig| gen_dll_fn(sig, &struct_map, struct_defs)).collect();
    if sigs.iter().any(|s| matches!(s.ret, CType::ByValueStruct { .. })) {
        // このライブラリの構造体のクラスを引く名前の頭（`_STRUCT_PREFIX`）。中身から決めるので、置き場所が変わっても同じ
        let id = crate::interpreter::exec::simple_hash(&format!("{src}{fns}"));
        src.push_str(&format!(
            r#"
const _STRUCT_PREFIX: &str = "{STRUCT_KEY_MARK}{id:016x}$";

#[no_mangle]
pub unsafe extern "C" fn ar_struct_prefix(len: *mut usize) -> *const u8 {{
    *len = _STRUCT_PREFIX.len();
    _STRUCT_PREFIX.as_ptr()
}}
"#
        ));
    }
    src + &fns
}

/// ライブラリの構造体のクラスを引く名前（`<頭><構造体の名前>`・`ar_struct_prefix`）の始まり。Arrow の名前には書けない。
///
/// 中継コードは、値で返す構造体のクラスを `get_global` で引く。⚠ 以前は構造体の名前のまま引いていたので、呼び出し元のファイルに同じ名前の
/// クラスがあると、そのクラスで作ろうとして落ちた（open_bugs.md の #108）。
pub(crate) const STRUCT_KEY_MARK: &str = "$struct$";

/// 1 つの C 関数シグネチャの中継のソース: 値を返す本体 `{name}_tl_value(argv, argc) -> i64` と、公開の入口 `{name}_tl`（[`relay_entry`]）。
fn gen_dll_fn(sig: &CFnSig, struct_defs: &HashMap<String, &CStructDef>, all_defs: &[CStructDef]) -> String {
    let mut s = String::new();
    let n = &sig.name;

    // 今の Arrow から正しく呼べない関数は生成しない（型スタブ側も同じ判定で静的エラーにする・1-2）。
    // 値渡し・値返しの構造体は、C と**同じレイアウトの** `_Struct_{name}` を**値のまま**受け渡す
    // （ffi_value_exchange_plan.md 1-3）。呼び出し規約（8 バイトならレジスタ、それ以外は隠しポインタ…）は
    // Rust の `extern "C"` が合わせる。cpp-lib のシムも構造体を値で受け渡す（`gen_cpp_shim_source`）。
    // ⚠ 以前は「アドレスを渡す・戻り値をポインタとして読む」形で、cpp-dll では呼び出し規約が合わず落ちていた。
    // レイアウトが正確に分からない構造体（`has_exact_layout` が偽）は値で受け渡せないので、これも未対応。
    if sig.unsupported_reason(all_defs).is_some() {
        return String::new();
    }
    let extern_type = |ct: &CType| match ct {
        CType::ByValueStruct { type_name } => format!("_Struct_{type_name}"),
        other => other.rust_extern_type(),
    };

    // Build the C function-pointer type — pointers use their Rust extern type
    let param_types: Vec<String> = sig.params.iter().map(|(_, t)| extern_type(t)).collect();
    let fn_type = if sig.ret == CType::Void {
        format!("unsafe extern \"C\" fn({})", param_types.join(", "))
    } else {
        format!(
            "unsafe extern \"C\" fn({}) -> {}",
            param_types.join(", "),
            extern_type(&sig.ret)
        )
    };

    s.push_str(&format!(
        r#"
unsafe fn {n}_tl_value(argv: *const i64, _argc: i32) -> i64 {{
    type _F = {fn_type};
    let _fp: _F = std::mem::transmute(_loader::sym(_dll(), "{n}"));
"#
    ));

    // Marshal each argument
    for (i, (pname, ptype)) in sig.params.iter().enumerate() {
        s.push_str(&gen_arg(i, pname, ptype, struct_defs));
    }

    // 引数の変換（`to_int` / `to_float` / `to_bool` / 構造体のフィールド）でエラーが出たら、C 関数を呼ばずに戻る
    // （呼び出しの後でエラーが例外になる・7-12）。以前は数値でない値を黙って 0 にして呼んでいた。
    if !sig.params.is_empty() {
        s.push_str(&format!("    if ((*CB).pending_error)() != 0 {{ return {TL_NONE}i64; }}\n"));
    }

    // Build call argument list
    let args: Vec<String> = sig
        .params
        .iter()
        .map(|(pname, ptype)| match ptype {
            CType::Ptr { mutable: true, .. } => format!("&mut _ptr_{pname}"),
            CType::Ptr { mutable: false, .. } => format!("&_ptr_{pname}"),
            CType::PtrProtocol { by_pointer: true, mutable: true } => format!("&mut _{pname} as *mut _ArPtrProtocol"),
            CType::PtrProtocol { by_pointer: true, mutable: false } => format!("&_{pname} as *const _ArPtrProtocol"),
            _ => format!("_{pname}"),
        })
        .collect();

    s.push_str(&gen_call(sig, &args.join(", "), struct_defs, all_defs));

    s.push_str(&gen_write_back(sig));

    if sig.ret == CType::Void {
        s.push_str("    0i64\n");
    } else {
        s.push_str("    _ret\n");
    }
    s.push_str("}\n");
    s.push_str(&relay_entry(&format!("{n}_tl")));

    // 統一 typed ABI 変種を追加生成（全プリミティブ + raw レイアウト既知の構造体ポインタ／
    // by-value 構造体のシグネチャの場合のみ）
    if cpp_typed_eligible(sig, all_defs) {
        s.push_str(&gen_dll_fn_typed(sig, struct_defs));
    }
    s
}

/// 引数 1 つ（`argv` の `i` 番目のハンドル）を C の値 `_{pname}` に変換するコード。
fn gen_arg(i: usize, pname: &str, ptype: &CType, struct_defs: &HashMap<String, &CStructDef>) -> String {
    let mut s = String::new();
    let h = format!("*argv.offset({i})");
    match ptype {
        CType::Ptr { inner, mutable: true } => {
            s.push_str(&format!(
                "    let mut _ptr_{pname}: {} = {};\n",
                inner.rust_extern_type(),
                inner.from_handle(&h)
            ));
        }
        CType::Ptr { inner, mutable: false } => {
            s.push_str(&format!(
                "    let _ptr_{pname}: {} = {};\n",
                inner.rust_extern_type(),
                inner.from_handle(&h)
            ));
        }
        // `char*`（書き込み用）は出力バッファ（4-7・D-14）: `bytes` のコピーを渡し、呼び出しの後で同じ長さの `bytes` として
        // 書き戻す（下の書き戻し）。名前つきの `mut` 変数なら呼び出し元の変数へ戻る（`PtrParam::MutPtr`）
        CType::CharPtr { wide: false, mutable: true } => {
            s.push_str(&format!(
                "    let mut _n_{pname}: i64 = 0;\n    let _{pname} = ((*CB).bytes_buf_arg)({h}, &mut _n_{pname});\n"
            ));
        }
        CType::CharPtr { .. } => {
            // `const char*` は `bytes` か `None`（NULL・4-3・D-13）。`str` や NUL を含む `bytes` は `bytes_arg` が
            // エラーを設定し、下の `pending_error` で C 関数を呼ばずに戻る（呼び出しの後でエラーが例外になる）。
            // ⚠ 以前は `str` を UTF-8 で渡していた（Shift-JIS のライブラリで黙って文字化けする・D-13）
            s.push_str(&format!("    let _{pname} = {};\n", ptype.from_handle(&h)));
        }
        // `ArPtrProtocol`（4-4）: `Ptr` か `None` から構造体を組み立てる。書き込み用ポインタは呼び出しの後で、C が
        // `address` を 0 に書き戻したかを伝える（下の `protocol_done`）
        CType::PtrProtocol { by_pointer, mutable } => {
            let writable = *by_pointer && *mutable;
            s.push_str(&format!(
                "    let mut _{pname}: _ArPtrProtocol = std::mem::zeroed();\n    ((*CB).protocol_arg)({h}, &mut _{pname} as *mut _ArPtrProtocol as *mut u8, {});\n",
                writable as i32
            ));
        }
        CType::ByValueStruct { type_name } => {
            // 冒頭の `CFnSig::unsupported_reason` で、C と同じレイアウトの分かる構造体だけが来る
            let def = struct_defs[type_name.as_str()];
            // Read each field from the Arrow instance via get_attr and build the C struct (by value).
            // ポインタのフィールドは D-7 の規則（4-6・`field_from_handle`）。エラーは下の `pending_error` で拾う
            for (fname, ftype) in &def.fields {
                let attr_h = format!("((*CB).get_attr)({h}, b\"{fname}\\0\".as_ptr(), {})", fname.len());
                if let CType::PtrProtocol { by_pointer: false, .. } = ftype {
                    s.push_str(&format!(
                        "    let mut _{pname}_{fname}: _ArPtrProtocol = std::mem::zeroed();\n    ((*CB).protocol_arg)({attr_h}, &mut _{pname}_{fname} as *mut _ArPtrProtocol as *mut u8, 0);\n"
                    ));
                    continue;
                }
                s.push_str(&format!(
                    "    let _{pname}_{fname}: {} = {};\n",
                    ctype_to_rust_field(ftype).unwrap(),
                    field_from_handle(ftype, &attr_h)
                ));
            }
            let field_inits: String = def.fields.iter()
                .map(|(f, _)| format!("{f}: _{pname}_{f}"))
                .collect::<Vec<_>>()
                .join(", ");
            s.push_str(&format!(
                "    let _{pname} = _Struct_{type_name} {{ {field_inits} }};\n"
            ));
        }
        _ => {
            s.push_str(&format!("    let _{pname} = {};\n", ptype.from_handle(&h)));
        }
    }
    s
}

/// C 関数を呼び、戻り値をハンドル `_ret` に変換するコード（`args`: 引数の列・`void` なら `_ret` は作らない）。
fn gen_call(sig: &CFnSig, args: &str, struct_defs: &HashMap<String, &CStructDef>, all_defs: &[CStructDef]) -> String {
    let mut s = String::new();
    if sig.ret == CType::Void {
        s.push_str(&format!("    _fp({});\n", args));
    } else if let CType::ByValueStruct { type_name } = &sig.ret {
        // 戻り値も値のまま受け取る（冒頭の `CFnSig::unsupported_reason` で、C と同じレイアウトの分かる構造体だけが来る）
        let def = struct_defs[type_name.as_str()];
        s.push_str(&format!(
            "    let _raw_r: _Struct_{type_name} = _fp({});\n",
            args
        ));
        // コンストラクタは呼ばない（4-6）: 正確なレイアウトなら C のバイト列をそのまま写し、ポインタのフィールドを持つ
        // 構造体は D-7 の規則で変換したフィールドを宣言順に入れる。⚠ 以前はフィールドをコンストラクタへ渡して作り直していた
        s.push_str(&format!(
            "    let _key = format!(\"{{_STRUCT_PREFIX}}{type_name}\");\n    let _cls = ((*CB).get_global)(_key.as_ptr(), _key.len() as i32);\n"
        ));
        if def.has_exact_layout() {
            s.push_str(&format!(
                "    let _ret = if _cls != 0 {{ ((*CB).make_raw_instance)(_cls, &_raw_r as *const _Struct_{type_name} as *const u8, std::mem::size_of::<_Struct_{type_name}>() as i64) }} else {{ 0i64 }};\n"
            ));
        } else {
            let names = all_defs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(",");
            for (fname, ftype) in &def.fields {
                s.push_str(&format!(
                    "    let _{fname}_h = {};\n",
                    field_to_handle(ftype, &format!("_raw_r.{fname}"), &names)
                ));
                // 符号なし 64 ビットの 2^63 以上は OverflowError（1-6）。例外のハンドルをフィールドにしない
                if ftype.to_handle_may_raise() {
                    s.push_str(&format!(
                        "    if _{fname}_h == {TL_EXCEPTION}i64 {{ return {TL_EXCEPTION}i64; }}\n"
                    ));
                }
            }
            let n_fields = def.fields.len();
            let items: String = def.fields.iter().map(|(f, _)| format!("_{f}_h")).collect::<Vec<_>>().join(", ");
            s.push_str(&format!("    let _fields = [{items}];\n"));
            s.push_str(&format!(
                "    let _ret = if _cls != 0 {{ ((*CB).make_instance)(_cls, _fields.as_ptr(), {n_fields}) }} else {{ 0i64 }};\n"
            ));
        }
    } else if let CType::PtrProtocol { by_pointer: false, .. } = &sig.ret {
        // `ArPtrProtocol` の値返し（4-5）: `Ptr` にする（要素の型名はこのヘッダの構造体と照合する）
        let names = all_defs.iter().map(|d| d.name.as_str()).collect::<Vec<_>>().join(",");
        s.push_str(&format!("    let _r: _ArPtrProtocol = _fp({});\n", args));
        s.push_str(&format!(
            "    let _ret = ((*CB).protocol_ret)(&_r as *const _ArPtrProtocol as *const u8, b\"{names}\".as_ptr(), {});\n",
            names.len()
        ));
    } else {
        s.push_str(&format!("    let _r = _fp({});\n", args));
        s.push_str(&format!("    let _ret = {};\n", sig.ret.to_handle("_r")));
    }
    s
}

/// 呼び出しの後で、C が書き換えた引数を呼び出し元へ戻すコード。
fn gen_write_back(sig: &CFnSig) -> String {
    let mut s = String::new();

    // `ArPtrProtocol*`（C の側で解放できる）: `address` が 0 に書き戻されていたら Arrow の `Ptr` を使えなくする（4-4）
    for (i, (pname, ptype)) in sig.params.iter().enumerate() {
        if let CType::PtrProtocol { by_pointer: true, mutable: true } = ptype {
            s.push_str(&format!("    ((*CB).protocol_done)(*argv.offset({i}), _{pname}.address);\n"));
        }
    }

    // 出力バッファ（4-7）: C が書いた中身を同じ長さの `bytes` にして書き戻す
    for (i, (pname, ptype)) in sig.params.iter().enumerate() {
        if let CType::CharPtr { wide: false, mutable: true } = ptype {
            s.push_str(&format!(
                "    if !_{pname}.is_null() {{ ((*CB).write_handle)(*argv.offset({i}), ((*CB).make_bytes)(_{pname}, _n_{pname})); }}\n"
            ));
        }
    }

    // Write-back for mutable pointer params (after call, before return)
    for (i, (pname, ptype)) in sig.params.iter().enumerate() {
        if let CType::Ptr { inner, mutable: true } = ptype {
            let h = format!("*argv.offset({i})");
            let new_h = inner.to_handle(&format!("_ptr_{pname}"));
            if inner.to_handle_may_raise() {
                // 符号なし 64 ビットの 2^63 以上は OverflowError（1-6）。例外のハンドルを書き戻さない
                s.push_str(&format!(
                    "    let _wb_{pname} = {new_h};\n    if _wb_{pname} == {TL_EXCEPTION}i64 {{ return {TL_EXCEPTION}i64; }}\n    ((*CB).write_handle)({h}, _wb_{pname});\n"
                ));
            } else {
                s.push_str(&format!("    ((*CB).write_handle)({h}, {new_h});\n"));
            }
        }
    }
    s
}

/// C 関数が typed ABI（`{name}_typed`）でエクスポート可能か。
///
/// - 戻り値: void/int/long/float/double のみ（構造体戻り値は非対応 — ハンドル経路のまま）
/// - パラメータ: int/long/float/double に加え、`raw_layout()` が既知の構造体への
///   ポインタ（`OpaqueStructPtr`）・by-value 構造体（`ByValueStruct`）、および
///   プリミティブ書き込みポインタ（`int*` / `double*` 等 — `AbiTy::OutPtr`）も可
/// exec.rs 側の `build_cpp_typed_sig` と条件を一致させること。
pub(crate) fn cpp_typed_eligible(sig: &CFnSig, all_defs: &[CStructDef]) -> bool {
    // 判定は `cpp_header` の 1 か所（未対応の判定 `unsupported_reason` も同じものを使う・1-2）
    sig.typed_abi_eligible(all_defs)
}

/// `{name}_typed(args: *const u64, ret: *mut u64, err: *mut ErrSlot) -> u32` を生成する。
///
/// - シンボルは初回呼び出し時に1度だけ解決して static にキャッシュする
/// - スカラー引数は u64 スロットから直接変換（int はキャスト、float はビット再解釈）
/// - 構造体ポインタ引数（`OpaqueStructPtr`）は u64 スロットの値をそのまま
///   `*mut/*const _Struct_{name}` にキャストする（インタープリタ側が
///   `InstanceData.raw` のフィールド領域アドレスを渡す — ゼロコピー）
/// - by-value 構造体引数（`ByValueStruct`）は同じアドレスから `*_Struct_{name}` として
///   デリファレンス・コピーしてから値渡しする（Rust の Copy セマンティクスにより
///   呼び出し先はこの関数のスタック上のコピーのみを見る — Arrow 側の原本は不変）
/// - CB コールバックは一切使わない。C 関数は Arrow 例外を投げないため、
///   シンボル欠落時（status 1）以外は常に status 0
fn gen_dll_fn_typed(sig: &CFnSig, struct_defs: &HashMap<String, &CStructDef>) -> String {
    let n = &sig.name;

    // 正確なレイアウトの構造体（`_Struct_` のコピーがある）か。レイアウトの分からない構造体ポインタは `Ptr` のアドレスを
    // そのまま渡す（4-4）。⚠ `build_cpp_typed_sig` の `raw_layouts` と同じ判定
    let exact = |name: &str| struct_defs.get(name).is_some_and(|d| d.has_exact_layout());
    let param_types: Vec<String> = sig.params.iter().map(|(_, t)| match t {
        CType::OpaqueStructPtr { type_name, mutable } if exact(type_name) => {
            if *mutable { format!("*mut _Struct_{type_name}") } else { format!("*const _Struct_{type_name}") }
        }
        CType::ByValueStruct { type_name } => format!("_Struct_{type_name}"),
        CType::PtrProtocol { by_pointer: false, .. } => "_ArPtrProtocol".to_string(),
        CType::PtrProtocol { by_pointer: true, mutable: true } => "*mut _ArPtrProtocol".to_string(),
        CType::PtrProtocol { by_pointer: true, mutable: false } => "*const _ArPtrProtocol".to_string(),
        other => other.rust_extern_type(),
    }).collect();
    let fn_type = if sig.ret == CType::Void {
        format!("unsafe extern \"C\" fn({})", param_types.join(", "))
    } else {
        format!(
            "unsafe extern \"C\" fn({}) -> {}",
            param_types.join(", "),
            sig.ret.rust_extern_type()
        )
    };

    let mut s = format!(
        r#"
static mut _FPT_{n}: usize = 0;
#[no_mangle]
pub unsafe extern "C" fn {n}_typed(_args: *const u64, _ret: *mut u64, _err: *mut u8) -> u32 {{
    if _FPT_{n} == 0 {{
        let p = _loader::sym(_dll(), "{n}");
        _FPT_{n} = if p == 0 {{ usize::MAX }} else {{ p }};
    }}
    if _FPT_{n} == usize::MAX {{ return 1; }}
    type _F = {fn_type};
    let _fp: _F = std::mem::transmute(_FPT_{n});
"#
    );

    // 引数変換: u64 スロット → C 型（コールバックなしの純キャスト／ポインタキャスト）
    for (i, (pname, ptype)) in sig.params.iter().enumerate() {
        match ptype {
            // C の幅と符号に切り詰める（1-6。以前は int を i32、long を i64 にまとめていた）
            CType::Int { width, signed } => {
                let rt = super::types::int_rust_type(*width, *signed);
                s.push_str(&format!("    let _{pname}: {rt} = (*_args.offset({i})) as i64 as {rt};\n"));
            }
            CType::Float => {
                s.push_str(&format!("    let _{pname}: f32 = f64::from_bits(*_args.offset({i})) as f32;\n"));
            }
            CType::Double => {
                s.push_str(&format!("    let _{pname}: f64 = f64::from_bits(*_args.offset({i}));\n"));
            }
            CType::OpaqueStructPtr { type_name, mutable } if exact(type_name) => {
                let kw = if *mutable { "mut" } else { "const" };
                s.push_str(&format!(
                    "    let _{pname} = (*_args.offset({i})) as usize as *{kw} _Struct_{type_name};\n"
                ));
            }
            // 4-4: スロットはアドレス（`Ptr` / `bytes` のコピー / 組み立てた `ArPtrProtocol`）か 0/1（`bool`）
            CType::OpaqueStructPtr { .. } | CType::VoidPtr => {
                s.push_str(&format!("    let _{pname} = (*_args.offset({i})) as usize as *mut i8;\n"));
            }
            CType::CharPtr { wide: false, mutable: false } => {
                s.push_str(&format!("    let _{pname} = (*_args.offset({i})) as usize as *const u8;\n"));
            }
            CType::Bool => {
                s.push_str(&format!("    let _{pname}: u8 = (*_args.offset({i}) != 0) as u8;\n"));
            }
            CType::PtrProtocol { by_pointer: false, .. } => {
                s.push_str(&format!(
                    "    let _{pname} = *((*_args.offset({i})) as usize as *const _ArPtrProtocol);\n"
                ));
            }
            CType::PtrProtocol { by_pointer: true, mutable } => {
                let kw = if *mutable { "mut" } else { "const" };
                s.push_str(&format!(
                    "    let _{pname} = (*_args.offset({i})) as usize as *{kw} _ArPtrProtocol;\n"
                ));
            }
            CType::ByValueStruct { type_name } => {
                // アドレスから直接コピー（呼び出し元の raw メモリには一切触れない）
                s.push_str(&format!(
                    "    let _{pname} = *((*_args.offset({i})) as usize as *const _Struct_{type_name});\n"
                ));
            }
            // プリミティブ書き込みポインタ（AbiTy::OutPtr）: スロット値は
            // インタープリタが用意したローカル u64 のアドレス — C 幅のポインタにキャスト。
            CType::Ptr { inner, mutable: true } => {
                let rt = inner.rust_extern_type();
                s.push_str(&format!(
                    "    let _{pname} = (*_args.offset({i})) as usize as *mut {rt};\n"
                ));
            }
            _ => unreachable!("cpp_typed_eligible guarantees supported params"),
        }
    }
    let _ = struct_defs; // 適格性は呼び出し元で確認済み（この関数は生成のみ）

    let call_args: Vec<String> = sig.params.iter().map(|(p, _)| format!("_{p}")).collect();
    let call = format!("_fp({})", call_args.join(", "));

    match sig.ret {
        CType::Void => {
            s.push_str(&format!("    {call};\n    *_ret = 0;\n"));
        }
        // 符号付きは符号拡張・符号なしはゼロ拡張（`as i64`）。符号なし 64 ビットの 2^63 以上は `int` に収まらない
        // ので OverflowError（1-6）
        CType::Int { width, signed } => {
            if super::types::int_rust_type(width, signed) == "u64" {
                s.push_str(&format!(
                    "    let _u: u64 = {call};\n    if _u > i64::MAX as u64 {{ return _typed_overflow_u64(_err); }}\n    *_ret = _u;\n"
                ));
            } else {
                s.push_str(&format!("    *_ret = ({call} as i64) as u64;\n"));
            }
        }
        CType::Float | CType::Double => {
            s.push_str(&format!("    *_ret = ({call} as f64).to_bits();\n"));
        }
        // 4-4: `bool` は 0/1、ポインタはアドレス（Arrow 側が bytes / 借用の Ptr にする・`decode_typed_ret`）
        CType::Bool => {
            s.push_str(&format!("    *_ret = ({call} != 0) as u64;\n"));
        }
        CType::CharPtr { .. } | CType::VoidPtr | CType::OpaqueStructPtr { .. } | CType::Ptr { .. } => {
            s.push_str(&format!("    *_ret = {call} as usize as u64;\n"));
        }
        // 4-5: `ArPtrProtocol` の値返しは、`*_ret` が指す呼び出し側の領域へ書く（`invoke_typed_abi`）
        CType::PtrProtocol { by_pointer: false, .. } => {
            s.push_str(&format!("    std::ptr::write((*_ret) as usize as *mut _ArPtrProtocol, {call});\n"));
        }
        _ => unreachable!(),
    }
    s.push_str("    0\n}\n");
    s
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod int_width_tests;
