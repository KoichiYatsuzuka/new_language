# full_compile_plan.md の記録

[full_compile_plan.md](full_compile_plan.md)（済み）のタスクの記録（調べた結果・測った数）。番号は計画書のもの。

## 1-1 目標の試験（2026-12-21）

- `scripts/standalone_gate.ps1`。対象は `gate/` の正常系の入口 803 件のうち、import 先を含めて外部言語を使わない 623 件
  （外部言語 180 件のうち 139 件は Python だけ）。判定は `AR_DIAG_IMPORTS=1` が書く import の言語のタグ（`diag_out::import_lang`）。
- 結果: 目標 1 / 2 とも 0 / 623（ビルドのコマンドが無い）。
- 試験そのものの確かめ（`-MockBuild`・`arrow.exe` を `<名前>.exe` として置く）: 環境を絞ると DEPS（python312.dll・
  VCRUNTIME140.dll）と RUN（0xC0000135）が落ち、`-LooseEnv` では 623 件全部の exit・stdout・stderr が基準と一致した。

## 1-2 動かすのに要るもの（2026-12-21）

調べ方: ソース（`std::env`・`temp_dir`・`include_str!`・`Command::new`・`current_exe`）と、`standalone_gate.ps1 -MockBuild
-ExtraPath <Python のフォルダ>`（環境変数を SystemRoot / windir / SystemDrive / TEMP / TMP / PATH だけにし、PATH は System32・
Windows・Python のフォルダ。`ar_config.json` を置かない）で 623 件を走らせた結果。**623 件全部が基準と一致した。**

| 種類 | 要るもの | 根拠 |
|---|---|---|
| DLL（exe） | `python312.dll`・`VCRUNTIME140.dll`・`VCRUNTIME140_1.dll`。ほかは OS の DLL（kernel32・ntdll・advapi32・bcryptprimitives・`api-ms-win-core-synch`）と UCRT（`api-ms-win-crt-*`・Windows 10 から OS に含まれる） | exe の PE の import |
| DLL（`.arc`） | `kernel32.dll` だけ。生成コードは C ランタイムを使わない | 実行中に取り出した 202 個の DLL の import |
| 設定ファイル | 要らない。`ar_config.json` は Python・C#・JS の探索の場所を足すためだけに読み、無くてよい | 置かずに 623 件が一致 |
| 埋め込みのファイル | 組み込みのスタブ（`builtins.ars`・Python の `.pyi`）は `include_str!` で exe の中。exe の隣のファイルは読まない（`current_exe` を使っていない） | ソース |
| 一時フォルダ | `%TEMP%` に `.arc` の DLL を `<モジュール>_tl_<中身のハッシュ>.dll` で取り出し、プロセスをまたいで使い回す。7 日使われないと消す（623 件で 202 個・25 MB）。作業ディレクトリ（`private_temp_dir`）はコンパイルと外部言語だけ | `module_compiler::materialize_native_lib` |
| 環境変数 | PATH は `python312.dll` を見つけるためだけ（無いと起動しない・0xC0000135）。USERPROFILE・APPDATA などは要らない。`AR_*` は調べ用のフック、`PYTHONPATH` / `PYTHONHOME` は `import[py]` だけ | 絞った環境で 623 件が一致 |
| ほかに書くもの | 無い（テストが作業ディレクトリに書く `_tmp_*` だけ）。写したソース・出力のフォルダにも書かない | 走らせた後の更新日時 |
| 外部プロセス | 起動しない。`python` / `py` に尋ねる処理（`import_fs::python_lib_dirs`）は `import[py]` の探索だけ | ソース |

### C ランタイム

- `-C target-feature=+crt-static` でビルドした exe（`target/crtstatic`）は、VCRUNTIME への依存が消え、残る依存は `python312.dll`
  だけになった。同じ形の 623 件が全部基準と一致した（基準の gate/ もこの exe で走らせて落ちなかった）。大きさは 16.2 MB → 16.3 MB。
- 生成コードの DLL は C ランタイムを使わないので、静的に含めるかどうかに関係しない。
- 利用者の決定（計画書の D-2）: C の exe と同じ仕組みにする。Windows は Windows の機能を使い、ほかの OS はランタイムを同梱する。
  Windows の C ランタイムは、OS に含まれる UCRT（`ucrtbase.dll`・`api-ms-win-crt-*`）と、OS に含まれない VCRUNTIME（再頒布可能
  パッケージ）に分かれる。そこで UCRT は OS のものを使い、VCRUNTIME だけを静的に含める（ハイブリッド CRT）:
  `RUSTFLAGS=-C target-feature=+crt-static -C link-arg=/NODEFAULTLIB:libucrt.lib -C link-arg=/DEFAULTLIB:ucrt.lib`。
  この exe の import は OS の DLL と `api-ms-win-crt-*` と `python312.dll` だけになり、同じ形の 623 件が全部基準と一致した
  （16.2 MB で、今の exe と同じ大きさ）。設定は 3-1 で `.cargo/config.toml` に入れる。

## 1-3 Python 連携の分け方（2026-12-21）

### 今のつなぎ目

- インタープリターから Python への呼び出しは、`py_interop` の関数を通る（`native` なしのビルドには同じ関数の
  `py_interop_stub.rs` がある）。例外は `ops/display.rs` の 2 か所（`with_py` を直接使う）と、`PyObjHandle` の中身・`Clone` / `Drop`。
- 逆向き（Python からインタープリター）は、`Interpreter` のメソッド約 20 個（`call_value_evaled`・`get_attr_val`・`gen_next` など）と、
  `Value` の中身（`ListData`・`DictRef`・`ShRc`・`ClassPtr` を直接作り、読む）。
- `import[py]` が無くても、`=> py_list[int]` は CPython を使う。1-1 の試験はこの 2 件（`ffi/native_slices`・`lang/builtins/slices`）を
  対象に数えていたので外した（対象 621・対象外 182）。「Python を使うプログラム」を import のタグだけで決めてはいけない。

### 比べた方法

| 方法 | 結果 |
|---|---|
| OS の遅延読み込み（`/DELAYLOAD`） | 使えない（LNK1194）。exe は `python312.dll` のデータを 22 個 import している（`PyExc_ValueError`・`_Py_NoneStruct` など） |
| (A) 初めて使うときに読む | **動いた**（下） |
| (B) 付属 DLL を Python なし・ありの 2 種類作る | 境界が増えず安全。約 16 MB の DLL が 2 種類になり、起動用 exe が先にどちらを読むか決める（`py_list` も見る必要がある）。目標 2 の出来合いの exe も 2 種類要る。feature `native` を分ける |
| (C) Python の部分だけを DLL にする | 勧めない。両方の DLL が同じ Rust のコードを持つので、大域の状態が 2 組になる（型の記述子 `coll_ref` / `share_mark` の `DESC`・組み込みのクラスの表・dict のハッシュの種 `key_hash::SEEDS`・`NsId`・スレッドの番号・mimalloc）。1 つでも共有し忘れると、「入れたのに引けない辞書」のように黙って壊れる |
| Rust の `dylib` で大域を共有する | 標準ライブラリも DLL になり、`+crt-static`（計画書の D-2）と両立しない。試していない |

### (A) の作り方と結果

- リンクする `python312.lib` を、自前のものに替える。中身は `python312.dll` の全 1,696 個の名前について、書き換えられるスロット
  `__imp_<名前>` と、関数には `jmp [__imp_<名前>]` の入口。はじめは `__imp_Py_IsInitialized`（pyo3 が最初に呼ぶ関数）だけが自前の関数を指し、
  そこで `LoadLibrary("python312.dll")` して全部のスロットを `GetProcAddress` で埋める。無ければ何が足りないかを出して終わる。
  pyo3 には `PYO3_CONFIG_FILE` の `lib_dir` で渡す。**Arrow のソースは変えていない**（試作は C と MASM。名前は `dumpbin /headers python312.lib` から）。
- C ランタイムは D-2 の形。exe の import は OS の DLL だけになった。
- Python なしの環境（`standalone_gate.ps1 -MockBuild -MockExe`）: 621 / 621 が合格（DEPS を含む）。
- Python ありの環境: `gate/` の `import[py]` を書いたテスト 193 件が全部合格。
- Python が無いとき: `import[py]` のプログラムは `RuntimeError: this program uses Python (import[py]), but python312.dll was not found`・exit 1。
- 速さ: `py_boundary_bench`（2 回の最小）の差は 27 行とも正負が混ざった -27〜+8 ns（負の対照は取っていない）。`print(1)` の起動は中央値 14.2 → 12.5 ms。
- 大きさ: 16.27 MB。Python と FFI の両方を外した exe は 14.24 MB なので、使わないプログラムが余分に持つ Python の部分は 2 MB 以下。
- **利用者の決定（2026-12-21・計画書の D-3）: (A)。**
- 残る作業（3-1 と 3-5）: スロットの生成をビルドに組み込む・Python の場所の探し方（今は PATH だけ）・読み込みを `with_py` の入口で行い、
  失敗を例外にする・起動時の型検査が `.pyi` / 標準ライブラリを探す処理（6-4 で無くなる）。

## 2-1 入口の `.arc` のフォルダを import の起点にする（2026-12-21）

- 原因: `main.rs` が、表示用のファイル名の親を import の起点にしていた。`.arc` の表示名は `<compiled:名前>` でパスではないので、
  親が空（カレントディレクトリ）になる。
- 直し方: `load_entry` が、ソース・表示名・フォルダを別々に返し、`run_program` はフォルダを引数で受ける。表示名は、生成コードの
  報告（`ArRaiseSite`）と同じ名前なので変えていない。
- テスト: `src/main.rs` の `entry_tests`（ドット無し・相対・パッケージの import を持つ `.arc` を、別のフォルダから走らせる）。
  `cargo test` の中なので「毎回」のゲートはビルドだけを見る。まとめて確かめるのは 2-3 の後の `standalone_gate.ps1`。
- 確かめ（1 回限り）: 対象の 621 件をソースだけの `.arc` にし、`.ar` / `.arc` の無い別のフォルダをカレントにして走らせ、
  `arrow x.ar` と exit・stdout・stderr を比べた。直す前の exe は 5 件、直した exe は 611 件が同じ。残りの 10 件:
  - 5 件（`*_warning.ar`）: 静的な警告に出るファイル名だけが違う（結果は同じ。`standalone_gate.ps1` は警告を比べない）。
  - 3 件: 自分の `.ar` をカレントディレクトリから開くテストで、この確かめの置き方では `arrow x.ar` も落ちる。
  - 2 件（`raise_span_fields`・`raise_texts`）: `e.file` が `<compiled:名前>` になる。目標 1 は `arrow x.ar` と同じ出力を求めるので 2-3 で直す。
- ゲートの 1 回目は `compiled_frames_method_error.ar` が不合格だった。`.arc` を作り直した直後に DLL の読み込みが失敗した
  既知の不具合（open_bugs.md #14・2-4 で直す）で、走らせ直すと 1186 件が合格。

## 2-2 入口の `.arc` に埋め込んだ機械語を使う（2026-12-21）

- 作り: DLL の関数とクラスを、モジュールの本体が `fn` / `class` を**定義したとき**に結び付ける（`src/interpreter/exec/native_module.rs`・
  入口と import で同じ仕組み）。関数の値（`FnValue::native`）が入口を持ち、`call_value_evaled` が機械語へ振り分ける。以前の import は、本体を
  走らせ終えてから名前だけで関数を置き換えていた。
- 速さ: 数のループ 3,000 万回とメソッドの呼び出し 500 万回のプログラムを `.arc` にすると、約 1,180 ms → 140〜190 ms（起動を含む・2 回）。
- 確かめ（1 回限り）: 対象の 621 件を機械語入りの `.arc` にし、別のフォルダから起動して `arrow x.ar` と比べた。機械語が入ったのは 451 件、同じになったのは
  610 件。残りの 11 件は、2-1 から残る 10 件（警告のファイル名 5・`e.file` 2・自分の `.ar` を開くもの 3）と `recursion_limit`（open_bugs.md #1）。
  実行時に失敗する `_error.ar` 31 件も、違うのは `recursion_limit_error` だけ。
- 回帰の確かめ: `gate/` の全 1,226 件を、2-1 の exe と新しい exe でそれぞれの `.arc` を作って比べた。違いは新しいテスト 3 件（2-1 の exe では失敗）だけ。
  表のエントリを足したので `compare_outputs -A` は使えない（基準の exe が新しい `.arc` を読めない）。C++ / Rust の中継 DLL を使う 28 件は、この比較を
  走らせたシェルでは DLL を作れず、どちらも同じ所で止まった。この 28 件は `gates_every_time` で合格している。

### 見つけた食い違い（import した `.arc` では以前から起きていた）

直したもの（known_bugs.md #117〜#119）と、VM に残すことにしたもの。確かめは `gate/ffi/native_same_meaning.ar`・`native_decorated.ar`・`native_same_stem.ar`。

| 形 | 以前の結果 | 今 |
|---|---|---|
| `block:` 文の中の `block_return` | 抜けずに続きを走った | 直した |
| 間に `if` の式を挟んだ `loop_yield` | 値を黙って捨てた | 直した |
| 終わりが int の端に近い `range` の刻み 2 以上 | 数があふれて回り続けた | 直した（飽和加算） |
| `__init__` が入れないフィールド | 関数の入口で先に読み、`try` の外で落ちた | 直した（必ず入るフィールドだけを先に読む） |
| 装飾した関数（`@dec`） | 装飾が消えた | 直した（装飾する関数は VM で動く） |
| 組み込みと同じ名前の関数 | 定義の前の呼び出しも、その関数を呼んだ | 直した（呼ぶたびに名前を引く） |
| ブロックの中の入れ子の `fn` | ブロックの外でも見えた | 直した（その形は VM） |
| `let` の値を関数の値の `let` 仮引数へ渡す | いつも写した | 直した（コールバック `call_fn_let` を表の末尾に追加・156 個目） |
| `__cast__` を持つ値を渡す | `TypeError` | 外からの呼び出しは直した。生成コードの中の呼び出しは VM |
| 生成コードの中から呼んだ `gen` | 値を先に全部作った（`next` は `TypeError`） | VM のジェネレータを呼ぶ |
| 複素数のリテラル・`Undefined` | 黙って `None` になった | VM |
| `Self(..)`・import したテンプレートの具体化 | `NameError` | VM |
| 入れ子の `fn` が捕まえた、絞り込んだ `Result` | `TypeError` | VM |
| 同じ名前を import し直した後の `x is T` | 前のクラスで答えた | VM |

- 生成 IR: 2-1 の exe と比べて関数の中身が変わったのは 290 モジュール中 23（宣言 1 行の追加を除く）。どれも上の表の形。
- 遅くなった所: 生成コードの中で `for x in g(..)`（`gen`）を回すループ。値 210 万個のプログラムが 0.17 → 0.39 秒（起動を含む・1 回。VM だけなら 0.29 秒）。
  以前の速さは、値を先に全部作っていたから出ていた（終わらない `gen` では止まらなかった）。5-7 で戻す。
- 入口の関数が失敗したときのトレースバックの列は、VM と同じ呼び出しの位置にした（`native_call_failed`）。
- 見つけて起票したもの: open_bugs.md #120（型と同じ名前の関数を持つモジュールの注釈）。

## 2-3 全モジュールをまとめてコンパイルし、1 つのフォルダに出す（2026-12-21）

- コマンド: `arrow --standalone <入口.ar か .arc> -o <フォルダ>`（`src/partial_compiler/standalone.rs`）。出すもの:

  ```text
  <フォルダ>/modules/standalone.json      {"entry":"app/run.arc","format":1}
  <フォルダ>/modules/app/run.arc          入口
  <フォルダ>/modules/lib/util.arc         import したモジュール
  ```

  `modules/` の下は、全モジュールの共通の祖先のディレクトリからの位置関係をそのまま写す。import は入口・書いたファイルのディレクトリから
  探すので、探索の規則もモジュールの名前（`__parent__.lib.util`）も変えずに同じモジュールに届く。
- 流れ: 入口を検査しながら、import の処理が実際に読んだファイルを記録する（`parser/imports/standalone.rs`）→ モジュールごとにスレッドで
  コンパイルする → 全部できてから書く。モジュールは入口から import したときと同じ起点で読む（`--compile` はそのファイルを入口として読む）。
- エラーにするもの（何も書かずに exit 1）: C / C++・C#・JS・Rust の import（位置つき・D-1）、静的なエラー、機械語を作れないモジュール
  （clang が無いなど。`--compile` は警告だけでソースだけの `.arc` にする）、同じモジュールの `.ar` と中身の違う `.arc` を両方読む形、別のドライブの
  モジュール、`--standalone` が作っていない `modules` が出力のフォルダにあるとき。コンパイルできる関数が 1 つも無いモジュールはエラーにしない。
- `import[py]` はエラーにせず、Python とモジュールを写していないことを 1 行知らせる（3-5）。今は出来たフォルダに `.py` が無いので動かない。
- import の側で変えたこと: パッケージの `__init__.arc` も読む（以前は `--compile` で作っても読まなかった）。入口が `.arc` なら、`import[ar]` も `.ar` が
  無いとき `.arc` を読む（フォルダに `.ar` を置かないため）。
- エラーに出すファイル名: `.arc` を読んだときも `.ar` の名前にした（以前は `<compiled:名前>`）。機械語には今までどおり `<compiled:名前>` を書き、その定数の
  ポインタを DLL の表 `ar_src_names` に出す。読み込む側がポインタごとに表示名を覚え、エラーを組むときに引く（`llvm_codegen/src_names.rs`）。
  箇所の形は変えていないので `OBJECT_LAYOUT` は 12 のまま。ほかのモジュールのメタ関数が置いたコードも、元のファイルの名前になる。
- `NativeMethod: .. → native` の表示は無くした。

### 確かめ

- 621 件を `--standalone` でビルドし、ソースのフォルダを片付けてから `arrow <入口>.arc` を走らせ、`arrow x.ar` と比べた: ビルドは全部成功（94 秒・6 並列）、同じになったのは
  617 件。残りは自分の `.ar` を開く 3 件（`builtin_type_names`・`builtin_args`・`builtin_return_types`。1-1 の試験は `.ar` を写すので当たらない）と `recursion_limit`
  （open_bugs.md #1）。
  - ⚠ 初めの 1 回は、ほかに 13 件で `NativeLoad(DLL): .. LoadLibraryExW failed` が出た（結果は合っていた）。その 13 件だけ走らせ直すと全部同じ。
    作ったばかりの DLL を 10 並列で読むと起きるので、2-4 の再現に使える。
  - 比べる基準のうち 7 件は、写しに `.arc` を入れなかったので「コンパイル済みである」と確かめる所で落ちた。フォルダの側は合格している。
- `targets` に入らない残りの `gate/` のファイル 623 件: 外部言語を使う 74 件が D-1 のエラー、静的・展開のエラーを期待するものは全部エラー、
  正常系でビルドできないのは外部言語の 41 件だけ。失敗したときにフォルダは残らない。
- 生成 IR: 2-2 の exe と比べて、290 モジュール中 286 で `ar_src_names` の 1 行が増えただけ。関数の中身は同じ。
- `gate/` の出力（`compare_outputs`）: 違いは、ファイル名の表示、`NativeMethod:` の行、書き換えたテスト `native_raise.ar`、見つからない import の
  エラーに並ぶ候補（`__init__.arc` が増えた）だけ。
- 見つけて起票したもの: open_bugs.md #121（コンパイル済みの関数が Python のオブジェクトを `let` の仮引数で受け取る）・#122（枠の列）。どちらも import した
  `.arc` では以前から起きていた。
- 2-2 で足した単体テストが拡張のテスト（`arrow-frontend`）のビルドを壊していたのを直した。

## 2-4 埋め込みの DLL の読み込みの失敗を直し、単独で動かすときはエラーにする（2026-12-22）

### 原因（open_bugs.md #5・#14）

- 置いてある DLL を使い直すとき、更新日時を変えるために**書ける形で開いていた**（`module_compiler.rs` の `place_native_lib`）。Windows の
  `LoadLibrary` は、ほかの誰かが書ける形で開いている DLL を開けない（os error 32）。同じモジュールを読むプロセスが同時に走ると、1 つが
  更新日時を変えている間に別の 1 つが読み込んで失敗し、そのモジュールが VM で動いた。
- 確かめ: DLL を書ける形で開いたまま `arrow` を走らせると毎回 `LoadLibraryExW failed: .. (os error 32)` で VM に回り、属性だけを書ける形で
  開いたままなら機械語で動く。
- 再現の数: #14 の手順（DLL を消して 8 並列 × 25 回）・16 並列 × 30 回・中身を毎回変えて 10 並列 × 10 回・DLL を置いたまま 16 並列 × 30 回は、
  この機械では直す前の exe でも 0 回。直す前の exe の `compare_outputs`（`gate/` を 2 回）では 1 回起きた（`ffi/native_str_literals.ar`・#5 と同じ
  テスト）。直した exe は `gate/` を 3 回走らせて 0 回。

### 直したこと

- 更新日時は属性だけを書ける形で開いて変える（`open_to_touch`・Windows の `FILE_WRITE_ATTRIBUTES`）。
- 新しく置くときも、別名に書いてから**置き換えないリンク**（`hard_link`）で名前を付ける。同じ名前は同じ中身なので、先に置いたプロセスの
  ものを使う。中身の違うファイル（壊れた古いもの）があるときと、リンクを作れないファイルシステムだけ、以前の置き換える名前の変更にする
  （#5 で推測した、読み込み中のファイルを置き換える経路も無くなる）。
- 読み込めなかったときの表示に OS のエラーを足した（`libloading` の表示は `LoadLibraryExW failed` だけ）。

### 単独で動かすときはエラーにする

- `--standalone` で作ったフォルダの入口（いちばん近い `standalone.json` が入口に書いた `.arc`・`standalone::is_build_entry`）を走らせるときは、
  入口と import する `.arc` の DLL を開けなければ、VM へ回らず `NativeLoadError: cannot load the compiled code of '<モジュール>': ..` で exit 1
  （`Interpreter::native_required`）。`--compile` で作った `.arc` は今までどおり表示を出して VM で動く。読めない・形の違う `standalone.json` は
  エラー。起動用 exe（3-4）でも同じ印を立てる。
- 確かめ: `--standalone` のフォルダと `--compile` の `.arc` で、入口・import 先の DLL を書ける形で開いたまま走らせた。前者は `NativeLoadError`
  で exit 1、後者は VM で同じ結果。1-1 の対象の 624 件を `--standalone` でビルドして入口の `.arc` を走らせると（6 並列）、DLL の読み込みの
  失敗は 0 件、exit と stdout が `arrow x.ar` と同じなのは 623 件（残りは `recursion_limit`・open_bugs.md #1）。

### ゲート

- `gates_every_time`: 1,189 件中 1,183 件が合格。不合格の 6 件は numpy を import するテストで、2-3 の exe でも同じ（この機械の numpy 2.5.4 の
  型スタブが静的なエラーになる・open_bugs.md #2 に書き足した）。1-1 の試験も同じ理由で対象を分けられないので、その 4 件を `-Only` で外した。
- `compare_outputs -A <2-3 の exe>`: 違いは上の 1 件（直す前の exe の側の読み込みの失敗）だけ。負の対照（2-3 の exe 同士）も同じ 1 件。

## 3-1 `python312.dll` を初めて使うときに読み、C ランタイムを D-2 の形にする（2026-12-22）

### 作り方

- 1-3 の試作は C と MASM で `python312.lib` を作り替えたが、試作のファイルは残っていなかった。ビルドに組み込むにあたり、MASM と
  `PYO3_CONFIG_FILE` を要らない形に変えた: `build.rs` が pyo3 のリンクする `python312.lib`（`PYO3_PYTHON` の `sys.base_prefix\libs`）の
  短い import の記述を全部読み（関数 1,485・データ 211）、`__imp_<名前>` のスロットと関数の入口 `<名前>`（`jmp [__imp_<名前>]`）を
  `global_asm!` でこのクレートのオブジェクトに定義する。リンカーはオブジェクトの定義を先に使うので、`python312.lib` の中身は使われない。
- 関数のスロットは、はじめはその関数の読み込みの入口を指す。入口は引数のレジスタを残して `py_interop/dll.rs` の `__ar_py_lazy_load` を呼び、
  埋まったスロットへ飛び直す（試作は `Py_IsInitialized` の 1 つだけ）。データのスロットははじめ 0。
- Arrow が CPython を使い始める入口は `load_py_int_module`（`import[py]`）と `cast_to_python`（`=> py_list[T]` など）の 2 か所で、どちらも先に
  `require_python` を呼ぶ。読めなければ `RuntimeError: this program uses Python (import[py] math), but python312.dll could not be loaded (..)`
  （`try` で捕まえられる）。ほかの経路で pyo3 が CPython の関数を呼んだときは読み込みの入口が読み、読めなければ同じ理由を出して exit 1。
  DLL に無い関数（版の違う DLL）は、呼んだときに名前を出して exit 1。
- DLL の探し方は `LoadLibrary` の既定（今までの起動時と同じ）。Python の場所を探すのは 3-5。
- C ランタイム: `.cargo/config.toml` の `[target.x86_64-pc-windows-msvc] rustflags` に D-2 の 3 つの引数を書いた。⚠ このファイルは git で
  追跡していない（`.gitignore`・`PYO3_PYTHON` の機械ごとのパスがある）。利用者の決定（計画書の D-4）: 追跡せず、ひな形
  `.cargo/config_template.toml` を置いて README.md に写す手順を書く。環境変数 RUSTFLAGS があると使われないので、
  そのときは `build.rs` が警告を出す（確かめた）。

### 確かめ

- exe の import（`dumpbin /dependents`）: OS の DLL と `api-ms-win-crt-*` だけ。`python312.dll`・`VCRUNTIME140.dll` が消えた。17.02 → 17.18 MB。
- PATH を System32 と Windows だけにした: Python を使わないプログラムは動き、`import[py] math` は上の `RuntimeError` で exit 1、`try` の中の
  `=> py_list[int]` は `except RuntimeError` で捕まる。Python を PATH に足すと 3 つとも今までと同じ。2-4 の exe は 3 つとも起動しない（0xC0000135）。
- 単体テスト 3 つ（`dll.rs`・テストの exe を子のプロセスで走らせる）: `require_python` を通らずに pyo3 が CPython へ入っても読み込まれる
  （読み込みの入口の経路）・DLL が無いと入口は例外の文を返し、ほかの経路は exit 1。
- `standalone_gate -MockBuild`（`arrow.exe` を置いて、絞った環境で走らせる）: 624 / 624（DEPS と RUN を含む）。負の対照の 2-4 の exe は
  `lang\` の 349 件が全部 DEPS と RUN で落ちる。
- `gates_every_time`: 1,189 件中 1,183 件（不合格は 2-4 と同じ numpy の 6 件）。`compare_outputs -A <2-4 の exe>`: 1,189 / 1,189 が同じ
  （負の対照も 1,189 / 1,189）。1-1 の試験は 0 / 624（起動用 exe が無い）。`cargo test`: 1,735 件中 1,734 件（DxLib のヘッダが無い 1 件）。
- 速さは測っていない（Python の関数は今までと同じくスロットから呼ぶ。VM の速さは 3-2 で `speed_modes.ps1` を取る）。

## 3-2 `main.rs` の中身を lib に移し、`arrow.exe` を薄い入口にする（2026-12-22）

- `src/main.rs` を `src/lib.rs` に移し（`git mv`）、`fn main` を `pub fn main` にした。新しい `src/main.rs` は `arrow::main()` を呼ぶだけ。
  公開するのは `main` だけで、モジュールは今までどおりクレートの中で使う。mimalloc の `#[global_allocator]` も lib に置いた（lib をリンクした
  exe 全部に効く・テストも今までどおり mimalloc）。lib と exe は同じ名前 `arrow`。
