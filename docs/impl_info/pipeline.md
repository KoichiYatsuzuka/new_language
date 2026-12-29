# 処理の流れ

入口は `src/lib.rs` の `run_program`（実行）と `src/cli.rs` の `compile_module`（`--compile`）。`run_program` は、構文解析から型検査まで（`prepare`）と、走らせる部分（`run_prepared`）に分かれる。
`--standalone` / `--standalone-exe` で作ったプログラムは、`prepare` をビルドのときに済ませ、結果（`modules/program.image`・`src/program_image.rs`）を起動時に読む。元のソースは入れない（エラーの表示は位置と関数の名前だけになる）。

| 段階 | 処理 | 場所 |
|---|---|---|
| 読み込み | `.arc` なら埋め込みのソースを取り出す（`partial_compiler::load_tlc`） | `lib.rs` |
| 字句解析 | BOM を飛ばし改行を LF にそろえ、`Vec<Spanned>` にする | `src/lexer/`（[lexer.md](lexer.md)） |
| 構文解析 | 再帰下降で `Vec<Stmt>` を作る。import 先もここで読んで `Stmt::Import.body` に埋め込む。エラーは最初の 1 件で止まる | `src/parser/`（[imports.md](imports.md)） |
| 展開 | メタ関数とその装飾子・テンプレートの具体化を処理し、普通の AST にする。`fn` と `class` の `@` は、名前の指すものを見て、メタ関数の装飾子と実行時のものに分ける（`split.rs`）。ノードの番号は構文解析と同じカウンタで振る | `src/meta_expand/`（具体化は `monomorph.rs`） |
| 型検査と名前の解決 | `interpreter::resolver::resolve_and_annotate` が型検査（`TypeChecker::check_program`）→ 名前の解決（`resolve_program`）の順に走らせる。型検査はエラー・警告と注釈（`AstAnnotations`）を返す。結果の型が `float` / `complex` の `sum` は、このとき名前を `sum[float]` / `sum[complex]` に書き直す（`src/builtin_instances.rs`） | `src/type_check/`・`src/interpreter/resolver.rs` |
| 実行 | 最上位の文を `Interpreter::exec` に順に渡す | `src/interpreter/`・`src/vm/` |

- **注釈**は命令を選ぶための手がかりで、意味の根拠ではありません（無ければ一般の命令になるだけ）。
- **名前の解決**は、関数の局所変数をフレームの slot 番号に、最上位の名前を大域の表の番号に置き換えます。
- 注釈と解決の中身、それを実行がどう使うか（型の検査の省略・フィールドの位置・多重定義・複製）は
  [static_decisions.md](static_decisions.md)。
- `--compile` は型検査までを同じ経路で通し、注釈を LLVM の生成（`src/partial_compiler/`）に渡します（`Interpreter` は作らない）。

## 実行: VM とツリーウォークの分担

| 文 | 実行 |
|---|---|
| 定義文（`fn` / `gen` / `class` / `trait` / `protocol` / `new_type` / `enum` / `import` / `from import`） | ツリーウォーク（`exec/dispatch.rs`）が値を作って登録する |
| それ以外の最上位の文 | `try_run_toplevel_stmt`（`vm_toplevel.rs`）が文ごとに `vm::compile_toplevel_stmt` で `Chunk` にして `vm::run` で実行（`Chunk` は文ごとにキャッシュ） |
| 関数・ジェネレータの本体 | 初めて呼ばれたときに `vm::compile_fn` で `Chunk` にし、以後は使い回す |

- 対象の判定は `vm::is_toplevel_compile_target`。`Chunk` にできない文は `VmForceError`（ツリーウォークへの退避は無い）。
- `Chunk` は命令列・定数・行の表・slot の名前の表を持ち、デバッガと REPL もこれの上で動く。
- 呼び出しの深さは `vm::run` の入れ子で数え、1000 で `RecursionError`（本体は 64 MB のスタックのスレッドで走る）。
- 終わるときに、止まっているジェネレータを閉じる（`close_all_generators`）。

## エラーの出力

- エラーは stderr、exit code 1。パニックは 101。
- `AR_DIAG_OUT=<ファイル>` を立てると、`src/diag_out.rs` が 1 行 1 件の JSON を書く:
  `{"stage","kind","file","line","col","message","frames"}`。`stage` は `parse` / `expand` / `static` / `warning` / `runtime`、
  `kind` は `TypeErrorKind` / `TypeWarningKind` の名前・例外のクラスの名前・`MetaError` など。ゲート（`gate_expect.ps1`）が読む。
- `AR_CHECK_ONLY=1` は型検査まで行って終わる（`compare_wasm_frontend.ps1` が使う）。

## src の地図

| 役割 | 場所 |
|---|---|
| 入口・段階の配線 | `src/lib.rs`（`arrow.exe` の `src/main.rs` は呼ぶだけ） |
| 字句 / 構文 / import | `src/lexer/` / `src/parser/` / `src/parser/imports/`（探索の規則は `src/module_path.rs`） |
| 展開 | `src/meta_expand/` |
| 型検査（エラーの種類は `errors.rs`） | `src/type_check/` |
| 実行時の値・定義文・組み込み | `src/interpreter/` |
| バイトコード VM | `src/vm/`（翻訳は `compiler/`、実行は `run/`） |
| ネイティブコンパイル | `src/partial_compiler/` |
| VS Code 拡張の解析器（上の lexer / parser / type_check を取り込む wasm） | `crates/arrow-frontend/` |

ファイルごとの役割は `codebase-map` skill。
