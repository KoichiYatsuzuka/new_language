# Arrow 言語 — 処理の流れ

`.ar` ファイルが読み込まれてから実行されるまでの段階、どこで何のエラーが出るか、CLI のオプションをまとめます。
各段階の文法の詳細は 01〜15 のファイルを見てください。

---

## 全体の流れ

```
.ar ファイル（.arc なら埋め込まれたソースを取り出す）
    ↓ 字句解析                 … 改行をそろえ、トークン列にする
    ↓ 構文解析                 … AST を作る。import 先のファイルもここで読み、AST に埋め込む
    ↓ 展開                     … メタ関数とその装飾子・テンプレートの具体化を処理し、普通の AST にする
    ↓ 型検査と名前の解決       … 静的なエラーを全部集める。1 件でもあれば実行しない
    ↓ 実行                     … 最上位の文を順に、バイトコード VM で実行する
                                  （コンパイル済みの .arc を import していれば、その関数はネイティブコードで動く）
```

- **実行の前に止まるエラー**は、構文のエラー（`ParseError`）・展開のエラー（`MetaError` など）・静的な型のエラー
  （`StaticTypeError`）の 3 段階です。どれかが出たら、プログラムは 1 文も実行されません。
- 実行は**バイトコード VM** で行います。VM に載せられない構文に出会ったら `VmForceError` で止まります（遅い経路へ黙って
  逃げることはありません）。

各段階の仕組み（AST・注釈・名前の解決・VM と定義文の分担）は [impl_info/pipeline.md](../impl_info/pipeline.md) にあります。

---

## 各段階で起きること

| 段階 | 利用者から見えること | 詳細 |
|---|---|---|
| 読み込み | `arrow <file.ar>`（`-src <file.ar>`）か標準入力。`.arc` を渡すと埋め込まれたソースを実行する。読めなければ `Error reading ...` | |
| 字句解析 | 先頭の BOM を読み飛ばし、改行を LF にそろえる。インデントがブロックになり、括弧の中の改行は無視する | [01_lexer.md](01_lexer.md) |
| 構文解析 | エラーは**最初の 1 件で止まる**（`ParseError`）。**import 先もここで読む**（探索は CPython と同じ） | [10_imports.md](10_imports.md) |
| 展開 | メタ関数（`meta` / `pre`）とその `@装飾子` を処理し、テンプレートを具体化する。エラーは `MetaError` / `TemplateError` | [14_metafunctions.md](14_metafunctions.md) |
| 型検査 | 静的なエラーを**途中で止めずに全部**集めて表で出す（import したモジュールのエラーも）。1 件でもあれば実行しない。警告は出して続ける | [09_type_system.md](09_type_system.md) |
| 実行 | 最上位の文を上から順に実行する | |

実行について:
- 関数・クラス・import の定義は、その文に来たときに登録されます（関数は巻き上げない）。
- import したモジュールの本体は、最初に import されたときに 1 回だけ実行します。
- ジェネレータは遅延評価です（値を求めるたびに次の `yield` まで進む）。最後の文まで進んだら、止まっているジェネレータを閉じて
  （`finally` を走らせて）終わります。
- `--compile` で作った `.arc` を import すると、ネイティブにできた関数は機械語で実行します（`partial-compile` skill）。

---

## 入口ごとの違い

同じ処理を通る入口がいくつかあり、通る段階が少し違います。

| 入口 | 違い |
|---|---|
| 通常の実行（ファイル・標準入力） | 上の全段階 |
| `--compile <file.ar>` | 展開と型検査まで同じ。実行はせず、`.arc`（ソースとネイティブコード）と `.ars`（型スタブ）を書き出す |
| `--standalone <file.ar> -o <dir>` | `--compile` と同じことを、import で届く全モジュールに行い、1 つのフォルダにまとめる。`<dir>/<file>.exe` を走らせると、`arrow.exe` も `.ar` も無しで `arrow <file.ar>` と同じに動く（引数・終了コードも同じ）。`arrow.exe` の隣の `arrow_runtime.dll` と `arrow_launcher.exe` を写すので、3 つを同じフォルダに置いておく。Python のモジュールはプログラムのものだけを写す（[10_imports.md](10_imports.md)）。C / C++・C#・JS・Rust の import はエラー。できたプログラムにインタープリターは無いので、機械語にならない文（`break_point`）があればビルドのエラー。元のソースも含まないので、エラーの表示はファイル名・行・列・関数の名前だけになる（[08_exceptions.md](08_exceptions.md)）。モジュールの `.arc` はそのプログラム専用で、`arrow` に渡したり import したりはできない |
| `--standalone-exe <file.ar> -o <dir>` | `--standalone` と同じプログラムを、`<dir>/<file>.exe` の 1 つだけにする（モジュールの機械語は exe に直接リンクする）。`arrow.exe` の隣の `arrow_standalone_rt.lib` とリンクして作る。Python のモジュールも exe の中から読む（例題 `examples/apps/one_exe.ar`） |
| `--target <os>-<cpu>`（`--compile`・`--standalone`・`--standalone-exe` に付ける） | 同じプログラムを、別の OS・CPU 向けに作る。名前は `windows-x86_64`・`windows-aarch64`・`linux-x86_64`・`linux-aarch64`・`linux-riscv64`・`macos-x86_64`・`macos-aarch64`。どの機械で作るときも、要るのは clang・lld と、`arrow` のフォルダの `targets/<os>-<cpu>/` に置いた相手向けの部品だけ（相手の OS の SDK や C のライブラリは要らない）。部品が無い・この `arrow` と別のソースから作ったものなら、取り方を示すエラー。できた `.arc` とプログラムは、相手の OS・CPU だけで動く。付けなければ、この機械向け。`--bundle` は、相手をフォルダから知るので要らない |
| `--repl` | 入力したブロックごとに展開・型検査して実行する。型検査は前のブロックで実行した変数・関数・クラスを知っている。静的なエラーがあればそのブロックを実行しない（エラーは `<repl:N>:行:列: StaticTypeError: ..` の 1 行ずつ。`N` はブロックの番号）。警告は表示して実行する。関数・クラスは後のブロックで定義し直せる（変数の宣言し直しはファイルと同じくエラー）。実行時のエラーはトレースバックを出す（open_bugs.md の #5） |
| デバッガ（`break_point`） | 実行を止めて対話する。止まった中で入力したコードには展開器は走らない（[11_special_features.md](11_special_features.md)） |
| VS Code 拡張 | 字句解析から型検査までを同じコード（wasm）で行う。実行はしない |

