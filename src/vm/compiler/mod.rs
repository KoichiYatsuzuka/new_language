// vm/compiler/mod.rs — 解決済み AST → Chunk のコンパイラ（Phase V）。**型と入口の配線だけ**。
//
// 対応範囲は **定義文以外のすべて**。文（制御フロー・例外・宣言・代入・async）と式
// （ブロック式・クロージャ・呼び出し・添字・コレクション・テンプレート）を Chunk に載せる。
// 載らないのは**定義文**（fn/class/gen/trait/protocol/newtype/enum/import）だけで、
// それは設計どおりツリーウォークが実行する（#10-d）。
//
// ⚠ **フォールバックは無い**（#33）。`None` を返すと呼び出し側は `VmForceError` で**停止する**。
// ⇒ `bail()` は「ツリーウォークへ落とすフラグ」ではなく「**まだ載せられていないフラグ**」。
//
// ⚠ 入口は 6 つあり、挙動は [`CompileMode`] から導く（#52）。**新しい入口を足すときは
// バリアントを 1 つ足し、bool を並べない**。
//
// ## サブモジュール（#53 で分割。§5.1 の当初設計にようやく追いついたもの）
//
// | module | 役割 |
// |---|---|
// | [`entry`] | 公開入口 6 つとその `_inner` |
// | [`diag`] | `bail` 診断フック・VM が扱える組み込み名の表 |
// | [`decls`] | slot 採番と AST 走査（⚠ リゾルバと同順・同数） |
// | [`emit`] | 命令発行のプリミティブ・書き込み先の決定・型特化の判定 |
// | [`calls`] | 呼び出し（引数・FFI 情報・書き戻し先・async 投入） |
// | [`control`] | `try`/`finally`/`match` 文と脱出時の巻き戻し |
// | [`stmt`] | `compile_stmt`（**振り分け表**）＋ `for` / `let` / 入れ子 `fn` / `let a,b=t` |
// | [`stmt_assign`] | 代入族（`=` / `<op>=` / 属性 / 添字）。#62 で分離 |
// | [`expr`] | `compile_expr` |
// | [`block_expr`] | ブロック式 5 種 |
//
// ⚠ 分割は **1 行も書き換えない機械的な移動**として行った（#53）。生成バイトコードが
// 全例題で byte-identical であることを確認済み。


use std::collections::{HashMap, HashSet};

use crate::ast::Stmt;

// ⚠ `Op` / `Value` はここでは要らない（#66 で `code` / `consts` が `Chunk` へ移った）。
// 各サブモジュールは `use super::*` とは別に自前で import しているので消してよい。
use super::chunk::Chunk;

mod block_expr;
mod calls;
mod control;
mod decls;
mod diag;
mod emit;
mod entry;
mod expr;
mod stmt;
mod stmt_assign;
mod visibility;

pub use diag::expr_kind;
/// VM が `CallBuiltin` を出す組み込み名。消費者は `vm_builtin_names_are_all_handled`（#22-d）と、
/// 同じ名前を同じ入口（`Interpreter::call_builtin_by_name_evaled`）で呼ぶネイティブ codegen
/// （`llvm_codegen` の `gen_call`・native_object_access_plan.md 1-3）。
/// ⚠ 以前はテストだけが使っていたので `cfg(test)` だった（#53 で `cargo fix` に一度消された）。
pub(crate) use diag::VM_BUILTIN_NAMES;
/// 名前ごとの可変性（`arg_is_mutable` と同じ表）と `let` の束縛の判断。消費者はネイティブ codegen の
/// 値渡し（1-5）と宣言（1-6）。
pub(crate) use decls::{binding_mutability, let_bind, LetBind, MAX_FINALLY_NEST};
pub use entry::{
    compile_async_body, compile_debug, compile_definition_expr, compile_fn, compile_module_stmt,
    compile_toplevel_stmt, is_toplevel_compile_target,
};

use decls::{
    block_body_bails, collect_expr_decls, collect_nested_decls,
    nested_fn_free_names,
};
use diag::{bail, bail_expr, has_named_args, is_vm_builtin, VM_BUILTIN_KW_NAMES};


