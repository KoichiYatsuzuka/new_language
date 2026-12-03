// value/core.rs — Value 列挙型(全実行時値のユニオン)・CsObjectData・deep_clone ヘルパー・impl Value・ExecResult(制御フロー信号)・クラスID採番。

use {
    std::cell::RefCell, std::collections::HashMap, std::rc::Rc, std::sync::atomic::{AtomicU32, Ordering}, std::sync::Arc,
    crate::interpreter::async_mgr,
};
use super::*;
use crate::shared_text::SharedText;


// ---------------------------------------------------------------------------
// Class ID registry
// ---------------------------------------------------------------------------

/// 次に割り当てるクラス ID（グローバルアトミックカウンタ）。
static NEXT_CLASS_ID: AtomicU32 = AtomicU32::new(1); // 0 = 未割り当て

/// private / protected のメンバーを持つ Arrow のクラスが、このプロセスで 1 つでも定義されたか（copy_alloc_speed_plan.md 7-3）。
///
/// 実行時の文脈（`Interpreter::class_context`）を読むのは、アクセスの検査（`check_access_level`・`getattr` などの名前が
/// 文字列の形だけ）が public でないメンバーを見るときだけ。⇒ この印が立っていない間は、文脈がどのクラスでも結果は
/// 変わらない（全部 public なので通る）。
/// コンパイル済みコードの直接呼び出しは、その間だけ文脈の切り替え（`ar_enter_method_ctx`）を省く。
/// ⚠ 立てるのは [`note_class_access`] の 1 か所（クラスの定義 `exec_class_def`）。一度立てたら戻さない。
/// ⚠ 文脈を読む所はほかに、ネストした関数の `owner_class`・タスクのクラスの文脈・`Self`（`LoadSelfClass`）があるが、
///   どれもコンパイル済みコードの中には現れない（クロージャ・`async`・`Self` は適格でない）。VM の関数・メソッドの文脈は
///   入口（`run_vm_method`）が張るか、コールスタックの段から決まる（`class_context`・call_speed_plan.md 5-5）。
/// ⚠ コンパイル済みコードも番地から読む（`ArCallbacks::restricted_members`・speed_plan.md 5-2）。
pub static RESTRICTED_MEMBERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// private / protected のメンバーを持つクラスが定義されたことがあるか（[`RESTRICTED_MEMBERS`]）。
#[inline]
pub fn restricted_members_exist() -> bool {
    RESTRICTED_MEMBERS.load(Ordering::Relaxed)
}

/// クラスを定義したときに呼ぶ: public でないメンバー（フィールド・メソッド・trait から受けたフィールド）があれば印を立てる。
/// 戻り値は「この呼び出しで初めて立てたか」。
pub fn note_class_access(field_access_empty: bool, method_access_empty: bool) -> bool {
    if field_access_empty && method_access_empty {
        return false;
    }
    !RESTRICTED_MEMBERS.swap(true, Ordering::Relaxed)
}

/// `__copy__` を持つ Arrow のクラスが、このプロセスで 1 つでも定義されたか（copy_alloc_speed_plan.md 7-7）。
///
/// 読むだけの関数の `let` 仮引数へ `mut` の値を写さずに渡せるのは、値のクラスが `__copy__` を持たないとき
/// （`Interpreter::has_copy_hook`・持つなら今までどおり `__copy__` を呼ぶ）。コンパイル済みコードはこの印が立っていない
/// 間だけ、値を見ずに写さないと決める（印が立っていればコールバックが値ごとに確かめる）。
/// ⚠ 立てるのはクラスの定義（`exec_class_def`）の 1 か所。一度立てたら戻さない。生成コードは番地を
///   `ArCallbacks::copy_hooks` から読む。
pub static COPY_HOOKS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// クラスを定義したときに呼ぶ: `__copy__` を持てば [`COPY_HOOKS`] を立てる。
pub fn note_class_copy_hook(has_copy: bool) {
    if has_copy {
        COPY_HOOKS.store(1, Ordering::Relaxed);
    }
}

/// 新しい一意なクラス ID を発行する。クラス定義時に一度だけ呼ぶ。
#[inline]
pub fn alloc_class_id() -> u32 {
    NEXT_CLASS_ID.fetch_add(1, Ordering::Relaxed)
}

/// 組み込みのクラス（`ValueError`・`Path`・`FileOpenMode` …）の ID。**鍵ごとにプロセスで 1 つ**。
///
/// 組み込みのクラスは大域を作るたびに作り直す（`builtin_global_scope`・メインと各モジュールの大域）。以前は作るたびに
/// 新しい ID を発行していたので、モジュールの中で出した `ValueError` と本体の `ValueError` が別のクラスだった。
/// 型の照合はクラスを `class_id` で比べる（known_bugs.md #30・`Interpreter::same_class`）ので、同じ鍵には同じ ID を返す。
/// ⚠ 同じ鍵のクラスはどれも同じ形（同じ関数が作る）なので、ID を共有してもフィールドの並びは食い違わない
///   （非同期タスクへ送るクラスの写しも ID を共有している・`ClassValue::deep_clone`）。
/// ⚠ ID は利用者のクラスと別の範囲（[`BUILTIN_CLASS_ID_BASE`] から上）から出す。組み込みのクラスの `module_name` は
///   本体のクラスと同じ `None` なので、型の照合の近道（`Interpreter::names_another_class`）は ID で組み込みかを見分ける。
pub fn builtin_class_id(key: &str) -> u32 {
    static IDS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, u32>>> =
        std::sync::OnceLock::new();
    static NEXT: AtomicU32 = AtomicU32::new(BUILTIN_CLASS_ID_BASE);
    let mut ids = IDS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&id) = ids.get(key) {
        return id;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    ids.insert(key.to_string(), id);
    id
}

