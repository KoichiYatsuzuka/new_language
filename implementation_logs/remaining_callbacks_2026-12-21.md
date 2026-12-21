# 残っているコールバックの一覧（2026-12-21・155 個の全部）

コンパイル済みのコード（`.arc`）が呼ぶ `arrow.exe` の関数の、役割・回数・呼ぶコードの例。まとめと未着手のタスクは
[remaining_callbacks_plan.md](../implementation_plans/remaining_callbacks_plan.md)。`54ae68c0`（object_memory_plan.md 4-6 の後）の exe で調べた。

- **名前**は `src/partial_compiler/llvm_codegen/cb_census.rs` の `CB_TABLE` の名前。引数と戻り値の約束は `src/interpreter/native_api/mod.rs` の
  `ArCallbacks`（インタープリターの表・116 個）と `ArRuntime`（実行時の表・39 個。下の「頼り方」が Runtime のもの）の説明にある。
- **頼り方**: Handle = アリーナのハンドルで値を受け渡す・Arena = アリーナの片付け・Bridge = ポインタとハンドルの変換・Interp = 名前で引く・
  Runtime = インタープリターを使わない。
- **箇所**: `gate/` と `examples/` の 286 モジュールの生成 IR にある呼び出しの数（`handle_census.ps1`）。**回数**: `gate/` の正常系 803 件を走らせて
  呼んだ数（`-Dynamic`）。回数が 0 で箇所があるものは、直接の経路が使えなかったときの予備。
- **例**: ファイルの名前の無いものは、例の関数を 1 つのモジュールに書いてコンパイルし、その関数の生成 IR に呼び出し箇所があることを確かめた。
  1 回ずつ走らせて（`AR_CB_COUNT=1`）実際に呼ばれたものは印なし、箇所はあるがその走らせ方では別の経路を通ったものは ※。
  ファイルの名前のあるものは、`gate/` のその関数の生成 IR に箇所がある。
- 確保・解放・連結・`list` の追加などは、生成コードがモジュールの中の関数（`@_ar_list_new` など）で行い、その中の予備の経路がコールバックを呼ぶ。

例で使う宣言:

```python
class P:
    mut x: int
    mut y: float

class Node:
    mut val: int
    mut next: Option[Node]

class Body:                       # b
    mut pos: P
    mut name: str
    fn shift(mut self, let d: int) -> None:
        self.pos.x += d

class Tag:
    mut name: str
    mut ids: list[int]
    mut ok: bool

class Any1:                       # a.v
    mut v: Any

trait Shape:
    fn area(let self) -> float:
        ...

class Sq(Shape):
    mut w: float
    fn area(let self) -> float:
        return self.w * self.w

trait Named:
    mut name: str

class Pet(Named):
    mut age: int
    fn rename(mut self, let n: str) -> None:
        self::Named.name = n
```

### 1. VM との境（入口と出口）

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| MAKE_INT | Handle | 1,859 | 6,695 | 生の `int` を値にしてアリーナへ積む | `return p.x`（VM が呼んだ関数の戻り値） |
| MAKE_FLOAT | Handle | 1,521 | 734 | 生の `float` を値にしてアリーナへ積む | `return s.area()`（同上・`float`） |
| TO_INT | Handle | 2,165 | 1,988 | ハンドルの値から `int` を取り出す | `fn get_num(let xs: list[int], let i: int)` の `i`（VM から来た引数） |
| TO_FLOAT | Handle | 811 | 183 | ハンドルの値から `float` を取り出す | `fn text_of(let f: float)` の `f` |
| STR_BORROW | Bridge | 290 | 12,948 | ハンドルの文字列のポインタを、参照カウントを足さずに読む | `return s + ":" + str(i)` の `s`（VM から来た引数） |
| STR_SLOT_GIVE | Bridge | 404 | 383 | ポインタで持つ `str` をアリーナへ移してハンドルにする | `return s + ":" + str(i)` の戻り値 |
| STR_SLOT_HANDLE | Bridge | 189 | 2,014 | ポインタで持つ `str` をアリーナへ積む（参照を 1 つ足す） | `self::Named.name = n`（trait の書き込みへ `str` を渡す） ※ |
| OBJ_TO_HANDLE | Bridge | 3,162 | 3,705 | ポインタで持つオブジェクトをアリーナへ積む | `return xs`（ポインタで作った `list[int]` を返す） |
| OBJ_GIVE_HANDLE | Bridge | 323 | 280 | 持っているポインタの参照をアリーナへ移す | `return P(i, 1.0)` |
| HANDLE_OBJ | Bridge | 459 | 8,050 | ハンドルからオブジェクトのポインタを借りる | `for x in xs:`（`xs: list[int]` の引数） |
| TAGGED_HANDLE | Bridge | 31 | 77 | タグ付きの 16 バイトの値をアリーナへ積む | `for x in xs: acc += inc(x)`（`xs: list[Union[int, None]]`） |
| HANDLE_TAGGED | Bridge | 9 | 39 | ハンドルの値をタグと中身に分ける | `return inc(maybe(i))`（`maybe` は `Union[int, None]` を返す） |
| INST_BLOCK | Handle | 6,547 | 5,653 | ハンドルのインスタンスのブロックのポインタを取る（クラスも確かめる） | `return p.x`（`p: P` は VM から来た引数） |