struct Compiler {
    /// **組み立て中の `Chunk` そのもの**（#66）。`code` / `consts` / `names` / `spans` /
    /// `stmt_spans` / `n_locals` / `n_cells` / 各副表 …… ＝ **成果オブジェクトになるフィールドは全部ここ**。
    ///
    /// #66 以前は同じ 17 フィールドが `Compiler` にも平坦に並んでいて、`into_chunk` が
    /// 1 対 1 で move するだけの 17 行になっていた。**フィールドを 1 本足すたびに
    /// `Chunk` / `Compiler` / `base()` / `into_chunk()` の 4 箇所**を直す必要があり、
    /// #52 が構造体リテラル 5 箇所を 1 箇所に畳んだのと同じ重複が残っていた。
    ///
    /// ⚠ **`Chunk` にフィールドを足すときここは何もしなくてよい**（`Default` が埋める）。
    /// ⚠ 入口ごとに違う 4 つ（`local_names` / `n_params` / `captured_slots` /
    /// `captured_cells`）だけは [`ChunkMeta`] が持ち、`into_chunk` が最後に埋める。
    /// **コンパイル中にこの 4 つを読んではいけない**（空のままなので）。
    chunk: Chunk,
    /// 「次に emit する op が文の先頭」を表す予約（#1）。`compile_stmt` が設定し `emit` が消費する。
    /// 文の先頭 op は `compile_stmt` の中で任意の深さから emit されるので、位置ではなく予約で持つ。
    pending_stmt: Option<u32>,
    /// AST 型解決層の注釈（#16 段階(b)/plan A）。node-id で型特化 op の判断に使う。空なら特化しない。
    annotations: std::rc::Rc<crate::type_check::AstAnnotations>,
    /// 名前 → slot（base スコープ: パラメータ + トップレベル let/mut/const、宣言順）。
    /// リゾルバの base slot 採番と同順（パラメータ→宣言）なので `Resolution::Local` と一致する。
    slots: HashMap<String, u16>,
    /// slot → 可変フラグ（`let x = <mut ソース>` の freeze 判定に使う）。
    slot_mut: Vec<bool>,
    /// slot → 型注釈（メソッド呼び出しの「obj は Instance」判定に使う）。
    slot_type: Vec<Option<String>>,
    /// `self` パラメータの slot（メソッド本体をコンパイルするとき Some）。
    /// `self` は型注釈を持たないが常に Instance なので、レシーバ判定で特別扱いする。
    self_slot: Option<u16>,
    /// ネストしたループのコンテキストスタック（break/continue のジャンプ先解決用）。
    loops: Vec<LoopCtx>,
    /// ネストしたブロック式のコンテキストスタック（block_return/loop_yield 用）。
    block_ctxs: Vec<BlockCtx>,
    /// **現在の文境界のオペランドスタック深さ**（最内ループ入口からの相対・#34）。
    ///
    /// `break`/`continue` はブロック式の**途中**から外側ループへ跳べる
    /// （`let s = 1 + block ->int: … break …` は `1` を積んだまま跳ぶ）。
    /// 跳ぶ前にこの数だけ `Op::Pop` してオペランドスタックをループ入口の深さへ戻す。
    ///
    /// ⚠ **`None`（深さ不明）なら `break`/`continue` は bail する。** 既定を `None` 側に
    /// 倒してあるので、伝播を書き忘れた式の形は「壊れる」ではなく「載らない」で止まる。
    stmt_base: Option<u16>,
    /// **これからコンパイルする式が始まる深さ**（`stmt_base` と同じ基準・#34）。
    ///
    /// `compile_expr` が入口で `take()` するので、**直前に設定した親だけ**が値を伝えられる。
    /// 伝播するのは「末尾にブロック式が来られる」式だけでよい（`BinOp` の左右・`UnaryOp`）。
    /// カッコの中（呼び出し引数・リテラル・添字）にブロック式は**構文上置けない**ので不要。
    pending: Option<u16>,
    /// **現在開いている `try` のスタック**（#34/#37）。各要素は種類（`TryKind`。
    /// `try/finally` は `finally` 本体を持つ）。本体は例外の表の範囲（`TryBody`・speed_plan.md 3-12）。
    ///
    /// ⚠ オペランドスタックと**同じ問題がハンドラスタックにもある**。`break` が try 本体から
    /// 外側ループへ跳ぶと（以前の）`PopTry` を通らず、**ハンドラが残って後続の例外を横取りする**
    /// （実際に踏んだ: ループを抜けた後の `raise` がループ内の `except` に捕まった）。
    /// さらに `finally` は**全出口で走らねばならない**ので、跳ぶ経路にも本体を複製する。
    ///
    /// ⚠ **式の中の `break` を見る静的判定は存在しない**（`block_body_bails` は `break`/`continue`
    /// を見ない = #34 の「2 つ目の walker を持たない」方針）。ここを数えるのが唯一の防波堤。
    try_stack: Vec<TryEntry>,
    /// 次に開く `try` の本体の番号（`TryRange::id`・コンパイルで出会った順・speed_plan.md 3-12）。
    next_try_id: u32,
    /// `finally` 本体（脱出経路への複製を含む）をコンパイル中かどうか（#37）。
    /// **1 以上なら脱出制御は bail する**（finally の中から跳ぶのは未対応）。
    in_finally: usize,
    /// **どの入口からのコンパイルか**（#52）。挙動の分岐はすべてここから導く。
    mode: CompileMode,
    /// 名前付き slot 数（パラメータ + 全ローカル宣言）。temp slot はこの上に積む。
    named_locals: u16,
    /// 現在使用中の temp slot 数（match サブジェクト等のスタック規律の一時領域）。
    temps_in_use: u16,
    /// 最上位モード（#10-b）で「`scopes[0]` の同名を確実に指す」と言える名前の集合。
    /// 空 = 関数本体のコンパイル（従来どおり `slots` に無い書き込み先は bail）。
    ///
    /// ⚠ **使う前に必ず `slots` を引くこと**。この集合は「最上位で宣言された名前」であって
    /// 「今この文でシャドウされていない名前」ではない。順序を守れば健全（その文の束縛は
    /// すべて `slots` に入るため）。`resolver::toplevel_declared_globals`（**減算なし**）が入る
    /// — 減算版を渡すと別の文の `for i in ...` のせいで `while i < N` の `i` まで落ちる（#27-c）。
    toplevel_globals: HashMap<String, bool>,
    /// ループを抜けて**解放済み**になった `for` ターゲットの名前（規則 2・B4）。
    ///
    /// ⚠⚠ `slots` から外すだけでは足りない。関数本体の未解決 `Ident` は
    /// `slots` を外れると `LoadGlobal` へ落ち、グローバルに無ければ**黙って `None`**
    /// になる（実測）—— 「全宣言が先に `slots` に入るので、`slots` を外れた名前は
    /// どの束縛にも当たらない」という `Expr::Ident` アームの前提を、解放が破るため。
    /// ⚠⚠ ここに入った名前の読みは `Op::Fail` に落とし、最上位と**同じ `NameError`**にする。
    released_for_targets: HashSet<String>,
    /// 今開いている `for` の変数（要素を共有している。`let x = <for の変数>` は写す・known_bugs.md #59）と、`for mut` か。
    /// ⚠ 関数の枠のスロットの可変性（`slot_mut`）はループ変数をいつも可変とみなす（`collect_nested_decls`）ので、入れ子の `fn` が捕まえるか
    ///   の判定（`nested_fn_captures`）はこちらを見る（open_bugs.md #56）。
    for_targets: HashMap<String, bool>,
    /// ループ変数に取った名前の、関数の枠の slot（`for` の後で同じ名前を宣言し直すときに戻す・known_bugs.md #57）。
    for_frame_slots: HashMap<String, u16>,
    /// ループの間だけ隠しているセル（ループ変数と同じ名前の、捕まえられた `mut`・known_bugs.md #57）。
    hidden_cells: HashMap<String, u16>,
    /// 今開いている `for mut` のループ変数のうち、このループ専用のセルを取ったもの（入れ子の関数が捕まえる・open_bugs.md #77・
    /// `take_for_cells`）。
    for_cell_targets: HashSet<String>,
    /// 宣言で一度書いたセル（[`Self::fresh_cell_for_decl`]・open_bugs.md #83）。
    declared_cells: HashSet<u16>,
    /// **ブロックスコープで見え方を管理する名前**（この Chunk の本体が宣言する名前・name_scope_plan.md の R-1）。
    ///
    /// ⚠⚠ 枠は本体の宣言を入れ子のブロックまで**先に全部**集めて振る（`collect_nested_decls`）ので、
    /// `slots` に名前があることは「今その名前が見える」ことを意味しない。ブロックを抜けた後・宣言より前の
    /// 読みが、書かれていない枠（`Value::None`）や前の反復の値を**黙って**読んでいた。
    /// ⇒ ここに入っていて `visible_locals` に無い名前の読み書きは `Op::Fail` で `NameError` にする
    /// （[`visibility`] の doc）。引数・キャプチャ・`static mut` は入れない（宣言の前から見える／枠が無い）。
    /// ⚠ **Python のモジュールの関数では空**（関数単位のスコープなので、ブロックの外へ見えるのが正しい）。
    block_locals: HashSet<String>,
    /// `block_locals` のうち**今見えている**名前。宣言の文をコンパイルし終えたときに入り、
    /// その宣言のあるブロックを抜けるときに出る。
    visible_locals: HashSet<String>,
    /// ブロックごとの「このブロックで見えるようになった名前」（抜けるときに `visible_locals` から外す）。
    /// 先頭はこの Chunk の本体そのもの（抜けない）。
    block_scopes: Vec<Vec<String>>,
    /// ブロックごとの「このブロックで先に定義した入れ子の `fn` の名前」（`block_scopes` と同じ深さ）。多重定義にまとめるのは
    /// 同じブロックで先に書いた同名の `fn` だけ（`ChunkFnDef::merge`・known_bugs.md #42）。
    block_fns: Vec<HashSet<String>>,
    /// 文（`fn` / `gen` の定義）→（組のメンバーの名前・その中の位置）（`note_fn_groups`・name_scope_plan.md の 3-3）。
    fn_groups: HashMap<*const Stmt, (std::rc::Rc<[String]>, usize)>,
    /// 今コンパイルしている組の最初のメンバーの `fn_defs` の添字。
    group_start: Option<u32>,
    /// `static mut` の名前 → 宣言位置（#27-d）。
    ///
    /// この名前は **slot を持たない**（記憶域は `Interpreter::static_cells`）ので、
    /// 読み書きは `LoadStatic`/`StoreStatic` に落とす。
    /// ⚠ **`slots` より先に引くこと**（`static` 名に slot は無いので順序で壊れはしないが、
    /// 将来 slot と同名が同居したときに黙って値が消えるのを防ぐ）。
    statics: HashMap<String, crate::token::Span>,
    /// **セル変数**の名前 → セル表の index（#27-d 段階 2b）。⚠ 大きさは `chunk.n_cells`。
    ///
    /// `Rc<RefCell<Value>>` を外側フレームやクロージャと共有する名前。slot は持たない。
    /// ⚠ **`slots` より先に引くこと**（`statics` と同じ理由）。
    cells: HashMap<String, u16>,
    /// **slot 番号 → セル index**（#27-d 段階 2b）。
    /// `Resolution::Local(slot)` が付いた読みをセルへ振り替えるために要る
    /// （セル化してもリゾルバの採番と合わせるため slot 番号は穴として残してある）。
    cell_by_slot: HashMap<u16, u16>,
}