/// 組み込みのクラスの ID の範囲の始まり（[`builtin_class_id`]）。利用者のクラスの ID（[`alloc_class_id`]・1 から）は
/// ここに届かない。
pub const BUILTIN_CLASS_ID_BASE: u32 = 1 << 31;

/// [`builtin_class_id`] が出した ID か。
#[inline]
pub fn is_builtin_class_id(id: u32) -> bool {
    id >= BUILTIN_CLASS_ID_BASE
}


// ---------------------------------------------------------------------------
// Value enum
// ---------------------------------------------------------------------------

/// インタープリタが扱う実行時値の列挙型。
///
/// 各バリアントの概要:
/// - `Int` / `Float` / `Str` / `Bool` / `None`: プリミティブ値
/// - `List`: 可変長リスト（各要素は任意の型）
/// - `Function`: 通常の関数値
/// - `OverloadedFn`: 同名関数のオーバーロード候補リスト（同スコープに複数定義されたとき）
/// - `Class`: クラス定義（コンストラクタとして呼び出し可能）
/// - `Instance`: クラスインスタンス（共有参照かつ内部可変）
/// - `Type`: 組み込み型名（`int`, `str`, `float`, `bool`）。ユーザー定義型は `Class` で表現
/// - `Trait`: 宣言されたトレイトの実行時表現
/// - `TemplateFn` / `TemplateClass` / `TemplateGenFn`: 未実体化のテンプレート関数・クラス・ジェネレータ
/// - `GeneratorFn`: ジェネレータ関数（呼び出すと `Generator` を返す）
/// - `Generator`: 実体化済みジェネレータ（yield 済み値を保持）
/// - `Dict`: 型付き or 型なし辞書（キー・値の並列 Vec で内部管理）
/// - `Tuple`: 不変・固定長のシーケンス（各要素の型情報を保持）
/// - `NativeFunction`: natively compiled function loaded from a shared library
#[derive(Debug)]
pub enum Value {
    /// 符号付き 64 ビット整数プリミティブ値。
    Int(i64),
    /// 符号なし 64 ビット整数値（ビット演算・ネイティブ ABI との連携用）。
    UInt(u64),
    /// 64 ビット浮動小数点プリミティブ値。
    Float(f64),
    /// 複素数プリミティブ値（実部・虚部はそれぞれ f64）。
    Complex(f64, f64),
    /// 文字列プリミティブ値（Unicode UTF-8）。
    ///
    /// `SharedText`（speed_plan.md 2-32）なので `Value::clone`（変数読み・引数束縛・スタック push）は
    /// **参照カウント加算のみ**でヒープ確保しない（#15 / §7.4-1）。
    /// 文字列は不変なので共有しても意味論は変わらない。
    /// ただし **`deep_clone` は必ず独立バッファを作ること**（async のスレッド間 share-nothing。
    /// `Rc` の参照カウントは非アトミックなので共有したまま送ると壊れる）。
    Str(SharedText),
    /// 不変のバイト列（ffi_value_exchange_plan.md 3-1・D-9）。C の `char*` などを、文字列に変換する前のまま受け取る型。
    /// 文字列との変換は `bytes.decode(encoding)` / `str.encode(encoding)` で明示的に行う（黙って UTF-8 とみなさない）。
    /// 等値・ハッシュは中身で決まる（`str` と同じ値の型）。⚠ `deep_clone` は `Str` と同じく独立バッファを作ること。
    /// `bytes(..)` / `"s".encode()` / Python の `b".."` で作る。添字は `int`（0〜255）、スライスは `bytes`、
    /// 表示は CPython と同じ `b'..'`（python_builtins_plan.md のタスク 3-1）。
    Bytes(Rc<[u8]>),
    /// 真偽値プリミティブ値（`true` / `false`）。
    Bool(bool),
    /// `None` リテラル。Python の `None` に相当する。
    None,
    /// `Undefined` リテラル。外部ライブラリのメンバが未定義の状態を表す特殊値。
    /// 変数への代入は静的型エラー。条件判定（`x is Undefined`）と引数としてのみ使用可能。
    Undefined,
    /// `code:` ブロックが作る AST 断片（設計書 §1.2 / タスク 2-0）。
    ///
    /// ⚠⚠ **展開時にしか存在しない値。** メタ関数の本体を展開器が走らせている間だけ
    /// 生まれ、`quote` で AST になって消える。通常実行で現れたら展開漏れなので、
    /// 束縛点の型検査（`CodeEscapesMetafunction`・1-5）と
    /// `eval` の `Expr::CodeBlock` が**展開中でなければ**エラーにする、の二段で止める。
    ///
    /// ⚠ 中身は**未パースのトークン行**（`code:` は未完の断片を許すため・§1.2）。
    /// `Rc` 共有で十分——`Code` は連結・インデント操作で**新しい値を作る**（破壊的変更は無い）。
    Code(Rc<Vec<crate::ast::CodeLine>>),
    /// `^対象` が返すメタ情報（設計書 §1.5 / タスク 4-0）。
    ///
    /// ⚠⚠ **`Code` と同じく展開時にしか存在しない。** 通常実行で現れたら展開漏れ。
    /// ⚠ `parse_ar` が返す `Namespace` の木とは**別物**（`value/meta.rs` の doc を参照）。
    Meta(Rc<super::meta::MetaValue>),
    /// 可変長リスト値。要素は任意の型を混在できる。[`ListRef`] により共有・可変参照する（object_memory_plan.md 1-2）。
    List(ListRef),
    /// フラット固定長リスト。全要素が同一クラスかつ全フィールドが int/float。
    /// `state` は可変メタデータ（data/len/allocated_size）、`layout` はレイアウト記述（不変）。
    /// `mut` 変数として宣言すれば `append` で要素を追加でき、`freeze` で余剰確保を解放する。
    FrozenList { state: Rc<RefCell<FlatListData>>, layout: Rc<FlatLayout> },
    /// 通常の関数値（`fn` キーワードで定義された関数）。
    Function(Rc<FnValue>),
    /// 同スコープに同名で2つ以上のオーバーロードが定義された関数値。
    OverloadedFn(Vec<Rc<FnValue>>),
    /// クラス定義値。コンストラクタとして呼び出すとインスタンスを生成する。
    Class(Rc<ClassValue>),
    /// クラスインスタンス値。[`InstRef`] により共有・可変参照する（object_memory_plan.md 1-1）。
    Instance(InstRef),
    /// 組み込み型名を保持する型値（`int`, `str`, `float`, `bool`）。
    /// ユーザー定義クラス型は `Value::Class` で表現する。
    Type(String),
    /// 宣言された trait の実行時表現。
    Trait(String),
    /// 宣言された protocol の実行時表現（型チェック専用; インスタンス化は不可）。
    Protocol(String),
    /// 型変数でパラメータ化された未実体化のテンプレート関数。
    TemplateFn(Rc<TemplateFnValue>),
    /// 型変数でパラメータ化された未実体化のテンプレートクラス。
    TemplateClass(Rc<TemplateClassValue>),
    /// ジェネレータ関数（呼び出すと `Generator` を生成して返す）。
    GeneratorFn(Rc<GeneratorFnValue>),
    /// 型変数でパラメータ化された未実体化のテンプレートジェネレータ関数。
    TemplateGenFn(Rc<TemplateGenFnValue>),
    /// 実体化済みジェネレータ。すべての yield 値を一括収集して保持する。
    Generator(Rc<RefCell<GeneratorState>>),
    /// 型付きまたは型なし（Any）のキー・値を持つ辞書値。
    Dict(DictRef),
    /// 不変・固定長のシーケンス。各要素に型情報を保持する。
    Tuple(Rc<TupleData>),
    /// 重複なしの可変コレクション。要素の順序は保証しない。
    Set(Rc<RefCell<SetData>>),
    /// 不変でハッシュできる集合（`frozenset(..)`・python_builtins_plan.md のタスク 3-1）。
    /// ⚠ `Set` と同じく線形の `Vec`（重複は `values_eq_expr` で除く）。不変なので `RefCell` を持たない。
    /// ⚠ `values_eq` は型厳密なので `Set` とは等値にならない。`frozenset({1}) == {1}` が真になるのは
    ///   式としての `==`（`values_eq_expr`）の規則（数値の昇格と同じ層）。
    FrozenSet(Rc<SetData>),
    /// import されたモジュールまたは名前空間。`.` でメンバにアクセスする。
    Namespace(Rc<NamespaceData>),
    /// PyO3 経由で保持する Python オブジェクトへの参照。
    /// tl 側では不透明（opaque）な値として扱われる。
    /// ⚠ 写し 1 つが CPython の参照 1 つ（`PyObjHandle` の doc・pandas_import_plan.md の D-5）。`Arc` で共有しない。
    PyObject(PyObjHandle),
    /// ファイルオブジェクト。`open()` 組み込み関数が返す。
    /// メソッド（read / read_line / read_letter / write / write_line）で読み書きを行う。
    FileObject(Rc<RefCell<FileData>>),
    /// Natively compiled function from a shared library.
    /// Call it via `libloading` using the `{fn_name}_tl` exported symbol.
    NativeFunction(Arc<NativeFnRef>),
    /// 外部のメモリを指す値 `Ptr[T]`（ffi_value_exchange_plan.md 3-2・D-3）。中身は `value/ptr.rs`。
    /// ⚠ コピーは共有する（`deep_clone` も `Arc` を共有）。解放は最後の参照がなくなったときに 1 回だけ。
    /// ⚠ 等値・ハッシュは同一性（同じ `PtrHandle` か）。アドレスでは比べない（アドレスを見せない・D-3）。
    // ⚠ 作るのはフェーズ 4 のブリッジ（4-3 の生のポインタ・4-5 の `PtrProtocol`）。それまでは単体テストだけが作る。
    #[allow(dead_code)]
    Ptr(Arc<super::PtrHandle>),
    /// スライス値: `obj[begin:end:step]` または `slice(begin, end, step)` で生成される。
    /// begin/end は Optional[Index]、step は Optional[int]。
    Slice(Rc<SliceValue>),
    /// AsyncManager インスタンス。`AsyncManager(num_thread=N)` で生成される。
    AsyncManager(Rc<RefCell<async_mgr::AsyncManagerData>>),
    /// Async 列挙型の値 (Async.Waiting / Async.Running / Async.Done)。
    AsyncStatusVal(async_mgr::AsyncStatus),
    /// `Signal[T]()` で生成される Arrow ネイティブのイベントソース。
    /// `.emit(val)` で全ハンドラを同期呼び出し、`.emit_async(val)` でキューに積む。
    Signal(Rc<RefCell<crate::interpreter::event_loop::SignalData>>),
    /// EventLoop シングルトン。`EventLoop.run()` / `EventLoop.post(fn)` で利用する。
    EventLoop(Rc<RefCell<crate::interpreter::event_loop::EventLoopData>>),
    /// import[cs-dll] で生成される C# オブジェクトのハンドル。
    CsObject(Rc<CsObjectData>),
    /// import[js-proc] で生成される JavaScript モジュール関数のランタイム表現。
    /// 呼び出し時に js_proc_runtime 経由で Node.js ブリッジに IPC 送信する。
    /// フィールドは `Box` 化して `size_of::<Value>()` を縮める（§7.4）。稀な値なので
    /// clone の深いコピー（Box::clone = 中身複製）コストは支配的でない。
    JsProcFn(Box<JsProcData>),
    /// `Result[T, E]` 値。`Ok(value)` または `Err(error)` で生成される。
    /// `ok: true` → Ok 側の値、`ok: false` → Err 側の値。
    ResultVal { ok: bool, inner: Box<Value> },
}

