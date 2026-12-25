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
- Root files: `main.rs` entry point / CLI; `repl.rs` REPL; `token.rs` Token enum + Span;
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
src/  (593 files, 229264 lines)
  alloc.rs (112)
  ar_config.rs (301)
  arc_format.rs (250)
  builtin_names.rs (172)
  cb_count.rs (125)
  decl_names.rs (245)
  dep_syntax.rs (279)
  diag_out.rs (289)
  expr_walk.rs (208)
  import_fs.rs (344)
  init_moves.rs (224)
  interpreter.rs (1475)
  live_tasks.rs (37)
  main.rs (944)
  module_path.rs (372)
  obj_census.rs (111)
  prof.rs (558)
  py_stubs.rs (63)
  py_stubs_generated.rs (90)
  readonly_fns.rs (544)
  repl.rs (249)
  shared_text.rs (493)
  stmt_walk.rs (418)
  syntax_cov.rs (385)
  template_imports.rs (153)
  template_subst.rs (884)
  thread_stack.rs (199)
  token.rs (588)
  walk_mut.rs (215)
  ast/
    auto_init.rs (79)
    cells.rs (321)
    dependent.rs (43)
    expr.rs (530)
    mod.rs (392)
    stmt.rs (655)
  built_in_stab/
    basic_traits.ars (96)
    built_in_const.ars (2)
    built_in_type.ars (33)
    builtins.ars (542)
    error.ars (77)
  builtin_names/
    tests.rs (31)
  cpp_header/
    config.rs (355)
    mod.rs (19)
    target.rs (185)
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
    lexer_tests.rs (479)
    mod.rs (6)
    parser_tests.rs (926)
    parser_tests/
      alias.rs (182)
      metafn.rs (366)
      traits.rs (346)
    type_check_tests/
      access.rs (258)
      annotations.rs (484)
      bridge_mutability.rs (146)
      calls.rs (538)
      comparison.rs (237)
      decorators_generics.rs (336)
      generators.rs (168)
      guards_fntype.rs (417)
      let_mut.rs (96)
      mod.rs (56)
      modules.rs (366)
      protocols.rs (216)
      ptr_types.rs (92)
      py_collections.rs (117)
      union_types.rs (512)
      variables.rs (824)
  interpreter/
    ast_value.rs (747)
    async_mgr.rs (664)
    built_in_types.rs (427)
    copy_stats.rs (168)
    cs_dll_runtime.rs (527)
    cs_dll_runtime_stub.rs (68)
    cs_proc_runtime.rs (176)
    cs_proc_runtime_stub.rs (52)
    cs_values.rs (505)
    debugger.rs (569)
    event_loop.rs (301)
    exceptions.rs (319)
    ffi_boundary.rs (617)
    handling.rs (145)
    js_proc_runtime.rs (217)
    js_proc_runtime_stub.rs (39)
    msvc_errors.rs (112)
    native_api_stub.rs (95)
    proc_bridge.rs (203)
    proc_values.rs (247)
    protocols.rs (150)
    py_interop.rs (64)
    py_interop_stub.rs (198)
    raise_site.rs (182)
    resolver.rs (604)
    scope.rs (378)
    str_methods.rs (613)
    templates.rs (415)
    tw_stats.rs (258)
    vm_toplevel.rs (455)
    classes/
      async_manager_methods.rs (102)
      builtin_member_methods.rs (166)
      bytes_methods.rs (407)
      class_methods.rs (152)
      dict_methods.rs (135)
      fast_methods.rs (226)
      freeze.rs (242)
      frozen_list_methods.rs (86)
      init_moves.rs (124)
      instantiate.rs (721)
      list_methods.rs (169)
      lookup.rs (134)
      method_call.rs (485)
      mod.rs (229)
      object_methods.rs (448)
      ptr_methods.rs (89)
      set_methods.rs (216)
      string_methods.rs (574)
      fast_methods/
        tests.rs (141)
      init_moves/
        tests.rs (89)
    cpp_bridge/
      codegen.rs (715)
      compiler.rs (738)
      mod.rs (30)
      types.rs (339)
      codegen/
        int_width_tests.rs (115)
        tests.rs (157)
      compiler/
        shim_tests.rs (19)
        tests.rs (87)
    eval/
      attrs.rs (955)
      boundary.rs (383)
      builtin_classes.rs (253)
      builtin_fast.rs (330)
      builtins.rs (749)
      by_name.rs (184)
      calls.rs (940)
      core.rs (662)
      mod.rs (159)
      native.rs (587)
      native_stub.rs (82)
      numeric.rs (398)
      open.rs (411)
      py_builtins.rs (891)
      sorting.rs (356)
      subscript.rs (344)
      builtin_fast/
        tests.rs (233)
    exec/
      blocks.rs (114)
      control_flow.rs (128)
      definitions.rs (973)
      dispatch.rs (244)
      exceptions_async.rs (424)
      mod.rs (360)
      modules.rs (1171)
      native_entries.rs (210)
      trait_vars.rs (271)
      vars.rs (588)
    ffi_boundary/
      tests.rs (226)
    functions/
      args.rs (316)
      compiled_call.rs (224)
      deepcopy.rs (541)
      execution.rs (2638)
      let_args.rs (270)
      mod.rs (10)
      overload.rs (323)
      deepcopy/
        tests.rs (271)
    native_api/
      arena_store.rs (135)
      callbacks.rs (236)
      mod.rs (1780)
      tests.rs (63)
      callbacks/
        arena.rs (267)
        attrs.rs (801)
        blocks.rs (473)
        calls.rs (1269)
        construct.rs (700)
        convert.rs (359)
        exceptions.rs (313)
        fields.rs (253)
        iter.rs (558)
        owned.rs (68)
        relay.rs (116)
        status.rs (164)
        tests.rs (2994)
        values.rs (1172)
    ops/
      codecs.rs (425)
      container_binop.rs (155)
      display.rs (456)
      equality.rs (610)
      format_spec.rs (400)
      hash.rs (730)
      item_fast.rs (487)
      key_hash.rs (249)
      mod.rs (330)
      operators.rs (486)
      scalar_binop.rs (205)
      text.rs (205)
      type_test.rs (253)
      typecheck.rs (716)
      unicode_printable.rs (158)
      equality/
        eq_expr_rules.rs (48)
      item_fast/
        tests.rs (462)
      text/
        tests.rs (100)
      type_test/
        tests.rs (127)
    py_interop/
      arrow_objects.rs (699)
      calls.rs (215)
      collections.rs (431)
      convert.rs (281)
      errors.rs (175)
      gil.rs (205)
      modules.rs (97)
      ops.rs (340)
    tests/
      alias.rs (109)
      async_tests.rs (309)
      basics.rs (644)
      callables.rs (836)
      classes.rs (824)
      collections.rs (412)
      control_flow.rs (123)
      enum_defaults.rs (238)
      events_external.rs (53)
      exceptions.rs (637)
      expressions.rs (987)
      file_io.rs (318)
      functions.rs (192)
      hashing.rs (412)
      indexing.rs (128)
      instances.rs (706)
      iterator.rs (178)
      mod.rs (628)
      modules.rs (255)
      mustbe.rs (192)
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
      callables.rs (1376)
      class_ptr.rs (470)
      coll_ref.rs (726)
      collections.rs (759)
      copy_flat.rs (117)
      core.rs (673)
      dict_table.rs (269)
      exceptions.rs (42)
      flat.rs (104)
      init_calc.rs (70)
      inst_ref.rs (852)
      instance.rs (1980)
      list_data.rs (808)
      meta.rs (97)
      meta_projection.rs (615)
      mod.rs (58)
      native.rs (658)
      objects.rs (284)
      owned_addr.rs (311)
      ptr.rs (960)
      sh_rc.rs (452)
      share_mark.rs (216)
      tagged_slot.rs (327)
      thread_classes.rs (205)
      thread_owned.rs (223)
      thread_values.rs (370)
      class_ptr/
        tests.rs (123)
      coll_ref/
        tests.rs (228)
      core/
        size_tests.rs (8)
      dict_table/
        tests.rs (111)
      inst_ref/
        tests.rs (277)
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
        tests.rs (84)
      thread_owned/
        tests.rs (130)
      thread_values/
        tests.rs (96)
  lexer/
    chars.rs (103)
    editor_tokens.rs (153)
    fstring_scan.rs (127)
    keyword.rs (162)
    literal.rs (434)
    math.rs (328)
    mod.rs (28)
    scan.rs (459)
    symbol.rs (73)
  meta_expand/
    code.rs (333)
    mod.rs (693)
    modules.rs (150)
    monomorph.rs (792)
    ordinary.rs (376)
    tests.rs (538)
    type_names.rs (327)
    walk.rs (602)
    tests/
      code.rs (420)
      modules.rs (169)
      projections.rs (645)
      templates.rs (549)
      type_names.rs (63)
  parser/
    classes.rs (616)
    dependent.rs (208)
    editor_hooks.rs (547)
    editor_index.rs (427)
    exprs.rs (974)
    import_syntax.rs (87)
    mod.rs (502)
    py_import_links.rs (226)
    py_stub_extract.rs (745)
    subscript_call.rs (283)
    types.rs (666)
    classes/
      annotations.rs (171)
      finalize.rs (492)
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
      fstring.rs (258)
      literals.rs (283)
    imports/
      ar_modules.rs (366)
      cpp.rs (402)
      cs_js_modules.rs (258)
      dispatch.rs (402)
      editor_kinds.rs (254)
      mod.rs (82)
      packages.rs (295)
      py_modules.rs (587)
    py_stub_extract/
      classes.rs (490)
      tests.rs (432)
      type_text.rs (375)
    stmts/
      assignment.rs (206)
      control_flow.rs (187)
      core.rs (459)
      definitions.rs (271)
      functions.rs (292)
      metafn.rs (356)
      mod.rs (37)
  partial_compiler/
    mod.rs (21)
    module_compiler.rs (485)
    stub_gen.rs (393)
    llvm_codegen/
      blk.rs (968)
      bytes_views.rs (223)
      call_args.rs (129)
      cb_census.rs (409)
      cb_entries.rs (634)
      class_descs.rs (230)
      class_fns.rs (373)
      coll_inline.rs (538)
      context.rs (3140)
      cursor_locals.rs (362)
      dict_inline.rs (833)
      expr.rs (668)
      field_views.rs (510)
      fn_aliases.rs (153)
      function.rs (1177)
      heap_ops.rs (685)
      len_variant.rs (224)
      lift.rs (395)
      mod.rs (2619)
      num.rs (983)
      obj_lists.rs (222)
      overloads.rs (337)
      overwritten_args.rs (401)
      owned.rs (403)
      owned_dicts.rs (558)
      owned_lists.rs (886)
      owned_locals.rs (1152)
      owned_returns.rs (395)
      owned_stores.rs (472)
      pinned.rs (101)
      self_rewind.rs (461)
      self_zero.rs (207)
      spec.rs (495)
      spec_tests.rs (346)
      status_ret.rs (127)
      stmt.rs (2953)
      str_fields.rs (400)
      str_locals.rs (613)
      str_returns.rs (228)
      str_views.rs (479)
      tag_dispatch.rs (174)
      tagged_stores.rs (473)
      tagged_views.rs (409)
      tests.rs (6502)
      text_cmp.rs (201)
      text_ops.rs (513)
      text_repeat.rs (143)
      text_runs.rs (105)
      tup_returns.rs (301)
      tuple_locals.rs (340)
      type_tests.rs (360)
      expr/
        builtins.rs (207)
        calls.rs (1246)
        direct_calls.rs (544)
        dispatch.rs (612)
        fields.rs (270)
        len_of.rs (271)
        methods.rs (662)
        ops.rs (641)
      owned_tests/
        instances.rs (622)
        lists_strs.rs (691)
        mod.rs (470)
        overwritten.rs (182)
    module_compiler/
      private_temp_dir_tests.rs (29)
      tests.rs (234)
    rs_loader/
      codegen.rs (672)
      loader.rs (232)
      mod.rs (44)
      codegen/
        tests.rs (27)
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
    annotations.rs (550)
    binop.rs (705)
    binop_types.rs (352)
    builtin_members.rs (288)
    builtin_method_sigs.rs (323)
    builtin_method_types.rs (315)
    builtins.rs (220)
    call_check.rs (223)
    decorator.rs (154)
    diagnostics.rs (125)
    errors.rs (493)
    infer.rs (492)
    members.rs (274)
    mod.rs (727)
    names.rs (249)
    overload_groups.rs (172)
    scope.rs (890)
    state.rs (528)
    type_subst.rs (124)
    type_utils.rs (927)
    types.rs (849)
    call_check/
      args.rs (544)
      builtin_calls.rs (423)
      callables.rs (217)
      let_elements.rs (133)
      methods.rs (399)
      overloads.rs (262)
      py_values.rs (27)
      receiver.rs (191)
      steps.rs (411)
      templates.rs (242)
    errors/
      annotation.rs (271)
      call.rs (294)
      definition.rs (175)
      dependent.rs (90)
      mutability.rs (137)
      operation.rs (227)
      warning.rs (104)
    infer/
      attr.rs (501)
      binary.rs (83)
      block_exprs.rs (165)
      calls.rs (45)
      containers.rs (428)
      conversions.rs (329)
      fn_types.rs (216)
      names.rs (217)
      subscript.rs (166)
      unary.rs (123)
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
      mod.rs (142)
      reach.rs (945)
      shapes.rs (374)
      sigs.rs (831)
      state.rs (219)
      terms.rs (403)
      tests.rs (281)
      ty.rs (592)
      value.rs (944)
      calls/
        builtins.rs (365)
        implements.rs (233)
        solve.rs (376)
        writes.rs (224)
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
        names.rs (91)
        plan.rs (217)
        traits.rs (312)
        values.rs (152)
    registry/
      builder.rs (602)
      builtin_entries.rs (119)
      collect_import.rs (134)
      declarations.rs (244)
      entry_types.rs (138)
      mod.rs (480)
      scopes.rs (199)
      signature.rs (88)
      value_types.rs (103)
    stmt/
      check.rs (312)
      mod.rs (7)
      modules.rs (593)
      protocol.rs (658)
      resolve.rs (446)
      check/
        assign.rs (573)
        bindings.rs (225)
        branches.rs (662)
        definitions.rs (234)
        exceptions.rs (65)
        fallthrough.rs (171)
        field_init.rs (340)
        field_types.rs (169)
        functions.rs (459)
        imports.rs (146)
        jumps.rs (134)
        loops.rs (112)
        bindings/
          tests.rs (103)
    types/
      annotation.rs (351)
      builtin_type_names_tests.rs (50)
  vm/
    chunk.rs (588)
    disasm.rs (248)
    mod.rs (34)
    op.rs (771)
    op_prof.rs (286)
    operands.rs (192)
    peephole.rs (312)
    run.rs (968)
    compiler/
      block_expr.rs (194)
      calls.rs (597)
      code.rs (303)
      collections.rs (173)
      control.rs (345)
      decl_stmt.rs (383)
      decls.rs (341)
      diag.rs (148)
      entry.rs (411)
      expr.rs (317)
      flow.rs (276)
      fuse.rs (424)
      ident.rs (275)
      kinds.rs (213)
      loops.rs (338)
      mod.rs (176)
      mode_tests.rs (35)
      names.rs (521)
      overwritten.rs (126)
      slots.rs (151)
      stmt.rs (281)
      stmt_assign.rs (478)
      overwritten/
        nested.rs (151)
        tests.rs (115)
    op/
      size_tests.rs (18)
      type_tag_tests.rs (39)
    run/
      attr_ops.rs (215)
      call_ops.rs (587)
      exec_op.rs (938)
      hot.rs (433)
      item_ops.rs (175)
      iter_ops.rs (143)
      op_helpers.rs (509)
      overwritten.rs (122)
      rare_ops.rs (279)
      scalar_ops.rs (705)
      sites.rs (48)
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

