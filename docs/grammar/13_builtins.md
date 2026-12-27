# 組み込み関数

宣言なしで使える関数と型の値。組み込みの表の置き場所は [impl_info/runtime.md](../impl_info/runtime.md) の
「組み込みの表の置き場所」、計画と経緯は [python_builtins_plan.md](../../implementation_logs/python_builtins_plan.md)。

---

## Arrow の組み込み

| 名前 | 意味 |
|---|---|
| `print(*values, sep=" ", end="\n", flush=False)` | 値を `str` にして `sep` でつなぎ、`end` を足して標準出力へ。`sep` / `end` は `None` か文字列（それ以外は `TypeError: end must be None or a string, not int`）。`file=` は `None` だけ |
| `range(stop)` / `range(start, stop[, step])` | 整数の列 |
| `len(x)` / `repr(x)` / `id(x)` / `next(it[, default])` | 長さ（長さを持たない型と、それを含む `Union` は静的なエラー）・`repr`・同一性・イテレータの次（尽きたら `default`、無ければ `EndOfIteration`＝`StopIteration` の子・タスク 3-5）。文字列の `repr` は CPython と同じ（下の「文字列の `repr`」） |
| `enumerate(it, start=0)` / `zip(*its)` | 番号付き・組の列。**遅延のジェネレーター**（取り出すたびに元を 1 つ進める。元と位置を共有し、無限の列にも使える。`zip` はどれかが尽きたら終わり、後ろの列は進めない・CPython と同じ・タスク 3-5） |
| `open(path, FileOpenMode.read)` | ファイルを開く（Arrow の形。下の「`open`」） |
| `close(f)` / `getenv(name)` / `parse_ar(src[, path])` | ファイルを閉じる・環境変数・Arrow のソースを構文木の値にする（構文エラーは `SyntaxError`） |

### 文字列の `repr`

`repr(s)`・コンテナの中の文字列の表示（`print([s])`）・`KeyError` の文言・`ascii(s)` は、CPython 3.12 の `repr` と同じ形です:

```ar
print(repr("it's"))            # "it's"（' を含み " を含まなければ " で囲む）
print(["a\nb", "c\\d"])        # ['a\nb', 'c\\d']（\t / \n / \r / \ / 引用符をエスケープ）
print(repr("x" + chr(0xa0)))   # 'x\xa0'（表示できない文字は \xhh / \uhhhh / \Uhhhhhhhh）
print(repr("日本"))             # '日本'（表示できる非 ASCII はそのまま）
```

- 「表示できる」の判定は CPython 3.12 の `str.isprintable()` と同じで、`s.isprintable()` も同じ判定です。

### 文字列の長さと位置

文字列の長さと位置は**文字の単位**です（添字 `s[i]`・切り出し `s[i:j]`・`for c in s` と同じ・CPython と同じ・
python_builtins_plan.md のタスク 1-17）:

```ar
let s = "γάμμα-μ"
print(len(s), s.find("μ"), s.rfind("μ"), s.find("μ", -2))   # 7 2 6 6
print(s[:s.find("-")])                                      # γάμμα
print("-42".zfill(6), repr("ab\tc".expandtabs(4)))          # -00042 'ab  c'
```

- `find` / `rfind` / `index` / `rindex` / `count` / `startswith` / `endswith` の `start` / `end` は文字の番号（負は後ろから・
  `None` は省略と同じ）。`startswith` / `endswith` は文字列の組も受ける（どれかに当たれば真）
- `zfill` / `ljust` / `rjust` / `center` / `expandtabs` / `%5s` / `%.3s` / `format` の幅・精度も文字の数
- ⚠ 以前は `len` / `find` などがバイトの単位で（`len("γάμμα")` が 10）、文字の途中の位置を渡すと落ちていた
- バイトの単位は `bytes`（`s.encode()`）で扱う

### `open`

Arrow の形（`open(path, FileOpenMode.read, StartPoint.top, ByteRecognizingMode.text, Encoding.UTF_8)`）に加えて、
**Python の形**も受けます（2 番目が文字列か省略のとき）:

```ar
let w = open("out.txt", "w", encoding="utf-8")
let r = open("out.txt")              # mode は "r"
let b = open("out.txt", mode="rb")   # バイト列
```