/// よく出る種類は呼び出し元にその場で書き、ほかは 1 つの関数で複製する（speed_plan.md 2-27）。
/// ⚠ 以前は `derive` の `clone`（呼び出し 1 回で、結果をメモリ経由で返す）だった。呼ぶ側はそれを 16 バイトずつ読み直して写すので、
///   書いた直後の値を待つ（store forwarding の失敗）。
impl Clone for Value {
    #[inline]
    fn clone(&self) -> Value {
        match self {
            Value::Int(n) => Value::Int(*n),
            Value::Float(f) => Value::Float(*f),
            Value::Bool(b) => Value::Bool(*b),
            Value::None => Value::None,
            Value::Str(s) => Value::Str(s.clone()),
            Value::Instance(i) => Value::Instance(i.clone()),
            Value::List(l) => Value::List(l.clone()),
            other => other.clone_other(),
        }
    }
}

impl Value {
    /// [`Value::clone`] の、その場で書かない種類（どの種類でも複製できる）。
    #[inline(never)]
    pub(crate) fn clone_other(&self) -> Value {
        match self {
            Value::Int(n) => Value::Int(*n),
            Value::Float(f) => Value::Float(*f),
            Value::Bool(b) => Value::Bool(*b),
            Value::None => Value::None,
            Value::Str(s) => Value::Str(s.clone()),
            Value::Instance(i) => Value::Instance(i.clone()),
            Value::List(l) => Value::List(l.clone()),
            Value::UInt(x0) => Value::UInt(x0.clone()),
            Value::Complex(x0, x1) => Value::Complex(x0.clone(), x1.clone()),
            Value::Bytes(x0) => Value::Bytes(x0.clone()),
            Value::Undefined => Value::Undefined,
            Value::Code(x0) => Value::Code(x0.clone()),
            Value::Meta(x0) => Value::Meta(x0.clone()),
            Value::FrozenList { state, layout } => Value::FrozenList { state: state.clone(), layout: layout.clone() },
            Value::Function(x0) => Value::Function(x0.clone()),
            Value::OverloadedFn(x0) => Value::OverloadedFn(x0.clone()),
            Value::Class(x0) => Value::Class(x0.clone()),
            Value::Type(x0) => Value::Type(x0.clone()),
            Value::Trait(x0) => Value::Trait(x0.clone()),
            Value::Protocol(x0) => Value::Protocol(x0.clone()),
            Value::TemplateFn(x0) => Value::TemplateFn(x0.clone()),
            Value::TemplateClass(x0) => Value::TemplateClass(x0.clone()),
            Value::GeneratorFn(x0) => Value::GeneratorFn(x0.clone()),
            Value::TemplateGenFn(x0) => Value::TemplateGenFn(x0.clone()),
            Value::Generator(x0) => Value::Generator(x0.clone()),
            Value::Dict(x0) => Value::Dict(x0.clone()),
            Value::Tuple(x0) => Value::Tuple(x0.clone()),
            Value::Set(x0) => Value::Set(x0.clone()),
            Value::FrozenSet(x0) => Value::FrozenSet(x0.clone()),
            Value::Namespace(x0) => Value::Namespace(x0.clone()),
            Value::PyObject(x0) => Value::PyObject(x0.clone()),
            Value::FileObject(x0) => Value::FileObject(x0.clone()),
            Value::NativeFunction(x0) => Value::NativeFunction(x0.clone()),
            Value::Ptr(x0) => Value::Ptr(x0.clone()),
            Value::Slice(x0) => Value::Slice(x0.clone()),
            Value::AsyncManager(x0) => Value::AsyncManager(x0.clone()),
            Value::AsyncStatusVal(x0) => Value::AsyncStatusVal(x0.clone()),
            Value::Signal(x0) => Value::Signal(x0.clone()),
            Value::EventLoop(x0) => Value::EventLoop(x0.clone()),
            Value::CsObject(x0) => Value::CsObject(x0.clone()),
            Value::JsProcFn(x0) => Value::JsProcFn(x0.clone()),
            Value::ResultVal { ok, inner } => Value::ResultVal { ok: ok.clone(), inner: inner.clone() },
        }
    }
}



