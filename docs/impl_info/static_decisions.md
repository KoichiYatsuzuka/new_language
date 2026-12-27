# 実行の前に決めること（AST の展開と注釈）

型検査と名前の解決は、実行を速くするための情報を残します。この文書は、何をどの段階で決め、どこに置き、実行の
どこで使うかを書きます。扱うのは次の 4 つです。

- 実行時の型の検査を省けるか
- フィールドを名前で引かずに位置で読めるか
- 多重定義の呼び先をどう決めるか
- 値を複製するか

## 1. 情報の置き場所

AST を書き換えて表すのは、展開（メタ関数・装飾子・テンプレートの具体化）までです。型検査より後の情報は、AST を
書き換えずに次の 4 か所へ置きます。

| 置き場所 | 何を置くか | いつ決まるか |
|---|---|---|
| AST そのもの | 展開の結果（具体化した宣言 `Box[int]`・合成した `__init__`・f-string の連結） | 構文解析・展開 |
| AST のノードのフィールド | `Expr::Ident` の `res`（記憶域）と `konst`（`const` の値） | 型検査・名前の解決 |
| 注釈の表 `AstAnnotations`（`src/type_check/annotations.rs`） | ノードの番号（`node_id`）をキーにした型・特化・複製・呼び出しの情報 | 型検査 |
| 実行時のキャッシュ（AST のノードと `Chunk` のフィールド） | 属性の位置（`AttrCache`）、大域の位置（`SlotCache`）、メソッドの呼び先 | 実行中、初めて通ったとき |

- **`node_id`**: 構文解析が式に振る番号です（`0` は「振っていない」）。カウンタは import 先のパーサと展開器も共有する
  ので、プログラム全体で一意です。単相化は宣言を写すときに番号を振り直す（`template_subst::subst_stmt_renumbered`）
  ので、具体化ごとに別の注釈がつきます。
- **注釈はヒント**です。表に載っていない式（番号が `0` の合成 AST、型が分からない式）は一般の命令で動き、遅くなる
  だけで結果は変わりません。例外は「束縛で何もしない呼び出し」「名前つき引数の並べ替え」「アクセス制限」の 3 つで、
  実行時の確かめを省きます（3・5 節）。前の 2 つは debug ビルドが確かめと突き合わせます。
- AST のフィールドに置くのは、表だと誤った値を使いかねない情報です。表は、別のプログラム（REPL の前のブロックなど）の AST と
  組になることがあります（`ast::ConstCell` の doc）。

## 2. 段階の順序

| 順 | 段階 | 決めること | 場所 |
|---|---|---|---|
| 1 | 構文解析 | `node_id` を振る。f-string を連結に、`import a.b.c` をパッケージを読み込む文の配列に展開する | `src/parser/` |
| 2 | 展開 | メタ関数・装飾子を消す。テンプレートの具体化を普通の宣言 `Box[int]` として、使う文の直前に置く。クラスの本体を確定し、必要なら `__init__` を合成する（`parser::classes::finalize_class_body`） | `src/meta_expand/` |
| 3 | 型検査 `TypeChecker::check_program` | エラーを出し、注釈の表を作り、`konst` を書く。import 先の本体も検査して注釈を付ける（`annotate_module_body`） | `src/type_check/` |
| 4 | 名前の解決 `resolve_program` | `res` を書く | `src/interpreter/resolver.rs` |
| 5 | 読むだけの関数の解析 `readonly_fns::analyze` | 関数の名前ごとに、引数を書き換えないかを決める | `src/readonly_fns.rs` |
| 6 | VM のコンパイル（関数を初めて呼んだとき・最上位は文ごと） | 1〜5 を読んで命令を選ぶ | `src/vm/compiler/` |
| 7 | 実行 | キャッシュを埋める | `src/vm/run/` |

3 と 4 の順序は `resolve_and_annotate` の 1 か所で決めています。`--compile`（ネイティブ）は 3 と 4 の結果を LLVM の生成に
渡します。

## 3. 実行時の型の検査

### 実行時に型を見ないもの

Arrow の値どうしの受け渡しは、型検査が通した時点で正しいとみなし、実行時には型を照合しません。

| 書き方 | 実行時にすること |
|---|---|
| `let x: T = e` / `mut x: T = e` | 型は見ない。`T` が `float` で値が `int` なら `float` に変える（`Op::CoerceFloat` / `exec::vars::coerce_binding`） |
| 仮引数の型注釈 | 型は見ない。複製・`float` への変換・Python のオブジェクトを `let` で受けていないかの確かめ（`bind_param_value`）だけ |
| 戻り値の型注釈 | 見ない |
| 書いたアクセス `obj.x` / `obj.m()` の `private` / `protected` | 見ない（インラインキャッシュも、アクセスレベルを問わず当てる）。名前を文字列で渡す `getattr` / `hasattr` / `setattr` だけ見る |

