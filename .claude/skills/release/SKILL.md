---
name: release
description: Use when the user asks to raise Arrow's version (e.g. "v0.4.1 にあげて"), tag a release, rebuild the release arrow.exe / VSIX and copy them (with ar_config.json) to the deploy folder (../Arrow), or move the previous version's files to ../Arrow/old/v<version>/. Gives the one-command procedure (scripts/release.ps1), what each step touches, the naming rules, and the traps (deploy-specific ar_config.json values, the VSIX that never builds byte-identically, re-running after a failure).
---

# Release — 版を上げ、タグを付け、配布先へ置く

`./scripts/release.ps1` が 1 回で全部やる。**PowerShell ツールから**リポジトリのルートで走らせる。

```powershell
./scripts/release.ps1 -Version 0.4.1 -CommitTrailer 'Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>'
# -Tag v0_4_1（既定は v<x>_<y>_<z>）  -DeployDir ..\Arrow（既定）  -PrevVersion 0.4.0（既定は配布先の arrow-*.vsix から）
# -Remote origin（既定・タグの push 先）  -NoPushTag（タグを push しない）
# -AllowExampleFailures event_external_handler（この環境でだけ落ちると分かっている例題を 0' の確かめで許す）
```

⚠ **タグは push する**（2026-11-11 にユーザーの指定）。push するのは**タグだけ**で、ブランチは push しない。

⚠ `-CommitTrailer` には、その会話で指示された署名行（system-reminder の attribution）を渡す。

## 手順（スクリプトがこの順にやる）

