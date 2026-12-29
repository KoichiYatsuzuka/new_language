---
name: vscode-extension-dev
description: Use when adding or modifying a feature of the Arrow VS Code extension itself (vscode-extension/) — syntax highlighting, hover, inlay hints, completions, go-to-definition, diagnostics, semantic tokens, signature help, commands/keybindings, settings, or the built-in function stub. Covers the source-file map, how the wasm frontend supplies all analysis, build commands, and the mandatory VSIX packaging step. For just exercising existing analysis code against a .ar file, use the vscode-debug-runner skill instead.
---

# Developing the VS Code Extension

The extension lives entirely under `vscode-extension/`. It provides TextMate syntax highlighting
plus seven language features driven by the **real Arrow frontend**.

## The one thing to understand first

**The extension contains no Arrow-language logic.** All analysis happens in
`crates/arrow-frontend`, a wasm32 build of the same `src/lexer`, `src/parser` and
`src/type_check` that `cargo run` uses (pulled in with `#[path]`, not copied). The TypeScript
side only translates the analysis result into VS Code objects.

This is deliberate. Until 2026-08 the extension approximated the grammar with ~15 line-oriented
regexes in `analysis.ts` / `type_infer.ts`. Every new keyword had to be mirrored by hand, and it
did not keep up: 16 of the lexer's 55 keywords were missing, `protocol` was not recognised as a
declaration at all, and the scope model was flat enough to report `Variable 'x' is already
declared` for two unrelated `x`es. Those 5,471 lines are gone. **Do not reintroduce
language knowledge in TypeScript** — if the editor needs to know something about Arrow, teach the
Rust frontend and expose it through the analysis JSON.

