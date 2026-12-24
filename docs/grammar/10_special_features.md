# 特殊機能

並行処理（`AsyncManager` と `<-`）、デバッガ（`break_point`）、数式の文字列、trait 修飾アクセス `::` をまとめます。
最後に、Python にあって Arrow の構文に無いもの（`assert` / `@` / `:=`）を挙げます。

ほかの文書にある機能:

| 機能 | 場所 |
|---|---|
| `block_return` / `loop_yield`（制御構文を式として使う） | [04_control_flow.md](04_control_flow.md) の「制御構文を式として使う」 |
| `yield`（ジェネレータ） | [05_functions.md](05_functions.md) の「ジェネレータ」 |
| f-string と書式指定 | [03_expressions.md](03_expressions.md) の「f-string」、[12_builtins.md](12_builtins.md) の「`format`」 |
| イベント（`Signal` / `on` / `EventLoop`） | [11_events.md](11_events.md) |
| メタ関数（展開時のコード生成） | [13_metafunctions.md](13_metafunctions.md) |

---

## 非同期タスク（`AsyncManager` と `<-`）

`AsyncManager` はスレッドの組です。`mng <- async ->T:` でタスクを渡すと、別のスレッドで本体を実行し、
`block_return` の値を結果として集めます。

```ar
fn slow_add(a: int, b: int) -> int:
    return a + b

let mng = AsyncManager(num_thread=3)
let x = 10

mng <- async ->int:
    block_return slow_add(x, 20)

mng <- async ->int:
    block_return slow_add(1, 2)

mng.wait_for_finish()
print(mng.results)          # [30, 3]（渡した順）
```

**作る**: `AsyncManager(num_thread=N, raise_immediately=False)`

| 引数 | 既定 | 意味 |
|---|---|---|
| `num_thread` | `1` | 同時に走らせるスレッドの数（正の `int`） |
| `raise_immediately` | `False` | `True` なら、最初に失敗したタスクで残りを取り消し、`wait_for_finish()` がエラーを送出する |

**タスクを渡す**: `mng <- async ->T:` の本体はブロックで、`block_return 値` で結果を返します。
`->T` を書けば、ブロック式（`block ->T:`）と同じく `block_return` の値を `T` と静的に照らします（`->int` のタスクの
`block_return "s"` は `BlockExprValueMismatch`）。
渡した時点で、本体が読む変数を次のように受け渡します。

- `let` の変数は**深く写した値**を渡します。
- `mut` の変数は**共有**します。タスクの中で中身を書き換える（`xs.append(..)`）と呼び出し元の値も変わります。
  再束縛（`n = 5`）は呼び出し元に伝わりません。
  ⚠ 同期はしないので、呼び出し元とタスクが同じ `mut` の値を同時に書き換えるとデータ競合になります。結果は `block_return` で返してください。
- タスクの本体の中で関数を定義すると、その関数は本体の `mut` 変数を読み書きできます。

**結果を読む**

| メソッド・属性 | 値 |
|---|---|
| `wait_for_finish(await_interval_msec=100)` | すべてのタスクが終わるまで待つ |
| `all_done()` | すべて終わったか（`bool`） |
| `results` | 各タスクの結果のリスト（渡した順。失敗したタスクは `None`） |
| `error_list` | 各タスクのエラー（トレースバックの文字列。成功したタスクは `None`） |
| `progress_status` | 各タスクの状態のリスト（`Async.Waiting` / `Async.Running` / `Async.Done`） |
| `thread_status` | 実行中のタスクの番号のリスト |
| `num_thread` / `raise_immediately` | 作ったときの設定 |

`raise_immediately=True` で送出されるエラーは `AsyncError`（`Exception` の子）で、文言はタスクの最初のエラー（例外の名前と文言）です。
`except AsyncError as e:` か `except Exception as e:` で捕まえます。

**外部言語とスレッド**