vscode-extension/  (10 files, 3634 lines; src/ + syntaxes/ only)
  src/
    analysis_store.ts (564)
    debug_runner.ts (352)
    extension.ts (266)
    frontend.ts (288)
    receiver_types.ts (133)
    vscode_mock.ts (292)
    wasm_host.ts (220)
    wasm_providers.ts (839)
  syntaxes/
    arrow.tmLanguage.json (672)
    arrow-stub.tmLanguage.json (8)

examples/  (recursive .ar counts per category)
  apps/ (2 .ar)
  archived/ (72 .ar)
  async/ (15 .ar)
  basics/ (231 .ar)
  bench/ (37 .ar)
  classes/ (102 .ar)
  collections/ (42 .ar)
  debugger/ (6 .ar)
  DxLib/ (0 .ar)
  exceptions/ (19 .ar)
  interop/ (399 .ar)
  practical_examples/ (10 .ar)
  repl/ (0 .ar)
  typing/ (164 .ar)
  (2 loose .ar at top level)

scripts/  (検証・計測スクリプト。何をいつ走らせるかは CLAUDE.md)
  ab_bench.ps1 (116)
  ab_bench_modes.ps1 (165)
  annot_diff.ps1 (58)
  annot_unresolved.ps1 (92)
  check_examples.ps1 (89)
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
  compile_arcs.ps1 (120)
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
  gate_kinds.ps1 (69)
  gate_run.ps1 (256)
  gates_every_time.ps1 (102)
  gen_builtin_py_stubs.ps1 (14)
  generate-codebase-map.ps1 (115)
  handle_census.ps1 (209)
  hash_eq_identity.ps1 (151)
  native_slowdown.ps1 (117)
  obj_census.ps1 (176)
  op_slope.ps1 (46)
  prof_attr_ic.ps1 (104)
  prof_dist.ps1 (180)
  prof_stacks.ps1 (198)
  py_boundary_bench.ps1 (70)
  release.ps1 (275)
  repl_session.ps1 (77)
  run_extension_debug.ps1 (92)
  scan_examples.ps1 (63)
  speed_milestones.ps1 (158)
  speed_modes.ps1 (431)
  speed_vs_python.ps1 (188)
  stale_doc_refs.ps1 (175)
  str_append_bench.ps1 (31)
  structure_check.ps1 (23)
  syntax_cov.ps1 (220)
  test_build_gate.ps1 (71)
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
  FUTURE_FEATURE.md (558)
  gate_speed_plan.md (856)
  IMPLEMENTATION_LOG.md (9882)
  IMPORT_RESOLUTION_PLAN.md (103)
  known_bugs.md (356)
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
  CLAUDE.md (238)
  README.md (317)
```
_Generated 2026-12-26 by generate-codebase-map.ps1_
<!-- END AUTO-TREE -->
