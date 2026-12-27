// vm/chunk.rs — コンパイル済み関数の実行表現（Phase V, V-A）。

use crate::ast::AttrCache;
use crate::ast::Stmt;
use crate::interpreter::Value;
use crate::token::Span;

use super::op::Op;

/// `target <- async->T: body` の VM 表現（タスク #9）。`AsyncSubmit(idx)` op が参照する。
/// `body` は非同期タスクの AST（別スレッドでツリーウォーク実行される）。`captures` は本体が参照する
/// enclosing フレームの `(変数名, slot, is_mutable)`（実行時に frame から値を読んで env を組む）。
/// 定義サイトごとに共有する、コンパイル済みクロージャ本体（#30）。
///
/// `Op::MakeFn` はクロージャ**実体**ごとに新しい `FnValue` を作るので、`FnValue` の
/// アドレスをキーにする `Interpreter::vm_chunks` では**実体ごとに再コンパイル**していた
/// （実測 **2.3µs/実体** ＝ クロージャ呼び出し約 8 回分）。本体は `ChunkFnDef`（＝定義サイト）
/// ごとに 1 つで足りるので、ここに持たせて全実体で共有する。
///
/// **実体に依らないことの根拠**（`compile_fn` の入力が定義サイトで決まること）:
/// - `params` / `body` は `ChunkFnDef` の値そのもの。
/// - キャプチャ名の集合は `captures` / `cell_captures` / `static_captures` で固定。
/// - slot 採番は `capture_names.sort()` 済みで **`captured_env`（HashMap）の反復順に依存しない**。
/// - 束縛は `bind_captures` が**名前で引く**ので、slot 番号が実体間で共有されても正しい。
///
/// ⚠ 注釈テーブル（`Interpreter::annotations`）だけは入口によって差し替わりうる（REPL）ので、
/// コンパイル時のものを一緒に覚えて**違えば作り直す**（`Rc::ptr_eq` 1 回）。
/// ⚠ **生ポインタではなく `Rc` を保持する**。生ポインタだと古い表が解放されたあと
/// アロケータが同じアドレスを再利用し、**別の表で当たったと誤判定する**
/// （最上位 Chunk キャッシュが `Stmt` のアドレスで踏んだのと同じ形・#36）。
/// `Rc` を持っている間はその表が解放されないので、この誤判定が原理的に起きない。
/// ⚠ **スレッドへ送る `deep_clone` では共有しない**（`Rc` の参照カウントは非アトミック・#15）。
#[derive(Clone, Default)]
pub struct SharedFnChunk(std::rc::Rc<std::cell::RefCell<Option<CachedFnChunk>>>);

/// [`SharedFnChunk`] の弱い参照（[`SharedFnChunk::downgrade`]）。
pub struct WeakFnChunk(std::rc::Weak<std::cell::RefCell<Option<CachedFnChunk>>>);

struct CachedFnChunk {
    /// コンパイル時の注釈テーブル。**アドレス再利用を防ぐため `Rc` ごと保持する**。
    annot: std::rc::Rc<crate::type_check::AstAnnotations>,
    /// `None` = このクロージャは VM に載らないと判明済み（再挑戦しない）。
    chunk: Option<std::rc::Rc<Chunk>>,
}

impl SharedFnChunk {
    /// キャッシュを引く。`None` = 未コンパイル、または注釈が差し替わっていて使えない。
    /// `Some(inner)` の `inner` が `compile_fn` の結果（`None` = 非対応）。
    pub fn lookup(
        &self,
        annot: &std::rc::Rc<crate::type_check::AstAnnotations>,
    ) -> Option<Option<std::rc::Rc<Chunk>>> {
        match &*self.0.borrow() {
            Some(c) if std::rc::Rc::ptr_eq(&c.annot, annot) => Some(c.chunk.clone()),
            _ => None,
        }
    }

    /// 定義サイトを指す弱い参照（呼び出しの場所の照合の結果が、どの定義のものかを覚える・speed_plan.md 3-10）。
    /// ⚠ `Weak` は確保した領域を手放さないので、覚えている間は同じポインタが別の定義に使い回されない。
    pub fn downgrade(&self) -> WeakFnChunk {
        WeakFnChunk(std::rc::Rc::downgrade(&self.0))
    }

    /// `w` がこの定義サイトを指すか。
    pub fn is(&self, w: &WeakFnChunk) -> bool {
        std::ptr::eq(std::rc::Rc::as_ptr(&self.0), w.0.as_ptr())
    }

    /// コンパイル結果を覚える（非対応＝`None` も覚えて再挑戦を防ぐ）。
    pub fn store(
        &self,
        annot: std::rc::Rc<crate::type_check::AstAnnotations>,
        chunk: Option<std::rc::Rc<Chunk>>,
    ) {
        *self.0.borrow_mut() = Some(CachedFnChunk { annot, chunk });
    }
}

// `Chunk` は `Debug` を実装しないので手書きする（`ChunkFnDef` の derive を保つため）。
impl std::fmt::Debug for SharedFnChunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = match &*self.0.borrow() {
            None => "uncompiled",
            Some(c) if c.chunk.is_some() => "compiled",
            Some(_) => "ineligible",
        };
        write!(f, "SharedFnChunk({state})")
    }
}

