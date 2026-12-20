# 字句解析

```
src/lexer/
├── scan.rs    — Lexer 本体・インデント処理（`Lexer::new(source, filename).tokenize()`）
├── chars.rs   — 文字を読む補助
├── keyword.rs — 識別子とキーワード
├── literal.rs — 文字列・数値のリテラル
├── symbol.rs  — 演算子・区切り記号
└── math.rs    — 数式の文字列を Unicode に変える（`render_math_str`）
```

- `Lexer::new` が先頭の BOM を飛ばし、`\r\n` と単独の `\r` を `\n` にそろえる。以後の処理は `\r` を見ない。
- 数式の文字列（`m"..."` / `$...$`）は字句解析の時点で変換済みの文字列のトークンになる。

## INDENT / DEDENT

行頭で、括弧の深さ（`(` / `[` / `{` の入れ子）が 0 のときだけ字下げを見る。

1. 行の字下げを数える（タブは 8 の倍数に展開）。空行とコメントだけの行は飛ばす
2. 前より深い → `Indent` を出して段のスタックに積む
3. 前より浅い → 戻る段の数だけ `Dedent` を出す
4. 終端 → 残った段の数だけ `Dedent`

括弧の深さが 1 以上のあいだは改行を読み飛ばす（複数行の呼び出し・リテラル）。

## 位置

トークンはすべて `Spanned { token: Token, span: Span }`。`Span` は `file: Arc<str>`・`line`・`col`（どちらも 1 から。`line` 0 は
位置不明）。`Unknown(char)` は知らない文字（構文解析がエラーにする）。