/// **コンパイルの入口ごとのモード**（#52）。
///
/// #52 以前は `module_mode` / `name_lookup` / `debug_mode` の 3 bool が別々に立っていた。
/// 入口を足すときに「どれを立てるか」を推測するしかなかった（対応表がどこにも無かった）。
/// 組み合わせをこの enum 1 本に閉じ込め、**判定はすべてメソッド経由**にする。
///
/// ⚠ **新しい入口を足すときはここにバリアントを足す**。`base()` の呼び出し側で
/// bool を並べるのではなく、下のメソッドが答えを持つ形を保つこと。
///
/// ⚠ **`toplevel_globals` はモードではなくデータ**（#52 では畳まなかった）。
/// 「最上位相当か」の判定に `!toplevel_globals.is_empty()` を使っている箇所があり、
/// `AsyncBody` ではその集合が**捕捉名**なので `captures` が空だと偽になる。
/// モードから導くと**挙動が変わる**ので、そこは `reads_by_name` / `writes_toplevel_globals`
/// として式のまま名前を付けてある。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CompileMode {
    /// 関数本体（`compile_fn`）。読みは `LoadGlobal`（`scopes[0]` 限定）。
    Function,
    /// モジュール最上位の 1 文（`compile_toplevel_stmt`・#10-b）。書きは `StoreGlobal`。
    Toplevel,
    /// import モジュール本体の 1 文（`compile_module_stmt`・#42）。書きは `StoreName`。
    Module,
    /// 定義文脈の式（`compile_definition_expr`・#41）。自由な識別子は `LoadName`。
    DefinitionExpr,
    /// async ブロック本体（`compile_async_body`・タスク #9）。
    AsyncBody,
    /// デバッガ REPL の 1 文（`compile_debug`・V-E）。宣言は `DeclareName`。
    DebugRepl,
}

