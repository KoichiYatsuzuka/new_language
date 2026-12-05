# オブジェクトのメモリの並びを C ABI にし、参照・借用・例外を機械語で扱う計画

インスタンス・`str`・`list`・`dict` のメモリ上の並びを、先頭の決まった位置に管理用の語を持つ C ABI の並びに作り直し、
**インタープリタ側でしか行えなかった参照の数・借用の管理と例外の送出を、コンパイル済みコード（`.arc`）が命令で行える**ようにする
計画書である。型が `.arc` の中で完結すれば、コールバックの回数が減り、実行時間が短くなる。

- 起票: 2026-12-03（利用者の指示）。経緯: `.arc` のコンパイル済みコードは、数値だけのクラス（raw レイアウト）のフィールドを除き、
  値をアリーナのハンドルで持ち、操作をコールバック（`ArCallbacks`）で行っている。コンパイル済みの 6 区間の合計は C++（ヒープ版）の
  12 倍の時間で、残りの多くはコールバックの中の処理（状態を借りる・アリーナから引く・`RefCell` を借りる・照合する）である
  （[copy_alloc_speed_plan.md](../implementation_logs/copy_alloc_speed_plan.md) §0.10、
  [native_object_access_plan.md](../implementation_logs/native_object_access_plan.md) D-9）。
- 以前の計画で「やらないこと」にしていた「値をハンドルではなく番地で受け渡す全面的な切り替え」
  （copy_alloc_speed_plan.md §6・native_object_access_plan.md §6）を、この計画で行う（利用者の決定 2026-12-03）。
- 番号はこのファイルの中だけで決める。
- 状態: 1-1・1-2 済（2026-12-03）。1-3 測定済み・フェーズ 2 へ進む（利用者の決定 2026-12-04）。2-1〜2-4・2-6〜2-8・2-10 済（2026-12-04〜05・2-4 の ② ⅳ・2-6 の ⅱ・2-10 の ⅲ で VM の k1・k6 が遅くなった件と、2-6 の ⅲ でコンパイル済みの k2、2-10 の ⅱ でコンパイル済みの k4 が遅くなった件は未解決・各行）。次は 2-9（2-5 と 2-6 の ⅳ は 3-6 へ移した）。未決事項なし（U-1 は D-10、U-2 は D-13、U-3 は D-11、U-4 は D-12 で決定・2026-12-03）。
  2026-12-04: 利用者の決定 D-14（接頭部）・D-15（`.arc` を追跡しない）を足し、旧 2-2 を 2-2（管理用の語）・2-3（フィールドを塊へ）・
  2-6（欄を縮める）に分けた（旧 2-3〜2-6 は 2-4・2-5・2-7・2-8）。

## 0. 今の位置（2026-12-03・`12521ae0`）

| 何 | 今 |
|---|---|
| インスタンス | `Value::Instance(Rc<RefCell<InstanceData>>)`。確保は最大 3 回（`Rc` の箱 64 バイト・先頭の塊 `raw: Box<[u64]>`・数値以外のフィールド `boxed_fields`）。参照の数（strong / weak 16 バイト）と借用の印（8 バイト）は `Rc` の箱の中で、生成コードからは届かない |
| 先頭の語（`raw[0]`） | `class_id` 32 bit・flags 32 bit（初期化の印 24・空き 4・new_type / 例外 / raw レイアウト / 不変）。フィールドが 25 個以上のクラスは raw レイアウトを持てない |
| `str` | `SharedText`（頭 16 バイト〔参照の数・書いた長さ・容量〕＋中身）。値は（頭の番地, 長さ）の 16 バイト。余白へ書き足す道があり、コンパイル済みコードは `let t = s` で参照の数を増やさない（`sound_plain`） |
| `list` / `dict` | `Rc<RefCell<Vec<Value>>>` / `Rc<RefCell<DictData>>`（`IndexMap`）。`Value` は 32 バイト |
| weak | インスタンス・`list`・`dict` を weak で指す箇所は無い（キャッシュ・ジェネレータの一覧だけ） |
| `class_id` | 155 箇所・37 ファイル（IC のセル・型の判定・`.arc` のガードのセルなど） |
| 例外 | スレッドの `ErrorSlot` に書き、受け取る側が置き場を見る。コールバックが記録したエラーの後も生成コードは走り続ける（known_bugs.md #38・利用者の決定 2026-11-24） |
| 非同期タスク | `mut` の値を参照で共有する（ffi_value_exchange_plan.md 7-20）。参照の数（`Rc`・`SharedText`）は原子的でなく、2 つのスレッドから増減すると壊れうる（**既存の不具合**。open_bugs.md には起票せず、この計画で直す・D-2） |

## 1. 決定事項

- **D-1 管理用の語（参照・借用・共有）を、全種類のオブジェクトの先頭に置く。** 64 bit で、インスタンス・`str`・`list`・`dict` に共通:

  ```text
  bit 63      書くために借りている（語を符号つきで読んで負なら書き込み中）
  bit 62      共有中（非同期タスクへ渡した・D-2）
  bit 48〜61  読むために借りている数（14 bit）
  bit 0〜47   参照の数
  ```

  生成コードの確かめは、読むとき `語 < 0`、書くとき `語 & 0xBFFF_0000_0000_0000 != 0`（書きの bit か読みの数）で遅い道へ
  （読み込み 1 回と比較 1 回）。
  数があふれたら止める（`Rc` と同じ）。
- **D-2 非同期タスクと共有する値だけを原子的に数える**（利用者の決定・案 (b)）。タスクへ渡す `mut` の値と、そこから届く値に
  共有中の bit を立てる。共有中の容器へ格納した値にも立てる（一度立てたら下ろさない）。bit の立った値の参照の数・借用の増減は
  原子的な命令で行い、立っていない値はふつうの命令で行う。これで §0 の既存の不具合を直す。
- **D-3 weak の数はインスタンス・`str`・`list`・`dict` から無くす**（利用者の決定）。ほかの型（関数・クラス・名前空間・ジェネレータ・
  キャッシュ）の `Weak` は残す。
- **D-4 インスタンスの並び**（利用者の決定・`class_id` をやめてクラスへのポインタを持つ）:

  ```text
  語 0: 管理用の語（D-1）
  語 1: クラスへのポインタ（型の記述・D-13）
  語 2: flags（下位 16 bit: 不変・new_type・例外 ほか）・初期化の印（上位 48 bit）
  語 3〜: フィールド（C の並び・宣言順）
  ```

  - フィールドの欄: `int` / `float` / C の型は値そのもの。Arrow のクラス・`str` / `list` / `dict` は相手の先頭の番地（`None` は null）。
    Union・`Any` などの欄は D-13。
  - 確保は 1 回（先頭とフィールドを 1 つの塊に置く）。
  - フィールドが 49 個以上のクラスは、語 2 の後ろに初期化の印の語を足す。
  - C の関数へ写さずに渡すときは、フィールドの始まり（語 3）の番地を渡す。
  - `class_id` は廃止する。IC のセル・型の判定・`.arc` のガードはクラスへのポインタで照合する（クラスは解放しない・D-12）。
- **D-5 `str` / `list` / `dict` は先頭の番地で持ち、先頭から決まったバイト数の所に本質的な情報を置く**（利用者の決定）。
  - 語 0 は D-1、語 1 は組み込みの型の記述へのポインタ（D-13）。その後ろに、`list` は長さ・容量・要素の領域の番地と要素の種類、`dict` は長さ・項目の領域の番地・索引の番地、
    `str` は長さ（バイト数・文字数）と中身。生成コードはこれを読んで、コールバックなしで長さ・要素・文字を扱う。
  - `list` の要素の領域は要素の型ごとに詰める（`list[float]` は `f64` の並び・オブジェクトは番地の並び）。型の決まらない要素は D-13 の欄の並び。
  - 書き足しで領域を確保し直す・ハッシュに利用者の `__hash__` / `__eq__` を呼ぶなどの遅い道は、コールバックのまま。
  - `str` の値は先頭の番地だけ（D-11）。
- **D-6 Union / Protocol / trait は、使われうる型ごとに疑似的なテンプレートのクラス・関数として具体化する**（利用者の決定）。
  具体化しない形のコードは VM で実行できる関数として残す。具体化の数は D-10。