### 2. アリーナの片付け

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| ARENA_SAVE | Arena | 4,250 | 17,498 | 今の保存点（積んだ数）を取る | `return writes(b, p)`（呼び出しの前） |
| ARENA_COMPACT | Arena | 4,726 | 15,692 | 保存点まで巻き戻す（残す値は 1 つまで） | `return writes(b, p)`（呼び出しの後） |
| COMPACT_MANY | Arena | 308 | 25,329 | 保存点まで巻き戻し、残す値を複数選ぶ | `for i in range(1, n): head = Node(i, head)`（反復ごと） |

### 3. フィールドの読み書き

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| GET_ATTR_IC | Handle | 1,724 | 3,927 | フィールドを名前で読む（箇所ごとに位置を覚える） | `return p.v`（`v: Any`） |
| GET_INT_FIELD_IC | Handle | 1,313 | 133 | `int` のフィールドを読む（ポインタの経路から外れたとき） | `self.pos.x += d`（最初の 1 回） |
| GET_FLOAT_FIELD_IC | Handle | 1,298 | 178 | `float` のフィールドを読む（同上） | `return self.w * self.w` ※ |
| ASSIGN_ATTR_IC | Handle | 545 | 2,150 | フィールドへ書く | `b.pos = p`（`p` は引数） |
| ASSIGN_INT_FIELD_IC | Handle | 792 | 55 | `int` のフィールドへ書く（ポインタの経路から外れたとき） | `self.pos.x += d`（最初の 1 回） |
| ASSIGN_FLOAT_FIELD_IC | Handle | 599 | 47 | `float` のフィールドへ書く（同上） | `class P` の合成した `__init__` の `self.y = y` ※ |
| ASSIGN_ATTR_FRESH | Handle | 121 | 358 | 作りたての値をフィールドへ移す | `a.v = [1, 2]`（`v: Any`） ※ |
| ASSIGN_PATH_IC | Handle | 1 | 1 | `a.b.c = v` を 1 回で書く（凍らせたレシーバなど） | `c.pos.x = 33.0`（`c` は `b.copy()`）（`gate/ffi/test_modules/native_new_objects_module.ar` の `frozen`） |
| ATTR_BLOCK | Handle | 743 | 636 | 入れ子のレシーバ `a.b` のブロックのポインタを取る | `self.pos.x += d` の `self.pos` |
| ATTR_BLOCKS | Handle | 0 | 0 | 同じ親の入れ子のレシーバをまとめて取る | （箇所なし・`ATTR_BLOCK` と生成コードの読みに置き換わった） |
| NUM_FIELD_PTR | Handle | 6 | 2 | 数のフィールドのポインタを取る（書く用） | `Counted.copies += 1`（`static mut`）（`gate/ffi/test_modules/borrow_inline_hook_module.ar` の `__copy__`） |
| NUM_FIELD_READ_PTR | Handle | 0 | 0 | 数のフィールドのポインタを取る（読む用） | （箇所なし） |
| GET_TRAIT_ATTR | Handle | 22 | 19 | `obj::Trait.f` を読む | `return p::Named.name` |
| ASSIGN_TRAIT_ATTR | Handle | 49 | 116 | `obj::Trait.f = v`（ポインタで書けないとき） | `self::Named.name = n` ※ |
| CHECK_PY_ATTR | Handle | 9 | 18 | Python のオブジェクトの属性を宣言の型と照らす | `mut w: float = pm.whole`（`import[py]` の変数）（`gate/ffi/test_modules/native_py_declared_reads_module.ar` の `whole`） |

