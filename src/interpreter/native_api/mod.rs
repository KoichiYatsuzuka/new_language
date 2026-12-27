// native_api.rs — Interpreter-mediated value table and C callbacks for native compiled modules.
//
// All values crossing the native ABI boundary are represented as `i64` handles:
//   TL_NONE  (0) = None
//   TL_TRUE  (1) = Bool(true)
//   TL_FALSE (2) = Bool(false)
//   TL_STOP_ITER (-1) = iteration exhausted sentinel
//   h >= 3   = index into the thread-local VALUE_ARENA Vec<Value>
//   PINNED_BASE <= h < PINNED_BASE + PINNED_SLOTS = a loop variable's pinned slot (`arena_store.rs`)
//
// A compiled module's DLL receives ArCallbacks via `ar_init` and ArRuntime via `ar_init_runtime`; the relay DLL of a C / C++ / Rust
// library receives ArRelay (`callbacks/relay.rs`) via `ar_init_relay`.
// All heavy operations (attribute access, function calls, binops) route through
// the interpreter held in CURRENT_INTERP.

use std::cell::RefCell;

use super::{Interpreter, Value};

// ── Handle constants ─────────────────────────────────────────────────────────

pub const TL_NONE: i64 = 0;
pub const TL_TRUE: i64 = 1;
pub const TL_FALSE: i64 = 2;
pub const TL_STOP_ITER: i64 = -1;
/// Sentinel returned by CB_RAISE: native code raised an exception stored in PENDING_RAISE.
pub const TL_EXCEPTION: i64 = -2;

// ── Typed ABI error slot ─────────────────────────────────────────────────────

/// `{name}_typed` エントリのエラー出力スロット。呼び出し側がスタックに確保して渡す。
/// ネイティブコードは raise 時にここへ書き込み、status 1 を返す。
/// 文字列ポインタは DLL 内の静的領域を指す（DLL がロードされている限り有効）。
///
/// LLVM 側レイアウト（オフセット固定・8 バイト境界）:
///   +0:  type_ptr (ptr)   — 例外クラス名（例: "ValueError"）
///   +8:  type_len (i64)
///   +16: msg_ptr  (ptr)   — メッセージ文字列
///   +24: msg_len  (i64)
///   +32: n_sites  (i64)   — 生成コードが書いた箇所の数（object_memory_plan.md 4-2 の ⅱ。[`ERR_SLOT_SITES`](crate::arc_format::ERR_SLOT_SITES) を超えても数える）
///   +40: raised   (i64)   — 1 = 最初の箇所が `raise` 文（例外に位置のフィールドを書く）・0 = 演算のエラー
///   +48: sites    (ptr × ERR_SLOT_SITES) — 箇所（`ArRaiseSite`・DLL の定数）。0 が送出・エラーの箇所、続きが呼んだ側の typed 変種の呼び出しの位置
/// cpp の中継は +0〜+31 だけを書く（`n_sites` は呼ぶ側が 0 にしておく）。
#[repr(C)]
pub struct ErrSlot {
    pub type_ptr: *const u8,
    pub type_len: u64,
    pub msg_ptr: *const u8,
    pub msg_len: u64,
    pub n_sites: u64,
    pub raised: u64,
    /// `n_sites` 個（`ERR_SLOT_SITES` まで）だけ書かれる。ほかは読まない（呼ぶたびに 0 で埋めない）。
    pub sites: [std::mem::MaybeUninit<*const ArRaiseSite>; crate::arc_format::ERR_SLOT_SITES],
}

impl Default for ErrSlot {
    fn default() -> Self {
        ErrSlot {
            type_ptr: std::ptr::null(),
            type_len: 0,
            msg_ptr: std::ptr::null(),
            msg_len: 0,
            n_sites: 0,
            raised: 0,
            sites: [std::mem::MaybeUninit::uninit(); crate::arc_format::ERR_SLOT_SITES],
        }
    }
}

/// typed の入口の失敗（[`ErrSlot::into_typed_error`]・`value::invoke_typed_abi`）。
pub enum TypedAbiError {
    /// `"<型>: <文>"` の文字列（箇所の無いエラー・cpp の中継・戻り値の読み取りのエラー）
    Text(String),
    /// 箇所を持つエラーから組んだ例外（位置のフィールドと枠・object_memory_plan.md 4-2 の ⅱ）
    Raised(crate::interpreter::RaisedError),
}

impl ErrSlot {
    /// スロットの内容を `"TypeName: message"` 形式のエラー文字列に変換する。
    /// 既存の raise 経路（`"<型>: <文>"`）と同じ形式。型の名前が空なら `RuntimeError`。
    pub fn to_error_string(&self) -> String {
        let type_name = self.type_name().unwrap_or_else(|| "RuntimeError".to_string());
        format!("{type_name}: {}", self.message())
    }

    /// 例外の型の名前（空なら `None`）。
    pub fn type_name(&self) -> Option<String> {
        Some(read_slot_text(self.type_ptr, self.type_len)).filter(|t| !t.is_empty())
    }

    /// 例外の文面（無ければ空）。
    pub fn message(&self) -> String {
        read_slot_text(self.msg_ptr, self.msg_len)
    }

    /// 生成コードが書いた箇所の枠（0 がいちばん内側・object_memory_plan.md 4-2 の ⅱ）。`ERR_SLOT_SITES` を超えた分は、省いた数を名前にした
    /// 位置の無い枠 1 つにする（黙って捨てない）。
    pub fn site_frames(&self) -> Vec<crate::interpreter::StackFrame> {
        let max = crate::arc_format::ERR_SLOT_SITES;
        let n = self.n_sites as usize;
        let mut frames: Vec<_> = self.sites[..n.min(max)]
            .iter()
            // SAFETY: 生成コードは `n_sites` 個（`ERR_SLOT_SITES` まで）の箇所を書き終えてから数を書く
            .map(|s| site_frame(unsafe { &*s.assume_init() }))
            .collect();
        if n > max {
            frames.push(crate::interpreter::StackFrame {
                file: "".into(),
                line: 0,
                col: 0,
                fn_name: format!("<{} compiled frames omitted>", n - max),
                context: "".into(),
            });
        }
        frames
    }

    /// 失敗を、渡せる形にする（object_memory_plan.md 4-2 の ⅱ）。箇所を持ち、名前が組み込みの例外なら、例外を組んで（`raise` なら送出の箇所の
    /// 位置のフィールドを書いて・`raise_site::build_raised_error`）箇所の枠をつなぐ。ほかは以前と同じ `"<型>: <文>"`。
    pub fn into_typed_error(&self) -> TypedAbiError {
        if self.n_sites == 0 {
            return TypedAbiError::Text(self.to_error_string());
        }
        let name = self.type_name().unwrap_or_default();
        let Some(exc) = crate::interpreter::raise_site::builtin_exception_value(&name, &self.message()) else {
            return TypedAbiError::Text(self.to_error_string());
        };
        let mut frames = self.site_frames();
        let raised = if self.raised != 0 {
            let first = frames.remove(0);
            let span = crate::token::Span { file: first.file.clone(), line: first.line, col: first.col };
            let mut r = crate::interpreter::raise_site::build_raised_error(exc, &span, &first.fn_name);
            r.frames.extend(frames);
            r
        } else {
            crate::interpreter::RaisedError { exception: exc, frames }
        };
        TypedAbiError::Raised(raised)
    }
}

/// 送出の箇所のファイル名の定数のポインタ → 表示名（`.arc` の `ar_src_names`・`llvm_codegen::src_names`・full_compile_plan.md 2-3）。
/// 引くのはエラーを組むときだけ。⚠ DLL を閉じても消さない: 別の DLL が同じ場所に読まれれば、その登録が置き換える。
static SITE_FILES: std::sync::RwLock<Option<std::collections::HashMap<usize, &'static str>>> = std::sync::RwLock::new(None);

/// 箇所のファイル名の定数 `ptr` を、表示名 `name` に結び付ける（`.arc` の DLL を開いたとき）。
pub(crate) fn register_site_file(ptr: usize, name: String) {
    // 毒された（ほかのスレッドが持ったまま panic した）ときも、中身は完成した登録だけなのでそのまま使ってよい
    let mut files = SITE_FILES.write().unwrap_or_else(|e| e.into_inner());
    // 名前は、枠が指すのでプロセスの終わりまで持つ（読み込んだモジュールごとに 1 つ）
    files.get_or_insert_with(Default::default).insert(ptr, Box::leak(name.into_boxed_str()));
}

/// 箇所のファイル名の定数 `ptr` の表示名。登録が無ければ（`ar_src_names` を出さない前の arrow の `.arc`）`None`。
fn site_file(ptr: *const u8) -> Option<&'static str> {
    let files = SITE_FILES.read().unwrap_or_else(|e| e.into_inner());
    files.as_ref()?.get(&(ptr as usize)).copied()
}

/// 箇所の定数 `site` の枠（文脈の行は送出の箇所と同じ `raise_site::site_texts`）。
fn site_frame(site: &ArRaiseSite) -> crate::interpreter::StackFrame {
    let text = |p: *const u8, n: i64| Some(read_slot_text(p, n.max(0) as u64)).filter(|t| !t.is_empty()).unwrap_or_else(|| "<compiled>".to_string());
    let file = site_file(site.file).map(str::to_string).unwrap_or_else(|| text(site.file, site.file_len));
    let fn_name = text(site.fn_name, site.fn_len);
    let span = crate::token::Span { file: file.as_str().into(), line: site.line as usize, col: site.col as usize };
    let context = crate::interpreter::raise_site::site_texts(&span).1;
    crate::interpreter::StackFrame { file: span.file, line: span.line, col: span.col, fn_name, context }
}

/// `ErrSlot` の文字列のスロット（null か長さ 0 なら空・UTF-8 でないバイトは置き換える）。
fn read_slot_text(p: *const u8, n: u64) -> String {
    if p.is_null() || n == 0 {
        return String::new();
    }
    // SAFETY: 書いた側（生成コード・中継）が `n` バイトの有効な領域を指す契約（`ErrSlot` の説明）
    let bytes = unsafe { std::slice::from_raw_parts(p, n as usize) };
    String::from_utf8_lossy(bytes).into_owned()
}

// ── BinOp codes (must mirror codegen.rs constants) ──────────────────────────

pub const OP_ADD: i32 = 0;
pub const OP_SUB: i32 = 1;
pub const OP_MUL: i32 = 2;
pub const OP_DIV: i32 = 3;
pub const OP_FLOOR_DIV: i32 = 4;
pub const OP_MOD: i32 = 5;
pub const OP_POW: i32 = 6;
pub const OP_EQ: i32 = 7;
pub const OP_NE: i32 = 8;
pub const OP_LT: i32 = 9;
pub const OP_LE: i32 = 10;
pub const OP_GT: i32 = 11;
pub const OP_GE: i32 = 12;
pub const OP_BIT_AND: i32 = 13;
pub const OP_BIT_OR: i32 = 14;
pub const OP_BIT_XOR: i32 = 15;
pub const OP_LSHIFT: i32 = 16;
pub const OP_RSHIFT: i32 = 17;
pub const OP_IN: i32 = 18;
pub const OP_NOTIN: i32 = 19;
/// `===`（同一性・`BinOp::RefEq`）。生成コードの `binop_code` と同じ番号（1-12）。
/// ⚠ 以前は読み取りに無く、コンパイル済みコードの `===` が必ず `NativeError: invalid binop code 20` になっていた。
pub const OP_REF_EQ: i32 = 20;

// ── UnaryOp codes ────────────────────────────────────────────────────────────

pub const UOP_NEG: i32 = 0;
pub const UOP_NOT: i32 = 1;
pub const UOP_BIT_NOT: i32 = 2;

// ── Integer handle cache ─────────────────────────────────────────────────────
//
// arena[0]                    = None placeholder  (TL_NONE=0 accessed directly)
// arena[1]                    = Bool(true)         (TL_TRUE=1 accessed directly)
// arena[2]                    = Bool(false)        (TL_FALSE=2 accessed directly)
// arena[3 + n]  (0 ≤ n < 256) = Int(n)            → handle (3 + n)
// INT_CACHE_BASE = 3 + 256 = 259 = the first dynamic slot.

const INT_CACHE_END: i64 = 256;
const INT_CACHE_BASE: usize = 3 + INT_CACHE_END as usize; // 259

#[inline(always)]
fn int_cache_handle(n: i64) -> i64 {
    3 + n
}

/// アリーナへ積まずに決まったハンドルで表す値（`None`・真偽値・小さい整数）のハンドル。ほかの値は `None`。
/// 値を積むところ（[`NativeCallState::push_value`]・[`push_handle`]・`ar_iter_begin` の並び）はこれ 1 つで決める。
#[inline(always)]
fn fixed_handle(v: &Value) -> Option<i64> {
    match v {
        Value::None => Some(TL_NONE),
        Value::Bool(true) => Some(TL_TRUE),
        Value::Bool(false) => Some(TL_FALSE),
        Value::Int(n) if *n >= 0 && *n < INT_CACHE_END => Some(int_cache_handle(*n)),
        _ => None,
    }
}

/// アリーナの新しいスロットへ `make` の値を書いて、その持ち手を返す（決まった持ち手の値かは見ない: リスト・文字列など、必ず積む値に使う）。
///
/// 先にスロットを取り、それから値を作って書く（speed_plan.md 2-31・2-33）。⚠ `Vec::push(v)` は、確保（伸長）が巻き戻すときに捨てられるよう
/// 値をスタックで組み立て、それを 16 バイトずつ写すので、書いた直後の値を待った（`s[2]` の自己時間の 3 割）。`make` の中の値
/// （レジスタにあるボックスのポインタなど）はスロットへ直接書かれる。
#[inline(always)]
fn push_with(arena: &mut Vec<Value>, make: impl FnOnce() -> Value) -> i64 {
    arena.reserve(1);
    let h = arena.len();
    arena.spare_capacity_mut()[0].write(make());
    // SAFETY: 直前に `h` 番目のスロットへ書いた
    unsafe { arena.set_len(h + 1) };
    h as i64
}

/// `v` のコピーをアリーナへ積む（決まった持ち手の値は積まない）。コピーは新しいスロットへ直接作る（[`push_with`]）。
/// 例: `push_clone(&mut st.arena, v)`。
#[inline]
fn push_clone(arena: &mut Vec<Value>, v: &Value) -> i64 {
    match fixed_handle(v) {
        Some(h) => h,
        None => push_with(arena, || v.clone()),
    }
}

// ── Consolidated thread-local state ─────────────────────────────────────────
//
// All previously separate thread_local! variables are combined here so that
// functions needing multiple TLS fields can open a single borrow instead of
// doing one TLS lookup per field.
//
// Borrow discipline: never hold a borrow on STATE across a call that might
// also borrow STATE.  The pattern used throughout this file is:
//   1. Extract needed values in one borrow — then release.
//   2. Call interpreter (which is not STATE-aware).
//   3. Store result in a new, non-overlapping borrow.

