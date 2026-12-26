// callbacks/status.rs — 利用者のコードを呼びうる（エラーを積みうる）コールバックの、表に載せる入口（object_memory_plan.md 4-3 の ⅰ）。
//
// 本体（`ar_*`）はエラーをスレッドの状態（`NativeCallState::error`）に積む。ここの入口は本体を呼び、エラーが積まれていれば**戻り値でも**
// 失敗を伝える（CPython の C API の関数と同じ約束）。生成コードは戻り値だけを見て、失敗ならすぐ抜ける（`GenCtx::check_cb_error`）。
//
// | 種類 | 失敗のときの戻り値 | それが失敗と決まるか |
// |---|---|---|
// | `unit`（値を返さない本体） | -1（成功は 0） | 決まる |
// | `flag`（0 / 1 を返す本体） | -1 | 決まる |
// | `handle`（ハンドル・長さ） | -2（`TL_EXCEPTION`） | 決まる（ハンドルと長さは負にならない・要素の終わりは -1） |
// | `iter`（イテレータを始める本体） | 0（`TL_NONE`） | 決まる（イテレータのハンドルは -2 以下） |
// | `num`（int をそのまま返す本体） | -2 | 正しい値の -2 もあるので、生成コードが `exc_pending` で確かめる |
// | `float`（float をそのまま返す本体） | -1.0 | 同上 |
// | `addr`（ポインタを返す本体） | null | 同上 |
//
// ⚠ 戻り値を本体の中で決めない: 本体のエラーの経路は数が多く、1 つでも戻り値を忘れると、生成コードがエラーの後を走る。
// ⚠ 本体を足したら、ここに入口も足して表にはこちらを載せる。約束の種類は生成コードの `cb_fail` と合わせる（`status_kinds_agree_with_codegen`）。

use super::*;

/// 値を返さない本体と、0 / 1 を返す本体の失敗の戻り値。
const FAILED: i32 = -1;
/// `float` をそのまま返す本体の失敗の戻り値（正しい値のこともある）。
const FAILED_FLOAT: f64 = -1.0;

/// このスレッドにエラーが積まれているか。状態を作っていなければ積まれていない（状態は [`with_state`] が初めて使うときに作る）。
///
/// 例: `ar_set_item(..); if error_is_pending() { return FAILED; }`
#[inline(always)]
fn error_is_pending() -> bool {
    let p = STATE_PTR.with(|c| c.get());
    // SAFETY: `STATE` はスレッドが終わるまで動かず、消えるときは `Drop` がポインタを空にする。フラグは不可分に読む
    !p.is_null() && unsafe { (*(*p).as_ptr()).error.flag.load(std::sync::atomic::Ordering::Relaxed) != 0 }
}

/// 種類ごとの入口を作る。`種類 名前 = 本体(引数: 型, ..);` の列を受け取り、同じ引数の `extern "C-unwind" fn 名前` を作る（種類はモジュールの doc の表）。
macro_rules! status_entries {
    ($($kind:ident $name:ident = $body:ident($($arg:ident: $ty:ty),* $(,)?);)*) => {
        $(status_entries!(@$kind $name $body ($($arg: $ty),*));)*
        /// 入口の名前と失敗の伝え方（生成コードの表と照らす試験に使う）。
        #[cfg(test)]
        pub(crate) const STATUS_KINDS: &[(&str, &str)] = &[$((stringify!($name), stringify!($kind))),*];
    };
    (@unit $name:ident $body:ident ($($arg:ident: $ty:ty),*)) => {
        #[allow(clippy::too_many_arguments)]
        pub(super) extern "C-unwind" fn $name($($arg: $ty),*) -> i32 {
            $body($($arg),*);
            if error_is_pending() { FAILED } else { 0 }
        }
    };
    (@flag $name:ident $body:ident ($($arg:ident: $ty:ty),*)) => {
        status_entries!(@value $name $body ($($arg: $ty),*) i32, FAILED);
    };
    (@handle $name:ident $body:ident ($($arg:ident: $ty:ty),*)) => {
        status_entries!(@value $name $body ($($arg: $ty),*) i64, TL_EXCEPTION);
    };
    (@num $name:ident $body:ident ($($arg:ident: $ty:ty),*)) => {
        status_entries!(@value $name $body ($($arg: $ty),*) i64, TL_EXCEPTION);
    };
    (@iter $name:ident $body:ident ($($arg:ident: $ty:ty),*)) => {
        status_entries!(@value $name $body ($($arg: $ty),*) i64, TL_NONE);
    };
    (@float $name:ident $body:ident ($($arg:ident: $ty:ty),*)) => {
        status_entries!(@value $name $body ($($arg: $ty),*) f64, FAILED_FLOAT);
    };
    (@addr $name:ident $body:ident ($($arg:ident: $ty:ty),*)) => {
        status_entries!(@value $name $body ($($arg: $ty),*) *mut u64, std::ptr::null_mut());
    };
    (@value $name:ident $body:ident ($($arg:ident: $ty:ty),*) $ret:ty, $failed:expr) => {
        #[allow(clippy::too_many_arguments)]
        pub(super) extern "C-unwind" fn $name($($arg: $ty),*) -> $ret {
            let value = $body($($arg),*);
            if error_is_pending() { $failed } else { value }
        }
    };
}

