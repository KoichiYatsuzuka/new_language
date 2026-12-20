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
    make_dict: ar_make_dict,
    make_none: ar_make_none,
    is_truthy: ar_is_truthy,
    binop: ar_binop,
    unop: ar_unop,
    call_fn: ar_call_fn,
    get_attr: ar_get_attr,
    set_attr: ar_set_attr,
    subscript: ar_subscript,
    get_global: ar_get_global,
    iter_from: ar_iter_from,
    iter_next: ar_iter_next,
    is_type: ar_is_type,
    arena_save: ar_arena_save,
    arena_compact: ar_arena_compact,
    compact_many: ar_compact_many,
    to_int: ar_to_int,
    to_float: ar_to_float,
    deep_copy: ar_deep_copy,
    to_cstr: ar_to_cstr,
    write_handle: ar_write_handle,
    list_append: ar_list_append,
    raise_exc: ar_raise_exc,
    make_cell: ar_make_cell,
    get_cell: ar_get_cell,
    set_cell: ar_set_cell,
    call_method: ar_call_method,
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
    call_builtin: ar_call_builtin,
    assign_attr: ar_assign_attr,
    get_trait_attr: ar_get_trait_attr,
    assign_trait_attr: ar_assign_trait_attr,
    copy_arg: ar_copy_arg,
    call_method_m: ar_call_method_m,
    bind_value: ar_bind_value,
    let_from_name: ar_let_from_name,
    get_attr_ic: ar_get_attr_ic,
    get_float_field_ic: ar_get_float_field_ic,
    get_int_field_ic: ar_get_int_field_ic,
    assign_attr_ic: ar_assign_attr_ic,
    enter_method_ctx: ar_enter_method_ctx,
    leave_method_ctx: ar_leave_method_ctx,
    method_guard: ar_method_guard,
    assign_int_field_ic: ar_assign_int_field_ic,
    assign_float_field_ic: ar_assign_float_field_ic,
    construct: ar_construct,
    len: ar_len,
    str_of_int: ar_str_of_int,
    construct_ic: ar_construct_ic,
    iter_drop: ar_iter_drop,
    make_str_ic: ar_make_str_ic,
    call_method_ic: ar_call_method_ic,
    assign_path_ic: ar_assign_path_ic,
    set_fresh: ar_set_fresh,
    copy_fresh: ar_copy_fresh,
    borrow_or_copy: ar_borrow_or_copy,
    inst_block: ar_inst_block,
    attr_block: ar_attr_block,
    expect_ret: ar_expect_ret,
    _moved_81: 0,
    _moved_82: 0,
    new_instance: ar_new_instance,
    iter_next_at: ar_iter_next_at,
    num_field_ptr: ar_num_field_ptr,
    attr_blocks: ar_attr_blocks,
    iter_begin: ar_iter_begin,
    _moved_88: 0,
    _moved_89: 0,
    expect_num: ar_expect_num,
    subscript_num: ar_subscript_num,
    iter_begin_num: ar_iter_begin_num,
    cond_binop: ar_cond_binop,
    is_type_ic: ar_is_type_ic,
    call_fast_builtin: ar_call_fast_builtin,
    num_of: ar_num_of,
    str_of_float: ar_str_of_float,
    get_global_ic: ar_get_global_ic,
    get_global_num: ar_get_global_num,
    call_method_fast: ar_call_method_fast,
    list_push: ar_list_push,
    list_push_num: ar_list_push_num,
    str_concat: ar_str_concat,
    fn_typed_ptr: ar_fn_typed_ptr,
    _moved_105: 0,
    subscript_lit_num: ar_subscript_lit_num,
    subscript_key: ar_subscript_key,
    contains_key: ar_contains_key,
    enum_member_ic: ar_enum_member_ic,
    eq_enum_member: ar_eq_enum_member,
    num_field_read_ptr: ar_num_field_read_ptr,
    construct_args: ar_construct_args,
    assign_attr_fresh: ar_assign_attr_fresh,
    set_item: ar_set_item,
    elem_num_ptr: ar_elem_num_ptr,
    unpack: ar_unpack,
    iter_begin_items: ar_iter_begin_items,
    subscript_slice: ar_subscript_slice,
    set_slice: ar_set_slice,
    make_seq: ar_make_seq,
    make_seq_of: ar_make_seq_of,
    construct_args_built: ar_construct_args_built,
    init_slots: ar_init_slots,
    list_push_num_at: ar_list_push_num_at,
    list_push_at: ar_list_push_at,
    iter_begin_num_at: ar_iter_begin_num_at,
    str_concat_at: ar_str_concat,
    iter_begin_pinned_at: ar_iter_begin_pinned_at,
    iter_begin_at: ar_iter_begin_at,
    _moved_140: 0,
    obj_to_handle: ar_obj_to_handle,
    handle_obj: ar_handle_obj,
    alloc_instance: ar_alloc_instance,
    init_slots_at: ar_init_slots_at,
    obj_give_handle: ar_obj_give_handle,
    list_push_owned: ar_list_push_owned,
    _moved_147: 0,
    _moved_148: 0,
    _moved_149: 0,
    str_concat_into_h: ar_str_concat_into,
    str_slot_handle: ar_str_slot_handle,
    _moved_152: 0,
    str_borrow: ar_str_borrow,
    str_slot_give: ar_str_slot_give,
    _moved_155: 0,
    make_dict_of: ar_make_dict_of,
    _moved_157: 0,
    str_char_into_h: ar_str_char_into_h,
    str_char_at: ar_str_char_at,
    _moved_160: 0,
    raise_value: ar_raise_value,
    catch_exception: ar_catch_exception,
    exc_match: ar_exc_match,
    exc_is: ar_exc_is,
    set_add_num: calls::ar_set_add_num,
    push_text: values::ar_push_text,
    reassign_value: ar_reassign_value,
    tagged_handle: blocks::ar_tagged_handle,
    handle_tagged: blocks::ar_handle_tagged,
    end_handling: ar_end_handling,
    _moved_125: 0,
    call_method_fast_lit: ar_call_method_fast_lit,
    check_py_attr: ar_check_py_attr,
    _moved_128: 0,
    restricted_members: &crate::interpreter::value::RESTRICTED_MEMBERS,
    iter_begin_pinned: ar_iter_begin_pinned,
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
    copy_num_list: ar_copy_num_list,
    str_concat_into: ar_str_concat_into,
    str_char_into: ar_str_char_into,
    int_of_text: ar_int_of_text,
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
    tagged_of: ar_tagged_of,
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
    dict_put_at: calls::ar_dict_put_at,
    coll_find_at: calls::ar_coll_find_at,
    set_add_at: calls::ar_set_add_at,
    coll_len_at: calls::ar_coll_len_at,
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