- 3-1 のスロット（`global_asm!`）は lib の rlib に入り、リンカーが rlib から引く。`python312.dll` は exe の import に戻らなかった（`dumpbin`）。
  Python を PATH から外した 3 つの確かめも 3-1 と同じ結果。exe は 17.18 → 17.02 MB。
- 文書の `main.rs` を `lib.rs` に直した（スキル 3 つ・README・`docs/impl_info/pipeline.md`・ソースのコメント）。

### 確かめ

- `cargo test`: lib のテストとして 1,735 件中 1,734 件（DxLib の 1 件）。doctest は 0 件（10 件は ignore）。
- `gates_every_time`: 1,189 件中 1,183 件（numpy の 6 件）。3-1 の exe との `compare_outputs` と `compare_bytecode` は 1,189 / 1,189 が同じ
  （負の対照も 1,189 / 1,189）。1-1 の試験は 0 / 624、`-MockBuild` は 624 / 624。
- 速さ（`speed_modes.ps1 -Exes`・3-1 の exe を 2 つ写して負の対照にした・秒の中央値）:

| 区間（VM・11 回） | 3-1 の exe | 3-1 の exe（写し） | lib に移した exe |
|---|---|---|---|
| k1_step | 0.1931 | 0.1879 | 0.2041 |
| k2_energy | 0.0779 | 0.0762 | 0.0784 |
| k3_record | 0.0605 | 0.0606 | 0.0603 |
| k4_labels | 0.0324 | 0.0312 | 0.0318 |
| k5_spawn | 0.1476 | 0.1385 | 0.1409 |
| k6_boundary | 0.1993 | 0.1925 | 0.1895 |
| process_wall | 0.8278 | 0.8188 | 0.8496 |

  k1_step だけ同じ exe 同士の差（3%）より大きかったので、k1 だけを 21 回測り直した: 0.1800・0.1843・0.1843（lib に移した exe は写しと同じ）。
  コンパイル済みのモード（11 回）は、lib に移した exe が 2 つの 3-1 の exe より遅い区間は無い（同じ exe 同士の差は最大 5%）。最初の 7 回の測定は同じ exe 同士で最大 32% 違い、使えなかった。
  ⇒ VM の速さは落ちていない。

## 3-3 VM を含む付属 DLL を作る（2026-12-22）

### 作り方

- 別のクレート `crates/arrow-runtime`（ワークスペースのメンバー・cdylib）が、ルートの lib の `arrow::run_entry` / `arrow::runtime_version` を
  C の形で公開する。ビルドは `cargo build --release -p arrow-runtime` → `target/release/arrow_runtime.dll`（12.8 MB。`arrow.exe` は 17.2 MB で、
  `--compile` などのコマンドの分が入らない）。ルートの `cargo build` / `cargo test` はこのクレートをビルドしない。
  - ルートの lib を cdylib にもする形は取らなかった: `arrow.exe` と `arrow.dll` の `.pdb` の名前がぶつかり、`cargo test` のたびに DLL もリンクする。
  - ⚠ `members` に `"."` を書くと、その下の `crates/arrow-frontend` の exclude が効かなくなり、拡張の wasm がビルドできなくなった。書かない。
- 公開する関数（`dumpbin /exports` で 2 つだけ）:
  - `int32_t arrow_run_entry(const char *entry, int32_t argc, const char *const *argv)`: 文字列は UTF-8。終了コード（0・エラーは 1・パニックは 101）を
    返す。本体は 64 MB のスタックのスレッドで走らせ（`main` と同じ）、戻る前に DLL の stdout を書き出す（改行で終わらない残りが消えるため）。
    1 つのプロセスで 1 回だけ呼ぶ。`.arc` でない入口はエラー。利用者の引数は `arrow.exe` と同じ規則（`take_user_param` に切り出した）。
  - `const char *arrow_runtime_version(void)`: `"0.14.3 layout 12"`（クレートの版と `OBJECT_LAYOUT`）。照らすのは起動用 exe（3-4）。
- ⚠ cdylib は、リンクするクレートの `#[no_mangle]` の関数を全部公開する。初めのビルドでは `ar_event_fire`・`ar_channel_send`・
  `__ar_py_lazy_load` も出ていた。`ar_event_fire` は関数のポインタで渡すだけなので `#[no_mangle]` を外し、`__ar_py_lazy_load` は
  `build.rs` のアセンブリから `sym` で引くようにした。`ar_channel_send` は何もしない関数で、どこからも呼ばれていなかったので消した。
- エラーに出すファイル名: 付属 DLL は入口のディレクトリを `Parser::shown_root` に入れ、import したモジュールの名前をそこからの相対にする
  （`module_path::relative_to`・`main.ar`・`sub\m.ar`・`..\lib\util.ar`）。探索の起点も絶対パスにした。`arrow.exe` は今までどおり探索したパスを出す
  （`arrow <絶対パス>.ar` は絶対パスのまま）。

### 確かめ

- `cargo test -p arrow-runtime`（`tests/run_entry.rs`）: テストの exe が起動用 exe と同じく `LoadLibrary` で DLL を読み、別の作業ディレクトリから
  埋め込みのソースだけの `.arc` を走らせる。引数・改行で終わらない出力・入口より上のモジュールのエラーのファイル名・`.arc` でない入口・版の 4 件が合格。
  負の対照: 相対にしない（`load_entry(entry, false)`）と、ファイル名の 1 件が落ちる。
- 1-1 の試験の対象 624 件を `--standalone` でビルドし、試しの起動用 exe（読み込んで呼ぶだけ）で入口の `.arc` を DLL に走らせた（作業ディレクトリは
  テストのディレクトリ・PATH は System32 と Windows だけ）。`arrow <テスト>.ar` と exit・stdout・stderr（静的な警告を除く）が同じなのは 623 件。
  残りは `recursion_limit`（open_bugs.md #1・2-4 と同じ）で、その報告のファイル名は `recursion_limit.ar`・`..\..\lib\check.ar` になった。
- `gates_every_time`: 1,189 件中 1,183 件（numpy の 6 件）。3-2 の exe との `compare_outputs` と `compare_bytecode` は 1,189 / 1,189 が同じ
  （負の対照も 1,189 / 1,189）。`cargo test`: 1,737 件中 1,736 件（DxLib の 1 件）。拡張の wasm もビルドできる。1-1 の試験は 0 / 624（起動用 exe が無い）。
- 速さは測っていない（VM と生成コードの経路は変えていない。`compare_bytecode` が同じ）。
- 見つけて起票したもの: open_bugs.md #123（`args` の並びが走らせるたびに変わる・`arrow.exe` も同じ）。

## 3-4 起動用 exe を作り、`--standalone` が exe と付属 DLL を写す（2026-12-22）

### 作り方

- 別のクレート `crates/arrow-launcher`（ワークスペースのメンバー・bin `arrow_launcher`・依存は libloading と serde_json だけ）。
  `cargo build --release -p arrow-runtime -p arrow-launcher` で `arrow.exe` の隣に `arrow_launcher.exe`（248 KB）と DLL ができる。
  PE の import は kernel32・ntdll・api-ms-win-crt だけ（VCRUNTIME も Python も無い）。
- 起動用 exe がすること: 自分のフォルダの `modules/standalone.json` を読み、同じフォルダの `arrow_runtime.dll` を読み（作業ディレクトリや PATH の
  DLL は使わない）、DLL の版と `standalone.json` の `runtime` を照らし、`arrow_run_entry` に入口と引数を渡して、その終了コードで終わる。
  引数は UTF-8 でなければエラー。どの失敗も `Error: …` を出して exit 1。
- `standalone.json` は format 2: `{"entry":"app/run.arc","format":2,"runtime":"<版>"}`。版は `"0.14.3 layout 12 build 510e4deb7eb4efd2"`。
  - `build` は `build.rs` の `emit_build_id` が作る: src/ の全ファイル・`build.rs`・`Cargo.toml`・`Cargo.lock`・feature・profile・target の
    FNV-1a 64。クレートの版と `OBJECT_LAYOUT` だけだと、ソースを直して作り直した DLL と古い `.arc` の組み合わせを見分けられないため。
- `--standalone` は `arrow.exe` の隣の `arrow_launcher.exe` と DLL を、`<dir>/<入口の名前>.exe` と `<dir>/arrow_runtime.dll` に写す
  （`RuntimeFiles::beside_this_exe`）。隣に無いとき・DLL の版が `arrow.exe` と違うとき（debug の DLL など）はビルドの前にエラーにする。
  - 写し先に同じ名前のファイルがあり、そのフォルダに自分の `standalone.json` が無いときは上書きしない（利用者のファイルを消さない）。
  - 写しは `<名前>.<pid>.tmp` に書いてから名前を変える（途中で止まっても壊れた exe を残さない）。

### 確かめ

- `cargo test -p arrow-launcher`（`tests/launch.rs`）: 手で組んだフォルダ（起動用 exe・DLL・ソースだけの `.arc`）を別の作業ディレクトリから走らせる。
  引数の並び・exit 0 / 1・モジュールのエラーのファイル名が `sub\m.ar`（絶対パスが出ない）・版の違う DLL を断る・壊れたフォルダ（format が違う・
  `standalone.json` が無い・作業ディレクトリに置いた DLL は使わない）の 3 件が合格。`<module>` の行の `File ""` は open_bugs.md #11 なので見ない。
- `cargo test --lib standalone`: 5 件（偽の exe と DLL を写し、作り直しで置き換わり `.tmp` が残らないこと・他人のフォルダの `hello.exe` を
  上書きしないことを含む）。`cargo test -p arrow-runtime`: 4 件。`cargo test`: 1,739 件中 1,738 件（DxLib の 1 件）。
- 1-1 の試験（目標 1）: **624 件中 623 件**。残りは `recursion_limit`（open_bugs.md #1）。ビルド 244.6 秒・実行 70.1 秒。目標 2 は 0 / 624。
- `gates_every_time`: 1,189 件中 1,183 件（numpy の 6 件・open_bugs.md #2）。3-2 の exe との `compare_outputs` と `compare_bytecode` は
  1,189 / 1,189 が同じ。DLL の公開は今も 2 つだけ。
- 速さは測っていない（VM と生成コードの経路は変えていない。`compare_bytecode` が同じ）。

## 3-5 Python を探し、プログラムの Python のモジュールを写す（2026-12-22）

利用者の決定（計画書の D-5・元の U-6 の (A)）: 外部言語が Python だけのテストも完了条件に入れる。

### Python の探し方

- `python312.dll`（`py_interop/dll.rs` の `open_python_dll`）: ① `LoadLibrary` の既定（プログラムのフォルダ・System32・PATH。今までと同じ）、
  ② 無ければ、このビルドの版（`build.rs` が `ARROW_PY_VERSION=3.12` を渡す）で登録された Python（PEP 514: `HKEY_CURRENT_USER`、次に
  `HKEY_LOCAL_MACHINE` の `Software\Python\PythonCore\3.12\InstallPath`・`import_fs::registered_python_dir`）。python.org のインストーラーは
  PATH に足さなくても必ず登録する。② は `LOAD_WITH_ALTERED_SEARCH_PATH` で読み、DLL が頼る `vcruntime140.dll` も Python のフォルダから読む。
- 標準ライブラリは CPython が DLL の隣（`Lib\os.py`）に探す。② は `Lib\os.py` が無ければ使わない（CPython の初期化に失敗するとプロセスごと
  止まり、例外にできない）。① は確かめない（今までと同じ）。
- 型を読むための `import_fs::python_lib_dirs`: `py`・`python`・`python3` の次に、登録された Python の `python.exe` に尋ねる（実行時と同じ Python）。
- 見つからないとき: 実行時は `RuntimeError: this program uses Python (import[py] x), but Python 3.12 was not found: python312.dll is not …,
  and no Python 3.12 is registered (…); install Python 3.12 (64-bit) from python.org`。標準ライブラリの型が要る import は、起動前の
  `cannot find its types` に `; Python 3.12 was not found (…)` を足す（拡張の wasm は版を知らないので足さない）。
- 試験用に `AR_PY_NO_REGISTRY=1` で登録を見ない（Python の無い機械の代わり）。

### プログラムの Python のモジュールを写す

- パーサが型を読んだ Python のファイルのうち、エントリのディレクトリ・`python.search_paths`・相対の起点で見つけたもの
  （`Parser::python_program_dirs`）を `StandaloneScan::python_files` に記録する。PYTHONPATH・標準ライブラリ・site-packages のものは
  走らせる機械の Python が持つので写さない。
- それらが import するモジュールを、`--standalone` が Python の `ast` でたどる（`PY_IMPORT_CLOSURE`・探索先はプログラムのディレクトリだけ・
  関数の中の import も・親のパッケージの `__init__.py` も）。`modulefinder` は `__init__` の無いパッケージ（`gate/ffi/test_modules`）で
  落ちた（最初の試行で 133 件中 93 件がビルドできなかった）。`.py` の隣の `.pyi` も写す。
- `python.search_paths` から見つけたものがあれば、写した探索先だけを書いた `ar_config.json`（`python` だけ）を元の設定と同じ位置に作る。

### 確かめ

- `standalone_gate.ps1` に Python のテストを足した: 外部言語が Python だけのテスト（137 件）をビルドし、同じ絞った環境（PATH は System32 と
  Windows だけ）で登録された Python で走らせて `arrow x.ar` と比べ、`AR_PY_NO_REGISTRY=1` でもう 1 回走らせて、exit が 0 でも落ちたのでも
  なく `Python 3.12 was not found` が出ることを見る。作業ディレクトリには Python のモジュールと `ar_config.json` を写さない。
- 結果: 目標 1 は **623 / 624**（3-4 と同じ）、Python は **137 / 137**。ビルド 200.8 秒・実行 94.4 秒。
- 負の対照: 出来たフォルダから `chain_util.py`（`chain_top.py` だけが import する）を消すと `ModuleNotFoundError`、作った `ar_config.json` を
  消すと `cannot find its types` で落ちる。
- 単体テスト: `dll.rs` に、PATH を絞っても登録から読めるテストを足した。`standalone/tests.rs` に、型を読んだ `.py` と `.pyi`・関数の中で
  import するモジュール・`python.search_paths` のモジュールを写し、使わない `.py` を写さず、設定は `python` だけになるテストを足した。
  `cargo test`: 1,741 件中 1,740 件（DxLib の 1 件）。`cargo test -p arrow-runtime -p arrow-launcher`: 4 件・3 件。
- `gates_every_time`: 1,189 件中 1,183 件（numpy の 6 件）。3-2 の exe との `compare_outputs` と `compare_bytecode` は 1,189 / 1,189 が同じ。
  `compare_wasm_frontend`: 1,458 / 1,458 が同じ。
- 速さは測っていない（Python が PATH にあるときの経路は変えていない）。

## 3-6 目標 1 の完了条件を確かめ、`release.ps1`・スキル・文書を合わせる（2026-12-22・D-6）

### 完了条件の確かめ（3-5 の exe・`standalone_gate.ps1`）

- 外部言語を使わないテスト: 624 件中 623 件。落ちるのは `lang\functions\recursion_limit.ar` だけ: 単独で動かすと入口の `.arc` の機械語を
  使うので、深すぎる再帰が `RecursionError` にならない（open_bugs.md #1。利用者は 2026-12-04 と 12-15 に「見送る」と決めた）。
- 外部言語が Python だけのテスト（D-5）: 137 / 137。ほかに numpy の 4 件（`py_array_cast` など）は `arrow x.ar` でも型検査で落ちる
  （open_bugs.md #2・ゲートの 6 件の不合格と同じ）ので比べられず、`-Only` で外している。
- ⇒ §2 の条件（全部が同じ）には届いていない。この 5 件の扱いを未決事項 U-8 に載せた。

### `release.ps1`

- ビルドを `cargo build --release -p arrow -p arrow-runtime -p arrow-launcher` にし、付属 DLL と起動用 exe も配布先に置く（`--standalone` が
  `arrow.exe` の隣から写し、版が違えば断るので、3 つは同じビルドのものを一緒に置く）。前の版の配布先に無い（初めて置く版）ときは退避を飛ばす。
- 動作確認を `scripts/release_smoke.ps1` に分けた（単独でも走らせられる・既定は `target/release`）: `arrow.exe` で 1 行のスクリプトを走らせ、
  同じスクリプトを `--standalone` で一時フォルダにビルドし、PATH を System32 だけにして出来た exe を走らせる（どちらも `3` が出るか）。
- 確かめ: `target/release` で `RELEASE-SMOKE: ok`。負の対照: 付属 DLL を置かないフォルダでは `--standalone` が断って `FAILED`、DLL を足すと ok。
  `release.ps1` の全体は走らせていない（版を上げ、タグを付けるため）。構文の解析は 0 件・ASCII だけ。配る組の配列の扱いは単独で確かめた。
- `check_examples.ps1`（リリースの 0' 段）: 846 件中 841 件。落ちたのは環境の `event_external_handler`（スキルに書いてある既知のもの）と
  numpy の 4 件（open_bugs.md #2）。⇒ 次のリリースは、#2 が直るまで `-AllowExampleFailures` でこの 4 件も許す必要がある。

### スキル・文書

- `release` スキル（2・5・6 段と報告）、README のクイックスタート（`--standalone` と 3 つのビルド）、`docs/grammar/00_overview.md`
  （`--standalone` の行）。README の例（`examples/basics/variable.ar`）は、出来た exe の出力が `arrow` と同じことを確かめた。
- 例題は足していない: `--standalone` は文法ではなく、例題（`examples/`）は `arrow x.ar` で走らせる見本のため。

### 判定（D-6）と numpy 2.x の型スタブ（open_bugs.md #2）

- 利用者の決定（2026-12-22）: `recursion_limit` の落ち方は仕様（ガードページで止まり、ほかのプロセスには届かない）。numpy の 4 件は直してから判定する。
- 原因: numpy 2.x の型スタブは PEP 695 の総称のメソッド（`def __new__[ScalarT: generic](..)`・2.5.4 の `.pyi` に 1,619 個、1.26.4 は 0 個）で書かれ、
  抽出器が `(` の手前までを名前にしたので、名前が `]` で終わり、型検査がテンプレートの具体化とみなして、スタブの作り方の都合のエラーを
  import の行に出していた。機械によって出たり出なかったりしたのは numpy の版の違い（この環境は 3.12.3・2.5.4、起票した環境は 1.26.4）。
- 直したこと: `py_parse_func_def` が型引数の並び（制約の組・複数行の並び・`*Ts` / `**P` / 既定値）を名前から外し、注釈の中の型引数を `Any`
  にする。クラスの型引数の中の括弧を基底の並びと取り違えない・PEP 695 の protocol の型引数も読む。`gate/ffi/py_pep695_generics.ar`・`_error`。
- 確かめ: `gates_every_time` 1191 / 1191（numpy の 6 件も通った）、`compare_outputs -A`（3-5 の exe）の差は numpy の 6 件と新しい 2 件だけ、
  `compare_wasm_frontend` の差 0、`cargo test --lib` は既知の DxLib の 1 件だけ不合格、`check_examples` 846 件中 845 件（落ちたのは環境の
  `event_external_handler` だけ。⇒ 次のリリースで numpy のために `-AllowExampleFailures` は要らない）。
- 完了条件: `standalone_gate` は 624 件中 623 件（落ちるのは仕様の `recursion_limit` だけ）、Python のテストは 142 / 142（numpy の 4 件と新しい
  1 件を含む。`-Only` で外すものは無くなった）。⇒ 目標 1 は D-6 のもとで達した。
- 計画書から移した注: §2 の起票のときの「1,056 中 870」は import される側のファイルも数えた数。

## 4-1 exe の中のモジュールを import が読めるようにする（2026-12-22・D-7）

利用者の決定（計画書の D-7・元の U-2 の (A)）: あとで VM を不要にする前提で、まず VM を含む出来合いの exe の後ろにモジュールを付け足す。
exe の中の Python のモジュールは一時ファイルを作らずにメモリから CPython に読ませる。

### 作り方

- `import_fs::mount`（native だけ）: メモリの中のファイルの表を、あるディレクトリ（exe のフォルダの `modules`）の下に置く。その下のパスの
  `exists`・`is_dir`・`is_file`（新しく足した・wasm 版も）・`canonicalize`・`read_dir`・`read`・`read_to_string` は表だけで答え、ディスクを見ない。
  パスは目標 1 のフォルダと同じなので、import の探索・モジュールの名前・エラーに出すファイル名は変わらない。
- `standalone::is_build_entry` と `standalone.json` の読み（`read_manifest`・起動用 exe と同じ読み方）を `import_fs` に通した。`.arc` と Python の
  `ar_config.json` は前から `import_fs` で読んでいた。`.arc` の機械語は今までどおりメモリから一時フォルダに置く（後始末は 4-3）。
- 束の形（`src/bundle.rs`）: `ARBF`・版・個数・（名前・中身）の並び、末尾に長さと `ARBUNDLE`。exe の後ろに付けても exe は動く。
  起動時は末尾 16 バイトを読み、束の部分だけを読む。
- 出来合いの exe `arrow_standalone.exe`（`crates/arrow-standalone`・ルートの `arrow` を静的にリンク・12.6 MB）: `arrow::run_bundled_exe` が
  束を読んで表に置き、`standalone.json` の入口を `run_entry` で実行する。束の `runtime` が自分の版と違えば走らせない。束の無い exe は
  `--arrow-runtime-version` で版を答える（ほかはエラー）。
- `arrow --bundle <--standalone のフォルダ> -o <exe>`: `modules/` を束にし、`arrow.exe` の隣の `arrow_standalone.exe` の写しの後ろに付ける。
  版を照らし、束の付いた exe を元にしない。フォルダは変えない。4-2 の `--standalone-exe` はこれを使う。
- Python（`py_interop/modules.rs` の `install_bundle_importer`）: 表があれば、初めて Python のモジュールを読むときに `sys.path_hooks` の先頭に
  フックを置く。表の下のパスを受け持ち、`importlib.abc.SourceLoader` で表から読む（パッケージ・`__init__` の無いパッケージも）。`.pyd` は読めない。
- `release.ps1` のビルドと配る組に `arrow_standalone.exe` を足した。

### 確かめ

- `standalone_gate.ps1 -Goal 2 -ViaBundle`（新しい切り替え: `--standalone` で作ったフォルダを `--bundle` で 1 つにまとめ、元のフォルダを消す）:
  **624 件中 623 件**（落ちるのは仕様の `recursion_limit` だけ・D-6）、Python は **142 / 142**。出力のフォルダは exe 1 つだけ（FILES の確かめ）、
  PE の import に Python・VCRUNTIME が無い（DEPS）。Python のモジュールはディスクのどこにも無いので、合格はメモリから読めたことを示す。
  ビルド 338.4 秒・実行 80.9 秒。目標 1（`-Goal 1`）も 623 / 624・142 / 142 のまま。
- `cargo test -p arrow-standalone`（`tests/bundled.rs`）: 2 件。exe 1 つだけを別の作業ディレクトリで走らせ、引数の並び・exit 0 / 1・エラーの
  ファイル名が入口からの相対（絶対パスが出ない）・exe の隣にディスクの `modules/` を置いても読まない。束の無い exe は版だけを答え、束の付いた
  exe を元にすると断る。`src/bundle.rs` の単体テスト 1 件。`cargo test --lib`: 1,744 件中 1,743 件（DxLib の 1 件）。
  `cargo test -p arrow-runtime -p arrow-launcher`: 4 件・3 件。
- `gates_every_time` 1191 / 1191。`compare_outputs -A`（3-5 の exe）の差は 3-6 と同じ 8 件（numpy と PEP 695 のテスト）だけ。
  `compare_wasm_frontend` の差 0（1,460 件）。
- 速さは測っていない（表が無いときは `OnceLock` を 1 回読むだけ）。

## 4-2 入口の `.ar` から exe 1 つを作る（2026-12-22）

### 作り方

- `arrow --standalone-exe <入口> -o <フォルダ>`: `--standalone` と同じコンパイル（`standalone::compile_program` に切り出した）をし、`modules/` の
  中身をフォルダに書かずに束にして、`arrow.exe` の隣の `arrow_standalone.exe` の写しの後ろに付ける。フォルダに置くのは
  `<入口の名前>.exe` だけ。1-1 の試験が前から前提としていた形。出来合いの exe の版はコンパイルの前に照らす。前に `--standalone-exe` が作った exe
  （束の付いた exe）だけを置き換え、ほかのファイルは上書きしない。`--bundle` は残した（`--standalone` のフォルダから作る道）。
- 4-1 で落ちていたもの: `__init__` の無い空のパッケージ（ファイルが無いディレクトリ）は束に入らず、exe の中で `import empty` が見つからなかった
  （gate/ にはこの形が無く、`standalone` の単体テストだけが書いていた）。束の版を 2 にし、名前が `/` で終わる空の項目をディレクトリとした
  （`--standalone-exe` は空のパッケージを、`--bundle` は空のディレクトリを入れる・`import_fs::mount` が読む）。
- `standalone_gate.ps1` の `-ViaBundle`（4-1 の 2 段のビルド）を外し、`-Goal 2` は `--standalone-exe` で 1 段にビルドする。
- `release_smoke.ps1` に `--standalone-exe` の確かめを足した（exe だけができ、PATH を絞って `3` が出るか）。

### 確かめ

- `standalone_gate.ps1 -Goal 2`: **624 件中 623 件**（落ちるのは仕様の `recursion_limit` だけ・D-6）、Python は **142 / 142**。ビルド 230.2 秒
  （4-1 の 2 段では 338.4 秒）・実行 82.8 秒。- `standalone_gate.ps1 -Goal 1`（`build` を `compile_program` に分けた後）: 623 / 624・142 / 142 のまま。
- `cargo test -p arrow-standalone`: 3 件（新しい `the_entry_becomes_one_exe`: `.ar` から機械語つきの exe を作り、フォルダは exe 1 つだけ・
  作り直すと置き換わる・ほかの exe は上書きしない・ソースを消して空のパッケージと入口より上のモジュールが動く。4-1 の試験にも空のパッケージを
  足した）。`src/bundle.rs` の単体テストに空のディレクトリの項目を足した。`cargo test --lib`: 1,744 件中 1,743 件（DxLib の 1 件）。
  `cargo test -p arrow-runtime -p arrow-launcher`: 4 件・3 件。
- `gates_every_time` 1191 / 1191。`release_smoke.ps1` ok（`--standalone-exe` の確かめを含む）。`stale_doc_refs` OK。
- `compare_outputs -A` と `compare_wasm_frontend` は走らせていない: `arrow <テスト>.ar` の経路と wasm で読む部分（`import_fs` の wasm 版）は変えていない。

## 4-3 `.arc` の機械語をメモリから読み込む（2026-12-23・D-8）

### 決める前に調べたこと

- それまでは `%TEMP%\<モジュール>_tl_<中身のハッシュ>.dll` に書いて読み、プロセスをまたいで使い回していた。同じモジュール名の DLL を新しく
  書いたときだけ、7 日使われていないものを消していた。この PC の `%TEMP%` には 13,262 個（1.8 GB）あり、ほとんどはこの 1 週間のゲートのもの。
