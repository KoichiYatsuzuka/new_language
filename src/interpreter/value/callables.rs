// value/callables.rs — 関数・クラス・インスタンス値型: CapturedVar / FnValue / Generator/Template 各種 / ClassValue(+impl)。

use {
    std::cell::RefCell, std::collections::HashMap, std::rc::Rc,
    crate::ast::{Accessibility, Param, Stmt},
};
use super::*;
use crate::init_moves::InitMoves;


// ---------------------------------------------------------------------------
// Closure support
// ---------------------------------------------------------------------------

/// クロージャがキャプチャした変数の表現。
///
/// - `Immutable(Value)`: 不変変数のディープコピー（定義時点の値を保持）
/// - `Mutable(Rc<RefCell<Value>>)`: 可変変数の共有セル（外側スコープと読み書きを共有）
#[derive(Debug, Clone)]
pub enum CapturedVar {
    /// 不変変数: 定義時点の値をディープコピーして保持する
    Immutable(Value),
    /// 可変変数: 外側スコープと同じセルを共有する
    Mutable(Rc<RefCell<Value>>),
    /// **自分の名前**（入れ子の関数の自己再帰・name_scope_plan.md の 3-3）。値は持たず、呼び出すときに
    /// 呼ばれている関数そのもの（`Rc`）を枠へ書く（`bind_captures`）。
    /// ⚠ 自分の値を `Immutable` で持つと `FnValue → captured_env → FnValue` の循環になり、解放されない。
    SelfFn,
    /// **組の相手**（続けて定義した入れ子の関数の相互再帰・3-3）。`FnValue::group` の何番目か。
    /// 呼び出すときに組から相手の関数の値を作って枠へ書く（[`FnGroup::member_value`]）。
    Sibling(usize),
}

/// 続けて定義した入れ子の `fn` / `gen` の**組**（name_scope_plan.md のフェーズ 3）。
///
/// メンバーの関数の値（`FnValue::group` が `Some`）が `Rc` で持つ。ここに入れるのは**組を持たない写し**
/// （`group: None`）なので、組 → コピー → 組 の循環にならない。相手の名前は呼び出すときに写しから
/// 組つきの関数の値を作って渡す（相互再帰のときだけの費用）。
#[derive(Debug)]
pub struct FnGroup {
    pub members: Vec<GroupMember>,
}

impl FnGroup {
    /// 続けて定義した関数の値 `members` の組（組を持たない写しを入れる）。関数の値でないもの（多重定義に合成されたもの）があれば `None`。
    pub fn of<'v>(members: impl Iterator<Item = &'v Value>) -> Option<Rc<FnGroup>> {
        let members = members
            .map(|v| match v {
                Value::Function(f) => Some(GroupMember::Fn(Rc::new((**f).clone()))),
                Value::GeneratorFn(g) => Some(GroupMember::Gen(Rc::new((**g).clone()))),
                _ => None,
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Rc::new(FnGroup { members }))
    }

    /// 組のメンバーの値 `v` に組を持たせる。
    pub fn join(self: &Rc<Self>, v: &mut Value) {
        match v {
            Value::Function(f) => crate::interpreter::PtRef::make_mut(f).group = Some(self.clone()),
            Value::GeneratorFn(g) => crate::interpreter::PtRef::make_mut(g).group = Some(self.clone()),
            _ => {}
        }
    }
}

impl Value {
    /// 作ったばかりの入れ子の関数の値の `captured_env` に、自分・組の相手のフラグを足す（name_scope_plan.md の 3-3）。
    ///
    /// ⚠ 作ったばかりで他に持ち主がいない（`Rc::get_mut` が通る）。同じ名前の関数と合成されて多重定義
    ///   （`OverloadedFn`）になった値には足さない（組の相手・自己再帰は今までどおり見えない）。
    pub(crate) fn add_capture_markers(&mut self, markers: Vec<(String, CapturedVar)>) {
        if markers.is_empty() {
            return;
        }
        let env = match self {
            Value::Function(rc) => crate::interpreter::PtRef::get_mut(rc).map(|f| &mut f.captured_env),
            Value::GeneratorFn(rc) => crate::interpreter::PtRef::get_mut(rc).map(|g| &mut g.captured_env),
            _ => None,
        };
        if let Some(env) = env {
            env.extend(markers);
        }
    }
}

/// Rust で書いた本体。引数は、宣言（`FnValue::params`）どおりに束縛した値（`self` を含む）。
pub type RustBody = fn(&mut crate::interpreter::Interpreter, Vec<Value>) -> Result<Value, String>;

/// VM を使わない本体: 機械語（full_compile_plan.md 5-5）か、組み込みのクラスのメソッドの Rust の関数（6-1）。
#[derive(Debug, Clone)]
pub struct NativeClosure {
    /// Rust で書いた本体。`Some` なら `entry` と `captures` は使わない
    pub rust: Option<RustBody>,
    /// 入口（`fn` は `native_api::TlEntry`、`gen` は `native_api::gen_frames` の `GenEntry`）。引数は宣言の順の仮引数と、その後ろに `captures`
    pub entry: usize,
    /// 仮引数の後ろに渡す、捕まえた名前（`captured_env` から引く）
    pub captures: Vec<String>,
}

impl NativeClosure {
    /// 機械語の入口 `entry` の本体。
    pub(crate) fn machine(entry: usize, captures: Vec<String>) -> NativeClosure {
        NativeClosure { rust: None, entry, captures }
    }

    /// Rust の関数 `body` の本体。
    pub(crate) fn rust(body: RustBody) -> NativeClosure {
        NativeClosure { rust: Some(body), entry: 0, captures: Vec::new() }
    }
}

/// 組のメンバー（組を持たないコピー）。
#[derive(Debug)]
pub enum GroupMember {
    Fn(Rc<FnValue>),
    Gen(Rc<GeneratorFnValue>),
}

impl FnGroup {
    /// `j` 番目のメンバーの、組つきの関数の値。
    pub fn member_value(self: &Rc<Self>, j: usize) -> Value {
        match &self.members[j] {
            GroupMember::Fn(f) => Value::Function(crate::interpreter::PtRef::new(Rc::new(FnValue { native: Default::default(), group: Some(self.clone()), ..(**f).clone() }))),
            GroupMember::Gen(g) => {
                Value::GeneratorFn(crate::interpreter::PtRef::new(Rc::new(GeneratorFnValue { group: Some(self.clone()), ..(**g).clone() })))
            }
        }
    }
}


// ---------------------------------------------------------------------------
// Function / Class / Instance value types
// ---------------------------------------------------------------------------

/// ジェネレータ関数の定義（`gen` キーワードで宣言）。
/// 呼び出すと `Value::Generator` を返す。
///
/// - `name`: ジェネレータ関数名（`__repr__` 等の表示に使用）
/// - `params`: 仮引数リスト
/// - `body`: 関数本体の文リスト（`yield` 文を含む）
/// - `captured_env`: キャプチャした外側スコープ変数のマップ
#[derive(Debug, Clone)]
pub struct GeneratorFnValue {
    pub name: String,
    pub params: Vec<Param>,
    pub body: Vec<Stmt>,
    pub captured_env: HashMap<String, CapturedVar>,
    /// 定義したモジュールの大域（`Interpreter::global_scopes` の添字・0 がメイン）。
    /// 本体は**この大域で**名前を引く（[`FnValue::globals`] と同じ）。
    pub globals: u32,
    /// 定義したときに走っていたクラス（[`FnValue::owner_class`] と同じ）。
    pub owner_class: Option<Rc<ClassValue>>,
    /// `__qualname__`（[`FnValue::qualname`] と同じ）。
    pub qualname: Option<Rc<str>>,
    /// 続けて定義した入れ子の関数の組（[`FnValue::group`] と同じ・name_scope_plan.md の 3-3）。
    pub group: Option<Rc<FnGroup>>,
    /// 機械語の本体（[`FnValue::closure`] と同じ。入口は `native_api::gen_frames` が呼ぶ）。`None` なら VM が走らせる
    pub closure: Option<Rc<NativeClosure>>,
}


/// テンプレートジェネレータ関数（`gen f[T](...)`）の実行時の値。
///
/// ⚠ 本体は持たない。具体化は展開時に作り（D36・タスク 2-16）、定義された時点で
///   `(このテンプレート, 型引数)` の組で登録される（`register_mono_instance`）。
///   この値はその組の鍵と、制約の検査（`check_template_constraints`）に使うだけ。
#[derive(Debug)]
pub struct TemplateGenFnValue {
    pub id: TemplateId,
    pub name: String,
    pub template_params: Vec<crate::ast::TemplateParam>,
}


/// 中断しているジェネレータ本体（bug_fix.md B13）。
pub struct GenProducer {
    /// ジェネレータ関数名。トレースバックと**デバッガの呼び出し深さ**に使う。
    pub(crate) name: String,
    pub(crate) body: GenBody,
    /// メソッドのときの所属クラス（再開のたび入口のクラスの文脈〔`Interpreter::enter_class`〕を張り直す）。
    pub(crate) self_class: Option<std::rc::Rc<super::ClassValue>>,
    /// 定義したモジュールの大域（再開のたびに張り直す・[`FnValue::globals`]）。
    pub(crate) globals: u32,
    /// 生きているジェネレータの表（`Interpreter::live_generators`）の行（終了時に `finally` を走らせる）。本体を捨てると空になる。
    // 読まない（捨てるときに `GenLink` の `Drop` が行を消す）
    #[allow(dead_code)]
    pub(crate) link: GenLink,
}

/// 生きているジェネレータの表（`Interpreter::live_generators`）の 1 行と本体を結ぶフラグ（object_memory_plan.md 2-10 の ⅳ）。
/// 行はブロックのポインタ（[`super::GenRef::addr`]）を持ち、本体（[`GenProducer`]）を捨てると 0 にする。
///
/// ⚠ 以前は表が `Weak<RefCell<GeneratorState>>` を持っていた。ジェネレータの状態をフラグを持てる参照（`GenRef`・弱い参照なし）に
///   したので、本体の側から行を消す形にした。ほかのスレッドで最後の参照を捨てた（中身を残した・`CollKind::may_drop_here`）
///   ジェネレータは行が残り、持ち主のスレッドが終了時に閉じる。
///
/// 例: `let link = Rc::new(Cell::new(0)); let p = GenProducer { link: GenLink(link.clone()), .. };`
pub(crate) struct GenLink(pub(crate) std::rc::Rc<std::cell::Cell<usize>>);

impl Drop for GenLink {
    /// 表の行を空にする（本体を捨てた）。
    fn drop(&mut self) {
        self.0.set(0);
    }
}

/// 中断している本体の持ち方。
pub(crate) enum GenBody {
    /// ⚠⚠ **共有スタックは使えない**。中断中もオペランドスタックを保持するので、`buf` を自前で持つ（CPython が `gi_iframe` に記憶域を持つ
    /// のと同じ理由）。
    #[cfg(feature = "vm")]
    Vm {
        chunk: std::rc::Rc<crate::vm::Chunk>,
        /// **自前の** ローカル＋オペランドスタック。
        buf: Vec<Value>,
        /// 再開位置・例外ハンドラ・セル表。
        frame: crate::vm::run::Frame,
    },
    /// 機械語の本体（full_compile_plan.md 5-7）
    #[cfg(feature = "native")]
    Native(crate::interpreter::native_api::gen_frames::NativeGen),
}

