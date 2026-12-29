# インポートシステム

モジュールの呼び出し方は **CPython と同じ**です（2026-10-02）。読み込みの仕組み（パース時に読む・キャッシュ・ブリッジの呼び方と
通信）は [impl_info/imports.md](../impl_info/imports.md)。仕様を決めた経緯は
[implementation_logs/IMPORT_RESOLUTION_PLAN.md](../../implementation_logs/IMPORT_RESOLUTION_PLAN.md)。

---

## 基本構文

```ar
import module.submodule              # 先頭の `module` を束縛する（`module.submodule.f()` と呼ぶ）
import module.submodule as alias     # `alias` に `module.submodule` を束縛する
from module import Name1, Name2
from module import Name as Alias
from . import sibling                # 相対: このファイルのディレクトリのモジュール
from ..pkg import Name               # 相対: 1 つ上のディレクトリの pkg から
import ..pkg.mod as m                # 相対（Arrow の拡張・CPython には無い書き方）
```

- `import` / `from … import` は**モジュールの最上位にだけ**書けます。関数・`if` / `for` などの中では
  `ParseError` です。
- `[lang]` タグは `import` の直後（`import[py] m`）と `from` 文の `import` の直後（`from m import[py] f`）に書きます。

---

## 言語タグ

インポート時に `[lang]` タグで読み込む形式を指定します。

```ar
import[ar]      mod          # .ar ファイルを強制読み込み
import[arc]     mod          # .arc (コンパイル済み) を強制読み込み
import          mod          # 自動選択 (.arc 優先、なければ .ar)
import[py]      numpy as np  # Python のモジュールを CPython（PyO3）で読み込み
import[rs]      regex        # Rust crate を直接読み込み
import[cpp-dll] DxLib.DxLib as dx            # C/C++ DLL を読み込み（ヘッダ DxLib/DxLib.h）
import[cpp-lib] MyLib.MyLib as ml            # C/C++ 静的ライブラリを読み込み
import[cs-dll]  MyLib.MyBridge as my         # .NET NativeAOT DLL を読み込み
import[cs-proc] MyLib.MyService as my        # .NET IPC サブプロセス経由で呼び出し
import[js-proc] out_debug.analysis as ana    # Node.js IPC サブプロセス経由で呼び出し
```

---

## 探索規則（全言語共通）

**どの言語タグでも同じ規則**で探します（`.ar` / `.arc` / py / cpp / cs / js）。
構文解析時の読み込みだけでなく、実行時の探索（`import[py]` の `sys.path`・C# のブリッジ DLL /
ホスト・js-proc の設定）も同じ起点を使います。

| 書き方 | 探す場所 |
|---|---|
| `import a.b` / `from a.b import x` | **エントリのディレクトリ**（CPython の `sys.path[0]`）→ 言語ごとの外部の探索先 |
| `import .a.b` / `from . import x` / `from .m import y` | import 文を書いたファイルのディレクトリ**だけ** |
| `import ..a.b` / `from .. import x` / `from ..m import y` | 1 つ上のディレクトリ**だけ**（ドットが 1 つ増えるごとにさらに 1 つ上） |

- ドット無しの書き方は、**書いたファイルのディレクトリを探しません**（CPython と同じく暗黙の相対
  import はありません）。パッケージの中から同じディレクトリのモジュールを指すときは
  `from . import util` か `import pkg.util` と書きます。
- エントリのディレクトリは、実行したファイル（`arrow main.ar` の `main.ar`）のあるディレクトリです。
  REPL などファイルから読んでいないときはカレントディレクトリです。
- `import a.b.c` は `a/b/c.arc` → `a/b/c.ar` → `a/b/c/__init__.arc` → `a/b/c/__init__.ar` の順に探します（タグ無しの場合）。

**言語ごとの外部の探索先**（ドット無しの書き方のときだけ。ドット付きでは見ません）:

| 言語 | 外部の探索先 |
|---|---|
| `py` | `ar_config.json` の `python.search_paths` → `PYTHONPATH` → `$PYTHONHOME/Lib/site-packages` → Python の標準ライブラリ・ユーザーの site-packages（CPython が使うときだけ）・site-packages |
| `cs-dll` / `cs-proc` | `ar_config.json` の `csharp.lib_paths` |
| `js-proc` | ブリッジ側の解決（`bridge_root`・npm パッケージ・Node.js 組み込み） |
| `.ar` / `.arc` | `std_lib` で始まる import だけ、付属の標準ライブラリ（下の節） |
| `cpp-*` | なし |

**付属の標準ライブラリ `std_lib`**:

```ar
from std_lib.class_tools import default_constructor
```

- `arrow.exe` と同じフォルダの `std_lib/` から読みます。使う側のファイルがどのフォルダ・どのドライブにあってもかまいません。
- エントリのディレクトリに自分の `std_lib`（フォルダか `std_lib.ar`）があれば、**そちらだけ**を見ます（付属のものは隠れます）。
- モジュールの名前と型の名前は、置き場所によらず `std_lib.class_tools` です。相対の書き方（`from ..std_lib.class_tools import ..`）で届いても同じです。
- `--compile` / `--standalone` / `--standalone-exe` でも使えます。出来たプログラムには、使ったモジュールが `modules/std_lib/`（exe なら中）に入ります。
- リポジトリでビルドした `target/release/arrow.exe` などは、リポジトリの `std_lib/` を直接読みます。
- VS Code 拡張は、あなたの `arrow`（設定 `arrow.executablePath`、空なら PATH の `arrow`）のフォルダの `std_lib/` を読みます。探し方は `arrow` を
  走らせたときと同じです。`arrow` が見つからないときは、エディタで `import std_lib…` がエラーになります。

`ar_config.json` は**エントリのディレクトリから祖先へ**遡って最初に見つかったものを使います
（`python.search_paths` / `csharp.lib_paths` / `rust.crates_path` / `javascript`）。
cpp の設定（`cpp.*` と最上位の `"os"`）だけは、**ヘッダのディレクトリから祖先へ**（最後にカレントディレクトリ）見つかった
ものをすべて重ね、近いものがキーごとに勝ちます（ヘッダの隣の `ar_config.json` で上書きできる・`cpp_header::load_cpp_config`）。

どの設定も、上の場所に無ければ最後に **`arrow` のフォルダの `ar_config.json`** を見ます（配布された `arrow` に入っている、全部のスクリプトに効く設定。
cpp ではいちばん遠い層）。`--standalone` などで作ったプログラムは、走らせる機械の `arrow` の設定を見ません（`python.search_paths` で見つけた
モジュールは、作るときにプログラムへ写します）。

> ⚠ 2026-10-02 午前の版では「ドット無しも書いたファイルのディレクトリから探し、エントリの
> ディレクトリは探さない」でしたが、CPython 準拠に改めました。それ以前は「書いたファイルの
> ディレクトリ → エントリのディレクトリ」の順で、サブディレクトリのファイルをエントリにすると
> 上の階層を指す手段がありませんでした。

**型の出所が見つからない import はエラー**です（言語によらず・構文解析のエラー）。
黙って（または警告だけ出して）型なしで続けることはしません。

| 言語 | 型の出所 | 見つからないとき |
|---|---|---|
| `.ar` / `.arc` | ソース・`.ars` | `cannot find module` |
| `py` | `.pyi` / `.py`（無ければ同梱スタブ）。`__init__` の無いディレクトリは名前空間パッケージ | `cannot find its types` — `.pyi` を置く |
| `cpp-dll` / `cpp-lib` | ヘッダ（`.h`） | `cannot read header` |
| `cs-dll` / `cs-proc` | DLL の .NET メタデータ | `cannot find '…dll'` — `csharp.lib_paths` に足す |
| `js-proc` | `.ars`（Node.js 組み込みのモジュールも含め、使う関数を `.ars` に書く） | `cannot find the type stub` |
| `rs` | crate のソース | `crate directory not found` など |

> ⚠ 2026-10-08 より前は `py` / `cpp-*` / `cs-*` / `js-proc` で見つからないと型なしで続けていたため、
> モジュールのメンバーがすべて型の分からないまま通り、間違いが実行時まで分からなかった
> （`implementation_plans/editor_import_resolution_plan.md` 1-2）。

---

## 相対 import

先頭のドットで、import 文を書いたファイルのディレクトリから数えた場所を指します。

```ar
# proj/pkg/sub/leaf.ar
from . import util             # proj/pkg/sub/util.ar
from .util import which        # proj/pkg/sub/util.ar の which
from .. import base            # proj/pkg/base.ar
from ..base import Unit        # proj/pkg/base.ar の Unit
import ..base                  # proj/pkg/base.ar（`base` を束縛・Arrow の拡張）
import ...lib.helper as h      # proj/lib/helper.ar（2 つ上）
```

- `.` が書いたファイルのディレクトリ、ドットが 1 つ増えるごとに 1 つ上です。
  字句解析器は `...` を 1 つのトークンにしますが、ドット 3 つとして数えます。
- `from . import x` の `x` は、このディレクトリのモジュール `x`（`x.ar` など）です。モジュールが無ければ、
  このディレクトリのパッケージ（`__init__.ar`）の中の名前 `x` を取り込みます。
- ドットの後にモジュール名の無い書き方は `from` の形だけです（`import .` は誤り）。
- `import[rs]` はクレート名を取るので、相対の書き方はエラーです。
- **CPython との差（Arrow の拡張）**:
  - `import .x` / `import ..x.y` も書けます（束縛は `import x.y` と同じく先頭の `x`）。
  - 相対 import は**エントリのファイルからも**使え、**エントリのディレクトリより上へも**遡れます
    （CPython ではどちらもエラー）。サブディレクトリのファイルをエントリにして上の階層を読むためです。

```ar
# proj/app/entry.ar をエントリにして実行する
from ..pkg import core         # proj/pkg/core.ar
import ..pkg.wrapper as w      # proj/pkg/wrapper.ar
```

---

## 束縛（`import a.b` は `a`）

CPython と同じく、`as` の無い `import a.b.c` は**先頭の `a`** を束縛します。

```ar
import pkg.sub.mod             # `pkg` を束縛する
print(pkg.sub.mod.f())         # 属性でたどる
print(mod.f())                 # ⛔ name 'mod' is not defined

import pkg.sub.mod as m        # `m` に pkg.sub.mod を束縛する
print(m.f())
```

- `from a.b import x` は `x` を束縛します（`a` / `b` は束縛しません）。
- 外部言語（`cpp-dll` / `cpp-lib` / `cs-dll` / `cs-proc` / `js-proc` / `rs`）のドット区切りは**ファイルの場所**で
  あってパッケージの階層ではないので、束縛は従来どおり**別名か最後の部分**（cpp はヘッダのファイル名）です。

---

## パッケージ

ディレクトリがパッケージです。`__init__.ar` があればそれがパッケージの本体で、無ければ
**空の名前空間パッケージ**です（CPython の namespace package と同じ）。

```
geometry/
├── __init__.ar
├── point.ar
└── vector.ar
```

```ar
import geometry               # geometry/__init__.ar を実行し、`geometry` を束縛
import geometry.point         # geometry/__init__.ar → geometry/point.ar の順に読み込み、`geometry` を束縛
print(geometry.point.Point(1, 2))
from geometry import Vector   # geometry/__init__.ar の中の名前 Vector
from geometry import point    # point が __init__.ar の名前でなければ、サブモジュール geometry/point.ar を読み込む
```

- `import a.b.c` は `a` → `a.b` → `a.b.c` の順に読み込みます。各パッケージの `__init__` は 1 回だけ実行されます。
  パーサは、束縛しない import 文（`bind: None`）を元の文の**手前に**足して連鎖を表します。
- **読み込んだサブモジュールは親パッケージの属性になります**。どのファイルで読み込まれたかに関係ありません
  （CPython の `sys.modules` と同じ）。`import pkg` だけのファイルでも、別のところで `pkg.core` が
  読み込まれていれば `pkg.core` が見えます。