impl CompileMode {
    /// import モジュール本体か。代入を `StoreName`（チェーン探索）にする（#42）。
    #[inline]
    pub(super) fn is_module_body(self) -> bool {
        matches!(self, Self::Module)
    }

    /// 自由な識別子を**実行時に名前で引く**か（`LoadName`）。
    ///
    /// `eval()` と同じスコープ走査になるので `scopes` の深さを問わず健全（#41）。
    /// ⚠ #51 まで `debug_mode || name_lookup` と書かれていたが、`DebugRepl` は
    /// 常に `name_lookup` も真だったので**この 1 つに畳める**（挙動は同一）。
    #[inline]
    pub(super) fn uses_name_lookup(self) -> bool {
        matches!(self, Self::DefinitionExpr | Self::DebugRepl)
    }

    /// デバッガ REPL か。変数参照を slot ではなく名前引きへ落とし、`let dbg::x` を宣言できる（V-E）。
    /// ⚠ `uses_name_lookup` と違い、**融合・FFI 情報の記録も落とす**のはこちらだけ。
    #[inline]
    pub(super) fn is_debug_repl(self) -> bool {
        matches!(self, Self::DebugRepl)
    }
}

/// `Chunk` のうち**モードごとに違う**メタ情報（#52・`Compiler::finish` の引数）。
///
/// これ以外のフィールドは `Compiler::chunk` に直接組み上がる（#66）ので、
/// **ここに並ぶ 4 つが「入口ごとに違う」ものの全部**である。
/// ⚠ `Chunk` にフィールドを足すとき、ここに足してよいのは
/// 「**コンパイル中には決まらず、入口が知っている**」ものだけ。それ以外は `chunk` へ直接書く。
#[derive(Default)]
struct ChunkMeta {
    /// slot → 変数名（デバッガ表示用）。`compile_debug` は slot を持たないので空。
    local_names: Vec<String>,
    /// 先頭から何 slot がパラメータか。関数本体以外は 0。
    n_params: usize,
    /// 不変キャプチャの (名前, slot)（#27-d）。クロージャ／async 本体だけ非空。
    captured_slots: Vec<(String, u16)>,
    /// 可変キャプチャの (名前, セル index)（#27-d 段階 2b）。クロージャ本体だけ非空。
    captured_cells: Vec<(String, u16)>,
}

/// 変数への書き込み先（#10-b）。`store_target` が決める。
enum StoreTarget {
    /// VM フレームの slot（`StoreLocal`）。
    Local(u16),
    /// `scopes[0]` のグローバル（`StoreGlobal`）。値は (name プール index, キャッシュ枠 index)。
    Global(u32, u32),
    /// `static mut` の共有セル（`StoreStatic`）。値は宣言位置の span index（#27-d）。
    Static(u32),
    /// セル変数（`StoreCell`）。値はフレームのセル表の index（#27-d 段階 2b）。
    Cell(u16),
    /// 名前で引いて代入する（`StoreName`・#42）。値は name プール index。
    /// **import モジュール本体**専用（`scopes[0]` 限定の `StoreGlobal` では届かない）。
    Name(u32),
}

