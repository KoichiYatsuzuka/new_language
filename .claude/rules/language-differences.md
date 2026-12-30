# Key Language Differences from Python

- Variable declarations require `let` / `mut` / `const`
- `freeze x` **demotes a `mut` binding to `let`** (task 9.2). After it, every write is a
  static error — rebinding (`x = ..`), mutating methods (`x.append(..)`), subscript
  assignment (`x[0] = ..`) and attribute assignment (`x.f = ..`). Reading still works.
  - ⚠ The demotion does **not** end with the enclosing block: it matches the runtime,
    where `make_var_immutable` rewrites the variable itself, so `x` stays immutable for
    the rest of its lifetime.
  - ⚠ A class may define `fn __freeze__(mut self)`, which runs once at the `freeze`.
  - ⚠ `freeze x` gives **the same result as `let x = x`** (task 1-9, one implementation
    `bind_copy(BindCopy::CopyFreeze, ..)`): `x` is rebound to a frozen **deep copy**, so other holders of the object
    (e.g. a caller that passed it to a `mut` parameter) stay mutable. Works inside functions.
- **`const` is immutable as a whole** (top-level, local, class, trait, enum member — implicitly — and an
  imported module's `const`). Assigning to it (`C.K = ..`, `c.K = ..`, `self.K = ..` even in `__init__`,
  `m.K = ..`) and writing into it (`C.L[0] = ..`, `c.L.append(..)`, `c.O.x = ..`, `m.L[0] = ..`) are static
  errors, whatever the root binding. A copy (`mut xs = C.L`) is writable; `static mut` stays writable.
  - ⚠ Whether something is writable is decided by the **attribute** (`const` / `let` / `mut`), not the type.
