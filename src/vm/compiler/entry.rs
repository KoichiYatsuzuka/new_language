// vm/compiler/entry.rs — **公開入口**（6 つ）。
//
// `compile_fn`（関数本体）／`compile_toplevel_stmt`（最上位の 1 文・#10-b）／
// `compile_module_stmt`（import モジュール本体・#42）／`compile_definition_expr`（定義文脈の式・#41）／
// `compile_async_body`（async 本体・#9）／`compile_debug`（デバッガ REPL・V-E）。
//
// どれも「名前を採番する（`*_names`）→ `Compiler` で命令を出す → `finish`」の順。
//
// ⚠ **新しい入口を足すときは `CompileMode` にバリアントを足す**（mod.rs）。
// ここで bool を並べない。

use std::collections::HashMap;
use std::rc::Rc;

use crate::ast::{Expr, Param, Stmt};
use crate::interpreter::tw_stats;
use crate::type_check::AstAnnotations;
use crate::vm::chunk::Chunk;
use crate::vm::op::Op;

use super::decls::{collect_expr_decls, collect_nested_decls, declare_stmt_slots};
use super::diag::bail;
use super::names::NameScopes;
use super::{ChunkMeta, CompileMode, Compiler};

/// 診断フック（#10）: 失敗したのに bail 地点が 1 件も記録されなかったら「未帰属」として計上する。
/// 個々の `?` を全て計装する代わりに、取りこぼしを総量で可視化する。`stmt` は最上位の文（関数の本体なら `None`）。
fn report_unattributed(stmt: Option<&Stmt>, compile: impl FnOnce() -> Option<Chunk>) -> Option<Chunk> {
    if !tw_stats::enabled() {
        return compile();
    }
    // bail の分類先を「最上位」へ切り替える（#27。関数側と残タスクが別物なので混ぜない）。
    let _g = stmt.map(tw_stats::ToplevelCompileGuard::new);
    let before = tw_stats::bail_count();
    let out = compile();
    if out.is_none() && tw_stats::bail_count() == before {
        // 未帰属でも**どの文種別か**は分かる。これが無いと 46 件の出所を探せない（#27-c）。
        bail("unattributed", stmt);
    }
    out
}

/// 開発用フック: `AR_VM_DUMP=1` で生成バイトコードを標準エラーへ逆アセンブルする。
/// どの式に型特化 op が乗ったかを目視で確認するために使う（disasm.rs の唯一の呼び元）。
fn dumped(chunk: Chunk, title: &str) -> Chunk {
    if std::env::var("AR_VM_DUMP").is_ok_and(|v| !v.is_empty()) {
        eprintln!("{}", crate::vm::disasm::disassemble(&chunk, title));
    }
    chunk
}

/// 本体の宣言（入れ子のブロックを含む）に slot を振る。
fn declare_body(body: &[Stmt], names: &mut NameScopes) -> Option<()> {
    let r = collect_nested_decls(body, &mut names.slots);
    if r.is_none() {
        bail("nested-decls", None);
    }
    r
}

// ── 関数の本体 ──

/// 関数本体を Chunk へコンパイルする。非対応構文があれば `None`。
///
/// - `params`: 仮引数（可変長は `local::args` として末尾 slot に採番）。
/// - `body`: 解決済み関数本体（リゾルバが `res` を付与済み。**入れ子 `fn` の本体は未解決**）。
/// - `captures`: **不変キャプチャの名前**（#27-d）。クロージャ本体をコンパイルするときだけ非空。
///   末尾に slot を採番し、呼び出し側が `chunk.captured_slots` を見て値を書き込む。
pub fn compile_fn(
    params: &[Param],
    body: &[Stmt],
    annotations: Rc<AstAnnotations>,
    captures: &[String],
    mut_captures: &[String],
) -> Option<Chunk> {
    // 実行時間分布の計測（`--features prof`）。既定ビルドでは消える。
    #[cfg(feature = "prof")]
    let _ct = crate::prof::CompileTimer::new();
    report_unattributed(None, || {
        let (names, meta) = fn_names(params, body, captures, mut_captures)?;
        compile_fn_body(body, annotations, names, meta)
    })
}