/// 入れ子 `fn` 定義 1 件ぶんのデータ（#27・`Op::MakeFn`）。
#[derive(Debug, Clone)]
pub struct ChunkFnDef {
    pub name: String,
    pub params: Vec<crate::ast::Param>,
    /// 入れ子 `fn` の本体。**`Rc` で持つ**（#45）。`Op::MakeFn` は実体ごとに
    /// この `Rc` を clone するだけなので、クロージャ生成から**AST の複製が消える**。
    /// ⚠ **スレッドへ送る `deep_clone` では共有しない**（参照カウントが非アトミック・#15）。
    pub body: std::rc::Rc<[Stmt]>,
    pub return_type: Option<String>,
    /// **ジェネレータ定義か**（bug_fix.md B13 段階 E）。
    ///
    /// ⚠ 入れ子 `gen` は入れ子 `fn` と**捕捉の集め方が完全に同じ**（不変は slot、可変はセル、
    /// `static mut` は span キーのセル）なので、別の表と op を作らずこのフラグで分ける。
    /// 違うのは最後の 1 行 —— `FnValue` を作るか `GeneratorFnValue` を作るか、だけ。
    pub is_generator: bool,
    /// 生成した関数値を書き込む slot（リゾルバの base slot と同じ番号）。
    pub slot: u16,
    /// キャプチャする外側ローカル（名前, slot）。**不変な変数だけ**（#27）。
    /// 生成時点の値を複製して `CapturedVar::Immutable` にする。
    pub captures: Vec<(String, u16)>,
    /// `captures` のうち、取り込むときに写すもの（`for` のループ変数・open_bugs.md #56）。ループ変数は容器の要素を共有していて
    /// （`for v in xs`）、容器はあとで変わりうるので、`let b = v` と同じく写す（known_bugs.md #59）。ほかの不変な変数は
    /// 値が変わらないので写さない。
    pub copy_captures: Vec<String>,
    /// 可変キャプチャ（名前, **外側フレームのセル index**）（#27-d 段階 2b）。
    /// `CapturedVar::Mutable(cell)` としてセルを**共有**する（ツリーウォークの
    /// `capture_env` が `Var::Mutable` → `Var::Cell` へ昇格するのと同じ効果）。
    pub cell_captures: Vec<(String, u16)>,
    /// `static mut` のキャプチャ（名前, 宣言位置の span index）（#27-d 段階 2b）。
    /// セルは `Interpreter::static_cells` にあるので、実行時に span をキーに引いて共有する。
    pub static_captures: Vec<(String, u32)>,
    /// この定義サイトから作られた**全クロージャ実体で共有**するコンパイル済み本体（#30）。
    pub compiled: SharedFnChunk,
    /// 作る関数の `__qualname__`（`outer.<locals>.inner`・python_builtins_plan.md のタスク 1-14）。
    ///
    /// ⚠ コンパイラは外側の関数の名前を知らないので `None` で積み、外側の本体をコンパイルした呼び出し側が
    ///   [`Chunk::set_nested_qualnames`] で埋める。最上位の文の Chunk では `None` のまま（名前と同じ。
    ///   CPython も最上位の `if` の中の `def` は名前だけ）。
    pub qualname: Option<std::rc::Rc<str>>,
    /// **続けて定義した入れ子の関数の組**のメンバーの名前（並び順・自分を含む・name_scope_plan.md の 3-3）。
    /// 組でなければ空。`Op::MakeFn` は、捕捉のうち自分の名前を `CapturedVar::SelfFn`、組の相手を
    /// `CapturedVar::Sibling` にする（値を写さない・`Rc` の循環を作らない）。
    pub group: std::rc::Rc<[String]>,
    /// 組の**最後の**メンバーだけが持つ: 組の最初のメンバーの `fn_defs` の添字。この `MakeFn` が組を繋ぐ
    /// （`run.rs` の `link_fn_group`）。
    pub group_first: Option<u32>,
    /// 枠に今ある同名の関数と**多重定義にまとめるか**（同じブロックで先に書いた同名の `fn` があるとき・known_bugs.md #42）。
    /// ⚠ 以前は枠の値だけを見てまとめていたので、ループの中で定義した関数が毎回、前の反復の関数と多重定義になり、
    ///   呼ぶと最初の反復の関数が選ばれた（反復の数に比例して遅くもなった）。並んだ別のブロックの同名の関数も同じ。
    pub merge: bool,
}

/// 関数本体の `enum` 定義 1 件（#68）。`Op::EnumDef(idx)` が参照する。
///
/// 明示の値の式は関数の本体の式としてコンパイルし、値を書いた順にスタックへ積む（関数のローカルを読める）。
/// ⚠ 以前は式の AST を持って `eval_definition_expr` で評価していたので、ローカルを読むと `NameError` になった（open_bugs.md #133）。
pub struct ChunkEnumDef {
    /// 列挙型の名前。メンバーのクラスも同じ名前になる（`build_enum_classes`）。
    pub name: String,
    /// `(バリアント名, 明示の値があるか)` の列。
    pub variants: Box<[(String, bool)]>,
    /// 組み立てた `Name` クラスを書き込む slot（リゾルバの base slot と同じ番号）。
    pub slot: u16,
}