### 実行時に見るもの

| 場所 | 命令・関数 | 照合の基準 |
|---|---|---|
| `x mustbe T` / `x => T` | `Op::MustBe` / `Op::Cast` | 書いた型（必ず照合する） |
| `block_return v` / `loop_yield v` | `Op::CheckBlockReturn` / `Op::CheckLoopYield` | `->T` の注釈の文字列から決めた `TypeTag`（推論の結果は使わない） |
| フィールドへの格納 | `store_field_checked` | クラスを定義したときに決めた `field_tags` / `field_checks`（数・文字列・真偽値のタグと、クラス・trait・protocol の判定） |
| Python のオブジェクトから読んだ値 | `Op::CheckPyRead` / `Op::CheckPyAttr` / `Op::GetIterChecked` | 型検査が `py_reads` / `py_iters` に載せた宣言の型 |
| 他言語の関数の戻り値 | `check_ffi_return` | 型検査が呼び出しのノードに載せた型（`resolved`） |
| 多重定義の選択 | `overload_param_matches` | 仮引数の注釈（6 節） |
| `let` の値を `mut` の仮引数へ（呼び先が実行時に決まる呼び出し） | 呼び出しの命令の `mut_mask` を `functions/let_args.rs` が見る（コンパイル済みは `CB_CHECK_LET_ARGS`） | 呼び先の仮引数の `mut` |
| 引数の型（呼び先の型が `function` / `Any` / `type` だけの呼び出しと、展開した引数） | `Op::CheckArgTypes`・`functions/arg_types.rs`（コンパイル済みは内部の組み込み `call/types` / `method/types`） | 呼び先の仮引数の注釈（容器は外側の種類だけ） |
| `let` の容器の要素を、組み込み（`map` / `filter` / `sorted` / `min` / `max`）が関数の `mut` の仮引数へ | 組み込みを呼ぶ前に `Interpreter::check_let_elements` が見る（VM は `Op::CallBuiltinKw` の `mut_mask`、コンパイル済みは内部の組み込み `map/let`） | 渡した関数の仮引数の `mut` |
| `let` のレシーバへの `mut self` のメソッド | インスタンスの `INST_IMMUTABLE` のフラグ | — |

### 型で命令を選ぶ

| 注釈 | 型検査が載せる条件 | VM が出す命令 | 外れたとき |
|---|---|---|---|
| `binop_kind` | 二項演算・複合代入の両辺が同じ `int` か `float` | `IntBinLL` / `IntBinLC` / `IntBinGG` / `IntBinSS` / `FloatBin*` | 実行時の値が違えば一般の演算へ。注釈が無いときは局所変数の型注釈から推す（`Compiler::specialized_bin_kind`） |
| `resolved` が `str` | 式の型が `str` | 連結の連なりを `StrConcat`、`s += ..` を `StrAppendLocal` | 文字列でない値が来れば `+` を順に行う |
| `resolved` が `int` / `float` | 属性の読みなど | 型特化の命令の材料（`annot_prim`） | 同上 |

### 束縛で何もしない呼び出し（`trivial_binds`）

型検査は、次をすべて満たす呼び出しを `trivial_binds` に載せます（`mark_trivial_fn_bind` / `mark_trivial_method_bind`）。

- 呼び先が静的に 1 つに決まる（多重定義・テンプレート・`mut` の関数の値・静的メソッドでない）
- 引数が位置引数だけで、数が合う（省いた既定値は焼き入れた分だけ数える）
- どの引数も数・真偽値・文字列で、仮引数の型と同じ（`int` から `float` への変換も無い）

VM は命令の `mut_mask` に `MASK_TRIVIAL_BIND` を立て、実行時は引数の走査と束縛のループを飛ばします。これはヒントの扱いの
例外で、release ビルドは確かめません。debug ビルドは今までの確かめと突き合わせます（`Interpreter::trivial_bind_chunk`）。

### 作るが使っていない情報

`Directive::CheckBefore`（「使う前に動的に検査する」の指示）と `CallInfo` は型検査が作りますが、実行と生成コードは
読みません。読むのはテストと診断（`AR_ANNOT_DIFF=1` の件数）だけです。

## 4. 名前の記憶域

