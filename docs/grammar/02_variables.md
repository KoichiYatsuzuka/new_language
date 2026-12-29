# 変数宣言とスコープ

変数の宣言（`let` / `mut` / `const` / `static mut`）、値をいつ写すか、`freeze`、名前の見える範囲（スコープ）、
クロージャの捕まえ方、`copy()` をまとめます。

---

## 変数宣言の種類

| 宣言 | 再代入 | 中身の書き換え | 右辺の値 |
|---|---|---|---|
| `let x = ..` | できない | できない | 必要なら写して不変にする（下の表） |
| `mut x = ..` | できる | できる | 深く写す（別の値になる） |
| `const X = ..` | できない | できない | `let` と同じ。値ごと不変の定数 |
| `static mut x = ..`（関数の中） | できる | できる | `mut` と同じ（深く写す）。関数のすべての呼び出しで共有する 1 つの変数 |

- 注釈は省けます（`let x: int = 1` と書けば右辺と照らす・[09_type_system.md](09_type_system.md)）。
- 再代入・書き換えのエラーは静的なエラーです（`AssignToImmutable` / `MutatingMethodOnImmutable` など）。

### `let` — 不変の変数

```ar
let x = 42
let names = ["a", "b"]
# x = 1                 # 静的エラー: cannot assign to immutable variable 'x'
# names.append("c")     # 静的エラー: cannot call 'append' on 'names' — it is immutable
```

**束縛する値**（`freeze` と同じ 1 つの規則）:

| 右辺 | 束縛する値 |
|---|---|
| `let` / `const` の変数 | そのまま共有する（すでに不変なので写さない） |
| `mut` の変数・式（`xs[0]` / `f()` / コレクションのリテラル …） | **深く写して不変にしたもの** |
| 数・文字列などの値 | そのまま |

- 写してから不変にするので、元の `mut` の変数や、同じオブジェクトを持つ相手は可変のままです。
- 不変にしたインスタンスは、フィールドへの代入も `mut self` のメソッドの呼び出しもできません（束縛メソッドを経由しても同じ）。
  `__freeze__` を持つクラスなら、不変にするときに 1 回呼ばれます。list / set / dict / tuple の中のインスタンスも不変にします。
- `for v in xs` の中の `let b = v` も写します（ループの変数は、変わりうる容器の要素を指すため）。

### `mut` — 可変の変数

```ar
mut count = 0
mut items: list[str] = []
count = count + 1

mut a = [1]
mut b = a          # 深く写す: b は a と別のリスト
b.append(2)        # a は [1] のまま
b = a              # 再代入も写す（Python と違い、b と a は同じリストにならない）
b.append(3)        # a は [1] のまま
```

### `const` — 定数

```ar
const MAX = 100
const LIMITS = [1, 2, 3]
```

- `const` は**値ごと不変**です。代入も、要素・フィールドの書き換えもできません（`AssignToConst` / `ModifyConst`）。
  写した値（`mut xs = LIMITS`）は書き換えられます。
- クラス・trait・enum のメンバー、import したモジュールの `const` も同じ規則です（[07_classes_traits.md](07_classes_traits.md)）。
- メタ関数は、展開の時点で値が決まっている `const` を読めます（[14_metafunctions.md](14_metafunctions.md)）。

### `static mut` — 呼び出しをまたぐ変数

```ar
fn counter() -> int:
    static mut n = 0       # 最初の呼び出しのときだけ 0 で初期化する
    n += 1
    return n

counter()
print(counter())           # 2
```

関数の中に書くと、その関数のすべての呼び出しで共有する 1 つの変数になります（Python の関数属性やクラス変数の代わり）。
テンプレートの関数・メソッドの `static mut` は、**具体化ごとに別の変数**です（C++ と同じ・open_bugs.md の #75）。

```ar
fn remember[T](let x: T) -> int:
    static mut seen: list[T] = []
    seen.append(x)
    return len(seen)

remember[int](1)
print(remember[int](2), remember[str]("a"))   # 2 1
```

テンプレートのクラスのメソッドはクラスの具体化ごと、型引数を持つ trait の既定の実装は trait の型引数ごとに 1 つです。

クラス本体の `static mut` は全インスタンスで共有するクラスの変数です（[07_classes_traits.md](07_classes_traits.md)）。
モジュールの最上位（最上位の `if` などのブロックの中も）に書くと静的なエラー `StaticOutsideFunction` です。最上位の変数は
もともと 1 つしかないので、`mut` と書きます。
関数・`gen`・メソッドの中では**本体の直下**に書きます。`if` / `for` / `while` / `match` / `try` / `block:` の中（制御構文の
式の中も）に書くと静的なエラー `StaticInNestedBlock` です（入れ子の関数の本体の直下には書けます）。
⚠ 関数の中の入れ子のブロック（`if` の本体など）に書くと、今は実行時の `VmForceError` です（[open_bugs.md](../../implementation_plans/open_bugs.md) の #59）。
関数の本体の直下に書きます。
最上位では `mut` と書きます。

