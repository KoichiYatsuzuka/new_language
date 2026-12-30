---
name: type-checking
description: Use when modifying src/type_check/ (the static type checker) — internal type representation (InferredType), annotation syntax, inference rules, type compatibility/coercion, type-guard narrowing, access control, overload resolution, or any StaticTypeError/TypeErrorKind variant. Also use when deciding what the checker currently does NOT verify.
---

# Arrow Type System

Reference for the static type checker (`src/type_check/`). Describes the internal type representation, annotation syntax, inference rules, compatibility rules, and all error kinds.

---

## Internal Type Representation (`InferredType`)

The type checker works with the `InferredType` enum defined in `src/type_check/types.rs`.
An annotation string is parsed by `InferredType::from_ann`, implemented in `types/annotation.rs`. The error kinds are grouped by subject in
`errors/` (`call` / `mutability` / `annotation` / `definition` / `operation` / `warning`; `TypeErrorKind` in `errors.rs` wraps
them). Name resolution per module (`is_module`, `module_member`, `enter` / `leave`) is `ModuleScopes` (`registry/scopes.rs`,
reached as `registry.scopes`).

| Variant | Meaning |
|---------|---------|
| `Int` | `int` primitive |
| `UInt` | `uint` (`uint(..)`, `id(x).value`). `Int` → `UInt` is accepted as-is; `UInt` into an `int` place (binding / argument / return / field / element / index / dict key) and as an arithmetic, ordering or `in` operand gets a `uint_to_int` mark on the expression (`uint_into_int` / `uint_operand` / `uint_index`; runtime `Op::UIntToInt`, open_bugs.md #1). `==` / `!=` are not marked. `u += 1` marks the statement's node-id. C ABI `uint8`..`uint64` stay `Int` |
| `Float` | `float` primitive |
| `Str` | `str` primitive |
| `Bytes` | `bytes` primitive — immutable byte string (`s.encode(enc)` / `b.decode(enc)`; index and iteration give `int`; ffi plan 3-1) |
| `Ptr(Box<PtrElem>)` | `Ptr[T]` — external memory (ffi plan 3-3). `PtrElem` keeps the C width (`Num("int32")`), `Void`, `Type(struct)` or `Unknown` (bare `Ptr`, type tests only). Any `Ptr` → `Ptr[void]` implicitly; back only via `mustbe Ptr[T]`. Methods `release` / `to_list` (`list[T]`) / `to_bytes` (char elements only) — others are `PtrMethodUnavailable`; `Ptr[int]` is `PtrElemNotCType` |
| `Bool` | `bool` primitive |
| `None` | `None` value |
| `List` | Untyped list |
| `ListOf(T)` | Homogeneous list — all elements are `T` |
| `Set` | Untyped set |
| `SetOf(T)` | Homogeneous set |
| `FrozenSet` / `FrozenSetOf(T)` | `frozenset` / `frozenset[T]` (python_builtins_plan.md 3-1). Mirrors `Set` / `SetOf` at every site; not assignable to/from `set[T]`. Set operators keep the left operand's kind; `==` and `<=` between set and frozenset are allowed (`binop.rs`) |
| `PyList(T)` / `PyDict(K, V)` / `PySet(T)` | `py_list[T]` / `py_dict[K, V]` / `py_set[T]` — the value is a CPython list / dict / set (`Value::PyObject`; pandas_import_plan.md D-12 / 2-7). Not assignable to/from Arrow collections (the cast `=>` converts: `py_collection_cast` in `infer.rs`); an Arrow collection as an element is `ArrowCollectionInPython`. Element `Unresolved` = the bare name, only valid in type tests. Python-semantics operators (`py_collection_binop`), closed method table `names::PY_COLLECTION_METHODS` with return types in `py_collection_method_return`. Bound with `mut` (`holds_cpython_object`) |
| `Bytes` | `bytes` (3-1): index → `Int`, slice / `+` / `*` → `Bytes`, iteration → `Int`, `x in b` needs `Int` or `Bytes` (`binop.rs`); method results in `builtin_collection_method_return`: a few special cases (set `union` → None, `Option` from `dict.get` …), then **the shared signature table** `builtin_method_sigs.rs` (`table_method_return`; str / list / dict / set / frozenset / bytes / fixed_list / generator / Result, type variables `T` / `K` / `V` / `E` substituted from the receiver). The VS Code extension reads the same table (`ar_builtin_methods`) for `.` completion and hover (open_bugs.md #66). ⚠ Parameter types in the table are display only; argument checks stay in `check_builtin_collection_method_args`. A new runtime method needs a row (test `every_builtin_value_method_has_a_signature`) |
| `Dict` | Untyped dict |
| `DictOf(K, V)` | Dict with key type `K` and value type `V` |
| `Tuple(Vec<T>)` | Fixed-length tuple with per-element types |
| `Union(Vec<T>)` | Union of two or more types |
| `TypeVal` | A type value (class/type object) with unknown inner type |
| `TypeValOf(T)` | A type value that constructs/represents `T` (e.g. the class `Vec2D` itself) |
| `SelfType` | The `Self` placeholder inside a class body |
| `NamedInstance(name)` | An instance of the named class/newtype |
| `Namespace(map)` | An imported module; members are accessed by name |
| `Function { params, return_type }` | Typed function value |
| `Any` | Escape hatch — matches everything but blocks operations |
| `Unresolved` | Unknown type (inference could not determine); silently passes checks |

### `Option[T]` shorthand

`Option[T]` is syntactic sugar for `Union[T, None]`. The Display implementation shows a `Union[T, None]` back as `Option[T]`.

### `Function` variant

```
Function {
    params: Option<Vec<FnTypeParam>>,   // None = bare `function` (untyped), Some = typed
    return_type: Box<InferredType>,
}
```

Each `FnTypeParam` has `name: String`, `mutable: bool`, and `ty: InferredType`.

---

## Type Annotation Syntax

Annotations appear in source code as strings and are parsed by `InferredType::from_ann()` and the parser's `parse_type_expr()`.

### Primitive types

```
int   float   str   bool   None   Any   Self
```

### Collection types

```
list                      # untyped
list[int]                 # ListOf(Int)
set[str]                  # SetOf(Str)
frozenset[str]            # FrozenSetOf(Str)
py_list[int]              # PyList(Int) — a CPython list (D-12)
dict[str, int]            # DictOf(Str, Int)
tuple[int, str, float]    # Tuple([Int, Str, Float])
```

### Union / Optional

```
Union[int, str]           # Union of int and str
Option[int]               # Union[int, None]  (sugar)
```

### Type values

```
type               # bare TypeVal — any class/type object
type[Vec2D]        # TypeValOf(NamedInstance("Vec2D"))
```

### Function types

Two syntaxes — positional (`[...]`) and named (`{...}`):

```
function[int, str]->bool              # positional params, named param1/param2/…
function[let x:int, mut y:str]->bool  # with mut/let qualifiers
function{let x:int, mut y:str}->bool  # named params (keyword-arg style)
function->int                         # no params, returns int
function                              # bare function — no param/return info
```

`let` qualifier = immutable argument. `mut` qualifier = mutable argument (call site must pass a `mut` variable).

### Named class / newtype

Any identifier starting with an uppercase letter and containing only alphanumerics/underscores is parsed as `NamedInstance("Name")`.

### Template parameters

Template params are written with `[T: Trait and Trait2]` syntax on function/class definitions. Multiple constraints are joined with `and`. They are resolved at parse time and stored in `TemplateParam { name, constraints }` on the AST node, but the static type checker currently treats template-parameterised values as `Unresolved`.

---

## Type Inference Rules

Defined in `src/type_check/infer.rs` (`infer` itself; helpers per topic in `src/type_check/infer/`). The checker calls `infer(expr)` recursively.

### Literals

| Expression | Inferred type |
|------------|--------------|
| `42`, `-1` | `Int` |
| `3.14` | `Float` |
| `"hello"` | `Str` |
| `True` / `False` | `Bool` |
| `None` | `None` |

### Collection literals

- **List**: if empty → `List`; if all elements have the same type `T` → `ListOf(T)`; otherwise → `List`.
- **Set**: same rule as list, yields `Set` or `SetOf(T)`.
- **Tuple**: always `Tuple([t0, t1, …])` with per-element inference.
- **Dict**: if all keys have type `K` and all values have type `V` → `DictOf(K, V)`; otherwise → `Dict`.

### Identifiers

Returns the type recorded in scope; if not in scope, the function-value type from `visible_fn_sigs`
(else `Unresolved`). A name **not in scope** always goes through `check_name_defined` (`infer/names.rs`,
rule in the `type_check::names` module doc, `implementation_plans/name_scope_plan.md` phase 1), and so does an
assignment target (`x = ..` / `x += ..`). It passes only for: runtime builtin names, class / trait /
protocol / template names, visible type variables, `Self`, `_`, and — **inside a deferred body**
(`fn` / `gen` / method body, `CheckState::in_deferred_body`) — a **top-level binding of the current module**
(`module_toplevel`, `names::collect_toplevel_bindings`; this is the forward reference). Everything else is
`UndefinedName`, or `BareClassMember` when the name is a member of the class being checked
(`write `self.x` / `C.K``).

- ⚠ Top-level code may not read a later binding (functions are not hoisted at run time either).
- ⚠ There is no "declared somewhere in the program" fallback any more (removed in 1-4): it let other
  functions' locals, block-leaked names and class fields count as defined.
- ⚠ The same undefined name is reported once per statement (`already_reported_undefined`).
- ⚠ Class / trait bodies do **not** declare their members (fields, methods) as variables
  (`CheckState::in_class_body`); member types come from the registry.

### Attribute access (`obj.attr`)

- If `obj` is `Any` → `OperationOnAny` error.
- If `obj` is `Union` → `OperationOnUnion` error.
- If `obj` is `Namespace` (imported module) → returns the member's recorded type.
  ⚠ `Namespace(members, closed, vars)`: the third field (`ModuleVars`) carries the **attribute** (`VarAttr`:
  `Const` / `Let` / `Mut` / `Imported`) of each module global. Member types and attributes of globals come
  from the scope the module body was checked in (`annotate_module_body` stores `module_globals` before
  restoring the importer's scopes), so unannotated and `mut` globals are typed too.
  ⚠ `annotate_module_body` checks the body on a scope stack holding **built-in names only**
  (`CheckState::swap_scopes(builtin_globals)`), and reports the body's errors as the importer's errors
  (Arrow source modules only; foreign stubs report only instantiation errors) — known_bugs.md #21. Writes through `g.X` are decided by the
  attribute (`check_immutable_field_assign` / `readonly_on_path`); `from g import X` declares `X` with
  `contents_mutable` from the original attribute (`VarInfo::contents_mutable`, `declare_imported`).
- If `obj` is `NamedInstance(cls)` → access-control check runs (see below) → returns `Unresolved` (field type resolution is partial).
- **enum**: a member's type is the enum type itself (`Color.Red : NamedInstance("Color")`).
  Members are read only from the type value (`TypeValOf(Color)` → `registry.enum_members`);
  from a `Color` value only `value: int` (`class_field_details["Color"]`). So `m.Red` and
  `Color.value` are `NoSuchMember`, matching the runtime. A member is a **value** and implicitly
  `const`: assigning to it is `AssignToConst` (the same rule as a class `const`), and `value` is immutable (`class_fields[enum] = {value: false}`, so
  `Color.Red.value = 5` / `m.value = 5` are `AssignToImmutableField`; the runtime field is `let` too). ⚠ The old internal type
  `enum_item_Color` (and its `enum_item_X → X` upcast) was removed — see
  `implementation_plans/enum_member_type_plan.md`.

### Unary operators

| Operator | Input | Result |
|----------|-------|--------|
| `-` | `Int` | `Int` |
| `-` | `Float` | `Float` |
| `not` | any | `Bool` |
| `~` | any | `Int` |
| any | `Any` | error `OperationOnAny` |
| any | `Union` | error `OperationOnUnion` |

### Binary operators

See the table below. `Any` or `Union` on either side → error (explicit downcast required).

| Operators | Condition | Result |
|-----------|-----------|--------|
| `==`, `!=`, `<`, `>`, `<=`, `>=`, `and`, `or`, `in`, `not in` | — | `Bool` |
| `+` | `int + int` | `Int` |
| `+` | `float + float`, mixed int/float | `Float` |
| `+` | `str + str` | `Str` |
| `+` | `bytes + bytes` | `Bytes` (mixing `bytes` and `str` is an error) |
| `-`, `*` | int, int | `Int` |
| `**`, `**=` | int, int | `Int` when the exponent is a non-negative int literal, else `Union[int, float]` (`int_pow_result`, known_bugs.md #44) |
| `-`, `*`, `**` | float or mixed | `Float` |
| `/` | any | `Float` |
| `//`, `%` | `int, int` | `Int` |
| `&`, `\|`, `^`, `<<`, `>>` | — | `Int` |
| `\|`, `&`, `^`, `-` (set–set) | `Set, Set` | `Set` |

Ordered comparisons (`<`, `>`, `<=`, `>=`) are only valid between: `int/int`, `float/float`, `int/float`, `float/int`, `str/str`, `bytes/bytes`. Any other pair → `IncompatibleComparison` error.

**Equality** (`==` / `!=` / `in` / `not in`, `check_equality` in `binop.rs`; D-15): a comparison that can never be true is
`CrossTypeEquality`. `in` compares the left operand with the element type. It passes when (in order):

1. a type parameter appears on either side (the instantiated body is checked instead), or either side is opaque
   (`Unresolved` / `Protocol` / `Intersection` / …; protocol names are resolved first, so protocol parameters are opaque too);
2. same type; 3. numeric family (`int` / `float` / `complex`, not `bool`);
4. either side declares an `__eq__` accepting the other — for a trait-typed side, the trait's own `__eq__`;
5. one instance can have both types (`instances_may_coincide`): subtype either way (class ↔ implemented trait with its type
   arguments, exception hierarchy, Python class hierarchy), or two different traits (a class may implement both;
   `Exception` counts as a trait);
6. same kind of container whose elements pass 2, 5 or are opaque (`containers_may_equal`; element `__eq__` is not used at
   run time, so it is not considered).

Still rejected: two classes neither of which is a subtype of the other, a trait and a class that does not implement it, and
a trait value against a type only some implementer's `__eq__` accepts (decided, `implementation_logs/trait_equality_plan.md` #4:
narrow with `is` first, or declare `__eq__` in the trait).

### Function calls

Handled by `infer_call()`:

1. If the callee's inferred type is `Function { params: Some(ps), return_type }` (a function-type variable), `check_fn_type_call` validates argument count, types, and `mut` requirements. Returns `return_type`.
2. If callee type is `Function { params: None, .. }` → returns `Any` (untyped function).
3. Otherwise, the callee name is looked up in `fn_sigs` (⚠ only a real function name: `x.f(..)` on a value does not look up `f`, `method_of_value`). If a single overload matches the argument count, its return type is returned; if multiple overloads exist and exactly one matches count, returns that one's return type; otherwise `Unresolved`.
4. If the callee name is a known class name → returns `NamedInstance(name)`.
5. **Built-in functions** (callee is a bare name that no user `fn` / variable shadows):
   `zip` / `map` / `tuple` build their result from the arguments; the functions that take an iterable (`sum[T]`, `sorted[T]`,
   `next[T]` …, open_bugs.md #201) are declared as templates and `T` is decided from the argument types
   (`call_check/builtin_templates.rs`; the float / complex `sum` is then renamed to `sum[float]` / `sum[complex]` by
   `src/builtin_instances.rs`, so an empty list gives `0.0` / `0j`); every other built-in returns the
   type declared in **`src/built_in_stab/builtins.ars`** (`builtin_fn_return` →
   `builtins::return_type`): `open` → `FileObject`, `repr` / `getenv` → `str`, `id` → `pointer`,
   `print` / `close` → `None`. Declarations without `->` (`parse_ar`, …) stay `Unresolved`,
   and functions named like a type (`int`, `list`, … — `builtins::is_conversion`) are conversions,
   not typed from the file (`int`/`float`/`str`/`bool` use the "calling a type value" rule).
   `builtins.ars` is the single declaration file for both the checker and the VS Code extension's
   hover/completion (the wasm exports the same text via `ar_builtins`).
   **Arguments** of those calls are checked against the declared parameters
   (`check_builtin_call`): fixed parameters go through `check_fn_type_call` (count, keyword names,
   types — `open("a", 1)`, `close("x")`, `repr(1, 2)` are errors); a `let ...: T` parameter
   (`print`, `zip`) means *any number of positional arguments*, each checked against `T`, and keyword
   arguments / `... =` are rejected. Unlike a user function's variadic (`f(... = a, b)`), these are
   called with plain positionals. Conversions (`int(x)` …) are not checked. `range` / `len` are
   checked through their global function type. ⚠ What the stub cannot express is not checked:
   which built-ins accept keyword arguments at runtime (only `open` / `enumerate` — `repr(value = 1)`
   passes statically and fails with `VmForceError`), and `enumerate`'s `start` being keyword-only.

### Expression forms (`block:`, `if:`, `for:`, `while:`, `match:` as expressions)

When these appear as expressions with an optional `->Type` annotation:
- If `->Type` is present → `InferredType::from_ann(type)` or `Unresolved` on failure.
- If no annotation → `Unresolved`.

The bodies are still checked recursively.

### Slice (`a[i:j:k]`)

Inferred as `NamedInstance("slice")`.

### Type guard (`x is T`, `x is not T`)

Both yield `Bool`.

### Cast

`value as Type` → `InferredType::from_ann("Type")` or `Unresolved`.

---

## Type Compatibility (`type_matches`)

Defined in `src/type_check/type_utils.rs`. Returns `true` when `arg_ty` satisfies `expected`.

Rules applied in order:

1. `arg_ty == Unresolved` → **compatible** (unknown type passes anything).
2. `expected == Any` → **compatible** (Any accepts everything).
3. `arg_ty == expected` → **compatible** (exact match).
4. `expected == TypeVal` → compatible if `arg_ty` is `TypeValOf(_)` or `TypeVal`.
5. `expected == TypeValOf(E)` → compatible if `arg_ty` is `TypeVal` (untyped) or `TypeValOf(A)` where `A` is compatible with `E` via `type_val_compatible` (see below).
6. Collection coercions:
   - `ListOf(_)` ↔ `List` (both directions)
   - `ListOf(A)` ↔ `ListOf(E)` recursively
   - `SetOf(_)` ↔ `Set` (both directions)
   - `SetOf(A)` ↔ `SetOf(E)` recursively
   - `DictOf(_, _)` ↔ `Dict` (both directions)
   - `DictOf(AK, AV)` ↔ `DictOf(EK, EV)` recursively on both key and value
7. `arg_ty == Union(as)` → compatible if **every** member of `as` is compatible with `expected` (`Option[int]` → `Union[int, str, None]`, `Option[Ptr[Db]]` → `Option[Ptr[void]]`). ⚠ Before `ffi_value_exchange_plan.md` 7-15 a Union argument was matched as a whole against one member of the expected Union, so it only fitted the same Union.
   Then `expected == Union(ts)` → compatible if `arg_ty` is compatible with any member of `ts`.
8. If `arg_ty == NamedInstance(C)` and `C` has a `__cast__[ExpectedType]` method → **compatible** (implicit cast path).
9. Otherwise → **incompatible**.

### Protocols (`src/type_check/stmt/protocol.rs`)

`InferredType::Protocol(name, args)` — `args` are the type arguments of a generic protocol (`protocol Holder[T]:`,
pandas_import_plan.md 6-5; empty otherwise). `resolve_protocols` turns the `NamedInstance` / `GenericInstance` that
`from_ann` produces into `Protocol`.

- **One rule**: `protocol_misses(ty, name, args)` lists why `ty` does not satisfy the protocol (`None` = no information,
  treated as satisfied). `check_protocol_conformance` reports the list, `satisfies_protocol` tests it is empty.
- Type parameters are replaced by the arguments (`protocol_subst`; a bare generic protocol in a type test reads them as
  `Unresolved`). The members of a protocol-typed value are read the same way (`protocol_members`): method calls on it are
  checked against the requirement's signature (`check_protocol_method_call`) and fields have the substituted type.
- A method call on an **instance** whose class method table lacks the method — a trait-typed value (`s: Shape`) or a class
  using a trait's default method — is checked against the trait's declared signature (`check_instance_method_call` →
  `trait_method_sigs_of`, which walks the bases; traits with type parameters are skipped). The class definition check
  already guarantees implementations return the declared type (speed_plan.md D-11 / U-3; it used to be `Unresolved`).
- Methods match by **subtyping** (`method_sig_matches_protocol`): parameters may be wider, the return narrower; names and
  counts must match. Fields must have the same type both ways.
- Self-referential protocols stop through `TypeChecker::protocol_assumptions` (a pair being checked is assumed to hold).
- Annotations must give every type argument (`ProtocolTypeArgCount`); `x is Holder[int]` is `GuardTypeNotTestable`.
- Built-in values conform through **one table**, `src/type_check/builtin_members.rs` (`members_of(kind)` → `Member`s;
  `shape_of(ty)` gives the kind and element types, `Member::sigs` the signatures; parameters are positional-only = empty
  names, which `method_sig_matches_protocol` does not compare). The runtime uses the same table: `x is P`
  (`Interpreter::builtin_kind_of_value`) and direct calls `xs.__len__()` (`classes/builtin_member_methods.rs`,
  `call_builtin_member`); statically `builtin_member_call` types those calls. `interpreter::tests::classes::
  builtin_member_table_is_dispatched` checks every member is callable at run time.
- Built-in protocols (`Iterable[T]` / `Sequence[T]` / `Mapping[K, V]` / `Sized` / `Supports*`, 6-7) are declared in
  `src/built_in_stab/builtins.ars`; `collect_builtin_types` registers them (parameters positional-only) and
  `TypeChecker::new` puts them in the global scope. A user declaration of the same name removes the built-in
  (`TypeRegistryBuilder::shadow_builtin_protocol`; at run time `type_answer` uses whatever the name is
  bound to). `iter_element_type` / `protocol_subscript` type `for` and `xs[i]` on protocol-typed values.

### `type_val_compatible`

Used when checking `TypeValOf(arg)` against `TypeValOf(expected)`:

1. Exact name match → true.
2. Traverse the `new_type_originals` chain of `arg_name` until `expected_name` is reached → true.
3. Check `class_bases[arg_name]` for direct base match → true.

---

## Type Narrowing (Type Guards)

### `if x is T:` narrowing

When an `if` branch condition is `x is T` where `x` is a simple identifier:
- A new scope is pushed for the branch body.
- `x` is re-declared with type `T` (exactly, not inferred from the Union).

### `if x is not T:` narrowing

Requires `x` to have a `Union` type:
- Removes `T` from the union members.
- If one member remains → narrows to that single type.
- If zero members remain → `Unresolved`.
- If `x` is not `Union` (and not `Unresolved`) → `IsNotOnNonUnion` error.

### Later `elif` / `else` (open_bugs.md #69)

`check_if` carries what a **false** guard proves into the following branches (`guard_false_side` /
`result_guard_false_side` in `stmt/check/branches.rs`):
- `x is T` with `x: Union[..]` → the rest is the union without `T` (`Union[int, float, str]` minus `str` →
  `Union[int, float]`); `x is not T` → `T`. Declared in a scope around the later `elif` **condition** and body, and in `else`.
- `r.is_OK()` false → `r` is the `Err` inner value (`declare_result_narrowed(.., false)`), `r.is_ERR()` false → the `Ok`
  inner value. Only in later `elif` **bodies** and `else` (an `elif r.is_ERR()` condition reads the `Result` itself).
- The chain itself is `check_if_chain` (shared with `if` expressions `->T`); it returns the rests.

### Early return, `while`, re-assignment (open_bugs.md #33)

- **Early return**: `check_if` with no `else` whose every branch cannot fall through (`can_fall_through`) declares the rests in
  the **current** scope (until the enclosing block ends). `Result` rests only for immutable variables. At module top level
  (`scope_depth() == 0`) only immutable variables (later function bodies would read a narrowed `mut` global).
- **`while`**: `check_while_cond` narrows the body by the condition's guard (statement and `WhileExpr`).
- **`VarInfo::narrowed_from`** (set by `declare_narrowed` / `declare_result_narrowed`) is the pre-narrowing type. `Stmt::Assign`
  checks against it, and an assigned value of a different type calls `CheckState::widen_narrowed`, which restores every
  narrowed entry down to the declaration (skips `result_inner` entries).
- **Loops** (`for` / `while`, statement and expression) run through `with_loop_recheck`: if the body widens a narrowing made
  outside the loop (`widen_log` depth ≤ loop depth), the diagnostics / bindings / uses of that pass are rolled back and the body
  is checked again with the widened type (the next iteration reads the re-assigned value).
- Re-checking a narrowed variable is allowed: `is not` on a narrowed non-union is not `IsNotOnNonUnion`; `r.is_OK()` /
  `r.is_ERR()` on a `Result`-narrowed `r` reads the `Result` itself (`keep_result_read`: no `result_inner` mark on that read).
- ⚠ Calling a nested function that re-assigns a narrowed captured `mut` does not widen the narrowing at the call (same as inside a branch).

### `match x:` with type arms

`case` with the name of a type is `CaseTypePattern` unless the subject can be a type value (`check_case_type_pattern`; open_bugs.md #155).
`is Type` arms in a `match` statement narrow `x` inside that arm's scope the same way as `if x is T`.

---

## Function Definitions — Required Annotations

Every parameter except `self` **must** have a type annotation (`: Type`). The function **must** have a return type annotation (`-> Type`). Missing annotations generate:
- `MissingParamTypeAnn { func_name, param_name }`
- `MissingReturnTypeAnn { func_name }`
- `MissingReturn { func_name, expected }`
- `ExprMayEndWithoutValue { keyword, expected }`
- `MisplacedJump { keyword, place }`
- `NegativeUInt { value }`

Generator functions (`gen`) are subject to the same requirement; the missing annotation targets the yield type.

`self` parameters are implicitly typed as `NamedInstance(current_class_name)`.

---

## Metafunction bodies (`meta_expand/body_check.rs`, `type_check/meta_bodies.rs`)

Bodies of metafunctions (`meta` / `pre`) are checked **before** expansion (`meta_expand::check_bodies`, called by the CLI, the
wasm frontend and the REPL session), called or not, imported modules included. `body_check.rs` copies each metafunction to an ordinary
`Stmt::FnDef` (the same copy the expander runs) and builds a program that holds only what is visible while expanding: the prelude
(`compile_error` / `gensym` / `literal`), other metafunctions, `const`s and names of modules that have metafunctions. `TypeChecker::meta`
(`MetaScope`) is set only during this check. Any other top-level name is `RuntimeNameInMetafunction`.

- What `reflect(X)`, its elements and `Code` have (names, types, which kinds) is one table: `type_check/meta_members.rs`. The runtime
  (`Projection::from_name`) and the checker (`meta_bodies::attr_type`) both read it; `meta_expand/tests/meta_members.rs` compares it
  with real values.
- `quote` takes `Code` (`QuoteNotCode`) and counts as returning it; `<! !>` takes what `meta_expand::code::splice_tokens` can turn into
  tokens (`NotSpliceable`). A `Union` with one such member passes (`.type` is `Option[type]`); `None` then stops the expansion.
- Each line of a `code:` block is read by the real parser (`parser/fragment.rs`, called from `meta_bodies::check_code_block`): it is put
  after every opening where a line (`LINES`) or a part of a line (`PARTS`) can stand, and is `InvalidCodeLine` only when parsing stops
  inside it after all of them. Splices are replaced by a token of their type (`stand_in`); after one of unknown content the line is cut.
  Blocks given directly to `quote` (`MetaScope::placed`) are whole lines. `parser/fragment/tests.rs` feeds it every line of `gate/`:
  when syntax for a new place is added (a new kind of block, a new clause), add its opening to `LINES`.
- Uses in ordinary code (placing calls and metafunction decorators, `MetaUse`) are checked against the same signatures: a call as an ordinary
  call, a decorator by `check_decorator` (`MetaDecoratorTarget` / `MetaDecoratorArity`). Which `@name` is a metafunction is decided by the
  expander (`meta_expand/split.rs`), so this check looks the name up itself. Modules that have metafunctions are imported into
  the program with only their metafunctions and `const`s typed (`module_view`). Uses placed by `quote` are checked while expanding, by the
  run-time rule (`Interpreter::check_arg_types`).
- Every parameter needs a type (`MissingParamTypeAnn`); a return type may be left out. For several kinds write
  `Union[meta_class, meta_function]`: names that every kind has can be read (`MetaMemberNotInAll` otherwise), and `m.kind == "meta_class"`
  narrows like `m is meta_class` (`meta_bodies::kind_test`). `compile_error(..)` does not fall through.

## Class and Trait Type System

### Signature collection (pre-pass)

Before checking, `TypeRegistryBuilder::collect` (`registry/builder.rs`) scans all `FnDef`,
`ClassDef`, `EnumDef`, `TraitDef`, and `NewTypeDef` statements recursively. It populates:

- `fn_sigs`: `name → Vec<FnSig>` for overloaded resolution — **top-level (and module / template) functions only**.
  Nested `fn` / `gen` (inside a function body, `TypeRegistryBuilder::fn_depth`) are not stored: the checker builds
  their signature when it checks the definition (`TypeRegistry::sig_of`) and declares it in that scope
  (`CheckState::declare_local_fn`). Look signatures up by name with `TypeChecker::visible_fn_sigs`, never
  `registry.fn_sigs` directly (name_scope_plan.md 1-7).
- **Groups of nested functions** (name_scope_plan.md phase 3): `check_stmts` pre-declares a run of back-to-back
  `fn` / `gen` definitions (`decl_names::fn_group_len`; a decorator or template breaks the run) before checking their
  bodies (`predeclare_fn_group`), so members may call each other. The VM compiler uses the same function
  (`note_fn_groups`) — keep them one function, or the checker passes code the runtime cannot run.
- `class_method_sigs`: `class → method → Vec<FnSig>`.
- `known_class_names`: set of all class/enum names.
- `enum_members`: `enum → (member → type)`; the type is the enum type itself. Only top-level enums (and the first nested one of a name); the members of
  an `enum` declared in a function or a block come from the scope (`TypeChecker::enum_members`, `CheckState::declare_local_enum`).
- `class_bases`: `class → [base names]`.
- `class_fields`: `class → (field_name → is_mutable)`.
- `class_member_access`: `class → (member_name → Accessibility)` (only non-Public members stored).
- `class_static_methods`: `class → {static method names}`.
- `new_type_originals`: `newtype_name → original_name`.
- `known_protocols`: `protocol → ProtocolInfo`.

**These are the only writes.** `build()` then freezes the map set into a `TypeRegistry`
that exposes `&self` getters only (`is_known_class` / `class_methods` / `class_bases` /
`member_access` / `is_static_method` / `protocol` / …), so checking can never mutate it.
The checker's other state lives in `CheckState` (scopes + current fn/class cursor) and
`Diagnostics` (collected errors/warnings); the three never reference each other.

### Field declarations

Fields are declared with `let`, `mut`, or `const`:

| Kind | Mutable | Default allowed |
|------|---------|-----------------|
| `let` | No | No — `FieldDefaultNotAllowed` error |
| `mut` | Yes | No — `FieldDefaultNotAllowed` error |
| `const` | No | Yes |

### `__cast__` method

A class `C` with method `__cast__[T]` can be passed wherever `T` is expected. The template parameter name (e.g. `T`) maps to the storage key `__cast__[T]` in `class_method_sigs`.
`user_cast_method` / `cast_among` find it by the spelling for types that are not classes, and by the declared return type for classes
(`__cast__[Point]` of a class in `shapes` gives `shapes.Point`, not the entry's `Point`; open_bugs.md #161); `=>` uses the same rule. At a `let` parameter the checker flags the argument expression (`AstAnnotations::arg_casts`: node_id → method name,
`mark_arg_cast`); the VM and the tree walk call the method right after evaluating the expression, and native codegen leaves a function that
contains such an argument in the VM (open_bugs.md #65 / #66, 2026-12-23). Values whose type is unknown are converted at the binding
(`Interpreter::cast_for_param`).

### Access control

Sections `public:` / `private:` / `protected:` set `Accessibility` for all members that follow until the next section. Default is `Public`. Enforcement rules:

| Level | Can access from |
|-------|----------------|
| `Public` | Anywhere |
| `Private` | Only methods of the same class (`current_class_name == class_name`) |
| `Protected` | Same class or a direct subclass (single-level base check) |

Violations produce `PrivateAccessError` or `ProtectedAccessError`.

Access control is checked statically only for attribute accesses on `NamedInstance` values (`Expr::Attr`).

### Immutable field assignment

Assigning to a `let` field (`obj.field = val`) outside `__init__` produces `AssignToImmutableField`. Inside `__init__`, `let` fields can be freely set.
Assigning to a `const` member is `AssignToConst` on every path, including `__init__` and the class name (`Counter.LIMIT = ..`).
A `const` is immutable as a whole: writing into it (element / field / mutating method) is `ModifyConst`, whatever the root binding.
⚠ `path_is_mutable` does not treat a type value or a module as a value binding (`Counter.items.append(..)` on a `static mut` is fine).

### Static methods

A `static` or `class_method` function called on (or read from) an instance → `StaticMethodOnInstance` error
(`check_class_function_on_instance`; not for CPython classes). They must be reached through the class name. Read as a value, `C.m` is typed
by `class_function_type` (open_bugs.md #82, 2026-12-23): `class_method` without `cls`, `static` as written, an ordinary method with the
instance as the first parameter.

Through a **trait's name** (`Named.mk(..)`, `m.Named.mk`) `check_trait_name_member` (`call_check/receiver.rs`) allows `class_method` and methods
with a body; a `static fn`, an abstract method and any method of a trait with type parameters are `TraitMethodThroughName` (open_bugs.md #94).
Only the written name is checked: a `type[Named]` variable (`cls`) may hold a class. `methods_by_name` gives the signatures. At run time the
bodies come from `src/trait_class_fns.rs` (module-level `Named$class$mk`, same node ids as the trait body) and `Interpreter::call_trait_method`.

A trait's own body is checked with `self` as the trait; only members the trait declares exist there (`NoSuchMember`, open_bugs.md #97).

### `Self` type

**In types** (open_bugs.md #96, 2026-12-23) the registry keeps `Self` as written (`SelfType`), and every consumer reads it as the class it
looks from, with `type_subst::self_subst(instance)`:

- Members of a value: `class_and_subst(ty)` puts `Self → ty` in its table (fields, operator methods, bound methods); `declared_field_type`,
  `class_descriptor` and the protocol conformer do the same for a class name. `check_method_sigs_of` reads the whole signature
  (`FnSig::subst`), so `list[Self]` / `Option[Self]` / variadic elements / overloads work. A new consumer of `class_fields` /
  `class_method_sigs` must do this too, or it reports `expects 'Self' but got 'C'`.
- Annotations written in a class body: `resolve_self_type` / `resolve_self_in_sig` (parameters, `let x: Self`, `yield`, `->Self` block
  expressions, `mustbe` / `=>`, nested functions). In a trait body there is no current class, so `Self` stays unresolved.
- A parameter written exactly `Self` accepts only the same class: another class, a `new_type` of it, or a non-instance value is
  `SelfTypeMismatch`. A trait's `-> Self` is still implemented only by `-> Self` (`check_trait_conformance` compares the written types).

**As a value** (#80) `Self` in a function body is `type[C]` (`self_class_type`), and so is `cls: type[Self]`. Calling a class value (`Self(..)`,
`cls(..)`, `let K = C; K(..)`, `ks[0](..)`) is checked like `C(..)` (`call_class_value`). The parser rejects the value outside function
bodies (`Parser::self_value`).

---

## New Types

`new_type Name = OriginalType` creates a named alias. The checker:
- Registers `Name` in `known_class_names`.
- Stores `Name → OriginalType` in `new_type_originals`.
- Copies `OriginalType`'s method signatures to `Name`.
- `TypeValOf(NamedInstance("Name"))` is compatible with `TypeValOf(NamedInstance("OriginalType"))` through the chain traversal in `type_val_compatible`.
- A `new_type` value stored where its parent type is expected is flagged (`accept_as_base` → `AstAnnotations::as_base`). When the
  static type of the value is `Unresolved`, `note_maybe_base` flags the expression with the list of `new_type`s to convert
  (`maybe_base`; VM `NewTypeAsBase`, generated code `FORM_MAYBE_BASE`), and the value is converted at run time. ⚠ Call it at every new
  site that calls `accept_as_base`, before the compatibility check. Arguments of a callee whose parameter types are not known are
  converted where they are bound (`Interpreter::cast_for_param`). open_bugs.md #44.
- Type tests against an ancestor are true at run time (open_bugs.md #91; `Interpreter::type_answer` = `own_type_answer` + the `new_type`
  chain in `NewTypeParent::descs`). `guard_true_type` keeps a known `new_type` as it is; narrowing `Any` / a trait / a `Union` holding `T` to
  `T` sets `VarInfo.may_be_new_type`, and `note_new_type_read` then flags reads (`maybe_base`) when `T` is built in, or stores into a `T` place
  when it is a class. `x mustbe Self` returns the value part of the method's own class. Tests that mean "fits without conversion" (overloads, `block_return`, the Python boundary) use the exact
  `own_type_answer`.

Built-in new types pre-registered: `Path` (original `str`; renamed from `path` in ffi_value_exchange_plan.md 7-25), `Index` (original `int`), `Size` (original `int`).

---

## Built-in Types and Values

Registered at `TypeChecker::new()` in the global scope (the matching class-name side is
seeded by `TypeRegistryBuilder::with_builtins`; the exception classes come from
`names::BUILTIN_EXCEPTIONS`, the single table the runtime also reads):

| Name | Scope type |
|------|-----------|
| `int` | `TypeValOf(Int)` |
| `float` | `TypeValOf(Float)` |
| `str` | `TypeValOf(Str)` |
| `bytes` | `TypeValOf(Bytes)` |
| `bool` | `TypeValOf(Bool)` |
| `Any` | `TypeValOf(Any)` |
| `function` | `TypeValOf(Function { None, Any })` |
| `Error` | `TypeValOf(NamedInstance("Error"))` |
| `begin`, `last` | `NamedInstance("Index")` |
| `range`, `len` | `Function { params, return_type }` from `builtins.ars` (`builtins::GLOBAL_FNS` — the only built-ins that occupy a global name) |
| All exception classes | `TypeValOf(NamedInstance(name))` |

Built-in **types declared in `src/built_in_stab/builtins.ars`** (`builtins::type_decls` →
`TypeRegistryBuilder::collect_builtin_types`, plus the enum names in the global scope in
`TypeChecker::new`):
- `enum FileOpenMode` / `StartPoint` / `ByteRecognizingMode` / `Encoding` — members and `.value`
  are checked like a user enum (`FileOpenMode.bogus` is an error).
- `class FileObject` (result of `open`) — its methods `read` / `read_line` / `read_letter` /
  `write` / `write_line` are checked for existence, argument count and types; `write*` return `None`,
  the `read*` results stay `Unresolved` (text vs byte mode is a runtime choice). `write*` take
  `Union[str, bytes]`: a byte-mode file reads and writes `bytes` (`read_letter` gives one byte as `int`), and a
  text-mode `read` of non-UTF-8 is an `IOError` (ffi_value_exchange_plan.md 7-11; it used to be `list[int]` and
  a silent U+FFFD replacement).
- ⚠ These classes are collected with `foreign_depth` raised, so they are **not** in
  `arrow_class_names` (the VM must not treat `Value::FileObject` as `Value::Instance`).
- ⚠ Declaring any method closes the member set — every runtime method must be listed
  (`builtins_ars_matches_the_runtime` compares enums and `FileObject` methods with the runtime).

Other built-in runtime types usable as annotations / type guards without members being checked:
`slice`, and the built-in new_types `Path`, `Index`, `Size`, `pointer` (`BUILTIN_NEW_TYPES`;
`pointer` was missing until 2026-09-30 although the runtime registers it as `new_type pointer: uint`).

Exception classes registered: the 67 classes of `names::BUILTIN_EXCEPTIONS` (CPython 3.12's hierarchy
plus Arrow's `AccessError` / `BOFError` / `EndOfIteration` and the FFI boundary's `FfiTypeError` (a `TypeError`) / `ForeignError`;
python_builtins_plan.md 4-1, ffi_value_exchange_plan.md 7-4). `class_bases` holds `Error` followed by **all ancestors
flattened** (`names::builtin_exception_bases(name, false)`), so `let e: LookupError = KeyError(..)`
type-checks. ⚠ The `OSError` aliases (`IOError` / `EnvironmentError` / `WindowsError`) are children of
`OSError` here, not mutual bases: base walkers such as `collect_class_field_details` do not guard
against cycles (the runtime makes them mutual). Built-in exceptions also have the field `args: tuple`
(4-2; not on the `Error` trait).

⚠ **`Exception` is the base of every exception** (task 10-19): `class_implements_trait(c, "Exception")`
is true for any class that implements `Error` (built-in exceptions and user `class MyErr(Error)`), so
`let e: Exception = ValueError(..)` and passing `MyErr(..)` to an `Exception` parameter type-check.
This is answered in `class_implements_trait` rather than by adding `Error → Exception` to the base
table (that would make a cycle other base walkers don't guard against). ⚠ A class whose bases reach
`BaseException` (the built-in hierarchy) is answered from the table alone, so `GeneratorExit` is not an
`Exception`. `except m.Err as e` binds `e` with the name resolved to the module's qualified name; an
unknown `except` type is not reported while imports are unloaded (`registry_incomplete`, the editor).
The runtime counterpart is `ClassValue::is_a` (`except` matching, `x is T`, field checks).
`except Error` is rejected with `ExceptOnErrorTrait` ("write `except Exception`").

Bound methods (python_builtins_plan.md 1-10): reading `obj.m` as a value (not the callee) is typed by
`bound_method_type` — the single signature without `self` (`fn_type_of_sig(sig, 1)`, type parameters
substituted), `function` for overloads; methods of built-in values are allowed only if listed in
`names::BUILTIN_VALUE_METHODS` (otherwise `NoSuchMember`). When the receiver's path root is immutable and the
method mutates it (`all_sigs_mutate_self` / `MUTATING_COLLECTION_METHODS`), the function type carries
`mutates_immutable: Some((method, root))`; calling such a value reports `MutatingMethodOnImmutable`
(binding it does not).

Methods of built-in values, called directly (open_bugs.md #7, 2026-12-23): a name the type does not have is
`NoSuchMember` for every built-in value type (`builtin_may_have_method` looks at the per-type table, which must list
every method the runtime has — add a new method to `names.rs`, `builtin_method_sigs.rs` and, for a mutating one,
`MUTATING_COLLECTION_METHODS`). Element arguments of `list` (`append` / `insert` / `remove` / `extend`) are checked in
`call_check/builtin_calls.rs`.

Calling a field (1-11): `obj.f(x)` with no method `f` but a field / `const` / `static mut` `f` is typed in
`call_check.rs` (`method_call_info` branch) by the member's type — a `Function` type checks arguments and
returns its return type (`check_fn_type_call`), `TypeValOf(NamedInstance)` constructs, anything else goes
through `check_callable` (`'int' is not callable`).

Descriptors (1-12): `TypeChecker::class_descriptor(class, attr)` (`infer/attr.rs`) recognizes a class-level member
(`const` / `static mut`) whose declared type is a class with `__get__`. Reads (`infer_attr`, also `C.x`) and
calls (1-11 path) use `__get__`'s return type; an assignment through an instance (`check_assign` in
`stmt/check.rs`) is checked against `__set__`'s `value` type when the descriptor is a data descriptor
(`__set__` or `__delete__`), and an untyped `value` skips the check; an assignment through the class
(`C.x = d`) is checked against the declared type. `check_immutable_field_assign` lets a `const` data
descriptor be assigned (it calls `__set__`).

---

## Exception Handling

`raise expr` — the type checker calls `is_error_instance_type(ty)`:
- `NamedInstance(cls)` → checks if `cls` transitively implements trait `Error` via `class_bases`.
- `Union(types)` → all members must implement `Error`.
- Anything else → `InvalidRaiseType` error.

`except` handlers: if a handler binds a name (`except E as e:`), the variable `e` is declared as `Unresolved` (catching the exact type is not tracked yet).

---

## Tuple Unpacking

`let x, mut y = expr`:
- Every target must use `let`, `mut`, or `_` (wildcard). Bare names without qualifier → `TupleUnpackMissingQualifier`.
- If the RHS has type `Tuple([t0, t1, …])`:
  - Without wildcard: exact count match required, else `TupleUnpackArityMismatch`.
  - With wildcard (`_`): named targets must be ≤ tuple length.
- Each named target is declared with the corresponding tuple element type (or `Any` if the index is out of range).

---

## Mutability Checking at Call Sites

When calling a `function[mut x:T]->R` variable, the argument for the `mut` parameter must be a mutable variable (i.e. `Expr::Ident(name)` where `name` is declared as `mutable=true`). Any other expression → `CallMutParamWithImmutableArg`. This applies to both positional and keyword arguments. Direct
calls of functions (`check_call_args`) and methods (`check_method_mut_args`, open_bugs.md #95) follow the same rule through `check_mut_param_arg`;
a constructor call copies instead. `C.method(obj, ..)` is checked with the receiver as the first argument (`check_unbound_method_call`, #93).

`let` / `mut` is part of a signature (open_bugs.md #47 / #48, decided 2026-12-25):
- **Function types**: a function with a `mut` parameter does not go where the type says `let`; the other way does (`compatible` in
  `type_utils.rs`). A value typed only `function` / `Any` / `type` and a decorated function are checked when called
  (`interpreter/functions/let_args.rs`, `TypeError`).
- **Built-ins and operators** (#102, `call_check/let_elements.rs`): elements of a `let` container passed by `map` / `filter` / `sorted` /
  `min` / `max` to a function with a `mut` parameter, and `let` operands of `a + x` / `x in a` / `a == x` / `a[x] = v` whose special method
  takes `mut`, are `CallMutParamWithImmutableArg`. An operator with overloads is an error only when every fitting definition takes `mut`.
- **Results** (#104, `temp_writes.rs` + `refine/reach/results.rs`): a write into a value that is not held by a variable is noted while checking
  (`note_temp_write`: mutating methods, `mut self`, `mut` arguments, subscript / attribute targets), and after the program is checked
  `shared_writes` asks what the value may be the same object as. `Results` walks function bodies to a fixpoint (`Src::Param` / `Captured` /
  `Fixed`, `Flow { whole, inner }`: the value itself / what it holds); reaching a `let` is `WriteToSharedLet`. Nothing is reported when the
  result type cannot be written into. Compiled modules are read from the source in their `.arc`, so the same
  bodies are walked. `VarInfo.origins` (#182) keeps where the value of a variable that holds an iterator or a function came from
  (`Origin`), because their elements / results are not copied; writes through such a variable are asked about in the same way.
- **Traits / protocols**: a declared `let` parameter implemented as `mut`, or `self` as `mut self`, is `TraitConformanceFailed` /
  `ProtocolConformanceFailed` (`mut_breach` in `stmt/protocol.rs`, `FnSig::mut_receiver`); the other way is accepted. `x is P` at run
  time gives false for such an instance (`interpreter/protocols.rs::breaks_let`).
- **Overloads** may not differ only in `let` / `mut` or the return type, `gen` / template / decorated definitions included.
- `FnSig::decorated`: the decorator may replace the function, so calls do not get defaults, keyword order or trivial binds baked in.

---

## Overload Resolution

Multiple `fn` definitions with the same name at the same scope form an overload set. Resolution:
- If no overload matches the call's argument count → `CallArgCountMismatch` (single overload) or `NoMatchingOverload` (multiple).
- If exactly one overload matches count → type-check arguments against that overload's parameter types.
- If multiple overloads match count → `narrow_overloads_by_arg_types` (`call_check/overloads.rs`), two stages: the definitions that accept the
  argument types as they are; if none, the first one (in written order) that accepts them after a conversion (`converts_for_param`: the value part
  of a `new_type`, `__cast__[T]`, `uint` → `int`; `let` parameters only). None → `NoOverloadForArgTypes`. The run time follows the same two stages
  (`Interpreter::select_overload`). The call's type is the chosen definition's return type (`chosen_ret`), and a chosen `mut self` definition on an
  immutable receiver is `MutatingMethodOnImmutable` (open_bugs.md #62–#64, 2026-12-23).

---

## Decorator Checking

`decorator.rs` (open_bugs.md #72): each decorator is inferred as the call `dec(value)` (so overloads, classes and `__call__` instances follow the
ordinary call rules), bottom-up, and the type after the last one must fit the declaration's own type (`types_compatible`); otherwise
`InvalidDecorator` at the decorator that last changed the type. A bare `function` / `type` result is "unchanged"; an instance result counts as its
`__call__`. Calls keep being checked against the declared signature. Metafunction decorators have the same rule at expansion
(`meta_expand/signature.rs`, compared by annotation because there is no type table yet).

---

## `block_return` Restrictions

`block_return` cannot be used directly inside a `for` or `while` expression body. Use `loop_yield` instead (which accumulates values), or nest inside an `if`, `match`, or `block:` expression. Violation → `BlockReturnInLoopExpr`.

The depth counter `block_return_forbidden_depth` is incremented on entering a `ForExpr`/`WhileExpr` body and decremented on exit. It is reset to 0 on entering a function body.

---

## Import Type Tracking

When a module is imported, `collect_module_types` does a shallow scan of the module's top-level AST:

- `ClassDef` → `TypeValOf(NamedInstance(name))`
- `FnDef` → `Function { params: Some([...]), return_type }` built from the function's annotations
- `Let`, `Mut`, `Const`, `Static`, tuple targets → `Unresolved`

**Type arguments of an imported template's instance** (open_bugs.md #45 / #101 / #107): the instance is placed at the end of the
template's module, and its type arguments are spelled so that they mean the same type there (`meta_expand/type_names.rs`):
`__mod__.m.Cow` (module `m`'s class), `__mod__.__main__.Dog` (the entry's), `__mod__.__entry__.Tag` (the entry's, when another module
declares the same name), `__mod__.__builtins__.KeyError` (a built-in exception, protocol, `new_type` or enum the template's module hides with its own type, #173; registered as
`__builtins__.KeyError`, #160); the template module's own class stays bare. `module_path::strip_absolute` turns such a name back into the
registry's key, also for messages.

**Template methods and templates inside functions** (open_bugs.md #36, decided 2026-12-26). The expander places the instances before the check:
a nested `fn f[T]` gets `f[int]` right after its declaration (`meta_expand/local_templates.rs`); a method `conv[T]` gets `conv[int]` in **every**
class, trait and protocol that declares a template method `conv` (`meta_expand/method_templates.rs`), because the receiver's class is not known yet.
- `method_instances.rs` holds back the diagnostics of a method instance and reports them only when some expression uses that instance of that class;
  an unused instance that has errors is dropped before running (`drop_unused`).
- Names in the instance's own name are spelled by identity (`conv[__mod__.__main__.Item]`), so every file means the same method.
- The declarations stay for the checker (reading one without type arguments is `TemplateMissingTypeArgs`; so is a top-level template function read as
  a value, #192) and are removed by `nested_templates::drop_declarations` after it. A method leaves an uncallable `conv[_]` behind for `x is P`.
- Conformance compares the number of type parameters, the constraints and the signature with the type parameters renamed.
- REPL: a later block may need a new instance for a class of an earlier block. It is added to the live class (`interpreter/exec/methods.rs`); when a
  block redeclares a type, the instances whose type arguments name it are defined again right after (`redefine_instances_of`, #191).

The resulting `HashMap<String, InferredType>` is stored as `InferredType::Namespace(map)` under the module's binding name. Member access on a `Namespace` returns the recorded type directly.

---

## Error Positions (which token an error points at)

The editor draws the squiggle under **one token**: the one at the error's `span`. `Span` holds only a
start point (`file / line / col`; line 0 = unknown). The rules come from
`implementation_logs/diagnostic_position_plan.md`:

1. **An explicit `span: Some(..)` wins.** Most errors are built with `span: None` and get their
   position in `TypeChecker::report_error` (`scope.rs`) through `fallback_span`, which picks:
   - the **anchor of the expression being inferred** (`expr_anchor`);
   - failing that, the **position of the statement being checked** (`stmt_pos`, set by `check_stmt`).
   ⚠ If the anchor is in a different file from the statement (an `alias` expanded into this file),
   the statement's position is used, so the error is not reported in a file the editor isn't showing.
2. **The anchor** is `Expr::anchor_span()` (`ast/expr.rs`). `infer` (the body is `infer_inner`) sets it
   for every expression and restores the outer anchor afterwards:

   | Expression | Anchor |
   |---|---|
   | `Ident` | the name (`span`) |
   | `Attr` `o.a` | the attribute name (`attr_span`), else `.` |
   | `Call` | the callee's anchor (`m` in `o.m(..)`), else `(` |
   | `Subscript` / `TemplateInstantiate` | the object's anchor |
   | `BinOp` / `Cast` / `IsType` / `MustBe` | the operator or keyword (`own_span`) |
   | anything else (literals, `[..]` / `{..}`, unary operators, expression forms) | none: the outer anchor stays |
3. **An error raised after inference has finished** (argument types, `let x: T = e`, `return e`,
   conditions, …) would only see the outer anchor. Point it at its subject explicitly:
   - `report_error_at(&expr, err)` reports at `expr`'s anchor.
   - `with_anchor_at(&expr, |c| ..)` makes every error raised inside the closure point at
     `expr`. It wraps `check_expected`, so protocol-conformance errors point at the value.
   - `with_anchor(Option<Span>, |c| ..)` is the same for a ready-made span.

   All three only swap the anchor, so a subject with no anchor (a literal) falls back to the
   current anchor or the statement. The site must also pass `span: None`, because an explicit
   `span` overrides the anchor.

**Where errors point today:**

| Error | Points at |
|---|---|
| Argument errors (`CallArgTypeMismatch`, `CallMutParamWithImmutableArg`, `SelfTypeMismatch`, spread / `len` / keyword argument) | that argument |
| Wrong argument count, `NoMatchingOverload`, `NotCallable` | the callee name |
| `let` / `x = e` / `p.f = e` / `xs[i] = e` / `return e` / `yield` / `loop_yield` mismatches, `ConditionNotBool`, param / field defaults, `EnumVariantNotInt` | the value. If the value is a literal: the statement, or the attribute name for `p.f = 1` |
| `has no member`, access control, assigning to a `let` / `const` field | the attribute name |
| `InvalidDecorator` | the decorator expression |
| Spreads in list / dict displays, unary `OperationOnAny` / `OperationOnUnion` | the spread / operand expression |
| Definition errors (`MissingParamTypeAnn`, …), redeclarations, type-annotation errors, `AssignToImmutable` (the root name is the statement's first token) | the statement |

⚠ **No position exists for** literals, list/dict displays, type annotations, `Param`, `except`
clauses and `case` arms. So `except Foo:` errors point at the **`try`**, and `case` errors at the
**`match`** (diagnostic_position_plan.md §4 category D / §5).
⚠ Positions in error examples are part of `compare_outputs` and `compare_wasm_frontend`. A
position change shows up there as an intended diff.

---

## All Error Kinds (`TypeErrorKind`)

| Variant | When raised |
|---------|------------|
| `IncompatibleComparison { lhs, rhs, op }` | Ordered comparison (`<`, `>`, `<=`, `>=`) between incompatible types |
| `AssignToImmutable { name }` | Assignment to a `let` or `const` variable |
| `CallArgCountMismatch { func_name, expected_min, expected_max, got }` | Wrong number of arguments (single overload or function-type call) |
| `CallArgTypeMismatch { func_name, param_index, expected, got }` | Argument type does not match parameter type |
| `MissingParamTypeAnn { func_name, param_name }` | Non-`self` parameter has no type annotation |
| `MissingReturnTypeAnn { func_name }` | Function has no return type annotation |
| `MissingReturn { func_name, expected }` | A function whose return type does not accept `None` can reach the end of its body (`stmt/check/fallthrough.rs`, open_bugs.md #35) |
| `ExprMayEndWithoutValue { keyword, expected }` | An `if` / `match` / `block` / `for` / `while` expression declared `->T` (`T` does not accept `None`) can end without `block_return` (`fallthrough.rs`, open_bugs.md #32). `loop_yield` loops and comprehensions always give a list |
| `MisplacedJump { keyword, place }` | `block_return` / `loop_yield` / `return` / `break` / `continue` without a target inside the function body (`stmt/check/jumps.rs`, `CheckState::jump_frames`, open_bugs.md #34). `return` may not leave a control-flow expression, nor appear at the top level |
| `NegativeUInt { value }` | a negative integer constant (`-1`, `-(2)`) placed where `uint` is expected: `uint(-1)`, declarations, reassignment, `return`, arguments, default values, fields, elements, `->uint` expression values, and the elements of list / dict / set / tuple literals and `Option[uint]` (`negative_into_uint` in `infer.rs`, open_bugs.md #62). Non-constant negatives are a runtime `OverflowError` from `uint()` |
| `UnknownKeywordArg { func_name, arg_name }` | Keyword argument name not found in the signature — functions, methods, constructors, `obj(..)` and calls with type arguments (`call_check/arg_names.rs`, open_bugs.md #194) |
| `ArgGivenTwice { func_name, param_name }` | A parameter gets both a positional and a keyword argument (or two keywords): `f(1, x=2)` (`arg_names.rs`) |
| `MissingArg { func_name, param_name }` | A required parameter gets nothing although the count is enough: `f(y=2)` for `fn f(let x: int, let y: int = 0)` (`arg_names.rs`) |
| `MissingOperatorMethod { ty, op, method }` | A built-in calls a special method the class does not have: `abs(a)`, `float(a)`, `max(a, a)`, `sorted([a, a])` (`call_check/operand_methods.rs`, open_bugs.md #184). Operators on such a value are `IncompatibleBinOp` / `IncompatibleComparison` / `IncompatibleUnaryOp` / `NotSubscriptable` / `NotIterable` / `NotCallable` (`instance_lacks`) |
| `NoMatchingOverload { func_name, got, available }` | Overload call — no overload has a matching argument count |
| `OverloadNotDistinguishable { func_name, other_line }` | Two `fn` (`gen` / template / decorated: same parameter types) of the same name in one block that some argument list matches both (`overload_groups.rs`; `other_line` 0 = the `__init__` generated from the fields) — known_bugs.md #67 |
| `SelfTypeMismatch { method, param_name, expected_class, got_class }` | `Self`-typed parameter receives an instance of the wrong class |
| `OperationOnAny { op }` | Any binary/unary op or attribute access on `Any` — explicit downcast required |
| `OperationOnUnion { union_type, op }` | Same as above but on a `Union` type. Also `len()` / `for` iteration (statement and expression) / subscript of a value whose `Union` has a `None` member (`check_not_optional` in `infer.rs`, open_bugs.md #57; e.g. `len(local::args)`). `if x is not None:` narrows — `local::args` too (`detect_type_guard`) |
| `IsNotOnNonUnion { var_name, var_type }` | `x is not T` guard where `x` is not a `Union` or `Optional` |
| `CallMutParamWithImmutableArg { func_name, param_name }` | `mut` parameter passed an immutable expression |
| `InvalidDecorator { reason }` | Decorator signature is incompatible with the decorated target |
| `TupleUnpackMissingQualifier { name }` | Tuple-unpack target has no `let`/`mut` qualifier |
| `TupleUnpackArityMismatch { tuple_len, target_count, has_wildcard }` | Number of unpack targets does not match tuple length |
| `AssignToImmutableField { field_name, class_name }` | Assigning to a `let` field outside `__init__` |
| `AssignToConst { owner, member }` | Assigning to a `const` member on any path — `Counter.LIMIT = ..` / `c.LIMIT = ..` / `self.LIMIT = ..` (even in `__init__`) / compound — a trait `const`, a module `const` (`m.K = ..`), and an enum member (implicitly `const`). Decided by `owner_has_const` (`scope.rs`: `is_const_member` for classes/traits/enums, `module_consts` for modules) before the `__init__` exemption for `let` fields |
| `ModifyConst { owner, member }` | Writing **into** a `const` — element / field / mutating method — wherever the `const` sits on the path (`C.L[0] = ..`, `c.O.x = ..`, `self.L.append(..)`, `m.L[0] = ..`). `const_on_path` (`scope.rs`); `path_is_mutable` also answers "immutable" for such paths, so passing them to a `mut` parameter fails too |
| `PrivateAccessError { member_name, class_name }` | Accessing a `private` member from outside the class |
| `ProtectedAccessError { member_name, class_name }` | Accessing a `protected` member from a non-subclass |
| `StaticMethodOnInstance { method_name, class_name, class_method }` | Calling or reading a `static` / `class_method` function on an instance |
| `TraitMethodThroughName { trait_name, method_name, why }` | Calling or reading a `static fn`, an abstract method, or a method of a trait with type parameters through the trait's name |
| `BlockReturnInLoopExpr` | `block_return` used directly in a `for`/`while` expression body |
| `InvalidRaiseType { got }` | `raise expr` where `expr` does not implement trait `Error` |
| `FieldReadBeforeAssigned { class_name, field }` | `self.f` written in `__init__` is read where some path has not assigned it (same walk, open_bugs.md #67) |
| `FieldsNotInitialized { class_name, fields, return_line }` | A user-written `__init__` can finish (end of the body or a `return`) without assigning a `let` / `mut` field — own, trait's, or `Error.message` (`stmt/check/field_init.rs`, open_bugs.md #21). Only `self.f = ..` / `self::T.f = ..` written in `__init__` count; paths ending in `raise` are ignored |
| `FieldDefaultNotAllowed { field_name, kind }` | `let`/`mut` field has a default value (only `const` fields may) |

---

## Restricted dependent types (`refine/`)

Value templates `<|N|>`, preconditions `{ }` and tags (`tag` / `assume`). User-facing rules: `docs/grammar/15_dependent_types.md`;
design and measurements: `implementation_logs/dependent_types_log.md`.

- **Two trees.** The parser keeps the syntax (`src/ast/dependent.rs`: `Expr::Dep`, `DepSig`; `src/dep_syntax.rs`: `<|N|>`
  inside annotation strings).
  `TypeChecker::check_and_lower` builds the lowered tree (`refine/lower.rs`), and the ordinary checker, the VM and native codegen
  see only that one. `refine/flow.rs` + `flow/` (statements, scopes, whether a value fits a type) and `refine/calls.rs` + `calls/`
  (calls, built-ins, writes, solving value templates) walk the *original* tree and reads the ordinary checker's annotations by the same node-id
  (added nodes start at `dep_syntax::FIRST_NODE`). Nothing runs unless the syntax was read (`dep_syntax::seen()`), so other
  programs keep their errors, bytecode and checking time.
- **Judge** (`linear.rs`): integer polynomials, Fourier-Motzkin with case splits; `Holds` / `Fails` / `Unknown`, limits give
  `Unknown`. `terms.rs` holds the symbols (values, lengths, tag facts `Term::Tag`, type tests `Term::Is`).
- **Values of every type become integers** (`codes.rs`, `coded.rs`): a value template of any type is compared by its *code*, a
  `Poly`: an `int` is itself, `False` / `True` are `2^70` / `2^70 + 1`, `None`, literals (`Lit`: str, bytes, enum members, functions,
  containers of constants) and floats have their own ranges, everything unknown is a symbol. Equal contents ⇔ equal codes. ⚠ A code
  never changes once given, so it may depend only on `Info::ty` (the type where the value was made), never on a narrowed type.
  What `==` tells about the codes depends on the type (`Equality`: `Exact`, `Repeats` for floats, `Implies` for containers of floats
  and functions, `Opaque` for `Any` / `Union` / traits / classes with their own `__eq__`); `Flow::answer` is the one place.
  `Terms::imply` adds what follows from an equality (equal str → equal length). A program that uses only `int` has no codes.
- **Values are numbered** (`value.rs`); a write gives the variable a new number (`effects.rs`), so facts about the old one never
  need deleting. `Touch` says how far a write reaches (`All` / `SameLen` / `Inside`), `Shape::after` what the type still says then.
  A tag fact belongs to the *content root* (`Flow::root_of`): copies share it until written; equal integers share it (`same_int`).
- **Lengths inside elements** (`shapes.rs`): a container's `Shape` carries the shape of its elements; a value template that only
  appears there is read from the first element (`sigs/plan.rs`: always computed / from the first element / only the caller knows).
- **Calls in preconditions**: `Term::Call(function, numbers of the arguments)`, only for functions whose answer is decided by
  their arguments (`reach/pure.rs`) and that some condition names (`reach/asked.rs`, `settles`). The body is never looked into.
- **Traits and protocols**: a call through a trait value uses the trait's declaration; the class must accept every such call and keep
  the promise (`flow/ifaces.rs`, `calls/implements.rs`; tables `sigs/traits.rs`). Protocol pairs that fit by type are judged after
  type checking; the failing ones are removed and the checker runs again. Run-time `x is P` reads `AstAnnotations.conforming`.
- ⚠ **Views**: a value whose class is not decided (`Info::wide`) is seen through the type of the place that reads it (`Flow::view_as`,
  `container_as`). A view must not outlive the branch / condition / statement that made it: run such code inside `Flow::aside`, and
  join values with `merge_values`, which reads both sides by the declared type (`gate/lang/dependent/trait_join_error.ar`).
- **Unseen writes** (`reach.rs`, `reach/`): which functions may change something not passed to them, and what they may keep.
- **A declared `mut` place is checked at every write** (`write_place`, `check_added`, `check_mut_place`, `check_steady`). When a write
  path cannot name the declaration (temporaries, `VarDecl::loose` loop variables) it is an error (`breakable_place`). ⚠ A new way of
  writing into a container must go through one of these; `gate/lang/dependent/elements_error.ar` lists the known paths.
- **Lowering**: `N: T` becomes `let N: T = <computed from the arguments>`, a hidden trailing argument, or a `let N: T` field; a tag becomes a class with a
  static method `__checked__holds`; calls that cannot be checked statically (Python, `getattr` / `setattr`) go through
  `__checked__<name>` / `__checked_set__<name>`. `--check-assume` (`AR_CHECK_ASSUME=1`) lowers `x assume T` to `T.__checked__assumed(x, place)`.
- Errors: `ConditionFalse`, `ConditionUnproven`, `SizedListResize`, `ValueArgUndetermined`, `UnsupportedCondition`,
  `MisplacedValueArgs`, `MisplacedTag`, `ConditionLost`; a missing tag on an argument is `CallArgTypeMismatch`.
- `@checked` and the metafunction projection `.conditions` are built by `refine/checked.rs` during metafunction expansion, before
  any type checking: it sees only the declaration, the expanded statements before it and the enclosing class. What is tested at run
  time comes from one place, `Tables::runtime_checks` / `definitions` (also used by the entries Python and `getattr` call).
- A call through a class value (`cls.f(..)`, `type(x).f(..)`, `let c: type[A]`) resolves with `Flow::class_value`; an instantiated
  template (`last[int](..)`) with `Tables::fns_in` / `class_in`. A callee that is not resolved is checked against **nothing**, so a
  new way to name a function must be added there.
- Tests: `gate/lang/dependent/` (`value_*.ar` for templates that are not `int`), `scripts/dependent_types.ps1`, unit tests in `refine/tests.rs` and `refine/flow_tests.rs`.

---

## What the Type Checker Does NOT Check

- **Return type correctness** — the checker records the return type annotation but does not verify that returned values match it.
- **Subscript types** — `a[i]` always yields `Unresolved`.
- **Attribute types beyond `Namespace`** — `obj.field` on a `NamedInstance` yields `Unresolved` (except access-control and immutability checks still run).
- **Template instantiation** — `T[int]` yields `Unresolved`.
- **`TraitAccess`** — trait namespace access yields `Unresolved`.
- **`except` handler type** — the caught variable is always `Unresolved`.
- **`mut` at call sites for regular named functions** — only enforced for `function`-typed variable calls.
