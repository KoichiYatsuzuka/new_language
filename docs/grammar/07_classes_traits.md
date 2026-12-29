# クラス・trait・new_type・enum

属性の解決・束縛メソッド・ディスクリプタの仕組みは [impl_info/runtime.md](../impl_info/runtime.md) の「属性」。

---

## クラス定義

```ar
class Point:
    mut x: float
    mut y: float

    fn distance(self) -> float:
        return sqrt(self.x ** 2 + self.y ** 2)
```

- **クラスは継承できません。** 継承できるのは trait だけです（`class Foo(TraitA, TraitB):`・下の「trait」）。
- `class` はモジュールの最上位にだけ書けます（関数やブロックの中は `ParseError`）。
- メンバー（フィールド・メソッド）はクラスの本体の宣言で決まり、後から足せません。存在しないメンバーは静的なエラー `NoSuchMember` です。
- `__eq__` を持たないクラスどうしの `==` は、フィールドの中身で比べます（下の「演算子メソッドの手順」）。
- メソッドの本体は次の行から書きます（`fn f(self) -> int: return 1` のような 1 行の本体は `ParseError`）。

### docstring

関数と同じく、`class` / `trait` / `protocol` / `enum` の本体の**先頭**に文字列リテラルだけの行を書くと docstring になります。
VS Code の拡張は、名前にマウスを重ねたときと補完の候補の説明にこの文字列を出します（2 行目以降に共通する字下げは除きます）。

```ar
class Square:
    """A square.

    Only the side is stored."""
    let side: float

enum Color:
    "Primary colours."
    Red
    Blue
```

- 2 つ目以降の文字列の文は docstring ではなく、`ParseError`（`unexpected statement in class body`）です。
- ⚠ 型の `__doc__` は読めません（`Square.__doc__` は実行時の `AttributeError`）。関数の `__doc__` は読めます（05_functions.md）。

---

## フィールド宣言

```ar
class Config:
    mut timeout: int                  # 可変のインスタンスのフィールド
    let name: str                     # 不変のインスタンスのフィールド
    const DEFAULT_PORT: int = 8080    # クラスの定数（全インスタンスで共有）
    static mut call_count: int = 0    # クラスの可変の変数（全インスタンスで共有）

let c = Config(30, "main")            # mut / let のフィールドが自動の __init__ の引数になる
Config.call_count += 1
```

**どのフィールドも型注釈が必須**です（無ければ `ParseError`）。

| キーワード | 意味 |
|---|---|
| `mut` | 可変のインスタンスのフィールド。`__init__` の後も代入できる |
| `let` | 不変のインスタンスのフィールド。`__init__` の中でだけ代入できる。**中身も書き換えられない**（下の「`let` フィールドの中身」） |
| `const` | クラスの定数。全インスタンスで共有。代入できない（静的エラー `AssignToConst`） |
| `static mut` | クラスの可変の変数。全インスタンスで共有。クラスからもインスタンスからも読み書きできる |

**`let` フィールドの中身**も不変（embedded_let_plan.md D-1・2026-12-03）: 根の変数が `mut` でも、`let` フィールドの先の
代入（`p.a.x = ..`・`p.items[0] = ..`・複合代入）と書き換えるメソッド（`p.items.append(..)`・`mut self` のメソッド
`p.a.bump()`）は静的エラー `cannot modify the contents of immutable field 'a' of class 'P'`（`ModifyLetField`）、`mut` の
仮引数に渡すのは `CallMutParamWithImmutableArg`。メソッドの中（`self.a.x = ..`）と、`__init__` の中で最初に代入した後も同じ。
読む・コピーを作る（`mut w = p.a`）・`let` の仮引数に渡すのは通る（`gate/lang/classes/let_field_contents.ar`）。
実装する trait が宣言した `let` フィールドも同じ（`q.name = ..`・修飾した `q::Named.name = ..`・trait 型の値を通した `t.name = ..`・
`gate/lang/classes/trait_let_field_error.ar`）。
⚠ 実行時はまだ見ない（`Any` を通した書き換えは通る・embedded_let_plan.md 3-2）。

**`const` は値ごと不変**（クラス・trait・enum のメンバー・モジュールの `const` のどれでも同じ）。
書き換えられるかは**型ではなく属性**（`const` / `let` / `mut`）で決まる
（import したモジュールのグローバル変数は `10_imports.md` の「グローバル変数の型と属性」）:

- **代入**: クラス名経由（`Counter.LIMIT = 5`）・インスタンス経由（`c.LIMIT = 5`）・
  `__init__` の中の `self.LIMIT = 5`・複合代入・trait の `const`・モジュールの `const`（`m.K = 5`）の
  どれでも静的エラー `cannot assign to const 'Counter.LIMIT'`（`AssignToConst`）。enum のメンバーも
  暗黙に `const` で、同じ規則で弾かれる（`Color.Red = ..`）
- **中身の書き換え**: `const` の要素・フィールド・書き換えるメソッド（`Counter.NAMES[0] = ..` /
  `c.NAMES.append(..)` / `c.ORIGIN.x = ..` / メソッドの中の `self.NAMES.append(..)` / `m.NAMES[0] = ..`）も
  静的エラー `cannot modify the contents of const 'Counter.NAMES'`（`ModifyConst`）。経路のどこに
  `const` があっても同じで、根の変数が `mut` でも書き換えられない。`mut` の仮引数にも渡せない
- 読む・コピーを作る（`mut copy = Counter.NAMES` の後の `copy.append(..)`）・`let` の仮引数に渡すのは通る
- `static mut` はどの経路でも代入でき、中身も書き換えられる（`Counter.items.append(..)`）