---

## 組の分解の宣言

```ar
let x, mut y = (10, 20)
let first, _ = (1, 2, 3)       # _ は残りの要素を捨てる（最後にだけ書ける）
```

- 各変数に `let` か `mut` が要ります（無ければ `TupleUnpackMissingQualifier`）。
- 数が合わなければ静的なエラー `TupleUnpackArityMismatch`（型で分かるとき）か、実行時の `ValueError`。

---

## `freeze` 文

```ar
mut data = [1, 2, 3]
data.append(4)
freeze data          # 以後 data は let の変数
# data.append(5)     # 静的エラー: cannot call 'append' on 'data' — it is immutable
```

`freeze x` は **`let x = x` と同じ結果**になります。値を深く写して不変にし、`x` をその写しへ束縛し直して、以後 `x` を `let` の
変数として扱います（書き込みはすべて静的なエラー。ブロックを抜けても `mut` には戻りません）。

- 関数の中の変数・仮引数にも使えます。仮引数を `freeze` しても、**呼び出し側が渡したオブジェクトは可変のまま**です（コピーを不変にするため）。
- `__freeze__` を持つインスタンスは、凍結するコピーに対して 1 回呼ばれます（コレクションの中のインスタンスも）。
  `__freeze__` を直接呼ぶことはできません（`DirectFreezeCall`）。
- エラー: 不変の変数（`cannot freeze immutable variable 'x'`）・クロージャが捕まえた変数
  （`cannot freeze 'x' because it is captured by a closure`・実行時）・`static` の変数。

---

## 変数の再宣言の禁止

`let` / `mut` / `const` / 組の分解で宣言する名前が、その時点から見える**どのスコープ**にもすでにあればエラーです
（静的なエラー `VariableRedeclaration`）。Python と違い、内側のブロックや関数で外側の名前を覆うこともできません。

```ar
let a = 5
let a = 6          # エラー: variable 'a' is already declared

let x = 1
if True:
    let x = 2      # エラー: 外側の x と衝突

fn f() -> None:
    let x = 2      # エラー: 最上位の x と衝突
```

- 外側の名前を**読む**ことはできます。禁止されるのは同じ名前の新しい宣言だけです。
- **`_`（捨てる変数）** は何度でも宣言できます（`let _ = f.read_letter()`）。
- **組み込みの型名**（`int` / `str` / `Path` / `Size` / `Index` / `Signal` / `EventLoop` / `AsyncManager` / 例外クラス /
  `FileOpenMode` などの列挙・組み込みの protocol …）は大域の名前なので、同じ名前の変数は宣言できません（関数の中や `for` の変数でも）。
  組み込みの**関数**（`print` / `repr` …）は大域を占めないので、同じ名前の変数で隠せます。ただし `id` など、型検査が大域の名前として
  扱う関数もあります（`let id = ..` は誤り）。
- クラスのメンバーは変数ではないので、メンバーと同じ名前の変数は宣言できます（06 の「メンバーは裸の名前では読めない」）。

---

## スコープ

### ブロックスコープ

制御構文（`if` / `for` / `while` / `match` / `block:` / `try`）の中で束縛した名前（ループ変数・`except .. as e` を含む）は、
そのブロックを抜けると消えます（Python と違う）。関数の中でも最上位でも同じです。

```ar
if condition:
    let temp = "inside"

# print(temp)      # 静的エラー: name 'temp' is not defined
```

### 見えない名前は静的エラー

型検査は、その場所から**見えない名前**の読み書きを静的エラー `name '..' is not defined`（`UndefinedName`）にします。
見えるのは次の名前です。

1. スコープにある名前（宣言した後の、同じブロック・外側のブロック・外側の関数・最上位の名前）
2. 組み込みの名前（`print` / `range` / `Ok` …）・クラス / trait / protocol / テンプレートの名前・型変数
3. **後で実行される本体（`fn` / `gen` / メソッドの本体）の中から読む、そのモジュールの最上位の名前**。後で束縛するもの
   でもよい（前方参照。呼ぶ時点で束縛されていればよい）

```ar
fn total() -> int:
    return LIMIT + helper()   # OK: どちらも後で束縛する最上位の名前（前方参照）

fn helper() -> int:
    return 2

let LIMIT = 40
print(total())                # 42
```