| # | 段階 | 内容 |
|---|---|---|
| 0 | 前提の確認 | 作業ツリーがきれい（未コミットの変更があれば止まる）・配布先に `arrow.exe` / `arrow-<前の版>.vsix` / `ar_config.json` がある・`old/v<前の版>/` が空・タグが無いか HEAD にある |
| 0' | 例題の確かめ | `cargo build --release` してから `scripts/check_examples.ps1`: 利用者向けの例題（`examples/` の 9 カテゴリ）のうち正常のものは exit 0、名前の末尾が `_error` / `_errors` のものは exit が 0 でないこと（どのエラーで止まるかは照らさない）。1 件でも合わなければ**版を上げる前に**止まる（元に戻すものが無い）。`examples/` は「毎回」のゲート（`gates_every_time.ps1`）の対象ではないので、ここが唯一の確かめ（gate_speed_plan.md D-16 / 5-4）。この環境でだけ落ちる例題は `-AllowExampleFailures <名前>` で許す（許したものは `ALLOWED` と出る。理由をリリースの報告に書く） |
| 1 | 版を上げる | `scripts/release_files.py bump`: `Cargo.toml`・`crates/arrow-frontend/Cargo.toml`・`vscode-extension/package.json`・`package-lock.json`・`make-vsix.ps1`（VSIX のファイル名と manifest の `Version`）。**どこか 1 か所でも一致の数が違えば、何も書かずに止まる** |
| 2 | リリースビルド | `cargo build --release -p arrow -p arrow-runtime -p arrow-launcher -p arrow-standalone`（`arrow.exe` と、`--standalone` が写す付属 DLL `arrow_runtime.dll`・起動用 exe `arrow_launcher.exe`（full_compile_plan.md 3-6）と、`--standalone-exe` がリンクする静的ライブラリ `arrow_standalone_rt.lib`（6-7・約 53 MB）、`--bundle` が元にする `arrow_standalone.exe`（4-1））と `make-vsix.ps1`（tsc・wasm の再ビルド込み・`arrow-<版>.vsix`）。C のコンパイルの指定（環境変数 `CFLAGS_x86_64_pc_windows_msvc`・`CXXFLAGS_..`）を足して走らせる: 配る静的ライブラリが、下の `lib/` に無い VC++ の関数を呼ばないようにするため（full_compile_plan.md D-30）。どちらも時間制限つき（`-TimeoutSec`・既定 1 時間・超えたらプロセスの木ごと kill） |
| 3 | コミット | 版上げ・新しい VSIX・`out/` の追跡済み JS を今のブランチにコミット（古い VSIX は `git rm`）。**push しない** |
| 4 | タグ | そのコミットに注釈つきタグ（`git tag -a <Tag> -m "Arrow <版>"`） |
| 5 | 退避と配置 | 配布先の `arrow.exe`・`arrow-<前の版>.vsix`・`ar_config.json`（と、あれば `arrow_runtime.dll`・`arrow_launcher.exe`・`arrow_standalone_rt.lib`・`arrow_standalone.exe`・`targets/`・`INSTALL.md`・標準ライブラリのフォルダ `std_lib/`）を `old/v<前の版>/` へ**移動**し、新しい exe・付属 DLL・起動用 exe・`arrow_standalone_rt.lib`・`arrow_standalone.exe`・VSIX・配布用の `ar_config.json` を置く。付属 DLL と起動用 exe は `arrow.exe` と同じビルドのものでないと `--standalone` が断る（版を照らす。静的ライブラリは違うビルドのものならリンクできない）ので、必ず一緒に置く。`bridge/js_bridge.cjs` が変わっていればそれも差し替える（古いものは `old/v<前の版>/bridge/`）。`lib/`（`start.o`・`windows.lib`）を `scripts/platforms/windows_parts.py` で作る: これがあると、利用者は Visual Studio と Windows SDK を入れずに、clang と lld だけでプログラムを作れる（D-30。古いものは `old/v<前の版>/lib/`）。`std_lib/` は git で追跡しているファイルだけを写す（`release_files.py std_lib`・`arrow.exe` は隣の `std_lib/` を読む・metafn_env_plan.md D-10）。`third_party/` に、exe に入っている Rust のクレート・Rust の標準ライブラリ・typeshed のライセンスを書く（`scripts/platforms/target_parts.py`・full_compile_plan.md 8-3。`--standalone` などで作ったプログラムを配る人も添える） |
| 6 | 動作確認 | `scripts/release_smoke.ps1 -ArrowDir <DeployDir>`: 配布先の exe で 1 行のスクリプトを実行し（`3` が出るか）、同じスクリプトを `--standalone` で一時フォルダにビルドして、PATH を System32 だけにして出来た `<名前>.exe` を走らせる（`3` が出るか）。付属 DLL・起動用 exe が無い・別のビルドのものなら落ちる。`--standalone-exe` で 1 つの exe にもし、そのフォルダに exe だけがあり `3` が出るかを見る（`arrow_standalone_rt.lib` が無い・別のビルドなら落ちる・full_compile_plan.md 6-7）。フォルダを `--bundle` で 1 つの exe にもして、`3` が出るかを見る（`arrow_standalone.exe`・4-1）。別のフォルダのスクリプトから `std_lib` を import できるかも見る。単独でも走らせられる（既定は `target/release`） |
| 7 | タグの push | `git push <Remote> refs/tags/<Tag>:refs/tags/<Tag>`。**タグだけで、ブランチは push しない**。リモートに同じコミットのタグがもうあれば飛ばす。違うコミットのタグがあれば上書きせずに止まる。最後の段なので、ビルドや配置が失敗したときはタグが公開されない。`-NoPushTag` で飛ばせる |

## GitHub Releases に置く（全部の OS・CPU）

版のタグ（`v1_0_1`）を push すると、[.github/workflows/release.yml](../../../.github/workflows/release.yml) が 7 つの向け先の圧縮ファイルを GitHub の機械で作り、
それぞれの機械で「展開して PATH に足すだけで使えるか」を確かめ（`scripts/platforms/check_package.py`）、7 つの向け先がどれも通ったときだけ Releases に公開する
（約 40 分・手で置くファイルは無い）。説明の文は `packaging/INSTALL.md`（圧縮ファイルの中にも入る）、設定のひな形は `packaging/ar_config.json`。

- **版のタグを push する前に、同じコミットを `package-<番号>` のタグで push して試す**（公開せずに、作って確かめるだけ）。公開した版のファイルは差し替えない。
- macOS の機械は混んでいると割り当てられず、その `try` は 15 分で取り消される。2 つの版（macOS 15・26）で走らせ、1 台で通ればよい。どちらも取り消されたら、GitHub の
  Actions の頁で「Re-run failed jobs」を押すか、同じコミットを次の番号のタグで push し直す（作ったファイルは 1 日で消える）。
- 1 つの圧縮ファイルに入るもの: `arrow` と作るための部品・`lib/`・`bridge/js_bridge.cjs`・`ar_config.json`・`arrow-<版>.vsix`・`INSTALL.md`・`third_party/`。
  別の OS・CPU 向けの部品（`arrow-<版>-target-*.tar.gz`）は別のファイル。
