# コレクション

複数の値をまとめて持つ型（リスト・タプル・辞書・セットなど）の作り方・操作・規則です。結果とエラーの文言は、
とくに書いていなければ CPython 3.12 と同じです。違う所は ⚠ を付け、最後の節にまとめてあります。

---

## 型の一覧

| 型 | 順序 | 書き換え | 作り方 |
|---|---|---|---|
| `list[T]` | あり | できる | `[1, 2]`・`list(it)`・内包表記 |
| `tuple[T1, T2, ...]` | あり | できない | `(1, "a")`・`(1,)`・`tuple(it)` |
| `dict[K, V]` | 入れた順 | できる | `{"a": 1}`・`dict(..)` |
| `set[T]` | 入れた順 | できる | `{1, 2}`・`set(it)`・内包表記 |
| `frozenset[T]` | 作った順 | できない | `frozenset(it)` |
| `fixed_list[T]` | あり | `append` だけ | `xs => fixed_list[C]` |
| `list_like[T]` | − | − | `list[T]` と `fixed_list[T]` の両方を受ける型（仮引数などの注釈に使う） |

- 「書き換え」ができる型でも、書き換えられるのは `mut` で宣言した変数だけです（[書き換えと属性](#書き換えと属性)）。
- Python の list / dict / set は別の型（`py_list[T]` / `py_dict[K, V]` / `py_set[T]`）です（[Python とのやり取り](#python-とのやり取り)）。
- バイト列 `bytes` は [13_builtins.md](13_builtins.md) にあります。

---

## 要素の型

```ar
let xs: list[int] = [1, 2, 3]
let ages: dict[str, int] = {"ken": 31}
let pair: tuple[int, str] = (1, "a")
let any_xs: list[Any] = [1, "a"]      # 要素の型を問わないとき
```

- 注釈には要素の型が要ります。素の `list` / `dict` / `set` / `tuple` は注釈に書けません（静的なエラー
  `BareContainerAnnotation`）。`x is list` のような型の判定では、逆に素の名前だけを書けます。
- 注釈が無ければ要素から決まります。違う型を並べると `Union` になります: `[1, "a"]` は `list[Union[int, str]]` です。
  `Union` や `Any` の要素は、型ガードで絞り込んでから使います（[09_type_system.md](09_type_system.md)）。
- 違う型の値は入れられません（`list[int]` への `xs.append("a")`・`xs[0] = "a"` は静的なエラー）。`int` は `float` に
  自動では変わらないので、`list[float]` に `[1, 2]` も入りません。
- `list[int]` の変数は `list[float]` には渡せません。`list[Any]`・`list[Option[int]]` のような広い型へは、`let` で受けるなら
  渡せます。`mut` の仮引数へは渡せません（関数の中で `int` でない値を入れられてしまうため）。

### 長さは型に入らない

`list` / `dict` / `set` の型が表すのは要素の型だけで、長さは入りません。`append` や `pop` で長さが変わっても、型は `list[int]` の
ままです（型が実行中に変わることはありません）。そのため、範囲の外の添字は実行時の `IndexError` になります。

`tuple` だけは長さと位置ごとの型が型に入ります。`tuple[int, int]` に `(1, 2, 3)` を入れるのは静的なエラーです。

### 空のコレクション

空のリテラルからは要素の型が分からないので、注釈で書きます。

```ar
let xs: list[int] = []
let d: dict[str, int] = {}
let s: set[int] = set()          # `{}` は空の辞書。空のセットは `set()`
let d2 = dict[str, int]()        # 注釈の代わりに型を呼ぶ形（辞書だけ）
```

- ⚠ 注釈の無い `let xs = []` は今はエラーにならず、要素の型が決まりません（`mut ys = []` に `1` と `"a"` を入れても通ります）。

---

## リスト

```ar
let xs = [3, 1, 2]
print(xs[0], xs[-1], len(xs))    # 3 2 3
print(xs + [4], [0] * 3)         # [3, 1, 2, 4] [0, 0, 0]
print(1 in xs)                   # True
print(sorted(xs), max(xs), sum(xs))   # [1, 2, 3] 3 6
```

要素は左から順に評価します。

| 書き方 | 働き |
|---|---|
| `xs[i]` / `xs[i] = v` | 読む / 置き換える。負の位置は末尾から。範囲の外は `IndexError` |
| `xs[a:b]` / `xs[a:b:step]` | 切り出した新しいリスト |
| `xs[a:b] = ys` | その範囲を `ys` に置き換える（長さが変わってよい）。刻みを書いた形（`xs[::2] = ys`）は長さが合わなければ `ValueError` |
| `xs + ys` / `xs * n` | つないだ / 繰り返した新しいリスト（`+=` / `*=` も） |
| `v in xs` / `v not in xs` | `==` で等しい要素があるか |

- ⚠ `xs * n` は要素も写します。`mut n = [[0]] * 2` のあとの `n[0].append(1)` は `[[0, 1], [0]]` です（CPython は同じ要素を 2 回並べる）。
- ⚠ `del xs[i]` はありません（`xs.pop(i)` を使う）。

### メソッド

| メソッド | 働き |
|---|---|
| `append(x)` | 末尾に足す |
| `extend(it)` | `for` で回せるものの要素を全部足す。⚠ 回し終えてから足すので、途中で例外が出たら元のまま（CPython は途中まで足す） |
| `insert(i, x)` | 位置 `i` に入れる。範囲の外の位置は端に寄せる |
| `pop([i])` | 取り除いて返す。省略は末尾、`i` は負なら後ろから。範囲の外は `IndexError` |
| `remove(x)` | `==` で等しい最初の 1 つを除く。無ければ `ValueError` |
| `clear()` | 空にする |
| `sort(key=, reverse=)` | その場で並べ替える（新しいリストが要るときは組み込みの `sorted(xs)`） |
| `reverse()` | その場で逆順にする |
| `count(x)` | `==` で等しい要素の数 |
| `index(x[, start[, stop]])` | `==` で等しい最初の位置。無ければ `ValueError` |
| `copy()` | 別のリスト。⚠ 要素も写す（CPython はリストだけを写し、要素を共有する） |

```ar
mut xs = [3, 1]
xs.insert(0, 9)          # [9, 3, 1]
xs.extend([4, 1])        # [9, 3, 1, 4, 1]
xs.remove(1)             # [9, 3, 4, 1]
print(xs.pop(0))         # 9
xs.reverse()             # [1, 4, 3]
xs.sort(reverse=True)    # [4, 3, 1]
```

---

## タプル

```ar
let t = (1, "a", 2.5)
let one = (42,)                       # 1 要素のタプルは末尾にカンマが要る
let empty = ()
print(t[0], t[-1], t[1:], len(t))     # 1 2.5 ('a', 2.5) 3
let a, let b, let c = t               # 分解
print(t + (9,), (1, 2) * 2)           # (1, 'a', 2.5, 9) (1, 2, 1, 2)
```

- `(expr)` は式をまとめる括弧で、タプルではありません。
- 位置ごとに型を持ちます（`examples/collections/tuple_element_types.ar`・`_error`）。
  - 整数リテラルの位置は、その位置の型です（`t[0]` は `int`、`t[1]` は `str`、`t[-1]` は `float`）。境界がリテラルのスライスは、その範囲の
    タプルです（`t[1:]` は `tuple[str, float]`）。
  - 変数の位置（`t[i]`）・`for`・内包表記・`list(t)` で取り出した値は、リストのリテラルと同じ規則で要素の型を合わせた型です
    （`(1, "a")` なら `Union[int, str]`）。1 つの型として使うには、`if v is int:` などで絞り込みます。
- 要素ごとに広い型のタプルへ入ります（`tuple[int, str]` は `tuple[Option[int], str]` に入る）。
- 分解の数が合わなければ静的なエラーです。分解の書き方は [02_variables.md](02_variables.md) にあります。
  ⚠ 分解できるのはタプルだけです（リストは実行時の `TypeError`）。
- 要素は置き換えられません（`t[0] = 5` は、`mut` の変数でも `TypeError`）。範囲の外の位置は実行時の `IndexError` です。
- メソッドは `count(x)` と `index(x)` の 2 つです。

---

## 辞書

```ar
mut d = {"b": 1, "a": 2}
d["c"] = 3                       # 足す・置き換える
print(d["b"], d.get("z", 0))     # 1 0
print("a" in d, len(d))          # True 3
for k, v in d.items():
    print(k, v)                  # 入れた順
```

- キーと値の組を左から順に評価します。
- `d[k]` は、キーが無ければ `KeyError` です。`k in d` はキーを調べます。
- 辞書を反復すると、キーを入れた順に取り出します。`list(d)` / `sorted(d)` もキーのリストです。
- `dict(..)` は、辞書・`(キー, 値)` の列・キーワード引数（`dict(a=1)`）から作ります。

| メソッド | 働き | 静的な型 |
|---|---|---|
| `keys()` / `values()` / `items()` | キー・値・`(キー, 値)` のリスト。⚠ その時点の写しで、あとの書き換えは見えない（CPython はビュー） | `list[K]` / `list[V]` / `list[tuple[K, V]]` |
| `get(k, default=None)` | 値。無ければ `default` | `Option[V]`（既定値が `V` なら `V`） |
| `pop(k[, default])` | 取り除いて値を返す。無ければ `default`、それも無ければ `KeyError` | `V` |
| `setdefault(k, default=None)` | あれば値、無ければ `default` を入れてその値 | `Option[V]` / `V` |
| `update(other=(), **kw)` | 辞書か `(キー, 値)` の列、続けてキーワード引数から入れる | `None` |
| `popitem()` | 最後に入れた `(キー, 値)` を取り除いて返す。空なら `KeyError` | `tuple[K, V]` |
| `clear()` | 空にする | `None` |
| `copy()` | 別の辞書。⚠ 値も写す（CPython は値を共有する） | 同じ辞書型 |

- 型つきの辞書へ入れる `update` / `setdefault` は、`d[k] = v` と同じく型を確かめます。
- ⚠ `del d[k]` はありません（`d.pop(k)` を使う。Python のモジュールの中の `del d[k]` は別・[10_imports.md](10_imports.md)）。
- ⚠ 辞書どうしの `|` はありません。`{**d1, **d2}` か `update` を使います。

---

## セットと `frozenset`

```ar
mut s = {1, 2}
s.add(3)
s.discard(9)                     # 無くてもエラーにしない
print(s | {4}, s & {1, 2}, s - {1}, s ^ {3, 4})   # {1, 2, 3, 4} {1, 2} {2, 3} {1, 2, 4}
print({1} <= s, 2 in s)          # True True
let fs = frozenset([1, 2, 1])    # frozenset({1, 2})
```

同じ値は 1 つだけ入ります。添字では読めません（静的なエラー）。

| 演算子 | メソッド | 働き |
|---|---|---|
| `a \| b` | `union(..)` | 和 |
| `a & b` | `intersection(..)` | 共通部分 |
| `a - b` | `difference(..)` | 差 |
| `a ^ b` | `symmetric_difference(x)` | 片方だけにある要素 |
| `a <= b` / `a >= b` | `issubset(x)` / `issuperset(x)` | 部分集合か / 上位集合か（`<` / `>` は等しいときを除く） |
| − | `isdisjoint(x)` | 共通の要素が無いか |

- 演算子の両辺はセットか `frozenset` です。メソッドは `for` で回せるものなら何でも受けます（`s.union([5, 6], (7,))`）。

`set` だけのメソッド（書き換えるもの）と `copy`:

| メソッド | 働き |
|---|---|
| `add(x)` | 足す（あれば何もしない） |
| `remove(x)` / `discard(x)` | 除く。無いとき `remove` は `KeyError`、`discard` は何もしない |
| `pop()` | 1 つ取り除いて返す（⚠ 最初に入れた要素）。空なら `KeyError` |
| `clear()` | 空にする |
| `copy()` | 別のセット。⚠ 要素も写す（`frozenset` にもある） |

- ⚠ `update` / `intersection_update` などはありません（静的なエラー `NoSuchMember`）。`s |= t`・`s &= t`・`s -= t`・`s ^= t` を使います。
- ⚠ 順序は入れた順です（CPython はハッシュの順）。

**`frozenset[T]`** は書き換えられないセットで、`add` などのメソッドを持ちません。

- `set[T]` とは互いに代入できません。演算子は組み合わせて使え、結果は**左の種類**です（`fs | {3}` は `frozenset`、`{3} | fs` は `set`）。
- `==` と包含の比較は `set` とも書けます（`frozenset({1}) == {1}` は `True`）。

---

## `fixed_list`

`int` / `float` のフィールドだけを持つクラスのインスタンスを、連続したメモリに並べたリストです。ネイティブコンパイルしたコードから
速く読むために使います。

```ar
class Vec2:
    mut x: float
    mut y: float

fn sum_x(let items: list_like[Vec2]) -> float:     # list と fixed_list の両方を受ける
    mut total = 0.0
    for v in items:
        total += v.x
    return total

let vs = [Vec2(1.0, 2.0), Vec2(3.0, 4.0)]
mut fl = vs => fixed_list[Vec2]
fl.append(Vec2(5.0, 6.0))
print(len(fl), fl[0].x, sum_x(fl), sum_x(vs))      # 3 1.0 9.0 4.0
freeze fl
let back = fl => list[Vec2]
```

- `list` からのキャスト `=>` で作ります。要素がほかの型なら `CastError` です。`=> list[C]` で戻せます。
- できるのは `append`（`mut` のとき）・`len`・位置での読み出し・反復です。要素とそのフィールドは置き換えられず、スライスもできません
  （実行時の `TypeError`）。
- `allocated_size()` は確保してある要素の数です。`append` で足りなくなると 2 倍に広げ、`freeze` で長さに合わせます。

---

## 展開（`*` / `**`）

リテラルの中に、ほかのコレクションの中身を展開できます。

```ar
let xs = [1, 2]
let base = {"x": 1, "y": 2}
print([*xs, 3], (*xs, 3), {*xs, 3})   # [1, 2, 3] (1, 2, 3) {1, 2, 3}
print({**base, "y": 5})               # {'x': 1, 'y': 5}
```

- `*` には反復できるもの（ジェネレータ・`Iterable[T]` の値・`__iter__` を持つクラスを含む）、`**` には `dict` を書けます。

呼び出しでの展開（`f(*xs, **d)`）は [05_functions.md](05_functions.md) にあります。

---

## 反復と内包表記

```ar
let names = ["ken", "mia"]
for i, name in enumerate(names):
    print(i, name)
let squares = [x * x for x in range(5) if x != 2]    # [0, 1, 9, 16]
let lengths = {len(n) for n in names}                # {3}
```

- 書けるのはリストとセットの内包表記です。⚠ 辞書の内包表記は `ParseError` です。
- ループ変数は要素そのものを指すので、`mut` のリストなら `x.append(..)` で要素を書き換えられます。`for mut x in xs` は要素の写しです。
  ループ変数の規則と、反復できる型の一覧は [04_control_flow.md](04_control_flow.md) にあります。
- ⚠ ループが回すのは、**始めた時点の要素**です。途中で足したり除いたりしても、回数と取り出す値は変わりません（CPython は、リストでは
  変更が見え、辞書とセットでは `RuntimeError`）。

```ar
mut xs = [1, 2]
for x in xs:
    xs.append(x + 2)
print(xs)                # [1, 2, 3, 4]（2 回で終わる）
```

---

## 比較

- `==` は中身を比べます。リストとタプルは順序も見ます。辞書とセットは順序を見ません。
- リストどうし・タプルどうしの大小比較（`<` / `<=` / `>` / `>=`）は辞書順です（最初に違う要素だけを比べ、違いが無ければ長さで決める）。
  比べられない要素に届いたときだけ `TypeError` です（`(1, "a") < (2, 3)` は `True`）。リストとタプルは比べられません。
- セットと `frozenset` の大小比較は包含関係です。
- 決して真にならない `==` / `in` は静的なエラーです（`[1] == (1,)`・`"a" in [1, 2]`）。
- ⚠ 条件にそのまま書けません（`if xs:` は静的なエラー）。`if len(xs) > 0:` か `if bool(xs):` と書きます。

---

## 辞書のキーとセットの要素

ほとんどの値をキーにできます。⚠ CPython と違い、リスト・セット・インスタンスもキーになります（中身で比べ、入れるときに写す）。

```ar
let by_pos = {(0, 1): "a", (2, 3): "b"}
let by_list = {[1, 2]: "x"}
print(by_pos[(0, 1)], by_list[[1, 2]])   # a x
print({3: "i", 3.0: "f"})                # {3: 'i', 3.0: 'f'}
```

- ⚠ 型の違う値は別のキーです（`3` と `3.0`、`1` と `True`。CPython では同じキー）。
- 次の値はキーにできません（実行時の `TypeError`。読むときと `in` でも同じ）:
  - `None` / `Undefined`
  - `NaN`（`(1, float("nan"))` のように中に入っていても）
  - `__eq__` があって `__hash__` が無いクラスのインスタンス
  - 入れ子が深すぎる値（64 段まで）

---

## 書き換えと属性

書き換えられるかは、型ではなく変数の属性で決まります。

```ar
fn add_one(mut xs: list[int]) -> None:
    xs.append(1)          # 呼び出し元のリストが変わる

mut ys = [0]
add_one(ys)
print(ys)                 # [0, 1]
freeze ys                 # ここから先は書き換えられない
```

- `let` / `const` の変数と `freeze` した変数には、要素の代入も書き換えるメソッド（`append`・`sort`・`update`・`add` など）の呼び出しも
  できません（静的なエラー）。
- **入れるときは写します。** フィールド・`append`・`xs[i] = v`・辞書・セット・リテラルに入れた値は、元の値と分かれます。
  あとで元の値を書き換えても、入れたほうは変わりません（CPython は共有する）。

```ar
mut row = [0]
mut grid = [row, row]
row.append(1)
grid[0].append(2)
print(row, grid)          # [0, 1] [[0, 2], [0]]
```

変数・仮引数・格納ごとの写し方は [02_variables.md](02_variables.md) の「値の渡し方のまとめ」にあります。

---

## Python とのやり取り

Python のモジュール（`import[py]`）が返す list / dict / set は、`py_list[T]` / `py_dict[K, V]` / `py_set[T]` という別の型です。
Python の側と共有したままで、操作の意味も Python と同じです。Arrow の型とは `=>` で変換します。

```ar
mut pl = [1, 2] => py_list[int]
let xs = pl => list[int]
```

- 変換せずに Arrow のリスト・辞書・セットを Python に渡すとエラーです。
- Python のオブジェクトなので `mut` で受けます。

詳しくは [10_imports.md](10_imports.md) の Python の節にあります。

---

## エラーの一覧

| 書き方 | いつ | エラー |
|---|---|---|
| `let xs: list = []` | 静的 | `BareContainerAnnotation`（要素の型が要る） |
| `list[int]` へ `xs.append("a")` / `d[1]`（キーは `str`） | 静的 | 型が合わない |
| `let` の変数への `xs.append(1)` | 静的 | `MutatingMethodOnImmutable` |
| `xs.push(1)`（無い名前） | 静的 | `NoSuchMember` |
| `s[0]`（セットの添字） | 静的 | 添字で読めない |
| `if xs:` | 静的 | 条件が `bool` でない |
| `xs[10]` / `t[10]` | 実行時 | `IndexError` |
| `d["z"]` / `s.remove(9)` | 実行時 | `KeyError` |
| `xs.remove(9)` / `xs.index(9)` | 実行時 | `ValueError` |
| `d[None] = 1` | 実行時 | `TypeError: None cannot be used as a dict key` |

---

## CPython との違い

| 項目 | Arrow | CPython |
|---|---|---|
| 要素を入れる・`copy()`・`xs * n` | 要素も写す | 要素を共有する |
| 反復中の書き換え | 始めた時点の要素を回す | リストは変更が見える・辞書とセットは `RuntimeError` |
| `keys()` / `values()` / `items()` | リスト（その時点の写し） | ビュー |
| セットの順序 | 入れた順 | ハッシュの順 |
| キー `3` と `3.0`・`1` と `True` | 別のキー | 同じキー |
| キーにできる値 | リスト・セットなども。`None` と `NaN` は不可 | ハッシュできる値（`None` と `NaN` も可） |
| `extend(it)` の途中の例外 | 元のまま | 途中まで足す |
| `if xs:` | 静的なエラー | 空でなければ真 |
| リストの分解 `a, b = xs` | `TypeError`（タプルだけ） | できる |
| `del xs[i]`・`del d[k]`・`d1 \| d2`・辞書の内包表記・セットの `update` | 無い | ある |

---

## 例題

[examples/collections/](../../examples/collections/) にあります。

| 内容 | 例題 |
|---|---|
| リスト | `list_methods.ar`・`list_concat_repeat.ar`・`slice_begin_step.ar`・`seq_ordering.ar` |
| タプル | `tuple_subscript.ar`・`set_tuple_copy_semantics.ar` |
| 辞書 | `dict_methods.ar`・`dict_constructor.ar`・`dict_items.ar`・`dict_key_types.ar` |
| セット・`fixed_list` | `frozenset.ar`・`fixed_list.ar` |
| 展開・内包表記 | `seq_spread.ar`・`dict_spread.ar`・`comprehension.ar` |
| 写し方・`freeze`・等値 | `store_copy_semantics.ar`・`freeze_collection.ar`・`equality_list_dict.ar` |

エラーになる形は、同じ名前に `_error` を付けたファイルです（無いものもあります）。
