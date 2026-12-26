# 制御構文

`if` / `match` / `for` / `while` / `block:` は、**文**としても、`->T` を付けて値を返す**式**としても使えます。
例外処理（`try`）は [08_exceptions.md](08_exceptions.md)、ジェネレータの `yield` は [05_functions.md](05_functions.md) を見てください。

共通の規則が 3 つあります。

- **条件は `bool`。** `if` / `elif` / `while` の条件が `bool` でなければ静的なエラーです。Python と違い、値の真偽
  （空のリストは偽、など）では分岐しません。`if xs:` ではなく `if len(xs) > 0:` と書きます。
- **ブロックはスコープを作る。** 本体の中で束縛した名前（ループ変数・`except .. as e` を含む）は、ブロックの外では
  見えません。外から読むと静的なエラー `name '..' is not defined` です（[02_variables.md](02_variables.md) の「スコープ規則」）。
- **Python にあって Arrow に無いもの**: `for` / `while` の `else:` 節、`match` の `case` のガード（`case x if ..`）、
  辞書の内包表記、`with`（どれも `ParseError`）。`case` の構造のパターンも無く、`case Point(0):` は `Point(0)` を作って
  `==` で比べます。

---

## if / elif / else

```ar
fn grade(score: int) -> str:
    if score >= 90:
        return "A"
    elif score >= 80:
        return "B"
    else:
        return "C"
```

### 型ガードによる絞り込み

条件が型ガードなら、その分岐の中で変数の型が絞り込まれます。`Option` / `Union` / `Any` の値は、絞り込むまで
演算も属性の読み出しもできません（[09_type_system.md](09_type_system.md) の「型ガードナロイング」）。

| 条件 | その分岐の中の型 |
|---|---|
| `x is T` | `T` |
| `x is not None` | `Option[T]` → `T` |
| `x is not T`（`x` が `Union`） | `T` を除いた残りの型 |

絞り込みが効くのは次の所です。`x` は変数（名前）でなければなりません。

- `if` / `elif` の**その分岐の中**と、`match` の `is` のアームの中。`if` の式（`->T`）も同じです。
- 後ろの `elif` / `else`。前の条件が偽だったことから分かる型になります: `Union[int, float, str]` の `if x is str:` の
  `else:` の中の `x` は `Union[int, float]`、`if x is None:` の `else:` は `T`、`if x is not T:` の `else:` は `T` です
  （`elif` の条件からも見えます）。
- **早期 return の後ろ**。`else` の無い `if` の全部の分岐が必ず抜ける（`return` / `raise` / `break` / `continue`）なら、
  その `if` を書いたブロックの終わりまで、全部の条件が偽だったことから分かる型になります（`if x is None: return 0` の後ろの
  `x` は `T`）。
- `while` の条件が型ガードなら、その本体の中（`while cur is not None:` の本体の `cur` は `None` を除いた型）。

```ar
fn double(x: Option[int]) -> int:
    if x is None:
        return 0
    return x * 2              # ここでは x は int（早期 return）

fn show(x: Union[int, str]) -> str:
    if x is int:
        return str(x + 1)
    return x.upper()          # int を除いた残り（str）

fn total(head: Option[Node]) -> int:
    mut cur = head
    mut sum = 0
    while cur is not None:
        sum += cur.val        # cur は Node
        cur = cur.next        # Option[Node] を代入できる
    return sum
```

- 絞り込んだ `mut` の変数には、絞り込む前の型の値を代入できます。絞り込んだ型と違う型の値を入れたら、そこから後ろは
  絞り込む前の型に戻ります（`x = None` の後ろの `x` は `Option[int]`）。ループの外で絞り込んだ変数をループの本体で
  付け替えるなら、本体の全部の読みが付け替えた後の型になります（2 回目は付け替えた値を読むため）。
- 分岐が抜けない `if` の後ろ・`while` を抜けた後ろは絞り込みません。モジュールの最上位では `let` の変数だけを持ち越します
  （`mut` の大域は、後で定義する関数が付け替えた後の値を読みうるため）。
- 絞り込んだ後に同じ型ガードを書き直しても構いません（`if x is not None:` はエラーになりません）。
- ⚠ 絞り込んだ `mut` の変数を付け替える入れ子の関数を呼んでも、呼んだ位置で絞り込みは外れません（分岐の中の絞り込みと同じ）。
- `mustbe` で確かめて束縛し直す方法もあります（`let y = x mustbe int`・[09_type_system.md](09_type_system.md)）。