- `from a import b` は、`b` が `a` の名前に無ければ**サブモジュール `a.b` を読み込んで**束縛します。
- パッケージの `__init__.ar` の中から、そのパッケージのサブモジュールを読めます
  （`from . import core` / `from pkg.core import X`）。
  - ⚠ ただし `__init__.ar` の中の `import pkg.core`（`pkg` 自身を束縛する形）は、実行時に
    「パッケージが読み込まれていない」というエラーになります（CPython は初期化途中のパッケージを
    束縛しますが、そこまでは再現していません）。

---

## 名前空間のメンバー

モジュールの名前空間のメンバーは、CPython と同じく次のすべてです。

1. モジュールの最上位で宣言した名前（`let` / `const` / `mut` / `fn` / `class` / `enum` …）
2. **モジュールの中の `import` / `from … import` で束縛した名前（再エクスポート）**
3. 読み込まれたサブモジュール

```ar
# pkg/wrapper.ar
from . import core
from .core import Item
fn wrap(let v: int) -> Item:
    return core.make_item(v)
```

```ar
import pkg.wrapper
print(pkg.wrapper.core.LABEL)        # 再エクスポート（wrapper が import した core）
from pkg.wrapper import Item         # 再エクスポート（wrapper が core から取り込んだ Item）
print(pkg.core.LABEL)                # サブモジュール（wrapper が読み込んだ core は pkg の属性）
```

これらのどれでもない名前は**静的エラー**です（実行まで進めば `AttributeError` / `ImportError` / `NameError`）。

| 書き方 | エラー |
|---|---|
| `m.nothing` | `module 'm' has no member 'nothing'`（`ModuleHasNoMember`） |
| `from m import nothing` | `cannot import 'nothing' from 'm'`（`CannotImportName`） |
| `let t: util.Tag`（`util` を束縛していない） | `type 'util.Tag' belongs to module 'util', which is not imported here; import it to use its types`（`UnimportedModuleType`） |

- モジュールで宣言した型は `モジュール名.型名` の型です（`tags.ar` の `Tag` は `tags.Tag`）。
  注釈には束縛した名前を通して書きます（`import tags as t` → `let x: t.Tag`、`import a.b` → `let x: a.b.Tag`）。
  `from tags import Tag` した `Tag` も同じ型です。再エクスポートで取り込んだ型は、元の宣言の型に解決されます。
- 実行時の型の照合（`x is Tag` / `isinstance(x, Tag)` / `match` の `is Tag:` のアーム / `x mustbe Tag` / `except Tag:`）も、
  名前がそのファイルで**指しているもの**と照らします。クラスは同じクラスか、trait はそれを実装しているか、protocol はその必須メンバーを
  全部持つかです。本体の `Tag` は `tags.Tag` を通しません（known_bugs.md #30。以前は名前の文字列で比べていたので通っていました）。
  名前を変えて import した型（`from tags import Tag as T` の `x is T`）も、モジュールの名前を付けた trait・protocol
  （`x is shapes.Shape`）も同じ規則で、別のモジュールの同じ名前の trait・protocol には当たりません（open_bugs.md の #89。以前は
  名前を変えた型とモジュールの trait・protocol がいつも偽でした）。クラスの名前の表示は修飾しません
  （`type(x)` は `Tag` のまま。`mustbe` のエラーには ``(another class of the same name, defined in module `tags`)`` と添えます）。
  組み込みのクラス（`ValueError` など）は、どのモジュールでも同じクラスです。
  テンプレートは名前だけで書くとどの具体化にも当たり、別名を通しても同じです（`x is t.Box` は `t.Box[int]` にも
  `t.Box[str]` にも真・known_bugs.md #39）。別のモジュールの同じ名前のテンプレートの具体化には当たりません。
- import したテンプレートは、同じファイルのテンプレートと同じ書き方で具体化できます: `t.Box[int](3)`・`t.Box[int].of(3)`
  （`static` / `class_method` の呼び出し）・`let mk = t.Box[int]`（値として）・注釈 `t.Box[str]`・`new_type B: t.Box[int]`。
  `from t import Box` した名前、再エクスポートした名前（`wrapper.Box[int]`）、サブモジュール（`pkg.sub.Cell[int]`）でも同じです
  （open_bugs.md の #81）。
- 型引数に書いた名前は、**書いたファイルの名前**で指すクラスになります。`t.Box[o.Tag]` と、`from o import Tag` した後の `t.Box[Tag]` は同じ
  具体化で、`t` にも `Tag` があっても混ざりません（open_bugs.md の #45）。このファイルのテンプレートに取り込んだ型を渡すとき
  （`Box[Tag]` と `Box[o.Tag]`）も同じです（open_bugs.md の #103）。
  - このファイルで宣言した型も同じです。`t` にも `Tag` があるとき、`t.Box[Tag]` はこのファイルの `Tag` の、`t.Box[t.Tag]` は `t` の `Tag` の
    具体化です（open_bugs.md の #101。以前は `TemplateError` でした）。
  - 外部言語のスタブ（C# / JS / C++ / Rust）の型も渡せます。`import[cs-proc] cs_probe as cp` の `t.Box[cp.Person]` は、`t` にも `Person` が
    あっても C# の `Person` の具体化です（open_bugs.md の #107。以前は `TemplateError` でした）。エラーの文面では `cs_probe.Person`
    （C / C++ はヘッダの名前で `geo.Vec2`）と表示することがあります。
    ⚠ スタブのモジュールと同じ名前のモジュールがほかにあると、書き分けられないので `TemplateError` です。
- **外部言語のスタブの型と、同じ名前の自分の型は、別の型**です（C# / JS / C / C++ / Rust・open_bugs.md の #108・利用者の決定 2026-12-26）。
  `import[cs-proc] cs_probe as cp` の `Person` と、このファイルで宣言した `class Person` があるとき、名前だけの `Person` はこのファイルの、
  `cp.Person` は C# の `Person` です。代入・引数・戻り値で取り違えると静的なエラーになり、`bob is Person` も `cp.Person` のインスタンスには
  偽です（以前は 1 つの型とみなし、`let q: Person = <C# の Person>` が型検査を通って実行時に落ちました）。
  - C の構造体は、フィールドの名前・型・順序が同じクラスとも別の型です。C の関数へは `fp.Pair(1, 2)` のように、ヘッダの構造体のクラスで
    作って渡します（以前は、レイアウトの同じ別のクラスも渡せました）。
  - 複数のスタブに同じ名前のクラスがあるときは、名前だけでは書けません（`cp.Person` / `fp.Person` と書き分けます）。
  - 例: `examples/interop/foreign_same_name.ar`・`foreign_same_name_error.ar`
- 型の表はプログラム全体で 1 つですが、**このファイルが束縛していないモジュールの型名は書けません**
  （CPython でも束縛していない名前は `NameError`）。別名で束縛していれば、使うべき綴りを案内します。
- ⚠ 外部言語のスタブ（cpp / cs / js / rs）では、無いメンバーをエラーにしません。

### グローバル変数の型と属性

import した後も、モジュールのグローバル変数の**型と属性**（`const` / `let` / `mut`）はそのまま分かります。
型は注釈が無くても推論した型です（`let LABEL = "x"` の `g.LABEL` は `str`）。
**書き換えられるかは型ではなく属性で決まります。**

| モジュールでの宣言 | `g.X = ..` | `g.X[0] = ..` / `g.X.f = ..` / `g.X.append(..)` |
|---|---|---|
| `const X` | 静的エラー `cannot assign to const 'g.X'` | 静的エラー `cannot modify the contents of const 'g.X'` |
| `let X` | 静的エラー `cannot assign to immutable variable 'g.X'` | 静的エラー（`let` の中身も書き換えられない） |
| `mut X` | **代入できる**（モジュールの大域そのものを書き換える。モジュールの関数も新しい値を見る） | 書き換えられる |
| 関数・クラス・`import` で束縛した名前 | 静的エラー（付け替えられない） | — |

- `mut` に代入する値は変数の型で検査します（`mut total = 0` に `g.total = "s"` は静的エラー）。
- `from g import X` で取り込んだ名前は、**付け替えられません**（`X = ..` は静的エラー）。
  **中身は元の宣言の属性に従います**: 元が `mut` のリストなら `X.append(..)` でき（モジュールと共有）、
  `let` / `const` ならできません。`int` などの値は import した時点のコピーです（CPython と同じ）。
- VS Code 拡張も CLI と同じ処理で import 先を読むので、同じ型と属性が分かります。

---

## モジュールの同一性

モジュールは**ファイルごとに 1 つ**です。パーサが `module` を、エントリのディレクトリからの相対パスの
名前（`pkg.util` ＝ CPython のモジュール名）に書き換えます。

- 同じファイルは、どの綴りで import しても同じモジュールです（`import util` と、`pkg/` の中の
  `from .. import util` は同じ util.ar）。本体は 1 回だけ実行され、型も同じです。タグが違っても同じです（`import util` と `import[ar] util`）。
- 違うファイルが同じ名前になることはありません（`util.ar` と `pkg/util.ar` は `util` と `pkg.util`）。
  名前を取り合ったら明示エラーです。
- エントリのディレクトリより上のディレクトリは `__parent__` で表します（`__parent__.util`）。型の名前にも
  使われます（`__parent__.util.UTag`）。
- Python の外部の探索先（site-packages など）で見つけたモジュールの名前は、書いた綴りのままです。

---

## import 先の静的なエラー

import した Arrow のモジュール（`.ar` / `.arc`）の本体の静的なエラーは、**import した側のエラーとしても出ます**
（known_bugs.md の #21・2026-11-23）。

- 位置はモジュールのファイルのままです。import の所で止まらず、入口から import をたどって（入れ子の import も）
  **全部**を挙げ、入口の残りのエラーも続けて挙げます。エラーがあれば実行しません。
- 同じモジュールを何か所から import しても、そのエラーは 1 回だけ出ます（検査は 1 回）。
- モジュールの本体は**組み込みの名前だけが見える大域**で検査します。import した側の名前（入口の `let X`）は
  モジュールから見えません（実行時もモジュールの大域は別）。
- VS Code 拡張では、モジュールのエラーはそのモジュールへたどり着く**このファイルの import 文**に出ます
  （文面は `in imported module <file>:<行>:<列>: ..`）。
- ⚠ 外部言語（`[py]` / `[cpp-*]` / `[cs-*]` / `[js-proc]` / `[rs]`）の本体は、そのソースから作ったスタブで、
  Arrow のコードではないので、そのエラーは出しません（テンプレートの具体化のエラーを除く）。

例題は `examples/basics/module_errors_error.ar`。

---

## 1 回だけ読み込む・循環 import

- 同じモジュールは、何度 import しても 1 回だけ読み込み、本体を 1 回だけ実行して名前空間を共有します。
- 読み込み中のモジュールをもう一度読み込もうとしたら（循環 import）エラーです。
- `import a.b.c` は `a` → `a.b` → `a.b.c` の順に読み込みます（CPython と同じ）。パッケージの `__init__` が自分のサブモジュールを取り込み、
  そのサブモジュールが `import a.b.d` のように自分のパッケージの名前を通してほかのサブモジュールを取り込んでも、循環にはなりません。
  このとき `a.b` は読み込み中のパッケージで、`__init__` がまだ定義していない名前を読むと `AttributeError` です。

---

## .ar / .arc 自動選択

`lang = "ar-auto"` (タグなし) のとき:

1. `.arc` ファイルが存在すれば `.arc` を優先
2. なければ `.ar` を読み込む

`.arc` には埋め込みソーステキストが含まれており、実行は通常どおり行われます。
ネイティブコンパイル済み関数は DLL から呼び出されます。
⚠ `.arc` の埋め込みソースが隣の `.ar` と食い違っていたら、警告を出して `.ar` を使います
（`.ar` を直したのに古い `.arc` が使われ続けるのを防ぐため）。

⚠ コンパイル済みのモジュール `a` が別のモジュール `b` の関数を呼ぶとき、`b` の関数の宣言（仮引数・既定値・戻り値の型）を `a` のコンパイルの後で変えると、
警告を出して `a` をコンパイルなしで動かします。`a` を `arrow --compile` し直してください（関数の中身だけの変更なら不要です）。

---

## Python モジュール (`[py]`)

