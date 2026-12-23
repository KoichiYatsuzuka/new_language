# 値の引数・前提条件・タグ（制限付き依存型）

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
| `list[T]<\|N\|>` / `C<\|3\|>` | 値の引数（リストの長さ・クラスの整数） | [2](#2-値の引数--) |
| `fn f(..) {条件} -> T:` | 前提条件（呼ぶ側が示す） | [3](#3-前提条件-) |
| `tag Sorted by is_sorted` | タグ（関数で確かめる性質） | [4](#4-タグ) |
| `x assume Sorted` | 確かめずに、性質があるものとして扱う | [4.3](#43-assume) |
| `!checked` | 条件を実行時に確かめる版の関数を足す | [5.1](#51-checked) |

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

---

## 2. 値の引数 `<| |>`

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
- `<| |>` には、整数・値の引数・`let` の整数の仮引数と、その式を書けます。`fn make(let n: int) {n >= 0} -> list[float]<|n|>` のように、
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

値の引数は長さでなくてもかまいません。次の例は単位の次数です。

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

- 書けるのは、整数と `bool` の仮引数・値の引数・`len(..)`・フィールド（`self.n`）を使った比較と、`and` / `or` / `not` です。関数の
  呼び出し・文字列の比較などは `UnsupportedCondition` です。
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

実行時に確かめられない条件（`Option[..]` の中の値の引数・タグなど）を持つメソッドを、ここから呼ぶと `TypeError` です。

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

- 確かめるのは、前提条件・長さやクラスの値の引数の一致・タグです。結果の長さとタグは残ります。
- メソッドにも付けられます（`__init__` は除く）。`static` / `class_method` / `private` と型引数も、元と同じです。
- 引数から決まらない値の引数は、`zeros_checked<|3|>()` と書きます。
- 付けられないもの（`MetaError`）: 条件の無い関数、`gen` とクラス、`...` の仮引数を持つ関数、実行時に確かめられない条件
  （`list` の要素の中の長さなど）、後ろで宣言したタグやクラスを使う関数。
- 組み込みの[メタ関数](13_metafunctions.md#7-装飾子-名前)です。同じファイルに自分で `checked` というメタ関数を書くと、そちらを使います。
- 例外の代わりに `None` を返すなど、別の形が要るときは、メタ関数で `m.conditions` を読んで作れます
  （[13_metafunctions.md 5.4](13_metafunctions.md#54-条件-conditions)）。

---

## 6. 書けない場所

照らし合わせが抜ける使い方は、静的エラーにしています。

| 使い方 | エラー |
|---|---|
| 条件を持つ関数・クラスを値にする（`let f = get`・`map(get, ..)`）、`@装飾子` を付ける、オーバーロードする | `ConditionLost` |
| 条件を持つメソッドで trait のメソッドを実装する | `ConditionLost` |
| 条件を持つメソッドを、protocol の適合に使う | `ProtocolConformanceFailed` |
| `gen` / `async`・`static mut`・クラスの `const`・`new_type`・`=>` / `mustbe`・関数の型・テンプレートの型引数の中の `<\| \|>` | `MisplacedValueArgs` / 構文エラー |
| `list` / `dict` の要素の中の長さ（`list[list[int]<\|3\|>]`） | `MisplacedValueArgs` |
| タグの型テスト（`x is Sorted`・`match` の腕）・値としてのタグ・関数の型や trait の中のタグ | `MisplacedTag` |
| 引数から決まらない値の引数を、本体が読むメソッド | `ValueArgUndetermined` |

- 仮引数の既定値・クラスの `const` / `static mut` の初期値・`@装飾子(..)` の引数の中の呼び出しも、書いた呼び出しと同じに照らします。
  trait の既定のメソッドの本体は、実装するクラスがあるときに照らします。
- 長さを書いた `mut` の仮引数に、呼んでいる間にほかの所から変わりうる変数を渡すことはできません。
- `async` のタスクと呼び出し元が同じ `mut` の値を同時に書き換える形（データ競合）は、照らし合わせの対象外です。
- メタ関数の中の `^x.type` は、`<| |>` を除いた型です（タグは残ります）。

---

## 例題

- [examples/typing/dependent_types.ar](../../examples/typing/dependent_types.ar)・[dependent_types_error.ar](../../examples/typing/dependent_types_error.ar)
- [examples/typing/tags.ar](../../examples/typing/tags.ar)・[tags_error.ar](../../examples/typing/tags_error.ar)