status_entries! {
    handle make_dict = ar_make_dict(keys_ptr: *const i64, vals_ptr: *const i64, n: i32);
    addr globals_block = ar_globals_block(table: *const i64);
    unit store_global = ar_store_global(cell: *mut u64, name_ptr: *const u8, name_len: i32, h: i64, save: i64, fresh: i32);
    unit async_submit = ar_async_submit(row: *const super::tasks::TaskRow, mng: i64, values: *const i64, n: i32);
    unit freeze_global = ar_freeze_global(name_ptr: *const u8, name_len: i32);
    unit check_param = ar_check_param(h: i64, name_ptr: *const u8, name_len: i32);
    unit store_cell = ar_store_cell(slot: *mut u64, h: i64, save: i64, fresh: i32);
    handle make_fn = ar_make_fn(row: *const super::closures::ClosureRow, caps: *const i64, n: i32, existing: i64);
    handle value_form = ar_form(code: i32, aux: i32, text_ptr: *const u8, text_len: i32, args: *const ArArg, n: i32, mut_mask: u32, fresh: u32);
    handle call_form = ar_form(code: i32, aux: i32, text_ptr: *const u8, text_len: i32, args: *const ArArg, n: i32, mut_mask: u32, fresh: u32);
    addr static_create = ar_static_create(file_ptr: *const u8, file_len: i32, line: i32, col: i32, h: i64);
    flag is_truthy = ar_is_truthy(h: i64);
    handle binop = ar_binop(op: i32, a: i64, b: i64);
    handle unop = ar_unop(op: i32, a: i64);
    handle call_fn = ar_call_fn(fn_h: i64, args_ptr: *const i64, n_args: i32);
    handle call_fn_let = ar_call_fn_let(fn_h: i64, args_ptr: *const i64, n_args: i32, mut_mask: u32);
    handle call_fn_checked = ar_call_fn_checked(fn_h: i64, args_ptr: *const i64, n_args: i32, mut_mask: u32, info_ptr: *const u8, info_len: i32);
    handle call_extern = ar_call_extern(row: *const super::extern_calls::ExternFnRow, args: *const i64, n: i32, mut_mask: u32);
    handle subscript = ar_subscript(obj_h: i64, key_h: i64);
    num to_int = ar_to_int(h: i64);
    float to_float = ar_to_float(h: i64);
    handle call_builtin = ar_call_builtin(name_ptr: *const u8, name_len: i32, args_ptr: *const i64, n_args: i32);
    handle get_trait_attr = ar_get_trait_attr(obj_h: i64, trait_ptr: *const u8, trait_len: i32, name_ptr: *const u8, name_len: i32);
    unit assign_trait_attr = ar_assign_trait_attr(obj_h: i64, trait_ptr: *const u8, trait_len: i32, name_ptr: *const u8, name_len: i32, val_h: i64);
    handle bind_value = ar_bind_value(mode: i32, h: i64);
    handle let_from_name = ar_let_from_name(name_ptr: *const u8, name_len: i32, h: i64);
    handle get_attr_ic = ar_get_attr_ic(obj_h: i64, name_ptr: *const u8, name_len: i32, cell: *mut u64);
    float get_float_field_ic = ar_get_float_field_ic(obj_h: i64, name_ptr: *const u8, name_len: i32, cell: *mut u64);
    num get_int_field_ic = ar_get_int_field_ic(obj_h: i64, name_ptr: *const u8, name_len: i32, cell: *mut u64);
    unit assign_attr_ic = ar_assign_attr_ic(obj_h: i64, name_ptr: *const u8, name_len: i32, val_h: i64, cell: *mut u64);
    unit assign_int_field_ic = ar_assign_int_field_ic(obj_h: i64, name_ptr: *const u8, name_len: i32, v: i64, cell: *mut u64);
    unit assign_float_field_ic = ar_assign_float_field_ic(obj_h: i64, name_ptr: *const u8, name_len: i32, v: f64, cell: *mut u64);
    handle construct = ar_construct(name_ptr: *const u8, name_len: i32, args_ptr: *const i64, n_args: i32, mut_mask: u32);
    handle len = ar_len(h: i64);
    handle construct_ic = ar_construct_ic(cell: *mut u64, name_ptr: *const u8, name_len: i32, args_ptr: *const i64, n_args: i32, mut_mask: u32);
    handle call_method_ic = ar_call_method_ic(cell: *mut u64, obj_h: i64, name_ptr: *const u8, name_len: i32, args_ptr: *const i64, n_args: i32, mut_mask: u32, info_ptr: *const u8, info_len: i32);
    unit assign_path_ic = ar_assign_path_ic(root_h: i64, steps: *const i64, n_steps: i32, kind: i32, value: i64);
    handle copy_fresh = ar_copy_fresh(h: i64, is_self: i32);
    handle borrow_or_copy = ar_borrow_or_copy(h: i64, is_self: i32, name_ptr: *const u8, name_len: i32, cell: *mut u64);
    num expect_ret = ar_expect_ret(h: i64, kind: i32, name_ptr: *const u8, name_len: i32);
    handle iter_next_at = ar_iter_next_at(iter_h: i64, save: i64);
    iter iter_begin = ar_iter_begin(obj_h: i64, out: *mut i64);
    num expect_num = ar_expect_num(h: i64, kind: i32);
    num subscript_num = ar_subscript_num(obj_h: i64, key: i64, key_kind: i32, kind: i32);
    iter iter_begin_num = ar_iter_begin_num(obj_h: i64, kind: i32, out: *mut i64);
    flag cond_binop = ar_cond_binop(op: i32, a: i64, b: i64);
    flag is_type_ic = ar_is_type_ic(cell: *mut u64, obj_h: i64, name_ptr: *const u8, name_len: i32);
    handle call_fast_builtin = ar_call_fast_builtin(code: i32, args_ptr: *const i64, n_args: i32);
    num num_of = ar_num_of(h: i64, code: i32);
    handle get_global_ic = ar_get_global_ic(cell: *mut u64, name_ptr: *const u8, name_len: i32);
    num get_global_num = ar_get_global_num(cell: *mut u64, name_ptr: *const u8, name_len: i32, kind: i32);
    handle call_method_fast = ar_call_method_fast(code: i32, obj_h: i64, args_ptr: *const i64, n_args: i32, mut_mask: u32);
    unit list_push = ar_list_push(list_h: i64, item_h: i64, fresh: i32);
    unit list_push_num = ar_list_push_num(list_h: i64, bits: i64, kind: i32);
    handle str_concat = ar_str_concat(first: i64, parts: *const ArTextPart, n: i32);
    num subscript_lit_num = ar_subscript_lit_num(obj_h: i64, ptr: *const u8, len: i32, kind: i32);
    handle subscript_key = ar_subscript_key(obj_h: i64, key_kind: i32, a: i64, b: i64);
    flag contains_key = ar_contains_key(obj_h: i64, key_kind: i32, a: i64, b: i64);
    handle enum_member_ic = ar_enum_member_ic(cell: *mut u64, enum_ptr: *const u8, enum_len: i32, name_ptr: *const u8, name_len: i32);
    flag eq_enum_member = ar_eq_enum_member(value_h: i64, cell: *mut u64, enum_ptr: *const u8, enum_len: i32, name_ptr: *const u8, name_len: i32);
    handle construct_args = ar_construct_args(cell: *mut u64, name_ptr: *const u8, name_len: i32, args: *const ArArg, n_args: i32, mut_mask: u32, fresh: u32);
    unit assign_attr_fresh = ar_assign_attr_fresh(obj_h: i64, name_ptr: *const u8, name_len: i32, val_h: i64, cell: *mut u64);
    unit set_item = ar_set_item(obj_h: i64, key_kind: i32, a: i64, b: i64, val_kind: i32, v: i64);
    flag unpack = ar_unpack(h: i64, spec: *const u8, n: i32, names: *const u8, names_len: i32, out: *mut i64);
    iter iter_begin_items = ar_iter_begin_items(obj_h: i64, key_kind: i32, val_kind: i32, out: *mut i64);
    handle subscript_slice = ar_subscript_slice(obj_h: i64, kinds: i32, b: i64, e: i64, s: i64);
    unit set_slice = ar_set_slice(obj_h: i64, kinds: i32, b: i64, e: i64, s: i64, v: i64);
    handle make_seq = ar_make_seq(kind: i32, args: *const ArArg, n: i32, fresh: u32);
    handle call_method_fast_lit = ar_call_method_fast_lit(code: i32, obj_h: i64, args_ptr: *const i64, n_args: i32, mut_mask: u32, lit_mask: u32);
    handle check_py_attr = ar_check_py_attr(h: i64, info_ptr: *const u8, info_len: i32);
    iter iter_begin_pinned = ar_iter_begin_pinned(obj_h: i64, out: *mut i64, desc: *const crate::interpreter::value::DirectClassDesc, cell: *mut u64);
    handle make_seq_of = ar_make_seq_of(kind: i32, args: *const ArArg, n: i32, fresh: u32, elem: i32);
    handle construct_args_built = ar_construct_args_built(cell: *mut u64, name_ptr: *const u8, name_len: i32, args: *const ArArg, n_args: i32, mut_mask: u32, fresh: u32, built: u32);
    flag init_slots = ar_init_slots(h: i64, args: *const ArArg, n_args: i32, mut_mask: u32, fresh: u32, built: u32, skip: u32);
    unit list_push_num_at = ar_list_push_num_at(slot: *const u8, list_h: i64, bits: i64, kind: i32);
    unit list_push_at = ar_list_push_at(slot: *const u8, list_h: i64, item_h: i64, fresh: i32);
    iter iter_begin_num_at = ar_iter_begin_num_at(slot: *const u8, obj_h: i64, kind: i32, out: *mut i64);
    handle str_concat_at = ar_str_concat(first: i64, parts: *const ArTextPart, n: i32);
    iter iter_begin_pinned_at = ar_iter_begin_pinned_at(slot: *const u8, obj_h: i64, out: *mut i64, desc: *const crate::interpreter::value::DirectClassDesc, cell: *mut u64);
    iter iter_begin_at = ar_iter_begin_at(slot: *const u8, obj_h: i64, out: *mut i64);
    flag init_slots_at = ar_init_slots_at(p: *mut u64, args: *const ArArg, n_args: i32, mut_mask: u32, fresh: u32, built: u32, skip: u32);
    unit list_push_owned = ar_list_push_owned(slot: *const u8, list_h: i64, p: *mut u64);
    unit str_concat_into_h = ar_str_concat_into(slot: *mut u8, parts: *const ArTextPart, n: i32);
    unit str_borrow = ar_str_borrow(slot: *mut u8, h: i64);
    handle make_dict_of = ar_make_dict_of(keys_ptr: *const i64, vals_ptr: *const i64, n: i32, elem: i32);
    unit str_char_into_h = ar_str_char_into_h(dst: *mut u8, h: i64, i: i64);
    handle str_char_at = ar_str_char_at(src: *const u8, i: i64);
    unit set_add_num = ar_set_add_num(set_h: i64, n: i64);
    unit push_text = ar_push_text(obj_h: i64, slot: *mut u8, kind: i32);
    handle reassign_value = ar_reassign_value(new_h: i64, old_h: i64);
    addr copy_num_list = ar_copy_num_list(p: *mut u64);
    unit str_char_into = ar_str_char_into(dst: *mut u8, src: *const u8, i: i64);
    num int_of_text = ar_int_of_text(ptr: *const u8, len: i64);
    flag tagged_of = ar_tagged_of(out: *mut u64, kind: i32, parts: *const ArArg, n: i32, elem: i32);
    unit dict_put_at = ar_dict_put_at(slot: *const u8, key_kind: i32, a: i64, n: i64, val_kind: i32, bits: i64);
    unit set_add_at = ar_set_add_at(slot: *const u8, key_kind: i32, a: i64, n: i64);
    handle coll_len_at = ar_coll_len_at(slot: *const u8, set: i32);
}