- ⚠ **この PC で作った圧縮ファイルは公開しない**: 実行ファイルの中に、作った人のフォルダの名前（利用者の名前）が残る。VSIX もワークフローがタグのソースから
  作る（`make-vsix.ps1`）。⚠ 以前はリポジトリの VSIX（前に版を上げたときのもの）をそのまま入れていて、そのあとの拡張の修正が入っていなかった。リポジトリの VSIX も
  公開されるので、`make-vsix.ps1` はフォルダの名前を消して作る（`--remap-path-prefix`）。

## 公開した版を配布先に置く（リリースの最後）

`release.ps1` が配布先に置くのは、この PC で作った Windows x86-64 のものだけで、`--target` の部品（`targets/`）は入らない。Releases への公開が終わったら、
配布先を公開した版に入れ替える（2026-12-29・利用者の決定）:

```powershell
python -X utf8 scripts/release_published.py 1.0.2 --deploy ..\Arrow   # --downloads <フォルダ>: もう取ってある圧縮ファイルを使う
```

- Windows x86-64 の圧縮ファイルと、7 つの相手の部品を取り、`SHA256SUMS.txt` と照らし、配布先に触る前に `check_package.py` で確かめる（7 つの相手への `--target` を含む）。
- `release.ps1` が置いた同じ版は `old/v<版>-local/` へ移す（違う版なら `old/v<版>/`）。途中で失敗したら元に戻す。`ar_config.json` は今のものを残し、ひな形にだけある節を足す。
- 最後に `release_smoke.ps1` で、置いた場所で動くかを見る。最後の行は `RELEASE-PUBLISHED: ok`。
- ⚠ 置けるのは 1.0.2 以降の版: 確かめが `arrow --version` を見る（1.0.1 までの `arrow` には無いので、確かめで止まり、配布先は変わらない）。
- `release.ps1` を走らせていない PC でも、配布先に前の版があれば使える。

## Linux・Windows AArch64・macOS 向け（この PC で作るとき）

`release.ps1` が作って置くのは Windows x86-64 のものだけ。ほかの OS・CPU のものと、相手向けの部品（`--target` が使う）は、版を上げた後に手で作る（1 つの向け先で約 8 分）:

```powershell
python scripts/platforms/cross_build.py linux-x86_64 linux-aarch64 linux-riscv64 windows-aarch64 macos-aarch64 macos-x86_64 windows-x86_64 --package <DeployDir>\platforms --parts <DeployDir>
```

