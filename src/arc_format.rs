//! arc_format.rs — コンパイル済みモジュール（`.arc`）の**形式**: 定数と読み取り。
//!
//! # 形式（version 0）
//!
//! ソースだけを埋め込む。
//!
//! ```text
//! [4 bytes]  magic    : b"TLC\x00"
//! [4 bytes]  version  : u32 LE  (0)
//! [4 bytes]  name_len : u32 LE
//! [name_len] name     : UTF-8 module name
//! [4 bytes]  src_len  : u32 LE
//! [src_len]  source   : UTF-8 source text
//! ```
//!
//! # 形式（version 1）
//!
//! version 0 に、ネイティブにコンパイルした共有ライブラリ（DLL/SO/dylib）を足したもの。
//!
//! ```text
//! （version 0 と同じ 5 項目・version は 1）
//! [4 bytes]  n_fns    : u32 LE  (number of natively compiled functions)
//! for each fn:
//!   [4 bytes]       fn_name_len : u32 LE
//!   [fn_name_len]   fn_name     : UTF-8
//!   [4 bytes]       n_params    : u32 LE
//! [4 bytes]  dll_len  : u32 LE
//! [dll_len]  dll_bytes: raw shared-library bytes
//! ```
//!
//! # 形式（version 3）
//!
//! version 1 に、DLL の生成コードが前提にするコールバックの表の大きさ（使うエントリの最大の番号 + 1）を足したもの
//! （known_bugs.md #29）。表は末尾にスロットを足して伸びるので、読む exe の表がこれより短ければ、DLL は表の外を引いて落ちる。
//! 読み取り（[`parse`]）が [`CALLBACK_TABLE_LEN`] と照らしてエラーにする（CLI も VS Code 拡張も同じ）。
//!
//! ```text
//! （version 0 と同じ 5 項目・version は 3）
//! [4 bytes]  n_callbacks : u32 LE  (callback-table fields the DLL needs)
//! （version 1 の n_fns 以降と同じ）
//! ```
//!
//! ⚠ version 3 より前の exe は version 3 を `unsupported .arc version 3` で読まない（落ちずにエラーになる）。
//!
//! # 形式（version 4）
//!
//! version 3 に、DLL の生成コードが前提にする**オブジェクトのレイアウトの版**（[`OBJECT_LAYOUT`]）を足したもの
//! （object_memory_plan.md D-9・2-1）。生成コードはインスタンスの先頭のブロックをポインタで読み書きするので、レイアウトの違う exe が
//! 読むと別の 8 バイトを読む。読み取りがこの exe の版と照らし、違えば作り直すよう知らせてエラーにする。
//!
//! ```text
//! （version 0 と同じ 5 項目・version は 4）
//! [4 bytes]  n_callbacks   : u32 LE
//! [4 bytes]  object_layout : u32 LE  (OBJECT_LAYOUT of the arrow that compiled it)
//! （version 1 の n_fns 以降と同じ）
//! ```
//!
//! ⚠ version 1 / 3 の DLL はレイアウトの版 0（2-1 より前・インスタンスの先頭の 8 バイトにクラスの番号〔削除済みの class_id〕と flags を詰めた形）で作ったもの
//!   なので、DLL を持つものはエラーにする（埋め込みソースだけの version 0 は読む）。version 4 より前の exe は version 4 を
//!   `unsupported .arc version 4` で読まない。
//! # 形式（version 5）
//!
//! version 4 の表の大きさを、2 つの表の大きさにしたもの（object_memory_plan.md D-18・3-18）。生成コードはコールバックを
//! **インタープリターの表**（`ArCallbacks`・`ar_init` で受け取る）と**実行時の表**（`ArRuntime`・`ar_init_runtime` で受け取る・
//! インタープリターなしで満たせるスロットだけ）から引く。読み取りは、レイアウトの版（表の並びの版を兼ねる・4-3 の ⅱ）を照らしてから、それぞれをこの exe の表（[`CALLBACK_TABLE_LEN`] /
//! [`RUNTIME_TABLE_LEN`]）と照らす。インタープリターの表の大きさが 0 の `.arc` は、インタープリターに頼らない（後で作る単独の
//! 実行時の DLL が読めるのはそれだけ）。
//!
//! ```text
//! （version 0 と同じ 5 項目・version は 5）
//! [4 bytes]  n_callbacks   : u32 LE  (interpreter-table fields the DLL needs)
//! [4 bytes]  n_runtime     : u32 LE  (runtime-table fields the DLL needs)
//! [4 bytes]  object_layout : u32 LE
//! （version 1 の n_fns 以降と同じ）
//! ```
//!
//! ⚠ version 4 の DLL は 1 つの表から全部のエントリを引くので、「古い arrow」としてエラーにする。version 5 より前の exe は version 5 を
//!   `unsupported .arc version 5` で読まない。
//!
//! # 形式（version 6）
//!
//! version 5 からソースを除いたもの（full_compile_plan.md 6-6・D-22）。`arrow --standalone` / `--standalone-exe` が作るプログラムのモジュールは
//! この形で、構文木と型はプログラムの写し（`modules/program.image`）にある。プログラムの外では使えない（[`need_source`] がエラーにする）。
//! 文の無いモジュールは DLL の長さが 0。
//!
//! ```text
//! [4 bytes]  magic, [4 bytes] version (6), [4 bytes] name_len, [name_len] name
//! （version 5 の n_callbacks 以降と同じ）
//! ```
//!
//! ⚠ version 2 は使わない: 取り除いた inkwell の JIT のころ、LLVM のビットコードを持つ version 2 があった
//!   （コミット `a8035d95` で削除済み）。その残りを新しい形として読み違えないよう、番号を飛ばす（今も読まない）。
//!
//! # なぜ `partial_compiler` の外にあるか
//!
//! import の処理（`parser/imports/ar_modules.rs`）は `.arc` から**埋め込みソース**を取り出して型を読む。
//! VS Code 拡張（wasm）でも CLI と同じ import の処理を使うので、形式の読み取りを LLVM・clang・DLL を扱う
//! `partial_compiler/module_compiler.rs`（書き出しと、実行時の DLL の登録）から切り出した
//! （editor_import_resolution_plan.md 3-2）。ファイルは `crate::import_fs` で読む。

