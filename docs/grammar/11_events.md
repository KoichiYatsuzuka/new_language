# イベント（`Signal` / `on` / `once` / `off` / `EventLoop`）

`Signal[T]` に関数を購読（`on` / `once`）し、`emit` / `emit_async` で発火します。後で処理するイベントは `EventLoop` が呼び出します。
外部のスレッド（C# のブリッジなど）からも発火できます。

```ar
let counter = Signal[int]()

fn on_count(n: int) -> None:
    print("got:", n)

counter on on_count
counter.emit(1)          # got: 1
counter off on_count
counter.emit(2)          # 何も起きない
```

例: `gate/async/event_handler.ar`、外部の言語との組み合わせは `examples/interop/event_cs_fire.ar` /
`event_cs_handler.ar` / `event_external_handler.ar`。

---

## `Signal[T]` を作る

```ar
let counter = Signal[int]()    # 値の型を書く
let anything = Signal()        # 型を書かないこともできる
```

- `T` は発火で渡す値の型です。発火した値はハンドラの仮引数の型と実行時に照らします（下の「型の検査」）。
- `Signal` はスレッドに縛られる値です。非同期タスク（`mng <- async`）の中で使うと `RuntimeError` です
  （[10_special_features.md](10_special_features.md) の「スレッドに縛られる値」）。
- `on` / `once` / `off` はキーワードです。変数・関数・メソッドの名前には使えません。

---

## 購読（`on` / `once`）と解除（`off`）

```
対象 on    [async] ハンドラ     # 解除するまで、発火のたびに呼ぶ
対象 once  [async] ハンドラ     # 次の 1 回だけ呼び、自動で外れる
対象 off   ハンドラ             # 外す
```

- 対象は `Signal` を返す式です。`Signal` でなければ実行時の `TypeError: 'on'/'once' operator requires a Signal`。
- ハンドラは呼べる値です: 関数、束縛メソッド（`s on obj.handle`）、クロージャ、`import[py]` の Python の関数、`import[rs]` の Rust の関数。
- ハンドラは値を 1 つ受け取ります（発火で渡した値。引数なしの `emit()` なら `None`）。
- 同じ関数を 2 回 `on` すると 2 回登録され、発火のたびに 2 回呼ばれます。`off` は一致する登録をすべて外します
  （一致するものが無ければ何もしません）。
- `on async` / `once async` のハンドラは、発火してもその場では呼ばず、`EventLoop.run()` が呼びます（下の節）。
- ⚠ 外部言語の関数には注意が要ります（[open_bugs.md](../../implementation_plans/open_bugs.md) の #50）:
  - C# のメソッド（`bridge.Calculator.Sqrt`）を直接購読すると、誤りにならず、発火しても C# は呼ばれません。
    C# を呼ぶ Arrow の関数を書いて、それを購読してください（`event_cs_handler.ar`）。
  - Python の関数のハンドラは `off` で外れません。

---

## 発火（`emit` / `emit_async`）

```ar
counter.emit(1)          # 同期のハンドラをその場で呼ぶ
counter.emit_async(2)    # EventLoop のキューに積むだけ
```

| メソッド | 働き |
|---|---|
| `emit(値)` / `emit()` | 同期のハンドラ（`on` / `once`）をその場で順に呼ぶ。`async` のハンドラは `EventLoop` のキューに積む。`once` のハンドラはこの時点で外れる |
| `emit_async(値)` / `emit_async()` | ハンドラを呼ばず、`(Signal, 値)` を `EventLoop` のキューに積む |

- 引数は 0 個か 1 個です（2 個以上は `TypeError`）。
- ハンドラの中で起きた例外は、そのまま `emit` の呼び出し元（`emit_async` なら `EventLoop.run()`）へ伝わります（`try` で捕まえられる）。

**属性**

| 属性 | 型 | 内容 |
|---|---|---|
| `handler_count` | `int` | 今登録されているハンドラの数 |
| `external_id` | `int` | 外部から発火するための ID（読み取り専用）。初めて読んだときに振られ、以後は同じ値（下の「外部からの発火」） |

`Signal` のメソッドは `emit` / `emit_async` だけです（ほかは `AttributeError`）。

---

## `EventLoop`

