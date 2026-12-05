# 関数とジェネレータ

---

## 関数定義 (`fn`)

```ar
fn greet(let name: str) -> str:
    return "Hello, " + name

fn add(let a: int, let b: int) -> int:
    return a + b
```

`Stmt::FnDef { name, template_params, params, return_type, body, is_abstract, is_static, is_class_method, decorators, access }`

**パース**: `'fn' ident ['[' template_params ']'] '(' params ')' '->' type_expr ':' block`

### パラメータ

| 形式 | 意味 |
|---|---|
| `let name: Type` | 不変パラメータ (呼び出し元の値はコピーされない) |
| `mut name: Type` | 可変パラメータ (呼び出し元の `mut` 変数を参照共有) |
| `name: Type` | 修飾子なし (静的型エラー `MissingParamTypeAnn` を記録するが実行は可能) |
| `self` | メソッドの第1引数 (型アノテーション不要) |
| `mut self` | 可変レシーバ (インスタンスフィールドを変更するメソッド) |

```ar
fn scale(mut self, let factor: float) -> None:
    self.x *= factor
    self.y *= factor
```

### デフォルト値

```ar
fn connect(let host: str, let port: int = 8080) -> None:
    ...
```

デフォルト値を持つパラメータの**後ろ**にデフォルト値なしのパラメータを置くとパースエラー。

### 可変長パラメータ（`...` と `local::args`）

```ar
fn sum_all(let ...: int) -> int:
    mut result = 0
    if local::args is not None:
        for x in local::args:
            result += x
    return result

print(sum_all(... = 1, 2, 3))   # 6
```

`...` のパラメータは 1 つの関数に 1 つまで（2 つ目はパースエラー）。渡された値は `local::args`
（型は `Optional[list[T]]`）で読む。入れ子の関数からも外の関数の `local::args` を読める。

⚠ `local::` の名前空間にあるのは `local::args` だけ。ほかの名前（`local::calls` など）と、`...` の
パラメータを持たない関数の中の `local::args` は静的な誤り `UndefinedName`（known_bugs.md #22。以前は型検査を
通り、実行すると `VmForceError` で落ちていた）。`static mut` の変数は `calls` のように裸の名前で読む。

### 戻り値型アノテーション

戻り値型アノテーション (`-> Type`) が**ない**場合、静的型検査が  
`MissingReturnTypeAnn` エラーを報告します。  
`-> None` を明示することを推奨します。

---

## ジェネレータ定義 (`gen`)

```ar
gen count_up(let start: int, let end: int) -> int:
    mut i = start
    while i < end:
        yield i
        i += 1
```

`Stmt::GenDef { name, template_params, params, yield_type, body, access }`

`yield expr` でジェネレータから値を産出します。  
呼び出すと `Value::Generator` が返ります。  
`for` ループや `next()` で値を取り出します。

```ar
for val in count_up(0, 5):
    print(val)   # 0, 1, 2, 3, 4
```

**実装注意**: 現在の実装では `exec_generator` がジェネレータ本体を **一括実行** して  
すべての `yield` 値を収集してから `GeneratorState { values, index }` に格納します。  
本物の遅延評価 (コルーチン) とは異なります。

**`gen` 内の制約**:
- `return expr` は禁止 (パースエラー)
- `mut` パラメータは禁止 (パースエラー)

---

## オーバーロード

同じスコープ（同じブロック）に同名の関数を複数定義できます。別のブロック・ループの別の周で定義した同名の関数とはまとまりません。

```ar
fn process(let x: int) -> str:
    return "int: " + str(x)

fn process(let x: str) -> str:
    return "str: " + x

fn process(let x: int, let y: int) -> str:
    return "pair: " + str(x) + ", " + str(y)
```

**評価**: `Value::OverloadedFn(Vec<Rc<FnValue>>)` として格納されます。  
呼び出し時は `dispatch_overload` が引数の数と値の型（`x is T` と同じ照合: 組み込みの型・クラス・trait・protocol・`Union`。
容器は外側の種類だけ）を照合して、合う候補を選択します。

