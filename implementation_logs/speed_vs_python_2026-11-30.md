# VM・コンパイル済み・Python の速度の全表（2026-11-30）

`scripts/speed_vs_python.ps1`（speed_plan.md 1-2）の結果。exe は 0.12.0 の直前（`e0e62452`・call_speed_plan.md 6-1 まで）の release を
**ループの先頭を 64 バイトに揃えて**作ったもの（`RUSTFLAGS='-C llvm-args=-align-loops=64'`・配置の揺れを抑えるため。揃えない exe でも
速さは同じだが、ビルドごとに内側のループの単価が最大 25% 揺れる・vm-pitfalls §1）。Ryzen 5 5600X・CPython 3.12.2・
区間と単価は 5 回の中央値（1 回目は捨てる・交互に実行・`CHECK` は全モードで一致）。読み方は [speed_vs_python_2026-11-25.md](speed_vs_python_2026-11-25.md) と同じ。

- 分類: `P1` コンパイル済みが Python より遅い・`P2` VM が Python より遅い・`P3` コンパイル済みが VM より遅い（比が 1.1 を超え、単価の差が 3 ns を超えるもの）。
- 単価（micro・ops）は「空の `while` のループとの差」（空のループは 1 反復 コンパイル済み 0.75 ns・VM 14 ns・Python 40 ns）。`_loop` で終わるものは
  ループ込みの 1 要素あたり。比の分母は 3 ns を下限にしている。
- `*` はコンパイルの対象外の関数（コンパイル済みのモードでも VM で動く）。
- 2026-11-25（0.11.0）との違いの大きいもの: VM の関数の呼び出し（[call_speed_plan.md](../implementation_plans/call_speed_plan.md)）と、VM の空のループ（37 → 14 ns・同 4-3）。

## sections (s)

| 過程 | VM | コンパイル済み | Python | VM / Python | コンパイル済み / Python | コンパイル済み / VM | 分類 |
|---|---:|---:|---:|---:|---:|---:|---|
| k1_step | 0.1460 | 0.0101 | 0.0967 | 1.51 | 0.10 | 0.07 | P2 |
| k2_energy | 0.0664 | 0.0077 | 0.0412 | 1.61 | 0.19 | 0.12 | P2 |
| k3_record | 0.0526 | 0.0108 | 0.0303 | 1.74 | 0.36 | 0.20 | P2 |
| k4_labels | 0.0363 | 0.0145 | 0.0212 | 1.71 | 0.68 | 0.40 | P2 |
| k5_spawn | 0.1540 | 0.0829 | 0.1799 | 0.86 | 0.46 | 0.54 |  |
| k6_boundary | 0.1531 | 0.0816 | 0.0953 | 1.61 | 0.86 | 0.53 | P2 |

## micro (ns)