エラーになる形:

| 形 | 理由 |
|---|---|
| 別の関数のローカル・引数を読む | その関数の中でしか見えない |
| ブロック（`if` / `for` / `while` / `match` / `block:` / `try`）の中の束縛を外で読む・`for` の変数・`except .. as e` の `e` をその後で読む | ブロックスコープ |
| 最上位で、後で束縛する名前を先に読む（`print(X)` の後の `let X`・`f()` の後の `fn f`） | 最上位は順に実行される。**関数も巻き上げない** |
| 最上位の `if` などの中の束縛を関数から読む | 最上位の束縛ではない（ブロックの中） |
| 入れ子の関数から、外側の関数で**後に**束縛する名前を読む | 入れ子の関数は定義した時点の値を写すので、その時点に無い名前は写せない。⚠ 間に文を挟まずに続けて書いた `fn` / `gen` どうし（組）は例外で、互いを呼べる（[05_functions.md](05_functions.md) の「入れ子の関数の再帰」） |
| 別の関数の入れ子の関数を呼ぶ | 入れ子の関数はそれを定義した関数の中でしか見えない |
| クラスのメンバー（フィールド・`const`・`static mut`・メソッド）を裸の名前で読む | メンバーは `self.x` / `C.K` で読む（[07_classes_traits.md](07_classes_traits.md)） |
| 宣言していない名前へ代入する（`x = 1` / `x += 1`） | 代入は宣言ではない（`let` / `mut` で宣言する） |

⚠ 呼ぶ順番のエラーは捕まえません（`g()` が後で束縛する `H` を読み、`g()` を `let H` より前に呼ぶ）。実行時の `NameError` で止まります。
⚠ import したモジュールの本体のエラーは、import した側の検査にも出ます（位置はモジュールのファイル・[10_imports.md](10_imports.md) の「import 先の静的なエラー」）。
モジュールの本体からは import した側の名前は見えません（モジュールの大域は別）。

### 関数から最上位の変数を書き換える

最上位の `mut` の変数は、関数の中から代入・書き換えできます（Python の `global` は要りません。Arrow に `global` 文はありません）。

```ar
mut total = 0

fn add(n: int) -> None:
    total += n

add(5)
print(total)       # 5
```

---

## クロージャと捕まえ方

入れ子の `fn` / `gen` は、外側の名前を捕まえます。

```ar
fn make_adder(n: int) -> function[let int]->int:
    fn adder(x: int) -> int:
        return x + n          # n を捕まえる
    return adder

let add3 = make_adder(3)
print(add3(4))                # 7
```

| 外側の名前 | 捕まえ方 |
|---|---|
| `let` / `const` / 仮引数（`let`） | 定義した時点の値を写して持つ |
| `mut` の変数・`mut` の仮引数 | 外側と**同じ変数を共有**する（どちらの書き換えも互いに見える） |
| 関数の中の `static mut` | その宣言の 1 つの変数を共有する（テンプレートは具体化ごとに 1 つ） |
| `for` のループ変数 | 定義した時点の値を写して持つ（反復ごとに別の値） |
| `for mut` のループ変数 | **その反復の変数**を共有する（ループ変数は反復ごとに新しい変数。次の反復は別の変数） |
| ループ（`for` / `while`）の本体で宣言した変数 | 宣言の種類に従う（`let` は写す・`mut` は共有する）。宣言を実行するたびに新しい変数なので、反復ごとに別の変数（取っておいてループの後で呼ぶと、反復ごとの値） |

```ar
fn make_counter() -> function[]->int:
    mut n = 0
    fn inc() -> int:
        n += 1                # 外側の n を書き換える
        return n
    return inc

let c = make_counter()
c()
print(c())                    # 2
```

- `nonlocal` は要りません（Arrow に `nonlocal` 文はありません）。外側の変数を `mut` で宣言すれば、入れ子の関数から書き換えられます。
- 捕まえられている `mut` の変数は `freeze` できません。
- ループの中で定義した関数を取っておいてループの後で呼ぶと、反復ごとの値が返ります（CPython は 1 つの変数を捕まえるので、全部最後の値に
  なります）。`for mut` の変数を捕まえた関数と本体は、その反復の中では書き換えが互いに見えます。
- 非同期タスク（`mng <- async`）に渡すときの規則も同じ形です（`let` は写し、`mut` は共有・[11_special_features.md](11_special_features.md)）。

---

## `copy()` メソッド

すべてのインスタンスは組み込みの `copy()` メソッドを持ち、**ディープコピー**を返します。コピーは不変ではありません
（`let` の値から写しても、コピーは書き換えられます）。

