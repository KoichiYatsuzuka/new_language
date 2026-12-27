---
name: interpreter-internals
description: Use when modifying src/interpreter/ — the tree-walk interpreter (statement exec, expression eval, function/closure calls, class instantiation, operators, exceptions, async task threads, or the native ABI handle arena). Gives the module map, Interpreter/Value struct layout, exec/eval dispatch tables, closure capture rules, and the native ABI handle table.
---

# Interpreter — Implementation Reference

`src/interpreter/` is a tree-walk interpreter.
**Input**: `Vec<Stmt>` AST
**Output**: side effects + final `Value`

⚠ The same sources are also built without the VM (`crates/arrow-core`, feature `vm` off; full_compile_plan.md 6-3): code here that
names `vm::op` / `vm::run` / a chunk needs `#[cfg(feature = "vm")]` or a name in `src/vm/absent.rs`. See the `partial-compile` skill.

Execution is split across two entry points: `exec(stmt)` for statements and `eval(expr)` for expressions.

---

## Module Map

```
src/interpreter/
├── mod.rs         — Interpreter struct, Value enum, Var, all shared type definitions
├── eval.rs        — expr evaluation: eval() + attr_assign()
├── exec.rs        — stmt execution: exec() dispatch + all statement handlers
├── functions.rs   — fn/gen call, argument binding, overload dispatch, auto-cast
├── classes.rs     — class instantiation, method lookup, built-in type method dispatch
├── ops/           — operators.rs (apply_unary, apply_binop → scalar_binop.rs / container_binop.rs), equality.rs, hash.rs, display.rs, typecheck.rs
├── str_methods.rs — str method dispatch (split, join, format, regex, ...)
├── scope.rs       — push/pop scope, get_var, declare_var, assign_var, freeze_var
├── exceptions.rs  — get_context_lines, exc_set_args (built-in exception args / str(e))
├── async_mgr.rs   — AsyncManagerData, AsyncStatus, thread spawning via std::thread
├── native_api.rs  — i64 handle arena, ArCallbacks struct, C callback implementations
├── py_interop.rs + py_interop/  — PyO3 runtime bridge (import[py] execution on CPython)
├── debugger.rs    — break_point REPL, step mode, DBG_MODE thread-local
├── msvc_errors.rs — MSVC-style error message formatting
└── tests.rs       — interpreter integration tests
```

---

## Interpreter Struct (`mod.rs`)

```rust
pub struct Interpreter {
    scopes:         Vec<ScopeMap>,               // lexical scope stack (FxHash keys)
    global_slot_cells: Vec<GlobalStore>,         // slot registry for AST-burned assignments (a shared cell or a block cell)
    slot_epoch:     u32,                         // bumped on freeze → invalidates all SlotCaches
    module_cache:   HashMap<(String, PathBuf), ModuleState>,
    static_cells:   HashMap<(String, u32, u32), Rc<RefCell<Value>>>, // static mut keyed by Span
    entry_class:    Option<Rc<ClassValue>>,      // class context of the innermost run entry (enter_class / leave_class);
    entry_class_floor: usize,                    //   frames above it give the context (class_context) — 5-5
    access_dynamic: bool,                        // runtime access check on (getattr / hasattr / setattr only)
    call_stack:     Vec<StackFrame>,             // traceback
    python_search_dirs: Vec<PathBuf>,
    ...
}
```

