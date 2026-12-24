# Arrow 文法リファレンス

Arrow の**使い方**（文法と規則）。処理系が**どう動くか**は [impl_info/](../impl_info/README.md) にあります。

---

## ファイル一覧

| ファイル | 内容 |
|---|---|
| [00_overview.md](00_overview.md) | 処理の流れの概要・入口ごとの違い・エラーの出方・CLI オプション |
| [01_lexer.md](01_lexer.md) | 文字コードと改行・キーワード・演算子・リテラル（文字列・数値・f-string・数式の文字列）・インデント |
| [02_variables.md](02_variables.md) | 変数宣言 (let/mut/const/static)・スコープ・クロージャ |
| [03_expressions.md](03_expressions.md) | 演算子優先順位・各種式・f-string・文字列の `%` 書式・型ガード・キャスト・ブロック式 |
| [04_control_flow.md](04_control_flow.md) | if/match/for/while/break/continue・制御構文の式としての使い方 |
| [05_functions.md](05_functions.md) | fn/gen・パラメータ・テンプレート・オーバーロード・デコレータ |
| [06_collections.md](06_collections.md) | list / tuple / dict / set / frozenset / fixed_list の作り方・メソッド・演算子・要素の型・写し方・CPython との違い |
| [07_classes_traits.md](07_classes_traits.md) | クラス・trait・new_type・enum・アクセス制御・束縛メソッド・属性に入れた関数の呼び出し・ディスクリプタ（`__get__` / `__set__`）・組み込みの `property` |
| [08_exceptions.md](08_exceptions.md) | try/except/finally/raise・組み込み例外クラス（CPython の階層・`args`・`OSError` の `errno` / `strerror` / `filename`）・`except m.Err` |
| [09_type_system.md](09_type_system.md) | 型アノテーション・静的型検査・型推論・型ガードナロイング |
| [10_imports.md](10_imports.md) | import・from import・相対 import・探索規則・パッケージ・名前空間（CPython 準拠）・言語タグ |
| [11_special_features.md](11_special_features.md) | block_return/loop_yield/yield・async・break_point・数学文字列 |
| [12_events.md](12_events.md) | Signal[T]・on/once/off 購読・emit/emit_async・EventLoop・外部イベント |
| [13_builtins.md](13_builtins.md) | 組み込み関数（`print` / `open` の形・Python 互換の組み込み・未対応の組み込み） |
| [14_metafunctions.md](14_metafunctions.md) | メタ関数（コンパイル時の展開）: `exprconst fn` / `exprconst !fn`・`code:` / `Code`・`quote`・スプライス `<! !>`・メタ情報 `^`・`!装飾子`・`gensym` / `compile_error`・展開時の具体化 |
| [15_dependent_types.md](15_dependent_types.md) | 制限付き依存型: 値テンプレート `<\|N\|>`（リストの長さ・クラスと trait に付ける値。型は `int` に限らない）・前提条件 `{ }`（trait と protocol のメソッドにも書ける）・タグ `tag` / `assume`・照らし合わせの規則・書けない場所・書き方の例・エラーの直し方・構文のまとめ |

---

## 関連ドキュメント

| ファイル | 内容 |
|---|---|
| [.claude/skills/parser-internals/SKILL.md](../../.claude/skills/parser-internals/SKILL.md) | パーサー実装リファレンス |
| [.claude/skills/interpreter-internals/SKILL.md](../../.claude/skills/interpreter-internals/SKILL.md) | インタープリタ実装リファレンス |
| [.claude/skills/importation/SKILL.md](../../.claude/skills/importation/SKILL.md) | インポートシステム実装詳細 |
| [.claude/skills/type-checking/SKILL.md](../../.claude/skills/type-checking/SKILL.md) | 型システム実装詳細 |
| [.claude/skills/partial-compile/SKILL.md](../../.claude/skills/partial-compile/SKILL.md) | 部分コンパイル実装詳細 |
| [.claude/skills/c-abi-interop/SKILL.md](../../.claude/skills/c-abi-interop/SKILL.md) | C ABI 相互運用設計仕様 |
| [impl_info/](../impl_info/README.md) | 動く仕組み（処理の流れ・AST・実行時の仕組み・import とブリッジの通信） |
| [spec.md](../spec.md) | 言語の特徴と、各ファイルの内容の案内（言語仕様を調べるときの入口） |
| [docs/language_comparison.md](../language_comparison.md) | Rust/Python/Arrow 比較表 |
