# Language Comparison: Rust · Python · Arrow

How common constructs are written in Rust, Python and Arrow. The Arrow column is checked against the current
implementation; the full rules are in [docs/grammar/](grammar/) (start from [spec.md](spec.md)).

---

## Variable Declaration

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| Immutable binding | `let x = 5` | `x = 5` (all mutable) | `let x = 5` |
| Mutable binding | `let mut x = 5` | `x = 5` | `mut x = 5` |
| Constant | `const X: i32 = 5` | `X = 5` (convention only) | `const X = 5` (immutable as a whole, contents included) |
| State shared across calls | `static` | function attribute / global | `static mut x = 0` (inside a `fn`) |
| Demote mutable to immutable | — | — | `freeze x` (same as `let x = x`) |
| Shadow an outer name | `let x = ..` again | assignment | not allowed (`VariableRedeclaration`) |
| Assign a module global from a function | — | `global x` | just assign (`x = 1`); no `global` / `nonlocal` |
| Compound assign | `x += 1` | `x += 1` | `x += 1` |

---

## Primitive Types

| Type | Rust | Python | Arrow |
|---|---|---|---|
| Integer | `i64`, `i32`, `usize`, … | `int` (unbounded) | `int` (64-bit; overflow raises `OverflowError`) |
| Float | `f64`, `f32` | `float` | `float` (`int` is never converted implicitly) |
| Boolean | `bool` (`true`/`false`) | `bool` (`True`/`False`) | `bool` (`True`/`False`) |
| String | `String`, `&str` | `str` | `str` |
| Bytes | `Vec<u8>`, `&[u8]` | `bytes` | `bytes` (`b"..."`) |
| None / unit | `()`, `Option::None` | `None` | `None` |
| C-width types (FFI) | `i8` … `u64`, `f32` | `ctypes` | `int8` … `uint64`, `float32`, `float64` |
| Numeric literals | `1_000`, `0xFF`, `0b1010`, `0o77` | same | same |

---

## Collections

| Collection | Rust | Python | Arrow |
|---|---|---|---|
| Dynamic array | `Vec<T>` | `list` | `list[T]` (the element type is required in annotations) |
| Hash map | `HashMap<K,V>` | `dict` | `dict[K, V]` |
| Fixed tuple | `(T1, T2, …)` | `tuple` | `(v1, v2, …)` / `tuple[T1, T2]` |
| Hash set | `HashSet<T>` | `set` | `set[T]` / `frozenset[T]` |
| Empty typed list | `Vec::<i32>::new()` | `[]` | `let xs: list[int] = []` |
| Empty dict | `HashMap::new()` | `{}` | `let d: dict[str, int] = {}` or `dict[str, int]()` |
| Empty set | `HashSet::new()` | `set()` | `let s: set[int] = set()` |
| Set literal | — | `{1, 2, 3}` | `{1, 2, 3}` |
| Comprehension | iterator chain | `[x for x in xs if ..]` | `[x for x in xs if ..]` / `{..}` (no dict comprehension) |
| Tuple unpack | `let (a, b) = t` | `a, b = t` | `let a, mut b = t` (each name needs `let` / `mut`) |
| Nested generics | `Vec<Vec<i32>>` | `list[list[int]]` | `list[list[int]]` |
| Python's own list/dict/set | — | — | `py_list[T]` / `py_dict[K, V]` / `py_set[T]` (convert with `=>`) |

---

## Type System

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| Optional value | `Option<T>` | `Optional[T]` / `T \| None` | `Option[T]` (`Optional` is not accepted) |
| Union | `enum Foo { A(i32), B(String) }` | `Union[int, str]` | `Union[int, str]` (must be narrowed before use) |
| Intersection | `T: A + B` | — | `Intersection[A, B]` |
| Any type | `dyn Any` | `Any` (anything goes) | `Any` (nothing goes: narrow with `is` / `mustbe` first) |
| Newtype wrapper | `struct Meters(f64)` | `NewType('Meters', float)` | `new_type Meters: float` |
| Primitive conversion | `x as i64` | `int(x)`, `float(x)` | `int(x)`, `float(x)` |
| Custom conversion | `impl From<T> for U` | `__int__`, `__float__` | `fn __cast__[U](self) -> U`, used by `x => U` |
| Runtime type check | `x.is::<T>()` | `isinstance(x, T)` | `x is T` |
| Negative type check | — | `not isinstance(x, T)` | `x is not T` (only on `Union` / `Option`) |
| Type narrowing | `if let Some(v) = x` | `isinstance` guard (mypy) | `if x is T:` (inside that branch only) |
| Runtime assertion | — | `assert isinstance(..)` / `cast` | `x mustbe T` |
| Result type | `Result<T, E>` | — | `Result[T, E]` with `Ok(..)` / `Err(..)` |
| Pointer from FFI | `*const T` | `ctypes.POINTER` | `Ptr[T]` (cannot be created or dereferenced in Arrow) |