- **D-7 コンパイル済みの関数の値と例外の受け渡し**（利用者の決定・提案のとおり）:
  - モジュールの中の関数は `{i64 状態, i64 中身}` を 2 つのレジスタで返す。状態 0 = 成功（中身は値そのもの: 数は生の値・オブジェクトは
    先頭の番地）、0 以外 = 例外（中身はエラースタックの番地）。0 = 成功は今の `_typed` と cpp / rs の中継に合わせた。
  - Rust から呼ぶ公開の入口は、状態を戻り値、値を出力の引数で返す（Windows の C ABI は 16 バイトの構造体の戻り値をメモリ経由にするので、
    構造体では返さない）。
  - エラースタック: スレッドに 1 つ。例外の値と、伝わる途中で各フレームが足す行の情報を持つ。
  - 利用者のコードを呼びうるコールバックも状態を返し、生成コードは呼ぶたびに分岐する。⇒ **known_bugs.md #38 の決定
    （コールバックのエラーの後も走り続ける）は、この計画のフェーズ 4 で置き換える**。#38 で遅かったのは確かめにコールバックを 1 回
    呼んでいたためで、戻り値の分岐は 1 命令。
- **D-8 生成コードは値を番地で持ち、参照の数の増減を命令で行う。** 解放（数が 0 になったとき）は中の値を順に解放するので
  コールバックで行う（滅多に通らない道）。アリーナのハンドルは VM との境界だけに残す。
- **D-9 段取り**: 先にポインタの型を包むだけの段（動作を変えない）で使い方を 1 か所に集め、それから中身を替える。各段で `gate/` に
  テストを足す（`regulations.md`）。`.arc` の並びが変わる段では版を上げ、古い `.arc` は作り直すよう知らせて断る（known_bugs.md #29 と同じ）。
- **D-10（U-1）具体化は呼び出し箇所で静的に分かる型の組み合わせだけ、関数ごとに 16 個まで**（利用者の決定 2026-12-03）。具体化した
  コードは仮引数ごとの候補の型の数の積だけ増え、呼び出し先にも連鎖するため。16 を超えたら、クラスを照合して直接呼ぶ形
  （speed_plan.md 2-16）か VM に回す。`Any` は候補を数えられないので具体化しない。
- **D-11（U-3）`str` の値は先頭の番地だけにし、長さは箱に持つ**（利用者の決定 2026-12-03）。書き足しは参照の数が 1 のときだけ箱を
  伸ばす（CPython の形）。今の（番地, 長さ）の形は、同じ箱を指す古い値が自分の長さまでしか見ないことで余白への書き足しを安全にして
  いたが、D-8 の後は生成コードも参照の数を数えるので、参照の数で判断できる。欄が 8 バイトに収まる。
- **D-12（U-4）クラスはプロセスが終わるまで解放しない**（利用者の決定 2026-12-03）。全部のクラスを持つ表に置く。IC のセルは
  クラスへのポインタを持つがクラスを生かさないので、解放したクラスの番地を別のクラスが使い回すと、セルが誤って当たる（`class_id` は
  使い回さないので起きなかった）。増えるのはクラスの数だけ（REPL の定義し直し・テンプレートの具体化）。
- **D-13（U-2）型の決まらない欄は、種類の札つきの 16 バイトにする**（利用者の決定 2026-12-03・案 1）。関数は具体化できるが、データは
  具体化できない（`mut x: int | str` のフィールドは実行時に種類が変わり、インスタンスのクラスでは表せない。`list[int | str]` の要素も同じ）。
  - 欄は `struct { uint64_t tag; union { int64_t i; double f; uint64_t b; void *p; }; }`（C で書ける）。札は `None`・`int`・`float`・`bool`・
    オブジェクト・箱入り（8 バイトに収まらない珍しい値〔`complex`・関数の値・Python の物など〕は `Value` を入れた別の箱を指す）。
  - **全種類のオブジェクトの語 1 を型の記述へのポインタにそろえる**（インスタンスはクラス、`str` / `list` / `dict` は組み込みの型の記述）。
    番地から型が分かるので、候補が全部オブジェクトの Union（`Vec3 | Body`・trait・protocol・`Optional[Vec3]`）は札なしの 8 バイトの番地
    （`None` は null）。札が要るのは数・`bool`・`None` を含む Union と `Any` だけ。
  - 生成コードは札を比べて期待した種類なら中身を使い（`x is int` の絞り込みも比較 1 回）、違えば遅い道か VM へ。書くときは札で古い中身・
    新しい中身がオブジェクトかを見て参照の数を増減する。共有中（D-2）の値の欄は書きの借用を取ってから書く（16 バイトは 1 命令で書けない）。
  - 札の番号は `.arc` に焼き込まれるので末尾にだけ足し、定義は 1 か所に置く（今の `block` モジュールと同じ）。
  - 8 バイトに詰める形（NaN-boxing）は、`int` が 64 bit を全部使う仕様なので使えない。
- **D-14 インタープリタだけが使うインスタンスの情報は、塊の語 0 より前（負の位置）の接頭部に置く**（利用者の決定 2026-12-04）。
  スレッドごとの `Rc<ClassValue>`（メソッドを引く・非同期タスクの写しはスレッドごとに別）、フィールドごとの可変の印などで、
  確保は接頭部と塊を合わせて 1 回。生成コードと C が見る並び（D-4 の語 0 から）は変わらない。数値以外のフィールドは、`str` /
  `list` / `dict` を番地にするまで（2-4・2-5）塊の欄に今の `Value` のまま置き、2-6 で番地（8 バイト）・D-13 の札つきの欄に縮める。
- **D-16 `list` / `dict` の要素の並びは、静的な型で決める**（利用者の決定 2026-12-04・案 a）。`list[float]` は `f64` の並び、ほかの
  決まった型も型ごとに詰める。抽象的な並び（実行時に種類を見る・D-13 の札つきの欄）にするのは、要素の型が `Any` / trait / Union /
  Protocol のときだけで、それは静的に分かる。
  - `list[float]` に入るのは `float`（とその `new_type`）だけで、`float` と確定できない値（ガード節・`mustbe` を通らない `Any` など）は
    静的な誤り（今の型検査がすでに弾いている）。`float` の `new_type`（`new_type Meter: float`）は `float` のサブクラス扱いで、`list[float]` に
    入れてよい（利用者の決定 2026-12-04・一般の規則は D-17。今の型検査は弾いているので、2-4 の ② で通す。入れると `f64` として持つ）。
  - 同じ容器を共有する `mut` 仮引数へは、要素の型が同じ容器しか渡せない（不変）。`let` 仮引数・束縛・戻り値は写すので共変のまま。
  - 根拠の原則は `language-dev-principles` §1 を利用者の訂正で書き直した（「注釈は最適化ヒントであって意味論の根拠ではない」は誤った
    解釈だった。型は静的に決まり、型を厳密に書くほど静的な検査が厳密になり速くなる）。
- **D-17 `new_type` は、メンバーとデータの並びが基の型と同じサブクラスとして扱う**（利用者の決定 2026-12-04）。`float` に限らない:
  基の型を期待する所（変数・仮引数・容器の要素・フィールド）に入れてよい。実装は、型検査で `new_type` を基の型のサブクラスとして
  通し、入れる所で基の型の表現に直す（`list[float]` に `Meter` を入れると `f64` として持つ）。一般の規則は 2-9 で入れ、それまでは
  2-4 の ② で `list[float]` の要素にだけ通す。
- **D-15 `.arc` は git で追跡しない**（利用者の決定 2026-12-04）。並びを変えるたびに全部の `.arc` が変わるため。使う前に
  `scripts/compile_arcs.ps1` で今の exe から作る（一覧は `gate/arc_modules.txt`・`examples/arc_modules.txt`。`gates_every_time` /
  `check_examples` が前段で呼ぶ）。追跡するのは元の `.ar` を置かない、わざと版の違う `.arc`（`newer_arc` / `older_arc`）と
  `examples/archived/` だけ。

## 2. 未決事項

なし（U-1〜U-4 は D-10〜D-13 で決定）。

## 3. タスク

各タスクで、`gate/` に正常系（結果をコードの中で確かめる）と、禁止の形があれば `_error` のテストを足す。毎回 `gates_every_time.ps1`、
解釈側を触る段は `compare_outputs.ps1 -A`、生成コードを触る段は `gate_fresh_arc.ps1` と `check_native_ir_abi.ps1` を走らせる。
⚠ 並びの版（`OBJECT_LAYOUT`）を上げる段では、基準の exe が新しい `.arc` を読めないので `compare_outputs -A` は使えない。基準のコミットの
worktree（リポジトリの根と同じ長さのパス）で基準の exe が作った `.arc` と、作業ツリーで新しい exe が作った `.arc` で走らせて比べる（2-1）。

