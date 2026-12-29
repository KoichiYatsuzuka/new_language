# Arrow 言語仕様ガイド

Arrow の言語仕様を調べるときの入口です。前半で言語の特徴をまとめ、後半で
[docs/grammar/](grammar/) の各ファイルに何が書いてあるかを示します。細かい規則は各ファイルを読んでください。

- grammar/ は**使い方**（文法と規則）です。処理系が**どう動くか**は [impl_info/](impl_info/) にあります。
- 運用（ビルド・ゲート・計画書の場所）は [CLAUDE.md](../CLAUDE.md)、実装の詳しい説明は `.claude/skills/` にあります。
- 残っているタスクは [implementation_logs/FUTURE_FEATURE.md](../implementation_logs/FUTURE_FEATURE.md) と
  [implementation_plans/](../implementation_plans/) にあります（この文書には書きません）。

---

## 言語の特徴

**Python の見た目をした、静的に強く型付けするスクリプト言語**です。拡張子は `.ar` で、インデントでブロックを作ります。

- **実行の前に型を検査する。** 構文解析と型検査のエラーが 1 つでもあれば実行しません。型検査のエラーは途中で止めずに
  まとめて報告します。型は推論しますが、関数の仮引数と戻り値には注釈が要ります。
- **`Any` / `Union` / `Option` の値は、型ガードで絞り込むまで使えない。** 属性を読むことも演算もできないので、
  `if x is T:` / `match` の `is T:` / `mustbe` で型を確かめてから使います。
- **変数には属性がある。** `let`（不変）/ `mut`（可変）/ `const`（展開時に決まる定数）/ `static mut` の
  どれかで宣言します。仮引数も `let` / `mut` で、書き換える引数には `mut` が要ります。`freeze x` で `mut` を `let` にできます。
- **値の写し方は属性で決まる。** `let` の値は変わらないので写さずに共有します。`mut` の値は、格納するとき・
  `let` の引数へ渡すときに写します。⇒ 別の持ち主を通して値が変わることがありません（Python のような参照の共有はしない）。
- **ブロックがスコープを作る。** `if` / `for` / `block:` などの中で束縛した名前はブロックの外では消えます。
  見えない名前を読むのは静的なエラーです。
- **制御構文は式にもなる。** `if` / `match` / `for` / `while` / `block` に `->T` を付けると値を返します
  （`block_return` で値を返し、`loop_yield` で値をリストに積む）。
- **クラスは継承できない。** 継承できるのは trait（インスタンスを作れない抽象型）だけです。protocol は
  メンバーの形だけで満たす型（構造的部分型）です。フィールドから `__init__` を自動で作ります。
  アクセス制御は `public:` / `private:` / `protected:` の区切りで書きます。
- **テンプレートとオーバーロードがある。** `fn f[T: Trait](..)` / `class C[T]:` と書き、呼ぶときは型引数を
  明示します（`f[int](x)`）。具体化は実行前（展開時）に行います。同名の関数を、引数の個数か型で見分けられる限り
  複数定義できます。
- **型をつくる手段**: `new_type`（同じ構造で別の名前の型）、`enum`、`Self`、`Intersection`、
  キャスト `=>` と `__cast__`。
- **`int` は 64 ビットで、桁あふれは `OverflowError`** になります（黙って折り返さない）。
- **メタ関数**（`meta` / `pre`）が、実行前にコードを生成して差し込みます。`@名前` に配置メタ関数を書くと、宣言を実行前に
  書き換える装飾子になります（普通の関数なら実行時のデコレータ）。
- **例外**は CPython 3.12 と同じ階層です。利用者の例外クラスは `Error` trait を実装します。
- **他言語のライブラリを呼べる。** `import[py]`（CPython で実行）、`import[cpp-dll]` / `import[cpp-lib]`（C / C++）、
  `import[rs]`（Rust の crate）、`import[cs-dll]` / `import[cs-proc]`（.NET）、`import[js-proc]`（Node.js）。
  モジュールの探索とパッケージの扱いは CPython と同じです。
- **実行方式**: 解決層とバイトコード VM で実行します。`--compile` でモジュールの関数をネイティブコード
  （LLVM IR 経由の `.arc`）にでき、import するとネイティブのほうを呼びます。
- **並行処理とイベント**: `mng <- async->T:` でタスクを `AsyncManager` に渡します（`let` は写し、`mut` は共有）。
  `Signal[T]` を `on` / `once` / `off` で購読し、`EventLoop` で発火を処理します。
- **道具**: 対話 REPL（`--repl`）、`break_point` で止まるステップ実行デバッガ、VS Code 拡張
  （CLI と同じ解析器を wasm で使う）。

Python との違いの一覧は [.claude/rules/language-differences.md](../.claude/rules/language-differences.md)、
Rust / Python との対照表は [language_comparison.md](language_comparison.md) にあります。

---

## grammar/ の各ファイルの内容

