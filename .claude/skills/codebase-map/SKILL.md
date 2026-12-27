---
name: codebase-map
description: Use when you need to know where a file, module, or subsystem lives in the Arrow repository (Rust src/, Python impl_python/, examples/, vscode-extension/), or what a given module is responsible for. Includes per-file line counts for partial-read decisions. Read this before navigating an unfamiliar part of the tree instead of globbing blindly.
---

# Codebase Map

Two layers, maintained differently:

1. **Module Roles** (below) — hand-maintained at **directory level**, so file renames inside a
   module don't invalidate it. Update a role line when a directory's responsibility changes or a
   directory is added/removed.
2. **File Tree** (bottom) — **auto-generated**. Never hand-edit between the AUTO-TREE markers;
   after creating / moving / renaming / deleting files, rerun `./scripts/generate-codebase-map.ps1` from
   the repo root. Line counts are in parentheses — use them to plan partial reads (for files over
   ~300 lines, Grep for the anchor function and Read only that region with offset/limit).

## Module Roles

### Repo root
- `implementation_logs/` — 計画・実装ログ・引き継ぎ文書（`BYTECODE_VM_PLAN.md` / `IMPLEMENTATION_LOG.md` / `FUTURE_FEATURE.md` ほか）
- `docs/spec.md` — 言語仕様の概要（日本語）。⚠ **残タスクはここに書かない**（正本は `implementation_logs/FUTURE_FEATURE.md`）
- `ar_config.json` — interpreter config (e.g. `rust.crates_path` for `import[rs]`)
- `_archive/` — 役目を終えたスクリプトの退避先（理由と代替は `_archive/README.md`）
- `scripts/` — 検証・計測スクリプト（何をいつ走らせるかは `CLAUDE.md`）。`generate-codebase-map.ps1` もここ

