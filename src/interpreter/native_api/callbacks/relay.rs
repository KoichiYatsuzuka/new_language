// callbacks/relay.rs — C / C++ / Rust のライブラリの中継 DLL（`import[cpp-dll]` / `import[cpp-lib]` / `import[rs]`）が使う表（object_memory_plan.md 4-3 の ⅱ）。
//
// 中継 DLL は、引数のハンドルを C / Rust の値に変えて利用者のライブラリの関数を呼び、戻り値をハンドルにして返す Rust のソース
// （`cpp_bridge/codegen.rs`・`partial_compiler/rs_loader/codegen.rs`）からその場で作る。使うのは値の変換と、`import[rs]` のクラスの属性・生成だけなので、
// 生成コードの表（`ArCallbacks`）とは別の表 [`ArRelay`] を渡す。
//
// - 表の本物（[`ArRelay`] と `RELAY`）と、中継のソースに書く同じ構造体の宣言（[`relay_source`]）を 1 つの一覧から作るので、位置はずれない。
//   ⚠ 以前は生成コードの表の先頭 50 個を中継のソースに手で写していて、生成コードの表を並べ替えられなかった
// - 公開の入口は `.arc` と同じ形（[`relay_entry`]）: 状態を戻り値（0 = 成功・1 = エラーか例外が積まれている）、値を出力の引数で返す（D-7）。
//   ⚠ 以前は値だけを返していた
// - 中継のソースは、使うときに今の exe が書いたものからだけ作る（`cpp-lib` のキャッシュはソースのハッシュで照らして作り直す）ので、版は持たない

use super::*;

