---
name: c-abi-interop
description: Use when working on C/C++ ABI interop — passing values/structs to/from external C/C++ DLLs (import[cpp-dll]/import[cpp-lib]), C ABI type annotations (int8/int32/float32/...), InstanceData raw-block layout, zero-copy vs. shadow-conversion struct passing, or write-back for mutable pointer arguments. This is a design spec + implementation-phase log (P0–P7, all marked done) referenced from many src/ comments.
---

# C ABI 相互運用 — 設計仕様と実装フェーズ

外部言語（C/C++ DLL）との値・構造体受け渡しを、AST 作成時の型解決に基づいて
ゼロコピー（または最小コピー）で行うための確定仕様。

This document is referenced directly from source comments across the codebase (`src/interpreter/value/instance.rs`, `src/ast/mod.rs`, `src/interpreter.rs`, `src/interpreter/value/native.rs`, `src/interpreter/native_api/callbacks.rs`, `src/partial_compiler/{inkwell_codegen,llvm_codegen}/mod.rs`, `src/interpreter/classes/freeze.rs`, `src/interpreter/exec/definitions.rs`, `src/interpreter/eval/native.rs`, `src/parser/imports/cpp.rs`, and example files) via the path `.claude/skills/c-abi-interop/SKILL.md`.

## 確定仕様（ユーザー決定事項）

1. **C ABI 準拠型の導入**: `int8/int16/int32/int64/uint8/uint16/uint32/uint64/float32/float64`
   を型注釈として導入する。
2. **準拠クラスの直接ポインタ渡し**: クラス構造が AST 作成時に解決済みで、全メンバが
   C ABI 型で記述されている場合、そのインスタンスはポインタ（raw ブロック先頭 = `ptr+8`）で
   外部関数に直接渡せる。**対象は C 側がポインタ渡し・参照渡しの関数のみ**。
3. **非準拠クラスの変換渡し**: クラス構造は解決済みだが C ABI 準拠でない場合
   （例: フィールドが Arrow `int` = i64 で C 側は `int` = i32）、AST 展開時に
   **C ABI 準拠のシャドウクラスを生成**し、インスタンス変換 → ポインタ渡しする。
   このオーバーヘッドは許容する。変換不能なフィールド（str, list 等）を含むクラスは
   コンパイルエラー。
4. **write-back**: C 側関数がミュータブルポインタ（`T*`）かつ渡す変数が `mut` の場合、
   関数を抜けた後にシャドウインスタンスを読み戻して元変数に反映する。AST 作成時に展開。
   オーバーヘッド許容。（準拠クラスの直接渡しでは C の書き込みが raw ブロックに
   直接反映されるため write-back 不要 = ゼロコピー）
5. **フィールド順序**: 宣言順。**継承（trait）フィールドは継承順で先頭に配置**し、
   own フィールドがその後に続く。
6. **C/C++ クラスの取り込み**: C ABI に準拠して Arrow クラスへ読み替え可能とする。
   friend 等の機能を持たないシンプルな構造体/クラス（standard-layout かつ
   trivially-copyable 相当）に限定。仮想関数（vtable ポインタ）を持つクラスは対象外。
7. **Arrow 内部は従来どおり typed ABI**: int32 への切り詰め等は行わない
   （Arrow 内の実行時値は常に i64/f64）。C ABI 型はフィールド格納時・境界通過時のみ
   幅変換される（blittable モデル: 書き込み時変換、渡す時はポインタのみ）。
8. **プリミティブはコピー後に直接渡す**（値がスロット/レジスタに乗る — 常に安全）。

## 設計上の解決事項

### C ABI 型の意味論（storage 型方式）
`int32` 等は**独立した実行時値型ではない**。実行時値は従来どおり `Value::Int`(i64) /
`Value::Float`(f64) であり、C ABI 型は以下の場面でのみ意味を持つ:
- クラスフィールド注釈 → raw ブロック内の格納幅・オフセットを決定（書き込み時に切り詰め、
  読み出し時に符号拡張 / f32↔f64 変換）
- 型検査・codegen 上は基底型（int / float）の別名として扱う（`c_abi_base_type()`）

切り詰めは現行 cpp ブリッジの `as i32` と同じ暗黙 truncate を既定とする
（他言語比較: ctypes/LuaJIT/Go と同派閥）。ErrSlot による checked 変換
（OverflowError）への切り替えは将来オプション。

### 値渡し構造体は常に防御コピー
Win64 ABI では 8B 超の by-value 構造体は「呼び出し側が一時コピーを作りポインタを渡す」
規約であり、**callee はその領域を書き換えてよい**。よって raw ブロックを直接渡すと
let/mut を問わずインスタンスが破壊されうる。値渡しは常にスタック一時領域への
memcpy（40–80B で ~2–5ns、C→C の同呼び出しと同額 = Arrow 固有ペナルティなし）。

- `const T*` → raw ブロック直渡し（コピー不要）
- `T*` + mut インスタンス → 直渡し（ゼロコピー write-back）
- `T*` + let インスタンス → **型チェッカーが静的に拒否**
- by-value → 常に一時コピー