/// `let a, let b = <右辺>` の `let` の要素の束縛（`let x = <右辺>` と同じ判断・`let_bind`）。
#[derive(Debug, Clone, Copy)]
pub enum LetShare {
    /// 右辺は書き換えられない名前・リテラル: 共有する
    Share,
    /// 右辺は書き換えられうる（`mut` の名前・式）: 写して凍らせる
    Copy,
    /// 可変性が実行時にしか分からない大域の名前（名前の表の番号）
    FromName(u32),
}

impl LetShare {
    /// 実行時に、共有してよいか。
    pub fn shares(self, interp: &crate::interpreter::Interpreter, names: &[String]) -> bool {
        match self {
            LetShare::Share => true,
            LetShare::Copy => false,
            LetShare::FromName(i) => interp.vm_global_is_mutable(&names[i as usize]) == Some(false),
        }
    }
}

/// `大域の名前.属性` を読む場所 1 つ分（`Operand::Member`・speed_plan.md 3-14）。
///
/// - `global`: 大域の名前（`Chunk::global_refs` の番号・スロットの番号も覚える）
/// - `attr`: 属性の名前（`Chunk::names` の番号）
/// - `class_addr` / `at`: 大域の値がクラスで、属性が `const` のクラス変数・enum のメンバーだったときの、クラスの型記述子のポインタ（`ClassPtr::addr`・0 なら空）と
///   `ClassValue::class_vars` の番号。大域のスロットが同じクラスを指す間だけ使う（`Interpreter::class_member_at`）
pub struct GlobalMember {
    pub global: u32,
    pub attr: u32,
    pub class_addr: std::cell::Cell<usize>,
    pub at: std::cell::Cell<u32>,
}

/// `let a, b = t` 1 件ぶんの分解情報（#27-c）。
pub struct TupleDecl {
    /// 束縛先が全部この関数の中（`slots` が空でない）で、`Wildcard` が無い（値の数が `targets` と同じでなければエラー・
    /// speed_plan.md 3-7）。
    pub exact: bool,
    /// `let` の要素を共有するか写すか（known_bugs.md #59 の ②）。
    pub share: LetShare,
    pub targets: Vec<crate::ast::TupleTarget>,
    /// 各ターゲットの格納先 slot（`Wildcard` と最上位宣言は `None`）。
    ///
    /// **空 Vec なら最上位**（`declare_var` でグローバルを宣言する）。空でなければ
    /// `targets` と同じ長さで、フラットフレームの slot へ直接書く。
    /// 入れ子の宣言は `collect_nested_decls` が slot を割り当てるので、この 2 つで
    /// 「最上位の宣言文」と「制御フロー内の宣言」を区別できる。
    pub slots: Vec<Option<u16>>,
    /// 各ターゲットの格納先のセル（入れ子の `fn` に可変に捕捉された名前・`slots` と同じ長さ）。
    pub cells: Vec<Option<u16>>,
}

/// キーワード/可変長引数つき呼び出し 1 件ぶんの情報（#27-c）。`Op::CallKw(idx)` が参照する。
///
/// `Op::Call` は (argc, mut_mask, name, span, node_id) で既に 20 バイト＝最大 variant なので、
/// 引数名を足すと**全命令が太る**。稀な形なので副表へ逃がしてある（`ffi_call_info` と同じ判断）。
pub struct KwCall {
    pub argc: u16,
    pub mut_mask: u32,
    /// 呼び先の表示名（トレースバック用）。
    pub name_idx: u32,
    pub span_idx: u32,
    pub node_id: u32,
    /// 各引数の名前。`None` = 位置引数、`Some("...")` = 可変長（値はリストに畳んである）。
    /// 長さは `argc` と一致する。
    pub arg_names: Vec<Option<String>>,
    /// 呼び先の型が静的に分からず、引数を呼ぶときに照らすか（`AstAnnotations::untyped_calls`・open_bugs.md の #200）。
    pub untyped: bool,
    /// 呼び出しの場所の照合の結果（speed_plan.md 3-10）: 呼ぶ関数の定義サイトと、仮引数 i へ渡す引数の番号（書いた順・
    /// [`KW_MISSING`] は省いた＝既定値）。最初に呼んだときに作り、同じ定義を呼ぶ間は名前を引き直さない。
    pub plan: std::cell::RefCell<Option<(WeakFnChunk, Box<[u8]>)>>,
}

/// [`Chunk::ns_fns`] の 1 つ: 名前空間の番号（`NamespaceData::id`・object_memory_plan.md 2-10 の ⅳ）と引いた関数。
pub type NsFnCache = std::cell::RefCell<Option<(u64, std::rc::Weak<crate::interpreter::FnValue>)>>;

/// [`Chunk::method_fns`] の 1 つ。
pub type MethodFnCache = std::cell::RefCell<
    Option<(std::rc::Weak<crate::interpreter::ClassValue>, std::rc::Weak<crate::interpreter::FnValue>)>,