**初期値の規則**:
- `const` のフィールド → 初期値が必須。`static mut` → 初期値を書ける
- `mut` / `let` のフィールド → 初期値は書けない（静的エラー `FieldDefaultNotAllowed`）。`__init__` で必ず入れます
  （[自分で書く `__init__`](#自分で書く-__init__-全部のフィールドに代入する)）
- フィールドの型に自分のクラスをそのまま書くことはできません（`SelfReferentialField`）。`Option[Node]` / `list[Node]` は書けます

**メンバーは裸の名前では読めない**（`implementation_plans/name_scope_plan.md` の 1-3）。フィールド・`const`・`static mut`・
メソッドは変数ではないので、メソッドの中でもクラスの本体でも `self.x`（インスタンスのメンバー）か `C.K`（`const` /
`static mut`）と書く。裸の名前で読む・書くと静的エラー
`name 'font' is not defined ('font' is a member of 'C'; write `self.font`)`（`BareClassMember`。実行時なら `NameError`）。
クラスの本体の `const B = A + 1` も同じ（`C.A` と書く）。

- 同じ理由で、メンバーと**同じ名前のローカル・引数・最上位の変数はメンバーとぶつからない**
  （メソッドの中の `let font = ..` は通る。裸の `font` はそのローカル・引数・最上位の変数を指す）。
  ⚠ 以前は型検査がメンバーをクラスのスコープの変数として扱っていたので、メソッドの中の裸の `font` が
  フィールドの型の変数として通り、`let font = ..` は再宣言のエラーになっていた（参照実装の `impl_python` は今も後者）。

```ar
class EditorConfig:
    let font: str
    const DEFAULT: int = 12

    fn __init__(mut self, font: str) -> None:   # 引数とフィールドが同じ名前でもよい
        self.font = font

    fn show(self) -> None:
        let font = "(" + self.font + ")"        # OK: フィールドと同じ名前のローカル
        print(font, EditorConfig.DEFAULT)
        # print(DEFAULT)                        # 静的エラー: write `EditorConfig.DEFAULT`
```

---

## 自動生成 `__init__`

すべてのフィールドを引数に受け取る `__init__` が自動生成されます（デフォルトコンストラクタ）。同じシグネチャの
`__init__` を書いた場合だけは生成しません（下の規則 4）。

```ar
class Vec3:
    mut x: float
    mut y: float
    mut z: float
    # 自動生成: fn __init__(mut self, mut x: float, mut y: float, mut z: float) -> None:
    #               self.x = x; self.y = y; self.z = z

let v = Vec3(1.0, 2.0, 3.0)
```

**自動 `__init__` の生成ルール**:
1. `mut`/`let` フィールドを宣言順に引数として追加。引数の `let` / `mut` はフィールドに合わせる（`mut` のフィールドは `mut` の引数）
2. フィールドと同名の引数を `self.field = arg` で初期化
3. trait から継承したフィールドも含まれる
4. **シグネチャが一致する `__init__` を書いたら生成しない**: 書いた `__init__` が、フィールドを宣言順に（trait のフィールドが先）
   受け取る呼び出しと**見分けられない**とき。見分けられないのは、引数の数が同じで、どの位置の型も同じか、オーバーロードの選び方で
   区別できない組（容器の外側の種類が同じ `list[PeakSet]` と `list[list[float]]`・注釈の無い仮引数・`Any`・`Union` のどれかがそうなる型）。
   比べるのは型だけで、仮引数の名前と `let` / `mut` は問わない。型は綴りではなく型で比べる（`Union[int, str]` と `Union[str, int]`、
   `Option[int]` と `Union[int, None]` は同じ）。後ろに既定値つきの仮引数を足した `__init__` も一致とみなす（同じ実引数で呼べるため）。
   生成しても、同じ実引数では先に書いた `__init__` が選ばれて呼ばれないため。見分けられる `__init__` だけなら、自動生成のものも
   オーバーロードとして並ぶ（`gate/lang/classes/init_signature_match.ar`）。⚠ 違うクラス・trait どうしは構文だけでは決められない
   ので生成し、重なるなら型検査の `OverloadNotDistinguishable` が知らせる

**`mut` のフィールドの引数**（open_bugs.md #70・2026-12-14 の決定）:
- Python のオブジェクト（`import[py]`）は `mut` でしか持てないので、`mut` のフィールドに持てる（`mut c: pm.Counter`）。
  `let` のフィールドは 静的なエラー（「field 'c' holds a Python object, so it must be declared mut」）。
- `mut` の引数へ `let` の値（`let` / `const` の名前）を渡すと、**写してから渡す**（`__copy__` を呼び、コピーは書ける）。元の
  `let` の値は変わらない。手で書いた `__init__` の `mut` の引数も同じ。
- `mut` の値は格納（`self.f = f`）で写す（`__copy__` は呼ばない）。作りたての値（式）は写さずに入る。
- `mut` の引数は呼ぶ側の値を共有するので、型を広げて受けない: `mut dogs: list[HasN]` へ `[Dog(5)]`（`list[Dog]`）、
  `mut length: float` へ new_type の `Meter` の値は静的なエラー（`CallArgTypeMismatch`）。宣言した型の値を渡すか、`let` の
  フィールドにする（`let` の引数は今までどおり広げて受ける）。

---

## 自分で書く `__init__`: 全部のフィールドに代入する

`__init__` は、**どの経路で終わっても、`let` / `mut` のフィールド全部に代入していなければなりません**（trait から継承した
フィールドと、例外クラスの `Error` の `message` も）。代入しないまま終わる経路があると静的なエラー `FieldsNotInitialized` です
（open_bugs.md の #21・2026-12-23 の決定）。フィールドは宣言した型の値を必ず持つので、読んだときに無いことはありません。

```ar
class Reader:
    let path: str
    mut size: int
    mut last: Option[str]              # 後から入れる値は Option で宣言し、None で始める

    fn __init__(mut self, let path: str, let small: bool) -> None:
        self.path = path
        self.last = None
        if small:
            self.size = 10
        else:
            self.size = 1000           # この else が無いと FieldsNotInitialized: 'size'
```

代入と数えるのは、`__init__` の本体に書いた `self.f = ..` と `self::Trait.f = ..` です。

- **呼んだメソッド・関数の中の代入は数えません**（`self.reset()` だけの `__init__` はエラー）。`__init__` を読むだけで決まるようにするためです。
  メソッドの結果を使うなら `self.size = self.initial_size()` のように代入を書きます。
- `if` は全部の分岐（`else` を含む）、`match` は全部のアームで代入していれば数えます。網羅していない `match` は、どのアームにも
  入らない経路も見ます。
- `for` / `while` の本体は 1 回も回らないことがあるので数えません。`while True:` は、抜ける `break` までの代入を数えます。
- `try` の本体の代入は、`except` へ移った経路では数えません（両方で代入するか、`finally` で代入する）。
- `raise` で終わる経路はオブジェクトを作らないので見ません。
- 複合代入（`self.n += 1`）は、先に読むので代入と数えません。

**代入する前のフィールドは読めません。** `__init__` に書いた `self.f` は、そこまでの全部の経路で代入が済んでいなければ静的なエラー
`FieldReadBeforeAssigned` です（open_bugs.md の #67・利用者の決定 2026-12-26）。済んでいるかの数え方は上と同じです。

```ar
class Rect:
    let width: int
    let area: int

    fn __init__(mut self, let w: int) -> None:
        self.area = self.width * 2     # FieldReadBeforeAssigned: 'width'
        self.width = w
```

⚠ 見るのは `__init__` に直接書いた読み出しだけです。途中の `self` を関数へ渡す・コンテナに入れる形や、代入の前に呼んだメソッドの中の
読み出しは静的に止まりません。無いフィールドを読むと実行時の `AttributeError` です。

---

## アクセス制御

クラス・trait の本体を `public:` / `private:` / `protected:` の**区切り**で分けます。区切りはメンバーと同じ字下げの行に書き、
次の区切りまで続きます。区切りが無ければ `public` です。

```ar
class BankAccount:
    let owner: str
    fn deposit(mut self, amount: float) -> None:
        self.balance += amount

    private:
    mut balance: float
    fn _validate(self) -> bool:
        return self.balance >= 0.0

mut a = BankAccount("ada", 1.0)
a.deposit(2.0)
# a.balance           # 静的エラー: 'balance' is private and cannot be accessed outside
```

| 区切り | 読み書き・呼び出しができる場所 | 書ける場所 |
|---|---|---|
| `public`（既定） | どこからでも | クラス・trait |
| `private` | そのクラスのメソッドの中だけ（trait に書いたものは、その trait を実装したクラスのメソッドの中） | クラス・trait |
| `protected` | その trait を実装したクラスのメソッドの中 | **trait だけ**（クラスに書くと `ParseError`） |

- ⚠ 区切りの後のメンバーはすべてその区切りに入ります（メソッドも）。`private:` の後に公開したいメソッドを書くときは、もう一度 `public:` を書きます。
- **検査**: 書いたアクセス（`obj.x`・`obj.m()`）は型検査が確かめます（違反は静的なエラー `PrivateAccessError` / `ProtectedAccessError`）。
  名前を文字列で渡す `getattr` / `hasattr` / `setattr` は、どこから呼んでも public のメンバーだけを見ます（クラスの中からでも
  private / protected は `AttributeError`。呼び出しの文脈を実行時に持たないため・object_memory_plan.md D-26）。

---

## trait 定義

trait は、インスタンスを作れない抽象型です。クラスは trait だけを継承できます（複数可）。

```ar
trait Comparable:
    fn compare(self, other: Self) -> int:
        ...                                   # 本体が `...` のメソッドは実装の義務（仮想メソッド）

    fn less_than(self, other: Self) -> bool:  # 既定の実装
        return self.compare(other) < 0

trait Named:
    mut name: str                             # trait はフィールドも持てる
```

- 本体が `...` のメソッドは、実装するクラスが必ず定義します（無ければ `ParseError: class .. must override virtual method ..`）。
  シグネチャが合わなければ `TraitConformanceFailed` です。
- **`let` / `mut` もシグネチャの一部です。** trait が `let` と宣言した仮引数を `mut` で、`self` と宣言したメソッドを `mut self` で
  実装すると `TraitConformanceFailed` です（trait を通した呼び出しが `let` の値を書き換えてしまうため）。逆（`mut` の宣言を `let` で、
  `mut self` の宣言を `self` で実装する）はできます。インスタンスを書き換える実装がありうるメソッドは、trait で `mut self` と
  宣言します。`mut self` と宣言したメソッドは、`let` の値からは呼べません。
  例: `examples/classes/let_mut_method_impl.ar`・`let_mut_method_impl_error.ar`。
- 既定の実装を持つメソッド（`gen` も）は、クラスがそのまま受け継ぎます（上書きもできます。`examples/classes/trait_gen_default.ar`）。2 つの trait が同じ名前の既定の実装を持つときは、
  クラスで上書きしなければなりません（`ParseError`）。
- trait の型の値（`let s: Shape`）から使えるのは、trait が宣言したメンバーだけです。ほかの名前の読み書き・呼び出しは静的なエラー
  `NoSuchMember` です（`examples/classes/trait_protocol_members.ar`・`_error`）。実装するクラスのメンバーは `if s is Square:` で絞り込んで使います。
- 既定の実装の本体も同じです（`self` は trait の型）。実装するクラスが無くても検査し、trait が宣言していないメンバーを使うと、
  実装するクラスがそのメンバーを持っていても `NoSuchMember` です。使うメンバーは trait に宣言します（`examples/classes/trait_default_members.ar`・`_error`）。
- **trait の名前から**呼べるのは、`class_method fn`（`cls` は trait 自身）と、本体を持つふつうのメソッド（`Shape.label(s)`。クラスが
  上書きしていても trait の実装を呼ぶ・`s::Shape.label()` と同じ）です。値としても読めます。`static fn`、本体が `...` のメソッド、型引数を持つ
  trait のメソッドは静的なエラー `TraitMethodThroughName` なので、実装するクラスから呼びます
  （`examples/classes/trait_name_calls.ar`・`_error`）。`type[Shape]` の変数は実装するクラスを持てるので、どのメソッドも呼べます
  （中身が trait 自身で、呼んだメソッドに本体が無ければ、実行時の `AttributeError`）。
- 型引数を持つ trait（`trait Holder[T]:`）は `class IntBox(Holder[int]):` のように型引数を書いて継ぎます。フィールドも既定の実装も
  `T` を `int` に置き換えて入ります。型引数の個数が違えば `ParseError` です。
- 本体が `...` のメソッドは trait にだけ書けます（クラスに書くと `VirtualMethodInClass`）。
- `copy` という名前のメソッドは、trait にもクラスにも書けません（`CopyMethodDeclared`・[02_variables.md](02_variables.md) の「`copy()` メソッド」）。
- trait のフィールドは、実装するクラスのフィールドになります（自動の `__init__` の引数にも、trait のフィールドが先に並ぶ）。
  クラスが trait のフィールドを同じ名前で宣言し直すことはできません（`ParseError`）。
- trait の `const` / `static mut` は**trait ごとに 1 つ**で、実装するクラスの全部が同じものを使います（`static mut` はどこで書いても
  全部のクラスから見えます）。`c.K`・`C.K`・`c::T.K`・`T.K` のどれでも読めます。型引数を持つ trait は、型引数ごとに 1 つです
  （`Pool[int]` を継ぐクラスどうしは共有し、`Pool[str]` を継ぐクラスとは別）。
- 2 つの trait が同じ名前のフィールドを持つとき、両方を実装するクラスは**別々のフィールド**として持ちます。どちらかを
  `obj::Creature.hp` / `obj::Item.hp` で書き分けて読み書きし、無修飾の `obj.hp` は静的なエラー `AmbiguousTraitField` です
  （open_bugs.md の #43）。自動の `__init__` は同じ名前の仮引数を 2 つ持てないので、両方とも既定の値の無い（必須の）
  フィールドなら、クラスが `__init__` を書きます（書かなければ `ParseError`）。
- メソッドには前提条件 `{ }` を、trait には値テンプレート `<|N: int|>` を書けます（[15_dependent_types.md 3.2](15_dependent_types.md#32-trait)）。

### trait の実装

```ar
class Temperature(Comparable):
    let value: float

    fn compare(self, other: Self) -> int:
        if self.value < other.value:
            return -1
        elif self.value > other.value:
            return 1
        return 0

print(Temperature(1.0).less_than(Temperature(2.0)))   # True（既定の実装）
```

trait のフィールドは `self.name` で読み書きします。どの trait のものかを明示するときは `self::Named.name` と書けます
（[03_expressions.md](03_expressions.md) の「トレイト修飾アクセス」）。`except` で捕まえる利用者の例外クラスは、
組み込みの `Error` trait を実装します（[08_exceptions.md](08_exceptions.md)）。

### 別のモジュールの trait を継ぐ

`import` した trait も、クラスの基底に書けます。`from m.shapes import Shape` の `Shape` でも、モジュールの名前を通した `shapes.Shape` でも同じ trait です。

```ar
# shapes.ar
class Color:
    let name: str

let unit: str = "cm2"

trait Shape:
    let color: Color
    fn area(self) -> float:
        ...
    fn label(self) -> str:
        return self.color.name + " " + str(self.area()) + unit
```

```ar
# main.ar
import shapes

class Square(shapes.Shape):
    let side: float
    fn area(self) -> float:
        return self.side * self.side

print(Square(shapes.Color("red"), 2.0).label())   # red 4.0cm2
```

- 既定の実装とフィールドの型は、**trait を宣言したモジュールの名前**で読みます。`unit` や `Color` を `main.ar` で取り込む必要はなく、
  `main.ar` に同じ名前の `Color` があっても、それは使いません（`Square(Color(..), 2.0)` は静的エラーです）。
- メソッドの中から trait の実装を呼ぶときは、基底と同じく `self::shapes.Shape.label()` と書けます。
- 同じ名前の 2 つの trait（`a.Named` と `b.Named`）を 1 つのクラスで一緒に継ぐことはできません（`cannot inherit from both`）。
- 既定の実装が使う組み込みの名前（`str`・`len` など）を、継ぐクラスのファイルが別の意味で宣言していると静的エラーです。
- 既定の実装がモジュールの変数を `freeze` する trait は、別のファイルでは継げません。
- テンプレートの制約（`fn show[T: Named]`）は、テンプレートを宣言したモジュールの `Named` を指します。同じ名前の別の trait を継ぐクラスは満たしません。
  使う側で宣言するテンプレートの制約に、モジュールの trait を書くには `fn show[T: shapes.Named]`。

### Self 型

trait のメソッドの中の `Self` は、そのメソッドを実装したクラスの型を表します。

```ar
trait Builder:
    fn set_name(mut self, name: str) -> Self:
        ...
```

---

## protocol 定義

`protocol` は**構造的型付け**（ダックタイピング）のための型宣言です。
`trait` が明示的な継承（名前的型付け）を要求するのに対し、`protocol` は
必要なメンバーを持っていれば自動的に適合とみなします（Go のインターフェースに相当）。

```ar
protocol Drawable:
    fn draw(self) -> None:
        ...
    fn area(self) -> float:
        ...

protocol Resizable:
    fn resize(mut self, factor: float) -> None:   # インスタンスを書き換える実装を許す
        ...
```

**制限**:
- `protocol` はインスタンス化できません（静的型エラー `ProtocolInstantiation`）
- `protocol` を継承ベースに指定することはできません
- `protocol` 本体内に `private:` / `protected:` セクションを使えません（すべて `public`）
- メソッドボディは必ず `...` (Ellipsis) にしてください

---

### protocol 適合（コンフォーマンス）

クラスが protocol のすべてのメンバー（メソッド・フィールド）を持っている場合、
そのクラスは自動的に protocol に適合しているとみなされます。
明示的な継承宣言は不要です。

メソッドは**部分型**で照合します（pandas_import_plan.md の 6-5）。戻り値は要求より狭くてよく（`-> Option[int]` の要求を
`-> int` のメソッドで満たせる）、引数は要求より広くてよい（`x: int` の要求を `x: Option[int]` のメソッドで満たせる）。
引数の名前と数は同じでなければならない。`let` / `mut` は trait と同じ規則で、`let` と宣言した仮引数を `mut` で、`self` と宣言した
メソッドを `mut self` で受けるクラスは適合しない（逆は適合する）。フィールドは読みも書きもできるので、型が同じでなければならない。
⚠ 以前はメソッドの型も完全に同じでなければならなかった。
メソッドに前提条件 `{ }` や結果の長さがあれば、それも照らす（[15_dependent_types.md 3.3](15_dependent_types.md#33-protocol)）。

```ar
class Circle:
    mut radius: float

    fn __init__(mut self, r: float) -> None:
        self.radius = r

    fn draw(self) -> None:
        print("Drawing circle with radius", self.radius)

    fn area(self) -> float:
        return 3.14159 * self.radius * self.radius

    fn resize(mut self, factor: float) -> None:
        self.radius = self.radius * factor
```

`Circle` は `draw`・`area`・`resize` をすべて持つため、`Drawable` と `Resizable` の両方に適合します。

**組み込みの値も適合する**（pandas_import_plan.md の 6-6・`examples/classes/protocol_builtin_values.ar`・`_error`）。`list` /
`tuple` / `str` / `bytes` / `dict` / `set` / ジェネレータ / `int` / `float` / `bool` / `complex` / `None` と `py_list` などは、
CPython の組み込みの型と同じ特殊メソッドを持つとして照合する。

| 種類 | 持つメンバー |
|---|---|
| `list` / `fixed_list` / `py_list` | `__iter__` `__len__` `__getitem__` `__contains__` `__reversed__` `count` `index` |
| `tuple` | 上と同じ ＋ `__hash__` |
| `str` / `bytes` | `tuple` と同じ（`bytes` は ＋ `__bytes__`・要素は `int`） |
| `dict` / `py_dict` | `__iter__`（キー）`__len__` `__getitem__` `__contains__` `__reversed__` `keys` `values` `items` `get` |
| `set` / `py_set` / `frozenset` | `__iter__` `__len__` `__contains__`（`frozenset` は ＋ `__hash__`） |
| ジェネレータ | `__iter__` `__next__` |
| `int` / `bool` | `__hash__` `__index__` `__int__` `__float__` `__abs__` `__round__` |
| `float` | `__hash__` `__int__` `__float__` `__abs__` `__round__` |
| `complex` / `None` | `__hash__` `__complex__` `__abs__` / `__hash__` |

- 型スタブと同じく、`Sequence` / `Mapping` の抽象クラスが足すメソッド（`str` / `tuple` の `__reversed__` など）も持つとする
  （CPython の `isinstance("ab", Sequence)` と同じ答え）。
- 要素の型も見る: `list[int]` は `__getitem__(self, i: int) -> int` を持つので `Seq[int]` を満たし、`Seq[str]` は満たさない。
- 表のメンバーは直接も呼べる（`[1, 2].__len__()` / `(5).__index__()` / `(1, 2, 1).count(1)`）。中身は組み込み関数・演算子と同じ
  （`len` / `obj[k]` / `in` / `hash` …）。⚠ 以前は特殊メソッドのほとんどと `list` / `tuple` の `count` / `index` が実行時に無かった
  （`[1, 2].count(1)` は型検査を通るのに `AttributeError`）。
- 実行時の `x is P` も同じ表で見る。CPython のオブジェクトは CPython 3.12 の `isinstance(x, Protocol)` と同じく属性を静的に引く
  （`inspect.getattr_static`・`__getattr__` などは走らない・`examples/interop/py_protocol_values.ar`）。

---

### protocol 型変数への代入

変数宣言時に `: ProtocolName` 型アノテーションを付けると、
代入時に静的型チェッカーが適合検査を行います。

```ar
mut c = Circle(5.0)
let d: Drawable = c   # 適合検査: Circle が Drawable を満たすか確認
```

適合していない場合は静的型エラー `ProtocolConformanceFailed` が報告されます。

```ar
class Dog:
    let name: str
    # draw / area が無い

let d = Dog("Rex")
let p: Drawable = d   # StaticTypeError: type 'Dog' does not satisfy protocol 'Drawable': missing method `draw`
```

---

### protocol 型パラメータ

関数の引数型に `protocol` 名を指定できます。
呼び出し時に適合検査が行われます。

```ar
fn render(shape: Drawable) -> None:
    shape.draw()
    print("Area:", shape.area())

fn make_bigger(mut shape: Resizable) -> None:
    shape.resize(2.0)

mut c = Circle(5.0)
let d1: Drawable = c
render(d1)       # OK: d1 は Drawable
make_bigger(c)   # OK: Circle は Resizable に適合
```

**注意**: 呼び出し先でインスタンスを変更したい場合は `mut shape: ProtocolName` と宣言します。

protocol の型の値（仮引数・変数・コンテナの要素）から使えるのは、要求に書いたメンバーだけです。ほかの名前は静的なエラー `NoSuchMember` です。
protocol の型の値のメソッドを呼ぶと、要求のシグネチャで引数と戻り値の型を検査する（`shape.area()` は `float`）。
⚠ 以前は戻り値の型が付かず（`Unresolved`）、`fn f(s: Drawable) -> str: return s.area()` が通っていた（6-5 で直した）。

---

### 総称の protocol

protocol も型引数を取れる（`protocol Holder[T]:`・pandas_import_plan.md の 6-5・`examples/classes/protocol_generic.ar`・`_error`）。
`Holder[int]` は、要求の `T` を `int` に置き換えたメンバーを持つ型（`get(self) -> int` を持つクラス）が満たす。

```ar
protocol Holder[T]:
    fn get(self) -> T:
        ...

class IntBox:
    fn get(self) -> int:
        return 1

let a: Holder[int] = IntBox()     # OK
let b: Holder[str] = IntBox()     # StaticTypeError: ... does not satisfy protocol 'Holder[str]': method `get` signature does not match ...
```

- 型引数の個数は宣言と同じでなければならない。注釈に素の名前（`fn f(h: Holder)`）は書けない（容器の要素型と同じく、
  何でもよいなら `Holder[Any]`）。
- 自分を参照する protocol（`protocol Node[T]: fn next(self) -> Option[Node[T]]`）も書ける。照合中の組に戻ってきたら
  満たすと仮定して止める。
- 型引数に制約（`protocol P[T: Trait]`）は書けない（`ParseError`・照合で使わないので、黙って捨てない）。
- 型テストは素の名前だけ（`x is Holder`・メンバーの有無を見る）。`x is Holder[int]` は静的なエラー（型引数は実行時に確かめられない・
  CPython の `isinstance` と同じ）。

### 組み込みの protocol

CPython の `typing` / `collections.abc` と同じ名前の protocol を、import せずに注釈へ書ける（pandas_import_plan.md の 6-7・
`examples/typing/builtin_protocols.ar`・`_error`）。

| protocol | 要求するメンバー |
|---|---|
| `Iterable[T]` | `__iter__() -> Iterator[T]` |
| `Iterator[T]` | `__next__() -> T`・`__iter__()` |
| `Reversible[T]` | `__reversed__()`・`__iter__()` |
| `Sized` | `__len__() -> int` |
| `Container[T]` | `__contains__(x) -> bool` |
| `Collection[T]` | `__len__`・`__iter__`・`__contains__` |
| `Sequence[T]` | `__getitem__(int) -> T`・`__len__`・`__iter__`・`__contains__`・`__reversed__`・`count`・`index` |
| `Mapping[K, V]` | `__getitem__(K) -> V`・`__len__`・`__iter__`（キー）・`__contains__`・`keys`・`values`・`items`・`get` |
| `Hashable` | `__hash__() -> int` |
| `SupportsIndex` / `SupportsInt` / `SupportsFloat` / `SupportsComplex` / `SupportsBytes` | `__index__` / `__int__` / `__float__` / `__complex__` / `__bytes__` |
| `SupportsAbs[T]` / `SupportsRound[T]` | `__abs__() -> T` / `__round__(ndigits) -> T` |

- 組み込みの値がどれを満たすかは上の「組み込みの値も適合する」の表で決まる（`list[int]` は `Sequence[int]`・`dict[str, int]` は
  `Mapping[str, int]`・`int` は `SupportsIndex`）。同じメンバーを持つクラスも満たす（`__iter__` を持てば `Iterable`）。
- 値の型が protocol なら、`for` の要素（`__iter__` の反復子の要素）・添字（`__getitem__`）・メソッドの型は要求から決まる。
  要求に無い操作はエラー（`Sized` の値は回せず、添字も取れない）。
- メソッドの引数は位置だけで渡す（CPython の組み込みと同じ・照合で名前を見ない）。
- 利用者が同じ名前のクラス・trait・enum・protocol・new_type を宣言したら、そちらが勝つ（組み込みの enum・関数と同じ・
  `examples/typing/builtin_protocol_shadow.ar`）。同じ名前の**変数**は宣言できない（`let Sized = 1` は `VariableRedeclaration`・
  組み込みの型名 `Path` などと同じく実行時の大域を占める・ffi_value_exchange_plan.md 7-25）。

---

### `is Protocol` 型ガード

`is` 演算子で protocol 適合を実行時に検査できます。

```ar
if c is Drawable:
    print("Circle satisfies Drawable")
```

**静的型チェック**: 条件分岐内で変数型を `Protocol(name)` に絞り込みます。
**実行時**: 値が protocol の全必須メンバー名を持っているか確認します（インスタンスはクラスのメンバー、組み込みの値は上の表、
CPython のオブジェクトは `inspect.getattr_static`）。`let` / `mut` の合わないメソッド（protocol が `let` と宣言した仮引数を `mut` で
受けるなど）を持つインスタンスは偽です。

---

### trait との違い

| | `trait` | `protocol` |
|---|---|---|
| 型付け方式 | 名前的（継承必須） | 構造的（Duck typing） |
| 適合の宣言 | `class Foo(MyTrait):` が必要 | 不要（メンバーを持てば自動適合） |
| インスタンス化 | 不可 | 不可 |
| デフォルト実装 | 持てる | 持てない（`...` のみ） |
| テンプレート境界 | `[T: MyTrait]` | `[T: MyProtocol]` |
| 継承 | クラスが実装 | なし |

```ar
# trait → 明示的な継承が必要
trait Printable:
    fn print_info(self) -> None:
        ...

class Cat(Printable):        # (Printable) の宣言が必要
    fn print_info(self) -> None:
        print("Cat")

# protocol → 宣言不要、メンバーを持てば自動適合
protocol Displayable:
    fn display(self) -> None:
        ...

class Dog:                   # (Displayable) の宣言なし
    fn display(self) -> None:
        print("Dog")

let d: Displayable = Dog()   # OK: Dog は display を持つ
```

---

## `Intersection` 型と trait の組み合わせ

`Intersection[T1, T2, ...]` を使うと、複数の trait を**同時に**要求する型制約を表現できます。
詳細は [09_type_system.md](09_type_system.md) を参照してください。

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
        return self.name + " flies"
    fn swim(self) -> str:
        return self.name + " swims"

# Flyable かつ Swimmable の両方を要求するパラメータ
fn demo(creature: Intersection[Flyable, Swimmable]) -> None:
    print(creature.fly())    # どちらの trait のメンバーにもアクセス可能
    print(creature.swim())

demo(Duck("Donald"))
```

**継承によって満たされる**: `Duck(Flyable, Swimmable)` と宣言されているため、
`Duck` インスタンスは `Intersection[Flyable, Swimmable]` として渡せます。
`class Foo(A, B)` の継承宣言がない場合は型チェックエラーになります。

| 型 | 適合の条件 | アクセス |
|---|---|---|
| `trait T` | 明示的な継承 `class Foo(T):` | メンバーアクセス OK |
| `protocol P` | 必要なメンバーを持つだけで自動適合 | メンバーアクセス OK |
| `Intersection[A, B]` | `A` と `B` の両方の条件を満たす | A・B 双方のメンバーへ直接アクセス OK |

---

## テンプレートクラス

```ar
class Stack[T]:
    mut items: list[T]

    fn push(mut self, item: T) -> None:
        self.items.append(item)

    fn pop(mut self) -> T:
        return self.items.pop()

mut s = Stack[int]([])      # 自動の __init__ は items を受け取る
s.push(1)
s.push(2)
let top = s.pop()           # 2
print(s is Stack[int])      # True
```

- 型パラメータは `[T]`、制約付きは `[T: Trait]` / `[T: A and B]` と書きます。使うときは型引数を明示します（`Stack[int]`）。
- **具体化は実行の前（展開時）に行います。** 展開器が `Stack[int]` を普通のクラスとして作り、使う文の前に置きます。
  同じ型引数の具体化は 1 つだけで、`Stack[int]` と `Stack[str]` は別の型です（互いに代入できない）。
- 型テストは具体化の名前で書けます（`x is Stack[int]` / `match` の `is Stack[int]:`）。
- クラスの `const` の初期化は、具体化ごとではなく、クラスを定義した時点で 1 回だけ走ります。
- 型引数が制約を満たさなければ、展開時の `TemplateError` です。
- コンストラクタの引数は、型も個数も静的に照らします（`Stack[int]()` は `CallArgCountMismatch`）。
- trait もテンプレートにできます（`trait Container[T]:`・`class IntBox(Container[int]):`）。
- 具体化の仕組みは [14_metafunctions.md](14_metafunctions.md) の「テンプレートとの関係」。

### メソッドのテンプレート

メソッドも型パラメータを持てます（`fn` / `static fn` / `class_method fn` / `gen`・クラスもテンプレートでよい）。型引数は呼ぶときに書きます。

```ar
class Tree[T]:
    let value: T
    let kids: list[Tree[T]]

    fn fold[A](self, let start: A, f: function[A, T]->A) -> A:
        mut acc: A = f(start, self.value)
        for k in self.kids:
            acc = k.fold[A](acc, f)
        return acc

fn join(let a: str, let b: int) -> str:
    return a + str(b)

let t = Tree[int](1, [Tree[int](2, [])])
print(t.fold[str]("", join))        # 12
```

- 具体化（`t.fold[str]`）は、レシーバを束縛した関数の値として読めます。型引数を書かずに呼ぶ・読むのは静的なエラー
  `TemplateMissingTypeArgs`、型引数の個数が違えば `MethodTypeArgs` です。
- メソッドの `static mut` の変数は、具体化ごとに 1 つです。
- **trait / protocol にも宣言できます。** 実装は、型パラメータの個数が同じで（名前は違ってよい）、宣言より強い制約を付けず、
  型引数を当てはめたシグネチャが合うこと。違えば `TraitConformanceFailed` / `ProtocolConformanceFailed` です。trait の値からも
  `n.show[int](1)` と呼べます。実行時の `x is P` も、型パラメータの個数と制約を見ます。
- 特殊メソッド（`__init__`・`__add__` など）は、呼ぶときに型引数を書く所が無いので、型パラメータを持てません（`ParseError`）。
  変換の `fn __cast__[int](self) -> int` の `[..]` は変換先の型で、テンプレートではありません。

---

## `new_type` 宣言

既存のクラス・基本型と同じ構造で、**名前の違う別の型**を作ります（Python の `NewType` に近い）。

```ar
new_type Celsius: float
new_type UserId: int
new_type AdminId: UserId

let temp = Celsius(36.5)
print(temp.value)          # 36.5（基本型から作った型は、値を `.value` に持つ）
let uid: UserId = UserId(42)
# temp + 1.0               # 静的なエラー NewTypeOperand
print((temp => float) + 1.0)   # 37.5（元の型へアップキャストしてから計算する）
```

- 基本型（`int` / `float` / `str` など）から作ると、`value` フィールドを 1 つ持つクラスになります。クラスから作ると、
  フィールド・メソッド・`const`・`static` / `class_method`・アクセス制御と、実装した trait を写した別のクラスになります（`except` も
  元のクラスと同じ trait・`Exception` で捕まります）。元の型には、モジュールの名前を付けたクラス（`new_type E: m.Counter`）と、
  テンプレートの具体化（`new_type B: m.Box[int]`）も書けます。
- 型テスト（`is` / `isinstance` / `issubclass` / `match` の `is T:` / `except T` / `mustbe T`）は、`new_type` 自身と trait・protocol のほか、
  **元の型と連鎖の途中の `new_type`** にも真です（`temp is float`・`AdminId(7) is UserId`・`Pos(..) is Vec2`。逆の `Vec2(..) is Pos` は偽。
  open_bugs.md の #91・利用者の決定 2026-12-27）。次の「型テスト」を見てください。
- 元の型とは別の型（元の型の**サブクラス**）です。子の値は親の型の所へ入れられますが（次の「親の型の所へ入れる」）、逆はできません。
- `new_type` の値のままでは計算できません。元の型の演算子（`+`・`<`・`in`・単項の `-` など）を使うと静的なエラー `NewTypeOperand` で、
  先に元の型へアップキャストします（`(temp => float) + 1.0`・`let f: float = temp`。open_bugs.md の #181・利用者の決定 2026-12-26）。
  `==` / `!=` と、元のクラスが自分で定義した演算子（`__add__` など）はそのまま使えます。
- `new_type` の名前は再束縛できません（`ParseError`）。

**親の型の所へ入れる**: `new_type` は、メンバーとデータの並びが
親の型と同じ**サブクラス**です。親の型（基の型か、連鎖の途中の祖先）を期待する所 — 変数・`let` 仮引数・戻り値・フィールド・
容器の要素（リテラル・`append` / `add`・`xs[i] = v`・内包の要素）・`block_return` / `loop_yield` / `yield` の値 — へそのまま
入れられます。そこには値の部分が入り、親の型の値として読みます。

```ar
let f: float = temp                 # 36.5（float）
let ids: list[int] = [UserId(1), 2] # [1, 2]
let base: UserId = AdminId(7)       # 連鎖の途中の祖先: UserId(7)（AdminId ではない）

class Vec2:
    let x: float
    let y: float
new_type Pos: Vec2
let v: Vec2 = Pos(3.0, 4.0)         # 同じフィールドの Vec2（v is Pos は False）
```

- 値の型が静的に分からない式（`dict(..)` の結果の要素など）でも同じです。実行時に `new_type` の値だと分かれば、親の型の値にして入れます。
  仮引数の型が静的に分からない関数の値へ渡すとき（`let f: function = half` の `f(temp)`・`map(half, xs)`）も同じです
  （open_bugs.md の #44）。

  ```ar
  let table = dict({"room": temp})   # table["room"] の型は静的に分からない
  let r: float = table["room"]       # 36.5（float）
  let t = table["room"]              # 注釈が無いので Celsius のまま
  ```
- 子の型の所へ親の値は入れられません（`let c: Celsius = 1.0` は静的なエラー）。基の型が違う所（`let i: int = temp`）もエラー。
- 呼び出し元と値を共有する `mut` 仮引数へは渡せません（値の部分を渡すと、呼ばれた側の書き換えが元の値に届かないため。型が静的に分からない
  ときは実行時の `TypeError`）。
- `new_type` の容器（`list[Celsius]`）は `list[float]` の所へは入れられません（入れるのは要素の値ごと）。
- 注釈の無い束縛（`let t = temp`）・`new_type` 自身の所・`list[Any]` では `new_type` のままです。
- 組み込みの `new_type`（`Path` / `Index` / `Size` / `pointer`）と、根が具体化したテンプレート（`new_type B: Box[int]`）は対象外です。

**型テスト**: 元の型を尋ねるテストは真になります。`Any` などから元の型へ絞り込んだ所では、`new_type` の値が入っているかもしれないので、
次のように読みます。

```ar
fn read(let x: Any) -> Any:
    if x is float:          # float と、float から作った new_type（Celsius）
        return x + 1.0      # 値の部分（float）を読む
    elif x is Vec2:         # Vec2 と Pos
        return x.x          # 値そのもの（Pos のまま）。Vec2 の所へ入れれば値の部分が入る
    return None

print(read(temp))           # 37.5
print(type(temp) === float) # False（`type(..)` と `===` は型そのものを比べる）
```

- 静的な型がもう `new_type` のとき（`let p: Pos` の `if p is Vec2`）は、絞り込んでも `Pos` のままです。`is not Vec2` の側では、`Vec2` と
  `Vec2` から作った `new_type` の両方が外れます。
- 種類の違いを見分けるときは、`new_type` の側を先に尋ねます（`if x is Celsius: .. elif x is float: ..`）。
- 組み込みの `new_type` は別の型のままです（`Path("a") is str` は偽）。

**`Self` 型との組み合わせ**: 写したメソッドの `Self` は、新しい型を指します。

```ar
class Meters:
    let value: float

    fn add(self, other: Self) -> Self:
        return Self(self.value + other.value)

new_type Kilometers: Meters

let k = Kilometers(1.0).add(Kilometers(2.0))   # Kilometers
# Meters(1.0).add(Kilometers(1.0))             # 静的エラー: 'other' of 'add' expects 'Self' = 'Meters' but got 'Kilometers'
```

---

## `enum` 宣言

```ar
enum Color:
    Red
    Green
    Blue

enum Status:
    Pending = 0
    Running = 1
    Done    = 2
```

- `enum` は呼べません。`Color(1)` は静的なエラー `EnumCalled`（型が静的に分からない呼び出しは実行時の `TypeError`）です。CPython の
  「値からメンバーを引く」呼び出しは無いので、メンバーは名前（`Color.Green`）で書きます（open_bugs.md の #43）。
- 値（`value`）は `0` から順に振ります。`= 整数` で明示できます（`int` でなければ `EnumVariantNotInt`）。
- `enum` は関数の中でも宣言できます（`class` と違う）。値の式は、その関数の変数を読めます。
- 関数・ブロックの中の `enum` は、そのブロックの中だけの名前です。別々のブロックで同じ名前の `enum` を宣言でき、それぞれのメンバーを持ちます。
  外側にある型（クラス・trait・`enum` など。組み込みの型も）と同じ名前は付けられません（静的なエラー `EnumHidesType`・open_bugs.md の
  #166・利用者の決定 2026-12-26）。

**型**: メンバー（`Color.Red`）の型は **enum 型 `Color` そのもの**。`let c: Color = Color.Red`・
`c == Color.Red`・`c is Color`・`c mustbe Color`・`Color` 型の引数やフィールドがそのまま書ける。

- メンバーは型の値（`Color.Red`）からだけ、`value` はメンバー（`Color` 型の値）からだけ引ける。
  `c.Red` と `Color.value` は静的エラー
- 別の enum のメンバーとは比較も代入もできない（`Color.Red == Shape.Square` は静的エラー）
- メンバーは**値**で、変数ではない。メンバーは**暗黙に `const`** で、メンバーへの代入
  （`Color.Red = Color.Green` / `Color.Red += 1`）はクラスの `const` と同じ `AssignToConst`、
  メンバーの中身の書き換え（`Color.Red.value = 5`）は `ModifyConst`。変数に入れたコピーの
  `m.value = 5` も静的エラー（`value` は不変のフィールド。実行時も不変）。
  メンバーを入れた変数の付け替え（`mut c = Color.Red` の後の `c = Color.Green`）は通る
- ⚠ 以前の内部名 `enum_item_Color` は廃止した（書くと静的エラー。
  経緯は `implementation_plans/enum_member_type_plan.md`）

```ar
let c = Color.Red
match c:
    case Color.Red:
        print("red")
    case Color.Green:
        print("green")
```

---

## インスタンスを作る流れ

`C(引数..)` を呼ぶと:

1. インスタンスを作る（フィールドは未設定）
2. 組み込みの例外の階層のクラスなら、作るときの位置引数を `args` に、CPython の `str(e)` を `message` に入れる
   （[08_exceptions.md](08_exceptions.md) の「組み込みの例外を作る・表示する」）
3. `__init__` を引数で選んで（オーバーロード）呼ぶ。自動の `__init__` はフィールドを宣言順に受け取って入れる
4. インスタンスを返す（`let` で受けると不変のインスタンスになる）

---

## メソッドを値として読む（束縛メソッド）

`obj.method` を呼ばずに値として読むと、**レシーバ（`self`）を束縛した関数**になります（CPython の束縛メソッドと同じ）。

```ar
mut c = Counter(1)
let add = c.add                      # レシーバ c を束縛した関数
print(add(10))                       # c.add(10) と同じ
print(list(map(c.add, [1, 2])))      # コールバックにも渡せる（sorted(key=obj.m) / シグナルの on も）
print(c.get == c.get)                # True（同じレシーバの同じメソッドは等しい）
```

- 呼ぶと `obj.method(..)` と**同じ実体が同じ判定で**走ります（オーバーロードの選択・ネイティブのメソッドも）。
- **レシーバの不変は呼ぶ時点で**見ます: `let c` / `freeze` したレシーバの `mut self` のメソッドは、束縛はできますが
  呼ぶと `TypeError: cannot call mutable method '..' on immutable instance of '..'`（直接呼ぶのと同じ）。
  束縛した関数の値が不変（`let add = ..`）であることと、それがレシーバを書き換えることは別の話です。
- アクセス制御は**読んだ時点で**見ます（クラスの中で `self._key` を取り出してコールバックに渡せば、外で呼ばれても通る）。
- 表示は `<bound method Counter.add of <Counter object at 0x..>>`。シグナルの `off` も同じ照合で外れます。
- クラスから読む `C.method` は束縛しない関数です（第 1 引数がインスタンス）。`C.method(obj, ..)` と直接呼べて、`let f = C.method` の
  あと `f(obj, ..)` とも呼べます。`gen` メソッドも同じです。レシーバを忘れると静的な引数のエラーになります。
  `class_method` はクラスを束縛した関数になります（[05_functions.md](05_functions.md) の「`static fn` と `class_method fn`」）。
- `gen` メソッドも読めます（呼ぶとジェネレータ）。組み込みの値のメソッドも読めます（`push = out.append` /
  `"s".upper` / `d.items` / `seen.add`。同じ値を書き換えます。`complex` の `real` のような値の属性は読めません）。表示は `<built-in method append of list object at 0x..>`。
- **型**: `c.add` は `self` を除いたシグネチャの関数型（`function{let k: int}->int`）で、引数・戻り値を静的に検査します
  （多重定義・可変長のメソッドは型引数なしの `function`）。⚠ 異なる関数型どうしの `==` は静的なエラーです。
- **不変のレシーバ**: 型検査は「不変のレシーバを書き換える」フラグを関数型に付け、**呼んだ行**を
  `cannot call 'add' on 'c' — it is immutable`（`c.add(1)` と同じエラー）にします。束縛した行はエラーにしません。
  型検査が追えない渡し方（関数の引数に渡して中で呼ぶ）でも、インスタンスは実行時に止まります。⚠ list / dict / set は
  実行時の不変のフラグを持たないので、そこは止まりません。

---

## 属性に入れた関数を呼ぶ

メソッドの無い名前の `obj.f(x)` は、**属性を読んでその値を呼びます**（CPython と同じ）。フィールド・`const`・
`static mut` に入れた関数（コールバック）をそのまま呼べます。

```ar
fn double(let x: int) -> int:
    return x * 2

class Holder:
    let f: function[let int]->int
    fn run(self, let x: int) -> int:
        return self.f(x)              # フィールドの関数を呼ぶ

let h = Holder(double)
print(h.run(21))                      # 42
print(h.f(4))                         # 8
```

- 同じ名前のメソッドがあればメソッドが先です（下の「メソッドの検索順序」）。
- 読みは `obj.f` と同じ経路なので、アクセス制御・ディスクリプタ（次節）も同じに働きます。
- **型**: フィールドの関数型で引数・戻り値を検査します。呼べない値（`let n: int` の `b.n(1)`）は
  `'int' is not callable`（値を呼ぶのと同じエラー）。

---

## ディスクリプタ（`__get__` / `__set__`）

クラス側の値（`static mut` / `const`）が `__get__` を持つインスタンスなら、その属性は**ディスクリプタ**として働きます
（CPython のディスクリプタのプロトコル。Python の `property` もこの仕組み）。

```ar
class Fahrenheit:
    fn __get__(self, mut obj: Thermo, owner: Any = None) -> float:
        return obj.celsius * 9.0 / 5.0 + 32.0
    fn __set__(self, mut obj: Thermo, value: float) -> None:
        obj.celsius = (value - 32.0) * 5.0 / 9.0

class Thermo:
    mut celsius: float
    static mut fahrenheit: Fahrenheit = Fahrenheit()
    fn __init__(mut self, c: float) -> None:
        self.celsius = c

mut t = Thermo(100.0)
print(t.fahrenheit)       # 212.0（__get__(t, Thermo)）
t.fahrenheit = 32.0       # __set__(t, 32.0)
print(t.celsius)          # 0.0
```

| 書き方 | 働き |
|---|---|
| `obj.x`（読み） | ① **データディスクリプタ**（`__set__` か `__delete__` も持つ）なら `__get__(obj, C)` ② フィールド ③ 非データディスクリプタ（`__get__` だけ）なら `__get__(obj, C)` ④ クラス側の値そのもの ⑤ メソッド（束縛メソッド） |
| `obj.x = v` | データディスクリプタなら `__set__(obj, v)`（`__set__` が無ければ `AttributeError: __set__`）。それ以外は従来どおり |
| `C.x`（クラスから読む） | ディスクリプタなら `__get__(None, C)` |
| `C.x = d`（クラスへ代入） | メンバーそのものを置き換える（`__set__` は呼ばない） |
| `obj.x(..)` | 上の読みで得た値を呼ぶ（前節） |

### データディスクリプタと非データディスクリプタ

| 種類 | 持つメソッド | インスタンスから読む | インスタンス経由で代入する |
|---|---|---|---|
| データディスクリプタ | `__get__` と、`__set__` か `__delete__` | **フィールドより先に** `__get__(obj, C)` | `__set__(obj, v)`。`__set__` が無ければ `AttributeError: __set__` |
| 非データディスクリプタ | `__get__` だけ | 同じ名前のフィールドが無ければ `__get__(obj, C)` | ディスクリプタを通らない（`static mut` なら共有セルを書き換える） |

非データディスクリプタは「読むたびに計算する値」に使えます。`const` に置いてもかまいません:

```ar
class Greeting:
    fn __get__(self, mut obj: Person, owner: Any = None) -> str:
        return f"Hello, {obj.name}"

class Person:
    let name: str
    const greeting: Greeting = Greeting()
    fn __init__(mut self, name: str) -> None:
        self.name = name

let p = Person("Ada")
print(p.greeting)             # Hello, Ada
print(p.greeting.upper())     # HELLO, ADA（読んだ値は str）
```

- ⚠ Arrow のクラスではフィールドとクラス側の値に同じ名前を付けられないので、「フィールドより先か後か」の違いは
  出ません（Python のクラスは CPython の規則で動きます）。

### クラスから読む・関数を返す

クラスから読むと `__get__` の `obj` は `None` です（CPython と同じ）。`__get__` が関数を返せば、その場で呼べます
（「属性に入れた関数を呼ぶ」と同じ経路）:

```ar
class Where:
    fn __get__(self, obj: Any, owner: Any = None) -> str:
        if obj is None:
            return "through the class"
        return "through an instance"

class Spot:
    static mut where: Where = Where()

print(Spot.where)             # through the class
print(Spot().where)           # through an instance

fn double(x: int) -> int:
    return x * 2

class Op:
    fn __get__(self, obj: Any, owner: Any = None) -> function[let int]->int:
        return double

class Calc:
    static mut op: Op = Op()

print(Calc().op(21))          # 42
```

### 型と注意

- **型**: 読んだ値は `__get__` の戻り値の型、インスタンス経由の代入は `__set__` の `value` の型、クラス経由の代入は
  メンバーの宣言型（ディスクリプタのクラス）と照合します（[09_type_system.md](09_type_system.md) の「属性の型」）。
  `const` に置いたデータディスクリプタへの代入は `__set__` を呼ぶので不変のエラーにはなりません。
  ```ar
  t.fahrenheit = "hot"      # StaticTypeError: field 'fahrenheit' of class 'Thermo' is declared 'float' but got 'str'
  ```
- 複合代入 `t.fahrenheit += 18.0` は `__get__` で読んで `__set__` で書きます。
- ⚠ `obj` を書き換える `__set__` / `__get__` は仮引数を `mut obj` にしてください（`let` の仮引数は `mut` の実引数を写すので、
  書き換えが元に届かない呼び方があります）。
- ⚠ `__get__` が `self` を返すとき（クラスから読んだら自分自身を返す形）は `mut self` にしてください。`self` のままだと
  `return self` はコピーを返します（Arrow の値の規則）。組み込みの `property` はそうしています。
- ⚠ インスタンスのフィールド（`mut f: D`）に入れた値はディスクリプタとして働きません（CPython と同じ）。
- ⚠ Arrow のソースに `del obj.x` の構文はありません。`__delete__` を呼ぶのは Python のモジュール（`import[py]`）の
  `del obj.x` です（[10_imports.md](10_imports.md) の「`del`」）。
- 例題は `examples/classes/descriptor.ar`（CPython と同じ出力）・`descriptor_error.ar`。

---

## 組み込みの `property`

CPython 3.12 の `property` と同じ振る舞いのクラスです（データディスクリプタ）。Python のクラスの `@property` は
CPython の `property` です（[10_imports.md](10_imports.md) の「Python モジュール」）。

| 書き方 | 働き |
|---|---|
| `property(fget=None, fset=None, fdel=None, doc=None)` | 作る。フィールド `fget` / `fset` / `fdel` / `__doc__` で読める |
| `p.getter(f)` / `p.setter(f)` / `p.deleter(f)` | その関数だけを差し替えた**新しい** property を返す（名前も写す） |
| `p.__set_name__(owner, name)` | エラーの文言に使う名前を入れる（CPython ではクラスを作るときに呼ばれる） |
| `obj.x` / `obj.x = v` | `fget(obj)` / `fset(obj, v)`。無ければ CPython と同じ `AttributeError` |
| `C.x` | property そのもの（`C.x is C.x` は真・`type(C.x).__name__` は `property`） |

エラーの文言は CPython と同じです:

```text
AttributeError: property 'value' of 'ReadOnly' object has no setter
AttributeError: property of 'ReadOnly' object has no getter      # 名前を入れていない property
```

- `fget` などには束縛しない関数（`C.get_x`。呼ぶと `self` に `obj` が入る）も普通の関数も渡せます。
- ⚠ `property(..)` の値そのものの型は `Any` です（`property[T]` のような型は付けていません）。Arrow のクラスで型を付けたいときは、
  型を付けたディスクリプタのクラス（上の節）を書いてください。Python のクラスの `@property` は、getter の戻り値の注釈
  （`def x(self) -> float`）が Arrow から読んだ値の型になります（[10_imports.md](10_imports.md)・タスク 6-8）。
- ⚠ 以前は組み込みの `cached_property`（`functools.cached_property`・タスク 6-5）もありました。計算した値を入れる
  **同じ名前のフィールド**が要り、Arrow のクラスは同じ名前を 2 度宣言できないので、使えたのは Python から Arrow へ
  変換したクラスだけでした。変換器と一緒に削除しました（pandas_import_plan.md の 3-3）。Python のクラスの
  `@functools.cached_property` は CPython のものです（`examples/interop/py_cached_property.ar`）。

---

## 特殊メソッド一覧

| メソッド名 | 呼ばれる場面 |
|---|---|
| `__init__(mut self, ...)` | インスタンス化時 |
| `__repr__(self)` | `repr(obj)` / `"%r" % obj` / コンテナの中の表示（`print([obj])` / `str((obj, 1))`）/ `__str__` が無いときの `str(obj)` / `print(obj)` |
| `__str__(self)` | `str(obj)` / `print(obj)` / `"%s" % obj`（コンテナの中では使われない。CPython と同じ・[03_expressions.md](03_expressions.md) の「文字列の `%` 書式」） |
| `__format__(self, spec: str) -> str` | `format(obj, spec)` / `f"{obj:spec}"` / `f"{obj}"`（空の指定）/ `"{:spec}".format(obj)`。無ければ空の指定のときだけ `str(obj)`（[13_builtins.md](13_builtins.md) の「`format`」） |
| `__len__(self) -> int` | `len(obj)` |
| `__bool__(self) -> bool` | `bool(obj)`（⚠ `if obj:` は書けない。条件は `bool` だけ） |
| `__hash__(self) -> int` | `dict` のキー・`set` の要素にしたとき（`hash(obj)` の値はこれを元にした値で、そのものではない） |
| `gen __iter__(self) -> T` | `for x in obj` / `list(obj)` / `x in obj`（`__contains__` が無いとき）。`gen` で書くか、`__next__` を持つインスタンスを返す（下） |
| `__iter__(mut self) -> It` ＋ `__next__(mut self) -> T` | CPython の反復子の形。取り出すたびに `__next__()` を呼び、`StopIteration` で尽きる。⚠ `return self` は `mut self` で書く（`let` の `self` はコピーを返すので、同じ変数を 2 度回すと 2 度目も最初から回る）。⚠ 要素の型はまだ静的に決まらない |
| `__getitem__(self, key)` | `obj[key]` |
| `__setitem__(mut self, key, val)` | `obj[key] = val` |
| `__contains__(self, x) -> bool` | `x in obj` / `x not in obj`（結果の真偽。`x` は仮引数の型と静的に照らす）。無ければ CPython と同じく `__iter__` で回して `==` で探す |
| `__call__(self, ..)` | `obj(..)` |
| `__neg__(self)` / `__invert__(self)` | `-obj` / `~obj` |
| `__abs__(self)` / `__round__(self, ..)` | `abs(obj)` / `round(obj, ..)` |
| `__int__(self) -> int` / `__float__(self) -> float` / `__complex__(self) -> complex` | `int(obj)` / `float(obj)` / `complex(obj)`。無ければ `__index__`（`complex` は `__float__`、`__index__` の順）。違う型の値を返せば `TypeError`（CPython と同じ・open_bugs.md の #184） |
| `__index__(self) -> int` | `hex(obj)` / `oct(obj)` / `bin(obj)` など、整数が要る所 |
| `__reversed__(self)` | `reversed(obj)` |
| `__add__(self, let other)` | `obj + other`（`__sub__` / `__mul__` / `__truediv__` / `__floordiv__` / `__mod__` / `__pow__` / `__and__` / `__or__` / `__xor__` / `__lshift__` / `__rshift__` も同じ） |
| `__radd__(self, let other)` | `other + obj` で左が答えないとき（反対側・下の「演算子メソッドの手順」。`__rsub__` など） |
| `__eq__` / `__ne__` / `__lt__` / `__gt__` / `__le__` / `__ge__` | 比較。`!=` は `__ne__` が無ければ `__eq__` の反対 |
| `__cast__[T](self) -> T` | `obj => T` と、`T` の `let` の仮引数へ渡したときの自動キャスト（[05_functions.md](05_functions.md) の「自動キャスト」） |
| `__freeze__(mut self)` | `freeze obj` 実行時 |
| `__get__(self, mut obj, owner)` | クラス側に置いた値を読んだとき（ディスクリプタ・上の節。クラスから読むと `obj` は `None`） |
| `__set__(self, mut obj, value)` | インスタンス経由で代入したとき（データディスクリプタ） |
| `__delete__(self, mut obj)` | 持っているとデータディスクリプタになる（⚠ Arrow のソースには `del` の構文が無い） |
| `__set_name__(mut self, owner, name)` | 名前を受け取る（CPython ではクラスを作るときに呼ばれる。Arrow では呼ぶ側が呼ぶ） |
| ⚠ `__setattr__` / `__delattr__` / `__getattr__` / `__getattribute__` | **Arrow のクラスでは定義できない**（パースのエラー）。属性の操作の上書きは Python のモジュール（`import[py]`）のクラスだけ（[10_imports.md](10_imports.md) の「`__setattr__` / `__delattr__`」「`__getattr__`」「`__getattribute__`」） |

### 演算子メソッドの手順

二項演算子は CPython と同じ手順で演算子メソッドを探します（python_builtins_plan.md のタスク 6-12）:

1. 右が左の真の派生（Python のクラスの継承）で反対側のメソッドを持てば、右を先に試す
2. 左の演算子メソッド（`a + b` なら `a.__add__(b)`）
3. それが無いか `NotImplemented` を返したら、右の反対側のメソッド（`b.__radd__(a)`）。比較は向きを入れ替えた名前（`a < b` の右は `b.__gt__(a)`）、`==` / `!=` は同じ名前。左と同じクラスなら呼ばない。左が組み込みの値（`2 * v`）でも試す
4. 全部駄目なら、`==` / `!=` は同一性、ほかは `TypeError`（`unsupported operand type(s) for +: 'Vec' and 'int'` / `'<' not supported between instances of ..`・CPython と同じ文言）

```ar
fn __mul__(self, k: Any) -> Any:
    if k is int:
        return Vec(self.x * k, self.y * k)
    return NotImplemented          # 答えない ⇒ 反対側を試す
fn __rmul__(self, k: Any) -> Any:  # 3 * v
    return self.__mul__(k)
```

- `__eq__` が無いクラスどうしの `==` は従来どおり中身で比べます（どちらの側にもメソッドが無いとき）。
- `str % x` は `str` の書式で、`x.__rmod__` は呼びません（CPython と同じ）。
- **対応するメソッドがどちらの側にも無い演算は静的なエラー**です（open_bugs.md の #184）。`A` に `__add__` が無ければ `a + 1` は `IncompatibleBinOp`、
  `a < a` は `IncompatibleComparison`、`-a` は `IncompatibleUnaryOp`、`a[0]` は `NotSubscriptable`、`for x in a` と `1 in a` は `NotIterable`、`a(1)` は
  `NotCallable`、`abs(a)` / `float(a)` / `max(a, a)` / `sorted([a])` は `MissingOperatorMethod`。trait・protocol の型の値は、宣言したメソッドで判定します。
  組み込みの `new_type`（`Path` / `Index` / `Size`）は演算を持たないので、先に元の型へ変えます（`(Path("a") => str) + "b"`）。以前はどれも実行時の `TypeError` でした。
  - ⚠ 反復（`for` / 内包表記 / `in` / `list(..)`）には `__iter__` が要ります。CPython と違い、`__getitem__` だけのクラスは反復できません。
  - `max` / `min` / `sorted` は `<` か `>` で比べるので、`__lt__` か `__gt__` のどちらかがあれば使えます。
  例題は `examples/classes/missing_operator_error.ar`。
- ⚠ メソッドがあるときの引数の型の検査は、左のメソッドの仮引数だけを見ます（右の反対側のメソッドは見ない）。例題は `examples/classes/reflected_operators.ar`。
- 式の静的な型は、呼ばれるメソッドの戻り値の注釈です（`fn __add__(..) -> Vec` なら `v + w` は `Vec`。単項の `-v`・比較も同じ）。左も右も
  メソッドを持ち、戻り値の型が違うときは決まりません。⚠ 以前はどれも型が付かず、`let n: str = v + w` が静的に止まりませんでした。

---

## メソッドの検索順序

`obj.m(..)` を呼び出すとき:

1. クラスのメソッド表（`methods`。trait のデフォルト実装は定義時に平坦化済み）を検索する
2. 無ければ、クラス変数に入ったクラスを呼ぶ形（`Outer.Inner()`）
3. それも無く、フィールド・`const`・`static mut` にその名前があれば、**属性として読んで（ディスクリプタを含む）
   その値を呼ぶ**（「属性に入れた関数を呼ぶ」）
4. 見つからなければ `AttributeError: '..' object has no method '..'`