### 4. 生成

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| CONSTRUCT | Handle | 0 | 0 | `Class(..)`（クラスを名前で引く） | （箇所なし・`CONSTRUCT_IC` に置き換わった） |
| CONSTRUCT_IC | Handle | 582 | 0 | `Class(..)`（箇所ごとにクラスを覚える・確保のコールバックが断ったとき） | `return P(i, 1.0)` ※ |
| CONSTRUCT_ARGS | Handle | 387 | 3,918 | `Class(..)`（数の引数をボックスに入れない） | `raise ValueError("neg")` の `ValueError(..)` |
| CONSTRUCT_ARGS_BUILT | Handle | 130 | 0 | 同上（引数が生成の式） | `Body(P(i, 1.0), "b")` ※ |
| NEW_INSTANCE | Handle | 431 | 5,981 | 引数を入れる前のインスタンスを作り、アリーナに積む | `head = Node(i, head)` |
| INIT_SLOTS | Handle | 63 | 3,825 | `NEW_INSTANCE` の残りの引数を格納する | `head = Node(i, head)` の `head` |
| ALLOC_INSTANCE | Interp | 452 | 356 | インスタンスを作りポインタで返す（箇所の最初の 1 回だけ・クラスを名前で引く） | `return P(i, 1.0)` |
| ALLOC_INSTANCE_DESC | Runtime | 96 | 0 | 型記述子だけでインスタンスを作る（mimalloc を直接呼べないとき） | `return P(i, 1.0)`（2 回目から・予備の経路） ※ |
| INIT_SLOTS_AT | Handle | 30 | 4,165 | ポインタで持つインスタンスの残りの引数を格納する | `Tag("t" + str(i), [i], True)` の `[i]` |

### 5. 束縛の複製

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| BIND_VALUE | Handle | 678 | 5,608 | `let` / `mut` の束縛で値を写す | `let q = p`（`p` は `mut`） |
| LET_FROM_NAME | Handle | 5 | 4 | 大域の名前から `let` へ（可変か実行時に決める） | `let a = G`（`mut G: list[int]`） |
| REASSIGN_VALUE | Handle | 26 | 3,242 | 再代入で値を写すか決める | `head = Node(i, head)` |
| BORROW_OR_COPY | Handle | 324 | 2,345 | `let` 仮引数へ渡す `mut` の値を、写すか同じ値を使うか決める | `return writes(b, p)`（`b` は `mut`） |
| COPY_FRESH | Handle | 45 | 176 | `let` 仮引数へ渡す作りたての値（共有していなければ写さない） | `return read_tag(Tagged(3, 0))`（`gate/ffi/test_modules/native_let_param_copy_module.ar` の `from_temporary`） |
| SET_FRESH | Handle | 9 | 4 | 次の呼び出しの引数のうち作りたてのものに印を付ける | `n.relabel("w" + str(i))`（`gate/ffi/test_modules/native_slot_reads_module.ar` の `snap_len`） |
| COPY_LET_SELF | Runtime | 115 | 10,736 | `let self` のレシーバを写し、ポインタで返す | `return b.total(b)`（`b` は `mut`・`total(let self, mut other)`） ※ |
| COPY_FOR_STORE | Runtime | 19 | 241 | インスタンスを格納のために写し、ポインタで返す | `cur = cur.next`（連結をたどるループ） |
| COPY_NUM_LIST | Runtime | 17 | 61 | 数の `list` を写し、ポインタで返す | `Tag("t", ids, True)`（`ids` は `mut` の `list[int]`） |