>;

/// [`KwCall::plan`] の、引数を渡さない仮引数のフラグ。
pub const KW_MISSING: u8 = u8::MAX;

/// 生成 `C(..)` の引数のうち、その文が書き換える所の今の値（[`Chunk::overwritten_args`]）。
#[derive(Debug, Clone)]
pub struct OverwrittenArgs {
    /// bit i = 引数 i。
    pub mask: u32,
    /// 書き換える所に、利用者のほかのコードから届くか（局所変数でない）。
    pub reachable: bool,
    /// 書き換えるのがフィールドなら、その所。生成の直前に、今のフィールドの値と引数が同じ実体かを確かめる。
    pub field: Option<FieldPlace>,
    /// 書き換える変数の今の値が、右辺の中の入れ子の値にある（`x = T(Wrap(x), 1)`・open_bugs.md の #79）。
    pub nested: Option<Box<NestedOverwrite>>,
}

/// 書き換える変数・フィールドの今の値が、右辺の生成・辞書・リスト・タプルの入れ子の中に 1 回だけある代入の、生成 1 つか辞書のリテラル 1 つ
/// （`vm/compiler/overwritten/nested.rs`・open_bugs.md の #79）。
#[derive(Debug, Clone)]
pub struct NestedOverwrite {
    /// 書き換える所（変数なら、フィールドの列は空）。
    pub place: FieldPlace,
    /// その値を中に持つ引数（生成・bit i = 引数 i）か、値（辞書のリテラル・書いた順）。その値そのものを渡す生成の引数は
    /// [`OverwrittenArgs::mask`]。
    pub inside: u32,
    /// この生成か辞書と、それを囲む生成。どのクラスも、値をフィールドへ入れるだけのときに限る（利用者のコードが走ると、文が終わる前に、変数と共有
    /// している値が見える・`ArgOrigins::kept_by`）。
    pub classes: Vec<Enclosing>,
}

/// 書き換える所の今の値を（中に）持つ引数を受け取る生成 `class(..)`。
#[derive(Debug, Clone)]
pub struct Enclosing {
    pub class: PlaceRoot,
    /// その引数の番号と、引数の数（積む順）。
    pub arg: u32,
    pub n_args: u32,
}

/// 変数からフィールドをたどった所（`self.table.head` なら `root` = `self`・`path` = `["table", "head"]`）。
#[derive(Debug, Clone)]
pub struct FieldPlace {
    pub root: PlaceRoot,
    pub path: Vec<String>,
}

/// [`FieldPlace`] のいちばん外の変数。
#[derive(Debug, Clone)]
pub enum PlaceRoot {
    /// 関数の slot。
    Local(u16),
    /// セル変数。
    Cell(u16),
    /// 大域（`scopes[0]`）。
    Global(String),
    /// 名前で引く変数（最上位・モジュールの本体）。
    Name(String),
}

/// native の `mut` ポインタ引数の**書き戻し先**（#48）。`Chunk::wb_targets` の要素。
///
/// ツリーウォークは書き戻し先を「引数式が `Expr::Ident` か」で決め、`assign_var(名前)` で
/// 書いていた（`Interpreter::call_native_function`）。VM は**評価済みの値**で呼ぶので
/// 呼び出し時点に引数式が無く、`dispatch_native_evaled` は
/// 「書き戻し先が判らないので書き戻さない」で通っていた
/// ＝ **`double*` out 引数が黙って書き戻されなかった**（#47 で検出）。
///
/// 引数式はコンパイル時には有るので、**そのとき書き戻し先を確定して副表に置く**。
/// `ffi_call_info` と同じ判断で op には足さない（`Op::Call` は既に最大 variant で、
/// フィールドを増やすと**全命令が太る**）。
pub struct WbCall {
    /// bit i = arg i の書き戻し先が判っている（＝可変な名前付き変数）。
    /// `dispatch_native_evaled_wb` にそのまま渡り、ツリーウォークの
    /// 「引数が名前付き mut 変数のときだけ書き戻す」判定と同じ役割を果たす。
    pub mask: u32,
    /// `(arg index, 書き戻し先)`。`mask` の立っている bit と 1:1 に対応する。
    pub targets: Vec<(u8, WbStore)>,
}

/// 書き戻し先の記憶域（#48）。コンパイラの `StoreTarget` と 1:1 で、
/// 対応する `Op::Store*` と**同じ意味**でなければならない（`vm::run::apply_writeback`）。
///
/// ⚠ `static mut`（`StoreTarget::Static`）は対象外。`Interpreter::static_cells` を
/// span キーで直読みする別経路で、native 書き戻しの実例が無いため記録しない
/// （記録しない＝書き戻さない＝従来どおりで、誤った書き込みは起きない）。
#[derive(Debug, Clone, Copy)]
pub enum WbStore {
    /// VM フレームの slot（`Op::StoreLocal` と同じ）。
    Local(u16),
    /// セル変数（`Op::StoreCell` と同じ）。
    Cell(u16),
    /// `scopes[0]` のグローバル（`Op::StoreGlobal` と同じ）。(name index, キャッシュ枠 index)。
    Global(u32, u32),
    /// 名前で引いて代入（`Op::StoreName` と同じ）。import モジュール本体専用。
    Name(u32),
}