---

## Functions

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| Function definition | `fn f(x: i32) -> i32 { … }` | `def f(x: int) -> int: …` | `fn f(x: int) -> int:` (parameter and return annotations are required) |
| Mutable parameter | `fn f(x: &mut T)` | — | `fn f(mut x: T)` (the caller must pass a mutable value) |
| Default params | — (use `Option` / builder) | `def f(x=1)` | `fn f(x: int = 1)` |
| Keyword args | — | `f(x=1)` | `f(x=1)` |
| Variadic | macros | `*args` / `**kwargs` | `fn f(let ...: int)` called as `f(... = 1, 2)`; read `local::args` |
| Spread at call site | — | `f(*xs)` / `f(**d)` | `f(*xs)` / `f(**d)` |
| No return | `-> ()` | `-> None` | `-> None` |
| One-line body | `{ expr }` | `def f(): return 1` | not allowed (the body starts on the next line) |
| Closure / lambda | `\|x\| x * 2` | `lambda x: x * 2` | inner `fn` (no `lambda`) |
| Immutable capture | move / borrow | cell | copy of the value at definition time |
| Mutable capture | `Rc<RefCell<T>>` | `nonlocal` | `mut` variable is shared (no `nonlocal`) |
| Generator | custom `Iterator` impl | `def f(): yield …` | `gen f() -> T: yield …` (lazy; no `return`, no `yield from`) |
| Generics | `fn f<T: Trait>(x: T)` | `def f[T](x: T)` (PEP 695) | `fn f[T: Trait](x: T)`; call with explicit type args `f[int](x)` |
| Runtime decorator | — | `@decorator` | `@decorator` |
| Compile-time code generation | `macro_rules!` / proc macros | — | metafunctions (`exprconst fn` / `exprconst !fn`) and `!decorator` |
| Function type | `fn(i32) -> i32` / `impl Fn` | `Callable[[int], int]` | `function[let int]->int` |
| Named-param function type | — | `Callable` / `Protocol` | `function{let name: int}->int` |
| Zero-param function type | `fn() -> i32` | `Callable[[], int]` | `function[]->int` |
| Any callable | `dyn Fn` | `Callable[..., Any]` | `function` |

---

## Classes & Structs

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| Definition | `struct Foo { x: i32 }` + `impl Foo { … }` | `class Foo: …` | `class Foo:` (top level only) |
| Inheritance | traits only | `class Bar(Foo)` | traits only (`class Bar(TraitA, TraitB)`) |
| Constructor | `impl Foo { fn new(…) -> Self }` | `def __init__(self, …)` | generated from fields; or explicit `fn __init__(mut self, …)` |
| Immutable field | `x: T` | `self.x = …` | `let x: T` (contents immutable too) |
| Mutable field | `x: T` + `mut` binding | `self.x = …` | `mut x: T` |
| Field default | — | `x = default` | not allowed for `mut` / `let` fields (set it in `__init__`); `const` / `static mut` take an initial value |
| Class-level shared field | — | class attribute | `static mut field: T = …` / `const K: T = …` |
| Instance method | `fn method(&self) -> T` | `def method(self) -> T` | `fn method(self) -> T` |
| Mutating method | `fn method(&mut self)` | `def method(self)` | `fn method(mut self)` |
| Self type | `Self` | `Self` (typing) | `Self` |
| Static method | `fn f()` inside `impl` | `@staticmethod` | `static fn f()` |
| Class method | — | `@classmethod def f(cls)` | `class_method fn f(cls: type[Self])` |
| Operator overload | `impl Add for Foo` | `def __add__(self, other)` | `fn __add__(self, other: Foo) -> Foo` (reflected `__radd__` too) |
| Subscript get / set | `impl Index` / `IndexMut` | `__getitem__` / `__setitem__` | `__getitem__` / `__setitem__` |
| Custom iteration | `impl Iterator` | `__iter__` / `__next__` | `gen __iter__(self) -> T:` |
| Freeze hook | — | — | `fn __freeze__(mut self)` |
| Copy hook | `impl Clone` | `__copy__` | `fn __copy__(self) -> Foo` (used by `obj.copy()`) |
| Bound method as a value | closure `\|x\| obj.m(x)` | `f = obj.m` | `let f = obj.m` |
| Call a function stored in a field | `(self.f)(x)` | `self.f(x)` | `self.f(x)` |
| Descriptor / property | — (getter methods) | `@property` / `__get__` / `__set__` | `__get__` / `__set__` on a `static mut` / `const` member; built-in `property` |
| Dynamic attributes | — | `setattr(obj, "new", v)` | not allowed: members are fixed by the class body (`__setattr__` / `__getattr__` cannot be defined) |
| Repr | `impl Display` | `def __repr__(self)` | `fn __repr__(self) -> str` |