// ⚠ `Chunk` は `Debug` を実装しないので手書きする。
impl std::fmt::Debug for GenProducer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GenProducer").field("name", &self.name).finish()
    }
}

/// インスタンス化済みジェネレータオブジェクトの実行時状態。
///
/// 実態は「**既に手元にある値の列** ＋ **追加を生成する関数**」（B13）。
///
/// - `values` / `index`: 実体化済みの値。`range` / `zip` / list のイテレータ等はこれだけ使う。
/// - `producer`: 中断可能な本体。`None` なら実体化済み。
///
/// ⚠ 取り出し済みの値は**保持しない**（一度限り・メモリ一定）。
#[derive(Debug)]
pub struct GeneratorState {
    pub values: Vec<Value>,
    pub index: usize,
    /// 中断可能な本体。**枝が尽きたら `None`**（枟渇をこれで表す）。
    pub(crate) producer: Option<Box<GenProducer>>,
    /// 本体を実行中か。
    ///
    /// ⚠⚠ `producer` を `take()` してから走らせる（借用を握ったまま再開すると
    /// `RefCell already mutably borrowed` で**プロセスごと落ちる**）ので、
    /// 「取り出し中」と「枟渇」を `producer` だけでは区別できない。
    /// このフラグで再入を弾く（CPython の `generator already executing` 相当）。
    pub(crate) running: bool,
    /// **複製できなかった**中断中ジェネレータの複製か（bug_fix.md B13）。
    ///
    /// ⚠⚠ 実行中のフレームは複製できない（CPython も `deepcopy` を拒否する）。
    /// `deep_clone`（`async` 提出時の深いコピー等）は `Value` を返すだけでエラーを返せないので、
    /// **フラグを付けておいて最初の取り出しで落とす**。フラグが無いと「黙って枯渇したジェネレータ」に
    /// なり、🔴 サイレントに空の結果を返す。
    pub(crate) poisoned: bool,
    /// CPython の反復子（`for x in <CPython のオブジェクト>`・pandas_import_plan.md 2-4）。取り出すたびに `PyIter_Next` で
    /// 1 つ取る（CPython の `for` と同じ）。**尽きたら `None`**（参照を離す）。
    /// ⚠ 以前は回す前に全部を取り出していた（無限の生成器が終わらない・副作用の順が CPython と違う）。
    pub(crate) py_iter: Option<PyObjHandle>,
    /// `py_iter` から取り出した要素を照合する宣言の型（`for x in pl`・`pl: py_list[int]`・pandas_import_plan.md の 2-12）。
    /// 型検査が回す式に載せた型（注釈の `py_iters`）を、反復子を作るときに付ける（`Interpreter::make_for_iterator_checked`）。
    pub(crate) py_check: Option<Rc<crate::type_check::InferredType>>,
    /// 2 つの値の組を 1 つずつ作る反復子（`enumerate`・2 つの列の `zip`・`for k, v in d.items()`・speed_plan.md 3-7）。
    /// **尽きたら `None`**。
    /// 進めるのは `Interpreter::gen_next_pair` だけ（進めている間は取り出してあり、`running` が真）。
    pub(crate) pairs: Option<Box<PairSource>>,
    /// 取り出すたびに関数を呼ぶなどして 1 つずつ作る組み込みの反復子（`map` / `filter` / `iter(f, sentinel)` / 3 つ以上の `zip` / ファイルの行・
    /// full_compile_plan.md 6-1）。**尽きたら `None`**（関数がエラーを出したときも尽きる）。
    pub(crate) lazy: Option<Box<LazySource>>,
    /// `__iter__` が返した、`__next__` を持つ Arrow のインスタンス（CPython の反復子の形・`fn __iter__(self) -> It: return self`）。
    /// 取り出すたびに `__next__()` を呼び、`StopIteration`（`EndOfIteration` を含む）で尽きる（**尽きたら `None`**・open_bugs.md の
    /// #46）。⚠ 以前は `for` が `__iter__` の結果の `next()` メソッドを探して `AttributeError` だった。
    pub(crate) obj_iter: Option<Value>,
    /// 持ち主のスレッド（`thread_owned::thread_token`・0 は共有していない）。共有中の容器へ入れたときにフラグを立てたスレッドが
    /// 書く。ほかのスレッドが使うとエラー（object_memory_plan.md 2-10 の ⅳ）。
    pub(crate) owner: u64,
}

/// 組み込みの遅延の反復子（[`GeneratorState::lazy`]）。進めるのは `Interpreter::lazy_iter_step` だけ。
///
/// ⚠ 以前は Arrow の構文で書いたジェネレータ（前置き `<py-prelude>`）で、初めて使うときに構文解析し、VM で走らせていた。単独で動くプログラムに
///   VM を含めない（full_compile_plan.md の目標 3）ので、Rust にした。
#[derive(Debug)]
pub(crate) enum LazySource {
    /// `map(f, source)`
    Map { f: Value, source: crate::interpreter::value::GenRef },
    /// `map(f, a, b, ..)`: 列を [`Self::Zip`] と同じに 1 つずつ進め、`f(x, y, ..)` を呼ぶ
    MapMany { f: Value, sources: Vec<crate::interpreter::value::GenRef> },
    /// `filter(f, source)`。`f` が `None` なら値の真偽で選ぶ
    Filter { f: Option<Value>, source: crate::interpreter::value::GenRef },
    /// `iter(f, sentinel)`: `f()` が `sentinel` と等しくなるまで
    CallUntil { f: Value, sentinel: Value },
    /// `zip(..)`（列が 2 つのときは [`PairSource::Zip`]）。列が無ければすぐ尽きる
    Zip { sources: Vec<crate::interpreter::value::GenRef> },
    /// `for line in f`: `f.readline()` が空を返すまで
    FileLines { file: Value },
}

/// 2 つの値の組を 1 つずつ作る反復子（[`GeneratorState::pairs`]）。組（`tuple`）を作るかは取り出す側が決める
/// （`for a, b in ..` は作らない）。
///
/// 渡した値は持たない。以前は Arrow で書いたジェネレータで、止まっている本体の変数が最後の要素を持っていたが、共有の数で変わるのは
/// コピーを省くかだけで、`__copy__` を持つクラスの値は省かない（`copy_value_held`）ので、呼ばれる回数は変わらない。
#[derive(Debug)]
pub(crate) enum PairSource {
    /// `enumerate(source, start)`: `next` は次の番号。
    Enumerate { source: crate::interpreter::value::GenRef, next: i64 },
    /// `zip(first, second)`。`first` が尽きたら `second` は進めない。
    Zip { first: crate::interpreter::value::GenRef, second: crate::interpreter::value::GenRef },
    /// `for k, v in d.items()` の、回り始めたときの辞書のコピー（`d.items()` のリストと同じく、途中で辞書を変えても変わらない）。
    /// `index` は次の位置。
    Items { entries: Vec<(Value, Value)>, index: usize },
}

impl PairSource {
    /// 手元に並んでいる値だけで 1 つ進められるなら（利用者のコードも CPython も呼ばない）、2 つの値を `out` の後ろへ足して真。
    /// 偽なら何も進めていない（呼ぶ側が `Interpreter::gen_next_pair` の汎用の経路で進める。尽きたときもこちら）。
    #[inline]
    pub(crate) fn step_ready(&mut self, out: &mut Vec<Value>) -> bool {
        match self {
            PairSource::Items { entries, index } => {
                let Some((k, v)) = entries.get(*index) else { return false };
                out.push(k.clone());
                out.push(v.clone());
                *index += 1;
            }
            PairSource::Enumerate { source, next } => {
                let Ok(mut s) = source.try_borrow_mut() else { return false };
                let Some(x) = s.take_ready() else { return false };
                out.push(Value::Int(*next));
                out.push(x.clone());
                *next = next.wrapping_add(1);
            }
            PairSource::Zip { .. } => return false,
        }
        true
    }
}

impl GeneratorState {
    /// 手元に並んでいる次の値（あれば位置を進める）。⚠ 並んでいる値を先に渡す規則はここだけ（`Interpreter::gen_next` も使う）。
    #[inline]
    pub(crate) fn take_ready(&mut self) -> Option<&Value> {
        // 写せなかったコピーと、ほかのスレッドが持ち主の共有中のジェネレータ（`Interpreter::gen_next` がエラーにする・2-10 の ⅳ）
        if self.poisoned || super::owned_elsewhere(self.owner) {
            return None;
        }
        let v = self.values.get(self.index)?;
        self.index += 1;
        Some(v)
    }

    /// 2 つの値の組を 1 つずつ作る反復子（3-7）。
    pub(crate) fn pairs(source: PairSource) -> Self {
        GeneratorState { pairs: Some(Box::new(source)), ..Self::materialized(Vec::new()) }
    }

    /// 組み込みの遅延の反復子（full_compile_plan.md 6-1）。
    pub(crate) fn lazy(source: LazySource) -> Self {
        GeneratorState { lazy: Some(Box::new(source)), ..Self::materialized(Vec::new()) }
    }

    /// CPython の反復子から 1 つずつ取り出すイテレータ（2-4）。
    pub(crate) fn python(iterator: PyObjHandle) -> Self {
        GeneratorState { py_iter: Some(iterator), ..Self::materialized(Vec::new()) }
    }

    /// `__next__` を持つ Arrow のインスタンスから 1 つずつ取り出すイテレータ（[`Self::obj_iter`]・#46）。
    pub(crate) fn arrow_iterator(obj: Value) -> Self {
        GeneratorState { obj_iter: Some(obj), ..Self::materialized(Vec::new()) }
    }

    /// **実体化済み**のイテレータを作る（`range` / `zip` / list・set・str の走査等）。
    ///
    /// ⚠ フィールドを直接並べる形は 14 箇所あり、B13 だけで 3 回（`producer` /
    /// `running` / `poisoned`）全箇所を触った。**新しいフィールドはここだけ**で済ませる。
    pub(crate) fn materialized(values: Vec<Value>) -> Self {
        GeneratorState { values, index: 0, producer: None, running: false, poisoned: false, py_iter: None, py_check: None, pairs: None, lazy: None, obj_iter: None, owner: 0 }
    }
}


/// テンプレートの値の番号（宣言を実行するたびに新しい・複製は同じ番号）。具体化の登録（`Interpreter::template_instances`）の鍵。
///
/// ⚠ 以前は値のポインタを鍵にしていたが、非同期タスクへ送る大域は値ごとに写すので、`from m import Box` した `Box` と `m` の大域の
///   `Box` が別のポインタになり、タスクの中の `Box[int](1)` がいつも「具体化されていない」になっていた（open_bugs.md の #90・2026-12-23）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TemplateId(u64);