### 6. 名前・値による呼び出し

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| METHOD_GUARD | Handle | 622 | 558 | レシーバのクラスが思ったとおりか確かめる | `return s.area()`（`s: Shape` は trait） |
| CALL_METHOD_IC | Handle | 483 | 3,180 | メソッドを名前で呼ぶ | `s.remove(k)`（`s: set[int]`） |
| EXPECT_RET | Handle | 201 | 0 | 名前で呼んだ結果を宣言の数として開ける | `return s.area()`（クラスが外れたとき） ※ |
| CALL_FN | Handle | 72 | 996 | 関数の値を呼ぶ | `return f(x)`（`f: function`） |
| FN_TYPED_PTR | Handle | 26 | 48 | 関数の値から、数で受け渡す入口のポインタを取る | `return f(x)`（`f: function[int]->int`） |
| TYPED_ERROR | Runtime | 26 | 3 | その入口が出した例外をスレッドの状態へ積む | `return f(x)`（`f` が例外を出したとき） ※ |
| EXPECT_NUM | Handle | 65 | 1,115 | ボックスの値を宣言の数として取り出す | `return f(x)`（`f` が VM の関数のとき） |

### 7. 組み込みの関数・メソッド

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| CALL_BUILTIN | Handle | 71 | 71 | 組み込みの関数を名前で呼ぶ | `return repr(x)` |
| CALL_FAST_BUILTIN | Handle | 180 | 1,494 | 組み込みの関数を番号で呼ぶ | `return abs(x)`（`x: Any`） |
| NUM_OF | Handle | 17 | 35 | `int(x)` / `float(x)` / `ord(x)` の結果を数で返す | `return int(x)`（`x: Any`） |
| LEN | Handle | 452 | 16,192 | `len(x)` | `return len(a)`（`a` は `let` の `list[int]`） |
| CALL_METHOD_FAST | Handle | 59 | 156 | 組み込みの値のメソッドを番号で呼ぶ | `return ",".join(parts)` |
| CALL_METHOD_FAST_LIT | Handle | 35 | 66 | 同上（文字列のリテラルの引数を積まない） | `return s.replace("-", a)` |

### 8. 演算・判定

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| BINOP | Handle | 144 | 294 | 型の決まらない・ポインタにしていない演算 | `return a + b`（`list[int]` どうし） |
| UNOP | Handle | 2 | 0 | 単項演算（クラスの演算子を直接呼べないとき） | `return -t`（`t: T` は `__neg__` を持つ） ※ |
| COND_BINOP | Handle | 102 | 443 | 比較の真偽を返す | `return a === b` |
| IS_TRUTHY | Handle | 66 | 62 | 真偽を判定する | `return bool(x)`（`x: Any`） |
| IS_TYPE_IC | Handle | 148 | 997 | `x is T` | `return s is Sq`（`s: Shape`） |
| ENUM_MEMBER_IC | Handle | 13 | 19 | enum のメンバーを読む | `return Color.RED` |
| EQ_ENUM_MEMBER | Handle | 17 | 53 | `値 == メンバー` | `return c == Color.GREEN` |

### 9. 大域の変数

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| GET_GLOBAL_IC | Handle | 218 | 4,799 | モジュールの大域を読む | `return label`（`mut label: str`） |
| GET_GLOBAL_NUM | Interp | 12 | 37 | 数の大域を読む | `return counter`（`mut counter: int`） |
| MAKE_CELL | Handle | 0 | 0 | 捕捉した変数の入れ物を作る | `__make_cell(v)`（内部の組み込み・一覧のモジュールに箇所なし） |
| GET_CELL | Handle | 0 | 0 | 入れ物を読む | `__get_cell(c)`（同上） |
| SET_CELL | Handle | 0 | 0 | 入れ物へ書く | `__set_cell(c, v)`（同上） |