Python のモジュールは **CPython が import して実行します**（PyO3 を介して組み込んだインタープリタ・
`implementation_plans/pandas_import_plan.md` の D-1 / D-6）。Arrow は型スタブ（`.pyi` / `.py` から抽出した宣言）で
型を検査し、境界で値をやり取りします。

```ar
import[py] numpy as np
let arr = np.array([1, 2, 3, 4])
let mean = np.mean(arr)
```

使う Python は、Arrow をビルドした版（今は 3.12・64 bit）です。初めて Python を使うときに次の順で探します
（full_compile_plan.md 3-5）。

1. `python312.dll` を PATH などの既定の場所（プログラムのフォルダ・System32・PATH）。
2. python.org のインストーラーが登録した Python 3.12（PATH に足していなくてよい）。

Linux では `libpython3.12.so.1.0` を、環境変数 `AR_PYTHON_LIB`（あればそのパスだけ）・OS のライブラリの場所・PATH の `python3.12` / `python3` が持つ
共有ライブラリの順に探します（full_compile_plan.md 7-3）。macOS では、環境変数 `AR_PYTHON_LIB`・
PATH の `python3.12`・python.org と Homebrew の決まった場所・PATH の `python3` / `python` の順です（7-10）。

どちらにも無ければ `RuntimeError: this program uses Python (import[py] math), but Python 3.12 was not found: …` になります
（標準ライブラリの型が要る import は、起動前の `cannot find its types …; Python 3.12 was not found …`）。
`arrow --standalone` で作ったプログラムも同じ規則で探します。プログラムの Python のモジュール（入口のフォルダ・
`python.search_paths`・相対の import で見つけたものと、それらが import するもの）はフォルダに写し、Python の標準ライブラリと
site-packages は写しません。`arrow --standalone-exe` で作った exe 1 つのプログラムでは、プログラムの Python のモジュールを exe の
中に入れ、そこから読みます（Python 3.12 そのものは同じ規則で探します）。

⚠ 2026-11-06（pandas_import_plan.md の 3-2）に読み方を 1 つにしました。以前の `import[py]` は Python のソースを Arrow の
文へ変換して Arrow が実行し（C 拡張・標準ライブラリ・動的な仕掛けを扱えなかった）、CPython で実行する読み方は
`import[py]` でした。今は `import[py]` が CPython で実行する読み方で、**`import[py]` は構文解析のエラー**です
（`import[py]` に書き換える・`examples/interop/import_py_int_removed_error.ar`）。

**特徴**:
- `.pyi` スタブファイルがあれば型チェックに使用（探索は上の規則どおり。`.pyi` → `.py`）
  - 注釈は要素型まで Arrow の型にします: `set[tuple[int, int]]`・`dict[str, list[int]]`・`frozenset[str]`（→ `set[str]`）・
    `Optional[T]` / `T | None`（→ `Option[T]`）。戻り値の要素も境界で照合します（宣言に反すれば `FfiTypeError`）。
    Arrow が表せない型（`Callable[...]`・`tuple[int, ...]` の要素）は照合しません
    （`implementation_plans/ffi_value_exchange_plan.md` 7-8。以前は `dict[K, V]` → `dict`・`frozenset[T]` → `Any` と要素型を落としていました）
  - `typing` / `collections.abc` の `Iterable[T]` / `Sequence[T]` / `Mapping[K, V]` / `Iterator[T]` / `Sized` / `SupportsIndex` …は
    Arrow の**組み込みの protocol**（pandas_import_plan.md の 6-8・`examples/interop/py_typing_protocols.ar`・`_error`）。構造で照合
    するので、タプル・`py_list` / `py_dict`・それを満たす Python のオブジェクトを渡せ、要素の型も静的に検査される。型引数を書かない
    `Sequence` は `Sequence[Any]`。抽象クラスを基底に書いた Python のクラス（`class Bag(Sequence)`）は名目でも満たす
    （⚠ 型引数は照合しない）。⚠ 以前は `typing.py` の `class SupportsIndex(Protocol)` をただのクラスとして写したので、
    `def at(i: SupportsIndex)` に `1` を渡すと偽の静的なエラーで、`Sequence[int]` などは `Any`（何も検査しない）だった
  - `class X(Protocol)` / `class X(Protocol[T])` は Arrow の **protocol**（6-9・`examples/interop/py_protocol_classes.ar`・`_error`）。
    構造で照合するので、継承しないオブジェクトも同じメンバーを持てば渡せる。型変数（`TypeVar`）は protocol の型引数（`SupportsRead[str]`）。
    自分を参照する protocol（numpy の `_NestedSequence`）も書ける。名前が `_` で始まるクラス・protocol も型になる（以前は `Any`）。
    ⚠ そのファイル（とたどって足した宣言）に無い名前は型引数ごと `Any`。Python の総称のクラス（`Box[int]`）は型引数を落として
    `Box`（6-11 で扱う）。メンバーの顔ぶれが分からないクラス（よそのファイルを継承する・デコレータの付いたもの）は、protocol の
    照合でも満たすとみなす（メンバーの有無を検査しないのと同じ）
  - **型の別名**（6-10・`examples/interop/py_type_alias.ar`・`_error`）: `X = 型の式`・`X: TypeAlias = 型の式`・`type X[T] = ..`
    （Python 3.12）を読み、注釈の中で展開する。型変数（`_T = TypeVar("_T")`）を持つ別名は型引数を当てはめる（`Couple[str]` は
    `tuple[str, str]`・書かなければ `Any`）。別名を使う別名と、ほかのモジュールから import した別名もたどる（numpy の
    `np.zeros(shape)` の `_ShapeLike` は `Union[SupportsIndex, Sequence[SupportsIndex]]`）。値の代入（`MAX = 10` / `x = f()`）は
    別名ではない。⚠ 以前は別名を読まず、別名を書いた引数・戻り値は `Any` だった
  - **PEP 695 の型引数**（Python 3.12・`def f[T](x: T) -> T` / `class Box[T: (int, str)](Base)`・numpy 2.x の型スタブ）: 型引数は
    関数・メソッドの名前に含めず、注釈の中の型引数は `Any`（`TypeVar` で書いた型変数と同じく、Arrow では検査しない・`mustbe` で
    絞る）。`@overload` の形も同じ名前にそろい、クラスの基底・protocol の型引数も読む（`gate/ffi/py_pep695_generics.ar`・`_error`）。
    ⚠ 以前は `(` の手前までを名前にしていたので、numpy 2.x を import すると型スタブの作り方の都合のエラーが import の行に何千件も
    出ていた（open_bugs.md #2・numpy 1.x の型スタブは `TypeVar` で書くので出なかった）
  - **小文字のクラスと総称のクラス**（6-11・`examples/interop/py_numpy_types.ar`・`_error`）: そのファイルが宣言した小文字のクラス
    （numpy の `ndarray` / `dtype`）も型になり、総称のクラスの注釈（`ndarray[Any, dtype[...]]` / `Box[int]`）は型引数を落とした
    クラスの型（Python の総称のクラスは Arrow のテンプレートではない）。⇒ `np.arange(3)` / `np.zeros(..)` / `a.reshape(..)` は
    `np.ndarray`（以前は `Any`）。境界で Arrow の数になるクラスは境界と同じ型で読む: 長さ（`__len__`）を持たず `__index__` を持つ
    クラス（numpy の `int64` = `signedinteger`）は `int`、`__float__` / `__complex__` / `__int__` だけを持つクラス（`floating`）は `Any`
    （`float64` は Arrow の `float`、`float32` は Python のオブジェクトのまま届く）、長さを持つクラス（`ndarray`）はクラスの型。
    ⚠ 境界（`py_to_tl`）も同じ規則にした: 長さを持つオブジェクトは `__index__` が成功しても int にしない（以前は 0 次元の配列が int になった）。
  - **よそのモジュールのクラスは同じ型**（6-12・`examples/interop/py_home_classes.ar`・`_error`）: 注釈に書いたよそのモジュールの
    クラスは自分の型スタブに写すが、宣言したモジュール（家）のフラグを付け、同じ家のクラスは 1 つの型にする（pandas の
    `df.to_numpy()` は numpy を import していれば `np.ndarray`）。⚠ 以前は写した先のモジュールの別の型になり（`pandas.ndarray`・
    `b.Point`）、混ぜると偽の静的なエラーだった（小文字のクラスはよそから写さず `Any` だった）。エラーの文の型の名前は写した先の
    名前のことがある
- **型を付けるのは注釈・スタブファイル（`.pyi`）があるものと、クラスのコンストラクタの戻り値だけ**。それ以外は `Any`
  （使うには明示のダウンキャストが要る）。注釈の無い関数の戻り値も `Any`（7-27。以前は `return` のリテラルから推し量っていた）
- **関数の引数**（7-30）: 注釈のある引数はその型、注釈の無い引数は `Any`、既定値のある引数は省略できる。引数の数も検査する。
  `*args` / `**kwargs` を持つ関数は引数を検査しない。PEP 484 の数の塔で、`float` と注釈した引数は `int` も受け
  （読むだけの型の中の `float` も: `tuple[float, float]` に `(1, 2)`、`Optional[float]` に `1`。書き換えられる `list[float]` の要素は広げない）、
  `-> float` の関数が `int` を返せば `float` にする。このファイルがクラスとして宣言していない型の名前（`numpy.typing.ArrayLike`
  などの別名・ほかのモジュールのクラス）は `Any`（`examples/interop/py_int_functions.ar`）。⚠ 以前は仮引数を持たず、
  引数の数も型も検査しなかった
- **クラス**（7-27）: `pc.Counter(10)` の型は `pc.Counter`。メソッド（引数と戻り値は注釈どおり、無ければ `Any`）と属性
  （クラス本体の `name: T` / `name = …`、メソッドの中の `self.name: T = …` / `self.name = …`。注釈の無いものは `Any`。
  `@property` も属性）の表で静的に検査し、表に無いメンバーは静的エラー。同じファイルの基底クラスのメンバーも持つ。
  ほかのファイル・ライブラリのクラスを継承するクラスと、デコレータ（`@dataclass` など）の付いたクラスはメンバーの顔ぶれが
  分からないので、書いたメンバーにだけ型を付け、ほかの名前は検査しない。コンストラクタの引数は `__init__` で検査する
  （7-31。`__init__` を書かない派生は同じファイルの基底のものを受け継ぎ、基底が分からないクラスは引数を問わない）。
  `x is pc.Counter` / `x mustbe pc.Counter` は Python の `isinstance` と同じく基底も見る
  （`examples/interop/py_int_classes.ar`）。⚠ 以前はコンストラクタの値が `Any` で、属性もメソッドも使えなかった
  - **型の名前はモジュールで修飾する**（pandas_import_plan.md 3-1）: `test_modules/zoo.py` の `Dog` は
    `test_modules.zoo.Dog` という型で、別のモジュールの `Dog`・メインの `Dog` とは別の型（`import ... as z` の `z.Dog` と
    書ける）。**派生は基底の型で受けられる**（`fn describe(mut a: z.Animal)` に `z.Puppy()`）: 同じファイルの基底は基底の基底
    までたどり、ほかのモジュールの基底（`class Corgi(zoo.Dog)`）はそのモジュールで修飾した名前で継承を持つ（そのモジュールも
    プログラムが import しているときだけたどれる）（`examples/interop/py_module_types.ar`・`_error`）
  - `@classmethod` の `cls` は呼び出しで渡さず、`@staticmethod` と `f = staticmethod(f)` / `g = classmethod(f)` も静的メソッド。
    Python と同じくインスタンスからも呼べる。**入れ子のクラス**は `Tree.Node` の名前の型で、`m.Tree.Node(..)` /
    `t.Leaf(..)` と引ける（`examples/interop/py_nested_class.ar`）。本体に宣言でない文（`if debug: level = 10`）のある
    クラスはメンバーの顔ぶれが分からないので開いておく
  - Arrow の `isinstance(x, m.C)` / `issubclass(m.D, m.C)` / `type(x)` は CPython のクラス・オブジェクトを受ける（CPython の `isinstance` /
    `issubclass` / `type`）（`examples/interop/py_isinstance.ar`・`py_introspect.ar`）