`arrow-<版>-<OS>-<CPU>.tar.gz`（Windows は `.zip`）が 1 つずつできる。`--parts` は、その OS・CPU 向けのプログラムを作るための部品を `<DeployDir>\targets\<OS>-<CPU>\` に置き、
`arrow-<版>-target-<OS>-<CPU>.tar.gz` にも入れる（full_compile_plan.md 8-3。使う人は arrow のフォルダで展開する）。`windows-x86_64` の部品は、ほかの機械から Windows x86-64 向けに作る人が使う。
⚠ 配るときは、7 つの `arrow-<版>-target-*.tar.gz` を全部置く: 部品が無いときのエラーが、このファイルの名前を示す（8-9）。⚠ 部品は、使う `arrow` と
**同じソース・同じ版**から作ること（違えば `arrow` が断る）。改行の違い（`core.autocrlf`）は影響しない。Linux の試験は `scripts/platforms/vm.py` と `platform_gate.py`、macOS と Windows AArch64 の試験は CI
（`.github/workflows/platforms.yml`・full_compile_plan.md 7-8。Windows x86-64 で `--target` を使って作ったプログラムを走らせるのは `made_programs.yml`・8-6・8-7）。

## 名前の決まり

- **タグ**: `v<x>_<y>_<z>`（例 `v0_5_0`。2026-11-01 にユーザーの指定。`v0_1_0` と同じ形）。
  ⚠ 2026-10-31〜11-01 の間は `v_<x>_<y>_<z>` だったが、0.5.0 のタグはこの決まりに合わせて付け直した。
  違う名前を指示されたら `-Tag` で渡す。
- **退避先**: `<DeployDir>/old/v<x>.<y>.<z>/`（例 `old/v0.4.1`。2026-11-01 にユーザーの指定。`old/v0.2.0`・
  `old/v0.3.0` と同じ形）。⚠ 一時期 `v` の無い `old/0.4.0`・`old/0.4.1` を作っていたが、付け直した。
- **VSIX**: `arrow-<x>.<y>.<z>.vsix`（`make-vsix.ps1` が作る。リポジトリには最新の 1 つだけを追跡する）。

## 落とし穴

- ⚠ **配布先の `lib/` を、`cargo build` しただけの `arrow` の隣に写さない**: その静的ライブラリは VC++ の関数を呼ぶので、`--standalone-exe` のリンクが落ちる。
  `lib/` を作る処理には Windows SDK が要る（名前を読むだけで、SDK のファイルは配らない）。
- ⚠ リリースの後の初めの `cargo build --release` は、C の指定が変わるので約 7 分かかる（`arrow` まで作り直す）。
- ⚠ **配布先の `ar_config.json` は、どこに置いたスクリプトからも最後に読まれる**（`docs/grammar/10_imports.md`）。リポジトリの設定（開発機のパス）は写さない。
  `release_files.py config` は、配布先に今ある設定をそのまま残し、ひな形（`packaging/ar_config.json`）にあって配布先に無い節だけを足す。何を足したかは実行時に表示される。
- ⚠ **VSIX は作るたびにバイト列が変わる**（zip の時刻）。版を上げずに `make-vsix.ps1` を走らせると、
  追跡中の VSIX に差分が出る。スクリプトが VSIX を作るのは版を上げたときだけ。
- ⚠ **失敗した後の再実行**: 版がもう上がっていて、その VSIX がコミット済みなら、1・3 段を飛ばす。
  タグがもう HEAD にあれば、4 段を飛ばす。どちらでもない中途半端な状態（版は上がったが未コミットなど）なら、
  作業ツリーがきれいでないので 0 段で止まる。直してからコミットし、再実行する。
- ⚠ **退避先は上書きしない**。`old/v<前の版>/` にファイルがあれば止まる（以前の退避を消さないため）。
  配置の途中（移動の後）で失敗したら、`old/v<前の版>/` から手で戻すか、足りないものを手で写す。
- ⚠ PowerShell 5.1 で日本語のファイルを読み書きすると壊れる。版の書き換え・設定・コミットメッセージは、
  すべて `release_files.py`（UTF-8・BOM と改行を保つ）でやる。`release.ps1` は ASCII だけで書く。
- ⚠ 配布先の exe が実行中だと、移動に失敗して止まる（VS Code の REPL 端末などを閉じる）。
- ⚠ **例題の確かめ（0' 段）が落ちたら、例題を直してから再実行する**。環境のせいで落ちるもの（2026-11-23 の時点でこの
  リポジトリの環境では `interop/event_external_handler`。`import[rs] libm` のクレートが `rust.crates_path` に無い）だけを
  `-AllowExampleFailures` で許す。名前を書き間違えると止まる。確かめだけを先に走らせるには
  `./scripts/check_examples.ps1`（同じ判定。走らせない例題の一覧は `scripts/gate_judge.ps1` の `$GateExampleSkip`）。
- ⚠ **7 段（タグの push）だけが失敗したとき**（ネットワークなど）は再実行しない。退避先にもうファイルがあるので 0 段で止まる。
  `git push origin <Tag>` を手で打つ。
- ⚠ タグを push すると、そのコミットまでのオブジェクトもリモートに送られる（ブランチの参照は動かない）。
  ブランチを push するかどうかはユーザーに任せる。

## 終わったら報告すること

- 例題の確かめの結果（`CHECK-EXAMPLES: …` の行）と、許した例題があればその名前と理由。
- 新しいコミットとタグ（`git log --oneline -1`・`git tag --points-at HEAD`）。
- 配布先と退避先の中身（`Get-ChildItem <DeployDir>, <DeployDir>\old\<前の版>`）。付属 DLL・起動用 exe を初めて置いた版では、退避先に無いのが正しい。
- 動作確認の結果（`RELEASE-SMOKE: ok`）。
- `ar_config.json` に足した節（スクリプトの表示）。
- タグを push したこと（`git ls-remote --tags origin <Tag>`）と、ブランチは push していないこと。
- GitHub Releases に 14 個の圧縮ファイルが公開されたことと、配布先を公開した版に入れ替えたこと（`RELEASE-PUBLISHED: ok`）。
