// native_api/callbacks.rs — ネイティブ DLL へ渡す C ABI コールバック(`extern "C" fn ar_*`)群と
// それらを束ねる `CALLBACKS` テーブル。全ての重い操作はインタープリタ経由でルーティングする。

use crate::interpreter::{DictData, TupleData, Value};
use super::*;

mod values;
mod calls;
mod attrs;
mod iter;
mod arena;
mod convert;
mod exceptions;
mod fields;
mod construct;
mod blocks;
mod owned;
mod status;

use self::values::*;
use self::calls::*;
use self::attrs::*;
use self::iter::*;
use self::arena::*;
use self::convert::*;
use self::exceptions::*;
use self::fields::*;
use self::construct::*;
use self::blocks::*;
use self::owned::*;
// 数を数のまま受け取る入口へ渡す値の規則（`call_native_method_at`・object_memory_plan.md 3-24 の ⅳ）
pub(super) use self::convert::{native_float_of, native_int_of};

/// ネイティブ側から渡された `(ptr, len)` を `&str` にする。
///
/// 不正な UTF-8・負の長さ・長さのある NULL は、黙って受け取らずに呼び出しのエラー（`error`）にして
/// `None` を返す（ffi_value_exchange_plan.md 1-4・規約「掬いきれなかった選択肢はエラーにする」）。
/// ⚠ 以前は UTF-8 を検証せずに `str` にしていて、C の `char*`（CP932 などもありうる）が来ると未定義動作だった。
fn native_str<'a>(ptr: *const u8, len: i32, what: &str) -> Option<&'a str> {
    let bytes: &'a [u8] = if len == 0 {
        &[]
    } else if len < 0 || ptr.is_null() {
        set_native_error(format!("NativeError: invalid {what} from native code (pointer {ptr:?}, length {len})"));
        return None;
    } else {
        // SAFETY: ネイティブ側が `len` バイトの有効な領域を渡す契約（C ABI の呼び出し規約）。
        unsafe { std::slice::from_raw_parts(ptr, len as usize) }
    };
    match std::str::from_utf8(bytes) {
        Ok(s) => Some(s),
        Err(e) => {
            set_native_error(format!("NativeError: {what} from native code is not valid UTF-8 ({e})"));
            None
        }
    }
}

fn set_native_error(msg: String) {
    with_state(|s| s.borrow_mut().error.set(msg));
}

// ── Static callbacks instance ─────────────────────────────────────────────────