| ファイル | 内容 |
|---|---|
| [00_overview.md](grammar/00_overview.md) | 処理の流れの概要（各段階で利用者から見えること）、入口（`--compile`・REPL・デバッガ・VS Code 拡張）ごとの違い、エラーの段階と出方、CLI のオプション、スクリプトに渡す引数（`args`） |
| [01_lexer.md](grammar/01_lexer.md) | ソースの文字コードと改行、キーワードの一覧（書くと `ParseError` になる予約語を含む）、演算子、数値と文字列のリテラル（エスケープ・`b"..."`・f-string・数式の文字列）、インデント、コメント |
| [02_variables.md](grammar/02_variables.md) | `let` / `mut` / `const` / `static mut`（いつ写して不変にするか）、組の分解の宣言、`freeze`、再宣言の禁止（外側の名前も覆えない・組み込みの型名）、スコープ（ブロックスコープ・見えない名前のエラー・前方参照・関数から最上位の変数を書き換える）、クロージャの捕まえ方、`copy()` と `__copy__`、値の渡し方のまとめ |
| [03_expressions.md](grammar/03_expressions.md) | 演算子の優先順位、リテラル、f-string、`%` 書式、コレクションのリテラル、算術・比較・論理・ビット演算、型ガード `is`、キャスト `=>`、呼び出し、属性、trait 修飾 `::`、添字とスライス、テンプレートの型引数、式としての `block` / `if` / `for` / `while` / `match` |
| [04_control_flow.md](grammar/04_control_flow.md) | 条件は `bool`・Python に無い形、`if`（型ガードによる絞り込み・`Result` のガード）、`match`（`case` の値・`is` の型）、`for`（反復できるもの・ループ変数と `for mut`・内包表記）、`while`、`break` / `continue` / `pass`（式を通り抜ける）、`block:`、制御構文を式として使う形（`block_return` / `loop_yield`・置ける場所・値を返さないとき）、エラーの一覧 |
| [05_functions.md](grammar/05_functions.md) | `fn` と仮引数（`let` / `mut`・引数の渡し方・既定値と名前つき引数・可変長 `...` と `local::args`・呼び出しでの展開 `*xs` / `**d`・Python に無い形）、`gen`（遅延評価・`next` / `close`・後始末）、オーバーロードと見分けられる条件、テンプレート関数、関数の値と関数型の注釈・`__name__` / `__qualname__` / `__doc__`、クロージャと入れ子の関数の再帰、実行時のデコレータ `@`、`__cast__` による自動キャスト、`static fn` / `class_method fn`、再帰の深さ、エラーの一覧 |
| [06_collections.md](grammar/06_collections.md) | コレクションの型の一覧、要素の型（長さは型に入らない・空のコレクションの注釈）、リスト・タプル・辞書・セット・`frozenset`・`fixed_list` の操作とメソッド、展開 `*` / `**`、反復と内包表記（反復中の書き換え）、比較、辞書のキーにできる値、書き換えと属性・入れるときの写し、`py_list` などへの変換、エラーの一覧、CPython との違い、例題 |
| [07_classes_traits.md](grammar/07_classes_traits.md) | クラスの定義（継承は trait だけ・最上位だけ）、フィールド（`mut` / `let` / `const` / `static mut`・`let` フィールドの中身・`const` は値ごと不変・メンバーは裸の名前で読めない）、自動の `__init__`、アクセス制御の区切り（`protected` は trait だけ）、trait（仮想メソッド・既定の実装・フィールド）、protocol（適合・総称・組み込みの protocol・`is` による判定・trait との違い）、`Intersection`、テンプレートクラス（展開時の具体化）、`new_type`、`enum`、インスタンスを作る流れ、束縛メソッド、属性に入れた関数の呼び出し、ディスクリプタと `property`、特殊メソッドの一覧と演算子メソッドの手順、メソッドの検索順 |
| [08_exceptions.md](grammar/08_exceptions.md) | `try` / `except` / `finally`、`raise`、組み込みの例外（CPython の階層・`args`・`OSError` のフィールド）、利用者の例外クラス（`Error` trait）、例外の伝わり方、`assert` が無いこと（`raise AssertionError` で書く）、スタックトレース |
| [09_type_system.md](grammar/09_type_system.md) | 型注釈の書き方（容器の要素の型・モジュールの型の名前）、基本型（64 ビットの `int` と `OverflowError`・`int` は `float` に自動で変わらない・`bytes`・C の幅つきの型）、`Ptr[T]`、`Any` / `Union` / `Option` / `Intersection` / `Result` / `type[T]` / `function` / `Self` / protocol、`mustbe`、型ガードによる絞り込みの範囲、属性の型（関数を入れた属性・ディスクリプタ）、検査が走る時点、静的なエラー 87 種と警告 6 種の一覧、型推論と前方参照 |
| [10_imports.md](grammar/10_imports.md) | `import` / `from import` の構文、言語タグ、探索規則、相対 import、束縛（`import a.b` は `a`）、パッケージ、名前空間とモジュールの大域変数、モジュールの同一性、import 先の静的なエラー、`.ar` と `.arc` の選び方。言語ごとの節: Python（`[py]`・値の受け渡し・`py_list` など）、Rust（`[rs]`）、C / C++（`[cpp-dll]` / `[cpp-lib]`）、C#（`[cs-dll]` / `[cs-proc]`）、Node.js（`[js-proc]`） |
| [11_special_features.md](grammar/11_special_features.md) | 非同期タスク（`AsyncManager` と `<-`・何を写し何を共有するか・結果とエラーの読み方・外部言語とスレッドに縛られる値）、デバッガ（`break_point` のコマンドと `dbg::` 変数）、数式の文字列（`m"..."` / `$...$`）、trait 修飾アクセス `::`、Python にあって Arrow の構文に無いもの（`assert` / `@` / `:=`）。`block_return` などほかの文書にある機能への案内 |
| [12_events.md](grammar/12_events.md) | `Signal[T]` の作り方、購読と解除（`on` / `once` / `off`・`async` のハンドラ・ハンドラにできるもの）、発火（`emit` / `emit_async`）と属性、`EventLoop`（`run` / `post` と 1 回の流れ）、外部からの発火（`external_id`・C# のブリッジ）、型の検査が無いこと |
| [13_builtins.md](grammar/13_builtins.md) | Arrow の組み込み関数（`print`・`open` とファイルのメソッド・文字列の `repr` と長さ）、型の値（`bytes` など）、Python 互換の組み込み（`format` の書式・組み込みの名前を値として使う）、対応していない組み込み |
| [14_metafunctions.md](grammar/14_metafunctions.md) | メタ関数（純粋・配置）、`code:` と `Code`、`quote`、スプライス `<! !>`、メタ情報 `reflect(..)` と射影、型の値、`@装飾子`、展開の順序と使える組み込み、`gensym` / `compile_error`、テンプレートの展開時の具体化、モジュール、エラーの一覧 |
| [15_dependent_types.md](grammar/15_dependent_types.md) | 制限付き依存型: 値テンプレート `<\|N\|>`、前提条件 `{ }`、タグ `tag` / `assume`、照らし合わせの規則、実行時に確かめる場所、書けない場所、書き方の例、エラーの直し方、構文のまとめ |