---

## Traits / Interfaces

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| Nominal interface | `trait Foo { fn method(&self); }` | ABC | `trait Foo:` with methods whose body is `...` (on the next line) |
| Structural interface | — | `class Foo(Protocol): …` | `protocol Foo:` (satisfied by having the members) |
| Built-in protocols | `IntoIterator`, … | `Iterable`, `Sequence`, `Sized`, … | the same names, built in (no import) |
| Default method | provided method | method in the ABC | method with a body in the trait |
| Fields in an interface | — | — | `trait Named: mut name: str` |
| Implementing a trait | `impl Foo for Bar { … }` | `class Bar(Foo): …` | `class Bar(Foo):` |
| Trait-qualified field access | `<Self as Trait>::method()` | — | `self::TraitName.field` (fields only) |
| Generic constraint | `fn f<T: Foo>(x: T)` | `TypeVar('T', bound=Foo)` | `fn f[T: Foo](x: T)` |
| Compound constraint | `T: Foo + Bar` | — | `T: Foo and Bar` |
| Check conformance | `x: &dyn Foo` | `isinstance(x, Foo)` | `x is Foo` |

---

## Generics / Templates

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| Generic function | `fn f<T>(x: T) -> T` | `def f[T](x: T) -> T` | `fn f[T](x: T) -> T` |
| Generic class | `struct Box<T> { … }` | `class Box[T]: …` | `class Box[T]:` |
| Instantiate | `Box::<i32> { … }` / inferred | `Box[int](…)` / inferred | `Box[int](…)` (type arguments are always explicit) |
| Call with explicit type | `foo::<i32>(x)` | — | `foo[int](x)` |
| When instantiated | compile time (monomorphization) | never (erased) | before execution, at expansion time |

---

## Enums

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| Basic enum | `enum Color { Red, Green, Blue }` | `class Color(Enum): Red = 0 …` | `enum Color:` with one member per line |
| Auto value | starts at 0 | `auto()` | starts at 0 |
| Explicit value | `Red = 5` | `Red = 5` | `Red = 5` (must be `int`) |
| Access a member | `Color::Red` | `Color.Red` | `Color.Red` |
| Integer value | `Color::Red as i32` | `Color.Red.value` | `Color.Red.value` |
| Data-carrying variant | `enum Msg { Move { x: i32, y: i32 } }` | — | not supported |
| Compare | `matches!(x, Color::Red)` | `x == Color.Red` | `x == Color.Red` |
| Is it a `Color`? | (static type) | `isinstance(x, Color)` | `x is Color` |

---

## Control Flow

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| If / else if / else | `if … { } else if … { } else { }` | `if …: elif …: else:` | `if …: elif …: else:` (the condition must be `bool`) |
| Truthiness | — | `if xs:` | not used: write `if len(xs) > 0:` |
| While loop | `while cond { }` | `while cond:` | `while cond:` |
| For loop | `for x in iter { }` | `for x in iter:` | `for x in iter:` / `for mut x in iter:` (mutable copy) |
| Loop `else` | — | `for …: … else: …` | not supported |
| Range | `0..n`, `(0..n).step_by(2)` | `range(n)`, `range(0, n, 2)` | `range(n)`, `range(0, n, 2)` |
| Break / Continue | `break`, `continue` | `break`, `continue` | `break`, `continue` (they pass through `if` / `block` expressions) |
| Pass (no-op) | — | `pass` | `pass` |
| Pattern matching | `match x { pat => expr, … }` | `match x: case pat: …` | `match x:` with `case value:` arms or `is Type:` arms (not mixed; no guards, no structural patterns) |
| Wildcard arm | `_ => …` | `case _: …` | `case _:` |
| Block scope | `{ … }` | — (function scope) | every block is a scope; `block:` makes one explicitly |
| If as expression | `if c { a } else { b }` | `a if c else b` | `if c ->T:` … `block_return a` … `else:` … `block_return b` |
| Loop as expression | — | `[x for x in …]` | `for x in it ->list[T]:` … `loop_yield x` |
| Match as expression | `match x { … }` | — | `match x ->T:` … `block_return v` |
| Block expression | `{ let x = 1; x + 1 }` | — | `block ->T:` … `block_return v` |
| Walrus | — | `(n := f())` | not supported |

---