/// 仮引数に slot を振る（リゾルバと同順）。
fn declare_params(params: &[Param], names: &mut NameScopes) -> Option<()> {
    for (i, p) in params.iter().enumerate() {
        // 可変長パラメータ（#27）。`bind_args` は**受け取った値を `local::args` という名前で
        // 末尾に 1 つ**束縛する（引数が無ければ `Value::None`）ので、slot も同じ名前・同じ位置に
        // 採番すれば一般バインド経路（`bindings[i]` → slot i）とそのまま一致する。
        // ⚠ **並びが `bind_args` と一致することが健全性そのもの**。パーサは可変長を末尾に
        // しか許さないが、崩れたときに黙って値がずれないよう明示的に確かめる。
        if p.variadic {
            if i + 1 != params.len() {
                bail("variadic-param-not-last", None);
                return None;
            }
            // 型注釈は**要素の型**（`let ...: int`）であって束縛される list の型ではない。
            names.slots.add("local::args", None, p.mutable)?;
            continue;
        }
        let slot = names.slots.add(&p.name, p.type_ann.clone(), p.mutable)?;
        if p.name == "self" {
            names.self_slot = Some(slot);
        }
    }
    Some(())
}

/// 関数の名前を採番する: パラメータ → 本体の直下の宣言（ここまでリゾルバと同順）→ 入れ子のブロックの宣言 → キャプチャ → セル。
fn fn_names(params: &[Param], body: &[Stmt], captures: &[String], mut_captures: &[String]) -> Option<(NameScopes, ChunkMeta)> {
    let mut names = NameScopes::new();
    declare_params(params, &mut names)?;
    // パラメータ数（`self` 含む）。デバッガが「まだ宣言されていないローカル」を隠すのに使う（#1）。
    let n_params = names.slots.count();
    // 本体の直下の宣言。⚠ **採番だけここで行い、載せられるかの判定は `compile_stmt` で行う**（自由変数の判定に
    // `slots` の完成が要るため）。載せられなければそこで bail する。
    for stmt in body {
        match stmt {
            // `static mut x = e`（#27-d）。記憶域はフレームではなく `Interpreter::static_cells`
            // （宣言位置がキーの共有セル）で、呼び出しをまたいで生き残る。名前 → 宣言位置を
            // 控えておき、本体の読み書きを `LoadStatic`/`StoreStatic` に落とす。
            //
            // ⚠⚠ **slot は「使わないが必ず 1 つ消費する」**。リゾルバの `collect_base_decls` は
            // `Stmt::Static` にも `push_base` するので、ここで飛ばすと**以降の base slot が
            // 全部 1 つずれ**、`Resolution::Local(k)` が別の変数（または範囲外）を指す。
            // 実際に `LoadLocal` の添字 out-of-bounds で落ちた。**採番はリゾルバと同順・同数**が契約。
            Stmt::Static(name, _, span) => {
                names.statics.insert(name.clone(), span.clone());
                if name != "_" {
                    names.slots.add_hole(None, true)?; // 穴を空けるだけ（名前は付けない）
                }
            }
            // slot を採番する可能性のある未対応の宣言的文があれば、番号ずれを避けて丸ごと諦める。
            // ⚠ 関数本体の `class` はパーサが弾く（10-16）。以前は Python から変換した関数の `class` を slot に載せていた
            //   （変換器と一緒に pandas_import_plan.md の 3-3 で消した）。
            Stmt::ClassDef { .. }
            | Stmt::TraitDef { .. }
            | Stmt::ProtocolDef { .. }
            | Stmt::NewTypeDef { .. }
            | Stmt::Import { .. }
            | Stmt::FromImport { .. } => {
                bail("decl-prepass", Some(stmt));
                return None;
            }
            // `let` / `mut` / `const` / 組の分解 / 入れ子の `fn`・`gen`・`enum`。⚠ **どれもリゾルバの `collect_base_decls` が
            // `push_base` する**ので、飛ばすと以降の base slot が全部 1 つずれる（`gen` は B13 段階 E・`enum` は #68・組の分解は
            // known_bugs.md #51 で踏んだ）。`_` と既出の名前は増やさない。
            _ => declare_stmt_slots(stmt, &mut names.slots)?,
        }
    }
    // ネストしたブロック（if/while/match のボディ）内の Let/Const/Mut にも
    // フレーム内固定 slot を割り当てる（R0-B: 関数内の全ローカルが平坦 slot）。
    // トップレベル decl は上で採番済みなのでスキップされる。順序は問わない
    // （compile は slots 引きで参照する）。シャドウイング禁止＝同名は非同時生存なので
    // slot 再利用は健全。リゾルバは nested 名を解決しない（Ident のまま）ので衝突しない。
    declare_body(body, &mut names)?;
    names.track_block_locals(n_params);
    let captured_slots = names.slots.add_captures(captures)?;
    let captured_cells = names.add_cell_captures(mut_captures)?;
    names.promote_captured(body)?;
    let meta = ChunkMeta { local_names: names.slots.local_names(), n_params: n_params as usize, captured_slots, captured_cells };
    Some((names, meta))
}