- **import をたどって型を付ける**（`implementation_plans/pandas_import_plan.md` の 1-3）: モジュールが import した名前
  （`from pandas.core.api import DataFrame` のような**再エクスポート**）は定義元の宣言の型、注釈に書いたよそのモジュールの
  クラス（`if TYPE_CHECKING:` の中で import した名前も）はそのクラスの型、ほかのファイルの基底のメンバーは派生のメンバー
  として型が付く。`-> Self` はメソッドを持つクラス（基底から受け継いだものは派生）。`@overload` は、`m.f(..)` と Python のクラスの
  メソッドの呼び出しで CPython の型の検査器と同じく最初に当てはまる形を選ぶ（位置引数の数・キーワードの名前・省略できない引数・
  `Literal[X]` の値・`None`・**引数の型**（6-10。型で当てはまる形が無ければ、数などで当てはまる最初の形で検査してエラーを出す）。`pd.read_csv(path)` は `DataFrame`、`chunksize=..` を渡すと `TextFileReader`・
  `examples/interop/py_overload_methods.ar`・`_error`）。たどれない名前（型の出所の無い
  C 拡張・`from x import *`）は `Any`。`x is m.C` は、`m.C` が CPython のクラスなら CPython の `isinstance` で判定する
  （再エクスポートしたクラスも真）（`examples/interop/py_int_links.ar`・`py_int_links_error.ar`）。⚠ 以前は 1 つのファイルの
  宣言しか読まず、pandas の名前がすべて `Any` だった
- **`.py` の無いモジュール**（`sys`・`itertools`・`zlib` など C で書かれたもの・pandas_import_plan.md の 1-4）は、Arrow が同梱する
  スタブで型を付ける。手で書いた `math` / `time`（戻り値の型つき）と、生成した 84 本（built-in と標準ライブラリの拡張モジュール。
  `stubs/generated/`・`scripts/gen_builtin_py_stubs.ps1`）。生成したもののうち typeshed にある 56 本（`sys`・`zlib`・`itertools` …）は
  typeshed の型で、戻り値も型つき（`sys.getrecursionlimit()` は `int`・1-6。typeshed は Apache License 2.0 で、ライセンスは
  `stubs/generated/LICENSE-typeshed.txt`・VSIX と配布先の `third_party/` にも入る）。typeshed に無い 28 本（`_collections` など）は
  CPython の内省で、引数の名前と数（`__text_signature__`）と大域変数の型だけ・戻り値は `Any`（`mustbe` で確かめる）。import を
  たどる先にもなる（`collections.deque` は `_collections` のオブジェクト）。利用者の `.pyi` が先に読まれる。⚠ 作った CPython（3.12・
  Windows）のもの。Linux だけのモジュール（`posix` など）は `.pyi` を置く（`examples/interop/py_int_builtin_modules.ar`・`_error`）。
  以前は `math` / `time` 以外は `cannot find its types` だった。⚠ typeshed のスタブを同梱するのは `.py` の無いモジュールだけ
  （D-10）。`.py` のあるモジュール（標準ライブラリ・site-packages）は、その `.py` から型を読む
- **大域変数**: 注釈のある大域変数（`count: int = 0`）はその型、注釈の無いものは `Any`。読むたびにモジュールの今の値を読み、
  値は境界で Arrow の値になる（`str` は Arrow の `str`）。`from m import x` は import した時点の値を束縛する（CPython と同じ）
  （`examples/interop/py_int_module_globals.ar`・`_error`）。⚠ 以前は import の時点のコピーを Python のオブジェクトのまま返し、
  モジュールの関数が書き換えた値が見えず、`let s: str = m.label` は実行時の `TypeError` だった
- **属性への代入**（pandas_import_plan.md の 2-9）: `o.x = v` は CPython の `setattr`（`__setattr__`・`@property` の setter・
  pandas の `df.columns = [..]`）。モジュールの大域（`m.count = 5`）も、Python と同じくどれも外から代入できる（Arrow の
  モジュールの「`mut` だけ」の規則は Python のモジュールには無い）。型スタブに型のある属性・大域変数はその型で静的に検査する。
  `__setattr__` の中から見える参照カウントは CPython と同じ（`examples/interop/py_int_attr_assign.ar`・`_error`）。⚠ 以前は
  CPython のオブジェクトへの代入が `cannot set attribute on non-instance`、モジュールの大域への代入が `TypeError` だった
- **真偽と単項演算子**（pandas_import_plan.md の 2-2）: `bool(x)`・`not x`・`and` / `or`・型の分からない値を書いた `if` /
  `while` の条件は CPython の真偽（`__bool__`、無ければ `__len__`、どちらも無ければ真）。`__bool__` が投げた例外（numpy の
  配列の「真偽が曖昧」・bool 以外を返したときの `TypeError`）は Python の例外として届く（2-1）。`-x` / `~x` は CPython の
  `__neg__` / `__invert__`。⚠ `if` / `while` の条件は bool でなければならないのは同じで、型が CPython のクラスと分かる値を
  `if df:` と書くのは静的なエラー（`ConditionNotBool`）。`if bool(df):` と書く（`examples/interop/py_int_truthiness.ar`・`_error`・
  `_runtime_error`）。⚠ 以前は CPython のオブジェクトが常に真で、`-x` / `~x` は `bad operand type`（`TypeError`）だった
- **二項演算子**（known_bugs.md の #8）: 片方が CPython のオブジェクトなら、もう片方を Python へ写して CPython の手順で決める
  （`1 + m` は左の `int.__add__` → 右の `__radd__` → どちらも答えなければ `TypeError: unsupported operand type(s)`。比較も
  左から）。`x in obj` は CPython の `in`（`__contains__`、無ければ要素を回す）。Arrow の容器の `pyobj in xs` / `xs.index(pyobj)`
  は要素を CPython の `==` で比べる（`a == b` が真なら `a in [b]` も真）。容器の**中**の比較（`[a] == [b]`）と辞書のキー・集合の要素も
  CPython の `==` / `hash()`（#17・`examples/interop/py_container_equality.ar`・`_error`。`__hash__` を持たない `py_list` などはキーに
  できない: `TypeError: unhashable type`）。⚠ CPython のオブジェクトと Arrow の値は混ぜて比べない（容器の等値は型まで見る）。`examples/interop/py_reflected_ops.ar`・`_error`。⚠ 以前は右の `__radd__` を直接呼んだので
  `NotImplemented` が値として出てきて、`__radd__` の無いオブジェクトは `AttributeError` だった
- **Arrow の関数を渡す**（pandas_import_plan.md の 2-5・設計は 2.7）: Arrow の関数（`fn`・束縛メソッド・多重定義・
  ネイティブの関数）を Python へ渡すと、Python の呼べるオブジェクト（`arrow.ArrowFunction`・`__name__` は関数名）になる。Python が呼ぶと
  Arrow の本体が走る（`sorted(xs, key=f)`・`map(f, xs)`・`df.apply(f)`・持ち続けて後で呼ぶのも・Python → Arrow → Python の
  入れ子も）。引数・戻り値は境界の変換、キーワード引数も渡る。引数は仮引数の宣言と照らす: クラス・trait・protocol の名前の型も見て
  （`fn f(let d: Dog)` に `Cat` の値を渡すと `FfiTypeError`。protocol は `x is P` と同じ答え）、Python が Arrow のオブジェクトのフィールドへ入れる値も
  同じ（`examples/interop/py_boundary_names.ar`・`_error`）。本体で起きた Arrow の例外は Python の例外（組み込みの例外は
  同じ名前で `args` も、Arrow で定義した例外は `arrow.ArrowError`）。Python が捕まえずに Arrow へ戻った例外は**元の Arrow の
  例外**（`except Boom as e` で捕まり、フィールドもトレースバックも元のまま。呼んだ Python の関数もトレースバックに出る）。作った
  スレッド以外（Python の `threading`）から呼ばれたら Python の `RuntimeError`（`examples/interop/py_int_callbacks.ar`・
  `_runtime_error`）。⚠ 以前は関数も `TypeError`
- **Arrow のインスタンス・クラス・ジェネレータを渡す**（pandas_import_plan.md の 2-6・D-9）: インスタンスは**写さずに共有**する
  （CPython と同じ。同じインスタンスを 2 回渡せば同じオブジェクト・Python から戻せば同じインスタンス・Python が持ち続けても同じオブジェクト）。Python
  からは Arrow のクラスと同じ名前の型（`arrow.ArrowObject` の派生）に見え、属性・メソッドは Arrow のインスタンスを読み、
  `str` / `repr` / `==` / `<` / `hash` は Arrow の意味（`__str__` / `__eq__` … を持てばそれ）。Python が型から引く特殊メソッドは
  **Arrow のクラスが持つものだけ**（`__len__` / `__getitem__` / `__iter__` / `__add__` …。持たない `__iter__` を見せると pandas など
  が「list のようなオブジェクト」と見なすため）。書けるのは呼び出しの引数に `mut` の変数（と式）を渡したときと、書けるオブジェクトから読んだオブジェクト・Arrow
  の関数が Python へ返したオブジェクトだけで、`let` の変数・Python のオブジェクトへの格納・演算子の相手・キャストの要素は**読むだけ**（属性への代入と
  `mut self` のメソッドは Python の `TypeError`）。`private` / `protected` のフィールド・メソッドは、Python から読めず書けず呼べず
  （Python の `AttributeError`・`hasattr` は偽）、`dir` にも出ない。Python のコードはクラスの外なので、Arrow のメソッドの中から
  Python を呼んだときも同じ（open_bugs.md の #24。⚠ 以前は読み書きできた）。クラス・ジェネレータ関数は呼べるオブジェクト（クラスを呼ぶとインスタンス）、ジェネレータは
  Python の反復子。作ったスレッド以外（Python の `threading`）から触ると Python の `RuntimeError`
  （`examples/interop/py_int_arrow_objects.ar`・`py_int_instance_arg_error.ar`）。⚠ インスタンスの list / dict / set のフィールドを Python から
  読むと、ほかの Arrow のコレクションと同じく `TypeError`（フィールドを `py_list` などにする・2-11）。⚠ 以前はインスタンス・クラス・
  ジェネレータは `TypeError` で渡せなかった
- **同一性**（pandas_import_plan.md の D-4・5-1）: CPython のオブジェクトどうしの `===`（Python の `is`）は同じオブジェクトなら真で、
  `__eq__` は呼ばない（`==` は `__eq__`）。片方だけ CPython のオブジェクトなら偽。Arrow の束縛・リストの要素・`mut` の引数を通しても
  同じオブジェクトを指す（`examples/interop/py_int_identity.ar`）。⚠ 以前は `===` が `__eq__` を呼んでいた
- **切り出し・多次元の添字**（pandas_import_plan.md の 2-3）: スライスは Python の `slice`、項を並べた添字は Python の
  タプル（`a[1:, 0]` は `(slice(1, None, None), 0)`）、`...` は Python の `Ellipsis` として渡る（`a[..., 0]`・代入の
  `a[:, 0] = 0` も）。境界は int でなくてよい（`df.loc["b":"d"]`）。`Ellipsis` / `NotImplemented` は CPython の同じ値になる
  （`examples/interop/py_int_slices.ar`・`_error`・`_runtime_error`）。⚠ 以前は CPython のオブジェクトの切り出しが `does not support
  slicing`、スライスを含む添字・`...` は構文のエラーだった
- **`for` で回す**（pandas_import_plan.md の 2-4）: CPython のオブジェクトを `for` で回すと、CPython の `for` と同じく `iter(obj)` の
  反復子から**取り出すたびに 1 つ**取る。生成器の処理とループの本体が交互に進み、`break` すればそれより先は取り出さない
  （無限の生成器も回せる）。途中で投げられた例外は、そこまでの本体を走らせたあとで届く。内包・`list()`・`any()` / `all()`・
  分解も同じ（`examples/interop/py_int_lazy_for.ar`）。⚠ 以前は回す前に全部を取り出していた。⚠ 1 つ取り出すたびに CPython へ
  入るので、1 要素あたり約 0.12 µs かかる（30 万要素の `range` と生成器で実測）