**見分けられること（静的な誤り `OverloadNotDistinguishable`）**: 組の候補どうしは、**引数の個数**か、**共通の値を持たない引数の型**で
見分けられなければなりません。ある実引数の並びが 2 つの候補の両方に合いうるなら、後の定義が誤りです（書いた順で先の候補が
選ばれ、後の候補はその実引数では呼ばれないため）。次はどれも誤りです。

- 仮引数の型が同じで、名前・`let` / `mut`・戻り値の型だけが違う
- 既定値で個数が重なる（`fn f(let x: int)` と `fn f(let x: int, let y: int = 0)`）
- 型が部分型で重なる（`fn f(let x: Sized)` と `fn f(let x: list[int])`・2 つの trait を両方実装するクラスがある trait どうし）
- 要素の型だけが違う容器（`list[int]` と `list[str]`。空のリストはどちらにも合い、実行時の照合は外側しか見ない）
- `Union` の片方が重なる（`Union[int, str]` と `str`）

`int` と `float`・別々のクラス・別の種類の容器（`list[int]` と `dict[str, int]`）は見分けられます。クラスのメソッドも同じ規則
（`self` は比べない）。フィールドから合成する `__init__` と利用者の `__init__` が重なるときも誤りです（利用者の `__init__` が既定値で
フィールドの `__init__` と同じ呼び出しを受けるなら、合成しません）。Python のスタブの `@overload` は Python の決まり（書いた順）です。

**静的型検査**: オーバーロードが存在する関数呼び出しでは、引数の数が合わなければ `NoMatchingOverload`、引数の型に合う候補が
無ければ `NoOverloadForArgTypes` が報告されます。

---

## テンプレート (ジェネリクス)

```ar
fn identity[T](let x: T) -> T:
    return x

fn first[T: Printable](let items: list[T]) -> T:
    items[0].print()
    return items[0]
```

`template_params: Vec<TemplateParam>` — 各パラメータは `name: constraints`  
複数の制約は `and` で結合: `[T: Printable and Comparable]`

**呼び出し**:

```ar
identity[int](42)
first[Vector](vec_list)
```

**実行** (`instantiate_template`):
1. テンプレートパラメータと型引数を照合して制約を検証
2. AST 内の型変数名を具体型名に置換 (`subst_*` ファミリの関数)
3. 置換済み `FnValue` を構築して実行

---

## 関数値とファーストクラス関数

```ar
fn square(let x: int) -> int:
    return x * x

let f = square          # Value::Function を変数にバインド
let result = f(5)       # 関数値を呼び出す

fn apply(let func: function[let int]->int, let x: int) -> int:
    return func(x)

apply(square, 10)
```

メソッドも値として取り出せます（`let add = c.add` は受け手 `c` を束縛した関数・
[06_classes_traits.md](06_classes_traits.md) の「メソッドを値として読む」）。組み込み関数の名前も値になります
（`map(repr, xs)` / `key=len`・[12_builtins.md](12_builtins.md)）。

### 関数の名前と docstring（`__name__` / `__qualname__` / `__doc__`）

関数の値は Python と同じ 3 つの属性を読めます（書き換えはできません）。

```ar
fn area(let w: int, let h: int) -> int:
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
- ⚠ VM に載らずツリーウォークで走る関数本体の中で定義した関数は、`__qualname__` が名前だけになります。

### 関数型アノテーション

| 記法 | 意味 |
|---|---|
| `function` | 型引数なし (任意のシグネチャ) |
| `function[let T]->R` | 型引数 (位置引数のみ) |
| `function{let name: T}->R` | 名前付き型引数 |
| `function[mut T]->R` | 可変引数 |

---

## クロージャとキャプチャ

```ar
fn make_multiplier(let n: int) -> function[let int]->int:
    fn multiply(let x: int) -> int:
        return x * n   # n をキャプチャ
    return multiply
