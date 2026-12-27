// native_api/callbacks.rs — ネイティブ DLL へ渡す C ABI コールバック(`extern "C-unwind" fn ar_*`)群と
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
mod globals;
pub(crate) mod closures;
pub(crate) mod tasks;
pub(crate) mod extern_calls;
mod forms;
mod module_init;
pub(crate) mod relay;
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
use self::globals::*;
use self::closures::*;
use self::tasks::*;
use self::extern_calls::*;
use self::forms::*;
// 数を数のまま受け取る入口へ渡す値の規則（`call_native_method_at`・object_memory_plan.md 3-24 の ⅳ）
pub(super) use self::convert::{native_float_of, native_int_of};
// 機械語の `gen` を進める側（`gen_frames.rs`）
pub(super) use self::closures::push_gen_captures;
pub(super) use self::construct::take_handle;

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

pub(super) fn set_native_error(msg: String) {
    with_state(|s| s.borrow_mut().error.set(msg));
}

// ── Static callbacks instance ─────────────────────────────────────────────────

pub(crate) static CALLBACKS: ArCallbacks = ArCallbacks {
    make_int: ar_make_int,
    make_float: ar_make_float,
    make_str: ar_make_str,
    make_list: ar_make_list,
    make_tuple: ar_make_tuple,
    make_dict: status::make_dict,
    is_truthy: status::is_truthy,
    binop: status::binop,
    unop: status::unop,
    call_fn: status::call_fn,
    subscript: status::subscript,
    arena_save: ar_arena_save,
    arena_compact: ar_arena_compact,
    compact_many: ar_compact_many,
    to_int: status::to_int,
    to_float: status::to_float,
    list_append: ar_list_append,
    make_cell: ar_make_cell,
    get_cell: ar_get_cell,
    set_cell: ar_set_cell,
    flat_data_ptr: ar_flat_data_ptr,
    flat_len: ar_flat_len,
    call_builtin: status::call_builtin,
    get_trait_attr: status::get_trait_attr,
    assign_trait_attr: status::assign_trait_attr,
    bind_value: status::bind_value,
    let_from_name: status::let_from_name,
    get_attr_ic: status::get_attr_ic,
    get_float_field_ic: status::get_float_field_ic,
    get_int_field_ic: status::get_int_field_ic,
    assign_attr_ic: status::assign_attr_ic,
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
    new_instance: ar_new_instance,
    iter_next_at: status::iter_next_at,
    num_field_ptr: ar_num_field_ptr,
    attr_blocks: ar_attr_blocks,
    iter_begin: status::iter_begin,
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
    obj_to_handle: ar_obj_to_handle,
    handle_obj: ar_handle_obj,
    alloc_instance: ar_alloc_instance,
    init_slots_at: status::init_slots_at,
    obj_give_handle: ar_obj_give_handle,
    list_push_owned: status::list_push_owned,
    str_concat_into_h: status::str_concat_into_h,
    str_slot_handle: ar_str_slot_handle,
    str_borrow: status::str_borrow,
    str_slot_give: ar_str_slot_give,
    make_dict_of: status::make_dict_of,
    str_char_into_h: status::str_char_into_h,
    str_char_at: status::str_char_at,
    raise_value: ar_raise_value,
    catch_exception: ar_catch_exception,
    exc_match: ar_exc_match,
    set_add_num: status::set_add_num,
    push_text: status::push_text,
    reassign_value: status::reassign_value,
    tagged_handle: blocks::ar_tagged_handle,
    handle_tagged: blocks::ar_handle_tagged,
    call_fn_let: status::call_fn_let,
    globals_block: status::globals_block,
    store_global: status::store_global,
    freeze_global: status::freeze_global,
    module_stmt: module_init::ar_module_stmt,
    call_fn_checked: status::call_fn_checked,
    cell_new: ar_cell_new,
    store_cell: status::store_cell,
    cell_handle: ar_cell_handle,
    static_cell: ar_static_cell,
    static_create: status::static_create,
    make_fn: status::make_fn,
    link_fns: ar_link_fns,
    value_form: status::value_form,
    call_form: status::call_form,
    async_submit: status::async_submit,
    extern_typed: ar_extern_typed,
    call_extern: status::call_extern,
    check_param: status::check_param,
    drop_slot: ar_drop_slot,
    call_method_fast_lit: status::call_method_fast_lit,
    check_py_attr: status::check_py_attr,
    iter_begin_pinned: status::iter_begin_pinned,
};

/// 実行時の表（`ArRuntime`・object_memory_plan.md D-18・3-18）。
pub(crate) static RUNTIME: ArRuntime = ArRuntime {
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
    live_tasks: &crate::live_tasks::LIVE_TASKS,
    copy_hooks: &crate::interpreter::value::COPY_HOOKS,
    alloc_instance_desc: construct::ar_alloc_instance_desc,
    end_handling: ar_end_handling,
    raise_at: ar_raise_at,
    catch_pending: ar_catch_pending,
    handled_is: ar_handled_is,
    handled_addr: ar_handled_addr,
    reraise: ar_reraise,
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
    cell_drop: ar_cell_drop,
    cbrt: ar_cbrt,
};

/// 実行時の表の `obj_malloc`・`obj_free`（生成コードが直接呼ぶボックスの確保と解放・object_memory_plan.md D-25）。mimalloc を使わないビルドは空（表の経路）。
#[cfg(feature = "fast_alloc")]
const OBJ_ALLOC_FNS: (Option<crate::alloc::ObjMalloc>, Option<crate::alloc::ObjFree>) = crate::alloc::OBJ_ALLOC_FNS;
#[cfg(not(feature = "fast_alloc"))]
const OBJ_ALLOC_FNS: (Option<unsafe extern "C" fn(usize) -> *mut std::ffi::c_void>, Option<unsafe extern "C" fn(*mut std::ffi::c_void)>) =
    (None, None);

#[cfg(test)]
mod tests;