- mode は CPython と同じ: `r` / `w`（作り直す）/ `x`（あれば `FileExistsError`）/ `a`（無ければ作って末尾へ）と
  `b` / `t` / `+`。エラーの文言も CPython と同じ（`invalid mode: 'q'` …）
- `encoding=` は UTF-8 / UTF-8-SIG / ASCII、`errors="strict"`、`newline=None / "" / "\n"`、`buffering` は受けて無視
- ⚠ `"r+"` は明示の `NotImplementedError`（Arrow の `write` は位置へ**挿入**する。CPython は上書き）
- ⚠ 改行は変換しない（CPython は Windows の既定で、書くときに改行を CR LF にする）
- 失敗は OS のエラーの種類で `FileNotFoundError` / `PermissionError` / … に振り分ける。文言は CPython と同じ
  `[Errno 2] No such file or directory: 'p'` で、例外は `errno` / `strerror` / `filename` を持つ（`e.errno` は `int | None`・
  [08_exceptions.md](08_exceptions.md) の「`OSError` の系統」・known_bugs.md の #9。以前は `cannot open 'p': <OS の文言>`）

### コレクションのメソッド

`list` / `tuple` / `dict` / `set` / `frozenset` のメソッドは [06_collections.md](06_collections.md) にあります。

**組み込みの値（`str` / `list` / `dict` / `set` / `tuple` / `bytes` …）に無い名前は静的なエラー**です（`xs.push(1)` → `NoSuchMember`）。

### ファイルのメソッド

どのファイル（Arrow の形でも Python の形でも）にも次があります（python_builtins_plan.md のタスク 5-4）:

| 名前 | 意味 |
|---|---|
| `readline(size=-1)` | 1 行（`\n` を含む）。終わりでは `""`（エラーにしない）。`size` はテキストなら文字の数 |
| `readlines(hint=-1)` / `writelines(xs)` | 残りの行の list ／ 順に書く（改行は足さない） |
| `for line in f` | 取り出すたびに `readline()` を呼ぶ（途中で抜けて続きを読める）。`iter(f.readline, "")` も同じ |
| `close()` / `flush()` / `tell()` | 閉じる（何度でも）／閉じずにディスクへ書き戻す／位置（バイト） |
| `closed` / `name` / `mode` | 閉じたか／パス／モードの文字列（`mode` は Python の形で開いたときだけ） |
| `read_line()` / `read_letter()` / `write_line(s)` | Arrow の名前（終わりで `EOFError`・`backward=True` で逆向き） |

同じ名前で意味の違う `read()` / `write()` は**開き方で決まります**:

| | Arrow の形（`open(p, FileOpenMode.read)`） | Python の形（`open(p)` / `open(p, "w")`） |
|---|---|---|
| `read()` の終わり | `EOFError` | `""`（`read(n)` は n 文字・n バイト） |
| `write(s)` の戻り値 | `None` | 書いた数（文字・バイト） |
| バイト列（`b` / `ByteRecognizingMode.byte`） | `list[int]` | `bytes` |
| 閉じたファイル | `IOError: I/O operation on closed file` | `ValueError: I/O operation on closed file.` |
| 読めない／書けないモード | 読みはどのモードでも可 | `"w"` で読むと `OSError: not readable`、`"r"` で書くと `OSError: not writable` |

- ⚠ CPython の「読めない／書けない」は `io.UnsupportedOperation`（`OSError` と `ValueError` の両方を継承）。Arrow の例外の
  表は単一継承なので `OSError` にした（`except OSError` で捕まえられるのは同じ）。
- ⚠ `seek` は無い（`"r+"` も受けない。Arrow の `write` は位置へ**挿入**するので、位置を動かせると CPython の上書きと違う）。
- Arrow の形の `read()` が出す `EOFError` は `except EOFError` で捕まえられる（逆向きの `BOFError` も・タスク 4-5）。

---

## 型の値（呼んで作る）

`int` / `uint` / `float` / `str` / `bytes` / `bool` / `complex` / `list` / `tuple` / `dict` / `set` / `frozenset` / `type`

- `list(it)` / `tuple(it)` / `set(it)` / `frozenset(it)` は回せる値なら何でも受ける（遅延のジェネレータ・辞書のキーも）
- 作ったコレクションの操作は [06_collections.md](06_collections.md)
- `bool(x)` は `if x:` と同じ規則（`__bool__` も見る。空の tuple / dict / frozenset は偽）

