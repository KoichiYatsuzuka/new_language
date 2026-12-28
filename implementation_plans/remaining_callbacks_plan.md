# 残っているコールバックと、これを減らす未着手のタスク

コンパイル済みのコード（`.arc`）が、自分の命令で済ませず `arrow.exe` の関数を呼ぶ所（コールバック）の一覧と、これから行うタスク。
目標（利用者 2026-12-07）: コンパイル済みのコードをインタープリターなしで動く形にする（ゆくゆくは CPython から使えるライブラリ）。

- 起票 2026-12-21。前の計画書 object_memory_plan.md は同じ日に区切り、
  [object_memory_log.md](../implementation_logs/object_memory_log.md) へ移した（番号 3-14・D-24 などはそのファイルの番号）。
- 1 つずつの役割・回数・コードの例: [remaining_callbacks_2026-12-21.md](../implementation_logs/remaining_callbacks_2026-12-21.md)（155 個の全部）。

## 1. 頼り方で分けた 5 種類

箇所 = `gate/` と `examples/` の 286 モジュールの生成コードにある呼び出しの数（予備の経路を含む）。回数 = `gate/` の正常系 803 件を走らせて呼んだ数。

| 種類 | 個数 | 箇所 | 回数 | 何に頼るか |
|---|---|---|---|---|
| Handle | 103 | 31,509 | 122,890 | 値を、アリーナ（インタープリターが持つ値の表）の番号＝ハンドルで受け渡す |
| Arena | 3 | 9,284 | 58,519 | アリーナに積んだ値の片付け。ハンドルを使うから要る |
| Bridge | 8 | 4,867 | 27,496 | ポインタとハンドルの変換 |
| Interp | 2 | 464 | 393 | 大域の変数とクラスを名前で引く |
| Runtime | 39 | 30,690 | 112,161 | ポインタ・数・エラーの状態だけ。インタープリターは要らない |

⇒ 単独で動かすのを妨げるのは上の 4 種類（回数の 65%）。Runtime はインタープリターの状態を使わないので、
`arrow.exe` の外へ移せる見込み（値の型と確保は今は `arrow.exe` の中・object_memory_log.md の「3-16 の調べ」）。

## 2. 役割の 15 組と、呼ぶコードの例

例は実際にコンパイルし、生成コードがそのコールバックを呼ぶことを確かめた。`P` は `x: int`・`y: float` を持つクラス、`Shape` は trait。

| 組 | 個数・回数 | 呼ぶコードの例 → 主なコールバック |
|---|---|---|
| VM との境 | 13・42,749 | `fn f(let p: P) -> int: return p.x` を VM から呼ぶ → INST_BLOCK（引数のブロックを取る）・MAKE_INT（戻り値を積む） |
| アリーナの片付け | 3・58,519 | `for i in range(1, n): head = Node(i, head)` → 反復ごとに COMPACT_MANY |
| フィールド | 15・7,640 | `return p.v`（`v: Any`）→ GET_ATTR_IC、`b.pos = p` → ASSIGN_ATTR_IC |
| 生成 | 9・18,245 | `head = Node(i, head)` → NEW_INSTANCE・INIT_SLOTS、`return P(i, 1.0)` の最初の 1 回 → ALLOC_INSTANCE |
| 束縛の複製 | 9・22,417 | `let q = p`（`p` は `mut`）→ BIND_VALUE、`writes(b, q)`（`mut` の `b` を `let` の仮引数へ渡し、`writes` は `q` を書く）→ BORROW_OR_COPY |
| 名前・値で呼ぶ | 7・5,900 | `return s.area()`（`s: Shape`）→ METHOD_GUARD、`return f(x)`（`f: function`）→ CALL_FN |
| 組み込み | 6・18,014 | `return abs(x)`（`x: Any`）→ CALL_FAST_BUILTIN、`",".join(parts)` → CALL_METHOD_FAST |
| 演算・判定 | 7・1,868 | `return a + b`（`list[int]`）→ BINOP、`return s is Sq` → IS_TYPE_IC、`c == Color.GREEN` → EQ_ENUM_MEMBER |
| 大域の変数 | 5・4,836 | `return label`（`mut label: str`）→ GET_GLOBAL_IC、`return counter`（`int`）→ GET_GLOBAL_NUM |
| 容器を作る・足す | 22・60,481 | `return [a, a + 1]` → MAKE_SEQ_OF、`xs.append("w" + str(i))`（ローカルの `list[str]`）→ LIST_PUSH_TEXT |
| 容器を読む・書く | 16・18,591 | `return xs[i]`（`list[str]`）→ SUBSCRIPT_KEY、`xs[i] = "new"` → SET_ITEM、`xs[1:s]` → SUBSCRIPT_SLICE |
| `for` | 9・2,534 | `for x in s:`（`s: set[int]`）→ ITER_BEGIN・ITER_NEXT_AT（要素ごと）・ITER_DROP |
| 文字列 | 14・10,521 | `return [a, "z"]` の `"z"` → MAKE_STR_IC、`return s[-1]` → STR_CHAR_INTO |
| 例外 | 13・18,717 | `raise ValueError("neg")` → RAISE_AT、`except ValueError as e:` → CATCH_PENDING・HANDLED_IS・HANDLED_ADDR・END_HANDLING |
| 参照カウントなど | 7・30,427 | ローカルの `set[str]` の後始末 → OBJ_RC_SLOW、モジュールの読み込み → OBJ_MALLOC など 5 個を 1 回ずつ |

