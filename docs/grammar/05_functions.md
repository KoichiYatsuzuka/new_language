# 関数とジェネレータ

`fn`（関数）と `gen`（ジェネレータ）の定義、仮引数と呼び出し、オーバーロード、テンプレート、関数の値とクロージャ、
実行時のデコレータ `@` をまとめます。展開時にコードを生成するメタ関数と、それを使う `@装飾子` は [14_metafunctions.md](14_metafunctions.md)、
メソッドは [07_classes_traits.md](07_classes_traits.md) を見てください。

---

## 関数の定義（`fn`）

```ar
fn add(a: int, b: int) -> int:
    return a + b

fn greet(name: str, greeting: str = "Hello") -> None:
    print(greeting + ", " + name)
```

- **仮引数の型注釈と戻り値の型注釈は必須**です。無ければ静的なエラー（`MissingParamTypeAnn` / `MissingReturnTypeAnn`）です。
  値を返さない関数は `-> None` と書きます。
- `return` の値は戻り値の型と静的に照らします（`-> int` の関数が `return "a"` ならエラー、`-> None` の関数が値を返してもエラー）。
- 戻り値の型が `None` を許さない関数（`-> int` など）の本体は、`return` に届かずに終わってはいけません。終わりに届きうるなら
  静的なエラー（`MissingReturn`・mypy の `Missing return statement`）です。終わりに届かないとみなすのは、最後が `return` / `raise`、
  `else` のある `if` の全部の分岐、網羅した `match`（`_` のアーム・enum の全部の値・`True` と `False`）の全部のアーム、`try` と全部の
  `except`、`break` の無い `while True:` が、どれも `return` / `raise` で終わるときです。`-> None` / `-> Option[T]` の関数は
  終わりに届いてよく、`None` を返します。

  ```ar
  fn sign(x: int) -> int:
      if x > 0:
          return 1
      elif x < 0:
          return -1
      else:
          return 0          # else が無いと MissingReturn

  fn find(xs: list[int], v: int) -> Option[int]:
      for i in range(len(xs)):
          if xs[i] == v:
              return i      # 見つからなければ終わりに届いて None
  ```