- **list / dict / set**（pandas_import_plan.md の D-12・2-7）: Python とのコレクションのやり取りは組み込みの型 `py_list[T]` /
  `py_dict[K, V]` / `py_set[T]`（中身は CPython の list / dict / set）で行う。Python が返した list / dict / set は**写さずに**
  `py_list` などのまま届き、Python の書き換え（`heapq.heappush(h, 0)`・Python が持ち続けて後で足した要素）が Arrow から見える。
  型スタブの `list[T]` / `dict[K, V]` / `set[T]` は `py_list[T]` などと読む。Arrow の list / dict / set とは**キャスト `=>`** で写す
  （`xs => py_list[int]`・`pl => list[int]`）。キャスト先の型の深さまでコピー（`[[1]] => py_list[py_list[int]]` は中も CPython の
  list・`g => list[py_list[int]]` は外側だけ）、写しながら要素を照合する（違えば `TypeError`）。`py_*` から `py_*` へは写さずに
  照合だけする。操作は Python の意味（添字・切り出し・`len`・`for`・`in`・`+` / `*`・比較・`|` / `&`・表示は `['a']`・メソッドは
  CPython の list / dict / set のものだけ）で、Arrow の list などとは混ぜられない（`pl + [1]` は誤り）。要素に Arrow の list は
  置けない（`py_list[list[int]]` はエラー・`py_list[py_list[int]]` と書く）。Python のオブジェクトなので `mut` で受ける（D-3）。戻り値の
  境界検査は要素まで照合する（`float` には int も入る・PEP 484）（`examples/interop/py_int_collections.ar`・`_error`・
  `_runtime_error`）。**要素は読むたびにも照合する**（2-12）: 共有されるので、受け取ったときに正しくても後で Python が別の型の
  要素を入れうる。添字（`xs[i]` / `d[k]`）・`for` / 内包で取り出した要素・メソッドの戻り値（`xs.pop()`）を宣言の型と照合し、
  違えば `FfiTypeError`（`float` と宣言した所の int は float に寄せる）（`examples/interop/py_int_element_reads.ar`・
  `_runtime_error`）。⚠ ネイティブにコンパイルした関数の中の読みは照合しない。⚠ 以前は Python の
  list / dict / set を Arrow の list などに写していた（Python の書き換えが戻らず、同じオブジェクトでなくなった）
- **numpy の配列**（pandas_import_plan.md の 4-3）: 配列は写さずに Python のオブジェクトのまま届く。Arrow のリストにするときは
  `a => list[float]` と書く。意味は `a.tolist() => list[float]` と同じで（要素の照合もエラーも同じ）、数値のバッファを直接読むので
  要素ごとに Python のオブジェクトを作らない（`tolist()` を通すより 1 桁速い）。2 次元は `list[list[float]]` で、リストの深さは次元の数と
  同じ。`float` には整数の配列も入る。数値のバッファを持つオブジェクト（`array.array` など）と、`tolist()` を持つオブジェクト（pandas の `Series`・
  `float16` の配列など・こちらは `tolist()` を呼ぶ）も同じ書き方。`=> list[T]` のほかの形は無い（`=> dict[..]` は静的なエラー）
  （`examples/interop/py_array_cast.ar`・`_error`）
- **Arrow のコレクションを渡すにはキャストが要る**（D-12・2-11）: Arrow の list / dict / set（とそれを持つ tuple）を**キャスト
  せずに** Python へ渡すのは誤り。**リテラルも同じ**で、`np.array([1, 2, 3] => py_list[int])`・
  `pd.DataFrame({"a": [1, 2]} => py_dict[str, py_list[int]])`・`df[["a", "b"] => py_list[str]]` と書く。対象は関数・メソッド・
  クラスの引数（キーワード引数・`*xs` / `**d` で並べたオブジェクトも）・添字・要素や属性への代入・演算子の相手。型で分かれば静的なエラー
  （`ArrowCollectionToPython`・写す先の型を示す）、分からなければ（`from m import f` した `f(xs)`・Arrow の関数が Python へ返す値）
  実行時の `TypeError`。写して渡すと Python の書き換えが戻らず（`heapq.heappush(h, 0)` の後も `h` は元のまま）、包んで渡すと
  pandas などが壊れる（計画書 6.8）ので、どちらも黙って行わない。`pyobj in xs`（右が Arrow のコレクション）は渡さずに Arrow の
  側で比べる（`examples/interop/py_int_cast_required_error.ar`・`_runtime_error`）。⚠ 例外の `args` は写して渡す（投げたときの値の
  記録・Arrow へ戻れば元の Arrow の例外）。⚠ 以前は深く写して渡していた
- **`async` のタスク**（pandas_import_plan.md の 2-8）: Python のオブジェクトは `mut` の値と同じくタスクと共有する（写さない）。タスクの中の
  Python の操作は GIL で 1 つずつ走る（並列には速くならない・提出のときに警告が出る）。タスクを待つ間（`wait_for_finish`・
  `EventLoop.run`）は GIL を手放すので、Python が呼んだ Arrow の関数の中でタスクを待っても止まらない。Arrow が Python へ渡した包み
  （インスタンス・関数）は作ったスレッドでだけ使え、タスクから触ると Python の `RuntimeError`
  （`examples/async/async_py_objects.ar`）。⚠ 以前は、Python から呼ばれた Arrow の関数の中で Python のオブジェクトを使うタスクを待つと、
  待つ側が GIL を持ったまま止まった
- 実行時は Python インタープリタを呼び出す。このとき import 文の探索先（ドット無しはエントリの
  ディレクトリと `python.search_paths`、相対は起点ディレクトリ）を `sys.path` の先頭に足す
- **Python の `print`**: CPython の `sys.stdout` / `sys.stderr` は改行ごとに書き出す（Arrow の `print` と同じ・出す順が保たれる）。
  改行で終わらない残りはプログラムの終わりに書き出す（pandas_import_plan.md 3-1）。⚠ 以前は出力先がファイル・パイプのとき CPython が
  溜めたまま終わり、Python の `print` が黙って消えた
- `import[py] os.path`（`as` 無し）は CPython と同じく `os` を束縛する
- GIL (Global Interpreter Lock) により並列化は不可
- **CPython から見える参照カウントは、CPython で同じ形を書いたときと同じ**です（`implementation_plans/pandas_import_plan.md` の
  D-5・1-1）。Arrow の束縛・フィールド・要素・評価中の値がそれぞれ参照を 1 つ持ち、メソッド・関数の呼び出しは評価中の参照を
  呼ばれた側へ引き渡します。pandas の連鎖代入の警告（変数への `df["c"] = ..` は出ず、`df["a"][0] = ..` は出る）や
  numpy の `a.resize(n)` は CPython と同じに振る舞います（`examples/interop/py_int_refcount.ar`）。⚠ 以前は Arrow の束縛が
  いくつあっても CPython からは参照 1 つに見え、変数への代入まで連鎖代入の警告が出ていました
- Python のオブジェクトは Arrow の値に変えずにそのまま持つ（下の「値の対応」に挙げたものを除く）

**値の対応**: `int` / `float` / `str` / `bool` / `None` / tuple / `frozenset`（Arrow の set）・
bytes（Python の `bytes` / `bytearray` と、要素が 1 バイトの `memoryview` を Arrow の `bytes` にコピー・5-3。注釈の
`bytearray` / `memoryview` も `bytes` と読む。int32 などの `memoryview` は Python のオブジェクトのまま）は
双方向に変換します。list / dict / set は Python から写さずに `py_list` などのまま受け取り、Arrow の list などを渡すには
`=> py_list[T]` などのキャストが要ります（上の「list / dict / set」）。i64 に入らない Python の `int` と、`Decimal` など `float` 以外の数値は Python のオブジェクトのまま
受け取ります（以前は黙って `float` に変換し精度を失っていました）。Python が投げた**組み込みの例外は同じ名前の Arrow の例外**
（`except ValueError:` / `except LookupError:` で捕まる。`str(e)`・`args`・`OSError` の `errno` も CPython と同じ）、**Python で
定義した例外は CPython のオブジェクトのまま**届き、`except m.Err:` と、継承している組み込みの例外（`except ValueError:`・
`except Exception:`）で捕まります（CPython の `isinstance`。属性は CPython から読む。`raise m.Err(..)` で Arrow から投げられる）。
捕まえなければ CPython のトレースバックと同じ行（`ValueError: bad`・`pkg.MyErr: bad`）で終わります
（pandas_import_plan.md の 2-1・`examples/interop/py_int_exceptions.ar`・`_error`。以前は `ForeignError`（`message` は
`ValueError: bad`）で、`except ValueError:` で捕まりませんでした）。`print(x)` / `str(x)` は CPython の `str(x)`、
`repr(x)` とリストの要素などは `repr(x)` です（以前は常に `repr` でした）。Arrow の値を Python へ渡せない（Arrow のインスタンスなど）のは
`TypeError` です（7-24。以前は呼び出しの種類で決まる例外で、`ValueError` を投げるメソッドが `AttributeError` になっていました）。ただし `-> int` など `int` を宣言した場所に i64 に入らない
`int` が返れば、C / C# / Rust と同じく `OverflowError` です（7-9。以前は `FfiTypeError`）。Arrow の set に入れられない要素を含む
`frozenset` は丸ごと Python のオブジェクトのまま受け取ります。Arrow のクラスのインスタンスは写さずに包んで渡します（上の
「Arrow のインスタンス・クラス・ジェネレータを渡す」）。

**Python のオブジェクトは `mut` で受けます**（`implementation_plans/pandas_import_plan.md` の D-3・1-2）。Python のオブジェクトの
まま届くオブジェクト（インスタンス・関数・配列・大きな整数など）は写さずに参照を共有するので、ほかの参照から中身が変わりえます。
`let` / `const` / `freeze` と、`mut` でない関数の引数では受けられません（`fn f(mut d: pd.DataFrame)` と書く）。型から
Python のクラスのインスタンス（とそれを持つ list など）と分かれば静的なエラー（`ImmutablePythonObject`）、分からなければ
束縛するときに実行時の `TypeError` です。`py_list` / `py_dict` / `py_set` も Python のオブジェクトです。境界で Arrow の値に変わるオブジェクト（`int`・`str`・
`tuple`・`=> list[int]` で写したオブジェクトなど）は `let` で受けられます
（`examples/interop/py_int_mut_binding.ar`・`py_int_mut_binding_error.ar`・`py_int_mut_binding_runtime_error.ar`）。
⚠ ジェネレータ関数の引数だけは例外で、`let` でも Python のオブジェクトを受けられます（`gen` の引数は `mut` にできないため・
pandas_import_plan.md の 2-13・`examples/interop/py_int_generator_params.ar`）。
暗黙の束縛も同じで、`for mut f in ..`・`[.. for mut f in ..]`・`except E as mut e` と書きます（D-11・2-10。外の束縛が `mut`
でも要る。`examples/interop/py_int_implicit_bindings.ar`・`_error`・`_runtime_error`）。`match` は新しい名前を束縛しません。

---
## Rust crate (`[rs]`)

`ar_config.json` で `rust.crates_path` を設定すると Rust crate を直接読み込めます。
`ar_config.json` はエントリのディレクトリから祖先へ遡って探します（見つからなければカレントディレクトリ、次に `arrow` のフォルダ）。
`import[rs]` はクレート名を取るので、相対の書き方（`import[rs] ..x`）はエラーです。

```json
{
  "rust": { "crates_path": "/path/to/registry/src/..." }
}
```

```ar
import[rs] regex as re
let r = re.Regex("\\d+")
```

**対応する Rust 型**:
- `i*`/`u*` → `int`（Arrow の `int` に入らない値・Rust の型に入らない引数は `OverflowError`）
- `f32`/`f64` → `float`
- `bool` → `bool`
- `String`/`&str` → `str`
- `&[u8]` / `Vec<u8>` / `[u8; N]`（戻り値）→ `bytes`（5-4。以前は 16 進の `str`）
- 数値の `Vec<T>`（戻り値）→ 所有の `Ptr[T]`（`Vec<i32>` は `Ptr[int32]`。要素は連続したメモリなので `Ptr` で受け取り、
  `to_list()` で展開する・D-16。最後の参照か `release()` で Rust 側が 1 回だけ解放する）。数値の `&[T]` / `Vec<T>` の引数は
  同じ要素型の `Ptr[T]` か `list`（要素ごとに型と範囲を確かめる。int と float は暗黙に変換しない）