/// `Value::JsProcFn` の中身（`Box` 化して `Value` サイズを縮小; §7.4）。
#[derive(Debug, Clone)]
pub struct JsProcData {
    /// ブリッジスクリプトのパス（ブリッジレジストリのキー）。
    pub bridge_key: String,
    /// JS モジュール名（スラッシュ区切り、ブリッジに渡す）。
    pub module_name: String,
    /// 呼び出す関数名。
    pub fn_name: String,
}

/// import[cs-dll] / import[cs-proc] ブリッジが管理する C# オブジェクトのランタイム表現。
#[derive(Debug, Clone)]
pub struct CsObjectData {
    pub class_name: String,
    pub handle: i64,
    /// NativeAOT DLL パス (cs-dll) または proc exe パス (cs-proc)。
    pub bridge_path: std::path::PathBuf,
    /// 元の ClassValue stub（return type 解決に使用）。
    pub class: Rc<ClassValue>,
    /// true = cs-proc (IPC サブプロセス), false = cs-dll (DLL 直接呼び出し)
    pub is_proc: bool,
}


// ---------------------------------------------------------------------------
// deep_clone helpers (used when capturing the environment for async tasks)
// ---------------------------------------------------------------------------

/// 入れ子の関数の組（`FnGroup`）を、スレッドへ送るために複製する（name_scope_plan.md の 3-3）。
/// メンバーは組を持たない写しなので、複製は有限で終わる。
fn deep_clone_group(g: &Rc<super::FnGroup>) -> Rc<super::FnGroup> {
    use super::GroupMember as M;
    let members = g
        .members
        .iter()
        .map(|m| match m {
            M::Fn(f) => match Value::Function(f.clone()).deep_clone() {
                Value::Function(f) => M::Fn(f),
                _ => unreachable!("deep_clone keeps the variant"),
            },
            M::Gen(f) => match Value::GeneratorFn(f.clone()).deep_clone() {
                Value::GeneratorFn(f) => M::Gen(f),
                _ => unreachable!("deep_clone keeps the variant"),
            },
        })
        .collect();
    Rc::new(super::FnGroup { members })
}

