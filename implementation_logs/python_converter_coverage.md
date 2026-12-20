# Python→Arrow 変換機能（`python_converter`）の Python 文法カバレッジ調査

- 初版: 2026-07-21 / 更新: 2026-07-22（フィードバックを受けてトリアージ）
- 対象: [`src/python_converter/`](../src/python_converter/)（`import[py]` が使用する、PyO3 インタープリタを介さない Python→Arrow AST 翻訳器）
- 手法: 全ソース精査 + 代表ケースを `target/debug/arrow.exe` で実機検証 + Arrow 側 AST/パーサ/インタープリタの対応文法確認
- 検証列凡例: ✔実機 = 実際に実行して確認 / ソース = ソースコード読解により確定

---

## 対象機能の特定

「Python コードをインタープリタを介さずに翻訳する機能」＝ [`src/python_converter/`](../src/python_converter/)。
Python ソースを rustpython-parser でパースし、Arrow の AST（`Stmt`）へ**直接変換**する。`import[py]` がこれを使う。実行時に PyO3（CPython）を呼ぶ `import[py-int]`（[`src/interpreter/py_interop.rs`](../src/interpreter/py_interop.rs)）とは別物であり、本調査の対象外。

- エントリポイント: `convert_python_source()` [`mod.rs`](../src/python_converter/mod.rs)
- 文変換: [`statements.rs`](../src/python_converter/statements.rs) / クラス: [`classes.rs`](../src/python_converter/classes.rs) / 式: [`expressions.rs`](../src/python_converter/expressions.rs) / 型注釈: [`annotations.rs`](../src/python_converter/annotations.rs) / 補助: [`utils.rs`](../src/python_converter/utils.rs)

## 結論

すべての Python 文法には未対応。ただし Arrow 側 AST を精査した結果、**当初「未対応」とした項目の多くは Arrow に対応する文法・AST ノードが実在し、変換器を拡張すれば対応可能**であることが判明した。以下にトリアージ結果を示す。

補足: 変換は**モジュール単位**で、1 箇所でも未対応構文があると `import` 全体が失敗する。

---

## ステータス凡例

| 記号 | 意味 |
|---|---|
| 🟢 対応予定 | Arrow に対応文法が実在し、変換方針が確定。下記「修正予定リスト」へ |
| 🟠 暫定エラー | 当面は明示エラーで拒否。Arrow 言語仕様の検討後に再検討 |
| 🔴 非対応確定 | 明示エラー。サポート予定なし（代替手段あり／モデル差） |
| 🔵 仕様確定 | 意図的動作として仕様化（バグではない） |
| 🟡 懸念/要判断 | 対応可能だが設計上の懸念がある、または提案された代替策が不適切 |
| ⚪ 未トリアージ | 今回の指示対象外。開いたままの課題 |

---

## 🟢 修正予定リスト（対応方針確定分）

各項目 `[ ]` は未着手。実装時にチェックする。

### [x] 1. デフォルト引数 `def f(x, y=10)`【実装済 2026-08-28】