| `Expr::Ident` の `res` | 意味 | 付けるもの |
|---|---|---|
| `Local(slot)` | 関数のフレームの何番目か | 名前の解決（メインプログラムの最上位の `fn` / `gen` の本体） |
| `Global(SlotCache)` | 最上位で宣言した名前。位置は実行中に覚える | 名前の解決（最上位の文と上の関数の本体） |
| `Unresolved` | 名前で引く | 上の対象外（メソッド・入れ子の関数・テンプレート・import 先の本体・合成した AST） |

- `Unresolved` でも、VM のコンパイラが自分で局所変数を数えて（`collect_nested_decls`）、その関数の局所変数なら
  `LoadLocal` を出します。メソッドの局所変数も配列で読みます。番号はリゾルバと同じ順・同じ数でなければならず、
  debug ビルドが突き合わせます（`src/vm/compiler/names.rs` の `NameScopes::local_slot`）。
- `SlotCache` は `(slot_epoch, 位置)` を覚えます。`freeze` が epoch を進めると、全部のキャッシュが外れて引き直します。
- `konst`: 名前がモジュールの最上位の `const`（数・真偽値）を指し、その宣言が読む文より前にあれば、型検査が値を書きます。
  VM はその名前の読みを定数（`Op::Const`）にします。

## 5. フィールドの読み書き

### 名前から位置への表

クラスを定義したとき（`exec_class_def` → `Interpreter::build_field_index`）に、フィールドの名前から位置への表
`ClassValue::field_index` を作ります。

1. 実装した trait のフィールドを、trait を書いた順に先頭へ置く。`Trait::f` と `f` の両方の名前で引ける。同じ名前のフィールドは
   1 つの位置を共有する
2. 自分のフィールドを宣言の順に続ける。trait のフィールドを宣言し直したら、同じ位置を使い、可変性は自分の宣言に従う
3. 位置ごとの可変性・型のタグ・型の判定（`field_mutability_vec` / `field_tags` / `field_checks`）を同じ順に並べる

### インスタンスのレイアウト（`InstanceData`・`src/interpreter/value/instance.rs`）

```text
バイト 0〜7   : 管理用の 8 バイト（参照カウント・借用・共有中のフラグ）
バイト 8〜15  : クラスの型記述子へのポインタ（ClassPtr::addr）
バイト 16〜23 : 下位 16 bit = flags（不変・raw レイアウト・例外・new_type）、bit 16〜63 = フィールド 0〜47 の初期化のフラグ
バイト 24〜   : raw レイアウトのクラスのフィールド（C のレイアウト・宣言の順）か、ほかのクラスのスロット
```

raw レイアウトになるのは、trait を実装せず、フィールドが全部数（`int` / `float` / `int32` などの C の型）で、24 個以下のクラス
です（`RawLayout::for_class`）。位置は C の整列の規則で決めます。ほかのクラスのフィールドはスロットに置きます: 型が決まるもの
（`float` / `int` / `bool` / `str` / `list` / `dict` / Arrow のクラス）は 8 バイト、決まらないもの（`Any`・`Union`・`tuple` など）は
タグと中身の 16 バイトです（`SlotKind`）。インタープリタだけが使う情報は、このブロックより前に置きます。

### VM：箇所ごとのインラインキャッシュ

VM はフィールドの位置を、コンパイルのときには決めません。クラスは実行時に作られ、型の注釈はヒントにすぎない（同じ
`NamedInstance` が他言語のスタブのクラスのこともある）からです。代わりに、読み書きの箇所ごとにキャッシュを持ちます。

1. コンパイラは `obj.f` を `GetAttr(name_idx, cache_idx)` にする。`Compiler::add_name` が名前ごとに `Chunk::attr_caches` の
   枠を 1 つ足すので、枠は箇所ごとに別になる
2. 初めて通ると、キャッシュは空なので外れる。`get_attr_val` が `field_index` を名前で引いて値を読み、
   `(型記述子のポインタを詰めた鍵 ClassPtr::ic_key, 位置, アクセスレベル)` を 64 ビットに詰めて枠に書く（`AttrCache::fill`）
3. 次からは、インスタンスのクラスの鍵が枠と同じなら、位置をそのまま使う（`InstanceData::ic_slot` → `field_value`）
4. 別のクラスのインスタンスが来れば外れて、2 をやり直す（枠は 1 クラス分だけ覚える）

- 局所変数のレシーバは、写さずに読む超命令になります（`GetAttrLocal` / `GetAttrLocal2`（`a.b.c`）/ `SetAttrLocal`）。
- 書き込みの当たりの経路も、フィールドの可変性と型のタグを確かめます（`set_attr_fast` → `store_field_checked`）。
- メソッドの呼び出しも、同じ枠にレシーバのクラスの鍵を覚えます。多重定義でなく、ネイティブのメソッドでもない
  インスタンスメソッドだけです（`fill_method_ic`）。
