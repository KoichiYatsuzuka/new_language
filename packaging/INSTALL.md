# Arrow {version}

English follows the Japanese part.

## 使えるようにする

**1.** 自分の機械のファイルを取り、好きな場所で展開します。

| 機械 | ファイル |
|---|---|
| Windows（Intel / AMD） | `arrow-{version}-windows-x86_64.zip` |
| Windows（ARM） | `arrow-{version}-windows-aarch64.zip` |
| macOS 11.0 以降（Apple シリコン） | `arrow-{version}-macos-aarch64.tar.gz` |
| macOS 10.12 以降（Intel） | `arrow-{version}-macos-x86_64.tar.gz` |
| Linux（x86-64・glibc 2.34 以降） | `arrow-{version}-linux-x86_64.tar.gz` |
| Linux（AArch64・glibc 2.34 以降） | `arrow-{version}-linux-aarch64.tar.gz` |
| Linux（RISC-V 64・glibc 2.34 以降） | `arrow-{version}-linux-riscv64.tar.gz` |

`arrow-{version}-target-…` は、別の OS・CPU で動くプログラムを作る人だけが使います（下の表）。

**2.** 展開してできたフォルダ（`arrow` のあるフォルダ）を PATH に足します。

- Windows: スタート メニューで「環境変数を編集」を開き、`Path` の「編集」→「新規」にフォルダのパスを書きます。
- macOS・Linux: 次の行を `~/.zshrc`（macOS）か `~/.bashrc`（Linux）に書きます。

  ```bash
  export PATH="$HOME/arrow-{version}-linux-x86_64:$PATH"   # 展開したフォルダのパス
  ```

- macOS でブラウザーから取ったときは、展開したフォルダに 1 回だけ `xattr -dr com.apple.quarantine <フォルダ>` を走らせます。
  Apple の証明書で署名していないので、走らせないと macOS が開くのを止めます。

**3.** フォルダの中の `arrow-{version}.vsix` を VS Code に入れ、VS Code を開き直します（新しい PATH を読ませるため）。

```bash
code --install-extension <フォルダ>/arrow-{version}.vsix
```

新しく開いたターミナルで `arrow --version` が `arrow {version}` で始まる 1 行を表示すれば、PATH は通っています（使い方は `arrow --help`）。
これで、ターミナルの `arrow hello.ar` と、`.ar` を開いたときの色付け・型の表示・エラーの表示、Ctrl+Enter で選んだ部分を走らせる対話画面が使えます。

## 使う機能ごとに要るもの

`.ar` を走らせるだけなら、ほかに何も要りません。

| すること | 要るもの |
|---|---|
| Python のモジュールを使う（`import[py]`） | Python 3.12（macOS は python.org のもの） |
| JavaScript のモジュールを使う（`import[js-proc]`） | Node.js |
| C / C++ のライブラリを使う（`import[cpp-dll]`・`import[cpp-lib]`） | Rust と、C++ コンパイラ（Windows は Visual Studio の C++ のビルド ツール） |
| Rust のクレートを使う（`import[rs]`） | Rust と、`ar_config.json` の `rust.crates_path` |
| 機械語にする・`arrow` なしで動くプログラムを作る（`--compile`・`--standalone`・`--standalone-exe`） | Windows: LLVM（clang と lld）。Linux: clang と binutils。macOS: Xcode のコマンドライン ツール |
| 別の OS・CPU で動くプログラムを作る（`--target`） | LLVM（clang と lld）と、`arrow-{version}-target-<OS>-<CPU>.tar.gz` をこのフォルダで展開したもの |

## 設定（`ar_config.json`）

このフォルダの `ar_config.json` は、どこに置いたスクリプトからも読まれます。要るところだけ書き足してください（書き方は
[文書](https://github.com/KoichiYatsuzuka/new_language/blob/master/docs/grammar/10_imports.md)）。あるプロジェクトだけで変えるときは、変える節だけを書いた
`ar_config.json` をプロジェクトのフォルダに置くと、そちらが先に読まれます。

---

## Install

**1.** Download the file for your machine and unpack it anywhere.

| Machine | File |
|---|---|
| Windows (Intel / AMD) | `arrow-{version}-windows-x86_64.zip` |
| Windows (ARM) | `arrow-{version}-windows-aarch64.zip` |
| macOS 11.0 or newer (Apple silicon) | `arrow-{version}-macos-aarch64.tar.gz` |
| macOS 10.12 or newer (Intel) | `arrow-{version}-macos-x86_64.tar.gz` |
| Linux (x86-64, glibc 2.34 or newer) | `arrow-{version}-linux-x86_64.tar.gz` |
| Linux (AArch64, glibc 2.34 or newer) | `arrow-{version}-linux-aarch64.tar.gz` |
| Linux (RISC-V 64, glibc 2.34 or newer) | `arrow-{version}-linux-riscv64.tar.gz` |

The files `arrow-{version}-target-…` are only for building programs for another system (see the table below).

**2.** Add the unpacked folder (the one with `arrow` in it) to PATH.

- Windows: open "Edit environment variables for your account" from the Start menu, edit `Path` and add the folder.
- macOS and Linux: add `export PATH="<folder>:$PATH"` to `~/.zshrc` (macOS) or `~/.bashrc` (Linux).
- macOS, when the file was downloaded with a browser: run `xattr -dr com.apple.quarantine <folder>` once. The programs are not signed with an Apple
  certificate, so macOS blocks them otherwise.

**3.** Install the extension in the folder and restart VS Code, so that it reads the new PATH:

```bash
code --install-extension <folder>/arrow-{version}.vsix
```

In a new terminal, `arrow --version` shows a line that begins with `arrow {version}` when PATH is right (`arrow --help` lists what arrow can do).
Now `arrow hello.ar` works in a terminal, and VS Code colours `.ar` files, shows types and errors, and runs the selection in a REPL with Ctrl+Enter.

## What else some features need

Running `.ar` files needs nothing else.

| To | You need |
|---|---|
| use Python modules (`import[py]`) | Python 3.12 (on macOS, the one from python.org) |
| use JavaScript modules (`import[js-proc]`) | Node.js |
| use C / C++ libraries (`import[cpp-dll]`, `import[cpp-lib]`) | Rust, and a C++ compiler (on Windows, Visual Studio's C++ build tools) |
| use Rust crates (`import[rs]`) | Rust, and `rust.crates_path` in `ar_config.json` |
| compile to machine code or build programs that run without `arrow` (`--compile`, `--standalone`, `--standalone-exe`) | Windows: LLVM (clang and lld). Linux: clang and binutils. macOS: Xcode's command line tools |
| build programs for another system (`--target`) | LLVM (clang and lld), and `arrow-{version}-target-<OS>-<CPU>.tar.gz` unpacked in this folder |

## Settings (`ar_config.json`)

Every script reads the `ar_config.json` in this folder, wherever the script is. Fill in only what you need (see the
[documentation](https://github.com/KoichiYatsuzuka/new_language/blob/master/docs/grammar/10_imports.md), in Japanese). To change a setting for one project, put an
`ar_config.json` with only that section in the project's folder; it is read first.
