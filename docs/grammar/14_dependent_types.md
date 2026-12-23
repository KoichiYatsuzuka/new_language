# 値テンプレート・前提条件・タグ（制限付き依存型）

型に**整数の値**（配列の長さ・行列の形・単位の次数など）や**条件**を書き、実行する前に照らし合わせます。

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
| `list[T]<\|N\|>` / `C<\|3\|>` | 値テンプレート（リストの長さ・クラスの整数） | [2](#2-値テンプレート--) |
| `fn f(..) {条件} -> T:` | 前提条件（呼ぶ側が示す） | [3](#3-前提条件--) |
| `tag Sorted by is_sorted` | タグ（関数で確かめる性質） | [4](#4-タグ) |
| `x assume Sorted` | 確かめずに、性質があるものとして扱う | [4.3](#43-assume) |
| `!checked` | 条件を実行時に確かめる版の関数を足す | [5.1](#51-checked) |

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
- 扱えるのは整数の足し算・引き算・掛け算・`//`・`%`・`min` / `max`・`abs`・`len` と比較です。長さは `+`・`*`・スライス・内包表記・
  `append` / `pop` などを通しても追います。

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

`fn` の名前の後に、使う整数を宣言します（型引数があれば `[T]<|N: int|>` の順）。値は、引数から決まります。

```ar
fn concat<|N: int, M: int|>(let a: list[float]<|N|>, let b: list[float]<|M|>) -> list[float]<|N + M|>:
    return a + b                     # 結果の長さも照らす

fn zeros<|N: int|>() {N >= 0} -> list[float]<|N|>:
    return [0.0 for i in range(N)]

let z = zeros<|3|>()                 # 引数から決まらないときは、呼ぶ所に書く
```

- 本体では `N` を `int` の `let` として読めます。
- `<| |>` には、整数・値テンプレート・`let` の整数の仮引数と、その式を書けます。`fn make(let n: int) {n >= 0} -> list[float]<|n|>` のように、
  普通の引数で結果の長さを表すこともできます。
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
  たびに照らします。
- メソッドの条件やフィールドの型の中では、`self.N` を `N` と書けます。

### 2.3 長さ以外の値

値テンプレートは長さでなくてもかまいません。次の例は単位の次数です。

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

- 書けるのは、整数と `bool` の仮引数・値テンプレート・`len(..)`・フィールド（`self.n`）を使った比較と、`and` / `or` / `not` です（詳しくは
  [9](#9-構文のまとめ)）。関数の呼び出し・文字列や `float` の比較などは `UnsupportedCondition` です。
- 条件が表すのは、呼んだ時点の値です。`fn shrink(mut xs: list[int]) {len(xs) > 0}` の中で `xs.pop()` した後は、`len(xs) > 0` とは限りません。
- `{ }` を書いた関数は、必ず名前で直接呼びます（[6](#6-書けない場所)）。

---

## 4. タグ

式で書けない性質（並んでいる・偶数である …）は、**確かめる関数**を決めて名前を付けます。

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

`assume` で付けられるのはタグだけです。長さと `{ }` の条件は `if` で確かめます。

---

## 5. 実行時に確かめる場所

静的に照らせない所からの呼び出しは、実行時に確かめます。合わなければ `ValueError` です。

- Python（`import[py]`）からの、Arrow のオブジェクトのメソッドの呼び出しと属性への代入
- `getattr(obj, "名前")(..)` と `setattr(obj, "名前", 値)`

実行時に確かめられない条件（`Option[..]` の中の値テンプレート・タグなど）を持つメソッドを、ここから呼ぶと `TypeError` です。

普通の添字 `xs[i]` は、`<| |>` を書いても、これまでどおり実行時に範囲を確かめます。

### 5.1 `!checked`

関数の前に `!checked` と書くと、条件を実行時に確かめてから呼ぶ関数 `<名前>_checked` が足されます。元の関数は変わりません。

```ar
!checked
fn mean<|N: int|>(let xs: list[float]<|N|>) {N > 0} -> float:
    return sum(xs) / float(N)

fn report(let xs: list[float]) -> float:
    return mean_checked(xs)          # 示さなくてよい。空なら ValueError: `mean` requires `N > 0`
```

- 確かめるのは、前提条件・長さやクラスの値テンプレートの一致・タグです。結果の長さとタグは残ります。
- メソッドにも付けられます（`__init__` は除く）。`static` / `class_method` / `private` と型引数も、元と同じです。
- 引数から決まらない値テンプレートは、`zeros_checked<|3|>()` と書きます。
- 付けられないもの（`MetaError`）: 条件の無い関数、`gen` とクラス、`...` の仮引数を持つ関数、実行時に確かめられない条件
  （`list` の要素の中の長さなど）、後ろで宣言したタグやクラスを使う関数。
- 組み込みの[メタ関数](13_metafunctions.md#7-装飾子-装飾子名)です。同じファイルに自分で `checked` というメタ関数を書くと、そちらを使います。
- 例外の代わりに `None` を返すなど、別の形が要るときは、メタ関数で `m.conditions` を読んで作れます
  （[13_metafunctions.md 5.4](13_metafunctions.md#54-条件-conditions)）。

---

## 6. 書けない場所

照らし合わせが抜ける使い方は、静的エラーにしています。

| 使い方 | エラー |
|---|---|
| 条件を持つ関数・クラスを値にする（`let f = get`・`map(get, ..)`）、`@装飾子` を付ける、オーバーロードする | `ConditionLost` |
| 条件を trait のメソッドの宣言に書く・条件を持つメソッドで trait のメソッドを実装する | `ConditionLost` |
| 言語が暗黙に呼ぶ特殊メソッド（`__lt__`・`__eq__`・`__len__`・`__iter__` など）に条件を書く。書けるのは `__init__`・`__call__`・`__getitem__`・`__setitem__` と、算術・ビット演算の `__add__` など | `ConditionLost` |
| 条件を持つメソッドを、protocol の適合に使う | `ProtocolConformanceFailed` |
| `gen` / `async`・`static mut`・クラスの `const`・`new_type`・`=>` / `mustbe`・関数の型・テンプレートの型引数の中の `<\| \|>` | `MisplacedValueArgs` / 構文エラー |
| `list` / `dict` の要素の中の長さ（`list[list[int]<\|3\|>]`） | `MisplacedValueArgs` |
| タグの型テスト（`x is Sorted`・`match` の腕）・値としてのタグ・関数の型や trait の中のタグ | `MisplacedTag` |
| 引数から決まらない値テンプレートを、本体が読むメソッド | `ValueArgUndetermined` |

- 仮引数の既定値・クラスの `const` / `static mut` の初期値・`@装飾子(..)` の引数の中の呼び出しも、書いた呼び出しと同じに照らします。
  trait の既定のメソッドの本体は、実装するクラスがあるときに照らします。
- 長さを書いた `mut` の仮引数に、呼んでいる間にほかの所から変わりうる変数を渡すことはできません。
- `async` のタスクと呼び出し元が同じ `mut` の値を同時に書き換える形（データ競合）は、照らし合わせの対象外です。
- メタ関数の中の `^x.type` は、`<| |>` を除いた型です（タグは残ります）。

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

入力の値のように、合わないことが普通に起こる所では、`!checked` の版を呼びます。

```ar
!checked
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
| `ConditionUnproven` | ``cannot prove the condition: `mean` requires `N > 0`, and here `N` is len(p) (check it with `if` first)`` | 呼ぶ前に `if` で確かめる。呼ぶ側の関数にも同じ条件を書く。`!checked` の版を呼ぶ |
| `ConditionUnproven`（受け手の型が不明） | ``.. the type of the value is not known; annotate it`` | 受け手の変数や仮引数に型を書く |
| `CallArgTypeMismatch` | `argument 0 of 'search' expects 'Intersection[list[int], Sorted]' but got 'list[int]'` | タグの関数で確かめるか、`assume` を付ける |
| `ValueArgUndetermined` | ``cannot determine the value argument 'N' of 'zeros' from the arguments; write it explicitly: `zeros<\|..\|>(..)` `` | 呼ぶ所に `<\|3\|>` と書く。メソッドでは `int` の普通の仮引数にする。書いた `__init__` では `self.N = ..` を 1 回書く |
| `SizedListResize` | ``append() may change the length of 's.x', whose length is fixed by `<\|..\|>` `` | 長さを変えるリストには長さを書かない。新しいリストを作って渡す |
| `UnsupportedCondition` | ``'is_sorted(xs)' cannot be used in a precondition or a value argument: ..`` | 式で書けない性質はタグにする |
| `MisplacedValueArgs` | `value arguments .. cannot be written on 'list': the length of a list inside a list or a dict cannot be written` | その場所には書けない（[6](#6-書けない場所)）。`list` の要素の長さは、リストを 1 つ持つクラスにして `list[C<\|3\|>]` と書く |
| `MisplacedTag` | ``the tag 'Sorted' cannot be used here: write the type it belongs to: `Intersection[.., Sorted]` `` | `Intersection[元の型, タグ]` と書く。`mut` の束縛なら `let` にする |
| `ConditionLost` | `'mean' has value arguments, tags or a precondition, so it cannot be used as a value ..; call it directly` | 直接呼ぶ。値として要るなら、`!checked` の版か、条件の無い関数で包んで渡す |

構文のエラー（`ParseError`）になるもの:

- `<|N: float|>`・`<|N|>`（宣言に型が無い）・`<||>`・空の `{}`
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
値テンプレートの宣言  <| 名前 : int , .. |>
前提条件              { 条件 }
型                    リストの型かクラス <| 整数の式 , .. |>
                      Intersection[ 型 , タグ , .. ]
呼び出し              関数かクラス <| 整数の式 , .. |> ( 引数 )
タグの宣言            tag 名前 by 関数の名前
assume                式 assume タグ
```

- **条件**: `bool` の仮引数・`True` / `False`・整数の式の比較（`<` `<=` `>` `>=` `==` `!=`）と、それらの `and` / `or` / `not`。
- **整数の式**: 整数・`int` の仮引数・値テンプレート・`int` の定数・`int` のフィールド・`len(x)`・`min(a, b)` / `max(a, b)` と、
  `+` `-` `*` `//` `%` `**` `<<` `>>`。`**` の指数とシフトの幅は定数だけ、`/` は `float` になるので使えません。
- `<| |>` の中では、`mut` の仮引数は使えません（値が変わっても型は残るため）。`{ }` の中では使えて、**呼んだ時点の値**を表します。
- `tag`・`by`・`assume` は予約語ではなく、変数の名前にも使えます。
- `assume` は `+` などの演算より弱く結び付きます（`a + 2 assume Pos` は `(a + 2) assume Pos`）。比較の右側に書くときは括弧が要ります
  （`x == (y assume Pos)`）。

---

## 10. できること・できないこと

- 型に書ける値は `int` だけです。`str`・`bool`・`enum` の値や、任意の計算の結果を型に書くことはできません。
- 証明を書く構文はありません。示せないときに書くのは、`if` による確認・タグ・`assume` です。
- 関数の本体を、呼ぶ側が調べることはありません。呼ぶ側が使えるのは、宣言（結果の型の `<| |>` とタグ）に書いたことだけです。
  `fn half(let n: int) -> int` の結果が 0 以上であることは、本体から明らかでも分かりません。
- 条件が複雑になりすぎると「不明」になります。途中の値を `let` に分けて `if` で確かめると、示せるようになることがあります。
- 値テンプレートを持つクラスは、`N` をフィールドとして 1 つ持ちます。生成には、`let n: int` を 1 つ足したクラスと同じだけ余分に時間が
  かかります。メソッドの呼び出しと、条件を持つ関数の呼び出しは遅くなりません。

---

## 例題

- [examples/typing/dependent_types.ar](../../examples/typing/dependent_types.ar)・[dependent_types_error.ar](../../examples/typing/dependent_types_error.ar)
- [examples/typing/tags.ar](../../examples/typing/tags.ar)・[tags_error.ar](../../examples/typing/tags_error.ar)
