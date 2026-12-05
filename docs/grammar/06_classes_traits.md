# クラス・trait・new_type・enum

---

## クラス定義

```ar
class Point:
    mut x: float
    mut y: float

    fn distance(self) -> float:
        return sqrt(self.x ** 2 + self.y ** 2)
```

`Stmt::ClassDef { name, template_params, bases, decorators, body }`

**パース**: `['@' decorator]* 'class' ident ['[' template_params ']'] ['(' bases ')'] ':' class_body`

Arrow のクラスは**クラス継承をサポートしません**。  
代わりに trait を使います。

### クラスの実行時表現

クラス定義を実行すると `ClassValue` が生成されます:

```rust
pub struct ClassValue {
    pub name:       String,
    pub class_id:   u32,          // 宣言時に alloc_class_id() で発行した一意 ID
    pub is_exception: bool,       // 組み込みの例外クラス（make_error_class 経由）なら true
    pub field_index: HashMap<String, usize>,  // フィールド名 → Vec インデックス
    pub field_count: usize,       // フィールドスロット総数
    // ... methods, field_defaults, class_vars, static_vars 等
}
```

`class_id` はインスタンスの `InstanceData.class_id` にコピーされ、コンパイル済みコードからの  
型判定・フィールド GEP（オフセット計算）に使用されます。  
詳細なメモリレイアウトは [02_variables.md](02_variables.md) の「インスタンスのメモリ表現」を参照してください。

---

## フィールド宣言

```ar
class Config:
    mut timeout: int         # 可変インスタンスフィールド
    let name: str            # 不変インスタンスフィールド
    const DEFAULT_PORT = 8080  # クラス変数 (全インスタンス共有)
    static mut call_count = 0  # 静的可変クラス変数
```

`Stmt::Field { name, kind: FieldKind, type_ann, default, access }`

| フィールド種別 | キーワード | 意味 |
|---|---|---|
| `FieldKind::Mut` | `mut` | 可変インスタンス変数。`__init__` 後も再代入可能 |
| `FieldKind::Let` | `let` | 不変インスタンス変数。`__init__` 内でのみ代入可能。**中身も書き換えられない**（下の「`let` フィールドの中身」） |
| `FieldKind::Const` | `const` | クラス変数。全インスタンスで共有。代入不可（静的エラー `AssignToConst`） |
| `FieldKind::StaticMut` | `static mut` | 可変クラス変数。全インスタンスで共有 |

**`let` フィールドの中身**も不変（embedded_let_plan.md D-1・2026-12-03）: 根の変数が `mut` でも、`let` フィールドの先の
代入（`p.a.x = ..`・`p.items[0] = ..`・複合代入）と書き換えるメソッド（`p.items.append(..)`・`mut self` のメソッド
`p.a.bump()`）は静的エラー `cannot modify the contents of immutable field 'a' of class 'P'`（`ModifyLetField`）、`mut` の
仮引数に渡すのは `CallMutParamWithImmutableArg`。メソッドの中（`self.a.x = ..`）と、`__init__` の中で最初に代入した後も同じ。
読む・写しを作る（`mut w = p.a`）・`let` の仮引数に渡すのは通る（`gate/lang/classes/let_field_contents.ar`）。
⚠ 実行時はまだ見ない（`Any` を通した書き換えは通る・embedded_let_plan.md 3-2）。

**`const` は値ごと不変**（クラス・trait・enum のメンバー・モジュールの `const` のどれでも同じ）。
書き換えられるかは**型ではなく属性**（`const` / `let` / `mut`）で決まる
（import したモジュールのグローバル変数は `09_imports.md` の「グローバル変数の型と属性」）:

- **代入**: クラス名経由（`Counter.LIMIT = 5`）・インスタンス経由（`c.LIMIT = 5`）・
  `__init__` の中の `self.LIMIT = 5`・複合代入・trait の `const`・モジュールの `const`（`m.K = 5`）の
  どれでも静的エラー `cannot assign to const 'Counter.LIMIT'`（`AssignToConst`）。enum のメンバーも
  暗黙に `const` で、同じ規則で弾かれる（`Color.Red = ..`）
