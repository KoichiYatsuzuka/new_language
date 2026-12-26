// llvm_codegen/cb_entries.rs — 生成コードが使うコールバックのエントリ（object_memory_plan.md 4-3 の ⅱ）。
//
// 生成コードは、実行時に受け取った 2 つの表（インタープリターの表 `ArCallbacks`・`@CB` と、実行時の表 `ArRuntime`・`@RT`）からコールバックを番号で引く。
// ここに、番号（`CB_*`）・型（[`cb_sig`]）・失敗の伝え方（[`cb_fail`]）と、表を受け取る IR（[`tables_ir`]）を置く。
//
// ⚠ エントリを足すとき: 表の本物（`interpreter/native_api/mod.rs` の `ArCallbacks` / `ArRuntime`）と同じ位置に 1 行足し、`cb_sig` / `cb_fail` / 頼り方の表
//   （`cb_census.rs`）と `arc_format.rs` の数も足す。並びが本物と違えばビルドが止まる（下の `table_entries!` の `assert!`）。
//   途中に足す・並べ替える・消すときは `arc_format::OBJECT_LAYOUT` を上げる（古い `.arc` は古い番号で引くので、作り直させる）。

/// 表のエントリの番号の定数を、表の並びの一覧から作る。番号は「基 + 一覧の中の位置」で、本物の表のフィールドの位置と同じことをビルドのときに確かめる。
macro_rules! table_entries {
    ($positions:ident, $table:ident, $base:expr; $($(#[$doc:meta])* $konst:ident = $field:ident;)*) => {
        #[allow(non_camel_case_types)]
        enum $positions { $($field,)* }
        $($(#[$doc])* pub(super) const $konst: usize = $base + $positions::$field as usize;)*
        #[cfg(feature = "native")]
        const _: () = {
            $(assert!(
                std::mem::offset_of!(crate::interpreter::$table, $field) == ($positions::$field as usize) * std::mem::size_of::<usize>(),
                concat!("cb_entries.rs lists `", stringify!($field), "` at another position than ", stringify!($table))
            );)*
        };
    };
}

table_entries! {
    InterpreterEntry, ArCallbacks, 0;
    CB_MAKE_INT = make_int;
    CB_MAKE_FLOAT = make_float;
    CB_MAKE_STR = make_str;
    CB_MAKE_LIST = make_list;
    CB_MAKE_TUPLE = make_tuple;
    CB_MAKE_DICT = make_dict;
    CB_IS_TRUTHY = is_truthy;
    CB_BINOP = binop;
    CB_UNOP = unop;
    CB_CALL_FN = call_fn;
    CB_SUBSCRIPT = subscript;
    CB_ARENA_SAVE = arena_save;
    CB_ARENA_COMPACT = arena_compact;
    CB_COMPACT_MANY = compact_many;
    CB_TO_INT = to_int;
    CB_TO_FLOAT = to_float;
    CB_LIST_APPEND = list_append;
    CB_MAKE_CELL = make_cell;
    CB_GET_CELL = get_cell;
    CB_SET_CELL = set_cell;
    CB_FLAT_DATA_PTR = flat_data_ptr;
    CB_FLAT_LEN = flat_len;
    /// 組み込み関数を名前で呼ぶ（native_object_access_plan.md 1-3）。
    CB_CALL_BUILTIN = call_builtin;
    /// `obj::Trait.attr` の読み書き（VM の `GetTraitAttr` / `SetTraitAttr` と同じ `trait_access_evaled` /
    /// `trait_assign_evaled`・1-4）。
    CB_GET_TRAIT_ATTR = get_trait_attr;
    CB_ASSIGN_TRAIT_ATTR = assign_trait_attr;
    CB_BIND_VALUE = bind_value;
    CB_LET_FROM_NAME = let_from_name;
    CB_GET_ATTR_IC = get_attr_ic;
    CB_GET_FLOAT_FIELD_IC = get_float_field_ic;
    CB_GET_INT_FIELD_IC = get_int_field_ic;
    CB_ASSIGN_ATTR_IC = assign_attr_ic;
    CB_METHOD_GUARD = method_guard;
    CB_ASSIGN_INT_FIELD_IC = assign_int_field_ic;
    CB_ASSIGN_FLOAT_FIELD_IC = assign_float_field_ic;
    CB_CONSTRUCT = construct;
    CB_LEN = len;
    CB_STR_OF_INT = str_of_int;
    CB_CONSTRUCT_IC = construct_ic;
    CB_ITER_DROP = iter_drop;
    CB_MAKE_STR_IC = make_str_ic;
    CB_CALL_METHOD_IC = call_method_ic;
    CB_ASSIGN_PATH_IC = assign_path_ic;
    /// 作りたての一時値（copy_alloc_speed_plan.md 2-4）: 直後の生成・名前によるメソッド呼び出しの引数のフラグ（`set_fresh`）と、
    /// 直接呼び出しの `let self` / `let` 仮引数へ渡す作りたての値の複製（`copy_fresh`）。
    CB_SET_FRESH = set_fresh;
    CB_COPY_FRESH = copy_fresh;
    /// 読むだけの関数へ渡す `mut` の値（copy_alloc_speed_plan.md 4-4）: 直接呼び出しの複製を、呼ぶ関数が読むだけなら省く。
    CB_BORROW_OR_COPY = borrow_or_copy;
    /// ハンドルの指すインスタンスの先頭のブロックのポインタ（copy_alloc_speed_plan.md 8-2・8-3）: (ハンドル, クラスの表, セル) → ポインタか空。
    CB_INST_BLOCK = inst_block;
    /// 入れ子のレシーバ（`a.b.x` の `a.b`）の先頭のブロックのポインタ（8-7）: (親, 属性名, 長さ, IC のセル, クラスの表, セル) → ポインタか空。積まない。
    CB_ATTR_BLOCK = attr_block;
    /// 宣言の型どおりの戻り値を開ける（7-5）: (ハンドル, 0 = int / 1 = float, 表示名, 長さ) → 値（float はビット列）。違えば TypeError。
    CB_EXPECT_RET = expect_ret;
    /// 合成した `__init__` で作るインスタンスを、引数を格納する前の状態で作る（copy_alloc_speed_plan.md 7-11）:
    /// (セル, 照合のセル, クラスの名前, 長さ, クラスの表, 格納の順, 長さ, ポインタの書き込み先) → ハンドルか 0。
    CB_NEW_INSTANCE = new_instance;
    /// `for` の見出しで、保存点まで巻き戻してから次の要素（copy_alloc_speed_plan.md 7-15・`iter_next_at`）
    CB_ITER_NEXT_AT = iter_next_at;
    /// 数値のフィールドの複合代入を 1 回で: フィールドの値のポインタ（copy_alloc_speed_plan.md 7-16・`num_field_ptr`）
    CB_NUM_FIELD_PTR = num_field_ptr;
    /// 同じ親の入れ子のレシーバのポインタをまとめて（copy_alloc_speed_plan.md 7-18・`attr_blocks`）
    CB_ATTR_BLOCKS = attr_blocks;
    /// `for` の入口で要素を全部積み、ハンドルの配列のポインタと個数を返す（copy_alloc_speed_plan.md 7-20・`iter_begin`）
    CB_ITER_BEGIN = iter_begin;
    /// 静的な型が数の値のハンドルを取り出す（speed_plan.md 2-10・`expect_num`）
    CB_EXPECT_NUM = expect_num;
    /// 要素が数と分かっている添字（speed_plan.md 2-10・`subscript_num`）
    CB_SUBSCRIPT_NUM = subscript_num;
    /// `for x in <list[int] / list[float]>` の入口で、要素の数を並べる（speed_plan.md 2-10・`iter_begin_num`）
    CB_ITER_BEGIN_NUM = iter_begin_num;
    /// 比較・`in`・`===` の結果を 0 / 1 で返す（speed_plan.md 2-11・`cond_binop`）
    CB_COND_BINOP = cond_binop;
    /// `x is T` を 0 / 1 で返す（クラスごとの答えを箇所のセルに覚える・speed_plan.md 2-11・`is_type_ic`）
    CB_IS_TYPE_IC = is_type_ic;
    /// 番号で呼ぶ組み込み（speed_plan.md 2-13・`call_fast_builtin`）
    CB_CALL_FAST_BUILTIN = call_fast_builtin;
    /// `int(x)` / `float(x)` / `ord(x)` の数をボックスなしで（speed_plan.md 2-13・`num_of`）
    CB_NUM_OF = num_of;
    /// `str(<float>)`（speed_plan.md 2-13・`str_of_float`）
    CB_STR_OF_FLOAT = str_of_float;
    /// モジュールの大域の読み（箇所のセルにスロットの番号を覚える・speed_plan.md 2-14・`get_global_ic`）
    CB_GET_GLOBAL_IC = get_global_ic;
    /// 静的な型が数の大域の読み（speed_plan.md 2-14・`get_global_num`）
    CB_GET_GLOBAL_NUM = get_global_num;
    /// 番号で呼ぶ組み込みの値のメソッド（speed_plan.md 2-4・`call_method_fast`）
    CB_CALL_METHOD_FAST = call_method_fast;
    /// `xs.append(v)`（値を積まない・speed_plan.md 2-4・`list_push`）
    CB_LIST_PUSH = list_push;
    /// `xs.append(<数>)`（ボックスなし・speed_plan.md 2-4・`list_push_num`）
    CB_LIST_PUSH_NUM = list_push_num;
    /// 文字列の連結を 1 回で（speed_plan.md 2-2・`str_concat`）
    CB_STR_CONCAT = str_concat;
    /// 関数の値の typed 変種のポインタ（speed_plan.md 2-12・`fn_typed_ptr`）
    CB_FN_TYPED_PTR = fn_typed_ptr;
    /// `d["name"]` の数（ボックスなし・speed_plan.md 2-15・`subscript_lit_num`）
    CB_SUBSCRIPT_LIT_NUM = subscript_lit_num;
    /// ボックスなしのキーの添字（speed_plan.md 2-15・`subscript_key`）
    CB_SUBSCRIPT_KEY = subscript_key;
    /// ボックスなしのキーの `in`（speed_plan.md 2-15・`contains_key`）
    CB_CONTAINS_KEY = contains_key;
    /// enum のメンバーの読み（speed_plan.md 2-16・`enum_member_ic`）
    CB_ENUM_MEMBER_IC = enum_member_ic;
    /// enum のメンバーとの `==`（speed_plan.md 2-16・`eq_enum_member`）
    CB_EQ_ENUM_MEMBER = eq_enum_member;
    /// 数値のフィールドのスロットのポインタ（読み出し・speed_plan.md 2-5・`num_field_read_ptr`）
    CB_NUM_FIELD_READ_PTR = num_field_read_ptr;
    /// 数の引数をボックスに入れない生成（speed_plan.md 2-6・`construct_args`）
    CB_CONSTRUCT_ARGS = construct_args;
    /// 作りたての値の `obj.attr = v`（speed_plan.md 2-6・`assign_attr_fresh`）
    CB_ASSIGN_ATTR_FRESH = assign_attr_fresh;
    /// `obj[key] = v`（speed_plan.md 2-7・`set_item`）
    CB_SET_ITEM = set_item;
    /// 数の要素のポインタ（speed_plan.md 2-7・`elem_num_ptr`）
    CB_ELEM_NUM_PTR = elem_num_ptr;
    /// タプルの分解（speed_plan.md 2-20・`unpack`）
    CB_UNPACK = unpack;
    /// `for k, v in d.items()` の入口（speed_plan.md 2-20・`iter_begin_items`）
    CB_ITER_BEGIN_ITEMS = iter_begin_items;
    /// `obj[b:e:s]`（speed_plan.md 2-21・`subscript_slice`）
    CB_SUBSCRIPT_SLICE = subscript_slice;
    /// `obj[b:e:s] = v`（speed_plan.md 2-21・`set_slice`）
    CB_SET_SLICE = set_slice;
    /// リスト・タプル・set のリテラル（speed_plan.md 2-26・`make_seq`）
    CB_MAKE_SEQ = make_seq;
    /// インスタンスでない値の `raise <値>`（known_bugs.md #62・`raise_value`）。⚠ 裸の `raise` は実行時の表の [`CB_RERAISE`]（3-20 の ⅸ）。⚠ インスタンスの `raise <値>` は
    /// 実行時の表の [`CB_RAISE_AT`]（3-20 の ⅷ）
    CB_RAISE_VALUE = raise_value;
    /// 積まれたエラーを例外の値にして取り出す（speed_plan.md 2-23・`catch_exception`）
    CB_CATCH_EXCEPTION = catch_exception;
    /// `except E as e`（speed_plan.md 2-23・`exc_match`）
    CB_EXC_MATCH = exc_match;
    /// 文字列のリテラルを引数に持つ番号で呼ぶメソッド（speed_plan.md 2-29・`call_method_fast_lit`）
    CB_CALL_METHOD_FAST_LIT = call_method_fast_lit;
    /// CPython のオブジェクトから読んだ属性の値の照合（open_bugs.md の #21・`check_py_attr`）
    CB_CHECK_PY_ATTR = check_py_attr;
    /// `for x in <list[クラス]>` を要素を積まずに回る入口（object_memory_plan.md 3-1 の ⅱ の ⑤・`iter_begin_pinned`）
    CB_ITER_BEGIN_PINNED = iter_begin_pinned;
    CB_MAKE_SEQ_OF = make_seq_of;
    /// 生成の結果を引数にした生成（object_memory_plan.md 3-1 の ⅳ の ①・`construct_args_built`）
    CB_CONSTRUCT_ARGS_BUILT = construct_args_built;
    /// 生成コードがポインタへ書かない引数の格納（3-1 の ⅳ の ②・`init_slots`）
    CB_INIT_SLOTS = init_slots;
    /// スロットのポインタで受け渡す `list` / `str`（object_memory_plan.md 3-1 の ⅴ の ①）: `<obj>.<f>.append(<数>)`
    CB_LIST_PUSH_NUM_AT = list_push_num_at;
    /// `<obj>.<f>.append(<値>)`
    CB_LIST_PUSH_AT = list_push_at;
    /// `for x in <obj>.<f>`（数の配列）の入口
    CB_ITER_BEGIN_NUM_AT = iter_begin_num_at;
    /// 部分の種類 4（`str` のスロットのポインタ）を使う連結（`str_concat` と同じ関数）
    CB_STR_CONCAT_AT = str_concat_at;
    /// スロットのポインタで入る `for`（object_memory_plan.md 3-1 の ⅴ の ②）: ピン留めのスロットで回る入口（`iter_begin_pinned` の版）
    CB_ITER_BEGIN_PINNED_AT = iter_begin_pinned_at;
    /// 要素を積む入口（`iter_begin` の版）
    CB_ITER_BEGIN_AT = iter_begin_at;
    CB_OBJ_TO_HANDLE = obj_to_handle;
    CB_HANDLE_OBJ = handle_obj;
    /// 生成をアリーナに積まない（object_memory_plan.md 3-10 の ⅰ・`expr/calls.rs` の `emit_slot_construct`）: 持っているポインタで作る
    /// （`new_instance` の版）・ポインタの版の残りの格納（`init_slots` の版）・持っているポインタの参照をアリーナへ移す
    CB_ALLOC_INSTANCE = alloc_instance;
    CB_INIT_SLOTS_AT = init_slots_at;
    CB_OBJ_GIVE_HANDLE = obj_give_handle;
    /// 作りたてのインスタンスをポインタのままリストへ移す（object_memory_plan.md 3-10 の ⅴ・`expr/methods.rs` の `emit_list_push_owned`）
    CB_LIST_PUSH_OWNED = list_push_owned;
    CB_STR_CONCAT_INTO_H = str_concat_into_h;
    /// `str` の領域の値のハンドル（同上）
    CB_STR_SLOT_HANDLE = str_slot_handle;
    /// 文字列を借りて `str` の領域へ写す（3-13 の ⅱ・`str_locals.rs` の仮引数）
    CB_STR_BORROW = str_borrow;
    /// `str` の領域の値をアリーナへ移す（3-13 の ⅲ・`str_returns.rs` の包み）
    CB_STR_SLOT_GIVE = str_slot_give;
    /// 値の配列を詰めて作る辞書のリテラル（3-3 の ⅳ）
    CB_MAKE_DICT_OF = make_dict_of;
    CB_STR_CHAR_INTO_H = str_char_into_h;
    CB_STR_CHAR_AT = str_char_at;
    /// `s.add(<int>)`（数をボックスに入れず何も積まない・object_memory_plan.md 3-14 の ⅸ・`set_add_num`）
    CB_SET_ADD_NUM = set_add_num;
    /// 一時の `str` の領域の文字列を `set[str]` / `list[str]` へ足す（積まない・object_memory_plan.md 3-14 の ⅹ・`push_text`）
    CB_PUSH_TEXT = push_text;
    /// 再代入のコピー（新しい値・代入先の今の値 → 束縛するハンドル・open_bugs.md #75・`reassign_value`）
    CB_REASSIGN_VALUE = reassign_value;
    /// タグ付きの 16 バイトの値をアリーナへ積む（ハンドル・object_memory_plan.md 3-27 の ⅳ・`tagged_handle`）
    CB_TAGGED_HANDLE = tagged_handle;
    /// ハンドルの値のタグと中身を 16 バイトへ書く（借りる・object_memory_plan.md 3-27 の ⅸ・`handle_tagged`）
    CB_HANDLE_TAGGED = handle_tagged;
    /// 引数の可変性つきの関数の値の呼び出し（full_compile_plan.md 2-2・`call_fn_let`）
    CB_CALL_FN_LET = call_fn_let;
    /// モジュールの最上位の変数の置き場の先頭（full_compile_plan.md 5-2・`globals_block`）
    CB_GLOBALS_BLOCK = globals_block;
    /// 最上位の変数への代入（同・`store_global`）
    CB_STORE_GLOBAL = store_global;
    /// 最上位の変数の `freeze`（同・`freeze_global`）
    CB_FREEZE_GLOBAL = freeze_global;
    /// 最上位の文を 1 つ走らせる（同 5-3・`module_stmt`。初期化関数だけが呼ぶ・`module_init.rs`）
    CB_MODULE_STMT = module_stmt;
    /// 外部言語の関数なら戻り値を照合する、関数の値の呼び出し（同 5-4・`call_fn_checked`）
    CB_CALL_FN_CHECKED = call_fn_checked;
    /// 捕まえた `mut` の変数のセルを作る（同 5-5・`cell_new`）・値を代入する（`store_cell`）
    CB_CELL_NEW = cell_new;
    CB_STORE_CELL = store_cell;
    /// 捕まえた変数の今の値のハンドル（同 5-5・`cell_handle`）
    CB_CELL_HANDLE = cell_handle;
    /// `static mut` のセルを引く（同 5-5・`static_cell`。まだ無ければ空）・初期値で作る（`static_create`）
    CB_STATIC_CELL = static_cell;
    CB_STATIC_CREATE = static_create;
    /// 入れ子の関数の値を作る（同 5-5・`make_fn`）・続けて定義した組を繋ぐ（`link_fns`）
    CB_MAKE_FN = make_fn;
    CB_LINK_FNS = link_fns;
    /// 書き直した形（full_compile_plan.md 5-6・`forms.rs`）: 値の形・呼び出しの形
    CB_VALUE_FORM = value_form;
    CB_CALL_FORM = call_form;
    /// `async` のタスクを登録する（full_compile_plan.md 5-7・`tasks.rs`・`async_submit`）
    CB_ASYNC_SUBMIT = async_submit;
    /// import したモジュールの関数（full_compile_plan.md 5-8・`extern_fns.rs`）: typed の入口を引く（`extern_typed`）・呼ぶ（`call_extern`）
    CB_EXTERN_TYPED = extern_typed;
    CB_CALL_EXTERN = call_extern;
    /// `mut` でない仮引数が Python のオブジェクトを受けていれば `TypeError`（open_bugs.md #121・`py_params.rs`・`check_param`）
    CB_CHECK_PARAM = check_param;
    /// 変数に入れ直す前の値のスロットを空にする（open_bugs.md の #171・`py_temps.rs`・`drop_slot`）
    CB_DROP_SLOT = drop_slot;
}

table_entries! {
    RuntimeEntry, ArRuntime, RT_BASE;
    /// エラーか `raise` した例外が積まれているか（`exc_pending`）。コールバックの失敗の戻り値が正しい値とも重なるとき（[`CbFail::Num`] など）に確かめる
    CB_EXC_PENDING = exc_pending;
    /// 割る数が 0 だったときの `ZeroDivisionError` を積む（known_bugs.md #43・`zero_div`）
    CB_ZERO_DIV = zero_div;
    /// int の演算の結果が 64 bit に入らなかったときの `OverflowError` を積む（open_bugs.md の #22・`int_overflow`）
    CB_INT_OVERFLOW = int_overflow;
    /// typed 変種の例外を積む（speed_plan.md 2-12・`typed_error`）
    CB_TYPED_ERROR = typed_error;
    /// 参照カウントの低速パス（ポインタ, 種類, 増減）・ポインタからハンドル・ハンドルから借りたポインタ（object_memory_plan.md 3-9・`owned.rs`）
    CB_OBJ_RC_SLOW = obj_rc_slow;
    /// 空の `list` を持っているポインタで作る（object_memory_plan.md 3-11・`owned_lists.rs`）
    CB_ALLOC_LIST = alloc_list;
    /// 格納のコピーをポインタで作る（object_memory_plan.md 3-10 の ⅺ・`owned_stores.rs`）
    CB_COPY_FOR_STORE = copy_for_store;
    /// 生成の引数の数の `list` のローカルのコピーをポインタで作る（3-14 の ⅲ・`expr/calls.rs` の `emit_slot_construct`）
    CB_COPY_NUM_LIST = copy_num_list;
    /// 連結を `str` の領域へ書く（object_memory_plan.md 3-13・`str_locals.rs`）。部分にハンドルを含むときは `CB_STR_CONCAT_INTO_H`（同じ関数）
    CB_STR_CONCAT_INTO = str_concat_into;
    /// `str` の添字（3-3 の ⅵ・`str_locals.rs`）: 領域から領域へ・ハンドルから領域へ・領域からハンドルへ
    CB_STR_CHAR_INTO = str_char_into;
    /// 文字列の中身の `int(..)`（3-13 の ⅳ・`str_views.rs`）
    CB_INT_OF_TEXT = int_of_text;
    /// 辞書のキーのハッシュの種のポインタ（3-3 の ⅳ・`coll_inline.rs` の `@_ar_dict_find`）
    CB_KEY_SEEDS = key_seeds;
    /// データのポインタ（関数ではない・7-7）: 走っているタスクの数・`__copy__` を持つクラスのフラグ（実行時の表・3-18）。
    CB_LIVE_TASKS = live_tasks;
    CB_COPY_HOOKS = copy_hooks;
    /// 型記述子だけでインスタンスを作る（object_memory_plan.md 3-19 の ⅳ・`expr/calls.rs` の `emit_alloc_instance`）: 照合のセルが型記述子を覚えて
    /// いなければ null（[`CB_ALLOC_INSTANCE`] へ回る）
    CB_ALLOC_INSTANCE_DESC = alloc_instance_desc;
    /// 例外の処理を抜ける（speed_plan.md 2-23・`end_handling`）
    CB_END_HANDLING = end_handling;
    /// インスタンスの `raise <値>`: 借りたポインタから、送出した場で例外を組んで積む（`raise_at`・送出の箇所は DLL の定数 `ArRaiseSite`）
    CB_RAISE_AT = raise_at;
    /// `except` の入口: 積まれたエラーを今処理している例外にする（0）か、インタープリターの経路（`catch_exception`）へ回す（1）（`catch_pending`）
    CB_CATCH_PENDING = catch_pending; // object_memory_plan.md 3-20 の ⅸ
    /// `except E` を、コンパイル時に決めた型記述子と今処理している例外で照らす（`handled_is`・3-20 の ⅴ / ⅸ・`stmt.rs` の `gen_try_except`）
    CB_HANDLED_IS = handled_is;
    /// 今処理している例外のインスタンスの借りたポインタ（`handled_addr`・`as e` と名前での照合のハンドルを作る）
    CB_HANDLED_ADDR = handled_addr; // 3-20 の ⅸ
    /// 裸の `raise`: 今処理している例外を積み直す（`reraise`）
    CB_RERAISE = reraise;
    CB_DROP_TAGGED = drop_tagged; // タグ付きのエントリの前の値を捨てる・3-21 の ⅷ
    /// 文字列のリテラルを `str` の領域へ書く（ボックスは箇所ごとに使い回す・3-21 の ⅹ）
    CB_STR_LIT_INTO = str_lit_into;
    /// 数・真偽値・`None`・リテラルの `str` から `list` / タプル / `dict` を作ってタグ付きの 16 バイトへ置く（3-21 の ⅻ）
    CB_TAGGED_OF = tagged_of;
    /// 空の `str` のボックスを作る（生成コードの連結 `@_ar_concat_into` の確保・3-22 の ⅰ）
    CB_TEXT_ALLOC = text_alloc;
    /// データのスロット（関数のポインタ・3-23 の ⅰ）: ボックスを確保する関数（exe の mimalloc の `mi_malloc`）か空。`ar_init_runtime` が `@_rt_malloc` へ写す
    CB_OBJ_MALLOC = obj_malloc;
    /// データのスロット（関数のポインタ・3-23 の ⅰ）: ボックスを放す関数（`mi_free`）か空。`ar_init_runtime` が `@_rt_free` へ写す
    CB_OBJ_FREE = obj_free;
    /// () → 組み込みの `list` の型記述子のポインタ（3-23 の ⅴ）。`ar_init_runtime` が 1 度だけ呼んで `@_rt_list_desc` へ書く
    CB_LIST_DESC = list_desc;
    /// (インスタンスのポインタ) → `let self` のレシーバのコピーの持っているポインタか空（3-24 の ⅱ・[`GenCtx::copy_for_let`] のポインタの経路）
    CB_COPY_LET_SELF = copy_let_self;
    /// (ポインタで持つ `list[str]` の領域, `str` の領域) → 足したか（3-24 の ⅹⅳ・[`GenCtx::gen_addr_text_list_append`]）
    CB_LIST_PUSH_TEXT = list_push_text;
    /// (ポインタで持つ `list` の領域) → 長さか -1（3-24 の ⅹⅳ）
    CB_LIST_LEN = list_len;
    /// (`set[int]` のブロックの借りたポインタを持つ領域, 整数) → 足したか（3-24 の ⅹⅴ・`dict_inline.rs` の [`GenCtx::set_addr_slot`]）
    CB_SET_ADD_NUM_AT = set_add_num_at;
    /// (`set[str]` のブロックの借りたポインタを持つ領域, `str` の領域) → 足したか（3-24 の ⅹⅴ）
    CB_SET_ADD_TEXT_AT = set_add_text_at;
    /// (種類 0 = `dict`・1 = `set`, 値の配列の種類) → 空のブロックの持っているポインタ（3-27 の ⅴ・`owned_dicts.rs`）
    CB_ALLOC_COLL = alloc_coll;
    /// (ポインタで持つ `dict` の領域, 生のキー, 値の種類, ビット) → 書く（無いキーは足す・3-27 の ⅴ）
    CB_DICT_PUT_AT = dict_put_at;
    /// (ポインタで持つ `dict` / `set` の領域, `set` か, 生のキー) → 位置・-1・-2（3-27 の ⅴ）
    CB_COLL_FIND_AT = coll_find_at;
    /// (ポインタで持つ `set` の領域, 生のキー) → 足す（3-27 の ⅴ）
    CB_SET_ADD_AT = set_add_at;
    /// (ポインタで持つ `dict` / `set` の領域, `set` か) → 要素の数（3-27 の ⅴ）
    CB_COLL_LEN_AT = coll_len_at;
    /// (枠の箇所 `ArRaiseSite`) → 積まれたエラーのエラースタックへ枠を足す（object_memory_plan.md 4-2 の ⅰ・[`GenCtx::push_frame_at`]）
    CB_PUSH_FRAME = push_frame;
    /// (捕まえた `mut` の変数のセルか空) → 持っている参照を手放す（full_compile_plan.md 5-5）
    CB_CELL_DROP = cell_drop;
    /// `double` → 立方根（Windows 以外・full_compile_plan.md 7-2・[`GenCtx::call_pure_rt`]）
    CB_CBRT = cbrt;
}

/// 実行時の表（`ArRuntime`・object_memory_plan.md D-18・3-18）のエントリの通し番号の基。生成コードのエントリの番号は 1 つの番号の配列で、
/// `RT_BASE` 未満はインタープリターの表（`%ArCallbacks`・`@CB`）のエントリ、`RT_BASE + k` は実行時の表（`%ArRuntime`・`@RT`）のエントリ k。
/// 表を選んでポインタを引くのは [`cb_gep`]、IR の行から番号へ戻すのは [`cb_field_of_gep`]。
pub(crate) const RT_BASE: usize = crate::arc_format::CALLBACK_TABLE_LEN as usize;

/// テスト用: 実行時の表のエントリを引く行（`getelementptr inbounds %ArRuntime, ptr X, i32 0, i32 k`）を、通し番号の
/// `getelementptr inbounds %ArCallbacks, ptr X, i32 0, i32 {RT_BASE + k}` に読み替えた IR（テストはエントリを通し番号の定数 `CB_*` で照らす・3-18）。
/// ⚠ 実際の形（`%ArRuntime`）は `cb_census` と `module_compiler` のテストが照らす。
#[cfg(test)]
pub(super) fn flat_cb_ir(ir: &str) -> String {
    let mut out = String::with_capacity(ir.len());
    for line in ir.split_inclusive('\n') {
        match cb_field_of_gep(line) {
            Some((_, Some(n))) if n >= RT_BASE => {
                let at = line.find("getelementptr inbounds %ArRuntime, ptr ").expect("runtime lookup");
                let head = &line[..at];
                let rest = &line[at + "getelementptr inbounds %ArRuntime, ptr ".len()..];
                let base = rest.split(',').next().unwrap_or("");
                let nl = if line.ends_with('\n') { "\n" } else { "" };
                out.push_str(&format!("{head}getelementptr inbounds %ArCallbacks, ptr {base}, i32 0, i32 {n}{nl}"));
            }
            _ => out.push_str(line),
        }
    }
    out
}

/// スロットの通し番号の数（両方の表のエントリの数の和）。`AR_CB_COUNT` の回数の表の長さ（`cb_census::cb_count_instrument` / `crate::cb_count`）。
pub(crate) const CB_COUNT_LEN: usize = RT_BASE + crate::arc_format::RUNTIME_TABLE_LEN as usize;

/// 実行時の表のデータのエントリと、`ar_init_runtime` がそのポインタを写しておくモジュールの大域（[`tables_ir`]・3-22 の ⅱ）。
/// どれもプロセスで 1 つの大域のポインタか、exe の確保と解放の関数（空のことがある・object_memory_plan.md D-25）なので、本体は表を引かずに大域から読む（`GenCtx::load_cb_data`）。
pub(super) const RT_DATA_GLOBALS: [(usize, &str); 4] = [
    (CB_LIVE_TASKS, "@_rt_live_tasks"),
    (CB_COPY_HOOKS, "@_rt_copy_hooks"),
    (CB_OBJ_MALLOC, "@_rt_malloc"),
    (CB_OBJ_FREE, "@_rt_free"),
];

/// スロット `field` を引く `getelementptr` の (表の型, 表のポインタの大域, 表の中の位置)。
pub(super) fn cb_gep(field: usize) -> (&'static str, &'static str, usize) {
    if field >= RT_BASE {
        ("%ArRuntime", "@RT", field - RT_BASE)
    } else {
        ("%ArCallbacks", "@CB", field)
    }
}

/// IR の行がエントリのポインタの `getelementptr inbounds %ArCallbacks, ptr .., i32 0, i32 N`（実行時の表は `%ArRuntime`）なら、
/// その行の (`=` の左のレジスタか空, スロットの通し番号)。番号を読めなければ `Some((.., None))`、スロットを引く行でなければ `None`。
pub(crate) fn cb_field_of_gep(line: &str) -> Option<(&str, Option<usize>)> {
    for (ty, base) in [("%ArCallbacks", 0), ("%ArRuntime", RT_BASE)] {
        let pat = format!("getelementptr inbounds {ty}, ptr ");
        let Some(at) = line.find(&pat) else { continue };
        let dst = line[..at].trim().strip_suffix('=').map(str::trim).unwrap_or("");
        let n = line[at + pat.len()..].rsplit_once(", i32 ").and_then(|(_, n)| n.trim().parse::<usize>().ok());
        return Some((dst, n.map(|n| n + base)));
    }
    None
}

/// 利用者の関数を呼びうる、呼び出しの式のコールバックか: 失敗したときにエラースタックへ足す枠の位置は、文ではなく呼び出しの位置
/// （VM の `vm_call_failed` と同じ・`GenCtx::check_cb_error`）。
pub(super) fn cb_is_call(field: usize) -> bool {
    matches!(
        field,
        CB_CALL_FN | CB_CALL_FN_LET | CB_CALL_FN_CHECKED | CB_CALL_EXTERN | CB_CALL_METHOD_IC | CB_CONSTRUCT | CB_CONSTRUCT_IC | CB_CONSTRUCT_ARGS | CB_CONSTRUCT_ARGS_BUILT | CB_CALL_FORM
    )
}

/// 失敗したコールバックが返すハンドル（`interpreter::native_api::TL_EXCEPTION` と同じ値。正しいハンドルは負にならない）。
pub(super) const TL_EXCEPTION: i64 = -2;

/// コールバックが失敗（エラーを積んだこと）を戻り値で伝える約束（[`cb_fail`]・実行時の側は `callbacks/status.rs`・object_memory_plan.md 4-3 の ⅰ）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CbFail {
    /// エラーを積まない（ボックスを作る・保存点・ポインタ・確かめるだけのもの）。
    Never,
    /// 必ず送出する。呼ぶ側が確かめずに抜ける。
    Always,
    /// 負（`i32`）なら失敗。
    Flag,
    /// `-2`（`TL_EXCEPTION`）なら失敗（ハンドル・長さ）。
    Handle,
    /// 0 なら失敗（イテレータのハンドル）。
    Iter,
    /// `-2` なら、正しい値かもしれないので `CB_EXC_PENDING` で確かめる（生の `int`）。
    Num,
    /// `-1.0` なら、同じく確かめる（生の `float`）。
    Float,
    /// null なら、同じく確かめる（ポインタ）。
    Addr,
}

/// コールバック `field` の失敗の伝え方（生成コードが呼んだ直後に戻り値を確かめる・[`GenCtx::check_cb_error`]）。
///
/// 例: `cb_fail(CB_BINOP)` は `CbFail::Handle`（`%h = call i64 ..` の後の `icmp eq i64 %h, -2`）
pub(super) fn cb_fail(field: usize) -> CbFail {
    use CbFail::*;
    match field {
        CB_MAKE_INT | CB_MAKE_FLOAT | CB_MAKE_STR | CB_MAKE_STR_IC | CB_MAKE_LIST | CB_MAKE_TUPLE | CB_ARENA_SAVE | CB_ARENA_COMPACT
            | CB_COMPACT_MANY | CB_DROP_SLOT | CB_MAKE_CELL | CB_GET_CELL | CB_SET_CELL | CB_METHOD_GUARD
            | CB_SET_FRESH | CB_INST_BLOCK | CB_ATTR_BLOCK | CB_ATTR_BLOCKS | CB_NUM_FIELD_PTR | CB_NUM_FIELD_READ_PTR | CB_NEW_INSTANCE
            | CB_ELEM_NUM_PTR | CB_ITER_DROP | CB_EXC_PENDING | CB_CATCH_EXCEPTION | CB_EXC_MATCH | CB_CATCH_PENDING | CB_HANDLED_IS | CB_HANDLED_ADDR | CB_END_HANDLING | CB_STR_OF_INT | CB_STR_OF_FLOAT | CB_FN_TYPED_PTR | CB_LIST_APPEND
            | CB_OBJ_RC_SLOW | CB_OBJ_TO_HANDLE | CB_TAGGED_HANDLE | CB_HANDLE_TAGGED | CB_HANDLE_OBJ | CB_ALLOC_INSTANCE | CB_ALLOC_INSTANCE_DESC | CB_OBJ_GIVE_HANDLE
            // 止まった理由は初期化関数の引数の先（`ModuleRun`）が持ち、スレッドの状態には積まない（full_compile_plan.md 5-3）
            | CB_MODULE_STMT
            // 引けなければ「無い」を返す（続く `CB_CALL_EXTERN` がエラーにする・5-8）
            | CB_EXTERN_TYPED
            | CB_CBRT | CB_CELL_NEW | CB_CELL_DROP | CB_CELL_HANDLE | CB_STATIC_CELL | CB_LINK_FNS
            // 部分が定数・数・`str` のスロットや領域だけの連結（3-13 の ⅰ・文字列でない値が来ない）
            | CB_STR_CONCAT_INTO
            // 前の値を捨てるだけ（3-21 の ⅷ）
            | CB_DROP_TAGGED
            // 積まれたエラーへ枠を足すだけ（4-2 の ⅰ）
            | CB_PUSH_FRAME
            // 文字列のリテラルを領域へ書くだけ（3-21 の ⅹ）
            | CB_STR_LIT_INTO
            // 空のボックスを作るだけ（3-22 の ⅰ）
            | CB_TEXT_ALLOC
            // ポインタで持つ `list` へ文字列を足す・長さを読むだけ（3-24 の ⅹⅳ・足せなければ呼ぶ側が従来の経路へ回る）
            | CB_LIST_PUSH_TEXT | CB_LIST_LEN
            // `set` へ数・文字列を足すだけ（3-24 の ⅹⅴ・足せなければ呼ぶ側が従来の経路へ回る）
            | CB_SET_ADD_NUM_AT | CB_SET_ADD_TEXT_AT
            // ポインタで持つ `dict` / `set` を作る・引くだけ（3-27 の ⅴ）
            | CB_ALLOC_COLL | CB_COLL_FIND_AT
            // 先に積まれたエラーがあるときに空を返すだけ（生成コードはエラーの後を走らない・4-3 の ⅰ）
            | CB_ALLOC_LIST | CB_COPY_FOR_STORE | CB_COPY_LET_SELF | CB_KEY_SEEDS | CB_STR_SLOT_HANDLE
            | CB_STR_SLOT_GIVE | CB_FLAT_DATA_PTR | CB_FLAT_LEN
            // 組み込みの `list` の型記述子のポインタを返すだけ（`ar_init_runtime` だけが呼ぶ）
            | CB_LIST_DESC => Never,
        CB_RAISE_VALUE | CB_RAISE_AT | CB_RERAISE | CB_ZERO_DIV | CB_TYPED_ERROR | CB_INT_OVERFLOW => Always,
        CB_IS_TRUTHY | CB_ASSIGN_TRAIT_ATTR | CB_ASSIGN_ATTR_IC | CB_ASSIGN_INT_FIELD_IC | CB_ASSIGN_FLOAT_FIELD_IC | CB_ASSIGN_PATH_IC
            | CB_COND_BINOP | CB_IS_TYPE_IC | CB_LIST_PUSH | CB_LIST_PUSH_NUM | CB_CONTAINS_KEY | CB_EQ_ENUM_MEMBER | CB_ASSIGN_ATTR_FRESH
            | CB_SET_ITEM | CB_UNPACK | CB_SET_SLICE | CB_INIT_SLOTS | CB_LIST_PUSH_NUM_AT | CB_LIST_PUSH_AT | CB_INIT_SLOTS_AT | CB_LIST_PUSH_OWNED
            | CB_STR_CONCAT_INTO_H | CB_STR_BORROW | CB_STR_CHAR_INTO_H | CB_SET_ADD_NUM | CB_PUSH_TEXT | CB_STR_CHAR_INTO | CB_TAGGED_OF
            | CB_DICT_PUT_AT | CB_SET_ADD_AT | CB_STORE_GLOBAL | CB_STORE_CELL | CB_FREEZE_GLOBAL | CB_ASYNC_SUBMIT | CB_CHECK_PARAM => Flag,
        CB_MAKE_FN | CB_VALUE_FORM | CB_CALL_FORM | CB_MAKE_DICT | CB_BINOP | CB_UNOP | CB_CALL_FN | CB_CALL_FN_LET | CB_CALL_FN_CHECKED | CB_CALL_EXTERN | CB_SUBSCRIPT | CB_CALL_BUILTIN | CB_GET_TRAIT_ATTR
            | CB_BIND_VALUE | CB_LET_FROM_NAME | CB_GET_ATTR_IC | CB_CONSTRUCT | CB_LEN | CB_CONSTRUCT_IC | CB_CALL_METHOD_IC | CB_COPY_FRESH
            | CB_BORROW_OR_COPY | CB_ITER_NEXT_AT | CB_CALL_FAST_BUILTIN | CB_GET_GLOBAL_IC | CB_CALL_METHOD_FAST | CB_STR_CONCAT | CB_SUBSCRIPT_KEY
            | CB_ENUM_MEMBER_IC | CB_CONSTRUCT_ARGS | CB_SUBSCRIPT_SLICE | CB_MAKE_SEQ | CB_CALL_METHOD_FAST_LIT | CB_CHECK_PY_ATTR | CB_MAKE_SEQ_OF
            | CB_CONSTRUCT_ARGS_BUILT | CB_STR_CONCAT_AT | CB_MAKE_DICT_OF | CB_STR_CHAR_AT | CB_REASSIGN_VALUE | CB_COLL_LEN_AT => Handle,
        CB_ITER_BEGIN | CB_ITER_BEGIN_NUM | CB_ITER_BEGIN_ITEMS | CB_ITER_BEGIN_PINNED | CB_ITER_BEGIN_NUM_AT | CB_ITER_BEGIN_PINNED_AT
            | CB_ITER_BEGIN_AT => Iter,
        CB_TO_INT | CB_GET_INT_FIELD_IC | CB_EXPECT_RET | CB_EXPECT_NUM | CB_SUBSCRIPT_NUM | CB_NUM_OF | CB_GET_GLOBAL_NUM | CB_SUBSCRIPT_LIT_NUM
            | CB_INT_OF_TEXT => Num,
        CB_TO_FLOAT | CB_GET_FLOAT_FIELD_IC => Float,
        CB_COPY_NUM_LIST | CB_GLOBALS_BLOCK | CB_STATIC_CREATE => Addr,
        other => unreachable!("generated code does not call callback {other}"),
    }
}

/// Returns (return_type_str, param_types_str) for a callback field.
pub(super) fn cb_sig(field: usize) -> (&'static str, &'static str) {
    match field {
        CB_MAKE_INT      => ("i64",    "i64"),
        CB_MAKE_FLOAT    => ("i64",    "double"),
        CB_MAKE_STR      => ("i64",    "ptr, i32"),
        CB_MAKE_LIST     => ("i64",    "ptr, i32"),
        CB_MAKE_TUPLE    => ("i64",    "ptr, i32"),
        CB_MAKE_DICT     => ("i64",    "ptr, ptr, i32"),
        CB_IS_TRUTHY     => ("i32",    "i64"),
        CB_BINOP         => ("i64",    "i32, i64, i64"),
        CB_UNOP          => ("i64",    "i32, i64"),
        CB_CALL_FN       => ("i64",    "i64, ptr, i32"),
        CB_CALL_FN_LET   => ("i64",    "i64, ptr, i32, i32"),
        CB_CALL_FN_CHECKED => ("i64",  "i64, ptr, i32, i32, ptr, i32"),
        CB_EXTERN_TYPED  => ("i64",    "ptr, i64"),
        CB_CALL_EXTERN   => ("i64",    "ptr, ptr, i32, i32"),
        CB_GLOBALS_BLOCK => ("ptr",    "ptr"),
        CB_STORE_GLOBAL  => ("i32",    "ptr, ptr, i32, i64, i64, i32"),
        CB_CELL_NEW      => ("ptr",    "i64"),
        CB_CELL_DROP     => ("void",   "ptr"),
        CB_CBRT          => ("double", "double"),
        CB_CELL_HANDLE   => ("i64",    "ptr"),
        CB_STORE_CELL    => ("i32",    "ptr, i64, i64, i32"),
        CB_STATIC_CELL   => ("ptr",    "ptr, i32, i32, i32"),
        CB_STATIC_CREATE => ("ptr",    "ptr, i32, i32, i32, i64"),
        CB_MAKE_FN       => ("i64",    "ptr, ptr, i32, i64"),
        CB_LINK_FNS      => ("void",   "ptr, i32"),
        CB_VALUE_FORM | CB_CALL_FORM => ("i64", "i32, i32, ptr, i32, ptr, i32, i32, i32"),
        CB_FREEZE_GLOBAL => ("i32",    "ptr, i32"),
        CB_ASYNC_SUBMIT  => ("i32",    "ptr, i64, ptr, i32"),
        CB_MODULE_STMT   => ("i32",    "ptr, i32, ptr, i32, ptr, i32"),
        CB_SUBSCRIPT     => ("i64",    "i64, i64"),
        CB_ARENA_SAVE    => ("i64",    ""),
        CB_ARENA_COMPACT => ("i64",    "i64, i64"),
        CB_COMPACT_MANY  => ("void",   "ptr, i32, i64, ptr"),
        CB_DROP_SLOT     => ("void",   "i64, ptr, i32"),
        CB_TO_INT        => ("i64",    "i64"),
        CB_TO_FLOAT      => ("double", "i64"),
        CB_LIST_APPEND   => ("i64",    "i64, i64"),
        CB_MAKE_CELL     => ("i64",    "i64"),
        CB_GET_CELL      => ("i64",    "i64"),
        CB_SET_CELL      => ("void",   "i64, i64"),
        CB_FLAT_DATA_PTR    => ("i64",    "i64"),
        CB_FLAT_LEN         => ("i64",    "i64"),
        CB_CALL_BUILTIN     => ("i64",    "ptr, i32, ptr, i32"),
        CB_GET_TRAIT_ATTR   => ("i64",    "i64, ptr, i32, ptr, i32"),
        CB_ASSIGN_TRAIT_ATTR => ("i32",  "i64, ptr, i32, ptr, i32, i64"),
        CB_BIND_VALUE       => ("i64",    "i32, i64"),
        CB_LET_FROM_NAME    => ("i64",    "ptr, i32, i64"),
        CB_GET_ATTR_IC      => ("i64",    "i64, ptr, i32, ptr"),
        CB_GET_FLOAT_FIELD_IC => ("double", "i64, ptr, i32, ptr"),
        CB_GET_INT_FIELD_IC => ("i64",    "i64, ptr, i32, ptr"),
        CB_ASSIGN_ATTR_IC   => ("i32",   "i64, ptr, i32, i64, ptr"),
        CB_METHOD_GUARD     => ("i32",    "i64, ptr, i32, ptr, i32"),
        CB_ASSIGN_INT_FIELD_IC   => ("i32", "i64, ptr, i32, i64, ptr"),
        CB_ASSIGN_FLOAT_FIELD_IC => ("i32", "i64, ptr, i32, double, ptr"),
        CB_CONSTRUCT        => ("i64",    "ptr, i32, ptr, i32, i32"),
        CB_LEN              => ("i64",    "i64"),
        CB_STR_OF_INT       => ("i64",    "i64"),
        CB_CONSTRUCT_IC     => ("i64",    "ptr, ptr, i32, ptr, i32, i32"),
        CB_ITER_DROP        => ("void",   "i64"),
        CB_MAKE_STR_IC      => ("i64",    "ptr, ptr, i32"),
        CB_CALL_METHOD_IC   => ("i64",    "ptr, i64, ptr, i32, ptr, i32, i32, ptr, i32"),
        CB_ASSIGN_PATH_IC   => ("i32",   "i64, ptr, i32, i32, i64"),
        CB_SET_FRESH        => ("void",   "i32"),
        CB_COPY_FRESH       => ("i64",    "i64, i32"),
        CB_BORROW_OR_COPY   => ("i64",    "i64, i32, ptr, i32, ptr"),
        CB_INST_BLOCK       => ("ptr",    "i64, ptr, ptr"),
        CB_ATTR_BLOCK       => ("ptr",    "i64, ptr, i32, ptr, ptr, ptr"),
        CB_EXPECT_RET       => ("i64",    "i64, i32, ptr, i32"),
        CB_NEW_INSTANCE     => ("i64",    "ptr, ptr, ptr, i32, ptr, ptr, i32, ptr"),
        CB_ITER_NEXT_AT     => ("i64",    "i64, i64"),
        CB_NUM_FIELD_PTR    => ("ptr",    "i64, ptr, i32, ptr, i32"),
        CB_ATTR_BLOCKS      => ("void",   "i64, i32, ptr, ptr"),
        CB_ITER_BEGIN       => ("i64",    "i64, ptr"),
        CB_ITER_BEGIN_PINNED => ("i64",   "i64, ptr, ptr, ptr"),
        CB_MAKE_SEQ_OF      => ("i64",    "i32, ptr, i32, i32, i32"),
        CB_CONSTRUCT_ARGS_BUILT => ("i64", "ptr, ptr, i32, ptr, i32, i32, i32, i32"),
        CB_INIT_SLOTS       => ("i32",    "i64, ptr, i32, i32, i32, i32, i32"),
        CB_LIST_PUSH_NUM_AT => ("i32",   "ptr, i64, i64, i32"),
        CB_LIST_PUSH_AT     => ("i32",   "ptr, i64, i64, i32"),
        CB_ITER_BEGIN_NUM_AT => ("i64",   "ptr, i64, i32, ptr"),
        CB_STR_CONCAT_AT    => ("i64",    "i64, ptr, i32"),
        CB_ITER_BEGIN_PINNED_AT => ("i64", "ptr, i64, ptr, ptr, ptr"),
        CB_ITER_BEGIN_AT    => ("i64",    "ptr, i64, ptr"),
        CB_OBJ_RC_SLOW      => ("void",   "ptr, i32, i32"),
        CB_OBJ_TO_HANDLE    => ("i64",    "ptr, i32"),
        CB_HANDLE_OBJ       => ("ptr",    "i64, i32"),
        CB_ALLOC_INSTANCE   => ("ptr",    "ptr, ptr, ptr, i32, ptr, ptr, i32"),
        CB_ALLOC_INSTANCE_DESC => ("ptr", "ptr, ptr, i64"),
        CB_INIT_SLOTS_AT    => ("i32",    "ptr, ptr, i32, i32, i32, i32, i32"),
        CB_OBJ_GIVE_HANDLE  => ("i64",    "ptr, i32"),
        CB_LIST_PUSH_OWNED  => ("i32",   "ptr, i64, ptr"),
        CB_COPY_FOR_STORE   => ("ptr",    "ptr"),
        CB_ALLOC_LIST       => ("ptr",    "i32, i64"),
        CB_STR_CONCAT_INTO | CB_STR_CONCAT_INTO_H => ("i32", "ptr, ptr, i32"),
        CB_STR_SLOT_HANDLE  => ("i64",    "ptr"),
        CB_INT_OF_TEXT      => ("i64",    "ptr, i64"),
        CB_STR_BORROW       => ("i32",   "ptr, i64"),
        CB_STR_SLOT_GIVE    => ("i64",    "ptr"),
        CB_KEY_SEEDS        => ("ptr",    ""),
        CB_MAKE_DICT_OF     => ("i64",    "ptr, ptr, i32, i32"),
        CB_STR_CHAR_INTO    => ("i32",   "ptr, ptr, i64"),
        CB_STR_CHAR_INTO_H  => ("i32",   "ptr, i64, i64"),
        CB_STR_CHAR_AT      => ("i64",    "ptr, i64"),
        CB_SET_ADD_NUM      => ("i32",   "i64, i64"),
        CB_PUSH_TEXT        => ("i32",   "i64, ptr, i32"),
        CB_REASSIGN_VALUE   => ("i64",    "i64, i64"),
        CB_TAGGED_HANDLE    => ("i64",    "ptr"),
        CB_HANDLE_TAGGED    => ("void",   "i64, ptr"),
        CB_COPY_NUM_LIST    => ("ptr",    "ptr"),
        CB_EXC_PENDING      => ("i32",    ""),
        CB_ZERO_DIV         => ("void",   "i32"),
        CB_EXPECT_NUM       => ("i64",    "i64, i32"),
        CB_SUBSCRIPT_NUM    => ("i64",    "i64, i64, i32, i32"),
        CB_ITER_BEGIN_NUM   => ("i64",    "i64, i32, ptr"),
        CB_COND_BINOP       => ("i32",    "i32, i64, i64"),
        CB_IS_TYPE_IC       => ("i32",    "ptr, i64, ptr, i32"),
        CB_CALL_FAST_BUILTIN => ("i64",   "i32, ptr, i32"),
        CB_NUM_OF           => ("i64",    "i64, i32"),
        CB_STR_OF_FLOAT     => ("i64",    "double"),
        CB_GET_GLOBAL_IC    => ("i64",    "ptr, ptr, i32"),
        CB_GET_GLOBAL_NUM   => ("i64",    "ptr, ptr, i32, i32"),
        CB_CALL_METHOD_FAST => ("i64",    "i32, i64, ptr, i32, i32"),
        CB_LIST_PUSH        => ("i32",   "i64, i64, i32"),
        CB_LIST_PUSH_NUM    => ("i32",   "i64, i64, i32"),
        CB_STR_CONCAT       => ("i64",    "i64, ptr, i32"),
        CB_FN_TYPED_PTR     => ("ptr",    "i64, i64"),
        CB_TYPED_ERROR      => ("void",   "ptr"),
        CB_SUBSCRIPT_LIT_NUM => ("i64",   "i64, ptr, i32, i32"),
        CB_SUBSCRIPT_KEY    => ("i64",    "i64, i32, i64, i64"),
        CB_CONTAINS_KEY     => ("i32",    "i64, i32, i64, i64"),
        CB_ENUM_MEMBER_IC   => ("i64",    "ptr, ptr, i32, ptr, i32"),
        CB_EQ_ENUM_MEMBER   => ("i32",    "i64, ptr, ptr, i32, ptr, i32"),
        CB_NUM_FIELD_READ_PTR => ("ptr",  "i64, ptr, i32, ptr, i32"),
        CB_CONSTRUCT_ARGS   => ("i64",    "ptr, ptr, i32, ptr, i32, i32, i32"),
        CB_ASSIGN_ATTR_FRESH => ("i32",  "i64, ptr, i32, i64, ptr"),
        CB_SET_ITEM         => ("i32",   "i64, i32, i64, i64, i32, i64"),
        CB_ELEM_NUM_PTR     => ("ptr",    "i64, i32, i64, i64, i32"),
        CB_UNPACK           => ("i32",    "i64, ptr, i32, ptr, i32, ptr"),
        CB_ITER_BEGIN_ITEMS => ("i64",    "i64, i32, i32, ptr"),
        CB_SUBSCRIPT_SLICE  => ("i64",    "i64, i32, i64, i64, i64"),
        CB_SET_SLICE        => ("i32",   "i64, i32, i64, i64, i64, i64"),
        CB_MAKE_SEQ         => ("i64",    "i32, ptr, i32, i32"),
        CB_RAISE_VALUE      => ("void",   "i64, ptr, i32, i32, i32"),
        CB_RAISE_AT         => ("void",   "ptr, ptr"),
        CB_CATCH_EXCEPTION  => ("i64",    ""),
        CB_EXC_MATCH        => ("i32",    "i64, ptr, i32, ptr, i32"),
        CB_CATCH_PENDING    => ("i32",    ""),
        CB_HANDLED_IS       => ("i32",    "i64"),
        CB_HANDLED_ADDR     => ("ptr",    ""),
        CB_RERAISE          => ("void",   ""),
        CB_DROP_TAGGED      => ("void",   "i64, i64"),
        CB_STR_LIT_INTO     => ("void",   "ptr, ptr, ptr, i32"),
        CB_TAGGED_OF        => ("i32",    "ptr, i32, ptr, i32, i32"),
        CB_TEXT_ALLOC       => ("ptr",    "i64"),
        CB_COPY_LET_SELF    => ("ptr",    "ptr"),
        CB_LIST_PUSH_TEXT   => ("i32",    "ptr, ptr"),
        CB_LIST_LEN         => ("i64",    "ptr"),
        CB_SET_ADD_NUM_AT   => ("i32",    "ptr, i64"),
        CB_SET_ADD_TEXT_AT  => ("i32",    "ptr, ptr"),
        CB_ALLOC_COLL       => ("ptr",    "i32, i32"),
        CB_DICT_PUT_AT      => ("i32",   "ptr, i32, i64, i64, i32, i64"),
        CB_COLL_FIND_AT     => ("i64",    "ptr, i32, i32, i64, i64"),
        CB_SET_ADD_AT       => ("i32",   "ptr, i32, i64, i64"),
        CB_COLL_LEN_AT      => ("i64",    "ptr, i32"),
        CB_PUSH_FRAME       => ("void",   "ptr"),
        CB_END_HANDLING     => ("void",   ""),
        CB_CALL_METHOD_FAST_LIT => ("i64", "i32, i64, ptr, i32, i32, i32"),
        CB_CHECK_PY_ATTR    => ("i64",    "i64, ptr, i32"),
        CB_CHECK_PARAM      => ("i32",    "i64, ptr, i32"),
        CB_INT_OVERFLOW     => ("void",   "i32"),
        other => unreachable!("callback entry {other} has no signature"),
    }
}

/// 2 つの表の型と、表を受け取る公開の関数 `ar_init` / `ar_init_runtime`（モジュールの先頭に書く IR・`export` は `Target::export_attr`）。`ar_init_runtime` は、データのエントリ
/// （[`RT_DATA_GLOBALS`]）と、組み込みの `list` の型記述子のポインタ（`CB_LIST_DESC` を 1 度だけ呼んだ結果・`heap_ops` の `@_ar_list_new` が
/// ブロックのバイト 8〜15 へ書く）をモジュールの大域へ写す。
///
/// 例: `tables_ir("dllexport ")` は `%ArRuntime = type { ptr, .. }` と `define dllexport void @ar_init_runtime(ptr %rt)` を含む
pub(super) fn tables_ir(export: &str) -> String {
    let table_type = |entries: u32| vec!["ptr"; entries as usize].join(", ");
    let entry = |field: usize| format!("getelementptr inbounds %ArRuntime, ptr %rt, i32 0, i32 {}", field - RT_BASE);
    let (mut globals, mut copies) = (String::new(), String::new());
    for (k, (field, global)) in RT_DATA_GLOBALS.iter().enumerate() {
        globals.push_str(&format!("{global} = internal global ptr null, align 8\n"));
        copies.push_str(&format!(
            "  %at{k} = {}\n  %data{k} = load ptr, ptr %at{k}\n  store ptr %data{k}, ptr {global}, align 8\n",
            entry(*field)
        ));
    }
    format!(
        "%ArCallbacks = type {{ {} }}\n@CB = internal global ptr null\n\n\
         %ArRuntime = type {{ {} }}\n@RT = internal global ptr null\n\n\
         {globals}@_rt_list_desc = internal global i64 0, align 8\n\n\
         define {export}void @ar_init(ptr %cb) {{\n  store ptr %cb, ptr @CB\n  ret void\n}}\n\n\
         define {export}void @ar_init_runtime(ptr %rt) {{\n  store ptr %rt, ptr @RT\n{copies}  \
         %desc_at = {}\n  %desc_fn = load ptr, ptr %desc_at\n  %desc = call i64 %desc_fn()\n  \
         store i64 %desc, ptr @_rt_list_desc, align 8\n  ret void\n}}\n\n",
        table_type(crate::arc_format::CALLBACK_TABLE_LEN),
        table_type(crate::arc_format::RUNTIME_TABLE_LEN),
        entry(CB_LIST_DESC),
    )
}