impl TemplateId {
    /// 新しい番号。
    pub fn next() -> TemplateId {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        TemplateId(NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
    }
}

/// テンプレート関数（`fn f[T: Trait](...)`）の実行時の値。
///
/// ⚠ 本体は持たない。具体化は展開時に作り（D36・タスク 2-16）、定義された時点で
///   `(このテンプレート, 型引数)` の組で登録される（`register_mono_instance`）。
///   この値はその組の鍵と、制約の検査（`check_template_constraints`）に使うだけ。
#[derive(Debug)]
pub struct TemplateFnValue {
    pub id: TemplateId,
    pub name: String,
    pub template_params: Vec<crate::ast::TemplateParam>,
}


/// テンプレートクラス（`class C[T: Trait]:`）の実行時の値（[`TemplateFnValue`] と同じ役割）。
#[derive(Debug)]
pub struct TemplateClassValue {
    pub id: TemplateId,
    pub name: String,
    pub template_params: Vec<crate::ast::TemplateParam>,
    /// **定義したモジュールの名前**（[`ClassValue::module_name`] と同じ・メインは `None`）。具体化のクラスは
    /// テンプレートと同じモジュールで作るので、`module_name` が一致する（`Interpreter::is_instantiation_of`・known_bugs.md #39）。
    pub module_name: Option<Rc<str>>,
}


/// [`FnValue::globals`] の特別な値: **呼び出し側の大域のまま**走らせる（名前空間の分離）。
///
/// 組み込みが合成する関数（例外クラスの `__init__` など）は本体が引数と `self` しか引かないので、
/// どのモジュールにも属さない。⚠ `switch_globals` は知らない添字を差し替えないので、これで足りる。
pub const GLOBALS_OF_CALLER: u32 = u32::MAX;

/// 通常の関数定義（`fn` キーワード）の実行時表現。
///
/// - `name`: 関数名（`__repr__` 等の表示に使用。匿名の場合は `"<anonymous>"`）
/// - `params`: 仮引数リスト（名前・可変フラグ・型アノテーションを含む）
/// - `body`: 関数本体の文リスト
/// - `captured_env`: キャプチャした外側スコープ変数のマップ（クロージャ）
#[derive(Debug, Clone)]
pub struct FnValue {
    pub name: String,
    pub params: Vec<Param>,
    pub body: std::rc::Rc<[Stmt]>,
    /// キャプチャした外側スコープ変数（クロージャ環境）。
    pub captured_env: HashMap<String, CapturedVar>,
    /// 静的型アノテーションの戻り値型（文字列）。import[cs-dll] のブリッジ呼び出しで使用。
    pub return_type: Option<String>,
    /// 定義サイト共有のコンパイル済み本体（#30）。`Op::MakeFn` で作られたクロージャだけが持つ。
    ///
    /// `Some` なら `get_or_compile_chunk` は `Interpreter::vm_chunks`（`FnValue` アドレスが
    /// キー＝**実体ごとに再コンパイル**）を引かずにこちらを使う。`None`（ツリーウォークの
    /// `exec_fn_def` 由来・テンプレート実体化・`deep_clone` 由来）は従来どおり。
    /// ⚠ **`deep_clone` では必ず `None`**（スレッドへ `Rc` を持ち出さない・#15）。
    pub vm_chunk: Option<crate::vm::chunk::SharedFnChunk>,
    /// 定義したモジュールの大域（`Interpreter::global_scopes` の添字・0 がメイン）。
    ///
    /// ⚠⚠ 本体の自由な名前は**定義したモジュールの大域で**引く（Python の関数が持つ globals と同じ）。
    /// 呼び出しの間だけ `scopes[0]` をこの大域へ差し替える（`Interpreter::switch_globals`）。
    /// 以前は `import` のたびにモジュールの名前を**呼び出し側の大域へ流し込んで**引かせていたので、
    /// 呼び出し側の名前空間が侵されていた（同名の `const` が再宣言になる・同名の関数が
    /// 多重定義として合成されて呼び出し側の関数が乗っ取られる・実測）。
    pub globals: u32,
    /// **定義したときに走っていたクラス**（アクセス制御と `Self` の文脈・フェーズ10 10-6）。
    ///
    /// メソッドの本体の中で作った入れ子の関数（`fn` / `gen`）だけが持つ。呼び出すとこのクラスの
    /// 文脈で走るので、`private:` のメンバーに届く（型検査と同じ**字句の**規則）。
    /// ⚠ 以前は入れ子の関数を呼ぶと文脈が消え、型検査が通した `self.secret` が実行時に
    ///   `AccessError` になっていた（実測）。
    /// ⚠ クラスのメソッドは持たない（`None`）。インスタンスメソッドは `self` のクラス、
    ///   静的メソッド・クラスメソッドは呼び出したクラス（`Interpreter::class_call_ctx`）が文脈。
    ///   持たせるとクラス → メソッド → クラスの循環になる。
    pub owner_class: Option<Rc<ClassValue>>,
    /// **束縛メソッド**（`obj.method` を値として読んだもの・python_builtins_plan.md のタスク 1-8）。
    ///
    /// `Some` のときこの関数は**包み**で本体を持たない。呼ぶと `exec_fn_evaled` の入口で
    /// `Interpreter::call_bound_method` へ回り、レシーバを `self` にしてメソッドの実体を走らせる。
    /// ⚠ `Value` にアームを足さず関数の値に持たせた（網羅の `match` を増やさない・呼び出しの経路は
    ///   ツリーウォークも VM も `exec_fn_evaled` の 1 本なので入口 1 箇所で全部に効く）。
    pub bound: Option<Rc<BoundMethod>>,
    /// `__qualname__`（python_builtins_plan.md のタスク 1-14）。`None` は名前と同じ（最上位の関数）。
    ///
    /// クラスのメソッドは `C.m`（クラスを定義するとき）、関数の中の関数は `outer.<locals>.inner`
    /// （外側の本体をコンパイルしたときに `ChunkFnDef::qualname` へ入れ、`Op::MakeFn` が写す）。
    /// ⚠ スレッドへ送る `deep_clone` では `Rc` を共有しない（作り直す・`vm_chunk` と同じ理由）。
    pub qualname: Option<Rc<str>>,
    /// **続けて定義した入れ子の関数の組**（[`FnGroup`]・name_scope_plan.md の 3-3）。組でなければ `None`。
    /// 組の相手の名前（`CapturedVar::Sibling`）は呼び出すときにここから引く。
    pub group: Option<Rc<FnGroup>>,
    /// コンパイル済みモジュールの最上位の関数なら、その入口（speed_plan.md 2-12）。定義したときに付ける
    /// （`exec/native_module.rs`）。VM（`call_value_evaled`）とコンパイル済みコード（`ar_call_fn` / `ar_fn_typed_ptr`）が関数の値を
    /// 呼ぶときに、本体を VM で走らせずに使う。⚠ スレッドへ送る `deep_clone` では付けない（今までどおり VM で走る・結果は同じ）。
    pub native: std::cell::OnceCell<std::sync::Arc<crate::interpreter::NativeFnRef>>,
    /// 捕捉した変数を枠へ置く表（[`CapturePlan`]・`Interpreter::bind_captures` が最初の呼び出しで作る・call_speed_plan.md 5-1）。
    /// ⚠ `captured_env` は作った後に変わらないので、表も変わらない。チャンクが変わったら作り直す（[`CapturePlan::matches`]）。
    /// ⚠ スレッドへ送る `deep_clone` では空にする（`Rc` を持ち出さない）。
    pub capture_plan: std::cell::RefCell<Option<CapturePlan>>,
    /// 機械語の本体（full_compile_plan.md 5-5・5-6）。呼び出しは VM の本体の代わりにこれを走らせる（`Interpreter::call_native_closure`）。
    /// コンパイル済みの関数の中で定義した関数は `callbacks/closures.rs`、コンパイル済みモジュールの最上位の関数とクラスのメソッド（多重定義の
    /// 1 つ 1 つ・装飾する前の関数を含む）は `exec/definitions.rs` が付ける。
    /// ⚠ スレッドへ送る `deep_clone` では付けない（`native` と同じ・VM で走る）。
    pub closure: Option<Rc<NativeClosure>>,
}

/// 同じ名前の関数の多重定義（`Value::OverloadedFn` の中身・宣言順）。`Vec` として読む。
///
/// 例: `let v = Value::OverloadedFn(PtRef::new(Rc::new(OverloadSet(fns))));`
#[derive(Debug)]
pub struct OverloadSet(pub Vec<Rc<FnValue>>);

impl std::ops::Deref for OverloadSet {
    type Target = Vec<Rc<FnValue>>;
    #[inline]
    fn deref(&self) -> &Vec<Rc<FnValue>> {
        &self.0
    }
}

impl Value {
    /// 多重定義の関数の値（`fns` は宣言順）。
    ///
    /// 例: `Value::overloads(vec![f1, f2])`
    pub fn overloads(fns: Vec<Rc<FnValue>>) -> Value {
        Value::OverloadedFn(super::PtRef::new(Rc::new(OverloadSet(fns))))
    }