pub(crate) static CALLBACKS: ArCallbacks = ArCallbacks {
    make_int: ar_make_int,
    make_float: ar_make_float,
    make_bool: ar_make_bool,
    make_str: ar_make_str,
    make_list: ar_make_list,
    make_tuple: ar_make_tuple,
    make_dict: status::make_dict,
    make_none: ar_make_none,
    is_truthy: status::is_truthy,
    binop: status::binop,
    unop: status::unop,
    call_fn: status::call_fn,
    get_attr: ar_get_attr,
    set_attr: ar_set_attr,
    subscript: status::subscript,
    get_global: ar_get_global,
    iter_from: ar_iter_from,
    iter_next: ar_iter_next,
    is_type: ar_is_type,
    arena_save: ar_arena_save,
    arena_compact: ar_arena_compact,
    compact_many: ar_compact_many,
    to_int: status::to_int,
    to_float: status::to_float,
    deep_copy: ar_deep_copy,
    to_cstr: ar_to_cstr,
    write_handle: ar_write_handle,
    list_append: ar_list_append,
    raise_exc: ar_raise_exc,
    make_cell: ar_make_cell,
    get_cell: ar_get_cell,
    set_cell: ar_set_cell,
    call_method: status::call_method,
    get_float_field: ar_get_float_field,
    get_int_field: ar_get_int_field,
    flat_data_ptr: ar_flat_data_ptr,
    flat_len: ar_flat_len,
    fn_trampoline: ar_fn_trampoline,
    to_bool: ar_to_bool,
    pending_error: ar_pending_error,
    make_bytes: ar_make_bytes,
    make_ptr: ar_make_ptr,
    bytes_arg: ar_bytes_arg,
    ptr_arg: ar_ptr_arg,
    protocol_arg: ar_protocol_arg,
    protocol_done: ar_protocol_done,
    protocol_ret: ar_protocol_ret,
    make_raw_instance: ar_make_raw_instance,
    make_instance: ar_make_instance,
    bytes_buf_arg: ar_bytes_buf_arg,
    call_builtin: status::call_builtin,
    assign_attr: ar_assign_attr,
    get_trait_attr: status::get_trait_attr,
    assign_trait_attr: status::assign_trait_attr,
    copy_arg: ar_copy_arg,
    call_method_m: status::call_method_m,
    bind_value: status::bind_value,
    let_from_name: status::let_from_name,
    get_attr_ic: status::get_attr_ic,
    get_float_field_ic: status::get_float_field_ic,
    get_int_field_ic: status::get_int_field_ic,
    assign_attr_ic: status::assign_attr_ic,
    enter_method_ctx: ar_enter_method_ctx,
    leave_method_ctx: ar_leave_method_ctx,
    method_guard: ar_method_guard,
    assign_int_field_ic: status::assign_int_field_ic,
    assign_float_field_ic: status::assign_float_field_ic,
    construct: status::construct,
    len: status::len,
    str_of_int: ar_str_of_int,
    construct_ic: status::construct_ic,
    iter_drop: ar_iter_drop,
    make_str_ic: ar_make_str_ic,
    call_method_ic: status::call_method_ic,
    assign_path_ic: status::assign_path_ic,
    set_fresh: ar_set_fresh,
    copy_fresh: status::copy_fresh,
    borrow_or_copy: status::borrow_or_copy,
    inst_block: ar_inst_block,
    attr_block: ar_attr_block,
    expect_ret: status::expect_ret,
    _moved_81: 0,
    _moved_82: 0,
    new_instance: ar_new_instance,
    iter_next_at: status::iter_next_at,
    num_field_ptr: ar_num_field_ptr,
    attr_blocks: ar_attr_blocks,
    iter_begin: status::iter_begin,
    _moved_88: 0,
    _moved_89: 0,
    expect_num: status::expect_num,
    subscript_num: status::subscript_num,
    iter_begin_num: status::iter_begin_num,
    cond_binop: status::cond_binop,
    is_type_ic: status::is_type_ic,
    call_fast_builtin: status::call_fast_builtin,
    num_of: status::num_of,
    str_of_float: ar_str_of_float,
    get_global_ic: status::get_global_ic,
    get_global_num: status::get_global_num,
    call_method_fast: status::call_method_fast,
    list_push: status::list_push,
    list_push_num: status::list_push_num,
    str_concat: status::str_concat,
    fn_typed_ptr: ar_fn_typed_ptr,
    _moved_105: 0,
    subscript_lit_num: status::subscript_lit_num,
    subscript_key: status::subscript_key,
    contains_key: status::contains_key,
    enum_member_ic: status::enum_member_ic,
    eq_enum_member: status::eq_enum_member,
    num_field_read_ptr: ar_num_field_read_ptr,
    construct_args: status::construct_args,
    assign_attr_fresh: status::assign_attr_fresh,
    set_item: status::set_item,
    elem_num_ptr: ar_elem_num_ptr,
    unpack: status::unpack,
    iter_begin_items: status::iter_begin_items,
    subscript_slice: status::subscript_slice,
    set_slice: status::set_slice,
    make_seq: status::make_seq,
    make_seq_of: status::make_seq_of,
    construct_args_built: status::construct_args_built,
    init_slots: status::init_slots,
    list_push_num_at: status::list_push_num_at,
    list_push_at: status::list_push_at,
    iter_begin_num_at: status::iter_begin_num_at,
    str_concat_at: status::str_concat_at,
    iter_begin_pinned_at: status::iter_begin_pinned_at,
    iter_begin_at: status::iter_begin_at,
    _moved_140: 0,
    obj_to_handle: ar_obj_to_handle,
    handle_obj: ar_handle_obj,
    alloc_instance: ar_alloc_instance,
    init_slots_at: status::init_slots_at,
    obj_give_handle: ar_obj_give_handle,
    list_push_owned: status::list_push_owned,
    _moved_147: 0,
    _moved_148: 0,
    _moved_149: 0,
    str_concat_into_h: status::str_concat_into_h,
    str_slot_handle: ar_str_slot_handle,
    _moved_152: 0,
    str_borrow: status::str_borrow,
    str_slot_give: ar_str_slot_give,
    _moved_155: 0,
    make_dict_of: status::make_dict_of,
    _moved_157: 0,
    str_char_into_h: status::str_char_into_h,
    str_char_at: status::str_char_at,
    _moved_160: 0,
    raise_value: ar_raise_value,
    catch_exception: ar_catch_exception,
    exc_match: ar_exc_match,
    exc_is: ar_exc_is,
    set_add_num: status::set_add_num,
    push_text: status::push_text,
    reassign_value: status::reassign_value,
    tagged_handle: blocks::ar_tagged_handle,
    handle_tagged: blocks::ar_handle_tagged,
    end_handling: ar_end_handling,
    _moved_125: 0,
    call_method_fast_lit: status::call_method_fast_lit,
    check_py_attr: status::check_py_attr,
    _moved_128: 0,
    restricted_members: &crate::interpreter::value::RESTRICTED_MEMBERS,
    iter_begin_pinned: status::iter_begin_pinned,
};