```

クロージャの詳細は [02_variables.md](02_variables.md) の「クロージャとキャプチャ」を参照。

### 入れ子の関数の再帰（前方宣言は要らない）

入れ子の関数は自分の名前を呼べます（自己再帰）。**間に別の文を挟まずに続けて書いた** `fn` / `gen` の定義は
1 つの**組**になり、組の中では互いの名前を呼べます（相互再帰）。組は並びで決まるので、書き手は何も足しません
（`implementation_plans/name_scope_plan.md` のフェーズ 3）。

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
- ブロック（`if` / `for` / `block:` …）の中の定義の並びも同じ規則です（そのブロックの中で続けて書いたもの）。
- 再帰する入れ子の関数を返して外で呼んでも動きます（組の片方だけを返しても、もう片方を呼べる）。
- ⚠ 自分や組の相手を値として写さないので、関数どうしの参照の循環は作りません（呼び出すときに、自分は呼ばれている
  関数そのもの、相手は組から作って渡す）。
- 例題: `examples/basics/nested_fn_recursion.ar`（`_returned` / `_error`）

---

## デコレータ

```ar
@logger
fn compute(let x: int) -> int:
    return x * x

@memoize
@validate_input
fn process(let data: list[int]) -> list[int]:
    ...
```

デコレータは **上から下へ** パースされ、**下から上へ** (内側から) 適用されます。

⚠ `@` は**実行時**のクロージャ装飾子です。宣言そのものを展開時に書き換える `!装飾子`（メタ関数）は
[13_metafunctions.md](13_metafunctions.md) の「装飾子」を参照してください。

**実行** (`exec_fn_def` 内):
```
fn_value = FnValue(...)
for decorator in reversed(decorators):
    dec_val = eval(decorator)
    fn_value = apply_value_call(dec_val, fn_value)
```

**静的型検査**: デコレータが `function -> function` または `type -> type` でなければ  
`InvalidDecorator` エラーを報告します。

---

## 自動キャスト (`let` パラメータ)

`let` パラメータに型アノテーションがあり、渡された値のクラスが異なる場合、  
`__cast__[TypeName]` テンプレートメソッドが定義されていれば自動的に呼び出されます。

```ar
class Point:
    let x: float
    let y: float

    fn __cast__[Vec2D](let v: Vec2D) -> Self:
        return Self(v.x, v.y)

fn distance(let p: Point) -> float:
    return sqrt(p.x ** 2 + p.y ** 2)

let v = Vec2D(3.0, 4.0)
distance(v)   # 自動的に Point にキャスト
```

`mut` パラメータは自動キャストされません。

---

## 関数実行のフロー

`exec_fn_evaled` の処理:

1. デフォルト値を事前評価
2. `bind_args` で引数を仮引数にバインド (位置・キーワード・デフォルト)
3. `let` パラメータへの自動キャスト
4. グローバル以外のスコープを退避して新しいローカルスコープを構築
5. キャプチャ変数をスコープに展開
6. `self_val` があれば `self` をバインド
7. 関数本体を実行 (`exec_block`)
8. スコープを復元、`call_stack` を pop
9. 例外が伝播中であればトレースバックフレームを追加
10. `ExecResult::Return(v)` の場合は値 `v` を返す。なければ `Value::None`

---

## `static` メソッドと `class_method`

```ar
class MathHelper:
    static fn square(let x: int) -> int:
        return x * x

    class_method fn create(cls: type[Self]) -> Self:
        return cls()
```

- `static fn` — `self` を受け取らないクラス関連の関数。クラス名で呼び出します。
- `class_method fn` — 第1引数が `cls: type[Self]` (クラス自体)。  
  サブクラス対応のコンストラクタに使用します。

インスタンス経由で `static` メソッドを呼び出すと静的型エラー `StaticMethodOnInstance`。
⚠ Python のモジュール（`import[py]`）のクラスの静的メソッド・クラスメソッドは、CPython と同じくインスタンスからも
呼べます（known_bugs.md の #5・[09_imports.md](09_imports.md) の「`staticmethod` / `classmethod`」）。