### 10. 容器を作る・足す

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| MAKE_LIST | Handle | 31 | 340 | ハンドルの配列から `list` を作る | `return for i in range(n) -> list[str]:`（結果の `list`） |
| MAKE_TUPLE | Handle | 0 | 0 | ハンドルの配列からタプルを作る | （箇所なし・`MAKE_SEQ` に置き換わった） |
| MAKE_DICT | Handle | 7 | 308 | `dict` のリテラル | `return {"k": a}`（値が `list[int]`） |
| MAKE_DICT_OF | Handle | 31 | 954 | `dict` のリテラル（値の配列の種類つき） | `return {k: 1}` |
| MAKE_SEQ | Handle | 324 | 4,346 | タプル・set・種類の無い `list` のリテラル | `return (a, "t")` |
| MAKE_SEQ_OF | Handle | 382 | 3,016 | 種類の決まった `list` のリテラル | `return [a, a + 1]` |
| LIST_APPEND | Handle | 18 | 62 | `loop_yield` の値を足す | `loop_yield "v" + str(i)` |
| LIST_PUSH | Handle | 127 | 260 | `xs.append(v)`（ハンドルの値） | `xs.append(s)`（`s: str` は引数） |
| LIST_PUSH_NUM | Handle | 116 | 2,257 | `xs.append(数)`（リストがハンドル） | `G.append(9)`（`G` は大域） |
| LIST_PUSH_AT | Handle | 122 | 193 | `xs.append(v)`（リストがポインタ） | `ps.append(p)`（`p: P` は `let` の引数） |
| LIST_PUSH_NUM_AT | Handle | 231 | 273 | `xs.append(数)`（リストがポインタ・容量が足りないとき） | `xs.append(v)`（`xs: list[int]`） |
| LIST_PUSH_OWNED | Handle | 56 | 65 | 作りたてのインスタンスを足す（容量が足りないとき） | `ps.append(P(i, 0.0))` ※ |
| LIST_PUSH_TEXT | Runtime | 76 | 35,927 | ポインタで持つ `list[str]` へ文字列を足す | `xs.append("w" + str(i))`（`xs` はローカル） |
| PUSH_TEXT | Handle | 96 | 22 | ハンドルの `list[str]` / `set[str]` へ文字列を足す | `xs.append("w" + str(i))`（`xs` は引数） |
| SET_ADD_NUM | Handle | 12 | 0 | `s.add(n)`（`set` がハンドル・下が断ったとき） | `s.add(k)`（`s: set[int]`） ※ |
| SET_ADD_NUM_AT | Runtime | 12 | 2,259 | `s.add(n)`（`set` のポインタ） | `s.add(k)`（`s: set[int]`） |
| SET_ADD_TEXT_AT | Runtime | 3 | 3 | `s.add(文字列)`（`set` のポインタ） | `s.add("k" + str(i))` |
| ALLOC_LIST | Runtime | 142 | 151 | 空の `list` を作りポインタで返す | `mut xs: list[str] = []` |
| ALLOC_COLL | Runtime | 22 | 24 | 空の `dict` / `set` を作りポインタで返す | `mut d: dict[str, int] = {}` |
| DICT_PUT_AT | Runtime | 20 | 349 | ローカルの `dict` へ書く | `d["y"] = 2` |
| SET_ADD_AT | Runtime | 29 | 3,559 | ローカルの `set` へ足す | `s.add(k)`（`mut s: set[str] = set()`） |
| TAGGED_OF | Runtime | 16 | 6,113 | タグ付きのフィールドへ入れる小さな容器を作る | `a.v = (k > 2, k == 0)`（`v: Any`） |

