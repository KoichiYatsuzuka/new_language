# AST

定義は `src/ast/`（式 `expr.rs`・文 `stmt.rs`・ノードのキャッシュ `cells.rs`）。構文解析が作り、展開がメタ関数・装飾子・テンプレートを普通の文に置き換えた後、型検査・VM・ネイティブの
生成が同じ AST を読む。名前の参照（`Expr::Ident`）はプログラム全体で一意な `node_id` と解決の結果（`res`）を持つ。

## 式（`Expr`）

| 書き方 | `Expr` |
|---|---|
| `42` / `3.14` / `"s"` / `True` / `None` | `Int` / `Float` / `Str` / `Bool` / `None` |
| `x` | `Ident { name, node_id, res }` |
| `[..]` / `(..)` / `{k: v}` / `{..}` | `List` / `Tuple` / `Dict` / `Set` |
| `f(args)` | `Call { func, args, .. }`（引数は `CallArg::Positional` / `Keyword` / `Spread` / `KwSpread` / `Variadic` / `VariadicSpread`） |
| `obj.attr` | `Attr { object, attr, .. }` |
| `obj::Trait.attr` | `TraitAccess { object, trait_name, attr }` |
| `xs[i]` / `xs[a:b:c]` | `Subscript` / `Slice`（項を並べた添字は `Tuple`） |
| `x is T` / `x is not T` | `IsType { expr, negated, type_name, .. }` |
| `x => T` | `Cast { object, type_name, .. }` |
| `Box[int]` | `TemplateInstantiate { base, type_args }`（`Call` の `func` としてだけ現れる） |
| `block ->T:` / `if ->T:` / `for ->T:` / `while ->T:` / `match ->T:` | `Block` / `IfExpr` / `ForExpr` / `WhileExpr` / `MatchExpr`（どれも `return_type` を持つ） |

f-string は構文解析が文字列の連結（`"x = " + format(x) + ..`）に展開する（f-string の式の種類は無い）。

## 文（`Stmt`・主なもの）

| 書き方 | `Stmt` |
|---|---|
| `let` / `mut` / `const` / `static mut` | `Let` / `Mut` / `Const` / `Static` |
| `fn` / `gen` / `class` / `trait` / `protocol` / `enum` / `new_type` | `FnDef` / `GenDef` / `ClassDef` / `TraitDef` / `ProtocolDef` / `EnumDef` / `NewTypeDef` |
| クラス本体のフィールド | `Field { name, kind: FieldKind, type_ann, default, access }` |
| `match` | `Match { subject, arms }`（アームは `MatchPattern::Case(Expr)` か `IsType(String)`） |
| `try` | `Try { body, handlers: Vec<ExceptHandler>, finally_body }`（`ExceptHandler { exc_type, name, name_mut, body }`。`exc_type` が `None` は裸の `except`） |
| `raise` | `Raise { exc: Option<Expr>, .. }` |
| `mng <- async ->T:` | `AsyncAssign { target, return_type, stmts }` |
| `s on h` / `s off h` | `EventSubscribe { source, handler, is_once, is_async, .. }` / `EventUnsubscribe` |
| `import` / `from import` | `Import { lang, module, source_module, alias, body, origin, bind }` / `FromImport { .., names, .. }`（[imports.md](imports.md)） |
| メタ関数・装飾子・`quote` | `MetaFnDef` / `MetaDecorated` / `Quote`（展開が消す。実行まで残れば `MetaError`） |

自動の `__init__` は展開の後に合成する（装飾子が足したフィールドも引数に入る）。
