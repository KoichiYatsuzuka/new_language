# 式 (Expressions)

演算子・リテラル・呼び出し・属性・添字・制御構文の式の書き方と意味です。AST の形は [impl_info/ast.md](../impl_info/ast.md)、
属性の解決の仕組みは [impl_info/runtime.md](../impl_info/runtime.md)。

---

## 演算子の優先順位 (低→高)

| 優先順位 | 演算子・形式 | 結合性 |
|---|---|---|
| 1 | `or` | 左 |
| 2 | `and` | 左 |
| 3 | `not` | 右 (単項) |
| 4 | `==` `!=` `<` `>` `<=` `>=` `in` `not in` `is` `is not` | 非結合 |
| 5 | `\|` | 左 |
| 6 | `^` | 左 |
| 7 | `&` | 左 |
| 8 | `<<` `>>` | 左 |
| 9 | `+` `-` | 左 |
| 10 | `*` `/` `//` `%` | 左 |
| 11 | `-x` `~x` (単項) | 右 |
| 12 | `**` | 右 |
| 13 | `=>` (キャスト) | 右 |
| 14 | `.attr` `[idx]` `(args)` | 左 (後置) |

`x assume タグ`（[14_dependent_types.md 4.3](14_dependent_types.md#43-assume)）は、5 の `|` より弱く結び付きます。比較の右側に書くときは括弧が要ります
（`x == (y assume Pos)`）。

⚠ Python の行列積 `@`（`@=`）と代入式 `:=` は Arrow の式に**ありません**（`ParseError`。`@` はデコレータにだけ使う・
[10_special_features.md](10_special_features.md) の「Python にあって Arrow の構文に無いもの」）。

---

## リテラル

```ar
42
3.14
"hello"
True
False
None
```

**float の表示**（`print` / `str` / `repr`）は CPython の `repr` と同じ最短の往復表現です。10 進の指数が
`-4` 未満か `16` 以上なら指数表記（`1e+20` / `1e-05`）、それ以外は小数表記に `.0` を足します（`3.0`）。
complex も CPython と同じ（`(1+2j)` / `3j`）。

---

## 識別子 (変数参照)

```ar
x
name
```

見えない名前は静的なエラー `name '..' is not defined` です（[02_variables.md](02_variables.md) の「スコープ」）。

---

## f-string

```ar
f"x = {x}, y = {x + y:.2f}"
f"{name!r:>10}|{x=}|{x:{width}.{prec}f}"
```

置換フィールドは Python と同じ `{式[=][!変換][:書式指定]}` です（python_builtins_plan.md のタスク 3-4）。

| 形 | 意味 |
|---|---|
| `{x}` | `format(x)`（`__format__` の無い値は `str(x)` と同じ） |
| `{x:spec}` | `format(x, "spec")`（書式指定の小言語・[12_builtins.md](12_builtins.md) の「`format`」） |
| `{x!r}` / `{x!s}` / `{x!a}` | `repr(x)` / `str(x)` / `ascii(x)`。書式指定があればその後で `format` |
| `{x=}` / `{x = :.2f}` | 式の文字（と `=` 前後の空白）を前に付ける。書式指定・変換が無ければ `repr`（CPython の自己記述の式） |
| `{x:{w}.{p}f}` | 書式指定の中の置換フィールド（f-string と同じに文字列にして連結する） |
| `{{` / `}}` | `{` / `}` |

- 括弧と文字列の中の `!` / `:` / `=` は式の一部（`{d["a:b"]}` / `{xs[1:2]}` / `{a != b}`）。
- 式の中の文字列は、`{` / `}` も外側と同じ引用符も含められます（`f"{'{'}"` / `f"{d["a"]}"`・CPython 3.12 と同じ）。書式指定の引用符はただの文字です（`f"{x:'>10}"`）。
- ⚠ 式の後ろに読めない字句が残ると構文のエラー（`f-string: invalid expression`）。

---

## 文字列の `%` 書式

```ar
"%s is %d years old" % (name, age)     # 値が 2 つ以上なら組で渡す
"%.2f" % 3.14159                       # 値が 1 つなら組にしなくてよい → '3.14'
"%s | %r" % (t, t)                     # str(t) / repr(t)（__str__ / __repr__ を呼ぶ）
"[%6s] [%-6s] [%04d] [%+d]" % ("ab", "ab", 42, 3)
```

左が文字列の `%` は Python の printf 形式の書式です（数どうしの `%` は剰余）。

| 書式 | 意味 |
|---|---|
| `%s` / `%r` | `str(x)` / `repr(x)`。クラスの `__str__` / `__repr__` を呼び、コンテナの中は `repr`（CPython と同じ・known_bugs.md の #4） |
| `%d` / `%i` / `%u` | 整数（`float` は切り捨て・`bool` は 0 / 1） |
| `%f` / `%F` | 小数（既定の精度 6） |
| `%e` / `%E` / `%g` / `%G` | 指数・一般の形（`format()` と同じ綴り・`1.234568e+04`） |
| `%x` / `%X` / `%o` | 16 進・8 進 |
| `%c` | 整数の文字（`"%c" % 65` は `A`） |
| `%%` | `%` そのもの |

- 指定子の前に、フラグ（`-` 左寄せ・`0` 0 埋め・`+` 符号・空白・`#`）、幅（`%6s`）、精度（`%.2f`・`%s` / `%r` では文字の数）を置けます。
- 値が足りなければ `TypeError: not enough arguments for format string`。
- ⚠ CPython と違う所: 値が余ってもエラーになりません（`"%d" % (1, 2)` は `1`。CPython は `TypeError: not all arguments
  converted during string formatting`）。辞書で名前を指す `%(name)s` はありません（`unsupported format character '('`）。
  `%b`（2 進）が使えます（CPython の `str` の `%` には無く `ValueError`）。
- 例題は `examples/basics/percent_format.ar`。書式指定の小言語（`format()` / f-string の `{x:spec}`）は
  [12_builtins.md](12_builtins.md) の「`format`」。

---

## コレクションリテラル

### リスト

```ar
[1, 2, 3]
let empty: list[int] = []    # 空リストは型アノテーション必須
```

要素は左から順に評価します。

### タプル

```ar
(1, "hello", True)
(42,)                        # 末尾カンマで 1 要素タプル
```

`(expr)` はグループ式 (タプルではない)。

### 辞書

```ar
{"key": value, x: y + 1}
```

キー・値の組を左から順に評価します。

**メソッド**（CPython と同じ・python_builtins_plan.md のタスク 3-6）:

| メソッド | 働き | 静的な型 |
|---|---|---|
| `keys()` / `values()` / `items()` | キー・値・`(キー, 値)` の組のリスト（その時点のコピー） | `list[K]` / `list[V]` / `list[tuple[K, V]]` |
| `get(k, default=None)` | 値。無ければ `default` | `Option[V]`（既定値が `V` なら `V`） |
| `pop(k[, default])` | 取り除いて値。無ければ `default`、それも無ければ `KeyError` | `V` |
| `setdefault(k, default=None)` | あれば値、無ければ `default` を入れて（入れた後の）値 | `Option[V]` / `V` |
| `update(other=(), **kw)` | 辞書か `(キー, 値)` の組の列から、続けてキーワード引数から入れる | `None` |
| `popitem()` | 最後に入れた `(キー, 値)` を取り除いて返す（空なら `KeyError`） | `tuple[K, V]` |
| `clear()` / `copy()` | 空にする / 別の辞書 | `None` / 同じ辞書型 |

- 書き換えるメソッド（`pop` / `popitem` / `setdefault` / `update` / `clear`）は `let` の辞書には呼べません（静的なエラー）。
- 型つきの辞書（`dict[str, int]`）へ入れる `update` / `setdefault` は `d[k] = v` と同じく型を確かめます。
- ⚠ `copy()` はディープコピーです（`mut e = d` と同じ。CPython は浅いコピー）。⚠ Arrow のソースに `del d[k]` はありません（`d.pop(k)` を使う。Python のモジュールの `del d[k]` は消せる・
  [09_imports.md](09_imports.md) の「`del`」）。

### セット

```ar
{1, 2, 3}
```

辞書と同様の構文ですが、パーサーが先読みで `{val, ...}` と `{key: val, ...}` を区別します。

---

## 算術演算子

```ar
a + b    # 加算 (str 連結にも使用)
a - b    # 減算
a * b    # 乗算
a / b    # 除算 (常に float)
a // b   # 整数除算 (floor)
a % b    # 剰余
a ** b   # べき乗 (右結合)
```

**結果の型**:
- `int + int` → `Int`、`float + float` → `Float`、`int + float` → `Float`
- `str + str` → `Str` (連結)
- `list + list` → 連結した新しいリスト
- 演算できない型の組み合わせは静的なエラー `IncompatibleBinOp`（型が分からなければ実行時の `TypeError`）

### 文字列乗算

```ar
"ab" * 3   # → "ababab"
[1] * 3    # → [1, 1, 1]
```

### 除算の注意

- `/` は常に `float` を返します。0 で割ると `ZeroDivisionError`（`int / int` は `division by zero`、どちらかが `float` なら
  `float division by zero`・CPython と同じ）。⚠ 2026-12-23 より前は、`float` の `/` だけ `inf` / `nan` になっていました
  （open_bugs.md の #22）。無限大が要るときは `float("inf")` と書きます
- `//` は `int // int` → `int`、それ以外 → `float`
- `//` と `%` は **CPython と同じ**: 商は負の無限大の方向へ切り捨て、`%` の結果は割る数と同じ符号
  （`-7 // 2 == -4`・`7 % -2 == -1`・`-7 // -2 == 3`）。float も CPython の `_float_div_mod` と同じ式
  （`0.1 % 0.01` は `3.469446951953614e-18`、`6.0 % -3.0` は `-0.0`）。0 で割ると `ZeroDivisionError`
  （`float floor division by zero` / `float modulo`）
- `**` は、float になるとき CPython と同じ値です。0 の負の数乗（`0.0 ** -1.0`・`0 ** -1`）は `ZeroDivisionError`、有限の数どうしの結果が
  大きすぎれば（`10.0 ** 400`）`OverflowError` です（コンパイルしたコードと `pow()` も同じ・open_bugs.md の #68）。⚠ 負の数の小数乗
  （`(-8.0) ** 0.5`）は `nan` です（CPython は複素数）。`int ** int` の型は [08_type_system.md](08_type_system.md)

---

## 比較演算子

```ar
a == b    # 等値
a != b    # 非等値
a < b
a > b
a <= b
a >= b
a in b    # b が a を含む (リスト・辞書・文字列)
a not in b
```

結果は `bool` です。`1 == 1.0` は `True` です。

**静的検査**: 決して真にならない `==` / `!=` / `in` / `not in`（`1 == "a"`・別のクラスどうしなど）は静的なエラーです。
trait 型の値は、それを実装するクラスの値や別の trait 型の値と比べられます（`examples/typing/trait_equality.ar`・`_error`）。

list 同士・tuple 同士の大小比較（`<` / `<=` / `>` / `>=`）は CPython と同じ辞書順です（最初に違う要素だけを
比べ、違いが無ければ長さで決める）。list と tuple は比べられません（`TypeError`）。比べられない要素に届いた
ときだけ `TypeError`（`(1, 'a') < (2, 3)` は `True`）。

set / frozenset の大小比較は**包含関係**です（CPython と同じ）: `a <= b` は部分集合、`a < b` は真部分集合、
`>=` / `>` はその逆。set と frozenset は組んで比べられ、`frozenset({1}) == {1}` も `True` です
（python_builtins_plan.md のタスク 3-1）。

---

## 論理演算子

```ar
a and b   # 短絡評価: a が falsy なら a を返す、そうでなければ b を返す
a or b    # 短絡評価: a が truthy なら a を返す、そうでなければ b を返す
not a     # 論理否定: Bool を返す
```

Python と同じく短絡評価です。⚠ `if` / `while` の条件は `bool` でなければなりません（[04_control_flow.md](04_control_flow.md)）。

---

## ビット演算子

```ar
a & b    # AND
a | b    # OR
a ^ b    # XOR
~a       # NOT (単項)
a << n   # 左シフト
a >> n   # 右シフト
```

`int` 型にのみ適用可能。

---

## 型ガード (`is` / `is not`)

```ar
if x is int:
    # このブロック内で x は int として扱われる
    let val = x + 1

if y is not None:
    # y は None でないことが保証される
    y.do_something()
```

実行時に値の型を確かめて `bool` を返します。`if` の分岐の中では型が絞り込まれます（[08_type_system.md](08_type_system.md) の「型ガードによる絞り込み」）。

`is not` は `Union` / `Optional` 型の変数にのみ使用できます。
非 Union 型に使うと静的型エラー `IsNotOnNonUnion` が発生します。

---

## キャスト演算子 (`=>`)

```ar
let v: MyType = raw_value => MyType
```

1. 右が `new_type` の型 → その型の値を作る（`5.0 => Meters`）
2. 左の値が `__cast__[T]` を持つ → それを呼ぶ
3. Python とのやり取りの型（`xs => py_list[int]` / `pl => list[int]`）・`fixed_list[C]` → 写して変える
4. それ以外 → エラー（型で分かれば静的、分からなければ実行時の `TypeError`）

⚠ 基本型どうしの変換（`3.7 => int`）には使えません。`int(x)` / `float(x)` を使います。

---

## 関数呼び出し

```ar
func(a, b, c)           # 位置引数
func(x=1, y=2)          # キーワード引数
func(a, keyword=b)      # 混在
template_fn[T](args)    # テンプレート型引数付き呼び出し
```

引数は書いた順に評価します。仮引数への渡し方・既定値・可変長・展開（`*xs` / `**d`）は [05_functions.md](05_functions.md)。

---

## 属性アクセス

```ar
obj.name
self.field
module.function
```

値の種類に応じて次の順に探します:
- `Instance`（CPython の `object.__getattribute__` と同じ順）:
  1. クラス側（`static mut` / `const`）の**データディスクリプタ**（`__get__` と `__set__` / `__delete__` を持つ値）→ `__get__(obj, C)`
  2. フィールド
  3. クラス側の**非データディスクリプタ**（`__get__` だけ）→ `__get__(obj, C)`
  4. クラス側の値（`const` / `static mut`）そのもの
  5. メソッド（**レシーバを束縛した関数**・[06_classes_traits.md](06_classes_traits.md) の「メソッドを値として読む」）・`gen` メソッド
- `Class`:
  1. `__name__` / `__qualname__`（クラスの名前）
  2. `const` / `static mut`（ディスクリプタなら `__get__(None, C)`。`property` は自分自身を返す）
  3. メソッド（束縛しない関数）
  4. `name`（クラスの名前。⚠ 同じ名前のメンバーがあればメンバーが先）
- モジュール → そのモジュールの名前
- 組み込みの値（`str` / `list` / `dict` …）→ 組み込みのメソッド（レシーバを束縛した関数）

ディスクリプタは [06_classes_traits.md](06_classes_traits.md) の「ディスクリプタ」、組み込みの `property` は同じファイルの
「組み込みの `property`」を参照。

**代入** `obj.attr = v`: クラス側のデータディスクリプタなら `__set__(obj, v)`、`static mut` なら
共有セルを書き換え、それ以外はフィールドへ格納します（`const` への代入は `TypeError`）。`C.attr = v` は `static mut` の
値を置き換えます（ディスクリプタの `__set__` は呼びません）。

**呼び出し** `obj.m(args)`: メソッドを探し、無ければ属性として読んでその値を呼びます（フィールドに入れた関数・
`__get__` が返す関数。[06_classes_traits.md](06_classes_traits.md) の「メソッドの検索順序」）。

**アクセス制御**: `private`/`protected` 違反は静的なエラーです（`PrivateAccessError` / `ProtectedAccessError`）。
名前を文字列で渡す `getattr` / `hasattr` / `setattr` は、Arrow のインスタンス・クラスの **public のメンバーだけ**を見ます。
クラスのメソッドの中からでも、private / protected の名前は `AttributeError` です（`hasattr` は `False`、既定値つきの
`getattr` は既定値。Python から見るのと同じ規則）。

---

## トレイト修飾アクセス (`::`)

```ar
obj::Trait.field
self::Creature.hp = self::Creature.hp - dmg
```

trait で宣言した**フィールド**を、どの trait のものかを明示して読み書きします。
`self.hp` と書くのと同じフィールドです。

2 つの trait が同じ名前のフィールドを持つとき、両方を実装するクラスでは別々のフィールドで、`::` で書き分けます
（無修飾の `obj.hp` は静的なエラー `AmbiguousTraitField`・[06_classes_traits.md](06_classes_traits.md)）。

```ar
trait Creature:
    mut hp: int
trait Item:
    mut hp: int

class Golem(Creature, Item):
    fn __init__(mut self, life: int, durability: int) -> None:
        self::Creature.hp = life
        self::Item.hp = durability
```

メソッドに使うと、クラスが継いだ trait の**既定の実装**を呼びます（`obj::Trait.method(args)`・値として読むと束縛メソッド）。
クラスがそのメソッドを上書きしていても元の実装を呼べます（open_bugs.md の #40）。trait のフィールドでも、クラスが継いだ trait の
既定の実装でもない名前（本体が `...` のメソッド・継いでいない trait）は静的なエラー `NoSuchMember` です。

---

## 添字アクセスとスライス

```ar
items[0]
items[-1]         # 負インデックス (末尾から)
items[1:3]        # 1 番目から 3 番目の手前まで
items[::2]        # 1 つおき
items[1:10:2]
items[1::2]
d["key"]          # 辞書アクセス
grid[1:, 0]       # 項ごとにスライス・式・`...` を書ける
grid[..., 0]      # `...` は唯一の値 `Ellipsis`（添字の項だけ）
```

- list / tuple / str / bytes → 位置（負の位置は末尾から）。str は 1 文字の str、bytes は `int`
- dict → キー（無ければ `KeyError`）
- スライス → 同じ種類の値（ステップも書ける）
- `__getitem__` を持つクラス → それを呼ぶ。型検査は添字を仮引数の型と照らし（どのオーバーロードにも合わなければ静的なエラー）、
  結果に戻り値の型を付ける（スライスの添字も同じ）。代入の左辺（`obj[k] = v`）は `__setitem__` を呼ぶ

**項を並べた添字・`...`**（pandas_import_plan.md 2-3）: `a[x, y]` は `a[(x, y)]` で、各項はスライスでも `...` でもよい
（Python と同じ）。受け取るのは `__getitem__` / `__setitem__` を持つオブジェクト（Python のオブジェクトでは numpy の `a[1:, 0]`・pandas の
`df.loc[:, "a"]`）。⚠ `...` を値として書けるのは添字の項だけで、ほかの場所では `Ellipsis` と書く。
**スライスの境界**: スライスの値は境界に何でも持てる（CPython の `slice` と同じ）。Arrow の list・str・bytes・tuple を
切り出すときは int・`Index`・省略でなければならず、型で分かれば静的なエラー、分からなければ CPython と同じ
`TypeError: slice indices must be integers or None or have an __index__ method`。CPython のオブジェクトの添字（型が CPython の
クラスか `Any`）は境界の型を問わない（pandas の `df.loc["b":"d"]`）（`examples/interop/py_int_slices.ar`・`_error`・
`_runtime_error`）。⚠ 以前はスライスを作るときに境界を int・`Index`・`None` に限っていた。
⚠ `xs[1::2]`（end を省略して step を書く）は以前 `::` をトレイトの指定（`obj::Trait.attr`）と読んで構文のエラーだった。
今は `::` の後ろに名前と `.` が続くときだけトレイトの指定（`examples/collections/slice_begin_step.ar`）。

**文字列の単位**: 文字列の添字・スライス・反復・`len(s)`・`find` / `rfind` / `index` / `rindex` / `count` の位置はどれも**文字**単位です
（負の位置は末尾から数える・Python と同じ）。UTF-8 のバイト数が要るときは `len(s.encode("utf-8"))`
（`implementation_plans/ffi_value_exchange_plan.md` 7-2。以前は `len` と `find` などがバイト単位で、添字と食い違っていました）。

---

## テンプレート型引数適用

```ar
Container[int]
Template[int](args)  # Call の func に TemplateInstantiate を使用
```

テンプレートの型引数は、呼び出し（`f[int](x)` / `Box[int](..)`）・注釈（`let b: Box[int]`）・型テスト（`x is Box[int]`）に書きます。

`x[..](..)` は、`[..]` の中が型として読めない（数・文字列・演算子・`(`・スライス）か、`[` の左が変数（`let` / `mut` / `const` /
`for` / `except .. as` / 仮引数で束縛した名前、`self.handlers` のように変数から始まる属性、`make()` のように名前でない式）なら、添字で
取り出した値の呼び出しです（`fs[0]()`・`fs[i]()`・`d["k"]()`・`self.handlers[k](v)`・CPython と同じ）。それ以外はテンプレートの呼び出しです
（open_bugs.md #84。以前は全部テンプレートの呼び出しとして読み、`fs[0]()` は構文のエラーでした）。

---

## ブロック式

```ar
let result = block ->int:
    mut x = 0
    for i in range(10):
        x += i
    block_return x
```

`block_return val` でブロック式を終えて値を返します（`block_return` に届かなければ `None`・[04_control_flow.md](04_control_flow.md)）。

`block:` を**文**として書いた場合（値を受けない）、中の `return` は普通の文と同じく関数から抜けます
（囲む `try` の `finally` も走る）。⚠ ブロック**式**の中の `return`（式の途中から関数を抜ける形）は作れません。

---

## if 式

```ar
let label = if score >= 90 ->str:
    block_return "A"
elif score >= 80:
    block_return "B"
else:
    block_return "C"
```


---

## for 式

```ar
let squares = for i in range(5) ->list[int]:
    loop_yield i * i
```

`loop_yield val` で値をリストに積みます（本体の直下に `block_return` は書けない・[04_control_flow.md](04_control_flow.md)）。

---

## while 式

```ar
let found = while condition ->str:
    let item = next()
    if item.matches(target):
        block_return item
```


---

## match 式

```ar
let msg = match code ->str:
    case 200:
        block_return "OK"
    case 404:
        block_return "Not Found"
    case _:
        block_return "Unknown"
```