- 対象: [`classes.rs` `convert_params()`](../src/python_converter/classes.rs)（+ `extract_param_types` 近傍）
- 現状: `Param { default: None, ... }` を常に生成し、デフォルト値を捨てている。
- Arrow 側: `Param.default: Option<Expr>` が実在（[`ast.rs:156`](../src/ast.rs#L156)）。`bind_args` は未割当スロットをデフォルトで埋める（[`args.rs:180`](../src/interpreter/functions/args.rs#L180)）。
- 変換方針:
  - `py::Arguments` の `args`/`posonlyargs` は末尾から `args.defaults` に、`kwonlyargs` は `kw_defaults` に対応する。各 `ArgWithDefault.default: Option<Box<Expr>>` を `convert_expr` して `Param.default` に載せる。
  - 位置引数のデフォルトは「後ろ詰め」で対応付く点に注意（`f(a, b=1, c=2)` なら defaults は `[1,2]` が末尾2個に対応）。
- 難易度: 低。
- テスト: `def greet(name, greeting="hi")` → `m.greet("x")` が `"hi x"` を返すこと（現状は引数不足エラー）。

**実装結果**: 変換器側は**想定より簡単**だった。rustpython 0.4 の `ArgWithDefault` は
`{ def: Arg, default: Option<Box<Expr>> }` と**引数ごと**にデフォルト式を持つので、
「位置引数のデフォルトは末尾詰めで対応づける」処理は不要。`convert_expr` して
`Param.default` に載せるだけ（`convert_params` の 2 ループ）。

**⚠⚠ 変換器だけでは動かなかった — 静的型検査にもう 1 層あった**:
`check_fn_type_call`（[`call_check.rs`](../src/type_check/call_check.rs)）が
`arg_data.len() != params.len()` で弾いており、**デフォルトの有無を見ていなかった**
（`FnTypeParam` に情報自体が無かった）。`FnTypeParam` に `has_default` を追加し、
必要数を `!has_default` の個数で数えるよう修正した。

- **これは py 固有の問題ではなく、`.ar` のネイティブモジュールでも同じく壊れていた**。
  `import[ar] lib` して `lib.greet("bob")` が `'greet' takes 2 argument(s) but 1 were given`
  で落ちる（インタープリタは `evaluated_defaults` で正しく埋めるので、**静的検査だけが嘘をつく**形）。
  ⇒ 本項目の副作用としてこちらも直った。
- エラー文言も `takes 1 to 3 argument(s) but 0 were given` と範囲表示になる（上限も従来どおり検査）。
- ⚠ `impl_python` にも同じ経路（`type_check/call_check.py` の `_check_fn_type_call`）があるが、
  **ユーザー方針により impl_python は触らない**（同期点が約 100 コミット前で古いため）。
  `compare_python_impl.ps1` は**この差分を踏む例題が無いので緑のまま**（54/54 一致・実測確認済み）。
  ⇒ 将来 impl_python を同期するときの積み残しとして記録しておく。

**⚠ 意味差: デフォルト値の評価時期**:
Python は `def` の実行時に**1 回**評価してその値を共有する。Arrow は
`exec_fn_evaled` が**呼び出しごと**に評価する（[`execution.rs`](../src/interpreter/functions/execution.rs) の
`evaluated_defaults`）。

- リテラル（`0` / `"hi"` / `None` / `(1,2)`）は**完全に同じ**。実用上ほぼこれ。
- ⚠ **可変デフォルト**（`def f(xs=[])`）だけ結果が違う。CPython は `1, 2, 3…`（同じリストを共有＝
  有名な罠）、Arrow は毎回 `1`。**Arrow 側が「普通に期待される」挙動**で、罠に依存したコードだけが
  差を踏む。⇒ **エラーにはせず許容**（エラー化すると無害な `def f(xs=[])` を大量に拒否するため）。
  必要なら後から「可変リテラルのデフォルトは明示エラー」に倒せる。
- ⚠ 名前参照のデフォルト（`def f(x=CONST)`）も Arrow は呼び出し時に読み直す。

**⚠ 副作用: 未対応のデフォルト式が表に出る**:
実装前は `default: None` 固定＝**デフォルト式を丸ごと捨てて**いたので、`def h(k=lambda: 1)` は
黙って読み込めていた（呼ぶと引数不足で落ちる）。今はデフォルト式も `convert_expr` に通すので、
lambda（項目 26）・f-string（項目 19）などがその場で明示エラーになる。**サイレント欠落の解消**。

**例題**: [`examples/interop/py_defaults.ar`](../examples/interop/py_defaults.ar) +
[`test_modules/py_defaults.py`](../examples/interop/test_modules/py_defaults.py)
（⑦の可変デフォルトを除き CPython と出力一致を突き合わせ済）/
[`examples/interop/py_defaults_error.ar`](../examples/interop/py_defaults_error.ar)（lambda / f-string デフォルト）。

### [x] 2. 変数の再代入 `x = 1; x = 2` / ループ内カウンタ【実装済 2026-08-28】

- 対象: [`statements.rs`](../src/python_converter/statements.rs) の文変換全体（`Assign`/`AnnAssign` と巻き上げ処理）
- 現状: すべての `x = expr` を `Stmt::Mut`（新規宣言）に変換 → Arrow は再宣言を禁止するため実行時 `NameError: variable 'x' is already declared`。既存の巻き上げは `if` ブランチ内代入のみに限定。
- Arrow 側: 宣言は `Stmt::Mut`、再代入は `Stmt::Assign`（[`ast.rs:580`](../src/ast.rs#L580)）。両者は別ノード。
- 変換方針（**スコープ単位の完全巻き上げに置き換える**）:
  1. 関数本体（およびモジュール本体）ごとに、その中で単純名前代入されるすべての変数名を再帰収集（`if`/`for`/`while`/`try`/`block` の全ネストを走査）。
  2. 収集した名前を、パラメータ名・`for` ループ変数を除外したうえで、スコープ先頭に `mut name = None` として一度だけ宣言（hoist）。
  3. 以降、すべての `x = expr` を `Stmt::Assign`（再代入）に変換する（`Mut` は使わない）。
  - これで Python の「関数内で一度でも代入された名前は関数全体で可視」というスコープ規則を、Arrow のブロックスコープ上で正しく再現できる。既存の `collect_if_branch_assigns` ベースの部分巻き上げはこの汎用版で置換する。
- 難易度: 中。
- 懸念: hoist 初期値 `None` により型が `Any`/nullable 化し静的型検査が緩む。機能的には正しいが型精度は下がる（許容範囲と判断）。
- テスト: `x=1; x=2; x=x+10` → `13`。`while n>0: n=n-1` が回ること。

**実装結果**: 計画（INF-A）どおり**スコープ単位の完全巻き上げ**に置き換えた。
`statements.rs` の巻き上げ機構を丸ごと差し替え:

| 旧 | 新 |
|---|---|
| `convert_stmts_with_hoist` / `convert_stmt_in_hoist_ctx` / `convert_stmts_hoisted_branch` / `collect_if_branch_assigns` | `convert_scope` / `convert_stmts(…, declared)` / `collect_assigned_names` / `assign_or_declare` |

- `convert_scope(stmts, filename, params)` … **スコープの入口**（モジュール本体・関数本体・メソッド本体）。
  代入名を再帰収集 → 先頭で `mut name = None` → 以降すべて `Stmt::Assign`。
- `convert_stmts(stmts, filename, declared)` … **同一スコープ内**の本体（if/for/while/try）。
  `declared` をそのまま引き回す。
- `seen` をパラメータ名で初期化するので、**パラメータは巻き上げないが再代入扱いにはなる**。

**⚠ 旧実装のドリフト（これが項目 2 の本体）**: 巻き上げは「**トップレベルの `if` のブランチ内代入だけ**」で、
`for` / `while` / `try` の本体に降りた時点で `convert_stmts(…)` が巻き上げ集合を捨てていた。
そのため同じ名前がまた `Stmt::Mut` になって `already declared` で落ちていた。
⇒ 例題 ①〜④・⑥〜⑧ はすべて**旧実装では動かない**形。

**収集しないもの（意図的）**:
- `for` のループ変数・`except ... as e` … `=` ではない。`Stmt::For` / ハンドラ側が自前で宣言する。
- `x += 1`（`AugAssign`）… Python でも事前の束縛が必要なので、その `=` から拾われる。
- 入れ子の `def` / `class` の本体 … **別スコープ**（⑧ で確認済み）。

**⚠ CPython との意図した違い（B4 で仕様として決着）**: Arrow の `for` のループ変数は
**ブロック内の束縛**で、外側の同名を覆えず（規則 1）、ループを抜けると解放される（規則 2）。
CPython は関数スコープに残すので、下の 2 つは Arrow ではエラーになる。

```python
def f(xs):
    i = -1
    for i in xs: pass   # StaticTypeError: variable 'i' is already declared（規則 1）
    return i

def g(xs):
    for i in xs: pass
    return i            # NameError: 'i' is not defined（規則 2）
```

⚠ **これは値の食い違いではなく明示エラー**で、そうなるのが**想定どおり**。
`f` は同じ名前が 2 つの別のものを指し、`g` はループを抜けた後の変数の中身に依存する——
どちらも**本来避けるべき書き方**なので、黙って通さずに止める。

**推奨形**（CPython とも一致する。巻き上げもこの形を想定している）:

```python
def g(xs):
    latest = None
    for x in xs:
        latest = x      # ループ変数をその場で別の変数へ退避させる
    return latest
```

⚠ 以前ここには「`=` が無い純粋なループ変数は CPython と一致する」と書いていたが、
  規則 2 で**一致しなくなった**。また「必要なら同名衝突を明示エラーに倒せる」としていた件は、
  規則 1 で**倒した**。詳細は [bug_fix.md](bug_fix.md) の B4 の節。

**例題**: [`examples/interop/py_reassign.ar`](../examples/interop/py_reassign.ar) +
[`test_modules/py_reassign.py`](../examples/interop/test_modules/py_reassign.py)
（12 ケース中 ⑨ の 1 件のみ CPython と相違。他 11 件は一致を突き合わせ済）。
エラー化した経路が無いため `_error` 例は無し。

### [x] 3. 添字/キー代入 `a[i] = x` / `d[k] = v`（+ 複合 `a[i] += 1`）【実装済 2026-08-28】

- 対象: [`statements.rs` `convert_stmt()`](../src/python_converter/statements.rs) の `Assign` / `AugAssign` アーム
- 現状: 代入ターゲットが `Subscript` の場合 `unsupported assignment target` エラー。
- Arrow 側: 添字代入は `Stmt::AttrAssign { target: <Subscript式>, value }` で表現する（パーサ `finish_expr_stmt` のコメント「`d["k"] = v`」参照 [`assignment.rs:92`](../src/parser/stmts/assignment.rs#L92)）。複合は `Stmt::AttrCompoundAssign`。
- 変換方針:
  - `Assign` のターゲット `py::Expr::Subscript` を `Attribute` と同様に扱い、`target = convert_expr(subscript)`（= `Expr::Subscript`）として `Stmt::AttrAssign` を生成する。
  - `AugAssign` のターゲット `Subscript` も同様に `Stmt::AttrCompoundAssign` を生成する。
- 難易度: 低（既存 `Attribute` アームの分岐を Subscript にも広げるだけ）。
- テスト: `d["k"]=5; return d`、`xs[0]+=1`。

**実装結果**: 計画どおり。Arrow は添字代入の専用ノードを持たず**属性代入と同じ `Stmt::AttrAssign`**
（`target` に代入先の**式**を置く）で表すので、`Attribute` を受けていた 3 アーム
（`Assign` / `AugAssign` / `AnnAssign`）を `Subscript` にも広げるだけで済んだ。
入れ子（`box["k"][0] = v`）も target が入れ子の `Expr::Subscript` になるだけでそのまま通る。

**確認（8 ケース・すべて CPython と出力一致）**: dict キー代入／読んで書き戻し／list 添字代入／
複合代入 `+=` `*=` `-=`／入れ子／属性+添字（`self.data[i] += 1`）／ループ内での dict 構築。

**⚠ 実在モジュールが読めるようになった**: `test_modules/py_calculator.py` は
`Container.__setitem__` の `self.data[key] = value` 1 行のせいで `import[py]` が
**丸ごと失敗**していた（モジュール単位変換なので 1 箇所の未対応構文が import 全体を殺す）。
本項目で変換が通り、`Calculator` が使えるようになった
（`sum_dict` だけは Arrow に `sum` 組込が無いため別途 `NameError`）。

**⚠ 本項目の作業中に項目 2 の不具合を 1 件修正**:
`collect_assigned_names` が `if __name__ == "__main__":` の中まで降りていた。
`convert_stmt` はこのブロックを**丸ごと捨てる**ので、中の代入を巻き上げると
「代入されないのに `mut name = None` だけ残る」モジュール変数が生まれ、取り込み側の同名変数と
衝突して `already declared` になる（`py_calculator.py` のガード内 `c = Calculator(...)` で実際に踏んだ）。
`is_main_guard` で降りないように修正し、退行例を `py_reassign.ar` の ⑪ に追加した。

**例題**: [`examples/interop/py_subscript.ar`](../examples/interop/py_subscript.ar) +
[`test_modules/py_subscript.py`](../examples/interop/test_modules/py_subscript.py)。
新しいエラー経路が無いため `_error` 例は無し（スライス代入 `a[1:2] = xs` は項目 4 のエラーになる）。

### [x] 4. スライス `a[1:2]` / `a[::2]`【実装済 2026-08-28】

- 対象: [`expressions.rs` `convert_expr()`](../src/python_converter/expressions.rs) の `py::Expr::Slice` アーム
- 現状: `slice expression is not supported` エラー。
- Arrow 側: `Expr::Slice { begin, end, step }` が実在（[`ast.rs:387`](../src/ast.rs#L387)）。添字式の内側で生成される想定。
- 変換方針: `py::Expr::Slice { lower, upper, step }` → `Expr::Slice { begin: lower.map(convert), end: upper.map(convert), step: step.map(convert) }`。`Subscript` のインデックスとしてそのまま入る。
- 難易度: 低。
- テスト: `xs[1:3]`, `xs[::2]`, `xs[:-1]`。

**実装結果**: 計画どおり 1 対 1 の写し替えで済んだ。rustpython の `ExprSlice` は
`lower` / `upper` / `step` を 3 つとも `Option` で持ち、省略部分は `None`。
Arrow の `Expr::Slice { begin, end, step }` も同じ形なのでそのまま変換できる。

**⚠ Arrow のスライス意味論は Python 互換だった**（18 ケースすべて CPython と出力一致）:
負のインデックス（`a[:-1]` / `a[-2:]`）・負のステップ（`a[::-1]` / `a[4:1:-1]`）・
範囲外の切り詰め（`a[1:100]`）・逆転した境界（`a[3:1]` → 空）・`str` / `tuple` への適用・
境界が定数でない式・スライス結果への再スライス。
`a[::0]` の `ValueError: slice step cannot be zero` は**文言まで一致**する。

**⚠ スライス代入 `xs[1:3] = [...]` は項目 3 と揃って初めて成立する**:
項目 3 が代入 target に**式**（`Expr::Subscript`）を置けるようにし、本項目がその index を
`Expr::Slice` にする。例題 ⑧ で固定した。

**例題**: [`examples/interop/py_slice.ar`](../examples/interop/py_slice.ar) +
[`test_modules/py_slice.py`](../examples/interop/test_modules/py_slice.py)。
新しいエラー経路が無いため `_error` 例は無し。

### [x] 5. クラス変数 `class C: count = 0`【実装済 2026-08-28】

- 対象: [`classes.rs` `convert_class()`](../src/python_converter/classes.rs) のクラス本体 `Assign`/`AnnAssign` アーム
- 現状: クラス直下の `x = value` を `FieldKind::Const`（不変・共有）に変換 → Python の可変クラス属性が const になる。`__` 始まりは無視。
- Arrow 側: 共有**可変**クラス変数は `FieldKind::StaticMut`（`static mut name: Type [= default]`、[`ast.rs:1003`](../src/ast.rs#L1003)）。共有不変は `Const`。
- 変換方針:
  - クラス直下の `x = value` および `x: T = value` を、Python 意味論（可変・共有）に合わせて `FieldKind::StaticMut` にマップする（`default: Some(...)`、`type_ann` は注釈があればそれ、無ければ `"Any"`）。
  - 定数として使いたいものと区別できないため、既定は可変（`StaticMut`）に倒す。
- 難易度: 低〜中。
- 懸念: `type_ann` は `Field` で必須（`String`）。注釈なしは `"Any"` で埋める。定数意図の属性も `StaticMut` になる（Python 上は可変なので忠実）。
- テスト: `class C: count = 0` 定義後にインスタンス/クラス経由で `count` を読み書き。

**実装結果**: `convert_class` のクラス本体 `Assign` / `AnnAssign` 両アームで
`FieldKind::Const` → `FieldKind::StaticMut` に変更しただけ（`type_ann` は注釈があればそれ、
無ければ `"Any"`）。以前は `Counter.count = ...` が
`TypeError: cannot assign to class variable 'count' (declared const)` で落ちていた。

**確認（17 ケース中 15 件 CPython 一致）**: クラス経由の読み取り／ドライバ側からの書き換え／
メソッド内からの読み書き（全インスタンス共有）／`self` 経由の読み取り／
可変オブジェクト（`items = []`）の中身の共有／注釈つきクラス変数。

**⚠ 残る意味差 1 件（2 ケース）— `self.x = ...` のインスタンス属性新設**:
Python の `self.count = 99` は**クラス属性を隠すインスタンス属性を新設**するので
`Counter.count` は変わらない。Arrow の `static mut` は**単一の記憶場所**でインスタンス側の層が
無いため、共有変数そのものを書き換える。

| | Arrow | CPython |
|---|---|---|
| `(self.count, Counter.count)` | `(99, 99)` | `(99, 102)` |
| その後の `Counter.count` | `99` | `102` |

⇒ **変換器では埋められないモデル差**（Arrow に「インスタンス属性の動的追加」が無い）。

**例題**: [`examples/interop/py_classvar.ar`](../examples/interop/py_classvar.ar) +
[`test_modules/py_classvar.py`](../examples/interop/test_modules/py_classvar.py)。
新しいエラー経路が無いため `_error` 例は無し。

### [x] 6. `*args`（可変長位置引数）【実装済 2026-08-28】

- 対象: [`classes.rs` `convert_params()`](../src/python_converter/classes.rs) + 本体の識別子書き換え
- 現状: `Param { name: "*args", variadic: false }` という不正なパラメータに化けている。
- Arrow 側: `Param.variadic = true`・名前 `"..."`、本体からは `local::args`（`Expr::LocalVar("args")`）で参照する（[`args.rs:196`](../src/interpreter/functions/args.rs#L196)）。
- 変換方針:
  - vararg を `Param { name: "...", variadic: true, mutable: true, type_ann: Some("list[Any]") }` に変更。
  - **関数本体を走査し、Python の vararg 名（例 `args`/`rest`）への `Ident` 参照を `Expr::LocalVar("args")` に書き換える**識別子リライトを追加する。
- 難易度: 中（本体リライトが必要）。
- 懸念: Python の `*args` はタプル、`local::args` はリスト。添字/反復は互換だが `tuple` 固有操作は差異あり。
- テスト: `def f(*xs): return xs[0]` を `f(10,20)` で呼び `10`。

### [x] 7. `**kwargs`（可変長キーワード引数）【実装済 2026-08-28】

- 対象: [`classes.rs` `convert_params()`](../src/python_converter/classes.rs) + 本体の識別子書き換え
- 現状（⚠ **起票時の記述。この見立ては外れていた** — 下の「実装結果」を見ること）:
  `**kwargs` をパラメータから除外。余剰キーワードは `kwargs` dict に自動注入される仕組みが既存
  （~~`execution.rs:143`~~ ← **アンカーは消滅**。その仕組みは #33 で削除済みで、
  `extra_kwargs` は捨てられていた）。既存例 [`py_additional_param.ar`](../examples/archived/py_additional_param.ar)。
- 変換方針:
  - Python の kwarg 名が `kwargs` 以外（例 `**opts`）の場合、本体の `Ident("opts")` を `Ident("kwargs")` に書き換える。
- 難易度: 中。
- 懸念: 余剰キーワードが 1 つも渡されないと `kwargs` 変数が未定義になり、本体参照で `NameError`。**空でも空 dict を束縛する**必要がある。
  ⚠ 実際の実装先は `execution.rs` ではなく [`args.rs`](../src/interpreter/functions/args.rs) の
  `bind_args_relaxed`（`kwargs_idx` 分岐）だった。
- テスト: `def f(**kw): return kw` を `f(a=1,b=2)` と `f()` の両方で呼ぶ。

**実装結果（項目 6・7 は同時に実施）**: 計画では「変換器 + interpreter の 1 箇所」だったが、
実際は **3 層**に手を入れないと動かなかった。

### ① 変換器（`python_converter`）

| Python | 生成する `Param` | 本体の参照 |
|---|---|---|
| `*xs` | `{ name: "...", variadic: true, type_ann: "list[Any]" }` | `xs` → `local::args` |
| `**opts` | `{ name: "**kwargs" }`（[`ast::PY_KWARGS_PARAM`](../src/ast.rs)） | `opts` → `**kwargs` |

- Arrow の可変長は**名前を持たず** `local::args` で参照する規約なので、Python 側の名前を
  **本体で差し替える**必要がある。変換後の AST を歩く再帰ウォーカは AST が大きく割に合わないので、
  **変換中に** `convert_expr` の `Name` アームで差し替える（[`param_rewrite.rs`](../src/python_converter/param_rewrite.rs) 新設）。
  状態はスレッドローカルのスタック（`supers.rs` と同じ方式）。入れ子 `def` は外側の差し替えを
  引き継ぐが、同名パラメータを持つ場合はそちらが勝つ。
- `**kwargs` は **番兵パラメータ名**を使う。Arrow の識別子に `*` は使えないので実ユーザの名前と
  衝突しない（Arrow の可変長が `"..."` を使うのと同じ考え方）。
  ⚠ **パラメータ名・束縛名・本体の参照をすべて同じ名前で揃える**こと。別名にすると
  リゾルバ／VM がスロットに解決できず `NameError: 'kwargs' is not defined` になる（実際に踏んだ）。
- ⚠ 番兵は**可変長パラメータより前**に置く（`bind_args_relaxed` は可変長を末尾として扱う）。

### ② 静的型検査（`type_check`）

`FnTypeParam` / `FnSig` は「個数が固定の引数列」しか表せないので、そのままだと
`f(1, 2, 3)` が `takes 1 argument(s) but 3 were given`、`f(x=1)` が
`has no parameter named 'x'` という**嘘のエラー**になる。

- モジュールメンバ（`collect_module_types`）: 引数の個数が開いている関数は
  **`params: None`**（呼び出し検査をしない）。
- メソッド／関数シグネチャ（`registry/builder.rs`）: 番兵を `params`・`required_count` から外し、
  開いているときは `variadic_type` を立てる。`call_check.rs` の個数照合 3 箇所で
  **`variadic_type.is_some()` なら上限なし**に変更。

### ③ 束縛（`bind_args_relaxed` — `import[py]` の関数だけが通る経路）

- 通常パラメータを埋めきったあとの**位置引数を `local::args` に積む**
  （Arrow のネイティブ呼び出しは `f(... = a, b)` と明示するが、Python は `f(a, b)`）。
- 余ったキーワード引数を dict にして番兵名で束縛する。
  ⚠ **1 個も無くても空 dict**（Python の `kw` は常に存在するので、省くと本体参照が `NameError`）。
- `*args` が空のときも `Value::None` ではなく**空リスト**（`for` / `len` が素直に動く）。
  ネイティブ `.ar` は別関数 `bind_args` を通るので、そちらの `None` 既定は**不変**。

**確認（17 ケース中 16 件 CPython 一致）**: `*args` の基本／空／`len`／添字／反復／通常引数との併用／
`**kwargs` の基本／空／`len`／添字／`keys()`／両方の併用／メソッドの `__init__`・通常メソッド。

**⚠ 残る差 1 件**: **`*args` の中身は list**（CPython は tuple）。添字・反復・`len` は同じだが、
そのまま表示すると括弧が違い、tuple 固有の操作もできない。Arrow の可変長引数がリストであるため。

**⚠ 実装中に見つかった Arrow 本体の制限 → ✅ 修正済み（2026-09-02・B7）**:
~~入れ子 `fn` から `*args` を参照すると VM に載らない~~
（`VmForceError: cannot compile function 'inner' to bytecode`）。
実測: `def outer(*xs): def inner(): return len(xs)` → `outer(1,2,3)` が `3` を返す。

> 原因は 2 段構えだった（[bug_fix.md](bug_fix.md) B7）:
> ① 自由変数の収集が `local::name` を**意図的に拾っていなかった**（ツリーウォークは
> スコープ鎖で見えていたので VM だけが落ちていた）／② `mut ...` のセル昇格で
> `Expr::LocalVar` のコンパイルが `slots` しか見ていなかった。
> ⇒ 例題 [`examples/basics/varargs_nested_fn.ar`](../examples/basics/varargs_nested_fn.ar) で固定済み。

**⚠ 定数の置き場所**: `PY_KWARGS_PARAM` は **`src/ast.rs`** に置く。
`crates/arrow-frontend`（VS Code 拡張の wasm）は `src/type_check` を取り込むが
`src/python_converter` は取り込まないので、変換器側に置くと**拡張のビルドだけが壊れる**
（`compare_wasm_frontend.ps1` が検出した）。

**例題**: [`examples/interop/py_varargs.ar`](../examples/interop/py_varargs.ar) +
[`test_modules/py_varargs.py`](../examples/interop/test_modules/py_varargs.py)。
新しいエラー経路が無いため `_error` 例は無し。

### [x] 8. `match` 文（値/ワイルドカードパターンのサブセット）✅ **実装済み（2026-09-19・C2）**

- 対象: [`statements.rs` `convert_stmt()`](../src/python_converter/statements.rs) の `py::Stmt::Match`
- 現状: `'match' statement is not supported` エラー。
- Arrow 側: `Stmt::Match { subject, arms }`、`MatchPattern::Case(Expr)`（`==` 比較）/ `IsType(String)`（型検査）、`case _:` はワイルドカード（[`ast.rs:492`](../src/ast.rs#L492)）。1 つの match 内で case と is の混在は不可。
- 変換方針:
  - Python の `case <リテラル/値>:` → `MatchPattern::Case(convert_expr)`、`case _:` → `MatchPattern::Case(Expr::Ident("_"))`。
  - クラスパターン・キャプチャ・シーケンス/マッピングパターン・OR パターン・ガード（`if`）は**明示エラー**にする。
- 難易度: 中。
- 懸念: Arrow の match は値等価/型検査のみ。Python の構造的パターンの大半は非対応（サブセット対応）。

### [x] 9. ジェネレータ（`def` + `yield`、サブセット）✅ **実装済み（2026-09-19・C3）**

- 対象: [`statements.rs`](../src/python_converter/statements.rs) の関数定義変換 + [`expressions.rs`](../src/python_converter/expressions.rs) の `Yield`
- 現状: `yield` 式を `yield expression ... is not supported` でエラー。
- Arrow 側: ジェネレータは `gen` キーワード=`Stmt::GenDef`、本体で `Stmt::Yield(Expr)`（[`ast.rs:676`](../src/ast.rs#L676),[`ast.rs:721`](../src/ast.rs#L721)）。呼び出しで `Value::Generator` を返す。
- 変換方針:
  - 関数本体に `yield` 文を含む `FunctionDef` は `Stmt::FnDef` ではなく `Stmt::GenDef` として生成し、`yield x` 文を `Stmt::Yield` に変換する。
  - `yield_type` は戻り注釈 `Generator[T]`/`Iterator[T]` から `T` を抽出、無ければ `None`。
  - `yield from` と yield 式の値利用（`x = yield`）は**明示エラー**。
- 難易度: 中。
- 懸念: `.send()`/双方向通信・`yield from` は非対応（サブセット）。

### [x] 10. 型エイリアス `type X = ...` ✅ **実装済み（2026-09-19・C4）**

- 対象: [`statements.rs`](../src/python_converter/statements.rs) の `py::Stmt::TypeAlias` + [`annotations.rs`](../src/python_converter/annotations.rs)
- 現状: `Ok(None)`（黙って無視）。
- Arrow 側: (a) `alias name: RHS`＝パース時展開の透過エイリアス。ただし**AST ノードは持たず**（`Stmt::Pass` を返し `parser.aliases` に登録）、変換器からは出力できない。(b) `Stmt::NewTypeDef { name, original }`＝名目的別型（[`ast.rs:814`](../src/ast.rs#L814)）。
- 変換方針（推奨: 変換器内エイリアステーブル）:
  - `type X = <型式>` を検出したら、変換器が保持するマップに `X → convert_annotation(rhs)` を登録し、以降の型注釈解決（`convert_annotation`/`map_type_name`）で `X` を展開する（`alias` と同等の透過展開を変換器内で行う）。
  - 単純名エイリアスに限り `NewTypeDef` へ出力する案もあるが、名目的別型のため型検査で偽陽性を生む懸念があり非推奨。
- 難易度: 中。
- 懸念: パラメータ化エイリアス（`type V = list[float]`）や値としての利用は限定的。透過 vs 名目的の意味差に注意。

### [x] 11. 三項演算子 `a if cond else b`【実装済 2026-08-28】

- 対象: [`expressions.rs` `convert_expr()`](../src/python_converter/expressions.rs) の `py::Expr::IfExp` アーム
- 現状: `inline 'if' expression is not supported` エラー。
- Arrow 側: `Expr::IfExpr { branches, else_body, return_type }`（[`ast.rs:413`](../src/ast.rs#L413)）。各ブランチ本体は `block_return` で値を返す。**`return_type: None` でも式として評価可能**（実機検証済み）。任意の式位置にネスト可能。
- 変換方針: `IfExp { test, body, orelse }` → `Expr::IfExpr { branches: [(convert(test), [Stmt::BlockReturn(convert(body), span)])], else_body: Some([Stmt::BlockReturn(convert(orelse), span)]), return_type: None }`。
- 難易度: 低。
- 検証: ✔実機（`if c -> int: block_return 1 else: block_return 2` および注釈なし版の双方が動作）。

**実装結果**: 計画どおり `convert_expr` の `py::Expr::IfExp` アームで Arrow の `if` 式へ写す。
Arrow の `if` 式は分岐本体が**文の列**なので、各アームを `BlockReturn(<値>)` 1 文だけのブロックにする。
`return_type: None`（`-> T` 注釈なし）でも式として評価できることを実機で確認済み。

**確認した位置（17 ケース・すべて CPython と出力一致）**: 素朴／入れ子（括弧つき）／
括弧なしの連鎖（右結合＝ elif 相当）／代入の右辺／呼び出し引数／リスト要素／dict の値／
`while` の条件式の中／アームの型が違う場合。

**⚠ 遅延評価が一致する**のが要点: Python の三項式は選ばれたアームしか評価しない。Arrow の `if` 式も
同じなので、副作用のある呼び出しをアームに置いたときの**評価回数まで揃う**（例題 ⑨ で固定）。

**例題**: [`examples/interop/py_ternary.ar`](../examples/interop/py_ternary.ar) +
[`test_modules/py_ternary.py`](../examples/interop/test_modules/py_ternary.py)。
新しいエラー経路が無いため `_error` 例は無し（アームの式が未対応構文ならその構文自身のエラーが出る）。

### [x] 12. `in` / `not in`（メンバシップ）【実装済 2026-08-28】

- 対象: [`expressions.rs`](../src/python_converter/expressions.rs) の `py::Expr::Compare` 変換（`convert_cmpop` の `In`/`NotIn` アーム）
- 現状: `'in' operator is not supported in expression context` エラー。
- Arrow 側: `BinOp::In` / `BinOp::NotIn` が実在（[`ast.rs:248`](../src/ast.rs#L248)）。**ソース構文も Python と同一**（`x in xs` / `x not in xs`）。
- 変換方針: `CmpOp::In` → `Expr::BinOp{ op: In }`、`CmpOp::NotIn` → `Expr::BinOp{ op: NotIn }`。単一 BinOp で表現できる。
- 難易度: 低。
- 検証: ✔実機（`2 in [1,2,3]`→True、`9 not in [1,2,3]`→True）。

**実装結果**: `convert_cmpop` で `CmpOp::In => BinOp::In` / `CmpOp::NotIn => BinOp::NotIn` を返すだけ。

**⚠ コンテナごとの意味も Python と一致**（11 ケース CPython 出力一致）:
list / tuple / set は**要素**、dict は**キー**、str は**部分文字列**。
条件式・`and` との組み合わせ・ループ内フィルタも確認済み。

**例題**: [`examples/interop/py_membership.ar`](../examples/interop/py_membership.ar) +
[`test_modules/py_membership.py`](../examples/interop/test_modules/py_membership.py)。
新しいエラー経路が無いため `_error` 例は無し。

### [x] 13. `is` / `is not`（識別比較）— ★文法差異に注意★【実装済 2026-08-28】

- 対象: [`expressions.rs`](../src/python_converter/expressions.rs) の `py::Expr::Compare` 変換
- 現状: `'is' operator is not supported` エラー。
- **文法差異（重要）**:
  - Python の `is`/`is not` は**識別比較（オブジェクト同一性）**。
  - Arrow の `is` キーワードは**別物** — `expr is TypeName` という**型ガード**（`Expr::IsType`、`isinstance` 相当。実機 `x is int`→True）。したがって Python の `is` を Arrow の `is` に写すと**誤変換**になる。
  - Python の識別比較に対応する Arrow 演算子は `===`（`BinOp::RefEq`、参照等値。実機で `a===b`（別オブジェクト同値リスト）=False、`a===c`（同一オブジェクト）=True）。`!==`（RefNotEq）は**存在しない**。
- 変換方針:
  - `x is y` → `Expr::BinOp{ op: RefEq }`。
  - `x is not y` → `Expr::UnaryOp{ Not, BinOp{ RefEq } }`（`!==` が無いため単項 `not` で包む）。
  - `x is None` / `x is not None` も同様（実機で `x === None`→True、`not (y === None)`→True）。
  - 実装上は `convert_cmpop`（`BinOp` を返す）では `is not` の Not ラップを表現できないため、`Compare` アーム側で `In`/`NotIn`/`Is`/`IsNot` を特別扱いする。
- 難易度: 低〜中。
- 懸念: Python の小整数/文字列インターン等の `is` 挙動差はあるが、一般用途（`x is None`・オブジェクト同一性）は `===` で一致。

**実装結果**: 計画どおり `Compare` アーム側で処理した（`convert_cmpop` には置けない。
Arrow に `!==` が無く `is not` は `Not(RefEq)` ラップが要るので `BinOp` 1 個では表せない）。
`convert_cmpop` の `Is`/`IsNot` は到達しない内部エラーに変えてある。

**⚠ 名前の衝突**: Arrow にも `is` キーワードがあるが**型ガード**（`x is int`）で別物。
Python の `is` は `===`（`BinOp::RefEq`）に写す。

**一致した形（11 ケース）**: `x is None` / `x is not None`（最頻出）・デフォルト値ガード・
別名（`b = a` のあと `a is b` → True）・別々に作った同値オブジェクト（False）・
インスタンスの別名・`f is True`・`and` との組み合わせ。
⚠ 別名が True になるのは、`import[py]` の関数が **Python の値渡し規則（deep copy しない）** を
保っているため。純 Arrow の `mut b = a` は deep copy されるので同じにはならない。

**⚠ 残る意味差（2 ケース・実測）— 不変プリミティブのインターン**:
Arrow の `===` は str / int を**値で**比べるが、CPython の `is` はオブジェクト識別なので
**インターンの有無**に依存する。

| 式 | Arrow | CPython |
|---|---|---|
| `(a+b) is "hi"` 相当（計算で作った str） | `True` | `False` |
| `(500+500) is 1000` 相当（256 超の int） | `True` | `False` |

⇒ **エラー化していない**。これは CPython 自身が `SyntaxWarning: "is" with a literal` で
警告する使い方の系列（本来 `==` を使う場面）であり、**Arrow の答えの方が書き手の意図に近い**。
モジュール単位変換では 1 箇所の拒否が import 全体を殺すので、警告相当を硬いエラーにするのは
釣り合わない。将来「警告を出す」方向なら足せる。

**例題**: [`examples/interop/py_identity.ar`](../examples/interop/py_identity.ar) +
[`test_modules/py_identity.py`](../examples/interop/test_modules/py_identity.py)
（13 ケース中 11 件 CPython 一致・⑤ の 2 件が上記の差）。

### [x] 14. `del` 文（警告付き無視）✅ **実装済み（2026-09-18・C1）**

- 対象: [`statements.rs` `convert_stmt()`](../src/python_converter/statements.rs) — 新規 `py::Stmt::Delete` アーム
- 現状: 汎用 catch-all エラー `unsupported Python statement`。
- 方針（ユーザー指示）: **警告を出したうえで無視**（ローカルスタックの破棄に任せる）。`del <name>` は変数束縛の削除であり、Arrow ではスコープ終了時に破棄されるため無視でおおむね許容。
- 実装: `Delete { targets }` の各ターゲットについて警告を出して `Ok(None)` を返す。変換器に警告チャネルが無いため、当面 `eprintln!("Warning: ...")`（main.rs の型検査警告と同じ stderr 出力）で対応。将来は警告収集ベクタの導入を検討。
- 難易度: 低。
- 懸念（要判断）: `del d[k]`（Subscript）・`del obj.attr`（Attribute）は**意味のある削除**であり、無視すると挙動が失われる（警告があってもエラー）。→ **Name ターゲットのみ警告付き無視、Subscript/Attribute は明示エラー**を推奨（あるいは `d.pop(k)` 等への変換を別途検討）。

### [x] 15. 複数代入 `a = b = c` ✅ **実装済み（2026-09-19・D2）**

- 対象: [`statements.rs`](../src/python_converter/statements.rs) の `Assign` アーム（現在 `targets.len() != 1` でエラー）
- 現状: `multiple assignment targets are not supported` エラー。
- 方針（ユーザー指示）: 単文に分割（`a = c` と `b = c`）。
- 実装: `convert_stmt` が複数文を返せるようにする（戻り値の `Vec<Stmt>` 化、または `convert_stmts` 側で展開）。各ターゲットについて再代入ロジック（🟢2）に従い `Mut`/`Assign` を生成。
- 難易度: 中（複数文返却の配管）。
- 懸念（限定的）: RHS が **mutable 値を指す変数/式**なら、Arrow の代入は参照を共有するためエイリアスは崩れない（ユーザー確認済み。実機でも `let c = a; a === c`→True）。残る差異は **`a = b = <新規リテラル>`**（例 `a = b = []`）のみ — Python は単一オブジェクトを共有するが分割 `a=[]; b=[]` は別オブジェクトになる。~~この稀なケースが問題なら一時変数化 `__t=[]; a=__t; b=__t` で回避可能。~~
  ⚠⚠ **この見立ては失効した（2026-09-19・実装時に判明）**。Arrow は **代入で複製する**
  （bug_fix.md B8 / B9 / L4「格納も複製する」—— この coverage を書いたあとに決まった規則）。
  一時変数を挟んでも `a` と `b` は**別オブジェクト**になる。純 Arrow で再現する
  **モデル差**で、変換器では埋められない。

### [x] 16. 連鎖比較 `a < b < c`【実装済 2026-08-28】

- 対象: [`expressions.rs`](../src/python_converter/expressions.rs) の `Compare` アーム（現在 `ops.len() != 1` でエラー）
- 現状: `chained comparisons are not supported` エラー。
- 方針（ユーザー指示）: `and` で分割（`a < b and b < c`）。
- 実装: `Compare { left, ops, comparators }` を隣接ペアに展開し `Expr::BinOp{ And }` で連結。`a op1 b op2 c` → `(a op1 b) and (b op2 c)`。式のまま完結（文分割不要）。
- 難易度: 低。
- 懸念: `and` 展開で中間オペランド `b` が2回評価される（副作用のある中間式で差異）。→ **ユーザー方針によりこの副作用は許容**。

**実装結果**: 計画どおり隣接ペアを `and` で連結した（`a < b < c` → `(a < b) and (b < c)`）。
併せて、項目 13 で `Compare` アームに直書きしていた `is` / `is not` の特別扱いを
`build_comparison` に切り出し、**連鎖の各ペアでも効く**ようにした。

⚠ オペランドは**1 回だけ変換して clone で使い回す**。同じ式を 2 回 `convert_expr` に通すと、
将来ノード ID を振るようになったときに別ノードになってしまう。

**⚠⚠ 短絡の挙動は CPython と一致する**: Arrow の `and` も短絡するので、
`100 < x < side_len()` で `100 < x` が偽なら `side_len()` は評価されない（例題 ⑦-a で固定）。

**✅ 中間オペランドの二重評価は解消した（2026-09-19・D6）— CPython と完全一致**:

脱糖を **2 通り**に分けた。振り分けは**中間オペランドに副作用があるか**だけで決まる。

| 中間オペランド | 脱糖 | 理由 |
|---|---|---|
| 素の名前・定数（`0 < x < 10` — 圧倒的多数） | 従来どおり `and` 連結 | 2 回読んでも観測できない。命令を増やす理由が無い |
| 副作用がある（呼び出し・添字・属性 …） | **早期脱出のブロック式** | 1 回だけ評価する必要がある |

```text
a < f() < c
  →  block->bool:
         mut __py_cmp_0 = f()          # 中間は 1 回だけ
         if not (a < __py_cmp_0):
             block_return False        # ← ここで抜けるので c は評価されない
         block_return __py_cmp_0 < c
```

⚠⚠ **ブロック式はその場に埋め込む**（文へ持ち上げない）。持ち上げると
`while 0 < f() < 10:` が 1 回しか評価されない・`p and (0 < f() < 10)` で `p` が偽でも
`f()` が走る、という形で**黙って評価回数が変わる**。`Expr::Block` は VM コンパイラの
**一般の式ディスパッチ**が扱うので、条件式の中でも内包表記の中でもそのまま置ける。

⚠ 一時変数を作るのは「**2 回読まれる（＝中間）**」かつ「**読むと副作用がある**」ものだけ。
末尾は使う直前に評価する位置なのでその場で使う。
**先頭は副作用があれば退避する** —— ⭐ ここを「1 回しか読まないから」で素通しすると
**評価順序が壊れる**（先に積んだ中間の一時変数が先に走り、`v(a) < v(b) < v(c)` が
`b a c` の順になる。実測で踏んだ）。

⭐ **素の名前を退避しなくてよい根拠**は、変換器が `global` / `nonlocal` を明示エラーに
していること（群5）。呼び出しが呼び出し元のローカル名を書き換える経路が無いので、
`a < f() < b` の `a` を後ろで読んでも同じ値になる。

⚠ 一時変数を作っても**同一性（`is`）は動かない** — 呼び出し結果の束縛は複製しない
（実測。例題 ⑬）。

⚠ 検査は例題 [`py_chained_compare.ar`](../examples/interop/py_chained_compare.ar) の
⑦〜⑬（短絡 / 評価回数 / 評価順序 / `while` / `and`・`or` の右辺 / 三項 / 内包表記 / 同一性）。
**21 項目すべて CPython と一致**を実測済み。

**確認（12 ケース中 11 件 CPython 一致）**: 基本形／3 段の連鎖／演算子混在（`<=` と `<`、`==` の連鎖）／
`and` との組み合わせ／連鎖でない比較（`is not` の特別扱いを壊していないこと）／条件式／短絡。

**例題**: [`examples/interop/py_chained_compare.ar`](../examples/interop/py_chained_compare.ar) +
[`test_modules/py_chained_compare.py`](../examples/interop/test_modules/py_chained_compare.py)。
新しいエラー経路が無いため `_error` 例は無し。

### [x] 17. 内包表記 → `for` 式 + `loop_yield`【実装済 2026-08-28 / list・set】

- 対象: [`expressions.rs`](../src/python_converter/expressions.rs) の `ListComp`/`SetComp`/`DictComp`/`GeneratorExp` アーム
- 現状: `comprehensions are not supported` エラー。
- Arrow 側: `Expr::ForExpr { target, iter, body, return_type }` + `Stmt::LoopYield`（[`ast.rs:422`](../src/ast.rs#L422)）。実機で `for x in xs -> list[int]: if cond: loop_yield x*x` → `[4,16]` 確認。
- 方針: リスト内包 `[expr for x in it if cond]` → `Expr::ForExpr { target:"x", iter:convert(it), body:[If{[(cond,[LoopYield(expr)])],None}]（if 無しなら [LoopYield(expr)]）, return_type:Some("list[Any]") }`。
- 難易度: 中。
- **多重 for（検証済み・対応可能）**: `[expr for x in xs for y in ys if cond]` は「外側 for **式** + 内側 for **文** + `loop_yield`」で**フラットなリスト**になる（`loop_yield` は入れ子 for 文・if 文を透過して最外の for 式のアキュムレータへ積まれる）。実機で `[11,21,12,22]`（2重）・`[111,121,112,122]`（3重）・フィルタ付き `[22,12]` を確認。
  - マッピング: 先頭 generator → 外側 `Expr::ForExpr`、2つ目以降の generator → body 内の入れ子 `Stmt::For`、各 generator の `ifs` → `Stmt::If` ラップ、`elt` → 最深部の `Stmt::LoopYield`。
- 懸念（残り）:
  - set 内包は結果の set 化（`set(...)`、set は 🟢22 で対応）、dict 内包は dict 化（ペア構築→dict）が別途必要。
  - generator 式は遅延評価だが ForExpr は即時（list 構築）。async 内包（`async for`）は非対応。
  - → 単一 for / 多重 for のリスト内包を対応。set/dict/generator/async は追加検討 or 明示エラー。

**実装結果**: 計画どおり `for` 式 + `loop_yield` に脱糖した。ただし**同時に Arrow 側の
言語仕様としても内包表記を実装**した（ユーザー指示）。

**★ 脱糖器は 1 箇所だけ**: [`ast::build_list_comprehension`](../src/ast.rs)。
Arrow のネイティブ構文（`parse_comprehension_tail`、[`src/parser/exprs.rs`](../src/parser/exprs.rs)）と
Python からの変換（`ListComp` / `SetComp` アーム）が**同じ関数**を通るので、
生成される AST は必ず同一になる。
`frontend_tests/parser_tests.rs::test_python_list_comprehension_matches_native_ast` で固定した。

生成形（`[elt for a in xs if c1 for b in ys if c2]`）:

```text
ForExpr { target: "a", iter: xs, return_type: Some("list[Any]"), body: [
    If c1: [ For b in ys: [ If c2: [ LoopYield(elt) ] ] ]
]}
```

- **先頭の節だけが `Expr::ForExpr`**。2 つ目以降は本体の中のふつうの `Stmt::For`。
- `loop_yield` は入れ子の `for` 文 / `if` 文を**透過して最外の `for` 式へ積まれる**ので、
  多重ループでも結果は**平坦な 1 本のリスト**になる。
- 要素型は付けない（`list[Any]`）。`->list[T]` にすると `loop_yield` の実行時型検査（#35）が
  走ってしまい、内包表記だけ他と違う厳しさになるため。
- **セット内包**は「リスト内包の結果を `set(...)` に通す」形に脱糖する（Arrow の `set()` は
  リストを受け取れる）。⇒ **項目 22 で残していた set 内包の制限はこれで解消**した。

**確認（12 ケース・すべて CPython と出力一致）**: 基本形／フィルタ／フィルタ複数／多重 `for`／
多重 `for` + 各フィルタ／`range`／任意の要素式／内包表記の入れ子／呼び出し引数内／セット内包。

**⚠ 未対応（どちらも明示エラー・FUTURE_FEATURE.md §4 (4) に方針を記録）**:
- **辞書内包 `{k: v for ...}`** — `for` 式が作れるのはリストだけで、辞書には
  「ペアのリストから dict を作る」手段が無い（`dict(pairs)` は `'dict' object is not callable`）。
  ⇒ **先に `dict()` コンストラクタを用意するのが筋**。
- **ジェネレータ式 `(v for v in xs)`** — **遅延評価**。リスト内包と同じ脱糖にすると先行評価になり、
  無限ジェネレータや副作用の回数が変わる。「黙って別物にする」より明示エラーを選んだ。

**例題**: Arrow ネイティブ = [`examples/collections/comprehension.ar`](../examples/collections/comprehension.ar) /
[`comprehension_error.ar`](../examples/collections/comprehension_error.ar)、
Python = [`examples/interop/py_comprehension.ar`](../examples/interop/py_comprehension.ar) /
[`py_comprehension_error.ar`](../examples/interop/py_comprehension_error.ar)。

**⚠ 項目 22 の `_error` 例題は削除した**: set 内包が通るようになり、専用のエラー文言が
存在しなくなったため（`py_set_error.ar` / `py_setcomp_error.py`）。
`compare_outputs.ps1` がこの陳腐化を検出した。

### [x] 18. 定数タプル【実装済 2026-08-28 / ただし現構成では到達しない経路】

- 対象: [`expressions.rs` `convert_constant()`](../src/python_converter/expressions.rs) の `Constant::Tuple` アーム
- 現状: `constant tuple is not supported` エラー。
- Arrow 側: `Expr::Tuple(Vec<Expr>)` 実在。
- 方針: `Constant::Tuple(Vec<Constant>)` の各要素を定数変換して `Expr::Tuple` を構築。
- 難易度: 低。

**⚠⚠ 調査結果: このアームは現在の構成では到達しない**。
`Constant::Tuple` を作るのは rustpython の `ConstantOptimizer` だけで、それは
`constant-optimization` フィーチャ有効時にしか実装されず、`Suite::parse` は畳み込みをしない。
通常のタプル `(1, 2)` は**常に** `py::Expr::Tuple` として来る（そちらは元から対応済み）。
6 通りの書き方（代入・デフォルト引数・添字・注釈付き・return・型注釈つき return）で確認済み。

**実装結果**: 将来フィーチャを有効にしても黙って壊れないよう、`convert_constant` から
`constant_value_to_expr(&py::Constant)` を切り出して**再帰変換**を実装した（入れ子の定数タプルも通る）。
例題は「実際に通る経路」（`Expr::Tuple`）を 16 ケースで固定した（CPython と出力一致）。

**⚠⚠ 検査中に Arrow 本体側のタプルの穴を 3 つ発見 → ✅ 3 件とも修正済み（2026-09-03）**:

1. ~~タプルを dict のキーにすると黙って消える~~ → **B1 で修正**（`IndexMap<HKey, Value>` +
   全 `Value` の既定ハッシュ）。実測: `{(1,2): "x"}` は `len` 1・`d[(1,2)]` → `x`。
2. ~~タプル同士の `+`（連結）が未対応~~ → **B5 で修正**。実測: `(1,2) + (3,)` → `(1, 2, 3)`。
3. ~~`list` の `==` が値比較でない~~ → **B2 で修正**（等値を「値の同一性」と
   「式としての比較」に二層化）。実測: `[1,2] == [1,2]` → `True`。

> 詳細は [bug_fix.md](bug_fix.md) の B1 / B2 / B5。
> ⚠ B1 は「使えないキーは**仕様として禁止**し必ず `TypeError`」という規則も同時に決めている。

**例題**: [`examples/interop/py_tuple.ar`](../examples/interop/py_tuple.ar) +
[`test_modules/py_tuple.py`](../examples/interop/test_modules/py_tuple.py)。
到達しないアームなので `_error` 例は無し。

### [x] 19. f-string【実装済 2026-08-28 / 書式指定を除く】

- 対象: [`expressions.rs`](../src/python_converter/expressions.rs) の `py::Expr::JoinedStr` アーム
- 現状: `f-strings are not supported` エラー。
- Arrow 側: f-string を **`"lit" + str(expr) + "lit"`** の左結合 `BinOp::Add` 連結に脱糖する（`desugar_fstring` [`exprs.rs:592`](../src/parser/exprs.rs#L592)）。実機 `f"hi {name} number {n}"` → `hi bob number 5` 確認。
- 方針: Python `JoinedStr { values }` を同形へ変換。各 `Constant(str)` → `Expr::Str`、各 `FormattedValue{value}` → `Expr::Call{ func:Ident("str"), args:[convert(value)] }`。全体を `BinOp::Add` で連結。
- 難易度: 低〜中。
- 懸念: 書式指定 `{x:.2f}`（format_spec）・変換 `!r`/`!s`（conversion）は `str()` 単純ラップでは再現不可。書式なし f-string を対応し、format_spec 付きは追加検討 or 明示エラー。

**実装結果**: `desugar_fstring`（[`src/parser/exprs.rs`](../src/parser/exprs.rs)）と**同形**に脱糖した。
リテラル片はそのまま `Expr::Str`、埋め込み式は `str(...)` 呼び出しで包み、左結合の
`BinOp::Add` で連結する。`f""` は空文字列。

**確認（14 ケース・すべて CPython と出力一致）**: 基本形／埋め込みのみ／空／リテラルのみ／
隣接する埋め込み／`{{` `}}` のリテラル波括弧／埋め込みが演算・呼び出し・属性アクセス・添字／
`!s` / `!r`／f-string の結果をさらに f-string へ。

**⚠ 変換フラグは計画より広く対応できた**: 計画では「conversion 付きは当面 Err」としていたが、
`!s` → `str()`、`!r` → `repr()` は**どちらも Arrow に組込がある**のでそのまま写せる。
明示エラーにしたのは `!a`（ascii。相当する組込が無い）だけ。

**⚠ 未対応（言語機能の不足）: 書式指定 `{x:.2f}`**:
Arrow に「値を書式付きで文字列化する」構文・組込が無いため、`format_spec` 付きは**明示エラー**。
`{x:>10}` / `{n:,}` / `{n:04d}` / `{n:x}` など**書式指定ミニ言語全般**が同じ扱い。
⇒ 将来の実装方針（`format(value, spec)` 組込を足す案／Arrow 自身に補間構文を入れる案、
および「どこまでを仕様にするか先に決める」という留意点）は
[`implementation_logs/FUTURE_FEATURE.md`](FUTURE_FEATURE.md) §4 (3) に残した。
⚠ **モジュール単位変換なので、書式指定を 1 箇所でも含む `.py` は import 全体が落ちる**。
f-string を多用する実在モジュールを読むうえで、これが現状いちばん効く制約。

**例題**: [`examples/interop/py_fstring.ar`](../examples/interop/py_fstring.ar) +
[`test_modules/py_fstring.py`](../examples/interop/test_modules/py_fstring.py)。

**✅ 追記（2026-10-12・python_builtins_plan.md のタスク 3-4）**: 書式指定と `!a` も対応した。`{x:spec}` は組み込みの
`format(x, spec)`（書式指定の小言語を CPython と同じに実装）、`!a` は `ascii()`、書式のない `{x}` は `format(x)`
（`__format__` を持つクラスはそれが呼ばれる）へ写す。上の「未対応」は解消。変換のエラーにする形が無くなったので
`py_fstring_error.ar` は削除した。通る形は [`examples/interop/py_format.ar`](../examples/interop/py_format.ar)。

### [x] 20. デコレータ `@decorator`【実装済 2026-08-27】

- 対象: [`statements.rs`](../src/python_converter/statements.rs) の `FunctionDef` アーム + [`classes.rs`](../src/python_converter/classes.rs)（クラス／メソッドの計3箇所のエラー分岐）
- 現状: `decorators are not yet implemented` エラー（関数・クラス・メソッド）。
- Arrow 側: **`@decorator fn` / `@decorator class` を実装済み**。`Stmt::FnDef.decorators` / `Stmt::ClassDef.decorators`（`Vec<Expr>`）に保持し、インタープリタが逆順適用（[`definitions.rs:82`](../src/interpreter/exec/definitions.rs#L82)）。メソッドデコレータも対応（[`definitions.rs:509`](../src/interpreter/exec/definitions.rs#L509)）。実機で関数デコレータ・スタックデコレータの動作を確認。
- 方針: Python の `decorator_list` を各々 `convert_expr` して `decorators` フィールドへ格納。3箇所のエラー分岐を削除。
- 制約: Arrow は `@` の直後が `fn`/`class` のみ（Python も関数/クラスのみで一致）。デコレータ関数は `fn d(let f: function) -> function:` 形のシグネチャが必要。
- 難易度: 低。
- 検証: ✔実機（`@log`、`@double_log @log` が正しく動作）。

**実装結果**: [`decorators.rs`](../src/python_converter/decorators.rs) を新設し、`convert_decorators()` で
`decorator_list` を 2 つに振り分ける形にした（単純な素通しでは不十分だった）:

- **通常のデコレータ** → `FnDef.decorators` / `ClassDef.decorators`（`convert_expr` で変換）。
  `@f(x)` 形のデコレータファクトリもそのまま通る。
- **定義種別マーカ** → Arrow のフラグに振り替える。⚠ Arrow には `staticmethod` /
  `classmethod` という**組込関数が存在しない**ため、素通しすると実行時 `NameError` になる。
  - `@staticmethod` → `is_static`（Arrow の `static fn`）
  - `@classmethod` → `is_class_method`（Arrow の `class_method fn`。第 1 引数にクラス自身）
  - `@abstractmethod` / `@abc.abstractmethod` → `is_abstract`（本体はそのまま残す）
- **明示エラー**: `@property` / `@cached_property` / `@x.setter` / `@x.getter` / `@x.deleter`
  （Arrow にプロパティ構文が無い）、モジュール直下の `@staticmethod` 等、
  `@staticmethod` と `@classmethod` の併用。

**意味差（要留意）**: Arrow の `static` / `class_method` は**クラス経由でしか呼べない**
（インスタンス経由は `AttributeError`：[`method_call.rs`](../src/interpreter/classes/method_call.rs) の
`static_method_names` 判定）。Python は `obj.stat()` も許すので、ここだけ差が残る。

**例題**: [`examples/interop/py_decorators.ar`](../examples/interop/py_decorators.ar)（成功・CPython と出力一致を突き合わせ済）/
[`examples/interop/py_decorators_error.ar`](../examples/interop/py_decorators_error.ar)（明示エラー 3 種）。

**† 実装中に見つかった別バグ（本項目の外）** — 2026-09-18 に再トリアージ:

1. **⚠ まだ生きている。ただし範囲も症状も起票時と違う**（A7 で実測し直した）。
   - 起票時の記述「`mut` パラメータが入れ子 `fn` にキャプチャされない（**None になる**）」の
     うち、**int などの値は B3 で直った**。実測: 純 Arrow `fn outer(mut n: int)` の
     入れ子捕捉は `42`、`.py` 経由も `42`。
   - **残っているのは「関数値の `mut` パラメータ」**で、症状も `None` ではなく
     **`NameError: 'f' is not defined`**:
     ```python
     def deco(f):
         def wrapper(x): return f(x)   # NameError: 'f' is not defined
         return wrapper
     ```
   - 純 Arrow では `fn deco(let f: function)` なら**通る**（実測 15）。`mut f: function` は
     静的検査（`CallMutParamWithImmutableArg`）で**呼び出しすら通らない**。
     変換器は全パラメータを `mutable: true` にするので、必ず `mut` 側に落ちる。
   - ⇒ **Python で最も普通の「クロージャで包むデコレータ」が使えない**点は起票時のまま。
     `py_decorators.py` のケース 3（`always42`）は `f` を捕捉しない形に**避けて**ある。
   - ⚠ 解消には **INF-D（静的検査の食い違い）と本件（実行時の捕捉）の両方**が要る。
     転送パターン（`inner(*args, **kwargs)`）まで含めた成立条件は
     [PYTHON_CONVERTER_LOG.md](PYTHON_CONVERTER_LOG.md) §3 フェーズ G を参照。
2. ~~モジュール直下で同じモジュールの関数を「呼ぶ」ことができない~~
   → **✅ B6 で修正済み**（2026-09-02・案 A、速度回帰を承知で採用）。
   実測: `.py` の `TOP = helper(41)` が `42` になる。

### [x] 21. `...`（Ellipsis）→ 文位置は `pass`【実装済 2026-08-28】

- 対象: [`statements.rs`](../src/python_converter/statements.rs) の `py::Stmt::Expr` アーム（中身の Ellipsis 判定）
- 現状: `Constant::Ellipsis` を式として `Expr::None` に変換（黙って None 化）。
- 方針（ユーザー提案）: **文としての `...`**（スタブ本体の `...`）を `Stmt::Pass` に読み替える。`Expr` 文で中身が `Constant::Ellipsis` なら `Stmt::Pass` を返す。
- 難易度: 低。
- 懸念: **値位置の `...`**（`x = ...`、`Callable[..., int]`、`a[...]`）は文（pass）にできない。値位置は現状どおり `Expr::None` を維持（**副作用が無いためユーザー承認済み・変更不要**）。文位置のみ pass 化。

**実装結果**: `convert_stmt` の `py::Stmt::Expr` アームで、中身が `Constant::Ellipsis` なら
`Stmt::Pass` を返すようにした。以前は `Stmt::Expr(Expr::None)`（None を評価して捨てる式文）だった。

**⚠ これは「挙動」ではなく「AST の形」の修正**: どちらでも実行結果は同じ（`...` は何もしない）。
`pass` に読み替えることで、Arrow のパーサが `pass` に対して作る形と揃う。
⇒ 検証は例題の出力ではなく **AST の形**で行った:
`frontend_tests/parser_tests.rs::test_python_statement_ellipsis_becomes_pass`。

**⚠ 値位置は据え置き（承認済みの仕様）**: `x = ...` は `Expr::None` のまま。
Arrow に `Ellipsis` 値が無いため。⇒ **そこだけ CPython と表示が違う**（CPython は `Ellipsis`）。
副作用が無いので許容。**文位置の変更が値位置に波及していない**ことを
`test_python_value_ellipsis_stays_none` で固定した。

**確認（9 ケース中 8 件 CPython 一致・残り 1 件が上記の値位置）**: 関数のスタブ本体／
型注釈つきスタブ／クラスの空本体／メソッドのスタブ／`if` の枝／ループ本体／値位置。

**例題**: [`examples/interop/py_ellipsis.ar`](../examples/interop/py_ellipsis.ar) +
[`test_modules/py_ellipsis.py`](../examples/interop/test_modules/py_ellipsis.py)。
新しいエラー経路が無いため `_error` 例は無し。

### [x] 22. 集合リテラル `{1, 2, 3}` / set 内包【実装済 2026-08-28・内包は項目 17 で完了】

- 対象: [`expressions.rs`](../src/python_converter/expressions.rs) の `py::Expr::Set` アーム（＋ `SetComp`）
- 現状: `set literal is not supported` エラー。
- Arrow 側: **set 型は実在**（`Expr::Set(Vec<Expr>)`、`set()` コンストラクタ、`set_type.rs`）。実機で `{1,2,3,2}`→`{1, 2, 3}`、`2 in s`→True、`set()`→空集合 を確認。
- 方針: `py::Expr::Set { elts }` → `Expr::Set(elts.map(convert))`。set 内包は `set(<for式>)` 相当（ForExpr を set 化）。
- 難易度: 低（リテラル）〜中（内包）。
- 補足: ユーザーの「set 型が無いかも」という想定に反し、**Arrow は set をサポート**していた（実機確認済み）。

**実装結果**: セットリテラルは `convert_expr` の `py::Expr::Set` アームで要素を順に変換して
`Expr::Set` に積むだけ（13 ケース CPython 出力一致）。リテラル／重複除去／単要素／`set()` の空集合／
メンバシップ／`len`／`add`／要素が式／リスト内の入れ子／tuple 要素／str 要素を確認。

**⚠ 空セットは `set()`**（`{}` は空辞書）。これは Python の規則そのままなので、
空セットが `py::Expr::Set` として来ることはない。

**set 内包 `{x for x in xs}` は項目 17 で解消済み**（2026-08-28）。
本項目の時点では `SetComp` を独立アームに分けて専用のエラー文言にしていたが、
項目 17 で `set(<for 式>)` への脱糖が入り**通るようになった**ため、その `_error` 例題は削除した。
⇒ 集合内包の例題は [`examples/interop/py_comprehension.ar`](../examples/interop/py_comprehension.ar) の ⑦。

**⚠ セットの repr 順は当てにしないこと**: CPython は文字列のハッシュを実行ごとに
ランダム化するので `{"a","b","c"}` の表示順は**実行のたびに変わる**。例題では int / tuple の
セットだけを表示し、str のセットはメンバシップで確認している。

**例題**: [`examples/interop/py_set.ar`](../examples/interop/py_set.ar) +
[`test_modules/py_set.py`](../examples/interop/test_modules/py_set.py)。
⚠ **`py_set_error.ar` / `py_setcomp_error.py` は実在しない**（項目 17 で set 内包が
通るようになったので削除済み。`compare_outputs.ps1` がこの陳腐化を検出した）。
集合内包の例題は [`py_comprehension.ar`](../examples/interop/py_comprehension.ar) の ⑦。

### [x] 23. walrus 演算子 `:=` ✅ **実装済み（2026-09-19・D4）**

- 対象: [`expressions.rs`](../src/python_converter/expressions.rs) の `py::Expr::NamedExpr` アーム（＋文レベルの補助文注入）
- 現状: `walrus operator ':=' is not supported` エラー。
- 方針（ユーザー指示）: **2文に分割**。`(x := expr)` を、先行する代入文 `x = expr`（🟢2 の再代入ロジック）＋ 元の式位置での `x` 参照に変換。
  - 例: `if (n := len(xs)) > 10:` → `n = len(xs)` を if の前に出し、条件を `n > 10` にする（＝代入演算子＋左辺値を使った比較文）。
- 難易度: 中（式コンテキストから囲みスコープへ文を注入する仕組みが必要。🟢15 複数代入と共通の配管）。
- 懸念: if/while の条件など**文レベルの walrus は素直**。内包表記内や深いネスト式内の walrus は注入位置の決定が要る。

### [x] 24. bare `*`（キーワード専用引数の区切り）【実装済 2026-08-28】

- 対象: [`classes.rs` `convert_params()`](../src/python_converter/classes.rs)（既に概ね対応済み）
- 背景: `def f(a, *, b)` の bare `*` は rustpython では「vararg なし＋`kwonlyargs`」として表現され、`convert_params` は `kwonlyargs` を通常引数へ平坦化している（＝bare `*` は実質無視済み）。
- 方針（ユーザー指示）: bare `*` は**無視して引数リストを切り詰める**（キーワード専用引数を通常引数として平坦化）。現状挙動を正式化・確認する。
- 難易度: 低（ほぼ現状どおり）。
- 懸念: Python のキーワード専用引数は位置渡し不可だが、平坦化後の Arrow では位置渡しも可能になる（意味の緩和）。ユーザー方針で許容。

**実装結果**: **コード変更は不要**だった（既存の `convert_params` が既に平坦化していた）。
実機で全形を確認したうえで、`convert_params` の doc コメントに**方針と緩和の理由を明文化**し、
例題で挙動を固定した。`/`（位置専用マーカ）も同じく無視される。

確認した形（すべて期待どおり動作）:

| 形 | 呼び出し | 結果 |
|---|---|---|
| `def f(a, *, b)` | `f(1, b=2)` | ✔ |
| 同上 | `f(1, 2)` | ✔ **CPython は `TypeError`**（緩和・許容済み） |
| `def g(a, *, b, c)` | `g(1, b=2, c=3)` | ✔ |
| `def only_kw(*, b)` | `only_kw(b=5)` | ✔ |
| `def both(a, /, b, *, c)` | `both(1, 2, c=3)` | ✔（`/` も無視） |
| `def __init__(self, x, *, y)` | `Point(1, y=2)` | ✔ |

**他項目との干渉（本項目では直さない）**:
- キーワード専用引数の**デフォルト値は落ちる**（項目 1 未実装）。`def f(a, *, b=3)` を `f(1)` で
  呼ぶと `'f' takes 2 argument(s) but 1 were given`。
- **実体のある `*args` と併用**すると壊れる（項目 6 未実装。`*args` が不正な `Param` になるため
  `def f(a, *rest, b)` が `takes 3 argument(s)` という紛らわしいエラーになる）。
  **bare `*`（名前なし）単体はこの影響を受けない。**

**例題**: [`examples/interop/py_kwonly.ar`](../examples/interop/py_kwonly.ar) +
[`test_modules/py_kwonly.py`](../examples/interop/test_modules/py_kwonly.py)
（②の位置渡しを除き CPython と出力一致を突き合わせ済）。エラー化した項目が無いため `_error` 例は無し。

### [x] 25. `with` 文（`__exit__` 実行を伴わない場合のみ）✅ **実装済み（2026-09-19・H1）**

- 対象: [`statements.rs`](../src/python_converter/statements.rs) の `py::Stmt::With` アーム（現在エラー）
- 方針（ユーザー決定）: **`__exit__` 実行を伴う with は明示エラー、伴わない場合のみ block 脱糖**で代替。
  - `with EXPR as x: body` → `block: mut x = EXPR; body`（`x` は退出時に Drop され、ファイル等のリソース系は `FileData::drop` で自動後始末。詳細は 🟡「with 文」参照）。
- 検出: `__exit__` の有無は変換時に静的判定できない（EXPR の実体型は実行時決定）ため、**実行時ガード**で切り分ける — 脱糖 block 内で `x` のクラスに `__exit__` メソッドがあれば `RuntimeError` を raise（同一モジュール内で定義されたクラスは変換時にも静的検出可能）。
- 難易度: 中。
- 懸念: `__enter__` の戻り値束縛（Python は `x = EXPR.__enter__()`）— ファイル等は `open()` が直接オブジェクトを返すため `mut x = EXPR` で足りるが、`__enter__` が別値を返すケースは要考慮。`__exit__` の例外抑制（True 返却で握り潰し）は error 対象なので非対応で問題なし。

### [x] 26. lambda 式 → 名前付き関数への持ち上げ（lambda lifting）✅ **実装済み（2026-09-19・D5）**

- 対象: [`expressions.rs`](../src/python_converter/expressions.rs) の `py::Expr::Lambda` アーム（＋文注入機構）
- 方針（ユーザー決定）: 各 lambda を、囲みスコープへ持ち上げた名前付きネスト関数 `fn __lambda_N(params) -> Ret: return <body>` に変換し、lambda 式をその関数名参照 `Ident("__lambda_N")` に置換。
- Arrow 側: 名前付きネスト関数は環境をキャプチャする（`CapturedVar`、デコレータ wrapper の実機動作で確認済み）→ lambda のクロージャ意味論を保持できる。
- 難易度: 中（式コンテキストから囲みスコープへ `fn` 定義を注入する仕組みが必要。🟢15 複数代入・🟢23 walrus と共通の配管）。
- 懸念: Arrow の `fn` は戻り型注釈が要る（`return_type: None` は `MissingReturnTypeAnn`）。lambda は無注釈なので戻り型を推論するか `Any` を補う運用が必要。デフォルト引数付き lambda は 🟢1 と併用。

### [x] 27. Python モジュール内の import（再帰ロード）✅ **実装済み（2026-09-19）**

- 例題: `examples/interop/py_import_chain.ar`（3 段の連鎖）/ `py_import_stdlib_error.ar`（stdlib・循環）
- 実装: 変換器が `Stmt::Import` / `Stmt::FromImport`（`lang="py"`・`body` は空）を出し、
  `load_python_module` の `fill_python_imports` が**再帰呼び出しで body を充填**する。
  `module_cache` / `self.loading`（循環検出）はそのまま再利用。
- **stdlib は明示エラー**（ユーザー判断・2026-09-19）。`py-int` フォールバックはしない。
  ⚠ 「stdlib は `.py` が無いから自然に見つからない」は**エラーだった**:
  `python_search_dirs()` は `sysconfig.get_path('stdlib')` を含むので `os.py` は**見つかり**、
  翻訳を試みて **stdlib のソースを指すエラー**を出していた。⇒ `is_python_stdlib_path` で
  解決先を見て先に止める。site-packages（purelib）は対象外（純 Python なら翻訳し得る）。
- `typing` / `typing_extensions` / `abc` / `__future__` は**変換器が名前で直接扱う**ので
  import 文ごと落とす（`is_converter_modelled_module`）。
- 相対 import（`from . import x`）と `from ... import *` は明示エラー。
  `import X as Y` / `import a.b.c` は対応済み。
- 残る穴: **関数内 import は充填されない**（本体直下のみ走査）。循環 import は
  CPython と違い通らない。⇒ 詳細は PYTHON_CONVERTER_LOG.md §5.5 / §5.6（I6・I7）。

### [ ] 28. デコレータの三分岐（メタ関数化 / クロージャ化 / 読み込み時エラー）

> ⏸ **本計画の対象外へ移した（2026-09-19・ユーザー判断）**。①の行き先である
> **Arrow のメタ関数が未実装**なので、分類しても受け皿が無い。
> ⇒ **メタ関数の実装後に対処する**。起票先は
> [FUTURE_FEATURE.md](FUTURE_FEATURE.md) **#90**（前提は #89）。
> 以下は起票時点の調査内容（判定表・制約・前提）をそのまま残したもの。

- 対象: [`decorators.rs`](../src/python_converter/decorators.rs) の `convert_decorators`（現在は「定義種別マーカ」と「それ以外」の 2 分岐のみ）
- 方針（ユーザー提案・肯定）: デコレータを **①展開時に完全解決できる → Arrow のメタ関数（`!`）** / **②実行時に解決でき、クロージャで置換できる → 実行時デコレータ（`@`）** / **③どちらでもない → 読み込み時エラー** の 3 つに振り分ける。
- ⚠ **「まず①を試し、失敗したら②へ」という動的フォールバックにはできない。** `import[py]` は**パース時**に解決され、メタ関数の展開はその後なので、フェーズをまたぐ。規約（#3「フォールバックは無い」）とも衝突する。⇒ **変換時の静的分類**として実装する。
- 判定方法:

| 分岐 | 判定 |
|---|---|
| ① メタ関数（`!`） | **既知イディオムのホワイトリスト**。`@dataclass` / `@staticmethod` / `@classmethod` / `@abstractmethod` / `@property`（言語側の計算フィールド実装後）/ 単純なシグネチャ保存ラッパ |
| ② クロージャ（`@`） | 同一ファイル定義で、**禁止機構を使っていない**もの（本体を走査して `setattr` / `type()` / `__dict__` 操作 / ディスクリプタが無いこと） |
| ③ 読み込み時エラー | 禁止機構を検出、または本体が見えない（方針次第） |

- 実現可能性: **骨格は可能。ただし判定の完全性は原理的に得られない**（下記 3 制約）。
- 難易度: 高（前提 2 件を含む）。

**制約 1: デコレータの本体が見えない（最大）**
~~変換器が Python 内 import を黙って捨てている~~ → **項目 27 で解消（2026-09-19）**。他モジュール定義のデコレータは、その `.py` が検索パスにあれば分類できる。⇒ 残るのは **stdlib / サードパーティのデコレータ**（`@app.route` / `@lru_cache`）で、これらは import の時点で明示エラーになる（＝静かに間違えることはない）。

**制約 2: 「展開時に完全解決できるか」は一般には判定できない**
メタ関数化とは「Python の命令的コードを AST 操作コードへ翻訳する」こと。`def log(f): def w(*a,**k): ... return w` をメタ関数にするには「これは引数を転送するラッパである」と**意味を理解して** `^f.params` のスプライスを合成する必要があり、機械的変換ではない。⇒ ①は**イディオムのホワイトリスト**であって一般判定ではない。

**制約 3: ②の判定にも本体が要る**
`setattr` / `type()` / ディスクリプタの使用は本体を見ないと分からない。見えなければ検出できず、**読み込み時エラーにできない**（実行時に落ちる）。

- **前提（この順序でないと効果が出ない）**:

| # | 前提 | 理由 |
|---|---|---|
| 1 | **`*` / `**` 展開**（下表「コレクション型のアンパック」）— 少なくとも呼び出し側の `f(*a, **k)` | ⚠ **これが無いと②が空振りする。** 実測: 同一ファイル定義でも Python の最も普通のラッパ形（`def w(*a,**k): return f(*a,**k)`）は**変換時 `ParseError: starred expression is not supported in this context`**。Python のラッパはシグネチャを知らずに包むのが前提なので、ここが開かないとクロージャ分岐に乗るデコレータがほとんど無い |
| 2 | ~~**項目 27**（Python 内 import の再帰ロード）~~ ✅ **済（2026-09-19）** | 分類対象が同一ファイルに限られる制約は解消。stdlib / サードパーティは import 時点で明示エラー |
| 3 | 禁止機構の検出（`setattr` / `type()` / ディスクリプタ） | 2 の後でないと検出対象が見えない |
| 4 | ①のホワイトリスト | クロージャで表現できないもの（`@dataclass` 等）を救う |

- **残る制約**: 項目 27 を実装しても、標準ライブラリ・サードパーティは翻訳対象の `.py` が無い／C 実装のため本体を読めない。そこは `import[py-int]`（PyO3）へ回すか明示エラーにするかを方針として選ぶ。⇒ **「③の保証は完全にはできない」**が、「静かに間違った変換をする」ことは避けられる。
- Arrow 側の対応状況は [`comptime_metafn_design.md` 参考K](comptime_metafn_design.md)（デコレータの機構別・置換可能性）を参照。**機構 5（属性アクセスへの介入）だけはメタ関数でも代替できず、言語機能（計算フィールド）が要る**（同 D33）。


---

## 🟠 明示エラー化（暫定）＋ Arrow 言語仕様の検討後に再検討

ユーザー方針: これらは**現状すべて明示的な「非対応文法」エラーとして raise** する。Arrow 側に相当構文（ループ `else`・例外グループ・例外連鎖・アサーション）を導入するかは**言語仕様の検討事項として保留**し、確定後に再検討する。

> 注意: 下表のうち `for/else`・`while/else`・`try/else`・`except (A,B)`・`raise X from Y` は**現状サイレントに欠落**している。方針に合わせるには、まず**明示エラー化するコード修正が必要**（「黙って壊れる」状態の解消）。

| 項目 | 現状 | 必要な暫定対応（コード） |
|---|---|---|
| `for ... else` | `else` 節を黙って破棄 | `For` アームで `!f.orelse.is_empty()` なら明示エラー |
| `while ... else` | `else` 節を黙って破棄 | `While` アームで `!w.orelse.is_empty()` なら明示エラー |
| `try ... else` | `else`（`t.orelse`）を黙って破棄 | `Try` アームで `!t.orelse.is_empty()` なら明示エラー |
| `except (A, B)` / `except mod.Err` | 具体型を捨て `"Exception"` に潰す | `except` 型が単純 `Name` 以外なら明示エラー |
| `raise X from Y` | `from Y`（cause）を黙って破棄 | `Raise` アームで `r.cause.is_some()` なら明示エラー |
| `assert` 文 | 汎用エラー | 専用の `Assert` アームで明示エラー（メッセージ具体化） |
| コレクション型のアンパック（`*` / `**` 展開を統合） | 明示エラー。⚠ **項目 28 の前提 1**（呼び出し側 `f(*a, **k)` が開かないとデコレータのクロージャ分岐が空振りする） | 代入 `a,b=` / `a,*rest=`、`for a,b in`、呼び出し `f(*xs)` / `f(**d)`、リテラル `[*a]` / `{*a}` / `{**d}` を**すべてこの項目に統合**。Arrow には `LetTuple`・多ターゲット `For`・呼び出しの `f(...=a,b,c)`（`CallArg::Variadic`）が実在するため将来対応可能 |
| `@`（行列積） | 明示エラー（現状維持・変更不要） | Arrow に相当演算子なし（言語追加が前提） |
| bytes リテラル | 明示エラー（現状維持・変更不要） | Arrow に bytes 型なし。再検討 |
| 複素数リテラル | 明示エラー（現状維持・変更不要） | ※Arrow に `ImaginaryLit`/`Value::Complex` は実在するため将来対応可。再検討 |
---

## 🔴 明示エラー（非対応確定・サポート予定なし）

ユーザー方針により、以下は明示的な非対応エラーとして扱う（Arrow に別の代替手段があるか、モデルが異なるため）。

| 項目 | 現状 | 必要な対応 | 備考 |
|---|---|---|---|
| `global` / `nonlocal` | **黙って無視**（`Ok(None)`） | **silent→明示エラー化のコード修正が必要** | Arrow は「外側変数を `mut` 宣言」で代替（`nonlocal` キーワードなし） |
| `async def` / `async for` / `async with` / `await` | 明示エラー | 現状維持 | Arrow の非同期は `mng <- async->T:` / AsyncManager モデルで別体系 |

---

## 🔵 仕様として確定（意図的動作・バグではない）

### 整数の切り詰め

- `convert_constant` の `Int` は i64 を超える値を `i64::MAX` にクランプする（[`expressions.rs:199`](../src/python_converter/expressions.rs#L199)）。
- **仕様**: Arrow の整数は i64。i64 を超える整数リテラルは i64::MAX に丸める（多倍長整数は非対応）。
- 補足: サイレントなクランプは気付きにくいため、将来的に「範囲外は明示エラー」への変更余地はあるが、現時点では仕様として据え置く。

### 変換パラメータは常に `mutable: true`

- `convert_params` は全パラメータを `mutable: true` として生成する（Python に不変引数の概念がないため）。
- **仕様**: Python 由来関数の引数はすべて可変扱い。
- 補足（要留意）: 現状のままだと、変換関数へイミュータブル値（リテラルや `let` 変数）を渡すと型検査 `CallMutParamWithImmutableArg` で弾かれる（`m.double(5)` が通らない）。この UX 問題を避けるには、**Python 由来関数に対してこの検査を緩和する**（`is_python` 関数は immutable 実引数を許容）対応を別途検討する価値がある。仕様維持と UX のトレードオフとして残す。

---

## 🟡 懸念・要判断

### lambda 式 — 提案された `block_return` 代替は不適切

- Python の `lambda` は**呼び出し可能値（callable）を生成する式**。一方 `block_return` は「ブロック式から値を返して抜ける」もので、callable を作らない。したがって `block_return` では代替できない。
- Arrow には**無名関数式が存在しない**（`Expr` に Lambda/Closure バリアントなし。クロージャは名前付きネスト `fn` 定義のみで実現され、環境捕捉に対応）。
- 忠実な変換は「**ラムダリフティング**」＝各 lambda を直前スコープの名前付き `fn __lambda_N(...)` に持ち上げ、その名前を参照する形。ただし lambda は任意の式位置（例 `sorted(xs, key=lambda ...)`）に現れ、式単位の `convert_expr`（単一 `Expr` を返す）からは囲みスコープへ文（`fn` 定義）を注入できない。実装には convert_expr が補助文を外に持ち出せるよう変換器の構造変更が必要。
- **判断（決定）**: `block_return` 代替は採用しない。**ラムダリフティング（名前付き関数への持ち上げ）を採用** → 🟢26。式コンテキストからの文注入機構（🟢15/🟢23 と共通）で実装する。

### モジュール import（`import X` / `from X import Y`）— アーキ変更が必要

- Arrow 側に `Stmt::Import` / `Stmt::FromImport` は実在するが、その `body`（モジュール内容の AST）は**パーサの import 機構がパース時に充填**する（`load_python_module` 等）。`convert_python_source` は search dir やモジュールキャッシュを持たない自由関数で、単体では import を解決できない。
- 加えて、対象が純 `.py` ローカルモジュールなら `import[py]` に翻訳できるが、`os`/`numpy` 等の標準・サードパーティは対応する `.py` を翻訳する意味がなく、`import[py-int]`（PyO3 実行時）でしか扱えない。翻訳器がタグ（`py` vs `py-int`）を一意に決められない。
- **判断（決定）**: Python 内部 import を Arrow の `import[py]` 文に変換し、body を **`load_python_module` の再帰呼び出しで充填**する方針を採用 → 🟢27。`load_python_module` は既に search dirs・`module_cache`・循環検出（`self.loading`）を持つため再利用可能。**解決不能な stdlib/native（`os`/`numpy` 等）は `py-int` フォールバックまたは明示エラー**。

### `with` 文 — `block` によるスコープ破棄で「一部」表現可能（前回の断定を訂正）

- **検証結果（訂正）**: Arrow の block は退出時にローカル変数を破棄する仕様が**実在した**。`exec_scoped_block` が `push_scope`→実行→`pop_scope` を行い、`pop_scope` でスコープのバインディングを破棄、値は Rc 参照が 0 になった時点で Rust の `Drop` が走る。さらに**ネイティブリソース型は `Drop` で実クリーンアップ**する — `FileData::drop` は `close()`（フラッシュ＋書き戻し＋ハンドル解放）を呼ぶ（[`objects.rs:137`](../src/interpreter/value/objects.rs#L137)、コメントにも「スコープを抜けるとき自動 close」）。C#/Node プロセスブリッジも同様。
- したがって **`with open(p) as f: body` は `block: mut f = open(p); body` へ脱糖可能** — `f` がスコープを抜けて無参照になると `FileData::drop` がファイルを閉じる。組込みリソース系の `with` は block で概ね表現できる。
- **参照カウント基準の懸念 → Python→Arrow では非該当（削除）**: block+Drop の破棄は参照カウント基準（最後の参照が消えた時点）だが、**Python→Arrow の変換方向ではこれは問題にならない**。Python の `with` はブロック退出でリソースが後始末される前提であり、退出後にそのリソースを**使う**コードは Python 自身が実行時エラーになる（例: closed file への I/O）。したがって Arrow の遅延破棄との差異が表在化するのは「Python 側で元々エラーになる with 文を Arrow で動かしたとき」に限られ、Python ライブラリを外部モジュールとして使うユースケースでは無視できる（ユーザー確認済み）。（理論上の残差は「書込み with + 未使用の逃げ参照 + ブロック後の外部読取り」という作為的なフラッシュ時機のみで、実質無視可能。）
- **残る制約**: **ユーザー定義クラスには終了フック（`__del__`/`__exit__`）が無い**。リソース解放以外の副作用を持つカスタムコンテキストマネージャ（ロック解放・トランザクション commit/rollback 等）の `__exit__` は、block 脱糖では**再現できない**。
- **判断（決定）**: **`__exit__` 実行を伴う with は明示エラー、伴わない場合のみ block 脱糖**で代替 → 🟢25。`__exit__` の有無は静的に一般判定できないため、実行時ガード（`x` のクラスに `__exit__` メソッドがあれば `RuntimeError`）で切り分ける。

### 横断的な注意点

- `*args` / `**kwargs`（🟢 6・7）は**本体の識別子リライト**を伴い、`**kwargs` は空時の `kwargs` 未定義問題でインタープリタ側修正も要する。
- `match`（🟢 8）・ジェネレータ（🟢 9）は Arrow 側機能のサブセットのみ対応。非対応パターンは明示エラーにして「黙って誤変換」を防ぐ。

---

## ⚪ 未トリアージ（今回の指示対象外の残課題）

以下は今回のフィードバックで言及されなかった、開いたままの「サイレント欠落／誤変換」項目。別途方針決定が必要:

**✅ 解決済み（2026-08-28）: クラス継承 — `import[py]` 限定で実装した**

項目 5 の作業中に「`class Sub(Base):` の基底が黙って捨てられる」ことを発見し、その場で実装した。

**方針（ユーザー指示）**: **Arrow 本体では class の継承は今後も不許可**（基底に置けるのはトレイトだけ）。
**Python を読み込んでいるときだけの特別処置**として、既存の**トレイト継承のロジックを流用**して成立させる。

**実装（3 箇所）**:

1. **`exec_class_def`**（[`definitions.rs`](../src/interpreter/exec/definitions.rs)）—
   `in_python_module` のときだけ基底**クラス**のメンバ（メソッド／`gen` メソッド／`class_vars`／
   `static_vars`／`field_mutability`／アクセス制御／`static`・`class_method` 名／既定値つきフィールド）を
   引き継ぐ。トレイト継承と同じく**定義時に平坦化**する（実行時に基底を辿らない）。
   取り込みは「**サブクラスが持っていなければ**」＝オーバーライド優先。
2. **`build_field_index`**（[`interpreter.rs`](../src/interpreter.rs)）— 基底フィールドを先頭に置く
   既存ロジックをそのまま流用。**トレイトを先に見て、無ければ** `py_class_field_order`
   （Python クラス限定・**平坦化済み**）を見る。
   ⚠ 別マップにしたのは、Python 側のクラス名がトレイト名（`Error` 等）と衝突して
   トレイト継承を壊さないため。多段継承のために登録する順序は平坦化済みにしてある。
3. **`super()` の脱糖**（[`src/python_converter/supers.rs`](../src/python_converter/supers.rs) 新設）—
   Arrow に `super` は無いので**変換時に** `super().m(args)` → `<第1基底>.m(self, args)` へ書き換える。
   基底名は `convert_class` の間だけ有効なスレッドローカルのスタックで持つ
   （`convert_expr` まで引数で引き回すとシグネチャ変更が全域に及ぶため）。
   受け側の**アンバウンド呼び出し**（`Base.__init__(self, ...)`）は
   [`classes/class_methods.rs`](../src/interpreter/classes/class_methods.rs) が許可する。
   ⚠ 判定は `self.in_python_module` では**駄目**（ドライバ `.ar` から呼ばれた時点で false）。
   `FnValue::is_python`（そのメソッド自身が Python 由来か）で見る。

**動作確認（16 ケース・すべて CPython と出力一致）**: メソッド継承／フィールド（基底 `__init__`）継承／
オーバーライドと**動的ディスパッチ**（基底のメソッド内の `self.label()` がサブクラス実装に届く）／
`super().__init__()`／`super().method()` のチェーン／クラス変数の継承／3 段継承／
明示的な `Base.__init__(self, ...)`／多重継承。

**明示エラーにした形**: 基底クラスの無いクラスでの `super()`／`super()` をメソッド呼び出し以外に使う形。

**境界の固定**: ネイティブ `.ar` は今も
`ParseError: class Sub cannot inherit from Base (only traits are allowed as bases)`
（[`examples/classes/class_inherit_error.ar`](../examples/classes/class_inherit_error.ar) で固定）。

**⚠ 残る差**: 多重継承は「**先に書いた基底が勝つ**」。Python の MRO（C3 線形化）とは厳密には違うが、
単一継承では一致する。`Sub.x = ...` は基底の `static mut` セルを共有するので基底にも届く（項目 5 と同じモデル差）。

**挙動不変の根拠**: `compare_outputs.ps1 -A <HEAD ビルド>` が **114/116 一致**、
差分は**今回追加した 2 例題のみ**（負の対照 116/116 も取得済み）。

**例題**: [`examples/interop/py_inherit.ar`](../examples/interop/py_inherit.ar) +
[`test_modules/py_inherit.py`](../examples/interop/test_modules/py_inherit.py) /
[`examples/interop/py_inherit_error.ar`](../examples/interop/py_inherit_error.ar) /
[`examples/classes/class_inherit_error.ar`](../examples/classes/class_inherit_error.ar)。

**現時点で ⚪ 未トリアージ項目はなし**。

分類済みの参照:
- 🟢 対応予定: 三項式/`in`/`is`（11〜13）、複数代入/連鎖比較/内包表記(単一・多重for)/定数タプル/f-string（15〜19）、デコレータ/Ellipsis(文)/集合（20〜22）、walrus/bare`*`（23〜24）、`with`(no __exit__)/lambda/モジュール import（25〜27）、他（1〜10）
- 🟠 再検討: `for/while/else`・`try/else`・`except (A,B)`・`raise from`・`assert`・**コレクションアンパック（`*`/`**` 展開を統合）**・行列積・bytes・複素数
- 🔴 非対応確定: `global`/`nonlocal`・async 系
- 🟢14: `del`、値位置 `...` は現状維持（None）で承認済み

---

## 検証メモ

検証に用いた `.py` / `.ar` はセッションのスクラッチパッドに作成。リグレッションテスト化する場合は 🟢 各項目の成功例を `examples/interop/`、明示エラー化する項目の失敗例を `*_error.ar` として配置するのが妥当。
