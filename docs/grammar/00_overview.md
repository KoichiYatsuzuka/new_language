# Arrow 言語 — 処理の流れ

`.ar` ファイルが読み込まれてから実行されるまでの段階、どこで何の誤りが出るか、CLI のオプションをまとめます。
各段階の文法の詳細は 01〜13 のファイルを見てください。

---

## 全体の流れ

```
.ar ファイル（.arc なら埋め込まれたソースを取り出す）
    ↓ 字句解析                 … 改行をそろえ、トークン列にする
    ↓ 構文解析                 … AST を作る。import 先のファイルもここで読み、AST に埋め込む
    ↓ 展開                     … メタ関数・!装飾子・テンプレートの具体化を処理し、普通の AST にする
    ↓ 型検査と名前の解決       … 静的な誤りを全部集める。1 件でもあれば実行しない
    ↓ 実行                     … 最上位の文を順に、バイトコード VM で実行する
                                  （コンパイル済みの .arc を import していれば、その関数はネイティブコードで動く）
```

- **実行の前に止まる誤り**は、構文の誤り（`ParseError`）・展開の誤り（`MetaError` など）・静的な型の誤り
  （`StaticTypeError`）の 3 段階です。どれかが出たら、プログラムは 1 文も実行されません。
- 実行は**バイトコード VM だけ**で行います。AST をそのまま辿るツリーウォークで動くのは、定義文
  （`fn` / `class` / `import` など）を登録する処理だけです（[6. 実行](#6-実行) を参照）。

---

## 各段階

### 1. 読み込み

- `arrow <file.ar>`（または `-src <file.ar>`）でファイルを読みます。引数にファイルが無ければ標準入力から読みます。
- `.arc`（`--compile` が作るコンパイル済みモジュール）を直接渡すと、埋め込まれたソースを取り出して実行します。
- 読めなければ `Error reading ...` を出して終了します（exit 1）。

### 2. 字句解析

- ソースをトークン（種類と値、ファイル名・行・列）の列にします。
- 字句解析の前に、先頭の BOM を読み飛ばし、改行を LF にそろえます（CRLF・単独の CR も LF）。
- インデントから INDENT / DEDENT を作ります。括弧の中の改行は無視します。
- 数式の文字列（`m"..."` / `$...$`）はこの段階で Unicode に変えます。
- 詳細は [01_lexer.md](01_lexer.md)。

### 3. 構文解析と import

- 再帰下降のパーサーが AST（文の列）を作ります。誤りは**最初の 1 件で止まり**、位置つきの `ParseError` になります。
- **import 先のファイルもこの段階で読みます。** `.ar` / `.arc` は再帰的にパースして import 文の中に埋め込み、
  他言語（Python / C / C++ / C# / Rust / JavaScript）は型の情報（スタブ・ヘッダ・アセンブリ）を読みます。
  探索の規則は CPython と同じです（[09_imports.md](09_imports.md)）。
- 構文だけで決まる誤り（`class` を関数の中に書く・`quote` をメタ関数の外に書く など）もここで出ます。

### 4. 展開

- **メタ関数**（`exprconst fn` / `exprconst !fn`）と **`!装飾子`** を、ファイルの先頭から順に 1 回だけ処理します。
  メタ関数の定義は AST から消え、呼び出しと装飾子はメタ関数が置いたコードに置き換わります。
- **テンプレートの具体化**（`Box[int]`）もここで普通の宣言として作ります（実行時には具体化しない）。
- import したモジュールは、初めて読み込まれるときにモジュールごとに展開します。
- 誤りは `MetaError`（`compile_error` で止めた場合を含む）や `TemplateError` です。
- 詳細は [13_metafunctions.md](13_metafunctions.md)。

### 5. 型検査と名前の解決

- **型検査**が AST 全体を見て、静的な誤りと警告を集めます。誤りは**途中で止めずに全部**集め、表にして
  まとめて出します。import したモジュールの誤りも、そのモジュールの位置で一緒に出ます。
- 誤りが 1 件でもあれば実行しません（exit 1）。警告は `Warning: ...` として出し、実行は続けます。
- 型検査は、型の情報を**注釈**として AST に付けます。VM のコンパイラとネイティブのコンパイラは、これを
  命令を選ぶための手がかりにします（注釈が無くても意味は変わらない。速さだけが変わる）。
- **名前の解決**で、関数の局所変数をフレームの番号（slot）に、最上位の変数を大域の表の番号に置き換えます。
  実行時に名前で探さずに済むようにするためです。
- 誤りと警告の種類は [08_type_system.md](08_type_system.md)。

### 6. 実行

最上位の文を上から順に実行します。

| 文 | 実行のしかた |
|---|---|
| 定義文（`fn` / `gen` / `class` / `trait` / `protocol` / `new_type` / `enum` / `import` / `from import`） | ツリーウォークで登録する（関数の値・クラスを作る、モジュールを実行して束縛する） |
| それ以外の最上位の文（式・代入・`let` / `mut`・`if` / `for` / `while` / `try` …） | 文ごとにバイトコードへ翻訳して VM で実行する |
| 関数・メソッド・ジェネレータの本体 | 初めて呼ばれたときにバイトコードへ翻訳し、以後はそれを使い回す |

- VM に載せられない構文に出会ったら **`VmForceError`** で止まります（遅い経路へ黙って逃げることはありません）。
- ジェネレータは**遅延評価**です。`next()` や `for` が値を求めるたびに本体を進め、`yield` で止まります。
- import したモジュールの本体は、最初に import されたときに 1 回だけ実行します（2 回目からは同じモジュール）。
- **ネイティブコード**: `--compile` で作った `.arc` を import すると、ネイティブにできた関数は機械語で実行し、
  できなかった関数は VM で実行します（`partial-compile` skill）。
- 最後の文まで進んだら、途中で止まっているジェネレータを閉じて（`finally` を走らせて）終わります。

---

## 入口ごとの違い

同じ処理を通る入口がいくつかあり、通る段階が少し違います。

| 入口 | 違い |
|---|---|
| 通常の実行（ファイル・標準入力） | 上の全段階 |
| `--compile <file.ar>` | 展開と型検査まで同じ。実行はせず、`.arc`（ソースとネイティブコード）と `.ars`（型スタブ）を書き出す |
| `--repl` | 入力したブロックごとに解析して実行する。⚠ 展開器は走らない（メタ関数は使えない）。⚠ 静的な誤りを表示せずに実行を続ける（[open_bugs.md](../../implementation_plans/open_bugs.md) の #5） |
| デバッガ（`break_point`） | 実行を止めて対話する。止まった中で入力したコードには展開器は走らない（[10_special_features.md](10_special_features.md)） |
| VS Code 拡張 | 字句解析から型検査までを同じコード（wasm）で行う。実行はしない |

---

## 誤りの出方

| 段階 | 例 | 出力 |
|---|---|---|
| parse | `ParseError: ... at file:line:col` | 最初の 1 件 |
| expand | `MetaError: ...` / `TemplateError: ...` | 最初の 1 件 |
| static | `StaticTypeError`（種類は `TypeErrorKind`） | 全件を表で |
| warning | `Warning: ...` | 全件（実行は続く） |
| runtime | 捕まえられなかった例外（`ValueError: ...` など） | トレースバックつき |

- 誤りはすべて **stderr** に出て、exit code は **1** です。処理系の内部の不具合（Rust のパニック）は exit code 101 です。
- 環境変数 `AR_DIAG_OUT=<ファイル>` を立てると、誤りと警告を 1 行 1 件の JSON（段階・種類・位置・文面・
  実行時ならフレームの列）でそのファイルにも書きます（ゲートが使う。`src/diag_out.rs`）。
- `AR_CHECK_ONLY=1` を立てると、型検査まで行って実行せずに終わります。

---

## CLI のオプション

```
arrow <file.ar>                        # 実行する（-src <file.ar> でも同じ）
arrow <file.arc>                       # .arc に埋め込まれたソースを実行する
arrow                                  # 標準入力のソースを実行する
arrow --repl                           # 対話 REPL
arrow --compile <file.ar>              # .arc / .ars を作る（ネイティブコードには clang が要る）
arrow --compile-cs <file.dll>          # .NET の DLL から .ars スタブを作る
arrow --gen-cs-exports <managed.dll> [-o <file.cs>]   # cs-dll の export（C#）を作る
arrow <file.ar> --key value --flag     # スクリプトに引数を渡す
```

- `--key value` で渡した値は、スクリプトの中で大域変数 **`args`**（`dict[str, str]`）として読めます
  （`args["key"]` は `"value"`）。値を付けない `--flag` は `"true"` になります。
  ⚠ 今は型検査が `args` を知らず、読むと静的な誤り `name 'args' is not defined` になります
  （[open_bugs.md](../../implementation_plans/open_bugs.md) の #30）。
- `--vm=...` は廃止しました（実行は VM だけ）。渡すと警告を出して無視します。
- 開発中は `cargo run -- <file.ar>` などで同じオプションを使います。

---

## 実装の場所

| 段階 | 場所 |
|---|---|
| 入口・段階の配線 | `src/main.rs`（`run_program`・`compile_module`） |
| 字句解析 | `src/lexer/` |
| 構文解析・import の読み込み | `src/parser/`（import は `src/parser/imports/`） |
| 展開 | `src/meta_expand/`（テンプレートの具体化は `monomorph.rs`） |
| 型検査 | `src/type_check/` |
| 名前の解決 | `src/interpreter/resolver.rs`（型検査と合わせて `resolve_and_annotate` で呼ぶ） |
| 定義文の実行・実行時の状態 | `src/interpreter/` |
| バイトコード VM | `src/vm/`（翻訳は `compiler/`、実行は `run/`） |
| ネイティブコンパイル | `src/partial_compiler/` |

各サブシステムの詳しい説明は skills（`parser-internals` / `type-checking` / `interpreter-internals` /
`partial-compile` / `importation`）にあります。