### `bytes`

不変のバイト列（python_builtins_plan.md のタスク 3-1）。結果・エラーの文言は CPython 3.12 と同じです。

```ar
let b: bytes = "héllo".encode()          # b'h\xc3\xa9llo'（encode の既定は utf-8）
print(b[0], b[1:3], len(b))              # 104 b'\xc3\xa9' 6
print(b.decode(), bytes([65, 66]))       # héllo b'AB'
print(bytes(3), bytes("abc", "ascii"))   # b'\x00\x00\x00' b'abc'
```

- 作る: `bytes()` / `bytes(n)`（0 が n 個）/ `bytes(iterable)`（0〜255 の int）/ `bytes(s, encoding[, errors])` /
  `s.encode(encoding="utf-8", errors="strict")`。⚠ Arrow のソースに `b".."` のリテラルは無い（Python から返った
  `bytes` は Arrow の `bytes` になる）
- 符号化は `utf-8` / `ascii` / `latin-1`（別名も・エラーの文言まで CPython と同じ）、`utf-16-le` / `utf-16-be`
  （BOM は付けも読みもしない。`utf-16` はバイト順が決まらないのでエラー）、`shift_jis`（`cp932`）とそのほかの WHATWG の名前
  （`euc-jp` / `gbk` …）。`errors` は `strict` / `ignore` / `replace`（どの符号化でも）。失敗は
  `UnicodeDecodeError` / `UnicodeEncodeError`（`'utf-8' codec can't decode byte 0xff in position 0: invalid start byte`）。
  知らない符号化は `LookupError: unknown encoding: ..`
- 演算子: `+`（bytes どうし。`b + "x"` は静的なエラー）/ `*` int / `in`（int か部分列の bytes）/ 大小は辞書順 / `==`
- メソッド: `decode` / `hex` / `count` / `find` / `rfind` / `index` / `rindex` / `startswith` / `endswith` / `replace` /
  `split` / `join` / `strip` / `lstrip` / `rstrip` / `upper` / `lower` / `isdigit` / `isalpha` / `isalnum` / `isspace` /
  `isascii` / `isupper` / `islower`
- 表示は `b'..'`（`str(b)` も同じ。引用符の選び方・`\xhh` のエスケープは CPython と同じ）
- ⚠ 無いもの: `bytearray` / `memoryview`、`bytes.fromhex`、`%` の書式、`partition` などの残りのメソッド。
  ⚠ Python の形で開いたファイルの `"rb"` の読みは今も int の list（タスク 5-4）
- `dict()` / `dict(pairs)` / `dict(mapping)` / `dict(a=1)` を CPython と同じく受ける
- `type(x)` はクラスの値（`type(x).__name__` / `type(x) is C` / `type(x)(..)`）。3 引数の `type(name, bases, dict)` は `TypeError`

---

## Python 互換の組み込み

結果・エラーの文言は CPython 3.12 と同じです。

