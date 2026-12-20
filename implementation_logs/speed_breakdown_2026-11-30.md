# 1 操作ごとの時間の内訳（2026-11-30）

`scripts/prof_stacks.ps1 -Ops`（speed_plan.md 1-4・取り方は 1-3 と同じ）。0.12.0（`22cf4409`・コードは `8120b9ba` と同じ）の行の表だけのデバッグ情報つきの exe・
1 操作あたり 約 4 秒ぶん（`-OpSec` の既定）。数字は割合（時間ではない）。対象は [speed_vs_python_2026-11-30.md](speed_vs_python_2026-11-30.md) で
Python より遅かった操作（コンパイル済み 13・VM 68・VM の区間 6）。`raise_catch`（D-10）・起動（D-12）・`call_let_self_body_trail0` / `trail16`（ドライバに無い）は取っていない。
前回は [speed_breakdown_2026-11-25.md](speed_breakdown_2026-11-25.md)（0.11.0）。「確保」は確保・解放の関数の自己時間の割合。

- 名前は短くした（型引数を落とし、最後の 1〜2 段だけ）。`drop<Value>` は `Value` を捨てる関数、`to_vec` / `from_iter` / `Vec::extend_trusted` は `Vec` の組み立て、
  `Rc::drop_slow` は `Rc` の中身の解放、`text::*` / `item_fast::*` は組み込みの値の操作の本体。
- ⚠ `run_normal` は VM のディスパッチループで、展開された `exec_op` のアーム（軽い命令の本体・段の出入り）を全部含む。`run_normal` 100% の操作
  （`try_noraise`・`field_read`・`if_expr`）は、命令の振り分けとアームの中の仕事だけでできている。

## コンパイル済み（Python より遅い操作）

コールバックは包括時間（生成コードが呼んだもの）、自己時間は葉の関数。

| 操作 | 呼んだコールバック | 自己時間の大きいもの | 確保 | 標本 |
|---|---|---|---:|---:|
| str_replace | `ar_call_method_fast` 60%・`ar_make_str_ic` 21%・`ar_compact_many` 19% | `ar_make_str_ic` 21%・`drop<Value>` 16%・`next_match` 11%・`ar_call_method_fast` 10%・`text::replace` 8%・`ar_compact_many` 8%・`clone_value_at` 7%・`NativeCallState::clone_value` 3% | 7% | 2347 |
| set_add | `ar_call_method_fast` 86%・`ar_compact_many` 7%・`ar_make_int` 5% | `ar_call_method_fast` 34%・`drop<Value>` 18%・`NativeCallState::clone_value` 11%・`ar_compact_many` 7%・`Value::clone_other` 5%・`item_fast::any_equal` 5%・`push_handle` 5%・`clone_value_at` 5% | 0% | 2460 |
| str_split | `ar_call_method_fast` 63%・`ar_compact_many` 24%・`ar_make_str_ic` 8%・`ar_bind_value` 4% | `ar_call_method_fast` 11%・`drop<Value>` 9%・`next_match` 9%・`ar_make_str_ic` 8%・`mi_free` 8%・`from_iter` 6%・`Rc::copy_from_slice` 6%・`mi_malloc` 6% | 39% | 2369 |
| str_index | `ar_subscript_key` 83%・`ar_compact_many` 16% | `subscript_with` 56%・`item_fast::char_at` 13%・`ar_compact_many` 9%・`push_handle` 8%・`drop<Value>` 6%・`ar_subscript_key` 6% | 0% | 2333 |
| str_upper | `ar_call_method_fast` 82%・`ar_compact_many` 16% | `ar_call_method_fast` 35%・`drop<Value>` 12%・`NativeCallState::clone_value` 10%・`ar_compact_many` 10%・`text::upper` 8%・`push_handle` 6%・`Interpreter::method_fast` 3% | 11% | 2612 |
| str_join | `ar_call_method_fast` 60%・`ar_compact_many` 21%・`ar_make_str_ic` 18% | `ar_make_str_ic` 18%・`ar_call_method_fast` 14%・`drop<Value>` 13%・`text::join` 12%・`ar_compact_many` 10%・`push_handle` 4%・`NativeCallState::clone_value` 4%・`str_method_fast` 3% | 10% | 2380 |
| dict_count_loop | `ar_call_method_fast` 54%・`ar_elem_num_ptr` 19%・`ar_arena_compact` 7%・`ar_iter_begin` 6%・`ar_compact_many` 4% | `ar_call_method_fast` 15%・`drop<Value>` 14%・`DictData::find_simple` 10%・`clone_value_at` 8%・`push_handle` 6%・`ar_elem_num_ptr` 6%・`ar_arena_compact` 5%・`dict_get_fast` 5% | 4% | 2216 |
| str_in | `ar_contains_key` 99% | `memcmp` 42%・`is_contained_in` 27%・`ar_contains_key` 16%・`item_fast::contains_fast` 7%・`memcmp` 6% | 0% | 2038 |
| str_accumulate_loop | `ar_compact_many` 52%・`ar_str_concat` 46% | `ar_str_concat` 22%・`ar_compact_many` 19%・`from_iter` 10%・`mi_malloc` 9%・`drop<Value>` 7%・`_NLG_Return2` 7%・`NativeCallState::clone_value` 6%・`Rc::copy_from_slice` 4% | 33% | 1949 |
| list_slice | `ar_subscript_slice` 57%・`ar_compact_many` 33%・`ar_bind_value` 9% | `ar_subscript_slice` 19%・`to_vec` 13%・`drop<Value>` 11%・`item_fast::slice_fast` 10%・`ar_compact_many` 9%・`Rc::drop_slow` 9%・`mi_malloc` 6%・`ar_bind_value` 4% | 34% | 2326 |
| list_sort16 | `ar_call_builtin` 76%・`ar_compact_many` 20%・`ar_bind_value` 4% | `smallsort::insertion_sort_shift_left` 28%・`drop<Value>` 12%・`Interpreter::py_sorted` 11%・`clone` 10%・`Interpreter::eval_builtin_evaled` 4%・`Rc::drop_slow` 4%・`mi_malloc` 3% | 52% | 1976 |
| list_literal | `ar_compact_many` 61%・`ar_make_seq` 38% | `ar_make_seq` 30%・`drop<Value>` 20%・`Rc::drop_slow` 14%・`ar_compact_many` 11%・`mi_free_block_local` 8%・`mi_free` 8%・`mi_malloc` 5% | 38% | 2167 |
| list_append_pop | `ar_call_method_fast` 54%・`ar_list_push_num` 25%・`ar_compact_many` 19% | `ar_list_push_num` 25%・`ar_call_method_fast` 19%・`ar_compact_many` 16%・`push_handle` 14%・`drop<Value>` 12%・`Interpreter::method_fast` 8%・`NativeCallState::clone_value` 4% | 0% | 2829 |

