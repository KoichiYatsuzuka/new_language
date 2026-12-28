# 未対応の不具合

見つけたがまだ直していない不具合の一覧。直したものの記録は [implementation_logs/known_bugs.md](../implementation_logs/known_bugs.md)。

- 起票: 2026-12-01。known_bugs.md に残っていた未対応の 15 件と、#74（[speed_plan.md](speed_plan.md) の 2-29 のテストで見つけた `str.split("")`）を移し、番号を #1 から振り直した。本文の測定・日付は起票したときのまま。
- **2026-12-28 に番号を #1 から振り直した**（利用者の指示・2026-12-18 に続いて 2 回目）。残っていた 4 件（旧 #204〜#207）を #1〜#4 にした。「旧」の列は振り直す前の番号。次に起票する番号は #7。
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
| 3 | 206 | **`private:` / `protected:` のメンバーに `!装飾子` を付けると、外から読めるようになる**（2026-12-28 に起票・展開・メンバーの装飾子を試していて見つけた）。`private:` の下の `!keep` / `mut hp: int`（`keep` は `quote m.code()` だけ）は、クラスの外の `a.hp` が通って値が出る。`private:` の下の `fn` も同じ。装飾子が無ければ静的なエラー（`'hp' is private`）。置いたコードに区切りが無いので、public と読んでいるとみられる（原因は未確認）。⚠ 要判断: 装飾子が足した新しいメンバー（`get_hp` など）も元の区切りに合わせるか。クラスのメンバーとして置くコードには `public:` を書けない（`MetaError`）ので、合わせるなら private なフィールドの getter を足す手段が別に要る。 | なし | − |
| 4 | 207 | **`!装飾子` を付けたメンバーが、クラスのメタ情報（`.fields` / `.methods`）に出ない**（2026-12-28 に起票・展開・#3 と同じときに見つけた）。`!keep` を付けた `mut hp: int` と `fn g` を持つクラスで、`^A` の `.fields` は `['id']`、`.methods` は `['f']`（自動の `__init__` も出ない）。クラスの装飾子でも、クラスより後ろの `^A` でも同じ。黙って抜けるので、`std_lib/class_tools` の `default_constructor` のようなクラスの装飾子と、メンバーの装飾子を併用できない。 | なし | − |
| 5 | − | **コンパイルした関数が、入れ子の関数へ Python のオブジェクトを渡すとき、CPython の参照カウントが 1 少ない**（2026-12-28 に起票・コンパイル・full_compile を master に載せ替えたあとの `standalone_gate` で見つけた。載せ替えの前から）。`fn nested(mut x: rc.Probe)` の中の `fn inner(mut y: rc.Probe)` へ `inner(x)` で渡すと、`sys.getrefcount` は VM と CPython で 5、コンパイル済みで 4（呼び出し元の `x` の分が無い）。逆に、1 つの文の中で同じ変数を何度も渡すと（`print(f(p), f(p), f(p))`）、呼び出しのたびに 1 ずつ増える（4・5・6。文が終わると戻る）。参照が漏れることは無い。pandas の連鎖代入の見分けのように参照の数を見るライブラリで、結果が変わりうる。残っている試験: `gate/ffi/py_int_refcount.ar`（`--standalone`・`--standalone-exe` のとき。`scripts/platforms/platform_gate.py` の `KNOWN`） | なし | − |
| 6 | − | **何も変えていなくても、`cargo build` のたびに `arrow-core`・`arrow-runtime`・`arrow-standalone` を作り直す（release で約 3 分）**（2026-12-28 に起票・ビルド・1.0.0 のリリースの準備で見つけた。full_compile_plan.md 6-3 から）。`build.rs` の `cargo:rerun-if-changed=build.rs` は、そのパッケージのフォルダから見た名前。`crates/arrow-core` は `build = "../../build.rs"` でルートの `build.rs` を使うので、`crates/arrow-core/build.rs` という無いファイルを指し、cargo は毎回「変わった」と見なす（`CARGO_LOG=cargo::core::compiler::fingerprint=info` の表示は `MissingFile`）。できるものは正しい。直し方の案: この行を消す（同じスクリプトが、`build.rs` を絶対パスでも渡している） | なし | − |