use std::path::Path;

pub const MAGIC: &[u8; 4] = b"TLC\x00";
pub const VERSION_V0: u32 = 0;
pub const VERSION_V1: u32 = 1;
pub const VERSION_V3: u32 = 3;
pub const VERSION_V4: u32 = 4;
pub const VERSION_V5: u32 = 5;
pub const VERSION_V6: u32 = 6;

/// この arrow の生成コードが前提にするオブジェクトのレイアウトとコールバックの表の版（version 5 の `.arc` に書き、読み取りが照らす）。
/// ⚠ インスタンス・`str` / `list` / `dict` の配列（`interpreter::value::instance::block` など）を変えたら 1 足すこと
///   （object_memory_plan.md D-9）。コールバックの表の途中に足す・並べ替える・消すときも足す（4-3 の ⅱ から。末尾に足すだけなら、表の長さで古い exe が断る）。
/// - 0: version 1 / 3 の `.arc`（先頭の 8 バイトにクラスの番号〔削除済みの class_id〕と flags）
/// - 1: 2-1（バイト 0〜7 は管理用の 8 バイト・バイト 8〜15 はクラスの型記述子のポインタ・バイト 16〜23 は flags・フィールドはバイト 24 から）
/// - 2: 2-6 の ⅱ（バイト 16〜23 の下位 16 bit が flags・上位 48 bit が初期化のフラグ）
/// - 3: 3-3 の ⅰ（`list` の中身の先頭の 8 バイトが配列の種類のタグ・数の配列は続いて領域のポインタ・長さ・容量。`value::list_block`）
/// - 4: 3-6 の ⅰ（`str` はボックスのポインタだけの 8 バイト・長さはボックスの頭の書いた長さ。`shared_text`・インスタンスの `str` のスロットも 8 バイト）
/// - 5: 3-6 の ⅱ（型の決まらないインスタンスのスロットはタグ付きの 16 バイト・`interpreter::value::tagged_slot`・D-13）
/// - 6: 3-3 の ⅲ〜ⅴ（`dict` のキーの表 `DictTable`・`set` の要素のキーの写し `SetKeys` を生成コードが読む。ⅳ は表のエントリの数で古い exe が
///   断っていたが、ⅴ はスロットの数を変えないので版を上げた）
/// - 7: 3-7 の ③（生成の引数の配列 `ArArg` の種類 3 = `list` の借りたブロックのポインタを `init_slots` / `init_slots_at` へ渡す。古い exe は種類 3 をハンドルと
///   読み違えるので、スロットの数を変えないが版を上げた）
/// - 8: 3-20 の ⅳ（クラスの型記述子 `ClassDesc` に先祖の配列と組み込みの番号を足した・88 バイト。DLL は trait の型記述子も出し、先祖は組み込みの
///   型記述子の表〔`value::builtin_desc_names`〕の番号で指す。⚠ 組み込みの型記述子の表のレイアウトを変えたら上げる）
/// - 9: 4-1 の ⅱ（公開の入口 `_tl` / `_tlb` / `_tlv` が状態を戻り値〔`i32`〕、値を出力の引数で返す・D-7。古い exe は値を戻り値として読むので、
///   レイアウトは変えないが版を上げた）
/// - 10: 4-2 の ⅱ（typed の入口の `ErrSlot` が送出の箇所と呼んだ位置の列〔[`ERR_SLOT_SITES`] 個まで〕を持つ。古い exe は 32 バイトの `ErrSlot` を
///   渡すので、新しい typed 変種が後ろへ書くと壊れる）
/// - 11: 4-3 の ⅰ（利用者のコードを呼びうるコールバックが、失敗を戻り値で伝える・`native_api/callbacks/status.rs`。値を返さなかったものは `i32` を返す。
///   古い `.arc` はエラーの後も続きを走り、新しい exe の戻り値〔`-2` など〕を値として読むので、断って作り直させる）
/// - 12: 4-3 の ⅱ（2 つのコールバックの表から使わないエントリを除き、番号を詰めた。古い `.arc` は古い番号で別の関数を呼ぶ）
/// - 13: full_compile_plan.md 5-8（DLL の公開の記号にモジュールの名前が付いた・`llvm_codegen::public_names`。古い `.arc` の記号は引けない）
pub const OBJECT_LAYOUT: u32 = 13;