### src/ — Rust implementation (primary)
- Root files: `main.rs` thin entry of `arrow.exe` (calls `lib.rs`'s `main`); `lib.rs` module tree and run pipeline (`run_program` = `cli::prepare` + `run_prepared`); `cli.rs` what only `arrow.exe` uses (command line, `prepare` = lex/parse/expand/check, `--compile`…, feature `vm` only); `program_image.rs` / `image_codec.rs` the processed form of a standalone program that is read at start-up instead of its sources (full_compile_plan.md 6-2); `linked.rs` the symbol table and entry of a program whose machine code is linked into the exe (6-7); `repl.rs` REPL; `token.rs` Token enum + Span;
  `ast/` AST node definitions; `interpreter.rs` re-export shim for `interpreter/`;
  `module_path.rs` **the import search rule** (CPython: absolute from the entry dir, relative from the
  file) and per-file module names — shared by the parser (every `[lang]`) and the runtime;
  `import_fs.rs` **the only place import processing touches the outside world** (files, env vars,
  cwd, Python's lib dirs) — the editor's wasm swaps it for host calls, so import code must not call
  `std::fs` / `std::env` directly; `arc_format.rs` the `.arc` file format reader (the embedded source,
  read by the import code in both builds)
- `cpp_header/` — reads **types** from C/C++ headers for `import[cpp-dll]`/`import[cpp-lib]`
  (`CType`/`CStructDef`/`CFnSig`, header parser, typedef loader, `cpp_config`). Split out of
  `interpreter/cpp_bridge` so the editor's wasm can use it; fs goes through `import_fs`
- `rs_crate/` — reads **types** from a Rust crate's source for `import[rs]` (`find_config`,
  `scan_all_sigs`, `make_stubs`, `load_types` = types only, no `cargo build`). Split out of
  `partial_compiler/rs_loader` for the editor's wasm
- `lexer/` — tokenizer: scan loop, keyword recognition (`lex_word()` in `keyword.rs`),
  literal/operator/symbol scanning, indentation tracking
- `parser/` — recursive-descent parser; imported-module loading happens here at parse time
  - `stmts/` — statement parsing (`core.rs` holds the `parse_stmt()` dispatch)
  - `exprs.rs` — expression precedence chain
  - `classes.rs` / `types.rs` — class/trait parsing, type-annotation parsing
  - `imports/` — `import[lang]` parsing + module resolution, **also used by the editor's wasm**
    (file access through `import_fs`; `packages.rs` the CPython package semantics: chains, binding,
    `from . import x`); `import_syntax.rs` — the `..a.b` module-path syntax
  - `cs_assembly/` — .NET DLL metadata reading (types for `import[cs-dll]`/`import[cs-proc]`
    and `--compile-cs` stub generation); pure Rust, so the editor's wasm includes it too
- `type_check/` — static type checker (runs between parse and exec)
  - `mod.rs` — ファサードのみ: `TypeChecker::check` / `check_with_warnings` + 組み込み登録。
    状態は3つのサブ構造体に分割され、相互依存はない
  - `registry/` — 宣言索引 `TypeRegistry`（クラス/trait/protocol/関数）。`builder.rs` の
    収集パスだけが書き込め、検査中は読み取り専用
  - `state.rs` — `CheckState`（スコープスタック・現在の関数/クラス・`block_return` 禁止深さ）
  - `diagnostics.rs` — `Diagnostics`（収集されたエラー・警告）
  - `stmt/` — statement checking (`check.rs` holds `check_stmt()`)
  - `members.rs` — 型のメンバー解決と Intersection 適合検査
  - `infer.rs` / `types.rs` / `call_check.rs` / `binop.rs` — inference, `InferredType`,
    call-site checking, operator typing
- `interpreter/` — tree-walk interpreter
  - `exec/` — statement execution (`dispatch.rs` holds `exec()`)
  - `eval/` — expression evaluation (`core.rs` holds `eval()`)
  - `functions/` / `classes/` / `value/` / `ops/` — calls & closures/generators,
    class/instance/method dispatch, runtime `Value` types, operator implementations
  - `native_api/` — ABI handle arena + `ArCallbacks` passed to native DLLs
  - `cpp_bridge/` — C/C++ interop at run time: wrapper codegen, shim compile driver, the
    runtime methods of `CType`/`CStructDef` (header parsing itself is in `cpp_header/`)
  - `templates.rs` — template instantiation (`subst_stmt` / `subst_expr` clone-walk)
  - `ast_value.rs` — AST→Value reflection
  - `tests/` — interpreter integration tests, one file per topic
- `partial_compiler/` — `--compile` subsystem: `module_compiler.rs` orchestration + codegen
  eligibility; `llvm_codegen/` code generation (LLVM IR text → clang → DLL); `rs_loader/`
  `import[rs]` crate loader (builds the wrapper DLL with `cargo`; the type scanning is `rs_crate/`); `stub_gen.rs` `.ars` stub emission
- `built_in_stab/` — `.ars` stubs for built-ins. **`builtins.ars` is the single declaration of the
  built-in functions**: embedded by `type_check/builtins.rs` (return types, `range`/`len` signatures)
  and handed to the VS Code extension through the wasm (`ar_builtins`). The other `.ars` files
  there are reference only — nothing loads them
- `frontend_tests/` — lexer / parser / type-check tests

### impl_python/ — Python mirror implementation
Mirrors `src/` layer-by-layer (`lexer/`, `parser/`, `type_check/`, `interpreter/`,
`partial_compiler/`). Keep synchronized with Rust changes and update the `# git SHA:` header
lines in touched files (see regulations).

### crates/arrow-frontend/ — the editor's analysis engine
The Arrow frontend (`src/lexer`, `src/parser`, `src/type_check`) pulled in with `#[path]` and
built for `wasm32-unknown-unknown`. A separate crate because the root package depends on
`pyo3` / `libloading`, which do not build for wasm — those live entirely in `src/interpreter/`.
`analyze.rs` turns a parse + type-check into the JSON the extension consumes; `wasm.rs` is the
plain `extern "C"` ABI (no `wasm-bindgen`, so no extra toolchain).

### crates/arrow-core/ — the runtime lib without the VM
Only a `Cargo.toml`: the same `src/` compiled as a second package with the feature `vm` off (full_compile_plan.md 6-3, D-20).
Bytecode, its compiler, `cli.rs`, the REPL and the debugger's window are left out; `src/vm/absent.rs` supplies the names the
rest still mentions (`Chunk` is a type without values). A package of its own because cargo merges the features of one package
within a build. The auxiliary DLL and the one-exe base link it (6-5).

### crates/arrow-runtime/ — the auxiliary DLL (`arrow_runtime.dll`)
A workspace member (`cargo build --release -p arrow-runtime`) that wraps `arrow-core` (no VM; 6-5) as a cdylib exporting only
`arrow_run_entry` (run an entry `.arc`) and `arrow_runtime_version` (full_compile_plan.md 3-3). All logic is `arrow_core::run_entry` /
`arrow_core::runtime_version` in `src/lib.rs`. `tests/run_entry.rs` loads the DLL like the launcher does (`cargo test -p arrow-runtime`).

### crates/arrow-launcher/ — the launcher (`arrow_launcher.exe`)
A workspace member without the VM (does not depend on `arrow`; full_compile_plan.md 3-4). `arrow --standalone` copies it into the
output folder as `<entry>.exe`; it reads `modules/standalone.json` next to itself, checks the DLL's version and calls
`arrow_run_entry`. `tests/launch.rs` builds such a folder by hand (`cargo test -p arrow-launcher`).

### vscode-extension/
**Contains no Arrow-language logic** — all analysis comes from the wasm frontend above.
- `src/` — `extension.ts` activation/wiring; `frontend.ts` wasm loader; `wasm_providers.ts` all
  seven language-feature providers; `debug_runner.ts` + `vscode_mock.ts` (see the
  `vscode-debug-runner` skill)
- `builtins.ars` — built-in stubs, parsed by the real parser (bodies must be `pass`, not `...`)
- `syntaxes/arrow.tmLanguage.json` — TextMate grammar (keyword highlighting; still hand-maintained)
- `stress.js` — all-examples provider regression sweep
- `make-vsix.ps1` — rebuild the wasm + compile TS + package the VSIX (mandatory after changes)

### examples/ — feature-grouped examples (`*_error.ar` = error demos)
`basics/` core syntax; `typing/` type system; `classes/`; `collections/`; `exceptions/`;
`async/`; `interop/` `import[...]` demos + test modules + interop projects; `bench/` benchmarks;
`apps/` larger apps (spider solitaire); `practical_examples/`; `DxLib/` game-library interop;
`archived/` old examples kept for reference.

## File Tree (auto-generated)

Refresh with `./scripts/generate-codebase-map.ps1`. Do not edit by hand.

<!-- BEGIN AUTO-TREE -->
```text
src/  (624 files, 238124 lines)
  alloc.rs (112)
  ar_config.rs (301)
  arc_format.rs (372)
  ast_rewrite.rs (300)
  build_id.rs (107)
  build_target.rs (157)
  builtin_names.rs (162)
  bundle.rs (171)
  cb_count.rs (123)
  cli.rs (597)
  decl_names.rs (264)
  default_fns.rs (207)
  dep_syntax.rs (279)
  diag_out.rs (302)
  expr_walk.rs (208)
  image_codec.rs (754)
  import_fs.rs (589)
  interpreter.rs (1614)
  lib.rs (675)
  linked.rs (109)
  live_tasks.rs (37)
  main.rs (5)
  mem_dll.rs (449)
  mem_so.rs (106)
  module_path.rs (440)
  native_target.rs (130)
  nested_defs.rs (88)
  obj_census.rs (113)
  prof.rs (558)
  program_image.rs (229)
  py_stubs.rs (63)
  py_stubs_generated.rs (90)
  readonly_fns.rs (547)
  repl.rs (235)
  run_report.rs (59)
  shared_text.rs (493)
  stack_overflow.rs (156)
  stmt_walk.rs (392)
  syntax_cov.rs (383)
  target_parts.rs (326)
  template_subst.rs (852)
  token.rs (590)
  toplevel_code.rs (168)
  ast/
    auto_init.rs (79)
    cells.rs (328)
    dependent.rs (46)
    expr.rs (529)
    mod.rs (386)
    stmt.rs (665)
  built_in_stab/
    basic_traits.ars (96)
    built_in_const.ars (2)
    built_in_type.ars (33)
    builtins.ars (540)
    error.ars (77)
  builtin_names/
    tests.rs (31)
  cli/
    build_args.rs (135)
  cpp_header/
    config.rs (369)
    mod.rs (19)
    target.rs (207)
    typedef_loader.rs (414)
    types.rs (449)
    header_parser/
      decls.rs (602)
      fn_ptr_param_tests.rs (49)
      mod.rs (247)
      preprocess.rs (254)
      ptr_protocol_tests.rs (62)
      structs.rs (378)
      system_types_tests.rs (88)
      tests.rs (221)
    types/
      tests.rs (144)
  frontend_tests/
    lexer_tests.rs (440)
    mod.rs (6)
    parser_tests.rs (873)
    parser_tests/
      alias.rs (182)
      metafn.rs (366)
      traits.rs (346)
    type_check_tests/
      access.rs (258)
      annotations.rs (449)
      bridge_mutability.rs (146)
      calls.rs (538)
      comparison.rs (237)
      decorators_generics.rs (336)
      generators.rs (168)
      guards_fntype.rs (417)
      mod.rs (55)
      modules.rs (366)
      protocols.rs (216)
      ptr_types.rs (92)
      py_collections.rs (117)
      union_types.rs (512)
      variables.rs (824)
  interpreter/
    ast_value.rs (747)
    async_mgr.rs (714)
    built_in_types.rs (430)
    copy_stats.rs (168)
    cs_dll_runtime.rs (527)
    cs_dll_runtime_stub.rs (68)
    cs_proc_runtime.rs (178)
    cs_proc_runtime_stub.rs (52)
    cs_values.rs (505)
    debugger.rs (581)
    event_loop.rs (291)
    exceptions.rs (333)
    ffi_boundary.rs (617)
    global_block.rs (201)
    handling.rs (145)
    js_proc_runtime.rs (217)
    js_proc_runtime_stub.rs (39)
    msvc_errors.rs (112)
    native_api_stub.rs (84)
    proc_bridge.rs (227)
    proc_values.rs (247)
    protocols.rs (131)
    py_interop.rs (77)
    py_interop_stub.rs (194)
    raise_site.rs (182)
    resolver.rs (698)
    scope.rs (415)
    str_methods.rs (613)
    templates.rs (343)
    tw_stats.rs (258)
    vm_toplevel.rs (458)
    classes/
      async_manager_methods.rs (102)
      builtin_member_methods.rs (166)
      bytes_methods.rs (407)
      class_methods.rs (142)
      dict_methods.rs (137)
      fast_methods.rs (217)
      freeze.rs (242)
      frozen_list_methods.rs (86)
      instantiate.rs (634)
      list_methods.rs (75)
      lookup.rs (134)
      method_call.rs (507)
      mod.rs (227)
      object_methods.rs (444)
      ptr_methods.rs (89)
      set_methods.rs (216)
      string_methods.rs (574)
      fast_methods/
        tests.rs (141)
    cpp_bridge/
      codegen.rs (762)
      compiler.rs (769)
      mod.rs (32)
      posix_shim.rs (172)
      types.rs (339)
      codegen/
        int_width_tests.rs (115)
        tests.rs (157)
      compiler/
        shim_tests.rs (19)
        tests.rs (87)
    eval/
      attrs.rs (961)
      builtin_classes.rs (142)
      builtin_fast.rs (330)
      builtins.rs (731)
      calls.rs (1226)
      core.rs (681)
      mod.rs (169)
      native.rs (592)
      native_stub.rs (82)
      numeric.rs (398)
      open.rs (411)
      py_builtins.rs (882)
      py_property.rs (189)
      sorting.rs (356)
      subscript.rs (337)
      builtin_fast/
        tests.rs (233)
    exec/
      blocks.rs (115)
      control_flow.rs (128)
      definitions.rs (888)
      dispatch.rs (262)
      exceptions_async.rs (415)
      mod.rs (356)
      modules.rs (1057)
      native_body.rs (221)
      native_module.rs (470)
      trait_vars.rs (231)
      vars.rs (606)
    ffi_boundary/
      tests.rs (226)
    functions/
      args.rs (311)
      deepcopy.rs (445)
      execution.rs (2848)
      mod.rs (9)
      overload.rs (211)
      deepcopy/
        tests.rs (160)
    global_block/
      tests.rs (76)
    native_api/
      arena_store.rs (146)
      callbacks.rs (269)
      gen_frames.rs (248)
      mod.rs (1872)
      tests.rs (63)
      callbacks/
        arena.rs (267)
        attrs.rs (819)
        blocks.rs (473)
        calls.rs (1330)
        closures.rs (390)
        construct.rs (658)
        convert.rs (365)
        exceptions.rs (325)
        extern_calls.rs (75)
        fields.rs (253)
        forms.rs (268)
        globals.rs (91)
        iter.rs (559)
        module_init.rs (28)
        owned.rs (68)
        relay.rs (116)
        status.rs (175)
        tasks.rs (62)
        tests.rs (2995)
        values.rs (1227)
    ops/
      codecs.rs (425)
      container_binop.rs (158)
      display.rs (424)
      equality.rs (610)
      format_spec.rs (400)
      hash.rs (730)
      item_fast.rs (487)
      key_hash.rs (249)
      mod.rs (304)
      operators.rs (515)
      scalar_binop.rs (202)
      text.rs (205)
      type_test.rs (241)
      typecheck.rs (838)
      unicode_printable.rs (158)
      equality/
        eq_expr_rules.rs (48)
      item_fast/
        tests.rs (462)
      text/
        tests.rs (100)
      type_test/
        tests.rs (118)
    py_interop/
      arrow_objects.rs (684)
      calls.rs (215)
      collections.rs (432)
      convert.rs (281)
      dll.rs (491)
      errors.rs (138)
      gil.rs (205)
      modules.rs (178)
      ops.rs (310)
    tests/
      alias.rs (109)
      async_tests.rs (309)
      basics.rs (644)
      callables.rs (833)
      classes.rs (824)
      collections.rs (412)
      control_flow.rs (123)
      enum_defaults.rs (238)
      events_external.rs (53)
      exceptions.rs (637)
      expressions.rs (987)
      file_io.rs (318)
      functions.rs (261)
      hashing.rs (412)
      indexing.rs (128)
      instances.rs (706)
      iterator.rs (178)
      mod.rs (628)
      modules.rs (297)
      mustbe.rs (208)
      primitives.rs (349)
      ptr.rs (123)
      pyobject.rs (258)
      set_type.rs (366)
      unpacking.rs (698)
      classes/
        access.rs (321)
      expressions/
        escape.rs (230)
    value/
      callables.rs (1419)
      class_ptr.rs (467)
      coll_ref.rs (691)
      collections.rs (759)
      core.rs (669)
      dict_table.rs (269)
      exceptions.rs (42)
      flat.rs (104)
      init_calc.rs (62)
      inst_ref.rs (779)
      instance.rs (1945)
      list_data.rs (808)
      meta.rs (97)
      meta_projection.rs (615)
      mod.rs (56)
      native.rs (707)
      objects.rs (284)
      owned_addr.rs (311)
      ptr.rs (960)
      sh_rc.rs (413)
      share_mark.rs (201)
      tagged_slot.rs (327)
      thread_classes.rs (189)
      thread_owned.rs (223)
      thread_values.rs (370)
      class_ptr/
        tests.rs (121)
      coll_ref/
        tests.rs (175)
      core/
        size_tests.rs (8)
      dict_table/
        tests.rs (111)
      inst_ref/
        tests.rs (279)
      instance/
        c_size_tests.rs (16)
        direct_access_tests.rs (137)
      list_data/
        num_vec.rs (165)
        obj_run.rs (251)
        tests.rs (268)
      native/
        marshal_tests.rs (117)
        tests.rs (42)
      ptr/
        tests.rs (355)
      sh_rc/
        tests.rs (117)
      tagged_slot/
        tests.rs (108)
      thread_classes/
        tests.rs (78)
      thread_owned/
        tests.rs (130)
      thread_values/
        tests.rs (96)
  lexer/
    chars.rs (103)
    editor_tokens.rs (153)
    keyword.rs (162)
    literal.rs (430)
    math.rs (328)
    mod.rs (26)
    scan.rs (456)
    symbol.rs (73)
  mem_dll/
    tests.rs (105)
  meta_expand/
    code.rs (333)
    mod.rs (711)
    modules.rs (150)
    monomorph.rs (806)
    ordinary.rs (376)
    shared_instances.rs (144)
    tests.rs (537)
    type_homes.rs (153)
    walk.rs (602)
    tests/
      code.rs (420)
      modules.rs (169)
      projections.rs (645)
      templates.rs (549)
  parser/
    classes.rs (618)
    dependent.rs (208)
    editor_hooks.rs (547)
    editor_index.rs (427)
    exprs.rs (968)
    import_syntax.rs (87)
    mod.rs (499)
    py_import_links.rs (226)
    py_stub_extract.rs (845)
    subscript_call.rs (253)
    types.rs (666)
    classes/
      annotations.rs (171)
      finalize.rs (488)
    cs_assembly/
      export_gen.rs (422)
      metadata.rs (318)
      mod.rs (307)
      model.rs (284)
      parse.rs (381)
      signature.rs (373)
      stub_gen.rs (377)
      xml_docs.rs (115)
      parse/
        probe_tests.rs (148)
    exprs/
      fstring.rs (294)
      literals.rs (283)
    imports/
      ar_modules.rs (401)
      cpp.rs (402)
      cs_js_modules.rs (258)
      dispatch.rs (414)
      editor_kinds.rs (254)
      mod.rs (86)
      packages.rs (295)
      py_modules.rs (621)
      standalone.rs (74)
    py_stub_extract/
      classes.rs (499)
      tests.rs (463)
      type_text.rs (344)
    stmts/
      assignment.rs (195)
      control_flow.rs (187)
      core.rs (454)
      definitions.rs (273)
      functions.rs (321)
      metafn.rs (352)
      mod.rs (37)
  partial_compiler/
    linker.rs (191)
    mod.rs (27)
    module_compiler.rs (718)
    standalone.rs (901)
    stub_gen.rs (361)
    llvm_codegen/
      blk.rs (968)
      bytes_views.rs (223)
      call_args.rs (135)
      cb_census.rs (428)
      cb_entries.rs (689)
      cells.rs (345)
      class_descs.rs (230)
      coll_inline.rs (538)
      context.rs (3278)
      cursor_locals.rs (362)
      dict_inline.rs (833)
      distinct_names.rs (303)
      expr.rs (694)
      extern_fns.rs (354)
      field_views.rs (510)
      fn_aliases.rs (153)
      for_mut.rs (61)
      forms.rs (603)
      function.rs (1065)
      gens.rs (259)
      heap_ops.rs (685)
      int_ext.rs (90)
      len_variant.rs (221)
      lift.rs (751)
      mod.rs (2935)
      module_globals.rs (538)
      module_init.rs (175)
      num.rs (983)
      obj_lists.rs (222)
      owned.rs (412)
      owned_dicts.rs (558)
      owned_lists.rs (886)
      owned_locals.rs (1151)
      owned_returns.rs (395)
      owned_stores.rs (472)
      pinned.rs (104)
      public_names.rs (129)
      self_rewind.rs (461)
      self_zero.rs (207)
      spec.rs (499)
      spec_tests.rs (346)
      src_names.rs (95)
      status_ret.rs (127)
      stmt.rs (3019)
      str_fields.rs (400)
      str_locals.rs (613)
      str_returns.rs (228)
      str_views.rs (479)
      tag_dispatch.rs (174)
      tagged_stores.rs (473)
      tagged_views.rs (409)
      target_tests.rs (44)
      tasks.rs (162)
      tests.rs (6846)
      text_cmp.rs (201)
      text_ops.rs (513)
      text_repeat.rs (143)
      text_runs.rs (105)
      tup_returns.rs (301)
      tuple_locals.rs (340)
      type_tests.rs (360)
      vm_only.rs (195)
      expr/
        builtins.rs (211)
        calls.rs (1269)
        direct_calls.rs (538)
        dispatch.rs (612)
        fields.rs (274)
        len_of.rs (271)
        methods.rs (662)
        ops.rs (603)
      owned_tests/
        instances.rs (622)
        lists_strs.rs (691)
        mod.rs (470)
    module_compiler/
      private_temp_dir_tests.rs (29)
      tests.rs (255)
    rs_loader/
      codegen.rs (672)
      loader.rs (205)
      mod.rs (44)
      codegen/
        tests.rs (27)
    standalone/
      tests.rs (280)
  program_image/
    runtime_tree.rs (461)
  readonly_fns/
    tests.rs (179)
  rs_crate/
    mod.rs (216)
    parse.rs (857)
    stubs.rs (220)
    parse/
      probe_tests.rs (80)
  shared_text/
    tests.rs (197)
  type_check/
    annotations.rs (646)
    binop.rs (637)
    binop_types.rs (352)
    builtin_members.rs (264)
    builtin_method_sigs.rs (317)
    builtin_method_types.rs (308)
    builtins.rs (230)
    call_check.rs (212)
    decorator.rs (154)
    diagnostics.rs (125)
    errors.rs (497)
    infer.rs (489)
    members.rs (274)
    mod.rs (795)
    names.rs (248)
    overload_groups.rs (144)
    scope.rs (879)
    state.rs (528)
    type_subst.rs (119)
    type_utils.rs (869)
    types.rs (831)
    call_check/
      args.rs (536)
      builtin_calls.rs (384)
      callables.rs (215)
      methods.rs (300)
      overloads.rs (260)
      py_values.rs (27)
      receiver.rs (180)
      steps.rs (379)
      templates.rs (239)
    errors/
      annotation.rs (271)
      call.rs (291)
      definition.rs (158)
      dependent.rs (90)
      mutability.rs (137)
      operation.rs (227)
      warning.rs (83)
    infer/
      attr.rs (483)
      binary.rs (78)
      block_exprs.rs (165)
      calls.rs (45)
      containers.rs (428)
      conversions.rs (330)
      fn_types.rs (175)
      names.rs (209)
      subscript.rs (122)
      unary.rs (119)
    refine/
      asked.rs (678)
      breaks.rs (144)
      build.rs (241)
      calls.rs (888)
      checked.rs (330)
      coded.rs (681)
      codes.rs (561)
      decl.rs (495)
      effects.rs (527)
      eval.rs (769)
      flow.rs (450)
      flow_tests.rs (457)
      linear.rs (749)
      loops.rs (566)
      lower.rs (939)
      mod.rs (118)
      reach.rs (945)
      shapes.rs (374)
      sigs.rs (838)
      state.rs (219)
      terms.rs (403)
      tests.rs (281)
      ty.rs (592)
      value.rs (944)
      calls/
        builtins.rs (365)
        implements.rs (233)
        solve.rs (376)
        writes.rs (223)
      flow/
        fits.rs (545)
        ifaces.rs (231)
        scopes.rs (282)
        stmts.rs (565)
      lower/
        runtime.rs (201)
      reach/
        asked.rs (69)
        frames.rs (221)
        pure.rs (493)
        targets.rs (294)
      sigs/
        names.rs (110)
        plan.rs (217)
        traits.rs (314)
        values.rs (152)
    registry/
      builder.rs (581)
      builtin_entries.rs (119)
      collect_import.rs (118)
      declarations.rs (228)
      mod.rs (531)
      scopes.rs (177)
      signature.rs (86)
      value_types.rs (81)
    stmt/
      check.rs (305)
      mod.rs (7)
      modules.rs (586)
      protocol.rs (583)
      resolve.rs (446)
      check/
        assign.rs (562)
        bindings.rs (228)
        branches.rs (662)
        definitions.rs (233)
        exceptions.rs (65)
        fallthrough.rs (167)
        field_types.rs (154)
        functions.rs (443)
        imports.rs (146)
        jumps.rs (134)
        loops.rs (112)
        bindings/
          tests.rs (103)
    types/
      annotation.rs (353)
      builtin_type_names_tests.rs (50)
  vm/
    absent.rs (103)
    call_mask.rs (68)
    chunk.rs (518)
    depth.rs (23)
    disasm.rs (247)
    mod.rs (79)
    op.rs (624)
    op_prof.rs (284)
    operands.rs (190)
    peephole.rs (312)
    run.rs (977)
    type_tag.rs (90)
    compiler/
      block_expr.rs (194)
      calls.rs (600)
      code.rs (303)
      collections.rs (170)
      control.rs (345)
      decl_stmt.rs (387)
      decls.rs (370)
      diag.rs (148)
      entry.rs (408)
      expr.rs (315)
      flow.rs (276)
      fuse.rs (424)
      ident.rs (274)
      kinds.rs (213)
      loops.rs (338)
      mod.rs (174)
      mode_tests.rs (35)
      names.rs (524)
      slots.rs (152)
      stmt.rs (281)
      stmt_assign.rs (475)
    op/
      size_tests.rs (18)
      type_tag_tests.rs (39)
    run/
      attr_ops.rs (215)
      call_ops.rs (568)
      exec_op.rs (939)
      hot.rs (433)
      item_ops.rs (175)
      iter_ops.rs (143)
      op_helpers.rs (479)
      rare_ops.rs (271)
      scalar_ops.rs (691)
      test_ops.rs (110)

impl_python/  (50 files, 16992 lines)
  __init__.py (0)
  __main__.py (92)
  ast.py (621)
  repl.py (55)
  token.py (372)
  interpreter/
    __init__.py (33)
    builtins.py (1196)
    cs_dll_runtime.py (291)
    cs_proc_runtime.py (243)
    encoding.py (73)
    env.py (139)
    exceptions.py (65)
    interpreter.py (3120)
    native_api.py (515)
    value.py (916)
    cpp_bridge/
      __init__.py (29)
      compiler.py (408)
      config.py (114)
      header_parser.py (760)
      loader.py (652)
      types.py (148)
  lexer/
    __init__.py (21)
    chars.py (28)
    keyword.py (40)
    literal.py (115)
    math.py (6)
    scan.py (194)
    symbol.py (149)
  parser/
    __init__.py (137)
    classes.py (335)
    cs_assembly.py (831)
    exprs.py (476)
    imports.py (573)
    stmts.py (634)
    types.py (308)
  partial_compiler/
    __init__.py (12)
    codegen.py (11)
    module_compiler.py (11)
    rs_loader.py (1408)
    stub_gen.py (11)
  type_check/
    __init__.py (102)
    binop.py (84)
    call_check.py (208)
    decorator.py (71)
    errors.py (200)
    infer.py (190)
    scope.py (67)
    stmt.py (511)
    type_utils.py (82)
    types.py (335)

vscode-extension/  (10 files, 3615 lines; src/ + syntaxes/ only)
  src/
    analysis_store.ts (564)
    debug_runner.ts (352)
    extension.ts (266)
    frontend.ts (288)
    receiver_types.ts (138)
    vscode_mock.ts (292)
    wasm_host.ts (221)
    wasm_providers.ts (839)
  syntaxes/
    arrow.tmLanguage.json (647)
    arrow-stub.tmLanguage.json (8)

examples/  (recursive .ar counts per category)
  __pycache__/ (0 .ar)
  apps/ (4 .ar)
  archived/ (72 .ar)
  async/ (15 .ar)
  basics/ (225 .ar)
  bench/ (37 .ar)
  classes/ (90 .ar)
  collections/ (38 .ar)
  debugger/ (6 .ar)
  exceptions/ (19 .ar)
  interop/ (394 .ar)
  practical_examples/ (9 .ar)
  repl/ (0 .ar)
  test_modules/ (0 .ar)
  typing/ (158 .ar)
  (2 loose .ar at top level)

scripts/  (検証・計測スクリプト。何をいつ走らせるかは CLAUDE.md)
  ab_bench.ps1 (116)
  ab_bench_modes.ps1 (165)
  annot_diff.ps1 (58)
  annot_unresolved.ps1 (92)
  check_examples.ps1 (63)
  check_native_ir_abi.ps1 (92)
  check_ptr_protocol.ps1 (118)
  check_time.ps1 (78)
  clean_build_artifacts.ps1 (174)
  compare_bytecode.ps1 (42)
  compare_import_paths.ps1 (66)
  compare_native_ir.ps1 (163)
  compare_outputs.ps1 (48)
  compare_python_impl.ps1 (713)
  compare_tm_grammar.ps1 (124)
  compare_wasm_frontend.ps1 (378)
  compile_arcs.ps1 (130)
  copy_stats.ps1 (203)
  cpp_cache_isolation.ps1 (142)
  debug_session.ps1 (163)
  dependent_types.ps1 (77)
  dump_native_ir.ps1 (92)
  force_gate.ps1 (114)
  gate_ab.ps1 (159)
  gate_expect.ps1 (49)
  gate_fresh_arc.ps1 (30)
  gate_judge.ps1 (240)
  gate_kinds.ps1 (68)
  gate_run.ps1 (262)
  gates_every_time.ps1 (102)
  gen_builtin_py_stubs.ps1 (14)
  generate-codebase-map.ps1 (115)
  handle_census.ps1 (209)
  hash_eq_identity.ps1 (151)
  native_coverage.ps1 (138)
  native_slowdown.ps1 (117)
  obj_census.ps1 (176)
  op_slope.ps1 (46)
  prof_attr_ic.ps1 (104)
  prof_dist.ps1 (180)
  prof_stacks.ps1 (200)
  py_boundary_bench.ps1 (70)
  release.ps1 (319)
  release_smoke.ps1 (97)
  repl_session.ps1 (77)
  run_extension_debug.ps1 (92)
  scan_examples.ps1 (63)
  speed_milestones.ps1 (158)
  speed_modes.ps1 (431)
  speed_vs_python.ps1 (188)
  stale_doc_refs.ps1 (182)
  standalone_gate.ps1 (813)
  str_append_bench.ps1 (31)
  structure_check.ps1 (23)
  syntax_cov.ps1 (220)
  test_build_gate.ps1 (97)
  tw_stats.ps1 (108)
  type_obligations.ps1 (171)

implementation_logs/  (計画・実装ログ・引き継ぎ文書)
  bench_baseline.md (68)
  bug_fix.md (911)
  BUGFIX_B1_B13.md (250)
  BYTECODE_VM_PLAN.md (1026)
  comptime_metafn_design.md (973)
  copy_alloc_speed_plan.md (653)
  cs_event_fire_plan.md (170)
  dependent_types_examples.md (154)
  dependent_types_log.md (434)
  dependent_types_plan.md (74)
  diagnostic_position_plan.md (289)
  EDITOR_EXTERNAL_TYPES_PLAN.md (509)
  editor_import_resolution_plan.md (293)
  embedded_let_plan.md (54)
  enum_member_type_plan.md (224)
  eval_core_extraction_plan.md (186)
  ffi_value_exchange_plan.md (1851)
  full_compile_log.md (1758)
  FUTURE_FEATURE.md (558)
  gate_speed_plan.md (856)
  IMPLEMENTATION_LOG.md (9882)
  IMPORT_RESOLUTION_PLAN.md (103)
  known_bugs.md (299)
  KNOWN_BUGS_LOG.md (285)
  known_problems.md (12)
  layout_plan.md (52)
  name_scope_plan.md (605)
  native_object_access_plan.md (634)
  native_slowdown_analysis.md (230)
  object_memory_1_3_upper_bound.md (98)
  object_memory_log.md (442)
  pandas_import_plan.md (492)
  PHASE_R1_RESULTS.md (741)
  PHASE5_PLAN.md (427)
  python_builtins_plan.md (596)
  python_converter_coverage.md (1090)
  PYTHON_CONVERTER_LOG.md (1204)
  PYTHON_IMPL_SYNC_PLAN.md (207)
  REFACTORING_HANDOFF.md (133)
  remaining_callbacks_2026-12-21.md (288)
  speed_breakdown_2026-11-25.md (97)
  speed_breakdown_2026-11-30.md (115)
  speed_vs_python_2026-11-25.md (126)
  speed_vs_python_2026-11-30.md (232)
  speed_vs_python_2026-12-03.md (137)
  structure_log.md (55)
  trait_equality_plan.md (135)
  type_binding_enforcement_plan.md (1826)
  type_check_redesign.md (5118)
  VSCODE_LEXER_UNIFICATION_PLAN.md (439)
  VSIX_update_plan.md (386)

(repo root)
  ar_config.json (38)
  CLAUDE.md (247)
  README.md (386)
```
_Generated 2026-12-28 by generate-codebase-map.ps1_
<!-- END AUTO-TREE -->