### InstanceData raw ブロック（Case C レイアウト）— P1 実装済み
```
Box<[u64]>（8B アラインメント保証）
slot 0      : 管理用の 8 バイト（参照カウント・借用・共有中・object_memory_plan.md D-1・`inst_ref::mgmt`）
slot 1      : クラスの型記述子へのポインタ（`ClassPtr::addr`・object_memory_plan.md 2-1）
slot 2      : 下位 16 bit = flags・bit 16〜63 = フィールド 0〜47 の初期化のフラグ（2-6 の ⅱ）
slot 3..    : フィールド（C ABI レイアウト: 宣言順 + C アラインメント規則）
```
レイアウトの唯一の定義は `interpreter::value::instance::block`（`HEAD_WORDS` / `CLASS_WORD` / `FLAGS_WORD` / `FIELDS_OFFSET`）。
- Arrow コンパイル済みコード → slot 1 のクラスのポインタでクラスを確かめる（ガード）
- 外部ライブラリ → `ptr + block::FIELDS_OFFSET`（`raw_bytes()`）を構造体先頭として使用
- ⚠ 2-1 より前は slot 0 に `[class_id: u32][flags: u32]`（削除済み）を詰め、フィールドは slot 1 からだった
- `INST_HAS_RAW_LAYOUT` フラグ + 初期化のフラグ（バイト 16〜23 の bit 16〜・`block::init_bit`・raw レイアウトは最大 24 スロット・
  object_memory_plan.md 2-6 の ⅱ で flags をバイト 16〜23 の下位 16 bit へ移した）
- アラインメント ≥16 の C 構造体（SSE 型）は対象外（フィールドの始まりは 8B 境界まで）

**P1 実装詳細**（`src/interpreter/value.rs`）:
- `InstanceData { raw: Box<[u64]>, class, boxed_fields }` — 全インスタンスが raw ブロックを持ち、
  先頭の 24 バイトがヘッダ。`flags()` / `set_flags()` アクセサ経由で読み書きする（クラスは `class.desc`）
- `RawLayout::from_fields(&[(name, type_ann)])` — 宣言順 + C アラインメント規則で
  `RawFieldDesc { byte_offset, width }` を計算（`RawWidth`: I8〜F64）
- **適格条件**（`exec_class_def`）: trait 継承なし + 全フィールドがプリミティブ
  （int/float/C ABI 型）+ ≤24 フィールド。適格クラスのフィールドは raw ブロックに格納され、
  `boxed_fields` は空。非適格クラス・組み込みクラス（例外・enum・new_type ラッパー）は従来の
  boxed 形式のまま
- 統一アクセサ: `field_value(idx)` / `store_field(idx, val, mutable)` /
  `slot_initialized(idx)` / `field_mutable(idx)` — raw / boxed を透過的に処理。
  raw 書き込みは幅変換（int32 切り詰め・f32 縮小等）込み、raw 読み出しは符号拡張込み
- 可変性: raw クラスは `field_mutability_vec` + `INST_IMMUTABLE` フラグで表現
  （boxed のスロット別 bool と同義）。初期化追跡は `field_init_bitmap`
- deep_copy / copy(): raw ブロックは **memcpy 1回**（bench_field_access 4.6s → 3.2s）

### P2 実装詳細（cpp ヘッダ → RawLayout 付き Arrow クラス）

- `CStructDef.complete: bool`（`cpp_bridge/types.rs`）: フィールドリストが C/C++ 側の
  レイアウトメンバを**すべて**含むときのみ `true`。配列・ビットフィールド・ネスト構造体・
  未解決型のスキップ、union、継承付きクラスは `false`
- `CStructDef::raw_layout()`: `complete` かつ全フィールドが幅確定プリミティブ
  （整数は C の幅と符号どおり `int8`〜`uint64`（`int_raw_ann`）/ `float`→f32 / `double`→f64）のとき
  `RawLayout` を返す。⚠ 1-6（implementation_plans/ffi_value_exchange_plan.md）より前は整数がすべて i32 で、
  C の `long`（環境依存幅）は対象外だった。`bool` は今も対象外（フィールドの `bool` は 1-6 で扱っていない）
- `header_parser.rs` の simple class 判定（`classify_member_segment`）:
  - `virtual` / `friend` を含むクラスは**構造体リストから除外**（vtable / 非 simple）
  - メソッド宣言・`static`・`typedef`/`using`・ネスト型定義はレイアウト非寄与として無視
  - ビットフィールドは `complete=false`
- **既存バグ修正**: `parse_struct_bodies` が `namespace X { … }` / `extern "C" { … }` を
  不透明ブロックとしてスキップしていた（DxLib.h は全体が `namespace DxLib` のため
  構造体抽出が常に 0 件だった）。スコープブロックには降下するよう修正 →
  DxLib から VECTOR 等 63+ 構造体が Arrow クラス（raw f32/f64/i32 レイアウト付き）として
  登録されるようになった
- 格納は書き込み時変換（blittable モデル）: `VECTOR.x = 0.1` は f32 に縮小されて格納され、
  読み出しは f32 丸め済みの値を返す（C から見える値と常に一致）
- 単体テスト: `header_parser.rs::tests`（13本 — virtual/friend 除外、ビットフィールド、
  継承、union、アラインメント、実 DxLib.h スニペット + 実ファイル）

### Windows LLP64 の注意（→ 解決: implementation_plans/ffi_value_exchange_plan.md 1-6）
C `long` は Windows で 4B、Linux で 8B。以前の `CType::Long → i64` マッピングは
LP64 前提で、Windows の `long` の負の戻り値が壊れていた（-5 → 4294967291）。
⇒ `IntWidth::CLong` を足し、中継 DLL では OS で `i32` / `i64` を選ぶ（`int_rust_type`）。OS は `ar_config.json` の最上位の
`"os"`（無ければ動いている OS・拡張はホストに尋ねる）で、`cpp_header::target`（`target_os()` / `apply_config_os`）が持つ
（ffi_value_exchange_plan.md 7-32。以前は `cfg!(windows)` で、拡張の wasm では常に LP64 だった）。`wchar_t` も同じ
（Windows は UTF-16 の 2 バイト、ほかは UTF-32 の 4 バイト。Arrow へはどちらも UTF-16LE の `bytes`）。
幅と符号は `IntWidth::bits_and_sign` の 1 か所で決め、中継 DLL の Rust の型（`int_rust_type`）と要素型の名前（`c_elem_name`・
`Ptr[T]` の `T`）がどちらも使う（`wchar_t` は Windows で符号なし 16 ビット・ほかで符号付き 32 ビット。7-35 より前は要素型の
名前がヘッダの段階の「符号なし」のままで、Linux で `uint32` になり中継 DLL の `i32` と食い違っていた）。
下の「C の整数型の幅と符号」。