/// typed の入口の `ErrSlot`（`interpreter::native_api::ErrSlot`）が持つ箇所の数（object_memory_plan.md 4-2 の ⅱ）。超えた分は数だけ数え、
/// トレースバックには省いた数の枠を出す。⚠ 変えたら [`OBJECT_LAYOUT`] を上げる（生成コードと exe の `ErrSlot` の大きさ）。
pub const ERR_SLOT_SITES: usize = 16;

/// この arrow のコールバックの表のエントリの数（`interpreter::native_api::ArCallbacks` のエントリの数）。同じ版（[`OBJECT_LAYOUT`]）の `.arc` の
/// DLL がこれより大きい表を前提にすれば、読み取りがエラーにする（known_bugs.md #29）。
/// ⚠ 表にスロットを足したらここも足す（`native_api/mod.rs` のコンパイル時の `assert!` が、ずれるとビルドを止める）。
/// 形式の読み取りに置くのは、VS Code 拡張（wasm・`ArCallbacks` を持たない）も CLI と同じエラーを出すため
/// （`compare_wasm_frontend`）。
pub const CALLBACK_TABLE_LEN: u32 = 136;

// 生成コードに専用の経路が無い形の種類（`value_form` / `call_form` の 1 つ目の引数・full_compile_plan.md 5-6）。値を並べるのは
// `llvm_codegen/forms.rs`、走らせるのは `callbacks/forms.rs`。⚠ 番号は `.arc` に入るので、変えずに末尾へ足す。
/// `x => T`（文字列 = 型）。
pub const FORM_CAST: i32 = 0;
/// `x mustbe T`（文字列 = 型と位置の表示を `\x1f` でつないだもの）。
pub const FORM_MUSTBE: i32 = 1;
/// `Undefined`。
pub const FORM_UNDEFINED: i32 = 2;
/// `2j`（値 = 虚部）。
pub const FORM_IMAGINARY: i32 = 3;
/// `slice` の値（値 = 始め・終わり・刻み）。
pub const FORM_SLICE: i32 = 4;
/// 列のリテラルの `*xs`（値 = 作りかけの `list`・展開元。結果は作りかけの `list`）。
pub const FORM_SEQ_EXTEND: i32 = 5;
/// 作りかけの `list` / `dict` を容器にする（数 = 0 `list` / 1 `tuple` / 2 `set` / 3 `dict` と、要素の配列の種類 << 8）。
pub const FORM_SEQ_FINISH: i32 = 6;
/// 辞書のリテラルの `**d`（値 = 作りかけの `dict`・展開元。結果は作りかけの `dict`）。
pub const FORM_DICT_MERGE: i32 = 7;
/// クラスの関数の頭で、本体の `Self` のクラスを束縛する変数の名前（`llvm_codegen/self_class.rs`）。利用者の名前は `$` を含まない。
pub const SELF_CLASS_LOCAL: &str = "Self$0";
/// 本体の `Self`（値 = `self`。無ければ名前による呼び出しの文脈のクラス）。
pub const FORM_SELF_CLASS: i32 = 8;
/// `x is Self`（値 = `x`・`self` かクラス、数 = `is not` か、文字列 = `Self` を含む型）。
pub const FORM_IS_SELF: i32 = 9;
/// `is_OK()` / `is_ERR()` で確かめた `Result` の中の値（数 = `Ok` か）。
pub const FORM_RESULT_INNER: i32 = 10;
/// `new_type` の値を親の型として使う（数 = たどる段）。
pub const FORM_AS_BASE: i32 = 11;
/// `uint` の値を `int` として使う。
pub const FORM_UINT_TO_INT: i32 = 12;
/// `src on handler`（数 = `once` | `async` << 1）。
pub const FORM_SUBSCRIBE: i32 = 13;
/// `src off handler`。
pub const FORM_UNSUBSCRIBE: i32 = 14;
/// 関数の中の `enum` の定義: 引数は明示の値、文字列は `名前` と、メンバーごとの `名前`（明示の値があれば `=` を付ける）を `\x1f` でつないだもの
pub const FORM_ENUM: i32 = 15;
/// `new_type` の値かもしれない値を、親の型を期待する所へ入れる（文字列 = `annotations::base_steps_text` の一覧・open_bugs.md #44）。
pub const FORM_MAYBE_BASE: i32 = 16;
/// これ以上は呼び出しの形。文字列は「引数の名前の並び `\x1e` 外部言語の戻り値の照合の情報 `\x1e` 付け足し」。
///
/// 関数の値とメソッドの呼び出しの数は、C の関数が書いた値を変数へ戻す引数の印（bit i = 引数 i）。0 でなければ、結果は
/// `(戻り値, 引数 i を書いたか, 書いた値, ..)`（印の付いた引数の順）。
pub const FORM_FIRST_CALL: i32 = 32;
/// 関数の値の呼び出し（値 = 関数・引数）。
pub const FORM_CALL: i32 = 32;
/// メソッドの呼び出し（値 = レシーバ・引数、付け足し = 名前）。
pub const FORM_METHOD: i32 = 33;
/// 組み込みの呼び出し（値 = 引数、付け足し = 名前）。
pub const FORM_BUILTIN: i32 = 34;
/// テンプレートの具体化の呼び出し（値 = テンプレート・引数、付け足し = 型引数の並び）。
pub const FORM_TEMPLATE: i32 = 35;