```ar
class Point:
    mut x: int
    mut y: int

let p1 = Point(10, 20)
mut p2 = p1.copy()
p2.x = 99
print(p1.x, p2.x)     # 10 99
```

### `__copy__` で写し方を決める

クラスに `fn __copy__(self) -> C` を定義すると、`copy()` は既定のディープコピーの代わりにそれを呼びます。

```ar
class Named:
    mut name: str
    mut tag: int

    fn __copy__(self) -> Named:
        mut c = Named(self.name + "_copy", self.tag + 1)
        return c

mut n1 = Named("hello", 0)
mut n2 = n1.copy()       # __copy__ が呼ばれる
print(n2.name)           # hello_copy
```

- `__copy__` が呼ばれるのは、`copy()` と、`mut` の値を `let` の仮引数へ渡すとき（下の節）です。`let` / `mut` の束縛
  （`let n3 = n1` / `mut n4 = n1`）と `freeze` は `__copy__` を呼ばず、既定のディープコピーを使います。
- **`copy` という名前のメソッドは、クラスと trait に書けません**（静的なエラー `CopyMethodDeclared`・open_bugs.md の #15・
  `examples/basics/copy_method_error.ar`）。`x.copy()` はどのインスタンスでも組み込みの `copy()` なので、書いても呼ばれないためです。
  `static fn` / `class_method fn` / `gen` も同じです。フィールド・クラスの外の関数・protocol のメソッドの名前には使えます
  （関数を持つフィールド `copy` があれば、`x.copy()` はその関数を呼びます）。
- `__copy__` の中で新しいインスタンスを作るときは `mut` で受けてください（`let` で受けると不変のインスタンスになります）。
- `let self` のメソッド（レシーバが不変）を `mut` のレシーバで呼ぶときのコピーも既定のディープコピーで、`__copy__` は呼びません
  （`__copy__` の中から `self` のメソッドを呼んでも無限に再帰しないため）。

---

## 値の渡し方のまとめ

| 書き方 | 起きること |
|---|---|
| `let x = <let の値>` | 写さない（共有） |
| `let x = <mut の値・式>` | 深く写して不変にする |
| `mut x = <値>` | 深く写す。コピーは書ける（`let` / 凍らせた値から写しても不変のフラグを外す・`copy()` と同じ・open_bugs.md #51） |
| 再代入 `x = <値>`・`x <op>= <値>`（`mut` の変数） | `mut x = <値>` と同じく写す（open_bugs.md #75）。`xs += ys`・`xs = xs + ys`・`xs *= 2` の結果も同じ。代入先だけが持っていた古い値の中の値（`cur = cur.next`）と、古い値を中に持つ新しい値（`head = Node(i, head)`）は写さない（共有していないので違いは見えない） |
| `let` の仮引数へ `let` の値 | 写さない（共有） |
| `let` の仮引数へ `mut` の値 | `copy()` と同じ規則で写す（`__copy__` があれば呼ぶ） |
| `mut` の仮引数へ `mut` の値 | 写さない（共有。関数の中の書き換えが呼び出し元に届く） |
| `mut` の仮引数へ `let` の値 | 静的なエラー `CallMutParamWithImmutableArg`。ただしクラスの生成（`__init__`）は写してから渡す（`__copy__` があれば呼ぶ・open_bugs.md #70） |
| 関数・メソッドの結果 | 写さない。`mut` の大域の変数や `static mut` を返す関数は、呼ぶたびに同じものを返す（open_bugs.md #179・[05_functions.md](05_functions.md) の「同じものを返す関数」）。`let` の値と同じものでありうる結果を、変数に受けずに書き換えると静的なエラー `WriteToSharedLet`（open_bugs.md #104）。イテレータと関数の値は、変数に受けても同じ（#182） |
| 格納（フィールド・`append`・`xs[i] = v`・切り出しへの代入 `xs[a:b] = ys`・dict・set） | 写す。コピーは書ける（`let` / 凍らせた値を入れても不変のフラグを外す・`mut x = ..` と同じ・open_bugs.md #73 / #75） |
| クロージャが `let` の変数を取り込む | 写す。コピーも書けない（取り込んだ名前は `let` のまま） |
| 数・文字列・`bool` / `None` | 値なので、写すかどうかで違いは出ない |

- `let` の仮引数は関数の中で書き換えられない（静的なエラー）ので、写すかどうかの違いが見えるのは `__copy__` の副作用だけです。
- Python のオブジェクト（`import[py]` の CPython のオブジェクト）は写さずに共有し、`mut` で受けます（[10_imports.md](10_imports.md)）。
- 関数の引数の詳しい規則は [05_functions.md](05_functions.md) の「仮引数」。
