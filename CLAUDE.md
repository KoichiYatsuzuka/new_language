# CLAUDE.md

Guidelines for Claude Code when working in this repository.

## Project Overview

**Arrow** is a custom scripting language targeting LLVM IR.
It aims to provide a Python-based syntax with static type checking and additional custom extensions.

- File extension: `.ar`
- Implementation language: **Rust** (main, `src/`) and **Python** (`impl_python/`)
- Indentation-based block structure (Python-style)
- やりとりは日本語で行う。
- Python実装は現在停止中。更新は支持があるまで行わない。

For the full directory layout and what each file is responsible for, use the `codebase-map` skill.
For a map of which subsystem (lexer/parser/type-checker/interpreter/VS Code extension) supports what, use the `architecture-overview` skill.

## Commands

### Rust implementation (primary)

```bash
cargo build                        # Compile
cargo run -- -src <file.ar>        # Execute a .ar file
cargo run -- <file.ar>             # Positional argument also supported
cargo run -- --repl                # Start interactive REPL
cargo test                         # Run all tests
cargo test <name>                  # Filter tests by partial name match
cargo clippy                       # Lint
cargo fmt                          # Format
cargo run -- --compile <file.ar>   # Partially compile a module (see partial-compile skill)
cargo run -- --standalone <file.ar> -o <dir> # Compile the entry and every module it reaches into <dir>/modules/ and copy the launcher as <dir>/<entry>.exe + the DLL (full_compile_plan.md 2-3 / 3-4)
cargo run -- --standalone <file.ar> -o <dir> --target linux-aarch64 # The same for another OS / CPU (also --compile, --standalone-exe; --bundle knows it from the folder; Linux x86_64 / aarch64 / riscv64, Windows and macOS). Needs clang + lld and the parts in <arrow's folder>/targets/<target>/ (scripts/platforms/cross_build.py <target> --parts <arrow's folder>; full_compile_plan.md 8-3 / 8-4)
cargo run -- --standalone-exe <file.ar> -o <dir> # The same program as one exe <dir>/<entry>.exe: the modules' machine code linked with arrow_standalone_rt.lib (full_compile_plan.md 6-7)
cargo run -- --bundle <dir> -o <file.exe> # Pack the modules/ of a --standalone folder onto a copy of arrow_standalone.exe: one exe that runs alone (full_compile_plan.md 4-1)
cargo build --release -p arrow-runtime -p arrow-launcher -p arrow-standalone  # The auxiliary DLL arrow_runtime.dll (3-3), the launcher arrow_launcher.exe (3-4), the static library arrow_standalone_rt.lib (6-7) and the one-exe base arrow_standalone.exe (4-1) next to arrow.exe; none contains the VM (they link arrow-core; 6-5) — `--standalone` copies the first two, `--standalone-exe` links the library, `--bundle` uses the last
cargo check -p arrow-core          # The runtime lib without the VM: the same src/ with the feature `vm` off (full_compile_plan.md 6-3; checked by test_build_gate)
cargo test -p arrow-runtime -p arrow-launcher -p arrow-standalone  # Run .arc entries through the DLL / a launcher folder / a linked or bundled exe (not part of `cargo test`)
cargo run -- --compile-cs <file.dll> # Generate .ars stub from a .NET DLL (import[cs-dll]/import[cs-proc])
cargo run -- --gen-cs-exports <managed.dll> -o <file.cs> # Generate the cs-dll [UnmanagedCallersOnly] exports (C#)
```

⚠ Tests that need resources outside the repository read their location from the `"test"` section of `ar_config.json`
(e.g. `"test": { "dxlib_header": "examples/DxLib/DxLib.h" }` — relative to the config file). A test whose resource is not
configured prints `SKIPPED: …` and passes; a configured path that does not exist fails (`ar_config::require_test_resource`,
ffi_value_exchange_plan.md 7-33).

### VS Code 拡張のフロントエンド（wasm）

```bash
# 拡張が使う解析器。src/lexer, src/parser, src/type_check を #[path] で取り込んだ別クレート。
cd crates/arrow-frontend && cargo build --release --target wasm32-unknown-unknown
# ↑ make-vsix.ps1 が自動で実行するので、通常は個別に叩かなくてよい
```

拡張は**この wasm 以外に解析ロジックを持たない**。文法を追加すれば再ビルドだけで追随する。
import 先も CLI と**同じ処理**（`src/parser/imports/`）で読む。ファイルの読み込みだけは wasm から
ホスト（`vscode-extension/src/wasm_host.ts`）に頼むので、⚠ **import の処理は `std::fs` / `std::env` を
直接呼ばず `src/import_fs.rs` を通すこと**（通さないと拡張だけ型が付かない）。実行時のためだけの処理
（DLL のビルド・`cargo`）は `#[cfg(not(feature = "editor"))]` で分ける。

### Python implementation (`impl_python/`)

```bash
# Run from the repository root
python -m impl_python <file.ar>

# Examples
python -m impl_python examples/basics/variable.ar
python -m impl_python examples/basics/control_flow.ar
```

## Verification / measurement scripts (`scripts/`, PowerShell)

**All live scripts are in [scripts/](scripts/)** — run them from the repository root as `./scripts/<name>.ps1`. Every one of them is still in use — anything superseded lives in
[_archive/](_archive/) with the reason. Full details (arguments, known traps) are in the script table of
[BYTECODE_VM_PLAN.md](implementation_logs/BYTECODE_VM_PLAN.md); **which gate to run for which kind of change** is in the
`language-dev-principles` skill.

