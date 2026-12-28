---
name: partial-compile
description: Use when running `cargo run -- --compile`, working with .arc/.ars partial-compilation output, modifying src/partial_compiler/ (LLVM codegen, eligibility rules, the typed ABI, or the Rust-crate import[rs] loader), or explaining/demoing how an Arrow (.ar) module gets compiled to native machine code and dispatched natively on import. Includes the canonical physics.ar demo workflow and full codegen implementation reference.
---

# Partial Compilation

A `.ar` module can be partially compiled to native machine code with `--compile`.
This produces two files next to the source:

| Output file | Contents |
|-------------|----------|
| `{stem}.arc` | Compiled module: binary header + embedded source text, optionally with a native shared library embedded (version 5; a DLL of an older version or another object layout is refused). The modules of a `--standalone` program hold no source (version 6) |
| `{stem}.ars` | Type stub: function/class/trait signatures with `...` bodies (used by the VS Code extension and the static type checker) |

## Canonical demo

`examples/interop/test_modules/physics.ar` is the canonical module for demonstrating native compilation.
`examples/interop/importation.ar` (section 1) is the corresponding runner that shows the full workflow.

```bash
# Step 1 — run interpreted
cargo run --release -- examples/interop/importation.ar

# Step 2 — compile the module
cargo run --release -- --compile examples/interop/test_modules/physics.ar
# Output:
#   NativeLib: compiling 6 function(s): potential, kinetic, vel_dot, ...
#   NativeLib: 6 function(s) embedded in examples\interop\test_modules\physics.arc
#   Compiled : examples\interop\test_modules\physics.arc
#   Stub     : examples\interop\test_modules\physics.ars

# Step 3 — run again with native dispatch (same command as Step 1)
cargo run --release -- examples/interop/importation.ar
```

## How the compiled module is used

When a `.ar` file imports a module, the parser prefers `.arc` over `.ar`.
If the `.arc` holds a DLL, on Windows it is **loaded from memory, no file written** (`src/mem_dll.rs`, full_compile_plan.md 4-3 /
D-8): sections mapped, `DIR64` relocations, imports via `LoadLibraryA`/`GetProcAddress`, page protections, `.pdata` registered with
`RtlAddFunctionTable`, `DllMain(PROCESS_ATTACH)`, then the export table. It refuses (an error, never a silent fallback) a TLS
directory, delay imports, forwarders, other relocation kinds, section alignment below a page. Never unloaded; the OS does not know
the module (no `DLL_THREAD_ATTACH`; invisible to debuggers and stack samplers). Its name in `native_libs` / errors is
`<memory>\{stem}_tl_{content hash}.dll` (`memory_native_lib_name`); one process never gets the same name twice, and each load is a
separate instance, so DLL globals are not shared.
On Linux the library is loaded from an anonymous memory file (`src/mem_so.rs`, full_compile_plan.md 7-4: `memfd_create` + `dlopen` of
`/proc/self/fd/<n>`; the descriptor stays open, because `dlopen` returns the library already loaded under the same path); on macOS, or when
that fails, from a private temporary file that is deleted as soon as it is loaded.
The OS and CPU of the machine code are read from the library's own header (`src/native_target.rs`): a `.arc` made on another system is
reported with both names and its source is used, or it is an error when it has none.
`AR_NATIVE_FROM_FILE=1` (set by `prof_stacks.ps1`) and `import[rs]` relays (Rust DLLs use TLS) use the old way:
`%TEMP%\{stem}_tl_{content hash}.dll`, not rewritten when an identical one exists (`materialize_native_lib`, copy_alloc_speed_plan.md
7-8: loading a freshly written DLL costs 0.1–0.8 s of antivirus scan), loaded via `libloading`.
Eligible functions are dispatched natively; all other functions tree-walk as usual.

```
import test_modules.physics                  # loads test_modules/physics.arc (parser)
test_modules.physics.total_energy(a, b, N)   # calls native code
```

For how the resulting module is *imported* (search order, cache keys, `import[rs]` vs `.arc`), see the `importation` skill.

---

# Partial Compile — Implementation Reference

This section describes the partial compile subsystem (`src/partial_compiler/`) in detail, derived from the actual source code.

---

## Overview

`--compile <file.ar>` takes a parsed Arrow module and produces two output files:

| File | Purpose |
|------|---------|
| `{stem}.arc` | Compiled module — binary blob consumed by the importer at runtime |
| `{stem}.ars` | Type stub — text read by the type checker and VS Code extension |

There is a single native backend, with a source-only fallback:

1. **clang** — emits LLVM IR text, then shells out to `clang -O3 -shared` → version 5 `.arc` (DLL embedded)
2. **Source-only** — writes a v0 `.arc` (no native code) with a warning: no compiler, or an empty module (no statement at all)

(An inkwell/JIT backend existed behind `feature = "llvm"`; it was removed — building it
requires MSVC-built LLVM dev libraries, which are not obtainable in this environment.
`clang.exe` alone is enough for the path above.)

---

## Module Map

```
src/partial_compiler/
├── mod.rs             — public re-exports: compile, load_tlc, take_native_bytes, NativePayload
├── module_compiler.rs — writes the .arc, runs clang, thread-local cache of the native payloads
├── standalone.rs      — `--standalone` / `--standalone-exe`: every module a program reaches, compiled into one folder / one exe
├── linker.rs          — links the modules' object files and `arrow_standalone_rt.lib` into one exe (`--standalone-exe`)
├── llvm_codegen/      — LLVM IR text generator (compiled to a DLL or an object file by clang)
├── stub_gen.rs        — .ars stub text generator
└── rs_loader/         — import[rs] native Rust crate loader
src/build_target.rs    — `Target`: the OS and CPU the machine code is made for (see "The target")
src/arc_format.rs      — the .arc header: versions, OBJECT_LAYOUT, table lengths, `parse` (also used by the VS Code extension)
```

Inside `llvm_codegen/` (each file starts with a comment saying what it covers; the full list is in the `codebase-map` skill):

| Files | What they generate |
|-------|--------------------|
| `mod.rs`, `function.rs`, `context.rs`, `stmt.rs`, `expr.rs`, `expr/` | eligibility, one function and its entries, registers / arena / checks, statements, expressions |
| `status_ret.rs`, `cb_entries.rs`, `cb_census.rs` | the `{status, value}` returns, the list of callbacks, which callbacks depend on the interpreter |
| `class_descs.rs`, `heap_ops.rs` | class descriptors in the DLL, allocation / release helpers (`@_ar_*`) |
| `overloads.rs`, `blk.rs`, `spec.rs`, `len_variant.rs`, `tag_dispatch.rs`, `fn_aliases.rs` | overloads chosen from static argument types, function variants, and which one a call goes to |
| `lift.rs`, `cells.rs`, `for_mut.rs` | nested functions, captured `mut` variables, `static mut`, `for mut` |
| `owned*.rs`, `cursor_locals.rs`, `field_views.rs`, `pinned.rs`, `obj_lists.rs`, `coll_inline.rs`, `dict_inline.rs` | instances, lists, dicts and sets held by address |
| `str_*.rs`, `text_*.rs`, `bytes_views.rs` | strings and bytes held by address, concatenation, comparison |
| `tagged_*.rs`, `tuple_locals.rs`, `tup_returns.rs`, `type_tests.rs` | 16-byte tagged values, tuples, `x is T` |
| `num.rs`, `self_rewind.rs`, `self_zero.rs`, `call_args.rs` | numbers of known types, arena rewinds, argument binding at compile time |

---

## The `.arc` Binary Format

`src/arc_format.rs` is the only definition (its module comment gives every version field by field). `MAGIC = b"TLC\x00"` is at
byte 0 of every valid file. This arrow writes three versions:

```
[4 bytes]  magic    : b"TLC\x00"
[4 bytes]  version  : u32 LE   (0 = source only, 5 = source and DLL, 6 = DLL only)
[4 bytes]  name_len : u32 LE
[name_len] name     : UTF-8 module name
-- versions 0 and 5 only --
[4 bytes]  src_len  : u32 LE
[src_len]  source   : UTF-8 source text
-- versions 5 and 6 only --
[4 bytes]  n_callbacks   : u32 LE   entries of ArCallbacks (interpreter table) the DLL uses
[4 bytes]  n_runtime     : u32 LE   entries of ArRuntime (runtime table) the DLL uses
[4 bytes]  object_layout : u32 LE   arc_format::OBJECT_LAYOUT of the arrow that compiled it
[4 bytes]  n_fns         : u32 LE
for each fn:
  [4 bytes]      fn_name_len : u32 LE
  [fn_name_len]  fn_name     : UTF-8
  [4 bytes]      n_params    : u32 LE
[4 bytes]  dll_len  : u32 LE
[dll_len]  dll_bytes: raw shared-library bytes
```

Version 0 is written when native compilation is skipped (no function, definition or import in the module, or no compiler).
Version 6 is written only by `--standalone` / `--standalone-exe` (full_compile_plan.md 6-6, D-22): the program's trees and types are in
`program.image`, so the original source is not shipped; `dll_len` is 0 for a module without statements. Everything that needs the source of
an `.arc` (`arrow x.arc`, `import` of an `.arc`, building from an `.arc` entry) goes through `arc_format::need_source`, which turns a
version 6 file into an error instead of an empty module.

**What `arc_format::parse` refuses** (a static import error, the same in the CLI and the VS Code extension; it says to recompile
with `arrow --compile`):

| File | Reason given |
|------|--------------|
| a DLL of version 1 / 3 / 4 | compiled by an older arrow (version 2 is refused as unsupported: it was the format of a removed JIT backend) |
| version 5 / 6 with another `object_layout` | compiled by an older / a newer arrow — compared **before** the table sizes |
| version 5 / 6 with a larger table than this arrow has | compiled by a newer arrow |