/// ネイティブコードの `for` の反復状態（`ar_iter_from` / `ar_iter_next`）。
pub(crate) enum NativeIter {
    /// 実体化した要素と次の位置（`list` / `tuple` / `str` / `dict` のキー / `fixed_list`）。要素は反復のためのコピーで、
    /// 取り出した要素（位置より前）は `None` に置き換わっている（`iter_next_impl` が複製せずに取り出す・7-15）。
    Items(Vec<Value>, usize),
    /// 入口で全部積んだ要素のハンドルの配列（`ar_iter_begin`・copy_alloc_speed_plan.md 7-20）。生成コードが並びのポインタから
    /// 反復ごとに読むので、`iter_next` では進めない（呼ばれたらエラー）。並びは捨てるまで書き換えない（ポインタが動かない）。
    /// Rust からは読まない（並びを生かしておくために持つだけ）。
    Run(#[allow(dead_code)] Vec<i64>),
    /// `for x in <list[クラス]>` の入口で取った要素のコピー（参照カウントを 1 つずつ足した `InstRef`・`iter_begin_pinned`
    /// `iter_begin_pinned`・object_memory_plan.md 3-1 の ⅱ の ⑤）。ループ変数に使うピン留めのスロットの位置は、表でこれより下にある
    /// `Pinned` の数（表は積み上げで、上から捨てる）。中身はブロックのポインタの
    /// 並び（`InstRef` は `repr(transparent)`）で、生成コードが反復ごとに読む。`Run` と同じく `iter_next` では進めず、捨てるまで
    /// 書き換えない（ポインタが動かない）。コピーが要素を生かすので、ピン留めのスロットの参照カウントを数えない値が要素を指してよい。
    Pinned(#[allow(dead_code)] crate::interpreter::value::ObjShare),
    /// `for x in <list[str]>` の入口で取った要素の文字列（参照カウントを 1 つずつ足した `SharedText`・`iter_begin_num` の種類
    /// [`ITER_KIND_STR`](crate::interpreter::value::ITER_KIND_STR)・object_memory_plan.md 3-21 の ⅳ）。`SharedText` はボックスのポインタだけ（`repr(C)`）なので、中身はボックスのポインタの配列で、
    /// 生成コードが反復ごとに読んでループ変数の借りた領域へ写す。`Run` と同じく `iter_next` では進めず、捨てるまで書き換えない。
    Texts(#[allow(dead_code)] Vec<crate::shared_text::SharedText>),
    /// `for x in <list[Any]>` の入口で取った要素のタグ付きの 16 バイト（参照を 1 つずつ足した値・`iter_begin_num` の種類
    /// [`ITER_KIND_TAGGED`](crate::interpreter::value::ITER_KIND_TAGGED)・object_memory_plan.md 3-27 の ⅳ）。生成コードが反復ごとに 16 バイトずつ読んで
    /// ループ変数の借りた領域へ写す。`Run` と同じく `iter_next` では進めず、捨てるまで書き換えない。
    Tagged(#[allow(dead_code)] crate::interpreter::value::TaggedRun),
    /// インタープリタの反復プロトコル: `make_for_iterator` が作ったジェネレータを `gen_next` で進める
    /// （VM の `GetIter` / `ForIter` と同じ。`set`・`bytes`・`enumerate` / `zip`・ジェネレータ・`__iter__` を持つ
    /// インスタンスなど・native_object_access_plan.md 1-3）。⚠ 以前はこれらが「not iterable in native context」だった。
    Gen(crate::interpreter::value::GenRef),
}

struct NativeCallState {
    /// Raw pointer to the currently executing Interpreter.
    interp_ptr: *mut Interpreter,
    /// Value arena (see handle encoding above) and the pinned loop-variable slots (`arena_store.rs`).
    arena: Arena,
    /// Iterator table. Iter handles are encoded as -(idx+2) so they are all ≤ -2.
    iter_table: Vec<NativeIter>,
    /// Nesting depth of native calls (0 = not inside any native call).
    call_depth: usize,
    /// Arena size saved at the outermost native call entry.
    arena_save: usize,
    /// Iter table size saved at the outermost native call entry.
    iter_save: usize,
    /// 入れ子のネイティブ呼び出し（コンパイル済みコード → コールバック → 利用者のコード → コンパイル済みの関数）に
    /// 入ったときのアリーナの長さ（いちばん内側が末尾）。抜けるときにそこまで巻き戻す（known_bugs.md #25）。
    /// ⚠ 以前は巻き戻すのがいちばん外の呼び出しだけで、入れ子の呼び出しが積んだ値（引数・結果のボックス・本体の値）は、
    ///   呼ぶ側の生成コードが巻き戻すまで残った。値を積まないと判定した関数の呼び出しは巻き戻さないので
    ///   （`pushing_fns`・9-2）、その中の `len(x)`（`__len__` がコンパイル済み）をループで呼ぶと回数だけ溜まった。
    nested_saves: Vec<usize>,
    /// Error set by a callback on failure; checked after each native call.
    error: ErrorSlot,
    /// Scratch C-string buffers produced by `ar_to_cstr`; cleared at outermost exit.
    cstr_bufs: Vec<Vec<u8>>,
    /// `ArPtrProtocol` arguments built by `ar_protocol_arg` (their element-type strings); cleared at outermost exit (4-4).
    protocol_args: Vec<(i64, crate::interpreter::PtrProtocolArg)>,
    /// Native method dispatch table: class_name → method_name → (fn_ptr, クラスを定義したモジュールの大域の番号)。
    /// 大域の番号は呼ぶ間だけ差し替える先（`NativeFnRef::globals` と同じ・1-7）。
    /// ⚠ 2 段にしてあるのは `&str` のまま引くため（10-1）。以前は `(String, String)` をキーにしていて、引くたびに
    ///   `String` を 2 個作っていた（生成のたびに・ネイティブのクラスでなくても・1 回 約 50〜100 ns）。
    /// ⚠ キーは**クラス**（型記述子のポインタ・`ClassPtr`・11-4・object_memory_plan.md 2-1）。以前は素のクラス名で、本体（や別のモジュール）の同じ名前のクラスの
    ///   生成・メソッド呼び出しでも、コンパイル済みのモジュールのメソッドが呼ばれていた（型はモジュールごとに別・10-8）。
    /// ⚠ 外側の表は FxHash（`ClassMap`・copy_alloc_speed_plan.md 7-10。インスタンスを作るたびに `__init__` を引く）。
    native_methods: crate::interpreter::ClassMap<crate::interpreter::NameMap<NativeMethod>>,
    /// 文字列のリテラルの表（11-2・D-12）: 呼び出し箇所のセルに入れた番号 − 1 → 1 度だけ作った文字列。VM の定数表と同じく、
    /// 評価のたびに作り直さず参照数の加算で使う。番号はプロセスで一意（`ar_make_str_ic`）、表はスレッドごと
    /// （`SharedText` はスレッドをまたげないので、非同期タスクのワーカーは自分の表に作る）。いちばん外の呼び出しを抜けても捨てない。
    str_consts: Vec<Option<Value>>,
    /// 生成コードの箇所ごとに覚えた enum のメンバー（`enum_member_ic`）と、覚えたインタープリタの番号（`Interpreter::uid`）。違う
    /// インタープリタから呼ばれたら捨てる（同じ DLL を 2 つのインタープリタが読み込むと、enum のクラスは別物）。
    enum_consts: Vec<Option<Value>>,
    enum_consts_uid: u64,
    /// 文字列の連結（`str_concat`）の、数の文字列の領域（使い回す・speed_plan.md 2-2）。数ごとに「長さの 1 バイト ＋ 文字列（ASCII）」。
    /// ⚠ つなぐ文字列そのものは置かない（2-32）。以前は全部をここに並べてから値へ写し、64 KiB を超えると領域を捨てて
    ///   いたので、長い文字列への `s += "x"` が毎回領域を伸ばし直した（10 万文字で 1 回 15 µs・VM の 17 倍）。
    number_scratch: Vec<u8>,
    /// 次の `ar_construct_ic` / `ar_call_method_ic` の引数のうち、「作りたての値を積んだばかりのスロット」のフラグ
    /// （bit i+1 = 引数 i・`ar_set_fresh` が入れ、次の呼び出しが入口で必ず読んで 0 に戻す・copy_alloc_speed_plan.md 2-4）。
    fresh_mask: std::cell::Cell<u32>,
}

impl NativeCallState {
    /// Clone a value out of the arena by handle.
    #[inline]
    fn clone_value(&self, h: i64) -> Value {
        match h {
            TL_NONE => Value::None,
            TL_TRUE => Value::Bool(true),
            TL_FALSE => Value::Bool(false),
            n if n >= 3 => self.arena.get(n as usize).cloned().unwrap_or(Value::None),
            _ => Value::None,
        }
    }

    /// Push a value into the arena and return its handle.
    /// Small integers (0..256), booleans and None return cached handles without arena push.
    #[inline]
    fn push_value(&mut self, v: Value) -> i64 {
        if let Some(h) = fixed_handle(&v) {
            return h;
        }
        let h = self.arena.len() as i64;
        self.arena.push(v);
        h
    }

}

thread_local! {
    /// [`STATE`] のポインタ（copy_alloc_speed_plan.md 7-6）。初期化を遅らせない const の TLS なので、取り出しは TLS のポインタの
    /// 読み出しだけで済む（`STATE` は初めての参照で作るので、参照のたびに「作ったか」を調べ、解放の登録を確かめる）。
    /// 空なら [`with_state`] が `STATE` を引いて埋める。`STATE` が解放されるとき（スレッドの終わり）は
    /// `NativeCallState::drop` が空に戻す。
    static STATE_PTR: std::cell::Cell<*const RefCell<NativeCallState>> = const { std::cell::Cell::new(std::ptr::null()) };
}

/// スレッドの状態（[`STATE`]）を借りる入口（7-6。ほかは [`with_state_once`] だけ）。`STATE.with(..)` と同じ意味で、取り出しが安い。
/// ⚠ 以前はコールバックのたびに `STATE.with` を通っていた。試作の A/B でコンパイル済みの k1 1.12x・フィールドの読み書きの
///   単価 1.18〜1.27x（借用と本体は変えていない＝取り出しの固定費だけの差）。
#[inline(always)]
fn with_state<R>(f: impl FnOnce(&RefCell<NativeCallState>) -> R) -> R {
    let p = STATE_PTR.with(|c| c.get());
    if !p.is_null() {
        // SAFETY: `STATE` はスレッドが終わるまで動かない。消えるときは `Drop` がポインタを空にする
        return f(unsafe { &*p });
    }
    STATE.with(|s| {
        STATE_PTR.with(|c| c.set(s as *const _));
        f(s)
    })
}

/// [`with_state`] と同じ意味で、`f` を呼ぶのが 1 か所だけの形。`f`（コールバックの本体）がインライン化されやすい。
///
/// [`with_state`] は `f` を高速パスと低速パスの 2 か所で呼ぶので、`f` がインライン化されるかはコンパイラの判断になる。
/// `callbacks.rs` を分けたとき `callbacks/blocks.rs` の本体が外れて k1 が 1.12 倍・k2 が 1.08 倍遅くなったので、
/// `blocks.rs` と `construct.rs` はこちらを使う。
/// ⚠ **全部をこちらにしない**。数値のフィールドの書き込み（`assign_number_ic_hit`）は、こちらにすると 26 → 35 ns に
///   遅くなった（実測）。使う所を変えるときは k1〜k6 と、`speed_modes.ps1 -Micro` のフィールドの書き込みの単価の両方を測る。
#[inline(always)]
fn with_state_once<R>(f: impl FnOnce(&RefCell<NativeCallState>) -> R) -> R {
    let mut p = STATE_PTR.with(|c| c.get());
    if p.is_null() {
        p = init_state_ptr();
    }
    // SAFETY: [`with_state`] と同じ
    f(unsafe { &*p })
}

/// [`with_state_once`] がスレッドで初めて通るとき（と `STATE` が消えた後）の経路: `STATE` を作り、そのポインタを覚える。
#[cold]
#[inline(never)]
fn init_state_ptr() -> *const RefCell<NativeCallState> {
    STATE.with(|s| {
        STATE_PTR.with(|c| c.set(s as *const _));
        s as *const _
    })
}

/// [`STATE_PTR`] を空に戻す（解放された `STATE` を指したままにしない）。`STATE` のほかに `NativeCallState` は作らない。
impl Drop for NativeCallState {
    fn drop(&mut self) {
        let _ = STATE_PTR.try_with(|c| c.set(std::ptr::null()));
    }
}

/// コールバックが積んだエラー（と送出した例外）。`flag` は積まれている間 1 で、`try` を持つコンパイル済みの関数がポインタから直接読む
/// （speed_plan.md 2-23。今読むのは実行時の側だけ・object_memory_plan.md 4-3 の ⅰ）ので、書き換えは `set` / `set_builtin` と `take` だけにする。
#[derive(Default)]
struct ErrorSlot {
    flag: std::sync::atomic::AtomicU32,
    pending: Option<PendingError>,
    /// エラースタックの枠（object_memory_plan.md D-7・4-2 の ⅰ）: 例外が生成コードのフレームを伝わる途中で、各フレームが足した位置
    /// （`push_frame`・[`RaisedError::frames`](crate::interpreter::RaisedError) と同じ順で、0 がいちばん内側）。
    /// 取り出すとき（[`Self::take`]）に例外の枠の後ろへつなぐ。積み直す（`put`）と空にする（前のエラーの枠を残さない）。
    /// ⚠ 以前は生成コードのフレームが位置を残さず、トレースバックに送出の箇所と VM のフレームしか出なかった（open_bugs.md #10）。
    frames: Vec<crate::interpreter::StackFrame>,
}

/// 積まれたエラーの中身（object_memory_plan.md D-20・3-20 の ⅰ）。
///
/// - `Text`: インタープリターの経路が作った `"<型>: <文>"` の文字列（`raise <値>` の伝播のフラグも）
/// - `Builtin`: 実行時の経路（ゼロ除算・int の溢れ・typed 変種のエラー）が積んだ組み込みの例外: 例外のクラスの型記述子のポインタと文面。
///   文字列にするのはインタープリターへ渡すとき（[`take_error`]）だけ
/// - `Raised`: 生成コードの `raise <値>`（`raise_value`・3-20 の ⅱ）が積んだ、送出した値と位置。インタープリターの例外
///   （`RaisedError`・位置のフィールド・前後の行・関数の名前）にするのは渡すとき（[`take_error`] が `vm_raise` を呼ぶ）。
///   インスタンスでない値（CPython の例外）の `raise` だけが積む（インスタンスは `Thrown`）
/// - `Thrown`: 生成コードの `raise <値>`（`raise_at`・3-20 の ⅷ）が、送出した場で組み終えた例外（位置のフィールドを
///   書き、送出の箇所の枠を持つ・`raise_site::build_raised_error`）。渡すときは `current_exception` に置くだけ
///
/// ⚠ 以前は全部 `"ZeroDivisionError: .."` の文字列で、実行時の経路も積むたびに文字列をつないでいた。インタープリターなしで動く
///   実行時（D-18）は例外を型記述子のポインタで表す（D-20）。
/// ⚠ 以前の `raise <値>` は、送出する場で `vm_raise` を呼んでインタープリターの `current_exception` に置き、スロットにはフラグの文字列
///   （`RAISE_SENTINEL`）だけを積んでいた（送出するたびにインタープリターに頼っていた）。
enum PendingError {
    Text(String),
    Builtin { class: crate::interpreter::ClassPtr, text: std::borrow::Cow<'static, str> },
    Raised { value: Value, span: crate::token::Span },
    Thrown(Box<crate::interpreter::RaisedError>),
}

impl PendingError {
    /// インタープリターへ渡す文字列（`Builtin` の形は以前の文字列と同じ）。`Raised` は `interp` の `vm_raise` で例外にし、
    /// フラグの文字列（`RAISE_SENTINEL`）を返す（以前に送出する場で呼んでいたのと同じ）。
    /// ⚠ 呼ぶときにスレッドの状態を借りていないこと（`vm_raise` は例外のオブジェクトのフィールドに書く）。
    fn into_text(self, interp: *mut Interpreter) -> String {
        match self {
            PendingError::Text(s) => s,
            PendingError::Builtin { class, text } => format!("{}: {text}", class.desc().name()),
            PendingError::Raised { .. } if interp.is_null() => "NativeError: interpreter not set for raise".to_string(),
            // SAFETY: 呼び出しの間の `interp_ptr`（ほかのコールバックと同じ）。状態は借りていない（関数の説明）
            PendingError::Raised { value, span } => unsafe { &mut *interp }.vm_raise(value, &span),
            PendingError::Thrown(_) if interp.is_null() => "NativeError: interpreter not set for raise".to_string(),
            // SAFETY: 上と同じ
            PendingError::Thrown(raised) => unsafe { &mut *interp }.vm_raise_built(*raised),
        }
    }
}

impl PendingError {
    /// [`Self::into_text`] に、生成コードのフレームが足した枠 `frames`（[`ErrorSlot::frames`]）をつなぐもの（object_memory_plan.md 4-2 の ⅰ）。
    /// 枠が無ければ `into_text` と同じ。あれば、例外（`Thrown` は組んだ例外・`Raised` と `raise` の伝播は `vm_raise` が置いた
    /// `current_exception`・文字列と組み込みの例外は `make_internal_raised_error` で作った例外）の枠の後ろへつなぎ、`RAISE_SENTINEL` を返す。
    /// 例外にできない文字列（`NativeError: ..` など）は枠を捨てて文字列のまま（以前と同じ）。
    /// `RAISE_SENTINEL` を返すときは、インタープリターに「呼んだ側の枠がまだ無い」と知らせる（`Interpreter::native_frame_due`・VM の
    /// フレームが抜けるときに失敗した文の枠を足す）。
    fn into_text_with_frames(self, interp: *mut Interpreter, frames: Vec<crate::interpreter::StackFrame>) -> String {
        use crate::interpreter::RAISE_SENTINEL;
        if interp.is_null() {
            return self.into_text(interp);
        }
        // SAFETY: 呼び出しの間の `interp_ptr`（ほかのコールバックと同じ）。状態は借りていない（`into_text` の説明）
        let it = unsafe { &mut *interp };
        let text = match self {
            PendingError::Thrown(mut raised) => {
                raised.frames.extend(frames);
                it.vm_raise_built(*raised)
            }
            PendingError::Text(s) if s != RAISE_SENTINEL && !frames.is_empty() => match it.make_internal_raised_error(&s) {
                Some(mut raised) => {
                    raised.frames.extend(frames); // Python が投げた例外は Python の中の枠を持っている
                    it.vm_raise_built(raised)
                }
                None => s,
            },
            e @ PendingError::Builtin { .. } if !frames.is_empty() => {
                let s = e.into_text(interp);
                match it.make_internal_raised_error(&s) {
                    Some(mut raised) => {
                        raised.frames.extend(frames);
                        it.vm_raise_built(raised)
                    }
                    None => s,
                }
            }
            e => {
                let s = e.into_text(interp);
                if s == RAISE_SENTINEL {
                    if let Some(r) = it.current_exception.as_mut() {
                        r.frames.extend(frames);
                    }
                }
                s
            }
        };
        if text == RAISE_SENTINEL {
            it.native_frame_due = true;
        }
        text
    }
}

impl ErrorSlot {
    fn set(&mut self, e: String) {
        self.put(PendingError::Text(e));
    }

    /// 組み込みの例外のクラス `class`（[`crate::interpreter::ClassPtr::builtin`]）と文面を積む（上書きする・先に積まれたエラーを
    /// 残すのは呼ぶ側）。
    fn set_builtin(&mut self, class: crate::interpreter::ClassPtr, text: std::borrow::Cow<'static, str>) {
        self.put(PendingError::Builtin { class, text });
    }

    /// 生成コードの `raise <値>` の値と位置を積む（上書きする・先に積まれたエラーを残すのは呼ぶ側）。
    fn set_raised(&mut self, value: Value, span: crate::token::Span) {
        self.put(PendingError::Raised { value, span });
    }

    /// 生成コードの `raise <値>` が組み終えた例外を積む（上書きする・先に積まれたエラーを残すのは呼ぶ側）。
    fn set_thrown(&mut self, raised: crate::interpreter::RaisedError) {
        self.put(PendingError::Thrown(Box::new(raised)));
    }

    fn put(&mut self, e: PendingError) {
        self.pending = Some(e);
        self.frames.clear();
        self.flag.store(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// 積まれたものと、伝わる途中で足した枠（[`Self::frames`]）を取り出す（文字列にするのは呼ぶ側・[`PendingError::into_text`]）。
    fn take(&mut self) -> Option<(PendingError, Vec<crate::interpreter::StackFrame>)> {
        let e = self.pending.take()?;
        self.flag.store(0, std::sync::atomic::Ordering::Relaxed);
        Some((e, std::mem::take(&mut self.frames)))
    }

    fn is_some(&self) -> bool {
        self.pending.is_some()
    }

    fn is_none(&self) -> bool {
        self.pending.is_none()
    }

    /// 積まれた組み込みの例外のクラス（`Builtin` の形のときだけ・単体テストが積み方を確かめる）。
    #[cfg(test)]
    fn builtin_class(&self) -> Option<crate::interpreter::ClassPtr> {
        match &self.pending {
            Some(PendingError::Builtin { class, .. }) => Some(*class),
            _ => None,
        }
    }
}

/// 組み込みの例外 `name` と文面 `text` を積む（先に積まれたエラーがあれば何もしない・`set_argument_error` と同じ）。
/// `name` は組み込みの例外の名前（`type_check::names::BUILTIN_EXCEPTIONS`）であること。
pub(crate) fn set_builtin_error(name: &str, text: std::borrow::Cow<'static, str>) {
    let class = crate::interpreter::ClassPtr::builtin(name);
    with_state(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_none() {
            st.error.set_builtin(class, text);
        }
    });
}

/// 生成コードの `raise <値>`（`raise_value`）: 値 `value` と位置を積む（先に積まれたエラーがあれば何もしない・値は捨てる）。
/// インタープリターに頼らない（例外にするのは渡すとき・3-20 の ⅱ）。
pub(crate) fn set_raised_error(value: Value, span: crate::token::Span) {
    with_state(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_none() {
            st.error.set_raised(value, span);
        }
    });
}

/// 生成コードの `raise <値>`: 送出した場で組み終えた例外 `raised` を積む（先に積まれたエラーがあれば何もしない・
/// 例外は捨てる）。インタープリターに頼らない（3-20 の ⅷ）。
pub(crate) fn set_thrown_error(raised: crate::interpreter::RaisedError) {
    with_state(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_none() {
            st.error.set_thrown(raised);
        }
    });
}

/// 積まれたエラーのエラースタックへ枠 `frame` を足す（`push_frame`・object_memory_plan.md 4-2 の ⅰ）。何も積まれていなければ捨てる。
pub(crate) fn push_error_frame(frame: crate::interpreter::StackFrame) {
    with_state(|s| {
        let mut st = s.borrow_mut();
        if st.error.is_some() {
            st.error.frames.push(frame);
        }
    });
}

/// 非同期タスクの本体が、送出（`raise`）でない組み込みの例外で終わったとき、本体の枠を捨てる（full_compile_plan.md 5-7）。
/// VM のタスクは、本体の文で起きたこの形のエラーを文面だけで `error_list` に入れる（呼んだ関数の中で起きたものは枠を持つ）。
pub(crate) fn drop_task_frame() {
    with_state(|s| {
        let mut st = s.borrow_mut();
        let plain = matches!(st.error.pending, Some(PendingError::Text(_) | PendingError::Builtin { .. }));
        if plain && st.error.frames.len() == 1 {
            st.error.frames.clear();
        }
    });
}

/// 生成コードの `except` の入口（object_memory_plan.md 3-20 の ⅸ）: 積まれたエラーが、インタープリターを引かずに例外に
/// できる形なら取り出して例外にする。送出した場で組み終えた例外（`Thrown`・値がインスタンスのとき）はそのまま、組み込みの例外の
/// 型記述子と文面（`Builtin`）は `raise_site::builtin_exception_value` でオブジェクトを作る。ほかの形（インタープリターの経路の文字列・`raise` した
/// CPython の例外）と、作れなかった組み込みの例外は積んだまま `None`（生成コードは `catch_exception` へ回る）。
pub(crate) fn take_runtime_catchable() -> Option<crate::interpreter::RaisedError> {
    let pending = with_state(|s| {
        let mut st = s.borrow_mut();
        let runtime_form = match &st.error.pending {
            Some(PendingError::Thrown(r)) => matches!(r.exception, Value::Instance(_)),
            Some(PendingError::Builtin { .. }) => true,
            _ => false,
        };
        if runtime_form { st.error.take() } else { None }
    })?;
    let (pending, frames) = pending;
    match pending {
        PendingError::Thrown(mut raised) => {
            raised.frames.extend(frames);
            Some(*raised)
        }
        PendingError::Builtin { class, text } => match crate::interpreter::raise_site::builtin_exception_value(class.name(), text.trim()) {
            Some(exception) => Some(crate::interpreter::RaisedError { exception, frames }),
            None => {
                with_state(|s| {
                    let mut st = s.borrow_mut();
                    st.error.put(PendingError::Builtin { class, text });
                    st.error.frames = frames;
                });
                None
            }
        },
        // 上で `Thrown` と `Builtin` だけを取り出した
        PendingError::Text(_) | PendingError::Raised { .. } => unreachable!("only the runtime forms are taken"),
    }
}

/// 積まれたエラーが組み込みの例外の型記述子の形なら、そのクラス（単体テスト用）。
#[cfg(test)]
pub(crate) fn pending_builtin_class() -> Option<crate::interpreter::ClassPtr> {
    with_state(|s| s.borrow().error.builtin_class())
}

thread_local! {
    static STATE: RefCell<NativeCallState> = RefCell::new({
        NativeCallState {
            interp_ptr: std::ptr::null_mut(),
            arena: Arena::with_fixed_values(64),
            iter_table: Vec::new(),
            call_depth: 0,
            arena_save: INT_CACHE_BASE,
            iter_save: 0,
            nested_saves: Vec::new(),
            error: ErrorSlot::default(),
            cstr_bufs: Vec::new(),
            protocol_args: Vec::new(),
            native_methods: crate::interpreter::ClassMap::default(),
            str_consts: Vec::new(),
            enum_consts: Vec::new(),
            enum_consts_uid: 0,
            number_scratch: Vec::new(),
            fresh_mask: std::cell::Cell::new(0),
        }
    });
}

// ── Public API for the interpreter ──────────────────────────────────────────

/// ネイティブ関数呼び出しを開始する。最外呼び出し（深さ0）のとき `true` を返す。
/// 最外レベルではアリーナとイテレータテーブルの保存点を記録し `interp_ptr` をセットする。
/// 入れ子の呼び出しは、入ったときのアリーナの長さを `nested_saves` に積む（抜けるときにそこまで巻き戻す・#25）。
/// ⚠ 呼んだら必ず [`exit_native_call`] か [`abort_native_call`] を同じ `is_outermost` で 1 回呼ぶこと（積んだ長さが残る）。
pub fn enter_native_call(interp: *mut Interpreter) -> bool {
    with_state(|s| {
        let mut st = s.borrow_mut();
        let prev = st.call_depth;
        st.call_depth = prev + 1;
        if prev == 0 {
            st.interp_ptr = interp;
            st.arena_save = st.arena.len();
            st.iter_save = st.iter_table.len();
            true
        } else {
            let len = st.arena.len();
            st.nested_saves.push(len);
            false
        }
    })
}

/// 呼び出しを抜けるときの片づけ（[`exit_native_call`] / [`abort_native_call`] の共通部分）。
/// いちばん外ならアリーナ・イテレータの表などを入ったときまで戻す。入れ子ならアリーナだけを入ったときの長さまで
/// 巻き戻す（#25）。呼ぶ側の生成コードが持つハンドルは入る前に積んだもの（その長さより下）なので消えない。
/// ⚠ イテレータの表は入れ子では戻さない（以前と同じ。イテレータは呼ぶ側の生成コードの `for` が片づける）。
fn leave_native_call(st: &mut NativeCallState, is_outermost: bool) {
    if st.call_depth > 0 {
        st.call_depth -= 1;
    }
    if is_outermost {
        st.interp_ptr = std::ptr::null_mut();
        let arena_save = st.arena_save;
        let iter_save = st.iter_save;
        st.arena.truncate(arena_save);
        st.iter_table.truncate(iter_save);
        st.cstr_bufs.clear();
        st.protocol_args.clear();
        // いちばん外を抜けたら入れ子の長さは残らない（対になっていれば空。念のため捨てる）
        st.nested_saves.clear();
    } else if let Some(len) = st.nested_saves.pop() {
        st.arena.truncate(len);
    }
}

/// ネイティブ関数呼び出しを正常終了する。
/// `result_h` から結果値をクローンし（巻き戻す前）、アリーナを入ったときまで巻き戻す（[`leave_native_call`]）。
pub fn exit_native_call(result_h: i64, is_outermost: bool) -> Value {
    with_state(|s| {
        let mut st = s.borrow_mut();
        let result = st.clone_value(result_h);
        leave_native_call(&mut st, is_outermost);
        result
    })
}

/// 入口（[`call_tl_entry`]）の結果 `result_h` を値かエラーにして、呼び出しを抜ける（[`exit_native_call`] / [`abort_native_call`]）。
pub(crate) fn take_tl_result(result_h: i64, is_outermost: bool) -> Result<Value, String> {
    let error = take_error().or_else(|| {
        // 状態が例外なのにエラーが積まれていない（生成コードの誤り）。フラグの値を値として返さない
        (result_h == TL_EXCEPTION).then(|| "NativeError: CB_RAISE called but no pending raise".to_string())
    });
    match error {
        Some(e) => {
            abort_native_call(is_outermost);
            Err(e)
        }
        None => Ok(exit_native_call(result_h, is_outermost)),
    }
}

/// ネイティブ関数呼び出しをエラー終了する（値を返さずクリーンアップのみ）。
pub fn abort_native_call(is_outermost: bool) {
    with_state(|s| leave_native_call(&mut s.borrow_mut(), is_outermost))
}

/// 値をアリーナにプッシュしてハンドルを返す（小整数・真偽値はキャッシュ済みハンドルを返す）。
pub fn push_handle(v: Value) -> i64 {
    if let Some(h) = fixed_handle(&v) {
        return h;
    }
    with_state(|s| {
        let mut st = s.borrow_mut();
        let h = st.arena.len() as i64;
        st.arena.push(v);
        h
    })
}

/// `make` が作る値（決まった持ち手の値ではない）を、状態を借りてアリーナの新しいスロットへ直接書き、その持ち手を返す（[`push_with`]）。
/// ⚠ `make` は状態を借りたまま呼ぶので、状態を使ってはいけない。例: `push_built(|| Value::Float(f))`。
#[inline(always)]
fn push_built(make: impl FnOnce() -> Value) -> i64 {
    with_state_once(|s| push_with(&mut s.borrow_mut().arena, make))
}

/// 値をアリーナに**常に新規スロット**としてプッシュしてハンドルを返す（cpp-bridge write-back 用）。
pub fn push_handle_writeback(v: Value) -> i64 {
    with_state(|s| {
        let mut st = s.borrow_mut();
        let h = st.arena.len() as i64;
        st.arena.push(v);
        h
    })
}

/// アリーナのハンドル `h` が指す値をクローンして返す。
pub fn clone_value_at(h: i64) -> Value {
    match h {
        TL_NONE => Value::None,
        TL_TRUE => Value::Bool(true),
        TL_FALSE => Value::Bool(false),
        n if n >= 3 => {
            with_state(|s| s.borrow().arena.get(n as usize).cloned().unwrap_or(Value::None))
        }
        _ => Value::None,
    }
}

/// 呼び出しの後に積まれたもの（エラーか、`raise` した例外）を取り出し、インタープリターへ渡す文字列にする（known_bugs.md #28）。
/// 生成コードの `raise <値>` は、ここでスレッドの `interp_ptr` の `vm_raise` が例外にする（`current_exception` に置き、
/// `RAISE_SENTINEL` を返す・3-20 の ⅱ）。⇒ 呼び出しの入口は、呼び出しを抜ける（`abort_native_call`）前に呼ぶこと。
/// ⚠ 呼び出しのたびに通る経路なので、何も積まれていない経路（ほとんどの呼び出し）は見るだけにし、取り出しは [`take_error_slow`] に分ける
///   （分けずに取り出すと `scripts/speed_modes.ps1` の k6_boundary が 3〜6% 遅くなった・2026-11-24）。
#[inline]
pub fn take_error() -> Option<String> {
    if with_state(|s| s.borrow().error.is_none()) {
        return None;
    }
    take_error_slow()
}

/// [`take_error`] の、何かが積まれていたときの経路。取り出してから状態の借用を外し、文字列にする（`raise <値>` の `vm_raise` は
/// 例外のオブジェクトに書く）。
#[cold]
#[inline(never)]
fn take_error_slow() -> Option<String> {
    let (e, interp) = with_state(|s| {
        let mut st = s.borrow_mut();
        let interp = st.interp_ptr;
        st.error.take().map(|e| (e, interp))
    })?;
    let (e, frames) = e;
    Some(e.into_text_with_frames(interp, frames))
}


/// コンパイル済みのメソッドの入口（[`register_native_method`] が覚え、[`lookup_native_method`] が返す）。
///
/// - `fn_ptr`: `@X_tl(ptr 引数のハンドル, i32 個数, ptr 値の出力) -> i32 状態`（[`TlEntry`]）
/// - `globals`: クラスを定義したモジュールの大域の番号（呼ぶ間だけそこへ差し替える・1-7）
/// - `tlb`: `@X_tlb(ptr 引数のハンドル, i32 個数, ptr レシーバのブロック, ptr 値の出力) -> i32 状態` か 0（レシーバのブロックを受け取るメソッドだけが持つ・
///   object_memory_plan.md 3-24 の ⅰ）。[`call_native_entry`] が選ぶ
/// - `tlv`: `@X_tlv(ptr 引数, i32 個数, ptr レシーバのブロック, ptr 値の出力) -> i32 状態` か 0。数の仮引数を数のまま受け取る（`tlk` の 2 bit が
///   `RAW_ARG_INT` / `RAW_ARG_FLOAT` の位置・ほかはハンドル）。数の仮引数を持つメソッドだけが持ち、VM から呼ぶ
///   [`call_native_method_at`] が使う（3-24 の ⅳ）
#[derive(Clone, Copy)]
pub(crate) struct NativeMethod {
    pub fn_ptr: usize,
    pub globals: u32,
    pub tlb: usize,
    pub tlv: usize,
    pub tlk: u64,
}

/// Register a natively compiled class method so `call_method_common` can dispatch to it.
/// `class` はモジュールが定義したクラスの型記述子（同じ名前の別のクラスと混ざらない・11-4）。
/// `globals` はクラスを定義したモジュールの大域の番号（呼ぶ間だけそこへ差し替える・1-7）。`tlb` はレシーバのブロックも受け取る入口か 0
/// （[`NativeMethod::tlb`]）。`raw` は数を数のまま受け取る入口とそのフラグ（[`NativeMethod::tlv`]・無ければ `(0, 0)`）。
pub fn register_native_method(
    class: crate::interpreter::ClassPtr,
    method_name: &str,
    fn_ptr: usize,
    globals: u32,
    tlb: usize,
    raw: (usize, u64),
) {
    let (tlv, tlk) = raw;
    with_state(|s| {
        s.borrow_mut()
            .native_methods
            .entry(class)
            .or_default()
            .insert(method_name.to_string(), NativeMethod { fn_ptr, globals, tlb, tlv, tlk });
    });
}

/// [`call_native_entry`] へ渡すレシーバのブロックのポインタ: レシーバ `v` がインスタンスで、書くために借りている者がいなければそのブロック、ほかは `None`
/// （借りている者がいれば空のポインタを渡し、生成コードが `CB_INST_BLOCK` で確かめ直す）。参照カウントは変えない（3-24 の ⅰ）。
pub(crate) fn recv_block(v: &Value) -> Option<*mut u64> {
    match v {
        // SAFETY: フラグを読むだけ
        Value::Instance(rc) => Some(match unsafe { rc.try_borrow_unguarded() } {
            Ok(_) => rc.block_ptr(),
            Err(_) => std::ptr::null_mut(),
        }),
        _ => None,
    }
}

/// コンパイル済みのメソッド `m` を、レシーバと宣言の順の引数のハンドル `args`（先頭がレシーバ）で呼ぶ。`m` がレシーバのブロックを受け取る入口
/// （`tlb`）を持ち、レシーバのブロックのポインタ `blk`（[`recv_block`]）があれば、それも渡す（生成コードがレシーバのハンドルからアリーナを引いて
/// ブロックを取り直さない・`CB_INST_BLOCK`・object_memory_plan.md 3-24 の ⅰ）。
///
/// # Safety
/// `args[0]` は `blk` のレシーバのハンドルで、呼び出しの間アリーナのスロットがレシーバを生かしていること。`m` は `.arc` が出した入口。
pub(crate) unsafe fn call_native_entry(m: NativeMethod, args: &[i64], blk: Option<*mut u64>) -> i64 {
    match (m.tlb, blk) {
        // SAFETY: `fn_ptr` は `.arc`（か `import[rs]` の中継）の `_tl`
        (0, _) | (_, None) => unsafe { call_tl_entry(m.fn_ptr, args.as_ptr(), args.len() as i32, None) },
        // SAFETY: `tlb` は `.arc` の `_tlb`
        (tlb, Some(blk)) => unsafe { call_tl_entry(tlb, args.as_ptr(), args.len() as i32, Some(blk)) },
    }
}

/// 公開の入口 `_tl`: (引数のハンドルの配列, 個数, 値の出力) → 状態（0 = 成功・[`call_tl_entry`]）。
pub(crate) type TlEntry = unsafe extern "C-unwind" fn(*const i64, i32, *mut i64) -> i32;
/// レシーバのブロックのポインタも受け取る公開の入口 `_tlb` / `_tlv`: (引数の配列, 個数, ブロック, 値の出力) → 状態。
pub(crate) type TlBlockEntry = unsafe extern "C-unwind" fn(*const i64, i32, *mut u64, *mut i64) -> i32;

/// コンパイル済みモジュールと、C / C++ / Rust のライブラリの中継 DLL の公開の入口（`_tl` / `_tlb` / `_tlv`）を呼ぶ（object_memory_plan.md D-7・4-1 の ⅱ・
/// 4-3 の ⅱ）: 入口は状態を戻り値（0 = 成功）、値（ハンドル）を出力の引数で返す。状態が 0 でなければ [`TL_EXCEPTION`] を返す（例外はスレッドの
/// 状態に積まれている。呼ぶ側は先にそれを見る）。`bps` は `_tlb` / `_tlv` のレシーバのブロックのポインタ（空でもよい）。`_tl` は `None`。
/// ⚠ 値だけを返していた入口は無い: 4-1 の ⅱ より前の `.arc` は版で断り、中継 DLL は今の exe が書いたソースから作る。
///
/// # Safety
/// `fp` は上の入口で、`bps` の有無が入口の種類と合うこと。`args` は `n` 個の引数（数を数のまま受け取る入口ではフラグのとおり）。
pub(crate) unsafe fn call_tl_entry(fp: usize, args: *const i64, n: i32, bps: Option<*mut u64>) -> i64 {
    let mut out: i64 = TL_NONE;
    let status = match bps {
        None => {
            let f: TlEntry = unsafe { std::mem::transmute(fp) };
            unsafe { f(args, n, &mut out) }
        }
        Some(b) => {
            let f: TlBlockEntry = unsafe { std::mem::transmute(fp) };
            unsafe { f(args, n, b, &mut out) }
        }
    };
    if status != 0 { TL_EXCEPTION } else { out }
}

/// フラグ `tlk`（[`NativeMethod::tlk`]）の仮引数 `i`（0 がレシーバ）の種類: 0 はハンドル、`RAW_ARG_INT` / `RAW_ARG_FLOAT` は数（3-24 の ⅳ）、
/// `RAW_ARG_STR` は `str` のボックスのポインタ（3-24 の ⅸ）。
fn raw_arg_kind(tlk: u64, i: usize) -> u64 {
    if i < crate::partial_compiler::llvm_codegen::RAW_ARG_MAX { (tlk >> (2 * i)) & 3 } else { 0 }
}

/// 数を数のまま受け取る入口（[`NativeMethod::tlv`]）で呼べるか: フラグ `tlk` が数とする位置の引数（宣言の順の `vals`）が全部数か
/// （規則は `CB_TO_INT` / `CB_TO_FLOAT` と同じ `native_int_of` / `native_float_of`・3-24 の ⅳ）、`str` とする位置が全部文字列か
/// （`CB_STR_BORROW` と同じ・3-24 の ⅸ）。違えば偽（呼ぶ側は今までの入口で呼び、生成コードが今までどおりエラーを積む）。レシーバは数でないこと。
fn raw_entry_ok(tlk: u64, vals: &[Value]) -> bool {
    use crate::partial_compiler::llvm_codegen::{RAW_ARG_FLOAT, RAW_ARG_INT, RAW_ARG_STR};
    raw_arg_kind(tlk, 0) == 0
        && vals.iter().enumerate().all(|(i, v)| match raw_arg_kind(tlk, i + 1) {
            RAW_ARG_INT => callbacks::native_int_of(v).is_some(),
            RAW_ARG_FLOAT => callbacks::native_float_of(v).is_some(),
            RAW_ARG_STR => matches!(v, Value::Str(_)),
            _ => true,
        })
}

/// 入口へ渡す引数の配列: レシーバ `obj` のハンドルと、宣言の順の引数 `vals`。`raw_tlk` が `Some(フラグ)` ならフラグが数とする位置は数（`int` は
/// `i64`・`float` は `f64` の bit・[`raw_entry_ok`] で確かめた後）、`str` とする位置はボックスのポインタ（参照カウントは足さない・`vals` が呼び出しの間
/// 生かす・生成コードは借りた値として領域に写す・3-24 の ⅸ）、ほかはハンドル（3-24 の ⅳ）。
fn entry_args(obj: Value, vals: &[Value], raw_tlk: Option<u64>) -> Vec<i64> {
    use crate::partial_compiler::llvm_codegen::{RAW_ARG_FLOAT, RAW_ARG_INT, RAW_ARG_STR};
    let mut out = Vec::with_capacity(1 + vals.len());
    out.push(push_handle(obj));
    for (i, v) in vals.iter().enumerate() {
        // 数の位置は `raw_entry_ok` が数だと確かめた後なので `unwrap_or` の値には来ない
        out.push(match raw_tlk.map(|k| raw_arg_kind(k, i + 1)) {
            Some(RAW_ARG_INT) => callbacks::native_int_of(v).unwrap_or(0),
            Some(RAW_ARG_FLOAT) => callbacks::native_float_of(v).unwrap_or(0.0).to_bits() as i64,
            Some(RAW_ARG_STR) => match v {
                Value::Str(t) => t.head_ptr() as i64,
                _ => unreachable!("`raw_entry_ok` checked that the argument is a str"),
            },
            _ => push_handle(v.clone()),
        });
    }
    out
}

/// Look up the raw function pointer for a native class method.
pub fn lookup_native_method_ptr(class: crate::interpreter::ClassPtr, method_name: &str) -> Option<usize> {
    lookup_native_method(class, method_name).map(|m| m.fn_ptr)
}

/// ネイティブのメソッドの入口（関数ポインタ・走らせる大域の番号〔1-7〕・レシーバのブロックも受け取る入口）。
pub(crate) fn lookup_native_method(class: crate::interpreter::ClassPtr, method_name: &str) -> Option<NativeMethod> {
    with_state(|s| {
        s.borrow()
            .native_methods
            .get(&class)
            .and_then(|m| m.get(method_name))
            .copied()
    })
}

/// Dispatch a native class method from interpreter code (not from within a native call).
pub fn try_dispatch_native_method(
    interp: &mut Interpreter,
    obj: Value,
    method_name: &str,
    arg_vals: Vec<Value>,
) -> Option<Result<Value, String>> {
    let class = match &obj {
        Value::Instance(rc) => rc.borrow().class().clone(),
        _ => return None,
    };
    let m = lookup_native_method(class.desc, method_name)?;
    Some(call_native_method_at(interp, m, class, obj, &arg_vals))
}

/// 引いてあるネイティブのメソッド `m` を、レシーバ `obj` と宣言の順の引数で呼ぶ（6-3）。レシーバのブロックを受け取る入口があればブロックも渡す
/// （[`call_native_entry`]・3-24 の ⅰ）。
fn call_native_method_at(
    interp: &mut Interpreter,
    m: NativeMethod,
    class: std::rc::Rc<crate::interpreter::ClassValue>,
    obj: Value,
    arg_vals: &[Value],
) -> Result<Value, String> {
    let is_outermost = enter_native_call(interp as *mut Interpreter);

    // レシーバのブロック（`obj` はアリーナのスロットが呼び出しの間生かす）
    let blk = recv_block(&obj);
    // 数の仮引数を数のまま受け取る入口（3-24 の ⅳ）。値が数でなければ今までの入口
    let raw = m.tlv != 0 && raw_entry_ok(m.tlk, arg_vals);
    let all_args = entry_args(obj, arg_vals, raw.then_some(m.tlk));

    // メソッドはクラスを定義したモジュールの大域で、レシーバのクラスの文脈で走る（1-7・1-9）
    let prev = interp.enter_native_method(m.globals, class);
    let result_h = if raw {
        // SAFETY: `tlv` は `.arc` の `_tlv`。`all_args[0]` はレシーバのハンドル（アリーナのスロットが呼び出しの間生かす）、数の位置はフラグのとおり
        unsafe { call_tl_entry(m.tlv, all_args.as_ptr(), all_args.len() as i32, Some(blk.unwrap_or(std::ptr::null_mut()))) }
    } else {
        // SAFETY: `all_args[0]` はレシーバのハンドルで、アリーナのスロットが呼び出しの間生かす
        unsafe { call_native_entry(m, &all_args, blk) }
    };
    interp.leave_native_method(prev);

    if let Some(err) = take_error() {
        abort_native_call(is_outermost);
        return Err(err);
    }
    // 状態が例外なのにエラーが積まれていない（生成コードの誤り）。フラグの値を値として返さない
    if result_h == TL_EXCEPTION {
        abort_native_call(is_outermost);
        return Err("NativeError: a compiled method reported an exception but none is pending".to_string());
    }

    Ok(exit_native_call(result_h, is_outermost))
}

/// インタープリタからコンパイル済みのメソッドを呼ぶ入口（native_object_access_plan.md 6-3）。引数はメソッドの宣言
/// どおりに束縛してから（[`Interpreter::bind_native_args`]: 名前つき引数・既定値・`let self` / `let` 仮引数の複製を
/// インタープリタの呼び出しと同じ規則で行う）、宣言の順に渡す（表は 1 回だけ引く）。
/// `recv_mut` はレシーバが `mut` の値か（6-1）。ネイティブの表に無ければ `None`（呼ぶ側は先に表を引かなくてよい）。
/// ⚠ 以前は評価済みの引数をそのまま渡し、`mut` のレシーバ・引数を `let` で受けても複製せず（§0.3 ⑬）、名前つき引数を
///   呼び出しの順に並べ（⑭）、既定値を省くと引数の配列の外を読んでいた（⑮）。
pub fn try_dispatch_native_method_evaled(
    interp: &mut Interpreter,
    obj: Value,
    method_name: &str,
    evaled: &mut [(Option<String>, Value, bool)],
    recv_mut: bool,
) -> Option<Result<Value, String>> {
    let class = match &obj {
        Value::Instance(rc) => rc.borrow().class().clone(),
        _ => return None,
    };
    let m = lookup_native_method(class.desc, method_name)?;
    // 呼ばれた側の宣言（`call_method_common` と同じ引き方）。ネイティブの表に載るのはモジュールのクラスの本体に
    // 書かれた（自動生成の `__init__` を含む）メソッドのうち、名前で 1 つに決まるものだけ（オーバーロードは
    // `FnValue::closure` で呼ぶ・full_compile_plan.md 5-6）なので、決まらなければ表と宣言がずれている。黙って素通しせずエラーにする。
    let decl = match class.methods.get(method_name) {
        Some(ov) if ov.len() == 1 => ov[0].clone(),
        _ => {
            return Some(Err(format!(
                "NativeError: compiled method '{}.{method_name}' has no single declaration to bind its arguments",
                class.name
            )))
        }
    };
    // `self` を取らない宣言（静的メソッド）はインスタンスからは呼べない。振り分けの続き（静的メソッドのエラー）へ戻す。
    if decl.params.first().is_none_or(|p| p.name != "self") {
        return None;
    }
    let mut vals = match interp.bind_native_args(method_name, &decl.params, decl.globals, evaled, Some(obj), recv_mut, None) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    let receiver = vals.remove(0);
    Some(call_native_method_at(interp, m, class, receiver, &vals))
}

/// 静的コールバックインスタンスへの `*const ArCallbacks` ポインタを返す。
pub fn get_callbacks() -> *const ArCallbacks {
    &callbacks::CALLBACKS as *const ArCallbacks
}

/// 中継 DLL の表（[`callbacks::relay::ArRelay`]・object_memory_plan.md 4-3 の ⅱ）へのポインタ。中継 DLL の `ar_init_relay` へ渡す。
pub fn get_relay() -> *const callbacks::relay::ArRelay {
    &callbacks::relay::RELAY as *const callbacks::relay::ArRelay
}

/// 静的な実行時の表（[`ArRuntime`]・object_memory_plan.md 3-18）へのポインタ。`.arc` の `ar_init_runtime` へ渡す。
pub fn get_runtime() -> *const ArRuntime {
    &callbacks::RUNTIME as *const ArRuntime
}

// ── Internal helpers ─────────────────────────────────────────────────────────

fn i32_to_binop(op: i32) -> Option<crate::ast::BinOp> {
    use crate::ast::BinOp;
    match op {
        OP_ADD => Some(BinOp::Add),
        OP_SUB => Some(BinOp::Sub),
        OP_MUL => Some(BinOp::Mul),
        OP_DIV => Some(BinOp::Div),
        OP_FLOOR_DIV => Some(BinOp::FloorDiv),
        OP_MOD => Some(BinOp::Mod),
        OP_POW => Some(BinOp::Pow),
        OP_EQ => Some(BinOp::Eq),
        OP_NE => Some(BinOp::NotEq),
        OP_LT => Some(BinOp::Lt),
        OP_LE => Some(BinOp::LtEq),
        OP_GT => Some(BinOp::Gt),
        OP_GE => Some(BinOp::GtEq),
        OP_BIT_AND => Some(BinOp::BitAnd),
        OP_BIT_OR => Some(BinOp::BitOr),
        OP_BIT_XOR => Some(BinOp::BitXor),
        OP_LSHIFT => Some(BinOp::LShift),
        OP_RSHIFT => Some(BinOp::RShift),
        OP_IN => Some(BinOp::In),
        OP_NOTIN => Some(BinOp::NotIn),
        OP_REF_EQ => Some(BinOp::RefEq),
        _ => None,
    }
}

// ── ArCallbacks struct ───────────────────────────────────────────────────────

// `.arc` の読み取りが照らす表の大きさ（`arc_format::CALLBACK_TABLE_LEN`・known_bugs.md #29）は、この表のエントリの数と
// 同じでなければならない（スロットはすべて関数のポインタ）。スロットを足して向こうを足し忘れたらビルドを止める。
const _: () = assert!(
    std::mem::size_of::<ArCallbacks>() / std::mem::size_of::<usize>() == crate::arc_format::CALLBACK_TABLE_LEN as usize,
    "ArCallbacks gained or lost a field: update arc_format::CALLBACK_TABLE_LEN"
);

/// ネイティブ DLL に `ar_init` 経由で渡される C 互換の関数ポインタ構造体。
/// 生成コードはこの表を番号で引く。番号の一覧（`partial_compiler/llvm_codegen/cb_entries.rs`）は同じ並びで、違えばビルドが止まる。
/// ⚠ 載せるのは生成コードが引くエントリだけ（object_memory_plan.md 4-3 の ⅱ）。C / C++ / Rust のライブラリの中継 DLL が使う入口は別の表
///   （`callbacks/relay.rs`）。途中に足す・並べ替える・消すときは `arc_format::OBJECT_LAYOUT` を上げる。
#[repr(C)]
pub struct ArCallbacks {
    pub make_int: extern "C-unwind" fn(i64) -> i64,
    pub make_float: extern "C-unwind" fn(f64) -> i64,
    pub make_str: extern "C-unwind" fn(*const u8, i32) -> i64,
    pub make_list: extern "C-unwind" fn(*const i64, i32) -> i64,
    pub make_tuple: extern "C-unwind" fn(*const i64, i32) -> i64,
    pub make_dict: extern "C-unwind" fn(*const i64, *const i64, i32) -> i64,
    pub is_truthy: extern "C-unwind" fn(i64) -> i32,
    pub binop: extern "C-unwind" fn(i32, i64, i64) -> i64,
    pub unop: extern "C-unwind" fn(i32, i64) -> i64,
    pub call_fn: extern "C-unwind" fn(i64, *const i64, i32) -> i64,
    pub subscript: extern "C-unwind" fn(i64, i64) -> i64,
    pub arena_save: extern "C-unwind" fn() -> u64,
    pub arena_compact: extern "C-unwind" fn(i64, u64) -> i64,
    pub compact_many: extern "C-unwind" fn(*const i64, i32, u64, *mut i64),
    pub to_int: extern "C-unwind" fn(i64) -> i64,
    pub to_float: extern "C-unwind" fn(i64) -> f64,

    // ── Feature-extension callbacks ──────────────────────────
    pub list_append: extern "C-unwind" fn(i64, i64) -> i64,
    pub make_cell: extern "C-unwind" fn(i64) -> i64,
    pub get_cell: extern "C-unwind" fn(i64) -> i64,
    pub set_cell: extern "C-unwind" fn(i64, i64),

    // ── Flat frozen-list access callbacks ─────────────────────
    pub flat_data_ptr: extern "C-unwind" fn(i64) -> i64,
    pub flat_len: extern "C-unwind" fn(i64) -> i64,

    // ── Builtins by name (native_object_access_plan.md 1-3) ──
    /// 組み込み関数（`vm::compiler::VM_BUILTIN_NAMES`）を VM の `CallBuiltin` と同じ入口
    /// （`Interpreter::call_builtin_by_name_evaled`）で呼ぶ。グローバルから値として引かない。
    pub call_builtin: extern "C-unwind" fn(*const u8, i32, *const i64, i32) -> i64,

    // ── Trait-qualified fields of compiled Arrow code (1-4) ──
    /// `obj::Trait.attr`: VM の `GetTraitAttr` と同じ `trait_access_evaled`。引数は (obj, trait 名, 属性名)。
    pub get_trait_attr: extern "C-unwind" fn(i64, *const u8, i32, *const u8, i32) -> i64,
    /// `obj::Trait.attr = v`: VM の `SetTraitAttr` と同じ `trait_assign_evaled`。⚠ 以前の生成コードはこの代入を
    /// 黙って出さず、trait を実装したクラスの `__init__` が trait のフィールドを設定しなかった。
    pub assign_trait_attr: extern "C-unwind" fn(i64, *const u8, i32, *const u8, i32, i64) -> i32,

    // ── Declarations of compiled Arrow code (1-6) ──
    /// `mut x = e`（mode 0）/ `let x = <mut の名前・式>`（mode 1）の複製。VM の store 命令と同じ `bind_copy`。
    pub bind_value: extern "C-unwind" fn(i32, i64) -> i64,
    /// `let x = <グローバル等の名前>`: ソースの可変性を実行時に引いて決める（VM の `StoreLocalFromIdent` と同じ
    /// `vm_let_value_from_ident`）。引数は (名前, 値)。
    pub let_from_name: extern "C-unwind" fn(*const u8, i32, i64) -> i64,

    // ── Attribute reads with per-site inline caches (2-2・D-1) ──
    /// `obj.attr`（IC 付き）。引数は (obj, 名前, 箇所ごとの IC のセル)。命中経路・ミス経路とも VM の `GetAttr` と同じ。
    pub get_attr_ic: extern "C-unwind" fn(i64, *const u8, i32, *mut u64) -> i64,
    /// `float` と分かっているフィールドの読み出し（IC 付き）。変換規則は `to_float` と同じ。
    pub get_float_field_ic: extern "C-unwind" fn(i64, *const u8, i32, *mut u64) -> f64,
    /// `int` と分かっているフィールドの読み出し（IC 付き）。変換規則は `to_int` と同じ。
    pub get_int_field_ic: extern "C-unwind" fn(i64, *const u8, i32, *mut u64) -> i64,
    /// `obj.attr = v`（IC 付き・`assign_attr_ic`・2-3）。引数は (obj, 名前, 値, 箇所ごとの書き込みの IC のセル)。
    /// VM の `SetAttr` と同じ `attr_assign_ic`。
    pub assign_attr_ic: extern "C-unwind" fn(i64, *const u8, i32, i64, *mut u64) -> i32,

    // ── Guard of annotation-based direct calls (3-2・D-2) ──
    /// レシーバが名前のクラスのインスタンス（クラスの型記述子が一致）で、`mut self` のメソッドなら不変インスタンスでないときだけ 1。
    /// 引数は (レシーバ, クラス名, 箇所ごとのセル（クラスの型記述子のポインタを 1 回だけ引いて覚える・0 はまだ）, `mut self` か)。
    pub method_guard: extern "C-unwind" fn(i64, *const u8, i32, *mut u64, i32) -> i32,

    // ── Typed attribute writes (4-2) ──
    /// `obj.attr = <int>`（IC 付き）。値をボックスに入れずに渡す。中身は `assign_attr_ic` と同じ。
    pub assign_int_field_ic: extern "C-unwind" fn(i64, *const u8, i32, i64, *mut u64) -> i32,
    /// `obj.attr = <float>`（IC 付き）。
    pub assign_float_field_ic: extern "C-unwind" fn(i64, *const u8, i32, f64, *mut u64) -> i32,

    // ── Construction of module classes (5-1・D-4) ──
    /// `Class(args)`: VM の `Call` と同じ `instantiate_evaled` を直接呼ぶ。引数は (クラス名, 引数, 個数, `mut_mask`)。
    /// `mut_mask` の bit i+1 = 引数 i が `mut` の値か（`call_method_ic` と同じ順序・bit 0 は使わない）。
    pub construct: extern "C-unwind" fn(*const u8, i32, *const i64, i32, u32) -> i64,

    // ── Built-ins with known argument types (5-2) ──
    /// `len(x)`: 組み込みの `len` と同じ `len_of` を呼び、生の int で返す。
    pub len: extern "C-unwind" fn(i64) -> i64,
    /// `str(<int>)`: 組み込みの `str` と同じ `call_type_by_name_evaled("str", ..)`（値をボックスに入れずに渡す）。
    pub str_of_int: extern "C-unwind" fn(i64) -> i64,

    // ── Construction with a per-site class cache (10-2・D-11) ──
    /// `Class(args)` の呼び出し箇所ごとのセルつき版。引数は (セル, クラス名, 引数, 個数, `mut_mask`)。セルには前回
    /// 名前で引いたクラスの型記述子のポインタ（`ClassPtr::addr`）が入り（0 = まだ）、当たれば名前で引かずにインタープリタの表から引く。
    pub construct_ic: extern "C-unwind" fn(*mut u64, *const u8, i32, *const i64, i32, u32) -> i64,

    // ── Releasing a `for` iterator when its loop exits (11-1・D-12) ──
    /// `for` のループを抜けた（終わり・`break`・ループの中の `return` / `block_return`）ときに、そのループの
    /// イテレータと、それより後に作ったイテレータを表から捨てる。VM はイテレータを関数のローカルのスロットに置くので、
    /// 関数を抜ければ消える。⚠ 以前は、いちばん外のネイティブ呼び出しが終わるまで表に残り、リストのイテレータが
    /// 持つ要素のコピーも解放されなかった（§0.6 要因 5）。
    pub iter_drop: extern "C-unwind" fn(i64),

    // ── String literals built once per site (11-2・D-12) ──
    /// 文字列のリテラル `"..."` の呼び出し箇所ごとのセルつき版。引数は (セル, バイト列, 長さ)。セルにはプロセスで一意の
    /// 番号が入り（0 = まだ）、文字列はスレッドの状態の表から引いてアリーナへ積む（VM の `Const` と同じく作り直さない）。
    /// ⚠ 以前は評価のたびに `make_str`（UTF-8 の検査・確保）を呼び、ループの中のリテラル 1 個に約 90 ns かかっていた（§0.6 要因 6）。
    pub make_str_ic: extern "C-unwind" fn(*mut u64, *const u8, i32) -> i64,

    // ── Method call by name with a per-site cell and the FFI call info (11-3・D-12) ──
    /// 名前によるメソッド呼び出し。箇所ごとのセルと FFI の検査の情報も渡す。引数は
    /// (セル, レシーバ, 名前, 長さ, 引数, 個数, `mut_mask`, 情報, 長さ)。セルが空のときだけ名前を検査する。情報は
    /// `表示名 \x1f 宣言型 \x1f 位置`（型検査がこの呼び出しに付けた戻り値の型が無ければ null）で、レシーバが外部言語の
    /// ものなら VM の `vm_method_call_other` と同じ境界の検査（`check_ffi_return`）をする。
    /// ⚠ 以前の生成コードの経路（`call_method_m`）は検査をせず、Python が宣言と違う型を返しても黙って通していた（§0.6 要因 7）。
    pub call_method_ic: extern "C-unwind" fn(*mut u64, i64, *const u8, i32, *const i64, i32, u32, *const u8, i32) -> i64,

    // ── Assignment through an attribute path in one call (12-3・D-13) ──
    /// `a.b.c = v` を 1 回で行う。引数は (根のハンドル, 段の表, 段の数, 値の種類, 値)。段の表は段ごとに
    /// (名前のポインタ, 長さ, IC のセル) の 3 つの `i64` で、最後の段が書き込む属性。途中の段は VM の `GetAttr` と同じ
    /// IC で読み（アリーナに積まない）、最後は `attr_assign_ic` で書く。値の種類は 0 = ハンドル・1 = `int`・
    /// 2 = `float`（ビット列）。⚠ 生成コードは値を先に評価するので、値の評価が何も起こさない形（リテラル・変数・
    /// 数の演算）のときだけ使う（途中の読み出しの順が VM と入れ替わっても見分けられない）。
    pub assign_path_ic: extern "C-unwind" fn(i64, *const i64, i32, i32, i64) -> i32,

    // ── Fresh temporaries (copy_alloc_speed_plan.md 2-4) ──
    /// 直後の `construct_ic` / `call_method_ic` の引数のうち、作りたての値を積んだばかりのスロットのフラグ（bit i+1 = 引数 i）。
    /// フラグの付いた引数は、スロットから値を**取り出して**渡す（スロットにコピーを残さない）ので、誰とも共有していない値は
    /// VM と同じく複製されずに渡る（`copy_value_held`・`copy_for_store`）。生成コードはそのスロットを二度と読まない。
    pub set_fresh: extern "C-unwind" fn(u32),
    /// 直接呼び出し（`_impl`）の `let self` / `let` 仮引数へ渡す作りたての値の複製。(ハンドル, `let self` か) を取り、
    /// 誰とも共有していなければ同じハンドルを返す（スロットの 1 個は数えない）。共有していれば今までどおり複製を積む。
    pub copy_fresh: extern "C-unwind" fn(i64, i32) -> i64,

    // ── Read-only callees (copy_alloc_speed_plan.md 4-4) ──
    /// 直接呼び出し（`_impl`）の `let self` / `let` 仮引数へ渡す `mut` の値。(ハンドル, `let self` か, 呼ぶ関数の名前,
    /// 長さ, 箇所ごとのセル) を取り、呼ぶ関数が読むだけで走っているタスクが無ければ**同じハンドルを返す**（複製しない）。
    /// そうでなければ今までの複製（`let self` は `deep_copy_value`・仮引数は `copy_value`）を積んで返す。
    /// セルには「読むだけか」を 1 回だけ調べて覚える（0 = まだ・1 = 読むだけ・2 = 違う）。
    /// 2 つ目の引数は種類: 0 = `let` 仮引数・1 = `let self`・2 = レシーバやほかの引数と重ならない `let` 仮引数（4-6。
    /// 呼ぶ関数が自分の `mut` 仮引数だけを書き換える関数でも複製しない）。
    pub borrow_or_copy: extern "C-unwind" fn(i64, i32, *const u8, i32, *mut u64) -> i64,

    // ── Direct field access (copy_alloc_speed_plan.md 8-2・D-13) ──
    /// ハンドルの指すインスタンスの**先頭のブロックのポインタ**（`InstanceData::raw`）。(ハンドル, 生成コードの持つクラスの表
    /// [`crate::interpreter::value::DirectClassDesc`], 箇所ごとのセル) を取る。インスタンスのクラスが表のとおり
    /// （名前・フィールドの名前・位置・幅・`mut` か）と確かめられたときだけポインタを返し、そうでなければ空を返す
    /// （生成コードは今までのコールバックの経路を使う）。確かめたクラスの番号はセルに覚える（0 = まだ）。
    /// ポインタは、そのハンドルのスロットが値を持っている間だけ使える（ブロックはインスタンスが生きている間動かない）。
    pub inst_block: extern "C-unwind" fn(i64, *const crate::interpreter::value::DirectClassDesc, *mut u64) -> *mut u64,
    /// 入れ子のレシーバ（`a.b.x` の `a.b`）の先頭のブロックのポインタ（`attr_block`・8-7）。(親のハンドル, 属性名, 長さ, 読み出しの IC のセル,
    /// 子のクラスの表, 子のクラスのセル) を取る。親の読み出しの IC が当たり、その slot が持っている値が表のとおりのクラスの
    /// インスタンスのときだけ、子のポインタを返す（**アリーナには積まない**）。ほかは空で、生成コードは今までの
    /// 読み出し（`get_attr_ic`・同じ IC のセル）へ回る。ポインタは、次にコールバックを呼ぶまでの間だけ使える（子を生かしているのは
    /// 親のフィールド）。
    pub attr_block: extern "C-unwind" fn(
        i64,
        *const u8,
        i32,
        *mut u64,
        *const crate::interpreter::value::DirectClassDesc,
        *mut u64,
    ) -> *mut u64,
    /// 宣言の型どおりの戻り値を開ける（`expect_ret`・copy_alloc_speed_plan.md 7-5）。(ハンドル, 種類 0 = `int` / 1 = `float`,
    /// 呼んだメソッドの表示名, 長さ) を取り、`int` は値そのもの、`float` はビット列（`f64::to_bits`）を返す。
    /// 宣言の型と違う値（`int` に `float`・`float` に `int`・数でない値）は `TypeError` にして 0 を返す。
    /// ガード付きのメソッド呼び出しで、ガードが外れて名前で呼んだときの結果だけに使う（利用者の決定 2026-11-17）。
    pub expect_ret: extern "C-unwind" fn(i64, i32, *const u8, i32) -> i64,

    // ── Direct construction (copy_alloc_speed_plan.md 7-11) ──
    /// 合成した `__init__` で作るインスタンスを、引数を格納する前の状態で作ってアリーナに積む。(生成の箇所のセル
    /// 〔`construct_ic` と共有〕, 照合のセル〔確かめたクラスの番号 + 1〕, クラスの名前, 長さ, 生成コードの持つクラスの表,
    /// 格納の順〔フィールドの slot のレイアウト〕, その長さ, 先頭のブロックのポインタの書き込み先) を取り、ハンドルを返す。生成コードは
    /// このあと数値の引数をポインタへ直接書き、初期化のフラグを立てる。クラスが表のとおりでない・合成した `__init__` の順が違う・
    /// 先に積まれたエラーがある、ときは 0 を返し、何もしない（生成コードは今までの `construct_ic` へ回る）。ポインタは、次に
    /// コールバックを呼ぶまでの間だけ使う。
    pub new_instance: extern "C-unwind" fn(
        *mut u64,
        *mut u64,
        *const u8,
        i32,
        *const crate::interpreter::value::DirectClassDesc,
        *const i64,
        i32,
        *mut *mut u64,
    ) -> i64,

    // ── `for` の見出しで巻き戻してから次の要素（copy_alloc_speed_plan.md 7-15） ──
    /// (イテレータ, 保存点) を取り、保存点が 0 以上ならアリーナをそこまで巻き戻してから、`iter_next` と同じく次の要素を返す。
    /// 反復の終わりに残す値が無いループの巻き戻し（`compact_many` の 0 個の版）を、次の反復の頭の取り出しにまとめる
    /// （1 回のコールバックが 2 回 → 1 回）。保存点 -1 は巻き戻さない（`iter_next` と同じ）。
    pub iter_next_at: extern "C-unwind" fn(i64, i64) -> i64,

    // ── 数値のフィールドの複合代入を 1 回で（copy_alloc_speed_plan.md 7-16） ──
    /// (レシーバ, 属性名, 長さ, 読み出しの IC のセル, 種類 0 = `int` / 1 = `float`) を取り、raw レイアウトでないクラスの
    /// インスタンスで、IC が当たり、スロットが初期化済みで可変のフラグが立ち、種類どおりの `Int` / `Float` を持つときだけ、その値
    /// （`i64` / `f64`）のポインタを返す。ほかは空（生成コードは今までの読み出し → 演算 → 書き込みへ回る）。ポインタは、次に
    /// コールバックを呼ぶまでの間だけ使える（生成コードは読んで演算して書くまで何も呼ばない）。
    pub num_field_ptr: extern "C-unwind" fn(i64, *const u8, i32, *mut u64, i32) -> *mut u64,

    // ── 同じ親の入れ子のレシーバのポインタをまとめて（copy_alloc_speed_plan.md 7-18） ──
    /// (親, 件数 n, n 件の表 [`AttrBlockReq`], n 個のポインタの領域) を取り、親を 1 回だけたどって、1 件ごとに
    /// `attr_block` と同じポインタ（外れた件は空）を領域へ書く。
    pub attr_blocks: extern "C-unwind" fn(i64, i32, *const AttrBlockReq, *mut *mut u64),

    // ── `for` の入口で要素を全部積む（copy_alloc_speed_plan.md 7-20） ──
    /// (反復対象, 2 個の `i64` の領域 `out`) を取り、`iter_from` と同じくイテレータのハンドルを返す。反復対象が `iter_from`
    /// の写す型（`list` / `tuple` / `str` / `dict` のキー / `fixed_list`）なら、要素を全部アリーナへ積み、そのハンドルの配列の
    /// ポインタを `out[0]`、個数を `out[1]` へ書く（並びはイテレータを捨てるまで動かない・生成コードが反復ごとに読む）。ほかの型は
    /// `out[1] = -1`（生成コードは `iter_next_at` で 1 つずつ取る）。失敗したら `TL_NONE` を返し、`out` は 0 個の配列。
    pub iter_begin: extern "C-unwind" fn(i64, *mut i64) -> i64,

    // ── ボックスに入った数（speed_plan.md 2-10） ──
    /// 静的な型が `int`（種類 0）/ `float`（種類 1）の値のハンドルを取り出す。実行時の型が違えば `TypeError` を積んで 0。
    /// `float` はビットのまま `i64` で返す。値は積まない。
    pub expect_num: extern "C-unwind" fn(i64, i32) -> i64,
    /// (コンテナ, キー, キーの種類 0 = 生の `int` / 1 = ハンドル, 要素の種類 0 = `int` / 1 = `float`) → 要素の数。
    /// エラー（範囲外・キーなし）は `subscript` と同じ。要素の型が違えば `TypeError`。値は積まない。
    pub subscript_num: extern "C-unwind" fn(i64, i64, i32, i32) -> i64,
    /// `for x in <list[int] / list[float]>` の入口: (リスト, 種類, 2 個の `i64` の領域 `out`) → イテレータのハンドル。
    /// 要素の数を並べたポインタを `out[0]`、個数を `out[1]` へ書く（並びはイテレータを捨てるまで動かない）。要素の型が違えば
    /// `TypeError` を積み、0 個の配列。
    pub iter_begin_num: extern "C-unwind" fn(i64, i32, *mut i64) -> i64,

    // ── 真偽の結果をボックスで受けない（speed_plan.md 2-11） ──
    /// (演算, 左, 右) → 比較・`in`・`===` の結果の真偽（0 / 1）。演算は `binop` と同じ。結果が真偽値でなければ
    /// 真偽を判定する（`is_truthy` と同じ規則）。エラーがあれば積んで 0。値は積まない。
    pub cond_binop: extern "C-unwind" fn(i32, i64, i64) -> i32,
    /// (箇所のセル, 値, 型の名前) → `x is T` の真偽（0 / 1）。判定は `is_type` と同じで、クラスのインスタンスなら
    /// クラスごとの答えをセルに覚える。値は積まない。
    pub is_type_ic: extern "C-unwind" fn(*mut u64, i64, *const u8, i32) -> i32,

    // ── 番号で呼ぶ組み込み（speed_plan.md 2-13） ──
    /// (組み込みの番号 [`FastBuiltin`](crate::interpreter::FastBuiltin), 引数のハンドルの配列, 個数) → 結果のハンドル。
    /// 名前で引く `call_builtin` と同じ結果。生成コードは、その名前をモジュールが束縛していないときだけ使う。
    pub call_fast_builtin: extern "C-unwind" fn(i32, *const i64, i32) -> i64,
    /// (値, 番号) → `int(x)`（番号 1）/ `float(x)`（2・ビットのまま）/ `ord(x)`（9）の数。値は積まない。
    /// エラーは `call_builtin` と同じ（積んで 0）。
    pub num_of: extern "C-unwind" fn(i64, i32) -> i64,
    /// `str(<float>)`（`str_of_int` の小数版）。
    pub str_of_float: extern "C-unwind" fn(f64) -> i64,

    // ── モジュールの大域の読み（speed_plan.md 2-14） ──
    /// (箇所のセル, 名前) → 大域の値のハンドル。見つけたスロットの番号をセルに覚え、2 回目からは名前で引かない（スロットの名前を確かめる）。
    /// 大域に無い名前は、VM の `LoadGlobal` と同じく組み込みの値（`repr` など）。どちらにも無ければ `NameError`。
    pub get_global_ic: extern "C-unwind" fn(*mut u64, *const u8, i32) -> i64,
    /// (箇所のセル, 名前, 種類 0 = `int` / 1 = `float`) → 大域の数（`float` はビットのまま）。実行時の型が違えば `TypeError` を
    /// 積んで 0。値は積まない。
    pub get_global_num: extern "C-unwind" fn(*mut u64, *const u8, i32, i32) -> i64,

    // ── 番号で呼ぶ組み込みの値のメソッド（speed_plan.md 2-4） ──
    /// (メソッドの番号 [`FastMethod`](crate::interpreter::FastMethod), レシーバ, 引数のハンドルの配列, 個数, 可変性の mask) →
    /// 結果のハンドル。名前で引く `call_method_ic` と同じ結果。生成コードは、レシーバの静的な型が組み込みの値のときに使う。
    pub call_method_fast: extern "C-unwind" fn(i32, i64, *const i64, i32, u32) -> i64,
    /// (リスト, 値, 値が作りたてのスロットか) → `xs.append(v)`。値は積まない。
    pub list_push: extern "C-unwind" fn(i64, i64, i32) -> i32,
    /// (リスト, 数のビット, 種類 0 = `int` / 1 = `float`) → `xs.append(v)`。値は積まない。
    pub list_push_num: extern "C-unwind" fn(i64, i64, i32) -> i32,

    // ── 文字列の連結（speed_plan.md 2-2） ──
    /// (先頭のハンドルか -1, 部分の配列 [`ArTextPart`], 個数) → つないだ文字列のハンドル。先頭があれば `先頭 + (部分の連結)`
    /// （`s += ..`・先頭が `str` でなければ演算子のメソッドなど、今までの演算）。途中の文字列を作らず、確保は 1 回。
    pub str_concat: extern "C-unwind" fn(i64, *const ArTextPart, i32) -> i64,

    // ── 関数の値をポインタで呼ぶ（speed_plan.md 2-12） ──
    /// (関数の値, 形) → 関数の typed 変種（zero-TLS の `_typed`）のポインタ。値がコンパイル済みの関数で、仮引数と戻り値が `形` の数の
    /// 並びと同じときだけ（違えば 0: 生成コードは `call_fn` で呼ぶ）。`形` は下位から 2 ビットずつ、戻り値・仮引数 0・1・…
    /// （1 = `int`・2 = `float`・0 = 終わり）。
    pub fn_typed_ptr: extern "C-unwind" fn(i64, i64) -> usize,

    // ── ボックスを作らない添字と `in`（speed_plan.md 2-15） ──
    // キーは（種類・16 バイト）: 0 = 生の整数（バイト 0〜7）・1 = ハンドル（バイト 0〜7）・2 = 生成コードの定数の文字列（ポインタ・長さ）。
    /// (容器, 文字列の定数のポインタ, 長さ, 種類) → 要素の数（`subscript_num` の、定数の文字列のキーの版）。
    pub subscript_lit_num: extern "C-unwind" fn(i64, *const u8, i32, i32) -> i64,
    /// (容器, キーの種類, バイト 0〜7, バイト 8〜15) → 要素のハンドル（`subscript` と同じ値）。
    pub subscript_key: extern "C-unwind" fn(i64, i32, i64, i64) -> i64,
    /// (容器, キーの種類, バイト 0〜7, バイト 8〜15) → `キー in 容器`（0 / 1）。
    pub contains_key: extern "C-unwind" fn(i64, i32, i64, i64) -> i32,

    // ── enum のメンバーの読み（speed_plan.md 2-16） ──
    /// (セル, enum の名前, その長さ, メンバーの名前, その長さ) → メンバーのハンドル。箇所ごとに 1 回だけ引いて覚える。
    pub enum_member_ic: extern "C-unwind" fn(*mut u64, *const u8, i32, *const u8, i32) -> i64,
    /// (値, 以下は `enum_member_ic` と同じ) → `値 == メンバー` の真偽（0 / 1）。メンバーを積まない。
    pub eq_enum_member: extern "C-unwind" fn(i64, *mut u64, *const u8, i32, *const u8, i32) -> i32,

    // ── 数値のフィールドのスロットのポインタ（speed_plan.md 2-5） ──
    /// 読み出し用のポインタ（引数は `num_field_ptr` と同じ）。スロットが `let` でも返す。
    pub num_field_read_ptr: extern "C-unwind" fn(i64, *const u8, i32, *mut u64, i32) -> *mut u64,

    // ── 生成と格納（speed_plan.md 2-6） ──
    /// (セル, クラスの名前, その長さ, 引数, 個数, `mut` のフラグ, 作りたてのフラグ) → 作ったインスタンス。`construct_ic` と同じ生成で、
    /// 数の引数はボックスに入れない（[`ArArg`]）。フラグの bit i+1 が引数 i。
    pub construct_args: extern "C-unwind" fn(*mut u64, *const u8, i32, *const ArArg, i32, u32, u32) -> i64,
    /// `obj.attr = v`（`assign_attr_ic` と同じ引数）で、`v` が作りたての値を積んだばかりのスロット（値を取り出す）。
    pub assign_attr_fresh: extern "C-unwind" fn(i64, *const u8, i32, i64, *mut u64) -> i32,

    // ── 添字への代入（speed_plan.md 2-7） ──
    /// `obj[key] = v`: (容器, キーの種類, キーの 16 バイト〔`subscript_key` と同じ〕, 値の種類, 値)。値の種類は 0 = ハンドル・
    /// 1 = `int`・2 = `float`（ビット）・3 = 作りたての値を積んだばかりのスロット（値を取り出す）。
    pub set_item: extern "C-unwind" fn(i64, i32, i64, i64, i32, i64) -> i32,
    /// `list` / `dict` の数の要素のポインタ（キーは `set_item` と同じ・種類 0 = `int`・1 = `float`）。種類どおりの数が入っていなければ空。
    pub elem_num_ptr: extern "C-unwind" fn(i64, i32, i64, i64, i32) -> *mut u64,

    // ── 分解（speed_plan.md 2-20） ──
    /// タプルを分解する: (値, 指定, 変数の数, 変数の名前〔`\x1f` 区切り〕, その長さ, 出力 `[n x i64]`) → 1（できた）/ 0（エラーを積んだ）。
    /// 指定は、先頭の 1 字（`L` = `let a, mut b = t`・`F` = `for a, b in ..`・`S` = `for a in ..` の Python のオブジェクトの検査だけ）と、変数ごとの 1 字: `l` = `let`・`m` = `mut`・`f` = `for` の
    /// 変数（どれもハンドル）、`i` / `d` = `int` / `float` のまま、`_` = 捨てる、`*` = 残りを全部捨てる。
    pub unpack: extern "C-unwind" fn(i64, *const u8, i32, *const u8, i32, *mut i64) -> i32,
    /// `for k, v in d.items()` の入口: (辞書, キーの種類, 値の種類〔0 = ハンドル・1 = `int`・2 = `float`〕, 出力 `[2 x i64]`〔並びのポインタと
    /// 個数。キーと値が交互〕) → イテレータのハンドル。
    pub iter_begin_items: extern "C-unwind" fn(i64, i32, i32, *mut i64) -> i64,

    // ── スライス（speed_plan.md 2-21） ──
    /// `obj[b:e:s]`: (容器, 境界の種類, b, e, s)。種類は 2 bit ずつ下から b・e・s: 0 = 省略・1 = `int`・2 = ハンドル。
    pub subscript_slice: extern "C-unwind" fn(i64, i32, i64, i64, i64) -> i64,
    /// `obj[b:e:s] = v`: (容器, 境界の種類, b, e, s, 値のハンドル)。
    pub set_slice: extern "C-unwind" fn(i64, i32, i64, i64, i64, i64) -> i32,

    // ── 列のリテラル（speed_plan.md 2-26・2-22） ──
    /// (種類, 要素, 個数, 作りたてのフラグ〔bit i+1 が要素 i〕) → 作った値。種類は 0 = リスト・1 = タプル・2 = set。数の要素はボックスに入れない
    /// （[`ArArg`]）。
    pub make_seq: extern "C-unwind" fn(i32, *const ArArg, i32, u32) -> i64,

    // ── 例外（known_bugs.md #62） ──
    /// `raise <値>`: (例外の値, ファイル名, その長さ, 行, 桁)。VM の `raise` と同じ入口（`vm_raise`）で、クラスもフィールドもそのまま。
    /// 行が 0 なら、今処理している例外の再送出（`raise` だけの文）。
    pub raise_value: extern "C-unwind" fn(i64, *const u8, i32, i32, i32),
    /// 積まれたエラーを例外の値にして取り出す（`except` / `finally` の入口・speed_plan.md 2-23）。例外にできないエラー（VM も捕まえない）なら、
    /// エラーを積んだまま -1。
    pub catch_exception: extern "C-unwind" fn() -> i64,
    /// `except E [as e]`: (例外, 型の名前, 長さ, 束縛する名前〔`as mut` と省略は空〕, 長さ) → 1 = 合う・0 = 合わない・-1 = エラーを積んだ
    /// （Python のオブジェクトを `mut` でない名前に束縛した）。型の名前の長さが 0 なら何にでも合う。
    pub exc_match: extern "C-unwind" fn(i64, *const u8, i32, *const u8, i32) -> i32,

    // ── 文字列のリテラルを引数に持つ番号で呼ぶメソッド（speed_plan.md 2-29） ──
    /// `call_method_fast` と同じ (番号, レシーバ, 引数の配列, 個数, `mut` の位) に、`lit` の位を足したもの。位の立った
    /// 引数はハンドルではなく [`ArStrLit`] のポインタで、文字列をこのスレッドの定数表から借りる（アリーナに積まない）。
    pub call_method_fast_lit: extern "C-unwind" fn(i32, i64, *const i64, i32, u32, u32) -> i64,

    // ── CPython のオブジェクトから読んだ値の照合（open_bugs.md の #21） ──
    /// (値, 情報, 長さ) → 照合した値（`float` へ寄せることがある）。情報は `属性の名前 \x1f 宣言型`（生成コードが箇所ごとに埋め込む・
    /// 宣言型は `InferredType::from_ann` で読み戻せることをコンパイルのときに確かめてある）。VM の `CheckPyAttr` と同じ照合・同じ文言。
    /// 合わなければエラーを積む。
    pub check_py_attr: extern "C-unwind" fn(i64, *const u8, i32) -> i64,

    // ── `for x in <list[クラス]>` を要素を積まずに回る入口（object_memory_plan.md 3-1 の ⅱ の ⑤） ──
    /// (反復対象, 4 個の `i64` の領域 `out`, クラスの型記述子の表, 箇所ごとのセル) を取る。全部の要素が表のとおりのクラスなら、要素の
    /// コピー（ブロックのポインタの配列）を `out[0]` / `out[1]`、ピン留めのスロットの値の中の `InstRef` のスロットのポインタを `out[2]`、ピン留めのスロットのハンドルを
    /// `out[3]` へ書く（`arena_store.rs`）。生成コードは反復ごとに要素のブロックのポインタを `out[2]` のポインタへ書き、ループ変数のハンドルを
    /// `out[3]` にする。入れなければ `iter_begin` と同じで `out[2]` = 0。
    pub iter_begin_pinned: extern "C-unwind" fn(i64, *mut i64, *const crate::interpreter::value::DirectClassDesc, *mut u64) -> i64,

    // ── 配列の種類つきの列のリテラル（object_memory_plan.md 3-1 の ⅲ の ②） ──
    /// `make_seq` と同じ引数に、リストの配列の種類（`ast::ListElemKind` の数）を足したもの。リストは作った後にその種類へ
    /// 詰める（型検査が書いた種類・VM の `PackElems` と同じ）。タプル・set では種類を見ない。
    pub make_seq_of: extern "C-unwind" fn(i32, *const ArArg, i32, u32, i32) -> i64,

    // ── 生成の結果を引数にした生成（object_memory_plan.md 3-1 の ⅳ の ①） ──
    /// `construct_args` と同じ引数に、引数が生成の式の結果か（bit i = 引数 i）を足したもの。フラグの付いた引数は、入れ子の
    /// 値まで誰とも共有していないと確かめられれば、束縛と格納の「共有していないか」の走査を省く。
    #[allow(clippy::type_complexity)]
    pub construct_args_built: extern "C-unwind" fn(*mut u64, *const u8, i32, *const ArArg, i32, u32, u32, u32) -> i64,

    // ── 生成コードがポインタへ書かない引数の格納（object_memory_plan.md 3-1 の ⅳ の ②） ──
    /// (`new_instance` で作ったインスタンスのハンドル, 引数の配列, 数, `mut_mask`, `fresh`, `built`, `skip`)。`skip` の bit i が 0 の引数を、合成した
    /// `__init__` と同じ規則で格納する。1 = 格納した・0 = 何もしなかった（生成コードは今までの生成の経路へ）。
    pub init_slots: extern "C-unwind" fn(i64, *const ArArg, i32, u32, u32, u32, u32) -> i32,

    // ── スロットのポインタで受け渡す `list` / `str`（object_memory_plan.md 3-1 の ⅴ の ①） ──
    /// (スロットのポインタか空, 空のときの `list` のハンドル, 数のビット, 種類 0 = `int`・1 = `float`)。`list_push_num` のスロットのポインタの版。
    pub list_push_num_at: extern "C-unwind" fn(*const u8, i64, i64, i32) -> i32,
    /// (スロットのポインタか空, 空のときの `list` のハンドル, 値のハンドル, `fresh`)。`list_push` のスロットのポインタの版。
    pub list_push_at: extern "C-unwind" fn(*const u8, i64, i64, i32) -> i32,
    /// (スロットのポインタか空, 空のときの `list` のハンドル, 種類, 領域)。`iter_begin_num` のスロットのポインタの版。
    pub iter_begin_num_at: extern "C-unwind" fn(*const u8, i64, i32, *mut i64) -> i64,
    /// `str_concat` と同じ関数。部分の種類 4（`str` のスロットのポインタ）を使う生成コードが呼ぶ（前の exe が `.arc` を断るように）。
    pub str_concat_at: extern "C-unwind" fn(i64, *const ArTextPart, i32) -> i64,

    // ── スロットのポインタで入る `for`（object_memory_plan.md 3-1 の ⅴ の ②） ──
    /// (スロットのポインタか空, 空のときの `list` のハンドル, 領域, 表, セル)。`iter_begin_pinned` のスロットのポインタの版。
    #[allow(clippy::type_complexity)]
    pub iter_begin_pinned_at: extern "C-unwind" fn(*const u8, i64, *mut i64, *const crate::interpreter::value::DirectClassDesc, *mut u64) -> i64,
    /// (スロットのポインタか空, 空のときの `list` のハンドル, 領域)。`iter_begin` のスロットのポインタの版。
    pub iter_begin_at: extern "C-unwind" fn(*const u8, i64, *mut i64) -> i64,

    // ── 生成コードが持つポインタ（object_memory_plan.md 3-9・`value::owned_addr`） ──
    /// (ポインタ, 種類) → ハンドル。ポインタのオブジェクトをアリーナへ積む（参照カウントを 1 足す）。文字列のポインタは渡さない。
    pub obj_to_handle: extern "C-unwind" fn(*mut u64, i32) -> i64,
    /// (ハンドル, 種類) → 借りたポインタか空（値がその種類のオブジェクトでない）。
    pub handle_obj: extern "C-unwind" fn(i64, i32) -> *mut u64,

    // ── 生成をアリーナに積まない（object_memory_plan.md 3-10 の ⅰ） ──
    /// (セル, 照合のセル, 名前, 長さ, 表, 格納の順, 数) → 持っているポインタか空。`new_instance` の、アリーナに積まない版。
    #[allow(clippy::type_complexity)]
    pub alloc_instance: extern "C-unwind" fn(*mut u64, *mut u64, *const u8, i32, *const crate::interpreter::value::DirectClassDesc, *const i64, i32) -> *mut u64,
    /// (持っているポインタ, 並び, 数, mut, 作りたて, 生成の結果, ポインタへ書いた) → 1 / 0。`init_slots` のポインタの版。
    pub init_slots_at: extern "C-unwind" fn(*mut u64, *const ArArg, i32, u32, u32, u32, u32) -> i32,
    /// (持っているポインタ, 種類) → ハンドル。ポインタの参照をアリーナへ移す（参照カウントは変えない）。今はインスタンスだけ。
    pub obj_give_handle: extern "C-unwind" fn(*mut u64, i32) -> i64,

    // ── 作りたてのインスタンスをポインタのままリストへ移す（object_memory_plan.md 3-10 の ⅴ） ──
    /// (スロットのポインタか空, 空のときの `list` のハンドル, 持っているポインタ)。`list_push` / `list_push_at` の、生成の結果（2）をポインタで受ける版。
    pub list_push_owned: extern "C-unwind" fn(*const u8, i64, *mut u64) -> i32,

    // ── `str` をポインタで持つ領域（object_memory_plan.md 3-13） ──
    /// 149 と同じ関数（部分にハンドルを含む生成コードが呼ぶ・3-15 の頼り方を分ける）
    pub str_concat_into_h: extern "C-unwind" fn(*mut u8, *const ArTextPart, i32) -> i32,
    /// (領域) → 値をアリーナへ積んだハンドル
    pub str_slot_handle: extern "C-unwind" fn(*const u8) -> i64,
    /// (領域, ハンドル) → ハンドルの文字列を参照カウントを足さずに領域へ写す（`str_borrow`・3-13 の ⅱ）
    pub str_borrow: extern "C-unwind" fn(*mut u8, i64) -> i32,
    /// (領域) → 値をアリーナへ移したハンドル（`str_slot_give`・3-13 の ⅲ）
    pub str_slot_give: extern "C-unwind" fn(*mut u8) -> i64,
    /// (キーの配列, 値の配列, 数, 値の配列の種類) → `make_dict` と同じ辞書を、値の配列を種類に詰めて（`make_dict_of`・3-3 の ⅳ）
    pub make_dict_of: extern "C-unwind" fn(*const i64, *const i64, i32, i32) -> i64,

    // ── `str` の添字（3-3 の ⅵ） ──
    /// (書く領域, 読むハンドル, 添字) → 同じ（読む `s` がハンドル）
    pub str_char_into_h: extern "C-unwind" fn(*mut u8, i64, i64) -> i32,
    /// (読む領域, 添字) → `s[i]` のハンドル
    pub str_char_at: extern "C-unwind" fn(*const u8, i64) -> i64,

    // ── `set` へ数を足す（object_memory_plan.md 3-14 の ⅸ） ──
    /// (`set` のハンドル, 生の整数) → `s.add(n)`。数をボックスに入れず、何も積まない（レシーバが `set` でなければ名前の呼び出しへ）
    pub set_add_num: extern "C-unwind" fn(i64, i64) -> i32,
    /// (レシーバのハンドル, `str` の領域, 種類) → 領域の文字列を取り出して `s.add(t)`（種類 0・`set[str]`）か `xs.append(t)`（種類 1・
    /// `list[str]`）。文字列をアリーナに積まない（`push_text`・object_memory_plan.md 3-14 の ⅹ）
    pub push_text: extern "C-unwind" fn(i64, *mut u8, i32) -> i32,

    // ── 再代入のコピー（open_bugs.md #75） ──
    /// (新しい値のハンドル, 代入先の今の値のハンドル) → 束縛するハンドル（`Interpreter::reassign_copy`: 写さなければ新しい値のハンドルの
    /// まま）。生成コードが、新しい値が作りたてのスロットか代入先の属性の読み（`cur = cur.next`）のときだけ使う
    pub reassign_value: extern "C-unwind" fn(i64, i64) -> i64,

    // ── タグ付きの 16 バイトからハンドルへ（object_memory_plan.md 3-27 の ⅳ） ──
    /// (タグ付きの 16 バイトのポインタ) → その値をアリーナへ積んだハンドル（参照を 1 つ足す・16 バイトはそのまま）。生成コードがタグ付きのローカルを
    /// ハンドルを受けるコールバックへ渡すときの変換（`obj_to_handle` はブロックの種類だけで、`str` / `list` / ボックス入りを戻せない）
    pub tagged_handle: extern "C-unwind" fn(*mut u64) -> i64,

    // ── ハンドルの値のタグと中身（object_memory_plan.md 3-27 の ⅸ） ──
    /// (ハンドル, 16 バイトの書き先) → 値のタグと中身を書く（参照は足さない・借りる）。`None` / `int` / `float` / `bool` / インスタンス（中身はブロックの
    /// ポインタ）だけをそのタグで書き、ほかはタグ `BOXED`（呼ぶ側はその値を今までどおりハンドルで扱う）。生成コードが Union / `Any` の引数を具体化した変種へ
    /// 分けるときに使う（`spec.rs` の `SpecPlan::dispatch`）
    pub handle_tagged: extern "C-unwind" fn(i64, *mut u64),

    // ── 引数の可変性つきの関数の値の呼び出し（full_compile_plan.md 2-2） ──
    /// (関数のハンドル, 引数のハンドルの配列, 個数, `mut` の引数の印) → 結果のハンドル。`call_fn` と同じで、`mut_mask` の bit i+1 が 0 の引数
    /// （`let` の値・式の結果）を `let` 仮引数へ渡すときに写さない（VM の呼び出しと同じ）
    pub call_fn_let: extern "C-unwind" fn(i64, *const i64, i32, u32) -> i64,

    // ── モジュールの最上位の変数の置き場（full_compile_plan.md 5-2・`callbacks/globals.rs`） ──
    /// (DLL の表 `ar_globals`) → そのモジュールの変数の置き場の先頭（セル `{ i64 状態, i64 タグ, i64 中身 }` の配列・`global_block.rs`）
    pub globals_block: extern "C-unwind" fn(*const i64) -> *mut u64,
    /// (セル, 名前, 長さ, 値のハンドル, 式を評価する前のアリーナの高さ, 作りたての値か) → 代入（共有していれば写す・高さが負なら写さない）
    pub store_global: extern "C-unwind" fn(*mut u64, *const u8, i32, i64, i64, i32) -> i32,
    /// (名前, 長さ) → `freeze`
    pub freeze_global: extern "C-unwind" fn(*const u8, i32) -> i32,

    // ── モジュールの初期化（full_compile_plan.md 5-3・`callbacks/module_init.rs`） ──
    /// (初期化関数の引数, 文の番号, 文の名前, 長さ, 定義の中の式の入口の配列, 数) → 最上位の文を 1 つ走らせる。0 = 次へ・1 = 止まる（エラーは
    /// スレッドの状態でなく初期化関数の引数の先が持つ）
    pub module_stmt: extern "C-unwind" fn(*mut std::ffi::c_void, i32, *const u8, i32, *const usize, i32) -> i32,

    // ── 外部言語の関数の値の呼び出し（full_compile_plan.md 5-4） ──
    /// (関数のハンドル, 引数のハンドルの配列, 個数, `mut` の引数の印, 情報 `表示名 \x1f 宣言型 \x1f 位置`, 長さ) → 結果のハンドル。`call_fn_let`
    /// と同じで、値が外部言語の関数なら戻り値を宣言型と照合する（VM の `call_value_evaled` と同じ `check_ffi_return`）
    pub call_fn_checked: extern "C-unwind" fn(i64, *const i64, i32, u32, *const u8, i32) -> i64,

    // ── 捕まえた `mut` の変数のセルと `static mut`（full_compile_plan.md 5-5・`callbacks/closures.rs`） ──
    /// (値のハンドル) → 新しいセルの中の値（`Value`）のポインタ（参照は生成コードが 1 つ持つ）
    pub cell_new: extern "C-unwind" fn(i64) -> *mut u64,
    /// (セルの中の値のポインタ, 値のハンドル, 式を評価する前のアリーナの高さ, 作りたての値か) → 代入（`store_global` と同じ）
    pub store_cell: extern "C-unwind" fn(*mut u64, i64, i64, i32) -> i32,
    /// (セルの中の値のポインタ) → 今の値のハンドル（参照を 1 つ足す）
    pub cell_handle: extern "C-unwind" fn(*const Value) -> i64,
    /// (ファイル名, 長さ, 行, 列) → その `static mut` のセルの中の値のポインタ。まだ無ければ空
    pub static_cell: extern "C-unwind" fn(*const u8, i32, i32, i32) -> *mut u64,
    /// (ファイル名, 長さ, 行, 列, 初期値のハンドル) → 作ったセルの中の値のポインタ
    pub static_create: extern "C-unwind" fn(*const u8, i32, i32, i32, i64) -> *mut u64,
    /// (定義の行, 捕まえた値の配列, 個数, 多重定義の相手のハンドルか -1) → 作った入れ子の関数の値のハンドル。配列の要素は、値ならハンドル、
    /// セルなら中の値のポインタ、自分の名前・組の相手なら 0
    pub make_fn: extern "C-unwind" fn(*const callbacks::closures::ClosureRow, *const i64, i32, i64) -> i64,
    /// (続けて定義した組のメンバーのハンドルの配列, 個数) → 組を繋ぐ（ハンドルの指す値をその場で直す）
    pub link_fns: extern "C-unwind" fn(*const i64, i32),
    /// 生成コードに専用の経路が無い形を走らせる（full_compile_plan.md 5-6・`callbacks/forms.rs`）:
    /// (種類 `arc_format::FORM_*`, 種類ごとの数, 文字列, その長さ, 部分の値 `*const ArArg`, その数, `mut` の値の印〔bit i+1〕, 作りたての印)
    pub value_form: extern "C-unwind" fn(i32, i32, *const u8, i32, *const ArArg, i32, u32, u32) -> i64,
    /// [`Self::value_form`] と同じ引数で、呼び出しの形を走らせる（失敗の枠を呼び出しの箇所に付ける）
    pub call_form: extern "C-unwind" fn(i32, i32, *const u8, i32, *const ArArg, i32, u32, u32) -> i64,
    /// (タスクの行, `AsyncManager` のハンドル, 仮引数の値のハンドルの配列, 個数) → `async` のタスクを登録する（full_compile_plan.md 5-7・
    /// `callbacks/tasks.rs`）
    pub async_submit: extern "C-unwind" fn(*const callbacks::tasks::TaskRow, i64, *const i64, i32) -> i32,
    /// (呼び先の行, 形) → import したモジュールの関数の typed の入口か 1（full_compile_plan.md 5-8・`callbacks/extern_calls.rs`）
    pub extern_typed: extern "C-unwind" fn(*const callbacks::extern_calls::ExternFnRow, i64) -> i64,
    /// (呼び先の行, 引数のハンドルの配列, 個数, `mut` の引数の印) → 結果のハンドル（引数は [`Self::call_fn_let`] と同じ）
    pub call_extern: extern "C-unwind" fn(*const callbacks::extern_calls::ExternFnRow, *const i64, i32, u32) -> i64,
    /// (仮引数の値のハンドル, 仮引数の名前, 長さ) → `mut` でない仮引数が Python のオブジェクトを受けていれば `TypeError`（open_bugs.md #121）
    pub check_param: extern "C-unwind" fn(i64, *const u8, i32) -> i32,
    /// (入れ直す前のハンドル, 残すハンドルの配列, 数) → 残すハンドルのどれとも違えば、スロットの値を手放して `None` にする（open_bugs.md #171）
    pub drop_slot: extern "C-unwind" fn(i64, *const i64, i32),
}

/// `call_method_fast_lit` の文字列のリテラル 1 つ（speed_plan.md 2-29）。生成コードが箇所ごとに DLL の大域に置く
/// （`{ i64, ptr, i64 }`）。`cell` は `make_str_ic` の箇所のセルと同じ使い方（初期値 0・定数表の番号を入れる）。
#[repr(C)]
pub struct ArStrLit {
    pub cell: u64,
    pub ptr: *const u8,
    pub len: i64,
}

/// `construct_args` の引数・`make_seq` の要素 1 つ（生成コードがスタックか定数に並べる・`{ i64, i64 }`）。
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ArArg {
    /// 0 = 値のハンドル・1 = `int`・2 = `float`（ビット）・3 = `list` の借りたブロックのポインタ（`init_slots` / `init_slots_at` の `init_slots` だけ・
    /// object_memory_plan.md 3-7 の ③）・4 = 書き換えるフィールドの今の値のハンドル（生成の引数だけ・open_bugs.md の #58。知らない exe は 0 と同じに扱い、写す）。
    pub kind: i64,
    pub a: i64,
}

/// `str_concat` の部分 1 つ（speed_plan.md 2-2）。生成コードがスタックに並べる（`{ i64, i64, i64 }`）。
#[repr(C)]
pub struct ArTextPart {
    /// 0 = 文字列の値のハンドル（`a`）・1 = 生成コードの定数の文字列（ポインタ `a`・長さ `b`）・2 = `int`（`a`）・
    /// 3 = `float`（ビット `a`）。数は `str(x)` の文字列。4 = スロットを持つクラスの `str` のスロットのポインタ（`a`・`str_concat_at` だけ・
    /// object_memory_plan.md 3-1 の ⅴ の ①）。
    pub kind: i64,
    pub a: i64,
    pub b: i64,
}

// SAFETY: 表の中身は関数のポインタと、プロセスに 1 つの原子的な値のポインタ（読むだけ）だけ（7-7）。
unsafe impl Sync for ArCallbacks {}

/// 実行時の表（object_memory_plan.md D-18・3-18）: インタープリターなしで満たせるコールバックとデータのポインタだけを持つ。
/// 生成コードはこれを `ar_init_runtime` で、インタープリターの表 [`ArCallbacks`] を `ar_init` で受け取る（`.arc` の version 5）。
/// 今は両方 arrow.exe が出す。CPython から使う単独の実行時の DLL は後でこの表だけを出し、インタープリターの表に頼る `.arc` を断る。
/// ⚠ 生成コードのエントリの番号は通し番号（`CALLBACK_TABLE_LEN` + 位置・`llvm_codegen::RT_BASE`）。エントリを足したら
///   `arc_format::RUNTIME_TABLE_LEN` も足す（下の `assert!`）。途中に足す・並べ替える・消すときは `arc_format::OBJECT_LAYOUT` を上げる。
#[repr(C)]
pub struct ArRuntime {
    /// このスレッドの呼び出しの状態に、エラー（`raise` した例外を含む）が積まれていれば 1、無ければ 0。
    /// 生成コードが、例外を出しうるモジュールの関数を直接呼んだ後に呼び、1 ならすぐ戻る（戻り値のフラグ `TL_EXCEPTION` に
    /// 頼らない: `int` / `float` を返す関数の戻り値にはフラグを置けない）。
    pub exc_pending: extern "C-unwind" fn() -> i32,
    /// 割る数が 0 だったときの `ZeroDivisionError` を積む。種類は 0 = `int / int`・1 = `int // int`・2 = `int % int`・
    /// 3 = `float // float`・4 = `float % float`（文言はインタープリタの `apply_binop` と同じ）。生成コードは呼んだらすぐ戻る。
    pub zero_div: extern "C-unwind" fn(i32),
    /// (種類) → `OverflowError` / `ValueError` を積む。種類は `ops::ARITH_ERRORS` の番号（`+` / `-` / `*` / `<<` / `//` / 単項 `-` /
    /// `abs()`）。生成コードは呼んだらすぐ戻る（`zero_div` と同じ）。
    pub int_overflow: extern "C-unwind" fn(i32),
    /// typed 変種が `ErrSlot` に書いた例外を、スレッドの状態に積む（呼んだ生成コードはすぐ戻る）。
    pub typed_error: extern "C-unwind" fn(*const ErrSlot),
    /// (ポインタ, 種類, 増減 1 / -1)。参照カウントの低速パス（共有中・最後の参照を手放す・放したオブジェクトのフラグ）。高速パスは生成コードの命令。
    pub obj_rc_slow: extern "C-unwind" fn(*mut u64, i32, i32),
    /// (配列の種類〔`ListElemKind` の番号〕, 先に取る要素の数) → 持っているポインタか空（エラーが積まれていれば空）。
    pub alloc_list: extern "C-unwind" fn(i32, i64) -> *mut u64,
    /// (インスタンスのポインタ) → コピーの持っているポインタか空。VM の格納と同じコピー（`copy_for_store`）。エラーが積まれていれば空。
    pub copy_for_store: extern "C-unwind" fn(*mut u64) -> *mut u64,
    /// (数の `list` のブロックのポインタ) → 合成した `__init__` の格納と同じコピーの持っているポインタ
    pub copy_num_list: extern "C-unwind" fn(*mut u64) -> *mut u64,
    /// (領域, 部分の配列, 部分の数) → 連結を領域へ書く（部分にハンドルを含まない・アリーナに積まない）
    pub str_concat_into: extern "C-unwind" fn(*mut u8, *const ArTextPart, i32),
    /// (書く領域, 読む領域, 添字) → `s[i]` の 1 文字を領域へ書く（読む `s` が領域・アリーナに積まない）
    pub str_char_into: extern "C-unwind" fn(*mut u8, *const u8, i64) -> i32,
    /// (文字列の中身のポインタ, バイトの長さ) → `int(..)`（`int_of_text`・3-13 の ⅳ）
    pub int_of_text: extern "C-unwind" fn(*const u8, i64) -> i64,
    /// () → 辞書のキーのハッシュの種（32 バイト）のポインタ（`key_seeds`・3-3 の ⅳ）
    pub key_seeds: extern "C-unwind" fn() -> *const u64,
    /// 走っているタスクのスレッドの数（`live_tasks::LIVE_TASKS`）のポインタ。⚠ 関数ではなくデータのポインタ。
    pub live_tasks: *const std::sync::atomic::AtomicUsize,
    /// `__copy__` を持つクラスが定義されたかのフラグ（`value::COPY_HOOKS`）のポインタ。⚠ 関数ではなくデータのポインタ。
    /// 生成コードはこの 2 つと箇所ごとのセルを読み、読むだけの関数へ `mut` の値を渡すときに、そろえば `CB_BORROW_OR_COPY`
    /// を呼ばずに同じハンドルを使う。
    pub copy_hooks: *const std::sync::atomic::AtomicU8,
    /// (クラスの型記述子のポインタ〔DLL の定数〕, 箇所の照合のセル, 可変のスロットの bit) → 持っているポインタ（object_memory_plan.md 3-19 の ⅳ）。
    /// 照合のセルがこの記述を覚えていれば（インタープリターの表の `alloc_instance` が確かめた）、記述だけでインスタンスを作る。そうでなければ
    /// null（生成コードは `alloc_instance` へ回る）。
    pub alloc_instance_desc:
        extern "C-unwind" fn(*const crate::interpreter::value::ClassDesc, *const u64, i64) -> *mut u64,
    /// 例外の処理（`except` の照合と本体・`finally` の例外の経路）を抜ける: 外側で処理していた例外を戻す（処理している例外の積みは
    /// スレッドの状態・`interpreter/handling.rs`）。`catch_exception`（インタープリターの表の `catch_exception`）と 1 対 1。
    /// （object_memory_plan.md 3-20 の ⅶ）
    pub end_handling: extern "C-unwind" fn(),
    /// (例外のインスタンスの借りたポインタ, 送出の箇所〔DLL の定数〕) → `raise <値>`: 位置のフィールドを書き、送出の箇所の枠を持つ例外を
    /// 組んで積む（`raise_site::build_raised_error`・関数の名前はコンパイル時に決めたもの）。先に積まれたエラーがあれば何もしない。
    /// 裸の `raise` とインスタンスでない値（CPython の例外）は今までどおりインタープリターの表の `raise_value`。
    /// （object_memory_plan.md 3-20 の ⅷ）
    pub raise_at: extern "C-unwind" fn(*mut u64, *const ArRaiseSite),
    /// () → `except` の入口: 積まれたエラーを今処理している例外にする（0）。インタープリターを引かずに例外にできない形なら積んだまま 1 を
    /// 返し、生成コードはインタープリターの表の `catch_exception` へ回る（`take_runtime_catchable`）。
    /// （object_memory_plan.md 3-20 の ⅸ）
    pub catch_pending: extern "C-unwind" fn() -> i32,
    /// (`E` の先祖の配列の 1 つの形) → `except E` を、今処理している例外の型記述子で照らす: 合えば 1、合わなければ 0、ここで決めない
    /// （例外が Arrow のインスタンスでない・DLL の型記述子を `class` の定義が使わなかった）なら 2（名前で照らす `exc_match` へ回る）。
    pub handled_is: extern "C-unwind" fn(u64) -> i32,
    /// () → 今処理している例外のインスタンスの借りたポインタ（処理を抜けるまで使える）。生成コードは `as e` の束縛と名前での照合に、
    /// `obj_to_handle` でハンドルにして使う。実行時の表の `catch_pending` で処理に入った（例外がインスタンスの）ときだけ呼ぶ。
    pub handled_addr: extern "C-unwind" fn() -> *mut u64,
    /// () → 裸の `raise`: 今処理している例外を積み直す（無ければ `RuntimeError`）。先に積まれたエラーがあれば何もしない。
    pub reraise: extern "C-unwind" fn(),
    /// (タグ, 中身) → 生成コードがタグ付きのスロット（`Any`・Union などのフィールド）へ数などを書いた後、スロットから読み出しておいた前の値を捨てる。
    /// 前の値がポインタかボックスのときだけ呼ぶ。（object_memory_plan.md 3-21 の ⅷ）
    pub drop_tagged: extern "C-unwind" fn(u64, u64),
    /// (領域, 箇所のセル, 中身のポインタ, 長さ) → 文字列のリテラルを生成コードの `str` の領域へ書く（ボックスは箇所ごと・スレッドごとに使い回す）。
    /// （object_memory_plan.md 3-21 の ⅹ）
    pub str_lit_into: extern "C-unwind" fn(*mut u8, *mut u64, *const u8, i32),
    /// (タグ付きの 16 バイト, 種類, 部分の配列, 部分の数, 配列の種類) → 数・真偽値・`None`・リテラルの `str` から `list` / タプル / `dict` を作って
    /// タグ付きの 16 バイトへ置く（置いたら 1）。（object_memory_plan.md 3-21 の ⅻ）
    pub tagged_of: extern "C-unwind" fn(*mut u64, i32, *const ArArg, i32, i32) -> i32,
    /// 入る長さ → 中身の空の `str` のボックス（参照カウント 1・書いた長さ 0）の頭のポインタ。生成コードが中身と書いた長さを書く（連結を機械語で
    /// 行う `@_ar_concat_into` の確保・実行時の表の `text_alloc`・object_memory_plan.md 3-22 の ⅰ）
    pub text_alloc: extern "C-unwind" fn(i64) -> *mut u8,
    /// オブジェクトのボックスを確保する関数（`size` バイト・8 バイト境界・exe の mimalloc の `mi_malloc`）か空。⚠ 関数のポインタのデータのスロット:
    /// `ar_init_runtime` が 1 度だけ写し、生成コードはそれを直接呼んで `str` のボックスやインスタンスのブロックを作る（表を通さない）。空なら
    /// （放したブロックにフラグを書くビルド）生成コードは今までの表のエントリで作る。（object_memory_plan.md D-25・3-23 の ⅰ）
    pub obj_malloc: Option<unsafe extern "C" fn(usize) -> *mut std::ffi::c_void>,
    /// 実行時の表の `obj_malloc` で作ったボックス（exe が作ったボックスも）を放す関数（`mi_free`）か空。実行時の表の `obj_malloc` と同じく写して直接呼ぶ。
    pub obj_free: Option<unsafe extern "C" fn(*mut std::ffi::c_void)>,
    /// () → 組み込みの `list` の型記述子のポインタ（`ClassPtr::builtin("list")`・プロセスで 1 つ・初めて聞かれたときに作る）。
    /// `ar_init_runtime` が 1 度だけ呼んで覚え、生成コードは数の `list` のブロックを自分で作るときにバイト 8〜15 へ書く（`@_ar_list_new`・
    /// 実行時の表の `list_desc`・object_memory_plan.md 3-23 の ⅴ）
    pub list_desc: extern "C-unwind" fn() -> usize,
    /// (インスタンスのポインタ) → `let self` のレシーバのコピー（`Interpreter::deep_copy_value`・共有しているオブジェクトは写さない）の持っているポインタか空。
    /// 生成コードは、呼ぶ関数が読むだけでないと分かった（セルが 2）`let self` の呼び出しで、レシーバをポインタのまま写し、コピーのブロックを
    /// `_pre` へ渡す（呼ばれた側に `CB_INST_BLOCK` を呼ばせない）。エラーが積まれていれば空（今までの `CB_BORROW_OR_COPY` へ回る）。
    /// （object_memory_plan.md 3-24 の ⅱ）
    pub copy_let_self: extern "C-unwind" fn(*mut u64) -> *mut u64,
    /// (ポインタで持つ `list[str]` の領域, `str` の領域) → 文字列を足したか（足したら `str` の領域は空）。`list` を書けなければ偽で、
    /// 生成コードは今までの `CB_PUSH_TEXT` へ回る。（object_memory_plan.md 3-24 の ⅹⅳ）
    pub list_push_text: extern "C-unwind" fn(*const u8, *mut u8) -> i32,
    /// (ポインタで持つ `list` の領域) → 長さか -1（領域が空・読めない）。（object_memory_plan.md 3-24 の ⅹⅳ）
    pub list_len: extern "C-unwind" fn(*const u8) -> i64,
    /// (`set[int]` のブロックの借りたポインタを持つ領域, 整数) → 足したか。偽なら生成コードは今までの `CB_SET_ADD_NUM` へ回る。
    /// （object_memory_plan.md 3-24 の ⅹⅴ）
    pub set_add_num_at: extern "C-unwind" fn(*const u8, i64) -> i32,
    /// (`set[str]` のブロックの借りたポインタを持つ領域, `str` の領域) → 足したか（足したら `str` の領域は空）。偽なら今までの `CB_PUSH_TEXT`。
    /// （object_memory_plan.md 3-24 の ⅹⅴ）
    pub set_add_text_at: extern "C-unwind" fn(*const u8, *mut u8) -> i32,
    /// (種類 0 = `dict`・1 = `set`, `dict` の値の配列の種類) → 空のブロックの持っているポインタ（エラーが積まれていれば空）。
    /// （object_memory_plan.md 3-27 の ⅴ）
    pub alloc_coll: extern "C-unwind" fn(i32, i32) -> *mut u64,
    /// (ポインタで持つ `dict` の領域, 生のキーの種類, a, n, 値の種類, ビット) → 書く（無いキーは足す）。
    pub dict_put_at: extern "C-unwind" fn(*const u8, i32, i64, i64, i32, i64) -> i32,
    /// (ポインタで持つ `dict` / `set` の領域, `set` か, 生のキーの種類, a, n) → 位置・-1（無い）・-2（決まらない）。
    pub coll_find_at: extern "C-unwind" fn(*const u8, i32, i32, i64, i64) -> i64,
    /// (ポインタで持つ `set` の領域, 生のキーの種類, a, n) → 足す。
    pub set_add_at: extern "C-unwind" fn(*const u8, i32, i64, i64) -> i32,
    /// (ポインタで持つ `dict` / `set` の領域, `set` か) → 要素の数。
    pub coll_len_at: extern "C-unwind" fn(*const u8, i32) -> i64,
    /// 積まれたエラーのエラースタックへ、生成コードのフレームの位置（`ArRaiseSite`: ファイル名・行・列・関数の名前）を足す。
    /// 例外がこのフレームを伝わるとき（直接呼んだ関数が状態 1 を返した・演算のエラーを積んだ）に、戻る前か `except` へ飛ぶ前に 1 度呼ぶ
    /// （VM がフレームを抜けるときに呼んだ側の枠を足すのと同じ・object_memory_plan.md 4-2 の ⅰ）。何も積まれていなければ何もしない。
    pub push_frame: extern "C-unwind" fn(*const ArRaiseSite),
    /// (捕まえた `mut` の変数のセルの中の値のポインタか空) → 生成コードが持つ参照を手放す（full_compile_plan.md 5-5・表の `cell_new` が作る）。
    pub cell_drop: extern "C-unwind" fn(*mut u64),
    /// `cbrt(x)`（インタープリターと同じ `f64::cbrt`・full_compile_plan.md 7-2）。計算だけで、エラーもスレッドの状態も使わない。
    pub cbrt: extern "C-unwind" fn(f64) -> f64,
}

/// 生成コードの `raise <値>` の箇所（実行時の表の `raise_at` の引数・DLL の定数 `{ ptr, i64, i64, i64, ptr, i64 }`・object_memory_plan.md
/// 3-20 の ⅷ）。
///
/// - `file` / `file_len`: ファイル名（`<compiled:名前>`。出すときは [`site_file`] が表示名に直す）
/// - `line` / `col`: 位置（1 始まり）
/// - `fn_name` / `fn_len`: 送出した関数の、ソースの名前（メソッドならメソッドの名前・VM の枠と同じ）
#[repr(C)]
pub struct ArRaiseSite {
    pub file: *const u8,
    pub file_len: i64,
    pub line: i64,
    pub col: i64,
    pub fn_name: *const u8,
    pub fn_len: i64,
}

const _: () = assert!(
    std::mem::size_of::<ArRuntime>() / std::mem::size_of::<usize>() == crate::arc_format::RUNTIME_TABLE_LEN as usize,
    "ArRuntime gained or lost a field: update arc_format::RUNTIME_TABLE_LEN"
);

// SAFETY: エントリは関数のポインタと、プロセスの終わりまで動かない静的な原子的な値のポインタだけ（`ArCallbacks` と同じ）
unsafe impl Sync for ArRuntime {}

/// `attr_blocks` の 1 件（copy_alloc_speed_plan.md 7-18）: `attr_block` の引数の、親のハンドル以外。
/// 生成コードが DLL の定数として並べる（`{ ptr, i64, ptr, ptr, ptr }`）。
#[repr(C)]
pub struct AttrBlockReq {
    pub name: *const u8,
    pub name_len: i64,
    pub ic_cell: *mut u64,
    pub desc: *const crate::interpreter::value::DirectClassDesc,
    pub class_cell: *mut u64,
}

// ── Callback implementations ─────────────────────────────────────────────────


mod arena_store;
pub(crate) mod gen_frames;
use arena_store::Arena;
pub(crate) use arena_store::{is_pinned, PINNED_BASE, PINNED_SLOTS};
pub(crate) mod callbacks;
pub(crate) use callbacks::relay::{relay_entry, relay_source, ArRelay};

#[cfg(test)]
mod tests;
