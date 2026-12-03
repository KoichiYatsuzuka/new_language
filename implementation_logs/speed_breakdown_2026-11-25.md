# 1 操作ごとの時間の内訳（2026-11-25）

`scripts/prof_stacks.ps1 -Ops`（speed_plan.md 1-3）。0.11.0（`7123a35`）の行の表だけのデバッグ情報つきの exe・1 操作あたり 約 2.5 秒ぶん。
数字は割合（時間ではない）。操作の中身は `examples/bench/speed_modes/ops_core.ar`・`micro_core.ar`、速さは
[speed_vs_python_2026-11-25.md](speed_vs_python_2026-11-25.md)。「確保」は確保・解放の関数の自己時間の割合。

## コンパイル済み（Python より遅い操作）

コールバックは包括時間（生成コードが呼んだもの）、自己時間は葉の関数。

| 操作 | 呼んだコールバック | 自己時間の大きいもの | 確保 | 標本 |
|---|---|---|---:|---:|
| list_get | `ar_binop` 40%・`ar_subscript` 39%・`ar_compact_many` 7%・`ar_make_float` 4%・`ar_to_float` 4% | `ar_binop` 17%・`ar_subscript` 17%・`Value::clone` 14%・`drop<Value>` 14%・`push_handle` 9% | 0% | 1311 |
| dict_get_int | `ar_subscript` 63%・`ar_binop` 24%・`ar_compact_many` 6% | `ar_subscript` 14%・`drop<Value>` 10%・`dict_get` 9%・`eval_subscript` 9%・`ar_binop` 8% | 0% | 1358 |
| dict_get_str | `ar_subscript` 54%・`ar_binop` 24%・`ar_make_str_ic` 11%・`ar_compact_many` 6%・`ar_to_float` 4% | `ar_subscript` 10%・`Value::clone` 10%・`ar_binop` 10%・`eval_subscript` 10%・`ar_make_str_ic` 8% | 0% | 1295 |
| dict_in | `ar_binop` 74%・`ar_make_str_ic` 13%・`ar_is_truthy` 10% | `ar_binop` 15%・`apply_binop_dyn` 12%・`dict_get` 11%・`ar_make_str_ic` 11%・`hash_value` 9% | 0% | 1331 |
| str_index | `ar_subscript` 54%・`ar_compact_many` 24%・`ar_bind_value` 20% | `ar_bind_value` 9%・`push_handle` 8%・`ar_compact_many` 8%・`drop<Value>` 7%・`ar_subscript` 7% | 38% | 1264 |
| str_eq | `ar_binop` 72%・`ar_is_truthy` 21%・`ar_compact_many` 6% | `ar_binop` 26%・`ar_is_truthy` 18%・`drop<Value>` 15%・`apply_binop_dyn` 7%・`apply_binop` 7% | 0% | 1295 |
| global_const | `ar_get_global` 49%・`ar_binop` 38%・`ar_compact_many` 6%・`ar_to_float` 5% | `ar_binop` 15%・`ar_get_global` 14%・`push_handle` 14%・`Scope::find` 13%・`Value::clone` 7% | 4% | 1312 |
| call_default | `ar_call_fn` 75%・`ar_get_global` 13%・`ar_binop` 7%・`ar_compact_many` 3% | `exec_fn_evaled_recv` 22%・`bind_args` 9% | 20% | 1358 |
| call_value | `ar_call_fn` 76%・`ar_binop` 14%・`ar_make_float` 4%・`ar_compact_many` 4% | `exec_fn_evaled_recv` 20%・`run_normal` 8%・`drop<Value>` 7%・`ar_call_fn` 6%・`Value::clone` 5% | 16% | 1379 |
| call_trait | `ar_call_method_ic` 62%・`ar_binop` 19%・`ar_get_float_field_ic` 7%・`ar_make_float` 4%・`ar_compact_many` 3% | `call_method_common` 20%・`SipHash(hash_one)` 10%・`lookup_native_method` 10%・`ar_binop` 7%・`Value::clone` 7% | 6% | 1311 |
| operator_add | `ar_binop` 74%・`ar_compact_many` 9%・`ar_new_instance` 9%・`ar_bind_value` 6% | `apply_binop_dyn` 7%・`push_handle` 7%・`SipHash(hash_one)` 6%・`bind_native_args` 5%・`mi_free` 5% | 20% | 1467 |
| list_literal | `ar_bind_value` 46%・`ar_make_list` 25%・`ar_compact_many` 24%・`ar_make_int` 4% | `Value::clone` 12%・`ar_bind_value` 8%・`drop<Value>` 8%・`ar_compact_many` 7%・`bind_copy_held` 7% | 38% | 1367 |
| list_comp_loop | `ar_compact_many` 38%・`ar_binop` 32%・`ar_bind_value` 14%・`ar_list_append` 10% | `drop<Value>` 24%・`ar_compact_many` 13%・`ar_binop` 11%・`Value::clone` 8%・`Vec の組み立て` 7% | 21% | 1311 |
| list_iter_loop | `ar_binop` 65%・`ar_arena_compact` 9%・`ar_to_float` 9%・`ar_make_float` 7%・`ar_compact_many` 4% | `ar_binop` 28%・`drop<Value>` 18%・`ar_to_float` 9%・`Value::clone` 8%・`ar_make_float` 7% | 4% | 1237 |
| list_sort16 | `ar_call_builtin` 88%・`ar_bind_value` 9% | `py_sort_values` 18%・`Value::clone` 14%・`py_less` 11%・`drop<Value>` 10%・`drain_iterable` 8% | 12% | 1326 |
| if_expr | `ar_binop` 32%・`ar_compact_many` 30%・`ar_bind_value` 26%・`ar_make_float` 8%・`ar_to_float` 4% | `ar_compact_many` 16%・`ar_binop` 14%・`drop<Value>` 12%・`ar_bind_value` 12%・`Value::clone` 10% | 6% | 1236 |
| enum_eq | `ar_binop` 40%・`ar_get_attr_ic` 33%・`ar_get_global` 18%・`ar_is_truthy` 7% | `SipHash(hash_one)` 12%・`ar_binop` 7%・`ops::equality::impl$0::values_eq_at::closure$0` 6%・`ar_get_global` 6%・`Value::clone` 6% | 2% | 1354 |
| is_type | `ar_is_type` 71%・`ar_is_truthy` 24%・`ar_compact_many` 4% | `ar_is_truthy` 21%・`ar_is_type` 18%・`value_is_type` 11%・`SipHash(hash_one)` 10%・`drop<Value>` 6% | 0% | 1231 |
| match_int | `ar_binop` 64%・`ar_is_truthy` 24%・`ar_make_int` 8%・`ar_compact_many` 3% | `ar_binop` 22%・`ar_is_truthy` 20%・`drop<Value>` 16%・`apply_binop` 9%・`push_handle` 7% | 0% | 1260 |
| str_split | `ar_call_method_ic` 52%・`ar_bind_value` 31%・`ar_compact_many` 15% | `mi_malloc_aligned` 8%・`mi_free` 7%・`deep_copy_value` 7%・`Vec の組み立て` 6%・`Vec の組み立て` 6% | 47% | 1315 |
| str_upper | `ar_call_method_ic` 48%・`ar_compact_many` 28%・`ar_bind_value` 24% | `ar_bind_value` 12%・`drop<Value>` 10%・`call_method_common` 10%・`ar_compact_many` 9%・`push_handle` 6% | 28% | 1308 |
| fstring | `ar_call_builtin` 58%・`ar_binop` 26%・`ar_compact_many` 9%・`ar_bind_value` 4% | `mi_malloc_aligned` 7%・`ar_binop` 6%・`alloc::fmt::format::format_inner` 6%・`mi_free` 5% | 36% | 1376 |
| str_chain | `ar_binop` 57%・`ar_str_of_int` 14%・`ar_compact_many` 14%・`ar_bind_value` 10%・`ar_make_str_ic` 4% | `ar_binop` 11%・`drop<Value>` 7%・`push_handle` 7%・`apply_binop` 7%・`ar_bind_value` 5% | 32% | 1358 |
| float_to_str | `ar_call_fn` 67%・`ar_get_global` 13%・`ar_compact_many` 12%・`ar_bind_value` 7% | `memcmp` 9%・`is_builtin_function_name` 7%・`mi_malloc_aligned` 6% | 30% | 1440 |
| str_to_int | `ar_call_fn` 57%・`ar_get_global` 18%・`ar_binop` 11%・`ar_make_str_ic` 5%・`ar_compact_many` 4% | `memcmp` 13%・`is_builtin_function_name` 11%・`push_handle` 8%・`Value::clone` 8% | 17% | 1289 |
| abs_min_max | `ar_call_builtin` 67%・`ar_binop` 21%・`ar_make_float` 7%・`ar_compact_many` 4% | `py_min_max` 24%・`Value::clone` 11%・`ar_binop` 8%・`drop<Value>` 8%・`ar_make_float` 7% | 8% | 1363 |
| float_to_int | `ar_call_fn` 56%・`ar_get_global` 22%・`ar_binop` 14%・`ar_compact_many` 4%・`ar_make_int` 3% | `memcmp` 13%・`is_builtin_function_name` 10%・`push_handle` 9%・`Value::clone` 8%・`ar_get_global` 6% | 20% | 1328 |
| generator_loop | `ar_compact_many` 51%・`ar_list_append` 23%・`ar_make_int` 13%・`(outside generated code)` 8% | `ar_compact_many` 21%・`drop<Value>` 18%・`ar_list_append` 15%・`push_handle` 12%・`Vec の組み立て` 9% | 21% | 1081 |
| str_concat | `ar_binop` 44%・`ar_compact_many` 21%・`ar_bind_value` 18%・`ar_make_str_ic` 16% | `ar_make_str_ic` 15%・`ar_bind_value` 10%・`ar_binop` 10%・`ar_compact_many` 8%・`drop<Value>` 8% | 22% | 1322 |
| int_to_str | `ar_str_of_int` 40%・`ar_compact_many` 34%・`ar_bind_value` 26% | `ar_bind_value` 13%・`ar_compact_many` 13%・`push_handle` 9%・`call_type_by_name_evaled` 8%・`drop<Value>` 7% | 26% | 1279 |
| list_append | `ar_call_method_ic` 86%・`ar_make_float` 6%・`ar_compact_many` 6% | `eval_method_call_full` 20%・`call_method_common` 18%・`drop<Value>` 11%・`Vec の組み立て` 6%・`ar_make_float` 6% | 14% | 1217 |
| field_read | `ar_get_float_field_ic` 97% | `ar_get_float_field_ic` 68%・`Value::clone` 13%・`InstanceData::field_value` 9%・`drop<Value>` 7% | 0% | 1200 |
| field_write | `ar_assign_float_field_ic` 100% | `assign_number_ic_hit` 32%・`ar_assign_float_field_ic` 26%・`InstanceData::store_field` 26%・`store_field_checked` 11% | 0% | 1104 |
| new_body | `ar_construct_ic` 56%・`ar_compact_many` 16%・`ar_bind_value` 13%・`ar_new_instance` 10% | `store_auto_init` 12%・`bind_param_value` 10%・`Vec の組み立て` 6%・`InstanceData::store_field` 5%・`ar_bind_value` 5% | 22% | 1533 |
| store_temp_field | `ar_assign_attr_ic` 54%・`ar_new_instance` 34%・`ar_compact_many` 11% | `ar_new_instance` 12%・`assign_attr_ic_value` 9%・`deep_copy_value` 8%・`_mi_page_malloc_zero` 8%・`InstanceData::store_field` 6% | 23% | 1301 |