/// `async` のタスクの本体と、送るときに読む外のローカル。
pub struct AsyncBlock {
    pub body: Vec<Stmt>,
    /// (名前, slot, 可変か)
    pub captures: Vec<(String, u16, bool)>,
    /// 本体がメソッドの `Self` を使うか（タスクは段を持たないので、送るときのクラスを名前 `Self` で渡す）
    pub self_class: bool,
    /// 入れ子の関数も捕まえる `mut` の変数の (名前, セルの番号)
    pub cell_captures: Vec<(String, u16)>,
}

/// 文境界の行テーブル（`Chunk::stmt_spans`）の番兵。
///
/// - `NOT_STMT`: その ip は**文の先頭ではない**（大多数の op）。
/// - `STMT_NO_SPAN`: 文の先頭だが、その文は位置情報を持たない
///   （`stmt_location` が `None` を返す種類 — `if`/`while`/`return` 等）。
///   ツリーウォークの `best_span_for` はこの場合 `DebugState::last_span` へフォールバックするので、
///   VM も同じ扱いにする（そうしないと transcript が食い違う）。
pub const NOT_STMT: u32 = u32::MAX;
/// 文の先頭だが位置情報なし（`best_span_for` のフォールバックに委ねる）。
pub const STMT_NO_SPAN: u32 = u32::MAX - 1;