### フェーズ 1: 包む段と上限の実験

| # | 内容 | 前提 | 主な検査 |
|---|---|---|---|
| 1-1 | インスタンスを指す型を包むだけの型（`InstRef`）にし、`borrow` / `borrow_mut` / `try_borrow_mut`・同一性（`Rc::ptr_eq` / `Rc::as_ptr`）・`strong_count`・生成を全部その型のメソッドに集める。中身は `Rc<RefCell<InstanceData>>` のまま ✅ 済（2026-12-03・7730U）。`src/interpreter/value/inst_ref.rs` の `InstRef`（`#[repr(transparent)]`・`Deref` なし）に、`new` / `borrow` / `borrow_mut` / `try_borrow` / `try_borrow_mut` / `try_borrow_unguarded` / `replace` / `data_ptr`（`RefCell::as_ptr`）/ `ptr_eq` / `addr`（同一性の鍵）/ `strong_count` / `weak_count` / `increment_strong_count`（`Value::clone` を通さない速い写しの 2 か所）を置き、`Value::Instance` の中身をこの型にした。`Rc` / `RefCell` の API はこの型の外から呼べない（31 ファイル）。単体テスト 4 本（`inst_ref/tests.rs`）。`compare_outputs -A`（`83d43b4b` の exe）928 / 928 一致・負の対照 928 / 928・`gates_every_time` OK・`cargo test` 1486 本（前 1482 本＋4・失敗は 7730U に `DxLib.h` が無い既知の 1 本）・`hash_eq_identity`・`stale_doc_refs` OK | − | `compare_outputs -A`（全部同じ）・`cargo test` の本数 |
| 1-2 | `list` / `dict` も同じく包む（`ListRef` / `DictRef`）。`str`（`SharedText`）は既に 1 つの型 ✅ 済（2026-12-03・7730U）。`src/interpreter/value/coll_ref.rs` に `InstRef` と同じメソッドの組をマクロ（`shared_coll_ref!`）で作り、`Value::List` / `Value::Dict` の中身をこの型にした（辞書の関数・リストの切り出し・`ArPtrProtocol` の書き戻しの型も）。弱い参照を確かめるテスト 2 本のために、テストだけの`downgrade` を置いた（D-3 で一緒に消す）。単体テスト 4 本（`coll_ref/tests.rs`）。`compare_outputs -A`（`1b0f01ff` の exe）928 / 928 一致・負の対照 928 / 928・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`cargo test` 1490 本（前 1486 本＋4・失敗は既知の 1 本）・`hash_eq_identity`・`stale_doc_refs` OK | − | 同上 |
| 1-3 | 上限の実験（試作・コミットしない）: sim_core の `Body`（`name: str`・`pos` / `vel: Vec3`・`trail: list[float]`）を D-4・D-5 の並びで持たせ、生成コードが番地で読み書きする形で、区間 k1・k3・k5・k6 と単価を測る。続けるかを決める ✅ 測定済み（2026-12-04・7730U・利用者の決定でフェーズ 2 へ進む）。`sim_core` を計画の並びの生成コードの形で C に手で書き（確保・解放・伸長・文字列はコールバックの表越し・mimalloc・状態の戻り値・clang `-O3`）、CHECK は 6 区間とも `.arc` と一致。k1〜k5 の合計は今の `.arc` の 130 ms に対し、確かめを省いた形（L1）で 22 ms（1/5.9・C++ のヒープ版 36 ms より速い）、素直な形（L2）で 28 ms。k6 は VM → コンパイル済みのメソッドの呼び出しの境界（1 回約 250 ns・VM の側の引数の組み立て・確保）が 9 割で、この計画では −9% の見込み。記録と表は [object_memory_1_3_upper_bound.md](../implementation_logs/object_memory_1_3_upper_bound.md)、試作は 7730U の `%LOCALAPPDATA%\arrow-dev\tools\proto_1_3` | − | 区間・単価（同じ exe の対照つき） |
| 1-4 | ~~U-2 を決める~~ 不要になった（起票の日に D-13 で決めた・2026-12-03） | − | − |

### フェーズ 2: 並びを替える（インタープリタ側）