**When to raise `OBJECT_LAYOUT`** (13 since full_compile_plan.md 5-8: every exported name carries the module name; the constant's comment lists what each number changed): the bytes of an
instance / `str` / `list` / `dict` / `set` / `bytes` block, of `ClassDesc`, `ErrSlot` or `ArArg`; the tag numbers; the signature or
failure convention of a callback or of a public entry; inserting, removing or reordering a table entry. Generated code has all of
these built in as numbers, so an unnoticed difference reads the wrong bytes. So does changing what `type_check/refine/lower.rs` turns
the dependent-type syntax into (hidden arguments, the `let N: int` field of `class C<|N: int|>`): the importer lowers the embedded
source itself and must get the fields and entries the DLL was compiled for. The fields a generated `__init__` computes
(`value::InitCalc`) are checked at load through the mark in the first item of the `_ord` table (`init_calc_mark`). Appending an entry at the end of a table needs only
`CALLBACK_TABLE_LEN` / `RUNTIME_TABLE_LEN` (a compile-time `assert!` in `native_api/mod.rs` stops the build otherwise).

`.arc` files are not tracked by git: `scripts/compile_arcs.ps1` makes them from the lists `gate/arc_modules.txt` /
`examples/arc_modules.txt`, and `gates_every_time.ps1` calls it. Only the deliberately mismatched fixtures are tracked
(`gate/ffi/native_older_arc_error.ar` / `native_newer_arc_error.ar`, `examples/interop/older_arc_error.ar` / `newer_arc_error.ar`).
⚠ Two arrows with different layouts cannot run each other's `.arc`, so `compare_outputs.ps1 -A` and the other `-A` gates that read
the same `gate/` do not work across a layout change: give the base arrow its own worktree with its own `.arc` files.

---

## Object Layouts the Generated Code Reads

Generated code holds values by address and reads / writes them with plain `load` / `store` and reference counts in instructions
(object_memory_plan.md D-1〜D-16). Every heap value starts with a **management word**, `value::inst_ref::mgmt`:

| Bits of the management word | Meaning |
|------|---------|
| 0–47 | reference count |
| 48–61 | number of readers borrowing it |
| 62 | shared with an async task: count with atomic instructions |
| 63 | borrowed for writing |

| Value | Bytes from the block's address | Defined in |
|-------|-------------------------------|------------|
| Instance | 0 management · 8 class descriptor (`ClassPtr::addr`) · 16 flags (low 16 bits: immutable / raw layout / exception / `new_type`) and the "initialized" bits of fields 0–47 (bits 16–63) · 24 fields | `value::instance::block` |
| `list` | 0 management · 8 type descriptor · 16 kind of the array (0 any value, 1 `f64`, 2 `i64`, 3 instance addresses) · for a number array: 24 address · 32 length · 40 capacity | `coll_ref::list_block`, `list_data::Store` |
| `dict` | 0 management · 8 type descriptor · 16 `DictData`: key table (`DictTable`: entries `{hash, tag, bits}` in insertion order and an open-addressing index above 8 entries), then the values as a `ListData` | `coll_ref::dict_block`, `dict_table.rs` |
| `set` | 0 management · 8 type descriptor · 16 `SetData`, with a copy of the keys (`SetKeys`) the generated code searches | `coll_ref::set_block`, `collections.rs` |
| `bytes` | 0 management · 8 type descriptor · 16 address of the bytes · 24 length (never changes) | `sh_rc::BytesData` |
| `tuple`, `frozenset`, function, class … | 0 management · 8 type descriptor · 16 a Rust value: generated code only counts references and reads the descriptor | `sh_rc::ShBlock` |
| `str` | one pointer to a box: 0 reference count (top bit = shared) · 8 length (`u32`) · 12 capacity (`u32`) · 16 the text | `shared_text.rs` |

Fields of an instance: a class whose fields are all numbers (no trait, at most 24 fields) uses the C layout (`RawLayout`); any
other class uses slots (`SlotKind`): 8 bytes for `float` / `int` / `bool` / `str` / `list` / `dict` / an Arrow class, and 16 bytes
`{tag, body}` for a type that is not fixed (`Any`, `Union`, `tuple` …; the tags are `value::tagged_slot::tag`). What only the
interpreter needs (the class value, `mut` bits, "initialized" bits from field 48 on) sits **before** the block, at negative offsets.

⚠ The generated code gets every offset from `offset_of!` constants of these files; do not write a number in the codegen.

---

## Compilation Pipeline (`module_compiler.rs`)

### `compile(source, stmts, source_path)`

Entry point called by `lib.rs` when `--compile` is given.

`lib.rs` and `standalone.rs` share `standalone::analyze` (parse → expand metafunctions → static check) in front of it.

1. **Stub** — always runs first: calls `stub_gen::generate_stub(stmts)` and writes `{stem}.ars`.
2. **Native** — calls `compile_native(stmts)`: `llvm_codegen::generate_llvm_module_of_file(stmts, annotations, file, target)` → `clang` → the DLL's bytes
   (development hooks: `AR_DUMP_LL=<path>` writes the generated IR; `AR_REPLACE_LL=<path>` hands that file to clang
   instead — for measuring hand-edited IR, e.g. checks removed; the export table and callback count stay the generated
   IR's, object_memory_plan.md 3-1 ⅵ ①; `AR_DUMP_LL_ONLY=1` stops before clang, so with it `--target` works even for a
   machine whose parts are not installed, full_compile_plan.md 8-2)
3. **Write** — the bytes of `arc_with_native(…)` (version 5) or `arc_of_source` (source only), depending on the outcome.
4. Returns the paths of the `.arc` and the `.ars`.

`compile_to_bytes` is the variant for `--standalone`: it writes nothing, leaves the source out (version 6) and returns an error when
native code cannot be made (a module without statements becomes a version 6 `.arc` without a DLL). `compile_to_object` is the same for
`--standalone-exe`, returning an object file and its public symbols instead of an `.arc`.

### `--standalone <entry> -o <dir>` (`standalone.rs`, full_compile_plan.md 2-3)

Compiles the entry and every Arrow module it reaches into `<dir>/modules/`, keeping their relative positions (from the common
ancestor directory), and records the entry in `<dir>/modules/standalone.json`. The import rules (`src/module_path.rs`) therefore
find the same modules under the same names. It also copies the launcher next to `arrow.exe` (`arrow_launcher.exe`) as
`<dir>/<entry stem>.exe` and the auxiliary DLL as `<dir>/arrow_runtime.dll` (3-4): run `<dir>/<entry stem>.exe [args]`.
`arrow <dir>/modules/<entry>.arc` is an error: the modules hold no source (6-6).

- `standalone.json` is `{"entry": "app/run.arc", "format": 3, "runtime": "<runtime_version>"}`. `RuntimeFiles::beside_this_exe`
  refuses to build when the launcher or the DLL is missing, or when the DLL's `arrow_runtime_version` differs from this arrow's
  (`build <id>` is `build.rs`'s `ARROW_BUILD_ID`, a hash of `src/`, `Cargo.*`, features, profile — a stale DLL is caught). The launcher
  (`crates/arrow-launcher`, no VM) reads the manifest next to itself, loads the DLL from its own folder only, refuses a DLL whose
  version differs from `runtime`, passes every argument as a user argument and exits with the DLL's code.
- Files in an output folder that `--standalone` did not make (no manifest) are never overwritten, the `<stem>.exe` included.

- The modules are the files the import processing really read (`parser/imports/standalone.rs` `StandaloneScan`, carried by
  `Parser::standalone`). Each is parsed again with the entry's directory as its root (`Parser::set_root_dir`), one per thread.
- `import[cpp-*]` / `[cs-*]` / `[js-proc]` / `[rs]` anywhere in the program is an error with its position (D-1), raised before any
  relay DLL is built. `import[py]` is allowed (D-5): the program's own Python files are copied (3-5, `python_part`) — the ones the
  parser read types from in the entry directory, `python.search_paths` or a relative base (`StandaloneScan::python_files`), every
  local module they import (`PY_IMPORT_CLOSURE`, a CPython `ast` walk limited to those directories; imports inside functions too;
  not `modulefinder`, which fails on namespace packages) and the `.pyi` next to each `.py`. Python's stdlib / site-packages /
  PYTHONPATH are not copied: the program needs Python where it runs. When a file came from `python.search_paths`, an `ar_config.json`
  holding only those search paths is written where the original config was.
- Nothing is written unless everything compiles. A `modules` folder that `--standalone` did not make is never replaced.
- `Parser::compiled_entry` (the entry is a `.arc`): `import[ar]` falls back to the `.arc`, since the folder has no `.ar`, and binds
  its machine code (6-1). `NATIVE_CACHE` is keyed by the tag too, because `import[ar]` reads the source; `import m` and `import[ar] m` are one module (`module_path::module_lang`, open_bugs.md #157).
- **Template instances requested by other modules** (6-1, `src/meta_expand/shared_instances.rs`): the expander puts `m.Box[int]` at the
  end of the *requesting* `import m` statement's body, while `m.arc` is compiled from `m`'s own source. `share_instances` collects the
  trailing instances of every import body in the expanded program and gives every body of a module the same list. The build
  (`standalone.rs` `used_instances` → `check_with_instances`) appends that list to the module before checking and compiling it, and
  the start-up statements get the same function (at build time in the program image; in `prepare` when `arrow` runs the folder's
  `.arc`), so the statement lists agree (`ar_module_body` checks labels).
  - Type arguments the module cannot see are spelled from the module that declares them (`Box[__mod__.__main__.Cat]`,
    `Box[__mod__.n.Cow]`; `meta_expand/type_names.rs`, see `type-checking`). The module's source does not know those types, so
    `TypeChecker::check_module_with_instances` first checks a synthetic `import __main__` that binds nothing and whose body is the entry's
    type declarations and imports (`types_of_program`), then drops its annotations. In that check a bare name is the module's own type, so
    the entry's types are registered as module `__main__` (`module_path::with_entry_as_module`). Errors inside instance bodies are not reported there;
    the entry's check already covered them.
  - `arrow --compile` does not know the program: instances requested by other modules still run in the VM there.
- A standalone module without machine code is an error (`NativeLoadError: the module '..' has no compiled code`), never a silent VM run.
- **The program image `modules/program.image`** (6-2, D-19; `src/program_image.rs`, bytes in `src/image_codec.rs`): the whole program after
  parsing, metafunction expansion and type checking — `Prepared` (statements with the import bodies inside, `AstAnnotations`,
  `ReadonlyFns`, removed metafunctions, warnings), the `.arc` of every module (`ModuleCode`), and the parsed built-in type
  declarations. The auxiliary DLL and the one-exe programs load it instead of processing the sources (`lib.rs` `run_program`:
  `Entry::image_in` → `program_image::load` → `run_prepared`); from the `.arc` files they only take the machine code. `arrow.exe` never
  reads the image: it processes sources (`prepare` → `run_prepared`).
  - **Only what the run reads is written** (6-6; `src/program_image/runtime_tree.rs`): statement labels, the order of definitions, names,
    parameters with their default expressions, types, docstrings; bodies and conditions are replaced by placeholders, and
    `AstAnnotations::retain_nodes` keeps the types of the remaining nodes. ⚠ When run-time code starts reading another part of the trees,
    keep that part in `runtime_tree` too (the module comment lists the readers); a missing part shows up only in standalone programs.
  - No source is shipped, so an error report has the file, line, column and function name but no source lines, and `e.code_context` is
    `""` (D-22, chosen by the user). `standalone_gate.ps1` searches the shipped files for lines of the original source (`SOURCE:`) and
    drops the source lines from the reference's traceback; it passes `--no-source` to tests whose text contains `no-source`.
  - The bytes are positional, without names or a version of their own: only the same build reads them (`standalone.json`'s `runtime`).
    ⚠ `serde(skip)` on an enum **variant** shifts the variant numbers between writing and reading (serde counts the skipped ones only
    when writing), so variants that cannot occur after expansion are written like the others. A skipped *field* is fine: it comes back as its default.
  - File names (`Span::file`) and `ImportOrigin::base_dir` are stored relative to the entry's directory (`WritePaths`), so the folder can
    be moved. Hash maps are written in key order: the same program gives the same bytes.
  - A new AST type needs `#[cfg_attr(feature = "native", derive(serde::Serialize, serde::Deserialize))]`; the wasm frontend is built without it.
- `AR_VM_RUNS=1` prints `VM-RUN <expand|run> <call|resume> <file>:<line>` for every chunk the VM runs, and `FRONT-RUN <start|run>
  <parse|expand|check> <file>` whenever source is parsed, expanded or type-checked, `start` meaning before the program's first statement
  (`src/run_report.rs`); `standalone_gate.ps1` counts the programs that print either (0 allowed, `parse_ar` at `run` excepted).

### `--standalone-exe <entry> -o <dir>`: one exe with the machine code linked in (`standalone.rs` `build_exe`, `linker.rs`, `src/linked.rs`, full_compile_plan.md 6-7 / D-7 / D-23)

Compiles as `--standalone` (`compile_program`, `Form::Linked`) but each module becomes an **object file** (`compile_to_object`: `clang -c`
of the same IR with `dllexport` removed, `public_names::for_linking`), and `linker::link` runs clang once to link them with
`arrow_standalone_rt.lib` next to `arrow.exe` (the staticlib of `crates/arrow-standalone`: `arrow-core`, no VM) into
`<dir>/<entry stem>.exe`. No new prerequisite: clang already linked every module's DLL.
- A generated `main.ll` holds a table (name, address) of every public symbol, sorted by name, and a `main` that passes it to
  `arrow_linked_main_<build id>` (`linked::main_symbol`). The runtime looks symbols up there (`NativeLibWrapper::linked`,
  `NativePayload::Linked`) instead of `GetProcAddress`. The build id in the name makes the link fail with a library of another build
  (`linker::link_error` explains it). The function is in `crates/arrow-standalone/src/lib.rs`, not in `src/`: an exported function of
  `arrow-core` would also be exported by `arrow_runtime.dll`. The id reaches that crate through `links` / `DEP_ARROW_CORE_BUILD_ID`.
- The rest of `modules/` (image, `standalone.json`, Python files, empty package directories — no `.arc`) is appended as a bundle
  (below). `ModuleCode.code` in the image says where a module's code is: `Arc(path)` or `Linked(label)`.
- Modules whose names become the same symbol (`a b.ar` and `a/20b.ar`) get the labels `m` and `m:2` (`module_labels`): the globals in the machine
  code (type descriptors, closure tables, inline caches) belong to one module. A file read through two tags is one module with one label.
- ⚠ When a new dependency needs another Windows import library, the link fails with `undefined symbol`: add it to `linker::SYSTEM_LIBS`
  (`cargo rustc --release -p arrow-standalone --lib -- --print native-static-libs` lists them).
- ⚠ Do not add `-ffunction-sections` for the modules: `/OPT:ICF` would fold equal functions, and run-time tables use their addresses as keys.
- Linux (7-5): the library is `libarrow_standalone_rt.a`, and the program needs the system's glibc and `libgcc_s`. It is linked with `lib/start.o` and the
  name-only libraries of `lib/` (`TargetParts::program_link_args`, 8-5; `linker::SYSTEM_LIBS_LINUX` is only for an arrow without `lib/`). ⚠ `-Wl,--no-relax` is required
  wherever `arrow-core` is linked (`linker::LINK_OPTIONS`, the `build.rs` of `arrow`, `arrow-runtime` and `arrow-standalone`): Python's data symbols
  are fake addresses far from `__ar_py_slots` that `py_interop/dll.rs` replaces in the GOT (7-3); relaxation would replace the GOT loads.
- ⚠ A `--standalone` program named `modules` is an error off Windows (no `.exe`, so the program and its `modules/` folder would share a name).
- It replaces only an exe that carries a bundle; any other file of
  that name stays.

### `--bundle <dir> -o <file.exe>`: a `--standalone` folder as one exe (`standalone.rs` `bundle_folder`, `src/bundle.rs`, full_compile_plan.md 4-1)

Appends the folder's `modules/` contents, packed (`ARBF` header, version 2, name + bytes per file, trailer `len | ARBUNDLE`), to a copy
of `arrow_standalone.exe` next to `arrow.exe` (`crates/arrow-standalone`, `arrow-core` linked statically — no VM; 6-5). It needs neither the
sources nor clang; the `.arc` files stay DLLs. It refuses a base that already carries a bundle, and one whose build id (read from the
file, below) differs from the manifest's `runtime`.

- A name ending in `/` is an empty directory (an `__init__`-less package with no files, `import empty`; bundle version 2).

- At start (`run_bundled_exe`; `run_linked_exe` for a linked one) the exe reads only its trailer and the bundle, and `import_fs::mount`s it at
  `<exe dir>/modules`: every `import_fs` query under that directory is answered from memory, never from disk, so paths, module names
  and error file names are those of the `--standalone` folder. ⚠ Anything the run path reads from `modules/` must go through
  `import_fs` (`build_entry_modules` / `read_manifest` / `program_image::load` do).
- Python files in the bundle are imported from memory: `install_bundle_importer` (`py_interop/modules.rs`) puts a `sys.path_hooks`
  hook first that owns the mounted paths (`SourceLoader`, packages and namespace packages). No `.pyd`.
- The `.arc` native code is loaded from memory (4-3, above), and a linked program loads nothing: neither writes to `%TEMP%`
  (`standalone_gate.ps1` checks that each run's own temporary folder stays empty).

### The runtime lib without the VM (`crates/arrow-core`, full_compile_plan.md 6-3, D-20)
The same `src/` built with the feature `vm` off (`cargo check -p arrow-core`; `test_build_gate.ps1` runs it). It can only run
programs built by `arrow --standalone` / `--standalone-exe` (it reads `program.image`; there is no source path), and a
function without machine code is a `NativeLoadError` (`vm::not_runnable`).
- When runtime code needs something from `src/vm/`: put it in a module both builds have (`vm/call_mask.rs`, `type_tag.rs`,
  `depth.rs`, `compiler/decls.rs`, `compiler/diag.rs`), or put `#[cfg(feature = "vm")]` on the caller when only the VM reaches it.
  Do not give `vm/absent.rs` a function that pretends to work.
- ⚠ Do not move hot functions to another file to separate them: a move changes the codegen units and has slowed the VM by 10%
  before. Put the attribute in place.
- The build id (`runtime_version`) ignores the feature `vm`, so `arrow` accepts an exe built from either lib.
- The shipped DLL, static library and exe link this lib (6-5). `standalone_gate.ps1` refuses to run when one contains the VM (the string
  `AR_VM_DUMP`, which only the VM's compiler has).
- ⚠ Never link `arrow` and `arrow-core` into one binary (same sources, same symbols). The tests of `crates/arrow-runtime` and
  `crates/arrow-standalone` use `arrow` as a dev-dependency to build programs, and must not name the crate under test from Rust.

### The auxiliary DLL `arrow_runtime.dll` (`crates/arrow-runtime`, full_compile_plan.md 3-3)

Links `arrow-core` (no VM; 6-5) and runs an entry `.arc` built by `--standalone`: `int32_t arrow_run_entry(const char *entry, int32_t argc, const char *const *argv)`
(UTF-8; returns the exit code like `arrow.exe`: 0 / 1 / 101; once per process) and `const char *arrow_runtime_version(void)`
(`"<arrow version> layout <OBJECT_LAYOUT> build <ARROW_BUILD_ID>"`). Nothing else is exported.
- ⚠ A cdylib exports every `#[no_mangle]` function of the crates it links, so the root lib has none: `ar_event_fire` is handed to
  bridges as a pointer, and `build.rs`'s assembly calls `__ar_py_lazy_load` through `sym`. Check `dumpbin /exports` after adding one.
- File names in errors are relative to the entry's directory, whatever the working directory (`Parser::shown_root`,
  `module_path::relative_to`: `main.ar`, `sub\m.ar`, `..\lib\util.ar`). `arrow.exe` keeps the path it searched.
- User arguments follow `arrow.exe`'s `--key [value]` rule (`take_user_param`); `--compile` etc. are user arguments here.

### File names in errors (`llvm_codegen/src_names.rs`)

A `.arc` shows the `.ar` name of the place it was loaded from, as `arrow x.ar` would. Generated code writes `<compiled:stem>` in
`ArRaiseSite` (for code placed by another module's metafunction, the path relative to this module) and exports the addresses of these
constants as `ar_src_names` (`{ i64 n, [n x { ptr, i64 }] }`). Opening the DLL maps each address to the shown name
(`native_api::register_site_file`); the exceptions look it up (`site_file`). A `.arc` without the table keeps `<compiled:stem>`.

### `load_tlc(path)`

Called by the parser/importer when a `.arc` file is found.

1. Reads the file and parses it with `arc_format::parse` (refusals above).
2. Returns `LoadedArc { name, source, native }`; the import loader puts the DLL into `NATIVE_CACHE` — the source is then parsed and type-checked normally. ⚠ `native` is `None` when `--check-assume` / `AR_CHECK_ASSUME=1` is on:
   the DLL was compiled without the checks, so every module runs in the VM.

### Thread-local cache

```rust
thread_local! {
    static NATIVE_CACHE: RefCell<HashMap<(String, String), ModuleNative>>; // (import tag, module) -> the DLL and the file name to show in errors
}
```

The key is the import tag (`ar-auto` / `ar` / `arc` / `rs`) and the module's **program-wide unique name** (`pkg.util`, from the parser), not the name written in the `.arc` (its file stem):
two `util.arc` files used to swap their machine code (known_bugs.md #117).

`take_native_bytes(lang, module_name)` — consumed when the module body is about to run.
`cache_native(lang, module_name, native)` — used by the import loader and by `rs_loader` (`import[rs]`).

### Binding the DLL to the module (`src/interpreter/exec/native_module.rs`, full_compile_plan.md 2-2)

The DLL is opened **before** the module body runs and pushed on `Interpreter::native_defs`; each top-level `fn` / `class` statement binds
its own entry when it is defined (`native_fn_cell` → `FnValue::native`, `bind_native_methods`). `call_value_evaled` (VM) and
`ar_call_fn` (generated code) dispatch through `FnValue::native`. So a decorated name keeps the decorator's value, and top-level
statements of the body already call machine code.
An **entry** `.arc` (`arrow x.arc`) uses the same mechanism (`begin_entry_native`). A top-level `gen` or `gen` method gets its entry in
`GeneratorFnValue::closure` ("Generator Functions" below), for entries and imported modules alike.
`push_native_defs` also reads the table `ar_globals` of the DLL and attaches the storage of the module's variables to its globals
(next section), before the first top-level statement binds one.
A failing native call adds the caller's frame at the call position (`native_call_failed`), as `vm_call_failed` does for VM functions.

### Running the module body (`src/interpreter/exec/native_body.rs`, full_compile_plan.md 5-3 / D-10)

`Interpreter::run_module_stmts(body, step)` runs the top-level statements of an entry or an imported module. When the DLL exports
`ar_module_body(ptr run) -> i32`, that function drives the loop: for each statement it calls `module_stmt(run, index, label, len, entries, n)`
(`callbacks/module_init.rs` → `ModuleRun::step`), which runs `step` on the statement. See "Module initialisation" below for the generated side.

- `entries` are the machine-code entries of the parts of the statement (`src/toplevel_code.rs`, `ToplevelCode`):
  - `Definition`: the expressions a definition evaluates (values of `const` / `static mut` / field defaults, enum values, decorators). They
    are kept in `Interpreter::definition_entries` while the statement runs, and `eval_definition_expr` calls the entry of the expression it
    is asked for (`native_definition_value`); without an entry the VM evaluates it. Building the class / function value and imports are
    still done by the interpreter.
  - `Declaration` (`let` / `mut` / `const` / tuple; 5-4, D-11): one entry that returns the value of the right-hand side.
    `Interpreter::declare_toplevel` (`exec/vars.rs`) binds it with the VM's own `vm_declare_global` / `exec_let_tuple_evaled`.
  - `Statement` (anything else; 5-4): one entry that runs the whole statement.
- A null entry (a part that is not eligible) and a program under the debugger use `step`, i.e. the VM.
- ⚠ The index, the label (`toplevel_code::stmt_label`) and the number of parts must match the parsed body, otherwise the import fails
  with `NativeError: the compiled code does not match the module`. An entry that the definition did not use is an error too: when a definition
  evaluates a new kind of expression, add it to `toplevel_code`. Statements after the last compiled one (template instances the importer
  adds) are run by the loop in `run_module_stmts`.
- ⚠ Importers may also add instances of template **methods** to the module's classes (open_bugs.md #36), so in a plain `.arc` nothing may depend on
  their number or position: `nested_defs` numbers the functions inside them last, `default_fns` counts their defaults separately, the top-level
  functions made for them (`nested_templates::is_instance_helper`) are not counted as statements (`run_helpers` runs them), and two kinds stay in
  the VM: functions that name an instance with a class of some module as type argument, and instances that contain nested functions.
  `--standalone` / `--standalone-exe` know the whole program (`module_path::in_program_module`) and compile them all.
- ⚠ A label must not depend on the entry file: module names do (they are relative to the entry's directory), so import labels leave them out.
- The reason of a stop is kept in `ModuleRun::stopped`, not in the thread's error state, and the init function does not count as a native
  call (`enter_native_call`), so each top-level call still cleans the arena when it ends.
- A DLL without `ar_module_body` (an `.arc` from before 5-3, an `import[rs]` relay) uses the plain loop.

---

## Eligibility Rules (`llvm_codegen/mod.rs` — `eligible_fn` / `stmt_eligible` / `expr_eligible`)

The eligibility check recurses into nested `if`, `while`, `for`, `match`, and `block` bodies. Control-flow expressions (`Expr::IfExpr`, `Expr::ForExpr`, etc.) are eligible and generate correct LLVM IR including `block_return` and `loop_yield` semantics.

**Every function gets an outcome** (full_compile_plan.md 5-1): the checks return `Elig = Result<(), String>` (the reason), and
`generate_llvm_module_of_file` fills a `Vec<FnStatus>` (`Native` / `Interpreted(reason)` / `Template`) for every top-level `fn` / `gen`
and every method with a body in a class or trait (abstract methods are not counted). `module_compiler::compile_native` prints each
`Interpreted` one (``NativeLib: `f` stays interpreted: <reason>``), turns `Native` into `Interpreted` when clang fails, and with
`AR_NATIVE_REPORT=<file>` appends one line per function (`file \t name \t native|interpreted|template \t reason`). The values inside definitions (5-3) are reported the same way, one line per
expression under the definition's name (`FnOutcome::DefNative` / `DefInterpreted` → `definition-native` / `definition-interpreted`), and so are the functions defined inside native code
(5-5; `outer.<locals>.inner`; `NestedNative` / `NestedInterpreted` → `nested-native` / `nested-interpreted`) and so
are the other top-level statements (5-4; `let x`, `statement at line 12`; `TopNative` / `TopInterpreted` → `toplevel-native` / `toplevel-interpreted`).
`scripts/native_coverage.ps1` compiles every `.ar` of `gate/` in a temp copy and prints the count and the reasons by kind.
⚠ In a reason, the parts that vary (names, types) go in `'..'` and syntax goes in backticks: the script groups reasons by masking `'..'`.
The statement and expression checks name every variant (no `_ =>` arm), so a new variant must be given a reason.

### Function-level — entire function skipped

| Case | Reason |
|------|--------|
| A template itself (`template_params` non-empty) | No concrete types. Its instantiations are separate declarations (`Box[int]`) and are compiled |
| A method body written in a trait | Reported as a template too: every class of the module that takes the body gets its own compiled copy |
| Abstract function (`is_abstract = true`) | No body to compile |
| A form listed in `llvm_codegen/vm_only.rs` (`VmReason`) | An FFI-checked type that cannot be embedded. `VmOnly::check` returns the reason (printed like every other reason) |

Two kinds of functions are compiled but **not called directly** by generated code (`module_fns`): generators (the call makes a generator value)
and functions named like a builtin (before the definition the name means the builtin, so it is looked up at each call).
Only fields that `__init__` always assigns are read ahead or passed flat (`initialized_fields`).

### Ineligible statements — any occurrence in the body skips the whole function

| Statement | Notes |
|-----------|-------|
| `import` | Allowed only at the top level of a module. Functions of imported Arrow modules are called directly ("Calls between modules" below), never inlined |
| A nested `fn` / `gen` in one of these forms | `static` or decorated; written inside a `finally`. (A template's instances are ordinary nested functions, open_bugs.md #36.) (Names used for more than one variable are told apart first, "Rewriting before generation" below.) Every other nested definition is compiled ("Nested functions" below) |
| Nested `class` / `trait` definition | Type-system structure, not native-compilable |
| `try` / `finally` nested more than 4 deep inside `finally` bodies | Same limit as the VM (`MAX_FINALLY_NEST`): every escape copies the `finally` bodies it crosses |
| `async` assignment (`target <- async->T: body`) | Compiled when its body is ("Async tasks" below). A body that is not eligible keeps the whole outer function (or top-level statement) in the VM |
| `x = ..` / `x += ..` / `freeze x` whose target is neither a local nor a `mut` variable of the module | The check walks the body in order: a target must be a parameter, declared earlier (`let` / `mut` / `const` / `for` target; `EligScope`), or a `mut` of the module (`ModuleGlobals::is_mut`, see "Module variables"). known_bugs.md #23: before that check the global write was silently dropped, and `+=` made clang fail for the whole module; until full_compile_plan.md 5-2 such functions stayed in the VM. `freeze` of a local is lowered like `let x = x` (`ar_bind_value` with `CopyFreeze`, so `__freeze__` runs; known_bugs.md #24 — it used to emit nothing) |

### Ineligible expressions — any occurrence in the body skips the whole function

| Expression | Notes |
|------------|-------|
| `yield` as an expression | N/A in compiled context |
| `await` expression | Async semantics require the interpreter |
| `dbg::x` | Debugger only |

### Compiles but with reduced optimizations

These cases are **not** ineligible — the function compiles — but specific optimizations do not apply:

| Situation | What is lost |
|-----------|-------------|
| Parameter annotated with a trait type (not a concrete class) | Treated as opaque `Handle`; no fast field reads, no `_fast` variant; method calls are guarded direct calls when the module has at most 4 implementing classes. A call whose argument's class is known statically uses a variant specialized to that class (`@f$as.C`, below) and loses nothing |
| Class-instance parameter whose fields are written in the body | Pre-read optimization and `_fast` variant are suppressed for that parameter (purity check `body_writes_param` fails) |
| `gen` function | Treated like a function with cells: no values held by address, no `_fast` / `_blk` / typed variant, because other code may change shared values while it is suspended |

---

## LLVM IR Code Generator (`llvm_codegen/`)

### Internal Type System

```rust
enum Ty { Int, Float, Bool, Handle }
```

- `Int` → LLVM `i64`, `Float` → `double`, `Bool` → `i1` (stored as the handle constants 1 / 2)
- `Handle` → `i64`, an index into the arena of `Value`s (`VALUE_ARENA`)

`Ty` is the type of an expression's **register**. A value whose static type decides its layout is normally not in the arena at all:
the generated code holds its **address** in a slot of the function (`%_osN` and the others described below: instances, `str`, lists,
dicts, sets, `bytes`, 16-byte tagged values, functions) and counts references itself. A handle is made only where the VM or a
callback needs one, or where the static type does not decide the layout.

### Module Header

Every generated `.ll` file begins with:

```llvm
%ArCallbacks = type { ptr, ptr, ..., ptr }   ; the interpreter table (arc_format::CALLBACK_TABLE_LEN fields)

@CB = internal global ptr null

%ArRuntime = type { ptr, ..., ptr }          ; the runtime table (arc_format::RUNTIME_TABLE_LEN fields, version 5)

@RT = internal global ptr null

define void @ar_init(ptr %cb) { store ptr %cb, ptr @CB; ret void }
define void @ar_init_runtime(ptr %rt) { store ptr %rt, ptr @RT; <copy the data entries to globals>; ret void }

define internal i64 @_tl_idiv(i64 %a, i64 %b) { ... }   ; Python floor-div
define internal i64 @_tl_imod(i64 %a, i64 %b) { ... }   ; Python modulo

declare double @llvm.pow.f64(double, double)
declare double @llvm.floor.f64(double)
```

`ar_init` / `ar_init_runtime` are called by the interpreter at module load time to inject the `ArCallbacks` / `ArRuntime`
pointers (`exec/modules.rs` `init_native_lib`; a DLL without them is an error).

**Class descriptors** (object_memory_plan.md D-19 / 3-19 ⅲ, `llvm_codegen/class_descs.rs`): for every module class whose
layout is static (raw layout or slot list, `value::static_class_desc`), the DLL holds a constant with the layout of the
runtime `ClassDesc` (`{ ptr name, i64 len, i64 flags, i64 inst_flags, i64 words, i64 slots, i64 ext, ptr slots }`, align 64;
slot list `[n x { i32 word, i8 kind, i8 elem }]`) and exports `@ar_class_descs = { i64 n, [n x ptr] }`. The loader reads it
before running the module body (`dll_class_descs`, which also pins the DLL: descriptors are never freed), and the body's
`class` definition takes the DLL descriptor as the class's identity when it agrees with the runtime class
(`ClassDesc::agrees_with`; each descriptor serves one definition — `module_desc_for`). Otherwise the class gets a new
descriptor as before. A module without such classes has no symbol.

**Construction from the descriptor** (3-19 ⅳ, `expr/calls.rs` `emit_alloc_instance`): a construct site of a class with a DLL
descriptor and no field defaults first calls `ALLOC_INSTANCE_DESC(desc, checked, mut_bits)`
(`construct::ar_alloc_instance_desc`). It builds the instance from the descriptor alone (`InstanceData::new_from_desc`: empty
prefix class, the class is found through the thread's table) when the site's check cell already holds that descriptor, no error
is pending and the descriptor has `DESC_LAYOUT | DESC_NO_DEFAULTS`; otherwise it returns null and the site calls
`alloc_instance` as before (which verifies the site and fills the cell). `mut_bits` is the `mut` fields' bits in the synthesized
`__init__` order. ⚠ Both calls stay ordinary calls for the remembered child blocks (`CallKind::Other`): the inline store of the
fresh value (`b.v = V(..)`) relies on them to drop `%_apN`.

**`except E` by descriptor** (3-20 ⅳ/ⅴ, D-22/D-23): a class descriptor lists its ancestors (`ancestors` / `n_ancestors`; an
entry is a descriptor address, or `(index << 1) | 1` into `value::builtin_desc_names()` for `object` / `Error` / built-in
exceptions / built-in protocols — changing that order bumps `OBJECT_LAYOUT`). The DLL also emits descriptors for the module's
traits / protocols (`class_descs::DllDesc::Trait`, numbered before the classes). `gen_try_except` fixes `E` at compile time
(`GenCtx::except_entry`: a module class / trait with a DLL descriptor → `ptrtoint (ptr @_cdN to i64)`; a built-in name the
module does not bind (`toplevel_names`) → its index) and calls `handled_is(entry)` → 1 / 0, or 2 when it cannot
decide (not an Arrow instance, or the DLL descriptor was not adopted — `value::is_claimed`); 2 and names it cannot fix
(qualified, imported, classes without a DLL descriptor) go to `EXC_MATCH` (by name, the VM's `vm_exc_matches`, which
itself resolves the name to a descriptor and uses `ClassPtr::is_or_descends`). Exception classes (3-20 ⅵ) get a descriptor too
when their bases are the built-in `Error` plus field-less module traits (`value::static_exception_desc`: the slots are
`value::ERROR_TRAIT_FIELDS` — the one list the interpreter's `trait_field_order["Error"]` is built from — then the own fields).
That descriptor only identifies the class (`DllDesc::Class { constructible: false }`, never returned by
`GenCtx::class_desc_global`): compiled code does not build exception instances from it. A class that also implements a trait
with fields gets no descriptor and keeps the name path.

### Callback tables — entries

The generated code indexes the two tables by position (`getelementptr`). The list of entries is
`llvm_codegen/cb_entries.rs` (`table_entries!`: `CB_* = field`, one list per table): each position is checked against the struct
field of the same name at compile time (`offset_of!`), so the list and `ArCallbacks` / `ArRuntime` (`native_api/mod.rs`, where
every entry is documented) cannot drift apart. `cb_sig` (IR signature) and `cb_fail` (how a failure is returned) end in
`unreachable!`, `cb_census.rs` must list every entry (unit test). Refer to an entry **by name**, not by number.

⚠ Before 4-3 ⅱ the numbers were written by hand and unused entries stayed in the tables for old `.arc` files. Now the tables
hold only what the generated code calls. Adding in the middle, reordering or removing an entry changes the numbers: bump
`arc_format::OBJECT_LAYOUT` (`arc_format::parse` compares it before the table lengths and refuses the file). Appending at the
end needs only `CALLBACK_TABLE_LEN` / `RUNTIME_TABLE_LEN`.

**Failure convention** (4-3 ⅰ, `native_api/callbacks/status.rs`): a callback that can fail says so in its return value — unit and
0 / 1 results: `i32` -1; handles and lengths: -2; iterators: 0; raw numbers and pointers: a marker (-2 / -1.0 / null) that the
generated code confirms with `exc_pending`. `GenCtx::check_cb_error` leaves the function (or jumps to the `except`) right after
such a call, so nothing runs while an error is pending.

**The relay table** (`ArRelay`, `native_api/callbacks/relay.rs`): the relay DLLs of `import[cpp-dll]` / `import[cpp-lib]` / `import[rs]`
do not use these tables. One macro list (`relay_table!`) makes the struct, the static `RELAY` and the declaration written into
the generated Rust source (`relay_source()`), which exports `ar_init_relay`. `relay_entry(symbol)` writes the exported
`{symbol}(args, n, out) -> i32 status` around the generated `{symbol}_value`. A relay DLL is built from the source this arrow
wrote (the cpp-lib cache is keyed by a hash of that source), so the relay table has no version.

What the entries below do (the history of each is on the struct):

`zero_div(kind)` raises the `ZeroDivisionError` of a native division (`emit_zero_guard`, known_bugs.md #43; the message table is `interpreter::ops::ZERO_DIV_MESSAGES`); the generated code returns right after it. `expect_num`, `subscript_num`, `iter_begin_num` move numbers out of boxes (below); `cond_binop`, `is_type_ic` answer comparisons, `in`, `===` and `x is T` as 0 / 1 without boxing a bool (`gen_cond` for conditions, `bool_result_is_sound` for values — a class's `__eq__` may return a non-bool although the type checker infers `bool`). The next entries (speed_plan.md 2-13) call builtins **by number** (`FastBuiltin` in `src/interpreter/eval/builtin_fast.rs`; the numbers are baked into `.arc`, so append only): `call_fast_builtin(id, argv, n)`, `num_of(h, id)` (raw `int`/`float`/`ord`), `str_of_float`. The codegen (`gen_conversion` / `emit_plain_builtin_call` in `expr/builtins.rs`) emits them only for `plain_builtin` names; a conversion between native numbers is a single instruction (`llvm.fptosi.sat`). The next entries (2-14) read a module global through a per-site cell holding its slot number (`get_global_ic`; `get_global_num` unboxed when the static type of a top-level `let`/`mut`/`const` is a number). A top-level `const` number/bool declared **before** the reading function is a literal: the type checker writes it on the `Expr::Ident` node (`ast::ConstCell`, shared with the VM). The next entries (2-4) call methods of builtin values by number (`FastMethod` in `src/interpreter/classes/fast_methods.rs`, append only): `call_method_fast`, and `list_push` / `list_push_num` for `xs.append(v)` which push nothing. The codegen (`emit_fast_method`) uses them when `value_ty` says the receiver is a builtin value. `str_concat(first, parts, n)` (2-2, `gen_concat` in `expr/ops.rs`) builds a whole chain of string concatenations / an f-string / `s += ..` in one call: literals go by pointer + length and numbers unformatted. `fn_typed_ptr(fn_h, shape)` (2-12, `gen_fn_value_call` in `expr/calls.rs`) returns the address of the typed variant of a function value when its signature matches `shape` (2 bits each from the low end: return type, parameters; 1 = int, 2 = float), else 0 and the generated code falls back to `call_fn` (for a `let` function parameter the address is taken at the first call and kept in an entry slot per shape, `fn_typed_ptr`, 3-21 ⅱ; numbers read ahead into `preread_fields` count as numeric arguments, `preread_num_ty`); `typed_error(err)` records the exception of such a call. A module's own function values carry their compiled entry (`FnValue::native`). Keyword arguments and omitted constant defaults of a callee known at compile time become plain positional arguments (`llvm_codegen/call_args.rs`); other defaults (globals, calls, lists) are bound at the call as before. `subscript_lit_num`, `subscript_key` and `contains_key` (2-15) take an unboxed key — a raw int, or the pointer and length of a literal string — so `d["name"]`, `xs[i]` and `"name" in d` build no key value (`raw_key` in `num.rs`); they and `subscript` / `subscript_num` / `cond_binop` share `ops/item_fast.rs` with the VM. Calls on a receiver typed as a trait of this module, and binary operators whose left operand is a class of this module, are guarded direct calls (2-16, `expr/dispatch.rs`: up to 4 implementing classes, `CB_METHOD_GUARD` each, then the old callback). `enum_member_ic` remembers an enum member per site (per thread, tagged with `Interpreter::uid`) and `eq_enum_member` compares a value with one without pushing it. `num_field_read_ptr` (2-5) returns the address of the number inside a boxed field slot; generated code remembers it per (local variable, field, read/write) and drops it after any other call or a store to the variable (`slot_field_ptr` / `finish_block_cache` in `context.rs`). `construct_args` (2-6, `emit_construct_args`) constructs like `construct_ic` but takes numbers unboxed (`ArArg { kind, a }`) and, for a class with a synthesized `__init__`, stores straight into the new instance without an argument list (`Interpreter::construct_direct`, shared plan `AutoInitPlan`); `assign_attr_fresh` is `assign_attr_ic` for a value in a fresh slot: the value is taken out of its slot, so an unshared one is stored without a copy. `set_item` (2-7) is `obj[key] = v` (key as in `subscript_key`; value kind 0 handle / 1 int / 2 float bits / 3 fresh slot; slow path = the VM's `set_item_fast` → `eval_setitem`). `elem_num_ptr` returns the address of a number inside a list / dict element (null unless the element is a number of that kind): `xs[i] = <num>` and `xs[i] op= <num>` write through it when the static element type is that number and, for a compound assignment, evaluating the container and the key has no effect (`pure_container` / `effect_free_value`; otherwise they are evaluated twice like the VM). `unpack` (2-20) unpacks a tuple into an array by a spec string (`let` / `mut` / `for` variables, numbers unboxed, `_`, the rest) with the VM's checks; its `S` mode only checks that a `for` variable does not receive a Python object (known_bugs.md #60). `iter_begin_items` lays out a dict's keys and values alternately for `for k, v in d.items()`; `enumerate(<list / str / dict>)` is a counter next to the ordinary loop (`gen_unpacking_for` in `stmt.rs`). A loop's per-round prologue goes through `gen_loop_body`'s `head` so that its pushes are rewound with the body. `subscript_slice` / `set_slice` (2-21) read and assign `obj[b:e:s]` with 2-bit bound kinds (omitted / raw int / handle), sharing `slice_fast` (`ops/item_fast.rs`) with the VM's `Op::SubscriptSlice`. `make_seq` (2-26) builds list / tuple / set literals from `ArArg`s (numbers unboxed; an all-number literal is a constant in the DLL); a list or tuple of plain values needs no binding callback (`plain_seqs`). `raise_value` raises an exception **value** through the VM's `vm_raise` (known_bugs.md #62; the old `raise_exc` passed only a class name and a message string). The next entries (speed_plan.md 2-23) implement `try`: `catch_exception` turns the pending error into the exception value and starts handling it (`vm_begin_handling`, the VM's landing pad), `exc_match(h, type, alias)` is the VM's `ExcMatch` plus the `as e` binding check for Python objects, and `end_handling` leaves the handling (the VM's `PopTry` on a handling entry, known_bugs.md #63).

⚠ `to_int` / `to_float` accept numbers only (`float` truncates, `bool` is 0 / 1); a non-number (`None`, `str`, `list`, `Ptr` …) sets a TypeError and returns 0 (7-12 — it used to return 0 silently).

### Generated Function Variants

For each eligible function `f`, the codegen emits the entries the exe calls (`@f_tl`, and `@f_tlb` / `@f_tlv` / `@f_typed` when
they apply) and the internal variants that compiled code calls directly. When `@f_pre` / `@f_own` / `@f_str` / `@f_tup` holds the
body, `@f_impl` is a wrapper around it.

#### `@f_impl` (internal)

The actual implementation. `int` / `float` parameters arrive as raw `i64` / `double`; every other parameter as a handle, with the
object's address added in the `_pre` variant when the caller has it. The result is always the pair `{ i64 status, T value }`
(`status_ret.rs`, object_memory_plan.md 4-1 ⅰ): status 1 means an exception left the function and the value is meaningless.

```llvm
define internal { i64, i64 } @f_impl(i64 %_h0, double %_h1, ...) {
entry:
  ; alloca declarations
  ; body
}
```

How a value crosses a call inside the module (the caller picks the variant from the static types):

| Variant | What crosses by address | Where |
|---------|------------------------|-------|
| `@f_pre` | the receiver's and the arguments' blocks (`%_bps`, `%_bpaN`, `%_bpbN`), next to the handles | "Remembered Block Addresses" |
| `@f_own` | the returned instance: `{ i64, { ptr, i64 } }` (address, or null and a handle) | `owned_returns.rs` |
| `@f_str` / `@f_tup` | the returned `str` / tuple of numbers, written into the caller's slot | `str_returns.rs` / `tup_returns.rs` |
| `@f_blk` | the receiver only; the body is loads and stores | below |
| `@f_fast` | nothing: the fields of `let` parameters arrive as numbers | below |
| `@f$as.C_…` | the same variants for a trait / protocol / Union parameter whose class the caller knows | below |

#### `@f_tl` (public — called by the interpreter)

Wrapper with the uniform calling convention the exe expects (`native_api::call_tl_entry`):

```llvm
define [dllexport] i32 @f_tl(ptr %args, i32 %_n, ptr %out) {
  ; GEP each arg slot from %args
  ; %_raw_p = call { i64, T } @f_impl(...)   ; {status, value}
  ; for float return: box via CB_MAKE_FLOAT
  ; store i64 %_res, ptr %out
  ; ret i32 status                            ; 0 = ok, 1 = exception (value in %out is meaningless)
}
```

The status ABI (object_memory_plan.md 4-1 ⅱ, `ENTRY_TAIL` in `function.rs`) covers `_tl` / `_tlb` / `_tlv` (those take
`ptr %bps, ptr %out`), and since 4-3 ⅱ the relay DLLs of cpp / rs imports too, so the exe has one way to call an entry
(`native_api::call_tl_entry`, `TlEntry` / `TlBlockEntry`). A status of 1 with no pending error is a `NativeError`.

#### `@f_fast` (internal — emitted when class params are present)

Receives class instance fields as raw scalars instead of arena handles. The hot path then reads no field at all; the function is pure arithmetic and LLVM can inline and hoist it freely.

A `_fast` variant is only emitted if:
- At least one parameter is a class instance with typed (`int`/`float`) fields
- That parameter is never written in the function body (purity analysis via `body_writes_param`)

#### `@f_blk` (internal — block-pointer variant of a raw-layout / slot class's method, copy_alloc_speed_plan.md 7-14)

All of it lives in `llvm_codegen/blk.rs` (candidates `blk_sig_of`, body `emit_fn_blk`, `self.f` / `self.c.f` access and
inner calls, call sites `emit_blk_method_call`; split out of mod.rs / context.rs / function.rs / expr/methods.rs on 2026-12-06).

`mut self` arrives as the instance's block address (`ptr %_bp_self`) and its fields are read/written with plain
`load` / `store` (no init/immutable checks); `let self` and `let` class params of raw-layout classes arrive flattened
like `_fast` (a snapshot at the call); `let int/float` params raw. Candidates: `blk_sig_of` (methods of this module's
raw-layout, all-public classes; no defaults; ret `None`/`int`/`float`). The variant is dropped (and the symbol evicted
from `blk_ok`, which `generate_llvm_module` re-generates around) if the body needs any callback (`blk_failed` via
`call_cb`), calls anything but `@llvm.*` (`calls_only_intrinsics`), or uses `self` / a flattened param as a value.

Call sites (`emit_blk_method_call`): receiver and class args must be locals or `local.attr`; numeric args must be
`numeric_leaf`. The code fetches each block (remembered `%_ip_x` / `%_apN`), then checks: non-null; all init bits set;
for `mut self` the IMMUTABLE bit clear (init / IMMUTABLE are read from the flags word, `block::FLAGS_OFFSET`); for a guarded
receiver the block's class word (`block::CLASS_OFFSET`, the `ClassPtr` address) equals the guard cell (the desc
match alone cannot tell the main program's `V` from a module's `V` with the same fields); if a flattened non-receiver
arg is a `mut` value, no `__copy__` class exists (`CB_COPY_HOOKS`). Pass → `call @X_blk`; fail → the normal path
(`gen_method_call_expr`), which first fills the IC cells of null nested blocks and the empty guard cell so later
calls pass. `scripts/native_ir_abi_check.py` checks `_blk` calls too.

**Slot classes and calls inside `_blk` bodies (object_memory_plan.md 3-1 ⅵ ④).** Methods of all-public static-slot
classes (`slot_classes`) are candidates too: `mut self` → `BlkOp::Ptr`, `let self` → `BlkOp::Ref` (block address,
read-only: `blk_self_mut` is false and `self.f = v` drops the variant). In a `_blk` body, `self.c` where `c` is an
`Inst` slot reads the child block address straight from the slot (`emit_blk_child_ptr`; `self.c.f` reads/writes via
`emit_blk_child_read` / `emit_blk_child_write`), and a method call on `self` / `self.c` calls the callee's `_blk`
(`emit_blk_inner_call`: `Ptr`/`Ref` from `self` or a child, `Flat` from a block or a flattened param's pre-reads, numbers
evaluated first). Each child the body walks is a `BlkChildReq` (attr, class, writes); a call on `self` adds the
callee's requirements, a call on `self.c` requires a callee with none (depth 1). Requirements are found while
generating (`blk_reqs_found`) and fed back through the `generate_llvm_module` fixpoint (`blk_reqs`, grows only). A call
site whose callee has requirements needs a local receiver and, after the receiver checks, loads each child from the
receiver's slot and checks: class word = a per-site cell (non-zero), all child init bits, and IMMUTABLE clear if
`writes`. The slow path fills an empty cell (`CB_GET_ATTR_IC` for the child, then `CB_INST_BLOCK` with the child's
table). `calls_only_intrinsics` accepts `@*_blk` callees. Gate: `gate/ffi/blk_slot_class.ar`.

**Bodies that may raise (3-1 ⅵ ④ ②).** A `_blk` body may call the callbacks that only record an error
(`blk_allowed_cb`: `CB_INT_OVERFLOW`, `CB_ZERO_DIV`, `CB_PUSH_FRAME`; `call_cb` does not set `blk_failed` for them) and the pure helpers
`BLK_PURE_HELPERS` (`@_tl_idiv` …); `calls_only_intrinsics` follows the registers loaded from the two tables to allow exactly
those. After the error the body returns status 1 at once (`emit_exception_return`). The variant goes into
`fn_fails` / `fn_overflows` under `blk_fail_key(sym)` (`X#blk`; `emit_fn_blk` counts its own sites and restores the
counters), and every `_blk` call (outer fast path and inner calls) is followed by `check_exc_after_call(blk_fail_key(..), status)`:
status ≠ 0 → leave. The `_blk` call still keeps the remembered blocks (`cb_field_of_call`): after an error the
code leaves (or jumps to `except`) before using them. Gate: `gate/ffi/blk_overflow.ar`.

#### `@f$as.C_impl` (internal — trait / protocol parameters specialized to a class, object_memory_plan.md 3-4 ⅰ)

All of it lives in `llvm_codegen/spec.rs` (`plan`, `SpecPlan`). For a free function (not `gen` / lifted / `$len` / one with
lifted nested fns, no defaults or variadics) whose `let` params are annotated with a trait / protocol declared once at the
top level of the module (no type params), every in-module call `f(..)` (positional args only) whose args at those positions
have a static type that is a class of this module (declared once, no type params) gets a variant `{sym}$as.{C}`
(`$as.C1.C2` for two params): an `EligibleFn` with the same body (the AST is shared) and the params' annotations rewritten
to the class, so every concrete-class path applies (`param_classes` unguarded reads, `_fast`, direct method calls). The
call table is keyed by (caller symbol, address of the call's `func` expr); inside a variant the caller's base symbol is
used (`GenCtx::spec_callee`, `spec::base_symbol`). Variants are not exported and have no `_tl` (the VM calls the original,
which stays compiled as before); at most 16 per function in call-site order (D-10), later combinations call the original.
`callee_fn_name` strips `$as.…`. `scripts/native_ir_abi_check.py` accepts `$` / `.` in symbols. Gate: `gate/ffi/native_spec.ar`.

Block addresses (3-4 ⅱ): a class whose bases are only traits that declare no instance fields (`field_less_traits`) has the
same runtime slot order as a class without bases (`build_field_index` puts trait fields first), so `static_slot_layout(..,
field_less_bases, ..)` gives it a slot layout (raw layouts stay base-less only) and its methods get `_blk`. A `let` param used
only as a `_blk` receiver is an address param (`addr_param_class` falls through to `param_paths_readable` when
`param_field_uses` is `None`), so `f$as.C_pre(.., ptr %_bpaN)` calls `C__m_blk`. The caller's local scan (`Scan::args`
keeps the call's `func` address) resolves the variant via `GenCtx::spec_callee_at`, so `let` locals are passed by address.

Type tests (3-4 ⅲ): where a param's class is static (`param_classes`, so variants and class-annotated params), `x is T`
(`Expr::IsType`) and `match (x):`'s `is T:` arms (`MatchSubject.class`) fold to constants when `T` is a class or trait of this
module declared once without type params (`DispatchTables::static_is_type`: same class name, or a trait in the class's bases).
Protocols and local names are tested at run time (`is_type_of_class`).

`mut` params and passing on (3-4 ⅳ ①②): a `mut` param is specialized when no body (nested fns / `gen` / `async` included)
rebinds its name (`spec::rebinds`). Each variant's body is walked again: a call that passes a specialized param on (`g(s)`) is
mapped under the **variant's** symbol to `g$as.C`; `spec_callee_at` looks up `(lift_fn, addr)` first, then the base symbol.
Methods (3-4 ⅳ ③): a method of a once-declared class (has `self`, not a dunder) is specialized too (`C__m$as.X`, keeps
`class_name`). The receiver's class comes from `self`, a variant's specialized param, or the static type. Method calls are keyed
by the call's `args` address; codegen resolves the symbol with `GenCtx::method_callee(class, method, args)` on the direct-call
paths (`gen_method_call_expr`, `gen_call`, `gen_addr_method_call`, the `_blk` paths). The `$len` path and `owned_locals`'
receiver-argument scan still use the original method (args are not passed by address; the variant's entry takes the block).
Unions (3-4 ⅴ): a `Union[..]` / `A | B` param (`spec::union_members`) is specialized to the member an argument statically is
(`int` / `float` — numeric literals included — or a module class): `f$as.int` takes a raw `i64`. `Callee::accepts` says per
position what may specialize it. `gen_call`, the addr-param path and `str_ret_call` (`@f_str`) also resolve variants. `x is T`
also folds for `int` / `float` params (`GenCtx::param_scalars`, filled by `set_param_types`).

#### `@f_typed` (public — 統一 typed ABI、zero-TLS)

```llvm
define [dllexport] i32 @f_typed(ptr %_args, ptr %_ret, ptr %_err) {
  ; %_args: u64 スロット列（int は i64、float は f64 ビットパターンを同スロットに格納）
  ; %_ret:  戻り値スロット（生値を書き込む）
  ; %_err:  ErrSlot（raise 時に例外情報を書き込む）
  ; 戻り値: 0 = 正常、1 = raise 発生
}
```

**ErrSlot レイアウト**（`native_api/mod.rs` の `#[repr(C)] ErrSlot` と一致必須）:

| offset | field | contents |
|--------|-------|----------|
| +0  | `type_ptr: ptr` | 例外クラス名（DLL 内静的文字列） |
| +8  | `type_len: i64` | |
| +16 | `msg_ptr: ptr`  | メッセージ（DLL 内静的文字列） |
| +24 | `msg_len: i64`  | |
| +32 | `n_sites: i64`  | 書いた箇所の数（0 = 箇所なし・cpp の中継は +31 までしか書かないので、呼ぶ側が 0 にしておく） |
| +40 | `raised: i64`   | 1 = 箇所 0 が `raise` 文（例外に位置のフィールドを書く）・0 = 演算のエラー |
| +48 | `sites: [ERR_SLOT_SITES=16 x ptr]` | `ArRaiseSite` の定数 `@_fsN`。0 が送出・エラーの箇所、続きが typed の呼び出しの位置（4-2 ⅱ） |

⚠ `OBJECT_LAYOUT` 10（object_memory_plan.md 4-2 ⅱ）で +32〜 を足した。呼ぶ側の生成コードは関数の入口で
`{ ptr, i64, ptr, i64, i64, i64, [16 x ptr] }` を alloca し `n_sites` を 0 にする（`err_slot()`）。
送出・演算のエラーは `n_sites = 1` と箇所 0 を書き（`emit_typed_error_return`）、`_typed` を呼んで失敗を
受けた側は自分の呼び出しの位置を `sites[n]` に足して数を増やす（`typed_append_call_site`・16 を超えたら数だけ増やす）。
受け取り側（`ErrSlot::into_typed_error`）は、箇所があり組み込みの例外の名前なら例外を組んで枠をつなぐ
（16 を超えた分は `<N compiled frames omitted>` の枠 1 つ）。箇所の無いもの・組み込みでない名前は以前の `"<型>: <文>"`。

**特性**:
- TLS・アリーナ・ハンドルを一切通らない。`GenCtx.typed_mode` 中に `call_cb` が呼ばれたら
  `typed_failed` が立ち、その関数の typed 変種は破棄される（自動検出）
- `raise Name("literal")` は ErrSlot への静的文字列書き込み + `ret i32 1` に展開される
- typed 同士のモジュール内呼び出しは `@callee_typed(args*, ret*, %_err)` を直接発行し、
  `status != 0` なら即 `ret i32 %st` で伝播する（C のエラー伝播と同型）。
  `%_err` ポインタを横流しするため最内の raise 情報がそのまま最外へ届く
- LLVM が typed 関数同士をインライン化できる（ネイティブ間呼び出しコストは実測 0ns）

**適格条件**（`generate_llvm_module` の `typed_candidates` — インタープリタ側
`exec/modules.rs::build_typed_sig` と一致必須）:
- トップレベル関数（メソッド・ジェネレータは対象外）
- 全パラメータが `let` かつ `int`/`float` 注釈、デフォルト値なし
- 戻り値が `int`/`float`
- 本体がコールバック不要（fixpoint: 破棄された typed 関数を呼ぶ関数も連鎖的に破棄）

**インタープリタ側ディスパッチ**（`eval/native.rs` の `dispatch_native_evaled` 冒頭）:
モジュールロード時に `{name}_typed` シンボルを解決して `NativeFnRef.typed_fn_ptr` に
キャッシュ。呼び出し時は引数を u64 スロット配列（スタック上 `[0u64; 16]`）に詰めて
直接呼び出し、status != 0 なら `ErrSlot::into_typed_error()` で例外（箇所あり・`vm_raise_built` で送出し、
`native_frame_due` を立てる）か `"TypeName: msg"` 形式の文字列にして既存の raise 経路へ合流する。実行時型が合わなければハンドル経路へフォールバック。

**AST インラインキャッシュ（関数ポインタ焼き込み）**:
`Expr::Call` は `cache: NativeCallCache`（`ast/cells.rs`、`RefCell<Option<Arc<dyn Any>>>`）を持つ。
`eval_call`（`eval/calls.rs`）は呼び出し先が以下を満たすと初回実行時に `Arc<NativeFnRef>` を
このスロットへ焼き込む:

- `Expr::Ident` 呼び出しで、バインディングが**不変**（`let` / import 束縛）
- `typed_sig` あり + `typed_fn_ptr != 0`
- 全引数が位置引数、引数数一致（≤16）

以後の実行は `dispatch_native_typed_exprs` へ直行し、スコープ検索・Value マッチ・
組み込み名チェックをすべて跳ばす。不変バインディングは再代入・再宣言とも禁止のため
キャッシュ無効化は不要。`NativeCallCache::clone()` は**空キャッシュ**を返す
（FnValue へのボディ複製・async の deep_clone ごとに再解決させ、DLL 生存期間の問題を防ぐ）。
型不一致時は評価済みスロットを Value に復元してハンドル経路へフォールバックする
（引数式の副作用は二重実行されない）。

**計測**（partial_call_overhead.ar / `sink += noop0()`）:
ハンドル経路 461ns → typed ABI 204ns → インラインキャッシュ **~93ns**/call。

**検証例**: `examples/interop/typed_abi.ar` + `examples/interop/test_modules/typed_abi_module.ar`

**cpp ブリッジ（import[cpp-lib] / cpp-dll）への適用**:
`cpp_bridge/codegen.rs` の `gen_dll_fn` は、全プリミティブシグネチャ
（params ∈ {int, long, float, double}、ret ∈ {void, int, long, float, double}）の C 関数に
`{name}_typed` ラッパーも生成する（`cpp_typed_eligible` — インタープリタ側
`exec/modules.rs::build_cpp_typed_sig` と条件一致必須）。

- シンボルは初回呼び出し時に static へキャッシュ（従来は毎呼び出し GetProcAddress）
- 引数は u64 スロットからの純キャストで、CB コールバック（TLS）を一切通らない
- C 関数は raise しないため status は常に 0（シンボル欠落時のみ 1）
- `void` 戻り値は `AbiTy::Void` → Arrow 側 `None`

**ネイティブ→C の高速パス（`ar_call_fn`）**: コンパイル済み Arrow コードが
CB_CALL_FN 経由で C 関数を呼ぶ場合、`ar_call_fn` は typed シグネチャがあれば
引数ハンドルを**1回の STATE ボロー**で u64 スロットにデコードして `{name}_typed` を
直接呼ぶ。enter/exit_native_call・per-arg unmarshal CB・結果 marshal CB が消え、
STATE アクセスは ~8回 → 1–2回になる（実測: DrawPixel 1回あたり 0.83µs → 0.42µs）。

**キャッシュ**: ラッパー DLL（`ar_{stem}.dll`）は、生成するソース・ヘッダ・ビルドの設定から作るハッシュ（`cache_stamp`・隣の `.syms` に
書く）が今のものと同じときだけ使い回し、違えば作り直す（MSVC が要る）。codegen を変えたら、コミットしているキャッシュ（`gate/` と
`examples/`）も作り直してコミットする。

### Pre-reads of parameter fields

At function entry, for each class-instance parameter that the body never writes (`body_writes_param`), the codegen reads the typed
number fields once into stack slots (`preread_fields`), and later `param.field` expressions are plain `load`s of those slots. When the
layout is static the reads go through the block address; otherwise through one callback per field.

### Type Specialization for Binary Operators

When both operands have a concrete native type (`Int` or `Float`), the codegen emits direct LLVM instructions:

| Operation | Int → LLVM | Float → LLVM |
|-----------|-----------|-------------|
| `+` | `add i64` | `fadd double` |
| `-` | `sub i64` | `fsub double` |
| `*` | `mul i64` | `fmul double` |
| `/` | `sitofp` → `fdiv` (always float) | `fdiv double` |
| `//` | `call @_tl_idiv` | `fdiv` → `floor` |
| `%` | `call @_tl_imod` | `fsub` / `floor` / `fmul` |
| `**` | (fallback) | `call @llvm.pow.f64` |
| `==`, `<`, etc. | `icmp s{eq,lt,le,gt,ge}` | `fcmp o{eq,lt,le,gt,ge}` |
| bitwise | `and/or/xor/shl/ashr i64` | (fallback) |

When either operand is a `Handle`, the codegen falls back to `CB_BINOP` with the appropriate opcode integer.

### Numbers of Known Types (`num.rs`, speed_plan.md 2-10)

An expression whose static type is `int` / `float` **and whose source guarantees the run-time type** (`sound_num`: subscripts
of typed containers, calls of function values / defaulted module functions / Arrow methods / container and `str` methods /
`int()` / `float()`, `for` variables of typed iterables) is computed natively instead of through `CB_BINOP`:

- a handle from such a source is remembered (`known_num`, per register) and unboxed with `expect_num` only where it is used
  as a number (`specialize_binop`, comparisons, declarations). Consumers that want a handle are untouched.
- `xs[i]` with a numeric element uses `subscript_num` (one callback, no box); `for x in list[int / float]` uses
  `iter_begin_num` (a run of raw numbers, no callback per round, loop variable is a native local).
- `if` / `block` / `match` expressions with `->int` / `->float` keep the result native when every path ends in
  `block_return` (`block_result_ty`; otherwise the value may be `None`). `match` on a number compares natively. `min` / `max`
  of numbers of one type are inlined.
- A run-time type that differs from the static type is a `TypeError` (never converted). Only values whose static type was
  asserted without checking (`mustbe list[float]` warns about it) can differ.
- ⚠ Do not widen `sound_num` to "any expression annotated int": several builtins return something else (`2 ** -1` is inferred
  `int` and is `0.5`, known_bugs.md #44), and narrowed `Any` variables are not proven either.
- `mut x: <union / Any> = <number>` stays a handle (`decl_keeps_native`): the variable may hold a non-number later.

The gate `.arc` files are not tracked; `gates_every_time.ps1` recompiles those older than the exe, so the ordinary gates run the
current codegen (`scripts/gate_fresh_arc.ps1` forces a full recompile).

### Generator Functions (`gen f(...)`)

`llvm_codegen/gens.rs` writes, `native_api/gen_frames.rs` runs (full_compile_plan.md 5-7 / D-15). A `gen` hands over one value per `next`, as in the VM.

- The body is an LLVM coroutine (`presplitcoroutine`, `llvm.coro.*`): LLVM moves the variables that live across a `yield` into a frame.
- Entry: `@{symbol}_gen(ptr args, i32 n, ptr cell)`. There is no `_impl` / `_tl`. It runs to the first `yield`; the cell (`GenCell`) receives the value, its
  kind (`arc_format::GEN_*`), the frame and the two functions that resume and destroy it. An exception leaves through the thread state, like in a `fn`.
- Handles are positions in the arena, so each started generator owns an arena and an iterator table (`GenStore`), swapped with the
  thread's while it runs. The caller may rewind its arena while the generator is suspended.
- The value is the VM's own generator (`GenProducer`, `GenBody::Vm` / `GenBody::Native`): `next`, `for`, `close` and the built-ins do not distinguish them
  (`Interpreter::resume_producer`). `close()` resumes with a pending `GeneratorExit`; dropping a suspended generator only releases what it holds, without `finally`.
- An exception being handled at a `yield` (`except` body) is taken off the thread's stack and put back at the next step (`handling.rs`).
- ⚠ `llvm.coro.end` returns `void` from LLVM 22 and `i1` before. The IR is written for 22; `module_compiler.rs` retries with `with_old_coro_end` when clang rejects it.
- ⚠ A callback may panic (a data race between tasks). Callbacks and entries are `extern "C-unwind"`, so the panic unwinds through machine code to
  `guard_task`, which makes it the task's error. With `extern "C"` it would abort the process.

### Async tasks (`target <- async->T: body`)

`llvm_codegen/tasks.rs` writes, `callbacks/tasks.rs` and `async_mgr.rs` run (full_compile_plan.md 5-7 / D-15).

- The body becomes an internal function `{outer}$async.{k}`. Its parameters are the outer names it uses: a local (`TASK_LET` deep copy, `TASK_MUT` shared contents) or a `mut` variable
  of the module (`TASK_GLOBAL`: the task's own copy, starting from the worker's global; functions called by the task still read the global, as in the VM).
- `tasks::lower` turns the body into `return (block->T: body)` before generation, so `block_return` is the result and falling off the end gives `None`.
- The statement calls `CB_ASYNC_SUBMIT` with the row `@_ar_task{k}` (entry, names and kinds) and the values. The host copies the environment exactly as for a VM task
  (`capture_env`) and queues `TaskBody::Native`; the worker thread calls the entry (`NativeTask::run`).
- Functions sent to a task keep their machine code (`FnValue::closure` survives the copy).
- A built-in exception raised by a statement of the body itself is reported in `error_list` as text without a traceback, like the VM (`drop_task_frame`).

### Method Symbol Naming

Class methods are exported using a name-mangled symbol:

```
{ClassName}__{method_name}
```

For example, `class Vec2D` → `fn dot` is exported as `Vec2D__dot_impl` / `Vec2D__dot_tl`.

**Every exported name starts with the module** (`public_names.rs`, full_compile_plan.md 5-8): `ar$<module>$f_tl`, `ar$<module>$ar_init`, … so that the
objects of a program can be linked together later (6-7). The generator writes the short names; `with_module_names` renames all definitions that are not
`internal` / `private` in one pass over the finished IR, just before clang. `<module>` is the name in the `.arc` header: the file stem with `arrow --compile`, the
program-wide name (`pkg.util`) with `--standalone`. The loader asks for short names and `NativeLibWrapper::symbol` adds the head. The names in this document are
the short ones. `import[rs]` relays have no head (`ModuleNative::module` is `None`).

### Calls between modules (`extern_fns.rs`, `callbacks/extern_calls.rs`, full_compile_plan.md 5-8 / D-16)

`ExternFns` lists the plain top-level functions of the Arrow modules this module imports, by the path the caller writes (`l.add`, `a.b.f`, `n` of
`from lib import norm as n`). Not listed, so on the old path: overloaded, decorated, variadic, template functions, `gen`, classes and their methods, and
names that another top-level statement binds too. `forms::lower` rewrites a call of a listed function to `$x{row}(args)` with the arguments in
declaration order; `gen_extern_call` then emits

- **numbers in, number out**: a call through the callee's `_typed` entry. The pointer is looked up once (`CB_EXTERN_TYPED`) and kept in the row `@_ar_ext{row}`
  (0 = not looked up, 1 = the callee has none);
- **anything else** (and callees that run in the VM): `CB_CALL_EXTERN` with the row. The interpreter keeps the callee's value per row
  (`Interpreter::extern_fns`), so there is no lookup by name. Argument copies, the switch of globals and errors are those of `CB_CALL_FN_LET`.

⚠ The argument order and **literal** defaults are fixed when the caller is compiled. The DLL therefore exports `ar_externs` (path and declaration of each used
function); the loader compares it with the import's current source (`stale_extern`) and, when a declaration changed, does not use the machine code: a warning
and the VM with `arrow`, an error in a standalone program. A change of the body alone is fine. Defaults that are not literals (a `const` name too) are evaluated by
the callee: such a call with the argument left out keeps the old path. ⚠ A `_typed` body cannot make these calls (the variant is dropped, as for any callback).
Gate: `gate/ffi/native_extern_calls.ar`.

### Intra-module Direct Calls

**Overloads (`llvm_codegen/overloads.rs`, open_bugs.md #3).** Every definition of an overloaded name has its own symbol,
`{base}$d{i}` (`Box____init__$d1`, `detached_symbol`; `i` is the order in the body, the synthesized `__init__` included). Inside compiled
code a call whose argument types are exactly one definition's annotations calls that definition directly (`GenCtx::static_overload`);
every other call goes by name and the run time selects (`dispatch_overload_evaled`). Names that mix `mut self` and `let self`, or that have
a decorated / `static` / `gen` / template / variadic definition, are always selected at run time. The `$as.` / `$len` variants are not made
for overloads. Gate: `gate/ffi/native_overload.ar`.

When one eligible function calls another eligible function in the same module, the codegen emits a direct `call` to `@callee_impl` instead of routing through `CB_CALL_FN` or `CB_CALL_METHOD`. This eliminates the callback overhead for intra-module calls.

For `let` (immutable) parameters, an argument that may be changed through another holder is copied before the call, matching the interpreter (`copy_for_let`: by address when the class is static, else `CB_BORROW_OR_COPY` / `CB_COPY_FRESH`).

Direct calls (functions and methods, every return type) are wrapped with `CB_ARENA_SAVE` / `CB_ARENA_COMPACT`
to reclaim temporaries created inside the callee **only when the callee can push** (`pushing_fns`, a fixpoint
over the module — native_object_access_plan.md 9-2, copy_alloc_speed_plan.md 7-12) or an operand was copied for
a `let` parameter. A callee that pushes nothing (pure-numeric `int` functions, methods that only write numeric
fields and return `None`, functions returning an argument) gets a bare `call`; a returned handle is then a
pre-existing slot. When the callee pushes nothing but an operand *may* be copied, the save point is taken lazily
inside the copying slow path (`CallSave::Lazy`) and the rewind after the call runs only if it was taken — the
read-only fast path (7-7) pays nothing. A nested native call (compiled code → callback → user code → compiled
function) cuts the arena back to its own entry when it returns (`leave_native_call`, known_bugs.md #25), so
callbacks not counted as pushes cannot leak through a skipped rewind.

**Fallback regions (copy_alloc_speed_plan.md 7-17).** A slow path whose pushes are temporaries rewinds them itself
and does not count as a push site, so a function that pushes only on slow paths stays out of `pushing_fns`
(`begin_fallback_region` / `end_fallback_region`: `CB_ARENA_SAVE` at the start, `CB_ARENA_COMPACT(0, save)` at the
end, `push_sites` restored). Used for: the miss of a nested receiver's direct read/write (`BlockSrc::Field`), the miss
of a `_blk` call whose result is a raw `int`/`float` or unused, the by-name branch of a guarded call when the result
is a raw number (`emit_guarded_method_call_typed`) or unused (a statement expression — `discarded_func` marks the
outermost call's `func` node), and the miss of a checked nested assignment (below). A region that stored a handle
into a local (`handle_store_log` grew) is not rewound and counts as before. A handle result that is used is never
inside a region.

**Self-rewinding bodies (object_memory_plan.md 3-14 ⅱ, `llvm_codegen/self_rewind.rs`).** A function whose result is
not an arena slot (`int` / `float` / `bool` / `None` annotation, not typed mode) rewinds its own pushes, so it stays out
of `pushing_fns` and callers emit a bare `call`. The body keeps a slot `%_fsr` (−1 at entry): before every counted push
site (`GenCtx::note_push` / `call_cb`) `@_ar_lazy_save` takes a save point once (`@_ar_take_save`, `noinline cold`);
any other save point taken in the body (loops, fallback regions, calls) is written into the slot while it is still −1
(`sr_note_save`); `@_ar_lazy_rewind` before every `ret` compacts to the slot when it was taken. Slot accesses are
`volatile` (promoting it to a register cost spills in hot loops). A body with **no push-free path to a `ret`**
(`pushes_on_every_path`) gives up: the lines tagged `; sr` are stripped and the function goes back into `pushing_fns`
(callers wrap it as before) — measured slower otherwise. `_fast` variants never give up (callers look at `_impl`'s
`pushing_fns` entry). Calls from the VM (`_tl`) rewind too (a thread-local "called from the VM" mark saved 378 of
229k arena callbacks in gate and cost 5 % on k4). Gate: `gate/ffi/self_rewind.ar`.
Owned-return bodies (`@f_own`, 3-14 ⅴ) self-rewind too: every `ret { ptr, i64 }` goes through `@_ar_lazy_rewind_own`, which
compacts keeping only the result handle (0 on the by-address path). They stay in `pushing_fns` (the handle path leaves its
result) but are also listed in the fixpoint set `own_rewinding_fns`; `call_own` then takes no save point, counts one push site
(`note_own_call_before`) and ORs "block is null" into the enclosing loops' dirty marks (`note_own_call_after`), so a loop doing
`p = make(i)` no longer runs `CB_COMPACT_MANY` every round. Gate: `gate/ffi/native_own_rewind.ar`.

**Checked nested assignment (7-17 ②).** `a.b.x = <expr>` where `a` is a local, `a.b` a raw-layout class and `<expr>`
only literals, numeric locals and reads `L.f` / `L.c.f` of raw-layout numeric fields combined with `+ - *`
(`checked_num_ty`): the target's and every read receiver's block is fetched first (`CB_ATTR_BLOCK` /
`CB_INST_BLOCK`, remembered addresses reused), then one check per block — non-null and `(head & mask) == init bits`
with the read fields' init bits plus `IMMUTABLE` for the target — then the fast path reads, computes and writes with
no call (setting the target's init bit). Miss → fill the empty nested IC cells, then the old path (`a.b` pushed →
value → `emit_field_assign`) inside a fallback region. The fetch callbacks run no user code, so fetching before the
value is not observable. (`emit_nested_field_assign`, 8-7, still covers values that read no field.)

**Nested compound assignment (object_memory_plan.md 3-24 ⅴ).** `a.b.x op= v` with `x` a numeric field that the class of
`a.b` (type-checker annotation) can read and write by address goes through `gen_nested_num_compound` (stmt.rs): value →
`a` → read and write through `BlockSrc::Field` (the child's address read from the parent's block, remembered per
(variable, attribute) by `cacheable_field`, so the write reuses the read's address). The order is the general path's
(value → receiver → read → op → write, known_bugs.md #71). ⚠ Before ⅴ the general path read `a.b` with `CB_GET_ATTR_IC`
and called `CB_INST_BLOCK` on the child handle for the read and again for the write (`self.leaf.v += 1` once per call).
A parent that is not a variable (`xs[i].c.v += 1`) has its block fetched once (`CB_INST_BLOCK`) and both the read and the
write go through `BlockSrc::OwnedField` (the child read from that parent block; an overflow in the
operation leaves the function before the write, so the field is unchanged as on the general path; 3-24 ⅵ).

**Seeded block caches (object_memory_plan.md 3-24 ⅵ).** A local's block cache (`%_ip_x`) can start filled when the binding
already knows the block, so the first `x.f` calls no `CB_INST_BLOCK`:
- `let` / `mut` bound to a value the generated code built (`built_blocks`): `bind_decl` → `carry_built_block` keeps the block
  only when `CB_BIND_VALUE` returned the same handle (`ar_bind_value` binds a fresh, unshared top slot in place). A `let` of a
  class that may have `__freeze__` (`freeze_hook_classes`) is not carried: the hook path pops and re-pushes the slot, so the
  number can match while the object is a copy. The `let` statement then calls `seed_built_block` after the variable's store
  (`finish_block_cache` clears the cache right after every store, so the seed must come later).
- `except C as e` with `C` a class of this module: `handled_handle_block` also returns the exception's block (when the handle
  was made from `CB_HANDLED_ADDR`), and `seed_checked_block` compares the block's class word with the site's IC cell (as `_tlb`
  does), calling `CB_INST_BLOCK` only on a mismatch (first time, another class with the same name).
Both seeds pass the pending-error flag (empty while an error is pending, the cache's invariant). ⚠ A local rebound by
`x = x.next` (`walk`'s `Option[Node]`) still fetches each round: the reassignment copy (`CB_REASSIGN_VALUE`) gives no address
(3-24 ⅻ, after ⅶ).

**Non-numeric fields read by address (object_memory_plan.md 3-24 ⅶ).** `str` / `list` fields of a slot class are read from
the slot (`gen_ref_slot_read`) in more places:
- A concat whose later leaves may run user code (`concat_leaf_inert` false, e.g. `self.name + str(len(self.items))` or
  `n.label + n.relabel()`) no longer evaluates the field to a handle: `snapshot_str_slot` loads the box from the slot, adds a
  reference (`emit_rc`) and stores it into a temporary `%_os` slot, which goes in as part kind 4. A later leaf that rewrites
  the field cannot change the earlier part. The temporaries are in `ConcatParts::temps`; every consumer (`gen_concat`,
  `gen_str_field_assign`, `emit_str_into`, `gen_tagged_str_move`) calls `release_concat_temps` after the concat (exit paths
  release them like any owned slot). The length-only path (`gen_concat_len`) keeps the old read.
- `x.f == "lit"` / `!=` (either order): `gen_text_eq_lit` → `gen_field_eq_lit` compares the box's bytes (`@_ar_bytes_eq`); an
  empty slot address falls back to the read handle and `emit_cond_binop`.
- Receiver `x.c` (`c` a child-instance slot of `x`'s class, `slot_read_receiver`): the child's block comes from the parent's
  slot (`BlockSrc::Field`), and the slow path reads `x.c` through `block_src_handle` with **the IC cell `CB_ATTR_BLOCK` uses**
  (with a fresh cell, `CB_ATTR_BLOCK` never learns the slot and misses every round). `slot_list_elem` takes the same receivers,
  so `len(x.c.xs)`, `x.c.xs.append(v)`, `x.c.xs[i]` and `for e in x.c.xs` use the list slot too. `emit_ref_slot_at` is
  `emit_ref_slot_addr` with a known block address and a caller-supplied slow read.
⚠ Binding a field value (`let nx = b.next`, `kept = node.leaf`, a constructor argument `Body(.., b.pos, ..)`) still reads a
handle: the binding needs one, so reading by address saves no callback until locals hold addresses (3-24 ⅻ).

**First numeric writes of slot classes (object_memory_plan.md 3-24 ⅷ).** `emit_direct_write` no longer needs the field's
init bit for a slot class: when the bit is clear (the first write, in `__init__`) it also writes the field's mutability bit,
as `InstanceData::put_slot` does (`emit_first_write_mut_bit`; the bits live before the prefix, at
`prefix_layout::mut_word_offset(slots, idx)` from the block, set for `mut`, cleared for `let`). A `let` number field is
written too (`let_slot_first_write`), but only while its init bit is clear (the fast path tests `IMMUTABLE | init_bit`);
an initialised `let` field goes to the old callback, which raises. An explicit `__init__` whose parameters differ from
the fields is one of two overloads: both are compiled and the VM chooses (known_bugs.md #3, 5-6).

**`str` names into fields and lists (object_memory_plan.md 3-24 ⅸ).** `obj.f = s`, where `s` is a `str` local or parameter
held in a slot (`str_locals.rs`) and `f` a `SlotKind::Str` field of a slot class or a `mut` tagged field that takes `str`
(`Any`, a Union with `str`) (`str_slot_store_target` → `StrStore::Slot` / `Tagged`: receiver `self` with the function's class,
or a name whose annotation is an Arrow class; it looks at nothing outside the function, so the scan that decides
`addr_params` and the one at the function's entry agree), is `gen_str_slot_field_store` (`str_fields.rs`): the box gets a
reference (`emit_rc`). A `str` field takes the box and releases its old box when initialised; an uninitialised one
(`__init__`) gets its mutability bit (`emit_first_write_mut_bit`) and init bit, and a `let` field is written only then. A
tagged field (initialised only) gets tag `STR` + the box address, and an old address / boxed value goes to `@_ar_tagged_drop`.
The checks are `str_field_writable`'s (block, not immutable, no borrow, not shared) plus a non-empty slot; the slow path makes
the slot's handle (`str_slot_handle`) and uses the write IC. A receiver held by address (`addr_local_of`) uses its block.
`xs.append(s)` / `st.add(s)` (a `list[str]` / `set[str]` name) copies the box into a temporary slot for `CB_PUSH_TEXT`
(`gen_push_text`, `emit_str_slot_copy`). The `str` scan (`sscan_stmt` / `sscan_expr`) accepts both as uses, so method
parameters like `fn __init__(.., let tag: str): self.tag = tag` become `str` address parameters and the VM's `_tlv` hands
the box over (above). ⚠ A push alone gains nothing (one callback either way), so `prune_pushed` drops names that are only
pushed when they are parameters (a caller passing a handle would add an entry `STR_BORROW`) or locals bound from values that
need a handle. ⚠ `static_slot_layout` gives no layout for a
class whose two traits declare the same field name: at run time they are two slots named only by `Trait::f` (open_bugs.md
#43), so the static table never matched and `CB_INST_BLOCK` always returned null for such a class.

**Trait fields written by the qualified name (object_memory_plan.md 3-24 ⅹ).** `x::T.f = v`, where the receiver's class is a
slot class that has trait `T` as a base and `f` is one of `T`'s fields (`StaticSlotClass::trait_fields`, filled by
`static_slot_layout`; at run time `build_field_index` gives `T::f` and the unqualified `f` the same slot), is
`gen_trait_field_store` (`expr/fields.rs`): a `str` name goes through `gen_str_slot_field_store` (with `trait_name`, which
`str_slot_store_target` checks with `trait_slot_field`), anything else through `emit_field_assign` (numbers, tagged fields).
While the write is emitted `GenCtx::trait_fallback` holds `T`, so the slow path of every direct writer calls
`CB_ASSIGN_TRAIT_ATTR` (`emit_attr_assign` / `emit_attr_assign_typed`; `emit_slot_write` declines because its slow path uses the
unqualified name) and keeps that callback's error text. The flag is set only around the write itself, never while the value
is evaluated (a `block:` value may write other fields). The synthesized `__init__` of an exception class
(`self::Error.message = message`) is the main user, and the `str` scan accepts the qualified store too, so `message` becomes a
`str` address parameter. ⚠ A `let` trait field is mutable at run time through the name-keyed paths (open_bugs.md #4): the direct
paths follow the declaration, so a second write in `__init__` is an error only in compiled code.

**Nested receivers: `str` literals and children (object_memory_plan.md 3-24 ⅺ).** `a.b.f = "lit"` (`f` a `mut` `SlotKind::Str`
field of `a.b`'s class) is `gen_nested_str_lit_store` (`str_fields.rs`) and `a.b.c = q` (`c` a child-instance field that takes a
copy, `q` a name of exactly that class: an address-held local, an address parameter, or a handle variable whose block comes from
`emit_block_ptr`, `let` included because the store copy clears the frozen mark) is `gen_nested_child_store` (`owned_stores.rs`).
Both get `a.b`'s block from the parent's field (`BlockSrc::Field`, as the numeric `emit_nested_field_assign`) instead of
pushing `a.b`; the literal uses `@_ar_str_lit_into`, the child is copied with `CB_COPY_FOR_STORE` and moved by
`emit_child_move_paths`. The slow paths read `a.b` (`block_src_handle`) inside a rewound region and use the old write (IC /
`CB_ASSIGN_ATTR_FRESH`). Before this both were `CB_ASSIGN_PATH_IC`. ⚠ A copy from `CB_COPY_FOR_STORE` has a class in its prefix,
so when it is later replaced `@_ar_inst_drop` frees it through `CB_OBJ_RC_SLOW` (still about twice as fast as the path callback).

**Cursor locals walk a chain by address (object_memory_plan.md 3-24 ⅻ, `cursor_locals.rs`).** `mut cur: Option[Node] = head` whose
other uses are only `cur.f` / `cur.f = v` / `cur.f op= v` (numeric fields), `cur is None` / `cur is not None` and `cur = cur.g`
(`g` an `Option[C]` / `Any` tagged slot or a `C` child slot of the same class) is an `AddrLocal` with `cursor: Some(%_cwN)`
(`cursor_local_candidates`; the scan walks every part with `expr_walk` / `stmt_walk`, anything else drops the name). The
declaration borrows the initializer's block (`emit_block_ptr`), copies it with `CB_COPY_FOR_STORE` (a `mut` binding of a name always
copies; both are `deep_copy_unfrozen`) and remembers the copy's class word; without a block it binds as before (`CB_BIND_VALUE`) and
keeps the handle. `is None` is "address null and handle 0" (`CB_IS_TYPE_IC` only for a handle). `cur = cur.g` takes the fast path
only where the VM's `reassign_keeps` (a) keeps the value: the current block's count is exactly 1, the slot is initialised and not
write-borrowed, and the value is `None` (release the block) or an instance with the remembered class word and count exactly 1
(retain it, release the block — its slot drops the child back to 1). Anything else gives the block to the arena
(`CB_OBJ_GIVE_HANDLE`) and runs the old reassignment (`CB_GET_ATTR_IC` → `CB_REASSIGN_VALUE`, which `reassign_bind` now allows for a
cursor); the local stays on handles after that. ⚠ The freed nodes are store copies, so each still costs one `CB_OBJ_RC_SLOW` in
`@_ar_inst_drop`.

**Field-value bindings are held by address (object_memory_plan.md 3-24 ⅹⅲ, `field_views.rs`).** `let nx = b.next` / `let lb = b.label`
(`b` a `let` local or parameter — `binding_mut` false, one declaration, not `self` — whose class has slots) whose other uses are only
numeric field reads `nx.f`, `nx is None` / `nx is C` (and `not`), `len(lb)` and `lb is None` / `lb is str` (`field_view_candidates`).
An instance (`C` / `Option[C]` field, `C` block-readable without `__copy__` / `__freeze__`) is an `AddrLocal` with `nullable: true`; a
`str` / `Option[str]` field is a `StrView` (`%_osN` box slot + handle var). The declaration reads the slot from `b`'s block (initialised,
not write-borrowed, tag `NONE` / `INST` / `STR`), checks a child's class word against a per-site cell (filled by `CB_ATTR_BLOCK`, which
shares the attribute IC cell with the slow path's `CB_GET_ATTR_IC` — a separate cell never fills), and retains the child / box;
otherwise it reads and binds as before into the handle var. ⚠ The VM copies and freezes here (`LetBind::CopyFreezeExpr`); borrowing is
indistinguishable because `b` is `let` (nothing can write its slot or the child) and the scan admits no identity or write uses.
`gen_view_is_type` answers `is` for cursors and views ("address set" → the value type, "null with handle 0" → `None`). A `str` local held
by address passed to a module construction whose slot takes a `str` (`str_construct_slot_fits`) is copied into the temp slot
(`emit_str_slot_copy`, refcount only) and moved into the field, so the scan no longer drops such names.

**`list[str]` locals are held by address (object_memory_plan.md 3-24 ⅹⅳ, `owned_lists.rs`).** `mut xs: list[str] = [<str literals>]`
whose other uses are `xs.append(..)`, `len(xs)`, `for s in xs` and `return xs` (no subscripts, not passed as an argument) is an
`AddrList` with element type `Handle` and no class (`AddrList::is_text`), created by the runtime table's `CB_ALLOC_LIST` (value store).
An appended text that can be written into a `str` slot (`str_slot_friendly`, or a `str` local held by address — copied, refcount
only) goes into a temp slot and `list_push_text` moves the box into the list (`CB_LIST_PUSH_TEXT`; false when the list
is borrowed → the old `CB_PUSH_TEXT` with a handle made from the block). Other values are handles passed to `list_push_at` with the slot
address. `len(xs)` is `list_len` (`CB_LIST_LEN`, does not push; -1 → `CB_LEN`). `RUNTIME_TABLE_LEN` 31 → 33.

**`set` adds use the borrowed block (object_memory_plan.md 3-24 ⅹⅴ, `dict_inline.rs`).** `s.add(v)` now counts as a use that takes
the `set[int]` / `set[str]` name's borrowed block (`%_dpN`, one `CB_HANDLE_OBJ` at the declaration or entry — the same slot `k in s`
reads). An int add passes the slot to `set_add_num_at` (`CB_SET_ADD_NUM_AT`, `set_add_borrowed` = the fast `add`); a
text add (literals too — `gen_fast_method_lit` steps aside) writes the text into a temp `str` slot and passes both to
`set_add_text_at`. False (empty slot, undecided) → the old `CB_SET_ADD_NUM` / `CB_PUSH_TEXT` with the handle. `RUNTIME_TABLE_LEN` 33 → 35.

**A copied `let self` receiver goes by handle 0 (object_memory_plan.md 3-24 ⅹⅵ, `self_zero.rs`).** For a method in
`GenCtx::zero_self_fns` — a `let self` method with a receiver block (`self_block_fns`) whose body uses `self` only as `self.f` /
`self.f.g(..)` (`pinned::uses_only_members`, no `self.m(..)`, `zero_self_candidate`) — the copy made by address (`CB_COPY_LET_SELF`)
is not given to the arena (`CB_OBJ_GIVE_HANDLE` is gone, and with it the loop's per-round `CB_COMPACT_MANY`). The caller holds it in a
temp owned slot, passes handle `0` plus the copy as `%_bps`, and releases it after the call (`self_copy_tmp`). The callee `_pre` keeps
`%_h0` and every value loaded from `%_al_self` in `self_h_regs`. `call_cb` routes a callback whose argument is one of them through
`call_cb_self_zero`: `CB_INST_BLOCK` of 0 is `%_bps`, any other callback converts 0 with `CB_OBJ_TO_HANDLE(%_bps)` on the miss path
only (these lines are tagged `; sz`). After the body, `self_zero_ok` checks that those registers appear nowhere else (direct calls,
stores, `ret`, `phi`); a body that fails is put in `zero_self_evicted` and regenerated without handle 0. This is a fixpoint like
`blk_evicted`, and in practice no gate or example module is evicted.

**The text snapshot of a `let list[str]` parameter is taken once per call (object_memory_plan.md 3-24 ⅹⅶ, `text_runs.rs`).**
`for x in p` over a `let` parameter annotated `list[str]` takes a snapshot of the texts (`CB_ITER_BEGIN_NUM` text mode) and drops it
(`CB_ITER_DROP`) each time the loop starts. A `let` parameter cannot change during the call, so when such a loop sits inside another
loop (`hoistable_text_params`: loop depth >= 1, one target, nested `fn` bodies skipped) and its body qualifies for the element loop
(`vscan_stmts`, the same test as `str_elem_loop_ok`), `begin_hoisted_text_runs` takes the snapshot at function entry
(`hoisted_texts`, before any iterator scope, so it is index 0 of the iterator stack) and each loop reuses it with a fresh index
(`NumForLoop::reuse_run`, `emit_str_elem_loop(.., Some(&fl))`, no per-loop drop). `end_hoisted_text_runs` drops it after the body;
`return` and the error exits already drop `iter_scopes[0]` onward. Not in typed or receiver-block bodies.

**A `str`-returning call inside a concatenation writes into a temp slot (object_memory_plan.md 3-24 ⅹⅷ, `concat_parts_ir_with`).** A
leaf of a concatenation (`word(i) + "!"`, an f-string part, the right side of `s += ..`) that is a call of a function in `str_ret_fns`
(`str_ret_call`) is evaluated with `emit_str_call_into` into a temp owned `str` slot (`ConcatParts::temps`, released after the
concatenation) and passed as a part of kind 4 (the slot's address; kind 0 with handle 0 when the call raised and left it empty). The
call no longer goes through `@f_impl`, whose wrapper moved the result into the arena (`CB_STR_SLOT_GIVE`), and the concatenation no
longer has a handle part, so `@_ar_concat_into` writes it instead of `CB_STR_CONCAT_INTO_H`. The leaf is still evaluated in its place
(left to right); an earlier field part is already snapshotted because a call is not inert (`concat_leaf_inert`). Not on the
length-only path (`gen_concat_len`, `for_len`).

**Unary, compound and reflected operators call the class's operator method directly (object_memory_plan.md 3-24 ⅹⅸ, `expr/dispatch.rs`).**
`emit_operator_call` (the `a + b` -> `A.__add__` direct call of speed_plan.md 2-16) now also covers: `-v` / `~v` ->
`__neg__` / `__invert__` (`emit_unary_operator_call`, methods `(let self)` with a plain return type in `DispatchTables::unary_ops`);
`x op= e` on a local of a class (`emit_compound_operator_call`: the type checker writes the target's class onto the statement's
node-id, `Stmt::CompoundAssign` in `stmt/check.rs`, only when it is a `NamedInstance`; the result is copied as before); and
`2 * v` / `3 < v` / `"p" + t` when the left is a number, string or bool and the right's class has the reflected method
(`reflected_callee`: `dunder_pair`'s second name, `!=` falls back to `__eq__` negated, `str % x` excluded; the receiver is the
right, the argument the left, evaluation stays left to right). The receiver is checked only when its class comes from the
annotations (`emit_operator_guard`): `self` and annotated parameters (`Receiver::guarded` false) call directly with no fallback, as
method calls do; others use `emit_method_guard` (the receiver block's class word, then `CB_METHOD_GUARD`) and fall back to
`CB_BINOP` / `CB_UNOP`. Before, every operator call checked with `CB_METHOD_GUARD`.

**String comparisons and `in` read the contents (object_memory_plan.md 3-24 ⅹⅹ, `text_cmp.rs`).** `gen_text_binop` (called after
`gen_text_eq_lit` in `gen_binop` and `gen_cond`) handles `==` / `!=` / `<` / `<=` / `>` / `>=` / `in` / `not in` when both sides
are statically `str` (`text_binop_shape` -> `TextBin::Text`), and `in` / `not in` with a `str` left and a `list` / `set` / `dict`
right (`TextBin::Container`). Each side's bytes come from `text_operand`: a literal, a text view (`text_view_of`: a char view or a
`str` slot — local, parameter, `list[str]` loop variable), a `str_ret_call` written into a temp slot, or else the handle borrowed
into a plain slot with `CB_STR_BORROW` (no refcount). It only applies when at least one side (for containers: the
left) is not a handle, so two handles stay one `CB_COND_BINOP`. Text sides use the module's IR helpers: `@_ar_bytes_eq`,
`@_ar_bytes_cmp` (unsigned byte order = code point order, -1/0/1) and `@_ar_bytes_find` (shifts `@_ar_bytes_eq`, an empty
needle is true; length -1 = empty slot). A container `in` passes the bytes as key kind 2 to `CB_CONTAINS_KEY`, or looks them up
in an address-held `dict` / `set` (`gen_dict_contains`). The name scans keep these sides as slots or views: `sscan_expr`
(`str_locals.rs`) counts each comparison side in `SScan::compared` (2 inside a loop or `while` condition, 1 outside, 0 for a
container key) and `prune_compared` drops names with weight < 2 (making them slots costs a borrow or a store, no better than
one `CB_COND_BINOP`); `vscan_expr` (`str_views.rs`) lets loop variables appear on either side.
`match s:` / `match s ->T:` whose arms are all string literals or `_` (`text_match_arms`, 3-24 ⅹⅹⅰ) reads the subject once
(`match_text_subject`: a text view as is, otherwise the handle borrowed — only with 2+ literal arms) into `MatchSubject::text`,
and each `case "lit":` is one `@_ar_bytes_eq`. The scans count the subject name with weight = literal arms (x2 in a loop).

**`str * int` in a concatenation is written into a temp slot (object_memory_plan.md 3-24 ⅹⅹⅱ, `text_repeat.rs`).** A concat leaf
`"x" * k` / `k * s` (`str_repeat_of`: text side statically `str`, count side `int`) is handled like a `str_ret_call` leaf in
`concat_parts_ir_with`: `emit_str_repeat_into` evaluates the sides in source order (the text side through `text_operand`), calls
`@_ar_str_repeat_into(slot, ptr, len, k)` (`repeat_helper`, added by `text_helpers` before `@_ar_text_new`: a new box with the
bytes repeated, negative counts give "", length -1 = empty slot does nothing) and passes the slot as part kind 4, so the
concatenation has no handle part (`@_ar_concat_into` instead of `CB_STR_CONCAT_INTO_H`). A result of 4 GiB or more (or a
multiplication overflow) returns false and takes the old operation: `CB_MAKE_STR` of the text, `CB_BINOP`, then
`emit_handle_into_slot`. A standalone `s * k` outside a concatenation is still `CB_BINOP` (one call either way).
In value context (`gen_binop`), `k in c` / `k not in c` with a native `int` `k` and a built-in container passes the raw key to
`CB_CONTAINS_KEY` as `gen_cond` already did (3-24 ⅹⅹⅲ), instead of `CB_MAKE_INT` + `CB_COND_BINOP`.

**Operator results are received by address (object_memory_plan.md 3-24 ⅹⅹⅳ).** `owned_call_of` also accepts `-v` / `~v` /
`a op b` / `2 * v` whose dunder (`owned_operator_of`: `unary_operator_callee` / `binary_operator_callee`, `!=`-as-`not __eq__`
excluded) is in `owned_ret_fns` with an unguarded receiver; the mark key is the operator expression's own address.
`emit_operator_call` / `emit_unary_operator_call` take that key (`own_key`, `None` from `gen_cond` and compound assignment) and,
when it is marked, `emit_own_operator` calls the method's `_own` (no slot/join, no guard) so every owned consumer
(`let n = -v`, address parameters, field stores, discarded statements) takes the result. The address-local scan
(`method_ctor_call`) counts operator forms as `x.m(..)`; an operator receiver is a bare read (`bad`), so it only has to be
unassigned (`Scan::assigned`). Field reads of an address local fall back to the class's declared field type
(`addr_local_field_ty`) because the checker leaves class operator results `Unresolved` (open_bugs.md #8). A marked method
`_own` call skips the caller's save point when the callee rewinds itself (`own_rewinding_fns`, like `call_own`).

### Bindings in Loops (speed_plan.md 2-1)

- `bind_decl` skips `CB_BIND_VALUE` for values that never need a copy or a freeze (`sound_plain`: `str` / `bool` / `None` /
  `bytes` / numbers from a proven source).
- Variables declared inside the loop body (`declared_log`) are not kept at the latch: block scope makes them unreadable until
  they are declared again, and invisible after the loop. Only outer variables the body wrote are compacted.
- `ar_bind_value` with `FRESH_BIT` takes the value out of the top arena slot and puts the bound value back into it.
- Results of built-in functions and of methods of built-in receivers count as fresh (`fresh_regs`): the callback always pushes
  them into a new slot, and a value that something else also holds is still copied (`is_unshared`).
- A module function whose every `return` gives a fresh slot is in `fresh_fns` (fixpoint with `pushing_fns` / `failing_fns`;
  `ret_counts` per function), so the result of calling it directly is fresh too (speed_plan.md 2-6).
- `ar_bind_value` with `FRESH_BIT` binds an unshared instance (no `__freeze__` when freezing) or a list of plain scalars in
  its slot (`Interpreter::bind_fresh_in_place`), without moving it out and back.
- ⚠ A register in `fresh_regs` may be consumed by one use only: the slot is emptied by that use.
- ⚠ A `mut` variable passed to a class construction is **never** marked fresh, even when the code never reads it again
  (user's decision 2026-12-06: an interactive window may still read the variable). A last-use analysis that moved it was tried
  in 3-7 and removed; `gate/ffi/mut_arg_copy.ar` and the unit test `mut_variable_args_are_never_marked_fresh` keep it out.
- Instance blocks are allocated without zero-fill (3-7): only the bit arrays, the head words and raw fields are zeroed; a slot
  without its init bit is never read. A synthesized `__init__` plan writes its mutability bits per word (`mut_words`).
- `src/readonly_fns.rs`: constructing a *scalar class* (fields `int` / `float` / `bool` / `str`, synthesized `__init__`, no
  base / template / decorator) and returning such a new object keep a function read-only, so a program whose operators
  return `Vec2(..)` keeps the copy elision of `let self` / `let` parameters (2-6). Names also bound to something else at a
  module's top level are unknown callees.

### Loop Rewinds (native_object_access_plan.md 9-1 / copy_alloc_speed_plan.md 7-15)

A loop whose body can push to the arena (`push_sites` grew) takes a save point just before the loop (inserted at
`loop_pre_pos`) and rewinds to it every round (`gen_loop_body`). Locals that the body stored handles into
(`handle_store_log`) are kept: the latch calls `CB_COMPACT_MANY`, which re-pushes them and writes the new handles back.
When nothing is kept, a `for` over an iterator merges the rewind into the next round's fetch: the header calls
`CB_ITER_NEXT_AT` with a per-loop slot that is reset to -1 on entry and set to the save point only when the
loop rewinds (`new_loop_fuse_slot` / `loop_fuse_slot`), so one callback per round instead of two. `break` skips the
header, so the last round's values stay until the enclosing rewind (as before). The fetch moves the element out of the
iterator's snapshot (`NativeIter::Items`) instead of cloning it.
Only rounds that pushed are rewound (object_memory_plan.md 3-14 ⅳ): a rewinding loop has an `i8` mark `%_ldN` (`loop_dirty`, parallel
to `loop_stack` and truncated with it in `emit_finallys`), cleared just after the save point; every push site (`note_push` →
`mark_loops_dirty`) sets the marks of all enclosing rewinding loops, and the latch calls `CB_COMPACT_MANY` (clearing the mark) only
when it is set. A body that pushes only on fallback paths no longer pays the callback every round. Marks of loops that end up not
rewinding (no push site, or the fused `CB_ITER_NEXT_AT` form) are dead stores LLVM removes. Pushes `push_sites` stops counting
(fallback regions, copy callbacks) still set the mark — at worst the old per-round rewind. Gate: −20k of 200k `COMPACT_MANY`
(the rest are real pushes: discarded constructions, VM-boundary calls, calls of functions that may push — the caller cannot tell).
Fused headers honour the mark too (3-14 ⅵ): `new_loop_fuse_slot` also allocates the loop's mark `%_itsaveNd` (`fuse_dirty`), which
`gen_loop_body` uses as the loop's dirty mark; the run-reading headers (`emit_for_next`'s run branch, `emit_run_next`) call
`emit_fused_rewind`, which compacts only when the slot holds a save point **and** the mark is set. The one-by-one
`CB_ITER_NEXT_AT` header still passes the save point (fetch and rewind are one callback).
Lazy loop save points (3-14 ⅶ): callers whose header never pushes (`while` whose condition pushed nothing, `range`, number/`str`
runs, `enumerate` over numbers, flat `fixed_list`, char loops) set `loop_lazy`; the loop's `LoopMark` then carries a slot (the fuse
slot, or `%_lsN`) that is set to −1 on entry instead of calling `CB_ARENA_SAVE`. Push sites fill the enclosing lazy slots outer→inner
with `@_ar_lazy_save` (`loop_lazy_saves`, from `mark_loops_dirty` / `note_own_call_before`), and any other `CB_ARENA_SAVE` in the
body writes into slots still at −1 (`loop_note_save`); the latch / fused header read the slot. Handle `for` loops (the one-by-one
`CB_ITER_NEXT_AT` path pushes the element) and `while` loops whose condition pushes keep the eager entry save.
Mark lines carry a tag ` ; lmN` (`LoopMark::tag`); a loop that ends up not rewinding (its body added no push site — e.g. only copies,
whose push count `call_copy_cb` restores) has `gen_loop_body` strip its tagged lines, so no `@_ar_lazy_save` reads a slot that was
never reset to −1.
Let copies in pushing functions (3-14 ⅷ): when the current function is already in `pushing_fns` and the innermost loop rewinds
(`loop_takes_copies`), `copy_for_let` picks `CallSave::Loop` for a callee that does **not** push (any return type): the copy is
counted as a push but `call_copy_cb` sets `unmarked_push` (so `call_cb` uses `note_own_call_before`) and then ors `copied != h`
into the loop marks (`note_pushed_if`) — rounds that only borrowed are not rewound. A pushing callee returning `int` / `float`
keeps its save/rewind: deferring would keep what the callee pushed (Python objects too) alive to the end of the round, unlike the VM
(`gate/ffi/self_rewind.ar`). `save_before_call` passes `CallSave::Loop` through with a `note_push` (the `_fast` path).
`set[int]` adds (3-14 ⅸ): `emit_fast_method` sends `s.add(<int>)` on a receiver typed `set[int]` to `set_add_num(set_h, n)`
(void; the number is not boxed and nothing is pushed, so a loop that only adds needs no per-round rewind). It adds through the same
`method_fast_borrowed` as the VM; a receiver that is not a `set` falls back to the call by name. Other element types keep
`CB_CALL_METHOD_FAST`. Text adds (3-14 ⅹ): `gen_call` first tries `gen_push_text` — `s.add(e)` / `xs.append(e)` on a **local name**
typed `set[str]` / `list[str]` whose argument is slot-friendly (concatenation, numeric `str(..)`, a `str`-returning call; not a literal)
writes `e` into a temporary `str` slot `%_ptN` (`emit_str_into`, i.e. `STR_CONCAT_INTO`) and calls `push_text(h, slot, kind)`,
which moves the text out of the slot (leaving it empty) into the set / list. Field `list`s keep their own path.

**Calls inside a rewinding loop (object_memory_plan.md 3-1 ⅴ ③).** `loop_stack` entries carry a third field: whether the
loop rewinds every round (`pre_pos` reachable, not a typed variant). In such a loop body, a direct call (`call_impl`) to a
pushing callee that returns a handle skips its own `CB_ARENA_SAVE` / `CB_ARENA_COMPACT` and counts one push site instead
(`loop_rewinds_calls`): the callee's temporaries and the result go with the loop's rewind (latch or next fetch), and a result
stored into an outer local is kept through `handle_store_log` like any other handle. The `let self` / `let` copy of such a
call takes no save point either (`CallSave::Loop`, chosen in `copy_for_let`; the copy then counts as a push). Calls that
return `int` / `float` keep their rewind (deferring would turn the caller into a pushing function), and so do calls in
`while` conditions (outside `loop_stack`), typed / `_blk` variants and calls outside loops. `break` / `return` /
`block_return` leave the last round's values until the enclosing rewind.

**Handle runs (copy_alloc_speed_plan.md 7-20).** A `for` (statement or expression) starts with `CB_ITER_BEGIN`
(`iter_begin`, `emit_for_begin`) instead of `iter_from`. For the types that are copied when the loop starts (list / tuple /
str / dict keys / fixed_list — the VM also iterates over that copy) it pushes **every element to the arena** at once
(`push_run`: `fixed_handle` gives `None` / bools / small ints their fixed handles, the rest are written straight into
the arena's spare capacity — list elements by `write_clone`, which clones instances / strs / numbers in place, 7-21)
and writes the address and count of the handle
array (`NativeIter::Run`, alive until `iter_drop`) into a `[2 x i64]` scratch; the header (`emit_for_next`) then reads
`run[i]` per round with no callback. Only when the slot holds a save point (body pushes, nothing kept) does the run path
call `CB_ARENA_COMPACT(0, save)` first. Other iterables (set, generators, `__iter__`) return count -1 and keep the
`CB_ITER_NEXT_AT` path. ⚠ The loop's save point is taken after `CB_ITER_BEGIN`, so the run's slots sit below it and
survive every per-round rewind; they go with the enclosing rewind. ⚠ With no callback at the header, a remembered block
of the loop variable is dropped only because the header's `store i64 %h, ptr %_al_x` matches `finish_block_cache`'s
store pattern — keep that store in that exact form. ⚠ Like `range` loops and `while`, the run path does not look at a
pending error per round: after an error the remaining rounds run, but every callback is a no-op and block fetches
return null, so nothing is written.

### Compound Assignment of Numeric Fields (copy_alloc_speed_plan.md 7-16)

`x.f op= v` on a numeric field of a class *without* raw layout (raw layouts read/write the block directly, 8-3/8-4)
uses `CB_NUM_FIELD_PTR`: after the right-hand side is evaluated, one callback returns the address of the
`i64` / `f64` inside the slot's `Value::Int` / `Value::Float` — only on an IC hit (public field), for an initialized
slot whose mutable flag is set (a `let` field or a frozen instance has it cleared) and whose value matches the field
kind. The generated code loads, applies the op and stores with no call in between. Null → the old path (typed read
with the *same* IC cell, so a miss fills it, then `emit_field_assign`). Only when the receiver is a name (the VM
evaluates a non-name receiver twice) and the op keeps the field's type (`int`: `+ - *` with an `int` rhs; `float`:
`+ - * /`) — `fused_compound_ok` / `emit_fused_num_compound`.

### Remembered Block Addresses (copy_alloc_speed_plan.md 8-5 / 7-13)

Numeric fields of this module's raw-layout classes are read and written at the instance's block address
(`CB_INST_BLOCK` for a handle, `CB_ATTR_BLOCK` for a nested receiver `a.b` without pushing `a.b`).
The address is remembered per function in an alloca and fetched only when the alloca is null:
`%_ip_x` per local variable (8-5) and `%_apN` per (parent variable, attribute) for nested receivers (7-13,
`cacheable_field`). Only a value freshly loaded from the variable's alloca is remembered (`fresh_var_of`).
Sites that need several nested receivers of the same parent variable at once — a `_blk` call's receiver and
arguments (`self.pos.add_scaled(self.vel, dt)`) and a checked nested assignment's target and reads — go through
`emit_block_srcs` (7-18): when any of the group's slots is null, one `CB_ATTR_BLOCKS` call (`attr_blocks`,
`void(i64 parent, i32 n, ptr reqs, ptr out)`) walks the parent once and fills every slot; `reqs` is a DLL constant
`@_abN = [n x { ptr name, i64 len, ptr ic_cell, ptr desc, ptr class_cell }]`, and each entry's result equals
`CB_ATTR_BLOCK` with the same arguments (a miss stays null, so the next site fetches it alone). The same attribute
twice, different parents, or a slot remembered under another class are fetched one by one.
`finish_block_cache` scans the finished body and inserts `store ptr null` after (1) every store to the variable
and (2) **every `call` except `CB_INST_BLOCK` / `CB_ATTR_BLOCK` / `CB_ATTR_BLOCKS` / `CB_ARENA_SAVE` / `@X_blk` /
`@llvm.*`** (`cb_field_of_call`, which reads the callback index from the `getelementptr inbounds %ArCallbacks` line;
unknown callees count as "other"). (2) keeps the nested child alive and current (only calls can replace a parent's
field) and keeps the error guard: the fetch callbacks return null when an error is pending, which sends the code to
the slow path that does nothing — a remembered address used after another call would skip that guard (known_bugs.md
#26). `CB_ARENA_SAVE` only reads the arena length, and a `_blk` body calls nothing and writes only numeric fields of
the blocks it was given (7-19).

**Handing blocks to a callee (7-19).** A `mut self` method whose body remembers `self.<attr>` blocks is emitted as
`@X_pre(<params>, ptr %_pb0, ..)`: the slots for those `(attr, class)` pairs start from the parameters instead of
null (a `; @pre-blocks` marker after the parameter stores is replaced once the slots are known), and `@X_impl`
becomes a one-line wrapper that calls `@X_pre` with null pointers (so `_tl` and every other caller are unchanged).
The list per method (`pre_lists`) is what the previous round of the `generate_llvm_module` fixpoint found
(`pre_found` — it depends only on the callee's own body, so it settles one round later). A direct call `self.m(..)`
— the receiver is the fresh value of `%_al_self` and `m` takes `mut self` (no copy) — loads the caller's slots for
the same pairs right before the call (`call_impl`; an intervening call has already nulled them) and calls `@m_pre`.
Other receivers use `@m_impl`. `native_ir_abi_check.py` checks `_pre` calls too.

**Handing the receiver's own block (object_memory_plan.md 3-1 ⅱ).** A non-generator method of a class with a block
table (`block_readable_class`: raw or slot class; the set is `GenCtx::self_block_fns`, recomputed each round) has a
`_pre` variant even with no child pairs, and its first extra parameter is `ptr %_bps` — the caller's checked block of
the receiver (or null). The entry pre-read of `self` uses it instead of `CB_INST_BLOCK` unless it is null or an error
is pending (`emit_passed_self_block`), and the `; @pre-blocks` marker stores it into `%_ip_self`. Callers pass the
receiver variable's block (the guard's checked block, else `emit_block_ptr`) when the receiver is a fresh local
variable; otherwise null. When a `mut` receiver goes to a `let self` method (`copy_for_let` may copy), the block is passed
through `select i1 (icmp eq i64 %passed, %orig), ptr %blk, ptr null` (3-1 ⅴ ④): a copy is always pushed to a new
handle, so an equal handle means the read-only path passed the same instance. ⚠ Before ④ such calls always passed null
and the callee refetched the block (`CB_INST_BLOCK`), twice per round in k4. Children are still passed only for
`self.m(..)` of a `mut self` method (`PreArgs::children_from_self`).
Such a method also exports `i32 @X_tlb(ptr %args, i32 %_n, ptr %bps, ptr %out)` (3-24 ⅰ, `GenCtx::tlb_wrapper`): the `_tl` argument
loads, then `%bps` goes to `_pre` as the receiver block when it is non-null and its class word (`block::CLASS_OFFSET`)
equals the entry's own cell; otherwise `CB_INST_BLOCK` takes the block from the receiver handle and fills that cell.
The exe registers `_tlb` beside `_tl` (`NativeMethod::tlb`, looked up when the `.arc` is loaded; 0 when the method has none)
and `call_native_entry` uses it with `recv_block` (the receiver's block when nobody holds a write borrow, else null) for
methods called by the VM (`call_native_method_at`, constructions with a compiled `__init__` included) and by
`call_method_common` (the copy's block when a `let self` receiver is copied).
A method with an `int` / `float` parameter also exports `i32 @X_tlv(ptr %args, i32 %_n, ptr %bps, ptr %out)` and the constant
`@X_tlk` (`i64`, 2 bits per parameter: `RAW_ARG_INT` / `RAW_ARG_FLOAT`, else 0 = handle; at most `RAW_ARG_MAX` parameters;
3-24 ⅳ, `raw_arg_kinds` / `raw_arg_loads` in `function.rs`): the same entry as `_tlb` (or, with no receiver block, `_impl`
directly), except that those parameters arrive as the number itself (`f64` bits for `float`), so there is no `CB_TO_INT` /
`CB_TO_FLOAT`. The exe looks up both when loading (`NativeMethod::tlv` / `tlk`; 0 when the method has none), and only the
VM path (`call_native_method_at`) uses them: `raw_entry_ok` checks every numeric position with the callbacks' own rule
(`native_int_of` / `native_float_of`, also used by `ar_to_int` / `ar_to_float`); if one is not a number, the call goes
through `_tl` / `_tlb` and the generated code reports the error as before. `call_method_common` still passes handles.
A `str` parameter received by address (`addr_params` holds `"str"`, now for methods too: 3-24 ⅸ) is `RAW_ARG_STR`: the exe
writes the argument's box address into the args word (`SharedText::head_ptr`, borrowed — the VM's `Value` lives for the call;
`raw_entry_ok` requires a `Value::Str`), and `_tlv` passes handle `0` plus the word's own address `%_a{i}` as the parameter's
slot address `%_bpa{i}` (`pre_tail`; a `_tlv` without a receiver block then calls `_pre`, not `_impl`).
A compiled caller that copies a `let self` receiver hands the copy's block too (3-24 ⅱ, `copy_for_let_with_block`): the
receiver block is taken before the copy, and when the site's `BORROW_OR_COPY` cell already says "copy" (2) and that block is
non-null, the receiver is copied by address (`CB_COPY_LET_SELF` = `deep_copy_value`, the same copy as
`ar_deep_copy`), moved into the arena (`CB_OBJ_GIVE_HANDLE`; the call's rewind drops it as before) and the copy's block goes
to `_pre` — the passed block is a three-way `phi` (no copy / copied by address / the old callback with its `select`). A copy
has the original's class, so it needs no check. ⚠ Before ⅱ the callee refetched the copy's block (`CB_INST_BLOCK`).
Instance arguments other than the receiver pass their blocks too (3-24 ⅲ, `GenCtx::arg_blk_params`): a parameter whose class
has a direct table, that is not `self` and not an address parameter (`addr_params`), and whose var block slot (`%_ip_x`) the
body created in the previous generation round (`arg_blk_found`, recorded by `arg_block_slots`; `$len` variants excluded) adds
`ptr %_bpb{i}` after the `%_bpa` parameters of `_pre`. The callee starts the slot with it at `PRE_BLOCKS_MARK` (null while an
error is pending; an entry pre-read uses it through `emit_passed_block`); `_impl`, `_tlb`, `_own` / `_str` callers without
blocks pass null (`arg_blk_tail`). Callers (`arg_blk_operands`) pass the argument variable's slot block (`emit_block_ptr`)
when the argument is a fresh local variable read, through the same `select` as the receiver when a `let` parameter may
receive a copy. The handle is still passed. ⚠ Before ⅲ the callee fetched it (e.g. `mut other: Box` once per call).

**Inline method guard (3-1 ⅱ).** A guarded call (`emit_method_guard`) to such a method on a fresh local variable first
loads the variable's block and compares word 1 (the class descriptor address) with the guard cell (`CB_METHOD_GUARD`
stores the descriptor address there) and, for `mut self`, the `IMMUTABLE` bit of word 2; on a match it calls the
direct variant without the callback, else it falls back to `CB_METHOD_GUARD`. Var block slots (`%_ip_x`) survive
other calls, under the invariant **"while an error is pending, every var block slot is null"** (known_bugs.md #26,
3-1 ⅵ ②): `finish_block_cache` inserts, right after every call that may push an error (`CallKind::Other`), a read of
the pending error (⚠ until 4-3 ⅰ; now the function leaves at the failing call and no flag is read) and a
`select` that nulls each `%_ip_x` when it is set (registers `%_pfk` / `%_pfn` / `%_pfo` / `%_pfs`); the pinned-loop
seed (`FOR_BLOCK_MARK`) and the entry block (`emit_passed_self_block`) also store null while an error is pending. A
use then only checks `slot == null` and refetches (`CB_INST_BLOCK` returns null while an error is pending). Before
ⅵ ② each use read the flag (90 reads in `sim_core`, per use rather than per call).

**Pinned loop variables (3-1 ⅱ ⑤).** `for x in <list[C]>` where `C` has a block table and the body uses `x` only as
`x.attr` (read / write target) or as the receiver `x.m(..)` — no bare `x`, no rebinding, not mentioned in nested
definitions (`pinned::uses_only_members`), and every compiled `C.m` it calls is in `GenCtx::pinned_safe` (methods that
use `self` the same way, a fixpoint over `self.m2(..)`; methods that are not compiled are fine — the VM copies the
receiver) — enters through `iter_begin_pinned` (`stmt.rs::pinned_loop_class`, 4-word `out`). For an address
store (`list[C]`, 3-1 ⅲ ④) the callback **shares** the list's run (`ObjRun` → the `repr(C)` head `ObjBuf`, shared as `ObjShare`; a write to the list
copies the run first, `ObjRun::unique`) after checking only the first element (which fills the loop's cell); for a
`Value` store it snapshots the elements when all match the table. Either way the iterator is
`NativeIter::Pinned(ObjShare)` (`InstRef` is `repr(transparent)`, so the run is an array of block addresses)
and the callback hands out a **pinned slot**
(`native_api/arena_store.rs`: handles `PINNED_BASE + k`, outside the arena `Vec`, never truncated or moved by
`compact_kept`, slot = number of `Pinned` iterators below it, 64 slots). The slot's value is an unowned
`Value::Instance` alias; each round the generated code writes the element's block address into the alias's `InstRef`
(`out[2]`), sets `x` to the slot handle (`out[3]`) and seeds `%_ip_x` with the block (`; @for-block` marker, replaced
in `finish_block_cache`) — but only if the block's word 1 equals the loop's cell and word 0's write-borrow bit is clear;
otherwise `%_ip_x` starts empty and the uses refetch through `CB_INST_BLOCK`. Otherwise (`out[2] == 0`) the run is the usual handle run. ⚠ The slot handle must never
outlive the loop (the alias may dangle afterwards) — that is what the use restriction guarantees. `Arena::get_mut`
refuses pinned handles (debug assert).

**Typed list stores (3-1 ⅲ).** `ListData` keeps `list[float]` / `list[int]` as `f64` / `i64` runs and lists whose element
type is a named type (class, trait…) as an address run (`Store::Obj(Vec<InstRef>)`, `ListElemKind::Obj`; a non-instance
written into it widens it to `Value`s). The kind comes from the type checker (`ElemKindCell` on `Expr::List` / the
comprehension `ForExpr`). Generated code passes it to `make_seq_of` (`make_seq`'s arguments plus the kind) for
typed list literals, typed empty `[]` and comprehension accumulators (`GenCtx::call_make_seq` / `empty_list_of`);
untyped lists, tuples and sets still use `make_seq` / `make_list`.

**Construction results as values (3-1 ⅳ ①).** `GenCtx::built_regs` holds the registers that are the result of a class
construction (`CB_CONSTRUCT_IC` / `CB_CONSTRUCT` / `CB_CONSTRUCT_ARGS(_BUILT)` and `emit_direct_construct`). `xs.append(C(..))`
passes 2 to `CB_LIST_PUSH` (1 = merely fresh), and a construction with such an argument calls
`construct_args_built` (`construct_args`'s arguments plus a mask, bit i = argument i). The callbacks skip the deep "shared?" walk
(`is_unshared`) of the stored value when `Interpreter::is_fresh_construct_unshared` holds — one outer reference, and a class
whose synthesized `__init__` stores directly (`AutoInitPlan::fresh_unshared`: every store copies a shared value, so nothing
inside is shared). `__copy__` and un-freezing still run (`copy_value_held_known`). Older exes read `2` as `1`.

**Slot classes built in generated code (3-1 ⅳ ②).** `emit_slot_construct` (`expr/calls.rs`) builds a slot-layout class
(`slot_classes`) with a synthesized `__init__` (`StaticSlotClass::auto_init`): `CB_NEW_INSTANCE` (for slot classes it
also sets the plan's per-slot mutability bits, `Interpreter::new_direct_instance`), then `init_slots` stores the
arguments generated code does not write (strings, lists, dicts, bools, variables — `Interpreter::store_auto_rest`, the
synthesized `__init__` rules; returns 0 without storing anything when the class/plan does not fit or an argument may
`__cast__`), then generated code writes `float` / `int` arguments and **moves** children it has just built itself
(`built_blocks`: the child's block address, null if the child took its slow path; same declared class, no `__copy__`) into the
address slots, adding 1 to the child's count inline (the arena's reference is released at the next compaction), and ORs the
init bits. Any miss before `init_slots` stored anything falls back to `CB_CONSTRUCT_ARGS(_BUILT)` with the same cell.

**`list` / `str` slots passed by address (3-1 ⅴ ①).** For `x.f` where `x` is a name and `f` a `list` / `str` slot of a
slot-layout class (`ref_slot_field`), `gen_ref_slot_read` (`expr/fields.rs`) evaluates `x`, takes its block
(`emit_block_ptr`) and, if the slot's init bit is set, yields the slot's address instead of pushing the value into the arena
(`emit_ref_slot_addr`: `(ptr addr | null, i64 handle | 0)`; on a miss it reads with `CB_GET_ATTR_IC` as before). The consumers
take both and use the handle only when the address is null: `x.f.append(<num>)` → `list_push_num_at`,
`x.f.append(<value>)` → 135 `list_push_at` (clones the list ref first: `__copy__` may run user code), `for e in x.f` over
`list[int]` / `list[float]` → 136 `iter_begin_num_at`, and a concatenation part (also `str(x.f)` from an f-string) → part kind
4 (`ArTextPart::a` = the `SharedText` slot) with `str_concat_at` (the same function as `str_concat`; a separate entry only so
that older exes refuse the `.arc`). The callback reads the slot when it runs, so a concatenation passes a slot only when every
later leaf is inert (`concat_leaf_inert`: literals, names, declared fields of unguarded receivers, builtin `str` / `format` of
them); `self.name + self.rename(..)` reads `self.name` first as before. Not used in `_blk` bodies or for Python attribute reads.
A `for` over such a `list` slot enters by address too (3-1 ⅴ ②, `emit_for_begin`'s `slot`): `iter_begin_pinned_at`
(`iter_begin_pinned`'s pinned entry; when it cannot pin it takes `iter_begin_at`'s path) and `iter_begin_at` (`iter_begin`). Unpacking `for`s
and comprehensions still read the field.

**Owned / borrowed addresses (object_memory_plan.md 3-9, `llvm_codegen/owned.rs`, D-8's wrapping stage).** The skeleton for
generated code holding objects (instances, `list` / `dict` / `set`, string boxes) by the address of their reference-count word
(`value/owned_addr.rs`: `HeapKind` codes, rebuilding Rust references from an address). `Addr` = register + `Own::Owned` (holds
one count) / `Own::Borrowed` (counts nothing) + static `ObjTy`. **Only `emit_rc` emits count changes**: a relaxed load, the
fast path when the word is not shared, alive and below the limit (retain: count ≥ 1, release: count ≥ 2), else `obj_rc_slow`
`obj_rc_slow(p, kind, ±1)` (shared → atomic, last reference → free, freed-poison → abort). Owned locals live in `OwnedSlot`s
(`%_owN`, null at entry), released and nulled at the end of their statement list (`gen_stmts`) and on every exit: `return` /
`break` / `continue` / `block_return` (via `emit_finallys`' third argument, `loop_owned_depth`, `BlockCtx::owned_depth`), the
jump to `except` (`TryCtx::owned`) and the error return (`emit_fn_return_after_error`). Conversions: `obj_to_handle`
(pushes to the arena) and `handle_obj` (borrows; null for another kind). ⚠ In 3-9 nothing makes addresses unless the
module is compiled with `AR_OWNED_ADDR_TEST=1` (`let` / `mut` bindings are then also held in a slot and round-tripped);
without it the IR is unchanged (`scripts/compare_native_ir.ps1`). Checked by `owned_tests/` (`mod.rs`) (every path to `ret` nulls the
slots) and `scripts/obj_census.ps1 -OwnedTest`. A `str` address has no handle until D-11 (no length).

**Children built without the arena (3-10 ⅰ, `expr/calls.rs` + `owned.rs`).** In `Body(.., Vec3(..), ..)` where the argument goes into an
instance slot of the declared class, `mark_owned_children` marks the child call (`owned_build_for`), and the child is built by
`alloc_instance` as an owned address in a nameless temporary `OwnedSlot` (`owned_built` maps the result register → (block, slot); the
register is 0 on that path). The parent moves the reference into its slot (no +1, slot nulled); a nested owned parent stores its rest
with `init_slots_at`. Any other consumer first calls `settle_owned` (`obj_give_handle` moves the reference into the
arena). An exit between building and moving releases through the slot. Modules without this shape keep byte-identical IR (numbering order
is preserved on purpose). Measured: no speed change on k5.

**Locals held by address (3-10 ⅱ, `owned_locals.rs`).** At each function start `addr_local_candidates(params, body)` scans the body
(stmt/expr walkers, nested frames included) for `let p = C(..)` / `mut p = C(..)` (positional args, `C` block-readable) declared once,
whose every other occurrence is `p.f` / `p.f = v` / `p.f op= v` with `f` a number field readable from the block (no bare use, no
assignment / `freeze`, no use in a nested `fn` / `gen` / `async`; `let` skips classes in `freeze_hook_classes`). `gen_addr_local_decl`
marks the constructor (`owned_build_for`); if it was built owned, the block moves from the temporary slot into a slot named `p`, the
variable's `alloca i64` gets the result register (0 on the fast path, the handle on the old path) and `addr_locals[p]` is set.
Field reads / writes / compound assignments use `BlockSrc::Owned { p, h }` (`block_src_handle` → `owned_inst_handle`: `obj_to_handle` when
`p` is non-null, else `h`). Any other read of `p` (`gen_expr` of the name) also goes through `addr_local_handle` (safety net). `let`
does not freeze the instance (unobservable: only number fields are read). Not active in typed / `_blk` variants.
Rebinding (3-17): the candidate scan (`allow_rebinds`) keeps a `mut` name rebound as `p = C(..)` / `p = f(..)` / `p = x.m(..)` when every
rebinding yields a fresh value of the declared class (constructor, owned-returning function or method with a known receiver class).
`gen_addr_local_rebind` evaluates the value first, moves the new block into the slot (variable 0, or the handle with a null slot on the
old path), releases the old block and clears the child-block slots (ⅵ). Parameter scans still treat an assigned name as `bad`.

**`let` parameters received by address (3-10 ⅲ, `owned_locals.rs`).** `GenCtx::addr_params[fn]` holds, per parameter, the class of a
`let` non-`self` parameter that `addr_param_class` accepts: a block-readable class that is in neither `copy_hook_classes` (a temporary
passed to a `let` parameter is copied, and `__copy__` observes it) nor `freeze_hook_classes`, the parameter is `param_prereadable`,
and every field the body reads (`param_field_uses`) is a number readable from the block. Such a function's `_pre` variant gets one
extra `ptr %_bpa{i}` per such parameter, after `[%_bps][%_pb{k}..]`; `_impl` (and method / VM callers) pass null. The entry preread
uses `emit_passed_param_block` (the passed block if non-null, else `INST_BLOCK(h)`) and reads through `BlockSrc::Owned`, so the
old path makes a handle from the block when the handle is 0. Callers: a direct call of a module function (`gen_module_fn_call`, also
from `len(..)` and the early branch in `gen_call`) passes, for such a parameter, the block of a constructor argument of that class
(built owned, its temporary slot released right after the call — `release_temp_owned`; the slot's store also releases the previous
block, so a missed release only delays it) or of a `let` address-held local (`addr_local_candidates` accepts a bare positional
argument only when it is `let` and `addr_params[callee][i]` is its class). `mut` locals are copied as before. Measured (7730U):
passing `P(..)` 104→46 ns, passing a `let` local 4.7→3.0 ns; kernels unchanged.

**Return values handed over by address (3-10 ⅳ, `owned_returns.rs`).** A free function whose return annotation is a block-readable
class `C`, whose every `return` (same frame, block expressions included) is a positional `C(..)`, and which has no `try`
(`owned_ret_class` → `GenCtx::owned_ret_fns`) has its body emitted as `@f_own` returning `{ ptr, i64 }` (owned block, handle):
`return C(..)` builds the instance owned (3-10 ⅰ) and moves the block out of its temporary slot (`gen_owned_return`: slot forgotten,
nulled); every other `ret` (end of body, error exits) goes through `ret_handle`, which returns `(null, val)` while `own_ret` is set.
`@f_impl` (and `@f_pre` when the function has address parameters) become wrappers (`own_settle_wrapper`) that call `@f_own` and turn a
non-null block into a handle with `obj_give_handle`. Callers mark the call like a constructor (`owned_build_for` on the `func` expression):
`let p = f(..)` / `mut p = f(..)` address-held locals (`addr_local_candidates` maps `f` to its class) and arguments to address
parameters (`gen_module_fn_args`). `gen_call_expr` then calls `gen_module_fn_call_owned` → `call_own`, which calls `@f_own`, rewinds /
checks errors like `call_impl`, puts the block into a temporary slot and registers the result in `owned_built` / `built_blocks`.
The "all returns are fresh constructions" rule matters: a `mut p = f(..)` bound without a copy must never alias a shared value.
`return f(..)` (chaining) and methods are not covered. Measured (7730U): `let p = mk(i)` per iteration 66→44–50 ns.

**Discarded constructions (object_memory_plan.md 3-21 ⅰ, `owned_returns.rs`).** An expression statement whose value is unused and which is
a construction of a class of this module or a call of an owned-returning function (`owned_call_of`; a bare name must not be a local) is
emitted by `gen_discarded_expr`: it marks the call (`owned_build_for`), and if the result came out in `owned_built`, releases the temporary
slot at the end of the statement. Nothing is pushed on the arena, so a loop of `Item(i)` needs no per-round rewind either.

**`str` fields written by address (3-21 ⅲ, `str_fields.rs`).** `obj.f = <concatenation>` and `obj.f += <str>` (`obj` a name that is not an
address-held local, `f` a `mut` `SlotKind::Str` slot of a slot class) evaluate the concatenation parts first, then the receiver, take its
block (`emit_block_ptr`) and check it like `emit_direct_write` (immutable flag, the slot's init bit, borrow). The fast path passes the field
itself as the slot of `str_concat_into`; for `+=` and `obj.f = obj.f + <inert leaves>` the first part is the field, so a box
held only by the field is appended in place. The slow path is the old `CB_STR_CONCAT(_AT)` + `CB_ASSIGN_ATTR(_FRESH)`. Literal-only values
keep `MAKE_STR_IC` (it reuses the box). Receivers typed only by annotation (`guarded`) are included (3-21 ⅴ): `CB_INST_BLOCK`
checks the class descriptor and returns null on a mismatch, which takes the slow path.

**`list[str]` loops over element boxes (3-21 ⅳ, `str_views.rs`).** `for x in xs` (`xs: list[str]`, `x` not yet a name in the function) whose
body uses `x` only in the string-view forms (`len(x)`, literal comparisons, `int(x)`, concatenation leaves, `s += x`) enters through `iter_begin_num`
/ 136 with kind `ITER_KIND_STR` (`value::list_data`): the runtime clones each element's `SharedText` into `NativeIter::Texts` (no arena) and
returns the run of box addresses; each round copies the next address into a borrowed slot registered in `str_slots` (`emit_str_elem_loop`),
so the `str`-local paths read it. A `raise e` / `return e` that runs at most once per loop entry (not inside a `try` in the body) may read
`x` as a value through the safety net (`str_slot_handle`); this exemption also applies to character loops. A non-`str` element is a `TypeError`.

**`len(x)` calls a compiled `__len__` directly (3-21 ⅶ, `expr/len_of.rs` `gen_dunder_len`).** When `receiver_class(x)` is a class of this
module whose `__len__` is a direct callee taking `let self` and returning `int`, `len(x)` calls it like `x.__len__()` (receiver block
passed; a receiver typed only by annotation goes through `emit_method_guard` and falls back to `CB_LEN`). A `mut self` `__len__` keeps
`CB_LEN`. The builtin `len` only calls `__len__` and checks for `int` (`Interpreter::len_of`), so the value is the same.

**Numbers written into tagged fields by address (3-21 ⅷ, `context.rs` `tagged_write_slot` / `emit_tagged_write`).** `obj.f = v` where `f`
is a `mut` tagged slot (`SlotKind::Val`: `Any`, a Union …) of a slot class and `v` is an `int` / `float` / bool / `None` that the declared
type accepts: after the checks of `emit_direct_write` (block, initialized, not frozen, not borrowed) the code reads the old two words,
writes the tag (`value::tagged_tag`) and the body, and drops an old pointer / boxed value through `DROP_TAGGED(tag,
body)` (`value::drop_tagged_parts`) after the new value is in place. Values are stored as they are (`store_field` does not promote).

**Fresh objects moved into tagged fields (3-21 ⅸ, `tagged_stores.rs` `gen_tagged_obj_store`).** `obj.f = C(..)` (a construction with
positional arguments only, or a call in `owned_ret_fns`; `C` a slot or raw-layout class without `__copy__`) and `obj.f = <concatenation>`,
where `f` is a `mut` tagged slot whose declared type accepts exactly that type (`tagged_slot_accepting`: `Any`, or a Union containing it).
The value is built off the arena first (`owned_build_for` / a temporary `str` slot filled by `CB_STR_CONCAT_INTO(_H)`), then the receiver
is read (address-held `mut` local, address-received `mut` parameter, or any other name through `emit_block_ptr`). `emit_child_move_paths`
with `MoveInto::Tagged(tag)` checks the block like the child-field move (initialized, not frozen, no borrow, **not shared**:
`emit_unshared_free`) and `emit_tagged_swap` writes tag + address and drops the old value via `DROP_TAGGED`. The slow path gives the value
to the arena and uses `CB_ASSIGN_ATTR_FRESH`. The `str`-field path of 3-21 ⅲ uses the same shared check since ⅸ (a shared parent must
mark the stored value, which only the old path does).

**String literals written by address (3-21 ⅹ, `str_locals.rs` `emit_str_lit_into`).** A literal bound to an address-held `str` local
(`mut s = "idle"`, `s = ".."`), stored into a `str` field (`str_fields.rs` `gen_str_field_lit`, same checks as 3-21 ⅲ) or into a tagged
field (`tagged_stores.rs`, through a temporary slot) calls `@_ar_str_lit_into(slot, cell, bytes, len)` (`heap_ops.rs`,
3-22 ⅴ): it allocates an exact box with `@_rt_malloc`, copies the bytes, stores it into the slot and releases
the old value (`@_ar_text_release`). A box is made per write (the generated code's reference counts cannot cross threads; a string's
identity is not observable, `id()` hashes the contents). With a null allocator (debug / `obj_census`) or a failed allocation it calls
`STR_LIT_INTO(slot, cell, bytes, len)`, which keeps one box per call site and thread (`STR_LITS`, indexed by
`site_index(cell)`). Slow paths keep `CB_MAKE_STR_IC`.

**Constructions write tagged slots by address (3-21 ⅺ, `expr/calls.rs` `emit_slot_construct`).** A constructor argument bound for a
tagged field (`Any` / `Union[..]`, `SlotKind::Val`) whose declared type accepts the value's own type (`tagged_field_accepts`; `mut` not
required, construction also fills `let` fields) is written in generated code instead of going to `CB_INIT_SLOTS(_AT)`: numbers, bools
and `None` as tag + body word (`emit_tagged_scalar_body`, shared with 3-21 ⅷ; a `Ty::Bool` value is an `i1`), a `str` built into a
temporary slot as tag `STR` + box pointer, a freshly built child as tag `INST` + block pointer (`mark_owned_children` builds such
children without the arena). Literal arguments for `str` fields and str-accepting tagged fields go through `STR_LIT_INTO`
(`str_construct_arg`).

**Container literals into tagged slots (3-21 ⅻ, `tagged_stores.rs` `gen_tagged_container_store`).** `obj.f = [..]` / `(..)` / `{..}` whose
parts are numbers, bools, `None` or `str` literals, into a tagged field accepting the literal's type (`Any`; else the type built from
the parts by `container_literal_ty`, inside a Union or equal to the field's own type such as `tuple[int, str]`): parts are evaluated
first, then, if the parent slot is writable (`emit_slot_writable_branch`, the 3-10 ⅸ conditions), `str` literals go into temporary
slots through `STR_LIT_INTO` and `TAGGED_OF(out, kind, parts, n, elem)` builds the container (same packing as
`ar_make_seq_of` / `ar_make_dict_of`) into a 2-word temporary that generated code swaps into the field (`DROP_TAGGED` for the old
value). Otherwise the evaluated parts build a handle container (`make_seq` / `make_dict`) for the old store.

**Concatenations translated to machine code (3-22 ⅰ, D-24, `text_ops.rs`).** A concatenation into a `str` slot or field whose parts have no
handle (constants, `int`, `str` slots/fields; `GenCtx::call_concat_into`) calls the module's own `@_ar_concat_into(slot, parts, n)` instead
of runtime entry `str_concat_into`: it counts the lengths (`@_ar_int_len`), grows the box in place when the first part is the slot itself, its reference
count is 1, no task is live and the spare capacity is enough, and otherwise writes a new box from runtime entry `text_alloc`
`TEXT_ALLOC(capacity)` (spare room by `roomy_capacity` when the first part is a `str`, exact otherwise; a zero-length addition shares the
head box) and releases the old value (`OBJ_RC_SLOW` for the last reference). Pending errors, `float` / handle parts, empty boxes and
capacities over 4 GiB fall back to `STR_CONCAT_INTO`. Boxes are made and freed by `@_ar_text_new` / `@_ar_text_drop`
(3-23 ⅰ, below).

**Boxes allocated with the exe's mimalloc directly (3-23 ⅰ, D-25, `text_ops.rs`).** The runtime entries `obj_malloc` / `obj_free` hold the exe's `mi_malloc` /
`mi_free` (`alloc::OBJ_ALLOC_FNS`; null in debug and `obj_census` builds, where `POISON_ON` needs the Rust path). `ar_init_runtime` copies
them into `@_rt_malloc` / `@_rt_free`. `@_ar_text_new(cap)` calls `@_rt_malloc` and writes the head (refs 1, used 0, capacity), falling back
to `TEXT_ALLOC` when the pointer is null or the allocation fails. Releasing a `str` box on the slow path of `GenCtx::emit_rc` (and in
`@_ar_concat_into`) calls `@_ar_text_drop(box)`: a word of exactly 1 (last reference, not shared) is freed with `@_rt_free`, anything else
goes to `OBJ_RC_SLOW`. The exe's boxes come from the same `mi_malloc` (`alloc.rs`), so either side may free the other's boxes.
⚠ The process heap (`HeapAlloc`, the first form of option 2) was measured and dropped: compiled k5 took 2.1× as long.
Instances made from a descriptor (3-23 ⅱ, `heap_ops.rs`, `GenCtx::call_inst_new`) call `@_ar_inst_new(desc, checked, mut_bits, words,
slots, ext, flags, descs)` instead of runtime entry `alloc_instance_desc`: when the site's checked cell holds the descriptor and no error is pending, it takes
[ext words][prefix][block] from `@_rt_malloc` and writes what `InstanceData::new_from_desc` writes (prefix offsets from
`value::prefix_layout`); a null allocator or failed allocation goes to `alloc_instance_desc`, a miss returns null (the caller falls back to `alloc_instance`).
Releasing an instance on the slow path of `GenCtx::emit_rc` (3-23 ⅲ) calls `@_ar_inst_drop(block)`: when the word is exactly 1, `@_rt_free`
is set, the prefix class is null (made from a descriptor) and every initialized slot is a number, `str`, instance, or a tagged slot holding a
number / `None` / `str` / instance, it releases the children in declaration order (`@_ar_text_release` / `@_ar_inst_release`, recursing)
and frees [ext words][prefix][block] with `@_rt_free`; anything else (a prefix class, shared) goes to `obj_rc_slow` untouched (list / dict
slots and boxed tags are handled since 3-23 ⅳ, below).
The old value of a tagged slot (every `DROP_TAGGED` site, 3-22 ⅳ) is released by `@_ar_tagged_drop(tag, body)`
(`GenCtx::emit_drop_tagged`): a `str` tag goes to `@_ar_text_release`, an instance tag to `@_ar_inst_release`, other tags (list / dict /
boxed) to `drop_tagged`.
Lists (3-23 ⅳ): the slow path of `GenCtx::emit_rc` for a list calls `@_ar_list_drop(block)`, which frees the element buffer (when the
capacity is not 0) and the block with `@_rt_free` when the word is exactly 1 and the element tag is `LIST_TAG_F64` / `LIST_TAG_I64`;
object elements, shared lists and a null `@_rt_free` go to entry OBJ_RC_SLOW. `@_ar_list_release` / `@_ar_dict_release` (fast decrement,
else `@_ar_list_drop` / OBJ_RC_SLOW) release list / dict children in `@_ar_inst_drop` (list / dict slots, tagged slots holding a list /
dict; a boxed tag goes to `drop_tagged`) and in `@_ar_tagged_drop`.
Number lists are allocated in IR too (3-23 ⅴ): `GenCtx::call_list_new` emits `@_ar_list_new(tag, cap, pf)` for `list[float]` /
`list[int]` (other element kinds call `CB_ALLOC_LIST` directly). Unless an error is pending it takes the block
(`list_block::SIZE`) and, for a non-zero capacity, the buffer (cap × 8) from `@_rt_malloc`, and writes word 1, the list descriptor
(`@_rt_list_desc`, which `ar_init_runtime` gets once from `list_desc`), the element tag, the buffer, length 0 and the
capacity — what `SharedColl::from_data` + `NumVec::with_capacity` write, so the exe may free or grow it. A null allocator or a failed
allocation goes to `alloc_list`. Callers: the address-held number list local (`gen_addr_list_decl`) and a number-only `list` literal stored into
a tagged field (`gen_tagged_container_store` → `emit_num_list_into`, which writes the elements and the length itself; other containers keep
`CB_TAGGED_OF`).

**Runtime data fields copied at load (3-22 ⅱ, `RT_DATA_GLOBALS`).** `ar_init_runtime` copies the addresses in the data entries
(`live_tasks`, `copy_hooks`, `obj_malloc`, `obj_free`) into module globals (`@_rt_live_tasks`, `@_rt_copy_hooks`, ..); `GenCtx::load_cb_data` reads through them, so bodies never index the table for data.

**`int(<str>)` in machine code (3-22 ⅲ, `text_ops.rs` `@_ar_int_of_text`).** `int(s)` on a text view (`str_views.rs`,
`GenCtx::call_int_of_text`) trims ASCII whitespace, reads an optional sign and decimal digits into an `i64` (counting on the negative
side, overflow-checked), and falls back to `INT_OF_TEXT` — which builds the `ValueError` — for anything else
(empty, other characters, overflow, a non-ASCII byte at a trimmed edge, which Rust's `trim` may remove).

**Constructions appended by address (3-10 ⅴ, `expr/methods.rs`).** `xs.append(C(..))` / `x.f.append(C(..))` / `xs.append(f(..))` where the
receiver's static type is `list[C]` (`NamedInstance` equal to the constructed class, `C` not in `copy_hook_classes`; `f` in `owned_ret_fns`
with class `C`) — `mark_owned_append` marks the argument call before `gen_call` evaluates it, and `gen_call` keeps the result out of
`settle_owned_args` (`held`). The `append` sites (`emit_slot_list_append` for a `list` slot, `emit_fast_method` otherwise) see the register in
`owned_built` and call `emit_list_push_owned`: block non-null → null the temporary slot, then `list_push_owned(slot | null, list
handle, block)` (takes the reference: `owned_addr::take_value`, then the same store as `list_push` / `list_push_at` with "built" = 2 —
`push_value_into`); block null (old path) → `list_push` / `list_push_at` with the handle and 2. The slot is nulled before the call on both paths (the
callback consumes the reference even when an error is pending). The receiver is still evaluated after the argument, so an error there
(`xss[n].append(P(..))` → `IndexError`) releases the block through the slot. `list[Any]` receivers and `__copy__` classes keep the old path.

**Child number fields by address (3-10 ⅵ, `owned_locals.rs` + `BlockSrc::OwnedField`).** Address-held locals (ⅱ) and address `let`
parameters (ⅲ) may also be used as `p.c.f` (`c` an instance slot of a slot class — `child_field_class` — and `f` a block-readable number
field of the child's class; the scan records `(name, attr, Some(sub))`). Reads / writes / compound assignments use
`BlockSrc::OwnedField { p, h, attr, pclass, cache }`: the child's block is read from the parent's slot (`emit_child_block_at`: init bit +
the child's word 1 against the class cell); on a miss the parent becomes a handle (`owned_inst_handle`) for `CB_ATTR_BLOCK` /
`CB_GET_ATTR_IC`, inside a fallback region (otherwise the callee counts as "pushes" and its callers wrap every call in
`CB_ARENA_SAVE` / `CB_ARENA_COMPACT` — measured 0.85x before the fix). The child's block is cached per (name, slot) in `%_cbN`
(`child_block_slot`): a child cannot change during the function (`p.c = ..` disqualifies the local, a `let` parameter is immutable);
locals null their cache at the declaration (`addr_local_children`, a loop re-creates the instance). A parameter is added only when the
old rule rejected it and the path rule accepts it (`param_paths_readable`), so existing IR is unchanged; its block is fetched at entry into
`addr_param_blocks`, which also backs a safety net for any other read of the name. Measured (7730U): 1.54x for a per-iteration local,
1.78x for passing a `let` local to a function reading its children.

**`mut` parameters by address (3-10 ⅶ, `owned_locals.rs` + `BlockSrc::Gated`).** A `mut` parameter used only as `p.f` / `p.c.f` (reads,
writes, compound assignments; class without `__copy__`; no rebinding of the name — `mut_addr_param_class`) also gets `%_bpa{i}`; callers
pass the block of a `mut` address-held local (shared, not copied — `mut_addr_params`, and ⅱ's candidate rule accepts such arguments) or of
a fresh construction. At entry the callee takes the block (passed or `CB_INST_BLOCK`) and seeds the variable's block slot `%_ip_p` with it
(null when an error is already pending); every access loads `%_ip_p`, which `finish_block_cache` nulls after any call that left an error
pending, so writes after an error go to the old path and do nothing (the object is shared with the caller — known_bugs.md #26).
`BlockSrc::Gated { p, real, h }` keeps the fast-path block apart from the block a miss turns into a handle; `OwnedField` gained `real` for the
same reason. Children are cached in `ap_vars` slots (dropped after other calls, which may replace a child). `addr_param_blocks` now also
holds the parameter's class: `param_classes` omits classes without number fields. Measured (7730U): passing a `mut` local 8.2x, a
VM-passed `mut` parameter updating children in a loop 12.9x, `h.v.x = 0.0 - h.v.x` (formerly 7-17 ②) 0.98x.

**Receivers of block variants by address (3-10 ⅷ, `owned_locals.rs` + `blk.rs`).** The scan records `p.m(..)` (positional) as a call
(`Scan::calls`); an address-held local or address parameter may be such a receiver when `m` has a `_blk` variant in this round's `blk_ok`,
takes the receiver as its class's block or flat read (a `let` receiver cannot call a `mut self` method), its other parameters are numbers
and the arguments have a numeric shape (`blk_receiver_ok`, `numeric_shape`; the real check is still `numeric_leaf` at the call). In
`emit_blk_method_call` such a receiver's block is used directly (`owned_receiver_block` → (fast block, real block, handle); a `mut`
parameter reads ⅶ's `%_ip_p`); the slow path first turns the real block into a handle (`owned_inst_handle`) because the cell-filling reads
need one (passing 0 made `recv.c` read `None`). Measured (7730U): per-iteration local receiver 1.42x, VM-passed `mut` parameter receiver
1.64x.

**Fresh children stored by address (3-10 ⅸ, `owned_stores.rs`).** `p.c = C(..)` where `p` is a `mut` address-held local (ⅱ) or a `mut`
address parameter (ⅶ), `c` a `mut` instance slot of a slot class (`child_field_class`) and the value a positional construction of the
slot's declared class (no `__copy__`) or a call of a function returning it by owned address (ⅳ). The scan records it in `Scan::stores`;
`store_use_ok` accepts it for `mut` names (`child_store_ok`) and still accepts `p.x = f(..)` into a number field (the scan cannot tell the
two apart). `gen_owned_child_store` builds the child owned (`owned_build_for`), then: fast path when the parent block is non-null (local:
its owned slot; parameter: `%_ip_p`, null after an error), the child was built by address, the parent is not frozen and the slot's init bit
is set, and word 0 has no WRITE / SHARED / READ bits → swap the slot's pointer (the child's reference moves in), null the temp slot,
`emit_rc(old, -1)` (the last reference goes through `CB_OBJ_RC_SLOW`). Otherwise `settle_owned` + `CB_ASSIGN_ATTR_FRESH` on the parent's
handle inside a fallback region (a shared parent needs `InstWriteGuard` to mark the stored value). The child caches are updated after the
store — new child on the fast path, null on the slow path (`child_block_slots` for locals, `ap_vars` via `mut_param_child_slot` for
parameters, created if missing so later reads share it) — and a direct call that passes a `mut` address-held local nulls that local's
child slots (`passed_mut_locals` / `forget_passed_children`: the callee may now replace a child). Storing a variable (`p.c = q`) still
copies through the old path. Measured (7730U): `m_store_temp_field` 117 → 43 ns, a local replacing and reading its child 3.25x.

**Returning calls by owned address (3-10 ⅹ, `owned_returns.rs`).** ⅳ's rule "every `return` is `C(..)`" now also accepts
`return g(..)` (positional) when `g` returns `C` by owned address too: `owned_ret_shape` collects the candidates and the names their
returns call, `owned_ret_fixpoint` drops functions calling a non-candidate until stable (greatest fixpoint, so recursion stays).
`gen_owned_return` marks `g(..)` for `owned_build_for`, so it calls `@g_own` and moves the returned address on. A `return` calling a name
the body declares (parameter, local, nested `fn`) disqualifies the function: a function value may return a shared object, and callers
hold `_own` results without copying. Methods still return handles. Measured (7730U): `let p = again(i)` with `again` = `return mk(i)`
80 → 48 ns.

**Variable values copied into fields by address (3-10 ⅺ, `owned_stores.rs`).** `p.c = q` with `p` as in ⅸ and `q` a `mut` address-held
local or `mut` address parameter of exactly the slot's class: `copy_for_store` takes `q`'s block and returns an owned address of
the VM's store copy (`Interpreter::store_copy`, no interpreter state — census kind Runtime); the copy then goes through ⅸ's fast path
(`emit_child_move_paths`, shared). Slow path: a made copy goes to the arena (`CB_OBJ_GIVE_HANDLE`) and is stored with
`CB_ASSIGN_ATTR_FRESH`; no copy (old-path `q`, pending error) stores `q`'s handle with the copying `CB_ASSIGN_ATTR_IC`. The scan records
`Scan::var_stores` and does not disqualify `q`. ⚠ `let` sources are excluded: the VM's copy keeps the frozen flag (`let q = V(..);
b.pos = q; b.pos.x = 5.0` raises), but address-held `let` values are never frozen, so a `let` name used as a store source stays a
frozen handle. ⚠ Stores into `self.c` keep `q` on the old path (`self` is never held by address, so addressing `q` only adds a
conversion). Measured (7730U): `b.pos = q` per iteration 134 → 37 ns.

**Methods returning by owned address (3-10 ⅻ, `owned_returns.rs` + `expr/direct_calls.rs`).** Methods are owned-return candidates too
(`owned_ret_shape(.., cls)`; `return self.m(..)` becomes the symbol `C__m` in the fixpoint unless the body rebinds `self`). Marking
sites share one test, `owned_call_of` (construction, owned free function, or `x.m(..)` whose receiver needs no guard: `self` or an
annotated parameter — a guarded receiver's by-name fallback may return a shared value). A marked unguarded method call sets
`own_call = Some(sym)`; `call_impl` then calls `@sym_own` with the `_pre` / `_impl` arguments (plus nulls for the `_pre`-only address
parameters when it would call `_impl`; `%_pbN` exist only on `mut self` methods) and returns the result in the construction shape
(`call_own_with`). The scan records `let p = x.m(..)` in `Scan::method_ctors`. Method arguments: for an unguarded direct call of a
handle-returning method with address parameters, `gen_call` first tries `gen_addr_method_call`, which evaluates the arguments like a free
function call (`gen_addr_call_args(sym, args, 1)` — parameter index = argument index + 1) and hands `method_arg_blocks` to
`emit_direct_method_call_typed` (no copy for those operands; `PreArgs::param_blocks` is per parameter, `self` first). The scan records
such arguments in `Scan::margs` (`method_arg_class`). Not yet: `p.c = x.m(..)` stores. Measured (7730U): `let w = v.scaled(float(i))`
68 → 45 ns; `let s = v.add(w)` on top 110 → 88 ns.

**Number lists held by address (3-11 ⅰ, `owned_lists.rs` + `coll_inline.rs`).** `mut xs: list[float|int] = [..]` (no spread; element kind
`F64` / `I64` from the type checker) whose other occurrences are only `xs.append(v)`, `len(xs)`, `xs[i]`, `xs[i] = v`, `xs[i] op= v`,
`for e in xs` and `return xs` (`LScan`; declared once, not in nested bodies, never `let`) is created by `alloc_list` (owned
block, no interpreter state) into a named owned slot `%_owN`. The slot holds the block pointer like an instance's list slot, so it is
passed as the "slot address" to 3-3's paths: `@_ar_list_push_num` (`list_push_num_at` on a miss), the slot-address `for` entry, and the new inline
helpers `@_ar_list_len_num` / `@_ar_list_get_num` / `@_ar_list_set_num` (tag, borrow/shared bits, pending error, bounds; negative index
wraps). Misses turn the block into a handle and take the old handle path inside a fallback region; `return xs` and other reads use the
same conversion. A null block (error pending at creation) is passed as a null slot so every op takes the old path (no-op). Measured
(7730U): build/append/iterate/index a 100-element list 17.1 → 4.2 ns per element; at run time only alloc, growth and free remain.
Parameters (3-11 ⅱ): a `list[float]` / `list[int]` parameter (`let` or `mut`) used only in those forms (`addr_list_param_candidates`) gets
its block once at `_impl` entry via `CB_HANDLE_OBJ` (borrowed; the parameter's handle keeps it alive, never released) into `%_lpN`
(`bind_addr_list_params`); `AddrList::param` makes the miss paths use the parameter's handle instead of converting the block. Not in
`_fast` / typed / `gen` variants. Measured: 100-element list passed from compiled code, index 12.6 → 1.41 ns, `for` 2.89 → 0.44 ns per element.
Passing (3-11 ⅲ): `mut` list parameters of free functions are entered in `addr_params` with their annotation (`list[float]` / `list[int]`),
so `_pre` also takes `ptr %_bpa{i}` (`HANDLE_OBJ` only when it is null; `list_param_at`). `gen_addr_call_args` passes an address-held
`mut` list local (ⅰ) to such a parameter as (handle 0, block) — shared, not copied; `LScan::allow_pass` lets the local stay a candidate.
A passed parameter's handle may be 0, so get/set/len misses convert the block (`AddrList::passed`, inside fallback regions), while
`append` (`list_push_num_at`) and `for` entry use the slot and get the raw parameter handle (`addr_list_raw_handle`; no arena push in loops).
Fields (3-11 ⅳ, `ListAt::Field`): `len(x.f)` / `x.f[i]` / `x.f[i] = v` / `x.f[i] op= v` on a `list[float]` / `list[int]` slot field
(`slot_num_list`: `x` a name with a known slot class, not `blk_self`, not a Python read) pass the field address from
`gen_ref_slot_read_saving` to the same inline helpers (`emit_list_len_at` / `emit_list_get_at` / `emit_list_set_at`). An empty slot uses the
old `x.f` handle and rewinds afterwards (`rewind_slot_miss`); other misses convert the field's block (borrowed). The index is evaluated after
the slot is taken, so it must be effect-free and `int` (`slot_list_index_ok`); stored values must already have the element's kind. The
`@_ar_list_*` helpers are `CallKind::KeepsBlocks` (no pending-error check after them). Measured (7730U): `len` of two fields in a `let self`
method 62.7 → 6.6 ns per call; index reads 61.0 → 2.1 ns and compound writes 63.2 → 3.2 ns per element.
Instance lists (3-11 ⅴ, `obj_lists.rs`): `ObjRun` (`value/list_data/obj_run.rs`) is now a pointer to a `repr(C)` head `ObjBuf`
(shares, ptr, len, cap) instead of `Arc<Vec<InstRef>>`; the word after the list tag (`LIST_TAG_OBJ` = 3, `list_block::OBJ_BUF`) points to
it, and the `for` entry shares it as `ObjShare`. On a `list[C]` slot field (`slot_obj_list`; `C` has a direct table) `len(x.f)` is
`@_ar_list_len_obj`, and `x.f[i].a` / `x.f[i].a = v` (number field) take the element block with `@_ar_list_get_obj` (list not busy, no
pending error, in range, element class word = the site's cell, element not write-borrowed) and read/write it as `BlockSrc::Owned`. A miss
reads `x.f[i]` with `CB_SUBSCRIPT_KEY` and `CB_INST_BLOCK` (fills the cell) after an `ARENA_SAVE`, rewound once the field is used
(`end_slot_elem`). Measured (7730U): `len` 37.3 → 5.0 ns per call; element reads 84.4 → 2.6 ns, writes 138.4 → 4.7 ns per element.
Owned appends into a `list[C]` field (3-11 ⅵ): when `C` is in `fresh_unshared_classes` (no bases, field defaults only literals — the
static copy of `AutoInitPlan::fresh_unshared`), `emit_list_push_owned` first tries `@_ar_list_push_obj` (list not busy, Obj tag, no pending
error, run not shared with a `for` entry, len < cap) and calls `list_push_owned` only when it fails. Not counted by `copy_stats`. Locals (no slot)
still use `list_push_owned`. An untyped empty `[]` stored into a typed `list` field is packed to the declared kind at the store
(`write_slot` → `pack_empty_list`, `SlotDesc::elem`; 3-11 ⅷ), so it takes these paths too.
Instance-list locals (3-11 ⅶ): `mut xs: list[C] = []` (empty literal, `Obj` kind, `C` with a direct table) used only in ⅰ's forms is an
`AddrList` with `obj: Some(C)` — allocated by `alloc_list`, held in a named owned slot; `len` / `xs[i].a` / `for` (`iter_begin_pinned_at`) use the slot as a
field address, `append(C(..))` moves the owned value (`owned_append_key`, inline push), other values go through `list_push_at`. Bare `xs[i]`
and element method calls without a `_blk` variant convert the block to a handle. Measured: build + index read 107.3 → 46.3 ns per element.
Element receivers (3-11 ⅸ): `emit_blk_method_call` accepts `xs[i]` / `x.f[i]` as the receiver (`elem_receiver_class`) when the method has
a `_blk` variant and its result is a number or discarded (the miss path is rewound after the call, `end_slot_elem`); the element block from
`gen_slot_elem_block` goes in as a `direct` operand (handle made from the block only on the slow path). Measured: 67.8 → 4.1 ns per call.
`list[C]` parameters (3-11 ⅹ): `list_param_elem` accepts `list[C]` (direct-table class) next to `list[float|int]`, so ⅱ's entry binding and
ⅲ's passing apply (`AddrList { obj: Some(C), param: Some(var) }`); a free function with a `mut list[C]` parameter gets a `_pre` body. Measured:
index reads in a `let ps: list[P]` callee 42.6 → 2.1 ns per element.
Construction arguments (3-7 ③): an address-held list local (ⅰ / ⅶ, not a parameter) may also be a positional argument of a module class
construction (`LScan` accepts `is_module_construct` callees). `gen_call` then loads the block (`addr_list_construct_arg`, kept in
`addr_list_vals`) instead of making a handle; `emit_slot_construct` spills it as `ArArg` kind 3 (`spill_args_by_addr`, the borrowed block)
to `init_slots` / `init_slots_at`, where `init_slots_of` turns it into a value with one more reference (`ar_arg_value`) and the store copies it as before
(`mut` values are always copied). Every other spill (`spill_args`: the fallback `CONSTRUCT_ARGS`, a class without slot writes) converts
the block to a handle (`addr_list_block_handle`). Kind 3 made old exes misread new `.arc` files, so `OBJECT_LAYOUT` went to 7. k5: the
empty `tr` is `alloc_list` instead of `MAKE_SEQ_OF` (Handle −1 per round), 1.07× faster (noise 1.7%, 7730U).
String and list arguments moved into slots (3-14 ⅲ): when the argument for a `str` slot is an expression `emit_str_into` can write
without a handle (`str_slot_friendly` minus a bare literal: concatenation, numeric `str(..)`, `s[i]`, a call that writes the caller's
slot), `gen_call` builds it into a temporary `%_osN` slot (`str_construct_arg`, registered in `str_built`; the argument register is the
box address as an integer, not a handle) and `emit_slot_construct` moves the box into the slot (`Put::StrMove`, the temp is nulled).
An address-held numeric list local whose element matches the slot's declared `list[float]` / `list[int]` (`num_list_field_arg`) is
copied by `copy_num_list` (Runtime: `deep_copy_unfrozen` of the block, the value the synthesized `__init__` would store)
into a temporary `%_owN` and moved in (`Put::ListCopy`). Either counts as a slot write, so a construction whose arguments are all
written skips `init_slots` / `init_slots_at`. A null box / copy / child goes to the fallback, which drops the copy and hands the string to the arena
(`settle_owned` → `CB_STR_SLOT_GIVE`). k5: `STR_CONCAT` and `INIT_SLOTS_AT` per round are gone, 52.7 → 37.9 ms (7730U); the per-round
`COMPACT_MANY` went with 3-14 ⅳ (below, Loop Rewinds).

**Borrow checks (3-12, D-1, `emit_borrow_ok`).** Fast paths read word 0 of the block (plain load): writes need `block::BORROW_BITS`
(write bit + read count, not the shared bit) clear, reads need the word non-negative; a miss takes the old callback, which borrows and
fails the same way as before. Placed in `emit_direct_read` / `emit_direct_write` / `emit_ref_slot_addr` / `emit_child_block_at`, the
12-3 `CheckedBlock` path, and at `_blk` call sites (receiver / `mut` args write, flat `let` args read, child requirements every time;
no mark is set — `_blk` bodies call nothing). Element blocks from `@_ar_list_get_obj` are in `read_checked_blocks` (reads skip the
check). In one thread Rust drops its borrows before running user code, so these never miss in the gate (census unchanged); only
task-shared values can be borrowed by another thread. Cost: ~0.3–0.5 ns per checked access.

**`str` locals by address (3-13 ⅰ, `str_locals.rs`).** A `let` / `mut` `str` local used only as a concatenation leaf, in `len(..)`,
`return`, `for .. in`, `+=` and rebinding (inside loops only bound to literals / concatenations / numeric `str(..)` — otherwise copying a
handle into the slot would add a call per round) lives in a one-word owned slot `%_osN` laid out like `SharedText` (`#[repr(C)]`, the box
pointer only — the length is the box's `used`, 3-6; released by 3-9's scope cleanup). Writes split the value into `ArTextPart`s and call `str_concat_into` (no handle parts,
Runtime, cannot fail) / 150 (with handle parts) which builds the result into the slot (`s += ..` appends into the box's spare room). The slot
is a kind-4 part in other concatenations and goes to `@_ar_text_len`; other reads take `str_slot_handle`. Measured: compiled
`s += "x"` ~30 → ~15 ns per append.
String views (3-13 ⅳ, `str_views.rs`): `for c in <str>` whose body uses `c` only in literal comparisons, `int(c)`, `len(c)` and
concatenation leaves (incl. `s += c`) holds the string in a temp slot and walks the UTF-8 bytes; `c` is a view (pointer/length allocas in
`char_views`). `==` / `!=` against a literal (in expressions and `gen_cond`) compare bytes with `@_ar_bytes_eq` (also for `str` slot
locals); `int(..)` is `int_of_text` (raw int, not an arena push); other reads build the string with `CB_MAKE_STR`. Measured:
scanning with comparisons + `int(c)` 49.7 → 3.1 ns per character.
`str` parameters (3-13 ⅱ): a `str` parameter that is never rebound and used only in ⅰ/ⅳ forms (not `return s`, not a non-view `for`)
gets a one-word slot at entry filled by `str_borrow` (bitwise borrow, never released; `bind_str_params`). Free functions list it
in `addr_params` as `"str"`, so `_pre` also takes `ptr %_bpa{i}`; `gen_addr_call_args` passes a caller's `str` slot (handle 0) and the
callee copies the box pointer instead of calling. Measured: a `len`/compare helper called with a slot local 26.6 → 2.5 ns per call.
`str` results into the caller's slot (3-13 ⅲ, `str_returns.rs`): a free `-> str` function whose last statement is a valued `return` or a
`raise`, with no bare `return` and no `try`, and whose every returned value is slot-friendly (literal / concatenation / numeric `str(..)` /
a `str` slot local / a call to another such function) has its body emitted as `@f_str(.., ptr %_rs)`: `return e` writes `e` into `%_rs`
with `emit_str_into` and returns `STR_WRITTEN` (-7); error exits return the handle as before and leave the slot alone. `@f_impl` / `@f_pre`
are wrappers (`str_settle_wrapper`) that let it write a temp slot and move the value to the arena with `str_slot_give`. Callers:
when a `str` slot local's binding / rebinding value is exactly such a call, or in `return g(..)` inside another `_str` body,
`emit_str_call_into` passes the slot address (`str_call_slot` → `call_impl` emits `@g_str`; `_impl` callers pad `addr_params` with
`ptr null`), and on a non-`-7` result writes the returned handle through `str_concat_into_h`. The set is a greatest fixpoint started from every
`-> str` function (slot-local candidacy depends on it: `k = word(i)` in a loop). `str_local_candidates` also follows name-to-name copies
(`keep = w`): both stay slots unless the destination is a handle or a loop would copy a handle in. Measured: `let w = word(i)` in a
compiled loop 42.4 → 34.3 ns, `k = word(i)` 51.3 → 31.7 ns; a call from the VM ~2% slower (the extra callback).
`str` values are the box pointer only (3-6 ⅰ, D-11, `shared_text.rs`): the length is the box head's `used` (`TEXT_USED_OFFSET`; generated
code reads it with `@_ar_text_box_len`, which takes the value for an empty slot). Only a concatenation that replaces its owner's value grows
the box in place, and only when the box's reference count is 1: `str_concat_into` / `str_concat_into_h` when the first part is the destination slot itself
(`SharedText::join_as(.., replacing)`), and the VM's `StrAppendLocal` / `StrAppendGlobal` (`push_replacing`). Every other join builds a new
box (handle heads — `str_concat` / `str_concat_at` —, field heads, `t = s + x`), so uncounted copies (shared arena handles, borrowed parameter slots,
kind-4 parts) never see a box change. Strings shared with tasks are never grown (the shared bit, `no_live_tasks`). A str field is one word.
`dict` lookups without callbacks (3-3 ⅲ/ⅳ, `value/dict_table.rs`, `dict_inline.rs`): a dict's keys live in a `repr(C)` entry array
(`{hash, tag, bits}` — the key is a D-13 tagged slot) plus an open-addressing `u32` index once it has more than 8 entries. A
`dict[int|str, int|float]` name that is never rebound and is used as `d[..]` / `.. in d` / `len(d)` gets its block address once
(`CB_HANDLE_OBJ` at the binding, kept in `%_dpN`); `d[k]`, `k in d`, `len(d)` and `d[k] = v` on an existing key (int keys, or string
literal keys in tables of up to 8 entries) then read the table with `@_ar_dict_find` / `@_ar_dict_val` / `@_ar_dict_put` /
`@_ar_dict_len` (the int-key hash is computed in IR with seeds from `key_seeds`, cached in `@_ar_key_seeds`). Misses fall back to
the old callbacks with the name's handle. Dict literals built by generated code pack their values (`make_dict_of`), otherwise
the value list is a `Value` list the inline path cannot read. Measured: `d[3]` 10.2 → 1.5 ns, `"k" in d` 12.2 → 2.3 ns.
`set[int|str]` names use the same address mechanism (3-3 ⅴ): `x in s` / `len(s)` read the set's key copy (`SetKeys`: state, `{set_hash,
tag, bits}` entries, open-addressing index past 8 entries; built lazily, dropped on any `Vec` mutation) with `@_ar_set_find` /
`@_ar_set_len`, comparing by set rules (an int equals a float element of the same value). A missing copy falls back to `CB_CONTAINS_KEY`,
which builds it for the next lookup. `OBJECT_LAYOUT` 6 covers the dict table and the set key copy. Measured: `4 in s` 12.3 → 4.4 ns.
`s[i]` on `str` slot locals/parameters (3-3 ⅵ, `str_index_of`): `c = s[i]` into a slot is `str_char_into` (slot source,
Runtime) / 158 (handle source); `s[i] == "x"` compares the byte inline when the prefix up to `i` is ASCII (`@_ar_text_char_at`), else
`str_char_at` builds the one-character handle as any other value read of `s[i]` does. Measured: `let c = s[2]` 15.0 → 5.1 ns.

**`len(..)` without building the text (3-1 ⅴ ⑤, `expr/len_of.rs` + `len_variant.rs`).** `gen_conversion`'s `len` goes to
`gen_len_of`, which counts characters (Python's `len` = code points) without making a string:
- a concatenation chain (`is_concat`) → `concat_parts_ir_with(e, true)` (the first half of `gen_concat`; the second half is
  `emit_concat_call`) also yields a `PartLen` per part: literal → char count at compile time, `str(n)` / `format(n)` of a raw
  `int` → `@_ar_int_len` (sign + digits; `i64::MIN` via the unsigned negation), a `str` slot → `@_ar_text_len` (bytes that are
  not `10xxxxxx` in the `SharedText`; offsets `shared_text::TEXT_HEAD_OFFSET` / `TEXT_USED_OFFSET` / `TEXT_DATA_OFFSET` from
  `offset_of!`, baked into the `.arc`). Any other part (`float`, a handle, an f-string) → the old concat + `CB_LEN`.
- `len(x.f)` of a `str` slot → `@_ar_text_len`.
- `len(f(..))` / `len(x.m(..))` (positional args only, not lifted) where the callee has a `$len` variant → call the variant.
  `len_variants` makes `{symbol}$len` (internal, `return_type: "int"`) for every non-gen, non-internal function returning
  `str` whose name appears as `len(<call>)` in some eligible body, that lifts no nested `fn`, ends in `return <expr>` and has no
  bare `return`. `emit_fn` sets `len_ret`, and `return e` becomes `gen_len_of(e)`. No `_tl` wrapper, `_fast`, `_blk` or typed
  variant; not exported. `callee_fn_name` strips `$len` (the runtime read-only lookup uses the real name). A guarded receiver
  goes through `emit_guarded_len_call`: guard → variant, miss → by-name call + `CB_LEN` inside a fallback region.
A `str` slot that misses (null block / init bit unset) is read with `CB_GET_ATTR_IC` as before; for `len` the read is preceded
by `CB_ARENA_SAVE` (`GenCtx::slot_miss_save` → `SlotMiss`, a phi that is 0 on the hit path), and after `CB_LEN` of the read
value the miss path compacts back to it and un-counts the read's push sites, so a `$len` variant stays non-pushing. Slot parts
are counted from the last to the first (each compaction drops only its own and later reads). The same pair is exposed as
`gen_ref_slot_read_saving` / `rewind_slot_miss` (`expr/fields.rs`) and also used by `x.f.append(v)` (3-1 ⅴ ⑥): otherwise the
miss read made an append-only method a pushing function and every caller loop compacted once per element. Checked with an exe forcing every
slot read and every `$len` guard down the miss path (`gate/ffi/len_concat_native.ar` unchanged).

**Numeric `list` contents read and written in place (3-3, `coll_inline.rs`).** `list[float]` / `list[int]` stores have a fixed
layout: `ListData` is `repr(C)` over `Store` (`repr(u64)`, tag `LIST_TAG_F64` = 1 / `LIST_TAG_I64` = 2) and the numeric
variants hold a `NumVec<T>` (`repr(C)` ptr / len / cap; capacity-changing operations go back through `Vec` via
`NumVec::with_vec`). `value::list_block` gives the offsets from the list block (`WORD` / `TAG` / `PTR` / `LEN` / `CAP`) and
`BUSY_MIN` (the mgmt word is at least this while borrowed or shared). Changing this layout bumps `arc_format::OBJECT_LAYOUT`
(now 3). ⅰ: `x.f.append(<num>)` on a list slot calls the internal `@_ar_list_push_num(slot, bits, tag, %_pfv)` (emitted once
per module by `coll_helpers`): non-null slot, mgmt word `< BUSY_MIN`, tag equal to the value's kind, `len < cap` and no
pending error → store and bump `len`; otherwise `list_push_num_at` as before (growth, `Val` stores, shared lists).
ⅱ: a `for e in x.f` over such a slot whose body is inert (`GenCtx::inert_num_body`: only assignments / `+=` `-=` `*=` to
numeric locals, `if` on numeric comparisons with `and` / `or`, `break` / `continue` / `pass`; values are numeric literals,
locals and `+ - *` / negation — no call, attribute, subscript, declaration, nested loop or `return`) reads the list in place:
`emit_num_for_view_at` calls `@_ar_list_view_num(slot, tag, out, %_pfv)` (same checks minus capacity; writes data ptr / len
into the run's `out`) and only on failure `iter_begin_num_at`; the iterator alloca holds `VIEW_ITER` (-1) on the
view path and `emit_iter_drop` skips `CB_ITER_DROP` for it (`GenCtx::view_iters`, cleared per function).

### Module variables (`module_globals.rs`, full_compile_plan.md 5-2 / D-9)

The DLL decides the **layout** of the module's top-level variables (`let` / `mut` / `const`, tuple targets; not functions, classes,
imported names or `static mut`): the exported constant `ar_globals` = `{ i64 n, [n x { ptr, i64 }] }` lists the names in
declaration order. The **memory** is one heap block per interpreter and module (`src/interpreter/global_block.rs`), cells of
24 bytes `{ i64 state, i64 tag, i64 body }` (state 0 unbound, 1 `let`, 2 `mut`; tag and body as in `value/tagged_slot.rs`). Everything
else that uses the variables (top-level statements, `m.X`, functions left in the VM) works on the same cells through
`Var::Global`, so there is one copy of each value.

- Not a static area of the DLL: each async task has its own globals, several interpreters may load one DLL, and a DLL loaded from
  memory has no thread-local storage. `CB_GLOBALS_BLOCK` returns the block of the running interpreter; a function asks once and keeps
  the pointer in `%_globals`.
- Read: a number checks the tag and loads the body; other values check the state and go through `CB_TAGGED_HANDLE`. A `str` leaf of a
  concatenation or `len` uses the cell's body as a `str` slot (`gen_global_str_slot`).
- Assignment: numbers and bools are stored inline when the binding is `mut` and the old value owns nothing; `str` concatenation, `s += ..` and literals write
  the cell's body in place; the rest calls `CB_STORE_GLOBAL`, which copies a shared value as the VM's `CopyForAssign` does
  (`Interpreter::reassign_copy`; handles above `save` are temporaries of the expression, not holders). `freeze` calls `CB_FREEZE_GLOBAL`.
- An unbound cell or another tag takes the by-name callbacks (`CB_GET_GLOBAL_IC` / `CB_GET_GLOBAL_NUM` / `CB_STORE_GLOBAL`): they raise
  `NameError` / `TypeError`, or find a builtin of the same name.
- An `.arc` without `ar_globals` (compiled before 5-2) keeps reading by name; `OBJECT_LAYOUT` did not change. The cell size, the state
  numbers and the layout of the table are built into generated code: changing them needs a new `OBJECT_LAYOUT`.

### Rewriting before generation (`src/ast_rewrite.rs`, `forms.rs`, `distinct_names.rs`, full_compile_plan.md 5-6 / D-13)

The generator works on a copy of the module's statements. These passes rewrite that copy (`ast_rewrite::Rewriter` walks every statement and expression):

- **`distinct_names`**: variables of one outermost function that share a name although they are different variables (nested functions, captured variables,
  `static mut`, function-local `enum`s) become `name$2`, `name$3`, …; all of them are renamed when the name is also a module variable or a builtin. ⚠ Everything
  shown to the user or looked up by name (frames, `__name__`, keyword arguments, the `--compile` report) goes through `shown_name`.
- **`forms`**: an expression or statement without a dedicated path becomes a call `$N(parts..)` of an entry `FormSite { code, aux, text }`. `gen_form` emits one
  callback: `CB_CALL_FORM` for calls (`FORM_CALL` / `FORM_METHOD`: a frame at the call position) and `CB_VALUE_FORM` for the rest. The exe side is
  `native_api/callbacks/forms.rs`, which calls the same functions as the VM ops. The codes are `arc_format::FORM_*`. Forms: casts, `mustbe`, `Undefined`, complex
  literals, slices in a subscript tuple, spreads in displays and calls, keyword arguments that `call_args.rs` cannot order, `Self`, a narrowed `Result`,
  `as_base`, `uint_to_int`, event subscriptions, instances of imported templates, function-local `enum`s.
  - To add one: a `FORM_*` code, the lowering in `forms.rs`, the arm in `callbacks/forms.rs`. The callback table does not change.
  - ⚠ Later passes see `$N(..)` as a call of an unknown function (its arguments escape), so a form costs a callback and the values are handles. Give a form
    a dedicated path when it shows up in a hot loop.
- **`self_class`** (first; open_bugs.md #163): a class function without `self` that reads `Self` (as a value or inside a type), or with a nested function that
  does, starts with `let Self$0 = <its class>`: `cls` in a `class_method`, the class of `self`, or for a `static fn` the class context
  that the call by name sets. Nested functions capture it like any variable; `ar_make_fn` also takes it as the owner class of a body that the VM runs.
- **`for_mut`**: `for mut` loops (below).

**Calls through the class name** (`class_fns.rs`, open_bugs.md #159): `C.one(i)` / `C.make(i)` become direct calls of `C__one(i)` / `C__make(C, i)`, with the ABI of
top-level functions, when the class and the function are declared once without decorators or overloads. By name: `D.one(..)` of a `new_type D: C` (`cls` and `Self` are
`D`), `Self.one(..)`, and a `static fn` that reads `Self` (a direct call sets no class context).

**Calls that may run before the definition** (`late_defs.rs`, #172): when a top-level statement before the callee's definition can run the caller, the call is a form
that looks the name up, so it raises `NameError` like the VM. What a statement can run is found by following names: those it uses, then those used by the declarations
they name (bodies, defaults, decorators, bases, `new_type` parents, cast targets). Direct calls do not check that the name is bound.

**Evaluation order of calls** (`expr/callee_first.rs`): the call paths evaluate the arguments first and the callee (the receiver of a method call) last. When
both contain a call, `gen_call_expr` evaluates the callee first and keeps the value in `callee_vals`; `gen_expr` returns it when a path asks for the same
expression. A path that reads the receiver without `gen_expr` must check `callee_is_evaluated` (otherwise the assertion in `end_callee_first` stops the
compilation). A receiver that is a variable or a field is still read after the arguments (open_bugs.md #167).

**C functions that write their arguments** (`import[cpp-lib]` / `[cpp-dll]`, `forms.rs` `written_vars`): a call that may be a C function and gets `mut` variables of a
replaceable type (numbers, `str` …) becomes `block: let $wb = $N(..); if $wb[1]: m = $wb[2]; block_return $wb[0]`. The callback returns
`(result, written?, value, ..)`. Before 5-6 the written values were lost (known_bugs.md, open_bugs.md #134). A C function that arrives as a value from another module is
not covered (open_bugs.md #135).

**Definitions that share a name** (overloads, decorated functions, variadic functions, several `__cast__[T]`) get the symbol `sym$d<nth>`
(`detached_symbol`, the nth definition of that name). They are not in the by-name tables: the loader puts the entry into the function value
(`FnValue::closure`, `native_module.rs` `body_of`), so the VM's own dispatch chooses the overload and then runs machine code. A variadic parameter is a normal
parameter named `local::args` whose value is a list or `None`.

⚠ Names written into the IR go through `var_reg` / `field_reg` / `dll_symbol`, which encode characters outside ASCII letters, digits, `_`, `.` and `$`. A name
written directly makes clang reject the whole module.

### Nested functions, `static mut`, `for mut` (`lift.rs`, `cells.rs`, `for_mut.rs`, full_compile_plan.md 5-5 / D-12)

`lift::analyze` decides, per function and per top-level statement, what each nested definition needs (`Nested`, `Frame`):

- **The body** becomes an internal function `{outer}${name}` whose extra parameters are the captures (`CapKind`: a value, a copy of a loop
  variable, a cell, itself, a neighbour of a back-to-back group). `why` is the reason when only the body stays in the VM (an ineligible
  form): the outer function is still native and the value it creates runs its body in the VM. A nested `gen` is only ever a value.
- **A direct call** (`f(..)`, positional, same count, no defaults) calls that function. A nested `fn` that is only called directly and captures only
  values that cannot change needs nothing else, and the IR of such functions did not change in 5-5.
- **A value** (stored, passed, returned, defaults, overloads, groups) is made at the definition by `CB_MAKE_FN` from a row of the DLL table `ar_closures`
  (index in `nested_defs`, name, entry, captures). It is the VM's own `FnValue`, with `FnValue::closure` = the native entry; the VM, builtins
  and compiled code call it like any function. The loader copies the definitions of the rows (`closures::register_rows`), so a mismatch
  between the source and the DLL is a `NativeLoadError`.
- **A captured `mut`** lives in a cell, the VM's `Rc<RefCell<Value>>`. Generated code holds the pointer to the `Value` inside (one alloca per variable,
  released at the end of its block with `CB_CELL_DROP`, a new one each round of a loop). ⚠ The `Value` is **not** the 16-byte tagged form: the kind is
  one byte with its own numbers (`arc_format::CELL_*`, which the `Value` declaration uses) and a bool sits at byte 1. Numbers, bools and `str`
  concatenation are inline when the kind does not change; the rest goes through `CB_CELL_HANDLE` / `CB_STORE_CELL`. Reads and writes
  share the code of module variables (`Place::Cell` in `module_globals.rs`).
- **`static mut`** is the same cell, owned by `Interpreter::static_cells`; the function asks for it once per call (`CB_STATIC_CELL`, and `CB_STATIC_CREATE` after
  evaluating the initial value the first time).
- **`for mut x in xs`** is rewritten (in the copy given to the generator) to a loop over a hidden variable `$x` with `mut x = $x` first in the body.
- A function with cells, statics or nested values has a *frame* (`ctx.frames`) and gets no `_fast` / `_blk` / typed / `_own` variant.

### Module initialisation (`module_init.rs`, full_compile_plan.md 5-3, 5-4 / D-10, D-11)

`ModuleInit` lists the top-level statements (except package imports, `toplevel_code::is_package_import`, which the interpreter runs before the next
statement; open_bugs.md #195). Each part of a statement (`toplevel_code`) becomes an internal function `$top{k}` without
parameters and with the frame name `<module>`: `return <expr>` for a value inside a definition and for the right-hand side of a declaration, the
statement itself for any other statement. The parts are checked with the same eligibility rules as a function; the `_tl` entry goes into the
constant array `@_ar_tops` (null when the part stays in the VM). Names declared in a block of a top-level statement are locals of its function;
module variables are read and written through the module's storage (previous section). `ar_module_body` calls `CB_MODULE_STMT` once per statement
with the slice of `@_ar_tops` that belongs to it, and returns 1 as soon as a call returns non-zero. Every module with a statement gets a DLL.
`CB_MODULE_STMT` is `CbFail::Never`: its error is not in the thread state, so nothing but the init function may call it.

### CPython reference counts of objects passed to Python (full_compile_plan.md 5-4)

Each copy of an Arrow value that holds a Python object owns one CPython reference, and an arena slot is a copy. A slot that stays
behind while Python runs makes `sys.getrefcount` one too high (numpy's `resize` raises, pandas misses a chained assignment), so
compiled code takes the value out of the slot:

- `GenCtx::python_result` / `python_global` mark the results of calls, attributes and subscripts of Python objects, and reads of
  globals that may hold one, as fresh (`fresh_regs`). They look at `py_names` (names bound by `import[py]`) and the static types; a module
  without `import[py]` gets no extra code. A local variable's slot is the variable itself and is never marked.
- The receiver is bit 0 of the `CB_SET_FRESH` mask (`emit_call_fresh_mask`, `emit_recv_fresh`); the callback takes it only when it is a
  Python object (`take_receiver`). ⚠ A callback that may follow `CB_SET_FRESH` must read or clear `fresh_mask` on every path, or the mask
  reaches the next call.
- A Python object that is read and not kept (`if d["a"] is None:`) is released at the end of the statement or before the branch
  (`py_temps.rs`, open_bugs.md #130); reads from a value typed `Any` count too.
- Rebinding a local (`v = m.node()` after `mut v = d["a"]`) empties the old handle's slot with `CB_DROP_SLOT` (`drop_rebound`, #171),
  unless another local or an argument of the caller (`py_param_regs`) holds the same slot. ⚠ Not inside the body of an expression
  (`let x = if c ->T: ..`), where a value being evaluated may hold the handle.

### Checking values that come from Python (open_bugs.md #21, full_compile_plan.md 5-4)

Generated code checks them against the declared type like the VM, always on the boxed value:
- attributes, elements (`pl[i]`) and `for` / comprehension elements of CPython objects: `emit_check_python` → `CB_CHECK_PY_ATTR` (an empty
  attribute name means an element → `check_python_read`), where the type checker recorded a type (`py_read` / `py_iter`)
- results of calls: `call_method_ic` for `m.f()`, `call_fn_checked` for a function value (`from m import[py] f`, `let g = m.f`); the info string is
  `display name \x1f declared type \x1f position` (`ffi_call_info` / `ffi_value_call_info`), used only when the callee is a foreign function
- ⚠ A declared type that `InferredType::from_ann` cannot read back keeps the function in the VM (`vm_only.rs`, `FfiType`).

### Short-circuit Operators

`and` and `or` generate proper LLVM basic-block structure:

```
and:  eval left → if falsy, skip right → store result
or:   eval left → if truthy, skip right → store result
```

### Control-flow Expression Code Generation

`Expr::Block`, `Expr::IfExpr`, `Expr::ForExpr`, `Expr::WhileExpr`, `Expr::MatchExpr` all generate a result alloca at function entry and a merge label at the exit. `block_return` stores into the result alloca and branches to the merge label. `loop_yield` appends to a list alloca (pre-allocated when `body_has_loop_yield` is true).

---

## Stub Generator (`stub_gen.rs`)

`generate_stub(stmts)` walks top-level statements and emits valid `.ar` syntax with `...` bodies.

### What is preserved in stubs

| Source construct | Stub output |
|-----------------|-------------|
| `fn f(x: int) -> float` | `fn f(x: int) -> float:\n    ...` |
| `gen g(x)` | `gen g(x):\n    ...` |
| `class C(Base)->C` | Full class stub with fields and method signatures |
| `trait T` | Trait stub with method signatures |
| `new_type N: Original` | `new_type N: Original` |
| `enum E` | Enum stub with variant values |
| Parameter defaults | `= ...` |
| Template params | `[T, U: Constraint]` |
| Access sections | `public:` / `private:` / `protected:` headers |
| Dependent types (`<\|N: int\|>`, `{cond}`, `tag T by f`) | kept as written (the generated code sees them erased; dependent_types_plan.md 4-6) |

Top-level variable declarations and executable statements are silently skipped (not visible from outside the module).

Access section headers are suppressed when all members in the class/trait are `public` — the section markers add no information in that case.

---

## The target (`src/build_target.rs` — `Target`, full_compile_plan.md 8-2)

Everything that depends on the OS and CPU a program is compiled **for** is decided by one value, `Target { os, cpu }`, passed from `cli.rs`
(`Target::HOST`, or `--target <os>-<cpu>`: `cli/build_args.rs`, 8-4) through `standalone.rs` / `module_compiler.rs` / `linker.rs` to `GenCtx.target`: `dllexport` and
`cbrt` in the IR, RISC-V's `signext`, clang's `--target` flags (none for the host), file names and extensions, path separators written into the
program image, and the widths of C types while headers are read (`cpp_header::build_for(os)`, per thread).
⚠ Do not write `cfg!(windows)` / `cfg!(target_os = ..)` in code that produces something for the target: only `Target::HOST` may. `cfg!` stays right
for the running arrow itself (loading libraries, temporary files, the name of `clang`).
Check after changing any of this: `scripts/platforms/target_ir.py` (the IR made here for a target must equal the IR arrow makes on that machine).

`--compile`, `--standalone` and `--standalone-exe` take `--target` (Linux x86-64 / AArch64 / RISC-V 64, Windows and macOS from any
machine). `--bundle` reads the target from the folder (`standalone.json`'s `runtime` holds the build id of the parts, which differs per target:
`build_id::target_of_runtime`); a `--target` that disagrees is an error (8-5).
For another machine clang gets `--target=.. -fuse-ld=lld` and links with the parts' `lib/` only (`TargetParts::module_link_args` / `program_link_args`, `-nostdlib`), so the build
machine needs clang and lld, no C library or SDK of the target. A module that cannot be compiled is then an error, not a source-only `.arc`.
Test: `scripts/platforms/platform_gate.py --make <dir> --target <os>-<cpu>` here, `--made <dir> --parts goal1,goal2` there. Tested build machines: Windows x86-64 (all targets)
and Linux x86-64 (for Linux AArch64, with only clang and lld visible; 8-8). Building for the machine itself uses clang's default linker, so a packaged Linux arrow needs GNU ld there.
Errors for unknown targets, missing parts and unused arguments: `gate/cli/build_errors.txt`, run by `scripts/platforms/cli_errors.py` (part of `gates_every_time.ps1`; 8-9). ⚠ Add a line there with
every new way a build command can refuse.
⚠ On Unix the program always gets permission to run (`linker::allow_to_run`): parts unpacked on Windows and copied over have none.

### The parts a program is built from (`src/target_parts.rs`, `src/build_id.rs`, full_compile_plan.md 8-3)

The auxiliary DLL, the launcher, the static library and the `--bundle` exe are looked for next to `arrow` (this machine) or in
`<arrow's folder>/targets/<os>-<cpu>/` (another target), which `scripts/platforms/cross_build.py <target> --parts <arrow's folder>` fills.
`TargetParts::find(target)` gives an error naming the missing file and how to get it.

- **Same build**: every part holds the text `arrow-build-id:<id>:<version>;` (`build_id::MARK`), read from the file without loading or running it.
  The id is FNV-1a over the sources (line endings and path separators normalised, so any checkout gives the same id), features, profile and —
  last — the Rust target; `build_id::of_target` computes another target's id from `ARROW_BUILD_SEED`, the value before the target is mixed in.
  ⚠ Keep the target last in `build.rs`. The launcher does not depend on the sources: only its OS and CPU are checked.
- **`lib/`** (Linux; also next to a packaged Linux `arrow`, 8-5) replaces the C development packages: `start.o` (`linux_start.c`: `_start`, `__dso_handle`) and libraries with names only
  (`libc.so`, `libm.so`, `libgcc_s.so`, `libld.so` = the loader), generated by `target_parts.py` from the symbol tables of Ubuntu's libraries.
  They hold no glibc or libgcc code, so no LGPL / GPL terms apply to shipping them. Versions stop at `GLIBC_FLOOR` (2.34), and `cross_build.py` links
  arrow and the parts with them too, so they start on any glibc from 2.34. ⚠ Raise the floor only on purpose; `lay_out` fails when a part needs more.
  On Linux, building for Linux itself uses `<arrow's folder>/lib/` when it is there (`cross_build.py --package` and `vm.py push` put it there) with clang's
  default linker; without it (an arrow from plain `cargo build`) the system's C library is linked, and the program needs that glibc or a newer one.
- **`lib/` for Windows** (8-6; also next to a packaged Windows `arrow`, D-30) replaces the Windows SDK and VC++: `start.o` (`windows_start.c`: `mainCRTStartup`, the TLS directory) and `windows.lib`
  (`windows_parts.py`: import entries, i.e. function name -> DLL name, plus `windows_rt.c`: `__chkstk`, `atexit` and a few markers). The C runtime is the
  system's UCRT, also for what VC++ links statically (`memcpy`, `__CxxFrameHandler3`: `api-ms-win-crt-private-l1-1-0.dll`), so programs need no VC++
  redistributable. ⚠ mimalloc must be compiled with `windows_parts.C_FLAGS` (`/GS- /Zc:tlsGuards-` ..; set by `cross_build.py` and `release.ps1`); without them the
  static library needs VC++'s own helper functions, which `lib/` does not have. `windows_parts.check_static_lib` stops the build and names them (a newer VC++
  may call new ones: add the flag that turns them off). ⇒ Do not put `lib/` next to an arrow from plain `cargo build`. ⚠ A new `undefined symbol` when linking: add the SDK library to `SDK_LIBS` (and to `linker.rs`'s `SYSTEM_LIBS_WINDOWS`).
  An arrow with this `lib/` next to it links programs for its own machine without the SDK too, always with lld (clang's default on Windows is VC++'s
  `link.exe`); one from plain `cargo build` links with the SDK. The shims for `import[cpp-dll]` / `import[cpp-lib]` still need VC++ (`cpp_bridge/compiler.rs`).
- **`lib/` for macOS** (8-7, `macos_parts.py`) replaces the macOS SDK with two text stubs (`.tbd`: names and the library they are in): `libSystem.tbd` and
  `python_data.tbd` (the CPython data names the static library uses, weakly linked to a library that exists nowhere; 7-10). There is no `start.o`: dyld calls
  `main`. The OS versions in `build_target.rs`'s `KNOWN` (`macos11.0` / `macos10.12`) are the oldest systems a program runs on; keep them equal to
  `rustc --print deployment-target`. AArch64 macOS starts only signed files: `ld64.lld` adds an ad-hoc signature, and nothing may change the file afterwards
  (`cross_build.py` passes `-Cstrip=none`; `macos_parts.check_signature` compares the page hashes). `cross_build.py` takes libSystem's names and the C headers
  mimalloc needs from Zig's source archive, and CPython's names from python-build-standalone. A packaged macOS `arrow` has no `lib/`: Apple's command line
  tools, where its clang comes from, hold the SDK and Apple's linker, not lld.
- **`third_party/`**: the notices of everything linked into the parts; people who distribute programs built from them ship it too.

## clang Invocation (`module_compiler.rs` — `invoke_clang`)

```
clang -O3 -shared -o <output.dll> <input.ll>   [+ -Wno-dll-attribute-on-redeclaration on Windows]
                                               [+ -fPIC on Linux/macOS, + -lm -Wl,-z,defs on Linux: a missing symbol fails here,
                                                + -Wl,-install_name,.. on macOS: else the temp path is written into the file]
```

On RISC-V 64 the IR is first rewritten by `llvm_codegen/int_ext.rs` (7-6): its C ABI passes and returns a 32-bit integer sign-extended, so the callbacks'
`i32` arguments and the generated functions' `i32` results get `signext`. ⚠ A new `i32` in a signature is covered by that pass; an `i8` / `i16` is not.

`clang` is located by:
1. Calling `clang --version` — if it exits 0, use `clang` from `PATH`.
2. Otherwise, reading `ar_config.json` (the current directory's, then the one in `arrow`'s folder) → `llvm.path` → `<path>/bin/clang[.exe]`.

If neither is found, native compilation is skipped and a v0 `.arc` is written.

---

## `import[rs]` — Rust Crate Loader (`rs_loader/`)

`import[rs] some_crate` (or `import[rs "1.2"] some_crate` for version pinning) loads a native Rust crate at import time, without a pre-compiled `.arc`. For the module-loading side of this (`load_rs_module`, cache keys, dispatch table), see the `importation` skill.

### Steps

1. **Locate source** — reads `ar_config.json` → `rust.crates_path` (string or array of strings). Finds the crate directory in the Cargo registry cache.
2. **Scan signatures** — walks all `.rs` files, collecting `pub fn` and `pub struct` + `impl` blocks whose types are ABI-compatible.
3. **ABI-compatible types** — `i*/u*`, `f32`, `f64`, `bool`, `String`, `&str`, `&[u8]`, `Vec<u8>`, `[u8; N]`.
4. **RustCrypto Digest pattern** — if the crate re-exports `digest::Digest` and defines `pub type` aliases, synthesises one-shot hash functions (`sha256(input: str) -> str` returning lowercase hex).
5. **Generate wrapper** — writes a temporary Cargo project (`ar_rs_{stem}/`) with a `lib.rs` containing an exported `{name}_tl(args, n, out) -> i32 status` (`relay_entry`) around a generated `{name}_tl_value` for every compatible function, the relay table `ArRelay` (above), and struct arenas backed by `OnceLock<Mutex<HashMap<i64, T>>>`.
6. **Compile** — runs `cargo build --release`.
7. **Cache** — reads the resulting `.dll`/`.so`/`.dylib` bytes, calls `cache_native(module_name, exports, dll_bytes)`, then cleans up the temp directory.
8. **Return stubs** — returns synthesised `Stmt::FnDef` / `Stmt::ClassDef` nodes for the type checker and interpreter to use.

### Struct ABI

Each Rust struct is exposed as a Arrow class with:
- A `__rs_handle__: mut int` field holding the arena key
- Public fields mirroring the Rust struct (get/set via separate `get_{field}` / `set_{field}` methods)
- An `__init__` method that stores the instance in the arena
- A `drop` method that removes it from the arena

---

## Handle Constants

These integer sentinels are shared between native code and the interpreter:

| Value | Meaning |
|-------|---------|
| `0` | `None` |
| `1` | `True` |
| `2` | `False` |
| `-1` | `StopIteration` |
| `-2` | `TL_EXCEPTION` (a handle-returning callback failed; in a compiled function's result the status says so, not this value) |
| `≥ 3` | Dynamic value stored in `VALUE_ARENA` |

### Exception propagation (known_bugs.md #27 / #28)

A compiled `raise <value>` of an instance calls `CB_RAISE_AT` (object_memory_plan.md 3-20 ⅷ) with the
instance's borrowed address (`CB_HANDLE_OBJ`) and a DLL constant `ArRaiseSite` (file `<compiled:module>` — see "File names in errors" — line, column, and
the function's **source** name, as the VM's frame shows it). The runtime builds the exception where it is raised
(`interpreter/raise_site.rs` `build_raised_error`: position fields — visible through other names holding the same instance —
and the frame; context lines come from the thread's registered sources) and stores it as `PendingError::Thrown`;
`take_error()` only moves it to `current_exception` (`vm_raise_built`). A value that is not an instance (a CPython exception)
calls `CB_RAISE_VALUE`, which stores the value and position (`PendingError::Raised`) and builds it with `vm_raise` when
handed over (3-20 ⅱ); the bare `raise` calls `CB_RERAISE`. Runtime
errors (`ZERO_DIV` / `INT_OVERFLOW` / `TYPED_ERROR`) are stored as a built-in exception's class descriptor plus text
(`PendingError::Builtin`, 3-20 ⅰ) and become `"<type>: <msg>"` there too. The compiled function
then returns at once with status 1 (`emit_exception_return`; `status_ret.rs`). Receivers look at the **status**, never at the value:

**Error stack frames** (object_memory_plan.md 4-2 ⅰ, D-7): `ErrorSlot` also holds `frames`, the positions the generated frames
added while the exception travelled. Where an exception leaves (or is caught in) a compiled frame, the code calls
`CB_PUSH_FRAME` with a DLL constant `@_fsN` (`ArRaiseSite` layout, one per site): the call's position
(`Expr::Call` span, `emit_exception_return_at_call`) after a failing callee, the statement's position (`Stmt::position`,
`emit_exception_return`) after an operator error. `raise` and re-raise do not add one (`emit_exception_exit`). Taking the
error (`take_error` → `PendingError::into_text_with_frames`, `take_runtime_catchable`) appends them to the exception's frames
(strings and built-in errors become exceptions first) and sets `Interpreter::native_frame_due`, so the VM frame that called
the compiled function adds its failing statement's frame when it unwinds or catches (`add_site_frame_if_bare` /
`vm_begin_handling_at`). Gate tests check whole tracebacks with `# expect-frames: fn:line ..` (`gate/ffi/compiled_frames*.ar`).
Typed entries (`_typed`, zero-TLS, 4-2 ⅱ) carry the same sites in the `ErrSlot` itself (`n_sites` / `raised` / `sites`, see
the ErrSlot table). Callbacks that run Arrow code (`ar_call_fn`'s slow path, method calls, constructors) go through
`Interpreter::call_from_compiled` (4-2 ⅲ): it pushes `COMPILED_CALLER` on the call-name stack, so `vm_call_failed` does not
add the caller's (positionless) frame — the calling generated code adds its own. `call_value_from_compiled` also names the
callee's frame after the function. Callback errors add the frame of the failing call too (4-3 ⅰ).

- **Interpreter entries** (`eval/native.rs`, both function paths, and the method entry `call_native_method_at`) call
  `take_error()` after every native call (one state read; the taking path is `#[cold]`). ⚠ Before #28 the function entries looked at the pending
  raise only when the result was `-2`, so an `int`-returning function (its `_tl` boxes the raw `-2`) returned `-2`.
- **Direct calls between compiled functions** (`call_impl` / `_pre` / `_fast` / `_blk` / `_own` / `_str` / `_tup`): every internal
  variant returns `{ i64 status, T }` (T = its old return type; object_memory_plan.md 4-1 ⅰ, `llvm_codegen/status_ret.rs`):
  status 1 marks an exception exit (the body's `ret` lines carry `; exc-ret`, `wrap_status_rets` turns them into the pair),
  (the value is then `-2` / `0.0` / (null, -2) and nobody reads it); the public entries return the same status to the exe (4-1 ⅱ). If the callee may raise, the caller compares the status with 0 right after the call (after `rewind_after_call`,
  so the rewind's `phi` keeps its blocks) and returns at once when it is set (`check_exc_after_call`; before 4-1 it read the
  thread's pending flag). An error of a callback leaves through the same status (4-3 ⅰ). "May raise" (`failing_fns`) is a fixpoint in
  `generate_llvm_module`, next to `pushing_fns`: a function whose body has `raise`, or that directly calls a may-raise
  function. `_fast` bodies are tracked separately (key `<sym>#fast`). Functions with no `raise` reachable through
  direct calls get no check (the `speed_modes` kernels' IR is byte-identical).
- Errors of a **callback** (4-3 ⅰ): the return value says that it failed and the generated code leaves right after the call
  (`check_cb_error`; see "Failure convention"), so nothing runs after an error, as in the VM. ⚠ This replaced the decision of
  known_bugs.md #38 (2026-11-24: the code kept running and only `raise` was checked) and the round counters of #53. One
  comparison of the return value costs nothing measurable: the kernels k1–k6 ran 1.07 / 1.07 / 1.10 / 1.24 / 1.02 / 0.97× as fast as
  before (noise 0.98–1.04).
- typed variants (`_typed`, zero-TLS) never call `_impl`; they propagate through the `ErrSlot` status.
- **Inside a `try` body** (speed_plan.md 2-23, `gen_try` in `stmt.rs`) the same checks jump
  to the handler instead of returning (`emit_exception_return` walks `try_stack`: it ends every
  `TryKind::Handling` it leaves, drops the iterators and method contexts opened inside the `try`, and branches to the
  innermost `TryKind::Body`). A body with nothing that can fail gets nothing but one check before the `try` (an error left by
  earlier code must not be caught by this `except`). The landing pad first calls `catch_pending`
  (object_memory_plan.md 3-20 ⅸ): an exception built where it was raised (`PendingError::Thrown` of an instance) or a runtime
  error's class descriptor + text (`Builtin`, turned into an object by `raise_site::builtin_exception_value` from the
  thread's registered built-in exception classes) goes onto the handling stack without the interpreter; anything else
  (interpreter-path text, CPython exceptions) stays pending and the code calls `catch_exception` (−1 = not an exception: return from the function without running `finally`, like the VM), whose handle goes into the
  slot `%_excN`. The handlers then test the handled exception in order: `handled_is` (the compile-time descriptor
  entry; 2 = undecided) and, when needed, `exc_match` by name with a handle; `as e` and the name test get the handle from
  the slot or make it from `handled_addr` (borrowed address) + `obj_to_handle` (`handled_handle`). When none
  matches the code re-raises with `reraise` (the bare `raise` too). Handler bodies and the exceptional path of `finally` are
  `TryKind::Handling` and call `end_handling` on every exit (object_memory_plan.md 3-20 ⅶ: the
  stack of exceptions being handled is thread state in `interpreter/handling.rs`, shared with the VM and generators). `finally` bodies are copied onto the normal path, the
  exceptional path and every `return` / `break` / `continue` / `block_return` that leaves the `try` (`emit_finallys`: the
  copy sees only the loops / blocks around the `try`, its iterators are dropped first, and the name tables are restored
  afterwards — known_bugs.md #64 is the same rule in the VM). The exception path saves the arena at the landing pad and
  rewinds it at each exit (`begin_handler_region` / `rewind_handler`), so a loop that never raises does not need a per-round
  rewind; this is dropped when a handler stores a handle into an outer variable or leaves by `return` / `break` /
  `continue` / `block_return` / an error. typed and `_blk` variants are discarded for a function with `try`.

---

## Speedup Summary

Measured 2026-12-21 on a Ryzen 7 7730U with `scripts/speed_modes.ps1` (0.14.3, object layout 12; the kernels of
`examples/bench/speed_modes/`; medians of 7 runs):

| Kernel | Compiled vs. VM | Compiled vs. CPython 3.12 |
|--------|----------------:|--------------------------:|
| k1 number methods of an instance | 148× | 93× |
| k2 loop over `list[Body]` | 107× | 71× |
| k3 appending to a `list[float]` | 43× | 24× |
| k4 string concatenation | 28× | 21× |
| k5 constructing instances | 5.0× | 8.6× |
| k6 the VM calling compiled methods | 2.8× | 1.4× |

What is still slow is what still goes through a callback: operations on values whose layout the static type does not decide, and
`x in <list>`, list literals, enum comparisons, `raise` (about 0.7 µs with its `except`; CPython 0.14 µs). `scripts/handle_census.ps1 -Dynamic` counts the calls.