- **中身の書き換え**: `const` の要素・フィールド・書き換えるメソッド（`Counter.NAMES[0] = ..` /
  `c.NAMES.append(..)` / `c.ORIGIN.x = ..` / メソッドの中の `self.NAMES.append(..)` / `m.NAMES[0] = ..`）も
  静的エラー `cannot modify the contents of const 'Counter.NAMES'`（`ModifyConst`）。経路のどこに
  `const` があっても同じで、根の変数が `mut` でも書き換えられない。`mut` の仮引数にも渡せない
- 読む・写しを作る（`mut copy = Counter.NAMES` の後の `copy.append(..)`）・`let` の仮引数に渡すのは通る
- `static mut` はどの経路でも代入でき、中身も書き換えられる（`Counter.items.append(..)`）

**初期値ルール**:
- `const` フィールド → 初期値必須
- `mut`/`let` フィールド → 初期値禁止 (静的型エラー `FieldDefaultNotAllowed`)。  
  初期値が必要な場合は `__init__` で設定するか、デフォルト `__init__` に引数デフォルト値を渡します。

**メンバーは裸の名前では読めない**（`implementation_plans/name_scope_plan.md` の 1-3）。フィールド・`const`・`static mut`・
メソッドは変数ではないので、メソッドの中でもクラスの本体でも `self.x`（インスタンスのメンバー）か `C.K`（`const` /
`static mut`）と書く。裸の名前で読む・書くと静的エラー
`name 'font' is not defined ('font' is a member of 'C'; write `self.font`)`（`BareClassMember`。実行時なら `NameError`）。
クラスの本体の `const B = A + 1` も同じ（`C.A` と書く）。

- 同じ理由で、メンバーと**同じ名前のローカル・引数・最上位の変数はメンバーとぶつからない**
  （メソッドの中の `let font = ..` は通る。裸の `font` はそのローカル・引数・最上位の変数を指す）。
  ⚠ 以前は型検査がメンバーをクラスのスコープの変数として扱っていたので、メソッドの中の裸の `font` が
  フィールドの型の変数として通り、`let font = ..` は再宣言の誤りになっていた（参照実装の `impl_python` は今も後者）。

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
    # 自動生成: fn __init__(mut self, let x: float, let y: float, let z: float) -> None:
    #               self.x = x; self.y = y; self.z = z

let v = Vec3(1.0, 2.0, 3.0)
```

**自動 `__init__` の生成ルール**:
1. `mut`/`let` フィールドを宣言順に引数として追加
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

---

## アクセス制御

クラス本体は `public:` / `private:` / `protected:` セクションで区切られます。  
セクション宣言がない場合のデフォルトは `public`。

```ar
class BankAccount:
    public:
        let owner: str
        fn deposit(mut self, let amount: float) -> None:
            self.balance += amount

    private:
        mut balance: float = 0.0
        fn _validate(self) -> bool:
            return self.balance >= 0.0

    protected:
        fn _internal_transfer(mut self, let amount: float) -> None:
            self.balance -= amount
```

| アクセス修飾子 | 参照可能な場所 |
|---|---|
| `public` (デフォルト) | どこからでも |
| `private` | 同じクラスのメソッド内のみ |
| `protected` | 同じクラスまたは継承した trait を実装したクラス |

**検査**: 書いたアクセス（`obj.x`・`obj.m()`）は型検査が確かめます（違反は静的な誤り）。実行時に見るのは、名前を文字列で
渡す `getattr` / `hasattr` / `setattr` だけです。今走っている関数のクラスの文脈（メソッドは受け手のクラス、メソッドの中で
定義した関数は定義したときのクラス、静的メソッドはクラス経由で呼んだクラス）と `field_access`/`method_access` マップを照合し、
違反は `AccessError` を送出します。

---

## trait 定義

```ar
trait Printable:
    fn print(self) -> None: ...   # 抽象メソッド

trait Comparable:
    fn compare(self, let other: Self) -> int: ...   # 抽象メソッド
    
    fn less_than(self, let other: Self) -> bool:  # デフォルト実装
        return self.compare(other) < 0
```

`Stmt::TraitDef { name, template_params, body }`

**特徴**:
- `...` (Ellipsis) ボディが抽象メソッド (`is_abstract: true`)
- デフォルト実装を持つメソッドも定義可能
- 全メソッドに戻り値型アノテーションが必須 (パースエラー)
- 全非仮想メソッドのパラメータに型アノテーションが必須

### trait の実装

```ar
class Temperature(Comparable):
    let value: float

    fn compare(self, let other: Self) -> int:
        if self.value < other.value:
            block_return -1
        elif self.value > other.value:
            block_return 1
        else:
            block_return 0