// 値として持つ入れ子の関数の定義の行（DLL の `ar_closures`・full_compile_plan.md 5-5）が書く、名前を捕まえる形。
// 書く側は `llvm_codegen::cells`、読む側は `callbacks/closures.rs`。
/// 定義した時点の値
pub const CAPTURE_VALUE: i64 = 0;
/// 定義した時点の値の写し（`for` の変数）
pub const CAPTURE_COPY: i64 = 1;
/// セルの共有（`mut` の変数・`static mut`）
pub const CAPTURE_CELL: i64 = 2;
/// 自分の名前
pub const CAPTURE_SELF: i64 = 3;
/// 続けて定義した組の相手（組の何番目かを 8 ビット目から上に書く）
pub const CAPTURE_SIBLING: i64 = 4;
/// 足すフラグ: 機械語の本体の仮引数ではない（既定値の式だけが読む）
pub const CAPTURE_ENV_ONLY: i64 = 64;

// `async` のタスクの本体の仮引数の、値の元（full_compile_plan.md 5-7）。書く側は `llvm_codegen::tasks`、読む側は `callbacks/tasks.rs`。
/// 外の関数の書き換えられない変数（写して渡す）
pub const TASK_LET: i64 = 0;
/// 外の関数の `mut` の変数（共有して渡す）
pub const TASK_MUT: i64 = 1;
/// タスクの大域の、同じ名前の変数
pub const TASK_GLOBAL: i64 = 2;