/// ループ1つ分の break/continue ジャンプ先。`continue` は `continue_target` へ、
/// `break` はループ末尾（コンパイル完了時にバックパッチ）へジャンプする。
/// Arrow の「break/continue が入れ子の if/match/block を貫通して外側ループへ届く」規則は、
/// これらが単なる絶対ジャンプなので自然に成立する（スタックは文境界で平衡）。
struct LoopCtx {
    /// `continue` のジャンプ先（while の条件先頭）。
    continue_target: u32,
    /// `break` 命令の位置（ループ末尾へバックパッチする）。
    break_jumps: Vec<usize>,
    /// ループ入口時点の `try_stack` の深さ（#37）。`break`/`continue` はここまで巻き戻す
    /// ＝**ループの内側で開いた `try` だけ**を閉じ、その `finally` だけを走らせる。
    try_len: usize,
    /// このループの文が始まるオペランドの深さ（外側のループの入口が基準）。内側のループの中に複製した `finally` から、外側のループへ
    /// 跳ぶときに足す（known_bugs.md #64）。ループの式は `None`（式を跨いで外の `try` から抜ける形は無い）。
    entry_base: Option<u16>,
}

/// 開いている `try` の本体の、例外の表（`Chunk::try_ranges`）に書く範囲の記録（speed_plan.md 3-12）。
///
/// - `id`: `try` の番号（`TryRange::id`）
/// - `depth`: 本体の入口のオペランドの深さ
/// - `open_at`: 今の範囲の始まり。`None` は閉じている間（本体から抜ける経路の `finally` のコピーの間・`emit_unwind_tries`）
/// - `ranges`: 書いた範囲（`Chunk::try_ranges` の添字）。本体を閉じたら `body_last`、landing pad の位置が決まったら `handler` を書く
#[derive(Clone)]
struct TryBody {
    id: u32,
    depth: crate::vm::chunk::TryDepth,
    open_at: Option<u32>,
    ranges: Vec<usize>,
}

#[derive(Clone)]
enum TryKind {
    /// `try/except` の本体
    Except,
    /// `try/finally` の本体（とその `except`）。`finally` の本体を持つ
    Finally(Vec<Stmt>),
    /// 例外の処理の中（`except` の照合と本体・`finally` の例外の経路・known_bugs.md #63）
    Handling,
}

/// 開いている `try` 1 つ分（#34/#37）: 本体（例外の表の範囲）か、例外の処理の中（実行時のハンドラのスタックにフラグが 1 つ積まれている）。
#[derive(Clone)]
struct TryEntry {
    kind: TryKind,
    /// 本体（`Except` / `Finally`）なら、例外の表に書く範囲の記録。例外の処理の中（`Handling`）は `None`
    body: Option<TryBody>,
    /// 入ったときの `loops` / `block_ctxs` の長さ。`finally` の複製の中の `break` / `block_return` は、ここより内側のループ・式を
    /// 見ない（known_bugs.md #64）。
    loops: usize,
    blocks: usize,
}

/// ブロック式1つ分のコンテキスト（block:/if/while/for/match 式）。
/// `block_return` は `result_slot` に値を格納して `end_jumps`（block_return 出口へバックパッチ）へ跳ぶ。
/// `loop_yield` は `yield_slot`（Some のブロック式＝block:/for/while）のリストへ追加する。
/// if/match 式は yield に対して透過（`yield_slot=None`）＝外側の for/while/block へ届く。
struct BlockCtx {
    /// `block_return` の値の格納先 slot。
    result_slot: u16,
    /// `block_return` の `Jump` 命令位置（block_return 出口へバックパッチ）。
    end_jumps: Vec<usize>,
    /// `loop_yield` の蓄積リスト slot（block:/for/while 式は Some、if/match 式は None＝透過）。
    yield_slot: Option<u16>,
    /// ブロック式入口時点の `try_stack` の深さ（#37）。`block_return` はここまで巻き戻す。
    try_len: usize,
    /// ブロック式入口時点のオペランド深さ（#40）。`finally` の複製の中の `block_return` は
    /// **複製が載っている分**（例外経路の `[exc]` 等）を捨ててから跳ぶ必要がある。
    entry_depth: Option<u16>,
    /// ブロック式入口時点の `loops` の長さ（`entry_depth` の基準）。
    loops: usize,
    /// `->T` アノテーションの名前プール index（#35）。`block_return`/`loop_yield` の実行時検査に使う。
    ///
    /// ⚠ ツリーウォークは `BLOCK_RETURN_EXPECTED_TYPE.last()`（**式のスタックの最内**）を見る。
    /// `block:` **文**は TLS へ push しないので、**外側の式のアノテーションを引き継ぐ**
    /// （`Stmt::Block` のコンパイル時に継承する）。ここを独立させると off/on が割れる。
    return_type: Option<u32>,
}