`Value` enum covers: `Int(i64)`, `UInt(u64)`, `Float(f64)`, `Bool(bool)`, `Str(String)`, `Bytes(Rc<[u8]>)` (immutable byte string — codecs in `ops/codecs.rs`, methods in `classes/bytes_methods.rs`), `None`, `List(ListRef)` (`ListRef` = `SharedColl<ListData>` in `value/coll_ref.rs`, one allocation: word 0 the management word as in `InstRef`, word 1 the builtin type descriptor `ClassPtr::builtin("list")`, then the `ListData`; no weak references (2-4 ② ⅳ); `Dict(DictRef)` is the same block over `DictData`, whose values are a `ListData` beside the keys (2-4 ③). `ListData` — `value/list_data.rs`, object_memory_plan.md 2-4 ②: elements are read and written only through its methods (`get` / `iter` give an `ElemRef`, `push` / `set` / `splice` write); the element store is chosen where the list is made from the type checker's `ast::ElemKindCell` — `list[float]` an `f64` array, `list[int]` an `i64` array, others `Value`s — and a value that does not fit widens the store to `Value`s, which only a copy to a wider static type such as `list[Any]` can do; concatenation, repetition, slicing, copies and `sorted` keep the kind), `Dict(Rc<RefCell<DictData>>)`, `Tuple(Rc<TupleData>)`, `Set(Rc<RefCell<Vec<Value>>>)`, `Slice(SliceValue)`, `Function(Rc<FnValue>)`, `OverloadedFn(...)`, `GeneratorFn(...)`, `Generator(Rc<RefCell<GeneratorState>>)`, `Class(Rc<ClassValue>)`, `Instance(InstRef)` (one allocation: the `InstanceData` prefix followed by the block whose word 0 holds the reference count and borrow bits — `value/inst_ref.rs`, object_memory_plan.md 2-2), `Namespace(Rc<NamespaceData>)`, `NativeFn(Rc<NativeFnRef>)`, `Ptr(Arc<PtrHandle>)` (external memory — `value/ptr.rs`; copies share, released once by `Drop` or `release()`, eq/hash by identity, the address is never exposed), `PyObject(...)`, `...`

`Var` wraps a `Value` plus a mutability flag; mutable variables may store a shared `Rc<RefCell<Value>>` cell for closure capture.

---

## Scope (`scope.rs`)

`scopes` is a `Vec<ScopeMap>` (`HashMap<String, Var, FxBuildHasher>` — FxHash は短い変数名で
SipHash より ~5 倍速い)。Index 0 is global; the tail is the innermost local scope.

**変数スロット化（AST 焼き込み）**: `Stmt::Assign` / `Stmt::CompoundAssign` は
`SlotCache`（`ast/cells.rs`、`Cell<u64>` = epoch<<32 | idx+1）を持つ。対象がグローバル可変変数と
初回解決されたとき `Var::Mutable` → `Var::SlotCell(Rc<RefCell<Value>>)` に昇格し、セルを
`global_slot_cells` に登録してインデックスを焼き込む。以後はハッシュ・スコープ検索なしの
直接 Vec アクセス。`freeze`（`make_var_immutable`）は SlotCell を `Immutable` に降格させ
`slot_epoch` をインクリメント → 全キャッシュ一括失効。`SlotCache::clone()` は空を返す
（AST コピー・別インタープリタへの持ち出しごとに再解決）。ローカル変数は呼び出しごとに
セルが変わるため対象外。

**コンパイル済みモジュールの大域**（full_compile_plan.md 5-2・`global_block.rs`）: DLL が `ar_globals` を持つモジュールの大域は、最上位の
変数の値を `GlobalBlock`（1 つ 24 バイトのセルの並び）に置き、束縛は `Var::Global(GlobalRef)` でセルを指す（`Scope::insert` が並びにある
名前をセルへ束縛する）。生成コードは同じセルを直接読み書きする。⚠ `Var` を分ける所に `Global` の腕を足し忘れない。非同期のタスクは
同じ並びの自分の置き場を持つ（`install_task_globals`）。クロージャと共有するセル（`Var::Cell`）は置き場に移さない。

| Op | Behaviour |
|----|-----------|
| `push_scope` | Appends a new empty HashMap |
| `pop_scope` | Removes the tail (never removes index 0) |
| `get_var(name)` | Searches tail → head (lexical lookup) |
| `declare_var` | Inserts into `scopes.last_mut()` |
| `assign_var` | Searches tail → head; error if not found or immutable |
| `freeze_var` | Sets mutability flag to false; error if captured by closure |

`freeze x` gives the same result as `let x = x` (python_builtins_plan.md 1-9): both call
`Interpreter::bind_copy(BindCopy::CopyFreeze, ..)` (deep copy — skipped for an unshared fresh value — then
`freeze_value_in_place`: `__freeze__` + field freezing for instances, one level into collections, trim for
fixed_list). `exec_freeze` writes the frozen copy back and demotes the variable;
a function local (VM slot) compiles to `LoadLocal` + `StoreLocalCopyFreeze`.

Whether a class has `__copy__` / `__freeze__` is answered by `ClassValue::has_copy_method` /
`has_freeze_method`, a per-class cache (`hook_bits`) filled from `methods` on the first question
(copy_alloc_speed_plan.md 7-1). Only a class that has the hook is looked up by name; don't reintroduce
`methods.get("__copy__")` / `contains_key` on the copy / bind paths (it was ~10% of a compiled
`let v = Vec3(..)` loop).

---

## Statement Execution (`exec.rs`)

`exec(stmt)` is a `match` dispatcher. Key handlers:

| Stmt | Handler | Notes |
|------|---------|-------|
| `Let` / `Const` | `exec_let` | `let` deep-copies mutable values |
| `Mut` | inline | Always `deep_copy_value` |
| `Static` | `exec_static_var` | Cell keyed by `(name, line, col)`; shared across all calls |
| `Assign` / `AttrAssign` | inline / `attr_assign` | Mutability checked |
| `If` | `exec_if_stmt` | Evaluates branches in order |
| `While` / `For` | `exec_while_stmt` / `exec_for_stmt` | Increment/decrement `LOOP_DEPTH` |
| `Match` | `exec_match_stmt` | Value-case or type-pattern arms |
| `Try` | `exec_try` | Catches `RAISE_SENTINEL` error strings; finally always runs |
| `Raise` | `exec_raise` | Formats error, sets `code_context/file/line/col` on instance |
| `FnDef` / `GenDef` | `exec_fn_def` / `exec_gen_def` | Captures closure env at definition time |
| `ClassDef` / `TraitDef` | `exec_class_def` / `exec_trait_def` | Builds `ClassValue` / registers trait |
| `Import` / `FromImport` | `exec_module` | See module execution in the `importation` skill |
| `AsyncAssign` | `exec_async_assign` | Submits task to `AsyncManagerData` |
| `BreakPoint` | `exec_breakpoint` | Enters debugger REPL |
| `BlockReturn` | returns `RAISE_SENTINEL` signal | Caught by enclosing block/if/for/while/match expression handler |
| `LoopYield` | appends to `BLOCK_YIELDS` thread-local | Does not interrupt control flow |
| `Break` | returns `ExecResult::Break` or `BREAK_SENTINEL` | Propagates through eval() channels via sentinel string |

### Control-flow signals (thread-locals)

| Signal | Mechanism |
|--------|-----------|
| `return` | `ExecResult::Return(Value)` |
| `break` | `ExecResult::Break` in loops; `BREAK_SENTINEL` error when propagating through `eval()` |
| `block_return` | `RAISE_SENTINEL` with encoded value; caught by expression handlers |
| `loop_yield` | Appends to `BLOCK_YIELDS: Option<Vec<Value>>`; set `Some` inside for/while-expr |
| `raise` | `RAISE_SENTINEL` error string `"\x00__raise__:..."` propagates up call stack |
| `LOOP_DEPTH` | Incremented per for/while (stmt or expr); reset to 0 on function entry |

---

## Expression Evaluation (`eval.rs`)

`eval(expr)` walks `Expr` recursively. Key cases:

- **Identifiers**: `get_val(name)` — lexical scope lookup
- **Literals**: int, float, str, bool, None, f-string (re-lexed inline)
- **Collections**: list `[...]`, dict `{k:v}`, set `{v}`, tuple `(a,b)`
- **BinOp**: delegated to `apply_binop` (`ops/operators.rs`); handles `in`/`not in` via collection membership
- **UnaryOp**: delegated to `apply_unary`
- **Call**: evaluates callee + args, dispatches to `exec_fn_evaled` / `instantiate` / native / PyO3
- **Attr**: field lookup on `Instance`, `Namespace`, `Class`, or built-in type
- **Subscript / Slice**: list/str/tuple/dict indexing; slice object construction
- **IsType**: runtime `isinstance`-equivalent against class name, trait, primitive type, `function`
- **If/For/While/Match/Block expressions**: run the body with `BLOCK_YIELDS` and `BLOCK_RETURN` machinery; return accumulated list or `block_return` value

---

## Functions (`functions.rs`)

### Call flow (`exec_fn_evaled`)

1. Evaluate default parameter expressions in the caller's scope. Defaults run in the tree-walk evaluator, which has no control flow, so `src/default_fns.rs` (called from `resolver::resolve_program`) has already moved a default with a comprehension into a parameterless function `f$default{n}` placed before the definition. The same pass runs `src/nested_decorators.rs`: a decorated `fn` inside a function or a block (`@d fn f`) becomes the definition `f$0` and `mut f = d(f$0)`, and each decorated overload (top level too) becomes `f$0$0$k` + its decorated value + a forwarder `fn f(..)`, so neither the VM nor codegen sees decorators there; names shown to the user go through `nested_decorators::shown_name`. `src/trait_class_fns.rs` copies a trait's `class_method` / `static fn` bodies into module-level functions `Named$class$mk`, which `exec_trait_def` keeps for `Named.mk(..)` (`exec/trait_vars.rs`).
2. `bind_args` — map positional/keyword args onto parameter list; fill defaults; check mutability (`mut` param requires mutable argument).
3. Save and clear non-global scopes (`scopes.truncate(1)`); push a fresh local scope.
4. Bind `self` if present. The class context is not switched: `class_context()` derives it from the top call frame
   (the receiver's class, else the function's `owner_class`); run entries (`run_vm_method`, generator resume, tasks,
   native methods) set the entry context with `enter_class`.
5. Execute function body; catch `Return` signal.
6. Restore saved scopes.
7. If exception propagating, append a `StackFrame` to `call_stack`.

### Closures

- At `FnDef` execution time, the current scope is scanned for free variables referenced by the body.
- `let` vars → deep-cloned into `captured_env: HashMap<String, Value>`.
- `mut` vars → `Rc<RefCell<Value>>` cell cloned into `captured_env`; outer scope and closure share the same cell.
- `static mut` → single cell in `Interpreter::static_cells` keyed by `(name, line, col)`.

### Overload dispatch

`Value::OverloadedFn` holds multiple `FnValue` variants. `dispatch_overload_evaled` (`functions/overload.rs`) keeps the candidates whose parameter count fits, then takes the first one whose annotations accept the values (`overload_types_match`; containers by their outer kind only). When none does, it takes the first one that accepts the values after a conversion (`overload_arg_fit`: int → `float`, the value part of a `new_type`, `__cast__[T]`) and passes the converted values; otherwise `TypeError: no overload of ..` (open_bugs.md #63, 2026-12-23; it used to run the first candidate by count). Methods go through `dispatch_method_overload`, which raises when the chosen definition is `mut self` and the instance is immutable (#64).

Each definition of an overloaded name is compiled separately (open_bugs.md #3): `FnValue::native` holds its native entry (attached by `exec/native_module.rs`), and calling the chosen function value runs it.

### `let` values and `mut` parameters (`functions/let_args.rs`)

The static check stops a `let` value reaching a `mut` parameter when the callee is known. When it is not (a value typed `function` /
`Any` / `type`, a decorated function, `f(*xs)`), the entry of each call op checks the op's `mut_mask` against the callee's parameters and
raises `TypeError` (open_bugs.md #47). ⚠ It is not in the binding code: built-ins (`map`, `sorted(key=)`), special methods and Python pass
`false` meaning "no copy needed", so a new way of calling from a written call must call `check_let_args` itself. Built-ins that pass
elements to a function (`map` / `filter` / `sorted` / `min` / `max`) are checked before they run (`check_let_elements`, #102): the VM sends
the real `mut_mask` through `Op::CallBuiltinKw` only when an iterated argument is a `let` value, compiled code calls the internal built-in
`map/let`. Elements of iterators are not checked (#104). `Signal` keeps whether the emitted value was `mut` (`check_signal_handler_arg`).

### Argument types of calls whose callee is not known (`functions/arg_types.rs`)

A call whose callee type is only `function` / `Any` / `type` (`AstAnnotations::untyped_calls`, set by `note_untyped_call`) and a call with
`*` / `**` compare the values with the callee's parameter annotations before the call (`TypeError`, open_bugs.md #200). The VM emits
`Op::CheckArgTypes` before the call op (`KwCall::untyped` for calls with names), so such calls are not fused; compiled code calls the internal
built-ins `call/types` / `method/types`, and the call forms (`FORM_CALL` …) check by themselves. Overloads are checked by their selection; Rust /
C / C++ / Python functions by their own boundary. A function a built-in calls with
elements (`map` / `filter` / `key=`) is checked at each call (`call_for_lazy` / `py_key_of`, #202); the static half is
`type_check/call_check/let_elements.rs`.

### Auto-cast

If a `let` parameter has a type annotation and the argument is an instance of a different class that defines `__cast__[TypeName]`, the interpreter automatically calls the cast method before binding.
`Interpreter::cast_method` picks the method for `=>`, binding and overload selection: a class named in `__cast__[T]` is looked up in the globals of the module that declares the method and compared by type descriptor (open_bugs.md #161).

---

## Classes (`classes.rs`)

### InstanceData layout

```rust
// 1 回の確保（object_memory_plan.md 2-2・D-14・2-6 の ⅱ）: [ビット列][プレフィックス InstanceData][ブロック]
pub struct InstanceData {          // プレフィックス（インタープリタだけが使う・32 バイト）
    pub class: Rc<ClassValue>,
    block: NonNull<u64>,            // 直後のブロックのバイト 0〜7
    words: usize,                   // ブロックの8 バイト単位の数
    counts: usize,                  // スロットの数（下位 32 bit・raw レイアウトのクラスは 0）・ビット列の 8 バイト単位の数（上位 32 bit）
}
// ビット列: スロットごとの可変のフラグ・48 番目から先の初期化のフラグ（インタープリタだけが使う）
// ブロック: バイト 0〜7 管理用の 8 バイト（参照カウント・借用のフラグ・`InstRef` だけが触る）・バイト 8〜15 クラスの型記述子のポインタ・バイト 16〜23 = flags（下位 16 bit）と
// フィールド 0〜47 の初期化のフラグ（上位 48 bit・`block::init_bit`）・バイト 24〜 フィールド（raw レイアウトなら C のレイアウトの数、ほかはクラスの
// `slot_descs`〔`SlotDesc`〕のレイアウトの型ごとのスロット: `float` / `int` / `bool` は 8 バイトの生の値・`str` は 8 バイトのボックスのポインタ（長さはボックス・object_memory_plan.md 3-6）・`list` / `dict` / Arrow の
// クラスは 8 バイトのポインタ・ほかはタグ付きの 16 バイト〔バイト 0〜7 がタグ・バイト 8〜15 が中身・珍しい値は `Box<Value>`・`value/tagged_slot.rs`・
// object_memory_plan.md D-13・3-6 の ⅱ〕。未初期化のスロットは 0 のまま読まない）。フィールドは `field_ref` / `held_values` / `store_field` などのメソッドだけで読み書きする（2-6 の ⅰ）
```
値として作らない: `InstanceData::new_empty` / `from_c_bytes` / `copy_of` は作りたての `NewInstance`（借用のフラグなしで読み書きできる）を返し、
`InstRef::new(..)` で共有できる参照にする。

**flags ビット定数** (`src/interpreter/value.rs`):

`flags()` は u32 で返す（下の bit）。バイト 16〜23 にはこの u32 を 16 bit 下げて下位 16 bit に置く（`block::FLAGS_DOWN`・2-6 の ⅱ）。

| 定数 | ビット | 意味 |
|---|---|---|
| `INST_IMMUTABLE` | 31 | `let` バインド / `freeze` でフリーズ済み |
| `INST_HAS_RAW_LAYOUT` | 30 | raw int/float フラットバッファが有効（C ABI 準拠レイアウト — 詳細は `c-abi-interop` skill）|
| `INST_IS_EXCEPTION` | 29 | 例外クラスのインスタンス |
| `INST_IS_NEW_TYPE` | 28 | `new_type` ラッパー |

**ポインタレイアウト（外部ライブラリ向け）**:
- Arrow コンパイル済みコード → バイト 8〜15（`block::CLASS_OFFSET`）でクラスの型記述子のポインタを読む・バイト 16〜23（`block::FLAGS_OFFSET`）で flags
- 外部 C/Rust ライブラリ → `ptr + block::FIELDS_OFFSET` をフィールド先頭として渡す（`raw_bytes()`・ヘッダをスキップ）

For the full raw-block / C ABI layout design, see the `c-abi-interop` skill.

### ClassValue のクラスの型記述子（`desc: ClassPtr`）

クラスの同一性は `ClassValue::desc`（`value::ClassPtr` = 解放しない型記述子 `ClassDesc` へのポインタ・object_memory_plan.md 2-1）で決まる。
`ClassPtr::new_user` はクラス宣言・テンプレート実体化・`new_type`・enum のたびに新しい型記述子を作り、`ClassPtr::builtin(key)` は
組み込みのクラスに鍵ごとに 1 つの型記述子を返す。`deep_clone`（非同期タスクへ送るコピー）は同じ型記述子を持つ。
属性の IC のセル（`ast::AttrCache`）は型記述子のポインタを 64 で割った鍵（`ClassPtr::ic_key`）を詰め、クラスごとの表（`ClassMap`）は
`ClassPtr` を鍵にする。以前の通し番号 `class_id`（`alloc_class_id` / `builtin_class_id`）は削除済み。

### Instantiation (`instantiate`)

1. `class_val.field_defaults` の初期値を評価してフィールド Vec を構築
2. 初期 `flags` を計算（`is_exception` → `INST_IS_EXCEPTION`、`new_type_base.is_some()` → `INST_IS_NEW_TYPE`）
3. `InstanceData::new_empty(class, flags)`（ブロックにクラスの型記述子のポインタと flags を書く）を `InstRef` で生成
4. `__init__` を検索して実行
5. `Value::Instance(...)` を返す

### Method lookup (`lookup_method_in_class`)

Searches: own class methods → base class methods → trait methods (breadth-first through `bases`).
The class context is not set per call (call_speed_plan.md 5-5): `Interpreter::class_context` reads it from the top call frame.
A value `Self` is always `Op::LoadSelfClass`, which reads this context (open_bugs.md #80), and a type name `Self` (`mustbe`, `=>`, `->Self`)
is resolved from it too (`is_self_instance` / `eval_cast_evaled`, #96). A `static` function whose body reads `Self`, as a value or in a type checked at run time (`src/self_reads.rs`),
(`ClassValue::self_static_names`) is therefore bound to its class when it is read as a value, like a `class_method`.

### Access control

`field_access: HashMap<String, Accessibility>` on `ClassValue`. The type checker enforces it for written accesses; at run time
`check_access_level` checks only while `access_dynamic` is set (string-named `getattr` / `hasattr` / `setattr`), against
`class_context()`:

- `Public` → always allowed
- `Private` → only the owning class name matches
- `Protected` → owning class or any class sharing the same trait

Violation raises `AccessError`.

---

## Operators (`ops.rs`)

`apply_binop(op, lhs, rhs)` covers all arithmetic, comparison, bitwise, logical, string, list, set operators. Key points:

- Integer division `//` uses `floor_div` (Python semantics, not truncation).
- `**` promotes `Int` to `Float` when the exponent is negative.
- `+` on lists clones both sides into a new list.
- `|`, `&`, `-`, `^` on `Set` produce new sets.
- `in` / `not in` dispatches per collection type (list linear scan, set dedup scan, dict key scan, str `contains`).

`is_truthy` follows Python rules: `0`, `0.0`, `""`, `None`, empty collections → false.

---

## Exceptions (`exceptions.rs`)

Built-in exception classes (60: CPython 3.12's hierarchy plus `AccessError`) are constructed by `make_error_class` (`built_in_types.rs`) from the single table `type_check::names::BUILTIN_EXCEPTIONS`, with all ancestors flattened into `bases` (`ClassValue::is_a` does not walk). They have no `__init__`: `instantiate_evaled` stores the positional arguments in `args` and CPython's `str(e)` in `message` (`exc_set_args`), and `super().__init__(..)` reaches `eval_class_method`. Internal error strings (`"KeyError: 'k'"`) become instances in `make_internal_raised_error`; `except m.Err` uses `value_is_type`.
Built-in classes get one class descriptor per name for the whole process (`value::ClassPtr::builtin`, `ClassPtr::is_builtin`), although every global scope (main and each module) rebuilds them.

**The VM remembers the answers of `x is T` per place** (`ops/type_test.rs`, `Chunk::type_tests`, speed_plan.md 3-14). The rule stays in `type_answer`, which also says whether the answer is fixed (`TypeAnswer::Fixed`) or depends on what the name is bound to (`TypeAnswer::Bound`, used only while the binding is the same object). Change the rule there, and return `Bound` whenever something other than the class and the module decides; debug builds compare every remembered answer with `value_is_type`.

**Runtime type tests compare what the name refers to, not names** (known_bugs.md #30, open_bugs.md #89). `Interpreter::type_answer` (`ops/typecheck.rs`; `value_is_type` returns only its answer) is the one rule behind `is` / `mustbe` / `is T:` arms / casts / compiled `is`:
1. Built-in type names (`int`, `object`, `function` …) are answered by the table `primitive_ann_matches`.
2. Any other name is looked up by `type_target` (the current globals `scopes[0]` only, never local frames; dotted names through namespaces; `Box[int]` of an imported template). A class matches the same class or a descendant (`class_is_subclass`: `same_class`, or the class descriptor's ancestor array), a trait matches when it is in the ancestor array, a protocol when the value has all its members (`ClassPtr::protocol_members`, one process-wide table keyed by the protocol's descriptor, so tasks and same-named protocols work), a template when the class is an instantiation, a CPython class by `isinstance`.
3. A name bound to nothing (an `enum` inside a function, a class of a foreign language) is matched by the class's own name.

A type with parts is judged by `value_matches_type_ann` (`mustbe`, `block_return` / `loop_yield`, overload selection): `Union` / `Option` / `Intersection` / `Result` member by member, a template instance (`Box[int]`) as a whole through `type_answer`, a protocol with type arguments (`Iterable[int]`) by its name only. `mustbe` used to compare only the name before `[` (open_bugs.md #106).

`isinstance` / `issubclass` and `except T:` (`vm_exc_matches`) use the same descriptors. Names used to be compared as strings, so `from m import Tag as T` → `x is T` was always false and a same-named trait of another module matched.
- Shortcut: the lookup is skipped when the class was defined in the current globals' module (`global_module_names`), unless it is a built-in class.
- Async workers receive the module names (`TaskEnv::module_names`) so that this shortcut stays correct.
- `ar_method_guard` resolves its cell with the same lookup (`global_class_desc`).
- Templates (known_bugs.md #39): a name bound to a `TemplateClass`, written bare (`is Box`) or qualified (`is m.Box`),
  matches its instantiations. `is_instantiation_of` checks that the class has an `instance_name` and the same `name` and
  `module_name` as the template (`TemplateClassValue::module_name`).
- Instances are registered per template under `TemplateId` (`Interpreter::template_instances`,
  `register_mono_instance`) and looked up by the classes the type arguments name, not by their spelling (`find_instance`, open_bugs.md #45). The id survives copying, so the copy of `Box` that `from m import Box` leaves in an
  async worker's globals finds the same instances (open_bugs.md #90). An imported template's instance lives in the globals of the module
  that declares the template; `imported_instance` finds it by name (`Box[int]`, open_bugs.md #81).
- A template method's instance is an ordinary method named `conv[int]` (open_bugs.md #36). An importer or a later REPL block may add instances to a
  class that is already defined: `MethodTable` (`exec/methods.rs`) builds the methods for `exec_class_def` and for `define_missing_methods`.

Bound methods (python_builtins_plan.md 1-8 / 1-10): reading `obj.method` returns `FnValue::bind(receiver, target)` — a body-less `FnValue` whose `bound` field holds the receiver and a `BoundTarget` (`Methods` overloads / `Class` — a `class_method` read from a class, receiver = the class, called through `eval_class_method` / `Gen` generator method / `Builtin(name)` for methods of built-in values listed in `type_check::names::BUILTIN_VALUE_METHODS`). `exec_fn_evaled` redirects it to `call_bound_method` (same dispatch as `obj.method(..)`, including the immutable-receiver check; access control was checked at the read). Equality / hash use `FnValue::same_binding` / `identity_ptr`.

Calling a field (python_builtins_plan.md 1-11): `obj.f(x)` with no method `f` (after the `class_var_class` check in `classes/method_call.rs`) reads the attribute with `get_attr_val` (field / `const` / `static mut`, access control, descriptors) and calls the value (`call_value_evaled`).

Descriptors (1-12): `eval/attrs.rs` is the only place — `get_attr_val` (instance: a class-level **data** descriptor (`__get__` plus `__set__`/`__delete__`, `descriptor_kind`) before fields, a non-data one after fields; class: `__get__(None, C)`), `attr_assign_evaled` and the native `set_attr_val` (a data descriptor gets `__set__(obj, v)`; no `__set__` → `AttributeError: __set__`). "Class-level" means `static_vars` (Python class attributes, shared with Python subclasses) and `class_vars` (`const`). The VM `GetAttr` inline cache is only filled on field hits, so descriptor reads always reach `get_attr_val`. `C.name` (the class's name) is answered only when no member is called `name` (6-1).

`frozenset` / `bytes` (3-1): `Value::FrozenSet(Rc<Vec<Value>>)` shares the read-only set methods with `set` (`classes/set_methods.rs` `eval_set_query`; operators keep the left operand's kind; `set == frozenset` only in `values_eq_expr`). `Value::Bytes(Rc<[u8]>)` has its methods in `classes/bytes_methods.rs`, the codecs in `ops/codecs.rs` (the only implementation: utf-8 / ascii / latin-1 with CPython's messages, utf-16-le / -be, Shift_JIS and the WHATWG names via encoding_rs; strict / ignore / replace for all), and `b'..'` display in `ops/display.rs` `bytes_repr`; `str.encode` returns bytes. `str` repr is `ops::py_str_repr` with the printable table `ops/unicode_printable.rs` (1-13).

Built-in `property`: a class built in Rust on the first lookup of the name (`eval/py_property.rs`, `Interpreter::property_class`; `builtin_value` / `vm_load_name` return it) and cached in `Interpreter::property_class`. Its methods are ordinary `FnValue`s whose body is a Rust function (`NativeClosure::rust`, `RustBody`; run by `exec_fn_evaled_inner` before the machine-code and VM bodies), so binding, bound methods and arity errors work as for any class and the VM is not needed (full_compile_plan.md 6-1; it used to be an Arrow class parsed at run time). `__get__` takes `mut self` so `C.x` returns the stored property itself (a non-`mut` `self` would be returned as a copy).

Exception propagation uses the error string `RAISE_SENTINEL = "\x00__raise__:..."` threading through Rust's `Result<_, String>`. The VM's exception table (`Chunk::try_ranges`: instruction ranges of `try` bodies → landing pads, looked up only when an error happens; speed_plan.md 3-12 replaced `SetupTry` / `PopTry`) and `ExcMatch` (the tree-walk `exec_try` was removed in #33) catch any error containing the sentinel, match it against the `except` handlers via `vm_exc_matches`, run the matching handler, and always run `finally`.

The source lines around the raise site (`code_context`, and the lines of a traceback) come from the texts registered with
`add_source_text` (`raise_site.rs`): the entry only. A standalone program has no source, so nothing is registered, `code_context` is `""`
and a traceback has only `File "..", line N, col M, in f` (full_compile_plan.md D-22).

---

## Walking deeply nested values (`src/thread_stack.rs`, `value/copy_flat.rs`)

A walk over nested values (copy, `deep_clone`, `mark_shared`, unfreeze, dropping) recurses while the stack has room. Before going to a child
it checks `thread_stack::nearly_full()` (two instructions: stack pointer minus the thread block's stack bottom); when the stack is nearly full it hands **one level** of work to
`thread_stack::flat`, which processes a list of such steps in a loop, so a linked list of a million nodes needs no deeper stack
(open_bugs.md #59). ⚠ **A new recursive walk over `Value`s must do the same** (or keep its own list, as `rehome_result` does).

- Copies return an empty shell and fill it later (`copy_flat`); nobody may read a shell before the outermost `flat` returns. Dict keys are
  hashed right away, so `dict_copy_with` completes them first (`thread_stack::finished`).
- `walk_unshared` answers "shared" for a value that is too deep (it is copied, same result). `repr_val` raises CPython's `RecursionError`.
- `==` and hashing have their own depth limits (200 / 64).

---

## Async (`async_mgr.rs`)

`AsyncManagerData` manages a bounded pool of OS threads.

- `exec_async_assign` clones the current scope into `SendableEnv` (deep-copy crossing `Send` boundary).
- `mut` variables are captured by Rc-clone before deep-copy so mutations propagate back to the caller.
- Each task body runs in its own thread with the interpreter's stack size (`thread_stack::INTERP_STACK_SIZE`, 64 MB, the same as the
  main interpreter thread; open_bugs.md #78); result is returned via `mpsc::channel`.
- `try_schedule` starts threads up to `num_thread`; `poll_completed` harvests `try_recv`.
- `wait_for_finish` loops with a sleep interval; propagates first error if `raise_immediately`.

---

## Native API (`native_api/`)

A public entry of a compiled module or a relay DLL is `i32 entry(args, n, out)`: it returns a status (0 = ok, 1 = exception)
and writes the value to `out` (`TlEntry` / `call_tl_entry`). Its arguments and results are `i64` handles into a thread-local
`VALUE_ARENA: Vec<Value>` (`_tlv` entries take numbers and `str` directly). Inside a module, compiled code passes objects by
address (layouts and variants: the `partial-compile` skill, "Object Layouts the Generated Code Reads").

| Handle | Meaning |
|--------|---------|
| `0` (`TL_NONE`) | `Value::None` |
| `1` (`TL_TRUE`) | `Value::Bool(true)` |
| `2` (`TL_FALSE`) | `Value::Bool(false)` |
| `-1` (`TL_STOP_ITER`) | iteration exhausted |
| `-2` (`TL_EXCEPTION`) | a callback failed (object_memory_plan.md 4-3 ⅰ); a compiled function says so with its status, and the exe takes the error with `take_error` |
| `>= 3` | index into `VALUE_ARENA` |

`ArCallbacks` (needs the interpreter) and `ArRuntime` (does not) are `#[repr(C)]` structs of function pointers that a compiled module's DLL
receives via `ar_init` / `ar_init_runtime`. The relay DLLs of cpp / rs imports receive `ArRelay` (`callbacks/relay.rs`) via `ar_init_relay`.
`CURRENT_INTERP` is a thread-local `*mut Interpreter` set before calling into native code.

For the typed-ABI pointer-argument extension used by `import[cpp-dll]`/`import[cpp-lib]` (`resolve_typed_ptr_arg`, zero-copy vs. shadow-conversion, write-back), see the `c-abi-interop` skill.

---

## Key File Locations

| Subject | File | Notes |
|---------|------|-------|
| Value enum + Interpreter struct | `src/interpreter/mod.rs` | All shared types |
| Statement dispatch | `src/interpreter/exec.rs` | `exec()` + all `exec_*` methods |
| Expression evaluation | `src/interpreter/eval.rs` | `eval()` + slice helpers |
| Function call + closure | `src/interpreter/functions.rs` | `exec_fn_evaled`, `bind_args`, closure capture |
| Class instantiation + method dispatch | `src/interpreter/classes.rs` | `instantiate`, `lookup_method_in_class` |
| Operators + display | `src/interpreter/ops/` | `apply_binop`, `is_truthy`, `type_name` |
| Lexical scope | `src/interpreter/scope.rs` | `push/pop_scope`, `assign_var` |
| Exception machinery | `src/interpreter/exceptions.rs` | `make_error_class`, sentinel string |
| Async task threads | `src/interpreter/async_mgr.rs` | `AsyncManagerData`, `SendableEnv` |
| Native ABI: tables, arena, entries | `src/interpreter/native_api/mod.rs` + `callbacks/` | `ArCallbacks`, `ArRuntime`, `ArRelay`, `call_tl_entry` |
| PyO3 interop | `src/interpreter/py_interop.rs` + `py_interop/` | `load_py_int_module`, value conversion |
| Debugger | `src/interpreter/debugger.rs` | `break_point`, step mode |