### `Result[T, E]` のガード

`if r.is_OK():` / `if r.is_ERR():`（`elif` も同じ）の分岐の中では、`r` は `Ok` / `Err` の**中の値**です。型は `T` / `E` で、
読むと中の値が取り出されます。

```ar
let r: Result[int, str] = divide(10, 2)
if r.is_OK():
    print(r + 1)        # 6
elif r.is_ERR():
    print(r.upper())    # エラーの文字列
print(r)                # Ok(5)（分岐の外は Result のまま）
```

- 分岐の中の `r` は付け替えも中身の書き換えもできません（`r = 5` は `AssignToImmutable`、`r.append(..)` は
  `MutatingMethodOnImmutable`）。記憶域にあるのは `Ok(..)` / `Err(..)` のままだからです。
- 分岐に入った後で `r` が付け替えられ、確かめた側でなくなっていたら（`mut r` を捕まえた関数が `r = Err(..)` とした）、
  読みは実行時の `TypeError`（`the value checked by is_OK() is no longer an Ok`）です。
- 絞り込むのは `if` / `elif` の条件に**変数名そのもの**を書いたときだけです（`not r.is_OK()` は絞り込みません）。
  後ろの `elif` の本体と `else:` の中では、`r.is_OK()` が偽なら `Err` の中の値、`r.is_ERR()` が偽なら `Ok` の中の値です。
- 早期 return（`if r.is_ERR(): return ..`）の後ろも中の値です。ただし `let` の `r` だけ（付け替えられる変数は絞り込みません）。
  その後ろで `r.is_OK()` と確かめ直すと、元の `Result` の値を見ます。

---

## match

```ar
match code:
    case 200:
        print("ok")
    case 404:
        print("not found")
    case _:
        print("other")
```

- 対象の式は括弧で囲んでも囲まなくてもかまいません（`match (code):` / `match code:`）。
- アームを上から順に試し、**最初に合ったアームだけ**を実行します。どのアームにも合わなければ何もしません。

アームには 2 種類あり、**1 つの `match` の中で混ぜることはできません**（`ParseError`）。`is` のアームの最後に `case _:` を 1 つ置くのだけは
できます。

| アーム | 合う条件 |
|---|---|
| `case 式:` | 対象と `==` で等しい（リテラル・`enum` のメンバー `case Color.Red:`・`const` など、どんな式でもよい） |
| `case _:` | 常に合う（ワイルドカード） |
| `is 型:` | 対象がその型（`x is 型` と同じ照合。`is Stack[int]:`・`is m.Tag:` も書ける） |

`case` は値の比較なので、**型の名前を書けるのは対象が型の値のときだけ**です。値の対象に `case int:` と書いても `1` には合わないので、
静的なエラー `CaseTypePattern` になります（`is int:` と書く・open_bugs.md の #155）。

```ar
fn kind(let v: Any) -> str:
    match v:
        is int:                 # case int: は静的なエラー
            return "int"
        case _:
            return "other"

fn type_name(let t: type) -> str:
    match t:                    # 対象が型の値なら、case に型の名前を書ける
        case int:
            return "int"
        case _:
            return "other"
```

`is` のアームの中では、対象が変数ならその型に絞り込まれます。後ろのアームと `case _:` の中では、上の `is` のアームの型を除いた型です。

```ar
let v: Union[int, str] = "s"
match v:
    is int:
        print(v + 1)
    is str:
        print(v.upper())      # S
```

---

## for

```ar
for item in items:
    process(item)

for i, val in enumerate(items):    # 組の分解
    print(i, val)

for k, v in d.items():
    print(k, v)
```

### 反復できるもの

| 値 | 取り出すもの |
|---|---|
| `list` / `tuple` / 固定長のリスト | 要素 |
| `str` | 1 文字ずつの `str` |
| `bytes` | 1 バイトずつの `int` |
| `dict` | キー（`.items()` / `.values()` で組・値） |
| `set` | 要素 |
| `range(..)` | 数（刻みが 0 なら `ValueError`） |
| ジェネレータ（`gen` 関数の戻り値・`enumerate` / `zip` など） | `yield` した値（遅延評価） |
| `gen __iter__(self)` を持つクラスのインスタンス | `__iter__` が `yield` した値 |
| CPython のオブジェクト（`import[py]`） | Python の反復子から 1 つずつ |