/// Deep-clone a CapturedVar environment map so no Rc is shared across threads.
pub fn deep_clone_captured_env(
    env: &HashMap<String, CapturedVar>,
) -> HashMap<String, CapturedVar> {
    env.iter()
        .map(|(k, v)| {
            let cloned = match v {
                CapturedVar::Immutable(val) => CapturedVar::Immutable(val.deep_clone()),
                CapturedVar::Mutable(cell) => {
                    CapturedVar::Mutable(Rc::new(RefCell::new(cell.borrow().deep_clone())))
                }
                // 印は値を持たない（name_scope_plan.md の 3-3）。組は関数の値の側で複製する（`deep_clone_group`）。
                CapturedVar::SelfFn => CapturedVar::SelfFn,
                CapturedVar::Sibling(j) => CapturedVar::Sibling(*j),
            };
            (k.clone(), cloned)
        })
        .collect()
}


impl Value {
    /// 文字列値を作る。`&str` / `String` / `SharedText` のいずれからでも書ける（#15）。
    ///
    /// `SharedText` を渡した場合は移すだけで**確保しない**ので、
    /// 既にある文字列値を使い回す経路（属性名・辞書キー・リテラル）はこれを通すこと。
    #[inline]
    pub fn str(s: impl Into<SharedText>) -> Value {
        Value::Str(s.into())
    }

    /// 1 文字の文字列の値。ASCII の 1 文字は作り置きを使い回す（CPython と同じ・speed_plan.md 2-17）。文字列の反復・添字の読み・
    /// `list(s)` などが使う。⚠ 以前は 1 文字ごとに新しい文字列を確保し、文字列の反復の 8 割が確保だった。
    #[inline]
    pub fn char_str(c: char) -> Value {
        Value::Str(Self::char_rc(c))
    }

