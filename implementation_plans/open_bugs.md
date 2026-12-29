# 未対応の不具合

見つけたがまだ直していない不具合の一覧。直したものの記録は [implementation_logs/known_bugs.md](../implementation_logs/known_bugs.md)。

- 起票: 2026-12-01。known_bugs.md に残っていた未対応の 15 件と、#74（[speed_plan.md](speed_plan.md) の 2-29 のテストで見つけた `str.split("")`）を移し、番号を #1 から振り直した。本文の測定・日付は起票したときのまま。
- **2026-12-28 に番号を #1 から振り直した**（利用者の指示・2026-12-18 に続いて 2 回目）。残っていた 4 件（旧 #204〜#207）を #1〜#4 にした。「旧」の列は振り直す前の番号。次に起票する番号は #26。
  - ⚠ 2026-12-28〜12-29 に、2 つのブランチが別々に #5 から起票した。`full_compile` の側の #5・#6・#7 を **#23・#24・#25** に振り直した（2026-12-29・利用者の決定）。コミットの文面（`c5ad220b`・`a44437a8`・`9fb0f50d`・`8eefe100`・`cf6f77f2`・`9e2ea1dc`）は、振り直す前の番号のまま。
  - ⚠ **2026-12-28 より前に書いた「open_bugs.md #N」（ソース・テスト・文書・コミット）は振り直す前の番号**で、その不具合は known_bugs.md にある: 2026-12-18〜12-27 に書いたものは「open_bugs.md（2026-12-18〜12-28 の番号）から移したもの」の表、それより前のものは「open_bugs.md（2026-12-01〜12-18 の番号）から移したもの」の表。
  - ⚠ **2026-12-28 からは、ソースやテストのコメントに日付も書く**（例: `open_bugs.md #3・2026-12-28`）。同じ番号が振り直す前の表にもあり、番号だけでは区別できないため。
- 採番は `#1, #2, ..`（フェーズに分けない）。新しく見つけた不具合は表の末尾に次の番号で足す。振り直すまでは番号を使い回さない（ソースのコメントは「open_bugs.md の #N」で指す）。
- 直したら、行を known_bugs.md の「open_bugs.md（2026-12-28 からの番号）から移したもの」の表（番号はこの表の番号のまま）へ移し、ここからは消す。
- 「前提」が「なし」のものは、ほかと独立に着手できる。「重さ」の `−` は起票のときに見積もっていないもの。
- ⚠ 要判断: 直し方に利用者の決定が要るもの。決定したら本文に決定と日付を書く。

