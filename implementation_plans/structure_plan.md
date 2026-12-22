# ソースの構造を整える計画（重複・結合・大きさ）

- 起票: 2026-12-22（利用者の指示）。ブランチは `refactoring`。
- 判定: `scripts/structure_check.ps1`（約 10 秒）。例外の一覧は `scripts/structure_check/exceptions.json`。

## 1. 目標（利用者 2026-12-22）

**実行速度を落とすことなく、重複コードを消し、ディレクトリを超えたクラスの結合を極限まで削ぐ。**

サブのタスク: ソースコードを 1000 行以内・関数を 200 行以内・クラス定義を 500 行以内に収める。

## 2. 完了条件（利用者 2026-12-22）

| 項目 | 条件 |
|---|---|
| 速度 | 1-3 の基準の exe と同じセッションで交互に測り、差が 10% 以内。超えたら原因を調べる |
| 重複 | 8 行以上の完全一致が 0。残すものは理由を書いて例外の一覧に載せる。書き方の違う「意味の重複」は対象外 |
| 結合 | ディレクトリの間の循環が、例外の一覧の辺だけになる。参照の総数を開始時点より増やさない |
| ファイル・関数 | 1000 行・200 行を超えるものが 0（テストを含む） |
| クラス | 型の定義と全部の `impl` の合計が 500 行以内。`Interpreter`・`GenCtx`・`TypeChecker`・`Parser` は例外で、`TypeChecker` と `Parser` は開始時点より減らす |
| 挙動 | 診断・出力・バイトコードが基準の exe と同じ（不具合の修正は別のコミット） |

- 大きさの上限と結合がぶつかったら、結合を優先する（細かく分けるほどディレクトリの間の参照が増えるため）。
- `impl` のブロックを区切るだけの分け方は、クラスの行数を減らしたことにしない（合計で数える）。

## 3. 範囲

`full_compile` ブランチが進行中（フェーズ 4〜6）なので、次は後のフェーズに回す。

- フェーズ 6 まで触らない: `partial_compiler/`・`interpreter/native_api/`・`parser/imports/`・`interpreter/exec/modules.rs`・`interpreter/functions/execution.rs`・`interpreter/value/instance.rs`・`main.rs`・`import_fs.rs`・`vm/`。
- フェーズ 5 まで触らない: `interpreter/` の残り。`full_compile` がクラス定義の機械語化（5-3）と値の型・組み込み関数の分離（6-2）を予定している。
- 例外: フェーズ 2 は、参照を切るための数行だけを上の場所でも変える。

## 4. 開始時点の数（2026-12-22・`speed_improvement` を取り込んだ後）

| 種類 | 超過 | フェーズ 2〜4 | フェーズ 5 | フェーズ 6 |
|---|---|---|---|---|
| ファイル > 1000 行 | 37 | 14 | 7 | 16 |
| 関数 > 200 行 | 54 | 19 | 15 | 20 |
| 重複した行 | 2,124 | 421 | 430 | 1,273 |
| 型 > 500 行（例外の 4 型を除く） | 12 | 7 | 2 | 3 |

循環を断つのに要る例外の辺は 14 本（2-2 の後は 7 本・全部フェーズ 6 の範囲）。ディレクトリへの参照は 952（`src/` の直下どうし）と 840（`interpreter/` の中）。`ast.rs` などの共有の 1 ファイルへの参照は上限に入れない。

## 5. タスク

番号順に進める。各タスクで `gates_every_time.ps1`・`structure_check.ps1`・`compare_outputs.ps1 -A <基準>` を走らせる。lexer / parser / type_check を触ったら wasm を作り直して `compare_wasm_frontend.ps1`、型検査は `type_obligations.ps1` も。終わったら `-Update` で例外の上限を下げる。速度は各フェーズの終わりに測る。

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
| 3-6 | `TypeRegistryBuilder`・`TypeRegistry`・`InferredType` を 500 行以内にする |
| 3-7 | 残りの関数とファイルを上限に収める |
| 3-8 | フェーズの終わりの確認（速度を含む） |

### フェーズ 4: パーサ・展開・字句・拡張

| # | 内容 |
|---|---|
| 4-1 | 重複を消す |
| 4-2 | `template_subst.rs`・`meta_expand/` の関数とファイル |
| 4-3 | `parser/`（`imports/` を除く）の関数とファイル |
| 4-4 | `lexer/`: `lex_symbol` と `Lexer` |
| 4-5 | `ast.rs`: `Stmt` とファイル |
| 4-6 | `crates/arrow-frontend` と VS Code 拡張（`wasm_providers.ts`） |
| 4-7 | テストのファイル（`parser_tests.rs`・`meta_expand/tests.rs`） |
| 4-8 | フェーズの終わりの確認（速度を含む） |

### フェーズ 5: `interpreter/`（`full_compile` が master に入った後）

始めるときに、そのときの `exceptions.json` からタスクに分ける。演算・ハッシュ・等値・属性の読みはよく通るので、1 つずつ速度を測る。

### フェーズ 6: 残り（`full_compile` が master に入った後）

始めるときにタスクに分ける。`interpreter` ⇄ `vm` ⇄ `partial_compiler` の循環は実行時の状態の共有なので、どこまで切るかをそのとき決める。

## 6. 未決事項（返事をもらうまで消さない）

| # | 決めること | 案（(A) が推奨） | いつまでに |
|---|---|---|---|
| U-1 | VM のコンパイラの型 `Compiler`（5,106 行）も 500 行の例外にするか。判定の報告のときに挙げ漏らした 5 つ目の大きな型 | (A) 例外にし、開始時点より減らす。(B) 500 行に分ける | フェーズ 6 |
| U-2 | ループの先頭の揃え（`-align-loops=32`）を手元の `.cargo/config.toml` に足すか。D-4（full_compile_plan.md）に合わせて追跡をやめ、`.cargo/config_template.toml` に置いた | (A) 利用者がひな形から写す。(B) 入れない | 2-3 |