| 過程 | VM | コンパイル済み | Python | VM / Python | コンパイル済み / Python | コンパイル済み / VM | 分類 |
|---|---:|---:|---:|---:|---:|---:|---|
| empty_loop | 13.6 | <1 | 40.5 | 0.34 | 0.02 | 0.05 |  |
| field_read | 6.2 | <1 | 2.5 | 2.08 | 0.00 | 0.00 | P2 |
| nested_read | 8.0 | <1 | 6.6 | 1.21 | 0.00 | 0.00 |  |
| field_write | 26.0 | <1 | 7.3 | 3.55 | 0.00 | 0.00 | P2 |
| nested_write | 28.5 | <1 | 9.8 | 2.89 | 0.00 | 0.00 | P2 |
| fn_call | 40.7 | <1 | 21.0 | 1.94 | 0.00 | 0.00 | P2 |
| call_let_self_vec3 | 64.8 | <1 | 23.2 | 2.79 | 0.01 | 0.00 | P2 |
| call_mut_self_vec3 | 64.9 | <1 | 23.3 | 2.79 | 0.00 | 0.00 | P2 |
| call_let_self_body_trail0 | 64.0 | 14.3 | 23.2 | 2.76 | 0.62 | 0.22 | P2 |
| call_let_self_body_trail16 | 64.6 | 13.9 | 24.9 | 2.60 | 0.56 | 0.22 | P2 |
| call_let_self_body_trail256 | 66.0 | 14.1 | 24.6 | 2.68 | 0.57 | 0.21 | P2 |
| call_mut_self_body_trail256 | 64.1 | 8.3 | 24.1 | 2.66 | 0.34 | 0.13 | P2 |
| new_vec3 | 215 | 67.0 | 140 | 1.53 | 0.48 | 0.31 | P2 |
| new_body | 872 | 534 | 486 | 1.80 | 1.10 | 0.61 | P2 |
| str_concat | 75.8 | 33.2 | 32.7 | 2.32 | 1.02 | 0.44 | P2 |
| int_to_str | 45.7 | 28.2 | 50.3 | 0.91 | 0.56 | 0.62 |  |
| list_append | 38.0 | 20.3 | 25.5 | 1.49 | 0.79 | 0.53 | P2 |
| store_temp_append_loop | 223 | 70.4 | 178 | 1.25 | 0.40 | 0.32 | P2 |
| store_temp_field | 236 | 105 | 143 | 1.66 | 0.74 | 0.45 | P2 |
| store_temp_index | 198 | 101 | 148 | 1.34 | 0.68 | 0.51 | P2 |
| arg_temp | 264 | 110 | 172 | 1.54 | 0.64 | 0.42 | P2 |
| recv_temp | 252 | 96.4 | 168 | 1.50 | 0.57 | 0.38 | P2 |
| let_path_recv | 73.4 | <1 | 27.9 | 2.63 | 0.00 | 0.00 | P2 |
| let_path_recv_arg | 137 | <1 | 94.0 | 1.46 | 0.01 | 0.01 | P2 |
| let_for_var_loop | 121 | 23.6 | 48.3 | 2.51 | 0.49 | 0.19 | P2 |
| arg_mut_let_param | 87.5 | 8.4 | 24.5 | 3.57 | 0.34 | 0.10 | P2 |

## ops (ns)

