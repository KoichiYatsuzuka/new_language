# 静的型検査の再設計

**状態**: 設計確定（実装未着手）。決定 **D-1〜D-14** すべて確定済み。判断待ちなし
**起票**: 2026-09-12
**前提文書**: [type_binding_enforcement_plan.md](../implementation_plans/type_binding_enforcement_plan.md)（個別バグ修正キャンペーン 0-1〜A-4 の記録と型義務の棚卸し）
**進捗計**: `scripts/type_obligations.ps1`（型義務 **114 件**・着手時点 **STATIC 34%** → 現在 **64%**）

## 採番の規則

⚠ **3 つの名前空間だけを使う。混ぜないこと。**

| 名前空間 | 形 | 対象 |
|---|---|---|
| **決定** | `D-1` 〜 `D-14` | 仕様上の決定。§1。**単一採番**（旧 `U-x` / `R-x` は統合した） |
| **タスク** | `1.1` / `2.3` のような **フェーズ.連番** | 実装作業。§3。フェーズ番号が依存順を表す |
| **検体** | `B1` / `O9` / `K4` 等 | `scripts/type_obligations/*.ar` のファイル名に焼いてある**別物**。義務の識別子であってタスクではない |

旧採番（`T-x` / `U-x` / `R-x` / `L-x` / `S-x`）からの対応は §6。

---

## 0. なぜ再設計するか（実測）

0-1〜A-4 で 16 件の型検査の穴を塞いだが、**同じ密度で穴が再生する**。原因を測るために
型義務を数え上げた（`src/ast.rs` の `Stmt` 40 / `Expr` 30 バリアントから機械的に導出）。

| 判定 | 件数 | 意味 |
|---|---|---|
| `STATIC` | 39 | 静的検査がある |
| `RUNTIME` | 26 | その実行経路を踏まなければ見逃す |
| **`NONE`** | **49** | **無検査**。黙って不整合な型が通る |

**静的に検査されているのは 34%。** 原因は 3 つで、どれも個別修正では閉じない。

### 原因① `Unresolved` が万能受容体

`type_matches_exact`（`type_check/type_utils.rs`）の冒頭が
`if *arg_ty == InferredType::Unresolved { return true; }`。
**1 箇所の推論漏れが下流の全義務を無効化する。** `NONE` の大半がこれに帰着する。

既知の発生源（すべて実測）:

| 源 | 実害 |
|---|---|
| テンプレート実体化 `Box[str]("s")` | `let x: int = Box[str]("s")` が通る |
| 関数値 `wrong`（`fn` を名前で参照） | `let x: int = wrong` が通る |
| enum メンバー・`.value` | `let s: str = E.A.value` が通る |
| **組み込み関数の戻り値**（`float()`/`len()`/`str()`/`int()`） | `let s: str = float(n)` が通る |
| コレクションリテラルの要素型崩れ（原因②） | 下記 |

### 原因② 推論が「揃わなければ要素型を捨てる」— 捨てた形が何にでも適合する 【✅ タスク 2.7 で解消】

`Expr::List`（`type_check/infer.rs:20-32`）は要素型が一致しないと素の `List` に落とし、
素の `List` は `is_list_like` 規則で `ListOf(任意)` と適合する。**捨てることが「何でも通す」になる。**
実測: `[1, "s"]` が `list[int]` にも `list[str]` にも `list[float]` にも通る。`Set`/`Dict` も同じ。

### 原因③ 検査が AST の地点ごとの手書きで、数え上げる仕組みが無い

`infer()` が「型を返す」と「部分木を歩いて診断を出す」を兼ねているため、
`self.infer(e);` と結果を捨てる書き方が**正当な場合と義務忘れの場合で区別が付かない**
（実測 **19 箇所**が結果を捨てている）。`InferredType` は `#[must_use]` でもないので
コンパイラは何も言わない。0-1〜A-4 で塞いだ 16 件はすべてこの形だった。

### 付随1: 適合判定の独立実装が 4 本ある

| 実装 | 場所 | 用途 |
|---|---|---|
| `type_matches_exact` | `type_check/type_utils.rs` | 静的検査 |
| `value_matches_type_ann` | `interpreter/ops/typecheck.rs:133` | 実行時（注釈文字列） |
| `value_is_type` | `interpreter/ops/typecheck.rs:219` | 実行時（型名） |
| `TypeTag::matches` | `vm/op.rs:45` | VM 高速経路 |

すでに食い違っている（`Optional[` を実行時だけ受ける／`uint` の扱い）。

### 付随2: 「型検査が嘘をつく」箇所が 2 件ある

静的に通したうえで実行時に別の型が居座る。取りこぼしより悪い。

| # | 箇所 | 実測 |
|---|---|---|
| 1 | **`__cast__[T]` を受理して変換しない** | `let x: int = Conv(5)` → `x` に `Conv` が入り `x + 1` が実行時に爆発 |
| 2 | **`and`/`or` の静的結果型が `Bool` なのに実行時は被演算子を返す** | `let r: bool = a and b`（a,b は int）→ `r` に `2` が入る |

---

## 1. 決定事項（D-1 〜 D-14）

### D-1 型検査を 3 種に分ける

煩雑化（度重なる仕様変更でコードが散ること）を防ぐのが目的。

| Kind | 内容 |
|---|---|
| **Kind 1** | 実型が期待型と**同一**、または期待型へ**自明キャスト可能**であること |
| **Kind 2** | 実型が期待型へ**アップキャスト可能**であること（trait / protocol / Intersection が期待型のとき） |
| **Kind 3** | 実型が、**オーバーロードされた演算子が許可する型**に合致する、またはそのクラスへアップキャスト可能であること |

**場所（検査地点）× 型の種類**で Kind を使い分ける（§2 の義務表）。

⚠ **D-5 で自明キャストを廃止するため、Kind 1 は実質「同一のみ」になる。**
「自明キャスト」の枠は `fixed_list → list` のような将来の拡張のために残すが、
**許可する関係を増やすときは必ず変換挿入地点を併せて定める**（D-7 の原則）。

### D-2 型検査は型式解決後に行う

`alias` の展開・`new_type` の同定・テンプレートの具体化・`Intersection`/`Result`/`Union` の
構造化を**先に**済ませ、検査は解決後の型に対して一様に適用する。

⚠ これにより既存バグが閉じる。現在 `resolve_declared_type`
（`type_check/stmt/resolve.rs:184`）は `Intersection` と `Result` の注釈について
**「注釈自身の妥当性」だけ検査して右辺と照合せずに early-return** している
（`let v: Intersection[Alpha, Beta] = OnlyAlpha(..)` と `let r: Result[int,str] = 1.5` が通る。
ARG/RET では捕まるので、原因がこの関数であることの証拠になっている）。→ タスク **1.1**

### D-3 方向はアップキャストのみ（ダウンキャスト不許可）

実行時検査なしのダウンキャストは不健全。現在も `let back: Impl = t`（trait 変数から
具体クラスへ）は静的に弾いている（実測）。この挙動を保つ。

⚠ これにより原因②が閉じる。`list` → `list[int]` は**ダウンキャスト**（情報の増加）なので
禁止される。現在は `(List, ListOf(_)) => true` の**双方向**特例があり、これが
「要素型を捨てると何でも通る」の実装本体になっている。→ タスク **4.1**

### D-4 現在 `Unresolved` になっているものにも 3 分類を適用する

⚠ そのため**先に推論を埋める**（フェーズ 2）。原因①の表にある源はいずれも
「決定できない」のではなく**決定を試みていない**。情報の在処は実測で確認済み:

| 式 | 情報の在処 |
|---|---|
| `Box[str]("s")` | `call_check.rs:203` が `name` と `type_args` を**既に手元に持ち、引数検査に使っている**のに結果型だけ捨てる。`InferredType::GenericInstance`（A-2 で新設済み）がそのまま使える |
| `wrong`（`fn` 名参照） | `infer.rs:71` の `Expr::Ident` が**変数スコープだけ**を引く。レジストリの `fn_sigs` に引数・戻り値が揃っており `InferredType::Function`（既存）も表現力を持つ |
| `Color.Red` / `.value` | `registry/builder.rs:227` は `enum_item_<name>` を名前登録するだけで `value` フィールドを登録しない。`.value` は言語規則として `int`（実行時 `build_enum_classes` が強制） |

### D-5 暗黙キャスト（`int → float`）を廃止する

代わりに `int` の**組み込み float キャスト関数**を使う。

⚠ **`float(n)` は既に存在し `3.0` を返す**（実測）。`n => float` は使えない
（`=>` はインスタンスと `new_type` 専用）ので受け皿は `float()`。

#### 実測（暗黙 `int → float` を一時的に外して計測）

| 項目 | 実測値 |
|---|---|
| 壊れた例題 | **9 件** |
| うち**本キャンペーンで追加**した例題（拡大の実演が目的） | **8 件** |
| **キャンペーン以前から存在**した例題 | **1 件**（`examples/interop/cpp_default_arg_native_call.ar` #56 の既定値 1 行） |
| 現在、昇格を実際に行っている実装地点 | **33 箇所** |
| 昇格の可否を持つ適合判定の独立実装 | **4 本** |

⇒ 廃止により **33 箇所の変換地点が 0 になり**、「受理したなら変換地点がある」という
不変条件が自明に保たれる。`mut`（書き戻し）引数の例外（0-B2 で
`cpp_prim_ptr_int_arg_type_mismatch` を落とした件）も不要になる。
⚠ 実測後にソースは md5 照合して完全復元済み（ゲート同値を確認）。

### D-6 組み込み関数にも戻り値型を持たせて検査する

⚠⚠ **D-5 の前提。** 型検査側に組み込みのシグネチャ表が**存在しない**（実測）:

| 式 | 結果 |
|---|---|
| `let f: float = float(n)` | 通る（ただし `float` だからではなく `Unresolved` だから） |
| **`let s: str = float(n)`** | ⛔ **通る** |
| `let s: str = len([1, 2])` / `let n: int = str(1)` / `let s: str = int("3")` | ⛔ 通る |

`registry/builder.rs` にあるのは `BUILTIN_NEW_TYPES` の 3 件だけ。このまま D-5 を入れると
全ての変換が**無検査の式**を経由し、**穴が閉じずに移動する**。→ タスク **2.4**（4.2 と同時）

### D-7 暗黙キャスト不可なキャストは `=>` を強制する

組み込みで許されていないキャストは**キャスト演算子の使用を強制**する。
⇒ `type_matches_exact` 末尾の `__cast__[T]` による受理をやめる（付随2 の 1 件目）。

⚠ **原則**: 許可する非同一関係には**変換を挿入する地点**が必ず対応する。
対応が無い行は「受理するが変換しない」＝型検査が嘘をつく状態。
⚠ `fixed_list → list` を将来許すなら `Value::FrozenList` → `Value::List` の実変換が必要
（現在は許していない。許されているのは `list_like` へだけ）。さらに `mut list` 引数へ
渡すと凍結リストへの書き戻しになるので禁止。

### D-8 `+=` は加算演算子と代入演算子の**二回**の型検査を経る

`x += v` の義務は「`typeof(x + v)` が `typeof(x)` へ代入可能」。
右辺 `v` を左辺型と照合するだけでは**両方向にずれる**（実測の反例）:

```arrow
class Vec:
    mut n: int
    fn __add__(self, let other: Vec) -> str:   # 戻り値が Vec ではない
        return "oops"
mut v = Vec(1)
v += Vec(2)
print(v)        # oops   ← Vec 変数に str が入る（現状は無検査）
```

⇒ 検査 1（Kind 3: `x + v`）→ 結果型 `R` → 検査 2（Kind 1: `R` → `typeof(x)`）。

### D-9 Kind 3 は「可否」だけでなく**結果型**を返す

- **組み込み演算子**: 要素型を**合成**する
- **クラス**: `__add__` 等の**宣言戻り値型**を使う

⚠ 結果型が粗いと**正しいコードが落ちる**（実測で確認した要件）:

| 結果型の精度 | `list[int] += list[int]` | `list[int] += list[str]` |
|---|---|---|
| 素の `list` を返す | ⛔ 誤って弾く | ✅ 弾く |
| `list[int]` / `list[int,str]` の合成を返す | ✅ 通す | ✅ 弾く |

⚠ 演算子メソッドは **15 種が実在**する:
`__add__ __sub__ __mul__ __mod__ __pow__ __eq__ __ne__ __lt__ __le__ __gt__ __ge__ __neg__ __contains__ __cast__ __call__`。
`__eq__`/`__ne__` が `==`/`!=`、`__contains__` が `in` を担う。

### D-10 `and` / `or` の結果型を**被演算子型の join** にする

付随2 の 2 件目の解消。**実行時の意味論は変えない**（被演算子を返す Python 流を維持）。

現在は型検査が `And`/`Or` を無条件 `Bool` と宣言する（`type_check/binop.rs` の
`infer_binop_result`）のに実行時は被演算子を返すため、**静的に通して実行時に嘘になる**:

```arrow
let a: int = 1
let b: int = 2
let r: bool = a and b    # 静的には通る（And -> Bool と宣言されているため）
print(r)                 # 2   ← bool 変数に int が入る
```

⇒ `bool and bool → bool`、`int and int → int`、`int and str → 両者の join`。
これで `if a and b:`（非 bool）が **D-12 の条件検査で静的に落ちる**。
⚠⚠ **D-12 はこれが前提。** 結果型が `Bool` と宣言されている限り、条件を `bool` 厳密に
しても `if a and b:` は静的に通ってしまう。
⚠ `Any` / `Union` の被演算子は `check_binop` が必ずエラーを報告するので、
そこで `Unresolved` になるのは**報告済みエラーの下流**（塞ぐ対象ではない・旧 2.6 を取り下げた）。

### D-11 空のコレクションリテラルは `list[⊥]`、注釈なしの束縛は `list[Any]`

| 形 | 型 | 根拠 |
|---|---|---|
| `[]` そのもの | **`list[⊥]`** | 要素型が下端。あらゆる `list[T]` へ**アップキャスト可** |
| `mut xs: list[int] = []` | `list[int]` | `list[⊥]` → `list[int]` はアップキャスト ✅ |
| `let xs = []`（注釈なし） | **`list[Any]`** | 既定値。`list[⊥]` → `list[Any]` もアップキャスト ✅ |

⚠⚠ **`list[Any]` を `[]` 自身の型にしてはいけない。方向が逆になる。** 実測:

| 代入 | 結果 |
|---|---|
| `list[int]` → `list[Any]` | ✅ 通る（アップキャスト） |
| `list[Any]` → `list[int]` | ⛔ **弾かれる** |

`Any` は要素型の**上端**なので `list[Any]` は `list[int]` の**スーパータイプ**。
`[] : list[Any]` では D-3 のもとで `mut xs: list[int] = []` が落ちる。

⚠ **`Any` を引数側でも万能にする案は採らない。** `list[Any]` → `list[int]` を通すと
`let xs: list[Any] = [1,"s"]; let ys: list[int] = xs` が通るようになる
（**現在は正しく弾いている** — 実測）。閉じている穴と引き換えになる。
⚠ `⊥` は `set` / `dict` / `tuple` にも要る（`{}` / `()`）。
⚠ `language-differences.md` の「空コレクションは明示的な型付けが必要」は未実装かつ
この決定と矛盾するため注記済み（`let xs = []` は `list[Any]` として許す）。

### D-12 `if` / `while` の条件は `bool` 値のみ許可する

⇒ 義務表の「条件」を **Kind 1（期待型 `bool`）** にする。

| | 真偽性（旧） | **`bool` 厳密（決定）** |
|---|---|---|
| `if 0:` | 書ける（偽） | **静的エラー** → `if n != 0:` |
| `if xs:`（リスト） | 書ける（空なら偽） | **静的エラー** → `if len(xs) > 0:` |
| `if some_instance:` / `if some_func:` | 書ける（**常に真**） | **静的エラー** |

⇒ 実利は「**常に真になる条件の書き間違いを静的に検出できる**」こと（`()` を忘れた
`if some_func:` など）。

**移行コストは例題 1 箇所**（実測）: 条件に裸の識別子を使う箇所は 33 あるが大半は
`flag` / `is_done` / `running` / `found` のような bool 値。非 bool は
**`examples/classes/operator_overload.ar:87` の `if empty:` だけ**
（`examples/typing/variadic.ar` の 2 箇所は `is not None` で bool 式）。

⚠⚠ **`is_truthy` は撤去しない。** 条件から外れても次で必要:

| 用途 | 場所 |
|---|---|
| `not` / `and` / `or` の評価 | `interpreter/ops/operators.rs` |
| **ネイティブ ABI の関数表に export** | `native_api/mod.rs`・`native_api/callbacks.rs`・`cpp_bridge/codegen.rs`・`partial_compiler/rs_loader/codegen.rs`（`is_truthy: extern "C" fn(i64) -> i32`） |

関数表はネイティブ側の C ABI なので**削除・改名すると FFI が壊れる**。
D-12 は「条件位置に静的検査を足す」ことであって `is_truthy` の撤去ではない。

### D-13 `function` 型は**引数は反変・戻り値は共変**

⚠ 引数を共変にすると不健全:

```arrow
fn narrow(let v: int) -> int:
    return v
let f: function[Any]->int = narrow      # 引数が共変ならこれが通る
print(f("s"))                           # ⛔ int 宣言の引数へ str が渡る
```

`function[Any]->int` を期待する側は「**何を渡してもよい**」と約束されているので、
`int` しか受けない関数を入れると破れる。逆向きは安全。

### D-15 異型の等値比較（`==` / `!=` / `in`）は静的エラー（変種 C）

⚠⚠ **タスク 4.4 の撤回を覆した決定**（2026-09-16 に利用者が決定・7.6 で実装）。

| 論点 | 決定 |
|---|---|
| 異型の `==` / `!=` / `in` | **静的エラー**（同型・数値族・`__eq__` の宣言で受ける場合を除く） |
| `x == None`（非 `Option`） | **弾く**。`None` になりうる型だけが書ける |
| 変種 | **C（overload）** — 数値族は相互に許し、クラスは `__eq__` の宣言で判定 |

⚠ 実行時の意味論は変えない。Python 翻訳時は異型比較を許す前提。
⚠ `Option` の `None` 判定は `is None`（`== None` は `OperationOnUnion` で元から不可）。

### D-14 整合性検査とは別に「妥当性検査」を置く

⚠⚠ 3 分類はすべて「**2 つの型が適合するか**」を答える。次はどれにも当てはまらないが
実測で漏れている:

| 種別 | 実測した該当 | 現状 |
|---|---|---|
| **名前の存在** | `is NoSuchType`（死んだアーム ＋ アームの中のメンバーアクセスが全て無検査になる） | `NONE` |
| | `c.nope`（メンバー存在。「フィールドは全て宣言必須」なのに） | 実行時のみ |
| **個数** | 型引数の個数 `Box[int, int]` | `NONE` |
| | 実引数の個数 | ✅（既存） |
| **定義時の妥当性** | `enum` バリアント値が `int`（**未呼出関数内は無検査**） | `NONE` |
| | `Intersection` メンバーの相互両立 / `Result` の ok ≠ err | ✅（既存） |

⚠⚠ **抽象的な懸念ではない。D-2 で直す既存バグがこの混同の産物である。**
`resolve_declared_type` の `Intersection`/`Result` の早期 return は
**「定義時の妥当性」を検査して満足し、整合性検査へ進まずに return している**。
2 つのカテゴリを同じ関数の同じ分岐で扱ったために、片方をやれば済んだ気になった形。

---

## 2. 義務表（設計の中核）

⚠⚠ **これが無いと再設計しても同じ密度で穴が再生する。** 原因③は「関係の判定」ではなく
「**問いを発していない**」ことだった。3 分類は「問われたときの答え方」を定義するが
「どこで問うか」は定義しない。実測した無検査の多く（`xs.append("s")` / `a[i] = v` /
`yield` / 可変長引数 / `static mut` / `except as`）はこの形。

### 2.1 実装上の強制

1. **役割を 2 関数に割る**
   - `walk(e)` … 部分木を歩いて診断を出す。**戻り値なし**
   - `type_of(e) -> Type` … 型を返す。**`#[must_use]`**
   - `walk` が `type_of` を呼ぶ
   ⇒ 「型を取ったのに使わなかった」19 箇所はコンパイラが指摘する

2. **`walk` を AST バリアントに対して網羅的にする**
   - `match` の `_ => {}` を**禁止**し、全バリアントを明示的に列挙する
   - 各アームに「この地点の義務は (Kind, 期待型の求め方, 変換挿入地点)」または
     **`義務なし` を明示**させる
   ⇒ 新しい構文を足すとコンパイルが止まる（`add-syntax` の手当て表と同じ仕掛け）

⚠ **1 だけでは不十分。** 「期待型を取りに行かなかった」は 1 では捕まらない
（`xs.append("s")` は `walk` も `type_of` も正しく呼べていて、期待型を求める処理が
**存在しない**だけ）。**2 が必須。**

### 2.2 場所 × Kind

| 場所 | Kind | 期待型 | 現状 | タスク |
|---|---|---|---|---|
| `let` / `mut` / `const` / `static` の束縛 | 1 / 2 | 注釈、なければ推論型 | ✅ | — |
| タプル分解束縛 | 1 | 位置ごとの要素型 | ✅ | — |
| `for` のループ変数 | 1 | 反復対象の要素型 | ✅ | — |
| 再代入 `x = v` | 1 / 2 | 束縛時の型 | ✅ | — |
| **複合代入 `x <op>= v`** | **3 → 1** | D-8 の二段 | `NONE`/`RUNTIME` | 5.1 |
| フィールド代入 `o.f = v` | 1 / 2 | 宣言フィールド型 | ✅ | — |
| trait フィールド代入 `o::T.f = v` | 1 / 2 | 同上 | 実行時のみ | 5.2 |
| **`static mut` クラス変数への代入** | 1 / 2 | 宣言型 | `NONE` | 5.3 |
| フィールド既定値 | 1 | 宣言フィールド型 | ✅ | — |
| **添字代入 `a[i] = v`** | 1 | 要素型 | `NONE` | 5.2 |
| 添字読み `a[i]` の添字 | 1 | `int`（`dict` は key 型） | 実行時のみ | 5.2 |
| 実引数 → 仮引数 | 1 / 2 | 仮引数の宣言型 | ✅ | — |
| 既定引数の値 | 1 | 仮引数の宣言型 | ✅ | — |
| **可変長引数の要素** | 1 | 宣言要素型 | `NONE` | 5.2 |
| **組み込みメソッドの引数**（`append` 等） | 1 | 要素型 | `NONE` | 5.2 |
| `return` | 1 / 2 | 宣言戻り値型 | ✅ | — |
| **`yield`** | 1 | 宣言 yield 型 | `NONE` | 5.2 |
| **`block_return` / `loop_yield`** | 1 | `->T` 注釈 | 実行時のみ | 5.2 |
| **二項・単項演算子** | **3** | 演算子が許可する型 | 実行時のみ（`==`/`!=`/`in` は `NONE`） | 4.4 |
| **`match` subject vs `case` パターン** | **1（厳密同一）** | subject の型 | `NONE` | 5.4 |
| **`if` / `while` の条件** | **1** | **`bool`**（D-12） | `NONE` | 5.5 |
| コレクションリテラル vs 注釈 | 1 | 合成した要素型 | `NONE` | 2.7 / 4.1 |
| `cast` `=>` / `mustbe` | 検査ではなく**変換**（D-7） | — | — | 4.3 |

### 2.3 型の種類 × Kind

| 型の種類 | 期待型に置いたときの Kind |
|---|---|
| プリミティブ（`int`/`float`/`str`/`bool`/`uint`/`complex`/`None`/`Undefined`） | 1 |
| コレクション（`list`/`set`/`dict`/`tuple`/`fixed_list`/`list_like`） | 1（要素型へ再帰） |
| 素のクラス（`NamedInstance`） | 1（Arrow はクラス継承を許さないので**完全一致**） |
| `trait` / `protocol` / `Intersection` | **2** |
| `new_type` | 1（基底と**別の型**。両方向とも不可） |
| `alias` | 1（**透過**。D-2 の解決で消える） |
| `enum` / `enum_item` | 1 |
| テンプレート実体（`GenericInstance`） | 1（型引数へ再帰） |
| `function[..]->T` | 1（**引数は反変・戻り値は共変** — D-13） |
| `type[T]`（`TypeVal`/`TypeValOf`） | 1（`type[trait]` は 2） |
| `Union` / `Option` | 1（いずれかのメンバーに適合） |
| `Result[T,E]` | 1 |
| `Any` | 常に可（**上端**） |
| `⊥` | 常に可（**下端**・D-11） |

⚠ **クラス継承が無いことが完全一致判定の根拠**（`parser/classes.rs` が
`cannot inherit from ... (only traits are allowed as bases)` で弾く）。
クラス継承を入れるならこの行を継承チェーン探索へ変える（`FieldCheck` の doc にも同じ注意）。

---

## 3. 実装タスク

⚠ **フェーズ番号が依存順。** 同一フェーズ内のタスクは原則**並行可**（例外は §5 に明記）。
⚠ 各タスクごとにテスト実行・本書の更新・コミットを行う（既存キャンペーンと同じ手順）。
⚠ `scripts/type_obligations.ps1` が進捗計。着手前 **STATIC 34%**（39/114）。

### フェーズ 1 — 独立した既存バグの修正

他に依存しない。先に入れて以降の差分を小さくする。

| # | 内容 | 決定 | 検体 | 規模 |
|---|---|---|---|---|
| ~~**1.1**~~ | ~~`resolve_declared_type` の `Intersection` / `Result` の早期 return に整合性検査を足す~~ → **✅ 完了 2026-09-12** | D-2 | `K4` `K5` → **STATIC** | 下記「1.1 の記録」 |
| ~~**1.2**~~ | ~~`FieldKind::StaticMut` を可変として数える~~ → **✅ 完了 2026-09-12** | — | — | 下記「1.2 の記録」 |
| ~~**1.3**~~ | ~~`protocol` を容器の内側でも一様に扱う~~ → **✅ 完了 2026-09-12** | — | `K11` `K12` → **STATIC** | 下記「1.3 の記録」 |

#### 1.1 の記録 【✅ 完了 2026-09-12】

**修正の本体は早期 return を外すこと。** 妥当性検査（注釈自身が成り立つか）のあと、
**必ず**整合性検査（右辺と適合するか）へ落ちるようにした（D-14 の 2 系統を実装で分離）。

| 層 | 内容 |
|---|---|
| `resolve_declared_type` | `Intersection` / `Result` の早期 return を撤去。`from_ann` 後の共通経路で妥当性検査（`check_intersection_members` / `validate_result_type`）を行い、`return` せず整合性検査へ落とす |
| | ⚠ protocol の早期 return は**残す**。`check_protocol_conformance` が右辺との照合も行うため二重にならない（その旨をコメントに明記） |

**検体**: `K4` `K5` が `NONE` → **`STATIC`**。静的検査の割合 34% → **36%**（41/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` / `force_gate.ps1` | 既知の `bench_ab_native.ar` のみ / 0 fall back |
| `compare_python_impl.ps1` | 75/75 identical・stale 0（新規 2 例題を `$knownDiff` へ） |
| `compare_outputs.ps1 -A <HEAD>` | 183/185。差分 2 件はどちらも**意図したもの**（下記） |
| `compare_bytecode.ps1 -A <HEAD>` | 203/204。差分は新規エラー例題のみ（静的エラーなので chunk が作られない） |
| `compare_wasm_frontend.ps1` | **255/255 agreed・INVENTED 0**（`src/type_check/` を触ったので wasm 再ビルド＋VSIX 再生成） |

**意図した出力差分**

| 例題 | 内容 |
|---|---|
| `typing/intersection_result_bind_error.ar` | 新規。塞いだ穴そのもの |
| `classes/intersection_error.ar` | **既存例題にエラーが 1 件増えた**。`let x: Intersection[Flyable, Swimmable] = Bird()` は例題自身が「Bird は Swimmable を実装していない」と書いているのに、以前は型ガードのエラーだけが出ていた。⚠ 例題のコメントを実態に合わせて更新した |

**追加した例題**: `examples/typing/intersection_result_bind{,_error}.ar`

#### 1.2 の記録 【✅ 完了 2026-09-12】

`matches!(kind, FieldKind::Mut)` を `matches!(kind, FieldKind::Mut | FieldKind::StaticMut)` へ。
**同じ式が 2 箇所**（`registry/builder.rs` と `stmt/check.rs`）にあり、片方だけ直すとずれるので
両方を直し、互いを参照するコメントを置いた。

⚠ `static mut` の仕様は「全インスタンスで共有される**可変**セル。インスタンス経由・
クラス名経由どちらでもアクセス・**代入可能**」（`ast.rs` の `FieldKind::StaticMut` の doc）。
**実行時は実装済み**（`attrs.rs` が `inst_class.static_vars` を更新する）で、
静的検査だけが `cannot assign to immutable field` で塞いでいた**層の食い違い**だった。

⚠ 露見しなかったのは、既存例題（`class_trait.ar` の `Registry.entry_count`）が
**クラス名経由でしか代入しておらず**、インスタンス経由を書いた例題が 1 本も無かったため。

⚠ **可変にしただけで型検査は緩んでいない。** `c.total = "s"` は
`field 'total' of class 'Counter' is declared 'int' but got 'str'` で弾かれる
（1.2 の前は「型が違う」ではなく「不変フィールド」という**誤った理由**のエラーも一緒に出ていた）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` / `force_gate.ps1` | 既知の `bench_ab_native.ar` のみ / 0 fall back |
| `compare_python_impl.ps1` | 75/75 identical・stale 0（新規 2 例題を `$knownDiff` へ。py は `static mut` のインスタンス経由アクセス自体が未対応） |
| `compare_outputs.ps1 -A <1.1 前>` | 183/187。差分 4 件は 1.1 の 2 件＋1.2 の新規 2 件のみで、**既存例題は `intersection_error.ar` 以外すべて不変** |
| `compare_wasm_frontend.ps1` | **257/257 agreed・INVENTED 0**（wasm 再ビルド＋VSIX 再生成） |
| `type_obligations.ps1` | 41/114（36%）・退行なし |

**追加した例題**: `examples/classes/static_mut_assign{,_error}.ar`
⚠ 正常系の例題が「インスタンス経由の代入」という**今まで例題が 1 本も無かった形**を埋めている。

#### 1.3 の記録 【✅ 完了 2026-09-12】

⚠⚠ **着手前の診断（「`resolve_protocols` が容器へ再帰しない」）は誤りだった。**
`resolve_protocols` は既に `ListOf` / `SetOf` / `DictOf` / `Union` / `Tuple` /
`GenericInstance` / `Result` へ再帰している。実際の原因は別で、**経路によって 2 通りに
壊れていた**（実測）:

| 経路 | 症状 | 原因 |
|---|---|---|
| フィールド代入・戻り値（`check_expected` 経由） | **非適合クラスが通る**（偽陰性） | `type_matches_exact` の `Protocol` アームが「適合チェックは別途実施するため」というコメント付きで**任意の `NamedInstance` を受理**していた。その「別途」は `check_expected` が**期待型が最上位 `Protocol` のときだけ**行うので、容器の内側では誰も検査していなかった |
| `let` 束縛（`resolve_declared_type` 経由） | **構造的に満たすのに弾かれる**（偽陽性） | この経路は `type_matches` を直接呼び `resolve_protocols` を通らないため、`list[HasN]` の `HasN` が `NamedInstance` のまま**名前**で比較されていた。`Dog` は `HasN` を宣言していないが `mut n: int` を持つので満たすはずだった |

**実装**

| 層 | 内容 |
|---|---|
| `satisfies_protocol`（新設・`stmt/protocol.rs`） | `ty` が protocol を**構造的に満たすか**の**純粋な述語**。`type_matches_exact` は `&self` なので、診断を出す `check_protocol_conformance`（`&mut self`）を呼べない |
| `type_matches_exact` の `Protocol` アーム | 「任意の `NamedInstance` を受理」を `satisfies_protocol` に差し替え |
| `resolve_declared_type` | 照合の直前で `declared` / `rhs_ty` の両方に `resolve_protocols` を適用 |

⚠ 判定規則は `check_protocol_conformance` と**同じに保つこと**（あちらは失敗理由を個別に
報告するため一本化できていない）。畳むのは**フェーズ 3.3**（3 分類の単一定義）の仕事。
doc コメントに相互参照を置いた。

**検体**: `K11` `K12` が `NONE` → **`STATIC`**。静的検査の割合 36% → **38%**（43/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` / `force_gate.ps1` | 既知の `bench_ab_native.ar` のみ / 0 fall back |
| `compare_python_impl.ps1` | 75/75 identical・stale 0（新規 2 例題を `$knownDiff` へ） |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 182/189。差分 7 件は 1.1〜1.3 の新規 6 件＋下記 1 件 |
| `compare_wasm_frontend.ps1` | **259/259 agreed・INVENTED 0** |

⚠ 既存例題 `classes/protocol_sites_error.ar` にエラーが 1 件増えた
（`argument 0 of 'render' expects 'protocol Drawable' but got 'Bad'`）。
非適合クラスを protocol 型の仮引数へ渡す地点が、以前は**許容アームのおかげで無検査**
だった。正しい追加診断（引数位置の要約）。

⚠ **偽陽性を出していないことを全経路で確認した**（実測）: 構造的に満たすが protocol を
宣言していないクラスが 引数 / 戻り値 / フィールド / 容器の内側 / `dict` の値側 すべてで通る。

**追加した例題**: `examples/classes/protocol_in_container{,_error}.ar`

### フェーズ 2 — 推論を埋める（3 分類の材料）

⚠ **3 分類は受け取る実型が空だと効かない。** フェーズ 3 以降の前提。

| # | 内容 | 決定 | 検体 | 備考 |
|---|---|---|---|---|
| ~~**2.1**~~ | ~~テンプレート実体化の結果型を `GenericInstance` にする~~ → **✅ 完了 2026-09-12** | D-4 | `K7` `K10` `K13` `K15` → **STATIC** | 下記「2.1 の記録」 |
| ~~**2.2**~~ | ~~関数値の型を `Function` にする~~ → **✅ 完了 2026-09-13**（**4.5 を吸収**） | D-4 / **D-13** | `K8` `K9` `C14` → **STATIC** | 下記「2.2 の記録」 |
| ~~**2.3**~~ | ~~`enum_item_<name>` に `value: int` を登録し、メンバーを `NamedInstance` にする~~ → **✅ 完了 2026-09-13** | D-4 | `N3` `N4` `K14` → **STATIC** | 下記「2.3 の記録」 |
| ~~**2.4**~~ | ~~**組み込み関数のシグネチャ表**~~ → **✅ 完了 2026-09-13**（4.2 と同時） | D-6 | `Z9` `Z11` `Z12` → **STATIC**／`Z10` は見送り | 下記「2.4 / 4.2 の記録」 |
| ~~**2.5**~~ | ~~`and` / `or` の結果型を被演算子型の join にする~~ → **✅ 完了 2026-09-13** | D-10 | `O9` `O10` → **STATIC** | 下記「2.5 の記録」。⚠ **5.5 の前提** |
| ~~**2.6**~~ | ~~`infer_binop_result` の `Any` / `Union` → `Unresolved` の 2 源を塞ぐ~~ → **❌ 取り下げ**（前提がエラー） | — | — | 下記「2.6 を取り下げた理由」 |
| ~~**2.7**~~ | ~~コレクションリテラルの要素型を**合成**する~~ → **✅ 完了 2026-09-13** | D-3 | `L1` `L3` `L9` `L15` `L16` `L18` `L19` → **STATIC**（**7 件**） | 下記「2.7 の記録」 |
| ~~**2.8**~~ | ~~`except ... as name` の束縛型を付ける~~ → **✅ 完了 2026-09-13** | D-4 | `E3` → **STATIC** | 下記「2.8 / 2.9 の記録」 |
| ~~**2.9**~~ | ~~`is` の絞り込みを `match` **式**でも効かせる~~ → **✅ 完了 2026-09-13** | — | `X7` → **STATIC** | 同上 |

#### 2.1 の記録 【✅ 完了 2026-09-12】

| 層 | 内容 |
|---|---|
| `template_call_result_type`（新設・`call_check.rs`） | `Base[T1,T2](args)` の結果型。クラスなら `GenericInstance { name, args }`、テンプレート関数なら宣言戻り値型を `subst_type_params` で置換 |
| `infer_call_inner` の `TemplateInstantiate` アーム | `Unresolved` を捨て返していたのを結果型に差し替え |
| `infer.rs` の `Expr::TemplateInstantiate` | 呼び出さずに値として使う形（`let c = Box[int]`）に `TypeValOf(GenericInstance{..})` を付ける。素のクラス名 `C` が `TypeValOf(NamedInstance("C"))` になるのと揃えた |
| `type_matches_exact` | `GenericInstance{name,..}` → `NamedInstance(name)` を**一方向**で許可（型引数を忘れる＝アップキャスト）。`list[int]` → `list` と同じ扱い |

⚠ 解釈できない型引数・型引数の個数不一致・オーバーロードは `Unresolved` に倒す
（嘘の型を作らない）。⚠ 個数不一致を `Unresolved` にしたことで `K13`（`Box[int,int]`）も
**副産物で `STATIC` になった**（注釈側の `Box[int,int]` が `from_ann` で解釈できず、
右辺の `Box[int]` と食い違うため）。

⚠⚠ **`GenericInstance` → `NamedInstance` を双方向にしないこと。** 逆（`Box` → `Box[int]`）は
情報が増えるダウンキャストで D-3 違反。素の容器の双方向特例（`(List, ListOf(_))` 等）は
タスク 4.1 で撤去する予定なので、ここを真似てはいけない。

⚠ **残した設計上の未決**: `Box[int]` → `Box[Any]` は現在**不可**（`GenericInstance` 同士は
厳密一致）。一方 `list[int]` → `list[Any]` は**可**（容器は共変）。
**ユーザー定義テンプレートの分散が未定義**で容器と挙動が違う。保守的側（不変）に倒してあるが、
決めるならフェーズ 3.3（3 分類の単一定義）で扱う。

**検体**: `K7` `K10` `K13` `K15` が **4 件前進**（`K10` は `RUNTIME` → `STATIC`）。
静的検査の割合 38% → **41%**（47/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` / `force_gate.ps1` | 既知の `bench_ab_native.ar` のみ / 0 fall back |
| `compare_python_impl.ps1` | 76/76 identical・stale 0（エラー例題のみ `$knownDiff` へ。正常系は py と一致した） |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 183/191。差分 8 件は新規例題 7 件＋既知の既存 2 件のみ |
| `compare_wasm_frontend.ps1` | **261/261 agreed・INVENTED 0** |