| # | 内容 | 前提 | 主な検査 |
|---|---|---|---|
| 2-1 | `class_id` をやめ、クラスへのポインタで照合する（IC のセル・型の判定・組み込みの例外のクラス・`.arc` のガード）。クラスは解放しない（D-12） ✅ 済（2026-12-04・7730U）。ポインタの先は `ClassValue` ではなく、作った後は変えず解放しない型の記述 `ClassDesc`（`src/interpreter/value/class_ptr.rs` の `ClassPtr`・64 バイト境界）: `ClassValue` は非同期タスクへ深い写しを送る（`Rc` / `Cell` を持ちスレッドで共有できない）ので、写しも同じ記述を指すようにした。利用者のクラスは定義ごとに `ClassPtr::new_user`、組み込みのクラスは鍵ごとに 1 つ（`ClassPtr::builtin`）。`ClassValue::class_id` → `desc`。IC のセル（`ast::AttrCache`）は番地を 64 で割った鍵（41 bit）・アクセス 2 bit・slot 21 bit を 1 語に詰める（収まらなければ埋めない）。`is` の覚え・`.arc` のセル・クラスの表（`ClassMap`）も記述の番地。インスタンスの塊は D-4 の位置（語 0 は管理用の語〔今は 0〕・語 1 は記述の番地・語 2 は flags・フィールドは語 3 から）にし、生成コードのガードは語 1 をセルと比べる。`.arc` は version 4（並びの版 `OBJECT_LAYOUT` = 1 を持つ）にし、版の違う DLL（version 1 / 3 は版 0）は作り直すよう知らせて断る（`gate/ffi/native_older_arc_error.ar`・`examples/interop/older_arc_error.ar`）。`gate/` の `.arc` 105 個と `examples/` の 72 個を作り直した（`examples/archived/` と、`DxLib.h` が要る `practical_examples/DxLib/ant_render` は古いまま・後者は 5600X で作り直す）。`gate/lang/classes/class_desc_identity.ar` を足した。検査: 基準（`c0f3e88d`）の exe は古い `.arc` の worktree、新しい exe は作り直した `.arc` で `gate/` を走らせて出力が 935 / 935 一致（`compare_outputs` と同じ比べ方・根のパスを置き換え）・基準の負の対照 935 / 935・`gate_fresh_arc` OK・`gates_every_time` OK（937 件）・`check_native_ir_abi` OK・`hash_eq_identity` OK・`cargo test` 1495 本（前 1492 本＋3・失敗は `DxLib.h` の既知の 1 本）・`check_examples` 786 / 787（落ちた 1 本は 7730U に `libm` の crate が無いためで、基準の exe も同じ）。速度（同じ exe の対照つき・7730U）: k1 が 2〜3% 速く、k5 が約 3% 遅く、最大のメモリが 6% 増えた（塊の先頭が 8 → 24 バイト。2-2 で `Rc` の箱を塊に入れると確保が 1 回減る） | 1-3 | `compare_outputs -A`・`gate_fresh_arc` |
| 2-2 | 管理用の語（D-1・参照の数と借用）をインスタンスの塊の語 0 に置き、`InstRef` の中身を `Rc<RefCell<InstanceData>>` から 1 回の確保（D-14 の接頭部＋塊）に替える。weak の数を無くす（D-3）。フィールドの置き場は今のまま（数値は塊・ほかは接頭部の `boxed_fields`）。参照の数は原子的でない命令（共有中は 2-7） ✅ 済（2026-12-04・7730U）。`InstRef` は塊の語 0 の番地を持ち、確保は接頭部 `InstanceData`（`class`・`boxed_fields`・塊の番地と語の数・40 バイト・`repr(C, align(8))`）と塊の 1 回（フィールドの無いクラスは 64 バイト）。語 0 は参照の数（48 bit）・読みの数（14 bit）・書きの印。借用の守り（`InstReadGuard` / `InstWriteGuard`）は接頭部と塊の番地を直接持ち、最後の参照の解放とパニックは呼ぶ所に展開しない（展開すると VM の k1・k3 が 5〜8% 遅くなった）。`InstanceData` は値として作らず、`new_empty` / `from_c_bytes` / `copy_of` が作りたての `NewInstance`（借用の印なしで読み書きでき、`InstRef::new` で共有する）を返す。`replace` / `data_ptr` / `weak_count` を無くし、塊の番地は `block_ptr`。生成コードは語 0 を読まないので `.arc` の並びの版はそのまま。`gate/lang/classes/instance_copy_block.ar` を足した。検査: `compare_outputs -A`（`3111704c` の exe）937 / 937・負の対照 937 / 937・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`hash_eq_identity` OK・`cargo test` 1498 本（前 1495 本＋3・失敗は `DxLib.h` の既知の 1 本）・wasm のフロントエンド OK。速度（同じ exe の対照つき・7730U）: k5 が VM で 7%・コンパイル済みで 8% 速く、最大のメモリが 7% 減った（2-1 の前より少ない）。ほかの区間は VM で 2〜3% 遅い（対照の幅は 2.5%） | 1-1・2-1 | `compare_outputs -A`・`hash_eq_identity`・最大のメモリ・`cargo test` の本数 |
| 2-3 | 数値以外のフィールドも塊の欄に置く（`boxed_fields` を無くす）。欄は今の `Value` のまま（D-14・縮めるのは 2-6）。初期化の印・可変の印の置き場を決める ✅ 済（2026-12-04・7730U）。欄は今の `Option<(Value, bool)>`（`FieldSlot`・40 バイト・`None` が未初期化・`bool` が欄ごとの可変の印）のまま、塊の先頭の語の直後に並べた（初期化の印と可変の印は欄の中のまま。bit の並びに詰めるのは欄を縮める 2-6）。接頭部は `class`・塊の番地・語の数・欄の数の 32 バイト（`boxed_fields` の確保が無くなった）で、欄の値は `InstanceData` の `Drop` が捨てる。`boxed_fields()` / `boxed_fields_mut()` が塊の中の欄の並びを返す。`copy_of` は写した欄を並べながら新しい塊へ置く（一時の並びを作らない）。生成コードは欄を番地のコールバック越しにしか触らないので、`.arc` の並びの版はそのまま。`gate/lang/classes/instance_copy_block.ar` に凍らせた値の `copy()`（数値以外のフィールド）を足した。検査: `compare_outputs -A`（`7dcc1c89` の exe）938 / 938・負の対照 938 / 938・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`hash_eq_identity` OK・`cargo test` 1498 本（失敗は `DxLib.h` の既知の 1 本）・wasm のフロントエンド OK。速度（同じ exe の対照つき・対照の幅 1%）: VM の k1 が 5%・k2 が 4%・k5 が 4%・k6 が 3.5% 速く、コンパイル済みの k5 が 4% 速く、最大のメモリが 3.5% 減った | 2-2 | 同上・`gate_fresh_arc`・`check_native_ir_abi` |
| 2-4 | `list` / `dict` を D-5 の並び（語 1 は組み込みの型の記述・D-13）にする（要素の型ごとに詰めた領域・挿入順を保つ辞書）。並びは静的な型で決める（D-16）。段に分けて進める: ① 型の穴を塞ぐ（共有する `mut` 仮引数へ渡す容器は不変） ✅ 済（2026-12-04・`types_compatible` の `container_elems_invariant`・`gate/lang/typing/mut_container_invariant_error.ar`・`examples/basics/mut_container_invariant_error.ar`。`gates_every_time` OK・`compare_wasm_frontend` 1088 / 1088・`check_examples` で新たに落ちた例題なし） ② `list` の並び（ⅰ `list` の中身を `ListData` にし、要素の読み書きをメソッド越しにする ✅ 済（2026-12-04）: `src/interpreter/value/list_data.rs`。読むのは `get` / `iter`（`ElemRef`: `Value` の参照か数から作った値）・`with_slice`（読むだけの関数へ）、書くのは `push` / `set` / `extend` / `splice` / `replace_all`（並びに入らない値は `TypeError`）と速い道の `try_push` / `replace_at`（入らなければ値を返して入口へ回す）。連結・繰り返し・切り出しは並びの種類を保つ。並びはまだ `Value` だけ。`compare_outputs -A`（`ec61a26f` の exe）939 / 939・負の対照 939 / 939・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`cargo test` 1498 本（失敗は既知の 1 本）・速度は対照の幅の内 ⅱ 数の並び〔`f64` / `i64`〕と作る場所での種類の選択 ✅ 済（2026-12-04・7730U）: `ListData` の並びに `F64` / `I64` を足した。種類は作る所で型検査が書く（`ast::ElemKindCell`・`Expr::List` と内包の `ForExpr` が持つ。リテラルは自分の型、空の `[]` と内包は受ける所の型〔宣言・代入・`return`・フィールドの既定値と代入・仮引数の既定値〕で決める・`type_check::infer::note_list_kind`）。VM は `PackList`（リテラル）と `BuildEmptyListOf`（型の付いた空の `[]`・内包の蓄積先）、ツリーウォークは `ListData::pack`。連結・繰り返し・切り出し・深い写し・`sorted` は種類を保つ。並びに入らない値を書くと `Value` の並びに広げる（静的な型が広い写し〔`mut e: list[Any] = a`〕は D-16 の共変で別の型を入れてよいので誤りにしない。共有する `mut` 仮引数は ① で不変なので、`list[float]` として共有している並びは広がらない）。`push` / `set` / `extend` / `splice` / `replace_all` は失敗しない形にした。VM の `xs[i]` / `xs[i] = v` の速い道と `num_item_ptr`・`ArPtrProtocol` の書き戻しは数の並びも読み書きする。生成コードはまだ `Value` の並びで作る（数の並びを直接読むのは 3-3）。`gate/lang/collections/list_numeric_store.ar`・単体テスト（`list_data/tests.rs`・`type_check_tests/annotations.rs`）。`compare_outputs -A`（`5d4eda25` の exe）940 / 940・負の対照 939 / 939・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`compare_wasm_frontend` 1089 / 1089・`cargo test` 1506 本（失敗は既知の 1 本）。速度は k5 の VM が 3.7% 遅い（`RefCell<ListData>` が 8 バイト増え、空の `list` 1 つの確保が 48 → 64 バイトになった。`list` を D-5 の塊にすると戻る）、ほかは対照の幅の内。`check_ptr_protocol` は 7730U に MSVC の設定が無く走らせていない ⅲ `float` の `new_type` を `list[float]` に通す ✅ 済（2026-12-04・7730U）: 値の部分は基の型と同じ並びなので、`list[float]` の要素として入れると値の部分（`f64`）が入り、取り出すと親の型（`float`）の値（利用者の指摘）。`int` の `new_type` と `list[int]` も同じ。型検査は入れる所（リテラルの要素・`append` の引数・`xs[i] = v` の値。リテラルは宣言・代入・`return`・フィールドの既定値と代入の右辺）で、基の型が要素の型と同じ `new_type` の式に印を付けて通す（`AstAnnotations::as_base`・`accept_new_type_elem` / `adopt_new_type_elems`）。今の実行時の `Meter` は包んだインスタンスなので、VM は `Op::NewTypeValue`、ツリーウォークは評価の後で値の部分を取り出す。印は入れる所の静的な型で付ける（並びの種類では決めない: `list[Any]` へ写した直後の `list` も数の並びのことがあり、そこへ入れた `Meter` は `Meter` のまま）。生成コードは印を持つ関数をコンパイルしない（VM で動かす。⚠ 技術的な理由は無く、生成コードの側を作っていないだけ: 印の式の後で `get_float_field` / `get_int_field` で値の部分を読み、`list_push_num` などへ数のまま渡せば、コールバックも `.arc` の版も増やさずにコンパイルできる。`=>` / `mustbe` も今は生成コードの対象外。未着手・利用者に説明済み 2026-12-04）。内包の要素・`let f: float = m` などの一般の規則は 2-9。`gate/lang/typing/new_type_in_numeric_list.ar`・`_error.ar`・`examples/typing/` の同名の 2 本。`compare_outputs -A`（`5c06ddd2` の exe）941 / 942（違うのは足したテストだけ・基準の exe は静的な誤り）・負の対照 942 / 942・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`compare_wasm_frontend` 1091 / 1091・`cargo test` 1506 本（失敗は既知の 1 本）・`check_examples` 789 / 790（落ちた 1 本は 7730U に `libm` の crate が無いため） ⅳ `list` を D-5 の塊にする（`Rc<RefCell<ListData>>` をやめ、語 0 を管理用の語・語 1 を組み込みの型の記述にする） ✅ 済（2026-12-04・7730U）: `ListRef` / `DictRef` を 1 つの型 `SharedColl<T>`（`value/coll_ref.rs`）にし、塊は 1 回の確保（語 0 = 管理用の語〔`inst_ref::mgmt` と同じ bit〕・語 1 = `ClassPtr::builtin("list")` / `("dict")` の番地・語 2 から中身）。借用の守りは `CollReadGuard` / `CollWriteGuard`、弱い参照は無くした（D-3・`weak_count` / `downgrade` を消し、テストは参照の数で見る形に直した）。参照を減らす道は呼ぶ所に展開しない（展開した形は VM の k3 で `Value` を捨てる時間が倍近くになった）。空の `list` 1 つの確保が 64 → 48 バイト。`compare_outputs -A`（`b5e63f74` の exe）943 / 943・負の対照 943 / 943・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`hash_eq_identity` OK・`cargo test` 1509 本（失敗は既知の 1 本）。最大のメモリ −1.8%。速度: VM の k1 が 6〜9%・k6 が 6% 遅く、コンパイル済みの k6 も 6〜7% 遅い（同じ exe の対照は 1〜2%）。⚠ スタックのサンプリングでは k1・k6 の間に `list` / `dict` の道（`coll_ref` / `list_data` / `collections`）を通る標本はほぼ 0%（0.5〜0.7%）で、遅れは実行の環（`run_normal`）のコードの並びの違いとみている（参照を減らす道の書き方を 3 通り変えただけで k1 が 0.88〜0.95 の間で動いた）。未解決） ③ `dict` の並び（ⅰ 値をキーと別の並びにする ✅ 済（2026-12-04・7730U）: `DictData` はキー（と保存したハッシュ）を `IndexMap<HKey, ()>`、値を挿入順の `ListData`（`vals`・`map` の位置 `i` の値が `vals` の位置 `i`）に置く。値は `ElemRef` で読む（`value_at` / `iter`）、書くのは `set_at` / `replace_at` / `num_slot_ptr`（`value_at_mut` を無くした）。取り除く・空にするはキーと値を一緒に動かす。`ElemRef` の数から作った値を `ManuallyDrop` にした（捨てる呼び出しが残り、辞書の `d[k] = v` の速い道が 2 割遅かった）。ついでに `num_item_ptr` の数え方の値を計測のビルドでだけ作るようにし、2-4 ② ⅱ で遅くなっていた生成コードの `xs[i] = v` / `xs[i] += v` が 2〜3 割速くなった。`compare_outputs -A`（`cf3b0bbb` の exe）942 / 942・負の対照 942 / 942・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`hash_eq_identity` OK・`cargo test` 1506 本（失敗は既知の 1 本）。速度は 6 区間とも対照の幅の内、辞書の 1 操作はコンパイル済みで `d["s"]` が 5% 遅いほかは幅の内 ⅱ 値の並びを静的な型で決める〔`dict[K, float]` は `f64` の並び〕 ✅ 済（2026-12-04・7730U）: `Expr::Dict` に `ElemKindCell` を足し、型検査がリテラルの値の型と受ける所の型（空の `{}`・`dict[str, Any]` の宣言は `Value` の並び）で書く（`list_elem_kind` / `note_list_kind` が `dict` も見る）。VM はリテラルの後に `PackElems`（`PackList` を改名し `dict` の値も詰める）、ツリーウォークは空の辞書を詰めてから入れる。写しは `DictData::empty_like` で種類を保つ。`gate/lang/collections/dict_numeric_store.ar`・単体テスト。`compare_outputs -A`（`6fd82846` の exe）943 / 943・負の対照 943 / 943・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`hash_eq_identity` OK・`compare_wasm_frontend` 1092 / 1092・`cargo test` 1507 本（失敗は既知の 1 本）。辞書の 1 操作は幅の内（数の並びの値を読むと値を作る分、コンパイル済みの `d[k]` が 0.5 ns 遅い。数のまま読むのは 3-3）） | 1-2・2-2 | 同上・`check_ptr_protocol`（C へ渡す道） |
| 2-5 | ~~`str` を D-11 の形にする~~ 3-6 へ移した（2026-12-04・利用者の決定）: 生成コードは `let t = s`・引数の受け渡しで同じハンドル（アリーナの同じ欄）を共有し参照の数を数えないので、参照の数が 1 に見える文字列をその場で書き足すと `t` や呼び出し元の変数まで変わる（`shared_text.rs` の先頭の試作の記録）。D-11 の前提（生成コードが参照の数を数える・D-8）は 3-1 | − | − |
| 2-6 | フィールドの欄を型ごとに縮める: クラス・`list` / `dict` は番地（8 バイト・`str` は 3-6 まで今の 16 バイト）、型の決まらない欄は D-13 の札つきの 16 バイト（オブジェクトだけの Union は番地）。段に分けて進める: ⅰ フィールドの読み書きを `InstanceData` のメソッド越しにする ✅ 済（2026-12-04・7730U）: 欄の並び（`boxed_fields` / `boxed_fields_mut`・`FieldSlot`・`copy_of`）を `instance.rs` の外へ出さない。読むのは `field_ref`（`ElemRef`）・`held_values`（値として持つフィールドだけ・raw レイアウトの数は含まない）、書くのは `store_field` / `fill_empty_field` / `write_plain_field`（VM の `local.f = v`）/ `num_field_ptr`（生成コードの数のフィールドの番地）、凍らせる・解くのは `freeze_fields` / `unfreeze_fields`、写すのは `copy_mapped`。`compare_outputs -A`（`04371a6b` の exe）943 / 943・負の対照 943 / 943・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`cargo test` 1509 本（失敗は既知の 1 本）・速度は対照の幅の内（初めの形は raw レイアウトの数のフィールドまで走査して k5 が 2 割遅かったので、`held_values` を分けた） ⅱ 可変の印を接頭部の bit の並びに・初期化の印を語 2 に移す（欄から `bool` と `Option` を無くす） ✅ 済（2026-12-04・7730U）: 語 2 を D-4 の形（下位 16 bit = flags〔`INST_*` の u32 を 16 下げた位置・`block::FLAGS_DOWN`〕・上位 48 bit = フィールド 0〜47 の初期化の印）にし、欄を持つクラスの可変の印と 48 番目から先の初期化の印は接頭部の前の bit の並び（確保は [bit の並び][接頭部][塊]・`InstRef::alloc` の `ext`）に置いた。欄は `Value`（32 バイト・未初期化は `Value::None`。以前は `Option<(Value, bool)>` の 40 バイト）。`.arc` の並びの版 `OBJECT_LAYOUT` を 2 にした。`gate/lang/classes/many_fields.ar`（70 個のフィールド）。検査: 基準（`9115b9b6`）の exe は古い `.arc` の worktree、新しい exe は作り直した `.arc` で `gate/` が 942 / 943 一致（違うのは並びの版を言う `native_older_arc_error` の文面だけ）・基準の負の対照 943 / 943・`gates_every_time` OK・`check_native_ir_abi` OK・`hash_eq_identity` OK・`cargo test` 1509 本（失敗は既知の 1 本）・`check_examples` 789 / 790（`libm` の既知の 1 本）。最大のメモリが 8% 減った。速度は VM の k1・k2・k6 とコンパイル済みの k5・k6 が 3〜6% 遅い（同じ exe の対照は 1〜2%）が、スタックのサンプリングでは `InstanceData` の関数の標本は 0.6% で、2-4 の ② ⅳ と同じくコードの並びの違いとみている（未解決） ⅲ 欄を型ごとの大きさにする（数は生の値・クラス / `list` / `dict` は番地・`str` は 16 バイト・ほかは D-13 の札つきの 16 バイト） ✅ 済（札つきの 16 バイトを除く・2026-12-04・7730U）: クラスの定義で `ClassValue::slot_descs`（`SlotDesc` = 種類 `SlotKind` と語の位置）を決め、`float` / `int` / `bool` は 8 バイトの生の値、`str` は 16 バイト、`list[T]` / `dict[K, V]` / Arrow の利用者のクラス（組み込み・例外でない・ほかのクラス名の欄は Python の物が入りうる）は 8 バイトの番地、ほかは `Value`（32 バイト）の欄に置く。接頭部は欄の並びの番地を持つ（`descs`・クラスを引かずに位置を求める）。番地の欄は参照の数を足さずに値の形で見せる（`ElemRef::view`）。VM の属性の読み（`write_field`）と生成コードの数の読み（`with_field`）・子の塊（`field_instance`）は欄の種類ごとに直接読む。欄に入らない値（`list[int]` の欄への `None` など・静的にも誤り）は格納の型の誤り（単体テスト 1 本の期待をこれに合わせた）。`gate/lang/classes/typed_field_slots.ar`。`compare_outputs -A`（`328538cd` の exe）944 / 944・負の対照 944 / 944・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`check_native_ir_abi` OK・`hash_eq_identity` OK・`cargo test` 1509 本（失敗は既知の 1 本）・`check_examples` 789 / 790（`libm` の既知の 1 本）。最大のメモリが 15% 減った（k1〜k6）。速度は VM は対照の幅の内〜5% 遅い（k5）、コンパイル済みの k2 が 13% 遅い（子のインスタンスの塊を返す `ar_attr_block` が、欄の並びを引く分だけ遅くなった。サンプリングで +10%）。札つきの 16 バイト（D-13）は 3-6 へ移した） ~~ⅳ 型の決まらない欄を D-13 の札つきの 16 バイトにする~~ 3-6 へ移した（2026-12-04）: 札つきの欄の中身は 8 バイトで、今の `str`（16 バイト）は箱に入れることになり、`Any` / Union の欄に文字列を入れるたびに確保が要る。`str` を 8 バイトの番地にする 3-6 の後で行う | 2-3・2-4 | 同上・最大のメモリ |
| 2-7 | 共有中の bit（D-2）: タスクへ渡す値と届く値に立て、立った値は原子的に数える。既存の不具合（§0）を直す。タスクと呼び出し元が同じ `mut` の値を読み続けるテストを足す ✅ 済（2026-12-05・7730U）。管理用の語の操作を `inst_ref::mgmt`（`inc` / `dec_is_last` / `try_read` / `try_write` / `end_read` / `end_write` / `mark`）に集め、bit 62 が立っていれば原子的な命令（解放は `Release` と `Acquire` の柵・`Arc` と同じ）、立っていなければ今までどおりの読み書き。インスタンス・`list`・`dict` は同じ語、`str`（`SharedText`）は参照の数の語の最上位の bit。印を立てるのは ① `async_mgr::clone_for_task` が `mut` のまま渡す値（`Value::mark_shared` が届く値を全部たどる・`value/share_mark.rs`） ② 共有中の容器へ入れた値: `list` / `dict` の格納（`push` / `try_push` / `set` / `replace_at` / `push_prehashed` / `set_at`）は書く借用の守りが入れる値に立て、ほかの書き方は借用を返すときに中を走査する（`CollWriteGuard` の `scan`。借りた時点で共有中でなかったときも走査する）、インスタンスは書く借用を返すときに毎回フィールドを走査する。`gate/async/async_mut_share_refcount.ar`（基準の exe は 10 回とも落ちる・新しい exe は 30 回とも通る）・単体テスト 5 本（4 スレッドから 10 万回ずつ複製・解放・借用して数が合う: `list`・インスタンス・`str`、入れ子をたどる・格納で立つ・書いている間に立てた容器を返すときに走査する）。検査: `compare_outputs -A`（`45e544a6` の exe）945 / 946（違うのは足したテストだけ・基準の exe は落ちる）・負の対照 945 / 946（同じテストが基準の exe で毎回違う落ち方をする）・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`hash_eq_identity` OK・`compare_wasm_frontend` 1095 / 1095・`cargo test` 1515 本（失敗は既知の 1 本）。速度（同じ exe の対照つき・7730U）: VM の k3・k5・k6 が 3% 遅い（2 回測って同じ向き・対照の幅は k1 で 4.5%、ほかは 1〜3%）、コンパイル済みは幅の内。参照の数を増減するたびに印の bit を見る分。⚠ **残り**: `Rc` で数える値（タプル・`set` / `frozenset`・`bytes`・関数・ジェネレータ・クラス・インスタンスが持つクラスの `Rc<ClassValue>`）は印を持てず、`mut` で共有すると数の競合が残る（測定: `mut` の `list[tuple[int, str]]` をタスク 3 つと呼び出し元が読み続けると、新しい exe でもスタックのあふれで落ちる。共有中のインスタンスを `let` で受けて写すとクラスの数が競合する）。2-10 で直す（利用者の決定 2026-12-05） | 2-2〜2-6 | `gate/` のタスクのテスト・debug ビルドでの数の検査 |
| 2-8 | 外部言語との境界（Python の包み・同じ物として渡す表・C# / JS の中継・C へ写さずに渡す番地）を新しい型に合わせる。段に分けて進める: ⅰ 外から届いた `list` / `dict` の並びを宣言の型で決める（D-16） ✅ 済（2026-12-05・7730U）: Python の `=> list[T]` / `=> dict[K, V]`（数値のバッファ〔numpy・`array.array`〕は最も内側の `list` を宣言の並びで直接作る）・JS / Python の関数の戻り値（宣言と照合した後に `ffi_boundary::adopt_declared_layout`）・C#（cs-proc）の配列と辞書・`Ptr.to_list()`。`ListData::packed` を足した。単体テスト 2 本（Python の写し・入れ子の並び）。`compare_outputs -A`（`389e9b60` の exe）946 / 946・負の対照 946 / 946・`compare_import_paths -A` 13 / 13・`gates_every_time` OK。`py_boundary_bench`: numpy の配列の `=> list[float]` が 8.5 → 4.9 ns/要素、`=> list[int]` が 7.0 → 5.3、ほかは幅の内 ⅱ `ArPtrProtocol` の引数の数の並びの `list` を写さずに渡す ✅ 済（2026-12-05・7730U）: `f64` / `i64` の並びの `list` は要素の領域の番地を渡し（`value/ptr.rs` の `direct_numeric_arg`・要素の型は写す道と同じ `float64` / `int64`）、呼び出しの間は `list` を借りておく（書き込み用は書く借用。C が書いた中身はそのまま要素になり、書き戻さない）。写す道へ回すのは `Value` の並び・空の `list`・借りられないとき（同じ `list` を書ける引数と重ねて渡した）・ハンドル経路の読むだけの引数（`protocol_done` が呼ばれず最外の呼び出しまで生きるので、借りたままにしない・`protocol_arg_handle`）。`ListData::num_data_ptr` / `num_data_ptr_mut` を足した。`gate/ffi/cpp_numeric_list_direct.ar`・単体テスト 1 本（⚠ 記録した時点ではこの単体テストが落ちていた: 書く借用を持つ前の引数と重ねて渡した `list` を写す道が `borrow()` でパニックした。2026-12-05 に直した: 同じ呼び出しの前の引数が書くために借りている `list` は借りずに読んで写し〔C を呼ぶ前なので誰も書いていない・`HELD_FOR_WRITING`〕、C が書きうる引数として 2 度渡すのは `TypeError`）。`compare_outputs -A`（`9bddbf64` の exe）946 / 946・負の対照 946 / 946・`compare_import_paths -A` 13 / 13・`gates_every_time` OK。10 万要素の `list[float]` を `const ArPtrProtocol*` へ渡す 1 回が 332 → 80 µs。⚠ 書き込み用の引数を渡した呼び出しで、ハンドル経路の中継コードが引数の誤り（`pending_error`）で C を呼ばずに戻ると、`protocol_done` が呼ばれず最外の呼び出しまで借りたままになる（その間に同じ `list` へ書くと借用の誤り）。`check_ptr_protocol` は 7730U に MSVC が無く走らせていない ⅲ 残りの境界（Python の包み・同じ物として渡す表・C# / JS の中継）を点検する ✅ 済（2026-12-05）: 直す所は無かった。Python の包み（`py_interop/arrow_objects.rs`）は包みの型をクラスの記述（`ClassPtr`）で、同じ物として渡す表をインスタンスの番地（`InstRef::addr`）で引き、`id()`・束縛メソッドの受け手の同一性も番地（2-1〜2-4 で直した）。C の構造体のポインタは語 3（`block::FIELDS_OFFSET`）の番地を写さずに渡している（D-4・2-3）。C# / JS の中継は値を JSON で写すので並びに依らない（読むのは `ListData::iter`）。cs-dll の数値の配列は ⅱ の道（呼び出しの間だけ生きる） | 2-2〜2-6 | `compare_import_paths -A`・`check_ptr_protocol`・`py_boundary_bench.ps1` |
| 2-9 | `new_type` を基の型のサブクラスとして扱う（D-17）: 型検査で基の型を期待する所へ通し、入れる所で基の型の表現に直す。`float` に限らない。2-4 の ② で入れた `list[float]` の要素の扱いをこの規則にまとめる ✅ 済（2026-12-05・7730U）: 型検査は、照合が通らなかった所で、式の型が利用者の `new_type` で、その連鎖の祖先（基の型か途中の `new_type`・根のクラス）が期待の型に入るなら、式に祖先までの段数の印を付けて通す（`TypeChecker::accept_as_base`・`new_type_steps_to`。`AstAnnotations::as_base` を段数つきの表にした）。入れる所: 宣言・代入・モジュールの `mut` の大域・`let` 仮引数〔関数・キーワード・メソッド・テンプレート・コンストラクタ・関数の値・`new_type` のコンストラクタ〕・戻り値・フィールドの既定値と代入・`xs[i] = v`・`append` / `set` の `add` / `discard` / `remove`・リテラルの要素〔list / set / tuple / dict のキーと値・入れ子〕・内包の要素・`block_return` / `loop_yield` / `yield` の値。`mut` 仮引数（呼び出し元と共有する）・`new_type` の容器ごと・逆向きは今までどおり静的な誤り。組み込みの `new_type`（`Path` など・組み込み関数は包まずに返すことがある）と根が具体化したテンプレートは対象外。実行時は `Op::NewTypeValue(段数)` / ツリーウォークの `Interpreter::new_type_value`: 段数 0 は包みの `value`、1 以上はその段の親のクラスの同じフィールドのインスタンスを作る（親は `ClassValue::new_type_parent`〔定義したモジュールの大域の番号と名前〕で引く。`Km` を `Meter` の所へ入れると `Meter`、`Pos` を `Vec2` の所へ入れると `Vec2`）。ついでに、モジュールの `new_type` の元の型の名前が 2 回修飾されていた不具合（`m.m.Vec2`・`qualify_module_body`）を直した。型義務 Z8（`let f2: float = m` が誤り）は D-17 で正しい形になったので、「基の型が違う所へ入れる」に置き換えた。`gate/lang/typing/new_type_subclass.ar`・`_error.ar`・`gate/modules/new_type_parent.ar`・`examples/typing/new_type_subclass.ar`・`_error.ar`・単体テスト 2 本。`gates_every_time` OK（954 本）・`compare_outputs -A`（`a030cc03` の exe）952 / 954（違うのは足した 2 本だけ・基準の exe は静的な誤り）・負の対照 954 / 954・`compare_bytecode -A` 951 / 954（足した 2 本と、逆アセンブルの表示が `NEW_TYPE_VALUE 0` になった 1 本）・`compare_import_paths -A` 13 / 13・`compare_wasm_frontend` 1104 / 1104・`type_obligations` 退行なし（STATIC 150）・`cargo test` 1539 本（失敗は既知の 1 本） | 2-4 | `gate/` の正常系と `_error`・`compare_wasm_frontend`・`type_obligations` |
| 2-10 | `Rc` で数える値にも共有中の印（D-2）を付ける: タプル・`set` / `frozenset`・`bytes`・関数・ジェネレータ・クラス・インスタンスが持つクラスの参照（`InstanceData.class`）。2-7 で残った競合（2-7 の行の「残り」）を直す。`mut` の `list[tuple[..]]` をタスクと呼び出し元が読み続けるテストと、共有中のインスタンスを `let` で受けて写すテストを足す（利用者の決定 2026-12-05）。段に分けて進める: ⅰ タプル・`set` / `frozenset`・`bytes`・スライス ✅ 済（2026-12-05・7730U）: 不変の値は `ShRc<T>`（`value/sh_rc.rs`・塊の語 0 が管理用の語・語 1 が組み込みの型の記述・弱い参照なし）、`bytes` はその包みの `SharedBytes`、`set` は `list` / `dict` と同じ `SharedColl<SetData>`（`SetRef`）にした。`share_mark.rs` がこれらの中（`Result` の中も）までたどる。`set` / `frozenset` の遅延の索引（`OnceCell`）は印を立てるときと共有中の `set` の書く借用を返すときに作っておく（`SetData::prepare_shared_reads`・共有中は読みの途中で書かない）。同一性（`id()`・束縛メソッドの受け手・`===`）は塊の番地。コンパイル済みの `s.add(v)` は読みの借用を取らずに読む（取ると 19 → 27 ns）。`gate/async/async_mut_share_tuples.ar`（基準の exe は 5 回とも落ちる・新しい exe は 30 回とも通る）・単体テスト 7 本（`sh_rc/tests.rs`・4 スレッドから 10 万回ずつ複製・解放して数が合う など）。検査: `compare_outputs -A`（`ed455486` の exe）947 / 948（違うのは足したテストだけ・基準の exe は落ちる）・負の対照 947 / 948（同じテストが基準の exe で落ち方を変える）・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`hash_eq_identity` OK・`cargo test` 1525 本（失敗は既知の 1 本）。速度（同じ exe の対照つき・7730U）: 6 区間は VM が対照の幅の内、コンパイル済みの k6 が 4.5% 遅い（対照の幅 2.5%）。⚠ `ShRc` の最後の参照の解放を呼ぶ所に展開しない形（`#[cold]`）にすると、タプルを作らない `for i, x in enumerate(xs)` の VM が 7% 遅くなった（コードの並びの違い）ので、展開する形にした ⅱ インスタンスが持つクラスの参照 ✅ 済（2026-12-05・7730U）: クラスはメソッドの関数・本体の AST（IC のセル）・VM のコードのキャッシュ・`static mut` のセルを持ち、`Rc` の数を原子的にするだけでは足りないので、共有中のインスタンスのクラスは使うスレッドが**自分の写し**（同じ記述）を引くようにした（`value/thread_classes.rs`・`InstanceData::class()`）。スレッドの表に入れるのは、タスクの始めに送られてきたクラス（`async_mgr::run_task`）と、インスタンスに印を立てるスレッドのそのクラス（`InstRef::mark_shared`）。印を立てるときに、そのクラスの深い写しを予備としてプロセスの表に置き、表に無いスレッドは錠を持ったまま予備を深く写して使う。共有中のインスタンスを捨てても接頭部のクラスの参照は返さない（ほかのスレッドが捨てうる・D-12 と同じくクラスは残る）。型の判定・IC の照合（`class_desc()`）と欄の並びの読み（`shape()`）は接頭部のクラスをそのまま読む（作った後に変えない欄）。⚠ 予備から写したクラスの `static mut` は作ったスレッドのものと別（タスクへ送るクラスの写しと同じ規則）。`InstanceData.class` は private の `prefix_class` にし、外からは `class()`（239 か所を書き換えた）。`gate/async/async_mut_share_instance_class.ar`（タスク 4 つと呼び出し元がメソッド・`let` の写し・`copy()`・`is` を使い、タスクが作ったインスタンスを共有中の `list` へ入れる。基準の exe は 10 回とも落ちる・新しい exe は 30 回とも通る）・単体テスト 3 本（`thread_classes/tests.rs`）。検査: `compare_outputs -A`（ⅰ の exe）948 / 949（違うのは足したテストだけ・基準の exe は落ちる）・負の対照 948 / 949（同じテストが基準の exe で落ち方を変える）・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`hash_eq_identity` OK・`cargo test` 1528 本（失敗は既知の 1 本）。速度（同じ exe の対照つき・7730U）: VM は 6 区間とも対照の幅の内か速い（k1・k6 が 5〜8% 速い）、コンパイル済みの k4 が 2 回とも 9% 遅い（10 ms あまりの区間・スタックのサンプリングではクラスの道の標本なし・未解決）、ほかは幅の内 ⅲ 共有中の容器の中の関数・クラス・テンプレートの値 ✅ 済（2026-12-05・7730U）: 関数の値も本体の AST（IC のセル）・VM のコードのキャッシュ・捕捉の表を持つので、ⅱ のクラスと同じく、共有中の値は使うスレッドが**自分の写し**を使う（利用者の決定 2026-12-05: 関数とクラスの値は写し、ジェネレータは誤り）。`Value::Function` / `OverloadedFn` / `Class` / `GeneratorFn` / `TemplateFn` / `TemplateClass` / `TemplateGenFn` を `PtRef<T>`（`value/thread_values.rs`・`ShRc` の塊に持ち主の `Rc<T>` と鍵を持つ）にした。印を立てると鍵を振り、持ち主は印を立てたスレッドの表へ、深い写し（束縛メソッドの受け手は写さず印を立てる・`copy_fn_value`）を予備としてプロセスの表へ置く。`rc()` は鍵が 0 なら持ち主、そうでなければスレッドの表を引き、無ければ錠を持って予備を写す。クラスの値は ⅱ の表（記述で引く）を使う。同一性（`id()`・`===`・ハッシュ）は持ち主の番地。共有中の値の最後の参照を捨てると予備と各スレッドの写しを捨てる（持ち主は捨てない）。重なりの集まりは `OverloadSet` にした。タスクへ `mut` で直に渡したジェネレータはスレッドに縛られる値と同じく切り離した写しを送る（止まっている本体は写せないので、タスクの中で取り出すと `ValueError`）。`gate/async/async_mut_share_functions.ar`（関数・捕捉つきの入れ子の関数・束縛メソッドを入れた共有中の `list` と `dict` をタスク 3 つと呼び出し元が呼び続ける・止まったジェネレータを渡したタスクは誤り。基準の exe は 5 回とも落ちる・新しい exe は 30 回とも通る）・単体テスト 4 本（`thread_values/tests.rs`）。`hash_eq_identity.ps1` が `PtRef::ptr_eq` を同一性の比較として読むようにした。検査: `compare_outputs -A`（ⅱ の exe）949 / 950（違うのは足したテストだけ・基準の exe は落ちる）・負の対照 949 / 950・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`hash_eq_identity` OK・`stale_doc_refs` OK・`cargo test` 1532 本（失敗は既知の 1 本）。速度（同じ exe の対照つき・7730U）: VM の k1 が 5.4%・k6 が 3.9%・k3 が 3.2% 遅い（k1 の対照は幅の内）、ほかとコンパイル済みは幅の内。関数の値を使うたびに `PtRef::rc()` が塊を 1 段たどって鍵を見る分と見ている（スタックのサンプリングでは展開されていて関数として見えない・未解決）。⚠ 最上位の `mut` のジェネレータを本体で読むタスクも切り離した写しを受ける（以前は同じジェネレータを共有して競合していた） ⅳ 残りの値（ジェネレータ・ファイル・`AsyncManager`・`Signal`・`EventLoop`・`FrozenList`・名前空間・C# のオブジェクト・`Code`・`Meta`） ✅ 済（2026-12-05・7730U・利用者の指示「印をつけるようにしてください」）: 共有中の容器の中に入れると参照の数が競合した（ⅲ の残り）。持ち主のスレッドだけが使う値（ジェネレータ・ファイル・`AsyncManager`・`Signal`・`EventLoop`）は `SharedColl`（参照の数と借用の印が原子的）にし、印を立てたスレッドを持ち主として中身の欄 `owner` に書く（`value/thread_owned.rs` の `mark_owned`）。ほかのスレッドが使うと `RuntimeError`（`check_owner`: ジェネレータの取り出し・閉じる・`join`、`ensure_attached` の通るファイル・`AsyncManager`・`Signal`・`EventLoop` の操作。中身を借りずに判定する。ⅲ の決定〔ジェネレータは誤り〕と 7-19 の規則に合わせた）。中身は持ち主だけが触るので中に印は立てず、最後の参照をほかのスレッドで捨てたときは中身を捨てずに残す（`CollKind::may_drop_here`）。どのスレッドでも読める値: `FrozenList` の中身（`SharedColl`）と並びの記述（`ShRc`・再構成用のクラスは `PtRef`）、名前空間（`ShRc`・メンバーに印。`mut` の名前の集合は `Arc`）、C# のオブジェクト（`ShRc`・スタブのクラスは `PtRef`）、`Code`（`ShRc`）、`Meta`（`ShRc`・宣言の AST の `Rc` を展開の表と共有するので共有中なら捨てない・`ShKind::KEEP_WHEN_SHARED`）。弱い参照が無くなったので、生きているジェネレータの表（終了時に `finally` を走らせる）は塊の番地の行にし、本体を捨てると行を 0 にする（`GenLink`）。名前空間の覚え（`Chunk::ns_fns`・`type_test::Binding`）は名前空間の番号（`NsId`・使い回さない）を鍵にした。共有中の `fixed_list` は `let` で受けても余りを返さない（ほかのスレッドが読む領域を作り直していた・以前は `RefCell` の借用の印で落ちていた）。`gate/async/async_mut_share_unmarked.ar`（ジェネレータ・`Signal`・`fixed_list` を入れた共有中の `list` をタスク 3 つと呼び出し元が読み続け、ほかのタスクが呼び出し元のジェネレータ・`Signal` を使うと誤り。基準の exe は 5 回とも落ちる・新しい exe は 30 回とも通る）・単体テスト 5 本（`thread_owned/tests.rs`）。利用者向けの説明: `docs/grammar/10_special_features.md`・`.claude/rules/language-differences.md`。検査: `compare_outputs -A`（ⅲ の exe）950 / 951（違うのは足したテストだけ・基準の exe は落ちる）・負の対照 950 / 951・`compare_import_paths -A` 13 / 13・`gates_every_time` OK・`hash_eq_identity` OK（`SharedColl::ptr_eq` / `ShRc::ptr_eq` も同一性として読むようにした）・`stale_doc_refs` OK・`cargo test` 1537 本（失敗は既知の 1 本）。速度（同じ exe の対照つき・2 回・7730U）: VM の k4 が 2 回とも 3% 遅い（対照の幅 0%）、コンパイル済みの k5 が 3〜7%・k6 が 2% 遅い（対照の幅 1〜2%）、ほかは幅の内 | 2-7 | `gate/` のタスクのテスト・`compare_outputs -A`・速度 |