| 過程 | VM | コンパイル済み | Python | VM / Python | コンパイル済み / Python | コンパイル済み / VM | 分類 |
|---|---:|---:|---:|---:|---:|---:|---|
| empty_loop | 14.9 | <1 | 40.1 | 0.37 | 0.02 | 0.05 |  |
| int_arith | 17.0 | 3.4 | 50.4 | 0.34 | 0.07 | 0.20 |  |
| float_arith | 19.1 | 3.9 | 40.8 | 0.47 | 0.09 | 0.20 |  |
| branch | 20.2 | <1 | 36.1 | 0.56 | 0.00 | 0.01 |  |
| if_expr | 32.4 | <1 | 25.8 | 1.26 | 0.00 | 0.00 | P2 |
| for_range_loop | 9.2 | <1 | 27.1 | 0.34 | 0.03 | 0.08 |  |
| global_const | 1.3 | <1 | 2.7 | 0.43 | 0.00 | 0.00 |  |
| abs_min_max | 73.0 | <1 | 165 | 0.44 | 0.00 | 0.00 |  |
| sqrt | 19.4 | <1 | 28.9 | 0.67 | 0.00 | 0.00 |  |
| int_to_float | 13.8 | <1 | 12.2 | 1.13 | 0.00 | 0.00 |  |
| float_to_int | 18.6 | <1 | 48.6 | 0.38 | 0.00 | 0.00 |  |
| call_kwarg | 95.4 | <1 | 31.5 | 3.03 | 0.00 | 0.00 | P2 |
| call_default | 46.5 | <1 | 31.3 | 1.49 | 0.00 | 0.00 | P2 |
| call_value | 40.3 | 10.8 | 20.8 | 1.94 | 0.52 | 0.27 | P2 |
| call_closure | 54.1 | <1 | 31.3 | 1.73 | 0.00 | 0.00 | P2 |
| make_closure_loop | 348 | <1 | 132 | 2.65 | 0.00 | 0.00 | P2 |
| call_trait | 72.4 | 14.4 | 35.2 | 2.06 | 0.41 | 0.20 | P2 |
| operator_add | 529 | 109 | 203 | 2.60 | 0.54 | 0.21 | P2 |
| fib20_loop | 69.1 | 1.7 | 40.5 | 1.71 | 0.04 | 0.03 | P2 |
| generator_loop | 78.9 | 31.3 | 57.7 | 1.37 | 0.54 | 0.40 | P2 |
| list_get | 16.5 | 3.7 | 5.5 | 3.02 | 0.68 | 0.22 | P2 |
| list_set | 19.6 | 5.7 | 9.3 | 2.11 | 0.61 | 0.29 | P2 |
| list_aug | 56.1 | 5.9 | 31.3 | 1.79 | 0.19 | 0.10 | P2 |
| list_len | 29.3 | 3.6 | 26.2 | 1.12 | 0.14 | 0.12 | P2 |
| list_literal | 73.2 | 36.2 | 29.7 | 2.47 | 1.22 | 0.50 | P1 P2 |
| list_in16 | 41.9 | 16.7 | 59.9 | 0.70 | 0.28 | 0.40 |  |
| list_slice | 109 | 68.1 | 50.6 | 2.15 | 1.35 | 0.63 | P1 P2 |
| list_sort16 | 356 | 262 | 207 | 1.73 | 1.27 | 0.73 | P1 P2 |
| list_append_pop | 43.0 | 40.9 | 34.8 | 1.23 | 1.18 | 0.95 | P1 P2 |
| list_comp_loop | 31.3 | 23.5 | 23.2 | 1.35 | 1.01 | 0.75 | P2 |
| list_iter_loop | 33.6 | 1.8 | 23.5 | 1.43 | 0.08 | 0.05 | P2 |
| tuple_unpack | 98.0 | <1 | 20.3 | 4.82 | 0.00 | 0.00 | P2 |
| enumerate_loop | 261 | 5.1 | 40.8 | 6.39 | 0.13 | 0.02 | P2 |
| dict_get_int | 18.9 | 9.0 | 8.0 | 2.37 | 1.13 | 0.47 | P2 |
| dict_get_str | 28.7 | 13.3 | 11.8 | 2.43 | 1.13 | 0.46 | P2 |
| dict_set_int | 24.1 | 10.5 | 14.8 | 1.64 | 0.71 | 0.43 | P2 |
| dict_in | 47.2 | 12.9 | 12.2 | 3.86 | 1.05 | 0.27 | P2 |
| dict_items_loop | 136 | 8.9 | 39.5 | 3.45 | 0.23 | 0.07 | P2 |
| dict_count_loop | 135 | 97.0 | 62.2 | 2.17 | 1.56 | 0.72 | P1 P2 |
| set_in | 33.7 | 10.0 | 10.4 | 3.26 | 0.97 | 0.30 | P2 |
| set_add | 27.7 | 44.2 | 21.2 | 1.31 | 2.09 | 1.60 | P1 P2 P3 |
| str_index | 20.4 | 21.6 | 11.5 | 1.76 | 1.87 | 1.06 | P1 P2 |
| str_slice | 56.1 | 39.9 | 39.4 | 1.42 | 1.01 | 0.71 | P2 |
| str_len | 30.7 | 6.5 | 25.0 | 1.23 | 0.26 | 0.21 | P2 |
| str_eq | 35.4 | 6.7 | 12.9 | 2.75 | 0.52 | 0.19 | P2 |
| str_in | 66.4 | 35.0 | 25.1 | 2.65 | 1.39 | 0.53 | P1 P2 |
| str_split | 204 | 183 | 87.8 | 2.33 | 2.08 | 0.90 | P1 P2 |
| str_join | 85.5 | 91.9 | 53.9 | 1.58 | 1.70 | 1.08 | P1 P2 |
| str_upper | 49.4 | 56.7 | 30.5 | 1.62 | 1.86 | 1.15 | P1 P2 P3 |
| str_replace | 111 | 136 | 50.1 | 2.22 | 2.71 | 1.22 | P1 P2 P3 |
| str_chain | 151 | 42.7 | 104 | 1.45 | 0.41 | 0.28 | P2 |
| fstring | 169 | 42.2 | 82.2 | 2.06 | 0.51 | 0.25 | P2 |
| str_accumulate_loop | 84.0 | 62.1 | 44.5 | 1.88 | 1.39 | 0.74 | P1 P2 |
| str_to_int | 32.1 | 29.0 | 80.9 | 0.40 | 0.36 | 0.90 |  |
| float_to_str | 144 | 117 | 162 | 0.89 | 0.72 | 0.81 |  |
| str_iter_loop | 37.3 | 14.9 | 21.6 | 1.72 | 0.69 | 0.40 | P2 |
| is_type | 47.1 | 4.2 | 15.6 | 3.02 | 0.27 | 0.09 | P2 |
| match_int | 59.3 | <1 | 32.4 | 1.83 | 0.00 | 0.00 | P2 |
| enum_eq | 72.0 | 11.0 | 24.2 | 2.97 | 0.45 | 0.15 | P2 |
| try_noraise | 13.3 | <1 | 1.3 | 4.44 | 0.00 | 0.00 | P2 |
| raise_catch | 485 | 533 | 125 | 3.87 | 4.25 | 1.10 | P1 P2 |