⚠ 既存例題 `typing/generic_type_ann.ar` が一度落ちた（`mut bare: Box = Box[str]("x")`）。
結果型が付いたことで注釈 `Box` と右辺 `Box[str]` が食い違ったため。
**型引数を忘れる方向はアップキャスト**なので `type_matches_exact` に一方向の規則を足して解消。

**追加した例題**: `examples/typing/template_result_type{,_error}.ar`

#### 2.2 の記録 【✅ 完了 2026-09-13・タスク 4.5 を吸収】

⚠⚠ **計画の依存関係が誤っていた。** 当初 `2.2 → 4.5`（関数値に型を付けてから分散規則）と
していたが、**分離できない**。関数値に型を付けた時点で既存の関数型注釈との照合が始まるため、
比較規則が無いまま 2.2 だけ入れると**例題が 13 件壊れた**（実測）。⇒ 4.5 を 2.2 に吸収した。

**原因の特定（実測で 3 段階）**

| # | 症状 | 原因 |
|---|---|---|
| 1 | `'x' is declared 'int'` エラーが出ない | `check_fn_def` が関数名を **`Unresolved` で宣言**していた（`infer.rs` の `Expr::Ident` 側に `fn_sigs` 参照を足しても `lookup` が成功するので届かない） |
| 2 | 可変長引数が `takes 0 argument(s)`・`mut` 引数の判定が変わる（**13 例題**） | 関数名に型が付いたことで **直接呼び出しが `check_call_args` から `check_fn_type_call`（関数**値**用）へ迂回**した。後者は「シグネチャだけ判っている関数値」用で、可変長・既定値・`mut` 引数・オーバーロードを正しく扱えない |
| 3 | `function{let param1:int}->int` vs `function{let y:int}->int`（**5 例題**） | `FnTypeParam` が `PartialEq` を derive しており **`name` も比較に入る**ため、注釈由来と実体由来が**引数名違いだけで不一致**になっていた |

**実装**

| 層 | 内容 |
|---|---|
| `fn_value_type`（新設・`infer.rs`） | `fn_sigs` から `InferredType::Function` を組む。⚠ オーバーロード・テンプレート関数・**可変長パラメータ**は `None`（型が 1 つに決まらない／`FnTypeParam` が可変長を表せない） |
| `check_fn_def` | 関数名を `Unresolved` ではなく `fn_value_type` の結果で宣言 |
| `infer_call_inner` | **直接の関数名呼び出しは `check_call_args` に残す**ガード（`direct_fn_call`）。名前が `fn_sigs` に在るなら `Function` アームへ落とさない |
| `type_matches_exact` | `(Function, Function)` の比較を新設。**引数名は使わない**／**引数は反変・戻り値は共変**（D-13）／期待が素の `function` なら引数を問わない／実引数側のシグネチャ不明は通す |

**分散規則を 4 方向すべて実測で確認した**

| 向き | 期待 | 実測 |
|---|---|---|
| 引数反変（`function[Any]->int` → `function[int]->int`） | 通る | ✅ |
| 引数共変（`function[int]->int` → `function[Any]->int`） | **弾く**（不健全） | ✅ |
| 戻り値共変（`function[]->int` → `function[]->Any`） | 通る | ✅ |
| 戻り値反変（`function[]->Any` → `function[]->int`） | **弾く** | ✅ |

**検体**: `K8` `K9` `C14` が `NONE` → **`STATIC`**。静的検査の割合 41% → **44%**（50/114）。
⚠ `C15`（可変長引数の要素型）は一度 `STATIC` になったが、可変長を `None` に倒したので
`NONE` へ戻した。**嘘のエラーを出さないための意図的な見送り**（タスク 5.2 で別途扱う）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` | **FAIL 0 件**（13 件の破壊を解消したことの確認） |
| `force_gate.ps1` | 0 example(s) still fall back |
| `compare_python_impl.ps1` | 77/77 identical・stale 0（エラー例題のみ登録。正常系は py と一致） |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 184/193。差分 9 件は新規例題 7 件＋既知の既存 2 件のみ |
| `compare_wasm_frontend.ps1` | **263/263 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/function_value_type{,_error}.ar`

#### 2.3 の記録 【✅ 完了 2026-09-13】

| 層 | 内容 |
|---|---|
| `registry/builder.rs` の `Stmt::EnumDef` | `class_field_details["enum_item_<name>"]` に `value: int` を、`class_field_details["<name>"]` に各バリアント → `NamedInstance("enum_item_<name>")` を登録 |
| `infer_attr` | `class_and_subst` が `None` のとき `TypeValOf(NamedInstance(c))` → クラス `c` のメンバー表を引くフォールバックを追加。**クラス名経由のアクセス**（`Color.Red` / `Counter.total` / `C.K`）が同じ経路に乗る |
| `type_matches_exact` | `enum_item_X` → `X` をアップキャストとして許可（メンバーはその enum に属する） |

⚠ `.value` が `int` であることは**言語規則**で、実行時の `build_enum_classes` が
「enum variant value must be int」で強制している。型は決まっていたのに型検査が
知らなかっただけ。

⚠⚠ **`enum_item_X` → `X` の規則が必要だった。** 2.3 でメンバーに型を付けると
`let m: Color = Color.Green` という**自然な綴り**が落ちる（注釈は `NamedInstance("Color")`、
メンバーは `NamedInstance("enum_item_Color")`）。以前は `Unresolved` ゆえに書けていたので、
これを弾くのは**機能の退行**になる。⚠ 逆（`Color` → `enum_item_Color`）はダウンキャストなので許さない。

⚠⚠ **2026-10-07 に置き換えた**（`implementation_plans/enum_member_type_plan.md`）。メンバーの型を
**enum 型そのもの**（`Color.Red : Color`）にし、`enum_item_X` とこのアップキャスト規則を撤去した。
メンバーを別の型にしたせいで `Color` 型の値が存在せず、`c == Color.Red`（`c: Color`）が
「決して真にならない」と弾かれ（タスク 7.6 の `check_equality`）、実行時も `x is Color` が偽だった。
あわせてメンバー（`Color.Red`）を型の値からだけ、`value` をインスタンスからだけ引けるよう表を分けた
（`registry.enum_members`）。

⚠ **副産物**: クラス名経由のアクセスに型が付くようになったので、`const` クラス変数
（`Counter.LIMIT`）と `static mut`（`Counter.total`）も `Unresolved` を卒業した。

**検体**: `N3` `N4` `K14` が `NONE` → **`STATIC`**。静的検査の割合 44% → **46%**（53/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` | FAIL 0 件 |
| `force_gate.ps1` | 0 example(s) still fall back |
| `compare_python_impl.ps1` | 77/77 identical・stale 0 |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 185/195。差分 10 件は新規例題 8 件＋既知の既存 2 件のみ |
| `compare_wasm_frontend.ps1` | **265/265 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/enum_member_type{,_error}.ar`

#### 2.5 の記録 【✅ 完了 2026-09-13】

`infer_binop_result` の `And` / `Or` を比較演算子のグループから分離し、
**被演算子型の join**（同型ならその型・異なれば `Union`）を返すようにした。

⚠ **実行時の意味論は変えていない**（案 (a)）。`x = a or default` の定番は書けるまま
（例題で短絡評価・既定値イディオムの両方を実測確認した）。

⚠ `Any` / `Union` の被演算子はこの関数の冒頭で `Unresolved` に落ちるので、
join で `Union` が入れ子になることはない。

**検体**: `O9` `O10` が `NONE` → **`STATIC`**。静的検査の割合 46% → **48%**（55/114）。
⇒ **「型検査が嘘をつく」2 件のうち 1 件目が解消**（残るは `__cast__` = タスク 4.3）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` | FAIL 0 件 |
| `force_gate.ps1` | 0 example(s) still fall back |
| `compare_python_impl.ps1` | 78/78 identical・stale 0 |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 185/197。差分 12 件は新規例題 10 件＋既知の既存 2 件のみ |
| `compare_wasm_frontend.ps1` | **267/267 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/and_or_result_type{,_error}.ar`

#### 2.6 を取り下げた理由 【❌ 2026-09-13】

⚠⚠ **前提が誤っていた。** 「`infer_binop_result` の `Any` / `Union` → `Unresolved` は
原因①（万能受容体）の発生源」と書いたが、実コードを読むと
**`check_binop` が同じ条件で必ずエラーを報告している**（`OperationOnAny` /
`OperationOnUnion`・全演算子で無条件・`return` 付き）。

⇒ あの `Unresolved` は「**既に報告したエラーの下流**」であって、黙って検査が消える
silent な穴ではない。塞ぐ対象ではないので取り下げる。
⚠ 設計文書の原因①の表から「`infer_binop_result` の `Any` / `Union` 分岐」も削除した。

#### 2.7 の記録 【✅ 完了 2026-09-13・**根本原因②の解消**】

**一度に 7 件前進した最大の一手。** 48% → **54%**（62/114）。

| 層 | 内容 |
|---|---|
| `join_elem_types`（新設・`infer.rs`） | 全要素同型 → その型／混在 → `Union`（重複は畳む）／1 つでも `Unresolved` → `Unresolved` |
| `Expr::List` / `Expr::Set` | 「揃わなければ素の `List`/`Set`」を撤去し `ListOf(join)` / `SetOf(join)` に |
| `Expr::Dict` | キー・値をそれぞれ合成して `DictOf(join_k, join_v)` に |

⚠⚠ **「捨てる」ことは中立ではなかった。** 素の `List` は `is_list_like` 規則で
`ListOf(任意)` と適合するので、要素型を捨てることが「**何でも通す**」になっていた。
同じ `[1, "s"]` が `list[int]` にも `list[str]` にも `list[float]` にも通っていた（実測）。

⚠ `Unresolved` の場合も `ListOf(Unresolved)` という**構造を保つ**形にした。素の `List` と
違い、タスク 4.1 で素の容器の双方向特例を撤去しても壊れない。
⚠ 空リテラルは当面そのまま（D-11 の `⊥` はタスク 4.1 で入れる）。
⚠ `Tuple` は元から位置ごとに型を持つので変更不要。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` | **FAIL 0 件**（混在リテラルに依存した既存例題は無かった） |
| `force_gate.ps1` | 0 example(s) still fall back |
| `compare_python_impl.ps1` | 78/78 identical・stale 0 |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 186/199。差分 13 件は新規例題 11 件＋既知の既存 2 件のみ |
| `compare_wasm_frontend.ps1` | **269/269 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/collection_elem_synthesis{,_error}.ar`

#### 2.8 / 2.9 の記録 【✅ 完了 2026-09-13】

##### 2.8 `except ... as e` の束縛型 ＋ 組み込み例外のフィールド型

| 層 | 内容 |
|---|---|
| `Stmt::Try` の handler | 束縛を `Unresolved` ではなく `NamedInstance(exc_type)` で宣言。bare `except:` は型が判らないので `Unresolved` のまま（取りこぼす方へ） |
| `registry/builder.rs` の `with_builtins` | **組み込み例外 19 種**に `message: str` / `code_context: str` / `file: str` / `line: int` / `col: int` を登録 |

⚠⚠ **束縛型だけでは足りなかった。** 束縛に `NamedInstance("ValueError")` を付けても
`e.message` はまだ `Unresolved` だった（実測）。組み込み例外が**名前だけ**登録されていて
`class_field_details` が空だったため。⚠ ユーザー定義例外（`class MyError(Error)`）では
束縛型だけで効いていた（`e.detail` が `int` と判明）ので、原因の切り分けができた。

⚠ 登録内容は実行時の `Error` trait（`interpreter.rs` の `trait_field_order`）と
**揃えること**。片方だけ変えると静的と実行時がずれる。

##### 2.9 `match` 式の絞り込み

`check_match_arms` を抽出し、`match` **文**（`check_match`）と **式**（`Expr::MatchExpr`）の
両方から呼ぶようにした。以前は式側が独自の走査を持ち `IsType` の絞り込みを**していなかった**
ため、文と式で意味論が違った（実測）。⚠ **別々に書くと再びずれる**ので 1 箇所に集約した。

**検体**: `E3` `X7` が `NONE` → **`STATIC`**。静的検査の割合 54% → **56%**（64/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` / `force_gate.ps1` | FAIL 0 件 / 0 fall back |
| `compare_python_impl.ps1` | 78/78 identical・stale 0 |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 187/201。差分 14 件は新規例題 12 件＋既知の既存 2 件のみ |
| `compare_wasm_frontend.ps1` | **271/271 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/except_bind_and_match_expr{,_error}.ar`

#### フェーズ 2 の残り

| # | 状態 |
|---|---|
| ~~**2.4**~~（組み込み関数のシグネチャ表） | **✅ 完了 2026-09-13**（4.2 と同時・フェーズ 4 の記録を参照） |

### フェーズ 3 — 検査機構を作る

| # | 内容 | 決定 | 依存 | 備考 |
|---|---|---|---|---|
| ~~**3.1**~~ | ~~`walk` / `type_of` に分離~~ → **✅ 完了 2026-09-13** | — | フェーズ 2 | 下記「3.1 / 3.2 の記録」 |
| ~~**3.2**~~ | ~~`walk` を AST バリアントに対して網羅化~~ → **✅ 完了 2026-09-13**（**一部は既に満たされていた**） | — | 3.1 | 同上 |
| ~~**3.3**~~ | ~~3 分類（Kind 1/2/3）を**単一定義**として実装する~~ → **✅ 完了 2026-09-13** | D-1 | — | 下記「3.3 の記録」。⚠ 4.1 / 4.4 の**後**に実施した |
| ~~**3.4**~~ | ~~妥当性検査を 2 系統目として置く~~ → **✅ 一部完了 2026-09-13** | D-14 | `X6` `N1` `N2` → **STATIC**／`M1` `M2` は残す | 下記「3.4 の記録」 |

#### 3.1 / 3.2 の記録 【✅ 完了 2026-09-13】

##### 測ってみたら 3.2 の半分は既に満たされていた

⚠⚠ 設計時に「`match` の `_ => {}` を禁止する」と書いたが、**実測すると
`infer` の `Expr` match と `check_stmt` の `Stmt` match は既に網羅的**だった
（`_ =>` の 2 件は `Option` の内部 match）。
⇒ **新しい AST バリアントを足せば既にコンパイルが止まる。** 3.2 の前半は達成済みで、
残っていたのは後半「各アームに義務か『義務なし』を明示させる」だった。

##### 3.1 — `#[must_use]` ＋ 2 つのラッパ

| 追加 | 意味 |
|---|---|
| `infer` に `#[must_use]` | 結果を黙って捨てられないようにする |
| `walk(e)` | 「**この地点に型義務は無い**」と宣言して歩く |
| ~~`walk_obligation_pending(e, task)`~~ | 「**義務はあるが未実装**」と宣言して歩く。`task` に実装タスク番号を書く。⇒ **タスク 5.5 で撤去した**（フラグを付けた地点をすべて実装し終えたため。残すと「義務が無い」と区別できない死んだ足場になる） |

⚠ `walk` 1 つでは不十分。「義務が無い」と「義務を忘れている」を**同じ書き方にすると
再び区別が付かなくなる**ので 2 つに分けた。`walk_obligation_pending` は
`grep` で数え上げられるので、**コード側の記録**として機能する
（外側の網は `scripts/type_obligations.ps1` の 114 件。2 つは独立した網）。

##### 結果 — 19 箇所が「義務なし 6 / 未実装の義務 11」に分離された

`#[must_use]` を付けた時点でコンパイラが 4 箇所を追加で指摘した（`block_return` /
`loop_yield` / `yield` / `if` 式の条件）。**いずれも義務のある地点**で、
手で数えた 19 箇所には入っていたが「歩くだけ」と誤認しかけていた。

| 未実装の義務 | 箇所 | 閉じるタスク |
|---|---|---|
| 条件は `bool` | 4 | 5.5 |
| スライス境界は `int` | 3 | 5.2 |
| `case` パターン型 vs subject | 1 | 5.4 |
| `yield` vs 宣言 yield 型 | 1 | 5.2 |
| `loop_yield` vs `->list[T]` | 1 | 5.2 |
| `block_return` vs `->T` | 1 | 5.2 |

⚠ **挙動は不変**（`compare_outputs` の差分が 2.9 時点と同一・検体も 56% のまま）。
3.1 は「今ある検査を増やす」変更ではなく「**今後の義務忘れを構造的に見えるようにする**」変更。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo build` | **警告 0**（`#[must_use]` の指摘を全て解消） |
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` | FAIL 0 件 |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 187/201（**2.9 時点と同一** ＝ 挙動不変の証拠） |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **271/271 agreed・INVENTED 0** |

#### 3.4 の記録 【✅ 一部完了 2026-09-13】

整合性検査（3 分類）と**別系統**の妥当性検査を置いた。D-14 のとおり
「2 つの型が適合するか」ではなく「**名前が在るか・個数が合うか・定義自身が成り立つか**」を見る。

| 追加 | 内容 | 検体 |
|---|---|---|
| `check_guard_type_exists` | 型ガード（`is T`）の型名の存在検査。クラス・protocol・trait・プリミティブを許し、**テンプレート型変数は除外**（正当なので） | `X6` |
| `Stmt::EnumDef` の検査 | バリアント値が `int` であることを**静的に**検査 | `N1` `N2` |
| `TypeErrorKind::UnknownGuardType` / `EnumVariantNotInt` | 妥当性検査用のエラー種別（コメントで整合性検査と別系統であることを明記） | — |
| `TypeRegistry::is_known_trait` | trait 名の判定述語（メンバー 0 個の trait も拾うため 2 つの表を見る） | — |

⚠ `X6` を検査しないと**二重に見逃す**。アームが永久に死ぬうえ、アームの中では対象が存在しない
クラスへ絞り込まれるので**メンバーアクセスが全て無検査**になる（実測）。

⚠ `N1`（最上位の `enum`）は `RUNTIME` → `STATIC` に昇格した。実行時の
`build_enum_classes` の検査も残っているが、そちらは**定義が実行される経路**しか見られない。
既存例題 `typing/enum_in_function_error.ar` のコメントを実態に合わせて更新した。

#### 残した分（M1 / M2 — メンバーの存在検査）

⚠ **`M1`（存在しないフィールドの読み）と `M2`（存在しないメソッドの呼び出し）は
実行時のまま残した。**

⚠⚠ **以下の risk 列挙は誤りだった（2026-09-14 に実測して訂正）。**
`Any` / `Unresolved` / `Namespace` / `PyNamespace` への属性アクセスは**既に
`OperationOnAny` / `OperationOnUnion` で静的エラー**になっており、除外理由になっていない。
実際に検査を実装して例題 270 件で測った偽陽性の内訳は **§9 の 7.5** を見ること
（本質的に静的解決できないのは**スタブの無い外部言語クラスだけ**で、残りはレジストリの
取りこぼし）。以下は**当時そう考えた記録**として残す:

- メソッドは `class_field_details` ではなく `class_method_sigs` に在る（「フィールドに無い」≠「存在しない」）
- `Any` / `Unresolved` / `Namespace` / `PyNamespace` / `CsObject` 等の**動的メンバー**
- `import[py]` のモジュールメンバー（`editor` ビルドでは本体が空）
- `new_type` ラッパ・`enum_item_*` の内部名

⇒ 義務としては残し、フェーズ 5 で単独タスクとして扱う方が安全。

**検体**: `X6` `N1` `N2` が前進。静的検査の割合 56% → **59%**（67/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 772 passed / 0 failed |
| `scan_examples.ps1` / `force_gate.ps1` | FAIL 0 件 / 0 fall back |
| `compare_python_impl.ps1` | 78/78 identical・stale 0 |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 187/204。差分 17 件は新規例題 15 件＋既知の既存 2 件のみ（うち `enum_in_function_error.ar` は実行時→静的の昇格） |
| `compare_wasm_frontend.ps1` | **274/274 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/validity_checks.ar` ／ `validity_checks_error.ar` ／ `validity_checks_enum_error.ar`

### フェーズ 4 — 関係の規則を正す

| # | 内容 | 決定 | 依存 | 備考 |
|---|---|---|---|---|
| ~~**4.1**~~ | ~~アップキャストのみに限定 ＋ `⊥` の導入~~ → **✅ 完了 2026-09-13** | D-3 / D-11 | — | 下記「4.1 の記録」。⚠ 3.3 より先に実施した（§3 の注記） |
| ~~**4.2**~~ | ~~暗黙 `int → float` を廃止~~ → **✅ 完了 2026-09-13**（2.4 と同時） | D-5 | — | 下記「2.4 / 4.2 の記録」 |
| ~~**4.3**~~ | ~~`__cast__[T]` による受理をやめ `=>` を強制する~~ → **✅ 完了 2026-09-13**（**受理地点を絞る**形に変更） | D-7 | 3.3 | 下記「4.3 の記録」。`K6` → **STATIC**。「型検査が嘘をつく」2 件目の解消 |
| ~~**4.4**~~ | ~~演算子を Kind 3 で検査し、結果型を返す~~ → **✅ 完了 2026-09-13** | D-9 | — | `O1` `O2` `Z1` → **STATIC**／`O4` `O5` `O7` `O8` は**仕様**と判明 |
| ~~**4.5**~~ | ~~`function` 型の分散（引数反変・戻り値共変）~~ → **✅ 2.2 に吸収して完了** | D-13 | — | ⚠ **2.2 と分離できなかった**（下記 2.2 の記録） |

#### 3.3 の記録 【✅ 完了 2026-09-13・4.1 / 4.4 の後に実施】

##### 「3 分類の入口」は地点ではなく**期待型の種類**で決まる

実装して分かった構造: **Kind は検査地点が選ぶものではない。** 地点は期待型を渡すだけで、
Kind 1（同一 or 自明キャスト）か Kind 2（アップキャスト）かは**期待型の種類**が決める。
⇒ だから入口は 1 つで足りる。Kind 3 だけは被演算子が 2 つで結果型も返すため別系統。

| Kind | 期待型 | 実体 |
|---|---|---|
| **1** | プリミティブ・コレクション・クラス・`new_type`・`enum`・テンプレート実体・`function` | `type_matches` / `type_matches_exact` |
| **2** | `trait` / `protocol` / `Intersection` | `satisfies_protocol` / `class_implements_trait` / `Intersection` アーム |
| **3** | （演算子） | `check_binop` / `infer_binop_result` / `check_arith`（別系統） |

##### 実測で見つけた「同じ問いの 2 つの実装」

⚠⚠ **`mut` 引数なら自明キャストを許さない**という規則が **2 箇所に別々に書かれていた**
（`check_expected` と `param_type_matches`）。同じ問いに 2 実装がある状態で、
片方だけ直せばずれる。
⚠⚠ さらに **`resolve_protocols` を呼ぶ経路と呼ばない経路が混在**していた。これが
タスク 1.3 のバグの正体（`let` 経路だけが `type_matches` を直接呼んでいた）で、
1.3 では手で 2 行足して直したが**構造は直っていなかった**。

##### 実装

| 追加・変更 | 内容 |
|---|---|
| `Aliasing` enum（新設） | `ByValue` / `WriteBack`。`param_mutable: bool` を引き回していたのを名前付きにした（呼び出し側で `true`/`false` の意味が読めなかった） |
| `types_compatible`（新設） | **整合性検査の唯一の述語**。`resolve_protocols` を**両側**に掛け、`Aliasing` で厳しさを切り替える |
| `check_expected` | 述語のラッパへ（protocol 適合の**報告**だけを担う） |
| `param_type_matches` | 述語へ委譲（重複した規則を削除） |
| `resolve_declared_type` / 可変長引数 / 関数型呼び出し | 述語へ routing |

##### 結果 — 入口の迂回が 0 件になった

| 計測 | 着手前 | 完了後 |
|---|---|---|
| `type_matches` / `type_matches_exact` の**外部**直接呼び出し | **4 グループ**（`let` 束縛・可変長 2 箇所・関数型呼び出し 2 箇所・`param_type_matches`） | **0 件** |
| `types_compatible` の利用者 | — | 9 箇所 |

⇒ **新しい検査地点は述語を呼ぶだけでよく、1.3 と同じ忘れ方ができない。**

##### ⚠ 挙動は不変（文言 1 件のみ変化）

`compare_outputs` の差分が 20 → 19 件になった。消えた 1 件は
`classes/protocol_in_container_error.ar` で、**エラー文言が
`list[protocol HasN]` → `list[HasN]`（利用者が書いた綴り）に戻った**ため。
⚠ **検査結果は完全に不変**（`K11` `K12` `P1` `P2` すべて `STATIC`・構造的適合の偽陽性も無し）。
`protocol` の解決が述語の内側へ移り、エラー報告は外側の未解決な注釈を使うようになった
（利用者の綴りをそのまま出す方が診断として素直）。例題のコメントを更新した。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` / `force_gate.ps1` | FAIL 0 件 / 0 fall back |
| `compare_python_impl.ps1` | 78/78 identical・stale 0 |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 189/208（差分 19 件＝文言 1 件が基準と一致したぶん減） |
| `stale_doc_refs.ps1` | OK（⚠ 4.4 のコメント内 `abab` が識別子と誤検知されたのでバッククォートを外した） |
| `compare_wasm_frontend.ps1` | **278/278 agreed・INVENTED 0** |

#### 2.4 / 4.2 の記録 【✅ 完了 2026-09-13・**同時に入れた**】

##### 2.4 — 名前を占有せずに解いた

⚠ 既存の `builtin_fns` 機構（`range` だけ登録済み）に `len` 等を足す案は
**グローバル名を占有して `let len = ...` が already declared になる**ため前任者が
見送っており、**実際に例題が `len` を変数名に使っている**（実測 3 箇所）。

⇒ 「**型値を呼ぶとその型になる**」という一般規則を入れた。`int` / `float` / `str` / `bool` は
**既に `TypeValOf` として登録済み**なので、新しい名前を 1 つも占有せずに
`float(n) -> float` / `int(x) -> int` / `str(x) -> str` が型付く。
⚠ プリミティブに限る（`TypeValOf(NamedInstance(..))` はクラス・enum・protocol で呼び出しの
意味が違う）。⚠ `len` は名前占有の問題が残るので**見送った**（検体 `Z10` は `NONE` のまま）。

⚠ Arrow の組み込み関数は実測で**小さい**（`len` / `print` / `range` / `repr` / `id` /
`enumerate` / `zip` / `next` / `open` / `close` / `getenv` / `parse_ar` / `flat_*`）。
`abs` / `round` / `sum` / `min` / `max` / `sorted` / `type` / `ord` / `chr` は**存在しない**。
⚠ `range` は実行時にジェネレータを返すので `list[int]` と型付けるのは嘘になる
（`InferredType` にジェネレータが無い）。既存の `builtin_fns` 登録は `for` の要素型を
取るためのもので、そのままにした。

##### 4.2 — 暗黙 `int → float` の廃止

`type_matches` から拡大のアームを外した。⚠ これで `type_matches` と
`type_matches_exact` は**同じ判定になった**が、名前は残した（将来
`fixed_list → list` のような自明キャストを入れるときの置き場所。そのときは
**変換を挿入する地点を併せて定める**こと＝D-7）。
⚠ `Aliasing::WriteBack` の例外（`mut` 引数では拡大を許さない）も**実質不要になった**が、
同じ理由で枠は残してある。

##### ⚠⚠ 廃止して初めて分かったこと — 注釈のエラーが 1 件露見した

`examples/interop/cpp_default_arg_native_call.ar` の
`fn touch(let _unused: float = norm(v345, m)) -> float:` は**注釈が誤っていた**。
C 側の宣言は `int v3_norm(const V3* v, double* out_len)` で**戻り値は `int`**
（長さは `out_len` へ書き戻される）。**暗黙拡大がそれを隠していた。**
⇒ `let _unused: int` に直した。

⇒ 事前の見積り「移行コストは既存例題 1 件の 1 行」は正しかったが、その 1 行は
「書き換えが必要な正しいコード」ではなく「**隠れていたエラー**」だった。

##### 移行した例題（9 件）

| 例題 | 対応 |
|---|---|
| `interop/cpp_default_arg_native_call.ar` | **注釈のエラーを修正**（`float` → `int`） |
| `typing/int_float_widening.ar` | **中身を入れ替えた**。「暗黙拡大の実演」→「明示変換 `float(n)` の実演」 |
| `typing/int_float_widening_error.ar` | 説明を更新（2 つのエラーは廃止の前後で**変わらず**出るので検体としては有効） |
| 残り 7 件（`default_value_type` / `field_type` / `field_type_runtime` / `generic_type_ann` / `return_type` / `template_type_param` / `var_annotation`） | 該当箇所を `float(...)` へ |

**検体**: `Z9` `Z11` `Z12` が `NONE` → **`STATIC`**。静的検査の割合 61% → **64%**（73/114）。

##### ⚠ 副産物 — `$knownDiff` が 5 件 stale になった

暗黙昇格を廃止したことで **impl_python との差分の原因そのものが消えた**
（`int_float_widening` / `return_type` / `var_annotation` / `field_type_runtime` /
`default_value_type`）。⇒ 登録を削除した。
`compare_python_impl` の**検査対象が 78 → 83 件に増え**、すべて一致している。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` / `force_gate.ps1` | FAIL 0 件（**9 件の移行後**）/ 0 fall back |
| `compare_python_impl.ps1` | **83/83 identical**・stale 0（対象が 5 件増えた） |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 189/208（差分 19 件は 3.3 時点と同数） |
| `compare_wasm_frontend.ps1` | **278/278 agreed・INVENTED 0** |

#### 4.1 の記録 【✅ 完了 2026-09-13・**根本原因②の実装本体を撤去**】

⚠ **3.3 より先に実施した。** 3.3（3 分類の単一定義）は挙動不変のリファクタリングで検体が
動かない一方、4.1 は規則そのものを正す。「出来上がった判定を 3.3 で束ねる」方が筋が通るため
順序を 4.1 → 4.4 → 3.3 に変えた（2.2 が 4.5 を吸収したのと同じ判断）。

| 層 | 内容 |
|---|---|
| `InferredType::Never` | **下端型（⊥）** を新設。あらゆる型へアップキャスト可。⚠ 注釈としては書けない（推論の内部表現） |
| 空リテラル | `[]` → `ListOf(Never)` ／ `{}` → `DictOf(Never, Never)` ／ 空 set → `SetOf(Never)` |
| `type_matches_exact` | `Never` はあらゆる型へ適合。**素の容器 → 型引数つき容器の 4 つの規則を撤去**（`List`→`ListOf` / `FixedList`→`FixedListOf` / `Set`→`SetOf` / `Dict`→`DictOf`）。`ListLikeOf` の `is_none_or` も同様に締めた |
| `open_never_to_any`（新設） | **注釈なしの束縛**では `Never` を `Any` へ開く（D-11 / U-6）。`Never` のまま束縛すると「要素を足せない空リスト」になる |

⚠⚠ **`Any` では駄目で `⊥` が必要だったことを実測で確認した。** `Any` は要素型の**上端**なので
`list[Any]` は `list[int]` の**スーパータイプ**。`[] : list[Any]` にすると
`mut xs: list[int] = []` がダウンキャストになって落ちる。

##### 仕様変更の帰結（2 件・どちらも実測で判明）

| 影響 | 内容 | 対応 |
|---|---|---|
| 既存例題 `collections/store_copy_semantics.ar` | `mut lst = []` が `list[Any]` になり `lst[0]` が `Any` → **`Any` への属性アクセスは明示ダウンキャストが必要**（既存の規則）という別のエラーになった | 方針どおり**例題側を直した**（`mut lst: list[list[int]] = []` と注釈を付ける） |
| 既存テスト `untyped_list_matches_list_of_any_ok` | `let xs = []` を `list[int]` の仮引数へ渡すテスト。`list[Any]` → `list[int]` はダウンキャストなので**落ちる** | 仕様に合わせて `untyped_empty_list_to_list_of_int_err` に改め、**注釈版が通る**テスト（`annotated_empty_list_to_list_of_int_ok`）を追加した |

⚠⚠ **U-6（注釈なしは `list[Any]`）には「渡せなくなる」コストがある。**
`let xs = []` は `list[Any]` なので `list[int]` を要求する場所へ渡せない（注釈が必要）。
`list[⊥]` のまま束縛すれば渡せるが「要素を足せない空リスト」になる。決定どおり `Any` を採ったが、
**この帰結は仕様として明記しておく必要がある**（例題 `upcast_only.ar` に書いた）。

⚠ 検体 `L11`（空コレクションの注釈必須）は **`NONE` のままが正しい**。U-6 の決定で
「注釈なしは `list[Any]`」と決めたのでエラーではない。検体に「仕様どおり」と明記した。

##### 検体は動かない（期待どおり）

4.1 は規則の**締め直し**で、これに依存していた検体（`L1` `L15`〜`L19`）は**タスク 2.7 で
既に閉じている**。4.1 の価値は「根本原因②の実装本体を撤去したこと」と
「`⊥` で `= []` を成立させたこと」。静的検査の割合は **59% のまま**。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | **773 passed**（テストを 1 件追加）/ 0 failed |
| `scan_examples.ps1` / `force_gate.ps1` | FAIL 0 件 / 0 fall back |
| `compare_python_impl.ps1` | 78/78 identical・stale 0 |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 188/206。差分 18 件は新規例題 16 件＋既知の既存 2 件のみ |
| `compare_wasm_frontend.ps1` | **276/276 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/upcast_only{,_error}.ar`

#### 4.4 の記録 【✅ 完了 2026-09-13】

##### 可否と結果型を 1 つの表で決めた（D-9）

判定は `infer_binop_result` が `Unresolved` を返すかで行う。**2 つの表を持つとずれる**ので
1 本に寄せた。⚠⚠ **そのため表の取りこぼしが偽陽性に直結する。** 実行時の挙動を
1 組み合わせずつ実測して表を作り直した:

| 演算子 | 以前のエラー | 実測に基づく修正 |
|---|---|---|
| `Add` | list / tuple の連結を知らない | `[1] + [2]` / `(1,) + (2,)` を追加（要素型は join） |
| `Mul` | `str * int` / `list * int` を知らない | 追加（`"a" * 1.5` は不可のまま） |
| `Mod` | `str % 任意`（書式化）を知らない | 追加（`1.5 % 2` は不可） |
| `Div` | **無条件 `Float`** | 数値同士のみに（`"a" / 2` を弾けるようになった） |
| ビット演算 | **無条件 `Int`** | `int` 同士のみに（`1.5 & 2` / `"a" & 1` を弾ける） |
| `FloorDiv` | — | `int` 同士のみ（`1.5 // 2` は実行時も不可） |

⚠ **クラスは素通し**（`__add__` 等で演算を定義できる）。`Unresolved` / `Never` も素通し。

##### 偽陽性 2 件を実測で見つけて直した

| 例題 | 原因 | 対応 |
|---|---|---|
| `collections/collection.ar` | **set 同士の分岐が素の `Set` しか見ていなかった**。タスク 2.7 以降 set リテラルは `SetOf(T)` に推論されるので分岐を外れ、ビット演算の表へ落ちて偽エラーになった | 分岐を `SetOf` にも対応させ、要素型も返すようにした（`\|` `^` は join・`&` `-` は左辺の要素型） |
| `exceptions/try_except.ar` | `let x = "hello" + 42` と**直接書いて実行時 `TypeError` を捕まえる**例題。静的エラーになって書けなくなった | 静的に型が決まらない経路（要素型なしの `list` の要素）から同じ演算に到達させるよう直した。例題の意図（実行時 `TypeError` の捕捉）は保たれている |

##### ⚠⚠ `==` / `!=` / `in` の厳密化は**撤回した**（仕様だった）

一度「`<` は厳密なのに `==` は無検査という非対称」を直す実装を入れたが、
**`examples/basics/equality_numeric_promotion.ar`（B2-b）が仕様として固定していた**:

- 等値は「**値の同一性**（型厳密・辞書のキーとハッシュが使う）」と
  「**式としての比較**（`uint → int → float` の一方向ラティスで昇格してから比べる）」の二層
- **`bool` は昇格ラティスの対象外**（`1 == True` は `False`。Python と違う）
- `1 == "a"` / `1 == None` / `[1] == [1.0]` はいずれも **`False`**（エラーではない）

非対称は**意図された設計**で、「異型に意味のある答えが無い」（順序比較）対
「常に意味のある答えがある」（等値）の区別だった。
⇒ 検体 `O4` `O5` `O8` は「塞ぐべき穴」ではなく**仕様**。検体に明記した（`O7` も同様）。

⚠ **棚卸しの分類を訂正する。** 最初の棚卸しで `O4` / `O5` / `O8` を「比較演算子が非対称＝穴」と
書いたのは誤りだった。既存例題が仕様として固定していることを見落としていた。

##### 結果

**検体**: `O1` `O2` `Z1` が `RUNTIME` → **`STATIC`**。静的検査の割合 59% → **61%**（70/114）。
⚠ 既存例題 `collections/list_concat_repeat_error.ar` も実行時 → 静的へ昇格した（コメントを更新）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo build` | 警告 0 |
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` / `force_gate.ps1` | FAIL 0 件 / 0 fall back |
| `compare_python_impl.ps1` | 78/78 identical・stale 0 |
| `compare_outputs.ps1 -A <フェーズ1 前>` | 188/208。差分 20 件は新規例題 17 件＋既知の既存 3 件のみ |
| `compare_wasm_frontend.ps1` | **278/278 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/arith_operand_check{,_error}.ar`

#### 4.3 の記録 【✅ 完了 2026-09-13・⚠ **起票時の方針を実測で変更した**】

##### ⚠⚠ 「受理をやめる」では例題が壊れた ⇒ 実測してから「地点を絞る」に変えた

起票時の内容は「`__cast__[T]` による受理を**やめて** `=>` を強制する」だった。
実際に `type_matches_exact` から受理を落とすと検体 `K6` は `NONE` → `STATIC` になり
`cargo test` も 773 件通ったが、**`scan_examples` が `examples/typing/other_typing.ar` で落ちた**:

```
argument 0 of 'double' expects 'int' but got 'Wrapper'
```

該当は「`=== cast: auto-cast for let parameters ===`」という節で、`double(w)` が
**正しく `42` を出していた**。つまり「受理したのに変換していない」のではなく、
**実行時が実際に変換している地点**があった。

##### どの地点で実行時が変換するのかを 1 つずつ実測した

フェーズ 1 前のバイナリ（`arrow_p0.exe`）に同じクラスを地点だけ変えて食わせた:

| 地点 | 実行時の挙動 |
|---|---|
| **`let` 仮引数** | `param: 42` — **変換する** |
| 変数束縛 | `var: <W object at …>` — 変換しない |
| フィールド代入 | `Error: value does not match declared type of field …`（A-3 の実行時検査が弾く） |
| 戻り値 | `ret: <W object at …>` — 変換しない |
| `mut` 仮引数 | `Error: unsupported operand types for Mul` — 変換しない |

実装は `src/interpreter/functions/execution.rs` にあり、コメントも一致していた:

> 自動キャスト: `let` パラメータに型アノテーションがあり、渡された値がインスタンスで
> かつ型が異なる場合、`__cast__[TypeName]` メソッドが定義されていれば自動的にキャストする。
> **`mut` パラメータは自動キャストしない。**

⇒ **バグは「受理そのもの」ではなく「地点を問わず受理していたこと」**だった。
D-7 の原則（**受理したなら変換地点がある**）は `let` 仮引数では守られていて、
それ以外の 4 地点で破れていた。

##### `Aliasing` を `Site`（地点）へ拡張した

タスク 3.3 で入れた `Aliasing { ByValue, WriteBack }` は、4.2 で暗黙 `int → float` を
廃止した結果**振る舞いの差が無くなっていた**（両アームが同じ判定に落ちる）。
そこへ「ユーザー定義キャストを許すか」という 2 つ目の軸が来たので、
**同じ場所に 2 軸を持つ 1 つの型**として書き直した:

```rust
pub(super) enum Site {
    LetParam,   // `let` 仮引数への束縛
    MutParam,   // `mut` 仮引数への束縛（書き戻しあり）
    Other,      // 変数束縛・フィールド代入・戻り値・要素型 …
}
```

| 地点 | 自明キャスト | ユーザー定義キャスト（`__cast__`） |
|---|---|---|
| `LetParam` | 許す | **許す** |
| `MutParam` | 許さない（書き戻し） | 許さない |
| `Other` | 許す | **許さない** |

受理の判定は `type_matches_exact`（**地点を知らない**述語）から
`types_compatible`（地点を受け取る唯一の入口・3.3 で作った）へ移した。
⚠ これは 3.3 の効果でもある: **入口が 1 つだったから軸を 1 箇所足すだけで済んだ。**

##### ⚠ `check_expected` の既定は `Other` にした

`check_expected` は仮引数以外（フィールド既定値・再代入・戻り値）からも呼ばれるので、
`param_mutable == false` を `LetParam` と読み替えてはいけない。**`Other` に倒した**。
仮引数の検査は `param_type_matches` が明示的に `Site::LetParam` を渡す。

##### 何が塞がったか

```
class Conv:
    mut n: int
    fn __cast__[int](self) -> int:
        return self.n