### P3/P4 実装詳細（typed ABI へのポインタ引数統合）

P3（codegen 側の直接渡し／シャドウ変換／write-back）と P4（typed ABI への
`AbiTy::Ptr` 追加）は、cpp ブリッジの呼び出し規約が「AST 生成時ではなく
`NativeFnRef` 解決時（ライブラリロード時）に C 関数シグネチャが確定する」
アーキテクチャのため、**両方ともインタープリタ側（Rust）のみで実装**した
（LLVM codegen 側の変更は不要 — Arrow 内部の typed ABI は従来どおり）。

**`AbiTy::Ptr { mutable, by_value, layout: Arc<RawLayout> }`**（`value.rs`）:
- `layout` は `Arc`（`Rc` ではない）— `NativeFnRef` が AST の `NativeCallCache`
  （`Arc<dyn Any + Send + Sync>`）に格納されるため `Send + Sync` が要求される
- `mutable`: C 側が `T*`（非 const）で書き込みうるか。`by_value` が真のときは無関係
- `by_value`: by-value 構造体引数。C の値渡し意味論上、呼び出し先は常に独立した
  コピーしか見ないため write-back の対象には決してならない

**適格性判定**（`cpp_bridge/codegen.rs::cpp_typed_eligible` /
`exec.rs::build_cpp_typed_sig` — 両者は一致させること）:
`CType::OpaqueStructPtr`（`VECTOR*` 等）・`CType::ByValueStruct`（`VECTOR` 直接）
のうち、対象の `CStructDef` が `raw_layout().is_some()`（P2 参照）のものだけが対象。
戻り値の構造体（by-value 返却）は非対応（ハンドル経路のまま）。

**Rust ラッパー生成**（`gen_dll_fn_typed`）: ポインタ引数は u64 スロットの値を
そのまま `*mut/*const _Struct_{name}` にキャスト、by-value 引数はそのアドレスから
`*_Struct_{name}` としてデリファレンス・コピーしてから値渡しする
（Rust の Copy セマンティクスが Win64/SysV いずれの by-value 呼び出し規約とも
自動的に整合する — 呼び出し先は常にこの関数のスタック上のコピーだけを見る）。

**解決ロジック**（`value.rs::resolve_typed_ptr_arg` / `finish_ptr_arg_cleanup`
/ `PtrArgCleanup`）— 全呼び出し経路で共有する中核関数:
1. 値が `Value::Instance` でなければ `Ok(None)`（typed 経路を諦めてハンドル経路へ）
2. `mutable && !by_value && named_mut == Some(false)`（`let` 変数を書き込み用
   ポインタへ渡そうとした）なら `Err`（既存のハンドルベース `PtrParam::MutPtr` と
   同じ規則・同じ趣旨のエラー）
3. インスタンスの `class.raw_layout` が対象 `layout` と**構造的に完全一致**
   （`raw_layouts_compatible` — オフセット・幅・個数の Vec 比較）すれば
   **ゼロコピー**: フィールドの領域（`raw_bytes()`・`raw.as_ptr() + block::FIELDS_OFFSET`）を直接渡す。書き戻しは不要（同一メモリ）
4. 一致しなければ**シャドウ変換**: フィールドを**宣言順の位置**で対応付けて
   一時バイト列を構築（`build_shadow_raw`）。`T*`（mutable）かつ名前付き
   `mut` 変数のときのみ、呼び出し後にバイト列の内容を元インスタンスへ
   読み戻す（`apply_shadow_raw`）。by-value・const・非名前付き引数は書き戻しなし

**`named_mut: Option<bool>`（呼び出し元の式が named mut/let かの判定）が
利用可能な経路とできない経路**:
| 呼び出し経路 | named_mut 判定 | 備考 |
|---|---|---|
| `call_native_function`（AST 経由、MutPtr パラメータあり） | CallArg から判定 | let 変数は事前チェックループで既にエラー化される |
| `dispatch_native_typed_exprs`（インラインキャッシュ経路） | CallArg から判定 | |
| `dispatch_native_evaled`（**const-only ポインタ関数の主経路**） | 常に `None` | CallArg 情報がない層。write-back 条件 `named_mut==Some(true)` を満たせないため常に安全側（書き戻ししない）に倒れる |
| `ar_call_fn`（ネイティブ→C、コンパイル済み Arrow から） | 常に `None` | アリーナハンドルのみで named-variable の概念がない層 |

