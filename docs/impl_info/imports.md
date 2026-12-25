# import の仕組み

## 読み込みはパース時

`parse_import_stmt`（`src/parser/imports/dispatch.rs`）が import 文を読んだ時点で:

1. 探索の規則（`src/module_path.rs`）でファイルを探す（パッケージは `src/parser/imports/packages.rs`）
2. `.ar` / `.arc` は字句解析・構文解析して AST を作る（中の import も同じ手順で再帰的に）。他言語は型の情報（スタブ・ヘッダ・
   アセンブリ）からスタブの AST を作る
3. AST を `Stmt::Import.body` に埋め込み、`module` をファイルごとの名前に書き換え、束縛（`bind`）を決める
4. `import a.b.c` なら、パッケージ `a` / `a.b` を読み込む**束縛しない import 文**（`bind` が `None`）を手前に足す

型検査と実行は `body` を読むだけ（実行時に読むのは、他言語のブリッジ・DLL・Python のモジュールだけ）。

| `Stmt::Import` のフィールド | 内容 |
|---|---|
| `lang` | 言語タグ（`"ar-auto"` / `"ar"` / `"arc"` / `"py"` / `"rs"` / `"cpp-dll"` …）。省略は `"ar-auto"`（`.arc` があれば優先） |
| `module` | Arrow / py はファイルごとに一意な名前、cpp は解決したヘッダのパス、それ以外は書いた綴り |
| `source_module` | `module` が書いた綴りと違うときの、書いた綴り（エディタのスタブの鍵） |
| `body` | モジュールの AST |
| `origin` | 探索の起点（`level` = 先頭のドットの数・`base_dir`・`span`）。実行時の探索もこれを使う |
| `bind` | 束縛する名前と入るモジュール。束縛名はここ 1 か所で決め、実行時・型検査・型レジストリ・展開器が読む |

`Stmt::FromImport` も `body` にモジュール全体の AST を持ち、`names` に `(元の名前, 別名)` を持つ。取り込む名前がサブモジュールなら、
パーサがそれを読み込む文を手前に足す。

## キャッシュと循環

- パーサは `module_cache: HashMap<(String, PathBuf), Vec<Stmt>>`（鍵は正規化した絶対パス）で、同じファイルを 1 回だけパースする。
- `loading: HashSet<PathBuf>` に読み込み中のファイルを入れ、同じファイルが再び来たら循環のエラー。
- 実行時も、モジュールの名前ごとに 1 回だけ本体を実行して名前空間を共有する（`exec/modules.rs` の `exec_module`）。
- `.arc` の埋め込みのソースが隣の `.ar` と違えば、警告を出して `.ar` を使う。

## `[cs-dll]`

- パース時: 管理 DLL（`{Name}.dll`）の ECMA-335 メタデータを読み（`src/parser/cs_assembly/`）、型ごとにスタブのクラスを作って `body` に入れる。
- 実行時: NativeAOT の DLL（`{Name}_native.dll`）を読み込み、スタブのクラスに `__cs_bridge_path__` を付ける。メソッドの呼び出しで
  これを見て、静的メソッド・インスタンスメソッド・コンストラクタをブリッジの export（`[UnmanagedCallersOnly]`）へ送る。
  C# のオブジェクトはハンドルで持つ。
- DLL が `arrow_bridge_set_event_fire` を公開していれば、読み込んだ直後に `ar_event_fire` の関数のポインタを渡す（`cs_dll_runtime.rs`）。

### `[cs-dll]` の ABI

`arrow --gen-cs-exports` が生成する export はこの取り決めに従う。手で書くときも同じにする（型スタブを作る管理 DLL のクラスと、
`[UnmanagedCallersOnly]` の export のクラスを分けて書く）。引数の並べ方は値の種類ではなく**型スタブの宣言**で決まり、全部で 8 スロット
まで（文字列は 2 つ使う）。