/// 1 関数分のコンパイル結果。`Rc<Chunk>` で関数ごとにキャッシュされる。
///
/// ⚠ **`Compiler` はこの構造体をそのまま組み立てながらコンパイルする**（#66・`CodeBuilder::chunk`）。
/// #66 以前は同じ 17 フィールドが `Compiler` にも並んでいて、`into_chunk` が 1 対 1 で
/// move するだけの 17 行になっていた（＝フィールドを 1 本足すたびに 3 箇所を直していた）。
/// ⇒ **ここにフィールドを足すだけでコンパイラ側は追従する**。`Default` が要るのはそのため。
///
/// ⚠ **コンパイル中は「途中の Chunk」である**。`local_names` / `n_params` /
/// `captured_slots` / `captured_cells` の 4 つだけは入口ごとに違うので
/// `ChunkMeta` が持ち、`into_chunk` が最後に埋める。
#[derive(Default)]
pub struct Chunk {
    /// 関数の名前（`FnValue::name`・トレースバックの枠と `Interpreter::current_call_name`）。最上位・モジュールの本体では空（呼び出しの
    /// 段を持たず、枠の名前は `<module>`）。⚠ 呼んだ式の名前ではない（`cb(1)` でも関数の名前・CPython の `co_name` と同じ）。
    pub fn_name: String,
    /// 命令列。
    pub code: Vec<Op>,
    /// 定数プール（リテラル値）。
    pub consts: Vec<Value>,
    /// 属性名プール（`GetAttr` が参照）。
    pub names: Vec<String>,
    /// 属性アクセスのインラインキャッシュ（R3 と同じ機構を VM 内でも使う）。
    pub attr_caches: Vec<AttrCache>,
    /// `m.f(..)`（名前空間から関数を呼ぶ）の呼び出しの場所に覚えた関数（`names` と同じ順序・speed_plan.md 3-10）:
    /// どの名前空間で引いたかと、引いた関数。どちらも弱い参照（ポインタの使い回しを防ぐ・関数とチャンクの循環を作らない）。
    /// ⚠ 覚えるのは名前空間のコピー（`NamespaceData::members`）から読む名前だけ。`mut` の名前（読むたびに元から引く）は覚えない。
    pub ns_fns: Vec<NsFnCache>,
    /// メソッドの呼び出しの場所に覚えたメソッド（`names` と同じ順序・speed_plan.md 3-10）: レシーバのクラスの値と、そのクラスで選んだ
    /// メソッド（`Interpreter::direct_method` が選んだもの）。どちらも弱い参照。クラスの値は定義の後に変わらない（クラスは trait しか
    /// 継承できず、メンバーは本体で決まる）ので、同じクラスの値なら同じメソッドになる。
    pub method_fns: Vec<MethodFnCache>,
    /// 位置情報プール（`Raise`/`Call`/`CallMethod` が参照。例外・トレースバックの file/line/col）。
    pub spans: Vec<Span>,
    /// **文境界の行テーブル**（#1）。`code` と同じ長さで、`stmt_spans[ip]` は
    /// `NOT_STMT` / `STMT_NO_SPAN` / `spans` への index のいずれか。
    ///
    /// デバッガの文単位ブレークが「この ip は文の先頭か・その位置はどこか」を O(1) で引くために使う。
    /// **通常の実行ループは一切参照しない**（デバッグセッション中の専用ループだけが読む）。
    ///
    /// ⚠ 命令を削除・移動する最適化（[peephole](super::peephole)）は**この表も同時に詰め直す**こと。
    /// ずれると停止位置が別の文にずれる。
    pub stmt_spans: Vec<u32>,
    /// slot → 変数名 のデバッグ名テーブル（V-E。デバッガ REPL 用メタデータ・実行では未使用）。
    /// 消費者は `debugger.rs` の停止時ローカル表示（#1 で配線済み）。
    pub local_names: Vec<String>,
    /// フレームのローカル slot 総数（パラメータ + base ローカル）。
    pub n_locals: usize,
    /// 先頭から何 slot がパラメータか（`self` を含む）。
    /// デバッガが「停止時点で**まだ宣言されていない**ローカル」を隠すのに使う（#1）:
    /// パラメータは入口で束縛済みなので最初から可視、それ以外は Store されるまで不可視。
    pub n_params: usize,
    /// 非同期タスクブロック（`AsyncSubmit(idx)` が参照, タスク #9）。async を含まない関数では空。
    pub async_blocks: Vec<AsyncBlock>,
    /// `LoadGlobal` のグローバル索引キャッシュ（#11）。`(slot_epoch, scopes[0] index)` を焼く。
    pub global_caches: Vec<crate::ast::SlotCache>,
    /// **グローバル参照表**（#70）。要素は `(名前プール index, 索引キャッシュ)`。
    ///
    /// 融合 op（`IntBinGG` / `IntBinGC`）が **u32 1 本**で「どのグローバルか」を指せるようにする副表。
    /// ⚠⚠ op に `(name_idx, cache_idx)` を直接持たせると `Op` が **20 バイトを超えて全命令が太る**
    /// （`op_size_is_pinned` が守っている不変条件）。だから副表へ逃がしてある
    /// — `ffi_call_info` / `wb_targets` と同じ判断。
    ///
    /// ⚠ `global_caches` とは**別の表**（あちらは `LoadGlobal` 専用で name とペアになっていない）。
    pub global_refs: Vec<(u32, crate::ast::SlotCache)>,
    /// メソッド呼び出しの FFI 境界検査用の表示情報（#27-b）。node_id → (表示名 index, span index)。
    ///
    /// **エラーメッセージのためだけ**に要る（`check_ffi_return` の `callee_name` / `call_span`）。
    /// op のオペランドに足すと `Op` のサイズが `Call` を超えて全命令が太るので、
    /// **参照されるのが外部言語レシーバのときだけ**という性質を使って副表に逃がしてある。
    /// これが無いと `L.get_int` が `get_int`、位置が `<unknown>` になり off/auto が食い違う。
    pub ffi_call_info: std::collections::HashMap<u32, (u32, u32)>,
    /// native の `mut` ポインタ引数の書き戻し先（#48）。node_id → [`WbCall`]。
    ///
    /// **引かれるのは「呼び先が実行時に write-back 持ちの `NativeFunction` だった」ときだけ**。
    /// 通常の呼び出しは `is_empty()` の 1 回の判定で素通りする（`Op::Call` は最ホットの
    /// op の 1 つなので、ここに毎回のハッシュ引きを置いてはいけない）。
    ///
    /// ⚠ **キーは node_id**（`ffi_call_info` と同じ）。code index にすると
    /// [peephole](super::peephole) が命令を詰めた瞬間にずれる。
    pub wb_targets: std::collections::HashMap<u32, WbCall>,
    /// 代入 `x = C(.., x, ..)` / `r.f = C(.., r.f, ..)` の呼び出しで、代入先の今の値を渡す引数（open_bugs.md の #6 / #58・2026-12-23）。
    /// キーは node_id。呼び先がクラスのときだけ引く（`ArgOrigins::overwritten`。載せないと、`head = Node(i, head)` のたびに変数と共有していると
    /// みなして連なり全体を写した）。載せる条件は `vm/compiler/overwritten.rs`。
    pub overwritten_args: std::collections::HashMap<u32, OverwrittenArgs>,
    /// 代入先の今の値を中に持つ辞書のリテラル（`Op::BuildDictOver` の番号で引く）。
    pub overwritten_dicts: Vec<NestedOverwrite>,
    /// 入れ子 `fn` 定義（#27）。`Op::MakeFn(idx)` が index で参照する。
    ///
    /// ⚠ **キャプチャを持たない入れ子 `fn` に限る**。コンパイラが
    /// 「自由変数 ∩ 外側の slot = ∅」を確かめてから積むので、生成する `FnValue` の
    /// `captured_env` は**構成上空**になり、ツリーウォークの `capture_env`（外側スコープを
    /// 走査して何も見つからない）と一致する。
    pub fn_defs: Vec<ChunkFnDef>,
    /// 関数本体の `enum` 定義（#68）。`Op::EnumDef(idx)` が index で参照する。
    pub enum_defs: Vec<ChunkEnumDef>,
    /// `mut` と書かない 1 つの変数の `for x in ..` の `Op::ForIter` の位置と、変数の説明（`names` の索引・`for:x`）
    /// （pandas_import_plan.md の D-11・2-10）。`ForIter` は要素が Python のオブジェクトのときだけこれを引き、載っていれば
    /// `TypeError`（[`Op::StoreLocalImplicit`] と同じ規則）。位置の順に並ぶ（コンパイルした順）。
    /// ⚠ 普通の値のループでは引かない（副表にしたのは、全命令を太らせず普通のループに命令を足さないため）。
    pub implicit_for_targets: Vec<(u32, u32)>,
    /// 例外の表: `try` の本体の範囲（[`TryRange`]・閉じた順・speed_plan.md 3-12）。例外が起きたときだけ引く。
    pub try_ranges: Vec<TryRange>,
    /// CPython のオブジェクトの属性の読みを照合する宣言の型（`Op::CheckPyAttr` の 1 つ目が番号・open_bugs.md の #21）。注釈の表を読むたびに
    /// 引かないよう、コンパイルのときに写しておく。
    pub py_attr_checks: Vec<crate::type_check::InferredType>,
    /// 命令を持たない文の先頭（位置, `stmt_spans` と同じ値）。位置の順に並ぶ。今は `try:` だけ（本体は命令を持たないので、
    /// `try` の文と本体の最初の文が同じ位置から始まる・speed_plan.md 3-12）。`stmt_spans` は 1 つの位置に 1 つの文しか持てないので、
    /// ここに分けて持つ。⚠ デバッガのステップ実行だけが読む（その位置の命令の前に、`stmt_spans` の文より先に止まる）。
    pub bare_stmt_starts: Vec<(u32, u32)>,
    /// この関数の名前が読むだけの関数か・自分の `mut` 仮引数だけを書き換える関数か（`crate::readonly_fns` を
    /// コンパイルのときに 1 度だけ引いた結果・speed_plan.md 3-1）。名前の集合は走らせる前に決まり、変わらない。
    /// ⚠ 以前は複製の起きうる呼び出しのたびに名前をハッシュして引いていた（`let self` のレシーバが `mut` のメソッド・
    ///   `let` 仮引数へ `mut` の値）。偽は「複製する」側なので、決まる前にコンパイルしても正しさは変わらない。
    pub readonly_name: bool,
    pub confined_writer_name: bool,
    /// 仮引数 k（`self` を含む宣言の順・32 個まで）の束縛が、値によってはコピー・`__cast__`・Python のオブジェクトの検査の要らない形か
    /// （speed_plan.md 3-10）: `mut`、または `int` / `float` / `bool` / `str` の注釈の `let`。コンパイルのときに 1 度だけ決める。
    /// ⚠ `let` の仮引数は、来た値が数・文字列（`is_plain_scalar`）のときだけ確かめを飛ばせる（インスタンスなら `__cast__` が起きうる）。
    ///   呼ぶ側の確かめは `Interpreter::plain_chunk`、束縛は `bind_frame_in_place`。
    pub param_plain: u32,
    /// 仮引数 k の注釈が `float`（C ABI の別名を含む）か。確かめを飛ばした束縛でも `int` の値をここで昇格する（`coerce_binding` と同じ）。
    pub param_float: u32,
    /// 戻り値の型が `float`（C ABI の別名を含む）か。コールスタックの段から戻るとき `int` の値を昇格する（`coerce_binding` と同じ・
    /// call_speed_plan.md 6-1。以前は段の記録が関数の値を持ち、戻るたびに `return_type` の文字列を見ていた）。
    pub ret_float: bool,
    /// テンプレート実体化の型引数リスト（#27-c）。`Op::CallTemplate(idx, ..)` が index で参照する。
    ///
    /// `names` に入れて (開始, 個数) で持つ手もあるが、`instantiate_template_evaled` が
    /// `&[String]` を要求するので**そのまま渡せる形**にしてある。
    pub type_arg_lists: Vec<Vec<String>>,
    /// `type_arg_lists` と同じ番号の呼び出しの引数名（open_bugs.md #58）。名前付き・可変長・展開の引数が無ければ `None`
    /// （`Op::CallKw` の `KwCall::arg_names` と同じ形・番兵の `"*"` / `"**"` を含む）。
    pub type_arg_kw_names: Vec<Option<Vec<Option<String>>>>,
    /// `let a, b = t` の分解（#27-c）。`Op::LetTuple(idx)` が参照する。
    pub tuple_decls: Vec<TupleDecl>,
    /// `大域の名前.属性` を読む場所（`Operand::Member(idx)` が参照する・speed_plan.md 3-14）。
    pub global_members: Vec<GlobalMember>,
    /// `x is T` を書いた場所（T の名前と、覚えた答え）。`Op::IsType(_, idx)` が参照する（speed_plan.md 3-14）。
    pub type_tests: Vec<crate::interpreter::ops::type_test::TypeTest>,
    /// キーワード/可変長引数つき呼び出し（#27-c）。`Op::CallKw(idx)` が参照する。
    pub kw_calls: Vec<KwCall>,
    /// フレームの**セル表**の大きさ（#27-d 段階 2b）。0 なら確保しない（大多数の関数）。
    ///
    /// セルは `Rc<RefCell<Value>>` で、slot（`Value` 直値）では表現できない
    /// 「外側フレームやクロージャとの共有」を担う。`LoadCell`/`StoreCell` の index 空間。
    pub n_cells: usize,
    /// **可変キャプチャ**の束縛先（#27-d 段階 2b）。`(変数名, セル index)`。
    ///
    /// 呼び出し側が `fn_val.captured_env` の `CapturedVar::Mutable(cell)` を**そのまま**
    /// この index へ入れる（clone するのは `Rc` だけ＝**外側と同じセルを指す**）。
    /// ここに載らないセル index は呼び出しごとに新規作成される（自分のローカル用）。
    pub captured_cells: Vec<(String, u16)>,
    /// クロージャの**不変キャプチャ**の束縛先（#27-d）。`(変数名, slot)`。
    ///
    /// 呼び出し側（`exec_fn_evaled`）がパラメータを束縛したあと、`fn_val.captured_env` から
    /// 同名の値を読んでこの slot へ書き込む。**名前で引く**ので `captured_env`（HashMap）の
    /// 反復順に依存しない。
    ///
    /// ⚠ **可変キャプチャ（`CapturedVar::Mutable`）はここに載せられない**。
    /// ツリーウォークは外側と `Rc<RefCell<Value>>` を共有するので、値を slot へコピーすると
    /// 書き戻りが消える。可変キャプチャを含むクロージャは `vm_eligible` が偽になる。
    pub captured_slots: Vec<(String, u16)>,
}