// 捕まえた変数・`static mut` のセルの中の値（`interpreter::Value`・VM のクロージャと同じもの）の、生成コードが直接読み書きする種類の番号
// （バイト 0・`Value` の宣言がこの番号を使う）。数と `str` の中身はバイト 8〜15、真偽値はバイト 1。
pub const CELL_INT: u8 = 0;
pub const CELL_FLOAT: u8 = 2;
pub const CELL_STR: u8 = 4;
pub const CELL_BOOL: u8 = 6;

// 機械語の `gen` が中断・終了したときにセルへ書く、値の種類（full_compile_plan.md 5-7）。書く側は `llvm_codegen::gens`、読む側は
// `native_api/gen_frames.rs`。
/// ハンドル
pub const GEN_HANDLE: i64 = 0;
/// 作りたての値のハンドル（アリーナから取り出してよい）
pub const GEN_FRESH: i64 = 1;
/// `int` の値
pub const GEN_INT: i64 = 2;
/// `float` のビット
pub const GEN_FLOAT: i64 = 3;
/// 本体が終わった（フレームは放した）
pub const GEN_DONE: i64 = 4;
/// 例外で終わった（フレームは放した。例外はスレッドの状態にある）
pub const GEN_FAILED: i64 = 5;

/// この arrow の実行時の表のエントリの数（`interpreter::native_api::ArRuntime` のエントリの数・object_memory_plan.md 3-18）。同じ版の `.arc`
/// の DLL がこれより大きい表を前提にすれば、読み取りがエラーにする。
/// ⚠ 表にスロットを足したらここも足す（`native_api/mod.rs` のコンパイル時の `assert!` が、ずれるとビルドを止める）。
pub const RUNTIME_TABLE_LEN: u32 = 41;

/// `.arc` の中身。
pub struct ArcFile {
    pub module_name: String,
    /// 埋め込みのソース。version 6 は持たない（使う側は [`need_source`] を通す）
    pub source: Option<String>,
    /// ネイティブ部（関数の表 `(名前, 引数の数)` と DLL のバイト列）。version 0 と、version 6 の文の無いモジュールは `None`。
    pub native: Option<(Vec<(String, usize)>, Vec<u8>)>,
}

/// `.arc` から取り出したソース `source` を使う所が通す: 持たない `.arc`（version 6）はエラー（空のモジュールとして扱わない）。
pub fn need_source(source: Option<String>) -> std::io::Result<String> {
    source.ok_or_else(|| {
        let msg = "it was made by `arrow --standalone` and holds no source, so only its own program can use it; \
                   compile the module with `arrow --compile`";
        std::io::Error::new(std::io::ErrorKind::InvalidData, msg)
    })
}

/// `.arc` を読む（`crate::import_fs` 経由）。
pub fn read(path: &Path) -> std::io::Result<ArcFile> {
    let data = crate::import_fs::read(path)?;
    parse(&data).map_err(|msg| std::io::Error::new(std::io::ErrorKind::InvalidData, msg))
}