- 外部言語の関数はタスクの中からも呼べます。C# のブリッジ（cs-dll の DLL・cs-proc のホスト）と js-proc のホストは、プロセスで 1 つの
  ものをすべてのスレッドで使います。C# のオブジェクトをタスクへ渡すと、同じオブジェクトを指します。
  ⚠ 1 つのホストへの要求は 1 つずつ順に送ります（タスクを並べても cs-proc / js-proc の処理は並列になりません）。
- Python のオブジェクト（`import[py]`）は `mut` の値と同じく共有し、その操作は GIL の下で 1 つずつ走ります。タスクを待つ間
  （`wait_for_finish`・`EventLoop.run`）は GIL を手放します。Arrow が Python に渡した包みは、作ったスレッドでしか使えません
  （タスクから触ると `RuntimeError`）。

**スレッドに縛られる値**: ファイル・`AsyncManager`・`Signal` は別のスレッドへ運べません。タスクには切り離したコピーが届き、
タスクの中で使うと `RuntimeError` です（`mut` の変数でも同じ。タスクの中で作ったものは使えます）。`EventLoop` はスレッドごとに 1 つで、
タスクの中の `EventLoop` はそのタスクのスレッドのイベントループです。

**ジェネレータ**: 途中まで進めたジェネレータをタスクへ渡すと、タスクの中で最初に取り出すときに
`ValueError: cannot copy a suspended generator` になります（実行中の状態は写せません）。`mut` の変数で渡しても同じです。

**共有した値の中のスレッドに縛られる値**: これらの値（ファイル・`AsyncManager`・`Signal`・ジェネレータ）を `mut` の `list` などの
**中に入れて**共有したときは、共有したスレッドの持ち物になります。ほかのスレッドは要素として持つ・渡すことはできますが、
使う（`next(g)`・`s.emit(..)`・ファイルのメソッド）と `RuntimeError` です。

**共有した値の中の関数とクラス**: `mut` で共有した値の中の関数・クラスの値は、それぞれのスレッドが自分のコピーを呼びます
（同一性〔`id()`・`===`〕は元の値のまま）。写したクラスの `static mut` は、タスクへ送ったクラスと同じくそのスレッドのものです。

**クラスの `static mut` とタスク**: タスクへ送ったクラスはコピーで、その `static mut` もタスクのものです（タスクの中で
`Reg.all.append(..)` しても、呼び出し側の `Reg.all` は変わりません）。`static mut` に自分のインスタンスを持つクラスも送れます
（1 回の送り出しの中で、クラスのコピーは 1 つです）。タスクが終わるとき、タスクのコピーの `static mut` は捨てられます
（そこに持っていたファイルはそのときに閉じて書き出されます）。タスクが返したインスタンスは呼び出し側のクラスのものになり、
`r.all` / `type(r)` の `static mut` は呼び出し側のものを見ます。

---

## デバッガ（`break_point`）

`break_point` の文に来ると実行を止め、標準入力からコマンドを読みます。

```ar
fn run() -> float:
    let xs = [1, 2, 3]
    mut acc = 0.0
    break_point             # ここで止まる
    acc = 1.5
    return acc
```

止まると、前後の行と案内が出ます。

```
[break_point] Paused at app.ar:4
   3        mut acc = 0.0
   4 >>     break_point
   5        acc = 1.5
  Commands: <Enter> step | e step-into | o step-out | q resume
  Debug vars: let dbg::x = expr  |  access: dbg::x
(dbg)
```

| 入力 | 動作 |
|---|---|
| 空行（Enter） | 次の文へ進んで止まる（ステップオーバー） |
| `e` | 呼び出す関数の中へ入って止まる（ステップイン）。文の前で止まっているときはその文の中の呼び出しへ入り、呼び出しが無ければ次の文で止まる。`break_point` の行で止まっているときは、次の文の中の呼び出しへ入る |
| `o` | 今の関数から戻ったところで止まる（ステップアウト） |
| `q` | 実行を続ける（次の `break_point` に来たらまた止まる） |
| それ以外 | 止まった位置のスコープで式・文として実行し、式なら値を出す（`xs[1]`・`self.x` など） |
| `let dbg::名前 = 式` | デバッガ用の一時変数を作る。`dbg::名前` で読む。`q` で全部消える |