### フェーズ 3: 生成コードが番地と参照の数を扱う

| # | 内容 | 前提 | 主な検査 |
|---|---|---|---|
| 3-1 | `_impl` の受け渡しをハンドルから番地へ替える（D-8）。参照の数の増減を命令で出し、0 になったら解放のコールバック。共有中の bit が立っていれば原子的な命令 | フェーズ 2 | `check_native_ir_abi`・`gate_fresh_arc`・区間 |
| 3-2 | 借用の確かめを命令で行う（D-1） | 3-1 | 同上 |
| 3-3 | フィールド・`list` / `dict` / `str` の本質的な情報をコールバックなしで読み書きする（長さ・添字・繰り返し・容量の内の追加） | 3-1 | 同上・単価 |
| 3-4 | Union / Protocol / trait の具体化（D-6・D-10）。具体化しない形は VM で動く関数として残す | 3-1 | 同上・`.arc` の大きさ |
| 3-5 | 測り直す（区間・単価・Python・C++ との比較。copy_alloc_speed_plan.md §0.10 と同じ測り方） | 3-1〜3-4・3-6 | `speed_modes.ps1` |
| 3-6 | `str` を D-11 の形（先頭の番地だけ・長さは箱・書き足しは参照の数が 1 のときだけ）にし、`str` のフィールドの欄を 8 バイトにする（2-5 から移した・2-6 では `str` の欄は 16 バイトのまま）。続けて、型の決まらない欄（`Any` / Union など・今は `Value` の 32 バイト）を D-13 の札つきの 16 バイトにする（2-6 の ⅳ から移した）。⚠ 3-5 の測り直しの前に行う | 3-1・2-6 | `str_append_bench.ps1`・`gate/` の正常系・`gate_fresh_arc` |

### フェーズ 4: 例外を状態の戻り値で返す

| # | 内容 | 前提 | 主な検査 |
|---|---|---|---|
| 4-1 | モジュールの中の関数を `{状態, 中身}` を返す形にし、公開の入口は状態と出力の引数にする（D-7） | フェーズ 3 | `check_native_ir_abi`・`gate_fresh_arc` |
| 4-2 | エラースタック（D-7）と、`try` / `except` / `finally`（speed_plan.md 2-23 の着地点）・VM の `vm_raise`・CPython から来た例外との受け渡し | 4-1 | `gate/` の例外のテスト・`debug_session`（トレースバック） |
| 4-3 | コールバックの表を作り直し、利用者のコードを呼びうるコールバックが状態を返す形にする。cpp / rs の中継を合わせ、`.arc` の版を上げる（古い `.arc` は作り直すよう知らせて断る）。known_bugs.md #38 の決定を置き換えたことを記録する | 4-1 | `compare_import_paths -A`・`gate/ffi/newer_arc`・`stale_arc` |
| 4-4 | 測り直し、`partial-compile` スキル・`CLAUDE.md` を新しい並びと受け渡しに合わせる | 4-1〜4-3 | `speed_modes.ps1`・`stale_doc_refs` |