**重要な考慮点（実装中に発覚）**: `has_writeback`（`fn_ref.ptr_params` に
`MutPtr` が1つでもあるか）が false の関数（= 全パラメータが const ポインタ、
例: `VectorInnerProduct(const VECTOR*, const VECTOR*)`）は `call_native_function`
から直接 `dispatch_native_evaled` に渡る。当初この経路には Ptr 対応を入れて
いなかったため、const-only 構造体ポインタ関数が**既存の壊れたハンドル経路**
（`OpaqueStructPtr::from_handle` がアリーナハンドルの値をそのままポインタとして
ビットキャストする — 実際のメモリアドレスではないため確実にクラッシュする）に
フォールバックしてしまい、`VectorInnerProduct` 呼び出しが access violation
（0xC0000005）を起こした。`dispatch_native_evaled` にも同じ Ptr 解決ロジック
（named_mut=None）を追加することで解決。**cpp ブリッジで構造体ポインタ引数を
扱う場合は、const-only 関数が必ずこの経路を通ることを踏まえて実装すること**。

また `sig_to_ptr_param_fn`（`exec.rs`）を拡張し、`OpaqueStructPtr` も通常の
`Ptr` と同じ規則で `PtrParam::MutPtr`/`ConstPtr` に分類するようにした。これにより
mutable 構造体ポインタを持つ関数が正しく write-back パス（→ typed Ptr 高速経路）
に入るようになる（以前は `OpaqueStructPtr` が `PtrParam::None` 扱いで
`has_writeback` が常に false になり、構造体の書き込みは考慮されていなかった）。

**検証**（DxLib VECTOR / `VectorAdd` / `VectorScale` / `VectorInnerProduct` /
`DrawPixel3D` で確認、テストスクリプトは検証後削除）:
- ゼロコピー直接渡し（mut 出力・const 入力）— 正しい書き戻しを確認
- const-only 関数（`VectorInnerProduct`）— 修正後に正常動作（140.0 = 内積の正解値）
- by-value 構造体引数（`DrawPixel3D`）— 正常呼び出し
- `let` 変数を mutable pointer へ渡す → `TypeError` で正しく拒否
- シャドウ変換（Arrow 独自クラス `MyVec`（float=f64 フィールド）を VECTOR
  期待関数へ渡す）— mut 変数への書き戻し・const の非書き戻しとも正しく動作

### P5 実装詳細（`T*` + let の静的拒否）

書き込み用ポインタ（`T*` / `VECTOR*` 等）へ不変（`let`）変数を渡すエラーを、
**実行時 TypeError から型検査時の静的エラーへ前倒し**した。既存の型検査機構
（`CallMutParamWithImmutableArg` — `mut` パラメータへ不変値を渡した検査）を
そのまま再利用しており、追加の検査ロジックは不要。

**変更点は 2 つ**（いずれも `src/parser/imports.rs::parse_cpp_import`）:

1. **cpp スタブの mutability マーキング拡張**: パーサが型検査用に生成する
   `Stmt::FnDef` スタブで、従来は `CType::Ptr { mutable: true }`（`int*` 等）のみを
   `mut` パラメータとしていたが、`CType::OpaqueStructPtr { mutable: true }`
   （`VECTOR*` 等の構造体ポインタ）も含めるよう修正。これにより型チェッカーが
   `dx.VectorAdd(let_var, ...)` を静的に `StaticTypeError` として報告する
   （メッセージ: `parameter 'Out' of 'VectorAdd' expects a mutable argument, ...`）。
   `const T*`（`OpaqueStructPtr { mutable: false }`）・by-value 構造体は
   `mut` にしないため、`let` 変数を渡しても正しく通る。

2. **非 UTF-8 ヘッダの読み込み修正（重要な副次バグ）**: `parse_cpp_import` は
   従来 `read_to_string`（厳格 UTF-8）でヘッダを読んでいたが、DxLib.h は
   Shift-JIS の日本語コメントを含むため読み込みが失敗し、**型検査用 body が
   常に空**になっていた（＝ cpp 関数呼び出しの静的型検査が完全にスキップされていた）。
   `read` + `from_utf8_lossy` に変更（実行時の `load_cpp_module` と一致）することで、
   非 UTF-8 ヘッダでも関数スタブが生成され、型検査が有効になる。この修正により
   P5 の静的検査だけでなく、cpp 関数呼び出し全般（引数個数・型）の静的検査も
   初めて機能するようになった。既存 DxLib サンプル 6 本は全て静的エラーなしを確認済み。

**cpp-lib/cpp-dll import の実行時は body を使わない**（`load_cpp_module` が
libloading で解決）ため、スタブの mutability 変更は実行時挙動に影響しない
（型検査専用）。

**動作意味論の差**: 静的検査は「名前付き不変変数」だけでなく一時式
（`VectorAdd(VECTOR(0,0,0), ...)`）も拒否する（`is_mutable_expr` が `Ident` のみ真）。
一方で実行時 `resolve_typed_ptr_arg` は名前付き `let` 変数（`named_mut==Some(false)`）
のみを拒否し一時式は許容する。この差は Arrow 通常関数の `mut` パラメータと同じ
挙動であり、出力ポインタへ一時式を渡すのは無意味（結果が破棄される）なため
静的拒否はむしろ有益。

**例**: `examples/interop/cpp_struct_ptr_error.ar`（+ `examples/interop/test_modules/vec_math.h`）
— `let` インスタンスを `v3_add(V3* out, ...)` へ渡して静的エラーになる自己完結例
（静的検査で停止するため DLL コンパイル不要、MSVC/clang なしで再現可能）。

### P6 実装詳細（ブリッジ間の可変性検査統一 + スタブ型注釈の修正）

全外部言語ブリッジの「書き込み可能参照」を Arrow の `mut` パラメータとして統一的に
型検査するようにした（Arrow ネイティブ関数の `CallMutParamWithImmutableArg` と同一規則）。