- 5 モジュールの exe の起動: DLL が無い（書いてから読む）と 527〜551 ms、有る（使い回す）と 20〜29 ms。差はウイルス対策の検査（1 個約 0.1 秒）。
- 走っている間は読み込んだ DLL を消せない。`FILE_FLAG_DELETE_ON_CLOSE` で開いたまま `LoadLibrary` すると読めるが、プロセスが終わっても
  ファイルは残った（イメージとして写したファイルは消されない）。
- 案: (A) 使い回しのまま専用のフォルダで古いものを消す、(B) メモリから読み込む、(C) 起動ごとに書いて次の起動で消す。利用者は (B)。

### 作り方

- `src/mem_dll.rs`（Windows の x64 / ARM64）: OS のローダーの代わり。節を写し、`IMAGE_REL_BASED_DIR64` の再配置、`LoadLibraryA` /
  `GetProcAddress` で import を埋め、節ごとの保護、`.pdata` を `RtlAddFunctionTable` で登録、入口（静的にリンクした C ランタイムの
  `_DllMainCRTStartup`）を `DLL_PROCESS_ATTACH` で呼び、export の表から記号を引く。生成コードの DLL は KERNEL32 だけを import し、TLS の表が無い。
  TLS・遅延 import・forwarder・ほかの種類の再配置・ページ未満の節の境界はエラー（黙ってファイルへ回さない）。解放しない。
- `NativeLibWrapper` をファイルの DLL（`libloading`）とメモリの DLL の 2 種類にし、記号は `symbol`、解放させないのは `pin` で引く。
  `.arc` の DLL（`import` した `.arc` と入口の `.arc`）はメモリから、`import[rs]` の中継（Rust の DLL・TLS を使う）と C / C++ の中継はファイルから。
  メモリの DLL の名前（`native_libs` の鍵・エラーの表示）は `<memory>\<stem>_tl_<中身のハッシュ>.dll`（同じプロセスで同じ名前を 2 回使わない）。
- `AR_NATIVE_FROM_FILE=1` で前のとおりファイルから読む（メモリの DLL はデバッガ・スタックのサンプリングにモジュールとして見えない）。
  `prof_stacks.ps1` が付ける。Windows 以外は今までどおりファイル（計画書の未起票）。
- `arrow.exe` も同じ（`.arc` の読み込みは 1 つの経路）。ゲートの `.arc` も全部メモリから読むので、`gates_every_time` がローダーの試験になる。
- `standalone_gate.ps1`: 一時フォルダを走らせるごとに別の空のフォルダにし、終わった後に何か残っていれば `TEMP:` で落とす。

### 確かめ
- `standalone_gate.ps1 -Goal 2`: 624 件中 623 件（落ちるのは仕様の `recursion_limit` だけ）、Python は 142 / 142（Python の無い回を含む）。
  新しい `TEMP:` の確かめで落ちたものは無い（走らせた 908 回とも一時フォルダは空）。ビルド 181.5 秒・実行 74.6 秒。`-Goal 1` も 623 / 624・142 / 142。
- 負の対照: 同じ exe を空の一時フォルダで走らせると、メモリからなら 0 個、`AR_NATIVE_FROM_FILE=1` なら 5 個の DLL が残る。
- 同時の起動: 5 モジュールの exe を 16 個同時に起動して 10 回、160 回とも exit 0・出力 `182`・stderr 空。起動は 23〜25 ms（使い回しの 20〜29 ms と同じ）。
- `gates_every_time` 1191 / 1191（`arrow.exe` も `.arc` をメモリから読む）。`compare_outputs -A`（4-2 のコミットの exe）: 1191 / 1191 が同じ。
- `cargo test --lib`: 1,747 件中 1,746 件（DxLib の 1 件）。`mem_dll` の単体テスト 3 件（clang で作った C の DLL を 2 回読み込み、大域が別々・
  C ランタイムの `malloc` / `snprintf` が動く。DLL でないもの・exe・TLS を使う DLL・切れた DLL は断る）。単独で動く入口が DLL を開けないときの
  エラーの文言のテストを直した。`cargo test -p arrow-runtime -p arrow-launcher -p arrow-standalone`: 4 / 3 / 3 件。`release_smoke` ok。

## 4-4 目標 2 の完了条件を確かめ、例題を足す（2026-12-23）

- `standalone_gate.ps1 -Goal 2`（4-3 と同じ exe）: 624 件中 623 件（落ちるのは D-6 で仕様とした `recursion_limit` だけ）、Python は 142 / 142
  （Python の無い回で足りない Python を示すことを含む）。FILES・DEPS・TEMP の確かめで落ちたものは無い。ビルド 175.8 秒・実行 75.9 秒。
  ⇒ 目標 2 は D-6 の条件で届いた。
- 例題 `examples/apps/one_exe.ar`（`import one_exe_lib.stock`・`args` で品目と数を受け取る・在庫より多いと `ValueError`）。
  `--standalone-exe` で出力のフォルダに `one_exe.exe`（12.9 MB）だけができ、`%TEMP%` から PATH を System32 だけにして走らせると、引数なし・
  `--item pear --count 2`・`--item pear --count 9` の 3 通りで exit と標準出力が `arrow examples/apps/one_exe.ar` と同じ。
  `--count 9` の stderr はトレースバックの入口の枠だけ違う（`arrow` は `File "", in <module>`（open_bugs.md #11）、exe は `line 23, col 1`
  （呼び出しの列は 12・#122 に追記））。`arrow` の側は 4-2 のコミットの exe でも同じ。
- C++ の import（`gate/ffi/async_native_call.ar`）は `--standalone-exe` が ParseError で止める（D-1）。
- README.md・`docs/grammar/00_overview.md`（入口の表と CLI の一覧に `--standalone-exe` / `--bundle`）・`docs/grammar/09_imports.md`
  （exe 1 つのときの Python のモジュール）に書いた。
- `gates_every_time` OK。`check_examples` 847 件中 846 件（落ちたのは `event_external_handler`: この PC の `ar_config.json` に Rust の
  crate `libm` の場所が無い・使い方の `-Allow` の例と同じもの）。
## 5-1 機械語にならない関数の理由を `--compile` が出す（2026-12-23）

### 作り方
- 適格判定（`stmt_eligible` / `expr_eligible` / `eligible_fn`）を `bool` から `Elig = Result<(), String>`（理由）にした。文と式の判定は全部の
  変種を名前で書く（`_ =>` が無い）ので、変種を足すと理由を決めないとビルドが通らない。入れ子の `fn` を持ち上げられない理由（`lift.rs`）・
  オーバーロード・`vm_only.rs`（`VmOnly::check`）・持ち上げた `fn` の理由も同じ文字列にした。
- `generate_llvm_module_of_file` が関数ごとの結果 `FnStatus`（`Native` / `Interpreted(理由)` / `Template`）を返す。数えるのは最上位の
  `fn` / `gen` と、クラス・trait の本体を持つメソッド（抽象メソッドは数えない）。テンプレートの定義（テンプレートのクラスのメソッドを含む）は
  `Template`。trait の本体を持つメソッドは生成しないので `Interpreted`（理由 `a method body in a trait`）。
- `module_compiler::compile_native` が `Interpreted` を 1 行ずつ出す（`NativeLib:  stays interpreted: ..`・`--compile` と `--standalone`）。clang が
  失敗したら `Native` を `Interpreted` に直す。`AR_NATIVE_REPORT=<file>` で全部の関数を 1 行ずつ書く。
- 理由の文の変わる部分（名前・型）は `'..'`、構文は `  ` で囲む。`scripts/native_coverage.ps1` が `gate/` を一時フォルダに写して全部の `.ar`
  （`_error` を除く 1,074 件）を `--compile` し、`'..'` を伏せて種類ごとに数える（約 100 秒）。

### 結果（`gate/`・`native_coverage.ps1`）

6,603 個中 6,058 個が機械語、545 個が VM（理由は 38 種類）。テンプレートの定義 126 個は数えない。コンパイルできないファイルは 3 件
（`gate/modules/module_errors/` のわざと静的なエラーを持つモジュール）。計画書の 7,725 / 7,005（2026-12-21）は数え方が記録に無く、比べられない。

| 理由 | 数 | 計画書のタスク |
|---|---|---|
| オーバーロード（うち明示の `__init__` とパーサが作る `__init__` が並ぶもの 118・open_bugs.md #3） | 156 | 5-6 |
| 入れ子の `fn`（持ち上げられない: `mut` を捕まえる 51・値として使う 40・テンプレート / 静的 / 既定値 12 ほか） | 131 | 5-5 |
| `vm_only.rs` の理由（`Result` の中の値 13・`Self` 9・`new_type` 5・2 度の import 4・`uint` 4 ほか） | 39 | 5-6 |
| `mustbe` | 37 | 5-6 |
| モジュールの大域への代入（`x = ..` / `x += ..`） | 34 | 5-2 |
| 名前つき引数（このモジュールの関数でないものへ 24）・可変長の引数 2 | 26 | 5-6 |
| `for mut` | 25 | 5-5 |
| trait の本体を持つメソッド | 24 | 5-6 |
| `dbg::` / `local::` の名前 15・`break_point` 8 | 23 | 5-6 |
| 入れ子の `gen` | 12 | 5-5 / 5-7 |
| `static mut` | 11 | 5-5 |
| 関数の中の `enum` | 9 | 5-6 |
| ほか（装飾子 6・キャスト `=>` 5・複素数 2・`Undefined` 2・交差型・`*` の展開・`Name[T]` でない具体化 各 1） | 18 | 5-6 |

### 確かめ
- `compare_native_ir -A`（4-4 のコミットの exe）: 290 モジュールの生成 IR が同じ（判定の書き換えで対象の関数は変わらない）。
- `gates_every_time` OK。`cargo test --lib`: 1,748 件中 1,747 件（DxLib の 1 件）。新しい単体テスト `every_function_gets_an_outcome`。
  `stale_doc_refs` OK。clippy の新しい警告なし。
- `standalone_gate.ps1 -Goal 2`: 623 / 624（`recursion_limit`・D-6）、Python 142 / 142。

## 5-2 最上位の変数の置き場をモジュールの機械語の側に持つ（2026-12-23）

### 決めたこと（計画書の D-9・利用者 2026-12-23）
- 並び（どの変数が何番目か）は DLL が決め、名前の表 `ar_globals`（`{ i64 数, [数 x { ptr, i64 }] }`）を外へ出す。メモリはインタープリターごと・
  モジュールごとに 1 つ確保する（`interpreter/global_block.rs`・1 つ 24 バイトのセル `{ 状態, タグ, 中身 }`）。DLL の静的な領域にしない理由:
  タスクはスレッドごとに自分の大域を持つ・同じ DLL を複数のインタープリターが読む・メモリから読む DLL（D-8）は TLS を持てない。
- 並びに入るのは最上位の `let` / `mut` / `const` と組の宣言。関数・クラス・import した名前・`static mut` は入れない（5-3 以降）。

### 作り方
- インタープリターの側: `Scope` が置き場を持ち、並びにある名前の束縛は `Var::Global(GlobalRef)`（セルを指す）。最上位の文・`m.X`・VM に残る関数は
  これまでの入口のまま同じセルを読み書きする。クロージャと共有するセルは移さない。タスクは同じ並びの自分の置き場を作る（`TaskEnv::layouts`）。
- 生成コードの側（`llvm_codegen/module_globals.rs`）: 置き場の先頭を関数で 1 回だけ受け取り、数はタグを確かめて直接読み書きする。`str` の
  書き足し・連結・リテラルはセルの中身へその場で書く。list・インスタンスなどの代入は `store_global`（共有していれば写す・VM の `CopyForAssign` と
  同じ `reassign_copy`）、`freeze` は `freeze_global`。束縛がまだ無いとき・タグが違うときは名前で引く経路（`NameError` などはそこで決まる）。
- コールバックを 3 個、表の末尾に足した（`CALLBACK_TABLE_LEN` 117 → 120）。`OBJECT_LAYOUT` は 12 のまま。5-2 より前の `.arc` は `ar_globals` を
  持たないので、今までどおり名前で読む。5-2 の `.arc` は前の `arrow.exe` では読めない（表が長い）。
- `freeze` が実行時に失敗したときのエラー（`cannot freeze immutable variable 'x'` など）は、文の前に `ファイル:行:列:` を付けた文面をやめ、
  ほかのエラーと同じトレースバックにした。`Op::FreezeVar` の使わなくなった位置の番号を外した。

### 途中で見つけた誤り
- 後で宣言する最上位の変数と同じ名前のローカルを、最上位の変数と取り違えた（`gate/lang/classes/slot_fields.ar` の `conditions` の `s`）。ローカルか
  どうかを `GenCtx::locals` に無いことで決めていたが、ポインタで持つ `str` などは `locals` に入らない。関数が自分で宣言する名前を先に集めて
  決めるようにした（`own_names`）。⚠ `gates_every_time` では見つからず、`standalone_gate`（入口も機械語にする）だけが見つけた。テストは
  `gate/ffi/module_variables.ar` に足した。
- 関数の中のブロックで宣言した変数と、後の最上位の変数が同じ名前のとき、ブロックの後の代入の行き先が違う（VM もコンパイル済みも・5-2 の前から）。
  open_bugs.md #124 に起票した。

### 結果
- `native_coverage.ps1`: 6,639 個中 6,127 個が機械語・512 個が VM（5-1 は 6,603 / 6,058 / 545）。大域への代入が理由の 34 個は 0 個。
- 速さ（1 回あたり ns・コンパイル済み・5-1 の exe → 今。各 3 回の中央の値）:

| 操作 | 5-1 | 5-2 |
|---|---|---|
| `int` の読み | 9.9 | 0.74 |
| `float` の読み | 9.9 | 0.75 |
| `list` の要素の読み | 37.4 | 27.4 |
| `int` の代入 | 16.6 | 0.80 |
| `int` の `+= 1` | 21.7 | 1.06 |
| `float` の `+= 0.5` | 34.5 | 3.18 |
| `str` の `+= "x"` | 31.1 | 2.07 |

  `speed_modes.ps1 -B`（最上位の変数を使わないベンチ）は VM・コンパイル済みとも測定のぶれの範囲。

### 確かめ
- 新しいテスト `gate/ffi/module_variables.ar`（コンパイルした関数・`m.X`・最上位の文・VM に残る関数から同じ変数を読み書きする・束縛の前・`freeze`・
  タスク）。`gates_every_time` OK（1,192 件）。`obj_census`: 808 件とも OK（`-OwnedTest` も）。`check_native_ir_abi` ok。REPL・デバッガの golden は同じ。
- 5-1 の exe との比較: 表の長さが違い互いの `.arc` を読めないので、それぞれの worktree で作った `.arc` を使い、1,415 件の exit・stdout・stderr が
  全部同じ。`compare_bytecode -A` は `.arc` を読まない 1,174 件が同じ。
- `cargo test --lib`: 1,753 件中 1,752 件（DxLib の 1 件）。`standalone_gate.ps1 -Goal 2`: 624 / 625（`recursion_limit`・D-6）、Python 142 / 142。
- ⚠ `handle_census.ps1 -A` は、基準の exe とコールバックの表の長さが違うと、基準の側の番号を読み違える（種類ごとの差は当てにならない）。

## 5-3 定義と import を機械語の初期化関数が進める（2026-12-23・D-10）

### 形
- `.arc` の DLL が初期化関数 `ar_module_body(ptr run) -> i32` を公開する。最上位の文を書いた順に進め、文ごとにコールバック `module_stmt` を呼ぶ。
- 定義が評価する式（クラスの `const` / `static mut` の値・enum の値・関数とクラスの装飾子。一覧は `src/definition_exprs.rs`）は、式ごとに引数の無い
  内部の関数 `$def{番号}` になり、その入口の並び `@_ar_defs` を文と一緒に渡す。機械語にならない式の入口は空で、VM が評価する。
- クラスや関数の値の組み立て・import・定義でない文は、コールバックの先のインタープリターが行う（文は 5-4）。フィールドの名前や型は構文木から
  読んだまま。`.arc` に持たせるのは 6-4。
- 走らせる側（`exec/native_body.rs`）は、文の番号・名前・式の数が読んだ本体と合うことを確かめ、違えば `NativeError` で止まる。定義が使わなかった
  入口が残っても止まる（一覧と定義の処理のずれを黙って通さない）。
- 関数の無いモジュールも、定義か import があれば DLL を持つ。どちらも無いモジュールは 5-4 までソースだけの `.arc`。
- コールバックを 1 個、表の末尾に足した（`CALLBACK_TABLE_LEN` 120 → 121）。`OBJECT_LAYOUT` は 12 のまま。5-3 より前の `.arc` は今までどおり動く。

### 変わった表示
- クラスの `const` の値や enum の値の計算でエラーが起きたとき、トレースバックに `<module>` の枠（ファイル・行・列）が付く。前は位置が出なかった。VM と
  コンパイル済みで同じ（15 通りのうち 14 通りが、import した場合も入口にした場合も一致。残りの 1 通りは内包表記の中のエラーで、open_bugs.md #126）。

### 途中で見つけた誤り
- 5-2 で VS Code 拡張のフロントエンド（`crates/arrow-frontend`）がビルドできなくなっていた。`src/interpreter.rs` に足した `mod global_block;` に
  `#[path]` が無かったため。直し、`test_build_gate.ps1`（「毎回」のゲート）がフロントエンドの `cargo check` も見るようにした。
- 文の名前に import したモジュールの名前を入れると、同じ `.arc` でも入口のフォルダによって名前が違い、読み込めなかった。名前から外した。
- `const` に `mut` の変数の中身を入れると写さずに共有する（5-3 の前から・VM も同じ）: open_bugs.md #125。内包表記の中のエラーが VM で位置を持たない:
  open_bugs.md #126。

### 確かめ
- 新しいテスト: `gate/ffi/module_init.ar`（値・評価の順・テンプレート・別のモジュールのクラス・関数の無いモジュール・タスク）、
  `module_init_call_error.ar` と `module_init_op_error.ar`（エラーの枠）。Rust の単体テスト 3 件。
- `native_coverage.ps1`: 定義の中の式は 137 個中 136 個が機械語（残りは `new_type` の値を基の型の list に入れる形）。関数は 6,658 個中 6,143 個。
- `gates_every_time` OK（1,195 件）。`obj_census` 809 件 OK（`-OwnedTest` も）。`check_native_ir_abi` ok。REPL・デバッガの golden は同じ。
- 5-2 の exe との比較（それぞれの worktree で作った `.arc`）: 1,417 件の exit・stdout・stderr が全部同じ。
- `cargo test --lib`: 1,756 件中 1,755 件（DxLib の 1 件）。`standalone_gate.ps1 -Goal 2`: 625 / 626（`recursion_limit`・D-6）、Python 142 / 142。
- `compare_wasm_frontend.ps1`（作り直した wasm）: 1,470 件の診断が全部同じ。
- 起動の時間（300 個のクラスを持つコンパイル済みのモジュールの import・プロセス全体・25 回を交互に）: 中央の値で 5-2 が 36.9 / 41.0 ms、今が 37.0 / 39.1 ms（2 回測った・ぶれの範囲）。`.arc` は 788 KB → 1,002 KB

## 5-4 最上位の文を機械語にする（2026-12-23・D-11）

### 形
- 5-3 の初期化関数が文ごとに渡す入口を、定義でない文にも広げた。部分の一覧は `src/toplevel_code.rs`（5-3 の `definition_exprs.rs` を改名）:
  定義文は 5-3 のまま、変数の宣言（`let` / `mut` / `const` / 組の分解）は右辺、ほかの文は文の全体。部分ごとに引数の無い内部の関数 `$top{番号}` になる。
- 宣言の束縛（写す・写さないの決まり・再宣言の確かめ）は `Interpreter::declare_toplevel` が、VM の `DeclareGlobal` / `LetTuple` と同じ実装で行う。
- 文の中のブロックで宣言した名前はその関数のローカルで、モジュールの変数は 5-2 の置き場を読み書きする。
- 機械語にならない文は入口が空で、VM が走らせる。デバッガで進めているときも VM が走らせる（文と行ごとに止まれるように）。
- 文が 1 つでもあれば `.arc` は DLL を持つ。5-3 の exe が作った `.arc` は文の部分の数が違うので、`compile the module again` のエラーで止まる
  （リリースには入っていない）。
- `--compile` は VM に残る文と理由を出し、`native_coverage.ps1` は最上位の文を関数と別の行に数える。

### 途中で見つけた誤り（直した）
- コンパイル済みコードは、Python から来た値の照合を 2 か所で省いていた（5-4 の前から関数の中にあり、5-4 で最上位の文にも広がるところだった）:
  `py_list` / `py_dict` の要素（`pl[i]`・`for`・内包表記）と、関数の値として呼んだ外部言語の関数の戻り値（`from m import[py] f` の `f()`）。
  Python が注釈と違う値を返すと、VM は `FfiTypeError`、コンパイル済みは文字列が `int` の値として流れた。要素は今ある `check_py_attr` で照合し、
  関数の値はコールバック `call_fn_checked` を表の末尾に足した（`CALLBACK_TABLE_LEN` 121 → 122・`OBJECT_LAYOUT` は 12 のまま）。
- 最後の `standalone_gate` で 3 件が落ち、2 つの誤りを直した。
  - コンパイル済みコードが Python のオブジェクトを渡す間、CPython の参照カウントが 1 以上多かった（`py_int_refcount.ar`・`py_int_attr_assign.ar`。関数の中では
    前からあり、numpy の `a.resize(3)` がエラーになった）。値を読んだアリーナのスロットが参照を持ち続けるため。Python のオブジェクトの呼び出し・属性・添字の
    結果と、大域変数の読み出しに、今ある「作りたて」のフラグ（`fresh_regs`）を付け、レシーバのフラグ（`CB_SET_FRESH` の bit 0）を足して、コールバックが
    スロットから取り出す。`import[py]` の無いモジュールの生成コードは変わらない。
  - 組み込みと同じ名前のクラス（`class abs`）を定義する前に最上位で `abs(-5)` を呼ぶと `NameError` になった。クラスの生成の低速の経路
    （`construct_by_name`）が、大域に無い名前を組み込みから引くようにした。
- open_bugs.md に起票: #129（VM の参照カウントが 2 つの形で CPython より 1 多い）、#130（調べただけで捨てた Python の値の参照が残る）、#127（Python が呼び戻した関数の例外の枠が、コンパイル済みの関数を通ると欠ける）、#128（`py_dict[str, float]` の `items()` で int の値が
  エラーになる）。どれも 5-4 の前からある。

### VM とコンパイル済みの表示の違い
- 最上位の文のエラー 32 通りを、import と入口（`--standalone`）の両方で比べ、30 通りが同じ。残りは VM の側が位置を持たない形（open_bugs.md #11・#126）で、
  コンパイル済みは位置を出す。
- `gate/` の実行時エラーのテスト 72 件（C / C++・C#・JS・Rust を除く）を入口の `.arc` にすると、41 件が同じ、27 件は列だけが違う（VM は文の先頭、
  コンパイル済みは呼び出しの位置。関数の中では前からこの違いがある）。違う 4 件は `recursion_limit`（D-6）・#121・#127 と、エラーの文の中のパスの書き方。

### 確かめ
- `native_coverage.ps1`: 最上位の文は 14,451 個中 13,548 個、関数は 6,678 個中 6,161 個が機械語。
- 新しいテスト: `gate/ffi/module_toplevel.ar`（宣言の写し方・代入・制御構文・例外・VM に残る文・文だけのモジュール）、`module_toplevel_loop_error.ar` と
  `module_toplevel_unpack_error.ar`（エラーの枠）、`native_py_declared_reads.ar` に要素と関数の値の照合、`native_py_refcounts.ar`（参照カウントを CPython の数と照らす）。Rust の単体テスト 3 件。
- `gates_every_time` OK（1,199 件）。`cargo test --lib` 1,758 / 1,759（落ちるのは前からの DxLib のヘッダの 1 件）、実行時の 3 クレートのテスト全部、
  `obj_census` と `-OwnedTest` OK（811 件）、5-3 の exe との出力の比較 1,425 件で差 0、`check_native_ir_abi` 食い違い 0、REPL・デバッガの golden 同一、
  `compare_wasm_frontend` 1,480 件一致。
- `standalone_gate.ps1 -Goal 2`: 626 / 627（`recursion_limit`・D-6）、Python 143 / 143。
- 最上位のループの時間: コンパイル済みの 5-4 は 53 ms、5-3 は 432 ms、VM は 438 ms、CPython は 504 ms（9 回の中央値）。
- 参照カウントの直しで手を入れたコールバックの単価は 5-3 と誤差の範囲で同じ（`d[k] = "v"` 53 ns、`xs[i] = 1` 37 ns など）。はじめは代入が 20〜30 % 遅かった。
  フラグを読むために状態を `borrow_mut` で借りていたためで、`fresh_mask` を `Cell` にして共有の借用に戻した。

## 5-5 入れ子の関数の値・`mut` の捕捉・`static mut`・`for mut`（2026-12-23・D-12）

### 形
- 関数ごと・最上位の文ごとに、中で定義した関数を調べ（`llvm_codegen/lift.rs`）、要るものだけを作る。
  - 本体は、捕まえた値を仮引数に足した内部の関数 `{外}${名前}` になる。直接の呼び出し（`f(..)`）はそれを直接呼ぶ。
  - 値として使う関数（変数に入れる・渡す・返す・既定値を持つ・同名で 2 つ書く・隣の関数を値として使う）は、定義の文でコールバック `make_fn` が VM と同じ
    関数の値を作り、機械語の入口を持たせる（`FnValue::closure`）。VM・組み込み関数・ほかのコンパイル済みコードのどこから呼んでも機械語が動く。
  - 中で定義した `gen` と、機械語にならない本体は、その関数だけが VM で動く。外の関数は機械語のまま。
- 捕まえた `mut` の変数と `static mut` は、VM と同じ置き場（`Rc<RefCell<Value>>`）を共有する。生成コードは中の値へのポインタを持ち、数・真偽値の読み書きと
  文字列の書き足しは直接行う。`static mut` は関数を呼ぶたびに 1 回、置き場をコールバックで引く。
- `for mut x in xs` は、隠した変数で回る `for` と `mut x = 要素` に書き直してから生成する（`for_mut.rs`）。
- 変わらない値だけを捕まえて直接呼ぶだけの入れ子の関数（前から機械語）の生成コードは変わらない。
- コールバックを 7 個（インタープリターの表・122 → 129）と 1 個（実行時の表・39 → 40）、末尾に足した。`OBJECT_LAYOUT` は 12 のまま。5-4 の `.arc` は
  新しい exe でも同じ結果で動く（168 件で確かめた）。`Value` の種類の番号のうち、生成コードが読む 4 つを `arc_format::CELL_*` に固定した。
- 計画の「lambda」は Arrow に無い文法（`ParseError`）なので、作業は無かった。

### VM に残る形
- `gen` の中の `static mut`、`finally` の中の定義、テンプレート・`static`・装飾子の付いた入れ子の定義、外の関数の可変長引数を読む入れ子の関数、
  `for` の変数と `mut` を兼ねる名前を捕まえる形、モジュールの変数と同じ名前の `mut` を捕まえる形。どれも外の関数ごと VM。

### 途中で見つけた誤り
- 可変長の仮引数を持つ関数（`fn f(let a: int, let ...: int)`）を、本体で `local::args` を読まずにコンパイルすると、可変長引数を渡した呼び出しが
  `TypeError: a native int argument must be a number, not 'list'` になった（5-5 の前から）。注釈の要素の型で値を受けていたため。可変長の仮引数を持つ関数は
  VM で動かすようにした（5-6 で扱う）。