let x: int = Conv(5)
print(x)        # 旧: <Conv object at 0x...>   ← int 変数に Conv が居座る
print(x + 1)    # 旧: TypeError: unsupported operand types for `Add`
```

⇒ 静的エラー `'x' is declared 'int' but initialized with 'Conv'` になった。
容器経由の漏れ（`list[int]` に `Conv` が入る）も同時に塞がった。

##### 結果

**検体**: `K6` が `NONE` → **`STATIC`**。静的検査の割合は **65%（74/114）で変わらず**
（4.2 の時点で K6 以外は先に閉じていたため、内訳の `NONE` が 20 → 19 に減った）。

⇒ **「型検査が嘘をつく」2 件が両方とも解消**（1 件目は `and` / `or` ＝ 2.5）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo build --release` | 警告 0 |
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back |
| `compare_python_impl.ps1` | 84/84 identical・stale 0（新規 `user_cast_site_error` を `$knownDiff` に登録） |
| `compare_outputs.ps1 -A 08bb127` | 209/210。差分は**新規例題 1 件のみ**（旧バイナリは黙って実行し `ここには到達しない` を出す＝この検査が無かった証拠） |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **280/280 agreed・INVENTED 0** |
| `make-vsix.ps1` | VSIX 再生成済み |

**追加した例題**: `examples/typing/user_cast_site{,_error}.ar`

### フェーズ 5 — 義務を全地点へ行き渡らせる

| # | 内容 | 決定 | 依存 | 検体 |
|---|---|---|---|---|
| ~~**5.1**~~ | ~~複合代入の二段検査~~ → **✅ 完了 2026-09-14** | D-8 / D-9 | 4.4 | 下記「5.1 の記録」。`B6` `B10` `B11` `F2` が**全て STATIC** |
| ~~**5.2**~~ | ~~未検査の地点を埋める~~ → **✅ 完了 2026-09-14**（5.2a〜5.2d） | D-1 | 3.2 | 検体 12 件が**全て STATIC** |
| ~~5.2a~~ | ~~`block_return` / `loop_yield` / `yield`~~ → **✅ 完了 2026-09-14** | D-1 | 3.2 | 下記「5.2a の記録」。`X1`〜`X4` `C8` が**全て STATIC** |
| ~~5.2b~~ | ~~添字（代入の要素型・index の型・スライス境界）~~ → **✅ 完了 2026-09-14** | D-1 | 3.2 | 下記「5.2b の記録」。`L5`〜`L8` が**全て STATIC** |
| ~~5.2c~~ | ~~組み込みメソッド引数・可変長要素~~ → **✅ 完了 2026-09-14** | D-1 | 3.2 | 下記「5.2c の記録」。`L14` `C15` が**両方 STATIC** |
| ~~5.2d~~ | ~~trait フィールド代入の静的化~~ → **✅ 完了 2026-09-14** | D-1 | 3.2 | 下記「5.2d の記録」。`F3` → **STATIC**。⇒ **5.2 完了** |
| ~~**5.3**~~ | ~~`static mut` クラス変数への代入を検査~~ → **✅ 完了 2026-09-14** | D-1 | 3.2・1.2 | 下記「5.3 の記録」。`F4` → **STATIC** |
| ~~**5.4**~~ | ~~`match` の `case` パターン型を subject と照合~~ → **✅ 完了 2026-09-14** | D-1 | 3.2 | 下記「5.4 の記録」。`X5` → **STATIC** |
| ~~**5.5**~~ | ~~`if` / `while` の条件を `bool` 厳密に~~ → **✅ 完了 2026-09-14** | D-12 | **2.5** | 下記「5.5 の記録」。`K1` `K2` → **STATIC**。移行は予測どおり例題 1 箇所 |
| ~~**5.6**~~ | ~~`new_type` のコンストラクタ引数を検査~~ → **✅ 完了 2026-09-14** | D-1 | 3.2 | 下記「5.6 の記録」。`T3` → **STATIC** |
| ~~**5.7**~~ | ~~オーバーロード解決を実引数型で行う~~ → **✅ 完了 2026-09-14** | D-1 | 3.2 | 下記「5.7 の記録」。`C12` → **STATIC**。⇒ **フェーズ 5 完了** |

#### 5.1 の記録 【✅ 完了 2026-09-14】

##### 複合代入は型検査を**一度も通っていなかった**

起票時の想定より穴が大きかった。地点ごとに理由が違う:

| 地点 | 以前の状態 | 理由 |
|---|---|---|
| `x += v` | `check_binop` を**呼んでいなかった** | 推論（`infer(value)`）と VM の型特化注釈だけを行い、検査へ渡していなかった |
| `o.f += v` | 検査を**丸ごと省いていた** | 0-2 のコメント「複合代入で格納されるのは `v` ではない」は**正しい**が、代わりの検査を置いていなかった |

⇒ `x + "s"` はタスク 4.4 で静的エラーになったのに、**`x += "s"` だけ実行時まで判らない**
状態だった（検体 `B6` / `F2` が `RUNTIME` だったのはこれ）。

##### 右辺を左辺型と直接照合すると**両方向にずれる**（D-8）

実測した反例:

| コード | 右辺を直接照合すると | 正しい判定 |
|---|---|---|
| `mut t: str = "a"; t *= 3` | ⛔ 誤って弾く（右辺は `int`） | ✅ 通す（`str * int` → `str`） |
| `mut fmt: str = "n=%d"; fmt %= 42` | ⛔ 誤って弾く | ✅ 通す（`str % 任意` は書式化） |
| `__add__` が `str` を返すクラスに `v += V(2)` | ✅ **通してしまう**（右辺は `V`） | ⛔ 弾く（結果が `str`） |

⇒ **検査 1**（Kind 3: `x <op> v` が可能か）→ 結果型 `R` → **検査 2**（Kind 1: `R` → `typeof(x)`）。
実装は `check_compound_assign` 1 本で、変数・フィールド両方がここを通る。

##### クラスの結果型は**宣言された戻り値型**を引く（D-9）

`infer_binop_result` は組み込みの表だけを見るので、クラスが左辺だと `Unresolved`＝判定不能を
返し、検査 2 がそこで止まる。`binop_result_type` を足して演算子メソッドの戻り値型を引いた。

⚠⚠ **ダンダー名は推測で書くと実行時とずれる。** `interpreter/ops/operators.rs` の表を読んで
写した: `Div` は `__truediv__`、`FloorDiv` は `__floordiv__`、ビット演算は
`__and__` / `__or__` / `__xor__` / `__lshift__` / `__rshift__`。
演算子名から素直に綴った名前はどれも実在しない。

⚠ オーバーロードが複数あるときは**実引数で選ぶ必要がある**（タスク 5.7）。それまでは
シグネチャが 1 本のときだけ戻り値型を使う（誤った分岐の戻り値で弾かないため）。

##### ⚠ 例題を書いていて見つけた既存の VM 穴（5.1 とは無関係）

`p::Scored.score += 5`（**trait 名で修飾した属性への複合代入**）は
`VmForceError: cannot compile top-level statement 'AttrCompoundAssign' to bytecode` になる。
関数の中でも同じ（`cannot compile function 'bump'`）。**HEAD（5.1 の前）で実測して同じ**なので
5.1 が壊したものではない。型検査は通るので、VM コンパイラ側の未対応。
⚠ 修飾しない `p.score += 5` は通る（例題はそちらを使った）。

##### 結果

**検体**: `B6` `F2` が `RUNTIME` → **`STATIC`**、`B10` `B11` が `NONE` → **`STATIC`**。
静的検査の割合 65% → **68%**（78/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo build --release` | 警告 0 |
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（281 例題） |
| `compare_python_impl.ps1` | 84/84 identical・stale 0（`str %= int` 未実装と結果型検査なしの 2 件を `$knownDiff` に登録） |
| `compare_outputs.ps1 -A 0e7c986` | 211/212。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **282/282 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/compound_assign_two_stage{,_error}.ar`

#### 5.2a の記録 【✅ 完了 2026-09-14】

##### 3 つとも「値を囲み構文へ渡す」同じ義務なのに、**別々に無検査**だった

| 構文 | 以前 | 検体 |
|---|---|---|
| `block_return` | 実行時のみ | `X1` `X2` `X4` |
| `loop_yield` | 実行時のみ | `X3` |
| `yield` | **無検査**（実行時も通り抜ける） | `C8` |

⇒ 照合先を 1 本のスタック（`block_expr_expected`）に、検査も 1 本
（`check_block_expr_value`）に寄せた。地点ごとに書き分けると
「`block_return` だけ直して `loop_yield` が漏れる」形になる。

##### ⚠⚠ スタックを 2 本に分けたら例題が**偽エラー**で落ちた

最初は「`loop_yield` は入れ子のブロック式を貫いて外側のループ式へ届く」と考えて
`block_return_expected` と `loop_yield_expected` を**別のスタック**にした。
`scan_examples` が `examples/basics/block_return_typecheck.ar` で落ちてエラーが判った:

```arrow
let f = for i in range(4) ->list[int]:
    let _ = if i == 1 ->int:
        loop_yield "not checked here"   # 内側の注釈は `int` で list[T] ではない
        block_return 0                  # ⇒ loop_yield は検査されない
    else:
        0
    loop_yield i
```

この例題（#35）が「**いちばん内側の注釈が効く**」を仕様として固定していた。
⇒ **1 本のスタック**にして、`loop_yield` は「内側の注釈が `list[T]` のときだけ」
要素型と照合する形に直した。

⚠ **既存例題が仕様を固定していることを、実装前に読んでいなかった。** 4.4 で
`equality_numeric_promotion.ar` に同じ形でつまずいたのと同じ失敗。

##### 積むのは「注釈が付いた式」だけ

- `Stmt::Block` / `Stmt::If` など**文**は積まない ⇒ 中の `block_return` は外側の注釈と
  照合される（例題 7・8 がこの形）。`break` が入れ子の `if`/`match`/`block:` を貫いて
  ループへ届くのと同じ扱い。
- **関数・`gen` の本体は `None` を積む**（`with_fn_body`）。継承すると入れ子 `fn` の
  `block_return` が外側のブロック式の注釈と照合されて偽エラーになる
  （`current_fn_return` / `in_gen_body` を張り替えているのと同じ理由）。

##### `gen` の `->T` を `current_fn_return` へ入れた

`yield` の照合先が無かったのは、`check_gen_def` が `enter_fn` を**呼んでいなかった**から。
`gen` の `->T` は「`yield` 1 回分の型」なので、`return` が使う場所と同じ
`current_fn_return` へ入れて共有した。

##### 結果

**検体**: `X1`〜`X4` が `RUNTIME` → **`STATIC`**、`C8` が `NONE` → **`STATIC`**。
静的検査の割合 68% → **73%**（83/114）。

⚠ 既存例題 `examples/basics/block_return_typecheck_error.ar` が実行時 → 静的へ昇格した
（「静的型検査はこの形を捕まえない」というコメントを更新）。実行時検査は**残してある**
（静的に型が決まらない経路はそちらが受け持つ）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（283 例題） |
| `compare_python_impl.ps1` | 84/84 identical・stale 0 |
| `compare_outputs.ps1 -A 3dabedf` | 212/214。差分 2 件は新規例題 1 件＋昇格した既存例題 1 件 |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **284/284 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/block_expr_value_static{,_error}.ar`

#### 5.2b の記録 【✅ 完了 2026-09-14】

##### 実測した実行時の規則（先に測ってから書いた）

| 容器 | 添字に許される型 | 外れたとき |
|---|---|---|
| `list` / `fixed_list` / `list_like` / `str` / `tuple` | `int` ・ `Index` ・ スライス | `TypeError` |
| `dict[K, V]` | **`K` と同じ型** | **`KeyError`**（型エラーですらない） |
| `set` | **無し**（添字アクセスできない） | `TypeError` |

⚠⚠ **`bool` と `float` は添字にできない**（`xs[True]` も `xs[1.5]` も `TypeError`）。
真偽値が整数として通る言語の癖で書くと落ちるので、静的に弾く価値がある。

⚠⚠ **`dict` のキーに数値昇格は効かない。** `dict[float, int]` を `int` のキーで引くと
`KeyError`（実測）。等値比較は `uint → int → float` で昇格する（4.4 で確認した B2-b の仕様）のに、
**辞書引きはハッシュなので昇格しない**。⇒ `==` と同じ規則で判定してはいけない。

##### 添字代入は**完全に無検査**だった（検体 `L5`）

実測:

```
mut xs: list[int] = [1,2];      xs[0] = "s"    ⇒ ['s', 2]
mut d: dict[str,int] = {"a":1}; d[1] = 2       ⇒ {'a': 1, 1: 2}
mut d: dict[str,int] = {"a":1}; d["b"] = "s"   ⇒ {'a': 1, 'b': 's'}
```

**実行時エラーにすらならない**ので、値が後で `+` などに流れて初めて壊れる。
⇒ `infer(target)` が返す要素型 / 値型をそのまま期待型に使って照合する
（添字そのものの型は `infer` の中で検査済みなので、容器を二度推論しないで済む）。

##### ⚠⚠ ついでに見つけた**推論のバグ**: スライス添字が要素型を返していた

```arrow
let xs: list[int] = [1,2,3]
let y: int = xs[0:2]        # 旧: 黙って通る。実行時には int 変数に [1, 2] が入る
```

`Expr::Subscript` は添字がスライスかどうかを見ずに `ListOf(T)` → `T` を返していた。
実測（`eval_subscript_slice`）: list→list ／ str→str ／ tuple→tuple ／
クラスは `__getitem__` へ委譲 ／ **それ以外（`fixed_list` を含む）は実行時 `TypeError`**。
⇒ スライス添字は「同じ種類の容器」を返すように直した。
⚠ tuple は**要素数が変わる**ので静的には決められず `Unresolved` に倒した。

##### ⚠ `set` の添字に**嘘の型**を与えていた

`SetOf(T)` の添字に `T` を返していたが、`set` は `'set' object is not subscriptable` で
**必ず**実行時エラーになる。診断（`NotSubscriptable`）を出し、型は `Unresolved` にした。

##### 偽陽性 1 件を `scan_examples` が見つけた

`collection.ar` の**スライス代入** `sl_a[Index(1):Index(3)] = [20, 30]` を
要素型と突き合わせて落ちた。右辺は「要素」ではなく**要素の配列**で、実測では
list / tuple / str のどれでも受け付ける（同じ例題が `(20, 30)` と `"abc"` を渡している）。
⇒ 添字がスライスのときは値の照合を**しない**（別の義務なので 5.2b では扱わない）。

##### 正しい検出 2 件（例題側を直した）

| 例題 | 何を書いていたか | 直し方 |
|---|---|---|
| `store_copy_semantics.ar` | `mut lst2 = [0]`（＝`list[int]`）に `list[int]` を代入 | `list[list[int]]` と注釈（同ファイルの `append` 節が 4.1 で既に同じ直し方をしている） |
| `equality_depth_limit_error.ar` | `mut b = [1, 2]` に `b[0] = b` | `list` と注釈（同ファイルの `x` / `y` と同じ意図） |

⚠ どちらも「**注釈が無い束縛にも推論型で同じ厳格さ**」の帰結で、緩めずに例題を直した。

##### 結果

**検体**: `L5` が `NONE` → **`STATIC`**、`L6` `L7` `L8` が `RUNTIME` → **`STATIC`**。
静的検査の割合 73% → **76%**（87/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back |
| `compare_python_impl.ps1` | 84/84 identical・stale 0 |
| `compare_outputs.ps1 -A bb51540` | 214/216。差分は**新規例題 2 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **286/286 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/subscript_static{,_error}.ar`

#### 5.2c の記録 【✅ 完了 2026-09-14】

##### ⚠⚠ 可変長引数は「**全部まちがえると捕まるのに 1 つ混ぜると通る**」形をしていた

実測:

```arrow
fn f(let ...: int) -> int: ...
f(... = "a", "s")     # ⛔ 捕まる（全部 str ＝ list[str] に推論される）
f(... = 1, "s")       # ✅ 通っていた
```

原因は推論側だった。可変長引数の型を「**全要素が同じ型のときだけ `list[T]`、混ざったら素の
`list`**」と決めていて、素の `list` は下流の検査（`Some((_, IT::ListOf(elem_ty)))` で受ける）に
**当たらない**。⇒ **根本原因②「要素型を捨てると何とでも適合する」がここに残っていた。**
コレクションリテラルと同じ合成（`join_elem_types`・タスク 2.7）に寄せて閉じた。

⚠ 「実際のコードほど捕まらない」（混ざるのが普通）ので、検体の `NONE` は
**穴の大きさを過小評価していた**。

##### 組み込みメソッドは**実装側の一覧を読んでから**書いた

対象は「要素を 1 つ受け取るメソッド」だけ:

| レシーバ | メソッド |
|---|---|
| `list` / `fixed_list` / `list_like` | `append` |
| `set` | `add` ・ `discard` ・ `remove` |

⚠⚠ **推測で足すと死んだ枝になる。** 実測すると `insert` / `extend` / `remove` / `index` /
`count`（list）・`get`（dict）は**存在しない**
（`AttributeError: 'list' object has no method 'insert'`）。Python の知識で書くと外す。

⚠ `union` / `intersection` 等は**集合そのもの**を受け取るので対象外
（要素型と突き合わせると偽エラーになる）。

⚠ 弾かなかった場合に何が起きるかは地点で違う（実測）: `list.append` と `set.add` は
**黙って異型を入れる**（`[1, 's']` / `{1, 's'}`）、`set.discard` は黙って何もしない、
`set.remove` は `KeyError`。どれも「要素型が守られない」ことに変わりはない。

##### 番兵値がエラー文言に漏れていた

可変長の検査が効くようになって初めて `argument 18446744073709551615 of 'count_all'` が
表に出た（`param_index: usize::MAX` が可変長を表す番兵）。
`the variadic argument of ...` に直した。⚠ **検査が動いていなかったので誰も気づけなかった**
形のバグで、検体を STATIC にした副産物。

##### 正しい検出 3 件（例題側を直した）

| 例題 | 何を書いていたか | 直し方 |
|---|---|---|
| `store_copy_semantics.ar` | `mut z = [1]` に `z.append(z)`、`mut s = {0}` に `s.add(c)` | `list` / `set[list[int]]` と注釈 |
| `equality_depth_limit_error.ar` | `mut a = [1]` に `a.append(a)` | `list` と注釈 |
| `fixed_list_error.ar` | — | **実行時 → 静的へ昇格**（コメント更新） |

##### 結果

**検体**: `L14` `C15` が `NONE` → **`STATIC`**。静的検査の割合 76% → **78%**（89/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（285 例題） |
| `compare_python_impl.ps1` | 84/84 identical・stale 0 |
| `compare_outputs.ps1 -A 656c335` | 216/218。差分は新規例題 1 件＋昇格した既存例題 1 件 |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **288/288 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/collection_method_args{,_error}.ar`

#### 5.2d の記録 【✅ 完了 2026-09-14・⇒ **5.2 完了**】

##### `o::T.f` は**型を返していなかった**

`Expr::TraitAccess` の推論が `Unresolved` を返していた。`Unresolved` は
「何でも通る」期待型なので、読みの型も判らず、代入は**丸ごと無検査**だった。
止めていたのは A-3 で入れた実行時検査（`store_field`）だけ。
宣言は `trait_field_details` に揃っているので引くようにした。

⚠ メソッド（`o::T.m()`）はここでは解決していない。呼び出しの検査は `infer_call` の
別経路で、そちらを変えると影響範囲が広い。

##### ⚠⚠ 暗黙のコンストラクタが**この経路を通っていた**

`scan_examples` が `trait_conformance.ar` で落ちて分かった:

```
field 'item' of class 'Holder' is declared 'T' but got 'int'
```

例題に `::` は 1 つも書かれていない。**trait のフィールドを持つクラスの `C(...)` が
内部で `self::T.f = arg` の形で代入している**ため、検査がコンストラクタ引数にも
効いていた（カバー範囲としては良い。ただし下の guard が要る）。

##### `mentions_type_param` は**ここでは効かない**

`trait Holder[T]: mut item: T` を `class IntBox(Holder[int])` が実装するとき、
期待型は `T` のままで、具体型引数（`int`）は**基底名 `Holder` だけでは判らない**。
`mentions_type_param` は「**いま見えている**型変数」しか見ず、`IntBox` の中からは
`Holder` の `T` は見えていないので素通りしていた。
⇒ レジストリから trait の**テンプレート引数名**を引いて突き合わせる
`mentions_trait_param` を足した。`trait_conformance.ar` が
「型変数を含む要求は照合を見送る」と明記している方針そのもの。

⚠ 型変数を**含まない**要求（`trait Counted[T]: mut count: int`）はテンプレート trait でも
検査される（例題で固定した）。

##### 結果

**検体**: `F3` が `RUNTIME` → **`STATIC`**。静的検査の割合 78% → **79%**（90/114）。
⇒ **タスク 5.2 の検体 12 件（`L5`〜`L8` `L14` `C8` `C15` `X1`〜`X4` `F3`）が全て STATIC。**

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（289 例題） |
| `compare_python_impl.ps1` | 85/85 identical・stale 0 |
| `compare_outputs.ps1 -A 8995433` | 219/220。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **290/290 agreed・INVENTED 0** |

**追加した例題**: `examples/classes/trait_field_assign_static{,_error}.ar`

#### 5.3 の記録 【✅ 完了 2026-09-14】

##### **同じフィールドなのに経路で扱いが割れていた**

実測:

| 書き方 | 以前 |
|---|---|
| `c.n = "s"`（インスタンス経由） | ⛔ 静的に弾かれる |
| `C.n = "s"`（クラス名経由） | ✅ **黙って通り `s` を出す** |

⚠ 期待型の計算は**合っていた**。`let x: str = C.n` は以前からちゃんと弾かれる
（`infer_attr` が `int` を返している）。穴は**レシーバの解決**で、
`class_and_subst` が `NamedInstance` / `GenericInstance` しか知らず、
クラス名そのものの型（`TypeValOf(NamedInstance(C))`）には `None` を返していた。
呼び出し側はそこで `return` していたので、**照合に到達する前に抜けていた**。

⇒ レシーバの解決を `receiver_class` に切り出し、`TypeValOf` を剥がす経路と
「変数として引けないクラス名」の経路を足した。

⚠ `static let` は存在しない（`ParseError: expected 'fn' or 'mut' after 'static'`）ので、
可変性の検査は要らない。

##### 結果

**検体**: `F4` が `NONE` → **`STATIC`**。静的検査の割合 79% → **80%**（91/114）。

⚠ ゲート実行中に `cargo test` が 1 度だけ `772 passed; 1 failed` を出したが、
**続けて 3 回走らせて再現しなかった**（773 passed）。ビルド直後の実行だったので
一時ファイルの競合と見ている。落ちたテスト名は取れていない。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed（上記のとおり 1 度だけ再現しない失敗あり） |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（291 例題） |
| `compare_python_impl.ps1` | 86/86 identical・stale 0 |
| `compare_outputs.ps1 -A 1d0ea51` | 221/222。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **292/292 agreed・INVENTED 0** |

**追加した例題**: `examples/classes/static_mut_class_assign{,_error}.ar`

#### 5.4 の記録 【✅ 完了 2026-09-14】

##### ⚠⚠ これは 4.4 で**撤回した** `==` の厳密化とは別物

一見すると「4.4 で `1 == "a"` を弾くのをやめたのに、`case "s"` は弾くのか」と
矛盾して見えるので、理由を残す:

| | `a == "s"` | `match a: case "s":` |
|---|---|---|
| 結果 | `False` — **意味のある答え** | このアームに**決して入らない** |
| 書いた人の意図 | 「違うなら偽でいい」 | 「この場合を処理したい」 |
| 分類 | **仕様**（B2-b が固定） | **アームが死ぬ**（3.4 の `UnknownGuardType` と同系統） |

⇒ 弾くのは後者だけ。`==` の検査は入れていない。

##### 判定は `==` と**同じ規則**に合わせた（実測してから書いた）

| subject | pattern | 実行時 |
|---|---|---|
| `int` | `1.0` | **一致する**（`uint → int → float` の昇格ラティス） |
| `float` | `1` | **一致する** |
| `int` | `True` | 一致しない（`bool` はラティスの対象外） |
| `str` | `"x"` | 一致する |
| enum | enum メンバー | 一致する |
| `list[int]` | `[1, 2]` | 一致する |

⚠ 「静的検査だけ `==` より厳しい」状態を作ってはいけない。`case 1.0` を弾いていたら
**実行時には一致するアームを殺す**ことになる。

⚠ クラス（`__eq__` を定義できる）・enum・`Union`・`Any`・`Unresolved` は**素通し**。

##### 結果

**検体**: `X5` が `NONE` → **`STATIC`**。静的検査の割合 80% → **81%**（92/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（293 例題） |
| `compare_python_impl.ps1` | 87/87 identical・stale 0 |
| `compare_outputs.ps1 -A 2a91c2b` | 223/224。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **294/294 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/match_case_pattern_type{,_error}.ar`

#### 5.5 の記録 【✅ 完了 2026-09-14】

##### 移行コストは**予測どおり例題 1 箇所**だった

起票時に「条件に裸の識別子を使う箇所は 33 あるが、非 bool は
`examples/classes/operator_overload.ar:87` の `if empty:` だけ」と実測していた。
実際に入れて `scan_examples` が落ちたのも**その 1 箇所だけ**。

⚠ `Bag` は `__bool__` を定義しているので「常に真」ではない。それでも D-12 の決定
（「bool 値のみ許可」）に従って `if empty.__bool__():` へ移行した。
**`__bool__` が死ぬわけではない**（`not` / `and` / `or` は今も `eval_truthy` 経由で
`__bool__` を呼ぶ）ので、例題にその実演（`print(not empty)`）を足した。

##### ⚠⚠ 偽陽性を通じて **join のコピーが 3 つある**ことが判った

`examples/apps/spider_render.ar`（import が解決しない単体解析）で

```
the condition of 'if' must be 'bool', got 'Union[bool, unknown]'
```

が出た。`Union[bool, unknown]` ＝「**半分だけ判っている**」型で、こんなものを作る
join が 2 箇所あった:

| 場所 | `Unresolved` の扱い |
|---|---|
| `join_elem_types`（コレクションリテラル） | **潰す**（どれかが `Unresolved` なら全体が `Unresolved`）✅ |
| `join2`（連結演算） | 潰さない ⛔ |
| `infer_binop_result` の `And` / `Or` | **`join2` を呼ばず同じ規則を直書き**していた ⛔ |

⇒ `And` / `Or` を `join2` へ寄せ、`join2` に `Unresolved` を潰す規則を入れて 3 つを 1 つにした。
判らない側が混ざったら**全体が判らない**、が 3 箇所で同じになった。

⚠ この偽陽性は `scan_examples` では見つからない（`spider_render.ar` は import 専用モジュールで
単体実行されない）。**`compare_wasm_frontend` が拾った** — エディタ側が
「arrow.exe には無い診断」を出したことで表に出た形。ゲートを全部回す意味がここにあった。

##### 足場の撤去

タスク 3.1 で置いた `walk_obligation_pending`（「義務はあるが未実装」と宣言して歩く
ラッパ）は、**フラグを付けた地点をすべて実装し終えた**ので撤去した。
残すと「義務が無い」と区別できない死んだ足場になる。`#[must_use] infer` と `walk` は残る。

##### 結果

**検体**: `K1` `K2` が `NONE` → **`STATIC`**。静的検査の割合 81% → **82%**（94/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（295 例題） |
| `compare_python_impl.ps1` | 88/88 identical・stale 0 |
| `compare_outputs.ps1 -A 8dc4139` | 225/226。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **296/296 agreed・INVENTED 0**（偽陽性を見つけたのがこれ） |

**追加した例題**: `examples/typing/condition_must_be_bool{,_error}.ar`
**移行した例題**: `examples/classes/operator_overload.ar`（`if empty:` → `if empty.__bool__():`）

#### 5.6 の記録 【✅ 完了 2026-09-14】

##### 照合先が**そもそも無かった**

`new_type Meters: float` に `Meters("s")` が黙って通っていた。`new_type` は
`known_class_names` と `new_type_originals` にしか登録されず、`__init__` の
シグネチャを持たないので、引数を突き合わせる相手が無い。
実行時が見ているのも**個数だけ**（`function takes 1 argument(s), got 2`）なので、
実行時エラーにもならず `<Meters object at 0x…>` が出来ていた。

##### ⚠⚠ 基底が**クラス**のときは検査してはいけない

`scan_examples` が `polymorphism.ar` で落ちて分かった:

```
argument 0 of 'Kilometers' expects 'Meters' but got 'int'
```

`new_type Kilometers: Meters` の `Meters` は**クラス**で、`Kilometers(5)` の `5` は
「`Meters` を包む値」ではなく **`Meters` のコンストラクタ引数**
（レジストリが `class_method_sigs` を引き継いでいる）。
⇒ `new_type` の連鎖を**根まで辿り**、根がプリミティブのときだけ検査する。
`Kg: Meters: float` は `float` を要求し、`Kilometers: Vec`（クラス）は見送る。

##### 結果

**検体**: `T3` が `NONE` → **`STATIC`**。静的検査の割合 82% → **83%**（95/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（297 例題） |
| `compare_python_impl.ps1` | 88/88 identical・stale 0（`new_type` の連鎖が py 未実装なので `$knownDiff` に登録） |
| `compare_outputs.ps1 -A dec83f8` | 227/228。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **298/298 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/new_type_ctor_arg{,_error}.ar`

#### 5.7 の記録 【✅ 完了 2026-09-14・⇒ **フェーズ 5 完了**】

##### ⚠⚠ オーバーロードを**書いた瞬間に型検査が消えて**いた

絞り込みは**引数の個数だけ**で行われ、個数の合う候補が 2 つ以上あると
`count_matching.len() != 1` で**検査を丸ごと諦めて**いた（メソッド側・自由関数側の両方）。

```arrow
class C:
    fn m(self, let v: int) -> int: ...
    fn m(self, let v: str) -> int: ...
c.m(1.5)        # 旧: 素通り。実測では 1.5 を出していた
```

⇒ **引数が 1 本しかない関数より、オーバーロードした関数の方が緩い**という逆転。
この campaign で何度も出てきた「判らないものは通す」が、ここでは
「**判ろうとしていない**」になっていた。

##### 絞り込みの規則

| 残った候補 | 動作 |
|---|---|
| ちょうど 1 つ | それを使う（以降の引数検査が普通に走る） |
| 0 個 | `NoOverloadForArgTypes` を報告 |
| 2 つ以上 | **絞り込まない**（どれを選んでも嘘になりうる） |

⚠ 安全側に倒す条件（いずれかに当たれば絞り込まない）:
キーワード引数・可変長引数が混ざっている／候補に可変長パラメータがある／
実引数に判定材料の無い型（`Unresolved` / `Any`）がある。

⚠ メソッドと自由関数で**同じ helper を共有**した。別々に書くと片方だけ直す形になる
（3.3 で入口を 1 つにしたのと同じ理由）。

##### 副次効果: タスク 5.1 の保留が解ける見込み

5.1 の `binop_result_type` は「オーバーロードがあると実引数で選ぶ必要がある（タスク 5.7）」
としてシグネチャが 1 本のときだけ戻り値型を使っていた。その絞り込みが手に入ったので、
`__add__` のオーバーロードにも広げられる。⚠ **ただし今回は広げていない**
（複合代入の被演算子は 2 つで、この helper は呼び出し引数の配列を前提にしている）。

##### 結果

**検体**: `C12` が `NONE` → **`STATIC`**。静的検査の割合 83% → **84%**（96/114）。
⇒ **フェーズ 5（5.1〜5.7）完了。**

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 773 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（299 例題） |
| `compare_python_impl.ps1` | 88/88 identical・stale 0（py はオーバーロードを型でディスパッチしないので `$knownDiff` に登録） |
| `compare_outputs.ps1 -A c553d68` | 229/230。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **300/300 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/overload_arg_types{,_error}.ar`

### フェーズ 6 — 実行時との一本化

| # | 内容 | 決定 | 依存 | 備考 |
|---|---|---|---|---|
| ~~**6.1**~~ | ~~実行時・VM の判定 3 本を 3 分類から導出する~~ → **✅ 完了 2026-09-14** | D-1 | フェーズ 4 | 下記「6.1 の記録」。⇒ **フェーズ 6 完了** |

---

## 4. 決定 → タスク 対応表

| 決定 | 内容 | 主タスク | 関連タスク |
|---|---|---|---|
| D-1 | 3 分類 | **3.3** | 5.1〜5.7（適用先） |
| D-2 | 型式解決後に検査 | **1.1** | — |
| D-3 | アップキャストのみ | **4.1** | 2.7 |
| D-4 | `Unresolved` にも適用（推論を埋める） | **2.1 / 2.2 / 2.3 / 2.8** | — |
| D-5 | 暗黙 `int → float` 廃止 | **4.2** | 2.4（同時） |
| D-6 | 組み込み関数の戻り値型 | **2.4** | 4.2（同時） |
| D-7 | `=>` 強制（`__cast__` の受理を **`let` 仮引数だけに絞る**） | ~~**4.3**~~ ✅ | — |
| D-8 | `+=` の二段検査 | ~~**5.1**~~ ✅ | 4.4 |
| D-9 | Kind 3 は結果型も返す | ~~**4.4**~~ ✅ | ~~5.1~~ ✅ |
| D-10 | `and`/`or` の結果型を join に | **2.5** | 2.6 |
| D-11 | `list[⊥]` / 注釈なしは `list[Any]` | **4.1**（D-3 と同時） | — |
| D-12 | 条件は `bool` のみ | **5.5** | 2.5（前提） |
| D-13 | `function` は引数反変・戻り値共変 | **4.5** | 2.2 |
| D-14 | 妥当性検査を 2 系統目に | **3.4** | — |

## 5. 依存関係

```
フェーズ1（独立したバグ修正）───────────────────────────┐
                                                        │ 1.2 → 5.3
フェーズ2（推論）──→ フェーズ3（機構）──→ フェーズ4（規則）──→ フェーズ6（実行時）
     │                      │ 3.2                 │ 4.4
     │ 2.5 ─────────────────┼─────────────────────┼──→ 5.5
     │ 2.4 ─────────────────┼─────────────────────┼──→ 4.2（同時）
     │                      └──→ フェーズ5（適用）←┘
```

### 同時に入れなければならない組

| 組 | 理由 |
|---|---|
| **4.1 = D-3 ＋ D-11** | アップキャストのみ化だけだと `mut xs: list[int] = []` が落ちる（`[]` が素の `list` → `list[int]` はダウンキャストになる） |
| **4.2 ＋ 2.4** | 暗黙キャスト廃止だけだと変換が無検査の `float()` を経由して穴が移動する |

### 順序が必須の組

| 順序 | 理由 |
|---|---|
| **2.5 → 5.5** | `and`/`or` の結果型が `Bool` のままだと条件の `bool` 厳密化が機能しない |
| **1.2 → 5.3** | `StaticMut` が不変扱いのままだと検査を足しても代入自体が塞がれている |
| **2.2 → 4.5** | 関数値に型が付かないと分散規則を適用する相手がいない |
| **フェーズ2 → 3.1** | 推論が空のまま分離しても検査の材料がない |

## 6. 旧採番からの対応表

⚠ 本書の旧版と `type_binding_enforcement_plan.md` が使っていた採番。

| 旧 | 新 |
|---|---|
| `D-1`（3 分類＋方向） | D-1 ＋ **D-3**（方向を分離した） |
| `D-2` | D-2 |
| `D-3`（Unresolved へ適用） | D-4 |
| `D-4`（`=>` 強制） | D-7 |
| `D-5`（`+=` 二段） | D-8 |
| `D-6`（結果型） | D-9 |
| `D-7`（`list[⊥]`） | D-11 |
| `D-8`（`and`/`or`） | D-10 |
| `U-1` | D-5 |
| `U-2` | D-12 |
| `U-3` | D-14 |
| `U-4` | **消滅**（D-5 の廃止により合成型の曖昧性が発生しない） |
| `U-5` | D-13 |
| `U-6` | D-11 に統合 |
| `R-1` | タスク 2.1〜2.3 |
| `R-2` | タスク 3.1・3.2 |
| `R-3` | タスク 2.7 |
| `R-4` | タスク 2.9 |
| `R-5` | タスク 6.1 |
| `R-6` | タスク 1.2 |
| `R-7` | タスク 1.3 |
| `R-8` | D-6 ＋ タスク 2.4 |
| `T-0` | タスク 1.1 |
| `T-1` | タスク 2.1〜2.3 |
| `T-2` | タスク 3.1・3.2 |
| `T-3` | タスク 3.3・4.1 |
| `T-4` | タスク 4.1（3.3 と統合） |
| `T-5` | タスク 5.1 |
| `T-6` | タスク 4.2・4.3 |
| `T-6b` | タスク 2.5 |
| `T-7` | タスク 3.4 |
| `T-7b` | タスク 5.5 |
| `T-8` | タスク 6.1 |
| `T-9` | タスク 1.2・1.3・2.9 |
| `L-1`（`__cast__`） | D-7 ／ タスク 4.3 |
| `L-2`（`Intersection`/`Result`） | D-2 ／ タスク 1.1 |
| `L-3`（`Box[T]`/`function` が `Unresolved`） | D-4 ／ タスク 2.1・2.2 |
| `S-1`（`StaticMut`） | タスク 1.2 |

