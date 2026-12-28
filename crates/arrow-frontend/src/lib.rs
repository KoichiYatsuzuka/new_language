//! arrow-frontend — Arrow のフロントエンド（字句解析 → 構文解析 → 静的型検査）を
//! エディタ／wasm32 向けに切り出したクレート。
//!
//! # なぜ別クレートなのか
//!
//! ルートパッケージ `arrow` は `pyo3` と `libloading` に依存しており、wasm32 に載らない。
//! しかし調べてみると、その依存は**すべて `src/interpreter/` と `src/partial_compiler/`
//! に閉じている**（`src/lexer` / `src/parser` / `src/type_check` の使用箇所は 0）。
//! そこで「同じソースファイルを `#[path]` で取り込む、依存の軽い別クレート」を用意すれば、
//! **Rust 側のコードを 1 行も複製せずに**フロントエンドだけを wasm 化できる。
//!
//! この構成の要点は、VS Code 拡張が使う解析器が
//! **`cargo run` が使う解析器と同一のソース**であること。TypeScript 側に言語仕様の
//! 判断を一切置かないため、定義上「拡張だけ解釈がずれる」ことが起こらない。
//!
//! # import 先の読み込み
//!
//! import 先も CLI と**同じ処理**（`src/parser/imports/`）で読む（editor_import_resolution_plan.md 3-2）。
//! 違うのは次の 2 つだけ:
//! - ファイルの読み方: wasm はファイルを持たないので、`src/import_fs.rs` の wasm 版がホスト
//!   （`vscode-extension/src/wasm_host.ts`）に頼む
//! - 実行時のためだけの処理をしない（`import[rs]` の `cargo build`・`.arc` の DLL の登録・`.ars` の書き出し）。
//!   `editor` feature（既定で有効）の `#[cfg]` で分ける
//!
//! 読み込んだモジュールは解析をまたいで保持し、ホストがファイルの変更を知らせたときだけ捨てる
//! （`analyze::invalidate_modules`）。