### 11. 容器を読む・書く

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| SUBSCRIPT | Handle | 4 | 8 | `obj[key]`（キーがハンドル） | `return d[k]`（`d: dict[str, str]`） |
| SUBSCRIPT_KEY | Handle | 287 | 13,075 | `obj[key]`（生のキー） | `return xs[i]`（`xs: list[str]`） |
| SUBSCRIPT_NUM | Handle | 253 | 470 | `obj[key]` の数 | `return d[k]`（`d: dict[str, int]`） |
| SUBSCRIPT_LIT_NUM | Handle | 54 | 39 | `d["リテラル"]` の数（ポインタの検索が決められないとき） | `return d["a"]` ※ |
| SUBSCRIPT_SLICE | Handle | 57 | 110 | `xs[b:e:s]` | `return xs[1:s]` |
| SET_ITEM | Handle | 167 | 329 | `obj[key] = v` | `xs[i] = "new"` |
| SET_SLICE | Handle | 13 | 13 | `xs[b:e] = v` | `xs[0:1] = [7, 8]` |
| ELEM_NUM_PTR | Handle | 69 | 651 | 数の要素のポインタを取る | `d[i] = i`（`d: dict[int, int]`） |
| CONTAINS_KEY | Handle | 72 | 104 | `key in 容器`（ポインタの検索が決められないとき） | `return k in s`（`s: set[int]`） |
| COLL_FIND_AT | Runtime | 53 | 106 | ローカルの `dict` / `set` の中の位置を探す | `return d[k]`（`d` はローカル） ※ |
| COLL_LEN_AT | Runtime | 13 | 5 | ローカルの `dict` / `set` の要素の数 | `return len(s)`（`s` はローカル） |
| LIST_LEN | Runtime | 4 | 3,005 | ポインタで持つ `list` の長さ | `return len(xs)`（`xs: list[str]` はローカル） |
| FLAT_DATA_PTR | Handle | 19 | 206 | `fixed_list` の数の並びの先頭 | `for p in ps: t += p.x`（`ps: fixed_list[P]`） ※ |
| FLAT_LEN | Handle | 19 | 206 | `fixed_list` の要素の数 | 同上 ※ |
| UNPACK | Handle | 95 | 261 | タプルを分解する | `let a, let b = t`（`t: Any`） |
| KEY_SEEDS | Runtime | 13 | 3 | 辞書のハッシュの種のポインタ | `return k in s`（`s: set[int]`・要素が多いとき、DLL で最初の 1 回） ※ |

### 12. `for` の反復

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| ITER_BEGIN | Handle | 115 | 152 | 反復を始める（要素を全部積むか、1 つずつ） | `for a, b in ps:`（`list[tuple[float, float]]`） |
| ITER_BEGIN_AT | Handle | 12 | 27 | 同上（フィールドの `list` のポインタから） | `for x in self.f:`（`gate/ffi/test_modules/native_concat_module.ar` の `__add__`） |
| ITER_BEGIN_NUM | Handle | 78 | 147 | 数の `list` の反復を始める（ハンドル） | `for x in xs:`（`list[Union[int, None]]`） |
| ITER_BEGIN_NUM_AT | Handle | 89 | 172 | 数の `list` の反復を始める（ポインタ・並びを直接読めないとき） | `for x in xs:`（`xs: list[int]`） ※ |
| ITER_BEGIN_ITEMS | Handle | 10 | 14 | `d.items()` の反復を始める | `for k, v in d.items():` |
| ITER_BEGIN_PINNED | Handle | 16 | 455 | インスタンスの `list` の反復（要素を積まない・ハンドル） | `for v in vs -> list[float]: loop_yield v.x * 2.0`（`gate/ffi/test_modules/for_handle_run_module.ar` の `doubled`） |
| ITER_BEGIN_PINNED_AT | Handle | 126 | 267 | 同上（ポインタから） | `for p in ps:`（`ps: list[P]`） |
| ITER_NEXT_AT | Handle | 269 | 108 | 次の要素を取る | `for x in s:`（`s: set[int]`） |
| ITER_DROP | Handle | 876 | 1,192 | ループを抜けたら反復の状態を捨てる | `for x in s:` の出口 |