**共通コンストラクタ `Param::bridge(name, type_ann, writable_ref)`**（`src/ast/mod.rs`）:
各ブリッジのスタブ生成はこれを経由する。`writable_ref` の対応:
| 言語 | writable_ref = true | 実装箇所 |
|---|---|---|
| C/C++ | 非 const `T*` / `VECTOR*` | `src/parser/imports/cpp.rs`（P5 から継続） |
| C# | `ref`/`out`（ELEMENT_TYPE_BYREF） | `src/parser/cs_assembly/stub_gen.rs`（従来は byref 情報を破棄し常に不変扱いだった） |
| Rust | `&mut self` レシーバのみ | `src/partial_compiler/rs_loader/stubs.rs`。`&mut T` 値引数は `is_param_type` が拒否し、その関数は未対応としてフラグ付きで載る（ffi_value_exchange_plan.md 2-5。将来対応時は writable_ref=true 必須） |

**C# の制限**: `in`（読み取り専用参照）もシグネチャ上 BYREF のため `mut` 扱い
（過剰に厳しい側 — `mut` 変数を渡せば通る）。VS Code 拡張 `cs_assembly.ts` の
`isByRef → mut` 表示と初めて一致した。

**cpp スタブ型注釈の修正（`src/parser/imports/mod.rs::ctype_to_tl_str`）**:
従来は構造体ポインタ・by-value 構造体・全ポインタを一律 `"int"` と注釈しており、
**型解決済みの `mut` パラメータ**（`fn f(mut out: V3): vm.v3_add(out,…)`）を渡すと
`expects 'int' but got 'V3'` の偽エラーになっていた（型未解決変数は Unresolved が
何にでもマッチするため既存例では顕在化しなかった）。修正後:
- プリミティブポインタ → **ポインティ型**（`double*` → `"float"`、`int*` → `"int"`）
  — write-back が書き戻す値型と一致。int 変数を `double*` へ渡すのは静的エラーになる
  （`type_matches` に int→float 暗黙変換はない）
- ⚠ 次の項目は当時の記録。2026-12-26（open_bugs.md の #108）から、構造体の引数は**名義型**: 正確なレイアウトなら `Union[S, Ptr[S], None]`
  （値渡しは `Union[S, Ptr[S]]`）、そうでない値渡しは `S`。同じ名前・同じレイアウトの自分のクラスも別の型で、シャドウ変換（P3 の `MyVec` → `VECTOR*`）に
  届くのは型の分からない値だけ
- 構造体ポインタ・by-value 構造体 → **`"Any"`** — 名義型（構造体名）で縛ると
  構造互換な別名クラスのシャドウ変換（P3 の `MyVec` → `VECTOR*`）と int ハンドル
  経路の両方を壊すため。可変性検査は型注釈と独立に機能する。
  構造的互換性の静的検査（named 型で縛りつつシャドウ互換を許す）は将来課題

**VS Code 拡張の追随**（`native_module.ts::parseCParam` / `pointeePrimType`）:
ホバー表示のポインタ引数型をコンパイラ規則と一致させた（`double*` → float、
構造体ポインタ → Any、`void*` → int）。可変性表示（非 const ポインタ → `mut`）は
従来から一致済み。VSIX 再生成済み。

**テスト**: `src/frontend_tests/type_check_tests/bridge_mutability.rs`
（vec_math.h を用いた統合テスト 6 本 — let 拒否 / mut 変数 / mut パラメータ引き渡し /
`double*` の float・let・int 各ケース）+ `src/parser/cs_assembly/signature.rs::tests`
（BYREF 検出 3 本）。`v3_norm(const V3*, double*)` を vec_math.h に追加。

### P7 実装詳細（プレーン C ヘッダの実行時サポート — vec_math E2E で発覚した 4 バグ修正）

`examples/interop/cpp_struct_ptr.ar` を実際に MSVC でビルド・実行して検証した際に発覚した、
**プレーン C ヘッダ（名前空間なし・extern "C"）** の実行時経路の問題群。
DxLib は「全関数が `namespace DxLib` 内 + 構造体ポインタのみ」だったため
いずれも顕在化していなかった。

1. **ar_config.json のレイヤーマージ**（`cpp_bridge/config.rs::load_cpp_config`）:
   従来は start_dir から遡って**最初に見つかった 1 ファイルで探索を打ち切り**、
   `examples/interop/ar_config.json`（rust 設定のみ）がリポジトリルートの `cpp.msvc` を
   丸ごと隠していた。全祖先ディレクトリの設定を遠い方から順に適用し、近い方が
   キー単位で上書きするよう修正（`tests::layered_config_merges_ancestors`）。

2. **シムの同名衝突（C2733）**（`cpp_bridge/compiler.rs::gen_cpp_shim_source`）:
   名前空間なしの C 関数では、ヘッダの宣言（`int v3_add(V3*, ...)`）と同名の
   extern "C" ラッパー（`int v3_add(void*, ...)`）が**不正なオーバーロード**になり、
   全関数がリトライループで除去され空モジュールになっていた。ラッパーを
   `ar_shim_{name}` で定義し `#pragma comment(linker, "/EXPORT:{name}=ar_shim_{name}")`
   で本名エクスポートする方式に変更（x64 の extern "C" シンボルは無装飾）。
   名前空間ありの関数（DxLib）は従来どおり `__declspec(dllexport)` + 同名定義。

3. **ゼロコピー渡しの二重オフセット**（`value/native.rs::resolve_typed_ptr_arg`）:
   `raw_bytes()` が既にヘッダ 8 バイトをスキップ済みなのに、さらに `.add(8)` して
   **raw+16** を C へ渡していた（1 フィールドずれた読み書き — v3_add の結果が
   "0 0 9" になる）。`raw_bytes().as_ptr()` をそのまま渡すよう修正。
   ※ この経路を通る DxLib のゼロコピー構造体渡しも同様にずれていたはず
   （P3/P4 検証後の raw_bytes リファクタで混入した退行とみられる）。