⚠ **検体 ID（`B1` / `O9` / `K4` 等）は変更していない。** ファイル名に焼いてあり、
義務の識別子であってタスクではない（冒頭「採番の規則」）。

## 7. 撤回した過去の評価

| 撤回対象 | 理由 |
|---|---|
| `type_binding_enforcement_plan.md` §7 #6「テンプレート実体化の戻り値型は…型変数の置換が必要（難しい）」 | A-2 で `GenericInstance` と `class_and_subst` ができた時点で機械的な作業になっていた。`call_check.rs:203` は `type_args` を既に持っている |
| 「3 分類では順序問題が残る」 | 地点 × 型の種類 → Kind の割り当てが決まれば順序は消える。残っていた合成型の曖昧性も D-5 で消滅 |
| 「`Kind 2` はダウンキャストなので不健全」 | アップキャストのみに限定（D-3） |
| 「`list[Any]` で空リテラルを表す」 | `Any` は要素型の**上端**なので方向が逆。`list[⊥]` が正しい（D-11） |

#### 6.1 の記録 【✅ 完了 2026-09-14・⇒ **フェーズ 6 完了**】

##### ⚠⚠ `uint` で **3 者不一致**を実測した

`let x: uint = 5` の実体は `Value::Int`（`Value::UInt` が生まれるのは**ハンドル値と
`uint()` 変換だけ**）。同じ値・同じ型名なのに地点で答えが違った:

| 経路 | 述語 | 以前 | 今 |
|---|---|---|---|
| `x is uint` | `value_is_type` | **False** | True |
| `block ->uint: block_return 5` | `value_matches_type_ann` | **TypeError** | 通る |
| フィールド代入 | `TypeTag` ＋ A-3 の相互許容 | 通る | 通る |

さらに静的側では `InferredType::from_ann("uint")` が**表に無く** `Unresolved`（＝何でも通る）
になっていたので、`let x: uint = "s"` すら素通りしていた。
⇒ **4 者が 4 通りの答えを持っていた。**

##### 1 本の表に寄せた

`primitive_ann_matches(ann, val) -> Option<bool>` を実行時の**唯一の表**にした:

- `value_matches_type_ann` … 表 → `Optional` / `Union` → `value_is_type`
- `value_is_type` … 表 → protocol → クラス / trait
- 静的 `from_ann` … `"int" | "uint" => Int`

`value_is_type` にあった**プリミティブの 2 本目の写し**（`Value::Int => "int"` …）は削除した。
`uint`（`Value::UInt` だけを要求）・`function`（`JsProcFn` を含まない）・
`fixed_list` / `list_like` の扱いがそこで割れていた。

##### `TypeTag` は直書きのまま残し、**ずれを検出するテスト**を置いた

`TypeTag::matches` は VM のホットパスなので表を引かず `match` で直書きする。
**規則が 2 つあるという意味ではない**ので、
`vm::op::type_tag_tests::tag_agrees_with_runtime_table` が
`{Any,int,uint,float,str,bool} × {Int,UInt,Float,Str,Bool,None}` の全組み合わせで
両者の一致を検証する。片方を直したらテストが落ちる。

⚠ この網のために `interpreter::ops` を `pub(crate)` にした。

##### 整数族の規則

`int` / `uint` は**相互に許容する**。`uint` の位置で `Value::UInt` だけを要求すると、
実バグを塞がずに**正常なコードが落ちる**（A-3 が `store_field` で先に踏んだ）。
`str` / `bool` の混入は従来どおり弾く。

##### 結果

**検体は動かない**（6.1 は新しい検査を足すのではなく、既にある判定の**答えを揃える**タスク）。
静的検査の割合は **84%（96/114）のまま**。

⚠ `compare_bytecode` で**バイトコード完全一致**（249/249）を確認した。
`from_ann("uint")` が `Int` を返すようになったので型特化が変わる可能性があったが、変化なし。
⚠ 負の対照（同一 exe 同士）を同じセッションで先に取った。
⚠⚠ **A/B は絶対パスで渡すこと。** 相対パスだと `Process::Start` が
`WorkingDirectory` ではなく呼び出し側の cwd で解決し、全件「A=1 lines」という
**偽の全差分**になる（今回踏んだ）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | **774 passed** / 0 failed（ずれ検出テストを 1 本追加） |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（300 例題） |
| `compare_python_impl.ps1` | 88/88 identical・stale 0 |
| `compare_outputs.ps1 -A 2da64da` | 230/231。差分は**新規例題 1 件のみ** |
| `compare_bytecode.ps1 -A 2da64da` | **249/249 identical**（負の対照も 249/249） |
| `hash_eq_identity.ps1` | consistent |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **301/301 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/runtime_type_predicates.ar`
（`_error` 版は無い。「弾かれる例」ではなく「**揃っていること**」を固定する例題）

---

## §8 最終状態（フェーズ 1〜6 完了・2026-09-14）

### 到達点

| | 着手前 | 完了時 |
|---|---|---|
| 静的に検査されている型義務 | **34%**（39/114） | **84%**（96/114） |
| `NONE`（どこでも検査していない） | 49 | **7** |
| `RUNTIME`（実行時だけ） | 26 | **11** |
| 適合判定の独立実装 | **4 本**（互いに食い違う） | **1 本 ＋ ずれ検出テスト** |

### 残り 18 件の内訳

⚠⚠ **この節は 2026-09-14 に書き直した。** 最初は「実行時が受け持つのが正しい（10 件）」と
まとめたが、**検体の中身を読まずに種別名だけで分類していた**。実際に読むと、
`C13`（`let a: int = 1` の `a()`）・`K3`（`for v in a`）・`O6`（`-"s"`）のように
**静的型が判っているのに黙っているだけ**のものが多数あった。
⇒ 「実行時が最後の砦」で片付けず、**原因別**に並べ直す。

#### A. 仕様であって穴ではない（2 件）— 閉じてはいけない

| 検体 | 内容 | 根拠 |
|---|---|---|
| `L11` | 注釈なしの空リテラル `let xs = []` | D-11 / U-6。`list[Any]` として legal |
| `O7` | `and` の被演算子型が違う | D-10。`and` / `or` は join を返す。エラーは**条件位置**で D-12（5.5）が弾く |

⚠ `O4` `O5` `O8`（`==` / `!=` / `in` の異型比較）も長らくここに入れていたが、
**「仕様」の実体は例題 1 ファイル**（`equality_numeric_promotion.ar`）だと実測で判った。
異型比較を静的エラーにする案の評価は §9。

#### B. 「判らない」と「エラー」を取り違えている（4 件）— **根本原因①の残り**

| 検体 | 内容 | 現状 |
|---|---|---|
| `C13` | `let a: int = 1` に `a()` | `infer_call` が `Function` 以外を `_ => {}` で素通り |
| `K3` | `let a: int = 1` に `for v in a:` | `for_element_type` が `Int` に `Unresolved` を返し**何も報告しない** |
| `O6` | `let a: str = "s"` に `-a` | `infer_unaryop` が `Any` / `Union` だけ診断し、他は `Unresolved` を返す |
| `E2` | `except NotAnError:`（例外クラスでない） | 妥当性検査（3.4 の `UnknownGuardType` と同系統）が無い |

⚠⚠ **4 件とも「型が判らない」ではなく「型が判っていて、それがエラー」**。
`Unresolved` を返して黙る＝根本原因①（`Unresolved` は万能受容体）がここに残っている。
⇒ **最も費用対効果が高い群**。`check_arith`（4.4）と同じ形で「不透明なら素通し・
判っていて不可なら報告」を書けばよい。

#### C. 組み込み関数の型情報が無い（2 件）

| 検体 | 内容 |
|---|---|
| `Z10` | `let s: str = len([1, 2])` — 戻り値型が無い |
| `Z5` | `range("s")` — 引数型が無い |

⚠ タスク 2.4 で**名前を占有しない形**（`TypeValOf` を呼ぶとその型になる）で変換関数だけ
解いたが、`len` / `range` は型値ではないのでその規則に乗らない。
`global` に足すと `let len = ...` が **already declared** になる（例題が実際に `len` を
変数名に使っている・実測 3 箇所）。
⇒ **呼び出し点だけで引く組み込みシグネチャ表**が要る。1 タスク分の設計。

#### D. 可変性・状態（2 件）— 型ではないが**静的に決まる**

| 検体 | 内容 | 現状 |
|---|---|---|
| `M5` | `let c = C(1)` に `c.n = 2` | `check_immutable_field_assign` は**フィールドが `let` か**を見る。**束縛が `let` か**は見ていない（`path_is_mutable` は既にある） |
| `Z7` | `freeze xs` の後の `xs = [2]` | `freeze` は実行時操作だが、同一スコープの `freeze` は静的に見える |

⚠ `M5` は `check_mutating_method_receiver`（`a.append()` を弾く）と**同じ規則の穴**。
メソッド経由は弾くのにフィールド代入は素通り、という非対称が残っている。

#### E. 「常に失敗する」動的変換・動的表明（2 件）

| 検体 | 内容 |
|---|---|
| `T1` | `c => int`（`C` に `__cast__[int]` が無い） |
| `T2` | `let a: int = 1` に `a mustbe str` |

⚠ `cast` / `mustbe` そのものは動的でよい。しかし**成功しうる組み合わせが 1 つも無い**なら
到達不能で、タスク 5.4（死ぬ `case` アーム）と同じ理屈で弾ける。
⚠ `T1` はタスク 4.3 で `__cast__` の在処を正確に引けるようになったので**材料が揃っている**。

#### F. メンバーの存在検査（2 件）

`M1` / `M2`。

⚠⚠ **§3.4 に書いた risk 記録（`Any` 等の動的メンバーで偽陽性が出る）は誤り。**
`Any` / `Union` / `Result` への属性アクセスは**既に `OperationOnAny` / `OperationOnUnion` で
静的エラー**なので、除外理由になっていなかった。
実際に検査を実装して測った内訳は **§9 の 7.5** にある（偽陽性 23 件・真陽性 5 件で、
本質的に静的解決できないのは**スタブの無い外部言語クラスだけ**）。

#### G. 合成の限界（1 件）

`L17`: `let xs: list[str] = [1, zs[0]]` で `zs[0]` が `Unresolved` だと**リテラル全体**の
要素型が崩れる。`join_elem_types` の「判らない側が混ざったら全体が判らない」の帰結。
⇒ **判っている要素（`1`）だけでも期待型と照合する**余地がある。

#### まとめ

| 区分 | 件数 | 塞げるか |
|---|---|---|
| A 仕様 | 2 | **閉じてはいけない** |
| B 判らない/エラーの取り違え | 4 | ✅ 費用対効果が高い |
| C 組み込みシグネチャ | 2 | ✅ 機構の設計が要る |
| D 可変性・状態 | 2 | ✅ 既存の道具（`path_is_mutable`）で足りる |
| E 常に失敗する変換・表明 | 2 | ✅ 5.4 と同じ理屈 |
| F メンバー存在 | 2 | ⚠ risk 承知の判断が要る |
| G 合成の限界 | 1 | ⚠ 設計判断 |

⇒ **仕様なのは 2 件だけ。残り 16 件のうち 10 件は既存の道具で塞げる。**

### この campaign で効いた working method

1. **先に測る。** 4.4 の演算子表・5.2b の添字規則・6.1 の `uint` 不一致は、どれも
   実行時を 1 組み合わせずつ叩いてから書いた。推測で書いた箇所（5.2c の
   「`insert` があるはず」）は実在しないメソッドだった。
2. **既存例題は仕様書である。** 4.4（`equality_numeric_promotion.ar`）と
   5.2a（`block_return_typecheck.ar`）で、**実装してから**例題に仕様が固定されて
   いることに気づいて設計をやり直した。⇒ 着手前に関係する例題を読む。
3. **ゲートは全部回す。** 5.5 の偽陽性（`Union[bool, unknown]`）は `scan_examples` では
   見つからず、`compare_wasm_frontend` だけが拾った（import 専用モジュールだったため）。
4. **コピーを数える。** 「同じ規則が何箇所に書いてあるか」を毎回数えた。
   3.3（適合判定 4 → 1）・5.5（join 3 → 1）・6.1（実行時判定 3 → 1）はすべてこの形。
5. **足場は使い終わったら撤去する。** `walk_obligation_pending`（3.1）は
   5.5 で全地点を実装し終えた時点で消した。

---

## §9 フェーズ 7 — 残り 16 件を塞ぐ（起票 2026-09-14）

### 前提: §8 の分類は 2 度直した

⚠⚠ この節を書くまでに**同じ箇所を 2 度誤った**。記録しておく:

1. 最初「実行時が受け持つのが正しい（10 件）」とまとめた
   → **検体の中身を読まずに種別名だけで分類していた**
2. 次に「`M1`/`M2` は `Any` 等の動的メンバーで偽陽性が出るので risk が高い」と書いた
   → **`Any` への属性アクセスは既に `OperationOnAny` で静的エラー**。除外理由になっていなかった
3. さらに「宣言なしで `__init__` がフィールドを生やす」を偽陽性の原因に挙げた
   → **仕様は `all fields must be declared in the class body`**（実行時エラー文言）。
     根拠にした例題 2 件は**実際に壊れていた**（`archived/` はゲート対象外なので誰も気づいていなかった）

⇒ **教訓: 「仕様だ」と書く前に、その例題が実際に動くかを確かめる。**
`scan_examples` が見るのは 9 カテゴリだけで、`archived/` と `practical_examples/` は**対象外**。

### 到達目標

| | 現在 | フェーズ 7 後 |
|---|---|---|
| 静的検査 | 84%（96/114） | **98%（112/114）** |

残す 2 件は仕様（`L11` 空リテラル ＝ D-11/U-6、`O7` `and` の join ＝ D-10）。

### タスク

| # | 内容 | 検体 | 依存 | 見積 |
|---|---|---|---|---|
| ~~**7.1**~~ | ~~「判らない」と「エラー」の取り違えを直す~~ → **✅ 完了 2026-09-15** | `C13` `K3` `O6` `E2` | — | 下記「7.1 の記録」。4 件**全て STATIC** |
| ~~**7.2**~~ | ~~`let` への書き込み経路の非対称を埋める~~ → **✅ 完了 2026-09-15** | `M5` `Z7` | — | 下記「7.2 の記録」。2 件**とも STATIC** |
| ~~**7.3**~~ | ~~「常に失敗する」変換・表明を弾く~~ → **✅ 完了 2026-09-15** | `T1` `T2` | 4.3 / 5.4 | 下記「7.3 の記録」。2 件**とも STATIC** |
| ~~**7.4**~~ | ~~組み込み関数のシグネチャ表~~ → **✅ 完了 2026-09-15** | `Z10` `Z5` | — | 下記「7.4 の記録」。2 件**とも STATIC**。⚠ **機構の新設は不要だった** |
| ~~**7.5**~~ | ~~メンバーの存在検査~~ → **✅ 完了 2026-09-17** | `M1` `M2` | 7.8 | 下記「7.5 の記録」。⇒ **`RUNTIME` が 0 件に** |
| ~~**7.6**~~ | ~~異型の等値比較を静的エラーにする~~ → **✅ 完了 2026-09-17** | `O4` `O5` `O8` | — | 下記「7.6 の記録」。決定 **D-15** |
| ~~**7.7**~~ | ~~リテラル要素の個別照合~~ → **✅ 完了 2026-09-17** | `L17` | — | 下記「7.7 の記録」。⇒ **フェーズ 7 完了** |
| ~~**7.8**~~ | ~~外部言語のクラスインスタンスを正しく型付けする~~ → **✅ 完了 2026-09-16** | （検体なし） | — | 下記「7.8 の記録」。⚠⚠ **重大な帰結あり** |

---

#### 7.1 「判らない」と「エラー」の取り違え（`C13` `K3` `O6` `E2`）

| 検体 | コード | 現状の理由 |
|---|---|---|
| `C13` | `let a: int = 1` に `a()` | `infer_call` が `Function` 以外を `_ => {}` で素通り |
| `K3` | `let a: int = 1` に `for v in a:` | `for_element_type` が `Unresolved` を返し**何も報告しない** |
| `O6` | `let a: str = "s"` に `-a` | `infer_unaryop` が `Any` / `Union` だけ診断 |
| `E2` | `except NotAnError:`（例外クラスでない） | 妥当性検査が無い（3.4 の `UnknownGuardType` と同系統） |

⚠⚠ 4 件とも**型は判っていて、それがエラー**。`Unresolved` を返して黙る＝**根本原因①**
（`Unresolved` は万能受容体）がここに残っている。
⇒ `check_arith`（4.4）と同じ形：**不透明なら素通し・判っていて不可なら報告**。

##### 7.1 の記録 【✅ 完了 2026-09-15】

###### 実測した実行時の規則（先に測ってから表を書いた）

**単項演算子**

| 演算子 | 許される型 | 外れたとき |
|---|---|---|
| `-` | `int` ・ `float` ・ `complex` | `bad operand type for unary '-'` |
| `~` | **`int` のみ** | 同上 |
| `not` | 何でも（`eval_truthy` を通る） | — |

⚠⚠ **`bool` は `-` も `~` も不可**（`-True` / `~True` は実行時 TypeError）。
整数として通る言語の癖で書くと落ちるので静的に弾く価値がある。

**反復**

| 反復できる | 反復できない |
|---|---|
| `list` / `fixed_list` / `list_like` / `set` / `tuple` / `str` / `range(..)` / ジェネレータ | `int` ・ `float` ・ `bool` ・ **`dict`** |

⚠⚠ **`dict` は反復できない**（`for k in d:` は `TypeError: object is not iterable`）。
**Python と違う**ので、取りこぼすと Python の癖で書いた `for k in d:` が実行時まで判らない。
⇒ `d.keys()` を使う。

**呼び出し**

| 呼び出せる | 呼び出せない |
|---|---|
| 関数・ジェネレータ関数・ネイティブ関数・クラス名・`__call__` を持つインスタンス | `int` `float` `str` `bool` `None` `list` `dict` `set` `tuple` |

⚠ クラスは `__neg__` / `__call__` / `__iter__` を定義できる（実測で確認）ので**一律で素通し**。
持たない場合は実行時 `AttributeError`。

###### `except` は `raise` と同じ述語を使った

例外クラスの判定は `class_implements_trait(.., "Error")`。組み込み例外は
`class_bases = ["Error"]` で登録されており、利用者の `class MyErr(Error)` も同じ経路で通る。
⚠ 未知の名前も弾く（`UnknownGuardType` と同じ「アームが永久に死ぬ」系統）。
⚠ trait / protocol 名は `is_known_class` に載らないので先に除外する。

###### 副産物: `~` の結果型が**無条件 `Int`** だった

`infer_unaryop` の `UnaryOp::BitNot => InferredType::Int` は被演算子を見ていなかった。
⇒ 「可否と結果型を同じ表で決める」（4.4 の `check_arith` と同じ形）に直した。

###### 結果

**検体**: `C13` `E2` `K3` `O6` が `RUNTIME` → **`STATIC`**。
静的検査の割合 84% → **88%**（100/114）。**偽陽性 0**（例題の移行なし）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 774 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（302 例題） |
| `compare_python_impl.ps1` | 89/89 identical・stale 0 |
| `compare_outputs.ps1 -A 9534ee0` | 232/233。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **303/303 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/known_but_wrong{,_error}.ar`

#### 7.2 `let` への書き込み経路の非対称（`M5` `Z7`）

実測した非対称:

| 書き方 | `let xs` / `let c` に対して |
|---|---|
| `xs.append(2)` | **静的エラー** ✅（`check_mutating_method_receiver`） |
| `xs[0] = 2` | **静的エラー** ✅ |
| `c.n = 2` | **実行時エラー** ⛔ ← **ここだけ** |

⚠ `path_is_mutable` は既にあり、他 2 経路で使われている。`check_attr_assign` から呼ぶだけ。
⚠ `check_immutable_field_assign` は「**フィールド**が `let` か」を見る別の検査。混同しないこと。
`Z7`（`freeze` 後の代入）も同じ「書き込み可否」の系統。

##### 7.2 の記録 【✅ 完了 2026-09-15】

###### `M5` — 判定は同じなのに 1 経路だけ実行時だった

| 書き方 | 以前 | 判定に使う情報 |
|---|---|---|
| `xs.append(2)` | 静的エラー | パスの根の可変性 |
| `xs[0] = 2` | 静的エラー | 同じ |
| `c.n = 2` | **実行時エラー** ⛔ | 同じ |

⇒ 添字だけに掛けていた根の可変性検査を**属性にも**掛けた。

###### ⚠⚠ 「根が値の束縛のときだけ」— 実測で 3 種類の除外が要った

| 根 | 弾いてはいけない理由 | 見つけたゲート |
|---|---|---|
| クラス名（`TypeValOf`） | `static mut` は**クラス側が**可変。束縛の可変性は無関係 | `scan_examples`（4 例題） |
| モジュール（`Namespace` / `PyNamespace`） | モジュールは `mutable: false` で束縛されている | `scan_examples`（`py_classvar.ar`） |
| **`Unresolved` / `Any`** | `editor` ビルドは import 先を読まないので束縛が `Unresolved` になる | **`compare_wasm_frontend`**（エディタだけの偽陽性） |

⚠ 3 つ目は `scan_examples` では出ない。**`compare_wasm_frontend` だけが拾った**
（5.5 と同じ形。ゲートを全部回す意味がここにある）。

###### `Z7` — `freeze` は**再束縛だけ**を禁じる（実測）

| `freeze xs` の後 | 実行時 |
|---|---|
| `xs = [2]` | **エラー** |
| `xs.append(2)` | 通る（`[1, 2]`） |
| `xs[0] = 2` | 通る（`[2]`） |

⚠⚠ **可変性フラグを落としてはいけない。** `mutable: false` に降格すると後ろ 2 つまで弾いて
**偽陽性**になる。⇒ 再束縛だけを見る独立した集合（`CheckState::frozen`）にした。
⚠ スコープ単位で積む。実行時は内側の `freeze` が外側にも効くが、静的検査は取りこぼす方へ倒す。
⚠ `examples/basics/variable.ar` が `# temp = 0  # would be StaticTypeError after freeze` と
仕様を明記していた。

###### ⚠⚠ 見つけた本物のバグ 2 件

| 場所 | 内容 |
|---|---|
| `src/frontend_tests/.../variables.rs` の `mut_field_assign_ok` | **テストが穴を仕様として固定していた。** `let c = Counter(); c.count = 5` を `ok(..)` と主張していたが、**実行時は同じコードを拒否する**（`cannot assign to immutable field 'count'`）。⇒ `err` に直して `let_binding_field_assign_err` へ改名し、`mut` 版の正常系を足した |
| `examples/classes/protocol_error.ar` | `fn __init__(self, n: str)` が **`mut self` になっていなかった**。実測すると**フィールドが初期化されない**（`AttributeError: 'Dog' object has no attribute 'name'`）。⇒ 7.2 の検査が `cannot assign to immutable variable 'self'` で捕まえた |

⚠ `self`（`mut` なし）への書き込みは `__init__` でも通らない。非 `__init__` では**黙って無視される**
（`fn bump(self): self.n = 1` の後も値は変わらない）。どちらも 7.2 が静的に捕まえる。

###### 結果

**検体**: `M5` `Z7` が `RUNTIME` → **`STATIC`**。静的検査の割合 88% → **89%**（102/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | **775 passed** / 0 failed（テスト 1 件を実行時に合わせて修正・1 件追加） |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（304 例題） |
| `compare_python_impl.ps1` | 90/90 identical・stale 0 |
| `compare_outputs.ps1 -A f7e7a4f` | 234/235。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **305/305 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/let_binding_writes{,_error}.ar`
**直した例題**: `classes/class_trait_error.ar`（`let t` → `mut t`）・`classes/protocol_error.ar`（`self` → `mut self`）

#### 7.3 「常に失敗する」変換・表明（`T1` `T2`）

| 検体 | 実行時メッセージ |
|---|---|
| `T1` | `'C' is not castable to 'int' (no __cast__[int] method defined)` |
| `T2` | `int` の値に `mustbe str` |

⚠ `cast` / `mustbe` そのものは**動的でよい**。弾くのは「**成功しうる組み合わせが 1 つも無い**」
場合だけで、これはタスク 5.4（死ぬ `case` アーム）と同じ理屈。
⚠ `T1` はタスク 4.3 で `__cast__` の在処を正確に引けるようになっており**材料が揃っている**。

##### 7.3 の記録 【✅ 完了 2026-09-15】

###### 実測した `=>` の規則（表の取りこぼしが偽陽性に直結する）

| 元 | 先 | 結果 |
|---|---|---|
| クラスのインスタンス | `__cast__[T]` を持つ `T` | ✅ |
| クラスのインスタンス | 持たない `T` | ⛔ `'C' is not castable to 'int'` |
| 何でも | **`new_type`** | ✅ |
| **`new_type`** | その基底型 | ✅（取り出し） |
| `list` ⇄ `fixed_list` | — | ✅ **双方向** |
| `1 => float` ・ `"5" => int` ・ `xs => list[int]` | — | ⛔ |

⚠⚠ **プリミティブ同士の `=>` は書けない**（`1 => float` は実行時エラー）。
変換は `float(1)` を使う（決定 D-5 / タスク 2.4）。

⚠ **最初の実装は表を 2 つ取りこぼしていた**（`new_type` からの取り出し・`fixed_list → list`）。
`scan_examples` が `other_typing.ar` / `polymorphism.ar` / `fixed_list.ar` /
`runtime_checks_in_function.ar` の 4 例題で落ちて教えた。4.4 と同じ教訓:
**可否を 1 本の表で決める設計では、表の取りこぼしがそのまま偽陽性になる。**

###### 実測した `mustbe` の規則

⚠⚠ **`mustbe` に数値昇格は効かない。** `1 mustbe float` は**必ず失敗する**。
実行時の型そのものを見るので、`==` の昇格ラティス（`uint → int → float`）とは規則が違う。
⇒ **タスク 5.4（`case` パターンは昇格する）と混同しないこと。** 同じ「到達不能を弾く」でも
判定規則が別。

⚠ 判定は**実行時の種別**（`value_matches_type_ann` が見る外側の種別）で行う。
`list[int] mustbe list[str]` は外側が同じなので素通し（要素型は既存の警告が扱う）。
⚠ クラス・trait・protocol・`Any` / `Union` は素通し（ダウンキャストが成立しうる）。

###### 両方とも「対象式を推論していなかった」

`Expr::Cast` は「挙動不変」のため object を推論しておらず、`infer_mustbe` は
`walk` で型を捨てていた。⇒ どちらも推論して元の型を使うようにした。

###### 副産物: `stale_doc_refs.ps1` の whitelist にゲート名が足りなかった

`compare_wasm_frontend` をコメントに書いたら「存在しない識別子」と判定された。
`force_gate` / `compare_python_impl` 等は載っていたのに、後から足したゲートが漏れていた。
⇒ `compare_wasm_frontend` / `compare_outputs` / `compare_bytecode` /
`compare_import_paths` / `type_obligations` / `hash_eq_identity` / `syntax_cov` /
`generate-codebase-map` を追加した。

###### 結果

**検体**: `T1` `T2` が `RUNTIME` → **`STATIC`**。静的検査の割合 89% → **91%**（104/114）。
⚠ 既存例題 `typing/mustbe_error.ar` が実行時 → 静的へ昇格（コメントを更新）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 775 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（306 例題） |
| `compare_python_impl.ps1` | 91/91 identical・stale 0 |
| `compare_outputs.ps1 -A a3ba728` | 235/237。差分は新規例題 1 件＋昇格した既存例題 1 件 |
| `stale_doc_refs.ps1` | OK（whitelist を補修） |
| `compare_wasm_frontend.ps1` | **307/307 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/cast_mustbe_possible{,_error}.ar`

#### 7.4 組み込み関数のシグネチャ表（`Z10` `Z5`）

| 検体 | 内容 |
|---|---|
| `Z10` | `let s: str = len([1, 2])` — 戻り値型が無い |
| `Z5` | `range("s")` — 引数型が無い |

⚠⚠ **`global` に足してはいけない。** タスク 2.4 で判明したとおり、グローバル名を占有すると
`let len = ...` が **already declared** になる（例題が実際に `len` を変数名に使っている・実測 3 箇所）。
2.4 は「**型値を呼ぶとその型になる**」という名前を占有しない規則で変換関数だけ解いたが、
`len` / `range` は型値ではないのでその規則に乗らない。
⇒ **呼び出し点だけで引く表**（名前 → 引数型・戻り値型）が要る。シャドウされていたら引かないこと。

##### 7.4 の記録 【✅ 完了 2026-09-15・⚠ **起票時の前提が誤っていた**】

###### ⚠⚠ 「名前を占有できないから新しい機構が要る」は**エラーだった**

起票時（および タスク 2.4）は次のように書いていた:

> `global` に足すと `let len = ...` が **already declared** になる
> （例題が実際に `len` を変数名に使っている・**実測 3 箇所**）。
> ⇒ **呼び出し点だけで引く表**が要る。1 タスク分の設計。

測り直すと**どちらもエラー**だった:

| 主張 | 実測 |
|---|---|
| `let len = ...` は通る書き方 | **既に実行時 `NameError: variable 'len' is already declared`** |
| 例題が `len` を変数名に使っている（3 箇所） | 実体は `print("len:", len(nums))` の**文字列 `"len:"`**。変数名は **0 件** |

⇒ **テキスト grep の結果を読み違えていた。** `len` を既存の `builtin_fns` に足すだけでよく、
新しい機構は要らなかった。⇒ 見積もり「中（機構の設計）」→ 実際は小。

⚠ 判断基準そのもの（**占有してよいのは「実行時も既に占有している」名前だけ**）は正しい。
当てはめる事実の方を間違えていた。

###### 実測した表

| 関数 | 引数 | 戻り値 |
|---|---|---|
| `range` | `int` を 1〜3 個 | `list[int]` |
| `len` | 1 個（`list` / `str` / `dict` / `set` / `tuple` / `fixed_list` / `__len__` を持つクラス） | `int` |

⚠ `range` は `params: None`（引数検査なし）で登録されていた。`has_default` を使って
1〜3 個の `int` を表せるので `Some(..)` にした。

⚠ **「大きさを持つ型」は `InferredType` に無い。** `len` の仮引数は `Any` にして個数だけ
検査し、**明らかに持たない型**（`int` / `float` / `bool` / `None` …）を専用の診断
`NotSized` で弾く。`expects 'str'` のような**嘘の期待型**を出さないため。
⚠ クラスは `__len__` を定義できるので素通し。

###### 結果

**検体**: `Z10` が `NONE` → **`STATIC`**、`Z5` が `RUNTIME` → **`STATIC`**。
静的検査の割合 91% → **93%**（106/114）。**偽陽性 0**。

⚠ `compare_python_impl` が新規 error 例題を **stale**（py と一致）と報告したので
`$knownDiff` から外した。impl_python も同じエラーを出す。