- `Vec<String>` / `Vec<bool>` → `list[str]` / `list[bool]`（要素がそれぞれ別の値なので展開する）。`list[str]` → `Vec<String>` /
  `&[String]` / `&[&str]`
- `Option<T>` → `Option[T]`（`None` か `T`）

クレートの `src/lib.rs` から `pub fn` と `pub struct` を自動検出して中継 DLL を生成します（複数行に折り返した
シグネチャも読みます）。

- 構造体は `pub fn new(..) -> Self` があればそれで作ります。無ければ全フィールドが `pub` のときだけ構造体リテラルで
  作ります。どちらも使えない構造体は Arrow から作れません（構築は静的エラー）が、メソッドの戻り値としては使えます。
- フィールド（`obj.field`）は Rust の値と一致します。`&mut self` のメソッドが書き換えれば反映され、`obj.field = v` と
  代入すれば Rust の値が変わります。`-> Self` を返すメソッドも使えます。
- 今の Arrow から呼べない関数・メソッド（`Vec<String>` などのコレクション・`Option`・タプル・`&mut` の引数・
  ジェネリック・`self` の無い関連関数（`new` 以外）・`self` を消費するメソッド）は、使った箇所が静的エラーになります
  （理由つき）。以前は import のときに黙って消えていました。

---

## C++ DLL / 静的ライブラリ (`[cpp-dll]` / `[cpp-lib]`)

C/C++ ヘッダファイルを型スタブとして読み込みます。

```ar
import[cpp-dll] DxLib.DxLib as dx
import[cpp-lib] .test_modules.vec_math as vm   # 相対（このファイルのディレクトリの test_modules/vec_math.h）
```

`Dir.Name` 形式 → `{探索の起点}/Dir/Name.h` のヘッダを読みます（ドット無しはエントリのディレクトリ、
相対は書いたファイルのディレクトリから数えた場所）。DLL（`cpp-dll`）はヘッダと同じディレクトリの `Name.dll`
（Linux は `Name.so` か `libName.so`、macOS は `Name.dylib` か `libName.dylib`）、静的ライブラリ（`cpp-lib`）は `Name_x64.lib` など
（Linux / macOS は `libName.a` など、ヘッダと同じディレクトリの `.a`）です。
`as` が無いときの束縛名はヘッダのファイル名（`Name`）です。

**値の対応**:
- C の整数型（`char` / `short` / `int` / `long` / `long long` / `intN_t` / `uintN_t` / `size_t` …）は Arrow の `int`
  です。受け取るときは C の型の幅と符号どおりに広げ（Windows の `long` は 4 バイト・下の「OS」）、渡すときは C の型の幅に
  切り詰めます（C の暗黙の変換と同じ）
- `unsigned long long`（`uint64_t` / `size_t`）の 2^63 以上は Arrow の `int` に入らないので `OverflowError` になります
- `bool` は `bool`、`float` / `double` は `float` です
- **生のポインタ**（`implementation_plans/ffi_value_exchange_plan.md` D-7・D-8・D-9・D-13）:

  | C | Arrow |
  |---|---|
  | `char*` / `wchar_t*` の戻り値 | `Option[bytes]`（NUL 終端の借用をコピー。`wchar_t` は UTF-16LE。文字列にするには `b.decode("utf-8")` など） |
  | ほかのポインタの戻り値（`void*`・構造体ポインタ・`int*`） | 借用の `Option[Ptr[T]]`（`void*` は `Ptr[void]`、構造体は `Ptr[構造体名]`、`int*` は `Ptr[int32]`。Arrow は解放しない） |
  | `const char*` の引数 | `bytes` か `None`（NUL を含むと `ValueError`）。**`str` は静的エラー**: ライブラリの文字コードで `s.encode("utf-8")` / `s.encode("cp932")` |
  | `void*` の引数 | どの `Ptr` でも、または `None` |
  | 構造体ポインタの引数 | 正確なレイアウトの構造体は、その構造体のクラスのインスタンス（書き戻しあり）か `Ptr[構造体名]` か `None`。前方宣言だけの構造体は `Ptr[構造体名]` か `None`。`Ptr[…]` の要素に、Arrow で宣言したクラスは書けない |
  | 構造体の値返し | その構造体のクラスのインスタンス（コピー）。正確なレイアウトはバイト列をそのまま写し、ポインタのフィールドは上の規則（`char*` → `bytes`、ほか → `Ptr`、`ArPtrProtocol` → 所有の `Ptr`）。コンストラクタは呼ばない |
  | 構造体の値渡し | その構造体のクラスのインスタンス。ポインタのフィールドも上の規則で組み立てる（`bytes` は呼び出しの間だけのコピー）。書き込み用の `char*` と `wchar_t*`（`const` も）のフィールド・関数ポインタ・入れ子の構造体・`ArPtrProtocol*`・ヘッダが構造体と宣言していない名前へのポインタのフィールドは渡せない |
  | 構造体の配列（`ArPtrProtocol`） | `Ptr[構造体].to_list()` で `list[構造体]`。ポインタのフィールドは値返しと同じ規則（`char*` / `wchar_t*` → `bytes`、ほかのポインタ → 借用の `Ptr`、NULL → `None`・7-14）。`ArPtrProtocol` のフィールドを持つ構造体の配列は TypeError（展開するたびに持ち主が増えるため） |
  | `ArPtrProtocol` の戻り値（値返し） | `Option[Ptr[void]]`（所有なら最後の参照か `release()` で 1 回だけ解放・STATIC は解放しない）。`p mustbe Ptr[int32]` で要素型を照合してから `to_list()` / `to_bytes()` |
  | `ArPtrProtocol`（値・`const` ポインタ・ポインタ）の引数 | `Ptr` か `None`。`ArPtrProtocol*` を受けた関数が解放して `address` を 0 に書き戻すと、その `Ptr` は使えなくなる（`docs/ptr_protocol.md`）。`list` / `bytes` も渡せる（呼び出しの間だけのコピー。要素の型は int → `int64`・float → `float64`・C の構造体 → 構造体名・bytes → `uint8`。`ArPtrProtocol*` へ `mut` の list を渡すと C が書いた中身が書き戻される） |
  | `char*`（書き込み用・出力バッファ）の引数 | `mut` の `bytes`（`bytes(n)` で用意する）。C が書いた中身が同じ長さの `bytes` として変数へ書き戻される |
  | 数値の書き込みポインタ（`int*` / `double*`）の引数 | 名前つきの `mut` 変数（呼び出しの後で書き戻す） |
  | NULL | `None` |

  ⚠ 4-3 より前は `const char*` が `str` を受けて黙って UTF-8 で渡し、ポインタを返す関数・`void*` を受ける関数は使えなかった
  （`examples/interop/cpp_raw_pointers.ar`・`cpp_cstring_arg.ar`）。4-4 から、正確なレイアウトの構造体ポインタと C の文字列・
  `bool` が混ざった関数も呼べる（`cpp_typed_pointers.ar`）。前方宣言だけの構造体（`typedef struct Db Db;`）は、
  型の名前としてだけ使える（Arrow から作ることはできない）
- 数値・`bool` の引数に合わない値（`None`・`str`・`list` …）が届いたら `TypeError` で、C の関数は呼ばれません。静的な
  検査が止めない経路（素の `function` 型を通した呼び出しなど）でも同じです（`examples/interop/cpp_native_arg_check.ar`）。
  `float` → `int` の切り捨てと `bool` → 0 / 1 は C の暗黙の変換のままです。Rust の crate（`[rs]`）も同じです
- **既定値**（7-13）: `int b DEFAULTPARAM( = -1 )`（DxLib の書き方）と C++ の `int b = -1` の既定値は、その引数の型で
  読みます（整数・`TRUE` / `FALSE`・浮動小数・`bool`・ポインタの `NULL`）。既定値を読めた末尾の引数は省略でき、省略した
  引数には宣言した既定値が入ります。既定値がマクロ名や式で読めない引数は省略できません（引数の数の静的エラー・
  `examples/interop/cpp_default_args.ar`）。⚠ 以前は省略を静的エラーにし、実行時は 0 / NULL で埋めていました
- **OS**（7-32）: C の `long` と `wchar_t` の幅は OS で決まる（Windows は 4 / 2 バイト、Linux / macOS は 8 / 4 バイト）。
  `ar_config.json` の最上位の `"os"`（`"windows"` / `"linux"` / `"macos"`）で決め、書いていなければ動いている OS を使う
  （エディタもホストの OS を使うので CLI と同じ型になる）。書いた OS が動いている OS と違えば、その OS の C のライブラリは
  読めないので import のエラー（`examples/interop/cpp_os_mismatch_error.ar`）。設定は祖先のディレクトリから重ねて読むので、
  ヘッダの隣の `ar_config.json` で上書きできる。`wchar_t*` はどの OS でも UTF-16LE の `bytes` で受け取る（UTF-32 の OS では
  符号化し直す）。⚠ 以前は Arrow を作ったときの OS で決めていて、エディタ（wasm）では常に Windows 以外の幅だった
- **システムヘッダの型**（7-13）: `ar_config.json` の `cpp.system_headers`（Windows SDK の `Windows.h` など）から typedef
  （`TCHAR` → `char`・`LONG` → `long`）と構造体の定義を読みます。ヘッダの関数が参照する構造体（`const RECT*` の `RECT`）は
  そこから足します（参照されたものだけ）。`const TCHAR*` の `const` は typedef を通しても残ります
- **構造体のコンストラクタ**（7-31）: `Pair(1, 2)` は全フィールドを宣言順に受け、フィールドの型で静的に検査する
  （`examples/interop/foreign_ctor_args.ar`）。中身の見えない構造体（前方宣言だけ）は作れない（静的エラー）
- **取り込んだヘッダ**（7-28）: `cpp-lib` は `cpp.precompile_macros` があるとき、ヘッダが `#include` する同じ場所のヘッダ
  （DxLib の `DxFunctionWin.h`）の関数・構造体も読みます。型スタブと実行時は同じ関数で集めるので、そうした関数にも型が
  付きます（`examples/interop/cpp_lib_included_header.ar`）。⚠ 以前は実行時だけが読み、型スタブには無かった（型が付かず検査されなかった）
- **中継 DLL に入らなかった関数**（7-28）: cpp-lib の C++ シムのコンパイルで外れた関数（Windows の同名のマクロと衝突する
  `SetWindowText` など）は、呼ぶと理由つきの `RuntimeError` になります（シムを作るまで分からないので静的には検査できない）。
  外すのは、コンパイラのエラーが名指しした名前のうちシムに入れた関数だけです（エラーの文面に出る型名・名前空間は外さない）。
  関数を 1 つも名指ししないエラーは、外しても直らないので import のエラーになります（7-29）
- 配列・文字データ・所有権のあるメモリは `PtrProtocol` で受け渡します（[ptr_protocol.md](../ptr_protocol.md)。
  共有ヘッダ `bridge/ptr_protocol/ar_ptr_protocol.h`）
- 今の Arrow から正しく受け渡せない関数は、使った箇所が理由つきの静的エラーになります（判定は `CFnSig::unsupported_reason`
  の 1 か所・`examples/interop/cpp_unsupported_signature_error.ar`・`cpp_callback_param_error.ar`）:
  `wchar_t*` の引数・`const int*` などの数値の `const` ポインタの引数（値 1 個か配列か分からない）・関数ポインタ（callback）を
  受ける／返す・レイアウトの分からない構造体を値で受け渡す・ヘッダが構造体と宣言していない名前（解決できない typedef）への
  ポインタ・`ArPtrProtocol*` を返す・正確なレイアウトの構造体ポインタと `char*` の出力バッファか構造体の値返しが混ざる など。
  ⚠ `char*` の出力バッファ（4-7）と `ArPtrProtocol` の引数・値返し（4-4・4-5）は上の表のとおり使える。
  ⚠ 関数ポインタの引数（`void (* cb )( void )`）を持つ関数は、以前はヘッダの解析が読めずに黙って捨てていた（7-29。
  名前空間が開いているので静的に通り、実行時に「属性が無い」で落ちた）