4. **`AbiTy::OutPtr` — プリミティブ書き込みポインタの typed 経路対応**:
   `v3_norm(const V3*, double*)` のような**構造体ポインタ + プリミティブ書き込み
   ポインタ混在**の関数は typed 非適格 → ハンドル経路 → 構造体引数のハンドルを
   ポインタとしてビットキャスト → segfault だった。`Ptr{inner: Int|Long|Float|Double,
   mutable: true}` を `AbiTy::OutPtr { width: RawWidth }` として typed 適格にした
   （1-6 で `Long` は `Int { width: CLong, .. }` に入り、`width` は C の整数の幅と符号どおりになった）:
   - 呼び出し側がローカル u64 に初期値を width 幅でエンコードし、そのアドレスを渡す
   - 呼び出し成功後、named `mut` 変数へデコードして書き戻す
     （`call_native_function` / `dispatch_native_typed_exprs`。named 情報のない
     `dispatch_native_evaled` / `ar_call_fn` は書き戻しなし = 安全側、P4 の表と同じ）
   - 変更箇所: `value/native.rs`（AbiTy + encode_out_ptr_init/decode_out_ptr）、
     `exec/modules.rs::build_cpp_typed_sig`、`cpp_bridge/codegen.rs`
     （cpp_typed_eligible / gen_dll_fn_typed — 両者一致必須）、
     全 4 dispatch 経路、`native_api/callbacks.rs` の `has_ptr` 判定

**E2E 検証**（`examples/interop/cpp_struct_ptr.ar` + `examples/interop/test_modules/vec_math.c` /
`build_vec_math.ps1` → `vec_math_x64.lib`）: mut ローカル→ゼロコピー write-back
（5 7 9）、mut パラメータ参照引き渡し（5 7 9）、`double*` OutPtr write-back（5.0）。
実装ライブラリは **`_x64.lib` サフィックス必須**（`lib_patterns` 既定値）かつ
**`/MD` でビルド**（シムが `/MD /NODEFAULTLIB:LIBCMT` でリンクするため）。

**既知の残課題（→ 解決: implementation_plans/ffi_value_exchange_plan.md 1-2）**: 引数型が typed 経路に
合わない場合のフォールバック先（ハンドル経路）は構造体ポインタ引数を扱えない（誤った型の引数で segfault しうる）。
⇒ `TypedArgs::marshal` が、構造体ポインタへのインスタンス以外・数値への書き込みポインタへの数値以外を
`Err` にする（ハンドル経路へ落とさない）。構造体ポインタと typed 経路に載らない型（`const char*`・`bool` など）が
混ざった関数は、未対応として静的エラーにする（下の「今の Arrow から呼べない関数」）。
さらに 4-3 で、ハンドル経路の構造体ポインタ・`void*` の引数は `ptr_arg` コールバック（`Ptr` のアドレスか `None` の
NULL・要素型を照合）を通すようになった。インスタンスなど `Ptr` 以外が届いてもエラーで、ハンドル番号をポインタとして
渡すことはもう無い。

### 生のポインタの既定の規則（implementation_plans/ffi_value_exchange_plan.md 4-3）

`char*` / `wchar_t*` の戻り値 → `Option[bytes]`（`make_bytes`）、ほかのポインタの戻り値 → 借用の `Option[Ptr[T]]`
（`make_ptr`・Arrow は解放しない）、`const char*` の引数 → `bytes` か `None`（`bytes_arg`・`str` は静的エラー・D-13）、
`void*` / レイアウトの分からない構造体ポインタの引数 → `Ptr` か `None`（`ptr_arg`）。`Ptr[T]` を受け渡すのは、ヘッダが
構造体と宣言した名前（前方宣言 `typedef struct Db Db;` を含む）だけ。解決できない typedef（`TCHAR` など）へのポインタは
理由つきで使えない。インスタンスを渡して書き戻す構造体ポインタ（P3〜P7）は正確なレイアウトのものだけで、従来どおり
typed 経路を通る。

型つき経路（4-4）: `AbiTy` に `Bool` / `Bytes`（`const char*`）/ `CStr`（`char*` の戻り値）/ `PtrVal`（`void*`・構造体・数値の
ポインタ）/ `Protocol`（`ArPtrProtocol` の引数）を足し、`AbiTy::Ptr`（正確なレイアウトの構造体ポインタ）はインスタンスに加えて
`Ptr[構造体]` も受ける。規則は `value/ptr.rs` の共通関数（`c_string_arg` / `ptr_arg_address` / `protocol_arg`）で、ハンドル経路の
コールバックと同じもの。⚠ `invoke_typed_abi` は**後片付けの前に**戻り値をデコードする（C の関数が引数のバッファを指す
ポインタを返しうるため・`const char* echo(const char* s)`）。`ArPtrProtocol*` の引数は呼び出しの後で `address` が 0 なら
その `Ptr` を無効にする（`PtrProtocolArg::finish`・ハンドル経路は `protocol_done`）。