## VM（Python より遅い操作）

`run_normal` はバイトコードの実行の本体（命令の取り出し・演算・呼び出しの枠の出し入れを含む）。

| 操作 | 自己時間の大きいもの | 確保 | 標本 |
|---|---|---:|---:|
| fn_call | `run_normal` 33%・`exec_fn_evaled_recv` 19%・`Vec の組み立て` 6%・`run_vm_method` 4%・`Vec の組み立て` 4%・`vm_global_by_slot` 4%・`run` 3%・`SipHash(hash_one)` 3% | 14% | 1317 |
| call_let_self_vec3 | `run_normal` 34%・`exec_fn_evaled_recv` 19%・`SipHash(hash_one)` 7%・`call_instance_method_evaled` 6%・`run_vm_method` 4%・`Vec の組み立て` 3%・`run` 3%・`hashbrown::map::HashMap::contains_key<alloc::str` 3% | 10% | 1367 |
| call_mut_self_vec3 | `run_normal` 34%・`exec_fn_evaled_recv` 16%・`call_instance_method_evaled` 10%・`run_vm_method` 5%・`InstanceData::field_value` 4%・`Vec の組み立て` 4%・`Vec の組み立て` 3%・`drop<Value>` 3% | 8% | 1309 |
| call_kwarg | `run_normal` 23%・`exec_fn_evaled_recv` 18%・`bind_args` 10%・`mi_malloc_aligned` 5%・`Value::clone` 4%・`Vec の組み立て` 4%・`mi_free` 4%・`vm_global_by_slot` 3% | 26% | 1523 |
| call_default | `exec_fn_evaled_recv` 26%・`run_normal` 21%・`bind_args` 12%・`drop<Value>` 4%・`Vec の組み立て` 3%・`Value::clone` 3%・`mi_free` 3% | 20% | 1545 |
| call_value | `run_normal` 41%・`exec_fn_evaled_recv` 21%・`Vec の組み立て` 7%・`run_vm_method` 4%・`drop<Value>` 4%・`Vec の組み立て` 4%・`run` 4% | 13% | 1648 |
| call_closure | `run_normal` 35%・`exec_fn_evaled_recv` 20%・`run_vm_method` 6%・`Vec の組み立て` 5%・`bind_captures` 4%・`Value::clone` 4%・`drop<Value>` 4%・`Vec の組み立て` 3% | 13% | 1568 |
| call_trait | `run_normal` 41%・`exec_fn_evaled_recv` 16%・`call_instance_method_evaled` 7%・`drop<Value>` 4%・`run_vm_method` 4%・`Vec の組み立て` 3%・`SipHash(hash_one)` 3% | 7% | 1851 |
| operator_add | `run_normal` 19%・`exec_fn_evaled_recv` 10%・`store_auto_init` 5%・`apply_binop_dyn` 5%・`bind_param_value` 4%・`SipHash(hash_one)` 3%・`mi_malloc_aligned` 3%・`Vec の組み立て` 3% | 14% | 1615 |
| generator_loop | `run_normal` 64%・`resume_producer` 10%・`gen_next` 6%・`drop<Value>` 6%・`resume_frame` 4%・`push_call_name` 3% | 0% | 1317 |
| field_read | `run_normal` 81%・`drop<Value>` 12%・`Value::clone` 4% | 0% | 1124 |
| field_write | `run_normal` 63%・`attr_assign_inner` 14%・`drop<Value>` 10%・`InstanceData::store_field` 6% | 0% | 1275 |
| nested_read | `run_normal` 80%・`drop<Value>` 8%・`InstanceData::field_value` 7%・`Value::clone` 3% | 0% | 1248 |
| global_const | `run_normal` 81%・`drop<Value>` 10%・`Value::clone` 4%・`vm_global_by_slot` 3% | 0% | 8873 |
| list_get | `run_normal` 76%・`Value::clone` 8%・`eval_subscript` 7%・`drop<Value>` 7% | 0% | 2347 |
| list_set | `run_normal` 76%・`eval_setitem` 8%・`drop<Value>` 8%・`Value::clone` 4% | 0% | 2433 |
| list_append | `run_normal` 41%・`eval_method_call_full` 14%・`Vec の組み立て` 7%・`vm_method_call_other` 7%・`drop<Value>` 6%・`mi_malloc_aligned` 4%・`one_arg_evaled` 4% | 22% | 1252 |
| list_literal | `run_normal` 37%・`bind_copy_held` 9%・`drop<Value>` 7%・`contains_python_object` 6%・`_mi_theap_malloc_zero` 5%・`Vec の組み立て` 5%・`Value::clone` 4%・`is_unshared` 4% | 28% | 1607 |
| list_slice | `run_normal` 31%・`drop<Value>` 8%・`bind_copy_held` 6%・`mi_malloc_aligned` 5%・`Vec の組み立て` 5%・`Value::clone` 5%・`eval_subscript` 4%・`Vec の組み立て` 4% | 30% | 1503 |
| list_sort16 | `py_sort_values` 16%・`Value::clone` 16%・`drop<Value>` 12%・`py_less` 9%・`apply_binop_dyn` 8%・`apply_binop` 8%・`drain_iterable` 7% | 10% | 1394 |
| list_iter_loop | `run_normal` 72%・`Value::clone` 9%・`drop<Value>` 8%・`Vec の組み立て` 5%・`gen_next` 4% | 6% | 1200 |
| tuple_unpack | `run_normal` 40%・`op_helpers::let_tuple` 21%・`let_tuple_values` 13%・`drop<Value>` 5%・`Value::clone` 3% | 11% | 1735 |
| enumerate_loop | `run_normal` 38%・`Value::clone` 6%・`drop<Value>` 6%・`mi_malloc_aligned` 5%・`gen_next` 5%・`resume_producer` 4%・`op_helpers::unpack_tuple` 4%・`mi_free` 4% | 19% | 1421 |
| dict_get_int | `run_normal` 43%・`eval_subscript` 13%・`dict_get` 10%・`hash_value` 6%・`indexmap::inner::Core::get_index_of_raw` 6%・`drop<Value>` 6%・`SipHash(write)` 5%・`Value::clone` 3% | 0% | 1844 |
| dict_get_str | `run_normal` 50%・`dict_get` 10%・`eval_subscript` 10%・`drop<Value>` 6%・`hash_value` 5%・`Value::clone` 5%・`indexmap::inner::Core::get_index_of_raw` 5% | 0% | 1732 |
| dict_set_int | `run_normal` 40%・`dict_set` 9%・`dict_store_checked` 7%・`hash_value` 6%・`SipHash(write)` 5%・`drop<Value>` 5%・`Value::clone` 4%・`mi_malloc_aligned` 4% | 13% | 1811 |
| dict_items_loop | `run_normal` 28%・`Vec の組み立て` 14%・`gen_next` 7%・`drop<Value>` 6%・`mi_malloc_aligned` 5%・`Vec の組み立て` 5%・`Value::clone` 5%・`pair_tuple` 5% | 39% | 1341 |
| set_in | `run_normal` 56%・`values_eq_at` 9%・`drop<Value>` 8%・`values_eq_expr` 7%・`apply_binop` 6%・`contains_eq` 4%・`apply_binop_dyn` 4% | 0% | 2014 |
| set_add | `run_normal` 34%・`eval_set_method` 8%・`vm_method_call_other` 6%・`drop<Value>` 6%・`eval_method_call_full` 5%・`Vec の組み立て` 5%・`mi_free` 4%・`one_arg_evaled` 4% | 25% | 1657 |
| str_index | `run_normal` 43%・`eval_subscript` 14%・`mi_theap_realloc_aligned` 7%・`Vec の組み立て` 7%・`mi_malloc_aligned` 5%・`drop<Value>` 4%・`mi_free` 4%・`bind_copy_held` 3% | 32% | 1798 |
| str_concat | `run_normal` 51%・`apply_binop` 7%・`alloc::fmt::format::format_inner` 6%・`mi_malloc_aligned` 4%・`drop<Value>` 4%・`value::core::Value::str<alloc::string::String>` 4% | 24% | 1309 |
| int_to_str | `run_normal` 27%・`memcmp` 14%・`is_builtin_function_name` 10%・`call_type_by_name_evaled` 5%・`mi_malloc_aligned` 5%・`Vec の組み立て` 4% | 23% | 1312 |
| fstring | `run_normal` 20%・`mi_free` 8%・`mi_malloc_aligned` 8%・`alloc::fmt::format::format_inner` 7%・`format_value` 4%・`core::fmt::Formatter::pad` 4%・`apply_binop` 4%・`ops::format_spec::parse` 3% | 38% | 1509 |
| str_split | `run_normal` 17%・`mi_malloc_aligned` 8%・`Vec の組み立て` 8%・`mi_free` 7%・`Vec の組み立て` 6%・`bind_copy_held` 4%・`core::str::pattern::TwoWaySearcher::next` 4%・`drop<Value>` 3% | 48% | 1413 |
| str_join | `run_normal` 21%・`mi_malloc_aligned` 9%・`Vec の組み立て` 9%・`drop<Value>` 5%・`mi_free` 4%・`eval_str_method` 4%・`alloc::raw_vec::RawVecInner::finish_grow` 4%・`display` 4% | 53% | 1518 |
| str_upper | `run_normal` 46%・`vm_method_call_other` 8%・`mi_malloc_aligned` 6%・`eval_method_call_full` 6%・`Vec の組み立て` 5%・`Vec の組み立て` 4%・`drop<Value>` 4%・`eval_str_method` 4% | 23% | 1833 |
| int_to_float | `run_normal` 31%・`is_builtin_function_name` 15%・`memcmp` 9%・`mi_malloc_aligned` 5%・`Vec の組み立て` 4%・`vm_global_by_slot` 4%・`Vec の組み立て` 4%・`exec_op::note_disjoint_args_slow` 4% | 21% | 1624 |
| float_to_int | `run_normal` 34%・`memcmp` 16%・`is_builtin_function_name` 12%・`Vec の組み立て` 5%・`Value::clone` 4%・`Vec の組み立て` 4%・`vm_global_by_slot` 4%・`mi_free` 4% | 21% | 1614 |
| enum_eq | `run_normal` 31%・`SipHash(hash_one)` 14%・`ops::equality::impl$0::values_eq_at::closure$0` 7%・`values_eq_at` 7%・`apply_binop_dyn` 6%・`SipHash(write)` 6%・`get_attr_val` 5%・`drop<Value>` 5% | 0% | 1629 |
| is_type | `run_normal` 61%・`value_is_type` 10%・`SipHash(hash_one)` 7%・`drop<Value>` 6%・`ops::typecheck::primitive_ann_matches` 3% | 0% | 2612 |
| raise_catch | `SipHash(hash_one)` 12%・`run_normal` 9%・`InstanceData::store_field` 8%・`build_raised_error` 8%・`mi_malloc_aligned` 7%・`SipHash(write)` 5%・`mi_free` 5%・`new_instance_data` 4% | 26% | 1423 |
| new_vec3 | `run_normal` 26%・`store_auto_init` 15%・`Vec の組み立て` 9%・`bind_param_value` 8%・`_mi_page_malloc_zero` 6%・`instantiate_evaled` 4%・`drop<Value>` 3% | 19% | 1366 |
| new_body | `store_auto_init` 22%・`run_normal` 14%・`bind_param_value` 11%・`Vec の組み立て` 8%・`InstanceData::store_field` 4%・`instantiate_evaled` 3%・`Value::clone` 3% | 19% | 1538 |