/// `.arc` のバイト列を読む。
pub fn parse(data: &[u8]) -> Result<ArcFile, String> {
    let mut pos = 0;

    if data.len() < 4 || &data[..4] != MAGIC {
        return Err("not a valid .arc file (bad magic)".into());
    }
    pos += 4;

    let version = read_u32(data, &mut pos)?;
    // version 2 は飛ばした番号（モジュールの doc）。表に無い番号は読まない
    if !matches!(version, VERSION_V0 | VERSION_V1 | VERSION_V3 | VERSION_V4 | VERSION_V5 | VERSION_V6) {
        return Err(format!("unsupported .arc version {version}"));
    }

    let module_name = read_string(data, &mut pos)?;
    let source = if version == VERSION_V6 { None } else { Some(read_string(data, &mut pos)?) };

    if version == VERSION_V0 {
        return Ok(ArcFile { module_name, source, native: None });
    }

    // version 1 / 3 の DLL はレイアウトの版 0、version 4 は今より前の版（モジュールの doc）。どれも DLL は使えない
    if version != VERSION_V5 && version != VERSION_V6 {
        return Err(format!(
            "it was compiled by an older arrow (.arc version {version}, this arrow writes version {VERSION_V5}); recompile it \
             with `arrow --compile`"
        ));
    }
    let need = read_u32(data, &mut pos)?;
    let need_rt = read_u32(data, &mut pos)?;
    let layout = read_u32(data, &mut pos)?;
    // 版を先に照らす: 表の長さは版ごとに変わる（4-3 の ⅱ で短くなった）ので、版が違えば長さは比べられない
    if layout != OBJECT_LAYOUT {
        let which = if layout > OBJECT_LAYOUT { "a newer" } else { "an older" };
        return Err(format!(
            "it was compiled by {which} arrow (its native code uses object layout {layout}, this arrow uses \
             {OBJECT_LAYOUT}); recompile it with `arrow --compile`"
        ));
    }
    if need > CALLBACK_TABLE_LEN {
        return Err(format!(
            "it was compiled by a newer arrow (its native code needs {need} callbacks, this arrow has \
             {CALLBACK_TABLE_LEN}); recompile it with `arrow --compile`"
        ));
    }
    if need_rt > RUNTIME_TABLE_LEN {
        return Err(format!(
            "it was compiled by a newer arrow (its native code needs {need_rt} runtime callbacks, this arrow has \
             {RUNTIME_TABLE_LEN}); recompile it with `arrow --compile`"
        ));
    }

    // version 5 / 6: parse fn export table
    let n_fns = read_u32(data, &mut pos)? as usize;
    let mut exports = Vec::with_capacity(n_fns);
    for _ in 0..n_fns {
        let fn_name = read_string(data, &mut pos)?;
        let n_params = read_u32(data, &mut pos)? as usize;
        exports.push((fn_name, n_params));
    }

    let payload = read_len_prefixed(data, &mut pos)?.to_vec();
    // DLL が空なのは、version 6 の文の無いモジュールだけ
    let native = match payload.is_empty() {
        false => Some((exports, payload)),
        true if version == VERSION_V6 && exports.is_empty() => None,
        true => return Err("its native library is empty; recompile it with `arrow --compile`".to_string()),
    };

    Ok(ArcFile { module_name, source, native })
}

/// バイト列の現在位置から u32 をリトルエンディアンで読み取り、位置を4バイト進める。
fn read_u32(data: &[u8], pos: &mut usize) -> Result<u32, String> {
    if data.len() < *pos + 4 {
        return Err("unexpected end of .arc data".into());
    }
    let v = u32::from_le_bytes(data[*pos..*pos + 4].try_into().unwrap());
    *pos += 4;
    Ok(v)
}

/// バイト列の現在位置から `len` バイトのスライスを返し、位置を進める。
fn read_bytes<'a>(data: &'a [u8], pos: &mut usize, len: usize) -> Result<&'a [u8], String> {
    if data.len() < *pos + len {
        return Err("unexpected end of .arc data".into());
    }
    let slice = &data[*pos..*pos + len];
    *pos += len;
    Ok(slice)
}

/// `[u32 LE length][bytes]` を読み取りスライスを返す。
fn read_len_prefixed<'a>(data: &'a [u8], pos: &mut usize) -> Result<&'a [u8], String> {
    let len = read_u32(data, pos)? as usize;
    read_bytes(data, pos, len)
}

/// `[u32 LE length][UTF-8 bytes]` を読み取り String を返す。
fn read_string(data: &[u8], pos: &mut usize) -> Result<String, String> {
    let bytes = read_len_prefixed(data, pos)?;
    String::from_utf8(bytes.to_vec()).map_err(|_| "invalid UTF-8 in .arc data".to_string())
}