Arrow → C（4-7・D-14）: `ArPtrProtocol` の引数へ `list` / `bytes` を渡すと、`copied_protocol_arg`（`value/ptr.rs`）が呼び出しの
間だけのコピーを作る（要素の型は中身で決める: int → `int64`・float → `float64`・C の構造体のインスタンス → 構造体名で
`RawLayout::c_size` ずつ並べる・bytes → `uint8`。空・混在は TypeError。解放関数は NULL）。`ArPtrProtocol*` へ `mut` の list を
渡すと、`address` が変わっていなければ呼び出しの後で中身を list へ書き戻す（`ListWriteBack`）。ハンドル経路ではコピーを
`STATE.protocol_args` が最も外側の呼び出しを抜けるまで持つ。⚠ 数の配列（`f64` / `i64`・object_memory_plan.md D-16）の list は
写さずに要素の領域のポインタを渡す（`direct_numeric_arg`・2-8 の ⅱ）: 呼び出しの間は list を借りておき（書き込み用は書く借用）、
C が書いた中身はそのまま要素になる（書き戻さない）。借りられない（同じ list を書ける引数と重ねて渡した）・空・ハンドル経路の
読むだけの引数（`protocol_done` が呼ばれず最外まで生きる・`protocol_arg_handle`）はコピーの経路。`char*`（非 const）は出力バッファ: `mut` の `bytes` のコピーを
渡し（`bytes_buf_arg`）、呼び出しの後で同じ長さの `bytes` として変数へ書き戻す（`bytes(n)` で用意する）。どちらも
型スタブで `mut` を求める（`writable_ref`）ので、`let` を渡すと静的エラー。
⚠ 型検査は cpp のスタブの戻り値の型を `InferredType::from_ann` で読む（`collect_module_types`・4-7）。以前はプリミティブしか
読まず、4-3 以降 `Option[bytes]` / `Option[Ptr[T]]` の戻り値が「分からない」になっていた（`mut` を求める引数へ `let` の
`Ptr` を渡すと偽のエラー）。`char*` の戻り値は `Option[bytes]` なので、`==` の前に `mustbe bytes` で取り出す。

### 今の Arrow から呼べない関数（implementation_plans/ffi_value_exchange_plan.md 1-2）

`CFnSig::unsupported_reason`（`src/cpp_header/types.rs`）が、ヘッダの段階で「正しく受け渡せない」関数を
判定する。**型スタブ（パーサ）と中継 DLL（実行時）の両方がこの 1 か所を使う**。
- 対象: ポインタを返す（`char*`・`wchar_t*`・`T*`・`void*`・構造体ポインタ・関数ポインタ）、
  `void*` / 関数ポインタ / `wchar_t*` / `const T*`（数値。値 1 個か配列か
  分からない）を受ける（⚠ `char*` の出力バッファは 4-7 から使える）、レイアウトの分からない構造体を受け渡す、構造体ポインタと typed 経路に載らない型が混ざる
- 型スタブ: 関数に理由を書いた文字列のデコレータ（`FFI_UNSUPPORTED_MARK`）を付け、`mut` も要求しない。
  型検査は import の時点でそれを集め、使った箇所を `TypeErrorKind::FfiUnsupported` にする
- 実行時: 中継 DLL にもシムにも入れない（`gen_dll_fn` が空を返す・`compile_tl_dll` が除く）
- `const char*` の引数（`ar_to_cstr`）: str 以外・NUL を含む str はエラー（NULL を返し、中継コードは C 関数を
  呼ばずに戻る）。⚠ 以前は None などを黙って空文字列にし、NUL で黙って切っていた
- `CType::CharPtr { wide, mutable }`: `wchar_t*` と非 const の `char*` を区別する（以前は同一視）
- typed 経路の適格条件は `CFnSig::typed_abi_eligible`（`cpp_typed_eligible` はこれに委ねる。
  `build_cpp_typed_sig` もこれと一致させること）

### 値渡し・値返しの構造体（implementation_plans/ffi_value_exchange_plan.md 1-3）

上の「値渡し構造体は常に防御コピー」を、**シム（cpp-lib）・中継 DLL（cpp-dll / cpp-lib）・ハンドル経路・typed 経路の
すべてで「本当に値で受け渡す」**形に揃えた。
- 中継 DLL は C と同じレイアウトの `#[repr(C)] _Struct_{name}` を値で受け渡す（呼び出し規約は Rust の `extern "C"`）。
  シムは実際の型（`c_type_str` が型名を返す）で受け取り・返す。⚠ 以前のシムは値渡しを `void*` で受け取り、
  値返しを静的バッファのアドレスで返していた。typed 経路は値で渡していたので **8 バイトの構造体で segfault**
  （12・16 バイトは x64 の隠しポインタと偶然一致して動いていた）。cpp-dll はシムが無いので値返しで segfault
- 値で受け渡せるのは `CStructDef::raw_layout` があるもの（完全・フィールドが C の整数 / float / double）だけ。
  それ以外を値で受け渡す関数は**生成しない**（`gen_dll_fn` が空を返す）
- ⚠ 1-3 の時点では `CType::Int` が `char` / `short` / `int8_t` / `uint8_t` / `int16_t` / `uint16_t` / `wchar_t` も
  4 バイトとして含んでいて、`unsigned char` × 4 の構造体（DxLib の `COLOR_U8` など）を 16 バイトとして読み書きしていた
  （ゼロコピー渡しも）。1-3 ではそうしたフィールドの構造体を不完全とみなして止め、1-6 で幅を区別して正しく並べた
- 例題: `examples/interop/cpp_{dll,lib}_struct_by_value.ar`（`Rgba8` = `unsigned char` × 4 を含む）・
  `cpp_struct_by_value_layout_error.ar`（配列フィールドの `Mat2`）（`test_modules/ffi_probe.h`）

### C の整数型の幅と符号（implementation_plans/ffi_value_exchange_plan.md 1-6）