## VM（Python より遅い操作）

| 操作 | 自己時間の大きいもの | 確保 | 標本 |
|---|---|---:|---:|
| enumerate_loop | `run_normal` 36%・`Interpreter::gen_next` 7%・`Interpreter::resume_producer` 6%・`drop<Value>` 5%・`mi_malloc` 5%・`resume_frame` 3%・`to_vec` 3% | 21% | 2658 |
| tuple_unpack | `let_tuple` 30%・`run_normal` 30%・`Interpreter::let_tuple_values_with` 15%・`mi_malloc` 8%・`mi_free_block_local` 4%・`Interpreter::apply_freeze_to_value` 3% | 16% | 3113 |
| try_noraise | `run_normal` 100% | 0% | 5678 |
| dict_in | `run_normal` 60%・`Interpreter::apply_binop_dyn` 9%・`DictData::find_simple` 9%・`item_fast::contains_fast` 6%・`drop<Value>` 5%・`apply_bin_fast` 4%・`memcmp` 4% | 0% | 3576 |
| arg_mut_let_param | `run_normal` 48%・`Interpreter::vm_enter_global_fn` 19%・`Interpreter::bind_call_arg` 9%・`SipHash` 6%・`AstAnnotations::disjoint_args` 5%・`Interpreter::direct_chunk` 5%・`write` 3% | 0% | 2837 |
| field_write | `set_attr_local_op` 38%・`InstanceData::store_field` 25%・`run_normal` 23%・`drop<Value>` 9%・`Interpreter::store_field_checked` 5% | 0% | 2365 |
| dict_items_loop | `run_normal` 27%・`drop<Value>` 8%・`to_vec` 6%・`mi_malloc` 5%・`clone` 5%・`Interpreter::pair_tuple` 5%・`unpack_tuple` 5%・`Interpreter::gen_next` 4% | 35% | 2642 |
| set_in | `run_normal` 43%・`Interpreter::apply_binop_dyn` 18%・`drop<Value>` 13%・`item_fast::any_equal` 9%・`item_fast::contains_fast` 8%・`apply_bin_fast` 8% | 0% | 4015 |
| call_kwarg | `run_normal` 40%・`Interpreter::vm_enter_fn_shaped` 25%・`Interpreter::shape_order` 7%・`Interpreter::apply_shape` 6%・`call_kw_frames` 5%・`Iterator::try_fold` 3% | 3% | 3142 |
| is_type | `run_normal` 50%・`SipHash` 10%・`Interpreter::value_is_type` 10%・`write` 8%・`primitive_ann_matches` 7%・`Interpreter::names_another_class` 5%・`memcmp` 4%・`ClassValue::is_a` 3% | 0% | 2506 |
| list_get | `run_normal` 52%・`item_fast::item_fast` 31%・`subscript_local_op` 17% | 0% | 2363 |
| enum_eq | `run_normal` 49%・`Interpreter::apply_binop_dyn` 12%・`item_fast::class_member_fast` 12%・`drop<Value>` 8%・`item_fast::enum_eq_fast` 8%・`apply_bin_fast` 4%・`ClassValue::hooks` 3% | 0% | 3305 |
| nested_write | `set_attr_op` 39%・`run_normal` 35%・`InstanceData::store_field` 12%・`Interpreter::store_field_checked` 8%・`drop<Value>` 7% | 0% | 2493 |
| call_let_self_vec3 | `run_normal` 54%・`Interpreter::vm_enter_method` 22%・`Interpreter::direct_method_with` 11%・`call_method_op` 9%・`drop<Value>` 5% | 0% | 2806 |
| call_mut_self_vec3 | `run_normal` 55%・`Interpreter::vm_enter_method` 20%・`Interpreter::direct_method_with` 12%・`call_method_op` 9%・`drop<Value>` 4% | 0% | 2634 |
| str_eq | `run_normal` 32%・`Interpreter::apply_binop_dyn` 17%・`Interpreter::apply_binop` 16%・`Interpreter::values_eq_expr` 9%・`drop<Value>` 8%・`Interpreter::values_eq_at` 8%・`apply_bin_fast` 4%・`memcmp` 4% | 0% | 3693 |
| call_let_self_body_trail256 | `run_normal` 50%・`Interpreter::vm_enter_method` 22%・`Interpreter::direct_method_with` 12%・`call_method_op` 9%・`drop<Value>` 6% | 0% | 2680 |
| call_mut_self_body_trail256 | `run_normal` 54%・`Interpreter::vm_enter_method` 21%・`Interpreter::direct_method_with` 12%・`call_method_op` 8%・`drop<Value>` 5% | 0% | 2463 |
| make_closure_loop | `run_normal` 20%・`Interpreter::vm_enter_fn` 10%・`Interpreter::bind_captures` 7%・`make_fn` 6%・`mi_malloc` 5%・`Interpreter::make_nested_fn_value` 5%・`mi_free` 4%・`next` 4% | 43% | 2769 |
| str_in | `run_normal` 49%・`memcmp` 14%・`is_contained_in` 13%・`Interpreter::apply_binop_dyn` 12%・`item_fast::contains_fast` 4%・`apply_bin_fast` 4% | 0% | 3305 |
| let_path_recv | `run_normal` 55%・`Interpreter::vm_enter_method` 22%・`Interpreter::direct_method_with` 15%・`drop<Value>` 5%・`call_method_op` 4% | 0% | 2688 |
| operator_add | `run_normal` 19%・`Interpreter::apply_binop_dyn` 7%・`Interpreter::exec_fn_bound` 6%・`Interpreter::instantiate_evaled` 6%・`Interpreter::exec_fn_evaled_recv` 6%・`Interpreter::call_instance_method_evaled` 4%・`drop<Value>` 4%・`Vec::extend_trusted` 4% | 16% | 2554 |
| let_for_var_loop | `run_normal` 47%・`Interpreter::gen_next` 12%・`Interpreter::vm_enter_method` 12%・`call_method_op` 9%・`drop<Value>` 6%・`clone` 6%・`Interpreter::direct_method_with` 5% | 8% | 2601 |
| list_literal | `run_normal` 44%・`Interpreter::contains_python_object` 20%・`Interpreter::is_unshared` 8%・`Interpreter::bind_copy_held` 7%・`mi_free_block_local` 6%・`mi_malloc` 4% | 16% | 3426 |
| dict_get_str | `run_normal` 51%・`subscript_local_op` 20%・`item_fast::item_fast` 14%・`DictData::find_simple` 10% | 0% | 4028 |
| dict_get_int | `run_normal` 47%・`item_fast::item_fast` 22%・`subscript_local_op` 17%・`DictData::find_simple` 15% | 0% | 4424 |
| str_split | `run_normal` 14%・`from_iter` 8%・`Interpreter::contains_python_object` 8%・`next_match` 7%・`mi_free_block_local` 6%・`drop<Value>` 6%・`call_method_fast` 5%・`mi_malloc` 5% | 35% | 2901 |
| str_concat | `run_normal` 52%・`Interpreter::apply_binop_dyn` 14%・`Interpreter::apply_binop` 12%・`text::build_text` 5%・`Rc::allocate_for_slice` 4%・`apply_bin_fast` 3% | 10% | 2686 |
| str_replace | `run_normal` 34%・`next_match` 16%・`text::replace` 16%・`call_method_fast` 8%・`str_method_fast` 7%・`call_method_op` 5%・`Interpreter::method_fast` 4% | 5% | 3316 |
| dict_count_loop | `run_normal` 38%・`call_method_fast` 8%・`DictData::find_simple` 7%・`set_index_local_op` 6%・`drop<Value>` 5%・`clone` 5%・`dict_get_fast` 5%・`Interpreter::gen_next` 4% | 7% | 2644 |
| list_slice | `run_normal` 26%・`Interpreter::contains_python_object` 14%・`to_vec` 10%・`item_fast::slice_fast` 9%・`drop<Value>` 9%・`Interpreter::is_unshared` 8%・`subscript_slice_op` 6%・`Interpreter::bind_copy_held` 4% | 24% | 2986 |
| list_set | `run_normal` 54%・`item_fast::replace_item_fast` 14%・`drop<Value>` 11%・`set_index_local_op` 11%・`Interpreter::set_item_fast` 10% | 0% | 5037 |
| field_read | `run_normal` 100% | 0% | 2653 |
| fstring | `run_normal` 41%・`call_builtin_op` 15%・`Interpreter::apply_binop` 7%・`Interpreter::apply_binop_dyn` 5%・`mi_malloc` 4%・`text::build_text` 4%・`Rc::allocate_for_slice` 3%・`rc_inner_layout_for_value_layout` 3% | 18% | 3043 |
| call_trait | `run_normal` 52%・`Interpreter::vm_enter_method` 22%・`Interpreter::direct_method_with` 13%・`call_method_op` 8%・`drop<Value>` 4% | 0% | 2529 |
| call_value | `run_normal` 69%・`Interpreter::vm_enter_fn` 30% | 0% | 3854 |
| fn_call | `run_normal` 69%・`Interpreter::vm_enter_global_fn` 25%・`SharedFnChunk::lookup` 5% | 0% | 2658 |
| str_accumulate_loop | `run_normal` 46%・`Interpreter::apply_binop` 12%・`Interpreter::apply_binop_dyn` 10%・`text::build_text` 7%・`Rc::allocate_for_slice` 4%・`apply_bin_fast` 3%・`drop<Value>` 3% | 17% | 2706 |
| match_int | `run_normal` 34%・`Interpreter::apply_binop` 16%・`drop<Value>` 12%・`Interpreter::values_eq_at` 11%・`Interpreter::apply_binop_dyn` 11%・`Interpreter::values_eq_expr` 11%・`apply_bin_fast` 5% | 0% | 3242 |
| new_body | `run_normal` 20%・`Interpreter::instantiate_evaled` 18%・`Vec::extend_trusted` 13%・`Interpreter::is_unshared` 6%・`Interpreter::store_field_checked` 4%・`drop<Value>` 4%・`InstanceData::store_field` 4%・`Interpreter::new_instance_data` 3% | 23% | 2768 |
| list_aug | `run_normal` 55%・`item_fast::replace_item_fast` 9%・`drop<Value>` 8%・`subscript_local_op` 7%・`item_fast::item_fast` 6%・`apply_bin_fast` 6%・`Interpreter::set_item_fast` 5%・`set_index_local_op` 4% | 0% | 3408 |
| str_index | `run_normal` 79%・`subscript_local_op` 12%・`item_fast::char_at` 10% | 0% | 4868 |
| call_closure | `run_normal` 51%・`Interpreter::vm_enter_fn` 35%・`Interpreter::bind_captures` 9%・`drop<Value>` 4% | 0% | 2953 |
| list_sort16 | `smallsort::insertion_sort_shift_left` 20%・`Interpreter::contains_python_object` 12%・`clone` 10%・`run_normal` 9%・`Interpreter::py_sorted` 8%・`drop<Value>` 8%・`call_builtin_op` 7%・`Interpreter::is_unshared` 7% | 37% | 2783 |
| str_iter_loop | `run_normal` 58%・`from_iter` 17%・`Interpreter::gen_next` 14%・`drop<Value>` 5% | 20% | 2499 |
| fib20_loop | `run_normal` 68%・`Interpreter::vm_enter_fn` 22%・`Value::clone_other` 4%・`drop<Value>` 3% | 0% | 2720 |
| store_temp_field | `run_normal` 19%・`Interpreter::instantiate_evaled` 16%・`Vec::extend_trusted` 10%・`Interpreter::store_field_checked` 8%・`set_attr_local_op` 8%・`InstanceData::store_field` 8%・`drop<Value>` 5%・`Interpreter::auto_init_plan` 3% | 16% | 2774 |
| dict_set_int | `run_normal` 38%・`item_fast::replace_item_fast` 15%・`Interpreter::set_item_fast` 14%・`drop<Value>` 12%・`set_index_local_op` 9%・`DictData::find_simple` 8%・`Interpreter::value_matches_type` 3% | 0% | 4446 |
| str_upper | `run_normal` 26%・`text::upper` 20%・`call_method_fast` 13%・`Rc::copy_from_slice` 9%・`str_method_fast` 6%・`rc_inner_layout_for_value_layout` 6%・`mi_malloc` 6%・`Interpreter::method_fast` 5% | 23% | 3867 |
| str_join | `run_normal` 43%・`call_method_fast` 12%・`text::join` 12%・`str_method_fast` 7%・`Interpreter::method_fast` 4%・`Rc::allocate_for_slice` 4%・`call_method_op` 4%・`mi_malloc` 3% | 10% | 3275 |
| arg_temp | `run_normal` 38%・`Interpreter::instantiate_evaled` 10%・`Vec::extend_trusted` 10%・`Interpreter::vm_enter_fn` 7%・`Interpreter::store_field_checked` 6%・`Interpreter::bind_call_arg` 4%・`drop<Value>` 4% | 14% | 2693 |
| new_vec3 | `run_normal` 27%・`Interpreter::instantiate_evaled` 15%・`Vec::extend_trusted` 14%・`Interpreter::store_field_checked` 7%・`Interpreter::auto_init_plan` 5%・`drop<Value>` 4%・`InstanceData::store_field` 4%・`Interpreter::bind_copy_held` 4% | 18% | 2701 |
| recv_temp | `run_normal` 31%・`Interpreter::instantiate_evaled` 13%・`Vec::extend_trusted` 11%・`Interpreter::vm_enter_method` 8%・`Interpreter::store_field_checked` 6%・`drop<Value>` 6%・`Interpreter::auto_init_plan` 4%・`Interpreter::direct_method_with` 3% | 16% | 2787 |
| list_append | `call_method_fast` 32%・`run_normal` 31%・`Interpreter::method_fast` 21%・`_NLG_Return2` 4%・`Interpreter::is_unshared` 4%・`drop<Value>` 4%・`call_method_op` 3% | 1% | 1931 |
| call_default | `run_normal` 63%・`Interpreter::vm_enter_global_fn` 30%・`SharedFnChunk::lookup` 5% | 0% | 3380 |
| let_path_recv_arg | `run_normal` 54%・`Interpreter::vm_enter_method` 16%・`Interpreter::bind_call_arg` 10%・`Interpreter::direct_method_with` 6%・`call_method_op` 6%・`drop<Value>` 4%・`Interpreter::direct_chunk` 3% | 0% | 2661 |
| str_chain | `run_normal` 38%・`Interpreter::apply_binop` 10%・`Interpreter::apply_binop_dyn` 10%・`call_type_fast` 5%・`text::build_text` 4%・`apply_bin_fast` 4%・`mi_malloc` 4%・`Rc::copy_from_slice` 4% | 18% | 2982 |
| list_iter_loop | `run_normal` 79%・`Interpreter::gen_next` 9%・`drop<Value>` 6%・`clone` 4% | 5% | 2264 |
| str_slice | `run_normal` 45%・`subscript_slice_op` 16%・`item_fast::slice_fast` 14%・`Rc::copy_from_slice` 7%・`drop<Value>` 6%・`rc_inner_layout_for_value_layout` 4%・`mi_malloc` 3% | 16% | 3468 |
| generator_loop | `run_normal` 45%・`Interpreter::resume_producer` 19%・`resume_frame` 13%・`Interpreter::push_call_name` 8%・`Interpreter::gen_next` 8%・`drop<Frame>` 4% | 1% | 2794 |
| list_comp_loop | `run_normal` 48%・`drop<Value>` 10%・`Interpreter::contains_python_object` 9%・`Interpreter::deep_copy_value` 7%・`fold` 7%・`Interpreter::is_unshared` 6% | 14% | 2592 |
| store_temp_index | `run_normal` 23%・`Interpreter::instantiate_evaled` 16%・`Vec::extend_trusted` 14%・`Interpreter::store_field_checked` 6%・`drop<Value>` 5%・`InstanceData::store_field` 4%・`Interpreter::auto_init_plan` 4%・`Interpreter::set_item_fast` 3% | 22% | 2950 |
| set_add | `run_normal` 34%・`call_method_fast` 32%・`set_add_fast` 10%・`Interpreter::method_fast` 8%・`item_fast::any_equal` 8%・`call_method_op` 4%・`item_fast::set_any_equal` 3% | 0% | 3963 |
| if_expr | `run_normal` 100% | 0% | 3848 |
| store_temp_append_loop | `run_normal` 20%・`Interpreter::instantiate_evaled` 16%・`Vec::extend_trusted` 13%・`Interpreter::store_field_checked` 7%・`drop<Value>` 6%・`call_method_fast` 5%・`Interpreter::auto_init_plan` 5%・`InstanceData::store_field` 4% | 21% | 2883 |
| list_append_pop | `run_normal` 32%・`call_method_fast` 31%・`Interpreter::method_fast` 20%・`call_method_op` 10%・`Interpreter::is_unshared` 6% | 0% | 3900 |
| str_len | `run_normal` 61%・`call_builtin_op` 26%・`char_count_general_case` 6%・`Interpreter::builtin_fast` 4% | 0% | 3882 |
| list_len | `run_normal` 65%・`call_builtin_op` 30% | 0% | 3889 |