後で処理するイベントのキューを処理する組み込みのオブジェクトです（スレッドごとに 1 つ）。

```ar
events.emit_async(10)
EventLoop.run(1.0)          # 1.0 秒のあいだキューを処理し続ける

EventLoop.post(callback)    # 引数なしのコールバックをキューに積む
EventLoop.run()             # キューが空になったら終わる
```

| メソッド | 働き |
|---|---|
| `EventLoop.run()` | キューが空になるまで処理して戻る |
| `EventLoop.run(timeout)` | `timeout` 秒（`int` / `float`・`timeout=` でも書ける）経つまでキューを処理し続ける |
| `EventLoop.post(fn)` | 引数なしのコールバックをキューに積む |

`run()` の 1 周:
1. 外部のスレッドから届いたイベントを全部処理する
2. `emit_async` / `async` のハンドラのキューから 1 件取り出し、その `Signal` のハンドラを呼ぶ
3. `post` のキューから 1 件取り出して呼ぶ
4. キューが空なら、タイムアウトが無ければ終わる。あれば 1 ミリ秒待って繰り返す

- `async` のハンドラも、別のスレッドではなく `run()` を呼んだスレッドで、1 つずつ呼ばれます。
- キューに積んだイベントは、積んだ時点ではなく**処理する時点**のハンドラに配られます。
- `EventLoop.run()` が待つ間は、Python の GIL を手放します。

---

## 外部からの発火（C# など）

外部のスレッドは、C の関数 `ar_event_fire(handler_id, data_ptr, len)` でイベントを積めます（スレッドを問わず安全）。
積んだイベントは、次の `EventLoop.run()` の周の始めに処理されます。

- `handler_id` は**シグナルごとの ID** です。Arrow の側で `sig.external_id` を読むと、プロセスで一意な ID（1 から）が振られます。
  発火すると、そのシグナルのハンドラが全部呼ばれます。
- データは UTF-8 のバイト列として受け取り、`str` でハンドラに渡します。

### C#（`import[cs-dll]`）から発火する

`ar_event_fire` は arrow.exe の中の関数なので、DLL の側からは直接引けません。ブリッジの DLL が
`arrow_bridge_set_event_fire(ptr)` を公開していれば、DLL を読み込んだ直後に Arrow が `ar_event_fire` の関数のポインタを渡します
（公開していない DLL では何もしません）。

```ar
import[cs-dll] cs_interop_test.ArrowBridge as bridge

let ticks = Signal[str]()
fn on_tick(msg: str) -> None:
    print("[ar] received:", msg)
ticks on on_tick

let sig_id = ticks.external_id             # ID を振る
bridge.EventSource.StartTimer(sig_id, 3, 50)  # C# の別のスレッドが 3 回発火する
EventLoop.run(1.0)                         # タイムアウトつきで発火を処理する
```

- C# の側は `examples/interop/cs_interop_test/EventSource.cs`、ビルドは `build_bridge.ps1`。
- ⚠ タイムアウトの無い `EventLoop.run()` は、外部のスレッドがまだ発火していなければすぐ終わります。外部のイベントを待つときは
  `EventLoop.run(timeout)` を使います。
- 対応していないもの: cs-proc（別のプロセスの C#）からの発火、MessagePack のデータ、`external_id` の登録の解除（振った `Signal` は
  プロセスが終わるまで解放されません）。

---

## 型の検査

- 発火（`emit` / `EventLoop` が呼ぶ `async` のハンドラ）でハンドラを呼ぶ前に、値をハンドラの仮引数（値を受ける最初の 1 つ）の
  注釈と照らします。合わなければハンドラを呼ばずに `TypeError`（`Signal[int]` を `fn h(mut x: str)` で受けて `emit(1)` すると
  `the Signal handler 'h' expects 'str' for parameter 'x', but the emitted value is 'int'`）。それより前のハンドラは呼ばれています。
  型を書かない `Signal()` も同じです。
- ⚠ 購読・解除の文（`on` / `once` / `off`）は型検査をしません（`Signal[int]()` の型を型検査が持たないので、`T` と仮引数を
  静的には照らせない）。
- 対象が `Signal` かどうかも実行時に確かめます（`TypeError`）。
