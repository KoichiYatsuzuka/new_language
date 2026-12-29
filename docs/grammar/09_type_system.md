# 型システムと静的型検査

Arrow は**実行の前に**プログラム全体の型を検査し、エラーが 1 件でもあれば実行しません。エラーは途中で止めずに全部集め、
表にしてまとめて出します（処理の流れは [00_overview.md](00_overview.md)）。

---

## 型注釈の書き方

```ar
let x: int = 42
mut name: str = "Alice"
fn add(a: int, b: int) -> int:
    return a + b
```

- **関数の仮引数と戻り値には型注釈が必須**です（`MissingParamTypeAnn` / `MissingReturnTypeAnn`）。
- 変数の注釈は省けます（右辺から推論する・[型推論](#型推論)）。書けば右辺と照らします（`VarTypeMismatch`）。
- `int` は `float` に自動では変わりません。`let z: float = 3`・`float` の仮引数への `3`・`list[float]` の `[1, 2]` は静的なエラーです。
  `3.0` と書くか、`float(n)` で変えます。
- **容器の注釈には要素の型が要ります**: `list[int]` / `dict[str, int]` / `tuple[int, str]`。素の `list` / `dict` / `set` /
  `tuple` は注釈に書けません（`BareContainerAnnotation`）。要素の型を問わないときは `list[Any]` と明示します。
  型テストの位置（`x is list` / `x mustbe list` / `match` の `is list:`）では素の名前を書けます（「リストかどうか」を問う）。
- 存在しない型の名前は `UnknownTypeName`、型引数を取らない型に `[...]` を付けると `TypeTakesNoTypeArgs` です（`str[int]`）。
- import したモジュールの型は、モジュールの名前で呼びます（`import tags as t` → `let x: t.Tag`）。import していないモジュールの型は
  書けません（`UnimportedModuleType`・[10_imports.md](10_imports.md)）。

---

## 基本型

| 型 | 説明 |
|---|---|
| `int` | 64 ビット符号付き整数。結果が収まらない演算（`+` / `-` / `*` / `**` / `<<` / 単項 `-` / `abs()` など）は `OverflowError`（黙って折り返さない） |
| `float` | 64 ビット浮動小数点 |
| `bool` | `True` / `False` |
| `str` | Unicode 文字列 |
| `bytes` | 不変のバイト列（下の節） |
| `None` | 値なし |
| `uint` | 符号なし整数（`id(x).value` など） |
| `complex` | 複素数（`complex(1, 2)`） |
| `int8` … `int64` / `uint8` … `uint64` / `float32` / `float64` | C の幅つきの型。外部の関数（C / C++）とのやり取りと `Ptr[T]` の要素に使う（[10_imports.md](10_imports.md) の C / C++ の節） |

- `int ** int` の静的な型は、指数が負でない整数のリテラルのとき（`b ** 2`）だけ `int` です。それ以外は `Union[int, float]` で
  （`2 ** -1` は `0.5`）、`int` の変数へ入れるには `is int` で絞り込むか明示的に変換します。

### `uint` と `int`

`uint` は `int` を期待する所へ**暗黙に `int` として**入ります。型検査がその式に `int` への変換を書き入れるので、実行時は
`int` の値になります。

```ar
let p = id(xs)
print(p.value > 0)          # True（p.value は uint）
let n: int = p.value        # int の変数・仮引数・戻り値・フィールド・容器の要素へ入る
let h = uint(7)
print(h + 1, h - 10)        # 8 -3（uint の算術は int の算術。結果は int）
mut u: uint = uint(5)
u += 1                      # 読んだ値を int にして計算し、u へ入れる
let d: dict[int, str] = {7: "seven"}
print(d[h], [1, 2, 3][uint(1)])   # 添字・キーにも使える
```

- 入るのは `int` の所（`Option[int]` など `int` を含む型も）だけです。`str` / `float` の所、容器ごと（`list[uint]` を
  `list[int]` へ）は静的なエラーです。`int` は `uint` の所へ入ります（値は `int` のまま）。
- `==` / `!=` は変換せずに数として比べます（`uint(3) == 3` は `True`）。
- `uint` は 0 以上の数だけを持ちます。負の定数で初期化するのは静的なエラーです（`uint(-1)`・`let u: uint = -2`・`uint` の
  仮引数や戻り値・フィールド・要素へ `-3`、リテラルの要素 `let xs: list[uint] = [-1]` も）。値が実行まで分からない `uint(n)` は
  `n` が負なら `OverflowError` です（黙って `2^64 + n` に折り返しません）。`Union[int, uint]` のように `int` も入る所なら、
  負の数は `int` として入ります。
- `int` に収まらない `uint`（2^63 以上）を `int` として使うと `OverflowError` です（黙って負の数にしません）。
- 属性・添字への複合代入の左辺（`c.u += 1`）は変換できないので、`uint` のフィールドには `c.u = c.u + 1` と書きます。

### `bytes` — バイト列

C の `char*` などを、文字列に変換する前のまま扱うための不変のバイト列です。`str` とは別の型で、
相互の変換は文字コードを書いて明示的に行います（黙って UTF-8 とみなしません）。

```ar
let b: bytes = "日本語".encode("shift_jis")   # str → bytes
let s: str = b.decode("cp932")                 # bytes → str
let raw = bytes([104, 105, 255])               # 0〜255 の int のリストから
print(raw)                                     # b'hi\xff'
let lit = b"hi\xff"                            # バイト列のリテラル（`raw` と同じ値）
print(len(raw), raw[0], raw[0:2])              # 3 104 b'hi'
for x in raw:                                  # 各要素は 0〜255 の int
    print(x)
```

- `len` / 添字（`int`）/ スライス（`bytes`）/ 反復（`int`）/ `==` と順序比較 / `+`（連結）/ `*` / `in`（部分列、または 0〜255 の
  `int`）。`dict` のキー・`set` の要素にもなる。`str` とは混ぜられない
- 文字コード: `utf-8`（既定）・`utf-16-le` / `utf-16-be`・`ascii`・`latin-1`・`shift_jis`（`cp932`）・その他の WHATWG の名前
  （`euc-jp` / `gbk` / `big5` …）。変換できないバイト列・文字は `UnicodeDecodeError` / `UnicodeEncodeError`
  （`ValueError` の派生）。置き換え文字（U+FFFD・`?`）にするのは `errors="replace"` と書いたときだけ
- `bytes(n)` は n バイトのゼロ（C の出力バッファを用意するのに使う）。`bytes(str)` は `TypeError`（`s.encode(..)` を使う）

---

## コレクション型

`list[T]`・`dict[K, V]`・`set[T]`・`frozenset[T]`・`tuple[T1, T2, ...]`・`fixed_list[T]`・`list_like[T]` と、Python とのやり取りに使う
`py_list[T]` / `py_dict[K, V]` / `py_set[T]` があります。要素の型の決まり方・空のコレクション・長さと型の関係・操作は
[06_collections.md](06_collections.md) にあります。

---

## `Ptr[T]` — 外部のメモリを指す値

外部の関数（C / C++ などのブリッジ）が返すポインタを、中身を展開しないまま持つ型です
（`implementation_plans/ffi_value_exchange_plan.md` D-3）。**コンストラクタは無く**、Arrow から作ることはできません
（外部の関数が返します）。外部の関数との受け渡しの約束（長さ・要素の型名・解放の責任）は
[`docs/ptr_protocol.md`](../ptr_protocol.md) にあります。

```arrow
fn sum_ints(let p: Ptr[int32]) -> int:
    mut total = 0
    for x in p.to_list():        # list[int]: C の int32 を読んで Arrow の int にしたコピー
        total += x
    return total

fn text(let p: Ptr[uint8]) -> str:
    return p.to_bytes().decode("utf-8")   # 文字データだけ bytes にできる

fn as_ints(let p: Ptr[void]) -> list[int]:
    let q = p mustbe Ptr[int32]           # void から戻すときは検査して変換する
    return q.to_list()
```

- **`T`** は C の幅つきの型（`int8` … `int64`・`uint8` … `uint64`・`float32`・`float64`）・構造体・`void`。
  Arrow の `int` / `float` は幅を持たないので書けません（`Ptr[int]` は静的エラー `PtrElemNotCType`）。要素型を書かない `Ptr` も
  注釈には書けません（`x is Ptr` のような型テストでは書けます）
- **できること**: `==`（同じ `Ptr` のコピーどうしだけが等しい）・外部の関数へ渡し返す・`p.release()`・
  `p.to_list() -> list[T]`・`p.to_bytes() -> bytes`（要素が `int8` / `uint8` / `uint16` のときだけ）。展開した値はコピーで、
  元のポインタとはつながりません
- **できないこと**: アドレスの取得・加算、整数からの生成、中身の書き込み（静的エラー `PtrMethodUnavailable` など）
- **変換**: どの `Ptr[T]` も `Ptr[void]` として渡せます。逆は `p mustbe Ptr[T]` で、作られたときの要素型と一致するときだけ
  成功します。要素型の分かっている `Ptr` どうし（`Ptr[int32]` と `Ptr[int64]`、`Ptr[Db]` と `Ptr[File]`）は別の型です
- **解放**: 所有しているメモリは、最後の参照がなくなったとき（または `p.release()`）に 1 回だけ解放されます。コピーは同じ
  メモリを共有します。借用しているもの（外部が持ち続けるメモリ）を `release()` すると `ValueError` です
- 書き込み用ポインタの引数（`mut`）にも `let` の `Ptr` を渡せます（Arrow から中身を書き換える手段が無いため）

---

## 特殊型

### `Any` — 何でも入る型

```ar
let val: Any = get_unknown()
# val.attr     → 静的型エラー OperationOnAny
# val + 1      → 静的型エラー OperationOnAny
if val is int:
    let n = val + 1   # ここでは int として扱える
```

`Any` の値には、属性の読み出しも演算もできません（`OperationOnAny`）。Python と違い「何でもできる型」ではなく
「何も分からない型」です。`is` で絞り込むか `mustbe` で確かめてから使います。

`object` は注釈では `Any` と同じに読みます（`object()` を呼ぶことはできません・`ObjectCallInArrow`）。

### `Union[T1, T2, ...]` — 合併型

```ar
let result: Union[int, str] = get_value()
if result is int:
    let n: int = result   # int として扱える
```

- Union の値にはそのまま演算・属性の読み出しができません（`OperationOnUnion`）。型ガードで絞り込みます。
- Union の値は、**どの構成型も受かる**型へ渡せます（引数・変数・戻り値）。`Option[int]` は `Union[int, str, None]` へ
  渡せますが、`Union[int, str]` は `Option[int]` へ渡せません（`str` が来うる）。構成型の順序は問いません。

### `Option[T]` — 値が無いかもしれない型

`Option[T]` は `Union[T, None]` と同じです。`is not None` で絞り込んで使います。

```ar
fn find_user(id: int) -> Option[User]:
    ...

let user = find_user(42)
if user is not None:
    user.greet()   # user は User 型として扱える
```

⚠ Python の `Optional[T]` は書けません（`TypeTakesNoTypeArgs`）。`Option[T]` と書きます。

### `Intersection[T1, T2, ...]` — 交差型

`Intersection[T1, T2, ...]` は、値が **すべての構成型を同時に満たす** ことを表す型です。
`Union` が「どれか一つ」であるのに対し、`Intersection` は「すべて」の型制約を要求します。

```ar
trait Flyable:
    fn fly(self) -> str:
        ...

trait Swimmable:
    fn swim(self) -> str:
        ...

class Duck(Flyable, Swimmable):
    let name: str
    fn fly(self) -> str:
        return self.name + " is flying"
    fn swim(self) -> str:
        return self.name + " is swimming"

# Flyable かつ Swimmable を同時に要求する
fn show_abilities(creature: Intersection[Flyable, Swimmable]) -> None:
    creature.fly()    # Flyable のメンバーに直接アクセス可能
    creature.swim()   # Swimmable のメンバーにも直接アクセス可能

let duck = Duck("Donald")
show_abilities(duck)   # Duck は Flyable と Swimmable を両方継承するので OK
```

- 構成型にはクラス名・trait 名・protocol 名を混ぜて書けます（2 つ以上）。
- すべての構成型のメンバーに、絞り込まずにアクセスできます。
- 引数に渡す値は、すべての構成型を実装（protocol なら適合）していなければなりません。
- `Intersection[list[int], Sorted]` のように、`tag` で宣言した性質も並べられます（[15_dependent_types.md 4](15_dependent_types.md#4-タグ)）。
- `is C` で絞り込めるのは、`C` がすべての構成型を満たすときだけです（満たさなければ `IntersectionGuardTypeFails`）。
  `is not` は使えません（`IsNotOnNonUnion`）。
- 構成型どうしに同じ名前のメンバーがあるとき、名前・型・アクセスがすべて同じなら警告 `IntersectionMemberDuplicate`、
  型やシグネチャが違えばエラー `IntersectionMemberConflict` です。

### `Result[T, E]` — 結果型

`Result[T, E]` は成功値 `Ok(T)` または失敗値 `Err(E)` を表す型です。例外ではなく戻り値で失敗を返すときに使います。

```ar
fn divide(a: int, b: int) -> Result[int, str]:
    if b == 0:
        return Err("division by zero")
    return Ok(a // b)

let r = divide(10, 0)
if r.is_ERR():
    print("失敗:", r)       # 失敗: division by zero（分岐の中の r は Err の中の値）
```

- `r.is_OK()` / `r.is_ERR()`（引数なし）で成否を確かめます。ガード無しで演算・属性の読み出しをすると `OperationOnUnion` です。
- `T` と `E` は異なる型でなければなりません（`ResultSameTypes`）。
- `if r.is_OK():` の中の `r` は `Ok` の中の値（型は `T`）、`if r.is_ERR():` の中は `Err` の中の値（型は `E`）です。分岐の中では
  付け替えも中身の書き換えもできません（[04_control_flow.md](04_control_flow.md) の「`Result[T, E]` のガード」）。
- `Ok(x)` / `Err(x)` の中身の型は宣言の `T` / `E` と照らします（`-> Result[int, str]` の `return Ok("s")` や `Ok(a / b)`（`float`）は
  静的なエラー）。注釈の無い `let r = Ok(1)` は、エラーの側の型が決まりません。

### `type[T]` — クラスそのもの

```ar
fn create(cls: type[MyClass]) -> MyClass:
    return cls(1)
```

クラスを値として受け渡すときの型です。クラスの値の呼び出し（`cls(1)`・`let K = MyClass` の `K(1)`・`ks[0](1)`）は、クラスの名前を書いた
呼び出し `MyClass(1)` と同じに引数を検査し、結果は `MyClass` です。`cls.name` はクラスの名前（`str`・同じ名前のメンバーがあればその
メンバー）です。

### `function` 型

`function[let int]->int` などの関数の型です。書き方は [05_functions.md](05_functions.md) の「関数型の注釈」を見てください。
`let` / `mut` も型の一部で、`function[let T]->R` へ `mut` の仮引数の関数は入りません（逆は入ります）。

### `Self` 型

クラス・trait の中でだけ使える、そのクラス自身を表す型です。`Self(..)` はそのクラスのコンストラクタです。
`new_type` で作った型では、`Self` はその新しい型になります（[07_classes_traits.md](07_classes_traits.md)）。

```ar
class Node:
    let value: int
    mut next: Option[Self]
    static mut made: int = 0
    fn clone(self) -> Self:
        return Self(self.value, self.next)
    static fn chain(values: list[int]) -> list[Self]:
        Self.made += 1
        return [Self(v, None) for v in values]
```

- **型として**: 注釈のどこにでも書けます（`list[Self]`・`Option[Self]`・`function[let Self]->Self`・可変長・`mustbe Self`・`=> Self`）。
  呼ぶ側では、レシーバのクラスとして読みます（`node.next` は `Option[Node]`）。
- **値として**: メソッド・`static fn`・`class_method fn`・`gen` の本体と、その中の入れ子の関数・内包表記で、いまのクラスを指します。
  型は `type[Node]` です。trait の既定の本体では、どのクラスで動くかが決まらないので、`Self(..)` の引数は静的に検査しません。
- 値としての `Self` は、関数の本体の外（仮引数の既定値・`const` や `static mut` の値）では構文のエラーです。クラスの名前を書いてください。
  `Self` への代入（`Self = ..`）も構文のエラーです（`Self.made = 3` は `C.made = 3` と同じで書けます）。

### protocol と組み込みの protocol

`protocol` は、メンバーの形だけで満たす型（構造的部分型）です。`Iterable[T]` / `Sequence[T]` / `Mapping[K, V]` / `Sized` /
`SupportsIndex` などの組み込みの protocol もあり、組み込みの値も満たします（`list[int]` は `Sequence[int]`）。
詳しくは [07_classes_traits.md](07_classes_traits.md) の「protocol 定義」と「組み込みの protocol」。

---

## `mustbe` — 実行時の型の確かめ

`式 mustbe 型` は、式の値がその型かを**実行時に**確かめ、合えば値を返します。合わなければ `TypeError` です。
静的な型は右辺の型になるので、以降はその型として検査されます。

```ar
let x: Any = compute()
let n = x mustbe int     # 実行時に int か確かめる。静的な型は int
let doubled = n * 2

let s: Any = "hello"
let m = s mustbe int     # TypeError: mustbe assertion failed at ..: expected `int`, got `str`
```

**実行時に確かめる範囲**

| 型 | 確かめること |
|---|---|
| 基本型（`int` / `float` / `str` / `bool` / `None`） | 値の型 |
| コレクション（`list[T]` / `dict[K, V]` / `set[T]` / `tuple[..]`） | **外側の種類だけ**（要素の型は見ない・警告 `MustBeElemTypeUnchecked`） |
| `function` / `function[..]->R` | 呼べるかだけ（シグネチャは見ない・警告 `MustBeFunctionSignatureUnchecked`） |
| クラス名 | そのクラス（か、その trait を実装したクラス）のインスタンスか |
| テンプレートの具体化（`Box[int]`） | 型引数まで同じ具体化か（`Box[int]` の値は `Box[str]` に合わない。`Box` だけなら、どの具体化にも合う） |
| protocol 名 | protocol が求めるメンバーがすべてあるか（`Iterable[int]` の型引数は見ない・警告 `MustBeElemTypeUnchecked`） |
| `Union[T, U]` / `Option[T]` / `Intersection[T, U]` | どれか 1 つに合うか / `None` か T に合うか / 全部に合うか（中身はこの表のとおり） |
| `Result[T, E]` | `Ok` の値が T に、`Err` の値が E に合うか |

```ar
fn greet() -> int:
    return 42

let f: Any = greet
let g = f mustbe function[]->int     # 静的な型: function[]->int（警告: シグネチャは確かめない）
let r = g()                          # 静的な型: int
```

- `xs mustbe list` のように要素の型を書かなければ、静的な型は要素の型の無い `list` です。要素の型の無い容器は、同じ種類の
  要素の型つきのもの（`[1, 2]` は `list[int]`）と `==` / `!=` で比べられます。`set` と `list[int]` のように種類が違えば静的エラーです。
- 数は求めた型に変えて返します。`mustbe int` に来た `uint` は `int` に、`mustbe float` に来た `int` / `uint` は `float` になります
  （`3 mustbe float` は `3.0`）。`bool` は数とみなさず `TypeError`、`float` を `int` にはしません。`int` に収まらない `uint`（2^63 以上）を
  `mustbe int` で受けると `OverflowError` です。`mustbe uint` に来た `int` は `uint` になり、負の数は `uint(n)` と同じ `OverflowError` です。`is` は変換しません（`3 is float` は `False`）。
- 決して成功しない `mustbe`（`"s" mustbe int` や、`Box[int]` の値の `mustbe Box[str]` のように、型が分かっていて合わない）は静的なエラー `MustBeCanNeverSucceed` です。

---

## 型ガードによる絞り込み

条件が型ガードなら、その分岐の中で変数の型が絞り込まれます（制御構文の側の説明は [04_control_flow.md](04_control_flow.md)）。

| 書き方 | 分岐の中の型 |
|---|---|
| `if x is T:` | `T` |
| `if x is not None:` | `Option[T]` → `T` |
| `if x is not T:`（`x` が `Union`） | `T` を除いた残りの型 |
| `match x:` の `is T:` のアーム | `T` |
| `let y = x mustbe T` | `y` が `T`（絞り込みではなく、確かめた値の束縛） |

```ar
let x: Union[int, str] = get_value()
if x is int:
    let doubled = x * 2       # x は int

let y: Option[str] = maybe_str()
if y is not None:
    print(y.upper())          # y は str
```

- 絞り込まれるのは**その分岐の中だけ**です。⚠ `else:` の中、`if x is None: return ..` の後ろ（早期 return）、`while x is not None:`
  の本体では元の型のままです（open_bugs.md の #33）。
- `is not` は `Union` / `Option` の値にだけ使えます（それ以外は `IsNotOnNonUnion`）。
- 実行時の `is` は値の外側の種類しか見ないので、要素の型つきの型テスト（`x is list[int]`）は書けません（`GuardTypeNotTestable`）。
  テンプレートの具体化（`x is Stack[int]`）は書けます。存在しない型の名前は `UnknownGuardType` です。

---

## 属性の型

`obj.x` の型はメンバーの宣言型です。存在しないメンバーは静的なエラー `NoSuchMember` です（クラスのメンバーはクラス本体の宣言で
決まるため）。次の 2 つは宣言型そのものではなく、実行時に起きることに合わせた型で検査します。

### 属性に入れた関数を呼ぶ（`obj.f(x)`）

メソッドの無い名前の呼び出しは、メンバーの型で検査します（[07_classes_traits.md](07_classes_traits.md) の「属性に入れた関数を呼ぶ」）:

| メンバーの型 | 検査 |
|---|---|
| `function[let int]->int` など引数の分かる関数型 | 引数の数・型を検査し、戻り値の型が呼び出しの型 |
| `type[C]`（クラス変数に入ったクラス） | `C` のインスタンス |
| 呼べない型（`int` など） | `'int' is not callable`（値を呼ぶのと同じエラー・`NotCallable`） |

### ディスクリプタ

クラス側（`static mut` / `const`）のメンバーの宣言型が `__get__` を持つクラスなら、そのメンバーはディスクリプタです
（[07_classes_traits.md](07_classes_traits.md) の「ディスクリプタ」）。

| 書き方 | 照合する型 |
|---|---|
| `obj.x` / `C.x`（読み） | `__get__` の戻り値の型 |
| `obj.x(..)`（呼び出し） | `__get__` の戻り値の型を呼ぶ |
| `obj.x = v`（データディスクリプタ） | `__set__` の `value` の型（型が書いていなければ検査しない） |
| `obj.x = v`（非データディスクリプタ） | メンバーの宣言型 |
| `C.x = v`（クラスへ代入） | メンバーの宣言型（ディスクリプタのクラス） |

```ar
class F:
    fn __get__(self, obj: Any, owner: Any = None) -> float:
        return 1.5
    fn __set__(self, mut obj: Any, value: float) -> None:
        pass

class T:
    static mut f: F = F()
    const k: F = F()

mut t = T()
let x: float = t.f        # OK（__get__ の戻り値）
t.f = 2.5                 # OK（__set__ の value）
t.k = 3.0                 # OK（const でもデータディスクリプタへの代入は __set__ なので不変のエラーにしない）
t.f = "hot"               # StaticTypeError: field 'f' of class 'T' is declared 'float' but got 'str'
T.f = 2.5                 # StaticTypeError: field 'f' of class 'T' is declared 'F' but got 'float'
                          #（クラスへの代入はメンバーそのものを置き換える）
```

- ⚠ インスタンスのフィールド（`mut f: D`）はディスクリプタとして扱いません（実行時も働かない）。
- ⚠ 組み込みの `property` を置いたメンバーは `Any` です。

---

## 静的な検査が走る時点

```
構文解析（import 先も読む）
    ↓
展開（メタ関数とその装飾子・テンプレートの具体化）
    ↓
型検査 ← 展開した後のプログラム全体を見る。import したモジュールのエラーも、そのモジュールの位置で一緒に出す
    ↓
エラーが 1 件でもあれば、全件を表にして出し、実行せずに終わる（exit 1）。警告は出して実行を続ける
```

- 型検査は展開の**後**に走るので、メタ関数が置いたコードやテンプレートの具体化も検査されます。
- `AR_CHECK_ONLY=1` を立てると、型検査まで行って実行しません。
- VS Code 拡張も同じ型検査を行います（CLI と同じ診断）。

---

## 静的なエラーの種類

エラーの表の `Error Type` は `StaticTypeError` で、種類（下の名前）は環境変数 `AR_DIAG_OUT` の JSON の `kind` に出ます。

### 宣言・代入・不変

| 種類 | エラー |
|---|---|
| `VariableRedeclaration` | 見えるスコープに既にある名前をもう一度宣言した |
| `VarTypeMismatch` | 変数の注釈と右辺の型が合わない |
| `AssignToImmutable` | `let` / `const` の変数への代入 |
| `MutatingMethodOnImmutable` | `let` の値に書き換えるメソッドを呼んだ（`xs.append(..)`） |
| `AssignToImmutableField` | `let` フィールドへの代入（`__init__` の外） |
| `ModifyLetField` | `let` フィールドの中身の書き換え（`p.items.append(..)`・`p.a.x = ..`） |
| `AssignToConst` | `const` なメンバー（クラス・trait の `const`・enum のメンバー・モジュールの `const`）への代入 |
| `ModifyConst` | `const` の中身（要素・フィールド・書き換えるメソッド）の書き換え |
| `FieldTypeMismatch` | フィールドの宣言型と代入する値の型が合わない |
| `CompoundAssignResultMismatch` | 複合代入（`x += v`）の結果が `x` の型に入らない |
| `TupleUnpackMissingQualifier` | 組の分解の宣言に `let` / `mut` が無い |
| `TupleUnpackArityMismatch` | 組の分解の数が合わない |
| `AssignUndefined` | `Undefined` を変数に入れた（条件・注釈・引数にだけ使える） |
| `ImmutablePythonObject` | Python のオブジェクト（CPython のオブジェクト）を `let` / `const` / `mut` でない仮引数で受けた |

### 関数と呼び出し

| 種類 | エラー |
|---|---|
| `MissingParamTypeAnn` / `MissingReturnTypeAnn` | 仮引数・戻り値の型注釈が無い |
| `ParamDefaultTypeMismatch` | 既定値の型が仮引数の型と合わない |
| `ReturnTypeMismatch` | `return` の値が戻り値の型と合わない |
| `CallArgCountMismatch` / `CallArgTypeMismatch` | 引数の個数・型が合わない |
| `UnknownKeywordArg` | 存在しない名前つき引数 |
| `ArgGivenTwice` / `MissingArg` | 同じ仮引数に位置引数と名前つき引数の両方を渡した / 名前つき引数のある呼び出しで、必須の仮引数に渡していない |
| `CallMutParamWithImmutableArg` | `mut` の仮引数に `let` / `const` の変数を渡した |
| `SpreadArgNotIterable` / `DictSpreadNotADict` | `*xs` に反復できない値、`**d`・辞書リテラルの `**` に辞書でない値 |
| `NoMatchingOverload` / `NoOverloadForArgTypes` | オーバーロードのどれにも引数の個数・型が合わない |
| `OverloadNotDistinguishable` | 同じブロックの同名の `fn` / `gen` が実引数で見分けられない（`let` / `mut`・戻り値の型だけが違う組も） |
| `TemplateMissingTypeArgs` | テンプレートを型引数なしで呼んだ。テンプレートの関数・メソッドは、値として読んだときも |
| `MethodTypeArgs` | テンプレートのメソッドの型引数の個数が違う。テンプレートでない関数・クラスに型引数を書いて呼んだ（`f[int](1)`） |
| `InvalidDecorator` | `@` デコレータを掛けた後の型が、元の関数・クラスの型と合わない（[05_functions.md](05_functions.md) の「デコレータ」） |
| `StaticMethodOnInstance` | `static fn` / `class_method fn` をインスタンスから呼んだ・読んだ |
| `TraitMethodThroughName` | `static fn`・本体の無いメソッド・型引数を持つ trait のメソッドを、trait の名前から呼んだ・読んだ |
| `SelfTypeMismatch` | `Self` 型の仮引数に、別のクラス（・`new_type`）の値か、クラスのインスタンスでない値を渡した |
| `NotCallable` | 呼べない値を呼んだ |
| `YieldOutsideGenerator` | `gen` の本体の外で `yield` |

### 演算・比較・添字

| 種類 | エラー |
|---|---|
| `IncompatibleBinOp` | 算術・ビット演算の型の組み合わせが合わない（`1 + "s"`・`__add__` / `__radd__` の無いクラスの値の `a + 1`） |
| `MissingOperatorMethod` | 組み込み関数が使う特殊メソッドの無いクラスの値を渡した（`__abs__` の無いクラスの `abs(a)`・`__lt__` の無いクラスの `sorted([a, a])`） |
| `IncompatibleUnaryOp` | 単項演算子の型が合わない（`-` は数、`~` は `int` だけ） |
| `IncompatibleComparison` | 大小を比べられない型の比較（`str < int`） |
| `CrossTypeEquality` | 決して等しくならない型どうしの `==` / `!=` / `in` |
| `NewTypeOperand` | `new_type` の値に、元の型の演算子をそのまま使った（`(m => float) + 1.0` と書く） |
| `OperationOnAny` / `OperationOnUnion` | `Any` / `Union` の値をそのまま演算・属性の読み出しに使った |
| `SubscriptTypeMismatch` | 添字・スライスの境界・添字への代入の値の型が合わない |
| `NotSubscriptable` | 添字を使えない型への `obj[i]`（`int` / `float` / `bool` / 集合 / 関数・`__getitem__` の無いクラス） |
| `NotSized` | `len()` に大きさを持たない値 |
| `NotIterable` | 反復できない値の `for`・内包表記・`in`・`list(..)`（`__iter__` の無いクラスの値も） |
| `NoSuchMember` | 存在しないメンバー |

### 制御構文・型ガード・キャスト

| 種類 | エラー |
|---|---|
| `ConditionNotBool` | `if` / `while` の条件が `bool` でない |
| `BlockReturnInLoopExpr` | `for` / `while` 式の本体の直下の `block_return` |
| `BlockExprValueMismatch` | `block_return` / `loop_yield` / `yield` の値が宣言の型と合わない |
| `CasePatternNeverMatches` | `match` の `case` が対象と決して等しくならない |
| `IsNotOnNonUnion` | `Union` / `Option` でない値への `is not` |
| `GuardTypeNotTestable` | 実行時に判定できない型の型テスト（`x is list[int]`） |
| `UnknownGuardType` | 型テストの型の名前が存在しない |
| `IntersectionGuardTypeFails` | 交差型の `is C` の `C` が構成型を満たさない |
| `CastCanNeverSucceed` / `MustBeCanNeverSucceed` | 決して成功しない `=>` / `mustbe` |
| `InvalidRaiseType` | `raise` に例外のインスタンスでないもの |
| `ExceptNotError` / `ExceptOnErrorTrait` | `except` に例外クラスでないもの / `except Error`（`except Exception` と書く） |

### クラス・trait・protocol・enum

| 種類 | エラー |
|---|---|
| `FieldDefaultNotAllowed` | `mut` / `let` フィールドに初期値を書いた（初期値を持てるのは `const` / `static mut`） |
| `FieldsNotInitialized` | `__init__` に、フィールドへ代入しないまま終わる経路がある（[07_classes_traits.md](07_classes_traits.md) の「自分で書く `__init__`」） |
| `FieldReadBeforeAssigned` | `__init__` の中で、代入が済んでいないフィールドを `self.f` で読んだ |
| `SelfReferentialField` | フィールドが値として自分のクラスを持つ（`Option[C]` / `list[C]` は書ける） |
| `CopyMethodDeclared` | クラスか trait に `copy` という名前のメソッドを書いた（組み込みの `copy()` がある。写し方を変えるのは `__copy__`） |
| `VirtualMethodInClass` | クラスに本体が `...` のメソッドを書いた（trait だけの機能） |
| `TraitConformanceFailed` | 実装する trait のフィールドの型・メソッドのシグネチャと合わない |
| `ProtocolConformanceFailed` | protocol を満たさない値を protocol の型へ渡した |
| `ProtocolInstantiation` / `ProtocolInheritance` | protocol のインスタンスを作った / クラスが protocol を継承した |
| `ProtocolTypeArgCount` | 総称の protocol の型引数の数が合わない |
| `PrivateAccessError` / `ProtectedAccessError` | `private` / `protected` のメンバーに外からアクセスした |
| `DirectFreezeCall` | `__freeze__` を直接呼んだ（`freeze` 文から呼ばれる） |
| `BareClassMember` | メソッドの中でクラスのメンバーを裸の名前で読んだ（`self.x` / `C.K` と書く） |
| `ResultSameTypes` | `Result[T, E]` の `T` と `E` が同じ型 |
| `IntersectionMemberConflict` | 交差型の構成型どうしでメンバーの型・シグネチャがぶつかる |
| `EnumVariantNotInt` | `enum` のメンバーの値が `int` でない |
| `WriteToSharedLet` | `let` の値と同じものでありうる結果を、変数に受けずに書き換えた（`ident(ns).append(9)`。`mut x = ident(ns)` と受けてから書き換える） |
| `EnumHidesType` | 関数・ブロックの中の `enum` が、外側の型と同じ名前 |
| `EnumCalled` | `enum` を呼んだ（`Color(1)`。メンバーは `Color.Red` と書く） |
| `CaseTypePattern` | 値の対象に `case 型:` と書いた（型のテストは `is 型:`・[04_control_flow.md](04_control_flow.md)） |
| `ObjectCallInArrow` | Arrow のソースで `object()` を呼んだ |

### 名前・注釈・モジュール

| 種類 | エラー |
|---|---|
| `UndefinedName` | 見えない名前・どこにも無い名前を読んだ |
| `BareContainerAnnotation` | 注釈に素の容器型（`list` / `dict` …） |
| `UnknownTypeName` | 注釈の型の名前が存在しない |
| `TypeTakesNoTypeArgs` | 型引数を取らない型に `[...]`（`str[int]`・`Optional[int]`） |
| `ModuleHasNoMember` / `CannotImportName` | モジュールに無い名前を読んだ / `from .. import` した |
| `UnimportedModuleType` | import していないモジュールの型の名前 |

### 値テンプレート・前提条件・タグ（[15_dependent_types.md](15_dependent_types.md)）

| 種類 | エラー |
|---|---|
| `ConditionFalse` / `ConditionUnproven` | 長さ・値テンプレート・前提条件が合わない / 合うことを示せない |
| `SizedListResize` | 長さを `<\|N\|>` で書いたリストの長さを変えうる操作 |
| `ValueArgUndetermined` | 値テンプレートが、引数から決まらない |
| `UnsupportedCondition` | 前提条件・値テンプレートに書けない式 |
| `MisplacedValueArgs` / `MisplacedTag` | `<\|..\|>` / タグを、照らせない場所に書いた |
| `ConditionLost` | 条件を持つ関数を、条件が照らされない形で使った（関数の値・`@装飾子`・オーバーロード …） |

### 外部言語・メタ関数

| 種類 | エラー |
|---|---|
| `FfiUnsupported` | 今の Arrow から正しく呼べない C / C++ の関数を使った |
| `PtrElemNotCType` / `PtrMethodUnavailable` | `Ptr[T]` の `T` が C の型でない / `Ptr` でできない操作 |
| `ArrowCollectionInPython` | `py_list` などの要素に Arrow の list などを書いた |
| `ArrowCollectionToPython` | Arrow の list / dict / set をキャストせずに Python へ渡した |
| `CodeEscapesMetafunction` | `Code` の値をメタ関数の外へ持ち出した |
| `UnexpandedMemberDecorator` | クラス本体のメンバーに `@装飾子` が展開されずに残った |

### 警告

警告はプログラムを止めません（`Warning: ...` を出して実行を続ける）。

| 種類 | 内容 |
|---|---|
| `MustBeElemTypeUnchecked` | `mustbe list[T]` などの要素の型は実行時に確かめない |
| `MustBeFunctionSignatureUnchecked` | `mustbe function[..]->R` のシグネチャは実行時に確かめない |
| `IntersectionMemberDuplicate` | 交差型の構成型どうしに、まったく同じメンバーがある |
| `ProtocolReturnType` | 戻り値の型に protocol を使った（推奨しない） |

種類ごとに、それを出す `gate/` のテストがあります（`scripts/gate_kinds.ps1` が確かめる）。一覧の正本の置き場所は
[impl_info/runtime.md](../impl_info/runtime.md)。

---

## 型推論

注釈の無い変数は、右辺の式から型を推論します。

```ar
let x = 42           # int
let items = [1, 2]   # list[int]
let d = {"a": 1}     # dict[str, int]
let y = x * 1.5      # float
```

- 推論できない値（`Any` から来たものなど）は、検査を保守的に行います（エラーにしない側に倒す）。
- メタ関数の `reflect(x).type` も、この推論の結果を使います（[14_metafunctions.md](14_metafunctions.md)）。

### 前方参照

関数（`fn` / `gen`）とメソッドの**本体の中**からは、後ろで定義する最上位の名前（関数・クラス・変数）を読めます。
最上位のコードからは読めません（関数は巻き上げられない）。

```ar
fn foo() -> int:
    return bar()        # OK: bar は後ろで定義するが、foo の本体の中なので読める

fn bar() -> int:
    return 42

print(baz())            # 静的なエラー: name 'baz' is not defined（最上位のコード）
fn baz() -> int:
    return 1
```