⚠ `compare_outputs` が 1 度だけ `dict_key_types.ar` を差分と報告したが**再現しなかった**
（同一バイナリで 5 回実行してバイト一致・再実行でも差分なし）。一過性と判断した。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 775 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（308 例題） |
| `compare_python_impl.ps1` | 93/93 identical・stale 0 |
| `compare_outputs.ps1 -A e857e1b` | 238/239。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **309/309 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/builtin_signatures{,_error}.ar`

#### 7.5 メンバーの存在検査（`M1` `M2`）

##### 前提: Arrow のメンバーは**クラス本体の宣言だけで確定する**

実測（実行時エラー文言）:

```
AttributeError: 'Box' has no field 'newattr'; all fields must be declared in the class body
```

`__init__` の中でも、他のメソッドでも、外からでも、**宣言の無いフィールドは作れない**。
⇒ **Arrow のクラスに関して、存在検査は完全に静的に決まる。**

##### 実測した偽陽性 23 件の内訳（例題 270 件・真陽性 5 件は壊れた `archived/` 例題）

| 原因 | 件数 | 直し方 |
|---|---|---|
| **A. 外部言語クラス**（スタブの無い `import[py]`） | 5 | 下記 |
| C. `new_type` の合成フィールド `value` が静的側に未登録 | 6 | 基底型で登録（`.value` の型検査も効くようになる） |
| D. protocol レシーバを普通のクラスとして引いている | 6 | `registry.protocol()` を引く |
| E. `slice` のメンバー（`begin`/`end`/`step`）表が無い | 1 | 表に足す |
| F. `Error` にフィールド未登録（サブクラスが継承できない） | 1 | 組み込み例外と同じ 5 フィールドを `Error` にも |
| G. enum の変種・`.value` | 2 | `enum_item_*` の索引 |
| H. テンプレート型変数が `NamedInstance` に化ける | 1 | 不透明扱い |
| J. 意図的な実行時 `AttributeError` 実演 | 1 | 例題移行（4.4 の `try_except.ar` と同型） |

⚠ C〜H は**機構の限界ではなくレジストリの取りこぼし**。宣言の在処を引き忘れているだけ。

##### ⚠⚠ A（外部言語）— **タスク 7.8 で先に潰す**

偽陽性 5 件（`SharedState.*`）の原因は**外部言語のクラスを Arrow のクラスとして
表していること**で、これは存在検査とは独立の別のバグ。⇒ **7.8 を先に済ませれば
この 5 件は消える**ので、7.5 は C〜H と J だけを相手にすればよい。

##### ⚠ スタブ機構の現状（2026-09-15 に実測して訂正）

| 言語 | スタブ | 型検査への反映 |
|---|---|---|
| C# / JS（`.ars`） | あり | **通常の Arrow AST としてパース**される（`imports/cs_js_modules.rs`）⇒ 特別扱い不要 |
| Python（`.pyi`） | **あり**（`load_python_interface_module` が `.pyi` を優先探索） | ⚠ **関数のシグネチャとクラス名だけ**。`.pyi` に `n: int` / `VALUE: int` と書いても**拾われない**（実測） |

⚠⚠ **以前ここに「スタブがあれば特別扱い不要」と書いたが、Python については不正確だった。**
`.pyi` は読んではいるが、**クラスのメンバーとモジュール変数の型は反映していない**。
Python のスタブを深く読む作業は 7.8 とは別の仕事。

⇒ **導入する冗長性はこれ 1 つ:**

```
registry.member_set_is_closed(class_name) -> bool
```

| クラスの出所 | 閉じているか | 理由 |
|---|---|---|
| Arrow のクラス宣言（`.ar` / `.ars` スタブ由来を含む） | **閉じている** | 「全フィールドは宣言必須」が仕様 |
| スタブの無い外部言語のクラス | **開いている** | メンバーが向こう側で決まる |

⚠⚠ **これを「外部由来なら検査を飛ばす」という真偽値に潰さないこと。**
潰すと、スタブが入ったときに**「スタブに載っているメンバーだけを許す（閉じる）」**が
表現できなくなる。言語によって
「スタブ＝完全な宣言（閉じる）」「スタブ＝部分的な宣言（開いたまま）」が分かれるため、
**閉じているかどうかはクラス単位の属性**として持つ必要がある。
（Python は属性を動的に足せるので、スタブが来ても**開いたまま**にする判断がありうる。）

⚠ 併せて「Python のクラスを `NamedInstance` と推論する」のをやめること。
これは存在検査とは独立の**別のバグ**で、`Any` / `Unresolved` 相当として扱うか、
出所を保持した表現にする。

##### 7.5 の記録 【✅ 完了 2026-09-17・⇒ **`RUNTIME` 0 件**】

###### 偽陽性 24 件 → **0 件**（真陽性 5 件は残る）

タスク 7.8 の後に測り直して 28 → 24 件（外部言語クラスの 5 件が消えた）。
そこから**レジストリの穴を 5 つ埋めて 0 件**にした:

| 原因 | 件数 | 直し方 |
|---|---|---|
| `new_type` の `value` が未登録 | 6 | 基底型で登録。実行時の `make_primitive_wrapper_class` は**宣言済みフィールド**として合成しているのに、静的側は `class_method_sigs` しか引き継いでいなかった |
| protocol を普通のクラスとして引いていた | 6 | `registry.protocol()` の要求メンバーを見る |
| enum 型自身に `value` が無い | 1 | `let m: Color = Color.Green`（2.3 のアップキャスト）の後 `m.value` を引けるように、変種側だけでなく**enum 型の表にも**登録 |
| `Error` にフィールド未登録 | 2 | 組み込み例外と同じ 5 つを `Error` 自身にも。利用者の `class MyErr(Error)` が継承できるようになる |
| 全インスタンス共通の `copy` | 1 | 実装側（`method_call.rs`）がクラスの表を引く**前に**特別扱いしているものを表に追加 |
| 情報を 1 つも持たないクラス | 7 | 下記の「開いている」規則で素通し |
| 意図的な実行時 `AttributeError` の実演 | 1 | 例題を移行（4.4 の `try_except.ar` と同型） |

###### ⚠⚠ 「情報が無い」と「メンバーが無い」を取り違えない

レジストリにフィールド表もメソッド表も基底も無いクラスは、
**「メンバーが無い」のではなく「こちらが知らない」**。素通しする。該当したもの:

| 例 | 理由 |
|---|---|
| `slice` | 組み込みクラス。`begin`/`end`/`step` は `eval/attrs.rs` の特別扱い |
| 関数の中で宣言した `enum` | 収集パスが拾っていない |
| テンプレート型変数 `T` | `NamedInstance("T")` に化けているだけ |

⇒ これが**タスク 7.8 で設計した `member_set_is_closed` の実体**。
⚠⚠ **真偽値に潰さずクラス単位の性質として持つこと。** スタブが入ったとき、言語によって
「スタブ＝完全な宣言（閉じる）」「部分的な宣言（開いたまま）」が分かれる。

###### ⚠ `M2` は別経路だった

`M1`（フィールドの読み）を `infer_attr` で閉じても `M2`（メソッドの呼び出し）は動かなかった。
メソッド呼び出しは**オブジェクトを二度推論しないため `infer_attr` を通らず**、
`infer_call_inner` が `self.infer(object)` を直接呼んでいる。⇒ **両方に書く**必要があった。

###### ⚠ 全インスタンス共通メソッドは**実測で確かめた**

`copy` だけが該当。`keys` / `values` / `clear` / `items` / `get` / `add` / `append` / `pop` は
どれも `AttributeError: 'C' has no method ...`（推測で足していたら偽陽性を撒いていた）。
⚠ 実装側に共通メソッドを足したら `UNIVERSAL_INSTANCE_METHODS` にも足すこと。

###### 結果

**検体**: `M1` `M2` が `RUNTIME` → **`STATIC`**。静的検査の割合 93% → **95%**（108/114）。
⇒ **`RUNTIME` が 0 件になった**（残る 6 件はすべて `NONE`）。

⚠ 副産物: `new_type` の `.value` と enum の `.value` に**型が付いた**ので、
`let s: str = Celsius(1.0).value` のようなエラーも捕まるようになった。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 775 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（310 例題） |
| `compare_python_impl.ps1` | 93/93 identical・stale 0（py は protocol のフィールド要求を method と誤判定するので `$knownDiff` に登録） |
| `compare_outputs.ps1 -A 3b03672` | 240/241。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **311/311 agreed・INVENTED 0** |

**追加した例題**: `examples/classes/member_existence{,_error}.ar`
**移行した例題**: `classes/attr_access_paths.ar`（`o.nope` を不透明な経路経由に）

#### 7.6 異型の等値比較を静的エラーにする（`O4` `O5` `O8`）— **仕様変更**

##### 実測した効果と移行コスト

| 変種 | 内容 | STATIC | 移行 |
|---|---|---|---|
| A. exact | 完全同型のみ（`1 == 1.0` も弾く） | 86%（98/114） | 2 ファイル / **16 箇所** |
| B. numeric | 数値族（int/float/complex）は相互に許す | 86%（98/114） | 2 ファイル / **10 箇所** |
| **C. overload** | B ＋ クラスは `__eq__` の宣言で判定 | **87%（99/114）** | 2 ファイル / **10 箇所** |

⇒ **C を推奨**（`O5` が動くのは C だけ。コストは B と同じ）。
全比較地点は **237 箇所 / 64 ファイル**で、移行は **4.2%**。しかも 2 ファイルに集中:

- `examples/basics/equality_numeric_promotion.ar` … 8 箇所（**現在の仕様を実演している例題そのもの**）
- `examples/typing/arith_operand_check.ar` … 2 箇所

⚠⚠ **タスク 4.4 の撤回判断を覆す。** 4.4 で「既存例題が仕様として固定している」ため撤回したが、
実測するとその仕様の実体は**1 ファイル**だった。コスト見積もりが過大だった。

##### 新たに捕まるエラー（実測で出た組み合わせ）

| 組み合わせ | 常に `False` になる理由 |
|---|---|
| `int` vs `bool` | `bool` は昇格ラティスの対象外 ⇒ `if x == True` の書き間違い |
| **`list[int]` vs `list[float]`** | 容器は「値の同一性」層（型厳密）⇒ **Python では `True`** になるので誤解しやすい |
| `int` vs `None` | `None` になり得ない型との比較 ＝ 到達しない分岐 |

##### 決定（2026-09-16）

| 論点 | 決定 |
|---|---|
| `x == None`（非 Optional 型） | **弾く**。「`None` になりうる型」だけが `== None` を書ける |
| 変種 | **C（overload）** — 数値族は相互に許し、クラスは `__eq__` の宣言で判定 |

⚠ Python 翻訳時は異型比較を許す前提（利用者の設計）。⇒ `compare_python_impl` の
`$knownDiff` に移行例題を登録することになる。

##### 「`None` になりうる型」の書き方（2026-09-17 に確認）

⚠ 一度「`Optional[T]` が静的に解決されないので 9.7 が前提」と書いたが**誤診だった**。
Arrow の綴りは **`Option[T]`**（キーワード）で、`from_ann` が `Union[T, None]` へ
正しく解決する（実測: `Option[int] = None` ✅ / `= 5` ✅ / `= "s"` ⛔）。

| 書き方 | `x == None` |
|---|---|
| `Option[int]` ・ `Union[int, None]` | ✅ 通る（`Union` は素通し） |
| `Any` ・ `Unresolved` | ✅ 通る |
| `int` ・ `str` ・ `list[int]` | ⛔ **静的エラー** |

⇒ **前提は無い。7.6 はそのまま実装できる。**

##### 7.6 の記録 【✅ 完了 2026-09-17・決定 D-15】

###### タスク 4.4 の撤回を覆した

4.4 では「異型の等値比較は `False` を返す**仕様**」として厳密化を撤回した。7.6 で測り直すと:

| | 4.4 の想定 | 7.6 の実測 |
|---|---|---|
| 仕様を主張している場所 | 「既存例題が固定している」 | **例題 1 ファイルだけ** |
| 移行コスト | （測っていない） | 全比較地点 **237** のうち **10 箇所（4.2%）**・**2 ファイル**に集中 |

⇒ **コスト見積もりが過大だった。** ⚠ 実行時の意味論は**一切変えていない**
（`1 == True` は今も `False`）。

###### ⚠⚠ 実装して分かったこと 2 つ

**① `Any` と `Union` はこの検査に届かない。**
`check_binop` の冒頭が「`Any` / `Union` を被演算子にする二項演算」を
`OperationOnAny` / `OperationOnUnion` で**先に弾いている**（7.6 より前からの規則）。
⇒ 素通しの表に `Any` / `Union` を書いても効かない。実際に届くのは `Unresolved` など。
⚠ 表には多重防御として残してある（前段が変わったときに穴にならないため）。

**② `Option[T] == None` は 7.6 より前から静的エラーだった。**
①の `OperationOnUnion` が `==` も対象にしているため。
⇒ **Arrow に `== None` という作法はもともと無い**。正しい書き方は **`is None`**
（型ガードなので絞り込みも効く: `if x is not None: print(x + 1)`）。

⇒ 利用者の決定「`Option` 以外の `None` を弾く」の効果は
**「`int == None` のような非 Option との比較を弾く」**ことで、`Option` 側の書き方は変わらない。

###### 規則（変種 C）

上から順に見て、どれにも当たらなければエラー:

1. **不透明**なら素通し（`Unresolved` / `Intersection` / `Protocol` …）
2. **同型**なら通す
3. **数値族**（`int` / `float` / `complex`）は相互に許す
4. どちらかのクラスが **`__eq__` の宣言で相手を受ける**なら通す（継承チェーン込み）

⚠ 3 は必須。実行時が `uint → int → float` の昇格ラティスで比べるので、厳密にすると
`if n == 0`（`n: float`）が落ちる（変種 A で実測したとき +6 箇所だった）。
⚠⚠ **`bool` はラティスの対象外**なので `x == True`（`x: int`）は弾かれる。
⚠ `in` は右辺の**要素型**と比べる（`dict` はキー型）。

###### 移行した例題（実測どおり 2 ファイル）

| 例題 | 箇所 | 移行の形 |
|---|---|---|
| `basics/equality_numeric_promotion.ar` | 8 | **この仕様を実演している例題**。`hide(..)` で型を隠して**実行時の答えを固定し続ける**（出力は 1 文字も変えていない） |
| `typing/arith_operand_check.ar` | 2 | 同じ形 |

⚠ ユニットテスト 2 件（`eq_different_types_ok` / `neq_different_types_ok`）も
`err` へ反転して改名した。**仕様変更なので当然の更新**だが、
「テストが仕様を主張している」形は 7.2 と同じなので記録しておく。

###### 結果

**検体**: `O4` `O5` `O8` が `NONE` → **`STATIC`**。静的検査の割合 95% → **97%**（111/114）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | **778 passed** / 0 failed（2 件を反転・3 件追加） |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（312 例題） |
| `compare_python_impl.ps1` | 93/93 identical・stale 0 |
| `compare_outputs.ps1 -A c639b56` | 242/243。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **313/313 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/cross_type_equality{,_error}.ar`

#### 7.7 リテラル要素の個別照合（`L17`）— ⚠ **優先度最低**

`let xs: list[str] = [1, zs[0]]` で `zs[0]` が `Unresolved` だと
`join_elem_types` が全体を `Unresolved` にし、**判っている要素 `1` の照合まで消える**。

##### ⚠ 実測: 例題 270 件で **0 件**

「既知と `Unresolved` が混ざったリテラル」は**実コードに 1 つも無かった**。
`Unresolved` を生む式を個別に確かめた結果、想定パターンは次の 4 つ:

| パターン | 例 |
|---|---|
| 素の `list` / `dict` / `set` 注釈への添字 | `mut zs: list = [1]` → `zs[0]`（**検体 L17 がこれ**） |
| 素の容器型フィールドへの添字 | `mut v: list` フィールド → `c.v[0]` |
| 可変長 / オーバーロード関数を**値として**参照 | `fn_value_type` が `None` を返す |

⚠⚠ **当初ここに「戻り値注釈の無い関数の呼び出し」を挙げたがエラーだった**（2026-09-15 に訂正）。
`fn f(): return 1` は **`function 'f' is missing a return type annotation` という静的エラー**で、
合法な `Unresolved` の源ではない（引数注釈も必須）。実測で 3 パターンとも合法なのを確かめ直した。

⇒ どれも「**要素型を書いていない容器**」か「関数値として一意に型が決まらない関数」で、
前者は**タスク 8.1 で書けなくなる**。タスクとしては残すが、7.1〜7.6 の後でよい。
⚠ 直すなら「判っている要素だけを期待型と照合する」（`join` の結果は変えない）。

#### 7.8 外部言語のクラスインスタンスを正しく型付けする（⚠ **7.5 の前に**）

##### 現状: 経路ごとに型の付け方がバラバラ（実測）

`import[py-int] pmod` に対して:

| 式 | 現在の型 | 下流の扱い |
|---|---|---|
| `pmod.VALUE`（モジュール変数） | **`Any`** | `let x: int = pmod.VALUE` は**静的エラー** ✅ |
| `pmod.make(1)`（戻り値注釈なしの関数） | **`Any`** | `.get()` は `cannot apply 'attribute access' to 'Any' — explicit downcast required` ✅ |
| `pmod.Holder(1)`（**クラスのインスタンス化**） | **偽の `NamedInstance("Holder")`** | `let s: str = h.n` が**黙って通る** ⛔ |

⇒ 「**解決できないなら `Any`**」という規則は**既に 2 経路で動いており**、
クラス経路だけがそこから漏れて**嘘の型**を作っている。

##### 嘘の出所

`parser/imports/mod.rs::extract_py_type_stubs` が Python の `class C:` を

```rust
Stmt::Let(C, Some("function->C"), Expr::None)   // ← C を返す関数として合成
```

としている。`C` は Arrow のクラスとして**レジストリに登録されない**ので、
「名前はあるがメンバーが空のクラス」になる。

⇒ **解決できないクラスは `function->Any` にする**（＝他の 2 経路と同じ規則にそろえる）。

##### 実測した移行コスト（`function->C` → `function->Any` に変えて計測）

| 対象 | 結果 |
|---|---|
| `scan_examples`（ゲート対象 9 カテゴリ） | **FAIL 0** |
| `py` を import する例題 **75 件** | 増分が出たのは **1 ファイルだけ** |
| `practical_examples/DxLib/matrix_progress.ar` | **7 箇所**（`state.step` 等・**ゲート対象外**） |
| `apps/spider_render.ar` | 20 → 20（**増分 0**。既存の `Any` 経路のエラーで無関係） |

⇒ **ゲート対象の例題は 1 つも壊れない。**

##### 同時に塞がる穴

```arrow
let h = pmod.Holder(1)
let s: str = h.n        # 旧: 黙って通る（Python の int が str 変数に入る）
                        # 新: cannot apply `attribute access` to 'Any' — explicit downcast required
```

⚠ `Any` は Arrow では「何でも通る」ではなく「**明示ダウンキャストを要求する**」。
だから `Any` にすることが**型検査を走らせる**ことになる（利用者の指摘どおり）。

##### ⚠⚠ `Unresolved` にしてはいけない — 既に踏んでいる

`type_check/stmt/check.rs` の `Stmt::Import` に**先人の実測記録**がある:

> `editor`（VS Code 拡張の wasm ビルド）は import 先を読み込まないので body が空になる。
> ここで `PyNamespace([])` を束縛すると未知メンバが `Any` になり、`d.Box.bump()` のような
> 連鎖アクセスが OperationOnAny エラー＝**エディタだけが出す偽陽性**になる
> （`examples/interop/py_decorators.ar` で実際に発生した）。

⇒ **2 つの「判らない」を混同しないこと:**

| 状況 | 表現 | 理由 |
|---|---|---|
| **解決を試みていない**（editor ビルド・モジュール未読込） | `Unresolved` | 「型は分からないがエラーでもない」 |
| **解決を試みたが外部言語なので判らない** | **`Any`** | 「使うなら明示ダウンキャストしろ」 |

⚠ 7.8 が触るのは後者だけ。前者（`editor_stub_body` の分岐）には**手を入れない**。
`compare_wasm_frontend` が両者のずれを検出する唯一の網なので必ず回すこと。

##### 対象範囲

⚠ `import[py]` / `import[py-int]` のクラスが対象。`.ars` を持つ C# / JS は
**通常の Arrow 宣言として読まれている**ので触らない（触ると本物の型が消える）。

##### 受け入れ条件

- `let s: str = h.n`（Python クラスのフィールド）が静的エラーになる
- `scan_examples` / `force_gate` / `compare_python_impl` / `compare_wasm_frontend` が緑
- `matrix_progress.ar` は明示ダウンキャストへ移行（7 箇所・ゲート対象外だが直す）
- 7.5 の偽陽性 A（5 件）が消えることを `measure_member` 相当で確認


##### 7.8 の記録 【✅ 完了 2026-09-16】

###### 直した場所

`parser/imports/mod.rs::extract_py_type_stubs` が Python の `class C:` を
`Stmt::Let(C, "function->C")` と合成していたのを **`function->Any`** にした。

⚠ `.ars` を持つ C# / JS のクラスは**通常の Arrow 宣言**として別経路で登録されるので
ここを通らない。触ったのは「メンバーが判らない Python のクラス」だけ。

###### 塞がった穴

```arrow
let h = pmod.Holder(1)
let s: str = h.n        # 旧: 黙って通る（Python の int が str 変数に入る）
                        # 新: cannot apply `attribute access` to 'Any' — explicit downcast required
```

###### ⚠⚠ **重大な帰結: スタブの無い Python オブジェクトは「メンバーアクセスが書けない」**

実測:

| 書き方 | 7.8 後 |
|---|---|
| `print(h)` | ✅ 通る |
| `f(h)` のように渡す | ✅ 通る |
| **`h.get()` / `h.n`** | ⛔ **静的エラー** |
| `h mustbe <型>` で絞る | ⛔ **絞る先の Arrow 型が存在しない** |

⇒ `Any` は「明示ダウンキャストを要求する」型だが、**Python のクラスに対応する Arrow の型が
無いのでダウンキャストしようがない**。

⚠⚠ **これによりタスク 9.4（`.pyi` を深く読む）は「改善」ではなく「py 相互運用の前提」に
格上げされる。** `.pyi` にクラスメンバーを書けば本物の Arrow 宣言として登録される、という
状態を作らないと、Python オブジェクトのメンバーは使えない。

⚠ 影響範囲は実測で **1 ファイル**（`practical_examples/DxLib/matrix_progress.ar` の 7 箇所）。
py を import する例題 75 件のうち他はモジュール関数の呼び出しと `print` だけで、
メンバーアクセスをしていない。**ゲート対象の例題は 1 つも壊れない**（`scan_examples` FAIL 0）。

⚠ `matrix_progress.ar` は**移行できない**（降格先の型が無い）。もともと DxLib 由来の
静的エラーを **9 件**抱えており（7.8 の前から）、`scan_examples` の対象外。⇒ タスク 9.3 で
まとめて扱う。

###### 結果

**検体は動かない**（7.8 は新しい検査ではなく、嘘の型を正す作業）。
⚠ ただし**タスク 7.5 の偽陽性 23 件のうち A（外部言語クラス）5 件がこれで消える**。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 775 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（308 例題） |
| `compare_python_impl.ps1` | 93/93 identical・stale 0 |
| `compare_outputs.ps1 -A 408806c` | **239/239 完全一致** |
| `compare_import_paths.ps1 -A 408806c` | **13/13 完全一致** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **309/309 agreed・INVENTED 0** |

##### 7.7 の記録 【✅ 完了 2026-09-17・⇒ **フェーズ 7 完了**】

###### ⚠⚠ join の規則は**変えなかった**

素直な直し方は「`join_elem_types` が `Unresolved` を無視して既知だけ合成する」だが、
それは**下流で偽陽性**を生む:

```arrow
let xs = [1, zs[0]]
let s: str = xs[1]    # zs[0] が str かもしれないので弾いてはいけない
```

⇒ タスク 5.5 で 3 箇所に揃えた「判らない側が混ざったら全体が判らない」を崩さない。
**推論する型は変えず**、期待型が判っている束縛地点でだけ要素を個別に見る。

###### ⚠ 見るのは「リテラルの要素」だけ — 二重報告を避けるため

要素式を再推論すると**診断が二重に出る**（束縛の推論で既に通っている）。
⇒ 型が式だけで決まり**診断を出しようがない**リテラル（`1` / `"s"` / `True` / `None` /
浮動小数 / 虚数）に限って照合する。`zs[0]` のような式には触らない。

⚠ `join` が汚染されていないときは通常の `types_compatible` が既に見ているので、
この検査は**汚染されたときだけ**働く（二重報告しない）。

###### 未使用の引数が既にあった

`resolve_declared_type` は `_stmt: &Stmt` を受け取って**捨てて**いた。
リテラルの要素式を取るのに必要だったので、そのまま使えた（新しい引数は足していない）。

###### 結果

**検体**: `L17` が `NONE` → **`STATIC`**。静的検査の割合 97% → **98%**（112/114）。
⚠ 実測どおり**既存例題への影響は 0 件**（「既知と判定不能が混ざったリテラル」は
例題 270 件に 1 つも無かった）。

**ゲート結果**

| ゲート | 結果 |
|---|---|
| `cargo test --release` | 778 passed / 0 failed |
| `scan_examples.ps1` | 既知の `bench_ab_native.ar` TIMEOUT のみ |
| `force_gate.ps1` | 0 fall back（314 例題） |
| `compare_python_impl.ps1` | 94/94 identical・stale 0 |
| `compare_outputs.ps1 -A 57f81c0` | 244/245。差分は**新規例題 1 件のみ** |
| `stale_doc_refs.ps1` | OK |
| `compare_wasm_frontend.ps1` | **315/315 agreed・INVENTED 0** |

**追加した例題**: `examples/typing/literal_element_check{,_error}.ar`

---

### フェーズ 7 の結果

| | 着手前 | 完了時 |
|---|---|---|
| 静的に検査されている型義務 | 84%（96/114） | **98%（112/114）** |
| `NONE` | 7 | **2** |
| `RUNTIME` | 11 | **0** |

**残る 2 件はどちらも仕様**（閉じてはいけない）:

| 検体 | 内容 | 根拠 |
|---|---|---|
| `L11` | 注釈なしの空リテラル `let xs = []` | D-11 / U-6。`list[Any]` として legal |
| `O7` | `and` の被演算子型が違う | D-10。join を返すので正当な式。エラーは条件位置で D-12 が弾く |

⚠ ⇒ **型義務の網としては上限に到達した。** 以降は
フェーズ 8（要素型を捨てる経路）・フェーズ 9（campaign 中に見つけた本体側のバグ）が残る。

### 順序

`7.1` → `7.2` → `7.3` → `7.4` → **`7.8`** → `7.5` → `7.6` → `7.7`

⚠ **`7.8` は `7.5` の前**。7.5 の偽陽性 23 件のうち 5 件（外部言語クラス）は 7.8 が潰すので、
先にやらないと 7.5 で同じものを 2 回相手にすることになる。

⚠ `7.6` は仕様変更なので、実装前に「`x == None` を弾くか」「変種 C でよいか」の確認を取ること。

---

## §10 フェーズ 8 — 要素型を捨てる経路を塞ぐ（起票 2026-09-15）

### 狙い

**根本原因②「要素型を捨てると何とでも適合する」の最後の残り。**
フェーズ 1〜5 でリテラル（2.7）・空リテラル（4.1）・可変長引数（5.2c）は閉じたが、
**注釈から要素型が落ちる経路**が残っている:

| 経路 | 例 | 現状 |
|---|---|---|
| 素の容器型注釈 | `mut zs: list` | **合法** ⇒ `zs[0]` は `Unresolved`、`zs.append(v)` は無検査 |
| 解決できない要素型 | `let xs: list[foo]` | **黙って素の `list` へ落ちる** ⇒ 書いた注釈が捨てられる |
| `tuple` 注釈 | `let t: tuple` | **`from_ann` の表に無い** ⇒ 注釈が `Unresolved` になり無視される |

### タスク

| # | 内容 | 移行コスト | 状態 |
|---|---|---|---|
| **8.0** | **`generator` 注釈が静的側の表に無い** | **0**（実測） | ✅ **完了 2026-09-17**（下記） |
| **8.1** | 素の `list` / `dict` / `set` / `fixed_list` / `list_like` / `tuple` 注釈を禁止 | **55 箇所 / 28 ファイル** | ✅ **完了 2026-09-18**（利用者の決定: **案 A**・下記） |
| **8.2** | 解決できない要素型が黙って捨てられる | **0**（実測） | ✅ **完了 2026-09-17**（下記） |
| **8.3** | `tuple` 注釈を解決できるようにする | **0**（実測） | ✅ **完了 2026-09-17**（8.2 と同時・下記） |
| **8.4** | 内部で素の容器型が生まれる経路の棚卸し | **0**（実測） | ✅ **完了 2026-09-17**（下記） |
| **8.5** | **未知の型名の妥当性検査が無い**（8.2 で判明） | **1 箇所**（実測） | ✅ **完了 2026-09-18**（下記） |

⚠⚠ **「8.2 / 8.3 は 8.1 に吸収」という起票時の判断は誤りだった。** 実測し直すと、
8.2 の真因は「素の容器型を許すか」ではなく **`from_ann` の大文字/小文字の非対称**で、
8.1 の決定とは**独立に直せた**。8.3 も表に 1 行足して変種を 1 つ作るだけで、
`tuple[...]` 必須（＝ 8.1 の方針）を先取りする必要は無かった。
⇒ **8.1 は「素の容器型注釈を禁止するか」だけの判断として残っている。**

#### 8.0 `generator` 注釈が静的側の表に無かった 【✅ 完了 2026-09-17】

実行時には型名として実在する（`runtime_type_name` の `Value::Generator(_) => "generator"`）のに、
`InferredType::from_ann` に枝が無く **`Unresolved`（＝万能受容体）に化けていた**。

⚠ **例題が実際に注釈として使っている**（`fn counter_from(let n: int) -> generator:` など
**9 箇所**・`basics/generator_closure.ar` ほか）。⇒ 注釈が黙って捨てられていた。

⇒ `NamedInstance("generator")` として解決するようにした。専用の変種は作らない
（メンバー情報を持たないので存在検査は素通しになる＝タスク 7.5 の `member_set_is_closed`）。

**ゲート**: `compare_outputs -A ee000f6` が **245/245 完全一致**、
`compare_wasm_frontend` 315/315、`type_obligations` 98% 退行なし、`cargo test` 778 passed。

#### 8.2 / 8.3 の記録（2026-09-17・完了）— **1 行の非対称が 8 箇所の原因だった**

##### 先に実測した（7 形）

| 書いたもの | 修正前 | 修正後 |
|---|---|---|
| `mut xs: list[foo] = [1]` → `xs.append("s")` | ⛔ **通る**（`[1, 's']`） | 静的エラー |
| `fn f(xs: list[foo])` / `fn g() -> list[foo]` / フィールド | ⛔ **通る** | 静的エラー |
| `let d: dict[str, foo] = {"a": 1}` | ⛔ **通る** | 静的エラー |
| `let s: set[foo] = {1}` | ⛔ **通る** | 静的エラー |
| `let t: tuple[int, foo] = (1, 2)` | ⛔ **`tuple[int]` という嘘の診断**で落ちる | 正直な診断 |
| `let x: foo = 1` | ⛔ **通る** | 静的エラー |
| `let t: tuple = 1` / `let b: tuple = [1,2]` | ⛔ **通る** | 静的エラー |

##### 真因は「脱落地点が 8 つある」ことではなかった

`InferredType::from_ann` の末尾は **未知の大文字名だけ**を `NamedInstance` として受け、
小文字始まりの未知名は `None` を返していた。`None` は呼び出し側で
`Unresolved`（＝**万能受容体**）に倒れる。この 1 つの非対称が

```
list[foo] / fixed_list[foo] / list_like[foo] / set[foo]   … None => Self::List 等へ落ちる
dict[str, foo]                                            … Some(Self::Dict) へ落ちる
tuple[int, foo] / Union[int, foo] / Intersection[A, foo]  … filter_map が黙って 1 要素消す
```

の **8 箇所すべての引き金**だった。`tuple` / `Union` / `Intersection` は `filter_map` なので
**要素数まで変わる**（`tuple[int, foo]` が `tuple[int]` になり、診断が嘘になる）。

⇒ 脱落地点を 8 か所塗るのではなく、**非対称そのものを消した**（小文字も `NamedInstance`）。
存在しない型は**整合性検査が正直な診断で弾く**ので、新しいエラー種別も要らない。

⚠ `np.ndarray` のような `.` を含む名前は従来どおり `None`（英数と `_` のみを受ける）。

##### 8.2 と 8.3 は**同時でなければならなかった**

8.2 を入れた時点で `tuple` が `NamedInstance("tuple")` に化け、
**正しい `let t: tuple = (1, 2)` まで弾く偽陽性**が出た（実測）。
`tuple` は `from_ann` のプリミティブ表に無かった（8.3 の本体）ので、
非対称を消した副作用でいきなり表面化した形。⇒ 2 つは 1 つの変更として入れた。

`InferredType::TupleAny` を新設。既存の `Tuple(Vec<_>)` は**要素数が固定**で素の `tuple` を
表せないため、`ListOf` に対する `List` と同じ位置づけの変種を足した。
適合は **`tuple[...]` → `tuple` の一方向だけ**（D-3）。

⚠ `TupleAny` を足したとき、`ffi_boundary.rs` の**網羅 match がビルドを止めた**
（＝仕掛けが効いた）。これが効くのは **9.8 で debug ビルドを直した直後**だから、という点も記録しておく。

##### 移行コスト: **0**（例題側の修正なし）

`scan_examples` は既知の `bench_ab_native.ar` TIMEOUT のみ、`force_gate` 0 件、
`compare_bytecode` は 9.1 基準と **265/265 完全一致**（純粋に静的側の変更）、
`compare_outputs` は**新設した 3 例題だけ**が差分（既存 247 件は完全一致）、
`compare_import_paths` 13/13、`compare_wasm_frontend` **320/320**、
`type_obligations` 98% 退行なし、`cargo test` 778 passed。

⚠ **新設した例題が基準バイナリで落ちること自体が証拠**になっている:
`elem_type_kept.ar` を 9.1 のバイナリで走らせると
`'pair' is declared 'tuple[int]' but initialized with 'tuple[int, point]'` という
**アリティが脱落した嘘の診断**が出る。

##### 起票時の記述で誤っていたもの

- ⛔ 「⚠ 大文字の未知型は既に弾かれている」 → **右辺が食い違うときだけ**。
  `let xs: list[Foo] = []` は空リテラルが上位互換なので**素通りする**（実測）。
  ⇒ これは 8.2 の守備範囲ではなく、**未知の型名の妥当性検査が無い**という別の穴。⇒ **8.5** へ起票。
- ⛔ 「移行コストは `list[tuple]` ×2 だけ」 → 箇所の数は合っていたが、
  影響範囲は `list[foo]` に限らず **`let x: foo` のような素の未知名**も含んでいた。

#### 8.5 未知の型名の妥当性検査が無い（8.2 で判明・新規起票）

```arrow
let xs: list[Foo] = []      # ⛔ Foo というクラスはどこにも無いのに通る
let ys: list[foo] = []      # ⛔ 同上（小文字も同じ）
```

注釈が**存在しない型名**を書いていても、それ自体は検査されない。
`NamedInstance("Foo")` は作られるが、**右辺と食い違ったときにしか露見しない**。
空リテラル（`list[Never]`）は任意の `list[T]` へ上位互換なので、この形では露見しない。

⚠ 起票時に「妥当性検査（タスク 3.4）が `Foo` を未知クラスとして弾く」と書いたが、
**そのような検査は存在しない**（実測で確認）。3.4 が作ったのは `UnknownGuardType`
＝ `is` / `except` / `match` の**ガード位置**の検査で、注釈位置は対象外。

⇒ 「注釈に現れる型名は実在しなければならない」という妥当性検査を足す。

##### 記録（2026-09-18・完了）

##### 先に数えた（起票時の指示どおり）

`AR_ANN_UNKNOWN=1` で「レジストリに無い注釈名」を出す計測版を作り、例題 393 件に掛けた。
**3 回測り直している**（測るたびに計測側のバグが出た）:

| 回 | サイト | ファイル | 何が判ったか |
|---|---|---|---|
| 1 回目 | 60 | 20 | `T` が **17 件**。テンプレート型変数を誤判定していた |
| 2 回目 | 46 | 7 | `T` が 3 件残った。**trait の型変数**だけ落ちていた |
| 3 回目 | **43** | **4** | `T` は 0。残りは py スタブ 42 ＋ 本物 1 |

**最終的な内訳**:

| 区分 | サイト | 中身 |
|---|---|---|
| py スタブ由来の外部型 | **42** | `data_analysis.ar` 40（matplotlib の `Figure` `Axes` `Line2D` …）＋ `NoReturn` 2 |
| 本物の未知名 | **1** | `elem_type_kept_error.ar` の `foo`（意図的に書いたもの） |
| テンプレート型変数 | **0** | 下記 2 件のバグを直した結果 |

##### 計測そのものが見つけたバグ 2 件

1. **`check_fn_def` / `check_gen_def` が注釈を型変数の投入より前に見ていた。**
   `is_type_param` は**スコープ状態**なので、`push_type_params` の前に見ると
   `fn f[T](x: T)` の `T` が「存在しない型名」になる。⇒ 検査を投入後へ移した。
2. **`TraitDef` が型変数を積んでいなかった。** `ClassDef` は積んでいたのに
   `trait Holder[T]: let item: T` の `T` が**スコープから見えない**まま本体を検査していた。
   ⇒ `ClassDef` と同じく積むようにした（タスク **9.9** と同じ根の一部）。

##### 決め手: 外部スタブは**もともと診断が捨てられている**

起票時の心配（「py / C# のスタブが持ち込む型名で相互運用が壊れる」）は**杞憂だった**。
[`annotate_module_body`] が import 先を歩く前後で

```rust
let saved = std::mem::take(&mut self.diags);
self.check_stmts(body);
self.diags = saved;
```

としており、**モジュール本体で出た診断は捨てられる**。42 箇所はすべてそこに入るので、
普通に `report_error` で書くだけで利用者には出ない。
⇒ 「外部由来なら飛ばす」という分岐を**検査側に書かない**こと。モジュール境界の判断は
`annotate_module_body` が 1 箇所で持っている。

##### ⚠⚠ 例題は無傷だったが、**エディタが 6 件の偽陽性**を出した

`scan_examples` も `force_gate` も `compare_outputs` も緑だったのに、
`compare_wasm_frontend` が **INVENTED 6** を出した:

```
flat_bench.ar / partial_call_overhead.ar / cpp_out_param_writeback.ar /
cpp_struct_ptr.ar / cross_module_annotation.ar / swd_nested_runner.ar
```

VS Code 拡張の wasm フロントエンドは **fs に触れないので import 先を読まない**。
import 文の body が空になり、その先で定義された型（`Particle` `Item` C の構造体…）が
レジストリに載らないため、**import した型を全部「存在しない」と言っていた**。

⇒ `TypeChecker::registry_incomplete` を足し、
「本体を読み込めていない import があるなら検査しない」ようにした。
⚠ **`cfg!(feature = "editor")` で直接分岐していない。** 「編集中だから」ではなく
「レジストリが不完全だから」止める、と書いておかないと、将来 import を解決する
編集環境が出たときに誤って止め続ける。

⚠ これで **INVENTED は 0 に戻り 323/323 一致**。ネイティブ側では
`import[ar]` を解決した状態でも検査が効くことを実測で確認した。

##### 何を「実在する型名」とみなすか

クラス ・ `enum` ・ `new_type`（`is_known_class` が 3 つとも含む）・ `trait` ・
`protocol` ・ **いま見えているテンプレート型変数** ・ `generator`（タスク 8.0 で
実行時の型名として入れた、クラスとしては登録されない名前）。

##### ゲート

`cargo test` 782 passed ／ `scan_examples` 既知の TIMEOUT のみ ／ `force_gate` 0 件（322）／
`compare_bytecode` 負の対照 272/272・8.1 基準比は**新設した error 例題 1 件のみ**／
`compare_outputs` 251/253（新設 1 ＋ 診断が 1 件増えた `elem_type_kept_error.ar`）／
`compare_import_paths` 13/13 ／ `compare_python_impl` 95/95 clean ／
`compare_wasm_frontend` **323/323 INVENTED 0** ／ `type_obligations` 98% 退行なし ／
`stale_doc_refs` OK。

例題: `examples/typing/unknown_type_name{,_error}.ar`

⚠ `examples/practical_examples/pd_numpy_pyplot/data_analysis.ar` は 8.1 の時点から
`parameter 'backend' of 'use' expects a mutable argument` で落ちる**既存の破損**
（ungated・タスク 9.3 の対象）。8.5 とは無関係であることを基準バイナリで確認した。

#### 8.1 の決定と記録（2026-09-18・完了）— **案 A ＋ 型は Python 翻訳用に残す**

##### 利用者の決定

> arrow 内部では A 案で通し、不明瞭な list は作れないようにします。
> ただし、list 型自体は Python 翻訳のために残してください。
> list 生成は純 arrow コードの時の経路から隔離させ、Python 翻訳時にあとで繋げます。

⇒ **注釈位置では禁止、型そのものは残す**という 2 段構えで入れた。

##### 何をどこで弾いているか

| 位置 | 例 | 8.1 以降 |
|---|---|---|
| **注釈** | `let xs: list` / `fn f(v: list)` / `-> list` / `mut f: list` / `->list`（ブロック式） | ⛔ **静的エラー** |
| **型テスト** | `x is list` / `x mustbe list` / `case list:` | ✅ 通る（「list かどうか」を問う正しい用法） |
| **キャスト先** | `__cast__[list]` / `cp => list` | ✅ 通る（注釈位置ではない） |

⚠⚠ **型テスト位置を巻き込まないことが実装上の要点。** `parse_type_expr` は
注釈・型テスト・キャストの**すべてから呼ばれる**ので、そこで弾くと
`runtime_type_predicates.ar` の `xs is list` まで落ちる。
⇒ **型検査側の注釈入口 5 箇所**に `check_ann_not_bare` を置いた
（`let`/`mut`/`const` ・ クラスフィールド ・ `fn` の引数と戻り値 ・ `gen` の引数と yield 型 ・
ブロック式の `->T`）。ブロック式は 5 種類あるが `ann_or_none` 1 本を通るのでそこに置いた。

##### 型は残した（Python 翻訳用の隔離）

`InferredType::List` / `Dict` / `Set` / `FixedList` / `ListLike` / `TupleAny` は**残っている**。
生成地点は `from_ann` のプリミティブ表ただ 1 つで、そこに `⚠⚠⚠` 付きで
**「Python 翻訳のために残してある・消すな」**と明記した。

⚠ `from_ann` の入力は Arrow のソースだけではない。`.pyi` スタブ・`--compile-cs` の `.ars`・
`py_type_to_arrow` は**パーサを通らない文字列**を渡してくる（8.4 の棚卸し ② と同じ経路）。
Python の `list` / `dict` / `set` には要素型が無いので、翻訳時には「要素型を知らない容器」を
素直に表す型が要る。⇒ **純 Arrow の経路からは隔離済み**。翻訳機能を実装するときにそこへ繋ぐ。

##### 移行: 55 箇所 / 28 ファイル

`list[Any]` が**多くの場合そのまま代わりになった**。起票時に「代替にならない」と書いたが、
測り直すと**限定的**だった:

| 操作 | 素の `list` | `list[Any]` |
|---|---|---|
| `append` / `for` / 添字 / 格納 | 通る | **通る** |
| 取り出して**演算**（`==` / `+` / メンバーアクセス） | 通る（黙って無検査） | ⛔ 静的エラー |

⇒ `Unresolved` は**どこでも黙って寛容**、`Any` は**保管と反復には寛容、演算には厳格**。
差が出るのは「取り出して演算する」瞬間だけだった。

**明示ダウンキャスト（`mustbe` / `is` 絞り込み）が受け皿になった**のも大きい。
`store_copy_semantics.ar` の `p.f[0] === p` は `(p.f[0] mustbe N) === p` で残せたし、
`except_bind_and_match_expr.ar` は `is Dog` の絞り込みがそのまま働いた。

##### 実演例題: **3 件は残せた・3 件は失った**

| 例題 | 何を実演していたか | 結果 |
|---|---|---|
| `classes/attr_access_paths.ar` | 実行時 `AttributeError` の捕捉 | ✅ **レシーバを `complex` に変えて残した**（メンバー集合を静的に持たない組み込み型） |
| `exceptions/try_except.ar` | 実行時 `TypeError` の捕捉 | ✅ **`dict` の `NaN` キーへ移して残した**（値によってしか決まらない失敗） |
| `collections/store_copy_semantics.ar` | 格納時の複製 | ✅ **`list[Any]` ＋ `mustbe` で残した** |
| `typing/arith_operand_check.ar` ・ `cross_type_equality.ar` ・ `basics/equality_numeric_promotion.ar` | 異型比較の**実行時の答え** | ⛔ **失った** ⇒ 単体テストへ移した（下記） |
| `typing/literal_element_check{,_error}.ar` | 判定不能な要素の個別照合（7.7） | ⛔ **失った**（`_error` は削除・本体は記録として残した） |
| `classes/field_type_runtime_error.ar` ・ `field_class_type_error.ar` | フィールド型の**実行時**検査 | ⛔ **失った**（静的側が先に捕まえる形へ書き換え） |
| `typing/upcast_only{,_error}.ar` | 容器の一方向アップキャスト | ⚠ **綴りを変えて残した**（`list[int]` ↔ `list[Any]`） |

##### 失った分の担保（案 A の「コードとテストで担保」）