impl Chunk {
    /// 入れ子 `fn` / `gen` の `__qualname__` を `{outer}.<locals>.{name}` で埋める（python_builtins_plan.md のタスク 1-14）。
    ///
    /// `outer` はこの本体の関数の `__qualname__`。関数の本体をコンパイルした呼び出し側（`compile_fn_value` など）が
    /// 呼ぶ。
    pub fn set_nested_qualnames(&mut self, outer: &str) {
        for d in &mut self.fn_defs {
            d.qualname = Some(std::rc::Rc::from(format!("{outer}.<locals>.{}", crate::template_subst::display_name(&d.name))));
        }
    }

    /// `ip` の命令を囲む `try` の本体の範囲のうち、いちばん内側のもの（無ければ `None`・speed_plan.md 3-12）。
    ///
    /// 範囲は閉じた順に並ぶので（内側の `try` が先に閉じる）、最初に見つかったものがいちばん内側。
    /// 例: `try: <A> except E: <B>` の `<A>` の命令の位置なら、その `try` の範囲を返す。`<B>` の位置なら外側の `try` の範囲か `None`。
    pub fn try_range_at(&self, ip: usize) -> Option<&TryRange> {
        self.try_ranges.iter().find(|r| (r.start as usize) <= ip && ip < r.end as usize)
    }
}