**Regression gates — run these after changing the language**

| Script | What it checks | Run it when |
|---|---|---|
| **`gates_every_time.ps1`** | **「毎回」のゲートの入口**: `test_build_gate` → `gate/` の `.arc` を作る（`compile_arcs`・`-SkipArcs` で飛ばす）→ `gate/` のテストを 1 回だけ走らせる（並列・約 30 秒）→ 判定（下の `gate_expect` / `force_gate` / `gate_kinds` と同じ）→ 下の `cli_errors.py`。1 つでも落ちたら exit 1。最後の行は `GATES-EVERY-TIME: OK` | **毎回**（言語を変えたら必ず） |
| `gate_worktree.ps1 [-Skip wasm,repl]` | **ステージした内容だけ**を別の作業ツリー（隣の `nl_gate`・このスクリプト専用）でビルドし、`structure_check`・`gates_every_time`・単体テスト（`cargo test --lib`）・`repl_session`・`stale_doc_refs`・`compare_wasm_frontend`・`metafn_env` を通す。最後の行は `GATE-WORKTREE: OK <tree>`。通った tree を `git commit-tree` でそのままコミットにする（使い方はスクリプトの先頭） | タスクのゲートを**裏で**走らせ、待つ間に手元で次のタスクを編集するとき |
| `test_build_gate.ps1` | **`cargo test`（debug）がビルドできるか**（`cargo test --no-run`）と、**評価コア**（`cargo check --no-default-features --features vm`・`target/nodefault`）・**VM の無い lib**（`cargo check -p arrow-core`）・**VS Code 拡張のフロントエンド**（`crates/arrow-frontend` の `cargo check`）がビルドできるか | **毎回**（`gates_every_time` / `scan_examples` / `force_gate` が前段で自動実行。`-SkipTestBuild` で飛ばせる） |
| `gate_expect.ps1` | `gate/` のテストを照らす: 正常系は exit 0 で診断 0 件（結果はテストのコードの中で確かめる）、禁止の形（`_error`）は**期待した行で期待した段階・種類のエラーが出て、ほかのエラーが出ない**こと | **毎回**（`gates_every_time` に含む） |
| `scan_examples.ps1` | `gate/` の正常系が失敗しないか（タイムアウト付き）。`-Root examples` で利用者向けの例題 | **毎回**（`gates_every_time` の判定が含む） |
| `force_gate.ps1` | VM に載らない構文が無いか（`VmForceError` 0 件）。既定は `gate/`、`-Root examples` で例題（GUI を含む） | **毎回**（`gates_every_time` に含む） |
| `gate_kinds.ps1` | 静的なエラーと警告の**全部の種類**（`TypeErrorKind` / `TypeWarningKind`）に、`gate/` で期待を持つテストがあるか。届かない種類は理由つきの一覧 | **毎回**（`gates_every_time` に含む）。**種類を足したら**テストを足す |
| `platforms/cli_errors.py --bin <dir>` | ファイルを作るコマンド（`--compile`・`--standalone`・`--standalone-exe`・`--bundle` など）が、だめな引数・知らない相手（`--target`）・足りない部品を、決まった文のエラーと exit 1 で断り、ファイルを 1 つも作らないか（一覧は `gate/cli/build_errors.txt`・約 1 秒・full_compile_plan.md 8-9）。`--version`・`--help` が答えを表示するかも見る（`gate/cli/answers.txt`） | **毎回**（`gates_every_time` と `platform_gate.py` に含む）。**断る形を足したら**一覧に 1 行足す |
| `dependent_types.ps1 [-Reasons]` | 制限付き依存型の受け入れ試験の「期待どおり n / 全 m」（全部 `gate/lang/dependent/` にある。まだ通らない試験を足すときは `scripts/dependent_types/` に置く） | **依存型（`<\|N\|>`・`{}`・`tag`）**を触ったとき（`dependent_types_plan.md` 1-3） |
| `metafn_env.ps1 [-Reasons] [-CliOnly] [-SkipBuild]` | メタ関数の作成環境の目標の試験の「通った数 / 全部」（検体は `scripts/metafn_env/`・まだ無い機能を先に書いてある・期待は `# wants: <error\|parse\|any> "断片"`）。arrow.exe の診断のほか、拡張を `target/metafn_env` にビルドして補完・ホバー・引数の表示・括弧の設定も見る（`vscode-extension/` には書かない） | **`metafn_env_plan.md` の各タスク**で（件数を計画書に書く） |
| `metafn_syntax.ps1 [-Reasons]` | メタ関数の新しい構文（`meta` / `pre` / `reflect(..)` / `@`）の目標の試験の「通った数 / 全部」と、旧構文の残る `.ar` の数（検体は `scripts/metafn_syntax/`・判定は `metafn_env.ps1` と同じ） | **メタ関数の構文**（`meta` / `pre` / `reflect(..)` / `@`）を触ったとき |
| `check_examples.ps1` | 利用者向けの例題（`examples/` の 9 カテゴリ）: 正常の例題は exit 0、`_error` は exit が 0 でない。走らせない例題（ウィンドウ・対話など）は型検査だけする（`AR_CHECK_ONLY=1`） | **リリースのとき**（`release.ps1` が版を上げる前に呼ぶ）。例題を直したとき |
| `compare_python_impl.ps1` | 参照実装 `impl_python` との stdout 差分 | **凍結中**（2026-11-23・`impl_python` の更新を止めているため。理由はスクリプトの先頭） |
| `structure_check.ps1 [-Update] [-Pairs] [-Edges [-From a -To b]]` | ソースの大きさ（ファイル 1000 行・関数 200 行・型 500 行）・重複（8 行以上の完全一致）・ディレクトリの間の循環と参照の総数が、上限と例外の一覧（`scripts/structure_check/exceptions.json`・理由つき）に収まるか（structure_plan.md・約 5 秒） | **`src/` を変えたとき**。減ったら `-Update` で例外の上限を下げる |
| `stale_doc_refs.ps1` | コメント中の識別子が src に実在するか | **識別子を改名・削除したら必ず** |
| `hash_eq_identity.ps1` | 同一性で扱う型の一覧がハッシュ側と等値側で一致するか | **`Value` に種別を足した / ハッシュ・等値を触ったとき**（ずれると「入れたのに引けない辞書」になる）|
| `compare_bytecode.ps1 -A <base.exe>` | 2 バイナリのバイトコードが同一か（`gate/` の全テスト・チャンクの並びは見ない） | **VM コンパイラ**を触ったとき（「挙動不変」の主張はこれ） |
| `compare_outputs.ps1 -A <base.exe>` | `gate/` の全テストの exit / stdout / stderr / 診断が同一か | **解釈側**を触ったとき（bytecode は自明に一致してしまう） |
| `compare_import_paths.ps1 -A <base.exe>` | import 系 13 件（`gate/ffi/`）の出力が同一か | **import / FFI** を触ったとき（全件の `compare_outputs` より先に短く回す） |
| `dump_native_ir.ps1 -OutDir <dir>` | 生成 LLVM IR が byte-identical か | **ネイティブ codegen** を触ったとき（最強の検査） |
| `compare_native_ir.ps1 -A <base.exe> [-BEnv K=V]` | `gate/` と `examples/` の native のモジュール**全部**で、2 つの exe の生成 IR が同じか（`AR_DUMP_LL`・clang は呼ばない・表の型の行は除く・.arc / .ars は戻す。exe のハッシュで `target/ir_dump/` に保存）。`-BEnv AR_OWNED_ADDR_TEST=1` で試験用のフラグの IR を見る（object_memory_plan.md 3-9） | **ネイティブ codegen** を触って「フラグが無ければ IR は同じ」と言うとき（`dump_native_ir` の全モジュール版） |
| `handle_census.ps1 [-A <base.exe>] [-Functions] [-Dynamic]` | **生成コードがインタープリターのどこに頼っているか**: 一覧の全部の native のモジュールの生成 IR で、コールバックの呼び出し箇所を頼り方（Handle: アリーナのハンドル・Arena: 保存点と巻き戻し・Bridge: ポインタとハンドルの変換・Interp: インタープリターの状態・Runtime: ポインタとエラーのフラグだけ）ごとに数える（`compare_native_ir` の保存を使う・表は `llvm_codegen/cb_census.rs`。表に無いエントリは exit 1）。`-A` で基準の exe との差。`-Dynamic` は gate の `.arc` を `AR_CB_COUNT` つきで作り直し、正常系を走らせて**実行時に呼んだ回数**を数える（終わったら作り直す・`src/cb_count.rs`）（object_memory_plan.md 3-15） | **生成コードをポインタへ移す段**（D-8・3-10〜3-16）の前後。**コールバックを足したら**表にも足す |
| `check_native_ir_abi.ps1` | 例題の .arc の元を全部コンパイルし直し、生成 IR の**直接呼び出し（`@X_impl` / `@X_fast`）が定義と同じ型か**・**DLL が埋め込まれたか** | **ネイティブ codegen の呼び出し規約・適格判定**を触ったとき（型の違う直接呼び出しは clang が通し、実行時にごみを読む） |
| `obj_census.ps1` | **生成コードの参照カウントの数え違い**: feature `obj_census` つきの exe を `target/objcensus` に作り、`gate/` の正常系を VM だけ（`AR_OBJ_CENSUS_VM_ONLY=1`・`.arc` の機械語を使わない）とコンパイル済みで走らせ、終わったときに生きているオブジェクト（インスタンス・list / dict / set・文字列のボックス）の数が同じか・0 か（既知の 6 件は一覧・open_bugs.md #53）。放したブロックの確保を返さずフラグを書くので、二重の解放は止まる（`src/obj_census.rs`・object_memory_plan.md 3-8）。`-OwnedTest` は gate/ の .arc を試験用のフラグ（`AR_OWNED_ADDR_TEST=1`・持っているポインタの後始末の経路・3-9）で作り直して走らせ、終わったらフラグなしで作り直す | **生成コードの参照カウント・確保と解放**を触ったとき（D-8 の 3-9〜3-14 は各段で） |
| `compile_arcs.ps1` | コンパイル済みモジュール（`.arc`）を一覧（`gate/arc_modules.txt`・`examples/arc_modules.txt`）の `.ar` から今の exe で作る（無い・`.ar` か exe より古いものだけ。`-Force` で全部・並列）。⚠ **`.arc` は git で追跡しない**（2026-12-04・利用者の決定・`.gitignore`）。モジュールを足したら一覧にも足す | `gates_every_time` / `check_examples` が前段で自動実行。手で作るときと A/B の基準の exe で作るとき |
| `gate_fresh_arc.ps1` | `gate/` の `.arc` を**今の exe で全部作り直して**（`compile_arcs -Force`）`gate/` 全部が通るか | **ネイティブ codegen の意味**を触ったとき（`gates_every_time` も古い `.arc` は作り直すので、ほぼ同じ。強制したいとき） |
| `repl_session.ps1` | 対話 REPL の golden（`gate/repl/` の `.in` / `.out` の対を全部） | **REPL / 最上位実行**を触ったとき |
| `debug_session.ps1` | デバッガのステッピングの golden（`gate/debugger/`） | **デバッガ / 行テーブル**を触ったとき |
| `tw_stats.ps1` | ツリーウォークが定義文だけかの内訳（`gate/`） | **VM の適格範囲**を触ったとき |
| `syntax_cov.ps1` | **`gate/` が一度も書いていない構文**（`NESTED-GAP`）。`-Root examples` で例題 | **新しい構文・文脈**を扱うとき |
| `type_obligations.ps1` | **型義務 152 件のどれで型検査が走っているか**（`STATIC`/`RUNTIME`/`NONE`）。退行すると exit 1 | **型検査を触ったとき**（`syntax_cov` が構文、こちらが型義務の網の目） |
| `compare_wasm_frontend.ps1` | VS Code 拡張の wasm フロントエンドが `arrow.exe` と**同じ診断**を出すか（`gate/` の全 `.ar`・import 先を含む。`-Root examples` で例題。wasm は 1 プロセスで全ファイル、exe は `AR_CHECK_ONLY=1` で実行せず結果を exe のハッシュで保存）。⚠ wasm は作らない（先に再ビルドする） | **lexer / parser / type_check / import の処理を触ったとき**（拡張だけ解釈がずれるのを防ぐ唯一の網） |
| `compare_tm_grammar.ps1` | VS Code 拡張の **TextMate 文法**が lexer と**同じ範囲を文字列・コメント**とするか（`gate/` の全部＋`vscode-extension/test_fixtures/`。`-Root examples` で例題。前の行から文字列を持ち越す `SPILL` 0 件）と、文法のキーワード一覧が `src/lexer/keyword.rs` と一致するか。括弧の対応付けは文法の判定だけで決まる | **`arrow.tmLanguage.json` を触ったとき**と、**lexer の文字列・コメント・キーワードを触ったとき** |
| `check_ptr_protocol.ps1` | `PtrProtocol` の C ヘッダ・C# のコピーを実際にコンパイルし、Arrow（Rust）のコピーと**同じレイアウト**か（大きさ・スロットの位置・flags） | **`bridge/ptr_protocol/` か `value/ptr.rs` の `PtrProtocolRaw` を触ったとき**（MSVC と dotnet が要る） |
| `standalone_gate.ps1 [-Goal 1\|2] [-Min N]` | **`arrow.exe` なしで動くか**（full_compile_plan.md の目標の試験・1-1）: `gate/` の正常系のうち外部言語を使わないテスト（import 先を含めて `AR_DIAG_IMPORTS` で分ける）を、一時フォルダでビルドし（`--standalone` / `--standalone-exe`）、ソースを消してから、PATH と環境変数を絞って `<名前>.exe` を走らせ、`arrow <テスト>.ar` と exit・stdout・stderr が同じかを数える。出力のフォルダに `.ar`・`arrow.exe` が無いことと、PE の import（埋め込みの DLL を含む）が Python・VC++ 再頒布可能パッケージに頼らないことも見る。始める前に、写される付属 DLL・静的ライブラリ・出来合いの exe に VM のコードが入っていないことを見る（入っていれば exit 2・6-5）。外部言語が Python だけのテスト（D-5）は別に数え、登録された Python（PATH には無い）で同じか・登録も見ない（`AR_PY_NO_REGISTRY=1`）と足りない Python を出して止まるかを見る（`-MinPython`）。配るファイルに元のソースの行が残っていないことも見て（`SOURCE:`・6-6）、エラー表示はソースの行を除いて比べる（D-22）。VM が動いたプログラムも数え（`AR_VM_RUNS=1`・6-1）、`-MaxVm`（既定 0）を超えたら exit 1。起動時にソースを構文解析・展開・型検査し直したプログラムも数え、`-MaxFront`（既定 0・6-2）を超えたら exit 1。`-MockBuild` は試験そのものの確かめ。⚠ 目標 2 は一時フォルダに約 10 GB 書く: ドライブの空きが 20 GB より少なければ `-Only '^ffi\\'` と `-Only '^(?!ffi\\)'` に分ける。目標 1 と 2 を同時に走らせない（空きが減ると Windows のストレージ センサーが一時フォルダを掃除する・6-7）。`compare_native_ir` と同時に走らせない | **フル コンパイルの各タスクで**（件数を計画書に書く）。**`src/` の `#[cfg(feature = "vm")]` を触ったとき** |
| `platforms/platform_gate.py --bin <dir> [--parts arcs,gate,cli,goal1,goal2] [--only <正規表現>]` | **Windows 以外の OS・CPU で動くか**（full_compile_plan.md の目標 4・7-1）: Python 3 だけで動き、`gate/` の期待（`gate_expect` と同じ規則）と、目標 1・2（`standalone_gate` と同じ規則）を数える。別の機械向けに作ったプログラムの試験（目標 5・8-1）は、作る側で `--make <dir> --target <相手>`、相手の機械で `--made <dir> --parts goal1,goal2`（仮想マシンへは `platforms/vm.py put`）。Linux・Windows AArch64・macOS 向けのビルドは `platforms/cross_build.py linux-x86_64\|linux-aarch64\|linux-riscv64\|windows-aarch64\|macos-aarch64\|macos-x86_64 [--package <dir>] [--parts <arrow のフォルダ>]`（Windows の上で clang + lld と Ubuntu のパッケージを使う）、Linux を走らせる仮想マシンは `platforms/vm.py up\|setup\|push\|run\|down x86_64\|aarch64\|riscv64`（QEMU・置き場は `target/platforms/`。x86-64 のほかは命令の翻訳で遅いので `--timeout` を延ばし、目標 1・2 の clang は `platforms/host_clang.py <CPU>` でこの PC に代わらせる）。macOS と Windows AArch64 の実行は CI（`.github/workflows/platforms.yml`・`platforms-*` のタグを push したときだけ走る）。Windows x86-64 で作った Windows AArch64・macOS 向けのプログラムの実行は `made_programs.yml`（`made-*` のタグ・8-6・8-7） | **OS・CPU に頼る所**（`#[cfg(windows)]`・`build.rs`・リンク・ファイルの読み込み）を触ったとき |
| `platforms/check_package.py <圧縮ファイル>` | **配る圧縮ファイルが、展開して PATH に足すだけで使えるか**: 空白と日本語を含む一時フォルダに展開し、実行・対話・`import[py]`・`import[js-proc]`（npm を含む）・`--standalone`・`--standalone-exe`・`--bundle`・`--target`・VSIX の解析器を見る（約 20 秒）。GitHub Releases に置く前に、`.github/workflows/release.yml` が 7 つの OS・CPU で走らせる（`package-*` のタグは確かめるだけ、`v*` のタグは公開まで） | **`cross_build.py` の `package`・`packaging/`・`ar_config.json` の読み方・拡張の REPL** を触ったとき、リリースの前 |
| `release_published.py <版>` | GitHub Releases に公開した版を取り、`check_package.py` で確かめてから（7 つの相手への `--target` を含む）、配布先（`../Arrow`）の中身をそれに入れ替える。前のものは `old/` へ移し、途中で失敗したら戻す（`release` スキル） | **リリースの最後**（公開が終わってから）、ほかの PC の配布先を公開版にするとき |
| `platforms/target_ir.py dump\|compare` | **別の OS・CPU 向けの生成 IR が、相手の機械の arrow が作る IR と同じか**（full_compile_plan.md 8-2）: `gate/` の `.ar` の全部で、作る側は `dump --bin <dir> --target <相手> --out <dir>`、相手の機械（`platforms/vm.py`）は `--target` なしで書き、`compare` でバイト単位で比べる。clang は呼ばない | **`src/build_target.rs` と、相手の OS・CPU による分岐**を触ったとき |
| `generate-codebase-map.ps1` | `codebase-map` skill のファイル木を再生成 | **ファイルを作成・移動・削除したら必ず** |