`src/interpreter/ops/equality.rs` に **`mod eq_expr_rules`（4 件）** を新設し、
`values_eq_expr` を**実際の経路のまま**呼んで実行時規則を固定した:
異型は `False` ／ 数値族は昇格 ／ `bool` は対象外 ／ コンテナの中へは再帰しない。

⚠ フィールド型の実行時検査は述語（`TypeTag::matches`）が
`src/vm/op.rs` の `mod type_tag_tests` で既に固定済み（タスク 6.1）。
⇒ 新たに失ったのは「**配線が効いていること**」の実演だけで、述語の網は残っている。

##### D-3 の容器部分は**到達不能**になった

`(ListOf(_), List) => true` 等 7 本は実装に残るが、右辺（期待型）の素の容器型は
**注釈からしか生まれない**ので、Arrow のソースからは発火しない。
⇒ `upcast_only.ar` は同じ方向を `list[int]` → `list[Any]` で示す形へ書き換えた。
⚠ D-3 のもう一方（具体クラス → trait は可・trait → 具体クラスは不可）は**無関係に残る**。

##### ゲート

`cargo test` **782 passed**（新規 4 件）／`scan_examples` 既知の TIMEOUT のみ／
`force_gate` 0 件（320）／`compare_bytecode` 負の対照 270/270・9.7 基準比は
**書き換えた `bare_tuple_annotation_error.ar` 1 件のみ**／`compare_outputs` 250/251（同上）／
`compare_import_paths` 13/13／`compare_python_impl` 94/94 clean（knownDiff 3 件追加・1 件削除）／
`compare_wasm_frontend` **321/321**／`type_obligations` 98% 退行なし／`stale_doc_refs` OK。

⚠ `compare_bytecode` で `module_async_body.ar` が 1 度だけ差分に出たが、**再実行で消えた**
（async の非決定的な順序）。⇒ 実差分ではない。

⚠ `examples/archived/` の `compile_types.ar` / `heavy_ops.ar` / `point_ops.ar` は
**UTF-8 BOM でパースできない既存の破損**で 8.1 とは無関係（タスク 9.3 の対象）。
`archived/generator.ar` だけ 8.1 起因だったので直した。

---

#### ⚠⚠ 8.1 の起票時の検討（判断が出る前の記録）

##### 実測し直した移行コスト: **55 箇所 / 28 ファイル**（GATED 39 / ungated 16）

起票時の 46 箇所から増えたのは、**フェーズ 7 で私が追加した例題が素の `list` を使っている**ため。

##### ⚠⚠ `list[Any]` は代替にならない（実測）

| 書き方 | 要素の型 | `hide([1])[0] == "s"` |
|---|---|---|
| 素の `list` | **`Unresolved`** | ✅ 通る（実行時に `False`） |
| `list[Any]` | **`Any`** | ⛔ **静的エラー**（`Any` は明示ダウンキャストを要求する） |

⇒ 機械的な `list` → `list[Any]` 置換は**できない**。

##### 何が困るのか

素の `list` は「**静的に型が決まらないが、エラーでもない**」唯一の手軽な経路で、
**実行時エラーを実演する例題**がこれに依存している:

| 例題 | 何を実演しているか |
|---|---|
| `exceptions/try_except.ar` | 実行時 `TypeError` の捕捉（タスク 4.4 でこの形へ移行した） |
| `classes/attr_access_paths.ar` | 実行時 `AttributeError` の捕捉（タスク 7.5 で移行） |
| `basics/equality_numeric_promotion.ar` | 異型比較の**実行時の答え**（タスク 7.6 で移行） |
| `typing/arith_operand_check.ar` ・ `typing/cross_type_equality.ar` ・ `typing/literal_element_check.ar` | 同上 |

⚠⚠ **静的検査が完全に近づくほど、「実行時エラーを実演する例題」は書けなくなる。**
これは想定どおりの帰結でもあるが、**実行時検査（FFI・import 経由の `Unresolved` に対する
最後の砦）が例題で確認できなくなる**ことを意味する。

##### 選択肢

| 案 | 内容 | 代償 |
|---|---|---|
| **A** | 8.1 を実施し、実演例題は**諦める**（実行時検査はコードとテストで担保） | 実行時検査の回帰を例題で検出できなくなる |
| **B** | 8.1 を実施し、**明示的な「不透明」機構**を入れる（例: `opaque[T]` 注釈やテスト専用の組み込み） | 言語に「型検査を避ける」手段を足すことになる |
| **C** | 8.1 を**見送る**（素の容器型を許し続ける） | 要素型を捨てる経路が残る（`append` / `for` / 添字の検査が消える・実測 11 地点） |

⚠ 利用者の判断が要る。判断が出るまで 8.1 には着手しない。

### 順序

~~`8.2` → `8.3`~~ → **`8.0`** ✅ → **`8.2` + `8.3`** ✅ → **`8.4`** ✅ → **`8.1`** ✅ → **`8.5`** ✅ ⇒ **フェーズ 8 完了**

⚠⚠ **起票時の分割（8.1 / 8.2 / 8.3）は実測で成り立たなかった。**
`tuple` を許すなら `list` も許すことになり、`list[tuple]`（8.2 の唯一の実例）の扱いも割れる。
⇒ **1 つの規則**「注釈を書くなら要素型まで書け」に統合した。
代わりに、移行コスト 0 で独立していた `generator`（8.0）だけを先に片付けた。

---

#### 8.2 解決できない要素型が黙って捨てられる（⚠ **最優先**）

##### 実測した挙動

```arrow
mut xs: list[foo] = [1]     # `foo` は存在しない型
xs.append("s")              # ⛔ 通る
print(xs)                   # [1, 's']
```

`InferredType::from_ann` は `list[foo]` の内側を解決できないとき

```rust
None => Self::List          // ← 要素型を捨てて素の `list` にする
```

としている（`fixed_list[` / `list_like[` / `set[` も同じ形）。
⇒ **利用者は要素型を書いたのに捨てられ、以降の要素検査が全部消える。**

⚠ 素の `list` と書いた場合（8.1）より**悪い**。書いた本人は検査されているつもりでいる。

##### ⚠ 大文字の未知型は既に弾かれている

`list[Foo]` は `from_ann` が `NamedInstance("Foo")` を作り、妥当性検査（タスク 3.4）が
`Foo` を未知クラスとして弾く。**落ちるのは小文字で始まる未知の名前だけ。**

##### 実測した移行コスト

例題 **373 件**を走査して **2 箇所 / 1 ファイル**:

| ファイル | 注釈 |
|---|---|
| `examples/practical_examples/pd_numpy_pyplot/data_analysis.ar` | `list[tuple]` ×2 |

⇒ しかもこの 2 箇所は **8.3（`tuple` を解決可能にする）で消える**。実質の移行コストは 0。

##### 直し方

`None => Self::List` を**エラーにする**（要素型が解決できない注釈は妥当性エラー）。
⚠ 3.4 の `UnknownGuardType` と同じ系統の妥当性検査。

#### 8.3 `tuple` 注釈を解決できるようにする

`InferredType::from_ann` のプリミティブ表に **`tuple` が無い**（`list` / `dict` / `set` /
`fixed_list` / `list_like` はある）。⇒ `let t: tuple = (1, 2)` の注釈は `Unresolved` になり、
**注釈が無視されて右辺の型がそのまま入る**（実測: 変数の型は `tuple[int, int]` になる）。

⚠ 実害が見えにくいのは「右辺が正しい型を持っていた」だけで、`Unresolved` は万能受容体なので
`let t: tuple = 1` のようなエラーも通る可能性がある（実装時に確認すること）。

⚠ `Tuple` は `InferredType::Tuple(Vec<InferredType>)` しか無く**要素数が固定**。
「要素数を問わない tuple」を表す形（`Tuple` の空ベクタ？ 専用の変種？）を決める必要がある。
⇒ 8.1 の「素の容器型を禁止する」方針と整合させること
（`tuple` を許すなら `list` も許すことになる。**`tuple[...]` を必須にするのが一貫する**）。

#### 8.1 素の容器型注釈を禁止する

##### 実測した移行コスト: **46 箇所 / 22 ファイル**

| 区分 | 箇所 |
|---|---|
| **GATED**（`scan_examples` の 9 カテゴリ） | **30** |
| ungated（`archived/` のみ） | 16 |
| 形別 | `list`=44, `set`=1, `dict`=1 |

対象ファイル（GATED のみ）:

```
2  basics/block_return_typecheck.ar      2  basics/closure_mut_param.ar
1  basics/generator_closure.ar           1  basics/generator_nesting.ar
2  basics/let_arg_sharing_probe.ar       3  basics/let_immutability.ar
1  basics/let_immutability_error.ar      1  classes/field_class_type_error.ar
1  classes/field_type_runtime_error.ar   4  collections/equality_depth_limit_error.ar
3  collections/store_copy_semantics.ar   1  exceptions/try_except.ar
1  typing/collection_elem_synthesis.ar   1  typing/collection_method_args.ar
1  typing/except_bind_and_match_expr.ar  1  typing/other_typing.ar
3  typing/upcast_only.ar                 1  typing/upcast_only_error.ar
```

##### `list[Any]` が完全な代替であることを実測した

| 用途 | 素の `list` | `list[Any]` |
|---|---|---|
| 自己代入 `b[0] = b` | 通る | **通る** |
| `z.append(z)` | 通る | **通る** |
| `->list[Any]` の `loop_yield` | 要素検査なし | **要素検査なし**（`Any` は照合しない） |
| `dict[Any, Any]` に異型キー | 通る | **通る** |

##### 有効になる検査: 実測 **11 地点**（下限）

素の容器型のせいで検査を飛ばしている地点を計測した（例題 270 件）:

| 飛ばしている検査 | 箇所 |
|---|---|
| `append` の引数型（5.2c） | **6** |
| `for` の要素型（→ ループ変数が `Unresolved` になり下流が全部無検査） | **4** |
| `loop_yield` の要素型（5.2a） | **1** |

⚠ **これは下限。** 計測したのは 3 経路だけで、添字読みの要素型・`dict` のキー検査などは
数えていない。
⚠ 同じ計測で出た `subscript-assign recv=unknown`（`archived/dict.ar`・`pandas_example.ar`・
`collection.ar`・`data_analysis.ar`）は**素の容器型が原因ではない**（外部由来の `Unresolved`）。
8.1 では消えない ⇒ タスク 7.8 の領分。

##### ⚠⚠ 仕様を実演している例題の書き換えが要る

| 例題 | 内容 |
|---|---|
| `basics/block_return_typecheck.ar` | **5 番目の節「a bare `->list` imposes no element type」** — 素の `->list` が要素型を課さないことを**仕様として固定している節**。`->list[Any]` へ書き換え、節の説明も変える |
| `collections/equality_depth_limit_error.ar`（4 箇所） | ⚠ **タスク 5.2b / 5.2c で「要素型を問わないリスト」として素の `list` へ直した箇所**。`list[Any]` へ再移行する |
| `collections/store_copy_semantics.ar`（3 箇所） | 同上 |
| `typing/upcast_only.ar`（3 箇所） | アップキャスト規則の実演。`list[Any]` との関係を確認すること |

⚠ `language-differences.md` の記述も更新対象。

##### ⚠ 注釈なしの空リテラルとの整合

| 書き方 | 8.1 後 |
|---|---|
| `let xs = []`（注釈なし） | **`list[Any]`**（U-6・検体 `L11`・**仕様なので変えない**） |
| `let xs: list = []`（素の注釈） | **静的エラー** ⇒ `list[Any]` と書く |

⇒ 規則は「**注釈を書くなら要素型まで書け。書かないなら既定の `list[Any]`**」で一貫する。

#### 8.4 内部で素の容器型が生まれる経路の棚卸し

注釈を禁止しても `InferredType::List` / `Dict` / `Set` は内部で作られる:

| 場所 | 形 |
|---|---|
| `call_check.rs` の `CallArg::Variadic` | 可変長引数が**空**のとき `List` |
| `types.rs` の `from_ann` | 8.2 で潰す |
| `scope.rs` | コレクション判定（**読むだけ**なので問題なし） |

⚠ 「注釈として書けない」と「内部に存在しない」は別。**残った生成元それぞれについて
『要素型が無いときに何を返すべきか』を決める**（空の可変長引数は `ListOf(Never)` が自然か？
タスク 4.1 の空リテラルと同じ議論）。

##### 棚卸しの結果（2026-09-17・完了）

`InferredType` の**素の容器型を作っている箇所**を全数で洗った（`List` / `Dict` / `Set` /
`FixedList` / `ListLike` / `TupleAny` の全出現 39 箇所を「作る」と「読む」に仕分け）。
**生成元は 3 つだけ**だった:

| # | 生成元 | Arrow ソースからの到達性 | 決定 |
|---|---|---|---|
| ① | `from_ann` のプリミティブ表（`"list"` / `"dict"` / `"set"` / `"fixed_list"` / `"list_like"` / `"tuple"`） | **到達する**（利用者が素の容器型を書く） | **8.1 の判断対象**。ここだけが残件 |
| ② | `from_ann` の「内側が解決できないとき」のフォールバック（5 箇所） | **到達しない**（実測） | **形を残す**（スタブの入口・下記） |
| ③ | `call_check.rs` の空の可変長引数 | **到達しない**（実測） | `ListOf(Never)` へ寄せた |

⚠ `scope.rs` / `type_utils.rs` / `ffi_boundary.rs` / `infer.rs` の出現は**読むだけ**（照合）。

##### ② が到達しないことの実測

`parse_type_expr`（`src/parser/types.rs`）が**先に弾いている**。10 形で確認:

```
list[a.b] / set[a.b]            → ParseError: expected `]`, got `.`
dict[str] / list[Result[int]]   → ParseError: expected type name, got `]`
dict[str, dict[int]]            → ParseError: expected type name, got `]`
Union[int] / Intersection[A]    → ParseError: requires at least 2 type arguments
list[foo] / list[Box[int]] / list[type[foo]]  → 8.2 以降は NamedInstance になるので落ちてこない
```

⚠⚠ **それでも「死枝だから消す」としなかった。** `from_ann` の入力は Arrow のソースだけでは
ない。`.pyi` スタブ・`--compile-cs` の `.ars`・`py_type_to_arrow` は**パーサを通らない
文字列**を渡してくる。スタブによる型検査（タスク 7 の ⑥A で利用者が要望した仕組み）が
入る余地を残すため、**形を保ったまま `⚠⚠⚠` 注記つきで残した**
（「リファクタリングで潰されないようにメモを残す」という指示に対応する実体）。

⚠ そのとき「素の容器へ落とす＝万能受容体にする」ことの是非は改めて決めること。
8.2 で潰したのと**同じ性質の穴**になる。⇒ 8.5 と一緒に判断する。

##### ③ の決定: `ListOf(Never)`

空の可変長引数は `parser/exprs.rs` が
`variadic argument `... = ...` requires at least one expression` で弾くので到達しない。
それでも素の `List` を置き換えたのは、**素の `List` は下流の可変長検査に当たらない**
（`Some((_, IT::ListOf(elem_ty)))` で受けている）ため、パーサ側が緩んだときに
**「検査が静かに消える」形で露見する**から。空リテラルの要素型を `Never`（⊥）にした
タスク 4.1 と同じ判断に揃えた。

##### 起票時の記述で誤っていたもの

- ⛔ 「`types.rs` の `from_ann` → 8.2 で潰す」 → 8.2 が潰したのは**未知の名前という原因**で、
  フォールバック自体は残っている（上記 ②）。到達しなくなっただけ。

##### ゲート

`compare_bytecode` **269/269 完全一致**・`compare_outputs` **250/250 完全一致**
（＝到達しない枝であることの裏取りでもある）、`force_gate` 0 件、
`compare_python_impl` 96/96 clean、`compare_import_paths` 13/13、
`compare_wasm_frontend` 320/320、`type_obligations` 98% 退行なし、`cargo test` 778 passed。

### フェーズ 7 との関係

- **7.7（`L17`）の想定パターン 4 つのうち 2 つ**（素の `list` 注釈への添字・素の容器型
  フィールドへの添字）は **8.1 で消える** ⇒ 7.7 の優先度はさらに下がる
- `subscript-assign recv=unknown` は **7.8**（外部言語由来）の領分で、8.1 では消えない

---

## §11 フェーズ 9 — campaign 中に見つけた本体側のバグ（起票 2026-09-15）

型検査の再設計を進める過程で、**型検査そのものではない**バグが見つかった。
フェーズ 7 / 8 のタスクとは独立なのでここへ分ける。

⚠ ここに載せるのは**実測で再現を確認したものだけ**。

| # | 内容 | 影響 | 見つけたタスク |
|---|---|---|---|
| ~~**9.1**~~ | ~~`o::T.attr += v` がバイトコードに載らない~~ → **✅ 完了 2026-09-17** | 実行不能 | 5.1 |
| ~~**9.2**~~ | ~~`freeze` の意味がドキュメントと実装で食い違う~~ → **✅ 完了 2026-09-18**（案 B） | 仕様が確定していない | 7.2 |
| ~~**9.3**~~ | ~~ゲートが `archived/` と `practical_examples/` を見ていない~~ → **✅ 完了 2026-09-18**（案 3・明記） | **壊れた例題が放置されている** | 5.2c / 7.1 |
| ~~**9.4**~~ | ~~`.pyi` のクラスメンバー・モジュール変数が型検査に届かない~~ → **⏹ 取り下げ 2026-09-18** | Python 直接翻訳機能の実装時に扱う | 7.8 |
| ~~**9.5**~~ | ~~`compare_bytecode.ps1` が相対パスの `-A` で偽の全差分を出す~~ → **✅ 完了 2026-09-17** | ゲートが嘘をつく | 6.1 |
| ~~**9.6**~~ | ~~`examples/_tmp_demo.txt` が例題実行で書き換わる~~ → **✅ 完了 2026-09-17** | ⚠ **例題を 1 件壊していた** | 全般 |
| ~~**9.7**~~ | ~~非テンプレート名の型引数 `[...]` が黙って捨てられる~~ → **✅ 完了 2026-09-18** | 注釈が黙って壊れる（`str[int]` が通る） | 7.6 の判断時 |
| ~~**9.9**~~ | ~~テンプレート trait を注釈に書くと照合できない~~ → **✅ 完了 2026-09-18** | `let h: Holder[int] = IntBox(…)` が弾かれる | 9.7 |
| ~~**9.8**~~ | ~~`cargo test`（debug ビルド）が 73 コミットにわたりビルド不能~~ → **✅ 完了 2026-09-17** | ⚠⚠ **単体テストが一切走っていなかった** | 9.1 |

---

### 9.1 `o::T.attr += v` がバイトコードに載らない

```arrow
trait Scored:
    mut score: int
class Player(Scored):
    mut name: str
mut p = Player(10, "ann")
p::Scored.score += 5
```

```
VmForceError: cannot compile top-level statement `AttrCompoundAssign` to bytecode
```

⚠ 関数の中でも同じ（`cannot compile function 'bump'`）。
⚠ **修飾しない `p.score += 5` は通る。** trait 名で修飾した形だけが載らない。
⚠ **タスク 5.1 の前から同じ**（HEAD で実測）。型検査は通るので、VM コンパイラ側の未対応。

⇒ `vm/compiler` に `AttrCompoundAssign` の trait 修飾形を足す。
⚠ `force_gate` は「例題が VM に載るか」を見る網なので、**例題を足せば再発を防げる**。

#### 記録（2026-09-17・完了）

**原因は 1 行で言える。** `vm/compiler/stmt_assign.rs` の `compile_attr_compound_assign` が
`Expr::Subscript` と `Expr::Attr` は扱っていたが **`Expr::TraitAccess` だけ持っていなかった**。
一方で単純代入側の `compile_attr_assign` には `TraitAccess` のアームがあり、
`Op::GetTraitAttr` / `Op::SetTraitAttr` は**両方とも既に存在していた**。⇒ 新しい op は不要。

**先にツリーウォークの評価順を実測した**（`interpreter/exec/dispatch.rs`）:

1. `rhs = eval(value)` — **右辺が先**
2. `lhs = eval(target)` — レシーバを 1 回目の評価
3. `binop(lhs, rhs)`
4. `attr_assign(target, result)` — レシーバを **2 回目**の評価

⇒ バイトコードもこの順をそのまま写した（`Subscript` のアームと同じ形）。
レシーバを 2 度評価するのは無駄に見えるが、**ツリーウォークと意味を合わせる方を優先した**
（レシーバが副作用を持つ式のときに差が出る）。

**検証した 4 形**: 関数本体 / `str` の `+=` / レシーバが式 / `-=` `*=` — 全部ツリーウォークと一致。

**再発を防ぐ網**: `examples/classes/trait_qualified_compound_assign.ar` を新設。
`force_gate` は「例題が VM に載るか」を見るので、**例題を置いた時点で網になる**。
あわせて `examples/typing/compound_assign_two_stage.ar` に残っていた
「`p::Scored.score += 5` はバイトコードに載らない」という**古い注記を実動するコードに置き換えた**。

**ゲート**: `compare_bytecode` は負の対照 265/265 一致、基準バイナリ比では
**触った 2 例題だけ**が差分（無関係のバイトコードは 1 バイトも動いていない）。
`force_gate` 0 件 / `compare_python_impl` 95/95 / `compare_wasm_frontend` 316/316 /
`type_obligations` 98% 退行なし / `tw_stats` は `in_fn` `vm_ineligible` `vm_bail_*` すべて **0**。

⚠ **この `tw_stats` を走らせようとして 9.8 が見つかった。**

### 9.2 `freeze` の意味がドキュメントと実装で食い違う

`src/ast.rs` の doc は:

> `Freeze` : `freeze x` — `mut` 変数を `let`（不変）に降格する。

実測はそうなっていない:

| `freeze xs` の後 | 実行時 | `let xs` なら |
|---|---|---|
| `xs = [2]` | **エラー** | エラー |
| `xs.append(2)` | **通る**（`[1, 2]`） | **静的エラー** |
| `xs[0] = 2` | **通る**（`[2]`） | **静的エラー** |

⇒ `freeze` が禁じているのは**再束縛だけ**で、「`let` への降格」ではない。

⚠⚠ **どちらが正しいかは仕様判断。** 2 択:

| 案 | 内容 | 影響 |
|---|---|---|
| A | **doc を実装に合わせる**（`freeze` ＝ 再束縛の禁止） | 変更なし。タスク 7.2 の静的検査もこのままでよい |
| B | **実装を doc に合わせる**（`freeze` ＝ `let` 化） | 実行時（`append` / 添字代入の禁止）と静的検査の両方を変える |

⚠ タスク 7.2 は**現状の実装に合わせて**（案 A 相当で）静的検査を入れた。
案 B を採るなら 7.2 の `CheckState::frozen` を可変性フラグの降格に置き換える。

##### 決定と記録（2026-09-18・完了）— **案 B（実装を doc に合わせる）**

##### 利用者の決定

> freeze は mut を let 属性にする仕様にします

⇒ **`freeze x` は `mut` を `let` へ降格する。** doc（`src/ast.rs`）が正で、実装を直した。

##### 直し方: 別の集合をやめ、**可変フラグそのものを倒す**

7.2 は `CheckState::frozen: Vec<HashSet<String>>` という**別の集合**を持ち、
`Stmt::Assign` の所で `is_frozen` を見て**再束縛だけ**を弾いていた。
⇒ 集合を捨て、`CheckState::freeze_var` が**宣言スコープの `VarInfo.mutable` を倒す**
形にした。`path_is_mutable` が `info.mutable` を見ているので、
**`let` 束縛のために既にある検査がそのまま全部効く**:

| 書き方 | 9.2 以降 | 9.2 より前 |
|---|---|---|
| `xs = [2]`（再束縛） | 静的エラー | 静的エラー |
| `xs.append(2)` | **静的エラー** | 通っていた（`[1, 2]`） |
| `xs[0] = 2` | **静的エラー** | 通っていた（`[2]`） |
| `d["b"] = 2` | **静的エラー** | 通っていた |
| `c.n = 5`（インスタンス） | **静的エラー** | **実行時**エラー |

⚠ `Stmt::Assign` にあった `is_frozen` の別検査は撤去した。
「同じ問いに 2 つの実装」が 1 つ減った（この campaign で繰り返し踏んだ形）。

##### 降格はスコープを抜けても戻らない

`if True: freeze zs` のあと、`zs` は**外側でも不変**。
実行時の `make_var_immutable` が変数そのものを書き換える（＝その変数の寿命の間ずっと不変）
のに合わせた。7.2 の `frozen` はスコープと一緒に push/pop していたので、
ここも挙動が変わっている（例題 `let_binding_writes.ar` が
「静的検査は内側の `freeze` を外へ持ち出さない」と明記していたのを撤回した）。

##### 実行時との関係

⚠ 実行時は `freeze` した**リストの `append` を今も通す**（凍らせるのは要素と
インスタンスで、リスト自身ではない）。ただしこれは **`let` 束縛と同じ**状態で、
`let ys = [1]; ys.append(2)` も静的にだけ弾かれ実行時ガードは無い。
⇒ 2 つの束縛種別で**扱いが揃っている**ので食い違いではない。
Arrow のソースからは静的検査が塞ぐので、残る到達経路は FFI だけ。

##### 移行: 例題 2 件

| 例題 | 何が変わったか |
|---|---|
| `basics/variable.ar` | `freeze cfg` 後の `cfg.debug = True` を **実行時 TypeError として捕まえていた**。静的エラーになったのでコメントへ移した |
| `typing/let_binding_writes.ar` | 「`freeze` は再束縛だけを禁じる」「スコープを跨がない」という記述を**両方撤回**し、降格の実演に置き換えた |

`let_binding_writes_error.ar` に freeze の 3 経路を足し、**4 件のエラー**が出ることを固定した。
`src/ast.rs` の doc と `.claude/rules/language-differences.md` にも仕様を明記した。

##### ゲート

`cargo test` 782 passed ／ `scan_examples` 既知の TIMEOUT のみ ／ `force_gate` 0 件（324）／
`compare_bytecode` 負の対照 274/274・9.9 基準比も **274/274 完全一致**（純粋に静的側の変更）／
`compare_outputs` 254/255（診断が 1 → 4 件に増えた `let_binding_writes_error.ar` のみ）／
`compare_import_paths` 13/13 ／ `compare_python_impl` 96/96 clean ／
`compare_wasm_frontend` **325/325 INVENTED 0** ／ `type_obligations` 98% 退行なし ／
`stale_doc_refs` OK。

### 9.3 ゲートが `archived/` と `practical_examples/` を見ていない

`scripts/scan_examples.ps1` が走査するのは **9 カテゴリだけ**:

```
basics collections classes typing exceptions async bench apps interop
```

⇒ `examples/archived/` と `examples/practical_examples/` は**どのゲートにも掛かっていない**。

##### 実際に壊れているもの（実測）

| 例題 | 状態 |
|---|---|
| `examples/archived/id.ar` | **exit 1**。`AttributeError: 'Box' has no field 'val'; all fields must be declared in the class body` |
| `examples/archived/decorator.ar` | **exit 1**。`'Config.__init__' takes 1 argument(s) but 1 were given` ＋ 宣言なしフィールド 2 箇所 |
| `examples/apps/spider_render.ar` | 単体解析で**静的エラー 20 件**（`apps/` にあるが `$skip` に載っている） |

⚠⚠ **タスク 7.5 の偽陽性計測でこれらを「偽陽性」と数えかけた。** 壊れた例題が放置されていると、
**計測の母集団が汚れる**。

⇒ 3 択:
1. `archived/` を**消す**（役目を終えたものなら）
2. 直してゲート対象に入れる
3. 「ゲート対象外である」ことを `archived/README` などに明記し、計測スクリプトも除外する

⚠ `spider_render.ar` は import 専用モジュールなので、単体実行では import が解決せず
`Any` 由来のエラーが出るのは**正常**。こちらは「スキップ理由の記録」で足りる。

##### 決定と記録（2026-09-18・完了）— **案 3（ゲート対象外であることを明記する）**

##### 利用者の決定

> 二つとも ungated であることを明記してください

##### ⚠⚠ 起票時の「どのゲートにも掛かっていない」は**エラー**だった

実測すると、ゲートは**選び方が 2 通り**ある:

| 選び方 | ゲート | `archived/` `practical_examples/` |
|---|---|---|
| `$categoryDirs`（9 カテゴリ） | `scan_examples` ・ `compare_outputs` ・ `compare_bytecode` ・ `compare_python_impl` | ❌ 見ない |
| `examples/` を `-Recurse` | `force_gate` ・ `compare_wasm_frontend` | ✅ **見る** |

⚠ ただし**後者 2 つは「例題が成功するか」を見ていない**
（バイトコード化の可否／2 実装の診断の一致）。
⇒ 結論は変わらない: **この 2 ディレクトリは壊れていても全ゲートが緑になる。**

##### 実測した現状（2026-09-18）

| ディレクトリ | ファイル | 状態 |
|---|---|---|
| `archived/` | **72** | ✅ 19 / ⛔ **53** |
| `practical_examples/` | **8** | ✅ 1 / ⛔ 5（**本物の静的型エラー**）/ ⏱ 2（GUI） |

`archived/` の失敗 53 件の内訳: `StaticTypeError` 18 ／ **UTF-8 BOM** 13 ／
外部ファイル不足 10 ／ その他 8 ／ クラス継承（現在は trait のみ）3。

⚠ `practical_examples/` の 5 件は**環境不足ではない**。DxLib の 3 件は
`'ClearDrawScreen' takes 1 argument(s) but 0 were given` で、
プログラムが走る前に落ちている（スタブのシグネチャ不一致）。

##### ついでに見つかった 2 件

1. **`examples/` 直下と `debugger/` も 9 カテゴリに入っていない。**
   前者（`alias.ar` / `alias_error.ar`）は `force_gate` と `compare_wasm_frontend` のみ、
   後者は専用ゲート `debug_session.ps1` が見ている。
2. **`vm-pitfalls` skill の記述が誤っていた。** 「`scan_examples` / `force_gate` は
   再帰する」と書いてあったが、**再帰するのは `force_gate` と
   `compare_wasm_frontend` だけ**。`scan_examples` は `examples/<cat>/*.ar` で非再帰。
   実測で 9 カテゴリのサブディレクトリに 14 件の `.ar` があり、どれも見ていない
   （大半は import 対象のモジュール側なので単体実行の対象ではない）。⇒ 記述を直した。

##### 明記した場所

| 場所 | 内容 |
|---|---|
| `examples/archived/README.md`（新規） | ungated である旨・ゲート対応表・失敗 53 件の内訳・**計測の母集団に混ぜるな** |
| `examples/practical_examples/README.md`（新規） | 同上＋外部環境が要る理由・失敗 6 件が本物の型エラーであること |
| `scripts/scan_examples.ps1` | `$categoryDirs` の直前に**正典のコメント**（他 3 本はここを指すポインタ） |
| `scripts/compare_outputs.ps1` ・ `compare_bytecode.ps1` ・ `compare_python_impl.ps1` | 同上のポインタ |
| `CLAUDE.md` | ゲート表の直後に「見ていない場所がある」旨 |
| `.claude/skills/vm-pitfalls/SKILL.md` | 再帰するゲートの記述を実測に合わせた |

⚠ `implementation_logs/BYTECODE_VM_PLAN.md`（スクリプト表の詳細版）には**書いていない**。
別セッションが同ファイルを編集中だったため。必要なら後から足すこと。

### 9.4 `.pyi` のクラスメンバー・モジュール変数が型検査に届かない 【⏹ 取り下げ 2026-09-18】

⚠⚠ **利用者の判断により取り下げ（2026-09-18）。** 「`.pyi` を型検査へ届かせる」作業は
**Python 直接翻訳機能を実装するときに同じ場所を触る**ので、そちらで一緒に扱う。
このフェーズの残件としては数えない。

⚠ 以下は取り下げ時点の調査結果。着手する人のために残す。

`import[py-int]` は `.pyi` を**優先探索している**（`load_python_interface_module`）。
しかし実測すると、`.pyi` に書いても型検査に反映されないものがある:

| `.pyi` の記述 | 反映される？ |
|---|---|
| `def make(n: int) -> Holder: ...` | ✅ 戻り値型が使われる |
| `class Holder:` | 名前だけ（`function->Holder` として合成） |
| `    n: int`（クラスのメンバー） | ❌ `let s: str = h.n` が通る |
| `VALUE: int`（モジュール変数） | ❌ `pmod.VALUE` は `Any` のまま |

⚠ 抽出しているのは `extract_py_type_stubs` の「トップレベルの `class` 名」と
「トップレベルの `def`」だけ。

⇒ タスク 7.8（外部クラスを `Any` にする）を入れた結果、**スタブの無い Python オブジェクトは
メンバーアクセスが書けなくなった**（降格先の Arrow 型が存在しないため）。
⚠⚠ **これで 9.4 は「改善」ではなく「py 相互運用の前提」になった。** 優先度を上げること。
`.pyi` にクラスメンバーを書けば本物の Arrow 宣言として登録される、という状態を作る。

### 9.5 `compare_bytecode.ps1` が相対パスの `-A` で偽の全差分を出す

```powershell
./scripts/compare_bytecode.ps1 -A target/release/arrow_p61.exe   # ⛔ 全件 "A=1 lines"
```

`Process::Start` は `FileName` を **`WorkingDirectory` ではなく呼び出し側の cwd** で解決する。
⇒ 基準バイナリが見つからず、**249 件中 180 件差分**という嘘の結果になる
（タスク 6.1 で踏んだ。絶対パスで渡し直したら 249/249 一致）。

⇒ スクリプト側で `Resolve-Path` するか、見つからないときに**即座に止める**。
⚠ 「ゲートが緑でないのに緑に見える」の逆で、「**赤でないのに赤に見える**」形。
どちらも同じくらい危険（時間を溶かす）。

##### 対応（2026-09-17）

`-A` / `-B` を **`Test-Path` のあと `Resolve-Path` で絶対パスへ正規化**する処置を
**3 本すべて**（`compare_bytecode` / `compare_outputs` / `compare_import_paths`）に入れた。

⚠ 実際に `Process::Start` を使っているのは `compare_bytecode` だけ（他 2 本は 0 箇所）。
それでも 3 本に入れたのは、**あとで `Process::Start` に変えたときに同じ罠に落ちない**ため。

⚠ `.ps1` は **UTF-8 BOM 付き**。BOM を落とすと PowerShell 5.1 が ANSI と誤読して
日本語コメントが壊れる（`powershell51-ansi-corrupts-utf8-sources` の罠）。編集時は保つこと。

**検証**（相対パスで負の対照を取った）:

| 実行 | 結果 |
|---|---|
| `compare_bytecode.ps1 -A target/release/<同一 exe>`（相対） | **264/264 一致**（修正前は全件差分） |
| 同じことを絶対パスで | 264/264 一致 |
| `compare_outputs.ps1`（相対） | 245/245 一致 |
| `compare_import_paths.ps1`（相対） | 13/13 一致 |
| 存在しないパス | `NOT FOUND` で exit 2 |

### 9.6 `examples/_tmp_demo.txt` が例題実行で書き換わる

`examples/basics/built_in.ar` ほかがファイル I/O の実演でこのファイルを書く。
git に**追跡されている**ので、ゲートを回すたびに `git status` が汚れる。

##### ⚠⚠ 調べたら**例題を 1 件壊していた**（起票時の想定より重い）

追跡していた一時ファイルは **6 件**（`examples/` と `examples/basics/` に
`_tmp_bytes.txt` / `_tmp_demo.txt` / `_tmp_new.txt`）。

⇒ `FileOpenMode.make_and_write` は**既存ファイルがあると失敗する**。
`examples/archived/file_io.ar` は `built_in.ar` と違って事前に `os.remove` しないので、
**追跡された `_tmp_new.txt` が存在するせいで毎回落ちていた**
（`open() make_and_write: file 'examples/_tmp_new.txt' ...`）。
⚠ ゲート対象外（`archived/`）なので誰も気づいていなかった ＝ タスク 9.3 の実例。

##### 対応（2026-09-17）

1. **読む例題を自己完結にした。** `examples/basics/built_in_error.ar` は
   `_tmp_demo.txt` の存在に依存していた（`read` だけで作らない）ので、
   先に `rewrite` で作ってから EOF を踏むように直した。
2. 6 件を **`git rm --cached`** で追跡から外した。
3. `.gitignore` に `examples/**/_tmp_*.txt` を追加した。

**検証**:

| 項目 | 結果 |
|---|---|
| `examples/archived/file_io.ar` | **exit 0 で完走**（⇒ 9.3 の壊れた例題が 1 件減った） |
| `examples/basics/built_in_error.ar` | `EOFError: EOF`（意図どおり） |
| 例題を走らせた後の `git status` | **生成物が出ない**（`??` にも出ない＝ ignore 済み） |
| `scan_examples` / `compare_python_impl` / `type_obligations` | すべて緑 |

### 9.7 非テンプレート名の型引数 `[...]` が黙って捨てられる

##### ⚠⚠ 起票時の診断は**エラーだった**（2026-09-17 に訂正）

最初は「`Optional[T]` が静的に解決されない」と起票し、**タスク 7.6 の前提**とした。
調べ直すと:

| 主張 | 実測 |
|---|---|
| `Optional[T]` が動くべき | **`Optional` は Arrow の構文ではない。** 綴りは **`Option[T]`**（`Token::Option` というキーワード） |
| 静的側に `Option[` の枝が無い | **ある**。`from_ann` が `Union[T, None]` へ解決する |
| `Option[T]` は使えない | **使える**（実測: `Option[int] = None` ✅ / `= 5` ✅ / `= "s"` ⛔） |
| 実行時の `Optional[` 枝と食い違う | `py_type_to_arrow` が **`Optional[T]` → `Option[T]` に正規化**するので、
`Optional[` が型検査へ届く経路は無い |

⇒ **タスク 7.6 に前提は無い。** 「`Option` 以外の `None` を弾く」はそのまま実装できる。

⚠ 誤診の原因: 実行時に `Optional[` の枝があり、エラー文言も
`requires a Union or Optional type` と書いてあったので「`Optional` は使える綴り」だと
思い込んだ。**文言の "Optional" は概念名**で、綴りではなかった。

##### 本当のバグ: `[...]` が黙って捨てられる

```arrow
let x: str[int] = "s"     # ⛔ 通る（`[int]` が捨てられ `str` になる）
let x: Foo[int] = 1       # 'x' is declared 'Foo'（`[int]` が捨てられている）
```

`parse_type_expr` は **`known_templates` に載る名前以外**の `[...]` を読み飛ばす。
⇒ 利用者が書いた型引数が消え、意味の無い注釈（`str[int]`）が通る。
⚠ タスク 8.2（`list[foo]` が素の `list` に落ちる）と**同じ系統**。

##### ⚠⚠ 制約: キャスト位置から同じ関数が呼ばれる