**制限**:
- C++ のオーバーロード・テンプレート・名前マングリングは非対応
- 中継のライブラリを作るために `rustc` が、`cpp-lib` には C++ のコンパイラも要ります。Windows は MSVC（`ar_config.json` の `cpp.msvc`・
  `cl_extra_flags`・`link_extra_flags`）、Linux / macOS は PATH の `clang++` / `c++` / `g++`（`cpp.cxx` で名指しでき、`cpp.cxx_flags` で
  フラグを、`cpp.system_libs` で `-l` に続ける名前を足す）を使います

---

## C# の値の対応（`[cs-dll]` / `[cs-proc]` 共通）

型スタブは C# のアセンブリ（`{Name}.dll`）のメタデータから作ります。メソッドの引数・戻り値はその宣言どおりに
受け渡し、宣言に合わない値はエラーにします（黙って `None` や整数にしません）。

| C# の型 | Arrow の型 | 備考 |
|---|---|---|
| `long` / `int` / `short` / `byte` / `ulong` … | `int` | `ulong` の 2^63 以上は `OverflowError` |
| `double` / `float` | `float` | |
| `bool` | `bool` | |
| `string` / `char` | `str` | `char` を渡すときは長さ 1 の `str` |
| `string?` / `Person?` / `long?` | `Option[str]` / `Option[Person]` / `Option[int]` | C# の nullable 注釈を読みます。null は `None` |
| このアセンブリの公開クラス | そのクラス（値は C# のオブジェクト） | `x is Person` / `mustbe Person` で絞り込めます。型の位置では別名つきの `cp.Person` とも書けます（7-6） |
| `object` | `Any` | 中身が数値・文字列ならその値。クラスが分からないオブジェクトは `TypeError` |
| `void` | `None` | |

- `?` の無い参照型（`string` / `Person`）のメソッドが null を返したら `TypeError` です（C# 側の約束違反）。
  nullable 注釈を有効にしていない（`<Nullable>` の無い）アセンブリの参照型も同じ扱いです。
- コレクションと `byte[]` は cs-proc がコピーで運びます（5-2）: 配列・`List<T>` など → `list[T]`、
  `Dictionary<K, V>` → `dict[K, V]`、`HashSet<T>` → `set[T]`、`ValueTuple` → `tuple[…]`、`byte[]` → `bytes`。
  引数は C# のメソッドの引数の型に作り直して渡します。要素が C# のオブジェクトでもかまいません。
  `Task<T>` を返すメソッドは待ってから `T` を返します（cs-proc）。
- cs-dll（同じプロセス・5-5・D-16）: `byte[]` ↔ `bytes`、数値の配列（`int[]` / `double[]` …）→ `Ptr[int32]` などの所有の
  `Ptr`（C# の配列は GC が動かすので、アンマネージドのメモリへ複製して渡す。`to_list()` で展開）。引数は同じ要素型の
  `Ptr` か list（`Union[Ptr[int32], list[int]]`）。`List<T>` / `string[]` / `bool[]` → `list[T]`（境界で展開）、
  `IntPtr` / `nint` ↔ 借用の `Ptr[void]`（0 は None）。dict・set・タプルは cs-dll ではまだ運べません。
- 次の型を受け渡すメソッドは、使った箇所が静的エラーになります: デリゲート・型変数（ジェネリックなメソッド）・
  他のアセンブリの型・インターフェース（cs-dll では dict・set・タプル・入れ子のコレクションも）。
- `ref` / `out` の引数を持つメソッドも静的エラーです（Arrow は書き戻さないので・7-16）。⚠ 以前は型スタブを通り、実行すると
  cs-proc はホストが引数を変換できず（`InvalidCastException`）、cs-dll は「export が無い」エラーでした。
- C# のオブジェクトは、それを作ったブリッジ（同じ DLL / 同じホスト）へだけ渡せます。
- 公開のコンストラクタは型スタブの `__init__`（コンストラクタごとに 1 つ）になり、引数の個数で選んでその型で渡します。
  その個数のコンストラクタが無い呼び出しは静的エラー（7-31。型の見えない経路では実行時の `TypeError`）。

---

## .NET NativeAOT DLL (`[cs-dll]`)

C# の NativeAOT でコンパイルしたネイティブ DLL を Arrow から直接呼び出します。

```ar
import[cs-dll] cs_form_test.FormBridge as forms

# 静的メソッド
let result = forms.FormApp.message_box("タイトル", "メッセージ", 0)

# コンストラクタ → C# オブジェクトハンドル
let tp = forms.TextProcessor("  Hello, World!  ")

# インスタンスメソッド
let upper = tp.ToUpper()

# プロパティアクセス (ゼロ引数インスタンスメソッドとして dispatch)
let ok = tp.Confirmed
```

### 必要なファイル

| ファイル | 役割 |
|----------|------|
| `{Name}.dll` | 管理 DLL (ECMA-335 メタデータ、型スタブ生成用) |
| `{Name}_native.dll` | NativeAOT ネイティブ DLL (実際の実行時呼び出し先) |

### export を生成する（`--gen-cs-exports`）

Arrow が呼ぶ `[UnmanagedCallersOnly]` の中継関数（export）は、管理 DLL のメタデータから生成できます
（`implementation_plans/ffi_value_exchange_plan.md` 5-1）。型スタブと同じ読み方で作るので、Arrow が呼ぶ名前と型の
export だけが並びます。

```bash
dotnet build {Name}.csproj -r win-x64 -c Release -p:ArrowGenerated=false     # 1 回目（生成物を除く）
arrow --gen-cs-exports bin/Release/net8.0/win-x64/{Name}.dll -o ArrowExports.g.cs
dotnet publish {Name}.csproj -r win-x64 -c Release --self-contained          # NativeAOT（生成物を含む）
```

1 回目のビルドは、古い生成物が消えたメソッドを呼んでいても通るように `ArrowExports.g.cs` を外します:

```xml
<ItemGroup Condition="'$(ArrowGenerated)' == 'false'">
  <Compile Remove="ArrowExports.g.cs" />
</ItemGroup>
```

一式は `examples/interop/cs_interop_test/build_bridge.ps1`。生成した export は次のことをします:

- C# の例外を捕まえて Arrow の `ForeignError` にする（`ForeignError: System.DivideByZeroException: …`・`except ForeignError` で
  捕まえられる。7-4）。⚠ 手書きの export が例外を漏らすとプロセスごと落ちます
- 整数を C# の型の幅で確かめる（`int` へ 2^31 を渡すと `OverflowError`・`ulong` の戻り値の 2^63 以上も `OverflowError`）。
  `char` は 1 文字の `str`（UTF-16 の 1 単位でなければ `ValueError`）、`Task<T>` は待ってから `T` を返す
- 作れないメンバー（型スタブが未対応としたもの・`object` の引数・`ref` / `out`・ジェネリック・演算子）は作らず、
  理由をコメントで残す（Arrow から呼ぶと「export が無い」エラー）
- 数値の配列を受け渡すメソッドがあれば、`bridge/ptr_protocol/ArPtrProtocol.cs` をプロジェクトに入れる
  （`<Compile Include="…\bridge\ptr_protocol\ArPtrProtocol.cs" Link="ArPtrProtocol.cs" />`・5-5）。list は 5-2 と同じ
  タグつきの JSON を文字列で受け渡す（`Utf8JsonWriter` / `JsonDocument` なので NativeAOT でも動く）

生成したクラスは `internal` なので型スタブには出ません。`[UnmanagedCallersOnly]` の付いたメソッド（手書きの export）も
型スタブに出しません。

管理 DLL (`{Name}.dll`) は探索の起点（ドット無しはエントリのディレクトリ、相対は書いたファイルから数えた場所）の
`path/to/{Name}.dll` → `{Name}.dll` → `{Name}/{Name}.dll`（単一セグメントのとき）の順に探し、ドット無しの書き方なら
最後に `ar_config.json` の `csharp.lib_paths` を探します。
ネイティブ DLL (`{Name}_native.dll`・Linux は `.so`・macOS は `.dylib`) は実行時に、同じ探索の起点（ドット無しなら `python.search_paths` も）の
`path/to/{Name}_native.dll` → `{Name}_native.dll` の順に探します。見つからない・読み込めないときは `ImportError` です。

### export を手で書く場合

生成せずに export を手で書くときの取り決め（引数と戻り値の渡し方・export の名前・ハンドルの表・文字列の解放）は
[impl_info/imports.md](../impl_info/imports.md) の「`[cs-dll]` の ABI」にあります。

### プロジェクト設定 (`.csproj`)

```xml
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Library</OutputType>
    <TargetFramework>net8.0-windows</TargetFramework>
    <AllowUnsafeBlocks>true</AllowUnsafeBlocks>
    <PublishAot>true</PublishAot>
  </PropertyGroup>
</Project>
```

ビルド:

```bash
dotnet publish -r win-x64 -c Release --self-contained
# 出力: bin/Release/net8.0-windows/win-x64/publish/{Name}.dll  (NativeAOT)
#        bin/Release/net8.0-windows/win-x64/{Name}.dll          (管理 DLL)
```

### WinForms の例

```ar
import[cs-dll] cs_form_test.FormBridge as forms

# MessageBox (ブロッキング)
let r = forms.FormApp.message_box("タイトル", "内容", 2)  # 2=YesNo
if r == 1:
    print("Yes が押されました")

# 入力ダイアログ → 文字列ハンドル → 文字列取得
let h = forms.FormApp.input_box("入力", "名前を入力してください:")
if h != 0:
    let name = forms.FormApp.get_str(h)
    forms.FormApp.release(h)
    print("入力:", name)

# TODO マネージャー
let todo_h = forms.FormApp.show_todo("タスク管理")
let n = forms.FormApp.todo_count(todo_h)
mut i = 0
while i < n:
    print("-", forms.FormApp.todo_get(todo_h, i))
    i += 1
forms.FormApp.release(todo_h)
```

---

## .NET IPC サブプロセス (`[cs-proc]`)

`import[cs-proc]` は通常の .NET アプリ（NativeAOT 不要）を子プロセスとして起動し、**名前付きパイプ**（Linux / macOS は Unix ドメイン ソケット）経由で JSON-RPC を行います。

```ar
import[cs-proc] cs_proc_test as svc

# 静的メソッド
let sum = svc.Calculator.add(10, 25)
print(sum)                            # 35

# コンストラクタ + インスタンスメソッド
let calc = svc.Calculator(100)
let v = calc.increment(50)
print(v)                              # 150
print(calc.get_formatted())          # "Value: 150"

# TextProcessor
let tp = svc.TextProcessor("Hello Arrow")
print(tp.to_upper())                 # "HELLO ARROW"
print(tp.word_count())               # 2
```

### cs-dll との比較

| | `cs-dll` | `cs-proc` |
|--|----------|-----------|
| C# コンパイル | NativeAOT 必須 | 通常 .NET (net8.0 等) |
| 呼び出しオーバーヘッド | 低 (DLL 直接) | 中 (名前付きパイプ IPC) |
| 安全なコード | unsafe 必須 | 不要 |
| WinForms / GUI | STA 手動管理 | 子プロセス内で自由 |

### 必要なファイル

| ファイル | 役割 |
|----------|------|
| `{Name}.dll` | 管理 DLL (ECMA-335 メタデータ → 型スタブ生成) |
| `{Name}_proc.exe` または `{Name}.exe`（Linux / macOS は拡張子なし） | 子プロセスホスト (IPC ループ) |
| `{Name}.runtimeconfig.json` | .NET ランタイム設定 |

Arrow とホストの通信の約束は [impl_info/imports.md](../impl_info/imports.md) の「`[cs-proc]` / `[js-proc]` の通信」。
戻り値は宣言された型で読みます（「C# の値の対応」）。

### C# ホストの作成

`ArrowPipeHost` クラスを使ってホストを実装します：