⚠ **ゲートを走らせ終えたら `./scripts/clean_build_artifacts.ps1` で古い生成ファイルを消す**（2026-12-10・利用者の決定）。
ビルドとゲートは `target/` の下に exe のハッシュごとの結果や incremental をため続け、放っておくと数十 GB になる。
7 日以上更新の無いものだけを消し、`target/release` には触れない（下の Maintenance の表）。exit 3（cargo / rustc / arrow が
動いている）のときは何も消していないので、そのまま次へ進んでよい。

⚠⚠ **ゲートが見るのは `gate/`、`examples/` ではない**（2026-11-23・[gate_speed_plan.md](implementation_logs/gate_speed_plan.md) フェーズ 5）。
`examples/` は利用者向けの見本で、`gate/` はゲート専用のテスト（[gate/README.md](gate/README.md)）。
- 正常系は結果を**テストのコードの中で**確かめる（`gate/lib/check.ar` の `check_eq` / `emit` + `check_output`。違えば
  `GateCheckFailed`）。禁止の形（`_error.ar`）は行末の `# expect: <段階> <種類>` で**期待したエラーまで**照らす。
- 新しい文法・新しい禁止を足したら、`examples/` の見本に加えて `gate/` にもテストを書く（`regulations.md`）。
- `examples/` は**リリースのときだけ**確かめる（`check_examples.ps1`・exit の 0 / 非 0 だけ）。⇒ 例題が壊れても「毎回」の
  ゲートは緑のまま。例題を直したら `check_examples.ps1` を走らせる。