- **An imported module's globals keep their type and attribute** (`docs/grammar/10_imports.md`):
  `g.X = ..` is allowed only for `mut X` (it rewrites the module's global itself, like CPython);
  `let` / `const` / functions are static errors, and so is writing into a `let` / `const` (`g.L.append(..)`).
  `from g import X` binds a name that cannot be rebound, but its contents follow the original attribute.
  - ⚠ A Python module (`import[py]`) has no `let` / `mut`: as in CPython, every global can be assigned from Arrow
    (`m.count = 5` calls `setattr`; checked against the stub's type when it has one), and reads are live (pandas_import_plan.md
    1-4 / 2-9).
- **`Iterable[T]` / `Sequence[T]` / `Mapping[K, V]` / `Sized` / `SupportsIndex` … are built-in protocols** (no
  `from typing import ..`; pandas_import_plan.md 6-7, declared in `src/built_in_stab/builtins.ars`). They are checked
  structurally, also for built-in values (`list[int]` satisfies `Sequence[int]`), and a user declaration of the same name
  wins. Type tests take the bare name only (`x is Iterable`; `x is Iterable[int]` is a static error, as in CPython).
  The same names in a Python module's annotations (`typing` / `collections.abc`) are these protocols (6-8), and a Python
  class that inherits the abstract class (`class Bag(Sequence)`) satisfies it nominally.
- **A `new_type` is a subclass whose value part has the base type's layout** (object_memory_plan.md D-17, decided 2026-12-04;
  task 2-9). A `new_type` value may go wherever its parent type is expected — the base type or an ancestor in the chain:
  variables (`let f: float = m`), `let` parameters, return values, fields, container elements (literals, `append` / `add`,
  `xs[i] = v`, comprehension elements) and `block_return` / `loop_yield` / `yield` values. The value part goes in and is read as
  the parent type: `Meter` into `float` gives a `float`; `Km` (`new_type Km: Meter`) into `Meter` gives a `Meter`; `Pos`
  (`new_type Pos: Vec2`) into `Vec2` gives a `Vec2` with the same fields (`v is Pos` is false).
  - ⚠ Not into a `mut` parameter (it shares with the caller, and the value part is a different value; this includes a `mut`
    field of a class without `__init__`, whose generated parameter follows the field — open_bugs.md #70), not a container of the
    `new_type` as a whole (`list[Meter]` into `list[float]`), and not the other way (`let m: Meter = 1.0`).
  - ⚠ An unannotated binding, the `new_type`'s own type and `list[Any]` keep the `new_type` value. Built-in `new_type`s
    (`Path` / `Index` / `Size` / `pointer`) and roots that are template instances (`Box[int]`) are not covered.
  - The same holds when the static type of the value is not known (`let f: float = dict(raw)[1]` with `raw: Any`) or the parameter type is not
    (`let g: function = half`, then `g(m)`; `map(half, ms)`): the value is converted at run time, and a `mut` parameter raises
    `TypeError` (open_bugs.md #44, decided 2026-12-26).
  - Type tests of a `new_type` value are true for its original type and the `new_type`s in between (open_bugs.md #91, decided
    2026-12-27): `m is float`, `isinstance(p, Vec2)`, `issubclass(Km, Meter)`, `except Base`, `match`'s `is T:`, `mustbe T`; not the other
    way, and not for the built-in ones (`Path("a") is str` is false). After narrowing to a built-in type the value part is read
    (`x + 1.0`), after narrowing to a class the value itself. `type(x)` / `===` compare the exact type.
- **In `match`, `case` compares values and `is` tests types** (open_bugs.md #155, decided 2026-12-26). `case int:` is a static
  `CaseTypePattern` unless the subject is itself a type value (`match type(x):`); write `is int:`. `is` arms may end with one
  `case _:`; otherwise the two kinds of arms cannot be mixed.
- **Arithmetic and comparisons on a `new_type` value need an upcast** (open_bugs.md #181, decided 2026-12-26): with `new_type Meter: float`,
  `m + 1.0`, `m < n`, `-m` are a static `NewTypeOperand`; write `(m => float) + 1.0`. `==` / `!=` and operator methods the base class
  defines itself still work.
- **An operator, `for` or built-in on a class without the method it calls is a static error** (open_bugs.md #184 / #193): `a + 1` without `__add__` /
  `__radd__`, `abs(a)` without `__abs__` (`MissingOperatorMethod`), `a[0]`, `a(1)`. ⚠ Iteration needs `__iter__`: unlike CPython, a class with only `__getitem__` cannot be iterated.
- **A class or trait cannot declare a method named `copy`** (open_bugs.md #15, decided 2026-12-29): every instance has the built-in `copy()`,
  so it is a static `CopyMethodDeclared`; define `__copy__` to change how it copies. A field that holds a function may be named `copy` and is called.
- **A trait's default implementation uses only members the trait declares** (open_bugs.md #97, decided 2026-12-26): `self.width` where the
  trait declares no `width` is a static `NoSuchMember`, whatever the implementing classes have. Declare it in the trait, or narrow (`if self is Square:`).
- **A class may inherit a trait of another module** (open_bugs.md #38, decided 2026-12-26): `from m.tm import Named` / `class D(Named)` or
  `class D(tm.Named)`. Its default methods and field types mean the names of the module that declares the trait, never those of the class's file.
  Static errors: two bases with the same bare name (`a.Named`, `b.Named`), a file that redeclares a built-in name the inherited methods use, and a
  trait whose default method freezes a variable of its module. A template constraint (`f[T: Named]`) means the template module's `Named`, so a class
  that inherits another trait of the same name does not satisfy it. A constraint may name a module's trait (`[T: m.Named]`).
- **Through a trait's name you can call `class_method`s and methods with a body** (open_bugs.md #94, decided 2026-12-26): `Shape.describe()`
  (`cls` is the trait itself) and `Shape.label(s)` (the trait's implementation, like `s::Shape.label()`). A `static fn`, a method without a
  body and any method of a trait with type parameters are a static `TraitMethodThroughName`.
- **Metafunctions run before the program and place code** (`docs/grammar/14_metafunctions.md`; the words were chosen on 2026-12-30,
  metafn_syntax_plan.md): `meta f(..) -> None:` places code with `quote`, `pre f(..) -> T:` returns a value to other metafunctions with
  `return`, and `reflect(Engine)` gives the meta information of a declaration. The three words are not reserved. A metafunction cannot
  contain a function definition.
  - `@name` is a metafunction decorator when `name` is a `meta` declared above (or the built-in `checked`), otherwise CPython's run-time
    decorator. Metafunction decorators go above run-time ones (`MetaError` the other way round). Members, variables, `enum`, `new_type` and
    `gen` take only metafunctions, and `@[a, b]` applies metafunctions together to the same declaration.
- **A decorator may not change the type of what it decorates** (open_bugs.md #72, decided 2026-12-26): the type after all run-time decorators
  must fit the original function / class (`InvalidDecorator`; a plain `function` / `type` return counts as unchanged), and a metafunction
  decorator must leave a function of the same name with the same signature (`MetaError`; other names are free).
- **An `enum` cannot be called** (open_bugs.md #43, decided 2026-12-26): `Mode(1)` is a static `EnumCalled` (a run-time `TypeError`
  when the callee's type is unknown), unlike CPython's lookup by value. Write the member (`Mode.Fast`).
- **`int ** int` is `int` only when the exponent is a non-negative int literal** (`b ** 2`, `x **= 3`); otherwise its
  static type is `Union[int, float]` (known_bugs.md #44, decided 2026-11-26). The value follows CPython (`2 ** -1` is `0.5`),
  so storing it in an `int` needs narrowing (`if v is int:`) or an explicit downcast.
- **Values and conditions in types** (restricted dependent types, optional; `docs/grammar/15_dependent_types.md`):
  `fn dot<|N: int|>(let a: list[float]<|N|>, let b: list[float]<|N|>) -> float`, `class C<|N: int|>(Base):`; a value template may
  have any type (`class Length<|U: Unit|>`, `class Column<|name: str|>`, `class Array<|shape: tuple[int, int]|>`; decided 2026-12-24):
  equal contents give the same type, `==` in an `if` shows it for values known only at run time; preconditions
  `fn get(let xs: list[int], let i: int) {0 <= i and i < len(xs)} -> int`, tags `tag Sorted by is_sorted` with
  `Intersection[list[int], Sorted]` and `x assume Sorted`. They are checked before running; what cannot be shown is a static error
  (test it with `if` first). A function that has them cannot be used as a value, decorated with `@` or overloaded.
  Since 2026-12-24 also: lengths inside elements (`list[list[float]<|M|>]<|N|>`, `dict[str, list[int]<|2|>]`; test at run time with
  `x is list[list[float]<|n|>]`), calls / `in` / `is` in `{ }` (`{is_even(n)}`, `{k in d}`, `{x is not None}`; only functions whose
  answer is decided by their arguments), and conditions on trait and protocol methods with `trait Vector<|N: int|>`
  (`class V3(Vector<|3|>)`): a class must accept every call its trait allows, or it is an error at the class.
  The built-in decorator `@checked` before a `fn` adds `<name>_checked`, which tests the conditions when it runs (`ValueError`);
  a metafunction named `checked` in the same file replaces it. `m.conditions` gives metafunctions the same conditions.
- **`int` is 64-bit and never wraps** (open_bugs.md #22, decided 2026-12-02): a result of `+` / `-` / `*` / `**` / `<<` /
  `//` (the lowest int `// -1`) / unary `-` / `abs()` / `divmod()` / `sum()` that does not fit is `OverflowError` (CPython's
  int is unbounded, so there is no Python error to copy). Shifts follow CPython otherwise: a negative count is
  `ValueError: negative shift count`, a right shift by 64 or more leaves only the sign. ⚠ `.arc` files compiled by an older
  arrow still wrap until they are recompiled.
- **`mustbe` converts numbers** (open_bugs.md #138, decided 2026-12-23): `x mustbe int` turns a `uint` into an `int`
  (`OverflowError` when it does not fit) and `x mustbe float` turns an `int` / `uint` into a `float`. `is` never converts, and
  `let f: float = <int>` stays a static error.
- **One statement per line** (open_bugs.md #20, decided 2026-12-23): a newline must follow every statement and every class /
  `enum` / `protocol` member, and `;` is not a separator (`a = 1; b = 2` is valid Python, a `ParseError` here). Inside open
  brackets a newline does not end the statement.
- **String literals read only `\n` `\t` `\r` `\\` `\'` `\"` `\0`** (f-strings also `\{` `\}`); any other `\` + character —
  including CPython's `\x41` / `\u0041` / octal / `\a` and a `\` at the end of a line — is a `ParseError` (open_bugs.md #26,
  decided 2026-12-04; it used to stay as `\` and the character). Use `chr(65)` or a raw string `r"\d+"`. Bytes literals read
  CPython's escapes and reject the rest.
- `...` is a value (`Ellipsis`) only as a subscript item (`a[..., 0]`, pandas_import_plan.md 2-3); elsewhere write
  `Ellipsis`. Subscript items may be slices (`a[1:, 0]`), and a slice may hold any bounds (`df.loc["b":"d"]`), but
  slicing an Arrow list / str / bytes / tuple still requires int bounds (static error when the type says so, otherwise
  CPython's runtime `TypeError`).
- **`__init__` must assign every `let` / `mut` field on every path** (open_bugs.md #21, decided 2026-12-23), trait fields and
  the `message` of an `Error` class included; otherwise it is a static `FieldsNotInitialized`. Only assignments written in `__init__`
  itself count (not those of a method it calls); a path that ends in `raise` is not checked. A value that is set later is
  declared `Option[T]` and starts as `None`. Reading `self.f` in `__init__` where some path has not assigned it yet is a static
  `FieldReadBeforeAssigned` (open_bugs.md #67, decided 2026-12-26; reads inside a called method are not checked).
- Functions use `fn` instead of `def`
- Static type checking occurs after parsing and before execution
- Supports templates
  - Templates inside functions and template methods work too (open_bugs.md #36, decided 2026-12-26): `fn f[T]` / `gen g[T]` in a function or block
    makes one closure per type argument at each run of the outer function; methods (`fn conv[T](self, ..)`, `static fn`, `class_method fn`, `gen`,
    also in template classes, traits and protocols) are called with `c.conv[int](1)`. Type arguments are always written: calling a template function
    or method, or reading it as a value (`let f = ident`), without them is a static `TemplateMissingTypeArgs`.
- Mutable arguments must explicitly use `mut`
- **`let` / `mut` is part of a function's signature** (open_bugs.md #47 / #48, decided 2026-12-25). A `let` value never reaches a `mut`
  parameter, also through values:
  - `function[mut T]->R` accepts a function whose parameter is `let`; a `mut` parameter where the type says `let` is a static error.
  - A value typed only `function` / `Any` / `type` and a function replaced by a decorator are checked when called: `TypeError`.
    The argument types are checked then too, also for `f(*xs)` / `f(**d)` (open_bugs.md #200): the same rule as the static check (no `int` for a
    `float`), containers by their outer kind only. So are the elements a built-in passes to a
    function (`map(half, ["a"])` is a static error; with `let g: function = half`, a `TypeError`; #202).
  - Functions called by a built-in (`map` / `filter` / `sorted(key=)` / `min` / `max`), a `Signal` or an operator follow the same rule:
    elements of a `let` container do not reach a `mut` parameter (open_bugs.md #102).
  - Results are returned uncopied, so writing on the spot into a result that may be the same object as a `let` value (a `let` argument,
    `self`'s field, a `let` global) is a static `WriteToSharedLet`: `ident(ns).append(9)`, `touch(c.get())`,
    `max(data, key=len).append(7)` (open_bugs.md #104, decided 2026-12-26). Bind a copy first (`mut ys = ident(ns)`). A variable that holds an
    iterator or a function value does not help (open_bugs.md #182): `mut g = each_of(nn)` / `next(g).append(9)`, `mut push = c.get().append` /
    `push(3)`. The checker reads the bodies of the called functions, those of imported modules included.
  - A trait / protocol method declared with a `let` parameter or `self` cannot be implemented with `mut` / `mut self`
    (`TraitConformanceFailed` / `ProtocolConformanceFailed`); the other way is allowed. Declare `mut self` in the trait when an
    implementation may change the instance.
  - Overloads that differ only in `let` / `mut` or the return type are `OverloadNotDistinguishable`, `gen` / templates included.
    Decorated overloads (`@`) are decorated one by one and then form the group; their parameters **after** decoration must be
    distinguishable (open_bugs.md #168, decided 2026-12-26; in CPython the last definition wins).
- Empty collections require explicit typing
  - ⚠ **Not enforced yet** (`let xs = []` currently passes). The redesign decides this:
    `[]` infers as `list[⊥]` (upcasts to any `list[T]`), and an unannotated `let xs = []`
    defaults to `list[Any]` — see `implementation_logs/type_check_redesign.md` D-7 / U-6.
- **Container annotations must name the element type** (task 8.1). `list` / `dict` / `set` /
  `fixed_list` / `list_like` / `tuple` are rejected in *annotation* position — write
  `list[int]`, `dict[str, int]`, `tuple[int, str]`. Use `list[Any]` when the element type is
  deliberately unconstrained; unlike a bare container it is loud (operating on an `Any`
  element is a static error, so nothing passes silently).
  - ⚠ Type-test position is unaffected: `x is list`, `x mustbe list` and the `match` arm `is list:` still
    work — there the bare name asks "is it a list at all?", which is the correct use.
  - ⚠ The bare container *types* still exist internally, reserved for Python translation
    (Python's `list`/`dict`/`set` carry no element type). They are unreachable from Arrow
    source — see the note on `from_ann`'s primitive table in `src/type_check/types.rs`.
- **Types declared in an imported module are named by the module** (phase 10 task 10-8): the class `Tag` in
  `tags.ar` is the type `tags.Tag` (a nested path gives `a.b.Tag`), distinct from a `Tag` in the main program or in
  another module. Annotations may name it through the import alias (`import tags as t` → `let x: t.Tag`), and
  `from tags import Tag` binds the same type. `is t.Tag` / `mustbe t.Tag` work too.
  - ⚠ The same holds for classes of an `import[py]` module (`import[py] zoo as z` → `z.Dog`, distinct from another
    module's `Dog`). A Python class also matches the names of its base classes (`p is z.Animal` for `class Dog(Animal)`),
    as CPython's `isinstance` does, and a derived class is accepted where its base type is expected (same-file bases, and
    bases of other modules the program also imports; pandas_import_plan.md 3-1).
  - ⚠ A module's name is **per file** (2026-10-02): its path relative to the entry file's directory
    (`pkg.util`; above the entry directory each level is `__parent__`, e.g. `__parent__.util`). The same file
    imported under different spellings is one module; two files never share a name (so `util.ar` and
    `pkg/util.ar` no longer collide). Rule and naming: `src/module_path.rs`.
  - A foreign stub's class (`import[cs-proc] cs_probe as cp` → `Person`; C# / JS / C / C++ / Rust) may be written bare or through the alias
    (`cp.Person`, `x is cp.Person`; ffi_value_exchange_plan.md 7-6). A type of the program with the same name is **another type** (open_bugs.md
    #108, decided 2026-12-26): bare `Person` is then the program's, `cp.Person` the stub's, and mixing them is a static error. This includes a class
    with the same name and layout as a C struct (build the argument with `fp.Pair(1, 2)`); an Arrow class cannot be the element of a `Ptr`.
  - ⚠ A type can only be named through a module **this file imports** (`UnimportedModuleType`): the type
    table is program-wide, but `let t: util.Tag` is an error unless this file imports `util`.
  - Type arguments name the types of the file that writes them (open_bugs.md #45): `core.Box[o.Tag]` and, after `from o import Tag`,
    `core.Box[Tag]` are the same instantiation, whatever `core` calls `Tag`. The same holds for a type of the entry file
    (`core.Box[Tag]` with a `Tag` in both; open_bugs.md #101). A type of a foreign stub (C# / JS / C++ / Rust) works too
    (`core.Box[cp.Person]`; #107); `TemplateError` only when the stub's module name is also the name of another module.
  - ⚠ Runtime type tests (`is` / `isinstance` / `match`'s `is T:` arm / `mustbe` / `except T:`) compare the class, trait or
    protocol the name is bound to **in the current module's globals**, by its type descriptor (`ClassPtr`; known_bugs.md #30,
    open_bugs.md #89): the main program's `Tag` does not pass as `tags.Tag`, and a renamed import (`from tags import Tag as T`)
    works. Runtime class names stay unqualified (`type(x)` shows `Tag`). Built-in classes
    (`ValueError` …) are the same class in every module (`ClassPtr::builtin`).
- **Modules behave like CPython** (2026-10-02, phase 4 of `IMPORT_RESOLUTION_PLAN.md`; rule: `src/module_path.rs`):
  - `import a.b.c` runs package `a` (its `a/__init__.ar`; a directory without one is an empty namespace
    package), then `a.b`, then `a.b.c`, and **binds `a`** — call it as `a.b.c.f()`. `import a.b.c as m` binds
    `m = a.b.c`. A loaded submodule becomes an attribute of its parent package wherever it was imported.
  - `from a import b` imports submodule `a.b` when `b` is not a name in `a`.
  - **Re-exports exist**: names a module binds with `import` / `from … import` are part of its namespace
    (`wrapper.core`, `from wrapper import Item`). Only names that are none of declaration / re-export /
    submodule are errors (`ModuleHasNoMember` / `CannotImportName`).
  - **Search**: `import a.b` (no dots) searches the **entry file's directory** (CPython's `sys.path[0]`), then
    the language's external paths (Python `search_paths` / site-packages, C# `lib_paths`, the js-proc
    bridge). It does **not** search the importing file's directory (no implicit relative imports) — inside a
    package write `from . import util` or `import pkg.util`.
    `import std_lib.x` also finds the standard library next to `arrow.exe`, unless the entry's directory has its own `std_lib`
    (metafn_env_plan.md D-10); its modules are named `std_lib.x` wherever the exe is.
  - **Relative imports**: `from . import x`, `from .m import y`, `from ..m import y` (CPython), plus the Arrow
    extension `import .a` / `import ..a.b`. Each extra dot goes one directory up from the importing file.
    ⚠ Unlike CPython they also work from the entry file and may go above the entry directory.
  - **An imported Arrow module's static errors are the importer's errors too** (known_bugs.md #21, 2026-11-23): checking
    the entry reports every error of every module it reaches (nested imports included, at the module's file position)
    without stopping at the import. The module body is checked against built-in names only (the importer's globals are
    not visible, as at run time). Foreign stubs (py / cpp / cs / js / rs) are not reported. The VS Code extension shows
    them on the import statement that reaches the module.
  - **The same rule applies to every `import[lang]`** (`.ar` / `.arc` / py / cpp / cs / js), when
    parsing and at runtime. ⚠ cpp / cs / js / rs dotted paths are file locations, not packages: they bind
    the alias or the last part (cpp: the header's stem) as before. `import[rs]` takes a crate name, so a
    relative `import[rs]` is an error.
- **`class` / `trait` / `protocol` / `new_type` and `import` only at the top level of a module**
  (task 10-16). Inside a function or a block (`if` / `for` / …) they are a `ParseError`.
  `enum` may still be declared inside a function, but not under the name of an outer type (`EnumHidesType`; open_bugs.md #166).
  - ⚠ This is about Arrow source. A Python module (`import[py]`) runs on CPython, so its functions may define classes
    and import modules (class factories, decorators, lazy imports) as in Python.
- **Exceptions**: a user exception implements the `Error` trait (`class MyErr(Error)` — classes can
  only inherit traits). `Exception` is the base of **every** exception, built-in or user-defined
  (task 10-19), so `except Exception` catches them all, as in Python. `except Error` is a static
  error pointing to `except Exception`.
  - Built-in exceptions follow **CPython 3.12's hierarchy** (`except LookupError` catches `KeyError`;
    `GeneratorExit` is not an `Exception`), take any positional arguments (`e.args`, CPython's
    `str(e)` / `repr(e)`), and `except m.Err:` names a module's exception (python_builtins_plan.md 4-1〜4-3).
  - An exception's fields (`message` / `args` / `line` / `OSError`'s `errno` …) are `let` (open_bugs.md #31, decided 2026-12-23):
    written once in the class's `__init__`, never after (`e.message = ..` is `AssignToImmutableField`, `setattr` a `TypeError`),
    unlike CPython.
  - Exceptions raised by CPython (`import[py]`; pandas_import_plan.md 2-1): a built-in one arrives as the Arrow exception
    of the same name (`except ValueError:`); one defined in Python stays a CPython object, caught by `except m.Err:` and by
    the built-in exceptions it inherits (CPython's `isinstance`). They used to all be `ForeignError`.
- **`getattr(o, name)` with a name known only at run time is `Any`** (open_bugs.md #180): narrow it or cast it before use. A literal name
  has the type of the member. The results of `dict(x)` / `set(x)` / `next(it)` / `map(f, xs)` / `sum(xs)` / `f(*xs)` have static types too.
- **Built-ins that take an iterable are templates** (open_bugs.md #201, decided 2026-12-27; `fn sum[T](iterable: Iterable[T], start: T = 0) -> T`
  in `src/built_in_stab/builtins.ars`): `T` comes from the argument types and is never written. The result of `sum` has the elements' type
  also when there is nothing to add: `0.0` for an empty `list[float]`, `0j` for `list[complex]` (CPython gives `0`).
- **A function that returns a `mut` global or a `static mut` returns the same object every time** (open_bugs.md #179, decided 2026-12-27), as in
  CPython: `[bump(), bump()]` holds one list twice. Binding the result to a variable copies it.
- **Recursion that is too deep in a compiled function ends the process** (open_bugs.md #1, decided 2026-12-27): the OS stops it when the stack
  is used up (`0xC00000FD` on Windows) and `except` cannot catch it. On the VM it is `RecursionError` at 1000 calls.
- **`list` has CPython's methods** (open_bugs.md #7, decided 2026-12-23), but `xs.copy()` copies the elements too (like
  `d.copy()` / `s.copy()`), and `xs.extend(it)` adds nothing when `it` raises halfway. A name a built-in value does not have
  (`xs.foo()`) is a static error.
- **Python code shares references; Arrow code copies** (known_bugs.md #1). Arrow copies a value whenever it is stored
  (field, dict, `append`, `xs[i] = v`, slice assignment, set `add`, `mut` declaration, reassignment `x = y` / `x += ys`
  (open_bugs.md #75), closure capture) so a `let` value can never change
  through another holder. A Python module (`import[py]`) runs on CPython, where stores share the object (aliases,
  parent/child references and registries behave as in Python). A Python class without `__eq__` / `__hash__` compares and
  hashes by identity; an Arrow class still compares by contents. A Python object bound in Arrow is shared too (it must be
  bound with `mut`, below).
  - ⚠ Python modules used to be translated to Arrow and run by Arrow (`import[py]` until 2026-11-06); the CPython path
    was named `import[py-int]`, which is now a parse error (write `import[py]`; pandas_import_plan.md D-6 / 3-2).
  - ⚠ A `let` copies whenever its source can change, as `let x = <mut name>` does (known_bugs.md #59): `let b = v` inside
    `for v in xs` copies the element (the loop variable aliases an element of a container that may change), and
    `let a, let b = <rhs>` copies each `let` element unless the right-hand side is a name that cannot change (a `let`
    tuple). Numbers and strings are never copied (same value).
- **Python objects must be bound with `mut`** (`implementation_logs/pandas_import_plan.md` D-3, task 1-2). A CPython
  object (an `import[py]` value that stays a Python object: instances, functions, arrays, big ints …) is shared, not
  copied, so other references can change it; `let` / `const` / `freeze` and a parameter that is not `mut` cannot hold one
  (`fn f(mut d: pd.DataFrame)`; ⚠ except a **generator function's parameters**, which can only be `let` and so may hold one —
  task 2-13). Static error `ImmutablePythonObject` when the type says so (a Python class instance, or a
  container of them, or a `py_list` / `py_dict` / `py_set`), otherwise a runtime `TypeError` at the binding. Values
  converted to Arrow values at the boundary (`int`, `str`, `tuple`, the result of `=> list[int]` …) are Arrow values and
  can be bound with `let`.
  - Implicit bindings follow the same rule (D-11, task 2-10): write `for mut f in ..` (all targets of `for mut k, v`),
    `[.. for mut f in ..]` and `except E as mut e`. Without `mut`, receiving a Python object is a static
    `ImmutablePythonObject` when the type says so, otherwise a runtime `TypeError` at the binding — even when the iterated
    binding is itself `mut`. `for mut x in xs` binds a **copy** of an Arrow element (like `mut x = elem`); plain
    `for x in xs` still aliases the element. (`match` binds no new names; Arrow has no `with`.)
- **Collections are exchanged with Python through `py_list[T]` / `py_dict[K, V]` / `py_set[T]`** (pandas_import_plan.md
  D-12, task 2-7). These built-in types hold a CPython list / dict / set; their operations have Python's meaning
  (methods are exactly CPython's, display is `['a']`) and they never mix with Arrow's `list` / `dict` / `set`
  (`pl + [1]` and `let xs: list[int] = pl` are static errors). Convert with the cast `=>`: `xs => py_list[int]`,
  `pl => list[int]`; the cast copies to the depth the target type names (`[[1]] => py_list[py_list[int]]`) and checks the
  elements (`TypeError` on a mismatch). A list / dict / set returned by Python arrives **uncopied** as `py_list` etc.
  (Python's later changes are visible), and a stub's `list[T]` reads as `py_list[T]`. An Arrow collection cannot be an
  element (`py_list[list[int]]` is an error). Like every Python object they are bound with `mut`.
  Elements are checked against the declared type **on every read** (subscript, `for` / comprehension, method results;
  `FfiTypeError` on a mismatch, an int read as `float` becomes a float) because Python may change the shared object later
  (task 2-12).
  - **Values from Python are checked against their declared type where they enter Arrow** (open_bugs.md #21, decided
    2026-12-02): a Python module's variables and the attributes / properties of Python objects (every read), the arguments
    Python passes to Arrow functions, methods and classes (against the parameter annotations, class / trait / protocol names
    included: open_bugs.md #51), the elements of an
    `Iterator[T]` (the iterator is wrapped in an Arrow generator that checks each element), and values Python assigns to
    fields of Arrow objects. A mismatch is `FfiTypeError`, an int that does not fit in 64 bits is `OverflowError`, an int
    declared `float` becomes a float — the same rule as Python function results. A Python list passed where an Arrow
    `list[int]` is declared is a mismatch (declare `py_list[int]`).
  - A numpy array stays a Python object; `a => list[float]` (`list[list[float]]` for 2-D) makes an Arrow list. It means
    `a.tolist() => list[float]` but reads the numeric buffer directly (pandas_import_plan.md 4-3). Anything with a numeric
    buffer or a `tolist()` method casts the same way.
  - Passing an Arrow list / dict / set (or a tuple holding one) to Python **without a cast is an error, literals
    included** (task 2-11): write `np.array([1, 2] => py_list[int])`. It covers call arguments (keywords and `*` / `**`
    spreads too), subscripts, element / attribute assignment and operator operands — static `ArrowCollectionToPython`
    when the types say so, otherwise a runtime `TypeError`. `pyobj in xs` with an Arrow container on the right is
    compared on the Arrow side (nothing is passed).
- **Arrow instances, classes and generators reach Python uncopied** (pandas_import_plan.md 2-6, D-9). An instance is
  shared (passing it twice gives the same Python object; it comes back as the same instance) and appears as a subclass of
  `arrow.ArrowObject` named after the Arrow class, exposing only the special methods the class defines. It is
  **writable only when passed as a `mut` variable (or an expression) argument**, read from a writable one, or returned by
  an Arrow function; otherwise (a `let` variable, stored into a Python object, an operand, a cast element) Python gets a
  read-only view — attribute assignment and `mut self` methods raise `TypeError`. Classes and generator functions are
  callables, generators are Python iterators. Touching them from another Python thread raises `RuntimeError`.
- **`object()` cannot be called in Arrow source** (phase 6 task 6-10): a static error. A Python module's `object()`
  sentinels are CPython objects, shared through Arrow bindings (`examples/interop/py_object.ar`). `object` itself is
  still the base of every value (`isinstance(x, object)` / `x is object` are always true) and annotates like `Any`.
- **Attribute hooks (`__setattr__` / `__delattr__` / `__getattr__` / `__getattribute__`) exist only in Python classes**
  (known_bugs.md #10 / #11 / #12). A Python class runs on CPython, so its hooks behave as in Python, also for reads and
  assignments from Arrow (they are CPython's `getattr` / `setattr`). Defining any of these hooks in an Arrow class is a
  `ParseError` — Arrow members are fixed by the class body.
- **`getattr` / `hasattr` / `setattr` see only public members of Arrow instances and classes** (object_memory_plan.md D-26,
  decided 2026-12-16): a `private` / `protected` name is `AttributeError` even from inside the class (`hasattr` is `False`,
  `getattr(o, n, d)` gives `d`), as from Python. Written accesses (`self.x`) are checked statically; the runtime keeps no
  class context for access checks.
- **`obj.method` read as a value is a bound method** (the receiver is bound, as in Python; task 1-8).
  Binding never fails; calling a `mut self` method of an immutable receiver (`let` / frozen) is an
  error at the call, exactly as the direct call `obj.method(..)` would be (static via the function type's
  `mutates_immutable` mark; instances are also stopped at run time). `gen` methods and methods of built-in
  values (`push = xs.append`) bind too (task 1-10; readable names: `names::BUILTIN_VALUE_METHODS`).
- **Block scope, checked statically** (`implementation_logs/name_scope_plan.md` phase 1): a name bound inside
  `if` / `for` / `while` / `match` / `block:` / `try` (including the `for` variable and `except .. as e`) is gone after
  the block, in functions too. Reading a name that is not visible is a static `name '..' is not defined`. Only a
  `fn` / `gen` / method body may read a module top-level name bound **later** (forward reference); top-level code may
  not (functions are not hoisted). A nested function cannot capture an outer local bound after its definition.
  - ⚠ Except recursion: a nested function may call itself, and `fn` / `gen` definitions written **back to back** (no
    statement in between) form a group whose members may call each other (phase 3; no forward declaration). Neither
    copies the function value, so no `Rc` cycle (`CapturedVar::SelfFn` / `Sibling`). A nested `fn` with a runtime decorator (`@deco`)
    is bound after it is decorated, so its body cannot name itself (open_bugs.md #151).
  - ⚠ Each round of a loop makes new variables: the loop variable and every name declared in the body (open_bugs.md
    #77 / #83, decided 2026-12-18). A nested function kept from one round still sees that round's variable after the loop
    (`[100, 101, 102]`, where CPython's closures all see the last value).
  - ⚠ Class members are not variables: inside methods and the class body write `self.x` / `C.K` (bare `x` is
    `BareClassMember`). A local may reuse a member's name.
- No `nonlocal` keyword: declare the outer variable as `mut` to allow inner functions to modify it
- `static mut` instead of a class-level attribute for shared closure state across calls. In a template function or class it is one
  variable per instantiation (`f[int]` and `f[str]` do not share it, like C++; open_bugs.md #75, decided 2026-12-26); in a default
  method of a trait with type arguments, one per type arguments of the trait
- `if` / `for` / `while` / `match` / `block` can be used as expressions with a `->Type` annotation
- `block_return val` exits a block/if/match/for/while expression with a value (not a function return)
- `loop_yield val` accumulates values in a `for`/`while` expression into a list (only valid inside `for`/`while` expressions)
- `break` exits the innermost `for`/`while` loop; it propagates through nested `if`/`match`/`block:` expressions to reach the enclosing loop; in a `for`/`while` expression using `loop_yield`, `break` returns the accumulated list; differs from `block_return None` which explicitly sets the expression result to `None`
- Access control uses section markers (`public:` / `private:` / `protected:`) rather than per-member keywords; default accessibility is `public`
- `mng <- async->T: body` submits a concurrent task to an `AsyncManager`. At submission `let` variables are deep-cloned,
  but **`mut` variables are shared by reference**: the task mutating a `mut` list (`xs.append(..)`) changes the caller's
  list, while rebinding (`n = 5`) does not propagate (decided in `implementation_logs/ffi_value_exchange_plan.md` 7-20).
  - ⚠ The shared contents are **not synchronised** — mutating the same `mut` value from the caller and a task at the same
    time is a data race. Return results with `block_return` instead.
  - Reading the same `mut` list / dict / instance / str from the caller and tasks at the same time is safe: a value
    passed to a task as `mut`, everything reachable from it, and values later stored into it are marked shared, and
    their reference counts and borrow flags are then atomic (object_memory_plan.md D-2 / 2-7, `value/share_mark.rs`).
    Every kind of value carries the mark since 2-10 (tuples, sets, bytes, `fixed_list`, modules …). Functions and classes
    reached through a shared value are called through **each thread's own copy** (same identity: `id()`, `===`, hashing
    use the original; a copied class's `static mut` is that thread's own, as for any class sent to a task).
  - ⚠ Thread-bound values (file objects, `AsyncManager`, `Signal`) and generators are never shared, even through `mut`:
    passed directly, the task gets a detached copy and using it is a `RuntimeError` (a suspended generator cannot be
    copied: `ValueError` at the first `next`); `EventLoop` is the task's own loop (7-19). Reached **inside** a shared value
    (`mut gens = [g]`), they belong to the thread that shared them: other threads may hold and pass them around, but
    using them (`next(g)`, `s.emit(..)`, file methods) is a `RuntimeError` (object_memory_plan.md 2-10, decided 2026-12-05).
  - A class sent to a task is the task's copy, `static mut` included (open_bugs.md #79 / #81): one copy per class per
    submission (a static holding the class's own instances is fine), its statics are dropped when the task ends (a file held
    there is flushed then), and an instance the task returns belongs to the caller's class (`r.all` reads the caller's static).
  - Python objects (`import[py]`) are shared with a task like `mut` values; their operations run one at a time under
    the GIL. Waiting for tasks (`wait_for_finish`, `EventLoop.run`) releases the GIL, so a task that uses Python never
    deadlocks a waiter that Python called (pandas_import_plan.md 2-8). Wrappers Arrow handed to Python are bound to the
    thread that made them (`RuntimeError` from a task).