impl Compiler {
    /// **全モード共通の初期状態**（#52）。呼び出し側は `..Compiler::base(mode, annot)` で
    /// 差分フィールドだけを書く。
    ///
    /// ⚠ **フィールドを足すときに直すのはここ 1 箇所**。#51 まで 38 フィールドの構造体
    /// リテラルが 5 箇所にあり、1 本足すたびに 5 箇所を直していた
    /// （差分が 5 倍に膨らみ、レビューで異常が埋もれる — #33 の golden 録り直し漏れと同じ形）。
    pub(super) fn base(mode: CompileMode, annotations: std::rc::Rc<crate::type_check::AstAnnotations>) -> Self {
        Compiler {
            chunk: Chunk::default(),
            pending_stmt: None,
            annotations,
            slots: HashMap::new(),
            slot_mut: Vec::new(),
            slot_type: Vec::new(),
            self_slot: None,
            loops: Vec::new(),
            block_ctxs: Vec::new(),
            // 文の入口はオペランドスタックが平衡（#34）。
            stmt_base: Some(0),
            // ⚠ 既定は `None`（＝深さ不明なら `break`/`continue` は bail する安全側）。
            // `Some(0)` を要るのは「Chunk の先頭がそのまま式」の入口だけ（`DefinitionExpr`）。
            pending: None,
            try_stack: Vec::new(),
            next_try_id: 0,
            in_finally: 0,
            mode,
            named_locals: 0,
            temps_in_use: 0,
            toplevel_globals: HashMap::new(),
            released_for_targets: HashSet::new(),
            for_targets: HashMap::new(),
            for_frame_slots: HashMap::new(),
            hidden_cells: HashMap::new(),
            for_cell_targets: HashSet::new(),
            declared_cells: HashSet::new(),
            block_locals: HashSet::new(),
            visible_locals: HashSet::new(),
            block_scopes: vec![Vec::new()],
            block_fns: vec![HashSet::new()],
            fn_groups: HashMap::new(),
            group_start: None,
            statics: HashMap::new(),
            cells: HashMap::new(),
            cell_by_slot: HashMap::new(),
        }
    }

    /// 覗き穴最適化を掛けてから `Chunk` に固める（#52）。**通常の入口はすべてこちら**。
    ///
    /// 覗き穴最適化（#2a）は、コード生成を「素直に出す」ままに保ちつつ構造的に出る無駄
    /// （`else` 無し `if` の次命令への `Jump` 等）を回収する。意味論は不変。
    ///
    /// ⚠ **`peephole::optimize` の呼び出しはこの 1 箇所**にしてある。コード索引を持つ op を
    /// 足したときに `peephole::code_target_mut` への登録漏れ（#27-d で `StaticInit` の飛び先を
    /// 忘れ、**テストも例題も通ってしまった**）を探す場所を 1 つに保つため。
    pub(super) fn finish(mut self, meta: ChunkMeta) -> Chunk {
        super::peephole::optimize_with(
            &mut self.chunk.code,
            &mut self.chunk.stmt_spans,
            &mut [&mut self.chunk.implicit_for_targets, &mut self.chunk.bare_stmt_starts],
            &mut self.chunk.try_ranges,
        );
        self.into_chunk(meta)
    }

    /// `Chunk` を組み立てるだけ（**覗き穴最適化を掛けない**）。
    ///
    /// ⚠ 掛けないのは `compile_debug` だけ — #52 以前からそうで、**この差を消すのは
    /// 挙動の変更**（デバッガ REPL の 1 文に最適化を新たに通すこと）になるので保存した。
    /// 通したいなら独立したタスクとして A/B と golden 比較つきで判断すること。
    /// ⚠ **本体は `ChunkMeta` の 4 つを埋めるだけ**（#66）。残りは `self.chunk` に
    /// 組み上がっているので、`Chunk` にフィールドを足してもここは変わらない。
    pub(super) fn into_chunk(self, meta: ChunkMeta) -> Chunk {
        // ⚠ 出来上がった Chunk の記憶域索引を検査する（#86）。**release では消える**。
        #[cfg(debug_assertions)]
        verify_storage_indices(&self.chunk, &meta.local_names, meta.n_params);
        Chunk {
            local_names: meta.local_names,
            n_params: meta.n_params,
            captured_slots: meta.captured_slots,
            captured_cells: meta.captured_cells,
            ..self.chunk
        }
    }
}


/// **Chunk の記憶域索引の事後条件**をデバッグビルドで検査する（#86）。
///
/// ⚠⚠ 採番のずれには 2 つの壊れ方がある:
/// ① **別の変数を読む**（番号は範囲内だが指す先が違う）… [`Compiler::local_slot`] が
///    コンパイル時にリゾルバと突き合わせて捕まえる。
/// ② **範囲外を読む**（`static` を飛ばして実際に起きた）… こちらがそれ。
///    `Resolution` を経由しない経路（`slot_of` / `alloc_temp` / 融合 op）も通るので、
///    **Chunk が出来上がった時点で全命令を見る**のが唯一の網になる。
///
/// ⚠ `local_names` は**名前付き slot だけ**の表で、`alloc_temp` が伸ばした `n_locals` より
/// 短い（temp は名前を持たない）。⇒ 等しさではなく `<=` を検査する。
#[cfg(debug_assertions)]
fn verify_storage_indices(chunk: &Chunk, local_names: &[String], n_params: usize) {
    debug_assert!(
        local_names.len() <= chunk.n_locals,
        "デバッグ名テーブルがフレームより長い: local_names={} n_locals={}",
        local_names.len(),
        chunk.n_locals
    );
    debug_assert!(
        n_params <= local_names.len(),
        "パラメータ数が名前表を超えた: n_params={} local_names={}",
        n_params,
        local_names.len()
    );
    for (ip, op) in chunk.code.iter().enumerate() {
        let (locals, cells) = storage_operands(op);
        for s in locals.into_iter().flatten() {
            debug_assert!(
                (s as usize) < chunk.n_locals,
                "ローカル slot が範囲外: ip={ip} op={op:?} slot={s} n_locals={} \
(プランの「採番はリゾルバと同順・同数」。`collect_nested_decls` の採番と `alloc_temp` を見ること)",
                chunk.n_locals
            );
        }
        for c in cells.into_iter().flatten() {
            debug_assert!(
                (c as usize) < chunk.n_cells,
                "セル索引が範囲外: ip={ip} op={op:?} cell={c} n_cells={}",
                chunk.n_cells
            );
        }
    }
}