- 既定で `examples/` を見るゲートは無い（`-Root examples` で指せるもの: `scan_examples` / `force_gate` / `syntax_cov` /
  `compare_tm_grammar` / `compare_wasm_frontend`）。`examples/archived/` と `examples/practical_examples/` はどのゲートも成功を見ない
  （壊れていてよい・各ディレクトリの `README.md`）。
- ⚠ **新しい検査の影響を `examples/` で測るときは母集団を 9 カテゴリに限ること**（7.5 でここを踏んだ）。

⚠ A/B 系（`-A`）は **「直前のタスクのコミット」からビルドしたバイナリ**を基準にすること。
⚠ 2 つの exe の `.arc` の版（`arc_format::OBJECT_LAYOUT`）が違うと、互いの `.arc` を読めないので `-A` のゲートは使えない
（object_memory_plan.md 4-3）。基準の exe に別の worktree を与え、それぞれが作った `.arc` で `gate/` を走らせて比べる。版を上げる
場合（オブジェクトのバイトの並び・コールバックの表の途中や約束・公開の入口）は `partial-compile` スキルの「When to raise `OBJECT_LAYOUT`」。
⚠ A/B 系は exe ごとに 1 回だけ走らせ（[scripts/gate_ab.ps1](scripts/gate_ab.ps1)・gate_speed_plan.md フェーズ 6）、結果を exe のハッシュで
保存する。`compare_outputs` と `compare_bytecode` は同じ実行（`AR_VM_DUMP=1`）を読み、新しい側（`target/release`）は
`gates_every_time` が残した結果を読む。⇒ 基準の exe を 1 回走らせれば、あとは数秒。⚠ release の exe は同じソースから
作り直してもハッシュが変わる（保存が使われないだけで、取り違えはしない）。
⚠ cpp-lib の中継 DLL のキャッシュ（`gate/**/ar_*`）は**走らせる exe ごとに温めて**から走らせ、終わったら始める前に戻す
（[scripts/cpp_cache_isolation.ps1](scripts/cpp_cache_isolation.ps1)・7-34）。以前は 2 つの exe が交互に作り直し、その表示が偽の差分に
なり、最後に走った exe のフラグでコミット済みのキャッシュが残っていた。
⚠ **使う前に同一 exe 同士で負の対照**（差分 0 になること）を取る。`-A` と `-B` に同じ exe を渡すと、B を別の保存先に走らせ直して
独立した 2 回を比べる（同じ保存を 2 回読んで「一致」とは言わない）。
⚠ ゲートは `target/release` を見る。**自分で走らせて緑**を確かめる（報告を信じない）。
⚠⚠ **上のゲートは全部 `target/release` を見る。** `cfg(debug_assertions)` / `cfg(test)` のコードが壊れても
**全ゲートが緑のまま `cargo test` だけがビルド不能**になる（以前は命令の索引の表が debug 限定で、`15aa677` で 73 コミット・
`c06254f`/`8c61d07` で 8 コミット見逃した。表は `src/vm/operands.rs` の 1 つになり、登録を忘れると release のビルドも止まる）。
⇒ **`test_build_gate.ps1` が前段でこれを止める**（`gates_every_time` / `scan_examples` / `force_gate` が自動で呼ぶ）。
⚠ **`cargo test --release` は網にならない**（debug 限定の検査がコンパイルされない）。
テストの**合否**まで見たいときは `--release` を付けずに `cargo test` を走らせること。

