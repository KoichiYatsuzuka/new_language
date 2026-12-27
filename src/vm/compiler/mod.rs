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
// ## 構成（structure_plan.md 5-2）
//
// `Compiler` は 3 つの部品を持ち、互いの中身を知らない部品どうしを、文・式のコンパイルが組み合わせる:
//
// | 部品 | 答えること |
// |---|---|
// | [`code::CodeBuilder`] | この命令・定数・名前を足す、ここへ飛ぶ |
// | [`names::NameScopes`]（[`slots::SlotTable`]） | この名前はどこにあるか・今見えるか・`mut` か |
// | [`flow::FlowState`] | ここから跳ぶと、何を片付けるか |
//
// | module | 役割 |
// |---|---|
// | [`entry`] | 公開入口 6 つ |
// | [`decls`] | slot 採番のための AST 走査（⚠ リゾルバと同順・同数）・`let` の束縛の判断 |
// | [`diag`] | `bail` 診断フック・VM が扱える組み込み名の表 |
// | [`kinds`] | 式の形と型の判定（状態を使わない関数） |
// | [`stmt`] / [`stmt_assign`] / [`decl_stmt`] | 文（**振り分け表**）/ 代入族 / 宣言 |
// | [`loops`] / [`control`] / [`block_expr`] | ループ / ブロックの本体・`match`・`try`・脱出 / 値を返すブロック式 |
// | [`expr`] / [`ident`] / [`collections`] / [`calls`] | 式（**振り分け表**）/ 名前の読み書き / コレクション / 呼び出し |
// | [`fuse`] | 融合・型特化した命令 |

use std::rc::Rc;

use crate::type_check::AstAnnotations;

mod block_expr;
mod calls;
mod code;
mod collections;
mod control;
mod decl_stmt;
mod decls;
mod diag;
mod entry;
mod expr;
mod flow;
mod fuse;
mod ident;
mod kinds;
mod loops;
mod names;
mod slots;
mod stmt;
mod overwritten;
mod stmt_assign;

pub use diag::expr_kind;
/// VM が `CallBuiltin` を出す組み込み名。消費者は `vm_builtin_names_are_all_handled`（#22-d）と、
/// 同じ名前を同じ入口（`Interpreter::call_builtin_by_name_evaled`）で呼ぶネイティブ codegen
/// （`llvm_codegen` の `gen_call`・native_object_access_plan.md 1-3）。
/// ⚠ 以前はテストだけが使っていたので `cfg(test)` だった（#53 で `cargo fix` に一度消された）。
pub(crate) use diag::{has_spread, VM_BUILTIN_KW_NAMES, VM_BUILTIN_NAMES};
/// 名前ごとの可変性（`arg_is_mutable` と同じ表）と `let` の束縛の判断。消費者はネイティブ codegen の
/// 値渡し（1-5）と宣言（1-6）。
pub(crate) use decls::{binding_mutability, let_bind, LetBind, MAX_FINALLY_NEST};
pub use entry::{
    compile_async_body, compile_debug, compile_definition_expr, compile_fn, compile_module_stmt,
    compile_toplevel_stmt,
};
pub use decls::is_toplevel_compile_target;

use code::CodeBuilder;
use flow::FlowState;
use names::NameScopes;

/// コンパイル中の Chunk 1 つ分の状態。
struct Compiler {
    /// 組み立て中の命令列と副表。
    out: CodeBuilder,
    /// 名前の置き場所と見える範囲。
    names: NameScopes,
    /// 開いているループ・ブロック式・`try` と、オペランドスタックの深さ。
    flow: FlowState,
    /// AST 型解決層の注釈（#16 段階(b)/plan A）。node-id で型特化 op の判断に使う。空なら特化しない。
    annotations: Rc<AstAnnotations>,
    /// **どの入口からのコンパイルか**（#52）。挙動の分岐はすべてここから導く。
    mode: CompileMode,
    /// 代入先の今の値を中に持つ辞書のリテラル（組の配列のポインタ, `Chunk::overwritten_dicts` の番号・`overwritten/nested.rs`）。
    overwritten_dicts: Vec<(usize, u16)>,
}

impl Compiler {
    /// 名前を採番し終えた `names` から始める（命令はまだ無い）。
    fn new(mode: CompileMode, annotations: Rc<AstAnnotations>, names: NameScopes) -> Self {
        let out = CodeBuilder::new(names.slots.count(), names.cells.len());
        Compiler { out, names, flow: FlowState::new(), annotations, mode, overwritten_dicts: Vec::new() }
    }
}

/// **コンパイルの入口ごとのモード**（#52）。
///
/// #52 以前は `module_mode` / `name_lookup` / `debug_mode` の 3 bool が別々に立っていた。
/// 入口を足すときに「どれを立てるか」を推測するしかなかった（対応表がどこにも無かった）。
/// 組み合わせをこの enum 1 本に閉じ込め、**判定はすべてメソッド経由**にする。
///
/// ⚠ **新しい入口を足すときはここにバリアントを足す**。`Compiler::new` の呼び出し側で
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
    fn is_module_body(self) -> bool {
        matches!(self, Self::Module)
    }

    /// 自由な識別子を**実行時に名前で引く**か（`LoadName`）。
    ///
    /// `eval()` と同じスコープ走査になるので `scopes` の深さを問わず健全（#41）。
    /// ⚠ #51 まで `debug_mode || name_lookup` と書かれていたが、`DebugRepl` は
    /// 常に `name_lookup` も真だったので**この 1 つに畳める**（挙動は同一）。
    #[inline]
    fn uses_name_lookup(self) -> bool {
        matches!(self, Self::DefinitionExpr | Self::DebugRepl)
    }

    /// デバッガ REPL か。変数参照を slot ではなく名前引きへ落とし、`let dbg::x` を宣言できる（V-E）。
    /// ⚠ `uses_name_lookup` と違い、**融合・FFI 情報の記録も落とす**のはこちらだけ。
    #[inline]
    fn is_debug_repl(self) -> bool {
        matches!(self, Self::DebugRepl)
    }
}

/// `Chunk` のうち**モードごとに違う**メタ情報（#52・`CodeBuilder::finish` の引数）。
///
/// これ以外のフィールドは `CodeBuilder::chunk` に直接組み上がる（#66）ので、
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

#[cfg(test)]
mod mode_tests;
