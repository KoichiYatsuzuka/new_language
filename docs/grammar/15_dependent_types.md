# 値テンプレート・前提条件・タグ（制限付き依存型）

型に**値**（配列の長さ・行列の形・単位・列の名前など）や**条件**を書き、実行する前に照らし合わせます。

```ar
fn dot<|N: int|>(let a: list[float]<|N|>, let b: list[float]<|N|>) -> float:
    mut s = 0.0
    for i in range(N):
        s += a[i] * b[i]
    return s

dot([1.0, 2.0], [3.0, 4.0])          # 長さが同じ
dot([1.0, 2.0], [3.0])               # 静的エラー: 長さが 2 と 1
```

| 書き方 | 意味 | 節 |
|---|---|---|
| `list[T]<\|N\|>` / `C<\|3\|>` / `C<\|"m"\|>` | 値テンプレート（リストの長さ・クラスに付ける値） | [2](#2-値テンプレート--) |
| `fn f(..) {条件} -> T:` | 前提条件（呼ぶ側が示す） | [3](#3-前提条件--) |
| `tag Sorted by is_sorted` | タグ（関数で確かめる性質） | [4](#4-タグ) |
| `x assume Sorted` | 確かめずに、性質があるものとして扱う | [4.3](#43-assume) |
| `@checked` | 条件を実行時に確かめる版の関数を足す | [5.1](#51-checked) |

使い方の例は [7](#7-よくある書き方)、エラーの直し方は [8](#8-エラーの一覧と直し方)、構文の一覧は [9](#9-構文のまとめ) にあります。

- **使うかどうかは任意です。** 書かなければ、これまでと同じプログラムです。
- 条件は実行の前に照らし、**示せなければ静的エラー**です。実行時には確かめません（例外は [5](#5-実行時に確かめる場所)）。
- `f<|3|>(..)` と `f<|4|>(..)` のために関数やクラスを分けて作ることはありません。`C<|3|>` と `C<|4|>` は、実行時には同じクラスです。

---

## 1. 照らし合わせの規則

答えは 3 通りで、**合わない**と**不明**はどちらもエラーです（文面が違います）。

| 答え | エラーの種類 | 例 |
|---|---|---|
| 合う | — | `dot(xs, xs)` |
| 合わない | `ConditionFalse`（`condition not satisfied: ..`） | 長さ 2 と 3 |
| 不明 | `ConditionUnproven`（`cannot prove the condition: ..`） | 長さの分からない 2 つのリスト |

### 1.1 `if` で確かめる

「不明」は、呼ぶ前に確かめれば通ります。`if` の条件は、真の側では成り立ち、`else` の側では成り立たないものとして使います。
早期の `return` / `raise` の後も同じです。

```ar
fn use(let p: list[float], let q: list[float]) -> float:
    if len(p) != len(q):
        raise ValueError("length")
    return dot(p, q)                 # ここでは長さが同じ
```

- `and` / `or` / `not`・`while` の条件・`for i in range(n)` の `i` の範囲・`for x in xs` の回数も使います。
- 整数は、足し算・引き算・掛け算・`//`・`%`・`min` / `max`・`abs`・`len` と比較を扱います。長さは `+`・`*`・スライス・内包表記・
  `append` / `pop` などを通しても追います。
- 整数以外の値は、`==` / `!=` と、`float`・`str`・`bytes` の大小を扱います（[2.4](#24-同じ値とみなすもの)）。`match` の
  `case Color.Red:` のような腕も使えます。

### 1.2 `mut` の変数

`mut` の変数について分かったことは、中身や値が変わりうる所で消えます（代入・変更するメソッド・`mut` の仮引数に渡す・その変数を
書き換えうる関数を呼ぶ）。必要なら、`let` に写してから確かめます。

```ar
mut n = 3
fn change() -> None:
    n = 100

fn small(let k: int) {k < 10} -> int:
    return k

fn use2() -> int:
    let k = n                        # 写した値は変わらない
    if k < 10:
        change()
        return small(k)
    return 0
```

消えるのは、次のように**見えない所**で変わりうるときも同じです。

- 既定値・`@装飾子`・特殊メソッドなど、呼び出しの途中で走るコードが、その変数を書き換えうる。
- 関数の値（`f: function[..]`）に渡した。中で何をするか分からないので、書き換わったものとして扱います。
- Python に渡した。渡した後も Python が持ち続けて、いつでも書き換えうるので、`if` で確かめても次の行では使えません。`let ys = xs` と
  写してから確かめます。

---

## 2. 値テンプレート `<| |>`

### 2.1 関数

`fn` の名前の後に、使う値の名前と型を宣言します（型引数があれば `[T]<|N: int|>` の順）。値は、引数から決まります。

```ar
fn concat<|N: int, M: int|>(let a: list[float]<|N|>, let b: list[float]<|M|>) -> list[float]<|N + M|>:
    return a + b                     # 結果の長さも照らす

fn zeros<|N: int|>() {N >= 0} -> list[float]<|N|>:
    return [0.0 for i in range(N)]

let z = zeros<|3|>()                 # 引数から決まらないときは、呼ぶ所に書く
```

- 本体では `N` を、宣言した型の `let` として読めます。
- `<| |>` には、リテラル・値テンプレート・`let` の仮引数や変数・`const`・`enum` のメンバーと、その式を書けます（詳しくは
  [9](#9-構文のまとめ)）。`fn make(let n: int) {n >= 0} -> list[float]<|n|>` のように、普通の引数で結果の長さを表すこともできます。
- 引数から決まらないと `ValueArgUndetermined` です。

### 2.2 クラス

`class 名前<|N: int|>(基底):` と、基底の前に宣言します。`N` は `let` のフィールドになり、`p.N` で読めます。

```ar
class Particles<|N: int|>:
    mut x: list[float]<|N|>
    mut v: list[float]<|N|>

    fn step(mut self, let dt: float) -> None:
        for i in range(self.N):
            self.x[i] += self.v[i] * dt

mut p = Particles([0.0, 0.0], [1.0, 2.0])   # N は 2 に決まる
p.x[0] = 5.0                                # 要素は書ける
p.x = [1.0, 2.0]                            # 同じ長さなら替えられる
p.x.append(1.0)                             # 静的エラー: 長さは変えられない（SizedListResize）
```

- 自動の `__init__` では、`list[T]<|N|>` のフィールドの長さか、`Particles<|2|>(..)` と書いた値で決まります。
- 自分で書いた `__init__` では、一番外側で **1 回だけ** `self.N = 式` と代入します。`N` がリストの長さ（`list[T]<|N|>` のフィールド）
  なら、その時点で 0 以上と示せなければなりません（ほかのメソッドは `N >= 0` を使えます）。
- `C` は「`N` は分からない `C`」です。`C<|3|>` を `C` に渡せます。逆は、`if c.N == 3:` で確かめてから渡します。
- `Option[C<|3|>]`・`list[C<|3|>]`・`dict[str, C<|3|>]`・`tuple[..]` の中にも書けます。`mut` の `list[C<|3|>]` は、要素を足す・替える
  たびに照らします（リストの長さも要素の中に書けます。[2.5](#25-リストや辞書の要素の中の長さ)）。
- trait も `trait Vector<|N: int|>:` と値テンプレートを取れます（[3.2](#32-trait)）。
- メソッドの条件やフィールドの型の中では、`self.N` を `N` と書けます。

### 2.3 長さ以外の値

値テンプレートは長さでなくてもかまわず、**型は `int` でなくてもかまいません**。`str`・`bool`・`float`・`enum`・タプル・`list`・クラス・関数など、
どの型でも書けます。

```ar
enum Unit:
    Meter = 1
    Feet = 2

class Length<|U: Unit|>:
    let v: float

    fn __add__(let self, let o: Length<|U|>) -> Length<|U|>:
        return Length<|U|>(self.v + o.v)

let metres = Length<|Unit.Meter|>(1.0)
let feet = Length<|Unit.Feet|>(3.0)
let twice = metres + metres
metres + feet                        # 静的エラー: U が Unit.Meter と Unit.Feet
```

タプルで行列の形を 1 つの値テンプレートにまとめる例です。

```ar
class Array<|shape: tuple[int, int]|>:
    let xs: list[float]<|shape[0] * shape[1]|>

fn matmul<|a: int, b: int, c: int|>(let p: Array<|(a, b)|>, let q: Array<|(b, c)|>) {a >= 0 and c >= 0} -> Array<|(a, c)|>:
    return Array<|(a, c)|>([
        sum([p.xs[i * b + k] * q.xs[k * c + j] for k in range(b)]) for i in range(a) for j in range(c)
    ])

let p = Array<|(1, 2)|>([1.0, 2.0])
let q = Array<|(2, 1)|>([3.0, 4.0])
print(matmul(p, q).shape)            # (1, 1)
matmul(p, p)                         # 静的エラー: 2 つ目の行の数は 2 でなければならない
```

次の例は、単位の次数を整数の式で計算します。

```ar
class Quantity<|L: int, T: int|>:
    let v: float

    fn __add__(let self, let o: Quantity<|L, T|>) -> Quantity<|L, T|>:
        return Quantity<|L, T|>(self.v + o.v)

    fn __mul__<|A: int, B: int|>(let self, let o: Quantity<|A, B|>) -> Quantity<|L + A, T + B|>:
        return Quantity<|L + A, T + B|>(self.v * o.v)

let w = Quantity<|1, 0|>(3.0)
let area = w * w                     # Quantity<|2, 0|>
area + w                             # 静的エラー: L が 2 と 1
```

### 2.4 同じ値とみなすもの

`C<|a|>` と `C<|b|>` は、`a` と `b` の**中身が同じ値だと分かるとき**に同じ型です。

| 値 | 同じとみなす |
|---|---|
| 決まっている値（リテラル・定数・それらの式） | 中身が同じなら同じ。`"a" + "b"` と `"ab"`、`{"a", "b"}` と `{"b", "a"}`、`0.0` と `-0.0` は同じ。`1`・`True`・`1.0` は型が違うので別の値 |
| 決まっていない値（仮引数・フィールド・関数の結果） | 同じ変数から作ったものは同じ。文字列のつなぎ方の順や、`float` の足し算・掛け算の左右の順の違いは同じとみなす |
| `if a == b:` で確かめた値 | その枝の中では同じ |

```ar
class Column<|name: str|>:
    let xs: list[int]

fn join<|name: str|>(let a: Column<|name|>, let b: Column<|name|>) -> Column<|name|>:
    return Column<|name|>(a.xs + b.xs)

fn try_join(let a: Column, let b: Column) -> Option[Column]:
    if a.name == b.name:             # 名前は実行時にしか分からないので、確かめる
        return join(a, b)
    return None
```

- `==` で確かめても同じとはみなさないものがあります。自分で `__eq__` を書いたクラス（一部のフィールドだけを比べているかもしれない）と、
  `Any`・`Union`・trait の型の値です。同じ変数を使って `C<|v|>` を作ります。
- `Point(0, 0)` のように呼び出しで作る値は、`let` に入れてから名前を書きます。別々に作った 2 つは、`if p == q:` で確かめるまで同じとは
  みなしません。
- Python（`import[py]`）のオブジェクトは書き換えられるので、値テンプレートにできません（`ImmutablePythonObject`）。`str` や `float` のように
  Arrow の値になって返ってきたものは使えます。
- `int` でない値テンプレートは、引数の型に名前そのもの（`C<|name|>`）か、タプルの要素（`Array<|(a, b)|>`）で書いた所から決まります。
  `C<|name + "!"|>` からは決まりません（`int` は `C<|N + 1|>` からも決まります）。

### 2.5 リストや辞書の要素の中の長さ

`list`・`dict` の値・`tuple`・`Option` の中のリストにも、長さを書けます。

```ar
fn dot<|N: int|>(let a: list[float]<|N|>, let b: list[float]<|N|>) -> float:
    return sum([a[i] * b[i] for i in range(N)])

fn mat_vec<|N: int, M: int|>(let a: list[list[float]<|M|>]<|N|>, let v: list[float]<|M|>) -> list[float]<|N|>:
    return [dot(row, v) for row in a]             # どの行も長さ M

mat_vec([[1.0, 2.0], [3.0, 4.0]], [1.0, 1.0])     # [3.0, 7.0]
mat_vec([[1.0, 2.0], [3.0]], [1.0, 1.0])          # 静的エラー: 長さが 1 の行がある

mut table: dict[str, list[int]<|2|>] = {"a": [1, 2]}
table["b"] = [3, 4]
table["b"] = [3]                                  # 静的エラー: 長さが 1
table["a"].append(3)                              # 静的エラー: 要素の長さは変えられない
```

長さが実行時にしか分からない入れ子のリストは、型テストで確かめます。すべての要素の長さを見ます。

```ar
fn trace(let rows: list[list[float]]) -> float:
    let n = len(rows)
    if rows is list[list[float]<|n|>]:            # どの行の長さも n
        return sum([rows[i][i] for i in range(n)])
    raise ValueError("not a square matrix")
```

- 型テストが確かめるのは、リストか辞書かと、長さだけです。要素の型（`float`）は、変数の型から分かっているときに書けます。
- 要素の中の長さだけに現れる値テンプレート（下の `M`）は、最初の要素から決まります。本体が `M` を読む関数に、空かもしれないリストを渡すと
  `ValueArgUndetermined` です。`if len(rows) > 0:` で確かめるか、`width<|0, 4|>([])` と書いて渡します。`mat_vec` のように、ほかの引数からも
  決まるか、本体が読まなければ、空のリストも渡せます。

  ```ar
  fn width<|N: int, M: int|>(let rows: list[list[float]<|M|>]<|N|>) -> int:
      return M
  ```

- 長さを書いていない `mut` の仮引数（`mut a: list[list[float]]`）に渡すと、その中で行の長さが変わりうるので、呼んだ後は長さが分からなくなります。
  仮引数にも `<|M|>` を書けば残ります。

---

## 3. 前提条件 `{ }`

`()` と `->` の間に、呼ぶ側が示す条件を書きます。本体では、成り立つものとして使います。

```ar
fn get<|N: int|>(let a: list[int]<|N|>, let i: int) {0 <= i and i < N} -> int:
    return a[i]

fn use3(let j: int) -> int:
    if j >= 0 and j < 3:
        return get([1, 2, 3], j)
    return 0
```

- 書けるのは、仮引数・値テンプレート・フィールド（`self.n`）などを使った `bool` の式です（`{mode == "r" or mode == "w"}`・`{x >= 0.0}` など。詳しくは
  [3.1](#31-条件に書ける式)）。
- 条件が表すのは、呼んだ時点の値です。`fn shrink(mut xs: list[int]) {len(xs) > 0}` の中で `xs.pop()` した後は、`len(xs) > 0` とは限りません。
- `{ }` を書いた関数は、必ず名前で直接呼びます（[6](#6-書けない場所)）。

### 3.1 条件に書ける式

比較と `and` / `or` / `not` のほかに、関数の呼び出し・`in`・`is`・添字も書けます。

```ar
fn is_even(let n: int) -> bool:
    return n % 2 == 0

fn half(let n: int) {is_even(n)} -> int:
    return n // 2

fn price(let prices: dict[str, int], let name: str) {name in prices} -> int:
    return prices[name]

fn next_of(let n: Option[int]) {n is not None} -> int:
    return n + 1                     # 本体では int

fn divide(let xs: list[int], let i: int, let k: int) {0 <= i and i < len(xs) and xs[i] != 0} -> int:
    return k // xs[i]

fn use4(let n: int, let prices: dict[str, int]) -> int:
    if is_even(n) and "tea" in prices:
        return half(n) + price(prices, "tea")
    return half(n + 1)               # 静的エラー: is_even(n + 1) を確かめていない
```

- 呼べるのは、**答えが引数だけで決まる関数**です。組み込みの関数・メソッド（`s.startswith("a")`・`sorted(xs)` など）も、そうなら書けます。変わりうる大域の変数を
  読む関数、引数を書き換える関数、入出力や `random` を使う関数、ジェネレータ、外部言語の関数は `UnsupportedCondition` です。
- 呼ぶ側で示すには、**同じ関数を同じ値で**呼んで確かめます。関数の本体は調べないので、`n = 4` と分かっていても `is_even(n)` は `if` で確かめます。
- `n is not None` のような型テストは、普通の `if` と同じに、その後の条件と本体で型を絞り込みます。
- 内包表記と、引数の数が同じ別の `fn`（オーバーロード）がある関数の呼び出しは書けません。

### 3.2 trait

trait のメソッドにも条件を書けます。trait の型の値を通した呼び出しは、**trait に書いた条件**で照らします。trait は、クラスと同じように値テンプレートも
取れます。

```ar
trait Vector<|N: int|>:
    fn at(let self, let i: int) {0 <= i and i < N} -> float:
        ...

    fn sum(let self) -> float:
        mut s = 0.0
        for i in range(self.N):
            s += self.at(i)
        return s

class Vec2(Vector<|2|>):             # 基底に値を書く
    let x: float
    let y: float

    fn at(let self, let i: int) {0 <= i and i < N} -> float:
        if i == 0:
            return self.x
        return self.y

class Values<|N: int|>(Vector<|N|>):
    let xs: list[float]<|N|>

    fn at(let self, let i: int) {0 <= i and i < N} -> float:
        return self.xs[i]

fn dot<|N: int|>(let a: Vector<|N|>, let b: Vector<|N|>) -> float:
    return sum([a.at(i) * b.at(i) for i in range(N)])

dot(Vec2(1.0, 2.0), Values([3.0, 4.0]))         # 別のクラスでも、長さが同じなら渡せる
dot(Vec2(1.0, 2.0), Values([3.0]))              # 静的エラー: N が 2 と 1
```

- 実装するメソッドは、trait が許す呼び出しを**全部受け取り**、trait が約束した結果（長さ・タグ）を返さなければなりません。条件は緩くてもよく、
  厳しくすると、クラスの側が `ConditionFalse` / `ConditionUnproven` になります。
- `trait Vector<|N: int|>` を実装するクラスは、基底に必ず値を書きます（`class Vec2(Vector)` は `MisplacedValueArgs`）。`N` はクラスのフィールドになり、
  `v.N` で読めます。`self.N = ..` の代入は要らず、書けません。
- 型としての `Vector` は「`N` は分からない `Vector`」です。`if v.N == 2:` で確かめると `Vector<|2|>` に渡せます。
- 同じ名前が別の意味になる形は `MisplacedValueArgs` です。trait の `N` と同じ名前のメンバーをクラスに書く、同じ名前の値テンプレートを持つ trait を 2 つ
  実装する、クラスの値テンプレート `N` と別の値を trait の `N` に渡す（`class C<|N: int|>(Vector<|N + 1|>)`）、など。

### 3.3 protocol

protocol のメソッドにも、条件と、結果の長さ・タグを書けます。

```ar
protocol Indexed:
    fn size(let self) -> int:
        ...

    fn get(let self, let i: int) {0 <= i and i < self.size()} -> int:
        ...

class Squares:
    let n: int

    fn size(let self) -> int:
        return self.n

    fn get(let self, let i: int) {0 <= i} -> int:      # 条件は緩くてもよい
        return i * i

fn last(let xs: Indexed) {xs.size() > 0} -> int:
    return xs.get(xs.size() - 1)
```

- 満たすかどうかは、trait の実装と同じ規則で決まります。protocol の条件より厳しいメソッドを持つクラスは、その protocol を満たしません
  （`ProtocolConformanceFailed`）。実行時の `x is Indexed` も同じ答えになります。
- protocol そのものは値テンプレートを取れません（`protocol P<|N: int|>` は `ParseError`）。フィールドの型にも `<| |>` は書けません。

---

## 4. タグ

並んでいる・偶数であるなどの性質に、**確かめる関数**を決めて名前を付けます。`{is_sorted(xs)}` と書く前提条件と違い、性質が値の型に付くので、
戻り値・フィールド・`list` の要素でも持ち回れます。

```ar
fn is_sorted(let xs: list[int]) -> bool:
    for i in range(1, len(xs)):
        if xs[i - 1] > xs[i]:
            return False
    return True

tag Sorted by is_sorted

fn search(let xs: Intersection[list[int], Sorted], let key: int) -> int:
    return xs.index(key)
```

- `tag 名前 by 関数` は、モジュールの一番外側に書きます。関数は、`let` の仮引数を 1 つ取って `bool` を返す、最上位の普通の `fn` です。
- 型では `Intersection[元の型, タグ]` と書きます（タグは 2 つ以上並べられます）。タグだけを型にはできません。
- タグの付いた値は、元の型の値としてそのまま使えます。

### 4.1 性質が分かる所

```ar
fn use4(let raw: list[int]) -> int:
    if is_sorted(raw):
        return search(raw, 5)        # 確かめたので渡せる
    return search(raw, 5)            # 静的エラー（CallArgTypeMismatch）
```

- `if not is_sorted(raw): return ..` の後・`is_sorted(a) and is_sorted(b)`・`while` の条件も使えます。
- タグの付いた型の引数・フィールド・戻り値・`list` の要素は、始めからその性質を持ちます。写しも、書き換えるまでは引き継ぎます。
- 関数を調べて「実は並んでいる」と見抜くことはありません。`is_sorted` を中で呼ぶ別の関数で確かめても、性質は付きません。

### 4.2 `mut` とタグ

中身を書き換えられる値（`list` やクラスのインスタンス）の `mut` の変数・仮引数・フィールドの型には、タグを書けません（書き換えると性質が
消えるため）。`int` や `str` は値そのものが変わらないので書けます。その場合は、代入のたびに照らします。

### 4.3 `assume`

`x assume Sorted` は `x` そのもので、性質があるものとして扱います。確かめないので、間違っていれば間違ったまま進みます。

```ar
fn sort(let xs: list[int]) -> Intersection[list[int], Sorted]:
    return sorted(xs) assume Sorted
```

`arrow --check-assume file.ar`（または環境変数 `AR_CHECK_ASSUME=1`）で実行すると、`assume` のたびに関数を呼んで確かめ、偽なら
`AssertionError` にします。開発中の確認用です（コンパイル済みのモジュールの機械語も使わなくなるので遅くなります）。
`arrow.exe` なしで動くプログラム（`--standalone`・`--standalone-exe`）は、作るときに `AR_CHECK_ASSUME=1` を付けておくと、走らせるたびに確かめます。

`assume` で付けられるのはタグだけです。長さと `{ }` の条件は `if` で確かめます。

---

## 5. 実行時に確かめる場所

静的に照らせない所からの呼び出しは、実行時に確かめます。合わなければ `ValueError` です。

- Python（`import[py]`）からの、Arrow のオブジェクトのメソッドの呼び出しと属性への代入
- `getattr(obj, "名前")(..)` と `setattr(obj, "名前", 値)`

実行時に確かめられない条件（`Option[..]` の中の値テンプレート・タグなど）を持つメソッドを、ここから呼ぶと `TypeError` です。

普通の添字 `xs[i]` は、`<| |>` を書いても、これまでどおり実行時に範囲を確かめます。

### 5.1 `@checked`

関数の前に `@checked` と書くと、条件を実行時に確かめてから呼ぶ関数 `<名前>_checked` が足されます。元の関数は変わりません。

```ar
@checked
fn mean<|N: int|>(let xs: list[float]<|N|>) {N > 0} -> float:
    return sum(xs) / float(N)

fn report(let xs: list[float]) -> float:
    return mean_checked(xs)          # 示さなくてよい。空なら ValueError: `mean` requires `N > 0`
```

- 確かめるのは、前提条件・長さやクラスの値テンプレートの一致・タグです。結果の長さとタグは残ります。
- メソッドにも付けられます（`__init__` は除く）。`static` / `class_method` / `private` と型引数も、元と同じです。
- trait のメソッドにも、本体の無いものを含めて付けられます。`v.at_checked(i)` は、trait の条件を確かめてから、実装したクラスの `at` を呼びます
  （trait の `static` / `class_method` には付けられません）。
- 引数から決まらない値テンプレートは、`zeros_checked<|3|>()` と書きます。
- 付けられないもの（`MetaError`）: 条件の無い関数、`gen` とクラス、`...` の仮引数を持つ関数、実行時に確かめられない条件、後ろで宣言したタグやクラスを使う関数。
- 組み込みの[メタ関数](14_metafunctions.md#7-装飾子-装飾子名)です。同じファイルに自分で `checked` というメタ関数を書くと、そちらを使います。
- 例外の代わりに `None` を返すなど、別の形が要るときは、メタ関数で `m.conditions` を読んで作れます
  （[14_metafunctions.md 5.4](14_metafunctions.md#54-条件-conditions)）。

---

## 6. 書けない場所

照らし合わせが抜ける使い方は、静的エラーにしています。

| 使い方 | エラー |
|---|---|
| 条件を持つ関数・クラスを値にする（`let f = get`・`map(get, ..)`）、`@装飾子` を付ける、オーバーロードする | `ConditionLost` |
| 言語が暗黙に呼ぶ特殊メソッド（`__lt__`・`__eq__`・`__len__`・`__iter__` など）に条件を書く。書けるのは `__init__`・`__call__`・`__getitem__`・`__setitem__` と、算術・ビット演算の `__add__` など | `ConditionLost` |
| `gen` / `async`・`static mut`・クラスの `const`・`new_type`・`=>` / `mustbe`・関数の型・テンプレートの型引数・protocol とそのフィールドの `<\| \|>` | `MisplacedValueArgs` / 構文エラー |
| タグの型テスト（`x is Sorted`・`match` の腕）・値としてのタグ・関数の型の中のタグ | `MisplacedTag` |
| 引数から決まらない値テンプレートを、本体が読むメソッド | `ValueArgUndetermined` |

- 仮引数の既定値・クラスの `const` / `static mut` の初期値・`@装飾子(..)` の引数の中の呼び出しも、書いた呼び出しと同じに照らします。
  trait の既定のメソッドの本体は trait の所で照らします（型引数を取る trait では、実装するクラスごとに照らします）。
- 長さを書いた `mut` の仮引数に、呼んでいる間にほかの所から変わりうる変数を渡すことはできません。
- `async` のタスクと呼び出し元が同じ `mut` の値を同時に書き換える形（データ競合）は、照らし合わせの対象外です。
- メタ関数の中の `reflect(x).type` / `.return_type` は、`<| |>` もタグも残した型です。差し込んだ先でその名前（`N`）が見えなければ、展開時のエラーです
  （[14_metafunctions.md](14_metafunctions.md)）。`reflect(V<|3|>)` は `N` に `3` を与えたメタ情報です。

---

## 7. よくある書き方

どれも、そのまま 1 つのファイルで動く例です。

### 7.1 外から来たデータを、確かめてからクラスに入れる

長さの分からないデータは、入口で 1 回だけ確かめます。クラスに入れた後は、長さが同じことを確かめ直す必要がありません。

```ar
class Table<|N: int|>:
    let names: list[str]<|N|>
    let prices: list[float]<|N|>

    fn price(let self, let i: int) {0 <= i and i < N} -> float:
        return self.prices[i]

fn load(let names: list[str], let prices: list[float]) -> Table:
    if len(names) != len(prices):
        raise ValueError("the columns have different lengths")
    return Table(names, prices)      # N は len(names)

fn total(let t: Table) -> float:
    mut s = 0.0
    for i in range(t.N):
        s += t.price(i)              # range(t.N) なので範囲の中
    return s

print(total(load(["a", "b"], [1.5, 2.0])))   # 3.5
```

### 7.2 行列の形

要素の数を `R * C` と書くと、行と列の取り違えも静的エラーになります。

```ar
class Mat<|R: int, C: int|>:
    let a: list[float]<|R * C|>

    fn at(let self, let i: int, let j: int) {0 <= i and i < R and 0 <= j and j < C} -> float:
        return self.a[i * self.C + j]

fn mul<|R: int, K: int, C: int|>(let x: Mat<|R, K|>, let y: Mat<|K, C|>) {R >= 0 and C >= 0} -> Mat<|R, C|>:
    let out = [sum([x.at(i, k) * y.at(k, j) for k in range(K)]) for i in range(R) for j in range(C)]
    return Mat<|R, C|>(out)

let a = Mat<|2, 3|>([1.0, 2.0, 3.0, 4.0, 5.0, 6.0])
let b = Mat<|3, 1|>([1.0, 1.0, 1.0])
print(mul(a, b).a)                   # [6.0, 15.0]
```

`mul(a, a)` は静的エラーです（``argument `y` of `mul` must have `R` 3, but its `R` is 2``）。

`mul` の `{R >= 0 and C >= 0}` は、`range(R)` の回数が `R` に等しいことを示すために要ります（負なら 0 回）。`list[T]<|N|>` のように長さが
`N` そのものなら `N >= 0` は書かなくても分かりますが、`R * C` からは `R` と `C` のそれぞれが 0 以上とは言えません。

### 7.3 決まった長さのときだけ、専用の関数を使う

```ar
fn dot3(let a: list[float]<|3|>, let b: list[float]<|3|>) -> float:
    return a[0] * b[0] + a[1] * b[1] + a[2] * b[2]

fn dot<|N: int|>(let a: list[float]<|N|>, let b: list[float]<|N|>) -> float:
    if N == 3:
        return dot3(a, b)            # a も b も長さ 3 と分かる
    return sum([a[i] * b[i] for i in range(N)])

print(dot([1.0, 2.0, 3.0], [1.0, 1.0, 1.0]), dot([1.0], [2.0]))   # 6.0 2.0
```

### 7.4 並んでいるリストだけを受け取る

長さの条件とタグは、一緒に使えます。

```ar
fn is_sorted(let xs: list[int]) -> bool:
    return xs == sorted(xs)

tag Sorted by is_sorted

fn sort(let xs: list[int]) -> Intersection[list[int], Sorted]:
    return sorted(xs) assume Sorted  # sorted の結果なので、確かめなくてよい

fn median(let xs: Intersection[list[int], Sorted]) {len(xs) > 0} -> int:
    return xs[len(xs) // 2]

fn middle(let raw: list[int]) -> Option[int]:
    let xs = sort(raw)
    if len(xs) == 0:
        return None
    return median(xs)

print(middle([5, 1, 9]), middle([]))   # 5 None
```

### 7.5 `mut` のフィールドで確かめる

書き換える前に `let` へ写しておくと、書き換えた後も条件が残ります。

```ar
fn nth(let xs: list[int], let i: int) {0 <= i and i < len(xs)} -> int:
    return xs[i]

class Buffer:
    mut data: list[int]
    mut pos: int

    fn peek(let self) -> int:
        let i = self.pos
        if 0 <= i and i < len(self.data):
            return nth(self.data, i)
        return -1

    fn take(mut self) -> int:
        let i = self.pos
        if 0 <= i and i < len(self.data):
            self.pos += 1
            return nth(self.data, i)
        return -1

mut b = Buffer([3, 4], 1)
print(b.peek(), b.take(), b.take())   # 4 4 -1
```

### 7.6 実行時のエラーにする

入力の値のように、合わないことが普通に起こる所では、`@checked` の版を呼びます。

```ar
@checked
fn nth(let xs: list[int], let i: int) {0 <= i and i < len(xs)} -> int:
    return xs[i]

fn ask(let xs: list[int], let text: str) -> str:
    try:
        return str(nth_checked(xs, int(text)))
    except ValueError as e:
        return str(e)

print(ask([1, 2, 3], "2"))           # 3
print(ask([1, 2, 3], "7"))           # `nth` requires `i < len(xs)`
```

---

## 8. エラーの一覧と直し方

| 種類 | 文面の例 | 直し方 |
|---|---|---|
| `ConditionFalse` | ``condition not satisfied: `mean` requires `N > 0`, but here `N` is 0`` | 必ず合わない呼び出しです。渡す値か条件を直す |
| `ConditionUnproven` | ``cannot prove the condition: `mean` requires `N > 0`, and here `N` is len(p) (check it with `if` first)`` | 呼ぶ前に `if` で確かめる。呼ぶ側の関数にも同じ条件を書く。`@checked` の版を呼ぶ |
| `ConditionUnproven`（受け手の型が不明） | ``.. the type of the value is not known; annotate it`` | 受け手の変数や仮引数に型を書く |
| `CallArgTypeMismatch` | `argument 0 of 'search' expects 'Intersection[list[int], Sorted]' but got 'list[int]'` | タグの関数で確かめるか、`assume` を付ける |
| `ValueArgUndetermined` | ``cannot determine the value template 'N' of 'zeros' from the arguments; write it explicitly: `zeros<\|..\|>(..)` `` | 呼ぶ所に `<\|3\|>` と書く。メソッドでは `int` の普通の仮引数にする。書いた `__init__` では `self.N = ..` を 1 回書く |
| `SizedListResize` | ``append() may change the length of 's.x', whose length is fixed by `<\|..\|>` `` | 長さを変えるリストには長さを書かない。新しいリストを作って渡す |
| `UnsupportedCondition` | ``'small(n)' cannot be used in a precondition or a value template: the result of `small` is not decided by its arguments alone: it reads `limit`, which may change`` | 文面の理由を見て、答えが引数だけで決まる関数にする（変わる値は引数で渡す）。`<\| \|>` の中の呼び出しは、`let` に入れて名前を書く |
| `MisplacedValueArgs` | ``value templates `<\|..\|>` cannot be written on 'Vector': it takes 1 value template(s), got 0`` | その場所には書けない（[6](#6-書けない場所)）。trait を実装するクラスの基底には値を書く（[3.2](#32-trait)） |
| `MisplacedTag` | ``the tag 'Sorted' cannot be used here: write the type it belongs to: `Intersection[.., Sorted]` `` | `Intersection[元の型, タグ]` と書く。`mut` の束縛なら `let` にする |
| `ConditionLost` | `'mean' has value templates, tags or a precondition, so it cannot be used as a value ..; call it directly` | 直接呼ぶ。値として要るなら、`@checked` の版か、条件の無い関数で包んで渡す |

構文のエラー（`ParseError`）になるもの:

- `<|N|>`（宣言に型が無い）・`<||>`・空の `{}`
- 値テンプレートと同じ名前の仮引数・型引数・フィールド・メソッド
- `gen` の `<| |>` と `{ }`
- 関数やブロックの中の `tag`
- 比較の連鎖 `{0 <= i < n}`（Arrow の比較は 1 つずつ。`{0 <= i and i < n}` と書く）

---

## 9. 構文のまとめ

`[ ]` は省略できる部分、`..` は繰り返しです。

```
関数の宣言            fn 名前 [型引数の宣言] [値テンプレートの宣言] ( 仮引数 ) [前提条件] -> 型 :
クラスの宣言          class 名前 [型引数の宣言] [値テンプレートの宣言] [( 基底 )] :
trait の宣言          trait 名前 [型引数の宣言] [値テンプレートの宣言] :
基底                  trait の名前 [ [ 型 , .. ] ] [ <| 値の式 , .. |> ]
値テンプレートの宣言  <| 名前 : 型 , .. |>
前提条件              { 条件 }
型                    リストの型かクラス <| 値の式 , .. |>
                      Intersection[ 型 , タグ , .. ]
呼び出し              関数かクラス <| 値の式 , .. |> ( 引数 )
タグの宣言            tag 名前 by 関数の名前
assume                式 assume タグ
```

- **条件**: `bool` の値・値の式の比較・`in` / `not in`・型テスト（`x is T`・`x is not None`）と、それらの `and` / `or` / `not`。値の式のほかに、答えが引数だけで
  決まる関数・メソッドの呼び出し、変わりうるリストや辞書の要素（`xs[i]`・`d[k]`）・スライス・`set` の演算・整数のビット演算・クラスの演算子も使えます
  （[3.1](#31-条件に書ける式)）。
  - `==` `!=` は、`int`・`bool`・`str`・`bytes`・`enum`・`float`・`complex`・型の値と、それらを持つタプル・`list`・クラスに使えます。ただし、
    `float` を中に持つ容器やクラス（`NaN` は自分とも等しくない）・関数・`Option` / `Union` / `Any` には使えません。
    自分の `__eq__` を持つクラスは、`{ }` の中だけで使えます。
  - `<` `<=` `>` `>=` は、`int`・`float`・`str`・`bytes` に使えます。
- **値の式**: リテラル・`None`・仮引数・値テンプレート・`let` / `const` の変数・`enum` のメンバー・関数やクラスの名前・フィールド・タプル
  `(a, b)`・リスト `[a, b]`・タプルとリストの定数の添字（`shape[0]`）・`len(x)`・`int` の `min(a, b)` / `max(a, b)` と、演算子。
  - `int` の `**` の指数とシフトの幅は、定数だけです。リストの長さ `list[T]<|..|>` は `int` の式だけです。
  - `set` と `dict` は、リテラルだけを並べたもの（`{"a", "b"}`・`{"a": 1}`）か、変数の名前です。
  - `<| |>` の中では、ほかの呼び出し（関数の呼び出し・クラスの生成）は書けません。`let` に入れて、その名前を書きます。
- `<| |>` の中では、`mut` の仮引数は使えません（値が変わっても型は残るため）。`{ }` の中では使えて、**呼んだ時点の値**を表します。
- `tag`・`by`・`assume` は予約語ではなく、変数の名前にも使えます。
- `assume` は `+` などの演算より弱く結び付きます（`a + 2 assume Pos` は `(a + 2) assume Pos`）。比較の右側に書くときは括弧が要ります
  （`x == (y assume Pos)`）。

---

## 10. できること・できないこと

- 呼び出しの結果を、そのまま型に書くことはできません（`C<|make(1)|>`）。`let` に入れて名前を書きます（前提条件 `{ }` の中には書けます）。
- 証明を書く構文はありません。示せないときに書くのは、`if` による確認・タグ・`assume` です。
- 関数の本体を、呼ぶ側が調べることはありません。呼ぶ側が使えるのは、宣言（結果の型の `<| |>` とタグ）に書いたことだけです。
  `fn half(let n: int) -> int` の結果が 0 以上であることは、本体から明らかでも分かりません。
- 条件が複雑になりすぎると「不明」になります。途中の値を `let` に分けて `if` で確かめると、示せるようになることがあります。
- 値テンプレートを持つクラスは、`N` をフィールドとして 1 つ持ちます。生成には、`let n: int` を 1 つ足したクラスと同じだけ余分に時間が
  かかります。メソッドの呼び出しと、条件を持つ関数の呼び出しは遅くなりません。

---

## 例題

- [examples/typing/dependent_types.ar](../../examples/typing/dependent_types.ar)・[dependent_types_error.ar](../../examples/typing/dependent_types_error.ar)
- [examples/typing/dependent_nested.ar](../../examples/typing/dependent_nested.ar)（要素の中の長さ）・[dependent_nested_error.ar](../../examples/typing/dependent_nested_error.ar)
- [examples/typing/dependent_conditions.ar](../../examples/typing/dependent_conditions.ar)（条件の中の呼び出し・`in`・`is`）・[dependent_conditions_error.ar](../../examples/typing/dependent_conditions_error.ar)
- [examples/typing/dependent_traits.ar](../../examples/typing/dependent_traits.ar)（trait と protocol）・[dependent_traits_error.ar](../../examples/typing/dependent_traits_error.ar)
- [examples/typing/tags.ar](../../examples/typing/tags.ar)・[tags_error.ar](../../examples/typing/tags_error.ar)