**Measurement — before filing a speed task**

| Script | What it measures |
|---|---|
| `prof_dist.ps1` | 段別（parse/type_check/resolve/exec…）・op 別の実行時間分布（要 `--features prof`） |
| `prof_stacks.ps1 [-Modes ..] [-Kernels ..] [-Ops <名前,..>] [-Script <f.ar>]` | **関数ごとの時間の内訳**（スタックのサンプリング・管理者権限なし）: 速度の調査のベンチの 6 区間（か任意の `.ar`）を、コンパイル済みと VM で。`-Ops` は `ops.ar` / `micro.ar` の 1 操作ずつ。生成コードが呼んだコールバックごとの包括時間・自己時間・指定した関数の包括時間・ヒープの割合を出す。行の表だけのデバッグ情報つきの exe を `target\profdbg` に作って測る（`scripts/stack_prof/`・`copy_alloc_speed_plan.md` 1-1）。⚠ 見るのは割合（経過時間は `speed_modes.ps1`） |
| `copy_stats.ps1 [-Scripts ..] [-Csv <f>]` | **値の複製の入口ごとの回数と大きさ**（`let self`・`let` 仮引数・格納・合成した `__init__` の格納・束縛・`x.copy()`）: 9 カテゴリの例題と速度の調査のベンチで、入口に来た回数・作り直した値の数・誰とも共有していなかった回数・写さずに済ませた回数を出す。feature `copy_stats` つきの exe を `target/copystats` に作って `AR_COPY_STATS=1` で走らせる（`src/interpreter/copy_stats.rs`・`copy_alloc_speed_plan.md` 1-2）。複製を省くタスクの前後で取る |
| `ab_bench.ps1 -A <a.exe> -B <b.exe>` | 2 バイナリを**交互実行**して経過時間を比較 |
| `ab_bench_modes.ps1 -A <a> -B <b>` | 実行モード別（非コンパイル / native / C DLL）の A/B |
| `speed_modes.ps1 [-B <b>] [-Micro] [-Modes ..]` | 速度の調査のベンチ（`examples/bench/speed_modes/`）を 3 モードで: 区間ごとの時間・1 操作の単価（ns）・`-B` で A/B（各 exe が自分で `.arc` を作る）。モード間の `CHECK` の一致も見る。`-Modes interp,native,python,cxx_val,cxx_heap` で CPython・C++ の移しと並べ、Python との比を出す。コンパイルの対象外の関数（丸ごと VM で動く）は `NOT COMPILED` に出る。`-Ops` は `micro` に無い操作 60 個 |
| `speed_vs_python.ps1 [-Only ..] [-TableOnly]` | 区間・単価・操作・起動を VM / コンパイル済み / CPython で測り、**Python より遅い過程・コンパイルすると VM より遅い過程**を分類した表を作る（`speed_plan.md` の優先順位・約 6 分） |
| `check_time.ps1 -A <base.exe> [-B <exe>]` | **型検査（構文解析・展開を含む）の時間**を 2 つの exe で比べる: `scripts/check_time/block.ar` を 150 個並べた約 1 万行を `AR_CHECK_ONLY=1` で交互に走らせ、起動の時間を引く。A どうしの対照つき・約 10 秒（`dependent_types_plan.md` 1-4） |
| `speed_milestones.ps1` | 計画書のマイルストーン（初期・途中経過・現在）の commit を worktree で作り、`speed_modes.ps1 -Exes` で**同じセッションで並べて**測る（区間・1 操作の単価・CSV） |
| `native_slowdown.ps1 [-B <b>]` | コンパイルすると VM より遅くなる操作を分解して測る（`examples/bench/speed_modes/slowdown*.ar`・VM / コンパイル済み / 差）。`-B` で実験用の exe の列を足す（`implementation_logs/native_slowdown_analysis.md`） |
| `py_boundary_bench.ps1 [-A <a>] [-B <b>]` | Python（`import[py]`）との境界の単価（ns/要素・ns/呼び出し）: `=> list[T]` / `=> py_list[T]` のコピー・`py_list` の読み出し・関数の呼び出し・numpy の配列の `=> list[float]`（`scripts/py_boundary/bench.ar`）。`-B` で 2 つの exe を交互に走らせ差を出す（`pandas_import_plan.md` の 6.9） |
| `str_append_bench.ps1 [-Exes <n=exe>,..] [-Memory]` | **文字列への書き足しを最終的な長さごとに**（10〜10 万文字・`s += "x"` / `s += str(i)` / `s = s + "x"`・途中の値を持つ形・1 回だけ足す形）、コンパイル済み・VM・CPython で測る。`-Memory` はつないだ文字列を持つときの最大のメモリ（`scripts/str_append/`・`speed_plan.md` 2-32。`ops.ar` は 100 文字までなので、長さに比例する費用が見えない） |
| `op_slope.ps1 [-Exes <n=exe>,..] [-Python]` | **軽い VM 命令 1 つの単価**（ns とサイクル）: 軽い文を k 個並べたループの時間の傾き（`x` / `y = x` / `acc += 1.0` / `y = i + 1`・混ぜた順序）。周波数は `scripts/op_slope/ghz.rs`（依存の連鎖）で測って換算する（CPU の性能カウンタは使えない）。`-Exes` で交互に A/B、`-Python` で CPython と並べる（`call_speed_plan.md` 4-1・§3.7） |
| `native_coverage.ps1 [-Root examples] [-Top N]` | **関数のうち機械語になったものの数と、ならなかった理由の内訳**: `gate/` の全部の `.ar`（`_error` を除く）を一時フォルダに写して `--compile` し（`AR_NATIVE_REPORT`）、最上位の `fn` / `gen` とクラス・trait の本体を持つメソッドを数える（テンプレートの定義は数えない）。定義の中の式・最上位の文（5-4）・機械語の関数の中で定義した関数（5-5）は別の行に数える。理由は `'..'` の中を伏せて種類にまとめる（full_compile_plan.md 5-1）。全部の行は `target/native_coverage/<exe のハッシュ>/` |
| `annot_unresolved.ps1` | 型注釈が `Unresolved` になる**発生源の内訳**（#19 の着手前に取る） |
| `annot_diff.ps1` | ネイティブ codegen の自前型導出と AST 注釈の一致状況 |