fn compile_fn_body(body: &[Stmt], annotations: Rc<AstAnnotations>, names: NameScopes, meta: ChunkMeta) -> Option<Chunk> {
    let mut c = Compiler::new(CompileMode::Function, annotations, names);
    // **`mut` パラメータのセル昇格に引数を流し込む**（B3）。
    //
    // ⚠⚠ 入れ子 `fn` に可変キャプチャされるローカルはセルへ移すが、**パラメータには
    //    セルへ値を書く文が無い**。`bind_args` は引数を **slot** に置き、昇格後の slot は
    //    穴なので、セルは `build_cells` が作った `Value::None` のまま残る。
    //    ⇒ 閉包が引数を `None` として見る（実測: `fn mk(mut n: int)` で
    //    `mk(99)(3)` の 99 が消え、本体で代入した値だけが見える）。
    //    `mut` ローカルは `Stmt::Mut` が `StoreCellDeepCopy` を出すので埋まっていた。
    //    ⇒ 関数の入口で slot → cell を写す。
    //
    // ⚠ **`StoreCellDeepCopy` ではなく `StoreCell`**。複製するかどうかは `bind_args` が
    //    既に決めている（`let` パラメータは複製済み・`mut` パラメータは呼び出し元と同じ
    //    実体を触るのが仕様）。ここで複製を足すと `mut` 引数の書き戻しが壊れる。
    for slot in 0..meta.n_params as u16 {
        if let Some(&cell) = c.names.cell_by_slot.get(&slot) {
            c.out.emit(Op::LoadLocal(slot));
            c.out.emit(Op::StoreCell(cell));
        }
    }
    c.names.note_fn_groups(body);
    for stmt in body {
        c.compile_stmt(stmt)?;
    }
    // 本体末尾までフォールオフしたら None を返す。
    c.out.emit(Op::ReturnNil);
    Some(dumped(c.out.finish(meta), "<fn>"))
}

// ── 最上位・モジュールの本体 ──

/// 最上位文のうち **Chunk 化を試みる対象か**（#10-c2 / #27-c）。
///
/// 定義文（＝インタプリタ状態への登録）は #10-d の担当で、試しても必ず bail する。
/// ⚠ **「対象外」と「コンパイル失敗」は別物**として扱うこと。呼び出し側がこれを見ずに
/// `compile_toplevel_stmt` の `None` を一律「失敗」と数えると、定義文が失敗に化けて
/// 数字が読めなくなる（実際 `toplevel_FAILED` 511 のうち **336 件が定義文**だった）。
pub fn is_toplevel_compile_target(stmt: &Stmt) -> bool {
    !matches!(
        stmt,
        Stmt::FnDef { .. }
            | Stmt::GenDef { .. }
            | Stmt::ClassDef { .. }
            | Stmt::TraitDef { .. }
            | Stmt::ProtocolDef { .. }
            | Stmt::NewTypeDef { .. }
            | Stmt::EnumDef { .. }
            | Stmt::Import { .. }
            | Stmt::FromImport { .. }
            | Stmt::Field { .. }
            // ⚠ メタ関数の定義は**展開器（Phase 2）が AST から消す**（設計書 §1.5 / D17）ので、
            //   VM に載せる対象ではない。`FnDef` と同じ「定義文＝対象外」の扱いにする。
            //   ⇒ 展開前にここへ来たらツリーウォーク側が明示エラーを出す。
            | Stmt::MetaFnDef { .. }
            // ⚠ 装飾子付きの宣言も展開器が消す。VM に載せる対象ではない。
            //   ⇒ ツリーウォーク側が「展開されていない」と明示エラーを出す。
            | Stmt::MetaDecorated { .. }
    )
}