- ツリーウォーク（定義文の中の式）は `Expr::Attr` のノードの `cache` を使い、仕組みは同じです。

### ネイティブ：ポインタを直接読む

`--compile` の生成コードは、AST から静的に並びを求め（`static_class_layout`。実行時の `RawLayout::for_class` と同じ判定）、
次の条件をすべて満たすフィールドをポインタから直接読み書きします（`direct_read_plan`）。

- 同じモジュールの、raw レイアウトかスロットの位置が宣言だけで決まるクラス（`static_slot_layout`。`private` のメンバーがあってもよい。
  アクセスは型検査が確かめている）
- 読む型が幅かスロットの種類に合う

1. クラスごとに、表（クラスの名前・フィールドごとの名前と `direct_field_info` = 位置 | 幅 << 16 | `mut` << 20）を DLL の
   定数として出す
2. 実行時、箇所ごとに 1 回だけ、実際のクラスが表のとおりかを確かめる（`ClassValue::matches_direct_desc`。名前だけでなく
   位置・幅・可変性まで）
3. 合えばポインタから読む。合わなければ、DLL の中のセル（`i64`）を枠にした、VM と同じキャッシュの経路（`CB_GET_INT_FIELD_IC` / `CB_GET_FLOAT_FIELD_IC` / `CB_GET_ATTR_IC`）を使う

## 6. 多重定義

同じブロック（文の配列・クラスの本体）にある同じ名前の `fn` が多重定義の組です。

### 型検査

- **組の検査**（`check_overload_groups`）: 1 つの実引数の配列が 2 つの候補の両方に合いうるなら、後の定義を
  `OverloadNotDistinguishable` にします。このため、実行時に合う候補はふつう 1 つです。`let` / `mut` と戻り値の型は見分けに使いません。
  `gen`・テンプレート・デコレータつきの定義は、仮引数の型が全部同じ組だけをエラーにします。
- **呼び出しの検査**（`narrow_overloads_by_arg_types`）: 引数の数で候補を絞り、さらに型で絞ります。

  | 残った候補 | 検査 |
  |---|---|
  | 1 つ | その候補で引数を検査する |
  | 0 | `NoOverloadForArgTypes` |
  | 2 つ以上 | 絞らない |

  名前つき引数・可変長・`Any` の引数があるときは絞りません。
- Python のスタブの `@overload` は、最初に当てはまる形を選びます（`select_py_overload`）。
- **選んだ候補は AST にも注釈にも残しません。**

### 実行

定義を実行すると、同じ名前の関数を候補の配列にまとめます（`merge_fn_overload`・メソッドは
`ClassValue::methods: 名前 → Vec<FnValue>`）。呼び出しのたびに `dispatch_overload_evaled` が選びます。

1. 引数の数（必須の数〜固定の仮引数の数・`self` を除く）が合う候補に絞る。無ければ `TypeError`
2. 1 つならそれを呼ぶ
3. 2 つ以上なら、仮引数の注釈に値が合う最初の候補を呼ぶ（`overload_types_match`。コンテナは外側の種類だけを見る）
4. どれも合わなければ、数が合う最初の候補を呼ぶ

### 呼び先が 1 つに決まることを前提にした最適化

次の最適化は、多重定義の呼び出しには使いません（ネイティブのコンパイルは次の節）。

| 最適化 | 内容 |
|---|---|
| メソッドの呼び先のキャッシュ | 5 節 |
| `baked_defaults` | 省いた既定値（数・真偽値）を呼ぶ側の定数にする |
| `arg_orders` | 名前つき引数を位置引数に並べ直して出す。ヒントの扱いの例外で、debug ビルドが `vm_enter_fn_owned` で仮引数の名前と突き合わせる |
| `trivial_binds` | 3 節 |

### ネイティブのコンパイル

多重定義は、定義ごとに別の記号でコンパイルします。記号は元の記号に `$d{書いた順の番号}` を付けたもの（`Box__scale$d1`・
`detached_symbol`）です。読み込む側（`exec/native_module.rs`）も同じ番号を作り、定義（`FnValue::native`）ごとに入口を付けます。

| 呼び出し | 定義の選び方 |
|---|---|
| 生成コードの中で、どの引数の静的な型も 1 つの定義の仮引数の注釈そのもの | コンパイルのときに決め、その定義を直接呼ぶ（`llvm_codegen/overloads.rs` の `static_overload`） |
| ほか（VM からの呼び出し・`Union` / trait の引数・既定値を省いた呼び出しなど） | 実行時に上の手順で選び、選んだ関数の値の入口を呼ぶ |