| # | 旧 | 内容 | 前提 | 重さ |
|---|---|---|---|---|
| 1 | 204 | **new_type と trait を引数なしで呼ぶ形が、静的なエラーにならない**（2026-12-28 に起票・型検査・`std_lib/class_tools` を書いていて見つけた）。`new_type Meter: float` の `Meter()`（組み込みの `Index()` / `Size()` も）は型検査を通り、実行時の `TypeError: function takes 1 argument(s), got 0`。`trait Tr:` の `Tr()` も通り、実行時の `TypeError: 'trait' object is not callable`。クラスの `NoDef()`・`Path()`・enum の `Color()` は静的なエラーになる。 | なし | − |
| 2 | 205 | **`list[int]()` が静的なエラーにならず、実行時に `TemplateError: expression is not a template` で止まる**（2026-12-28 に起票・型検査か実行・#1 と同じときに見つけた）。`set[int]()` / `tuple[int, str]()` も同じ。`dict[str, int]()` は `{}` を返し、`list()` は `[]` を返す。⚠ 要判断: CPython のように空の値を返すか、静的なエラーにするか。 | なし | − |
| 9 | − | **`from pkg import tools`（`tools` はサブモジュール）と `import pkg.tools` で取り込んだモジュールのメタ関数が使えない**（2026-12-29 に起票・展開・metafn_env_plan.md 6-1 を確かめていて見つけた）。`!tools.deco` も `!pkg.tools.deco` も `MetaError: .. 'tools' is declared at run time` になる。同じモジュールでも `from pkg.tools import deco`・`import pkg.tools as t` + `!t.deco` は動く。展開器（`meta_expand/modules.rs` の `bind_from_import` / `bind_import`）が、取り込んだモジュールの名前空間のほかは束縛しないため。型検査の側（`body_check.rs` のメタ関数の表）も同じ形。普通の関数はどの書き方でも呼べる。 | なし | 小 |
| 10 | − | **コンパイル済みの関数の FFI の検査と `mustbe` のエラーが、コンパイルしたときのファイルの位置を出す**（2026-12-29 に起票・ネイティブ codegen・metafn_env_plan.md 6-1 で生成物の中のパスを調べていて見つけた）。`llvm_codegen/mod.rs` の `ffi_info` と `forms.rs` の `FORM_MUSTBE` が、位置を文字列（`{span}`）のまま焼き付けるため。`.arc` を別の場所で読んでも作った場所のパスのままになり、絶対パスで `--standalone` すると、配るファイルにビルドした機械のパスが残る。送出の箇所（`src_names.rs` の `<compiled:..>`）は、読み込む側の名前に直している。 | なし | 小 |
| 11 | − | **`let` の値が、可変長の `mut` の仮引数へ届いて書き換わる**（2026-12-29 に起票・型検査と実行・metafn_env_plan.md 6-3 を調べていて見つけた）。`fn f(mut ...: list[int])` が `local::args[0].append(1)` をすると、`let a = [1]` を渡した `f(... = a)` のあとで `a` が `[1, 1]` になる（`f(... = *xs)` の `let xs: list[list[int]]` の要素も同じ）。ふつうの `mut` の仮引数へは静的なエラー `CallMutParamWithImmutableArg`。型検査（`check_mut_param_arg`）は可変長を見ず、VM と生成コードは可変長の引数をいつも `mut` の値として運ぶ（`compile_call_args`・`forms.rs` の `force`）ため、実行時の検査（`let_args.rs`）も通る。 | なし | 小 |
| 14 | − | **クラスに付けた装飾子がメソッドを足しても、trait の `...` のメソッドを実装したことにならない**（2026-12-29 に起票・構文解析・metafn_env_plan.md 6-4 で見つけた）。`trait Drive:` の `fn rev(..)`（本体が `...`）を、クラスに付けた配置メタ関数（`!add_rev` / `class Car(Drive):`）が足しても、展開の前に `ParseError: class `Car` must override virtual method `rev``。クラスの仕上げ（`parser/classes/finalize.rs`）が装飾子の展開より前に走るため（メンバーに装飾子があるクラスは後に回すので、フィールドに付ける `!delegate` は満たせる・`class_finalize_deferred`）。置いたコードはもう 1 度パースするので、装飾子の付いたクラスでは最初の検査を省けばよい。 | なし | 小 |
| 16 | − | **値テンプレートを持つクラスの `-> Self` の結果の長さを示せない**（2026-12-29 に起票・型検査・metafn_env_plan.md 8-4 の試験で見つけた）。`class Pt<\|K: int\|>` の `fn dup(self) -> Self` を `let q: Pt<\|2\|> = p.dup()`（`p` は `Pt<\|2\|>`）と受けると静的なエラー。`Self` を `Pt` と読み、受け手の値（`2`）を結果の型に入れていないため。戻り値を `Pt<\|K\|>` と書けば通る。 | `-> Pt<\|K\|>` と書く | 小 |
| 20 | − | **`x.copy` を値として読めない**（2026-12-29 に起票・実行・#15 を直していて見つけた）。`let f = c.copy` は静的に通り、実行時に `AttributeError: 'C' object has no attribute 'copy'`。`hasattr(c, "copy")`・`getattr(c, "copy")` も持たないと答える。組み込みの `copy()` は呼び出しの経路（`classes/method_call.rs`）だけが知っていて、属性の読み（`eval/attrs.rs`）が束縛メソッドを作らないため。 | `c.copy()` と呼ぶ | 小 |
| 23 | − | **コンパイルした関数が、入れ子の関数へ Python のオブジェクトを渡すとき、CPython の参照カウントが 1 少ない**（2026-12-28 に起票・コンパイル・full_compile を master に載せ替えたあとの `standalone_gate` で見つけた。載せ替えの前から）。`fn nested(mut x: rc.Probe)` の中の `fn inner(mut y: rc.Probe)` へ `inner(x)` で渡すと、`sys.getrefcount` は VM と CPython で 5、コンパイル済みで 4（呼び出し元の `x` の分が無い）。逆に、1 つの文の中で同じ変数を何度も渡すと（`print(f(p), f(p), f(p))`）、呼び出しのたびに 1 ずつ増える（4・5・6。文が終わると戻る）。参照が漏れることは無い。pandas の連鎖代入の見分けのように参照の数を見るライブラリで、結果が変わりうる。残っている試験: `gate/ffi/py_int_refcount.ar`（`--standalone`・`--standalone-exe` のとき。`scripts/platforms/platform_gate.py` の `KNOWN`） | なし | − |