/// モジュール最上位の**単一文**を Chunk へコンパイルする（#10-b）。
///
/// `compile_fn` との違いは 2 点だけ:
/// - **パラメータも base ローカルも無い**。slot は文の内側（ループ本体・for ターゲット等）の
///   宣言にだけ割り当てる（`collect_nested_decls`）。最上位の宣言は slot ではなくグローバル。
/// - **書き込み先にグローバルを許す**（`toplevel_globals`）。読み取りは従来どおり AST の
///   `Resolution::Global`（#21-b）に従うので、ここで渡すのは書き込み判定のためだけ。
///
/// 対象は**定義文以外のすべて**（#10-b/#10-c/#10-c2）。
///
/// 許可リストではなく**定義文の除外リスト**にしてある。新しい文種別が増えたとき、
/// 許可リストだと黙って取りこぼす（#10-c2 の着手時、式文 909 件が
/// 「まだ試行すらしていない」状態で残っていた）。`compile_stmt` が対応していない文は
/// そこで bail するので、除外リストは「試すだけ無駄と分かっているもの」だけでよい。
///
/// 宣言文（`let`/`mut`/`const`）を含む理由は「宣言が多いから」ではない。
/// **初期化子がループ式**のとき（`mut xs = for i in range(N) -> list[T]: ... loop_yield ...`）
/// 本体が N 回まわるからで、実測では最上位のツリーウォークの **93% がこの形**だった。
/// 「1 回しか実行されない文はコンパイル損」と素朴に考えると取り逃す。
pub fn compile_toplevel_stmt(
    stmt: &Stmt,
    annotations: Rc<AstAnnotations>,
    toplevel_globals: &HashMap<String, bool>,
) -> Option<Chunk> {
    // メインプログラムは Arrow のソースだけ（Python のモジュールの文は `compile_module_stmt`）。
    compile_toplevel_or_module(stmt, annotations, toplevel_globals, CompileMode::Toplevel)
}

/// **import モジュール本体の 1 文**を Chunk へコンパイルする（#42）。
///
/// `compile_toplevel_stmt` との違いは `CompileMode::Module` だけ。モジュール本体は
/// `exec_module` が `push_scope` してから回すので、名前は `scopes[0]` ではなく
/// **push 済みスコープ**に入る。⇒ 代入を `StoreName`（`assign_var` = チェーン探索）にする。
/// 宣言（`DeclareGlobal` → `declare_var` → `scopes.last_mut()`）と
/// 読み（`LoadName`）はもともとチェーンを見るので変更不要。
pub fn compile_module_stmt(
    stmt: &Stmt,
    annotations: Rc<AstAnnotations>,
    module_globals: &HashMap<String, bool>,
) -> Option<Chunk> {
    compile_toplevel_or_module(stmt, annotations, module_globals, CompileMode::Module)
}

fn compile_toplevel_or_module(
    stmt: &Stmt,
    annotations: Rc<AstAnnotations>,
    toplevel_globals: &HashMap<String, bool>,
    mode: CompileMode,
) -> Option<Chunk> {
    debug_assert!(matches!(mode, CompileMode::Toplevel | CompileMode::Module));
    if !is_toplevel_compile_target(stmt) {
        return None;
    }
    // 実行時間分布の計測（`--features prof`）。既定ビルドでは消える。
    #[cfg(feature = "prof")]
    let _ct = crate::prof::CompileTimer::new();
    report_unattributed(Some(stmt), || {
        let mut names = toplevel_names(stmt)?;
        names.toplevel_globals = toplevel_globals.clone();
        let meta = ChunkMeta { local_names: names.slots.local_names(), ..ChunkMeta::default() };
        let mut c = Compiler::new(mode, annotations, names);
        c.compile_stmt(stmt)?;
        // 最上位文は値を返さない（`Return` は型検査が最上位で禁じる）。
        c.out.emit(Op::ReturnNil);
        Some(dumped(c.out.finish(meta), "<toplevel>"))
    })
}

/// 最上位の 1 文の**内側**の宣言（ループの本体・ブロック式の中）を採番する。すべてブロックの中の名前（R-1）。
///
/// ⚠ 宣言文は **`collect_nested_decls` に渡してはいけない**（#10-c）。
/// あれは「その文が宣言する名前」に slot を割り当てるが、最上位の宣言はグローバルであって
/// slot ではない。slot を振ると `store_target` が slot 側を優先してしまい、
/// `DeclareGlobal` が出ずに値がフレームへ消える。初期化子の**内側**の宣言だけを採番する。
fn toplevel_names(stmt: &Stmt) -> Option<NameScopes> {
    let mut names = NameScopes::new();
    match stmt {
        // `let a, b = t` も宣言文（#27-c）。ターゲットは最上位ではグローバルなので
        // slot を振らない — 振ると `Op::LetTuple` が slot 束縛側を選び、値がフレームへ消える
        // （`collection.ar` の `tx` が実例）。
        Stmt::Let(_, _, e, _) | Stmt::Mut(_, _, e, _) | Stmt::Const(_, _, e, _) | Stmt::LetTuple { value: e, .. } => {
            if collect_expr_decls(e, &mut names.slots).is_none() {
                bail("nested-decls", None);
                return None;
            }
        }
        _ => declare_body(std::slice::from_ref(stmt), &mut names)?,
    }
    names.track_block_locals(0);
    names.promote_captured(std::slice::from_ref(stmt))?;
    Some(names)
}