/// 実行時の表（`ArRuntime`・object_memory_plan.md D-18・3-18）。
pub(crate) static RUNTIME: ArRuntime = ArRuntime {
    pending_flag: ar_pending_flag,
    exc_pending: ar_exc_pending,
    zero_div: ar_zero_div,
    int_overflow: ar_int_overflow,
    typed_error: ar_typed_error,
    obj_rc_slow: ar_obj_rc_slow,
    alloc_list: ar_alloc_list,
    copy_for_store: ar_copy_for_store,
    copy_num_list: status::copy_num_list,
    str_concat_into: ar_str_concat_into,
    str_char_into: status::str_char_into,
    int_of_text: status::int_of_text,
    key_seeds: ar_key_seeds,
    live_tasks: &crate::interpreter::async_mgr::LIVE_TASKS,
    copy_hooks: &crate::interpreter::value::COPY_HOOKS,
    alloc_instance_desc: construct::ar_alloc_instance_desc,
    end_handling: ar_end_handling,
    raise_at: ar_raise_at,
    catch_pending: ar_catch_pending,
    handled_is: ar_handled_is,
    handled_addr: ar_handled_addr,
    reraise: ar_reraise,
    restricted_members: &crate::interpreter::value::RESTRICTED_MEMBERS,
    drop_tagged: ar_drop_tagged,
    str_lit_into: ar_str_lit_into,
    tagged_of: status::tagged_of,
    text_alloc: ar_text_alloc,
    obj_malloc: OBJ_ALLOC_FNS.0,
    obj_free: OBJ_ALLOC_FNS.1,
    list_desc: calls::ar_list_desc,
    copy_let_self: calls::ar_copy_let_self,
    list_push_text: calls::ar_list_push_text,
    list_len: calls::ar_list_len,
    set_add_num_at: calls::ar_set_add_num_at,
    set_add_text_at: calls::ar_set_add_text_at,
    alloc_coll: calls::ar_alloc_coll,
    dict_put_at: status::dict_put_at,
    coll_find_at: calls::ar_coll_find_at,
    set_add_at: status::set_add_at,
    coll_len_at: status::coll_len_at,
    push_frame: exceptions::ar_push_frame,
};

/// 実行時の表のエントリ 27・28（生成コードが直接呼ぶボックスの確保と解放・object_memory_plan.md D-25）。mimalloc を使わないビルドは空（表の経路）。
#[cfg(feature = "fast_alloc")]
const OBJ_ALLOC_FNS: (Option<crate::alloc::ObjMalloc>, Option<crate::alloc::ObjFree>) = crate::alloc::OBJ_ALLOC_FNS;
#[cfg(not(feature = "fast_alloc"))]
const OBJ_ALLOC_FNS: (Option<unsafe extern "C" fn(usize) -> *mut std::ffi::c_void>, Option<unsafe extern "C" fn(*mut std::ffi::c_void)>) =
    (None, None);

#[cfg(test)]
mod tests;