- 入れ子の関数の本体で `Self` を使うと、VM が `VmForceError` で止まる（5-5 の前から）: open_bugs.md #131。

### 確かめ
- `native_coverage.ps1`: 関数は 6,706 個中 6,348 個（5-4 は 6,678 個中 6,161 個）、機械語の関数の中で定義した関数は 246 個中 223 個（残りは `gen` の 19 個など）、
  最上位の文は 14,498 個中 13,610 個が機械語。残る関数の理由の多い順: オーバーロード 158・`mustbe` 37・名前付き引数 26・trait の本体 25。
- 生成 IR を 5-4 と比べた: 303 モジュール中 288 が同じ。違う 15 は、どれも新しく機械語になった関数を含む。
- 新しいテスト: `gate/ffi/native_closure.ar`（変数の共有・型ごとの読み書き・ループの反復ごとの変数・関数の値・既定値・再帰・例外・`static mut`・`for mut`・
  タスク）。Rust の単体テスト 2 件。
- `gates_every_time` OK（1,200 件）。`obj_census` と `-OwnedTest` OK（812 件）。5-4 の exe との出力の比較 1,435 件で差 0。`check_native_ir_abi` 食い違い 0、
  REPL・デバッガの golden 同一、`compare_wasm_frontend` 1,482 件一致。`cargo test --lib` 1,760 / 1,761（落ちるのは前からの DxLib のヘッダの 1 件）、
  実行時の 3 クレートのテスト全部。
- `standalone_gate.ps1 -Goal 2`: 627 / 628（`recursion_limit`・D-6）、Python 143 / 143。
- トレースバックで、別名で呼んだ関数の枠の名前が、VM は呼んだ名前、コンパイル済みは関数の名前になる（open_bugs.md #12・CPython はコンパイル済みと同じ）。

### 速さ（目標ではない・3 回の中央値・1 回あたり ns）

| 操作 | VM | コンパイル済み |
|---|---:|---:|
| `mut` を捕まえた関数の直接の呼び出し | 133.6 | 7.6 |
| `static mut` を持つ関数の呼び出し | 326 | 88 |
| `for mut` の 1 反復 | 33.9 | 3.5 |
| 関数の値の呼び出し（`fn apply(f)` の `f(i)`） | 84.6 | 150 |

- 関数の値の呼び出しは VM より遅い。5-4 でも、外の関数だけが機械語だったので 2.9 倍遅く、今は 1.8 倍。引数をハンドルに積み、コールバックを通って呼ぶため。
  ハンドルを無くす 6-1 で扱う。

## 5-6 多重定義・装飾子・trait の本体と、専用の経路の無い形（2026-12-23・D-13）

### 形
- **専用の経路の無い式と文**（キャスト・`mustbe`・`Undefined`・複素数・展開・そろえられない名前付き引数・`Self`・絞り込んだ `Result`・`new_type` の値の部分・
  `uint` から `int`・イベントの登録・import したテンプレートの具体化など）は、生成コードに渡す写しの上で内部の呼び出し `$番号(部分の式..)` に書き直す
  （`llvm_codegen/forms.rs`・書き直しの共通の歩き方は `rewrite.rs`）。生成するのは 1 つの形だけで、コールバック `value_form` / `call_form` が VM の命令と同じ
  関数を呼ぶ（`callbacks/forms.rs`）。形を足しても、コールバックの表は変わらない。
- **名前では 1 つに決まらない定義**（多重定義・装飾子つき・可変長・`__cast__[T]`）は、記号を `名前$d番号` にして 1 つずつ機械語にし、関数の値に入口を持たせる
  （5-5 の `FnValue::closure`）。どれを呼ぶかは今までどおり VM の振り分けが決める。trait の本体は、それを受け継ぐクラスごとに機械語にする。
- **同じ名前の別の変数**（入れ子の関数・捕まえた変数・`static mut`・関数の中の `enum` の名前が、同じ関数の別のブロックやモジュールの名前と重なる形）は、
  写しの上で別の名前に変えてから生成する（`distinct_names.rs`）。表示には元の名前を使う。5-5 で VM に残った形がこれで無くなった。
- 関数の中の `enum` は、クラスを作る形を変数に入れる文にする。VM も、値の式を関数の本体の式として命令にするように変えた（known_bugs.md #133）。
- C の関数の書き込みポインタの引数は、呼び出しが結果と書いた値の組を返し、変数への代入を後に置く（同 #134）。
- コールバックを 2 個、表の末尾に足した（129 → 131）。`OBJECT_LAYOUT` は 12 のまま。

### VM に残る形
- `async`・`gen` の中の `static mut`・入れ子の `gen`（5-7）と、デバッガの文（`break_point`・`dbg::`）。
- 入れ子の関数が `Self` を使うメソッド（VM でも動かない・open_bugs.md #131）、テンプレート・`static`・装飾子の付いた入れ子の定義、`finally` の中の定義、
  最上位のブロックの中の `enum`。`gate/` に、この理由で残る関数は無い。

### 変えたこと
- 警告 `IntersectionSkippedCompile`（交差型を含む関数はコンパイルできない）と、作る場所の無かった `ProtocolSkippedCompile` を無くした。交差型の関数も機械語になる。

### 途中で見つけた誤り
- 直した（known_bugs.md）: 英数字でない名前の変数があるとモジュール全体が VM で動く（#132）、関数の中の `enum` の値の式が関数の変数を読めない（#133）、
  C の関数が書いた値がコンパイル済みコードで捨てられる（#134）。前からあった open_bugs.md #3（明示の `__init__` がコンパイルされない）も直った。
- 残した（open_bugs.md）: 別のモジュールから受け取った C の関数の書き戻し（#135）、同じ名前の `enum` を 2 つ書くと型検査がエラーにする（#136）、
  import したモジュールの多重定義が最後の定義しか見えない（#137）、`mustbe int` が `uint` の値をそのまま通す（#138・要判断）。

### 確かめ
- `native_coverage.ps1`: 関数は 6,753 個中 6,741 個（5-5 は 6,706 個中 6,348 個）、機械語の関数の中で定義した関数は 294 個中 273 個、定義の中の式は 138 個の全部、
  最上位の文は 14,541 個中 14,400 個が機械語。残る関数 12 個は、デバッガの文 8・`async` 3・`gen` の中の `static mut` 1。
- `gate/lang`・`gate/modules`・`gate/async` の 430 件と `gate/ffi` の 579 件を、全部機械語にした exe と `arrow x.ar` で比べた: 違うのは `recursion_limit`（D-6）だけ。
  単独の exe にできない `gate/ffi` の 44 件は `.arc` を `arrow.exe` で走らせて比べ、全部同じ（うち `js_proc_async_test` は、比べた写しに Node.js のモジュールが無く、両方とも exit 1）。
- 新しいテスト: `gate/ffi/native_forms.ar`・`gate/ffi/native_c_out_param.ar`・`gate/lang/typing/enum_in_function.ar` の 10。Rust の単体テスト 5 件。
- `gates_every_time` OK（1,202 件）。`obj_census` と `-OwnedTest` OK（814 件）。5-5 の exe との出力の比較 1,482 件で差 0（名前を変えたテスト 1 件を除く）、
  `gate/lang` と `gate/modules` の 684 件でバイトコードも同じ。`check_native_ir_abi` 食い違い 0、REPL・デバッガの golden 同一、`compare_wasm_frontend` 1,486 件一致。
  `cargo test --lib` 1,764 / 1,765（落ちるのは前からの DxLib のヘッダの 1 件）、実行時の 3 クレートのテスト全部。`check_examples` 846 / 847（落ちるのは、`libm` の
  クレートがこの環境に無い 1 件。5-5 の exe でも同じ）。
- 生成 IR を 5-5 と比べた: レジスタの名前を除いて、305 モジュール中 243 が同じ。違う 62 は、新しく機械語になった関数を含むか、その分だけ定数の番号がずれたもの。
- `standalone_gate.ps1 -Goal 2`: 628 / 629（`recursion_limit`・D-6）、Python 143 / 143。

### 速さ（目標ではない・5 回の中央値・1 回あたり ns）

| 操作 | VM | 5-5 | 5-6 |
|---|---:|---:|---:|
| 多重定義の関数の呼び出し | 449 | 570 | 587 |
| `(x mustbe C).add(i, 2)` | 232 | 453 | 169 |
| 名前付き引数で関数の値を呼ぶ | 130 | 384 | 606 |
| `xs[0] mustbe int` | 77 | 73 | 215 |
| `mustbe int` で受けた数を使うループの 1 反復 | 23 | 26 | 180 |

- 専用の経路の無い形は、値をハンドルに積んでコールバックを通るので、VM の命令より遅いことがある。いちばん大きいのは最後の行で、`mustbe int` の結果を数のまま持てないため
  （`uint` もそのまま通るので `int` と言えない・open_bugs.md #138）。`mustbe float` と `uint` から `int` の結果は数のまま持つ。残りはハンドルを無くす 6-1 で扱う。
- 2026-12-23 追記: `mustbe int` は `uint` を、`mustbe float` は `int` と `uint` を変換して受けるようにした（利用者の決定・known_bugs.md #138）。結果を数のまま持てるので、最後の行の 180 ns は 3.7 ns になった。

## 5-7 値を 1 つずつ作るジェネレータと `async`（2026-12-23・D-14 / D-15）

### 形
- **`gen` は LLVM のコルーチンにする**（`llvm_codegen/gens.rs`）。入口 `名前_gen(ptr 引数, i32 数, ptr 受け渡しのセル)` が枠を作って止まり、`next` が 1 回進める。
  `yield` のところで止まるので、値は 1 つずつ作られる（5-6 までは全部を先に作っていて、終わらない `gen` は VM に残していた）。
- 始めた `gen` は 1 つずつ自分のハンドルの領域と反復子の表を持つ（`native_api/gen_frames.rs`）。止まっている間に呼び出し側が領域を巻き戻しても、値は残る。
- **`async` の本体は `外の関数$async.番号` という関数に持ち上げる**（`llvm_codegen/tasks.rs`）。本体が使う外の名前を仮引数にし、文は、入口と仮引数の名前の行・
  値をコールバック `async_submit` に渡す。値の写しと共有の印・スレッドの用意は VM と同じ関数が行う（`callbacks/tasks.rs`・`async_mgr.rs`）。
- コールバックを 1 個、表の末尾に足した（131 → 132）。`OBJECT_LAYOUT` は 12 のまま: 5-6 の `.arc` は `gen` の新しい入口を持たないので、その `gen` は VM で動く
  （171 件で確かめた）。
- `mut` の値を複数のタスクが同時に書き換えるプログラム（利用者の側の誤り）では、値を扱う関数がパニックすることがある。コールバックを `extern "C-unwind"` にして、
  機械語の枠を通り抜けてそのタスクのエラーにする。`extern "C"` のままだと、プロセスごと止まった。

### VM に残る形
- デバッガの文（`break_point`・`dbg::`）を持つ関数と最上位の文だけ。

### 変えたこと
- `--compile` の表示に、機械語にした `gen` の数と名前も出る。

### 途中で見つけた誤り
- 直した（known_bugs.md）: VM のタスクの本体から見える名前の 6 つの誤り（#141）、VM で `block->Self:` が使えない（#142）。どれも機械語のタスクと比べて見つけた。
- 残した（open_bugs.md）: エントリと import 先が同じ C++ のライブラリを import すると、import 先の最上位の文で構造体のクラスが見つからない（#143）。
- コミットの前に直した 5-7 の誤り: タスクの本体で宣言した `mut` の変数へ C の関数が書いた値が捨てられた（`forms.rs` が本体を名前の範囲として数えていなかった）。
  単独の exe にできないテストを `.arc` で走らせて見つけた。テストは `native_c_out_param.ar` に足した。

### 確かめ
- `native_coverage.ps1`: 関数は 6,803 個中 6,795 個（5-6 は 6,753 個中 6,741 個）、機械語の関数の中で定義した関数 307 個・定義の中の式 139 個は全部、最上位の文は
  14,657 個中 14,655 個が機械語。残る関数 8 個と文 2 個は、どれもデバッガの文。
- `standalone_gate.ps1 -Goal 2`: 631 / 632（`recursion_limit`・D-6）、Python 143 / 143。単独の exe にできない `gate/ffi` の 44 件は `.arc` を `arrow.exe` で走らせ、
  VM と全部同じ。
- 新しいテスト: `gate/ffi/native_generators.ar`・`gate/ffi/native_async.ar`・`gate/async/async_captured_names.ar`。Rust の単体テスト 2 件。
- `gates_every_time` OK（1,205 件）。`obj_census` と `-OwnedTest` OK（817 件）。5-6 の後（`mustbe` の変更の後）の exe との出力の比較 1,486 件で差 0、`gate/lang` と
  `gate/modules` の 686 件でバイトコードも同じ。`check_native_ir_abi` 食い違い 0、REPL・デバッガの golden 同一、`compare_wasm_frontend` 1,491 件一致。
  `cargo test --lib` 1,767 / 1,768（DxLib のヘッダの 1 件）、実行時の 3 クレートのテスト全部。`check_examples` 846 / 847（`libm` のクレートが無い 1 件）。
- 生成 IR を前の exe と比べた: 307 モジュール中 289 が同じ。違う 18 は、`gen` か `async` を含むか、新しいテストを足したもの。
- 同じインスタンスを複数のタスクが同時に書き換える試験を 8 回走らせ、どれも exit 0（プロセスは止まらない）。

### 速さ（目標ではない・5 回の中央値・ms）

| 操作 | VM | 5-6 | 5-7 |
|---|---:|---:|---:|
| `for v in g(n)`・`int` を 210 万個 | 239 | 233 | 188 |
| 同・文字列を 30 万個 | 69 | 60 | 43 |
| 3 個だけ作る `gen` を 10 万回始める | 87 | 86 | 83 |
| `async` のタスク 8 個・1 個が 100 万回のループ（4 スレッド） | 198 | 199 | 8.1 |
| `async` の空に近いタスク 200 個（4 スレッド） | 135 | 146 | 126 |

- 下の 2 行は `wait_for_finish(1)` で測った。引数なしの `wait_for_finish()` は 100 ms ごとに終わりを見るので（言語の仕様）、短いタスクではその待ちがほとんどになる
  （200 個で約 5 秒・VM でも同じ）。

## 5-8 公開名にモジュール名を付け、モジュールの間の関数を直接呼ぶ（2026-12-23）

### 変えたこと
- **公開名**: DLL が出す記号は全部 `ar$<モジュール>$` で始まる（`llvm_codegen/public_names.rs`）。`--standalone` ではプログラムの中で一意な名前（`pkg.util`）、
  `arrow --compile` ではファイル名を使う。6-7 で 1 つの exe にリンクしても `ar_init`・`f_tl` がぶつからない。
- **呼び出し**: import した Arrow のモジュールの、最上位の普通の `fn` の呼び出しは、コンパイルのときに相手を決める（`llvm_codegen/extern_fns.rs`）。
  - 仮引数も戻り値も数の関数: 相手の機械語の入口をポインタで直接呼ぶ。ポインタは初めの 1 回だけ引いて、DLL の中の行に覚える。
  - ほかの関数と、VM で動く相手: 相手の値をインタープリターが覚えておくコールバック 1 つ（`call_extern`）。名前では引かない。
- 引数の並びとリテラルの既定値は呼ぶ側に写す。使った関数の宣言を DLL の表 `ar_externs` に書き、読み込むときに今の import 先と照らす。違えば警告を出して VM で走る
  （単独のプログラムではエラー）。相手の本体だけの変更は、そのまま使える。
- コールバックを 2 つ足し（132 → 134）、`OBJECT_LAYOUT` を 13 にした。前の arrow の `.arc` は作り直しが要る。

### 今までの経路のままのもの
多重定義・装飾子・可変長・テンプレートの関数、`gen`、import したクラスの作成とメソッド、リテラルでない既定値を省いた呼び出し。

### 途中で見つけた誤り
- 直した（known_bugs.md #144）: 取り込んだクラスの `__cast__` を、機械語の関数が呼び忘れた。
- `compile_arcs.ps1`: 版を上げた直後は、import 先の古い `.arc` を読めずに失敗するモジュールがあった。ほかが済んでから 1 度だけ作り直す。

### 確かめ
- `gates_every_time` OK（1,207 件）。`standalone_gate.ps1 -Goal 2`: 632 / 633（`recursion_limit`・D-6）、Python 143 / 143。単独の exe にできない 44 件は VM と全部同じ。
- `native_coverage.ps1`: 関数 6,841 / 6,849・最上位の文 14,667 / 14,669（残りはデバッガの文）。
- 5-7 の exe との出力の比較 1,491 件: 違うのは、版の番号（12 と 13）を文面に出すエラー 1 件だけ。バイトコードは 686 件で同じ。
- `obj_census` と `-OwnedTest` OK（818 件）。`check_native_ir_abi` 食い違い 0、`handle_census` の分類漏れ 0、REPL・デバッガの golden 同一、
  `compare_wasm_frontend` 1,498 件一致。`check_examples` 846 / 847（`libm` のクレートが無い 1 件）。
- `cargo test --lib` 1,772 / 1,773（DxLib のヘッダの 1 件）、実行時の 3 クレートのテスト全部。
- 新しいテスト: `gate/ffi/native_extern_calls.ar`・`native_extern_calls_error.ar`（トレースバックの枠）、宣言が変わった import 先の Rust のテスト。

### 速さ（目標ではない・100 万回のループ・3 回の中央値・ns / 回）

| 呼び出し | VM | 5-7 | 5-8 |
|---|---:|---:|---:|
| `l.add(t, i)`（int 2 つ） | 141 | 379 | 1.8 |
| `from lib1 import add` の `add(t, i)` | 89 | 135 | 1.7 |
| `l.norm(p)`（インスタンス） | 184 | 500 | 98 |
| `l.label("a", 3)`（文字列を返す） | 252 | 513 | 208 |
| 同じモジュールの `local_add(t, i)` | 60 | 0.5 | 0.5 |

## 6-1 の調べ: 単独で動くプログラムは、どこで VM を使うか（2026-12-23）

U-4 が (A)（大きな処理は付属 DLL に Rust のまま置く）に決まったので、目標 3（VM を含めない）に何が要るかを測り直した。

### 測り方
- 5-8 のソースの VM の入口（`vm/run.rs` の `run` と `resume_frame`。命令を実行するループへはこの 2 つからしか入らない）に、呼んだ所を標準エラーへ出す行を足した
  exe を作った（コミットしていない）。
- `standalone_gate` の対象 776 件（外部言語なし 633・Python 143）を `--standalone` でビルドし、その `modules/` の入口をこの exe で走らせた。

### 結果
775 件が exit 0（残る 1 件は `recursion_limit`・D-6）。748 件は VM を 1 度も使わない。使うのは 27 件で、理由は 4 種類。

| 理由 | 件数 | 例 |
|---|---:|---|
| 別のモジュールのテンプレートを具体化したクラス・関数の本体（`Box[int]` を import する側が使う） | 8 | `template_module`・`type_test_sites` |
| `import[ar]` と書いた import（ソースを読む指定なので、`.arc` の機械語を結び付けない） | 5 | `module_selfcall`・`module_toplevel_flow` |
| Arrow で書いた組み込みのジェネレータ（`eval/py_builtins.rs` の `PY_LAZY_PRELUDE`） | 7 | `lazy_iterators`・`file_lines` |
| 起動時のメタ関数の展開 | 7 | `metafn`・`metafn_module` |

### 分かったこと
- 生成コードのコールバックがハンドルやアリーナに頼っていても、VM は走らない。ハンドルはスレッドごとの Rust の表の番号、アリーナはその表で、VM の命令とは関係がない。
  D-17 で値の処理を付属 DLL に残すなら、表も一緒に残せる。計画書の 6-1（ハンドルとアリーナに頼るコールバックを無くす）は、機械語へ翻訳する方針（D-24）が前提だった。
- 目標 3 に要るもの: ① 上の 1〜3 種類を機械語か Rust にする、② 起動時の構文解析・メタ関数の展開・型検査と、文ごとに AST を読む定義と import を無くす（6-4）、
  ③ VM・構文解析・型検査を含まない crate に分けてビルドする（6-2・6-5）。② が済まないと、③ のビルドは定義の文を走らせられない。

## 6-1 VM が走る残りの 3 種類を無くす（2026-12-24・D-18）

### 測る試験
- 診断 `AR_VM_RUNS=1`（`src/vm/run_report.rs`）: VM が走った所を `VM-RUN<TAB><expand|run><TAB><call|resume><TAB><ファイル>:<行>` で標準エラーに出す。
- `standalone_gate.ps1` は、これを付けて走らせ、VM を使ったプログラムを数える。プログラムの実行で使ったものが `-MaxVm`（既定 0）を超えたら exit 1。
  起動時のメタ関数の展開（6-2 で無くす）は別に数える。

### 変えたこと
- **別のモジュールが使うテンプレートの具体化**（8 件）: `import m` の側が書いた `m.Box[int]` は、`m` を単独でコンパイルしても分からないので VM で走っていた。
  プログラム全体を展開した構文木から具体化を集め、`m` の本体の末尾に足してコンパイルする（`meta_expand/shared_instances.rs`・`partial_compiler/standalone.rs`）。
  走らせるときも同じ関数で全部の `import m` の本体をそろえるので、機械語と本体の並びは同じになる。
  - 型引数が入口のクラス（`m.Box[Cat]`）のとき、`m` の検査に入口の型の宣言を `from __main__ import Cat` の形で見せる。`new_type` を基の型へ入れる変換などは、
    型が分からないと機械語に出せないため。
  - 具体化は、モジュールを最初に読み込んだときに全部定義する。前は、2 回目からの `import` が使う具体化を、その `import` のときに定義していた。
- **`import[ar]`**（5 件）: 単独のプログラムには `.ar` が無いので `.arc` を読む。その機械語も使うようにした。同じファイルを `import m` と `import[ar] m` で読むと別々の
  モジュールなので、機械語も 1 つずつ持つ。
- 機械語の無いモジュール（入口も）が単独のプログラムに混ざったら、VM で走らせずにエラーにする。
- **Arrow で書いた組み込みのジェネレータ**（7 件）: `map` / `filter` / `iter(f, sentinel)` / 3 つ以上の `zip` / ファイルの行を、Rust の反復子にした
  （`GeneratorState::lazy`・`functions/execution.rs`）。
- 同じ理由で、組み込みの `property` も Rust のクラスにした（`eval/py_property.rs`）。関数の値が Rust の本体を持てる（`NativeClosure::rust`）。

### 変わった動作
- `property` に引数を 5 個以上渡すと `TypeError`（前は `Any` を通すと黙って受けていた。CPython もエラー）。
- `map` などに渡した関数の中のエラーのトレースバックに、処理系の中の枠（`<py-prelude>`・`<property>`）が出ない。

### 残したもの
型引数のクラスの名前を、書いた側とテンプレートのモジュールの両方が宣言している具体化だけは、機械語にせず VM で走らせる（`gate/` には無い）。
名前がどちらを指すかを決める処理系の側に誤りがあり、型を信じて機械語にすると別のクラスの並びで読みうるため（open_bugs.md #145・6-5 の前に直す）。

### 見つけた誤り（未対応・open_bugs.md）
#145（上の名前の取り違え）・#146（入口以外のモジュールのクラスを、import したテンプレートの型引数に書けない）・#147（import した trait を継げない）。

### 確かめ
- `gates_every_time` OK（1,210 件）。`standalone_gate.ps1 -Goal 2`: 635 / 636（`recursion_limit`・D-6）、Python 143 / 143。走る間に VM を使ったもの 0 / 779 件、
  起動時の展開だけで使うもの 7 件。単独の exe にできない外部言語のテスト 44 件は、入口の `.arc` で走らせて VM と同じ結果。
- 5-8 の exe との比較（1,210 件）: 出力が違うのは `property` の引数の数を見る新しいテスト 1 件だけ。バイトコードが違うのは、Arrow で書いた組み込みの本体が
  消えた 8 件だけ。生成 IR は 314 モジュールで同じ。
- `native_coverage.ps1`: 関数 6,862 / 6,870・最上位の文 14,706 / 14,708（残りはデバッガの文）。
- `obj_census` と `-OwnedTest` OK（821 件）、`check_native_ir_abi` 食い違い 0、`handle_census` の分類漏れ 0、REPL・デバッガの golden 同一、
  `compare_wasm_frontend` は `gate/` 1,504 件と `examples/` 987 件で一致。`check_examples` 846 / 847（`libm` のクレートが無い 1 件）。
- `cargo test --lib` 1,774 / 1,775（DxLib のヘッダの 1 件）、実行時の 3 クレートのテスト 11 件全部。3 クレートのテストは、機械語の無い `.arc` を
  走らせていたので、`.ar` からコンパイルしたモジュールを使う形に直した（機械語の無いモジュールを断るテストも足した）。
- 新しいテスト: `gate/modules/template_users.ar`・`gate/modules/import_tags_same_file.ar`・`gate/lang/classes/builtin_property.ar`。

## 6-2 起動時の構文解析・型検査・メタ関数の展開を無くす（2026-12-24・D-19）

### 前の形
単独で動くプログラムも、起動するたびに `.arc` に埋め込んだソースを全部構文解析し、展開し、型検査していた。走らせるには、機械語のほかに
構文木（最上位の定義文と import を順に進める）・式ごとの型・組み込みの型の宣言が要るため。

### 変えたこと
- ビルドのとき（`--standalone` / `--standalone-exe`）に、処理を済ませたプログラムを 1 つのファイル `modules/program.image` に書く。
  付属 DLL と 1 つの exe は、ソースを処理せずにこれを読む（`src/program_image.rs`）。`standalone.json` の `format` は 3。
  - 中身: import 先の本体を含む文・式ごとの型・読むだけの関数の一覧・消したメタ関数の名前・型検査の警告・モジュールごとの `.arc` の場所・
    組み込みの型の宣言。
  - `.arc` ごとに分けなかったのは、型検査もテンプレートの具体化も、プログラム全体を見て行うため。
  - `.arc` から読むのは、機械語と、エラーに出すソースの行だけになった。import 先の `.arc` は、その import を走らせるときに初めて開く。
- 書き方は `src/image_codec.rs`（`serde` の自前の形式）: 文字列は先頭の表に 1 度だけ、構造体は並びだけで名前を書かない。読むのは同じビルドだけ
  （`standalone.json` の `runtime` で照らす）。同じプログラムからは同じバイト列ができる。ファイル名は入口からの相対で書くので、フォルダは動かせる。
- `arrow.exe` は今までどおり。`run_program` を、処理する部分（`prepare`）と走らせる部分（`run_prepared`）に分けただけ。
- 診断 `AR_VM_RUNS=1` は、解析器が走った所も `FRONT-RUN<TAB><start|run><TAB><parse|expand|check><TAB><ファイル>` で出す。`standalone_gate.ps1` は、
  起動時に走ったプログラムが `-MaxFront`（既定 0）を超えたら exit 1。

### 変わった動作（単独で動くプログラムだけ）
- メタ関数の本体の `print` は、ビルドのときに 1 度だけ出る（前は起動するたび、ビルドではモジュールごとにもう 1 度）。展開はビルドのときにしか行わないため。
  `standalone_gate.ps1` は、基準の stderr のうちビルドの stderr に出た行を除いて比べる。
- Python が無いときのエラーは、起動時の構文解析ではなく、Python を初めて使うところで出る。
- `program.image` が無い・壊れているときは、ソースから走らせずにエラーで止まる。

