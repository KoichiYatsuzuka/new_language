# impl_info — 動く仕組み

Arrow の処理系が**どう動くか**の技術資料です。**使い方**（文法と規則）は [docs/grammar/](../grammar/) にあります。

| ファイル | 内容 |
|---|---|
| [pipeline.md](pipeline.md) | 段階ごとの処理、VM とツリーウォークの分担、誤りの出力、src の地図 |
| [lexer.md](lexer.md) | 字句解析の構成、INDENT / DEDENT、位置（`Span`） |
| [ast.md](ast.md) | 文と式の AST の形 |
| [runtime.md](runtime.md) | 属性の解決、束縛メソッド、ディスクリプタ、例外の伝わり方と照合、組み込みの表の置き場所 |
| [imports.md](imports.md) | import の読み込み、モジュールのキャッシュ、cs-dll / cs-proc / js-proc の処理と通信の約束 |

- 詳しい実装の説明は `.claude/skills/`（`parser-internals` / `type-checking` / `interpreter-internals` / `partial-compile` /
  `importation` / `codebase-map`）にあります。ここはその入口として、要点だけを置きます。
- 名前（関数・型・ファイル）は src に実在するものだけを書きます。改名したら直してください（`scripts/stale_doc_refs.ps1` は
  src のコメントだけを見ます）。