## Error Handling

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| Try / catch | — | `try: … except E as e: …` | `try: … except E as e: …` |
| Finally | — | `finally:` | `finally:` |
| Bare catch | — | `except:` | `except:` |
| Catch several types | — | `except (A, B):` | one `except` per type |
| Catch everything | — | `except Exception:` | `except Exception:` (`Exception` is the base of every exception) |
| User exception | `impl Error for MyErr` | `class MyErr(Exception)` | `class MyErr(Error)` (implement the `Error` trait) |
| Raise | `panic!()` / `return Err(…)` | `raise ValueError("msg")` | `raise ValueError("msg")` |
| Assert | `assert!(c)` | `assert c, "msg"` | not supported: `if not c: raise AssertionError("msg")` |
| Error propagation | `?` | re-raise | re-raise |
| Built-in errors | `std::io::Error`, … | `TypeError`, `ValueError`, … | the CPython 3.12 hierarchy (`except LookupError` catches `KeyError`) plus `AccessError` |

---

## Access Control

| Level | Rust | Python | Arrow |
|---|---|---|---|
| Public | `pub` on each item | convention | `public:` section marker (the default) |
| Private | no modifier | `_name` convention | `private:` section marker |
| Protected | — | `__name` name mangling | `protected:` section marker, **in traits only** |
| How it is written | per item | per name | section markers at the members' indentation, lasting until the next marker |

---

## Async / Concurrency

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| Async function | `async fn f() -> T` | `async def f() -> T` | — (submit model, no `async fn`) |
| Await | `.await` | `await expr` | — |
| Thread pool | `rayon` / `tokio::spawn` | `ThreadPoolExecutor` | `AsyncManager(num_thread=N)` |
| Submit task | `pool.spawn(…)` | `executor.submit(fn, …)` | `mgr <- async ->T:` body with `block_return v` |
| Task capture | move closure | closure | `let` → deep copy; `mut` → shared (not synchronized) |
| Wait for all | `join_all(…).await` | `wait(…)` | `mgr.wait_for_finish()` then `mgr.results` |
| Check done | `.is_finished()` | `.done()` | `mgr.all_done()` |
| Task states | — | `Future` states | `Async.Waiting`, `Async.Running`, `Async.Done` |
| Events | channels | callbacks | `Signal[T]` with `on` / `once` / `off`, `EventLoop` |

---

## Module / Import

| Concept | Rust | Python | Arrow |
|---|---|---|---|
| Import module | `use crate::foo;` | `import foo` | `import foo` (CPython's rules: `import a.b` binds `a`, packages, relative imports) |
| Import item | `use foo::bar;` | `from foo import bar` | `from foo import bar` |
| Prefer compiled | — | `.pyc` | `import foo` prefers `foo.arc` over `foo.ar` |
| Force source / compiled | — | — | `import[ar] foo` / `import[arc] foo` |
| Python | — | native | `import[py] module` (runs on CPython) |
| C / C++ | `extern "C"` | `ctypes` | `import[cpp-dll]` / `import[cpp-lib]` (types from the header) |
| Rust crate | `use` | — | `import[rs] crate` |
| .NET | — | `pythonnet` | `import[cs-dll]` / `import[cs-proc]` |
| Node.js | — | — | `import[js-proc]` |

---

## Special / Unique to Arrow

| Feature | Syntax | Notes |
|---|---|---|
| Freeze binding | `freeze x` | Same as `let x = x`: rebinds `x` to a frozen deep copy (other holders stay mutable) and demotes it to `let`; calls `__freeze__` on the copy |
| Control flow as expressions | `block ->T:` / `if c ->T:` / `for … ->list[T]:` | `block_return v` returns a value, `loop_yield v` collects into a list |
| Newtype from primitive | `new_type Meters: float` | A distinct type; the value is `.value`. `5.0 => Meters` creates one |
| Static shared function state | `static mut n = 0` inside `fn` | One variable shared by every call of the function |
| Trait-qualified field access | `self::Trait.field` | Names the trait a field comes from |
| Values and conditions in types | `list[T]<\|N\|>`, `fn f(..) {n > 0} -> T:`, `tag Sorted by is_sorted` | Checked before running; what cannot be shown is a static error ([14_dependent_types.md](grammar/14_dependent_types.md)) |
| Metafunctions | `exprconst fn` / `exprconst !fn`, `code:`, `quote`, `<! !>`, `^`, `!deco` | Generate code before the program runs ([13_metafunctions.md](grammar/13_metafunctions.md)) |
| Partial native compilation | `arrow --compile mod.ar` | Emits `.arc` (source + native code) and `.ars` (type stub); importing `mod` runs eligible functions as native code |
| Static checking before running | — | All type errors are reported together and nothing runs until they are fixed |