### 踏んだ誤り
`serde(skip)` を付けた列挙子が途中にあると、書く側と読む側で列挙子の番号がずれ、読めなくなった。展開のあとに現れない列挙子にも `skip` を付けず、
ほかと同じように書く形にした。ひととおりの文と式を書いて読み、もう一度書くと同じバイト列になることをテストで見る（`program_image::tests`）。

### 測った数（6-1 の exe と交互に 15 回・1 つの exe・起動から終了まで）

| プログラム | 6-1（中央値） | 6-2（中央値） | exe の大きさ |
|---|---|---|---|
| `examples/basics/variable.ar` | 22.0 ms | 20.2 ms | 13.34 → 13.66 MB |
| `examples/apps/one_exe.ar` | 24.1 ms | 20.9 ms | 13.44 → 13.76 MB |
| `gate/lang/metafn/metafn.ar` | 25.1 ms | 19.9 ms | 13.48 → 13.81 MB |
| `gate/modules/template_users.ar` | 28.6 ms | 25.2 ms | 13.72 → 14.06 MB |
| `gate/lang/builtins/built_in.ar` | 185.6 ms | 93.5 ms | 13.58 → 13.93 MB |

### 残したもの
- 関数の本体の構文木も書いている（機械語があるので使わない）。ソースを取り除く 6-6 で一緒に落とす。
- `parse_ar` を呼ぶプログラムは、走る間に構文解析器を使う（`gate/` では 1 件）。

### 確かめ
- `gates_every_time` OK（1,210 件）。`standalone_gate.ps1 -Goal 2`: 635 / 636（`recursion_limit`・D-6）、Python 143 / 143。起動時にソースを処理したもの
  0 / 779 件、VM を使ったもの 0 / 779 件。目標 1 の形は、メタ関数・モジュール・ファイルのテスト 34 件で合格。
- 6-1 の exe との比較: 出力 1,210 件・バイトコード 1,210 件・生成 IR 314 モジュールが同じ。生成コードが変わらないので、`obj_census`・
  `check_native_ir_abi`・`native_coverage` は走らせていない。
- `handle_census` の分類漏れ 0、REPL・デバッガの golden 同一、`compare_wasm_frontend` は `gate/` 1,504 件と `examples/` 987 件で一致。
  `check_examples` 846 / 847（`libm` のクレートが無い 1 件）。
- `cargo test --lib` 1,777 / 1,778（DxLib のヘッダの 1 件）、実行時の 3 クレートのテスト 11 件全部。

## 6-3 値の型・組み込み関数・例外を、VM を含まない crate に分ける（2026-12-24・D-20）

### 変えたこと
- ルートの `Cargo.toml` に feature `vm`（既定で有効）を足した。外すと、バイトコードの VM（`src/vm/` の `chunk`・`op`・`run`・`peephole`・`disasm`
  と `compiler` の大部分）・`arrow.exe` の入口（`src/cli.rs`）・REPL・デバッガの窓が入らない。
- `crates/arrow-core` は、同じ `src/` をその feature なしで作る別のパッケージ。`arrow` の feature を切り替える形にしなかったのは、cargo が 1 回の
  ビルドの中で同じパッケージの feature を合わせるため（`arrow.exe` と一緒に作ると VM が戻る）。
- 残りのコードが名前を書いている VM の型と関数は、`src/vm/absent.rs` が代わりを出す。`Chunk`（バイトコード）は値を作れない型なので、VM を
  走らせるコードは、消し忘れがあってもビルドの時点で届かなくなる。機械語の無い関数を走らせようとすると `NativeLoadError` で止まる（`vm::not_runnable`）。
- VM に頼らないのに VM のファイルにあったものを出した: 呼び出しのマスク（`call_mask.rs`）・型の印（`type_tag.rs`）・深さの検査（`depth.rs`）。
- `lib.rs` から、`arrow.exe` だけが使う部分（コマンドラインの読み取り・ソースの処理・`--compile` など）を `src/cli.rs` へ移した。
- ビルドの識別子（`build.rs`）は feature `vm` を混ぜない。`arrow` は、どちらの lib から作った exe も受け付ける。版は `ARROW_VERSION` としてルートから取る。
- `test_build_gate.ps1` が `cargo check -p arrow-core` を見る。

### 試作の exe で測った結果
`arrow_standalone_core.exe`（`--features arrow-standalone/core`）は、`arrow_standalone.exe` と同じことを `arrow-core` で行う。配らない。
`scripts/standalone_core.ps1` が、VM が入っていないことを見てから `standalone_gate.ps1 -Goal 2` を走らせる。

| exe | 大きさ | 外部言語なし | Python |
|---|---|---|---|
| VM を含む（配る exe） | 12.9 MB | 635 / 636 | 143 / 143 |
| VM を含まない（試作） | 11.4 MB | 635 / 636 | 143 / 143 |

どちらも落ちるのは `recursion_limit`（D-6）だけ。`Any` / Union・ジェネレータ・async の値（6-4 の対象）を使うテストも、VM の無い exe で動いている。

### 踏んだ誤り
- `enter_depth` を別のファイルへ移すと、`#[inline]` が無いので `run.rs` へ埋め込まれなくなる（リンク時の最適化をしていないため）。`#[inline]` を付けた。
- `standalone_gate.ps1` の 2 つの穴を直した。
  - Python のある環境と無い環境で走らせる 2 回が、同じ作業フォルダで同時に走り、`built_in.ar` が書くファイルを壊し合って、ときどき落ちた。
    2 回を順に走らせる。
  - 目標 2 は一時フォルダに exe を約 10 GB 書く。ドライブの空きが 10 GB ほどまで減った 2 回は、全部が落ちたように数えた。1 回目は、走っている途中で
    作業フォルダに写したソースが消えていた。2 回目も同じ原因と推測している（分けて走らせると、どちらの半分も合格した）。消したのは Windows の
    ストレージ センサーと推測している（空きが減ると一時ファイルを消す設定だった。記録では確かめていない）。作業フォルダが欠けていたら exit 2 で止まる。空きが少ないときは `-Only` で分けて走らせる。
- `standalone_gate.ps1` と `compare_native_ir.ps1` を同時に走らせると、後者が `gate/` の `.arc` を作り直す間に、前者の基準の実行が落ちる。続けて走らせる。

### 残したもの
- 構文解析器・メタ関数の展開・機械語の生成も `arrow-core` に入っている（`parse_ar` などが一部を使う。使わない部分はリンカーが捨てる）。目標 3 が外すのは
  VM なので、ここでは分けていない。
- 配る付属 DLL と exe は、まだ VM を含む `arrow` をリンクしている（6-5 で替える）。
- open_bugs.md #145 の形（同じ名前のクラスを宣言したテンプレートの具体化）は、VM の無い exe では `NativeLoadError` になる。

### 確かめ
- `gates_every_time` OK（1,210 件）。6-2 の exe との比較: 出力 1,210 件・バイトコード 1,210 件・生成 IR 314 モジュールが同じ。生成コードが変わらないので、
  `obj_census`・`check_native_ir_abi`・`native_coverage` は走らせていない。
- 速さ（`speed_modes.ps1`・6-2 の exe を 2 回並べた差が 8% まで出る）: VM の 6 区間の差は −3〜+5%、プロセス全体で +1%。揺れの幅の中。
- `standalone_gate.ps1 -Goal 2` と `standalone_core.ps1`: 上の表。ドライブの空きが少ないので、`gate/ffi/` とそれ以外に分けて走らせた件数の合計。どちらも、VM を
  使ったもの・起動時にソースを処理したものは 0 / 779 件。
- `handle_census` の分類漏れ 0、REPL・デバッガの golden 同一、`compare_wasm_frontend` は `gate/` 1,504 件と `examples/` 987 件で一致
  （`examples/` は `#[inline]` を付ける前の exe）。`check_examples` 846 / 847（`libm` のクレートが無い 1 件）。
- `cargo test --lib` 1,777 / 1,778（DxLib のヘッダの 1 件）、実行時の 3 クレートのテスト 11 件全部。

## 6-4 `Any` / Union・ジェネレータ・async の値を VM なしで扱う（2026-12-24・D-14）

### 調べ方
値を扱う処理は 6-3 で `arrow-core` に入ったので、残っている穴を、VM の無い試作の exe で走らせて探した。
- `examples/` のうち GUI と外部の C を使わない 470 件: 443 件が `arrow.exe` と同じ。14 件は外部言語なのでビルドしない（D-1）。違った 13 件のうち 12 件は
  走らせるフォルダの違いで、リポジトリの根から走らせ直すと同じ（`built_in.ar` は `id()` の値だけ違う）。残る 1 件は `break_point` を使う `debug_demo.ar`。
- `Any`・Union・ジェネレータ・async・`__call__` などを組み合わせた小さいプログラムを約 60 個書いた。落ちた形は次の 3 つ。

### 直したこと
| 形 | 直す前 | 直した所 |
|---|---|---|
| `Meters(value=6)`・`getattr(m, "__init__")(9)`（数や文字列を包む `new_type`・`enum` のメンバー・`Path` など） | VM の無い exe で `NativeLoadError` | 合成した `__init__` に Rust の本体を付けた（`built_in_types::value_init`）。3 か所に写してあった組み立ても 1 つにした |
| `fn f(let xs: list[int] = [i for i in range(3)])` の引数を省いた呼び出し | **どの exe でも** `VmForceError` | 制御構文を含む既定値を、引数の無い関数に出して呼ぶ（`src/default_fns.rs`） |
| `{P(1): 1}`（`P` が `__hash__` を持つ）・それを含むタプルのキー | コンパイル済みのときだけ `TypeError: __hash__ cannot be called from this context` | 生成コードの辞書のリテラルが、利用者のコードを呼ぶキーだけインタープリターの検索で入れる（`make_dict_with`）。`dict[K, V]({..})` も同じ |

### 既定値を関数に出すパス
- 既定値は、省いた呼び出しのたびに木の評価器で評価する。木の評価器は制御構文を走らせないので、内包表記だけが止まっていた。関数の呼び出しに
  すれば、VM でも機械語でも、ほかの関数と同じ経路で走る。
- 型検査の後・名前の解決の前（`resolver::resolve_program`）で書き直す。import したモジュールの本体も、`.arc` を作るときと同じ順・同じ名前で書き直すので、
  入れ子の関数の番号（`nested_defs`）が両側で合う。
- 名前は `f$default0`（メソッドは `C$m$default1`）。`$` は利用者の名前に使えない。`.ars` には書かない。
- 文を足せるように、構文木を書き直す共通の歩き方を `llvm_codegen/rewrite.rs` から `src/ast_rewrite.rs` へ移した。

### 踏んだ誤り
- 書き直しを `resolve_and_annotate` に置くと、型検査を自分で呼ぶ 2 つの入口（ほかのモジュールの具体化を足して検査する `check_with_instances`・REPL）が
  通らず、単独の exe が「the compiled code defines the nested function 'inner', which its source does not have」で止まった。3 つとも通る `resolve_program` に移した。
- 辞書のリテラルを全部インタープリターの検索で作ると、数と文字列のキーでも 5〜20% 遅くなった（3 要素で 385 → 460 ns）。数・文字列・`None` と、それだけの
  タプルのキーは元の経路に残した（測り直して差は揺れの中）。

### 残したもの
- 見つけた別の不具合は open_bugs.md #148〜#152。どれも VM のある exe でも同じに失敗する。
- VM の無い exe で動かない正しいプログラムは、調べた範囲では、デバッガの文（`break_point` など）と open_bugs.md #145 だけ。

### 確かめ
- `gates_every_time` OK（1,212 件。`gate/modules/` に 2 件足した）。`standalone_gate.ps1 -Goal 2` と `standalone_core.ps1`: どちらも 637 / 638（`recursion_limit`・D-6）、
  Python 143 / 143、VM を使ったもの・起動時にソースを処理したもの 0 / 781 件（`gate/ffi/` とそれ以外に分けて走らせた合計）。
- 6-3 の exe との比較: 出力・バイトコードは足した 2 件のほか 1,210 件が同じ。生成 IR は 316 モジュールのうち、既定値のテストのモジュール 1 つだけが違う。
- `obj_census` 823 件で問題 0、`handle_census` の分類漏れ 0、REPL（1 件足した）・デバッガの golden 同一。`check_examples` 846 / 847（`libm` のクレートが無い 1 件）。
- `cargo test --lib` 1,780 / 1,781（DxLib のヘッダの 1 件）、実行時の 3 クレートのテスト 11 件全部。
- 構文解析・型検査・import の処理は変えていないので、`compare_wasm_frontend` と VSIX の作り直しはしていない（拡張のフロントエンドには、ビルドのために 2 つの
  ファイルを足しただけ）。

## 6-5 の前に: open_bugs.md #145・#146 を直す（2026-12-24）

import したテンプレートの型引数が、書いた所の型を指すようにした。例: 入口と `l.ar` の両方が `class Dog` を宣言しているとき、入口の `l.isit[Dog](Dog(1))` は
`False` だった（`l` の `Dog` と比べていた）。単独のビルドは、こういう具体化を機械語にせず VM に残していた。

### 直し方
- 具体化は今までどおりテンプレートのモジュールの末尾に置く。型引数だけを、宣言した場所の分かる名前に直してから本体に入れる
  （`meta_expand/type_homes.rs`）。

| 書いた型 | `l` の具体化の中での名前 |
|---|---|
| 入口の `Dog` | `__main__.Dog` |
| `m.ar` の `Cow`（`m.Cow`・`from m import Cow` のどちらでも） | `__module__.m.Cow` |
| `l.ar` 自身の `Dog`（`l.isit[l.Dog]`） | `Dog`（`l` の中で書いた `isit[Dog]` と同じ具体化） |
| 組み込みの型 | そのまま。`l` が同じ名前の型を宣言していれば `__builtins__.KeyError` |

- 名前の作り方と読み方は `module_path.rs`（`placed_name` / `split_placed`）。型検査は `TypeRegistry::unplaced` で自分の表の名前に戻し、実行時は
  `Interpreter::placed_value` でそのモジュールの大域から引く。呼び出し（`l.isit[Dog](..)`・`is l.Box[Dog]`）は書いた綴りのままで、
  実行時に同じ規則で名前を作って具体化を引き、覚える（`placed_instance`）。
- エラーの文では頭の `__main__.` などを外す（`shown_type`）。
- 名前だけでは決められない型（関数の中の `enum`・外部言語のクラス）を、同じ名前の型を持つモジュールへ渡すと `TemplateError`。以前は黙ってモジュールの型を指した。
- 単独のビルドは、型引数になる型を読ませる `import` 文を 1 つ足して検査する（`standalone.rs` の `types_of_program`）。VM に残す分岐と、そのための記録
  （`ambiguous`）は消した。

### 一緒に直ったもの
- `new_type` のクラスが定義したモジュールを持たず、`nt.Meter` の値が入口の `Meter` としても通った（`o is Meter` が `True`）。
- 非同期タスクの中で、import したテンプレートの具体化が見つからなかった（`'Box[Cat]' is not instantiated`）。テンプレートの値がタスクへ別々に写されるため。
- 型引数の置き換えが `.` の後の名前にも当たり、Python の入れ子のクラスの型が `m.Tree.m.Node` になっていた（正しくは `m.Tree.Node`）。

### 踏んだ誤り
- 名前でモジュールの大域を引くとき最初の 1 つだけを見ると、`import m` と `import[ar] m`（同じ名前の 2 つのモジュール）を取り違えた。テンプレートを持つ方を選ぶ。

### 残したもの
- 見つけた別の不具合は open_bugs.md #153〜#156。どれも直す前から同じに失敗する。

### 確かめ
- `gates_every_time` OK（1,215 件。`gate/modules/` に正常系 1 件・禁止の形 2 件を足した）。`standalone_gate.ps1 -Goal 2`: 638 / 639（`recursion_limit`・D-6）、
  Python 143 / 143、VM を使ったもの・起動時にソースを処理したもの 0 / 782 件（`gate/ffi/` とそれ以外に分けて走らせた合計）。
- 6-4 の exe との比較: 出力は足した 3 件のほか全部同じ。バイトコードの違いは足したテストのほか 2 件で、型引数の名前が `__main__.Cat` になった
  `template_users.ar` と、入れ子のクラスの名前が直った `py_nested_class.ar`。生成 IR は 318 モジュール全部が同じ。
- `type_obligations` の退行なし、REPL の golden 同一、`compare_wasm_frontend` 1,513 件で一致。
- `cargo test --lib` 1,782 / 1,783（DxLib のヘッダの 1 件）。

## 6-5 VM を含まない付属 DLL と exe を作り、目標 3 の完了条件を確かめる（2026-12-24・D-21）

配る付属 DLL `arrow_runtime.dll` と出来合いの exe `arrow_standalone.exe` が、`arrow` の代わりに VM の無い `arrow-core` をリンクするようにした。
どちらの形でも、完了条件のテストは VM ありのときと同じに動いた（目標 3）。

| ファイル | VM あり（6-4） | VM なし |
|---|---|---|
| `arrow_runtime.dll` | 13,455,872 バイト | 12,073,984 バイト |
| `arrow_standalone.exe` | 13,488,640 バイト | 12,107,264 バイト |

### したこと
- 単独のビルド（`--standalone` / `--standalone-exe`）は、機械語にならない関数・文が 1 つでもあればエラーにする（`module_compiler.rs` の `Purpose`）。
  今まではその関数を VM に残していた。当たるのはデバッガの文（`break_point`・`dbg::`）だけ。走らせてから止まるより、ビルドで分かる方がよい。
  `arrow --compile` は今までどおり理由を出して VM に残す。
- `standalone_gate.ps1` は、始める前に、写される DLL・exe に VM が入っていないことを見る。VM のコンパイラだけが持つ文字列 `AR_VM_DUMP` で見分け、
  同じ文字列が `arrow.exe` に在ることも確かめる。
- 6-3 の試作の exe（`arrow_standalone_core.exe`）とその試験 `standalone_core.ps1` は役目を終えたので、`_archive/` に移した。
- 付属 DLL の結合テストは、ソースだけの `.arc` を手で書いていた（VM で走っていた）。`.ar` から機械語つきで作る形に直した（clang が無ければ飛ばす）。

### 確かめ
- `standalone_gate.ps1`（`gate/ffi/` とそれ以外に分けて走らせた合計）。落ちる 1 件は `recursion_limit`（D-6）。

| 目標 | 外部言語なし | Python | VM を使ったもの | 起動時にソースを処理したもの |
|---|---|---|---|---|
| 1（フォルダ） | 638 / 639 | 143 / 143 | 0 / 782 | 0 / 782 |
| 2（1 つの exe） | 638 / 639 | 143 / 143 | 0 / 782 | 0 / 782 |

- `gates_every_time` OK（1,215 件）、`release_smoke` OK、実行時の 3 クレートのテスト 12 件全部（デバッガの文のエラーを 1 件足した）、
  `cargo test --lib` 1,782 / 1,783（DxLib のヘッダの 1 件）。
- 構文解析・型検査・生成コードは変えていないので、`compare_native_ir`・`compare_wasm_frontend` と VSIX の作り直しはしていない。
- 計画書の §4 から移した古い測定（2026-12-23・5-4 の前）: 159 個のコールバックのうち 120 個がインタープリターに頼る。インタープリターの表なしで動く
  実際の `.arc` は 288 個中 0 個。

## 6-6 `.arc` と exe から元のソースを取り除く（2026-12-24・D-22）

`--standalone` / `--standalone-exe` が作るプログラムのどのファイルにも、元のソースが残らないようにした。エラーの表示は、利用者の決定（D-22・
元の U-10 の (A)）のとおり、ファイル名・行・桁・関数の名前だけになる。

### 残っていた所
- `.arc` の埋め込みのソース。エラーに出す行のためだけに残していた（構文解析は 6-2 で無くした）。
- 写し `program.image` の構文木と、式ごとの型。文字列ではないが、関数の本体や式がそのまま入っていて、ソースを組み立て直せる。

### したこと
- **`.arc` の version 6**: version 5 からソースを除いた形。単独で動くプログラムのモジュールだけがこの形で、`arrow --compile` の `.arc` は今までどおり
  ソースを持つ（`arrow.exe` は `.arc` のソースから処理する・D-19）。ソースの要る所は全部 `arc_format::need_source` を通り、持たない `.arc` は
  エラーにする（空のモジュールとして扱わない）。
- **写しの構文木**（`src/program_image/runtime_tree.rs`）: 走らせるときに読む部分だけを残す。残すのは、文の種類と位置、定義の名前・仮引数・型・
  docstring、仮引数の既定値の式、変数の束縛の仕方が決まる右辺（`let x = y` の `y`）。本体・条件・右辺は、数と順を変えない仮の式に替える。
- **式ごとの型**（`AstAnnotations::retain_nodes`）: 残した式のものだけにし、型の表も詰める。
- 実行時は、ソースがあるときだけ登録する（`run_prepared`）。

### 挙動の変わった所
- 単独で動くプログラムでは `e.code_context` が空文字列になる（`docs/grammar/07_exceptions.md`）。読んでいる `gate/` の 2 件は、`--no-source` を
  付けて走らせたときに空を期待する。
- `arrow <フォルダ>/modules/<入口>.arc` は動かなくなった（エラー「holds no source」）。走らせるのは `<フォルダ>/<入口>.exe`。

### 大きさ（全モジュールの合計・バイト）

| プログラム | `.arc`（6-5 → 6-6） | 写し（6-5 → 6-6） |
|---|---|---|
| `one_exe.ar` | 240,156 → 237,709 | 5,694 → 3,952 |
| `raise_texts.ar` | 274,802 → 266,588 | 11,141 → 4,611 |
| `try_paths.ar` | 432,518 → 407,221 | 36,091 → 7,581 |

### 試験に足したこと
- `standalone_gate.ps1` の `SOURCE:`: 元の `.ar` のコメントの行と長いコードの行を、配る `.arc` と写しから探す。6-5 の exe で作った `raise_texts` では
  82 行中 82 行が見つかり、今の exe では 0 行（検査が働くことの確かめ）。
- エラー表示の比べ方: 基準（`arrow.exe`）の表示からだけソースの行を除く。走らせた側に出ていれば不合格。

### 踏んだ誤り
- 目標 2 で exe の後ろを丸ごと探すと、写して配る Python のモジュール（3-5）に同じ行のある 2 件が落ちた。束の項目を読み、`.arc` と写しだけを見る。
- 読み取りが、空の DLL を「機械語の無いモジュール」と読むようにしたため、壊れた version 5 も黙って通った。version 6 で関数が 0 のときだけにした。

### 残したもの
- 残る文字列: 関数・クラス・変数の名前、docstring、プログラムの文字列リテラル、仮引数の既定値の式（構文木として）、相対のファイル名。
  Python のモジュールは `.py` のまま配る（3-5）。

### 確かめ
- `standalone_gate.ps1`（`gate/ffi/` とそれ以外に分けて走らせた合計）。落ちる 1 件は `recursion_limit`（D-6）。`SOURCE:` は 0 件。

| 目標 | 外部言語なし | Python | VM を使ったもの | 起動時にソースを処理したもの |
|---|---|---|---|---|
| 1（フォルダ） | 638 / 639 | 143 / 143 | 0 / 782 | 0 / 782 |
| 2（1 つの exe） | 638 / 639 | 143 / 143 | 0 / 782 | 0 / 782 |

- `gates_every_time` OK（1,215 件）。6-5 の `arrow.exe` との比較（`compare_outputs`）は 1,215 件全部が同じ（`arrow.exe` の挙動は変えていない）。
- `compare_wasm_frontend` 1,513 件で一致（`.arc` の読み取りは VS Code 拡張と共通なので、VSIX も作り直した）、`release_smoke` OK。
- 実行時の 3 クレートのテスト 12 件全部、`cargo test --lib` 1,787 / 1,788（DxLib のヘッダの 1 件）。
- 生成コードは変えていないので、`compare_native_ir` は走らせていない。

## 6-7 `.arc` の機械語を exe へ直接リンクする（2026-12-24・D-7・D-23）

`arrow --standalone-exe` が作る exe は、機械語を中に直接持つ。これまでは、出来合いの exe の後ろに `.arc`（中身は DLL）を付け、起動時に自前の
ローダー（`src/mem_dll.rs`）でメモリから読んでいた。

### 作り方
1. モジュールごとに `clang -c` でオブジェクトにする（`module_compiler::compile_to_object`）。生成コードは DLL のときと同じで、`dllexport` だけを外す
   （`public_names::for_linking`）。公開の記号の名前はモジュールの名前で始まる（5-8）ので、ぶつからない。
2. 全部の公開の記号の名前と番地の表と、`main` を書いた短い IR を作る（`src/partial_compiler/linker.rs`）。
3. それらと実行時の静的ライブラリ `arrow_standalone_rt.lib`（`crates/arrow-standalone`・中身は `arrow-core` で VM は無い）を、clang で 1 度リンクする。
4. 機械語でないもの（写し・`standalone.json`・Python のモジュール）を、今までの束の形で exe の後ろに付ける。`.arc` は入らない。

起動すると、`main` が表を `src/linked.rs` に渡す。以後は、DLL の `GetProcAddress` の代わりに表を二分探索で引く（`NativeLibWrapper::linked`）。

### 決めたこと（D-23）
- **静的ライブラリの取り違えはリンカーに見つけさせる**: `main` が呼ぶ関数の名前にビルドの識別子を入れた（`arrow_linked_main_<識別子>`）。違うソースから
  作ったライブラリには、その名前が無い。エラーは「この arrow と違うソースから作ったもの」と説明する。関数は `crates/arrow-standalone/src/lib.rs` に
  あり、識別子は `crates/arrow-core` の `links`（`DEP_ARROW_CORE_BUILD_ID`）で渡る。
- **同じファイルを 2 つのモジュールとして読むプログラム**（`import m` と `import[ar] m`・入口を import し直す）は、2 つ目を別の名前（`m:2`）でもう一度
  コンパイルする。機械語の中の大域（クラスの型記述子・入れ子の関数の表）はモジュール 1 つ分なので、共有すると混ざる。DLL は 2 回読み込めば 2 組できた。
- **Windows だけ**: ほかの OS では `--standalone` と `--bundle` を使うように言って止まる（ほかの OS は未起票）。
- **`--bundle` は今までの形のまま**: フォルダにあるのはリンクし終えた DLL なので、リンクし直せない。そのため `arrow_standalone.exe` と `src/mem_dll.rs` は
  残る。`mem_dll.rs` は、`.arc` を import する `arrow.exe` と、`--standalone` のフォルダも使う（D-8 の「6-7 で捨てる」は当たらなかった）。

### 要るもの
- 新しい前提は無い。clang は、これまでも DLL を作るたびに同じリンカーと Windows SDK のライブラリを使っていた。
- 配る物に `arrow_standalone_rt.lib`（53,258,378 バイト）が増える（`release.ps1` と手順を直した）。

### 踏んだ誤り
- スタックが尽きたときの表示（`thread 'arrow-main' has overflowed its stack`）が消えた。Rust の標準ライブラリは、Rust の `main` から始まる exe にだけ
  この表示を付ける。生成した `main` から始まる exe では、同じ表示を自分で付ける（`linked.rs` の `stack_overflow`）。
- はじめは入口の関数を `src/linked.rs` に書いたので、同じ lib から作る付属 DLL もそれを公開し、65 KB 大きくなった。静的ライブラリの crate に移し、
  付属 DLL が公開する名前が 2 つだけであることを試験にした（`crates/arrow-runtime/tests/run_entry.rs`）。