    /// クラスの値（`Rc<ClassValue>` を包む）。
    ///
    /// 例: `Value::class(cls.clone())`
    #[inline]
    pub fn class(c: Rc<ClassValue>) -> Value {
        Value::Class(super::PtRef::new(c))
    }
}
/// 捕捉した変数を枠へ置く表（[`FnValue::capture_plan`]）。呼ぶたびに `captured_env`（`HashMap<String, _>`）を名前で引くと、
/// 文字列の SipHash だけでクロージャの呼び出しの約 25% だった（call_speed_plan.md 5-1）。
/// 項目は `Chunk::captured_slots` と同じレイアウトで、作ったときのチャンクの名前のポインタを持つ（違うチャンクには使わない）。
/// ⚠ 表は 2 回目の呼び出しで作る（1 回目は `warm` の無い空のフラグだけを置き、名前で引く）。作るたびに 1 度呼ぶだけのクロージャ
///   （速度の調査のベンチの 60 操作の make_closure_loop）で、表の確保が 1 回の名前引きより重かった（+20 ns）。
#[derive(Debug, Clone)]
pub struct CapturePlan {
    pub items: Vec<(u16, *const u8, CaptureSource)>,
    /// 表を作り終えたか（偽なら 1 回呼ばれたフラグだけ）。
    pub warm: bool,
}

/// 捕捉した変数の値の出どころ（[`CapturePlan`]）。
#[derive(Debug, Clone)]
pub enum CaptureSource {
    /// 作ったときの値（`CapturedVar::Immutable`・定義したときに写してある）。
    Value(Value),
    /// 自分（自己再帰・`CapturedVar::SelfFn`）。⚠ 値を持つと循環するのでフラグだけ。
    SelfFn,
    /// 組の相手（`CapturedVar::Sibling`）。
    Sibling(usize),
    /// 置かない（`captured_env` に無い・可変の捕捉〔セル〕・組の無い相手）。
    Skip,
}

impl CapturePlan {
    /// この表が `slots`（チャンクの `captured_slots`）から作ったものか（スロットの番号と名前のポインタが全部同じ）。
    pub fn matches(&self, slots: &[(String, u16)]) -> bool {
        self.warm
            && self.items.len() == slots.len()
            && self.items.iter().zip(slots).all(|((s, p, _), (name, slot))| s == slot && *p == name.as_ptr())
    }
}

/// 束縛メソッドの中身（`obj.method` を値として読んだもの・python_builtins_plan.md のタスク 1-8 / 1-10）。
///
/// `FnValue::bound` が持つ。レシーバと呼び先を**読んだ時点で**決めて持つ（CPython の束縛メソッドが
/// `__self__` と `__func__` を持つのと同じ）。
#[derive(Debug)]
pub struct BoundMethod {
    /// レシーバ（`self` になるインスタンス・`cls` になるクラス・組み込みの値）。
    pub receiver: Value,
    /// 呼び先。
    pub target: BoundTarget,
}

/// 束縛メソッドの呼び先。
#[derive(Debug)]
pub enum BoundTarget {
    /// クラスのメソッドの実体（1 つ以上・オーバーロードなら宣言順に全部）。
    Methods(Vec<Rc<FnValue>>),
    /// `class_method` と、`Self` を読む `static fn`（レシーバはクラスの値・1 つ以上）。呼ぶと `C.m(..)` と同じ入口（`eval_class_method`）へ回り、クラスが第 1 引数に
    /// なる。⚠ 以前は `C.m` を値として読むと束縛しない関数で、型検査は `cls` を除いた型を付けるのに、呼ぶと引数が 1 つ足りなかった
    /// （open_bugs.md の #82・2026-12-23）。
    Class(Vec<Rc<FnValue>>),
    /// クラスの `gen` メソッド（呼ぶとジェネレータ・タスク 1-10）。
    Gen(Rc<GeneratorFnValue>),
    /// 組み込みの値のメソッド（`xs.append` / `s.upper` / `d.items`・タスク 1-10）。名前で
    /// `eval_method_call_full` へ回す。読める名前は `type_check::names::BUILTIN_VALUE_METHODS`。
    Builtin(String),
}

impl BoundTarget {
    /// 呼び先の同一性（等値・ハッシュ）。組み込みのメソッドは名前で比べるので `None`。
    fn ptr(&self) -> Option<*const ()> {
        match self {
            BoundTarget::Methods(m) | BoundTarget::Class(m) => Some(Rc::as_ptr(&m[0]) as *const ()),
            BoundTarget::Gen(g) => Some(Rc::as_ptr(g) as *const ()),
            BoundTarget::Builtin(_) => None,
        }
    }
}

/// レシーバの同一性のポインタ（参照で持つ値だけ。値で持つものは `None`）。
fn receiver_ptr(v: &Value) -> Option<*const ()> {
    match v {
        Value::Instance(r) => Some(r.addr() as *const ()),
        Value::List(r) => Some(r.addr() as *const ()),
        Value::Dict(r) => Some(r.addr() as *const ()),
        Value::Set(r) => Some(r.addr() as *const ()),
        Value::FrozenSet(r) => Some(r.addr() as *const ()),
        Value::Bytes(b) => Some(b.addr() as *const ()),
        Value::Generator(r) => Some(r.addr() as *const ()),
        Value::FrozenList { state, .. } => Some(state.addr() as *const ()),
        Value::Str(s) => Some(s.identity_ptr()),
        // C# のスタブのクラス・C# のオブジェクトのメソッドを値として読んだ束縛（open_bugs.md #50 の ①）。`off` で照らす
        Value::Class(c) => Some(Rc::as_ptr(c.rc()) as *const ()),
        Value::CsObject(o) => Some(o.addr() as *const ()),
        // trait の名前から読んだメソッド（open_bugs.md #94）
        Value::Trait(t) => Some(t.addr() as *const ()),
        _ => None,
    }
}

impl FnValue {
    /// 束縛メソッドの値を作る（タスク 1-8 / 1-10）。
    ///
    /// 返すのは**本体を持たない包み**で、呼ぶと `exec_fn_evaled` の入口で
    /// `Interpreter::call_bound_method` へ回り、`receiver` が `self` になる（`obj.method(..)` と同じ実行）。
    /// 名前・仮引数（`self` を除く）・戻り値の注釈は表示と内省のために写す。
    pub(crate) fn bind(receiver: Value, target: BoundTarget) -> Value {
        let (name, params, return_type, globals) = match &target {
            BoundTarget::Methods(m) => {
                let f = &m[0];
                (f.name.clone(), Self::params_without_self(&f.params), f.return_type.clone(), f.globals)
            }
            BoundTarget::Class(m) => {
                let f = &m[0];
                // `static` は `cls` を取らない
                let taken = matches!(&receiver, Value::Class(c) if !c.static_method_names.contains(&f.name));
                (f.name.clone(), f.params[usize::from(taken).min(f.params.len())..].to_vec(), f.return_type.clone(), f.globals)
            }
            BoundTarget::Gen(g) => (g.name.clone(), Self::params_without_self(&g.params), None, g.globals),
            BoundTarget::Builtin(n) => (n.clone(), Vec::new(), None, GLOBALS_OF_CALLER),
        };
        Value::Function(super::PtRef::new(Rc::new(FnValue {
            native: Default::default(),
            capture_plan: Default::default(),
            closure: None,
            name,
            params,
            body: Rc::from(Vec::<Stmt>::new()),
            captured_env: HashMap::new(),
            return_type,
            vm_chunk: None,
            globals,
            owner_class: None,
            bound: Some(Rc::new(BoundMethod { receiver, target })),
            // 束縛メソッドの `__qualname__` は呼び先のもの（`Interpreter::function_attr`）。
            qualname: None,
            group: None,
        })))
    }

    fn params_without_self(params: &[Param]) -> Vec<Param> {
        params
            .iter()
            .skip(usize::from(params.first().is_some_and(|p| p.name == "self")))
            .cloned()
            .collect()
    }

    /// 等値・ハッシュに使う**同一性のポインタ**。束縛メソッドは呼び先（組み込みのメソッドはレシーバ）、
    /// それ以外は自分自身。
    ///
    /// ⚠ 束縛メソッドは読むたびに作り直すので、自分自身のポインタでは `c.get == c.get` が偽になる
    ///   （CPython は真）。等値（`same_binding`）とハッシュの規則を揃えるためにここで決める
    ///   （`same_binding` が真なら同じポインタを返す）。
    pub(crate) fn identity_ptr(self: &Rc<Self>) -> *const () {
        match &self.bound {
            Some(b) => b.target.ptr().or_else(|| receiver_ptr(&b.receiver)).unwrap_or(std::ptr::null()),
            None => Rc::as_ptr(self) as *const (),
        }
    }

    /// 2 つの束縛メソッドが**同じレシーバの同じメソッド**か（`c.get == c.get`・シグナルの `off` の照合）。
    pub(crate) fn same_binding(a: &FnValue, b: &FnValue) -> bool {
        let (Some(x), Some(y)) = (&a.bound, &b.bound) else {
            return false;
        };
        let same_receiver = match (receiver_ptr(&x.receiver), receiver_ptr(&y.receiver)) {
            (Some(p), Some(q)) => p == q,
            _ => false,
        };
        let same_target = match (&x.target, &y.target) {
            (BoundTarget::Builtin(m), BoundTarget::Builtin(n)) => m == n,
            (s, t) => s.ptr().is_some() && s.ptr() == t.ptr(),
        };
        same_receiver && same_target
    }
}


/// `TypeTag::Other` のフィールドに対する追加の実行時判定（A-4）。
///
/// `ClassValue::field_checks` の要素。`store_field` はインスタンスの値を入れる前にこれを見る。
///
/// ⚠⚠ **Arrow はクラス継承を許していない**（`class C(Base)` の `Base` は trait だけ。
/// 許さない旨は `parser/classes.rs` が
/// `cannot inherit from ... (only traits are allowed as bases)` で弾く）。
/// だから「クラス型フィールドはクラス名の**完全一致**」で判定でき、祖先を遡る必要が無い。
/// この前提が崩れたら（クラス継承を入れたら）`Class` の判定を継承チェーン探索へ変えること。
#[derive(Debug, Clone, PartialEq)]
pub enum FieldCheck {
    /// 判定しない（`int`/`float`/`str`/`bool` は `field_tags` が見る。
    /// 型変数・未定義名・`list[T]`・`Union[...]`・後から定義されるクラスもここ）。
    None,
    /// クラス型。利用者のクラスは型記述子で、組み込み・外部の言語のクラスは名前で照らす（[`FieldCheck::class_fits`]）。
    /// - `name`: クラスを定義した名前（注釈の綴りではない: `from tags import Tag as T` の `mut t: T` は `Tag`。以前は `T` のままで、
    ///   正しい値の格納が「宣言の型と合わない」になっていた・open_bugs.md の #89・2026-12-23）
    /// - `arrow`: 利用者のクラス（組み込み・例外でない）の型記述子。そのスロットには `Value::Instance` しか入らない
    Class { name: std::rc::Rc<str>, arrow: Option<crate::interpreter::ClassPtr> },
    /// trait 型。インスタンスのクラスが、この trait（型記述子）を基に持つこと。
    Trait(crate::interpreter::ClassPtr),
    /// protocol 型。**構造的**に満たすかを見る（必須メンバーが全て在ること）。
    Protocol(std::sync::Arc<crate::interpreter::protocols::ProtocolDef>),
    /// 型引数つきの型（`list[int]` / `Union[...]` / `dict[str, int]`）。Arrow の格納では照合しない（`None` と同じ・要素まで見るのは
    /// 代入ごとには重い）。Python がフィールドへ書いた値だけを、この宣言の型と照合する（`Interpreter::check_python_field`・
    /// open_bugs.md の #21。Python の値は型検査を通っていない）。
    Typed(std::rc::Rc<crate::type_check::InferredType>),
}

impl FieldCheck {
    /// クラス型のフィールド（[`FieldCheck::Class`] の `name` と `arrow`）に、`class` のインスタンスが入るか。
    ///
    /// ⚠ 利用者のクラスを名前で比べると、2 つのモジュールの違う `Tag` を区別できない（open_bugs.md の #187）。
    pub(crate) fn class_fits(class: &ClassValue, name: &str, arrow: Option<crate::interpreter::ClassPtr>) -> bool {
        arrow.map_or_else(|| class.is_a(name), |desc| class.desc == desc)
    }

    /// 中の `Rc` を作り直したコピー（`ClassValue::deep_clone`・スレッドへ送るコピーが元と参照カウントを共有しない・7-26）。
    pub(crate) fn unshared(&self) -> FieldCheck {
        match self {
            FieldCheck::None => FieldCheck::None,
            FieldCheck::Class { name, arrow } => FieldCheck::Class { name: std::rc::Rc::from(&**name), arrow: *arrow },
            FieldCheck::Trait(t) => FieldCheck::Trait(*t),
            FieldCheck::Protocol(p) => FieldCheck::Protocol(std::sync::Arc::clone(p)),
            FieldCheck::Typed(t) => FieldCheck::Typed(std::rc::Rc::new((**t).clone())),
        }
    }
}

/// クラス・trait の `static mut` 1 つの宣言の型。書いた代入（`C.c = v`）は型検査が確かめるので見ない。型検査を通らない書き込み
/// （`setattr`・Python）だけがこれと照らす（`Interpreter::admit_declared`・open_bugs.md の #40）。
#[derive(Debug, Clone)]
pub struct DeclaredType {
    pub tag: crate::vm::op::TypeTag,
    pub check: FieldCheck,
}

impl DeclaredType {
    /// 中の `Rc` を作り直したコピー（[`FieldCheck::unshared`]）。
    pub(crate) fn unshared(&self) -> DeclaredType {
        DeclaredType { tag: self.tag, check: self.check.unshared() }
    }
}

/// 組み込みのクラスのうち、インスタンスを**値ではなくオブジェクトとして**扱うもの（python_builtins_plan.md のタスク 6-10）。
///
/// 普通のクラスのインスタンスは Arrow の値の規則に従う: 格納のたびにコピー（`deep_copy_value`）、`__eq__` が無ければ
/// 中身で比べる。CPython の `object()` は**同一性そのもの**が意味（番兵）なので、この規則に乗せると働かない
/// （フィールドに入れると `is` が偽になる・別々の `object()` が `==` で真になる・辞書のキーにすると 1 つに潰れる）。
/// ⇒ フィールドを持たず、写さずに共有し、同一性で比べる。フィールドが無いので、共有しても同一性のほかに違いは見えない。
///
/// ⚠ 消費する側（写す・比べる・ハッシュ・作る）は**網羅の `match`** で受けること（種類を足したら止まるように）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuiltinClass {
    /// 普通のクラス（Arrow / Python で書いたクラス・組み込みの例外など）。
    Ordinary,
    /// `object`。Arrow のコードからはインスタンスを作れない（Python のコードの `object()` は CPython のオブジェクト）。
    /// 同一性はアドレス（`is` / `==` / `hash` / `id`）。⚠ スレッドへ送る複製（`deep_clone`）では別のオブジェクトになる。
    Object,
    /// `ellipsis`（タスク 6-11）。唯一のインスタンスが `Ellipsis`（Python の `...`）。表示は `Ellipsis`。
    /// 同じ種類なら同じオブジェクト（スレッドへ送った複製も `is` / `==` で同じ）。
    Ellipsis,
    /// `NotImplementedType`（タスク 6-12）。唯一のインスタンスが `NotImplemented`。表示は `NotImplemented`。
    /// 演算子メソッドがこれを返すと、二項演算子は反対側のメソッドを試す（`apply_binop_dyn`）。
    NotImplemented,
}