### 13. 文字列

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| MAKE_STR | Handle | 9 | 0 | 文字列を作ってアリーナに積む | `"x" * k`（連結の中・領域で受けられないとき） ※ |
| MAKE_STR_IC | Handle | 483 | 3,166 | 文字列のリテラルを積む（箇所ごとに使い回す） | `return [a, "z"]` |
| STR_LIT_INTO | Runtime | 97 | 0 | リテラルを `str` の領域へ書く（予備の経路） | `mut s = "a"` ※ |
| STR_OF_INT | Handle | 42 | 1,394 | `str(int)` | `return [str(a), str(b)]` の `str(a)` |
| STR_OF_FLOAT | Handle | 19 | 49 | `str(float)` | 同上の `str(b)` |
| STR_CONCAT | Handle | 192 | 1,166 | 連結の結果をアリーナに積む | `loop_yield "v" + str(i)` |
| STR_CONCAT_AT | Handle | 86 | 3,563 | 同上（部分にフィールドの `str` のポインタを含む） | `return "-" + self.s` |
| STR_CONCAT_INTO | Runtime | 117 | 503 | 連結を `str` の領域へ書く（`float` の部分など） | `return str(f)` |
| STR_CONCAT_INTO_H | Handle | 171 | 594 | 同上（部分にハンドルを含む） | `return echo(s) + echo(s)` ※ |
| STR_CHAR_AT | Handle | 8 | 25 | `s[i]` の文字をアリーナに積む | `return s[-1] == "z"` |
| STR_CHAR_INTO | Runtime | 8 | 21 | `s[i]` の文字を `str` の領域へ書く | `return s[-1]` |
| STR_CHAR_INTO_H | Handle | 0 | 0 | 同上（`s` がハンドル） | （一覧のモジュールに箇所なし・`str_locals.rs` が出しうる） |
| INT_OF_TEXT | Runtime | 9 | 40 | `int(s)`（生成コードが読めない形のとき） | `return int(s)`（`s: str`） ※ |
| TEXT_ALLOC | Runtime | 117 | 0 | 文字列のボックスを確保する（mimalloc を直接呼べないとき） | `s += "b"`（予備の経路） ※ |

### 14. 例外

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| RAISE_AT | Runtime | 140 | 3,450 | `raise <例外>` を積む | `raise ValueError("neg")` |
| RAISE_VALUE | Handle | 140 | 0 | 同上（値がインスタンスでない・裸の `raise` の予備） | `raise ValueError("neg")`（予備の経路） ※ |
| RERAISE | Runtime | 149 | 41 | 裸の `raise` | `except ValueError: raise` |
| CATCH_PENDING | Runtime | 143 | 3,503 | `except` に入る | `try: return check(i)` の `except` |
| CATCH_EXCEPTION | Handle | 143 | 82 | 同上（文字列や CPython の例外） | 同上（予備の経路） ※ |
| HANDLED_IS | Runtime | 133 | 4,041 | `except E` を型記述子で照らす | `except ValueError as e:` |
| EXC_MATCH | Handle | 135 | 10 | `except E` を名前で照らす | 同上（予備の経路） ※ |
| HANDLED_ADDR | Runtime | 219 | 2,326 | 捕まえた例外のポインタ | `except ValueError as e:` の `e` |
| END_HANDLING | Runtime | 659 | 3,503 | `except` を抜ける | `except` の本体の終わり |
| PUSH_FRAME | Runtime | 17,241 | 1,542 | 例外が通ったフレームの位置を足す | `return check(i)`（`check` が例外を出したとき） |
| EXC_PENDING | Runtime | 5,587 | 146 | 例外が積まれているか | VM から呼ぶ入口（`Body.shift` など） ※ |
| ZERO_DIV | Runtime | 63 | 39 | `ZeroDivisionError` を積む | `return a // b` ※ |
| INT_OVERFLOW | Runtime | 2,447 | 34 | `OverflowError` を積む | `return a * b` ※ |

### 15. 参照カウントと、読み込みのときに 1 回だけ写すもの

| 名前 | 頼り方 | 箇所 | 回数 | 役割 | 呼ぶコードの例 |
|---|---|---|---|---|---|
| OBJ_RC_SLOW | Runtime | 1,278 | 25,855 | 参照カウントの低速パス（最後の参照・タスクと共有中） | `mut s: set[str] = set()` の後始末 |
| DROP_TAGGED | Runtime | 177 | 3,507 | タグ付きのスロットの前の値を手放す | `a.v = 3`（`v: Any`・前の値が容器のとき） ※ |
| LIVE_TASKS | Runtime | 286 | 213 | 走っているタスクの数のポインタ | モジュールを読み込むとき |
| COPY_HOOKS | Runtime | 286 | 213 | `__copy__` を持つクラスがあるかのフラグのポインタ | 同上 |
| OBJ_MALLOC | Runtime | 286 | 213 | 確保の関数（`mi_malloc`）のポインタ | 同上 |
| OBJ_FREE | Runtime | 286 | 213 | 解放の関数（`mi_free`）のポインタ | 同上 |
| LIST_DESC | Runtime | 286 | 213 | `list` の型記述子のポインタ | 同上 |