読み飛ばしは**意図的**で、理由がコードに記録されている:

> この関数はキャスト（`expr => Type`）からも呼ばれるので、無条件に厳密パースすると
> `x => list[0]` のような**型でない中身**でパースエラーになる。

⇒ 直すには**注釈位置とキャスト位置を区別する**必要がある（`parse_type_expr` に
「厳密」フラグを足すか、入口を分ける）。呼び出し元は **34 箇所**
（`types.rs` 22 / `stmts/core.rs` 4 / `stmts/functions.rs` 2 / `exprs.rs` 2 /
`classes.rs` 2 / ほか 2）。⚠ 再帰呼び出しが多いのでフラグを伝播させる形になる。

⚠ **タスク 8.2 と一緒にやる方がよい。** どちらも「書いた型引数が捨てられる」で、
片方だけ直すと `list[foo]` と `Foo[int]` で扱いが割れる。

##### 記録（2026-09-18・完了）

##### 直し方: 読み飛ばしを**エラー**にし、テンプレート名は**パース前に全部集める**

`parse_type_expr` の末尾は「`known_templates` に無い名前の `[...]` は読み飛ばす」だった。
これを **`type \`X\` does not take type arguments`** で弾くようにした。

⚠⚠ ただし弾くだけでは**新しい偽陽性**が出る。`known_templates` は
`parse_class_def` が到達した時点で 1 つずつ登録していたので、**宣言より前に書いた注釈**では
テンプレートであっても「知らない名前」になるからだ。実測（修正前）:

```arrow
fn use_it(b: Box[int]) -> int:     # ← `[int]` が消えて `Box` になっていた
    return b.v
class Box[T]: ...
use_it(Box[str]("s"))              # ⛔ 通って "s" を出力していた（基準バイナリで確認）
```

⇒ トークン列を**パース前に 1 度走査**して `class X[...]` / `trait X[...]` を集める
`Parser::scan_template_names` を足した。宣言順に依存しない。
⚠ `trait X[T]` は**そもそも登録されていなかった**（`class` だけ登録していた）。走査で揃えた。

##### 起票時の「制約」は**もう成り立っていなかった**

読み飛ばしの理由はコードにこう書かれていた:

> この関数はキャスト（`expr => Type`）からも呼ばれるので、無条件に厳密パースすると
> `x => list[0]` のような**型でない中身**でパースエラーになる。

⚠ **この例はもう成り立たない。** `list[` / `fixed_list[` / `set[` / `dict[` / `tuple[` /
`type[` / `Result[` は**すでに上で厳密パース**されているので、`x => list[0]` は
読み飛ばしの有無に関わらずエラーになる。
⇒「型名のあとの `[` は型引数」は**すでに全体の前提**で、キャスト結果へ添字を付けたいなら
`(x => T)[0]` と括る（既存の作法）。**34 箇所へのフラグ伝播は不要だった。**

##### 例題に潜んでいた本物のバグを 1 件掘り出した

`examples/interop/js_proc_test.ar`:

```arrow
let parts: List[str] = analysis.splitComma("int, str, bool")
```

Arrow の型は小文字の `list` で、**`List` という型は存在しない**。`[str]` は黙って捨てられ、
`NamedInstance("List")` になっていた（右辺が js 由来の `Any` なので照合も素通り）。
⇒ `list[str]` へ直した。

⚠⚠ **この例題は `scan_examples` の skip 一覧に入っている**（Node.js が要る）。
捕まえたのは **`compare_outputs` だけ**だった。⇒ ゲートを全部走らせる理由がまた 1 つ増えた。

##### ⚠⚠ 退行を出した（2026-09-19 報告 → 2026-09-20 修正）

**パーサに判定させたのがエラーだった。**

```arrow
from tmod import[ar] Box          # tmod.ar に class Box[T]
let b: Box[int] = Box[int](3)     # ⛔ ParseError: type `Box` does not take type arguments
```

`known_templates` は `scan_template_names` が**自分のファイルのトークンだけ**を
走査して作るので、import 先で定義されたテンプレートは載らない。
⇒ **モジュールを跨ぐテンプレート注釈が丸ごと書けなくなっていた。**

⚠ 起票時のコミットメッセージに「import 先のテンプレートもここで弾かれる。
**これは退行ではない**」と書いたが、**エラーだった**。確かに `[...]` は従来も捨てられて
いたが、捨てた結果の `Box` は
[`type_utils.rs`](../src/type_check/type_utils.rs) の
`(GenericInstance{name: a, ..}, NamedInstance(e)) if a == e` のアーム（タスク 2.1）で
**通っていた**。⇒ 「捨てられていたから元から壊れていた」まで確かめずに書いた。

⚠⚠ **パースエラーなのが特に悪い。** プログラムが動かないだけでなく、
VS Code 拡張がそのファイルを**一切解析できなくなる**（hover も診断も出ない）。
⚠ 式の側（`Box[int](3)`）は別経路なので通っており、**注釈だけが落ちる**気づきにくい形だった。

##### なぜゲートが緑だったのか

`crates/arrow-frontend/tests/type_refs.rs` の `skipped_generic_arguments` は
**この変更で落ちていた**。しかし `crates/arrow-frontend` は `Cargo.toml` の
`exclude` でワークスペース外なので、**root の `cargo test` が走らせない**。
⇒ 9.8（release ゲートが `cfg(debug_assertions)` の強制点を見ない）と同じ構造で、
**テストは存在するのに、それを走らせるゲートが無い**状態だった。

##### 直し方: **判定を型検査へ移した**

| 層 | 修正前（9.7） | 修正後 |
|---|---|---|
| パーサ | `known_templates` に無い名前の `[...]` を**エラー**にする | 型引数を**保って** `Base[Args]` を返すだけ |
| `from_ann` | 大文字始まりの名前だけ `GenericInstance` を作る | 小文字も作る（タスク 8.2 と同じ対称化） |
| 型検査 | — | `check_ann_takes_no_type_args` が「その名前は型引数を取れるか」を判定 |

レジストリは import 本体も収集している（`registry/builder.rs` の `Stmt::Import` 分岐）
ので、こちらでは正しく判定できる。
⚠ `registry_incomplete`（タスク 8.5）で守る。import 先を読めていない
VS Code 拡張の wasm では「テンプレートでない」と断定できないため。

⚠ 診断の**順序に意味がある**。`str[int]` は「`str` は型引数を取らない」と言うべきで、
「`str` は存在しない型」ではない（`str` は実在する）。`collect_type_names` は
`GenericInstance` の頭の名前も集めるので、先に 8.5 の実在検査を回すと
**誤解を招く方の診断**が出た（実測）。⇒ 型引数の可否を先に見て、鳴ったら打ち切る。

##### 再発を防ぐ網（2 つとも無かった）

1. `examples/interop/cross_module_template.ar`（新設）… import 先のテンプレートを
   注釈・引数・戻り値に書く。**修正前のビルドで落ちることを確認済み。**
2. `compare_wasm_frontend.ps1` に `crates/arrow-frontend` の単体テストを走らせる段を追加。
   ⚠ `test_build_gate.ps1` は「ワークスペース外なので対象外、あちらは
   `compare_wasm_frontend` が受け持つ」と書いていたが、**実際には受け持っていなかった**。
   その記述を事実にした。

##### 移行コスト: 例題 1 件（上記）

`scan_examples` 既知の TIMEOUT のみ、`force_gate` 0 件（321）、
`compare_bytecode` は**新設した error 例題 1 件だけ**が差分、
`compare_outputs` 251/252（同上）、`compare_import_paths` 13/13、
`compare_wasm_frontend` **322/322**、`type_obligations` 98% 退行なし、
`compare_python_impl` 97/97 clean、`cargo test` 778 passed。

例題: `examples/typing/type_args_not_dropped{,_error}.ar`

### 9.9 テンプレート trait を注釈に書くと照合できない（9.7 で判明・新規起票）

```arrow
trait Holder[T]:
    let v: T

class IntHolder(Holder[int]):
    fn __init__(mut self, v: int) -> None:
        self.v = v

let h: Holder[int] = IntHolder(3)   # ⛔ 'h' is declared 'Holder[int]' but initialized with 'IntHolder'
```

⚠ **9.7 が作った穴ではなく、9.7 が見えるようにした穴。** 従来は注釈が `Holder` に
truncate されていたので（型引数が捨てられていた）trait 適合検査に当たって通っていた。

⚠ 同じファイルで**もう 1 つ前から壊れている**: `field 'v' of class 'IntHolder' is
declared 'T' but got 'int'`（基準バイナリでも同じ）。**テンプレート trait の型引数置換が
そもそも実装されていない**。例題側も自覚しており、
`examples/classes/trait_field_assign_static.ar` に
「具体型引数（`Holder[int]` の `int`）は**基底名だけでは判らない**」と明記してある。

⇒ 2 つは同じ根（trait の型引数が基底名リストからしか来ず、置換表が作られていない）なので
**まとめて扱うこと**。クラス側は同じ問題をタスク A-2 で解決済みなので、その形を trait へ移す。

##### 記録（2026-09-18・完了）

##### 根は 1 つだった: **パーサが型引数を集めてから捨てていた**

`parser/classes.rs` は `class IntBox(Holder[int])` の `["int"]` を
`bases_with_args` として集め、**自動 `__init__` の引数型の解決に使っていた**。
ところが `Stmt::ClassDef` には `bases: Vec<String>`（名前だけ）しか載せておらず、
**型引数はそこで消えていた**。⇒ 型検査は最初から情報を持っていなかった。

⇒ `Stmt::ClassDef` に **`base_args: Vec<Vec<String>>`**（`bases` と同じ順序）を足し、
レジストリが `クラス → 基底 → 型引数` を持つようにした。これで 2 症状が両方消える:

| 症状 | 直し方 |
|---|---|
| `field 'v' of class 'IntHolder' is declared 'T' but got 'int'` | `declared_field_type` が trait のフィールド型を読むときに **`T` → 具体型へ置換**する（`subst_trait_params`） |
| `'h' is declared 'Holder[int]' but initialized with 'IntHolder'` | `type_matches_exact` に **期待型が `GenericInstance` のアーム**を足し、クラスが渡した型引数と照合する（`base_args_match`） |

##### AST を変える判断

`bases` を `Vec<TraitRef>` に変える案もあったが、`Stmt::ClassDef` の出現は **53 箇所**で、
`bases` を**読む**側（継承判定・実行時のフィールド索引）が大半だった。
⇒ **追加フィールドにした**（既存の読み手は無変更）。構築地点 6 箇所と
網羅パターン 3 箇所だけが追従で、rustc が全部指してくれる。

⚠ 並行ベクタなので `ast.rs` に「**`bases` と同じ順序・同じ長さ**」を不変条件として明記した。
⚠ テンプレート実体化（`interpreter/templates.rs`）では **`base_args` も置換する**。
`class Outer[T](Holder[T])` を `Outer[int]` として実体化したら基底は `Holder[int]`。
⚠ 実行時（`exec_class_def`）と `parse_ar`（`ast_value.rs`）は `base_args: _` で受ける。
前者はフィールド索引を名前だけで決めるため、後者はメタ関数から見える API を
静的検査の内部事情で膨らませないため。

##### 「書かなかった」を不一致に倒さない

`class C(Holder)`（型引数なし）と非テンプレート trait は**照合しない**で通す。
書かなかったことを不一致にすると、型引数を省いた既存のコードを一律に弾く。
⇒ 取りこぼす代わりに誤検出を出さない（`ffi_boundary` の「保守的側」と同じ方針）。

##### ⚠ エラー例題が「偶然正しかった」ことに注意

`trait_template_args_error.ar`（`Holder[str]` に `IntBox` を入れる）は
**9.9 より前も同じエラーで落ちていた**。ただし理由が違う:

| 時期 | 挙動 |
|---|---|
| 9.7 より前 | 注釈の `[str]` がパーサで捨てられ `Holder` になり、**通っていた** |
| 9.7 〜 9.9 | `Holder[str]` は残るが `GenericInstance` を受けるアームが無く、**`Trait[Args]` を一律に弾いていた**（正常系の `Holder[int]` も落ちていた） |
| 9.9 以降 | クラスが渡した型引数と照合。`Holder[int]` は通り `Holder[str]` だけ弾く |

⇒ **エラー例題だけでは直ったことを示せない。** 正常系（`trait_template_args.ar`）が
基準バイナリで落ちることが証拠になる（`compare_bytecode` / `compare_outputs` で確認）。

##### 既存例題の「見送る」記述を撤回した

`examples/classes/trait_field_assign_static.ar` と `trait_conformance.ar` は
「具体型引数は基底名だけでは判らないので照合を見送る」と明記していた。
⇒ 判るようになったので記述を更新し、`trait_field_assign_static.ar` には
`let h: Holder[int] = b` を足して**注釈としても書けること**を示した。

##### ゲート

`cargo test` 782 passed ／ `scan_examples` 既知の TIMEOUT のみ ／ `force_gate` 0 件（322）／
`compare_bytecode` 負の対照 **274/274**・8.5 基準比は**触った 2 例題だけ**／
`compare_outputs` 253/255（同上）／ `compare_import_paths` 13/13 ／
`compare_python_impl` 96/96 clean ／ `compare_wasm_frontend` **325/325 INVENTED 0** ／
`type_obligations` 98% 退行なし ／ `stale_doc_refs` OK。

例題: `examples/classes/trait_template_args{,_error}.ar`

### 9.8 `cargo test`（debug ビルド）が 73 コミットにわたりビルド不能だった 【✅ 完了 2026-09-17】

```
error[E0004]: non-exhaustive patterns: `&Op::CoerceFloat` not covered
   --> src/vm/compiler/mod.rs:424:15
```

`storage_operands`（#86・2026-08-26 導入）は **`_` を書かない網羅 match** にして
「op を足したらここで止まる」ことを仕掛けにしていた。ところが 2026-09-08 の
`Op::CoerceFloat` 追加（`15aa677`）でここへの追記が漏れた。

**なぜ 73 コミットも気づかれなかったか**がこの件の本体:

- `storage_operands` は `#[cfg(debug_assertions)]`。⇒ **release ビルドでは存在しない**。
- `scripts/*.ps1` のゲートは**すべて `target/release` を見る**。
- ⇒ コンパイルできないのに **ゲートは全部緑になる**。この間、`cargo test` は
  一行も走っていなかった（実測: 修正を一時的に戻すと exit 101、戻す前は 778 passed）。

⇒ 修正は **`| Op::CoerceFloat` を「記憶域なし」の群へ 1 行足すだけ**（単位バリアントで
オペランドを持たない）。併せて **この仕掛けが release では発火しないこと**を
doc コメントに明記した（次に op を足す人への申し送り）。

⚠⚠ **学び**: 「網羅 match で止める」仕掛けは、**そのビルドが定期的に走っていて初めて網になる**。
`cfg(debug_assertions)` の下に置くなら、**debug ビルドを走らせる手順が必須**。
⇒ CLAUDE.md のゲート表は release 前提なので、**`cargo test` を毎回走らせる**ことでしかここは守れない。

---

### 順序

~~`9.5`~~ → ~~`9.6`~~ → `9.3` → `9.1` → `9.2` → **`9.4`** → `9.7`

⚠ `9.7` は **7.6 の前提ではなかった**（誤診・上記）。タスク 8.2 と**同じ系統**なので
フェーズ 8 と合わせて実施する方がよい。
⚠ `9.4` は **7.8 の帰結で py 相互運用の前提**になったので優先度を上げた。

⚠ `9.5` / `9.6` は**作業の足場**（ゲートの信頼性と作業ツリーの清潔さ）なので先に直す。
⚠ `9.2` は仕様判断が要るので、判断が出るまで着手しない。
⚠ `9.4` は**タスク 7.8 の後**（7.8 で「`.pyi` がないと `Any`」が確定してから）。

---

## §12 フェーズ 10 — テンプレートの特例扱いをやめる（起票 2026-09-19）

⚠ 採番は `.claude/rules/regulations.md` の規則に従い **`10-1` 形式**（フェーズ-タスク）。

### 発端

利用者の報告「テンプレートクラスのメソッド引数が型を捕まえていない」。実測すると
**報告より範囲が広かった**。

```arrow
class Box[T]:
    mut v: T
    fn __init__(mut self, v: T) -> None:
        self.v = v
    fn tag(mut self, n: int) -> None:     # ← 型変数ですらない具体型
        print(n)

mut b = Box[int](1)
b.tag("wrong")        # ⛔ 通って "wrong" を出力する
```

### 根本原因: **型検査だけがテンプレートを具体化していない**

| 層 | テンプレートクラスの扱い |
|---|---|
| **実行時**（`interpreter/templates.rs`） | `subst_stmts(&tmpl.body, &type_map)` で **`T` を `int` に置換した具体的な `ClassDef` を作り**、`build_template_class` で普通のクラスにする。`(テンプレート, 型引数)` でメモ化 |
| **型検査** | 具体化せず `GenericInstance { name, args }` を持ち回り、**使用地点ごとに** `class_and_subst` で置換表を作り直す |

⇒ 型検査側は「テンプレートを特例として扱い続ける」設計で、`NamedInstance` を扱う
**すべての地点が `GenericInstance` も覚えていなければならない**。
実測: `src/type_check/` の `GenericInstance` 出現は **29 箇所 / 7 ファイル**。

**今回のバグは、そのうち 1 箇所が忘れたもの**:

```rust
// call_check.rs — メソッド呼び出しのレシーバからクラス名を取り出す
InferredType::NamedInstance(cls) => Some(cls.clone()),
InferredType::TypeValOf(inner) => { … }
_ => None,          // ← GenericInstance{Box,[int]} がここへ落ちる
```

`None` になると `method_call_info` が `None` になり、**メソッド呼び出しの検査ブロックが
丸ごと skip される**。

### 実測した被害（テンプレートクラス）

| 検査 | 非テンプレート | テンプレート |
|---|---|---|
| コンストラクタ引数 | ✅ | ✅ **別経路**（`check_template_call_args`）を通るため |
| メソッド引数（型変数 `T`） | — | ⛔ |
| メソッド引数（**具体型 `int`**） | ✅ | ⛔ |
| メソッド戻り値型 | ✅ | ⛔（`let s: str = b.get()` が通る） |
| メンバー存在検査（7.5） | ✅ | ⛔ |
| アクセス制御・`static` メソッド誤用 | ✅ | ⛔ |

⇒ コンストラクタだけ通るのは**そこが唯一の別経路**だから。

### テンプレート**関数**は無事（実測）

```
fn ident[T](let x: T) -> T   ident[int]("wrong")   → ⛔ 静的エラー ✅
fn tagged[T](x: T, n: int)   tagged[int](1,"x")    → ⛔ 静的エラー ✅
let s: str = ident[int](1)                          → ⛔ 静的エラー ✅
```

関数は `check_template_call_args` が**型引数で置換してから**照合しているため。
⇒ **クラスのメソッドだけが取り残されている。**

### ⚠⚠ ただし `gen` に**別の退行**を見つけた（タスク 8.5 で私が入れたもの）

```arrow
gen take[T](let xs: list[T], let n: int) -> T:
    …
```
```
StaticTypeError  parameter `xs` of gen `take` is annotated 'list[T]' but 'T' is not a known type
```

`Stmt::GenDef` は `template_params` を**持っている**のに、`check_stmt` の分岐が `..` で
捨てており、`check_gen_def` は受け取っていない ⇒ 型変数がスコープに入らない。
タスク 8.5 で「`gen` には型変数の投入が無いので、ここで検査してよい」と書いたのは
**誤った推論**だった（「投入コードが無い」＝「投入が不要」ではなく、**投入が漏れていた**）。

⚠⚠ **例題に `gen f[T]` が 1 本も無いため、全ゲートが緑のまま通った。**
`syntax_cov.ps1` が拾うべき「例題が一度も書いていない構文」そのもの。

### 方針: **具体化して普通のクラスとして検査する**

Arrow には**暗黙の実体化が無い**（型引数なしの呼び出しは `TemplateMissingTypeArgs`）。
⇒ **必要な実体化の集合はソース上に静的に列挙できる**。チェック時モノモーフィゼーションが
成立する条件がそろっている。

### タスク

| # | 内容 | 依存 | 規模 |
|---|---|---|---|
| **10-1** | テンプレート `gen` の型変数がスコープに入らない（**8.5 の退行**） | なし | 小 |
| **10-2** | 置換ロジック（`subst_stmts` 群）を型検査から使えるようにする | なし | 小 |
| **10-3** | 実体化パスを足し、`Box[int]` を**普通のクラスとして**レジストリへ登録する | 10-2 | 大 |
| ~~**10-4**~~ | ~~`GenericInstance` の特例 29 箇所を撤去する~~ **完了（2026-09-27）** | 10-3 | 中 |
| ~~**10-5**~~ | ~~テンプレートの網（例題とゲート）を張る~~ **完了（2026-09-27）** | 10-1 / 10-3 | 中 |
| ~~**10-6**~~ | ~~private メソッドを外から呼べる（重さ: 高）~~ **完了（2026-09-27）** | なし | 小 |
| ~~**10-7**~~ | ~~型注釈が守られない（ジェネレータの要素）（重さ: 高）~~ **完了（2026-09-27）** | なし | 中 |
| ~~**10-8**~~ | ~~型検査がクラスを名前だけで引く（モジュールの同名クラスと混ざる）（重さ: 中）~~ **完了（2026-09-28）** | なし | 大 |
| ~~**10-9**~~ | ~~具体化を値として使えない（静的メソッド・`static mut`）（重さ: 中）~~ **完了（2026-09-28）** | なし | 中 |
| ~~**10-10**~~ | ~~`x is Stack[int]` が構文エラー（重さ: 低）~~ **完了（2026-09-27）** | なし | 小 |
| ~~**10-11**~~ | ~~モジュールの `mut` 変数の変更が `m.x` に映らない（重さ: 中）~~ **完了（2026-09-28）** | なし | 中 |
| ~~**10-12**~~ | ~~未定義の名前を静的に検査しない（重さ: 中）~~ **完了（2026-09-28）** | なし | 中 |
| ~~**10-13**~~ | ~~演算子オーバーロードの被演算子の型を静的に検査しない（重さ: 中）~~ **完了（2026-09-27）** | なし | 中 |
| ~~**10-14**~~ | ~~`int` などの属性アクセスを静的に検査しない（重さ: 中）~~ **完了（2026-09-28）** | なし | 小 |
| ~~**10-15**~~ | ~~`freeze` した変数への `mut self` メソッド呼び出しを静的に検査しない（重さ: 低）~~ **完了（2026-09-27）** | なし | 小 |
| ~~**10-16**~~ | ~~関数・ブロックの中のクラス定義・`import` が内部エラー（`VmForceError`）（重さ: 中）~~ **完了（2026-09-29）** | なし | 中 |
| ~~**10-17**~~ | ~~エラーの位置が出ない（重さ: 中）~~ **完了（2026-09-29）** | なし | 大 |
| ~~**10-18**~~ | ~~Python のクラス本体の中のクラス（`class Outer: class Inner:`）が変換で黙って消える（重さ: 低）~~ **完了（2026-09-29）** | なし | 小 |
| ~~**10-19**~~ | ~~組み込みの例外をまとめて捕まえる手段が無い（`except Exception` が `RuntimeError` などを捕まえない）（重さ: 中・要判断）~~ **完了（2026-09-30）** | なし | 小 |

⚠ 10-1 を先頭に置くのは**退行だから**（他タスクの前提ではない）。

#### 10-1 テンプレート `gen` の型変数がスコープに入らない

**完了（2026-09-26・メタ関数の設計書の 2-13 として実施）**: `check_gen_def` に `template_params` を渡し、注釈の検査より前に積む。例題 `typing/template_gen.ar` を足した（`gen f[T]` の例題がそれまで 1 本も無かった）。

`check_stmt` の `Stmt::GenDef` 分岐が `template_params` を `..` で捨てている。
`check_fn_def` は受け取って `push_type_params` しているので**非対称**。

⇒ `check_gen_def` に `template_params` を渡し、`check_fn_def` と**同じ位置**
（注釈検査の前）で積む。8.5 のコメント（「`gen` には型変数の投入が無い」）も直す。

⚠ 例題が 1 本も無いので、**`gen f[T]` の例題を足すこと**（10-5 の一部を先取りする）。
足さないと同じ壊し方が何度でもできる。

#### 10-2 置換ロジックを型検査から使えるようにする

**完了（2026-09-25・メタ関数の設計書の 2-7 として実施）**: `subst_*` を `src/template_subst.rs` へ移し `pub(crate)` にした（中身は変えていない。A/B でバイトコード・出力とも一致）。⚠ `subst_type` は注釈が型変数そのもの（`T`）のときしか置換しない —— `list[T]` の中は残る。10-3 / 2-8 で直す。

`subst_stmts` / `subst_stmt` / `subst_params` / `subst_type` / `subst_expr`
（`src/interpreter/templates.rs`）は **`&self` を取らない純粋な AST→AST 変換**だが、
モジュール私有になっている。

⇒ `pub(crate)` にして型検査からも呼べるようにする。
⚠⚠ **実行時と型検査で同じ置換を使うことが要点。** 別実装を書くと
「実行時は通るのに型検査が落ちる（逆も）」が構造的に発生する
（この campaign で何度も踏んだ「同じ問いに 2 つの実装」）。

⚠ 置き場所は要検討。`interpreter/` に型検査が依存するのが嫌なら、
`src/template_subst.rs` のような中立な場所へ移して両方から使う。

#### 10-3 実体化パスを足してレジストリへ登録する

**完了（2026-09-26・メタ関数の設計書の 2-8 / 2-13）**: 展開器が具体化ごとに普通の宣言 `Box[int]` を置き、型検査はそれを**普通のクラスとして**登録・検査する。レジストリの `instance_class`（型の表示形 → 具体クラス名）で、`GenericInstance` から具体クラスを引く。エディタも単相化だけは行う（`meta_expand::monomorphize`）。⚠ 型の表現は `GenericInstance` のまま（`from_ann("Box[int]")` も `self` も同じ形）—— 10-4 で特例を撤去するなら、`GenericInstance` を具体クラスへ寄せる形になる。

レジストリ構築の後に**実体化パス**を足す:

1. ソース中の `Name[args]` を集める（型注釈と `Expr::TemplateInstantiate` の両方）
2. `Name` が既知テンプレートなら `subst_stmts` で具体化した `ClassDef` を作り、
   **`"Box[int]"` という名前で普通のクラスとして**レジストリへ登録する
3. `Box[Box[int]]` があるので**不動点まで回す**（visited と深さ上限を持つこと）

そのうえで `from_ann("Box[int]")` が `NamedInstance("Box[int]")` を返すようにする。

⚠ 実行時のメモ化キーは `(テンプレート, 型引数)`。**型検査側も同じ粒度**にすること
（同じ型引数なら同じ型、という実行時の性質と揃える）。
⚠ 制約（`class Box[T: Printable]`）の検証は実行時が `check_template_constraints` で
行っている。実体化パスでも同じ判断をするか、静的には見送るかを決めること。

#### 10-4 `GenericInstance` の特例を撤去する

**完了（2026-09-27）**: 手順どおり**先に測ってから外した**。

1. **計測**: 型検査がテンプレートの宣言を型引数で置き換えて読む経路（`class_and_subst` の置換表・`template_call_result_type` / `check_template_call_args` の置換）へ、単相化した具体クラスが無いまま来る形を全例題で数えた（一時的な計測・型検査の後で止めて実行はしない）。来ていたのは ①**型注釈にしか現れない具体化**（`fn take(let b: Box[int])`・展開器は式の中の具体化しか拾っていなかった）②**trait のテンプレート**（`trait Holder[T]`・単相化の対象外）③テンプレートの本体の中（`Box[T]`・型変数のまま）の 3 種類だけ（`gen` の具体化は置換と無関係・`dict[..]` / `Signal[..]` は組み込み）。
2. **①を塞ぐ**: 展開器が**型注釈の中の具体化も**単相化する。注釈の置き場所は別に数え上げず、置換（`subst_stmt`）の走査を空の置換表で回して集める（`template_subst::annotations_of`・置き場所の網羅は 2-8 で直してある）。⚠ `import` の本体へは降りない（降りるとモジュールのテンプレートの宣言の中の `Box[V]` を具体化してしまった・実測）。
3. **置換の特例を外す**: テンプレートの呼び出し（`Box[int](..)` / `ident[int](..)`）の引数と結果の型は、**単相化した宣言のシグネチャ**で読む（置換しない）。`class_and_subst` で型引数を置き換えて読むのは **trait のテンプレートだけ**。テンプレートの本体の中（型変数のまま）は、型変数を `Unresolved`（何でも受ける）として読む（具体化した本体は 2-13 で別に検査される）。
4. **確かめる**: 「具体的な型引数のクラスの具体化に、単相化した具体クラスが無い」を `debug_assert!` にし（エディタで import を読めていないときを除く）、デバッグビルドで全例題の型検査を通して**1 度も鳴らない**ことを確かめた。

⚠ **残した `GenericInstance`**（特例ではないもの）: 型の表現そのもの（`types.rs`）・型の中を辿る再帰（`mentions_type_param` / `resolve_protocols` / 置換）・「クラスのような型か」の判定（演算子・`new_type`・キャスト）・trait のテンプレートの照合（`Holder[int]` を注釈に書いた形・trait は単相化しない）・メソッド呼び出しのレシーバと `class_and_subst` で具体クラスを引く所（`instance_class`）。
⚠ 残る置換（`subst_type_params`）は trait のテンプレートと、本体の中の型変数を `Unresolved` へ写す表だけ。
⚠ 型注釈の中の具体化も作るので、注釈の型引数の数違い（`let b: Box[int, int] = ..`）は**展開時の** `TemplateError` になった（型義務 K13）。展開時の `TemplateError` は実行時のものと文面が同じなので、`type_obligations.ps1` は CLI に `AR_EXPANSION_MARK` を渡して「展開で止まった（実行の前）」を `STATIC` と数える。

10-3 が入れば `GenericInstance` は使用地点に現れなくなるので、
**29 箇所（7 ファイル）の特例を消す**:

```
type_utils.rs 6 / infer.rs 6 / stmt/check.rs 5 / types.rs 4 /
call_check.rs 4 / binop.rs 3 / registry/builder.rs 1
```

⚠ `class_and_subst` / `subst_type_params` / `template_call_result_type` /
`check_template_call_args` が役目を終えるか、役割が変わる。
⚠⚠ **一度に全部消さないこと。** 10-3 の後に `GenericInstance` が本当に到達しなくなったかを
`debug_assert!` か計測で確かめてから外す（8.4 の「到達しない枝」の棚卸しと同じ手順）。

#### 10-5 テンプレートの網を張る

**完了（2026-09-27）**: 残りの 2 つを済ませた。①`type_obligations` に**テンプレートの検体 8 件**（K16〜K23: メソッドの引数・戻り値・具体化した本体のフィールド代入・型注釈にしか現れない具体化・テンプレート関数の結果型・protocol 適合・`gen` の yield・制約付きテンプレート）を足した。全件 `STATIC`。②`syntax_cov.ps1` を走らせ、テンプレートの具体化（`TemplateInstantiate`）が**入れ子の関数（NESTED-GAP）・クラスの本体・モジュールの最上位・非同期タスクの本体**に一度も書かれていないことを見つけて、例題 `typing/template_contexts.ar` / `_error.ar` で埋めた（どれも今回の名前空間の分離・D36・ワーカーの登録の組み直しが関わる場所）。

**一部完了（2026-09-26）**: `template_method_error.ar`（メソッド引数・戻り値・具体化した本体）と `template_gen.ar`（`gen f[T]`）を足した。`template_type_param_error.ar` に具体化した本体のエラー（Section 3 / 4）を足した。（メタ関数の設計書の 2-14 / 2-15 で）`template_constrained_error.ar`（制約付き・宣言より前の具体化・protocol 不適合）・`template_protocol.ar`・`template_module.ar` / `template_module_error.ar`（`import` したテンプレート）を足した。**残り**: `type_obligations` の検体の登録・`syntax_cov` のテンプレート関連 `NESTED-GAP` の洗い出し。

⚠⚠ **このバグ群が長く残ったのは例題が無かったから。** 直す前に網を張る。

| 足すもの | 理由 |
|---|---|
| `gen f[T]` の例題（正常系＋`_error`） | **1 本も無い**（10-1 の再発防止） |
| テンプレートクラスの**メソッド呼び出し**の例題（正常系＋`_error`） | 引数・戻り値・メンバー存在の 3 経路 |
| `type_obligations` の検体 | テンプレートのメソッド引数・戻り値を義務として登録する |

⚠ `syntax_cov.ps1` を走らせて、テンプレート関連の `NESTED-GAP` を洗い出すこと。

#### 10-6〜10-17 について（起票 2026-09-26・フェーズ10 へ移した 2026-09-27）

- 発見経緯: テンプレートの型検査（メタ関数の設計書 2-13〜2-15）と、`import` の名前空間の分離を
  進める途中で見つけたもの。⚠ **テンプレートに限らない**ものも含む（起票先はあなたの指示でこのフェーズ）。
- 検証: 2026-09-26 時点の `master` をリリースビルドして実測。各節の「再現」は、そのまま `.ar` に
  貼って走る最小形（モジュールを使うものはファイル名を添えてある）。「現状」はその出力。
- ⚠ 同じ調査で見つけて**直したもの**（ここには載せない）: `import m` がモジュールの名前を呼び出し側の
  大域へ流し込んでいた（名前空間の侵食・`4efdeac`）／モジュールの最上位で呼んだメソッドがそのモジュールの
  関数を引けなかった／非同期タスクの中で呼んだ関数が自分の大域を引けなかった。
- 互いに依存しないので、どれからでも着手できる。

#### 10-6 private メソッドを外から呼べる

再現:
```
class Account:
    mut balance: int

    fn deposit(mut self, let n: int) -> None:
        self.audit(n)
        self.balance += n

    private:
    fn audit(self, let n: int) -> None:
        print("audit", n)

mut a = Account(0)
a.audit(5)
```
現状: `audit 5` と出力して完走する（静的にも実行時にも止まらない）。
期待: クラスの外からの `a.audit(5)` は、静的エラー（少なくとも実行時エラー）。

⚠ private の**フィールド**は静的に止まる（同じクラスの `private:` の下に `mut secret: int` を置いて
`a.secret` と書くと `'secret' is private and cannot be accessed outside 'Account'`）。メソッドだけ抜けている。

**完了（2026-09-27）**:

1. **静的**: `check_member_access_static` が先頭で「フィールドでなければ見ない」と返していたのを外した
   （アクセス指定はフィールドもメソッドも同じ表 `member_access` にあり、無いものは public）。
   クラス経由の呼び出し（`Account.start()`・静的メソッド）も見る。値として読む `a.audit` も同じ規則。
2. **実行時**: メソッド呼び出しの唯一の入口 `call_instance_method_evaled` と、クラス経由の
   `eval_class_method` にアクセス検査を足した（属性として読む形はもともと見ていた）。method IC には
   フィールドと同じくアクセスレベルを焼き、**命中でも検査を飛ばさない**。gen メソッドも止まる。
3. **実行時の「クラスの中」を字句に揃えた**（2 を入れると退行になるので同時に直した）。実行時は
   「今走っているインスタンスメソッドの `self` のクラス」だけを中と見ていたので、型検査が通す次の場所が
   実行時に `AccessError` になっていた（**フィールドでは以前から**・実測）:
   - メソッドの中の入れ子の関数・入れ子の `gen` → 作ったときのクラスを `FnValue::owner_class` /
     `GeneratorFnValue::owner_class` に持ち、呼ぶとその文脈で走る（外へ返してから呼んでも同じ）。
   - 静的メソッド・クラスメソッドの中 → クラス経由で呼ぶ間、そのクラスを文脈にする
     （`Interpreter::class_call_ctx`・呼ばれた関数が入口で取り去る）。
   - メソッドの中で出した非同期タスクの本体 → タスクへ文脈（クラスの深い複製）を送る。
     ⚠ 以前はここで落ちたタスクの結果が**黙って `None`** になっていた。
4. **既存の例題・テストがエラーに頼っていた**: `private:` の下に公開のつもりのメソッドを並べていた
   （`public:` の書き忘れ）ものが 4 件（`classes/attr_access_paths.ar` / `classes/class_trait.ar` /
   テスト 2 本）。`public:` を足した。
5. 網: 例題 `classes/private_method.ar` / `_error.ar`、型検査のテスト 7 本（`type_check_tests/access.rs`）、
   実行時のテスト 12 本（`interpreter/tests/classes.rs`・IC 命中の経路を含む）。
6. 計測（`ab_bench`・直前のコミット比・両順序で各 7 回）: 最初の形は呼び出しの多い例題で 2〜3% 遅かった。
   非公開のメソッドを持たないクラスでは表を引かない／公開なら検査を呼ばない、に絞って雑音の範囲
   （`bench_method_call` −0.2%/+1.2%・`bench_method_body` ±0.6%・`bench_closure` ±1.5%）に収めた。

⚠ 残した緩さ: 静的メソッドを**値として取り出して**（`let f = Account.peek`）から呼ぶと、クラスの文脈は
付かない（`class_call_ctx` はクラス経由の呼び出しだけが置く）。型検査は通すので、中で private に触ると
実行時に `AccessError` になる。テスト `test_private_method_ic_hit_still_checks` はこの形で IC 命中の検査を見ている。

#### 10-7 型注釈が守られない（ジェネレータの要素）

再現:
```
gen each(let items: list[int]) -> int:
    for x in items:
        yield x

for s in each([1, 2]):
    let z: str = s
    print(z)
```
現状: `1` と `2` を出力して完走する。`str` と注釈した `z` に `int` が入っている。
期待: `let z: str = s` は静的エラー（`s` は `int`）。

⚠ 原因の見当: ジェネレータの呼び出し結果の型が `for` の変数へ伝わらず、`s` の型が分からないまま
（検査されない）。さらに実行時も注釈を確かめていない。

**完了（2026-09-27）**:

1. **原因**: `gen` の名前は `Unresolved` で宣言され、シグネチャもレジストリに登録されていなかった
   （`fn` だけが `fn_sigs` に入っていた）。呼び出しの結果に型が無いので `for` の変数も `Unresolved`
   （何でも受ける）になっていた。**引数も検査されていなかった**。`gen` メソッドは結果を素の
   `generator` にしていて要素型を捨てていた。
2. **修正**: `gen` を関数と同じく登録し（入れ子も）、名前を関数値としての型で宣言する。呼び出しの
   結果は**産出型ではなくジェネレータ** `generator[T]`（既存の `IteratorOf`・`enumerate` / `zip` と同じ）。
   `gen` メソッドも同じ。`g.next()` は要素、`g.close()` は `None`。