```

`class ClassName(Trait1, Trait2):` の構文で実装します。  
`bases` に trait 名が列挙されます。

### Self 型

trait メソッド内の `Self` は、そのメソッドを実装したクラスの型を表します。

```ar
trait Builder:
    fn set_name(mut self, let name: str) -> Self: ...
    fn build(self) -> Self: ...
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
    fn resize(self, factor: float) -> None:
        ...
```

`Stmt::ProtocolDef { name, template_params, body }`

**パース**: `'protocol' ident ['[' type_params ']'] ':' class_body`（型引数は「総称の protocol」の節）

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
引数の名前と数は同じでなければならない。フィールドは読みも書きもできるので、型が同じでなければならない。
⚠ 以前はメソッドの型も完全に同じでなければならなかった。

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
CPython の組み込みの型と同じ特殊メソッドを持つとして照合する（表は `src/type_check/builtin_members.rs` の `members_of` の 1 つだけ）。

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
- 実行時の `x is P` も同じ表で見る。CPython の物は CPython 3.12 の `isinstance(x, Protocol)` と同じく属性を静的に引く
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
    fn __init__(self, n: str) -> None: ...
    # print_info メソッドがない

let d = Dog("Rex")
let p: Printable = d  # StaticTypeError: type 'Dog' does not satisfy protocol 'Printable': missing method `print_info`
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
- 型テストは素の名前だけ（`x is Holder`・メンバーの有無を見る）。`x is Holder[int]` は静的な誤り（型引数は実行時に確かめられない・
  CPython の `isinstance` と同じ）。

### 組み込みの protocol

CPython の `typing` / `collections.abc` と同じ名前の protocol を、import せずに注釈へ書ける（pandas_import_plan.md の 6-7・
宣言は `src/built_in_stab/builtins.ars`・`examples/typing/builtin_protocols.ar`・`_error`）。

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
  要求に無い操作は誤り（`Sized` の値は回せず、添字も取れない）。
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
CPython の物は `inspect.getattr_static`）。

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
    fn print_info(self) -> None: ...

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
詳細は [08_type_system.md](08_type_system.md) を参照してください。

```ar
trait Flyable:
    fn fly(self) -> str: ...

trait Swimmable:
    fn swim(self) -> str: ...

class Duck(Flyable, Swimmable):
    let name: str
    fn __init__(mut self, n: str) -> None: self.name = n
    fn fly(self) -> str: return self.name + " flies"
    fn swim(self) -> str: return self.name + " swims"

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

    fn push(mut self, let item: T) -> None:
        self.items.append(item)

    fn pop(mut self) -> T:
        return self.items.pop()
```

**使用**:

```ar
let int_stack = Stack[int]()
int_stack.push(1)
int_stack.push(2)
let top = int_stack.pop()   # 2
```

**実行** (`instantiate_template_class`):
1. 型引数でテンプレートパラメータを置換した AST を構築
2. 置換済みボディで `ClassDef` を実行して `ClassValue` を生成

---

## `new_type` 宣言

```ar
new_type Celsius: float
new_type UserId: int
new_type AdminId: UserId
```

`Stmt::NewTypeDef { name, original }`

**動作**: `original` の型定義をコピーして `name` という別名で登録します。

```ar
let temp = Celsius(36.5)   # コンストラクタで作成
let id: UserId = UserId(42)

# Celsius と float は構造的に同一だが型名が違うため演算不可
# temp + 1.0   # TypeError: Celsius と float の演算
```

**親の型の所へ入れる**（`implementation_plans/object_memory_plan.md` D-17・2-9）: `new_type` は、メンバーとデータの並びが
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

- 子の型の所へ親の値は入れられません（`let c: Celsius = 1.0` は静的な誤り）。基の型が違う所（`let i: int = temp`）も誤り。
- 呼び出し元と値を共有する `mut` 仮引数へは渡せません（値の部分を渡すと、呼ばれた側の書き換えが元の値に届かないため）。
- `new_type` の容器（`list[Celsius]`）は `list[float]` の所へは入れられません（入れるのは要素の値ごと）。
- 注釈の無い束縛（`let t = temp`）・`new_type` 自身の所・`list[Any]` では `new_type` のままです。
- 組み込みの `new_type`（`Path` / `Index` / `Size` / `pointer`）と、根が具体化したテンプレート（`new_type B: Box[int]`）は対象外です。

**`Self` 型との組み合わせ**:

```ar
class Meters:
    let value: float

    fn add(self, let other: Self) -> Self:   # Meters + Meters → Meters
        return Self(self.value + other.value)