---

## エラーの出方

| 段階 | 例 | 出力 |
|---|---|---|
| parse | `ParseError: ... at file:line:col` | 最初の 1 件 |
| expand | `MetaError: ...` / `TemplateError: ...` | 最初の 1 件 |
| static | `StaticTypeError`（種類は `TypeErrorKind`） | 全件を表で |
| warning | `Warning: ...` | 全件（実行は続く） |
| runtime | 捕まえられなかった例外（`ValueError: ...` など） | トレースバックつき |

- エラーはすべて **stderr** に出て、exit code は **1** です。処理系の内部の不具合（Rust のパニック）は exit code 101 です。
- 環境変数 `AR_DIAG_OUT=<ファイル>` を立てると、エラーと警告を 1 行 1 件の JSON でそのファイルにも書きます（ゲートが使う・
  形式は [impl_info/pipeline.md](../impl_info/pipeline.md)）。
- `AR_CHECK_ONLY=1` を立てると、型検査まで行って実行せずに終わります。
- `AR_CHECK_ASSUME=1` は `--check-assume` と同じです（[15_dependent_types.md](15_dependent_types.md)）。

---

## CLI のオプション

```
arrow <file.ar>                        # 実行する（-src <file.ar> でも同じ）
arrow <file.arc>                       # .arc に埋め込まれたソースを実行する
arrow                                  # 標準入力のソースを実行する
arrow --repl                           # 対話 REPL
arrow --compile <file.ar>              # .arc / .ars を作る（ネイティブコードには clang が要る）
arrow --standalone <file.ar> -o <dir>  # 届く全モジュールを <dir>/modules/ にコンパイルし、<dir>/<file>.exe を作る
arrow --standalone-exe <file.ar> -o <dir>  # 同じプログラムを exe 1 つ（<dir>/<file>.exe）にまとめる
arrow --bundle <dir> -o <file.exe>     # --standalone で作ったフォルダの modules/ を、ソースなしで exe 1 つにまとめる
arrow --standalone-exe <file.ar> -o <dir> --target linux-aarch64   # 別の OS・CPU 向けに作る（--compile・--standalone でも同じ）
arrow --compile-cs <file.dll>          # .NET の DLL から .ars スタブを作る
arrow --gen-cs-exports <managed.dll> [-o <file.cs>]   # cs-dll の export（C#）を作る
arrow <file.ar> --key value --flag     # スクリプトに引数を渡す
arrow --check-assume <file.ar>         # `x assume タグ` のたびに、タグの関数を呼んで確かめる（15_dependent_types.md の 4.3）
arrow --version                        # 版・この機械の OS と CPU・ビルドの識別子を表示する（-V でも同じ）
arrow --help                           # 使い方を表示する（-h でも同じ）
```

- `--key value` で渡した値は、スクリプトの中で大域変数 **`args`**（`dict[str, str]`）として読めます
  （`args["key"]` は `"value"`）。値を付けない `--flag` は `"true"` になります。
  `args` の並びはコマンドラインに書いた順です（同じキーを 2 度書くと、値は後のもの、位置は初めのもの）。
  引数が無ければ空の dict です。`args` は実行したファイル（エントリ）の大域の変数で、import したモジュールの中からは
  読めません。大域の変数なので、同じ名前の変数は宣言できません（`VariableRedeclaration`。仮引数の名前には使えます）。
- `--key value`・`--flag` の形でない引数（`-x`、名前の無い値、2 つ目のファイル）は、捨てずにエラーにします（終了コードは 1 で、
  スクリプトは走りません）。値は 1 つの名前に 1 つです（`--n -5` は `args["n"]` が `"-5"`、`--xs 1 2` は `2` がエラー）。
  スクリプトの引数はファイルの後ろに書きます。ファイルが無い `arrow --key value` もエラーです（標準入力のプログラムと `--repl` は引数を
  受け取りません）。`--standalone` などで作ったプログラムも、同じ形の引数だけを受け取ります。
- `--version`・`--help`（`-V`・`-h`）は、それだけで書きます。ファイルより前でほかの引数と一緒に書くとエラーです。ファイルの後ろに書いた
  `--version`・`--help` は、スクリプトの引数になります（`arrow <file.ar> --version 2` なら `args["version"]` が `"2"`）。
- `--vm=...` は廃止しました（実行は VM だけ）。渡すと警告を出して無視します。
- 開発中は `cargo run -- <file.ar>` などで同じオプションを使います。