> ⚠ **Imported modules in the editor**: the wasm reads import targets with **the CLI's own import code**
> (`src/parser/imports/`, editor_import_resolution_plan.md 3-2). Only file access differs: the wasm calls
> host functions (`arrow_host`, implemented in `wasm_host.ts`) through `src/import_fs.rs`. Paths cross the
> boundary as `/D:/a/b` on Windows (`toWasmPath` / `toHostPath`); show messages through `displayPaths`.
> - The document is analysed **as its file** (`analyze(source, fsPath)` → `ar_analyze_at`), so imports
>   resolve exactly as `arrow <file>` would. The host's "current directory" is the workspace folder.
> - Loaded modules are **kept inside the wasm** across analyses; only the edited document is re-parsed
>   per keystroke. `extension.ts` watches files that can be import targets and calls `invalidateModules()`;
>   files outside the workspace (Python's site-packages, …) are not watched — the command
>   **Arrow: Reload Imported Modules** (`arrow.reloadImports`) re-reads everything.
> - An unresolved import is a `ParseError` diagnostic at the position where the CLI stops, and the rest
>   of the file is still analysed (the CLI stops instead).
> - There is no stub step any more: the old mechanism (`stubs.ts`, `arrow --emit-stubs`, `.arrow-stubs/`,
>   the *Refresh External Stubs* command, `ar_set_stub`) was removed in task 5-1.

## Source file map (`vscode-extension/src/`)

| File | Responsibility |
|------|-----------------|
| `extension.ts` | Entry point (`activate`): loads the wasm frontend + the built-in prelude (from the wasm), registers the seven providers and the Send-to-REPL command, schedules debounced diagnostics |
| `arrow_program.ts` | Finds the user's `arrow` (setting `arrow.executablePath`, else PATH): the REPL runs it (`cargo run -- --repl` only for files inside the Arrow repository), and import resolution reads its folder's `ar_config.json` last and the standard library `std_lib/` next to it (`setHostArrowDir`, metafn_env_plan.md D-11). In this repository point the setting at `target/release/arrow.exe`: the `std_lib/` of the repository is then read, as the CLI does |
| `frontend.ts` | Loads `arrow_frontend.wasm` and exposes `analyze(source, fsPath?) → JSON` and `invalidateModules()`. Owns the raw C ABI (`ar_alloc` / `ar_analyze_at` / `ar_result_ptr` / …) |
| `wasm_host.ts` | The host functions the wasm imports (`arrow_host`: stat / read / read_dir / realpath / env_path / cwd / python_lib_dirs / path / take) and the path-form conversion. No `vscode` dependency — `crates/arrow-frontend/dump_diags.js` (the `compare_wasm_frontend` gate) drives the wasm through it too |
| `wasm_providers.ts` | All seven providers, built on the analysis JSON: hover, inlay hints, semantic tokens, completion, signature help, go-to-definition, document symbols, diagnostics |
| `analysis_store.ts` | The JSON types, the per-document analysis cache (`getAnalysis`), the built-in prelude (`loadPrelude`, text from `builtinsSource()`), the scope walk (`visibleSymbols` / `lookup`), token lookup, and the member tables per type (`membersOf`) |
| `receiver_types.ts` | The type of the expression before a `.` (`receiverTypeAt`), narrowed types at a use (`narrowedTypeAt`) |
| `debug_runner.ts` / `vscode_mock.ts` | Standalone CLI harness (see `vscode-debug-runner` skill) — `vscode_mock.ts` is used exclusively by `debug_runner.ts`, never by extension code |

Rust side of the same feature:

| File | Responsibility |
|------|-----------------|
| `crates/arrow-frontend/src/lib.rs` | `#[path]` declarations that pull `src/lexer`, `src/parser`, `src/type_check` into a dependency-light crate |
| `crates/arrow-frontend/src/analyze.rs` | Builds the analysis JSON (diagnostics / symbols / scopes / exprTypes / members) |
| `crates/arrow-frontend/src/analyze/` | The parts of that JSON: `diagnostics.rs`, `tables.rs` (symbols / scopes / exprTypes / uses / typeRefs / tokens), `members.rs` (`.` completion), `recover.rs` (re-parsing after a syntax error) |
| `crates/arrow-frontend/src/wasm.rs` | The wasm C ABI. No `wasm-bindgen` — plain `extern "C"` + linear memory, so no extra toolchain is needed |
| `src/parser/editor_index.rs` | The declaration + scope + node-span side tables. **`editor` feature only**; the AST is not modified |
| `src/parser/editor_hooks.rs` | `note_var` / `note_def` / `note_field` / … — empty functions in the normal build |
| `src/import_fs.rs` | Every file / env access of the import code. The wasm version calls the host (`wasm_host.ts`) |

## Where each feature gets its data

| Feature | Source in the analysis JSON |
|---|---|
| Diagnostics | `diagnostics` — `TypeChecker::check_program` errors and warnings |
| Hover | `symbols` (declaration + signature + docstring + access) and `symbols[].inferred` |
| Inlay hints | `symbols[].inferred` — the type the checker recorded **when it bound the variable** (`type_check::BindingRecord`), matched to the declaration by statement position + name. Covers every initializer kind and initializer-less bindings (loop variables, `except as`, tuple targets) |
| Semantic tokens | `uses` first, then `symbols` + the scope tree, matched against identifier occurrences |
| Completion | `scopes` for visible names; `members` for `.` access |
| Signature help | `symbols[].signature` and `members[].params` |
| Go to definition | `uses` first, then `symbols[].at` |

### How a *use* of a name finds its declaration (`lookup` in `analysis_store.ts`)

1. **`uses`** (name_scope_plan.md 2-2): the type checker records, per identifier node, the binding it resolved to
   (`NameUse` → `BindingRecord` → declaration position, via `bound_types` in `analyze/tables.rs`) or `decl: null` when the name
   is **not visible there** (it reported `UndefinedName` / `BareClassMember`). `null` means: no hover, no definition, no
   colour, and no fallback type. Only variables with a binding record are resolved this way.
2. Otherwise the parser's scope tree (`visibleSymbols`). ⚠ It knows neither block scopes nor declaration order, which is
   why (1) exists; do not "fix" a wrong link by teaching it more rules — record it in the checker instead.
3. Nothing else. ⚠ **Never fall back to "the first declaration with that name in the file"** (removed in 2-1): it bound an
   undeclared `font` to an unrelated class field. Members after `.` resolve through the receiver type
   (`receiverTypeAt`) to that type's declaration; keyword-argument labels (`f(a = 1)`) get no hover.
- The inferred-type fallback of hover uses `exprTypeOfToken` (the expression that **ends at this token**), never a
  nearby expression on the same line.
- Regression checks: `stress.js`'s `scope misses` (`test_fixtures/name_scope_cases.ar`, one marker per case) and
  `uses_probe.js` (every use in every example, diffed before/after) — see `vscode-debug-runner`.

## Adding a feature

1. If the data you need is already in the analysis JSON, work only in `wasm_providers.ts`.
2. If it is not, add it in `crates/arrow-frontend/src/analyze.rs` (transcription only — no
   language judgements there either), and if the parser has to record something new, extend
   `src/parser/editor_index.rs` + `editor_hooks.rs`. Hooks must stay zero-cost in the normal
   build: take `&str` / `usize` arguments and put the whole body behind
   `#[cfg(feature = "editor")]`.
3. Rebuild and verify — see below.

⚠ Variable types reach the editor by matching the checker's binding record against the
declaration on **statement position (`Stmt::position`) + name**. Any code path that parses a
statement without going through `parse_stmt` must wrap it in `enter_editor_stmt` /
`leave_editor_stmt` as `parse_class_stmt` does — otherwise bindings inside it (a `for` expression
in a field initializer) are keyed to the enclosing statement and silently lose their type.
A new binding form needs a hook on both sides: `note_bound*` in the parser (after the
initializer / iterable is parsed — binding order must match the checker's) and `note_binding`
in the checker (just before `declare`).

⚠ Position hooks must be called **immediately after `expect_ident()`**. The position comes from
`prev_pos()`, so reading a type annotation or `as` alias first makes the symbol point at the wrong
token (this actually happened with `import[rs] libm[0.2]`, which pointed at `]`).

## Convention — explicit `let`/`mut` in every rendered signature

Function/param hovers show each parameter's mutability explicitly. A param with no qualifier
renders as `let`, a writable one as `mut`, and `mut self` keeps its `mut`. This is built in
`render_fn_signature()` in `src/parser/editor_hooks.rs` — one place, used by every consumer.

## Non-TypeScript pieces

- `syntaxes/arrow.tmLanguage.json` — TextMate grammar. **Still manual**: colouring runs before any
  analysis, so it is a genuinely separate system — a second, regex-based lexer. Update it when
  adding/renaming keywords or changing how strings / comments are lexed.
  - ⚠⚠ **It alone decides what is a string or a comment, and VS Code's bracket matching only looks
    at that** (semantic tokens cannot change it). When it disagrees with `src/lexer`, everything after
    the disagreement can turn into a "string": brackets stop matching and comments go white. Until
    VSIX_update_plan.md phase 2 every string got f-string `{expr}`, so `r"…{…"` swallowed the rest
    of the file. That is why it cannot simply be deleted in favour of the wasm.
  - The string rules mirror the lexer one-to-one (`scan.rs` `next_token` → `literal.rs`): one rule
    per prefix (`fr`/`rf`, `f`, `m`, `r`, `b`, none) × quote (`"""` `'''` `"` `'`), `{expr}` only for
    `f`/`fr`/`rf`, raw kinds consume `\` + next char without colouring it, and `$…$` is a string.
    Do not make it smarter than the lexer (e.g. strings inside `{expr}`): it only moves the disagreement.
  - Gate: `./scripts/compare_tm_grammar.ps1` (below). Its keyword check fails when a word is added
    to `src/lexer/keyword.rs` but not to the grammar, or the grammar colours a non-keyword.
- `language-configuration.json` — bracket matching, comment tokens, auto-closing pairs
  (quotes do not auto-close inside strings / comments: `notIn`, judged by the grammar's token types).
  `onEnterRules` indent after a line ending in `:` (a trailing comment ignored; not the section markers `public:` /
  `private:` / `protected:`, whose members are not indented) and outdent after `return` / `pass` / `break` / `continue` /
  `raise` / `block_return` (unless the line ends with an open bracket, `,` or `\`) — open_bugs.md #85. VS Code uses the first
  rule whose `beforeText` matches. Check with `on_enter_check.js` (below).
- **Built-in function declarations live in `src/built_in_stab/builtins.ars`, not in the extension.**
  It is the single source for both the type checker (return types and argument checks of `open` /
  `repr` / … — `src/type_check/builtins.rs` embeds it with `include_str!`) and the
  extension's hover/completion/signature help (the wasm hands the same text over via
  `ar_builtins` → `frontend.ts` `builtinsSource()` → `analysis_store.ts` `loadPrelude()`).
  It is no longer copied into the VSIX. It also declares built-in **types** (`enum FileOpenMode`,
  `class FileObject` …); their members reach `.` completion through `preludeMembers`, and hover on
  `expr.name` resolves `name` through the receiver type (`receiverTypeAt` + `membersOf`, the same path
  as completion) whenever the plain name lookup misses or lands on another type's declaration.
  ⚠ **Built-in type names for completion come from the type checker, not from `builtins.ars`.**
  `int` / `str` / `float` … are declared there as conversion functions (`fn int(..)`), so the type
  position (`let x: `, which keeps only type-kind symbols) offered none of them. The wasm export
  `ar_builtin_types` → `frontend.ts` `builtinTypes()` → `preludeTypes` hands over
  `type_check::BUILTIN_TYPE_NAMES` (next to `from_ann`'s table; add a name there when `from_ann`
  learns one — the test `builtin_type_names_resolve` checks the other direction) plus
  `ast::C_ABI_TYPES` (`int32` …). Completion offers them as `Class` items in both type and expression
  position, replacing the prelude function of the same name; a user declaration of the name wins.
  `stress.js` checks this (`compl misses`).
  ⚠ **Keywords come from the lexer** (open_bugs.md #86): `lexer::KEYWORDS` (kept equal to `lex_word`'s table by the test
  `keyword_list_matches_lex_word`) → `analyze::keywords_json` (drops the words the parser rejects — `lambda` / `del` /
  `with` …; marks `stmt` = may start a statement, `expr` = may appear inside one) → wasm `ar_keywords` → `frontend.ts`
  `keywords()` → `preludeKeywords`. They must come from the provider: **VS Code stops at the first provider group that
  returns anything**, so its word-based suggestions never show while the Arrow provider returns items (keywords used to
  appear only when the provider returned nothing and the word was already in the file). `completionContext` picks the
  set: `type` (after `:` / `->`, or inside the `[..]` of an annotation — `list[` / `dict[str, ` — no keywords),
  `stmt` (no token before the cursor on this logical line) or `expr`. A token that *starts* at the cursor does not
  contain it (`let x: |# note` still completes); a comment or an unterminated string that *ends* at it does
  (`insideCommentOrString`). Checked by `completion_check.js` (below).
  ⚠ **Metafunctions** (metafn_env_plan.md 7-2 / 7-3, metafn_syntax_plan.md 5-1). The words are in `META_WORDS` (`analyze.rs`), each with a
  `doc` (shown on hover) and the `places` where it is offered: `code` / `quote` inside a metafunction, `reflect` there and in the arguments
  of a call, `meta` / `pre` at the start of a top-level statement. `meta` / `pre` / `reflect` are not lexer keywords: `tokens_json` gives them
  the kind `keyword` only where they are syntax (`parser::words_of_syntax`), so a variable named `meta` stays an identifier. `metaFns` in the
  analysis JSON holds the line range of every metafunction; it is read from the tokens, so it exists while the file has a syntax error
  (`inMetaFn`). `ar_meta_builtins` hands over the declarations of `gensym` / `compile_error` / `literal`
  (`body_check::PRELUDE_SIGNATURES`) and the built-in decorators (`@checked`) → `metaPrelude` / `builtinDecorators`. The members of meta
  information and `Code` are in `members` (from `meta_members.rs`), those of a type value under the key `<type>`, used only inside a
  metafunction. `completionContext` has three more kinds: `decorator` (after `@` before a `fn` or a class: `meta` functions and ordinary
  functions), `meta_decorator` (after `@` in a class body or inside `@[a, `: only `meta`) and `meta_info` (after `reflect(`).
  Checked by `./scripts/metafn_env.ps1` (`scripts/metafn_env/editor_check.js`).
  ⚠ **Methods of built-in values** (`s.` / `xs.` / `d.` / `r.is_OK` …) come from the type checker's signature table
  `src/type_check/builtin_method_sigs.rs` (the same rows give the checker its return types; open_bugs.md #66):
  `ar_builtin_methods` → `frontend.ts` `builtinMethods()` → `builtinMethodTables`. `builtinValueMembers(typeName)`
  splits the receiver type (`dict[str, int]` → kind `dict`, args `str` / `int`), substitutes the table's type variables
  and caches the result; `membersOf` / `knownType` fall back to it after the analysis and prelude tables.
  ⚠ Enum members are excluded from `prelude` (the global-name table): they are only reachable as
  `FileOpenMode.read`, and letting them in made `f.read()` hover as `FileOpenMode.read`. List only functions that exist at runtime
  (`builtins_ars_matches_the_runtime` checks both directions), omit `->` when the return type is
  not static (never `-> Any`), bodies are `pass` not `...`, and never use a keyword such as `code`
  as a parameter name — until 2026-09-30 the extension's own copy used `code`, failed to parse
  after `code` became a keyword, and the built-in prelude silently vanished for a week.
- `package.json` `contributes` — commands, keybindings, `languages`/`grammars`, `arrow.*` settings.

## Build commands

```bash
cd vscode-extension
npm run compile        # tsc -p ./  → out/  (the real extension; make-vsix.ps1 runs this)
npm run watch          # tsc -watch -p ./
npm run compile:debug  # tsc -p tsconfig.debug.json → out_debug/ (debug runner only)

# The analysis engine (make-vsix.ps1 rebuilds it automatically):
cd ../crates/arrow-frontend && cargo build --release --target wasm32-unknown-unknown
```

## Verification

| Check | Command | Must show |
|---|---|---|
| Editor agrees with `arrow.exe` | `./scripts/compare_wasm_frontend.ps1` | `MISSED: 0`, `INVENTED: 0`, `parse mismatch: 0`, `not compared: 0` — every `.ar` under `gate/` (`-Root examples` for the examples), imports included (the editor must report **the same** errors in the file; `arrow.exe` runs with `AR_CHECK_ONLY=1`, so nothing is executed). The wasm analyses all files in **one** process (`dump_diags.js --list`; `-PerFile` for one per file); the exe side runs through the common runner and is saved by the exe's hash. ⚠ The gate does not rebuild the wasm — rebuild it first |
| TextMate grammar agrees with the lexer | `./scripts/compare_tm_grammar.ps1` (`-VerboseDiff` shows each line; `-Files <f.ar>` for one file) | `SPILL: 0` (no string/comment carried from one line into code) and `keyword lists: match`. "other diffs" are in-line differences, reported only (0 as of 2026-10-31). Population: every example + `vscode-extension/test_fixtures/*.ar`. Uses VS Code's own TextMate engine (taken from its `node_modules.asar` into `target/tm_engine/`) |
| No provider throws / no regressions | `ELECTRON_RUN_AS_NODE=1 "<VS Code>/Code.exe" stress.js` | `threw: 0`, `hover misses: 0`, `def misses: 0` |
| One file in detail | `node run_debug.js <file.ar>` | see `vscode-debug-runner` |
| Completion offers types / keywords by position | `ELECTRON_RUN_AS_NODE=1 "<VS Code>/Code.exe" completion_check.js` (after `npm run compile:debug`) | `COMPLETION: OK` — hand-written positions (annotation, type argument, statement start, between operands, next to comments and strings) with the names that must / must not be offered |
| The REPL starts the right program | `node arrow_program_check.js` (after `npm run compile`) | `ARROW-PROGRAM: OK` — a file inside the Arrow repository starts `cargo run`, any other file the installed `arrow`; the setting wins over PATH; a clear message when there is none |
| Enter indents / outdents the right lines | `ELECTRON_RUN_AS_NODE=1 "<VS Code>/Code.exe" on_enter_check.js` | `ON-ENTER: OK` — the `onEnterRules` of `language-configuration.json` against hand-written cases and every `.ar` under `gate/` + `examples/` (a line whose next line is deeper must get `indent`; 96.8% / 28 false as of 2026-12-18). Only the regexes: the keypress itself needs VS Code |

⚠ The `node` on PATH may be too old to compile the wasm (it needs post-MVP opcodes). VS Code
ships Node 24; run these with `ELECTRON_RUN_AS_NODE=1 "<VS Code>/Code.exe"` when in doubt.

## Packaging (VSIX)

Per the project regulations, **any extension update requires recompiling and regenerating the
VSIX**. Use the hand-rolled script (not `vsce package`):

```bash
cd vscode-extension
pwsh ./make-vsix.ps1   # or: powershell -File make-vsix.ps1
```

`make-vsix.ps1`:
1. Runs `npm run compile`.
2. **Rebuilds `arrow_frontend.wasm`** (`cargo build --release --target wasm32-unknown-unknown`).
   Free when nothing changed, and it is what stops a VSIX shipping with a frontend older than the
   interpreter. If `cargo` is absent it warns and packages the existing wasm.
3. Assembles `[Content_Types].xml` + `extension.vsixmanifest` by hand.
4. Copies `package.json`, `language-configuration.json`, `out/*.js`, `out/arrow_frontend.wasm`,
   `syntaxes/*.json` and `icons/*.svg` into a staging folder (the built-in declarations are inside
   the wasm).
   `std_lib/` is **not** packaged: the extension reads the one of the user's `arrow` (`arrow_program.ts`).
5. Zips it into `arrow-<version>.vsix` at the `vscode-extension/` root.

If you add a new runtime asset, add a `Copy-Item` line **and** a `<Default Extension=…>` entry in
`[Content_Types].xml` — files not copied are silently missing from the packaged extension.

The result is self-contained: no Rust toolchain, no `arrow.exe` at runtime. The only external
process is one `python -c "import sysconfig..."` (the Python library dirs, asked once, as the CLI does).
The `.wasm` imports only the `arrow_host` functions (`wasm_host.ts`), so one file serves
Windows / macOS / Linux on x64 and ARM alike.