⚠ **推測せず先に計測する。** 命令数は当たりを付ける用で、速度の予測には使えない。
⚠ ノイズ帯は測るたび違う。**負の対照は A/B と同じセッションで取る**（詳細は `vm-pitfalls` §1）。

**Maintenance**

| Script | What it does |
|---|---|
| `clean_build_artifacts.ps1 [-DryRun] [-Days 7]` | `target/` と `crates/arrow-frontend/target/` の下の古い一時ファイル（debug の incremental・deps、`gate_results*`・`ir_dump` のハッシュごと、`CACHEDIR.TAG` を持つ実験用・スクリプト専用のビルド）のうち、`-Days` 日以上更新の無いものを消す。`target/release` には触れない。deps は同じクレートの組でいちばん新しいものを残す。cargo / rustc / arrow が動いていると何もしない（exit 3）。テストは `scripts/clean_build_artifacts/test.ps1` |

## 計画書と記録の場所（`implementation_plans/` と `implementation_logs/`）

- **[implementation_plans/](implementation_plans/) は、これから実装する内容**: 進めている・中断している計画書（`speed_plan.md` など）と、
  未対応の不具合の一覧 [open_bugs.md](implementation_plans/open_bugs.md)。
- **[implementation_logs/](implementation_logs/) は、対応済みのアーカイブ**: 済んだ計画書・実装の記録・測定の記録。新しいタスクや
  不具合はここに書き足さない。計画書のタスクが全部済んだら、計画書ごと implementation_logs/ へ移す。
  - ⚠ ソース・スキル・この文書の「object_memory_plan.md X-Y」「D-N」は、[object_memory_log.md](implementation_logs/object_memory_log.md)
    の番号（2026-12-21 に区切って移した）。残っているコールバックと未着手のタスクは
    [remaining_callbacks_plan.md](implementation_plans/remaining_callbacks_plan.md)。