/// 表の一覧（名前・引数の型・戻り値の型・入口の関数）から、表の型 [`ArRelay`]・表 `RELAY`・中継のソースに書くフィールドの宣言 `RELAY_FIELDS` を作る。
macro_rules! relay_table {
    ($($(#[$doc:meta])* $name:ident: fn($($arg:ty),*) $(-> $ret:ty)? = $entry:path;)*) => {
        /// 中継 DLL に `ar_init_relay` で渡す C 互換の関数ポインタの表（このファイルの先頭）。
        #[repr(C)]
        pub struct ArRelay {
            $($(#[$doc])* pub $name: extern "C-unwind" fn($($arg),*) $(-> $ret)?,)*
        }

        pub(crate) static RELAY: ArRelay = ArRelay { $($name: $entry,)* };

        const RELAY_FIELDS: &str = concat!(
            $("    ", stringify!($name), ": unsafe extern \"C\" fn(", $(stringify!($arg), ", ",)* ")", $(" -> ", stringify!($ret),)? ",\n",)*
        );
    };
}

relay_table! {
    make_int: fn(i64) -> i64 = ar_make_int;
    make_float: fn(f64) -> i64 = ar_make_float;
    make_str: fn(*const u8, i32) -> i64 = ar_make_str;
    make_list: fn(*const i64, i32) -> i64 = ar_make_list;
    /// `char*` / `wchar_t*` の戻り値を `bytes` にする（`len` バイトをコピーする。NUL 終端の長さは中継コードが数える）。
    make_bytes: fn(*const u8, i64) -> i64 = ar_make_bytes;
    /// ポインタの戻り値を借用の `Ptr[elem]` にする（Arrow は解放しない・ffi_value_exchange_plan.md D-7）。アドレス 0（NULL）は `None`（D-8）。
    make_ptr: fn(u64, *const u8, i32) -> i64 = ar_make_ptr;
    to_int: fn(i64) -> i64 = ar_to_int;
    to_float: fn(i64) -> f64 = ar_to_float;
    /// `bool` の引数（C の `bool`・Rust の `bool`）を 0 / 1 にする。`True` / `False` 以外はエラーを設定して 0。
    to_bool: fn(i64) -> i32 = ar_to_bool;
    /// 文字列のハンドルを NUL 終端の C 文字列のポインタにする。ポインタは最外のネイティブ呼び出しの終わりまで有効。
    to_cstr: fn(i64) -> *const u8 = ar_to_cstr;
    /// `const char*` の引数: `bytes`（NUL を付けたコピー・最外のネイティブ呼び出しが終わるまで有効）か `None`（NULL）。
    /// `str` はエラー（文字コードを書かせる・ffi_value_exchange_plan.md D-13）。
    bytes_arg: fn(i64) -> *const u8 = ar_bytes_arg;
    /// `char*`（書き込み用）の引数: `bytes` のコピー（NUL を含んでよい・末尾に NUL を 1 つ足す）を作り、そのアドレスを返して
    /// 長さを `len` に書く。`None` は NULL。呼び出しの後で中継コードが `make_bytes` で読み直して `write_handle` で書き戻す。
    bytes_buf_arg: fn(i64, *mut i64) -> *mut u8 = ar_bytes_buf_arg;
    /// `void*` / 構造体ポインタの引数: `Ptr`（要素型が `elem` と合うもの。`"void"` はどれでも）か `None`（NULL）。
    ptr_arg: fn(i64, *const u8, i32) -> u64 = ar_ptr_arg;
    /// `ArPtrProtocol` の引数: `Ptr`（か `None`）から構造体を組み立てて `out`（中継コードの局所変数）へ書く。
    /// `writable` は `ArPtrProtocol*`（C の側で解放できる）。要素の型名の文字列は最外の呼び出しが終わるまで生きる。
    protocol_arg: fn(i64, *mut u8, i32) = ar_protocol_arg;
    /// `ArPtrProtocol*` の引数の呼び出し後: C が `address` を 0 に書き戻していたら、その `Ptr` を使えなくする。
    protocol_done: fn(i64, u64) = ar_protocol_done;
    /// `ArPtrProtocol` の戻り値（中継コードの局所変数を指す）を `Ptr`（所有・STATIC）にする。`structs` はそのヘッダの
    /// 構造体の名前を `,` でつないだもの（要素の型名の照合）。合わなければエラーを設定して `None`。
    protocol_ret: fn(*const u8, *const u8, i32) -> i64 = ar_protocol_ret;
    /// 値返しの構造体（正確なレイアウト）: C のバイト列をクラス `cls` のインスタンスへ写す（コンストラクタは呼ばない）。
    make_raw_instance: fn(i64, *const u8, i64) -> i64 = ar_make_raw_instance;
    /// 値返しの構造体（ポインタのフィールドあり）: 変換済みのフィールドの値を宣言順に入れたインスタンスを作る（同上）。
    make_instance: fn(i64, *const i64, i32) -> i64 = ar_make_instance;
    /// ハンドル `target_h` の値を `new_val_h` の値で上書きする（`T*` の引数の書き戻し）。
    write_handle: fn(i64, i64) = ar_write_handle;
    get_attr: fn(i64, *const u8, i32) -> i64 = ar_get_attr;
    /// `import[rs]` のクラスの、Arrow の側のコピーを更新する（`set_attr_val`・setter へ再入しない）。
    set_attr: fn(i64, *const u8, i32, i64) = ar_set_attr;
    get_global: fn(*const u8, i32) -> i64 = ar_get_global;
    call_fn: fn(i64, *const i64, i32) -> i64 = ar_call_fn;
    is_type: fn(i64, *const u8, i32) -> i64 = ar_is_type;
    iter_from: fn(i64) -> i64 = ar_iter_from;
    iter_next: fn(i64) -> i64 = ar_iter_next;
    /// 例外を積み、`TL_EXCEPTION` を返す（型の名前, 文面）。
    raise_exc: fn(i64, i64) -> i64 = ar_raise_exc;
    /// エラーか例外が積まれているか。中継コードは引数を全部変換した後にこれを見て、1 なら利用者のライブラリの関数を**呼ばずに**戻る
    /// （ffi_value_exchange_plan.md 7-12）。公開の入口（[`relay_entry`]）も、これで状態を決める。
    pending_error: fn() -> i32 = ar_pending_error;
}

/// 中継のソースの先頭に書く宣言: 表の構造体・表のポインタを受け取る `ar_init_relay`・公開の入口の状態を決める `_finish`。
///
/// 例: `relay_source()` は `struct ArRelay {` と `pub unsafe extern "C" fn ar_init_relay(` を含む
pub(crate) fn relay_source() -> String {
    format!(
        r#"
#[repr(C)]
struct ArRelay {{
{RELAY_FIELDS}}}

static mut CB: *const ArRelay = std::ptr::null();

#[no_mangle]
pub unsafe extern "C" fn ar_init_relay(relay: *const ArRelay) {{ CB = relay; }}

// The exported entries return a status (0 = the value is in `out`, 1 = an error is pending), like the entries of a compiled module.
unsafe fn _finish(value: i64, out: *mut i64) -> i32 {{
    if value == {TL_EXCEPTION}i64 || ((*CB).pending_error)() != 0 {{ return 1; }}
    *out = value;
    0
}}
"#
    )
}

/// 中継の公開の入口 `symbol` のソース。値を返す本体は、生成器が `{symbol}_value` の名前で書く。
///
/// 例: `relay_entry("add_tl")` は `pub unsafe extern "C" fn add_tl(args: *const i64, n: i32, out: *mut i64) -> i32 { _finish(add_tl_value(args, n), out) }`
pub(crate) fn relay_entry(symbol: &str) -> String {
    format!(
        "#[no_mangle]\npub unsafe extern \"C\" fn {symbol}(args: *const i64, n: i32, out: *mut i64) -> i32 {{ _finish({symbol}_value(args, n), out) }}\n\n"
    )
}