/// op が持つ **(ローカル slot, セル索引)** を返す（#86）。
///
/// ⚠⚠ **`_` を書かないこと。** op を足すとここが止まるのが仕掛けの全部で、
/// [`super::peephole::code_target_mut`] が `_ => None` にしているために
/// 「**忘れてもテストは通ってしまう**」状態になっているのと同じ轍を踏まないため。
/// ⚠ ローカル slot（`n_locals` で縛る）と**セル索引**（`n_cells` で縛る）は
/// **別の記憶域**なので混ぜない。混ぜると `LoadCell` が別の値を読む。
/// ⚠⚠ **この仕掛けは debug ビルドでしか発火しない**（`cfg(debug_assertions)`）。
/// そして `scripts/*.ps1` のゲートはすべて `target/release` を見るので、
/// **ここを忘れてもゲートは全部緑になる**。実際 2026-09-08 の `Op::CoerceFloat`
/// 追加（`15aa677`）でここが漏れ、**73 コミットの間 `cargo test` がビルドできない
/// まま誰も気づかなかった**（タスク 9.8）。
/// ⇒ **op を足したら release ゲートだけでなく `cargo test`（debug）を必ず走らせること。**
#[cfg(debug_assertions)]
fn storage_operands(op: &crate::vm::op::Op) -> ([Option<u16>; 2], [Option<u16>; 2]) {
    use crate::vm::op::Op;
        match op {
            Op::LoadLocal(a0) | Op::TakeLocal(a0) => ([Some(*a0), None], [None, None]),
            Op::StoreLocal(a0) => ([Some(*a0), None], [None, None]),
            Op::StrAppendLocal(a0, _) => ([Some(*a0), None], [None, None]),
            Op::SaveStackLen(a0) => ([Some(*a0), None], [None, None]),
            Op::StoreLocalDeepCopy(a0) => ([Some(*a0), None], [None, None]),
            Op::StoreLocalCopyFreeze(a0) => ([Some(*a0), None], [None, None]),
            Op::StoreLocalFreezeInstance(a0) => ([Some(*a0), None], [None, None]),
            Op::StoreLocalFromIdent(a0, _) => ([Some(*a0), None], [None, None]),
            Op::StoreLocalImplicit(a0, _) => ([Some(*a0), None], [None, None]),
            Op::BinLocalLocal(a0, a1, _) => ([Some(*a0), Some(*a1)], [None, None]),
            Op::BinLocalConst(a0, _, _) => ([Some(*a0), None], [None, None]),
            Op::Test(_, a, b) => ([a.slot(), b.slot()], [None, None]),
            Op::IsType(a, _) | Op::CallBuiltin1(_, a, _) => ([a.slot(), None], [None, None]),
            Op::IntBinLL(a0, a1, _) => ([Some(*a0), Some(*a1)], [None, None]),
            Op::IntBinLC(a0, _, _) => ([Some(*a0), None], [None, None]),
            Op::FloatBinLL(a0, a1, _) => ([Some(*a0), Some(*a1)], [None, None]),
            Op::FloatBinLC(a0, _, _) => ([Some(*a0), None], [None, None]),
            Op::CallMethodLocal(a0, _, _, _, _, _) => ([Some(*a0), None], [None, None]),
            Op::CallLocal(a0, _, _, _, _, _) => ([Some(*a0), None], [None, None]),
            Op::GetAttrLocal(a0, _, _) => ([Some(*a0), None], [None, None]),
            Op::GetAttrLocal2(a0, _, _) => ([Some(*a0), None], [None, None]),
            Op::SetAttrLocal(a0, _) => ([Some(*a0), None], [None, None]),
            Op::ForIter(a0, a1, _) | Op::ForIterPair(a0, a1, _) => ([Some(*a0), Some(*a1)], [None, None]),
            // 数のスロットは 3 つ続き（`slot..slot + 3`）なので、いちばん上を範囲の検査に出す
            Op::ForRangePrep(a0, _) => ([Some(*a0 + 2), None], [None, None]),
            Op::ForRange(a0, a1, _) => ([Some(*a0 + 2), Some(*a1)], [None, None]),
            Op::SubscriptLocal(a0) => ([Some(*a0), None], [None, None]),
            Op::SetIndexLocal(a0) => ([Some(*a0), None], [None, None]),
            Op::SubscriptLocalConst(a0, _) => ([Some(*a0), None], [None, None]),
            Op::SetAttrLocal2(a0, _, _) => ([Some(*a0), None], [None, None]),
            Op::ListAppendLocal(a0) => ([Some(*a0), None], [None, None]),
            Op::UnpackTuple(a0, _) => ([Some(*a0), None], [None, None]),
            Op::LoadCell(a0) => ([None, None], [Some(*a0), None]),
            Op::StoreCell(a0) => ([None, None], [Some(*a0), None]),
            Op::StoreCellDeepCopy(a0) => ([None, None], [Some(*a0), None]),
            Op::FreshCell(a0) => ([None, None], [Some(*a0), None]),
            // ── ローカル slot もセル索引も持たない op ──
            // ⚠⚠ **`_` を書かない**。op を足すとここが止まり、
            //    「この op は slot を持つのか」を必ず決めさせられる（#87 の code_target_mut と同型）。
            Op::Const(_)
            // `MakeCode` の被演算子は**定数番号**、`MetaInfo` は**名前プール索引**
            // （どちらも slot でもセル索引でもない）。
            | Op::MakeCode(_)
            | Op::MetaInfo(_)
            | Op::Nil
            | Op::LoadGlobal(_, _)
            | Op::StoreGlobal(_, _)
            | Op::StrAppendGlobal(_, _, _)
            | Op::StoreName(_)
            | Op::CallBuiltinKw(_)
            | Op::CallMethodKw(_)
            | Op::StaticInit(_, _)
            | Op::StaticStore(_)
            | Op::LoadStatic(_)
            | Op::StoreStatic(_)
            | Op::Pop
            | Op::Bin(_)
            | Op::IntBinGG(_, _, _)
            | Op::IntBinGC(_, _, _)
            | Op::IntBinSS(_)
            | Op::FloatBinSS(_)
            | Op::Un(_)
            | Op::GetAttr(_, _)
            | Op::SetAttr(_, _)
            | Op::Swap
            | Op::MustBe(_, _)
            | Op::Cast(_)
            | Op::CallBuiltin(_, _, _)
            | Op::CallType(_, _, _, _, _)
            | Op::GetIter
            | Op::GetIterChecked(_)
            | Op::CheckPyRead(_)
            | Op::CheckPyAttr(..)
            | Op::StrConcat(_)
            | Op::Jump(_)
            | Op::JumpIfFalse(_)
            | Op::JumpIfFalseOrPop(_)
            | Op::JumpIfTrueOrPop(_)
            | Op::Call(_, _, _, _, _)
            | Op::CallGlobal(_, _, _, _, _, _)
            | Op::CallMethod(_, _, _, _, _)
            | Op::Return
            | Op::ReturnNil
            | Op::EndHandling
            | Op::Raise(_)
            | Op::Reraise
            | Op::Dup
            | Op::ExcMatch(_)
            | Op::CheckBlockReturn(_, _)
            | Op::CheckLoopYield(_, _)
            | Op::Fail(_)
            | Op::BuildEmptyList
            | Op::ListOrNone
            | Op::LoadName(_)
            | Op::DeclareName(_)
            | Op::MakeFn(_)
            | Op::EnumDef(_)
            | Op::LetTuple(_)
            | Op::LetTupleParts(_, _)
            | Op::DictItems(_)
            | Op::FreezeVar(_, _)
            | Op::EventSubscribe(_, _)
            | Op::EventUnsubscribe
            | Op::CallKw(_)
            | Op::CallTemplate(_, _, _)
            | Op::BuildSlice
            | Op::SubscriptSlice
            | Op::DeclareGlobal(_, _)
            | Op::LoadSelfClass
            | Op::GetTraitAttr(_, _)
            | Op::SetTraitAttr(_, _)
            | Op::BreakPoint(_)
            | Op::Subscript
            | Op::SetIndex
            | Op::BuildList(_)
            // `BuildListOf` の `u8` は配列の種類（`ast::ListElemKind`）＝ slot でも cell でもない
            | Op::BuildListOf(_, _)
            | Op::BuildTuple(_)
            | Op::BuildSet(_)
            | Op::BuildDict(_)
            | Op::Yield
            | Op::AsyncSubmit(_)
            | Op::CoerceFloat
            // ⚠ 展開系（`{**d}` / `[*a]` / `f(*a)`）。オペランドはスタック上の値だけで、
            //   `SeqFinish` の `u8` は**種別タグ**（list / set / tuple）＝ slot でも cell でもない。
            | Op::DictMerge
            | Op::SeqExtend
            | Op::SeqFinish(_)
            // `PackElems` の `u8` は配列の種類（`ast::ListElemKind`）＝ slot でも cell でもない
            | Op::PackElems(_)
            | Op::BuildEmptyListOf(_)
            | Op::NewTypeValue(_)
            // `ResultInner` の `bool` は取り出す側（`Ok` / `Err`）＝ slot でも cell でもない
            | Op::ResultInner(_)
            | Op::UIntToInt
            | Op::CopyForAssign
            => ([None, None], [None, None]),
        }
}

#[cfg(test)]
mod mode_tests;