// ── 定義文脈の式 ──

/// **定義文脈の式**を Chunk へコンパイルする（#41）。
///
/// クラスのフィールド既定値・`enum` の値・デコレータ式は**定義文の一部**なので
/// `compile_toplevel_stmt` の対象外（定義文は除外リストに入っている）。それでも中身は
/// 任意の式で、`block:` / `if` / `for` 式を書ける。ここを VM に載せないと
/// **ツリーウォークの制御フローが生き続ける**（#33 が削除できない理由だった）。
///
/// `compile_toplevel_stmt` との違い:
/// - **文ではなく式**をコンパイルし、値を `Return` で返す。
/// - **自由な識別子は `LoadName`**（`CompileMode::uses_name_lookup`）。定義文の実行位置は最上位とは限らず
///   （import モジュール本体の中など）、`scopes[0]` 限定の `LoadGlobal` では
///   ツリーウォークの `eval()` と答えが変わる。名前引きなら深さを問わず一致する。
/// - **書き込み先は slot だけ**（`store_target` が名前で読むモードで bail する）。
///   式の中で宣言したローカルは `collect_expr_decls` が slot を振るので影響しない。
pub fn compile_definition_expr(expr: &Expr, annotations: Rc<AstAnnotations>) -> Option<Chunk> {
    let mut names = NameScopes::new();
    collect_expr_decls(expr, &mut names.slots)?;
    // 式の中の宣言（ブロック式の本体）はすべてブロックの中の名前（R-1）。
    names.track_block_locals(0);
    let meta = ChunkMeta { local_names: names.slots.local_names(), ..ChunkMeta::default() };
    let mut c = Compiler::new(CompileMode::DefinitionExpr, annotations, names);
    // Chunk の先頭がそのまま式なので、深さ 0 を最初の式へ伝える（#34）。
    c.flow.pending = Some(0);
    // 式の始まりを文の位置にする（エラーの `<module>` の枠の位置・生成コードの `llvm_codegen::module_init` と同じ）
    if let Some(span) = crate::toplevel_code::leading_span(expr) {
        c.out.pending_stmt = Some(c.out.add_span(&span));
    }
    c.compile_expr(expr)?;
    c.out.emit(Op::Return);
    Some(c.out.finish(meta))
}

// ── 非同期タスクの本体 ──