```csharp
// Services.cs — public クラスのみが Arrow に公開される
public class Calculator
{
    private long _value;
    public Calculator(long initial = 0) => _value = initial;

    public static long add(long a, long b) => a + b;
    public long increment(long n) { _value += n; return _value; }
    public string get_formatted() => $"Value: {_value}";
}

// Program.cs — エントリポイント
var host = new ArrowPipeHost(typeof(Calculator).Assembly);
host.Run(args);  // args[0] = 名前付きパイプ名
```

- `ArrowPipeHost` はリフレクションでメソッドを dispatch する汎用クラス
- `public` クラス/メソッドのみ Arrow に公開される（ECMA-335 パーサーがフィルタ）
- `ArrowPipeHost` 自体は `internal` にしておくことを推奨

### プロジェクト設定 (`.csproj`)

```xml
<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net8.0</TargetFramework>
    <ImplicitUsings>enable</ImplicitUsings>
    <Nullable>enable</Nullable>
  </PropertyGroup>

  <!-- ビルド後に exe / dll / runtimeconfig.json をプロジェクトルートへコピー -->
  <Target Name="CopyToProjectDir" AfterTargets="Build">
    <Copy SourceFiles="$(OutputPath)$(AssemblyName).exe"       DestinationFolder="$(ProjectDir)" SkipUnchangedFiles="true" Condition="Exists('$(OutputPath)$(AssemblyName).exe')" />
    <Copy SourceFiles="$(OutputPath)$(AssemblyName).dll"       DestinationFolder="$(ProjectDir)" SkipUnchangedFiles="true" Condition="Exists('$(OutputPath)$(AssemblyName).dll')" />
    <Copy SourceFiles="$(OutputPath)$(AssemblyName).runtimeconfig.json" DestinationFolder="$(ProjectDir)" SkipUnchangedFiles="true" Condition="Exists('$(OutputPath)$(AssemblyName).runtimeconfig.json')" />
  </Target>
</Project>
```

ビルド:
```bash
dotnet build -c Debug
# プロジェクトディレクトリに {Name}.dll / {Name}.exe / {Name}.runtimeconfig.json が生成される
```

### ファイル検索順

Arrow は以下の順で proc ホストと型スタブを探します：

`{起点}` はドット無しならエントリのディレクトリ、相対なら書いたファイルのディレクトリから数えた場所です。

**型スタブ DLL** (`import[cs-dll]` と共通):
1. `{起点} / path / to / {Name}.dll`
2. `{起点} / {Name}.dll`
3. `{起点} / {Name} / {Name}.dll` (単一セグメント時、パッケージディレクトリ規約)
4. `ar_config.json` の `csharp.lib_paths`（ドット無しの書き方のときだけ）

**proc ホスト exe**（実行時）:
1. `{Name}_proc.exe` (専用ホスト)
2. `{Name}.exe` (自己ホスト exe)

それぞれを `{起点}`（ドット無しなら `python.search_paths` も）の `path/to/` の下 → 直下 →
`{Name}/` の下（単一セグメント時）の順で探します。⚠ カレントディレクトリは探しません。
見つからない・起動できないときは `ImportError` です。

---

## Node.js IPC サブプロセス (`[js-proc]`)

`import[js-proc]` は Node.js プロセスを子プロセスとして起動し、**名前付きパイプ**（Linux / macOS は Unix ドメイン ソケット）経由で JSON-RPC を行います。Node.js の任意のモジュール（npm パッケージ・組み込みモジュール・カスタムスクリプト）を Arrow から呼び出せます。

```ar
import[js-proc] path as js_path

let base: str  = js_path.basename("examples/file.ar")   # → "file.ar"
let ext:  str  = js_path.extname("file.ar")             # → ".ar"
let joined: str = js_path.join("a", "b", "c")           # → "a\b\c"
```

```ar
import[js-proc] out_debug.analysis as analysis

let stripped: str = analysis.stripComment("let x = 1  # comment")
let parts: list[str] = analysis.splitComma("int, str, bool")
```

```ar
import[js-proc] lw_math as math

let err: str = math.renderSVGToFile("\\frac{1}{2}", True, "out/frac.svg", 1.5, "#cdd6f4")
```

### `ar_config.json` の設定

```json
{
  "javascript": {
    "node_path":    "node",
    "bridge_script": "bridge/js_bridge.cjs",
    "bridge_root":  "vscode-extension"
  }
}
```

| キー | 説明 |
|------|------|
| `node_path` | Node.js 実行ファイルのパスまたはコマンド名 |
| `bridge_script` | IPC サーバースクリプトへの、設定ファイルからの相対パス。省くと `arrow` のフォルダの `bridge/js_bridge.cjs` |
| `bridge_root` | モジュール解決のルートディレクトリ。`import[js-proc] a.b` は `{bridge_root}/a/b.js` を探す。省くと設定ファイルのあるフォルダ（`arrow` のフォルダの設定なら、エントリのディレクトリ） |

`ar_config.json` は import 文の探索の起点（ドット無しはエントリのディレクトリ）から祖先へ遡って探し、
見つからなければカレントディレクトリ、最後に `arrow` のフォルダを見ます。配布された `arrow` のフォルダには、`node_path` が `node`（PATH の Node.js）の
設定が入っているので、設定を書かずに使えます。設定が無い・Node.js を起動できない・モジュールを読めないときは `ImportError` です。

### モジュール解決

まず探索の起点（ドット無しはエントリのディレクトリ、相対は書いたファイルから数えた場所）に
`a/b.js` / `a/b.cjs` / `a/b/` があれば、その**絶対パス**をブリッジへ渡します。
無ければ、ドット無しの書き方に限りブリッジ側の解決に任せます（相対の書き方で見つからなければエラー）。
型検査用の `.ars` スタブは探索の起点の `a/b.ars` を読みます。

ブリッジスクリプト (`js_bridge.cjs`) は次の順でモジュールを探します:

1. `{bridge_root}/{module_path}` （拡張子なし）
2. `{bridge_root}/{module_path}.js`
3. `{bridge_root}/{module_path}.cjs`
4. ブリッジスクリプト自身のディレクトリ (`bridge/`) に対して同様に試行
5. Node.js 組み込みモジュールか npm パッケージ — `{bridge_root}` から上の `node_modules`、次に `bridge/` から上の `node_modules`

**例**: `bridge_root = "vscode-extension"` のとき

| Arrow インポート | 解決されるパス |
|-----------------|---------------|
| `import[js-proc] path` | Node.js 組み込み `path` モジュール |
| `import[js-proc] out_debug.analysis` | `vscode-extension/out_debug/analysis.js` |
| `import[js-proc] lw_math` | `bridge/lw_math.cjs` |

### 値の対応

| Arrow | JavaScript |
|---|---|
| `int` | `number`（安全な整数 = 絶対値 2^53 未満） |
| `float` | `number`（それ以外。NaN / ±Infinity も運べる） |
| `bool` / `str` / `None` | `boolean` / `string` / `null`・`undefined` |
| `list` / `tuple`（引数だけ） | `Array`（戻り値を `tuple[…]` と宣言すれば同じ長さの配列をタプルにする） |
| `dict` | キーがすべて `str` なら素のオブジェクト、それ以外は `Map`（`Map` の戻り値も `dict`） |
| `set` / `bytes` | `Set` / `Buffer`・`Uint8Array` |
| （受け取れない） | 関数・`Symbol`・`BigInt`・クラスのインスタンス（`Date` など）→ `TypeError` |

JS の数値には整数と小数の区別が無いので、戻り値は `.ars` に書いた型で読みます: `-> float` の関数が `2.0`
（整数値）を返せば `2.0`、`-> int` の関数が整数値の小数を返せば `int`。`list[float]` などコンテナの要素にも同じ
規則を当てます。宣言と食い違う値（`-> list[int]` が `[1, "two"]` を返す・小数を `int` で返す）は `FfiTypeError`（`TypeError`
の派生の組み込み例外）、整数値だが int64 に入らない数（`-> int` が `1e20` を返す）は `OverflowError`（7-9）、JS の側で投げられた例外は `ForeignError`（`message` は `Error: boom` のように `String(err)`）です。
cs-proc のホストで投げられた C# の例外も `ForeignError`（`System.InvalidOperationException: boom`）です（7-4）。
`dict[str, float]` の値・`set[float]` の要素・`tuple[int, float]` の要素にも同じ規則を当てます。
dict / tuple / set / bytes は中身ごとコピーして運びます（`implementation_plans/ffi_value_exchange_plan.md` 5-2）。
Arrow のクラスのインスタンス・関数・`Ptr`（別プロセスでは意味が無い）は `TypeError` です（以前は JS 側に `null` が
届き、オブジェクトの戻り値は `"k=v"` の文字列のリストになっていました）。

### `cs-proc` との比較

| | `cs-proc` | `js-proc` |
|--|-----------|-----------|
| ランタイム | .NET (net8.0) | Node.js |
| 型スタブ | ECMA-335 DLL パース | `list` 操作で動的取得（.ars あれば静的チェック可） |
| 呼び出し先 | リフレクション dispatch | 任意の JS モジュール関数 |
| Promise 対応 | 不要 | `await Promise.resolve()` で透過的に同期 |
| 用途 | .NET ライブラリ / GUI | npm パッケージ・VS Code 拡張機能の内部ロジック |

### AsyncManager との組み合わせ

JS 呼び出しは Arrow の `<-` async 構文と組み合わせられます。ブリッジはグローバルな `Mutex` で保護されているため、複数の async スレッドから安全に同時呼び出しできます（シリアル化）。

```ar
import[js-proc] lw_math as math

let mng = AsyncManager(2)

mng <- async->str:
    block_return math.renderSVGString("e^{i\\pi}+1=0", True, 1.5, "#cdd6f4")

mng <- async->str:
    block_return math.renderSVGString("\\sqrt{x^2+1}", True, 1.5, "#cdd6f4")

mng.wait_for_finish()
print(mng.results)
```

### カスタムブリッジモジュールの作成

`bridge/` ディレクトリに `.cjs` ファイルを置くことで、Arrow から呼び出せる独自モジュールを作成できます。

```javascript
// bridge/my_tool.cjs
'use strict';
function greet(name) { return 'Hello, ' + name + '!'; }
function add(a, b)   { return a + b; }
module.exports = { greet, add };
```

```ar
import[js-proc] my_tool as tool
print(tool.greet("Arrow"))   # Hello, Arrow!
print(tool.add(3, 4))        # 7
```

非同期関数も透過的に使えます — `async function` が返す `Promise` はブリッジ側で `await` されます。

### LaTeX Workshop MathJax の流用例

LaTeX Workshop VS Code 拡張 (`james-yu.latex-workshop`) は `mathjax-full` をバンドルしています。`bridge/lw_math.cjs` はこれを動的ロードして hover preview と同じパイプラインで数式を SVG に変換します。

```ar
import[js-proc] lw_math as math

fn render(name: str, formula: str) -> None:
    let err: str = math.renderSVGToFile(formula, True, "out/" + name + ".svg", 1.5, "#cdd6f4")
    if err != "":
        print("ERROR:", err)
    else:
        print("OK:", name + ".svg")

render("quadratic",  "x = \\frac{-b \\pm \\sqrt{b^2-4ac}}{2a}")
render("euler",      "e^{i\\pi} + 1 = 0")
render("schrodinger","i\\hbar\\frac{\\partial}{\\partial t}\\Psi = \\hat{H}\\Psi")

let html_err: str = math.renderGalleryHTML("out")
```

---

## import の実行タイミング

import 先のファイルは**構文解析のときに**読みます（型検査が import 先の型を使えるように）。モジュールの本体を実行するのは、
実行がその import 文に来たときです（外部言語のブリッジ・DLL・Python のモジュールを読み込むのもこのとき）。

---

## from import の動作

```ar
from geometry import Vector, Matrix as Mat, point
```

1. モジュール `geometry` を読み込んで実行する（読み込み済みなら共有）
2. 取り込む名前を、モジュールのメンバー（宣言・再エクスポート）→ サブモジュール（`geometry/point.ar`）の順に引いて束縛する。
   どちらにも無ければ静的エラー（`CannotImportName`）

