---
name: parser-internals
description: Use when modifying src/parser/ — the recursive-descent parser (statement/expression precedence chain, class/trait parsing, type/param parsing, or import/module loading during parsing). Gives the module map, Parser struct fields, parse_stmt dispatch table, expression precedence chain, and the full list of parse-time validations.
---

# Parser — Implementation Reference

`src/parser/` is a hand-written recursive-descent parser.
**Input**: `Vec<Spanned>` (token stream from the lexer)
**Output**: `Vec<Stmt>` (the full program AST)

Module loading also happens here — imported modules are parsed recursively and their ASTs are embedded inside `Stmt::Import.body` before the interpreter ever runs. For the module-loading dispatch itself (by `[lang]` tag), see the `importation` skill.

---

## Module Map

```
src/parser/
├── mod.rs      — Parser struct, shared helpers (current/peek1/eat/advance/skip_newlines)
├── stmts.rs    — parse_program / parse_block / parse_stmt and all statement parsers
├── exprs.rs    — expression precedence chain (parse_expr → ... → parse_primary)
├── types.rs    — type annotations, template params, function params
├── classes.rs  — class / trait / access-section body parsing
└── imports.rs  — import / from-import parsing and module loading (see importation skill)
```

---

## Parser Struct (`mod.rs`)

```rust
pub struct Parser {
    tokens:              Vec<Spanned>,
    pos:                 usize,
    known_traits:        HashMap<String, (Vec<TemplateParam>, Vec<(...)>, Vec<String>)>,
    class_or_trait_depth: usize,
    known_new_types:     HashSet<String>,
    source_dir:          PathBuf,   // base for relative imports (this file's dir; `..a` goes up — src/module_path.rs)
    has_source_dir:      bool,      // false for tests / synthesized source: imports then record no search base
    root_dir:            PathBuf,   // entry file's dir = CPython sys.path[0]: absolute imports search here; base of module names
    module_cache:        HashMap<(String, PathBuf), Vec<Stmt>>,  // key = absolute normalized path
    loading:             HashSet<PathBuf>,  // circular import detection (absolute normalized paths)
    module_names:        Rc<RefCell<ModuleNames>>,  // file <-> module name, shared with sub-parsers
    pending_stmts:       Vec<Stmt>, // unbound package-chain imports to put before the current statement
}
```

Key parser state:

| Field | Purpose |
|-------|---------|
| `known_traits` | Registered traits → used when parsing class inheritance to auto-generate `__init__` and verify fields |
| `class_or_trait_depth` | `> 0` inside a class/trait body — guards `Self` type usage |
| `self_value` | `true` in the body of a method (nested functions included) — guards `Self` as a value; `false` in default parameter values and class-level expressions (open_bugs.md #80) |
| `known_new_types` | Names declared with `new_type` — reassignment is a parse-time error |
| `module_cache` | Avoids re-parsing the same module twice; shared across sub-parsers via clone+merge |
| `loading` | Path set for circular import detection |

The built-in `Error` trait is pre-registered in `Parser::new()` so user classes can inherit from it without importing.

---

## Primitive helpers (`mod.rs`)

| Helper | What it does |
|--------|-------------|
| `current()` | Returns `&Token` at `pos`; `Token::Eof` past the end |
| `peek1()` | Returns `&Token` at `pos + 1` (one-token lookahead) |
| `current_span()` | Returns `Span` at `pos` (filename / line / column) |
| `advance()` | Increments `pos` |
| `eat(expected)` | Asserts current == expected and advances; error otherwise |
| `skip_newlines()` | Skips `Newline / Indent / Dedent` tokens |
| `expect_stmt_end()` | Called after every statement / class, protocol and enum member: requires `Newline`, `Dedent` or `Eof` (or that the statement ended with its own block). Anything else, `;` included, is a `ParseError` — one statement per line (open_bugs.md #20, 2026-12-23). A new loop over statements or members must call it |

---

## Statement Parsing (`stmts.rs`)

### Entry points

`parse_program()` — loops `parse_stmt()` until `Eof`.
`parse_block()` — consumes `Newline Indent … Dedent` and collects statements inside.

### `parse_stmt()` dispatch table

| Leading token | Result |
|---------------|--------|
| `let` | `Stmt::Let` / `Stmt::LetTuple` / `Stmt::DebugLet` |
| `mut` | `Stmt::Mut` / `Stmt::LetTuple` |
| `const` | `Stmt::Const` |
| `static mut` | `Stmt::Static` |
| `freeze` | `Stmt::Freeze` |
| `return` | `Stmt::Return(None\|Some(expr))` |
| `block_return` | `Stmt::BlockReturn(expr)` |
| `loop_yield` | `Stmt::LoopYield(expr)` |
| `yield` | `Stmt::Yield(expr)` |
| `break / continue / pass` | `Stmt::Break / Continue / Pass` |
| `if` | `Stmt::If { branches, else_body }` |
| `while` | `Stmt::While { cond, body }` |
| `for` | `Stmt::For { targets, iter, body }` |
| `match` | `Stmt::Match { subject, arms }` |
| `block` | `Stmt::Block(body)` |
| `try` | `Stmt::Try { body, handlers, finally_body }` |
| `raise` | `Stmt::Raise { exc, span }` |
| `fn` | `Stmt::FnDef` |
| `gen` | `Stmt::GenDef` |
| `class` | `Stmt::ClassDef` |
| `trait` | `Stmt::TraitDef` |
| `enum` | `Stmt::EnumDef` |
| `new_type` | `Stmt::NewTypeDef` |
| `@` | `stmts/decorators.rs`: before a `fn` / `class` the decorators go into the definition's `decorators` and the expander sorts out which are metafunctions (`meta_expand/split.rs`); before anything else, and up to the last `@[a, b]` line, they become `Stmt::MetaDecorated` |
| `meta f(` / `pre f(` | `Stmt::MetaFnDef` (`stmts/metafn.rs`; the words are identifiers, `meta_def_at` looks at the tokens after them) |
| `quote` | `Stmt::Quote` (only inside `meta`) |
| `exprconst fn`, `!name` | the metafunction syntax used until 2026-12-30: an error that shows the new form (`old_meta.rs`; a prefix `^` too) |
| `import / from` | `Stmt::Import / FromImport` (module loaded immediately) |
| `Ident` | `parse_ident_stmt()` — assignment, compound-assign, async-assign, or expression statement |
| other | `Stmt::Expr(parse_expr())` |

`reflect(X)` is read in `parse_primary` (`reflect.rs`) as `Expr::MetaInfo`: always inside a metafunction, elsewhere only where the file does not
bind the name `reflect` itself (`own_ranges`).

### Identifier statement disambiguation (`parse_ident_stmt`)

Uses `peek1()` to decide:
- `name <-` → `Stmt::AsyncAssign`
- `name =` → `Stmt::Assign`
- `name +=` etc. → `Stmt::CompoundAssign`
- otherwise: parse full expression, then check if `=` or `+=` follows for attribute assignment; else `Stmt::Expr`

### Abstract body detection (`is_abstract_body`)

Checks `tokens[pos..pos+2]` for `Newline Indent Ellipsis` — used for trait virtual methods and `import[rs]` stubs.

---

## Expression Parsing (`exprs.rs`; f-strings in `exprs/fstring.rs`, collection literals in `exprs/literals.rs`)

Precedence chain (lowest → highest):

```
parse_expr
  └─ parse_or          (or)
       └─ parse_and         (and)
            └─ parse_not         (not)
                 └─ parse_comparison  (== != < > <= >= is is_not in not_in)
                      └─ parse_bitor       (|)
                           └─ parse_bitxor      (^)
                                └─ parse_bitand      (&)
                                     └─ parse_shift       (<< >>)
                                          └─ parse_add        (+ -)
                                               └─ parse_mul     (* / // % @)
                                                    └─ parse_unary  (- ~ +)
                                                         └─ parse_power  (** right-assoc)
                                                              └─ parse_postfix  (call/attr/subscript/slice)
                                                                   └─ parse_primary
```

`parse_primary` handles: literals (`int`, `float`, `str`, `bool`, `None`), f-strings, identifiers, parenthesised expressions / tuples, list literals `[...]`, dict/set literals `{...}`, `if`/`for`/`while`/`match`/`block` **expressions**, `lambda`, `yield from`.

Set vs. dict disambiguation in `{...}`: after parsing the first expression, lookahead at the next token — `:` means dict entry, `,` or `}` means set.

Subscripts (`parse_bracket_suffix`): each comma-separated item goes through `parse_subscript_item` — a slice
(`a:b:c`, any part omitted), `...` (only here; becomes `Expr::Ident("Ellipsis")`), or an expression — and two or more
items make an `Expr::Tuple` (`a[1:, 0]`; pandas_import_plan.md 2-3). ⚠ A postfix `::` is a trait access
(`obj::Trait.attr`) only when an identifier and `.` follow; otherwise it ends the postfix chain so `xs[1::2]` is a slice.

`is` / `is not` are parsed in `parse_comparison` as `Expr::IsType { negated }`.
`in` / `not in` are parsed as `BinOp::In / BinOp::NotIn`.

**Expression positions** (what static errors point at; diagnostic_position_plan.md phase 1):
- `Expr::Ident { span }` is the name token, set in `parse_primary`.
- `Expr::Attr { span, attr_span }`: `span` is the `.` and `attr_span` is the attribute name, set in `parse_call` (the "postfix" level of the chain above).
- `Call` / `BinOp` / `Cast` / `IsType` / `MustBe` carry the `(` or the operator / keyword (`Expr::own_span`).
- `Expr::anchor_span` picks the token the type checker points at (see the `type-checking` skill, "Error Positions").
- ⚠ Expressions the parser **synthesises** (field initialisers in `classes.rs`, `Span::unknown()` in the interpreter) use line 0. Line 0 means "no position", so `anchor_span` skips it.
  When you synthesise an `Ident` / `Attr`, pass `Span::unknown()`, not a made-up position.
- Literals, `[..]` / `{..}` displays, type annotations, `Param`, `except` clauses and `case` arms have **no position**.

---

## Type and Parameter Parsing (`types.rs`)

`parse_type_expr()` — parses a full type string including generics (`list[int]`, `dict[str, float]`, `Optional[T]`, `Union[A, B]`, `function[let T]->R`, etc.) and returns it as a plain `String`.

`parse_template_params()` — parses `[T: Trait1 and Trait2, U]` on `fn`/`class`/`trait` definitions.

Template methods and templates inside functions (open_bugs.md #36) parse like any other; the parser only decides whether `x[..](..)` is an
instantiation or a subscript call (`subscript_call.rs`: the names of template methods and of nested templates are collected from the tokens).

`parse_param()` — parses a single function parameter: optional `let`/`mut` qualifier, name, optional `: Type`, optional `= default`. Default value after non-default raises a parse error (`validate_param_defaults`).

`parse_opt_return_type()` — parses optional `-> Type` before `:` in `if`/`for`/`while`/`match`/`block` expressions and at the statement level (where it is consumed and discarded).

---

## Class and Trait Parsing (`classes.rs`; the generated `__init__` and trait checks in `classes/finalize.rs`, comparing annotation spellings in `classes/annotations.rs`)

`parse_trait_def()` — parses `trait Name[T: C]:` body; registers into `known_traits` on success. Enforces that all methods have type annotations (return type + parameter types).

`parse_class_def()` — parses `class Name[T](Base1, Base2):` body. For each inherited trait in `known_traits`, auto-generates the expected `__init__` parameters and field declarations if not already present.

**A trait of another module as a base** (open_bugs.md #38, `src/trait_home.rs`): `Parser::imported_traits` / the expander's `Templates::traits`
(`ImportedTraits`) know the traits `import` binds (`template_imports.rs` finds them, re-exports included). The base is stored as
`__mod__.m.tm.Named` (`module_path::absolute_type`), and the default methods copied into the class are first rewritten so that every name of the
trait's module goes through a hidden alias, `__home__0__tm.helper(..)`; `import .. as __home__0__tm` is placed before the class.
- The alias is relative to the class's file (`module_path::home_alias(from, to)`): module names start at the entry file, so an alias made of the module's
  name would differ between compiling the module and importing it, and the native code would be refused.
- `module_path::shown_type` turns both spellings into what the user reads; use `trait_home::bare_name` / `member_key` for `Trait::name` keys.
- `check_outer_names` rejects a file that redeclares a built-in name the copies use. A trait whose members come from metafunctions is finished in the
  expander (`TraitInfo::deferred`, `ImportedTraits::refresh`).
- The type checker lets the copies declare locals that a top-level name of the class's file also has (`CheckState::in_home_copy`).

`parse_class_body()` — shared body parser for both class and trait. Handles access-control section markers (`public:` / `private:` / `protected:`) which set the `Accessibility` on all subsequent member declarations.

`parse_fn_def_with_flags(decorators, is_static, is_class_method)` — shared function-definition parser used by `fn`, `static fn`, `class_method fn`, and decorated variants.

---

## Parse-time Validations

| Check | Where |
|-------|-------|
| Non-default param after default param | `validate_param_defaults` (types.rs) |
| `return` inside `gen` body | `body_has_return` (stmts.rs) |
| `mut` param in `gen` (except `self`) | `parse_gen_def` (stmts.rs) |
| `new_type` name reassigned | `parse_ident_stmt` / `parse_compound` (stmts.rs) |
| Trait inheriting from another trait | `parse_trait_def` (classes.rs) |
| Missing type annotations in trait methods | `parse_trait_def` (classes.rs) |
| `fn __setattr__` / `fn __delattr__` / `fn __getattr__` / `fn __getattribute__` in an Arrow class or trait (Python modules only; known_bugs.md #10 / #11 / #12) | `reject_attr_hook` (classes.rs) |
| Mixed `case` / `is` arms in `match` | `parse_match_arms` (stmts.rs) |
| Circular imports | `loading` HashSet in `load_tl_module` (imports.rs) |