| 値 | 引数 | 戻り値 |
|---|---|---|
| `int` / `bool` | `i64` | `i64`（`bool` は 0 以外が真） |
| `float` | `i64` のビット列（`double` ではなく `long` で受ける） | `i64` のビット列 |
| `str` | `(byte* ptr, int len)`（UTF-8・`None` は `(NULL, -1)`） | 末尾に足した `(byte** out_ptr, int* out_len)` に書く。Arrow が `arrow_bridge_free_str` で解放する。null は `out_ptr = NULL` |
| C# のオブジェクト | `i64` のハンドル（`None` は 0） | `i64` のハンドル（null は 0） |
| `byte[]` / list | 文字列と同じ `(byte*, int)`（list はタグつきの JSON） | 末尾の `(byte**, int*)` |
| 数値の配列 | `ArPtrProtocol*`（[ptr_protocol.md](../ptr_protocol.md)） | 末尾の `ArPtrProtocol*` へ書く |
| `IntPtr` | アドレスの `i64`（Arrow では借用の `Ptr[void]`） | 同じ |
| `void` | — | 無視 |

| export | 名前 |
|---|---|
| 静的メソッド / インスタンスメソッド / コンストラクタ | `{Class}_{method}` / `{Class}_inst_{method}` / `{Class}_new_{argc}`（か `{Class}_new`） |
| 文字列の解放 / オブジェクトの解放 | `arrow_bridge_free_str(byte*)` / `arrow_bridge_release(i64)` |
| エラーの引き取り（任意） | `arrow_bridge_take_error(byte**, int*)`。呼ぶたびに Arrow が呼び、文字列があればエラーにする（`TypeError: ` などで始まればその例外） |

- C# の側はオブジェクトを `Dictionary<long, object>` のハンドルの表で持つ（`release` で表から外す）。
- `object`・`long?` などの nullable な値型・`Option[int]` などの `None` を渡す取り決めは無く、呼ぶ前にエラーにする。

## `[cs-proc]` / `[js-proc]` の通信

子プロセスと**改行区切りの JSON**（1 行が UTF-8 の 1 件）で要求と応答をやり取りする。1 つのホストへの要求は 1 つずつ順に送る。

```
cs-proc  要求: {"id":N,"op":"static"|"new"|"inst"|"quit","cls":..,"mth":..,"hnd":..,"args":[..]}
js-proc  要求: {"id":N,"op":"list"|"call"|"quit","module":"a/b","fn":..,"args":[..]}
応答:          {"id":N,"ok":{"t":タグ,"v":値}} | {"id":N,"err":"message"}
```

| タグ | 値 |
|---|---|
| `i` / `f` / `b` / `s` / `n` | int64 / float64 / bool / 文字列 / null |
| `h` | C# のオブジェクトのハンドル（ホストの表の番号） |
| `o` | 戻り値だけ。cs-proc は int64 に入らない整数（10 進の文字列）、js-proc は素のオブジェクト（`dict[str, ..]`） |
| `a` / `u` / `d` / `e` / `y` | js-proc のリスト / タプル / 辞書 / 集合 / バイト列（base64） |
| `x` | js-proc の受け取れない値（関数・`Symbol` など）。Arrow は `TypeError` |

- **cs-proc**: ホストは `ArrowPipeHost`。`new` で `Activator.CreateInstance` し、作ったオブジェクトをハンドルの表に入れて `h` を返す。
  `inst` はハンドルのオブジェクトにリフレクションでメソッドを呼ぶ。知らないタグ・表に無いハンドルは誤り。
- **js-proc**: `node js_bridge.cjs <pipe> <bridge_root>` を起動し、名前付きパイプ（Linux / macOS は、自分だけが入れる一時ディレクトリの Unix ドメイン ソケット）でつなぐ（ホストが `READY` を返す）。
  import のときに `list` でモジュールの関数名を受け取り、関数ごとに `Value::JsProcFn` を名前空間に登録する。
- 戻り値は宣言（`.ars`）の型で読む（JS の数値は宣言で `int` / `float` を決める）。宣言と食い違えば `FfiTypeError`。