- 回数は `gate/` のテストの偏りを含む（LIST_PUSH_TEXT 35,927 は少数のループがほとんど）。速さの見込みには使わない。
- 箇所はあるが 1 度も呼ばれない（予備の経路だけ）: CONSTRUCT_IC・CONSTRUCT_ARGS_BUILT・ALLOC_INSTANCE_DESC・EXPECT_RET・UNOP・SET_ADD_NUM・MAKE_STR・STR_LIT_INTO・TEXT_ALLOC・RAISE_VALUE。
- 箇所が 1 つも無い: MAKE_TUPLE・CONSTRUCT（どちらも出す所が codegen に無い）、ATTR_BLOCKS・NUM_FIELD_READ_PTR・STR_CHAR_INTO_H・MAKE_CELL・GET_CELL・SET_CELL（codegen は出しうる）。

## 3. 未着手・保留のタスク

#5 は [full_compile_plan.md](../implementation_logs/full_compile_plan.md) の 6-3 で行った。#1〜#4（ハンドルを減らす）は、その目標（VM を含めない）には要らないので、速度の改善として
ここに残す（同 D-18・利用者 2026-12-24）。
再開は利用者の指示を待つ。生成コードを触る段の検査は `gates_every_time`・`obj_census`（`-OwnedTest` も）・`check_native_ir_abi`・`handle_census -Dynamic`・`compare_outputs -A`。

| # | 内容 | 前の番号・状態 | 前提 |
|---|---|---|---|
| #1 | 生成コードが出さない MAKE_TUPLE・CONSTRUCT を表から消す。`.arc` の版が上がるので、次に版を上げるタスクと一緒に行う | 新規・未着手 | なし |
| #2 | アリーナを VM との境とハンドルの値だけにする（組「VM との境」「アリーナの片付け」） | 3-14・ⅰ〜ⅹ 済で保留 | なし |
| #3 | 型の決まった値の操作を、ハンドルを使わない Runtime のコールバックへ移す（組「容器」「生成」「束縛の複製」） | 3-21・ⅰ〜ⅻ 済で保留 | なし |
| #4 | Runtime のコールバックの操作を機械語へ翻訳する（D-24） | 3-22 は ⅰ〜ⅴ 済で保留・3-23 は区切り | なし |
| #5 | 機械語にしない操作を、`arrow.exe` と `.arc` が共に使う DLL へ置く。D-18・D-24 の見直しになる | 済み（2026-12-24・full_compile_plan.md 6-3。`crates/arrow-core`・D-17） | − |
| #6 | 区間・単価を Python・C++ と並べて測り直す（4-4 の記録に C++ の時間は無い） | 3-5・未着手 | #2 |

## 4. 未解決の遅れ（着手前の 0.13.1 との比・Ryzen 7 7730U）

- VM の区間 k1・k6: 1.2 倍（178 → 216 ms・181 → 217 ms）。2-4 の ② ⅳ・2-6 の ⅱ・2-10 の ⅲ の変更から遅い（log の各行）。
- コンパイル済みの `x in list[str]`: 23 → 29 ns（原因は未確認）。enum の比較: 12.5 → 15.4 ns。

## 5. 数え直し方

- 箇所と回数: `./scripts/handle_census.ps1 -Top 150`、`-Dynamic` を付けると実行時の回数。
- 1 つの関数が呼ぶもの: `AR_DUMP_LL=<保存先>` を付けて `--compile` すると `<保存先>.cb.tsv` に関数ごとの箇所が出る。`AR_CB_COUNT=1` を付けてコンパイルし、同じ変数を付けて走らせると、呼んだ回数が関数ごとに標準エラーへ出る。