- 試験の `SOURCE:` が 8 件で落ちた。exe の本体には組み込みの宣言（`src/built_in_stab/builtins.ars`）が入っていて、テストが同じ文
  （`fn __len__(self) -> int:` など）を書いていた。静的ライブラリが自分で持つ行は数えないようにした。

### 測った数
6-6 の exe（束）と今の exe（リンク）。ビルドは 3 回・起動から終わりまでは交互に 15 回の中央値。測ったのは、入口の関数を静的ライブラリの crate に
移す前の版（移した後の `one_exe` は、大きさが同じ 12,076,058 バイト）。

| プログラム | 大きさ（バイト） | ビルド（ms） | 起動から終わりまで（ms） |
|---|---|---|---|
| `examples/apps/one_exe.ar` | 12,330,228 → 12,076,058 | 1,005 → 845 | 89.3 → 87.7 |
| `raise_texts.ar` | 12,359,790 → 12,105,931 | 873 → 783 | 88.2 → 87.0 |
| `try_paths.ar` | 12,503,901 → 12,250,211 | 1,971 → 1,858 | 101.6 → 99.2 |

時間の差は小さく、同じ exe どうしのばらつきは測っていない。速くなったとは言わない。

| 配るファイル | 6-6 | 6-7 |
|---|---|---|
| `arrow.exe` | 18,608,128 | 18,599,936 |
| `arrow_runtime.dll` | 12,054,016 | 12,070,912 |
| `arrow_launcher.exe` | 248,320 | 248,320 |
| `arrow_standalone.exe` | 12,088,320 | 12,104,192 |
| `arrow_standalone_rt.lib` | なし | 53,258,378 |

### 試験に足したこと
- `standalone_gate.ps1 -Goal 2` の `SOURCE:`: リンクした機械語を含む exe の本体の全部と、束の中の写しを見る。束に `.arc` があれば不合格。VM が
  入っていないことは、静的ライブラリも見る。
- `crates/arrow-standalone/tests/bundled.rs`: exe の中の PE が exe 自身だけであること・公開する記号が無いこと・違うライブラリとのリンクのエラー・
  後ろの束が欠けた exe のエラー・スタックが尽きたときの表示・同じファイルを 2 つのモジュールとして読むプログラム。
- `release_smoke.ps1`: `--bundle` の exe も走らせる（`--standalone-exe` が `arrow_standalone.exe` を使わなくなったので）。

### 確かめ
- `gates_every_time` OK（1,215 件）。`compare_outputs -A <6-6 の exe>` 1,215 / 1,215 が同じ。`compare_native_ir` 318 モジュールが同じ
  （`.arc` の生成コードは変わらない）。`release_smoke` OK。`stale_doc_refs` 0 件。
- `standalone_gate`: 目標 1 は 638 / 639・Python 143 / 143、目標 2 は 638 / 639・Python 143 / 143（落ちるのはどちらも `recursion_limit`・D-6）。
  VM・起動時のソースの処理・元のソースの残りは 0 件。
- `SOURCE:` の検査は、リンクした機械語の中ほど・終わり・写しにソースの行を 1 つ書き込んだ exe と、`.arc` を束に持つ 6-6 の exe の全部を不合格にした。
- `cargo test -p arrow-runtime -p arrow-launcher -p arrow-standalone` は全部合格（リンクに使う静的ライブラリは `cargo test` が作らないので、テストの
  中で作る）。`cargo test --lib` は 1,792 件が合格・1 件が不合格（DxLib のヘッダがこの PC に無い `test_real_dxlib_header_structs`・前から）。
- ⚠ 試験の途中で、後半の 2 つ（合わせて 782 件）が全部落ちた。Windows のストレージ センサーが動いた時刻（レジストリの
  `StoragePoliciesLastTrigger`）の前後で、同時に走らせていた別のテストの空のフォルダが消えていて、試験の結果のファイルも 1 つもできていなかった。結果を
  書く前の空の `res` フォルダが消されたと見ている（消えた所は見ていない）。空のフォルダに印のファイルを
  置き、走らせた後にも、フォルダと結果のファイルが在るかを見て止まるようにした。目標 1 と 2 の試験を同時に走らせず、順に走らせ直して通った。
- 見つけた不具合: 同じファイルを `import m` と `import[ar] m` で読むと、`is` と `isinstance` の答えが違う（open_bugs.md #157・6-6 でも同じ）。

## master への載せ替え（2026-12-25・利用者の指示）

`full_compile` の 44 個のコミットを、`orign/master`（`8d385756`・分かれた所 `97aeef98` から 57 コミット先）に 1 つずつ載せ直した。並びと
分け方は変えていない。最後に、つなぎ目を直すコミットを 1 つ足した。計画書は閉じない（U-11）。

### 合わせたこと
- **不具合の番号**: 両方のブランチが #17 から使っていたので、`full_compile` の #17〜#57 に 100 を足した（#117〜#157）。ファイルとコミットの
  メッセージの両方。master の側と重なっていた 3 件（#45 = #146・#147 = #38・#148 = master で直した #32）は known_bugs.md へ移した。
- **構造の検査**（structure_plan.md）: `run_report.rs` を `vm/` の外へ、`forget_definitions` の呼び出しを `obj_census.rs` から呼ぶ側へ移して循環を
  2 つ切り、セルの表は `CellTables` にして `Tables` と分けた。残りは `exceptions.json` に理由つきで載せた（例外の辺 5 本・上限の引き上げ）。
  戻す作業は structure_plan.md のフェーズ 7。
- master の新しいコンパイルの引数（`partial_compiler::compile` の、書いたままの構文木）を、こちらの単体テストにも渡す。

### 単独のプログラムの試験で見つけたこと
最初に走らせた目標 1 の試験は、外部言語を使わないテストが 688 / 698、Python のテストが 143 / 146 だった。`recursion_limit`（D-6）を除いて、原因は 5 つ。

| 原因 | 直し方 |
|---|---|
| 衝突を直すときに 1 か所落とした（`unreachable_module_type` が `__main__.Dog` を import の要る型と見る） | 戻した。載せ替えの前後の差を 1 行ずつ見直し、ほかに落ちは無い |
| 「依存型の書き方を使うプログラムか」のフラグ（master の `dep_syntax::SEEN`）は構文解析が立てるので、構文解析をしない単独のプログラムでは立たない | `program.image` に持たせ、読むときに立てる |
| 試験が、テストの `# env:`（`AR_CHECK_ASSUME=1`）をビルドに渡していなかった。`x assume Tag` の確かめは型検査のとき（単独のプログラムではビルドのとき）に入る | 試験がビルドにも渡す。文法の文書（14 の 4.3）にも書いた |
| テストが自分の `.ar` を読む（`metafn_no_final_newline`） | ソースが無いときはその確かめを飛ばす |
| open_bugs.md #158（載せ替えの前からの不具合。足したテストで見つけた） | known_bugs.md の #158 |

### 確かめ
- `gates_every_time` OK（1,346 件）。`compare_wasm_frontend` の食い違い 0 件。`type_obligations` 退行なし（150 / 152）。`dependent_types` 603 / 603。
  `repl_session`・`debug_session`・`hash_eq_identity`・`structure_check`・`stale_doc_refs`・`check_native_ir_abi`・`release_smoke` OK。
  `handle_census` に表の漏れは無い。`obj_census` は 886 件で問題 0。
- `standalone_gate`: 目標 1・目標 2 とも 697 / 698（落ちるのは `recursion_limit`・D-6）・Python 146 / 146。VM・起動時のソースの処理は 0 件。
- `cargo test -p arrow-runtime -p arrow-launcher -p arrow-standalone` は全部合格。`cargo test --lib` は 1,818 件が合格・1 件が不合格（DxLib の
  ヘッダがこの PC に無い `test_real_dxlib_header_structs`・前から）。
- していないこと: master の exe との出力・速度の比較（`.arc` の版が 12 と 13 で違い、互いの `.arc` を読めない）。

## 計画書の「決めたこと」（D-1〜D-31・計画書から移した）

番号は計画書のもの。object_memory_log.md の D-21・D-24 とは別。

| # | 決めたこと |
|---|---|
| D-1 | §2 の完了条件は案のとおり。C / C++・C#・JS・Rust の import は最初は含めず、単独用のコンパイルでエラーにする（利用者 2026-12-21・元の U-1 の (A)） |
| D-2 | C ランタイムは C の exe と同じ仕組みにする: Windows は Windows の機能（OS の UCRT）を使い、ほかの OS はランタイムを同梱する（利用者 2026-12-21）。Windows では OS に含まれない VCRUNTIME だけを静的に含める（設定は `.cargo/config_template.toml`） |
| D-3 | Python 連携は DLL に分けず、`python312.dll` を初めて使うときに読む。付属 DLL も出来合いの exe も 1 種類（利用者 2026-12-21・元の U-3 の (A)。1-3 の試作で 621 件と Python の 193 件が合格） |
| D-4 | D-2 の設定を書く `.cargo/config.toml` は追跡しない。ひな形 `.cargo/config_template.toml` を置き、README.md に写す手順を書く。無いときは `build.rs` が警告（利用者 2026-12-22・元の U-7 の (B)） |
| D-5 | 外部言語が Python だけのテスト（137 件）も完了条件: Python のある環境で目標 1・2 の形で動き、無ければ足りないものを示すエラー（利用者 2026-12-22・元の U-6 の (A)） |
| D-6 | 目標 1 の判定: `recursion_limit`（open_bugs.md #1）は仕様として除く。numpy の 4 件（#2）は直してから判定する（利用者 2026-12-22・元の U-8 の (A)） |
| D-7 | 1 つの exe は、VM を含む出来合いの exe に `modules/` を付け足す。VM を外した後に機械語を直接リンクする（6-7・D-23）。exe の中の Python のモジュールはメモリから読ませる（利用者 2026-12-22・元の U-2 の (A)） |
| D-8 | `.arc` の機械語は、ファイルに書かずメモリから読み込む（Windows・自前のローダー `src/mem_dll.rs`。6-7 の後も `arrow.exe`・目標 1 のフォルダ・`--bundle` が使う）（利用者 2026-12-23） |
| D-9 | 最上位の変数の置き場（5-2）は、並びをモジュールの DLL が決め（`ar_globals`）、メモリはインタープリターごと・モジュールごとに 1 つ持つ。VM・`m.X`・タスクも同じ置き場を読み書きする（利用者 2026-12-23・「インタープリターに残し書き込みのコールバックだけ足す」案は採らない） |
| D-10〜D-13 | 実装で決めた（2026-12-23・詳しくは記録の 5-3〜5-6）: 最上位の文は初期化関数 `ar_module_body` が順に進める。値の組み立て・import・変数の束縛は、文ごとのコールバックでインタープリターが行う。入れ子の関数の値は VM と同じもの。専用の経路の無い式は、VM の命令と同じ関数をコールバックで呼ぶ |
| D-14 | `Any` / Union・ジェネレータ・async の値は、付属 DLL に移して残す（利用者 2026-12-23・元の U-5 の (A)） |
| D-15 | `gen` の本体は、`yield` ごとに止まる関数（LLVM のコルーチン）にし、値を 1 つずつ渡す。タスクの本体は、使う外の変数を引数に取る関数にして送る。値の写しとスレッドの用意は VM と同じ処理（実装で決めた・2026-12-23） |
| D-16 | モジュールの間の呼び出し（5-8）は、コンパイルのときに相手を決める。数だけの関数は相手の入口を直接、ほかは相手を覚えておくコールバックで呼ぶ。相手の宣言が後で変わっていたら、読み込むときに見つけて機械語を使わない（実装で決めた・2026-12-23） |
| D-17 | dict・書式・組み込み関数など大きな処理は、付属 DLL に Rust のまま置く。object_memory_log.md の D-24（機械語へ翻訳する）は見直した（利用者 2026-12-23・元の U-4 の (A)） |
| D-18 | フェーズ 6 を組み直した: 6-1 は VM が走る残りの 3 種類を無くす作業にし、起動時の構文解析などを無くす作業を crate を分ける作業の前に移した。ハンドルを減らす作業は目標 3 から外し、remaining_callbacks_plan.md に残す（利用者 2026-12-24・元の U-9 の (A)） |
| D-19 | 構文解析・展開・型検査の結果は、`.arc` ごとではなくプログラムで 1 つのファイル `modules/program.image` に置く（型検査も具体化もプログラム全体で行うため）。読むのは付属 DLL と exe だけで、`arrow.exe` は今までどおりソースから処理する。メタ関数の `print` はビルドのときに出る（実装で決めた・2026-12-24） |
| D-20 | VM を含まない crate は `crates/arrow-core`: ソースは `arrow` と同じ `src/` で、feature `vm` を外して作る別のパッケージ。VM の型は値を作れない型に置き換わるので、VM を走らせるコードはビルドの時点で消える（実装で決めた・2026-12-24） |
| D-21 | 付属 DLL と出来合いの exe は `arrow-core` をリンクする。機械語にならないもの（デバッガの文）があれば、単独のビルドをエラーにする（実装で決めた・2026-12-24） |
| D-22 | 元のソースを取り除いたプログラムのエラー表示は、ファイル名・行・桁・関数の名前だけにする（利用者 2026-12-24・元の U-10 の (A)）。`e.code_context` は空になる |
| D-23 | 1 つの exe は、モジュールごとのオブジェクトと実行時の静的ライブラリ `arrow_standalone_rt.lib` を clang でリンクして作る（Windows だけ）。`--bundle` は DLL を付け足す形のまま（実装で決めた・2026-12-24） |
| D-24 | 目標 4 の対象: Linux（glibc）の x86-64・AArch64・RISC-V 64、Windows の AArch64、macOS の AArch64・x86-64。CPU は、Rust の標準ライブラリ・CPython 3.12・LLVM がそろい、値の並び（ポインタ 8 バイト・リトルエンディアン）が今のコードと同じもの（実装で決めた・2026-12-25） |
| D-25 | Windows AArch64 と macOS は GitHub Actions で確かめる。試験が通るまで、`full_compile` の通常の push とタグ `platforms-1` の付け替えを繰り返してよい（利用者 2026-12-26・元の U-12）。4 回目で全部通ったので、この許可は終わった |
| D-26 | Linux のプログラムは、OS の glibc と `libgcc_s` を使う形のままにする。D-2 の「ほかの OS はランタイムを同梱する」は Linux では行わない: glibc を同梱すると、同じプロセスに glibc が 2 つになり Python を読み込めない（利用者 2026-12-26・元の U-13 の (A)） |
| D-27 | 別の OS・CPU 向けの exe を手元で作る機能（`--target`）を作る。計画書の目標 5・フェーズ 8（利用者 2026-12-26・元の U-14 の (B)） |
| D-28 | `--target` で作る側は、今は Windows x86-64 だけ、相手は目標 4 の表の 6 つにする（元の U-15 の (A)）。ただし、違う OS・CPU からもビルドできるように広げられる作りにする。言語を公開し、ほかのデバイスでも広く使えるようにするため（利用者 2026-12-26） |
| D-29 | Arrow のライセンスは MIT にする（元の U-16 の (A)。利用者 2026-12-27・8-4 で書いた） |
| D-30 | 配る Windows 版の `arrow` の隣にも部品の `lib/` を置く。利用者は Visual Studio と Windows SDK を入れずに、clang と lld だけで `--compile`・`--standalone`・`--standalone-exe` を使える（元の U-17 の (A)。利用者 2026-12-28） |
| D-31 | 計画書を閉じる前に、最後のソースを CI で全部走らせる（元の U-18）。全部通ったら計画書を `implementation_logs/` へ移して閉じ（元の U-19）、master に載せ替えたソースから 1.0.0 をリリースする（利用者 2026-12-28） |

## 7-1 目標 4 の試験（2026-12-25）

利用者の指示（2026-12-25）: Windows 以外の OS 対応と CPU ごとの対応をフェーズ 7 にする。LLVM が対応できる範囲でよい（元の U-11 への返事）。

### 作ったもの
- `scripts/platforms/platform_gate.py`: `gate_judge.ps1`（期待との照合）と `standalone_gate.ps1`（目標 1・2 の比較）の規則を、Python 3 の標準
  ライブラリだけで書き直したもの。どの OS でも走る。外部言語の道具（node・cargo・C# の Windows 用の DLL）が無いテストは、理由ごとに数えて飛ばす。
  ELF の `DT_NEEDED` を読み、glibc と `libgcc_s` 以外に頼っていれば落とす。
- `scripts/platforms/cross_build.py`: Windows の上で Linux 向けの一式をビルドする。C のヘッダ・glibc・libpython は Ubuntu 24.04 のパッケージを
  展開して使う（索引の SHA-256 と照らす）。リンクは clang + lld。x86-64 で 8 分。
- `scripts/platforms/vm.py`: QEMU の仮想マシン（Ubuntu 24.04）。x86-64 は Windows の仮想化（WHPX）で走り、17 秒で起動する。
  - 仮想マシンの中から外のサーバーへは接続できなかった（DNS は引けるが、接続がすぐ切られる。原因は調べていない）。パッケージはホストで取って
    送り、`apt` に入れさせる（署名とハッシュは `apt` が確かめる）。

### 始めの件数（Linux x86-64・クロスビルドした `arrow`・コードはまだ変えていない）

| 部分 | 件数 | 落ちた理由 |
|---|---|---|
| `.arc` の作成 | 252 / 252 | |
| `gate/` | 1,274 / 1,313 | C / C++ の中継が MSVC だけ 31 件（7-7）・numpy が仮想マシンに無い 7 件・`cbrt` の末尾の桁 1 件（7-2）。ほかに C# 18・Rust 8・JS 7 件は道具が無いので飛ばした |
| 目標 1（`--standalone`） | 0 / 844 | 付属の `.so` を読めない（`cannot allocate memory in static TLS block`・7-5） |
| 目標 2（`--standalone-exe`） | 0 / 844 | Windows の静的ライブラリの名前を探す（7-5） |

- 試験そのものの確かめ: Windows の `target/release` で一部を走らせ、`gates_every_time` / `standalone_gate` と同じ結果（`recursion_limit` だけが落ちる）。

## 7-2〜7-10 Linux・Windows AArch64・macOS（2026-12-25〜26・D-24）

### 件数
| OS・CPU | 動かした所 | `.arc` の作成 | `gate/` | 目標 1 | 目標 2 |
|---|---|---|---|---|---|
| Linux x86-64 | 仮想マシン（Ubuntu 24.04） | 252 / 252 | 1,345 / 1,345 | 842 / 844 | 843 / 844 |
| Linux AArch64 | 仮想マシン（命令の翻訳） | 252 / 252 | 1,327 / 1,327 | 842 / 844 | 843 / 844 |
| Linux RISC-V 64 | 同上 | 252 / 252 | 1,327 / 1,327 | 842 / 844 | 843 / 844 |
| Windows x86-64 | この PC | 252 / 252 | 1,346 / 1,346 | 697 / 698・Python 146 / 146 | 697 / 698・Python 146 / 146 |

- 目標 1・2 で落ちるのは `recursion_limit`（D-6）と、目標 1 の `modules.ar`（下の 7-5）だけ。Linux の 844 件は、外部言語を使わないものと Python だけを
  使うものを合わせた数（Windows の 698 + 146）。
- 飛ばしたもの: C# の 18 件（AArch64 と RISC-V 64。仮想マシンに .NET を入れていない。AArch64 は CI で走る）・`"os": "linux"` を違う OS として使う 1 件。

### 7-2 Linux でビルドして gate/ を通す
- `cbrt`: LLVM に intrinsic が無く、`arrow`（Rust の `f64::cbrt`）と生成コード（リンクした libm）が違う実装を使うと末尾の桁がずれた。Windows 以外の生成
  コードは、実行時の表の `cbrt` から `arrow` と同じ関数を呼ぶ（`RUNTIME_TABLE_LEN` 40 → 41。表の末尾に足したので `OBJECT_LAYOUT` は上げない）。
- 生成コードの `.so` を `-lm` と `-Wl,-z,defs` でリンクする。`pow` や `exp` は `arrow` が読んでいる libm で見つかっていたが、libm を読まない
  プログラム（`--standalone`）で名前が見つからなかった。`-z defs` は、足りない名前をリンクのときに見つける。

### 7-3 Python を初めて使うときに読む（Linux）
- 関数は Windows と同じ（名前の入口 → スロットの番地へ飛ぶ・`build/py_elf.rs`）。データ（`PyExc_ValueError`・`PyUnicode_Type` など）は、Windows の
  `__imp_` に当たるものが無い。参照する側はリンカーの作る表（GOT）から番地を読むので、ありえない番地（`__ar_py_slots` からの大きな隔たり）で定義しておき、
  Python を読んだ後に `py_interop/dll.rs` が自分のデータの領域からその値を探して本当の番地に書き換える。
- ⚠ `-Wl,--no-relax` が要る。リンカーが表を引く命令を番地の計算に直すと、書き換える所が無くなる（GNU ld はリンクのエラーにする）。`arrow-core` を
  リンクする全部の所（`build.rs`・`crates/arrow-runtime/build.rs`・`crates/arrow-standalone/build.rs`・`linker.rs`）に付けた。
- はじめは位置によらない値（絶対シンボル）で定義し、x86-64 では動いた。AArch64 のアセンブラーは定数に直して失敗したので、スロットからの隔たりに直した。

### 7-4 `.arc` の機械語をファイルに残さず読む
- `src/mem_so.rs`: Linux は `memfd_create` で作ったメモリの上のファイルを `dlopen` で読む。macOS と、それが使えない環境は、自分だけが読める一時
  ファイルに書いて、読んだらすぐ消す。
- ⚠ `memfd` の番号は閉じない。閉じると次のモジュールが同じ番号（同じパス）になり、`dlopen` は前に読んだモジュールを返す。目標 1 の試験が 11 / 844 に
  なって分かった（単体テスト `every_load_is_a_separate_library`）。
- `src/native_target.rs`: 機械語の頭（PE・ELF・Mach-O）から OS と CPU を読む。違う機械の `.arc` は、両方の名前を書いた警告を出してソースを使う。
  ソースの無い `.arc` はエラー。`.arc` の形式は変えていない。

### 7-5 `--standalone`・`--standalone-exe`・`--bundle`
- リンクするものを OS ごとに分けた（`linker.rs`）。Linux は glibc と `libgcc_s` だけに頼る（U-13）。
- スタックが尽きたときの表示を `src/stack_overflow.rs` に移し、Unix の形（別のスタックで受けるシグナル）を足した。共有ライブラリの中の Rust の標準
  ライブラリは起動用 exe とは別の写しなので、`--standalone` でも要る。
- ⚠ `--standalone modules.ar` は、Windows 以外では作れない（拡張子が無いので、プログラムとフォルダ `modules/` の名前が重なる）。理由を書いたエラーにした。
  Linux の目標 1 の件数で `recursion_limit` のほかに落ちる 1 件はこれ。

### 7-6 AArch64 と RISC-V 64
- 生成 IR は CPU によらず同じで、直すのは 1 つだけだった。RISC-V 64 の C の呼び出し規約は 32 bit の整数を 64 bit に符号拡張して渡すので、コールバックの
  `i32` の引数と、生成した関数が返す `i32` に `signext` を付ける（`llvm_codegen/int_ext.rs`）。ほかの CPU では付けない。
- Rust の import の中継が `*const i8` を決め打ちしていて、AArch64 でコンパイルできなかった（C の `char` は AArch64 と RISC-V の Linux では符号なし）。
  `std::ffi::c_char` に直した（`rs_loader/codegen.rs`・`gate/` の Rust の 8 件）。
- 仮想マシンは命令を翻訳して走るので、clang が数十倍遅い。`gate/` の試験に使う `.arc` と、目標 1・2 の約 1,700 個のプログラムは、この PC の
  clang（22.1）に作らせて（`scripts/platforms/host_clang.py`）仮想マシンの中で走らせた。仮想マシンの clang（18.1）でも `.arc` を作れることは別に
  確かめた: RISC-V 64 は 252 / 252、AArch64 は 251 / 252（残りの `native_spec_module` は 15 分の制限を超えた。この PC の clang なら作れる）。

### 7-7 外部言語の import
- C++（`cpp-lib`）の中継を clang / GCC で作る（`cpp_bridge/posix_shim.rs`・`ar_config.json` の `"cpp": {"cxx": .., "cxx_flags": ..}`）。C の
  `cpp-dll` は `lib<名前>.so` を探す。
- JS と C#（`cs-proc`）は名前付きパイプでつないでいた。Windows 以外では、自分だけが入れる一時フォルダの Unix ドメイン ソケットを使う。
- C#（`cs-dll`）は `<名前>_native.so` を探す。

### 7-8 Windows AArch64 と macOS（2026-12-26・CI・D-25）
手順は `.github/workflows/platforms.yml`（`platforms-*` のタグを push したときだけ走る）。ログはサインインしないと読めないので、落ちたテストと理由を
`ci_annotate.py` が注釈に出す。4 回目の件数（コミット bcb21d13・7-10 を含む）:

| OS・CPU | `.arc` の作成 | `gate/` | 目標 1 | 目標 2 |
|---|---|---|---|---|
| Windows AArch64 | 252 / 252 | 1,347 / 1,347 | 843 / 844 | 843 / 844 |
| macOS AArch64 | 252 / 252 | 1,347 / 1,347 | 842 / 844 | 843 / 844 |
| macOS x86-64 | 252 / 252 | 1,347 / 1,347 | 842 / 844 | 843 / 844 |
| Linux AArch64 | 252 / 252 | 1,346 / 1,346 | 842 / 844 | 843 / 844 |
| Linux x86-64 | 252 / 252 | 1,346 / 1,346 | 842 / 844 | 843 / 844 |

RISC-V 64 は CI に無く、7-8 と 7-10 のソースでは走らせ直していない（「件数」の表は 7-7 までのソースのもの）。

目標 1・2 で落ちるのは、ほかの OS と同じ `recursion_limit` と `modules.ar`（Windows には無い）だけ。直したもの（2 回目の結果から）:

- **Windows（どの CPU でも）: 1 つの exe のリンクに `synchronization.lib` が要る。** Rust 1.100 からの標準ライブラリが `WaitOnAddress` をこのライブラリから
  取る（1.99 までは自分で import を持っていた）。CI の Rust が新しかったので、目標 2 が全部落ちた。
- **Windows: VC++ の環境の場所。** 決まった場所の一覧に無いとき、`vswhere.exe` に尋ねる。
- **Python を 2 つ以上入れた機械で、実行に使う版と違う Python の site-packages を見ていた**（`import_fs::found_python`）。ビルドに使った版と同じものを先に
  選ぶ。VS Code の拡張には同じ問題が残っていた（起票の番号は #159。master で直した: known_bugs.md の #177）。
- **macOS: mimalloc の v3 は、スレッドごとの値を決まった番号の場所に置く**ので、`arrow` と付属ライブラリの 2 つが互いの値を壊した（付属ライブラリの版が
  0 の並びとして読め、目標 1 が全部落ちた）。macOS だけ v2 にした。
- **C#（`cs-proc`）のホストが無い・起動できないとき、呼び出しが黙って `None` を返していた。** 理由つきの `RuntimeError` にした
  （`gate/ffi/cs_proc_no_host.ar`）。js-proc の同じ誤りも master で直した（起票の番号は #160・known_bugs.md の #178）。
- 試験の側: 作った .NET のホストに .NET の場所（`DOTNET_ROOT`）を渡す（macOS）。CI の Python をレジストリに登録する（Windows）。
- 2 回目の Linux x86-64 で 1 件だけ落ちたのは、複数のスレッドで共有した値の借用の誤りだった（known_bugs.md の #9）。