/// `new_type` の親のクラスを引く手がかり（[`ClassValue::new_type_parent`]・object_memory_plan.md 2-9）。
///
/// メンバー:
/// - `globals`（`u32`）: 名前を引く大域（`new_type` を定義したモジュールの大域の番号・`Interpreter::global_value_in`）
/// - `name`（`String`）: 親の型の名前（書いたとおり: `Vec2` / `geo.Vec2`）
/// - `descs`（`Vec<ClassPtr>`）: 親の連鎖のクラスの型記述子（近い順）。`x is 親` はこれで照らす（[`ClassValue::is_new_type_of`]）
///
/// 例: `new_type Pos: Vec2` の `Pos` は `NewTypeParent { globals: 0, name: "Vec2".into(), descs: vec![Vec2 の型記述子] }`。
#[derive(Clone, Debug)]
pub struct NewTypeParent {
    pub globals: u32,
    pub name: String,
    pub descs: Vec<super::ClassPtr>,
}

/// 1 回のディープコピー（[`class_copy_session`]）の間に作ったクラスのコピー（型記述子のポインタ → コピー）と、作った順の配列。
struct ClassCopies {
    copies: std::collections::HashMap<usize, Rc<ClassValue>>,
    made: Vec<Rc<ClassValue>>,
    /// `static mut` のセル（元のポインタ → コピーと、中身を写し始めたか）。trait の `static mut` は実装するクラスの全部で 1 つのセルを共有し、`new_type` は元の
    /// クラスとセルを共有するので、コピーの中でも共有したままにする（open_bugs.md #32）。
    cells: std::collections::HashMap<*const RefCell<Value>, (Rc<RefCell<Value>>, bool)>,
}

thread_local! {
    /// 今開いているディープコピーのセッション（[`class_copy_session`]・open_bugs.md #79 / #81）。
    static CLASS_COPIES: RefCell<Option<ClassCopies>> = const { RefCell::new(None) };
}

/// `f` の間に行うディープコピー（[`ClassValue::deep_clone_rc`]）で、同じ型記述子のクラスを 1 回だけ写す。いちばん外のセッションなら、会の中で
/// 作ったクラスのコピーを作った順に返す（入れ子のセッションは空の配列）。非同期タスクへ送る環境（`async_mgr::capture_env`）は 1 つのセッションで
/// 作り、コピーをタスクのスレッドの表に入れる（タスクのインスタンスと `static mut` が 1 つのクラスを指す）。
///
/// 例: `let (env, classes) = class_copy_session(|| build_env());`
pub(crate) fn class_copy_session<R>(f: impl FnOnce() -> R) -> (R, Vec<Rc<ClassValue>>) {
    let outer = CLASS_COPIES.with(|s| {
        let mut s = s.borrow_mut();
        if s.is_some() {
            return false;
        }
        *s = Some(ClassCopies { copies: Default::default(), made: Vec::new(), cells: Default::default() });
        true
    });
    /// パニックで抜けても会を閉じる（次のコピーが古い表を引かない）。
    struct Close(bool);
    impl Drop for Close {
        fn drop(&mut self) {
            if self.0 {
                let old = CLASS_COPIES.with(|s| s.borrow_mut().take());
                drop(old);
            }
        }
    }
    let close = Close(outer);
    let r = f();
    let made = if outer {
        std::mem::forget(close);
        CLASS_COPIES.with(|s| s.borrow_mut().take()).map(|s| s.made).unwrap_or_default()
    } else {
        drop(close);
        Vec::new()
    };
    (r, made)
}

/// `static mut` のセル `cell` の、今のセッション（[`class_copy_session`]）でのコピー（中身は `None`・[`fill_static_cell`] が入れる）。同じ
/// セルには同じコピーを返す。
///
/// # Panics
/// セッションの外で呼んだとき（内部のエラー）。
fn static_cell_copy(cell: &Rc<RefCell<Value>>) -> Rc<RefCell<Value>> {
    CLASS_COPIES.with(|s| {
        let mut s = s.borrow_mut();
        let s = s.as_mut().expect("internal error: static cells are copied inside class_copy_session");
        s.cells.entry(Rc::as_ptr(cell)).or_insert_with(|| (Rc::new(RefCell::new(Value::None)), false)).0.clone()
    })
}

/// [`static_cell_copy`] のコピーに中身のディープコピーを入れる（同じセルは 1 回だけ）。クラスのコピーを表に入れた後で呼ぶ（中身のインスタンスが
/// 同じクラスを指してもよい・#81）。
fn fill_static_cell(cell: &Rc<RefCell<Value>>) {
    let copy = CLASS_COPIES.with(|s| {
        let mut s = s.borrow_mut();
        let (copy, filled) = s.as_mut()?.cells.get_mut(&Rc::as_ptr(cell))?;
        (!std::mem::replace(filled, true)).then(|| copy.clone())
    });
    let Some(copy) = copy else { return };
    // ⚠ 写すのは借用を返してから（コピーの途中で同じ `static mut` を読む）
    let v = cell.borrow().clone();
    let v = v.deep_clone();
    *copy.borrow_mut() = v;
}

/// trait の `static mut` のセル `cell` を、今のセッションの中で写す（実装するクラスのコピーが持つセルと同じになる・open_bugs.md #32）。
pub(crate) fn copy_static_cell(cell: &Rc<RefCell<Value>>) -> Rc<RefCell<Value>> {
    let copy = static_cell_copy(cell);
    fill_static_cell(cell);
    copy
}

/// 今開いている会（[`class_copy_session`]）の外で、新しい会として `f` を走らせる（終わったら元のセッションに戻す）。共有中のインスタンスの
/// クラスの予備とそのコピー（`thread_classes`）は、タスクへ送る環境のセッションの中で作ることがあり、そのセッションのコピーを引いてはいけない
/// （予備がタスクのクラスと同じ `Rc` を持ってしまう）。
pub(crate) fn isolated_class_copy_session<R>(f: impl FnOnce() -> R) -> (R, Vec<Rc<ClassValue>>) {
    /// パニックで抜けても元のセッションに戻す。
    struct Restore(Option<ClassCopies>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let saved = self.0.take();
            CLASS_COPIES.with(|s| *s.borrow_mut() = saved);
        }
    }
    let _restore = Restore(CLASS_COPIES.with(|s| s.borrow_mut().take()));
    class_copy_session(f)
}

thread_local! {
    /// このスレッドで定義したクラスの `static mut` のスロット（弱い参照・open_bugs.md #53 ①）。[`clear_class_statics`] が使う。
    static CLASS_STATIC_CELLS: RefCell<Vec<std::rc::Weak<RefCell<Value>>>> = const { RefCell::new(Vec::new()) };
}

/// クラスの `static mut` のスロットを控える（クラスの定義を実行したとき・open_bugs.md #53 ①）。
///
/// ⚠ 非同期タスクへ送るクラスのコピー（[`ClassValue::deep_clone`]）のスロットは控えない。コピーはタスクのスレッドのもので、
/// メインスレッドの終わりにはまだ走っているかもしれない。
pub fn register_class_static_cell(cell: &Rc<RefCell<Value>>) {
    CLASS_STATIC_CELLS.with(|cells| cells.borrow_mut().push(Rc::downgrade(cell)));
}

/// プログラムの終わりに、このスレッドで定義したクラスの `static mut` の値を全部捨てる（open_bugs.md #53 ①）。
///
/// クラス → `static mut` のスロット → 自分のクラスのインスタンス → インスタンスの持つクラス、と参照が輪になると、
/// 輪の中のオブジェクトは誰も放さない（弱い参照は持たない・object_memory_plan.md D-3）。輪の中のインスタンスが持つファイルは閉じられず、
/// 書いた内容が出ないまま終わった（CPython は終わるときに循環を集めて閉じる）。Arrow は格納のたびに値を写すので、
/// インスタンス同士は輪にならず、輪ができる経路はクラスの `static mut` を通るものだけ ⇒ ここを空にすれば全部放される。
/// CPython が終わるときにモジュールのグローバルを片付けるのと同じ考え。
///
/// ⚠ Arrow のコードは呼ばない（値を捨てるだけ）。終わった後に呼ぶので、`static mut` を読む者はもういない。
pub fn clear_class_statics() {
    let cells = CLASS_STATIC_CELLS.with(|cells| std::mem::take(&mut *cells.borrow_mut()));
    for weak in cells {
        let Some(cell) = weak.upgrade() else { continue };
        // ⚠ 捨てるのは借用を返してから（捨てた値の後始末がほかのスロットを触っても借用が重ならない）
        let old = match cell.try_borrow_mut() {
            Ok(mut v) => std::mem::replace(&mut *v, Value::None),
            // 借用中のスロットは無いはず（終わった後）。あっても捨てずに残すだけで、正しさは変わらない（輪が残るだけ）
            Err(_) => continue,
        };
        drop(old);
    }
    // このスレッドが予備から写したクラスと、共有中のインスタンスのクラスの予備（open_bugs.md #79。どちらも解放しないので、
    // `static mut` が自分のクラスのインスタンスを持つと輪が残る）
    super::thread_classes::clear_own_statics();
    super::thread_classes::clear_spare_statics();
}