    /// [`Self::char_str`] の文字列そのもの。
    #[inline]
    pub fn char_rc(c: char) -> SharedText {
        thread_local! {
            static ASCII: [SharedText; 128] = std::array::from_fn(|b| SharedText::from((b as u8 as char).to_string()));
        }
        if c.is_ascii() {
            ASCII.with(|t| t[c as usize].clone())
        } else {
            SharedText::from(c.encode_utf8(&mut [0; 4]) as &str)
        }
    }

    /// バイト列の値を作る（3-1）。
    pub fn bytes(b: impl Into<Rc<[u8]>>) -> Value {
        Value::Bytes(b.into())
    }

    /// Create a fully independent deep copy with no shared Rc pointers.
    /// Used before sending values across thread boundaries for async tasks.
    pub fn deep_clone(&self) -> Value {
        match self {
            Value::Int(n) => Value::Int(*n),
            Value::UInt(n) => Value::UInt(*n),
            Value::Float(f) => Value::Float(*f),
            Value::Complex(re, im) => Value::Complex(*re, *im),
            // Rc の参照カウントは非アトミック。スレッド間送出では共有せず必ず複製する（#15）。
            Value::Str(s) => Value::Str(SharedText::from(&**s)),
            // ⚠ `str` と同じく独立したバッファにする（下の `other => other.clone()` だと `Rc` を共有したまま送る）
            Value::Bytes(b) => Value::Bytes(Rc::from(&**b)),
            Value::Bool(b) => Value::Bool(*b),
            Value::None => Value::None,
            Value::Undefined => Value::Undefined,
            Value::List(rc) => {
                let v = rc.borrow().iter().map(|x| x.deep_clone()).collect();
                Value::List(crate::interpreter::ListRef::new(v))
            }
            Value::FrozenList { state, layout } => {
                let old = state.borrow();
                Value::FrozenList {
                    state: Rc::new(RefCell::new(FlatListData {
                        data: old.data.clone(),
                        len: old.len,
                        allocated_size: old.allocated_size,
                    })),
                    layout: Rc::new(FlatLayout {
                        class_name: layout.class_name.clone(),
                        fields: layout.fields.clone(),
                        stride: layout.stride,
                        class: Rc::new(layout.class.deep_clone()),
                    }),
                }
            }
            Value::Set(rc) => {
                let v = rc.borrow().iter().map(|x| x.deep_clone()).collect();
                Value::Set(Rc::new(RefCell::new(v)))
            }
            Value::FrozenSet(items) => Value::FrozenSet(Rc::new(items.iter().map(|x| x.deep_clone()).collect())),
            Value::Dict(rc) => {
                // ⚠ `deep_clone` は関数等の `Rc` を作り直すので**ハッシュを取り直す**必要が
                //    ある（`dict_copy_with` の doc を参照）。
                let d = crate::interpreter::Interpreter::dict_copy_with(
                    &rc.borrow(),
                    |v| v.deep_clone(),
                );
                Value::Dict(crate::interpreter::DictRef::new(d))
            }
            Value::Tuple(rc) => {
                let vals = rc.all_values().iter().map(|x| x.deep_clone()).collect();
                Value::Tuple(Rc::new(TupleData::new(vals)))
            }
            Value::Slice(s) => Value::Slice(Rc::new(SliceValue {
                begin: s.begin.as_ref().map(|v| v.deep_clone()),
                end: s.end.as_ref().map(|v| v.deep_clone()),
                step: s.step.as_ref().map(|v| v.deep_clone()),
            })),
            Value::Instance(rc) => {
                let b = rc.borrow();
                let boxed_fields: crate::interpreter::value::FieldSlots = b
                    .boxed_fields
                    .iter()
                    .map(|slot| slot.as_ref().map(|(v, m)| (v.deep_clone(), *m)))
                    .collect();
                // raw ブロックは POD なので clone = memcpy（class_id/flags/raw フィールドすべて保持）
                Value::Instance(InstRef::new(InstanceData {
                    raw: b.raw.clone(),
                    class: Rc::new(b.class.deep_clone()),
                    boxed_fields,
                }))
            }
            Value::Function(rc) => Value::Function(Rc::new(FnValue {
                native: Default::default(),
                capture_plan: Default::default(),
                globals: rc.globals,
                owner_class: rc.owner_class.as_ref().map(|c| Rc::new(c.deep_clone())),
                name: rc.name.clone(),
                params: crate::template_subst::unshare_params(&rc.params),
                // ⚠ **`Rc` を clone してはいけない**（#45）。`Rc<[Stmt]>` の参照カウントは
                // 非アトミックなので、スレッドへ送る複製で共有すると親と競合する（#15）。
                // 中身を複製して**独立した Rc** を作る。
                body: std::rc::Rc::from(crate::template_subst::unshare_stmts(&rc.body)),
                captured_env: deep_clone_captured_env(&rc.captured_env),
            return_type: None,
            // ⚠ スレッドへ送る複製では定義サイトの `Rc` を持ち出さない（#15/#30）。
            vm_chunk: None,
            // 束縛メソッド（タスク 1-8）は受け手もメソッドの実体も複製する。
            bound: rc.bound.as_ref().map(|b| {
                use super::BoundTarget as T;
                let clone_all = |ms: &Vec<Rc<super::FnValue>>| -> Vec<Rc<super::FnValue>> {
                    ms.iter()
                        .map(|m| match Value::Function(m.clone()).deep_clone() {
                            Value::Function(f) => f,
                            _ => unreachable!("deep_clone keeps the variant"),
                        })
                        .collect()
                };
                let target = match &b.target {
                    T::Methods(ms) => T::Methods(clone_all(ms)),
                    T::Gen(g) => match Value::GeneratorFn(g.clone()).deep_clone() {
                        Value::GeneratorFn(f) => T::Gen(f),
                        _ => unreachable!("deep_clone keeps the variant"),
                    },
                    T::Builtin(n) => T::Builtin(n.clone()),
                };
                Rc::new(super::BoundMethod { receiver: b.receiver.deep_clone(), target })
            }),
            // ⚠ `Rc<str>` も共有しない（作り直す）。
            qualname: rc.qualname.as_deref().map(Rc::from),
                // 組も複製する（相手を組から作るので、捨てると呼べなくなる・3-3）。
                group: rc.group.as_ref().map(deep_clone_group),
            })),
            Value::OverloadedFn(fns) => Value::OverloadedFn(
                fns.iter()
                    .map(|rc| {
                        Rc::new(FnValue {
                            native: Default::default(),
                            capture_plan: Default::default(),
                            globals: rc.globals,
                            owner_class: rc.owner_class.as_ref().map(|c| Rc::new(c.deep_clone())),
                            name: rc.name.clone(),
                            params: crate::template_subst::unshare_params(&rc.params),
                            // ⚠ **`Rc` を clone してはいけない**（#45/#15）。上と同じ理由。
                            body: std::rc::Rc::from(crate::template_subst::unshare_stmts(&rc.body)),
                            captured_env: deep_clone_captured_env(&rc.captured_env),
                            return_type: rc.return_type.clone(),
                            // ⚠ スレッドへ送る複製では定義サイトの `Rc` を持ち出さない（#15/#30）。
                            vm_chunk: None,
                            bound: None,
                            qualname: rc.qualname.as_deref().map(Rc::from),
                            group: None,
                        })
                    })
                    .collect(),
            ),
            Value::GeneratorFn(rc) => Value::GeneratorFn(Rc::new(GeneratorFnValue {
                globals: rc.globals,
                owner_class: rc.owner_class.as_ref().map(|c| Rc::new(c.deep_clone())),
                name: rc.name.clone(),
                params: crate::template_subst::unshare_params(&rc.params),
                body: crate::template_subst::unshare_stmts(&rc.body),
                captured_env: deep_clone_captured_env(&rc.captured_env),
                qualname: rc.qualname.as_deref().map(Rc::from),
                group: rc.group.as_ref().map(deep_clone_group),
            })),
            Value::Generator(rc) => {
                let b = rc.borrow();
                let vals = b.values.iter().map(|v| v.deep_clone()).collect();
                // ⚠⚠ **中断中の本体は複製できない**（bug_fix.md B13）。実行中のフレームには
                //    意味のある複製が無い（CPython も generator の deepcopy を拒否する）。
                //    `deep_clone` はエラーを返せないので**印だけ付けて最初の取り出しで落とす**。
                //    印が無いと「黙って枯渇したジェネレータ」になり 🔴 サイレントに空を返す。
                //    CPython の反復子（2-4）も同じ（取り出し途中の生成器は写せない）。`enumerate` / `zip`（3-7）も、元の反復子と
                //    位置を共有しているので同じ。
                let poisoned = b.producer.is_some() || b.py_iter.is_some() || b.pairs.is_some();
                Value::Generator(Rc::new(RefCell::new(GeneratorState {
                    values: vals,
                    index: b.index,
                    producer: None,
                    running: false,
                    poisoned,
                    py_iter: None,
                    py_check: None,
                    pairs: None,
                })))
            }
            Value::Class(rc) => Value::Class(Rc::new(rc.deep_clone())),
            Value::Namespace(rc) => {
                let members = rc
                    .members
                    .iter()
                    .map(|(k, v)| (k.clone(), v.deep_clone()))
                    .collect();
                Value::Namespace(Rc::new(NamespaceData {
                    name: rc.name.clone(),
                    members,
                    // ⚠ 名前の集合は複製する（`Rc` をスレッドへ持ち出さない・#15）。大域の添字は
                    //   ワーカーでも同じ（`install_task_globals`）。
                    live: rc.live.as_ref().map(|l| match l {
                        NsLive::Globals(g, names) => NsLive::Globals(*g, Rc::new((**names).clone())),
                        // CPython のモジュールは写さない（同じモジュールを指す参照をもう 1 つ持つ・D-5）
                        #[allow(unreachable_code)]
                        NsLive::Python(h) => NsLive::Python(h.clone()),
                    }),
                }))
            }
            // TemplateFn / TemplateClass / TemplateGenFn contain only Clone data (no RefCell)
            // ⚠ テンプレートも `Rc` を別に作る（7-19。以前は `rc.clone()` で共有したまま送っていた）
            Value::TemplateFn(rc) => Value::TemplateFn(Rc::new(TemplateFnValue {
                name: rc.name.clone(),
                template_params: rc.template_params.clone(),
            })),
            Value::TemplateClass(rc) => Value::TemplateClass(Rc::new(TemplateClassValue {
                name: rc.name.clone(),
                template_params: rc.template_params.clone(),
                module_name: rc.module_name.as_deref().map(Rc::from),
            })),
            Value::TemplateGenFn(rc) => Value::TemplateGenFn(Rc::new(TemplateGenFnValue {
                name: rc.name.clone(),
                template_params: rc.template_params.clone(),
            })),
            // Arc-wrapped types: atomic refcount, safe to share across threads
            // CPython の参照を 1 つ増やす（D-5。GIL が無ければ待ち行列へ・`py_interop`）
            // ⚠ 評価コアと拡張（`native` 無効）では `PyObjHandle` が構築できない型なので、この腕は届かない（警告を黙らせる）
            #[allow(unreachable_code)]
            Value::PyObject(h) => Value::PyObject(h.clone()),
            Value::NativeFunction(arc) => Value::NativeFunction(Arc::clone(arc)),
            // ⚠ 共有する（コピーは同じメモリを指し、解放は最後の参照で 1 回・3-2）
            Value::Ptr(arc) => Value::Ptr(Arc::clone(arc)),
            // C# のオブジェクトは同じハンドル（ブリッジの表はプロセスで 1 つ・6-2）。`Rc` は別に作る
            // ⚠ 以前は下の `other => other.clone()` に落ち、`Rc`（とスタブのクラス）を共有したままワーカーへ送っていた
            Value::CsObject(o) => Value::CsObject(Rc::new(CsObjectData {
                class_name: o.class_name.clone(),
                handle: o.handle,
                bridge_path: o.bridge_path.clone(),
                class: Rc::new(o.class.deep_clone()),
                is_proc: o.is_proc,
            })),
            Value::ResultVal { ok, inner } => Value::ResultVal {
                ok: *ok,
                inner: Box::new(inner.deep_clone()),
            },
            // ⚠⚠ ここから下は 7-19 で `other => other.clone()` を外して並べた（`Value` に種類を足したら、ここで
            //   送り方を決めさせる）。以前は下の `Rc` を持つ種類が `Rc` を共有したままワーカーへ送られていた。
            Value::Type(s) => Value::Type(s.clone()),
            Value::Trait(s) => Value::Trait(s.clone()),
            Value::Protocol(s) => Value::Protocol(s.clone()),
            Value::AsyncStatusVal(s) => Value::AsyncStatusVal(s.clone()),
            Value::JsProcFn(d) => Value::JsProcFn(d.clone()),
            // 中の AST（文字列リテラルの箱など）も作り直す（`template_subst::unshare_stmts`・7-21）
            Value::Code(rc) => Value::Code(Rc::new(crate::template_subst::unshare_code(rc))),
            Value::Meta(rc) => Value::Meta(Rc::new(MetaValue {
                decl: Rc::new(crate::template_subst::unshare_stmt(&rc.decl)),
                ..(**rc).clone()
            })),
            // スレッドに縛られる値（ファイル・`AsyncManager`・`Signal`・`EventLoop`）は、中身を運べないので切り離した
            // 複製にする。タスクの中で使うとエラー（`async_mgr::ensure_attached`）。`EventLoop` はワーカーが自分の
            // ものに差し替える（`async_mgr::run_task`）
            Value::FileObject(rc) => Value::FileObject(Rc::new(RefCell::new(rc.borrow().detached_copy()))),
            Value::AsyncManager(rc) => Value::AsyncManager(Rc::new(RefCell::new(rc.borrow().detached_copy()))),
            Value::Signal(_) => Value::Signal(Rc::new(RefCell::new(
                crate::interpreter::event_loop::SignalData::detached(),
            ))),
            Value::EventLoop(_) => Value::EventLoop(Rc::new(RefCell::new(
                crate::interpreter::event_loop::EventLoopData::detached(),
            ))),
        }
    }
}


// ---------------------------------------------------------------------------
// Control-flow signals
// ---------------------------------------------------------------------------

/// ツリーウォーク（`exec()`）が返す制御フロー信号。
///
/// ⚠ **#33 でほぼ退化した**。`Break`/`Continue`/`Return`/`BlockReturn`/`BlockYield` は
/// すべて削除済みで、制御フローは**バイトコード VM がジャンプで表現する**。
/// ツリーウォークが実行するのは定義文だけ（#10-d）なので、実際に流れるのは
/// `Normal`（定義文の完了）と `Raise`（`exec_raise` の 1 箇所）の 2 つだけ。
/// （`Return` は #51 で削除 — 構築も match も 0 件だった。）
#[derive(Debug)]
pub enum ExecResult {
    /// 通常終了。次の文へ制御を移す。
    Normal,
    /// コールスタックを遡って伝播中の言語レベル例外。`try/except` で捕捉される。
    Raise(RaisedError),
}

#[cfg(test)]
mod size_tests;