### ループ変数

- ループ変数は**不変**です。ループ変数そのものに代入すると静的なエラーです。
- `for x in xs` の `x` は**要素そのもの**を指し、反復の元の属性を受け継ぎます。`xs` が `mut` なら `x.append(..)` は
  `xs` の要素を書き換え、`xs` が `let` なら書き換えは静的なエラーです。
- **`for mut x in xs`** は、`x` に要素の**写し**を可変で持たせます（`mut x = 要素` と同じ）。書き換えても `xs` は
  変わりません。`for mut k, v in ..` はすべての変数が `mut` です。
- Python のオブジェクト（`import[py]`）を受けるループ変数は `for mut` と書きます（[10_imports.md](10_imports.md)）。
- 組の分解の数が合わなければ `ValueError: not enough values to unpack ..` です。
- 大域に利用者の `range` があれば、`for i in range(..)` はそれを呼びます。

### 内包表記

リストとセットの内包表記が書けます（辞書の内包表記は `ParseError`）。`if` の絞り込み・`for` の重ね・分解・`for mut` も
書けます。中で束縛した名前は外から見えません。

```ar
let ys = [x * 2 for x in range(4) if x != 1]          # [0, 4, 6]
let s = {x % 3 for x in range(6)}                     # {0, 1, 2}
let ps = [a * b for a in range(1, 3) for b in range(1, 3)]
```

要素が 1 つも無い内包表記（`[x for x in range(0)]`）は空のリスト `[]` です。

---

## while

```ar
mut i = 0
while i < 10:
    i += 1
```

条件は `bool` でなければなりません（`while xs:` は静的なエラー）。

---

## break / continue / pass

- `break` は最も内側の `for` / `while` を抜け、`continue` は次の反復へ進みます。`pass` は何もしない文です。
- `break` / `continue` は、間にある `if` / `match` / `block:` を、文でも式でも**通り抜けて**ループに届きます。
  式の途中にあってもかまいません（`r = 1 + block ->int: ..` の中の `break` も届く）。
- `try` の中から抜けると、その `try` の `finally` が走ります。
- 関数の境界は越えません。届く先のループが無いときは、その文を実行した時点で
  `SyntaxError: 'break' outside for/while loop` になります（静的なエラーではありません）。

```ar
for i in range(10):
    let found = if check(i) ->bool:
        block_return True
    else:
        block_return False
    if found:
        break
```

---

## block:

```ar
block:
    let temp = heavy_computation()
    process(temp)
# temp はここでは見えない
```

条件も繰り返しも無い、スコープを作るだけのブロックです。寿命の短い名前を作るのに使います。
関数の中の `block:` **文**の中の `return` は、普通どおり関数を抜けます。

---

## 制御構文を式として使う

`if` / `match` / `block` / `for` / `while` は値を返す式になります。

| 形 | 値 |
|---|---|
| `block ->T:` / `if 条件 ->T:` / `match 対象 ->T:` | `block_return 値` で返した値 |
| `for .. ->list[T]:` / `while .. ->list[T]:` | `loop_yield 値` で積んだ値のリスト |

```ar
let result = block ->int:
    mut acc = 0
    for i in range(10):
        acc += i
    block_return acc                 # 45

let label = match score // 10 ->str:
    case 9:
        block_return "A"
    case 8:
        block_return "B"
    case _:
        block_return "C"

let evens = for i in range(10) ->list[int]:
    if i % 2 == 0:
        loop_yield i                 # [0, 2, 4, 6, 8]

mut n = 0
let firsts = while n < 5 ->list[int]:
    loop_yield n
    n += 1                           # [0, 1, 2, 3, 4]
```

- `->T` は省略できます（`let r = block: block_return 99`）。書けば `block_return` / `loop_yield` の値を `T`
  （`->list[T]` なら要素の型 `T`）と静的に照らし、合わなければ `BlockExprValueMismatch` などの静的なエラーです。
  静的に型が分からない値は実行時に照らします。
- `block_return` は、それを囲む**最も内側の** `block` / `if` / `match` 式、または `block:` 文を抜けます（文の `if` /
  `match` は通り抜けます）。式なら値がその式の値になり、`block:` 文なら値は捨てられます（`block:` 文の途中で抜ける
  のに使える）。関数から抜けるのではありません。