- **不具合を見つけたら open_bugs.md に起票する**（表の末尾に次の番号・番号は使い回さない）。直したら、行を
  [implementation_logs/known_bugs.md](implementation_logs/known_bugs.md) の「open_bugs.md（2026-12-28 からの番号）から移したもの」へ移す。
  - ⚠ known_bugs.md の最初の表は 2026-12-01 までの記録（アーカイブ）。ソースのコメントの「known_bugs.md の #N」はその表の番号で、
    open_bugs.md の番号とは別（2026-12-01 に未対応の 16 件を open_bugs.md の #1〜#16 に振り直した）。
  - ⚠ open_bugs.md の番号は 2026-12-18 と 2026-12-28 に #1 から振り直した（利用者の指示）。**2026-12-28 より前に書いた
    「open_bugs.md #N」（この文書・ルール・ソース）は振り直す前の番号**で、known_bugs.md の「open_bugs.md（2026-12-18〜12-28 の番号）から
    移したもの」（2026-12-18 より前に書いたものは「2026-12-01〜12-18 の番号」）の表にある。2026-12-28 からの番号を書くときは日付も添える。

## 計画書の目標の決め方（起票の前に必ず行う）

- **新しい計画書（タスクファイル）を起票する前に、目標を利用者に尋ねる。** 答えをもらうまで起票しない。目標は利用者の答えのとおりに書き、
  推測した目標を足さない。会話に出た見込み（「速くなるはず」など）も、目標かどうかを尋ねる。目標でない効果は「見込み」と書いて分ける。
  （open_bugs.md への不具合の起票は対象外。）