## VM の区間（`prof_stacks.ps1 -Modes interp`）

| 区間 | 自己時間の大きいもの | 確保 | 標本 |
|---|---|---:|---:|
| k1 | `run_normal` 54%・`Interpreter::vm_enter_method` 11%・`set_attr_local_op` 8%・`drop<Value>` 5%・`InstanceData::store_field` 4%・`Interpreter::direct_method_with` 4% | 2% | 637 |
| k2 | `run_normal` 62%・`Interpreter::vm_enter_method` 13%・`Interpreter::direct_method_with` 6%・`drop<Value>` 4%・`Interpreter::bind_call_arg` 4% | 2% | 417 |
| k3 | `run_normal` 55%・`Interpreter::vm_enter_method` 13%・`drop<Value>` 5%・`call_method_op` 4%・`Interpreter::method_fast` 4%・`Interpreter::gen_next` 3%・`call_method_fast` 3%・`Interpreter::direct_method_with` 3% | 3% | 326 |
| k4 | `run_normal` 41%・`Interpreter::vm_enter_method` 6%・`Interpreter::direct_method_with` 5%・`call_type_fast` 5%・`call_builtin_op` 5%・`mi_malloc` 5%・`Interpreter::apply_binop` 4%・`Interpreter::apply_binop_dyn` 3% | 14% | 128 |
| k5 | `run_normal` 27%・`Interpreter::instantiate_evaled` 9%・`drop<Value>` 7%・`Vec::extend_trusted` 6%・`Interpreter::auto_init_plan` 4%・`mi_page_free_list_extend` 4%・`Interpreter::store_field_checked` 3%・`InstanceData::store_field` 3% | 21% | 525 |
| k6 | `run_normal` 50%・`set_attr_local_op` 10%・`Interpreter::vm_enter_method` 10%・`drop<Value>` 6%・`Interpreter::direct_method_with` 4% | 2% | 653 |