- `for` / `while` 式の中で `break` すると、それまでに積んだリストが値になります。
- `elif` / `else` / 各アームには `->T` を書きません（最初の `if` / `match` に書いた型が全体の型です）。

### 置ける場所の制約

| 書いたもの | 結果 |
|---|---|
| `for` / `while` 式の本体の**直下**の `block_return` | 静的なエラー `BlockReturnInLoopExpr`。内側に `block:` / `if` 式を挟む |
| ブロック式にも `block:` 文にも囲まれていない `block_return` | 静的なエラー `MisplacedJump` |
| `for` / `while` 式の外の `loop_yield`（ループの式の無いブロック式・`for` 文の中も） | 静的なエラー `MisplacedJump` |
| 制御構文の式（`if` / `match` / `block` / `for` / `while` 式）の中の `return` | 静的なエラー `MisplacedJump`（`block:` **文**の中なら書ける） |
| 関数の外（最上位）の `return` | 静的なエラー `MisplacedJump` |
| ループの外の `break` / `continue`（入れ子の関数から外のループへも届かない） | 静的なエラー `MisplacedJump` |

行き先を探すのは関数の本体（と非同期のタスクの本体）の中だけです。`loop_yield` は入れ子の `for` 文や `if` 式を通って、
`break` / `continue` はブロック式を通って行き先へ届きます（open_bugs.md の #34。以前は実行時の `VmForceError` /
`SyntaxError` か、黙って捨てる・無視するだった）。

### 値を返さずに終わったとき

次の場合、式は値を渡さずに終わり、値は `None` になります。

- `else` の無い `if` 式で、どの条件も偽だった
- `match` 式で、どのアームにも合わなかった（`case _` のアーム・enum の全部の値・`True` と `False`・`Union` の全部の型の `is` のアームのどれかがあれば網羅）
- `block_return` に届かずにブロック式の終わりまで来た（⚠ 最後に書いた式 `else: 0` は値ではなく捨てられる）
- `loop_yield` の無い `for` / `while` 式が反復を終えた（本体の直下には `block_return` を書けないので、必ずこうなる）

宣言した型（`->int` など）が `None` を受けないのに、こう終わりうるなら**静的なエラー** `ExprMayEndWithoutValue`
（open_bugs.md の #32）。全部の経路で `block_return` するか、`->Option[T]` と書いて使う前に `is not None` で確かめます。

`loop_yield` を持つ `for` / `while` 式は、`loop_yield` が一度も実行されなくても空のリスト `[]` を返します（値が無いことはない）。

---

## エラーの一覧

| 書いたもの | エラー |
|---|---|
| `bool` でない条件（`if xs:` / `while 1:`） | 静的 `the condition of 'if' must be 'bool'` |
| 大小を比べられない型の比較を条件に書く（`name < age`） | 静的 `IncompatibleComparison` |
| `match` で `case` と `is` のアームを混ぜる（`is` のアームの最後の `case _:` は書ける） | `ParseError` |
| 値の対象に `case 型:` と書く | 静的 `CaseTypePattern` |
| `case x if ..`・`for .. else:`・`while .. else:`・辞書の内包表記 | `ParseError` |
| ブロックの外・ループの後でブロックの中の名前を読む | 静的 `UndefinedName` |
| ループ変数への代入、`let` の要素の書き換え | 静的（不変への代入） |
| `->T` と合わない `block_return` / `loop_yield` の値 | 静的 `BlockExprValueMismatch` |
| `for` / `while` 式の本体の直下の `block_return` | 静的 `BlockReturnInLoopExpr` |
| `->T`（`None` を受けない）の式が値を渡さずに終わりうる | 静的 `ExprMayEndWithoutValue` |
| 置けない場所の `block_return` / `loop_yield` / `return` / `break` / `continue` | 静的 `MisplacedJump` |
| 刻み 0 の `range` | 実行時 `ValueError` |
| 組の分解の数が合わない | 実行時 `ValueError` |

テスト: `gate/lang/control_flow/`（`control_flow.ar`・`control_flow_expr_escape.ar`・`block_return_typecheck.ar`・
`for_mut.ar`・`unpack.ar`・`block_scope.ar`・`expr_end_value.ar`・`jump_place.ar` と、それぞれの `_error`）。