/// クラス定義の実行時表現。インスタンス化（`instantiate`）の雛形となる。
///
/// - `name`: クラス名（`new_type` では派生名に上書きされる）
/// - `bases`: 基底クラス・trait 名のリスト（trait 制約の検証に使用）
/// - `methods`: メソッド名 → オーバーロード候補リスト のマップ
/// - `gen_methods`: ジェネレータメソッド名 → `GeneratorFnValue` のマップ（`gen` 定義）
/// - `field_defaults`: 初期値付き `mut`/`let` フィールドの (名前, デフォルト値, 可変フラグ) リスト
/// - `class_vars`: `const` クラス変数のマップ（全インスタンスで共有・代入不可）
/// - `field_mutability`: フィールド名 → 可変フラグ のマップ（初期値なしフィールドの初回代入時に参照）
#[derive(Debug)]
pub struct ClassValue {
    pub name: String,
    /// クラスの型記述子へのポインタ（object_memory_plan.md 2-1）。**クラスの同一性はこれで決まる**（`is` / `except` の照合・
    /// IC のセル・`.arc` のガード）。インスタンスの先頭のブロックのバイト 8〜15 にも置く（`instance::block`）。
    /// ⚠ 非同期タスクへ送るコピー（[`Self::deep_clone`]）も同じ型記述子を指す（同じクラス）。
    pub desc: super::ClassPtr,
    pub bases: Vec<String>,
    /// メソッド名 → オーバーロード候補リスト のマップ。
    pub methods: crate::interpreter::NameMap<Vec<Rc<FnValue>>>,
    /// `gen` 定義のジェネレータメソッド（例: `gen __iter__(self) -> T:`）。
    pub gen_methods: crate::interpreter::NameMap<Rc<GeneratorFnValue>>,
    /// 初期値付き `mut`/`let` フィールドの (名前, デフォルト値, 可変フラグ) リスト。
    pub field_defaults: Vec<(String, Value, bool)>,
    /// `const` クラス変数。全インスタンスで共有され、代入は不可。
    /// ⚠ クラスを作った後は増減しないので、クラスの番号と入れた順の番号で 1 つに決まる（`Interpreter::class_member_at`）。
    pub class_vars: crate::interpreter::NameIndexMap<Value>,
    /// フィールド名 → 可変フラグ のマップ。初期値なしフィールドを初回代入するときに参照する。
    pub field_mutability: crate::interpreter::NameMap<bool>,
    /// フィールド名 → Vec インデックス のマップ。own フィールド名・trait 修飾名（`"Trait::field"`）の両方を含む。
    /// `InstanceData.fields` Vec への O(1) アクセスに使用する。
    pub field_index: crate::interpreter::NameMap<usize>,
    /// `InstanceData.fields` Vec のスロット総数。
    pub field_count: usize,
    /// スロットインデックス → 元の可変フラグ（クラス定義時の宣言による）。`copy()` のフリーズ解除に使用。
    pub field_mutability_vec: Vec<bool>,
    /// スロットインデックス → **実行時型判定タグ**（`build_field_index` が組む）。
    ///
    /// ⚠⚠ **これが無いと boxed レイアウトのインスタンスは型を一切検査しない。**
    /// `store_field` の raw レイアウト経路は「値がスロット形式に合うか」を見るが、
    /// boxed 経路は受け取った値をそのまま入れていた。raw レイアウトが付くのは
    /// 「trait 継承なし・全フィールドが int/float 系」のときだけなので、`str` が 1 つ
    /// 混ざる／trait を 1 つ実装する／**テンプレートクラスである**だけで検査が消え、
    /// 静的検査が届かない経路（FFI・ネイティブコールバック・`Any` 経由）から
    /// **黙って不整合な型が入っていた**。
    ///
    /// ⚠ `field_mutability_vec` と**同じ順序・同じ個数**（`build_field_index` が同じループで積む）。
    pub field_tags: Vec<crate::vm::op::TypeTag>,
    /// スロットインデックス → **`TypeTag::Other` のフィールドの追加判定**（`build_field_index` が組む）。
    ///
    /// `TypeTag` は `int`/`float`/`str`/`bool` しか区別できないので、クラス型・trait 型の
    /// フィールドは `Other` に落ちて**素通り**していた（A-3 時点の残り穴）。結果、
    ///
    /// ```arrow
    /// mut xs: list = [Cat(2), 3]   # 要素型なし ⇒ xs[0] は Unresolved
    /// h.pet = xs[0]                # pet: Dog なのに Cat が黙って入る
    /// ```
    ///
    /// ⚠ **判定は「クラス定義時に 1 度だけ」行う。** 実行時にはクラス名のレジストリが
    /// 無く、毎回スコープを引くのは代入の hot path には重い。定義時に注釈を
    /// protocol / trait / クラス / 判定不能へ分類して畳んでおく。
    ///
    /// ⚠ **判定できなければ通す**（`FieldCheck::None`）。型変数・未定義名・後から定義される
    /// クラスはここに落ちる。取りこぼす方へ倒す（`field_tags` と同じ方針）。
    ///
    /// ⚠ `field_mutability_vec` / `field_tags` と**同じ順序・同じ個数**。
    pub field_checks: Vec<FieldCheck>,
    /// フィールド名 → アクセス可能性 のマップ。プライベート・保護フィールドのアクセス制御に使用する。
    pub field_access: crate::interpreter::NameMap<Accessibility>,
    /// メソッド名 → アクセス可能性 のマップ。プライベート・保護メソッドのアクセス制御に使用する。
    pub method_access: crate::interpreter::NameMap<Accessibility>,
    /// `static fn` で定義されたスタティックメソッド名のセット。`self` を受け取らない。
    pub static_method_names: crate::interpreter::NameSet,
    /// `static fn` のうち、本体が `Self` を読むもの（`crate::self_reads`）。関数の値だけではどのクラスから読んだか分からないので、`C.m` を値として読むと
    /// クラスを束縛した関数になる（[`BoundTarget::Class`]・open_bugs.md の #80）。
    pub self_static_names: crate::interpreter::NameSet,
    /// `class_method fn` で定義されたクラスメソッド名のセット。第1引数は `cls`（クラス自身）。
    pub class_method_names: crate::interpreter::NameSet,
    /// `static mut` で定義されたクラス静的変数。全インスタンスで共有される可変セル。
    pub static_vars: crate::interpreter::NameMap<Rc<RefCell<Value>>>,
    /// `static_vars` と同じ名前の、宣言の型（`setattr` と Python からの書き込みだけが見る）。
    pub static_types: crate::interpreter::NameMap<DeclaredType>,
    /// `new_type Name: PrimType` で生成されたクラスの場合、元のプリミティブ型名を保持する。
    /// `repr()` でプリミティブ風の表示 (`Name(value)`) に使う。`None` は通常クラス。
    pub new_type_base: Option<String>,
    /// `new_type Name: Parent` の `Parent` がクラス（利用者のクラスか、別の `new_type`）のとき、その名前と、名前を引く大域
    /// （定義したモジュールの大域の番号）。`new_type` の値を親の型の値として入れる所（型検査の `as_base` のフラグの段数が 1 以上・
    /// object_memory_plan.md D-17・2-9）が、親のクラスを引いて同じフィールドのインスタンスを作るのに使う。ほかは `None`。
    /// ⚠ クラスの参照ではなく名前で持つ（スレッドへ送るクラスのコピーが、名前と番号を写すだけで済む）。
    pub new_type_parent: Option<NewTypeParent>,
    /// 例外クラスのとき `true`。インスタンス生成時に `INST_IS_EXCEPTION` フラグを立てる。
    pub is_exception: bool,
    /// raw ブロックレイアウト記述子（全フィールドがプリミティブ + trait 継承なしのクラスのみ）。
    /// Some のときインスタンスは `INST_HAS_RAW_LAYOUT` で生成され、フィールドは
    /// `InstanceData.raw` の C ABI レイアウト領域に格納される。
    pub raw_layout: Option<Rc<RawLayout>>,
    /// raw レイアウトを持たないクラスのスロットのレイアウト（フィールドごとの種類と位置・object_memory_plan.md 2-6 の ⅲ）。宣言の型が数・`str`・
    /// `list` / `dict`・Arrow のクラスのフィールドは型ごとの大きさのスロット（8 / 16 バイト）、ほかは `Value`（32 バイト）。
    /// 空なら全部のフィールドが `Value` のスロット（組み込みのクラスなど・`SlotDesc::value_at`）。
    pub slot_descs: Rc<[super::SlotDesc]>,
    /// cpp のヘッダの構造体で `raw_layout` を持たない（ポインタのフィールドがある）もののとき、C のレイアウト（`Ok`）か
    /// 配列を展開できない理由（`Err`）。`Ptr[構造体].to_list()` が使う（ffi_value_exchange_plan.md 7-14）。ほかのクラスは `None`。
    /// ⚠ `Arc`（非同期タスクへ送るクラスのコピーと共有しても参照カウントが壊れない・中身は読むだけ）。
    pub c_struct: Option<std::sync::Arc<Result<super::CStructLayout, String>>>,
    /// 単相化したクラスのときの**具体化の名前**（`Stack[int]`）。通常のクラスは `None`（フェーズ10 10-10）。
    ///
    /// ⚠ `name` は単相化しても**テンプレートの名前**（`Stack`・タスク 2-8。表示と `Stack` 注釈との照合を
    ///   変えないため）なので、`x is Stack[int]` / `x mustbe Stack[int]` を判定する材料が無かった。
    ///   `value_is_type` がこちらと突き合わせる。綴りはパーサの正規形（空白なし）。
    pub instance_name: Option<String>,
    /// **定義したモジュールの名前**（`import tags` なら tags・入れ子は `a.b`）。メインのクラスは `None`
    /// （フェーズ10 10-8）。
    ///
    /// ⚠ 型検査はモジュールのクラスを `tags.Tag` の名前で扱う（メインや別のモジュールの同名クラスと
    ///   混ざらないように）。型検査が付けた実行時の検査（`CheckBefore`）・`is` / `mustbe` にも
    ///   `tags.Tag` が来るので、`value_is_type` が `name` と合わせて突き合わせる。表示名（`name`）は変えない。
    pub module_name: Option<Rc<str>>,
    /// **enum のメンバーのクラス**なら、その enum の名前（`enum Color` のメンバーなら `Color`）。
    /// 通常のクラスと、メンバーを持つ enum のクラス自身は `None`。
    ///
    /// ⚠⚠ 「enum のメンバーか」は**このフラグだけで判定する**（等値・ハッシュ・`open()` の引数）。
    ///   以前はクラス名の接頭辞 `enum_item_` で判定していたが、メンバーのクラス名を enum 名に
    ///   揃えると名前では見分けられない（`implementation_plans/enum_member_type_plan.md`）。
    /// ⚠ 等値（`values_eq_at`）とハッシュ（`hash_into`）は**同じ判定**を使うこと。
    ///   ずれると「入れたのに引けない辞書」になる。
    pub enum_of: Option<String>,
    /// `enum` のクラスか（メンバーを `const` のクラス変数に持つ `Mode` そのもの。メンバーのクラスは [`Self::enum_of`]）。
    /// どちらも呼べない（`Mode(1)`・open_bugs.md #43）。
    pub is_enum: bool,
    /// インスタンスをオブジェクトとして扱う組み込みのクラスか（[`BuiltinClass`]・タスク 6-10）。普通のクラスは `Ordinary`。
    pub builtin: BuiltinClass,
    /// `__copy__` / `__freeze__` / 演算子のメソッドを持つかの覚え（[`Self::has_copy_method`] / [`Self::has_freeze_method`] /
    /// [`Self::has_operator_method`]・copy_alloc_speed_plan.md 7-1・speed_plan.md 2-16）。`0` は「まだ調べていない」で、初めて聞かれたときに `methods` から求める。
    ///
    /// ⚠ 作るときに決めず**遅れて求める**のは、`ClassValue` を作る場所が多く（`..synthetic(..)` で既定を受ける
    ///   リテラルが十数か所）、`methods` を詰める場所ごとにフラグも合わせるとずれうるため。`methods` は `Rc` に
    ///   入れた後は変えない（作る途中のクラスにフラグを聞く者はいない）ので、一度求めた答えは変わらない。
    /// ⚠ 以前は複製・束縛のフリーズのたびに名前で引いていた（`methods` の SipHash・コンパイル済みの
    ///   `let v = Vec3(..)` の繰り返しで約 1 割）。
    pub hook_bits: std::cell::Cell<u8>,
    /// 生成と例外の送出で使うスロットの番号（[`ClassSlots`]・speed_plan.md 2-28）。`hook_bits` と同じく、初めて聞かれたときに求める。
    pub slot_cache: std::cell::OnceCell<Box<ClassSlots>>,
}