### 7-9 文書とリリース
- `README.md` に OS と CPU の表・ビルドの手順を書いた。`cross_build.py --package` が、OS と CPU ごとの配る物（`.tar.gz`）を作る（`release` スキル）。

### 7-10 Python を初めて使うときに読む（macOS・2026-12-26）
- 関数は Linux（7-3）と同じ（スロットの中の番地へ飛ぶ入口・`build/py_macho.rs`）。
- データ（`PyExc_*`・型のオブジェクト）は、Linux の「仮の番地」が使えない: macOS のリンカーは、同じファイルで定義した名前なら、番地の表を引く命令を
  番地の計算に直し、止める指定も無い。そこで、名前だけを書いた空のライブラリ（`.tbd`）に弱くリンクする。そのライブラリはどこにも無いので、OS は表に
  0 を入れて起動を続ける。Python を読んだ後に、`dll.rs` が表を名前で引いて書き換える。
- pyo3 は macOS だけ feature `extension-module` にして、`libpython` をリンクさせない。
- Python の探し方: `AR_PYTHON_LIB`・PATH の `python3.12`・python.org と Homebrew の決まった場所・PATH の `python3` / `python`。
- 表を通さない参照（Rust の `static` の初期値）は書き換えられない。今は 1 つも無く、`platform_gate.py` が `dyld_info` で確かめる（`files` と目標 2）。
- この PC での確かめ方（SDK は無い）: Linux の `libpython` の名前から偽の `libpython3.12.dylib` を作り、clang と `ld64.lld` で `arrow` をリンクして、参照の
  一覧を見た（26 個、すべて番地の表の中）。実行は CI。

### ゲート
- `gates_every_time`: 1,346 / 1,346（最終のソースから作った exe）。`standalone_gate`: 上の表（Rust の中継の `c_char` と単体テストを直す前の exe。どちらも
  外部言語が Python だけのプログラムには入らない）。
- `compare_wasm_frontend`: 1,660 / 1,660。`structure_check`: 上限を 8 つ上げて OK（理由は `exceptions.json`）。`stale_doc_refs`・`hash_eq_identity`・`handle_census`: OK。
- Linux の件数は、x86-64 と RISC-V 64 は Rust の中継を直した後の `arrow`、AArch64 は `.arc` と `gate/` が直した後、目標 1・2 が直す前の `arrow`。
- `cargo test`: 1,823 件が通り、`test_real_dxlib_header_structs` だけが落ちる（DxLib のヘッダがこの PC に無い）。`arrow-runtime`・`arrow-launcher`・
  `arrow-standalone` は 14 / 14。
- Linux x86-64 の単体テスト: 1,818 件のうち 3 件が落ちた。どれもテストが Windows の名前や文面を決め打ちしていたので直した（直した後は Windows だけで
  走らせた）。
- 7-8 と 7-10 の後（2026-12-26・Windows x86-64）: `gates_every_time` 1,347 / 1,347、`standalone_gate` は目標 1・2 とも 697 / 698・Python 146 / 146、
  `cargo test` は 1,823 件が通り `test_real_dxlib_header_structs` だけが落ちる、`arrow-runtime`・`arrow-launcher`・`arrow-standalone` は 14 / 14、
  `structure_check`・`stale_doc_refs`: OK。

## 8-1 目標 5 の試験（2026-12-26）

- `scripts/platforms/platform_gate.py` の目標 1・2 を、作る側（`--make <フォルダ> --target <相手>`）と走らせる側（`--made <フォルダ>`）に分けられるように
  した。付けなければ今までどおり、同じ機械で作って走らせる。作る側はどの OS・CPU でもよい（D-28）。
- 受け渡しは `made_programs.py`: 終了コード・表示・できたファイルをフォルダに置く。同じ中身のファイルは 1 つだけ持つ（目標 1 の付属 DLL など）。
  作る側は判定しない。作れなかったものも結果ごと送り、判定は相手の機械で、その機械で作ったときと同じ規則で行う。テストのソースが違えば落とす。
- `vm.py put <CPU> <フォルダ>` が、作ったフォルダを仮想マシンへ写す。

| 確かめたこと | 作った所 | 走らせた所 | 目標 1 | 目標 2 |
|---|---|---|---|---|
| 分けても、分けない試験と同じ規則で通る | Windows x86-64 | 同じ | 39 / 40 | 39 / 40 |
| 同上（Python のテストを含む） | Linux x86-64 | 同じ | 161 / 162 | 161 / 162 |
| 今の `arrow` では通らない | Windows x86-64（`--target linux-x86_64`） | Linux x86-64 | 0 / 40 | - |

- 走らせたのは一部のテスト（`^lang/functions/`。Linux は `^ffi/py` も）。上の 2 行で落ちる 1 件は、どちらも `recursion_limit`（D-6）。
- 3 行目で、今の `arrow` が `--standalone x.ar -o d` の後ろの引数を黙って捨てることが分かった（`src/cli.rs`）。終了コード 0 で Windows 向けができる。8-4 で直す。

## 8-2 相手の OS・CPU を 1 つの値から決める（2026-12-26）

- `src/build_target.rs` の `Target { os, cpu }`。`cli.rs` から `standalone.rs`・`module_compiler.rs`・`linker.rs`・`GenCtx.target` へ渡す。
  `cfg!` で相手を決めるのは `Target::HOST` だけ（D-28 の決まりをファイルの先頭に書いた）。

| 違い | 前 | 今 |
|---|---|---|
| IR の `dllexport`・`cbrt`・RISC-V の `signext` | `cfg!` | `ctx.target`・`export_attr`・`int_ext::for_cpu(ir, target)` |
| clang への指定 | `cfg!` | `Target::clang_flags`。この機械なら何も足さない（前と同じ）。別の相手は `--target=..`・`-fuse-ld=lld` |
| `--standalone-exe` のリンク | `#[cfg]` の定数 | `linker::options(os)`。別の機械から macOS 向けはエラー（8-7） |
| 付属のファイル・exe の名前と拡張子 | `cfg!`・`std::env::consts` | `lib_file`・`static_lib_file`・`exe_file` |
| プログラムの像に書くパスの区切り | 作る側のもの | 相手のもの（`path_text`） |
| C の型の幅・`wchar_t` | `TargetOs::host()` | `cpp_header::build_for(os)`（スレッドごと） |

- 作る側の OS のままにした所: 動いている `arrow` 自身のこと（DLL の読み込み・一時ファイル・`clang` のファイル名）と、外部言語の中継を作る所
  （`rs_loader`・`cpp_bridge`・`cpp_header/config.rs` の既定のライブラリ名）。中継はその言語の道具が作る側の機械向けに作るもので、目標 5 の
  対象（外部言語を使わないものと Python だけのもの）に入らない。
- 開発用の `AR_DUMP_LL_TARGET=<相手>`（`AR_DUMP_LL_ONLY=1` と一緒にだけ使える）で、別の相手向けの IR を書ける。
- `scripts/platforms/target_ir.py`: `gate/` の `.ar` の全部（`_error` を除く 1,200 個）の IR を書き、2 つのフォルダをバイト単位で比べる。
  設定はどの機械でも同じもの（`platform_gate.write_config`）を使う。初めは開発機の `ar_config.json` を写していて、`"os": "windows"` のために
  C のヘッダを読む 24 個が比べられていなかった。

### 確かめたこと

| 比べたもの | 同じ / 比べた数 |
|---|---|
| 変更の前と後の `arrow.exe`（指定なし・`compare_native_ir`） | 324 / 324 |
| Windows で作った Linux x86-64 向け と Linux x86-64 の `arrow` | 1,196 / 1,197 |
| Windows で作った Linux RISC-V 64 向け と Linux RISC-V 64 の `arrow` | 1,187 / 1,187 |
| Windows で作った Linux AArch64 向け と Linux x86-64 向け | 1,197 / 1,197 |
| Windows で作った macOS AArch64 向け と Linux x86-64 向け | 1,197 / 1,197 |
| Windows で作った Windows AArch64 向け と Windows x86-64 向け | 1,197 / 1,197 |

- x86-64 で違う 1 件は `py_numpy_types.ar`。numpy の `.pyi` の版が違うため（この PC は 2.5.4 で `shape` は `_ShapeT_co`、仮想マシンは 1.26.4 で
  `_Shape`）で、相手の OS によるものではない。⇒ Python のモジュールの型は、作る側に入っているパッケージの版で決まる。
- RISC-V 64 で比べていない 10 個は、仮想マシンに numpy と cargo が無いもの。どの機械でも IR が無い 3 個は、静的なエラーを持つ import 先のモジュール。
- AArch64 の 2 つと macOS は、その機械の `arrow` が作る IR とは比べていない（x86-64 との間で違いが無いことだけ）。

### ゲート
- `gates_every_time`: 1,347 / 1,347。`compare_wasm_frontend`: 1,661 / 1,661（VSIX を作り直した）。
- `standalone_gate`: Windows x86-64 は目標 1・2 とも 697 / 698・Python 146 / 146（落ちるのは `recursion_limit` だけ）。Linux x86-64 の `platform_gate` は `.arc` 252 / 252・`gate/` 1,346 / 1,346・目標 1 が 842 / 844・目標 2 が 843 / 844（7-2〜7-10 と同じ）。ほかの OS・CPU では走らせていない（macOS のリンクの指定は、値を変えずに書き直しただけで、CI では確かめていない）。
- `cargo test`: 1,827 件が通り、`test_real_dxlib_header_structs` だけが落ちる（DxLib のヘッダがこの PC に無い）。`arrow-runtime`・`arrow-launcher`・`arrow-standalone` は 14 / 14。
- `structure_check`: 上限を 6 つ上げて OK（引数とフィールドが増えた分・理由は `exceptions.json`）。`stale_doc_refs`: OK。

## 8-3 相手の部品の置き場（2026-12-26）

`--target` は 8-4 から。このタスクでは、相手の部品を置く・探す・照らす所と、部品を作って配る形を作った。

| もの | 場所 |
|---|---|
| この機械の部品 | `arrow` の隣（前と同じ） |
| 相手の部品 | `<arrow のフォルダ>/targets/<相手>/`: 付属 DLL・起動用 exe・静的ライブラリ・出来合いの exe・`lib/`・`third_party/` |
| 探して照らす所 | `src/target_parts.rs`（`TargetParts::find`）。無ければ、足りないファイルと取り方を示すエラー |
| 作る所 | `cross_build.py <相手> --parts <arrow のフォルダ> --package <出力>`。`arrow-<版>-target-<相手>.tar.gz`（約 20 MB・`arrow` のフォルダで展開する）もできる |

### 版の照らし方
- 部品に `arrow-build-id:<識別子>:<版>;` という文字列（印）を入れ、読み込みも実行もせずにファイルから読む（`src/build_id.rs`）。この機械の部品も同じ
  方法にした（前は DLL を読み込むか exe を走らせて尋ねていた）。
- ビルドの識別子は、ターゲットを最後に混ぜる形にした。混ぜる前の値を `arrow` が持つので、相手の部品の識別子を計算できる（`build_id::of_target`）。
- ファイル名の区切りと改行（CR）を揃えてから混ぜる。作る側の OS や git の改行の設定が違っても、同じソースなら同じ識別子になる。
- 起動用 exe はソースの版に頼らないので印が無い。どの OS・CPU のものかだけを見る。

### リンクに要る C のライブラリ（`lib/`）
- 名前とその版だけを書いた `libc.so`・`libm.so`・`libgcc_s.so`・`libld.so`（動的ローダー）を、Ubuntu のライブラリの記号の表から作る
  （`scripts/platforms/target_parts.py`）。プログラムの始まり（`_start`・`__dso_handle`）は自前の `linux_start.c`。実行時は OS の本物を使う（D-26）。
- 本物のファイルを配らないので、glibc（LGPL）と libgcc（GPL と例外条項）のコードは配布物に入らない。
- 名前は `GLIBC_2.34` までに限った。前は `arrow` も部品も glibc 2.39 を要求していた: Rust の標準ライブラリが「あれば使う」形で参照する
  2 つの関数に、Ubuntu 24.04 のライブラリとリンクすると 2.39 の版が付くため。`cross_build.py` は `arrow` と部品のリンクにもこの `lib/` を使う。
  2.34 より新しい版が要る部品ができたら、`cross_build.py` が落ちる。
- 前もっての確かめ: 3 つの CPU 向けのプログラムと `.so` のモジュールが、Windows の clang と lld だけで約 1 秒でリンクでき、要求は `GLIBC_2.34` まで。
  x86-64 と RISC-V 64 の仮想マシンで動いた。AArch64 はリンクだけ。

### ライセンス
- リンクしている Rust のクレートは、MIT・Apache-2.0・BSD-3-Clause・ISC・Unlicense・Zlib・Unicode のどれか。どれも、表示を添えれば配ってよい。
  （ライセンスの文面を読んだ判断で、専門家には確かめていない。）
- これまでのリリースは typeshed の表示しか添えていなかった。`third_party/THIRD_PARTY.txt`（クレートごとの文面）と
  `COPYRIGHT-rust-library.html`（Rust の標準ライブラリ）を、部品・`cross_build.py` の配布物・`release.ps1` の配布先に入れるようにした。すでに配ったものは直していない。
- **Arrow 自身の LICENSE が無い**（計画書の U-16）。

### 確かめたこと
- 識別子: Windows の `arrow` が計算する相手の識別子と、部品の印が同じ（Linux x86-64 `a88fedee…`・RISC-V 64 `1827dcfa…`・AArch64 `80dd4153…`）。
- glibc 2.34（Ubuntu 21.10 のライブラリだけを置いた chroot・x86-64）: `arrow` でのソースの実行と、`--standalone` のプログラムが動いた。
  Ubuntu 24.04 の上で `--standalone-exe` で作ったプログラムは起動できない: その機械の glibc とリンクするので、`GLIBC_2.39`（`libc`）と `GLIBC_2.35`
  （`libm`）を要求する。8-5 で、Linux の上でも部品の `lib/` を使うようにする。

### ゲート
| 走らせた所 | `.arc` | `gate/` | 目標 1 | 目標 2 |
|---|---|---|---|---|
| Windows x86-64（`gates_every_time`・`standalone_gate`） | — | 1,347 / 1,347 | 697 / 698・Python 146 / 146 | 697 / 698・Python 146 / 146 |
| Linux x86-64（全部） | 252 / 252 | 1,346 / 1,346 | 842 / 844 | 843 / 844 |
| Linux AArch64（関数・クラス・Python のテストだけ） | 252 / 252 | 364 / 364 | 243 / 244 | 243 / 244 |
| Linux RISC-V 64（同上） | 251 / 251 | 358 / 364 | 239 / 244 | 239 / 244 |

- Windows・Linux x86-64・AArch64 で落ちるのは、前からの `recursion_limit` と、Windows 以外の目標 1 の `modules.ar` だけ。RISC-V 64 のほかの分（`gate/` の 6 件・目標 1 と 2 の
  4 件ずつ）は、仮想マシンに numpy が無いため。
- AArch64 と RISC-V 64 は命令の翻訳で遅いので、`arrow` のリンクの変更が効く所に絞った（`--only '^(lang/functions/|lang/classes/|ffi/py)'`・clang は
  `host_clang.py`）。Windows AArch64 と macOS では走らせていない（CI は push が要る）。
- 変更の前と後の `arrow.exe` が作る IR: 324 / 324 が同じ（`compare_native_ir`）。
- `cargo test`: 1,831 件が通り、`test_real_dxlib_header_structs` だけが落ちる（DxLib のヘッダがこの PC に無い）。`arrow-runtime`・`arrow-launcher`・`arrow-standalone` は 14 / 14。
- `structure_check`: ディレクトリへの参照の上限を 1 つ上げて OK。`stale_doc_refs`: OK。lexer・parser・型検査・import は触っていないので、VSIX は作り直していない。

## 8-4 `--compile` と `--standalone` の `--target`（2026-12-27）

- 使い方: `arrow --standalone run.ar -o out --target linux-aarch64`（`--compile run.ar --target ..` も）。作る側に要るのは clang・lld と、相手の部品
  （`<arrow のフォルダ>/targets/<相手>/`・8-3）だけ。Windows AArch64 と macOS 向けは「まだ作れない」というエラー（8-6・8-7）。
- 引数の読み取りを `src/cli/build_args.rs` にまとめた。ファイルを作る 6 つのコマンドの全部で、余った引数・知らない指定・2 回書いた指定・コマンドより前に書いた
  引数を、使い方を付けたエラーにする。順序は問わない。前は黙って捨てていた。
- モジュールの `.so` は、clang に `--target`・`-fuse-ld=lld`・`-nostdlib` を渡し、部品の `lib/` の名前だけのライブラリとリンクする（`TargetParts::link_args`）。
  作る側の OS のライブラリは探さない。Linux AArch64 向けには `-mno-outline-atomics` も渡す: 作る側に gcc があると、clang は不可分な操作を gcc の静的ライブラリの
  関数の呼び出しにし、部品の `lib/` には無いため。
- 別の相手向けの `--compile` で機械語を作れなければエラーにし、何も書かない（この機械向けなら、前と同じくソースだけの `.arc` を書く）。
- `ar_config.json` の `"os"` が相手と違うときのエラーに、直し方（相手の OS を書くか、`"os"` を消す）を足した。
- 開発用の `AR_DUMP_LL_TARGET` は無くした。`target_ir.py` は `--compile --target` と `AR_DUMP_LL_ONLY=1` を使う（IR だけなら部品は要らない）。
- Windows から写したファイルには実行の許可が無いので、`chmod +x` が要ることを表示する。

### Arrow のライセンス（D-29・U-16 の答え。利用者 2026-12-27）
- MIT にした。`LICENSE` を置き、クレートと VS Code 拡張の情報にも書いた。`third_party/`（部品・`cross_build.py` の配布物・`release.ps1` の配布先）には
  `LICENSE-arrow.txt` として入れる。

### 目標 5 の試験（目標 1 の形。Windows x86-64 で作り、相手の機械で走らせた）

| 相手 | 作れた数 | 動いた数 | その機械で作ったとき |
|---|---|---|---|
| Linux x86-64 | 843 / 844 | 842 / 844 | 842 / 844 |
| Linux AArch64 | 843 / 844 | 842 / 844 | 842 / 844 |
| Linux RISC-V 64 | 843 / 844 | 842 / 844 | 842 / 844 |

- 作れない 1 件は `modules.ar`、動かない 1 件は `recursion_limit`。どちらも前からのもの。1 つの相手の全部を作るのに 3〜4 分。
- `gate/arc_modules.txt` の 252 個は、3 つの CPU とも `--compile --target` で作れた。要る glibc は x86-64 と AArch64 が 2.29 まで、RISC-V 64 が 2.27。

### ゲート
- `gates_every_time`: 1,347 / 1,347。`compare_native_ir`: 324 / 324 が同じ。`compare_wasm_frontend`: 1,661 / 1,661（エラーの文を変えたので VSIX を作り直した）。
- `standalone_gate`: Windows x86-64 は目標 1・2 とも 697 / 698・Python 146 / 146。Linux x86-64 の `platform_gate`: `.arc` 252 / 252・`gate/` 1,346 / 1,346。
- `cargo test`: 1,833 件が通り、`test_real_dxlib_header_structs` だけが落ちる（DxLib のヘッダがこの PC に無い）。`arrow-runtime`・`arrow-launcher`・`arrow-standalone` は 14 / 14。
- `structure_check`: OK。`stale_doc_refs`: 外部の名前 `__tls_get_addr` を除外の一覧に足して OK。

## 8-5 `--standalone-exe` と `--bundle` の `--target`（2026-12-27）

- 使い方: `arrow --standalone-exe run.ar -o out --target linux-aarch64`。Linux の 3 つの CPU 向けに作れる。作る側に要るものは 8-4 と同じ（clang・lld・相手の部品）。
- リンクするもの: 部品の `lib/start.o`（プログラムの始まり）・`main.ll`・モジュールのオブジェクト・`libarrow_standalone_rt.a`・`lib/` の名前だけのライブラリ
  （`TargetParts::program_link_args`）。
- `--bundle` は、フォルダがどの相手向けかを `standalone.json` の版の識別子から知る（`build_id::target_of_runtime`。識別子は相手ごとに違う・8-3）ので、`--target` は
  書かなくてよい。書いて、フォルダの相手と違えばエラー。別のビルドの arrow が作ったフォルダもエラー。
- `--bundle` も、できたファイル・相手・`chmod +x` の注意を表示する。前は何も表示しなかった。

### Linux の上で Linux 向けに作るとき
- `arrow` の隣に `lib/` があれば、`--compile`・`--standalone`・`--standalone-exe` は、その機械の glibc ではなく `lib/` とリンクする。配る Linux 版
  （`cross_build.py --package`）に `lib/` を入れた。リンカーは clang の既定のまま（GNU ld で確かめた。lld は要らない）。
- `lib/` が無い `arrow`（ソースから `cargo build` しただけのもの）は、前と同じくその機械の glibc とリンクし、その版以降で動く。一部のファイルだけがあればエラー。
- 不可分な操作を命令にする指定（`-mno-outline-atomics`・8-4）は、Linux AArch64 の上で作るときにも付ける。
- 確かめ（x86-64・glibc 2.34 だけを置いた chroot）: Ubuntu 24.04 で作った `--standalone`・`--standalone-exe`・`--bundle` のプログラムと、Windows で作った
  `--standalone-exe` のプログラムが、どれも動いた。要求は `GLIBC_2.34` まで（前の 1 つの exe は `GLIBC_2.39`）。

### 目標 5 の試験（目標 2 の形。Windows x86-64 で作り、相手の機械で走らせた）

| 相手 | 作れた数 | 動いた数 | その機械で作ったとき |
|---|---|---|---|
| Linux x86-64 | 844 / 844 | 843 / 844 | 843 / 844 |
| Linux AArch64 | 844 / 844 | 843 / 844 | 843 / 844（7-6） |
| Linux RISC-V 64 | 844 / 844 | 843 / 844 | 843 / 844（7-6） |

- 動かない 1 件は `recursion_limit`（前から）。1 つの相手の全部を作るのに約 3 分。1 つの exe は約 10 MB。
- ⚠ `--made` だけを走らせるときも、先に `--parts arcs` で `.arc` を作る。無いと、比べる相手の `arrow <テスト>.ar` が落ちる。

### ゲート
- `gates_every_time`: 1,347 / 1,347。`standalone_gate`: Windows x86-64 は目標 1・2 とも 697 / 698・Python 146 / 146。`compare_native_ir`: 324 / 324 が同じ。
- Linux x86-64 の `platform_gate`（その機械で、`lib/` とリンクして作る）: `.arc` 252 / 252・`gate/` 1,346 / 1,346・目標 1 が 842 / 844・目標 2 が 843 / 844（前と同じ）。
- 同じ試験の一部（`--only '^(lang/functions/|lang/classes/|ffi/py)'`・`host_clang.py`）: AArch64 は目標 1・2 とも 243 / 244、RISC-V 64 も目標 1・2 とも 243 / 244。
  `host_clang.py` は、`-L` の `lib/` をこの PC の同じものに読み替えるようにした。3 つの CPU とも、仮想マシンの clang と GNU ld でも 1 つずつ作って動いた。
- `cargo test`: 1,834 件が通り、`test_real_dxlib_header_structs` だけが落ちる（DxLib のヘッダがこの PC に無い）。Linux だけの単体テスト（`lib/` の扱い）は仮想マシンで通った。
  `arrow-runtime`・`arrow-launcher`・`arrow-standalone` は 14 / 14。`structure_check`・`stale_doc_refs`: OK。lexer・parser・型検査・import は触っていない。

## 8-6 Windows 向けの `--target`（2026-12-27）

- 使い方: `arrow --standalone-exe run.ar -o out --target windows-aarch64`（`--standalone`・`--compile` も。`--bundle` はフォルダから知る）。作る側に要るのは
  clang・lld と、相手の部品だけ。**Windows SDK と VC++ は要らない**（部品を作る `cross_build.py` にだけ要る）。
- 相手に `windows-x86_64` も足した。別の機械から Windows x86-64 向けに作るためと、同じ形をこの PC で走らせて確かめるため。

### リンクに要るもの（部品の `lib/`・`scripts/platforms/windows_parts.py`）
| ファイル | 中身 |
|---|---|
| `start.o` | プログラムの始まり（`windows_start.c`）: `mainCRTStartup`・起動のときに呼ぶ関数の表・スレッドごとの変数の表（`_tls_used`） |
| `windows.lib` | OS の DLL 26 個の、関数の名前の表（約 7,400 個・1.7 MB）と、DLL に無い少しの関数（`windows_rt.c`: スタックを広げる `__chkstk`・`atexit` など） |

- 計画では、まず SDK と VC++ のライブラリでリンクする予定だった。先に調べると、静的ライブラリ（`arrow_standalone_rt.lib`）が VC++ から要る静的なコードは上の表の分と
  mimalloc の検査の関数だけだったので、SDK に頼らない形だけを作った。SDK の `.lib` は配らない（名前と DLL の名前だけを読んで作り直す）。
- C ランタイムは OS の UCRT。前は静的に入れていた VC++ の分（`memcpy`・C++ の例外の処理。Rust のパニックが使う）も、UCRT が
  `api-ms-win-crt-private-l1-1-0.dll` の名前で公開しているものを使う。⚠ この名前は Microsoft の SDK の表には無い（mingw-w64 は同じものを使っている）。
- mimalloc は `/GS- /Zc:tlsGuards-` でコンパイルする（`cross_build.py`）。スタックの上書きの検査と、C++ のスレッドごとの変数の初期化の確かめが無くなる。
- モジュールの DLL は、入口（`DllMain`）の無い形（`/NOENTRY`）にした。そのため、番地を持つデータが 1 つも無い小さい DLL には再配置の表が無い。メモリから DLL を読む処理
  （`mem_dll.rs`）がそれを「動かせない」と断っていたので、リンカーが表を捨てた DLL だけを断るように直した。
- この機械向けでも、`arrow` の隣に `lib/` があればそれとリンクする（Linux と同じ・8-5）。配る Windows 版の `arrow` の隣にも置く（下の「配る Windows 版の `arrow` の `lib/`」・D-30）。

### 確かめたこと
| 作った機械 → 走らせた機械 | 作れた数（目標 1・2） | 動いた数（目標 1・2） |
|---|---|---|
| Windows x86-64 → Windows AArch64 | 844 / 844・844 / 844 | 843 / 844・843 / 844（CI・下の表） |
| Windows x86-64 → 同じ機械（`arrow` の隣に `lib/`） | — | 843 / 844・843 / 844（`gate/` は 1,347 / 1,347） |
| Linux x86-64（仮想マシン）→ Windows x86-64（一部の 244 件） | 244 / 244・244 / 244 | 243 / 244・243 / 244 |

- 動かない 1 件は、どれも `recursion_limit`（前から）。
- AArch64 向けにできた exe と DLL は全部 AArch64 用で、頼るのは OS の DLL だけ。`platform_gate.py` は、Windows でも頼る DLL を見るようにした（DEPS）。
- CI は `.github/workflows/made_programs.yml`（`made-*` のタグ）: Windows x86-64 のジョブが作り、Windows AArch64 のジョブが走らせる。相手の側では Rust のビルドをしない。