- 関数は値です。同じスコープで定義した名前で呼び、変数に入れて渡せます（[関数の値](#関数の値)）。

### 仮引数

| 形 | 意味 |
|---|---|
| `name: T` / `let name: T` | **不変**の仮引数（既定）。関数の中で書き換えられない（代入・`append` などの書き換えるメソッドは静的なエラー） |
| `mut name: T` | **可変**の仮引数。呼び出し元の値を共有し、関数の中の書き換えは呼び出し元に届く |
| `self` / `mut self` | メソッドのレシーバ（型注釈は要らない）。`mut self` はインスタンスを書き換えるメソッド |
| `name: T = 既定値` | 既定値つき（`let` / `mut` と組み合わせられる） |
| `let ...: T` | 可変長（下の「可変長の仮引数」） |

**引数の渡し方**（詳しくは [02_variables.md](02_variables.md) の「ミュータビリティと値渡し」）

- `let` の仮引数へ `let` の値を渡すと、写さずに共有します（変わらないことが保証されているため）。`mut` の値を渡すと**写し**を渡し、
  呼び出し元の値は関数の中の操作で変わりません。
- `mut` の仮引数には、書き換えられる値（`mut` の変数・一時値）を渡します。`let` の変数を渡すと静的なエラーです
  （関数でもメソッドでも同じ。クラスの生成だけは写してから渡します）。関数の値を通して呼ぶときの規則は、下の
  「関数型の注釈」にあります。
- 数・文字列・`bool` / `None` は、どちらでも値として渡ります。

**結果をその場で書き換える**

関数やメソッドの結果は写さずに返ります。`let` の仮引数や `self` のフィールドをそのまま返すと、結果は呼び出し元の `let` の値と同じ
オブジェクトなので、変数に受けずに書き換えると静的なエラー `WriteToSharedLet` です。`mut` の変数に受けると写しになります。

```ar
fn longer(let a: list[int], let b: list[int]) -> list[int]:
    if len(a) >= len(b):
        return a
    return b

let xs = [1, 2, 3]
let ys = [4]
longer(xs, ys).append(9)       # 静的なエラー: xs と同じものでありうる
mut best = longer(xs, ys)      # 写し
best.append(9)                 # よい（xs は変わらない）
```

- 書き換えるメソッド・`mut` の仮引数へ渡すこと・添え字やフィールドへの代入が対象です。`max(data, key=len).append(7)` や
  `c.get().append(3)`、`if` 式の結果も同じです。
- 結果が何と同じものでありうるかは、型検査が関数の本体を読んで決めます（import 先のモジュールとコンパイル済みのモジュールも含む）。
  `[v for v in a]` や `a.copy()` のように新しい値を返す関数の結果は、その場で書き換えてかまいません。
- イテレータと関数の値は、変数に受けても同じです（中の要素や結果は写さずに渡るため）。`mut g = each_of(nn)` の後の
  `next(g).append(9)`・`for xs in g: xs.append(9)`、`mut push = c.get().append` の後の `push(3)` もエラーです。
- 数・文字列のような書き換えられない値は関係しません。

**同じものを返す関数**

`mut` の大域の変数や `static mut` をそのまま返す関数は、呼ぶたびに同じオブジェクトを返します（CPython と同じ・利用者の決定 2026-12-27・
open_bugs.md #179）。1 つの式の中で 2 回呼ぶと、先に受け取った結果にも後の呼び出しの変更が見えます。

```ar
mut log = [0]
fn bump() -> list[int]:
    log.append(1)
    return log

print([bump(), bump()])        # [[0, 1, 1], [0, 1, 1]]   どちらも log そのもの
let first = bump()             # 変数に受けると写しになる
let second = bump()
print(first, second)           # [0, 1, 1, 1] [0, 1, 1, 1, 1]
bump().append(9)               # log に届く
```

- `let` の仮引数 2 つへ `two(bump(), bump())` と渡したときも同じで、1 つ目の `let` の値も 2 回目の呼び出しで変わって見えます。
  呼び出しごとの値が要るときは、先に変数に受けるか、`return log.copy()` と書きます。

### 既定値と名前つき引数

```ar
fn f(a: int = 1, b: int = 2) -> int:
    return a * 10 + b

f()          # 12
f(b=3)       # 13
f(1, b=5)    # 15
```

- 既定値の**無い**仮引数を、既定値のある仮引数の後に置くと `ParseError` です。
- 既定値の型は仮引数の型と照らします。内包表記も書けます（`xs: list[int] = [i for i in range(3)]`）。
- 既定値は**省いた呼び出しのたびに**評価します（Python は定義したときに 1 度だけ）。評価するのは関数を定義した場所の名前で、
  入れ子の関数の既定値は外側の関数のローカルを読めます（本体と同じく捕まえる・`mut` の変数を書き換えれば次の呼び出しの
  既定値も変わる・open_bugs.md の #14）。同じ名前の仮引数があっても、既定値の中の名前は外側の名前です（Python と同じ）。

  ```ar
  fn outer(let k: int) -> int:
      fn add(let x: int, let y: int = k) -> int:   # y を省けば outer の k
          return x + y
      return add(1)
  ```
- 名前つき引数の名前は、関数・メソッド・コンストラクタ・`obj(..)`（`__call__`）のどの呼び出しでも静的に照らします（open_bugs.md の #194）。
  存在しない名前は `UnknownKeywordArg`（`'f' has no parameter named 'c'`）、位置引数と同じ仮引数の名前は `ArgGivenTwice`（`f(1, x=2)`）、
  渡していない必須の仮引数は `MissingArg`（`fn f(let x: int, let y: int = 0)` の `f(y=2)`）です。⚠ 以前、メソッドとコンストラクタの無い名前と、
  二重の指定・抜けは、実行時の `TypeError` でした。
- 名前つき引数（`**d` も）の後に位置引数を書くと、Python と同じく `ParseError: positional argument follows keyword argument`
  です（open_bugs.md の #38）。位置引数は前から順に仮引数へ入り、名前つき引数は名前の仮引数へ入ります。
- `*xs` は名前つき引数の後にも書けますが、要素は前から順に仮引数へ入るので、名前つき引数と同じ仮引数に当たれば実行時の
  `TypeError: argument 'a' given twice` です（`k(a=1, *[2, 3])`。Python の `got multiple values for argument`）。

### 可変長の仮引数（`...` と `local::args`）

```ar
fn sum_all(let ...: int) -> int:
    mut result = 0
    if local::args is not None:
        for x in local::args:
            result += x
    return result

print(sum_all(... = 1, 2, 3))   # 6
print(sum_all())                # 0
```

- `...` の仮引数は 1 つの関数に 1 つまでです（2 つ目は `ParseError`）。普通の仮引数の後に置けます（`fn s(a: int, let ...: int)`）。
- 呼ぶときは **`... = 値, 値, ..`** と書いて渡します。渡された値は `local::args`（型は `Option[list[T]]`）で読みます。
  入れ子の関数からも外の関数の `local::args` を読めます。
- 列をそのまま渡すには **`... = *xs`** と書きます（`xs` は反復できるもの）。受けた可変長をそのまま渡す関数は
  `fn relay(let ...: int) -> int:` / `return sum_all(... = *local::args)` と書けます。`xs` が `None` か空なら、何も渡さないのと同じです。
  ほかの値と並べては書けないので（`ParseError`）、混ぜるときは `... = *[1, *xs]` と書きます。要素の型が合わなければ静的なエラー
  `CallArgTypeMismatch` です。
- `...` を持たない関数へ `... = ..` で渡すのは静的なエラー `UnknownKeywordArg` です（呼び先の型が実行時まで分からなければ `TypeError`）。
- `sum_all(1, 2, 3)` のように位置引数で渡すと静的なエラー `CallArgCountMismatch` です（文面で `... = a, b` の書き方を
  案内します）。メソッド・入れ子の関数も同じです。外部言語の関数の可変長（Python の `*args` など）と組み込みの関数
  （`print(1, 2)`・`max(3, 9)`）は位置引数で受けます。
- `... =` で何も渡さないと `local::args` は `None` です。`if local::args is not None:` で絞り込んでから使います。絞り込まずに
  `len(local::args)`・`for v in local::args:`・`local::args[0]` と書くのは静的なエラー `OperationOnUnion` です（`None` を含む
  ほかの `Option` の値も同じ）。
- `local::` の名前空間にあるのは `local::args` だけです。ほかの名前と、`...` を持たない関数の中の `local::args` は
  静的なエラー `UndefinedName` です。

### 呼び出しでの展開（`*xs` / `**d`）

```ar
fn f(a: int, b: int, c: int) -> int:
    return a + b + c

let xs = [1, 2, 3]
f(*xs)                               # 6
f(**{"a": 1, "b": 2, "c": 3})        # 6
print(*xs, sep="-")                  # 1-2-3（組み込み関数にも渡せる）
```

- `*` には反復できるもの（list / tuple / set / str / range / ジェネレータなど）、`**` には `dict`（キーは `str`）を渡します。
  それ以外は静的なエラー（`SpreadArgNotIterable` など）です。
- 組み込み関数（`print(*xs)`・`max(*xs)`・`zip(*rows)`・`range(*xs)` など）にも同じ形で渡せます。
- 結果の型は、展開の無い呼び出しと同じです（`let s: str = f(*xs)` は静的なエラー）。
- 展開した後の個数は実行時に決まるので、展開を含む呼び出しでは個数と位置ごとの型を静的に照らしません。呼んだときに
  確かめ、合わなければ `TypeError` です（`function takes N argument(s), got M`・`parameter 'b' of 'f' expects 'int', but got 'str'`）。

### Python にあって Arrow に無いもの

`lambda`、仮引数の `*args` / `**kwargs`、位置専用 `/`・名前専用 `*` の区切り、`yield from` は書けません（`ParseError`）。
可変長は `...`、無名関数は入れ子の `fn` で書きます。

---

## ジェネレータ（`gen`）

```ar
gen count_up(start: int, end: int) -> int:
    mut i = start
    while i < end:
        yield i
        i += 1

for v in count_up(0, 3):
    print(v)                  # 0 1 2
```

- `-> T` は `yield` する値の型です（必須）。
- 呼ぶとジェネレータの値が返ります。**遅延評価**で、値を求められるたびに本体を次の `yield` まで進めて止まります
  （`while True: yield i` の無限の列も書けます）。
- 値の取り出し方: `for`、`next(it)` / `it.next()`、`next(it, 既定値)`（尽きていれば既定値）。尽きたジェネレータの
  `next()` は `EndOfIteration`（`StopIteration` の子）です。
- `gen` の本体に `return` は書けません（値の無い `return` も `ParseError`）。
- `gen` の仮引数は `let` / `const` だけです（`mut` は `ParseError`）。Python のオブジェクト（`import[py]`）も `let` の仮引数で受けられます。
- テンプレート（`gen rep[T](x: T) -> T`）・メソッド（`gen __iter__(self) -> T`）・入れ子の `gen`（クロージャ）も書けます。

**後始末（`finally`）**: 本体を `try` / `finally` で囲むと、次のときに `finally` が走ります。

| 形 | `finally` |
|---|---|
| 最後まで取り出した | その場で走る |
| `it.close()` を呼んだ | その場で走る（止まっている位置へ `GeneratorExit` を投げ込む） |
| 変数に持ったままプログラムが終わった | 終了時に走る |
| 途中で捨てた（一時値・再代入で消えた） | ⚠ 走らない（Python との違い） |

⇒ 後始末が要るなら `close()` を呼びます。

**エラー**: 実行中のジェネレータを自分の本体の中で取り出すと `ValueError`（CPython の `generator already executing` と同じ）。
途中まで進めたジェネレータを写す（`async` のタスクへ渡すなど）と、最初に取り出すときに `ValueError: cannot copy a suspended generator`。

---

## オーバーロード

同じスコープ（同じブロック）に同名の関数を複数定義できます。別のブロック・ループの別の反復で定義した同名の関数とはまとまりません。

```ar
fn process(x: int) -> str:
    return "int: " + str(x)

fn process(x: str) -> str:
    return "str: " + x

fn process(x: int, y: int) -> str:
    return "pair: " + str(x) + ", " + str(y)
```

呼び出すと、引数の数と値の型（`x is T` と同じ照合: 組み込みの型・クラス・trait・protocol・`Union`。容器は外側の種類だけ）を
照らして、合う候補を書いた順に選びます。

どの候補にもそのままでは合わないときは、書いた順に、**値を変えれば渡せる**候補を探します（`let` の仮引数だけ）: `new_type` の値は親の型を
取る候補へ値の部分が入り、`__cast__[T]` を持つ値は `T` を取る候補へ変えて渡ります。それも無ければエラーです
（静的には `NoOverloadForArgTypes`、型の分からない値・Python からの呼び出しは実行時の `TypeError: no overload of 'f' accepts ..`）。

```ar
class V2:
    mut x: float
new_type P2: V2

fn area(k: float) -> str:
    return "float"

fn area(v: V2) -> str:
    return "V2"

area(P2(2.0))     # "V2"（`P2` を取る候補があれば、書いた順に関係なくそちらが先）
```

演算子のメソッド（`__mul__` など・`==` / `!=` は除く）の被演算子も同じです。選ばれるメソッドが `mut self` で、レシーバが変えられない
（`let` の変数・`let self`）なら、静的なエラー `MutatingMethodOnImmutable` です。

**見分けられること（静的なエラー `OverloadNotDistinguishable`）**: 組の候補どうしは、**引数の個数**か、**共通の値を持たない引数の型**で
見分けられなければなりません。ある実引数の配列が 2 つの候補の両方に合いうるなら、後の定義がエラーです（書いた順で先の候補が
選ばれ、後の候補はその実引数では呼ばれないため）。次はどれもエラーです。

- 仮引数の型が同じで、名前・`let` / `mut`（`self` と `mut self` も）・戻り値の型だけが違う
- 既定値で個数が重なる（`fn f(x: int)` と `fn f(x: int, y: int = 0)`）
- 型が部分型で重なる（`fn f(x: Sized)` と `fn f(x: list[int])`・2 つの trait を両方実装するクラスがある trait どうし）
- 要素の型だけが違う容器（`list[int]` と `list[str]`。空のリストはどちらにも合い、実行時の照合は外側しか見ない）
- `Union` の片方が重なる（`Union[int, str]` と `str`）

`int` と `float`・別々のクラス・別の種類の容器（`list[int]` と `dict[str, int]`）は見分けられます。クラスのメソッドも同じ規則
（`self` は比べない）で、trait / protocol の宣言も同じです。`gen` とテンプレートは、仮引数の型が全部同じ組をエラーにします。フィールドから合成する `__init__` と利用者の `__init__` が重なるときもエラーです（利用者の `__init__` が既定値で
フィールドの `__init__` と同じ呼び出しを受けるなら、合成しません）。Python のスタブの `@overload` は Python の決まり（書いた順）です。

**デコレータつきのオーバーロード**（open_bugs.md の #168・利用者の決定 2026-12-26）: それぞれの定義にデコレータを掛けてから、組にします
（CPython では最後の定義だけが残ります）。どれを呼ぶかは、書いた定義の仮引数で決まります。

```ar
@logged
fn size(let x: int) -> int:
    return x

@logged
fn size(let x: str) -> int:
    return len(x)

size(5)          # 1 つ目に logged を掛けたもの
size("abc")      # 2 つ目に logged を掛けたもの
```

- 見分けられるかは、**掛けた後の**関数の仮引数で比べます。`function[let Any]->int` を返すデコレータを付けると何でも受ける定義になるので、
  ほかの定義と見分けられず `OverloadNotDistinguishable` です。ただの `function` を返すデコレータなら、書いた仮引数のまま比べます。
- 可変長の仮引数（`let ...: T`）を持つ定義は、オーバーロードの組の中ではデコレータを付けられません（`InvalidDecorator`）。

**静的型検査**: オーバーロードが存在する関数呼び出しでは、引数の数が合わなければ `NoMatchingOverload`、引数の型に合う候補が
無ければ `NoOverloadForArgTypes` が報告されます。

---

## テンプレート（ジェネリクス）

```ar
fn identity[T](x: T) -> T:
    return x

fn describe[T: Printable](item: T) -> str:
    return item.to_str()

identity[int](42)
describe[MyInt](MyInt(1))
```

- 型パラメータは `[T]`、制約付きは `[T: Trait]`、複数の制約は `[T: A and B]` と書きます。
  別のモジュールの trait は `[T: m.Trait]` と書けます（`import m`）。
- **呼ぶときは型引数を明示します**（`identity(42)` は静的なエラー `template 'identity' must be called with explicit type arguments`）。
  値として読むときも同じです（`let f = identity` はエラー、`let f = identity[int]` と書く）。
- 具体化（`identity[int]`）は**実行の前（展開時）**に、普通の関数として作ります。同じ型引数の具体化は 1 つだけです
  （[14_metafunctions.md](14_metafunctions.md) の「テンプレートとの関係」）。
- 型引数が制約を満たさなければ、展開時の `TemplateError` で止まります。組み込みの型（`int` など）は trait を実装しないので、
  trait の制約を持つ型パラメータには渡せません。
- 型引数の名前は、**書いたファイルで見える型**を指します。import したモジュールのテンプレートに、そのモジュールが知らない型
  （呼び出し側のクラス・ほかのモジュールや Python のクラス）を渡せます（`core.Box[Tag]`・`core.Box[o.Tag]`）。`core` が同じ名前の
  別の `Tag` を宣言していても取り違えません。
  ただし、組み込みの型と関数の中で宣言した `enum` は、`core` が同じ名前の型を宣言していると渡せません（`TemplateError`。どちらかの名前を変えます）。
- `gen` もテンプレートにできます。テンプレートクラスとメソッドのテンプレートは [07_classes_traits.md](07_classes_traits.md)。

### 関数の中のテンプレート

関数・メソッド・ブロックの中にも `fn f[T]` / `gen g[T]` を書けます。

```ar
fn adder(let base: int) -> function[int]->str:
    fn show[T](let x: T) -> str:
        return str(x) + "+" + str(base)
    return show[int]

let f = adder(10)
let g = adder(20)
print(f(1), g(1))        # 1+10 1+20
```

- 外の関数を呼ぶたびに、使っている型引数ごとのクロージャを作ります。普通の入れ子の `fn` と同じく外の変数を読め、`mut` の変数は
  外と共有します。
- `static mut` の変数は、具体化ごとに 1 つです（`tick[int]` と `tick[str]` は別。外の関数もテンプレートなら、その具体化ごとにも別）。
- 自分自身と、続けて書いた `fn` どうしは互いに呼べます。型引数が大きくなり続ける再帰（`f[T]` が `f[list[T]]` を呼ぶ）は、展開時の
  `MetaError` です。
- `@` デコレータは、具体化ごとに掛けます。
- 型引数を書かずに名前を読むこと（`let f = show`）は、静的なエラー `TemplateMissingTypeArgs` です。具体化してから渡します（`let f = show[int]`）。
- 使われないテンプレートは具体化されないので、本体の型は検査しません。書いてある名前が見えるかだけを見ます。

---

## 関数の値

```ar
fn square(x: int) -> int:
    return x * x

let f = square
f(5)                                     # 25

fn apply(func: function[let int]->int, x: int) -> int:
    return func(x)

apply(square, 10)                        # 100
```

メソッドも値として取り出せます（`let add = c.add` はレシーバ `c` を束縛した関数・
[07_classes_traits.md](07_classes_traits.md) の「メソッドを値として読む」）。組み込み関数の名前も値になります
（`map(repr, xs)` / `key=len`・[13_builtins.md](13_builtins.md)）。

### 関数型の注釈

| 記法 | 意味 |
|---|---|
| `function` | シグネチャを問わない関数 |
| `function[let T1, let T2]->R` | 位置引数の型と戻り値の型 |
| `function[]->R` | 引数の無い関数 |
| `function[mut T]->R` | `mut` の仮引数を取る関数 |
| `function{let name: T}->R` | 名前つきで呼べる関数（`f(name=..)`） |

シグネチャの合わない関数を渡すと静的なエラーです。

**`let` / `mut` もシグネチャの一部です。** `mut` と書いた型には `let` の仮引数の関数も入りますが、逆は静的なエラーです。
`let` と書いた型の関数は `let` の値を渡して呼べるので、`mut` の仮引数の関数が入ると `let` の値が書き換わってしまうためです。

```ar
fn size(let xs: list[int]) -> int:
    return len(xs)

fn shorten(mut xs: list[int]) -> int:
    return xs.pop()

let a: function[mut list[int]]->int = size       # よい（書き換えないだけ）
let b: function[let list[int]]->int = shorten    # 静的エラー
```

型が `function` / `Any` / `type` だけの値と、デコレータが差し替えた関数は、`mut` の仮引数を持つかが実行の前には分かりません。
呼んだときに確かめ、`let` の値が `mut` の仮引数へ渡るなら `TypeError` です（値は変わりません）。

```ar
let f: function = shorten
let xs = [1, 2, 3]
f(xs)       # TypeError: parameter 'xs' of 'shorten' expects a mutable argument, but got an immutable value
mut ys = [1, 2, 3]
f(ys)       # 3（ys は [1, 2] になる）
```

引数の型も、呼んだときに仮引数の注釈と照らします（open_bugs.md #200）。規則は静的な検査と同じで、`float` へ `int` は渡せません。
コレクションは外側の種類だけを見ます（要素の型まで決めたいときは `function[list[int]]->int` のように型を書きます）。

```ar
fn half(let x: float) -> float:
    return x / 2.0
let g: function = half
g(1.0)      # 0.5
g("a")      # TypeError: parameter 'x' of 'half' expects 'float', but got 'str'
```

組み込みが要素を渡す関数（`map` / `filter` の 1 つ目・`sorted` / `min` / `max` / `xs.sort` の `key=`）も同じ規則です（open_bugs.md #202）。
関数の型が分かれば静的に照らし（`map(half, ["a"])` は静的エラー）、`function` とだけ書いた値なら、要素を渡すときに照らします。

- `f(*xss)` / `f(**d)` で展開した値は、もとの容器が `let` なら `let` の値です。
- 組み込みへ渡した関数（`map(f, xs)`・`filter(f, xs)`・`sorted` / `min` / `max` の `key=`）も同じで、`let` の容器の要素は `mut` の
  仮引数へ渡せません。関数の型が分かれば静的なエラー、分からなければ `TypeError` です。`Signal` のハンドラと演算子の特殊メソッド
  （`a + xs` の `__add__(self, mut o)` など）も同じです。`mut` の容器と、その場で作った値（`map(f, [[1, 2]])`）の要素は渡せます。
- ⚠ イテレータの要素（`map(f, gen())`）は確かめません（open_bugs.md の #104）。

例: `examples/typing/let_mut_function_type.ar`・`let_mut_function_type_error.ar`・`untyped_call_args.ar`・`callback_elem_types_error.ar`。

### 関数の名前と docstring（`__name__` / `__qualname__` / `__doc__`）

関数の値は Python と同じ 3 つの属性を読めます（書き換えはできません）。

```ar
fn area(w: int, h: int) -> int:
    "Area of a rectangle."
    return w * h

fn outer() -> str:
    fn inner() -> int:
        return 1
    return inner.__qualname__       # "outer.<locals>.inner"

class Box:
    fn get(self) -> int:
        return 1

print(area.__name__)                # area
let doc: Option[str] = area.__doc__ # "Area of a rectangle."（docstring が無ければ None）
print(Box.get.__qualname__)         # Box.get（メソッド。束縛メソッド b.get も同じ）
```

| 属性 | 型 | 値 |
|---|---|---|
| `__name__` | `str` | 定義の名前 |
| `__qualname__` | `str` | クラスと外側の関数を含む名前（`Box.get` / `outer.<locals>.inner`）。最上位の関数は `__name__` と同じ |
| `__doc__` | `Option[str]` | 本体の先頭の文字列の文（docstring）。無ければ `None` |

- 組み込みの値のメソッドは CPython と同じ（`xs.append.__qualname__` は `list.append`、`__doc__` は `None`）。
- ⚠ 関数の値の属性はこの 3 つだけです（任意の属性を付けることはできません）。

---

## クロージャ

関数の中に `fn` / `gen` を定義できます。入れ子の関数は外側の名前を捕まえます。

```ar
fn make_counter() -> function[]->int:
    mut n = 0
    fn inc() -> int:
        n += 1              # mut の変数は共有する（外側と同じ変数）
        return n
    return inc

let c = make_counter()
c()                         # 1
c()                         # 2
```

- `let` / `const` などの不変の名前は、**定義した時点の値**を写して持ちます。
- `mut` の変数は外側と**共有**します（入れ子の関数の書き換えは外側に見え、外側の後からの書き換えも入れ子の関数に見えます）。
  Python の `nonlocal` は要りません（Arrow に `nonlocal` はありません）。
- 関数の中の `static mut` の変数は、その関数のすべての呼び出しで共有する 1 つの変数です（呼び出しをまたいだ状態に使う）。テンプレートの関数は、
  具体化ごと（`f[int]` と `f[str]`）に別の変数です。
- 外側の関数で**後から**束縛する名前は捕まえられません（静的なエラー `name '..' is not defined`。例外は下の「再帰」）。
- 捕まえられている `mut` の変数は `freeze` できません（実行時の `TypeError`）。
- 詳しくは [02_variables.md](02_variables.md) の「クロージャとキャプチャ」。

### 入れ子の関数の再帰（前方宣言は要らない）

入れ子の関数は自分の名前を呼べます（自己再帰）。**間に別の文を挟まずに続けて書いた** `fn` / `gen` の定義は
1 つの**組**になり、組の中では互いの名前を呼べます（相互再帰）。組は順序で決まるので、書き手は何も足しません。

```ar
fn parity(n: int) -> str:
    fn is_even(k: int) -> bool:
        if k == 0:
            return True
        return is_odd(k - 1)      # 後で定義する組の相手
    fn is_odd(k: int) -> bool:
        if k == 0:
            return False
        return is_even(k - 1)
    if is_even(n):
        return "even"
    return "odd"
```

- 組の**外**の名前は、今までどおり定義した時点で束縛済みでなければなりません（入れ子の関数は定義した時点の値を写す）。
  組の途中に別の文（`let` / 式文など）があると組はそこで切れ、前の関数から後の関数は見えません（静的エラー
  `name '..' is not defined`）。
- デコレータの付いた `fn` とテンプレートの `fn` / `gen` は組を切ります（デコレータは定義の時点で走り、そのときに
  組の残りはまだありません）。
- ブロック（`if` / `for` / `block:` …）の中の定義の順序も同じ規則です（そのブロックの中で続けて書いたもの）。
- 再帰する入れ子の関数を返して外で呼んでも動きます（組の片方だけを返しても、もう片方を呼べる）。

---

## デコレータ（`@`）

```ar
fn logger(f: function[let int]->int) -> function[let int]->int:
    fn wrap(x: int) -> int:
        print("call", x)
        return f(x)
    return wrap

@logger
fn square(x: int) -> int:
    return x * x

square(3)       # call 3 / 9
```

- 普通の関数・クラスを `@式` と書くと、**実行時**のデコレータです。定義を実行するときに、デコレータを関数（またはクラス）に適用し、戻り値を
  その名前に束縛します。配置メタ関数（`meta`）を書くと、展開のときに宣言を書き換える装飾子です（[14_metafunctions.md](14_metafunctions.md) 7 節。
  両方を付けるときは、メタ関数を上に書く）。
- 付けられるのは `fn` と `class` です。複数書くと、デコレータの式を**上から下へ**評価してから、**下から上へ**（内側から）適用します（CPython と同じ）。
- 関数やブロックの中の `fn` にも付けられます（`gate/lang/functions/nested_decorators.ar`）。差し替えた関数を束縛するのは定義の後なので、
  その `fn` の本体から自分の名前は見えません（再帰は静的なエラー `name '..' is not defined`）。
- 呼び出しは、差し替えた後の関数の仮引数に従います（既定値・名前つき引数の名前・`let` / `mut`）。
- **全部を掛けた後の型は、元の関数・クラスの型と合わなければなりません**（open_bugs.md の #72・利用者の決定 2026-12-26）。
  合わなければ静的なエラー `InvalidDecorator` です。呼び出しは元のシグネチャで検査するからです。

  ```ar
  fn to_str(let f: function[let int]->int) -> function[let int]->str:
      fn g(let a: int) -> str:
          return str(f(a))
      return g

  @to_str                          # InvalidDecorator: 戻り値が int から str に変わる
  fn shown(let x: int) -> int:
      return x
  ```

  - 途中のデコレータが型を変えるのはかまいません（外側のデコレータが元の型に戻せばよい）。
  - 元より広い引数を受ける関数や、`mut` の代わりに `let` の仮引数を持つ関数は、元の関数の代わりになります。
  - 戻り値の型がただの `function`（クラスなら `type`）のデコレータは、型を変えないものとして扱います。`Any` を返すデコレータは使えません。
  - クラスもデコレータになります（`@Memo`）。名前は `Memo(関数)` のインスタンスになり、呼ぶと `__call__` が走るので、`__call__` の型が
    元の関数と合わなければなりません。
- シグネチャの違う関数が欲しいときは、デコレータではなく別の名前で定義します。メタ関数の装飾子
  （[14_metafunctions.md](14_metafunctions.md) の「装飾子」）も、付けた関数のシグネチャは変えられません。

---

## 自動キャスト（`let` の仮引数）

型 `A` に `fn __cast__[B](self) -> B` を定義すると、`A` の値を `B` の `let` の仮引数へ渡したときに、自動で `__cast__` を呼んで
`B` に変えます。明示的には `v => B` と書きます（[03_expressions.md](03_expressions.md) の「キャスト演算子」）。

```ar
class Point:
    let x: float
    let y: float

class Vec2:
    let x: float
    let y: float
    fn __cast__[Point](self) -> Point:
        return Point(self.x, self.y)

fn total(p: Point) -> float:
    return p.x + p.y

let v = Vec2(3.0, 4.0)
total(v)              # 7.0（Vec2 → Point に自動で変える）
(v => Point).x        # 3.0
```

関数だけでなく、メソッド・`static fn`・コンストラクタ（`__init__`）・テンプレートの具体化（`Box[int](v)`）の `let` の仮引数でも同じです。
import したモジュールのクラスへ変える `__cast__` も使えます（`fn __cast__[Point]` でも `fn __cast__[m.Point]` でもよい）。変えるのは引数を
評価した直後の 1 回です。
`mut` の仮引数へは自動で変えません（型が違うという静的なエラーになります）。

---

## `static fn` と `class_method fn`

```ar
class MathHelper:
    static fn square(x: int) -> int:
        return x * x

    class_method fn create(cls: type[Self]) -> Self:
        return cls()

MathHelper.square(3)        # 9
let h = MathHelper.create()
```

- `static fn` は `self` を受けない、クラスに属する関数です。クラスの名前で呼びます。インスタンスから呼ぶと静的なエラー
  `StaticMethodOnInstance` です（型が分からないときは実行時の `AttributeError`）。
- `class_method fn` は第 1 引数にクラス自体（`cls: type[Self]`）を受けます。`static fn` と同じく、クラスの名前で呼びます
  （インスタンスから呼ぶ・読むと `StaticMethodOnInstance`）。
- trait の名前からは、`class_method fn` と本体を持つふつうのメソッドを呼べます（`static fn` は呼べません・
  [07_classes_traits.md](07_classes_traits.md)）。
- どちらも値として読めます。`class_method` の値はクラスを束縛した関数で、`cls` を渡さずに呼びます
  （`let make = MathHelper.create` のあと `make()`）。引数と戻り値は静的に検査します。
- 戻り値の `Self`（`-> Self`・`-> Option[Self]` など）は、呼ぶ側ではレシーバのクラスの型です
  （`let h: MathHelper = MathHelper.create()`）。インスタンスのメソッドも同じです。
- ⚠ Python のモジュール（`import[py]`）のクラスの静的メソッド・クラスメソッドは、CPython と同じくインスタンスからも
  呼べます（[10_imports.md](10_imports.md) の「`staticmethod` / `classmethod`」）。

---

## 再帰の深さ

呼び出しの深さの上限は **1000**（CPython の既定と同じ・非同期タスクの中も同じ）です。超えると `RecursionError` になり、`try` で捕まえられます。

⚠ **コンパイル済みの関数**（`--compile` の `.arc`・`--standalone` など）は深さを数えません。上限の 1000 を超えても動き、スタックを
使い切ると OS がプロセスを終わらせます（Windows の終了コードは `0xC00000FD`）。`RecursionError` にはならず、`except` でも捕まえられません
（利用者の決定 2026-12-27・深さを確かめると、再帰の呼び出しが約 30% 遅くなるため）。

```ar
fn deep(let n: int) -> int:
    return deep(n + 1) + 1     # 終わらない再帰

try:
    print(deep(0))
except RecursionError as e:    # VM で動かしたときだけ、ここに来る
    print("too deep")
```

---

## エラーの一覧

| 書いたもの | エラー |
|---|---|
| 仮引数・戻り値の型注釈が無い | 静的 `MissingParamTypeAnn` / `MissingReturnTypeAnn` |
| 戻り値の型と合わない `return` | 静的 |
| 既定値の無い仮引数を既定値のある仮引数の後に置く | `ParseError` |
| 名前つき引数の後の位置引数（`k(b=1, 2)`） | `ParseError` |
| 不変の仮引数を書き換える / `mut` の仮引数に `let` の変数を渡す | 静的 |
| `mut` の仮引数の関数を、`let` と書いた関数の型へ入れる | 静的（代入・引数・戻り値の型の不一致） |
| 関数の値を通して、`let` の値を `mut` の仮引数へ渡す | 実行時 `TypeError` |
| 存在しない名前つき引数・二重の指定・必須の仮引数の抜け | 静的 `UnknownKeywordArg` / `ArgGivenTwice` / `MissingArg` |
| 引数の個数・型が合わない | 静的 `CallArgCountMismatch` / `CallArgTypeMismatch` |
| `*` / `**` に展開できない値 | 静的 `SpreadArgNotIterable` など |
| 展開した後の個数が合わない | 実行時 `TypeError` |
| `local::` のほかの名前 | 静的 `UndefinedName` |
| `gen` の中の `return`・`mut` の仮引数 | `ParseError` |
| 見分けられないオーバーロード | 静的 `OverloadNotDistinguishable` |
| 型引数を書かずにテンプレートを呼ぶ | 静的 |
| 型引数が制約を満たさない | 展開時 `TemplateError` |
| デコレータの型が合わない | 静的 `InvalidDecorator` |
| インスタンスから `static fn` / `class_method fn` を呼ぶ・読む | 静的 `StaticMethodOnInstance` |
| 深すぎる再帰 | 実行時 `RecursionError`（コンパイル済みの関数では OS がプロセスを終わらせる） |
| `lambda`・`*args`・`/`・`yield from` | `ParseError` |

テスト: `gate/lang/functions/`・`gate/lang/generators/`。