new_type Kilometers: Meters
# Kilometers.add は Kilometers + Kilometers → Kilometers になる
```

`new_type` 変数への再代入はパースエラー。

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

`Stmt::EnumDef { name, variants: Vec<(String, Option<Expr>)> }`

**実行**:
1. メンバーのクラスを作る。名前は enum と同じ `Color` で、`value: int` フィールドを 1 つ持つ（`build_enum_classes`）
2. `Color` クラスを作成し、各バリアント（メンバーのクラスのインスタンス）を `const` フィールドとして設定
3. 値は `0` から自動採番 (明示値がない場合)

**型**: メンバー（`Color.Red`）の型は **enum 型 `Color` そのもの**。`let c: Color = Color.Red`・
`c == Color.Red`・`c is Color`・`c mustbe Color`・`Color` 型の引数やフィールドがそのまま書ける。

- メンバーは型の値（`Color.Red`）からだけ、`value` はメンバー（`Color` 型の値）からだけ引ける。
  `c.Red` と `Color.value` は静的エラー
- 別の enum のメンバーとは比較も代入もできない（`Color.Red == Shape.Square` は静的エラー）
- メンバーは**値**で、変数ではない。メンバーは**暗黙に `const`** で、メンバーへの代入
  （`Color.Red = Color.Green` / `Color.Red += 1`）はクラスの `const` と同じ `AssignToConst`、
  メンバーの中身の書き換え（`Color.Red.value = 5`）は `ModifyConst`。変数に入れた写しの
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

## インスタンス化の流れ

`instantiate(class_val, evaled_args)`:

1. `class_val.field_defaults` の初期値を評価してフィールドマップを構築
2. 初期 `flags` を計算（`is_exception` → `INST_IS_EXCEPTION`、`new_type_base.is_some()` → `INST_IS_NEW_TYPE`）
3. `InstanceData { class_id, flags, class, fields }` を `Rc<RefCell<...>>` で生成
4. 組み込みの例外の階層のクラスなら、作るときの位置引数を `args` に、CPython の `str(e)` を `message` に入れる
   （[07_exceptions.md](07_exceptions.md) の「組み込みの例外を作る・表示する」）
5. `__init__` メソッドを検索してバインド
6. `exec_fn_evaled` で `__init__` を実行
7. `Value::Instance(...)` を返す

`class_id` は `ClassValue.class_id` から引き継がれます（`alloc_class_id()` で宣言時に発行済み）。

---

## メソッドを値として読む（束縛メソッド）

`obj.method` を呼ばずに値として読むと、**受け手（`self`）を束縛した関数**になります（CPython の束縛メソッドと同じ）。

```ar
mut c = Counter(1)
let add = c.add                      # 受け手 c を束縛した関数
print(add(10))                       # c.add(10) と同じ
print(list(map(c.add, [1, 2])))      # コールバックにも渡せる（sorted(key=obj.m) / シグナルの on も）
print(c.get == c.get)                # True（同じ受け手の同じメソッドは等しい）
```

- 呼ぶと `obj.method(..)` と**同じ実体が同じ判定で**走ります（オーバーロードの選択・ネイティブのメソッドも）。
- **受け手の不変は呼ぶ時点で**見ます: `let c` / `freeze` した受け手の `mut self` のメソッドは、束縛はできますが
  呼ぶと `TypeError: cannot call mutable method '..' on immutable instance of '..'`（直接呼ぶのと同じ）。
  束縛した関数の値が不変（`let add = ..`）であることと、それが受け手を書き換えることは別の話です。
- アクセス制御は**読んだ時点で**見ます（クラスの中で `self._key` を取り出してコールバックに渡せば、外で呼ばれても通る）。
- 表示は `<bound method Counter.add of <Counter object at 0x..>>`。シグナルの `off` も同じ照合で外れます。
- クラスから読む `C.method` は従来どおり束縛しない関数です（`C.method(obj, ..)` で呼ぶ）。
- `gen` メソッドも読めます（呼ぶとジェネレータ）。組み込みの値のメソッドも読めます（`push = out.append` /
  `"s".upper` / `d.items` / `seen.add`。同じ値を書き換えます）。読める名前は `type_check/names.rs` の
  `BUILTIN_VALUE_METHODS`（`complex` の `real` などは読めません）。表示は `<built-in method append of list object at 0x..>`。
- **型**: `c.add` は `self` を除いたシグネチャの関数型（`function{let k: int}->int`）で、引数・戻り値を静的に検査します
  （多重定義・可変長のメソッドは型引数なしの `function`）。⚠ 異なる関数型どうしの `==` は静的な誤りです。
- **不変の受け手**: 型検査は「不変の受け手を書き換える」印を関数型に付け、**呼んだ行**を
  `cannot call 'add' on 'c' — it is immutable`（`c.add(1)` と同じ誤り）にします。束縛した行は誤りにしません。
  型検査が追えない渡し方（関数の引数に渡して中で呼ぶ）でも、インスタンスは実行時に止まります。⚠ list / dict / set は
  実行時の不変の印を持たないので、そこは止まりません。
- 実装: `FnValue::bound`（`BoundMethod { receiver, target }`・`target` は `Methods` / `Gen` / `Builtin`）。呼ぶと
  `exec_fn_evaled` の入口で `call_bound_method` へ回ります（`Value` に種類は足していません）。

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
  `'int' is not callable`（値を呼ぶのと同じ誤り）。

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
  メンバーの宣言型（ディスクリプタのクラス）と照合します（[08_type_system.md](08_type_system.md) の「属性の型」）。
  `const` に置いたデータディスクリプタへの代入は `__set__` を呼ぶので不変の誤りにはなりません。
  ```ar
  t.fahrenheit = "hot"      # StaticTypeError: field 'fahrenheit' of class 'Thermo' is declared 'float' but got 'str'
  ```
- 複合代入 `t.fahrenheit += 18.0` は `__get__` で読んで `__set__` で書きます。
- ⚠ `obj` を書き換える `__set__` / `__get__` は仮引数を `mut obj` にしてください（`let` の仮引数は `mut` の実引数を写すので、
  書き換えが元に届かない呼び方があります）。
- ⚠ `__get__` が `self` を返すとき（クラスから読んだら自分自身を返す形）は `mut self` にしてください。`self` のままだと
  `return self` は写しを返します（Arrow の値の規則）。組み込みの `property` はそうしています。
- ⚠ インスタンスのフィールド（`mut f: D`）に入れた値はディスクリプタとして働きません（CPython と同じ）。
- ⚠ Arrow のソースに `del obj.x` の構文はありません。`__delete__` を呼ぶのは Python のモジュール（`import[py]`）の
  `del obj.x` です（[09_imports.md](09_imports.md) の「`del`」）。
- 実装: `eval/attrs.rs` の `get_attr_val` / `attr_assign_evaled` / `set_attr_val`（3 つの入口だけ）。型検査は
  `TypeChecker::class_descriptor`。例題は `examples/classes/descriptor.ar`（CPython と同じ出力）・`descriptor_error.ar`。

---

## 組み込みの `property`

CPython 3.12 の `property` と同じ振る舞いのクラスです（データディスクリプタ）。Python のクラスの `@property` は
CPython の `property` です（[09_imports.md](09_imports.md) の「Python モジュール」）。

| 書き方 | 働き |
|---|---|
| `property(fget=None, fset=None, fdel=None, doc=None)` | 作る。欄 `fget` / `fset` / `fdel` / `__doc__` で読める |
| `p.getter(f)` / `p.setter(f)` / `p.deleter(f)` | その関数だけを差し替えた**新しい** property を返す（名前も写す） |
| `p.__set_name__(owner, name)` | 誤りの文言に使う名前を入れる（CPython ではクラスを作るときに呼ばれる） |
| `obj.x` / `obj.x = v` | `fget(obj)` / `fset(obj, v)`。無ければ CPython と同じ `AttributeError` |
| `C.x` | property そのもの（`C.x is C.x` は真・`type(C.x).__name__` は `property`） |

誤りの文言は CPython と同じです:

```text
AttributeError: property 'value' of 'ReadOnly' object has no setter
AttributeError: property of 'ReadOnly' object has no getter      # 名前を入れていない property
```

- `fget` などには束縛しない関数（`C.get_x`。呼ぶと `self` に `obj` が入る）も普通の関数も渡せます。
- ⚠ `property(..)` の値そのものの型は `Any` です（`property[T]` のような型は付けていません）。Arrow のクラスで型を付けたいときは、
  型を付けたディスクリプタのクラス（上の節）を書いてください。Python のクラスの `@property` は、getter の戻り値の注釈
  （`def x(self) -> float`）が Arrow から読んだ値の型になります（[09_imports.md](09_imports.md)・タスク 6-8）。
- ⚠ Arrow で書いたクラスで（`eval/py_builtins.rs` の `PY_PROPERTY_SRC`）、名前 `property` を初めて引いたときに組み立てます。
  CPython 3.12 の property は `__name__` を持たないので、名前は外から読めない欄に置いています。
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
| `__format__(self, spec: str) -> str` | `format(obj, spec)` / `f"{obj:spec}"` / `f"{obj}"`（空の指定）/ `"{:spec}".format(obj)`。無ければ空の指定のときだけ `str(obj)`（[12_builtins.md](12_builtins.md) の「`format`」） |
| `__len__(self)` | `len(obj)` |
| `__iter__(self)` | `for x in obj` (gen メソッド) |
| `__next__(self)` | イテレータの次要素取得 |
| `__getitem__(self, let key)` | `obj[key]` |
| `__setitem__(mut self, let key, let val)` | `obj[key] = val` |
| `__add__(self, let other)` | `obj + other`（`__sub__` / `__mul__` / `__truediv__` / `__floordiv__` / `__mod__` / `__pow__` / `__and__` / `__or__` / `__xor__` / `__lshift__` / `__rshift__` も同じ） |
| `__radd__(self, let other)` | `other + obj` で左が答えないとき（反対側・下の「演算子メソッドの手順」。`__rsub__` など） |
| `__eq__` / `__ne__` / `__lt__` / `__gt__` / `__le__` / `__ge__` | 比較。`!=` は `__ne__` が無ければ `__eq__` の反対 |
| `__cast__[T](let other: T)` | 自動キャスト |
| `__freeze__(mut self)` | `freeze obj` 実行時 |
| `__get__(self, mut obj, owner)` | クラス側に置いた値を読んだとき（ディスクリプタ・上の節。クラスから読むと `obj` は `None`） |
| `__set__(self, mut obj, value)` | インスタンス経由で代入したとき（データディスクリプタ） |
| `__delete__(self, mut obj)` | 持っているとデータディスクリプタになる（⚠ Arrow のソースには `del` の構文が無い） |
| `__set_name__(mut self, owner, name)` | 名前を受け取る（CPython ではクラスを作るときに呼ばれる。Arrow では呼ぶ側が呼ぶ） |
| ⚠ `__setattr__` / `__delattr__` / `__getattr__` / `__getattribute__` | **Arrow のクラスでは定義できない**（パースの誤り）。属性の操作の上書きは Python のモジュール（`import[py]`）のクラスだけ（[09_imports.md](09_imports.md) の「`__setattr__` / `__delattr__`」「`__getattr__`」「`__getattribute__`」） |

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
- ⚠ 静的な検査は左のメソッドの仮引数だけを見ます（右の反対側のメソッドは見ない）。例題は `examples/classes/reflected_operators.ar`。

---

## メソッドの検索順序

`obj.m(..)` を呼び出すとき:

1. クラスのメソッド表（`methods`。trait のデフォルト実装は定義時に平坦化済み）を検索する
2. 無ければ、クラス変数に入ったクラスを呼ぶ形（`Outer.Inner()`）
3. それも無く、フィールド・`const`・`static mut` にその名前があれば、**属性として読んで（ディスクリプタを含む）
   その値を呼ぶ**（「属性に入れた関数を呼ぶ」）
4. 見つからなければ `AttributeError: '..' object has no method '..'`