### ゲート
- `gates_every_time`: 1,347 / 1,347。`standalone_gate`（SDK とリンクする、ふつうの形）: 目標 1・2 とも 697 / 698・Python 146 / 146。`compare_native_ir`: 324 / 324 が同じ。
- Linux x86-64 の仮想マシン（一部の 244 件・その機械で作る）: `.arc` 252 / 252・`gate/` 364 / 364・目標 1・2 とも 243 / 244。Linux の 3 つの CPU の部品も作り直した
  （AArch64 と RISC-V 64 では走らせていない。リンクの指定は前と同じ）。
- `cargo test`: 1,836 件が通り、`test_real_dxlib_header_structs` だけが落ちる（DxLib のヘッダがこの PC に無い）。`arrow-runtime`・`arrow-launcher`・`arrow-standalone` は 14 / 14。
  `structure_check`・`stale_doc_refs`: OK。lexer・parser・型検査・import は触っていない。

### 配る Windows 版の `arrow` の `lib/`（D-30・2026-12-28）
- `release.ps1` が、配布先の `arrow.exe` の隣に `lib/`（`start.o`・`windows.lib`）を作り、静的ライブラリを `/GS- /Zc:tlsGuards-` でビルドする。`cross_build.py --package` の
  Windows のアーカイブにも `lib/` が入る。⇒ 利用者が `--compile`・`--standalone`・`--standalone-exe` に要るのは clang と lld だけ。C / C++ の import の中継 DLL には、今までどおり VC++ が要る。
- ソースから `cargo build` しただけの `arrow` には `lib/` が無く、今までどおり Windows SDK と VC++ とリンクする。
- この機械向けでも `-fuse-ld=lld` を渡す。前は指定が無く、`lib/` があっても clang の既定の `link.exe`（VC++ のもの）を呼んでいた（VC++ の無い PC では落ちる形だった）。
- `windows_parts.check_static_lib`: 静的ライブラリの C のコードが要る名前が `lib/` に無ければ、部品を作る時点で名前を挙げて止まる。
- 確かめたこと: 配る形（この PC）で `.arc` 252 / 252・`gate/` 1,347 / 1,347・目標 1・2 とも 843 / 844。`release_smoke.ps1` も通った。リンカーが `lld-link` だけなのは、clang が
  呼んだ命令の記録（`CC_PRINT_OPTIONS`）で見た。VC++ を入れていない Windows の PC では走らせていない（VC++ の無い Linux の仮想マシンからは作れている）。`release.ps1` の全体は、版を上げないので走らせていない。

### CI（`made_programs.yml`・`made-1` のタグ）
| 回 | コミット | 作れた数（目標 1・2） | Windows AArch64 で動いた数（目標 1・2） | 直したもの |
|---|---|---|---|---|
| 1 | `868adc85` | 839 / 844・0 / 844 | 838 / 844・0 / 844 | 作る側に numpy が無かった（5 件）。CI の VC++ がコンパイルした mimalloc が `lib/` に無い関数を呼び、目標 2 をリンクできなかった → `/forceInterlockedFunctions-` を足した |
| 2 | `5d3b4524` | 844 / 844・844 / 844 | 843 / 844・843 / 844 | なし（落ちるのは `recursion_limit`）。`.arc` は 252 / 252 |

- 2 回目の件数は、その機械で作ったとき（「7-2〜7-10」の表）と同じ。`api-ms-win-crt-private-l1-1-0.dll` の関数は Windows AArch64 にもある。
- 1 回目の足りない名前はログの末尾に出ていなかった。そのため `platform_gate.py` は、リンクの失敗の始めの `error:` の行も出すようにした。
- 2 回目のソースでのゲート（この PC）: `gates_every_time` 1,347 / 1,347。`standalone_gate`（ふつうの形）は目標 1・2 とも 697 / 698・Python 146 / 146。`cargo test` は 1,836 件が通り、
  DxLib のヘッダの 1 件だけが落ちる。`compare_native_ir` は 324 / 324 が同じ。5 つの相手の部品も作り直した（Linux の 3 つは、小さいプログラムを作れることだけを見た。リンクの指定は前と同じ）。

## 8-7 macOS 向けの `--target`（2026-12-28）

- 使い方: `arrow --standalone-exe run.ar -o out --target macos-aarch64`（`macos-x86_64` も。`--standalone`・`--compile` も。`--bundle` はフォルダから知る）。作る側に要るのは
  clang・lld と、相手の部品だけ。**macOS SDK も Mac も要らない**。部品を作る `cross_build.py` にも要らない。

### リンクに要るもの（部品の `lib/`・`scripts/platforms/macos_parts.py`）
| ファイル | 中身 |
|---|---|
| `libSystem.tbd` | OS の C のライブラリの、名前の表（テキスト・約 430 KB）。コードは無い |
| `python_data.tbd` | 静的ライブラリが使う CPython のデータの名前（42 個・7-10 の「どこにも無いライブラリ」）。静的ライブラリの足りない名前から作る |

- プログラムの始まり（`start.o`）は要らない。OS のローダーが `main` を呼ぶ。
- 名前の表の元は Zig 0.16.0 のソースにある `libSystem.tbd`（SDK 26.4 の名前）。名前だけを読んで書き直す。部品を作るときの C のヘッダ（mimalloc に要る）も同じソースから取る。
  CPython の名前は python-build-standalone の `libpython3.12.dylib` から読む。どれもハッシュを照らし、初めの 1 回だけ取る。
- `make_lib` は、静的ライブラリの足りない名前が全部 `libSystem` か CPython のデータにあるかを見て、無ければ名前を挙げて止まる。
- 動く版: AArch64 は macOS 11.0 以降、x86-64 は 10.12 以降（`build_target.rs` の `KNOWN`。Rust の標準ライブラリと同じ）。走らせて確かめたのは CI の macOS 15 だけ。
- **署名**: AArch64 の macOS は、署名の無い実行ファイルと共有ライブラリを動かさない。`ld64.lld` が証明書の要らない署名（ad-hoc）を付ける。署名はファイルの中身のハッシュなので、リンクの後に
  ファイルを変えると動かなくなる。そのため、rustc がリンクの後にデバッグ情報を捨てる処理を止め（`-Cstrip=none`）、リンカーに捨てさせる（`-S`）。
  `macos_parts.check_signature` が、ハッシュを 1 ページずつ照らす。
- ブラウザーなどで受け取ったプログラムは、ad-hoc の署名だけだと、macOS がはじめは開くのを止める。広く配るには、配る人の証明書で署名し直す（README）。
- 配る macOS 版の `arrow` の隣には `lib/` を置かない（Linux・Windows と違う）。macOS の clang はコマンドライン ツールに入っていて、SDK と Apple のリンカーも一緒に入る。
  lld は入っていないので、`lib/` に合わせて lld を使わせると、かえって要るものが増える。
- 直したこと: macOS の共有ライブラリには「自分の名前」が書かれ、指定しないと出力のパスになる。`.arc` の中の機械語に、作った PC の一時フォルダのパスが入っていた（macOS の上で作るときも同じ）。
  決まった名前を指定した（`module_compiler.rs`・`crates/arrow-runtime/build.rs`）。

### 確かめたこと
CI（`made_programs.yml`・`made-2` のタグ）。Windows x86-64 で作り、相手の機械で走らせた:

| 回 | コミット | 相手 | 作れた数（目標 1・2） | 動いた数（目標 1・2） | 直したもの |
|---|---|---|---|---|---|
| 1 | `b5f916e4` | macOS の 2 つ | 部品を作れず | — | Rust の標準ライブラリのオブジェクトに入っている LLVM のビットコードを、それより古い `llvm-nm` が読めずに落ちた → `--no-llvm-bc` |
| 1 | `b5f916e4` | Windows AArch64 | 844 / 844・844 / 844 | 843 / 844・843 / 844 | — |
| 2 | `6c0dda20` | macOS AArch64 | 843 / 844・844 / 844 | 842 / 844・843 / 844 | 作る側のジョブが、作れない `modules.ar` を既知と数えず、失敗の扱いになった（`platform_gate.py`） |
| 2 | `6c0dda20` | macOS x86-64 | 843 / 844・844 / 844 | 842 / 844・843 / 844 | 同上 |
| 2 | `6c0dda20` | Windows AArch64 | 844 / 844・844 / 844 | 843 / 844・843 / 844 | — |
| 3 | `85e46f96` | macOS x86-64 | 843 / 844・844 / 844 | 842 / 844・843 / 844 | なし |
| 3 | `85e46f96` | macOS AArch64 | 843 / 844・844 / 844 | 走っていない | GitHub が機械を割り当てられず、取り消しになった |
| 3 | `85e46f96` | Windows AArch64 | 844 / 844・844 / 844 | 843 / 844・843 / 844 | なし |

- 3 回目に AArch64 の Mac で走っていないので、AArch64 の結果は 2 回目のもの。2 回目との違いは、作る側の集計（`platform_gate.py --make`）だけ。
- 件数は、その機械で作ったとき（「7-2〜7-10」の表）と同じ。落ちるのは `recursion_limit` と、Windows 以外の目標 1 の `modules.ar`（プログラムと `modules/` フォルダが同じ名前になるので、作るときに断る）。
- 走らせた `arrow` も、Windows の上でビルドしたもの（`cross_build.py --package`）: `.arc` は 252 / 252、ビルドしたファイルの検査（`files`）は 4 / 4。`gate/` の全部は走らせていない
  （前に CI で確かめた macOS の `arrow` は、macOS の上でビルドしたもの・7-8）。

### ゲート（Windows x86-64）
- `gates_every_time`: 1,347 / 1,347。`standalone_gate`: 目標 1・2 とも 697 / 698・Python 146 / 146。`compare_native_ir`（基準は 8-6 の exe）: 324 / 324 が同じ。
- `cargo test`: 1,837 件が通り、`test_real_dxlib_header_structs` だけが落ちる（DxLib のヘッダがこの PC に無い）。`arrow-runtime`・`arrow-launcher`・`arrow-standalone` は 14 / 14。
  `structure_check`・`stale_doc_refs`: OK。lexer・parser・型検査・import は触っていない。
- 7 つの相手の部品を作り直し、小さいプログラムをどの相手向けにも作れることを見た（Linux の 3 つでは走らせていない。リンクの指定は前と同じ）。

## 8-8 作る側を増やせることの確かめ（2026-12-28）

- Linux x86-64 の仮想マシン（Ubuntu 24.04・clang 18.1・lld 18.1）で、Linux AArch64 向けに目標 1・2 のプログラムを全部作り、AArch64 の仮想マシンで走らせた。
  `src/` もスクリプトも変えていない。
- 使ったのは配る形のファイルだけ: `arrow-0.14.3-linux-x86_64.tar.gz` と `arrow-0.14.3-target-linux-aarch64.tar.gz` を 1 つのフォルダに展開した。部品は、Windows で作るときに
  使うものとハッシュが同じ（D-28 の「どの機械で作るときも同じもの」）。
- 作る間は、clang と lld のほかの開発道具を隠した（`unshare -m` の中で、gcc・GNU ld・as・`/usr/include`・glibc の `crt*.o` と開発用のファイルを空にし、`PATH` には clang・
  `ld.lld`・Python だけを置いた）。Python は、`import[py]` を使うテストの 143 件に要る（作るときに Python のモジュールの import をたどるため。Windows でも同じ）。

### 件数
| 作った機械 → 走らせた機械 | | 作れた数 | 動いた数 | その機械で作ったとき |
|---|---|---|---|---|
| Linux x86-64 → Linux AArch64 | 目標 1 | 843 / 844 | 842 / 844 | 842 / 844 |
| 同上 | 目標 2 | 844 / 844 | 843 / 844 | 843 / 844 |

- 作れない 1 件は `modules.ar`、動かない 1 件は `recursion_limit`。どちらも前からのもので、Windows で作ったとき（8-4・8-5）とも同じ。
- 比べる相手は、AArch64 の仮想マシンの `arrow <テスト>.ar`。先に `.arc` を 252 / 252 作った。
- 生成 IR（Linux AArch64 向け）は、Windows で作ったものと 1,196 / 1,197 が同じ。違う 1 件は `py_numpy_types.ar` で、numpy の版の違い（8-2 と同じ）。作ったファイルは
  バイト単位では比べていない（clang の版が違う: Windows は 22.1、仮想マシンは 18.1）。

### ほかの相手
- 同じ仮想マシンで、小さいプログラムを `--standalone` と `--standalone-exe` で、Linux RISC-V 64・Windows の 2 つの CPU・macOS の 2 つの CPU 向けにも作れた（走らせていない）。
- 知らない相手（`linux-mips`）と部品が無い相手は、相手の一覧・直し方を示して exit 1。

### 分かったこと（直していない）
- 作る機械そのものに向けて作るとき（`--target` なし、または自分と同じ相手）は、clang の既定のリンカーを使う（8-5）。そのため Linux では GNU ld（binutils）が要り、clang と lld だけだと
  `Executable "ld" doesn't exist!` で落ちる。別の相手に向けて作るときは要らない。
- `--standalone` の起動用のプログラムは、部品から許可ごと写す。部品を Linux で展開すれば実行できるが、Windows で展開してから Linux へ写した部品には実行の許可が無く、できたプログラムにも
  付かない（`chmod +x` の注意も出ない）。`--standalone-exe` は書くときに付けるので、この問題は無い。

### 試験の進め方で踏んだ誤り
- ⚠ 仮想マシンの中の処理の終わりを、`ssh .. "until ! pgrep -f 'platform_gate.py --bin' ..."` で待ってはいけない。`pgrep -f` が、その文字列を引数に持つ自分のシェルを見つけるので終わらない（4 時間
  止まった）。終わったら決まった行をログに書かせ、その行と時間の上限で待つ。
- `.arc` を作っている間に AArch64 の仮想マシンへ `vm.py put` で写すと、3 分で 165 MB しか進まなかった（何もしていないときは 3.5 GB が 8〜12 分）。どちらかが終わってから次を始める。

### ゲート
- `gates_every_time`: 1,347 / 1,347。ソースもスクリプトも変えていないので、`standalone_gate`・`compare_native_ir`・`cargo test` は走らせていない（8-7 の結果のまま）。

## 8-9 文書・禁止の形のテスト・全部のゲート（2026-12-28）

### 直したもの
- **実行の許可**: `--standalone` は、起動用のプログラムと付属の共有ライブラリを写すときに、部品のファイルの許可に頼らず、必ず実行の許可を付ける（`linker::allow_to_run`。`--standalone-exe` と
  `--bundle` が使っていたものを 1 つの関数にした）。Linux x86-64 の仮想マシンで、部品のファイルから実行の許可を外して、自分向け（指定なし）・Linux x86-64・Linux AArch64・macOS AArch64 向けに
  `--standalone`・`--standalone-exe`・`--bundle` で作り、できた 12 個の全部に許可（755）が付いた。x86-64 の 6 個はそのまま走った。
- Windows の上で作ったプログラムには許可を付けられない（Windows のファイルにこの許可が無い）ので、写した先で 1 回だけ `chmod +x` が要る。README と例題に書いた。
- **`syntax_cov.ps1` が落ちていた**: 依存型の文と式（`TagDef`・`Dep`・`7a47557b`・2026-12-23）が `src/syntax_cov.rs` の一覧に足されておらず、`population list is stale` で止まる。8-9 の変更とは関係が
  なく、このゲートは「毎回」ではないので見つかっていなかった。一覧と、テストの中の数（44・33）を直した。

### 禁止の形のテスト（`gate/cli/build_errors.txt`・`scripts/platforms/cli_errors.py`）
- `gate/` のテストは `.ar` を走らせるものなので、コマンドの引数の誤りと、相手の部品が無いことは書けなかった。1 行に「引数 => エラーに入る文」を書く一覧を足し、`arrow` だけを置いた一時フォルダで
  走らせる。exit が 1・エラーは標準エラー出力・標準出力は空・ファイルが増えも変わりもしないことを見る。
- 14 件: 知らない相手 4・相手の部品が無い 3・この機械の部品が無い 2・引数の書き方 5。確かめそのものの負の対照（違う文・exit 0・標準出力への書き込み・ファイルの書き込み）は、どれも見つけた。
- `gates_every_time.ps1`（Windows・約 1 秒）と `platform_gate.py`（部分の名前は `cli`・既定で走る）に入れた。

### 文書
- README: 相手向けに作る例・作る側として試験した機械・Linux で自分向けに作るときの GNU ld・Python を使うプログラムは作る側にも Python 3.12 が要ること。GNU ld は、Ubuntu 24.04 では `clang-18` の
  依存に入っている（`dpkg -s clang-18` の `Depends: .. libc6-dev, binutils`）。
- `docs/grammar/00_overview.md`（`--target` の行）・例題 `examples/apps/one_exe.ar` の先頭・`gate/README.md`・`CLAUDE.md`・スキル `partial-compile` と `release`（配るときは 7 つの相手の部品を全部置く:
  部品が無いときのエラーが、そのファイルの名前を示すため）。

### 件数
| 試験 | Windows x86-64 | Linux x86-64（仮想マシン） |
|---|---|---|
| `gate/` | 1,347 / 1,347 | 1,346 / 1,346（Linux ではないことを見る 1 件を除く） |
| `.arc` | 252 / 252 | 252 / 252 |
| 禁止の形（`cli`） | 14 / 14 | 14 / 14 |
| 目標 1 | 697 / 698・Python 146 / 146 | 842 / 844 |
| 目標 2 | 697 / 698・Python 146 / 146 | 843 / 844 |

- 落ちるのは前と同じ `recursion_limit` と、Linux の目標 1 の `modules.ar`。
- Linux AArch64 と RISC-V 64 の仮想マシンでは、`cli` 14 / 14 と、Windows で作った `one_exe`、（AArch64 だけ）上の実行の許可の確かめで Linux x86-64 の上で作った 3 個を走らせた。`gate/` の全部と目標 1・2 は、
  この 2 つでは走らせていない。
- 7 つの相手の部品と、配る形のファイルを、このソースから作り直した。`examples/apps/one_exe.ar` を Windows から 7 つの相手向けに作れた（`--standalone-exe`）。

### ほかのゲート（Windows x86-64）
- `structure_check`・`stale_doc_refs`・`hash_eq_identity`: OK。`repl_session` 9・`debug_session` 9: 同じ。`compare_tm_grammar`: `SPILL` 0 件・キーワードの一覧が一致。`dependent_types`: 603 / 603。
  `type_obligations`: 退行なし。`tw_stats`: 0 件。`syntax_cov`: 文 43 / 44・式 32 / 33（書いていないのは、対話的なデバッガの `DebugLet`・`DebugVar`）、`NESTED-GAP` 9 件。
- `compare_native_ir`（基準は `b7642cb4` の exe）: 324 / 324 が同じ。
- `check_examples`: 856 件が通り、`interop/event_external_handler` だけが落ちる（`import[rs] libm` のクレートがこの PC に無い）。
- `cargo test -p arrow`: 1,837 件が通り、`test_real_dxlib_header_structs` だけが落ちる（DxLib のヘッダがこの PC に無い）。`arrow-runtime`・`arrow-launcher`・`arrow-standalone` は 14 / 14。
- 単体テスト（`partial_compiler::standalone` の 8 件）は Linux x86-64 の仮想マシンでも通る（Windows の上でビルドして写した）。実行の許可の検査は、そこでだけ走る。
- `standalone_gate`・`compare_native_ir`・`cargo test`・`check_examples` を走らせたあとで、`src/syntax_cov.rs` のテストの 2 行の空白だけを直した。`gates_every_time`・Linux の全部・部品は、直したあとのソースのもの。

### 走らせていないもの
- macOS の 2 つ・Windows AArch64・Linux AArch64・RISC-V 64 での `gate/` の全部と、その機械で作る目標 1・2: 最後に走らせたのはフェーズ 7 のソース（「7-2〜7-10」）。フェーズ 8 では、AArch64 と RISC-V 64 の
  一部（8-3）と、Windows・Linux x86-64 で作ったプログラム（8-4〜8-8）だけ。RISC-V 64 のほかは CI（`platforms.yml`・push が要る）で走らせられる（計画書の U-18）。
- `check_ptr_protocol`: `ar_config.json` の Visual Studio の場所がもう 1 台の PC のもので、この PC では走らない。`bridge/ptr_protocol/` と `PtrProtocolRaw` は触っていない。
- `compare_wasm_frontend`・`compare_import_paths`・`compare_bytecode`・`compare_outputs`・`obj_census`・`gate_fresh_arc`: 見る所（lexer・parser・型検査・import・VM・生成コード）を触っていない。

### 試験の進め方で踏んだ誤り
- ⚠ 裏で待つ処理は、待つ相手が始まったことを先に確かめる。仮想マシンに無いスクリプトを呼んだまま終わりの行を待ち、9 分を無駄にした。
- ⚠ 走っている間に PC がスタンバイに入ると（19:43〜20:02・Windows のイベントログ）、プログラムを作る処理が時間切れになり、目標 2 が 838 / 844 になった。もう一度走らせて 843 / 844（285 秒）。

## master への 2 回目の載せ替え（2026-12-28・利用者の指示）

`full_compile` の 17 個のコミットを、`orign/master`（`e1268ec7`・分かれた所から 76 コミット先）に 1 つずつ載せ直した。並びと分け方は変えていない。最後に、
つなぎ目を直すコミット（`c5ad220b`）を 1 つ足した。`v0_15_0` の版を上げるコミット（`f655a9f1`）は master に無いので、入っていない。

### 合わせたこと
- 衝突は 5 か所: `scripts/structure_check/exceptions.json`（項目ごとに合わせた）・`codebase-map`（作り直した）・`src/partial_compiler/standalone.rs`（master の処理に、相手の引数を足した）・
  `src/syntax_cov.rs`（8-9 と同じ直しが master にもあったので、master のもの）・VSIX（master のもの）。
- `exceptions.json` の上限を 6 つ上げた（相手の OS・CPU の値 `Target` を渡す分が、master の変更と合わさって増えた）。要らなくなった例外 2 件は消した。
- この記録の #159・#160 は、master で直っていた（known_bugs.md の #177・#178）。

### 単独のプログラムの試験で見つけたこと
目標 1・2 に、新しく落ちるものが 2 件出た。どちらも載せ替えのつなぎ目の誤りではない。

| テスト | 原因 | 扱い |
|---|---|---|
| `async/async_deep_values.ar` | 深い再帰。コンパイルした関数ではプロセスが終わる | 仕様（2026-12-27 の決定。`recursion_limit` と同じ） |
| `ffi/py_int_refcount.ar` | 入れ子の関数へ Python のオブジェクトを渡すとき、CPython の参照カウントが 1 少ない。漏れは無い。master だけでも、コンパイルすると起きる | open_bugs.md の #23（2026-12-28 からの番号） |

- `platform_gate.py` は、この 2 件を既知（`KNOWN_COMPILED`）と数える。
- `gate/ffi/cs_dll_no_bridge_error.ar` は、期待するエラーの文に `.dll` が入っていて Linux で落ちたので、OS によらない文にした。

### 確かめ（`c5ad220b`）
- Windows x86-64: `gates_every_time` OK（1,622 / 1,622・`cli` 14 / 14）。`compare_native_ir`（基準は master だけの exe）は 372 のモジュールの全部で同じ。`compare_wasm_frontend` の食い違い 0 件。
  `dependent_types` 614 / 614。`type_obligations` 退行なし。`repl_session` 19・`debug_session` 9・`structure_check`・`stale_doc_refs`・`hash_eq_identity`・`compare_tm_grammar`: OK。
- `standalone_gate`: 目標 1・目標 2 とも 834 / 836・Python 154 / 155（落ちるのは上の表の 2 件と `recursion_limit`）。VM・起動時のソースの処理は 0 件。
- `cargo test -p arrow`: 1,896 件が通り、`test_real_dxlib_header_structs` だけが落ちる（DxLib のヘッダがこの PC に無い）。`arrow-runtime`・`arrow-launcher`・`arrow-standalone`: 14 / 14。
- `check_examples`: 936 件が通り、4 件が落ちる。この PC に pygame（`spider_render`・`spider_solitaire`）と Rust の `libm`（`event_external_handler`・`importation`）が無いため。
- していないこと: `check_ptr_protocol`（`ar_config.json` の Visual Studio の場所が、もう 1 台の PC のもの）。

## 最後のソースの CI（2026-12-28〜29・D-31）

`platforms.yml` は、その機械で `arrow` をビルドして `gate/` の全部と目標 1・2 を走らせる。`made_programs.yml` は、Windows x86-64 で `--target` を使って作ったプログラムを、相手の機械で走らせる。

### その機械でビルドしたもの（`platforms-3`・`c5ad220b`）
| OS・CPU | `.arc` | `gate/` | 禁止の形（`cli`） | 目標 1 | 目標 2 |
|---|---|---|---|---|---|
| Linux x86-64 | 300 / 300 | 1,621 / 1,621 | 14 / 14 | 987 / 991 | 988 / 991 |
| Linux AArch64 | 300 / 300 | 1,621 / 1,621 | 14 / 14 | 987 / 991 | 988 / 991 |
| Windows AArch64 | 300 / 300 | 1,622 / 1,622 | 14 / 14 | 988 / 991 | 988 / 991 |
| macOS AArch64 | 300 / 300 | 1,622 / 1,622 | 14 / 14 | 987 / 991 | 988 / 991 |
| macOS x86-64 | 300 / 300 | 1,622 / 1,622 | 14 / 14 | 987 / 991 | 988 / 991 |

- 落ちるのは既知のものだけ: `recursion_limit`・`async_deep_values`（深い再帰・仕様）・`py_int_refcount`（open_bugs.md の #23・2026-12-28 からの番号）と、Windows 以外の目標 1 の `modules.ar`。
- Linux の `gate/` が 1 件少ないのは、`"os": "linux"` を違う OS として使うテストを飛ばすため。
- RISC-V 64 は CI に機械が無いので、同じソースをこの PC の仮想マシンで走らせた（`host_clang.py`・制限時間 600 秒）: `.arc` 299 / 299、`gate/` 1,594 / 1,594（C# の 27 件と、上の 1 件を除く）、`cli` 14 / 14。
  目標 1・2 は `--only '^(lang/functions/|lang/classes/|ffi/py|async/)'` の 322 件で、どちらも 319 / 322（落ちるのは上の 3 件）。残りの約 670 件は走らせていない。

### Windows x86-64 で作ったプログラム（`made-4`・`made-5`・同じコミット）
| 相手 | 作れた数（目標 1 / 2） | 目標 1 | 目標 2 |
|---|---|---|---|
| Windows AArch64 | 991 / 991・991 / 991 | 988 / 991 | 988 / 991 |
| macOS AArch64 | 990 / 991・991 / 991 | 987 / 991 | 988 / 991 |
| macOS x86-64 | 990 / 991・991 / 991 | 987 / 991 | 988 / 991 |

- 3 つとも、その機械で作ったとき（上の表）と同じ。Windows AArch64 は `made-4` と `made-5`、macOS AArch64 は `made-4`、macOS x86-64 は `made-5` で走った。作れない 1 件は、目標 1 の `modules.ar`。

### CI で踏んだこと
- GitHub が macOS の機械を割り当てず、`cancelled`（`The job was not acquired by Runner of type hosted even after multiple attempts`）で終わることがある（`platforms-2` と `made-5` の AArch64・`made-4` の x86-64）。
  試験は走っていないので、同じコミットに新しい番号のタグを付けて push し直す。
- 1 つ前のソース（載せ替える前の `99c66682`・`platforms-2` と `made-3`）は、Linux の 2 つ・macOS x86-64 が 842 / 844・843 / 844、Windows AArch64 が 843 / 844・843 / 844 で、`gate/` は全部通った（macOS AArch64 は機械が無く、走っていない）。
