# ソースの構造の整理の記録（済んだフェーズ）

計画書は [structure_plan.md](../implementation_plans/structure_plan.md)。済んだフェーズのタスクをここへ移す。番号と「D-N」「U-N」は計画書のもの。

### フェーズ 1: 準備

| # | 内容 |
|---|---|
| 1-1 | ✅ `speed_improvement` を取り込む（release が `codegen-units = 1` になり、コードの移動が速度に響きにくい） |
| 1-2 | ✅ 判定のスクリプト `structure_check.ps1` を作る |
| 1-3 | ✅ 基準の exe（`e9db7f07`・`target/baseline/arrow_base.exe`）を残し、同じ exe どうしの差を測る: VM の区間 ±3%・コンパイル済み ±8%（1 ms 前後の短い区間） |

### フェーズ 2: ディレクトリの間の循環を切る

| # | 内容 |
|---|---|
| 2-1 | ✅ 1〜2 か所の参照を切る: `shared_text` / `readonly_fns` / `parser` → `interpreter`、`meta_expand` → `vm`、`ast` → `expr_walk` / `stmt_walk` |
| 2-2 | ✅ パーサ ⇄ 型検査を切る: パーサが引く組み込みの名前の表を中立な `builtin_names.rs` へ移した（`type_check` → `parser` は一方向で残る） |
| 2-3 | ✅ フェーズの終わりの確認: 出力・バイトコードは 1,188 件とも基準と同じ。基準に対する速さは VM の区間 0.99〜1.05 倍・コンパイル済み 0.99〜1.02 倍・構文解析と型検査 1.00〜1.01 倍 |

### フェーズ 3: 型検査（`type_check/`）

| # | 内容 |
|---|---|
| 3-1 | ✅ 重複を消す（10 組 → 0・差し引き約 180 行減） |
| 3-2 | ✅ `check_stmt_inner`（837 → 171 行）を文の種類ごとに分ける |
| 3-3 | ✅ `infer_inner`（664 → 97 行）を式の種類ごとに分ける |
| 3-4 | ✅ `infer_call_inner`（614 → 約 140 行）を段ごとに分け、`self` を使わない規則を `TypeChecker` の外の関数にする |
| 3-5 | ✅ `errors.rs`: 種類の定義・文面を 6 つの組（呼び出し・可変性・注釈・宣言・演算・警告）に分け、`TypeErrorKind`・`StaticTypeError` を 500 行以内にする |
| 3-6 | ✅ `TypeRegistryBuilder`・`TypeRegistry`・`InferredType` を 500 行以内にする |
| 3-7 | ✅ 残りの関数とファイルを上限に収める |
| 3-8 | ✅ フェーズの終わりの確認（ゲート全部・出力とバイトコード 1188/1188 一致・速度は全区間が基準の ±4% 以内） |

### フェーズ 4: パーサ・展開・字句・拡張

| # | 内容 |
|---|---|
| 4-1 | ✅ 重複を消す |
| 4-2 | ✅ `template_subst.rs`・`meta_expand/` の関数とファイル |
| 4-3 | ✅ `parser/`（`imports/` を除く）の関数とファイル |
| 4-4 | ✅ `lexer/`: `lex_symbol`（262 → 約 60 行）と `Lexer`（文字の位置とリテラルを `Cursor` に分けた） |
| 4-5 | ✅ `ast.rs` を `ast/` に分け、`Stmt` を 500 行以内にする。`ast` への参照は、前と同じく共有のモジュールとして数える（`check.py` の `SHARED`） |
| 4-6 | ✅ `crates/arrow-frontend` と VS Code 拡張（`wasm_providers.ts`） |
| 4-7 | ✅ テストのファイル（`parser_tests.rs`・`meta_expand/tests.rs`） |
| 4-8 | ✅ フェーズの終わりの確認: 出力・バイトコード 1188/1188 一致、拡張の解析結果は 2,427 ファイルで一致。速さは VM 0.99〜1.05 倍・コンパイル済み 0.97〜1.03 倍、構文解析と型検査の時間は 1.01〜1.03 倍 |

### フェーズ 5: VM（`vm/`）

| # | 内容 |
|---|---|
| 5-1 | ✅ 重複を消す（293 行 → 0）。命令の引数の表を `vm/operands.rs` の 1 つにした |
| 5-2 | ✅ `Compiler` から、独立した機能を別の型に出す: 命令列の組み立て（`CodeBuilder`）・名前と可視範囲（`NameScopes`）・制御の文脈（`FlowState`）。5,106 → 3,558 行（D-1） |
| 5-3 | ✅ コンパイラの長い関数とファイル（`compile_fn_inner`・`compile_expr_inner`・`compile_stmt`・`compiler/stmt.rs`） |
| 5-4 | ✅ 実行側: `run/exec_op.rs`（2,129 → 939 行）と `exec_rare` を分けた。`exec_op`・`run_hot`・`Op` は例外（D-3） |
| 5-5 | ✅ フェーズの終わりの確認: 出力・バイトコード 1188/1188 一致、拡張の診断 1,451 件一致。速さ（基準の時間 / 今の時間）は VM の区間 0.98〜1.04・コンパイル済み 1.00〜1.05 |