- `mut self` と `let self` の定義が混ざる名前は、いつも実行時に選びます。不変のレシーバでは `mut self` の定義が候補から外れるためです。
- `static` / `class_method`・テンプレート・`gen`・デコレータ・可変長の仮引数を持つ定義を含む名前も、いつも実行時に選びます。

テンプレートは多重定義ではありません。具体化ごとに別の宣言（`Box[int]`）になり、普通の関数・クラスとして呼びます。

## 7. 値を複製するか

### 複製の規則（意味）

Arrow は値を格納するときに複製します。`let` の値が、ほかの持ち手から書き換わらないようにするためです。

| 場面 | 複製 |
|---|---|
| `mut x = e` / `for mut x in ..` | 深く複製する |
| `let x = <mut の名前>` / `let x = <名前・リテラル以外の式>` | 深く複製して凍らせる |
| `let x = <let の名前>` / リテラル | 共有する |
| `let` の仮引数・`let self` が `mut` の値を受ける | 複製する（`__copy__` があれば呼ぶ） |
| フィールド・要素・辞書・集合への格納、クロージャの取り込み | 複製する（`copy_for_store`） |

### 静的に決めること

**宣言の命令**（`vm::compiler::decls::let_bind`。ネイティブも同じ関数を使う）:

| 右辺 | 判断 | VM の命令 |
|---|---|---|
| `const` の値の読み・リテラル・`let` の局所変数 | `Share` | `StoreLocal` |
| `mut` の局所変数 | `CopyFreezeName` | `StoreLocalCopyFreeze` |
| ほかの式 | `CopyFreezeExpr` | `StoreLocalFreezeInstance` |
| 可変性がコンパイル時に分からない名前（大域） | `FromName` | `StoreLocalFromIdent`（実行時に元の可変性を引く） |

`mut` の宣言は `StoreLocalDeepCopy` です（クロージャが書き換える名前は `StoreCellDeepCopy`）。

**引数のフラグ**（`Compiler::arg_is_mutable` → 命令の `mut_mask`）: 引数ごとに「`mut` の値か」の bit を立てます。
名前なら、その変数の可変性を見ます。それ以外の式は、迷ったら「可変」（複製する側）にします。レシーバの可変性は bit 31
（`MASK_RECV_LET`）です。

**型検査が載せる情報**:

- **`immutable_paths`**（`proven_immutable_path`）: 呼び出しのレシーバ・引数のうち、次をすべて満たす式です。
  - 名前・属性・添字だけの経路で、経路の途中に書き換えられる束縛が無い
  - 途中の段が全部、Arrow のクラスのフィールドか組み込みのコンテナの要素
  - 根が `for` のループ変数なら、回した対象も同じ条件を満たす

  載った式は「`mut` の値」の bit を立てません。
- **`disjoint_args`**（`annotations::arg_is_disjoint`）: 引数ごとに、レシーバ・ほかの引数と重ならないかのフラグです。重ならない
  のは、同じ変数を根にした属性だけの経路で、途中で別のフィールドへ分かれるときです（`self.pos.mix(self.vel)` の
  `self.vel`）。

**プログラム全体の解析**（`readonly_fns`）: 関数の名前ごとに、次のどちらかを決めます。条件は `src/readonly_fns.rs` の
先頭のコメントにあります。

- 読むだけ: `mut` の仮引数が無く、何も書き換えず、受けた値の中身を返さない
- 自分の `mut` 仮引数だけを書き換える

同じ名前の定義が全部その条件を満たすときだけ入れます。コンパイラは関数ごとに 1 回引いて、`Chunk::readonly_name` /
`confined_writer_name` に置きます。

### 実行時の最後の判断（`Interpreter::bind_call_arg`）

`let` の仮引数が `mut` の値を受けるときは、原則として複製します。ただし次のどちらかなら複製しません。

- 呼び先が読むだけの関数で、走っている非同期タスクが無く、値のクラスに `__copy__` が無い
- 引数に「重ならない」のフラグがあり、呼び先が自分の `mut` 仮引数だけを書き換え、走っているタスクが無く、`__copy__` が無い

複製すると決めた後も、`Rc` の参照が呼ぶ側の 1 つだけ（誰とも共有していない・`Interpreter::is_unshared`）なら写しません。
数・文字列・真偽値・`None` は、写しても同じなので最初から写しません（`is_plain_scalar`）。

宣言の複製（`bind_copy_held`）と格納の複製（`copy_for_store`）も、実行時に同じ「共有していなければ写さない」判定をします。
`copy_stats.ps1` が入口ごとの回数を数えます。
