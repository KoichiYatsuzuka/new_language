# full_compile_plan.md の記録

[full_compile_plan.md](../implementation_plans/full_compile_plan.md) のタスクの記録（調べた結果・測った数）。番号は計画書のもの。

## 1-1 目標の試験（2026-12-21）

- `scripts/standalone_gate.ps1`。対象は `gate/` の正常系の入口 803 件のうち、import 先を含めて外部言語を使わない 623 件
  （外部言語 180 件のうち 139 件は Python だけ）。判定は `AR_DIAG_IMPORTS=1` が書く import の言語のタグ（`diag_out::import_lang`）。
- 結果: 目標 1 / 2 とも 0 / 623（ビルドのコマンドが無い）。
- 試験そのものの確かめ（`-MockBuild`・`arrow.exe` を `<名前>.exe` として置く）: 環境を絞ると DEPS（python312.dll・
  VCRUNTIME140.dll）と RUN（0xC0000135）が落ち、`-LooseEnv` では 623 件全部の exit・stdout・stderr が基準と一致した。

## 1-2 動かすのに要るもの（2026-12-21）

調べ方: ソース（`std::env`・`temp_dir`・`include_str!`・`Command::new`・`current_exe`）と、`standalone_gate.ps1 -MockBuild
-ExtraPath <Python のフォルダ>`（環境変数を SystemRoot / windir / SystemDrive / TEMP / TMP / PATH だけにし、PATH は System32・
Windows・Python のフォルダ。`ar_config.json` を置かない）で 623 件を走らせた結果。**623 件全部が基準と一致した。**

| 種類 | 要るもの | 根拠 |
|---|---|---|
| DLL（exe） | `python312.dll`・`VCRUNTIME140.dll`・`VCRUNTIME140_1.dll`。ほかは OS の DLL（kernel32・ntdll・advapi32・bcryptprimitives・`api-ms-win-core-synch`）と UCRT（`api-ms-win-crt-*`・Windows 10 から OS に含まれる） | exe の PE の import |
| DLL（`.arc`） | `kernel32.dll` だけ。生成コードは C ランタイムを使わない | 実行中に取り出した 202 個の DLL の import |
| 設定ファイル | 要らない。`ar_config.json` は Python・C#・JS の探索の場所を足すためだけに読み、無くてよい | 置かずに 623 件が一致 |
| 埋め込みのファイル | 組み込みのスタブ（`builtins.ars`・Python の `.pyi`）は `include_str!` で exe の中。exe の隣のファイルは読まない（`current_exe` を使っていない） | ソース |
| 一時フォルダ | `%TEMP%` に `.arc` の DLL を `<モジュール>_tl_<中身のハッシュ>.dll` で取り出し、プロセスをまたいで使い回す。7 日使われないと消す（623 件で 202 個・25 MB）。作業ディレクトリ（`private_temp_dir`）はコンパイルと外部言語だけ | `module_compiler::materialize_native_lib` |
| 環境変数 | PATH は `python312.dll` を見つけるためだけ（無いと起動しない・0xC0000135）。USERPROFILE・APPDATA などは要らない。`AR_*` は調べ用のフック、`PYTHONPATH` / `PYTHONHOME` は `import[py]` だけ | 絞った環境で 623 件が一致 |
| ほかに書くもの | 無い（テストが作業ディレクトリに書く `_tmp_*` だけ）。写したソース・出力のフォルダにも書かない | 走らせた後の更新日時 |
| 外部プロセス | 起動しない。`python` / `py` に尋ねる処理（`import_fs::python_lib_dirs`）は `import[py]` の探索だけ | ソース |

### C ランタイム

- `-C target-feature=+crt-static` でビルドした exe（`target/crtstatic`）は、VCRUNTIME への依存が消え、残る依存は `python312.dll`
  だけになった。同じ形の 623 件が全部基準と一致した（基準の gate/ もこの exe で走らせて落ちなかった）。大きさは 16.2 MB → 16.3 MB。
- 生成コードの DLL は C ランタイムを使わないので、静的に含めるかどうかに関係しない。
- 利用者の決定（計画書の D-2）: C の exe と同じ仕組みにする。Windows は Windows の機能を使い、ほかの OS はランタイムを同梱する。
  Windows の C ランタイムは、OS に含まれる UCRT（`ucrtbase.dll`・`api-ms-win-crt-*`）と、OS に含まれない VCRUNTIME（再頒布可能
  パッケージ）に分かれる。そこで UCRT は OS のものを使い、VCRUNTIME だけを静的に含める（ハイブリッド CRT）:
  `RUSTFLAGS=-C target-feature=+crt-static -C link-arg=/NODEFAULTLIB:libucrt.lib -C link-arg=/DEFAULTLIB:ucrt.lib`。
  この exe の import は OS の DLL と `api-ms-win-crt-*` と `python312.dll` だけになり、同じ形の 623 件が全部基準と一致した
  （16.2 MB で、今の exe と同じ大きさ）。設定は 3-1 で `.cargo/config.toml` に入れる。
