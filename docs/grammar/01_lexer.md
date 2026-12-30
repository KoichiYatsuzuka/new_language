# 字句解析 (Lexer)

ソースの文字・キーワード・演算子・リテラル・インデントの規則です。字句解析の仕組みは [impl_info/lexer.md](../impl_info/lexer.md)。

---

## ソースの文字コード

ソースは UTF-8 です。先頭の BOM（U+FEFF。PowerShell 5.1 の `Set-Content -Encoding UTF8` などが付ける）は読み飛ばし、
位置は BOM を数えません（1 行目の列はエディタの表示と同じ）。先頭以外の U+FEFF は読み飛ばしません
（`implementation_plans/ffi_value_exchange_plan.md` 7-5。以前は `unexpected token` の ParseError でした）。

改行は `\n`・`\r\n`・単独の `\r` のどれでもよく、字句解析の前に `\n` にそろえます（CPython と同じ）。三重引用符の文字列の
中の改行は、ソースの改行の形に依らず `\n` 1 文字になり、行の番号もエディタの表示と同じです（open_bugs.md の #2。以前は
CRLF のソースの `"""a<改行>b"""` が `'a\r\nb'`、単独の `\r` のソースは位置が全部 1 行目でした）。エスケープの `\r` は
そのまま値に入ります。

## キーワード

キーワードは変数・関数・メソッド・フィールドの名前に使えません（`let on = 1` や `mut code: int` は `ParseError`）。

| 分類 | キーワード |
|---|---|
| 宣言 | `let` `mut` `const` `static` `freeze` `alias` |
| 制御構文 | `if` `elif` `else` `match` `case` `for` `while` `break` `continue` `pass` `return` `yield` `block` `block_return` `loop_yield` |
| 例外 | `try` `except` `finally` `raise` |
| 定義 | `fn` `gen` `class` `trait` `protocol` `enum` `new_type` `class_method` |
| アクセス制御 | `public` `private` `protected` |
| import | `import` `from` `as` |
| 演算子 | `and` `or` `not` `in` `is`（`not in` / `is not` は 2 語で 1 つ） `mustbe` |
| 並行処理・イベント | `async` `on` `once` `off` |
| メタ関数 | `code` `quote` |
| デバッガ | `break_point` |
| 値 | `True` `False` `None` `Self` |
| 予約だけで、書くと `ParseError` | `assert` `await` `del` `global` `lambda` `nonlocal` `template` `with` `yield from` |

---

## 算術・代入・ビット演算子

```
+   -   *   /   //  %   **
+=  -=  *=  /=  //= %=  **=
==  !=  <   >   <=  >=
&   |   ^   ~   <<  >>
&=  |=  ^=  <<= >>=
=   ::  ->  <-  =>
<!  !>              （メタ関数・14_metafunctions.md）
<|  |>              （値テンプレート・15_dependent_types.md）
```

- `@` はデコレータにだけ使います（行列積の `@` / `@=` は無い）。`:=` も字句としては読みますが、式には書けません。
- メタ関数の `meta` / `pre` / `reflect`（[14_metafunctions.md](14_metafunctions.md)）と、`tag` / `by` / `assume`
  （[15_dependent_types.md](15_dependent_types.md)）は予約語ではなく、決まった並びで書いたときだけ構文の語になります。

---

## リテラル

### 整数リテラル

```ar
42          # 10 進数
0xFF        # 16 進数
0o77        # 8 進数
0b1010      # 2 進数
1_000_000   # アンダースコア区切り
```

接頭辞は大文字でもよい（`0X` / `0O` / `0B`）。64 ビットに収まらない値はエラーです。

### 浮動小数点リテラル

```ar
3.14
2.5e10
1.0e-3
```

`.数字` か `e` / `E` を含む数は `float` です。指数の桁が無い `1e` / `1e+` は `ParseError` です（⚠ 以前は黙って `0.0`）。

### 文字列リテラル

| 形式 | 説明 |
|---|---|
| `"hello"` / `'hello'` | 通常文字列 (エスケープ処理あり) |
| `"""..."""` / `'''...'''` | トリプルクォート文字列 (改行含む) |
| `r"hello\n"` | Raw 文字列 (バックスラッシュをそのまま保持) |
| `f"x = {expr}"` | f-string (式補間) |
| `fr"..."` / `rf"..."` | Raw f-string |
| `m"\alpha_1^2"` | 数学文字列 (LaTeX 記法 → Unicode 変換) |
| `$\alpha_1^2$` | 数学文字列の短縮記法 |
| `b"\x89PNG"` / `b'..'` | バイト列（`bytes` の値・Python と同じエスケープ `\xNN` / `\n` / 8 進 `\101` など。ASCII でない字は書けない・known_bugs.md の #18） |
| `rb"..."` / `br"..."` | 生のバイト列（エスケープを読まない） |