// ── ルート crate と共有するソース ────────────────────────────────────────────
// パスは**このファイルからの相対**。実体はリポジトリ直下の `src/`。
#[path = "../../../src/ast/mod.rs"]
pub mod ast;
#[path = "../../../src/token.rs"]
pub mod token;
// 組み込みの名前の表（パーサ・型検査・評価器が引く）
#[path = "../../../src/builtin_names.rs"]
pub mod builtin_names;
#[path = "../../../src/decl_names.rs"]
pub mod decl_names;
// 制限付き依存型の構文木（dependent_types_plan.md）。
#[path = "../../../src/dep_syntax.rs"]
pub mod dep_syntax;
#[path = "../../../src/expr_walk.rs"]
pub mod expr_walk;
#[path = "../../../src/stmt_walk.rs"]
pub mod stmt_walk;
// `interpreter/resolver.rs` が使う（拡張は解決を走らせないが、同じファイルをビルドする）
#[path = "../../../src/ast_rewrite.rs"]
pub mod ast_rewrite;
#[path = "../../../src/default_fns.rs"]
pub mod default_fns;
#[path = "../../../src/builtin_instances.rs"]
pub mod builtin_instances;
#[path = "../../../src/nested_decorators.rs"]
pub mod nested_decorators;
#[path = "../../../src/nested_templates.rs"]
pub mod nested_templates;
#[path = "../../../src/trait_class_fns.rs"]
pub mod trait_class_fns;
// 定義文が定義するときに評価する式の一覧（VM のコンパイラが、式の始まりの位置を引く）。
#[path = "../../../src/toplevel_code.rs"]
pub mod toplevel_code;
// 式・文の直下の部分を書き換えられる参照で列挙する（評価コアのリゾルバが使う）
#[path = "../../../src/walk_mut.rs"]
pub mod walk_mut;
// `import` が束縛するテンプレートの名前（パーサと単相化が使う・open_bugs.md の #81）。
#[path = "../../../src/template_imports.rs"]
pub mod template_imports;
#[path = "../../../src/trait_home.rs"]
pub mod trait_home;
#[path = "../../../src/trait_info.rs"]
pub mod trait_info;
// `import` した宣言のメタ情報（metafn_env_plan.md D-14）。
#[path = "../../../src/meta_home.rs"]
pub mod meta_home;
#[path = "../../../src/module_names.rs"]
pub mod module_names;
// テンプレートの AST 置換（タスク 2-7）。単相化（2-8）を展開器・型検査から呼ぶため。
#[path = "../../../src/template_subst.rs"]
pub mod template_subst;
// `import[py] time` / `math` の同梱型スタブ。`include_str!` なので fs も syscall も
// 使わず、そのまま wasm に載る。`src/py_stubs.rs` 冒頭 doc が「置き場所が `src/` 直下
// なのはこの crate が取り込むため」と書いている、その取り込み。
#[path = "../../../src/py_stubs.rs"]
pub mod py_stubs;
// import の探索規則とモジュールの同一性（相対 import）。パーサと実行時が共有する。
#[path = "../../../src/module_path.rs"]
pub mod module_path;
// import の処理が外界（ファイル・環境変数・Python の場所）に触る唯一の窓口
// （editor_import_resolution_plan.md 2-1）。`module_path` が使う。
#[path = "../../../src/import_fs.rs"]
pub mod import_fs;
// `ar_config.json`（Python の探索先・C# の DLL の領域など）の読み取り。import の処理が使う。
#[path = "../../../src/ar_config.rs"]
pub mod ar_config;
// コンパイル済みモジュール（`.arc`）の形式の読み取り（埋め込みソースから型を読む・3-2）。
#[path = "../../../src/arc_format.rs"]
pub mod arc_format;
// C/C++ のヘッダから型の情報を読む部分（`import[cpp-*]` の型の出所・2-2）。
#[path = "../../../src/cpp_header/mod.rs"]
pub mod cpp_header;
// Rust crate のソースから型の情報を読む部分（`import[rs]` の型の出所・2-2）。
#[path = "../../../src/rs_crate/mod.rs"]
pub mod rs_crate;
// 文字列の値の中身（AST の文字列リテラルとインタープリタの `Value::Str`・speed_plan.md 2-32）
#[path = "../../../src/shared_text.rs"]
pub mod shared_text;
// 走っている非同期タスクのスレッドの数（`shared_text` と評価コアが読む）
#[path = "../../../src/live_tasks.rs"]
pub mod live_tasks;
// スレッドのスタックの残りと、深くつながった値を再帰せずにたどる仕組み（評価コアが使う・open_bugs.md #59 / #78）
#[path = "../../../src/thread_stack.rs"]
pub mod thread_stack;
// 診断 `obj_census`（object_memory_plan.md 3-8）。`shared_text` と評価コアが数える。拡張では feature を立てないので何もしない
#[path = "../../../src/obj_census.rs"]
pub mod obj_census;
// 診断 `AR_VM_RUNS`: 解析器の入口が呼ぶ
#[path = "../../../src/run_report.rs"]
pub mod run_report;
#[path = "../../../src/lexer/mod.rs"]
pub mod lexer;
#[path = "../../../src/parser/mod.rs"]
pub mod parser;
#[path = "../../../src/type_check/mod.rs"]
pub mod type_check;
// ── 評価コア（メタ関数の展開時評価に要る）────────────────────────────────
// ⚠ ルート crate を `--no-default-features`（= `native` 無効）でビルドしたときと
//   同じ構成。FFI・Python 相互運用・別プロセスブリッジは同名スタブに差し替わる。
//   この crate は `native` feature を持たないので、常にスタブ側が選ばれる。
//   作業分割は implementation_logs/eval_core_extraction_plan.md を参照。
// 「読むだけの関数」の解析（copy_alloc_speed_plan.md 4-1）。インタープリタが結果の型を持つので要る
#[path = "../../../src/init_moves.rs"]
pub mod init_moves;
#[path = "../../../src/self_reads.rs"]
pub mod self_reads;
#[path = "../../../src/readonly_fns.rs"]
pub mod readonly_fns;
#[path = "../../../src/vm/mod.rs"]
pub mod vm;
#[path = "../../../src/interpreter.rs"]
pub mod interpreter;
// ⚠ VM が `Op::MakeCode` で参照する（タスク 2-0）ので、こちらにも載せる。
#[path = "../../../src/meta_expand/mod.rs"]
pub mod meta_expand;

// ── このクレート固有のコード ─────────────────────────────────────────────────
pub mod analyze;
#[cfg(target_arch = "wasm32")]
pub mod wasm;