| 名前 | メモ |
|---|---|
| `isinstance(x, C)` / `issubclass(C, B)` | 第 2 引数は名前・`m.C`・変数・組。クラスは同一性と修飾名の祖先で見る。`isinstance(True, int)` は `True`。protocol ならメンバーで見る（`issubclass(C, P)` は、`C` の値の `isinstance(x, P)` と同じ答え。組み込みの型も: `issubclass(list, Sized)`）。⚠ フィールドを要求する protocol にも答える（CPython の `issubclass` は `TypeError`） |
| `getattr(o, name[, default])` / `hasattr` / `setattr` | 名前が変数の属性の読み書き（`o.name` と同じ経路）。メソッドは束縛メソッドが返る。`setattr` は `static mut` も書け（`setattr(C, "count", 1)`）、宣言の型に合わない値は `TypeError`（`examples/classes/setattr_types.ar`・`_error`）。Arrow のモジュールの変数は書けない（`m.X = ..` と書く）。`default` / `hasattr` は、property の getter や Python のクラスの `__getattr__` が `raise` した `AttributeError` も受け止める（CPython と同じ） |
| `callable(x)` | 関数・クラス・束縛メソッド |
| `all` / `any` | |
| `min` / `max`（`key=` / `default=`） | 空で `default` が無ければ `ValueError: max() arg is an empty sequence` |
| `sum(it, start=0)` | float は CPython と同じ補正つきの和。⚠ 足すものが無いとき、結果は要素の型の 0: 空の `list[float]` は `0.0`、`list[complex]` は `0j`（CPython はどちらも `0`・下の「結果の型」） |
| `sorted(it, key=, reverse=)` / `list.sort(key=, reverse=)` | 安定 |
| `reversed` / `abs` / `divmod` | |
| `round(x[, ndigits])` | 偶数への丸め（float は正確な 10 進の値で） |
| `pow(base, exp[, mod])` | `mod` つきは整数の冪剰余（負の指数は逆元） |
| `map(f, *its)` / `filter(f or None, it)` | **遅延**（取り出すたびに呼ぶ・無限の列にも使える） |
| `iter(x)` / `iter(f, sentinel)` | `for` と同じイテレータ／`f()` が `sentinel` になるまで |
| `hash` / `ord` / `chr` | `hash` は辞書・集合の鍵と同じ値 |
| `hex` / `oct` / `bin` / `ascii` | 接頭辞つき（`-0b101`）／非 ASCII を `\x..` に |
| `property(fget=None, fset=None, fdel=None, doc=None)` | クラス。`getter` / `setter` / `deleter` は写した property を返す。クラス側に置くとディスクリプタとして働く（[07_classes_traits.md](07_classes_traits.md) の「ディスクリプタ」） |
| `format(value, format_spec='')` | 書式指定の小言語（下の節）。`str` を返す |
| `object` | クラス（すべての値の基底・タスク 6-10）。`isinstance(x, object)` / `x is object` は何でも真（型の判定だけの特例）。注釈の `object` は静的には `Any` と同じ。⚠ **`object()` は Arrow のソースでは呼べない**（静的なエラー・クラスの値を呼ぶのは実行時のエラー）。Python のモジュール（`import[py]`）の `object()` は CPython のオブジェクトで、Arrow の束縛を通しても写さずに共有される（番兵として使える・`examples/interop/py_object.ar`） |
| `Ellipsis` | 唯一の値（クラス `ellipsis`・タスク 6-11）。Python の値の `...` はこれ。表示は `Ellipsis`。写さずに共有し、`is` / `==` / `hash` は種類で決まる（1 つしか無い）。`type(...)()` は `Ellipsis` を返す（CPython と同じ） |
| `NotImplemented` | 唯一の値（クラス `NotImplementedType`・タスク 6-12）。演算子メソッドがこれを返すと、二項演算子は反対側のメソッドを試す（[07_classes_traits.md](07_classes_traits.md) の「演算子メソッドの手順」）。表示は `NotImplemented` |

### `format` と書式指定の小言語

`format(v, spec)` / f-string の `{v:spec}` / `"{:spec}".format(v)` は同じ解釈です（python_builtins_plan.md のタスク 3-4）。CPython 3.12 と同じ規則・同じエラーの文言:

```text
[[fill]align][sign][z][#][0][width][grouping][.precision][type]
align: < > ^ =    sign: + - (空白)    z: 負の 0 を 0 に    #: 0b/0o/0x・小数点を残す
grouping: , _（_ は 2/8/16 進なら 4 桁ごと）
type: int → b c d o x X n（e f g % は float にして書く）／float → e E f F g G n %（無し: repr、精度つきなら g の変形）／str → s
```

```ar
print(format(1234567, ","), format(255, "#010x"), format(3.14159, ".2f"))   # 1,234,567 0x000000ff 3.14
print(format(12345.678, "e"), format(0.25, ".1%"), format("abc", "*^7"))    # 1.234568e+04 25.0% **abc**
print("{0.x} {1[k]} {2!r:>6}".format(p, {"k": 1}, "s"))                     # 属性・添字・変換
```

- `bool` は空の指定なら `True` / `False`、それ以外は整数として書く（`format(True, ">3")` は `  1`）。
- クラスは `fn __format__(self, spec: str) -> str` で書式を決められる（無ければ空の指定のときだけ `str(x)`、ほかは
  `TypeError: unsupported format string passed to C.__format__`）。
- `str.format` は位置・キーワード・属性（`{0.name}`）・添字（`{0[1]}` / `{d[key]}`）・変換（`!r` / `!s` / `!a`）・
  書式の中の置換フィールド（`{:{w}}`）を受ける。自動と手動の番号は混ぜられない（CPython と同じ文言）。