- 標準入力が終わったら（EOF）、実行を続けます。
- ⚠ 止まった中で入力したコードには展開器が走りません（メタ関数は使えません）。
- ⚠ `--standalone` / `--standalone-exe` で作るプログラムには使えません（ビルドのエラー）。そのプログラムにはインタープリターが無いためです。
- 例: `gate/debugger/`（`.ar` と、入力 `.in`・期待する出力 `.out` の組）。

---

## 数式の文字列

LaTeX に似た書き方を、字句解析のときに Unicode の文字列に変えます。

```ar
let phi = m"\phi"              # "φ"
let eq  = m"E = mc^2"          # "E = mc²"
let s   = m"\alpha + \beta"    # "α + β"
let sum = $\sum_{i=0}^{n}$     # "∑ᵢ₌₀ⁿ"（$...$ は m"..." の短い書き方）
```

| 書き方 | 変換 |
|---|---|
| `^x` / `^{...}` | 上付き文字（1 文字 / 括弧の中の全部） |
| `_x` / `_{...}` | 下付き文字 |
| `\名前` | ギリシャ文字・数学記号（`\alpha` → `α`、`\sum` → `∑` など。`^{}` / `_{}` の中でも使える） |

- ⚠ 表に無いコマンド（`\vec{v}` など）は、そのままの文字で残ります。上付き・下付きの形が無い文字も同じです。

---

## trait 修飾アクセス（`::`）

`対象::Trait名.フィールド` で、trait で宣言したフィールドを、どの trait のものかを明示して読み書きします
（`self.hp` と同じフィールド）。

```ar
trait Creature:
    mut hp: int

class Wolf(Creature):
    fn hit(mut self, dmg: int) -> None:
        self::Creature.hp = self::Creature.hp - dmg
```

⚠ 2 つの trait が同じ名前のフィールドを持つと、両方を実装するクラスは定義できません（`ParseError`。エラーの文面は `::` を案内しますが、
`::` で書き分けても通りません・[open_bugs.md](../../implementation_plans/open_bugs.md) の #43）。

`対象::Trait名.メソッド(..)` は、クラスが継いだ trait の**既定の実装**を呼びます（`self` は対象のまま）。2 つの trait が同じ名前の
既定の実装を持つときは、クラスでそのメソッドを上書きする必要があり（上書きしないと静的なエラー）、上書きした側から元の実装を
呼べます（open_bugs.md の #40）。

```ar
trait Named:
    fn name(self) -> str:
        return "named"

trait Loud:
    fn name(self) -> str:
        return "LOUD"

class Dog(Named, Loud):
    fn name(self) -> str:
        return self::Named.name() + "/" + self::Loud.name()   # "named/LOUD"
```

本体が `...` のメソッド・継いでいない trait・無い名前は静的なエラー `NoSuchMember`（`'Dog::Named' has no member ..`）です。
⚠ 既定の実装はクラスに `Trait名::メソッド` の名前でも入っています（trait のフィールドと同じ綴り）。`obj.name` の形では引けません。

---

## Python にあって Arrow の構文に無いもの

| Python | Arrow |
|---|---|
| `assert 条件, 文面` | **無い**（`ParseError`）。`if not 条件: raise AssertionError(文面)` と書く |
| `a @ b` / `a @= b`（行列積） | **無い**（`ParseError`。`@` はデコレータにだけ使う）。`__matmul__` を定義しても演算子では呼べない |
| `(n := 式)`（代入式） | **無い**（`ParseError`） |

`assert` / `@=` / `:=` は字句としては読みますが、構文としては受け付けません。Python のモジュール（`import[py]`）は CPython で
動くので、その中ではどれも使えます。
