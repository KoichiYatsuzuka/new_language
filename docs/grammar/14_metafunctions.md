# メタ関数（コンパイル時の展開）

**メタ関数**は、プログラムを実行する前（**展開時**）に走り、クラス・関数・メンバー・変数の宣言などの
**コードを生成して差し込む**関数です。Python のデコレータやクラスの生成で行うことを、実行時ではなく
展開時に済ませます。

```ar
meta make_getter(name: str, value: int) -> None:
    quote code:
        fn <! "get_" + name !>() -> int:
            return <! value !>

make_getter("answer", 42)     # ← ここに `fn get_answer() -> int: return 42` が置かれる
print(get_answer())           # 42
```

- 展開が終わるとメタ関数は AST から消え、残るのは**置かれた普通のコード**だけです。置かれたコードは
  手で書いたコードと同じく型検査・実行・部分コンパイルされます。⇒ **実行時の費用はありません。**
- 「マクロ」とは呼びません（他言語の機構を指すときだけ使う）。

| 構文 | 意味 | 節 |
|---|---|---|
| `meta f(..) -> None:` | 配置メタ関数（呼んだ位置にコードを置く） | [1](#1-メタ関数の-2-種類) |
| `pre f(..) -> 型:` | 純粋メタ関数（`Code` などの値を返す） | [1](#1-メタ関数の-2-種類) |
| `code:` | コードの断片（`Code` 型の値）を作るブロック | [2](#2-code-型と-code-ブロック) |
| `quote 式` | `Code` を呼んだ位置へ置き、関数を抜ける | [3](#3-quote) |
| `<! 式 !>` | 展開時の値を `code:` の中へ差し込む（スプライス） | [4](#4-スプライス--) |
| `reflect(対象)` | 宣言のメタ情報（`meta_class` など）。import した宣言にも使える | [5](#5-メタ情報-reflect) |
| `@装飾子` / `@装飾子(引数)` | 配置メタ関数を宣言に適用する | [7](#7-装飾子-装飾子名) |
| `@[a, b]` | 2 つ以上の装飾子を、同じ宣言に同時に適用する | [7.4](#74-2-つ以上の装飾子順次適用と同時適用) |

`meta` / `pre` / `reflect` は予約語ではありません。`meta f(` のように文の先頭で名前と `(` が続くときだけ定義の語になり、ほかの所では変数や
メンバーの名前に使えます（`reflect` は [5](#5-メタ情報-reflect)）。

すぐに使える装飾子として、`std_lib.class_tools` に `@delegate` と `@default_constructor` があります（[7.5](#75-付属の装飾子std_libclass_tools)）。

⚠ 2026-12-30 より前の書き方（`exprconst` / `^対象` / `!装飾子`）は `ParseError` です。エラーの文が新しい書き方を示します
（`examples/basics/metafn_old_syntax_error.ar` に対応の一覧）。

---

## 0. 展開はいつ走るか

```
.ar → 字句解析 → 構文解析（import もここで読む）
    → メタ関数の本体と、メタ関数を使う所の型検査（1 節）
    → 展開（メタ関数・その @装飾子・テンプレートの具体化）
    → 型検査と名前の解決 → 実行（VM / コンパイル済みコード）
```

- 展開は**構文解析の後・プログラムの型検査の前**に、ファイルの**先頭から順に 1 回だけ**歩きます（[8](#8-展開の順序と見えるもの)）。
- メタ関数の本体は、通常の VM で走ります（展開のための別の評価器はありません）。ただし使える組み込みは
  決定的なものに限られます（[8.3](#83-展開時に使える組み込み)）。
- 展開中のエラーは `MetaError`（段階は `expand`）で、実行を始める前に止まります。
- VS Code 拡張も同じ展開をしてから型検査します（表示される型と診断は CLI と同じ）。

---

## 1. メタ関数の 2 種類

```ar
pre  名前(仮引数...) -> 型:     # 純粋メタ関数。`return` で値を返す
meta 名前(仮引数...) -> None:   # 配置メタ関数。`quote` で呼んだ位置へ置く
```

| | 純粋（`pre`） | 配置（`meta`） |
|---|---|---|
| 結果 | 値を `return` する | `quote` で呼び出し位置へ置く |
| 戻り値の型 | `Code` か、展開のときに使うほかの型（`str`・`list[str]` など） | 常に `None`（値を返さないことの表明） |
| `return 値` | 使う | 書けない（静的なエラー） |
| `quote` | 書けない（`ParseError`） | 使う |
| 装飾子にする | **不可** | 可（[7](#7-装飾子-装飾子名)） |
| 通常のコードから呼ぶ | **不可**（値を持ち出せない） | **可**（最上位の文としてだけ） |
| メタ関数から呼ぶ | 可 | **不可**（置き先が無い） |

```ar
# 純粋メタ関数: Code を組み立てて返す部品
pre call_of(fn_name: str) -> Code:
    let frag = code:
        print(<! fn_name !>())
    return frag

fn hello() -> str:
    return "hello"

# 配置メタ関数: 純粋メタ関数の結果をそのまま置く
meta say(fn_name: str) -> None:
    quote call_of(fn_name)

say("hello")      # print(hello()) が置かれる → hello
```

**定義の制約**

- メタ関数は**モジュールの最上位にだけ**定義できます。
- テンプレート型パラメータ（`meta f[T]()`）は持てません（`ParseError`。展開はテンプレートの具体化より
  前に走るため。型は型の値として引数で渡す・[6](#6-型の値)）。
- 配置メタ関数が `quote` に到達せずに抜けたら `MetaError`。何も置かないときは空の `Code` を `quote` します
  （[2](#2-code-型と-code-ブロック)）。
- メタ関数の中に関数（`fn` / `gen`・メタ関数）は定義できません（`ParseError`）。共通の処理は、最上位の `pre` に書いて呼びます。
  `code:` の中の `fn` は置くコードなので、書けます。
- メタ関数の**仮引数の型は必須**です（無ければ静的なエラー）。装飾子の対象は `m: meta_class` のように種別を書きます。戻り値の型は
  省略できます。

**本体の型検査**

メタ関数の本体は、展開を始める**前**に、普通の関数と同じ規則で検査します。呼ばれないメタ関数と、import したモジュールのメタ関数も
見ます。誤りは静的なエラー（`StaticTypeError`）で、1 つでもあれば展開しません。

```ar
meta sized(m: meta_class) -> None:
    let n: str = m.fields        # StaticTypeError: 'n' is declared 'str' but initialized with 'list[meta_member]'
    quote m.code().indnt()       # StaticTypeError: 'Code' has no member 'indnt'
```

- 射影は、仮引数の種別（`m: meta_class`）にその名前があるかと、値の型まで見ます。
- `quote` の値は `Code`、`<! !>` の値は [4](#4-スプライス--) の表の型でなければなりません。`.type` / `.return_type`（`Option[type]`）の
  ように差し込める型を含む `Union` は通し、`None` だったときは展開のときに `MetaError` にします。
- 戻り値は、書いた型と照らします。純粋メタ関数は、ほかのメタ関数を手伝うために `Code` でない値（`list[str]` など）を返すこともできます。
- **使う側**も、メタ関数のシグネチャと照らします: 配置メタ関数の呼び出しの実引数（個数と型）と、装飾子を付けた宣言の種別
  （`m: meta_class` の装飾子は `fn` に付けられない）。import したモジュールのメタ関数（`gm.greet(2)` / `@gm.tagged`）も同じです。
- `quote` で置いたメタ関数の本体・呼び出し・装飾子は、展開のときに同じ規則で確かめます（合わなければ `MetaError`）。

---

## 2. `Code` 型と `code:` ブロック

`code:` ブロックは、中身を**コードの断片**として持つ `Code` 型の値を作ります。

```ar
let body = code:
    print("inside")
```

- 中身は**その場ではパースしません**（行ごとに字句だけを持つ）。⇒ `if cond:` のような**本体の無い断片**も
  作れます。1 つのコードとしてパースするのは、`quote` で置くときの 1 回だけです。
- どう続けても正しくならない行は、メタ関数を呼ばなくても静的なエラー（`StaticTypeError`）です。

  ```ar
  meta broken(m: meta_class) -> None:
      quote code:
          let = 3                    # StaticTypeError: this line of `code:` cannot become valid code: ..
          let <! m.name !> = = 3     # 差し込みの後ろも見る
  ```

  途中までの行（`if x:`・仮引数の並び `let a: int, let b: int`・`+ 1`）は誤りにしません。`quote` に直接渡した `code:` の行だけは
  そのまま 1 行になるので、行の終わりまで見ます（`let x =` は誤り）。1 行の `Code` のように何が入るか分からない差し込みの後ろ、
  `import` / `alias` の行、クラスの基底、行と行の並び（本体の無い `if` など）は、置くときに確かめます。
- **括弧の対応だけはその場で確かめます**（メタ関数を呼ばなくても `ParseError`）。`( )` / `[ ]` / `{ }` は、開いた `code:` の
  中で閉じます。括弧の中では改行が行の終わりにならないので、続きを別の断片に書いてつなぐことはできません。
- **空の `Code`** は、`code:` の次の行をインデントせずに書いて作ります。

  ```ar
  meta nothing() -> None:
      let empty = code:
      quote empty          # 何も置かない
  ```

- `code:` の中に `code:` は書けません（`ParseError`）。
- `code:` を書けるのはメタ関数の中だけ、`Code` の値もメタ関数の外へは持ち出せません（`ParseError`）。

**`Code` の演算**

| 演算 | 意味 |
|---|---|
| `a + b` | 行をつなぐ（インデントはそれぞれの断片の先頭からの相対のまま） |
| `c.indent()` / `c.dedent()` | 全行を 1 段ずらす。**0 段より左へ出る行ができる `.dedent()` は `MetaError`** |
| `for line in c:` | 1 行ずつ取り出す（各要素は 1 行の `Code`） |
| `c.replace_name(名前, by)` | 名前（`str`）を、1 行の `Code` の `by` に置き換える。属性の名前（`x.名前`）と名前つき引数の名前（`f(名前=1)`）は変えない |
| `m.code()` | 宣言の**元のコード**（[5.3](#53-メソッド)） |

`.indent()` はメソッドなので `+` より強く結合します（`a + b.indent()` は `a + (b.indent())`）。

```ar
meta guarded(flag: bool) -> None:
    let head = code:
        if <! flag !>:
    let body = code:
        print("inside")
    quote head + body.indent()     # if True: / print("inside") が置かれる

guarded(True)                      # inside
```

---

## 3. `quote`

`quote <Code 型の式>` は、`Code` をパースして**呼び出し位置へ置き**、**関数を抜けます**。

- 置いたコードの読み方は**置き先**で決まります。最上位なら文、クラス本体ならメンバー
  （`mut x: int` はクラス本体ではフィールド宣言、最上位では初期値の無い変数宣言でエラー）。
- 何度も使う断片は、`pre` で作って `quote` に渡します。

  ```ar
  pre line_of(n: int) -> Code:
      return code:
          print(<! n !>)

  meta two_lines() -> None:
      quote line_of(1) + line_of(2)

  two_lines()       # 1 / 2
  ```

- 同じブロックの `quote` の**後ろの文**は決して走らないので `ParseError` です。`if` の枝の中の `quote` の後に、
  その `if` より後ろの文が続くのは正常です（枝を通らなかったときに走る）。

  ```ar
  const VERBOSE = False

  meta log_line() -> None:
      if VERBOSE:
          quote code:
              print("verbose build")
      quote code:
          print("quiet build")

  log_line()        # quiet build
  ```

- `quote` を書けるのは配置メタ関数（`meta`）の中だけです（`ParseError`）。
- 置いたコードに構文のエラーがあれば `MetaError`（置いた行の位置を指す）。

---

## 4. スプライス `<! !>`

`code:` の中で `<! 式 !>` と書くと、式を**展開時に評価**し、その値を**字句に変えて**その位置へ差し込みます。

| 値 | 差し込まれるもの |
|---|---|
| `str` | **識別子 1 つ**（変数名・関数名・型名）。⚠ 文字列リテラルではない |
| `int` / `float` / `bool` | そのリテラル |
| 型の値（`int` / `m.type` / `list[t]`） | その型（[6](#6-型の値)） |
| `literal(s)`（`s` は `str`） | **文字列リテラル**。引用符・改行・`\` を含んでいても、同じ文字列になる |
| 1 行までの `Code` | その行の字句（空の `Code` なら何も差し込まない）。式の一部や、引数の並びを組み立てるときに使う |

```ar
meta bind(name: str, value: int) -> None:
    quote code:
        let <! name !> = <! value !>

bind("answer", 42)
print(answer)     # 42
```

- `str` は**識別子として正しいか**を確かめます。空白・記号・予約語を含む文字列（`"a b"`・`"list[int]"`）は
  `MetaError`。型を差し込みたいときは文字列ではなく型の値を使います。
- 差し込みは**字句の単位**です。`<! x !>_kind` は連結されず 2 つの字句になります。名前はメタ関数の中で
  組み立ててから差し込みます（`let n = m.name + "_kind"` → `<! n !>`）。
- 上の表にない値（`list` など）は差し込めません（静的なエラー）。2 行以上の `Code` は `MetaError`。複数行の合成は `+` と `.indent()` で行います。
- `literal(s)` の値は 1 行の `Code` なので、変数に置いたり、ほかの `Code` と組み合わせたりできます。

```ar
meta message(name: str, text: str) -> None:
    quote code:
        fn <! name !>() -> str:
            return <! literal(text) !>

message("farewell", "it's over")
print(farewell())     # it's over
```

`Code` を差し込むと、数の決まらない並びを組み立てられます。

```ar
pre arguments(m: meta_function) -> Code:
    mut out = code:
    mut first = True
    for p in m.params:
        if first:
            out = code:
                <! p.name !>
        else:
            out = code:
                <! out !>, <! p.name !>
        first = False
    return out                       # fn f(a: int, b: int) なら a, b
```

- `<!` は `code:` の中でしか書けません（`ParseError`）。

---

## 5. メタ情報 `reflect(..)`

`reflect(対象)` は、**宣言**のメタ情報を返します。返る型は対象の種類で決まります。

| 対象 | 種別（型） |
|---|---|
| `class` / `trait` / `enum`、テンプレートの具体化（`reflect(Box[int])`） | `meta_class` |
| `fn` / `gen`（メソッドを含む） | `meta_function` |
| クラスのフィールド | `meta_member` |
| `new_type` | `meta_new_type` |
| 変数の束縛（`let` / `mut` / `const` / `static`） | `meta_instance` |

```ar
class Point:
    mut x: int
    mut y: int

meta count_fields(m: meta_class) -> None:
    let n = m.name + "_info"
    quote code:
        let <! n !> = <! len(m.fields) !>

count_fields(reflect(Point))
print(Point_info)     # 2
```

- `reflect(..)` を書けるのは、**メタ関数の中**と、**メタ関数を呼ぶ実引数**だけです（それ以外は `ParseError` か `MetaError`）。
- 引数は 1 つで、**宣言の名前**を書きます（`p.Engine`・型引数の付いた `Pair[str, int]`・値の付いた `V<|3|>` まで）。値を計算する式は
  書けません。射影は括弧の後に続けます（`reflect(Point).fields`）。
- `reflect` という名前の関数や変数を宣言・import したファイルでは、メタ関数の外の `reflect(..)` は、その利用者のものを指します。メタ関数の
  中では、いつも組み込みです。
- **値テンプレートに値を与えられます**: `reflect(V<|3|>)` は、`class V<|N: int|>` の型と条件の `N` と `self.N` が `3` になったメタ情報です（`reflect(zeros<|3|>)` の
  ように関数にも書けます）。`.name` は `"V<|3|>"`、`.value_params` は空、`.code()` は元のコードのままです。値は展開のときに計算します
  （リテラル・`const`・メタ関数の仮引数。`int` / `float` / `bool` / `str` / `None` とそのタプル）。数か型が宣言と違えば `MetaError`。
- **前方のみ**: 自分より前に宣言されたものにしか当てられません（[8](#8-展開の順序と見えるもの)）。
- **import した宣言にも、同じファイルの宣言と同じに当てられます**（[5.5](#55-import-した宣言)）。`from parts import Engine` なら `reflect(Engine)`、
  `import parts as p` なら `reflect(p.Engine)`。
- メタ情報を持たない宣言（protocol・メタ関数・モジュールそのものなど）に当てると `MetaError`。
- 変数の型の側は、射影でたどります（`reflect(p).type.class_info`・[6](#6-型の値)）。

### 5.1 射影（属性）

種別と噛み合わない射影は**静的なエラー**です（空のリストを返して「0 個」と読めるようにはしない）。

| 射影 | 使える種別 | 値 |
|---|---|---|
| `.name` | すべて | 名前（`str`） |
| `.ref` | `meta_class` / `meta_function` / `meta_new_type` / `meta_instance` | 宣言そのものを指す `Code`（下） |
| `.kind` | すべて | 種別の名前（`"meta_class"` など） |
| `.params` | `meta_function` | 仮引数の列（`meta_param`）。各要素は `.name` / `.type` / `.mutable` / `.has_default` / `.default` / `.variadic` |
| `.args` / `.kwargs` | `meta_function` | 仮引数で受けたものを、そのまま渡す引数の並び（`Code`・下） |
| `.return_type` | `meta_function` | 戻り値の型（型の値。注釈が無ければ `None`） |
| `.is_static` / `.is_class_method` / `.is_abstract` | `meta_function` | `bool` |
| `.conditions` | `meta_function` | 呼ぶ側が示す条件の列（`meta_condition`・[5.4](#54-条件-conditions)） |
| `.preconditions` | `meta_function` | `{ }` に書いた前提条件の式の列（`Code`・[5.4](#54-条件-conditions)） |
| `.access` | `meta_function` / `meta_member` | `"public"` / `"private"` / `"protected"` |
| `.decorators` | `meta_function` | 実行時の装飾子の名前の列（メタ関数の装飾子は展開で消えるので出ない） |
| `.fields` | `meta_class` | フィールドの列（`meta_member`） |
| `.methods` / `.gen_methods` | `meta_class` | メソッド・ジェネレータメソッドの列（`meta_function`） |
| `.static_fields` | `meta_class` | `const` / `static mut` フィールドの列（`meta_member`） |
| `.template_params` | `meta_class` / `meta_function` | テンプレート型パラメータの列（`meta_template_param`・`.name` / `.constraints`） |
| `.value_params` | `meta_class` / `meta_function` | 値テンプレート `<\|N: int\|>` の仮引数の列（`meta_value_param`・`.name` / `.type`） |
| `.bases` | `meta_class` | 実装する trait の名前の列 |
| `.variants` | `meta_class`（enum） | メンバーの名前の列 |
| `.variant_values` | `meta_class`（enum） | メンバーの値（`int`）の列（`.variants` と同じ並び）。書いていない値は、前の値の次の番号。値の式が実行時の名前を読むなら `MetaError` |
| `.base_type` | `meta_new_type` | 元の型（型の値） |
| `.type` | `meta_member` / `meta_instance` | 型（型の値） |
| `.mutable` / `.has_default` | `meta_member` | `bool` |
| `.owner` | `meta_member` | フィールドを宣言したクラス・trait（`meta_class`） |
| `.declared_at` | `meta_class` / `meta_function` / `meta_member` / `meta_new_type` | 宣言の位置（`meta_location`・`.file` / `.line` / `.col`） |

**`.ref`** は、`reflect(..)` で引いた**宣言そのもの**を指します。`.name` は書いた名前の文字列で、差し込むと、置いた所で改めてその名前を探します。
`.ref` は、import した宣言なら必ず元のモジュールのものを指します（[5.5](#55-import-した宣言)）。

```ar
import parts as p                 # parts.ar に class Engine と fn boost がある

meta maker(m: meta_class, f: meta_function) -> None:
    quote code:
        fn make(let n: int) -> <! m.ref !>:       # 型の注釈にも
            return <! m.ref !>(<! f.ref !>(n))    # 呼び出しにも書ける

maker(reflect(p.Engine), reflect(p.boost))        # このファイルに Engine という名前は要らない
```

- 置いたコードから宣言を使うとき（呼ぶ・型に書く・`is` で調べる）は `.ref`、新しい名前を作る・表示するときは `.name` を使います。
- 同じファイルの宣言では、名前を差し込むのと同じです。具体化（`reflect(Box[int])`・`reflect(Vec<|2|>)`）なら `Box[int]`・`Vec<|2|>`、`reflect(Box)` なら `Box`
  （後に `[int]` を書く）。メソッドは `クラス.メソッド` で、受け手を最初の引数に渡します（`<! f.ref !>(obj, 1)`）。
- 変数は、読むだけでなく元の変数そのものを指します（`mut` の変数なら、呼ぶたびに今の値）。
- クラスのフィールドは持ちません（静的なエラー）。インスタンスと `.name` で `obj.<! f.name !>` と書きます。

**`.args`** / **`.kwargs`** は、同じ仮引数の関数を呼ぶときの引数の並びです。`self` / `cls` は入らず、引数が無ければ空になります。
`fn f(self, let a: int, let b: int, let ...: int)` なら次の形です（可変長が無ければ `...` の部分は無い）。

- `.args`: `a, b, ... = *local::args`
- `.kwargs`: `a = a, b = b, ... = *local::args`

```ar
meta traced(m: meta_function) -> None:
    quote code:
        fn <! "traced_" + m.name !>(let width: int, let height: int) -> int:
            print("call", <! m.args !>)
            return <! m.name !>(<! m.kwargs !>)

fn area(let width: int, let height: int) -> int:
    return width * height

traced(reflect(area))
print(traced_area(3, 4))      # call 3 4 / 12
```

仮引数の **`.default`** は、既定値の式を書いたままの 1 行の `Code` で返します（既定値が無ければ `None`）。`None` でないことを確かめてから
差し込みます。中の名前の読み方は `.code()` と同じです: 同じファイルの宣言なら置いた先で読み、import した宣言なら宣言を書いたファイルの
名前を指します（[5.5](#55-import-した宣言)）。

```ar
pre same_params(m: meta_function) -> Code:      # `fn f(let a: int, let b: int = 10)` から let a: int, let b: int = 10,
    mut out = code:
    for p in m.params:
        let d = p.default
        if d is None:
            out = code:
                <! out !>let <! p.name !>: <! p.type !>,
        else:
            out = code:
                <! out !>let <! p.name !>: <! p.type !> = <! d !>,
    return out
```

列の要素の種別も型の名前で、注釈と型テスト（`is`）に書けます。

```ar
pre shown(p: meta_param) -> str:
    if p.has_default:
        return p.name + "?"
    return p.name

pre arg_names(f: meta_function) -> Code:
    mut names = ""
    for p in f.params:
        names = names + shown(p) + " "
    return literal(names)            # fn f(a: int, b: int = 1) なら "a b? "
```

**注釈の無い変数でも `.type` は型を返します**（展開時の型推論。その時点までの文で型検査を走らせて求める）。
推論できないときは `MetaError` です（`unknown` のような名前を返さない）。

```ar
let seed = 7

meta twin_of(m: meta_instance) -> None:
    quote code:
        let twin: <! m.type !> = 0

twin_of(reflect(seed))        # let twin: int = 0
```

### 5.2 種別による分岐

`.kind` で、受け取ったメタ情報の種別を見て分岐できます。

```ar
fn area() -> int:
    return 1

meta size_of(m: Union[meta_class, meta_function]) -> None:
    mut n = 0
    if m.kind == "meta_class":
        n = len(m.fields)                # ここでは `m` は meta_class
    else:
        n = len(m.params)                # ここでは meta_function
    quote code:
        let <! m.name + "_size" !> = <! n !>

size_of(reflect(Point))
size_of(reflect(area))
print(Point_size, area_size)             # 2 0
```

- 複数の種別を受ける仮引数の型は `Union` で書きます。絞り込む前に読めるのは、**全部の種別が持つ名前**（`.name` / `.kind` など）だけです。
- `m.kind == "meta_class"` / `!=` は、`m is meta_class` / `is not` と同じく `m` の型を絞り込みます。合わないときに `compile_error` で
  止めれば（`compile_error` は戻らないので）、後ろでは絞り込んだ型になります。

### 5.3 メソッド

| メソッド | 使える種別 | 値 |
|---|---|---|
| `.code()` | `meta_class` / `meta_function` / `meta_member` / `meta_new_type` | 宣言の**元のコード**（本体ごと）を `Code` で |
| `.has_field(名前)` / `.has_method(名前)` | `meta_class` | `bool` |
| `.implements(trait 名)` | `meta_class` | `bool` |

- `.code()` は、装飾子が「元の宣言を残したまま何かを足す」のに使います（[7](#7-装飾子-装飾子名)）。
- 合成された宣言（自動の `__init__` など）には元のコードが無いので `MetaError`。
- ⚠ **変数の束縛は `.code()` を持ちません**（元のコードを記録しない）。束縛の装飾子は、`.name` と `.type` から
  宣言を作り直すことになります。

### 5.4 条件 `.conditions`

関数の `.conditions` は、[依存型](15_dependent_types.md)で呼ぶ側が示すこと（前提条件・長さの一致・タグ）を、書いた順の列で返します。
条件の無い関数では空です。

| 要素の属性 | 値 | `fn mean<\|N: int\|>(let xs: list[int]<\|N\|>) {N > 0}` では |
|---|---|---|
| `.code` | 実行時に確かめる式（1 行の `Code`。値テンプレートは、引数から求める式に直してある） | `(len(xs) > 0)` |
| `.text` | 書いたままの形（`str`） | `"N > 0"` |
| `.message` | 合わないときの文面の文字列リテラル（1 行の `Code`） | ``"`mean` requires `N > 0`"`` |

```ar
# 条件が合わなければ -1 を返す版を足す
meta or_minus_one(m: meta_function) -> None:
    let head = code:
        fn <! m.name + "_or" !>(xs: list[int]) -> int:
    mut body = code:
    for c in m.conditions:
        body = body + code:
            if not <! c.code !>:
                return -1
    let last = code:
        return <! m.name !>(xs)
    quote m.code() + head + (body + last).indent()

@or_minus_one
fn last<|N: int|>(let xs: list[int]<|N|>) {N > 0} -> int:
    return xs[N - 1]

print(last_or([1, 2]), last_or([]))      # 2 -1
```

実行時に確かめられない条件（`Option` の中の長さなど）があれば `MetaError` です。例外を投げる版でよければ、組み込みの
装飾子 `@checked` が使えます（[15_dependent_types.md 5.1](15_dependent_types.md#51-checked)）。

**`.preconditions`** は、宣言の `{ }` に書いた条件だけを、`and` で分けた式の列で返します。同じ条件を持つ別の関数を作るときに使います。

- 関数の値テンプレート（`N`）は書いたままです。クラスの値テンプレートは `self.N` に直してあります（`reflect(V<|3|>)` なら `3`）。
- `self` を別の式にするには `.replace_name` を使います（`c.replace_name("self", part)`。`part` が `self.engine` なら、`i < self.n` は
  `i < self.engine.n` になります）。

### 5.5 import した宣言

`reflect(..)`・`.class_info`・`@delegate` は、別のファイルから import した宣言にも、同じファイルの宣言と同じに使えます。

```ar
import parts as p
from parts import Engine

describe(reflect(Engine))          # from で取り込んだ名前（別名・再エクスポートした名前も）
describe(reflect(p.Engine))        # モジュールを通した名前（`reflect(p.sub.Engine)` も）
```

- 読むだけです。import 元の宣言は変わりません（クラスを変えるには、そのクラスを書いたファイルで装飾子を付けます）。
- **差し込んだ型・既定値・条件・`.code()` の中の名前は、宣言を書いたファイルの名前のまま**です。使う側が import していない型や `const` を
  使っていてもよく、使う側に同じ名前の別の宣言があっても取り違えません。
- **`.name` は、宣言に書いた名前の文字列**です。`<! m.name !>` と差し込むと、普通の識別子として**使う側のファイル**で読まれます。
  `reflect(p.Engine)` の `.name` は `"Engine"` なので、使う側に `Engine` という名前が無ければエラーになり、別の `Engine` があればそちらを
  指します。import した宣言を置いたコードで使うときは **`.ref`** を差し込みます（[5.1](#51-射影属性)）。
- `reflect(p.Engine).fields` は、`p.Engine` のメタ情報の `.fields` です。モジュールが宣言も再エクスポートもしていない名前は `MetaError`。
- **外部言語のクラス**（`import[py]` / `import[cs-proc]` など）にも使えます。見えるのはスタブ（型の宣言）にあるものです。
  既定値の式は Arrow の側では分からないので、`.default` を差し込むと `MetaError` です（既定値のあるメソッドを `@delegate` で中継するときも）。
  Python のオブジェクトを受け取る仮引数は、`mut` でしか受け取れないので `.mutable` が真になります。

---

## 6. 型の値

`reflect(..)` の射影は型を**型の値**で返します（文字列ではない）。

```ar
class Point:
    mut x: int
    mut label: str

meta containers(m: meta_class) -> None:
    let t = m.fields[0].type                     # 型 int
    if t != int:
        compile_error("first field is not int")
    quote code:
        let xs: <! list[t] !> = [1, 2]
        let names: <! dict[m.fields[1].type, t] !> = {"a": 1}
        let maybe: <! Option[t] !> = None

containers(reflect(Point))
print(xs, maybe)      # [1, 2] None
```

- **比較**（`t == int`）、**合成**（`list[t]` / `dict[str, t]` / `Option[t]`）、**差し込み**（`<! t !>`）がそのまま書けます。
  名前が要るときは `t.name`（`"int"`）。
- **長さ（値テンプレート・`<|N|>`）も型の一部です**。フィールド `x: list[int]<|N|>` の `.type` は `list[int]<|N|>` で、`list[int]` とは
  等しくありません。差し込んだ `N` は、置いた所で見えている `N`（それを囲む宣言の値テンプレートか仮引数・同じブロックで先に束縛した変数・置き先の
  クラスの値テンプレート）を読みます。どれにも無ければ `MetaError` です（最上位に別の `const N` があっても読みません）。
  長さを問わない型が要るときは `t.without_values`（`list[int]`）。
- **型からクラスのメタ情報へ**: `t.class_info` は、`t` がクラス・trait・enum なら、そのメタ情報です（`reflect(..)` と同じ。`V<|3|>` なら `reflect(V<|3|>)` の
  ように値を入れたもの）。import したクラスでも同じです。`int` などのほかの型と、同じファイルの後ろで宣言するクラスでは `None` なので、
  確かめてから読みます。
- `list` / `dict` / `Option` などの型の構築子は、展開中にだけ値として使えます。型の合成の型引数は型に限ります
  （`list[3]` は `MetaError`）。
- 合成した型・差し込んだ型は、型注釈と同じパーサで読めるかを確かめます（壊れた型は展開時のエラー）。
  ⚠ 文字列をつないで型を作る経路（`"list[" + t.name + "]"` を差し込む）は塞いであります。

---

## 7. 装飾子 `@装飾子名`

`@装飾子名` を宣言の直前の行に置くと、展開時にメタ関数を呼び、**対象の宣言を、メタ関数が `quote` した
コードで置き換えます**。

- 対象は**第一引数**として渡ります。値は `reflect(対象)` と同じメタ情報です。第一引数の型に合わない種別の宣言に付けると静的なエラーです。
  ほかの仮引数があるなら、既定値が要ります（値を渡すときは [7.3](#73-引数を取る装飾子)）。
- 付けられる対象は **クラス・`enum`・`new_type`・関数・クラスのメンバー・変数の束縛**です（それ以外は `ParseError`）。
- 装飾子に使えるメタ関数は配置メタ関数（`meta`）だけです。`pre` を書くと `MetaError` です。
- 2 つ以上を適用する書き方は 2 つあります（[7.4](#74-2-つ以上の装飾子順次適用と同時適用)）。縦に並べると順次適用、1 行に `@[a, b]` と書くと同時適用です。
- 対象を消したいときは空の `Code` を `quote` します。
- 組み込みの装飾子は `@checked` だけです（関数・クラスと trait のメソッドに付けられます。[15_dependent_types.md 5.1](15_dependent_types.md#51-checked)）。同じファイルに `checked` という
  メタ関数を書くと、そちらを使います。

- **関数・メソッドに付けた装飾子は、同じ名前の宣言のシグネチャを変えられません**（open_bugs.md の #72・利用者の決定 2026-12-26）。
  仮引数の個数と型・戻り値の型が同じ `fn`（`gen`）でなければ `MetaError` です。`mut` の仮引数を `let` にするのと、既定値を足すのは
  かまいません。シグネチャの違う関数は、別の名前（`<! m.name + "_text" !>` など）で足します。同じ名前の宣言を 1 つも置かない
  （宣言を消す・改名する）のもかまいません。クラスへの装飾子は、フィールドとメソッドを変えられます。

**実行時のデコレータとの関係**

普通の関数・クラスを使う実行時のデコレータ（[05_functions.md](05_functions.md) の「デコレータ」）も、同じ `@名前` と書きます。どちらになるかは
**名前の指すもの**で決まります: 前に宣言した配置メタ関数（import したものと、それを束縛した `const` も）と `checked` なら展開のとき、
ほかは実行のときです。

| | 配置メタ関数 | 実行時のデコレータ |
|---|---|---|
| 走るとき | 展開のとき | 定義を実行するとき |
| 付けられる宣言 | 上の一覧の全部 | `fn` と、`class` |
| `@[a, b]` | 書ける | 書けない |

- 1 つの宣言に両方を付けるときは、**メタ関数を上、実行時のデコレータを下**に書きます。メタ関数が宣言を書き換えてから、実行時のデコレータが
  できた関数を包むからです。逆の順は `MetaError` です。

  ```ar
  fn twice(f: function[let int]->int) -> function[let int]->int:
      fn wrap(x: int) -> int:
          return f(x) * 2
      return wrap

  meta keep(m: meta_function) -> None:
      quote m.code()

  @keep                    # 展開のとき
  @twice                   # 実行のとき
  fn add_one(x: int) -> int:
      return x + 1

  print(add_one(3))        # 8
  ```

- 同じ名前を、メタ関数と普通の名前の両方に宣言すると、その名前を `@` に書いた所で `MetaError` です。後ろで宣言するメタ関数を書いたときも
  `MetaError` です。

### 7.1 宣言を置き換える・足す

```ar
# 元の関数を別名で残し、同名のラッパーを置く（Python のデコレータでいちばん多い形）
meta logged(m: meta_function) -> None:
    let impl_name = m.name + "_impl"
    mut first = True
    mut rest = code:
    for line in m.code():          # 1 行目（fn ...:）以外が本体
        if first:
            first = False
        else:
            rest = rest + line
    let head = code:
        fn <! impl_name !>(x: int) -> int:
    let wrapper = code:
        fn <! m.name !>(x: int) -> int:
            print("calling the wrapped function")
            return <! impl_name !>(x)
    quote head + rest + wrapper

@logged
fn double(x: int) -> int:
    return x * 2

print(double(21))    # calling the wrapped function / 42
```

```ar
# 既に __eq__ があれば元のまま、無ければ何かを足す（展開時の分岐）
meta with_marker(m: meta_class) -> None:
    if m.has_method("__eq__"):
        quote m.code()
    quote m.code() + code:
        let <! m.name + "_has_marker" !> = True
```

### 7.2 クラスのメンバーへの装飾子

クラス本体のフィールド・メソッドにも付けられます。置いたコードはクラス本体として読まれます
（置けるのはフィールドの宣言と `fn` / `gen` のメソッドだけ。`pass` などを置くと `MetaError`）。

```ar
meta add_counter(target: meta_member) -> None:
    quote target.code() + code:
        mut hits: int

class Page:
    mut title: str
    @add_counter
    mut views: int

let p = Page("top", 3, 0)
print(p.title, p.views, p.hits)     # top 3 0
```

自動で作る `__init__` は**展開の後**に作るので、装飾子が足したフィールドも引数に入ります。

`private:` / `protected:` の中のメンバーに付けたとき、装飾子が置いたメンバーは全部その区切りに入ります（`@getter` が足す
`get_hp` も外から呼べません）。public なものを足すには、`public:` の中のメンバーに付けます。クラスの本体に書いた配置メタ関数の
呼び出しが足すメンバーも、呼び出しを書いた区切りに入ります。

違うメンバーに付けた装飾子が、同じ名前のメンバーを足せば `MetaError` です（1 つの装飾子が同じ名前を並べる多重定義は書けます）。

メンバーの装飾子の中では、**`m.owner`** で、そのメンバーを宣言したクラス・trait を読めます。書いたままのメンバーが並び、ほかの装飾子が
足すものと自動の `__init__` は入りません。

メンバーに装飾子を付けたクラスのメタ情報は、読む場所で変わります。

- **クラスの装飾子**は、メンバーの装飾子の展開より前に走ります。`.fields` / `.methods` には、付けた宣言そのものが出ます
  （装飾子が足す・変えるメンバーと、自動の `__init__` は見えません。`.code()` に `@装飾子` の行は入りません）。
- **クラスより後ろの `reflect(クラス)`** は、展開した後のメンバーを読みます（足されたものと、自動の `__init__` も出ます）。

### 7.3 引数を取る装飾子

**配置メタ関数に引数を渡す**: `@getter(prefix="read_")` は、装飾する宣言を 1 つ目の引数に、書いた引数をその後に渡します。引数は展開の
ときに計算し、型は走らせる前に照らします。

```ar
meta getter(m: meta_member, prefix: str = "get_") -> None:
    quote m.code() + code:
        fn <! prefix + m.name !>(self) -> <! m.type !>:
            return self.<! m.name !>

class Point:
    @getter
    let x: int
    @getter(prefix="read_")
    let y: int

let p = Point(1, 2)
print(p.get_x(), p.read_y())      # 1 2
```

Python の `@repeat(3)` のような装飾子も、同じ形で書きます（装飾子を返す関数を作るのではなく、対象の後に引数を並べる）。

```ar
meta repeat(m: meta_function, times: int) -> None:
    let impl_name = m.name + "_once"
    mut first = True
    mut rest = code:
    for line in m.code():
        if first:
            first = False
        else:
            rest = rest + line
    let head = code:
        fn <! impl_name !>() -> None:
    let wrapper = code:
        fn <! m.name !>() -> None:
            for i in range(<! times !>):
                <! impl_name !>()
    quote head + rest + wrapper

@repeat(2)
fn cheer() -> None:
    print("hooray")

cheer()      # hooray / hooray
```

配置メタ関数を `const` に束縛して装飾子に使うこともできます（その `const` は展開の後に消えます）。

### 7.4 2 つ以上の装飾子（順次適用と同時適用）

| | 書き方 | 各装飾子が受け取る宣言 | 結果 |
|---|---|---|---|
| 順次適用 | 縦に並べる（`@a` の次の行に `@b`） | 1 つ内側（下）を適用した**結果** | いちばん外側の結果 |
| 同時適用 | 1 行に `@[a, b]` | 全部が**同じ**（元の）宣言 | それぞれが足したもの・変えたものを合わせた宣言 |

```ar
meta add_helper(m: meta_class) -> None:
    let helper = code:
        fn helper(self) -> int:
            return 1
    quote m.code() + helper.indent()

meta add_count(m: meta_class) -> None:
    let count = code:
        fn method_count(self) -> int:
            return <! len(m.methods) !>
    quote m.code() + count.indent()

@add_count
@add_helper
class A:                       # 順次: `add_count` は `helper` を足した後のクラスを見る
    let x: int

@[add_count, add_helper]
class B:                       # 同時: `add_count` は書いたままのクラスを見る
    let x: int

print(A(0).method_count(), B(0).method_count())     # 2 1（自動の `__init__` も数える）
```

**順次適用**

- **内側（下）から**適用します。内側が宣言のほかに文も置いたときは、外側を、内側が置いた文のうち**元と同じ名前の宣言**に適用し、残りの文はそのまま
  置きます。
- 内側が 2 つ以上の文を置き、その中に同じ名前の宣言が無いか 2 つ以上あるとき、または何も置かなかったときは、外側を適用できず `MetaError` です。

**同時適用**

- どの装飾子にも元の宣言を渡し、置いたコードを元の宣言（`m.code()`）と比べて合わせます。クラスと `enum` は、本体のメンバーごとに比べます。
  - **足したもの**（メンバー・宣言の前後の文）は全部残ります。違う装飾子が**同じ名前**を足せば `MetaError` です。
  - **変えたもの・消したもの**は、変えた装飾子が 1 つだけならその結果になります。2 つ以上が同じもの（同じメンバー・クラスの頭の行・関数）を違う形に
    変えれば `MetaError` です。
- 足したものの並びは書いた順です。フィールドを足す装飾子の順は、自動の `__init__` の引数の順になります。ほかの結果は、書く順で変わりません。
- 変数の束縛は `.code()` を持たないので、元と同じ名前の束縛は全部「変えたもの」と数えます。
- 引数を取る装飾子（`@[repeat(2), logged]`）と `@checked` も並べられます。空の `@[]`・入れ子・`*` の展開は `ParseError` です。
- 縦の並びと混ぜられます。`@[a, b]` の行は、1 つの装飾子として順次適用に入ります。

### 7.5 付属の装飾子（`std_lib.class_tools`）

```ar
from std_lib.class_tools import delegate

class Engine:
    mut rpm: int
    fn rev(mut self, let by: int = 100) -> None:
        self.rpm += by
    fn speed(self) -> int:
        return self.rpm

class Car:
    let name: str
    @delegate
    mut engine: Engine

mut c = Car("ann", Engine(0))
c.rev()               # c.engine.rev() と同じ
print(c.speed())      # 100
```

- **`@delegate`** は、付けたフィールドの持つ public なメソッド（`gen` と trait から継いだものも）を、そのフィールドへ渡すメソッドとして
  クラスに足します。仮引数・戻り値の型・前提条件・テンプレート・オーバーロードは元の宣言のとおりです。クラスには付けられません。
  - 足すメソッドは、フィールドと同じ区切りに入ります（`private:` のフィールドに付ければ、足すメソッドも private）。
  - `__str__` / `__eq__` / `__len__` などの特殊メソッドは足しません。足すときは `@delegate(special=True)` と書きます。
  - `copy` も足しません（クラスに書けない名前・[02_variables.md](02_variables.md) の「`copy()` メソッド」）。`c.copy()` はクラス自身の複製です。
  - `__init__`・`private:` / `protected:` のメソッド・`static fn`・`class_method fn` は足しません。クラスに同じ名前のメソッドがあれば、クラスのものが残ります。
    フィールドが `let` なら、`mut self` のメソッドも足しません。
  - 2 つのフィールドに付けられます。同じ名前のメソッドを足せば `MetaError` です（クラスに同じ名前のメソッドを書けば、それが残ります）。
  - 足したメソッドで、クラスが継ぐ trait の `...` のメソッドを満たせます。
  - フィールドの型は、import したクラス・trait でもかまいません（例 `examples/basics/metafn_import_class.ar`）。
  - フィールドの型がクラス・trait でないとき（同じファイルの後ろで宣言するクラスも）と、足せるメソッドが 1 つも無いときは `MetaError` です。
- **`@default_constructor`** は、全部の `let` / `mut` フィールドの値を受け取る `__init__` を足します。

---

## 8. 展開の順序と見えるもの

### 8.1 先頭から 1 回だけ

展開は**ファイルの先頭から順に 1 回だけ**歩きます（繰り返して不動点を求めることはしません）。

- メタ関数・`reflect(..)`・装飾子は、**自分より前に宣言されたものだけ**を見られます。宣言より前でメタ関数を呼ぶ、
  後ろの宣言に `reflect(..)` を当てる、のはどちらも `MetaError`。
- 通常のコードの前方参照（関数の本体から後ろの関数を呼ぶ）は影響を受けません（展開の後に集めるため）。
- 置いたコードがさらにメタ関数を呼ぶのはかまいません（その場から歩き続けるだけ）。

### 8.2 メタ関数が読める値

メタ関数の本体が読めるのは、**展開時に値が決まっているもの**だけです。

- リテラル
- メタ関数の仮引数
- 他のメタ関数の戻り値
- それより前の **`const`**（import したモジュールの `const` も）
- `reflect(..)` で引いたメタ情報

実行時の束縛（`let` / `mut`）や普通の関数（`fn`）は読めません（静的なエラー。「実行時に宣言される」と言う）。
展開時に置くコードを選びたいときは、メタ関数の中で `const` を見て分岐します（[3](#3-quote) の `log_line`）。

### 8.3 展開時に使える組み込み

基準は「**決定的か**」です。結果が環境や時刻で変わるもの・I/O は禁止です（`--compile` の `.arc` のキャッシュと、
打鍵ごとに展開するエディタを壊すため）。

| | 対象 |
|---|---|
| 使える | `len` `range` `enumerate` `zip` `str` `int` `float` `bool` `uint` `complex` `list` `set` `repr` と、list / dict / set の純粋なメソッド、str のメソッド |
| 出力先が変わる | `print` — 展開中は **stderr** へ出す（実行時の stdout を汚さない） |
| 展開時だけの道具 | `literal`（[4](#4-スプライス--)）・`gensym` / `compile_error`（[8.4](#84-gensym-と-compile_error)） |
| 使えない（`MetaError`） | `open` `close`（I/O）・`id`（アドレス）・`getenv`（環境依存）・`parse_ar`・ファイル・非同期・イベントループ・`Signal` の操作 |

```ar
meta trace() -> None:
    print("[expanding]")       # 展開中 → stderr（`--standalone` で作るプログラムでは、ビルドのときに 1 度だけ出る）
    quote code:
        print("runtime")       # 実行時 → stdout

trace()
```

### 8.4 `gensym` と `compile_error`

**`gensym(接頭辞)`** は、呼ぶたびに違う名前（`slot__1`, `slot__2`, …）を返します。同じメタ関数を 2 回呼ぶと
置いたコードの局所名がぶつかる（二重宣言になる）ので、そのときに使います。

```ar
meta slot(value: int) -> None:
    quote code:
        let <! gensym("slot") !> = <! value !>

slot(1)
slot(2)
print(slot__1, slot__2)     # 1 2
```

**`compile_error(文面)`** は、メタ関数が自分で展開を止めます（`MetaError` に文面と位置を添える）。
前提の検査に使います。

```ar
meta need_field(m: meta_class, name: str) -> None:
    if not m.has_field(name):
        compile_error(m.name + " has no field " + name)
    quote code:
```

`gensym` と `compile_error` は展開中にだけ存在します（実行時に呼ぶと未定義）。

### 8.5 上限

| 上限 | 値 | 超えたとき |
|---|---|---|
| 1 回の展開で歩ける文の数 | 10 万 | `MetaError`（自分の呼び出しを置き続けるメタ関数など） |
| メタ関数が 1 文の展開で実行できる命令数 | 2,000 万 | `MetaError`（終わらないループ。CLI とエディタで同じ値） |
| メタ関数どうしの呼び出しの深さ | 1000 | `RecursionError` |

---

## 9. 呼び出せる位置

| 呼ぶ場所 | 純粋（`pre`） | 配置（`meta`） |
|---|---|---|
| 最上位に**文として直接**書く | 不可（`MetaError`） | **可** |
| クラス・trait の本体に**文として直接**書く | 不可（`MetaError`） | **可**（置いたコードはメンバー） |
| 最上位の `if` / `for` / `while` などの本体の中 | 不可 | 不可（`MetaError`） |
| 普通の関数・メソッドの本体の中 | 不可 | 不可（`MetaError`） |
| 値として使う（`let x = f()`） | 不可 | 不可 |
| 純粋メタ関数の中 | 可 | 不可（`MetaError`） |
| 配置メタ関数の中 | 可 | 不可（`MetaError`） |

- ブロックの中が不可なのは、ブロックは実行時に走るのに、メタ関数は展開時に 1 回だけ走るからです
  （`if DEBUG:` の中に書いても「DEBUG のときだけ展開される」にはならない）。
- クラス本体へコードを置くには、本体に配置メタ関数の呼び出しを書くか（`add_id_field()`・置いたフィールドも自動の
  `__init__` の引数になる）、メンバーへの装飾子（[7.2](#72-クラスのメンバーへの装飾子)）を使います。クラス本体に書けるのは
  配置メタ関数の呼び出しだけで、ほかの呼び出し（`print(..)`）は `MetaError` です。
  trait の本体にも同じく書けます。置いたメソッドとフィールドは、その trait を継いだクラスに入ります（本体を持つメソッドは注入され、
  フィールドは自動の `__init__` の引数になる）。置いたメソッドにも trait のメソッドと同じく型注釈が要ります（無ければ `MetaError`）。
- 展開で消えたメタ関数を実行時に呼んでしまったとき（展開されない位置での呼び出し）は、`NameError` に
  理由が添えられます。

---

## 10. テンプレートとの関係（展開時の具体化）

テンプレートの具体化（`Pair[str, int](..)`）も展開のときに行います。展開器が具体化に出会うと、その場で
**普通の宣言** `Pair[str, int]` を作って使う文の前に置きます（インライン単相化）。

- 同じ型引数の具体化は 1 回だけ作ります。実行時に具体化することはありません。
- メタ関数が置いたテンプレート（`quote code:` の中の `class Box[T]:`）と、`@装飾子` を付けたテンプレートも具体化できます。
- `reflect(Pair[str, int])` で具体化のメタ情報を引けます。型変数は置換済みです（`list[T]` の中の `T` も）。

```ar
class Pair[K, V]:
    mut key: K
    mut value: V

meta default_of(m: meta_class) -> None:
    let t = m.fields[1].type          # V → int に置換済み
    quote code:
        let pair_default: <! t !> = 0

default_of(reflect(Pair[str, int]))
```

- クラス変数（`const`）の初期化は、具体化ごとではなく**クラスの定義の時点で 1 回だけ**走ります。

---

## 11. モジュール

- モジュールは**初めて読み込まれるとき**に、**モジュールごとに**展開します。同じモジュールを 2 回 import
  しても展開は 1 回です。
- 別のモジュールのメタ関数も使えます。

  ```ar
  import meta_modules.greeting_macros as gm
  from meta_modules.greeting_macros import greet_times

  gm.greet_times(2)       # 配置メタ関数
  greet_times(1)

  @gm.tagged              # 装飾子
  fn helper() -> int:
      return 7
  ```

- モジュールのメタ関数は、**そのモジュールの名前**（`const` や他のメタ関数）を読みます（呼んだ側に同じ名前があっても）。
- 別のモジュールの**宣言**（クラス・関数など）も、メタ関数に渡せます（`gm.describe(reflect(p.Engine))`・[5.5](#55-import-した宣言)）。置いたコードで
  その宣言を使うときは `.ref` を差し込みます。
- メタ関数を使うモジュールは**最上位で** import します（`import` 自体が最上位にしか書けない・
  [10_imports.md](10_imports.md)）。

---

## 12. エラーの一覧

| 書いたもの | 段階 | テスト（`gate/lang/metafn/`） |
|---|---|---|
| 旧い書き方（`exprconst`・`^対象`・`!装飾子`・`![a, b]`） | parse | `metafn_old_*_error.ar` |
| メタ関数の外の `reflect(..)` | parse | `metafn_reflect_error.ar` |
| 宣言の名前でないものや、2 つ以上の引数を渡した `reflect(..)` | parse | `metafn_reflect_target_error.ar`・`metafn_reflect_two_error.ar` |
| 普通の関数への実引数の `reflect(..)` | expand | `metafn_reflect_runtime_error.ar` |
| `reflect(..)` を後ろの宣言に当てる | expand | `metafn_reflect_forward_error.ar` |
| メタ情報を持たない宣言への `reflect(..)` | expand | `metafn_reflect_kind_error.ar` |
| 種別と合わない射影 | static | `metafn_projection_error.ar`・`metafn_args_error.ar`・`metafn_new_type_error.ar` |
| フィールドの `.ref` | static | `imported/imported_ref_error.ar` |
| 実行時に決まる値を持つ enum の `.variant_values` | expand | `metafn_enum_value_error.ar` |
| 型を推論できない束縛の `.type` | expand | `metafn_infer_type_error.ar` |
| 合成された宣言の `.code()` | expand | `metafn_code_source_error.ar` |
| メタ関数の外の `code:` | parse | `metafn_code_escape_error.ar` |
| `code:` の入れ子 | parse | `metafn_code_nested_error.ar` |
| `code:` の中で閉じていない括弧 | parse | `metafn_code_unclosed_bracket_error.ar` |
| `code:` の中の種類の違う閉じ括弧・余った閉じ括弧 | parse | `metafn_code_bracket_kind_error.ar`・`metafn_code_extra_bracket_error.ar` |
| 配置メタ関数の外の `quote` | parse | `metafn_quote_outside_error.ar`・`metafn_quote_in_pre_error.ar` |
| 配置メタ関数の `return 値` | static | `metafn_return_in_meta_error.ar` |
| 同じブロックの `quote` の後の文 | parse | `metafn_after_quote_error.ar` |
| `quote` に到達しない配置メタ関数 | expand | `metafn_no_quote_error.ar` |
| どう続けても正しくならない `code:` の行 | static | `metafn_code_line_error.ar` |
| 置いたコードの構文のエラー | expand | `metafn_placed_parse_error.ar` |
| クラス本体に置けないもの（`pass` など） | expand | `metafn_class_member_error.ar` |
| `code:` の外の `<!` | parse | `metafn_splice_error.ar` |
| 識別子でない `str` のスプライス | expand | `metafn_splice_name_error.ar` |
| `str` でない値の `literal` | static | `metafn_literal_error.ar` |
| 差し込んだ文字列リテラルの型が、置いた所と合わない | static | `metafn_literal_type_error.ar` |
| 2 行以上の `Code` のスプライス | expand | `metafn_splice_lines_error.ar` |
| 型の構築子に型でない引数 | expand | `metafn_type_values_error.ar` |
| `reflect(V)<\|..\|>` の値の数・型が宣言と違う、値テンプレートが無い | expand | `gate/lang/dependent/metafn_instance_count_error.ar`・`metafn_instance_type_error.ar`・`metafn_instance_plain_error.ar` |
| 型の長さが読む `N` が、置いた所に無い | expand | `gate/lang/dependent/metafn_type_lengths_error.ar`・`metafn_type_captured_error.ar`・`metafn_type_owner_error.ar` |
| テンプレート型パラメータを持つメタ関数 | parse | `metafn_template_error.ar` |
| 普通の関数の中のメタ関数の定義 | expand | `metafn_nested_def_error.ar` |
| メタ関数の中の関数・メタ関数の定義 | parse | `metafn_nested_fn_error.ar`・`metafn_nested_fn_pre_error.ar`・`metafn_nested_gen_error.ar`・`metafn_nested_decorated_error.ar`・`metafn_nested_meta_error.ar` |
| 宣言より前の呼び出し | expand | `metafn_forward_call_error.ar` |
| 通常のコードからの純粋メタ関数の呼び出し | expand | `metafn_pure_call_error.ar` |
| ブロックの中の配置メタ関数の呼び出し | expand | `metafn_block_call_error.ar` |
| 普通の関数の中のメタ関数の呼び出し | expand | `metafn_ordinary_call_error.ar` |
| メタ関数の中の配置メタ関数の呼び出し | expand | `metafn_nested_placing_error.ar` |
| メタ関数の本体の型の誤り（[1](#1-メタ関数の-2-種類)） | static | `metafn_body_error.ar`・`metafn_body_module_error.ar` |
| `Code` でない値の `quote`・差し込めない値の `<! !>` | static | `metafn_quote_splice_error.ar` |
| 呼び出しの実引数・装飾子を付けた宣言が、メタ関数の仮引数に合わない | static | `metafn_use_types_error.ar`・`metafn_together_target_error.ar` |
| 置いたコードの中の呼び出しの実引数が合わない | expand | `metafn_placed_use_error.ar` |
| 実行時の値を読む | static | `metafn_runtime_value_error.ar` |
| 展開時の I/O | expand | `metafn_io_error.ar` |
| 宣言に付けられない `@装飾子` | parse | `metafn_decorator_error.ar` |
| メンバー・変数・`@[a, b]` に、宣言されていない装飾子か実行時のデコレータを書く | expand | `metafn_decorator_member_error.ar`・`metafn_at_runtime_member_error.ar`・`metafn_at_runtime_binding_error.ar`・`metafn_at_runtime_together_error.ar` |
| `pre` を装飾子に使う | expand | `metafn_at_pre_error.ar`・`metafn_at_pre_args_error.ar`・`metafn_at_pre_member_error.ar`・`metafn_decorator_callable_error.ar` |
| 装飾子の引数を 2 つの括弧に分ける（`@deco(1)(2)`） | expand | `metafn_at_twice_error.ar` |
| 実行時のデコレータを、メタ関数の装飾子の上に書く | expand | `metafn_at_order_error.ar`・`metafn_at_order_together_error.ar` |
| 後ろで宣言するメタ関数を装飾子に使う | expand | `metafn_at_later_error.ar`・`metafn_at_later_member_error.ar` |
| メタ関数と普通の名前の両方に宣言した名前を装飾子に使う | expand | `metafn_at_two_kinds_error.ar` |
| 関数の中の宣言に、メタ関数の装飾子を付ける | expand | `metafn_at_in_function_error.ar` |
| 重ねた装飾子の内側が、元と同じ名前の宣言を 1 つに保たなかった | expand | `metafn_decorator_stack_error.ar`・`metafn_decorator_nothing_error.ar`・`metafn_decorator_two_same_error.ar` |
| 同時適用 `@[a, b]` の空・入れ子 | parse | `metafn_together_empty_error.ar`・`metafn_together_nested_error.ar` |
| 同時適用の装飾子が、同じ名前を足す | expand | `metafn_together_same_name_error.ar`・`metafn_together_same_statement_error.ar`・`metafn_together_checked_error.ar` |
| 同時適用の装飾子が、同じものを違う形に変える | expand | `metafn_together_member_error.ar`・`metafn_together_function_error.ar`・`metafn_together_head_error.ar`・`metafn_together_binding_error.ar` |
| `.replace_name` の引数の型・個数が違う | static | `metafn_code_replace_name_error.ar` |
| `.replace_name` に 2 行以上の `Code` を渡す | expand | `metafn_code_replace_lines_error.ar` |
| `@deco(..)` で配置メタ関数に渡す引数が合わない | static | `metafn_decorator_args_error.ar` |
| 違うメンバーに付けた装飾子が、同じ名前を足す | expand | `delegate/delegate_conflict_error.ar` |
| `@delegate` をクラスに付ける | static | `delegate/delegate_on_class_error.ar` |
| `@delegate` のフィールドの型がクラスでない・足すメソッドが無い | expand | `delegate/delegate_not_class_error.ar`・`delegate_nothing_error.ar` |
| `@delegate` が中継しないメソッド（`static fn`・private など）を呼ぶ | static | `delegate/delegate_not_relayed_error.ar` |
| 中継したメソッドの前提条件が、呼ぶ所で成り立たない・示せない | static | `delegate/delegate_conditions_error.ar`・`imported/imported_delegate_condition_error.ar` |
| 既定値の式が分からない、外部言語のメソッドを `@delegate` で中継する | expand | `gate/ffi/py_metafn_default_error.ar` |
| モジュールに無い名前への `reflect(p.X)` | expand | `imported/imported_missing_error.ar` |
| import した宣言の型・`.ref` の指すクラスに、使う側の同じ名前の別のクラスを渡す | static | `imported/imported_names_error.ar`・`imported/imported_ref_type_error.ar` |
| import した宣言の型引数の制約（`h.Named`）を、使う側の同じ名前の trait で満たそうとする | expand | `imported/imported_constraint_error.ar` |
| import したクラスを `reflect(..)` で渡しただけで、元のクラスにメンバーが足されたとみなす | static | `imported/imported_not_changed_error.ar` |
| `private:` / `protected:` の中の装飾子・配置メタ関数が足したメンバーを、外から読む | static | `metafn_member_access_error.ar` |
| 装飾子が関数のシグネチャを変えた | expand | `metafn_decorator_signature_error.ar` |
| `compile_error` | expand | `metafn_compile_error.ar` |
| 展開が終わらない（文の数） | expand | `metafn_budget_error.ar` |
| メタ関数が終わらない（命令数） | expand | `metafn_endless_error.ar` |

正常系のテストは `metafn.ar`（全体）・`metafn_body.ar`（本体の型検査）・`metafn_use_types.ar`（使う側の型検査）・`metafn_type_values.ar`・`metafn_template.ar`・`metafn_decorator_order.ar`（順次適用）・`metafn_together.ar`（同時適用）・`metafn_expansion_print.ar`・
`metafn_words.ar`（`meta` / `pre` という名前）・`metafn_reflect*.ar`（`reflect(..)`）・`metafn_at*.ar`（装飾子と実行時のデコレータ）・
`metafn_args.ar`（`.args` / `.kwargs`）・`metafn_param_default.ar`（`.default`）・`metafn_literal.ar`・`metafn_enum.ar`・`metafn_new_type.ar`・
`metafn_owner_info.ar`（`.owner` / `.class_info`）・`metafn_decorator_args.ar`・`delegate/`（`@delegate`）・`imported/`（import した宣言。`.ref` は
`imported_ref.ar`）と、`gate/modules/metafn_module.ar`・`gate/ffi/py_metafn_class.ar`・`gate/ffi/cs_proc_metafn_class.ar`（外部言語のクラス）。
利用者向けの例題は `examples/basics/metafn*.ar`。

---

## 関連

- 設計と決定の記録: [implementation_logs/metafn_syntax_plan.md](../../implementation_logs/metafn_syntax_plan.md)（今の書き方）・
  [implementation_logs/comptime_metafn_design.md](../../implementation_logs/comptime_metafn_design.md)（旧い書き方で書いてある）・
  [implementation_logs/metafn_env_log.md](../../implementation_logs/metafn_env_log.md)（同時適用・`.args`・`@delegate`・import した宣言・`.ref`）
- 展開の仕組み: [impl_info/pipeline.md](../impl_info/pipeline.md)（展開の段階）・`src/meta_expand/`
- 実行時のデコレータ: [05_functions.md](05_functions.md) の「デコレータ」