/// `mng <- async->T: body` の**本体**を Chunk へコンパイルする（#32）。
///
/// 本体は「値を返すブロック式」（`block_return v` が結果）なので、`compile_fn` ではなく
/// `compile_block_expr` の上に `Return` を載せた形にする。
///
/// `captures` は submit 時に写した環境の (変数名, 可変か)（`let` は深いコピー・`mut` は中身を共有）。
/// #27-d 段階 1 と同じく**末尾に slot を採番**し、実行側が `chunk.captured_slots` を見て
/// 値を書き込む（名前で引くので `env` の並びに依存しない）。
///
/// ⚠ **worker スレッドは型注釈を持てない**（`AstAnnotations` は `Rc` ベースで `Send` でない）。
/// 呼び出し側は空の注釈を渡すので**型特化 op は乗らない**が、
/// 注釈は最適化ヒントであって意味論の根拠ではない（#15e の原則）ので結果は変わらない。
///
/// ⚠ **worker のスコープは `[globals, env]` の 2 段**。ここで slot に載らない自由名は
/// `LoadName`（`get_val`）に落ちる必要があるので、`toplevel_globals` に env の名前を入れて
/// 最上位モード扱いにする（`frame_floor` は 0 のままで、覗かれて困る呼び出し元も居ない）。
pub fn compile_async_body(body: &[Stmt], annotations: Rc<AstAnnotations>, captures: &[(String, bool)]) -> Option<Chunk> {
    let mut names = NameScopes::new();
    declare_body(body, &mut names)?;
    names.track_block_locals(0);
    // 捕捉環境は末尾（#27-d 段階 1 と同じ理由・同じ表）。
    let mut capture_names: Vec<&(String, bool)> = captures.iter().collect();
    capture_names.sort();
    let mut captured_slots: Vec<(String, u16)> = Vec::with_capacity(captures.len());
    for (name, is_mut) in capture_names {
        // 本体が宣言する名前は渡さない。見えている名前の宣言し直しは静的エラーなので、同じ名前の外の変数はここから見えない
        // （タスクの後ろや別のブロックの宣言）。⚠ 以前は諦めていて、タスクが `VmForceError` で失敗した（known_bugs.md #141）
        if names.slots.contains(name) {
            continue;
        }
        // ⚠ 以前はどれも不変としていて、`mut` の変数へ C の関数が書いた値が捨てられ、`let snap = data` が写さなかった（known_bugs.md #141）
        captured_slots.push((name.clone(), names.slots.add(name, None, *is_mut)?));
    }
    names.promote_captured(body)?;
    // ⚠ **空でないと `reads_by_name` が偽になり `LoadGlobal` へ落ちる**。名前の中身は
    // 書き込み判定にしか使わないので、捕捉名を入れておけば足りる（`CompileMode` の doc）。
    // ⚠ 捕捉名の可変性はここでは判らないので**保守的に可変**とする
    // （`arg_is_mutable` の既定と同じ側。C・H 修正でも挙動を変えない）。
    names.toplevel_globals = captures.iter().map(|(n, _)| (n.clone(), true)).collect();
    // 捕捉した `mut` の変数も入れ子の `fn` と 1 つのセルを共有する。値は slot に届くので、入口で写す（`compile_fn_body` の B3）。
    // ⚠ 以前は入れ子の `fn` が写しを持ち、書き込みが本体に見えなかった（known_bugs.md #141）
    let capture_cells: Vec<(u16, u16)> =
        captured_slots.iter().filter_map(|(_, slot)| Some((*slot, *names.cell_by_slot.get(slot)?))).collect();
    let meta = ChunkMeta { local_names: names.slots.local_names(), captured_slots, ..ChunkMeta::default() };
    let mut c = Compiler::new(CompileMode::AsyncBody, annotations, names);
    for (slot, cell) in capture_cells {
        c.out.emit(Op::LoadLocal(slot));
        c.out.emit(Op::StoreCell(cell));
    }
    // async 本体は Chunk の先頭＝オペランドスタックは空（#34）。
    // アノテーションは持たない（`mng <- async->T:` の T は代入先の型で、`block_return` の
    // 実行時検査はツリーウォークでも走らない＝`BLOCK_RETURN_EXPECTED_TYPE` は空・#35）。
    c.compile_block_expr(body, Some(0), None, true)?;
    c.out.emit(Op::Return);
    Some(dumped(c.out.finish(meta), "<async>"))
}

// ── デバッガの REPL ──

/// デバッガ REPL の 1 文をデバッグモード（名前引きアクセス）でコンパイルする。
/// 対応: 式文（値を `Return`）・`let/const dbg::name = 式`（`DeclareName`）。
/// メソッド呼び出し・添字・制御フロー等は `None`（呼び出し側がツリーウォークへフォールバック）。
pub fn compile_debug(stmt: &Stmt) -> Option<Chunk> {
    // デバッグ経路は注釈を持たない（空＝型特化しない）。
    let mut c = Compiler::new(CompileMode::DebugRepl, Rc::new(AstAnnotations::default()), NameScopes::new());
    match stmt {
        Stmt::Expr(e, ..) => {
            c.compile_expr(e)?;
            c.out.emit(Op::Return); // 式の値を返す（呼び出し側が表示）
        }
        Stmt::Let(name, ty, e, _) | Stmt::Const(name, ty, e, _) if name != "_" => {
            c.compile_expr(e)?;
            c.emit_coerce_binding(ty, e);
            let ni = c.out.add_name(name);
            c.out.emit(Op::DeclareName(ni));
            c.out.emit(Op::ReturnNil);
        }
        _ => return None,
    }
    // ⚠ **覗き穴最適化を掛けない**（#52 以前からの挙動。差を消すのは別タスク）。
    Some(c.out.into_chunk(ChunkMeta::default()))
}