/// クラスのスロットの番号のうち、生成と例外の送出で毎回引いていたもの（speed_plan.md 2-28）。⚠ 以前は名前の表を、生成のたびに既定値の
/// 数だけ、送出のたびに 8 回引いていた（`Error::file` と `file` は同じスロットなので 2 回ずつ書いてもいた）。
#[derive(Debug)]
pub struct ClassSlots {
    /// `field_defaults` の k 番目のスロット（無ければ `None`）
    pub defaults: Vec<Option<usize>>,
    /// 送出が書く位置のスロット（`file` / `line` / `col` / `code_context` と、`Error::` の付いた別名）。同じスロットは 1 回だけ
    pub file: Vec<usize>,
    pub line: Vec<usize>,
    pub col: Vec<usize>,
    pub code_context: Vec<usize>,
    /// 例外の `message` / `args` のスロット
    pub message: Option<usize>,
    pub args: Option<usize>,
    /// 既定値を `store_field` の確かめ（型・昇格）なしで入れてよいか（どの既定値もスロットの型そのもの・boxed レイアウト）
    pub defaults_trusted: bool,
    /// 位置のスロット（`str` / `int`）と `message`（`str`）・`args` へ確かめなしで入れてよいか
    pub exc_trusted: bool,
    /// メソッドもクラス変数も持たない組み込みの例外（`OSError` の系統を除く）: 生成は引数を `args` と `message` にするだけ
    pub plain_exception: bool,
    /// パーサが合成した `__init__` を呼ばずに格納する計画（native_object_access_plan.md 10-3・D-11。`None` = 直接格納しない）。
    /// ⚠ 以前はインタープリタの表をクラスの番号で引いていた（speed_plan.md 3-5）。
    pub(crate) auto_init: Option<Box<crate::interpreter::classes::AutoInitPlan>>,
    /// 手で書いた `__init__` が写さずに受け取れる仮引数（open_bugs.md の #58）。
    pub(crate) init_moves: Vec<InitMoves>,
}


impl ClassValue {
    /// 呼ぶ側が示す条件を持つメソッド `name` の、条件を実行時に確かめる入口の名前（dependent_types_plan.md の 3-4）。
    /// 依存型の構文を読んでいなければ、表を引かない。
    pub(crate) fn checked_entry(&self, name: &str) -> Option<String> {
        self.entry_named(crate::dep_syntax::CHECKED, name)
    }

    /// 型に `<| |>` を持つ `mut` フィールド `name` の、長さを確かめてから書く入口の名前。
    pub(crate) fn checked_setter(&self, name: &str) -> Option<String> {
        self.entry_named(crate::dep_syntax::CHECKED_SET, name)
    }

    fn entry_named(&self, prefix: &str, name: &str) -> Option<String> {
        if !crate::dep_syntax::seen() {
            return None;
        }
        Some(format!("{prefix}{name}")).filter(|n| self.methods.contains_key(n))
    }

    /// 型検査が使う名前（`m.Box[int]`。メインと組み込みのクラスは素の名前）。
    pub(crate) fn qualified_name(&self) -> String {
        let name = self.instance_name.as_deref().unwrap_or(&self.name);
        self.module_name.as_deref().map_or_else(|| name.to_string(), |m| format!("{m}.{name}"))
    }

    /// インスタンスがメンバー `name`（フィールド・メソッド・`gen` のメソッド）を持つか（protocol の必須メンバーの照合）。
    /// ⚠ 以前は `gen` のメソッドを見ず、`gen __iter__` を持つクラスの `x is Iterable` が、型検査は通るのに偽だった
    ///   （open_bugs.md の #89・2026-12-23）。
    pub(crate) fn has_member(&self, name: &str) -> bool {
        self.field_index.contains_key(name) || self.methods.contains_key(name) || self.gen_methods.contains_key(name)
    }

    /// このクラスが `type_name` か、その派生か（`except` の照合・`x is T`・フィールドの型検査）。
    ///
    /// ⚠⚠ **`Exception` はすべての例外の基底**（フェーズ10 10-19・Python と同じ）。組み込みの例外
    ///   （`ValueError` など）も、`Error` を実装した利用者の例外（`class MyErr(Error)`）も `Exception` の派生。
    ///   以前は組み込みの例外の基底が `Error`（trait）だけで、`Exception` はその**兄弟**だったため、
    ///   `except Exception` が `RuntimeError` も利用者の例外も捕まえなかった（まとめて捕まえる手段が無かった）。
    /// ⚠ 基底は `bases` を見るだけ（推移をたどらない）。Python のクラスの継承は定義時に祖先まで平坦化して
    ///   載せる（`exec_class_def`）。Arrow のクラスは trait しか継承できない。
    /// ⚠ 組み込みの例外は CPython の階層の祖先を `bases` に持つ（タスク 4-1・`names::BUILTIN_EXCEPTIONS`）。
    ///   `BaseException` を祖先に持つクラス（組み込みと、それを継承した Python のクラス）は `bases` だけで
    ///   答える。`GeneratorExit` は `BaseException` の直下なので `except Exception` では捕まらない（CPython と同じ）。
    /// ⚠ **すべてのクラスは `object` の派生**（タスク 6-10・CPython と同じ。型の判定だけの特例で、`object` の振る舞いは
    ///   引き継がない）。値の側の `x is object` は `primitive_ann_matches` が全部の値で真にする。
    pub(crate) fn is_a(&self, type_name: &str) -> bool {
        if type_name == "object" || self.name == type_name || self.bases.iter().any(|b| b == type_name) {
            return true;
        }
        if self.name == "BaseException" || self.bases.iter().any(|b| b == "BaseException") {
            return false;
        }
        // 利用者の例外（`class MyErr(Error)`）は `Exception`（とその上の `BaseException`）の派生。
        matches!(type_name, "Exception" | "BaseException")
            && (self.is_exception || self.bases.iter().any(|b| b == "Error" || b == "Exception"))
    }

    /// この型の値のクラスの型記述子。`enum` は、`Color` そのものとメンバー（`Color.RED`）のクラスが別のクラス（[`Self::enum_of`]）。
    pub(crate) fn instance_desc(&self) -> super::ClassPtr {
        let member = self.class_vars.values().filter(|_| self.is_enum).find_map(|v| match v {
            Value::Instance(i) => Some(i.borrow().class().desc),
            _ => None,
        });
        member.unwrap_or(self.desc)
    }

    /// 合成クラス（組み込み型・`enum` の実体型・`new_type` ラッパー等）の**土台**（#80）。
    ///
    /// `name` とクラスの型記述子（`desc`）だけを受け取り、残りは「空」の既定値で埋める。
    /// 呼び出し側は `ClassValue { field_index, .., ..ClassValue::synthetic(name, id) }` の形で
    /// **既定と違うところだけ**を書く。
    ///
    /// ⚠⚠ **`Default` は実装しない。** `..Default::default()` を許すと
    /// 「フィールドを足したら各所で考える」強制が消えるため。
    /// `ClassValue` にフィールドを足すと**まずここがコンパイルエラーになる**（#59 と同じ仕掛け）。
    /// ⇒ 既定値を決める場所が 1 つに定まる。**`..` を書き足して黙らせないこと。**
    ///
    /// ⚠ exhaustive なリテラルは **src に 2 つだけ**で、答える問いが違う:
    /// ここは「**合成クラスの既定値は何か**」、[`Self::deep_clone`] は
    /// 「**そのフィールドはどう深いコピーを作るか**」。フィールドを足すと両方が止まる。
    ///
    /// ⚠ 型記述子を**引数で受ける**のは、組み込みのクラス（`ClassPtr::builtin`・鍵ごとに 1 つ）と利用者のクラス
    /// （`ClassPtr::new_user`・定義ごとに新しい）を呼ぶ側が選ぶため。
    pub fn synthetic(name: impl Into<String>, desc: super::ClassPtr) -> ClassValue {
        ClassValue {
            name: name.into(),
            desc,
            bases: vec![],
            methods: Default::default(),
            gen_methods: Default::default(),
            field_defaults: vec![],
            class_vars: Default::default(),
            field_mutability: Default::default(),
            field_index: Default::default(),
            field_count: 0,
            field_mutability_vec: vec![],
            field_tags: vec![],
            field_checks: vec![],
            field_access: Default::default(),
            method_access: Default::default(),
            static_method_names: Default::default(),
            self_static_names: Default::default(),
            class_method_names: Default::default(),
            static_vars: Default::default(),
            static_types: Default::default(),
            new_type_base: None,
            new_type_parent: None,
            is_exception: false,
            raw_layout: None,
            slot_descs: Rc::from(Vec::new()),
            c_struct: None,
            instance_name: None,
            module_name: None,
            enum_of: None,
            is_enum: false,
            builtin: BuiltinClass::Ordinary,
            hook_bits: std::cell::Cell::new(0),
            slot_cache: std::cell::OnceCell::new(),
        }
    }

    const HOOKS_KNOWN: u8 = 1;
    const HOOK_COPY: u8 = 2;
    const HOOK_FREEZE: u8 = 4;
    const HOOK_OPERATOR: u8 = 8;
    const HOOK_CAST: u8 = 16;

    /// [`ClassSlots`] を（まだなら `field_index` から求めて）返す。`field_index` は `Rc` に入れた後は変えない。
    pub(crate) fn slots(&self) -> &ClassSlots {
        self.slot_cache.get_or_init(|| {
            let both = |name: &str| -> Vec<usize> {
                let mut v: Vec<usize> = [name.to_string(), format!("Error::{name}")]
                    .iter()
                    .filter_map(|k| self.field_index.get(k.as_str()).copied())
                    .collect();
                v.dedup();
                v
            };
            Box::new(ClassSlots {
                defaults: self.field_defaults.iter().map(|(n, _, _)| self.field_index.get(n.as_str()).copied()).collect(),
                file: both("file"),
                line: both("line"),
                col: both("col"),
                code_context: both("code_context"),
                message: self.field_index.get("message").copied(),
                args: self.field_index.get("args").copied(),
                defaults_trusted: self.raw_layout.is_none()
                    && self.field_defaults.iter().all(|(n, v, _)| {
                        self.field_index.get(n.as_str()).is_some_and(|&i| self.value_fits_exactly(i, v))
                    }),
                exc_trusted: self.raw_layout.is_none() && {
                    use crate::vm::op::TypeTag;
                    let tag_is = |name: &str, ok: &[TypeTag]| {
                        [name.to_string(), format!("Error::{name}")].iter().all(|k| {
                            self.field_index.get(k.as_str()).is_none_or(|&i| {
                                let t = self.field_tags.get(i).copied().unwrap_or(TypeTag::Other);
                                ok.contains(&t)
                            })
                        })
                    };
                    let text = [TypeTag::Str, TypeTag::Any, TypeTag::Other];
                    let int = [TypeTag::Int, TypeTag::Any, TypeTag::Other];
                    tag_is("file", &text) && tag_is("code_context", &text) && tag_is("message", &text)
                        && tag_is("line", &int) && tag_is("col", &int)
                        && self.field_index.get("args").is_none_or(|&i| {
                            matches!(self.field_tags.get(i), None | Some(TypeTag::Any | TypeTag::Other))
                                && !matches!(self.field_checks.get(i), Some(FieldCheck::Class { .. } | FieldCheck::Trait(_) | FieldCheck::Protocol(_)))
                        })
                },
                plain_exception: self.is_exception
                    && self.methods.is_empty()
                    && self.gen_methods.is_empty()
                    && self.class_vars.is_empty()
                    && matches!(self.builtin, BuiltinClass::Ordinary)
                    && !self.field_index.contains_key("errno")
                    && (self.name == "BaseException" || self.bases.iter().any(|b| b == "BaseException")),
                auto_init: crate::interpreter::Interpreter::build_auto_init_plan(self),
                init_moves: crate::interpreter::classes::init_moves_of(self),
            })
        })
    }