- **目標を決めたとき・足したとき・変えたときは、完了条件を書き、そこから逆算して必要な作業を全部洗い出す。** まだタスクにしていない
  作業も「未起票」として計画書に載せる。会話で答えただけで済ませない。
- **目標に届いたかを直接確かめる試験を、最初のタスクにする。** 進み具合はその試験で測る（例: 「`.arc` を単独で動かす」なら、
  `arrow.exe` の無いフォルダで最小の `.arc` を動かす試験と、動いたモジュールの数）。コールバックの回数のような間接の数で代えない。
- **利用者の返事をもらっていない提案・問いは、計画書の「未決事項」に残す。** 話題が移っても消さず、「なし」と書く前に残りが無いか確かめる。
- 背景: object_memory_plan.md（2026-12-03 起票）は、利用者に尋ねずに速度を目標にした。2026-12-07 に「インタープリターなしで動く形にする」を
  足したときも作業を洗い出し直さず、2026-12-12 に分かった未起票の作業も計画書に載せなかったため、区切ったときに目標へ届いていなかった。

## Rules

@.claude/rules/regulations.md

@.claude/rules/language-differences.md

## Related Skills

Detailed, situational reference material lives in `.claude/skills/` and is loaded on demand — invoke by name or let it trigger automatically when relevant:

- `codebase-map` — directory-level module roles + auto-generated file tree with line counts (regenerate with `./scripts/generate-codebase-map.ps1` after file create/move/delete)
- `architecture-overview` — what the lexer/parser/type-checker/interpreter/VS Code extension currently support, with pointers into the deep-dive skills below
- `add-syntax` — layer-by-layer touchpoint checklist for adding a new keyword/statement/expression (read this FIRST for new language features, instead of the subsystem references below)
- `parser-internals` — full `src/parser/` implementation reference (module map, precedence chain, parse-time validations)
- `interpreter-internals` — full `src/interpreter/` implementation reference (exec/eval dispatch, closures, classes, native ABI handle table)
- `type-checking` — full `src/type_check/` implementation reference (`InferredType`, inference/compatibility rules, every `TypeErrorKind`)
- `partial-compile` — `--compile` workflow, `.arc`/`.ars` output, canonical `physics.ar` demo, and the full `src/partial_compiler/` codegen reference
- `importation` — `import[lang]` tag reference (`.ar`, `.py`, `.dll`/`.lib`, `.rs`, C#, Node.js) and the full `src/parser/imports.rs` / `exec_module` implementation reference
- `c-abi-interop` — C/C++ struct-passing design spec (raw layout, zero-copy vs. shadow conversion, write-back) for `import[cpp-dll]`/`import[cpp-lib]`
- `vscode-extension-dev` — adding/modifying VS Code extension features (highlighting, hover, inlay hints, completions, commands, settings) and packaging the VSIX
- `language-dev-principles` — durable design principles + working method for evolving the language (types are static — annotations may be omitted only because inference decides the type, and static types may decide the runtime representation; the 4 storage kinds, stopping walker drift with exhaustive 2-stage forcing, which gate to run for which change, how to decide a task is worth doing); read when **designing or reviewing** a language change, before claiming "behaviour-preserving", and when filing tasks in a plan document
- `vm-pitfalls` — pitfalls hit while building the resolver + bytecode VM (benchmarking/A-B, opcode + peephole changes, why a green gate may be lying, PowerShell child-process and encoding traps); read before measuring or trusting a gate
- `vscode-debug-runner` — standalone CLI for exercising the VS Code extension's analysis code without launching VS Code
- `release` — raise the version, rebuild the release exe/VSIX, tag, and deploy to `../Arrow` (old files to `../Arrow/old/v<version>/`) with `./scripts/release.ps1`

## Next Features to Implement (Priority Order)

⚠ The full backlog — every remaining task with its rationale, prerequisites and implementation
caveats — lives in [FUTURE_FEATURE.md](implementation_logs/FUTURE_FEATURE.md). Read it before picking up work.

1. **Async enhancements** — shared mutable state via explicit `Mutex`-style primitives