例題は `examples/basics/bytes_literal.ar`・`_error`。

**エスケープシーケンス** (raw でない文字列で有効):

| シーケンス | 文字 |
|---|---|
| `\n` | 改行 |
| `\t` | タブ |
| `\r` | キャリッジリターン |
| `\\` | バックスラッシュ |
| `\'` / `\"` | クォート |
| `\0` | ヌル文字 |
| `\{` / `\}` | 波かっこ（f-string だけ） |

**ほかの `\` + 文字は構文のエラー**です（`ParseError: invalid escape sequence '\q' (line 3, column 7): ...`。行と列はエスケープの
位置）。CPython が読む `\x41` / `\u0041` / `\N{..}` / 8 進 / `\a` などや、行末の `\` もエラーです。文字を番号で作るなら `chr(65)`、
正規表現やパスなどバックスラッシュをそのまま書くなら生の文字列 `r"..."`、バックスラッシュ 1 文字は `\\`。バイト列のリテラルは
Python と同じエスケープ（`\xNN` / 8 進 / `\a` `\b` `\f` `\v` / 行末の `\`）を読み、ほかは同じくエラーです（open_bugs.md の #26・
利用者の決定 2026-12-04。⚠ 以前は知らないエスケープを黙って `\` と文字のまま残した。CPython は残して `SyntaxWarning` を出す）。
`examples/basics/str_escapes.ar`・`str_escape_error.ar`。

**閉じていない文字列は構文のエラー**です（`ParseError: unterminated string literal ...`。行と列は開いた引用符の位置）。`"` / `'` の文字列、
三連引用符、f-string、バイト列、数学文字列（`$...$`）のどれも同じです。⚠ 以前はエラーにならず、ファイルの残りが文字列の中身になっていました。
`examples/basics/str_unterminated_error.ar`。

**f-string**: `{{` / `}}` は `{` / `}` の文字です。`{式}` の中の `=` / `!変換` / `:書式指定` は [03_expressions.md](03_expressions.md) の「f-string」。

**数学文字列の変換例** (LaTeX → Unicode):

| 入力 | 出力 |
|---|---|
| `\alpha` | `α` |
| `x^2` | `x²` |
| `v_{n}` | `vₙ` |
| `\times` | `×` |

---

## インデント

- ブロックは字下げで作ります（Python と同じ）。字下げの深さはスペースの数で数え、タブは 8 の倍数に切り上げます。
- 空行とコメントだけの行は字下げを見ません。
- 括弧（`(` / `[` / `{`）の中の改行は無視するので、呼び出しやリテラルは複数行に書けます。括弧の外で行を
  続けるには、行末に `\` を書きます（下）。
- 関数・メソッドの本体は次の行から書きます（`fn f() -> int: return 1` のような 1 行の本体は `ParseError`）。
- **1 行に書ける文は 1 つです**（open_bugs.md の #20・利用者の決定 2026-12-23）。文の後ろには改行が要り、`let x = 1 let y = 2` は
  `ParseError: expected a newline after the statement, got `let`; ...` です。`;` も区切りになりません（Python と違います。
  `let x = 1; let y = 2` と行末の `;` は `ParseError: `;` does not separate statements; ...`）。括弧を開いている間は改行が文を
  終わらせないので、1 つの文を複数行に書けます。クラス・`enum`・`protocol` の本体のメンバーも同じです。
  `examples/basics/statement_newline.ar`・`_error`。⚠ 以前は並べて書けたので、`print(a) b` のような演算子の書き忘れが 2 つの
  文として走りました。

**行末の `\` による行の継続**（Python と同じ・open_bugs.md の #28・利用者の決定 2026-12-04）:  
文字列の外で `\` の直後が改行なら、`\` と改行と、次の行の行頭の空白（インデント）を読み飛ばします。改行のトークンもインデントの
判定も起きないので、次の行は同じ論理行の続きで、続きの行のインデントはブロックの深さに数えません。`\` の後に空白やコメントが
あると `ParseError: a `\` continues the line only as the last character of the line ...` です。文字列の中の行末の `\` は不正な
エスケープです（上の「エスケープシーケンス」）。⚠ 以前は `\` が知らない文字で、`unexpected token` の構文のエラーでした。
`examples/basics/line_continuation.ar`・`_error`。

---

## コメント

`#` から行末までをコメントとして読み飛ばします。
ブロックコメントはありません。