    /// 値 `v` をスロット `idx` へ入れるとき、`store_field` の確かめを通り、そのままの値で入るか（昇格しない・インスタンスでない）。
    fn value_fits_exactly(&self, idx: usize, v: &Value) -> bool {
        use crate::vm::op::TypeTag;
        let tag = self.field_tags.get(idx).copied().unwrap_or(TypeTag::Other);
        match (tag, v) {
            (_, Value::Instance(_)) => false,
            (TypeTag::Any | TypeTag::Other, _) => true,
            (TypeTag::Int | TypeTag::UInt, Value::Int(_)) => true,
            (TypeTag::Float, Value::Float(_)) | (TypeTag::Str, Value::Str(_)) | (TypeTag::Bool, Value::Bool(_)) => true,
            _ => false,
        }
    }

    /// [`Self::hook_bits`] を（まだなら `methods` から求めて）返す。
    fn hooks(&self) -> u8 {
        let bits = self.hook_bits.get();
        if bits != 0 {
            return bits;
        }
        let mut bits = Self::HOOKS_KNOWN;
        if self.methods.contains_key("__copy__") {
            bits |= Self::HOOK_COPY;
        }
        if self.methods.contains_key("__freeze__") {
            bits |= Self::HOOK_FREEZE;
        }
        if crate::interpreter::ops::OPERATOR_METHODS.iter().any(|m| self.methods.contains_key(*m)) {
            bits |= Self::HOOK_OPERATOR;
        }
        if self.methods.keys().any(|m| m.starts_with("__cast__[")) {
            bits |= Self::HOOK_CAST;
        }
        self.hook_bits.set(bits);
        bits
    }

    /// 二項演算のメソッド（`__add__` / `__eq__` / `__radd__` …・`ops::OPERATOR_METHODS`）を 1 つでも持つか
    /// （`Interpreter::binop_by_dunders`）。
    pub(crate) fn has_operator_method(&self) -> bool {
        self.hooks() & Self::HOOK_OPERATOR != 0
    }

    /// `__copy__` を持つか（引数なしで呼べるかは見ない。呼ぶ側が候補を選ぶ・`Interpreter::copy_value_uncounted`）。
    pub(crate) fn has_copy_method(&self) -> bool {
        self.hooks() & Self::HOOK_COPY != 0
    }

    /// `__cast__[T]` をどれか 1 つでも持つか（`Interpreter::may_cast_on_bind`）。
    pub(crate) fn has_cast_method(&self) -> bool {
        self.hooks() & Self::HOOK_CAST != 0
    }

    /// このクラスが、クラス `base` から（途中に別の `new_type` をはさんでも）作った `new_type` か（open_bugs.md #91）。
    ///
    /// 例: `new_type Pos: Vec2`・`new_type P3: Pos` の `P3` は、`Pos` と `Vec2` のどちらにも真。
    pub(crate) fn is_new_type_of(&self, base: super::ClassPtr) -> bool {
        self.new_type_parent.as_ref().is_some_and(|p| p.descs.contains(&base))
    }

    /// このクラスが、組み込みの型 `t`（`is` / `isinstance` に書いた名前）から作った利用者の `new_type` か（open_bugs.md #91）。
    ///
    /// ⚠ 組み込みの `new_type`（`Path` など）と、それから作ったものは偽（`Path` は `str` とは別の型のまま）。
    /// 例: `new_type Meter: float` の `Meter` は `float` に真。`new_type Ids: list[int]` は `list` に真。
    pub(crate) fn is_new_type_of_builtin(&self, t: &str) -> bool {
        let Some(base) = self.new_type_base.as_deref().filter(|_| self.is_user_new_type()) else { return false };
        !self.new_type_parent.as_ref().is_some_and(|p| p.descs.iter().any(|d| d.is_builtin()))
            && crate::builtin_names::builtin_type_covers(t, base)
    }

    /// 利用者の `new_type` か（組み込みの `Path` などは偽）。親の型を期待する所へ入れると、親の型の値に替わる。
    pub(crate) fn is_user_new_type(&self) -> bool {
        (self.new_type_base.is_some() || self.new_type_parent.is_some()) && !crate::builtin_names::is_builtin_new_type(&self.name)
    }

    /// `__freeze__` を持つか（`Interpreter::apply_freeze_to_value`）。
    pub(crate) fn has_freeze_method(&self) -> bool {
        self.hooks() & Self::HOOK_FREEZE != 0
    }

    /// Create a fully independent deep copy of this ClassValue (no shared Rcs).
    ///
    /// ⚠ 値として返すコピー（`Rc` に入れる前）なので、[`class_copy_session`] の表には入れない。`static mut` の中の自分のクラスの
    ///   インスタンスは、表に入れた別のコピー（[`Self::deep_clone_rc`]）を指す。スレッドへ送る値は [`Self::deep_clone_rc`] を使う。
    pub fn deep_clone(&self) -> ClassValue {
        class_copy_session(|| {
            let copy = self.copy_shell();
            self.fill_static_copies();
            copy
        })
        .0
    }

    /// スレッドへ送るディープコピー（open_bugs.md #79 / #81）。同じ [`class_copy_session`] の中では、同じ型記述子のクラスは 1 回だけ写し、
    /// 2 回目からは同じコピーを返す。⚠ 以前はインスタンスを 1 つ写すたびにクラス（と `static mut` の中身）を写していたので、
    /// `static mut` が自分のクラスのインスタンスを持つと、クラス → `static mut` → インスタンス → クラス .. とコピーが終わらず、
    /// タスクを出すだけでスタックがあふれた（#81）。コピーは `static mut` を空にして作り、表に入れてから中身を写す
    /// （中身のインスタンスは表のコピーを指す）。
    pub fn deep_clone_rc(&self) -> Rc<ClassValue> {
        class_copy_session(|| {
            let key = self.desc.addr();
            if let Some(c) = CLASS_COPIES.with(|s| s.borrow().as_ref().and_then(|s| s.copies.get(&key).cloned())) {
                return c;
            }
            let copy = Rc::new(self.copy_shell());
            CLASS_COPIES.with(|s| {
                if let Some(s) = s.borrow_mut().as_mut() {
                    s.copies.insert(key, copy.clone());
                    s.made.push(copy.clone());
                }
            });
            self.fill_static_copies();
            copy
        })
        .0
    }

    /// [`Self::copy_shell`] で作ったコピーの `static mut` に、このクラスの中身のディープコピーを入れる。
    fn fill_static_copies(&self) {
        for cell in self.static_vars.values() {
            fill_static_cell(cell);
        }
    }

    /// `static mut` の中身（`None`）のほかを深く写したクラス（[`Self::deep_clone`] / [`Self::deep_clone_rc`] が中身を入れる）。
    fn copy_shell(&self) -> ClassValue {
        let methods = self
            .methods
            .iter()
            .map(|(k, overloads)| {
                let new_overloads = overloads
                    .iter()
                    .map(|rc| {
                        Rc::new(FnValue {
                            native: Default::default(),
                            capture_plan: Default::default(),
                            closure: rc.closure.as_deref().cloned().map(Rc::new),
                            globals: rc.globals,
                            // クラスのメソッドは `owner_class` を持たない（`self` か呼び出したクラスが文脈）。
                            owner_class: None,
                            name: rc.name.clone(),
                            params: crate::template_subst::unshare_params(&rc.params),
                            // ⚠ **`Rc` を clone してはいけない**（#45/#15）。`ClassValue::deep_clone`
                            // はスレッド送出経路で使われるので、中身を複製して独立させる。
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
                    .collect();
                (k.clone(), new_overloads)
            })
            .collect();

        let gen_methods = self
            .gen_methods
            .iter()
            .map(|(k, rc)| {
                (
                    k.clone(),
                    Rc::new(GeneratorFnValue {
                        globals: rc.globals,
                        owner_class: None,
                        name: rc.name.clone(),
                        params: crate::template_subst::unshare_params(&rc.params),
                        body: crate::template_subst::unshare_stmts(&rc.body),
                        captured_env: deep_clone_captured_env(&rc.captured_env),
                        qualname: rc.qualname.as_deref().map(Rc::from),
                        group: None,
                        closure: rc.closure.as_deref().cloned().map(Rc::new),
                    }),
                )
            })
            .collect();

        let class_vars = self
            .class_vars
            .iter()
            .map(|(k, v)| (k.clone(), v.deep_clone()))
            .collect();
        // 中身は呼ぶ側が入れる（`fill_static_copies`・自分のクラスのインスタンスを持つと輪になる・#81）
        let static_vars = self.static_vars.iter().map(|(k, cell)| (k.clone(), static_cell_copy(cell))).collect();
        let field_defaults = self
            .field_defaults
            .iter()
            .map(|(n, v, m)| (n.clone(), v.deep_clone(), *m))
            .collect();

        ClassValue {
            name: self.name.clone(),
            // コピーも同じクラス（型記述子は作った後は変えず、スレッドをまたいで共有できる）
            desc: self.desc,
            bases: self.bases.clone(),
            methods,
            gen_methods,
            field_defaults,
            class_vars,
            field_mutability: self.field_mutability.clone(),
            field_index: self.field_index.clone(),
            field_count: self.field_count,
            field_mutability_vec: self.field_mutability_vec.clone(),
            field_tags: self.field_tags.clone(),
            // ⚠ `FieldCheck` の `Rc<str>` / `Rc<[String]>` も作り直す（7-26・#15 と同じ。コピーはスレッドへ送られる）
            field_checks: self.field_checks.iter().map(FieldCheck::unshared).collect(),
            field_access: self.field_access.clone(),
            method_access: self.method_access.clone(),
            static_method_names: self.static_method_names.clone(),
            self_static_names: self.self_static_names.clone(),
            class_method_names: self.class_method_names.clone(),
            static_vars,
            static_types: self.static_types.iter().map(|(k, t)| (k.clone(), t.unshared())).collect(),
            new_type_base: self.new_type_base.clone(),
            new_type_parent: self.new_type_parent.clone(),
            is_exception: self.is_exception,
            // ⚠ `Rc<RawLayout>` も作り直す（7-26）。`c_struct` は `Arc` なので共有してよい（中身は読むだけ）
            raw_layout: self.raw_layout.as_ref().map(|l| Rc::new((**l).clone())),
            slot_descs: Rc::from(&*self.slot_descs),
            c_struct: self.c_struct.clone(),
            instance_name: self.instance_name.clone(),
            // ⚠ `Rc` をスレッドへ持ち出さない（#15）。
            module_name: self.module_name.as_deref().map(Rc::from),
            enum_of: self.enum_of.clone(),
            is_enum: self.is_enum,
            builtin: self.builtin,
            // コピーのスレッドで求め直す（`methods` は同じなので写してもよいが、0 なら誰が作っても正しい）
            hook_bits: std::cell::Cell::new(0),
            slot_cache: std::cell::OnceCell::new(),
        }
    }
}