`CType::Int { width: IntWidth, signed: bool }`（`src/cpp_header/types.rs`）が C の整数型を幅と符号どおりに表す。
⚠ 以前は `long` / `long long` 以外の整数をすべて `CType::Int`（符号付き 4 バイト）にまとめていた。
- `IntWidth`: `W8` / `W16` / `W32` / `W64` と、プラットフォームで幅の変わる `CLong`（Windows 4 バイト・他 8 バイト）・
  `WChar`（Windows `u16`・他 `i32`）。ヘッダの型名からの対応は `decls.rs::c_int_type` の 1 か所
  （`char` / `short` / `int` / `long` / `long long` / `__intN` / `intN_t` / `uintN_t` / `size_t` / `ptrdiff_t` など。
  `signed` / `unsigned` だけの型は `int`）。`signed char` / `unsigned char` の `*` は `CharPtr` にしない（数値のポインタ）
- Rust の型（中継 DLL）は `int_rust_type`、`RawLayout` の注釈は `int_raw_ann`（`cpp_bridge/types.rs`）の 1 か所。
  `bool` は中継 DLL では `u8`（C の `bool` は 1 バイト）
- Arrow の値はすべて `int`（i64）。**受け取るとき**は C の幅と符号どおりに広げる。`unsigned long long` の 2^63 以上は
  入らないので **OverflowError**（以前は黙って負）。戻り値はハンドル経路が `raise_exc` コールバック・typed 経路が
  `_ErrSlot`。値返しの構造体のフィールドと書き込みポインタの書き戻し（ハンドル経路）は、生成コードが変換結果を
  `TL_EXCEPTION` と比べてすぐ返す（`CType::to_handle_may_raise`）。⚠ 比べないと例外のハンドルが値として使われ、
  呼び出しは正常に終わり、例外は次の呼び出しまで残る。typed 経路の書き戻しは `decode_out_ptr` が `Err` を返す。
  文言は `value::U64_OVERFLOW_MSG` と生成コードの `_U64_MSG` で揃える（単体テストが突き合わせる）。
  **渡すとき**は C の幅に切り詰める（C の暗黙の変換と同じ。範囲外を静的に弾くのは未対応）
- ⚠ 残り: C ABI 型 `uint64` の**フィールド**（raw ブロック）は 2^63 以上を負として読む（P1 の格納型の規約。
  構造体ポインタのゼロコピー渡しで C が書いた値も同じ）。ブリッジの境界の外の、言語の C ABI 型の意味論の問題
- 書き込みポインタ（`AbiTy::OutPtr`）の幅も `int_raw_ann` から決める（`short*` に 4 バイト書いていたのを直した）
- ⚠ 実測した以前の症状（MSVC）: `unsigned char` / `signed char` の戻り値はレジスタの上位のごみまで読んでいた
  （`(unsigned char)300` → 300、`(signed char)-5` → 251）。`short` / `unsigned short` は MSVC が 4 バイトへ広げて返すので
  偶然合っていた
- 例題: `examples/interop/cpp_{dll,lib}_int_widths.ar`（戻り値・引数・`bool`・書き込みポインタ・OverflowError を
  戻り値・書き戻し・構造体のフィールドで捕まえる）・`cpp_u64_overflow_error.ar`（負例）

## 実装フェーズ

| フェーズ | 内容 | 状態 |
|---|---|---|
| **P0a** | C ABI 型注釈の受理（type_check / interpreter / codegen で基底型に解決） | ✅ 実装済み |
| **P0b** | フィールド順序: trait 継承順先頭 + own 宣言順（`build_field_index`） | ✅ 実装済み |
| **P0c** | フラットレイアウトの宣言順統一（`collect_flat_leaves` / `FlatLayout` のアルファベット順ソート除去）。**既存 .arc は要再コンパイル** | ✅ 実装済み |
| **P1** | InstanceData raw ブロック化（`Box<[u64]>` + RawLayout 記述子 + アクセサ書き換え） | ✅ 実装済み |
| **P2** | cpp ヘッダパーサの C++ simple class 対応 + CStructDef → Arrow クラス生成（RawLayout 付き） | ✅ 実装済み |
| **P3** | codegen: 準拠クラスの直接ポインタ渡し / by-value 防御コピー / シャドウクラス変換 + write-back（インタープリタ側で実装、LLVM codegen 変更は不要） | ✅ 実装済み |
| **P4** | typed ABI スロットへのポインタ型追加（`AbiTy::Ptr`）+ 全 dispatch 経路（`call_native_function` / `dispatch_native_typed_exprs` / `dispatch_native_evaled` / `ar_call_fn`）対応 | ✅ 実装済み |
| **P5** | `T*` + let の静的拒否を型チェッカーへ前倒し（`OpaqueStructPtr` mutability マーキング + 非 UTF-8 ヘッダの lossy 読み込み修正）。checked 変換オプションは将来検討（現状は暗黙 truncate を維持） | ✅ 実装済み |
| **P6** | ブリッジ間の可変性検査統一（`Param::bridge` + C# byref → mut + rs 不変条件文書化）+ cpp スタブ型注釈修正（プリミティブポインタ → ポインティ型、構造体ポインタ → Any）+ VS Code 拡張の型表示追随 | ✅ 実装済み |
| **P7** | プレーン C ヘッダの実行時サポート: ar_config.json レイヤーマージ / シム同名衝突の /EXPORT リネーム / ゼロコピー二重オフセット修正 / `AbiTy::OutPtr`（プリミティブ書き込みポインタの typed 経路対応 + named mut 書き戻し） | ✅ 実装済み |
