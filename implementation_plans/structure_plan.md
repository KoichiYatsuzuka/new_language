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
| クラス | 型の定義と全部の `impl` の合計が 500 行以内。`Interpreter`・`GenCtx`・`TypeChecker`・`Parser`・`Compiler`（VM・D-1）は例外で、`TypeChecker`・`Parser`・`Compiler` は開始時点より減らす |
| 挙動 | 診断・出力・バイトコードが基準の exe と同じ（不具合の修正は別のコミット） |

- 大きさの上限と結合がぶつかったら、結合を優先する（細かく分けるほどディレクトリの間の参照が増えるため）。
- `impl` のブロックを区切るだけの分け方は、クラスの行数を減らしたことにしない（合計で数える）。

## 3. 範囲

`full_compile` ブランチが進行中（同ブランチのフェーズ 4〜6）なので、同ブランチが変えたファイルはフェーズ 7 に回す。

- フェーズ 7 まで触らない: `partial_compiler/`・`interpreter/native_api/`・`parser/imports/`・`main.rs`・`import_fs.rs`・`interpreter.rs`・`interpreter/exec/`・`interpreter/functions/`・`interpreter/eval/{calls,native}.rs`・`interpreter/event_loop.rs`・`interpreter/py_interop*`・`interpreter/raise_site.rs`・`interpreter/value/{instance,callables,class_ptr,thread_classes}.rs`。
- 例外: フェーズ 2 は、参照を切るための数行だけを上の場所でも変える。

## 4. 開始時点の数（2026-12-22・`speed_improvement` を取り込んだ後）

| 種類 | 超過 | フェーズ 2〜4 | フェーズ 5 | フェーズ 6 | フェーズ 7 |
|---|---|---|---|---|---|
| ファイル > 1000 行 | 37 | 14 | 2 | 7 | 14 |
| 関数 > 200 行 | 54 | 19 | 6 | 15 | 14 |
| 重複した行 | 2,124 | 421 | 293 | 430 | 980 |
| 型 > 500 行（例外の 4 型を除く） | 12 | 7 | 2 | 2 | 1 |

循環を断つのに要る例外の辺は 14 本（2-2 の後は 7 本・全部フェーズ 7 の範囲）。ディレクトリへの参照は 952（`src/` の直下どうし）と 840（`interpreter/` の中）。`ast.rs` などの共有の 1 ファイルへの参照は上限に入れない。

## 5. タスク

番号順に進める。各タスクで `gates_every_time.ps1`・`structure_check.ps1`・`compare_outputs.ps1 -A <基準>` を走らせる。lexer / parser / type_check を触ったら wasm を作り直して `compare_wasm_frontend.ps1`、型検査は `type_obligations.ps1` も。終わったら `-Update` で例外の上限を下げる。速度は各フェーズの終わりに測る。

### 済んだフェーズ

タスクごとの記録は [structure_log.md](../implementation_logs/structure_log.md)。どのフェーズも、出力とバイトコードは 1,188 件とも基準と同じで、速度の差は 10% 以内。

| フェーズ | 内容 |
|---|---|
| 1 ✅ | 準備: `speed_improvement` の取り込み・判定のスクリプト・基準の exe（`e9db7f07`・`target/baseline/arrow_base.exe`） |
| 2 ✅ | ディレクトリの間の循環を切る（例外の辺は 14 → 7 本） |
| 3 ✅ | 型検査（`type_check/`） |
| 4 ✅ | パーサ・展開・字句解析・AST・VS Code 拡張 |
| 5 ✅ | VM（`vm/`） |

### フェーズ 6: `interpreter/` のうち `full_compile` が変えていないファイル（D-4）

| # | 内容 |
|---|---|
| 6-1 | ✅ 重複を消す（相手が `full_compile` のファイルにあるものはフェーズ 7。`DeclOrigin` の一覧は例外・D-5） |
| 6-2 | ✅ `ops/`: `apply_binop`（469 → 47 行）を数・文字列（`scalar_binop.rs`）とコンテナ（`container_binop.rs`）に分ける。ハッシュ・等値・表示 |
| 6-3 | ✅ `classes/`: `eval_str_method`（666 行）などをメソッドごとの関数に分ける |
| 6-4 | ✅ `eval/`: 組み込み関数を `open.rs`・`sorting.rs`・`numeric.rs`・`builtin_classes.rs` に分ける。引数が式のままの入口は、引数を評価して評価済みの入口へ渡すだけにする |
| 6-5 | ✅ `ast_value.rs`・`cpp_bridge/codegen.rs`・テストの 2 ファイル |
| 6-6 | ✅ `ListData`（556 → 500 行以内）: 配列の種類ごとの処理を `Store` に置く |
| 6-7 | ✅ フェーズの終わりの確認: 出力・バイトコード 1188/1188 一致、拡張の診断 1,451 件一致。速さ（基準の時間 / 今の時間）は VM の区間 1.01〜1.05・コンパイル済み 0.99〜1.01 |

### フェーズ 7: 残り（`full_compile` が master に入った後）

始めるときに、そのときの `exceptions.json` からタスクに分ける。残りはファイル 17・関数 18・型 2（`ClassValue`・`InstanceData`）と重複。`interpreter` ⇄ `vm` ⇄ `partial_compiler` の循環は実行時の状態の共有なので、どこまで切るかをそのとき決める。

## 6. 決めたこと

| # | 決めたこと |
|---|---|
| D-1 | VM のコンパイラの型 `Compiler`（5,106 行）は、機能で分けられるなら分け、難しければ 500 行の例外にして開始時点より減らす（利用者 2026-12-23・元の U-1）。5-2 の 3 つは機能で分けられる。残りの文と式の翻訳は互いに再帰し、同じ状態を全部使うので例外にする（自由関数へ移すだけでは減らしたことにしない） |
| D-2 | ループの先頭の揃え（`-align-loops=32`）は、手元の `.cargo/config.toml` に `.cargo/config_template.toml` から写す（利用者 2026-12-23・元の U-2） |
| D-3 | `exec_op`（840 行）・`run_hot`（351 行）・`Op`（563 行）は分けない。分けると命令ごとに 2 段目の振り分けか関数呼び出しが入る。`vm-pitfalls` の実測では、アーム 1 つが外の関数の結果をそのまま返すだけで空のループが 23.4 → 34.4 ns になった。今回は分けた版を測っていない |
| D-4 | `full_compile` が変えていない `interpreter/` のファイルは、マージを待たずにフェーズ 6 で整える（利用者 2026-12-23・元の U-3）。同ブランチの 6-2（値の型と組み込み関数を別の crate に分ける）より前に済ませる |
| D-5 | `resolver.rs` と `exec/mod.rs` の `DeclOrigin` の一覧（12 行）は重複の例外にする。宣言の種類を足したときに両方のビルドが止まるよう、使う側がそれぞれ全部の種類を書く |

## 7. 未決事項（返事をもらうまで消さない）

なし。