3. **注釈 `generator[T]`**: 結果に要素型が付いたので、受ける側にも書けるようにした（型検査の `from_ann` と
   実行時の注釈の表 `primitive_ann_matches`）。要素型を書かない `generator` はどの `generator[T]` も受ける
   （例題が 9 箇所で使う形）。`generator[T]` どうしは要素型で比べる（取り出すだけなので共変）。
   ⚠ 以前は `enumerate(..)` の結果（`generator[tuple[..]]`）を `generator` と注釈した変数・戻り値・仮引数へ
   渡せなかった（偽のエラー・実測）。これも直った。
4. 型を辿る関数（名前の実在検査・trait の型変数・protocol の解決）が `IteratorOf` の内側も見るようにした
   （`generator[Nope]` を未知の型として報告する・`generator[Named]` に適合クラスの列を渡せる）。
5. **実行時は変えていない**: この形は型検査で止まるようになったので、実行時の検査は足していない。
6. 網: 例題 `typing/gen_element_type.ar` / `_error.ar`、型検査のテスト 11 本
   （`type_check_tests/generators.rs`・下の 7 の 3 本は別）、実行時のテスト 1 本（`generator[int]` の仮引数）、
   `type_obligations` の検体 K24（`gen` の要素）・K25（`gen` メソッドの要素）。どちらも以前は NONE。
7. **`gen` メソッドの本体の `self`**（同じ調査で見つけた・同じ種類の穴）: `check_gen_def` は仮引数の型を注釈から
   取るだけで、`self` が `Unresolved`（何でも受ける）になっていた。本体の `let s: str = self.n` も、存在しない
   `self.nope` も静的に止まらなかった（後者は実行時の `AttributeError`・実測）。仮引数を `fn` と同じ
   `declare_param` で宣言し、既定値の検査も同じく行う。型検査のテスト 3 本。
8. `compare_bytecode`（10-6 のコミット比）: 既存の 5 例題（`control_flow` / `functions` / `generator_lazy` /
   `recursion_limit` / `gen_method`・非決定の `module_async_body` は除く）で `BIN` が `IBIN`
   （int に特化した演算）に変わった。`gen` の要素に型が付いたため。特化した演算は値が int でなければ
   一般の経路へ戻る（注釈は意味論の根拠ではない）ので、出力は新しい 2 例題を除いて同一（`compare_outputs`）。

#### 10-8 型検査がクラスを名前だけで引く（モジュールの同名クラスと混ざる）

モジュール `tags.ar`:
```
class Tag:
    mut v: int
    fn who(self) -> int:
        return 1
```
メイン:
```
import tags as t

class Tag:
    mut v: int
    fn who(self) -> str:
        return "main"

let a: str = Tag(1).who()
let b: int = t.Tag(1).who()
print(a, b)
```
現状: `'b' is declared 'int' but initialized with 'str'` という**偽の**静的エラーで止まる。
期待: 通って `main 1` を出す（実行時は正しく区別している）。

⚠ 原因: 型検査のレジストリがクラス・関数を**素の名前だけ**で集めている
（`import` の本体の宣言も同じ表に入る）。実行時の名前空間の分離（2026-09-26）の静的な側の対応オブジェクト。
テンプレートの具体化（`t.Box[int]` とメインの `Box[int]`）も同じ理由で混ざる。

**完了（2026-09-28）**: 方針（利用者の判断）: **モジュールの型はモジュール名の名前空間で定義する**
（`tags.ar` のクラスは `tags.Tag`。同名のモジュールを 2 回 import しない限り衝突しない）。

1. **レジストリ**: Arrow のモジュールの本体は、宣言を修飾名にした**写し**を収集パスに読ませる
   （`builder::qualify_module_body`）。最上位の宣言（`class` / `trait` / `protocol` / `enum` / `new_type` /
   `fn` / `gen`・具体化の `Box[int]`）を `tags.X` にし、本体の型注釈の中の名前も同じ表で置き換える（テンプレートの
   置換と同じ走査）。登録箇所を 1 つずつ書き換えずに、シグネチャ・フィールドの型まで修飾名で入る。
   ⚠ 外部言語（py / cs / cpp …）のモジュールは従来どおり素の名前。
2. **名前の文脈**（`TypeRegistry::name_scopes`）: 素の名前・別名から修飾名への表を、メインとモジュールごとに持つ
   （モジュールの中の素の `Tag` → `tags.Tag`、`from tags import Tag` した `Tag` → `tags.Tag`、`import tags as t`
   の `t.Tag` → `tags.Tag`）。レジストリのゲッターはすべて今の文脈で引き直す（`resolve`）。型検査はモジュールの
   本体を検査する間だけ文脈を切り替える（`annotate_module_body` / `module_member_types`）。
3. **型の比較**: `resolve_protocols`（`types_compatible` の入口で両辺に掛かる）で名前を修飾名へ引き直してから
   比べる。名前空間のメンバーの型（`t.Tag` / `t.make`）は修飾名にして外へ出す（`canon_type`）。Arrow の
   モジュールの関数の型はレジストリのシグネチャから取る（以前は戻り値の型をプリミティブしか読んでおらず、
   `t.make()` の結果の型が「分からない」だった）。`enum` も名前空間に出す。`t.f(..)` の呼び出しは修飾名で引く
   （以前は素の `f` で引いていた）。
4. **構文**: 型注釈に `t.Tag` / `a.b.Tag` / `t.Box[int]` を書ける（以前は `.` で ParseError）。`is t.Tag` /
   `match` の `is t.Tag:` / `mustbe t.Tag` も。`from_ann` は `.` で区切った名前をクラス名として読む
   （以前は `np.ndarray` のような名前を「分からない」にしていた）。
5. **実行時**: モジュールで定義したクラスはモジュールの名前（`ClassValue::module_name`）を持ち、`value_is_type` が
   `tags.Tag` とも突き合わせる（型検査が付けた実行時の検査にも修飾名が来る）。書いたとおりの別名（`t.Tag`）は
   名前空間を引いて同じクラスか見る。表示名（`Tag`）は変えない。
6. 付随して塞がった穴: 10-12 で残した「`import m` だけで修飾なしのモジュールの名前（`scaled(2)`）」が静的エラーに
   なった（`basics/import_namespace_error.ar` の期待を実行時の NameError から静的エラーへ直した）。
7. ⚠ 注意: VM が「Arrow のインスタンスか」を見る集合（`arrow_class_names`）には修飾名と素の名前の両方を載せる。
   モジュールの本体を検査して付けた注釈には素の名前の型が残ることがあるので（以前と同じ判断になる）。
8. 網: 例題 `basics/module_types.ar` / `_error.ar`（モジュール `namespace_modules/tags.ar` / `labels.ar`）、
   パーサのテスト 1 本、型検査のテスト 4 本（`type_check_tests/modules.rs`）、実行時のテスト 1 本。

#### 10-9 具体化を値として使えない（静的メソッド・`static mut`）

再現 1:
```
class Stack[T]:
    mut items: list[T]
    static fn empty() -> Stack[T]:
        return Stack[T]([])

let s = Stack[int].empty()
```
現状: 実行時に `TypeError: 'template' object is not subscriptable`。

再現 2:
```
class Counter[T]:
    static mut n: int = 0
    mut v: T
    fn bump(self) -> None:
        Counter[T].n += 1

let a = Counter[int](1)
a.bump()
```
現状: 実行時に `NameError: 'T' is not defined`。
期待: どちらも動く（`Stack[int]` は単相化したクラスそのもの）。

⚠ 原因: パーサは `]` の直後が `(` のときだけ具体化として読み、それ以外は添字（`Stack` の `int` 番目）
として読む。実行時の具体化は廃止した（D36・2026-09-26）ので、値としての具体化も展開器が作った
具体クラスに結び付けるのが筋（展開器は `Stack[int].empty` の形を具体化の場所として拾っていない）。

**完了（2026-09-28）**:

1. **パーサ**: このファイルのテンプレートの名前（`known_templates`・宣言より前でも分かる）に付いた `[..]` は、
   呼び出しでなくても具体化（`Expr::TemplateInstantiate`）として読む。テンプレートの値は添字を取れないので、
   この読み替えで意味の変わる正しいプログラムは無い。`items[i].name` のようなテンプレートでない名前の添字は
   従来どおり。
2. **展開器は変えていない**: 具体化の場所の収集（`collect_sites_expr`）は元から `TemplateInstantiate` を
   位置を問わず拾うので、読み方を直すだけで `Stack[int]` / `Counter[int]` の具体クラスが作られる。
   テンプレートの本体の中の `Counter[T].n` も、具体化するとき `Counter[int].n` に置き換わる。
3. **実行時**: 呼び出し以外の `TemplateInstantiate` は「すぐ呼べ」というエラーだった。単相化した具体クラスは
   `Stack[int]` という名前で宣言されているので、その名前を普通の識別子として読む（VM の `compile_expr`・
   ツリーウォークの `eval` の両方。宣言した枠が関数ならローカル、最上位なら大域）。
4. **型検査**: `TypeValOf(Stack[int])`（具体化の型値）のレシーバを単相化した具体クラスとして引く
   （静的メソッドの呼び出し `call_check`・属性の読み `infer_attr`）。以前は `TypeValOf` の中が `NamedInstance` の
   ときしか引いておらず、結果の型が付かなかった。
5. ⚠ 残した穴: import したモジュールのテンプレート（`m.Stack[int].empty()`）はパーサに分からないので従来どおり
   添字として読む。
6. 網: 例題 `typing/template_as_value.ar` / `_error.ar`、パーサのテスト 1 本、型検査のテスト 2 本、実行時のテスト
   1 本、`type_obligations` の検体 K26（以前は RUNTIME）。

#### 10-10 `x is Stack[int]` が構文エラー

再現:
```
class Stack[T]:
    mut items: list[T]

let s = Stack[int]([])
if s is Stack[int]:
    print("yes")
```
現状: ``ParseError: expected `:`, got `[` ``。
期待: 型の判定として読む（`is Stack` は書ける）。

**完了（2026-09-27）**:

1. **パーサ**: `is` の後ろ（式の `x is T` と `match` の `is T:` アーム）で、名前の直後が `[` なら型式として読む。
   何を判定できるかは型検査が決める（パーサは import 先のテンプレートを知らない・9.7 の退行と同じ理由）。
2. **実行時も直した**（パースを通しても常に偽だった）: 単相化したクラスの `name` はテンプレートの名前
   （`Stack`・2-8）なので、`is Stack[int]` を判定する材料が無かった。`ClassValue::instance_name`
   （具体化の名前）を足し、`value_is_type` が突き合わせる。`x mustbe Stack[int]` も同じ関数を通る。
   ⚠ 綴りはパーサの正規形（空白なし）に揃える。展開器の束縛名は `Pair[str, int]`、`is` の型名は
   `Pair[str,int]` で、そのままだと一致しなかった（実測）。`is Stack`（素のテンプレート名）は従来どおり
   どの具体化にも真。
3. **型検査**: 絞り込みの型は注釈と同じ（`GenericInstance`）にする。名前のまま `NamedInstance("Stack[int]")`
   にすると `Stack[int](..)` の値の型と別物になり、アームの中でメンバーが引けない。
4. **妥当性検査を `is` の全部で行う**（同じ調査で見つけた穴）: 型名の存在検査（3.4・検体 X6）が
   **`match` のアームからしか呼ばれておらず**、`if x is NoSuch:` も式の `x is Nope` も黙って通っていた（実測・
   分岐が永久に死ぬ）。`Expr::IsType` の推論でも呼ぶ。エディタで import を読めていないときは見送る
   （`check_ann_names_exist` と同じ）。`generator` など実行時の型名も `type_name_exists` で受ける。
5. **判定できない型は弾く**（新しいエラー `GuardTypeNotTestable`）: `is list[int]` は実行時に「`list` か」しか
   確かめられないのにアームの中では `list[int]` へ絞り込まれるので、「`is list` と書く」と案内して弾く。
   `Union[..]` / 関数型など（実行時の `is` では常に偽）も同じ。`[` の無い綴り（`is list` / `is function`）は従来どおり。
   テンプレートでない名前・知らない名前に `[..]` が付いていたら未知の型（`is str[int]`）。
6. 網: 例題 `typing/is_template_instance.ar` / `_error.ar`、パーサのテスト 2 本、型検査のテスト 6 本
   （型検査のテストに**展開してから検査する**ヘルパー `check_expanded` を足した）、実行時のテスト 1 本、
   `type_obligations` の検体 X8（`if` の `is` に存在しない型名・以前は NONE）。

#### 10-11 モジュールの `mut` 変数の変更が `m.x` に映らない

モジュール `counter.ar`:
```
mut count = 0

fn bump() -> None:
    count += 1
```
メイン:
```
import counter as c
c.bump()
c.bump()
print(c.count)
```
現状: `0` を出力する。
期待: `2`。

⚠ 原因: 名前空間（`c`）は import が終わった時点のメンバーの**写し**。モジュールの関数はモジュールの
大域を書き換える（2026-09-26 から）が、コピーは更新されない。名前空間の読みをモジュールの大域へ
向けるのが筋。

**完了（2026-09-28）**:

1. 名前空間（`NamespaceData`）に `live`（モジュールの大域の添字と、`mut` で宣言された名前の集合）を足した。
   `m.x` の読み（`get_attr_val`）と `m.f()` の呼び出しは `Interpreter::namespace_member` を通り、`live` に載った
   名前は**モジュールの大域の今の値**を読む。変わらない名前（関数・`let` / `const`）は従来どおり写しから読む
   （`mut` の無いモジュールは `live` が `None` で、読みの手間は変わらない）。
2. 今の大域は `scopes[0]` にある（領域のその添字は空の置きオブジェクト）ので、読む側がどちらかを選ぶ。関数の中から
   読んでも・同じモジュールを 2 つの別名で import しても同じ値になる。非同期のワーカーへ送る複製も
   `live` を引き継ぐ（ワーカーにも同じ添字で大域がある）。
3. ⚠ `from m import x` は import した時点の値を束縛する（Python と同じ・変えていない）。
4. 対象は Arrow のモジュールだけ（py・ネイティブ・組み込みの名前空間は `live: None`）。
5. 網: 例題 `basics/module_mut_state.ar`（モジュール `basics/namespace_modules/counter.ar`）、実行時のテスト 1 本
   （`interpreter/tests/modules.rs`）。

#### 10-12 未定義の名前を静的に検査しない

再現:
```
print(nonexistent(2))
```
現状: 実行時の `NameError: 'nonexistent' is not defined`（静的には通る）。
期待: 静的エラー。

⚠ 名前空間の分離の後は、`import m` だけで修飾なしのモジュールの名前（`helper(2)`）を書いた場合も
これと同じ扱い（実行時の `NameError`）になる。

**完了（2026-09-28）**:

1. 識別子を今のスコープでも関数表でも引けないとき、以前は `Unresolved` に倒して素通しにしていた。
   **どこにも無い名前**を `UndefinedName`（`name 'x' is not defined`）で弾く（`infer` の `Expr::Ident`）。
2. **判定は保守的**（偽のエラーを出さない側）。次のどれかなら通す:
   - プログラムの**どこかで束縛される名前**（`type_check::names::collect_declared_anywhere`・`import` の本体へは
     降りない）。前方参照（後で宣言される最上位の名前を関数の中から読む）やスコープの細部の食い違いで偽のエラーを
     出さないため。取りこぼすのは「同じ名前がどこか別の場所で束縛されている」エラーだけ。
   - 実行時が宣言なしで解決する名前（`RUNTIME_BUILTIN_NAMES`）。⚠ **実行時の表の写し**なので、
     `interpreter/tests` の `checker_knows_every_runtime_builtin_name` が**両方向**を突き合わせる（実行時の大域・
     `VM_BUILTIN_NAMES`・`eval/builtins.rs` のアームがすべて表にあるか／表の名前を実行時がすべて知っているか）。
     書いている途中で `Ok` / `Err` と組み込みの列挙の要素のクラス 4 つの漏れをこのテストが見つけた。
   - クラス / trait / protocol / 関数 / テンプレートの名前・今見えている型変数・`Self`・`case _:` の `_`。
   - import 先を読めていない環境（エディタ）では判定しない（`registry_incomplete`）。
3. 既存の例題の手当て: `exceptions/try_except.ar` は実行時の `NameError` を捕まえる例のために未定義の名前を
   読んでいたので、同じ文言で明示的に `raise NameError(..)` するようにした（出力は同じ）。
4. ~~⚠ **残した穴**: `import m` だけで修飾なしのモジュールの名前（`helper(2)`）を書く形は、まだ実行時の
   `NameError`（`basics/import_namespace_error.ar`）。~~ **10-8 で塞がった**（2026-09-28・静的エラーになった）。
5. 網: 例題 `basics/name_resolution.ar` / `_error.ar`、型検査のテスト 3 本、実行時の表の突き合わせテスト 1 本、
   `type_obligations` の検体 N5（以前は RUNTIME）。

#### 10-13 演算子オーバーロードの被演算子の型を静的に検査しない

再現:
```
class Money:
    mut cents: int

    fn __add__(self, let other: Money) -> Money:
        return Money(self.cents + other.cents)

let m = Money(100) + 5
print(m.cents)
```
現状: 実行時に `AttributeError: 'int' object has no attribute 'cents'`（`__add__` の中で落ちる）。
期待: `Money(100) + 5` が静的エラー（`other` は `Money`）。

**完了（2026-09-27）**:

1. 算術・ビット演算の可否検査（`check_arith`）は、片側がクラスだと**素通し**にしていた（演算子メソッドで
   定義できるので表では決められない）。左辺が演算子メソッドを持つクラスなら、**右辺がその第 2 仮引数に合うか**を
   見る `check_dunder_operand` を足した（合わなければ `unsupported operand types for '+': 'Money' and 'int'`）。
2. 実行時は**左辺の**演算子メソッドだけを呼ぶ（`apply_binop_dyn`・`__radd__` のような右辺側は無い）ので、
   左辺だけ見れば足りる。ダンダー名は実行時の対応表と同じ（`/` は `__truediv__` など）。
3. 順序比較（`<` `>` `<=` `>=` → `__lt__` など）も同じ検査を通す。`==` / `!=` は見ない（異型でも「偽」を返すのが仕様）。
4. 多重定義は**どれか 1 つ**が受ければ通す。型の無い仮引数・仮引数の数が合わない形は判定材料が無いので通す。
   複合代入（`t += 3`）も同じ検査を通る。
5. 既存の例題で引っかかったものは無かった。
6. 網: 例題 `classes/operator_overload_operand.ar` / `_error.ar`、型検査のテスト 5 本（`comparison.rs`）、
   `type_obligations` の検体 O11（以前は RUNTIME）。

#### 10-14 `int` などの属性アクセスを静的に検査しない

再現:
```
fn label(let x: int) -> str:
    return x.name

print(label(1))
```
現状: 実行時エラー（`label` の中で落ちる）。
期待: `x.name` が静的エラー（`int` に `name` は無い）。

⚠ テンプレートの具体化（`fn show[T](let x: T) -> str: return x.name` を `show[int]` で具体化）も
同じ理由で静的に止まらない。

**完了（2026-09-28）**:

1. **表を持たずに決められる範囲だけ**を静的エラーにした（表を二重に持つと実行時とずれる）:
   - **属性の読み**: 組み込みの値（`int` / `float` / `complex` / `bool` / `str` / `None` / 容器 / `generator[T]`）は
     読める属性を持たない。実行時の属性の読み（`get_attr_val`）はインスタンス・クラス・名前空間などにしか
     アームが無く、組み込みの値は必ず `AttributeError` になる（実測で確かめた）。
   - **メソッド呼び出し**: `int` / `float` / `bool` / `None` はメソッドを 1 つも持たない（実行時のメソッド
     呼び出しにアームが無い）。`complex` は `real` / `imag` / `angle` だけ。
2. ⚠ 呼び出しの検査は、組み込みのレシーバのメソッド呼び出し `s.upper()` の呼び先 `s.upper` を**普通の属性の
   読みとして**推論していた。そのままだと正しい呼び出しまで弾くので、呼び出しの検査が「呼び先だ」というフラグ
   （`attr_is_callee`）を立て、`infer_attr` が入口で取り去る（レシーバの内側の `a.b` は読みのまま）。
3. **残した穴**: `str` / 容器のメソッドの**名前**（`s.nonexistent()`・`xs.foo()`）はまだ静的に見ない。
   実行時の表（`eval_str_method` などの `match` のアーム）しか無いので、静的な側にコピーを持つとずれる。
   やるなら実行時と型検査が同じ表を引く形にしてから。
4. 既存の例題の手当て: `classes/attr_access_paths.ar` は「実行時に `AttributeError` を捕まえる」ために
   `complex` の穴を使っていたので、要素型を書かない `generator` のレシーバに替えた（出力は同じ）。
   `basics/complex_error.ar` はエラーの例のまま（実行時のエラーが静的なエラーに変わった・注記を更新）。
5. 網: 例題 `typing/builtin_members.ar` / `_error.ar`、型検査のテスト 4 本（`access.rs`）、
   `type_obligations` の検体 M10（以前は RUNTIME）。

#### 10-15 `freeze` した変数への `mut self` メソッド呼び出しを静的に検査しない

再現:
```
class Box:
    mut v: int
    fn set(mut self, let x: int) -> None:
        self.v = x

mut b = Box(1)
freeze b
b.set(2)
```
現状: 実行時に `TypeError: cannot call mutable method 'set' on immutable instance of 'Box'`。
期待: 静的エラー（`freeze` の後は書き込みが静的エラーになる規則・`.claude/rules/language-differences.md`。
組み込みの変更メソッド `x.append(..)` は静的に止まる）。

**完了（2026-09-27）**:

1. `freeze` に限らず、**変更できないレシーバへの `mut self` メソッド**が静的に止まっていなかった。
   組み込みコレクションの規則（`check_mutating_method_receiver`・パスの根が `mut` か）のクラス版
   `check_mut_self_method_receiver` を足した。判定はメソッドの**名前ではなく `self` の宣言**
   （多重定義の全部が `mut self` のときだけ・実行時の不変性フィルタと同じ）。
2. 以前の振る舞い（実測）: `let` 束縛・`freeze` の後は実行時の `TypeError`。**`let` 仮引数と、`mut` でない
   `self` の先のフィールド（`self.b.set(5)`）はコピーを黙って書き換えて何も起きなかった**（実行時にも止まらない）。
   4 形とも静的エラーになった。
3. ⚠ `gen` メソッドは見送る（実行時の `gen` メソッドは不変性フィルタより前に振り分けられ、`mut self` でも
   止まらない）。シグネチャの戻り値がジェネレータのものを `gen` とみなすので、`-> generator` の `fn` も見送る
   （誤検出はしない側）。
4. 既存の例題で引っかかったものは無かった。
5. 網: 例題 `classes/mut_self_receiver.ar` / `_error.ar`、型検査のテスト 6 本（`type_check_tests/variables.rs`）、
   `type_obligations` の検体 M8（`freeze`・以前は RUNTIME）・M9（`let` 仮引数・以前は NONE）。
   ついでに 10-6 の検体 M7（private メソッドの外部呼び出し・以前は NONE）も足した。

#### 10-16 関数・ブロックの中のクラス定義・`import` が内部エラー（`VmForceError`）

再現:
```
fn f() -> int:
    class Local:
        mut v: int
    return Local(1).v

print(f())
```
現状: `VmForceError: cannot compile function 'f' to bytecode`。関数の中の `import` も同じ。
最上位の `if` の中の `import`（`if True:` の下に `import m`）は
``VmForceError: cannot compile top-level statement `If` to bytecode``。
期待: 動く、または「関数の中では書けない」という静的エラー（今の文面は内部の事情しか言っていない）。

**完了（2026-09-29）**: 方針（利用者の判断）: **Python のデコレータに要るので、Python からの呼び出しに限って
クラスを返す関数を認める。関数の中の import は認めない**。

1. **Arrow のソース**: `class` / `trait` / `protocol` / `new_type` と `import` は**モジュールの最上位だけ**。
   関数・ブロック（`if` / `for` …）の中に書くと ParseError（`Parser::block_depth`・`parse_block` が数える）。
   ⚠ メタ関数の本体は展開時に走るコードなので対象外。`enum` は関数の中でも書ける（#68）。
   ⚠ 付随: `basics/metafn_module_import_error.ar` のエラーが展開器の MetaError から ParseError になった
   （展開器の検査は AST を組み立てたときの保険として残した）。
2. **Python の変換**: 関数（メソッド）の中の `import`、モジュール直下のブロックの中の `import` / `class` は
   変換のエラー（`reject_nested_import` / `reject_class_in_module_block`・以前はどれも実行時の `VmForceError`）。
   関数の中の `class`（関数の中のブロックの中も）は変換する。
3. **実行（VM）**: 関数の本体の `class` を `Op::ClassDef` で組み立てる（`ChunkClassDef`・`class_def_op`・
   `Interpreter::vm_class_def`）。関数のローカル（slot・セル）を名前で見える一時スコープに置いて、最上位と同じ
   `exec_class_def` を走らせる。基底・デコレータが関数のローカル（`class Wrapped(cls)` の `cls`）を引け、
   メソッドは関数のローカルを閉包として捕まえる（セルは共有・`defining_nested_class`）。メソッドがクラス自身を
   名前で引ける（`self_cell`）。Python の基底は変数のことがあるので、基底のクラスを先に引いてその**名前**で
   フィールドの順序・`bases` を引く。slot の採番: 関数の本体直下の `class` は `enum` と同じく base slot
   （リゾルバの `collect_base_decls` と同順）、ブロックの中の `class` は `declare_stmt_slots` が振る。
   ⚠ クラス自身を名前で引くメソッドがあると循環参照でそのクラスは解放されない（`Rc`）。
4. **型検査**: 自分で定義したクラスを返す Python の関数（`return <定義したクラス>`・そういう入れ子の関数を返す
   引数つきデコレータ）を Arrow から使う（呼ぶ・デコレータにする・値として持ち出す）と静的エラー
   （`TypeErrorKind::PyClassFactoryFromArrow`・束縛の綴りとスコープの深さで引く `py_class_factories`）。
   クラスを中で使い切る関数は呼べる。⚠ 名前で見るだけの近似（別名・組で返す形は拾わない）。
   デコレータ付きの Python のクラスはメンバーが未確定（`members_unresolved`・デコレータがメンバーを足せる）。
5. 網: 例題 `interop/py_class_factory.ar`（ファクトリ・自己参照・`if` の中・閉包の共有・デコレータ・
   引数つきデコレータ。出力は CPython と一致）/ `_error.ar`・`interop/py_import_in_function_error.ar`・
   `classes/class_in_function_error.ar`、パーサ・変換器のテスト各 1 本。
6. 起票: Python のクラス本体の中のクラスが変換で黙って消える（以前から・10-18）。

#### 10-17 エラーの位置が出ない

- 静的エラーの多くが位置を持たない（表の `File` が `<unknown>`、`Line:Col` が `-`）。
  例: 10-8 の偽のエラー、テンプレートのメソッド引数の型違い。
- ParseError に行・列が無い。再現: `let x = 1 +` → ``ParseError: unexpected token: `NEWLINE` ``。
- traceback の内側のフレームのファイル名が空（`File "", in label`）。

**一部完了（2026-09-28）**:

1. **ParseError の位置**: 止まったトークンの位置を ` at file:line:col` として CLI の文面に添える
   （`Parser::error_location`・`main.rs` の 3 箇所）。import 先のファイルのエラーは、そのファイルの位置を付けて
   返す（`ar_modules`・外側が付けると `import` 文の位置になる）。⚠ エディタは位置を別に持つ
   （`note_parse_error`）ので文面には足さない。`compare_wasm_frontend` は CLI だけが付ける末尾の位置を落として比べる。
2. **traceback の最も内側のフレーム**: エラーが処理されずに VM のフレームを抜けるとき、`stmt_spans`
   （文境界の行テーブル・#1）を `ip` から遡って**失敗した文の位置**を控え（`note_error_site`・エラーの経路だけ）、
   関数の呼び出し（`run_vm_method`）が最も内側のフレームに付ける。

**残り（2026-09-28 時点）**: 位置を持たない**文**が多いことが共通の原因。
- 静的エラーの `<unknown>`（`report_error` の `span: None` が 77 箇所）: `let z: str = s` のように、文の中に位置を
  持つ式が 1 つも無い形が多い（`Expr::Ident` とリテラルは位置を持たない。`Stmt::Let` / `Mut` / `Const` /
  `Return` も持たない）。
- traceback: 上の 2 は、失敗した文が行テーブルに位置を持つときだけ効く。`return d["k"] + x` のように
  行テーブルが位置を持たない文（`debugger::stmt_location` が拾わない形）では、まだ `File "", in f`。
- 直し方の見当: **文に位置を持たせる**（`Stmt::Let(name, ty, expr)` などに `Span` を足す・パーサが文の先頭の
  トークンの位置を入れる）。⚠ 変更箇所は `Stmt::Let(` / `Mut(` / `Const(` / `Expr(` だけで約 200。
  ~~⚠ 行テーブル（`stmt_spans`）はデバッガの停止位置でもあるので、位置を持つ文が増えると**デバッガが止まる文が
  増える**（`debug_session` の golden が変わる）。どこまでをデバッガの停止位置にするかを先に決めること。~~
  ⚠⚠ **この見立ては誤りだった**（2026-09-29 に確かめた）。デバッガは**すでに全部の文で止まっている**
  （停止の判定 `should_pause_now` は位置を見ない。VM も `mark_stmt_start` が全部の文の先頭を行テーブルに
  載せ、位置の無い文は `STMT_NO_SPAN`）。位置の無い文では**直前に表示した行を出し続けていた**
  （`best_span_for` の `last_span`）だけ。⇒ 文に位置を持たせても止まる場所は変わらず、**表示のエラーが直る**。
  ⚠ 通常の実行速度にも影響しない（行テーブルを読むのはデバッグ中の専用ループ `run_stepping` だけ。
  命令列は変わらない）。

**完了（2026-09-29）**: **文に位置を持たせた**。

1. **AST**: `Let` / `Const` / `Mut` / `Return` / `Yield` / `LoopYield` に末尾の `Span`、`If` / `While` / `For` /
   `AttrAssign` / `AttrCompoundAssign` / `Try` に `span` フィールドを足した。文の位置は `Stmt::position` 1 つで引く
   （以前から位置を持つ文・定義文の `src` の先頭も含む。行 0＝合成した文は `None`）。
   ⚠ 位置を持たないまま: `pass` / `break` / `continue` / `block:` / 式文（式の側の位置を使う）。
2. **パーサ**: 各文は位置を空で作り、`parse_stmt` の入口（`attach_position`・`attach_src` と同じ場所）が
   先頭のトークンの位置で埋める。書き換える walker（`template_subst`）は位置を引き継ぐ。合成した文
   （自動の `__init__`・`new_type` / `enum` の包み・内包表記の展開・Python から変換した文）は位置なし。
   ⚠ 変更箇所: パターン約 240（`, _` / `span: _` を機械的に足した。`..` にせず全スロットを挙げる walker の強制は
   保った）＋構築約 60（手で位置を決めた）。
3. **型検査**: `check_stmt` が今の文の位置を控え、位置を持たないエラー・警告に付ける（`report_error`）。
   式文は式そのものの位置（呼び出しの `(` など・`Expr::own_span`）で代える。例題の `_error` の `<unknown>` が
   **139 件 → 0 件**。
4. **VM の行テーブル・デバッガ**: `stmt_span_of` / `stmt_location` が文の位置を先に使う。traceback の最も内側の
   フレームが `return d["k"] + x` でも行を持つ。デバッガの表示が止まった文の行になった
   （`debug_session` の golden 4 件を更新。どれも「直前の行を出し続けていた」の訂正）。
5. 網: パーサ・型検査・実行時のテスト各 1 本。

#### 10-18 Python のクラス本体の中のクラスが変換で黙って消える

再現（`import[py]` する `.py`）:
```
class Outer:
    class Inner:
        def get(self):
            return 7

    def make(self):
        return Outer.Inner().get()
```
現状: `AttributeError: class 'Outer' has no method 'Inner'`（変換器がクラス本体の `class` を捨てている。
10-16 の前から同じ）。期待: 動く、または変換のエラー（黙って消さない）。
⚠ Arrow のクラス本体の `class` は ParseError（`unexpected statement in class body`）。

**完了（2026-09-29）**: 入れ子のクラスを**動くようにした**。あわせて、クラス本体の変換しない文を黙って捨てるのをやめた。

1. **変換（持ち上げ）**: `convert_class` が文の配列を返すようにし、入れ子のクラスを外側のクラスより前へ
   **Python の `__qualname__`（`Outer.Inner`）の名前で**持ち上げる。外側のクラスにはクラス変数
   `Inner = Outer.Inner`（`static mut`・型は `type[Outer.Inner]`）を置く。関数の中のクラスの入れ子は
   関数の中へ持ち上がる（10-16 の `Op::ClassDef` がそのまま扱う）。
   ⚠ 素の名前（`Inner`）で持ち上げないのは、最上位の同名のクラスや別のクラスの同名の入れ子
   （`A.Meta` と `B.Meta`）とぶつかるから。
   ⚠ 同じ本体で先に定義した入れ子のクラスを素の名前で基底にする形（`class Leaf(Node):`）は、持ち上げた名前へ
   置き換える（Python のクラス本体の中では素の名前で引けるため）。
2. **実行時**: `Outer.Inner(..)` / `self.Inner(..)` は Arrow ではメソッド呼び出しなので、**メソッドが無いときだけ**
   クラス変数に入った**クラス**を呼ぶ（`Interpreter::class_var_class`・クラスのとインスタンスの両方の経路）。
   ⚠ 関数を入れたクラス変数は対象外（インスタンス経由では Python が `self` を束縛するので意味が違う）。
3. **型検査**: 同じ形の結果の型を、クラス変数の型（`type[X]`）から `X` のインスタンスにする（`infer_call_inner`）。
   `m.Tree.Node(v).nope()` が静的に止まる。
4. **黙って捨てない**: クラス本体で変換するのはメソッド・クラス属性（1 つの名前への代入）・入れ子のクラスだけ。
   docstring・`...`・`pass` は読み飛ばし、それ以外（`if` / `for` / `import` / `async def` / 複数の代入先 / `+=` /
   式文 …）は変換のエラーにした（以前は黙って捨てていた。リポジトリの `.py` のクラス本体にあったのは
   docstring と `...` だけで、既存の例題は変わらない）。
5. 網: 例題 `interop/py_nested_class.ar`（出力は CPython と一致）/ `interop/py_class_body_error.ar`、
   変換器のテスト 1 本。
   ⚠ 変換器は `isinstance` をもともと扱わない（入れ子のクラスとは別の話）。

#### 10-19 組み込みの例外をまとめて捕まえる手段が無い

再現:
```
try:
    raise RuntimeError("x")
except Exception as e:
    print("caught")
```
現状: 捕まらずに `RuntimeError: x` で止まる。組み込みの例外クラスはどれも基底が `Error`（trait）で、
`Exception` はその**兄弟**（`make_error_class`。`exc_matches` は直接の基底しか見ない）。一方
`except Error` は型検査が `'Error' in except is not an exception class` で弾く。
⇒ **組み込みの例外をまとめて捕まえる書き方が無い**（1 つずつ `except RuntimeError` と書くしかない）。

影響: `except Exception` を「全部捕まえる」つもりで書いた例題が 3 つある（`basics/built_in.ar`・
`typing/enum_in_function.ar`・`bench/bench_ab_interp.ar`）。`built_in.ar` は `_tmp_new.txt` が無いと
`os.remove`（`import[py-int]`）の `RuntimeError` を捕まえられず、`scan_examples` で FAIL する
（10-8 以降のゲートで毎回出ていた。以前はファイルが残っていたので `os.remove` が成功して通っていた）。

要判断:
- (a) Python と同じく **`Exception` を組み込みの例外の基底にする**（`except Exception` で全部捕まる）。
  例題の書き方がそのまま正しくなる。⚠ `exc_matches` が推移的な基底を見ていないので、利用者の例外クラスが
  `ValueError` を継承した形も併せて確かめる。
- (b) 今のまま（`Exception` は兄弟）にして、全部捕まえる書き方（`except Error` など）を型検査に認めさせ、
  例題を直す。`except Exception` が組み込みを捕まえないことは型検査で知らせる。

起票（2026-09-29・10-16 のゲートで調べて判明）。

**完了（2026-09-30）**: 利用者の判断で **(a)**。**`Exception` をすべての例外の基底にした**（Python と同じ）。

1. **実行時**: 「そのクラスか・その派生か」を `ClassValue::is_a` 1 つにまとめ、`except` の照合（`exc_matches`）・
   `x is T`（`value_is_type`）・フィールドの型検査（`FieldCheck::Class`）が使う。`Exception` は組み込みの例外
   （`is_exception`）と `Error` を実装したクラス（`class MyErr(Error)`）すべてにマッチする。
2. **型検査**: `class_implements_trait(c, "Exception")` が「`Error` を実装しているか」で答える
   （`let e: Exception = ValueError(..)`・`Exception` の引数に `MyErr(..)`）。⚠ 基底の表に `Error` → `Exception`
   を足さないのは、`Exception` の基底が `Error` なので循環になり、基底をたどる他の walker が止まらなくなるため。
   `except Error` は「`except Exception` と書く」ことを促すエラー（`ExceptOnErrorTrait`）にした（以前の文面
   「can never match」は誤りだった。実行時には `Error` を実装したものに当たる）。
3. **Python のクラスの例外の継承**: 付随して 2 つ直した（以前はどちらも動かなかった）。
   - 組み込みの例外を継承した Python のクラスが作れなかった（`class AppError(Exception)` が
     `'AppError' has no field 'message'`）。組み込みの例外の名前ごとにフィールドのレイアウトを `py_class_field_order`
     へ最初から載せた（一覧は `built_in_types::BUILTIN_EXCEPTION_NAMES` を共有）。
   - Python のクラスの `bases` を**祖先まで平坦化**した（`class B(A)`・`class A(ValueError)` の `B` が
     `except ValueError` で捕まる。照合は推移をたどらない）。
4. 結果: `basics/built_in.ar` が通る（`os.remove` の `RuntimeError` を `except Exception` で捕まえられる）。
5. 網: 例題 `exceptions/except_exception.ar` / `except_error_trait_error.ar`・`interop/py_exception_hierarchy.ar`
   （出力は CPython と一致）、型検査・実行時のテスト各 1 本。

### 順序

`10-1`（退行・独立） → `10-2` → `10-3` → `10-4` → `10-5`

⚠ ただし **10-5 の「`gen f[T]` の例題」は 10-1 と同時に**入れる（再発防止が目的なので）。

⚠ `10-6`〜`10-19`（起票したバグ）は互いにも上とも独立。重い順（`10-6` / `10-7` が高）に着手するのがよい。