## startup (s)

| 過程 | VM | コンパイル済み | Python | VM / Python | コンパイル済み / Python | コンパイル済み / VM | 分類 |
|---|---:|---:|---:|---:|---:|---:|---|
| startup_import_py | 0.0876 | - | 0.0415 | 2.11 | - | - | P1 P2 |
| startup | 0.0249 | - | 0.0409 | 0.61 | - | - |  |

## P1 (15)

- ops/raise_catch 4.25
- ops/str_replace 2.71
- ops/set_add 2.09
- ops/str_split 2.08
- ops/str_index 1.87
- ops/str_upper 1.86
- ops/str_join 1.70
- ops/dict_count_loop 1.56
- ops/str_in 1.39
- ops/str_accumulate_loop 1.39
- ops/list_slice 1.35
- ops/list_sort16 1.27
- ops/list_literal 1.22
- ops/list_append_pop 1.18
- startup/startup_import_py -

## P2 (77)

- ops/enumerate_loop 6.39
- ops/tuple_unpack 4.82
- ops/try_noraise 4.44
- ops/raise_catch 3.87
- ops/dict_in 3.86
- micro/arg_mut_let_param 3.57
- micro/field_write 3.55
- ops/dict_items_loop 3.45
- ops/set_in 3.26
- ops/call_kwarg 3.03
- ops/is_type 3.02
- ops/list_get 3.02
- ops/enum_eq 2.97
- micro/nested_write 2.89
- micro/call_let_self_vec3 2.79
- micro/call_mut_self_vec3 2.79
- micro/call_let_self_body_trail0 2.76
- ops/str_eq 2.75
- micro/call_let_self_body_trail256 2.68
- micro/call_mut_self_body_trail256 2.66
- ops/make_closure_loop 2.65
- ops/str_in 2.65
- micro/let_path_recv 2.63
- ops/operator_add 2.60
- micro/call_let_self_body_trail16 2.60
- micro/let_for_var_loop 2.51
- ops/list_literal 2.47
- ops/dict_get_str 2.43
- ops/dict_get_int 2.37
- ops/str_split 2.33
- micro/str_concat 2.32
- ops/str_replace 2.22
- ops/dict_count_loop 2.17
- ops/list_slice 2.15
- startup/startup_import_py 2.11
- ops/list_set 2.11
- micro/field_read 2.08
- ops/fstring 2.06
- ops/call_trait 2.06
- ops/call_value 1.94
- micro/fn_call 1.94
- ops/str_accumulate_loop 1.88
- ops/match_int 1.83
- micro/new_body 1.80
- ops/list_aug 1.79
- ops/str_index 1.76
- sections/k3_record 1.74
- ops/call_closure 1.73
- ops/list_sort16 1.73
- ops/str_iter_loop 1.72
- sections/k4_labels 1.71
- ops/fib20_loop 1.71
- micro/store_temp_field 1.66
- ops/dict_set_int 1.64
- ops/str_upper 1.62
- sections/k2_energy 1.61
- sections/k6_boundary 1.61
- ops/str_join 1.58
- micro/arg_temp 1.54
- micro/new_vec3 1.53
- sections/k1_step 1.51
- micro/recv_temp 1.50
- micro/list_append 1.49
- ops/call_default 1.49
- micro/let_path_recv_arg 1.46
- ops/str_chain 1.45
- ops/list_iter_loop 1.43
- ops/str_slice 1.42
- ops/generator_loop 1.37
- ops/list_comp_loop 1.35
- micro/store_temp_index 1.34
- ops/set_add 1.31
- ops/if_expr 1.26
- micro/store_temp_append_loop 1.25
- ops/list_append_pop 1.23
- ops/str_len 1.23
- ops/list_len 1.12

## P3 (3)

- ops/set_add 1.60
- ops/str_replace 1.22
- ops/str_upper 1.15