/// `try` の本体の命令の範囲 1 つ分（例外の表の 1 行・speed_plan.md 3-12）。
///
/// 例外が起きたとき、その命令の位置を含む範囲を引き、`handler` へ跳ぶ（CPython 3.11 以降の例外の表と同じ）。以前は本体の
/// 入口と出口に `SetupTry` / `PopTry` を置いてハンドラのスタックに積み降ろししていたので、投げないときも 1 反復ごとに費用が
/// かかった（例外を投げない `try` のループで 1 反復 13 ns・計画書の 1-4）。今は投げないときは命令が 0 個。
///
/// 1 つの `try` が複数の範囲を持つことがある: 本体から `break` / `continue` / `return` / `block_return` で抜ける経路に
/// `finally` のコピーを置くと、そのコピーは `try` の外なので、範囲はそこで切れてコピーの後から続く。
///
/// - `start` / `end`: 本体の命令の位置 `[start, end)`
/// - `handler`: 例外を受ける場所（landing pad。スタックの頂上に例外の値を積んで跳ぶ）
/// - `depth`: 本体の入口のオペランドの深さ（例外のときここまで捨てる）
/// - `id`: `try` の番号（コンパイルで出会った順）。`body_last` は本体の中の `try` の番号の最大（無ければ `id`）。例外の処理の中のフラグ
///   （[`crate::vm::run::Handler`]）が、この範囲より内側かを決めるのに使う（`id < フラグの番号 <= body_last` なら内側）
///
/// ⚠ 命令を消す最適化（[peephole](super::peephole)）は、`start` / `end` / `handler` も同じ写像で詰め直す。
#[derive(Debug, Clone, Copy)]
pub struct TryRange {
    pub start: u32,
    pub end: u32,
    pub handler: u32,
    pub depth: TryDepth,
    pub id: u32,
    pub body_last: u32,
}

impl TryRange {
    /// 例外の処理の中のフラグ（番号 `try_id` の `try`）が、この範囲の本体の中の `try` のものか。
    pub fn encloses(&self, try_id: u32) -> bool {
        self.id < try_id && try_id <= self.body_last
    }
}

/// `try` の本体の入口のオペランドの深さ（[`TryRange::depth`]）。
///
/// - `Fixed(d)`: 局所変数の上に `d` 個（コンパイルのときに分かった・ふつうはこちら）
/// - `Slot(s)`: 分からなかった（`for` / `while` の式の本体の中）。入口の `Op::SaveStackLen(s)` がスロット `s` に積み場の長さを書く
#[derive(Debug, Clone, Copy)]
pub enum TryDepth {
    Fixed(u16),
    Slot(u16),
}