- `%` 演算子（[03_expressions.md](03_expressions.md) の「文字列の `%` 書式」）の `%e` / `%g` も同じ綴り（`1.234568e+04`）。`%s` は `str(x)`、`%r` は `repr(x)`（`__str__` / `__repr__` を呼ぶ・コンテナの中は `repr`・known_bugs.md の #4。以前はインスタンスが `<T object at 0x..>`、`%r` が `"ab"` / `"5"` だった）。
- ⚠ `complex` の書式指定は未対応（`ValueError: format specifiers for complex numbers are not supported`）。

### 結果の型

結果の型は、引数の型から実行の前に決まります。合わない型の変数へは入れられません（静的なエラー）。

```ar
let raw = {1: "x"}
let s: str = dict(raw)[1]            # dict(raw) は dict[int, str]
let n: int = sum([1, 2])             # sum は要素の型と start の型の広い方
let v: Any = getattr(p, name)        # 名前が実行するまで分からない getattr は Any
```

- `next(it)`・`map(f, xs)`・`set(x)`・`tuple(x)`・`pow(a, b)`・`min` / `max` も同じです。引数の型が `Any` なら結果も `Any` の要素です。
- `list` などを受け取る関数（`sum` / `min` / `max` / `sorted` / `reversed` / `enumerate` / `filter` / `iter` / `next` / `list` / `set` /
  `frozenset`）はテンプレートの関数で、型引数は書かずに引数の型から決まります（open_bugs.md の #201）。宣言は
  `src/built_in_stab/builtins.ars` にあります。

```ar
# fn sum[T](iterable: Iterable[T], start: T = 0) -> T
# fn sorted[T](iterable: Iterable[T], key: Option[function] = None, reverse: bool = False) -> list[T]

let xs: list[float] = []
let zs: list[complex] = []
print(sum(xs), sum(xs, 1), sum(zs))    # 0.0 1.0 0j   足すものが無くても T の値
print(list(map(sum, [[1.5], xs])))     # [1.5, 0.0]   関数の値として渡しても同じ
let m: float = max(xs, default = 0.0)  # default も T
let o: Option[float] = max(xs, default = None)
```

- 型引数を書く形（`sum[float](xs)`）はありません（`TemplateError`）。
- 引数の型が実行の前に分からない呼び出し（`let raw: Any = xs` の `sum(raw)`）は、実行時の `list` の要素の型に合わせます。
- 反復できない数などを渡すと静的なエラーです（`sum(5)` は `NotIterable`）。型が `Any` なら CPython と同じ `TypeError` です。

### 組み込みの名前を値として使う

束縛されていない組み込みの名前は値になります（名前の探索の最後の段・CPython の `builtins` と同じ位置）:

```ar
print(list(map(repr, [1, 2])))          # ['1', '2']
print(sorted(["bb", "a"], key=len))      # ['a', 'bb']
print(isinstance(x, (list, tuple)))
print(len)                               # <built-in function len>
```

---

## 未対応の組み込み

CPython 3.12 の組み込み 153 名のうち、2026-10-20 の時点で次の 34 名は Arrow にありません（`property` は 6-1、`format` は 3-4、`EOFError` は 4-5、`frozenset` /
`bytes` / `UnicodeDecodeError` / `UnicodeEncodeError` は 3-1、`object` は 6-10、`Ellipsis` は 6-11、`NotImplemented` は 6-12 で足した）:

`vars` `dir` `globals` `locals` `eval` `exec` `compile` `__import__` `__build_class__` `__debug__`
`input` `exit` `quit` `help` `breakpoint` `copyright` `credits` `license` `delattr` `aiter` `anext`
`bytearray` `memoryview` `staticmethod` `classmethod` `super`
`BaseExceptionGroup` `ExceptionGroup` `ImportError`
`ModuleNotFoundError` `KeyboardInterrupt` `MemoryError` `StopAsyncIteration` `SystemExit`

- **Arrow のソース**で参照すると、型検査が未定義の名前として静的に弾きます。
- **Python のモジュール**（`import[py]`）は CPython が走らせるので、CPython の組み込みがすべて使えます
  （[10_imports.md](10_imports.md) の「Python モジュール」）。