### docs/ のほかのファイル

| ファイル | 内容 |
|---|---|
| [language_comparison.md](language_comparison.md) | Rust / Python / Arrow の書き方の対照表（宣言・型・関数・クラス・trait・テンプレート・enum・制御構文・例外・アクセス制御・非同期・import） |
| [ptr_protocol.md](ptr_protocol.md) | 外部の関数（C / C++・C#・Rust）と配列・文字データ・所有権のあるメモリを受け渡す構造体 `PtrProtocol` の約束（フィールド・要素の型名・flags・解放の責任） |

### impl_info/（動く仕組み）

| ファイル | 内容 |
|---|---|
| [impl_info/pipeline.md](impl_info/pipeline.md) | 段階ごとの処理、VM とツリーウォークの分担、エラーの JSON、src の地図 |
| [impl_info/lexer.md](impl_info/lexer.md) | 字句解析の構成、INDENT / DEDENT、位置 |
| [impl_info/ast.md](impl_info/ast.md) | 文と式の AST の形 |
| [impl_info/static_decisions.md](impl_info/static_decisions.md) | 型検査と名前の解決が残す情報、実行時の型の検査を省く範囲、フィールドの位置、多重定義、値の複製 |
| [impl_info/runtime.md](impl_info/runtime.md) | 属性の解決、束縛メソッド、ディスクリプタ、例外の伝わり方と照合、組み込みの表の置き場所 |
| [impl_info/imports.md](impl_info/imports.md) | import の読み込み、キャッシュ、cs-dll の ABI、cs-proc / js-proc の通信 |

---

## 目的別の索引

| 知りたいこと | 読むところ |
|---|---|
| 変数をいつ写し、いつ共有するか | 02「ミュータビリティと値渡し」、05「パラメータ」、10「非同期タスク」 |
| 型が合わないと言われた | 08「静的型エラーの種類」「型ガードナロイング」 |
| `Any` / `Union` / `Option` の値を使いたい | 08「特殊型」、04「型ガードナロイング」、03「型ガード」 |
| 継承の代わり | 06「trait 定義」「protocol 定義」「trait との違い」 |
| ジェネリクス | 05「テンプレート」、06「テンプレートクラス」、13「テンプレートとの関係」 |
| コードを生成したい（デコレータ・クラスの生成） | 13（実行時に関数を包むだけなら 05「デコレータ」） |
| Python のライブラリを使う | 09「Python モジュール」 |
| C / C++ / C# / Rust / JavaScript を呼ぶ | 09 の各言語の節、`PtrProtocol` は [ptr_protocol.md](ptr_protocol.md) |
| リストの長さや条件を型に書いて、実行の前に確かめたい | 14 |
| 例外の階層と捕まえ方 | 07 |
| 組み込み関数があるか | 12 |
| 高速化（ネイティブコンパイル） | `partial-compile` skill と [README.md](../README.md) の「部分ネイティブコンパイル」 |
